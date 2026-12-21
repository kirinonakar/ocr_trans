use crate::capture_workflow::*;
use crate::settings::*;
use crate::state::{AppState, SelectionPurpose};
use crate::text_layout::*;
use crate::{
    capture, win_utils, CaptureToolbarWindow, MainWindow, OverlayWindow, RecordingBorderWindow,
    SelectionWindow, TextboxWindow,
};
use anyhow::Context;
use global_hotkey::{hotkey::HotKey, GlobalHotKeyManager};
use i_slint_backend_winit::WinitWindowAccessor;
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Key, WindowEvent};
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn selection_completion_and_cancel_preserve_control_window_visibility() {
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
        let selection = SelectionWindow::new().unwrap();
        let overlay = OverlayWindow::new().unwrap();
        let textbox = TextboxWindow::new().unwrap();
        let border = RecordingBorderWindow::new().unwrap();
        let state = Arc::new(Mutex::new(AppState::default()));
        register_callbacks(
            &main,
            &overlay,
            &selection,
            &textbox,
            &toolbar,
            &border,
            state.clone(),
            Arc::new(Mutex::new(None)),
            reqwest::Client::new(),
            None,
            HotKey::new(None, global_hotkey::hotkey::Code::Escape),
            crate::magnifier::WindowMagnifier::new(&toolbar, state.clone()).unwrap(),
        );

        for mode in ["capture", "ocr"] {
            main.set_app_mode(mode.into());
            for controls_visible in [false, true] {
                if mode == "ocr" && controls_visible {
                    main.show().unwrap();
                } else {
                    main.hide().unwrap();
                }
                let restore_toolbar = mode == "capture" && controls_visible;
                for purpose in [SelectionPurpose::Capture, SelectionPurpose::ContinuousOcr] {
                    if mode == "capture" && purpose == SelectionPurpose::ContinuousOcr {
                        continue;
                    }
                    for outcome in ["cancel", "too-small", "complete"] {
                        // Continuous OCR completion starts live capture; its cancellation and
                        // invalid-region paths can be checked without touching the desktop.
                        if purpose == SelectionPurpose::ContinuousOcr && outcome == "complete" {
                            continue;
                        }
                        {
                            let mut state = state.lock().unwrap();
                            state.pending_selection = Some(purpose);
                            state.selection_restore_toolbar = restore_toolbar;
                            let screenshot = rgba_pixel_buffer(&image::RgbaImage::new(40, 30));
                            state.selection_screenshot = Some(screenshot.clone());
                            selection.set_screenshot(slint::Image::from_rgba8(screenshot));
                            selection.set_selection_magnifier(rgba_to_slint_image(image::RgbaImage::new(9, 9)));
                        }
                        // begin_toolbar_selection hides the toolbar while selecting.
                        toolbar.hide().unwrap();
                        selection.show().unwrap();
                        match outcome {
                            "cancel" => selection.invoke_closed(),
                            "too-small" => selection.invoke_area_selected(0.0, 0.0, 1.0, 1.0),
                            _ => selection.invoke_area_selected(0.0, 0.0, 20.0, 20.0),
                        }
                        std::thread::sleep(Duration::from_millis(5));
                        slint::platform::update_timers_and_animations();
                        let context =
                            format!("{mode}, visible={controls_visible}, {purpose:?}, {outcome}");
                        assert!(!selection.window().is_visible(), "{context}");
                        assert_eq!(toolbar.window().is_visible(), restore_toolbar, "{context}");
                        assert_eq!(
                            main.window().is_visible(),
                            mode == "ocr" && controls_visible,
                            "{context}"
                        );
                        let state = state.lock().unwrap();
                        assert_eq!(state.pending_selection, None, "{context}");
                        assert!(state.selection_screenshot.is_none(), "{context}");
                        assert_eq!(selection.get_screenshot().size().width, 0, "{context}");
                        assert_eq!(selection.get_selection_magnifier().size().width, 0, "{context}");
                    }
                }
            }
        }
    }

    #[test]
    fn arrow_adjusted_endpoint_is_used_on_mouse_release_without_a_move_event() {
        struct Headless;
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let selection = SelectionWindow::new().unwrap();
            selection
                .window()
                .set_size(slint::PhysicalSize::new(400, 300));
            selection.show().unwrap();
            selection
                .window()
                .dispatch_event(WindowEvent::ScaleFactorChanged {
                    scale_factor: scale,
                });
            let state = Rc::new(AppState {
                selection_scale: scale,
                selection_screenshot: Some(rgba_pixel_buffer(&image::RgbaImage::new(400, 300))),
                ..Default::default()
            });
            let weak = selection.as_weak();
            selection.on_selection_hovered(move |_, _, _, _, _, _| {
                weak.upgrade().unwrap().set_magnifier_visible(true);
            });
            // Replace only the OS cursor warp; exercise real Slint pointer/key handling.
            let weak = selection.as_weak();
            selection.on_selection_nudged(move |x, y, dx, dy| {
                let (px, py) = nudged_selection_position(&state, x, y, dx, dy).unwrap();
                weak.upgrade()
                    .unwrap()
                    .invoke_move_selection_cursor(px as f32 / scale, py as f32 / scale);
            });
            let result = Rc::new(Cell::new(None));
            let selected = result.clone();
            selection.on_area_selected(move |x, y, w, h| selected.set(Some((x, y, w, h))));
            for (start, end, expected) in [
                ((30.0, 40.0), (90.0, 100.0), (30.0, 40.0, 61.0, 59.0)),
                ((90.0, 100.0), (30.0, 40.0), (31.0, 39.0, 59.0, 61.0)),
            ] {
                selection.invoke_reset();
                result.set(None);
                selection
                    .window()
                    .dispatch_event(WindowEvent::PointerPressed {
                        position: slint::LogicalPosition::new(start.0 / scale, start.1 / scale),
                        button: slint::platform::PointerEventButton::Left,
                    });
                let endpoint = slint::LogicalPosition::new(end.0 / scale, end.1 / scale);
                selection
                    .window()
                    .dispatch_event(WindowEvent::PointerMoved { position: endpoint });
                for key in [
                    Key::LeftArrow,
                    Key::DownArrow,
                    Key::RightArrow,
                    Key::UpArrow,
                    Key::RightArrow,
                    Key::UpArrow,
                ] {
                    selection
                        .window()
                        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
                    selection
                        .window()
                        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
                }
                selection
                    .window()
                    .dispatch_event(WindowEvent::PointerReleased {
                        position: endpoint,
                        button: slint::platform::PointerEventButton::Left,
                    });
                let (x, y, w, h) = result.get().expect("mouse release must finish selection");
                assert_eq!(
                    (
                        (x * scale).round(),
                        (y * scale).round(),
                        (w * scale).round(),
                        (h * scale).round()
                    ),
                    expected,
                    "adjusted region at scale {scale}"
                );
            }
            selection.hide().unwrap();
        }
    }
}

