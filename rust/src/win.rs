//! Thin Win32 helpers (window lookup, overlay styles, hotkeys, clipboard, cursor).

use std::ffi::c_void;
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, POINT, RECT};
use windows::core::{BOOL, HSTRING, w};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::ClientToScreen;

pub type Rect4 = (i32, i32, i32, i32); // left, top, width, height

pub fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

pub fn set_dpi_aware() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn title_of(h: isize) -> String {
    window_text(hwnd(h))
}

fn window_text(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn window_class(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// First visible top-level window whose title equals `title` (or, for the real
/// game, whose window class is PoE's).
pub fn find_window(title: &str) -> Option<isize> {
    struct Ctx {
        title: String,
        by_class: bool,
        found: Option<isize>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        if unsafe { IsWindowVisible(h) }.as_bool()
            && (window_text(h) == ctx.title || (ctx.by_class && window_class(h) == "POEWindowClass"))
        {
            ctx.found = Some(h.0 as isize);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = Ctx { title: title.to_string(), by_class: title.starts_with("Path of Exile"), found: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

pub const OPTIONS_TITLE: &str = "LootLens options";

/// Ordinary windows lying over the game, our options window among them (screen rectangles, frame included).
/// Click-through and layered windows are left out: those are overlays, often invisible and as large as the screen.
pub fn windows_over(game: isize) -> Vec<Rect4> {
    struct Ctx {
        game: isize,
        found: Vec<Rect4>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        if h.0 as isize == ctx.game {
            return BOOL(0); // windows come from top to bottom: the rest is behind the game
        }
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                return BOOL(1);
            }
            let style = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            let overlay = style & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0;
            // windows of suspended apps and other virtual desktops count as visible, but are not drawn
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
            let title = window_text(h);
            let mut r = RECT::default();
            if cloaked == 0 && !title.is_empty() && (!overlay || title == OPTIONS_TITLE) && GetWindowRect(h, &mut r).is_ok() && r.right - r.left > 20 && r.bottom - r.top > 20 {
                ctx.found.push((r.left, r.top, r.right - r.left, r.bottom - r.top));
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { game, found: vec![] };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

pub fn is_window(h: isize) -> bool {
    unsafe { IsWindow(Some(hwnd(h))).as_bool() }
}

/// Client area of a window in virtual-screen pixels, or None if minimised/empty.
pub fn client_rect_screen(h: isize) -> Option<Rect4> {
    unsafe {
        let hw = hwnd(h);
        if !IsWindow(Some(hw)).as_bool() || IsIconic(hw).as_bool() {
            return None;
        }
        let mut rc = RECT::default();
        GetClientRect(hw, &mut rc).ok()?;
        let mut pt = POINT { x: 0, y: 0 };
        let _ = ClientToScreen(hw, &mut pt);
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        (w > 0 && h > 0).then_some((pt.x, pt.y, w, h))
    }
}

pub fn virtual_screen() -> Rect4 {
    unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN),
         GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    }
}

/// Intersect with the visible desktop (a borderless window can overhang the screen a few px).
pub fn clamp_to_desktop(r: Rect4) -> Option<Rect4> {
    let (vx, vy, vw, vh) = virtual_screen();
    let (x0, y0) = (r.0.max(vx), r.1.max(vy));
    let (x1, y1) = ((r.0 + r.2).min(vx + vw), (r.1 + r.3).min(vy + vh));
    (x1 - x0 >= 200 && y1 - y0 >= 200).then_some((x0, y0, x1 - x0, y1 - y0))
}

pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

pub fn beep() {
    unsafe {
        let _ = MessageBeep(MB_ICONASTERISK);
    }
}

// ----------------------------------------------------------------- hotkeys
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotkey {
    Toggle,
    Reset,
    Snapshot,
    CycleUnit,
    CycleMin,
    Options,
    LeadDown,
    LeadUp,
    CycleLookup,
    Details,
}

const HOTKEYS: [(Hotkey, u32); 10] = [
    (Hotkey::Toggle, b'L' as u32),
    (Hotkey::Reset, b'X' as u32),
    (Hotkey::Snapshot, b'S' as u32),
    (Hotkey::CycleUnit, b'U' as u32),
    (Hotkey::CycleMin, b'M' as u32),
    (Hotkey::Options, b'O' as u32),
    (Hotkey::LeadDown, 0xDB), // [
    (Hotkey::LeadUp, 0xDD),   // ]
    (Hotkey::CycleLookup, b'K' as u32),
    (Hotkey::Details, b'I' as u32),
];

/// Register Ctrl+Alt+<key> hotkeys on a dedicated message-loop thread.
pub fn spawn_hotkeys(tx: crossbeam_channel::Sender<Hotkey>) {
    std::thread::spawn(move || unsafe {
        for (i, (_, vk)) in HOTKEYS.iter().enumerate() {
            if RegisterHotKey(None, i as i32 + 1, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, *vk).is_err() {
                log::warn!("hotkey Ctrl+Alt+{:#x} is taken by another program", vk);
            }
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY {
                if let Some((hk, _)) = HOTKEYS.get(msg.wParam.0.wrapping_sub(1)) {
                    let _ = tx.send(*hk);
                }
            }
        }
    });
}

// --------------------------------------------------------------- one copy at a time
/// False if LootLens is running already; that copy then opens its options. The installer looks for the same mutex.
pub fn first_copy(on_second: impl Fn() + Send + 'static) -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject};
    unsafe {
        let Ok(show) = CreateEventW(None, false, false, w!("LootLens.Show")) else { return true };
        let mutex = CreateMutexW(None, false, w!("LootLens.Running")); // held until the program ends
        if mutex.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = SetEvent(show);
            return false;
        }
        let show = show.0 as isize;
        std::thread::spawn(move || {
            while WaitForSingleObject(windows::Win32::Foundation::HANDLE(show as *mut c_void), INFINITE).0 == 0 {
                on_second();
            }
        });
        true
    }
}

/// A text value under HKEY_CURRENT_USER.
pub fn user_setting(key: &str, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = [0u16; 1024];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

/// "C:\\" and so on: built-in disks only, a network drive that is gone would take seconds to answer.
pub fn disks() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    (b'C'..=b'Z').map(|c| format!("{}:\\", c as char)).filter(|d| unsafe { GetDriveTypeW(&HSTRING::from(d.as_str())) } == 3).collect()
}

/// Open a web page or a folder.
pub fn open(target: &str) {
    let _ = std::process::Command::new("explorer").arg(target).spawn();
}

// --------------------------------------------------------------- clipboard
pub fn clipboard_seq() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn clipboard_text() -> Option<String> {
    unsafe {
        OpenClipboard(None).ok()?;
        let text = (|| {
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let g = HGLOBAL(h.0 as *mut c_void);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut len = 0;
            while *p.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            let _ = GlobalUnlock(g);
            Some(s)
        })();
        let _ = CloseClipboard();
        text
    }
}
