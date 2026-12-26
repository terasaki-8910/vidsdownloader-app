//! One queued PikPak file from start to end: get a link, download, try again as long as
//! trying can help, check the content, record it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;

use super::accounts::Claim;
use super::gate::{Gate, Pass, Priority};
use super::{DownloadLink, OwnCopies, PikPakError, PikPakItem, SITE_NAME, gcid, target};
use crate::cookie_jar::unix_now;
use crate::drive;
use crate::executor::{JobOptions, already_saved_outcome, make_destination};
use crate::naming::TargetOs;
use crate::queue::{
    AlreadySaved, CancelToken, JobContext, JobDetails, JobFailure, JobOutcome, JobSink,
};
use crate::store::{NewLibraryItem, Store, StoreError, TransferEvent, TransferLogEntry};
use crate::transfer::{
    self, FailureKind, Http, Notice, Opened, PartFile, Progress, Round, RoundFailure, Tuner,
};
use crate::types::{ErrorCategory, JobState, RetryWait};

/// Waits between tries; the last one repeats.
const WAITS: [Duration; 5] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];
/// Waits up to this long keep the file's place among the running ones. A longer wait gives
/// it to the next file and the waiting file goes first when a place is free again. How many
/// new files start meanwhile is limited (see [`super::gate`]).
const KEEP_PLACE: Duration = Duration::from_secs(15);
/// After this many failures in a row a waiting file no longer keeps new files from starting:
/// some files may never get better.
const HOLDS_NEW_FILES: u32 = 8;
/// The longest wait a server can ask for.
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);
/// A try that brought this much counts as progress, and the waits start over.
const PROGRESS_BYTES: u64 = 1024 * 1024;
/// Failures of a kind that time alone rarely mends end the job after this many in a row.
const MAX_STUCK: u32 = 8;
/// The same when no drive has room and nothing of the app's is in the way: only the user can
/// make some, but PikPak may take a moment to count what was just deleted.
const MAX_WITHOUT_ROOM: u32 = 4;
/// Complete downloads whose content does not match before the job gives up.
const MAX_MISMATCHES: u32 = 3;
/// Connections of all PikPak files together.
const MAX_CONNECTIONS: u32 = 16;
/// A link is not used in its last minute.
const LINK_MARGIN_S: i64 = 60;

const DAY_S: i64 = 24 * 60 * 60;
/// PikPak's day starts at midnight in Singapore, in seconds from midnight UTC. The daily limit
/// starts over then.
const DAY_STARTS_S: i64 = 16 * 60 * 60;
/// How long after that the first file goes on: the clocks may differ.
const AFTER_RESET_S: i64 = 2 * 60;
/// Waits, in minutes, when the limit still holds after the day has started. Then the next day
/// is waited for.
const RECHECKS_MIN: [i64; 5] = [10, 20, 40, 60, 60];
/// A limit met this soon after the start of the day is taken for the one of the day before.
const LATE_RESET_S: i64 = 30 * 60;
/// A wait of hours looks at the clock this often: a sleeping PC holds up timers.
const CLOCK_SLICE: Duration = Duration::from_secs(20);

/// Where links come from: the user's accounts, or a stand-in for them in tests. Calls block.
pub trait LinkSource: Send + Sync + 'static {
    /// A URL that serves the complete file.
    fn link(&self, item: &PikPakItem, cancel: &CancelToken) -> Result<Grant, PikPakError>;
    /// The file is saved: the copy the app made of it on the user's drive has served its
    /// purpose, and `how` says what happens to it.
    fn let_go(&self, item: &PikPakItem, how: OwnCopies) -> Result<(), PikPakError>;
    /// No drive had room for a copy of the file: removes copies nothing downloads from.
    fn make_room(&self, item: &PikPakItem, how: OwnCopies) -> Room;
    /// Tells when a file that waits for the limit to end should ask again at once.
    fn offers(&self) -> Option<watch::Receiver<()>>;
}

/// What a file can hope for that no drive has room for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Room {
    /// A copy was removed.
    Made,
    /// Other files are at it right now, and their copies are removed after that.
    Later,
    /// The accounts whose drive has room are at their limit.
    AfterLimit,
    /// Nothing of the app's is in the way.
    None,
}

/// A link to download from, which keeps its account in use until it is dropped.
pub struct Grant {
    pub(super) link: DownloadLink,
    /// The account's name, if there are several.
    pub(super) account: Option<String>,
    pub(super) _claim: Option<Claim>,
}

impl From<DownloadLink> for Grant {
    fn from(link: DownloadLink) -> Self {
        Self {
            link,
            account: None,
            _claim: None,
        }
    }
}

/// Numbers PikPak's days.
pub(super) fn limit_day(now: i64) -> i64 {
    (now - DAY_STARTS_S).div_euclid(DAY_S)
}

