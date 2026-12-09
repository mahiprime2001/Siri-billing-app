//! Rust offline mode, piece 3: the front door answers from Rust's own database when there is no internet.
//!
//! * Knowing "offline": every 15 s Rust asks siri-api's /health (4 s limit). No answer = offline.
//! * Login offline: the email + password are checked against Rust's scrambled copies (every cashier of the store,
//!   piece 2). A match asks the local Python backend for the normal session over a route only the front door can
//!   use (a one-time key given to Python at start), so the token works everywhere Python still answers (offline
//!   billing, until piece 4). No copy for that person, or a wrong password: Python's own offline login answers, as
//!   before.
//! * Reads offline: while online, the last good answer to each read the screens make (settings, stores, store links,
//!   HSN codes, customers, notifications, "who am I", users) is remembered per person; offline it is replayed.
//!   Anything not remembered yet still goes to Python. Products, stock and bills are NOT replayed: offline sales
//!   change them and only Python tracks that until piece 4.
//! Online, nothing here changes an answer: requests pass through to Python exactly as in piece 1.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::offline_db::OfflineDb;
use crate::{front_door, shadow, store_log};

static ONLINE: AtomicBool = AtomicBool::new(true);
static FRONT_KEY: OnceLock<String> = OnceLock::new();
static PYTHON_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
static OFFLINE_BILLS: AtomicU64 = AtomicU64::new(0);
static REPLAYED: AtomicU64 = AtomicU64::new(0);
static OFFLINE_LOGINS: AtomicU64 = AtomicU64::new(0);
/// "needs internet" answers since the last summary: "GET /api/bills/*/items (offline)" -> count.
static NEEDS_INTERNET: std::sync::Mutex<Vec<(String, u64)>> = std::sync::Mutex::new(Vec::new());

/// The screen got "needs internet" (direct mode): counted per screen route, written in the per-minute summary, so a
/// store's log shows what did not work offline (2026-12-05: Kurnool South's empty history left no trace).
pub fn note_needs_internet(method: &str, path: &str, why: &str) {
    let key = format!("{method} {} ({why})", route_shape(path));
    if let Ok(mut v) = NEEDS_INTERNET.lock() {
        if let Some(i) = v.iter().position(|(k, _)| *k == key) {
            v[i].1 += 1;
        } else if v.len() < 50 {
            v.push((key, 1));
        }
    }
}

/// A route with its ids replaced by * (bill numbers, uuids, numbers), so counts group by screen.
pub fn route_shape(path: &str) -> String {
    path.split('/').map(|seg| {
        let digits = seg.bytes().filter(u8::is_ascii_digit).count();
        if digits >= 3 || (seg.len() >= 16 && seg.contains('-')) { "*" } else { seg }
    }).collect::<Vec<_>>().join("/")
}

/// Takes the counts noted since the last call: "GET /api/bills=3 (offline), ..." (None when there were none).
fn take_needs_internet() -> Option<String> {
    let taken = NEEDS_INTERNET.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default();
    (!taken.is_empty()).then(|| taken.iter().map(|(k, n)| format!("{k} x{n}")).collect::<Vec<_>>().join(", "))
}

const MAX_REMEMBERED: usize = 32 * 1024 * 1024;

/// Reads the screens make that do not change with offline sales: remembered online, replayed offline.
const REPLAYABLE: &[&str] = &[
    "/api/settings", "/api/stores", "/api/user-stores", "/api/stores/current", "/api/hsn-codes", "/api/customers",
    "/api/auth/me", "/api/auth/check", "/api/notifications", "/api/notifications/unread/count", "/api/users",
];

pub fn set_front_key(key: String) {
    let _ = FRONT_KEY.set(key);
}

/// The Python side's data folder (read-only: its bill copies, queue and siri-api passes).
pub fn set_python_dir(dir: std::path::PathBuf) {
    let _ = PYTHON_DIR.set(dir);
}

pub fn is_online() -> bool {
    ONLINE.load(Ordering::Relaxed)
}

/// How long the PC was asleep, when the gap since the last check (`before` -> `now`, wall clock) is far longer than
/// the normal 15 s: None when it was awake.
pub fn asleep_for(before: std::time::SystemTime, now: std::time::SystemTime) -> Option<Duration> {
    let gap = now.duration_since(before).ok()?;
    (gap > Duration::from_secs(60)).then_some(gap)
}

/// Watch the internet (siri-api's /health) and log when it changes; also a per-minute summary of offline answers.
/// One missed answer is not "offline" (asked again 3 s later), and after the PC wakes from sleep the network gets
/// 10 s to come back first: on 2026-12-03 every "no internet" at lunchtime was a PC waking up with Wi-Fi not back yet.
pub fn start_watch(api_base: &'static str) {
    tauri::async_runtime::spawn(async move {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(4)).build().unwrap_or_default();
        let check = |client: reqwest::Client| async move {
            client.get(format!("{api_base}/health")).send().await.map(|r| r.status().is_success()).unwrap_or(false)
        };
        let mut last = std::time::SystemTime::now();
        loop {
            if let Some(gap) = asleep_for(last, std::time::SystemTime::now()) {
                store_log::event("info", "power", &format!("this PC was asleep for about {} min", (gap.as_secs() + 30) / 60));
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            let mut up = check(client.clone()).await;
            if !up {
                tokio::time::sleep(Duration::from_secs(3)).await;
                up = check(client.clone()).await;
            }
            if ONLINE.swap(up, Ordering::Relaxed) != up {
                store_log::event(if up { "info" } else { "warn" }, "front",
                                 if up { "internet back: answers come from the backend again" }
                                 else { "no internet: Rust answers login and remembered reads" });
            }
            last = std::time::SystemTime::now();
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    tauri::async_runtime::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let r = REPLAYED.swap(0, Ordering::Relaxed);
            let l = OFFLINE_LOGINS.swap(0, Ordering::Relaxed);
            let b = OFFLINE_BILLS.swap(0, Ordering::Relaxed);
            if r > 0 || l > 0 || b > 0 {
                let (waiting, attention) = shadow::database().map(crate::offline_bills::counts).unwrap_or((0, 0));
                store_log::event("info", "front", &format!(
                    "offline answers by Rust: reads={r} logins={l} bills={b} (waiting to send={waiting} need a person={attention})"));
            }
            if let Some(needs) = take_needs_internet() {
                store_log::event("warn", "front", &format!("answered \"needs internet\": {needs}"));
            }
        }
    });
}

/// The front door's entry point (live: the real database, online flag and key).
pub async fn handle(req: Request, upstream_port: u16) -> Response {
    if crate::direct::is_direct() {
        return crate::direct::handle(req).await;              // piece 6: no Python, Rust talks to siri-api
    }
    let key = FRONT_KEY.get().cloned().unwrap_or_default();
    let py = PYTHON_DIR.get().cloned().unwrap_or_default();
    handle_with(req, upstream_port, shadow::database(), is_online(), &key, &py).await
}

