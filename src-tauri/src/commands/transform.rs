//! 格式转换管线与另存为文件 IPC 命令（敏感原文仅在 Rust 侧处理，绝不返回前端）

use crate::clipboard::image_store::{decode_png_bytes_checked, DEFAULT_MAX_IMAGE_PIXELS};
use crate::clipboard::reader::{build_preview_text, ClipboardFormats};
use crate::clipboard::writer::{write_bundle, ClipboardWriteBundle};
use crate::db::models::{
    compute_content_hash, now_epoch_ms, ContentType, NewClipItemInput, NewClipPayloadInput,
    PayloadFormat, StorageMode,
};
use crate::error::AppError;
use crate::pipeline::classifier::classify_text;
use crate::pipeline::redact::inspect_and_redact;
use crate::pipeline::resolve_payload_text;
use crate::pipeline::transform::{
    clean_invisible_chars, collapse_blank_lines, convert_color, dedent_code, extract_error_lines,
    merge_texts, normalize_punctuation, prepare_save_text_content, strip_url_tracking_params,
    trim_whitespace, url_to_markdown_link, wrap_markdown_code_block, SaveFileFormat,
    TransformAction, TransformOptions, TransformOutputMode,
};
use crate::platform::paste::{execute_seamless_paste_text, PasteStatus};
use crate::state::AppState;
use image::codecs::jpeg::JpegEncoder;
use serde::Serialize;
use std::collections::HashMap;
use std::io::BufWriter;
use std::path::Path;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use zeroize::Zeroizing;

/// 格式转换执行结果（不含正文）
#[derive(Debug, Clone, Serialize)]
pub struct TransformOutcome {
    pub output_mode: TransformOutputMode,
    pub paste_status: Option<PasteStatus>,
    pub new_item_id: Option<String>,
    pub message: String,
}

/// 另存为执行结果
#[derive(Debug, Clone, Serialize)]
pub struct SaveFileOutcome {
    pub saved: bool,
    pub path: Option<String>,
    pub message: String,
}

/// RAII 守卫：弹窗打开期间临时抑制主面板失焦隐藏，结束后恢复原值
struct AutoHideSuspendGuard<'a> {
    state: &'a AppState,
    previous: bool,
}

impl<'a> AutoHideSuspendGuard<'a> {
    fn enter(state: &'a AppState) -> Self {
        let previous = state.auto_hide_suspended.swap(true, Ordering::SeqCst);
        Self { state, previous }
    }
}

impl Drop for AutoHideSuspendGuard<'_> {
    fn drop(&mut self) {
        self.state
            .auto_hide_suspended
            .store(self.previous, Ordering::SeqCst);
    }
}

/// 根据条目类型安全解析其文本内容（敏感条目按内存/DPAPI 读取并保留 Zeroizing 封装）
fn resolve_item_text_for_transform(
    state: &AppState,
    item_id: &str,
) -> Result<Zeroizing<String>, AppError> {
    let (content_type, _, _, _) = state.db.get_item_meta(item_id)?;
    match content_type {
        ContentType::Files => {
            let payloads = state.db.get_item_payloads(item_id)?;
            let raw_json = payloads
                .into_iter()
                .find(|p| p.format == PayloadFormat::Files)
                .and_then(|p| p.file_path)
                .ok_or_else(|| AppError::NotFound("文件列表载荷缺失".to_string()))?;
            let files: Vec<String> = serde_json::from_str(&raw_json)
                .map_err(|err| AppError::Clipboard(format!("解析文件列表失败: {err}")))?;
            Ok(Zeroizing::new(files.join("\n")))
        }
        ContentType::Image => {
            let payloads = state.db.get_item_payloads(item_id)?;
            let file_path = payloads
                .into_iter()
                .find(|p| p.format == PayloadFormat::Image)
                .and_then(|p| p.file_path)
                .ok_or_else(|| AppError::NotFound("图片路径缺失".to_string()))?;
            Ok(Zeroizing::new(file_path))
        }
        _ => resolve_payload_text(&state.db, &state.memory_secrets, item_id, PayloadFormat::Text)?
            .ok_or_else(|| AppError::NotFound("条目文本载荷不可用（可能已随重启清空）".to_string())),
    }
}

