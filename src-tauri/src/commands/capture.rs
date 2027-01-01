//! 截图抓拍 IPC 命令封装（WGC 窗口/全屏静默抓拍在后台线程执行）

use crate::clipboard::image_store::{
    decode_png_bytes_checked, persist_rgba_image, DEFAULT_MAX_IMAGE_PIXELS,
};
use crate::clipboard::writer::write_raw_png_to_clipboard;
use crate::db::models::{
    now_epoch_ms, ContentType, NewClipItemInput, NewClipPayloadInput, PayloadFormat, StorageMode,
};
use crate::error::AppError;
use crate::platform::capture::{
    execute_monitor_capture, execute_window_capture, CaptureOutcome,
};
use crate::platform::ocr::{
    execute_image_ocr, list_available_ocr_languages, open_windows_language_settings,
    recognize_png_layout, OcrLanguageInfo, OcrLayoutOutcome, OcrOutcome,
};
use crate::platform::pin_image::{
    close_all_pin_windows, spawn_pin_image_window, PinOverlayOutcome,
};
use crate::platform::region_overlay::{
    cancel_region_capture_blocking, commit_region_capture_blocking, decode_png_data_url_or_base64,
    get_active_region_session, RegionSessionInfo,
};
use crate::state::AppState;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

/// 静默抓拍当前前台窗口（不抢占焦点）
#[tauri::command]
pub async fn capture_foreground_window(app: AppHandle) -> Result<CaptureOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        execute_window_capture(&app, &state)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("窗口抓拍任务异常: {err}")))?
}

/// 静默抓拍当前前台窗口所在显示器全屏
#[tauri::command]
pub async fn capture_current_monitor(app: AppHandle) -> Result<CaptureOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        execute_monitor_capture(&app, &state)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("全屏抓拍任务异常: {err}")))?
}

/// 启动区域截图覆盖层（全屏应用自动降级为窗口静默抓拍）
#[tauri::command]
pub async fn capture_region(app: AppHandle) -> Result<CaptureOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        crate::platform::region_overlay::execute_region_capture(&app, &state)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("区域截图任务异常: {err}")))?
}

/// 将指定图片条目作为独立无边框置顶贴图小窗显示
#[tauri::command]
pub async fn pin_image_overlay(
    app: AppHandle,
    item_id: String,
) -> Result<PinOverlayOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (content_type, _, _, _) = state.db.get_item_meta(&item_id)?;
        if content_type != ContentType::Image {
            return Err(AppError::InvalidArgument("仅支持对图片条目贴图置顶".to_string()));
        }
        let payloads = state.db.get_item_payloads(&item_id)?;
        let file_path = payloads
            .into_iter()
            .find(|p| p.format == PayloadFormat::Image)
            .and_then(|p| p.file_path)
            .ok_or_else(|| AppError::NotFound("图片路径缺失".to_string()))?;
        spawn_pin_image_window(&file_path)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("打开贴图小窗异常: {err}")))?
}

/// 关闭全部已打开的贴图置顶小窗
#[tauri::command]
pub fn close_all_pin_overlays() -> usize {
    close_all_pin_windows()
}

/// 对指定图片条目执行按需 Windows.Media.Ocr 文字提取并存为新卡片
#[tauri::command]
pub async fn ocr_image_item(
    app: AppHandle,
    item_id: String,
    language_tag: Option<String>,
) -> Result<OcrOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        execute_image_ocr(&app, &state, &item_id, language_tag.as_deref())
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("OCR 任务异常: {err}")))?
}

/// 识别指定图片条目的词级 OCR 布局（专供详情窗口图上划词与对照栏，不生成新卡片）
#[tauri::command]
pub async fn ocr_image_layout(
    app: AppHandle,
    item_id: String,
    language_tag: Option<String>,
) -> Result<OcrLayoutOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (content_type, _, _, _) = state.db.get_item_meta(&item_id)?;
        if content_type != ContentType::Image {
            return Err(AppError::InvalidArgument(
                "仅支持对图片条目执行 OCR 布局识别".to_string(),
            ));
        }
        let payloads = state.db.get_item_payloads(&item_id)?;
        let image_path = payloads
            .into_iter()
            .find(|p| p.format == PayloadFormat::Image)
            .and_then(|p| p.file_path)
            .ok_or_else(|| AppError::NotFound("图片路径缺失".to_string()))?;
        recognize_png_layout(&image_path, language_tag.as_deref())
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("OCR 布局识别任务异常: {err}")))?
}

/// 枚举当前系统已安装的 Windows OCR 语言包
#[tauri::command]
pub fn list_ocr_languages() -> Vec<OcrLanguageInfo> {
    list_available_ocr_languages()
}

