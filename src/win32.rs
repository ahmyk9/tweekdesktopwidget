//! Small Win32 helpers: taskbar-less tool windows, work area, single instance.

use std::ffi::c_void;

use slint::winit_030::{WinitWindowAccessor, winit};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, RECT};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HWND_NOTOPMOST, SPI_GETWORKAREA, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetWindowLongPtrW,
    SetWindowPos, SystemParametersInfoW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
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
/// then re-assert topmost so always-on-top survives the style change.
pub fn make_tool_window(window: &slint::Window) -> bool {
    let Some(hwnd) = hwnd(window) else { return false };
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new = (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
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
        // dev builds get their own name, so they can run next to an installed copy
        let name = if cfg!(debug_assertions) { w!("Local\\TweekNotes.Dev.SingleInstance") } else { w!("Local\\TweekNotes.SingleInstance") };
        let h = CreateMutexW(None, true, name).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(InstanceGuard(h))
    }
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

/// Whether the Tweek desktop app is running (and so keeping its local data in sync).
pub fn tweek_app_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    // SAFETY: plain snapshot walk; the entry struct is sized before use and the handle closed.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("Tweek.exe") {
                found = true;
                break;
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}
