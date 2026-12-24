//! The copies in the user's drive, against a stand-in drive that runs full, has a daily
//! allowance and deletes on its own time, as PikPak's does.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::api_tests::{Answer, Fake, Hit, MemoryCopies, MemoryStore, item, ok, session, status};
use super::*;
use crate::cookie_jar::unix_now;
use crate::queue::CancelToken;

const FILES: &str = "/api/drive/v1/files/";
const MIB: u64 = 1024 * 1024;
const TASKS: &str = "/api/drive/v1/tasks";

#[derive(Clone)]
struct Stored {
    id: String,
    /// The share's file it is a copy of; empty for the user's own files.
    source: String,
    size: u64,
    created: i64,
    trashed: bool,
    /// Its link was handed out, which counts against the allowance once.
    served: bool,
}

pub(in crate::pikpak) struct DriveState {
    room: u64,
    /// Whose drive it is.
    pub user: String,
    /// Bytes the account may still download today.
    pub allowance: u64,
    files: Vec<Stored>,
    /// Copies made, ever.
    pub copies: usize,
    tasks: Vec<(String, String, String, i64)>,
    /// Requests to delete that are accepted and come to nothing.
    pub idle_deletes: usize,
    /// Requests to delete that are refused.
    pub refused_deletes: usize,
    /// Requests for a copy, or for how full the drive is, that find it full all the same: what
    /// was deleted still counts.
    pub crowded: usize,
    /// A copy that stays whatever is asked.
    undeletable: Option<String>,
    /// The size of every shared file.
    size: u64,
    /// Deleting moves a file to the trash first and only takes it out of there.
    trash_first: bool,
    /// Answers to a copy request that never arrive.
    pub lost_answers: usize,
    /// A task's answer names no copy.
    unnamed: bool,
    /// Tasks go on and on, and there is no copy.
    pub stuck: bool,
    /// How a file that is gone is answered.
    gone: fn() -> Answer,
    link_base: String,
}

fn file_not_found() -> Answer {
    status(404, json!({ "error_code": 3, "error": "file_not_found" }))
}

