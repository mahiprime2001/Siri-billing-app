//! Remote help, the PC's own screen and input (Windows).
//!
//! * `Capturer` copies one monitor (with the mouse pointer drawn in) into a BGRA buffer, scaled down so the
//!   picture stays small enough for a shop's internet. Plain GDI: works on every Windows the shops run, no driver.
//!   `monitors()` lists the screens; the admin picks one, the main screen first.
//! * `inject` replays the admin's mouse and keyboard with SendInput. Coordinates arrive as 0..1 of the picture, so
//!   they are independent of the scaling.
//!   Windows does not let a normal program type into a program "run as administrator" (UIPI), nor into the
//!   Windows permission (UAC) screen: those need the cashier.

use serde_json::Value;

/// Largest picture width sent at the normal quality (the height follows the screen's shape).
pub const MAX_WIDTH: i32 = 1600;

/// (width, height) of the picture for a screen of `sw` x `sh` at the normal quality.
pub fn target_size(sw: i32, sh: i32) -> (i32, i32) {
    target_size_max(sw, sh, MAX_WIDTH)
}

/// (width, height) of the picture for a screen of `sw` x `sh`, at most `max_w` wide. Both sides even for H.264.
pub fn target_size_max(sw: i32, sh: i32, max_w: i32) -> (i32, i32) {
    let (sw, sh, max_w) = (sw.max(2), sh.max(2), max_w.max(2));
    let (w, h) = if sw > max_w { (max_w, (sh as i64 * max_w as i64 / sw as i64) as i32) } else { (sw, sh) };
    (w & !1, h.max(2) & !1)
}

/// One screen, in virtual-desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
}

/// The pointer spot for (x, y) = 0..1 of `m`, as SendInput's 0..65535 over the whole virtual desktop
/// `(vleft, vtop, vwidth, vheight)`.
pub fn absolute_spot(m: Monitor, virt: (i32, i32, i32, i32), x: f64, y: f64) -> (i32, i32) {
    let (vl, vt, vw, vh) = (virt.0, virt.1, virt.2.max(2), virt.3.max(2));
    let px = m.left as f64 + x.clamp(0.0, 1.0) * (m.width - 1).max(0) as f64;
    let py = m.top as f64 + y.clamp(0.0, 1.0) * (m.height - 1).max(0) as f64;
    let ax = ((px - vl as f64) * 65535.0 / (vw - 1) as f64).round() as i32;
    let ay = ((py - vt as f64) * 65535.0 / (vh - 1) as f64).round() as i32;
    (ax.clamp(0, 65535), ay.clamp(0, 65535))
}

/// The screen the admin is looking at (index into `monitors()`; 0 = the main screen).
pub static CURRENT_MONITOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The current screen: the chosen one, or the main one when that is gone.
pub fn current_monitor() -> Monitor {
    let list = monitors();
    let i = CURRENT_MONITOR.load(std::sync::atomic::Ordering::Relaxed);
    list.get(i).copied().or_else(|| list.first().copied())
        .unwrap_or(Monitor { left: 0, top: 0, width: 1024, height: 768, primary: true })
}

