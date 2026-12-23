//! What kind of file a share entry is.

use super::FileKind;

const ARCHIVE_TYPES: [&str; 11] = [
    "application/zip",
    "application/x-zip-compressed",
    "application/x-rar-compressed",
    "application/vnd.rar",
    "application/x-7z-compressed",
    "application/x-tar",
    "application/gzip",
    "application/x-gzip",
    "application/x-bzip2",
    "application/x-xz",
    "application/zstd",
];

/// From the MIME type when it says something, else from the extension.
pub fn file_kind(mime_type: &str, name: &str) -> FileKind {
    let mime = mime_type.trim().to_ascii_lowercase();
    if mime.starts_with("video/") {
        return FileKind::Video;
    }
    if mime.starts_with("image/") {
        return FileKind::Image;
    }
    if mime.starts_with("audio/") {
        return FileKind::Audio;
    }
    if ARCHIVE_TYPES.contains(&mime.as_str()) {
        return FileKind::Archive;
    }
    let Some((_, extension)) = name.rsplit_once('.') else {
        return FileKind::Other;
    };
    match extension.to_ascii_lowercase().as_str() {
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "flv" | "m4v" | "mpg" | "mpeg" | "ts"
        | "m2ts" | "3gp" | "rm" | "rmvb" | "vob" => FileKind::Video,
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "bmp" | "tif" | "tiff" | "heic"
        | "svg" => FileKind::Image,
        "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "opus" | "wma" => FileKind::Audio,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" => FileKind::Archive,
        _ => FileKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mime_type_wins_over_the_extension() {
        assert_eq!(file_kind("video/mp4", "a.jpg"), FileKind::Video);
        assert_eq!(file_kind("IMAGE/JPEG", "a"), FileKind::Image);
        assert_eq!(file_kind("audio/mpeg", "a.bin"), FileKind::Audio);
        assert_eq!(file_kind("application/zip", "a.mp4"), FileKind::Archive);
    }

    #[test]
    fn the_extension_decides_when_the_mime_type_does_not() {
        for (name, kind) in [
            ("a.b.MKV", FileKind::Video),
            ("photo.webp", FileKind::Image),
            ("song.flac", FileKind::Audio),
            ("set.7z", FileKind::Archive),
            ("notes.txt", FileKind::Other),
            ("mp4", FileKind::Other),
        ] {
            assert_eq!(file_kind("application/octet-stream", name), kind, "{name}");
            assert_eq!(file_kind("", name), kind, "{name}");
        }
    }
}