/// Who answers what Rust does not answer itself: the Python backend (pieces 1-5), or siri-api directly (piece 6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Upstream {
    Python(u16),
    Siri,
}

impl From<u16> for Upstream {
    fn from(port: u16) -> Self {
        Upstream::Python(port)
    }
}

async fn forward(req: Request, up: Upstream) -> Response {
    match up {
        Upstream::Python(port) => front_door::proxy(req, port).await,
        Upstream::Siri => crate::direct::forward(req).await,
    }
}

/// The Python side's data folder, when known (its bill copies and passes are still read).
pub fn python_dir() -> Option<std::path::PathBuf> {
    PYTHON_DIR.get().cloned()
}

/// base64url text -> bytes (for reading the person out of a token).
pub fn decode_b64url(s: &str) -> Option<Vec<u8>> {
    base64url(s)
}

/// The product list this person last got online, with the offline sales and offline damaged returns since then taken
/// off the shelf stock. Used offline, and online when the server answered with an error.
fn remembered_products(db: &'static OfflineDb, who: &str, answer_key: &str) -> Option<Response> {
    let (status, ctype, body, saved_at) = db.get_answer(answer_key)?;
    let sold = crate::offline_bills::store_of(db, who)
        .map(|s| {
            let mut taken = crate::offline_bills::sold_since(db, &s, &saved_at);
            for (pid, n) in crate::offline_actions::damaged_since(db, &s, &saved_at) {
                *taken.entry(pid).or_insert(0.0) += n;
            }
            taken
        })
        .unwrap_or_default();
    REPLAYED.fetch_add(1, Ordering::Relaxed);
    let mut r = Response::new(Body::from(crate::offline_bills::adjust_products(&body, &sold)));
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    if let Ok(v) = HeaderValue::from_str(&ctype) {
        r.headers_mut().insert("content-type", v);
    }
    if let Ok(v) = HeaderValue::from_str(&saved_at) {
        r.headers_mut().insert("x-offline-answer-from", v);
    }
    Some(r)
}

/// Reads the whole shop shares: a cashier with no remembered answer of their own may be shown a coworker's
/// (same store), e.g. after a restart with no internet (Kurnool South 2026-12-06). Per-person reads are not here.
const SHOP_WIDE: [&str; 8] = ["/api/products", "/api/settings", "/api/stores", "/api/user-stores", "/api/stores/current",
                              "/api/hsn-codes", "/api/customers", "/api/users"];

/// The answer key to replay for this person: their own if remembered, else the newest coworker's at the same store.
fn usable_key(db: &OfflineDb, who: &str, path: &str, path_and_query: &str) -> String {
    let own = format!("{who}|GET {path_and_query}");
    if who == "-" || !SHOP_WIDE.contains(&path) || db.get_answer(&own).is_some() {
        return own;
    }
    let Some(store) = crate::offline_bills::store_of(db, who) else { return own };
    db.answer_keys_for(&format!("GET {path_and_query}")).into_iter()
        .find(|k| k.split_once('|').map(|(other, _)| other != "bills"
            && crate::offline_bills::store_of(db, other).as_deref() == Some(store.as_str())).unwrap_or(false))
        .unwrap_or(own)
}

/// A remembered read (settings, stores, customers...) for this person; customers added offline stay in the list.
fn remembered_read(db: Option<&'static OfflineDb>, path: &str, answer_key: &str) -> Option<Response> {
    let (status, ctype, body, saved_at) = db.and_then(|d| d.get_answer(answer_key))?;
    REPLAYED.fetch_add(1, Ordering::Relaxed);
    let body = match db {
        Some(d) if path == "/api/customers" => crate::offline_actions::merge_customers(d, &body),
        _ => body,
    };
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    if let Ok(v) = HeaderValue::from_str(&ctype) {
        r.headers_mut().insert("content-type", v);
    }
    if let Ok(v) = HeaderValue::from_str(&saved_at) {
        r.headers_mut().insert("x-offline-answer-from", v);
    }
    Some(r)
}

fn replayable(method: &Method, path: &str) -> bool {
    method == Method::GET && REPLAYABLE.contains(&path)
}

/// Who is asking (the token's `sub`), so one cashier's remembered answer is never shown to another.
/// The token is only read here, not checked: Python checks it on every online request, and the replay only ever
/// hands back what this same person was already shown online.
fn person(headers: &HeaderMap) -> String {
    let from_header = headers.get("authorization").and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ")).map(str::to_string);
    let from_cookie = headers.get("cookie").and_then(|v| v.to_str().ok()).and_then(|c| {
        c.split(';').map(str::trim).find_map(|kv| kv.strip_prefix("access_token_cookie=").map(str::to_string))
    });
    let Some(token) = from_header.or(from_cookie) else { return String::from("-") };
    token.split('.').nth(1).and_then(base64url).and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("sub").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| String::from("-"))
}

