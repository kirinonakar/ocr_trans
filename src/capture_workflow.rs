use crate::state::{AppState, SelectionPurpose};
use crate::text_layout::*;
use crate::{
    api, capture, ocr, win_utils, CaptureFrameWindow, CaptureToolbarWindow, MainWindow,
    OverlayWindow, RecordingBorderWindow, SelectionWindow, TextboxWindow,
};
use anyhow::{Context, Result};
use global_hotkey::{hotkey::HotKey, GlobalHotKeyManager};
use i_slint_backend_winit::WinitWindowAccessor;
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) fn selection_pixel_at(state: &AppState, x: f32, y: f32) -> Option<image::Rgba<u8>> {
    if state.pending_selection != Some(SelectionPurpose::ColorPicker) {
        return None;
    }
    let screenshot = state.selection_screenshot.as_ref()?;
    let scale = state.selection_scale.max(1.0);
    let local_x = (x * scale).round() as i32;
    let local_y = (y * scale).round() as i32;
    if local_x < 0
        || local_y < 0
        || local_x >= screenshot.width() as i32
        || local_y >= screenshot.height() as i32
    {
        return None;
    }
    Some(selection_pixel(screenshot, local_x as usize, local_y as usize))
}

fn selection_pixel(
    screenshot: &slint::SharedPixelBuffer<slint::Rgba8Pixel>,
    x: usize,
    y: usize,
) -> image::Rgba<u8> {
    let pixel = screenshot.as_slice()[y * screenshot.width() as usize + x];
    image::Rgba([pixel.r, pixel.g, pixel.b, pixel.a])
}

fn selection_magnifier_pixels(state: &AppState, x: f32, y: f32) -> Option<image::RgbaImage> {
    let screenshot = state.selection_screenshot.as_ref()?;
    let scale = state.selection_scale.max(1.0);
    let center_x = (x * scale).round() as i32;
    let center_y = (y * scale).round() as i32;

    if center_x < 0
        || center_y < 0
        || center_x >= screenshot.width() as i32
        || center_y >= screenshot.height() as i32
    {
        return None;
    }

    let mut pixels = image::RgbaImage::from_pixel(9, 9, image::Rgba([15, 23, 42, 255]));
    for preview_y in 0..9 {
        for preview_x in 0..9 {
            let source_x = center_x + preview_x as i32 - 4;
            let source_y = center_y + preview_y as i32 - 4;
            if source_x >= 0
                && source_y >= 0
                && source_x < screenshot.width() as i32
                && source_y < screenshot.height() as i32
            {
                pixels.put_pixel(
                    preview_x,
                    preview_y,
                    selection_pixel(screenshot, source_x as usize, source_y as usize),
                );
            }
        }
    }

    Some(pixels)
}

pub(crate) fn selection_magnifier_at(
    state: &AppState,
    x: f32,
    y: f32,
    selection: capture::CaptureRect,
) -> Option<(slint::Image, capture::CaptureRect)> {
    let pixels = selection_magnifier_pixels(state, x, y)?;
    let scale = state.selection_scale.max(1.0);
    // Express the final physical capture bounds relative to the 9x9 preview's top-left pixel.
    let bounds = capture::CaptureRect {
        x: selection.x - state.selection_origin_x - (x * scale).round() as i32 + 4,
        y: selection.y - state.selection_origin_y - (y * scale).round() as i32 + 4,
        width: selection.width,
        height: selection.height,
    };
    Some((rgba_to_slint_image(pixels), bounds))
}

/// Return a screenshot-local physical pixel, independent of desktop origin and DPI scaling.
pub(crate) fn nudged_selection_position(
    state: &AppState,
    x: f32,
    y: f32,
    dx: i32,
    dy: i32,
) -> Option<(i32, i32)> {
    let screenshot = state.selection_screenshot.as_ref()?;
    if screenshot.width() == 0 || screenshot.height() == 0 {
        return None;
    }
    let scale = state.selection_scale.max(1.0);
    Some((
        ((x * scale).round() as i32 + dx).clamp(0, screenshot.width() as i32 - 1),
        ((y * scale).round() as i32 + dy).clamp(0, screenshot.height() as i32 - 1),
    ))
}

pub(crate) fn sync_capture_state(state: &mut AppState, main: &MainWindow) {
    state.api_endpoint = main.get_api_endpoint().to_string();
    state.api_key = main.get_api_key().to_string();
    state.model_name = main.get_model_name().to_string();
    state.interval_sec = main.get_interval();
    state.system_prompt = main.get_system_prompt().to_string();
    state.translation_glossary = main.get_translation_glossary().to_string();
    state.temperature = main.get_temperature();
    state.thinking_level = main.get_thinking_level().to_string();
    state.provider = main.get_api_type().to_string();
    state.base_font_size = main.get_base_font_size();
    state.overlay_bg_color = main.get_overlay_bg_color();
    state.overlay_text_color = main.get_overlay_text_color();
    state.overlay_bg_opacity = main.get_overlay_bg_opacity();
    state.use_textbox = main.get_use_textbox();
    state.capture_folder = main.get_capture_folder().to_string();
}

pub(crate) fn make_api_client(http: &reqwest::Client, main: &MainWindow) -> api::ApiClient {
    api::ApiClient::new(
        http.clone(),
        main.get_api_endpoint().to_string(),
        main.get_api_key().to_string(),
        main.get_model_name().to_string(),
        main.get_system_prompt().to_string(),
        main.get_temperature(),
        main.get_thinking_level().to_string(),
        main.get_api_type().to_string(),
    )
    .with_context(&main.get_translation_glossary(), &[])
}

pub(crate) fn physical_selection_rect(
    state: &AppState,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
) -> capture::CaptureRect {
    let scale = if state.selection_scale > 0.0 {
        state.selection_scale
    } else {
        1.0
    };
    capture::CaptureRect {
        x: state.selection_origin_x + (x * scale).round() as i32,
        y: state.selection_origin_y + (y * scale).round() as i32,
        width: (width * scale).round() as i32,
        height: (height * scale).round() as i32,
    }
}

/// Window position in physical desktop pixels. Logical positions are re-interpreted through the
/// DPI scale of the monitor a window is created on, which moves the selector and the overlay to
/// the wrong display whenever their region is not on the primary monitor.
pub(crate) fn physical_window_position(x: i32, y: i32) -> slint::WindowPosition {
    slint::WindowPosition::Physical(slint::PhysicalPosition::new(x, y))
}

/// Window size in physical desktop pixels, so a native window lines up exactly with the captured
/// pixels instead of the logical size of whatever monitor it was created on.
pub(crate) fn physical_window_size(width: u32, height: u32) -> slint::WindowSize {
    slint::WindowSize::Physical(slint::PhysicalSize::new(width.max(1), height.max(1)))
}

pub(crate) fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{:02}:{:02}", (seconds / 60) % 60, seconds % 60)
}

pub(crate) fn current_recording_elapsed(state: &AppState) -> Duration {
    let Some(started) = state.recording_started_at else {
        return Duration::ZERO;
    };
    let paused = state.recording_paused_total
        + state
            .recording_paused_at
            .map(|at| at.elapsed())
            .unwrap_or_default();
    started.elapsed().saturating_sub(paused)
}

pub(crate) fn sync_capture_toolbar_size(toolbar: &CaptureToolbarWindow) {
    let height = if toolbar.get_recording()
        || (toolbar.get_status_text().is_empty() && toolbar.get_active_tooltip().is_empty())
    {
        48.0
    } else {
        68.0
    };
    toolbar
        .window()
        .set_size(slint::LogicalSize::new(CAPTURE_TOOLBAR_WIDTH, height));
}

