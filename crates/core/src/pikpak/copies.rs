//! The copies of shared files the app makes in the user's own drive: getting a download link
//! from one, and removing it once it is of no more use.
//!
//! A free drive holds a few videos, so a copy that is forgotten soon stops every download. Each
//! one is therefore on a list from the moment it is asked for until it is known to be gone, and
//! a file whose copy exists never gets a second one.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::api::{
    Call, DownloadLink, PikPakClient, TASK_TICKS, TASK_TIMEOUT, direct_link, flag_u64, lock,
    path_id, text, wait,
};
use super::{OwnCopies, PikPakError, PikPakItem};
use crate::cookie_jar::unix_now;
use crate::queue::CancelToken;

/// How far this PC's clock may be ahead of PikPak's.
const CLOCK_DIFFERENCE_S: i64 = 10 * 60;
/// How long a new copy may stay without a link, in ticks.
const LINK_TICKS: u32 = 10;
/// An answer about a copy that cannot be read is taken for a hiccup while the copy is this new.
const NEW_COPY_S: i64 = 10 * 60;
/// A copy PikPak has not finished after this long will never be there.
const NEVER_MADE_S: i64 = 24 * 60 * 60;
/// How long, in ticks, each request to remove a copy is given before it is sent again.
const REMOVAL_TICKS: [u32; 3] = [4, 5, 6];
/// With less than this left of today's allowance no copy is made.
const WORTH_A_COPY: u64 = 1024 * 1024;
/// How long an answer about the allowance is used, in ticks.
const ALLOWANCE_TICKS: u32 = 60;
/// The same for how full the drive is, which changes with every copy.
const DRIVE_TICKS: u32 = 4;
/// Entries that can never be settled must not add up.
const MAX_COPIES: usize = 500;
const TRANSFER_QUERY: [(&str, &str); 2] = [("type", "transfer"), ("limit", "200")];

/// A copy the app asked PikPak to save to the user's drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnCopy {
    /// Tells the entries of the list apart.
    pub key: u64,
    /// The account whose drive it is in.
    pub user_id: String,
    pub share_id: String,
    pub file_id: String,
    /// The copy's own id, once PikPak has named it.
    pub id: Option<String>,
    /// The task that makes the copy. Unknown while the request has no answer, which may
    /// have been lost on the way.
    pub task_id: Option<String>,
    /// Unix seconds; unknown for a copy an earlier version made.
    pub asked_at: Option<i64>,
    /// No download needs it any more.
    pub done: bool,
    /// The file's size, while PikPak gives no link for the copy because of the daily limit.
    #[serde(default)]
    pub withheld: Option<u64>,
}

impl OwnCopy {
    fn is_of(&self, user_id: &str, item: &PikPakItem) -> bool {
        self.user_id == user_id && self.share_id == item.share_id && self.file_id == item.file_id
    }

    fn is_new(&self) -> bool {
        self.is_younger_than(NEW_COPY_S)
    }

    fn is_younger_than(&self, seconds: i64) -> bool {
        self.asked_at
            .is_some_and(|at| unix_now() < at.saturating_add(seconds))
    }

    /// Whether the drive's `file` is this copy and not a file of the user's: PikPak notes on
    /// a copy what it is a copy of; else it must be no older than the request for it.
    fn matches(&self, file: &Value) -> bool {
        if text(&file["params"]["original_file_id"]) == self.file_id {
            return true;
        }
        let created = OffsetDateTime::parse(text(&file["created_time"]), &Rfc3339);
        match (created, self.asked_at) {
            (Ok(created), Some(asked)) => created.unix_timestamp() + CLOCK_DIFFERENCE_S >= asked,
            _ => self.task_id.is_some(),
        }
    }
}

/// Where the list of copies is kept between runs.
pub trait CopyStore: Send + Sync {
    fn load(&self) -> Vec<OwnCopy>;
    fn save(&self, copies: &[OwnCopy]) -> Result<(), String>;
}

/// Every copy the app knows of, in the drives of all accounts: one list, shared by their
/// clients.
pub struct Copies {
    list: Mutex<Vec<OwnCopy>>,
    /// Ids of copies that were on the list in this run and are gone. Downloads may still
    /// remember them.
    gone: Mutex<HashSet<String>>,
    store: Arc<dyn CopyStore>,
}

