//! Reopening the app after an update.
//!
//! On Windows the updater starts the installer (msiexec) and then ends this app at once (process::exit), so none of
//! our normal shutdown runs. Two things went wrong at the stores (Kurnool, 2026-11-29):
//!   * the Python backend kept running (it holds its .exe open, so the installer meets a file in use);
//!   * the app did not come back by itself after the install; the cashier had to open it.
//!
//! `prepare` is called by the screen right before the install step:
//!   1. the Python backend is asked to stop, then closed (every Siribilling-backend.exe of this PC);
//!   2. a small hidden helper is started that waits until the installer has finished and then opens the app,
//!      unless it is already open (the installer may open it itself). If the install is cancelled (e.g. the
//!      Windows "allow changes?" box answered No) it opens the old version again, so the till is never left closed.

use std::process::Command;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

use crate::store_log;

const BACKEND_IMAGE: &str = "Siribilling-backend.exe";

/// The helper script: wait for the installer (msiexec in this Windows session) to come and go, then open `exe`
/// if no copy of it is running. Gives up waiting after 20 minutes.
pub fn relaunch_script(exe: &str) -> String {
    let exe = exe.replace('\'', "''");
    format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
$exe = '{exe}'
$sid = (Get-Process -Id $PID).SessionId
$end = (Get-Date).AddMinutes(20)
Start-Sleep -Seconds 8
$quiet = 0
while ((Get-Date) -lt $end) {{
  $inst = @(Get-Process -Name msiexec | Where-Object {{ $_.SessionId -eq $sid }})
  if ($inst.Count -eq 0) {{ $quiet++ }} else {{ $quiet = 0 }}
  if ($quiet -ge 3) {{ break }}
  Start-Sleep -Seconds 2
}}
Start-Sleep -Seconds 4
$name = [System.IO.Path]::GetFileNameWithoutExtension($exe)
$open = @(Get-Process -Name $name | Where-Object {{ $_.SessionId -eq $sid }})
if ($open.Count -eq 0 -and (Test-Path -LiteralPath $exe)) {{ Start-Process -FilePath $exe }}
"#
    )
}

/// Standard base64 (with padding).
fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// PowerShell's -EncodedCommand: base64 of the UTF-16LE script (no quoting problems with any install path).
fn encoded(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64(&bytes)
}

fn stop_backend(shutdown_url: &str) {
    if let Ok(c) = reqwest::blocking::Client::builder().timeout(Duration::from_secs(3)).build() {
        let _ = c.post(shutdown_url).body("shutdown before update").send();
    }
    std::thread::sleep(Duration::from_millis(1500));
    let mut kill = Command::new("taskkill");
    kill.args(["/IM", BACKEND_IMAGE, "/T", "/F"]);
    #[cfg(target_os = "windows")]
    kill.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let _ = kill.output();
}

#[cfg(target_os = "windows")]
fn start_helper(exe: &str) -> std::io::Result<()> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let enc = encoded(&relaunch_script(exe));
    let spawn = |flags: u32| {
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-ExecutionPolicy", "Bypass",
                   "-EncodedCommand"])
            .arg(&enc)
            .creation_flags(flags)
            .spawn()
    };
    spawn(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| spawn(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP))
        .map(|_| ())
}

#[cfg(not(target_os = "windows"))]
fn start_helper(_exe: &str) -> std::io::Result<()> {
    Ok(())
}

/// Called right before the installer runs. Never fails the update: problems are only logged.
pub fn prepare(version: &str, shutdown_url: &str, python_running: bool) {
    store_log::event("info", "update", &format!("installing version {version}: the app closes and reopens by itself"));
    if python_running {
        stop_backend(shutdown_url);
    }
    match std::env::current_exe() {
        Ok(exe) => {
            if let Err(e) = start_helper(&exe.to_string_lossy()) {
                store_log::event("warn", "update", &format!("could not start the reopen helper: {e}"));
            }
        }
        Err(e) => store_log::event("warn", "update", &format!("could not find the app's own path: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_names_the_exe_safely_and_opens_it_only_when_no_copy_runs() {
        let s = relaunch_script(r"C:\Program Files\Siri's App\app.exe");
        assert!(s.contains(r"$exe = 'C:\Program Files\Siri''s App\app.exe'"));
        assert!(s.contains("Get-Process -Name msiexec"));
        assert!(s.contains("if ($open.Count -eq 0"));
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encoded("ab"), base64(&[b'a', 0, b'b', 0]));
    }

    /// Runs the real helper script against an exe that does not exist: PowerShell must accept it and open nothing.
    /// (Takes ~20 s: it waits for "no installer" three times.)
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn live_the_script_runs_in_powershell() {
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
            .arg(encoded(&relaunch_script(r"C:\nope\nothing-here.exe")))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        // stderr may carry PowerShell's "Preparing modules" progress record; only real errors count
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("S=\"Error\""), "{err}");
    }
}
