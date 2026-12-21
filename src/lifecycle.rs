//! Single-instance activation and notification-area integration. The native broker dispatches
//! messages before the UI starts and then shares the Slint thread's Winit event loop.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::{
    LibraryLoader::GetModuleHandleW,
    ProcessStatus::K32EmptyWorkingSet,
    Threading::{CreateMutexW, GetCurrentProcess, GetCurrentThreadId},
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS_NAME: PCWSTR = w!("OCRTrans.Lifecycle.Broker.v1");
const OWNER_TITLE: PCWSTR = w!("OCRTrans.SingleInstance.v1");
const MUTEX_NAME: PCWSTR = w!("Local\\OCRTrans.SingleInstance.v1");
const ACTIVATE: u32 = WM_APP + 41;
const TRAY_EVENT: u32 = WM_APP + 42;
const TOGGLE_LAST_MODE: u32 = WM_APP + 43;
// shellapi.h defines NIN_KEYSELECT as NIN_SELECT | NINF_KEY (1).
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Restore,
    ToggleLastMode,
    ShowMenu,
    Capture,
    Ocr,
    ToggleTextbox,
    ToggleOverlay,
    Exit,
    TrayUnavailable,
}

#[derive(Default)]
struct TrayMenuState {
    capture_visible: bool,
    ocr_visible: bool,
    textbox_visible: bool,
    overlay_enabled: bool,
}

struct NativeState {
    actions: RefCell<VecDeque<Action>>,
    icon: HICON,
    tray_requested: Cell<bool>,
    tray_added: Cell<bool>,
    taskbar_created: u32,
}

thread_local! { static BROKER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) }; }

fn icon_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: TRAY_EVENT,
        hIcon: icon,
        ..Default::default()
    };
    for (target, value) in data.szTip.iter_mut().zip("OCR Translator".encode_utf16()) {
        *target = value;
    }
    data
}

impl NativeState {
    fn ensure_icon(&self, hwnd: HWND) -> anyhow::Result<()> {
        if self.tray_added.get() {
            return Ok(());
        }
        let mut data = icon_data(hwnd, self.icon);
        unsafe {
            anyhow::ensure!(
                Shell_NotifyIconW(NIM_ADD, &data).as_bool(),
                "Unable to add the tray icon"
            );
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            if !Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool() {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                anyhow::bail!("Unable to configure the tray icon");
            }
        }
        self.tray_added.set(true);
        Ok(())
    }
}

/// Remove the icon before the existing hard-exit path (which does not run destructors).
pub(crate) fn remove_tray_icon() {
    BROKER.with(|broker| {
        let hwnd = broker.get();
        if !hwnd.0.is_null() {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd, HICON::default()));
            }
        }
    });
}