impl DriveState {
    fn used(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    pub fn left_over(&self) -> usize {
        self.files.len()
    }

    pub fn empty(&mut self) {
        self.files.clear();
    }

    /// Puts a file of the user's own into the drive.
    pub fn occupy(&mut self, size: u64) {
        self.files.push(Stored {
            id: format!("VOown{}", self.files.len()),
            source: String::new(),
            size,
            created: 0,
            trashed: false,
            served: false,
        });
    }

    /// The account reaches its limit, also for the links it has handed out.
    pub fn spend(&mut self) {
        self.allowance = 0;
        for file in &mut self.files {
            file.served = false;
        }
    }

    fn copy(&mut self, source: &str, size: u64) -> String {
        self.copies += 1;
        let id = format!("VOcopy{}", self.copies);
        let task = format!("VOtask{}", self.copies);
        let now = unix_now();
        self.files.push(Stored {
            id: id.clone(),
            source: source.to_owned(),
            size,
            created: now,
            trashed: false,
            served: false,
        });
        self.tasks.push((task.clone(), source.to_owned(), id, now));
        task
    }

    fn task(&self, (task, source, id, created): &(String, String, String, i64)) -> Value {
        let trace = if self.unnamed {
            json!({})
        } else {
            json!({ source: id })
        };
        json!({
            "id": task,
            "phase": if self.stuck { "PHASE_TYPE_RUNNING" } else { "PHASE_TYPE_COMPLETE" },
            "created_time": OffsetDateTime::from_unix_timestamp(*created).unwrap()
                .format(&Rfc3339).unwrap(),
            "params": { "trace_file_ids": trace.to_string() },
        })
    }

    fn file(&mut self, id: &str) -> Answer {
        let Some(file) = self.files.iter_mut().find(|file| file.id == id) else {
            return (self.gone)();
        };
        if file.trashed {
            return status(
                400,
                json!({ "error_code": 9, "error": "file_in_recycle_bin" }),
            );
        }
        if !file.served && self.allowance >= file.size {
            self.allowance -= file.size;
            file.served = true;
        }
        let link = if file.served {
            format!("{}/{}", self.link_base, file.source)
        } else {
            String::new()
        };
        ok(json!({
            "id": file.id,
            "phase": "PHASE_TYPE_COMPLETE",
            "created_time": OffsetDateTime::from_unix_timestamp(file.created).unwrap()
                .format(&Rfc3339).unwrap(),
            "params": { "original_file_id": file.source },
            "web_content_link": link,
        }))
    }

    fn is_crowded(&mut self) -> bool {
        let crowded = self.crowded > 0;
        self.crowded = self.crowded.saturating_sub(1);
        crowded
    }

    fn answer(&mut self, hit: &Hit) -> Option<Answer> {
        let ids = |hit: &Hit| -> Vec<String> {
            serde_json::from_value(hit.body["ids"].clone()).unwrap_or_default()
        };
        Some(match hit.path.as_str() {
            "/user/v1/auth/token" => ok(json!({
                "access_token": "access-1",
                "refresh_token": "refresh-1",
                "sub": self.user,
                "expires_in": 7200,
            })),
            "/api/drive/v1/about" => ok(json!({ "quota": {
                "limit": self.room.to_string(),
                "usage": if self.is_crowded() { self.room } else { self.used() }.to_string(),
            } })),
            "/api/drive/v1/share/file_info" => ok(json!({})),
            "/api/drive/v1/share/restore" => {
                let source = hit.body["file_ids"][0].as_str().unwrap().to_owned();
                let size = self.size;
                if self.is_crowded() || self.used() + size > self.room {
                    return Some(status(
                        400,
                        json!({ "error_code": 8, "error": "file_space_not_enough" }),
                    ));
                }
                let task = self.copy(&source, size);
                if self.lost_answers > 0 {
                    self.lost_answers -= 1;
                    return Some(status(502, json!({})));
                }
                ok(json!({ "restore_status": "RESTORE_START", "restore_task_id": task }))
            }
            "/api/drive/v1/files:batchDelete" | "/api/drive/v1/files:batchTrash" => {
                if self.refused_deletes > 0 {
                    self.refused_deletes -= 1;
                    return Some(status(
                        400,
                        json!({ "error_code": 10, "error": "aborted", "error_description": "Too often" }),
                    ));
                }
                if self.idle_deletes > 0 {
                    self.idle_deletes -= 1;
                } else if hit.path.ends_with("batchDelete") {
                    let trash_first = self.trash_first;
                    self.files.retain_mut(|file| {
                        let kept = self.undeletable.as_ref() == Some(&file.id)
                            || !ids(hit).contains(&file.id)
                            || (trash_first && !file.trashed);
                        file.trashed |= trash_first && ids(hit).contains(&file.id);
                        kept
                    });
                } else {
                    for file in &mut self.files {
                        file.trashed |= ids(hit).contains(&file.id);
                    }
                }
                ok(json!({ "task_id": "VOdeletion" }))
            }
            "/api/vip/v1/quantity/list" => ok(json!({ "base": {
                "download_daily": { "total_assets": 1_u64 << 40, "assets": (1_u64 << 40) - self.allowance },
                "download": { "total_assets": 4_000_000_000_u64, "assets": 5 },
            } })),
            TASKS => {
                assert_eq!(hit.query["type"], "restore");
                ok(json!({ "tasks": self.tasks.iter().map(|t| self.task(t)).collect::<Vec<_>>() }))
            }
            path => {
                if let Some(id) = path.strip_prefix(FILES) {
                    return Some(self.file(id));
                }
                let id = path.strip_prefix(TASKS)?.strip_prefix('/')?;
                let task = self.tasks.iter().find(|(task, ..)| task == id)?;
                ok(self.task(task))
            }
        })
    }
}

pub(in crate::pikpak) const NAMES: [&str; 5] = ["first", "second", "third", "fourth", "fifth"];

/// A stand-in PikPak drive with one account.
pub(in crate::pikpak) struct FakeDrive {
    fake: Fake,
    pub state: Arc<Mutex<DriveState>>,
    list: Arc<MemoryCopies>,
}

impl FakeDrive {
    pub fn new(room: u64, allowance: u64, size: u64, link_base: &str) -> Self {
        let state = Arc::new(Mutex::new(DriveState {
            room,
            user: "user1".to_owned(),
            allowance,
            files: Vec::new(),
            copies: 0,
            tasks: Vec::new(),
            idle_deletes: 0,
            refused_deletes: 0,
            crowded: 0,
            undeletable: None,
            size,
            trash_first: false,
            lost_answers: 0,
            unnamed: false,
            stuck: false,
            gone: file_not_found,
            link_base: link_base.to_owned(),
        }));
        let shared = Arc::clone(&state);
        let fake = Fake::start(move |hit| shared.lock().unwrap().answer(hit));
        Self {
            fake,
            state,
            list: Arc::default(),
        }
    }