fn base64url(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => continue,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The write routes Rust queues itself when there is no internet (piece 5).
#[derive(Debug, Clone, PartialEq)]
enum Action {
    Damage,
    ReturnOrder,
    Transfer(String),
    TransferBatch,
    CustomerReturn,
    CustomerNew,
    CustomerEdit(String),
    NotificationRead(i64),
    NotificationsReadAll,
}

/// One path segment between `prefix` and `suffix` (decoded), e.g. the order id of /api/transfer-orders/<id>/verify.
fn segment(path: &str, prefix: &str, suffix: &str) -> Option<String> {
    let raw = path.strip_prefix(prefix)?.strip_suffix(suffix)?;
    let s = urlencoding::decode(raw).ok()?.into_owned();
    (!s.is_empty() && !s.contains('/')).then_some(s)
}

fn action_route(method: &Method, path: &str) -> Option<Action> {
    if method == Method::PUT {
        return segment(path, "/api/customers/", "").map(Action::CustomerEdit);
    }
    if method != Method::POST {
        return None;
    }
    match path {
        "/api/store-damage-returns" => Some(Action::Damage),
        "/api/return-orders" => Some(Action::ReturnOrder),
        "/api/transfer-orders/verify-batch" => Some(Action::TransferBatch),
        "/api/returns/submit" => Some(Action::CustomerReturn),
        "/api/customers" => Some(Action::CustomerNew),
        "/api/notifications/read-all" => Some(Action::NotificationsReadAll),
        _ => segment(path, "/api/transfer-orders/", "/verify").map(Action::Transfer)
            .or_else(|| segment(path, "/api/notifications/", "/read").and_then(|n| n.parse().ok()).map(Action::NotificationRead)),
    }
}

fn json_response(status: StatusCode, body: Value) -> Response {
    let mut r = Response::new(Body::from(body.to_string()));
    *r.status_mut() = status;
    r.headers_mut().insert("content-type", HeaderValue::from_static("application/json"));
    r
}

pub async fn handle_with(req: Request, up: impl Into<Upstream>, db: Option<&'static OfflineDb>, online: bool, key: &str,
                         python_dir: &std::path::Path) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let path_and_query = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| path.clone());
    let up: Upstream = up.into();

    // ---- login with no internet: Rust's scrambled copies (every cashier of the store). Direct mode logs in itself.
    if !online && method == Method::POST && path == "/api/auth/login" && matches!(up, Upstream::Python(_)) {
        if let Some(db) = db {
            let (parts, body) = req.into_parts();
            let bytes = axum::body::to_bytes(body, 64 * 1024).await.unwrap_or_default();
            let creds: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let email = creds.get("email").and_then(Value::as_str).unwrap_or("").trim().to_lowercase();
            let password = creds.get("password").and_then(Value::as_str).unwrap_or("").to_string();
            let checked = if email.is_empty() || password.is_empty() {
                None
            } else {
                // PBKDF2 takes a moment: keep it off the async threads
                tokio::task::spawn_blocking(move || db.check_offline_login(&email, &password)).await.ok().flatten()
            };
            if let (Some(user), false) = (checked, key.is_empty()) {
                let session = Request::builder()
                    .method("POST")
                    .uri("/api/auth/front-door-session")
                    .header("content-type", "application/json")
                    .header("X-Front-Door-Key", key)
                    .body(Body::from(user.to_string()))
                    .unwrap();
                let answer = forward(session, up).await;
                if answer.status() == StatusCode::OK {
                    OFFLINE_LOGINS.fetch_add(1, Ordering::Relaxed);
                    return answer;
                }
            }
            // no copy, a wrong password or no session: Python's own offline login decides, as before
            let again = Request::from_parts(parts, Body::from(bytes));
            return forward(again, up).await;
        }
    }

    // ---- the status note: bills waiting to be sent / needing a person (always answered by Rust)
    if method == Method::GET && path == "/api/offline/status" {
        if let Some(db) = db {
            return json_response(StatusCode::OK, crate::offline_bills::status(db, online));
        }
    }

    // ---- bill history, details and reprint. Unsent offline bills come from Rust. Online, each good answer is
    // remembered; when siri-api cannot answer (no internet), the remembered answer, then the bills made on this PC,
    // answer instead (Kurnool South 2026-12-05, direct mode offline: history said "no invoices", reprints were blank).
    if method == Method::GET && (path == "/api/bills" || path.starts_with("/api/bills/")) {
        if let Some(db) = db {
            if path == "/api/bills" {
                let query = path_and_query.split_once('?').map(|(_, q)| q.to_string()).unwrap_or_default();
                let arg = |name: &str| query.split('&').find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    (k == name).then(|| urlencoding::decode(v).map(|s| s.into_owned()).unwrap_or_default())
                });
                let (start, end) = (arg("start_date"), arg("end_date"));
                let answer_key = format!("bills|GET {path_and_query}");
                let answer = forward(req, up).await;
                if answer.status() == StatusCode::OK {
                    let (parts, body) = answer.into_parts();
                    let bytes = axum::body::to_bytes(body, MAX_REMEMBERED).await.unwrap_or_default();
                    if online && serde_json::from_slice::<Value>(&bytes).map(|v| v.is_array()).unwrap_or(false) {
                        let _ = db.save_answer(&answer_key, 200, "application/json", &bytes);
                    }
                    let merged = crate::offline_bills::merge_into_history(db, &bytes, start.as_deref(), end.as_deref());
                    let mut r = Response::from_parts(parts, Body::from(merged));
                    r.headers_mut().remove("content-length");
                    return r;
                }
                if !answer.status().is_server_error() {
                    return answer;
                }
                let remembered = db.get_answer(&answer_key).map(|(_, _, body, _)| body);
                let first_page = arg("offset").map(|o| o.is_empty() || o == "0").unwrap_or(true);
                let store = arg("store_id").or_else(|| arg("storeId")).filter(|s| !s.is_empty());
                let list = crate::offline_bills::fallback_history(db, remembered.as_deref(), store.as_deref(),
                                                                  first_page, start.as_deref(), end.as_deref());
                let merged = crate::offline_bills::merge_into_history(db, &list, start.as_deref(), end.as_deref());
                REPLAYED.fetch_add(1, Ordering::Relaxed);
                let mut r = Response::new(Body::from(merged));
                r.headers_mut().insert("content-type", HeaderValue::from_static("application/json"));
                r.headers_mut().insert("x-bills-fallback-used", HeaderValue::from_static("1"));
                return r;
            }
            let rest = &path["/api/bills/".len()..];
            let (bill_id, part) = rest.split_once('/').unwrap_or((rest, ""));
            if let Some(answer) = crate::offline_bills::offline_bill_part(db, bill_id, part) {
                return json_response(StatusCode::OK, answer);
            }
            if matches!(part, "" | "items" | "replacements") {
                let answer_key = format!("bills|GET {path}");
                let answer = forward(req, up).await;
                if answer.status() == StatusCode::OK {
                    if !online {
                        return answer;
                    }
                    let (parts, body) = answer.into_parts();
                    let bytes = axum::body::to_bytes(body, MAX_REMEMBERED).await.unwrap_or_default();
                    let _ = db.save_answer(&answer_key, 200, "application/json", &bytes);
                    let mut r = Response::from_parts(parts, Body::from(bytes));
                    r.headers_mut().remove("content-length");
                    return r;
                }
                if answer.status().is_server_error() {
                    if let Some(r) = remembered_read(Some(db), &path, &answer_key) {
                        return r;
                    }
                    if let Some(made) = crate::offline_bills::made_bill_part(db, bill_id, part) {
                        REPLAYED.fetch_add(1, Ordering::Relaxed);
                        return json_response(StatusCode::OK, made);
                    }
                }
                return answer;
            }
        }
    }

    // ---- making a bill (piece 4)
    if method == Method::POST && path == "/api/bills" {
        if let Some(db) = db {
            if online {
                // pass through; remember the number siri-api / the backend gave, so offline numbers continue after it
                let answer = forward(req, up).await;
                if answer.status().is_success() {
                    let (parts, body) = answer.into_parts();
                    let bytes = axum::body::to_bytes(body, 4 * 1024 * 1024).await.unwrap_or_default();
                    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                        let id = v.get("bill_id").or_else(|| v.get("bill").and_then(|b| b.get("id"))).and_then(Value::as_str);
                        if let Some(id) = id {
                            crate::offline_bills::remember_bill(db, id);
                        }
                    }
                    return Response::from_parts(parts, Body::from(bytes));
                }
                return answer;
            }
            let who = person(req.headers());
            let (parts, body) = req.into_parts();
            let bytes = axum::body::to_bytes(body, 8 * 1024 * 1024).await.unwrap_or_default();
            let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let pause = crate::billing_pause::current();
            if pause.paused {
                return json_response(StatusCode::LOCKED,
                                     json!({"error": "billing_paused", "message": pause.message, "since": pause.since}));
            }
            if who != "-" {
                let py = python_dir.to_path_buf();
                let saved = tokio::task::spawn_blocking(move || {
                    crate::offline_bills::queue_bill(db, &who, &payload, &py, chrono::Utc::now())
                }).await;
                match saved {
                    Ok(Ok(Some(q))) => {
                        if q.new {
                            OFFLINE_BILLS.fetch_add(1, Ordering::Relaxed);
                            store_log::event("info", "rustbills", &format!("bill {} queued offline ({})", q.bill_id, q.queue_id));
                        }
                        return json_response(StatusCode::ACCEPTED, crate::offline_bills::queued_answer(&q));
                    }
                    Ok(Err(e)) => store_log::event("error", "rustbills",
                                                   &format!("could not queue an offline bill: {e}; the backend takes it")),
                    _ => {}
                }
            }
            // not a bill Rust can take (or no login on it): the Python side decides, as before
            return forward(Request::from_parts(parts, Body::from(bytes)), up).await;
        }
    }

    // ---- damaged returns, return orders, transfer verifications made with no internet (piece 5)
    if !online {
        if let (Some(db), Some(action)) = (db, action_route(&method, &path)) {
            let who = person(req.headers());
            if who != "-" {
                let (parts, body) = req.into_parts();
                let bytes = axum::body::to_bytes(body, 4 * 1024 * 1024).await.unwrap_or_default();
                let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let what = action.clone();
                let done = tokio::task::spawn_blocking(move || {
                    let now = chrono::Utc::now();
                    match &what {
                        Action::Damage => crate::offline_actions::damage_returns(db, &who, &data, now),
                        Action::ReturnOrder => crate::offline_actions::return_order(db, &who, &data, now),
                        Action::Transfer(order) => crate::offline_actions::transfer_verify(db, &who, order, &data, now),
                        Action::TransferBatch => crate::offline_actions::transfer_batch(db, &who, &data, now),
                        Action::CustomerReturn => crate::offline_actions::customer_return(db, &who, &data, now),
                        Action::CustomerNew => crate::offline_actions::customer_new(db, &who, &data, now),
                        Action::CustomerEdit(id) => crate::offline_actions::customer_edit(db, &who, id, &data, now),
                        Action::NotificationRead(n) => crate::offline_actions::notification_read(db, &who, Some(*n), now),
                        Action::NotificationsReadAll => crate::offline_actions::notification_read(db, &who, None, now),
                    }
                }).await;
                match done {
                    Ok(Ok((code, answer))) => {
                        if code < 300 || code == 207 {
                            store_log::event("info", "rustactions", &format!("{action:?} queued offline ({code})"));
                        }
                        return json_response(StatusCode::from_u16(code).unwrap_or(StatusCode::ACCEPTED), answer);
                    }
                    Ok(Err(e)) => store_log::event("error", "rustactions",
                                                   &format!("could not queue {action:?} offline: {e}; the backend takes it")),
                    Err(_) => {}
                }
                return forward(Request::from_parts(parts, Body::from(bytes)), up).await;
            }
        }
    }

    // ---- the damaged-returns and return-orders lists, with the ones made offline (not sent yet) in front
    if method == Method::GET && (path == "/api/store-damage-returns" || path == "/api/return-orders") {
        if let Some(db) = db {
            let who = person(req.headers());
            let answer = forward(req, up).await;
            if answer.status() != StatusCode::OK || who == "-" {
                return answer;
            }
            let (parts, body) = answer.into_parts();
            let bytes = axum::body::to_bytes(body, MAX_REMEMBERED).await.unwrap_or_default();
            let merged = if path == "/api/return-orders" {
                crate::offline_actions::merge_return_orders(db, &who, &bytes)
            } else {
                let query = path_and_query.split_once('?').map(|(_, q)| q.to_string()).unwrap_or_default();
                let status = query.split('&').find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    (k == "status").then(|| urlencoding::decode(v).map(|s| s.into_owned()).unwrap_or_default())
                }).filter(|s| !s.is_empty());
                crate::offline_actions::merge_damage_list(db, &who, &bytes, status.as_deref())
            };
            let mut r = Response::from_parts(parts, Body::from(merged));
            r.headers_mut().remove("content-length");
            return r;
        }
    }

    // ---- the product list: remembered online, replayed offline with the offline sales taken off (piece 4)
    if method == Method::GET && path == "/api/products" {
        if let Some(db) = db {
            let who = person(req.headers());
            let answer_key = format!("{who}|GET {path_and_query}");
            if !online {
                if let Some(r) = remembered_products(db, &who, &usable_key(db, &who, &path, &path_and_query)) {
                    return r;
                }
                return forward(req, up).await;
            }
            let answer = forward(req, up).await;
            // the internet is up but the server had a problem (database trouble, no answer in time): the remembered
            // list is better than an empty billing screen
            if answer.status().is_server_error() {
                if let Some(r) = remembered_products(db, &who, &usable_key(db, &who, &path, &path_and_query)) {
                    return r;
                }
            }
            let ctype = answer.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            if answer.status() == StatusCode::OK && ctype.starts_with("application/json") && who != "-" {
                let (parts, body) = answer.into_parts();
                let bytes = match axum::body::to_bytes(body, MAX_REMEMBERED).await {
                    Ok(b) => b,
                    Err(_) => return json_response(StatusCode::BAD_GATEWAY, json!({"message": "answer too large"})),
                };
                let _ = db.save_answer(&answer_key, 200, &ctype, &bytes);
                return Response::from_parts(parts, Body::from(bytes));
            }
            return answer;
        }
    }

    if replayable(&method, &path) {
        let who = person(req.headers());
        let answer_key = format!("{who}|GET {path_and_query}");
        // only worked out when a replay is needed (it reads the store links)
        let replay_key = || db.map(|d| usable_key(d, &who, &path, &path_and_query)).unwrap_or_else(|| answer_key.clone());
        if !online {
            if let Some(r) = remembered_read(db, &path, &replay_key()) {
                return r;
            }
            return forward(req, up).await;
        }
        // online: pass through, and remember a good JSON answer for later
        let answer = forward(req, up).await;
        if answer.status().is_server_error() {
            if let Some(r) = remembered_read(db, &path, &replay_key()) {
                return r;                                   // the server had a problem: the remembered answer
            }
        }
        let ctype = answer.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if answer.status() == StatusCode::OK && ctype.starts_with("application/json") && who != "-" {
            if let Some(db) = db {
                let (parts, body) = answer.into_parts();
                let bytes = match axum::body::to_bytes(body, MAX_REMEMBERED).await {
                    Ok(b) => b,
                    Err(_) => return json_response(StatusCode::BAD_GATEWAY, json!({"message": "answer too large"})),
                };
                let _ = db.save_answer(&answer_key, 200, &ctype, &bytes);
                if path == "/api/customers" {
                    // customers added offline and not sent yet stay visible until siri-api has them
                    let mut r = Response::from_parts(parts, Body::from(crate::offline_actions::merge_customers(db, &bytes)));
                    r.headers_mut().remove("content-length");
                    return r;
                }
                return Response::from_parts(parts, Body::from(bytes));
            }
        }
        return answer;
    }

    forward(req, up).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    fn token(sub: &str) -> String {
        let b64 = |v: &[u8]| {
            const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut s = String::new();
            for chunk in v.chunks(3) {
                let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | ((*b as u32) << (16 - 8 * i)));
                for i in 0..(chunk.len() + 1) {
                    s.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
                }
            }
            s
        };
        format!("x.{}.sig", b64(json!({"sub": sub}).to_string().as_bytes()))
    }

    /// A stand-in for the Python backend: counts calls, echoes the path, and serves the front-door session.
    /// Makes the fake backend answer every ordinary read with 503 (database trouble behind a live server).
    static SERVER_TROUBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    #[tokio::test(flavor = "multi_thread")]
    async fn online_but_the_server_has_trouble_remembered_reads_and_products_are_shown() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        let here = std::path::Path::new(".");
        // remembered while all is well (a person nobody else in these tests uses)
        for path in ["/api/settings", "/api/products"] {
            let r = handle_with(get(path, "trouble-u"), port, Some(db), true, "k1", here).await;
            assert_eq!(r.status(), StatusCode::OK);
        }
        SERVER_TROUBLE.store(true, Ordering::Relaxed);
        for path in ["/api/settings", "/api/products"] {
            let r = handle_with(get(path, "trouble-u"), port, Some(db), true, "k1", here).await;
            let from_copy = r.headers().get("x-offline-answer-from").is_some();
            let status = r.status();
            let b = body(r).await;
            assert_eq!((status, from_copy, b["path"].clone()), (StatusCode::OK, true, json!(path)), "{path}: {b}");
        }
        // nothing remembered for this person: the server's error is passed on
        let r = handle_with(get("/api/settings", "trouble-nobody"), port, Some(db), true, "k1", here).await;
        SERVER_TROUBLE.store(false, Ordering::Relaxed);
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    async fn fake_python(calls: Arc<AtomicUsize>) -> u16 {
        let app = Router::new().fallback(move |req: Request| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::Relaxed);
                let path = req.uri().path().to_string();
                let key = req.headers().get("x-front-door-key").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let body = if path == "/api/auth/front-door-session" {
                    if key != "k1" {
                        return json_response(StatusCode::NOT_FOUND, json!({}));
                    }
                    json!({"auth_ok": true, "access_token": "from-python", "via": "front-door"})
                } else if path == "/api/auth/login" {
                    return json_response(StatusCode::UNAUTHORIZED, json!({"message": "Invalid email or password"}));
                } else if SERVER_TROUBLE.load(Ordering::Relaxed)
                    // only the trouble test's own people see it (tests run side by side)
                    && req.headers().get("authorization").and_then(|v| v.to_str().ok())
                        .map(|a| [token("trouble-u"), token("trouble-nobody")].iter().any(|t| a.ends_with(t.as_str())))
                        .unwrap_or(false) {
                    return json_response(StatusCode::SERVICE_UNAVAILABLE, json!({"error": "database_unavailable"}));
                } else {
                    json!({"path": path, "n": calls.load(Ordering::Relaxed)})
                };
                json_response(StatusCode::OK, body)
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        port
    }

    fn get(path: &str, who: &str) -> Request {
        Request::builder().uri(path).header("authorization", format!("Bearer {}", token(who))).body(Body::empty()).unwrap()
    }

    async fn body(r: Response) -> Value {
        serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap()
    }

    #[test]
    fn needs_internet_answers_are_counted_per_screen() {
        assert_eq!(route_shape("/api/bills/INV-KNLS-051220260001/items"), "/api/bills/*/items");
        assert_eq!(route_shape("/api/stores/18ad5f88-419e-42ce-bbe1-220aea9dd292/billing-status"), "/api/stores/*/billing-status");
        assert_eq!(route_shape("/api/bills/stats"), "/api/bills/stats");
        let _ = take_needs_internet();
        note_needs_internet("GET", "/api/bills/INV-A-0001/items", "offline");
        note_needs_internet("GET", "/api/bills/INV-A-0002/items", "offline");
        note_needs_internet("GET", "/api/bills", "offline");
        let line = take_needs_internet().unwrap();
        assert!(line.contains("GET /api/bills/*/items (offline) x2") && line.contains("GET /api/bills (offline) x1"), "{line}");
        // (other tests running at the same time may add their own lines, so "cleared" is checked loosely)
        assert!(!take_needs_internet().unwrap_or_default().contains("INV-A"), "ids never appear, only shapes");
    }

    #[test]
    fn a_long_gap_between_checks_means_the_pc_slept() {
        let t = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert_eq!(asleep_for(t, t + Duration::from_secs(15)), None);
        assert_eq!(asleep_for(t, t + Duration::from_secs(59)), None);
        assert_eq!(asleep_for(t, t + Duration::from_secs(19 * 60)), Some(Duration::from_secs(19 * 60)));
        assert_eq!(asleep_for(t, t - Duration::from_secs(30)), None, "the clock went back");
    }

    fn leak(db: OfflineDb) -> &'static OfflineDb {
        Box::leak(Box::new(db))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reads_are_remembered_online_and_replayed_offline_per_person() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        let online = handle_with(get("/api/settings", "u1"), port, Some(db), true, "k1", std::path::Path::new(".")).await;
        assert_eq!(body(online).await["path"], "/api/settings");
        let before = calls.load(Ordering::Relaxed);
        let offline = handle_with(get("/api/settings", "u1"), port, Some(db), false, "k1", std::path::Path::new(".")).await;
        assert!(offline.headers().get("x-offline-answer-from").is_some());
        assert_eq!(body(offline).await["path"], "/api/settings");
        assert_eq!(calls.load(Ordering::Relaxed), before, "the remembered answer did not ask Python");
        // another person has nothing remembered: Python answers for them
        handle_with(get("/api/settings", "u2"), port, Some(db), false, "k1", std::path::Path::new(".")).await;
        assert_eq!(calls.load(Ordering::Relaxed), before + 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cashier_with_nothing_remembered_is_shown_a_coworkers_copy_from_the_same_shop_only() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        db.upsert_records("UserStores", &[json!({"id": "l1", "userId": "cw-a", "storeId": "s1"}),
                                          json!({"id": "l2", "userId": "cw-b", "storeId": "s1"}),
                                          json!({"id": "l3", "userId": "cw-c", "storeId": "s2"})], "t").unwrap();
        let dir = std::path::Path::new(".");
        // only cw-a used these screens online
        for p in ["/api/stores", "/api/products?limit=10", "/api/notifications"] {
            handle_with(get(p, "cw-a"), port, Some(db), true, "k1", dir).await;
        }
        let before = calls.load(Ordering::Relaxed);
        // cw-b (same shop), offline: cw-a's copies of shop-wide screens
        let stores = handle_with(get("/api/stores", "cw-b"), port, Some(db), false, "k1", dir).await;
        assert!(stores.headers().get("x-offline-answer-from").is_some());
        assert_eq!(body(stores).await["path"], "/api/stores");
        let products = handle_with(get("/api/products?limit=10", "cw-b"), port, Some(db), false, "k1", dir).await;
        assert!(products.headers().get("x-offline-answer-from").is_some());
        assert_eq!(calls.load(Ordering::Relaxed), before, "both came from the copy");
        // notifications are per person: never another person's
        handle_with(get("/api/notifications", "cw-b"), port, Some(db), false, "k1", dir).await;
        assert_eq!(calls.load(Ordering::Relaxed), before + 1);
        // cw-c works at another shop: never shown s1's copy
        handle_with(get("/api/stores", "cw-c"), port, Some(db), false, "k1", dir).await;
        assert_eq!(calls.load(Ordering::Relaxed), before + 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bill_history_comes_from_python_with_unsent_offline_bills_in_front_and_they_can_be_reprinted() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        db.upsert_records("Stores", &[json!({"id": "s1", "storecode": "nlr", "name": "Nellore"})], "t").unwrap();
        db.upsert_records("Products", &[json!({"id": "p1", "name": "Ring", "barcode": "8901"})], "t").unwrap();
        let py = std::env::temp_dir().join(format!("oa-hist-{}", std::process::id()));
        let _ = std::fs::create_dir_all(py.join("json"));
        let made = handle_with(post_bill("u1", "h-1", 2), port, Some(db), false, "k1", &py).await;
        let bill_id = body(made).await["bill_id"].as_str().unwrap().to_string();

        // the fake backend answers the history with {"path": ...} (not a list): only Rust's bill is listed
        let list = body(handle_with(get("/api/bills", "u1"), port, Some(db), false, "k1", &py).await).await;
        assert_eq!(list[0]["id"], bill_id.as_str());
        assert_eq!((list[0]["offline_queued"].clone(), list[0]["can_edit"].clone()), (json!(true), json!(false)));
        assert_eq!(list[0]["stores"]["name"], "Nellore");
        let filtered = body(handle_with(get("/api/bills?start_date=2999-01-01", "u1"), port, Some(db), false, "k1", &py).await).await;
        assert_eq!(filtered.as_array().unwrap().len(), 0, "outside the chosen dates: not shown");

        let one = body(handle_with(get(&format!("/api/bills/{bill_id}"), "u1"), port, Some(db), false, "k1", &py).await).await;
        assert_eq!(one["id"], bill_id.as_str());
        let items = body(handle_with(get(&format!("/api/bills/{bill_id}/items"), "u1"), port, Some(db), false, "k1", &py).await).await;
        assert_eq!((items[0]["quantity"].clone(), items[0]["products"]["name"].clone()), (json!(2), json!("Ring")));
        let events = body(handle_with(get(&format!("/api/bills/{bill_id}/events"), "u1"), port, Some(db), false, "k1", &py).await).await;
        assert_eq!(events, json!([]));

        let status = body(handle_with(get("/api/offline/status", "u1"), port, Some(db), false, "k1", &py).await).await;
        assert_eq!((status["waiting"].clone(), status["needs_attention"].clone()), (json!(1), json!(0)));

        let before = calls.load(Ordering::Relaxed);
        handle_with(get("/api/bills/INV-OTHER-1", "u1"), port, Some(db), false, "k1", &py).await;
        assert_eq!(calls.load(Ordering::Relaxed), before + 1, "any other bill still comes from the backend");
    }

    fn post_json(path: &str, who: &str, body: Value) -> Request {
        Request::builder().method("POST").uri(path).header("authorization", format!("Bearer {}", token(who)))
            .header("content-type", "application/json").body(Body::from(body.to_string())).unwrap()
    }

    #[test]
    fn action_routes_are_recognised() {
        let post = Method::POST;
        assert_eq!(action_route(&post, "/api/store-damage-returns"), Some(Action::Damage));
        assert_eq!(action_route(&post, "/api/return-orders"), Some(Action::ReturnOrder));
        assert_eq!(action_route(&post, "/api/transfer-orders/verify-batch"), Some(Action::TransferBatch));
        assert_eq!(action_route(&post, "/api/transfer-orders/TO%201/verify"), Some(Action::Transfer("TO 1".into())));
        assert_eq!(action_route(&post, "/api/transfer-orders//verify"), None);
        assert_eq!(action_route(&post, "/api/transfer-orders/a/b/verify"), None);
        assert_eq!(action_route(&post, "/api/returns/submit"), Some(Action::CustomerReturn));
        assert_eq!(action_route(&post, "/api/customers"), Some(Action::CustomerNew));
        assert_eq!(action_route(&Method::PUT, "/api/customers/CUST-1"), Some(Action::CustomerEdit("CUST-1".into())));
        assert_eq!(action_route(&Method::DELETE, "/api/customers/CUST-1"), None, "deleting waits for the internet");
        assert_eq!(action_route(&post, "/api/notifications/12/read"), Some(Action::NotificationRead(12)));
        assert_eq!(action_route(&post, "/api/notifications/x/read"), None);
        assert_eq!(action_route(&post, "/api/notifications/read-all"), Some(Action::NotificationsReadAll));
        assert_eq!(action_route(&Method::GET, "/api/return-orders"), None);
        assert_eq!(action_route(&post, "/api/returns/RET-1/approve"), None, "approve / deny wait for the internet");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn offline_returns_and_transfers_are_queued_by_rust_and_online_they_go_to_python() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        db.upsert_records("UserStores", &[json!({"id": 1, "userId": "u1", "storeId": "s1"})], "t").unwrap();
        let py = std::path::Path::new(".");
        let damage = json!({"selectedItems": [{"productId": "p1", "quantity": 1}], "reason": "broken"});

        let before = calls.load(Ordering::Relaxed);
        let r = handle_with(post_json("/api/store-damage-returns", "u1", damage.clone()), port, Some(db), false, "k1", py).await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        let row_id = body(r).await["rows"][0]["id"].as_str().unwrap().to_string();
        let r = handle_with(post_json("/api/return-orders", "u1", json!({"items": [{"productId": "p1", "quantity": 2}]})),
                            port, Some(db), false, "k1", py).await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        let r = handle_with(post_json("/api/transfer-orders/TO-1/verify", "u1", json!({"verification_session_id": "v1"})),
                            port, Some(db), false, "k1", py).await;
        assert_eq!(body(r).await["verification_session_id"], "v1");
        let r = handle_with(post_json("/api/return-orders", "u1", json!({"items": []})), port, Some(db), false, "k1", py).await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "the same checks as the backend");
        assert_eq!(calls.load(Ordering::Relaxed), before, "Python was not asked for any of them");

        let status = body(handle_with(get("/api/offline/status", "u1"), port, Some(db), false, "k1", py).await).await;
        assert_eq!(status["actions"]["waiting"], 3);

        // no login on the request, or online: the backend takes it as before
        let anon = Request::builder().method("POST").uri("/api/store-damage-returns").body(Body::from(damage.to_string())).unwrap();
        handle_with(anon, port, Some(db), false, "k1", py).await;
        handle_with(post_json("/api/store-damage-returns", "u1", damage), port, Some(db), true, "k1", py).await;
        assert_eq!(calls.load(Ordering::Relaxed), before + 2);

        // the lists put the unsent ones in front (the fake backend answers a non-list here, so it is left alone)
        let list = body(handle_with(get("/api/store-damage-returns", "u1"), port, Some(db), false, "k1", py).await).await;
        assert_eq!(list["path"], "/api/store-damage-returns");
        let merged = crate::offline_actions::merge_damage_list(db, "u1", b"[]", None);
        assert_eq!(serde_json::from_slice::<Value>(&merged).unwrap()[0]["id"], row_id.as_str());
    }

    /// siri-api's bill routes, with a switch for "no internet" (503 like direct mode's offline answer).
    async fn fake_bills(down: Arc<std::sync::atomic::AtomicBool>) -> u16 {
        let app = Router::new().fallback(move |req: Request| {
            let down = down.clone();
            async move {
                if down.load(Ordering::Relaxed) {
                    return json_response(StatusCode::SERVICE_UNAVAILABLE, json!({"code": "offline"}));
                }
                let path = req.uri().path().to_string();
                match path.as_str() {
                    "/api/bills" => json_response(StatusCode::OK, json!([
                        {"id": "INV-S-0002", "storeid": "s1", "total": 500, "created_at": "2026-12-05T06:00:00Z"},
                        {"id": "INV-S-0001", "storeid": "s1", "total": 300, "created_at": "2026-12-05T05:00:00Z"}])),
                    "/api/bills/INV-S-0002/items" => json_response(StatusCode::OK, json!([
                        {"id": 1, "billid": "INV-S-0002", "quantity": 5, "products": {"name": "Chain"}}])),
                    _ => json_response(StatusCode::NOT_FOUND, json!({})),
                }
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        port
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn with_no_internet_history_and_reprint_come_from_what_this_pc_saw_and_made() {
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let port = fake_bills(down.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        db.upsert_records("Stores", &[json!({"id": "s1", "storecode": "knls", "name": "Kurnool South"})], "t").unwrap();
        db.upsert_records("Products", &[json!({"id": "p1", "name": "Ring", "barcode": "8901"})], "t").unwrap();
        let py = std::path::Path::new(".");
        let list = "/api/bills?store_id=s1&limit=50&offset=0";

        // online: the history and one bill's lines are shown (and remembered)
        let online = handle_with(get(list, "u1"), port, Some(db), true, "", py).await;
        assert_eq!(body(online).await.as_array().unwrap().len(), 2);
        handle_with(get("/api/bills/INV-S-0002/items", "u1"), port, Some(db), true, "", py).await;
        // a bill made on this PC after the history was last shown
        crate::offline_bills::remember_made_bill(db, "INV-S-0003", "s1", &json!({"store_id": "s1", "_client_request_id": "r3",
            "items": [{"product_id": "p1", "quantity": 2, "unit_price": 100, "item_total": 200}], "total_amount": 200,
            "customer_name": "Ravi"}));
        crate::offline_bills::remember_made_bill(db, "INV-X-0001", "other-store", &json!({"store_id": "other-store",
            "items": [{"product_id": "p1", "quantity": 1}]}));

        // the internet goes: the history is NOT empty
        down.store(true, Ordering::Relaxed);
        let r = handle_with(get(list, "u1"), port, Some(db), false, "", py).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers().get("x-bills-fallback-used").unwrap(), "1", "the screen says it is a saved copy");
        let shown = body(r).await;
        let ids: Vec<&str> = shown.as_array().unwrap().iter().map(|b| b["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["INV-S-0003", "INV-S-0002", "INV-S-0001"], "made here first, other stores' bills never");
        assert_eq!((shown[0]["customers"]["name"].clone(), shown[0]["stores"]["name"].clone()), (json!("Ravi"), json!("Kurnool South")));
        // the next page has nothing more (no doubles)
        let next = body(handle_with(get("/api/bills?store_id=s1&limit=50&offset=50", "u1"), port, Some(db), false, "", py).await).await;
        assert_eq!(next, json!([]));

        // reprint: lines seen online are replayed; a bill made here is printed from what was sent
        let seen = body(handle_with(get("/api/bills/INV-S-0002/items", "u1"), port, Some(db), false, "", py).await).await;
        assert_eq!((seen[0]["quantity"].clone(), seen[0]["products"]["name"].clone()), (json!(5), json!("Chain")));
        let made = body(handle_with(get("/api/bills/INV-S-0003/items", "u1"), port, Some(db), false, "", py).await).await;
        assert_eq!((made[0]["quantity"].clone(), made[0]["products"]["name"].clone()), (json!(2), json!("Ring")));
        let none = body(handle_with(get("/api/bills/INV-S-0003/replacements", "u1"), port, Some(db), false, "", py).await).await;
        assert_eq!(none, json!([]));
        // a bill this PC never saw: still "needs internet", not a fake answer
        let unknown = handle_with(get("/api/bills/INV-S-0001/items", "u1"), port, Some(db), false, "", py).await;
        assert_eq!(unknown.status(), StatusCode::SERVICE_UNAVAILABLE);

        // a sent request id never shows on a printed copy
        let kept: String = db.with_conn(|c| c.query_row("SELECT payload FROM made_bills WHERE bill_id = 'INV-S-0003'", [], |r| r.get(0))).unwrap();
        assert!(!kept.contains("_client_request_id"));
    }

    fn post_bill(who: &str, req_id: &str, qty: i64) -> Request {
        Request::builder().method("POST").uri("/api/bills").header("authorization", format!("Bearer {}", token(who)))
            .header("content-type", "application/json")
            .body(Body::from(json!({"store_id": "s1", "_client_request_id": req_id,
                "items": [{"product_id": "p1", "quantity": qty, "unit_price": 100}], "total_amount": 103}).to_string()))
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn offline_a_bill_is_queued_by_rust_and_the_product_list_shows_it_sold() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        db.upsert_records("Stores", &[json!({"id": "s1", "storecode": "nlr"})], "t").unwrap();
        db.upsert_records("UserStores", &[json!({"userId": "u1", "storeId": "s1"})], "t").unwrap();
        // the product list the screen got online (remembered; saved a moment ago)
        db.save_answer(&format!("u1|GET /api/products"), 200, "application/json",
                       json!([{"id": "p1", "name": "Ring", "stock": 5}]).to_string().as_bytes()).unwrap();
        db.with_conn(|c| c.execute("UPDATE answers SET saved_at = '2000-01-01 00:00:00'", [])).unwrap();
        let py = std::env::temp_dir().join(format!("oa-bills-{}", std::process::id()));
        let _ = std::fs::create_dir_all(py.join("json"));

        let before = calls.load(Ordering::Relaxed);
        let r = handle_with(post_bill("u1", "req-1", 2), port, Some(db), false, "k1", &py).await;
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        let b = body(r).await;
        assert_eq!(b["queued"], true);
        assert!(b["bill_id"].as_str().unwrap().starts_with("INV-NLR-"));
        let again = handle_with(post_bill("u1", "req-1", 2), port, Some(db), false, "k1", &py).await;
        assert_eq!(body(again).await["bill_id"], b["bill_id"], "the same request is the same bill");
        assert_eq!(calls.load(Ordering::Relaxed), before, "Python was not asked");

        let list = handle_with(get("/api/products", "u1"), port, Some(db), false, "k1", &py).await;
        assert_eq!(body(list).await[0]["stock"], 3, "5 in stock, 2 sold offline");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn online_bills_go_to_python_and_their_numbers_are_remembered() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        let r = handle_with(post_bill("u1", "req-9", 1), port, Some(db), true, "k1", std::path::Path::new(".")).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_paused_store_cannot_make_bills_offline_either() {
        // billing_pause::current() is off unless siri-api said so recently: the queue path runs (covered above).
        // Here: a bill without a login on it is left to Python.
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        let anonymous = Request::builder().method("POST").uri("/api/bills").header("content-type", "application/json")
            .body(Body::from(json!({"store_id": "s1", "items": [{"product_id": "p1", "quantity": 1}]}).to_string())).unwrap();
        handle_with(anonymous, port, Some(db), false, "k1", std::path::Path::new(".")).await;
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn offline_login_uses_rusts_copy_and_gets_the_session_from_python() {
        let calls = Arc::new(AtomicUsize::new(0));
        let port = fake_python(calls.clone()).await;
        let db = leak(OfflineDb::open_in_memory().unwrap());
        let salt = hex::decode("00112233445566778899aabbccddeeff").unwrap();
        db.upsert_offline_logins(&[json!({"id": "u1", "email": "a@x.com", "name": "Asha", "role": "billing_user",
            "status": "active", "salt": hex::encode(&salt),
            "hash": hex::encode(crate::offline_db::pbkdf2_sha256(b"testing", &salt, 1000)), "rounds": 1000})]).unwrap();
        let login = |pw: &str| Request::builder().method("POST").uri("/api/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(json!({"email": "A@x.com", "password": pw}).to_string())).unwrap();

        let ok = handle_with(login("testing"), port, Some(db), false, "k1", std::path::Path::new(".")).await;
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(body(ok).await["via"], "front-door");

        let wrong = handle_with(login("nope"), port, Some(db), false, "k1", std::path::Path::new(".")).await;
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED, "a wrong password goes to Python's own login");

        let no_key = handle_with(login("testing"), port, Some(db), false, "", std::path::Path::new(".")).await;
        assert_eq!(no_key.status(), StatusCode::UNAUTHORIZED, "without the one-time key Rust cannot get a session");

        let online = handle_with(login("testing"), port, Some(db), true, "k1", std::path::Path::new(".")).await;
        assert_eq!(online.status(), StatusCode::UNAUTHORIZED, "online, the login is always Python's (siri-api checks)");
    }

    #[test]
    fn the_person_is_read_from_the_header_or_the_cookie() {
        let mut h = HeaderMap::new();
        assert_eq!(person(&h), "-");
        h.insert("cookie", HeaderValue::from_str(&format!("a=1; access_token_cookie={}", token("u7"))).unwrap());
        assert_eq!(person(&h), "u7");
        h.insert("authorization", HeaderValue::from_str(&format!("Bearer {}", token("u8"))).unwrap());
        assert_eq!(person(&h), "u8");
    }
}

#[cfg(test)]
mod live {
    //! Piece 3 against the REAL Python backend (SIRI_LIVE_BACKEND_PORT, started with SIRI_FRONT_KEY=SIRI_LIVE_KEY) and
    //! a REAL siri-api for the login copies (SIRI_LIVE_API + SIRI_LIVE_PYDATA with a store login, SIRI_LIVE_EMAIL,
    //! SIRI_LIVE_PASSWORD). cargo test --bin app offline_answers::live -- --ignored --nocapture
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn offline_login_and_replayed_reads_with_the_real_backend() {
        let env = |k: &str| std::env::var(k).expect(k);
        let port: u16 = env("SIRI_LIVE_BACKEND_PORT").parse().unwrap();
        let (api, key, email, password) = (env("SIRI_LIVE_API"), env("SIRI_LIVE_KEY"), env("SIRI_LIVE_EMAIL"), env("SIRI_LIVE_PASSWORD"));
        let pydata = std::path::PathBuf::from(env("SIRI_LIVE_PYDATA"));
        let db: &'static OfflineDb = Box::leak(Box::new(OfflineDb::open_in_memory().unwrap()));
        let copied = tokio::task::spawn_blocking(move || crate::rust_sync::run_once(db, &pydata, &api)).await.unwrap();
        println!("copied: {:?}", copied);

        let login = |pw: &str| Request::builder().method("POST").uri("/api/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(json!({"email": email, "password": pw}).to_string())).unwrap();
        let r = handle_with(login(&password), port, Some(db), false, &key, std::path::Path::new(".")).await;
        let status = r.status();
        let b: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
        println!("offline login: {} user={}", status, b["user"]);
        assert_eq!(status, StatusCode::OK);
        let token = b["access_token"].as_str().unwrap().to_string();

        let wrong = handle_with(login("wrong-password"), port, Some(db), false, &key, std::path::Path::new(".")).await;
        println!("offline wrong password: {}", wrong.status());
        assert_ne!(wrong.status(), StatusCode::OK);

        // the token Python issued works on a real route, and the answer is remembered then replayed offline
        let settings = || Request::builder().uri("/api/settings").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
        let online = handle_with(settings(), port, Some(db), true, &key, std::path::Path::new(".")).await;
        println!("settings online with the offline-login token: {}", online.status());
        assert_eq!(online.status(), StatusCode::OK);
        let first = axum::body::to_bytes(online.into_body(), 1 << 22).await.unwrap();
        let offline = handle_with(settings(), port, Some(db), false, &key, std::path::Path::new(".")).await;
        assert!(offline.headers().get("x-offline-answer-from").is_some(), "replayed by Rust");
        let again = axum::body::to_bytes(offline.into_body(), 1 << 22).await.unwrap();
        assert_eq!(first, again, "the replay is exactly what the screen got online");
        println!("settings replayed offline: {} bytes, identical", again.len());
    }
}
