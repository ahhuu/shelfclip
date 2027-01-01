//! Windows.Media.Ocr 本地按需文字识别模块（含语言包探测与敏感脱敏入架）

use crate::clipboard::image_store::{decode_png_bytes_checked, DEFAULT_MAX_IMAGE_PIXELS};
use crate::clipboard::reader::build_preview_text;
use crate::db::models::{
    compute_content_hash, now_epoch_ms, ContentType, NewClipItemInput, NewClipPayloadInput,
    PayloadFormat, StorageMode,
};
use crate::error::AppError;
use crate::pipeline::classifier::classify_text;
use crate::pipeline::redact::inspect_and_redact;
use crate::platform::capture::ensure_winrt_initialized;
use crate::state::AppState;
use image::imageops::{resize, FilterType};
use image::RgbaImage;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use tauri::{AppHandle, Emitter};
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::{OcrEngine, OcrResult};
use windows::Storage::Streams::DataWriter;
use zeroize::Zeroizing;

/// 已安装的 Windows OCR 语言包元信息
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OcrLanguageInfo {
    pub tag: String,
    pub display_name: String,
}

/// OCR 单个词（或单个汉字）的归一化边界框（范围 0.0..=1.0，相对原始图片尺寸）
#[derive(Debug, Clone, Serialize)]
pub struct OcrWordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// OCR 文本行及其下属词框集合（坐标已还原为原图归一化比例）
#[derive(Debug, Clone, Serialize)]
pub struct OcrLineBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub words: Vec<OcrWordBox>,
}

/// 详情窗口图上划词与对照栏使用的完整 OCR 布局结果（不创建新卡片、不写入数据库）
#[derive(Debug, Clone, Serialize)]
pub struct OcrLayoutOutcome {
    pub ok: bool,
    pub language_tag: Option<String>,
    pub full_text: String,
    pub lines: Vec<OcrLineBox>,
    pub missing_language_pack: bool,
    pub message: String,
}

/// 图像预处理几何变换参数，用于将识别框精确反算回原图归一化坐标
#[derive(Debug, Clone, Copy, PartialEq)]
struct OcrPreprocessMeta {
    out_w: u32,
    out_h: u32,
    pad_x: u32,
    pad_y: u32,
    scale_x: f32,
    scale_y: f32,
}

/// OCR 执行结果（仅返回元数据，敏感原文绝不透出前端）
#[derive(Debug, Clone, Serialize)]
pub struct OcrOutcome {
    pub ok: bool,
    pub item_id: Option<String>,
    pub language_tag: Option<String>,
    pub char_count: usize,
    pub missing_language_pack: bool,
    pub message: String,
}

/// 判断字符是否为 CJK 汉字或全角标点（用于去除 Windows OCR 插入的多余字间空格）
fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{3000}'..='\u{303F}'
            | '\u{FF00}'..='\u{FFEF}'
    )
}

