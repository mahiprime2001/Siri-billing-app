//! Updates BEFORE the billing screen opens (asked for by the owner, 2026-12-01).
//!
//! The billing window starts hidden. A small window ("startup", public/startup.html) shows first:
//!   checking -> (no update / no internet / any problem) -> the billing window opens
//!            -> downloading NN %  [Skip]
//!            -> downloaded: installs at once (the app closes, Windows asks to allow the change, the update installs,
//!               the app reopens updated: update_relaunch.rs). Skip during the download opens this version.
//!            -> only if this same version failed to install on this PC in the last 24 h: "Install now? Yes / No"
//!               instead (so a PC where Windows wants an administrator never loops).
//! Whatever happens, the billing window is shown: every path ends in `finish`.
//!
//! The install about to start is written to update-attempt.json; the next start says (in the window and the store
//! log) whether it installed. "Still the old version" almost always means Windows asked for an administrator and
//! nobody approved it (Vastraalaya, 2026-11-29..12-01).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::store_log;

const CHECK_TIMEOUT: Duration = Duration::from_secs(8);
const WINDOW: &str = "startup";

static STATE: Mutex<Option<Value>> = Mutex::new(None);
static READY: Mutex<Option<(Update, Vec<u8>)>> = Mutex::new(None);
static DONE: AtomicBool = AtomicBool::new(false);
static ATTEMPT_FILE: OnceLock<PathBuf> = OnceLock::new();
/// A version that did not install on this PC lately: {"version", "at"} (no automatic retry for 24 h).
static FAILED_FILE: OnceLock<PathBuf> = OnceLock::new();

/// What the last install became, now that `current` runs: "installed" | "failed" | "" (nothing to say).
pub fn judge(attempt: &Value, current: &str, now: chrono::DateTime<chrono::Utc>) -> &'static str {
    let to = attempt.get("to").and_then(Value::as_str).unwrap_or("");
    let from = attempt.get("from").and_then(Value::as_str).unwrap_or("");
    let at = attempt.get("at").and_then(Value::as_str)
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&chrono::Utc));
    let fresh = at.map(|t| now >= t && now - t <= chrono::Duration::days(2)).unwrap_or(false);
    if to.is_empty() || current.is_empty() || !fresh {
        ""
    } else if current == to {
        "installed"
    } else if current == from {
        "failed"
    } else {
        ""
    }
}

/// The update window is gone and the billing window shown.
pub fn is_done() -> bool {
    DONE.load(Ordering::SeqCst)
}

fn set_state(app: &AppHandle, v: Value) {
    if let Ok(mut s) = STATE.lock() {
        *s = Some(v.clone());
    }
    let _ = app.emit_to(WINDOW, "startup-update", v);
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.maximize();
        let _ = w.set_focus();
    }
}

/// Open the billing window and close this one (once).
fn finish(app: &AppHandle, why: &str) {
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    store_log::event("info", "update", &format!("startup: opening the app ({why})"));
    show_main(app);
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.close();
    }
}

/// Called from setup. Never blocks; if the small window cannot be made, the billing window opens at once.
pub fn begin(app: &AppHandle, data_dir: PathBuf) {
    let _ = ATTEMPT_FILE.set(data_dir.join("update-attempt.json"));
    let _ = FAILED_FILE.set(data_dir.join("update-failed.json"));
    let made = WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("startup.html".into()))
        .title("Siri Billing App")
        .inner_size(460.0, 270.0)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .center()
        .always_on_top(true)
        .build();
    if let Err(e) = made {
        store_log::event("warn", "update", &format!("startup window could not open ({e}): opening the app"));
        DONE.store(true, Ordering::SeqCst);
        show_main(app);
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // a last safety net: whatever goes wrong below, the app opens within 10 minutes
        let guard = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(600)).await;
            if READY.lock().map(|r| r.is_none()).unwrap_or(true) {
                finish(&guard, "the update step took too long");
            }
        });
        run(app).await;
    });
}