/// How long a file whose account is at its limit waits, in seconds. `waited` is how often it
/// did so already without getting anything.
fn limit_wait(now: i64, waited: u32) -> i64 {
    let day_started = limit_day(now) * DAY_S + DAY_STARTS_S;
    let next_day = day_started + DAY_S + AFTER_RESET_S - now;
    let step = waited as usize % (RECHECKS_MIN.len() + 1);
    let recheck = match step.checked_sub(1) {
        Some(step) => RECHECKS_MIN[step],
        None if now - day_started < LATE_RESET_S => RECHECKS_MIN[0],
        None => return next_day,
    };
    (recheck * 60).min(next_day)
}

/// The user's settings, which apply to running downloads at once.
#[derive(Debug)]
pub struct Limits {
    gate: Arc<Gate>,
    files: AtomicU32,
    connections_per_file: AtomicU32,
    copies: Mutex<OwnCopies>,
}

impl Limits {
    pub fn new(files: u32, connections_per_file: u32, copies: OwnCopies) -> Self {
        Self {
            gate: Gate::new(files as usize),
            files: AtomicU32::new(files.max(1)),
            connections_per_file: AtomicU32::new(connections_per_file.max(1)),
            copies: Mutex::new(copies),
        }
    }

    pub fn set(&self, files: u32, connections_per_file: u32, copies: OwnCopies) {
        self.files.store(files.max(1), Ordering::Relaxed);
        self.connections_per_file
            .store(connections_per_file.max(1), Ordering::Relaxed);
        *lock(&self.copies) = copies;
        self.gate.set_limit(files as usize);
    }

    pub fn copies(&self) -> OwnCopies {
        *lock(&self.copies)
    }

    fn connections(&self) -> u32 {
        let share = MAX_CONNECTIONS / self.files.load(Ordering::Relaxed);
        self.connections_per_file
            .load(Ordering::Relaxed)
            .min(share.max(1))
    }
}

/// Runs the queue's PikPak jobs.
pub struct Downloader {
    links: Arc<dyn LinkSource>,
    store: Arc<Mutex<Store>>,
    http: Http,
    limits: Arc<Limits>,
    os: TargetOs,
    waits: [Duration; 5],
    /// See [`limit_wait`].
    limit_wait: fn(i64, u32) -> Duration,
    /// Where files for a network drive are kept until they are complete.
    staging: Option<PathBuf>,
    is_remote: fn(&Path) -> bool,
}

/// Why an attempt of a job ends without the file.
enum End {
    /// The queue ends the job as canceled whatever is returned.
    Canceled,
    Failed(JobFailure),
    /// No account may download the file for now.
    AtLimit(Trouble),
}

/// A failed try and what to do about it.
struct Trouble {
    message: String,
    http_status: Option<u16>,
    category: ErrorCategory,
    next: Next,
    retry_after: Option<Duration>,
    /// The link is of no more use.
    drop_link: bool,
    /// PikPak has the copy in the drive but gives no link for it.
    useless_copy: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Trying again cannot help.
    Stop,
    /// Try again when the limit is over.
    AfterLimit,
    /// Try again at once: the next try takes another way.
    Now,
    /// Try again for as long as it takes.
    Wait,
    /// Try again, but not forever.
    WaitLimited,
    /// Try again a few times.
    WaitBriefly,
    /// The same, and then when the limit is over.
    WaitBrieflyThenForLimit,
    /// Try again at once if this try brought something, else like `WaitLimited`.
    AtOnce,
}

impl Downloader {
    pub fn new(
        links: Arc<dyn LinkSource>,
        store: Arc<Mutex<Store>>,
        http: Http,
        limits: Arc<Limits>,
        os: TargetOs,
    ) -> Self {
        Self {
            links,
            store,
            http,
            limits,
            os,
            waits: WAITS,
            limit_wait: |now, waited| {
                Duration::from_secs(u64::try_from(limit_wait(now, waited)).unwrap_or(0))
            },
            staging: None,
            is_remote: drive::is_remote,
        }
    }

    /// Keeps the unfinished files of network drives in `folder`, on this computer.
    pub fn with_staging(mut self, folder: PathBuf) -> Self {
        self.staging = Some(folder);
        self
    }

