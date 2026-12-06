// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Arc, Mutex};
use std::process::Command;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::thread;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

use tauri::{Manager, RunEvent, WindowEvent, WebviewWindowBuilder, WebviewUrl};
use tauri::webview::{PageLoadEvent, Url as TauriUrl};
use tauri_plugin_shell::process::{CommandChild, CommandEvent};
use tauri_plugin_shell::ShellExt;
use tauri_plugin_log::{Builder as LogBuilder, Target, TargetKind};
use tauri_plugin_updater::UpdaterExt;
use log::{info, error, warn, debug};
use serde::{Serialize, Deserialize};
use reqwest::blocking::Client;

mod store_log;
mod offline_db;
mod shadow;
mod billing_pause;
mod front_door;
mod rust_sync;
mod offline_answers;
mod offline_bills;
mod offline_actions;
mod direct;
mod port_guard;
mod update_relaunch;
mod remote;
mod remote_screen;
mod remote_tools;
mod remote_window;
mod startup_update;

/// A fresh random key each start: proves to the local Python backend that a session request comes from the front door.
/// 32 random bytes from SQLite's randomness (seeded from the operating system's secure random source).
fn one_time_key() -> String {
    rusqlite::Connection::open_in_memory()
        .and_then(|c| c.query_row("SELECT lower(hex(randomblob(32)))", [], |r| r.get::<_, String>(0)))
        .unwrap_or_else(|_| {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(format!("{:?}|{}|{:?}", SystemTime::now(), std::process::id(), std::time::Instant::now()).as_bytes());
            hex::encode(h.finalize())
        })
}

/// Where the Python backend answers: 8080 normally, 8081 when the Rust front door holds 8080 (front_door.rs).
static BACKEND_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(8080);
static FRONT_KEY: std::sync::LazyLock<String> = std::sync::LazyLock::new(one_time_key);

/// Where siri-api is: https://api.ifleon.com. `SIRI_API_BASE` points a TEST copy of the app at a local siri-api
/// (store PCs never set it).
pub fn siri_api_base() -> &'static str {
    static BASE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| {
        let v = std::env::var("SIRI_API_BASE").ok().map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            .unwrap_or_else(|| "https://api.ifleon.com".to_string());
        Box::leak(v.into_boxed_str())
    });
    *BASE
}

/// The Python backend's "please stop" address (used before an update installs).
pub fn backend_shutdown_url() -> String {
    backend_url("/api/shutdown")
}

fn backend_url(path: &str) -> String {
    format!("http://localhost:{}{}", BACKEND_PORT.load(std::sync::atomic::Ordering::Relaxed), path)
}

#[cfg(target_os = "windows")]
use webview2_com::{
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_16, ICoreWebView2Environment6, ICoreWebView2PrintSettings2,
        COREWEBVIEW2_PRINT_STATUS_SUCCEEDED,
        COREWEBVIEW2_PRINT_STATUS_PRINTER_UNAVAILABLE, COREWEBVIEW2_PRINT_STATUS_OTHER_ERROR,
    },
    PrintCompletedHandler,
};
#[cfg(target_os = "windows")]
use windows_core::Interface;
#[cfg(target_os = "windows")]
use windows::core::PCWSTR;

#[derive(Clone, Serialize, Deserialize)]
struct UpdateInfo {
    available: bool,
    version: String,
    current_version: String,
    notes: String,
    date: String,
}

// ============================================================================
// UPDATER COMMANDS
// ============================================================================

#[tauri::command]
async fn check_for_updates(app_handle: tauri::AppHandle) -> Result<String, String> {
    info!("Checking for updates...");
    match app_handle.updater() {
        Ok(updater) => {
            match updater.check().await {
                Ok(Some(update)) => {
                    info!("Update available: {:?}", update.version);
                    Ok(format!("Update available: {}", update.version))
                }
                Ok(None) => {
                    info!("No update available.");
                    Ok("No update available.".to_string())
                }
                Err(e) => {
                    error!("Failed to check for updates: {}", e);
                    Err(format!("Failed to check for updates: {}", e))
                }
            }
        }
        Err(e) => {
            error!("Failed to get updater: {}", e);
            Err(format!("Failed to get updater: {}", e))
        }
    }
}

