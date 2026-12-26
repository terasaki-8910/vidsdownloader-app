//! PikPak share links: listing a share, getting download links for its files, and running a
//! chosen file's download.
//!
//! The one site with code of its own in the app (SPEC.md, Decisions 2026-12-23): yt-dlp has no
//! extractor for PikPak shares, and a share is a folder tree to choose from, not a video page.
//! Everything PikPak-specific stays in this module; the resumable HTTP download it uses
//! (`crate::transfer`) knows nothing about PikPak.
//!
//! The types here are the contract between the parts built in parallel; change them only
//! together with every part that uses them.

mod accounts;
#[cfg(test)]
mod accounts_tests;
mod api;
#[cfg(test)]
mod api_tests;
mod copies;
#[cfg(test)]
mod copies_tests;
mod gate;
mod gcid;
mod job;
mod kind;
mod listing;
mod share_url;
mod sign;
mod target;

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use accounts::{AccountState, Accounts};
pub use api::{DownloadLink, Endpoints, PikPakClient, Session, SessionStore, ShareAccess};
pub use copies::{Copies, CopyStore, OwnCopy, Quota};
pub use job::{Downloader, Grant, Limits, LinkSource};
pub use kind::file_kind;
pub use listing::{
    FolderEntry, FolderPage, ShareFolder, Start, TreeBatch, find_start, list_tree, nameless,
};
pub use share_url::{parse_share_url, share_page_url};
pub use sign::{WEB_LOGIN_KEY, new_device_id};
pub use target::discard_partial;

use crate::types::ErrorCategory;

/// The site name shown in Downloads and stored in the library.
pub const SITE_NAME: &str = "PikPak";

/// What a file is, from its MIME type and extension; the picker filters by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileKind {
    Video,
    Image,
    Audio,
    Archive,
    Other,
}

/// A share link: `https://mypikpak.com/s/<share_id>[/<folder or file id>...]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareRef {
    pub share_id: String,
    /// The ids the URL's path names, from the share's root down: folders, and at the end
    /// perhaps a file. Empty when the path names none.
    pub path: Vec<String>,
    /// Whether `path` starts in the root for sure. A single id written plainly may belong to a
    /// folder further down.
    pub from_root: bool,
    /// Every id-like part of the URL (path segments after the share id, then query values),
    /// in order. One of them may name the folder or the file the page was showing.
    pub hints: Vec<String>,
}

/// One file of a share, as listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareFile {
    pub id: String,
    pub name: String,
    /// Names of the folders above the file, from the share's root.
    pub folder: Vec<String>,
    /// Ids of the same folders, in the same order.
    pub folder_ids: Vec<String>,
    /// Bytes; 0 when PikPak does not say.
    pub size: u64,
    pub kind: FileKind,
    /// PikPak's content hash (GCID, 40 hex digits), when the listing has one.
    pub hash: Option<String>,
    pub thumbnail_url: Option<String>,
    /// Whole seconds.
    pub duration_s: Option<u64>,
}

/// What happens to the copy the app made in the user's own drive once the file is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OwnCopies {
    /// The user's drive is never changed beyond adding the copies.
    #[default]
    Keep,
    /// Recoverable, but files in the trash still use the drive's space.
    Trash,
    /// Gone for good, which makes room for the next copy.
    Delete,
}

/// The file one queued job downloads. Stored in the job's options, so a retry or a restart
/// needs no new listing. Holds no token and no signed URL.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PikPakItem {
    pub share_id: String,
    pub file_id: String,
    /// The file's own name in the share, extension included.
    pub name: String,
    /// Folder names below the download folder the file is saved in, as PikPak spells them.
    pub folder: Vec<String>,
    /// Ids of the share's folders above the file.
    pub folder_ids: Vec<String>,
    pub size: u64,
    pub hash: Option<String>,
    pub kind: FileKind,
    pub thumbnail_url: Option<String>,
    /// Whole seconds.
    pub duration_s: Option<u64>,
    /// The share's own password, for shares that have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_code: Option<String>,
    /// The copy of this file the app saved to the user's own drive to download it from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_file_id: Option<String>,
    /// When the app asked for that copy, in Unix seconds: only a file made since then is the
    /// app's to delete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_copied_at: Option<i64>,
    /// The share's own link was found to end before the end of the file, as it does for
    /// viewers of most shared videos: from then on only a copy is asked for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub share_is_short: bool,
    /// Where the partial file is, once decided: a retry continues it. It is the path the file
    /// is saved at, or one in the app's own folder when that is on a network drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<PathBuf>,
}

