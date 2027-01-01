//! 剪贴板自定义格式注册、退避重试、多格式读取与测试写入工具

use crate::error::ClipboardError;
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

pub const CF_UNICODETEXT: u32 = 13;
pub const CF_DIB: u32 = 8;
pub const CF_DIBV5: u32 = 17;
pub const CF_HDROP: u32 = 15;

/// 预注册的自定义剪贴板格式 ID 集合
#[derive(Debug, Clone, Copy)]
pub struct ClipboardFormats {
    pub exclude_monitor: u32,
    pub can_include_history: u32,
    pub viewer_ignore: u32,
    pub shelfclip_internal: u32,
    pub html_format: u32,
    pub rtf_format: u32,
    pub png_format: u32,
}

impl ClipboardFormats {
    pub fn register() -> Result<Self, ClipboardError> {
        unsafe {
            let exclude_monitor =
                RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
            let can_include_history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
            let viewer_ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
            let shelfclip_internal = RegisterClipboardFormatW(w!("ShelfClip.Internal"));
            let html_format = RegisterClipboardFormatW(w!("HTML Format"));
            let rtf_format = RegisterClipboardFormatW(w!("Rich Text Format"));
            let png_format = RegisterClipboardFormatW(w!("PNG"));

            if exclude_monitor == 0
                || can_include_history == 0
                || viewer_ignore == 0
                || shelfclip_internal == 0
                || html_format == 0
                || rtf_format == 0
                || png_format == 0
            {
                return Err(ClipboardError::Win32("RegisterClipboardFormatW 返回 0".to_string()));
            }

            Ok(Self {
                exclude_monitor,
                can_include_history,
                viewer_ignore,
                shelfclip_internal,
                html_format,
                rtf_format,
                png_format,
            })
        }
    }
}

/// 剪贴板读取结果状态
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotDisposition {
    Captured,
    SkippedExcluded,
    SuppressedInternal,
}

/// 单次剪贴板多格式快照
#[derive(Debug, Clone, Serialize)]
pub struct ClipboardSnapshot {
    pub disposition: SnapshotDisposition,
    pub reason: Option<String>,
    pub open_attempts: u32,
    pub open_wait_ms: f64,
    pub text_preview: Option<String>,
    pub text_bytes: usize,
    pub html_bytes: usize,
    pub rtf_bytes: usize,
    pub png_bytes: usize,
    pub dib_bytes: usize,
    pub files: Vec<String>,
    pub formats_present: Vec<String>,
}

/// 判定 CanIncludeInClipboardHistory DWORD 是否要求跳过采集
pub fn should_skip_by_history_flag(flag: Option<u32>) -> bool {
    matches!(flag, Some(0))
}

/// 构造 CF_HDROP 所需的 DROPFILES + UTF-16 双空结尾字节流
pub fn build_dropfiles_bytes(paths: &[&str]) -> Vec<u8> {
    let header_size = std::mem::size_of::<DROPFILES>();
    let header = DROPFILES {
        pFiles: header_size as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: windows::Win32::Foundation::FALSE,
        fWide: windows::Win32::Foundation::TRUE,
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
    // 末尾额外双字节 0 作为文件列表结束符
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload
}

/// 从内存中的 DROPFILES 缓冲区解析文件路径列表（供单元测试与校验）
#[cfg(test)]
pub fn parse_dropfiles_wide(buffer: &[u8]) -> Vec<String> {
    let header_size = std::mem::size_of::<DROPFILES>();
    if buffer.len() < header_size {
        return Vec::new();
    }
    let offset = u32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]) as usize;
    if offset >= buffer.len() {
        return Vec::new();
    }
    let data = &buffer[offset..];
    let units: Vec<u16> = data
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();

    let mut paths = Vec::new();
    let mut start = 0usize;
    while start < units.len() {
        if units[start] == 0 {
            break;
        }
        if let Some(rel_end) = units[start..].iter().position(|&u| u == 0) {
            let s = String::from_utf16_lossy(&units[start..start + rel_end]);
            paths.push(s);
            start += rel_end + 1;
        } else {
            break;
        }
    }
    paths
}

