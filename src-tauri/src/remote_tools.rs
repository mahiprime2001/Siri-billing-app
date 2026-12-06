//! Remote help tools: everything besides the picture and the live mouse/keyboard, on the data channel `tools`
//! (JSON text messages, both ways). Only exists inside a session the cashier allowed (remote.rs).
//!
//! From the admin:
//!   {"t":"keys","name":"ctrl+shift+esc"}      a shortcut the admin's browser cannot send (fixed list)
//!   {"t":"type","text":"..."}                 type text on this PC (a long serial number, a path, a password)
//!   {"t":"info"}                              -> {"t":"info", ...}  this PC: Windows, memory, disks, printers, app
//!   {"t":"printer","action":"test"|"clear"|"default","name":".."}  -> {"t":"printer", ok, message}
//!   {"t":"chat","text":".."}                  a message for the cashier (shown on the red bar)
//!   {"t":"quality","level":"fast"|"normal"|"sharp"}
//!   {"t":"screen","index":1}                  which monitor to show
//!   {"t":"file-start","id","name","size"} / {"t":"file-chunk","id","data":base64} / {"t":"file-end","id"}
//!                                             a file for this PC, saved in Downloads\Siri Remote
//!   {"t":"open-file","id"}                    show that file in Explorer
//! To the admin: {"t":"hello",screens,current,quality}, {"t":"chat","from":"store",..}, {"t":"file",id,ok,..}.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use serde_json::{json, Value};
use tauri::{Emitter, Manager};
use webrtc::data_channel::RTCDataChannel;

use crate::store_log;

/// 0 = fast (small, for a slow line), 1 = normal, 2 = sharp (full size, more data).
pub static QUALITY: AtomicU8 = AtomicU8::new(1);
const MAX_FILE: u64 = 500 * 1024 * 1024;

/// (largest picture width, pictures a second, bits a second) for a quality.
pub fn quality_settings(q: u8) -> (i32, f32, u32) {
    match q {
        0 => (1280, 8.0, 600_000),
        2 => (2560, 12.0, 3_000_000),
        _ => (crate::remote_screen::MAX_WIDTH, 10.0, 1_200_000),
    }
}

pub fn quality_name(q: u8) -> &'static str {
    match q {
        0 => "fast",
        2 => "sharp",
        _ => "normal",
    }
}

struct Incoming {
    id: String,
    path: PathBuf,
    file: std::fs::File,
    size: u64,
    got: u64,
}

static INCOMING: Mutex<Option<Incoming>> = Mutex::new(None);
static RECEIVED: Mutex<Vec<(String, PathBuf)>> = Mutex::new(Vec::new());
static CHANNEL: Mutex<Option<Arc<RTCDataChannel>>> = Mutex::new(None);

fn app_emit(event: &str, payload: Value) {
    if event == "remote-chat" {
        let s = |k: &str| payload.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        crate::remote_window::on_chat(&s("from"), &s("text"));
    }
    if let Some(app) = crate::remote::app() {
        let _ = app.emit(event, payload);
    }
}

/// A new session's tools channel (None when the session ends). Starts at normal quality on the main screen.
pub fn set_channel(ch: Option<Arc<RTCDataChannel>>) {
    if ch.is_some() {
        QUALITY.store(1, Ordering::Relaxed);
        crate::remote_screen::CURRENT_MONITOR.store(0, Ordering::Relaxed);
    } else {
        abort_incoming("the session ended");
    }
    if let Ok(mut c) = CHANNEL.lock() {
        *c = ch;
    }
}

pub async fn reply(v: Value) {
    let ch = CHANNEL.lock().ok().and_then(|c| c.clone());
    if let Some(ch) = ch {
        let _ = ch.send_text(v.to_string()).await;
    }
}

/// What the admin's window needs first: the screens and the quality.
pub fn hello() -> Value {
    let screens: Vec<Value> = crate::remote_screen::monitors().iter().enumerate()
        .map(|(i, m)| json!({"index": i, "width": m.width, "height": m.height, "primary": m.primary}))
        .collect();
    json!({"t": "hello", "screens": screens,
           "current": crate::remote_screen::CURRENT_MONITOR.load(Ordering::Relaxed),
           "quality": quality_name(QUALITY.load(Ordering::Relaxed)),
           "version": store_log::device_and_version().map(|d| d.1).unwrap_or_default()})
}

