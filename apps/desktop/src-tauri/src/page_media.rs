//! Find media loaded by a page that yt-dlp itself does not support, and where a link leads
//! that only leads on to another page.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tauri::{AppHandle, Url};
use vids_core::args::Preset;
use vids_core::executor::{PageMedia, PageMediaChoice};
use vids_core::page_gate::{GateSignals, looks_like_gate};
use vids_core::page_link;
use vids_core::page_media::{MediaCandidate, MediaChoice, PlayerHint, QualityLimit, add_candidate};
use vids_core::queue::{CancelToken, JobFailure, JobSink};
use vids_core::store::Store;
use vids_core::types::ErrorCategory;

use crate::browser::{BrowserManager, BrowserProfile, MEDIA_SCRIPT, ResourceResponse};
use crate::collector::COLLECTOR_SCRIPT;
use crate::sites;
use crate::state::lock_recover;

const FIRST_CANDIDATE_GRACE: Duration = Duration::from_secs(3);
const PLAY_AFTER: Duration = Duration::from_secs(10);
const SEARCH_LIMIT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// A page that looks like a confirmation page is looked at again after this long: pages
/// that lead on by themselves often show a "continue" button meanwhile.
const GATE_CONFIRM: Duration = Duration::from_secs(5);
/// How long a page that loaded may take to lead on. Pages that count down take about five.
const FOLLOW_WAIT: Duration = Duration::from_secs(8);
/// How long a link that is only followed may take altogether.
const FOLLOW_LIMIT: Duration = Duration::from_secs(20);
const FOLLOW_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// How long a page must stay where it moved to; redirects often come in chains.
const MOVE_SETTLED: Duration = Duration::from_secs(1);
/// How long to look for a main video next to the videos yt-dlp already noticed.
const BESIDE_NOTICED_LIMIT: Duration = Duration::from_secs(20);

pub(crate) const PLAY_SCRIPT: &str = r#"(() => {
  document.querySelectorAll("video").forEach((video) => {
    video.muted = true;
    video.play().catch(() => {});
  });
  return true;
})()"#;

const PLAYER_HINTS_SCRIPT: &str = r#"(() => {
  try {
    return Array.from(document.querySelectorAll("video"), (video) => {
      const rect = video.getBoundingClientRect();
      return {
        src: video.currentSrc,
        area: Math.round(rect.width * rect.height),
        playing: !video.paused && !video.ended,
      };
    });
  } catch (_) {
    return [];
  }
})()"#;

const GATE_SIGNALS_SCRIPT: &str = r#"(() => {
  try {
    const labels = Array.from(
      document.querySelectorAll('button, [role="button"], a.btn, input[type="submit"]')
    ).slice(0, 40).map((element) => {
      const value = element instanceof HTMLInputElement ? element.value : element.innerText;
      return value || element.getAttribute("aria-label") || element.textContent || "";
    });
    return {
      url: location.href,
      title: document.title,
      text: (document.body?.innerText || "").slice(0, 4000),
      buttons: labels,
      hasVideo: document.querySelector("video") !== null,
    };
  } catch (_) {
    return null;
  }
})()"#;

/// What the hidden page is opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageSearch {
    /// Only to see whether the link leads on to another page.
    Follow,
    /// For the page's main video, or the page it leads on to. `noticed` are videos already
    /// known to be on the page (often previews of others): finding only those does not end
    /// the search early.
    Media { noticed: Vec<String> },
}

pub struct PageMediaRequest {
    pub url: String,
    pub search: PageSearch,
    /// Moves within the page's own site do not count, only those to another site.
    pub stay_on_site: bool,
    pub preset: Preset,
    pub cancel: CancelToken,
    pub sink: JobSink,
}

pub enum PageMediaSearchResult {
    One(PageMedia),
    /// The link led on to this page, whose videos were not looked for.
    Moved(String),
    Gate,
    Ask {
        media: PageMedia,
        choices: Vec<PageMediaChoice>,
    },
}

pub trait PageMediaFinder: Send + Sync {
    fn find(
        &self,
        request: PageMediaRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Option<PageMediaSearchResult>, JobFailure>> + Send + '_>>;
}

pub struct BrowserPageMediaFinder {
    app: AppHandle,
    browser: Arc<BrowserManager>,
    store: Arc<Mutex<Store>>,
    one_at_a_time: tokio::sync::Mutex<()>,
}

impl BrowserPageMediaFinder {
    pub fn new(app: AppHandle, browser: Arc<BrowserManager>, store: Arc<Mutex<Store>>) -> Self {
        Self {
            app,
            browser,
            store,
            one_at_a_time: tokio::sync::Mutex::new(()),
        }
    }