#[tauri::command]
async fn install_update(app_handle: tauri::AppHandle) -> Result<String, String> {
    info!("Installing update...");
    match app_handle.updater() {
        Ok(updater) => {
            match updater.check().await {
                Ok(Some(update)) => {
                    info!("Update found, downloading and installing...");
                    let mut downloaded = 0;
                    match update.download_and_install(
                        |chunk_length, content_length| {
                            downloaded += chunk_length;
                            info!("Downloaded {} from {:?}", downloaded, content_length);
                        },
                        || {
                            info!("Download finished");
                        },
                    ).await {
                        Ok(_) => {
                            info!("Update installed successfully. Restart required.");
                            Ok("Update installed. Please restart the app.".to_string())
                        }
                        Err(e) => {
                            error!("Failed to download/install update: {}", e);
                            Err(format!("Failed to download/install update: {}", e))
                        }
                    }
                }
                Ok(None) => {
                    info!("No update available to install.");
                    Ok("No update available to install.".to_string())
                }
                Err(e) => {
                    error!("Failed to check for updates: {}", e);
                    Err(format!("Failed to check for updates: {}", e))
                }
            }
        }
        Err(e) => {
            error!("Failed to get updater: {}", e);
            Err(format!("Failed to get updater: {}", e))
        }
    }
}

/// The screen calls this after the update is downloaded and right before it is installed: stops the Python backend
/// and starts the helper that reopens the app once the installer is done (update_relaunch.rs).
#[tauri::command]
async fn prepare_update_install(version: String) -> Result<(), String> {
    let python_running = !direct::is_direct();
    let url = backend_url("/api/shutdown");
    tauri::async_runtime::spawn_blocking(move || update_relaunch::prepare(&version, &url, python_running))
        .await
        .map_err(|e| e.to_string())
}

// ============================================================================
// ? PRINT COMMAND ? WebView2 Native ICoreWebView2_16::Print()
// ============================================================================
//
// HOW THIS WORKS (Windows only):
//   1. Write HTML to a temp file
//   2. Create a hidden WebView2 window and load that file
//   3. After render, call ICoreWebView2_16::Print() with print settings:
//      - Exact printer name
//      - Exact copy count
//   4. Close the window silently
//
// This uses the exact same Blink engine as the app preview and does not show
// any dialog or require extra tools.
// ============================================================================