pub(crate) const CAPTURE_TOOLBAR_WIDTH: f32 = 736.0;
pub(crate) const CAPTURE_FRAME_HEADER: f32 = 42.0;
pub(crate) const CAPTURE_FRAME_BORDER: f32 = 3.0;
pub(crate) const OCR_WINDOW_WIDTH: f32 = 400.0;
pub(crate) const OCR_WINDOW_CLOSED_HEIGHT: f32 = 880.0;
pub(crate) const OCR_WINDOW_STYLE_HEIGHT: f32 = 1000.0;

pub(crate) fn sync_ocr_window_size(main: &MainWindow) {
    let mut height = if main.get_show_style_settings() {
        OCR_WINDOW_STYLE_HEIGHT
    } else {
        OCR_WINDOW_CLOSED_HEIGHT
    };
    if main.get_api_settings_collapsed() {
        // The folded API card reports how much height it gives back to the window.
        height -= main.get_api_settings_saved_height();
    }
    main.window()
        .set_size(slint::LogicalSize::new(OCR_WINDOW_WIDTH, height));
}

#[cfg(target_os = "windows")]
pub(crate) fn configure_main_window_native_theme(main: &MainWindow, dark_theme: bool) -> bool {
    let mut configured = false;
    let _ = main.window().with_winit_window(|winit_window| {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = winit_window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
        win_utils::set_mica_backdrop(hwnd);
        win_utils::set_title_bar_theme(hwnd, dark_theme);
        configured = true;
    });
    configured
}

#[cfg(target_os = "windows")]
pub(crate) fn schedule_main_window_native_theme(
    main: slint::Weak<MainWindow>,
    dark_theme: bool,
    attempt: usize,
) {
    // Winit can create the native HWND just after Slint's show callback returns. Reapply the
    // DWM attributes over the short creation/activation window so startup and mode switches do
    // not leave a light non-client title bar above the dark OCR UI.
    const RETRY_DELAYS_MS: [u64; 6] = [0, 16, 50, 150, 350, 700];
    let Some(delay) = RETRY_DELAYS_MS.get(attempt).copied() else {
        return;
    };

    slint::Timer::single_shot(Duration::from_millis(delay), move || {
        let Some(main) = main.upgrade() else {
            return;
        };
        let _ = configure_main_window_native_theme(&main, dark_theme);
        schedule_main_window_native_theme(main.as_weak(), dark_theme, attempt + 1);
    });
}

#[cfg(target_os = "windows")]
pub(crate) fn configure_textbox_native_theme(textbox: &TextboxWindow, dark_theme: bool) -> bool {
    let mut configured = false;
    let _ = textbox.window().with_winit_window(|winit_window| {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = winit_window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
        win_utils::set_title_bar_theme(hwnd, dark_theme);
        win_utils::set_exclude_from_capture(hwnd);
        // The textbox gets a new native window on every show, and Slint only forwards
        // `always-on-top` when the window level changes, so re-apply the topmost band here.
        win_utils::set_topmost(hwnd);
        configured = true;
    });
    configured
}

#[cfg(target_os = "windows")]
pub(crate) fn schedule_textbox_native_theme(textbox: slint::Weak<TextboxWindow>, attempt: usize) {
    // TextboxWindow is created lazily on its first show, so retry briefly until its HWND exists.
    const RETRY_DELAYS_MS: [u64; 6] = [0, 16, 50, 150, 350, 700];
    let Some(delay) = RETRY_DELAYS_MS.get(attempt).copied() else {
        return;
    };

    slint::Timer::single_shot(Duration::from_millis(delay), move || {
        let Some(textbox) = textbox.upgrade() else {
            return;
        };
        // Read the live property so an older retry cannot restore a stale theme after a
        // quick second toggle.
        let current_dark_theme = textbox.get_dark_theme();
        let _ = configure_textbox_native_theme(&textbox, current_dark_theme);
        schedule_textbox_native_theme(textbox.as_weak(), attempt + 1);
    });
}

/// Keeps the translation overlay (and the textbox used in Textbox mode) above applications that
/// run fullscreen. Slint's `always-on-top` applies the topmost band when a window is created, and
/// Windows can push the overlay behind an application that occupies the screen in fullscreen mode,
/// so the topmost band is re-applied while another process owns a fullscreen foreground window.
///
/// While the region selector is visible it owns the top of the window stack. Raising the overlay
/// there would draw the translation text over the selection surface, so the selector is re-applied
/// to the topmost band instead and the overlay stays behind it until the selection ends.
///
/// The caller must keep the returned timer alive; dropping it stops the guard.
#[cfg(target_os = "windows")]
pub(crate) fn start_overlay_topmost_guard(
    overlay: slint::Weak<OverlayWindow>,
    textbox: slint::Weak<TextboxWindow>,
    selection: slint::Weak<SelectionWindow>,
    recording_border: slint::Weak<RecordingBorderWindow>,
    toolbar: slint::Weak<CaptureToolbarWindow>,
) -> slint::Timer {
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(500),
        move || {
            // Repeating the raise also puts an overlay that another path (starting OCR or the
            // overlay toggle) showed after the selector back behind the selection surface.
            if let Some(selection) = selection
                .upgrade()
                .filter(|window| window.window().is_visible())
            {
                reassert_topmost(selection.window(), true);
                return;
            }
            if let Some(border) = recording_border.upgrade().filter(|b| b.window().is_visible()) {
                // Other topmost windows can cover the border without clearing WS_EX_TOPMOST.
                reassert_topmost(border.window(), true);
            }
            let overlay = overlay.upgrade().filter(|window| window.window().is_visible());
            let textbox = textbox.upgrade().filter(|window| window.window().is_visible());
            // A fullscreen application orders itself above the topmost band, so re-insert the band
            // at the top then. Otherwise the band is only restored when it is missing altogether:
            // hiding these windows destroys their native windows, and Slint does not forward
            // `always-on-top` to the one it re-creates on the next show.
            let force_raise = (overlay.is_some() || textbox.is_some())
                && win_utils::foreground_app_is_fullscreen();
            if let Some(overlay) = overlay {
                reassert_topmost(overlay.window(), force_raise);
            }
            if let Some(textbox) = textbox {
                reassert_topmost(textbox.window(), force_raise);
            }
            // Raise the controls last, even if another topmost window moved above them.
            if let Some(toolbar) = toolbar.upgrade().filter(|t| t.window().is_visible()) {
                reassert_topmost(toolbar.window(), true);
            }
        },
    );
    timer
}

/// Reveals the overlay's close button only while the pointer really is over the translation box.
///
/// Slint refreshes a window's hover state only when the pointer moves, so an overlay that is shown,
/// moved, or resized under a stationary pointer keeps the hover from its previous position and the
/// close button stayed visible right after drawing. Polling the native cursor position keeps the
/// reveal tied to the real pointer.
///
/// The caller must keep the returned timer alive; dropping it stops the tracking.
#[cfg(target_os = "windows")]
pub(crate) fn start_overlay_pointer_guard(overlay: slint::Weak<OverlayWindow>) -> slint::Timer {
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(50),
        move || {
            let Some(overlay) = overlay.upgrade() else {
                return;
            };
            if !overlay.window().is_visible() || !overlay.get_show_text() {
                overlay.set_pointer_inside(false);
                return;
            }
            let mut pointer_inside = false;
            let _ = overlay.window().with_winit_window(|winit_window| {
                use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

                let Ok(handle) = winit_window.window_handle() else {
                    return;
                };
                let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                    return;
                };
                pointer_inside = win_utils::cursor_inside_window(
                    windows::Win32::Foundation::HWND(handle.hwnd.get() as _),
                );
            });
            overlay.set_pointer_inside(pointer_inside);
        },
    );
    timer
}

