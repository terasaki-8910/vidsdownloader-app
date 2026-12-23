//! The partial file of a download and its record on disk, from which a later attempt (after
//! an error, a retry or a restart of the app) goes on.
//!
//! Next to `movie.mp4` a download keeps `movie.mp4.part` (the data, already at its full
//! length) and `movie.mp4.part.json` (what of it is there). The file is divided into pieces;
//! each one is filled from its start, so one number per piece says what is missing.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

/// Bytes per piece. Small enough that connections can share the last stretch of a file,
/// large enough that the record of a 100 GB file stays a few kilobytes.
pub const PIECE_BYTES: u64 = 16 * 1024 * 1024;

const RECORD_VERSION: u32 = 1;

/// What the record on disk holds.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    version: u32,
    /// Names the content: the same text means the same bytes.
    identity: String,
    size: u64,
    piece_bytes: u64,
    /// The server's ETag, compared only when `identity` does not vouch for the content.
    etag: Option<String>,
    /// Bytes present in each piece, counted from the piece's start.
    done: Vec<u64>,
}

/// What [`PartFile::open`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// Nothing usable was there; the download starts at zero.
    Fresh,
    /// An earlier attempt left this many bytes.
    Resumed(u64),
}

/// Why data was not written.
#[derive(Debug)]
pub enum WriteError {
    /// The round this connection belonged to has ended.
    Stale,
    Io(io::Error),
}

/// The open partial file of one download. Shared by the connections of a round.
#[derive(Debug)]
pub struct PartFile {
    target: PathBuf,
    size: u64,
    identity: String,
    piece_bytes: u64,
    inner: Mutex<Inner>,
}

#[derive(Debug)]
struct Inner {
    /// `None` once the download was finished.
    file: Option<File>,
    done: Vec<u64>,
    etag: Option<String>,
    /// Counts rounds. A connection writes only in the round it was started in, so one that
    /// is still stuck in a read when its round ends can never touch the file later.
    round: u64,
    changed: bool,
}

/// `<target>.part`, where the data goes until the download is complete.
pub fn part_path(target: &Path) -> PathBuf {
    with_suffix(target, ".part")
}

