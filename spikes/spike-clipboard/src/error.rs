//! Spike 0.4 统一错误定义

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("OpenClipboard 重试 {attempts} 次（耗时 {waited_ms:.2} ms）仍被占用")]
    OpenBusy { attempts: u32, waited_ms: f64 },
    #[error("Win32 剪贴板调用失败: {0}")]
    Win32(String),
    #[error("IO 失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 序列化失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}