/// Called on the UI thread by the global shortcut. Toggle the last mode's controls; the
/// restore branch shares mode selection, frame restoration and focus with tray activation.
pub(crate) fn request_restore_last_mode() {
    BROKER.with(|broker| {
        let hwnd = broker.get();
        if !hwnd.0.is_null() {
            unsafe {
                SendMessageW(hwnd, TOGGLE_LAST_MODE, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        }
    });
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
    }
    let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const NativeState).as_ref();
    if let Some(state) = state {
        let action = match message {
            ACTIVATE => Some(Action::Restore),
            TOGGLE_LAST_MODE => Some(Action::ToggleLastMode),
            TRAY_EVENT => match (lp.0 as u32) & 0xffff {
                WM_LBUTTONDBLCLK | NIN_KEYSELECT => Some(Action::Restore),
                WM_CONTEXTMENU => Some(Action::ShowMenu),
                _ => None,
            },
            id if state.taskbar_created != 0 && id == state.taskbar_created => {
                state.tray_added.set(false);
                if state.tray_requested.get() && state.ensure_icon(hwnd).is_err() {
                    Some(Action::TrayUnavailable)
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(action) = action {
            state.actions.borrow_mut().push_back(action);
            // The broker already runs on the UI thread. Only restart timers here,
            // leaving the queued action for dispatch outside the window procedure.
            wake_ui();
            // GetMessage can dispatch a sent message and then keep waiting. A posted message
            // lets the cold tray loop process the queued action outside this window procedure.
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
    if message == ACTIVATE || message == TRAY_EVENT || message == TOGGLE_LAST_MODE {
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, message, wp, lp)
}

struct InstanceLock(HANDLE);

impl InstanceLock {
    fn acquire() -> anyhow::Result<Option<Self>> {
        Self::acquire_named(MUTEX_NAME)
    }

    fn acquire_named(name: PCWSTR) -> anyhow::Result<Option<Self>> {
        unsafe {
            let handle = CreateMutexW(None, false, name)?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                Ok(None)
            } else {
                Ok(Some(Self(handle)))
            }
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) struct NativeHost {
    hwnd: HWND,
    state: Box<NativeState>,
    lock: RefCell<Option<InstanceLock>>,
}

impl NativeHost {
    /// None means the existing instance received activation; do not initialize another UI.
    pub(crate) fn start() -> anyhow::Result<Option<Self>> {
        let settings = crate::settings::load_app_settings();
        // Respect an enabled instance even when launched from a different working directory.
        let restore_existing = !crate::autostart::requested();
        if Self::activate_existing(restore_existing) {
            return Ok(None);
        }
        let lock = if settings.single_instance {
            match InstanceLock::acquire()? {
                Some(lock) => Some(lock),
                None => {
                    // The winning process may still be constructing its broker window.
                    for _ in 0..100 {
                        if Self::activate_existing(restore_existing) {
                            return Ok(None);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                    anyhow::bail!("The existing OCR Translator instance is not responding");
                }
            }
        } else {
            None
        };
        let host = Self::create(lock)?;
        if settings.minimize_to_tray {
            // Keep startup usable if Explorer is unavailable. Closing will retry adding it.
            if let Err(error) = host.set_tray(true) {
                log::warn!("{error}");
            }
        }
        Ok(Some(host))
    }

    fn create(lock: Option<InstanceLock>) -> anyhow::Result<Self> {
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: module.into(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // Registration is per process. Tests may create a second broker in the same process.
            RegisterClassW(&class);
            let icon = LoadImageW(
                Some(module.into()),
                PCWSTR(1usize as *const u16),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )?;
            let state = Box::new(NativeState {
                actions: RefCell::new(VecDeque::new()),
                icon: HICON(icon.0),
                tray_requested: Cell::new(false),
                tray_added: Cell::new(false),
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            });
            // A hidden top-level window receives Explorer's TaskbarCreated broadcast.
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS_NAME,
                if lock.is_some() { OWNER_TITLE } else { w!("") },
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(module.into()),
                Some(state.as_ref() as *const NativeState as *const _),
            )?;
            BROKER.with(|broker| broker.set(hwnd));
            let host = Self {
                hwnd,
                state,
                lock: RefCell::new(lock),
            };
            Ok(host)
        }
    }

    pub(crate) fn start_in_tray(&self) -> bool {
        // If Explorer could not create the icon, keep the controls visible and recoverable.
        crate::autostart::requested() && self.state.tray_added.get()
    }

    /// Dispatch the tray and registered Win32 hotkeys without starting the Slint or Tokio UI.
    /// Keep the first feature action queued so the regular UI callbacks can handle it.
    pub(crate) fn wait_in_tray(&self) -> anyhow::Result<bool> {
        loop {
            let action = self.state.actions.borrow_mut().pop_front();
            match action {
                Some(Action::ShowMenu) => {
                    // Match the overlay checkbox's initial state in the OCR window.
                    if let Some(action) = self.choose_tray_action(TrayMenuState {
                        overlay_enabled: true,
                        ..Default::default()
                    }) {
                        self.state.actions.borrow_mut().push_front(action);
                    }
                    continue;
                }
                Some(Action::Exit) => return Ok(false),
                Some(action) => {
                    self.state.actions.borrow_mut().push_front(action);
                    return Ok(true);
                }
                None => {}
            }
            // global-hotkey's native window delivers events onto this queue during dispatch.
            // The normal hotkey worker drains the queue after initialization.
            if !global_hotkey::GlobalHotKeyEvent::receiver().is_empty() {
                return Ok(true);
            }

            let mut message = MSG::default();
            unsafe {
                match GetMessageW(&mut message, None, 0, 0).0 {
                    -1 => return Err(windows::core::Error::from_thread().into()),
                    0 => return Ok(false),
                    _ => {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
    }

    fn activate_existing(restore: bool) -> bool {
        unsafe {
            let Ok(hwnd) = FindWindowW(CLASS_NAME, OWNER_TITLE) else {
                return false;
            };
            if !restore {
                return true;
            }
            let mut process = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            let _ = AllowSetForegroundWindow(process);
            PostMessageW(Some(hwnd), ACTIVATE, WPARAM(0), LPARAM(0)).is_ok()
        }
    }
    fn set_single_instance(&self, enabled: bool) -> anyhow::Result<()> {
        if enabled && self.lock.borrow().is_none() {
            let lock = InstanceLock::acquire()?.ok_or_else(|| {
                anyhow::anyhow!(
                    "Another OCR Translator instance already has Single instance enabled"
                )
            })?;
            unsafe {
                SetWindowTextW(self.hwnd, OWNER_TITLE)?;
            }
            *self.lock.borrow_mut() = Some(lock);
        } else if !enabled {
            unsafe {
                SetWindowTextW(self.hwnd, w!(""))?;
            }
            self.lock.borrow_mut().take();
        }
        Ok(())
    }

    fn set_tray(&self, enabled: bool) -> anyhow::Result<()> {
        self.state.tray_requested.set(enabled);
        if enabled {
            self.state.ensure_icon(self.hwnd)?;
        } else {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data(self.hwnd, self.state.icon));
            }
            self.state.tray_added.set(false);
        }
        Ok(())
    }

    fn take_actions(&self) -> Vec<Action> {
        self.state.actions.borrow_mut().drain(..).collect()
    }

    fn choose_tray_action(&self, state: TrayMenuState) -> Option<Action> {
        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        let items = [
            Some(("Capture", state.capture_visible)),
            Some(("OCR", state.ocr_visible)),
            None,
            Some(("Textbox", state.textbox_visible)),
            Some(("Overlay", state.overlay_enabled)),
            None,
            Some(("Exit", false)),
        ];
        match crate::win_utils::choose_checkable_popup_item(self.hwnd, &items, cursor.x, cursor.y) {
            Ok(Some(0)) => Some(Action::Capture),
            Ok(Some(1)) => Some(Action::Ocr),
            Ok(Some(3)) => Some(Action::ToggleTextbox),
            Ok(Some(4)) => Some(Action::ToggleOverlay),
            Ok(Some(6)) => Some(Action::Exit),
            Err(error) => {
                log::warn!("Unable to open the tray menu: {error}");
                None
            }
            _ => None,
        }
    }
}

impl Drop for NativeHost {
    fn drop(&mut self) {
        let _ = self.set_tray(false);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        BROKER.with(|broker| broker.set(HWND::default()));
    }
}

use crate::win_utils::hide_window_and_release_surface;
use crate::{
    CaptureFrameWindow, CaptureToolbarWindow, MainWindow, RecordingBorderWindow,
    ShortcutSettingsWindow,
};
use slint::ComponentHandle;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

thread_local! {
    static UI_TIMERS: RefCell<std::rc::Weak<UiTimers>> = const { RefCell::new(std::rc::Weak::new()) };
}

pub(crate) struct UiTimers {
    lifecycle: slint::Timer,
    overlay: [slint::Timer; 2],
    activity: Cell<bool>,
}

impl UiTimers {
    fn pause(&self) {
        self.lifecycle.stop();
        for timer in &self.overlay {
            timer.stop();
        }
    }

    fn resume(&self) {
        self.activity.set(true);
        if !self.lifecycle.running() {
            self.lifecycle.restart();
            for timer in &self.overlay {
                timer.restart();
            }
        }
    }
}

pub(crate) fn wake_ui() {
    if let Some(timers) = UI_TIMERS.with(|slot| slot.borrow().upgrade()) {
        timers.resume();
    }
}

fn release_idle_memory() {
    use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};

    skia_safe::graphics::purge_all_caches();
    // HEAP_OPTIMIZE_RESOURCES_INFORMATION from winnt.h (version 1, flags 0).
    // A null heap requests decommit of unused pages across the process heaps.
    let options = [1u32, 0];
    unsafe {
        if let Err(error) = HeapSetInformation(
            None,
            HeapOptimizeResources,
            Some(options.as_ptr().cast()),
            std::mem::size_of_val(&options),
        ) {
            log::debug!("Unable to compact idle heaps: {error}");
        }
        if let Err(error) = K32EmptyWorkingSet(GetCurrentProcess()).ok() {
            log::debug!("Unable to trim the tray working set: {error}");
        }
    }
}

const TRAY_IDLE_DELAY: Duration = Duration::from_secs(5);

#[derive(Default)]
struct TrayIdleMemory {
    idle_since: Option<Instant>,
    trimmed: bool,
}

impl TrayIdleMemory {
    fn should_trim(&mut self, idle: bool, now: Instant, last_job: Option<Instant>) -> bool {
        if !idle {
            *self = Self::default();
            return false;
        }
        if self.idle_since.zip(last_job).is_some_and(|(idle, job)| job > idle) {
            *self = Self::default();
        }
        if self.trimmed || now.duration_since(*self.idle_since.get_or_insert(now)) < TRAY_IDLE_DELAY
        {
            return false;
        }
        self.trimmed = true;
        true
    }
}

fn any_native_window_visible() -> bool {
    unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd).as_bool() {
            // Winit 0.30 sets WS_VISIBLE on its event target to receive WM_PAINT.
            // Windows can give that nominally zero-sized window a nonempty frame.
            let mut class = [0u16; 64];
            let len = GetClassNameW(hwnd, &mut class) as usize;
            if class[..len].iter().copied().eq("Winit Thread Event Target".encode_utf16()) {
                return BOOL(1);
            }
            *(found.0 as *mut bool) = true;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut found = false;
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(visit),
            LPARAM(&mut found as *mut bool as isize),
        );
    }
    found
}

fn focus_window(window: &slint::Window) {
    use i_slint_backend_winit::WinitWindowAccessor;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window.with_winit_window(|native| {
        native.set_minimized(false);
        native.focus_window();
        if let Ok(handle) = native.window_handle() {
            if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                unsafe {
                    let _ = SetForegroundWindow(HWND(handle.hwnd.get() as _));
                }
            }
        }
    });
}

fn hide_control_windows(
    main: &slint::Weak<MainWindow>,
    toolbar: &slint::Weak<CaptureToolbarWindow>,
    frame: &slint::Weak<CaptureFrameWindow>,
    shortcuts: &slint::Weak<ShortcutSettingsWindow>,
) {
    if let Some(main) = main.upgrade() {
        let _ = hide_window_and_release_surface(main.window());
    }
    if let Some(toolbar) = toolbar.upgrade() {
        let _ = hide_window_and_release_surface(toolbar.window());
    }
    if let Some(frame) = frame.upgrade() {
        let _ = hide_window_and_release_surface(frame.window());
    }
    if let Some(shortcuts) = shortcuts.upgrade() {
        let _ = hide_window_and_release_surface(shortcuts.window());
    }
}

/// Return false when the selected control window is hidden, so the caller restores it.
fn hide_last_mode_if_visible(
    mode: &str,
    main: &MainWindow,
    toolbar: &slint::Weak<CaptureToolbarWindow>,
    frame: &slint::Weak<CaptureFrameWindow>,
    shortcuts: &slint::Weak<ShortcutSettingsWindow>,
) -> bool {
    let visible = if mode == "capture" {
        toolbar.upgrade().is_some_and(|toolbar| toolbar.window().is_visible())
    } else {
        main.window().is_visible()
    };
    if visible {
        // This shortcut must also work with Minimize to tray disabled: do not use the
        // close callback, which can exit the process. The registered hotkey restores it.
        hide_control_windows(&main.as_weak(), toolbar, frame, shortcuts);
    }
    visible
}

pub(crate) fn register_callbacks(
    host: NativeHost,
    main: &MainWindow,
    toolbar: &CaptureToolbarWindow,
    frame: &CaptureFrameWindow,
    shortcuts: &ShortcutSettingsWindow,
    state: Arc<Mutex<crate::state::AppState>>,
    recorder: Arc<Mutex<Option<crate::capture::ScreenRecorder>>>,
    border: &RecordingBorderWindow,
    overlay: [slint::Timer; 2],
) -> Rc<UiTimers> {
    let host = Rc::new(host);
    let settings = crate::settings::load_app_settings();
    main.set_single_instance(settings.single_instance);
    main.set_minimize_to_tray(settings.minimize_to_tray);

    let mut registered_autostart = match crate::autostart::is_enabled() {
        Ok(enabled) => enabled,
        Err(error) => {
            main.set_lifecycle_error(error.to_string().into());
            false
        }
    };
    if registered_autostart && !settings.minimize_to_tray {
        // Also reconcile a manually edited INI file with the prerequisite.
        match crate::autostart::set_enabled(false) {
            Ok(()) => registered_autostart = false,
            Err(error) => main.set_lifecycle_error(error.to_string().into()),
        }
    }
    main.set_autostart(registered_autostart && settings.minimize_to_tray);
    let saved_autostart = Cell::new(registered_autostart);

    let options_main = main.as_weak();
    let options_host = host.clone();
    main.on_lifecycle_options_changed(move || {
        let Some(main) = options_main.upgrade() else {
            return;
        };
        let previous = crate::settings::load_app_settings();
        let single = main.get_single_instance();
        let tray = single && main.get_minimize_to_tray();
        let previous_autostart = saved_autostart.get();
        let autostart = tray && main.get_autostart();
        let result = options_host
            .set_single_instance(single)
            .and_then(|()| options_host.set_tray(tray))
            .and_then(|()| {
                if autostart != previous_autostart {
                    crate::autostart::set_enabled(autostart)
                } else {
                    Ok(())
                }
            });
        match result {
            Ok(()) => {
                main.set_minimize_to_tray(tray);
                main.set_autostart(autostart);
                saved_autostart.set(autostart);
                main.set_lifecycle_error("".into());
                crate::settings::save_lifecycle_options(single, tray);
                // Another launch must see the new setting immediately.
                crate::settings::flush_settings();
            }
            Err(error) => {
                let _ = options_host.set_single_instance(previous.single_instance);
                let _ = options_host.set_tray(previous.minimize_to_tray);
                main.set_single_instance(previous.single_instance);
                main.set_minimize_to_tray(previous.minimize_to_tray);
                main.set_autostart(previous_autostart && previous.minimize_to_tray);
                main.set_lifecycle_error(error.to_string().into());
            }
        }
    });

    let close_main = main.as_weak();
    let close_toolbar = toolbar.as_weak();
    let close_frame = frame.as_weak();
    let close_shortcuts = shortcuts.as_weak();
    let close_host = host.clone();
    let just_closed = Rc::new(Cell::new(false));
    let mark_closed = just_closed.clone();
    let close_recorder = recorder.clone();
    let close_border = border.as_weak();
    let close: Rc<dyn Fn(&str)> = Rc::new(move |mode| {
        let settings = crate::settings::load_app_settings();
        if !settings.single_instance || !settings.minimize_to_tray {
            crate::capture_workflow::shutdown_and_exit(&close_recorder, &close_border);
        }
        // Never hide the controls unless the notification icon is actually available.
        if let Err(error) = close_host.set_tray(true) {
            log::warn!("Cannot hide to tray: {error}");
            if let Some(main) = close_main.upgrade() {
                main.set_lifecycle_error(error.to_string().into());
                main.invoke_mode_toggle_clicked("ocr".into());
            }
            return;
        }
        crate::settings::save_app_mode(mode);
        let (main, toolbar, frame, shortcuts) = (
            close_main.clone(),
            close_toolbar.clone(),
            close_frame.clone(),
            close_shortcuts.clone(),
        );
        // Do not change native windows while Winit is dispatching the close/button event.
        let mark_closed = mark_closed.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            hide_control_windows(&main, &toolbar, &frame, &shortcuts);
            mark_closed.set(true);
        });
    });
    let main_close = close.clone();
    main.window().on_close_requested(move || {
        main_close("ocr");
        slint::CloseRequestResponse::KeepWindowShown
    });
    let button_close = close.clone();
    toolbar.on_close_clicked(move || button_close("capture"));
    toolbar.window().on_close_requested(move || {
        close("capture");
        slint::CloseRequestResponse::KeepWindowShown
    });

    let main = main.as_weak();
    let toolbar = toolbar.as_weak();
    let frame = frame.as_weak();
    let shortcuts = shortcuts.as_weak();
    let border = border.as_weak();
    let timers = Rc::new(UiTimers {
        lifecycle: slint::Timer::default(),
        overlay,
        activity: Cell::new(false),
    });
    let weak_timers = Rc::downgrade(&timers);
    UI_TIMERS.with(|slot| slot.replace(weak_timers.clone()));
    let mut idle_memory = TrayIdleMemory::default();
    let mut next_memory_check = Instant::now();
    timers.lifecycle.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(50),
        move || {
            let Some(timers) = weak_timers.upgrade() else { return };
            let actions = host.take_actions();
            let now = Instant::now();
            let closed = just_closed.replace(false);
            if timers.activity.replace(false) || !actions.is_empty() || closed {
                idle_memory = TrayIdleMemory::default();
            } else if now >= next_memory_check {
                next_memory_check = now + Duration::from_secs(1);
                let (busy, last_job) = {
                    let state = state.lock().unwrap();
                    (
                        state.is_running
                            || state.recording
                            || state.pending_selection.is_some()
                            || state.scroll_cancel.is_some()
                            || state.toolbar_jobs > 0,
                        state.last_toolbar_job_finished,
                    )
                };
                let idle = host.state.tray_added.get() && !busy && !any_native_window_visible();
                if idle_memory.should_trim(idle, now, last_job) {
                    timers.pause();
                    release_idle_memory();
                }
            }
            for action in actions {
                let Some(main) = main.upgrade() else {
                    continue;
                };
                // Open the menu after native message dispatch has returned, and read the
                // current UI state so changes from the toolbar/checkbox are reflected too.
                let action = if action == Action::ShowMenu {
                    let capture_visible = toolbar
                        .upgrade()
                        .is_some_and(|toolbar| toolbar.window().is_visible());
                    let Some(action) = host.choose_tray_action(TrayMenuState {
                        capture_visible,
                        ocr_visible: main.window().is_visible(),
                        textbox_visible: main.get_use_textbox(),
                        overlay_enabled: main.get_overlay_visible(),
                    }) else {
                        continue;
                    };
                    action
                } else {
                    action
                };
                match action {
                    Action::ToggleLastMode => {
                        let mode = crate::settings::load_app_settings().app_mode;
                        if hide_last_mode_if_visible(&mode, &main, &toolbar, &frame, &shortcuts) {
                            continue;
                        }
                    }
                    Action::Exit => {
                        crate::capture_workflow::shutdown_and_exit(&recorder, &border);
                    }
                    Action::Capture => {
                        if let Some(toolbar) = toolbar.upgrade() {
                            if toolbar.window().is_visible() {
                                let _ = hide_window_and_release_surface(toolbar.window());
                                if let Some(frame) = frame.upgrade() {
                                    let _ = hide_window_and_release_surface(frame.window());
                                }
                                continue;
                            }
                        }
                    }
                    Action::Ocr if main.window().is_visible() => {
                        let _ = hide_window_and_release_surface(main.window());
                        continue;
                    }
                    Action::ToggleTextbox => {
                        if let Some(toolbar) = toolbar.upgrade() {
                            toolbar.invoke_textbox_toggle_clicked();
                        }
                        continue;
                    }
                    Action::ToggleOverlay => {
                        let visible = !main.get_overlay_visible();
                        main.set_overlay_visible(visible);
                        main.invoke_overlay_toggle_clicked(visible);
                        continue;
                    }
                    _ => {}
                }
                let mode = match action {
                    Action::Capture => "capture".to_string(),
                    Action::Ocr | Action::TrayUnavailable => "ocr".to_string(),
                    _ => crate::settings::load_app_settings().app_mode,
                };
                if action == Action::TrayUnavailable {
                    main.set_lifecycle_error(
                        "Unable to restore the tray icon. Close the window to retry.".into(),
                    );
                }
                if mode != "capture" {
                    if let Some(frame) = frame.upgrade() {
                        let _ = hide_window_and_release_surface(frame.window());
                    }
                }
                main.invoke_mode_toggle_clicked(mode.clone().into());
                let main = main.as_weak();
                let toolbar = toolbar.clone();
                let frame = frame.clone();
                slint::Timer::single_shot(Duration::from_millis(20), move || {
                    if mode == "capture" {
                        if let Some(toolbar) = toolbar.upgrade() {
                            if toolbar.get_frame_mode() && !toolbar.get_recording() {
                                if let Some(frame) = frame.upgrade() {
                                    crate::capture_workflow::show_capture_frame(&frame, false);
                                }
                            }
                            focus_window(toolbar.window());
                        }
                    } else if let Some(main) = main.upgrade() {
                        focus_window(main.window());
                    }
                });
            }
        },
    );
    timers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_mode_toggle_hides_controls_and_keeps_capture_and_output_state() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

        struct Headless;
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let main = MainWindow::new().unwrap();
        let toolbar = CaptureToolbarWindow::new().unwrap();
        let frame = CaptureFrameWindow::new().unwrap();
        let shortcuts = ShortcutSettingsWindow::new().unwrap();
        main.set_use_textbox(true);
        main.set_overlay_visible(true);
        toolbar.set_frame_mode(true);
        toolbar.set_recording(true);
        for mode in ["ocr", "capture"] {
            let toggle = || hide_last_mode_if_visible(
                mode, &main, &toolbar.as_weak(), &frame.as_weak(), &shortcuts.as_weak(),
            );
            assert!(!toggle());
            for _ in 0..2 {
                if mode == "capture" {
                    toolbar.show().unwrap();
                    frame.show().unwrap();
                } else {
                    main.show().unwrap();
                }
                shortcuts.show().unwrap();
                assert!(toggle());
                assert!(!main.window().is_visible());
                assert!(!toolbar.window().is_visible());
                assert!(!frame.window().is_visible());
                assert!(!shortcuts.window().is_visible());
                // Hidden controls take the common restoration path on the next press.
                assert!(!toggle());
                assert!(main.get_use_textbox());
                assert!(main.get_overlay_visible());
                assert!(toolbar.get_frame_mode());
                assert!(toolbar.get_recording());
            }
        }
    }

    // Child-process entry point: exercise Windows' cross-process named object lifetime.
    #[test]
    fn named_instance_lock_probe() {
        let Ok(name) = std::env::var("OCR_TRANS_TEST_MUTEX") else {
            return;
        };
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let lock = InstanceLock::acquire_named(PCWSTR(name.as_ptr())).unwrap();
        let expected = std::env::var("OCR_TRANS_TEST_MUTEX_AVAILABLE").unwrap() == "true";
        assert_eq!(lock.is_some(), expected);
    }

    #[test]
    fn single_instance_lock_excludes_other_processes_and_releases_on_drop() {
        let name = format!("Local\\OCRTrans.Test.{}", uuid::Uuid::new_v4());
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let lock = InstanceLock::acquire_named(PCWSTR(wide.as_ptr()))
            .unwrap()
            .unwrap();
        let probe = |available: bool| {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "lifecycle::tests::named_instance_lock_probe",
                    "--nocapture",
                ])
                .env("OCR_TRANS_TEST_MUTEX", &name)
                .env("OCR_TRANS_TEST_MUTEX_AVAILABLE", available.to_string())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        probe(false);
        drop(lock);
        probe(true);
    }

    #[test]
    fn native_activation_and_tray_restore_while_shortcut_queues_toggle() {
        let host = NativeHost::create(None).unwrap();
        unsafe {
            SendMessageW(host.hwnd, ACTIVATE, Some(WPARAM(0)), Some(LPARAM(0)));
            // Version 4 notifications encode the icon ID in the upper word.
            SendMessageW(
                host.hwnd,
                TRAY_EVENT,
                Some(WPARAM(0)),
                Some(LPARAM(((1 << 16) | WM_LBUTTONDBLCLK) as isize)),
            );
            SendMessageW(
                host.hwnd,
                TRAY_EVENT,
                Some(WPARAM(0)),
                Some(LPARAM(((1 << 16) | WM_LBUTTONUP) as isize)),
            );
        }
        request_restore_last_mode();
        assert_eq!(
            host.take_actions(),
            [Action::Restore, Action::Restore, Action::ToggleLastMode]
        );
        assert!(host.take_actions().is_empty());
        assert!(!host.state.tray_added.get());
    }

    #[test]
    fn cold_tray_dispatches_native_activation_and_hands_it_to_ui() {
        let host = NativeHost::create(None).unwrap();
        unsafe {
            PostMessageW(Some(host.hwnd), ACTIVATE, WPARAM(0), LPARAM(0)).unwrap();
        }
        assert!(host.wait_in_tray().unwrap());
        assert_eq!(host.take_actions(), [Action::Restore]);

        host.state.actions.borrow_mut().push_back(Action::Exit);
        assert!(!host.wait_in_tray().unwrap());
        assert!(host.take_actions().is_empty());
    }

    #[test]
    fn winit_event_target_allows_idle_and_native_activation_resumes_timers() {
        let host = NativeHost::create(None).unwrap();
        let backend = i_slint_backend_winit::Backend::builder().build().unwrap();
        slint::platform::set_platform(Box::new(backend)).unwrap();
        let _main = MainWindow::new().unwrap();
        assert!(!any_native_window_visible());

        let timers = Rc::new(UiTimers {
            lifecycle: slint::Timer::default(),
            overlay: Default::default(),
            activity: Cell::new(false),
        });
        UI_TIMERS.with(|slot| slot.replace(Rc::downgrade(&timers)));
        let all = [&timers.lifecycle, &timers.overlay[0], &timers.overlay[1]];
        let ticks = Rc::new(Cell::new(0));
        for timer in all {
            let ticks = ticks.clone();
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(10), move || {
                ticks.set(ticks.get() + 1);
                if ticks.get() == 3 {
                    slint::quit_event_loop().unwrap();
                }
            });
        }
        timers.pause();
        assert!(all.iter().all(|timer| !timer.running()));
        unsafe {
            PostMessageW(Some(host.hwnd), ACTIVATE, WPARAM(0), LPARAM(0)).unwrap();
        }
        slint::Timer::single_shot(Duration::from_secs(2), || {
            slint::quit_event_loop().unwrap();
        });
        slint::run_event_loop_until_quit().unwrap();
        assert_eq!(host.take_actions(), [Action::Restore]);
        assert!(ticks.get() >= 3);
        assert!(all.iter().all(|timer| timer.running()));
        assert!(timers.activity.replace(false));
        timers.pause();
        wake_ui();
        assert!(all.iter().all(|timer| timer.running()));
    }

    #[test]
    fn trims_once_after_sustained_idle_and_rearms_after_activity() {
        let mut memory = TrayIdleMemory::default();
        let start = Instant::now();
        let delay = TRAY_IDLE_DELAY;
        assert!(!memory.should_trim(true, start, None));
        assert!(!memory.should_trim(false, start + delay, None));
        assert!(!memory.should_trim(true, start + delay * 2, None));
        assert!(memory.should_trim(true, start + delay * 3, None));
        assert!(!memory.should_trim(true, start + delay * 4, None));
        let finished = Some(start + delay * 4 + Duration::from_millis(1));
        assert!(!memory.should_trim(true, start + delay * 5, finished));
        assert!(memory.should_trim(true, start + delay * 6, finished));
    }
}