fn record_path(target: &Path) -> PathBuf {
    with_suffix(target, ".part.json")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

/// Removes what an unfinished download of `target` left behind. Files that are not there are
/// not an error.
pub fn discard(target: &Path) -> io::Result<()> {
    for path in [part_path(target), record_path(target)] {
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

impl PartFile {
    /// Opens the partial file of `target`, going on from an earlier attempt when its record
    /// names the same `identity` and `size`. The folder must exist.
    pub fn open(target: &Path, identity: &str, size: u64) -> io::Result<(Self, Opened)> {
        Self::open_with(target, identity, size, PIECE_BYTES)
    }

    pub(super) fn open_with(
        target: &Path,
        identity: &str,
        size: u64,
        piece_bytes: u64,
    ) -> io::Result<(Self, Opened)> {
        let part = part_path(target);
        let record = read_record(target)
            .filter(|record| {
                record.version == RECORD_VERSION
                    && record.identity == identity
                    && record.size == size
                    && record.piece_bytes == piece_bytes
                    && record.done.len() as u64 == size.div_ceil(piece_bytes)
            })
            .filter(|_| fs::metadata(&part).is_ok_and(|data| data.len() == size));
        let resumed = record.is_some();
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(!resumed)
            .open(&part)?;
        // Reserves the space on NTFS, so a full disk shows now and not after hours.
        file.set_len(size)?;
        let (done, etag) = match record {
            Some(record) => (record.done, record.etag),
            None => (
                vec![0; usize::try_from(size.div_ceil(piece_bytes)).unwrap_or(usize::MAX)],
                None,
            ),
        };
        let this = Self {
            target: target.to_owned(),
            size,
            identity: identity.to_owned(),
            piece_bytes,
            inner: Mutex::new(Inner {
                file: Some(file),
                done,
                etag,
                round: 0,
                changed: !resumed,
            }),
        };
        // A record longer than its piece can only be a damaged one.
        {
            let mut inner = this.lock();
            for index in 0..inner.done.len() {
                inner.done[index] = inner.done[index].min(this.piece_len(index));
            }
        }
        let opened = match this.downloaded() {
            0 => Opened::Fresh,
            bytes => Opened::Resumed(bytes),
        };
        this.save()?;
        Ok((this, opened))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub(super) fn piece_start(&self, index: usize) -> u64 {
        index as u64 * self.piece_bytes
    }

    pub(super) fn piece_len(&self, index: usize) -> u64 {
        self.piece_bytes
            .min(self.size.saturating_sub(self.piece_start(index)))
    }

    /// Bytes present in each piece.
    pub(super) fn done(&self) -> Vec<u64> {
        self.lock().done.clone()
    }

    pub(super) fn piece_done(&self, index: usize) -> u64 {
        self.lock().done[index]
    }

    /// Bytes present in the whole file.
    pub fn downloaded(&self) -> u64 {
        self.lock().done.iter().sum()
    }

    pub fn is_complete(&self) -> bool {
        self.downloaded() == self.size
    }

    /// Starts a round and returns its number, which every write must carry.
    pub(super) fn begin_round(&self) -> u64 {
        let mut inner = self.lock();
        inner.round += 1;
        inner.round
    }

    /// Ends the current round: from here on its connections cannot write.
    pub(super) fn end_round(&self) {
        self.lock().round += 1;
    }

    /// Appends `data` to piece `index`. The caller keeps `data` within the piece.
    pub(super) fn append(&self, round: u64, index: usize, data: &[u8]) -> Result<(), WriteError> {
        let start = self.piece_start(index);
        let mut inner = self.lock();
        if inner.round != round {
            return Err(WriteError::Stale);
        }
        let done = inner.done[index];
        debug_assert!(done + data.len() as u64 <= self.piece_len(index));
        let Some(file) = inner.file.as_mut() else {
            return Err(WriteError::Stale);
        };
        file.seek(SeekFrom::Start(start + done))
            .and_then(|_| file.write_all(data))
            .map_err(WriteError::Io)?;
        inner.done[index] = done + data.len() as u64;
        inner.changed = true;
        Ok(())
    }

    /// Compares the server's ETag with the one the present bytes came with, and remembers it.
    /// `false` when both are known and differ.
    pub(super) fn matches_etag(&self, etag: Option<&str>) -> bool {
        let mut inner = self.lock();
        match (&inner.etag, etag) {
            (Some(known), Some(etag)) => known == etag,
            (None, Some(etag)) => {
                inner.etag = Some(etag.to_owned());
                inner.changed = true;
                true
            }
            (_, None) => true,
        }
    }

    /// Forgets every byte: the content has changed, or it cannot be continued.
    pub fn restart(&self) {
        let mut inner = self.lock();
        inner.round += 1;
        inner.done.fill(0);
        inner.etag = None;
        inner.changed = true;
    }

    /// Writes the record, after the data it describes has reached the disk. Does nothing when
    /// nothing changed since the last time.
    pub fn save(&self) -> io::Result<()> {
        let (file, record) = {
            let mut inner = self.lock();
            if !inner.changed {
                return Ok(());
            }
            let Some(file) = inner.file.as_ref() else {
                return Ok(());
            };
            let file = file.try_clone()?;
            inner.changed = false;
            let record = Record {
                version: RECORD_VERSION,
                identity: self.identity.clone(),
                size: self.size,
                piece_bytes: self.piece_bytes,
                etag: inner.etag.clone(),
                done: inner.done.clone(),
            };
            (file, record)
        };
        // Outside the lock: the connections go on writing while the disk catches up.
        file.sync_data()?;
        let path = record_path(&self.target);
        let fresh = with_suffix(&path, ".new");
        fs::write(&fresh, serde_json::to_vec(&record)?)?;
        fs::rename(&fresh, &path)
    }

    /// Gives the download up: closes the file and removes it together with its record.
    pub fn abandon(&self) -> io::Result<()> {
        let mut inner = self.lock();
        inner.round += 1;
        inner.file = None;
        discard(&self.target)
    }

    /// Moves the complete file to `path`, in the same folder, and removes the record. The
    /// caller has checked the content. A file already at `path` is replaced.
    pub fn finish(&self, path: &Path) -> io::Result<()> {
        {
            let mut inner = self.lock();
            inner.round += 1;
            if let Some(file) = inner.file.take() {
                file.sync_all()?;
            }
        }
        fs::rename(part_path(&self.target), path)?;
        match fs::remove_file(record_path(&self.target)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

fn read_record(target: &Path) -> Option<Record> {
    serde_json::from_slice(&fs::read(record_path(target)).ok()?).ok()
}

/// Whether the disk has no room left for a write that failed with `error`.
pub fn is_disk_full(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIECE: u64 = 10;

    fn open(target: &Path, identity: &str, size: u64) -> (PartFile, Opened) {
        PartFile::open_with(target, identity, size, PIECE).unwrap()
    }

    #[test]
    fn an_interrupted_download_goes_on_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("映画 1.mp4");
        let (part, opened) = open(&target, "a", 25);
        assert_eq!(opened, Opened::Fresh);
        let round = part.begin_round();
        part.append(round, 0, b"0123456789").unwrap();
        part.append(round, 2, b"abc").unwrap();
        part.save().unwrap();
        drop(part);

        let (part, opened) = open(&target, "a", 25);
        assert_eq!(opened, Opened::Resumed(13));
        assert_eq!(part.done(), [10, 0, 3]);
        let round = part.begin_round();
        part.append(round, 1, b"ABCDEFGHIJ").unwrap();
        part.append(round, 2, b"de").unwrap();
        assert!(part.is_complete());
        part.finish(&target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"0123456789ABCDEFGHIJabcde");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn other_content_or_a_damaged_record_starts_again() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("f.bin");
        let fill = || {
            let (part, _) = open(&target, "a", 25);
            part.restart();
            let round = part.begin_round();
            part.append(round, 0, b"0123").unwrap();
            part.save().unwrap();
        };
        fill();
        assert_eq!(open(&target, "b", 25).1, Opened::Fresh);
        fill();
        assert_eq!(open(&target, "a", 26).1, Opened::Fresh);
        fill();
        fs::write(record_path(&target), b"{\"version\":1").unwrap();
        assert_eq!(open(&target, "a", 25).1, Opened::Fresh);
        fill();
        fs::write(part_path(&target), b"short").unwrap();
        assert_eq!(open(&target, "a", 25).1, Opened::Fresh);
        fill();
        assert_eq!(open(&target, "a", 25).1, Opened::Resumed(4));
    }

    #[test]
    fn a_connection_of_an_ended_round_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let (part, _) = open(&dir.path().join("f.bin"), "a", 25);
        let old = part.begin_round();
        part.end_round();
        let new = part.begin_round();
        assert!(matches!(part.append(old, 0, b"x"), Err(WriteError::Stale)));
        part.append(new, 0, b"y").unwrap();
        assert_eq!(part.downloaded(), 1);
    }

    #[test]
    fn discarding_removes_both_files_and_tolerates_none() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("f.bin");
        drop(open(&target, "a", 25));
        discard(&target).unwrap();
        discard(&target).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn etags_are_remembered_and_compared() {
        let dir = tempfile::tempdir().unwrap();
        let (part, _) = open(&dir.path().join("f.bin"), "a", 25);
        assert!(part.matches_etag(None));
        assert!(part.matches_etag(Some("\"1\"")));
        assert!(part.matches_etag(None));
        assert!(part.matches_etag(Some("\"1\"")));
        assert!(!part.matches_etag(Some("\"2\"")));
        part.restart();
        assert!(part.matches_etag(Some("\"2\"")));
    }
}
