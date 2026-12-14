use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMWA_CAPTION_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_TEXT_COLOR, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, SendMessageW, SetLayeredWindowAttributes, SetWindowLongW, GWL_EXSTYLE,
    HTCAPTION, LWA_ALPHA, WM_NCLBUTTONDOWN, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

/// Release the native window and renderer while retaining the Slint component.
/// Slint 1.19 reads this flag synchronously in its Winit hide path. Scope it to windows
/// that can restore their native state after recreation.
pub(crate) fn hide_window_and_release_surface(
    window: &slint::Window,
) -> Result<(), slint::PlatformError> {
    use i_slint_backend_winit::WinitWindowAccessor;

    const FLAG: &str = "SLINT_DESTROY_WINDOW_ON_HIDE";
    if !window.has_winit_window() || std::env::var_os(FLAG).is_some() {
        return window.hide();
    }
    struct RestoreFlag;
    impl Drop for RestoreFlag {
        fn drop(&mut self) {
            std::env::remove_var(FLAG);
        }
    }
    std::env::set_var(FLAG, "1");
    let _restore = RestoreFlag;
    window.hide()
}

/// Shows an OS-owned menu, which is not clipped to the Slint toolbar's client area.
/// `screen_x`/`screen_y` locate the menu's top-left corner in screen coordinates.
#[cfg(target_os = "windows")]
pub fn choose_popup_item(
    hwnd: HWND,
    labels: &[String],
    selected: i32,
    screen_x: i32,
    screen_y: i32,
) -> windows::core::Result<Option<usize>> {
    let items: Vec<_> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| Some((label.as_str(), index as i32 == selected)))
        .collect();
    choose_checkable_popup_item(hwnd, &items, screen_x, screen_y)
}

/// Native popup menu with independently checked items and `None` separators.
pub fn choose_checkable_popup_item(
    hwnd: HWND,
    items: &[Option<(&str, bool)>],
    screen_x: i32,
    screen_y: i32,
) -> windows::core::Result<Option<usize>> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, PostMessageW, SetForegroundWindow,
        TrackPopupMenu, HMENU, MF_CHECKED, MF_SEPARATOR, MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD, WM_NULL,
    };

    struct Menu(HMENU);
    impl Drop for Menu {
        fn drop(&mut self) {
            unsafe { let _ = DestroyMenu(self.0); }
        }
    }

    unsafe {
        let menu = Menu(CreatePopupMenu()?);
        for (index, item) in items.iter().enumerate() {
            let Some((label, checked)) = item else {
                AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null())?;
                continue;
            };
            let label: Vec<u16> = label.replace('&', "&&").encode_utf16().chain(Some(0)).collect();
            let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            AppendMenuW(menu.0, flags, index + 1, PCWSTR(label.as_ptr()))?;
        }
        let _ = SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(menu.0, TPM_RETURNCMD | TPM_NONOTIFY,
            screen_x, screen_y, None, hwnd, None).0;
        // Ensure a subsequent opening also dismisses correctly on an outside click.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        Ok((command > 0).then(|| command as usize - 1)
            .filter(|index| items.get(*index).is_some_and(Option::is_some)))
    }
}

/// Sets the window to be click-through by applying WS_EX_TRANSPARENT and WS_EX_LAYERED styles.
#[allow(dead_code)]
pub fn set_click_through(hwnd: HWND, enable: bool) {
    unsafe {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if enable {
            SetWindowLongW(
                hwnd,
                GWL_EXSTYLE,
                ex_style | (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as i32,
            );
            let _ = SetLayeredWindowAttributes(
                hwnd,
                windows::Win32::Foundation::COLORREF(0),
                255,
                LWA_ALPHA,
            );
        } else {
            SetWindowLongW(
                hwnd,
                GWL_EXSTYLE,
                ex_style & !(WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as i32,
            );
        }
    }
}

/// Sets the window to be a tool window (hides from taskbar).
/// If can_focus is false, it also adds WS_EX_NOACTIVATE to prevent focus stealing.
pub fn set_tool_window(hwnd: HWND, can_focus: bool) {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        };
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        // WS_EX_TOOLWINDOW hides from taskbar
        let mut new_style = (ex_style | WS_EX_TOOLWINDOW.0 as i32) & !(WS_EX_APPWINDOW.0 as i32);

        if can_focus {
            new_style &= !(WS_EX_NOACTIVATE.0 as i32);
        } else {
            new_style |= WS_EX_NOACTIVATE.0 as i32;
        }

        let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, new_style);
    }
}

