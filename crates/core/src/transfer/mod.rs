//! A resumable HTTP download of one file over several connections.
//!
//! [`run_round`] downloads from one URL until the file is complete or that URL gives up. What
//! to do then (another link, a wait, giving up) is the caller's part: the partial file stays
//! ([`PartFile`]) and the next round goes on from it.
//!
//! Connections take short runs of pieces from the front of what is missing, so writes stay
//! close together: on NTFS a write far beyond the data written so far fills the gap with
//! zeros first, which stalls a large file. Once nothing is left to take, an idle connection
//! takes over the later half of another one's run.

mod part;
mod speed;
mod tuner;

use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

pub use part::{Opened, PIECE_BYTES, PartFile, discard, is_disk_full, part_path};
pub use speed::SpeedMeter;
pub use tuner::Tuner;

use crate::queue::CancelToken;
use part::WriteError;

/// The longest silence before a connection counts as dead.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Pieces one request asks for at most (64 MiB): long enough that the pause between two
/// requests does not show, short enough to keep the writes together.
const RUN_PIECES: usize = 4;
const READ_BUFFER: usize = 256 * 1024;
const TICK: Duration = Duration::from_millis(250);
const REPORT_EVERY: Duration = Duration::from_millis(500);
const SAVE_EVERY: Duration = Duration::from_secs(5);
/// Between a failed connection and the one that replaces it.
const REPLACE_AFTER: Duration = Duration::from_secs(5);

/// The HTTP client of all downloads; connections stay open between requests.
#[derive(Clone)]
pub struct Http {
    agent: ureq::Agent,
    headers: Arc<Vec<(String, String)>>,
}

impl Http {
    /// `headers` go with every request.
    pub fn new(user_agent: &str, headers: Vec<(String, String)>) -> Self {
        Self::with_read_timeout(user_agent, headers, READ_TIMEOUT)
    }

    /// Like [`Http::new`], with another limit for a silent connection.
    pub fn with_read_timeout(
        user_agent: &str,
        headers: Vec<(String, String)>,
        timeout: Duration,
    ) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_per_read(Some(timeout))
            .max_idle_connections_per_host(16)
            .max_idle_connections(32)
            .http_status_as_error(false)
            .user_agent(user_agent)
            .build()
            .into();
        Self {
            agent,
            headers: Arc::new(headers),
        }
    }
}

/// Why a round ended before the file was complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// 401, 403, 404 or 410: the link has run out or was withdrawn.
    LinkRefused,
    /// Connection trouble, or an answer that says "later" (408, 429, 5xx).
    Transient,
    /// Another answer nothing was expected to give.
    Unexpected,
    /// The link serves something else than the file asked for: another size.
    ContentChanged,
    /// The file was replaced by one of the same size: its ETag is not the one the present
    /// bytes came with.
    Replaced,
    DiskFull,
    /// The file could not be written.
    Disk,
    Canceled,
}

/// The end of a round that did not complete the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundFailure {
    pub kind: FailureKind,
    pub http_status: Option<u16>,
    /// English, without the URL.
    pub message: String,
    /// The server's own `Retry-After`, in seconds.
    pub retry_after_s: Option<u64>,
}

impl RoundFailure {
    fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            http_status: None,
            message: message.into(),
            retry_after_s: None,
        }
    }

    fn canceled() -> Self {
        Self::new(FailureKind::Canceled, "canceled")
    }

    fn disk(error: &std::io::Error) -> Self {
        let kind = if is_disk_full(error) {
            FailureKind::DiskFull
        } else {
            FailureKind::Disk
        };
        Self::new(kind, format!("could not write the file: {error}"))
    }
}

/// Reported about twice a second while a round runs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    /// Bytes on disk.
    pub downloaded: u64,
    pub connections: u32,
    pub bytes_per_s: Option<f64>,
}

/// What a round needs besides the file.
pub struct Round<'a> {
    pub http: &'a Http,
    pub url: &'a str,
    /// Compare the server's ETag with the one the present bytes came with. Off when the
    /// file's identity already vouches for its content: delivery servers may each have their
    /// own ETag for the same bytes, and a new link would then lose all progress.
    pub check_etag: bool,
    pub cancel: &'a CancelToken,
}

/// Something a round does by itself that belongs in the download's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// One of several connections failed; the others go on.
    ConnectionLost(RoundFailure),
    /// The server ignores ranges: the file is downloaded over one connection from the start.
    NoRanges,
}