/// The cashier's chat reply (the remote-help window calls this).
#[tauri::command]
pub async fn remote_chat(text: String) -> Result<(), String> {
    let text: String = text.trim().chars().take(2000).collect();
    if text.is_empty() {
        return Ok(());
    }
    if CHANNEL.lock().map(|c| c.is_none()).unwrap_or(true) {
        return Err("No remote session".into());
    }
    reply(json!({"t": "chat", "from": "store", "text": text})).await;
    crate::remote_window::on_chat("store", &text);
    Ok(())
}

/// One message from the admin on the tools channel.
pub async fn on_message(v: Value) {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match v.get("t").and_then(Value::as_str).unwrap_or("") {
        "keys" => {
            let name = s("name");
            let ok = crate::remote_screen::press_shortcut(&name);
            store_log::event("info", "remote", &format!("shortcut {name}: {ok}"));
        }
        "type" => {
            let text = s("text");
            let n = tokio::task::spawn_blocking(move || crate::remote_screen::type_text(&text)).await.unwrap_or(0);
            store_log::event("info", "remote", &format!("typed {n} characters for the admin"));
        }
        "chat" => {
            let text: String = s("text").chars().take(2000).collect();
            if !text.is_empty() {
                app_emit("remote-chat", json!({"from": "admin", "text": text}));
            }
        }
        "quality" => {
            let q = match s("level").as_str() { "fast" => 0, "sharp" => 2, _ => 1 };
            QUALITY.store(q, Ordering::Relaxed);
            reply(hello()).await;
        }
        "screen" => {
            let i = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            if i < crate::remote_screen::monitors().len() {
                crate::remote_screen::CURRENT_MONITOR.store(i, Ordering::Relaxed);
            }
            reply(hello()).await;
        }
        "info" => {
            let info = tokio::task::spawn_blocking(pc_info).await.unwrap_or_else(|e| json!({"error": e.to_string()}));
            reply(json!({"t": "info", "info": info})).await;
        }
        "printer" => {
            let (action, name) = (s("action"), s("name"));
            let r = tokio::task::spawn_blocking(move || printer_action(&action, &name)).await
                .unwrap_or_else(|e| Err(e.to_string()));
            let (ok, message) = match r { Ok(m) => (true, m), Err(m) => (false, m) };
            store_log::event("info", "remote", &format!("printer {} {}: {ok} {message}", s("action"), s("name")));
            reply(json!({"t": "printer", "action": s("action"), "name": s("name"), "ok": ok, "message": message})).await;
        }
        "file-start" => {
            let r = start_file(&s("id"), &s("name"), v.get("size").and_then(Value::as_u64).unwrap_or(0));
            if let Err(e) = r {
                reply(json!({"t": "file", "id": s("id"), "ok": false, "message": e})).await;
            }
        }
        "file-chunk" => {
            if let Err(e) = add_chunk(&s("id"), &s("data")) {
                abort_incoming(&e);
                reply(json!({"t": "file", "id": s("id"), "ok": false, "message": e})).await;
            }
        }
        "file-end" => {
            match finish_file(&s("id")) {
                Ok(path) => {
                    let shown = path.display().to_string();
                    store_log::event("info", "remote", &format!("the admin sent a file: {shown}"));
                    app_emit("remote-chat", json!({"from": "system",
                        "text": format!("The admin sent you a file: {}", path.file_name().and_then(|n| n.to_str()).unwrap_or(""))}));
                    reply(json!({"t": "file", "id": s("id"), "ok": true, "path": shown})).await;
                }
                Err(e) => reply(json!({"t": "file", "id": s("id"), "ok": false, "message": e})).await,
            }
        }
        "open-file" => {
            let path = RECEIVED.lock().ok().and_then(|r| r.iter().find(|(id, _)| *id == s("id")).map(|x| x.1.clone()));
            if let Some(p) = path {
                let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.display())).spawn();
            }
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ files

/// A safe file name: no folders, no characters Windows refuses, not empty, not a reserved device name.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let mut out: String = cleaned.trim().trim_end_matches(['.', ' ']).chars().take(150).collect();
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4);
    if out.is_empty() || reserved {
        out = format!("file_{out}");
    }
    out
}

