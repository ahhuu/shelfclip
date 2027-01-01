//! 设置项读写、全局热键改绑、规则管理、数据目录与清空全部数据 IPC 命令

use crate::db::models::{
    compute_content_hash, now_epoch_ms, ContentType, NewClipItemInput, NewClipPayloadInput,
    PayloadFormat, RuleRecord, StartupCleanupReport, StorageMode, Zone,
};
use crate::db::Database;
use crate::error::AppError;
use crate::hotkey::{reset_default_hotkeys, update_hotkey_shortcut, HotkeyAction, HotkeyStatus};
use crate::pipeline::classifier::classify_text;
use crate::pipeline::redact::inspect_and_redact;
use crate::pipeline::resolve_payload_text;
use crate::pipeline::secret_store::MemorySecretStore;
use crate::platform::dpapi;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;
use zeroize::Zeroizing;

/// 全量应用设置（对齐规格书 §4.10，供设置页读写）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppSettings {
    // 通用
    pub popup_position_mode: String,
    pub queue_limit: usize,
    pub pin_limit: usize,
    pub image_cache_retention_days: usize,
    pub pause_restore_on_restart: bool,
    pub queue_order: String,
    pub language: String,
    pub theme: String,
    // 采集
    pub max_text_bytes: usize,
    pub max_image_pixels: usize,
    pub record_window_title: bool,
    // 粘贴
    pub paste_delay_ms: usize,
    pub restore_clipboard_after_paste: bool,
    pub transform_default_action: String,
    pub app_paste_shortcuts: HashMap<String, String>,
    // 隐私
    pub sensitive_storage_policy: String,
    // 截图
    pub capture_include_cursor: bool,
    pub capture_win10_fallback: String,
    // 外观与液态玻璃质感
    pub glass_material: String,
    pub glass_opacity: usize,
    pub glass_blur_px: usize,
    pub glass_saturation: usize,
    pub glass_specular: bool,
}

/// 从数据库读取当前生效的液态玻璃视觉参数
pub fn read_glass_visual_config(db: &Database) -> crate::platform::os_compat::GlassVisualConfig {
    let theme = normalize_enum(
        &db.get_string_setting("theme", "system"),
        &["system", "dark", "light"],
        "system",
    );
    crate::platform::os_compat::GlassVisualConfig {
        material: normalize_enum(
            &db.get_string_setting("glass_material", "acrylic"),
            &["acrylic", "mica", "tabbed", "solid"],
            "acrylic",
        ),
        opacity: db.get_usize_setting("glass_opacity", 68).clamp(15, 95),
        blur_px: db.get_usize_setting("glass_blur_px", 24).clamp(0, 40),
        saturation: db.get_usize_setting("glass_saturation", 160).clamp(100, 220),
        specular: db.get_bool_setting("glass_specular", true),
        light_theme: crate::platform::os_compat::is_effective_light_theme(&theme),
    }
}

fn normalize_enum<'a>(raw: &str, allowed: &[&'a str], default_val: &'a str) -> String {
    let trimmed = raw.trim();
    if let Some(hit) = allowed.iter().find(|item| item.eq_ignore_ascii_case(trimmed)) {
        (*hit).to_string()
    } else {
        default_val.to_string()
    }
}

/// 从数据库读取并规范化全部设置项
pub fn read_app_settings(db: &Database) -> AppSettings {
    let shortcuts_raw = db.get_string_setting("app_paste_shortcuts", "{}");
    let app_paste_shortcuts: HashMap<String, String> =
        serde_json::from_str(&shortcuts_raw).unwrap_or_default();

    AppSettings {
        popup_position_mode: normalize_enum(
            &db.get_string_setting("popup_position_mode", "cursor"),
            &["cursor", "dock_right", "fixed"],
            "cursor",
        ),
        queue_limit: db.get_usize_setting("queue_limit", 30).clamp(10, 100),
        pin_limit: db.get_usize_setting("pin_limit", 200).clamp(20, 500),
        image_cache_retention_days: db
            .get_usize_setting("image_cache_retention_days", 7)
            .clamp(1, 365),
        pause_restore_on_restart: db.get_bool_setting("pause_restore_on_restart", true),
        queue_order: normalize_enum(
            &db.get_string_setting("queue_order", "fifo"),
            &["fifo", "lifo"],
            "fifo",
        ),
        language: normalize_enum(
            &db.get_string_setting("language", "zh-CN"),
            &["zh-CN", "en-US"],
            "zh-CN",
        ),
        theme: normalize_enum(
            &db.get_string_setting("theme", "system"),
            &["system", "dark", "light"],
            "system",
        ),
        max_text_bytes: db
            .get_usize_setting("max_text_bytes", 2_097_152)
            .clamp(65_536, 20_971_520),
        max_image_pixels: db
            .get_usize_setting("max_image_pixels", 80_000_000)
            .clamp(1_000_000, 120_000_000),
        record_window_title: db.get_bool_setting("record_window_title", false),
        paste_delay_ms: db.get_usize_setting("paste_delay_ms", 50).clamp(0, 1000),
        restore_clipboard_after_paste: db.get_bool_setting("restore_clipboard_after_paste", false),
        transform_default_action: normalize_enum(
            &db.get_string_setting("transform_default_action", "paste"),
            &["paste", "copy_only", "save_as_new"],
            "paste",
        ),
        app_paste_shortcuts,
        sensitive_storage_policy: normalize_enum(
            &db.get_string_setting("sensitive_storage_policy", "memory"),
            &["memory", "skip"],
            "memory",
        ),
        capture_include_cursor: db.get_bool_setting("capture_include_cursor", false),
        capture_win10_fallback: normalize_enum(
            &db.get_string_setting("capture_win10_fallback", "wgc"),
            &["wgc", "print_window"],
            "wgc",
        ),
        glass_material: normalize_enum(
            &db.get_string_setting("glass_material", "acrylic"),
            &["acrylic", "mica", "tabbed", "solid"],
            "acrylic",
        ),
        glass_opacity: db.get_usize_setting("glass_opacity", 68).clamp(15, 95),
        glass_blur_px: db.get_usize_setting("glass_blur_px", 24).clamp(0, 40),
        glass_saturation: db.get_usize_setting("glass_saturation", 160).clamp(100, 220),
        glass_specular: db.get_bool_setting("glass_specular", true),
    }
}

