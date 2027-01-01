//! Spike 0.2 统一领域错误定义

use serde::Serialize;
use thiserror::Error;

/// Spike 0.2 错误类型：统一转为前端可读字符串，避免非测试代码 panic
#[derive(Debug, Error)]
pub enum SpikeError {
    #[error("当前未捕获到有效的目标窗口")]
    NoTargetWindow,
    #[error("未找到主窗口")]
    MainWindowNotFound,
    #[error("Tauri 操作失败: {0}")]
    Tauri(#[from] tauri::Error),
    #[error("剪贴板操作失败: {0}")]
    Clipboard(String),
    #[error("Win32 调用失败: {0}")]
    Win32(String),
    #[error("IO 读写失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 序列化失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("共享状态锁异常")]
    StatePoisoned,
}

impl Serialize for SpikeError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}