    /// Runs one attempt of a job whose options carry a PikPak file.
    pub async fn run(
        &self,
        job: &JobContext,
        options: JobOptions,
    ) -> Result<JobOutcome, JobFailure> {
        let Some(item) = options.pikpak.clone() else {
            return Err(failure(ErrorCategory::Unknown, "not a PikPak job"));
        };
        // These files have their own limit; a wait for PikPak never holds up other sites.
        job.sink.leave_slot();
        job.sink.set_details(details(&item));
        if !options.force_save
            && let Some(saved) = self.already_saved(&item.file_id)?
        {
            return Ok(already_saved_outcome(saved));
        }
        let log = Arc::new(Log::new(Arc::clone(&self.store), job.id.0, item.size));
        let mut attempt = Attempt {
            owner: self,
            job,
            options,
            item,
            account: None,
            offers: self.links.offers(),
            log: Arc::clone(&log),
        };
        match attempt.run().await {
            Ok(path) => {
                log.add(TransferEvent::Finished, None, String::new());
                Ok(JobOutcome {
                    output_path: Some(path.to_string_lossy().into_owned()),
                    ..JobOutcome::default()
                })
            }
            Err(End::Canceled) => {
                log.add(TransferEvent::Stopped, None, String::new());
                Err(failure(ErrorCategory::Unknown, "canceled"))
            }
            Err(End::AtLimit(trouble)) => Err(failure(trouble.category, trouble.message)),
            Err(End::Failed(error)) => {
                // The error that ended it usually has a line of its own already.
                let said = lock(&log.counts).last_error.as_ref() == Some(&error.message);
                let message = if said { "" } else { &error.message };
                log.add(TransferEvent::Stopped, None, message);
                Err(error)
            }
        }
    }

    /// The library's or the saved history's record of this file. Unlike other sites there
    /// is no search through the folder: PikPak file names carry no id.
    fn already_saved(&self, file_id: &str) -> Result<Option<AlreadySaved>, JobFailure> {
        let unreadable = |error: StoreError| {
            failure(
                ErrorCategory::Unknown,
                format!("could not query library: {error}"),
            )
        };
        let store = lock(&self.store);
        let recorded = match store
            .latest_library_item(SITE_NAME, file_id)
            .map_err(unreadable)?
        {
            Some(row) => Some((row.path, row.added_at)),
            None => store
                .saved_history_item(SITE_NAME, file_id)
                .map_err(unreadable)?
                .map(|entry| (entry.path, entry.saved_at)),
        };
        Ok(recorded.map(|(path, saved_at)| AlreadySaved {
            saved_at: Some(saved_at),
            file_missing: !Path::new(&path).is_file(),
            path,
        }))
    }

    fn record(&self, job: &JobContext, item: &PikPakItem, path: &Path) {
        let store = lock(&self.store);
        let job_id = i64::try_from(job.id.0)
            .ok()
            .filter(|id| store.get_job(*id).is_ok());
        let row = NewLibraryItem {
            job_id,
            site: Some(SITE_NAME.to_owned()),
            video_id: Some(item.file_id.clone()),
            url: Some(job.url.clone()),
            title: Some(item.title()),
            uploader: None,
            published_at: None,
            duration_s: item.duration_s.map(|seconds| seconds as f64),
            path: path.to_string_lossy().into_owned(),
            comments_path: None,
            size_bytes: i64::try_from(item.size).ok(),
        };
        if let Err(error) = store.add_library_item(row, unix_now()) {
            eprintln!("could not add downloaded file to library: {error}");
        }
    }
}

struct Attempt<'a> {
    owner: &'a Downloader,
    job: &'a JobContext,
    options: JobOptions,
    item: PikPakItem,
    /// The name of the account last downloaded with.
    account: Option<String>,
    offers: Option<watch::Receiver<()>>,
    log: Arc<Log>,
}