#[cfg(not(target_os = "windows"))]
pub fn monitors() -> Vec<Monitor> {
    vec![]
}

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::c_void;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows_core::BOOL;
    use super::Monitor;

    pub struct Capturer {
        screen_dc: HDC,
        mem_dc: HDC,
        bitmap: HBITMAP,
        old: HGDIOBJ,
        bits: *mut u8,
        pub monitor: Monitor,
        pub screen: (i32, i32),
        pub size: (i32, i32),
    }

    unsafe extern "system" fn one_monitor(h: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<Monitor>);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(h, &mut mi).as_bool() {
            let r = mi.rcMonitor;
            list.push(Monitor { left: r.left, top: r.top, width: r.right - r.left, height: r.bottom - r.top,
                                primary: mi.dwFlags & 1 != 0 });
        }
        BOOL(1)
    }

    /// All screens, the main one first.
    pub fn monitors() -> Vec<Monitor> {
        let mut list: Vec<Monitor> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(one_monitor), LPARAM(&mut list as *mut _ as isize));
        }
        list.sort_by_key(|m| (!m.primary, m.left, m.top));
        if list.is_empty() {
            let (w, h) = screen_size();
            list.push(Monitor { left: 0, top: 0, width: w, height: h, primary: true });
        }
        list
    }

    pub fn virtual_desktop() -> (i32, i32, i32, i32) {
        unsafe {
            (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN),
             GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
        }
    }

    // The handles are only used from the one capture thread that owns the Capturer.
    unsafe impl Send for Capturer {}

    pub fn screen_size() -> (i32, i32) {
        unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
    }

    impl Capturer {
        pub fn new() -> Result<Self, String> {
            Self::for_monitor(super::current_monitor(), super::MAX_WIDTH)
        }

        pub fn for_monitor(monitor: Monitor, max_w: i32) -> Result<Self, String> {
            let screen = (monitor.width, monitor.height);
            let size = super::target_size_max(screen.0, screen.1, max_w);
            unsafe {
                let screen_dc = GetDC(None);
                if screen_dc.is_invalid() {
                    return Err("no screen to capture".into());
                }
                let mem_dc = CreateCompatibleDC(Some(screen_dc));
                let mut info = BITMAPINFO::default();
                info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                info.bmiHeader.biWidth = size.0;
                info.bmiHeader.biHeight = -size.1; // top-down rows
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                info.bmiHeader.biCompression = BI_RGB.0;
                let mut bits: *mut c_void = std::ptr::null_mut();
                let bitmap = CreateDIBSection(Some(mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                    .map_err(|e| format!("could not make the picture buffer: {e}"))?;
                let old = SelectObject(mem_dc, bitmap.into());
                SetStretchBltMode(mem_dc, COLORONCOLOR);
                Ok(Self { screen_dc, mem_dc, bitmap, old, bits: bits as *mut u8, monitor, screen, size })
            }
        }

        /// One picture of the main screen, BGRA, `size.0 * size.1 * 4` bytes (borrowed until the next grab).
        pub fn grab(&mut self) -> &[u8] {
            unsafe {
                let (w, h) = self.size;
                let _ = StretchBlt(self.mem_dc, 0, 0, w, h, Some(self.screen_dc), self.monitor.left, self.monitor.top,
                                   self.screen.0, self.screen.1, SRCCOPY);
                self.draw_pointer();
                std::slice::from_raw_parts(self.bits, (w * h * 4) as usize)
            }
        }

        unsafe fn draw_pointer(&self) {
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 || ci.hCursor.is_invalid() {
                return;
            }
            let icon = HICON(ci.hCursor.0);
            let mut ii = ICONINFO::default();
            let (hx, hy) = if GetIconInfo(icon, &mut ii).is_ok() {
                if !ii.hbmMask.is_invalid() {
                    let _ = DeleteObject(ii.hbmMask.into());
                }
                if !ii.hbmColor.is_invalid() {
                    let _ = DeleteObject(ii.hbmColor.into());
                }
                (ii.xHotspot as i32, ii.yHotspot as i32)
            } else {
                (0, 0)
            };
            let (w, h) = self.size;
            let x = (ci.ptScreenPos.x - self.monitor.left - hx) * w / self.screen.0.max(1);
            let y = (ci.ptScreenPos.y - self.monitor.top - hy) * h / self.screen.1.max(1);
            let side = (32 * w / self.screen.0.max(1)).max(16);
            let _ = DrawIconEx(self.mem_dc, x, y, icon, side, side, 0, None, DI_NORMAL);
        }
    }

    impl Drop for Capturer {
        fn drop(&mut self) {
            unsafe {
                SelectObject(self.mem_dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.mem_dc);
                ReleaseDC(None, self.screen_dc);
            }
        }
    }

    fn send(inputs: &[INPUT]) {
        unsafe {
            SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        }
    }

    fn key(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        }
    }

    pub fn move_to(x: f64, y: f64) {
        let (ax, ay) = super::absolute_spot(super::current_monitor(), virtual_desktop(), x, y);
        send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, ax, ay, 0)]);
    }

    /// Press the keys in order, then let go of them in reverse (a shortcut such as Ctrl+Shift+Esc).
    pub fn combo(keys: &[(u16, bool)]) {
        for (vk, ext) in keys {
            vk_key(*vk, true, *ext);
        }
        for (vk, ext) in keys.iter().rev() {
            vk_key(*vk, false, *ext);
        }
    }

    pub fn button(which: u8, down: bool) {
        let flags = match (which, down) {
            (0, true) => MOUSEEVENTF_LEFTDOWN,
            (0, false) => MOUSEEVENTF_LEFTUP,
            (1, true) => MOUSEEVENTF_MIDDLEDOWN,
            (1, false) => MOUSEEVENTF_MIDDLEUP,
            (2, true) => MOUSEEVENTF_RIGHTDOWN,
            (2, false) => MOUSEEVENTF_RIGHTUP,
            _ => return,
        };
        send(&[mouse(flags, 0, 0, 0)]);
    }

    pub fn wheel(dy: i32, dx: i32) {
        if dy != 0 {
            send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, dy)]);
        }
        if dx != 0 {
            send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx)]);
        }
    }

    pub fn vk_key(vk: u16, down: bool, extended: bool) {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
        let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        send(&[key(vk, scan, flags)]);
    }

    pub fn unicode_char(ch: char) {
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf).iter() {
            send(&[key(0, *unit, KEYEVENTF_UNICODE), key(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)]);
        }
    }
}

