//! 全局热键注册、冲突记录与统一动作分发（对齐规格书 §5）

use crate::error::AppError;
use crate::platform::window::toggle_main_panel;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

/// 支持的全局热键动作
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyAction {
    TogglePanel,
    QueuePaste,
    CaptureWindow,
    CaptureRegion,
    TogglePause,
}

impl HotkeyAction {
    pub fn setting_key(self) -> &'static str {
        match self {
            Self::TogglePanel => "hotkey_toggle_panel",
            Self::QueuePaste => "hotkey_queue_paste",
            Self::CaptureWindow => "hotkey_capture_window",
            Self::CaptureRegion => "hotkey_capture_region",
            Self::TogglePause => "hotkey_toggle_pause",
        }
    }

    pub fn default_shortcut(self) -> &'static str {
        match self {
            Self::TogglePanel => "Alt+V",
            Self::QueuePaste => "Alt+Q",
            Self::CaptureWindow => "Alt+W",
            Self::CaptureRegion => "Alt+X",
            Self::TogglePause => "",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::TogglePanel => "呼出/隐藏面板",
            Self::QueuePaste => "队列粘贴",
            Self::CaptureWindow => "窗口静默抓拍",
            Self::CaptureRegion => "区域截图",
            Self::TogglePause => "暂停/恢复采集",
        }
    }

    pub const ALL: [Self; 5] = [
        Self::TogglePanel,
        Self::QueuePaste,
        Self::CaptureWindow,
        Self::CaptureRegion,
        Self::TogglePause,
    ];
}

/// 单个热键注册状态（用于前端与设置页标红展示冲突）
#[derive(Debug, Clone, Serialize)]
pub struct HotkeyStatus {
    pub action: HotkeyAction,
    pub display_name: &'static str,
    pub shortcut: String,
    pub registered: bool,
    pub error: Option<String>,
}

/// 按设置逐个注册全局热键；单条冲突不影响其他热键
pub fn register_all_hotkeys(app: &AppHandle, state: &AppState) -> Vec<HotkeyStatus> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();

    let mut statuses = Vec::with_capacity(HotkeyAction::ALL.len());
    let mut bindings = Vec::new();

    for action in HotkeyAction::ALL {
        let shortcut_str = state
            .db
            .get_string_setting(action.setting_key(), action.default_shortcut())
            .trim()
            .to_string();

        if shortcut_str.is_empty() {
            statuses.push(HotkeyStatus {
                action,
                display_name: action.display_name(),
                shortcut: String::new(),
                registered: false,
                error: None,
            });
            continue;
        }

        let parsed = match Shortcut::from_str(&shortcut_str) {
            Ok(sc) => sc,
            Err(err) => {
                let msg = format!("热键格式无效: {err}");
                tracing::warn!(action = ?action, shortcut = %shortcut_str, error = %msg, "热键解析失败");
                statuses.push(HotkeyStatus {
                    action,
                    display_name: action.display_name(),
                    shortcut: shortcut_str,
                    registered: false,
                    error: Some(msg),
                });
                continue;
            }
        };

        match gs.register(parsed) {
            Ok(()) => {
                tracing::info!(action = ?action, shortcut = %shortcut_str, "全局热键注册成功");
                bindings.push((parsed.id(), action));
                statuses.push(HotkeyStatus {
                    action,
                    display_name: action.display_name(),
                    shortcut: shortcut_str,
                    registered: true,
                    error: None,
                });
            }
            Err(err) => {
                let msg = format!("注册失败（可能被其他程序占用）: {err}");
                tracing::warn!(action = ?action, shortcut = %shortcut_str, error = %msg, "全局热键冲突");
                statuses.push(HotkeyStatus {
                    action,
                    display_name: action.display_name(),
                    shortcut: shortcut_str,
                    registered: false,
                    error: Some(msg),
                });
            }
        }
    }

    if let Ok(mut guard) = state.hotkey_statuses.lock() {
        *guard = statuses.clone();
    }
    if let Ok(mut guard) = state.hotkey_bindings.lock() {
        *guard = bindings;
    }

    statuses
}