/// The words a print would put on paper: the HTML minus <style>/<script> blocks and tags.
fn print_visible_text(html: &str) -> String {
    let mut out = String::new();
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    while i < html.len() {
        let rest = &lower[i..];
        if rest.starts_with("<style") || rest.starts_with("<script") {
            let close = if rest.starts_with("<style") { "</style>" } else { "</script>" };
            i += rest.find(close).map(|p| p + close.len()).unwrap_or(rest.len());
        } else if rest.starts_with('<') {
            i += rest.find('>').map(|p| p + 1).unwrap_or(rest.len());
            out.push(' ');
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            out.push_str(&html[i..i + end]);
            i += end;
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One store-log line per print, so "the print came out blank" can be told apart:
/// little or no text sent = our side; text sent and Windows said printed = printer / paper side.
fn print_log_line(html: &str, printer_name: &str, copies: u32, paper_size: Option<&str>, result: &Result<String, String>) -> (&'static str, String) {
    let text = print_visible_text(html);
    let bill = text.split_whitespace().find(|w| w.starts_with("INV-")).unwrap_or("-");
    let words = text.split_whitespace().count();
    let printer = if printer_name.is_empty() { "system default" } else { printer_name };
    let what = format!(
        "bill={} printer='{}' paper={} copies={} html={}B text={} words{}",
        bill, printer, paper_size.unwrap_or("Thermal 80mm"), copies, html.len(), words,
        if words < 15 { " (LOOKS EMPTY)" } else { "" },
    );
    match result {
        Ok(done) => (if words < 15 { "warn" } else { "info" }, format!("print sent: {} -> {}", what, done)),
        Err(e) => ("warn", format!("print FAILED: {} -> {}", what, e)),
    }
}

#[tauri::command]
async fn print_html_native(
    app_handle: tauri::AppHandle,
    html: String,
    printer_name: String,
    copies: u32,
    paper_size: Option<String>,
) -> Result<String, String> {
    let (html_for_log, printer_for_log, paper_for_log) = (html.clone(), printer_name.clone(), paper_size.clone());
    let result = print_html_native_inner(app_handle, html, printer_name, copies, paper_size).await;
    let (level, line) = print_log_line(&html_for_log, &printer_for_log, copies, paper_for_log.as_deref(), &result);
    crate::store_log::event(level, "print", &line);
    result
}

async fn print_html_native_inner(
    app_handle: tauri::AppHandle,
    html: String,
    printer_name: String,
    copies: u32,
    paper_size: Option<String>,
) -> Result<String, String> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (html, printer_name, copies, paper_size);
        return Err("print_html_native is only supported on Windows.".to_string());
    }

    #[cfg(target_os = "windows")]
    {
    info!("??? [print_html_native] Starting WebView2 native print job...");
    info!("   Printer   : {}", if printer_name.is_empty() { "System Default" } else { &printer_name });
    info!("   Copies    : {}", copies);
    info!("   Paper     : {}", paper_size.as_deref().unwrap_or("Thermal 80mm"));
    info!("   HTML len  : {}", html.len());

    let copies = copies.max(1);

    // ?? Step 1: Write HTML to temp file ?????????????????????????????????????
    let temp_dir = std::env::temp_dir();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let temp_html = temp_dir.join(format!("siri_invoice_{}.html", ts));

    fs::write(&temp_html, html.as_bytes())
        .map_err(|e| format!("Failed to write temp HTML: {}", e))?;

    let html_url = TauriUrl::from_file_path(&temp_html)
        .map_err(|_| "Failed to convert temp file path to URL".to_string())?;
    info!("?? Temp HTML: {}", html_url.as_str());

    // ?? Step 2: Resolve printer name ???????????????????????????????????????
    // If no printer specified, get the system default via PowerShell so we
    // can pass it explicitly to WebView2.
    let resolved_printer = if printer_name.is_empty() {
        info!("?? No printer specified ? resolving system default...");
        let ps_out = Command::new("powershell")
            .args(&[
                "-NonInteractive",
                "-ExecutionPolicy", "Bypass",
                "-Command",
                "(Get-CimInstance -ClassName Win32_Printer -Filter 'Default=True').Name",
            ])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();

        if ps_out.is_empty() {
            return Err("Could not determine system default printer. Please select a printer manually.".to_string());
        }
        info!("? System default printer: {}", ps_out);
        ps_out
    } else {
        printer_name.clone()
    };

    // Keep a copy of the system default for fallback attempts.
    let system_default_printer = {
        let ps_out = Command::new("powershell")
            .args(&[
                "-NonInteractive",
                "-ExecutionPolicy", "Bypass",
                "-Command",
                "(Get-CimInstance -ClassName Win32_Printer -Filter 'Default=True').Name",
            ])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        ps_out
    };

    let printer_candidates: Vec<String> = if !system_default_printer.is_empty()
        && system_default_printer != resolved_printer
    {
        vec![resolved_printer.clone(), system_default_printer.clone()]
    } else {
        vec![resolved_printer.clone()]
    };

    // ?? Step 3: Open hidden WebView2 window and wait for load ???????????????
    let (page_tx, page_rx) = std::sync::mpsc::channel::<()>();
    let window_label = format!("print-{}", ts);
    let print_window = WebviewWindowBuilder::new(
        &app_handle,
        window_label,
        WebviewUrl::External(html_url),
    )
    .title("print")
    .visible(false)
    .focused(false)
    .focusable(false)
    .resizable(false)
    .decorations(false)
    .on_page_load(move |_window, payload| {
        if payload.event() == PageLoadEvent::Finished {
            let _ = page_tx.send(());
        }
    })
    .build()
    .map_err(|e| format!("Failed to create print webview: {}", e))?;

    let page_loaded = tauri::async_runtime::spawn_blocking(move || {
        page_rx.recv_timeout(Duration::from_secs(10))
    })
    .await
    .map_err(|e| format!("Print webview load wait failed: {}", e))?;

    if page_loaded.is_err() {
        let _ = print_window.close();
        let _ = fs::remove_file(&temp_html);
        return Err("Print webview did not finish loading in time.".to_string());
    }

    // Small delay for fonts/layout to settle
    thread::sleep(Duration::from_millis(250));

    // ?? Step 4: Call ICoreWebView2_16::Print() with exact settings ??????????
    let (print_tx, print_rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let printer_for_settings = resolved_printer.clone();
    let printer_candidates = printer_candidates.clone();

    let with_webview_result = print_window.with_webview(move |webview| {
        let result: Result<String, String> = (|| unsafe {
            let controller = webview.controller();
            let core = controller
                .CoreWebView2()
                .map_err(|e| format!("CoreWebView2() failed: {}", e))?;
            let core16: ICoreWebView2_16 = core
                .cast()
                .map_err(|e| format!("ICoreWebView2_16 not available: {}", e))?;

            let env6: ICoreWebView2Environment6 = webview
                .environment()
                .cast()
                .map_err(|e| format!("ICoreWebView2Environment6 not available: {}", e))?;
            let print_settings = env6
                .CreatePrintSettings()
                .map_err(|e| format!("CreatePrintSettings failed: {}", e))?;

            // Base print settings
            let _ = print_settings.SetShouldPrintBackgrounds(true);
            let _ = print_settings.SetShouldPrintHeaderAndFooter(false);

            // Extended print settings (required for printer + copies)
            let settings2: ICoreWebView2PrintSettings2 = print_settings
                .cast()
                .map_err(|e| format!("ICoreWebView2PrintSettings2 not available: {}", e))?;
            // WebView2 Print sometimes ignores Copies; we loop prints per copy
            // and keep Copies = 1 to ensure consistent behavior.
            settings2
                .SetCopies(1)
                .map_err(|e| format!("SetCopies failed: {}", e))?;

            for candidate_printer in printer_candidates.iter() {
                let printer_wide = Arc::new(
                    candidate_printer
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect::<Vec<u16>>(),
                );
                let printer_pcw = PCWSTR::from_raw(printer_wide.as_ptr());
                settings2
                    .SetPrinterName(printer_pcw)
                    .map_err(|e| format!("SetPrinterName failed: {}", e))?;

                let mut success_count = 0u32;
                for copy_num in 1..=copies {
                    let status_cell = Arc::new(Mutex::new(COREWEBVIEW2_PRINT_STATUS_OTHER_ERROR));
                    let printer_wide_keepalive = Arc::clone(&printer_wide);
                    let status_cell_inner = Arc::clone(&status_cell);
                    let core16_inner = core16.clone();
                    let print_settings_inner = print_settings.clone();

                    let print_result = PrintCompletedHandler::wait_for_async_operation(
                        Box::new(move |handler| {
                            unsafe {
                                core16_inner
                                    .Print(&print_settings_inner, &handler)
                                    .map_err(webview2_com::Error::from)?;
                            }
                            Ok(())
                        }),
                        Box::new(move |result, status| {
                            let _keepalive = printer_wide_keepalive;
                            if let Ok(mut guard) = status_cell_inner.lock() {
                                *guard = status;
                            }
                            result
                        }),
                    );

                    match print_result {
                        Ok(()) if *status_cell.lock().unwrap() == COREWEBVIEW2_PRINT_STATUS_SUCCEEDED => {
                            success_count += 1;
                        }
                        Ok(()) if *status_cell.lock().unwrap() == COREWEBVIEW2_PRINT_STATUS_PRINTER_UNAVAILABLE => {
                            // Try next printer candidate (system default fallback)
                            success_count = 0;
                            break;
                        }
                        Ok(()) => {
                            return Err(format!(
                                "Print failed with status {:?} on copy {}/{}.",
                                *status_cell.lock().unwrap(),
                                copy_num,
                                copies
                            ));
                        }
                        Err(e) => {
                            return Err(format!("Print failed on copy {}/{}: {}", copy_num, copies, e));
                        }
                    }

                    if copy_num < copies {
                        thread::sleep(Duration::from_millis(1000));
                    }
                }

                if success_count == copies {
                    return Ok(candidate_printer.clone());
                }
            }

            Err(format!(
                "Printer unavailable: '{}'",
                printer_for_settings
            ))
        })();

        let _ = print_tx.send(result);
    });

    if let Err(e) = with_webview_result {
        let _ = print_window.close();
        let _ = fs::remove_file(&temp_html);
        return Err(format!("Failed to access WebView2: {}", e));
    }

    let print_status = tauri::async_runtime::spawn_blocking(move || {
        print_rx.recv_timeout(Duration::from_secs(15))
    })
    .await
    .map_err(|e| format!("Print completion wait failed: {}", e))?;

    // ?? Step 5: Cleanup temp file + close window ???????????????????????????
    let _ = print_window.close();
    let _ = fs::remove_file(&temp_html);

    // ?? Step 6: Return result ??????????????????????????????????????????????
    match print_status {
        Ok(Ok(used_printer)) => {
            let msg = format!(
                "Printed {} cop{} to '{}'",
                copies,
                if copies == 1 { "y" } else { "ies" },
                used_printer
            );
            info!("? {}", msg);
            Ok(msg)
        }
        Ok(Err(err)) => {
            error!("? {}", err);
            Err(err)
        }
        Err(_) => {
            let msg = "Print did not complete in time.".to_string();
            error!("? {}", msg);
            Err(msg)
        }
    }
    }
}

#[tauri::command]
async fn list_printers_native() -> Result<Vec<String>, String> {
    info!("🖨️ [list_printers_native] Listing printers...");

    let mut list_cmd = Command::new("powershell");
    list_cmd.args(&[
        "-NonInteractive",
        "-WindowStyle", "Hidden",
        "-ExecutionPolicy", "Bypass",
        "-Command",
        "Get-Printer | Select-Object -ExpandProperty Name | ConvertTo-Json",
    ]);
    #[cfg(target_os = "windows")]
    list_cmd.creation_flags(0x08000000);
    let output = list_cmd.output()
        .map_err(|e| format!("Failed to list printers: {}", e))?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    info!("📋 Printers JSON: {}", stdout.trim());

    // Parse JSON — could be array or single string
    let printers: Vec<String> = if stdout.trim().starts_with('[') {
        serde_json::from_str(stdout.trim())
            .unwrap_or_default()
    } else if stdout.trim().starts_with('"') {
        // Single printer returned as plain string
        serde_json::from_str::<String>(stdout.trim())
            .map(|s| vec![s])
            .unwrap_or_default()
    } else {
        stdout.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    };

    info!("✅ Found {} printers", printers.len());
    Ok(printers)
}


/// Called by the frontend once the user is signed in and the store is known, so every
/// log line is tagged with the store and uploads to the VPS are enabled.
#[tauri::command]
fn set_log_context(api_base: Option<String>, log_key: String, store_id: String, store_name: String) {
    store_log::set_context(api_base, log_key, store_id, store_name);
}

/// Lets the frontend write a line into the same store-events log (bills queued, sync results, errors).
#[tauri::command]
fn write_store_log(level: String, category: String, message: String) {
    store_log::event(&level, &category, &message);
}

/// Shadow mode: the cashier screen reports a scan and the product Flask found; Rust looks the
/// same barcode up in its own database and logs whether they agree. Changes nothing the user sees.
/// Is billing paused at this store (an audit is running and the admin paused it)? The page polls
/// this and shows a blocking dialog while it is true. Answers come from siri-api every ~30 s.
#[tauri::command]
fn get_billing_pause() -> billing_pause::PauseInfo {
    billing_pause::current()
}

#[tauri::command]
async fn shadow_barcode_check(barcode: String, flask_product_id: Option<String>) {
    shadow::check_barcode(&barcode, flask_product_id.as_deref());
}

fn main() {
    let child_handle: Arc<Mutex<Option<CommandChild>>> = Arc::new(Mutex::new(None));

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(w) = app.get_webview_window("startup").filter(|_| !startup_update::is_done()) {
                let _ = w.set_focus();
                return;
            }
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        // ✅ tauri-plugin-printer-v2 REMOVED — replaced with native print_html_native command
        // which needs NO external tools (no wkhtmltopdf) and supports N copies directly
        .plugin(
            LogBuilder::new()
                .targets([
                    Target::new(TargetKind::Stdout),
                    Target::new(TargetKind::Folder {
                        path: PathBuf::from("logs"),
                        file_name: Some("siri-billing-app.log".into()),
                    }),
                    Target::new(TargetKind::Webview),
                ])
                .level(log::LevelFilter::Debug)
                .max_file_size(10_000_000)
                .build(),
        )
        .plugin(tauri_plugin_shell::init())
        .invoke_handler(tauri::generate_handler![
            check_for_updates,
            install_update,
            prepare_update_install,
            remote::remote_respond,
            remote::remote_end,
            remote_tools::remote_chat,
            remote_window::remote_window_state,
            remote_window::remote_window_close,
            startup_update::startup_state,
            startup_update::startup_skip,
            startup_update::startup_install,
            print_html_native,      // ✅ NEW
            list_printers_native,   // ✅ NEW
            set_log_context,
            write_store_log,
            shadow_barcode_check,
            get_billing_pause,
        ])
        .setup({
            let child_handle = Arc::clone(&child_handle);
            move |app| {
                if let Err(e) = cleanup_old_logs(app.app_handle()) {
                    eprintln!("⚠️ Failed to cleanup old logs: {}", e);
                }

                info!("=================================================");
                info!("🚀 Siri Billing App Starting");
                info!("=================================================");
                info!("📦 App version: {}", app.package_info().version);
                info!("🔧 Bundle identifier: {}", app.config().identifier);

                let app_data_dir = app.path().app_data_dir()
                    .unwrap_or_else(|_| PathBuf::from("unknown"));
                info!("📂 App data directory: {:?}", app_data_dir);
                info!("📝 Logs directory: {:?}", app_data_dir.join("logs"));

                store_log::init(app_data_dir.join("logs"), app.package_info().version.to_string());
                store_log::event("info", "app", &format!("app started version={}", app.package_info().version));
                store_log::start_background();
                // updates before the billing screen: a small window checks/downloads/asks first; the billing window
                // (hidden at start, tauri.conf.json) opens when it is done (startup_update.rs)
                startup_update::begin(app.app_handle(), app_data_dir.clone());
                shadow::start(app_data_dir.clone());
                // The Flask sidecar keeps its data in `data/` next to the exe and reads this file
                // before creating a bill (see backend/utils/billing_pause.py).
                if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
                    billing_pause::start(exe_dir.join("data").join("billing-pause.json"));
                }

                // Rust offline mode, milestone 1: with the store's `rust_front` switch on, Rust takes :8080 (where every
                // screen calls) and the Python backend moves behind it to :8081. Off (the default): nothing changes.
                let use_front_door = std::env::current_exe().ok()
                    .and_then(|p| p.parent().map(|d| d.join("data").join("siri_switches.json")))
                    .map(|py| front_door::wanted(&py, &front_door::own_decision_file(&app_data_dir)))
                    .unwrap_or(false);
                // A stale copy of this app (e.g. the old version left running by an update) must not keep :8080.
                // Done before the front door and the backend start, so neither meets it.
                port_guard::close_orphan_backends();
                if port_guard::free_port(front_door::FRONT_PORT, use_front_door) > 0 {
                    store_log::event("warn", "front", "a stale copy was holding :8080 and was closed");
                }
                if use_front_door {
                    BACKEND_PORT.store(front_door::BACKEND_PORT_BEHIND, std::sync::atomic::Ordering::Relaxed);
                    offline_answers::set_front_key(FRONT_KEY.clone());
                    offline_answers::start_watch(siri_api_base());
                    front_door::start(front_door::FRONT_PORT, front_door::BACKEND_PORT_BEHIND);
                    // piece 2: Rust's own database, copied from siri-api every 5 minutes
                    if let Some(py_data) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("data"))) {
                        rust_sync::start(py_data.clone());
                        // piece 4: offline bills are numbered and queued by Rust, and sent through siri-api when online
                        offline_answers::set_python_dir(py_data.clone());
                        offline_bills::start_replay(py_data.clone(), siri_api_base());
                        // piece 6: with `rust_direct` on too, Rust talks to siri-api itself and Python is not started,
                        // unless Python's own offline queues still hold work from before (Python must send it first)
                        let own = front_door::own_decision_file(&app_data_dir);
                        // Was paused 2026-11-26 (Nellore): direct mode sent no CORS headers, so the screens' browser
                        // blocked every answer. Fixed in front_door.rs (every answer carries CORS); the store switch
                        // `rust_direct` decides again.
                        const DIRECT_MODE_ALLOWED: bool = true;
                        if DIRECT_MODE_ALLOWED && front_door::direct_wanted(&py_data.join("siri_switches.json"), &own) {
                            if direct::python_has_queued_work(&py_data) {
                                store_log::event("warn", "direct",
                                                 "rust_direct is on, but the Python side still has queued work: starting Python this time");
                            } else {
                                direct::start(siri_api_base(), own);
                            }
                        }
                    }
                }
                let mode = if direct::is_direct() { "rust direct (no python)" }
                           else if use_front_door { "rust front door" } else { "python only" };
                store_log::event("info", "front", &format!("mode={mode}"));
                // remote help: this PC checks siri-api for an admin asking to connect (remote.rs)
                remote::start(app.app_handle().clone());

                info!("=================================================");
                info!("🔄 Updater Configuration");
                info!("=================================================");
                info!("✅ Updater plugin initialized successfully");

                let handle = app.app_handle();

                info!("=================================================");
                info!("🔌 Starting Backend Sidecar");
                info!("=================================================");

                // Guard against a second backend process: whether this is a
                // duplicate launch that slipped past single-instance (e.g. a
                // rapid double-click race) or a leftover orphan from a prior
                // crash, spawning another Siribilling-backend.exe on top of a
                // live one causes two writers to hit the same local JSON files
                // (bills/products/inventory) with no cross-process locking,
                // which can corrupt them. So before spawning, check if a
                // backend is already answering on :8080; if so, reuse it
                // instead of starting a duplicate.
                let backend_already_running = Client::builder()
                    .timeout(Duration::from_millis(800))
                    .build()
                    .ok()
                    .and_then(|c| c.get(&backend_url("/api/health")).send().ok())
                    .map(|r| r.status().is_success())
                    .unwrap_or(false);

                if direct::is_direct() {
                    info!("✅ Rust direct mode: the Python backend is not started.");
                } else if backend_already_running {
                    info!("✅ Backend already running and healthy on :8080 — reusing it, not spawning a duplicate.");
                } else {
                    let cmd = handle.shell().sidecar("Siribilling-backend")?
                        .env("SIRI_BACKEND_PORT", BACKEND_PORT.load(std::sync::atomic::Ordering::Relaxed).to_string())
                        .env("SIRI_FRONT_KEY", if BACKEND_PORT.load(std::sync::atomic::Ordering::Relaxed) == front_door::BACKEND_PORT_BEHIND { FRONT_KEY.as_str() } else { "" });
                    let (mut rx, command_child) = cmd.spawn()?;
                    let pid = command_child.pid();

                    info!("✅ Backend spawned successfully");
                    info!("🆔 Process ID: {}", pid);
                    store_log::event("info", "sidecar", &format!("backend started pid={}", pid));

                    *child_handle.lock().unwrap() = Some(command_child);

                    let child_handle_clone = Arc::clone(&child_handle);
                    tauri::async_runtime::spawn(async move {
                        while let Some(event) = rx.recv().await {
                            match event {
                                CommandEvent::Stdout(line) => {
                                    let output = String::from_utf8_lossy(&line);
                                    info!("🔵 [Backend] {}", output.trim());
                                }
                                CommandEvent::Stderr(line) => {
                                    let output = String::from_utf8_lossy(&line);
                                    error!("🔴 [Backend] {}", output.trim());
                                }
                                CommandEvent::Error(err) => {
                                    error!("❌ [Backend] Error: {}", err);
                                    store_log::event("error", "sidecar", &format!("backend error: {}", err));
                                }
                                CommandEvent::Terminated(payload) => {
                                    warn!("⚠️ [Backend] Terminated with code: {:?}", payload.code);
                                    store_log::event("error", "sidecar", &format!("backend terminated code={:?}", payload.code));
                                }
                                _ => {}
                            }
                        }

                        let _ = child_handle_clone.lock().unwrap().take();
                        warn!("🛑 Backend sidecar process ended");
                    });
                }

                let main_win = app.get_webview_window("main").unwrap();

                #[cfg(debug_assertions)]
                {
                    info!("🔧 Opening DevTools...");
                    main_win.open_devtools();
                }

                let child_handle_clone = Arc::clone(&child_handle);
                main_win.on_window_event(move |event| {
                    match event {
                        WindowEvent::CloseRequested { .. } => {
                            info!("=================================================");
                            info!("🚪 Window Close Requested - Initiating Graceful Shutdown");
                            store_log::event("info", "app", "window close requested, shutting down");
                            info!("=================================================");

                            if let Some(child) = child_handle_clone.lock().unwrap().as_ref() {
                                let pid = child.pid();
                                info!("📡 Sending graceful shutdown request to backend PID: {}", pid);
                                
                                let client = Client::builder()
                                    .timeout(Duration::from_secs(5))
                                    .build()
                                    .unwrap_or_else(|_| Client::new());
                                    
                                match client.post(&backend_url("/api/shutdown"))
                                    .body("shutdown from tauri")
                                    .send() {
                                        Ok(response) => {
                                            info!("✅ Backend shutdown signal sent: HTTP {}", response.status());
                                        }
                                        Err(e) => {
                                            warn!("⚠️ Failed to send shutdown signal: {}", e);
                                        }
                                }
                            }

                            info!("⏳ Waiting 5 seconds for backend graceful shutdown...");
                            thread::sleep(Duration::from_secs(5));

                            if let Some(child) = child_handle_clone.lock().unwrap().take() {
                                let pid = child.pid();
                                info!("🔄 Force terminating backend process (PID: {})", pid);
                                
                                #[cfg(target_os = "windows")]
                                {
                                    let _ = Command::new("taskkill")
                                        .args(&["/PID", &pid.to_string(), "/T", "/F"])
                                        .status();
                                }
                                
                                #[cfg(not(target_os = "windows"))]
                                {
                                    let _ = Command::new("kill")
                                        .args(&["-9", &pid.to_string()])
                                        .status();
                                }
                                
                                info!("✅ Backend force terminated");
                            }
                        }
                        WindowEvent::Focused(focused) => {
                            if *focused {
                                debug!("🔍 Window focused");
                            } else {
                                debug!("🔍 Window unfocused");
                            }
                        }
                        _ => {}
                    }
                });

                info!("=================================================");
                info!("✅ Tauri Setup Complete");
                info!("=================================================");

                Ok(())
            }
        })
        .build(tauri::generate_context!())
        .expect("error building app")
        .run({
            let child_handle = Arc::clone(&child_handle);
            move |_app_handle, event| {
                match event {
                    RunEvent::Exit => {
                        info!("=================================================");
                        info!("🚪 App Exit Event - Final Cleanup");
                        info!("=================================================");

                        if let Some(child) = child_handle.lock().unwrap().take() {
                            let pid = child.pid();
                            info!("🔄 Final cleanup of backend process (PID: {})", pid);
                            
                            #[cfg(target_os = "windows")]
                            {
                                let _ = Command::new("taskkill")
                                    .args(&["/PID", &pid.to_string(), "/T", "/F"])
                                    .status();
                            }
                            
                            #[cfg(not(target_os = "windows"))]
                            {
                                let _ = Command::new("kill")
                                    .args(&["-9", &pid.to_string()])
                                    .status();
                            }
                            
                            info!("✅ Final cleanup complete");
                        }

                        info!("=================================================");
                    }
                    RunEvent::ExitRequested { .. } => {
                        info!("🚪 Exit requested");
                    }
                    _ => {}
                }
            }
        });
}

