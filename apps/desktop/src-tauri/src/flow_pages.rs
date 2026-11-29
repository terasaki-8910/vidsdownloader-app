//! The pages replays end on (a series, a playlist), listed the way a pasted URL is: yt-dlp's
//! flat list with the cookies of the site's selected account. A series becomes its videos
//! before anything is queued, so the tray shows what will be downloaded.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager};
use vids_core::args::Cookies;
use vids_core::executor::{ExecutorConfig, ListProbe, YtDlpExecutor, list_items};
use vids_core::queue::CancelToken;

use crate::sources::managed_tools;
use crate::state::{self, AppState, TARGET_OS};

/// How long one listing may run before it is given up (the page is then queued as it is).
const LIST_TIMEOUT: Duration = Duration::from_secs(120);

static LIST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// One video of a listed page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowEntry {
    pub url: String,
    pub title: Option<String>,
}

/// The videos of `url` as yt-dlp lists them, or `None` when it is not a list, the listing
/// failed, or it has an entry reachable only as an item number of the list (the page is then
/// queued as it is, and the job splits it the usual way).
pub async fn list_page(app: &AppHandle, url: &str, cancel: &CancelToken) -> Option<Vec<FlowEntry>> {
    let state = app.state::<AppState>();
    let tools = match managed_tools(&state) {
        Ok(tools) => tools,
        Err(failure) => {
            eprintln!("could not list {url}: {}", failure.message);
            return None;
        }
    };
    // The name starts with `cookies-` and ends in `.txt`, so a copy left by a crash is removed
    // at the next start.
    let file_name = format!(
        "cookies-flow-list-{}.txt",
        LIST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let prepared = state::account_cookies(
        &state.store,
        &state.work_dir,
        &file_name,
        "flow list",
        url,
        |account_id, domains| state::in_app_cookie_text(&state.browser, app, account_id, domains),
    )
    .await;
    let cookies = prepared
        .as_ref()
        .map_or(Cookies::None, |prepared| prepared.cookies.clone());
    let executor = YtDlpExecutor::new(
        ExecutorConfig {
            tools,
            work_dir: state.work_dir.clone(),
            target_os: TARGET_OS,
            gallery_dl: None,
        },
        Arc::clone(&state.store),
    )
    .with_list_probe_timeout(LIST_TIMEOUT);
    let probe = executor.probe_list(url, cookies, cancel).await;
    // `prepared` keeps the cookie file until yt-dlp has finished.
    drop(prepared);
    match probe {
        Ok(ListProbe::List { json, .. }) => entries_of(url, &json),
        Ok(ListProbe::NotAList) => None,
        Err(failure) => {
            eprintln!("could not list {url}: {}", failure.message);
            None
        }
    }
}

/// The entries of a flat list, each with a URL of its own; `None` for an empty list or one with
/// an entry that can only be reached as an item number of the list.
fn entries_of(url: &str, json: &Value) -> Option<Vec<FlowEntry>> {
    let items = list_items(url, json);
    if items.is_empty() || items.iter().any(|item| item.playlist_item.is_some()) {
        return None;
    }
    Some(
        items
            .into_iter()
            .map(|item| FlowEntry {
                url: item.url,
                title: item.title,
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::entries_of;
    use serde_json::json;

    #[test]
    fn a_series_becomes_its_videos_in_order() {
        let series = json!({
            "_type": "playlist",
            "entries": [
                { "ie_key": "Niconico", "id": "so1001", "url": "https://www.nicovideo.jp/watch/so1001", "title": "第1話" },
                { "ie_key": "Niconico", "id": "so1002", "url": "https://www.nicovideo.jp/watch/so1002", "title": "第2話" }
            ]
        });
        let entries = entries_of("https://www.nicovideo.jp/series/1", &series).unwrap();
        let urls = entries
            .iter()
            .map(|entry| entry.url.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            urls,
            [
                "https://www.nicovideo.jp/watch/so1001",
                "https://www.nicovideo.jp/watch/so1002"
            ]
        );
        assert_eq!(entries[1].title.as_deref(), Some("第2話"));
    }

    #[test]
    fn a_list_without_own_urls_or_without_entries_stays_a_page() {
        let numbered = json!({ "_type": "playlist", "entries": [ { "title": "only as item 1" } ] });
        assert!(entries_of("https://example.test/list", &numbered).is_none());
        let empty = json!({ "_type": "playlist", "entries": [] });
        assert!(entries_of("https://example.test/list", &empty).is_none());
    }
}
