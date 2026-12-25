//! The client against a `tiny_http` fake of both PikPak hosts.

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tiny_http::{Header, Response, Server};
use url::Url;

use super::*;
use crate::cookie_jar::unix_now;
use crate::queue::CancelToken;

const TICK: Duration = Duration::from_millis(5);

const CAPTCHA: &str = "/user/v1/shield/captcha/init";
const TOKEN: &str = "/user/v1/auth/token";
const SHARE: &str = "/api/drive/v1/share";
const DETAIL: &str = "/api/drive/v1/share/detail";
const FILE_INFO: &str = "/api/drive/v1/share/file_info";
const RESTORE: &str = "/api/drive/v1/share/restore";
const OWN: &str = "/api/drive/v1/files/own1";
const TASK: &str = "/api/drive/v1/tasks/task1";
const MEDIA: &str = "/media/stream";

#[derive(Clone)]
pub(in crate::pikpak) struct Hit {
    method: String,
    pub(in crate::pikpak) path: String,
    pub(in crate::pikpak) query: HashMap<String, String>,
    headers: HashMap<String, String>,
    pub(in crate::pikpak) body: Value,
    /// 1 for the first request to this path.
    n: usize,
    base: String,
}

pub(in crate::pikpak) struct Answer {
    status: u16,
    body: String,
    headers: Vec<(&'static str, String)>,
}

impl Answer {
    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

pub(in crate::pikpak) fn status(status: u16, body: Value) -> Answer {
    Answer {
        status,
        body: body.to_string(),
        headers: Vec::new(),
    }
}

pub(in crate::pikpak) fn ok(body: Value) -> Answer {
    status(200, body)
}

pub(in crate::pikpak) struct Fake {
    base: String,
    hits: Arc<Mutex<Vec<Hit>>>,
    server: Arc<Server>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    /// `handler` answers a request; `None` leaves it to the usual captcha and token answers.
    pub(in crate::pikpak) fn start(
        mut handler: impl FnMut(&Hit) -> Option<Answer> + Send + 'static,
    ) -> Self {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let base = format!("http://{}", server.server_addr().to_ip().unwrap());
        let hits: Arc<Mutex<Vec<Hit>>> = Arc::default();
        let thread = thread::spawn({
            let (server, hits, base) = (Arc::clone(&server), Arc::clone(&hits), base.clone());
            move || {
                for mut request in server.incoming_requests() {
                    let url = Url::parse(&format!("{base}{}", request.url())).unwrap();
                    let mut text = String::new();
                    request.as_reader().read_to_string(&mut text).unwrap();
                    let path = url.path().to_owned();
                    let hit = Hit {
                        method: request.method().to_string(),
                        query: url.query_pairs().into_owned().collect(),
                        headers: request
                            .headers()
                            .iter()
                            .map(|h| {
                                let name = h.field.as_str().as_str().to_ascii_lowercase();
                                (name, h.value.as_str().to_owned())
                            })
                            .collect(),
                        body: serde_json::from_str(&text).unwrap_or(Value::Null),
                        n: 1 + hits
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|h| h.path == path)
                            .count(),
                        base: base.clone(),
                        path,
                    };
                    hits.lock().unwrap().push(hit.clone());
                    let n = hit.n;
                    let answer = handler(&hit).unwrap_or_else(|| match hit.path.as_str() {
                        CAPTCHA => ok(json!({ "captcha_token": format!("captcha-{n}") })),
                        TOKEN => ok(tokens(n)),
                        _ => status(404, json!({ "error": "unexpected_request" })),
                    });
                    let mut response =
                        Response::from_string(answer.body).with_status_code(answer.status);
                    for (name, value) in answer.headers {
                        response.add_header(
                            Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap(),
                        );
                    }
                    // A client that stopped listening is not this server's concern.
                    let _ = request.respond(response);
                }
            }
        });
        Self {
            base,
            hits,
            server,
            thread: Some(thread),
        }
    }

    fn hits(&self, path: &str) -> Vec<Hit> {
        let hits = self.hits.lock().unwrap();
        hits.iter().filter(|h| h.path == path).cloned().collect()
    }

    pub(in crate::pikpak) fn last_login(&self) -> String {
        let hits = self.hits.lock().unwrap();
        hits.last().unwrap().headers["authorization"].clone()
    }

    pub(in crate::pikpak) fn requests(&self) -> usize {
        self.hits.lock().unwrap().len()
    }

    fn count(&self, path: &str) -> usize {
        self.hits(path).len()
    }

    pub(in crate::pikpak) fn endpoints(&self) -> Endpoints {
        Endpoints {
            api: format!("{}/api", self.base),
            user: format!("{}/user", self.base),
        }
    }

    fn client(&self, store: &Arc<MemoryStore>) -> PikPakClient {
        client(self.endpoints(), store)
    }

    fn anonymous(&self) -> PikPakClient {
        self.client(&Arc::default())
    }

    fn signed_in(&self) -> PikPakClient {
        self.client(&MemoryStore::with(session(3600)))
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn client(endpoints: Endpoints, store: &Arc<MemoryStore>) -> PikPakClient {
    let store: Arc<dyn SessionStore> = store.clone();
    PikPakClient::new(
        endpoints,
        "device-1".to_owned(),
        store,
        Copies::new(Arc::<MemoryCopies>::default()),
    )
    .with_tick(TICK)
}

/// A host that closes every connection at once.
fn dead_host() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || listener.incoming().for_each(drop));
    format!("http://{address}")
}

fn tokens(n: usize) -> Value {
    json!({
        "access_token": format!("access-{n}"),
        "refresh_token": format!("refresh-{n}"),
        "sub": "user1",
        "expires_in": 7200,
    })
}

#[derive(Default)]
pub(in crate::pikpak) struct MemoryStore(Mutex<Option<Session>>);

impl MemoryStore {
    pub(in crate::pikpak) fn with(session: Session) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(session))))
    }

    fn get(&self) -> Option<Session> {
        self.0.lock().unwrap().clone()
    }
}

impl SessionStore for MemoryStore {
    fn load(&self) -> Option<Session> {
        self.get()
    }

    fn save(&self, session: &Session) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(session.clone());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

/// The list of copies, kept for a second client as a restart of the app would.
#[derive(Default)]
pub(in crate::pikpak) struct MemoryCopies(pub Mutex<Vec<OwnCopy>>);

impl CopyStore for MemoryCopies {
    fn load(&self) -> Vec<OwnCopy> {
        self.0.lock().unwrap().clone()
    }

