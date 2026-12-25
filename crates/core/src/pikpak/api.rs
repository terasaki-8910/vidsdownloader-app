//! The blocking client for PikPak's web API: the login session, the share and download links.
//!
//! The endpoints, headers and order of requests are those of the MIT-licensed Gopeed extension
//! `dddd-zdf/gopeed-extension-pikpak`, which follows the web client. No error or `Debug`
//! output may carry a token, a password, a signed URL or a query string.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use url::{Url, form_urlencoded};

use super::copies::{Allowance, Copies, DriveUse, named_copy};
use super::listing::FolderPage;
use super::sign::{CLIENT_ID, CLIENT_VERSION, PACKAGE_NAME, captcha_sign};
use super::{PikPakError, PikPakItem};
use crate::cookie_jar::unix_now;
use crate::page_images::BROWSER_USER_AGENT;
use crate::queue::CancelToken;

/// Connecting, waiting for the response headers and every read of the body.
const TIMEOUT: Duration = Duration::from_secs(30);
const REFRESH_AHEAD_S: i64 = 5 * 60;
const DEFAULT_EXPIRES_IN_S: u64 = 7200;
/// How long to wait, in ticks, for another copy of the app to store the login it renewed.
const STORE_TICKS: u32 = 3;
/// How often one request is repeated with a new captcha token or session.
const MAX_REPEATS: u32 = 2;
/// Waits, in ticks, between the tries of a request that met transient trouble.
const RETRY_WAITS: [u32; 3] = [1, 2, 4];
/// A longer `Retry-After` is left to the caller.
const MAX_RETRY_AFTER_S: u64 = 60;
/// How long the copy to the user's drive may take, in ticks; it is polled once a tick.
pub(super) const TASK_TICKS: u32 = 60;
/// This module's own name for a copy that took longer.
pub(super) const TASK_TIMEOUT: &str = "restore_timeout";
const WAIT_SLICE: Duration = Duration::from_millis(50);
const MAX_MESSAGE_CHARS: usize = 300;
/// The error codes for a refused captcha token and for too many requests in a short time.
const CAPTCHA_REFUSED: i64 = 9;
const TOO_FREQUENT: i64 = 10;
const SHARE_REFERER: &str = "https://mypikpak.com/";
const REDIRECT_URI: &str = "xlaccsdk01://xbase.cloud/callback?state=harbor";
const LIST_FILTERS: &str = r#"{"phase":{"eq":"PHASE_TYPE_COMPLETE"},"trashed":{"eq":false}}"#;

/// Base URLs of the two API hosts, without a trailing slash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub api: String,
    pub user: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            api: "https://api-drive.mypikpak.com".to_owned(),
            user: "https://user.mypikpak.com".to_owned(),
        }
    }
}