/// 校验范围并持久化全量设置项
pub fn write_app_settings(db: &Database, input: &AppSettings) -> Result<AppSettings, AppError> {
    let mut sanitized_shortcuts = HashMap::new();
    for (process_name, mode_val) in &input.app_paste_shortcuts {
        let proc_trimmed = process_name.trim();
        if proc_trimmed.is_empty() {
            continue;
        }
        let normalized_mode =
            normalize_enum(mode_val, &["ctrl_v", "shift_insert"], "ctrl_v");
        sanitized_shortcuts.insert(proc_trimmed.to_string(), normalized_mode);
    }

    let clean = AppSettings {
        popup_position_mode: normalize_enum(
            &input.popup_position_mode,
            &["cursor", "dock_right", "fixed"],
            "cursor",
        ),
        queue_limit: input.queue_limit.clamp(10, 100),
        pin_limit: input.pin_limit.clamp(20, 500),
        image_cache_retention_days: input.image_cache_retention_days.clamp(1, 365),
        pause_restore_on_restart: input.pause_restore_on_restart,
        queue_order: normalize_enum(&input.queue_order, &["fifo", "lifo"], "fifo"),
        language: normalize_enum(&input.language, &["zh-CN", "en-US"], "zh-CN"),
        theme: normalize_enum(&input.theme, &["system", "dark", "light"], "system"),
        max_text_bytes: input.max_text_bytes.clamp(65_536, 20_971_520),
        max_image_pixels: input.max_image_pixels.clamp(1_000_000, 120_000_000),
        record_window_title: input.record_window_title,
        paste_delay_ms: input.paste_delay_ms.clamp(0, 1000),
        restore_clipboard_after_paste: input.restore_clipboard_after_paste,
        transform_default_action: normalize_enum(
            &input.transform_default_action,
            &["paste", "copy_only", "save_as_new"],
            "paste",
        ),
        app_paste_shortcuts: sanitized_shortcuts,
        sensitive_storage_policy: normalize_enum(
            &input.sensitive_storage_policy,
            &["memory", "skip"],
            "memory",
        ),
        capture_include_cursor: input.capture_include_cursor,
        capture_win10_fallback: normalize_enum(
            &input.capture_win10_fallback,
            &["wgc", "print_window"],
            "wgc",
        ),
        glass_material: normalize_enum(
            &input.glass_material,
            &["acrylic", "mica", "tabbed", "solid"],
            "acrylic",
        ),
        glass_opacity: input.glass_opacity.clamp(15, 95),
        glass_blur_px: input.glass_blur_px.clamp(0, 40),
        glass_saturation: input.glass_saturation.clamp(100, 220),
        glass_specular: input.glass_specular,
    };

    let serialize_err = |err: serde_json::Error| {
        AppError::InvalidArgument(format!("序列化设置项失败: {err}"))
    };

    db.set_setting(
        "popup_position_mode",
        &serde_json::to_string(&clean.popup_position_mode).map_err(serialize_err)?,
    )?;
    db.set_setting("queue_limit", &clean.queue_limit.to_string())?;
    db.set_setting("pin_limit", &clean.pin_limit.to_string())?;
    db.set_setting(
        "image_cache_retention_days",
        &clean.image_cache_retention_days.to_string(),
    )?;
    db.set_setting(
        "pause_restore_on_restart",
        if clean.pause_restore_on_restart {
            "true"
        } else {
            "false"
        },
    )?;
    db.set_setting(
        "queue_order",
        &serde_json::to_string(&clean.queue_order).map_err(serialize_err)?,
    )?;
    db.set_setting(
        "language",
        &serde_json::to_string(&clean.language).map_err(serialize_err)?,
    )?;
    db.set_setting(
        "theme",
        &serde_json::to_string(&clean.theme).map_err(serialize_err)?,
    )?;
    db.set_setting("max_text_bytes", &clean.max_text_bytes.to_string())?;
    db.set_setting("max_image_pixels", &clean.max_image_pixels.to_string())?;
    db.set_setting(
        "record_window_title",
        if clean.record_window_title {
            "true"
        } else {
            "false"
        },
    )?;
    db.set_setting("paste_delay_ms", &clean.paste_delay_ms.to_string())?;
    db.set_setting(
        "restore_clipboard_after_paste",
        if clean.restore_clipboard_after_paste {
            "true"
        } else {
            "false"
        },
    )?;
    db.set_setting(
        "transform_default_action",
        &serde_json::to_string(&clean.transform_default_action).map_err(serialize_err)?,
    )?;
    let shortcuts_json =
        serde_json::to_string(&clean.app_paste_shortcuts).map_err(serialize_err)?;
    db.set_setting(
        "app_paste_shortcuts",
        &serde_json::to_string(&shortcuts_json).map_err(serialize_err)?,
    )?;
    db.set_setting(
        "sensitive_storage_policy",
        &serde_json::to_string(&clean.sensitive_storage_policy).map_err(serialize_err)?,
    )?;
    db.set_setting(
        "capture_include_cursor",
        if clean.capture_include_cursor {
            "true"
        } else {
            "false"
        },
    )?;
    db.set_setting(
        "capture_win10_fallback",
        &serde_json::to_string(&clean.capture_win10_fallback).map_err(serialize_err)?,
    )?;
    db.set_setting(
        "glass_material",
        &serde_json::to_string(&clean.glass_material).map_err(serialize_err)?,
    )?;
    db.set_setting("glass_opacity", &clean.glass_opacity.to_string())?;
    db.set_setting("glass_blur_px", &clean.glass_blur_px.to_string())?;
    db.set_setting("glass_saturation", &clean.glass_saturation.to_string())?;
    db.set_setting(
        "glass_specular",
        if clean.glass_specular { "true" } else { "false" },
    )?;

    Ok(clean)
}