/// 将 RGBA8 图像合成至白底并编码为 JPEG（防止透明 PNG 导出 JPG 时背景变黑）
fn save_png_as_jpeg(src_png_path: &str, dst_path: &Path) -> Result<(), AppError> {
    let png_bytes = std::fs::read(src_png_path)?;
    let (width, height, rgba) = decode_png_bytes_checked(&png_bytes, DEFAULT_MAX_IMAGE_PIXELS)?;

    let pixel_count = (width as usize).saturating_mul(height as usize);
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for px in rgba.chunks_exact(4) {
        let alpha = (px[3] as f32) / 255.0;
        let inv = 1.0 - alpha;
        rgb.push(((px[0] as f32) * alpha + 255.0 * inv).round().clamp(0.0, 255.0) as u8);
        rgb.push(((px[1] as f32) * alpha + 255.0 * inv).round().clamp(0.0, 255.0) as u8);
        rgb.push(((px[2] as f32) * alpha + 255.0 * inv).round().clamp(0.0, 255.0) as u8);
    }

    let file = std::fs::File::create(dst_path)?;
    let mut writer = BufWriter::new(file);
    let mut encoder = JpegEncoder::new_with_quality(&mut writer, 90);
    encoder.encode(&rgb, width, height, image::ExtendedColorType::Rgb8)?;
    Ok(())
}