/// 预览大图裁剪/标注后的保存返回结果
#[derive(Debug, Clone, Serialize)]
pub struct EditedImageOutcome {
    pub ok: bool,
    pub item_id: Option<String>,
    pub width: u32,
    pub height: u32,
    pub message: String,
}

/// 读取当前活动区域截图覆盖层会话信息
#[tauri::command]
pub fn get_region_capture_session() -> Option<RegionSessionInfo> {
    get_active_region_session()
}

/// 提交区域截图编辑结果（finish=入架并复制，pin_float=入架并贴图，save_as=另存为并入架）
#[tauri::command]
pub async fn commit_region_capture(
    app: AppHandle,
    session_id: String,
    png_base64: String,
    action: String,
) -> Result<CaptureOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        commit_region_capture_blocking(&app, &state, &session_id, &png_base64, &action)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("提交区域截图异常: {err}")))?
}

/// 取消当前区域截图会话并销毁覆盖层
#[tauri::command]
pub fn cancel_region_capture(app: AppHandle, session_id: Option<String>) {
    cancel_region_capture_blocking(&app, session_id.as_deref());
}

/// 保存预览大图编辑后的 PNG（new_card=存为新卡片，overwrite=覆盖原图，copy_only=仅复制到剪贴板）
#[tauri::command]
pub async fn save_edited_image(
    app: AppHandle,
    item_id: String,
    png_base64: String,
    mode: String,
) -> Result<EditedImageOutcome, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let png_bytes = decode_png_data_url_or_base64(&png_base64)?;
        let max_pixels = state
            .db
            .get_usize_setting("max_image_pixels", DEFAULT_MAX_IMAGE_PIXELS as usize)
            as u64;
        let (width, height, rgba) = decode_png_bytes_checked(&png_bytes, max_pixels)?;

        match mode.as_str() {
            "copy_only" => {
                let (w, h) = write_raw_png_to_clipboard(&png_bytes, &state.last_self_seq)?;
                Ok(EditedImageOutcome {
                    ok: true,
                    item_id: Some(item_id),
                    width: w,
                    height: h,
                    message: "已复制编辑后的图片到剪贴板".to_string(),
                })
            }
            "overwrite" => {
                let persisted = persist_rgba_image(width, height, rgba, &state.paths)?;
                let preview = format!("编辑图片 {width}×{height}");
                state.db.replace_image_item_payload(
                    &item_id,
                    &persisted,
                    &preview,
                    now_epoch_ms(),
                )?;
                let _ = app.emit("clipboard-updated", ());
                tracing::info!(item_id = %item_id, width, height, "已覆盖保存编辑后的图片");
                Ok(EditedImageOutcome {
                    ok: true,
                    item_id: Some(item_id),
                    width,
                    height,
                    message: "已覆盖原图".to_string(),
                })
            }
            _ => {
                let persisted = persist_rgba_image(width, height, rgba, &state.paths)?;
                let input = NewClipItemInput {
                    content_type: ContentType::Image,
                    feature_tags: vec!["edited".to_string()],
                    preview_text: Some(format!("编辑图片 {width}×{height}")),
                    content_hash: persisted.content_hash,
                    source_app: Some("ShelfClip Editor".to_string()),
                    source_title: None,
                    has_sensitive: false,
                    sensitive_tags: Vec::new(),
                    storage_mode: StorageMode::Plain,
                    created_at: now_epoch_ms(),
                    payloads: vec![NewClipPayloadInput {
                        format: PayloadFormat::Image,
                        data_text: None,
                        file_path: Some(persisted.file_path),
                        thumb_path: Some(persisted.thumb_path),
                        byte_size: Some(persisted.byte_size),
                        width: Some(persisted.width as i64),
                        height: Some(persisted.height as i64),
                    }],
                };
                let insert_res = state.db.insert_or_bump_clip(input)?;
                if !insert_res.evicted_ids.is_empty() {
                    state.memory_secrets.remove_ids(&insert_res.evicted_ids);
                }
                let _ = app.emit("clipboard-updated", ());
                tracing::info!(item_id = %insert_res.item_id, width, height, "编辑后的图片已存为新卡片");
                Ok(EditedImageOutcome {
                    ok: true,
                    item_id: Some(insert_res.item_id),
                    width,
                    height,
                    message: "已存为新卡片".to_string(),
                })
            }
        }
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("保存编辑图片任务异常: {err}")))?
}

/// 打开 Windows 语言设置页以安装 OCR 语言包
#[tauri::command]
pub fn open_language_settings() -> Result<(), AppError> {
    open_windows_language_settings()
}