/// Sets the window to be layered (essential for alpha transparency on Windows).
pub fn set_layered(hwnd: HWND) {
    unsafe {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, ex_style | WS_EX_LAYERED.0 as i32);
        let _ = SetLayeredWindowAttributes(
            hwnd,
            windows::Win32::Foundation::COLORREF(0),
            255,
            LWA_ALPHA,
        );
    }
}

/// Whether the system cursor is inside the window's screen rectangle.
///
/// Slint refreshes a window's hover state only when the pointer moves, so a window that is shown
/// or moved under a stationary pointer keeps its previous hover. Controls that reveal themselves
/// on hover read the real cursor position instead.
#[cfg(target_os = "windows")]
pub fn cursor_inside_window(hwnd: HWND) -> bool {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};

    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return false;
        }
        let mut point = POINT::default();
        if GetCursorPos(&mut point).is_err() {
            return false;
        }
        point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
    }
}

/// Whether the window currently sits in the system's topmost band.
///
/// Slint only forwards `always-on-top` when the level changes, so a window whose native window was
/// destroyed by `hide_window_and_release_surface` comes back without the band. Callers read the
/// real extended style instead of trusting the Slint property.
pub fn is_topmost(hwnd: HWND) -> bool {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST;

        GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as i32 != 0
    }
}

/// Re-applies the topmost band to the window without resizing it, moving it, or stealing focus.
///
/// An application running in fullscreen can push an always-on-top overlay behind itself, so the
/// OCR overlay re-applies HWND_TOPMOST while such an application owns the foreground.
pub fn set_topmost(hwnd: HWND) {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
        };
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

/// Keeps the preview above external source windows and below this app's visible
/// topmost overlays, preserving the overlays' relative order and keyboard focus.
pub fn set_preview_topmost(viewer: HWND) -> Vec<windows::Win32::Foundation::RECT> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetTopWindow, GetWindow, GetWindowThreadProcessId, IsWindowVisible, SetWindowPos,
        GW_HWNDNEXT, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
        WS_EX_TOPMOST,
    };
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(viewer, Some(&mut process));
        if process == 0 {
            return Vec::new();
        }
        let mut overlays = Vec::new();
        let mut input_rects = Vec::new();
        let mut saw_viewer = false;
        let mut needs_raise = false;
        let mut window = GetTopWindow(None).unwrap_or_default();
        // The topmost band precedes ordinary windows. Bound the walk in case
        // another process changes its window list while we inspect it.
        for _ in 0..256 {
            if window.is_invalid() || GetWindowLongW(window, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as i32 == 0 {
                break;
            }
            let mut owner_process = 0;
            GetWindowThreadProcessId(window, Some(&mut owner_process));
            let visible = IsWindowVisible(window).as_bool();
            if window == viewer {
                saw_viewer = true;
            } else if owner_process == process && visible {
                overlays.push(window);
                needs_raise |= saw_viewer;
                if GetWindowLongW(window, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as i32 == 0 {
                    let mut rect = windows::Win32::Foundation::RECT::default();
                    if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(window, &mut rect).is_ok() {
                        input_rects.push(rect);
                    }
                }
            } else if visible && !saw_viewer {
                needs_raise = true;
            }
            window = GetWindow(window, GW_HWNDNEXT).unwrap_or_default();
        }
        // Most frames already have the right order. Reissuing SetWindowPos for
        // every overlay generates window messages/layout work and can stall the
        // same UI thread which owns the low-level input hook.
        if saw_viewer && !needs_raise {
            return input_rects;
        }
        // Raise from back to front so translation/textbox/toolbar windows keep
        // their existing relative order. Insert the preview below the last one.
        for overlay in overlays.iter().rev() {
            set_topmost(*overlay);
        }
        let after = overlays.last().copied().unwrap_or(HWND_TOPMOST);
        let _ = SetWindowPos(
            viewer,
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        input_rects
    }
}

/// Returns true when the foreground window of another process covers its whole monitor, which is
/// how a fullscreen application presents itself (browser, game, video player, ...). This app's own
/// windows are ignored so switching between them never triggers the overlay guard, and merely
/// maximized windows are excluded via IsZoomed.
pub fn foreground_app_is_fullscreen() -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsZoomed,
    };

    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.0.is_null() {
            return false;
        }
        let mut process_id = 0u32;
        let _ = GetWindowThreadProcessId(foreground, Some(&mut process_id));
        if process_id == std::process::id() || IsZoomed(foreground).as_bool() {
            return false;
        }
        let mut window_rect = RECT::default();
        if GetWindowRect(foreground, &mut window_rect).is_err() {
            return false;
        }
        let monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST);
        let mut monitor_info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut monitor_info).as_bool() {
            return false;
        }
        let monitor_rect = monitor_info.rcMonitor;
        window_rect.left <= monitor_rect.left
            && window_rect.top <= monitor_rect.top
            && window_rect.right >= monitor_rect.right
            && window_rect.bottom >= monitor_rect.bottom
    }
}

