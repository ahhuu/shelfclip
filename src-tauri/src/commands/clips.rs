//! 剪贴板条目 CRUD、敏感存储策略切换与采集暂停控制 IPC 命令（敏感原文永不返回前端）

use crate::clipboard::pause::PauseStatus;
use crate::clipboard::writer::{write_clip_item_to_clipboard, CopyMode};
use crate::db::models::{now_epoch_ms, ClipItem, ContentType, PayloadFormat, StorageMode, Zone};
use crate::error::AppError;
use crate::pipeline::redact::inspect_and_redact;
use crate::pipeline::resolve_payload_text;
use crate::platform::dpapi;
use crate::platform::os_compat::apply_window_backdrop;
use crate::platform::paste::{
    execute_queue_paste, execute_seamless_paste, PasteOutcome, QueuePasteOutcome,
};
use crate::state::AppState;
use serde::Serialize;
use std::collections::HashMap;
use tauri::{AppHandle, Emitter, LogicalSize, Manager, Size, State, WebviewUrl, WebviewWindowBuilder};

/// 软删除/清空结果（返回可撤销批次 ID，无删除内容时 undo_id 为 None）
#[derive(Debug, Clone, Serialize)]
pub struct DeleteOutcome {
    pub deleted_count: usize,
    pub undo_id: Option<u64>,
}

/// 列出指定分区或全部条目的脱敏元数据（支持关键词过滤，不匹配敏感原文）
#[tauri::command]
pub fn list_clip_items(
    state: State<'_, AppState>,
    zone: Option<Zone>,
    search: Option<String>,
) -> Result<Vec<ClipItem>, AppError> {
    state.db.list_items(zone, search.as_deref())
}