/// Re-applies the topmost band to a window without moving it or stealing focus.
///
/// `force_raise` also moves a window that already sits in the band back to its top. Without it the
/// band is only applied when the window lost it, which keeps the relative order of this app's
/// windows and avoids needless window messages for windows that are already correct.
#[cfg(target_os = "windows")]
fn reassert_topmost(window: &slint::Window, force_raise: bool) {
    let _ = window.with_winit_window(|winit_window| {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = winit_window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
        if force_raise || !win_utils::is_topmost(hwnd) {
            win_utils::set_topmost(hwnd);
        }
    });
}

#[cfg(target_os = "windows")]
pub(crate) fn configure_capture_toolbar_native_window(toolbar: &CaptureToolbarWindow) {
    let _ = toolbar.window().with_winit_window(|winit_window| {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = winit_window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
        win_utils::set_layered(hwnd);
        win_utils::set_tool_window(hwnd, true);
        win_utils::set_exclude_from_capture(hwnd);
        win_utils::disable_window_transitions(hwnd);
        win_utils::set_topmost(hwnd);
    });
}

#[cfg(target_os = "windows")]
pub(crate) fn configure_capture_frame_native_window(frame: &CaptureFrameWindow) {
    let _ = frame.window().with_winit_window(|winit_window| {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = winit_window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
        win_utils::set_layered(hwnd);
        win_utils::set_tool_window(hwnd, true);
        win_utils::set_exclude_from_capture(hwnd);
        win_utils::disable_window_transitions(hwnd);
    });
}

pub(crate) fn position_capture_frame(frame: &CaptureFrameWindow) {
    let (cursor_x, cursor_y) = capture::cursor_position();
    let monitor = capture::monitor_rect_at_point(cursor_x, cursor_y).ok();
    let (position, size) = if let Some(monitor) = monitor {
        let width = (monitor.width * 3 / 5).clamp(480, 960);
        let content_height = (width * 9 / 16).clamp(270, (monitor.height * 3 / 5).max(270));
        let height = content_height + CAPTURE_FRAME_HEADER as i32 + CAPTURE_FRAME_BORDER as i32;
        (
            slint::PhysicalPosition::new(
                monitor.x + (monitor.width - width) / 2,
                monitor.y + ((monitor.height - height) / 2).max(32),
            ),
            slint::PhysicalSize::new(width as u32, height as u32),
        )
    } else {
        (
            slint::PhysicalPosition::new(120, 120),
            slint::PhysicalSize::new(720, 450),
        )
    };
    frame
        .window()
        .set_position(slint::WindowPosition::Physical(position));
    frame.window().set_size(slint::WindowSize::Physical(size));
}

pub(crate) fn show_capture_frame(frame: &CaptureFrameWindow, use_default_geometry: bool) -> bool {
    if use_default_geometry {
        position_capture_frame(frame);
    }
    if frame.show().is_err() {
        return false;
    }
    #[cfg(target_os = "windows")]
    {
        configure_capture_frame_native_window(frame);
        let frame = frame.as_weak();
        slint::Timer::single_shot(Duration::from_millis(16), move || {
            if let Some(frame) = frame.upgrade().filter(|f| f.window().is_visible()) {
                configure_capture_frame_native_window(&frame);
            }
        });
    }
    if use_default_geometry {
        // Secondary windows are created lazily; repeat the physical placement after show().
        position_capture_frame(frame);
    }
    true
}

pub(crate) fn capture_frame_rect(
    frame: &CaptureFrameWindow,
) -> anyhow::Result<capture::CaptureRect> {
    let position = frame.window().position();
    let size = frame.window().size();
    let scale = frame.window().scale_factor().max(1.0);
    capture_frame_rect_from_geometry(
        position.x,
        position.y,
        size.width as i32,
        size.height as i32,
        scale,
    )
}

fn capture_frame_rect_from_geometry(
    x: i32,
    y: i32,
    frame_width: i32,
    frame_height: i32,
    scale: f32,
) -> anyhow::Result<capture::CaptureRect> {
    let side = (CAPTURE_FRAME_BORDER * scale).round() as i32;
    let top = (CAPTURE_FRAME_HEADER * scale).round() as i32;
    let width = frame_width - side * 2;
    let height = frame_height - top - side;
    anyhow::ensure!(width >= 64 && height >= 64, "Capture frame is too small");
    Ok(capture::CaptureRect {
        x: x + side,
        y: y + top,
        width,
        height,
    })
}

#[cfg(target_os = "windows")]
pub(crate) fn configure_recording_border_native_window(border: &RecordingBorderWindow) {
    let _ = border.window().with_winit_window(|winit_window| {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(handle) = winit_window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
        win_utils::set_layered(hwnd);
        win_utils::set_tool_window(hwnd, false);
        win_utils::set_click_through(hwnd, true);
        win_utils::set_exclude_from_capture(hwnd);
        win_utils::disable_window_transitions(hwnd);
        win_utils::set_topmost(hwnd);
    });
}

pub(crate) fn maximized_window_snapshot(
    state: &AppState,
    bounds: capture::CaptureRect,
) -> Option<image::RgbaImage> {
    // Use the desktop as it appeared before the selector and toolbar changed
    // visibility. Both the screenshot and DWM bounds are in physical pixels.
    let pixels = state.selection_screenshot.as_ref()?;
    let x = u32::try_from(bounds.x.checked_sub(state.selection_origin_x)?).ok()?;
    let y = u32::try_from(bounds.y.checked_sub(state.selection_origin_y)?).ok()?;
    let w = u32::try_from(bounds.width).ok()?;
    let h = u32::try_from(bounds.height).ok()?;
    if !bounds.valid() || x.checked_add(w)? > pixels.width() || y.checked_add(h)? > pixels.height() {
        return None;
    }
    let stride = pixels.width() as usize * 4;
    let left = x as usize * 4;
    let right = left + w as usize * 4;
    let mut output = Vec::with_capacity((right - left) * h as usize);
    for row in pixels.as_bytes().chunks_exact(stride).skip(y as usize).take(h as usize) {
        output.extend_from_slice(&row[left..right]);
    }
    image::RgbaImage::from_raw(w, h, output)
}

fn needs_recording_border(
    rect: capture::CaptureRect,
    maximized: bool,
    monitor: Option<capture::CaptureRect>,
) -> bool {
    !maximized && !monitor.is_some_and(|screen| {
        rect.x <= screen.x
            && rect.y <= screen.y
            && rect.x.saturating_add(rect.width) >= screen.x.saturating_add(screen.width)
            && rect.y.saturating_add(rect.height) >= screen.y.saturating_add(screen.height)
    })
}

fn recording_border_bounds(rect: capture::CaptureRect, stroke: f32) -> capture::CaptureRect {
    // Slint draws inside the window. Keep the stroke and one pixel of rounding
    // clearance outside the exact source rectangle read by both ddagrab and GDI.
    let margin = stroke.ceil() as i32 + 1;
    capture::CaptureRect {
        x: rect.x - margin,
        y: rect.y - margin,
        width: rect.width + 2 * margin,
        height: rect.height + 2 * margin,
    }
}