/// 执行单条或多条记录的格式转换，并按输出模式粘贴 / 仅复制 / 存为新卡片
#[tauri::command]
pub async fn transform_clip_items(
    app: AppHandle,
    item_ids: Vec<String>,
    action: TransformAction,
    output_mode: TransformOutputMode,
    options: Option<TransformOptions>,
) -> Result<TransformOutcome, AppError> {
    if item_ids.is_empty() {
        return Err(AppError::InvalidArgument("未选择任何条目".to_string()));
    }

    let opts = options.unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();

        let transformed_text: Zeroizing<String> = if action.is_merge() {
            let mut texts = Vec::with_capacity(item_ids.len());
            for id in &item_ids {
                let raw = resolve_item_text_for_transform(&state, id)?;
                texts.push(raw.to_string());
            }
            Zeroizing::new(merge_texts(&texts, action)?)
        } else {
            let first_id = &item_ids[0];
            let raw = resolve_item_text_for_transform(&state, first_id)?;
            let out = match action {
                TransformAction::StripFormatting => raw.to_string(),
                TransformAction::CleanInvisibleChars => clean_invisible_chars(&raw),
                TransformAction::CollapseBlankLines => collapse_blank_lines(&raw),
                TransformAction::TrimWhitespace => trim_whitespace(&raw),
                TransformAction::NormalizePunctuation => normalize_punctuation(&raw),
                TransformAction::Dedent => dedent_code(&raw),
                TransformAction::WrapCodeBlock => {
                    let source_app = state.db.get_item_source_app(first_id).ok().flatten();
                    wrap_markdown_code_block(
                        &raw,
                        opts.language.as_deref(),
                        source_app.as_deref(),
                    )
                }
                TransformAction::ExtractErrorLines => {
                    extract_error_lines(&raw, opts.context_lines.unwrap_or(3))?
                }
                TransformAction::StripUrlTracking => {
                    let patterns = state
                        .db
                        .list_enabled_url_tracking_params()
                        .unwrap_or_default();
                    strip_url_tracking_params(&raw, &patterns)
                }
                TransformAction::UrlToMarkdown => {
                    let html = resolve_payload_text(
                        &state.db,
                        &state.memory_secrets,
                        first_id,
                        PayloadFormat::Html,
                    )?;
                    url_to_markdown_link(&raw, html.as_deref().map(String::as_str))?
                }
                TransformAction::ColorToHex
                | TransformAction::ColorToRgb
                | TransformAction::ColorToHsl => convert_color(&raw, action)?,
                TransformAction::RedactSafe => {
                    let rules = state.db.list_enabled_redact_rules().unwrap_or_default();
                    inspect_and_redact(&raw, &rules).redacted_text
                }
                _ => raw.to_string(),
            };
            Zeroizing::new(out)
        };

        tracing::info!(
            action = ?action,
            output_mode = ?output_mode,
            item_count = item_ids.len(),
            result_len = transformed_text.len(),
            "已执行格式转换"
        );

        match output_mode {
            TransformOutputMode::Paste => {
                let paste_res = execute_seamless_paste_text(&app, &state, transformed_text)?;
                Ok(TransformOutcome {
                    output_mode,
                    paste_status: Some(paste_res.status),
                    new_item_id: None,
                    message: paste_res.message,
                })
            }
            TransformOutputMode::CopyOnly => {
                let formats = ClipboardFormats::register()?;
                let bundle = ClipboardWriteBundle {
                    text: Some(transformed_text),
                    ..Default::default()
                };
                let _ = write_bundle(&bundle, &formats, &state.last_self_seq)?;
                Ok(TransformOutcome {
                    output_mode,
                    paste_status: None,
                    new_item_id: None,
                    message: "已复制转换结果".to_string(),
                })
            }
            TransformOutputMode::SaveAsNew => {
                let rules = state.db.list_enabled_redact_rules().unwrap_or_default();
                let classification = classify_text(&transformed_text, Some("ShelfClip"));
                let redaction = inspect_and_redact(&transformed_text, &rules);
                let mut feature_tags = classification.feature_tags;
                if redaction.has_sensitive && !feature_tags.iter().any(|t| t == "sensitive") {
                    feature_tags.push("sensitive".to_string());
                }

                let storage_mode = if redaction.has_sensitive {
                    StorageMode::Memory
                } else {
                    StorageMode::Plain
                };
                let preview = if redaction.has_sensitive {
                    build_preview_text(&redaction.redacted_text)
                } else {
                    build_preview_text(&transformed_text)
                };
                let content_hash = compute_content_hash(transformed_text.as_bytes());
                let byte_size = transformed_text.len() as i64;
                let db_data_text = if redaction.has_sensitive {
                    None
                } else {
                    Some(transformed_text.to_string())
                };

                let input = NewClipItemInput {
                    content_type: classification.primary_type,
                    feature_tags,
                    preview_text: Some(preview),
                    content_hash,
                    source_app: Some("ShelfClip".to_string()),
                    source_title: None,
                    has_sensitive: redaction.has_sensitive,
                    sensitive_tags: redaction.matched_tags,
                    storage_mode,
                    created_at: now_epoch_ms(),
                    payloads: vec![NewClipPayloadInput {
                        format: PayloadFormat::Text,
                        data_text: db_data_text,
                        file_path: None,
                        thumb_path: None,
                        byte_size: Some(byte_size),
                        width: None,
                        height: None,
                    }],
                };

                let outcome = state.db.insert_or_bump_clip(input)?;
                if !outcome.evicted_ids.is_empty() {
                    state.memory_secrets.remove_ids(&outcome.evicted_ids);
                }
                if redaction.has_sensitive {
                    let mut secret_map = HashMap::new();
                    secret_map.insert(PayloadFormat::Text, transformed_text);
                    state
                        .memory_secrets
                        .put_item_payloads(&outcome.item_id, secret_map);
                }
                let _ = app.emit("clipboard-updated", ());

                Ok(TransformOutcome {
                    output_mode,
                    paste_status: None,
                    new_item_id: Some(outcome.item_id),
                    message: if outcome.deduplicated {
                        "相同内容已存在，已置顶"
                    } else {
                        "已存为新卡片"
                    }
                    .to_string(),
                })
            }
        }
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("转换任务执行异常: {err}")))?
}