/// 更新单个全局热键（先校验格式再落盘并重新注册，广播 "hotkeys-updated"）
pub fn update_hotkey_shortcut(
    app: &AppHandle,
    state: &AppState,
    action: HotkeyAction,
    raw_shortcut: &str,
) -> Result<Vec<HotkeyStatus>, AppError> {
    let trimmed = raw_shortcut.trim();
    if !trimmed.is_empty() {
        Shortcut::from_str(trimmed)
            .map_err(|err| AppError::InvalidArgument(format!("热键格式无效「{trimmed}」: {err}")))?;
    }
    let json_val = serde_json::to_string(trimmed)
        .map_err(|err| AppError::InvalidArgument(format!("序列化热键失败: {err}")))?;
    state.db.set_setting(action.setting_key(), &json_val)?;

    let statuses = register_all_hotkeys(app, state);
    let _ = app.emit("hotkeys-updated", statuses.clone());
    Ok(statuses)
}

/// 一键恢复全部全局热键为默认值并重新注册
pub fn reset_default_hotkeys(
    app: &AppHandle,
    state: &AppState,
) -> Result<Vec<HotkeyStatus>, AppError> {
    for action in HotkeyAction::ALL {
        let json_val = serde_json::to_string(action.default_shortcut())
            .map_err(|err| AppError::InvalidArgument(format!("序列化默认热键失败: {err}")))?;
        state.db.set_setting(action.setting_key(), &json_val)?;
    }

    let statuses = register_all_hotkeys(app, state);
    let _ = app.emit("hotkeys-updated", statuses.clone());
    Ok(statuses)
}

/// 分发已触发的全局热键动作
pub fn handle_hotkey_triggered(app: &AppHandle, shortcut_id: u32) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let action = state
        .hotkey_bindings
        .lock()
        .ok()
        .and_then(|bindings| {
            bindings
                .iter()
                .find(|(id, _)| *id == shortcut_id)
                .map(|(_, act)| *act)
        });
    let Some(action) = action else {
        return;
    };

    match action {
        HotkeyAction::TogglePanel => toggle_main_panel(app),
        HotkeyAction::QueuePaste => {
            if !state.queue_mode_enabled.load(Ordering::SeqCst) {
                return;
            }
            let app_handle = app.clone();
            std::thread::spawn(move || {
                if let Some(bg_state) = app_handle.try_state::<AppState>() {
                    if let Err(err) =
                        crate::platform::paste::execute_queue_paste(&app_handle, &bg_state)
                    {
                        tracing::error!(error = %err, "热键触发队列粘贴失败");
                    }
                }
            });
        }
        HotkeyAction::CaptureWindow => {
            let app_handle = app.clone();
            std::thread::spawn(move || {
                if let Some(bg_state) = app_handle.try_state::<AppState>() {
                    if let Err(err) =
                        crate::platform::capture::execute_window_capture(&app_handle, &bg_state)
                    {
                        tracing::warn!(error = %err, "热键窗口抓拍失败");
                        crate::platform::hud_toast::show_capture_hud(
                            "✕ 窗口抓拍失败",
                            err.to_string(),
                            crate::platform::hud_toast::HudTone::Error,
                        );
                        crate::tray::flash_tray_notice(
                            &app_handle,
                            &format!("ShelfClip：{err}"),
                            std::time::Duration::from_secs(2),
                        );
                    }
                }
            });
        }
        HotkeyAction::CaptureRegion => {
            let app_handle = app.clone();
            std::thread::spawn(move || {
                if let Some(bg_state) = app_handle.try_state::<AppState>() {
                    if let Err(err) =
                        crate::platform::region_overlay::execute_region_capture(&app_handle, &bg_state)
                    {
                        tracing::warn!(error = %err, "热键区域截图失败");
                        crate::platform::hud_toast::show_capture_hud(
                            "✕ 区域截图失败",
                            err.to_string(),
                            crate::platform::hud_toast::HudTone::Error,
                        );
                        crate::tray::flash_tray_notice(
                            &app_handle,
                            &format!("ShelfClip：{err}"),
                            std::time::Duration::from_secs(2),
                        );
                    }
                }
            });
        }
        HotkeyAction::TogglePause => {
            let now_ms = crate::db::models::now_epoch_ms();
            let (is_paused, _) = state.pause_controller.is_paused_now(now_ms);
            let next = if is_paused {
                state.pause_controller.resume()
            } else {
                state.pause_controller.pause(None, now_ms)
            };
            let _ = state
                .db
                .set_setting("capture_paused", if next.paused { "true" } else { "false" });
            crate::tray::sync_tray_pause_state(app, next.paused);
            let _ = app.emit("pause-status-changed", next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_hotkey_strings_parse_valid() {
        for action in HotkeyAction::ALL {
            let raw = action.default_shortcut();
            if raw.is_empty() {
                continue;
            }
            assert!(
                Shortcut::from_str(raw).is_ok(),
                "默认热键无法解析: {:?} => {raw}",
                action
            );
        }
    }
}