/// Downloads what `part` is missing from `round.url`. Blocks until the file is complete or
/// the link gives up; the partial file is saved either way. `limit` is asked for the user's
/// current connection setting while the round runs.
pub fn run_round(
    round: &Round<'_>,
    part: &Arc<PartFile>,
    tuner: &mut Tuner,
    limit: &dyn Fn() -> u32,
    report: &mut dyn FnMut(Progress),
    notice: &mut dyn FnMut(Notice),
) -> Result<(), RoundFailure> {
    let mut ranges = true;
    loop {
        let result = run_connections(round, part, tuner, limit, ranges, report, notice);
        part.end_round();
        let saved = part.save();
        match result {
            Ok(()) => return saved.map_err(|error| RoundFailure::disk(&error)),
            Err(End::NoRanges) => {
                // Without ranges nothing can be continued, now or later.
                part.restart();
                notice(Notice::NoRanges);
                ranges = false;
            }
            Err(End::Failed(failure)) => return Err(failure),
        }
    }
}

/// How a round, or one of its connections, ended early.
enum End {
    NoRanges,
    Failed(RoundFailure),
}

impl From<RoundFailure> for End {
    fn from(failure: RoundFailure) -> Self {
        Self::Failed(failure)
    }
}

/// What the connections of one round share.
struct Shared {
    http: Http,
    url: String,
    part: Arc<PartFile>,
    round: u64,
    ranges: bool,
    check_etag: bool,
    stop: AtomicBool,
    /// Bytes received in this round.
    received: AtomicU64,
    /// The run each connection works on, by its number.
    runs: Mutex<Vec<Option<Run>>>,
}

/// Pieces `current..end`, taken by one connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    current: usize,
    end: usize,
}

impl Shared {
    fn runs(&self) -> MutexGuard<'_, Vec<Option<Run>>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the next run for connection `id`; `None` when nothing is left to take.
    fn take(&self, id: usize) -> Option<Run> {
        let mut runs = self.runs();
        let run = self.next_run(&mut runs);
        runs[id] = run;
        run
    }

    fn has_work(&self) -> bool {
        // On a copy: looking must not take anything.
        let mut runs = self.runs().clone();
        self.next_run(&mut runs).is_some()
    }

    fn next_run(&self, runs: &mut [Option<Run>]) -> Option<Run> {
        let done = self.part.done();
        let taken = |piece: usize| {
            runs.iter()
                .flatten()
                .any(|run| (run.current..run.end).contains(&piece))
        };
        let missing = |piece: usize| done[piece] < self.part.piece_len(piece);
        if let Some(first) = (0..done.len()).find(|&piece| missing(piece) && !taken(piece)) {
            let longest = if self.ranges { RUN_PIECES } else { done.len() };
            // Later pieces join only while untouched: one request covers them without a hole.
            let end = (first + 1..done.len().min(first + longest))
                .find(|&piece| done[piece] > 0 || taken(piece))
                .unwrap_or(done.len().min(first + longest));
            return Some(Run {
                current: first,
                end,
            });
        }
        if !self.ranges {
            return None;
        }
        // Everything is taken: share the longest run's untouched rest.
        let longest = runs
            .iter_mut()
            .flatten()
            .max_by_key(|run| run.end - run.current)?;
        let untouched = longest.end - longest.current - 1;
        if untouched == 0 {
            return None;
        }
        let end = longest.end;
        longest.end -= untouched.div_ceil(2);
        Some(Run {
            current: longest.end,
            end,
        })
    }

    /// Connection `id` has filled its current piece: goes to the next one of its run, which
    /// may have become shorter meanwhile. `None` at the run's end.
    fn advance(&self, id: usize) -> Option<usize> {
        let mut runs = self.runs();
        let run = runs[id].as_mut()?;
        run.current += 1;
        if run.current < run.end {
            Some(run.current)
        } else {
            runs[id] = None;
            None
        }
    }
}

