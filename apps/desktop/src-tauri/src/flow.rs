//! Recording and replaying click flows in the in-app browser (手順を覚える): the page-side
//! recorder is drained every 200 ms, a recording ends with its page, and replays run in a hidden
//! helper page, following recorded links across pages.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, State, Url};
use vids_core::page_media::{MediaCandidate, add_candidate};
use vids_core::queue::CancelToken;
use vids_core::store::{Flow as StoredFlow, NewFlow, Store};

use crate::browser::{BrowserManager, BrowserProfile, MEDIA_SCRIPT, ResourceResponse};
use crate::flow_pages::{self, FlowEntry};
use crate::page_media::PLAY_SCRIPT;
use crate::sites;
use crate::state::{AppState, lock_recover};

const RECORD_POLL: Duration = Duration::from_millis(200);
const STEP_POLL: Duration = Duration::from_millis(250);
const STEP_LIMIT: Duration = Duration::from_secs(10);
const MEDIA_LIMIT: Duration = Duration::from_secs(20);
const PLAY_AFTER: Duration = Duration::from_secs(3);
const REPLAY_PAUSE: Duration = Duration::from_secs(1);
/// R19-3 A: the same limit as a list split into one job per entry.
const MAX_REPLAYS: usize = 300;
const REPLAY_CANCELED: &str = "flow replay canceled";
/// Pages listed with yt-dlp at once while the replays go on.
const LISTINGS_AT_ONCE: usize = 3;
const MAX_NAME_CHARS: usize = 80;
const STEP_MISMATCH_PREFIX: &str = "flow-step-mismatch:";
const RECORDER_SCRIPT: &str = include_str!("flow_recorder.js");
const REPLAY_SCRIPT: &str = include_str!("flow_replay.js");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FlowNavigation {
    #[default]
    None,
    Link,
    Document,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowStep {
    pub pattern: String,
    pub label: String,
    pub url: String,
    pub match_count: usize,
    pub row_index: usize,
    pub row_count: usize,
    pub page_index: usize,
    #[serde(default)]
    pub navigation: FlowNavigation,
    #[serde(default)]
    pub href: Option<String>,
    #[serde(default)]
    pub href_shape: Option<String>,
    /// The document the press happened on, while recording only (never saved or sent on).
    #[serde(default, skip_serializing)]
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Flow {
    pub start_url: String,
    pub steps: Vec<FlowStep>,
    pub media: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowSaveInput {
    pub start_url: String,
    pub steps: Vec<FlowStep>,
    pub scopes: Vec<FlowScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedFlow {
    pub id: i64,
    pub site_id: Option<i64>,
    pub host: String,
    pub name: String,
    pub start_url: String,
    pub steps: Vec<FlowStep>,
    pub scopes: Vec<FlowScope>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FlowScope {
    This,
    RestOfRow,
    AllOfKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowReplayItem {
    pub replay_label: String,
    pub media: Option<String>,
    /// The page a replay ended on when its last step left its page: the link it followed (not
    /// loaded), or the document a press loaded. It is queued as a URL, so yt-dlp lists it.
    pub page: Option<String>,
    /// The page the replay was on when it ended, which a found video belongs to.
    pub page_url: Option<String>,
    pub mismatch: Option<String>,
    /// An earlier result of this run already has this page.
    pub duplicate: bool,
    /// Where listing `page` with yt-dlp stands.
    pub listing: FlowListing,
    /// The videos of `page` once it is listed (a series' episodes), queued in its place.
    pub entries: Option<Vec<FlowEntry>>,
}

/// Listing a result's page with yt-dlp: not a page (or a duplicate one), under way, listed, or
/// not a list yt-dlp can read (the page itself is queued, as before).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FlowListing {
    #[default]
    None,
    Pending,
    Listed,
    Unlisted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowReplayResult {
    pub results: Vec<FlowReplayItem>,
    pub capped: bool,
    pub total: usize,
    /// The run was stopped; `results` holds the replays that finished before.
    pub stopped: bool,
}

/// One replay: the page it opens, the step it starts from with an element index for each step
/// from there, and the name of the list link it was opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplayRun {
    start: String,
    first_step: usize,
    choices: Vec<usize>,
    list_label: Option<String>,
}

/// A link of a repeated link step, read from the live page.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct LiveLink {
    href: String,
    label: String,
}

/// What a step did: the name of what it pressed or followed, and the link it followed.
struct Acted {
    label: String,
    href: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowRecordStatus {
    pub recording: bool,
    pub steps: usize,
    pub ended: Option<Flow>,
}

#[derive(Debug)]
struct RecordSession {
    generation: u64,
    view_generation: u64,
    start_url: String,
    steps: Vec<FlowStep>,
    media: Option<String>,
    seen_media: HashSet<String>,
    /// The page's document and address at the last drain.
    page_doc: Option<String>,
    page_url: Option<String>,
}

/// One step of one replay: what to press, and the tokens that tell its page apart.
struct StepRun<'a> {
    step: &'a FlowStep,
    choice: usize,
    scope: FlowScope,
    /// Left on its page by the previous step when that step left it: this step waits for
    /// another document.
    previous_token: Option<&'a str>,
    /// Left on the page by this step when it leaves it (link and document steps).
    token: Option<&'a str>,
    last: bool,
    /// False for a last link step: the link is the result, so it is not loaded.
    navigate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplayPlan {
    choices: Vec<Vec<usize>>,
    capped: bool,
}

pub struct FlowManager {
    browser: Arc<BrowserManager>,
    store: Arc<Mutex<Store>>,
    recording: Mutex<Option<RecordSession>>,
    ended: Mutex<Option<Flow>>,
    record_generation: AtomicU64,
    /// Held while a recording is drained or ended, so a poll and an ending never interleave: a
    /// step one of them drained must not land after the other took the session.
    drain_lock: tokio::sync::Mutex<()>,
    replay_running: AtomicBool,
    replay_cancelled: AtomicBool,
}

impl FlowManager {
    pub fn new(browser: Arc<BrowserManager>, store: Arc<Mutex<Store>>) -> Self {
        Self {
            browser,
            store,
            recording: Mutex::new(None),
            ended: Mutex::new(None),
            record_generation: AtomicU64::new(0),
            drain_lock: tokio::sync::Mutex::new(()),
            replay_running: AtomicBool::new(false),
            replay_cancelled: AtomicBool::new(false),
        }
    }

    pub fn start(self: &Arc<Self>, app: &AppHandle) -> Result<(), String> {
        let start_url = self
            .browser
            .current_page_url()
            .ok_or_else(|| "browser page is not open".to_owned())?;
        validate_url(&start_url)?;
        let view_generation = self.browser.view_generation();
        let generation = self.record_generation.fetch_add(1, Ordering::SeqCst) + 1;
        *lock_recover(&self.ended) = None;
        *lock_recover(&self.recording) = Some(RecordSession {
            generation,
            view_generation,
            start_url,
            steps: Vec::new(),
            media: None,
            seen_media: HashSet::new(),
            page_doc: None,
            page_url: None,
        });
        self.browser
            .set_page_load_script(Some(recorder_script(generation)));
        let manager = Arc::clone(self);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                if manager.poll_recording(&app, generation).await.is_err() {
                    return;
                }
                tokio::time::sleep(RECORD_POLL).await;
            }
        });
        Ok(())
    }

    pub async fn stop(&self, app: &AppHandle) -> Result<Flow, String> {
        let generation = lock_recover(&self.recording)
            .as_ref()
            .map(|session| session.generation);
        if let Some(generation) = generation
            && let Some(flow) = self.finish_recording(app, generation, false).await
        {
            return Ok(flow);
        }
        lock_recover(&self.ended)
            .take()
            .ok_or_else(|| "no flow recording is open".to_owned())
    }

    pub async fn close(&self, app: &AppHandle) {
        let generation = lock_recover(&self.recording)
            .as_ref()
            .map(|session| session.generation);
        if let Some(generation) = generation {
            let _ = self.finish_recording(app, generation, true).await;
        }
    }

    /// The open recording, and the one that ended by itself (its page went away) until the UI
    /// takes it: a view that is gone again before the answer arrives must not lose it.
    pub fn status(&self, take: bool) -> FlowRecordStatus {
        let recording = lock_recover(&self.recording);
        let (is_recording, steps) = recording
            .as_ref()
            .map_or((false, 0), |session| (true, session.steps.len()));
        drop(recording);
        let mut ended = lock_recover(&self.ended);
        FlowRecordStatus {
            recording: is_recording,
            steps,
            ended: if take { ended.take() } else { ended.clone() },
        }
    }

    async fn finish_recording(
        &self,
        app: &AppHandle,
        generation: u64,
        keep_ended: bool,
    ) -> Option<Flow> {
        let _drain = self.drain_lock.lock().await;
        let _ = self.drain_recording_locked(app, generation).await;
        let _ = self
            .browser
            .execute("window.__vdlFlowRecorder && window.__vdlFlowRecorder.stop()")
            .await;
        self.browser.set_page_load_script(None);
        let session = {
            let mut recording = lock_recover(&self.recording);
            if recording
                .as_ref()
                .is_some_and(|session| session.generation == generation)
            {
                recording.take()
            } else {
                None
            }
        }?;
        self.record_generation.fetch_add(1, Ordering::SeqCst);
        let mut session = session;
        // Ended on the page the user is on (not a closed page, a login or another account): a
        // last press that moved to this page is marked as having left its own.
        let page_still_there = self.browser.current_page_url().is_some()
            && self.browser.mode() != crate::browser::BrowserMode::Login
            && self.browser.view_generation() == session.view_generation;
        if page_still_there {
            mark_last_step_left(
                &mut session.steps,
                session.page_doc.as_deref(),
                session.page_url.as_deref(),
            );
        }
        let flow = Flow {
            start_url: session.start_url,
            steps: session.steps,
            media: session.media,
        };
        if keep_ended {
            *lock_recover(&self.ended) = Some(flow.clone());
            let _ = app.emit("flow-record-ended", json!({ "steps": flow.steps.len() }));
        }
        Some(flow)
    }

    async fn poll_recording(&self, app: &AppHandle, generation: u64) -> Result<(), String> {
        if self.record_generation.load(Ordering::SeqCst) != generation {
            return Err("recording ended".to_owned());
        }
        let view_generation = lock_recover(&self.recording)
            .as_ref()
            .filter(|session| session.generation == generation)
            .map(|session| session.view_generation)
            .ok_or_else(|| "recording ended".to_owned())?;
        if self.browser.current_page_url().is_none()
            || self.browser.view_generation() != view_generation
            || self.browser.mode() == crate::browser::BrowserMode::Login
        {
            let _ = self.finish_recording(app, generation, true).await;
            return Err("recording ended".to_owned());
        }
        self.drain_recording(app, generation).await
    }

    async fn drain_recording(&self, app: &AppHandle, generation: u64) -> Result<(), String> {
        let _drain = self.drain_lock.lock().await;
        self.drain_recording_locked(app, generation).await
    }

    /// Takes the steps the page has queued into the session. The caller holds `drain_lock`.
    async fn drain_recording_locked(&self, app: &AppHandle, generation: u64) -> Result<(), String> {
        let script = format!(
            "{}\nwindow.__vdlFlowRecorder.drain()",
            recorder_script(generation)
        );
        let value = self.browser.execute(&script).await.ok();
        let drained = value.as_ref().map(parse_drained_steps).unwrap_or_default();
        let page_doc = value
            .as_ref()
            .and_then(|value| value.get("doc"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let page_url = value
            .as_ref()
            .and_then(|value| value.get("url"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let current_url = self.browser.current_page_url();
        let played = current_url
            .as_deref()
            .map(|url| self.browser.played_media(url))
            .unwrap_or_default();
        let mut recording = lock_recover(&self.recording);
        let session = recording
            .as_mut()
            .filter(|session| session.generation == generation)
            .ok_or_else(|| "recording ended".to_owned())?;
        let added = drained.len();
        if added > 0 {
            let from = session.steps.len().saturating_sub(1);
            session.steps.extend(drained);
            session.media = None;
            mark_left_pages(&mut session.steps[from..]);
        }
        if page_doc.is_some() {
            session.page_doc = page_doc;
            session.page_url = page_url;
        }
        let new_media = played
            .iter()
            .find(|media| !session.seen_media.contains(&media.url))
            .map(|media| media.url.clone());
        session
            .seen_media
            .extend(played.into_iter().map(|media| media.url));
        if !session.steps.is_empty() && session.media.is_none() {
            session.media = new_media;
        }
        let step_count = session.steps.len();
        drop(recording);
        if added > 0 {
            let _ = app.emit("flow-record-progress", json!({ "steps": step_count }));
        }
        Ok(())
    }

    pub fn cancel_replay(&self) {
        self.replay_cancelled.store(true, Ordering::SeqCst);
    }

    pub fn save(&self, name: &str, flow: FlowSaveInput, now: i64) -> Result<SavedFlow, String> {
        let name = validate_name(name)?;
        let replay_flow = Flow {
            start_url: flow.start_url.clone(),
            steps: flow.steps.clone(),
            media: None,
        };
        validate_flow(&replay_flow, &flow.scopes)?;
        let host = host_for_url(&flow.start_url)?;
        let store = lock_recover(&self.store);
        let site_id = sites::site_for_url(&store, &flow.start_url)?;
        let id = store
            .insert_flow(
                NewFlow {
                    site_id,
                    host: host.clone(),
                    name: name.clone(),
                    start_url: flow.start_url.clone(),
                    steps_json: serde_json::to_value(&flow.steps)
                        .map_err(|error| error.to_string())?,
                    scopes_json: serde_json::to_value(&flow.scopes)
                        .map_err(|error| error.to_string())?,
                },
                now,
            )
            .map_err(|error| error.to_string())?;
        Ok(SavedFlow {
            id,
            site_id,
            host,
            name,
            start_url: flow.start_url,
            steps: flow.steps,
            scopes: flow.scopes,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn list(&self, url: &str) -> Result<Vec<SavedFlow>, String> {
        let host = host_for_url(url)?;
        lock_recover(&self.store)
            .list_flows_by_host(&host)
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(saved_flow_from_store)
            .collect()
    }

    pub fn rename(&self, id: i64, name: &str, now: i64) -> Result<(), String> {
        let name = validate_name(name)?;
        lock_recover(&self.store)
            .rename_flow(id, &name, now)
            .map_err(|error| error.to_string())
    }

    pub fn delete(&self, id: i64) -> Result<(), String> {
        lock_recover(&self.store)
            .delete_flow(id)
            .map_err(|error| error.to_string())
    }

    pub async fn replay(
        &self,
        app: &AppHandle,
        flow: Flow,
        scopes: Vec<FlowScope>,
    ) -> Result<FlowReplayResult, String> {
        if self.replay_running.swap(true, Ordering::SeqCst) {
            return Err("a flow replay is already running".to_owned());
        }
        self.replay_cancelled.store(false, Ordering::SeqCst);
        let result = self.replay_inner(app, flow, scopes).await;
        self.replay_running.store(false, Ordering::SeqCst);
        result
    }

    async fn replay_inner(
        &self,
        app: &AppHandle,
        flow: Flow,
        scopes: Vec<FlowScope>,
    ) -> Result<FlowReplayResult, String> {
        validate_flow(&flow, &scopes)?;
        let profile = self.profile_for_url(&flow.start_url);
        let (runs, capped) = match self.plan_runs(app, profile, &flow, &scopes).await {
            Ok(planned) => planned,
            Err(error) if error == REPLAY_CANCELED => {
                return Ok(FlowReplayResult {
                    results: Vec::new(),
                    capped: false,
                    total: 0,
                    stopped: true,
                });
            }
            Err(error) => return Err(error),
        };
        let total = runs.len();
        let mut results: Vec<FlowReplayItem> = Vec::with_capacity(total);
        let mut stopped = false;
        let _ = app.emit("flow-progress", json!({ "done": 0, "total": total }));
        // Each page a replay ends on is listed with yt-dlp while the replays go on, a few at a
        // time; a listing that finishes is sent to the tray as `flow-listed`.
        let listings_at_once = Arc::new(tokio::sync::Semaphore::new(LISTINGS_AT_ONCE));
        let listing_cancel = CancelToken::new();
        let mut listings = Vec::new();

        for (replay_index, run) in runs.iter().enumerate() {
            let mut item = match self
                .run_once(app, profile, &flow, &scopes, run, replay_index)
                .await
            {
                Ok(item) => item,
                Err(error) if error == REPLAY_CANCELED => {
                    stopped = true;
                    break;
                }
                Err(error) => return Err(error),
            };
            item.duplicate = item.page.as_ref().is_some_and(|page| {
                results
                    .iter()
                    .any(|earlier| earlier.page.as_ref() == Some(page))
            });
            if let Some(page) = item.page.clone().filter(|_| !item.duplicate) {
                item.listing = FlowListing::Pending;
                listings.push(spawn_listing(
                    app,
                    &listings_at_once,
                    &listing_cancel,
                    replay_index,
                    page,
                ));
            }
            let _ = app.emit(
                "flow-progress",
                json!({ "done": replay_index + 1, "total": total, "item": item }),
            );
            results.push(item);
            if replay_index + 1 < total && self.cancelable_sleep(REPLAY_PAUSE).await.is_err() {
                stopped = true;
                break;
            }
        }
        // A stopped run does not wait for listings: their pages are queued as they are (the job
        // splits a series the usual way).
        if stopped {
            listing_cancel.cancel();
        }
        for listing in listings {
            if let Ok((index, entries)) = listing.await
                && let Some(item) = results.get_mut(index)
            {
                item.listing = listing_state(entries.as_ref());
                item.entries = entries;
            }
        }
        if !stopped && let Some(label) = all_mismatch_label(&results) {
            return Err(format!("{STEP_MISMATCH_PREFIX}{label}"));
        }
        Ok(FlowReplayResult {
            results,
            capped,
            total,
            stopped,
        })
    }

    /// The replays a run makes. When the first repeated step follows a link, the page before it
    /// is opened once and that step's links are read there, so each replay opens its link
    /// directly and a list that grew since the recording is followed in full. Otherwise every
    /// replay starts from the recorded page, as recorded.
    async fn plan_runs(
        &self,
        app: &AppHandle,
        profile: BrowserProfile,
        flow: &Flow,
        scopes: &[FlowScope],
    ) -> Result<(Vec<ReplayRun>, bool), String> {
        let first_repeat = scopes.iter().position(|scope| *scope != FlowScope::This);
        let Some(index) =
            first_repeat.filter(|index| flow.steps[*index].navigation == FlowNavigation::Link)
        else {
            let plan = replay_plan(&flow.steps, scopes, MAX_REPLAYS);
            let runs = plan
                .choices
                .into_iter()
                .map(|choices| ReplayRun {
                    start: flow.start_url.clone(),
                    first_step: 0,
                    choices,
                    list_label: None,
                })
                .collect();
            return Ok((runs, plan.capped));
        };
        let links = self.live_links(app, profile, flow, index).await?;
        let chosen = live_link_choices(&flow.steps[index], scopes[index], &links);
        let rest = replay_plan(&flow.steps[index + 1..], &scopes[index + 1..], MAX_REPLAYS);
        let mut runs = Vec::new();
        let mut capped = rest.capped;
        'links: for link in chosen {
            for choices in &rest.choices {
                if runs.len() == MAX_REPLAYS {
                    capped = true;
                    break 'links;
                }
                runs.push(ReplayRun {
                    start: link.href.clone(),
                    first_step: index + 1,
                    choices: choices.clone(),
                    list_label: Some(link.label.clone()),
                });
            }
        }
        Ok((runs, capped))
    }

    /// Opens the recorded page, does the steps before `index` there, and reads the links of
    /// step `index` (a link step) from the live page.
    async fn live_links(
        &self,
        app: &AppHandle,
        profile: BrowserProfile,
        flow: &Flow,
        index: usize,
    ) -> Result<Vec<LiveLink>, String> {
        let start = Url::parse(&flow.start_url).map_err(|error| error.to_string())?;
        let mut page = self.browser.open_media_page(app, profile, start)?;
        let mut responses = page.take_responses();
        let mut baseline = HashSet::new();
        let mut previous_token = None;
        for (step_index, step) in flow.steps[..index].iter().enumerate() {
            let token = step_token(step, "list", step_index);
            let run = StepRun {
                step,
                choice: step.page_index,
                scope: FlowScope::This,
                previous_token: previous_token.as_deref(),
                token: token.as_deref(),
                last: false,
                navigate: true,
            };
            if self
                .wait_and_act(&page, run, &mut responses, &mut baseline)
                .await?
                .is_none()
            {
                return Err(format!("{STEP_MISMATCH_PREFIX}{}", step.label));
            }
            previous_token = token;
        }
        let step = &flow.steps[index];
        let started = Instant::now();
        loop {
            self.ensure_not_cancelled()?;
            let ready = page
                .execute(&replay_check_script(
                    step,
                    0,
                    FlowScope::AllOfKind,
                    previous_token.as_deref(),
                ))
                .await
                .ok()
                .and_then(|value| value.get("ready").and_then(Value::as_bool))
                == Some(true);
            if ready {
                let value = page.execute(&replay_links_script(step)).await?;
                let links: Vec<LiveLink> =
                    serde_json::from_value(value).map_err(|error| error.to_string())?;
                if !links.is_empty() {
                    return Ok(links);
                }
            }
            if started.elapsed() >= STEP_LIMIT {
                return Err(format!("{STEP_MISMATCH_PREFIX}{}", step.label));
            }
            self.cancelable_sleep(STEP_POLL).await?;
        }
    }

    /// One replay. A last step that follows a link ends on that link without loading it; one
    /// that loads another document ends on that document; any other ends on the video it plays.
    async fn run_once(
        &self,
        app: &AppHandle,
        profile: BrowserProfile,
        flow: &Flow,
        scopes: &[FlowScope],
        run: &ReplayRun,
        replay_index: usize,
    ) -> Result<FlowReplayItem, String> {
        self.ensure_not_cancelled()?;
        let steps = &flow.steps[run.first_step..];
        // The repeated link itself was the last step: its link is the result.
        if steps.is_empty() {
            let label = run.list_label.clone().unwrap_or_default();
            return Ok(FlowReplayItem {
                replay_label: label,
                page: Some(run.start.clone()),
                ..FlowReplayItem::default()
            });
        }
        let start = Url::parse(&run.start).map_err(|error| error.to_string())?;
        let mut page = self.browser.open_media_page(app, profile, start)?;
        let mut responses = page.take_responses();
        let mut baseline = HashSet::new();
        let mut clicked = Vec::with_capacity(steps.len());
        let mut previous_token = None;
        let mut followed = None;
        let mut mismatch = None;
        for (offset, (step, choice)) in steps.iter().zip(&run.choices).enumerate() {
            let step_index = run.first_step + offset;
            let last = step_index + 1 == flow.steps.len();
            let token = step_token(step, &replay_index.to_string(), step_index);
            let link_ends = last && step.navigation == FlowNavigation::Link;
            let step_run = StepRun {
                step,
                choice: *choice,
                scope: scopes[step_index],
                previous_token: previous_token.as_deref(),
                token: token.as_deref(),
                last,
                navigate: !link_ends,
            };
            let Some(acted) = self
                .wait_and_act(&page, step_run, &mut responses, &mut baseline)
                .await?
            else {
                mismatch = Some(step.label.clone());
                break;
            };
            clicked.push(acted.label);
            if link_ends {
                followed = acted.href;
            }
            previous_token = token;
        }
        let labels = replay_labels(&scopes[run.first_step..], &clicked);
        let replay_label = match (&run.list_label, labels) {
            (Some(list), Some(rest)) => format!("{list} / {rest}"),
            (Some(list), None) => list.clone(),
            (None, Some(rest)) => rest,
            (None, None) => clicked.last().cloned().unwrap_or_default(),
        };
        let last_step = flow.steps.last().expect("a validated flow has steps");
        let mut item = FlowReplayItem {
            replay_label,
            mismatch,
            ..FlowReplayItem::default()
        };
        if item.mismatch.is_some() {
            return Ok(item);
        }
        if let Some(href) = followed {
            // Named after the link it ends on (a series' own name), not the list item.
            item.replay_label = clicked.last().cloned().unwrap_or(item.replay_label);
            item.page = Some(href);
        } else if last_step.navigation == FlowNavigation::Document {
            item.page = self.landed_page(&page, previous_token.as_deref()).await?;
            if item.page.is_none() {
                item.mismatch = Some(last_step.label.clone());
            }
        } else {
            item.media = self
                .wait_for_media(&page, &mut responses, &baseline)
                .await?;
            item.page_url = page
                .execute("location.href")
                .await
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned));
        }
        Ok(item)
    }

    /// The address of the document a press loaded, once it is there.
    async fn landed_page(
        &self,
        page: &crate::browser::CheckPage,
        token: Option<&str>,
    ) -> Result<Option<String>, String> {
        let token = serde_json::to_string(&token).expect("an optional string serializes");
        let script = format!(
            "(() => ({{ ready: window.__vdlReplayDoc !== {token} && document.readyState !== \"loading\", url: location.href }}))()"
        );
        let started = Instant::now();
        while started.elapsed() < STEP_LIMIT {
            if let Ok(value) = page.execute(&script).await
                && value.get("ready").and_then(Value::as_bool) == Some(true)
            {
                return Ok(value.get("url").and_then(Value::as_str).map(str::to_owned));
            }
            self.cancelable_sleep(STEP_POLL).await?;
        }
        Ok(None)
    }

    /// Waits for the step's element (and, after a step that left its page, for another
    /// document), then presses or follows it. `Ok(None)` when it cannot be matched in time.
    async fn wait_and_act(
        &self,
        page: &crate::browser::CheckPage,
        run: StepRun<'_>,
        responses: &mut Option<tokio::sync::mpsc::UnboundedReceiver<ResourceResponse>>,
        baseline: &mut HashSet<String>,
    ) -> Result<Option<Acted>, String> {
        let StepRun {
            step,
            choice,
            scope,
            previous_token,
            token,
            last,
            navigate,
        } = run;
        let started = Instant::now();
        loop {
            self.ensure_not_cancelled()?;
            if started.elapsed() >= STEP_LIMIT {
                return Ok(None);
            }
            let value = page
                .execute(&replay_check_script(step, choice, scope, previous_token))
                .await
                .unwrap_or(Value::Null);
            if value.get("ready").and_then(Value::as_bool) == Some(true) {
                if last {
                    drain_responses(responses, baseline, None);
                    collect_timing_urls(page, baseline).await;
                }
                // A call that fails while the page changes under it is tried again in time.
                let clicked = page
                    .execute(&replay_act_script(step, choice, scope, token, navigate))
                    .await
                    .unwrap_or(Value::Null);
                if clicked.get("mismatch").and_then(Value::as_bool) == Some(true) {
                    return Ok(None);
                }
                if clicked.get("clicked").and_then(Value::as_bool) == Some(true) {
                    // The text of the element actually pressed or followed, so each result is
                    // named after its own card rather than the one pressed while recording.
                    let label = clicked
                        .get("label")
                        .and_then(Value::as_str)
                        .filter(|label| !label.is_empty())
                        .unwrap_or(&step.label);
                    let href = clicked
                        .get("href")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    return Ok(Some(Acted {
                        label: label.to_owned(),
                        href,
                    }));
                }
            }
            self.cancelable_sleep(STEP_POLL).await?;
        }
    }

    async fn wait_for_media(
        &self,
        page: &crate::browser::CheckPage,
        responses: &mut Option<tokio::sync::mpsc::UnboundedReceiver<ResourceResponse>>,
        baseline: &HashSet<String>,
    ) -> Result<Option<String>, String> {
        let started = Instant::now();
        let mut played = false;
        let mut candidates = Vec::new();
        loop {
            self.ensure_not_cancelled()?;
            drain_responses(
                responses,
                &mut HashSet::new(),
                Some((&mut candidates, baseline)),
            );
            if let Ok(value) = page.execute(MEDIA_SCRIPT).await {
                observe_timing(&mut candidates, baseline, &value);
            }
            if let Some(candidate) = candidates.first() {
                return Ok(Some(candidate.url.clone()));
            }
            let elapsed = started.elapsed();
            if elapsed >= MEDIA_LIMIT {
                return Ok(None);
            }
            if !played && elapsed >= PLAY_AFTER {
                played = true;
                let _ = page.execute(PLAY_SCRIPT).await;
            }
            self.cancelable_sleep(STEP_POLL).await?;
        }
    }

    async fn cancelable_sleep(&self, duration: Duration) -> Result<(), String> {
        let mut elapsed = Duration::ZERO;
        while elapsed < duration {
            self.ensure_not_cancelled()?;
            let slice = (duration - elapsed).min(STEP_POLL);
            tokio::time::sleep(slice).await;
            elapsed += slice;
        }
        Ok(())
    }

    fn ensure_not_cancelled(&self) -> Result<(), String> {
        if self.replay_cancelled.load(Ordering::SeqCst) {
            Err(REPLAY_CANCELED.to_owned())
        } else {
            Ok(())
        }
    }

    fn profile_for_url(&self, url: &str) -> BrowserProfile {
        sites::selected_account_for_url(&lock_recover(&self.store), url)
            .ok()
            .flatten()
            .map_or(BrowserProfile::General, |(_, account)| {
                BrowserProfile::Account(account.id)
            })
    }
}

/// Lists one result's page with yt-dlp once a slot is free and tells the tray (`flow-listed`);
/// resolves to the result's index and its videos (`None`: queue the page as it is).
fn spawn_listing(
    app: &AppHandle,
    slots: &Arc<tokio::sync::Semaphore>,
    cancel: &CancelToken,
    index: usize,
    page: String,
) -> tauri::async_runtime::JoinHandle<(usize, Option<Vec<FlowEntry>>)> {
    let app = app.clone();
    let slots = Arc::clone(slots);
    let cancel = cancel.clone();
    tauri::async_runtime::spawn(async move {
        let _slot = slots.acquire_owned().await;
        let entries = if cancel.is_cancelled() {
            None
        } else {
            flow_pages::list_page(&app, &page, &cancel).await
        };
        let _ = app.emit(
            "flow-listed",
            json!({ "index": index, "listing": listing_state(entries.as_ref()), "entries": entries }),
        );
        (index, entries)
    })
}

fn listing_state(entries: Option<&Vec<FlowEntry>>) -> FlowListing {
    if entries.is_some() {
        FlowListing::Listed
    } else {
        FlowListing::Unlisted
    }
}

fn recorder_script(generation: u64) -> String {
    format!("window.__vdlFlowGeneration = {generation};\n{RECORDER_SCRIPT}")
}

/// Marks each press after which the next press happened on another document: that press left
/// its page. One whose link points at the page the next press was on followed that link.
fn mark_left_pages(steps: &mut [FlowStep]) {
    for index in 1..steps.len() {
        let (next_doc, next_url) = (steps[index].doc.clone(), steps[index].url.clone());
        mark_left(&mut steps[index - 1], next_doc.as_deref(), Some(&next_url));
    }
}

/// The same for the last press, against the page the recording ended on.
fn mark_last_step_left(steps: &mut [FlowStep], page_doc: Option<&str>, page_url: Option<&str>) {
    if let Some(last) = steps.last_mut() {
        mark_left(last, page_doc, page_url);
    }
}

fn mark_left(step: &mut FlowStep, next_doc: Option<&str>, next_url: Option<&str>) {
    if step.navigation != FlowNavigation::None {
        return;
    }
    let (Some(doc), Some(next_doc)) = (step.doc.as_deref(), next_doc) else {
        return;
    };
    if doc == next_doc {
        return;
    }
    let followed_link = step.href_shape.is_some()
        && step
            .href
            .as_deref()
            .zip(next_url)
            .is_some_and(|(href, url)| same_page(href, url));
    step.navigation = if followed_link {
        FlowNavigation::Link
    } else {
        FlowNavigation::Document
    };
}

/// Same origin and path: a tracking query or a fragment added on the way does not count.
fn same_page(a: &str, b: &str) -> bool {
    match (Url::parse(a), Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin() && a.path() == b.path(),
        _ => false,
    }
}

fn parse_drained_steps(value: &Value) -> Vec<FlowStep> {
    value
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|step| match serde_json::from_value(step.clone()) {
            Ok(step) => Some(step),
            Err(error) => {
                eprintln!("skipping an invalid recorded flow step: {error}");
                None
            }
        })
        .collect()
}

fn validate_url(url: &str) -> Result<(), String> {
    let parsed = Url::parse(url).map_err(|error| error.to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("flow URL must be an http(s) URL with a host".to_owned());
    }
    Ok(())
}

fn host_for_url(url: &str) -> Result<String, String> {
    let parsed = Url::parse(url).map_err(|error| error.to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("flow URL must be an http(s) URL with a host".to_owned());
    }
    parsed
        .host_str()
        .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "flow URL must be an http(s) URL with a host".to_owned())
}

fn validate_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("flow name must not be empty".to_owned());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!(
            "flow name must be at most {MAX_NAME_CHARS} characters"
        ));
    }
    Ok(name.to_owned())
}

fn saved_flow_from_store(flow: StoredFlow) -> Result<SavedFlow, String> {
    let steps: Vec<FlowStep> =
        serde_json::from_value(flow.steps_json).map_err(|error| error.to_string())?;
    let scopes: Vec<FlowScope> =
        serde_json::from_value(flow.scopes_json).map_err(|error| error.to_string())?;
    validate_flow(
        &Flow {
            start_url: flow.start_url.clone(),
            steps: steps.clone(),
            media: None,
        },
        &scopes,
    )?;
    Ok(SavedFlow {
        id: flow.id,
        site_id: flow.site_id,
        host: flow.host,
        name: flow.name,
        start_url: flow.start_url,
        steps,
        scopes,
        created_at: flow.created_at,
        updated_at: flow.updated_at,
    })
}

fn validate_flow(flow: &Flow, scopes: &[FlowScope]) -> Result<(), String> {
    validate_url(&flow.start_url)?;
    if flow.steps.is_empty() {
        return Err("the flow has no steps".to_owned());
    }
    if flow.steps.len() != scopes.len() {
        return Err("one replay scope is required for every step".to_owned());
    }
    for (step, scope) in flow.steps.iter().zip(scopes) {
        if step.pattern.is_empty() || step.pattern.len() > 2_048 || step.label.len() > 240 {
            return Err("the flow contains an invalid step".to_owned());
        }
        if step.href.as_ref().is_some_and(|href| href.len() > 2_048)
            || step
                .href_shape
                .as_ref()
                .is_some_and(|shape| shape.len() > 2_048)
            || (step.navigation == FlowNavigation::Link
                && step.href_shape.as_deref().is_none_or(str::is_empty))
        {
            return Err("the flow contains an invalid link step".to_owned());
        }
        if *scope != FlowScope::This && step.match_count < 2 {
            return Err("a step with one match cannot repeat".to_owned());
        }
        if step.match_count == 0
            || step.page_index >= step.match_count
            || step.row_count == 0
            || step.row_index >= step.row_count
        {
            return Err("the flow contains invalid match positions".to_owned());
        }
    }
    Ok(())
}

fn indexes(step: &FlowStep, scope: FlowScope) -> Vec<usize> {
    match scope {
        FlowScope::This => vec![step.page_index],
        FlowScope::RestOfRow => {
            let row_start = step.page_index.saturating_sub(step.row_index);
            (step.page_index
                ..row_start
                    .saturating_add(step.row_count)
                    .min(step.match_count))
                .collect()
        }
        FlowScope::AllOfKind => (0..step.match_count).collect(),
    }
}

fn replay_plan(steps: &[FlowStep], scopes: &[FlowScope], cap: usize) -> ReplayPlan {
    let options = steps
        .iter()
        .zip(scopes)
        .map(|(step, scope)| indexes(step, *scope))
        .collect::<Vec<_>>();
    let uncapped = options
        .iter()
        .fold(1_usize, |total, values| total.saturating_mul(values.len()));
    let mut choices = vec![Vec::new()];
    for values in options {
        let mut next = Vec::new();
        'outer: for prefix in &choices {
            for value in &values {
                if next.len() == cap {
                    break 'outer;
                }
                let mut row = prefix.clone();
                row.push(*value);
                next.push(row);
            }
        }
        choices = next;
    }
    ReplayPlan {
        choices,
        capped: uncapped > cap,
    }
}