#[cfg(target_os = "windows")]
pub use win::{monitors, Capturer};

/// The shortcuts the admin's browser cannot send itself (Windows keeps them for the admin's own PC).
pub fn shortcut(name: &str) -> Option<&'static [(u16, bool)]> {
    const WIN: (u16, bool) = (0x5B, true);
    const CTRL: (u16, bool) = (0xA2, false);
    const SHIFT: (u16, bool) = (0xA0, false);
    const ALT: (u16, bool) = (0xA4, false);
    Some(match name {
        "win" => &[WIN],
        "win+d" => &[WIN, (0x44, false)],
        "win+e" => &[WIN, (0x45, false)],
        "win+r" => &[WIN, (0x52, false)],
        "win+i" => &[WIN, (0x49, false)],
        "alt+tab" => &[ALT, (0x09, false)],
        "alt+f4" => &[ALT, (0x73, false)],
        "ctrl+shift+esc" => &[CTRL, SHIFT, (0x1B, false)],
        "ctrl+esc" => &[CTRL, (0x1B, false)],
        "printscreen" => &[(0x2C, true)],
        "ctrl+c" => &[CTRL, (0x43, false)],
        "ctrl+v" => &[CTRL, (0x56, false)],
        "ctrl+a" => &[CTRL, (0x41, false)],
        "ctrl+p" => &[CTRL, (0x50, false)],
        "f5" => &[(0x74, false)],
        _ => return None,
    })
}

/// Type `text` on the PC as if typed (any language; new lines as Enter). At most 20 000 characters.
pub fn type_text(text: &str) -> usize {
    let mut n = 0;
    for ch in text.chars().filter(|c| *c != '\r').take(20_000) {
        #[cfg(target_os = "windows")]
        {
            if ch == '\n' {
                win::vk_key(0x0D, true, false);
                win::vk_key(0x0D, false, false);
            } else if ch == '\t' {
                win::vk_key(0x09, true, false);
                win::vk_key(0x09, false, false);
            } else {
                win::unicode_char(ch);
            }
        }
        let _ = ch;
        n += 1;
    }
    n
}

/// Press one of `shortcut`'s shortcuts. False when the name is not one of them.
pub fn press_shortcut(name: &str) -> bool {
    let Some(_keys) = shortcut(name) else { return false };
    #[cfg(target_os = "windows")]
    win::combo(_keys);
    true
}