impl Copies {
    pub fn new(store: Arc<dyn CopyStore>) -> Arc<Self> {
        Arc::new(Self {
            list: Mutex::new(store.load()),
            gone: Mutex::default(),
            store,
        })
    }

    /// Says that no download of the item needs its copies any more, other than the one in the
    /// drive of `kept`.
    pub(super) fn release(&self, item: &PikPakItem, kept: Option<&str>) {
        self.change(|copies| {
            for copy in copies.iter_mut().filter(|copy| {
                copy.share_id == item.share_id
                    && copy.file_id == item.file_id
                    && kept != Some(copy.user_id.as_str())
            }) {
                copy.done = true;
            }
        });
    }

    /// Says that only the files `needed` names, by share and file id, are still to be
    /// downloaded: the copies of all others are of no more use.
    /// `None` leaves all as it is.
    pub fn keep_needed(&self, needed: impl FnOnce() -> Option<Vec<(String, String)>>) {
        // Looked at first: a copy made after `needed` was put together is not judged by it.
        let known: Vec<u64> = lock(&self.list).iter().map(|copy| copy.key).collect();
        if known.is_empty() {
            return;
        }
        let Some(needed) = needed() else {
            return;
        };
        self.change(|copies| {
            for copy in copies.iter_mut().filter(|copy| known.contains(&copy.key)) {
                copy.done |= !needed
                    .iter()
                    .any(|(share, file)| *share == copy.share_id && *file == copy.file_id);
            }
        });
    }

    /// Says that the oldest copy in the drive of `user_id` whose file is not `busy` is of no
    /// more use. Whether there was one.
    pub(super) fn give_up_one(&self, user_id: &str, busy: impl Fn(&str, &str) -> bool) -> bool {
        let mut found = false;
        self.change(|copies| {
            let oldest = copies
                .iter_mut()
                .filter(|copy| {
                    !copy.done && copy.user_id == user_id && !busy(&copy.share_id, &copy.file_id)
                })
                .min_by_key(|copy| copy.asked_at);
            if let Some(copy) = oldest {
                copy.done = true;
                found = true;
            }
        });
        found
    }

    /// Forgets the copies no download needs: they stay in the drives, as the user chose.
    pub(super) fn leave_there(&self) {
        self.change(|copies| copies.retain(|copy| !copy.done));
    }

    fn forget(&self, key: u64) {
        let mut id = None;
        self.change(|copies| {
            if let Some(at) = copies.iter().position(|copy| copy.key == key) {
                id = copies.remove(at).id;
            }
        });
        lock(&self.gone).extend(id);
    }

    fn change_one(&self, key: u64, change: impl FnOnce(&mut OwnCopy)) {
        self.change(|copies| {
            if let Some(copy) = copies.iter_mut().find(|copy| copy.key == key) {
                change(copy);
            }
        });
    }

    fn change(&self, change: impl FnOnce(&mut Vec<OwnCopy>)) {
        let mut copies = lock(&self.list);
        let before = copies.clone();
        change(&mut copies);
        let extra = copies.len().saturating_sub(MAX_COPIES);
        copies.drain(..extra);
        if *copies != before
            && let Err(error) = self.store.save(&copies)
        {
            eprintln!("could not store the list of copies on PikPak: {error}");
        }
    }
}

/// How much an account may still download and how full its drive is, in bytes. `None` where
/// PikPak does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    pub download_left: Option<u64>,
    pub download_limit: Option<u64>,
    /// Whether that is the limit of the day; else it is the month's.
    pub daily: bool,
    pub drive_used: Option<u64>,
    pub drive_limit: Option<u64>,
}

/// A file in the user's drive, as PikPak describes it.
enum OwnFile {
    There(Value),
    Trashed,
    Gone,
}

/// What is left of an account's download allowance, and when it was asked for.
pub(super) struct Allowance {
    user_id: String,
    left: Option<u64>,
    at: Instant,
}

/// How much an account's drive holds and could hold, and when it was asked for.
pub(super) struct DriveUse {
    user_id: String,
    bytes: (Option<u64>, Option<u64>),
    at: Instant,
}