/// Names one replay by the elements its repeating steps pressed (`clicked` holds the text of
/// each step's pressed element), or by the last step when nothing repeats.
#[cfg(test)]
fn replay_label(steps: &[FlowStep], scopes: &[FlowScope], clicked: &[String]) -> String {
    replay_labels(scopes, clicked).unwrap_or_else(|| {
        clicked
            .last()
            .cloned()
            .or_else(|| steps.last().map(|step| step.label.clone()))
            .unwrap_or_default()
    })
}

/// The names of what the repeated steps pressed, joined; None when no repeated step ran.
fn replay_labels(scopes: &[FlowScope], clicked: &[String]) -> Option<String> {
    let labels = scopes
        .iter()
        .zip(clicked)
        .filter(|(scope, _)| **scope != FlowScope::This)
        .map(|(_, label)| label.clone())
        .collect::<Vec<_>>();
    (!labels.is_empty()).then(|| labels.join(" / "))
}

fn replay_check_script(
    step: &FlowStep,
    index: usize,
    scope: FlowScope,
    previous_token: Option<&str>,
) -> String {
    let step = serde_json::to_string(step).expect("a flow step serializes");
    let scope = serde_json::to_string(&scope).expect("a flow scope serializes");
    let token = serde_json::to_string(&previous_token).expect("an optional string serializes");
    format!("{REPLAY_SCRIPT}\nwindow.__vdlFlowReplay.check({step}, {index}, {scope}, {token})")
}

