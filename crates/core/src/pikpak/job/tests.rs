//! Whole jobs in a real queue, against a delivery server and a link source that fail on
//! purpose.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use super::super::Accounts;
use super::super::FileKind;
use super::super::copies_tests::{FakeDrive, NAMES};
use super::*;
use crate::args::{Cookies, Embed, Preset};
use crate::comments::AssSettings;
use crate::naming::NameTemplate;
use crate::queue::{JobExecutor, JobId, JobView, Queue};
use crate::transfer::test_server::{Answer, Request, Server, content};

const MIB: usize = 1024 * 1024;

/// Longer than an answer about the allowance is used.
const SHORT_DAY: fn(i64, u32) -> Duration = |_, _| Duration::from_millis(100);
const REAL_DAY: fn(i64, u32) -> Duration = |_, _| Duration::from_secs(3600);

type Links = Box<dyn FnMut(&PikPakItem) -> Result<DownloadLink, PikPakError> + Send>;

/// Hands out links from a closure and counts them.
struct FakeLinks {
    next: Mutex<Links>,
    asked: AtomicUsize,
    /// Copies let go of, and what was to happen to them.
    let_go: Mutex<Vec<(String, OwnCopies)>>,
    /// The copies links were handed out for.
    given: Mutex<Vec<String>>,
}

impl LinkSource for FakeLinks {
    fn link(&self, item: &PikPakItem, _: &CancelToken) -> Result<Grant, PikPakError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let link = (self.next.lock().unwrap())(item)?;
        let copy = link.own_file_id.clone();
        self.given.lock().unwrap().extend(copy);
        Ok(link.into())
    }

    fn let_go(&self, item: &PikPakItem, how: OwnCopies) -> Result<(), PikPakError> {
        let id = item.own_file_id.clone().unwrap_or_default();
        self.let_go.lock().unwrap().push((id, how));
        Ok(())
    }

    fn make_room(&self, _: &PikPakItem, _: OwnCopies) -> Room {
        let gone = self.let_go.lock().unwrap();
        let there = |id: &String| !gone.iter().any(|(copy, _)| copy == id);
        if self.given.lock().unwrap().iter().any(there) {
            Room::Later
        } else {
            Room::None
        }
    }

    fn offers(&self) -> Option<watch::Receiver<()>> {
        None
    }
}

struct Runner(Downloader);

impl JobExecutor for Runner {
    async fn run(&self, job: JobContext) -> Result<JobOutcome, JobFailure> {
        let options = serde_json::from_value(job.options.clone()).unwrap();
        self.0.run(&job, options).await
    }
}

struct World {
    dir: tempfile::TempDir,
    store: Arc<Mutex<Store>>,
    links: Arc<FakeLinks>,
    limits: Arc<Limits>,
    queue: Queue<Runner>,
}

fn plain(url: String) -> Result<DownloadLink, PikPakError> {
    Ok(DownloadLink {
        url,
        own_file_id: None,
        own_copied_at: None,
        expires_at: None,
    })
}

fn from_copy(url: String, own_file_id: &str) -> Result<DownloadLink, PikPakError> {
    Ok(DownloadLink {
        url,
        own_file_id: Some(own_file_id.to_owned()),
        own_copied_at: Some(1_900_000_000),
        expires_at: None,
    })
}

impl World {
    fn new(
        links: impl FnMut(&PikPakItem) -> Result<DownloadLink, PikPakError> + Send + 'static,
    ) -> Self {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        Self::with_store(tempfile::tempdir().unwrap(), store, links)
    }

    fn with_store(
        dir: tempfile::TempDir,
        store: Arc<Mutex<Store>>,
        links: impl FnMut(&PikPakItem) -> Result<DownloadLink, PikPakError> + Send + 'static,
    ) -> Self {
        let links = Arc::new(FakeLinks {
            next: Mutex::new(Box::new(links)),
            asked: AtomicUsize::new(0),
            let_go: Mutex::default(),
            given: Mutex::default(),
        });
        let source = Arc::clone(&links) as Arc<dyn LinkSource>;
        Self::with_source(dir, store, source, links, SHORT_DAY)
    }

    /// Everything below a folder named `drive` is taken for a network drive.
    fn with_network_drive(url: String) -> Self {
        let links = Arc::new(FakeLinks {
            next: Mutex::new(Box::new(move |_| plain(url.clone()))),
            asked: AtomicUsize::new(0),
            let_go: Mutex::default(),
            given: Mutex::default(),
        });
        let source = Arc::clone(&links) as Arc<dyn LinkSource>;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        Self::with_downloader(
            tempfile::tempdir().unwrap(),
            store,
            source,
            links,
            SHORT_DAY,
            |dir, mut downloader| {
                downloader.is_remote = |folder| folder.ends_with("drive");
                downloader.with_staging(dir.join("partial"))
            },
        )
    }

    /// Jobs whose links come from `source`; `links` is what the tests look at.
    fn with_source(
        dir: tempfile::TempDir,
        store: Arc<Mutex<Store>>,
        source: Arc<dyn LinkSource>,
        links: Arc<FakeLinks>,
        limit_wait: fn(i64, u32) -> Duration,
    ) -> Self {
        Self::with_downloader(dir, store, source, links, limit_wait, |_, downloader| {
            downloader
        })
    }

    fn with_downloader(
        dir: tempfile::TempDir,
        store: Arc<Mutex<Store>>,
        source: Arc<dyn LinkSource>,
        links: Arc<FakeLinks>,
        limit_wait: fn(i64, u32) -> Duration,
        change: impl FnOnce(&Path, Downloader) -> Downloader,
    ) -> Self {
        let limits = Arc::new(Limits::new(2, 2, OwnCopies::Keep));
        let mut downloader = Downloader::new(
            source,
            Arc::clone(&store),
            Http::with_read_timeout("test", Vec::new(), Duration::from_secs(2)),
            Arc::clone(&limits),
            TargetOs::Windows,
        );
        downloader.waits = [10, 20, 30, 40, 50].map(Duration::from_millis);
        downloader.limit_wait = limit_wait;
        let downloader = change(dir.path(), downloader);
        let queue = Queue::with_store(Runner(downloader), 1, Arc::clone(&store));
        Self {
            dir,
            store,
            links,
            limits,
            queue,
        }
    }

    fn enqueue(&self, item: PikPakItem) -> JobId {
        self.queue
            .enqueue("https://mypikpak.com/s/VOshare", self.options(item))
    }

