//! 剪贴板多格式原子写入封装与原剪贴板快照/恢复模块
//!
//! 严格遵循 Phase 0.4 防回环结论：
//! 每次写入均附带 `ShelfClip.Internal` 私有格式标记并同步更新 `last_self_seq`。

use crate::clipboard::image_store::{decode_png_bytes_checked, DEFAULT_MAX_IMAGE_PIXELS};
use crate::clipboard::reader::{
    open_clipboard_with_retry, ClipboardFormats, CF_DIBV5, CF_HDROP, CF_UNICODETEXT,
    DEFAULT_OPEN_TIMEOUT_MS,
};
use crate::db::models::{now_epoch_ms, ContentType, PayloadFormat};
use crate::db::Database;
use crate::error::AppError;
use crate::pipeline::redact::inspect_and_redact;
use crate::pipeline::resolve_payload_text;
use crate::pipeline::secret_store::MemorySecretStore;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::{GlobalFree, FALSE, HANDLE, HGLOBAL, POINT, TRUE};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::UI::Shell::DROPFILES;
use zeroize::Zeroizing;

/// 写入模式（对齐规格书 §4.6 / §4.8）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyMode {
    /// 智能原格式：文本保留 HTML/RTF；图片同时写入 PNG+DIBV5+HDROP+路径；文件写 CF_HDROP
    Original,
    /// 仅写纯文本
    PlainText,
    /// 脱敏后纯文本（安全粘贴）
    Redacted,
    /// 仅图片本体（PNG + CF_DIBV5）
    ImageBodyOnly,
    /// 仅图片本地文件路径（文本）
    ImagePathOnly,
    /// 仅作为文件（CF_HDROP），可直接粘贴进资源管理器生成 .png
    ImageAsFile,
}

/// 待原子写入剪贴板的多格式载荷集合
#[derive(Debug, Clone, Default)]
pub struct ClipboardWriteBundle {
    pub text: Option<Zeroizing<String>>,
    pub html: Option<Zeroizing<String>>,
    pub rtf: Option<Zeroizing<String>>,
    pub png_bytes: Option<Vec<u8>>,
    pub dibv5_bytes: Option<Vec<u8>>,
    pub files: Vec<String>,
}

/// 剪贴板快照（供“粘贴后恢复原剪贴板”使用）
#[derive(Debug, Clone, Default)]
pub struct ClipboardBackup {
    entries: Vec<(u32, Vec<u8>)>,
}

impl ClipboardBackup {
    /// 备份当前剪贴板中的常见格式原始字节
    pub fn capture(formats: &ClipboardFormats) -> Result<Self, AppError> {
        open_clipboard_with_retry(None, DEFAULT_OPEN_TIMEOUT_MS)?;
        let candidate_formats = [
            CF_UNICODETEXT,
            formats.html_format,
            formats.rtf_format,
            formats.png_format,
            CF_DIBV5,
            CF_HDROP,
        ];
        let mut entries = Vec::new();
        unsafe {
            for fmt in candidate_formats {
                if IsClipboardFormatAvailable(fmt).is_ok() {
                    if let Ok(handle) = GetClipboardData(fmt) {
                        if !handle.0.is_null() {
                            let hglobal = HGLOBAL(handle.0);
                            let size = GlobalSize(hglobal);
                            if size > 0 {
                                let ptr = GlobalLock(hglobal);
                                if !ptr.is_null() {
                                    let data =
                                        std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
                                    let _ = GlobalUnlock(hglobal);
                                    entries.push((fmt, data));
                                }
                            }
                        }
                    }
                }
            }
            let _ = CloseClipboard();
        }
        Ok(Self { entries })
    }

    /// 以带自写标记方式恢复先前备份的剪贴板内容（避免触发监听回环）
    pub fn restore(
        &self,
        formats: &ClipboardFormats,
        last_self_seq: &AtomicU32,
    ) -> Result<(), AppError> {
        open_clipboard_with_retry(None, DEFAULT_OPEN_TIMEOUT_MS)?;
        let res = unsafe {
            EmptyClipboard()
                .map_err(|err| AppError::Clipboard(format!("EmptyClipboard 失败: {err}")))
                .and_then(|()| {
                    for (fmt, bytes) in &self.entries {
                        set_raw_format(*fmt, bytes)?;
                    }
                    set_raw_format(formats.shelfclip_internal, &1u32.to_le_bytes())
                })
        };
        let seq = unsafe { GetClipboardSequenceNumber() };
        if res.is_ok() {
            last_self_seq.store(seq, Ordering::SeqCst);
        }
        unsafe {
            let _ = CloseClipboard();
        }
        res
    }
}