fn replay_act_script(
    step: &FlowStep,
    index: usize,
    scope: FlowScope,
    token: Option<&str>,
    navigate: bool,
) -> String {
    let step = serde_json::to_string(step).expect("a flow step serializes");
    let scope = serde_json::to_string(&scope).expect("a flow scope serializes");
    let token = serde_json::to_string(&token).expect("an optional string serializes");
    format!(
        "{REPLAY_SCRIPT}\nwindow.__vdlFlowReplay.act({step}, {index}, {scope}, {token}, {{ navigate: {navigate} }})"
    )
}

fn replay_links_script(step: &FlowStep) -> String {
    let step = serde_json::to_string(step).expect("a flow step serializes");
    format!("{REPLAY_SCRIPT}\nwindow.__vdlFlowReplay.links({step})")
}

/// The token a step that leaves its page leaves on it (link and document steps), unique within
/// one replay page.
fn step_token(step: &FlowStep, replay: &str, index: usize) -> Option<String> {
    (step.navigation != FlowNavigation::None).then(|| format!("vdl-replay-{replay}-{index}"))
}

/// The live links a repeated link step goes through: all of them, or the rest of the recorded
/// row from the recorded link on.
fn live_link_choices(step: &FlowStep, scope: FlowScope, links: &[LiveLink]) -> Vec<LiveLink> {
    let recorded = links
        .iter()
        .position(|link| Some(&link.href) == step.href.as_ref());
    match scope {
        FlowScope::This => recorded
            .or((step.page_index < links.len()).then_some(step.page_index))
            .map(|index| links[index].clone())
            .into_iter()
            .collect(),
        FlowScope::AllOfKind => links.to_vec(),
        FlowScope::RestOfRow => {
            let start = recorded.unwrap_or(step.page_index.min(links.len()));
            let count = step.row_count.saturating_sub(step.row_index).max(1);
            links.iter().skip(start).take(count).cloned().collect()
        }
    }
}