/// 校验并保存自定义规则（脱敏规则额外校验正则语法）
fn save_custom_rule_inner(
    db: &Database,
    kind: &str,
    name: &str,
    pattern: &str,
    id: Option<&str>,
) -> Result<RuleRecord, AppError> {
    let trimmed_kind = kind.trim();
    if !matches!(
        trimmed_kind,
        "blacklist_process" | "redact" | "url_tracking_param"
    ) {
        return Err(AppError::InvalidArgument(format!(
            "不支持的规则类别: {trimmed_kind}"
        )));
    }
    let trimmed_name = name.trim();
    let trimmed_pattern = pattern.trim();
    if trimmed_name.is_empty() || trimmed_pattern.is_empty() {
        return Err(AppError::InvalidArgument(
            "规则名称与匹配内容不能为空".to_string(),
        ));
    }
    if trimmed_kind == "redact" {
        regex::Regex::new(trimmed_pattern)
            .map_err(|err| AppError::InvalidArgument(format!("正则表达式语法无效: {err}")))?;
    }

    let rule = RuleRecord {
        id: id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("custom_{}", Uuid::now_v7())),
        kind: trimmed_kind.to_string(),
        name: trimmed_name.to_string(),
        pattern: trimmed_pattern.to_string(),
        enabled: true,
        builtin: false,
    };
    db.upsert_rule(&rule)?;
    Ok(rule)
}

/// 获取全部应用设置
#[tauri::command]
pub fn get_app_settings(state: State<'_, AppState>) -> Result<AppSettings, AppError> {
    Ok(read_app_settings(&state.db))
}

/// 保存全部应用设置并广播即时更新事件
#[tauri::command]
pub fn update_app_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: AppSettings,
) -> Result<AppSettings, AppError> {
    let saved = write_app_settings(&state.db, &settings)?;
    // 若用户调低了暂存区上限，立即执行淘汰并清理内存敏感载荷
    let evicted_ids = state.db.enforce_queue_limit()?;
    if !evicted_ids.is_empty() {
        state.memory_secrets.remove_ids(&evicted_ids);
        let _ = app.emit("clipboard-updated", ());
    }
    // 实时刷新主窗口原生 Acrylic / Mica / Tabbed 材质与主题底色
    if let Some(window) = app.get_webview_window("main") {
        let visual = read_glass_visual_config(&state.db);
        crate::platform::os_compat::apply_window_backdrop(&window, &state.os_compat, &visual);
    }
    let _ = app.emit("queue-order-changed", saved.queue_order.clone());
    let _ = app.emit("settings-updated", saved.clone());
    Ok(saved)
}

