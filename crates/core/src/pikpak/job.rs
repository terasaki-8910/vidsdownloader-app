//! One queued PikPak file from start to end: get a link, download, try again as long as
//! trying can help, check the content, record it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::gate::{Gate, Pass, Priority};
use super::{
    DownloadLink, OwnCopies, PikPakClient, PikPakError, PikPakItem, SITE_NAME, gcid, target,
};
use crate::cookie_jar::unix_now;
use crate::executor::{JobOptions, already_saved_outcome};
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
/// Complete downloads whose content does not match before the job gives up.
const MAX_MISMATCHES: u32 = 3;
/// Connections of all PikPak files together.
const MAX_CONNECTIONS: u32 = 16;
/// A link is not used in its last minute.
const LINK_MARGIN_S: i64 = 60;

/// Where links come from: the PikPak client, or a stand-in for it in tests. Calls block.
pub trait LinkSource: Send + Sync + 'static {
    /// A URL that serves the complete file.
    fn link(&self, item: &PikPakItem, cancel: &CancelToken) -> Result<DownloadLink, PikPakError>;
    /// Moves the copy the app made on the user's drive to that drive's trash, or deletes it.
    fn discard_own_copy(&self, item: &PikPakItem, forever: bool) -> Result<(), PikPakError>;
}

impl LinkSource for PikPakClient {
    fn link(&self, item: &PikPakItem, cancel: &CancelToken) -> Result<DownloadLink, PikPakError> {
        Self::link(self, item, cancel)
    }

    fn discard_own_copy(&self, item: &PikPakItem, forever: bool) -> Result<(), PikPakError> {
        Self::discard_own_copy(self, item, forever)
    }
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

    fn copies(&self) -> OwnCopies {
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
    /// Copies on the user's drive that running jobs download from.
    copies_in_use: Arc<AtomicUsize>,
    os: TargetOs,
    waits: [Duration; 5],
}

/// Counts a job's copy among those in use for as long as the job runs.
struct CopyInUse(Arc<AtomicUsize>);

impl CopyInUse {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(count))
    }
}

impl Drop for CopyInUse {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Why an attempt of a job ends without the file.
enum End {
    /// The queue ends the job as canceled whatever is returned.
    Canceled,
    Failed(JobFailure),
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Trying again cannot help.
    Stop,
    /// Try again at once: the next try takes another way.
    Now,
    /// Try again for as long as it takes.
    Wait,
    /// Try again, but not forever.
    WaitLimited,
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
            copies_in_use: Arc::default(),
            os,
            waits: WAITS,
        }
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
        let copy = item
            .own_file_id
            .is_some()
            .then(|| CopyInUse::new(&self.copies_in_use));
        let mut attempt = Attempt {
            owner: self,
            job,
            options,
            item,
            copy,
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
    copy: Option<CopyInUse>,
    log: Arc<Log>,
}

impl Attempt<'_> {
    async fn run(&mut self) -> Result<PathBuf, End> {
        let priority = if self.item.target.is_some() {
            Priority::Resume
        } else {
            Priority::New
        };
        let pass = self.enter(priority).await?;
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
        let mut link: Option<DownloadLink> = None;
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
                Ok(()) => match self.verify(part, &mut mismatches).await {
                    Ok(()) => break,
                    Err(trouble) => trouble,
                },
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
            let limited = match trouble.next {
                Next::Stop => return Err(trouble.into_end()),
                Next::Now => continue,
                // A link that worked before has expired; only a new one that is refused too has
                // to wait.
                Next::AtOnce if progressed || used_link => continue,
                Next::AtOnce | Next::WaitLimited => true,
                Next::Wait => false,
            };
            in_a_row += 1;
            stuck = if limited { stuck + 1 } else { 0 };
            if stuck >= MAX_STUCK {
                return Err(trouble.into_end());
            }
            // A link that fails twice in a row may point at a delivery server in trouble.
            if in_a_row >= 2 {
                link = None;
            }
            self.wait(in_a_row, &trouble, &mut pass).await?;
        }

        self.report_state(JobState::PostProcessing);
        let wanted = self.item.target.clone().unwrap_or_default();
        let finished = Arc::clone(part);
        let path = blocking(move || {
            // Somebody may have put a file there while this one was downloading.
            let path = target::free_name(&wanted);
            finished.finish(&path).map(|()| path)
        })
        .await
        .map_err(|error| disk_end("could not give the file its name", &error))?;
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
                let wanted = target::target_path(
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
                })?;
                blocking(move || target::claim(&wanted))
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
        link: &mut Option<DownloadLink>,
        fetched_before: &mut bool,
        tuner: &mut Tuner,
    ) -> Result<(), Trouble> {
        if part.is_complete() {
            return Ok(());
        }
        let fresh = match link.take() {
            Some(link) if !expired(&link) => link,
            _ => {
                let fresh = self.fetch_link().await?;
                if std::mem::replace(fetched_before, true) {
                    self.log.refreshed();
                }
                fresh
            }
        };
        let from_share = fresh.own_file_id.is_none();
        let url = link.insert(fresh).url.clone();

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

    async fn fetch_link(&mut self) -> Result<DownloadLink, Trouble> {
        let (links, item, cancel) = (
            Arc::clone(&self.owner.links),
            self.item.clone(),
            self.job.cancel.clone(),
        );
        // A request in flight cannot be interrupted, but a canceled job need not wait for it.
        let link = tokio::select! {
            link = blocking(move || links.link(&item, &cancel)) => link,
            () = self.job.cancel.cancelled() => Err(PikPakError::Canceled),
        }
        .map_err(|error| {
            let full = error == PikPakError::DriveFull;
            let mut trouble = Trouble::from_api(error);
            if full {
                trouble.next = self.after_full_drive();
            }
            trouble
        })?;
        if link.own_file_id.is_some() && self.copy.is_none() {
            self.copy = Some(CopyInUse::new(&self.owner.copies_in_use));
        }
        if link.own_file_id.is_some() && link.own_file_id != self.item.own_file_id {
            // Remembered at once: the next link comes from the same copy.
            self.item.own_file_id.clone_from(&link.own_file_id);
            self.item.own_copied_at = link.own_copied_at;
            self.store_item();
        }
        Ok(link)
    }

    /// A full drive gets room again when copies are deleted once their files are saved.
    fn after_full_drive(&self) -> Next {
        if self.owner.limits.copies() != OwnCopies::Delete {
            return Next::Stop;
        }
        let in_use = self.owner.copies_in_use.load(Ordering::Relaxed);
        if in_use > usize::from(self.copy.is_some()) {
            Next::Wait
        } else {
            // The last copy may have been deleted since the drive was found full.
            Next::WaitLimited
        }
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

    async fn remove_copy(&self) {
        let copies = self.owner.limits.copies();
        if self.item.own_file_id.is_none() || copies == OwnCopies::Keep {
            return;
        }
        let (links, item) = (Arc::clone(&self.owner.links), self.item.clone());
        let forever = copies == OwnCopies::Delete;
        if let Err(error) = blocking(move || links.discard_own_copy(&item, forever)).await {
            // The file is saved; a copy left on the drive is no reason to fail.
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
            error if error.is_permanent() => Next::Stop,
            PikPakError::Network(_) => Next::Wait,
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