impl PikPakClient {
    /// The download link of the copy the app has of the item's file. `None` when there is no
    /// copy, or none that can still be used.
    pub(super) fn copy_link(
        &self,
        item: &PikPakItem,
        cancel: &CancelToken,
    ) -> Result<Option<DownloadLink>, PikPakError> {
        loop {
            let Some(copy) = self.known_copy(item) else {
                return Ok(None);
            };
            let id = match &copy.id {
                Some(id) => id.clone(),
                None => match self.finished_copy(&copy, TASK_TICKS, cancel) {
                    Ok(Some(id)) => id,
                    Ok(None) => continue,
                    // Asked for long ago: another one is made. Should this one come after all,
                    // it is removed.
                    Err(error) if took_too_long(&error) && !copy.is_new() => {
                        self.copies.change_one(copy.key, |copy| copy.done = true);
                        continue;
                    }
                    Err(error) => return Err(error),
                },
            };
            let mut ticks = 0;
            loop {
                let file = match self.own_file(&id, cancel) {
                    Ok(OwnFile::There(file)) => file,
                    // The entry stays, to be removed with the others: the trash takes up room.
                    Ok(OwnFile::Trashed) => {
                        self.copies.change_one(copy.key, |copy| copy.done = true);
                        break;
                    }
                    Ok(OwnFile::Gone) => {
                        self.copies.forget(copy.key);
                        break;
                    }
                    // Whatever is wrong with it, asking for ever does not get the file.
                    Err(error) if refuses_the_file(&error) && !copy.is_new() => {
                        self.copies.change_one(copy.key, |copy| copy.done = true);
                        break;
                    }
                    Err(error) => return Err(error),
                };
                if let Some(link) = direct_link(&file, Some(&id)) {
                    self.copies
                        .change_one(copy.key, |copy| copy.withheld = None);
                    return Ok(Some(DownloadLink {
                        own_copied_at: copy.asked_at,
                        ..link
                    }));
                }
                let quota = wants_more_quota(&file);
                if quota || ticks >= LINK_TICKS {
                    let error = self.without_link(&file, quota, item, cancel);
                    if matches!(error, PikPakError::DailyLimit(_)) {
                        self.copies
                            .change_one(copy.key, |copy| copy.withheld = Some(item.size));
                    }
                    return Err(error);
                }
                wait(self.tick, cancel)?;
                ticks += 1;
            }
        }
    }

    /// Asks PikPak to save the item's file to the user's drive and puts the copy on the list.
    pub(super) fn ask_for_copy(
        &self,
        item: &PikPakItem,
        pass_code_token: &str,
        cancel: &CancelToken,
    ) -> Result<(), PikPakError> {
        let key = self.add_copy(item, None, Some(unix_now()));
        match self.restore(item, pass_code_token, cancel) {
            Ok((id, task_id)) => {
                self.copies.change_one(key, |copy| {
                    copy.id = id;
                    copy.task_id = task_id;
                });
                Ok(())
            }
            Err(error) => {
                let refused = !matches!(
                    error,
                    PikPakError::Network(_)
                        | PikPakError::Http { .. }
                        | PikPakError::BadAnswer(_)
                        | PikPakError::Canceled
                );
                // Else PikPak may be copying all the same: the next try looks for the task.
                if refused {
                    self.copies.forget(key);
                }
                Err(error)
            }
        }
    }