fn run_connections(
    round: &Round<'_>,
    part: &Arc<PartFile>,
    tuner: &mut Tuner,
    limit: &dyn Fn() -> u32,
    ranges: bool,
    report: &mut dyn FnMut(Progress),
    notice: &mut dyn FnMut(Notice),
) -> Result<(), End> {
    if round.cancel.is_cancelled() {
        return Err(RoundFailure::canceled().into());
    }
    if part.is_complete() {
        return Ok(());
    }
    let shared = Arc::new(Shared {
        http: round.http.clone(),
        url: round.url.to_owned(),
        part: Arc::clone(part),
        round: part.begin_round(),
        ranges,
        check_etag: round.check_etag,
        stop: AtomicBool::new(false),
        received: AtomicU64::new(0),
        runs: Mutex::new(Vec::new()),
    });
    // Whatever ends the round, connections still in a read stop at their next one.
    let _stop = StopOnDrop(Arc::clone(&shared));
    let (ended, ends) = mpsc::channel::<(usize, Result<(), End>)>();
    let mut alive = 0_u32;
    let mut speed = SpeedMeter::default();
    let mut next_start = Instant::now();
    let mut last_report: Option<Instant> = None;
    let mut last_save = Instant::now();
    loop {
        let now = Instant::now();
        let wanted = if ranges {
            tuner.connections(limit(), now)
        } else {
            1
        };
        while alive < wanted && now >= next_start && shared.has_work() {
            let id = {
                let mut runs = shared.runs();
                runs.push(None);
                runs.len() - 1
            };
            let (shared, ended) = (Arc::clone(&shared), ended.clone());
            let started = thread::Builder::new()
                .name("transfer".to_owned())
                .spawn(move || {
                    let end = work(&shared, id);
                    shared.runs()[id] = None;
                    // Nobody listens any more once the round has ended.
                    let _ = ended.send((id, end));
                });
            match started {
                Ok(_) => alive += 1,
                Err(error) if alive == 0 => {
                    return Err(RoundFailure::new(
                        FailureKind::Transient,
                        format!("could not start a connection: {error}"),
                    )
                    .into());
                }
                Err(_) => break,
            }
        }

        match ends.recv_timeout(TICK) {
            Ok((_, Ok(()))) => alive -= 1,
            Ok((_, Err(End::NoRanges))) => return Err(End::NoRanges),
            Ok((_, Err(End::Failed(failure)))) => {
                alive -= 1;
                let now = Instant::now();
                let others_receive = alive > 0 && shared.received.load(Ordering::Relaxed) > 0;
                match failure.kind {
                    FailureKind::Transient => tuner.trouble(now),
                    // The same link serves the other connections: it is this many the server
                    // allows, not a link that has run out.
                    FailureKind::LinkRefused if others_receive => tuner.refused(alive, now),
                    _ => return Err(failure.into()),
                }
                if alive == 0 {
                    return Err(failure.into());
                }
                next_start = now + REPLACE_AFTER;
                notice(Notice::ConnectionLost(failure));
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
        }
        if round.cancel.is_cancelled() {
            return Err(RoundFailure::canceled().into());
        }

        let now = Instant::now();
        let complete = part.is_complete();
        if complete || last_report.is_none_or(|at| now.duration_since(at) >= REPORT_EVERY) {
            speed.add(now, shared.received.load(Ordering::Relaxed));
            last_report = Some(now);
            report(Progress {
                downloaded: part.downloaded(),
                connections: alive,
                bytes_per_s: speed.bytes_per_s(),
            });
        }
        if complete {
            return Ok(());
        }
        if now.duration_since(last_save) >= SAVE_EVERY {
            part.save().map_err(|error| RoundFailure::disk(&error))?;
            last_save = Instant::now();
        }
    }
}

struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

/// One connection: run after run, until nothing is left to take.
fn work(shared: &Shared, id: usize) -> Result<(), End> {
    let mut buffer = vec![0_u8; READ_BUFFER];
    while !shared.stop.load(Ordering::Relaxed) {
        let Some(run) = shared.take(id) else {
            return Ok(());
        };
        fetch(shared, id, run, &mut buffer)?;
    }
    Ok(())
}

/// Requests one run and writes what arrives.
fn fetch(shared: &Shared, id: usize, run: Run, buffer: &mut [u8]) -> Result<(), End> {
    let part = &shared.part;
    let first = part.piece_start(run.current) + part.piece_done(run.current);
    let last = part.piece_start(run.end - 1) + part.piece_len(run.end - 1) - 1;
    let mut request = shared
        .http
        .agent
        .get(&shared.url)
        // The bytes are wanted as they are stored.
        .header("Accept-Encoding", "identity");
    for (name, value) in shared.http.headers.iter() {
        request = request.header(name, value);
    }
    if shared.ranges {
        request = request.header("Range", format!("bytes={first}-{last}"));
    }
    let response = request.call().map_err(|error| connection_failure(&error))?;
    check_answer(shared, &response, first)?;

    let mut reader = response.into_body().into_reader();
    let mut piece = run.current;
    let mut missing = part.piece_len(piece) - part.piece_done(piece);
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let want = buffer
            .len()
            .min(usize::try_from(missing).unwrap_or(usize::MAX));
        let read = match reader.read(&mut buffer[..want]) {
            Ok(0) => {
                return Err(RoundFailure::new(
                    FailureKind::Transient,
                    "the connection was closed before the end",
                )
                .into());
            }
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(RoundFailure::new(
                    FailureKind::Transient,
                    format!("the connection was lost: {}", plain_io(&error)),
                )
                .into());
            }
        };
        match part.append(shared.round, piece, &buffer[..read]) {
            Ok(()) => {}
            Err(WriteError::Stale) => return Ok(()),
            Err(WriteError::Io(error)) => return Err(RoundFailure::disk(&error).into()),
        }
        shared.received.fetch_add(read as u64, Ordering::Relaxed);
        missing -= read as u64;
        if missing == 0 {
            match shared.advance(id) {
                Some(next) => {
                    piece = next;
                    missing = part.piece_len(piece);
                }
                None => {
                    // At the request's own end, this read lets the connection be used again.
                    if piece + 1 == run.end {
                        let _ = reader.read(&mut buffer[..1]);
                    }
                    return Ok(());
                }
            }
        }
    }
}