/// A run is an error only when every replay mismatched. Otherwise each mismatch is a result row,
/// and the first recorded label names the step that no longer matched.
fn all_mismatch_label(results: &[FlowReplayItem]) -> Option<String> {
    if results.is_empty() || !results.iter().all(|item| item.mismatch.is_some()) {
        return None;
    }
    results.first()?.mismatch.clone()
}

async fn collect_timing_urls(page: &crate::browser::CheckPage, urls: &mut HashSet<String>) {
    if let Ok(value) = page.execute(MEDIA_SCRIPT).await
        && let Some(values) = value.as_array()
    {
        urls.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
    }
}

fn drain_responses(
    responses: &mut Option<tokio::sync::mpsc::UnboundedReceiver<ResourceResponse>>,
    seen: &mut HashSet<String>,
    mut candidates: Option<(&mut Vec<MediaCandidate>, &HashSet<String>)>,
) {
    while let Some(response) = responses
        .as_mut()
        .and_then(|receiver| receiver.try_recv().ok())
    {
        if let Some((items, baseline)) = candidates.as_mut()
            && !baseline.contains(&response.url)
        {
            add_candidate(
                items,
                MediaCandidate {
                    url: response.url.clone(),
                    status: response.status,
                    content_type: response.content_type.clone(),
                    content_length: response.content_length,
                },
            );
        }
        seen.insert(response.url);
    }
}

