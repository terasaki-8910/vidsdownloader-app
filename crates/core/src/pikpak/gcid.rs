//! GCID, the content hash PikPak lists for each file: the SHA-1 of the SHA-1s of the file's
//! blocks, whose size grows with the file.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha1::{Digest, Sha1};

use crate::queue::CancelToken;

const SMALLEST_BLOCK: u64 = 256 * 1024;
const LARGEST_BLOCK: u64 = 2 * 1024 * 1024;
/// Blocks double in size until the file has at most this many of them.
const BLOCKS: u64 = 512;

fn block_size(size: u64) -> u64 {
    let mut block = SMALLEST_BLOCK;
    while block < LARGEST_BLOCK && size > block * BLOCKS {
        block *= 2;
    }
    block
}

/// The GCID of the file at `path` as 40 upper-case hex digits; `None` once `cancel` is
/// cancelled. Reads the whole file.
pub fn file_gcid(path: &Path, cancel: &CancelToken) -> io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut block = vec![0_u8; usize::try_from(block_size(size)).expect("at most 2 MiB")];
    let mut whole = Sha1::new();
    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let mut filled = 0;
        while filled < block.len() {
            match file.read(&mut block[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if filled == 0 {
            break;
        }
        whole.update(Sha1::digest(&block[..filled]));
    }
    let mut text = String::with_capacity(40);
    for byte in whole.finalize() {
        let _ = write!(text, "{byte:02X}");
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_grow_with_the_file() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(block_size(0), 256 * 1024);
        assert_eq!(block_size(128 * MIB), 256 * 1024);
        assert_eq!(block_size(128 * MIB + 1), 512 * 1024);
        assert_eq!(block_size(256 * MIB + 1), MIB);
        assert_eq!(block_size(512 * MIB + 1), 2 * MIB);
        assert_eq!(block_size(100 * 1024 * MIB), 2 * MIB);
    }

    #[test]
    fn a_file_hashes_block_by_block() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let data: Vec<u8> = (0..600_000_u32).map(|index| (index % 249) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        // The definition spelled out: three blocks of at most 256 KiB.
        let mut whole = Sha1::new();
        for block in data.chunks(256 * 1024) {
            whole.update(Sha1::digest(block));
        }
        let expected: String = whole
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect();
        let cancel = CancelToken::new();
        assert_eq!(file_gcid(&path, &cancel).unwrap(), Some(expected));
        cancel.cancel();
        assert_eq!(file_gcid(&path, &cancel).unwrap(), None);
    }
}