/// Checks status, range, total size and ETag before a byte is written.
fn check_answer(
    shared: &Shared,
    response: &ureq::http::Response<ureq::Body>,
    first: u64,
) -> Result<(), End> {
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let status = response.status().as_u16();
    let size = shared.part.size();
    let changed = |message: String| {
        End::Failed(RoundFailure {
            http_status: Some(status),
            ..RoundFailure::new(FailureKind::ContentChanged, message)
        })
    };
    match status {
        206 if shared.ranges => {
            let (start, total) = header("content-range")
                .and_then(parse_content_range)
                .ok_or_else(|| RoundFailure {
                    http_status: Some(status),
                    ..RoundFailure::new(FailureKind::Unexpected, "an unreadable Content-Range")
                })?;
            if total.is_some_and(|total| total != size) || start != first {
                return Err(changed(format!(
                    "the link serves {} bytes from {start}, expected {size} from {first}",
                    total.map_or_else(|| "unknown".to_owned(), |total| total.to_string()),
                )));
            }
        }
        200 => {
            if let Some(length) = response.body().content_length()
                && length != size
            {
                return Err(changed(format!(
                    "the link serves {length} bytes, expected {size}"
                )));
            }
            if shared.ranges {
                return Err(End::NoRanges);
            }
        }
        // The content is shorter than it was, or the link serves only a part of it.
        416 => {
            return Err(changed(
                "the link ends before the end of the file".to_owned(),
            ));
        }
        _ => {
            let kind = match status {
                401 | 403 | 404 | 410 => FailureKind::LinkRefused,
                408 | 429 | 500..=599 => FailureKind::Transient,
                _ => FailureKind::Unexpected,
            };
            return Err(RoundFailure {
                kind,
                http_status: Some(status),
                message: format!("the server answered HTTP {status}"),
                retry_after_s: header("retry-after").and_then(|value| value.trim().parse().ok()),
            }
            .into());
        }
    }
    if shared.check_etag && !shared.part.matches_etag(header("etag")) {
        return Err(RoundFailure {
            http_status: Some(status),
            ..RoundFailure::new(FailureKind::Replaced, "the file on the server was replaced")
        }
        .into());
    }
    Ok(())
}

/// First byte and total size of `bytes 0-99/1234` (`*` as the total: not known).
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (range, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let start = range.split_once('-')?.0.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    Some((start, total))
}

fn connection_failure(error: &ureq::Error) -> RoundFailure {
    let message = match error {
        ureq::Error::Timeout(_) => "the server did not answer in time".to_owned(),
        ureq::Error::HostNotFound => "the server's address was not found".to_owned(),
        ureq::Error::Io(error) => format!("could not connect: {}", plain_io(error)),
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => {
            "the secure connection could not be made".to_owned()
        }
        // Other errors can quote the URL, whose query is a key to the file.
        _ => "the request failed".to_owned(),
    };
    RoundFailure::new(FailureKind::Transient, message)
}

/// An I/O error without whatever text a library wrapped into it.
fn plain_io(error: &std::io::Error) -> String {
    error
        .raw_os_error()
        .map_or_else(|| error.kind().to_string(), |_| error.to_string())
}

#[cfg(test)]
pub(crate) mod test_server;
#[cfg(test)]
mod tests;