    fn options(&self, item: PikPakItem) -> serde_json::Value {
        serde_json::to_value(JobOptions {
            dest_dir: self.dir.path().to_owned(),
            template: NameTemplate {
                folders: Vec::new(),
                file: Vec::new(),
            },
            tz_offset_seconds: 0,
            site_name: None,
            preset: Preset::Best,
            avoid_av1: false,
            embed: Embed {
                metadata: false,
                thumbnail: false,
                subtitles: false,
                chapters: false,
                keep_subtitle_files: false,
                subtitle_langs: Vec::new(),
            },
            comments: false,
            ass: AssSettings::default(),
            cookies: Cookies::None,
            filter: None,
            playlist_item: None,
            force_save: false,
            page_images: None,
            page_media: None,
            page_media_choices: Vec::new(),
            pikpak: Some(item),
            cookie_domains: Vec::new(),
        })
        .unwrap()
    }

    fn job(&self, id: JobId) -> JobView {
        self.queue
            .snapshot()
            .into_iter()
            .find(|job| job.id == id)
            .unwrap()
    }

    async fn ended(&self, id: JobId) -> JobView {
        self.until(id, |job| {
            matches!(
                job.state,
                JobState::Done | JobState::Failed | JobState::Canceled
            )
        })
        .await
    }

    async fn until(&self, id: JobId, reached: impl Fn(&JobView) -> bool) -> JobView {
        // By the clock: a sleep of 5 ms takes three times as long on Windows as on macOS.
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let job = self.job(id);
            if reached(&job) {
                return job;
            }
            let said = || -> Vec<_> {
                let log = self.log(id).into_iter();
                log.map(|entry| (entry.kind, entry.message)).collect()
            };
            assert!(Instant::now() < end, "stayed at {job:?}: {:?}", said());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn log(&self, id: JobId) -> Vec<TransferLogEntry> {
        lock(&self.store).transfer_log(id.0 as i64).unwrap()
    }

    fn kinds(&self, id: JobId) -> Vec<TransferEvent> {
        self.log(id).into_iter().map(|entry| entry.kind).collect()
    }

    fn stored_item(&self, id: JobId) -> PikPakItem {
        let job = lock(&self.store).get_job(id.0 as i64).unwrap();
        let options: JobOptions = serde_json::from_value(job.options_json).unwrap();
        options.pikpak.unwrap()
    }

    fn stored_target(&self, id: JobId) -> Option<PathBuf> {
        self.stored_item(id).target
    }

    fn asked(&self) -> usize {
        self.links.asked.load(Ordering::SeqCst)
    }
}

fn hash_of(data: &[u8]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    std::fs::write(&path, data).unwrap();
    gcid::file_gcid(&path, &CancelToken::new())
        .unwrap()
        .unwrap()
}

fn item(id: &str, data: &[u8]) -> PikPakItem {
    PikPakItem {
        share_id: "VOshare".to_owned(),
        file_id: id.to_owned(),
        name: format!("{id}.mp4"),
        folder: vec!["PikPak".to_owned(), "共有".to_owned(), "a: b".to_owned()],
        folder_ids: vec!["VOfolder".to_owned()],
        size: data.len() as u64,
        hash: Some(hash_of(data)),
        kind: FileKind::Video,
        thumbnail_url: None,
        duration_s: Some(12),
        pass_code: None,
        own_file_id: None,
        own_copied_at: None,
        share_is_short: false,
        target: None,
    }
}

fn files_below(folder: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_below(&path));
        } else {
            files.push(path);
        }
    }
    files
}

fn serving(data: &Arc<Vec<u8>>) -> Server {
    let data = Arc::clone(data);
    Server::start(move |request| Answer::range(&data, request.range))
}