impl Attempt<'_> {
    async fn run(&mut self) -> Result<PathBuf, End> {
        let mut waited = 0;
        loop {
            let before = lock(&self.log.counts).transferred;
            let trouble = match self.run_until_the_limit().await {
                Err(End::AtLimit(trouble)) => trouble,
                end => return end,
            };
            if lock(&self.log.counts).transferred >= before + PROGRESS_BYTES {
                waited = 0;
            }
            if self.wait_for_the_limit(waited, &trouble).await? {
                waited += 1;
            }
        }
    }

    async fn run_until_the_limit(&mut self) -> Result<PathBuf, End> {
        let priority = if self.item.target.is_some() {
            Priority::Resume
        } else {
            Priority::New
        };
        let pass = self.enter(priority).await?;
        self.job.sink.set_retry(None);
        self.report_state(JobState::Probing);
        let part = self.open_part().await?;
        self.report_state(JobState::Downloading);
        self.report_progress(&part);

        let result = self.download(&part, pass).await;
        if result.is_err() && part.downloaded() == 0 {
            // Nothing to go on from, and the file takes up its full size on the disk.
            match blocking(move || part.abandon()).await {
                Ok(()) => self.forget_target(),
                Err(error) => eprintln!("could not remove an empty download: {error}"),
            }
        }
        result
    }

    /// Downloads, checks and names the file, for as long as trying again can help.
    async fn download(&mut self, part: &Arc<PartFile>, pass: Pass) -> Result<PathBuf, End> {
        let mut pass = Some(pass);
        let mut link: Option<Grant> = None;
        let mut fetched_before = false;
        let mut tuner = Tuner::new(self.owner.limits.connections());
        let mut mismatches = Mismatches::default();
        let mut in_a_row = 0;
        let mut stuck = 0;
        loop {
            let before = part.downloaded();
            let used_link = link.is_some();
            let trouble = match self
                .try_once(part, &mut link, &mut fetched_before, &mut tuner)
                .await
            {
                Ok(()) => {
                    // The account is free for others while the file is checked.
                    link = None;
                    match self.verify(part, &mut mismatches).await {
                        Ok(()) => break,
                        Err(trouble) => trouble,
                    }
                }
                Err(trouble) => trouble,
            };
            if self.job.cancel.is_cancelled() {
                return Err(End::Canceled);
            }
            self.log.add(
                TransferEvent::Error,
                trouble.http_status,
                trouble.message.clone(),
            );
            self.report_progress(part);
            let progressed = part.downloaded() >= before + PROGRESS_BYTES;
            if progressed {
                in_a_row = 0;
                stuck = 0;
            }
            if trouble.drop_link {
                link = None;
            }
            let most = match trouble.next {
                Next::Stop => return Err(trouble.into_end()),
                Next::AfterLimit => return Err(End::AtLimit(trouble)),
                Next::Now => continue,
                // A link that worked before has expired; only a new one that is refused too has
                // to wait.
                Next::AtOnce if progressed || used_link => continue,
                Next::AtOnce | Next::WaitLimited => Some(MAX_STUCK),
                Next::WaitBriefly | Next::WaitBrieflyThenForLimit => Some(MAX_WITHOUT_ROOM),
                Next::Wait => None,
            };
            in_a_row += 1;
            stuck = if most.is_some() { stuck + 1 } else { 0 };
            if most.is_some_and(|most| stuck >= most) {
                if matches!(trouble.next, Next::WaitBrieflyThenForLimit) {
                    let limit = "the other PikPak drives have no room".to_owned();
                    let limit = PikPakError::DailyLimit(limit);
                    return Err(End::AtLimit(Trouble::from_api(limit)));
                }
                if trouble.useless_copy {
                    self.remove_copy().await;
                }
                return Err(trouble.into_end());
            }
            // A link that fails twice in a row may point at a delivery server in trouble.
            if in_a_row >= 2 {
                link = None;
            }
            self.wait(in_a_row, &trouble, &mut pass).await?;
        }

        self.report_state(JobState::PostProcessing);
        let kept = self.item.target.clone().unwrap_or_default();
        let finished = Arc::clone(part);
        let staged = self.owner.staging.as_deref();
        let path = if staged.is_some_and(|folder| kept.starts_with(folder)) {
            check_destination(&self.options.dest_dir).await?;
            let (wanted, cancel) = (self.wanted()?, self.job.cancel.clone());
            blocking(move || target::deliver(&finished, &kept, &wanted, &cancel))
                .await
                .map_err(|error| disk_end("could not move the file to its folder", &error))?
                .ok_or(End::Canceled)?
        } else {
            blocking(move || {
                // Somebody may have put a file there while this one was downloading.
                let path = target::free_name(&kept);
                finished.finish(&path).map(|()| path)
            })
            .await
            .map_err(|error| disk_end("could not give the file its name", &error))?
        };
        self.forget_target();
        self.owner.record(self.job, &self.item, &path);
        self.remove_copy().await;
        Ok(path)
    }

    async fn enter(&self, priority: Priority) -> Result<Pass, End> {
        let gate = &self.owner.limits.gate;
        tokio::select! {
            pass = gate.enter(priority, self.job.id.0) => Ok(pass),
            () = self.job.cancel.cancelled() => Err(End::Canceled),
        }
    }

    /// Where the file is to be saved, if nothing is there yet.
    fn wanted(&self) -> Result<PathBuf, End> {
        target::target_path(
            &self.options.dest_dir,
            &self.item.folder,
            &self.item.name,
            self.owner.os,
        )
        .ok_or_else(|| {
            End::Failed(failure(
                ErrorCategory::Unknown,
                "the download folder's path is too long for this file",
            ))
        })
    }

    /// Opens the partial file, choosing where the file is saved the first time.
    async fn open_part(&mut self) -> Result<Arc<PartFile>, End> {
        if self.item.size == 0 {
            return Err(End::Failed(failure(
                ErrorCategory::Unavailable,
                "PikPak lists this file without a size",
            )));
        }
        // A saved path whose partial file is gone could belong to something else by now.
        let kept = self
            .item
            .target
            .take()
            .filter(|path| transfer::part_path(path).is_file());
        let path = match kept {
            Some(path) => path,
            None => {
                let wanted = self.wanted()?;
                check_destination(&self.options.dest_dir).await?;
                let (dest_dir, is_remote) = (self.options.dest_dir.clone(), self.owner.is_remote);
                let staged = self
                    .owner
                    .staging
                    .as_ref()
                    .map(|folder| folder.join(format!("pikpak-{}", self.job.id.0)));
                blocking(move || {
                    let staged = staged.filter(|_| is_remote(&dest_dir));
                    target::claim(&staged.unwrap_or(wanted))
                })
                .await
                .map_err(|error| disk_end("could not create the file", &error))?
            }
        };
        self.item.target = Some(path.clone());
        self.store_item();
        let (identity, size) = (
            format!(
                "{SITE_NAME}:{}:{}",
                self.item.file_id,
                self.item.hash.as_deref().unwrap_or_default()
            ),
            self.item.size,
        );
        let (part, opened) = blocking(move || PartFile::open(&path, &identity, size))
            .await
            .map_err(|error| disk_end("could not create the file", &error))?;
        let resumed = match opened {
            Opened::Fresh => 0,
            Opened::Resumed(bytes) => bytes,
        };
        self.log.at(resumed);
        self.log.add(TransferEvent::Started, None, String::new());
        Ok(Arc::new(part))
    }

    /// Gets a link if none is at hand and downloads until the file is complete or something
    /// goes wrong.
    async fn try_once(
        &mut self,
        part: &Arc<PartFile>,
        link: &mut Option<Grant>,
        fetched_before: &mut bool,
        tuner: &mut Tuner,
    ) -> Result<(), Trouble> {
        if part.is_complete() {
            return Ok(());
        }
        let fresh = match link.take() {
            Some(grant) if !expired(&grant.link) => grant,
            // The old one is dropped first: it keeps its account in use.
            old => {
                drop(old);
                let fresh = self.fetch_link().await?;
                if std::mem::replace(fetched_before, true) {
                    self.log.refreshed();
                }
                fresh
            }
        };
        let from_share = fresh.link.own_file_id.is_none();
        let url = link.insert(fresh).link.url.clone();

        let (http, part_file, cancel) = (
            self.owner.http.clone(),
            Arc::clone(part),
            self.job.cancel.clone(),
        );
        let (limits, log, sink) = (
            Arc::clone(&self.owner.limits),
            Arc::clone(&self.log),
            self.job.sink.clone(),
        );
        // PikPak's hash names the content; without one the server's ETag has to.
        let check_etag = self.item.hash.is_none();
        let mut own_tuner = tuner.clone();
        let size = part.size();
        let (result, used_tuner) = blocking(move || {
            let round = Round {
                http: &http,
                url: &url,
                check_etag,
                cancel: &cancel,
            };
            let (started, before) = (Instant::now(), part_file.downloaded());
            let result = transfer::run_round(
                &round,
                &part_file,
                &mut own_tuner,
                &|| limits.connections(),
                &mut |progress| report(&sink, size, progress),
                &mut |notice| match notice {
                    Notice::ConnectionLost(lost) => {
                        log.at(part_file.downloaded());
                        log.add(TransferEvent::Error, lost.http_status, lost.message);
                    }
                    Notice::NoRanges => {
                        log.at(0);
                        log.add(
                            TransferEvent::Restarted,
                            None,
                            "the server cannot continue a download",
                        );
                    }
                },
            );
            log.transferred(
                part_file.downloaded().saturating_sub(before),
                started.elapsed(),
            );
            log.at(part_file.downloaded());
            (result, own_tuner)
        })
        .await;
        *tuner = used_tuner;
        self.job.sink.set_transfer(None, None);
        result.map_err(|failure| {
            // Beyond this point the share serves nobody but its owner, whatever link it gives.
            // The bytes so far are the file's own, and a copy continues them.
            if failure.http_status == Some(416) && from_share && !self.item.share_is_short {
                self.item.share_is_short = true;
                self.store_item();
                return Trouble {
                    next: Next::Now,
                    ..Trouble::from_round(failure)
                };
            }
            if failure.kind == FailureKind::Replaced {
                part.restart();
                self.log.at(0);
                self.log
                    .add(TransferEvent::Restarted, None, failure.message.clone());
            }
            Trouble::from_round(failure)
        })
    }

    async fn fetch_link(&mut self) -> Result<Grant, Trouble> {
        // What is offered from here on may be news to this request.
        if let Some(offers) = &mut self.offers {
            offers.mark_unchanged();
        }
        let (links, item, cancel) = (
            Arc::clone(&self.owner.links),
            self.item.clone(),
            self.job.cancel.clone(),
        );
        // A request in flight cannot be interrupted, but a canceled job need not wait for it.
        let grant = tokio::select! {
            grant = blocking(move || links.link(&item, &cancel)) => grant,
            () = self.job.cancel.cancelled() => Err(PikPakError::Canceled),
        };
        let grant = match grant {
            Ok(grant) => grant,
            Err(error) => {
                if error == PikPakError::DriveFull {
                    return Err(self.after_full_drive().await);
                }
                return Err(Trouble::from_api(error));
            }
        };
        let link = &grant.link;
        if link.own_file_id.is_some() && link.own_file_id != self.item.own_file_id {
            // Remembered at once: the next link comes from the same copy.
            self.item.own_file_id.clone_from(&link.own_file_id);
            self.item.own_copied_at = link.own_copied_at;
            self.store_item();
        }
        if grant.account.is_some() && grant.account != self.account {
            self.account.clone_from(&grant.account);
            let name = grant.account.clone().unwrap_or_default();
            self.log.add(TransferEvent::Account, None, name);
        }
        Ok(grant)
    }

    /// A full drive gets room again when copies are deleted.
    async fn after_full_drive(&self) -> Trouble {
        let full = Trouble::from_api(PikPakError::DriveFull);
        let how = self.owner.limits.copies();
        if how != OwnCopies::Delete {
            return full;
        }
        let (links, item) = (Arc::clone(&self.owner.links), self.item.clone());
        let next = match blocking(move || links.make_room(&item, how)).await {
            Room::Made => Next::Now,
            Room::Later => Next::Wait,
            // PikPak may still be about to delete a copy: that is no reason to wait for a day.
            Room::AfterLimit => Next::WaitBrieflyThenForLimit,
            Room::None => Next::WaitBriefly,
        };
        Trouble { next, ..full }
    }

    /// Compares the complete file with the hash PikPak lists for it.
    async fn verify(
        &self,
        part: &Arc<PartFile>,
        mismatches: &mut Mismatches,
    ) -> Result<(), Trouble> {
        let Some(expected) = self.item.hash.clone() else {
            self.log
                .add(TransferEvent::Verified, None, "size only: no hash listed");
            return Ok(());
        };
        let path = self
            .item
            .target
            .as_deref()
            .map(transfer::part_path)
            .unwrap_or_default();
        let cancel = self.job.cancel.clone();
        let found = blocking(move || gcid::file_gcid(&path, &cancel))
            .await
            .map_err(|error| Trouble {
                category: disk_category(&error),
                next: Next::WaitLimited,
                ..Trouble::new(format!("could not read the file back: {error}"))
            })?;
        let Some(found) = found else {
            return Err(Trouble::new("canceled"));
        };
        if found.eq_ignore_ascii_case(&expected) {
            self.log.add(TransferEvent::Verified, None, String::new());
            return Ok(());
        }
        if mismatches.last.as_ref() == Some(&found) {
            // Two downloads with the same bytes: the transfer is sound and the listed hash
            // is of another kind.
            self.log.add(
                TransferEvent::Verified,
                None,
                "two downloads are identical, but the listed hash differs",
            );
            return Ok(());
        }
        mismatches.last = Some(found);
        mismatches.count += 1;
        part.restart();
        self.log.at(0);
        self.log.add(
            TransferEvent::Restarted,
            None,
            "the content did not match its hash",
        );
        Err(Trouble {
            next: if mismatches.count >= MAX_MISMATCHES {
                Next::Stop
            } else {
                Next::WaitLimited
            },
            drop_link: true,
            ..Trouble::new("the content did not match its hash")
        })
    }

    /// Waits before the next try, showing it in the job's row.
    async fn wait(
        &self,
        count: u32,
        trouble: &Trouble,
        pass: &mut Option<Pass>,
    ) -> Result<(), End> {
        let step = (count as usize - 1).min(self.owner.waits.len() - 1);
        let pause =
            self.owner.waits[step].max(trouble.retry_after.unwrap_or_default().min(LONGEST_WAIT));
        let leaves = pause > KEEP_PLACE.min(self.owner.waits[1]);
        let _started = leaves
            .then(|| pass.take())
            .flatten()
            .map(Pass::park)
            .filter(|_| count <= HOLDS_NEW_FILES);
        let mut shown = RetryWait {
            count,
            resume_at: unix_now() + i64::try_from(pause.as_secs()).unwrap_or(0),
            reason: trouble.message.clone(),
            category: trouble.category,
            http_status: trouble.http_status,
            queued: false,
        };
        self.job.sink.set_retry(Some(shown.clone()));
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = self.job.cancel.cancelled() => return Err(End::Canceled),
        }
        if pass.is_none() {
            shown.queued = true;
            self.job.sink.set_retry(Some(shown));
            *pass = Some(self.enter(Priority::Resume).await?);
        }
        self.job.sink.set_retry(None);
        self.log.retried();
        Ok(())
    }

    /// Waits, outside the gate, until the limit on downloads may be over. Whether the wait
    /// came to its end, and not to that of an account that can go on.
    async fn wait_for_the_limit(&mut self, waited: u32, trouble: &Trouble) -> Result<bool, End> {
        let now = unix_now();
        let pause = (self.owner.limit_wait)(now, waited);
        let until = SystemTime::now() + pause;
        let mut shown = RetryWait {
            count: waited + 1,
            resume_at: now + i64::try_from(pause.as_secs()).unwrap_or(0),
            reason: trouble.message.clone(),
            category: trouble.category,
            http_status: None,
            queued: false,
        };
        self.job.sink.set_retry(Some(shown.clone()));
        let mut to_the_end = true;
        while let Ok(left) = until.duration_since(SystemTime::now()) {
            if left.is_zero() {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(left.min(CLOCK_SLICE)) => {}
                () = offered(&mut self.offers) => {
                    to_the_end = false;
                    break;
                }
                () = self.job.cancel.cancelled() => return Err(End::Canceled),
            }
        }
        shown.queued = true;
        self.job.sink.set_retry(Some(shown));
        self.log.retried();
        Ok(to_the_end)
    }

    async fn remove_copy(&self) {
        let how = self.owner.limits.copies();
        let (links, item) = (Arc::clone(&self.owner.links), self.item.clone());
        if let Err(error) = blocking(move || links.let_go(&item, how)).await {
            // A copy left on the drive is no reason to fail, and it is tried again after the
            // next file and when the drive is full.
            self.log.add(
                TransferEvent::Error,
                None,
                format!("could not remove the copy on PikPak: {error}"),
            );
        }
    }

    /// Once there is no partial file: removing the row must not delete that of another job
    /// that has taken the name since.
    fn forget_target(&mut self) {
        self.item.target = None;
        self.store_item();
    }

    /// Keeps what this attempt found out for later ones.
    fn store_item(&mut self) {
        self.options.pikpak = Some(self.item.clone());
        match serde_json::to_value(&self.options) {
            Ok(options) => self.job.sink.set_options(options),
            Err(error) => eprintln!("could not serialize job options: {error}"),
        }
    }

    fn report_state(&self, state: JobState) {
        if let Err(error) = self.job.sink.set_state(state) {
            eprintln!("could not report a download's state: {error}");
        }
    }

    fn report_progress(&self, part: &PartFile) {
        self.job
            .sink
            .set_progress(Some(part.downloaded() as f64 / part.size() as f64));
    }
}