/// 更新单个全局热键绑定并立即重新注册
#[tauri::command]
pub fn update_hotkey(
    app: AppHandle,
    state: State<'_, AppState>,
    action: HotkeyAction,
    shortcut: String,
) -> Result<Vec<HotkeyStatus>, AppError> {
    update_hotkey_shortcut(&app, &state, action, &shortcut)
}

/// 一键恢复全部全局热键为默认值
#[tauri::command]
pub fn reset_hotkeys(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<HotkeyStatus>, AppError> {
    reset_default_hotkeys(&app, &state)
}

/// 查询规则列表（可选按 kind 过滤）
#[tauri::command]
pub fn list_rules(
    state: State<'_, AppState>,
    kind: Option<String>,
) -> Result<Vec<RuleRecord>, AppError> {
    state.db.list_rules(kind.as_deref())
}

/// 切换指定规则的启用状态（内置规则同样允许启停）
#[tauri::command]
pub fn set_rule_enabled(
    state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<(), AppError> {
    state.db.set_rule_enabled(&id, enabled)
}

/// 新增或编辑自定义规则
#[tauri::command]
pub fn save_custom_rule(
    state: State<'_, AppState>,
    kind: String,
    name: String,
    pattern: String,
    id: Option<String>,
) -> Result<RuleRecord, AppError> {
    save_custom_rule_inner(&state.db, &kind, &name, &pattern, id.as_deref())
}

/// 删除自定义规则（内置规则返回保护错误）
#[tauri::command]
pub fn delete_custom_rule(state: State<'_, AppState>, id: String) -> Result<(), AppError> {
    state.db.delete_custom_rule(&id)
}

/// 在系统文件资源管理器中打开本地数据目录
#[tauri::command]
pub fn open_data_dir(state: State<'_, AppState>) -> Result<(), AppError> {
    std::process::Command::new("explorer")
        .arg(&state.paths.root_dir)
        .spawn()
        .map_err(|err| AppError::Clipboard(format!("打开数据目录失败: {err}")))?;
    Ok(())
}

/// 清空全部剪贴板数据（暂存区 + Pin 区 + 内存敏感明文 + 缓存文件），保留设置与规则
#[tauri::command]
pub fn clear_all_data(app: AppHandle, state: State<'_, AppState>) -> Result<usize, AppError> {
    state.undo_manager.finalize_now();
    state.memory_secrets.clear_all();
    let removed = state.db.clear_all_clip_data()?;
    crate::tray::sync_tray_queue_state(&app, state.queue_mode_enabled.load(Ordering::SeqCst));
    let _ = app.emit("clipboard-updated", ());
    tracing::info!(removed, "用户已确认清空全部剪贴板数据");
    Ok(removed)
}

/// 手动触发一次过期未 Pin 图片与无主缓存文件清理
#[tauri::command]
pub fn run_cache_cleanup(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<StartupCleanupReport, AppError> {
    let report = state.db.run_startup_cleanup(&state.paths, now_epoch_ms())?;
    if report.removed_expired_images > 0 || report.demoted_expired_pins > 0 {
        crate::tray::sync_tray_queue_state(&app, state.queue_mode_enabled.load(Ordering::SeqCst));
        let _ = app.emit("clipboard-updated", ());
    }
    tracing::info!(
        expired_images = report.removed_expired_images,
        orphans = report.removed_orphan_files,
        expired_pins = report.demoted_expired_pins,
        "已手动执行缓存清理"
    );
    Ok(report)
}

/// RAII 守卫：打开导入/导出系统对话框时抑制主面板失焦隐藏
struct DialogSuspendGuard<'a> {
    state: &'a AppState,
    previous: bool,
}

impl<'a> DialogSuspendGuard<'a> {
    fn enter(state: &'a AppState) -> Self {
        let previous = state.auto_hide_suspended.swap(true, Ordering::SeqCst);
        Self { state, previous }
    }
}

impl Drop for DialogSuspendGuard<'_> {
    fn drop(&mut self) {
        self.state
            .auto_hide_suspended
            .store(self.previous, Ordering::SeqCst);
    }
}

/// 读取当前开机自启动状态
#[tauri::command]
pub fn get_autostart_enabled(app: AppHandle) -> Result<bool, AppError> {
    app.autolaunch()
        .is_enabled()
        .map_err(|err| AppError::Clipboard(format!("读取开机自启动状态失败: {err}")))
}

/// 开启或关闭开机自启动（默认关闭，开启后仅驻留托盘）
#[tauri::command]
pub fn set_autostart_enabled(app: AppHandle, enabled: bool) -> Result<bool, AppError> {
    let manager = app.autolaunch();
    if enabled {
        manager
            .enable()
            .map_err(|err| AppError::Clipboard(format!("开启开机自启动失败: {err}")))?;
    } else {
        manager
            .disable()
            .map_err(|err| AppError::Clipboard(format!("关闭开机自启动失败: {err}")))?;
    }
    manager
        .is_enabled()
        .map_err(|err| AppError::Clipboard(format!("校验开机自启动状态失败: {err}")))
}

/// Pin 区导出 JSON 中的单条记录（敏感条目仅含脱敏文本，绝不含敏感原文）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinExportItem {
    pub content_type: ContentType,
    pub feature_tags: Vec<String>,
    pub preview_text: Option<String>,
    pub text: String,
    pub source_app: Option<String>,
    pub has_sensitive: bool,
    pub sensitive_tags: Vec<String>,
    pub pin_expires_at: Option<i64>,
    pub created_at: i64,
}