pub(crate) fn display_recording_border(border: &RecordingBorderWindow, rect: capture::CaptureRect) {
    let rect = recording_border_bounds(rect, border.get_stroke());
    let position = slint::WindowPosition::Physical(slint::PhysicalPosition::new(rect.x, rect.y));
    let size = slint::WindowSize::Physical(slint::PhysicalSize::new(
        rect.width.max(1) as u32,
        rect.height.max(1) as u32,
    ));
    // CaptureRect is expressed in xcap/Win32 physical desktop pixels. Use the physical Slint
    // APIs as well, otherwise a per-monitor DPI scale can move the border away from the pixels
    // that FFmpeg records.
    border.window().set_position(position.clone());
    border.window().set_size(size.clone());
    if border.show().is_ok() {
        // Winit may apply its default position/size while lazily creating this secondary window;
        // re-apply the physical geometry after show() so the first frame is aligned too.
        border.window().set_position(position);
        border.window().set_size(size);
        #[cfg(target_os = "windows")]
        configure_recording_border_native_window(border);
    }
}

pub(crate) fn shutdown_and_exit(
    recorder_slot: &Arc<Mutex<Option<capture::ScreenRecorder>>>,
    recording_border: &slint::Weak<RecordingBorderWindow>,
) -> ! {
    crate::settings::flush_settings();
    crate::lifecycle::remove_tray_icon();
    if let Some(border) = recording_border.upgrade() {
        let _ = border.hide();
    }
    let recorder = match recorder_slot.lock() {
        Ok(mut slot) => slot.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    if let Some(recorder) = recorder {
        if let Err(error) = recorder.stop() {
            log::warn!("Failed to stop recording during application exit: {error:?}");
        }
    }
    crate::magnifier::restore_source_windows();
    std::process::exit(0);
}

pub(crate) fn set_capture_toolbar_status(toolbar: &CaptureToolbarWindow, status: String) {
    let revision = toolbar.get_status_revision().wrapping_add(1);
    toolbar.set_status_revision(revision);
    toolbar.set_status_text(status.into());
    sync_capture_toolbar_size(toolbar);

    if toolbar.get_status_text().is_empty() {
        return;
    }
    let toolbar_weak = toolbar.as_weak();
    slint::Timer::single_shot(Duration::from_secs(10), move || {
        let Some(toolbar) = toolbar_weak.upgrade() else {
            return;
        };
        // A newer message (even identical text) gets its own full ten seconds.
        if toolbar.get_status_revision() == revision {
            toolbar.set_status_text(String::new().into());
            sync_capture_toolbar_size(&toolbar);
        }
    });
}

pub(crate) fn position_capture_toolbar(toolbar: &CaptureToolbarWindow) {
    sync_capture_toolbar_size(toolbar);
    let (cursor_x, cursor_y) = capture::cursor_position();
    let monitor = {
        #[cfg(target_os = "windows")]
        {
            capture::native_monitor_rect_at_point(cursor_x, cursor_y)
        }
        #[cfg(not(target_os = "windows"))]
        {
            capture::monitor_rect_at_point(cursor_x, cursor_y).ok()
        }
    };
    let scale = toolbar.window().scale_factor().max(1.0);
    let (x, y) = if let Some(monitor) = monitor {
        let monitor_width = monitor.width as f32 / scale;
        let toolbar_width = CAPTURE_TOOLBAR_WIDTH;
        (
            monitor.x as f32 / scale + ((monitor_width - toolbar_width) / 2.0).max(12.0),
            monitor.y as f32 / scale + 18.0,
        )
    } else {
        // A safe fallback keeps the toolbar usable even while monitor enumeration is unavailable.
        (18.0, 18.0)
    };
    toolbar
        .window()
        .set_position(slint::WindowPosition::Logical(slint::LogicalPosition::new(
            x, y,
        )));
}

pub(crate) fn show_capture_toolbar_at_top_center(toolbar: &CaptureToolbarWindow) -> bool {
    crate::startup::initialize_capture_languages(toolbar);
    // Position before showing to avoid a visible jump, then repeat once the native window has
    // a monitor scale so the final location is exactly centered on the top edge.
    toolbar.set_active_tooltip(String::new().into());
    position_capture_toolbar(toolbar);
    if toolbar.show().is_err() {
        return false;
    }
    #[cfg(target_os = "windows")]
    configure_capture_toolbar_native_window(toolbar);
    position_capture_toolbar(toolbar);
    // The first native placement can be supplied by the platform (often top-right) even when
    // the logical position was set before show(). Re-apply the centered position after one
    // event-loop turn so the initial visible location is also top-center.
    let toolbar_weak = toolbar.as_weak();
    slint::Timer::single_shot(Duration::from_millis(32), move || {
        if let Some(toolbar) = toolbar_weak.upgrade().filter(|t| t.window().is_visible()) {
            #[cfg(target_os = "windows")]
            configure_capture_toolbar_native_window(&toolbar);
            position_capture_toolbar(&toolbar);
        }
    });
    true
}

/// Selection temporarily hides the toolbar; tray-only actions must leave it hidden.
pub(crate) fn restore_selection_toolbar(toolbar: &CaptureToolbarWindow, restore: bool) -> bool {
    if !restore || toolbar.window().is_visible() {
        return true;
    }
    if toolbar.show().is_err() {
        return false;
    }
    #[cfg(target_os = "windows")]
    configure_capture_toolbar_native_window(toolbar);
    true
}

pub(crate) fn hide_selection_window(selection: &SelectionWindow, state: &Mutex<AppState>) {
    if let Err(error) = win_utils::hide_window_and_release_surface(selection.window()) {
        log::warn!("Unable to hide selection window: {error:?}");
        return;
    }
    state.lock().unwrap().selection_screenshot = None;
    selection.set_screenshot(slint::Image::default());
    selection.set_selection_magnifier(slint::Image::default());
}

pub(crate) fn prepare_selection_window(
    selection: &SelectionWindow,
    state: &Arc<Mutex<AppState>>,
    purpose: SelectionPurpose,
    window_mode: bool,
    color_picker_mode: bool,
    selection_initialized: &Arc<Mutex<bool>>,
    hotkey_manager: &Option<Arc<GlobalHotKeyManager>>,
    esc_hotkey: HotKey,
    restore_toolbar: bool,
) -> bool {
    if state.lock().unwrap().scroll_cancel.is_some() {
        log::debug!("Scrolling capture is in progress; press Esc to cancel it first");
        return false;
    }

    hide_selection_window(selection, state);
    selection.set_window_mode(window_mode);
    selection.set_color_picker_mode(color_picker_mode);
    selection.set_ruler_mode(purpose == SelectionPurpose::Ruler);
    selection.invoke_reset();

    // The selector covers the whole virtual desktop so a region can be dragged across monitors;
    // capture_area stitches every monitor that the finished region intersects.
    let (cursor_x, cursor_y) = capture::cursor_position();
    let (desktop_rect, screenshot) = match capture::capture_virtual_desktop() {
        Ok(capture) => capture,
        Err(error) => {
            log::warn!(
                "Virtual desktop capture failed; using the monitor under the cursor: {error:?}"
            );
            match capture::capture_monitor_at_point(cursor_x, cursor_y) {
                Ok(capture) => capture,
                Err(_) => {
                    let Ok(image) = capture::capture_full_screen() else {
                        if let Ok(mut state) = state.lock() {
                            state.pending_selection = None;
                        }
                        return false;
                    };
                    (
                        capture::CaptureRect {
                            x: 0,
                            y: 0,
                            width: image.width() as i32,
                            height: image.height() as i32,
                        },
                        image,
                    )
                }
            }
        }
    };

    let (width, height) = screenshot.dimensions();
    let pixel_buffer = rgba_pixel_buffer(&screenshot);
    drop(screenshot);
    let scale = selection.window().scale_factor().max(1.0);
    // Sampling and display share the same immutable pixels while the selector is open.
    let selection_screenshot = (color_picker_mode
        || purpose == SelectionPurpose::Capture
        || (!window_mode && purpose != SelectionPurpose::Ruler))
        .then(|| pixel_buffer.clone());
    {
        let mut state = state.lock().unwrap();
        state.pending_selection = Some(purpose);
        state.selection_restore_toolbar = restore_toolbar;
        state.selection_origin_x = desktop_rect.x;
        state.selection_origin_y = desktop_rect.y;
        state.selection_scale = scale;
        state.selection_screenshot = selection_screenshot;
    }
    selection.set_screenshot(slint::Image::from_rgba8(pixel_buffer));
    // Physical geometry keeps the selector aligned with the captured desktop pixels, including
    // monitors left of or above the primary display.
    selection
        .window()
        .set_position(physical_window_position(desktop_rect.x, desktop_rect.y));
    selection
        .window()
        .set_size(physical_window_size(width, height));

    let should_initialize = !*selection_initialized.lock().unwrap();
    #[cfg(target_os = "windows")]
    let transition_guard = {
        selection.set_selector_title(win_utils::SELECTOR_TITLE.into());
        win_utils::suppress_selector_transition()
    };
    if let Err(error) = selection.show() {
        log::error!("Failed to show selection window: {error:?}");
        hide_selection_window(selection, state);
        if let Ok(mut state) = state.lock() {
            state.pending_selection = None;
        }
        return false;
    }
    // Winit can apply its own geometry while the secondary window is created lazily, so repeat
    // the physical placement after show(). The real scale factor is only known now as well; the
    // color picker and the magnifier index the stitched screenshot with it.
    selection
        .window()
        .set_position(physical_window_position(desktop_rect.x, desktop_rect.y));
    selection
        .window()
        .set_size(physical_window_size(width, height));
    if let Ok(mut state) = state.lock() {
        state.selection_scale = selection.window().scale_factor().max(1.0);
    }
    // Windows can still adjust the window during the first frames; re-apply one more time after
    // the native surface has settled so the selector keeps covering every monitor.
    let selection_weak = selection.as_weak();
    let state_after_show = state.clone();
    slint::Timer::single_shot(Duration::from_millis(32), move || {
        #[cfg(target_os = "windows")]
        drop(transition_guard);
        let Some(selection) = selection_weak.upgrade().filter(|s| s.window().is_visible()) else {
            return;
        };
        selection
            .window()
            .set_position(physical_window_position(desktop_rect.x, desktop_rect.y));
        selection
            .window()
            .set_size(physical_window_size(width, height));
        if let Ok(mut state) = state_after_show.lock() {
            state.selection_scale = selection.window().scale_factor().max(1.0);
        }
        #[cfg(target_os = "windows")]
        configure_selection_native_window(&selection);
    });
    #[cfg(target_os = "windows")]
    configure_selection_native_window(selection);
    if should_initialize {
        *selection_initialized.lock().unwrap() = true;
    }
    if let Some(manager) = hotkey_manager {
        let _ = manager.register(esc_hotkey);
    }
    true
}

#[cfg(target_os = "windows")]
fn configure_selection_native_window(selection: &SelectionWindow) {
    selection.window().with_winit_window(|native| {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = native.window_handle() {
            if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
                win_utils::set_tool_window(hwnd, true);
                win_utils::set_exclude_from_capture(hwnd);
                win_utils::disable_window_transitions(hwnd);
                // Hiding the selector destroys its native window. Slint's winit backend only
                // applies `always-on-top` when the level changes, so the recreated window stays
                // in the normal band and the selector opens behind a topmost foreground window.
                // Re-apply the topmost band after every show so the whole desktop stays usable.
                win_utils::set_topmost(hwnd);
            }
        }
    });
}