fn downloads() -> PathBuf {
    let base = crate::remote::app().and_then(|a| a.path().download_dir().ok())
        .or_else(|| std::env::var("USERPROFILE").ok().map(|u| PathBuf::from(u).join("Downloads")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("Siri Remote")
}

/// `dir\name`, or `dir\name (2)` ... when it is taken.
pub fn free_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..1000).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// Where a file is written while it arrives (`x.exe` -> `x.exe.part`).
fn part_of(p: &std::path::Path) -> PathBuf {
    let mut s = p.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

fn start_file(id: &str, name: &str, size: u64) -> Result<(), String> {
    if id.is_empty() {
        return Err("no file id".into());
    }
    if size > MAX_FILE {
        return Err(format!("the file is too big (at most {} MB)", MAX_FILE / 1024 / 1024));
    }
    abort_incoming("another file started");
    let dir = downloads();
    std::fs::create_dir_all(&dir).map_err(|e| format!("could not make {}: {e}", dir.display()))?;
    let path = free_path(&dir, &safe_name(name));
    let file = std::fs::File::create(part_of(&path)).map_err(|e| format!("could not save: {e}"))?;
    if let Ok(mut g) = INCOMING.lock() {
        *g = Some(Incoming { id: id.to_string(), path, file, size, got: 0 });
    }
    Ok(())
}

fn add_chunk(id: &str, data: &str) -> Result<(), String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| "a broken piece of the file".to_string())?;
    let mut g = INCOMING.lock().map_err(|_| "busy".to_string())?;
    let inc = g.as_mut().filter(|i| i.id == id).ok_or("no file is being received")?;
    inc.got += bytes.len() as u64;
    if inc.got > inc.size || inc.got > MAX_FILE {
        return Err("the file is bigger than announced".into());
    }
    inc.file.write_all(&bytes).map_err(|e| format!("could not save: {e}"))
}

fn finish_file(id: &str) -> Result<PathBuf, String> {
    let inc = {
        let mut g = INCOMING.lock().map_err(|_| "busy".to_string())?;
        if g.as_ref().map(|i| i.id != id).unwrap_or(true) {
            return Err("no file is being received".into());
        }
        g.take().ok_or("no file is being received")?
    };
    let part = part_of(&inc.path);
    if inc.got != inc.size {
        drop(inc.file);
        let _ = std::fs::remove_file(&part);
        return Err(format!("the file arrived incomplete ({} of {} bytes)", inc.got, inc.size));
    }
    inc.file.sync_all().ok();
    drop(inc.file);
    std::fs::rename(&part, &inc.path).map_err(|e| format!("could not save: {e}"))?;
    if let Ok(mut r) = RECEIVED.lock() {
        r.push((id.to_string(), inc.path.clone()));
        if r.len() > 50 {
            r.remove(0);
        }
    }
    Ok(inc.path)
}

fn abort_incoming(why: &str) {
    if let Some(inc) = INCOMING.lock().ok().and_then(|mut g| g.take()) {
        let part = part_of(&inc.path);
        drop(inc.file);
        let _ = std::fs::remove_file(part);
        store_log::event("info", "remote", &format!("a file from the admin was not finished: {why}"));
    }
}

// ------------------------------------------------------------------ PC info and printers (PowerShell, no window)

fn powershell(script: &str, env: &[(&str, &str)]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }
    let out = cmd.output().map_err(|e| format!("PowerShell did not start: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().lines().next().unwrap_or("").to_string();
        return Err(if err.is_empty() { "failed".into() } else { err });
    }
    Ok(text)
}

const INFO_SCRIPT: &str = r#"
$ErrorActionPreference='SilentlyContinue'
$o=Get-CimInstance Win32_OperatingSystem
$c=Get-CimInstance Win32_ComputerSystem
$p=@(Get-CimInstance Win32_Printer | ForEach-Object { [pscustomobject]@{name=$_.Name; default=[bool]$_.Default; offline=[bool]$_.WorkOffline; status=[int]$_.PrinterStatus; port=$_.PortName; driver=$_.DriverName; jobs=@(Get-PrintJob -PrinterName $_.Name).Count} })
$d=@(Get-CimInstance Win32_LogicalDisk -Filter 'DriveType=3' | ForEach-Object { [pscustomobject]@{drive=$_.DeviceID; size=[int64]$_.Size; free=[int64]$_.FreeSpace} })
$n=@(Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } | ForEach-Object { $_.IPAddress })
[pscustomobject]@{os=$o.Caption; build=$o.BuildNumber; boot=$o.LastBootUpTime.ToString('o'); model=("{0} {1}" -f $c.Manufacturer,$c.Model); user=$c.UserName; ram_total_kb=[int64]$o.TotalVisibleMemorySize; ram_free_kb=[int64]$o.FreePhysicalMemory; printers=$p; disks=$d; ips=$n} | ConvertTo-Json -Depth 4 -Compress
"#;