    async fn search(
        &self,
        request: PageMediaRequest,
    ) -> Result<Option<PageMediaSearchResult>, JobFailure> {
        let _search = request
            .sink
            .without_slot(async {
                tokio::select! {
                    guard = self.one_at_a_time.lock() => Ok(guard),
                    () = request.cancel.cancelled() => Err(canceled()),
                }
            })
            .await?;
        let url = Url::parse(&request.url).map_err(|error| failure(error.to_string()))?;
        let profile = self.profile_for_url(&request.url);
        let mut page = self
            .browser
            .open_media_page(&self.app, profile, url)
            .map_err(failure)?;
        let mut responses = page.take_responses();
        let started = Instant::now();
        let (follow_only, noticed) = match &request.search {
            PageSearch::Follow => (true, &[][..]),
            PageSearch::Media { noticed } => (false, noticed.as_slice()),
        };
        let search_limit = match (follow_only, noticed.is_empty()) {
            (true, _) => FOLLOW_LIMIT,
            (false, true) => SEARCH_LIMIT,
            (false, false) => BESIDE_NOTICED_LIMIT,
        };
        let mut moves = MoveWatch::new(&request.url, request.stay_on_site);
        let mut loaded_at = None;
        let mut ticker = tokio::time::interval(if follow_only {
            FOLLOW_POLL_INTERVAL
        } else {
            POLL_INTERVAL
        });
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut candidates = Vec::new();
        let mut first_candidate = None;
        let mut facts = None;
        let mut played = false;
        let mut gate_seen_at: Option<Instant> = None;

        loop {
            if request.cancel.is_cancelled() {
                return Err(canceled());
            }
            let whereabouts = page.whereabouts();
            let whereabouts = whereabouts.as_ref().map(Url::as_str);
            if let Some(moved) = moves.look(whereabouts, Instant::now()) {
                return Ok(Some(PageMediaSearchResult::Moved(moved)));
            }
            let just_loaded = page.is_loaded();
            if just_loaded {
                loaded_at = Some(Instant::now());
            }
            let elapsed = started.elapsed();
            if moves.is_moving() || follow_only {
                // On the way, nothing on the page counts. The limit still holds for a page
                // that never stops moving.
                let stayed = loaded_at.is_some_and(|at: Instant| at.elapsed() >= FOLLOW_WAIT);
                if elapsed >= search_limit || (!moves.is_moving() && stayed) {
                    return Ok(None);
                }
                tokio::select! {
                    () = request.cancel.cancelled() => return Err(canceled()),
                    _ = ticker.tick() => {}
                }
                continue;
            }
            while let Some(response) = responses
                .as_mut()
                .and_then(|receiver| receiver.try_recv().ok())
            {
                observe_response(&mut candidates, response);
            }
            let found = candidates
                .iter()
                .any(|candidate| !noticed.contains(&candidate.url));
            if first_candidate.is_none() && found {
                first_candidate = Some(Instant::now());
            }
            // Looked for when the page loads, and believed when it is still there later.
            let gate_check_due = match gate_seen_at {
                None => just_loaded,
                Some(seen) => seen.elapsed() >= GATE_CONFIRM,
            };
            if candidates.is_empty() && gate_check_due {
                let gate = execute(&page, GATE_SIGNALS_SCRIPT, &request.cancel)
                    .await
                    .ok()
                    .and_then(|value| parse_gate_signals(value, false))
                    .is_some_and(|signals| looks_like_gate(&signals));
                match (gate, gate_seen_at) {
                    (true, Some(_)) => return Ok(Some(PageMediaSearchResult::Gate)),
                    (true, None) => gate_seen_at = Some(Instant::now()),
                    (false, _) => gate_seen_at = None,
                }
            }
            if first_candidate.is_some_and(|at| at.elapsed() >= FIRST_CANDIDATE_GRACE)
                || elapsed >= search_limit
            {
                break;
            }

            if facts.is_none() && loaded_at.is_some() {
                facts = execute(&page, &facts_script(), &request.cancel)
                    .await
                    .ok()
                    .and_then(parse_facts);
            }
            if !played && elapsed >= PLAY_AFTER && !found {
                played = true;
                let _ = execute(&page, PLAY_SCRIPT, &request.cancel).await;
            }

            let tick = async {
                ticker.tick().await;
            };
            tokio::select! {
                () = request.cancel.cancelled() => return Err(canceled()),
                () = tick => {
                    if let Ok(value) = execute(&page, MEDIA_SCRIPT, &request.cancel).await {
                        observe_urls(&mut candidates, &value);
                    }
                }
            }
        }

        // Read again: many pages fill in their title only after they have loaded.
        facts = execute(&page, &facts_script(), &request.cancel)
            .await
            .ok()
            .and_then(parse_facts)
            .or(facts);
        let players = execute(&page, PLAYER_HINTS_SCRIPT, &request.cancel)
            .await
            .ok()
            .and_then(|value| serde_json::from_value::<Vec<PlayerHint>>(value).ok())
            .unwrap_or_default();
        let landed = page.whereabouts().map(String::from);
        drop(page);
        if candidates.is_empty() {
            return Ok(None);
        }
        let referer = page_address_for_media(&request.url, landed.as_deref());
        let page_url = referer.clone();
        let limit = QualityLimit::from(request.preset);
        let chosen = tokio::select! {
            () = request.cancel.cancelled() => return Err(canceled()),
            result = tokio::task::spawn_blocking(move || vids_core::page_media::choose_remote_media(&candidates, &referer, limit, &players)) => {
                result.map_err(|error| failure(format!("page media selector failed: {error}")))?
            }
        };
        let facts = facts.unwrap_or_default();
        let make_media = |url| PageMedia {
            url,
            referer: page_url.clone(),
            title: bounded(facts.title.clone(), 300),
            uploader: facts.uploader.clone().and_then(|value| bounded(value, 200)),
            published_at: facts.published_at,
        };
        match chosen {
            MediaChoice::One(url) => Ok(Some(PageMediaSearchResult::One(make_media(url)))),
            MediaChoice::Ask(choices) => {
                let media = make_media(choices[0].url.clone());
                let choices = choices
                    .into_iter()
                    .map(|choice| PageMediaChoice {
                        url: choice.url,
                        kind: choice.kind.label().to_owned(),
                        duration_seconds: choice.duration_seconds,
                    })
                    .collect();
                Ok(Some(PageMediaSearchResult::Ask { media, choices }))
            }
            MediaChoice::None => Ok(None),
        }
    }