#[derive(Default)]
struct Mismatches {
    count: u32,
    last: Option<String>,
}

impl Trouble {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            http_status: None,
            category: ErrorCategory::Unknown,
            next: Next::Stop,
            retry_after: None,
            drop_link: false,
            useless_copy: false,
        }
    }

    fn from_api(error: PikPakError) -> Self {
        let (http_status, retry_after) = match &error {
            PikPakError::Http {
                status,
                retry_after_s,
            } => (Some(*status), retry_after_s.map(Duration::from_secs)),
            _ => (None, None),
        };
        let next = match &error {
            PikPakError::DailyLimit(_) => Next::AfterLimit,
            error if error.is_permanent() => Next::Stop,
            PikPakError::Network(_) | PikPakError::TooFrequent(_) | PikPakError::AccountInUse => {
                Next::Wait
            }
            PikPakError::Http {
                status: 408 | 429 | 500..=599,
                ..
            } => Next::Wait,
            _ => Next::WaitLimited,
        };
        Self {
            http_status,
            category: error.category(),
            next,
            retry_after,
            useless_copy: matches!(error, PikPakError::CopyWithoutLink(_)),
            ..Self::new(error.to_string())
        }
    }

    fn from_round(failure: RoundFailure) -> Self {
        let (category, next) = match failure.kind {
            FailureKind::LinkRefused => (ErrorCategory::Unavailable, Next::AtOnce),
            FailureKind::Transient => (ErrorCategory::Network, Next::Wait),
            FailureKind::Unexpected => (ErrorCategory::Network, Next::WaitLimited),
            FailureKind::ContentChanged | FailureKind::Replaced => {
                (ErrorCategory::Unavailable, Next::WaitLimited)
            }
            FailureKind::DiskFull => (ErrorCategory::DiskFull, Next::Stop),
            FailureKind::Disk => (ErrorCategory::Unknown, Next::WaitLimited),
            FailureKind::Canceled => (ErrorCategory::Unknown, Next::Stop),
        };
        Self {
            http_status: failure.http_status,
            category,
            next,
            retry_after: failure.retry_after_s.map(Duration::from_secs),
            drop_link: matches!(
                failure.kind,
                FailureKind::LinkRefused | FailureKind::Unexpected | FailureKind::ContentChanged
            ),
            ..Self::new(failure.message)
        }
    }

    fn into_end(self) -> End {
        End::Failed(failure(self.category, self.message))
    }
}