/// 清理 Windows OCR 在相邻中文字符之间插入的冗余空格（保留英文单词间空格）
pub fn clean_ocr_cjk_spacing(raw_line: &str) -> String {
    let chars: Vec<char> = raw_line.trim().chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(raw_line.len());
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == ' ' && i > 0 && i + 1 < chars.len() {
            let prev = chars[i - 1];
            let next = chars[i + 1];
            if is_cjk_char(prev) && is_cjk_char(next) {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// 选择最合适的 OCR 语言包（指定匹配 > 简体中文/中文 > 英文 > 首个可用）
pub fn select_preferred_language_tag(
    available: &[OcrLanguageInfo],
    requested: Option<&str>,
) -> Option<String> {
    if available.is_empty() {
        return None;
    }
    if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(hit) = available
            .iter()
            .find(|item| item.tag.eq_ignore_ascii_case(req))
        {
            return Some(hit.tag.clone());
        }
    }
    if let Some(zh_hans) = available
        .iter()
        .find(|item| item.tag.to_ascii_lowercase().starts_with("zh-hans"))
    {
        return Some(zh_hans.tag.clone());
    }
    if let Some(zh_any) = available
        .iter()
        .find(|item| item.tag.to_ascii_lowercase().starts_with("zh-"))
    {
        return Some(zh_any.tag.clone());
    }
    if let Some(en_any) = available
        .iter()
        .find(|item| item.tag.to_ascii_lowercase().starts_with("en-"))
    {
        return Some(en_any.tag.clone());
    }
    Some(available[0].tag.clone())
}

/// 枚举当前系统已安装的 Windows OCR 识别语言包
pub fn list_available_ocr_languages() -> Vec<OcrLanguageInfo> {
    ensure_winrt_initialized();
    let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for lang in langs {
        if let (Ok(tag), Ok(name)) = (lang.LanguageTag(), lang.DisplayName()) {
            result.push(OcrLanguageInfo {
                tag: tag.to_string(),
                display_name: name.to_string(),
            });
        }
    }
    result
}

/// 打开 Windows 语言与区域设置页，引导用户安装 OCR 语言包
pub fn open_windows_language_settings() -> Result<(), AppError> {
    std::process::Command::new("explorer")
        .arg("ms-settings:regionlanguage")
        .spawn()
        .map_err(|err| AppError::Clipboard(format!("打开系统语言设置失败: {err}")))?;
    Ok(())
}

/// OCR 图像预处理：超大图等比缩小，小尺寸截图 2× CatmullRom 放大并补四周留白以提升小字识别率
fn preprocess_ocr_rgba(
    raw_w: u32,
    raw_h: u32,
    raw_rgba: Vec<u8>,
    max_dim: u32,
) -> Result<(OcrPreprocessMeta, Vec<u8>), AppError> {
    if raw_w > max_dim || raw_h > max_dim {
        let scale = (max_dim as f64) / (raw_w.max(raw_h) as f64);
        let new_w = ((raw_w as f64) * scale).round().max(1.0) as u32;
        let new_h = ((raw_h as f64) * scale).round().max(1.0) as u32;
        let src_img = RgbaImage::from_raw(raw_w, raw_h, raw_rgba)
            .ok_or_else(|| AppError::Clipboard("图像缓冲与尺寸不匹配".to_string()))?;
        let resized = resize(&src_img, new_w, new_h, FilterType::Triangle);
        let meta = OcrPreprocessMeta {
            out_w: new_w,
            out_h: new_h,
            pad_x: 0,
            pad_y: 0,
            scale_x: new_w as f32 / raw_w.max(1) as f32,
            scale_y: new_h as f32 / raw_h.max(1) as f32,
        };
        return Ok((meta, resized.into_raw()));
    }

    // 对小于 1800px 的常规/小字号截图做 2× 插值放大 + 16px 同色背景留白
    if raw_w.max(raw_h) < 1800 && raw_w.min(raw_h) >= 16 {
        let pad: u32 = 16;
        let src_img = RgbaImage::from_raw(raw_w, raw_h, raw_rgba)
            .ok_or_else(|| AppError::Clipboard("图像缓冲与尺寸不匹配".to_string()))?;
        let bg = *src_img.get_pixel(0, 0);
        let target_w = raw_w.saturating_mul(2).min(max_dim.saturating_sub(pad * 2));
        let target_h = raw_h.saturating_mul(2).min(max_dim.saturating_sub(pad * 2));
        let upscaled = resize(&src_img, target_w, target_h, FilterType::CatmullRom);
        let out_w = target_w + pad * 2;
        let out_h = target_h + pad * 2;
        let mut canvas = RgbaImage::from_pixel(out_w, out_h, bg);
        image::imageops::overlay(&mut canvas, &upscaled, pad as i64, pad as i64);
        let meta = OcrPreprocessMeta {
            out_w,
            out_h,
            pad_x: pad,
            pad_y: pad,
            scale_x: target_w as f32 / raw_w.max(1) as f32,
            scale_y: target_h as f32 / raw_h.max(1) as f32,
        };
        return Ok((meta, canvas.into_raw()));
    }

    let meta = OcrPreprocessMeta {
        out_w: raw_w,
        out_h: raw_h,
        pad_x: 0,
        pad_y: 0,
        scale_x: 1.0,
        scale_y: 1.0,
    };
    Ok((meta, raw_rgba))
}

/// 将预处理图像坐标系下的矩形反算回原图归一化比例 (x, y, w, h)，严格钳制在 0.0..=1.0
fn map_rect_to_original_norm(
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    raw_w: u32,
    raw_h: u32,
    meta: &OcrPreprocessMeta,
) -> (f32, f32, f32, f32) {
    let denom_w = raw_w.max(1) as f32;
    let denom_h = raw_h.max(1) as f32;
    let safe_scale_x = meta.scale_x.max(0.0001);
    let safe_scale_y = meta.scale_y.max(0.0001);

    let orig_x0 = (box_x - meta.pad_x as f32) / safe_scale_x;
    let orig_y0 = (box_y - meta.pad_y as f32) / safe_scale_y;
    let orig_x1 = (box_x + box_w.max(0.0) - meta.pad_x as f32) / safe_scale_x;
    let orig_y1 = (box_y + box_h.max(0.0) - meta.pad_y as f32) / safe_scale_y;

    let norm_x0 = (orig_x0 / denom_w).clamp(0.0, 1.0);
    let norm_y0 = (orig_y0 / denom_h).clamp(0.0, 1.0);
    let norm_x1 = (orig_x1 / denom_w).clamp(norm_x0, 1.0);
    let norm_y1 = (orig_y1 / denom_h).clamp(norm_y0, 1.0);

    (
        norm_x0,
        norm_y0,
        (norm_x1 - norm_x0).max(0.0),
        (norm_y1 - norm_y0).max(0.0),
    )
}

/// 公共底层 OCR 执行流程：加载 PNG、初始化引擎、预处理像素并返回原始 OcrResult 与几何变换参数
fn run_ocr_engine_on_png(
    image_path: &str,
    preferred_lang: Option<&str>,
) -> Result<Result<(OcrResult, String, u32, u32, OcrPreprocessMeta), String>, AppError> {
    if !Path::new(image_path).is_file() {
        return Err(AppError::NotFound(format!("原图文件不存在: {image_path}")));
    }

    ensure_winrt_initialized();
    let available = list_available_ocr_languages();
    if available.is_empty() {
        return Ok(Err("未检测到 Windows OCR 语言包".to_string()));
    }

    let png_bytes = std::fs::read(image_path)?;
    let (raw_w, raw_h, raw_rgba) = decode_png_bytes_checked(&png_bytes, DEFAULT_MAX_IMAGE_PIXELS)?;

    let selected_tag = select_preferred_language_tag(&available, preferred_lang);
    let (engine, used_tag) = if let Some(ref tag) = selected_tag {
        let lang = Language::CreateLanguage(&HSTRING::from(tag.as_str()))
            .map_err(|err| AppError::Clipboard(format!("初始化 OCR 语言失败: {err}")))?;
        match OcrEngine::TryCreateFromLanguage(&lang) {
            Ok(eng) => (eng, tag.clone()),
            Err(_) => {
                let fallback = OcrEngine::TryCreateFromUserProfileLanguages()
                    .map_err(|_| AppError::Clipboard("无法创建 OCR 识别引擎".to_string()))?;
                (fallback, "profile".to_string())
            }
        }
    } else {
        let fallback = OcrEngine::TryCreateFromUserProfileLanguages()
            .map_err(|_| AppError::Clipboard("无法创建 OCR 识别引擎".to_string()))?;
        (fallback, "profile".to_string())
    };

    // 预处理图像：超大图缩小、小图 2× CatmullRom 放大并补留白边
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096).max(512);
    let (meta, rgba) = preprocess_ocr_rgba(raw_w, raw_h, raw_rgba, max_dim)?;

    let pixel_count = (meta.out_w as usize).saturating_mul(meta.out_h as usize);
    let mut bgra = vec![0u8; pixel_count * 4];
    for (idx, px) in rgba.chunks_exact(4).take(pixel_count).enumerate() {
        let base = idx * 4;
        bgra[base] = px[2];
        bgra[base + 1] = px[1];
        bgra[base + 2] = px[0];
        bgra[base + 3] = 255;
    }

    let writer = DataWriter::new()
        .map_err(|err| AppError::Clipboard(format!("创建 DataWriter 失败: {err}")))?;
    writer
        .WriteBytes(&bgra)
        .map_err(|err| AppError::Clipboard(format!("写入 OCR 像素缓冲失败: {err}")))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|err| AppError::Clipboard(format!("DetachBuffer 失败: {err}")))?;

    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        meta.out_w as i32,
        meta.out_h as i32,
    )
    .map_err(|err| AppError::Clipboard(format!("创建 SoftwareBitmap 失败: {err}")))?;

    let ocr_result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|err| AppError::Clipboard(format!("启动 OCR 识别失败: {err}")))?
        .get()
        .map_err(|err| AppError::Clipboard(format!("等待 OCR 识别结果失败: {err}")))?;

    Ok(Ok((ocr_result, used_tag, raw_w, raw_h, meta)))
}