    fn profile_for_url(&self, url: &str) -> BrowserProfile {
        let selected = sites::selected_account_for_url(&lock_recover(&self.store), url)
            .ok()
            .flatten();
        match selected.map(|(_, account)| account.id) {
            Some(id) => BrowserProfile::Account(id),
            _ => BrowserProfile::General,
        }
    }
}

impl PageMediaFinder for BrowserPageMediaFinder {
    fn find(
        &self,
        request: PageMediaRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Option<PageMediaSearchResult>, JobFailure>> + Send + '_>>
    {
        Box::pin(self.search(request))
    }
}

/// Notices when a page has left the address it was opened with.
struct MoveWatch {
    from: String,
    stay_on_site: bool,
    to: Option<(String, Instant)>,
}

impl MoveWatch {
    fn new(from: &str, stay_on_site: bool) -> Self {
        Self {
            from: from.to_owned(),
            stay_on_site,
            to: None,
        }
    }

    /// Takes where the page is `now`; returns where it moved to once it has stayed there.
    fn look(&mut self, whereabouts: Option<&str>, now: Instant) -> Option<String> {
        let current = whereabouts?;
        let moved = if self.stay_on_site {
            !page_link::same_site(&self.from, current)
        } else {
            !page_link::same_page(&self.from, current)
        };
        if !moved {
            self.to = None;
            return None;
        }
        match &self.to {
            Some((to, since)) if to == current => {
                (now.duration_since(*since) >= MOVE_SETTLED).then(|| current.to_owned())
            }
            _ => {
                self.to = Some((current.to_owned(), now));
                None
            }
        }
    }

