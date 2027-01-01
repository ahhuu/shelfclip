//! 本地按天滚动日志初始化与过期清理模块
//!
//! 隐私安全红线（规格书 §8）：
//! **严禁向任何日志事件写入剪贴板正文、敏感文本原文或用户私钥内容。**
//! 日志仅允许记录事件类型、内容长度、来源进程名与错误码等脱敏元数据。

use crate::error::AppError;
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, SystemTime};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

/// 日志默认保留天数
pub const LOG_RETENTION_DAYS: u64 = 7;

/// 日志文件名前缀
const LOG_FILE_PREFIX: &str = "shelfclip.log";

/// 清理超过 keep_days 天的旧日志文件（返回实际删除的文件数）
pub fn cleanup_old_logs(logs_dir: &Path, keep_days: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return 0;
    };
    let max_age = Duration::from_secs(keep_days.saturating_mul(24 * 60 * 60));
    let now = SystemTime::now();
    let mut removed_count = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        if !file_name.starts_with(LOG_FILE_PREFIX) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified_at) = metadata.modified() else {
            continue;
        };
        let Ok(age) = now.duration_since(modified_at) else {
            continue;
        };
        if age > max_age && std::fs::remove_file(&path).is_ok() {
            removed_count += 1;
        }
    }

    removed_count
}

/// 安装全局 Panic 捕获钩子（仅记录线程名、位置与错误摘要，绝不记录剪贴板正文）
pub fn install_panic_hook() {
    static INSTALL_ONCE: Once = Once::new();
    INSTALL_ONCE.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread_name = std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_string();
            let location = info
                .location()
                .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
                .unwrap_or_else(|| "unknown".to_string());
            let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "panic".to_string()
            };
            tracing::error!(
                thread = %thread_name,
                location = %location,
                panic_message = %message,
                "捕获未处理 Panic"
            );
            prev_hook(info);
        }));
    });
}

/// 初始化按天滚动的本地非阻塞日志系统
///
/// 调用方必须持有返回的 `WorkerGuard` 直至进程退出，以确保缓冲日志完整刷盘。
pub fn init_logging(logs_dir: &Path) -> Result<WorkerGuard, AppError> {
    std::fs::create_dir_all(logs_dir)?;
    let _ = cleanup_old_logs(logs_dir, LOG_RETENTION_DAYS);

    let file_appender = tracing_appender::rolling::daily(logs_dir, LOG_FILE_PREFIX);
    let (non_blocking_writer, guard) = tracing_appender::non_blocking(file_appender);

    let env_filter = EnvFilter::try_from_env("SHELFCLIP_LOG")
        .or_else(|_| EnvFilter::try_new("info"))
        .map_err(|err| AppError::LoggingInit(err.to_string()))?;

    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_ansi(false)
        .with_target(true)
        .with_writer(non_blocking_writer)
        .try_init()
        .map_err(|err| AppError::LoggingInit(err.to_string()))?;

    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cleanup_old_logs_keeps_recent_files() {
        let unique = format!(
            "shelfclip_logs_test_{}",
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let temp_dir = std::env::temp_dir().join(unique);
        assert!(std::fs::create_dir_all(&temp_dir).is_ok());

        let fresh_log = temp_dir.join("shelfclip.log.2026-12-30");
        let unrelated_file = temp_dir.join("notes.txt");
        assert!(std::fs::write(&fresh_log, "ok").is_ok());
        assert!(std::fs::write(&unrelated_file, "keep").is_ok());

        // 新鲜文件与无关文件不应被清理
        let removed = cleanup_old_logs(&temp_dir, LOG_RETENTION_DAYS);
        assert_eq!(removed, 0);
        assert!(fresh_log.exists());
        assert!(unrelated_file.exists());

        // keep_days = 0 时仅删除匹配前缀的日志文件，不误删无关文件
        std::thread::sleep(Duration::from_millis(20));
        let removed_zero = cleanup_old_logs(&temp_dir, 0);
        assert_eq!(removed_zero, 1);
        assert!(!fresh_log.exists());
        assert!(unrelated_file.exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