/// 使用指数退避重试打开系统剪贴板（总超时 max_wait_ms）
pub fn open_clipboard_with_retry(
    owner: Option<HWND>,
    max_wait_ms: u64,
) -> Result<(u32, f64), ClipboardError> {
    let started = Instant::now();
    let deadline = Duration::from_millis(max_wait_ms);
    let backoff_steps = [20u64, 40, 80, 100];
    let mut attempts = 0u32;

    loop {
        attempts += 1;
        if unsafe { OpenClipboard(owner.unwrap_or_default()).is_ok() } {
            let waited_ms = (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
            return Ok((attempts, waited_ms));
        }

        let elapsed = started.elapsed();
        if elapsed >= deadline {
            let waited_ms = (elapsed.as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
            return Err(ClipboardError::OpenBusy {
                attempts,
                waited_ms,
            });
        }

        let step_ms = backoff_steps
            .get((attempts - 1) as usize)
            .copied()
            .unwrap_or(100);
        let remain = deadline.saturating_sub(elapsed);
        std::thread::sleep(Duration::from_millis(step_ms).min(remain));
    }
}

/// 在已打开剪贴板前提下读取指定格式的原始字节
unsafe fn read_format_bytes(format: u32) -> Option<Vec<u8>> {
    if IsClipboardFormatAvailable(format).is_err() {
        return None;
    }
    let handle = GetClipboardData(format).ok()?;
    if handle.0.is_null() {
        return None;
    }
    let hglobal = HGLOBAL(handle.0);
    let size = GlobalSize(hglobal);
    if size == 0 {
        return None;
    }
    let ptr = GlobalLock(hglobal);
    if ptr.is_null() {
        return None;
    }
    let data = std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
    let _ = GlobalUnlock(hglobal);
    Some(data)
}

/// 在已打开剪贴板前提下读取 CF_UNICODETEXT
unsafe fn read_unicode_text() -> Option<(String, usize)> {
    let raw = read_format_bytes(CF_UNICODETEXT)?;
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .take_while(|&u| u != 0)
        .collect();
    let text = String::from_utf16_lossy(&units);
    let len = text.len();
    Some((text, len))
}

/// 在已打开剪贴板前提下读取 CF_HDROP 文件列表
unsafe fn read_hdrop_files() -> Vec<String> {
    if IsClipboardFormatAvailable(CF_HDROP).is_err() {
        return Vec::new();
    }
    let Ok(handle) = GetClipboardData(CF_HDROP) else {
        return Vec::new();
    };
    if handle.0.is_null() {
        return Vec::new();
    }
    let hdrop = HDROP(handle.0);
    let count = DragQueryFileW(hdrop, u32::MAX, None);
    let mut files = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let len = DragQueryFileW(hdrop, idx, None);
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = DragQueryFileW(hdrop, idx, Some(&mut buf));
        if copied > 0 {
            files.push(String::from_utf16_lossy(&buf[..copied as usize]));
        }
    }
    files
}

/// 打开并读取剪贴板完整快照（先检查排除标记与自写标记，再按优先级读载荷）
pub fn read_clipboard_snapshot(
    formats: &ClipboardFormats,
    max_wait_ms: u64,
) -> Result<ClipboardSnapshot, ClipboardError> {
    let (open_attempts, open_wait_ms) = open_clipboard_with_retry(None, max_wait_ms)?;

    let snapshot = unsafe {
        let mut present = Vec::new();

        // 1. 优先检查自写回环私有格式
        if IsClipboardFormatAvailable(formats.shelfclip_internal).is_ok() {
            let _ = CloseClipboard();
            return Ok(ClipboardSnapshot {
                disposition: SnapshotDisposition::SuppressedInternal,
                reason: Some("命中 ShelfClip.Internal 自写标记".to_string()),
                open_attempts,
                open_wait_ms,
                text_preview: None,
                text_bytes: 0,
                html_bytes: 0,
                rtf_bytes: 0,
                png_bytes: 0,
                dib_bytes: 0,
                files: Vec::new(),
                formats_present: vec!["ShelfClip.Internal".to_string()],
            });
        }

        // 2. 检查系统标准排除标记
        if IsClipboardFormatAvailable(formats.exclude_monitor).is_ok() {
            let _ = CloseClipboard();
            return Ok(ClipboardSnapshot {
                disposition: SnapshotDisposition::SkippedExcluded,
                reason: Some("ExcludeClipboardContentFromMonitorProcessing".to_string()),
                open_attempts,
                open_wait_ms,
                text_preview: None,
                text_bytes: 0,
                html_bytes: 0,
                rtf_bytes: 0,
                png_bytes: 0,
                dib_bytes: 0,
                files: Vec::new(),
                formats_present: vec!["ExcludeClipboardContentFromMonitorProcessing".to_string()],
            });
        }
        if IsClipboardFormatAvailable(formats.viewer_ignore).is_ok() {
            let _ = CloseClipboard();
            return Ok(ClipboardSnapshot {
                disposition: SnapshotDisposition::SkippedExcluded,
                reason: Some("Clipboard Viewer Ignore".to_string()),
                open_attempts,
                open_wait_ms,
                text_preview: None,
                text_bytes: 0,
                html_bytes: 0,
                rtf_bytes: 0,
                png_bytes: 0,
                dib_bytes: 0,
                files: Vec::new(),
                formats_present: vec!["Clipboard Viewer Ignore".to_string()],
            });
        }
        let history_flag = read_format_bytes(formats.can_include_history).and_then(|bytes| {
            if bytes.len() >= 4 {
                Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            } else {
                None
            }
        });
        if should_skip_by_history_flag(history_flag) {
            let _ = CloseClipboard();
            return Ok(ClipboardSnapshot {
                disposition: SnapshotDisposition::SkippedExcluded,
                reason: Some("CanIncludeInClipboardHistory=0".to_string()),
                open_attempts,
                open_wait_ms,
                text_preview: None,
                text_bytes: 0,
                html_bytes: 0,
                rtf_bytes: 0,
                png_bytes: 0,
                dib_bytes: 0,
                files: Vec::new(),
                formats_present: vec!["CanIncludeInClipboardHistory(0)".to_string()],
            });
        }

        // 3. 读取多格式载荷
        let mut text_preview = None;
        let mut text_bytes = 0usize;
        if let Some((text, len)) = read_unicode_text() {
            text_bytes = len;
            let preview: String = text.chars().take(80).collect();
            text_preview = Some(preview);
            present.push("CF_UNICODETEXT".to_string());
        }

        let html_bytes = read_format_bytes(formats.html_format)
            .map(|b| {
                present.push("HTML Format".to_string());
                b.len()
            })
            .unwrap_or(0);

        let rtf_bytes = read_format_bytes(formats.rtf_format)
            .map(|b| {
                present.push("Rich Text Format".to_string());
                b.len()
            })
            .unwrap_or(0);

        let png_bytes = read_format_bytes(formats.png_format)
            .map(|b| {
                present.push("PNG".to_string());
                b.len()
            })
            .unwrap_or(0);

        let dib_bytes = read_format_bytes(CF_DIBV5)
            .or_else(|| read_format_bytes(CF_DIB))
            .map(|b| {
                present.push("CF_DIB/V5".to_string());
                b.len()
            })
            .unwrap_or(0);

        let files = read_hdrop_files();
        if !files.is_empty() {
            present.push("CF_HDROP".to_string());
        }

        ClipboardSnapshot {
            disposition: SnapshotDisposition::Captured,
            reason: None,
            open_attempts,
            open_wait_ms,
            text_preview,
            text_bytes,
            html_bytes,
            rtf_bytes,
            png_bytes,
            dib_bytes,
            files,
            formats_present: present,
        }
    };

    unsafe {
        let _ = CloseClipboard();
    }
    Ok(snapshot)
}

/// 将原始字节写入已打开的剪贴板指定格式
unsafe fn set_raw_format(format: u32, data: &[u8]) -> Result<(), ClipboardError> {
    let alloc_len = data.len().max(1);
    let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, alloc_len)
        .map_err(|err| ClipboardError::Win32(format!("GlobalAlloc 失败: {err}")))?;
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let _ = GlobalFree(hmem);
        return Err(ClipboardError::Win32("GlobalLock 返回空指针".to_string()));
    }
    if !data.is_empty() {
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
    }
    let _ = GlobalUnlock(hmem);
    if let Err(err) = SetClipboardData(format, HANDLE(hmem.0)) {
        let _ = GlobalFree(hmem);
        return Err(ClipboardError::Win32(format!("SetClipboardData 失败: {err}")));
    }
    Ok(())
}

