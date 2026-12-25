//! Listing a share's folders, one page at a time.

use std::collections::{HashSet, VecDeque};

use serde_json::Value;

use super::api::{PikPakClient, ShareAccess, flag_u64, text};
use super::{PikPakError, ShareFile, ShareRef, file_kind};
use crate::queue::CancelToken;

/// Pages of a folder looked through for the name of a folder in it.
const NAME_PAGES: usize = 10;

/// One page of one folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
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
    /// Folders listed to their last page, the one the listing starts in included.
    pub folders_done: u32,
    /// Folders known so far, the one the listing starts in included.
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

/// The folder a listing starts in, and the way to it from the share's root. The default is the
/// root itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Start {
    pub ids: Vec<String>,
    pub names: Vec<String>,
}

enum Entry {
    Folder(String),
    File,
}

impl Entry {
    fn in_page(page: &FolderPage, id: &str) -> Option<Self> {
        if let Some(folder) = page.folders.iter().find(|folder| folder.id == id) {
            return Some(Self::Folder(folder.name.clone()));
        }
        page.files
            .iter()
            .any(|file| file.id == id)
            .then_some(Self::File)
    }
}

/// Finds the folder a share URL leads to, without reading the folders above it. A file at the
/// end of its path stands for its folder. The share's root when the path does not lead anywhere.
pub fn find_start(
    client: &PikPakClient,
    access: &ShareAccess,
    share: &ShareRef,
    cancel: &CancelToken,
) -> Result<Start, PikPakError> {
    let mut start = Start::default();
    for (depth, id) in share.path.iter().enumerate() {
        let parent = start.ids.last().map_or("", String::as_str);
        let placed = depth > 0 || share.from_root;
        match find_entry(client, access, parent, id, placed, cancel)? {
            Some(Entry::Folder(name)) => {
                start.ids.push(id.clone());
                start.names.push(name);
            }
            Some(Entry::File) if depth + 1 == share.path.len() => {}
            Some(Entry::File) | None => return Ok(Start::default()),
        }
    }
    Ok(start)
}

/// A file or folder of the folder `parent`, if it is there. `placed` says that it is there if
/// it exists at all.
fn find_entry(
    client: &PikPakClient,
    access: &ShareAccess,
    parent: &str,
    id: &str,
    placed: bool,
    cancel: &CancelToken,
) -> Result<Option<Entry>, PikPakError> {
    if parent.is_empty()
        && let Some(entry) = Entry::in_page(&access.root, id)
    {
        return Ok(Some(entry));
    }
    // One request, however full the folder above is, but it does not say where the entry is.
    let by_itself = || {
        let page = known(client.share_entry(access, id, cancel))?;
        Ok::<_, PikPakError>(page.and_then(|page| Entry::in_page(&page, id)))
    };
    if placed && let Some(entry) = by_itself()? {
        return Ok(Some(entry));
    }
    let mut page_token = String::new();
    for _ in 0..NAME_PAGES {
        let Some(page) = known(client.list_page_with(access, parent, &page_token, cancel))? else {
            return Ok(None);
        };
        let entry = Entry::in_page(&page, id);
        if entry.is_some() || page.next_page_token.is_empty() || page.next_page_token == page_token
        {
            return Ok(entry);
        }
        page_token = page.next_page_token;
    }
    // Not met among many.
    if !placed && let Some(entry) = by_itself()? {
        return Ok(Some(entry));
    }
    // Only its name is missing if there is something in it.
    let inside = known(client.list_page_with(access, id, "", cancel))?;
    Ok(inside
        .filter(|page| !(page.files.is_empty() && page.folders.is_empty()))
        .map(|_| Entry::Folder(nameless(id))))
}

/// `None` when PikPak refuses to say anything about an id, which must not end the listing.
fn known(answer: Result<FolderPage, PikPakError>) -> Result<Option<FolderPage>, PikPakError> {
    match answer {
        Ok(page) => Ok(Some(page)),
        Err(
            PikPakError::Api { .. }
            | PikPakError::ShareUnavailable { .. }
            | PikPakError::FileGone
            | PikPakError::InTrash
            | PikPakError::BadAnswer(_)
            | PikPakError::Http {
                status: 400..=428, ..
            },
        ) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Stands in for a name PikPak does not tell.
pub fn nameless(id: &str) -> String {
    let from = id.len().saturating_sub(10);
    format!("PikPak-{}", id.get(from..).unwrap_or(id))
}

struct Pending {
    id: String,
    names: Vec<String>,
    ids: Vec<String>,
}

/// Lists the folder `start` and everything below it, breadth first and one request at a time
/// (parallel listing trips PikPak's checks), handing over one batch per page.
pub fn list_tree(
    client: &PikPakClient,
    access: &ShareAccess,
    start: &Start,
    cancel: &CancelToken,
    on_batch: &mut dyn FnMut(TreeBatch),
) -> Result<(), PikPakError> {
    let mut queue = VecDeque::from([Pending {
        id: start.ids.last().cloned().unwrap_or_default(),
        names: start.names.clone(),
        ids: start.ids.clone(),
    }]);
    let mut seen: HashSet<String> = start.ids.iter().cloned().collect();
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