fn observe_timing(candidates: &mut Vec<MediaCandidate>, baseline: &HashSet<String>, value: &Value) {
    let Some(urls) = value.as_array() else {
        return;
    };
    for url in urls.iter().filter_map(Value::as_str) {
        if baseline.contains(url) {
            continue;
        }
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

#[tauri::command]
pub async fn flow_record_start(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.flow.start(&app)
}

#[tauri::command]
pub async fn flow_record_stop(app: AppHandle, state: State<'_, AppState>) -> Result<Flow, String> {
    state.flow.stop(&app).await
}

#[tauri::command]
pub async fn flow_record_status(
    take: bool,
    state: State<'_, AppState>,
) -> Result<FlowRecordStatus, String> {
    Ok(state.flow.status(take))
}

#[tauri::command]
pub async fn flow_record_close(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.flow.close(&app).await;
    Ok(())
}

#[tauri::command]
pub async fn flow_save(
    name: String,
    flow: FlowSaveInput,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SavedFlow, String> {
    let saved = state.flow.save(&name, flow, unix_now())?;
    crate::account_commands::emit_sites(&app, &state)?;
    Ok(saved)
}

#[tauri::command]
pub async fn flow_list(url: String, state: State<'_, AppState>) -> Result<Vec<SavedFlow>, String> {
    state.flow.list(&url)
}

#[tauri::command]
pub async fn flow_rename(id: i64, name: String, state: State<'_, AppState>) -> Result<(), String> {
    state.flow.rename(id, &name, unix_now())
}

#[tauri::command]
pub async fn flow_delete(
    id: i64,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.flow.delete(id)?;
    crate::account_commands::emit_sites(&app, &state)
}

#[tauri::command]
pub async fn flow_replay(
    flow: Flow,
    scopes: Vec<FlowScope>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<FlowReplayResult, String> {
    state.flow.replay(&app, flow, scopes).await
}

#[tauri::command]
pub async fn flow_replay_cancel(state: State<'_, AppState>) -> Result<(), String> {
    state.flow.cancel_replay();
    Ok(())
}

fn unix_now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |duration| duration.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::{
        Flow, FlowNavigation, FlowReplayItem, FlowScope, FlowStep, LiveLink, all_mismatch_label,
        indexes, live_link_choices, mark_last_step_left, mark_left_pages, replay_label,
        replay_plan, validate_flow,
    };

    fn step(match_count: usize, row_index: usize, row_count: usize, page_index: usize) -> FlowStep {
        FlowStep {
            pattern: "div.card".to_owned(),
            label: "Card".to_owned(),
            url: "https://example.test/".to_owned(),
            match_count,
            row_index,
            row_count,
            page_index,
            navigation: FlowNavigation::None,
            href: None,
            href_shape: None,
            doc: None,
        }
    }

    fn pressed(doc: &str, url: &str, href: Option<&str>) -> FlowStep {
        FlowStep {
            url: url.to_owned(),
            doc: Some(doc.to_owned()),
            href: href.map(str::to_owned),
            href_shape: href.map(|_| "example.test/series/{num}".to_owned()),
            ..step(1, 0, 1, 0)
        }
    }

    #[test]
    fn a_press_followed_by_one_on_another_document_left_its_page() {
        let mut steps = vec![
            // A menu opened on the list, then a card that a script turned into a page load.
            pressed("list", "https://example.test/list", None),
            pressed("list", "https://example.test/list", None),
            // A link the page took over, landing where it points (with a tracking query).
            pressed(
                "item",
                "https://example.test/item/3",
                Some("https://example.test/series/3"),
            ),
            pressed("series", "https://example.test/series/3?rf=list", None),
        ];
        mark_left_pages(&mut steps);
        let kinds = steps.iter().map(|step| step.navigation).collect::<Vec<_>>();
        assert_eq!(
            kinds,
            [
                FlowNavigation::None,
                FlowNavigation::Document,
                FlowNavigation::Link,
                FlowNavigation::None
            ]
        );
    }

    #[test]
    fn the_last_press_is_judged_against_the_page_the_recording_ended_on() {
        let mut steps = vec![pressed(
            "item",
            "https://example.test/item/3",
            Some("https://example.test/series/3"),
        )];
        mark_last_step_left(
            &mut steps,
            Some("item"),
            Some("https://example.test/item/3"),
        );
        assert_eq!(steps[0].navigation, FlowNavigation::None);
        mark_last_step_left(
            &mut steps,
            Some("series"),
            Some("https://example.test/series/3?rf=nvpc"),
        );
        assert_eq!(steps[0].navigation, FlowNavigation::Link);
    }

    #[test]
    fn the_recording_document_is_never_saved() {
        let json = serde_json::to_value(pressed("item", "https://example.test/", None)).unwrap();
        assert!(json.get("doc").is_none());
    }

    #[test]
    fn rest_of_row_from_second_of_five_uses_indexes_one_through_four() {
        assert_eq!(
            indexes(&step(10, 1, 5, 1), FlowScope::RestOfRow),
            (1..5).collect::<Vec<_>>()
        );
    }

    #[test]
    fn all_of_kind_over_two_rows_uses_all_ten() {
        assert_eq!(
            indexes(&step(10, 1, 5, 1), FlowScope::AllOfKind),
            (0..10).collect::<Vec<_>>()
        );
    }

    #[test]
    fn two_repeating_steps_form_an_ordered_nested_product() {
        let plan = replay_plan(
            &[step(3, 0, 3, 0), step(2, 0, 2, 0)],
            &[FlowScope::AllOfKind, FlowScope::AllOfKind],
            30,
        );
        assert_eq!(
            plan.choices,
            vec![
                vec![0, 0],
                vec![0, 1],
                vec![1, 0],
                vec![1, 1],
                vec![2, 0],
                vec![2, 1]
            ]
        );
        assert!(!plan.capped);
    }

    #[test]
    fn replay_product_is_capped_at_thirty() {
        let plan = replay_plan(
            &[step(10, 0, 5, 0), step(10, 0, 5, 0)],
            &[FlowScope::AllOfKind, FlowScope::AllOfKind],
            30,
        );
        assert_eq!(plan.choices.len(), 30);
        assert!(plan.capped);
    }

    #[test]
    fn replay_label_names_the_element_each_replay_pressed() {
        let clicked = ["動画 3 サンプル番組".to_owned(), "再生".to_owned()];
        assert_eq!(
            replay_label(&[], &[FlowScope::RestOfRow, FlowScope::This], &clicked),
            "動画 3 サンプル番組"
        );
        assert_eq!(
            replay_label(&[], &[FlowScope::This, FlowScope::This], &clicked),
            "再生"
        );
    }

    #[test]
    fn old_saved_steps_deserialize_without_navigation_fields() {
        let old = serde_json::json!({
            "pattern": "a.card",
            "label": "Card",
            "url": "https://example.test/list",
            "matchCount": 1,
            "rowIndex": 0,
            "rowCount": 1,
            "pageIndex": 0
        });
        let step: FlowStep = serde_json::from_value(old).unwrap();
        assert_eq!(step.navigation, FlowNavigation::None);
        assert_eq!(step.href, None);
        assert_eq!(step.href_shape, None);
    }

    #[test]
    fn link_steps_require_an_href_shape() {
        let flow = Flow {
            start_url: "https://example.test/list".to_owned(),
            steps: vec![FlowStep {
                navigation: FlowNavigation::Link,
                href: Some("https://example.test/watch/abc12345".to_owned()),
                href_shape: None,
                ..step(1, 0, 1, 0)
            }],
            media: None,
        };
        assert!(validate_flow(&flow, &[FlowScope::This]).is_err());
    }

    #[test]
    fn only_an_all_mismatch_run_returns_the_first_mismatch_label() {
        let item = |mismatch| FlowReplayItem {
            replay_label: "Replay".to_owned(),
            mismatch,
            ..FlowReplayItem::default()
        };
        assert_eq!(
            all_mismatch_label(&[item(Some("Open".to_owned())), item(Some("Play".to_owned()))]),
            Some("Open".to_owned())
        );
        assert_eq!(
            all_mismatch_label(&[
                item(Some("Open".to_owned())),
                FlowReplayItem {
                    replay_label: "Replay 2".to_owned(),
                    ..FlowReplayItem::default()
                },
            ]),
            None
        );
        assert_eq!(all_mismatch_label(&[]), None);
    }

    fn links(count: usize) -> Vec<LiveLink> {
        (1..=count)
            .map(|number| LiveLink {
                href: format!("https://example.test/item/{number}"),
                label: format!("Item {number}"),
            })
            .collect()
    }

    fn list_step(page_index: usize, row_index: usize, row_count: usize, href: usize) -> FlowStep {
        FlowStep {
            navigation: FlowNavigation::Link,
            href: Some(format!("https://example.test/item/{href}")),
            href_shape: Some("example.test/item/{num}".to_owned()),
            ..step(10, row_index, row_count, page_index)
        }
    }

    #[test]
    fn all_of_kind_takes_every_live_link_even_when_the_list_grew() {
        let chosen = live_link_choices(&list_step(2, 2, 10, 3), FlowScope::AllOfKind, &links(12));
        assert_eq!(chosen.len(), 12);
        assert_eq!(chosen[11].label, "Item 12");
    }

    #[test]
    fn rest_of_row_starts_at_the_recorded_link_where_it_now_is() {
        // Recorded on item 3, the third of a 10-item row; one item was added above it since.
        let mut live = links(11);
        live.insert(
            0,
            LiveLink {
                href: "https://example.test/item/99".to_owned(),
                label: "New".to_owned(),
            },
        );
        let chosen = live_link_choices(&list_step(2, 2, 10, 3), FlowScope::RestOfRow, &live);
        let labels = chosen
            .iter()
            .map(|link| link.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            [
                "Item 3", "Item 4", "Item 5", "Item 6", "Item 7", "Item 8", "Item 9", "Item 10"
            ]
        );
    }

    #[test]
    fn this_takes_the_recorded_link_or_its_position() {
        let chosen = live_link_choices(&list_step(4, 4, 10, 5), FlowScope::This, &links(10));
        assert_eq!(chosen[0].label, "Item 5");
        let gone = live_link_choices(&list_step(1, 1, 10, 42), FlowScope::This, &links(10));
        assert_eq!(gone[0].label, "Item 2");
    }
}