/// 通过系统原生「另存为」对话框导出单条或多条条目为文件
#[tauri::command]
pub async fn save_clips_as_file(
    app: AppHandle,
    item_ids: Vec<String>,
    format: SaveFileFormat,
) -> Result<SaveFileOutcome, AppError> {
    if item_ids.is_empty() {
        return Err(AppError::InvalidArgument("未选择任何条目".to_string()));
    }

    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();

        let (default_name, filter_label, ext) = match format {
            SaveFileFormat::Txt => ("shelfclip.txt", "文本文件", "txt"),
            SaveFileFormat::Md => ("shelfclip.md", "Markdown 文件", "md"),
            SaveFileFormat::Json => ("shelfclip.json", "JSON 文件", "json"),
            SaveFileFormat::Png => ("shelfclip.png", "PNG 图片", "png"),
            SaveFileFormat::Jpg => ("shelfclip.jpg", "JPEG 图片", "jpg"),
        };

        // 打开系统文件对话框前暂缓失焦隐藏，防止面板被提前收起
        let selected_path = {
            let _suspend = AutoHideSuspendGuard::enter(&state);
            app.dialog()
                .file()
                .set_file_name(default_name)
                .add_filter(filter_label, &[ext])
                .blocking_save_file()
        };

        let Some(file_path) = selected_path else {
            return Ok(SaveFileOutcome {
                saved: false,
                path: None,
                message: "已取消保存".to_string(),
            });
        };

        let dst_path = file_path
            .into_path()
            .map_err(|err| AppError::Clipboard(format!("解析保存路径失败: {err}")))?;

        match format {
            SaveFileFormat::Png | SaveFileFormat::Jpg => {
                if item_ids.len() != 1 {
                    return Err(AppError::InvalidArgument(
                        "图片导出仅支持单条图片记录".to_string(),
                    ));
                }
                let (content_type, _, _, _) = state.db.get_item_meta(&item_ids[0])?;
                if content_type != ContentType::Image {
                    return Err(AppError::InvalidArgument(
                        "当前条目不是图片，无法导出为 PNG/JPG".to_string(),
                    ));
                }
                let payloads = state.db.get_item_payloads(&item_ids[0])?;
                let src_png = payloads
                    .into_iter()
                    .find(|p| p.format == PayloadFormat::Image)
                    .and_then(|p| p.file_path)
                    .ok_or_else(|| AppError::NotFound("原图文件不存在".to_string()))?;
                if !Path::new(&src_png).is_file() {
                    return Err(AppError::NotFound(format!("原图文件不存在: {src_png}")));
                }
                if format == SaveFileFormat::Png {
                    std::fs::copy(&src_png, &dst_path)?;
                } else {
                    save_png_as_jpeg(&src_png, &dst_path)?;
                }
            }
            SaveFileFormat::Txt | SaveFileFormat::Md | SaveFileFormat::Json => {
                let mut texts = Vec::with_capacity(item_ids.len());
                for id in &item_ids {
                    let raw = resolve_item_text_for_transform(&state, id)?;
                    texts.push(raw.to_string());
                }
                let content = prepare_save_text_content(&texts, format)?;
                std::fs::write(&dst_path, content.as_bytes())?;
            }
        }

        let display_name = dst_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| default_name.to_string());
        tracing::info!(
            item_count = item_ids.len(),
            format = ?format,
            "已另存为本地文件"
        );

        Ok(SaveFileOutcome {
            saved: true,
            path: Some(dst_path.to_string_lossy().to_string()),
            message: format!("已保存为 {display_name}"),
        })
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("另存为任务执行异常: {err}")))?
}