/// 批量软删除条目（暂存进 5 秒撤销缓冲区，超时后再清理缓存文件与内存秘密）
#[tauri::command]
pub fn delete_clip_items(
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<DeleteOutcome, AppError> {
    if ids.is_empty() {
        return Ok(DeleteOutcome {
            deleted_count: 0,
            undo_id: None,
        });
    }
    let (snapshots, cache_paths) = state.db.delete_items_returning_snapshots(&ids)?;
    if snapshots.is_empty() {
        return Ok(DeleteOutcome {
            deleted_count: 0,
            undo_id: None,
        });
    }
    let deleted_count = snapshots.len();
    let mut removed_secrets = HashMap::new();
    for snap in &snapshots {
        if let Some(secret_map) = state.memory_secrets.take_item_payloads(&snap.item.id) {
            removed_secrets.insert(snap.item.id.clone(), secret_map);
        }
    }
    let undo_id = state
        .undo_manager
        .stage_deleted(snapshots, removed_secrets, cache_paths);
    Ok(DeleteOutcome {
        deleted_count,
        undo_id: Some(undo_id),
    })
}

/// 软清空暂存区（Pin 区不受影响），支持 5 秒内一键撤销恢复
#[tauri::command]
pub fn clear_queue_items(state: State<'_, AppState>) -> Result<DeleteOutcome, AppError> {
    let (snapshots, cache_paths) = state.db.clear_queue_returning_snapshots()?;
    if snapshots.is_empty() {
        return Ok(DeleteOutcome {
            deleted_count: 0,
            undo_id: None,
        });
    }
    let deleted_count = snapshots.len();
    let mut removed_secrets = HashMap::new();
    for snap in &snapshots {
        if let Some(secret_map) = state.memory_secrets.take_item_payloads(&snap.item.id) {
            removed_secrets.insert(snap.item.id.clone(), secret_map);
        }
    }
    let undo_id = state
        .undo_manager
        .stage_deleted(snapshots, removed_secrets, cache_paths);
    Ok(DeleteOutcome {
        deleted_count,
        undo_id: Some(undo_id),
    })
}

/// 撤销最近一次软删除或清空操作（同时恢复数据库快照与仅内存敏感明文）
#[tauri::command]
pub fn undo_last_delete(
    app: AppHandle,
    state: State<'_, AppState>,
    undo_id: Option<u64>,
) -> Result<usize, AppError> {
    let Some(batch) = state.undo_manager.take_for_restore(undo_id) else {
        return Ok(0);
    };
    let restored = state.db.restore_deleted_snapshots(&batch.snapshots)?;
    for (item_id, secret_map) in batch.memory_secrets {
        state.memory_secrets.put_item_payloads(&item_id, secret_map);
    }
    if restored > 0 {
        tracing::info!(undo_id = batch.undo_id, restored, "已撤销删除并恢复条目");
        let _ = app.emit("clipboard-updated", ());
    }
    Ok(restored)
}

/// 切换条目 Pin 状态（敏感条目自动执行 Memory <-> DPAPI 迁移）
#[tauri::command]
pub fn set_clip_item_pinned(
    state: State<'_, AppState>,
    item_id: String,
    pinned: bool,
    pin_expires_at: Option<i64>,
) -> Result<(), AppError> {
    let (storage_mode, has_sensitive, current_zone) = state.db.get_item_storage_mode(&item_id)?;

    if pinned && has_sensitive && current_zone != Zone::Pinned && storage_mode == StorageMode::Memory
    {
        // Pin 敏感条目：从内存取出明文 -> DPAPI 加密落盘
        let Some(secret_map) = state.memory_secrets.take_item_payloads(&item_id) else {
            return Err(AppError::Crypto("内存中未找到该敏感条目的原文".to_string()));
        };
        let mut updates = Vec::with_capacity(secret_map.len());
        for (format, plaintext) in &secret_map {
            let cipher = dpapi::protect_to_base64(plaintext)?;
            updates.push((*format, Some(cipher)));
        }
        // 先执行 DB Pin（若超上限失败，把内存明文还原回库避免丢失）
        if let Err(err) = state.db.set_item_pinned(&item_id, true, pin_expires_at) {
            state.memory_secrets.put_item_payloads(&item_id, secret_map);
            return Err(err);
        }
        if let Err(err) = state
            .db
            .update_item_storage_and_payloads(&item_id, StorageMode::Dpapi, &updates)
        {
            let _ = state.db.set_item_pinned(&item_id, false, None);
            state.memory_secrets.put_item_payloads(&item_id, secret_map);
            return Err(err);
        }
        return Ok(());
    }

    if !pinned && has_sensitive && current_zone == Zone::Pinned && storage_mode == StorageMode::Dpapi
    {
        // 取消 Pin 敏感条目：DPAPI 解密回内存并清空数据库密文
        let payloads = state.db.get_item_payloads(&item_id)?;
        let mut restored_map = HashMap::new();
        let mut clear_updates = Vec::new();
        for payload in payloads {
            if matches!(
                payload.format,
                PayloadFormat::Text | PayloadFormat::Html | PayloadFormat::Rtf
            ) {
                if let Some(cipher_b64) = payload.data_text {
                    let plain = dpapi::unprotect_from_base64(&cipher_b64)?;
                    restored_map.insert(payload.format, plain);
                }
                clear_updates.push((payload.format, None));
            }
        }
        state.memory_secrets.put_item_payloads(&item_id, restored_map);
        state
            .db
            .update_item_storage_and_payloads(&item_id, StorageMode::Memory, &clear_updates)?;
        let evicted_ids = state.db.set_item_pinned(&item_id, false, None)?;
        state.memory_secrets.remove_ids(&evicted_ids);
        return Ok(());
    }

    let evicted_ids = state.db.set_item_pinned(&item_id, pinned, pin_expires_at)?;
    state.memory_secrets.remove_ids(&evicted_ids);
    Ok(())
}

/// 更新条目在分区内的拖拽显示顺序
#[tauri::command]
pub fn reorder_clip_item(
    state: State<'_, AppState>,
    item_id: String,
    new_position: f64,
) -> Result<(), AppError> {
    state.db.update_item_position(&item_id, new_position)
}

/// 将条目按指定模式安全写入剪贴板（带防回环标记，敏感原文仅在 Rust 侧处理）
#[tauri::command]
pub fn copy_clip_item(
    state: State<'_, AppState>,
    item_id: String,
    mode: CopyMode,
) -> Result<(), AppError> {
    write_clip_item_to_clipboard(
        &state.db,
        &state.memory_secrets,
        &item_id,
        mode,
        &state.last_self_seq,
    )
}

/// 无感粘贴条目到呼出前的外部目标窗口（在阻塞工作线程执行避免卡顿 UI）
#[tauri::command]
pub async fn paste_clip_item(
    app: AppHandle,
    item_id: String,
    mode: CopyMode,
) -> Result<PasteOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        execute_seamless_paste(&app, &state, &item_id, mode)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("粘贴任务执行异常: {err}")))?
}

