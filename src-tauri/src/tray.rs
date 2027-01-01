//! 系统托盘初始化、灰阶暂停图标生成与动态菜单同步

use crate::db::models::now_epoch_ms;
use crate::error::AppError;
use crate::platform::window::{show_main_panel, toggle_main_panel};
use crate::state::AppState;
use std::sync::atomic::Ordering;
use tauri::image::Image;
use tauri::menu::{MenuBuilder, MenuItem, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

/// 托盘动态句柄（用于同步暂停/队列状态文案与图标）
pub struct TrayHandles {
    tray_icon: TrayIcon,
    pause_item: MenuItem<tauri::Wry>,
    queue_item: MenuItem<tauri::Wry>,
    normal_icon: Option<Image<'static>>,
    paused_icon: Option<Image<'static>>,
}

/// 将 RGBA 图标转为低饱和灰阶版本（用于暂停态托盘图标）
pub fn to_grayscale_rgba(rgba: &[u8]) -> Vec<u8> {
    let mut out = rgba.to_vec();
    for px in out.chunks_exact_mut(4) {
        let gray = (0.299 * (px[0] as f32) + 0.587 * (px[1] as f32) + 0.114 * (px[2] as f32))
            .round()
            .clamp(0.0, 255.0) as u8;
        px[0] = gray;
        px[1] = gray;
        px[2] = gray;
        px[3] = ((px[3] as f32) * 0.65).round() as u8;
    }
    out
}

/// 初始化系统托盘与右键菜单
pub fn setup_tray(
    app: &AppHandle,
    initial_paused: bool,
    initial_queue_mode: bool,
) -> Result<TrayHandles, AppError> {
    let toggle_item = MenuItemBuilder::with_id("toggle", "显示/隐藏面板 (Alt+V)")
        .build(app)?;
    let pause_item = MenuItemBuilder::with_id(
        "toggle_pause",
        if initial_paused {
            "恢复采集"
        } else {
            "暂停采集"
        },
    )
    .build(app)?;
    let queue_item = MenuItemBuilder::with_id(
        "toggle_queue",
        if initial_queue_mode {
            "关闭队列模式"
        } else {
            "开启队列模式"
        },
    )
    .build(app)?;
    let capture_window_item =
        MenuItemBuilder::with_id("capture_window", "窗口抓拍 (Alt+W)").build(app)?;
    let capture_region_item =
        MenuItemBuilder::with_id("capture_region", "区域截图 (Alt+X)").build(app)?;
    let capture_monitor_item =
        MenuItemBuilder::with_id("capture_monitor", "全屏抓拍").build(app)?;
    let settings_item = MenuItemBuilder::with_id("settings", "设置").build(app)?;
    let quit_item = MenuItemBuilder::with_id("quit", "退出 ShelfClip").build(app)?;

    let menu = MenuBuilder::new(app)
        .items(&[
            &toggle_item,
            &pause_item,
            &queue_item,
            &capture_window_item,
            &capture_region_item,
            &capture_monitor_item,
            &settings_item,
            &quit_item,
        ])
        .build()?;

    let normal_icon = app
        .default_window_icon()
        .map(|img| Image::new_owned(img.rgba().to_vec(), img.width(), img.height()));
    let paused_icon = normal_icon.as_ref().map(|img| {
        let gray = to_grayscale_rgba(img.rgba());
        Image::new_owned(gray, img.width(), img.height())
    });

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip(if initial_paused {
            "ShelfClip（已暂停采集）"
        } else {
            "ShelfClip（监听中 · Alt+Shift+V）"
        })
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_panel(tray.app_handle());
            }
        })
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "toggle" => toggle_main_panel(app_handle),
            "toggle_pause" => {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    let now_ms = now_epoch_ms();
                    let (is_paused, _) = state.pause_controller.is_paused_now(now_ms);
                    let next = if is_paused {
                        state.pause_controller.resume()
                    } else {
                        state.pause_controller.pause(None, now_ms)
                    };
                    let _ = state.db.set_setting(
                        "capture_paused",
                        if next.paused { "true" } else { "false" },
                    );
                    sync_tray_pause_state(app_handle, next.paused);
                    let _ = app_handle.emit("pause-status-changed", next);
                }
            }
            "toggle_queue" => {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    let next = !state.queue_mode_enabled.load(Ordering::SeqCst);
                    state.queue_mode_enabled.store(next, Ordering::SeqCst);
                    sync_tray_queue_state(app_handle, next);
                    let _ = app_handle.emit("queue-mode-changed", next);
                }
            }
            "capture_window" => {
                let handle = app_handle.clone();
                std::thread::spawn(move || {
                    if let Some(state) = handle.try_state::<AppState>() {
                        if let Err(err) =
                            crate::platform::capture::execute_window_capture(&handle, &state)
                        {
                            tracing::warn!(error = %err, "托盘窗口抓拍失败");
                            crate::platform::hud_toast::show_capture_hud(
                                "✕ 窗口抓拍失败",
                                err.to_string(),
                                crate::platform::hud_toast::HudTone::Error,
                            );
                            flash_tray_notice(
                                &handle,
                                &format!("ShelfClip：{err}"),
                                std::time::Duration::from_secs(2),
                            );
                        }
                    }
                });
            }
            "capture_region" => {
                let handle = app_handle.clone();
                std::thread::spawn(move || {
                    if let Some(state) = handle.try_state::<AppState>() {
                        if let Err(err) =
                            crate::platform::region_overlay::execute_region_capture(&handle, &state)
                        {
                            tracing::warn!(error = %err, "托盘区域截图失败");
                            crate::platform::hud_toast::show_capture_hud(
                                "✕ 区域截图失败",
                                err.to_string(),
                                crate::platform::hud_toast::HudTone::Error,
                            );
                            flash_tray_notice(
                                &handle,
                                &format!("ShelfClip：{err}"),
                                std::time::Duration::from_secs(2),
                            );
                        }
                    }
                });
            }
            "capture_monitor" => {
                let handle = app_handle.clone();
                std::thread::spawn(move || {
                    if let Some(state) = handle.try_state::<AppState>() {
                        if let Err(err) =
                            crate::platform::capture::execute_monitor_capture(&handle, &state)
                        {
                            tracing::warn!(error = %err, "托盘全屏抓拍失败");
                            crate::platform::hud_toast::show_capture_hud(
                                "✕ 全屏抓拍失败",
                                err.to_string(),
                                crate::platform::hud_toast::HudTone::Error,
                            );
                            flash_tray_notice(
                                &handle,
                                &format!("ShelfClip：{err}"),
                                std::time::Duration::from_secs(2),
                            );
                        }
                    }
                });
            }
            "settings" => {
                show_main_panel(app_handle);
                let _ = app_handle.emit("open-settings", ());
            }
            "quit" => {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    let _ = crate::platform::pin_image::close_all_pin_windows();
                    state.undo_manager.finalize_now();
                    state.stop_clipboard_listener();
                }
                app_handle.exit(0);
            }
            _ => {}
        });

    if initial_paused {
        if let Some(ref icon) = paused_icon {
            builder = builder.icon(icon.clone());
        }
    } else if let Some(ref icon) = normal_icon {
        builder = builder.icon(icon.clone());
    }

    let tray_icon = builder.build(app)?;
    tracing::info!("系统托盘已初始化");

    Ok(TrayHandles {
        tray_icon,
        pause_item,
        queue_item,
        normal_icon,
        paused_icon,
    })
}