pub(crate) fn begin_toolbar_selection(
    toolbar: &CaptureToolbarWindow,
    selection_weak: &slint::Weak<SelectionWindow>,
    state: &Arc<Mutex<AppState>>,
    purpose: SelectionPurpose,
    window_mode: bool,
    color_picker_mode: bool,
    selection_initialized: &Arc<Mutex<bool>>,
    hotkey_manager: &Option<Arc<GlobalHotKeyManager>>,
    esc_hotkey: HotKey,
) {
    if toolbar.get_recording() {
        return;
    }

    // Do not hide the toolbar or create/show another native window while Winit is dispatching
    // the toolbar's pointer event. On Windows that re-entrant window change can crash the app.
    let toolbar_weak = toolbar.as_weak();
    let selection_weak = selection_weak.clone();
    let state = state.clone();
    let selection_initialized = selection_initialized.clone();
    let hotkey_manager = hotkey_manager.clone();
    slint::Timer::single_shot(Duration::from_millis(1), move || {
        let Some(toolbar) = toolbar_weak.upgrade() else {
            return;
        };
        begin_toolbar_selection_now(
            &toolbar,
            &selection_weak,
            &state,
            purpose,
            window_mode,
            color_picker_mode,
            &selection_initialized,
            &hotkey_manager,
            esc_hotkey,
        );
    });
}

pub(crate) fn begin_toolbar_selection_now(
    toolbar: &CaptureToolbarWindow,
    selection_weak: &slint::Weak<SelectionWindow>,
    state: &Arc<Mutex<AppState>>,
    purpose: SelectionPurpose,
    window_mode: bool,
    color_picker_mode: bool,
    selection_initialized: &Arc<Mutex<bool>>,
    hotkey_manager: &Option<Arc<GlobalHotKeyManager>>,
    esc_hotkey: HotKey,
) {
    if toolbar.get_recording() {
        return;
    }
    let Some(selection) = selection_weak.upgrade() else {
        return;
    };
    toolbar.set_active_tooltip(String::new().into());
    sync_capture_toolbar_size(toolbar);

    // Keep a visible toolbar out of the screenshot only after the selector is ready.
    // The event loop supports tray-only operation, so a hidden toolbar can stay hidden.
    let toolbar_weak = toolbar.as_weak();
    let selection_weak = selection.as_weak();
    let state = state.clone();
    let selection_initialized = selection_initialized.clone();
    let hotkey_manager = hotkey_manager.clone();
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        let (Some(toolbar), Some(selection)) = (toolbar_weak.upgrade(), selection_weak.upgrade())
        else {
            return;
        };
        if toolbar.get_recording() {
            return;
        }
        if !prepare_selection_window(
            &selection,
            &state,
            purpose,
            window_mode,
            color_picker_mode,
            &selection_initialized,
            &hotkey_manager,
            esc_hotkey,
            toolbar.window().is_visible(),
        ) {
            return;
        }
        // Restore this toolbar only if it was visible before selection.
        if let Err(error) = toolbar.hide() {
            log::warn!("Failed to hide capture toolbar for selection: {error:?}");
        }
    });
}

pub(crate) fn begin_fullscreen_toolbar_action(
    toolbar: &CaptureToolbarWindow,
    main: &MainWindow,
    state: Arc<Mutex<AppState>>,
    recorder_slot: Arc<Mutex<Option<capture::ScreenRecorder>>>,
    http: reqwest::Client,
    recording_border: slint::Weak<RecordingBorderWindow>,
    textbox: slint::Weak<TextboxWindow>,
) {
    if toolbar.get_recording() {
        return;
    }

    // Match the selection actions above: native window changes must happen after the pointer
    // callback returns, not while the capture toolbar is still handling the click.
    let toolbar_weak = toolbar.as_weak();
    let main_weak = main.as_weak();
    slint::Timer::single_shot(Duration::from_millis(1), move || {
        let (Some(toolbar), Some(main)) = (toolbar_weak.upgrade(), main_weak.upgrade()) else {
            return;
        };
        begin_fullscreen_toolbar_action_now(
            &toolbar,
            &main,
            state,
            recorder_slot,
            http,
            recording_border,
            textbox,
        );
    });
}