    fn is_moving(&self) -> bool {
        self.to.is_some()
    }
}

/// The address media requests name as their page: the requested one, unless the page is
/// served from another origin (http to https, with or without `www.`), which is what the
/// media's server checks.
fn page_address_for_media(requested: &str, landed: Option<&str>) -> String {
    let origin = |value: &str| Url::parse(value).ok().map(|url| url.origin());
    match landed {
        Some(landed)
            if page_link::same_page(requested, landed) && origin(requested) != origin(landed) =>
        {
            landed.to_owned()
        }
        _ => requested.to_owned(),
    }
}

fn facts_script() -> String {
    format!("{COLLECTOR_SCRIPT}\nwindow.__vdlCollector.pageFacts()")
}

async fn execute(
    page: &crate::browser::CheckPage,
    script: &str,
    cancel: &CancelToken,
) -> Result<serde_json::Value, JobFailure> {
    tokio::select! {
        () = cancel.cancelled() => Err(canceled()),
        result = page.execute(script) => result.map_err(failure),
    }
}

fn observe_response(candidates: &mut Vec<MediaCandidate>, response: ResourceResponse) {
    add_candidate(
        candidates,
        MediaCandidate {
            url: response.url,
            status: response.status,
            content_type: response.content_type,
            content_length: response.content_length,
        },
    );
}

fn observe_urls(candidates: &mut Vec<MediaCandidate>, value: &serde_json::Value) {
    let Some(urls) = value.as_array() else {
        return;
    };
    for url in urls.iter().filter_map(serde_json::Value::as_str) {
        add_candidate(
            candidates,
            MediaCandidate {
                url: url.to_owned(),
                status: 200,
                content_type: None,
                content_length: None,
            },
        );
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageFacts {
    #[serde(default)]
    title: String,
    uploader: Option<String>,
    published_at: Option<i64>,
}

fn parse_facts(value: serde_json::Value) -> Option<PageFacts> {
    serde_json::from_value(value).ok()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageGateSignals {
    url: String,
    title: String,
    text: String,
    buttons: Vec<String>,
    has_video: bool,
}

fn parse_gate_signals(value: serde_json::Value, media_seen: bool) -> Option<GateSignals> {
    let signals: PageGateSignals = serde_json::from_value(value).ok()?;
    Some(GateSignals {
        url: signals.url,
        title: signals.title,
        text: signals.text,
        buttons: signals.buttons,
        has_video: signals.has_video,
        media_seen,
    })
}

fn bounded(value: String, max: usize) -> Option<String> {
    let trimmed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(max).collect())
}

fn failure(message: impl Into<String>) -> JobFailure {
    JobFailure {
        category: ErrorCategory::Unknown,
        message: message.into(),
    }
}

fn canceled() -> JobFailure {
    failure("canceled")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://www.hogehoge.example/?l=1/hogehoge&";
    const WATCH: &str = "https://piyopiyo.example/watch/1";

    #[test]
    fn a_move_counts_once_the_page_stays_where_it_went() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut watch = MoveWatch::new(LINK, false);
        assert_eq!(watch.look(None, at(0)), None);
        assert_eq!(watch.look(Some("https://hogehoge.example/"), at(1)), None);
        assert!(!watch.is_moving(), "a rewritten query is still the page");
        assert_eq!(watch.look(Some("https://between.example/x"), at(2)), None);
        assert!(watch.is_moving());
        assert_eq!(watch.look(Some(WATCH), at(4)), None, "a chain goes on");
        assert_eq!(watch.look(Some(WATCH), at(5)).as_deref(), Some(WATCH));
    }

    #[test]
    fn a_page_that_came_back_or_stays_on_its_site_has_not_moved() {
        let start = Instant::now();
        let late = start + Duration::from_secs(9);
        let mut watch = MoveWatch::new(WATCH, false);
        watch.look(Some("https://ads.example/"), start);
        assert_eq!(watch.look(Some(WATCH), late), None);
        assert!(!watch.is_moving());

        let mut watch = MoveWatch::new(WATCH, true);
        watch.look(Some("https://piyopiyo.example/watch/1/title"), start);
        assert!(!watch.is_moving());
        watch.look(Some(LINK), start);
        assert_eq!(watch.look(Some(LINK), late).as_deref(), Some(LINK));
    }

    #[test]
    fn media_requests_name_the_origin_the_page_was_served_from() {
        for (requested, landed, page) in [
            (
                "http://a.example/w/1",
                Some("https://www.a.example/w/1"),
                "https://www.a.example/w/1",
            ),
            (
                "https://a.example/w/1",
                Some("https://a.example/w/1?t=2"),
                "https://a.example/w/1",
            ),
            (
                "https://a.example/w/1",
                Some("https://b.example/"),
                "https://a.example/w/1",
            ),
            ("https://a.example/w/1", None, "https://a.example/w/1"),
        ] {
            assert_eq!(page_address_for_media(requested, landed), page);
        }
    }
}