/// Pin 区导出 JSON 文件包
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinExportBundle {
    pub schema_version: u32,
    pub exported_at_ms: i64,
    pub app_version: String,
    pub items: Vec<PinExportItem>,
}

/// Pin 区导出前摘要（用于在存在敏感条目时向用户发起二次确认）
#[derive(Debug, Clone, Serialize)]
pub struct PinExportSummary {
    pub total_pins: usize,
    pub text_pins: usize,
    pub sensitive_pins: usize,
    pub skipped_image_pins: usize,
}

/// Pin 区导出结果
#[derive(Debug, Clone, Serialize)]
pub struct PinExportOutcome {
    pub exported: usize,
    pub skipped_sensitive: usize,
    pub skipped_images: usize,
    pub cancelled: bool,
    pub path: Option<String>,
    pub message: String,
}

/// Pin 区导入结果
#[derive(Debug, Clone, Serialize)]
pub struct PinImportOutcome {
    pub imported: usize,
    pub skipped_duplicates: usize,
    pub skipped_limit: usize,
    pub cancelled: bool,
    pub message: String,
}

/// 构造 Pin 区导出数据包（纯函数便于单元测试；敏感条目始终强制脱敏）
pub fn build_pin_export_bundle(
    db: &Database,
    memory_secrets: &MemorySecretStore,
    include_sensitive_redacted: bool,
) -> Result<(PinExportBundle, usize, usize), AppError> {
    let pinned_items = db.list_items(Some(Zone::Pinned), None)?;
    let redact_rules = db.list_enabled_redact_rules().unwrap_or_default();

    let mut export_items = Vec::new();
    let mut skipped_sensitive = 0usize;
    let mut skipped_images = 0usize;

    for item in pinned_items {
        if item.content_type == ContentType::Image {
            skipped_images += 1;
            continue;
        }

        let resolved_text = if item.content_type == ContentType::Files {
            let payloads = db.get_item_payloads(&item.id)?;
            payloads
                .into_iter()
                .find(|p| p.format == PayloadFormat::Files)
                .and_then(|p| p.file_path)
                .and_then(|raw_json| serde_json::from_str::<Vec<String>>(&raw_json).ok())
                .map(|files| files.join("\n"))
                .unwrap_or_default()
        } else if item.has_sensitive {
            if !include_sensitive_redacted {
                skipped_sensitive += 1;
                continue;
            }
            // 敏感条目仅允许以脱敏形式导出，绝不写入原文
            match resolve_payload_text(db, memory_secrets, &item.id, PayloadFormat::Text)? {
                Some(plain) => inspect_and_redact(&plain, &redact_rules).redacted_text,
                None => item.preview_text.clone().unwrap_or_default(),
            }
        } else {
            resolve_payload_text(db, memory_secrets, &item.id, PayloadFormat::Text)?
                .map(|z| z.to_string())
                .or_else(|| item.preview_text.clone())
                .unwrap_or_default()
        };

        if resolved_text.is_empty() {
            continue;
        }

        export_items.push(PinExportItem {
            content_type: item.content_type,
            feature_tags: item.feature_tags,
            preview_text: item.preview_text,
            text: resolved_text,
            source_app: item.source_app,
            has_sensitive: item.has_sensitive,
            sensitive_tags: item.sensitive_tags,
            pin_expires_at: item.pin_expires_at,
            created_at: item.created_at,
        });
    }

    let bundle = PinExportBundle {
        schema_version: 1,
        exported_at_ms: now_epoch_ms(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        items: export_items,
    };
    Ok((bundle, skipped_sensitive, skipped_images))
}

/// 将 Pin 区导出包导入数据库（自动去重、遵守上限，敏感内容导入时直接 DPAPI 加密落盘）
pub fn import_pin_bundle_into_db(
    db: &Database,
    bundle: &PinExportBundle,
) -> Result<(usize, usize, usize), AppError> {
    if bundle.schema_version != 1 {
        return Err(AppError::InvalidArgument(format!(
            "不支持的导出文件版本: {}",
            bundle.schema_version
        )));
    }

    let redact_rules = db.list_enabled_redact_rules().unwrap_or_default();
    let mut imported = 0usize;
    let mut skipped_duplicates = 0usize;
    let mut skipped_limit = 0usize;

    for entry in &bundle.items {
        if entry.text.trim().is_empty() {
            continue;
        }
        let classification = classify_text(&entry.text, entry.source_app.as_deref());
        let redaction = inspect_and_redact(&entry.text, &redact_rules);
        let is_sensitive = entry.has_sensitive || redaction.has_sensitive;
        let content_hash = compute_content_hash(entry.text.as_bytes());
        let mut feature_tags = if entry.feature_tags.is_empty() {
            classification.feature_tags
        } else {
            entry.feature_tags.clone()
        };
        if is_sensitive && !feature_tags.iter().any(|t| t == "sensitive") {
            feature_tags.push("sensitive".to_string());
        }

        let (storage_mode, data_text, preview_text, sensitive_tags) = if is_sensitive {
            let cipher = dpapi::protect_to_base64(&Zeroizing::new(entry.text.clone()))?;
            let masked = if redaction.has_sensitive {
                crate::clipboard::reader::build_preview_text(&redaction.redacted_text)
            } else {
                entry
                    .preview_text
                    .clone()
                    .unwrap_or_else(|| crate::clipboard::reader::build_preview_text(&entry.text))
            };
            let tags = if redaction.matched_tags.is_empty() {
                entry.sensitive_tags.clone()
            } else {
                redaction.matched_tags
            };
            (StorageMode::Dpapi, Some(cipher), Some(masked), tags)
        } else {
            let preview = entry
                .preview_text
                .clone()
                .unwrap_or_else(|| crate::clipboard::reader::build_preview_text(&entry.text));
            (
                StorageMode::Plain,
                Some(entry.text.clone()),
                Some(preview),
                Vec::new(),
            )
        };

        let content_type = if entry.content_type == ContentType::Image {
            classification.primary_type
        } else {
            entry.content_type
        };

        let input = NewClipItemInput {
            content_type,
            feature_tags,
            preview_text,
            content_hash,
            source_app: entry
                .source_app
                .clone()
                .or_else(|| Some("ShelfClip".to_string())),
            source_title: None,
            has_sensitive: is_sensitive,
            sensitive_tags,
            storage_mode,
            created_at: if entry.created_at > 0 {
                entry.created_at
            } else {
                now_epoch_ms()
            },
            payloads: vec![NewClipPayloadInput {
                format: PayloadFormat::Text,
                data_text,
                file_path: None,
                thumb_path: None,
                byte_size: Some(entry.text.len() as i64),
                width: None,
                height: None,
            }],
        };

        let insert_res = db.insert_or_bump_clip(input)?;
        if insert_res.deduplicated {
            skipped_duplicates += 1;
            continue;
        }
        match db.set_item_pinned(&insert_res.item_id, true, entry.pin_expires_at) {
            Ok(_) => imported += 1,
            Err(AppError::PinLimitReached(_)) => {
                let _ = db.delete_items(&[insert_res.item_id]);
                skipped_limit += 1;
                break;
            }
            Err(err) => return Err(err),
        }
    }

    Ok((imported, skipped_duplicates, skipped_limit))
}

/// 导出前统计 Pin 区条目与敏感条目数量
#[tauri::command]
pub fn inspect_pin_export_summary(state: State<'_, AppState>) -> Result<PinExportSummary, AppError> {
    let pinned = state.db.list_items(Some(Zone::Pinned), None)?;
    let total_pins = pinned.len();
    let skipped_image_pins = pinned
        .iter()
        .filter(|i| i.content_type == ContentType::Image)
        .count();
    let sensitive_pins = pinned
        .iter()
        .filter(|i| i.content_type != ContentType::Image && i.has_sensitive)
        .count();
    let text_pins = total_pins.saturating_sub(skipped_image_pins);
    Ok(PinExportSummary {
        total_pins,
        text_pins,
        sensitive_pins,
        skipped_image_pins,
    })
}

/// 导出 Pin 区为 JSON 文件（敏感条目强制脱敏导出或按用户选择跳过）
#[tauri::command]
pub async fn export_pin_items(
    app: AppHandle,
    include_sensitive_redacted: bool,
) -> Result<PinExportOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (bundle, skipped_sensitive, skipped_images) =
            build_pin_export_bundle(&state.db, &state.memory_secrets, include_sensitive_redacted)?;

        let selected_path = {
            let _suspend = DialogSuspendGuard::enter(&state);
            app.dialog()
                .file()
                .set_file_name("shelfclip-pins.json")
                .add_filter("JSON 文件", &["json"])
                .blocking_save_file()
        };

        let Some(file_path) = selected_path else {
            return Ok(PinExportOutcome {
                exported: 0,
                skipped_sensitive,
                skipped_images,
                cancelled: true,
                path: None,
                message: "已取消导出".to_string(),
            });
        };

        let dst_path = file_path
            .into_path()
            .map_err(|err| AppError::Clipboard(format!("解析导出路径失败: {err}")))?;
        let json = serde_json::to_string_pretty(&bundle)
            .map_err(|err| AppError::InvalidArgument(format!("序列化导出数据失败: {err}")))?;
        std::fs::write(&dst_path, json.as_bytes())?;

        let exported = bundle.items.len();
        tracing::info!(exported, skipped_sensitive, skipped_images, "已导出 Pin 区 JSON");
        Ok(PinExportOutcome {
            exported,
            skipped_sensitive,
            skipped_images,
            cancelled: false,
            path: Some(dst_path.to_string_lossy().to_string()),
            message: format!("已导出 {exported} 条 Pin 记录"),
        })
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("导出任务执行异常: {err}")))?
}