pub(crate) fn begin_fullscreen_toolbar_action_now(
    toolbar: &CaptureToolbarWindow,
    main: &MainWindow,
    state: Arc<Mutex<AppState>>,
    recorder_slot: Arc<Mutex<Option<capture::ScreenRecorder>>>,
    http: reqwest::Client,
    recording_border: slint::Weak<RecordingBorderWindow>,
    textbox: slint::Weak<TextboxWindow>,
) {
    if toolbar.get_recording() {
        return;
    }
    let action = if toolbar.get_record_mode() {
        SelectionPurpose::Record
    } else {
        SelectionPurpose::Capture
    };
    toolbar.set_active_tooltip(String::new().into());
    sync_capture_toolbar_size(toolbar);

    // xcap's Windows monitor capture uses BitBlt, so move the toolbar outside the virtual desktop
    // for a full-screen still image. Keeping the window visible avoids a no-window event-loop
    // shutdown while still guaranteeing that the toolbar is not present in the captured pixels.
    #[cfg(target_os = "windows")]
    configure_capture_toolbar_native_window(toolbar);
    let toolbar_weak = toolbar.as_weak();
    let main_weak = main.as_weak();
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        let (Some(toolbar), Some(main)) = (toolbar_weak.upgrade(), main_weak.upgrade()) else {
            return;
        };
        let (cursor_x, cursor_y) = capture::cursor_position();
        // "Fullscreen" covers every monitor, so a dual-monitor desktop is captured as one image.
        let rect = match capture::virtual_desktop_capture_rect()
            .or_else(|_| capture::monitor_rect_at_point(cursor_x, cursor_y))
        {
            Ok(rect) => rect,
            Err(error) => {
                set_capture_toolbar_status(&toolbar, format!("Error: {error}"));
                return;
            }
        };
        let prefetched_image = if action == SelectionPurpose::Capture {
            toolbar
                .window()
                .set_position(slint::WindowPosition::Logical(slint::LogicalPosition::new(
                    -10000.0, -10000.0,
                )));
            // Give the native window manager a frame to apply the off-screen move before BitBlt.
            std::thread::sleep(Duration::from_millis(32));
            let image = capture::capture_area(&rect, &None);
            position_capture_toolbar(&toolbar);
            match image {
                Ok(image) => Some(image),
                Err(error) => {
                    set_capture_toolbar_status(&toolbar, format!("Error: {error}"));
                    return;
                }
            }
        } else {
            None
        };
        let spawn_result = slint::spawn_local(run_toolbar_action(
            action,
            rect,
            None,
            prefetched_image,
            false,
            recording_border,
            main.as_weak(),
            toolbar.as_weak(),
            state,
            recorder_slot,
            http,
            textbox,
        ));
        if let Err(error) = spawn_result {
            log::error!("Failed to start capture action: {error:?}");
            set_capture_toolbar_status(&toolbar, format!("Error: {error:?}"));
        }
    });
}

pub(crate) fn rgba_to_bgra_bytes(image: &image::RgbaImage) -> Vec<u8> {
    let mut bytes = image.as_raw().clone();
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    bytes
}

pub(crate) fn compose_ocr_clipboard(original: &str, translated: Option<&str>) -> String {
    let original = clean_text(original);
    match translated.map(clean_text).filter(|text| !text.is_empty()) {
        Some(translated) => format!("{original}\n\n{translated}"),
        None => original.to_string(),
    }
}

pub(crate) fn spawn_recording_clock(
    toolbar: slint::Weak<CaptureToolbarWindow>,
    state: Arc<Mutex<AppState>>,
) {
    std::thread::spawn(move || loop {
        let (recording, elapsed) = {
            let guard = state.lock().unwrap();
            (guard.recording, current_recording_elapsed(&guard))
        };
        if !recording {
            break;
        }
        let elapsed_text = format_elapsed(elapsed);
        let toolbar_weak = toolbar.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(toolbar) = toolbar_weak.upgrade() {
                toolbar.set_recording_elapsed(elapsed_text.into());
            }
        });
        std::thread::sleep(Duration::from_millis(250));
    });
}

