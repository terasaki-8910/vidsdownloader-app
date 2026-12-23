//! The download round against a server that misbehaves on purpose.

use std::net::TcpListener;
use std::path::{Path, PathBuf};

use super::test_server::{Answer, Server, content};
use super::*;

const PIECE: u64 = 64 * 1024;

struct Setup {
    _dir: tempfile::TempDir,
    target: PathBuf,
    http: Http,
    cancel: CancelToken,
    notices: Vec<Notice>,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            target: dir.path().join("video.mp4"),
            _dir: dir,
            http: Http::with_read_timeout(
                "test",
                vec![("Referer".to_owned(), "https://example.com/".to_owned())],
                Duration::from_secs(2),
            ),
            cancel: CancelToken::new(),
            notices: Vec::new(),
        }
    }

    fn part(&self, size: usize) -> Arc<PartFile> {
        Arc::new(
            PartFile::open_with(&self.target, "same", size as u64, PIECE)
                .unwrap()
                .0,
        )
    }

    fn run(
        &mut self,
        url: &str,
        part: &Arc<PartFile>,
        connections: u32,
    ) -> Result<(), RoundFailure> {
        self.run_tuned(url, part, &mut Tuner::new(connections), connections)
    }

    fn run_tuned(
        &mut self,
        url: &str,
        part: &Arc<PartFile>,
        tuner: &mut Tuner,
        connections: u32,
    ) -> Result<(), RoundFailure> {
        let round = Round {
            http: &self.http,
            url,
            check_etag: true,
            cancel: &self.cancel,
        };
        let notices = &mut self.notices;
        run_round(
            &round,
            part,
            tuner,
            &|| connections,
            &mut |_| {},
            &mut |notice| notices.push(notice),
        )
    }

    fn finished(&self, part: &PartFile, expected: &[u8]) {
        assert!(part.is_complete());
        part.finish(&self.target).unwrap();
        assert!(
            std::fs::read(&self.target).unwrap() == expected,
            "content differs"
        );
        assert!(!part_path(Path::new(&self.target)).exists());
    }
}

#[test]
fn several_connections_put_the_file_together() {
    for (size, connections) in [
        (1, 1),
        (PIECE as usize, 2),
        (PIECE as usize * 21 + 77, 4),
        (PIECE as usize * 3, 8),
    ] {
        let data = content(size);
        let served = Arc::clone(&data);
        let server = Server::start(move |request| {
            Answer::range(&served, request.range).paced(Duration::from_micros(200))
        });
        let mut setup = Setup::new();
        let part = setup.part(size);
        setup.run(&server.url, &part, connections).unwrap();
        setup.finished(&part, &data);
        assert!(setup.notices.is_empty(), "{:?}", setup.notices);
    }
}

#[test]
fn one_connection_is_used_again_for_every_run() {
    let data = content(PIECE as usize * 12);
    let served = Arc::clone(&data);
    let server = Server::start(move |request| Answer::range(&served, request.range));
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    setup.run(&server.url, &part, 1).unwrap();
    setup.finished(&part, &data);
    assert_eq!(server.requests(), 3, "runs of four pieces");
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn a_lost_connection_leaves_the_bytes_for_the_next_round() {
    let data = content(PIECE as usize * 6);
    let served = Arc::clone(&data);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    let server = Server::start(move |request| {
        log.lock().unwrap().push(request.range.unwrap().0);
        let answer = Answer::range(&served, request.range);
        if request.number == 0 {
            answer.cut_after(PIECE as usize + 1000)
        } else {
            answer
        }
    });
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    let failure = setup.run(&server.url, &part, 1).unwrap_err();
    assert_eq!(failure.kind, FailureKind::Transient);
    assert_eq!(part.downloaded(), PIECE + 1000);
    drop(part);

    // As after a restart of the app: opened again from disk.
    let part = setup.part(data.len());
    assert_eq!(part.downloaded(), PIECE + 1000);
    setup.run(&server.url, &part, 1).unwrap();
    setup.finished(&part, &data);
    assert_eq!(asked.lock().unwrap()[..2], [0, PIECE + 1000]);
}

#[test]
fn the_others_go_on_when_one_connection_fails() {
    let data = content(PIECE as usize * 24);
    let served = Arc::clone(&data);
    let server = Server::start(move |request| {
        if request.number == 1 {
            return Answer::status(503);
        }
        Answer::range(&served, request.range).paced(Duration::from_millis(1))
    });
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    let mut tuner = Tuner::new(2);
    setup.run_tuned(&server.url, &part, &mut tuner, 2).unwrap();
    setup.finished(&part, &data);
    assert!(
        matches!(&setup.notices[..], [Notice::ConnectionLost(failure)] if failure.http_status == Some(503))
    );
    assert_eq!(tuner.connections(2, Instant::now()), 1, "fewer connections");
}

#[test]
fn a_refused_link_ends_the_round_and_a_new_link_continues() {
    let data = content(PIECE as usize * 8);
    let served = Arc::clone(&data);
    let server = Server::start(move |request| {
        if request.path == "/old" && request.number > 0 {
            return Answer::status(403);
        }
        Answer::range(&served, request.range)
    });
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    let failure = setup
        .run(&format!("{}/old", server.url), &part, 1)
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::LinkRefused);
    assert_eq!(failure.http_status, Some(403));
    assert_eq!(part.downloaded(), PIECE * 4);
    setup.run(&format!("{}/new", server.url), &part, 1).unwrap();
    setup.finished(&part, &data);
}