    fn save(&self, copies: &[OwnCopy]) -> Result<(), String> {
        *self.0.lock().unwrap() = copies.to_vec();
        Ok(())
    }
}

pub(in crate::pikpak) fn session(lifetime: i64) -> Session {
    Session {
        access_token: "access-0".to_owned(),
        refresh_token: "refresh-0".to_owned(),
        user_id: "user1".to_owned(),
        expires_at: unix_now() + lifetime,
    }
}

pub(in crate::pikpak) fn item() -> PikPakItem {
    PikPakItem {
        share_id: "share1".to_owned(),
        file_id: "file1".to_owned(),
        name: "a.mp4".to_owned(),
        folder: vec!["dir".to_owned()],
        folder_ids: vec!["folder1".to_owned()],
        size: 1000,
        hash: None,
        kind: FileKind::Video,
        thumbnail_url: None,
        duration_s: None,
        pass_code: None,
        own_file_id: None,
        own_copied_at: None,
        share_is_short: false,
        target: None,
    }
}

fn access() -> ShareAccess {
    ShareAccess {
        share_id: "share1".to_owned(),
        title: None,
        pass_code_token: String::new(),
        root: FolderPage::default(),
    }
}

fn open(client: &PikPakClient) -> Result<ShareAccess, PikPakError> {
    client.open_share("share1", None)
}

#[test]
fn the_client_can_be_shared_between_threads() {
    fn check<T: Send + Sync>() {}
    check::<PikPakClient>();
}

fn file(id: &str) -> Value {
    json!({ "kind": "drive#file", "id": id, "name": format!("{id}.mp4"), "size": "5" })
}

fn folder(id: &str) -> Value {
    json!({ "kind": "drive#folder", "id": id, "name": format!("name of {id}") })
}

fn tree(hit: &Hit) -> Option<Answer> {
    if hit.path != DETAIL {
        return None;
    }
    let parent = hit.query.get("parent_id").map_or("", String::as_str);
    let page = hit.query.get("page_token").map_or("", String::as_str);
    let (files, next) = match (parent, page) {
        ("", "") => (
            vec![
                json!({
                    "kind": "drive#file",
                    "id": "f1",
                    "name": "one.bin",
                    "mime_type": "video/mp4",
                    "size": "3221225472",
                    "hash": "0123456789ABCDEF0123456789abcdef01234567",
                    "thumbnail_link": "https://img.example/t.jpg",
                    "params": { "duration": "62" },
                }),
                folder("A"),
                folder("B"),
            ],
            "p2",
        ),
        ("", "p2") => (
            vec![
                json!({
                    "id": "f2",
                    "name": "two.zip",
                    "size": 7,
                    "hash": "not-a-hash",
                    "thumbnail_link": "http://img.example/t.jpg",
                }),
                folder("A"),
            ],
            "",
        ),
        ("A", "") => (vec![file("f3"), folder("C"), folder("A")], ""),
        ("C", "") => (vec![file("f4"), folder("B")], ""),
        _ => (Vec::new(), ""),
    };
    Some(ok(json!({
        "share_status": "OK",
        "files": files,
        "next_page_token": next,
    })))
}

#[test]
fn a_share_is_listed_breadth_first_one_batch_per_page() {
    let fake = Fake::start(tree);
    let client = fake.anonymous();
    let access = access();
    let mut batches = Vec::new();
    list_tree(
        &client,
        &access,
        &Start::default(),
        &CancelToken::new(),
        &mut |batch| {
            batches.push(batch);
        },
    )
    .unwrap();

    let progress: Vec<_> = batches
        .iter()
        .map(|b| (b.folders_done, b.folders_found))
        .collect();
    // Root (two pages), then A, B and C; A and B are not entered twice.
    assert_eq!(progress, [(0, 3), (1, 3), (2, 4), (3, 4), (4, 4)]);
    let files: Vec<_> = batches.iter().flat_map(|b| b.files.clone()).collect();
    let ids: Vec<_> = files.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["f1", "f2", "f3", "f4"]);
    assert_eq!(files[0].kind, FileKind::Video);
    assert_eq!(files[0].size, 3_221_225_472);
    assert_eq!(files[0].duration_s, Some(62));
    assert_eq!(files[0].hash.as_ref().map(String::len), Some(40));
    assert_eq!(
        files[0].thumbnail_url.as_deref(),
        Some("https://img.example/t.jpg")
    );
    assert_eq!(files[1].kind, FileKind::Archive);
    assert_eq!(files[1].size, 7);
    assert_eq!(files[1].hash, None);
    assert_eq!(files[1].thumbnail_url, None);
    assert_eq!(files[3].folder, ["name of A", "name of C"]);
    assert_eq!(files[3].folder_ids, ["A", "C"]);
    let folders: Vec<_> = batches.iter().flat_map(|b| b.folders.clone()).collect();
    assert_eq!(folders.len(), 3);
    assert_eq!(folders[2].id, "C");
    assert_eq!(folders[2].parent_ids, ["A"]);

    assert_eq!(fake.count(DETAIL), 5);
    assert_eq!(fake.count(CAPTCHA), 1);
    let first = &fake.hits(DETAIL)[0];
    assert_eq!(first.method, "GET");
    assert_eq!(first.query["with_audit"], "true");
    assert!(first.query["filters"].contains("PHASE_TYPE_COMPLETE"));
    assert!(!first.query.contains_key("parent_id"));
    assert_eq!(first.headers["x-captcha-token"], "captcha-1");
    assert_eq!(first.headers["x-device-id"], "device-1");
    assert_eq!(first.headers["x-client-id"], "YUMx5nI8ZU8Ap8pm");
    assert!(first.headers["user-agent"].contains("Mozilla"));
    assert!(!first.headers.contains_key("authorization"));
    let captcha = &fake.hits(CAPTCHA)[0].body;
    assert_eq!(captcha["action"], "GET:/drive/v1/share/detail");
    assert!(
        captcha["meta"]["captcha_sign"]
            .as_str()
            .unwrap()
            .starts_with("1.")
    );
}

/// A share URL whose path names these ids.
fn path_to(ids: &[&str], from_root: bool) -> ShareRef {
    ShareRef {
        share_id: "share1".to_owned(),
        path: ids.iter().map(|id| (*id).to_owned()).collect(),
        from_root,
        hints: Vec::new(),
    }
}