/// Applies the Mica backdrop effect (Windows 11).
pub fn set_mica_backdrop(hwnd: HWND) {
    unsafe {
        let value = DWMSBT_MAINWINDOW.0 as i32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &value as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Applies the requested theme to the native title bar of the OCR settings window.
///
/// Slint's `dark_theme` property only changes the client area. The non-client title bar is
/// owned by Windows, so it needs the DWM attributes as well to avoid a light title bar above a
/// dark OCR UI (and vice versa).
pub fn set_title_bar_theme(hwnd: HWND, dark: bool) {
    unsafe {
        let dark_mode = if dark { 1i32 } else { 0i32 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );

        // COLORREF stores RGB values in Windows' 0x00BBGGRR layout.
        // Dark caption matches the capture toolbar (#2b2b31), not the old navy client theme.
        let caption_color = COLORREF(if dark { 0x00312b2b } else { 0x00fcfaf8 });
        let text_color = COLORREF(if dark { 0x00fcfaf8 } else { 0x001b1811 });
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption_color as *const _ as *const _,
            std::mem::size_of::<COLORREF>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            &text_color as *const _ as *const _,
            std::mem::size_of::<COLORREF>() as u32,
        );
    }
}

/// Excludes the window from any desktop capture.
pub fn set_exclude_from_capture(hwnd: windows::Win32::Foundation::HWND) {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
        };
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
}

pub(crate) const SELECTOR_TITLE: &str = "OCR Trans - 영역 선택";