/// 重置暂存区全部已消费标记并同步托盘剩余计数
#[tauri::command]
pub fn reset_queue_consumed(app: AppHandle, state: State<'_, AppState>) -> Result<usize, AppError> {
    let reset_count = state.db.reset_queue_consumed()?;
    crate::tray::sync_tray_queue_state(&app, state.queue_mode_enabled.load(std::sync::atomic::Ordering::SeqCst));
    let _ = app.emit("clipboard-updated", ());
    Ok(reset_count)
}

/// 手动触发一次队列消费粘贴（供面板/测试入口调用，底层与 Alt+Shift+Q 共用）
#[tauri::command]
pub async fn trigger_queue_paste(app: AppHandle) -> Result<QueuePasteOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        execute_queue_paste(&app, &state)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("队列粘贴任务执行异常: {err}")))?
}

/// 读取当前剪贴板采集暂停状态
#[tauri::command]
pub fn get_capture_pause_status(state: State<'_, AppState>) -> PauseStatus {
    state.pause_controller.status(now_epoch_ms())
}

/// 切换剪贴板采集暂停/恢复状态（支持定时自动恢复并持久化状态）
#[tauri::command]
pub fn set_capture_paused(
    app: AppHandle,
    state: State<'_, AppState>,
    paused: bool,
    duration_minutes: Option<u64>,
) -> Result<PauseStatus, AppError> {
    let status = if paused {
        state
            .pause_controller
            .pause(duration_minutes, now_epoch_ms())
    } else {
        state.pause_controller.resume()
    };

    let _ = state
        .db
        .set_setting("capture_paused", if paused { "true" } else { "false" });
    crate::tray::sync_tray_pause_state(&app, status.paused);
    tracing::info!(
        paused = status.paused,
        timed = status.resume_at_ms.is_some(),
        "剪贴板采集暂停状态已更新"
    );
    let _ = app.emit("pause-status-changed", status);
    Ok(status)
}

/// 详情预览窗口返回载荷（敏感条目绝不暴露明文，仅返回脱敏后的完整可读文本）
#[derive(Debug, Clone, Serialize)]
pub struct ClipItemDetail {
    pub item: ClipItem,
    pub full_text: Option<String>,
    pub file_path: Option<String>,
    pub files_list: Vec<String>,
    pub char_count: usize,
    pub line_count: usize,
    pub truncated: bool,
    pub redacted: bool,
}

const MAX_DETAIL_PREVIEW_CHARS: usize = 262_144;

/// 估算单行视觉列宽（CJK 宽字符按 2 列计算）
fn display_width_cols(line: &str) -> usize {
    line.chars()
        .map(|ch| if ch.is_ascii() { 1 } else { 2 })
        .sum()
}

/// 根据详情内容与当前显示器工作区动态计算最合适的独立窗口逻辑宽高
pub fn compute_detail_window_size(
    detail: &ClipItemDetail,
    work_w: u32,
    work_h: u32,
) -> (f64, f64) {
    let max_w = ((work_w as f64) * 0.78).max(420.0);
    let max_h = ((work_h as f64) * 0.78).max(320.0);

    if detail.item.content_type == ContentType::Image {
        let img_w = detail.item.width.unwrap_or(640).max(1) as f64;
        let img_h = detail.item.height.unwrap_or(400).max(1) as f64;
        let chrome_h = 116.0;
        let pad_w = 40.0;
        let avail_w = (max_w - pad_w).max(360.0);
        let avail_h = (max_h - chrome_h).max(240.0);
        let scale = (avail_w / img_w).min(avail_h / img_h).min(1.0);
        let w = (img_w * scale + pad_w).clamp(460.0, max_w);
        let h = (img_h * scale + chrome_h).clamp(340.0, max_h);
        return (w.round(), h.round());
    }

    let text = detail.full_text.as_deref().unwrap_or("");
    let lines: Vec<&str> = if detail.item.content_type == ContentType::Files && !detail.files_list.is_empty() {
        detail.files_list.iter().map(String::as_str).collect()
    } else {
        text.lines().collect()
    };

    let max_cols = lines
        .iter()
        .take(200)
        .map(|l| display_width_cols(l))
        .max()
        .unwrap_or(36);
    let target_w = ((max_cols as f64) * 7.8 + 80.0)
        .clamp(460.0, 860.0_f64.min(max_w));

    let wrap_cols = ((target_w - 64.0) / 7.8).max(24.0) as usize;
    let estimated_visual_lines: usize = lines
        .iter()
        .take(400)
        .map(|l| {
            let cols = display_width_cols(l).max(1);
            cols.div_ceil(wrap_cols)
        })
        .sum::<usize>()
        .max(2);

    let line_height = if matches!(detail.item.content_type, ContentType::Code | ContentType::Log) {
        20.0
    } else {
        22.0
    };
    let chrome_h = if detail.redacted { 164.0 } else { 132.0 };
    let target_h = ((estimated_visual_lines as f64) * line_height + chrome_h)
        .clamp(260.0, 680.0_f64.min(max_h));

    (target_w.round(), target_h.round())
}