/// What listing the folder of `share` alone asks for and finds: the start, the file ids, and the folders
/// whose content was asked for.
fn listed(
    fake: &Fake,
    access: &ShareAccess,
    share: &ShareRef,
) -> (Start, Vec<ShareFile>, Vec<String>) {
    let client = fake.anonymous();
    let start = find_start(&client, access, share, &CancelToken::new()).unwrap();
    let mut files = Vec::new();
    list_tree(&client, access, &start, &CancelToken::new(), &mut |batch| {
        files.extend(batch.files);
    })
    .unwrap();
    let asked = fake
        .hits(DETAIL)
        .iter()
        .map(|hit| hit.query.get("parent_id").cloned().unwrap_or_default())
        .collect();
    (start, files, asked)
}

/// A share whose root, and folder A in it, are far too full to be read for one folder.
fn full(hit: &Hit, names: bool) -> Option<Answer> {
    match hit.path.as_str() {
        SHARE => Some(ok(json!({
            "share_status": "OK",
            "files": [file("f0"), folder("A")],
            "next_page_token": "more",
        }))),
        FILE_INFO => {
            let id = hit.query["file_id"].as_str();
            let info = if id.starts_with('f') {
                file(id)
            } else {
                folder(id)
            };
            Some(if names {
                ok(json!({ "share_status": "OK", "file_info": info }))
            } else {
                status(400, json!({ "error_code": 3, "error": "invalid_argument" }))
            })
        }
        DETAIL => {
            let parent = hit.query.get("parent_id").map_or("", String::as_str);
            let page: usize = hit
                .query
                .get("page_token")
                .map_or(0, |p| p.parse().unwrap());
            let (files, next) = match parent {
                "C" => (vec![file("f4"), folder("D")], String::new()),
                "D" => (vec![file("f5")], String::new()),
                _ => (
                    vec![folder(&format!("{parent}other{page}")), folder("elsewhere")],
                    (page + 1).to_string(),
                ),
            };
            Some(ok(
                json!({ "share_status": "OK", "files": files, "next_page_token": next }),
            ))
        }
        _ => None,
    }
}

#[test]
fn only_the_folder_a_url_points_at_is_read() {
    let fake = Fake::start(|hit| full(hit, true));
    let access = open(&fake.anonymous()).unwrap();
    let (start, files, asked) = listed(&fake, &access, &path_to(&["A", "C"], true));
    assert_eq!(start.ids, ["A", "C"]);
    assert_eq!(start.names, ["name of A", "name of C"]);
    // C and the folder in it; never the full folders above.
    assert_eq!(asked, ["C", "D"]);
    assert_eq!(fake.count(FILE_INFO), 1);
    assert_eq!(files[0].id, "f4");
    assert_eq!(files[0].folder, ["name of A", "name of C"]);
    assert_eq!(files[1].id, "f5");
    assert_eq!(files[1].folder, ["name of A", "name of C", "name of D"]);
    assert_eq!(files[1].folder_ids, ["A", "C", "D"]);
}

#[test]
fn a_file_at_the_end_of_the_path_stands_for_its_folder() {
    let fake = Fake::start(|hit| full(hit, true));
    let access = open(&fake.anonymous()).unwrap();
    let (start, _, asked) = listed(&fake, &access, &path_to(&["A", "C", "f4"], true));
    assert_eq!(start.ids, ["A", "C"]);
    assert_eq!(asked, ["C", "D"]);
}

#[test]
fn a_folder_without_a_name_of_its_own_is_looked_for_in_the_one_above() {
    // PikPak says nothing about the folder itself, and it is far down in a full one.
    let fake = Fake::start(|hit| full(hit, false));
    let access = open(&fake.anonymous()).unwrap();
    let (start, files, asked) = listed(&fake, &access, &path_to(&["A", "C"], true));
    assert_eq!(start.names, ["name of A", "PikPak-C"]);
    assert_eq!(files.len(), 2);
    // Ten pages of A for the name, one look into C, then the listing.
    assert_eq!(asked.iter().filter(|id| *id == "A").count(), 10);
    assert_eq!(asked[10..], ["C", "C", "D"]);

    // The top folder is far down in the root, which is as full: the root is only looked
    // through when the URL does not say that the folder is there.
    let fake = Fake::start(|hit| full(hit, true));
    let mut far = access.clone();
    far.root.folders.clear();
    let (start, _, asked) = listed(&fake, &far, &path_to(&["A", "C"], true));
    assert_eq!(start.names, ["name of A", "name of C"]);
    assert_eq!(asked, ["C", "D"]);
    let fake = Fake::start(|hit| full(hit, true));
    let (start, _, asked) = listed(&fake, &far, &path_to(&["C"], false));
    assert_eq!(start.names, ["name of C"]);
    assert_eq!(asked.iter().filter(|id| id.is_empty()).count(), 10);
    assert_eq!(asked[10..], ["C", "D"]);

    let fake = Fake::start(tree);
    let mut access = access;
    access.root = FolderPage::default();
    let (start, files, asked) = listed(&fake, &access, &path_to(&["A", "C"], true));
    assert_eq!(start.names, ["name of A", "name of C"]);
    assert_eq!(files[0].id, "f4");
    assert_eq!(asked, ["", "A", "C", "B"]);
}

#[test]
fn a_path_that_leads_nowhere_shows_the_whole_share() {
    // C is a folder of the share but not of its root, so the way to it is not known.
    for path in [&["C"][..], &["gone"], &["A", "gone"], &["f1", "A"], &[]] {
        let fake = Fake::start(tree);
        let (start, files, _) = listed(&fake, &access(), &path_to(path, false));
        assert_eq!(start, Start::default(), "{path:?}");
        assert_eq!(files.len(), 4, "{path:?}");
    }
}

#[test]
fn looking_for_a_folder_ends_with_the_network_and_when_canceled() {
    let fake = Fake::start(|hit| (hit.path == FILE_INFO).then(|| status(503, json!({}))));
    let client = fake.anonymous();
    let mut access = access();
    access.root.folders = vec![FolderEntry {
        id: "A".to_owned(),
        name: "a".to_owned(),
    }];
    let path = path_to(&["A", "C"], true);
    let found = find_start(&client, &access, &path, &CancelToken::new());
    assert!(matches!(found, Err(PikPakError::Http { status: 503, .. })));

    let cancel = CancelToken::new();
    cancel.cancel();
    let found = find_start(&client, &access, &path, &cancel);
    assert_eq!(found, Err(PikPakError::Canceled));
}

#[test]
fn a_listing_that_repeats_its_pages_ends() {
    let fake = Fake::start(|hit| {
        (hit.path == DETAIL).then(|| ok(json!({ "files": [], "next_page_token": "again" })))
    });
    let client = fake.anonymous();
    let access = access();
    let result = list_tree(
        &client,
        &access,
        &Start::default(),
        &CancelToken::new(),
        &mut |_| {},
    );
    assert!(matches!(result, Err(PikPakError::BadAnswer(_))));
    assert_eq!(fake.count(DETAIL), 2);
}

