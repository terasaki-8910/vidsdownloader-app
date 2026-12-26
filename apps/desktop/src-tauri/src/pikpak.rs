//! PikPak shares in the app: the login, reading a share for the picker, and queueing the
//! chosen files. What PikPak's API needs lives in `vids_core::pikpak`; no token and no signed
//! URL ever goes to the webview.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use vids_core::executor::JobOptions;
use vids_core::page_images::BROWSER_USER_AGENT;
use vids_core::pikpak::{
    self, Accounts, Copies, CopyStore, Downloader, Endpoints, FileKind, Limits, OwnCopy,
    PikPakClient, PikPakError, PikPakItem, Quota, SITE_NAME, Session, SessionStore, ShareAccess,
    ShareFile, ShareRef, Start,
};
use vids_core::queue::{CancelToken, JobDetails, JobId};
use vids_core::store::{JobFilter, Store, TransferLogEntry};
use vids_core::transfer::Http;
use vids_core::types::JobState;

use crate::browser::write_private_file;
use crate::commands::{apply_chosen_destination, job_options};
use crate::method_options::validate_dest_dir;
use crate::models::{PikPakSettings, Preset};
use crate::sites::{self, Site};
use crate::state::{AppState, TARGET_OS, lock_recover};

/// The folder below the download folder that holds every share's files.
const SAVE_FOLDER: &str = "PikPak";
const DEVICE_ID_SETTING: &str = "pikpak_device_id";
/// The copies in the user's own drive that are not known to be gone.
const COPIES_SETTING: &str = "pikpak_copies";
/// The error of a login that ends without one; the UI has its own text for it.
const LOGIN_MISSING: &str = "pikpak-login-missing";
/// The error of a login to a PikPak account that is registered already.
const LOGIN_KNOWN: &str = "pikpak-login-known";
/// The login on disk is this name and the account's id. Until 0.1.26 there was one login, and
/// the file had no id.
const LOGIN_FILE: &str = "pikpak-login";
/// Listings kept at once. The picker shows one; older ones were left behind by a reload.
const MAX_LISTINGS: usize = 4;
/// Files one request can queue.
const MAX_FILES: usize = 10_000;

/// Everything PikPak-related the app keeps while it runs.
pub struct PikPakState {
    accounts: Arc<Accounts>,
    /// Makes the client of an account.
    open: Box<dyn Fn(i64) -> PikPakClient + Send + Sync>,
    limits: Arc<Limits>,
    listings: Mutex<Listings>,
    login_watch: Mutex<LoginWatch>,
}

/// The logins the login page's storage held at the last looks.
#[derive(Default)]
struct LoginWatch {
    last: Option<String>,
    tried: Option<String>,
}

impl LoginWatch {
    /// Whether the page holds a login to take over: the same one at two looks in a row, so the
    /// page is done with it, and not one that was tried before, which would fail for ever.
    fn is_ready(&mut self, token: Option<String>) -> bool {
        let ready = token.is_some() && token == self.last && token != self.tried;
        self.last = token;
        ready
    }
}

#[derive(Default)]
struct Listings {
    next: u64,
    open: VecDeque<Arc<Listing>>,
}

/// One share being read, or read, for the picker.
struct Listing {
    token: String,
    share: ShareRef,
    pass_code: Option<String>,
    cancel: CancelToken,
    found: Mutex<Found>,
}