/// 组装详情数据（敏感条目强制脱敏后再返回前端）
fn build_clip_item_detail(state: &AppState, item_id: &str) -> Result<ClipItemDetail, AppError> {
    let item = state
        .db
        .get_clip_item_by_id(item_id)?
        .ok_or_else(|| AppError::NotFound(format!("未找到条目: {item_id}")))?;
    let payloads = state.db.get_item_payloads(item_id)?;
    let is_sensitive = item.has_sensitive || item.storage_mode != StorageMode::Plain;

    let mut file_path = None;
    let mut files_list = Vec::new();
    let mut full_text = None;
    let mut truncated = false;
    let mut redacted = false;

    match item.content_type {
        ContentType::Image => {
            file_path = payloads
                .iter()
                .find(|p| p.format == PayloadFormat::Image)
                .and_then(|p| p.file_path.clone());
        }
        ContentType::Files => {
            if let Some(raw_json) = payloads
                .iter()
                .find(|p| p.format == PayloadFormat::Files)
                .and_then(|p| p.file_path.as_deref())
            {
                if let Ok(parsed) = serde_json::from_str::<Vec<String>>(raw_json) {
                    files_list = parsed;
                }
            }
            full_text = Some(files_list.join("\n"));
        }
        _ => {
            let resolved = resolve_payload_text(
                &state.db,
                &state.memory_secrets,
                item_id,
                PayloadFormat::Text,
            )?;
            let text_content = if is_sensitive {
                redacted = true;
                match resolved {
                    Some(secret_raw) => {
                        let rules = state.db.list_enabled_redact_rules().unwrap_or_default();
                        inspect_and_redact(&secret_raw, &rules).redacted_text
                    }
                    None => item.preview_text.clone().unwrap_or_default(),
                }
            } else {
                resolved.map(|z| z.to_string()).unwrap_or_default()
            };

            let mut chars = text_content.chars();
            let collected: String = chars.by_ref().take(MAX_DETAIL_PREVIEW_CHARS).collect();
            truncated = chars.next().is_some();
            full_text = Some(collected);
        }
    }

    let char_count = full_text.as_deref().map(|s| s.chars().count()).unwrap_or(0);
    let line_count = if item.content_type == ContentType::Files {
        files_list.len()
    } else {
        full_text
            .as_deref()
            .map(|s| if s.is_empty() { 0 } else { s.lines().count() })
            .unwrap_or(0)
    };

    Ok(ClipItemDetail {
        item,
        full_text,
        file_path,
        files_list,
        char_count,
        line_count,
        truncated,
        redacted,
    })
}

/// 读取单条记录的完整详情（敏感条目仅返回脱敏文本）
#[tauri::command]
pub fn get_clip_item_detail(
    state: State<'_, AppState>,
    item_id: String,
) -> Result<ClipItemDetail, AppError> {
    build_clip_item_detail(&state, &item_id)
}