#[test]
fn a_share_password_is_asked_for_checked_and_passed_on() {
    let fake = Fake::start(|hit| match hit.path.as_str() {
        SHARE => Some(ok(match hit.query.get("pass_code").map(String::as_str) {
            None => json!({ "share_status": "PASS_CODE_EMPTY" }),
            Some("right-code") => json!({
                "share_status": "OK",
                "title": "Holiday",
                "pass_code_token": "share-token",
            }),
            Some(_) => json!({ "share_status": "PASS_CODE_ERROR" }),
        })),
        DETAIL => Some(ok(json!({ "files": [] }))),
        _ => None,
    });
    let client = fake.anonymous();
    assert_eq!(open(&client), Err(PikPakError::PassCodeRequired));
    assert_eq!(
        client.open_share("share1", Some("wrong-code")),
        Err(PikPakError::PassCodeWrong)
    );
    let access = client.open_share("share1", Some("right-code")).unwrap();
    assert_eq!(access.title.as_deref(), Some("Holiday"));
    client.list_page(&access, "folder1", "").unwrap();
    let detail = &fake.hits(DETAIL)[0];
    assert_eq!(detail.query["pass_code_token"], "share-token");
    assert_eq!(detail.query["parent_id"], "folder1");
}

#[test]
fn a_share_that_is_gone_is_unavailable_and_a_title_is_optional() {
    let fake = Fake::start(|hit| {
        (hit.path == SHARE).then(|| {
            ok(match hit.n {
                1 => json!({ "share_status": "DELETED", "share_status_text": "removed" }),
                _ => json!({ "share_status": "" }),
            })
        })
    });
    let client = fake.anonymous();
    assert_eq!(
        open(&client),
        Err(PikPakError::ShareUnavailable {
            status: "DELETED".to_owned(),
            message: "removed".to_owned(),
        })
    );
    assert_eq!(open(&client).unwrap().title, None);
}

#[test]
fn a_refused_captcha_token_is_renewed() {
    let fake = Fake::start(|hit| {
        (hit.path == SHARE && hit.n == 1)
            .then(|| status(400, json!({ "error_code": 9, "error": "captcha_invalid" })))
            .or_else(|| (hit.path == SHARE).then(|| ok(json!({}))))
    });
    let client = fake.anonymous();
    open(&client).unwrap();
    assert_eq!(fake.count(CAPTCHA), 2);
    assert_eq!(fake.hits(CAPTCHA)[1].body["captcha_token"], "captcha-1");
    assert_eq!(fake.hits(SHARE)[1].headers["x-captcha-token"], "captcha-2");
}

#[test]
fn a_request_is_repeated_at_most_twice() {
    let fake = Fake::start(|hit| {
        (hit.path == SHARE).then(|| {
            status(
                400,
                json!({ "error_code": "9", "error": "captcha_invalid" }),
            )
        })
    });
    let client = fake.anonymous();
    assert!(matches!(
        open(&client),
        Err(PikPakError::Api { code: 9, .. })
    ));
    assert_eq!(fake.count(SHARE), 3);
}

#[test]
fn a_captcha_answer_with_a_page_is_a_human_check() {
    let fake = Fake::start(|hit| {
        (hit.path == CAPTCHA)
            .then(|| ok(json!({ "captcha_token": "t", "url": "https://verify.example/x" })))
    });
    assert_eq!(open(&fake.anonymous()), Err(PikPakError::HumanCheck));
    assert_eq!(fake.count(SHARE), 0);
}

#[test]
fn an_expired_access_token_is_refreshed_and_stored() {
    let fake = Fake::start(|hit| {
        (hit.path == SHARE).then(|| {
            if hit.headers["authorization"] == "Bearer access-0" {
                status(401, json!({ "error_code": 16, "error": "unauthenticated" }))
            } else {
                ok(json!({}))
            }
        })
    });
    let store = MemoryStore::with(session(3600));
    let client = fake.client(&store);
    open(&client).unwrap();
    assert_eq!(fake.count(TOKEN), 1);
    let refresh = &fake.hits(TOKEN)[0];
    assert_eq!(refresh.body["refresh_token"], "refresh-0");
    assert_eq!(refresh.body["grant_type"], "refresh_token");
    assert!(!refresh.headers.contains_key("authorization"));
    let stored = store.get().unwrap();
    assert_eq!(stored.access_token, "access-1");
    assert_eq!(stored.refresh_token, "refresh-1");
    assert!(stored.expires_at >= unix_now() + 7000);
    assert_eq!(
        fake.hits(SHARE)[1].headers["authorization"],
        "Bearer access-1"
    );
    // The captcha token of the old login is not reused.
    assert_eq!(fake.count(CAPTCHA), 2);
}

#[test]
fn a_session_about_to_expire_is_refreshed_first() {
    let fake = Fake::start(|hit| (hit.path == SHARE).then(|| ok(json!({}))));
    let client = fake.client(&MemoryStore::with(session(200)));
    open(&client).unwrap();
    open(&client).unwrap();
    assert_eq!(fake.count(TOKEN), 1);
    assert_eq!(
        fake.hits(SHARE)[0].headers["authorization"],
        "Bearer access-1"
    );
}

#[test]
fn two_threads_refresh_once() {
    let fake = Fake::start(|hit| match hit.path.as_str() {
        TOKEN => {
            // Long enough for the other thread to find the session expired, too.
            thread::sleep(Duration::from_millis(50));
            None
        }
        SHARE => Some(ok(json!({}))),
        _ => None,
    });
    let client = fake.client(&MemoryStore::with(session(-10)));
    let start = Barrier::new(2);
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                start.wait();
                open(&client).unwrap();
            });
        }
    });
    assert_eq!(fake.count(TOKEN), 1);
    assert_eq!(fake.count(SHARE), 2);
}

#[test]
fn a_refused_refresh_token_ends_the_login() {
    for refusal in [
        json!({ "error": "invalid_grant" }),
        json!({ "error_code": 4126, "error": "unauthenticated" }),
    ] {
        let fake =
            Fake::start(move |hit| (hit.path == TOKEN).then(|| status(400, refusal.clone())));
        let store = MemoryStore::with(session(0));
        let client = fake.client(&store);
        assert_eq!(open(&client), Err(PikPakError::LoginExpired));
        assert!(!client.signed_in());
        assert_eq!(store.get(), None);
        assert_eq!(fake.count(SHARE), 0);
    }
}