/// 对本地 PNG 执行 Windows.Media.Ocr 识别（外层 Err 为 IO/解码异常，内层 Err 为缺失语言包提示）
pub fn recognize_png_file(
    image_path: &str,
    preferred_lang: Option<&str>,
) -> Result<Result<(String, String), String>, AppError> {
    let (ocr_result, used_tag, _, _, _) = match run_ocr_engine_on_png(image_path, preferred_lang)? {
        Ok(tuple) => tuple,
        Err(reason) => return Ok(Err(reason)),
    };

    let lines = ocr_result
        .Lines()
        .map_err(|err| AppError::Clipboard(format!("读取 OCR 文本行失败: {err}")))?;
    let mut extracted_lines = Vec::new();
    for line in lines {
        if let Ok(raw_text) = line.Text() {
            let cleaned = clean_ocr_cjk_spacing(&raw_text.to_string());
            if !cleaned.is_empty() {
                extracted_lines.push(cleaned);
            }
        }
    }

    Ok(Ok((extracted_lines.join("\n"), used_tag)))
}

/// 对本地 PNG 执行带词级边界框的 OCR 识别（用于详情窗口图上划词复制与对照栏）
pub fn recognize_png_layout(
    image_path: &str,
    preferred_lang: Option<&str>,
) -> Result<OcrLayoutOutcome, AppError> {
    let (ocr_result, used_tag, raw_w, raw_h, meta) =
        match run_ocr_engine_on_png(image_path, preferred_lang)? {
            Ok(tuple) => tuple,
            Err(_reason) => {
                return Ok(OcrLayoutOutcome {
                    ok: false,
                    language_tag: None,
                    full_text: String::new(),
                    lines: Vec::new(),
                    missing_language_pack: true,
                    message: "未检测到 Windows OCR 语言包，请在系统设置中安装中文或英文语言包"
                        .to_string(),
                });
            }
        };

    let raw_lines = ocr_result
        .Lines()
        .map_err(|err| AppError::Clipboard(format!("读取 OCR 文本行失败: {err}")))?;
    let mut layout_lines = Vec::new();
    let mut full_text_lines = Vec::new();

    for line in raw_lines {
        let Ok(raw_line_text) = line.Text() else {
            continue;
        };
        let cleaned_line = clean_ocr_cjk_spacing(&raw_line_text.to_string());
        if cleaned_line.is_empty() {
            continue;
        }

        let mut words = Vec::new();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        if let Ok(raw_words) = line.Words() {
            for word in raw_words {
                let (Ok(word_text), Ok(rect)) = (word.Text(), word.BoundingRect()) else {
                    continue;
                };
                let text = word_text.to_string();
                if text.trim().is_empty() {
                    continue;
                }
                let (nx, ny, nw, nh) = map_rect_to_original_norm(
                    rect.X,
                    rect.Y,
                    rect.Width,
                    rect.Height,
                    raw_w,
                    raw_h,
                    &meta,
                );
                if nw <= 0.0 || nh <= 0.0 {
                    continue;
                }
                min_x = min_x.min(nx);
                min_y = min_y.min(ny);
                max_x = max_x.max(nx + nw);
                max_y = max_y.max(ny + nh);
                words.push(OcrWordBox {
                    text,
                    x: nx,
                    y: ny,
                    w: nw,
                    h: nh,
                });
            }
        }

        if words.is_empty() {
            continue;
        }

        full_text_lines.push(cleaned_line.clone());
        layout_lines.push(OcrLineBox {
            text: cleaned_line,
            x: min_x.clamp(0.0, 1.0),
            y: min_y.clamp(0.0, 1.0),
            w: (max_x - min_x).clamp(0.0, 1.0),
            h: (max_y - min_y).clamp(0.0, 1.0),
            words,
        });
    }

    let full_text = full_text_lines.join("\n");
    if layout_lines.is_empty() {
        return Ok(OcrLayoutOutcome {
            ok: false,
            language_tag: Some(used_tag),
            full_text: String::new(),
            lines: Vec::new(),
            missing_language_pack: false,
            message: "图片中未识别到可选择的文字".to_string(),
        });
    }

    let line_count = layout_lines.len();
    Ok(OcrLayoutOutcome {
        ok: true,
        language_tag: Some(used_tag),
        full_text,
        lines: layout_lines,
        missing_language_pack: false,
        message: format!("已识别 {line_count} 行 · 可直接在图上划词"),
    })
}