/// 从 JSON 文件导入 Pin 区记录
#[tauri::command]
pub async fn import_pin_items(app: AppHandle) -> Result<PinImportOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();

        let selected_path = {
            let _suspend = DialogSuspendGuard::enter(&state);
            app.dialog()
                .file()
                .add_filter("JSON 文件", &["json"])
                .blocking_pick_file()
        };

        let Some(file_path) = selected_path else {
            return Ok(PinImportOutcome {
                imported: 0,
                skipped_duplicates: 0,
                skipped_limit: 0,
                cancelled: true,
                message: "已取消导入".to_string(),
            });
        };

        let src_path = file_path
            .into_path()
            .map_err(|err| AppError::Clipboard(format!("解析导入路径失败: {err}")))?;
        let raw_json = std::fs::read_to_string(&src_path)?;
        let bundle: PinExportBundle = serde_json::from_str(&raw_json)
            .map_err(|err| AppError::InvalidArgument(format!("JSON 格式无效: {err}")))?;

        let (imported, skipped_duplicates, skipped_limit) =
            import_pin_bundle_into_db(&state.db, &bundle)?;
        if imported > 0 {
            let _ = app.emit("clipboard-updated", ());
        }
        tracing::info!(imported, skipped_duplicates, skipped_limit, "已导入 Pin 区 JSON");
        Ok(PinImportOutcome {
            imported,
            skipped_duplicates,
            skipped_limit,
            cancelled: false,
            message: format!(
                "已导入 {imported} 条（跳过重复 {skipped_duplicates}，超上限 {skipped_limit}）"
            ),
        })
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("导入任务执行异常: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_settings_defaults_validation_and_persistence() {
        let db = Database::open_in_memory().expect("建库");
        let defaults = read_app_settings(&db);
        assert_eq!(defaults.queue_limit, 30);
        assert_eq!(defaults.pin_limit, 200);
        assert_eq!(defaults.popup_position_mode, "cursor");
        assert_eq!(defaults.sensitive_storage_policy, "memory");

        let mut modified = defaults;
        modified.queue_limit = 999; // 应钳位至 100
        modified.pin_limit = 2; // 应钳位至 20
        modified.paste_delay_ms = 5000; // 应钳位至 1000
        modified.popup_position_mode = "invalid_mode".to_string(); // 应回退 cursor
        modified.queue_order = "LIFO".to_string();
        modified.theme = "light".to_string();
        modified.sensitive_storage_policy = "skip".to_string();
        modified
            .app_paste_shortcuts
            .insert("WindowsTerminal.exe".to_string(), "shift_insert".to_string());

        let saved = write_app_settings(&db, &modified).expect("保存设置");
        assert_eq!(saved.queue_limit, 100);
        assert_eq!(saved.pin_limit, 20);
        assert_eq!(saved.paste_delay_ms, 1000);
        assert_eq!(saved.popup_position_mode, "cursor");
        assert_eq!(saved.queue_order, "lifo");
        assert_eq!(saved.theme, "light");
        assert_eq!(saved.sensitive_storage_policy, "skip");
        assert_eq!(
            saved
                .app_paste_shortcuts
                .get("WindowsTerminal.exe")
                .map(String::as_str),
            Some("shift_insert")
        );

        let reloaded = read_app_settings(&db);
        assert_eq!(reloaded, saved);
    }

    #[test]
    fn test_custom_rule_validation_and_builtin_protection() {
        let db = Database::open_in_memory().expect("建库");

        // 非法正则应被拒绝
        let bad_regex = save_custom_rule_inner(&db, "redact", "坏规则", "[unclosed", None);
        assert!(matches!(bad_regex, Err(AppError::InvalidArgument(_))));

        // 合法自定义脱敏规则可保存、切换启停并删除
        let created = save_custom_rule_inner(&db, "redact", "工单号", r"TK-\d{6}", None)
            .expect("保存自定义规则");
        assert!(!created.builtin);
        db.set_rule_enabled(&created.id, false).expect("禁用");
        db.delete_custom_rule(&created.id).expect("删除");

        // 内置规则禁止通过 upsert 覆盖或删除
        let overwrite_err =
            save_custom_rule_inner(&db, "blacklist_process", "覆盖", "fake.exe", Some("bl_keepass"));
        assert!(matches!(overwrite_err, Err(AppError::RuleProtected(_))));
        assert!(matches!(
            db.delete_custom_rule("bl_keepass"),
            Err(AppError::RuleProtected(_))
        ));
    }

    #[test]
    fn test_pin_export_redacts_sensitive_and_respects_skip_flag() {
        let db = Database::open_in_memory().expect("建库");
        let memory = MemorySecretStore::new();

        // 插入 1 条普通 Pin + 1 条 DPAPI 加密敏感 Pin
        let normal = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: Vec::new(),
                preview_text: Some("normal pin".to_string()),
                content_hash: compute_content_hash(b"normal pin"),
                source_app: Some("notepad.exe".to_string()),
                source_title: None,
                has_sensitive: false,
                sensitive_tags: Vec::new(),
                storage_mode: StorageMode::Plain,
                created_at: 100,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: Some("normal pin".to_string()),
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(10),
                    width: None,
                    height: None,
                }],
            })
            .expect("插普通");
        let _ = db.set_item_pinned(&normal.item_id, true, None).expect("Pin 普通");

        let raw_secret = "token=sk-1234567890abcdefghijklmnop";
        let cipher = dpapi::protect_to_base64(&Zeroizing::new(raw_secret.to_string()))
            .expect("DPAPI 加密");
        let secret = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: vec!["sensitive".to_string()],
                preview_text: Some("token=sk-****".to_string()),
                content_hash: compute_content_hash(raw_secret.as_bytes()),
                source_app: Some("Code.exe".to_string()),
                source_title: None,
                has_sensitive: true,
                sensitive_tags: vec!["cloud_key".to_string()],
                storage_mode: StorageMode::Dpapi,
                created_at: 200,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: Some(cipher),
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(raw_secret.len() as i64),
                    width: None,
                    height: None,
                }],
            })
            .expect("插敏感");
        let _ = db.set_item_pinned(&secret.item_id, true, None).expect("Pin 敏感");

        // 跳过敏感项导出
        let (skip_bundle, skipped_sensitive, _) =
            build_pin_export_bundle(&db, &memory, false).expect("跳过敏感导出");
        assert_eq!(skip_bundle.items.len(), 1);
        assert_eq!(skipped_sensitive, 1);

        // 脱敏导出敏感项：绝不包含明文
        let (redacted_bundle, skipped_sensitive_2, _) =
            build_pin_export_bundle(&db, &memory, true).expect("脱敏导出");
        assert_eq!(redacted_bundle.items.len(), 2);
        assert_eq!(skipped_sensitive_2, 0);
        let serialized = serde_json::to_string(&redacted_bundle).expect("序列化");
        assert!(!serialized.contains("1234567890abcdefghijklmnop"));
        assert!(serialized.contains("normal pin"));
    }

    #[test]
    fn test_pin_import_roundtrip_and_dedup() {
        let src_db = Database::open_in_memory().expect("建源库");
        let memory = MemorySecretStore::new();
        let entry = src_db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Url,
                feature_tags: vec!["has_url".to_string()],
                preview_text: Some("https://example.com".to_string()),
                content_hash: compute_content_hash(b"https://example.com"),
                source_app: Some("chrome.exe".to_string()),
                source_title: None,
                has_sensitive: false,
                sensitive_tags: Vec::new(),
                storage_mode: StorageMode::Plain,
                created_at: 500,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: Some("https://example.com".to_string()),
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(19),
                    width: None,
                    height: None,
                }],
            })
            .expect("插入");
        let _ = src_db.set_item_pinned(&entry.item_id, true, None).expect("Pin");

        let (bundle, _, _) = build_pin_export_bundle(&src_db, &memory, true).expect("导出");

        let dst_db = Database::open_in_memory().expect("建目标库");
        let (imported, dupes, limit) =
            import_pin_bundle_into_db(&dst_db, &bundle).expect("首次导入");
        assert_eq!((imported, dupes, limit), (1, 0, 0));
        assert_eq!(dst_db.count_zones().expect("统计"), (0, 1));

        // 重复导入应自动跳过
        let (imported_2, dupes_2, _) =
            import_pin_bundle_into_db(&dst_db, &bundle).expect("二次导入");
        assert_eq!((imported_2, dupes_2), (0, 1));
    }
}
