//! 剪贴板多格式读取、系统排除标记检测、黑名单匹配与退避重试（基于 Phase 0.4 结论）

use crate::error::AppError;
use std::path::Path;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

pub const CF_UNICODETEXT: u32 = 13;
pub const CF_DIB: u32 = 8;
pub const CF_DIBV5: u32 = 17;
pub const CF_HDROP: u32 = 15;

/// 默认单条文本上限（2 MB）
pub const DEFAULT_MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
/// 默认剪贴板打开退避总超时（500 ms）
pub const DEFAULT_OPEN_TIMEOUT_MS: u64 = 500;
/// 卡片摘要最大字符数
const PREVIEW_MAX_CHARS: usize = 240;

/// 预注册自定义剪贴板格式 ID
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
    pub fn register() -> Result<Self, AppError> {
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
                return Err(AppError::Clipboard(
                    "RegisterClipboardFormatW 注册自定义格式失败".to_string(),
                ));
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

/// 原始图片载荷（按 PNG 优先，否则 DIB）
#[derive(Debug, Clone)]
pub enum RawImageData {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

/// 一次完整读取到的原始多格式剪贴板数据
#[derive(Debug, Clone, Default)]
pub struct RawClipboardData {
    pub text: Option<String>,
    pub text_truncated: bool,
    pub html: Option<String>,
    pub rtf: Option<String>,
    pub image: Option<RawImageData>,
    pub files: Vec<String>,
}

/// 读取剪贴板的判定结果
#[derive(Debug, Clone)]
pub enum ReadOutcome {
    SuppressedInternal,
    SkippedExcluded(&'static str),
    Empty,
    Data(RawClipboardData),
}

/// 判定 CanIncludeInClipboardHistory DWORD 是否要求跳过
pub fn should_skip_by_history_flag(flag: Option<u32>) -> bool {
    matches!(flag, Some(0))
}

/// 判定来源进程（owner 或 foreground）是否命中黑名单（忽略大小写）
pub fn is_process_blacklisted(
    owner: Option<&str>,
    foreground: Option<&str>,
    blacklist: &[String],
) -> bool {
    blacklist.iter().any(|entry| {
        let target = entry.trim();
        if target.is_empty() {
            return false;
        }
        owner.is_some_and(|p| p.eq_ignore_ascii_case(target))
            || foreground.is_some_and(|p| p.eq_ignore_ascii_case(target))
    })
}

/// 选择最终记录的来源进程名（owner 优先，为空时回退 foreground）
pub fn pick_source_process(owner: Option<&str>, foreground: Option<&str>) -> Option<String> {
    owner
        .filter(|s| !s.is_empty())
        .or_else(|| foreground.filter(|s| !s.is_empty()))
        .map(str::to_string)
}

/// 从完整可执行文件路径提取文件名
pub fn file_name_from_path(full_path: &str) -> String {
    Path::new(full_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| full_path.to_string())
}

/// 在 UTF-8 字符边界安全截断文本（绝不拆坏中文等多字节字符）
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

/// 生成最多 3 行、紧凑可读的卡片摘要文本
pub fn build_preview_text(text: &str) -> String {
    let lines: Vec<&str> = text.lines().take(3).collect();
    let joined = if lines.is_empty() {
        text.to_string()
    } else {
        lines.join("\n")
    };
    let char_count = joined.chars().count();
    if char_count <= PREVIEW_MAX_CHARS {
        joined
    } else {
        let mut cut: String = joined.chars().take(PREVIEW_MAX_CHARS).collect();
        cut.push('…');
        cut
    }
}

/// 退避重试打开系统剪贴板
pub fn open_clipboard_with_retry(owner: Option<HWND>, max_wait_ms: u64) -> Result<(), AppError> {
    let started = Instant::now();
    let deadline = Duration::from_millis(max_wait_ms);
    let backoff_steps = [20u64, 40, 80, 100];
    let mut attempt = 0usize;

    loop {
        if unsafe { OpenClipboard(owner.unwrap_or_default()).is_ok() } {
            return Ok(());
        }
        let elapsed = started.elapsed();
        if elapsed >= deadline {
            return Err(AppError::Clipboard("OpenClipboard 重试超时".to_string()));
        }
        let step_ms = backoff_steps.get(attempt).copied().unwrap_or(100);
        attempt += 1;
        let remain = deadline.saturating_sub(elapsed);
        std::thread::sleep(Duration::from_millis(step_ms).min(remain));
    }
}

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

unsafe fn read_unicode_text() -> Option<String> {
    let raw = read_format_bytes(CF_UNICODETEXT)?;
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

unsafe fn read_lossy_utf8_format(format: u32) -> Option<String> {
    let mut raw = read_format_bytes(format)?;
    if let Some(pos) = raw.iter().position(|&b| b == 0) {
        raw.truncate(pos);
    }
    if raw.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&raw).to_string())
}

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

/// 读取当前剪贴板全部可用格式（遵循防回环、排除标记与大小限制）
pub fn read_clipboard_payload(
    formats: &ClipboardFormats,
    max_wait_ms: u64,
    max_text_bytes: usize,
) -> Result<ReadOutcome, AppError> {
    open_clipboard_with_retry(None, max_wait_ms)?;

    let outcome = unsafe {
        // 1. 自写回环标记（主力防回环机制）
        if IsClipboardFormatAvailable(formats.shelfclip_internal).is_ok() {
            ReadOutcome::SuppressedInternal
        } else if IsClipboardFormatAvailable(formats.exclude_monitor).is_ok() {
            // 2. 系统标准排除格式（优先级高于进程黑名单）
            ReadOutcome::SkippedExcluded("ExcludeClipboardContentFromMonitorProcessing")
        } else if IsClipboardFormatAvailable(formats.viewer_ignore).is_ok() {
            ReadOutcome::SkippedExcluded("Clipboard Viewer Ignore")
        } else {
            let history_flag = read_format_bytes(formats.can_include_history).and_then(|bytes| {
                if bytes.len() >= 4 {
                    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
                } else {
                    None
                }
            });
            if should_skip_by_history_flag(history_flag) {
                ReadOutcome::SkippedExcluded("CanIncludeInClipboardHistory=0")
            } else {
                // 3. 采集多格式载荷
                let files = read_hdrop_files();

                // 图片优先 PNG，其次 CF_DIBV5 / CF_DIB（仅在无文件列表或含图片时读取）
                let image = if let Some(png) = read_format_bytes(formats.png_format) {
                    Some(RawImageData::Png(png))
                } else if let Some(dib_v5) = read_format_bytes(CF_DIBV5) {
                    Some(RawImageData::Dib(dib_v5))
                } else {
                    read_format_bytes(CF_DIB).map(RawImageData::Dib)
                };

                let mut text_truncated = false;
                let text = read_unicode_text().and_then(|raw| {
                    if raw.is_empty() {
                        None
                    } else {
                        let (safe, truncated) = truncate_utf8_bytes(&raw, max_text_bytes);
                        text_truncated = truncated;
                        Some(safe)
                    }
                });

                let html = read_lossy_utf8_format(formats.html_format).map(|raw| {
                    let (safe, _) = truncate_utf8_bytes(&raw, max_text_bytes);
                    safe
                });
                let rtf = read_lossy_utf8_format(formats.rtf_format).map(|raw| {
                    let (safe, _) = truncate_utf8_bytes(&raw, max_text_bytes);
                    safe
                });

                if files.is_empty()
                    && image.is_none()
                    && text.is_none()
                    && html.is_none()
                    && rtf.is_none()
                {
                    ReadOutcome::Empty
                } else {
                    ReadOutcome::Data(RawClipboardData {
                        text,
                        text_truncated,
                        html,
                        rtf,
                        image,
                        files,
                    })
                }
            }
        }
    };

    unsafe {
        let _ = CloseClipboard();
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_truncate_utf8_preserves_multibyte_chars() {
        let sample = "你好世界ShelfClip";
        // "你" 占 3 字节，"好" 占 3 字节；上限 7 字节必须安全回退到 6 字节
        let (cut, truncated) = truncate_utf8_bytes(sample, 7);
        assert!(truncated);
        assert_eq!(cut, "你好");

        let (full, not_truncated) = truncate_utf8_bytes(sample, 100);
        assert!(!not_truncated);
        assert_eq!(full, sample);
    }

    #[test]
    fn test_history_flag_rules() {
        assert!(should_skip_by_history_flag(Some(0)));
        assert!(!should_skip_by_history_flag(Some(1)));
        assert!(!should_skip_by_history_flag(None));
    }

    #[test]
    fn test_blacklist_case_insensitive_owner_and_foreground() {
        let list = vec!["KeePass.exe".to_string(), "Bitwarden.exe".to_string()];
        assert!(is_process_blacklisted(Some("keepass.exe"), Some("chrome.exe"), &list));
        assert!(is_process_blacklisted(None, Some("BITWARDEN.EXE"), &list));
        assert!(!is_process_blacklisted(Some("code.exe"), Some("chrome.exe"), &list));
    }

    #[test]
    fn test_build_preview_limits_lines_and_length() {
        let multiline = "L1\nL2\nL3\nL4\nL5";
        assert_eq!(build_preview_text(multiline), "L1\nL2\nL3");

        let long_line = "字".repeat(300);
        let preview = build_preview_text(&long_line);
        assert!(preview.ends_with('…'));
        assert!(preview.chars().count() <= PREVIEW_MAX_CHARS + 1);
    }

    #[test]
    fn test_pick_source_process() {
        assert_eq!(
            pick_source_process(Some("chrome.exe"), Some("code.exe")).as_deref(),
            Some("chrome.exe")
        );
        assert_eq!(
            pick_source_process(None, Some("code.exe")).as_deref(),
            Some("code.exe")
        );
        assert_eq!(pick_source_process(None, None), None);
    }
}