    /// The one account of an app that has just started: it knows what the last one stored.
    pub fn client(&self) -> Accounts {
        self.client_of("user1")
    }

    fn client_of(&self, user: &str) -> Accounts {
        let copies = Copies::new(Arc::clone(&self.list) as Arc<dyn CopyStore>);
        let accounts = Accounts::new(
            Arc::new(self.open(&Arc::default(), &copies)),
            Arc::clone(&copies),
            || {},
        );
        accounts.set(vec![(1, "one".to_owned())], |_| {
            self.open(&login(user), &copies)
        });
        accounts
    }

    /// Accounts with a drive each, in this order, named after [`NAMES`].
    pub fn accounts<const N: usize>(drives: [&Self; N]) -> Accounts {
        let copies = Copies::new(Arc::<MemoryCopies>::default());
        let guest = drives[0].open(&Arc::default(), &copies);
        let accounts = Accounts::new(Arc::new(guest), Arc::clone(&copies), || {});
        for (drive, id) in drives.iter().zip(1..) {
            drive.state.lock().unwrap().user = format!("user{id}");
        }
        let names = (1..).zip(NAMES.map(str::to_owned)).take(N);
        accounts.set(names.collect(), |id| {
            let drive = drives[usize::try_from(id).unwrap() - 1];
            drive.open(&login(&format!("user{id}")), &copies)
        });
        accounts
    }

    /// A client for the account this drive belongs to.
    pub fn open(&self, store: &Arc<MemoryStore>, copies: &Arc<Copies>) -> PikPakClient {
        PikPakClient::new(
            self.fake.endpoints(),
            "device-1".to_owned(),
            Arc::clone(store) as Arc<dyn SessionStore>,
            Arc::clone(copies),
        )
        .with_tick(Duration::from_millis(1))
    }

    fn change(&self, change: impl FnOnce(&mut DriveState)) {
        change(&mut self.state.lock().unwrap());
    }

    /// The login the newest request came with.
    pub fn last_login(&self) -> String {
        self.fake.last_login()
    }

    /// Requests about files, copies and allowances so far.
    pub fn requests(&self) -> usize {
        self.fake.requests()
    }

    pub fn copies(&self) -> usize {
        self.state.lock().unwrap().copies
    }

    pub fn left_over(&self) -> usize {
        self.state.lock().unwrap().left_over()
    }

