//! Whole jobs in a real queue, against a delivery server and a link source that fail on
//! purpose.

use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;

use super::super::FileKind;
use super::*;
use crate::args::{Cookies, Embed, Preset};
use crate::comments::AssSettings;
use crate::naming::NameTemplate;
use crate::queue::{JobExecutor, JobId, JobView, Queue};
use crate::transfer::test_server::{Answer, Request, Server, content};

const MIB: usize = 1024 * 1024;

type Links = Box<dyn FnMut(&PikPakItem) -> Result<DownloadLink, PikPakError> + Send>;

/// Hands out links from a closure and counts them.
struct FakeLinks {
    next: Mutex<Links>,
    asked: AtomicUsize,
    trashed: Mutex<Vec<String>>,
}

impl LinkSource for FakeLinks {
    fn link(&self, item: &PikPakItem, _: &CancelToken) -> Result<DownloadLink, PikPakError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        (self.next.lock().unwrap())(item)
    }

    fn trash_own_copy(&self, own_file_id: &str) -> Result<(), PikPakError> {
        self.trashed.lock().unwrap().push(own_file_id.to_owned());
        Ok(())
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
            trashed: Mutex::default(),
        });
        let limits = Arc::new(Limits::new(2, 2, false));
        let mut downloader = Downloader::new(
            Arc::clone(&links) as Arc<dyn LinkSource>,
            Arc::clone(&store),
            Http::with_read_timeout("test", Vec::new(), Duration::from_secs(2)),
            Arc::clone(&limits),
            TargetOs::Windows,
        );
        downloader.waits = [10, 20, 30, 40, 50].map(Duration::from_millis);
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
        for _ in 0..2000 {
            let job = self.job(id);
            if reached(&job) {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the job stayed at {:?}", self.job(id));
    }

    fn log(&self, id: JobId) -> Vec<TransferLogEntry> {
        lock(&self.store).transfer_log(id.0 as i64).unwrap()
    }

    fn kinds(&self, id: JobId) -> Vec<TransferEvent> {
        self.log(id).into_iter().map(|entry| entry.kind).collect()
    }

    fn stored_target(&self, id: JobId) -> Option<PathBuf> {
        let job = lock(&self.store).get_job(id.0 as i64).unwrap();
        let options: JobOptions = serde_json::from_value(job.options_json).unwrap();
        options.pikpak.unwrap().target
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
    world.limits.set(1, 1, false);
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
        (
            PikPakError::DailyLimit("daily limit".to_owned()),
            ErrorCategory::RateLimited,
        ),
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
    world.limits.set(1, 1, false);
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
        Ok(DownloadLink {
            url: url.clone(),
            own_file_id: Some("VOcopy".to_owned()),
            expires_at: None,
        })
    });
    world.limits.set(2, 2, true);
    let id = world.enqueue(item("one", &data));
    assert_eq!(world.ended(id).await.state, JobState::Done);
    assert_eq!(*seen.lock().unwrap(), [None, Some("VOcopy".to_owned())]);
    assert_eq!(*world.links.trashed.lock().unwrap(), ["VOcopy"]);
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
