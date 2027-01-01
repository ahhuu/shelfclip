//! ShelfClip 统一领域错误定义
//!
//! 所有错误在 IPC 边界序列化为 `{ code, message }`，便于前端统一展示与处理。

use serde::Serialize;
use thiserror::Error;

/// 应用领域错误
#[derive(Debug, Error)]
pub enum AppError {
    #[error("本地路径解析失败: {0}")]
    PathResolve(String),
    #[error("目录或文件 IO 失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("数据库操作失败: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("剪贴板操作失败: {0}")]
    Clipboard(String),
    #[error("图像处理失败: {0}")]
    Image(#[from] image::ImageError),
    #[error("加密或解密失败: {0}")]
    Crypto(String),
    #[error("日志系统初始化失败: {0}")]
    LoggingInit(String),
    #[error("Tauri 运行时错误: {0}")]
    Tauri(#[from] tauri::Error),
    #[error("Pin 钉选区已达上限（{0} 条）")]
    PinLimitReached(usize),
    #[error("内置规则受保护，不可删除: {0}")]
    RuleProtected(String),
    #[error("未找到指定记录: {0}")]
    NotFound(String),
    #[error("参数无效: {0}")]
    InvalidArgument(String),
    #[error("共享状态锁异常")]
    StatePoisoned,
}

/// 暴露给前端的可序列化错误结构
#[derive(Debug, Clone, Serialize)]
pub struct SerializableError {
    pub code: &'static str,
    pub message: String,
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::PathResolve(_) => "PATH_RESOLVE_ERROR",
            Self::Io(_) => "IO_ERROR",
            Self::Database(_) => "DATABASE_ERROR",
            Self::Clipboard(_) => "CLIPBOARD_ERROR",
            Self::Image(_) => "IMAGE_ERROR",
            Self::Crypto(_) => "CRYPTO_ERROR",
            Self::LoggingInit(_) => "LOGGING_INIT_ERROR",
            Self::Tauri(_) => "TAURI_ERROR",
            Self::PinLimitReached(_) => "PIN_LIMIT_REACHED",
            Self::RuleProtected(_) => "RULE_PROTECTED",
            Self::NotFound(_) => "NOT_FOUND",
            Self::InvalidArgument(_) => "INVALID_ARGUMENT",
            Self::StatePoisoned => "STATE_POISONED",
        }
    }
}

impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        SerializableError {
            code: self.code(),
            message: self.to_string(),
        }
        .serialize(serializer)
    }
}