async fn run(app: AppHandle) {
    let current = app.package_info().version.to_string();
    let mut note = String::new();
    if let Some(path) = ATTEMPT_FILE.get() {
        if let Some(attempt) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            let to = attempt.get("to").and_then(Value::as_str).unwrap_or("?").to_string();
            match judge(&attempt, &current, chrono::Utc::now()) {
                "installed" => store_log::event("info", "update", &format!("update installed: now {current}")),
                "failed" => {
                    store_log::event("error", "update", &format!(
                        "update to {to} did not install: this PC is still on {current} (usually Windows asked for an \
                         administrator and nobody approved it)"));
                    note = format!("Last time the update to {to} did not install. If Windows asks for an administrator \
                                    password, the person who looks after this computer must approve it.");
                    if let Some(f) = FAILED_FILE.get() {
                        let _ = std::fs::write(f, json!({"version": to, "at": chrono::Utc::now().to_rfc3339()}).to_string());
                    }
                }
                _ => {}
            }
            let _ = std::fs::remove_file(path);
        }
    }

    set_state(&app, json!({"phase": "checking", "current": current, "note": note}));
    let updater = match app.updater_builder().timeout(Duration::from_secs(30)).build() {
        Ok(u) => u,
        Err(e) => return finish(&app, &format!("no updater: {e}")),
    };
    let found = match tokio::time::timeout(CHECK_TIMEOUT, updater.check()).await {
        Ok(Ok(Some(u))) => u,
        Ok(Ok(None)) => return finish(&app, "this is the newest version"),
        Ok(Err(e)) => return finish(&app, &format!("could not check: {e}")),
        Err(_) => return finish(&app, "the check took too long (slow or no internet)"),
    };
    let version = found.version.clone();
    store_log::event("info", "update", &format!("startup: version {version} found, downloading"));
    set_state(&app, json!({"phase": "downloading", "version": version, "percent": 0, "current": current, "note": note}));

    let (mut got, mut last) = (0usize, Instant::now() - Duration::from_secs(1));
    let progress_app = app.clone();
    let (v2, c2, n2) = (version.clone(), current.clone(), note.clone());
    let bytes = found.download(
        move |chunk, total| {
            got += chunk;
            if last.elapsed() >= Duration::from_millis(250) {
                last = Instant::now();
                let percent = total.filter(|t| *t > 0).map(|t| (got as u64 * 100 / t).min(100)).unwrap_or(0);
                if !DONE.load(Ordering::SeqCst) {
                    set_state(&progress_app, json!({"phase": "downloading", "version": v2, "percent": percent,
                                                    "mb": format!("{:.1}", got as f64 / 1_048_576.0),
                                                    "current": c2, "note": n2}));
                }
            }
        },
        || {},
    ).await;
    if DONE.load(Ordering::SeqCst) {
        return; // skipped while downloading: the app is already open
    }
    match bytes {
        Ok(b) => {
            let kb = b.len() / 1024;
            if let Ok(mut r) = READY.lock() {
                *r = Some((found, b));
            }
            if failed_lately(&version) {
                // it did not install here a moment ago (usually Windows wants an administrator): ask, never loop
                store_log::event("warn", "update", &format!("startup: {version} downloaded ({kb} KB), but it failed here lately: asking"));
                set_state(&app, json!({"phase": "ready", "version": version, "current": current, "note": note}));
            } else {
                // the owner's rule: once downloaded, install at once; the app opens again by itself, updated
                store_log::event("info", "update", &format!("startup: {version} downloaded ({kb} KB), installing"));
                let _ = startup_install(app.clone()).await;
            }
        }
        Err(e) => finish(&app, &format!("the download failed: {e}")),
    }
}

/// This version did not install on this PC in the last 24 hours.
fn failed_lately(version: &str) -> bool {
    let Some(v) = FAILED_FILE.get().and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return false };
    failed_within_a_day(&v, version, chrono::Utc::now())
}