/// PikPak's rule: a refresh token works once.
fn token_works_once(newest: &AtomicUsize, hit: &Hit) -> Option<Answer> {
    if hit.path != TOKEN {
        return (hit.path == SHARE).then(|| ok(json!({})));
    }
    let now = newest.load(Ordering::SeqCst);
    Some(if hit.body["refresh_token"] == format!("refresh-{now}") {
        newest.store(now + 1, Ordering::SeqCst);
        ok(tokens(now + 1))
    } else {
        status(400, json!({ "error_code": 4126, "error": "invalid_grant" }))
    })
}

#[test]
fn a_login_that_another_copy_of_the_app_renewed_is_not_lost() {
    let newest = Arc::new(AtomicUsize::new(0));
    let served = Arc::clone(&newest);
    let fake = Fake::start(move |hit| token_works_once(&served, hit));
    let store = MemoryStore::with(session(0));
    // Both copies read the login when they start.
    let (first, second) = (fake.client(&store), fake.client(&store));
    open(&first).unwrap();
    open(&second).unwrap();
    assert!(second.signed_in());
    assert_eq!(store.get().unwrap().refresh_token, "refresh-1");
    // The renewed login was there to be read: nothing was asked for twice.
    assert_eq!(fake.count(TOKEN), 1);
}

/// Another copy of the app stores the login it renewed between two looks of this one.
struct LateStore {
    looks: AtomicUsize,
    /// The login both copies had, and how many looks still find it.
    old: (Session, usize),
    cleared: AtomicUsize,
}

impl SessionStore for LateStore {
    fn load(&self) -> Option<Session> {
        let look = self.looks.fetch_add(1, Ordering::SeqCst);
        Some(if look < self.old.1 {
            self.old.0.clone()
        } else {
            Session {
                access_token: "access-9".to_owned(),
                refresh_token: "refresh-9".to_owned(),
                ..session(3600)
            }
        })
    }