/// Writes the job's download record.
struct Log {
    store: Arc<Mutex<Store>>,
    job_id: Option<i64>,
    total: u64,
    counts: Mutex<Counts>,
}

#[derive(Default)]
struct Counts {
    downloaded: u64,
    retries: u32,
    link_refreshes: u32,
    transferred: u64,
    transferring: Duration,
    last_error: Option<String>,
}

impl Log {
    fn new(store: Arc<Mutex<Store>>, job_id: u64, total: u64) -> Self {
        Self {
            store,
            job_id: i64::try_from(job_id).ok(),
            total,
            counts: Mutex::default(),
        }
    }

    /// The file has this many bytes now.
    fn at(&self, downloaded: u64) {
        lock(&self.counts).downloaded = downloaded;
    }

    fn transferred(&self, bytes: u64, time: Duration) {
        let mut counts = lock(&self.counts);
        counts.transferred += bytes;
        counts.transferring += time;
    }

    fn refreshed(&self) {
        lock(&self.counts).link_refreshes += 1;
        self.add(TransferEvent::LinkRefreshed, None, String::new());
    }

    fn retried(&self) {
        lock(&self.counts).retries += 1;
        self.add(TransferEvent::Retry, None, String::new());
    }

    fn add(&self, kind: TransferEvent, http_status: Option<u16>, message: impl Into<String>) {
        let Some(job_id) = self.job_id else {
            return;
        };
        let message = message.into();
        let entry = {
            let mut counts = lock(&self.counts);
            if kind == TransferEvent::Error {
                counts.last_error = Some(message.clone());
            }
            let seconds = counts.transferring.as_secs_f64();
            TransferLogEntry {
                at: unix_now(),
                kind,
                http_status,
                message,
                downloaded_bytes: counts.downloaded,
                total_bytes: Some(self.total),
                retries: counts.retries,
                link_refreshes: counts.link_refreshes,
                bytes_per_s: (counts.transferred > 0 && seconds > 0.0)
                    .then(|| counts.transferred as f64 / seconds),
            }
        };
        if let Err(error) = lock(&self.store).add_transfer_log(job_id, &entry) {
            eprintln!("could not write a download record: {error}");
        }
    }
}

