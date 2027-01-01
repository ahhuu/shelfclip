//! Spike 0.3 统一错误定义

use thiserror::Error;

/// WGC 抓拍与图像处理错误
#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("WinRT/Win32 调用失败: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("目标窗口开启了显示保护（DisplayAffinity={0}），禁止截图")]
    ProtectedWindow(u32),
    #[error("抓拍首帧等待超时（{0} ms）")]
    FrameTimeout(u64),
    #[error("图像尺寸无效: {0}x{1}")]
    InvalidDimensions(u32, u32),
    #[error("图像编码失败: {0}")]
    Image(#[from] image::ImageError),
    #[error("IO 失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 序列化失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}