/// 备份当前剪贴板纯文本（避免测试污染用户剪贴板）
pub fn backup_unicode_text() -> Option<String> {
    if open_clipboard_with_retry(None, 300).is_err() {
        return None;
    }
    let result = unsafe { read_unicode_text().map(|(text, _)| text) };
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

/// 写入普通纯文本
pub fn write_plain_text(text: &str) -> Result<(), ClipboardError> {
    let utf16_bytes = encode_utf16_z(text);
    let _ = open_clipboard_with_retry(None, 500)?;
    let res = unsafe {
        EmptyClipboard()
            .map_err(|err| ClipboardError::Win32(format!("EmptyClipboard 失败: {err}")))
            .and_then(|()| set_raw_format(CF_UNICODETEXT, &utf16_bytes))
    };
    unsafe {
        let _ = CloseClipboard();
    }
    res
}

/// 写入带自写标记的文本并更新 last_self_seq（模拟 ShelfClip 自身粘贴/转换写入）
pub fn write_internal_text(
    text: &str,
    formats: &ClipboardFormats,
    last_self_seq: &AtomicU32,
) -> Result<u32, ClipboardError> {
    let utf16_bytes = encode_utf16_z(text);
    let _ = open_clipboard_with_retry(None, 500)?;
    let res = unsafe {
        EmptyClipboard()
            .map_err(|err| ClipboardError::Win32(format!("EmptyClipboard 失败: {err}")))
            .and_then(|()| set_raw_format(CF_UNICODETEXT, &utf16_bytes))
            .and_then(|()| set_raw_format(formats.shelfclip_internal, &1u32.to_le_bytes()))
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

/// 写入带指定排除标记的测试文本
pub fn write_text_with_marker(
    text: &str,
    marker_format: u32,
    marker_bytes: &[u8],
) -> Result<(), ClipboardError> {
    let utf16_bytes = encode_utf16_z(text);
    let _ = open_clipboard_with_retry(None, 500)?;
    let res = unsafe {
        EmptyClipboard()
            .map_err(|err| ClipboardError::Win32(format!("EmptyClipboard 失败: {err}")))
            .and_then(|()| set_raw_format(CF_UNICODETEXT, &utf16_bytes))
            .and_then(|()| set_raw_format(marker_format, marker_bytes))
    };
    unsafe {
        let _ = CloseClipboard();
    }
    res
}

/// 一次性写入文本 + HTML + PNG + CF_HDROP 多格式测试样本
pub fn write_multi_format_sample(
    formats: &ClipboardFormats,
    text: &str,
    html: &str,
    png_bytes: &[u8],
    files: &[&str],
) -> Result<(), ClipboardError> {
    let utf16_bytes = encode_utf16_z(text);
    let drop_bytes = build_dropfiles_bytes(files);
    let _ = open_clipboard_with_retry(None, 500)?;
    let res = unsafe {
        EmptyClipboard()
            .map_err(|err| ClipboardError::Win32(format!("EmptyClipboard 失败: {err}")))
            .and_then(|()| set_raw_format(CF_UNICODETEXT, &utf16_bytes))
            .and_then(|()| set_raw_format(formats.html_format, html.as_bytes()))
            .and_then(|()| set_raw_format(formats.png_format, png_bytes))
            .and_then(|()| set_raw_format(CF_HDROP, &drop_bytes))
    };
    unsafe {
        let _ = CloseClipboard();
    }
    res
}

fn encode_utf16_z(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// 构造最小合法 1x1 PNG 字节（用于多格式测试）
pub fn minimal_png_bytes() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

/// 选择来源进程名（owner 优先，为空或不可读时回退 foreground）
pub fn pick_source_process(owner: Option<&str>, foreground: Option<&str>) -> String {
    if let Some(name) = owner.filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    if let Some(name) = foreground.filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    "unknown".to_string()
}

/// 辅助：从可执行路径提取文件名
pub fn file_name_from_path(full_path: &str) -> String {
    Path::new(full_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| full_path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_history_flag_rules() {
        assert!(should_skip_by_history_flag(Some(0)));
        assert!(!should_skip_by_history_flag(Some(1)));
        assert!(!should_skip_by_history_flag(None));
    }

    #[test]
    fn test_dropfiles_roundtrip() {
        let inputs = ["C:\\Temp\\demo.png", "D:\\code\\中文文件.txt"];
        let buf = build_dropfiles_bytes(&inputs);
        let parsed = parse_dropfiles_wide(&buf);
        assert_eq!(parsed, inputs);
    }

    #[test]
    fn test_source_process_priority() {
        assert_eq!(
            pick_source_process(Some("chrome.exe"), Some("code.exe")),
            "chrome.exe"
        );
        assert_eq!(pick_source_process(None, Some("code.exe")), "code.exe");
        assert_eq!(pick_source_process(Some(""), Some("notepad.exe")), "notepad.exe");
        assert_eq!(pick_source_process(None, None), "unknown");
    }
}
