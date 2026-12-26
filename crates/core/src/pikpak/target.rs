//! Where a file of a share is saved: its own folders and name below the download folder,
//! adjusted only where the operating system would refuse them.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::naming::{MAX_NAME_BYTES, TargetOs, sanitize_file_part};
use crate::queue::CancelToken;
use crate::transfer::{self, PartFile};

/// Room for ` (99)` and the partial download's `.part.json.new`.
const SUFFIX_RESERVE: usize = 20;
const COPY_BUFFER: usize = 4 * 1024 * 1024;
/// The longest extension kept whole when a name is shortened, dot included.
const MAX_EXTENSION: usize = 12;
/// A folder name is never shortened below this many units.
const SHORTEST_FOLDER: usize = 12;

/// Device names Windows reserves, with any extension.
const RESERVED: &[&str] = &["con", "prn", "aux", "nul"];

/// The save path for `folders`/`name` below `dest_dir`. Characters the system refuses are
/// replaced as in every other file name of the app. A path too long for the system is
/// shortened in its file name first, then in its folder names, longest first; `None` when
/// even that does not fit. No name is longer than [`MAX_NAME_BYTES`].
pub fn target_path(
    dest_dir: &Path,
    folders: &[String],
    name: &str,
    os: TargetOs,
) -> Option<PathBuf> {
    let mut parts: Vec<String> = folders.iter().map(|part| clean(part, os)).collect();
    let name = clean(name, os);
    let (stem, extension) = split_extension(&name);
    let base = length(&dest_dir.to_string_lossy(), os);
    let (whole, single): (usize, usize) = match os {
        TargetOs::Windows => (259, 255),
        TargetOs::MacOs => (1023, 255),
    };

    for part in &mut parts {
        *part = shorten_bytes(&shorten(part, single, os), MAX_NAME_BYTES);
    }
    let stem = &shorten_bytes(stem, MAX_NAME_BYTES - SUFFIX_RESERVE - extension.len());
    let tail = length(extension, os) + SUFFIX_RESERVE;
    loop {
        let folder_units: usize = parts.iter().map(|part| length(part, os) + 1).sum();
        // What the file's stem may take: the rest of the path, and of a single name.
        let room = whole
            .saturating_sub(base + 1 + folder_units + tail)
            .min(single - tail);
        if room >= length(stem, os).min(SHORTEST_FOLDER) {
            let file = format!("{}{extension}", shorten(stem, room, os));
            return Some(
                parts
                    .iter()
                    .fold(dest_dir.to_owned(), |path, part| path.join(part))
                    .join(file),
            );
        }
        let longest = parts
            .iter_mut()
            .max_by_key(|part| length(part, os))
            .filter(|part| length(part, os) > SHORTEST_FOLDER)?;
        let shorter = length(longest, os) - 1;
        *longest = shorten(longest, shorter, os);
    }
}

/// `path` with ` (2)`, ` (3)`, … before its extension.
fn numbered(path: &Path, number: u32) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, extension) = split_extension(&name);
    path.with_file_name(format!("{stem} ({number}){extension}"))
}

/// `wanted`, or the first numbered name no file has.
pub fn free_name(wanted: &Path) -> PathBuf {
    let mut candidate = wanted.to_owned();
    let mut number = 2;
    while candidate.exists() {
        candidate = numbered(wanted, number);
        number += 1;
    }
    candidate
}

/// Makes the folder and claims `wanted`, or the first numbered name nothing uses: neither a
/// file nor another job's partial file. Claiming creates the empty partial file, so two jobs
/// that start together never share one.
pub fn claim(wanted: &Path) -> io::Result<PathBuf> {
    static CLAIMING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = CLAIMING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(folder) = wanted.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut candidate = wanted.to_owned();
    for number in 2..10_000 {
        if !candidate.exists() {
            match fs::File::create_new(transfer::part_path(&candidate)) {
                Ok(_) => return Ok(candidate),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        candidate = numbered(wanted, number);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every numbered name is taken",
    ))
}

/// Moves the complete download `part`, kept at `staged`, to `wanted` or the first free
/// numbered name, on another drive. Until all of it is there it has the name of a partial
/// file. `None` when canceled; then, and on an error, `part` stays for another try and nothing
/// is left at the other end.
pub fn deliver(
    part: &PartFile,
    staged: &Path,
    wanted: &Path,
    cancel: &CancelToken,
) -> io::Result<Option<PathBuf>> {
    let claimed = claim(wanted)?;
    let fresh = transfer::part_path(&claimed);
    let moved = copy(&transfer::part_path(staged), &fresh, cancel).and_then(|complete| {
        if !complete {
            return Ok(None);
        }
        let path = free_name(&claimed);
        fs::rename(&fresh, &path).map(|()| Some(path))
    });
    if !matches!(moved, Ok(Some(_))) {
        let _ = fs::remove_file(&fresh);
        return moved;
    }
    if let Err(error) = part.abandon() {
        eprintln!("could not remove a file that was moved: {error}");
    }
    moved
}

/// Whether all was copied: `false` when canceled.
fn copy(from: &Path, to: &Path, cancel: &CancelToken) -> io::Result<bool> {
    let (mut from, mut to) = (fs::File::open(from)?, fs::File::create(to)?);
    let mut buffer = vec![0; COPY_BUFFER];
    loop {
        if cancel.is_cancelled() {
            return Ok(false);
        }
        match from.read(&mut buffer)? {
            0 => break,
            count => to.write_all(&buffer[..count])?,
        }
    }
    to.sync_all()?;
    Ok(true)
}

/// Removes what an unfinished download left next to its save path. The finished file, if
/// there is one, stays.
pub fn discard_partial(target: &Path) -> io::Result<()> {
    transfer::discard(target)
}

fn clean(part: &str, os: TargetOs) -> String {
    let part = sanitize_file_part(part);
    let trimmed = part.trim_end_matches(['.', ' ']).trim_start();
    if trimmed.is_empty() {
        return "_".to_owned();
    }
    let stem = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let numbered_device = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|digit| matches!(digit.as_bytes(), [b'1'..=b'9']))
    };
    if os == TargetOs::Windows
        && (RESERVED.contains(&stem.as_str()) || numbered_device("com") || numbered_device("lpt"))
    {
        return format!("_{trimmed}");
    }
    trimmed.to_owned()
}