fn report(sink: &JobSink, size: u64, progress: Progress) {
    sink.set_progress(Some(progress.downloaded as f64 / size as f64));
    let eta = progress
        .bytes_per_s
        .filter(|speed| *speed >= 1.0)
        .map(|speed| size.saturating_sub(progress.downloaded) as f64 / speed);
    sink.set_transfer(progress.bytes_per_s, eta);
}

fn details(item: &PikPakItem) -> JobDetails {
    JobDetails {
        title: Some(item.title()),
        uploader: None,
        site: Some(SITE_NAME.to_owned()),
        published_at: None,
        duration_s: item.duration_s.map(|seconds| seconds as f64),
        thumbnail_url: item.thumbnail_url.clone(),
    }
}

/// Comes back when there is an offer; never if there cannot be one.
async fn offered(offers: &mut Option<watch::Receiver<()>>) {
    if let Some(offers) = offers
        && offers.changed().await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

fn expired(link: &DownloadLink) -> bool {
    link.expires_at
        .is_some_and(|at| at - LINK_MARGIN_S <= unix_now())
}

fn failure(category: ErrorCategory, message: impl Into<String>) -> JobFailure {
    JobFailure {
        category,
        message: message.into(),
    }
}

fn disk_category(error: &std::io::Error) -> ErrorCategory {
    if transfer::is_disk_full(error) {
        ErrorCategory::DiskFull
    } else {
        ErrorCategory::Unknown
    }
}

/// Fails when the folder to save in is not there and cannot be made.
async fn check_destination(folder: &Path) -> Result<(), End> {
    let folder = folder.to_owned();
    blocking(move || make_destination(&folder))
        .await
        .map_err(End::Failed)
}

fn disk_end(what: &str, error: &std::io::Error) -> End {
    End::Failed(failure(disk_category(error), format!("{what}: {error}")))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs blocking work on its own thread; a panic there goes on here and ends the job.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        // Only a runtime that shuts down drops blocking work; nothing polls this afterwards.
        Err(_) => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
