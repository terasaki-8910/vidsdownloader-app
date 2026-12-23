//! The client against a `tiny_http` fake of both PikPak hosts.

use std::collections::HashMap;
use std::net::TcpListener;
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
const TRASH: &str = "/api/drive/v1/files:batchTrash";
const DELETE: &str = "/api/drive/v1/files:batchDelete";
const MEDIA: &str = "/media/stream";

#[derive(Clone)]
struct Hit {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Value,
    /// 1 for the first request to this path.
    n: usize,
    base: String,
}

struct Answer {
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

fn status(status: u16, body: Value) -> Answer {
    Answer {
        status,
        body: body.to_string(),
        headers: Vec::new(),
    }
}

fn ok(body: Value) -> Answer {
    status(200, body)
}

struct Fake {
    base: String,
    hits: Arc<Mutex<Vec<Hit>>>,
    server: Arc<Server>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    /// `handler` answers a request; `None` leaves it to the usual captcha and token answers.
    fn start(mut handler: impl FnMut(&Hit) -> Option<Answer> + Send + 'static) -> Self {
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

    fn count(&self, path: &str) -> usize {
        self.hits(path).len()
    }

    fn endpoints(&self) -> Endpoints {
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
    PikPakClient::new(endpoints, "device-1".to_owned(), store).with_tick(TICK)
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
struct MemoryStore(Mutex<Option<Session>>);

impl MemoryStore {
    fn with(session: Session) -> Arc<Self> {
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

fn session(lifetime: i64) -> Session {
    Session {
        access_token: "access-0".to_owned(),
        refresh_token: "refresh-0".to_owned(),
        user_id: "user1".to_owned(),
        expires_at: unix_now() + lifetime,
    }
}

fn item() -> PikPakItem {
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
    let access = ShareAccess {
        share_id: "share1".to_owned(),
        title: None,
        pass_code_token: String::new(),
    };
    let mut batches = Vec::new();
    list_tree(&client, &access, &CancelToken::new(), &mut |batch| {
        batches.push(batch);
    })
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

#[test]
fn a_listing_that_repeats_its_pages_ends() {
    let fake = Fake::start(|hit| {
        (hit.path == DETAIL).then(|| ok(json!({ "files": [], "next_page_token": "again" })))
    });
    let client = fake.anonymous();
    let access = ShareAccess {
        share_id: "share1".to_owned(),
        title: None,
        pass_code_token: String::new(),
    };
    let result = list_tree(&client, &access, &CancelToken::new(), &mut |_| {});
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
    assert_eq!(client.sign_in("  "), Err(PikPakError::LoginExpired));
    assert_eq!(fake.count(TOKEN), 0);
    client.sign_in(" \"pasted-token\" ").unwrap();
    assert_eq!(fake.hits(TOKEN)[0].body["refresh_token"], "pasted-token");
    assert!(client.signed_in());
    let stored = store.get().unwrap();
    assert_eq!(stored.user_id, "user1");
    // A token that is refused leaves the login that works.
    assert_eq!(client.sign_in("bad"), Err(PikPakError::LoginExpired));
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
        TRASH => Some(ok(json!({}))),
        _ => None,
    });
    let client = fake.signed_in();
    assert!(matches!(
        link(&client, &item()),
        Err(PikPakError::Http { status: 500, .. })
    ));
    assert!(link(&client, &item()).is_ok());
    assert_eq!(fake.count(RESTORE), 1);

    client.discard_own_copy(&copied(None), false).unwrap();
    let trash = &fake.hits(TRASH)[0];
    assert_eq!(trash.method, "POST");
    assert_eq!(trash.body, json!({ "ids": ["own1"] }));
    // The trashed copy is forgotten.
    link(&client, &item()).unwrap();
    assert_eq!(fake.count(RESTORE), 2);
}

/// An item whose copy in the drive the app made at this time.
fn copied(at: Option<i64>) -> PikPakItem {
    PikPakItem {
        own_file_id: Some("own1".to_owned()),
        own_copied_at: at,
        ..item()
    }
}

#[test]
fn only_a_copy_the_app_made_is_deleted_for_good() {
    const MADE: i64 = 1_893_553_445;
    let drive = |file: Value| {
        Fake::start(move |hit| match hit.path.as_str() {
            OWN => Some(ok(file.clone())),
            TRASH | DELETE => Some(ok(json!({}))),
            _ => None,
        })
    };
    let made = drive(json!({ "created_time": "2030-01-02T12:04:03.123+09:00" }));
    let client = made.signed_in();
    client.discard_own_copy(&copied(Some(MADE)), true).unwrap();
    assert_eq!(made.hits(DELETE)[0].body, json!({ "ids": ["own1"] }));
    assert_eq!(made.count(TRASH), 0);
    // Without the time of the copy, or the file's own, the trash keeps it recoverable.
    client.discard_own_copy(&copied(None), true).unwrap();
    assert_eq!((made.count(DELETE), made.count(TRASH)), (1, 1));
    let undated = drive(json!({}));
    let client = undated.signed_in();
    client.discard_own_copy(&copied(Some(MADE)), true).unwrap();
    assert_eq!((undated.count(DELETE), undated.count(TRASH)), (0, 1));

    // Older than the copy: the user's own file, which is left alone.
    let older = drive(json!({ "created_time": "2030-01-01T03:04:05Z" }));
    let result = older
        .signed_in()
        .discard_own_copy(&copied(Some(MADE)), true);
    assert!(
        matches!(result, Err(PikPakError::BadAnswer(_))),
        "{result:?}"
    );
    assert_eq!((older.count(DELETE), older.count(TRASH)), (0, 0));
}

#[test]
fn trashing_needs_a_login() {
    let fake = Fake::start(|_| None);
    assert_eq!(
        fake.anonymous().discard_own_copy(&copied(None), false),
        Err(PikPakError::LoginRequired {
            preview_bytes: None,
        })
    );
    assert_eq!(fake.count(TRASH), 0);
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
    let access = ShareAccess {
        share_id: "share1".to_owned(),
        title: None,
        pass_code_token: String::new(),
    };
    let cancel = CancelToken::new();
    let result = list_tree(&client, &access, &cancel, &mut |_| cancel.cancel());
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
    let access = ShareAccess {
        share_id: "share1".to_owned(),
        title: None,
        pass_code_token: String::new(),
    };
    let start = Instant::now();
    let result = list_tree(&client, &access, &cancel, &mut |_| {});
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
    let refused = client.sign_in("SECRET-pasted").unwrap_err();
    let shown = format!("{error} {error:?} {refused} {refused:?}");
    assert!(shown.contains("https://dl.example/x"), "{shown}");
    assert!(!shown.contains("SECRET"), "{shown}");
}