pub(crate) fn register_callbacks(
    main_window: &MainWindow,
    overlay_window: &OverlayWindow,
    selection_window: &SelectionWindow,
    textbox_window: &TextboxWindow,
    capture_toolbar: &CaptureToolbarWindow,
    recording_border_window: &RecordingBorderWindow,
    state: Arc<Mutex<AppState>>,
    recorder_slot: Arc<Mutex<Option<capture::ScreenRecorder>>>,
    http_client: reqwest::Client,
    hotkey_manager: Option<Arc<GlobalHotKeyManager>>,
    esc_hotkey: HotKey,
    magnifier: std::rc::Rc<crate::magnifier::WindowMagnifier>,
) {
    let selection_weak = selection_window.as_weak();
    let overlay_weak = overlay_window.as_weak();
    let textbox_weak = textbox_window.as_weak();
    let main_weak_for_selection = main_window.as_weak();
    let selection_weak_for_close = selection_window.as_weak();
    let hotkey_manager_for_close = hotkey_manager.clone();
    let esc_hotkey_for_close = esc_hotkey.clone();
    let state_for_selection_close = state.clone();
    let toolbar_weak_for_selection_close = capture_toolbar.as_weak();
    selection_window.on_closed(move || {
        // Keep native show/hide calls out of the key event that requested Escape.
        // Restore only controls that were visible when this selection began.
        let selection_weak = selection_weak_for_close.clone();
        let toolbar_weak = toolbar_weak_for_selection_close.clone();
        let state = state_for_selection_close.clone();
        let hotkey_manager = hotkey_manager_for_close.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            let restore_toolbar = state.lock().unwrap().selection_restore_toolbar;
            let toolbar_ready = if restore_toolbar {
                toolbar_weak
                    .upgrade()
                    .map(|toolbar| restore_selection_toolbar(&toolbar, restore_toolbar))
                    .unwrap_or(false)
            } else {
                true
            };

            if toolbar_ready {
                if let Some(selection) = selection_weak.upgrade() {
                    hide_selection_window(&selection, &state);
                }
            } else {
                log::warn!("Unable to restore capture toolbar after closing selection window");
            }
            if let Ok(mut state) = state.lock() {
                state.pending_selection = None;
            }
            if let Some(ref manager) = hotkey_manager {
                let _ = manager.unregister(esc_hotkey_for_close);
            }
        });
    });

    let selection_weak_area_updated = selection_window.as_weak();
    let state_area_updated = state.clone();
    selection_window.on_area_updated(move |x, y, w, h| {
        let rect = {
            let state = state_area_updated.lock().unwrap();
            if state.pending_selection != Some(SelectionPurpose::Ruler) {
                return;
            }
            physical_selection_rect(&state, x, y, w, h)
        };
        if let Some(selection) = selection_weak_area_updated.upgrade() {
            let (line_1, line_2) = ruler_selection_lines(rect);
            selection.set_ruler_info_line_1(line_1.into());
            selection.set_ruler_info_line_2(line_2.into());
        }
    });

    let selection_weak_magnifier = selection_window.as_weak();
    let state_magnifier = state.clone();
    selection_window.on_selection_hovered(move |x, y, selection_x, selection_y, width, height| {
        let magnifier = {
            let state = state_magnifier.lock().unwrap();
            let rect = physical_selection_rect(&state, selection_x, selection_y, width, height);
            selection_magnifier_at(&state, x, y, rect)
        };
        if let Some(selection) = selection_weak_magnifier.upgrade() {
            if let Some((image, bounds)) = magnifier {
                selection.set_selection_magnifier(image);
                selection.set_magnifier_capture_x(bounds.x);
                selection.set_magnifier_capture_y(bounds.y);
                selection.set_magnifier_capture_width(bounds.width);
                selection.set_magnifier_capture_height(bounds.height);
                selection.set_magnifier_visible(true);
            } else {
                selection.set_magnifier_visible(false);
            }
        }
    });

    let selection_weak_nudge = selection_window.as_weak();
    let state_nudge = state.clone();
    selection_window.on_selection_nudged(move |x, y, dx, dy| {
        let Some(selection) = selection_weak_nudge.upgrade() else {
            return;
        };
        let position = {
            let state = state_nudge.lock().unwrap();
            nudged_selection_position(&state, x, y, dx, dy)
        };
        let Some((pixel_x, pixel_y)) = position else {
            return;
        };
        let moved = selection.window().with_winit_window(|window| {
            window.set_cursor_position(i_slint_backend_winit::winit::dpi::PhysicalPosition::new(
                pixel_x, pixel_y,
            ))
        });
        if let Some(Ok(())) = moved {
            // Update the endpoint immediately: pointer-up can arrive before the synthetic move.
            let scale = selection.window().scale_factor().max(1.0);
            selection.invoke_move_selection_cursor(pixel_x as f32 / scale, pixel_y as f32 / scale);
        }
    });

    let state_for_selection = state.clone();
    let hotkey_manager_area = hotkey_manager.clone();
    let esc_hotkey_area = esc_hotkey.clone();
    let textbox_weak_for_area = textbox_weak.clone();
    let toolbar_weak_for_selection_actions = capture_toolbar.as_weak();
    let recorder_slot_for_selection_actions = recorder_slot.clone();
    let http_for_selection_actions = http_client.clone();
    let recording_border_for_selection_actions = recording_border_window.as_weak();
    selection_window.on_area_selected(move |x, y, w, h| {
        let textbox_weak = textbox_weak_for_area.clone();
        let restore_toolbar = state_for_selection.lock().unwrap().selection_restore_toolbar;
        let Some(selection) = selection_weak.upgrade() else {
            if let Some(toolbar) = toolbar_weak_for_selection_actions.upgrade() {
                restore_selection_toolbar(&toolbar, restore_toolbar);
            }
            return;
        };

        let pending = state_for_selection.lock().unwrap().pending_selection;
        if let Some(purpose) = pending.filter(|purpose| *purpose != SelectionPurpose::ContinuousOcr)
        {
            let minimum_size = if purpose == SelectionPurpose::Ruler {
                1.0
            } else {
                5.0
            };
            if w < minimum_size || h < minimum_size {
                let selection_weak = selection.as_weak();
                let toolbar_weak = toolbar_weak_for_selection_actions.clone();
                let state = state_for_selection.clone();
                let hotkey_manager = hotkey_manager_area.clone();
                slint::Timer::single_shot(Duration::from_millis(1), move || {
                    // Tray-only selection must not reveal the capture controls.
                    if let Some(toolbar) = toolbar_weak.upgrade() {
                        restore_selection_toolbar(&toolbar, restore_toolbar);
                    }
                    if let Some(selection) = selection_weak.upgrade() {
                        hide_selection_window(&selection, &state);
                    }
                    if let Some(ref manager) = hotkey_manager {
                        let _ = manager.unregister(esc_hotkey_area);
                    }
                    if let Ok(mut state) = state.lock() {
                        state.pending_selection = None;
                    }
                });
                return;
            }

            let rect = {
                let mut state = state_for_selection.lock().unwrap();
                state.pending_selection = None;
                physical_selection_rect(&state, x, y, w, h)
            };
            let selection_weak = selection.as_weak();
            let toolbar_weak = toolbar_weak_for_selection_actions.clone();
            let main_weak = main_weak_for_selection.clone();
            let state = state_for_selection.clone();
            let recorder_slot = recorder_slot_for_selection_actions.clone();
            let http = http_for_selection_actions.clone();
            let recording_border = recording_border_for_selection_actions.clone();
            let hotkey_manager = hotkey_manager_area.clone();
            slint::Timer::single_shot(Duration::from_millis(1), move || {
                // Return to the visibility state from before selection.
                let toolbar = toolbar_weak.upgrade();
                if let Some(toolbar) = &toolbar {
                    restore_selection_toolbar(toolbar, restore_toolbar);
                }
                if let Some(selection) = selection_weak.upgrade() {
                    hide_selection_window(&selection, &state);
                }
                if let Some(ref manager) = hotkey_manager {
                    let _ = manager.unregister(esc_hotkey_area);
                }

                if purpose == SelectionPurpose::ColorPicker {
                    if let Some(toolbar) = toolbar {
                        set_capture_toolbar_status(
                            &toolbar,
                            "Click a pixel to choose a color".to_string(),
                        );
                    }
                    return;
                }

                if purpose == SelectionPurpose::Ruler {
                    let Some(toolbar) = toolbar else {
                        return;
                    };
                    let tooltip = ruler_toolbar_tooltip(rect);
                    let clipboard_text = ruler_clipboard_text(rect);
                    let textbox_weak = textbox_weak.clone();
                    let _ = slint::spawn_local(async move {
                        let result = tokio::task::spawn_blocking(move || {
                            let warning = capture::clipboard_warning(capture::copy_text_to_clipboard(&clipboard_text));
                            (tooltip, clipboard_text, warning)
                        })
                        .await
                        .context("Ruler clipboard worker stopped");
                        match result {
                            Ok((measurement, textbox_text, warning)) => {
                                if let Some(textbox) = textbox_weak.upgrade() {
                                    textbox.set_text(textbox_text.into());
                                }
                                toolbar.set_ruler_tooltip(measurement.clone().into());
                                toolbar.set_active_tooltip(measurement.into());
                                set_capture_toolbar_status(
                                    &toolbar,
                                    warning.map_or_else(
                                        || "Copied region coordinates and dimensions".to_string(),
                                        |warning| format!("Measured region coordinates and dimensions ({warning})"),
                                    ),
                                );
                            }
                            Err(error) => {
                                set_capture_toolbar_status(&toolbar, format!("Error: {error}"));
                            }
                        }
                    });
                    return;
                }

                if let (Some(main), Some(toolbar)) = (main_weak.upgrade(), toolbar) {
                    if let Err(error) = slint::spawn_local(run_toolbar_action(
                        purpose,
                        rect,
                        None,
                        None,
                        purpose == SelectionPurpose::Record,
                        recording_border,
                        main.as_weak(),
                        toolbar.as_weak(),
                        state,
                        recorder_slot,
                        http,
                        textbox_weak,
                    )) {
                        log::error!("Failed to start capture action: {error:?}");
                        set_capture_toolbar_status(&toolbar, format!("Error: {error:?}"));
                    }
                }
            });
            return;
        }

        if w < 5.0 || h < 5.0 {
            let selection_weak = selection.as_weak();
            let hotkey_manager = hotkey_manager_area.clone();
            let state = state_for_selection.clone();
            slint::Timer::single_shot(Duration::from_millis(1), move || {
                if let Some(selection) = selection_weak.upgrade() {
                    hide_selection_window(&selection, &state);
                }
                if let Some(ref manager) = hotkey_manager {
                    let _ = manager.unregister(esc_hotkey_area);
                }
                if let Ok(mut state) = state.lock() {
                    state.pending_selection = None;
                }
            });
            return;
        }

        // The continuous OCR path consumes the pending selection here, before the asynchronous
        // capture/translation work starts. This prevents a later close or click from being
        // mistaken for the old selection request.
        if let Ok(mut state) = state_for_selection.lock() {
            state.pending_selection = None;
        }

        // Do not mutate the native selection window from its pointer-up callback. Deferring the
        // hide avoids a re-entrant Winit window change and lets the OCR flow continue with the
        // selector already out of the way.
        let selection_weak_for_hide = selection.as_weak();
        let state_for_hide = state_for_selection.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            if let Some(selection) = selection_weak_for_hide.upgrade() {
                hide_selection_window(&selection, &state_for_hide);
            }
        });
        let main_weak_for_sync = main_weak_for_selection.clone();
        let state_for_selection = state_for_selection.clone();
        let overlay_weak = overlay_weak.clone();

        let hotkey_manager_async = hotkey_manager_area.clone();
        let esc_hotkey_async = esc_hotkey_area.clone();
        let textbox_weak_async = textbox_weak.clone();
        let selection_weak_async = selection.as_weak();
        let spawn_result = slint::spawn_local(async move {
            let textbox_weak = textbox_weak_async;
            let Some(selection) = selection_weak_async.upgrade() else {
                if let Some(ref mgr) = hotkey_manager_async {
                    let _ = mgr.unregister(esc_hotkey_async);
                }
                return;
            };
            let Some(main) = main_weak_for_sync.upgrade() else {
                if let Some(ref mgr) = hotkey_manager_async {
                    let _ = mgr.unregister(esc_hotkey_async);
                }
                return;
            };

            // Sync with LM Studio if applicable
            // (Removed automatic sync on area selected to prevent model reverting bug)
            persist_provider_key(main.get_api_type().as_str(), main.get_api_key().as_str());

            let mut s = state_for_selection.lock().unwrap();
            // Convert logical to physical coordinates using scale factor
            let sf = selection.window().scale_factor();
            s.selection_scale = sf;
            let physical_rect = physical_selection_rect(&s, x, y, w, h);
            s.capture_rect = Some(physical_rect);

            // Auto-start
            s.is_running = true;
            s.worker_control.signal();
            sync_capture_state(&mut s, &main);
            drop(s);
            main.set_is_running(true);

            if let Some(overlay) = overlay_weak.upgrade() {
                // The overlay is placed in physical desktop pixels. A logical position is
                // converted back with the DPI scale of the monitor the window is created on,
                // which moves the overlay to the wrong display (or keeps it off-screen) whenever
                // the capture region is not on the primary monitor.
                overlay
                    .window()
                    .set_position(physical_window_position(physical_rect.x, physical_rect.y));
                overlay.window().set_size(physical_window_size(
                    physical_rect.width.max(1) as u32,
                    physical_rect.height.max(1) as u32,
                ));
                // Slint lays out in logical pixels; the real scale factor is known after the
                // first show, so use the current monitor scale as the initial estimate.
                let pre_show_scale = overlay.window().scale_factor().max(1.0);
                overlay.set_window_w(physical_rect.width as f32 / pre_show_scale);
                overlay.set_window_h(physical_rect.height as f32 / pre_show_scale);

                overlay.set_has_source_colors(false);
                crate::overlay_style::apply(&main, &overlay);
                overlay.set_hide_text(main.get_use_textbox());
                overlay.set_is_textbox_mode(main.get_use_textbox());

                overlay.set_translated_text("Searching...".into());
                overlay.set_is_searching(true);
                main.set_overlay_visible(true);

                if main.get_use_textbox() {
                    if let Some(tw) = textbox_weak.upgrade() {
                        tw.set_text("Searching...".into());
                        let _ = tw.show();
                        #[cfg(target_os = "windows")]
                        schedule_textbox_native_theme(tw.as_weak(), 0);
                    }
                }

                overlay.set_show_text(true);
                if let Err(error) = overlay.show() {
                    log::warn!("Failed to show OCR overlay: {error:?}");
                }
                // Repeat the physical placement after show(): winit can apply its own geometry
                // while the overlay's native window is created lazily. Then translate the
                // physical region into the logical size the Slint UI and font fitter use.
                overlay
                    .window()
                    .set_position(physical_window_position(physical_rect.x, physical_rect.y));
                overlay.window().set_size(physical_window_size(
                    physical_rect.width.max(1) as u32,
                    physical_rect.height.max(1) as u32,
                ));
                let overlay_scale = overlay.window().scale_factor().max(1.0);
                let logical_width = physical_rect.width as f32 / overlay_scale;
                let logical_height = physical_rect.height as f32 / overlay_scale;
                overlay.set_window_w(logical_width);
                overlay.set_window_h(logical_height);
                overlay.set_font_size(calculate_font_size(
                    "Searching...",
                    logical_width,
                    logical_height,
                    main.get_base_font_size(),
                ));

                // Set overlay to click-through and hide from taskbar
                #[cfg(target_os = "windows")]
                {
                    overlay.window().with_winit_window(move |winit_window| {
                        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        if let Ok(handle) = winit_window.window_handle() {
                            if let RawWindowHandle::Win32(h) = handle.as_raw() {
                                let hwnd = windows::Win32::Foundation::HWND(h.hwnd.get() as _);
                                win_utils::set_layered(hwnd);
                                win_utils::set_tool_window(hwnd, false);
                                win_utils::set_exclude_from_capture(hwnd);
                                win_utils::disable_window_transitions(hwnd);
                                win_utils::set_click_through(hwnd, main.get_use_textbox());
                                // Slint does not forward `always-on-top` to the native window it
                                // re-creates on the next show, so re-apply the band explicitly.
                                win_utils::set_topmost(hwnd);
                            }
                        }
                    });
                }
            }

            if let Some(ref mgr) = hotkey_manager_async {
                let _ = mgr.unregister(esc_hotkey_async);
            }
        });
        if let Err(error) = spawn_result {
            log::error!("Failed to start OCR selection action: {error:?}");
            let hotkey_manager = hotkey_manager_area.clone();
            slint::Timer::single_shot(Duration::from_millis(1), move || {
                if let Some(ref manager) = hotkey_manager {
                    let _ = manager.unregister(esc_hotkey_area);
                }
            });
        }
    });

    let selection_weak_window_hover = selection_window.as_weak();
    let state_window_hover = state.clone();
    selection_window.on_window_hovered(move |x, y| {
        let Some(selection) = selection_weak_window_hover.upgrade() else {
            return;
        };
        let (origin_x, origin_y, scale) = {
            let state = state_window_hover.lock().unwrap();
            (
                state.selection_origin_x,
                state.selection_origin_y,
                state.selection_scale.max(1.0),
            )
        };
        let screen_x = origin_x + (x * scale).round() as i32;
        let screen_y = origin_y + (y * scale).round() as i32;
        if let Some(target) = capture::window_target_at_point(screen_x, screen_y) {
            selection.set_hover_x(((target.bounds.x - origin_x) as f32 / scale).max(0.0));
            selection.set_hover_y(((target.bounds.y - origin_y) as f32 / scale).max(0.0));
            selection.set_hover_w((target.bounds.width as f32 / scale).max(0.0));
            selection.set_hover_h((target.bounds.height as f32 / scale).max(0.0));
        } else {
            selection.set_hover_x(0.0);
            selection.set_hover_y(0.0);
            selection.set_hover_w(0.0);
            selection.set_hover_h(0.0);
        }
    });

    let selection_weak_color_hover = selection_window.as_weak();
    let toolbar_weak_color_hover = capture_toolbar.as_weak();
    let state_color_hover = state.clone();
    selection_window.on_color_hovered(move |x, y| {
        let color = {
            let state = state_color_hover.lock().unwrap();
            selection_pixel_at(&state, x, y)
        };
        let Some(color) = color else {
            return;
        };

        if let Some(selection) = selection_weak_color_hover.upgrade() {
            let (hex, decimal) = format_color_values(&color);
            selection.set_color_preview(color_preview(&color));
            selection.set_color_hex(hex.into());
            selection.set_color_decimal(decimal.into());
        }
        if let Some(toolbar) = toolbar_weak_color_hover.upgrade() {
            toolbar.set_color_picker_tooltip(color_toolbar_tooltip(&color).into());
        }
    });

    let selection_weak_window_selected = selection_window.as_weak();
    let state_window_selected = state.clone();
    let hotkey_manager_window_selected = hotkey_manager.clone();
    let esc_hotkey_window_selected = esc_hotkey.clone();
    let main_weak_window_selected = main_window.as_weak();
    let toolbar_weak_window_selected = capture_toolbar.as_weak();
    let recorder_slot_window_selected = recorder_slot.clone();
    let http_window_selected = http_client.clone();
    let recording_border_window_selected = recording_border_window.as_weak();
    let textbox_weak_window_selected = textbox_window.as_weak();
    selection_window.on_window_selected(move |click_x, click_y| {
        let Some(selection) = selection_weak_window_selected.upgrade() else {
            return;
        };
        let (purpose, origin_x, origin_y, scale, restore_toolbar) = {
            let mut state = state_window_selected.lock().unwrap();
            let Some(purpose) = state.pending_selection.take() else {
                return;
            };
            (
                purpose,
                state.selection_origin_x,
                state.selection_origin_y,
                state.selection_scale.max(1.0),
                state.selection_restore_toolbar,
            )
        };

        let screen_x = origin_x + (click_x * scale).round() as i32;
        let screen_y = origin_y + (click_y * scale).round() as i32;
        let target = capture::window_target_at_point(screen_x, screen_y);

        if purpose == SelectionPurpose::ColorPicker || target.is_none() {
            let selection_weak = selection.as_weak();
            let state = state_window_selected.clone();
            let toolbar_weak = toolbar_weak_window_selected.clone();
            let hotkey_manager = hotkey_manager_window_selected.clone();
            slint::Timer::single_shot(Duration::from_millis(1), move || {
                if let Some(toolbar) = toolbar_weak.upgrade() {
                    set_capture_toolbar_status(&toolbar, "No window was selected".to_string());
                    restore_selection_toolbar(&toolbar, restore_toolbar);
                }
                if let Some(selection) = selection_weak.upgrade() {
                    hide_selection_window(&selection, &state);
                }
                if let Some(ref manager) = hotkey_manager {
                    let _ = manager.unregister(esc_hotkey_window_selected);
                }
            });
            return;
        }

        let target = target.expect("window target checked above");
        let snapshot = if purpose == SelectionPurpose::Capture && target.is_maximized() {
            maximized_window_snapshot(&state_window_selected.lock().unwrap(), target.bounds)
        } else {
            None
        };
        let Some(main) = main_weak_window_selected.upgrade() else {
            return;
        };
        let Some(toolbar) = toolbar_weak_window_selected.upgrade() else {
            return;
        };
        let selection_weak = selection.as_weak();
        let hotkey_manager = hotkey_manager_window_selected.clone();
        let main_weak = main.as_weak();
        let toolbar_weak = toolbar.as_weak();
        let state = state_window_selected.clone();
        let recorder_slot = recorder_slot_window_selected.clone();
        let http = http_window_selected.clone();
        let recording_border = recording_border_window_selected.clone();
        let textbox = textbox_weak_window_selected.clone();
        let magnifier = magnifier.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            // Return to the visibility state from before selection.
            let toolbar = toolbar_weak.upgrade();
            if let Some(toolbar) = &toolbar {
                restore_selection_toolbar(toolbar, restore_toolbar);
            }
            if let Some(selection) = selection_weak.upgrade() {
                hide_selection_window(&selection, &state);
            }
            if purpose != SelectionPurpose::ScrollCapture {
                if let Some(ref manager) = hotkey_manager {
                    let _ = manager.unregister(esc_hotkey_window_selected);
                }
            } else {
                state.lock().unwrap().scroll_cancel = Some(Arc::new(std::sync::atomic::AtomicBool::new(false)));
            }

            if purpose == SelectionPurpose::MagnifyWindow {
                if let Some(toolbar) = toolbar {
                    if let Err(error) = magnifier.open(target, toolbar.get_dark_theme()) {
                        set_capture_toolbar_status(&toolbar, format!("Unable to magnify window: {error}"));
                    }
                }
                return;
            }

            if let (Some(main), Some(toolbar)) = (main_weak.upgrade(), toolbar) {
                let action_main = main.as_weak();
                let action_toolbar = toolbar.as_weak();
                let failure_state = state.clone();
                let cleanup_state = state.clone();
                let cleanup_hotkeys = hotkey_manager.clone();
                if let Err(error) = slint::spawn_local(async move {
                    run_toolbar_action(
                        purpose,
                        target.bounds,
                        Some(target),
                        snapshot,
                        purpose == SelectionPurpose::Record,
                        recording_border,
                        action_main,
                        action_toolbar,
                        state,
                        recorder_slot,
                        http,
                        textbox,
                    )
                    .await;
                    if purpose == SelectionPurpose::ScrollCapture {
                        cleanup_state.lock().unwrap().scroll_cancel = None;
                        if let Some(manager) = cleanup_hotkeys {
                            let _ = manager.unregister(esc_hotkey_window_selected);
                        }
                    }
                }) {
                    if purpose == SelectionPurpose::ScrollCapture {
                        failure_state.lock().unwrap().scroll_cancel = None;
                        if let Some(manager) = hotkey_manager {
                            let _ = manager.unregister(esc_hotkey_window_selected);
                        }
                    }
                    log::error!("Failed to start window capture action: {error:?}");
                    set_capture_toolbar_status(&toolbar, format!("Error: {error:?}"));
                }
            }
        });
    });

    let selection_weak_color_picked = selection_window.as_weak();
    let state_color_picked = state.clone();
    let hotkey_manager_color_picked = hotkey_manager.clone();
    let esc_hotkey_color_picked = esc_hotkey.clone();
    let toolbar_weak_color_picked = capture_toolbar.as_weak();
    let textbox_weak_color_picked = textbox_window.as_weak();
    selection_window.on_color_picked(move |x, y| {
        let Some(selection) = selection_weak_color_picked.upgrade() else {
            return;
        };
        let (purpose, origin_x, origin_y, scale, restore_toolbar) = {
            let mut state = state_color_picked.lock().unwrap();
            let Some(purpose) = state.pending_selection.take() else {
                return;
            };
            (
                purpose,
                state.selection_origin_x,
                state.selection_origin_y,
                state.selection_scale.max(1.0),
                state.selection_restore_toolbar,
            )
        };
        let screen_x = origin_x + (x * scale).round() as i32;
        let screen_y = origin_y + (y * scale).round() as i32;
        let selection_weak = selection.as_weak();
        let toolbar_weak = toolbar_weak_color_picked.clone();
        let textbox_weak = textbox_weak_color_picked.clone();
        let hotkey_manager = hotkey_manager_color_picked.clone();
        let state = state_color_picked.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            // Return to the visibility state from before selection.
            let toolbar = toolbar_weak.upgrade();
            if let Some(toolbar) = &toolbar {
                restore_selection_toolbar(toolbar, restore_toolbar);
            }
            if let Some(selection) = selection_weak.upgrade() {
                hide_selection_window(&selection, &state);
            }
            if let Some(ref manager) = hotkey_manager {
                let _ = manager.unregister(esc_hotkey_color_picked);
            }
            if purpose != SelectionPurpose::ColorPicker {
                return;
            }
            let Some(toolbar) = toolbar else {
                return;
            };
            let _ = slint::spawn_local(async move {
                let result = tokio::task::spawn_blocking(move || {
                    let color = capture::sample_pixel_at_point(screen_x, screen_y)?;
                    let tooltip = color_toolbar_tooltip(&color);
                    let clipboard_text = color_selection_tooltip(&color);
                    let warning = capture::clipboard_warning(capture::copy_text_to_clipboard(&clipboard_text));
                    Ok::<_, anyhow::Error>((tooltip, clipboard_text, warning))
                })
                .await
                .context("Color picker worker stopped")
                .and_then(|result| result);
                match result {
                    Ok((color_info, textbox_text, warning)) => {
                        if let Some(textbox) = textbox_weak.upgrade() {
                            textbox.set_text(textbox_text.into());
                        }
                        toolbar.set_color_picker_tooltip(color_info.clone().into());
                        toolbar.set_active_tooltip(color_info.clone().into());
                        set_capture_toolbar_status(&toolbar, warning.map_or_else(
                            || format!("Copied {color_info}"),
                            |warning| format!("Sampled {color_info} ({warning})"),
                        ));
                    }
                    Err(error) => set_capture_toolbar_status(&toolbar, format!("Error: {error}")),
                }
            });
        });
    });
}