/// Prune old log files on startup. This used to delete EVERY .log file on each
/// launch, which would wipe the store-events history we ship to the VPS; now it
/// only removes files older than 14 days.
fn cleanup_old_logs(app_handle: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let app_data_dir = app_handle.path().app_data_dir()?;
    let logs_dir = app_data_dir.join("logs");

    if logs_dir.exists() {
        println!("🧹 Pruning logs older than 14 days in: {:?}", logs_dir);
        store_log::prune_old(&logs_dir, 14);
    } else {
        println!("📁 Logs directory doesn't exist yet, will be created");
    }

    Ok(())
}

#[cfg(test)]
mod key_tests {
    #[test]
    fn the_one_time_key_is_64_hex_characters_and_never_the_same_twice() {
        let (a, b) = (super::one_time_key(), super::one_time_key());
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}

#[cfg(test)]
mod print_log_tests {
    #[test]
    fn a_print_log_line_tells_a_full_bill_from_an_empty_one() {
        let full = r#"<html><head><style>.x{color:red}</style></head><body><h1>Siri Arts</h1>
            <p>Invoice INV-KNLS-061220260004</p><table><tr><td>Bangle</td><td>Qty 1</td><td>450.00</td></tr>
            <tr><td>Chain</td><td>Qty 2</td><td>900.00</td></tr></table><p>Total 1350.00 Thank you visit again</p></body></html>"#;
        let (level, line) = super::print_log_line(full, "", 2, Some("Thermal 80mm"), &Ok("Printed 2 copies to 'POS-80'".into()));
        assert_eq!(level, "info");
        assert!(line.contains("bill=INV-KNLS-061220260004") && line.contains("printer='system default'"), "{line}");
        assert!(!line.contains("LOOKS EMPTY") && !line.contains("color"), "{line}");

        let empty = "<html><head><style>body{margin:0}</style></head><body><div></div></body></html>";
        let (level, line) = super::print_log_line(empty, "POS-80", 1, None, &Ok("Printed 1 copy to 'POS-80'".into()));
        assert_eq!(level, "warn");
        assert!(line.contains("text=0 words (LOOKS EMPTY)"), "{line}");

        let (level, line) = super::print_log_line(full, "POS-80", 2, None, &Err("Printer unavailable: 'POS-80'".into()));
        assert_eq!(level, "warn");
        assert!(line.starts_with("print FAILED") && line.contains("Printer unavailable"), "{line}");
    }
}

#[cfg(test)]
mod acl_tests {
    use std::path::Path;

    fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                files(&p, out);
            } else if p.extension().map(|x| x == "ts" || x == "tsx").unwrap_or(false) {
                out.push(p);
            }
        }
    }

    /// 1.0.224-1.0.226 called `prepare_update_install` with no ACL permission: Tauri refused it silently and the
    /// "reopen after update" helper never ran. Every command the screens invoke must be allowed by a permission that
    /// a capability grants.
    #[test]
    fn every_command_the_screens_invoke_is_allowed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut sources = Vec::new();
        for d in ["../app", "../components", "../lib", "../hooks"] {
            files(&root.join(d), &mut sources);
        }
        let mut invoked = std::collections::BTreeSet::new();
        for f in sources {
            let text = std::fs::read_to_string(&f).unwrap_or_default();
            for part in text.split("invoke").skip(1) {
                let rest = part.trim_start_matches(|c: char| c == '<' || c.is_alphanumeric() || c == '>' || c == '_' || c == '[' || c == ']');
                let Some(rest) = rest.strip_prefix('(') else { continue };
                let rest = rest.trim_start();
                let Some(q) = rest.chars().next().filter(|c| *c == '\'' || *c == '"') else { continue };
                if let Some(name) = rest[1..].split(q).next().filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_lowercase() || c == '_')) {
                    invoked.insert(name.to_string());
                }
            }
        }
        assert!(invoked.contains("prepare_update_install"), "the scan found {invoked:?}");
        let mut granted = String::new();
        for e in std::fs::read_dir(root.join("capabilities")).unwrap().flatten() {
            granted += &std::fs::read_to_string(e.path()).unwrap_or_default();
        }
        let mut perms = String::new();
        for e in std::fs::read_dir(root.join("permissions")).unwrap().flatten() {
            perms += &std::fs::read_to_string(e.path()).unwrap_or_default();
        }
        for cmd in invoked {
            let allowed = perms.split("[[permission]]").any(|block| {
                block.contains(&format!("\"{cmd}\"")) && block.lines().find_map(|l| l.trim().strip_prefix("identifier = \""))
                    .and_then(|id| id.split('"').next())
                    .map(|id| granted.contains(&format!("\"{id}\"")))
                    .unwrap_or(false)
            });
            assert!(allowed, "the screens invoke `{cmd}` but no granted permission allows it (permissions/*.toml + capabilities/*.json)");
        }
    }
}