/// 同步托盘图标、Tooltip 与“暂停/恢复采集”菜单文案
pub fn sync_tray_pause_state(app: &AppHandle, paused: bool) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let Ok(guard) = state.tray_handles.lock() else {
        return;
    };
    let Some(ref handles) = *guard else {
        return;
    };

    let _ = handles
        .pause_item
        .set_text(if paused { "恢复采集" } else { "暂停采集" });
    let _ = handles.tray_icon.set_tooltip(Some(if paused {
        "ShelfClip（已暂停采集）"
    } else {
        "ShelfClip（监听中 · Alt+Shift+V）"
    }));
    let target_icon = if paused {
        handles.paused_icon.as_ref()
    } else {
        handles.normal_icon.as_ref()
    };
    if let Some(icon) = target_icon {
        let _ = handles.tray_icon.set_icon(Some(icon.clone()));
    }
}

/// 同步托盘“队列模式”菜单文案（开启时附带未消费剩余条数）
pub fn sync_tray_queue_state(app: &AppHandle, enabled: bool) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let remaining = if enabled {
        state.db.count_unconsumed_queue().unwrap_or(0)
    } else {
        0
    };
    let Ok(guard) = state.tray_handles.lock() else {
        return;
    };
    let Some(ref handles) = *guard else {
        return;
    };

    let label = if enabled {
        format!("关闭队列模式 (剩余 {remaining})")
    } else {
        "开启队列模式".to_string()
    };
    let _ = handles.queue_item.set_text(label);
}

/// 短暂闪烁托盘图标并更新 Tooltip 提示（用于队列清空、UIPI 降级等非打断提示）
pub fn flash_tray_notice(app: &AppHandle, notice: &str, duration: std::time::Duration) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if let Ok(guard) = state.tray_handles.lock() {
        if let Some(ref handles) = *guard {
            let _ = handles.tray_icon.set_tooltip(Some(notice));
            if let Some(ref pulse_icon) = handles.paused_icon {
                let _ = handles.tray_icon.set_icon(Some(pulse_icon.clone()));
            }
        }
    }

    let app_for_restore = app.clone();
    std::thread::spawn(move || {
        // 先短暂闪烁图标 250ms 后恢复当前暂停态图标，Tooltip 在 duration 后恢复
        std::thread::sleep(std::time::Duration::from_millis(250));
        if let Some(st) = app_for_restore.try_state::<AppState>() {
            let (is_paused, _) = st.pause_controller.is_paused_now(now_epoch_ms());
            if let Ok(guard) = st.tray_handles.lock() {
                if let Some(ref handles) = *guard {
                    let target_icon = if is_paused {
                        handles.paused_icon.as_ref()
                    } else {
                        handles.normal_icon.as_ref()
                    };
                    if let Some(icon) = target_icon {
                        let _ = handles.tray_icon.set_icon(Some(icon.clone()));
                    }
                }
            }
        }

        let remaining_wait = duration.saturating_sub(std::time::Duration::from_millis(250));
        if !remaining_wait.is_zero() {
            std::thread::sleep(remaining_wait);
        }
        if let Some(st) = app_for_restore.try_state::<AppState>() {
            let (is_paused, _) = st.pause_controller.is_paused_now(now_epoch_ms());
            sync_tray_pause_state(&app_for_restore, is_paused);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_grayscale_rgba_conversion() {
        let input = vec![255, 0, 0, 200, 0, 255, 0, 100];
        let output = to_grayscale_rgba(&input);
        assert_eq!(output.len(), input.len());
        assert_eq!(output[0], output[1]);
        assert_eq!(output[1], output[2]);
        assert!(output[3] < input[3]);
        assert_eq!(output[4], output[5]);
        assert_eq!(output[5], output[6]);
    }
}