pub(crate) async fn run_toolbar_action(
    action: SelectionPurpose,
    rect: capture::CaptureRect,
    target: Option<capture::WindowTarget>,
    prefetched_image: Option<image::RgbaImage>,
    show_recording_border: bool,
    recording_border: slint::Weak<RecordingBorderWindow>,
    main: slint::Weak<MainWindow>,
    toolbar: slint::Weak<CaptureToolbarWindow>,
    state: Arc<Mutex<AppState>>,
    recorder_slot: Arc<Mutex<Option<capture::ScreenRecorder>>>,
    http: reqwest::Client,
    textbox: slint::Weak<TextboxWindow>,
) {
    let Some(main) = main.upgrade() else {
        return;
    };
    let Some(toolbar) = toolbar.upgrade() else {
        return;
    };
    struct ToolbarJob(Arc<Mutex<AppState>>);
    impl Drop for ToolbarJob {
        fn drop(&mut self) {
            let mut state = self.0.lock().unwrap();
            state.toolbar_jobs -= 1;
            state.last_toolbar_job_finished = Some(Instant::now());
        }
    }
    state.lock().unwrap().toolbar_jobs += 1;
    let _job = ToolbarJob(state.clone());
    let show_progress_tooltip = matches!(
        action,
        SelectionPurpose::OcrTranslate | SelectionPurpose::Vlm
    );
    if show_progress_tooltip {
        toolbar.set_active_tooltip("thinking...".into());
        sync_capture_toolbar_size(&toolbar);
    }
    let recording_border_window = recording_border.upgrade();
    // Re-apply the native capture exclusion immediately before every toolbar action. This keeps
    // the toolbar out of full-screen captures and recordings even after Windows recreates or
    // changes the native window state.
    #[cfg(target_os = "windows")]
    configure_capture_toolbar_native_window(&toolbar);
    let configured_folder = {
        let mut state_guard = state.lock().unwrap();
        sync_capture_state(&mut state_guard, &main);
        state_guard.capture_folder.clone()
    };
    let result: Result<String> = async {
        match action {
            SelectionPurpose::Capture => {
                let image = if let Some(image) = prefetched_image {
                    image
                } else {
                    tokio::task::spawn_blocking(move || {
                        if let Some(target) = target {
                            capture::capture_window(target)
                        } else {
                            capture::capture_area(&rect, &None)
                        }
                    })
                    .await
                    .context("Capture worker stopped")??
                };
                let configured_folder = configured_folder.clone();
                let path = tokio::task::spawn_blocking(move || {
                    capture::save_png_and_copy_to(&image, Some(configured_folder.as_str()))
                })
                .await
                .context("Capture save worker stopped")??;
                Ok(path.status("Saved"))
            }
            SelectionPurpose::ScrollCapture => {
                let target = target.context("A window target is required for scrolling capture")?;
                let cancel = state
                    .lock()
                    .unwrap()
                    .scroll_cancel
                    .clone()
                    .context("Scrolling capture cancellation was not initialized")?;
                let progress_toolbar = toolbar.as_weak();
                let progress_active = Arc::new(std::sync::atomic::AtomicBool::new(true));
                let worker_progress = progress_active.clone();
                let capture_result = tokio::task::spawn_blocking(move || {
                    capture::scrolling_capture(target, &cancel, |step, maximum| {
                        let toolbar = progress_toolbar.clone();
                        let active = worker_progress.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if !active.load(std::sync::atomic::Ordering::Relaxed) { return; }
                            if let Some(toolbar) = toolbar.upgrade() {
                                set_capture_toolbar_status(
                                    &toolbar,
                                    format!("Scrolling capture {step}/{maximum} — Esc to cancel"),
                                );
                            }
                        });
                    })
                })
                .await;
                // Already queued progress must not overwrite the saved/partial-result status.
                progress_active.store(false, std::sync::atomic::Ordering::Relaxed);
                let capture = capture_result.context("Scrolling capture worker stopped")??;
                let warning = capture.warning;
                let image = capture.image;
                let configured_folder = configured_folder.clone();
                let path = tokio::task::spawn_blocking(move || {
                    capture::save_png_and_copy_to(&image, Some(configured_folder.as_str()))
                })
                .await
                .context("Scrolling capture save worker stopped")??;
                Ok(match warning {
                    Some(warning) => format!("{} ({warning})", path.status("Partial capture saved")),
                    None => path.status("Saved"),
                })
            }
            SelectionPurpose::Record => {
                if toolbar.get_recording_starting() || recorder_slot.lock().unwrap().is_some() {
                    return Ok(String::new());
                }
                let path = capture::unique_output_path_in("mp4", Some(configured_folder.as_str()))?;
                let recording_rect = capture::CaptureRect {
                    width: rect.width & !1,
                    height: rect.height & !1,
                    ..rect
                };
                if show_recording_border
                    && needs_recording_border(
                        rect,
                        target.is_some_and(capture::WindowTarget::is_maximized),
                        capture::native_monitor_rect_at_point(
                            rect.x + rect.width / 2,
                            rect.y + rect.height / 2,
                        ),
                    )
                {
                    if let Some(border) = recording_border_window.as_ref() {
                        display_recording_border(border, recording_rect);
                    }
                }
                toolbar.set_recording_starting(true);
                let output = path.clone();
                let startup = tokio::task::spawn_blocking(move || {
                    capture::ScreenRecorder::start(recording_rect, output, 30)
                })
                .await;
                toolbar.set_recording_starting(false);
                let recorder = startup.context("Recording startup worker stopped")??;
                {
                    let mut slot = recorder_slot.lock().unwrap();
                    *slot = Some(recorder);
                }
                {
                    let mut guard = state.lock().unwrap();
                    guard.recording = true;
                    guard.recording_paused = false;
                    guard.recording_started_at = Some(Instant::now());
                    guard.recording_paused_at = None;
                    guard.recording_paused_total = Duration::ZERO;
                    guard.recording_path = Some(path);
                }
                toolbar.set_recording(true);
                toolbar.set_recording_paused(false);
                toolbar.set_recording_elapsed("00:00".into());
                set_capture_toolbar_status(&toolbar, String::new());
                #[cfg(target_os = "windows")]
                if toolbar.window().is_visible() {
                    reassert_topmost(toolbar.window(), true);
                }
                spawn_recording_clock(toolbar.as_weak(), state);
                Ok("Recording started".to_string())
            }
            SelectionPurpose::Ocr | SelectionPurpose::OcrTranslate | SelectionPurpose::Vlm => {
                let image =
                    tokio::task::spawn_blocking(move || capture::capture_area(&rect, &None))
                        .await
                        .context("Capture worker stopped")??;
                if action == SelectionPurpose::Vlm {
                    let client = make_api_client(&http, &main);
                    let mut last_update = None::<Instant>;
                    let text = client
                        .translate_image_stream(image, |partial| {
                            if last_update.is_some_and(|time| time.elapsed() < Duration::from_millis(80)) {
                                return;
                            }
                            last_update = Some(Instant::now());
                            main.set_last_translated_text(partial.into());
                            if let Some(textbox) = textbox.upgrade() {
                                textbox.set_text(partial.into());
                            }
                        })
                        .await?;
                    if text.trim().is_empty() {
                        anyhow::bail!("VLM returned no text");
                    }
                    let text = clean_text(&text);
                    let clipboard_warning = capture::clipboard_warning(capture::copy_text_to_clipboard(&text));
                    main.set_last_translated_text(text.clone().into());
                    if let Some(textbox) = textbox.upgrade() {
                        textbox.set_text(text.into());
                    }
                    return Ok(clipboard_warning.map_or_else(
                        || "VLM result copied to clipboard".to_string(),
                        |warning| format!("VLM complete ({warning})"),
                    ));
                }

                // A tray shortcut can perform OCR before the capture toolbar has been shown.
                crate::startup::initialize_capture_languages(&toolbar);
                let language = toolbar.get_ocr_language_tag().to_string();
                if language.is_empty() {
                    anyhow::bail!("No Windows OCR language pack is installed");
                }
                let width = image.width();
                let height = image.height();
                let pixels = rgba_to_bgra_bytes(&image);
                let recognized_text = tokio::task::spawn_blocking(move || {
                    ocr::recognize_text(&pixels, width, height, &language)
                })
                .await
                .context("OCR worker stopped")??;
                let text = clean_text(&recognized_text);
                if text.trim().is_empty() {
                    if let Some(textbox) = textbox.upgrade() {
                        textbox.set_text("No text was recognized".into());
                    }
                    return Ok("No text was recognized".to_string());
                }
                // Preserve useful OCR output even when the translation service is unavailable.
                let clipboard_warning = capture::clipboard_warning(capture::copy_text_to_clipboard(&text));
                main.set_last_translated_text(text.clone().into());
                if let Some(textbox) = textbox.upgrade() {
                    textbox.set_text(text.clone().into());
                }
                let translation = if action == SelectionPurpose::OcrTranslate {
                    let client = make_api_client(&http, &main);
                    let mut last_update = None::<Instant>;
                    match client.translate_text_stream(&text, |partial| {
                        if last_update.is_some_and(|time| time.elapsed() < Duration::from_millis(80)) {
                            return;
                        }
                        last_update = Some(Instant::now());
                        let composed = compose_ocr_clipboard(&text, Some(partial));
                        main.set_last_translated_text(composed.clone().into());
                        if let Some(textbox) = textbox.upgrade() {
                            textbox.set_text(composed.into());
                        }
                    }).await {
                        Ok(translation) => Some(translation),
                        Err(error) => {
                            log::warn!("OCR translation failed: {error:?}");
                            main.set_last_translated_text(text.clone().into());
                            if let Some(textbox) = textbox.upgrade() {
                                textbox.set_text(text.clone().into());
                            }
                            return Ok(format!("{}; translation failed: {}",
                                clipboard_warning.as_ref().map_or_else(|| "OCR copied".to_string(), |warning| format!("OCR recognized ({warning})")),
                                api::error_summary(&error)));
                        }
                    }
                } else {
                    None
                };
                if translation.is_none() {
                    return Ok(clipboard_warning.map_or_else(
                        || format!("Recognized text copied ({} characters)", text.trim().chars().count()),
                        |warning| format!("OCR recognized ({} characters; {warning})", text.trim().chars().count()),
                    ));
                }
                let composed = compose_ocr_clipboard(&text, translation.as_deref());
                let clipboard_warning = capture::clipboard_warning(capture::copy_text_to_clipboard(&composed));
                main.set_last_translated_text(composed.clone().into());
                if let Some(textbox) = textbox.upgrade() {
                    textbox.set_text(composed.into());
                }
                Ok(clipboard_warning.map_or_else(
                    || "OCR text and translation copied".to_string(),
                    |warning| format!("OCR and translation complete ({warning})"),
                ))
            }
            SelectionPurpose::ContinuousOcr
            | SelectionPurpose::ColorPicker
            | SelectionPurpose::Ruler
            | SelectionPurpose::MagnifyWindow => {
                anyhow::bail!("This action requires a different selection flow")
            }
        }
    }
    .await;

    if action == SelectionPurpose::Record {
        if let Err(error) = result {
            if let Some(border) = recording_border_window.as_ref() {
                let _ = win_utils::hide_window_and_release_surface(border.window());
            }
            toolbar.set_recording(false);
            set_capture_toolbar_status(&toolbar, format!("Error: {error:#}"));
        }
        return;
    }
    match result {
        Ok(message) => set_capture_toolbar_status(&toolbar, message),
        Err(error) => {
            if action == SelectionPurpose::Vlm {
                // A failed stream must not leave partial output looking like a completed result.
                let message = format!("Translation failed: {}", api::error_summary(&error));
                main.set_last_translated_text(message.clone().into());
                if let Some(textbox) = textbox.upgrade() {
                    textbox.set_text(message.into());
                }
            }
            set_capture_toolbar_status(&toolbar, format!("Error: {}", api::error_summary(&error)));
        }
    }
    if show_progress_tooltip {
        toolbar.set_active_tooltip("done".into());
        sync_capture_toolbar_size(&toolbar);
    }
    toolbar.set_recording(false);
}