/// 在后台工作线程执行详情预览窗口创建或复用（严禁在同步命令/主 UI 线程直接调用 WebviewWindowBuilder::build，以免 WebView2 死锁）
pub fn open_clip_detail_window_blocking(
    app: &AppHandle,
    item_id: &str,
) -> Result<(), AppError> {
    let state = app.state::<AppState>();
    let detail = build_clip_item_detail(&state, item_id)?;

    // 基于当前显示器逻辑工作区尺寸计算自适应窗口大小
    let (work_w, work_h) = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let scale = m.scale_factor().max(1.0);
            let s = m.size();
            ((s.width as f64 / scale) as u32, (s.height as f64 / scale) as u32)
        })
        .unwrap_or((1920, 1080));
    let (target_w, target_h) = compute_detail_window_size(&detail, work_w, work_h);
    let visual = crate::commands::settings::read_glass_visual_config(&state.db);

    if let Some(existing) = app.get_webview_window("detail-preview") {
        let _ = existing.set_size(Size::Logical(LogicalSize::new(target_w, target_h)));
        apply_window_backdrop(&existing, &state.os_compat, &visual);
        let _ = existing.emit("detail-item-changed", item_id);
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = format!("index.html?window=detail&itemId={item_id}");
    let window = WebviewWindowBuilder::new(app, "detail-preview", WebviewUrl::App(url.into()))
        .title("ShelfClip — 详情预览")
        .inner_size(target_w, target_h)
        .min_inner_size(380.0, 240.0)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .resizable(true)
        .always_on_top(true)
        .center()
        .visible(false)
        .build()
        .map_err(|err| AppError::Clipboard(format!("创建详情预览窗口失败: {err}")))?;

    apply_window_backdrop(&window, &state.os_compat, &visual);
    let _ = window.show();
    let _ = window.set_focus();
    Ok(())
}

/// 打开或复用独立自适应大小的详情预览窗口（异步命令 + spawn_blocking 彻底避免主线程死锁）
#[tauri::command]
pub async fn open_clip_detail_window(
    app: AppHandle,
    item_id: String,
) -> Result<(), AppError> {
    tauri::async_runtime::spawn_blocking(move || open_clip_detail_window_blocking(&app, &item_id))
        .await
        .map_err(|err| AppError::Clipboard(format!("打开详情窗口任务异常: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dummy_detail(content_type: ContentType, text: Option<&str>, w: Option<i64>, h: Option<i64>) -> ClipItemDetail {
        ClipItemDetail {
            item: ClipItem {
                id: "test-1".to_string(),
                zone: Zone::Queue,
                content_type,
                feature_tags: vec![],
                preview_text: None,
                content_hash: "h".to_string(),
                source_app: Some("Code.exe".to_string()),
                source_title: None,
                has_sensitive: false,
                sensitive_tags: vec![],
                storage_mode: StorageMode::Plain,
                position: 0.0,
                consumed_at: None,
                pin_expires_at: None,
                last_used_at: None,
                use_count: 0,
                created_at: 0,
                thumb_path: None,
                width: w,
                height: h,
            },
            full_text: text.map(str::to_string),
            file_path: None,
            files_list: vec![],
            char_count: text.map(|s| s.len()).unwrap_or(0),
            line_count: text.map(|s| s.lines().count()).unwrap_or(0),
            truncated: false,
            redacted: false,
        }
    }

    #[test]
    fn test_compute_detail_window_size_adapts_content() {
        let short = make_dummy_detail(ContentType::Text, Some("你好，世界"), None, None);
        let (sw, sh) = compute_detail_window_size(&short, 1920, 1080);
        assert!(sw >= 460.0 && sh <= 320.0);

        let long_code = (0..60)
            .map(|i| format!("let example_variable_{i} = some_very_long_function_call({i}, \"value\");"))
            .collect::<Vec<_>>()
            .join("\n");
        let code = make_dummy_detail(ContentType::Code, Some(&long_code), None, None);
        let (cw, ch) = compute_detail_window_size(&code, 1920, 1080);
        assert!(cw > sw && ch > sh);
        assert!(cw <= 860.0 && ch <= 680.0);

        let img = make_dummy_detail(ContentType::Image, None, Some(1920), Some(1080));
        let (iw, ih) = compute_detail_window_size(&img, 1280, 720);
        assert!(iw <= 1280.0 * 0.79 && ih <= 720.0 * 0.79);
    }
}