    fn save(&self, _: &Session) -> Result<(), String> {
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        self.cleared.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn a_login_renewed_by_another_copy_at_the_same_moment_is_not_lost() {
    // One look at the start, one before the refresh, then up to four after it was refused.
    for old in 2..=5 {
        let fake = Fake::start(|hit| match hit.path.as_str() {
            TOKEN => Some(status(400, json!({ "error": "invalid_grant" }))),
            SHARE => Some(ok(json!({}))),
            _ => None,
        });
        let store = Arc::new(LateStore {
            looks: AtomicUsize::new(0),
            old: (session(0), old),
            cleared: AtomicUsize::new(0),
        });
        let sessions: Arc<dyn SessionStore> = store.clone();
        let copies = Copies::new(Arc::<MemoryCopies>::default());
        let client = PikPakClient::new(fake.endpoints(), "device-1".to_owned(), sessions, copies)
            .with_tick(TICK);
        open(&client).unwrap();
        assert_eq!(
            fake.hits(SHARE)[0].headers["authorization"],
            "Bearer access-9"
        );
        assert_eq!(fake.count(TOKEN), 1);
        assert_eq!(store.cleared.load(Ordering::SeqCst), 0);
    }
}

/// A disk that keeps what it had.
struct FullDisk(Session);

impl SessionStore for FullDisk {
    fn load(&self) -> Option<Session> {
        Some(self.0.clone())
    }

    fn save(&self, _: &Session) -> Result<(), String> {
        Err("no space left".to_owned())
    }

    fn clear(&self) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn a_login_that_could_not_be_stored_is_not_replaced_by_the_older_one_on_the_disk() {
    let newest = Arc::new(AtomicUsize::new(0));
    let served = Arc::clone(&newest);
    let fake = Fake::start(move |hit| {
        if hit.path == SHARE && hit.headers["authorization"] == "Bearer access-1" {
            return Some(status(401, json!({ "error_code": 16 })));
        }
        token_works_once(&served, hit)
    });
    let client = PikPakClient::new(
        fake.endpoints(),
        "device-1".to_owned(),
        Arc::new(FullDisk(session(0))),
        Copies::new(Arc::<MemoryCopies>::default()),
    )
    .with_tick(TICK);
    // The first refresh is due, the second is asked for by the answer.
    open(&client).unwrap();
    assert_eq!(newest.load(Ordering::SeqCst), 2);
    assert_eq!(fake.count(TOKEN), 2);
}

#[test]
fn a_refresh_that_could_not_happen_keeps_the_login() {
    let fake =
        Fake::start(|hit| (hit.path == TOKEN).then(|| status(500, json!({ "error": "internal" }))));
    let store = MemoryStore::with(session(0));
    let client_to_fake = fake.client(&store);
    assert!(matches!(
        open(&client_to_fake),
        Err(PikPakError::Http { status: 500, .. })
    ));
    assert_eq!(fake.count(TOKEN), 4);

    let endpoints = Endpoints {
        user: dead_host(),
        ..fake.endpoints()
    };
    let client_to_nothing = client(endpoints, &store);
    assert!(matches!(
        open(&client_to_nothing),
        Err(PikPakError::Network(_))
    ));
    assert!(client_to_nothing.signed_in());
    assert_eq!(store.get().unwrap().refresh_token, "refresh-0");
}

#[test]
fn signing_in_stores_the_session_and_signing_out_removes_it() {
    let fake = Fake::start(|hit| {
        (hit.path == TOKEN && hit.body["refresh_token"] == "bad")
            .then(|| status(400, json!({ "error": "invalid_grant" })))
    });
    let store = Arc::new(MemoryStore::default());
    let client = fake.client(&store);
    assert!(!client.signed_in());
    assert_eq!(client.trade("  "), Err(PikPakError::LoginExpired));
    assert_eq!(fake.count(TOKEN), 0);
    client.sign_in(client.trade(" \"pasted-token\" ").unwrap());
    assert_eq!(fake.hits(TOKEN)[0].body["refresh_token"], "pasted-token");
    assert!(client.signed_in());
    let stored = store.get().unwrap();
    assert_eq!(stored.user_id, "user1");
    // A token that is refused leaves the login that works.
    assert_eq!(client.trade("bad"), Err(PikPakError::LoginExpired));
    assert_eq!(store.get(), Some(stored));
    client.sign_out();
    assert!(!client.signed_in());
    assert_eq!(store.get(), None);
}

#[test]
fn transient_answers_are_tried_again() {
    let fake = Fake::start(|hit| {
        (hit.path == SHARE).then(|| match hit.n {
            1 | 2 => status(503, json!({})),
            _ => ok(json!({})),
        })
    });
    open(&fake.anonymous()).unwrap();
    assert_eq!(fake.count(SHARE), 3);
}

#[test]
fn retry_after_is_respected_up_to_a_minute() {
    let fake = Fake::start(|hit| {
        (hit.path == SHARE).then(|| match hit.n {
            1 => status(429, json!({})).header("Retry-After", "12"),
            2 => ok(json!({})),
            _ => status(429, json!({})).header("Retry-After", "61"),
        })
    });
    let client = fake.anonymous();
    let start = Instant::now();
    open(&client).unwrap();
    assert!(start.elapsed() >= TICK * 12);
    assert_eq!(
        open(&client),
        Err(PikPakError::Http {
            status: 429,
            retry_after_s: Some(61),
        })
    );
    assert_eq!(fake.count(SHARE), 3);
}

#[test]
fn trouble_that_stays_is_reported_after_four_tries() {
    let fake = Fake::start(|hit| (hit.path == SHARE).then(|| status(502, json!({}))));
    assert_eq!(
        open(&fake.anonymous()),
        Err(PikPakError::Http {
            status: 502,
            retry_after_s: None,
        })
    );
    assert_eq!(fake.count(SHARE), 4);

    let nothing = Endpoints {
        api: dead_host(),
        ..fake.endpoints()
    };
    let client = client(nothing, &Arc::default());
    let error = client
        .open_share("share1", Some("secret-code"))
        .unwrap_err();
    assert!(matches!(error, PikPakError::Network(_)));
    assert!(!format!("{error} {error:?}").contains("secret-code"));
}

/// The fake's answers for one `link` call; a path left `None` is not expected.
#[derive(Clone, Default)]
struct Drive {
    own: Option<Value>,
    file_info: Value,
    stream: Option<Stream>,
    restore: Option<Value>,
}

/// What a delivery server says the file's size is, and which of its bytes it hands out.
#[derive(Clone, Copy)]
struct Stream {
    total: u64,
    served: fn(u64) -> bool,
}

fn whole(total: u64) -> Option<Stream> {
    Some(Stream {
        total,
        served: |_| true,
    })
}

impl Stream {
    fn answer(self, hit: &Hit) -> Answer {
        let range = hit.headers["range"].strip_prefix("bytes=").unwrap();
        let (first, last) = range.split_once('-').unwrap();
        let first: u64 = first.parse().unwrap();
        if first < self.total && (self.served)(first) {
            status(206, json!("x")).header(
                "Content-Range",
                format!("bytes {first}-{last}/{}", self.total),
            )
        } else {
            status(416, json!("")).header("Content-Range", format!("bytes */{}", self.total))
        }
    }
}

impl Drive {
    fn start(self) -> Fake {
        Fake::start(move |hit| match hit.path.as_str() {
            OWN => self.own.clone().map(ok),
            FILE_INFO => {
                let info = self.file_info.to_string().replace("BASE", &hit.base);
                Some(ok(serde_json::from_str(&info).unwrap()))
            }
            MEDIA => self.stream.map(|stream| stream.answer(hit)),
            RESTORE => self.restore.clone().map(ok),
            _ => None,
        })
    }
}

fn stream() -> Value {
    json!({ "file_info": {
        "web_content_link": "",
        "medias": [{ "link": { "url": "BASE/media/stream?sig=s" } }],
    } })
}

fn own_file(url: &str) -> Value {
    json!({ "id": "own1", "trashed": false, "web_content_link": url })
}

fn restored() -> Value {
    json!({
        "restore_status": "RESTORE_COMPLETE",
        "params": { "trace_file_ids": "{\"file1\":\"own1\"}" },
    })
}

fn link(client: &PikPakClient, item: &PikPakItem) -> Result<DownloadLink, PikPakError> {
    if client.signed_in() {
        client.remember_copy(item);
    }
    client.link(item, &CancelToken::new())
}

#[test]
fn the_earlier_copy_in_the_drive_comes_first() {
    let fake = Drive {
        own: Some(json!({ "links": { "application/octet-stream": {
            "url": "https://dl.example/own?sig=s",
            "expire": "2030-01-02T03:04:05+00:00",
        } } })),
        ..Drive::default()
    }
    .start();
    let item = PikPakItem {
        own_file_id: Some("own1".to_owned()),
        ..item()
    };
    let got = link(&fake.signed_in(), &item).unwrap();
    assert_eq!(got.url, "https://dl.example/own?sig=s");
    assert_eq!(got.own_file_id.as_deref(), Some("own1"));
    assert_eq!(got.expires_at, Some(1_893_553_445));
    assert_eq!(fake.count(FILE_INFO), 0);
    let request = &fake.hits(OWN)[0];
    assert_eq!(request.query["usage"], "FETCH");
    assert_eq!(request.query["_magic"], "2021");
}

#[test]
fn a_copy_that_is_gone_or_trashed_leads_back_to_the_share() {
    let share = json!({ "file_info": {
        "web_content_link": "BASE/media/stream?Expires=1900000000&sig=s",
    } });
    let item = PikPakItem {
        own_file_id: Some("own1".to_owned()),
        ..item()
    };
    let gone = Fake::start({
        let share = share.clone();
        move |hit| match hit.path.as_str() {
            OWN => Some(status(
                404,
                json!({ "error_code": 5, "error": "file_not_found" }),
            )),
            FILE_INFO => {
                let info = share.to_string().replace("BASE", &hit.base);
                Some(ok(serde_json::from_str(&info).unwrap()))
            }
            MEDIA => whole(1000).map(|stream| stream.answer(hit)),
            _ => None,
        }
    });
    let trashed = Drive {
        own: Some(json!({ "trashed": true, "web_content_link": "https://dl.example/t" })),
        file_info: share,
        stream: whole(1000),
        ..Drive::default()
    }
    .start();
    for fake in [gone, trashed] {
        let got = link(&fake.signed_in(), &item).unwrap();
        assert!(got.url.contains("/media/stream?"), "{}", got.url);
        assert_eq!(got.own_file_id, None);
        assert_eq!(got.expires_at, Some(1_900_000_000));
    }
}

#[test]
fn the_shares_own_link_serves_without_a_login() {
    let fake = Drive {
        file_info: json!({ "web_content_link": "BASE/media/stream?e=1900000001" }),
        stream: whole(1000),
        ..Drive::default()
    }
    .start();
    let got = link(&fake.anonymous(), &item()).unwrap();
    assert_eq!(got.expires_at, Some(1_900_000_001));
    let request = &fake.hits(FILE_INFO)[0];
    assert_eq!(request.query["share_id"], "share1");
    assert_eq!(request.query["file_id"], "file1");
    assert!(!request.query.contains_key("pass_code_token"));
}

#[test]
fn a_stream_of_the_full_size_is_the_file() {
    let fake = Drive {
        file_info: stream(),
        stream: whole(1000),
        ..Drive::default()
    }
    .start();
    let got = link(&fake.anonymous(), &item()).unwrap();
    assert_eq!(got.url, format!("{}/media/stream?sig=s", fake.base));
    let probe = &fake.hits(MEDIA)[0];
    assert_eq!(probe.headers["range"], "bytes=750-750");
    assert_eq!(fake.hits(MEDIA)[1].headers["range"], "bytes=999-999");
    assert_eq!(probe.headers["referer"], "https://mypikpak.com/");
    assert!(probe.headers["user-agent"].contains("Mozilla"));
    assert!(!probe.headers.contains_key("authorization"));
}

#[test]
fn a_shortened_preview_needs_a_login() {
    let fake = Drive {
        file_info: stream(),
        stream: whole(400),
        ..Drive::default()
    }
    .start();
    assert_eq!(
        link(&fake.anonymous(), &item()),
        Err(PikPakError::LoginRequired {
            preview_bytes: Some(400),
        })
    );
    assert_eq!(fake.count(RESTORE), 0);
    // Without a known size there is nothing to compare the stream with.
    let unsized_item = PikPakItem { size: 0, ..item() };
    assert_eq!(
        link(&fake.anonymous(), &unsized_item),
        Err(PikPakError::LoginRequired {
            preview_bytes: None,
        })
    );
    assert_eq!(fake.count(MEDIA), 1);
}

/// PikPak's delivery servers name the full size even for a link that ends in the middle:
/// what lies past its end is refused with 416, for some files all but the last bytes.
#[test]
fn a_share_link_that_ends_in_the_middle_is_not_the_file() {
    let ends: [fn(u64) -> bool; 2] = [|at| at < 550, |at| !(550..990).contains(&at)];
    let direct = json!({ "file_info": { "web_content_link": "BASE/media/stream?sig=s" } });
    for (served, file_info) in ends
        .into_iter()
        .flat_map(|end| [stream(), direct.clone()].map(|file_info| (end, file_info)))
    {
        let fake = Drive {
            own: Some(own_file("https://dl.example/own")),
            file_info,
            stream: Some(Stream {
                total: 1000,
                served,
            }),
            restore: Some(restored()),
        }
        .start();
        assert_eq!(
            link(&fake.anonymous(), &item()),
            Err(PikPakError::LoginRequired {
                preview_bytes: None,
            })
        );
        assert_eq!(fake.count(RESTORE), 0);

        let before = unix_now();
        let got = link(&fake.signed_in(), &item()).unwrap();
        assert_eq!(got.url, "https://dl.example/own");
        assert_eq!(got.own_file_id.as_deref(), Some("own1"));
        assert!(got.own_copied_at.is_some_and(|at| at >= before));
    }
}

#[test]
fn a_share_known_to_end_in_the_middle_is_not_asked_for_a_link() {
    let fake = Drive {
        own: Some(own_file("https://dl.example/own")),
        file_info: stream(),
        stream: whole(1000),
        restore: Some(restored()),
    }
    .start();
    let item = PikPakItem {
        share_is_short: true,
        ..item()
    };
    assert_eq!(
        link(&fake.anonymous(), &item),
        Err(PikPakError::LoginRequired {
            preview_bytes: None,
        })
    );
    assert_eq!(
        link(&fake.signed_in(), &item).unwrap().url,
        "https://dl.example/own"
    );
    assert_eq!(fake.count(MEDIA), 0);
}

#[test]
fn a_file_without_any_link_needs_a_login() {
    let fake = Drive {
        file_info: json!({ "file_info": { "web_content_link": "" } }),
        ..Drive::default()
    }
    .start();
    assert_eq!(
        link(&fake.anonymous(), &item()),
        Err(PikPakError::LoginRequired {
            preview_bytes: None,
        })
    );
}

#[test]
fn signed_in_a_preview_is_replaced_by_a_copy_in_the_drive() {
    let fake = Drive {
        own: Some(own_file("https://dl.example/own")),
        file_info: stream(),
        stream: whole(400),
        restore: Some(restored()),
    }
    .start();
    let got = link(&fake.signed_in(), &item()).unwrap();
    assert_eq!(got.url, "https://dl.example/own");
    assert_eq!(got.own_file_id.as_deref(), Some("own1"));
    assert_eq!(got.expires_at, None);
    let restore = &fake.hits(RESTORE)[0];
    assert_eq!(restore.method, "POST");
    assert_eq!(restore.body["file_ids"], json!(["file1"]));
    assert_eq!(restore.body["ancestor_ids"], json!(["folder1"]));
    assert_eq!(restore.body["params"]["trace_file_ids"], "file1");
}

#[test]
fn a_copy_made_as_a_task_is_waited_for() {
    let fake = Fake::start(|hit| match hit.path.as_str() {
        FILE_INFO => Some(ok(json!({}))),
        RESTORE => Some(ok(json!({ "restore_task_id": "task1" }))),
        TASK => Some(ok(match hit.n {
            1 => json!({ "phase": "PHASE_TYPE_RUNNING" }),
            _ => json!({
                "phase": "PHASE_TYPE_COMPLETE",
                "params": { "trace_file_ids": "{\"file1\":\"own1\"}" },
            }),
        })),
        OWN => Some(ok(own_file("https://dl.example/own"))),
        _ => None,
    });
    let got = link(&fake.signed_in(), &item()).unwrap();
    assert_eq!(got.own_file_id.as_deref(), Some("own1"));
    assert_eq!(fake.count(TASK), 2);
}

#[test]
fn a_copy_already_made_is_not_made_again() {
    let fake = Fake::start(|hit| match hit.path.as_str() {
        FILE_INFO => Some(ok(json!({}))),
        RESTORE => Some(ok(restored())),
        OWN => Some(match hit.n {
            1..=4 => status(500, json!({})),
            _ => ok(own_file("https://dl.example/own")),
        }),
        _ => None,
    });
    let client = fake.signed_in();
    assert!(matches!(
        link(&client, &item()),
        Err(PikPakError::Http { status: 500, .. })
    ));
    assert!(link(&client, &item()).is_ok());
    assert_eq!(fake.count(RESTORE), 1);
}

fn restore_answering(restore: fn() -> Answer, task: Value) -> Fake {
    Fake::start(move |hit| match hit.path.as_str() {
        FILE_INFO => Some(ok(json!({}))),
        RESTORE => Some(restore()),
        TASK => Some(ok(task.clone())),
        _ => None,
    })
}

fn as_task() -> Answer {
    ok(json!({ "restore_task_id": "task1" }))
}

#[test]
fn a_full_drive_and_a_spent_daily_limit_are_named() {
    let full = restore_answering(
        || {
            status(
                400,
                json!({ "error_code": 8, "error": "file_space_not_enough" }),
            )
        },
        Value::Null,
    );
    assert_eq!(
        link(&full.signed_in(), &item()),
        Err(PikPakError::DriveFull)
    );

    let full_later = restore_answering(
        as_task,
        json!({ "phase": "PHASE_TYPE_ERROR", "message": "file_space_not_enough" }),
    );
    assert_eq!(
        link(&full_later.signed_in(), &item()),
        Err(PikPakError::DriveFull)
    );

    let spent = restore_answering(
        || {
            status(
                429,
                json!({
                    "error_code": 11,
                    "error": "task_daily_create_limit",
                    "error_description": "Try again tomorrow",
                }),
            )
        },
        Value::Null,
    );
    assert_eq!(
        link(&spent.signed_in(), &item()),
        Err(PikPakError::DailyLimit("Try again tomorrow".to_owned()))
    );
    assert_eq!(spent.count(RESTORE), 1);
}

#[test]
fn a_copy_that_never_finishes_is_given_up() {
    let fake = restore_answering(as_task, json!({ "phase": "PHASE_TYPE_RUNNING" }));
    let result = link(&fake.signed_in(), &item());
    assert!(
        matches!(&result, Err(PikPakError::Api { error, .. }) if error == "restore_timeout"),
        "{result:?}"
    );
    assert!(fake.count(TASK) > 1);
}

#[test]
fn a_file_no_longer_in_the_share_is_gone() {
    let fake = Fake::start(|hit| {
        (hit.path == FILE_INFO)
            .then(|| status(404, json!({ "error_code": 5, "error": "file_not_found" })))
    });
    assert_eq!(link(&fake.anonymous(), &item()), Err(PikPakError::FileGone));
}

#[test]
fn an_items_password_opens_the_share_for_its_link() {
    let fake = Fake::start(|hit| match hit.path.as_str() {
        SHARE => Some(ok(json!({ "pass_code_token": "share-token" }))),
        FILE_INFO => Some(ok(
            json!({ "web_content_link": format!("{}/media/stream", hit.base) }),
        )),
        MEDIA => whole(1000).map(|stream| stream.answer(hit)),
        _ => None,
    });
    let item = PikPakItem {
        pass_code: Some("secret-code".to_owned()),
        ..item()
    };
    link(&fake.anonymous(), &item).unwrap();
    assert_eq!(fake.hits(SHARE)[0].query["pass_code"], "secret-code");
    assert_eq!(
        fake.hits(FILE_INFO)[0].query["pass_code_token"],
        "share-token"
    );
}

#[test]
fn a_listing_stops_when_canceled() {
    let fake = Fake::start(tree);
    let client = fake.anonymous();
    let access = access();
    let cancel = CancelToken::new();
    let result = list_tree(&client, &access, &Start::default(), &cancel, &mut |_| {
        cancel.cancel()
    });
    assert_eq!(result, Err(PikPakError::Canceled));
    assert_eq!(fake.count(DETAIL), 1);
}

#[test]
fn canceling_ends_a_wait_before_the_next_try() {
    let cancel = CancelToken::new();
    let fake = Fake::start({
        let cancel = cancel.clone();
        move |hit| {
            (hit.path == DETAIL).then(|| {
                cancel.cancel();
                status(503, json!({})).header("Retry-After", "60")
            })
        }
    });
    let client = fake.anonymous().with_tick(Duration::from_secs(1));
    let access = access();
    let start = Instant::now();
    let result = list_tree(&client, &access, &Start::default(), &cancel, &mut |_| {});
    assert_eq!(result, Err(PikPakError::Canceled));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(fake.count(DETAIL), 1);
}

#[test]
fn canceling_ends_the_wait_for_a_copy() {
    let cancel = CancelToken::new();
    let fake = Fake::start({
        let cancel = cancel.clone();
        move |hit| match hit.path.as_str() {
            FILE_INFO => Some(ok(json!({}))),
            RESTORE => Some(as_task()),
            TASK => {
                cancel.cancel();
                Some(ok(json!({ "phase": "PHASE_TYPE_RUNNING" })))
            }
            _ => None,
        }
    });
    let result = fake.signed_in().link(&item(), &cancel);
    assert_eq!(result, Err(PikPakError::Canceled));
    assert_eq!(fake.count(TASK), 1);
}

#[test]
fn no_secret_appears_in_debug_or_error_text() {
    let session = Session {
        access_token: "SECRET-access".to_owned(),
        refresh_token: "SECRET-refresh".to_owned(),
        user_id: "user1".to_owned(),
        expires_at: unix_now() + 3600,
    };
    let access = ShareAccess {
        share_id: "share1".to_owned(),
        title: None,
        pass_code_token: "SECRET-share-token".to_owned(),
        root: FolderPage::default(),
    };
    let link = DownloadLink {
        url: "https://SECRET-user@dl.example/file?sig=SECRET-sig#SECRET-part".to_owned(),
        own_file_id: None,
        own_copied_at: None,
        expires_at: None,
    };
    let shown = format!("{session:?} {access:?} {link:?}");
    assert!(!shown.contains("SECRET"), "{shown}");
    assert!(shown.contains("https://dl.example/file?..."), "{shown}");

    // A server that repeats what it was sent, in every field it can.
    let fake = Fake::start(|hit| {
        let echo = format!(
            "{} {} {} see https://dl.example/x?sig=SECRET-sig",
            hit.headers.get("authorization").map_or("", String::as_str),
            hit.headers
                .get("x-captcha-token")
                .map_or("", String::as_str),
            hit.query.get("pass_code_token").map_or("", String::as_str),
        );
        match hit.path.as_str() {
            CAPTCHA => Some(ok(json!({ "captcha_token": "SECRET-captcha" }))),
            DETAIL => Some(status(
                400,
                json!({ "error_code": 3, "error": "bad", "error_description": echo }),
            )),
            TOKEN => Some(status(
                400,
                json!({
                    "error": "other",
                    "error_description": hit.body["refresh_token"],
                }),
            )),
            _ => None,
        }
    });
    let store = MemoryStore::with(session);
    let client = fake.client(&store);
    let error = client.list_page(&access, "", "").unwrap_err();
    let refused = client.trade("SECRET-pasted").unwrap_err();
    let shown = format!("{error} {error:?} {refused} {refused:?}");
    assert!(shown.contains("https://dl.example/x"), "{shown}");
    assert!(!shown.contains("SECRET"), "{shown}");
}