#[cfg(test)]
mod tests {
    use super::{
        capture_frame_rect_from_geometry, nudged_selection_position, physical_selection_rect,
        selection_magnifier_pixels,
    };
    use crate::state::AppState;
    use crate::text_layout::rgba_pixel_buffer;
    use image::{Rgba, RgbaImage};

    #[test]
    fn arrow_nudges_move_capture_endpoint_one_physical_pixel_at_each_scale() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let state = AppState {
                selection_scale: scale,
                selection_origin_x: -1920,
                selection_origin_y: -200,
                selection_screenshot: Some(rgba_pixel_buffer(&RgbaImage::new(200, 200))),
                ..Default::default()
            };
            let mut x = 90.0 / scale;
            let mut y = 90.0 / scale;
            // Include repeated presses and both axes, without accumulated logical-pixel drift.
            for _ in 0..10 {
                let (px, py) = nudged_selection_position(&state, x, y, 1, -1).unwrap();
                x = px as f32 / scale;
                y = py as f32 / scale;
            }
            let rect = physical_selection_rect(
                &state,
                30.0 / scale,
                30.0 / scale,
                x - 30.0 / scale,
                y - 30.0 / scale,
            );
            assert_eq!(rect.x, -1890);
            assert_eq!(rect.y, -170);
            assert_eq!(rect.width, 70);
            assert_eq!(rect.height, 50);
        }
    }

    #[test]
    fn arrow_nudges_stop_at_screenshot_edges() {
        let state = AppState {
            selection_scale: 1.5,
            selection_screenshot: Some(rgba_pixel_buffer(&RgbaImage::new(11, 9))),
            ..Default::default()
        };
        assert_eq!(
            nudged_selection_position(&state, 0.0, 0.0, -1, -1),
            Some((0, 0))
        );
        assert_eq!(
            nudged_selection_position(&state, 10.0 / 1.5, 8.0 / 1.5, 1, 1),
            Some((10, 8))
        );
        assert_eq!(
            nudged_selection_position(&AppState::default(), 0.0, 0.0, 1, 0),
            None
        );
    }

    #[test]
    fn magnifier_contains_nine_by_nine_pixels_centered_on_cursor() {
        let source = RgbaImage::from_fn(11, 11, |x, y| Rgba([x as u8, y as u8, 0, 255]));
        let state = AppState {
            selection_scale: 1.0,
            selection_screenshot: Some(rgba_pixel_buffer(&source)),
            ..Default::default()
        };

        let preview = selection_magnifier_pixels(&state, 5.0, 5.0).unwrap();

        assert_eq!(preview.dimensions(), (9, 9));
        assert_eq!(*preview.get_pixel(0, 0), Rgba([1, 1, 0, 255]));
        assert_eq!(*preview.get_pixel(4, 4), Rgba([5, 5, 0, 255]));
        assert_eq!(*preview.get_pixel(8, 8), Rgba([9, 9, 0, 255]));
    }

    #[test]
    fn magnifier_keeps_cursor_at_center_near_screen_edge() {
        let source = RgbaImage::from_fn(5, 5, |x, y| Rgba([x as u8, y as u8, 0, 255]));
        let state = AppState {
            selection_scale: 1.0,
            selection_screenshot: Some(rgba_pixel_buffer(&source)),
            ..Default::default()
        };

        let preview = selection_magnifier_pixels(&state, 0.0, 0.0).unwrap();

        assert_eq!(*preview.get_pixel(4, 4), Rgba([0, 0, 0, 255]));
        assert_eq!(*preview.get_pixel(0, 0), Rgba([15, 23, 42, 255]));
        assert_eq!(*preview.get_pixel(8, 8), Rgba([4, 4, 0, 255]));
    }

    #[test]
    fn maximized_snapshot_preserves_client_pixels_and_edges_on_secondary_display() {
        let source = RgbaImage::from_fn(24, 16, |x, y| Rgba([x as u8, y as u8, 70, 255]));
        let state = AppState {
            selection_origin_x: -20,
            selection_origin_y: -4,
            selection_scale: 1.5,
            selection_screenshot: Some(rgba_pixel_buffer(&source)),
            ..Default::default()
        };
        let rect = crate::capture::CaptureRect { x: -18, y: 0, width: 16, height: 10 };
        let image = super::maximized_window_snapshot(&state, rect).unwrap();
        assert_eq!(image, image::imageops::crop_imm(&source, 2, 4, 16, 10).to_image());
        let outside = crate::capture::CaptureRect { x: -21, ..rect };
        assert!(super::maximized_window_snapshot(&state, outside).is_none());
    }

    #[test]
    fn recording_border_is_only_needed_for_non_maximized_partial_areas() {
        use super::needs_recording_border;
        use crate::capture::CaptureRect;
        let screen = CaptureRect { x: -1920, y: 0, width: 1920, height: 1080 };
        let work = CaptureRect { height: 1040, ..screen };
        assert!(!needs_recording_border(screen, false, Some(screen)));
        assert!(!needs_recording_border(work, true, Some(screen)));
        assert!(needs_recording_border(work, false, Some(screen)));
    }

    #[test]
    fn recording_border_leaves_all_four_capture_edges_clear() {
        let rect = crate::capture::CaptureRect { x: -1920, y: -100, width: 1280, height: 720 };
        for stroke in [2.0_f32, 2.5, 4.0] {
            let outer = super::recording_border_bounds(rect, stroke);
            let inset = stroke.ceil() as i32;
            assert!(outer.x + inset < rect.x);
            assert!(outer.y + inset < rect.y);
            assert!(outer.x + outer.width - inset > rect.x + rect.width);
            assert!(outer.y + outer.height - inset > rect.y + rect.height);
        }
    }

    #[test]
    fn capture_frame_rect_excludes_header_and_border_at_standard_scale() {
        let rect = capture_frame_rect_from_geometry(100, 200, 720, 450, 1.0).unwrap();

        assert_eq!(rect.x, 103);
        assert_eq!(rect.y, 242);
        assert_eq!(rect.width, 714);
        assert_eq!(rect.height, 405);
    }

    #[test]
    fn capture_frame_rect_uses_physical_offsets_at_high_dpi() {
        let rect = capture_frame_rect_from_geometry(200, 300, 1080, 675, 1.5).unwrap();

        assert_eq!(rect.x, 205);
        assert_eq!(rect.y, 363);
        assert_eq!(rect.width, 1070);
        assert_eq!(rect.height, 607);
    }
}