impl fmt::Debug for PikPakItem {
    /// Without the share's password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PikPakItem")
            .field("share_id", &self.share_id)
            .field("file_id", &self.file_id)
            .field("name", &self.name)
            .field("folder", &self.folder)
            .field("size", &self.size)
            .field("own_file_id", &self.own_file_id)
            .field("share_is_short", &self.share_is_short)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl PikPakItem {
    /// The title Downloads and the library show: a media file's name without its extension.
    pub fn title(&self) -> String {
        let media = matches!(
            self.kind,
            FileKind::Video | FileKind::Image | FileKind::Audio
        );
        match self.name.rsplit_once('.') {
            Some((stem, _)) if media && !stem.is_empty() => stem.to_owned(),
            _ => self.name.clone(),
        }
    }
}

/// Why a PikPak request could not give what was asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PikPakError {
    #[error("this is not a PikPak share link")]
    NotAShareLink,
    #[error("PikPak could not be reached: {0}")]
    Network(String),
    #[error("PikPak answered HTTP {status}")]
    Http {
        status: u16,
        retry_after_s: Option<u64>,
    },
    /// An API error this module has no name for.
    #[error("PikPak refused the request ({code} {error}): {message}")]
    Api {
        /// The answer's HTTP status; 0 for an error inside a successful answer.
        status: u16,
        code: i64,
        error: String,
        message: String,
    },
    /// The share is gone, expired or blocked; `status` is PikPak's own word.
    #[error("the share is not available ({status}): {message}")]
    ShareUnavailable { status: String, message: String },
    #[error("the share needs a password")]
    PassCodeRequired,
    #[error("the share's password is wrong")]
    PassCodeWrong,
    #[error("the file is no longer in the share")]
    FileGone,
    #[error("the file is in the trash of its PikPak drive")]
    InTrash,
    /// Without a login PikPak offers no complete file: nothing, or a shortened preview.
    #[error("log in to PikPak to download the complete file")]
    LoginRequired { preview_bytes: Option<u64> },
    #[error("the PikPak login has expired; log in again")]
    LoginExpired,
    #[error("PikPak asks for a human check; log in again in the app's browser")]
    HumanCheck,
    #[error("the PikPak drive has no room for a copy of the file")]
    DriveFull,
    #[error("PikPak's daily limit for this account is reached: {0}")]
    DailyLimit(String),
    /// The next account can take over, but only one is used at a time.
    #[error("the limit is reached; other downloads still use this account")]
    AccountInUse,
    #[error("this PikPak account is registered already")]
    KnownAccount,
    #[error("PikPak asks for fewer requests: {0}")]
    TooFrequent(String),
    /// The copy is in the drive, but PikPak hands out no link for it and does not say why.
    #[error("PikPak gives no download link for the copy in the drive ({0})")]
    CopyWithoutLink(String),
    #[error("PikPak sent an answer that could not be read: {0}")]
    BadAnswer(String),
    #[error("canceled")]
    Canceled,
}

impl PikPakError {
    /// Whether trying the same request again later cannot help: the user has to act, or the
    /// file is gone. Everything else is worth another try.
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::Network(_)
            | Self::Http { .. }
            | Self::Api { .. }
            | Self::AccountInUse
            | Self::TooFrequent(_)
            | Self::CopyWithoutLink(_)
            | Self::BadAnswer(_) => false,
            Self::NotAShareLink
            | Self::ShareUnavailable { .. }
            | Self::PassCodeRequired
            | Self::PassCodeWrong
            | Self::FileGone
            | Self::InTrash
            | Self::LoginRequired { .. }
            | Self::LoginExpired
            | Self::KnownAccount
            | Self::HumanCheck
            | Self::DriveFull
            | Self::DailyLimit(_)
            | Self::Canceled => true,
        }
    }

    /// The category a failed row shows.
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::NotAShareLink => ErrorCategory::UnsupportedUrl,
            Self::Network(_) | Self::Http { .. } => ErrorCategory::Network,
            Self::ShareUnavailable { .. }
            | Self::PassCodeRequired
            | Self::PassCodeWrong
            | Self::FileGone
            | Self::InTrash => ErrorCategory::Unavailable,
            Self::LoginRequired { .. }
            | Self::LoginExpired
            | Self::KnownAccount
            | Self::HumanCheck => ErrorCategory::LoginRequired,
            Self::DailyLimit(_) | Self::AccountInUse => ErrorCategory::DailyLimit,
            Self::TooFrequent(_) => ErrorCategory::RateLimited,
            Self::DriveFull => ErrorCategory::DriveFull,
            Self::Api { .. } | Self::CopyWithoutLink(_) | Self::BadAnswer(_) | Self::Canceled => {
                ErrorCategory::Unknown
            }
        }
    }
}