#[cfg(test)]
thread_local! {
    static SELECTOR_TRANSITION_APPLIED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Winit can create the HWND on the next event-loop pass. Catch its first show
/// on this UI thread, before Windows starts the opening transition.
pub(crate) fn suppress_selector_transition() -> impl Drop {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetWindowTextW, SetWindowsHookExW, UnhookWindowsHookEx, CWPSTRUCT,
        HC_ACTION, HHOOK, WH_CALLWNDPROC, WM_SHOWWINDOW,
    };

    struct Guard(Option<HHOOK>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(hook) = self.0 {
                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
            }
        }
    }

    unsafe extern "system" fn before_message(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            // WH_CALLWNDPROC supplies a CWPSTRUCT for the duration of this callback.
            let msg = &*(lp.0 as *const CWPSTRUCT);
            if msg.message == WM_SHOWWINDOW && msg.wParam.0 != 0 {
                let mut title = [0u16; 64];
                let len = GetWindowTextW(msg.hwnd, &mut title) as usize;
                if title[..len]
                    .iter()
                    .copied()
                    .eq(SELECTOR_TITLE.encode_utf16())
                {
                    let _applied = disable_window_transitions(msg.hwnd);
                    #[cfg(test)]
                    SELECTOR_TRANSITION_APPLIED.set(_applied);
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }

    let hook = unsafe {
        SetWindowsHookExW(
            WH_CALLWNDPROC,
            Some(before_message),
            None,
            GetCurrentThreadId(),
        )
    };
    if let Err(error) = &hook {
        log::warn!("Could not suppress selector opening transition: {error}");
    }
    Guard(hook.ok())
}

#[test]
fn selector_transitions_are_disabled_before_display() {
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::WindowsAndMessaging::WM_SHOWWINDOW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    let _guard = suppress_selector_transition();
    for (title, expected) in [("Other", false), (SELECTOR_TITLE, true), (SELECTOR_TITLE, true)] {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                &HSTRING::from(title),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            // Exercise the pre-show hook without making a window visible.
            SELECTOR_TRANSITION_APPLIED.set(false);
            let _ = SendMessageW(hwnd, WM_SHOWWINDOW, Some(WPARAM(1)), None);
            DestroyWindow(hwnd).unwrap();
            assert_eq!(SELECTOR_TRANSITION_APPLIED.get(), expected, "{title}");
        }
    }
}

/// Disables window transitions (animations like fade/slide) for the given window.
pub fn disable_window_transitions(hwnd: HWND) -> bool {
    unsafe {
        let value = 1i32;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &value as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
    }
}

/// Starts the standard Win32 title-bar drag behavior for a frameless toolbar.
/// Sending WM_NCLBUTTONDOWN keeps the interaction identical to a native compact overlay.
pub fn begin_window_drag(hwnd: HWND) {
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(LPARAM(0)),
        );
    }
}

/// Opens the native Windows folder picker used for the capture/record destination.
#[cfg(target_os = "windows")]
pub fn pick_folder(owner: Option<isize>) -> Option<std::path::PathBuf> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    #[repr(C)]
    struct BrowseInfoW {
        hwnd_owner: isize,
        pidl_root: *mut c_void,
        display_name: *mut u16,
        title: *const u16,
        flags: u32,
        callback: Option<unsafe extern "system" fn(isize, u32, isize, isize) -> i32>,
        lparam: isize,
        image: i32,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHBrowseForFolderW(info: *const BrowseInfoW) -> *mut c_void;
        fn SHGetPathFromIDListW(item: *const c_void, path: *mut u16) -> i32;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(memory: *mut c_void);
    }

    // BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE
    let title: Vec<u16> = "Select capture folder\0".encode_utf16().collect();
    let mut display_name = [0u16; 260];
    let info = BrowseInfoW {
        hwnd_owner: owner.unwrap_or(0),
        pidl_root: ptr::null_mut(),
        display_name: display_name.as_mut_ptr(),
        title: title.as_ptr(),
        flags: 0x0001 | 0x0040,
        callback: None,
        lparam: 0,
        image: 0,
    };

    let item = unsafe { SHBrowseForFolderW(&info) };
    if item.is_null() {
        return None;
    }

    let mut path = [0u16; 32_768];
    let success = unsafe { SHGetPathFromIDListW(item, path.as_mut_ptr()) != 0 };
    unsafe {
        CoTaskMemFree(item);
    }
    if !success {
        return None;
    }

    let length = path
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(path.len());
    if length == 0 {
        return None;
    }
    Some(std::path::PathBuf::from(OsString::from_wide(
        &path[..length],
    )))
}

#[cfg(not(target_os = "windows"))]
pub fn pick_folder(_owner: Option<isize>) -> Option<std::path::PathBuf> {
    None
}