/// Splits `movie.mp4` into `movie` and `.mp4`; a very long "extension" is part of the name.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && name.len() - dot <= MAX_EXTENSION => name.split_at(dot),
        _ => (name, ""),
    }
}

/// The length the system counts: UTF-16 units on Windows, bytes on macOS.
fn length(text: &str, os: TargetOs) -> usize {
    match os {
        TargetOs::Windows => text.encode_utf16().count(),
        TargetOs::MacOs => text.len(),
    }
}

/// `text` cut to at most `limit` bytes of UTF-8, whatever the system counts.
fn shorten_bytes(text: &str, limit: usize) -> String {
    shorten(text, limit, TargetOs::MacOs)
}

fn shorten(text: &str, limit: usize, os: TargetOs) -> String {
    if length(text, os) <= limit {
        return text.to_owned();
    }
    let mut used = 0;
    let mut end = text.len();
    for (index, character) in text.char_indices() {
        used += match os {
            TargetOs::Windows => character.len_utf16(),
            TargetOs::MacOs => character.len_utf8(),
        };
        if used > limit {
            end = index;
            break;
        }
    }
    text[..end].trim_end_matches(['.', ' ']).to_owned()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn folders(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn folders_and_names_stay_as_they_are_where_the_system_allows() {
        let path = target_path(
            Path::new("D"),
            &folders(&["共有", "2026 / 春", "..", "CON"]),
            "a:b? .mp4",
            TargetOs::Windows,
        )
        .unwrap();
        let parts: Vec<_> = path
            .iter()
            .map(|part| part.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            parts,
            ["D", "共有", "2026 ⧸ 春", "_", "_CON", "a：b？ .mp4"]
        );
    }

    #[test]
    fn a_long_name_is_shortened_and_keeps_its_extension() {
        let path = target_path(
            Path::new("D"),
            &folders(&["f"]),
            &format!("{}.mp4", "長".repeat(400)),
            TargetOs::Windows,
        )
        .unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("長.mp4"));
        assert!(name.len() <= MAX_NAME_BYTES - SUFFIX_RESERVE);
        assert!(name.len() > MAX_NAME_BYTES - SUFFIX_RESERVE - "長".len());
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = dir.path().join("a").join("v.mp4");
        assert_eq!(claim(&wanted).unwrap(), wanted);
        assert_eq!(claim(&wanted).unwrap(), wanted.with_file_name("v (2).mp4"));
        fs::write(wanted.with_file_name("v (3).mp4"), "x").unwrap();
        assert_eq!(claim(&wanted).unwrap(), wanted.with_file_name("v (4).mp4"));
    }

    proptest! {
        #[test]
        fn paths_always_fit(
            names in proptest::collection::vec("\\PC{0,120}", 0..6),
            name in "\\PC{0,300}",
            windows in any::<bool>(),
        ) {
            let (os, dest) = if windows {
                (TargetOs::Windows, "C:\\Users\\someone\\Videos\\vidsdownloader")
            } else {
                (TargetOs::MacOs, "/Users/someone/Movies/vidsdownloader")
            };
            let path = target_path(Path::new(dest), &names, &name, os).unwrap();
            let below = path.strip_prefix(dest).unwrap();
            prop_assert_eq!(below.iter().count(), names.len() + 1);
            for part in below.iter() {
                let part = part.to_string_lossy();
                prop_assert!(!part.is_empty() && !part.ends_with(['.', ' ']), "{:?}", part);
                prop_assert!(length(&part, os) <= 255 && part.len() <= MAX_NAME_BYTES);
            }
            let whole = length(&path.to_string_lossy(), os) + SUFFIX_RESERVE;
            let limit = if windows { 259 } else { 1023 };
            prop_assert!(whole <= limit);
        }
    }
}
