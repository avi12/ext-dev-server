//! The repaint: every window of this browser process, its top-level frames and its message-only
//! windows (where Chromium listens for system changes), is sent what Windows sends when the
//! system theme changes. The browser's own handlers then re-read the theme and repaint its frames.
//! No function of the browser is called by address, so nothing depends on one build's layout.

use std::time::Duration;

use theme_inject::names::wide;
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{HWND, LPARAM, TRUE, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetWindowThreadProcessId, SendMessageTimeoutW, HWND_MESSAGE,
    SMTO_ABORTIFHUNG, WM_DWMCOLORIZATIONCOLORCHANGED, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE,
    WM_THEMECHANGED,
};

/// The setting Windows names when the light or dark app theme or the accent changes.
const IMMERSIVE_COLOR_SET: &str = "ImmersiveColorSet";
/// A window that doesn't answer within this can't hold up the others.
const SEND_TIMEOUT: Duration = Duration::from_millis(500);

fn is_own(window: HWND, pid: u32) -> bool {
    let mut owner = 0_u32;
    // SAFETY: reads a window's process id into a local
    unsafe { GetWindowThreadProcessId(window, &raw mut owner) };
    owner == pid
}

unsafe extern "system" fn collect_top_level(window: HWND, windows: LPARAM) -> BOOL {
    let Ok(address) = usize::try_from(windows) else {
        return TRUE;
    };
    // SAFETY: the parameter is the vector `own_windows` lends for the duration of `EnumWindows`
    let windows = unsafe { &mut *std::ptr::with_exposed_provenance_mut::<Vec<HWND>>(address) };
    windows.push(window);
    TRUE
}

/// Every top-level and message-only window of this process.
fn own_windows() -> Vec<HWND> {
    // SAFETY: no arguments, cannot fail
    let pid = unsafe { GetCurrentProcessId() };
    let mut windows: Vec<HWND> = Vec::new();
    let address = std::ptr::from_mut(&mut windows).expose_provenance();
    if let Ok(parameter) = LPARAM::try_from(address) {
        // SAFETY: the callback only pushes into the vector, which outlives the enumeration
        unsafe { EnumWindows(Some(collect_top_level), parameter) };
    }
    let mut after: HWND = std::ptr::null_mut();
    loop {
        // SAFETY: walks the message-only windows, each call after the last one found
        after = unsafe { FindWindowExW(HWND_MESSAGE, after, std::ptr::null(), std::ptr::null()) };
        if after.is_null() {
            break;
        }
        windows.push(after);
    }
    windows.retain(|window| is_own(*window, pid));
    windows
}

fn send(window: HWND, message: u32, parameter: LPARAM) {
    let timeout = u32::try_from(SEND_TIMEOUT.as_millis()).unwrap_or(u32::MAX);
    let mut answer = 0_usize;
    let no_wparam: WPARAM = 0;
    // SAFETY: a system message with no or a string parameter that outlives the bounded send
    unsafe {
        SendMessageTimeoutW(
            window,
            message,
            no_wparam,
            parameter,
            SMTO_ABORTIFHUNG,
            timeout,
            &raw mut answer,
        )
    };
}

/// Hands every window of this browser the system theme-change notifications.
pub(crate) fn repaint_own_windows() {
    let setting = wide(IMMERSIVE_COLOR_SET);
    let setting_parameter = LPARAM::try_from(setting.as_ptr().expose_provenance()).unwrap_or(0);
    for window in own_windows() {
        send(window, WM_SYSCOLORCHANGE, 0);
        send(window, WM_SETTINGCHANGE, setting_parameter);
        send(window, WM_THEMECHANGED, 0);
        send(window, WM_DWMCOLORIZATIONCOLORCHANGED, 0);
    }
}