/// The Windows virtual-key for a browser `KeyboardEvent.code`, and whether it is an "extended" key.
pub fn vk_for_code(code: &str) -> Option<(u16, bool)> {
    if let Some(c) = code.strip_prefix("Key").filter(|c| c.len() == 1) {
        let ch = c.as_bytes()[0];
        return ch.is_ascii_uppercase().then_some((ch as u16, false));
    }
    if let Some(d) = code.strip_prefix("Digit").filter(|d| d.len() == 1) {
        let ch = d.as_bytes()[0];
        return ch.is_ascii_digit().then_some((ch as u16, false));
    }
    if let Some(n) = code.strip_prefix("Numpad").and_then(|n| n.parse::<u16>().ok()).filter(|n| *n <= 9) {
        return Some((0x60 + n, false));
    }
    if let Some(n) = code.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=12).contains(n)) {
        return Some((0x70 + n - 1, false));
    }
    Some(match code {
        "Enter" => (0x0D, false),
        "NumpadEnter" => (0x0D, true),
        "Backspace" => (0x08, false),
        "Tab" => (0x09, false),
        "Escape" => (0x1B, false),
        "Space" => (0x20, false),
        "ShiftLeft" => (0xA0, false),
        "ShiftRight" => (0xA1, false),
        "ControlLeft" => (0xA2, false),
        "ControlRight" => (0xA3, true),
        "AltLeft" => (0xA4, false),
        "AltRight" => (0xA5, true),
        "MetaLeft" => (0x5B, true),
        "MetaRight" => (0x5C, true),
        "CapsLock" => (0x14, false),
        "ArrowLeft" => (0x25, true),
        "ArrowUp" => (0x26, true),
        "ArrowRight" => (0x27, true),
        "ArrowDown" => (0x28, true),
        "Insert" => (0x2D, true),
        "Delete" => (0x2E, true),
        "Home" => (0x24, true),
        "End" => (0x23, true),
        "PageUp" => (0x21, true),
        "PageDown" => (0x22, true),
        "Minus" => (0xBD, false),
        "Equal" => (0xBB, false),
        "BracketLeft" => (0xDB, false),
        "BracketRight" => (0xDD, false),
        "Backslash" => (0xDC, false),
        "Semicolon" => (0xBA, false),
        "Quote" => (0xDE, false),
        "Comma" => (0xBC, false),
        "Period" => (0xBE, false),
        "Slash" => (0xBF, false),
        "Backquote" => (0xC0, false),
        "NumpadAdd" => (0x6B, false),
        "NumpadSubtract" => (0x6D, false),
        "NumpadMultiply" => (0x6A, false),
        "NumpadDivide" => (0x6F, true),
        "NumpadDecimal" => (0x6E, false),
        "PrintScreen" => (0x2C, true),
        "ContextMenu" => (0x5D, true),
        _ => return None,
    })
}

