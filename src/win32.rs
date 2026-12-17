//! Small Win32 helpers: taskbar-less tool windows, work area, single instance.

use std::ffi::c_void;

use slint::winit_030::{WinitWindowAccessor, winit};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, RECT, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GWL_EXSTYLE, GetWindowLongPtrW, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST,
    SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    SystemParametersInfoW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows::core::w;

pub fn hwnd(window: &slint::Window) -> Option<HWND> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
            _ => None,
        })
        .flatten()
}

/// Drop the taskbar button (and Alt+Tab entry) by making the window a tool window,
/// keeping its place in the stacking order.
pub fn make_tool_window(window: &slint::Window) -> bool {
    let Some(hwnd) = hwnd(window) else { return false };
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new = (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new);
        // apply the style change without touching the stacking order (on-top is Slint's)
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
    }
    true
}

/// Primary monitor work area (excludes the taskbar), physical pixels.
pub fn work_area() -> (i32, i32, i32, i32) {
    let mut r = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut r as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_ok() { (r.left, r.top, r.right, r.bottom) } else { (0, 0, 1920, 1080) }
}

/// System DPI scale (1.0 at 96 DPI), for placing windows before they exist.
pub fn system_scale() -> f32 {
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

/// Keep a saved position on the current virtual screen (e.g. after a monitor is unplugged).
pub fn clamp_to_screen(mut g: crate::config::WindowGeom) -> crate::config::WindowGeom {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if vw > 0 && vh > 0 {
        let margin = 80;
        g.x = g.x.clamp(vx - margin, vx + vw - margin);
        g.y = g.y.clamp(vy, vy + vh - margin);
    }
    g.width = g.width.clamp(260.0, 1200.0);
    g.height = g.height.clamp(220.0, 1400.0);
    g
}

/// Holds the single-instance mutex for the life of the process.
pub struct InstanceGuard(#[allow(dead_code)] HANDLE);

/// `None` if another copy of the widget is already running.
pub fn single_instance() -> Option<InstanceGuard> {
    unsafe {
        // dev builds get their own names, so they can run next to an installed copy
        let name = if cfg!(debug_assertions) { w!("Local\\TweekNotes.Dev.SingleInstance") } else { w!("Local\\TweekNotes.SingleInstance") };
        let h = CreateMutexW(None, true, name).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(InstanceGuard(h))
    }
}

const ACTIVATE_EVENT: windows::core::PCWSTR =
    if cfg!(debug_assertions) { w!("Local\\TweekNotes.Dev.Activate") } else { w!("Local\\TweekNotes.Activate") };

/// Second launch (e.g. the Start Menu shortcut while the widget runs): poke the running
/// copy, and let it take the foreground, since this process got it from the click.
pub fn signal_running_instance() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, ACTIVATE_EVENT) {
            let _ = SetEvent(h);
            let _ = CloseHandle(h);
        }
    }
}

/// Call `on_signal` (on a background thread) each time another launch pokes us.
pub fn listen_for_activation(on_signal: impl Fn() + Send + 'static) {
    let Ok(h) = (unsafe { CreateEventW(None, false, false, ACTIVATE_EVENT) }) else { return };
    let raw = h.0 as isize; // HANDLE isn't Send; the event lives for the whole process
    std::thread::Builder::new()
        .name("activate-listener".into())
        .spawn(move || {
            let h = HANDLE(raw as *mut c_void);
            while unsafe { WaitForSingleObject(h, INFINITE) } == WAIT_OBJECT_0 {
                on_signal();
            }
        })
        .ok();
}

fn set_z(window: &slint::Window, after: HWND, flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS) {
    if let Some(hwnd) = hwnd(window) {
        unsafe {
            let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | flags);
        }
    }
}

/// True if the window is currently above all normal windows.
pub fn is_topmost(window: &slint::Window) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST;
    hwnd(window).is_some_and(|h| unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } & WS_EX_TOPMOST.0 as isize != 0)
}

/// True if another app's visible window sits above this one and overlaps it.
pub fn is_covered(window: &slint::Window) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{
        GW_HWNDPREV, GetWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        WS_EX_TRANSPARENT,
    };
    let Some(me) = hwnd(window) else { return false };
    let pid = std::process::id();
    unsafe {
        let mut mine = RECT::default();
        if GetWindowRect(me, &mut mine).is_err() {
            return false;
        }
        let mut h = me;
        while let Ok(prev) = GetWindow(h, GW_HWNDPREV) {
            if prev.0.is_null() {
                break;
            }
            h = prev;
            let mut owner = 0u32;
            GetWindowThreadProcessId(h, Some(&mut owner));
            if owner == pid || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                continue;
            }
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            // click-through overlays and small tool popups don't hide the notes
            if ex & (WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0) as isize != 0 {
                continue;
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
            if cloaked != 0 {
                continue;
            }
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_err() {
                continue;
            }
            if r.left < mine.right && mine.left < r.right && r.top < mine.bottom && mine.top < r.bottom {
                return true;
            }
        }
    }
    false
}

/// Above every other app, full-screen ones included, until `lower` is called.
pub fn raise(window: &slint::Window, focus: bool) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId};
    set_z(window, HWND_TOPMOST, SWP_SHOWWINDOW | SWP_NOACTIVATE);
    let Some(hwnd) = hwnd(window) else { return };
    if focus {
        unsafe {
            // Windows only lets the app the user is in hand over focus, so borrow its input
            // queue for a moment; a full-screen app that is itself on top then drops behind us.
            let fg = GetForegroundWindow();
            let fg_thread = GetWindowThreadProcessId(fg, None);
            let me = GetCurrentThreadId();
            let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(me, fg_thread, false);
            }
        }
    }
    // again, now that we may be active: top of the always-on-top band
    set_z(window, HWND_TOPMOST, SWP_NOACTIVATE);
}

/// Back to a normal window, behind the other apps, like before `raise`.
pub fn lower(window: &slint::Window) {
    set_z(window, HWND_NOTOPMOST, SWP_NOACTIVATE);
    set_z(window, HWND_BOTTOM, SWP_NOACTIVATE);
}

/// True if the Tweek desktop app has registered its `tweek://` link handler.
pub fn tweek_app_installed() -> bool {
    use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegOpenKeyExW};
    unsafe {
        let mut key = HKEY::default();
        let ok = RegOpenKeyExW(HKEY_CLASSES_ROOT, w!("tweek\\shell\\open\\command"), None, KEY_READ, &mut key).is_ok();
        if ok {
            let _ = RegCloseKey(key);
        }
        ok
    }
}

/// Dark mode: hide the light 1px DWM border so the black note has a clean edge.
/// Light mode: keep the system border, which separates white from white.
pub fn set_border(window: &slint::Window, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DwmSetWindowAttribute};
    let Some(hwnd) = hwnd(window) else { return };
    // DWMWA_COLOR_NONE / DWMWA_COLOR_DEFAULT
    let color: u32 = if dark { 0xFFFF_FFFE } else { 0xFFFF_FFFF };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &color as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}
