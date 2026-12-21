use crate::capture_workflow::*;
use crate::state::{AppState, SelectionPurpose};
use crate::{
    capture, win_utils, CaptureFrameWindow, CaptureToolbarWindow, MainWindow,
    RecordingBorderWindow, SelectionWindow, TextboxWindow,
};
use global_hotkey::{hotkey::HotKey, GlobalHotKeyManager};
use i_slint_backend_winit::WinitWindowAccessor;
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn clear_textbox_result(textbox: &slint::Weak<TextboxWindow>) {
    if let Some(textbox) = textbox.upgrade() {
        textbox.set_text(String::new().into());
    }
}

pub(crate) fn register_callbacks(
    capture_toolbar: &CaptureToolbarWindow,
    main_window: &MainWindow,
    selection_window: &SelectionWindow,
    capture_frame_window: &CaptureFrameWindow,
    recording_border_window: &RecordingBorderWindow,
    textbox_window: &TextboxWindow,
    state: Arc<Mutex<AppState>>,
    recorder_slot: Arc<Mutex<Option<capture::ScreenRecorder>>>,
    http_client: reqwest::Client,
    hotkey_manager: Option<Arc<GlobalHotKeyManager>>,
    esc_hotkey: HotKey,
    selection_initialized: Arc<Mutex<bool>>,
    magnifier: &std::rc::Rc<crate::magnifier::WindowMagnifier>,
) {
    let frame_initialized = Arc::new(Mutex::new(false));

    #[cfg(target_os = "windows")]
    {
        let toolbar_weak = capture_toolbar.as_weak();
        capture_toolbar.on_ocr_language_menu_requested(move |offset_x, offset_bottom| {
            let toolbar_weak = toolbar_weak.clone();
            // The cursor is on the button while it is clicked. Deriving the anchor from that
            // screen point keeps the menu right below the button on every monitor and DPI setup.
            let (cursor_x, cursor_y) = capture::cursor_position();
            // Let Slint finish the button event before entering the native menu's message loop.
            slint::Timer::single_shot(Duration::from_millis(1), move || {
                use slint::Model;
                use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                let Some(toolbar) = toolbar_weak.upgrade() else { return; };
                let labels: Vec<String> = toolbar.get_ocr_language_options().iter()
                    .map(|label| label.to_string()).collect();
                if labels.is_empty() || toolbar.get_recording() { return; }
                let selected = toolbar.get_ocr_language_index();
                let result = toolbar.window().with_winit_window(|window| {
                    let handle = window.window_handle().ok()?;
                    let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None; };
                    let hwnd = windows::Win32::Foundation::HWND(handle.hwnd.get() as _);
                    let scale = window.scale_factor();
                    let anchor_x = cursor_x - (offset_x as f64 * scale).round() as i32;
                    let anchor_y = cursor_y + (offset_bottom as f64 * scale).round() as i32;
                    Some(win_utils::choose_popup_item(hwnd, &labels, selected, anchor_x, anchor_y))
                }).flatten();
                match result {
                    Some(Ok(Some(index))) => {
                        if let Some(tag) = toolbar.get_ocr_language_tags().row_data(index) {
                            toolbar.set_ocr_language_index(index as i32);
                            crate::settings::save_ocr_language(tag.as_str());
                        }
                    }
                    Some(Err(error)) => set_capture_toolbar_status(&toolbar,
                        format!("Unable to open OCR language menu: {error}")),
                    _ => {}
                }
            });
        });
    }

    let toolbar_weak_textbox_toggle = capture_toolbar.as_weak();
    let textbox_weak_toggle = textbox_window.as_weak();
    let main_weak_textbox_toggle = main_window.as_weak();
    capture_toolbar.on_textbox_toggle_clicked(move || {
        let Some(toolbar) = toolbar_weak_textbox_toggle.upgrade() else {
            return;
        };
        let visible = !toolbar.get_textbox_visible();
        toolbar.set_textbox_visible(visible);

        let toolbar_weak = toolbar.as_weak();
        let textbox_weak = textbox_weak_toggle.clone();
        let main_weak = main_weak_textbox_toggle.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            let (Some(toolbar), Some(textbox), Some(main)) = (
                toolbar_weak.upgrade(),
                textbox_weak.upgrade(),
                main_weak.upgrade(),
            )
            else {
                return;
            };
            // Use the OCR checkbox's path so the worker state, overlay and saved setting
            // follow the toolbar toggle even while the OCR settings window is hidden.
            main.set_use_textbox(visible);
            main.invoke_style_changed();
            let actual_visible = textbox.window().is_visible();
            toolbar.set_textbox_visible(actual_visible);
            if actual_visible != visible {
                main.set_use_textbox(actual_visible);
                main.invoke_style_changed();
                set_capture_toolbar_status(
                    &toolbar,
                    if visible {
                        "Unable to open result text box"
                    } else {
                        "Unable to hide result text box"
                    }
                    .to_string(),
                );
            }
        });
    });

    // Tooltips occupy the compact status row. Resize only after the hover event has returned;
    // changing a native window while Winit is dispatching pointer input can crash on Windows.
    let toolbar_weak_tooltip = capture_toolbar.as_weak();
    capture_toolbar.on_tooltip_visibility_changed(move |_tooltip| {
        let toolbar_weak = toolbar_weak_tooltip.clone();
        slint::Timer::single_shot(Duration::from_millis(16), move || {
            if let Some(toolbar) = toolbar_weak.upgrade() {
                sync_capture_toolbar_size(&toolbar);
            }
        });
    });

    let toolbar_weak_capture_mode = capture_toolbar.as_weak();
    capture_toolbar.on_capture_mode_clicked(move || {
        let toolbar_weak = toolbar_weak_capture_mode.clone();
        slint::Timer::single_shot(Duration::from_millis(16), move || {
            if let Some(toolbar) = toolbar_weak.upgrade() {
                toolbar.set_record_mode(false);
                toolbar.set_status_text(String::new().into());
                sync_capture_toolbar_size(&toolbar);
            }
        });
    });

    let toolbar_weak_record_mode = capture_toolbar.as_weak();
    capture_toolbar.on_record_mode_clicked(move || {
        let toolbar_weak = toolbar_weak_record_mode.clone();
        slint::Timer::single_shot(Duration::from_millis(16), move || {
            if let Some(toolbar) = toolbar_weak.upgrade() {
                toolbar.set_record_mode(true);
                toolbar.set_status_text(String::new().into());
                sync_capture_toolbar_size(&toolbar);
            }
        });
    });

    let toolbar_weak_fullscreen = capture_toolbar.as_weak();
    let main_weak_fullscreen = main_window.as_weak();
    let state_fullscreen = state.clone();
    let recorder_fullscreen = recorder_slot.clone();
    let http_fullscreen = http_client.clone();
    let recording_border_fullscreen = recording_border_window.as_weak();
    let textbox_weak_fullscreen = textbox_window.as_weak();
    capture_toolbar.on_fullscreen_clicked(move || {
        if let (Some(toolbar), Some(main)) = (
            toolbar_weak_fullscreen.upgrade(),
            main_weak_fullscreen.upgrade(),
        ) {
            begin_fullscreen_toolbar_action(
                &toolbar,
                &main,
                state_fullscreen.clone(),
                recorder_fullscreen.clone(),
                http_fullscreen.clone(),
                recording_border_fullscreen.clone(),
                textbox_weak_fullscreen.clone(),
            );
        }
    });

    let toolbar_weak_window = capture_toolbar.as_weak();
    let selection_weak_window = selection_window.as_weak();
    let state_window = state.clone();
    let selection_initialized_window = selection_initialized.clone();
    let hotkey_manager_window = hotkey_manager.clone();
    let esc_hotkey_window = esc_hotkey.clone();
    capture_toolbar.on_window_clicked(move || {
        if let Some(toolbar) = toolbar_weak_window.upgrade() {
            let purpose = if toolbar.get_record_mode() {
                SelectionPurpose::Record
            } else {
                SelectionPurpose::Capture
            };
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_window,
                &state_window,
                purpose,
                true,
                false,
                &selection_initialized_window,
                &hotkey_manager_window,
                esc_hotkey_window,
            );
        }
    });

    let toolbar_weak_magnify = capture_toolbar.as_weak();
    let selection_weak_magnify = selection_window.as_weak();
    let state_magnify = state.clone();
    let initialized_magnify = selection_initialized.clone();
    let hotkeys_magnify = hotkey_manager.clone();
    let magnifier = magnifier.clone();
    capture_toolbar.on_magnify_window_clicked(move || {
        if magnifier.close_if_open() {
            return;
        }
        if let Some(toolbar) = toolbar_weak_magnify.upgrade() {
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_magnify,
                &state_magnify,
                SelectionPurpose::MagnifyWindow,
                true,
                false,
                &initialized_magnify,
                &hotkeys_magnify,
                esc_hotkey,
            );
        }
    });

    let toolbar_weak_scroll = capture_toolbar.as_weak();
    let selection_weak_scroll = selection_window.as_weak();
    let state_scroll = state.clone();
    let selection_initialized_scroll = selection_initialized.clone();
    let hotkey_manager_scroll = hotkey_manager.clone();
    let esc_hotkey_scroll = esc_hotkey.clone();
    capture_toolbar.on_scroll_clicked(move || {
        if let Some(toolbar) = toolbar_weak_scroll.upgrade() {
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_scroll,
                &state_scroll,
                SelectionPurpose::ScrollCapture,
                true,
                false,
                &selection_initialized_scroll,
                &hotkey_manager_scroll,
                esc_hotkey_scroll,
            );
        }
    });

    let toolbar_weak_frame_toggle = capture_toolbar.as_weak();
    let frame_weak_toggle = capture_frame_window.as_weak();
    let frame_initialized_toggle = frame_initialized.clone();
    capture_toolbar.on_frame_clicked(move || {
        let Some(toolbar) = toolbar_weak_frame_toggle.upgrade() else {
            return;
        };
        if toolbar.get_recording() {
            return;
        }
        let enabled = !toolbar.get_frame_mode();
        toolbar.set_frame_mode(enabled);
        toolbar.set_status_text(String::new().into());
        let toolbar_weak = toolbar.as_weak();
        let frame_weak = frame_weak_toggle.clone();
        let initialized = frame_initialized_toggle.clone();
        // Showing or hiding a native window from the toolbar's pointer callback is unsafe on
        // some Winit/Windows combinations, so make the change on the next event-loop turn.
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            let (Some(toolbar), Some(frame)) = (toolbar_weak.upgrade(), frame_weak.upgrade())
            else {
                return;
            };
            if enabled {
                frame.set_dark_theme(toolbar.get_dark_theme());
                let use_default_geometry = {
                    let mut initialized = initialized.lock().unwrap();
                    let first_show = !*initialized;
                    *initialized = true;
                    first_show
                };
                if !show_capture_frame(&frame, use_default_geometry) {
                    toolbar.set_frame_mode(false);
                    set_capture_toolbar_status(
                        &toolbar,
                        "Unable to open capture frame".to_string(),
                    );
                }
            } else {
                let _ = win_utils::hide_window_and_release_surface(frame.window());
            }
        });
    });

    let frame_weak_drag = capture_frame_window.as_weak();
    capture_frame_window.on_drag_requested(move || {
        let frame_weak = frame_weak_drag.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            let Some(frame) = frame_weak.upgrade() else {
                return;
            };
            #[cfg(target_os = "windows")]
            frame.window().with_winit_window(|winit_window| {
                use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = winit_window.window_handle() {
                    if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                        win_utils::begin_window_drag(windows::Win32::Foundation::HWND(
                            handle.hwnd.get() as _,
                        ));
                    }
                }
            });
        });
    });

    let toolbar_weak_frame_capture = capture_toolbar.as_weak();
    let frame_weak_capture = capture_frame_window.as_weak();
    let main_weak_frame_capture = main_window.as_weak();
    let state_frame_capture = state.clone();
    let recorder_frame_capture = recorder_slot.clone();
    let http_frame_capture = http_client.clone();
    let recording_border_frame_capture = recording_border_window.as_weak();
    let textbox_weak_frame_capture = textbox_window.as_weak();
    capture_frame_window.on_capture_clicked(move || {
        let toolbar_weak = toolbar_weak_frame_capture.clone();
        let frame_weak = frame_weak_capture.clone();
        let main_weak = main_weak_frame_capture.clone();
        let state = state_frame_capture.clone();
        let recorder = recorder_frame_capture.clone();
        let http = http_frame_capture.clone();
        let recording_border = recording_border_frame_capture.clone();
        let textbox = textbox_weak_frame_capture.clone();
        slint::Timer::single_shot(Duration::from_millis(16), move || {
            let (Some(toolbar), Some(frame), Some(main)) = (
                toolbar_weak.upgrade(),
                frame_weak.upgrade(),
                main_weak.upgrade(),
            ) else {
                return;
            };
            if toolbar.get_recording() {
                return;
            }
            #[cfg(target_os = "windows")]
            configure_capture_frame_native_window(&frame);
            let rect = match capture_frame_rect(&frame) {
                Ok(rect) => rect,
                Err(error) => {
                    set_capture_toolbar_status(&toolbar, format!("Error: {error}"));
                    return;
                }
            };
            let spawn_result = slint::spawn_local(run_toolbar_action(
                SelectionPurpose::Capture,
                rect,
                None,
                None,
                false,
                recording_border,
                main.as_weak(),
                toolbar.as_weak(),
                state,
                recorder,
                http,
                textbox,
            ));
            if let Err(error) = spawn_result {
                set_capture_toolbar_status(&toolbar, format!("Error: {error:?}"));
            }
        });
    });

    let toolbar_weak_frame_record = capture_toolbar.as_weak();
    let frame_weak_record = capture_frame_window.as_weak();
    let main_weak_frame_record = main_window.as_weak();
    let state_frame_record = state.clone();
    let recorder_frame_record = recorder_slot.clone();
    let http_frame_record = http_client.clone();
    let recording_border_frame_record = recording_border_window.as_weak();
    let textbox_weak_frame_record = textbox_window.as_weak();
    capture_frame_window.on_record_clicked(move || {
        let toolbar_weak = toolbar_weak_frame_record.clone();
        let frame_weak = frame_weak_record.clone();
        let main_weak = main_weak_frame_record.clone();
        let state = state_frame_record.clone();
        let recorder = recorder_frame_record.clone();
        let http = http_frame_record.clone();
        let recording_border = recording_border_frame_record.clone();
        let textbox = textbox_weak_frame_record.clone();
        slint::Timer::single_shot(Duration::from_millis(16), move || {
            let (Some(toolbar), Some(frame), Some(main)) = (
                toolbar_weak.upgrade(),
                frame_weak.upgrade(),
                main_weak.upgrade(),
            ) else {
                return;
            };
            if toolbar.get_recording() {
                return;
            }
            let rect = match capture_frame_rect(&frame) {
                Ok(rect) => rect,
                Err(error) => {
                    set_capture_toolbar_status(&toolbar, format!("Error: {error}"));
                    return;
                }
            };
            let _ = win_utils::hide_window_and_release_surface(frame.window());
            let start = run_toolbar_action(
                SelectionPurpose::Record,
                rect,
                None,
                None,
                true,
                recording_border,
                main.as_weak(),
                toolbar.as_weak(),
                state.clone(),
                recorder,
                http,
                textbox,
            );
            let toolbar_weak = toolbar.as_weak();
            let frame_weak = frame.as_weak();
            let spawn_result = slint::spawn_local(async move {
                start.await;
                let (Some(toolbar), Some(frame)) = (toolbar_weak.upgrade(), frame_weak.upgrade())
                else {
                    return;
                };
                if !toolbar.get_recording() && !toolbar.get_recording_starting() && toolbar.get_frame_mode() {
                    let _ = frame.show();
                    #[cfg(target_os = "windows")]
                    configure_capture_frame_native_window(&frame);
                }
            });
            if let Err(error) = spawn_result {
                set_capture_toolbar_status(&toolbar, format!("Error: {error:?}"));
                if toolbar.get_frame_mode() {
                    let _ = frame.show();
                    #[cfg(target_os = "windows")]
                    configure_capture_frame_native_window(&frame);
                }
            }
        });
    });

    let toolbar_weak_frame_close = capture_toolbar.as_weak();
    let frame_weak_close = capture_frame_window.as_weak();
    capture_frame_window.on_close_clicked(move || {
        if let Some(toolbar) = toolbar_weak_frame_close.upgrade() {
            toolbar.set_frame_mode(false);
        }
        let frame_weak = frame_weak_close.clone();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            if let Some(frame) = frame_weak.upgrade() {
                let _ = win_utils::hide_window_and_release_surface(frame.window());
            }
        });
    });

    let toolbar_weak_region = capture_toolbar.as_weak();
    let selection_weak_region = selection_window.as_weak();
    let state_region = state.clone();
    let selection_initialized_region = selection_initialized.clone();
    let hotkey_manager_region = hotkey_manager.clone();
    let esc_hotkey_region = esc_hotkey.clone();
    capture_toolbar.on_region_clicked(move || {
        if let Some(toolbar) = toolbar_weak_region.upgrade() {
            let purpose = if toolbar.get_record_mode() {
                SelectionPurpose::Record
            } else {
                SelectionPurpose::Capture
            };
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_region,
                &state_region,
                purpose,
                false,
                false,
                &selection_initialized_region,
                &hotkey_manager_region,
                esc_hotkey_region,
            );
        }
    });

    let toolbar_weak_ocr = capture_toolbar.as_weak();
    let selection_weak_ocr = selection_window.as_weak();
    let state_ocr = state.clone();
    let selection_initialized_ocr = selection_initialized.clone();
    let hotkey_manager_ocr = hotkey_manager.clone();
    let esc_hotkey_ocr = esc_hotkey.clone();
    let textbox_weak_ocr = textbox_window.as_weak();
    capture_toolbar.on_ocr_clicked(move || {
        if let Some(toolbar) = toolbar_weak_ocr.upgrade() {
            clear_textbox_result(&textbox_weak_ocr);
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_ocr,
                &state_ocr,
                SelectionPurpose::Ocr,
                false,
                false,
                &selection_initialized_ocr,
                &hotkey_manager_ocr,
                esc_hotkey_ocr,
            );
        }
    });

    let toolbar_weak_translate = capture_toolbar.as_weak();
    let selection_weak_translate = selection_window.as_weak();
    let state_translate = state.clone();
    let selection_initialized_translate = selection_initialized.clone();
    let hotkey_manager_translate = hotkey_manager.clone();
    let esc_hotkey_translate = esc_hotkey.clone();
    let textbox_weak_translate = textbox_window.as_weak();
    capture_toolbar.on_translate_clicked(move || {
        if let Some(toolbar) = toolbar_weak_translate.upgrade() {
            clear_textbox_result(&textbox_weak_translate);
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_translate,
                &state_translate,
                SelectionPurpose::OcrTranslate,
                false,
                false,
                &selection_initialized_translate,
                &hotkey_manager_translate,
                esc_hotkey_translate,
            );
        }
    });

    let toolbar_weak_vlm = capture_toolbar.as_weak();
    let selection_weak_vlm = selection_window.as_weak();
    let state_vlm = state.clone();
    let selection_initialized_vlm = selection_initialized.clone();
    let hotkey_manager_vlm = hotkey_manager.clone();
    let esc_hotkey_vlm = esc_hotkey.clone();
    let textbox_weak_vlm = textbox_window.as_weak();
    capture_toolbar.on_vlm_clicked(move || {
        if let Some(toolbar) = toolbar_weak_vlm.upgrade() {
            clear_textbox_result(&textbox_weak_vlm);
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_vlm,
                &state_vlm,
                SelectionPurpose::Vlm,
                false,
                false,
                &selection_initialized_vlm,
                &hotkey_manager_vlm,
                esc_hotkey_vlm,
            );
        }
    });

    // The result textbox carries the same VLM button as the capture toolbar, so a visible result
    // can be refreshed without reaching back to the toolbar.
    let toolbar_weak_textbox_vlm = capture_toolbar.as_weak();
    textbox_window.on_vlm_clicked(move || {
        if let Some(toolbar) = toolbar_weak_textbox_vlm.upgrade() {
            toolbar.invoke_vlm_clicked();
        }
    });

    let toolbar_weak_color = capture_toolbar.as_weak();
    let selection_weak_color = selection_window.as_weak();
    let state_color = state.clone();
    let selection_initialized_color = selection_initialized.clone();
    let hotkey_manager_color = hotkey_manager.clone();
    let esc_hotkey_color = esc_hotkey.clone();
    let textbox_weak_color = textbox_window.as_weak();
    capture_toolbar.on_color_picker_clicked(move || {
        if let Some(toolbar) = toolbar_weak_color.upgrade() {
            clear_textbox_result(&textbox_weak_color);
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_color,
                &state_color,
                SelectionPurpose::ColorPicker,
                false,
                true,
                &selection_initialized_color,
                &hotkey_manager_color,
                esc_hotkey_color,
            );
        }
    });

    let toolbar_weak_ruler = capture_toolbar.as_weak();
    let selection_weak_ruler = selection_window.as_weak();
    let state_ruler = state.clone();
    let selection_initialized_ruler = selection_initialized.clone();
    let hotkey_manager_ruler = hotkey_manager.clone();
    let esc_hotkey_ruler = esc_hotkey.clone();
    let textbox_weak_ruler = textbox_window.as_weak();
    capture_toolbar.on_ruler_clicked(move || {
        if let Some(toolbar) = toolbar_weak_ruler.upgrade() {
            clear_textbox_result(&textbox_weak_ruler);
            begin_toolbar_selection(
                &toolbar,
                &selection_weak_ruler,
                &state_ruler,
                SelectionPurpose::Ruler,
                false,
                false,
                &selection_initialized_ruler,
                &hotkey_manager_ruler,
                esc_hotkey_ruler,
            );
        }
    });

    let toolbar_weak_drag = capture_toolbar.as_weak();
    capture_toolbar.on_drag_requested(move || {
        let Some(toolbar) = toolbar_weak_drag.upgrade() else {
            return;
        };

        // The move button is press-on-down, so its TouchArea is still handling the pointer when
        // this callback runs. Clear the tooltip now, then wait for the input turn to finish before
        // entering Win32's modal drag loop. The ToolbarButton binding cancels the TouchArea grab;
        // without that cancellation every later button would be treated as part of the move.
        toolbar.set_active_tooltip(String::new().into());
        let toolbar_weak = toolbar.as_weak();
        slint::Timer::single_shot(Duration::from_millis(1), move || {
            let Some(toolbar) = toolbar_weak.upgrade() else {
                return;
            };
            sync_capture_toolbar_size(&toolbar);

            #[cfg(target_os = "windows")]
            toolbar.window().with_winit_window(|winit_window| {
                use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(handle) = winit_window.window_handle() {
                    if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                        win_utils::begin_window_drag(windows::Win32::Foundation::HWND(
                            handle.hwnd.get() as _,
                        ));
                    }
                }
            });

            // WM_NCLBUTTONDOWN consumes the release event, so keep the status row/height in sync
            // explicitly once the native drag loop has returned.
            toolbar.set_active_tooltip(String::new().into());
            sync_capture_toolbar_size(&toolbar);
        });
    });

    let toolbar_weak_pause = capture_toolbar.as_weak();
    let state_pause = state.clone();
    let recorder_pause = recorder_slot.clone();
    capture_toolbar.on_pause_recording_clicked(move || {
        let Some(toolbar) = toolbar_weak_pause.upgrade() else {
            return;
        };
        if toolbar.get_recording_transition() {
            return;
        }
        let Some(session) = state_pause.lock().unwrap().recording_started_at else {
            return;
        };
        let paused = !toolbar.get_recording_paused();
        let changed_at = Instant::now();
        toolbar.set_recording_transition(true);
        set_capture_toolbar_status(&toolbar, String::new());
        let toolbar = toolbar.as_weak();
        let state = state_pause.clone();
        let slot = recorder_pause.clone();
        // Finalizing an MP4 or opening NVENC can take time. Serialize against Stop
        // and ignore completions from a recording that has already been closed.
        std::thread::spawn(move || {
            let result = {
                let mut slot = slot.lock().unwrap();
                if state.lock().unwrap().recording_started_at != Some(session) {
                    return;
                }
                let Some(recorder) = slot.as_mut() else { return };
                recorder.set_paused(paused)
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(toolbar) = toolbar.upgrade() else { return };
                let mut guard = state.lock().unwrap();
                if guard.recording_started_at != Some(session) {
                    return;
                }
                // A failed resume leaves the completed clips paused and retryable.
                let paused = paused || result.is_err();
                if paused {
                    guard.recording_paused_at.get_or_insert(changed_at);
                } else if let Some(start) = guard.recording_paused_at.take() {
                    guard.recording_paused_total += changed_at.saturating_duration_since(start);
                }
                guard.recording_paused = paused;
                drop(guard);
                toolbar.set_recording_paused(paused);
                toolbar.set_recording_transition(false);
                if let Err(error) = result {
                    log::error!("Recording pause/resume failed: {error:#}");
                    set_capture_toolbar_status(&toolbar, format!("Error: {error}"));
                }
            });
        });
    });

    let toolbar_weak_stop_recording = capture_toolbar.as_weak();
    let state_stop_recording = state.clone();
    let recorder_stop_recording = recorder_slot.clone();
    let recording_border_stop_recording = recording_border_window.as_weak();
    let capture_frame_stop_recording = capture_frame_window.as_weak();
    capture_toolbar.on_stop_recording_clicked(move || {
        let Some(toolbar) = toolbar_weak_stop_recording.upgrade() else {
            return;
        };
        let Some(recorder) = recorder_stop_recording.lock().unwrap().take() else {
            return;
        };
        let (path, was_recording) = {
            let mut state = state_stop_recording.lock().unwrap();
            let path = state.recording_path.clone();
            let was_recording = state.recording;
            state.recording = false;
            state.recording_paused = false;
            state.recording_started_at = None;
            state.recording_paused_at = None;
            state.recording_paused_total = Duration::ZERO;
            (path, was_recording)
        };
        if !was_recording {
            let _ = recorder.stop();
            return;
        }
        if let Some(border) = recording_border_stop_recording.upgrade() {
            let _ = win_utils::hide_window_and_release_surface(border.window());
        }
        toolbar.set_recording(false);
        toolbar.set_recording_transition(false);
        toolbar.set_recording_paused(false);
        let result = recorder.stop();
        match result {
            Ok(()) => {
                let message = path
                    .map(|path| format!("Recording saved: {}", path.display()))
                    .unwrap_or_else(|| "Recording saved".to_string());
                set_capture_toolbar_status(&toolbar, message);
            }
            Err(error) => set_capture_toolbar_status(&toolbar, format!("Error: {error}")),
        }
        if toolbar.window().is_visible() && toolbar.get_frame_mode() {
            let frame_weak = capture_frame_stop_recording.clone();
            slint::Timer::single_shot(Duration::from_millis(1), move || {
                if let Some(frame) = frame_weak.upgrade() {
                    let _ = frame.show();
                    #[cfg(target_os = "windows")]
                    configure_capture_frame_native_window(&frame);
                }
            });
        }
    });
}