/// One message from the admin's input channel. Returns what was done (for the tests), never panics on bad input.
///   {"t":"m","x":0.5,"y":0.25}            pointer to that spot (0..1 of the picture)
///   {"t":"d"|"u","b":0|1|2,"x":..,"y":..}  button down/up (left/middle/right), at that spot
///   {"t":"w","dy":-120,"dx":0}            wheel (browser sign: positive dy = scroll down)
///   {"t":"k","code":"KeyA","key":"a","down":true}
pub fn inject(msg: &Value) -> &'static str {
    let num = |k: &str| msg.get(k).and_then(Value::as_f64);
    match msg.get("t").and_then(Value::as_str).unwrap_or("") {
        "m" => match (num("x"), num("y")) {
            (Some(_x), Some(_y)) => {
                #[cfg(target_os = "windows")]
                win::move_to(_x, _y);
                "move"
            }
            _ => "bad",
        },
        t @ ("d" | "u") => {
            let b = num("b").unwrap_or(0.0) as u8;
            if b > 2 {
                return "bad";
            }
            #[cfg(target_os = "windows")]
            {
                if let (Some(x), Some(y)) = (num("x"), num("y")) {
                    win::move_to(x, y);
                }
                win::button(b, t == "d");
            }
            if t == "d" { "down" } else { "up" }
        }
        "w" => {
            let _dy = -(num("dy").unwrap_or(0.0).clamp(-2400.0, 2400.0) as i32);
            let _dx = num("dx").unwrap_or(0.0).clamp(-2400.0, 2400.0) as i32;
            #[cfg(target_os = "windows")]
            win::wheel(_dy, _dx);
            "wheel"
        }
        "k" => {
            let down = msg.get("down").and_then(Value::as_bool).unwrap_or(true);
            let code = msg.get("code").and_then(Value::as_str).unwrap_or("");
            if let Some((_vk, _ext)) = vk_for_code(code) {
                #[cfg(target_os = "windows")]
                win::vk_key(_vk, down, _ext);
                return "key";
            }
            // a key with no fixed place (another keyboard layout, an accented letter): type the character itself
            let text = msg.get("key").and_then(Value::as_str).unwrap_or("");
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(_ch), None) if down => {
                    #[cfg(target_os = "windows")]
                    win::unicode_char(_ch);
                    "char"
                }
                (Some(_), None) => "char-up",
                _ => "unknown-key",
            }
        }
        _ => "bad",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_picture_is_at_most_1600_wide_and_even() {
        assert_eq!(target_size(1920, 1080), (1600, 900));
        assert_eq!(target_size(1366, 768), (1366, 768));
        assert_eq!(target_size(1365, 767), (1364, 766));
        assert_eq!(target_size(3840, 2160), (1600, 900));
    }

    #[test]
    fn quality_widths_and_the_pointer_on_a_second_screen() {
        assert_eq!(target_size_max(1920, 1080, 1280), (1280, 720));
        assert_eq!(target_size_max(1920, 1080, 4000), (1920, 1080));
        let main = Monitor { left: 0, top: 0, width: 1920, height: 1080, primary: true };
        let right = Monitor { left: 1920, top: 0, width: 1280, height: 1024, primary: false };
        let virt = (0, 0, 3200, 1080);
        assert_eq!(absolute_spot(main, virt, 0.0, 0.0), (0, 0));
        // the right screen's middle is past the main screen on the virtual desktop
        let (ax, ay) = absolute_spot(right, virt, 0.5, 0.5);
        assert!((ax - ((1920.0 + 639.5) * 65535.0 / 3199.0) as i32).abs() <= 1, "{ax}");
        assert!(ay > 30000 && ay <= 65535, "{ay}");
        assert_eq!(absolute_spot(right, virt, 1.0, 1.0).0, 65535);
        // a screen to the LEFT of the main one (negative coordinates)
        let left = Monitor { left: -1280, top: 0, width: 1280, height: 1024, primary: false };
        assert_eq!(absolute_spot(left, (-1280, 0, 3200, 1080), 0.0, 0.0), (0, 0));
    }

    #[test]
    fn shortcuts_are_a_fixed_list() {
        assert_eq!(shortcut("ctrl+shift+esc").map(|k| k.len()), Some(3));
        assert_eq!(shortcut("win").map(|k| k[0].0), Some(0x5B));
        assert!(shortcut("ctrl+alt+del").is_none(), "Windows never takes that from a program");
        assert!(!press_shortcut("format c:"));
    }

    #[test]
    fn browser_key_codes_map_to_windows_keys() {
        assert_eq!(vk_for_code("KeyA"), Some((0x41, false)));
        assert_eq!(vk_for_code("Digit7"), Some((0x37, false)));
        assert_eq!(vk_for_code("F5"), Some((0x74, false)));
        assert_eq!(vk_for_code("F12"), Some((0x7B, false)));
        assert_eq!(vk_for_code("Numpad3"), Some((0x63, false)));
        assert_eq!(vk_for_code("ArrowLeft"), Some((0x25, true)));
        assert_eq!(vk_for_code("Enter"), Some((0x0D, false)));
        assert_eq!(vk_for_code("F13"), None);
        assert_eq!(vk_for_code("Keya"), None);
        assert_eq!(vk_for_code("IntlRo"), None);
    }

    #[test]
    fn bad_input_messages_are_ignored() {
        // only shapes that do nothing on the screen are tried here (no real clicks or keys during tests)
        assert_eq!(inject(&json!({"t": "m"})), "bad");
        assert_eq!(inject(&json!({"t": "d", "b": 7})), "bad");
        assert_eq!(inject(&json!({"t": "zz"})), "bad");
        assert_eq!(inject(&json!({"t": "k", "code": "Nope", "key": "Unidentified", "down": true})), "unknown-key");
        assert_eq!(inject(&json!({"t": "k", "code": "Nope", "key": "é", "down": false})), "char-up");
        assert_eq!(inject(&json!("not an object")), "bad");
    }

    /// Copies the real screen: the buffer has the right size and is not all black; prints the time per picture.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn live_the_screen_is_captured() {
        let mut c = Capturer::new().unwrap();
        let (w, h) = c.size;
        let first = c.grab().to_vec();
        assert_eq!(first.len(), (w * h * 4) as usize);
        assert!(first.chunks(4).any(|p| p[0] | p[1] | p[2] != 0), "a black picture");
        let t = std::time::Instant::now();
        for _ in 0..10 {
            c.grab();
        }
        eprintln!("screen {:?} -> picture {:?}, {:?} per grab", c.screen, c.size, t.elapsed() / 10);
    }
}