fn pc_info() -> Value {
    let mut v = powershell(INFO_SCRIPT, &[]).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or_else(|| json!({"error": "Windows did not give the details"}));
    v["computer"] = json!(std::env::var("COMPUTERNAME").unwrap_or_default());
    v["app_version"] = json!(store_log::device_and_version().map(|d| d.1).unwrap_or_default());
    v["screens"] = json!(crate::remote_screen::monitors().iter()
        .map(|m| format!("{}x{}{}", m.width, m.height, if m.primary { " (main)" } else { "" })).collect::<Vec<_>>());
    v
}

/// Print a test page, clear stuck jobs, or make it the default printer. The name goes in an environment
/// variable, never into the script text.
fn printer_action(action: &str, name: &str) -> Result<String, String> {
    if name.trim().is_empty() || name.len() > 300 {
        return Err("which printer?".into());
    }
    let script = match action {
        "test" => "$p=Get-CimInstance Win32_Printer | Where-Object Name -eq $env:SIRI_PRINTER; if(-not $p){throw 'printer not found'}; \
                   $r=Invoke-CimMethod -InputObject $p -MethodName PrintTestPage; if($r.ReturnValue -ne 0){throw ('Windows said ' + $r.ReturnValue)}; 'test page sent'",
        "clear" => "$j=@(Get-PrintJob -PrinterName $env:SIRI_PRINTER -ErrorAction Stop); $j | Remove-PrintJob -ErrorAction Stop; \
                    ('{0} stuck job(s) removed' -f $j.Count)",
        "default" => "$p=Get-CimInstance Win32_Printer | Where-Object Name -eq $env:SIRI_PRINTER; if(-not $p){throw 'printer not found'}; \
                      $r=Invoke-CimMethod -InputObject $p -MethodName SetDefaultPrinter; if($r.ReturnValue -ne 0){throw ('Windows said ' + $r.ReturnValue)}; 'now the default printer'",
        _ => return Err("unknown printer action".into()),
    };
    powershell(script, &[("SIRI_PRINTER", name)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_cannot_leave_the_folder_or_break_windows() {
        assert_eq!(safe_name("driver.exe"), "driver.exe");
        assert_eq!(safe_name("..\\..\\Windows\\system32\\evil.dll"), "evil.dll");
        assert_eq!(safe_name("../../x.txt"), "x.txt");
        assert_eq!(safe_name("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(safe_name("CON.txt"), "file_CON.txt");
        assert_eq!(safe_name("COM1"), "file_COM1");
        assert_eq!(safe_name(".."), "file_");
        assert_eq!(safe_name(""), "file_");
        assert_eq!(safe_name("name. . "), "name");
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let dir = std::env::temp_dir().join(format!("siri-remote-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        std::fs::write(dir.join("a (2).txt"), b"x").unwrap();
        assert_eq!(free_path(&dir, "a.txt"), dir.join("a (3).txt"));
        assert_eq!(free_path(&dir, "b.txt"), dir.join("b.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_arrives_whole_or_not_at_all() {
        let id = "t1";
        let dir = std::env::temp_dir().join(format!("siri-remote-rx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.bin");
        let file = std::fs::File::create(part_of(&path)).unwrap();
        *INCOMING.lock().unwrap() = Some(Incoming { id: id.into(), path: path.clone(), file, size: 6, got: 0 });
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        add_chunk(id, &b64(b"abc")).unwrap();
        assert!(add_chunk("other", &b64(b"x")).is_err());
        add_chunk(id, &b64(b"def")).unwrap();
        assert_eq!(finish_file(id).unwrap(), path);
        assert_eq!(std::fs::read(&path).unwrap(), b"abcdef");
        assert!(!part_of(&path).exists());
        // more bytes than announced is refused, and the half file is removed
        let file = std::fs::File::create(part_of(&dir.join("y.bin"))).unwrap();
        *INCOMING.lock().unwrap() = Some(Incoming { id: "t2".into(), path: dir.join("y.bin"), file, size: 2, got: 0 });
        assert!(add_chunk("t2", &b64(b"abc")).is_err());
        abort_incoming("test");
        assert!(!part_of(&dir.join("y.bin")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quality_levels() {
        assert_eq!(quality_settings(0).0, 1280);
        assert_eq!(quality_settings(1).0, 1600);
        assert!(quality_settings(2).2 > quality_settings(1).2);
        assert_eq!(quality_name(7), "normal");
    }

    #[test]
    fn printer_actions_need_a_name_and_a_known_action() {
        assert!(printer_action("test", " ").is_err());
        assert!(printer_action("format", "HP").is_err());
    }
}