#[test]
fn refusing_one_more_connection_is_not_a_refused_link() {
    let data = content(PIECE as usize * 24);
    let served = Arc::clone(&data);
    let server = Server::start(move |request| {
        // The second connection comes while the first is being served.
        if request.number == 1 {
            thread::sleep(Duration::from_millis(60));
            return Answer::status(403);
        }
        Answer::range(&served, request.range).paced(Duration::from_millis(2))
    });
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    setup.run(&server.url, &part, 2).unwrap();
    setup.finished(&part, &data);
    assert_eq!(setup.notices.len(), 1);
}

#[test]
fn a_server_without_ranges_is_read_from_the_start() {
    let data = content(PIECE as usize * 5 + 9);
    let served = Arc::clone(&data);
    let server = Server::start(move |_| Answer {
        body: served.to_vec(),
        ..Answer::status(200)
    });
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    let round = part.begin_round();
    part.append(round, 2, b"left from another link").unwrap();
    setup.run(&server.url, &part, 4).unwrap();
    setup.finished(&part, &data);
    assert_eq!(setup.notices, [Notice::NoRanges]);
}

#[test]
fn another_file_behind_the_link_is_noticed_before_writing() {
    let data = content(PIECE as usize * 2);
    let other = content(PIECE as usize * 2 + 1);
    let served = Arc::clone(&data);
    let server = Server::start(move |request| match request.path.as_str() {
        "/longer" => Answer::range(&other, request.range),
        "/page" => Answer {
            body: b"<html>".to_vec(),
            ..Answer::status(200)
        },
        path => Answer::range(&served, request.range).header("ETag", path),
    });
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    for path in ["/longer", "/page"] {
        let failure = setup
            .run(&format!("{}{path}", server.url), &part, 1)
            .unwrap_err();
        assert_eq!(failure.kind, FailureKind::ContentChanged, "{path}");
    }
    assert_eq!(part.downloaded(), 0);
    assert!(part.matches_etag(Some("/first")));
    let failure = setup
        .run(&format!("{}/second", server.url), &part, 1)
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Replaced);
    setup
        .run(&format!("{}/first", server.url), &part, 1)
        .unwrap();
    setup.finished(&part, &data);
}

#[test]
fn the_server_says_when_to_come_back() {
    let server = Server::start(|_| Answer::status(429).header("Retry-After", "90"));
    let mut setup = Setup::new();
    let part = setup.part(10);
    let failure = setup.run(&server.url, &part, 1).unwrap_err();
    assert_eq!(failure.kind, FailureKind::Transient);
    assert_eq!(failure.retry_after_s, Some(90));
}

#[test]
fn canceling_returns_at_once_and_keeps_what_is_there() {
    let data = content(PIECE as usize * 8);
    let served = Arc::clone(&data);
    let server = Server::start(move |request| {
        // Fast at first, then silent: the connection sits in a read when the cancel comes.
        let answer = Answer::range(&served, request.range);
        if request.number == 0 {
            answer
        } else {
            thread::sleep(Duration::from_secs(3));
            answer
        }
    });
    let mut setup = Setup::new();
    let part = setup.part(data.len());
    let cancel = setup.cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        cancel.cancel();
    });
    let started = Instant::now();
    let failure = setup.run(&server.url, &part, 1).unwrap_err();
    assert_eq!(failure.kind, FailureKind::Canceled);
    assert!(started.elapsed() < Duration::from_millis(1500));
    assert_eq!(setup.part(data.len()).downloaded(), PIECE * 4);
}

#[test]
fn a_silent_server_counts_as_lost() {
    let server = Server::start(|_| {
        thread::sleep(Duration::from_secs(5));
        Answer::status(500)
    });
    let mut setup = Setup::new();
    setup.http = Http::with_read_timeout("test", Vec::new(), Duration::from_millis(200));
    let part = setup.part(10);
    let failure = setup.run(&server.url, &part, 1).unwrap_err();
    assert_eq!(failure.kind, FailureKind::Transient);
    assert_eq!(failure.message, "the server did not answer in time");
}

#[test]
fn failures_do_not_quote_the_link() {
    let mut setup = Setup::new();
    let part = setup.part(10);
    // Nothing listens on this port.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let failure = setup
        .run(&format!("http://127.0.0.1:{port}/f?sign=SECRET"), &part, 1)
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Transient);
    assert!(!failure.message.contains("SECRET"), "{}", failure.message);
}

#[test]
fn content_ranges_are_read() {
    assert_eq!(parse_content_range("bytes 5-9/10"), Some((5, Some(10))));
    assert_eq!(parse_content_range("bytes 0-0/*"), Some((0, None)));
    assert_eq!(parse_content_range("bytes */10"), None);
    assert_eq!(parse_content_range("5-9/10"), None);
}
