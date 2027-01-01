//! 系统、窗口控制、热键状态与启动自检 IPC 命令

use crate::clipboard::pause::PauseStatus;
use crate::db::models::now_epoch_ms;
use crate::error::AppError;
use crate::hotkey::HotkeyStatus;
use crate::paths::AppPaths;
use crate::platform::os_compat::OsCompatInfo;
use crate::platform::window::{self, TargetWindowInfo};
use crate::state::AppState;
use serde::Serialize;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, State};

/// 返回给前端的启动自检信息
#[derive(Debug, Clone, Serialize)]
pub struct AppBootstrapInfo {
    pub app_name: &'static str,
    pub app_version: &'static str,
    pub os_compat: OsCompatInfo,
    pub paths: AppPaths,
    pub db_schema_version: i32,
    pub queue_count: usize,
    pub pinned_count: usize,
    pub queue_limit: usize,
    pub pin_limit: usize,
    pub pause_status: PauseStatus,
    pub hotkeys: Vec<HotkeyStatus>,
    pub queue_mode_enabled: bool,
    pub queue_order: String,
    pub transform_default_action: String,
    pub mcp_enabled: bool,
    pub theme: String,
    pub language: String,
    pub glass_material: String,
    pub glass_opacity: usize,
    pub glass_blur_px: usize,
    pub glass_saturation: usize,
    pub glass_specular: bool,
}

/// 读取应用版本、系统兼容性、本地目录、数据库、热键与采集暂停状态
#[tauri::command]
pub fn get_app_bootstrap_info(state: State<'_, AppState>) -> Result<AppBootstrapInfo, AppError> {
    let (queue_count, pinned_count) = state.db.count_zones()?;
    let hotkeys = state
        .hotkey_statuses
        .lock()
        .map_err(|_| AppError::StatePoisoned)?
        .clone();
    Ok(AppBootstrapInfo {
        app_name: "ShelfClip",
        app_version: env!("CARGO_PKG_VERSION"),
        os_compat: state.os_compat.clone(),
        paths: state.paths.clone(),
        db_schema_version: state.db.schema_version,
        queue_count,
        pinned_count,
        queue_limit: state.db.get_usize_setting("queue_limit", 30).clamp(10, 100),
        pin_limit: state.db.get_usize_setting("pin_limit", 200).clamp(20, 500),
        pause_status: state.pause_controller.status(now_epoch_ms()),
        hotkeys,
        queue_mode_enabled: state.queue_mode_enabled.load(Ordering::SeqCst),
        queue_order: state.db.get_string_setting("queue_order", "fifo"),
        transform_default_action: state
            .db
            .get_string_setting("transform_default_action", "paste"),
        mcp_enabled: state.db.get_bool_setting("mcp_enabled", false),
        theme: state.db.get_string_setting("theme", "system"),
        language: state.db.get_string_setting("language", "zh-CN"),
        glass_material: state.db.get_string_setting("glass_material", "acrylic"),
        glass_opacity: state.db.get_usize_setting("glass_opacity", 68).clamp(15, 95),
        glass_blur_px: state.db.get_usize_setting("glass_blur_px", 24).clamp(0, 40),
        glass_saturation: state
            .db
            .get_usize_setting("glass_saturation", 160)
            .clamp(100, 220),
        glass_specular: state.db.get_bool_setting("glass_specular", true),
    })
}

/// 呼出主面板
#[tauri::command]
pub fn show_main_panel(app: AppHandle) {
    window::show_main_panel(&app);
}

/// 隐藏主面板到托盘（自动切换 WebView2 低内存目标）
#[tauri::command]
pub fn hide_main_panel(app: AppHandle) {
    window::hide_main_panel(&app);
}

/// 临时暂停/恢复失焦自动隐藏（打开设置视图或右键菜单时调用）
#[tauri::command]
pub fn set_auto_hide_suspended(state: State<'_, AppState>, suspended: bool) {
    state.auto_hide_suspended.store(suspended, Ordering::SeqCst);
}

/// 读取呼出面板前记录的外部目标窗口信息
#[tauri::command]
pub fn get_last_target_window(
    state: State<'_, AppState>,
) -> Result<Option<TargetWindowInfo>, AppError> {
    Ok(state
        .last_target_window
        .lock()
        .map_err(|_| AppError::StatePoisoned)?
        .clone())
}

/// 切换队列消费模式（FIFO）并同步托盘菜单
#[tauri::command]
pub fn set_queue_mode_enabled(app: AppHandle, state: State<'_, AppState>, enabled: bool) {
    state.queue_mode_enabled.store(enabled, Ordering::SeqCst);
    crate::tray::sync_tray_queue_state(&app, enabled);
    let _ = app.emit("queue-mode-changed", enabled);
}

/// 切换队列消费顺序（"fifo" 先进先出 / "lifo" 后进先出）并持久化
#[tauri::command]
pub fn set_queue_order(
    app: AppHandle,
    state: State<'_, AppState>,
    order: String,
) -> Result<String, AppError> {
    let normalized = match order.trim().to_ascii_lowercase().as_str() {
        "fifo" => "fifo",
        "lifo" => "lifo",
        other => {
            return Err(AppError::InvalidArgument(format!(
                "不支持的队列顺序: {other}（仅支持 fifo / lifo）"
            )));
        }
    };
    let json_val = format!("\"{normalized}\"");
    state.db.set_setting("queue_order", &json_val)?;
    let _ = app.emit("queue-order-changed", normalized);
    Ok(normalized.to_string())
}
