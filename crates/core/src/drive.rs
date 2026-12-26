//! Whether a folder is on a network drive.
//!
//! Such a drive is often a mount that sends every closed file to a server (rclone, a synced
//! WebDAV drive): an unfinished file put there is uploaded, over and over, or left behind.

use std::path::Path;

/// Whether `folder` is on a drive of another computer or service, connected or not. `false`
/// when the system does not say.
pub fn is_remote(folder: &Path) -> bool {
    platform::is_remote(folder)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod platform {
    use std::path::{Component, Path, Prefix};

    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};

    /// `DRIVE_REMOTE` of `GetDriveTypeW`.
    const REMOTE: u32 = 4;

    pub fn is_remote(folder: &Path) -> bool {
        let Some(Component::Prefix(prefix)) = folder.components().next() else {
            return false;
        };
        let letter = match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return true,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => return false,
        };
        let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: `root` is a NUL-terminated UTF-16 string that outlives the call.
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        kind == REMOTE || file_system(&root).starts_with("FUSE")
    }

    /// The name of the drive's file system, such as `NTFS`. A WinFsp mount can pass for a
    /// local disk but is called `FUSE-…`. Empty when the drive is not there.
    fn file_system(root: &[u16; 4]) -> String {
        let mut name = [0_u16; 64];
        // SAFETY: `root` is NUL-terminated, `name` is writable for the length given, and the
        // values not asked for may be null.
        let known = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            )
        };
        if known == 0 {
            return String::new();
        }
        let end = name
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(name.len());
        String::from_utf16_lossy(&name[..end])
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub fn is_remote(folder: &Path) -> bool {
        // The folder may not have been made yet.
        let Some(there) = folder.ancestors().find(|path| path.exists()) else {
            return false;
        };
        let Ok(path) = CString::new(there.as_os_str().as_bytes()) else {
            return false;
        };
        let mut found = MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: `path` is NUL-terminated and `found` is writable; it is read only after the
        // call has filled it.
        let flags = unsafe {
            if libc::statfs(path.as_ptr(), found.as_mut_ptr()) != 0 {
                return false;
            }
            found.assume_init().f_flags
        };
        flags & (libc::MNT_LOCAL as u32) == 0
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use std::path::Path;

    pub fn is_remote(_folder: &Path) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_systems_own_disk_is_not_remote() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_remote(dir.path()));
        assert!(!is_remote(&dir.path().join("not made yet")));
        assert!(!is_remote(Path::new("relative")));
    }

    #[cfg(windows)]
    #[test]
    fn a_share_of_another_computer_is_remote() {
        assert!(is_remote(Path::new(r"\\server\share\videos")));
        assert!(is_remote(Path::new(r"\\?\UNC\server\share")));
    }
}