fn failure_of(job: &JobView) -> &JobFailure {
    job.error.as_ref().expect("the job failed")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_saved_in_the_shares_folders_and_recorded() {
    let data = content(3 * MIB + 5);
    let server = serving(&data);
    let url = server.url.clone();
    let world = World::new(move |_| plain(url.clone()));
    let id = world.enqueue(item("one", &data));
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    let path = PathBuf::from(job.outcome.unwrap().output_path.unwrap());
    assert_eq!(
        path,
        world
            .dir
            .path()
            .join("PikPak")
            .join("共有")
            .join("a： b")
            .join("one.mp4")
    );
    assert!(std::fs::read(&path).unwrap() == *data);
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
    assert_eq!(
        world.kinds(id),
        [
            TransferEvent::Started,
            TransferEvent::Verified,
            TransferEvent::Finished
        ]
    );
    let row = lock(&world.store)
        .latest_library_item(SITE_NAME, "one")
        .unwrap()
        .unwrap();
    assert_eq!(row.title.as_deref(), Some("one"));
    assert_eq!(row.size_bytes, Some(data.len() as i64));

    // The same file again: skipped without a link.
    let again = world.enqueue(item("one", &data));
    let job = world.ended(again).await;
    assert!(job.outcome.unwrap().already_saved.is_some());
    assert_eq!(world.asked(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_connections_and_dead_links_do_not_lose_the_file_or_its_bytes() {
    let data = content(20 * MIB);
    let served = Arc::clone(&data);
    let sent = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&sent);
    let server = Server::start(move |request: &Request| {
        // Every link dies after one answer, and every second answer breaks off.
        let link: usize = request.path[2..].parse().unwrap();
        if link.is_multiple_of(3) {
            return Answer::status(403);
        }
        let mut answer = Answer::range(&served, request.range);
        if link % 3 == 1 {
            let bytes = answer.body.len().min(3 * MIB);
            answer = answer.cut_after(bytes);
        }
        counted.fetch_add(
            answer.cut_after.unwrap_or(answer.body.len()),
            Ordering::SeqCst,
        );
        answer
    });
    let (url, mut number) = (server.url.clone(), 0);
    let world = World::new(move |_| {
        number += 1;
        plain(format!("{url}/l{number}"))
    });
    world.limits.set(1, 1, OwnCopies::Keep);
    let id = world.enqueue(item("one", &data));
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert!(std::fs::read(job.outcome.unwrap().output_path.unwrap()).unwrap() == *data);
    // Bytes a broken connection had already delivered are not asked for again. What it had
    // sent but the reader had not taken can be: allow for one socket buffer per break.
    assert!(sent.load(Ordering::SeqCst) < data.len() + 4 * MIB);
    let last = world.log(id).pop().unwrap();
    assert!(last.retries > 0 || last.link_refreshes > 0, "{last:?}");
    assert_eq!(last.downloaded_bytes, data.len() as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn network_trouble_is_retried_without_an_end_and_shown() {
    let data = content(1000);
    let server = serving(&data);
    let mut failures = 25;
    let url = server.url.clone();
    let world = World::new(move |_| {
        if failures > 0 {
            failures -= 1;
            return Err(PikPakError::Network("the connection failed".to_owned()));
        }
        plain(url.clone())
    });
    let id = world.enqueue(item("one", &data));
    let waiting = world
        .until(id, |job| {
            job.retry.as_ref().is_some_and(|retry| retry.count >= 3)
        })
        .await;
    assert!(
        waiting
            .retry
            .unwrap()
            .reason
            .contains("the connection failed")
    );
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done);
    assert_eq!(job.retry, None);
    assert_eq!(world.log(id).pop().unwrap().retries, 25);
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_only_the_user_can_mend_end_the_job_at_once() {
    let data = content(1000);
    for (error, category) in [
        (
            PikPakError::LoginRequired {
                preview_bytes: Some(5),
            },
            ErrorCategory::LoginRequired,
        ),
        (PikPakError::DriveFull, ErrorCategory::DriveFull),
        (PikPakError::FileGone, ErrorCategory::Unavailable),
    ] {
        let said = error.clone();
        let world = World::new(move |_| Err(said.clone()));
        let id = world.enqueue(item("one", &data));
        let job = world.ended(id).await;
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(failure_of(&job).category, category);
        assert_eq!(world.asked(), 1, "{error}");
        assert_eq!(files_below(world.dir.path()), Vec::<PathBuf>::new());
        assert_eq!(world.stored_target(id), None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_that_never_gets_a_link_is_given_back_when_the_job_ends() {
    let world = World::new(|_| Err(PikPakError::CopyWithoutLink("STATUS_SENSITIVE".to_owned())));
    world.limits.set(2, 2, OwnCopies::Delete);
    let id = world.enqueue(item("one", &content(1000)));
    let job = world.ended(id).await;
    assert!(failure_of(&job).message.contains("STATUS_SENSITIVE"));
    assert_eq!(world.asked(), 8);
    assert_eq!(world.links.let_go.lock().unwrap().len(), 1);
}

/// Removing a row deletes the partial file its job names, so a row must not go on naming a
/// path that another job may have taken since.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_job_with_a_partial_file_keeps_its_path() {
    let data = content(3 * MIB);
    let whole = serving(&data);
    let url = whole.url.clone();
    let world = World::new(move |_| plain(url.clone()));
    let id = world.enqueue(item("one", &data));
    assert_eq!(world.ended(id).await.state, JobState::Done);
    assert_eq!(world.stored_target(id), None);

    // Two of three MiB arrive, then the link stops working for good.
    let source = Arc::clone(&data);
    let answered = AtomicUsize::new(0);
    let half = Server::start(move |request| {
        if answered.fetch_add(1, Ordering::SeqCst) == 0 {
            Answer::range(&source, request.range).cut_after(2 * MIB)
        } else {
            Answer::status(403)
        }
    });
    let url = half.url.clone();
    let world = World::new(move |_| plain(url.clone()));
    let id = world.enqueue(item("one", &data));
    assert_eq!(world.ended(id).await.state, JobState::Failed);
    let target = world.stored_target(id).expect("the bytes are kept");
    assert!(transfer::part_path(&target).is_file());
}

/// What is on a network drive is sent to its server, so only complete files go there.
#[tokio::test(flavor = "multi_thread")]
async fn an_unfinished_file_is_not_put_on_a_network_drive() {
    let data = content(3 * MIB + 5);
    let source = Arc::clone(&data);
    let answered = AtomicUsize::new(0);
    let server = Server::start(
        move |request| match answered.fetch_add(1, Ordering::SeqCst) {
            0 => Answer::range(&source, request.range).cut_after(2 * MIB),
            1..30 => Answer::status(403),
            _ => Answer::range(&source, request.range),
        },
    );
    let world = World::with_network_drive(server.url.clone());
    let (drive, partial) = (
        world.dir.path().join("drive"),
        world.dir.path().join("partial"),
    );
    let away = world.dir.path().join("away");
    let mut options = world.options(item("one", &data));
    options["dest_dir"] = serde_json::json!(drive);
    let id = world
        .queue
        .enqueue("https://mypikpak.com/s/VOshare", options);
    assert_eq!(world.ended(id).await.state, JobState::Failed);
    let kept = world.stored_target(id).expect("the bytes are kept");
    assert!(kept.starts_with(&partial) && transfer::part_path(&kept).is_file());
    assert_eq!(std::fs::read_dir(&drive).unwrap().count(), 0);

    // The rest arrives while the drive is away: the complete file waits on this computer.
    std::fs::rename(&drive, &away).unwrap();
    std::fs::write(&drive, b"").unwrap();
    for _ in 0..40 {
        world.queue.retry(id).unwrap();
        let job = world.ended(id).await;
        if failure_of(&job).category == ErrorCategory::DestinationMissing {
            break;
        }
    }
    assert_eq!(
        failure_of(&world.job(id)).category,
        ErrorCategory::DestinationMissing
    );
    assert_eq!(world.stored_target(id), Some(kept));

    // Back again: it is moved there without another download.
    std::fs::remove_file(&drive).unwrap();
    std::fs::rename(&away, &drive).unwrap();
    let requests = server.requests();
    world.queue.retry(id).unwrap();
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert_eq!(server.requests(), requests);
    let path = PathBuf::from(job.outcome.unwrap().output_path.unwrap());
    assert!(path.starts_with(&drive) && path.ends_with("a： b/one.mp4"));
    assert!(std::fs::read(&path).unwrap() == *data);
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
    assert_eq!(std::fs::read_dir(&partial).unwrap().count(), 0);
    assert_eq!(world.stored_target(id), None);
}

/// A network drive that is not connected: the job says so, and what was downloaded to it is
/// gone on with once it is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_on_after_its_drive_was_away() {
    let data = content(3 * MIB);
    let source = Arc::clone(&data);
    let answered = AtomicUsize::new(0);
    let server = Server::start(move |request| {
        if answered.fetch_add(1, Ordering::SeqCst) == 0 {
            Answer::range(&source, request.range).cut_after(2 * MIB)
        } else if answered.load(Ordering::SeqCst) < 30 {
            Answer::status(403)
        } else {
            Answer::range(&source, request.range)
        }
    });
    let url = server.url.clone();
    let world = World::new(move |_| plain(url.clone()));
    let (drive, away) = (
        world.dir.path().join("drive"),
        world.dir.path().join("away"),
    );
    let mut options = world.options(item("one", &data));
    options["dest_dir"] = serde_json::json!(drive);
    let id = world
        .queue
        .enqueue("https://mypikpak.com/s/VOshare", options);
    assert_eq!(world.ended(id).await.state, JobState::Failed);
    let target = world.stored_target(id).expect("the bytes are kept");
    assert!(target.starts_with(&drive));

    // A file in the drive's place, so nothing can be made there.
    std::fs::rename(&drive, &away).unwrap();
    std::fs::write(&drive, b"").unwrap();
    world.queue.retry(id).unwrap();
    let job = world.ended(id).await;
    assert_eq!(failure_of(&job).category, ErrorCategory::DestinationMissing);
    assert_eq!(world.stored_target(id), Some(target.clone()));

    std::fs::remove_file(&drive).unwrap();
    std::fs::rename(&away, &drive).unwrap();
    for _ in 0..40 {
        world.queue.retry(id).unwrap();
        if world.ended(id).await.state == JobState::Done {
            break;
        }
    }
    assert!(std::fs::read(&target).unwrap() == *data);
    assert_eq!(
        std::fs::read_dir(target.parent().unwrap()).unwrap().count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_expired_while_waiting_is_replaced_at_once() {
    let data = content(3 * MIB);
    let source = Arc::clone(&data);
    let answered = AtomicUsize::new(0);
    // The connection drops, and by the time it is tried again the link is too old.
    let old = Server::start(move |request| {
        if answered.fetch_add(1, Ordering::SeqCst) == 0 {
            Answer::range(&source, request.range).cut_after(2 * MIB)
        } else {
            Answer::status(403)
        }
    });
    let new = serving(&data);
    let mut urls = VecDeque::from([old.url.clone(), new.url.clone()]);
    let world = World::new(move |_| plain(urls.pop_front().expect("two links are enough")));
    let id = world.enqueue(item("one", &data));
    assert_eq!(world.ended(id).await.state, JobState::Done);
    let kinds = world.kinds(id);
    let refused = world
        .log(id)
        .iter()
        .position(|entry| entry.http_status == Some(403))
        .unwrap();
    assert_eq!(
        kinds[refused + 1],
        TransferEvent::LinkRefreshed,
        "{kinds:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn links_that_are_always_refused_do_not_loop_forever() {
    let data = content(1000);
    let server = Server::start(|_| Answer::status(403));
    let url = server.url.clone();
    let world = World::new(move |_| plain(url.clone()));
    let id = world.enqueue(item("one", &data));
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(failure_of(&job).message, "the server answered HTTP 403");
    assert_eq!(world.asked(), MAX_STUCK as usize);
    let last = world.log(id).pop().unwrap();
    assert_eq!(last.kind, TransferEvent::Stopped);
    assert_eq!(last.link_refreshes, MAX_STUCK - 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_failing_file_does_not_hold_up_the_others() {
    let data = content(1000);
    let server = serving(&data);
    let url = server.url.clone();
    let world = World::new(move |item| match item.file_id.as_str() {
        "bad" => Err(PikPakError::Http {
            status: 503,
            retry_after_s: None,
        }),
        _ => plain(url.clone()),
    });
    world.limits.set(1, 1, OwnCopies::Keep);
    let bad = world.enqueue(item("bad", &data));
    let good: Vec<_> = (0..4)
        .map(|number| world.enqueue(item(&format!("good{number}"), &data)))
        .collect();
    for id in good {
        assert_eq!(world.ended(id).await.state, JobState::Done);
    }
    assert!(!matches!(
        world.job(bad).state,
        JobState::Failed | JobState::Done
    ));
    world.queue.cancel(bad).unwrap();
    assert_eq!(world.ended(bad).await.state, JobState::Canceled);
    assert_eq!(world.kinds(bad).pop(), Some(TransferEvent::Stopped));
}

/// Files in trouble must get on with what they have, not hand their places to ever more new
/// files that then stop half way too.
#[tokio::test(flavor = "multi_thread")]
async fn files_in_trouble_go_on_before_many_new_ones_start() {
    let data = content(1000);
    let server = serving(&data);
    let url = server.url.clone();
    let tries = Arc::new(Mutex::new(Vec::<(String, u32)>::new()));
    let seen = Arc::clone(&tries);
    let world = World::new(move |item| {
        let mut tries = tries.lock().unwrap();
        let at = tries.iter().position(|(id, _)| *id == item.file_id);
        let at = at.unwrap_or_else(|| {
            tries.push((item.file_id.clone(), 0));
            tries.len() - 1
        });
        tries[at].1 += 1;
        if tries[at].1 <= 6 {
            return Err(PikPakError::Network("the connection failed".to_owned()));
        }
        plain(url.clone())
    });
    world.limits.set(1, 1, OwnCopies::Keep);
    let ids: Vec<_> = (0..6)
        .map(|number| world.enqueue(item(&format!("file{number}"), &data)))
        .collect();
    assert_eq!(world.ended(ids[0]).await.state, JobState::Done);
    let started = seen.lock().unwrap().len();
    assert!(
        started <= 3,
        "{started} files were started before one was done"
    );
    for id in ids {
        assert_eq!(world.ended(id).await.state, JobState::Done);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_never_get_better_do_not_stop_the_queue_for_good() {
    let data = content(1000);
    let server = serving(&data);
    let url = server.url.clone();
    let world = World::new(move |item| {
        if item.file_id.starts_with("bad") {
            return Err(PikPakError::Network("the connection failed".to_owned()));
        }
        plain(url.clone())
    });
    world.limits.set(1, 1, OwnCopies::Keep);
    for number in 0..3 {
        world.enqueue(item(&format!("bad{number}"), &data));
    }
    let good = world.enqueue(item("good", &data));
    assert_eq!(world.ended(good).await.state, JobState::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_file_says_why_and_when_it_waits_for_its_turn() {
    let data = content(400_000);
    let served = Arc::clone(&data);
    let server = Server::start(move |request| {
        Answer::range(&served, request.range).paced(Duration::from_millis(40))
    });
    let url = server.url.clone();
    let world = World::new(move |item| match item.file_id.as_str() {
        "bad" => Err(PikPakError::Http {
            status: 503,
            retry_after_s: None,
        }),
        _ => plain(url.clone()),
    });
    world.limits.set(1, 1, OwnCopies::Keep);
    let bad = world.enqueue(item("bad", &data));
    let good = world.enqueue(item("good", &data));
    let waiting = world
        .until(bad, |job| {
            job.retry.as_ref().is_some_and(|retry| !retry.queued)
        })
        .await
        .retry
        .unwrap();
    assert_eq!(waiting.http_status, Some(503));
    assert_eq!(waiting.category, ErrorCategory::Network);
    world
        .until(bad, |job| {
            job.retry.as_ref().is_some_and(|retry| retry.queued)
        })
        .await;
    world
        .until(good, |job| job.state == JobState::Downloading)
        .await;
    assert_eq!(world.ended(good).await.state, JobState::Done);
    // The place is free: its tries go on.
    world
        .until(bad, |job| {
            job.retry.as_ref().is_some_and(|retry| !retry.queued)
        })
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_file_goes_on_where_it_was_after_a_restart() {
    let data = content(12 * MIB);
    let served = Arc::clone(&data);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    let server = Server::start(move |request: &Request| {
        log.lock().unwrap().push(request.range.unwrap().0);
        let answer = Answer::range(&served, request.range);
        if request.path == "/slow" {
            return answer.paced(Duration::from_millis(5));
        }
        answer
    });
    let slow = format!("{}/slow", server.url);
    let world = World::new(move |_| plain(slow.clone()));
    let id = world.enqueue(item("one", &data));
    world
        .until(id, |job| job.progress.is_some_and(|done| done > 0.1))
        .await;
    world.queue.cancel(id).unwrap();
    assert_eq!(world.ended(id).await.state, JobState::Canceled);

    // A new queue and runner on the same database, as after a restart of the app.
    let World { dir, store, .. } = world;
    let fast = format!("{}/fast", server.url);
    let world = World::with_store(dir, store, move |_| plain(fast.clone()));
    asked.lock().unwrap().clear();
    world.queue.retry(id).unwrap();
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert!(
        asked
            .lock()
            .unwrap()
            .iter()
            .all(|first| *first > MIB as u64)
    );
    assert!(std::fs::read(job.outcome.unwrap().output_path.unwrap()).unwrap() == *data);
    let resumed = world
        .log(id)
        .into_iter()
        .rfind(|entry| entry.kind == TransferEvent::Started)
        .unwrap();
    assert!(resumed.downloaded_bytes > MIB as u64);
}

#[tokio::test(flavor = "multi_thread")]
async fn damaged_content_is_downloaded_again() {
    let data = content(2000);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| {
        let mut answer = Answer::range(&served, request.range);
        if request.number == 0 {
            answer.body[7] ^= 1;
        }
        answer
    });
    let url = server.url.clone();
    let world = World::new(move |_| plain(url.clone()));
    let id = world.enqueue(item("one", &data));
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done);
    assert!(std::fs::read(job.outcome.unwrap().output_path.unwrap()).unwrap() == *data);
    assert!(world.kinds(id).contains(&TransferEvent::Restarted));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hash_of_another_kind_does_not_reject_a_sound_file() {
    let data = content(2000);
    let server = serving(&data);
    let url = server.url.clone();
    let world = World::new(move |_| plain(url.clone()));
    let mut file = item("one", &data);
    file.hash = Some("0".repeat(40));
    let id = world.enqueue(file);
    assert_eq!(world.ended(id).await.state, JobState::Done);
    assert_eq!(server.requests(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_on_the_drive_is_used_again_and_removed_when_asked() {
    let data = content(2000);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| match request.number {
        0 => Answer::status(410),
        _ => Answer::range(&served, request.range),
    });
    let url = server.url.clone();
    let seen = Arc::new(Mutex::new(VecDeque::new()));
    let log = Arc::clone(&seen);
    let world = World::new(move |item| {
        log.lock().unwrap().push_back(item.own_file_id.clone());
        from_copy(url.clone(), "VOcopy")
    });
    world.limits.set(2, 2, OwnCopies::Trash);
    let id = world.enqueue(item("one", &data));
    assert_eq!(world.ended(id).await.state, JobState::Done);
    assert_eq!(*seen.lock().unwrap(), [None, Some("VOcopy".to_owned())]);
    let let_go = world.links.let_go.lock().unwrap().clone();
    assert_eq!(let_go, [("VOcopy".to_owned(), OwnCopies::Trash)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_of_one_name_do_not_overwrite_each_other() {
    let (first, second) = (content(1000), content(1500));
    let (one, two) = (serving(&first), serving(&second));
    let urls = [one.url.clone(), two.url.clone()];
    let world = World::new(move |item| plain(urls[usize::from(item.file_id == "two")].clone()));
    let mut other = item("two", &second);
    other.name = "one.mp4".to_owned();
    let ids = [world.enqueue(item("one", &first)), world.enqueue(other)];
    let mut names = Vec::new();
    for id in ids {
        let path = world.ended(id).await.outcome.unwrap().output_path.unwrap();
        names.push(
            Path::new(&path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
    }
    names.sort();
    assert_eq!(names, ["one (2).mp4", "one.mp4"]);
}

/// `/share` ends after `cap` bytes and refuses the rest with 416, as PikPak's delivery servers
/// do for a shared video; every other path serves the whole file. Counts the bytes sent.
fn capped(data: &Arc<Vec<u8>>, cap: u64) -> (Server, Arc<AtomicUsize>) {
    let (data, sent) = (Arc::clone(data), Arc::new(AtomicUsize::new(0)));
    let counted = Arc::clone(&sent);
    let server = Server::start(move |request: &Request| {
        let (first, last) = request.range.unwrap();
        let answer = if request.path != "/share" {
            Answer::range(&data, request.range)
        } else if first < cap {
            Answer::range(&data, Some((first, last.min(cap - 1))))
        } else {
            Answer::status(416).header("Content-Range", &format!("bytes */{}", data.len()))
        };
        counted.fetch_add(answer.body.len(), Ordering::SeqCst);
        answer
    });
    (server, sent)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_share_link_that_ends_in_the_middle_is_replaced_by_the_copy() {
    let data = content(40 * MIB);
    let (server, sent) = capped(&data, 22 * MIB as u64);
    let url = server.url.clone();
    let world = World::new(move |item| {
        if item.share_is_short {
            from_copy(format!("{url}/own"), "VOcopy")
        } else {
            plain(format!("{url}/share"))
        }
    });
    // One connection: a second one, cut off in the middle, would count bytes never taken.
    world.limits.set(1, 1, OwnCopies::Keep);
    let id = world.enqueue(item("one", &data));
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert!(std::fs::read(job.outcome.unwrap().output_path.unwrap()).unwrap() == *data);
    // The first half is not downloaded again, and the short link is asked for once.
    assert!(sent.load(Ordering::SeqCst) < data.len() + 4 * MIB);
    let kinds = world.kinds(id);
    assert!(!kinds.contains(&TransferEvent::Restarted), "{kinds:?}");
    let stored = world.stored_item(id);
    assert!(stored.share_is_short);
    assert_eq!(stored.own_file_id.as_deref(), Some("VOcopy"));
    assert_eq!(stored.own_copied_at, Some(1_900_000_000));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_login_the_first_half_is_kept_until_there_is_one() {
    let data = content(40 * MIB);
    let (server, sent) = capped(&data, 22 * MIB as u64);
    let url = server.url.clone();
    let signed_in = Arc::new(AtomicBool::new(false));
    let login = Arc::clone(&signed_in);
    let world = World::new(move |item| {
        if !item.share_is_short {
            plain(format!("{url}/share"))
        } else if login.load(Ordering::SeqCst) {
            from_copy(format!("{url}/own"), "VOcopy")
        } else {
            Err(PikPakError::LoginRequired {
                preview_bytes: None,
            })
        }
    });
    // One connection: a second one, cut off in the middle, would count bytes never taken.
    world.limits.set(1, 1, OwnCopies::Keep);
    let id = world.enqueue(item("one", &data));
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(failure_of(&job).category, ErrorCategory::LoginRequired);
    assert_eq!(world.asked(), 2, "the login is asked for at once");
    let target = world.stored_target(id).expect("the first half is kept");
    assert!(transfer::part_path(&target).is_file());

    signed_in.store(true, Ordering::SeqCst);
    world.queue.retry(id).unwrap();
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert!(std::fs::read(target).unwrap() == *data);
    assert!(sent.load(Ordering::SeqCst) < data.len() + 4 * MIB);
}

/// A drive with room for one copy: a file whose copy does not fit is told so until the one
/// before it is saved and its copy deleted.
fn drive_for_one(
    url: String,
    source: Arc<Mutex<Option<Arc<FakeLinks>>>>,
) -> impl FnMut(&PikPakItem) -> Result<DownloadLink, PikPakError> + Send {
    let mut copies: Vec<String> = Vec::new();
    move |item| {
        if let Some(links) = &*source.lock().unwrap() {
            let gone = links.let_go.lock().unwrap();
            copies.retain(|copy| !gone.contains(&(copy.clone(), OwnCopies::Delete)));
        }
        let own = format!("VO{}", item.file_id);
        if !copies.contains(&own) {
            if !copies.is_empty() {
                return Err(PikPakError::DriveFull);
            }
            copies.push(own.clone());
        }
        from_copy(url.clone(), &own)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_drive_is_waited_for_when_finished_copies_are_deleted() {
    let data = content(2 * MIB);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| {
        Answer::range(&served, request.range).paced(Duration::from_millis(5))
    });
    let links = Arc::new(Mutex::new(None));
    let world = World::new(drive_for_one(server.url.clone(), Arc::clone(&links)));
    *links.lock().unwrap() = Some(Arc::clone(&world.links));
    world.limits.set(3, 1, OwnCopies::Delete);
    let ids = ["one", "two", "three"].map(|name| world.enqueue(item(name, &data)));
    for id in ids {
        let job = world.ended(id).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    }
    assert_eq!(world.links.let_go.lock().unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_drive_ends_the_job_when_copies_stay() {
    let data = content(2000);
    for copies in [OwnCopies::Keep, OwnCopies::Trash] {
        let world = World::new(|_| Err(PikPakError::DriveFull));
        world.limits.set(2, 2, copies);
        let id = world.enqueue(item("one", &data));
        let job = world.ended(id).await;
        assert_eq!(failure_of(&job).category, ErrorCategory::DriveFull);
        assert_eq!(world.asked(), 1);
    }
    // Nothing the app can delete is in the way: it does not wait for ever.
    let world = World::new(|_| Err(PikPakError::DriveFull));
    world.limits.set(2, 2, OwnCopies::Delete);
    let id = world.enqueue(item("one", &data));
    let job = world.ended(id).await;
    assert_eq!(failure_of(&job).category, ErrorCategory::DriveFull);
    assert_eq!(world.asked(), MAX_WITHOUT_ROOM as usize);
}

/// Jobs that download from copies in a stand-in drive.
fn world_of(accounts: Arc<Accounts>, limit_wait: fn(i64, u32) -> Duration) -> World {
    let links = Arc::new(FakeLinks {
        next: Mutex::new(Box::new(|_| unreachable!())),
        asked: AtomicUsize::new(0),
        let_go: Mutex::default(),
        given: Mutex::default(),
    });
    let world = World::with_source(
        tempfile::tempdir().unwrap(),
        Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
        accounts,
        links,
        limit_wait,
    );
    world.limits.set(2, 1, OwnCopies::Delete);
    world
}

/// 2026-12-23: with a free account the copies filled the drive although each was to be deleted,
/// every file then said the drive was full, and once the user had emptied it, each try ended in
/// an unknown error.
#[tokio::test(flavor = "multi_thread")]
async fn a_spent_daily_limit_neither_fills_the_drive_nor_loops_and_the_rest_goes_on_next_day() {
    let data = content(2 * MIB);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| Answer::range(&served, request.range));
    let size = data.len() as u64;
    // Room for three files, and an allowance for four and a half.
    let drive = FakeDrive::new(3 * size, 4 * size + size / 2, size, &server.url);
    drive.state.lock().unwrap().idle_deletes = 1;
    let world = world_of(Arc::new(drive.client()), SHORT_DAY);
    let ids: Vec<JobId> = (0..9)
        .map(|n| world.enqueue(item(&format!("file{n}"), &data)))
        .collect();
    let mut done = 0;
    for id in &ids {
        // The others ask again and again without anything coming of it.
        let job = world
            .until(*id, |job| {
                job.state == JobState::Done || job.retry.as_ref().is_some_and(|wait| wait.count > 2)
            })
            .await;
        match job.retry {
            None => done += 1,
            Some(wait) => assert_eq!(wait.category, ErrorCategory::DailyLimit),
        }
    }
    assert_eq!(done, 4);
    // What waits for tomorrow takes up no room on the disk.
    assert!(files_below(world.dir.path()).len() <= 4 + 2 * 2);
    {
        let drive = drive.state.lock().unwrap();
        assert!(drive.left_over() <= 2, "{} copies left", drive.left_over());
        assert!(drive.copies <= 6, "{} copies made", drive.copies);
    }

    // The next day, and the user removed what was left in the drive.
    {
        let mut drive = drive.state.lock().unwrap();
        drive.allowance = 100 * size;
        drive.empty();
    }
    for id in &ids {
        let job = world.ended(*id).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        assert!(std::fs::read(job.outcome.unwrap().output_path.unwrap()).unwrap() == *data);
    }
    assert_eq!(drive.state.lock().unwrap().left_over(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drive_full_of_copies_that_were_not_deleted_is_cleared_and_goes_on() {
    let data = content(MIB);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| Answer::range(&served, request.range));
    let size = data.len() as u64;
    let drive = FakeDrive::new(2 * size, 100 * size, size, &server.url);
    // Every request to delete the first two copies comes to nothing.
    drive.state.lock().unwrap().refused_deletes = 6;
    let world = world_of(Arc::new(drive.client()), SHORT_DAY);
    world.limits.set(1, 1, OwnCopies::Delete);
    let ids: Vec<JobId> = (0..5)
        .map(|n| world.enqueue(item(&format!("file{n}"), &data)))
        .collect();
    for id in ids {
        let job = world.ended(id).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    }
    let drive = drive.state.lock().unwrap();
    assert_eq!((drive.copies, drive.left_over()), (5, 0));
}

/// Two accounts with a drive each, in this order, and what they serve from.
struct TwoAccounts {
    drives: [FakeDrive; 2],
    accounts: Arc<Accounts>,
    /// Bytes sent for each account.
    sent: Arc<[AtomicUsize; 2]>,
    _server: Server,
}

/// The first account's links serve nothing from the byte `cut` on, and slowly.
fn two_accounts(data: &Arc<Vec<u8>>, cut: u64, pace: Duration) -> TwoAccounts {
    let sent: Arc<[AtomicUsize; 2]> = Arc::default();
    let server = Server::start({
        let (data, sent) = (Arc::clone(data), Arc::clone(&sent));
        move |request: &Request| {
            let second = request.path.starts_with("/second/");
            let (first, mut last) = request.range.unwrap();
            if !second {
                if first >= cut {
                    return Answer::status(403);
                }
                last = last.min(cut - 1);
            }
            let answer = Answer::range(&data, Some((first, last)));
            sent[usize::from(second)].fetch_add(answer.body.len(), Ordering::SeqCst);
            if second { answer } else { answer.paced(pace) }
        }
    });
    let size = data.len() as u64;
    let drives = ["first", "second"].map(|name| {
        FakeDrive::new(
            9 * size,
            100 * size,
            size,
            &format!("{}/{name}", server.url),
        )
    });
    let accounts = Arc::new(FakeDrive::accounts([&drives[0], &drives[1]]));
    TwoAccounts {
        drives,
        accounts,
        sent,
        _server: server,
    }
}

impl TwoAccounts {
    fn first_reaches_its_limit(&self) {
        self.drives[0].state.lock().unwrap().spend();
    }

    fn names(world: &World, id: JobId) -> Vec<String> {
        let lines = world.log(id).into_iter();
        lines
            .filter(|entry| entry.kind == TransferEvent::Account)
            .map(|entry| entry.message)
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn at_the_limit_the_next_account_goes_on_with_the_same_file() {
    let data = content(10 * MIB);
    let two = two_accounts(&data, 6 * MIB as u64, Duration::from_millis(5));
    let world = world_of(Arc::clone(&two.accounts), REAL_DAY);
    // One connection: a second one, cut off in the middle, would count bytes never taken.
    world.limits.set(1, 1, OwnCopies::Delete);
    let id = world.enqueue(item("one", &data));
    world
        .until(id, |job| job.progress.is_some_and(|done| done > 0.1))
        .await;
    two.first_reaches_its_limit();
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert!(std::fs::read(job.outcome.unwrap().output_path.unwrap()).unwrap() == *data);
    let sent = [0, 1].map(|n| two.sent[n].load(Ordering::SeqCst));
    assert!(
        sent[1] > 0 && sent[0] + sent[1] < data.len() + 2 * MIB,
        "{sent:?}"
    );
    assert_eq!(TwoAccounts::names(&world, id), ["first", "second"]);
    let kinds = world.kinds(id);
    assert!(!kinds.contains(&TransferEvent::Restarted), "{kinds:?}");
    // Both drives are as they were.
    assert_eq!(two.drives.each_ref().map(FakeDrive::copies), [1, 1]);
    assert_eq!(two.drives.each_ref().map(FakeDrive::left_over), [0, 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_of_a_queue_never_download_from_two_accounts_at_once() {
    let data = content(4 * MIB);
    let two = two_accounts(&data, u64::MAX, Duration::from_millis(2));
    let size = data.len() as u64;
    // Too little for the third file, while the second still downloads.
    two.drives[0].state.lock().unwrap().allowance = 2 * size + size / 2;
    let world = world_of(Arc::clone(&two.accounts), REAL_DAY);
    let ids: Vec<JobId> = (0..5)
        .map(|n| world.enqueue(item(&format!("file{n}"), &data)))
        .collect();
    for id in &ids {
        let job = world.ended(*id).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    }
    let mut used = Vec::new();
    for id in &ids {
        used.extend(TwoAccounts::names(&world, *id));
    }
    used.sort();
    assert_eq!(used, ["first", "first", "second", "second", "second"]);
    assert_eq!(two.drives.each_ref().map(FakeDrive::copies), [2, 3]);
    assert_eq!(two.drives.each_ref().map(FakeDrive::left_over), [0, 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_waiting_for_the_limit_goes_on_at_once_with_an_account_added_meanwhile() {
    let data = content(2 * MIB);
    let two = two_accounts(&data, u64::MAX, Duration::ZERO);
    two.first_reaches_its_limit();
    two.accounts.sign_out(2);
    let world = world_of(Arc::clone(&two.accounts), REAL_DAY);
    let id = world.enqueue(item("one", &data));
    let waiting = world.until(id, |job| job.retry.is_some()).await;
    let wait = waiting.retry.unwrap();
    assert_eq!(wait.category, ErrorCategory::DailyLimit);
    assert!(wait.resume_at > unix_now() + 3000 && !wait.queued);

    two.accounts.sign_in(2, "token").unwrap();
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_waiting_for_the_limit_can_be_canceled_and_does_not_hold_up_others() {
    let data = content(MIB);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| Answer::range(&served, request.range));
    let url = server.url.clone();
    let world = World::with_source(
        tempfile::tempdir().unwrap(),
        Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
        Arc::new(FakeLinks {
            next: Mutex::new(Box::new(move |item| {
                if item.file_id.starts_with("big") {
                    return Err(PikPakError::DailyLimit("too little is left".to_owned()));
                }
                plain(url.clone())
            })),
            asked: AtomicUsize::new(0),
            let_go: Mutex::default(),
            given: Mutex::default(),
        }),
        Arc::new(FakeLinks {
            next: Mutex::new(Box::new(|_| unreachable!())),
            asked: AtomicUsize::new(0),
            let_go: Mutex::default(),
            given: Mutex::default(),
        }),
        REAL_DAY,
    );
    let big: Vec<JobId> = (0..6)
        .map(|n| world.enqueue(item(&format!("big{n}"), &data)))
        .collect();
    let small = world.enqueue(item("small", &data));
    assert_eq!(world.ended(small).await.state, JobState::Done);
    for id in big {
        world.until(id, |job| job.retry.is_some()).await;
        world.queue.cancel(id).unwrap();
        assert_eq!(world.ended(id).await.state, JobState::Canceled);
    }
}

#[test]
fn the_wait_for_the_limit_ends_when_pikpaks_day_starts() {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    // 2026-12-24, 16:00 UTC: midnight in Singapore, one in the morning in Japan.
    let midnight = 1_798_128_000;
    assert_eq!((midnight - DAY_STARTS_S) % DAY_S, 0);
    let evening = midnight - 5 * HOUR;
    assert_eq!(limit_wait(evening, 0), 5 * HOUR + 2 * MINUTE);
    assert_eq!(limit_wait(midnight - 1, 0), 2 * MINUTE + 1);
    // Still at the limit: soon again, less and less often, then the next day.
    let woken = midnight + 2 * MINUTE;
    let waits: Vec<i64> = (0..8).map(|n| limit_wait(woken, n) / MINUTE).collect();
    assert_eq!(waits, [10, 10, 20, 40, 60, 60, 10, 10]);
    assert_eq!(limit_wait(midnight + 4 * HOUR, 6), 20 * HOUR + 2 * MINUTE);
    // Never past the start of a day.
    assert_eq!(limit_wait(midnight - 5 * MINUTE, 4), 7 * MINUTE);
    assert_eq!(limit_day(midnight), limit_day(midnight - 1) + 1);
}

/// 2026-12-24: with five accounts every row waited for room in the drive, for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_drive_leads_to_the_next_account() {
    let data = content(2 * MIB);
    let two = two_accounts(&data, u64::MAX, Duration::ZERO);
    let size = data.len() as u64;
    // Files of the user's own, which the app must not touch.
    two.drives[0]
        .state
        .lock()
        .unwrap()
        .occupy(8 * size + size / 2);
    let world = world_of(Arc::clone(&two.accounts), REAL_DAY);
    let ids: Vec<JobId> = (0..4)
        .map(|n| world.enqueue(item(&format!("file{n}"), &data)))
        .collect();
    for id in &ids {
        let job = world.ended(*id).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        assert_eq!(TwoAccounts::names(&world, *id), ["second"]);
    }
    assert_eq!(two.drives.each_ref().map(FakeDrive::left_over), [1, 0]);
}

/// PikPak deletes a copy a while after it was asked to. With another account at its limit, that
/// must not be taken for a reason to wait until the next day.
#[tokio::test(flavor = "multi_thread")]
async fn a_drive_that_is_full_for_a_moment_is_asked_again_before_the_next_day() {
    let data = content(MIB);
    let two = two_accounts(&data, u64::MAX, Duration::ZERO);
    two.drives[0].state.lock().unwrap().allowance = 0;
    two.drives[1].state.lock().unwrap().crowded = 3;
    let world = world_of(Arc::clone(&two.accounts), REAL_DAY);
    let id = world.enqueue(item("file", &data));
    let job = world.ended(id).await;
    assert_eq!(job.state, JobState::Done, "{:?}", job.error);
    assert_eq!(TwoAccounts::names(&world, id), ["second"]);
}

/// Files that wait for room must not take each other for downloads that will give some back.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_all_wait_for_room_do_not_wait_for_each_other() {
    let data = content(MIB);
    let size = data.len() as u64;
    let drive = FakeDrive::new(3 * size, 100 * size, size, "https://dl.example");
    drive.state.lock().unwrap().occupy(3 * size);
    let world = world_of(Arc::new(drive.client()), SHORT_DAY);
    let ids: Vec<JobId> = (0..4)
        .map(|n| {
            // Each had a copy once, in a drive that was emptied since.
            world.enqueue(PikPakItem {
                own_file_id: Some(format!("VOlong_gone{n}")),
                own_copied_at: Some(1_700_000_000),
                ..item(&format!("file{n}"), &data)
            })
        })
        .collect();
    for id in ids {
        let job = world.ended(id).await;
        assert_eq!(failure_of(&job).category, ErrorCategory::DriveFull);
    }
    assert_eq!(drive.left_over(), 1);
}

/// The copies of files that failed or have not had their turn yet are worth less than going on.
#[tokio::test(flavor = "multi_thread")]
async fn copies_nobody_downloads_from_make_room() {
    let data = content(MIB);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| Answer::range(&served, request.range));
    let size = data.len() as u64;
    let drive = FakeDrive::new(2 * size, 100 * size, size, &server.url);
    let accounts = Arc::new(drive.client());
    for n in 0..2 {
        let left = item(&format!("left{n}"), &data);
        accounts.link(&left, &CancelToken::new()).unwrap();
    }
    assert_eq!(drive.left_over(), 2);
    let world = world_of(accounts, SHORT_DAY);
    // The rows of the first two failed; the user tries them again later.
    for names in [["new0", "new1", "new2"].as_slice(), &["left0", "left1"]] {
        let ids: Vec<JobId> = names
            .iter()
            .map(|name| world.enqueue(item(name, &data)))
            .collect();
        for id in ids {
            let job = world.ended(id).await;
            assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        }
    }
    assert_eq!(drive.left_over(), 0);
}

/// Five accounts with a drive each that has room for two files.
fn five_accounts(size: u64, url: &str) -> ([FakeDrive; 5], Arc<Accounts>) {
    let drives = NAMES.map(|_| FakeDrive::new(2 * size, 100 * size, size, url));
    let accounts = Arc::new(FakeDrive::accounts(drives.each_ref()));
    (drives, accounts)
}

/// The user's report of 2026-12-24 as a whole: rows from the days before, drives that are full
/// for several reasons, and an account at its limit.
#[tokio::test(flavor = "multi_thread")]
async fn a_queue_gets_through_five_accounts_with_crowded_drives() {
    let data = content(MIB);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| Answer::range(&served, request.range));
    let size = data.len() as u64;
    let (drives, accounts) = five_accounts(size, &server.url);
    let with = |n: usize| drives[n].state.lock().unwrap();
    with(0).occupy(2 * size);
    for n in 0..2 {
        let left = item(&format!("left{n}"), &data);
        accounts.link(&left, &CancelToken::new()).unwrap();
    }
    assert_eq!(drives.each_ref().map(FakeDrive::left_over), [1, 2, 0, 0, 0]);
    with(2).allowance = 0;
    with(3).allowance = 3 * size + size / 2;
    with(4).occupy(size);

    let world = world_of(accounts, REAL_DAY);
    let ids: Vec<JobId> = (0..10)
        .map(|n| {
            world.enqueue(PikPakItem {
                own_file_id: Some(format!("VOlong_gone{n}")),
                own_copied_at: Some(1_700_000_000),
                ..item(&format!("file{n}"), &data)
            })
        })
        .collect();
    for id in ids {
        let job = world.ended(id).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        assert!(std::fs::read(job.outcome.unwrap().output_path.unwrap()).unwrap() == *data);
    }
    // The user's own files are all there, and nothing of the app's but what had no need to go.
    let left = drives.each_ref().map(FakeDrive::left_over);
    assert!(
        left[0] == 1 && left[1] <= 2 && left[2..] == [0, 0, 1],
        "{left:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn with_every_other_drive_full_the_limit_of_the_last_account_is_waited_for() {
    let data = content(MIB);
    let served = Arc::clone(&data);
    let server = Server::start(move |request: &Request| Answer::range(&served, request.range));
    let size = data.len() as u64;
    let (drives, accounts) = five_accounts(size, &server.url);
    for drive in &drives[..4] {
        drive.state.lock().unwrap().occupy(2 * size);
    }
    drives[4].state.lock().unwrap().allowance = 0;
    let world = world_of(accounts, REAL_DAY);
    let ids = ["one", "two", "three"].map(|name| world.enqueue(item(name, &data)));
    for id in ids {
        let limit = |retry: &RetryWait| retry.category == ErrorCategory::DailyLimit;
        world
            .until(id, |job| job.retry.as_ref().is_some_and(limit))
            .await;
    }
    for id in ids {
        world.queue.cancel(id).unwrap();
        world.ended(id).await;
    }
}