pub fn failed_within_a_day(record: &Value, version: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    let same = record.get("version").and_then(Value::as_str) == Some(version);
    let at = record.get("at").and_then(Value::as_str)
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&chrono::Utc));
    same && at.map(|t| now >= t && now - t < chrono::Duration::hours(24)).unwrap_or(false)
}

/// The small window asks what is going on (in case it missed an event while loading).
#[tauri::command]
pub fn startup_state() -> Value {
    STATE.lock().ok().and_then(|s| s.clone()).unwrap_or_else(|| json!({"phase": "checking"}))
}

/// "Skip" while downloading, or "No, open the app" when ready.
#[tauri::command]
pub fn startup_skip(app: AppHandle) {
    if let Ok(mut r) = READY.lock() {
        r.take();
    }
    finish(&app, "the cashier chose not to update now");
}

/// "Yes": stop the backend, start the reopen helper, run the installer (on Windows this ends the app).
#[tauri::command]
pub async fn startup_install(app: AppHandle) -> Result<(), String> {
    let taken = READY.lock().map_err(|e| e.to_string())?.take();
    let Some((update, bytes)) = taken else {
        finish(&app, "nothing to install");
        return Ok(());
    };
    let version = update.version.clone();
    let current = app.package_info().version.to_string();
    if let Some(path) = ATTEMPT_FILE.get() {
        let _ = std::fs::write(path, json!({"from": current, "to": version, "at": chrono::Utc::now().to_rfc3339()}).to_string());
    }
    set_state(&app, json!({"phase": "installing", "version": version, "current": current}));
    let python_running = !crate::direct::is_direct();
    let url = crate::backend_shutdown_url();
    let v = version.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || crate::update_relaunch::prepare(&v, &url, python_running)).await;
    match update.install(bytes) {
        Ok(()) => {
            // Windows never gets here (the installer ends the app). Elsewhere: start the new version.
            app.restart();
        }
        Err(e) => {
            store_log::event("error", "update", &format!("startup: the installer for {version} did not start: {e}"));
            if let Some(path) = ATTEMPT_FILE.get() {
                let _ = std::fs::remove_file(path);
            }
            set_state(&app, json!({"phase": "error", "message": format!("The update could not start: {e}")}));
            tokio::time::sleep(Duration::from_secs(4)).await;
            finish(&app, "the installer did not start");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_start_tells_whether_the_install_worked() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-02T05:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let a = json!({"from": "1.0.228", "to": "1.0.229", "at": "2026-12-02T04:59:00Z"});
        assert_eq!(judge(&a, "1.0.229", now), "installed");
        assert_eq!(judge(&a, "1.0.228", now), "failed", "still the old version");
        assert_eq!(judge(&a, "1.0.230", now), "", "another version was put on by hand");
        assert_eq!(judge(&json!({"from": "1.0.228", "to": "1.0.229", "at": "2026-11-25T00:00:00Z"}), "1.0.228", now), "",
                   "too old to say");
        assert_eq!(judge(&json!({"to": "1.0.229", "at": "not a time"}), "1.0.228", now), "");
        assert_eq!(judge(&json!({}), "1.0.228", now), "");
    }

    #[test]
    fn a_version_that_failed_here_in_the_last_day_is_asked_not_installed_again() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-02T05:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let rec = json!({"version": "1.0.229", "at": "2026-12-02T04:00:00Z"});
        assert!(failed_within_a_day(&rec, "1.0.229", now));
        assert!(!failed_within_a_day(&rec, "1.0.230", now), "a newer version is tried again");
        assert!(!failed_within_a_day(&json!({"version": "1.0.229", "at": "2026-12-01T04:00:00Z"}), "1.0.229", now), "a day later");
        assert!(!failed_within_a_day(&json!({}), "1.0.229", now));
    }
}