#[derive(Default)]
struct Found {
    files: Vec<ShareFile>,
    view: ListingView,
    /// Files and folders in the share's root.
    root_entries: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
enum ListingStatus {
    #[default]
    Listing,
    Done,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListingView {
    token: String,
    title: Option<String>,
    status: ListingStatus,
    folders_done: u32,
    folders_found: u32,
    problem: Option<Problem>,
    focus_file_id: Option<String>,
    focus_folder_id: Option<String>,
    /// Only the folder the URL points at, and what is in it, is read.
    folder_only: bool,
    /// Folders below the download folder in which the share's own tree is saved.
    save_folder: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Problem {
    kind: ProblemKind,
    message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum ProblemKind {
    NotAShare,
    Unavailable,
    PassCodeRequired,
    PassCodeWrong,
    Network,
    Other,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileView {
    id: String,
    name: String,
    folder: Vec<String>,
    folder_ids: Vec<String>,
    size: u64,
    kind: FileKind,
    thumbnail_url: Option<String>,
    duration_s: Option<u64>,
    saved: bool,
}

/// The payload of "pikpak-listing": the listing's state and the files new since the last one.
#[derive(Debug, Clone, Serialize)]
struct ListingEvent {
    #[serde(flatten)]
    view: ListingView,
    files: Vec<FileView>,
}

/// The app's PikPak logins; the payload of "pikpak-account".
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountsView {
    signed_in: bool,
    /// In the order of use.
    accounts: Vec<AccountView>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountView {
    id: i64,
    signed_in: bool,
    current: bool,
}

impl PikPakState {
    pub fn new(
        app: &AppHandle,
        store: &Arc<Mutex<Store>>,
        data_dir: &Path,
        settings: PikPakSettings,
    ) -> Self {
        let device_id = {
            let store = lock_recover(store);
            store
                .get_setting::<String>(DEVICE_ID_SETTING)
                .ok()
                .flatten()
                .unwrap_or_else(|| {
                    let id = pikpak::new_device_id();
                    if let Err(error) = store.set_setting(DEVICE_ID_SETTING, &id) {
                        eprintln!("could not store the PikPak device id: {error}");
                    }
                    id
                })
        };
        if let Err(error) = give_old_login_to_an_account(&lock_recover(store), data_dir) {
            eprintln!("could not take over the PikPak login: {error}");
        }
        let copies = Copies::new(Arc::new(CopyList(Arc::clone(store))));
        let guest = PikPakClient::new(
            endpoints(),
            device_id.clone(),
            Arc::new(NoSession),
            Arc::clone(&copies),
        );
        let accounts = Accounts::new(Arc::new(guest), Arc::clone(&copies), {
            let app = app.clone();
            move || report_accounts(&app)
        });
        let open = {
            let (app, data_dir) = (app.clone(), data_dir.to_owned());
            move |id| {
                let session = SessionFile {
                    path: login_file(&data_dir, id),
                    app: app.clone(),
                };
                let copies = Arc::clone(&copies);
                PikPakClient::new(endpoints(), device_id.clone(), Arc::new(session), copies)
            }
        };
        let state = Self {
            accounts: Arc::new(accounts),
            open: Box::new(open),
            limits: Arc::new(Limits::new(
                settings.parallel_files,
                settings.connections_per_file,
                settings.own_copies,
            )),
            listings: Mutex::default(),
            login_watch: Mutex::default(),
        };
        let sites = sites::list_sites(&lock_recover(store));
        match sites {
            Ok(sites) => state.take_accounts(&sites),
            Err(error) => eprintln!("could not read the PikPak accounts: {error}"),
        }
        state
    }

    /// Takes over which accounts the PikPak site has, their names and their order.
    pub fn take_accounts(&self, sites: &[Site]) {
        if let Some(site) = sites.iter().find(|site| site.name == SITE_NAME) {
            let accounts = site.accounts.iter();
            self.accounts.set(
                accounts
                    .map(|account| (account.id, account.label.clone()))
                    .collect(),
                &self.open,
            );
        }
    }

    fn accounts_view(&self) -> AccountsView {
        let accounts: Vec<AccountView> = self
            .accounts
            .states()
            .into_iter()
            .map(|account| AccountView {
                id: account.id,
                signed_in: account.signed_in,
                current: account.current,
            })
            .collect();
        AccountsView {
            signed_in: accounts.iter().any(|account| account.signed_in),
            accounts,
        }
    }

    /// What runs the queue's PikPak jobs.
    pub fn downloader(&self, store: Arc<Mutex<Store>>, work_dir: &Path) -> Downloader {
        let headers = vec![("Referer".to_owned(), "https://mypikpak.com/".to_owned())];
        Downloader::new(
            Arc::clone(&self.accounts) as Arc<dyn pikpak::LinkSource>,
            store,
            Http::new(BROWSER_USER_AGENT, headers),
            Arc::clone(&self.limits),
            TARGET_OS,
        )
        .with_staging(work_dir.join("partial"))
    }

    /// Removes, in the background, the copies in the user's drive that no download needs:
    /// their row was removed, or the app was closed or PikPak failed before they were gone.
    pub fn clean_up_copies(&self, store: &Arc<Mutex<Store>>) {
        let (accounts, store) = (Arc::clone(&self.accounts), Arc::clone(store));
        let how = self.limits.copies();
        tauri::async_runtime::spawn_blocking(move || {
            accounts.keep_needed(|| unfinished_files(&store));
            if let Err(error) = accounts.remove_copies(how) {
                eprintln!("could not remove a copy on PikPak: {error}");
            }
        });
    }

    /// Applies changed settings, to running downloads too.
    pub fn apply(&self, settings: PikPakSettings) {
        self.limits.set(
            settings.parallel_files,
            settings.connections_per_file,
            settings.own_copies,
        );
    }

    /// The login the page shown in the login browser has, if it is one of PikPak's pages.
    async fn page_login(
        browser: &crate::browser::BrowserManager,
        domains: &[String],
    ) -> Result<Option<String>, String> {
        let on_pikpak = browser
            .current_page_url()
            .and_then(|url| tauri::Url::parse(&url).ok())
            .and_then(|url| url.host_str().map(str::to_owned))
            .is_some_and(|host| {
                domains
                    .iter()
                    .any(|domain| sites::host_matches_domain(&host, domain))
            });
        if !on_pikpak {
            return Ok(None);
        }
        let key = serde_json::Value::from(pikpak::WEB_LOGIN_KEY);
        let found = browser
            .execute(&format!(
                "(() => {{ try {{ \
                 const token = JSON.parse(localStorage.getItem({key})).refresh_token; \
                 return typeof token === 'string' ? token : null; \
                 }} catch {{ return null; }} }})()"
            ))
            .await?;
        Ok(found
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_owned))
    }

    /// Whether someone has logged in on the page shown in the login browser, and the login was
    /// not tried yet. Asked again and again while the page is open.
    pub async fn login_is_ready(
        &self,
        browser: &crate::browser::BrowserManager,
        domains: &[String],
    ) -> bool {
        // A page that is just loading cannot be asked; the next look tells.
        let token = Self::page_login(browser, domains).await.unwrap_or(None);
        lock_recover(&self.login_watch).is_ready(token)
    }

    /// Takes over, for an account, the login of the page shown in the login browser. PikPak's
    /// web client keeps it in the page's storage, and the token in it works once, so the
    /// browser's copy is removed: from here on only the app renews it.
    pub async fn import_login(
        &self,
        browser: &crate::browser::BrowserManager,
        account_id: i64,
        domains: &[String],
    ) -> Result<(), String> {
        let Some(token) = Self::page_login(browser, domains).await? else {
            return Err(LOGIN_MISSING.to_owned());
        };
        lock_recover(&self.login_watch).tried = Some(token.clone());
        let accounts = Arc::clone(&self.accounts);
        let result = blocking(move || accounts.sign_in(account_id, &token)).await?;
        let refused = matches!(
            result,
            Err(PikPakError::KnownAccount | PikPakError::LoginExpired)
        );
        if result.is_ok() || refused {
            let key = serde_json::Value::from(pikpak::WEB_LOGIN_KEY);
            // The page's token no longer works. For another login the login page is needed.
            let reload = if refused { "; location.reload()" } else { "" };
            let forget = format!("localStorage.removeItem({key}){reload}");
            if let Err(error) = browser.execute(&forget).await {
                eprintln!("could not remove the page's PikPak login: {error}");
            }
        }
        result.map_err(|error| match error {
            PikPakError::LoginExpired => LOGIN_MISSING.to_owned(),
            PikPakError::KnownAccount => LOGIN_KNOWN.to_owned(),
            error => error.to_string(),
        })
    }

    pub fn sign_out(&self, account_id: i64) {
        self.accounts.sign_out(account_id);
    }

    fn listing(&self, token: &str) -> Option<Arc<Listing>> {
        lock_recover(&self.listings)
            .open
            .iter()
            .find(|listing| listing.token == token)
            .cloned()
    }

    fn add_listing(&self, share: ShareRef, pass_code: Option<String>) -> Arc<Listing> {
        let mut listings = lock_recover(&self.listings);
        listings.next += 1;
        let token = format!("share-{}", listings.next);
        let listing = Arc::new(Listing {
            found: Mutex::new(Found {
                view: ListingView {
                    token: token.clone(),
                    folders_found: 1,
                    ..ListingView::default()
                },
                ..Found::default()
            }),
            token,
            share,
            pass_code,
            cancel: CancelToken::new(),
        });
        listings.open.push_back(Arc::clone(&listing));
        while listings.open.len() > MAX_LISTINGS {
            if let Some(old) = listings.open.pop_front() {
                old.cancel.cancel();
            }
        }
        listing
    }

    fn drop_listing(&self, token: &str) {
        lock_recover(&self.listings).open.retain(|listing| {
            let dropped = listing.token == token;
            if dropped {
                listing.cancel.cancel();
            }
            !dropped
        });
    }
}

impl Found {
    /// The listing reads one folder of the share instead of all of it.
    fn start_in(&mut self, start: &Start, access: &ShareAccess) {
        let Some(folder) = start.ids.last() else {
            return;
        };
        self.view.folder_only = true;
        self.view.focus_folder_id = Some(folder.clone());
        // The files are saved where they would be if the whole share had been read.
        let root = &access.root;
        self.root_entries =
            root.files.len() + root.folders.len() + usize::from(!root.next_page_token.is_empty());
    }

    /// Adds a page of the listing, noting when it holds what the opened URL pointed at.
    fn add(&mut self, batch: pikpak::TreeBatch, hints: &[String]) -> Vec<ShareFile> {
        if self.view.folders_done == 0 && !self.view.folder_only {
            self.root_entries += batch.files.len() + batch.folders.len();
        }
        self.view.folders_done = batch.folders_done;
        self.view.folders_found = batch.folders_found;
        // The last id of a URL is the innermost one, so a later match replaces an earlier.
        let place = |id: &String| hints.iter().position(|hint| hint == id);
        let better = |current: &Option<String>, id: &String| {
            place(id)
                .is_some_and(|new| current.as_ref().and_then(place).is_none_or(|old| new > old))
        };
        for file in &batch.files {
            if better(&self.view.focus_file_id, &file.id) {
                self.view.focus_file_id = Some(file.id.clone());
            }
        }
        for folder in &batch.folders {
            if better(&self.view.focus_folder_id, &folder.id) {
                self.view.focus_folder_id = Some(folder.id.clone());
            }
        }
        self.files.extend(batch.files.iter().cloned());
        batch.files
    }

    fn end(&mut self, result: Result<(), PikPakError>) {
        match result {
            Ok(()) => self.view.status = ListingStatus::Done,
            Err(PikPakError::Canceled) => self.view.status = ListingStatus::Stopped,
            Err(error) => {
                self.view.status = ListingStatus::Failed;
                self.view.problem = Some(Problem::from(&error));
            }
        }
    }

    fn view(&self, share: &ShareRef) -> ListingView {
        ListingView {
            save_folder: self.base_folder(&share.share_id),
            ..self.view.clone()
        }
    }

    /// Folders below the download folder in which the share's own tree starts. A share of a
    /// single folder or file needs no folder of its own around it.
    fn base_folder(&self, share_id: &str) -> Vec<String> {
        let mut base = vec![SAVE_FOLDER.to_owned()];
        let root_is_known = self.view.folders_done > 0;
        if !(root_is_known && self.root_entries == 1) {
            base.push(match self.view.title.as_deref().map(str::trim) {
                Some(title) if !title.is_empty() => title.to_owned(),
                _ => pikpak::nameless(share_id),
            });
        }
        base
    }
}

impl From<&PikPakError> for Problem {
    fn from(error: &PikPakError) -> Self {
        let kind = match error {
            PikPakError::NotAShareLink => ProblemKind::NotAShare,
            PikPakError::ShareUnavailable { .. } | PikPakError::FileGone => {
                ProblemKind::Unavailable
            }
            PikPakError::PassCodeRequired => ProblemKind::PassCodeRequired,
            PikPakError::PassCodeWrong => ProblemKind::PassCodeWrong,
            PikPakError::Network(_) | PikPakError::Http { .. } => ProblemKind::Network,
            _ => ProblemKind::Other,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

/// PikPak's own hosts. A debug build takes a stand-in server from `VIDS_PIKPAK_TEST_SERVER`,
/// to try the whole way through the app without a share.
fn endpoints() -> Endpoints {
    #[cfg(debug_assertions)]
    if let Ok(server) = std::env::var("VIDS_PIKPAK_TEST_SERVER") {
        return Endpoints {
            api: server.clone(),
            user: server,
        };
    }
    Endpoints::default()
}

/// The job options' PikPak part for one file of a listing.
fn item(listing: &Listing, base: &[String], file: &ShareFile) -> PikPakItem {
    PikPakItem {
        share_id: listing.share.share_id.clone(),
        file_id: file.id.clone(),
        name: file.name.clone(),
        folder: base.iter().chain(&file.folder).cloned().collect(),
        folder_ids: file.folder_ids.clone(),
        size: file.size,
        hash: file.hash.clone(),
        kind: file.kind,
        thumbnail_url: file.thumbnail_url.clone(),
        duration_s: file.duration_s,
        pass_code: listing.pass_code.clone(),
        own_file_id: None,
        own_copied_at: None,
        share_is_short: false,
        target: None,
    }
}

/// Tells the UI which accounts have a login and which one is in use.
pub fn report_accounts(app: &AppHandle) {
    // While the app starts nobody listens yet.
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if let Err(error) = app.emit("pikpak-account", state.pikpak.accounts_view()) {
        eprintln!("could not report the PikPak logins: {error}");
    }
}

fn login_file(data_dir: &Path, account_id: i64) -> PathBuf {
    data_dir.join(format!("{LOGIN_FILE}-{account_id}"))
}

/// Gives the one login of earlier versions to the account that logged in last, which is then
/// used first.
fn give_old_login_to_an_account(store: &Store, data_dir: &Path) -> Result<(), String> {
    let old = data_dir.join(LOGIN_FILE);
    if !old.is_file() {
        return Ok(());
    }
    let site = sites::list_sites(store)?
        .into_iter()
        .find(|site| site.name == SITE_NAME)
        .ok_or_else(|| "there is no PikPak site".to_owned())?;
    let logged_in = site
        .accounts
        .iter()
        .filter(|account| account.cookie_count.is_some())
        .max_by_key(|account| account.updated_at)
        .map(|account| account.id);
    let account_id = logged_in
        .or(site.selected_account_id)
        .or_else(|| site.accounts.first().map(|account| account.id))
        .ok_or_else(|| "the PikPak site has no account".to_owned())?;
    fs::rename(&old, login_file(data_dir, account_id)).map_err(|error| error.to_string())?;
    sites::put_account_first(store, account_id, unix_now())
}

#[tauri::command]
pub async fn pikpak_account(state: State<'_, AppState>) -> Result<AccountsView, String> {
    Ok(state.pikpak.accounts_view())
}

/// Whether the login page that is open has a new login, for login_finish to take over. Only
/// yes or no: the login itself never goes to the webview.
#[tauri::command]
pub async fn pikpak_login_ready(state: State<'_, AppState>) -> Result<bool, String> {
    let (site_id, _) = state.browser.login_context()?;
    let site = sites::site_by_id(&lock_recover(&state.store), site_id)?;
    Ok(site.name == SITE_NAME
        && state
            .pikpak
            .login_is_ready(&state.browser, &site.domains)
            .await)
}

#[tauri::command]
pub async fn pikpak_sign_out(
    account_id: i64,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.pikpak.sign_out(account_id);
    // The site list says "logged in" by the same login.
    sites::set_account_cookie_status(
        &lock_recover(&state.store),
        account_id,
        None,
        None,
        unix_now(),
    )?;
    crate::account_commands::emit_sites(&app, &state)
}

#[tauri::command]
pub async fn pikpak_account_move(
    account_id: i64,
    up: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    sites::move_account(&lock_recover(&state.store), account_id, up, unix_now())?;
    crate::account_commands::emit_sites(&app, &state)
}

#[tauri::command]
pub async fn pikpak_quota(account_id: i64, state: State<'_, AppState>) -> Result<Quota, String> {
    let client = state
        .pikpak
        .accounts
        .client(account_id)
        .filter(|client| client.signed_in())
        .ok_or_else(|| "this account is not logged in".to_owned())?;
    blocking(move || client.quota())
        .await?
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn pikpak_open(
    url: String,
    pass_code: Option<String>,
    whole: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<ListingView, String> {
    let Some(share) = pikpak::parse_share_url(&url) else {
        let mut found = Found::default();
        found.end(Err(PikPakError::NotAShareLink));
        return Ok(found.view);
    };
    let pass_code = pass_code
        .map(|code| code.trim().to_owned())
        .filter(|code| !code.is_empty());
    let listing = state.pikpak.add_listing(share, pass_code);
    let client = state.pikpak.accounts.current();
    let opened = {
        let (client, listing) = (Arc::clone(&client), Arc::clone(&listing));
        blocking(move || client.open_share(&listing.share.share_id, listing.pass_code.as_deref()))
            .await?
    };
    let access = match opened {
        Ok(access) => access,
        Err(error) => {
            state.pikpak.drop_listing(&listing.token);
            let mut found = lock_recover(&listing.found);
            found.end(Err(error));
            return Ok(found.view(&listing.share));
        }
    };
    let view = {
        let mut found = lock_recover(&listing.found);
        found.view.title.clone_from(&access.title);
        found.view(&listing.share)
    };
    let store = Arc::clone(&state.store);
    // Goes on by itself: the picker shows each page as it arrives.
    tauri::async_runtime::spawn_blocking(move || {
        let send = |files: Vec<ShareFile>, view: ListingView| {
            let files = file_views(&store, files);
            if let Err(error) = app.emit("pikpak-listing", ListingEvent { view, files }) {
                eprintln!("could not report a share's files: {error}");
            }
        };
        // A folder deep in a large share is read by itself, unless everything was asked for.
        let start = if whole {
            Ok(Start::default())
        } else {
            pikpak::find_start(&client, &access, &listing.share, &listing.cancel)
        };
        let result = start.and_then(|start| {
            lock_recover(&listing.found).start_in(&start, &access);
            pikpak::list_tree(&client, &access, &start, &listing.cancel, &mut |batch| {
                let (files, view) = {
                    let mut found = lock_recover(&listing.found);
                    let files = found.add(batch, &listing.share.hints);
                    (files, found.view(&listing.share))
                };
                send(files, view);
            })
        });
        let view = {
            let mut found = lock_recover(&listing.found);
            found.end(result);
            found.view(&listing.share)
        };
        send(Vec::new(), view);
    });
    Ok(view)
}

fn file_views(store: &Mutex<Store>, files: Vec<ShareFile>) -> Vec<FileView> {
    let store = lock_recover(store);
    files
        .into_iter()
        .map(|file| FileView {
            saved: store
                .has_saved_record(SITE_NAME, &file.id)
                .unwrap_or_default(),
            id: file.id,
            name: file.name,
            folder: file.folder,
            folder_ids: file.folder_ids,
            size: file.size,
            kind: file.kind,
            thumbnail_url: file.thumbnail_url,
            duration_s: file.duration_s,
        })
        .collect()
}

#[tauri::command]
pub async fn pikpak_close(token: String, state: State<'_, AppState>) -> Result<(), String> {
    state.pikpak.drop_listing(&token);
    Ok(())
}

#[tauri::command]
pub async fn pikpak_enqueue(
    token: String,
    file_ids: Vec<String>,
    tz_offset_seconds: i64,
    dest_dir: Option<String>,
    state: State<'_, AppState>,
) -> Result<Vec<u64>, String> {
    validate_dest_dir(dest_dir.as_deref())?;
    let listing = state
        .pikpak
        .listing(&token)
        .ok_or_else(|| "this share is no longer open".to_owned())?;
    let settings = lock_recover(&state.settings).clone();
    let planned = plan(&listing, &file_ids)?;
    let mut queued = Vec::with_capacity(planned.len());
    for (url, item) in planned {
        let details = JobDetails {
            title: Some(item.title()),
            site: Some(SITE_NAME.to_owned()),
            duration_s: item.duration_s.map(|seconds| seconds as f64),
            thumbnail_url: item.thumbnail_url.clone(),
            ..JobDetails::default()
        };
        let mut options = JobOptions {
            pikpak: Some(item),
            comments: false,
            ..job_options(&settings, Preset::Best, tz_offset_seconds)
        };
        apply_chosen_destination(&mut options, dest_dir.as_deref());
        let options = serde_json::to_value(options)
            .map_err(|error| format!("could not serialize job options: {error}"))?;
        queued.push(
            state
                .queue
                .enqueue_with_details(url, options, Some(details))
                .0,
        );
    }
    Ok(queued)
}

/// The chosen files in the listing's order, each once.
fn plan(listing: &Listing, file_ids: &[String]) -> Result<Vec<(String, PikPakItem)>, String> {
    if file_ids.is_empty() {
        return Err("no files were chosen".to_owned());
    }
    if file_ids.len() > MAX_FILES {
        return Err(format!("at most {MAX_FILES} files can be queued at once"));
    }
    let chosen: std::collections::HashSet<&str> = file_ids.iter().map(String::as_str).collect();
    let found = lock_recover(&listing.found);
    let share_id = &listing.share.share_id;
    let base = found.base_folder(share_id);
    let planned: Vec<_> = found
        .files
        .iter()
        .filter(|file| chosen.contains(file.id.as_str()))
        .map(|file| {
            // The share's page that shows the file's folder.
            let url = pikpak::share_page_url(share_id, &file.folder_ids);
            (url, item(listing, &base, file))
        })
        .collect();
    if planned.is_empty() {
        return Err("none of the chosen files is in this share".to_owned());
    }
    Ok(planned)
}

#[tauri::command]
pub async fn job_transfer_log(
    id: u64,
    state: State<'_, AppState>,
) -> Result<Vec<TransferLogEntry>, String> {
    let id = i64::try_from(id).map_err(|_| "id is too large".to_owned())?;
    lock_recover(&state.store)
        .transfer_log(id)
        .map_err(|error| error.to_string())
}

/// Where the PikPak jobs among `ids` keep their partial files. Read before the rows are
/// removed; [`discard_partial_files`] then clears those of the rows that went.
pub fn partial_files(store: &Mutex<Store>, ids: &[u64]) -> Vec<(JobId, PathBuf)> {
    let store = lock_recover(store);
    ids.iter()
        .filter_map(|id| {
            let job = store.get_job(i64::try_from(*id).ok()?).ok()?;
            let item = job.options_json.get("pikpak")?;
            let target = item.get("target")?.as_str()?;
            Some((JobId(*id), PathBuf::from(target)))
        })
        .collect()
}

pub fn discard_partial_files(files: &[(JobId, PathBuf)], removed: &[JobId]) {
    for (_, target) in files.iter().filter(|(id, _)| removed.contains(id)) {
        if let Err(error) = pikpak::discard_partial(target) {
            eprintln!("could not remove an unfinished download: {error}");
        }
    }
}

/// Share and file ids of the PikPak downloads that are not done.
fn unfinished_files(store: &Mutex<Store>) -> Option<Vec<(String, String)>> {
    let jobs = lock_recover(store)
        .list_jobs(JobFilter::All)
        .map_err(|error| eprintln!("could not read the downloads: {error}"))
        .ok()?;
    let files = jobs.iter().filter(|job| job.state != JobState::Done);
    Some(
        files
            .filter_map(|job| {
                let item = job.options_json.get("pikpak")?;
                let id = |name: &str| item.get(name)?.as_str().map(str::to_owned);
                Some((id("share_id")?, id("file_id")?))
            })
            .collect(),
    )
}

struct CopyList(Arc<Mutex<Store>>);

impl CopyStore for CopyList {
    fn load(&self) -> Vec<OwnCopy> {
        lock_recover(&self.0)
            .get_setting(COPIES_SETTING)
            .unwrap_or_else(|error| {
                eprintln!("could not read the list of copies on PikPak: {error}");
                None
            })
            .unwrap_or_default()
    }

    fn save(&self, copies: &[OwnCopy]) -> Result<(), String> {
        lock_recover(&self.0)
            .set_setting(COPIES_SETTING, &copies)
            .map_err(|error| error.to_string())
    }
}

/// For the client that is used without a login.
struct NoSession;

impl SessionStore for NoSession {
    fn load(&self) -> Option<Session> {
        None
    }

    fn save(&self, _: &Session) -> Result<(), String> {
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        Ok(())
    }
}

/// An account's login on disk: readable by this user only, on Windows encrypted for them.
struct SessionFile {
    path: PathBuf,
    app: AppHandle,
}

impl SessionStore for SessionFile {
    fn load(&self) -> Option<Session> {
        read_session(&self.path)
    }

    fn save(&self, session: &Session) -> Result<(), String> {
        let saved = write_session(&self.path, session);
        report_accounts(&self.app);
        saved
    }

    fn clear(&self) -> Result<(), String> {
        report_accounts(&self.app);
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        }
    }
}

fn read_session(path: &Path) -> Option<Session> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&protect::open(&bytes)?).ok()
}

/// Replaces the file in one step: the old token is dead once a new one was issued, so a file
/// cut off halfway would lose the login.
fn write_session(path: &Path, session: &Session) -> Result<(), String> {
    let text = serde_json::to_vec(session).map_err(|error| error.to_string())?;
    let fresh = path.with_extension("new");
    write_private_file(&fresh, &protect::seal(&text)?)?;
    fs::rename(&fresh, path).map_err(|error| error.to_string())
}

/// Windows: the Data Protection API, keyed to the Windows user.
#[cfg(target_os = "windows")]
mod protect {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::PCWSTR;

    pub fn seal(plain: &[u8]) -> Result<Vec<u8>, String> {
        convert(plain, |input, output| unsafe {
            CryptProtectData(
                input,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        })
    }

    pub fn open(sealed: &[u8]) -> Option<Vec<u8>> {
        convert(sealed, |input, output| unsafe {
            CryptUnprotectData(
                input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        })
        .ok()
    }

    fn convert(
        data: &[u8],
        call: impl FnOnce(
            *const CRYPT_INTEGER_BLOB,
            *mut CRYPT_INTEGER_BLOB,
        ) -> windows::core::Result<()>,
    ) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(data.len()).map_err(|_| "too much data".to_owned())?,
            pbData: data.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        call(&input, &mut output).map_err(|error| error.message())?;
        // SAFETY: on success the API hands over `cbData` bytes allocated with LocalAlloc.
        unsafe {
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(Some(HLOCAL(output.pbData.cast())));
            Ok(bytes)
        }
    }
}

/// macOS: the file's permissions protect it, as they do the browser's own data.
#[cfg(not(target_os = "windows"))]
mod protect {
    pub fn seal(plain: &[u8]) -> Result<Vec<u8>, String> {
        Ok(plain.to_vec())
    }

    pub fn open(sealed: &[u8]) -> Option<Vec<u8>> {
        Some(sealed.to_vec())
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| format!("a PikPak request failed: {error}"))
}

fn unix_now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vids_core::pikpak::{ShareFolder, TreeBatch};
    use vids_core::store::NewJob;

    fn file(id: &str, folders: &[&str]) -> ShareFile {
        ShareFile {
            id: id.to_owned(),
            name: format!("{id}.mp4"),
            folder: folders.iter().map(|name| (*name).to_owned()).collect(),
            folder_ids: folders.iter().map(|name| format!("id-{name}")).collect(),
            size: 10,
            kind: FileKind::Video,
            hash: None,
            thumbnail_url: None,
            duration_s: None,
        }
    }

    fn folder(name: &str) -> ShareFolder {
        ShareFolder {
            id: format!("id-{name}"),
            name: name.to_owned(),
            parent_ids: Vec::new(),
        }
    }

    fn batch(files: Vec<ShareFile>, folders: Vec<ShareFolder>, done: u32) -> TreeBatch {
        TreeBatch {
            files,
            folders,
            folders_done: done,
            folders_found: 3,
        }
    }

    fn listing(hints: &[&str], title: Option<&str>, batches: Vec<TreeBatch>) -> Listing {
        let hints: Vec<String> = hints.iter().map(|hint| (*hint).to_owned()).collect();
        let mut found = Found::default();
        found.view.title = title.map(str::to_owned);
        for batch in batches {
            found.add(batch, &hints);
        }
        Listing {
            token: "share-1".to_owned(),
            share: ShareRef {
                share_id: "VOabcdefghijklmn".to_owned(),
                path: Vec::new(),
                from_root: false,
                hints,
            },
            pass_code: Some("1234".to_owned()),
            cancel: CancelToken::new(),
            found: Mutex::new(found),
        }
    }

    fn folders_of(listing: &Listing, id: &str) -> Vec<String> {
        plan(listing, &[id.to_owned()]).unwrap().remove(0).1.folder
    }

    #[test]
    fn chosen_files_keep_the_shares_folders_and_order() {
        let listing = listing(
            &[],
            Some("旅行"),
            vec![
                batch(vec![file("a", &[])], vec![folder("x")], 1),
                batch(vec![file("b", &["x"]), file("c", &["x"])], vec![], 2),
            ],
        );
        let ids = ["c", "a", "a", "gone"].map(str::to_owned);
        let planned = plan(&listing, &ids).unwrap();
        let names: Vec<_> = planned.iter().map(|(_, item)| item.name.as_str()).collect();
        assert_eq!(names, ["a.mp4", "c.mp4"]);
        assert_eq!(planned[0].0, "https://mypikpak.com/s/VOabcdefghijklmn");
        assert_eq!(planned[1].0, "https://mypikpak.com/s/VOabcdefghijklmn/id-x");
        assert_eq!(planned[1].1.folder, ["PikPak", "旅行", "x"]);
        assert_eq!(planned[1].1.folder_ids, ["id-x"]);
        assert_eq!(planned[1].1.pass_code.as_deref(), Some("1234"));
        assert!(plan(&listing, &[]).is_err());
        assert!(plan(&listing, &["gone".to_owned()]).is_err());
    }

    #[test]
    fn a_share_of_one_folder_or_one_file_gets_no_folder_around_it() {
        let one_folder = listing(
            &[],
            Some("title"),
            vec![
                batch(vec![], vec![folder("x")], 1),
                batch(vec![file("b", &["x"])], vec![], 2),
            ],
        );
        assert_eq!(folders_of(&one_folder, "b"), ["PikPak", "x"]);
        let one_file = listing(
            &[],
            Some("a.mp4"),
            vec![batch(vec![file("a", &[])], vec![], 1)],
        );
        assert_eq!(folders_of(&one_file, "a"), ["PikPak"]);
        let untitled = listing(
            &[],
            None,
            vec![batch(vec![file("a", &[]), file("b", &[])], vec![], 1)],
        );
        assert_eq!(folders_of(&untitled, "a"), ["PikPak", "PikPak-efghijklmn"]);
    }

    #[test]
    fn the_page_a_link_pointed_at_is_found() {
        let listing = listing(
            &["id-x", "id-y", "b"],
            None,
            vec![
                batch(vec![file("a", &[])], vec![folder("y"), folder("x")], 1),
                batch(vec![file("b", &["x"])], vec![], 2),
            ],
        );
        let view = lock_recover(&listing.found).view.clone();
        assert_eq!(view.focus_folder_id.as_deref(), Some("id-y"));
        assert_eq!(view.focus_file_id.as_deref(), Some("b"));
    }

    #[test]
    fn a_folder_read_by_itself_is_saved_where_the_whole_share_would_put_it() {
        let start = Start {
            ids: vec!["id-x".to_owned(), "id-y".to_owned()],
            names: vec!["x".to_owned(), "y".to_owned()],
        };
        let entry = |id: &str| pikpak::FolderEntry {
            id: id.to_owned(),
            name: String::new(),
        };
        let one = vec![entry("id-x")];
        let two = vec![entry("id-x"), entry("id-z")];
        for (folders, next, expected) in [
            (one.clone(), "", &["PikPak", "x", "y"][..]),
            (two, "", &["PikPak", "旅行", "x", "y"]),
            (one, "more", &["PikPak", "旅行", "x", "y"]),
            // PikPak did not say what else is in the root.
            (Vec::new(), "", &["PikPak", "旅行", "x", "y"]),
        ] {
            let access = ShareAccess {
                share_id: "VOabcdefghijklmn".to_owned(),
                title: None,
                pass_code_token: String::new(),
                root: pikpak::FolderPage {
                    folders,
                    next_page_token: next.to_owned(),
                    ..pikpak::FolderPage::default()
                },
            };
            let share = listing(&["id-x", "id-y"], Some("旅行"), vec![]);
            {
                let mut found = lock_recover(&share.found);
                found.start_in(&start, &access);
                found.add(batch(vec![file("a", &["x", "y"])], vec![], 1), &[]);
                assert!(found.view.folder_only);
                assert_eq!(found.view.focus_folder_id.as_deref(), Some("id-y"));
            }
            assert_eq!(folders_of(&share, "a"), expected);
        }
        // From the root it is the whole share.
        let mut found = Found::default();
        let access = ShareAccess {
            share_id: String::new(),
            title: None,
            pass_code_token: String::new(),
            root: pikpak::FolderPage::default(),
        };
        found.start_in(&Start::default(), &access);
        assert_eq!(found.view, ListingView::default());
    }

    #[test]
    fn problems_say_what_the_picker_has_to_ask() {
        let kind = |error: PikPakError| Problem::from(&error).kind;
        assert_eq!(
            kind(PikPakError::PassCodeRequired),
            ProblemKind::PassCodeRequired
        );
        assert_eq!(kind(PikPakError::PassCodeWrong), ProblemKind::PassCodeWrong);
        assert_eq!(kind(PikPakError::NotAShareLink), ProblemKind::NotAShare);
        assert_eq!(kind(PikPakError::HumanCheck), ProblemKind::Other);
    }

    #[test]
    fn listings_serialize_as_the_ui_expects() {
        let mut found = Found::default();
        found.view.token = "share-1".to_owned();
        found.end(Err(PikPakError::NotAShareLink));
        let event = ListingEvent {
            view: found.view,
            files: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            serde_json::json!({
                "token": "share-1",
                "title": null,
                "status": "failed",
                "foldersDone": 0,
                "foldersFound": 0,
                "problem": { "kind": "notAShare", "message": "this is not a PikPak share link" },
                "focusFileId": null,
                "focusFolderId": null,
                "folderOnly": false,
                "saveFolder": [],
                "files": [],
            })
        );
    }

    #[test]
    fn a_login_on_the_page_is_taken_over_once_it_has_settled() {
        let mut watch = LoginWatch::default();
        let look =
            |watch: &mut LoginWatch, token: Option<&str>| watch.is_ready(token.map(str::to_owned));
        assert!(!look(&mut watch, None));
        assert!(!look(&mut watch, None));
        // The page may still be at it.
        assert!(!look(&mut watch, Some("one")));
        assert!(!look(&mut watch, Some("two")));
        assert!(look(&mut watch, Some("two")));

        // Refused, or the network failed: not again by itself, but another login is.
        watch.tried = Some("two".to_owned());
        assert!(!look(&mut watch, Some("two")));
        assert!(!look(&mut watch, None));
        assert!(!look(&mut watch, Some("three")));
        assert!(look(&mut watch, Some("three")));
    }

    #[test]
    fn the_copies_of_unfinished_downloads_are_needed() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let share = listing(
            &[],
            None,
            vec![batch(vec![file("a", &[]), file("b", &[])], vec![], 1)],
        );
        let ids = ["a", "b"].map(str::to_owned);
        let states = [JobState::Done, JobState::Failed];
        for ((url, item), state) in plan(&share, &ids).unwrap().into_iter().zip(states) {
            let new_job = NewJob {
                url,
                site: None,
                title: None,
                options_json: serde_json::json!({ "pikpak": item }),
                source_id: None,
            };
            let store = lock_recover(&store);
            let id = store.insert_job(new_job, 0).unwrap();
            store.update_job_state(id, state, None, 0).unwrap();
        }
        assert_eq!(
            unfinished_files(&store).unwrap(),
            [("VOabcdefghijklmn".to_owned(), "b".to_owned())]
        );
    }

    #[test]
    fn the_list_of_copies_survives_in_the_store() {
        let list = CopyList(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
        assert_eq!(list.load(), []);
        let copy = OwnCopy {
            key: 7,
            user_id: "u".to_owned(),
            share_id: "s".to_owned(),
            file_id: "f".to_owned(),
            id: Some("copy".to_owned()),
            task_id: None,
            asked_at: Some(5),
            done: true,
            withheld: Some(9),
        };
        list.save(std::slice::from_ref(&copy)).unwrap();
        assert_eq!(list.load(), [copy]);
    }

    #[test]
    fn the_login_of_an_earlier_version_goes_to_the_account_that_logged_in_last() {
        let store = Store::open_in_memory().unwrap();
        sites::seed_builtin_sites(&store, 1).unwrap();
        let site = || {
            let sites = sites::list_sites(&store).unwrap();
            sites.into_iter().find(|site| site.name == SITE_NAME)
        };
        let first = site().unwrap().accounts[0].id;
        let second = sites::add_account(&store, site().unwrap().id, "b", 1).unwrap();
        let third = sites::add_account(&store, site().unwrap().id, "c", 1).unwrap();
        for (id, at) in [(first, 5), (second.id, 9)] {
            sites::set_account_cookie_status(&store, id, Some(1), Some(at), 9).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        give_old_login_to_an_account(&store, dir.path()).unwrap();
        assert_eq!(site().unwrap().accounts[0].id, first, "there is no login");

        fs::write(dir.path().join(LOGIN_FILE), b"login").unwrap();
        for _ in 0..2 {
            give_old_login_to_an_account(&store, dir.path()).unwrap();
            let site = site().unwrap();
            let order: Vec<i64> = site.accounts.iter().map(|account| account.id).collect();
            assert_eq!(order, [second.id, first, third.id]);
            assert_eq!(site.selected_account_id, Some(second.id));
            let files = fs::read_dir(dir.path()).unwrap();
            let names: Vec<_> = files.map(|file| file.unwrap().path()).collect();
            assert_eq!(names, [login_file(dir.path(), second.id)]);
        }
    }

    #[test]
    fn the_accounts_serialize_as_the_ui_expects() {
        let view = AccountsView {
            signed_in: true,
            accounts: vec![AccountView {
                id: 3,
                signed_in: true,
                current: false,
            }],
        };
        assert_eq!(
            serde_json::to_value(view).unwrap(),
            serde_json::json!({
                "signedIn": true,
                "accounts": [{ "id": 3, "signedIn": true, "current": false }],
            })
        );
        let quota = serde_json::to_value(Quota::default()).unwrap();
        let mut keys: Vec<_> = quota.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "daily",
                "downloadLeft",
                "downloadLimit",
                "driveLimit",
                "driveUsed"
            ]
        );
    }

    #[test]
    fn a_login_survives_on_disk_unreadable_for_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pikpak-login");
        assert!(read_session(&path).is_none());
        let session = Session {
            access_token: "ACCESS".to_owned(),
            refresh_token: "REFRESH".to_owned(),
            user_id: "u".to_owned(),
            expires_at: 5,
        };
        write_session(&path, &session).unwrap();
        write_session(&path, &session).unwrap();
        assert!(read_session(&path).unwrap() == session);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(windows)]
        assert!(!String::from_utf8_lossy(&fs::read(&path).unwrap()).contains("REFRESH"));
        fs::write(&path, b"damaged").unwrap();
        assert!(read_session(&path).is_none());
    }
}