    /// Refuses to make a copy PikPak would give no link for today: it would only take up room.
    pub(super) fn check_allowance(
        &self,
        item: &PikPakItem,
        cancel: &CancelToken,
    ) -> Result<(), PikPakError> {
        let left = self.allowance_left(cancel);
        if left.is_some_and(|left| left < item.size.min(WORTH_A_COPY)) {
            return Err(PikPakError::DailyLimit(
                "nothing is left of the download allowance".to_owned(),
            ));
        }
        // How much must be left for a link is not known, so a copy that waits for one tells:
        // without this, every file of a queue would add its own.
        while let Some((copy, id, size)) = self.withheld_copy() {
            if item.size < size && left.is_some_and(|left| left >= item.size) {
                return Ok(());
            }
            match self.own_file(&id, cancel) {
                Ok(OwnFile::There(file)) if direct_link(&file, Some(&id)).is_none() => {
                    return Err(PikPakError::DailyLimit(
                        "another copy in the drive waits for its link".to_owned(),
                    ));
                }
                Ok(OwnFile::Gone) => self.copies.forget(copy),
                Ok(OwnFile::Trashed) => self.copies.change_one(copy, |copy| copy.done = true),
                Ok(OwnFile::There(_)) => self.copies.change_one(copy, |copy| copy.withheld = None),
                Err(error) if refuses_the_file(&error) => {
                    self.copies.change_one(copy, |copy| copy.withheld = None);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The key, id and size of a copy that waits for the daily limit to end.
    fn withheld_copy(&self) -> Option<(u64, String, u64)> {
        let user_id = self.user_id();
        lock(&self.copies.list)
            .iter()
            .filter(|copy| !copy.done && copy.user_id == user_id)
            .find_map(|copy| Some((copy.key, copy.id.clone()?, copy.withheld?)))
    }

    /// Removes the copies no download needs and returns how many are gone. It stops at the
    /// first that cannot be removed, which comes last the next time.
    pub fn remove_copies(&self, how: OwnCopies) -> Result<usize, PikPakError> {
        if how == OwnCopies::Keep {
            self.copies.leave_there();
            return Ok(0);
        }
        let _one = lock(&self.removing);
        let user_id = self.user_id();
        let done: Vec<OwnCopy> = lock(&self.copies.list)
            .iter()
            .rev()
            .filter(|copy| copy.done && copy.user_id == user_id)
            .cloned()
            .collect();
        if done.is_empty() {
            return Ok(0);
        }
        if !self.signed_in() {
            return Err(PikPakError::LoginRequired {
                preview_bytes: None,
            });
        }
        let mut removed = 0;
        for copy in &done {
            match self.remove_copy(copy, how) {
                Ok(was_there) => removed += usize::from(was_there),
                Err(error) => {
                    self.copies.change(|copies| {
                        if let Some(at) = copies.iter().position(|entry| entry.key == copy.key) {
                            copies[..=at].rotate_right(1);
                        }
                    });
                    return if removed == 0 {
                        Err(error)
                    } else {
                        Ok(removed)
                    };
                }
            }
        }
        Ok(removed)
    }

    /// Whether the copy was there and is gone now.
    fn remove_copy(&self, copy: &OwnCopy, how: OwnCopies) -> Result<bool, PikPakError> {
        let cancel = CancelToken::new();
        let id = match &copy.id {
            Some(id) => id.clone(),
            // Canceled while PikPak was still copying.
            None => match self.finished_copy(copy, 1, &cancel) {
                Ok(Some(id)) => id,
                Ok(None) => return Ok(false),
                Err(error) => {
                    if took_too_long(&error) && !copy.is_younger_than(NEVER_MADE_S) {
                        self.copies.forget(copy.key);
                    }
                    return Err(error);
                }
            },
        };
        let path = match how {
            OwnCopies::Delete => "/drive/v1/files:batchDelete",
            OwnCopies::Trash | OwnCopies::Keep => "/drive/v1/files:batchTrash",
        };
        let mut was_there = false;
        let mut accepted = false;
        let mut refusal = None;
        let mut requests = REMOVAL_TICKS.into_iter();
        let mut ticks = 0;
        loop {
            match self.own_file(&id, &cancel) {
                Ok(OwnFile::Gone) => break,
                Ok(OwnFile::Trashed) if how == OwnCopies::Trash => break,
                // Without a task it is not certain that the app made what the user trashed.
                Ok(OwnFile::Trashed) if copy.task_id.is_none() && !accepted => break,
                Ok(OwnFile::Trashed) => was_there = true,
                Ok(OwnFile::There(file)) if !copy.matches(&file) => {
                    self.copies.forget(copy.key);
                    return Err(PikPakError::BadAnswer(
                        "the file on the drive is not the app's copy; it was left alone".to_owned(),
                    ));
                }
                Ok(OwnFile::There(_)) => was_there = true,
                // A deleted file may be described in words this module does not know.
                Err(error) if accepted && refuses_the_file(&error) => break,
                Err(error) => return Err(error),
            }
            // Deleting runs as a task on PikPak's side, so "accepted" is not yet "gone".
            if ticks == 0 {
                ticks = requests.next().ok_or_else(|| {
                    refusal.take().unwrap_or_else(|| {
                        PikPakError::BadAnswer("the copy is still in the drive".to_owned())
                    })
                })?;
                match self.call(Call::post(path, json!({ "ids": [&id] })), &cancel) {
                    Ok(_) => accepted = true,
                    Err(error) => refusal = Some(error),
                }
            }
            wait(self.tick, &cancel)?;
            ticks -= 1;
        }
        self.copies.forget(copy.key);
        Ok(was_there)
    }

    /// The id of a copy that was asked for but not named yet, waiting for its task to end.
    /// `None` when the task is unknown to PikPak.
    fn finished_copy(
        &self,
        copy: &OwnCopy,
        ticks: u32,
        cancel: &CancelToken,
    ) -> Result<Option<String>, PikPakError> {
        let task_id = match &copy.task_id {
            Some(task_id) => task_id.clone(),
            None => {
                let Some(task_id) = self.lost_task(copy, cancel)? else {
                    self.copies.forget(copy.key);
                    return Ok(None);
                };
                self.copies
                    .change_one(copy.key, |copy| copy.task_id = Some(task_id.clone()));
                task_id
            }
        };
        let trace = match self.wait_for_task(&task_id, ticks, cancel) {
            Ok(trace) => trace,
            Err(PikPakError::Api { status: 404, .. } | PikPakError::Http { status: 404, .. }) => {
                self.copies.forget(copy.key);
                return Ok(None);
            }
            Err(error) => {
                // Otherwise it may still be running, and the same task is asked next time.
                let failed = match &error {
                    PikPakError::Api { status, error, .. } => *status == 0 && error != TASK_TIMEOUT,
                    PikPakError::DriveFull
                    | PikPakError::DailyLimit(_)
                    | PikPakError::FileGone
                    | PikPakError::InTrash => true,
                    _ => false,
                };
                if failed {
                    self.copies.forget(copy.key);
                }
                return Err(error);
            }
        };
        let Some(id) = named_copy(&trace, &copy.file_id) else {
            // Another copy would not be named either, and nobody could remove this one.
            if !copy.is_new() {
                self.copies.forget(copy.key);
            }
            return Err(PikPakError::BadAnswer(
                "the copy to the drive did not name the saved file".to_owned(),
            ));
        };
        self.copies
            .change_one(copy.key, |copy| copy.id = Some(id.clone()));
        Ok(Some(id))
    }

    /// The task of a request whose answer never came, if the request did arrive.
    fn lost_task(
        &self,
        copy: &OwnCopy,
        cancel: &CancelToken,
    ) -> Result<Option<String>, PikPakError> {
        let query = [("type", "restore"), ("limit", "100")];
        let answer = self.call(Call::get("/drive/v1/tasks", &query), cancel)?;
        let known: Vec<String> = lock(&self.copies.list)
            .iter()
            .filter_map(|copy| copy.task_id.clone())
            .collect();
        let found = answer["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|task| {
                let trace = &task["params"]["trace_file_ids"];
                // While it runs, the task repeats the ids it was asked for.
                let ours = named_copy(trace, &copy.file_id).is_some()
                    || text(trace).split(',').any(|id| id == copy.file_id);
                let created = OffsetDateTime::parse(text(&task["created_time"]), &Rfc3339);
                let recent = created.is_ok_and(|created| {
                    created.unix_timestamp() + CLOCK_DIFFERENCE_S
                        >= copy.asked_at.unwrap_or(i64::MAX)
                });
                ours && recent && !known.iter().any(|id| id == text(&task["id"]))
            });
        Ok(found
            .map(|task| text(&task["id"]).to_owned())
            .filter(|id| !id.is_empty()))
    }

    /// Why a copy that exists has no link: the account may download no more today, or words
    /// from the answer that help to find out.
    fn without_link(
        &self,
        file: &Value,
        quota: bool,
        item: &PikPakItem,
        cancel: &CancelToken,
    ) -> PikPakError {
        if cancel.is_cancelled() {
            return PikPakError::Canceled;
        }
        if quota {
            return PikPakError::DailyLimit("the file needs more download allowance".to_owned());
        }
        if self
            .allowance_left(cancel)
            .is_some_and(|left| left < item.size)
        {
            return PikPakError::DailyLimit("too little is left of the allowance".to_owned());
        }
        let said: Vec<&str> = [
            text(&file["phase"]),
            text(&file["audit"]["status"]),
            text(&file["audit"]["message"]),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
        PikPakError::CopyWithoutLink(self.scrubbed(&said.join(" ")))
    }

    /// Bytes the account may still download today or this month, whichever is less. `None`
    /// when PikPak does not say.
    fn allowance_left(&self, cancel: &CancelToken) -> Option<u64> {
        let user_id = self.user_id();
        let mut known = lock(&self.allowance);
        if let Some(allowance) = &*known
            && allowance.user_id == user_id
            && allowance.at.elapsed() < self.tick * ALLOWANCE_TICKS
        {
            return allowance.left;
        }
        let answer = self
            .call(Call::get("/vip/v1/quantity/list", &TRANSFER_QUERY), cancel)
            .unwrap_or_default();
        let left = transfer_limit(&answer).map(|limit| limit.left);
        *known = Some(Allowance {
            user_id,
            left,
            at: Instant::now(),
        });
        left
    }

    /// Whether the account has a copy of the item's file that PikPak does not hold back.
    pub(super) fn has_copy(&self, item: &PikPakItem) -> bool {
        self.known_copy(item)
            .is_some_and(|copy| copy.withheld.is_none())
    }

    /// Whether the allowance is known to be too small for the whole file.
    pub(super) fn falls_short(&self, item: &PikPakItem, cancel: &CancelToken) -> bool {
        self.allowance_left(cancel)
            .is_some_and(|left| left < item.size)
    }

    /// Whether the account's drive is not known to be too small for the whole file.
    pub(super) fn could_hold(&self, item: &PikPakItem) -> bool {
        let (_, limit) = self.drive_use(&CancelToken::new());
        limit.is_none_or(|limit| limit >= item.size)
    }

    /// Whether the drive is known to have too little room for the file at the moment.
    pub(super) fn is_crowded(&self, item: &PikPakItem, cancel: &CancelToken) -> bool {
        match self.drive_use(cancel) {
            (Some(used), Some(limit)) => used.saturating_add(item.size) > limit,
            _ => false,
        }
    }

    /// What the drive holds and could hold, in bytes, where PikPak says so.
    fn drive_use(&self, cancel: &CancelToken) -> (Option<u64>, Option<u64>) {
        let user_id = self.user_id();
        let mut known = lock(&self.drive);
        if let Some(drive) = &*known
            && drive.user_id == user_id
            && drive.at.elapsed() < self.tick * DRIVE_TICKS
        {
            return drive.bytes;
        }
        let about = self
            .call(Call::get("/drive/v1/about", &[]), cancel)
            .unwrap_or_default();
        let bytes = (
            flag_u64(&about["quota"]["usage"]),
            drive_limit(&about["quota"]),
        );
        *known = Some(DriveUse {
            user_id,
            bytes,
            at: Instant::now(),
        });
        bytes
    }

    /// Asks PikPak what the account has left.
    pub fn quota(&self) -> Result<Quota, PikPakError> {
        let cancel = CancelToken::new();
        let answer = self.call(Call::get("/vip/v1/quantity/list", &TRANSFER_QUERY), &cancel)?;
        let limit = transfer_limit(&answer);
        // Either half is worth showing alone.
        let drive = self
            .call(Call::get("/drive/v1/about", &[]), &cancel)
            .unwrap_or_default();
        let drive = &drive["quota"];
        Ok(Quota {
            download_left: limit.as_ref().map(|limit| limit.left),
            download_limit: limit.as_ref().map(|limit| limit.total),
            daily: limit.is_some_and(|limit| limit.daily),
            drive_used: flag_u64(&drive["usage"]),
            drive_limit: drive_limit(drive),
        })
    }

    fn own_file(&self, id: &str, cancel: &CancelToken) -> Result<OwnFile, PikPakError> {
        let path = format!("/drive/v1/files/{}", path_id(id)?);
        let query = [
            ("_magic", "2021"),
            ("usage", "FETCH"),
            ("thumbnail_size", "SIZE_LARGE"),
        ];
        match self.call(Call::get(&path, &query), cancel) {
            Ok(file) if file["trashed"].as_bool() == Some(true) => Ok(OwnFile::Trashed),
            Ok(file) => Ok(OwnFile::There(file)),
            Err(PikPakError::InTrash) => Ok(OwnFile::Trashed),
            Err(
                PikPakError::FileGone
                | PikPakError::Http { status: 404, .. }
                | PikPakError::Api { status: 404, .. },
            ) => Ok(OwnFile::Gone),
            Err(PikPakError::Api { error, .. }) if error.contains("not_found") => Ok(OwnFile::Gone),
            Err(error) => Err(error),
        }
    }

    /// Puts a copy the item itself remembers, from a version without the list, on the list.
    pub(super) fn remember_copy(&self, item: &PikPakItem) {
        let Some(id) = &item.own_file_id else {
            return;
        };
        if lock(&self.copies.gone).contains(id) {
            return;
        }
        let new = {
            let (user_id, copies) = (self.user_id(), lock(&self.copies.list));
            let known = copies
                .iter()
                .any(|copy| copy.id.as_ref() == Some(id) || copy.is_of(&user_id, item));
            !known
        };
        if new {
            self.add_copy(item, Some(id.clone()), item.own_copied_at);
        }
    }

    fn add_copy(&self, item: &PikPakItem, id: Option<String>, asked_at: Option<i64>) -> u64 {
        let user_id = self.user_id();
        // The time keeps a key from being given again after its entry is gone.
        let mut key = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| u64::try_from(time.as_micros()).unwrap_or(0));
        self.copies.change(|copies| {
            key = copies.iter().map(|copy| copy.key + 1).fold(key, u64::max);
            copies.push(OwnCopy {
                key,
                user_id,
                share_id: item.share_id.clone(),
                file_id: item.file_id.clone(),
                id,
                task_id: None,
                asked_at,
                done: false,
                withheld: None,
            });
        });
        key
    }

    fn known_copy(&self, item: &PikPakItem) -> Option<OwnCopy> {
        let user_id = self.user_id();
        lock(&self.copies.list)
            .iter()
            .rev()
            .find(|copy| !copy.done && copy.is_of(&user_id, item))
            .cloned()
    }
}

/// How much a drive holds, from PikPak's description of it.
fn drive_limit(quota: &Value) -> Option<u64> {
    flag_u64(&quota["limit"]).filter(|limit| *limit > 0)
}

/// The limit on an account's downloads that is reached first.
struct TransferLimit {
    left: u64,
    total: u64,
    daily: bool,
}

fn transfer_limit(answer: &Value) -> Option<TransferLimit> {
    [("download_daily", true), ("download", false)]
        .into_iter()
        .filter_map(|(name, daily)| {
            let entry = &answer["base"][name];
            // A premium account has no daily limit: it is 0.
            let total = flag_u64(&entry["total_assets"]).filter(|limit| *limit > 0)?;
            let left = total.saturating_sub(flag_u64(&entry["assets"])?);
            Some(TransferLimit { left, total, daily })
        })
        .min_by_key(|limit| limit.left)
}

/// The copy's id in a finished restore: a JSON object, or one in a string, of the share's file
/// ids to those of the copies.
pub(super) fn named_copy(trace: &Value, file_id: &str) -> Option<String> {
    let decoded = trace
        .as_str()
        .and_then(|encoded| serde_json::from_str::<Value>(encoded).ok());
    let id = text(&decoded.as_ref().unwrap_or(trace)[file_id]);
    (!id.is_empty()).then(|| id.to_owned())
}

/// Whether PikPak refused a request about a file because of the file, not of the request.
fn refuses_the_file(error: &PikPakError) -> bool {
    matches!(error, PikPakError::Api { status: 400..=499, error, .. }
        if !error.contains("captcha") && !error.contains("auth"))
}

/// Whether PikPak was not done with a copy after the time it is given.
fn took_too_long(error: &PikPakError) -> bool {
    matches!(error, PikPakError::Api { status: 0, error, .. } if error == TASK_TIMEOUT)
}

/// Whether PikPak keeps the original's link back for lack of allowance.
fn wants_more_quota(file: &Value) -> bool {
    file["medias"].as_array().is_some_and(|medias| {
        medias.iter().any(|media| {
            media["is_origin"].as_bool() == Some(true)
                && media["need_more_quota"].as_bool() == Some(true)
        })
    })
}
