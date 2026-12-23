//! Listing a share's folders, one page at a time.

use std::collections::{HashSet, VecDeque};

use serde_json::Value;

use super::api::{PikPakClient, ShareAccess, flag_u64, text};
use super::{PikPakError, ShareFile, file_kind};
use crate::queue::CancelToken;

/// One page of one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPage {
    /// `folder` and `folder_ids` are empty here: only [`list_tree`] knows the way down.
    pub files: Vec<ShareFile>,
    pub folders: Vec<FolderEntry>,
    /// Empty on the last page.
    pub next_page_token: String,
}

/// A folder as one page names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    pub id: String,
    pub name: String,
}

/// What one page added to the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeBatch {
    pub files: Vec<ShareFile>,
    pub folders: Vec<ShareFolder>,
    /// Folders listed to their last page, the share's root included.
    pub folders_done: u32,
    /// Folders known so far, the share's root included.
    pub folders_found: u32,
}

/// A folder of the share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareFolder {
    pub id: String,
    pub name: String,
    /// Ids of the folders above it, from the share's root.
    pub parent_ids: Vec<String>,
}

struct Pending {
    id: String,
    names: Vec<String>,
    ids: Vec<String>,
}

/// Lists the whole share, breadth first and one request at a time (parallel listing trips
/// PikPak's checks), handing over one batch per page.
pub fn list_tree(
    client: &PikPakClient,
    access: &ShareAccess,
    cancel: &CancelToken,
    on_batch: &mut dyn FnMut(TreeBatch),
) -> Result<(), PikPakError> {
    let mut queue = VecDeque::from([Pending {
        id: String::new(),
        names: Vec::new(),
        ids: Vec::new(),
    }]);
    let mut seen = HashSet::new();
    let (mut done, mut found) = (0_u32, 1_u32);
    while let Some(folder) = queue.pop_front() {
        let mut page_token = String::new();
        let mut tokens = HashSet::new();
        loop {
            let page = client.list_page_with(access, &folder.id, &page_token, cancel)?;
            let mut folders = Vec::new();
            for entry in page.folders {
                if !seen.insert(entry.id.clone()) {
                    continue;
                }
                found += 1;
                let mut names = folder.names.clone();
                names.push(entry.name.clone());
                let mut ids = folder.ids.clone();
                ids.push(entry.id.clone());
                queue.push_back(Pending {
                    id: entry.id.clone(),
                    names,
                    ids,
                });
                folders.push(ShareFolder {
                    id: entry.id,
                    name: entry.name,
                    parent_ids: folder.ids.clone(),
                });
            }
            let mut files = page.files;
            for file in &mut files {
                file.folder.clone_from(&folder.names);
                file.folder_ids.clone_from(&folder.ids);
            }
            let last = page.next_page_token.is_empty();
            if last {
                done += 1;
            }
            on_batch(TreeBatch {
                files,
                folders,
                folders_done: done,
                folders_found: found,
            });
            if last {
                break;
            }
            // A token that comes back would list the same pages forever.
            if !tokens.insert(page.next_page_token.clone()) {
                return Err(PikPakError::BadAnswer(
                    "the listing repeats its pages".to_owned(),
                ));
            }
            page_token = page.next_page_token;
        }
    }
    Ok(())
}

impl FolderPage {
    pub(super) fn from_body(body: &Value) -> Self {
        let mut page = Self {
            files: Vec::new(),
            folders: Vec::new(),
            next_page_token: text(&body["next_page_token"]).to_owned(),
        };
        for entry in body["files"].as_array().into_iter().flatten() {
            let id = text(&entry["id"]);
            if id.is_empty() {
                continue;
            }
            let name = text(&entry["name"]);
            if text(&entry["kind"]) == "drive#folder" {
                page.folders.push(FolderEntry {
                    id: id.to_owned(),
                    name: name.to_owned(),
                });
                continue;
            }
            let hash = text(&entry["hash"]);
            let thumbnail = text(&entry["thumbnail_link"]);
            page.files.push(ShareFile {
                id: id.to_owned(),
                name: name.to_owned(),
                folder: Vec::new(),
                folder_ids: Vec::new(),
                size: flag_u64(&entry["size"]).unwrap_or(0),
                kind: file_kind(text(&entry["mime_type"]), name),
                hash: (hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                    .then(|| hash.to_owned()),
                thumbnail_url: thumbnail
                    .starts_with("https://")
                    .then(|| thumbnail.to_owned()),
                duration_s: flag_u64(&entry["params"]["duration"]),
            });
        }
        page
    }
}