/// A login. The refresh token rotates every time it is used.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: String,
    /// Unix seconds.
    pub expires_at: i64,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("user_id", &self.user_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Where the login is kept between runs.
pub trait SessionStore: Send + Sync {
    fn load(&self) -> Option<Session>;
    fn save(&self, session: &Session) -> Result<(), String>;
    fn clear(&self) -> Result<(), String>;
}

/// An opened share: what later requests about it need.
#[derive(Clone, PartialEq, Eq)]
pub struct ShareAccess {
    pub share_id: String,
    pub title: Option<String>,
    /// Empty for a share without a password.
    pub pass_code_token: String,
    /// The first files and folders of the share's root, as they come with the share.
    pub root: FolderPage,
}

impl fmt::Debug for ShareAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShareAccess")
            .field("share_id", &self.share_id)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// A URL that serves a complete file.
#[derive(Clone, PartialEq, Eq)]
pub struct DownloadLink {
    pub url: String,
    /// The copy in the user's drive the URL comes from, if it does.
    pub own_file_id: Option<String>,
    /// When that copy was asked for, in Unix seconds, if this client made it.
    pub own_copied_at: Option<i64>,
    /// Unix seconds.
    pub expires_at: Option<i64>,
}

impl fmt::Debug for DownloadLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The query signs the URL, so only the part before it is shown.
        let shown = Url::parse(&self.url).map_or_else(
            |_| "<url>".to_owned(),
            |url| {
                let host = url.host_str().unwrap_or_default();
                let port = url
                    .port()
                    .map(|port| format!(":{port}"))
                    .unwrap_or_default();
                format!("{}://{host}{port}{}?...", url.scheme(), url.path())
            },
        );
        f.debug_struct("DownloadLink")
            .field("url", &shown)
            .field("own_file_id", &self.own_file_id)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Method {
    Get,
    Post,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// One request to the drive API.
pub(super) struct Call<'a> {
    method: Method,
    path: &'a str,
    /// Pairs with an empty value are left out.
    query: &'a [(&'a str, &'a str)],
    body: Option<Value>,
    /// Sent a second time only when PikPak refused the first: it would act twice.
    once: bool,
}

impl<'a> Call<'a> {
    pub(super) fn get(path: &'a str, query: &'a [(&'a str, &'a str)]) -> Self {
        Self {
            method: Method::Get,
            path,
            query,
            body: None,
            once: false,
        }
    }

    pub(super) fn post(path: &'a str, body: Value) -> Self {
        Self {
            method: Method::Post,
            path,
            query: &[],
            body: Some(body),
            once: false,
        }
    }

    fn once(self) -> Self {
        Self { once: true, ..self }
    }
}

/// How much of a file a link serves.
enum Reach {
    Whole,
    /// Only a part, or a shortened version of this size.
    Part(Option<u64>),
}

struct Reply {
    status: u16,
    /// `None` when the body is not a JSON object, or was not read.
    body: Option<Value>,
    retry_after_s: Option<u64>,
    content_range: Option<String>,
}

/// An API answer that is an error.
struct Refusal {
    status: u16,
    code: i64,
    error: String,
    message: String,
    retry_after_s: Option<u64>,
}

impl Refusal {
    fn into_error(self, signed_in: bool, secrets: &[String]) -> PikPakError {
        let message = scrub(&self.message, secrets);
        if let Some(named) = named_error(&self.error, &message) {
            return named;
        }
        if self.code == TOO_FREQUENT {
            return PikPakError::TooFrequent(message);
        }
        if session_expired(self.code) && !signed_in {
            return PikPakError::LoginRequired {
                preview_bytes: None,
            };
        }
        if self.code == 0 && self.error.is_empty() {
            return PikPakError::Http {
                status: self.status,
                retry_after_s: self.retry_after_s,
            };
        }
        PikPakError::Api {
            status: self.status,
            code: self.code,
            error: scrub(&self.error, secrets),
            message,
        }
    }
}

enum Failure {
    Refused {
        refusal: Refusal,
        /// The captcha token the refused request carried.
        captcha: String,
    },
    Other(PikPakError),
}

impl From<PikPakError> for Failure {
    fn from(error: PikPakError) -> Self {
        Self::Other(error)
    }
}

#[derive(Default)]
struct Captcha {
    token: String,
    stale: bool,
}

/// Blocking; meant to be shared between threads.
pub struct PikPakClient {
    endpoints: Endpoints,
    device_id: String,
    sessions: Arc<dyn SessionStore>,
    session: Mutex<Option<Session>>,
    /// Held while the session is replaced: a refresh token works once, so a second refresh
    /// running at the same time would send a dead one.
    refreshing: Mutex<()>,
    captcha: Mutex<Captcha>,
    /// Copies to the user's drive run one at a time.
    restoring: Mutex<()>,
    /// The copies in the user's drive the app knows of, on one list with those of the other
    /// accounts.
    pub(super) copies: Arc<Copies>,
    /// Held while copies are removed, which one thread at a time does for all.
    pub(super) removing: Mutex<()>,
    pub(super) allowance: Mutex<Option<Allowance>>,
    /// The drive as it was last, briefly kept for the files of a queue.
    pub(super) drive: Mutex<Option<DriveUse>>,
    agent: ureq::Agent,
    /// Follows redirects, which the API requests must not.
    media_agent: ureq::Agent,
    /// The unit of every wait; a second outside tests.
    pub(super) tick: Duration,
}

impl PikPakClient {
    pub fn new(
        endpoints: Endpoints,
        device_id: String,
        sessions: Arc<dyn SessionStore>,
        copies: Arc<Copies>,
    ) -> Self {
        let agent = |redirects| -> ureq::Agent {
            ureq::Agent::config_builder()
                .timeout_connect(Some(TIMEOUT))
                .timeout_recv_response(Some(TIMEOUT))
                .timeout_per_read(Some(TIMEOUT))
                .user_agent(BROWSER_USER_AGENT)
                .http_status_as_error(false)
                .max_redirects(redirects)
                .build()
                .into()
        };
        let session = sessions.load();
        Self {
            endpoints,
            device_id,
            sessions,
            session: Mutex::new(session),
            refreshing: Mutex::new(()),
            captcha: Mutex::default(),
            restoring: Mutex::new(()),
            copies,
            removing: Mutex::new(()),
            allowance: Mutex::default(),
            drive: Mutex::default(),
            agent: agent(0),
            media_agent: agent(5),
            tick: Duration::from_secs(1),
        }
    }

    /// Shortens every wait (retries, `Retry-After` seconds, task polling), for tests.
    #[must_use]
    pub fn with_tick(mut self, tick: Duration) -> Self {
        self.tick = tick;
        self
    }

    pub fn signed_in(&self) -> bool {
        lock(&self.session).is_some()
    }

    /// The signed-in account's id; empty without a login.
    pub(super) fn user_id(&self) -> String {
        lock(&self.session)
            .as_ref()
            .map(|session| session.user_id.clone())
            .unwrap_or_default()
    }

    /// Trades a refresh token from PikPak's web page for a session. The token works once. A
    /// refused one gives `LoginExpired`.
    pub(super) fn trade(&self, refresh_token: &str) -> Result<Session, PikPakError> {
        // A token copied from a browser's console often comes with its quotes.
        let token = refresh_token.trim().trim_matches(['"', '\'']).trim();
        if token.is_empty() {
            return Err(PikPakError::LoginExpired);
        }
        self.request_session(token, &CancelToken::new())
    }

    /// Logs in with a new session and stores it.
    pub(super) fn sign_in(&self, session: Session) {
        // After a refresh of the old session that is under way.
        let _one = lock(&self.refreshing);
        self.adopt(session);
    }

    pub fn sign_out(&self) {
        let _one = lock(&self.refreshing);
        self.forget();
    }

    /// GET /drive/v1/share: the share's title and the token later requests need.
    pub fn open_share(
        &self,
        share_id: &str,
        pass_code: Option<&str>,
    ) -> Result<ShareAccess, PikPakError> {
        self.open_share_with(share_id, pass_code, &CancelToken::new())
    }

    fn open_share_with(
        &self,
        share_id: &str,
        pass_code: Option<&str>,
        cancel: &CancelToken,
    ) -> Result<ShareAccess, PikPakError> {
        let query = [
            ("share_id", share_id),
            ("pass_code", pass_code.unwrap_or_default()),
            ("thumbnail_size", "SIZE_LARGE"),
            ("limit", "100"),
        ];
        let body = self.call(Call::get("/drive/v1/share", &query), cancel)?;
        check_share_status(&body)?;
        let title = text(&body["title"]);
        Ok(ShareAccess {
            share_id: share_id.to_owned(),
            title: (!title.is_empty()).then(|| title.to_owned()),
            pass_code_token: text(&body["pass_code_token"]).to_owned(),
            root: FolderPage::from_body(&body),
        })
    }

    pub fn list_page(
        &self,
        access: &ShareAccess,
        folder_id: &str,
        page_token: &str,
    ) -> Result<FolderPage, PikPakError> {
        self.list_page_with(access, folder_id, page_token, &CancelToken::new())
    }

    pub(super) fn list_page_with(
        &self,
        access: &ShareAccess,
        folder_id: &str,
        page_token: &str,
        cancel: &CancelToken,
    ) -> Result<FolderPage, PikPakError> {
        let query = [
            ("share_id", access.share_id.as_str()),
            ("parent_id", folder_id),
            ("pass_code_token", access.pass_code_token.as_str()),
            ("thumbnail_size", "SIZE_LARGE"),
            ("with_audit", "true"),
            ("limit", "100"),
            ("page_token", page_token),
            ("filters", LIST_FILTERS),
        ];
        let body = self.call(Call::get("/drive/v1/share/detail", &query), cancel)?;
        check_share_status(&body)?;
        Ok(FolderPage::from_body(&body))
    }

    /// What the share says about one file or folder: a page with only that entry, or an empty
    /// one when the answer does not say what it is.
    pub(super) fn share_entry(
        &self,
        access: &ShareAccess,
        id: &str,
        cancel: &CancelToken,
    ) -> Result<FolderPage, PikPakError> {
        let query = [
            ("share_id", access.share_id.as_str()),
            ("file_id", id),
            ("pass_code_token", access.pass_code_token.as_str()),
        ];
        let mut body = self.call(Call::get("/drive/v1/share/file_info", &query), cancel)?;
        check_share_status(&body)?;
        let info = body["file_info"].take();
        let told = ["kind", "name"]
            .iter()
            .all(|key| !text(&info[*key]).is_empty());
        let files = if told && text(&info["id"]) == id {
            vec![info]
        } else {
            Vec::new()
        };
        Ok(FolderPage::from_body(&json!({ "files": files })))
    }

    /// A URL that serves the complete file: the app's earlier copy in the user's drive, the
    /// share's own link, or a new copy in the drive. A preview stream or a link that ends in
    /// the middle of the file is never returned.
    pub fn link(
        &self,
        item: &PikPakItem,
        cancel: &CancelToken,
    ) -> Result<DownloadLink, PikPakError> {
        if self.signed_in()
            && let Some(link) = self.copy_link(item, cancel)?
        {
            return Ok(link);
        }

        let token = match item.pass_code.as_deref().filter(|code| !code.is_empty()) {
            Some(code) => {
                self.open_share_with(&item.share_id, Some(code), cancel)?
                    .pass_code_token
            }
            None => String::new(),
        };
        let mut preview_bytes = None;
        // A share known to be short has no better link the next time.
        if !item.share_is_short {
            for link in self.share_links(item, &token, cancel)? {
                match self.reach(&link.url, item.size, cancel) {
                    Ok(Reach::Whole) => return Ok(link),
                    Ok(Reach::Part(total)) => preview_bytes = total,
                    Err(PikPakError::Canceled) => return Err(PikPakError::Canceled),
                    // Signed in, a copy can still be made without the share's link.
                    Err(error) if !self.signed_in() => return Err(error),
                    Err(_) => {}
                }
            }
        }
        if !self.signed_in() {
            return Err(PikPakError::LoginRequired { preview_bytes });
        }

        let _one = loop {
            match self.restoring.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => wait(self.tick.min(WAIT_SLICE), cancel)?,
            }
        };
        // Another job of the same file may have made one while this one waited.
        if let Some(link) = self.copy_link(item, cancel)? {
            return Ok(link);
        }
        self.check_allowance(item, cancel)?;
        match self.ask_for_copy(item, &token, cancel) {
            Err(PikPakError::Api { error, .. }) if error == "file_restore_own" => {
                return self.original_link(item, cancel);
            }
            asked => asked?,
        }
        self.copy_link(item, cancel)?
            .ok_or_else(|| PikPakError::BadAnswer("the saved copy is not in the drive".to_owned()))
    }

    /// The link of a file the user shared themselves: it is in their drive already. Not a
    /// copy of the app's, so nothing may ever remove it.
    fn original_link(
        &self,
        item: &PikPakItem,
        cancel: &CancelToken,
    ) -> Result<DownloadLink, PikPakError> {
        let path = format!("/drive/v1/files/{}", path_id(&item.file_id)?);
        let file = self.call(Call::get(&path, &[("usage", "FETCH")]), cancel)?;
        direct_link(&file, Some(&item.file_id))
            .map(|link| DownloadLink {
                own_file_id: None,
                ..link
            })
            .ok_or_else(|| PikPakError::BadAnswer("the file has no download link".to_owned()))
    }

    /// Asks PikPak to save the share's file to the user's drive. Returns the copy's id if it
    /// is made at once, and the id of the task that makes it.
    pub(super) fn restore(
        &self,
        item: &PikPakItem,
        pass_code_token: &str,
        cancel: &CancelToken,
    ) -> Result<(Option<String>, Option<String>), PikPakError> {
        let mut body = json!({
            "share_id": item.share_id,
            "pass_code_token": pass_code_token,
            "file_ids": [item.file_id],
            "params": { "trace_file_ids": item.file_id },
        });
        if !item.folder_ids.is_empty() {
            body["ancestor_ids"] = json!(item.folder_ids);
        }
        let answer = self.call(Call::post("/drive/v1/share/restore", body).once(), cancel)?;
        check_share_status(&answer)?;
        let id = named_copy(&answer["params"]["trace_file_ids"], &item.file_id)
            // Until the copy is made, PikPak may repeat the ids it was asked for.
            .filter(|id| *id != item.file_id);
        let task = Some(text(&answer["restore_task_id"]).to_owned()).filter(|id| !id.is_empty());
        if id.is_none() && task.is_none() {
            return Err(PikPakError::BadAnswer(
                "the copy to the drive did not start".to_owned(),
            ));
        }
        Ok((id, task))
    }

    /// Polls the task once a tick, for `ticks` at most, and returns its `trace_file_ids`.
    pub(super) fn wait_for_task(
        &self,
        task_id: &str,
        ticks: u32,
        cancel: &CancelToken,
    ) -> Result<Value, PikPakError> {
        let path = format!("/drive/v1/tasks/{}", path_id(task_id)?);
        let deadline = Instant::now() + self.tick * ticks;
        loop {
            wait(self.tick, cancel)?;
            let mut task = self.call(Call::get(&path, &[]), cancel)?;
            let phase = text(&task["phase"]);
            let detail = text(&task["params"]["error_detail"]);
            if phase == "PHASE_TYPE_ERROR" || !detail.is_empty() {
                let message = scrub(
                    &format!("{} {detail}", text(&task["message"])),
                    &self.secrets(),
                );
                let message = message.trim();
                return Err(
                    named_error(message, message).unwrap_or_else(|| PikPakError::Api {
                        status: 0,
                        code: 0,
                        error: "restore_failed".to_owned(),
                        message: message.to_owned(),
                    }),
                );
            }
            if phase == "PHASE_TYPE_COMPLETE" {
                return Ok(task["params"]["trace_file_ids"].take());
            }
            if Instant::now() >= deadline {
                return Err(PikPakError::Api {
                    status: 0,
                    code: 0,
                    error: TASK_TIMEOUT.to_owned(),
                    message: "the copy to the drive was not ready in time".to_owned(),
                });
            }
        }
    }

    /// The links the share itself has for the file: the file's own, then its first stream. None
    /// for a file without a listed size, which nothing can be compared with.
    fn share_links(
        &self,
        item: &PikPakItem,
        pass_code_token: &str,
        cancel: &CancelToken,
    ) -> Result<Vec<DownloadLink>, PikPakError> {
        let query = [
            ("share_id", item.share_id.as_str()),
            ("file_id", item.file_id.as_str()),
            ("pass_code_token", pass_code_token),
        ];
        let body = self.call(Call::get("/drive/v1/share/file_info", &query), cancel)?;
        check_share_status(&body)?;
        if item.size == 0 {
            return Ok(Vec::new());
        }
        let info = Some(&body["file_info"])
            .filter(|info| info.is_object())
            .unwrap_or(&body);
        let stream = info["medias"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|media| &media["link"])
            .find(|link| is_web_url(text(&link["url"])))
            .map(|link| {
                let url = text(&link["url"]);
                DownloadLink {
                    url: url.to_owned(),
                    own_file_id: None,
                    own_copied_at: None,
                    expires_at: expires_at(text(&link["expire"]), url),
                }
            });
        Ok(direct_link(info, None).into_iter().chain(stream).collect())
    }

    /// Whether `url` hands out all `size` bytes. For viewers of a shared video PikPak's
    /// delivery servers name the full size but refuse what lies past the first 40 to 60
    /// percent with 416, for some files all but the last bytes. So one byte is asked for
    /// well past that point and one at the end; the first byte alone proves nothing.
    fn reach(&self, url: &str, size: u64, cancel: &CancelToken) -> Result<Reach, PikPakError> {
        for at in [size / 4 * 3, size - 1] {
            let reply = self.with_retries(&RETRY_WAITS, cancel, || {
                let response = self
                    .media_agent
                    .get(url)
                    .header("Range", format!("bytes={at}-{at}"))
                    .header("Accept-Encoding", "identity")
                    .header("Referer", SHARE_REFERER)
                    .call()?;
                Ok(Reply {
                    status: response.status().as_u16(),
                    body: None,
                    retry_after_s: header(&response, "retry-after").and_then(|v| v.parse().ok()),
                    content_range: header(&response, "content-range"),
                })
            })?;
            let total = reply
                .content_range
                .and_then(|range| range.rsplit_once('/')?.1.trim().parse().ok());
            if reply.status != 206 || total != Some(size) {
                return Ok(Reach::Part(total.filter(|total| *total != size)));
            }
        }
        Ok(Reach::Whole)
    }

    /// A drive API request, repeated with a new captcha token or session when the answer
    /// asks for one.
    pub(super) fn call(&self, call: Call<'_>, cancel: &CancelToken) -> Result<Value, PikPakError> {
        let mut repeats = 0;
        loop {
            self.refresh_if_due(cancel)?;
            let session = lock(&self.session).clone();
            let (refusal, captcha) = match self.attempt(&call, session.as_ref(), cancel) {
                Ok(body) => return Ok(body),
                Err(Failure::Other(error)) => return Err(error),
                Err(Failure::Refused { refusal, captcha }) => (refusal, captcha),
            };
            if repeats < MAX_REPEATS {
                // PikPak sends the same code for some files it refuses, with a name of their own.
                if refusal.code == CAPTCHA_REFUSED && !refusal.error.starts_with("file_") {
                    let mut current = lock(&self.captcha);
                    // Another thread may have replaced the refused token already.
                    if current.token == captcha {
                        current.stale = true;
                    }
                    repeats += 1;
                    continue;
                }
                if let Some(session) = &session
                    && session_expired(refusal.code)
                {
                    self.refresh_stale(&session.access_token, cancel)?;
                    repeats += 1;
                    continue;
                }
            }
            let mut secrets = self.secrets();
            secrets.push(captcha);
            for (name, value) in call.query {
                if matches!(*name, "pass_code" | "pass_code_token") {
                    secrets.push((*value).to_owned());
                }
            }
            if let Some(body) = &call.body {
                secrets.push(text(&body["pass_code_token"]).to_owned());
            }
            return Err(refusal.into_error(session.is_some(), &secrets));
        }
    }

    fn attempt(
        &self,
        call: &Call<'_>,
        session: Option<&Session>,
        cancel: &CancelToken,
    ) -> Result<Value, Failure> {
        let action = format!("{}:{}", call.method.name(), call.path);
        let captcha = self.captcha_token(&action, session, cancel)?;
        let mut url = format!("{}{}", self.endpoints.api, call.path);
        let mut query = form_urlencoded::Serializer::new(String::new());
        for (name, value) in call.query {
            if !value.is_empty() {
                query.append_pair(name, value);
            }
        }
        let query = query.finish();
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        let body = call.body.as_ref().map(Value::to_string);
        let headers = self.headers(&captcha, session);
        let tries = if call.once { &[] } else { &RETRY_WAITS[..] };
        let reply = self.send(call.method, &url, &headers, body.as_deref(), tries, cancel)?;
        judge(reply, &captcha)
    }

    /// The captcha token to send, asking for one when there is none or it was refused.
    fn captcha_token(
        &self,
        action: &str,
        session: Option<&Session>,
        cancel: &CancelToken,
    ) -> Result<String, Failure> {
        let previous = {
            let captcha = lock(&self.captcha);
            if !captcha.token.is_empty() && !captcha.stale {
                return Ok(captcha.token.clone());
            }
            captcha.token.clone()
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis())
            .to_string();
        let body = json!({
            "action": action,
            "captcha_token": previous,
            "client_id": CLIENT_ID,
            "device_id": self.device_id,
            "meta": {
                "captcha_sign": captcha_sign(&self.device_id, &timestamp),
                "client_version": CLIENT_VERSION,
                "package_name": PACKAGE_NAME,
                "timestamp": timestamp,
                "user_id": session.map_or("", |session| session.user_id.as_str()),
            },
            "redirect_uri": REDIRECT_URI,
        })
        .to_string();
        let url = format!(
            "{}/v1/shield/captcha/init?client_id={CLIENT_ID}",
            self.endpoints.user
        );
        let headers = self.headers(&previous, session);
        let reply = self.send(
            Method::Post,
            &url,
            &headers,
            Some(&body),
            &RETRY_WAITS,
            cancel,
        )?;
        let answer = judge(reply, &previous).inspect_err(|_| {
            // The old token may be what was refused.
            *lock(&self.captcha) = Captcha::default();
        })?;
        if !text(&answer["url"]).is_empty() {
            return Err(PikPakError::HumanCheck.into());
        }
        let token = text(&answer["captcha_token"]);
        if token.is_empty() {
            return Err(PikPakError::BadAnswer("no captcha token".to_owned()).into());
        }
        *lock(&self.captcha) = Captcha {
            token: token.to_owned(),
            stale: false,
        };
        Ok(token.to_owned())
    }

    fn headers(&self, captcha: &str, session: Option<&Session>) -> Vec<(&'static str, String)> {
        let mut headers = vec![
            ("Content-Type", "application/json".to_owned()),
            ("X-Client-ID", CLIENT_ID.to_owned()),
            ("X-Device-ID", self.device_id.clone()),
        ];
        if !captcha.is_empty() {
            headers.push(("X-Captcha-Token", captcha.to_owned()));
        }
        if let Some(session) = session {
            headers.push(("Authorization", format!("Bearer {}", session.access_token)));
        }
        headers
    }

    fn send(
        &self,
        method: Method,
        url: &str,
        headers: &[(&'static str, String)],
        body: Option<&str>,
        waits: &[u32],
        cancel: &CancelToken,
    ) -> Result<Reply, PikPakError> {
        self.with_retries(waits, cancel, || {
            let mut response = match method {
                Method::Get => {
                    let mut request = self.agent.get(url);
                    for (name, value) in headers {
                        request = request.header(*name, value);
                    }
                    request.call()?
                }
                Method::Post => {
                    let mut request = self.agent.post(url);
                    for (name, value) in headers {
                        request = request.header(*name, value);
                    }
                    request.send(body.unwrap_or_default())?
                }
            };
            let bytes = response.body_mut().read_to_vec()?;
            Ok(Reply {
                status: response.status().as_u16(),
                body: serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .filter(Value::is_object),
                retry_after_s: header(&response, "retry-after").and_then(|v| v.parse().ok()),
                content_range: None,
            })
        })
    }

    /// Runs `once` until it does not meet transient trouble, again after each of `waits`.
    fn with_retries(
        &self,
        waits: &[u32],
        cancel: &CancelToken,
        mut once: impl FnMut() -> Result<Reply, ureq::Error>,
    ) -> Result<Reply, PikPakError> {
        let mut waits = waits.iter().copied();
        loop {
            if cancel.is_cancelled() {
                return Err(PikPakError::Canceled);
            }
            let pause = match once() {
                Ok(reply) => {
                    let transient = matches!(reply.status, 408 | 429 | 500..=599)
                        // A spent limit or a full drive stays so, whatever the status.
                        && !reply.body.as_ref().is_some_and(|body| {
                            matches!(
                                named_error(text(&body["error"]), ""),
                                Some(PikPakError::DriveFull | PikPakError::DailyLimit(_))
                            )
                        });
                    if !transient {
                        return Ok(reply);
                    }
                    let asked = reply.retry_after_s.unwrap_or(0);
                    match waits.next() {
                        Some(pause) if asked <= MAX_RETRY_AFTER_S => {
                            pause.max(u32::try_from(asked).unwrap_or(0))
                        }
                        _ => {
                            return Err(PikPakError::Http {
                                status: reply.status,
                                retry_after_s: reply.retry_after_s,
                            });
                        }
                    }
                }
                Err(error) => match waits.next() {
                    Some(pause) => pause,
                    None => return Err(PikPakError::Network(describe(&error))),
                },
            };
            wait(self.tick * pause, cancel)?;
        }
    }

    fn refresh_if_due(&self, cancel: &CancelToken) -> Result<(), PikPakError> {
        let stale = lock(&self.session)
            .as_ref()
            .filter(|session| session.expires_at.saturating_sub(unix_now()) <= REFRESH_AHEAD_S)
            .map(|session| session.access_token.clone());
        match stale {
            Some(stale) => self.refresh_stale(&stale, cancel),
            None => Ok(()),
        }
    }

    /// Replaces the session whose access token is `stale`, unless another thread did so
    /// while this one waited for its turn.
    fn refresh_stale(&self, stale: &str, cancel: &CancelToken) -> Result<(), PikPakError> {
        let _one = lock(&self.refreshing);
        let Some(session) = lock(&self.session).clone() else {
            return Err(PikPakError::LoginExpired);
        };
        if session.access_token != stale {
            return Ok(());
        }
        let session = match self.renewed_elsewhere(&session) {
            Some(stored) => {
                self.take_over(stored.clone());
                if stored.expires_at.saturating_sub(unix_now()) > REFRESH_AHEAD_S {
                    return Ok(());
                }
                stored
            }
            None => session,
        };
        match self.request_session(&session.refresh_token, cancel) {
            Ok(renewed) => {
                self.adopt(renewed);
                Ok(())
            }
            Err(PikPakError::LoginExpired) => {
                // Another copy may have been faster and still be storing what it got.
                for tick in 0..=STORE_TICKS {
                    if tick > 0 {
                        wait(self.tick, cancel)?;
                    }
                    if let Some(stored) = self.renewed_elsewhere(&session) {
                        self.take_over(stored);
                        return Ok(());
                    }
                }
                self.forget();
                Err(PikPakError::LoginExpired)
            }
            Err(error) => Err(error),
        }
    }

    /// The stored login, if it is newer than `session`: a second copy of the app that uses the
    /// same data has renewed it. A refresh token works once, so the one this copy has is dead
    /// then, and the login must be neither given up nor removed from the disk. An older one on
    /// the disk is there when this copy could not store its own.
    fn renewed_elsewhere(&self, session: &Session) -> Option<Session> {
        self.sessions
            .load()
            .filter(|stored| stored.expires_at > session.expires_at)
    }

    fn take_over(&self, stored: Session) {
        *lock(&self.session) = Some(stored);
        *lock(&self.captcha) = Captcha::default();
    }

    /// POST /v1/auth/token. `LoginExpired` means PikPak says the token is no good.
    fn request_session(
        &self,
        refresh_token: &str,
        cancel: &CancelToken,
    ) -> Result<Session, PikPakError> {
        let url = format!(
            "{}/v1/auth/token?client_id={CLIENT_ID}",
            self.endpoints.user
        );
        let body = json!({
            "client_id": CLIENT_ID,
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
        })
        .to_string();
        // The web client is a public one: no captcha, no old access token, no secret.
        let headers = self.headers("", None);
        let reply = self.send(
            Method::Post,
            &url,
            &headers,
            Some(&body),
            &RETRY_WAITS,
            cancel,
        )?;
        let status = reply.status;
        match judge(reply, "") {
            Ok(answer) => {
                let access_token = text(&answer["access_token"]);
                let next = text(&answer["refresh_token"]);
                if access_token.is_empty() || next.is_empty() {
                    return Err(PikPakError::BadAnswer(
                        "no session in the answer".to_owned(),
                    ));
                }
                let lifetime = flag_u64(&answer["expires_in"]).unwrap_or(DEFAULT_EXPIRES_IN_S);
                Ok(Session {
                    access_token: access_token.to_owned(),
                    refresh_token: next.to_owned(),
                    user_id: text(&answer["sub"]).to_owned(),
                    expires_at: unix_now()
                        .saturating_add(i64::try_from(lifetime).unwrap_or(i64::MAX)),
                })
            }
            Err(Failure::Other(error)) => Err(error),
            Err(Failure::Refused { refusal, .. }) => {
                if token_refused(status, &refusal) {
                    return Err(PikPakError::LoginExpired);
                }
                Err(refusal.into_error(true, &[refresh_token.to_owned()]))
            }
        }
    }

    /// Takes over a new session and stores it.
    fn adopt(&self, session: Session) {
        *lock(&self.session) = Some(session.clone());
        // A captcha token belongs to the login it was asked with.
        *lock(&self.captcha) = Captcha::default();
        // The session still works until the app closes, so a failed save is only reported.
        if let Err(error) = self.sessions.save(&session) {
            let secrets = [session.access_token, session.refresh_token];
            eprintln!(
                "could not store the PikPak login: {}",
                scrub(&error, &secrets)
            );
        }
    }

    fn forget(&self) {
        let old = lock(&self.session).take();
        *lock(&self.captcha) = Captcha::default();
        if let Err(error) = self.sessions.clear() {
            let secrets = old.map(|old| [old.access_token, old.refresh_token]);
            eprintln!(
                "could not remove the stored PikPak login: {}",
                scrub(
                    &error,
                    secrets.as_ref().map_or(&[], |secrets| secrets.as_slice())
                )
            );
        }
    }

    /// Text the server wrote, made safe for a message.
    pub(super) fn scrubbed(&self, message: &str) -> String {
        scrub(message, &self.secrets())
    }

    /// What must not appear in a message the server wrote.
    fn secrets(&self) -> Vec<String> {
        let mut secrets = vec![lock(&self.captcha).token.clone()];
        if let Some(session) = lock(&self.session).as_ref() {
            secrets.push(session.access_token.clone());
            secrets.push(session.refresh_token.clone());
        }
        secrets
    }
}

/// A poisoned lock still holds usable data: every write here is a single assignment.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn wait(duration: Duration, cancel: &CancelToken) -> Result<(), PikPakError> {
    let until = Instant::now() + duration;
    loop {
        if cancel.is_cancelled() {
            return Err(PikPakError::Canceled);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        thread::sleep(left.min(WAIT_SLICE));
    }
}

/// The string value, or "" for a missing field or another type.
pub(super) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// A non-negative whole number sent as a number or as a string; fractions are cut off.
pub(super) fn flag_u64(value: &Value) -> Option<u64> {
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    let digits = match value.as_str() {
        Some(string) => string.trim().to_owned(),
        None => value.as_number()?.to_string(),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((&digits, ""));
    fraction
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| whole.parse().ok())
        .flatten()
}

fn header(response: &ureq::http::Response<ureq::Body>, name: &str) -> Option<String> {
    let value = response.headers().get(name)?.to_str().ok()?;
    Some(value.trim().to_owned())
}

/// A transport error in fixed words: ureq's own text can quote the URL.
fn describe(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "the request timed out".to_owned(),
        ureq::Error::Io(error) => format!("the connection failed ({})", error.kind()),
        ureq::Error::HostNotFound => "the host was not found".to_owned(),
        ureq::Error::ConnectionFailed => "the connection failed".to_owned(),
        _ => "the request failed".to_owned(),
    }
}

/// The body of a successful answer, or why it is not one.
fn judge(reply: Reply, captcha: &str) -> Result<Value, Failure> {
    let success = (200..300).contains(&reply.status);
    let Some(body) = reply.body else {
        return Err(Failure::Other(if success {
            PikPakError::BadAnswer("not a JSON object".to_owned())
        } else {
            PikPakError::Http {
                status: reply.status,
                retry_after_s: reply.retry_after_s,
            }
        }));
    };
    let code = body["error_code"]
        .as_i64()
        .or_else(|| body["error_code"].as_str()?.parse().ok())
        .unwrap_or(0);
    if code == 0 && success {
        return Ok(body);
    }
    Err(Failure::Refused {
        refusal: Refusal {
            status: reply.status,
            code,
            error: text(&body["error"]).to_owned(),
            message: text(&body["error_description"]).to_owned(),
            retry_after_s: reply.retry_after_s,
        },
        captcha: captcha.to_owned(),
    })
}

fn session_expired(code: i64) -> bool {
    matches!(code, 16 | 4121 | 4122)
}

/// Whether the answer to a refresh says the refresh token itself is invalid.
fn token_refused(status: u16, refusal: &Refusal) -> bool {
    let error = refusal.error.to_ascii_lowercase();
    refusal.code == 4126
        || ((400..500).contains(&status)
            && (error.contains("invalid_grant")
                || (error.contains("token")
                    && !error.contains("captcha")
                    && (error.contains("invalid") || error.contains("expired")))))
}

/// The errors PikPak names that this module has its own variant for.
fn named_error(error: &str, message: &str) -> Option<PikPakError> {
    let error = error.to_ascii_lowercase().replace(' ', "_");
    if error.contains("space_not_enough") {
        Some(PikPakError::DriveFull)
    } else if error.contains("daily") && error.contains("limit") {
        let said = if message.is_empty() { &error } else { message };
        Some(PikPakError::DailyLimit(said.to_owned()))
    } else if error.contains("file_in_recycle_bin") {
        Some(PikPakError::InTrash)
    } else if error.contains("file_deleted")
        || (error.contains("file") && error.contains("not_found"))
    {
        Some(PikPakError::FileGone)
    } else {
        None
    }
}

fn check_share_status(body: &Value) -> Result<(), PikPakError> {
    match text(&body["share_status"]) {
        "" | "OK" => Ok(()),
        "PASS_CODE_EMPTY" => Err(PikPakError::PassCodeRequired),
        "PASS_CODE_ERROR" => Err(PikPakError::PassCodeWrong),
        status => Err(PikPakError::ShareUnavailable {
            status: status.to_owned(),
            message: scrub(text(&body["share_status_text"]), &[]),
        }),
    }
}

/// Server text made safe for a message: known secrets and every URL's query are removed.
fn scrub(message: &str, secrets: &[String]) -> String {
    let mut message = message.to_owned();
    for secret in secrets.iter().filter(|secret| secret.len() >= 3) {
        message = message.replace(secret, "***");
    }
    let words: Vec<&str> = message
        .split(' ')
        .map(|word| match word.find(['?', '#']) {
            Some(cut) if word.contains("://") => &word[..cut],
            _ => word,
        })
        .collect();
    words.join(" ").chars().take(MAX_MESSAGE_CHARS).collect()
}

/// An id that goes into a request's path: it must not be able to change the path.
pub(super) fn path_id(id: &str) -> Result<&str, PikPakError> {
    let plain = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    plain
        .then_some(id)
        .ok_or_else(|| PikPakError::BadAnswer("an id has unexpected characters".to_owned()))
}

fn is_web_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// The original file's link in a file's description: `web_content_link`, else, for the
/// user's own file, the `application/octet-stream` link.
pub(super) fn direct_link(file: &Value, own_file_id: Option<&str>) -> Option<DownloadLink> {
    let octet = &file["links"]["application/octet-stream"];
    let mut url = text(&file["web_content_link"]);
    if !is_web_url(url) && own_file_id.is_some() {
        url = text(&octet["url"]);
    }
    if !is_web_url(url) {
        return None;
    }
    let mut expire = text(&file["expire"]);
    if expire.is_empty() {
        expire = text(&octet["expire"]);
    }
    Some(DownloadLink {
        url: url.to_owned(),
        own_file_id: own_file_id.map(str::to_owned),
        own_copied_at: None,
        expires_at: expires_at(expire, url),
    })
}

/// From an RFC 3339 `expire` field, else from the URL's `Expires` or `e` query value.
fn expires_at(expire: &str, url: &str) -> Option<i64> {
    if let Ok(time) = OffsetDateTime::parse(expire, &Rfc3339) {
        return Some(time.unix_timestamp());
    }
    let url = Url::parse(url).ok()?;
    url.query_pairs()
        .filter(|(name, _)| name == "Expires" || name == "e")
        .find_map(|(_, value)| value.parse::<i64>().ok())
        // Smaller numbers are not dates of this century.
        .filter(|seconds| *seconds > 1_000_000_000)
}