    fn listed(&self) -> usize {
        self.list.0.lock().unwrap().len()
    }
}

pub(in crate::pikpak) fn login(user: &str) -> Arc<MemoryStore> {
    MemoryStore::with(Session {
        user_id: user.to_owned(),
        ..session(3600)
    })
}

fn link(client: &Accounts, item: &PikPakItem) -> Result<DownloadLink, PikPakError> {
    client
        .link(item, &CancelToken::new())
        .map(|grant| grant.link)
}

fn small_drive() -> FakeDrive {
    FakeDrive::new(3000, 100_000, 1000, "https://dl.example")
}

/// The item as the job stores it once it has a link.
fn with_copy(link: &DownloadLink) -> PikPakItem {
    PikPakItem {
        own_file_id: link.own_file_id.clone(),
        own_copied_at: link.own_copied_at,
        ..item()
    }
}

#[test]
fn a_copy_without_a_link_is_not_made_again() {
    let drive = small_drive();
    let client = drive.client();
    // Enough is left to begin with, but PikPak hands out no link.
    drive.change(|drive| drive.allowance = 999);
    let mut asked = item();
    asked.size = 900;
    for _ in 0..3 {
        let result = link(&client, &asked);
        assert!(
            matches!(result, Err(PikPakError::CopyWithoutLink(_))),
            "{result:?}"
        );
    }
    assert_eq!((drive.copies(), drive.left_over()), (1, 1));

    // Another day: the same copy serves the file.
    drive.change(|drive| drive.allowance = 100_000);
    assert_eq!(
        link(&client, &asked).unwrap().own_file_id.as_deref(),
        Some("VOcopy1")
    );
    assert_eq!(drive.copies(), 1);
}

#[test]
fn no_copy_is_made_once_the_daily_allowance_is_spent() {
    let drive = small_drive();
    drive.change(|drive| drive.allowance = 0);
    let result = link(&drive.client(), &item());
    assert!(
        matches!(result, Err(PikPakError::DailyLimit(_))),
        "{result:?}"
    );
    assert_eq!(drive.copies(), 0);
}

#[test]
fn one_copy_at_most_waits_for_the_daily_limit_to_end() {
    let drive = FakeDrive::new(100 * MIB, 5 * MIB, 6 * MIB, "https://dl.example");
    let file = |name: &str, size: u64| PikPakItem {
        file_id: name.to_owned(),
        size,
        ..item()
    };
    let limited = |result: Result<DownloadLink, PikPakError>| {
        assert!(
            matches!(result, Err(PikPakError::DailyLimit(_))),
            "{result:?}"
        );
    };
    for name in ["one", "two", "three"] {
        limited(link(&drive.client(), &file(name, 6 * MIB)));
    }
    assert_eq!(drive.copies(), 1);
    // A file that still fits is not held up by one that does not.
    drive.state.lock().unwrap().size = 4 * MIB;
    link(&drive.client(), &file("small", 4 * MIB)).unwrap();
    assert_eq!(drive.copies(), 2);

    // The user removes the waiting copy: again one is made to find out.
    drive.change(DriveState::empty);
    drive.change(|drive| drive.size = 6 * MIB);
    for name in ["one", "two", "three"] {
        limited(link(&drive.client(), &file(name, 6 * MIB)));
    }
    assert_eq!(drive.copies(), 3);

    // The next day.
    drive.change(|drive| drive.allowance = 1000 * MIB);
    for name in ["three", "two", "one"] {
        link(&drive.client(), &file(name, 6 * MIB)).unwrap();
    }
    assert_eq!(drive.copies(), 5);
}

#[test]
fn a_link_withheld_for_lack_of_allowance_is_the_daily_limit() {
    let withheld = |file: Value| {
        let fake = Fake::start(move |hit| match hit.path.as_str() {
            "/api/drive/v1/files/VOcopy" => Some(ok(file.clone())),
            _ => None,
        });
        let client = PikPakClient::new(
            fake.endpoints(),
            "device-1".to_owned(),
            MemoryStore::with(session(3600)),
            Copies::new(Arc::<MemoryCopies>::default()),
        )
        .with_tick(Duration::from_millis(1));
        let item = PikPakItem {
            own_file_id: Some("VOcopy".to_owned()),
            ..item()
        };
        client.remember_copy(&item);
        client.link(&item, &CancelToken::new())
    };
    let original = |more: bool| json!({ "is_origin": true, "need_more_quota": more });
    let result = withheld(json!({ "medias": [original(true)] }));
    assert!(
        matches!(result, Err(PikPakError::DailyLimit(_))),
        "{result:?}"
    );
    // A better stream than the account's plan has is not the file; PikPak's words are kept.
    let result = withheld(json!({
        "medias": [original(false), { "need_more_quota": true }],
        "audit": { "status": "STATUS_SENSITIVE", "message": "not allowed" },
    }));
    assert_eq!(
        result,
        Err(PikPakError::CopyWithoutLink(
            "STATUS_SENSITIVE not allowed".to_owned()
        ))
    );
}

#[test]
fn a_copy_the_user_removed_is_made_anew_whatever_pikpak_says_about_it() {
    let answers: [fn() -> Answer; 4] = [
        file_not_found,
        || status(404, json!({ "error_code": 5, "error": "record_missing" })),
        || status(404, json!({})),
        || status(400, json!({ "error_code": 3, "error": "invalid_argument" })),
    ];
    for gone in answers {
        let drive = small_drive();
        drive.change(|drive| drive.gone = gone);
        // What a job of an earlier version remembers, and what the list may hold.
        let old = PikPakItem {
            own_file_id: Some("VOlongGone".to_owned()),
            own_copied_at: Some(unix_now() - 7200),
            ..item()
        };
        let got = link(&drive.client(), &old).unwrap();
        assert_eq!(got.own_file_id.as_deref(), Some("VOcopy1"));
        assert_eq!(drive.copies(), 1);
    }
}

#[test]
fn a_copy_in_the_trash_is_replaced_and_its_room_given_back() {
    let drive = small_drive();
    let client = drive.client();
    let first = link(&client, &item()).unwrap();
    drive.change(|drive| drive.files[0].trashed = true);
    let second = link(&client, &with_copy(&first)).unwrap();
    assert_eq!(second.own_file_id.as_deref(), Some("VOcopy2"));
    assert_eq!(drive.left_over(), 2);
    client
        .let_go(&with_copy(&second), OwnCopies::Delete)
        .unwrap();
    assert_eq!((drive.left_over(), drive.listed()), (0, 0));
}

#[test]
fn a_copy_is_deleted_until_it_is_gone() {
    let drive = small_drive();
    let client = drive.client();
    let got = link(&client, &item()).unwrap();
    // PikPak accepts the request, and the file stays.
    drive.change(|drive| drive.idle_deletes = 2);
    client.let_go(&with_copy(&got), OwnCopies::Delete).unwrap();
    assert_eq!((drive.left_over(), drive.listed()), (0, 0));
}

#[test]
fn a_deleted_copy_does_not_stay_in_the_trash() {
    let drive = small_drive();
    let got = link(&drive.client(), &item()).unwrap();
    drive.change(|drive| drive.trash_first = true);
    // Also one that only the item remembers, as with a job of an earlier version.
    drive.list.0.lock().unwrap().clear();
    drive
        .client()
        .let_go(&with_copy(&got), OwnCopies::Delete)
        .unwrap();
    assert_eq!((drive.left_over(), drive.listed()), (0, 0));
}

#[test]
fn a_copy_that_could_not_be_deleted_is_deleted_later_even_after_a_restart() {
    let drive = small_drive();
    let client = drive.client();
    let got = link(&client, &item()).unwrap();
    drive.change(|drive| drive.refused_deletes = 3);
    assert_eq!(
        client.let_go(&with_copy(&got), OwnCopies::Delete),
        Err(PikPakError::TooFrequent("Too often".to_owned()))
    );
    assert_eq!((drive.left_over(), drive.listed()), (1, 1));
    // A new download of the file does not count on a copy that is about to go.
    drop(client);
    assert_eq!(drive.client().remove_copies(OwnCopies::Delete), Ok(1));
    assert_eq!((drive.left_over(), drive.listed()), (0, 0));
}

#[test]
fn a_copy_that_cannot_be_deleted_does_not_keep_the_others_from_going() {
    let drive = small_drive();
    let client = drive.client();
    for name in ["one", "two", "three"] {
        let file = PikPakItem {
            file_id: name.to_owned(),
            ..item()
        };
        link(&client, &file).unwrap();
    }
    drive.change(|drive| drive.undeletable = Some("VOcopy3".to_owned()));
    client.keep_needed(|| Some(Vec::new()));
    assert!(client.remove_copies(OwnCopies::Delete).is_err());
    assert_eq!(client.remove_copies(OwnCopies::Delete), Ok(2));
    assert_eq!((drive.left_over(), drive.listed()), (1, 1));
}

#[test]
fn copies_no_download_needs_are_removed() {
    let drive = small_drive();
    let client = drive.client();
    let other = PikPakItem {
        file_id: "other".to_owned(),
        ..item()
    };
    link(&client, &item()).unwrap();
    link(&client, &other).unwrap();
    client.keep_needed(|| None);
    client.keep_needed(|| Some(vec![(other.share_id.clone(), other.file_id.clone())]));
    assert_eq!(client.remove_copies(OwnCopies::Delete), Ok(1));
    assert_eq!(
        link(&client, &other).unwrap().own_file_id.as_deref(),
        Some("VOcopy2")
    );
    assert_eq!((drive.copies(), drive.left_over()), (2, 1));
}

#[test]
fn trashed_copies_stay_in_the_trash_and_kept_ones_are_left_alone() {
    let drive = small_drive();
    let client = drive.client();
    let got = link(&client, &item()).unwrap();
    client.let_go(&with_copy(&got), OwnCopies::Trash).unwrap();
    assert!(drive.state.lock().unwrap().files[0].trashed);
    assert_eq!(drive.listed(), 0);

    let got = link(&client, &item()).unwrap();
    assert_eq!(got.own_file_id.as_deref(), Some("VOcopy2"));
    client.let_go(&with_copy(&got), OwnCopies::Keep).unwrap();
    assert_eq!((drive.left_over(), drive.listed()), (2, 0));
    // Whatever is chosen later, what was to be kept is the user's now.
    assert_eq!(client.remove_copies(OwnCopies::Delete), Ok(0));
    assert_eq!(drive.left_over(), 2);
}

#[test]
fn a_file_that_is_not_the_apps_copy_is_never_removed() {
    let drive = small_drive();
    drive.change(|drive| {
        drive.files.push(Stored {
            id: "VOmine".to_owned(),
            source: String::new(),
            size: 1000,
            created: unix_now() - 86_400,
            trashed: false,
            served: false,
        });
    });
    for copied_at in [Some(unix_now()), None] {
        let item = PikPakItem {
            own_file_id: Some("VOmine".to_owned()),
            own_copied_at: copied_at,
            ..item()
        };
        for how in [OwnCopies::Delete, OwnCopies::Trash] {
            let result = drive.client().let_go(&item, how);
            assert!(
                matches!(result, Err(PikPakError::BadAnswer(_))),
                "{result:?}"
            );
        }
    }
    // Nor is one the user put in the trash.
    drive.change(|drive| drive.files[0].trashed = true);
    let item = PikPakItem {
        own_file_id: Some("VOmine".to_owned()),
        ..item()
    };
    drive.client().let_go(&item, OwnCopies::Delete).unwrap();
    assert_eq!(drive.left_over(), 1);
    assert_eq!(drive.listed(), 0);
}

#[test]
fn a_request_whose_answer_is_lost_is_not_made_twice() {
    let drive = small_drive();
    drive.change(|drive| drive.lost_answers = 1);
    let result = link(&drive.client(), &item());
    assert!(
        matches!(result, Err(PikPakError::Http { status: 502, .. })),
        "{result:?}"
    );
    // Also when the app was closed in between.
    let got = link(&drive.client(), &item()).unwrap();
    assert_eq!(got.own_file_id.as_deref(), Some("VOcopy1"));
    assert_eq!(drive.copies(), 1);
}

#[test]
fn a_copy_that_was_not_named_is_not_made_again_at_once() {
    let drive = small_drive();
    drive.change(|drive| drive.unnamed = true);
    let client = drive.client();
    for _ in 0..3 {
        let result = link(&client, &item());
        assert!(
            matches!(result, Err(PikPakError::BadAnswer(_))),
            "{result:?}"
        );
    }
    assert_eq!(drive.copies(), 1);
}

#[test]
fn a_file_the_user_shared_themselves_comes_from_their_drive_and_stays_there() {
    let fake = Fake::start(|hit| match hit.path.as_str() {
        "/api/drive/v1/share/file_info" => Some(ok(json!({}))),
        "/api/drive/v1/share/restore" => Some(status(
            400,
            json!({ "error_code": 9, "error": "file_restore_own" }),
        )),
        "/api/drive/v1/files/file1" => {
            Some(ok(json!({ "web_content_link": "https://dl.example/mine" })))
        }
        _ => None,
    });
    let list = Arc::<MemoryCopies>::default();
    let client = PikPakClient::new(
        fake.endpoints(),
        "device-1".to_owned(),
        login("user1"),
        Copies::new(Arc::clone(&list) as Arc<dyn CopyStore>),
    )
    .with_tick(Duration::from_millis(1));
    let got = client.link(&item(), &CancelToken::new()).unwrap();
    assert_eq!(got.url, "https://dl.example/mine");
    assert_eq!(got.own_file_id, None);
    assert!(list.0.lock().unwrap().is_empty());
}

#[test]
fn copies_of_another_account_are_neither_used_nor_removed() {
    let drive = small_drive();
    let first = link(&drive.client(), &item()).unwrap();
    let other = drive.client_of("user2");
    let second = link(&other, &with_copy(&first)).unwrap();
    assert_eq!(second.own_file_id.as_deref(), Some("VOcopy2"));
    other
        .let_go(&with_copy(&second), OwnCopies::Delete)
        .unwrap();
    assert_eq!((drive.left_over(), drive.listed()), (1, 1));
}

#[test]
fn a_copy_that_is_never_finished_is_asked_for_again_after_a_while() {
    let drive = small_drive();
    drive.change(|state| state.stuck = true);
    let timed_out = |result: Result<DownloadLink, PikPakError>| matches!(result, Err(PikPakError::Api { error, .. }) if error == "restore_timeout");
    let client = drive.client();
    for _ in 0..2 {
        assert!(timed_out(link(&client, &item())));
    }
    assert_eq!(drive.copies(), 1);
    drop(client);

    // Much later the task still runs, but a new one would be done.
    for copy in drive.list.0.lock().unwrap().iter_mut() {
        copy.asked_at = Some(unix_now() - 11 * 60);
    }
    let client = drive.client();
    assert!(timed_out(link(&client, &item())));
    assert_eq!((drive.copies(), drive.listed()), (2, 2));
    // Both are finished after all, and the first is removed.
    drive.change(|state| state.stuck = false);
    link(&client, &item()).unwrap();
    assert_eq!(client.remove_copies(OwnCopies::Delete), Ok(1));
    assert_eq!((drive.left_over(), drive.listed()), (1, 1));
}

#[test]
fn a_copy_that_never_came_is_forgotten_in_the_end() {
    let drive = small_drive();
    drive.change(|state| state.stuck = true);
    let client = drive.client();
    link(&client, &item()).unwrap_err();
    client.keep_needed(|| Some(Vec::new()));
    client.remove_copies(OwnCopies::Delete).unwrap_err();
    assert_eq!(drive.listed(), 1);
    drop(client);
    for copy in drive.list.0.lock().unwrap().iter_mut() {
        copy.asked_at = Some(unix_now() - 25 * 60 * 60);
    }
    drive.client().remove_copies(OwnCopies::Delete).unwrap_err();
    assert_eq!(drive.listed(), 0);
}
