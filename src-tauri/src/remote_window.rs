//! The cashier's small remote-help window (public/remote-help.html), like RustDesk's connection window.
//!
//! It opens bottom-right, on top of everything, when an admin asks to connect, and holds the whole session:
//! Allow / Deny with a countdown, who is connected and for how long, chat, Disconnect. The billing screen itself
//! shows nothing. It cannot be closed while a request or a session is open (minimise only); it closes itself a few
//! seconds after the session ends.
//!
//! Rust keeps the whole picture here and sends it to the window on every change (event `remote-window`), and the
//! window asks for it when it opens (`remote_window_state`), so a window that opens late misses nothing.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use crate::store_log;

pub const LABEL: &str = "remote-help";
const WIDTH: f64 = 360.0;
const HEIGHT: f64 = 500.0;
const CHAT_KEEP: usize = 100;
const CLOSE_AFTER_END: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Phase {
    Request,
    Connecting,
    Live,
    Ended,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Request => "request",
            Phase::Connecting => "connecting",
            Phase::Live => "live",
            Phase::Ended => "ended",
        }
    }
}

struct Status {
    phase: Phase,
    session_id: String,
    admin_name: String,
    note: String,
    /// the request: when it came and how long the cashier has to answer
    asked: Option<(Instant, u64)>,
    live_since: Option<Instant>,
    chat: Vec<Value>,
    /// bumps on every new request, so an old "close in 5 s" does not close a newer session's window
    round: u64,
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);

fn snapshot(s: &Status) -> Value {
    json!({
        "phase": s.phase.name(),
        "session_id": s.session_id,
        "admin_name": s.admin_name,
        "note": s.note,
        "seconds_left": s.asked.map(|(at, secs)| secs.saturating_sub(at.elapsed().as_secs())),
        "seconds_total": s.asked.map(|(_, secs)| secs),
        "live_for": s.live_since.map(|t| t.elapsed().as_secs()),
        "chat": s.chat,
    })
}

fn current() -> Value {
    STATUS.lock().ok().and_then(|g| g.as_ref().map(snapshot)).unwrap_or_else(|| json!({"phase": "idle"}))
}

fn app() -> Option<&'static AppHandle> {
    crate::remote::app()
}

fn changed() {
    if let Some(app) = app() {
        let _ = app.emit_to(LABEL, "remote-window", current());
    }
}

/// An admin asks to connect: a fresh window state, and the window comes up in front.
pub fn on_request(session_id: &str, admin_name: &str, seconds: u64) {
    if let Ok(mut g) = STATUS.lock() {
        let round = g.as_ref().map(|s| s.round + 1).unwrap_or(1);
        *g = Some(Status {
            phase: Phase::Request,
            session_id: session_id.to_string(),
            admin_name: admin_name.to_string(),
            note: String::new(),
            asked: Some((Instant::now(), seconds)),
            live_since: None,
            chat: Vec::new(),
            round,
        });
    }
    open(true);
    changed();
}

/// remote.rs's state: "connecting" | "live" | "idle" (ended, refused, no answer).
pub fn on_state(state: &str, admin_name: &str, note: &str) {
    let ended_round = {
        let Ok(mut g) = STATUS.lock() else { return };
        let Some(s) = g.as_mut() else { return };
        match state {
            "connecting" => {
                s.phase = Phase::Connecting;
                s.asked = None;
                if !admin_name.is_empty() {
                    s.admin_name = admin_name.to_string();
                }
                None
            }
            "live" => {
                s.phase = Phase::Live;
                s.asked = None;
                s.live_since.get_or_insert_with(Instant::now);
                if !admin_name.is_empty() {
                    s.admin_name = admin_name.to_string();
                }
                None
            }
            _ if s.phase != Phase::Ended => {
                s.phase = Phase::Ended;
                s.asked = None;
                s.note = note.to_string();
                Some(s.round)
            }
            _ => None,
        }
    };
    changed();
    if let Some(r) = ended_round {
        if app().is_none() {
            return; // tests: no app, nothing to close
        }
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(CLOSE_AFTER_END).await;
            let still_ended = STATUS.lock().ok()
                .and_then(|g| g.as_ref().map(|s| s.round == r && s.phase == Phase::Ended)).unwrap_or(false);
            if still_ended {
                close();
            }
        });
    }
}

/// A chat line ("admin" | "store" | "system"). A message for the cashier brings a minimised window back.
pub fn on_chat(from: &str, text: &str) {
    if let Ok(mut g) = STATUS.lock() {
        let Some(s) = g.as_mut() else { return };
        s.chat.push(json!({"from": from, "text": text, "at": chrono::Utc::now().timestamp_millis()}));
        let extra = s.chat.len().saturating_sub(CHAT_KEEP);
        s.chat.drain(..extra);
    }
    if from != "store" {
        open(false);
    }
    changed();
}

fn can_close() -> bool {
    STATUS.lock().ok().map(|g| g.as_ref().map(|s| s.phase == Phase::Ended).unwrap_or(true)).unwrap_or(true)
}

fn close() {
    if let Ok(mut g) = STATUS.lock() {
        *g = None;
    }
    if let Some(w) = app().and_then(|a| a.get_webview_window(LABEL)) {
        let _ = w.destroy();
    }
}