/// 对图片条目执行按需 OCR 并将其作为新卡片安全入架（敏感内容自动进入仅内存存储）
pub fn execute_image_ocr(
    app: &AppHandle,
    state: &AppState,
    item_id: &str,
    preferred_lang: Option<&str>,
) -> Result<OcrOutcome, AppError> {
    let (content_type, _, _, _) = state.db.get_item_meta(item_id)?;
    if content_type != ContentType::Image {
        return Err(AppError::InvalidArgument("仅支持对图片条目执行 OCR".to_string()));
    }
    let payloads = state.db.get_item_payloads(item_id)?;
    let image_path = payloads
        .into_iter()
        .find(|p| p.format == PayloadFormat::Image)
        .and_then(|p| p.file_path)
        .ok_or_else(|| AppError::NotFound("图片路径缺失".to_string()))?;

    let (text, used_tag) = match recognize_png_file(&image_path, preferred_lang)? {
        Ok(pair) => pair,
        Err(_reason) => {
            return Ok(OcrOutcome {
                ok: false,
                item_id: None,
                language_tag: None,
                char_count: 0,
                missing_language_pack: true,
                message: "未检测到 Windows OCR 语言包，请在系统设置中安装中文或英文语言包".to_string(),
            });
        }
    };

    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return Ok(OcrOutcome {
            ok: false,
            item_id: None,
            language_tag: Some(used_tag),
            char_count: 0,
            missing_language_pack: false,
            message: "图片中未识别到有效文字".to_string(),
        });
    }

    let char_count = trimmed.chars().count();
    let redact_rules = state.db.list_enabled_redact_rules().unwrap_or_default();
    let classification = classify_text(&trimmed, Some("ShelfClip OCR"));
    let redaction = inspect_and_redact(&trimmed, &redact_rules);

    let mut feature_tags = classification.feature_tags;
    if !feature_tags.iter().any(|t| t == "ocr") {
        feature_tags.push("ocr".to_string());
    }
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
        build_preview_text(&trimmed)
    };
    let db_data_text = if redaction.has_sensitive {
        None
    } else {
        Some(trimmed.clone())
    };
    let byte_size = trimmed.len() as i64;
    let content_hash = compute_content_hash(trimmed.as_bytes());

    let input = NewClipItemInput {
        content_type: classification.primary_type,
        feature_tags,
        preview_text: Some(preview),
        content_hash,
        source_app: Some("ShelfClip OCR".to_string()),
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

    let insert_res = state.db.insert_or_bump_clip(input)?;
    if !insert_res.evicted_ids.is_empty() {
        state.memory_secrets.remove_ids(&insert_res.evicted_ids);
    }
    if redaction.has_sensitive {
        let mut secret_map = HashMap::new();
        secret_map.insert(PayloadFormat::Text, Zeroizing::new(trimmed));
        state
            .memory_secrets
            .put_item_payloads(&insert_res.item_id, secret_map);
    }

    tracing::info!(
        item_id = %insert_res.item_id,
        lang = %used_tag,
        char_count,
        sensitive = redaction.has_sensitive,
        "OCR 文字提取完成并已入架"
    );
    let _ = app.emit("clipboard-updated", ());

    Ok(OcrOutcome {
        ok: true,
        item_id: Some(insert_res.item_id),
        language_tag: Some(used_tag),
        char_count,
        missing_language_pack: false,
        message: format!("OCR 提取成功（{char_count} 字，已存为新卡片）"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_ocr_cjk_spacing_preserves_english() {
        assert_eq!(
            clean_ocr_cjk_spacing("系 统 错 误 ： Cannot find module foo bar"),
            "系统错误： Cannot find module foo bar"
        );
        assert_eq!(clean_ocr_cjk_spacing("  你好 世界  "), "你好世界");
    }

    #[test]
    fn test_select_preferred_ocr_language_priority() {
        let langs = vec![
            OcrLanguageInfo {
                tag: "en-US".to_string(),
                display_name: "English (US)".to_string(),
            },
            OcrLanguageInfo {
                tag: "zh-Hans-CN".to_string(),
                display_name: "Chinese (Simplified)".to_string(),
            },
        ];
        assert_eq!(
            select_preferred_language_tag(&langs, None).as_deref(),
            Some("zh-Hans-CN")
        );
        assert_eq!(
            select_preferred_language_tag(&langs, Some("en-us")).as_deref(),
            Some("en-US")
        );
        assert_eq!(select_preferred_language_tag(&[], None), None);
    }

    #[test]
    fn test_preprocess_ocr_rgba_upscales_small_and_caps_large() {
        let small = vec![240u8; 200 * 100 * 4];
        let (smeta, _) = preprocess_ocr_rgba(200, 100, small, 4096).expect("小图预处理失败");
        assert_eq!((smeta.out_w, smeta.out_h), (432, 232));
        assert_eq!((smeta.pad_x, smeta.pad_y), (16, 16));

        let large = vec![255u8; 1000 * 500 * 4];
        let (lmeta, _) = preprocess_ocr_rgba(1000, 500, large, 800).expect("大图预处理失败");
        assert!(lmeta.out_w <= 800 && lmeta.out_h <= 800);
        assert_eq!((lmeta.pad_x, lmeta.pad_y), (0, 0));
    }

    #[test]
    fn test_map_rect_to_original_norm_inverse_accuracy() {
        // 小图 2× 放大 + 16px 留白：原图 (50, 25, 100, 40) 映射到预处理图 (116, 66, 200, 80)
        let small = vec![240u8; 200 * 100 * 4];
        let (smeta, _) = preprocess_ocr_rgba(200, 100, small, 4096).expect("小图预处理失败");
        let (sx, sy, sw, sh) =
            map_rect_to_original_norm(116.0, 66.0, 200.0, 80.0, 200, 100, &smeta);
        assert!((sx - 0.25).abs() < 0.002, "sx={sx}");
        assert!((sy - 0.25).abs() < 0.002, "sy={sy}");
        assert!((sw - 0.50).abs() < 0.002, "sw={sw}");
        assert!((sh - 0.40).abs() < 0.002, "sh={sh}");

        // 大图 0.8× 缩小：原图 (250, 100, 500, 200) 映射到预处理图 (200, 80, 400, 160)
        let large = vec![255u8; 1000 * 500 * 4];
        let (lmeta, _) = preprocess_ocr_rgba(1000, 500, large, 800).expect("大图预处理失败");
        let (lx, ly, lw, lh) =
            map_rect_to_original_norm(200.0, 80.0, 400.0, 160.0, 1000, 500, &lmeta);
        assert!((lx - 0.25).abs() < 0.002, "lx={lx}");
        assert!((ly - 0.20).abs() < 0.002, "ly={ly}");
        assert!((lw - 0.50).abs() < 0.002, "lw={lw}");
        assert!((lh - 0.40).abs() < 0.002, "lh={lh}");

        // 越界留白坐标应严格钳制在 0.0..=1.0
        let (cx, cy, cw, ch) =
            map_rect_to_original_norm(0.0, 0.0, 999.0, 999.0, 200, 100, &smeta);
        assert_eq!((cx, cy, cw, ch), (0.0, 0.0, 1.0, 1.0));
    }
}