/// 将 UTF-8 字符串编码为带 `\0` 结尾的 UTF-16LE 字节流
fn encode_utf16_null_terminated(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// 将字符串编码为带 `\0` 结尾的 UTF-8 字节流（HTML/RTF 格式使用）
fn encode_utf8_null_terminated(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 1);
    out.extend_from_slice(text.as_bytes());
    out.push(0);
    out
}

/// 构造 CF_HDROP 所需的 DROPFILES + UTF-16LE 双空结尾字节流
pub fn build_dropfiles_bytes(paths: &[String]) -> Vec<u8> {
    let header_size = std::mem::size_of::<DROPFILES>();
    let header = DROPFILES {
        pFiles: header_size as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: FALSE,
        fWide: TRUE,
    };

    let mut payload = Vec::new();
    let header_bytes = unsafe {
        std::slice::from_raw_parts((&header as *const DROPFILES).cast::<u8>(), header_size)
    };
    payload.extend_from_slice(header_bytes);

    for path in paths {
        for unit in path.encode_utf16() {
            payload.extend_from_slice(&unit.to_le_bytes());
        }
        payload.extend_from_slice(&0u16.to_le_bytes());
    }
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload
}

/// 将 RGBA8 图像编码为标准 124 字节 BITMAPV5HEADER + 底向上 BGRA 的 CF_DIBV5 字节流
pub fn encode_rgba_to_dibv5(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, AppError> {
    let expected_len = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || rgba.len() != expected_len {
        return Err(AppError::Clipboard("RGBA 缓冲与宽高不匹配".to_string()));
    }

    const HEADER_SIZE: usize = 124; // sizeof(BITMAPV5HEADER)
    const BI_BITFIELDS: u32 = 3;
    const LCS_SRGB: u32 = 0x7352_4742; // 'sRGB'
    const LCS_GM_IMAGES: u32 = 4;

    let pixel_bytes = expected_len;
    let mut out = vec![0u8; HEADER_SIZE + pixel_bytes];

    // 填写 BITMAPV5HEADER 关键字段（小端序）
    out[0..4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes()); // bV5Size
    out[4..8].copy_from_slice(&(width as i32).to_le_bytes()); // bV5Width
    out[8..12].copy_from_slice(&(height as i32).to_le_bytes()); // bV5Height（正数：自底向上）
    out[12..14].copy_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out[14..16].copy_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    out[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes()); // bV5Compression
    out[20..24].copy_from_slice(&(pixel_bytes as u32).to_le_bytes()); // bV5SizeImage
    out[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // bV5RedMask
    out[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // bV5GreenMask
    out[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // bV5BlueMask
    out[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // bV5AlphaMask
    out[56..60].copy_from_slice(&LCS_SRGB.to_le_bytes()); // bV5CSType
    out[108..112].copy_from_slice(&LCS_GM_IMAGES.to_le_bytes()); // bV5Intent

    // 像素按自底向上顺序转为 BGRA
    let row_bytes = (width as usize) * 4;
    for y in 0..(height as usize) {
        let src_row_idx = (height as usize) - 1 - y;
        let src_row = &rgba[src_row_idx * row_bytes..(src_row_idx + 1) * row_bytes];
        let dst_start = HEADER_SIZE + y * row_bytes;
        let dst_row = &mut out[dst_start..dst_start + row_bytes];
        for x in 0..(width as usize) {
            dst_row[x * 4] = src_row[x * 4 + 2]; // B
            dst_row[x * 4 + 1] = src_row[x * 4 + 1]; // G
            dst_row[x * 4 + 2] = src_row[x * 4]; // R
            dst_row[x * 4 + 3] = src_row[x * 4 + 3]; // A
        }
    }

    Ok(out)
}

unsafe fn set_raw_format(format: u32, data: &[u8]) -> Result<(), AppError> {
    let alloc_len = data.len().max(1);
    let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, alloc_len)
        .map_err(|err| AppError::Clipboard(format!("GlobalAlloc 失败: {err}")))?;
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let _ = GlobalFree(hmem);
        return Err(AppError::Clipboard("GlobalLock 返回空指针".to_string()));
    }
    if !data.is_empty() {
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
    }
    let _ = GlobalUnlock(hmem);

    // 成功后所有权转移给系统剪贴板；仅在失败时释放 HGLOBAL
    if let Err(err) = SetClipboardData(format, HANDLE(hmem.0)) {
        let _ = GlobalFree(hmem);
        return Err(AppError::Clipboard(format!("SetClipboardData 失败: {err}")));
    }
    Ok(())
}

/// 将多格式载荷原子写入剪贴板，附带 ShelfClip.Internal 防回环标记并更新序号
pub fn write_bundle(
    bundle: &ClipboardWriteBundle,
    formats: &ClipboardFormats,
    last_self_seq: &AtomicU32,
) -> Result<u32, AppError> {
    open_clipboard_with_retry(None, DEFAULT_OPEN_TIMEOUT_MS)?;

    let res = unsafe {
        EmptyClipboard()
            .map_err(|err| AppError::Clipboard(format!("EmptyClipboard 失败: {err}")))
            .and_then(|()| {
                if let Some(ref text) = bundle.text {
                    set_raw_format(CF_UNICODETEXT, &encode_utf16_null_terminated(text))?;
                }
                if let Some(ref html) = bundle.html {
                    set_raw_format(formats.html_format, &encode_utf8_null_terminated(html))?;
                }
                if let Some(ref rtf) = bundle.rtf {
                    set_raw_format(formats.rtf_format, &encode_utf8_null_terminated(rtf))?;
                }
                if let Some(ref png) = bundle.png_bytes {
                    set_raw_format(formats.png_format, png)?;
                }
                if let Some(ref dib) = bundle.dibv5_bytes {
                    set_raw_format(CF_DIBV5, dib)?;
                }
                if !bundle.files.is_empty() {
                    set_raw_format(CF_HDROP, &build_dropfiles_bytes(&bundle.files))?;
                }
                // 写入自写防回环私有标记
                set_raw_format(formats.shelfclip_internal, &1u32.to_le_bytes())
            })
    };

    let seq = unsafe { GetClipboardSequenceNumber() };
    if res.is_ok() {
        last_self_seq.store(seq, Ordering::SeqCst);
    }
    unsafe {
        let _ = CloseClipboard();
    }
    res?;
    Ok(seq)
}

/// 根据条目与 CopyMode 构造待写入的多格式包（抽离为纯函数便于单元测试）
pub fn build_bundle_for_item(
    db: &Database,
    memory_secrets: &MemorySecretStore,
    item_id: &str,
    mode: CopyMode,
) -> Result<ClipboardWriteBundle, AppError> {
    let (content_type, _, _, _) = db.get_item_meta(item_id)?;
    let mut bundle = ClipboardWriteBundle::default();

    match content_type {
        ContentType::Files => {
            let payloads = db.get_item_payloads(item_id)?;
            let raw_json = payloads
                .into_iter()
                .find(|p| p.format == PayloadFormat::Files)
                .and_then(|p| p.file_path)
                .ok_or_else(|| AppError::NotFound("文件列表载荷缺失".to_string()))?;
            let files: Vec<String> = serde_json::from_str(&raw_json)
                .map_err(|err| AppError::Clipboard(format!("解析文件列表失败: {err}")))?;
            if mode == CopyMode::PlainText || mode == CopyMode::Redacted {
                bundle.text = Some(Zeroizing::new(files.join("\n")));
            } else {
                bundle.files = files;
            }
        }
        ContentType::Image => {
            let payloads = db.get_item_payloads(item_id)?;
            let file_path = payloads
                .into_iter()
                .find(|p| p.format == PayloadFormat::Image)
                .and_then(|p| p.file_path)
                .ok_or_else(|| AppError::NotFound("图片路径缺失".to_string()))?;
            if !Path::new(&file_path).is_file() {
                return Err(AppError::NotFound(format!("原图文件不存在: {file_path}")));
            }
            match mode {
                CopyMode::ImagePathOnly | CopyMode::PlainText | CopyMode::Redacted => {
                    bundle.text = Some(Zeroizing::new(file_path));
                }
                CopyMode::ImageAsFile => {
                    bundle.files = vec![file_path];
                }
                CopyMode::ImageBodyOnly => {
                    let png_bytes = std::fs::read(&file_path)?;
                    let (w, h, rgba) =
                        decode_png_bytes_checked(&png_bytes, DEFAULT_MAX_IMAGE_PIXELS)?;
                    bundle.dibv5_bytes = Some(encode_rgba_to_dibv5(w, h, &rgba)?);
                    bundle.png_bytes = Some(png_bytes);
                }
                CopyMode::Original => {
                    // 智能复制：同时写入 PNG + CF_DIBV5 + CF_HDROP + 路径文本
                    let png_bytes = std::fs::read(&file_path)?;
                    let (w, h, rgba) =
                        decode_png_bytes_checked(&png_bytes, DEFAULT_MAX_IMAGE_PIXELS)?;
                    bundle.dibv5_bytes = Some(encode_rgba_to_dibv5(w, h, &rgba)?);
                    bundle.png_bytes = Some(png_bytes);
                    bundle.files = vec![file_path.clone()];
                    bundle.text = Some(Zeroizing::new(file_path));
                }
            }
        }
        _ => {
            let text_opt = resolve_payload_text(db, memory_secrets, item_id, PayloadFormat::Text)?;
            let Some(text) = text_opt else {
                return Err(AppError::NotFound("条目文本载荷不可用（可能已随重启清空）".to_string()));
            };
            match mode {
                CopyMode::Redacted => {
                    let rules = db.list_enabled_redact_rules().unwrap_or_default();
                    let result = inspect_and_redact(&text, &rules);
                    bundle.text = Some(Zeroizing::new(result.redacted_text));
                }
                CopyMode::PlainText => {
                    bundle.text = Some(text);
                }
                _ => {
                    bundle.text = Some(text);
                    bundle.html =
                        resolve_payload_text(db, memory_secrets, item_id, PayloadFormat::Html)?;
                    bundle.rtf =
                        resolve_payload_text(db, memory_secrets, item_id, PayloadFormat::Rtf)?;
                }
            }
        }
    }

    Ok(bundle)
}

/// 将条目按指定 CopyMode 安全写入系统剪贴板并记录使用次数（敏感原文不离开 Rust 层）
pub fn write_clip_item_to_clipboard(
    db: &Database,
    memory_secrets: &MemorySecretStore,
    item_id: &str,
    mode: CopyMode,
    last_self_seq: &AtomicU32,
) -> Result<(), AppError> {
    let bundle = build_bundle_for_item(db, memory_secrets, item_id, mode)?;
    let formats = ClipboardFormats::register()?;
    let _ = write_bundle(&bundle, &formats, last_self_seq)?;
    db.record_item_used(item_id, now_epoch_ms())?;
    tracing::info!(item_id = %item_id, copy_mode = ?mode, "已安全写入剪贴板（带防回环标记）");
    Ok(())
}

/// 将原始 PNG 字节安全写入剪贴板（同时附带 CF_DIBV5 与防回环私有标记，不生成新条目）
pub fn write_raw_png_to_clipboard(
    png_bytes: &[u8],
    last_self_seq: &AtomicU32,
) -> Result<(u32, u32), AppError> {
    let (width, height, rgba) = decode_png_bytes_checked(png_bytes, DEFAULT_MAX_IMAGE_PIXELS)?;
    let dibv5 = encode_rgba_to_dibv5(width, height, &rgba)?;
    let bundle = ClipboardWriteBundle {
        png_bytes: Some(png_bytes.to_vec()),
        dibv5_bytes: Some(dibv5),
        ..Default::default()
    };
    let formats = ClipboardFormats::register()?;
    let _ = write_bundle(&bundle, &formats, last_self_seq)?;
    tracing::info!(width, height, "已直接复制编辑后的 PNG 到剪贴板（带防回环标记）");
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::image_store::decode_dib_to_rgba;
    use crate::db::models::{compute_content_hash, NewClipItemInput, NewClipPayloadInput, StorageMode};
    use std::collections::HashMap;

    #[test]
    fn test_dibv5_encode_and_decode_roundtrip() {
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255,
            0, 0, 255, 255, 120, 130, 140, 255,
        ];
        let dib = encode_rgba_to_dibv5(2, 2, &rgba).expect("编码 DIBV5");
        assert_eq!(dib.len(), 124 + 16);
        let (w, h, decoded) = decode_dib_to_rgba(&dib, DEFAULT_MAX_IMAGE_PIXELS).expect("解码");
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, rgba);
    }

    #[test]
    fn test_dropfiles_bytes_utf16_chinese_paths() {
        let paths = vec!["C:\\Temp\\a.png".to_string(), "D:\\资料\\截图.png".to_string()];
        let buf = build_dropfiles_bytes(&paths);
        let header_size = std::mem::size_of::<DROPFILES>();
        let offset = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        assert_eq!(offset, header_size);
        // 末尾必须以 UTF-16 双空结尾（4 个零字节：最后一个路径结尾 + 列表结束）
        assert!(buf.ends_with(&[0, 0, 0, 0]));
    }

    #[test]
    fn test_copy_modes_and_redacted_isolation() {
        let db = Database::open_in_memory().expect("建库");
        let memory = MemorySecretStore::new();
        let raw_secret = "token=sk-1234567890abcdefghijklmnop mail=alice@example.com";

        let input = NewClipItemInput {
            content_type: ContentType::Text,
            feature_tags: vec!["rich".to_string(), "sensitive".to_string()],
            preview_text: Some("masked".to_string()),
            content_hash: compute_content_hash(raw_secret.as_bytes()),
            source_app: Some("Code.exe".to_string()),
            source_title: None,
            has_sensitive: true,
            sensitive_tags: vec!["cloud_key".to_string(), "email".to_string()],
            storage_mode: StorageMode::Memory,
            created_at: 100,
            payloads: vec![
                NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: None,
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(raw_secret.len() as i64),
                    width: None,
                    height: None,
                },
                NewClipPayloadInput {
                    format: PayloadFormat::Html,
                    data_text: None,
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(12),
                    width: None,
                    height: None,
                },
            ],
        };
        let outcome = db.insert_or_bump_clip(input).expect("入库");
        let mut map = HashMap::new();
        map.insert(PayloadFormat::Text, Zeroizing::new(raw_secret.to_string()));
        map.insert(
            PayloadFormat::Html,
            Zeroizing::new("<b>secret</b>".to_string()),
        );
        memory.put_item_payloads(&outcome.item_id, map);

        let orig = build_bundle_for_item(&db, &memory, &outcome.item_id, CopyMode::Original)
            .expect("Original");
        assert_eq!(orig.text.as_deref().map(String::as_str), Some(raw_secret));
        assert!(orig.html.is_some());

        let plain = build_bundle_for_item(&db, &memory, &outcome.item_id, CopyMode::PlainText)
            .expect("PlainText");
        assert_eq!(plain.text.as_deref().map(String::as_str), Some(raw_secret));
        assert!(plain.html.is_none());

        let redacted = build_bundle_for_item(&db, &memory, &outcome.item_id, CopyMode::Redacted)
            .expect("Redacted");
        let safe_text = redacted.text.expect("应有脱敏文本");
        assert!(!safe_text.contains("1234567890abcdefghijkl"));
        assert!(!safe_text.contains("alice@example.com"));
        assert!(redacted.html.is_none());
    }

    #[test]
    fn test_phase1_100_copies_dedup_and_eviction() {
        let db = Database::open_in_memory().expect("建库");
        let memory = MemorySecretStore::new();

        // 连续模拟 100 次混合复制（仅 60 个唯一内容 + 40 次重复），每第 5 条为仅内存敏感条目
        for i in 0..100i64 {
            let key_idx = i % 60;
            let is_sensitive = key_idx % 5 == 0;
            let text = format!("copy_payload_{key_idx}");
            let input = NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: Vec::new(),
                preview_text: Some(if is_sensitive {
                    "masked".to_string()
                } else {
                    text.clone()
                }),
                content_hash: compute_content_hash(text.as_bytes()),
                source_app: Some("Code.exe".to_string()),
                source_title: None,
                has_sensitive: is_sensitive,
                sensitive_tags: if is_sensitive {
                    vec!["generic_token".to_string()]
                } else {
                    Vec::new()
                },
                storage_mode: if is_sensitive {
                    StorageMode::Memory
                } else {
                    StorageMode::Plain
                },
                created_at: 1000 + i,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: if is_sensitive { None } else { Some(text.clone()) },
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(text.len() as i64),
                    width: None,
                    height: None,
                }],
            };

            let outcome = db.insert_or_bump_clip(input).expect("入库");
            if !outcome.evicted_ids.is_empty() {
                memory.remove_ids(&outcome.evicted_ids);
            }
            if is_sensitive {
                let mut m = HashMap::new();
                m.insert(PayloadFormat::Text, Zeroizing::new(text));
                memory.put_item_payloads(&outcome.item_id, m);
            }
        }

        let (q_count, _) = db.count_zones().expect("统计");
        assert_eq!(q_count, 30);

        let items = db.list_items(None, None).expect("查询");
        let sensitive_in_db = items.iter().filter(|item| item.has_sensitive).count();
        assert_eq!(memory.len(), sensitive_in_db);
    }
}