/// Bottom-right of the main screen's work area (above the taskbar), in logical pixels.
fn corner(app: &AppHandle) -> Option<(f64, f64)> {
    let m = app.primary_monitor().ok().flatten()?;
    let scale = m.scale_factor();
    let area = m.work_area();
    let x = (area.position.x as f64 + area.size.width as f64) / scale - WIDTH - 12.0;
    let y = (area.position.y as f64 + area.size.height as f64) / scale - HEIGHT - 12.0;
    Some((x.max(0.0), y.max(0.0)))
}

/// Show the window (made if needed). `focus`: a request takes the focus so the cashier sees Allow / Deny.
fn open(focus: bool) {
    let Some(app) = app() else { return };
    if let Some(w) = app.get_webview_window(LABEL) {
        let _ = w.unminimize();
        let _ = w.show();
        if focus {
            let _ = w.set_focus();
        } else {
            let _ = w.request_user_attention(Some(tauri::UserAttentionType::Informational));
        }
        return;
    }
    let mut b = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("remote-help.html".into()))
        .title("Siri Remote Help")
        .inner_size(WIDTH, HEIGHT)
        .resizable(false)
        .maximizable(false)
        .minimizable(true)
        .closable(false)
        .always_on_top(true)
        .focused(focus);
    if let Some((x, y)) = corner(app) {
        b = b.position(x, y);
    } else {
        b = b.center();
    }
    match b.build() {
        Ok(w) => {
            // Alt+F4 and the like: only once the session is over
            let w2 = w.clone();
            w.on_window_event(move |e| {
                if let WindowEvent::CloseRequested { api, .. } = e {
                    if !can_close() {
                        api.prevent_close();
                        let _ = w2.minimize();
                    }
                }
            });
        }
        Err(e) => store_log::event("error", "remote", &format!("the remote-help window could not open: {e}")),
    }
}

/// The window asks for the whole picture when it opens.
#[tauri::command]
pub fn remote_window_state() -> Value {
    current()
}

/// The window's own close button after the session ended.
#[tauri::command]
pub fn remote_window_close() {
    if can_close() {
        close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // one test touches STATUS, so nothing races on it
    #[test]
    fn the_window_state_follows_a_session_from_request_to_end() {
        on_request("s1", "Mahi", 55);
        let v = current();
        assert_eq!((v["phase"].as_str(), v["admin_name"].as_str(), v["seconds_left"].as_u64()), (Some("request"), Some("Mahi"), Some(55)));
        assert!(!can_close(), "a waiting request keeps the window");

        on_state("connecting", "Mahi", "");
        assert_eq!(current()["phase"], "connecting");
        assert!(current()["seconds_left"].is_null());

        on_state("live", "Mahi", "");
        on_chat("admin", "hello");
        on_chat("store", "hi");
        let v = current();
        assert_eq!(v["phase"], "live");
        assert_eq!(v["live_for"].as_u64(), Some(0));
        assert_eq!(v["chat"].as_array().map(|c| c.len()), Some(2));
        assert_eq!(v["chat"][1]["from"], "store");
        assert!(!can_close(), "a live session keeps the window");

        for i in 0..150 {
            on_chat("admin", &format!("m{i}"));
        }
        assert_eq!(current()["chat"].as_array().map(|c| c.len()), Some(CHAT_KEEP));
        assert_eq!(current()["chat"][CHAT_KEEP - 1]["text"], "m149");

        on_state("idle", "", "the store ended the session");
        let v = current();
        assert_eq!((v["phase"].as_str(), v["note"].as_str()), (Some("ended"), Some("the store ended the session")));
        assert!(can_close());
        // a second "idle" (the admin's end arriving after ours) keeps the first reason
        on_state("idle", "", "ended by the admin");
        assert_eq!(current()["note"], "the store ended the session");

        // a new request starts clean
        on_request("s2", "Ravi", 30);
        let v = current();
        assert_eq!((v["phase"].as_str(), v["session_id"].as_str()), (Some("request"), Some("s2")));
        assert_eq!(v["chat"].as_array().map(|c| c.len()), Some(0));
        close();
        assert_eq!(current()["phase"], "idle");
    }

    /// The window's page may only call commands a capability for this window allows.
    #[test]
    fn the_window_page_may_call_what_it_calls() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let page = std::fs::read_to_string(root.join("../public/remote-help.html")).unwrap();
        let cap = std::fs::read_to_string(root.join("capabilities/remote-help-capability.json")).unwrap();
        let perms = std::fs::read_to_string(root.join("permissions/store-log.toml")).unwrap();
        let conf = std::fs::read_to_string(root.join("tauri.conf.json")).unwrap();
        assert!(conf.contains("\"remote-help-capability\""), "tauri.conf.json must list the capability");
        assert!(cap.contains(&format!("\"{LABEL}\"")) && cap.contains("\"allow-remote-help\"") && cap.contains("core:event:default"));
        let block = perms.split("[[permission]]").find(|b| b.contains("identifier = \"allow-remote-help\"")).unwrap();
        let mut calls = 0;
        for part in page.split("call(\"").skip(1) {
            let cmd = part.split('"').next().unwrap();
            calls += 1;
            assert!(block.contains(&format!("\"{cmd}\"")), "remote-help.html calls `{cmd}` but allow-remote-help does not list it");
        }
        assert!(calls >= 5, "found {calls} calls");
    }
}
