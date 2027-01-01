//! SQLite 数据模型、强类型枚举与哈希/时间工具

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// 记录所在分区
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    Queue,
    Pinned,
}

impl Zone {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Pinned => "pinned",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        if raw == "pinned" {
            Self::Pinned
        } else {
            Self::Queue
        }
    }
}

/// 剪贴板主类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    Text,
    Code,
    Log,
    Url,
    Color,
    Image,
    Files,
}

impl ContentType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Code => "code",
            Self::Log => "log",
            Self::Url => "url",
            Self::Color => "color",
            Self::Image => "image",
            Self::Files => "files",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "code" => Self::Code,
            "log" => Self::Log,
            "url" => Self::Url,
            "color" => Self::Color,
            "image" => Self::Image,
            "files" => Self::Files,
            _ => Self::Text,
        }
    }
}

/// 正文存储策略（严格对应规格书 §4.9）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    Plain,
    Memory,
    Dpapi,
}

impl StorageMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Memory => "memory",
            Self::Dpapi => "dpapi",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "memory" => Self::Memory,
            "dpapi" => Self::Dpapi,
            _ => Self::Plain,
        }
    }
}

/// 多格式载荷类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadFormat {
    Text,
    Html,
    Rtf,
    Image,
    Files,
}

impl PayloadFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Image => "image",
            Self::Files => "files",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "html" => Self::Html,
            "rtf" => Self::Rtf,
            "image" => Self::Image,
            "files" => Self::Files,
            _ => Self::Text,
        }
    }
}

/// 卡片列表项（仅含脱敏后摘要与元数据，**不含敏感原文**）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipItem {
    pub id: String,
    pub zone: Zone,
    pub content_type: ContentType,
    pub feature_tags: Vec<String>,
    pub preview_text: Option<String>,
    pub content_hash: String,
    pub source_app: Option<String>,
    pub source_title: Option<String>,
    pub has_sensitive: bool,
    pub sensitive_tags: Vec<String>,
    pub storage_mode: StorageMode,
    pub position: f64,
    pub consumed_at: Option<i64>,
    pub pin_expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub use_count: i64,
    pub created_at: i64,
    /// 图片缩略图路径（用于列表懒加载）
    pub thumb_path: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// 载荷记录（仅供 Rust 后端内部读写与安全边界使用）
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ClipPayload {
    pub item_id: String,
    pub format: PayloadFormat,
    pub data_text: Option<String>,
    pub file_path: Option<String>,
    pub thumb_path: Option<String>,
    pub byte_size: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// 新建载荷输入
#[derive(Debug, Clone)]
pub struct NewClipPayloadInput {
    pub format: PayloadFormat,
    pub data_text: Option<String>,
    pub file_path: Option<String>,
    pub thumb_path: Option<String>,
    pub byte_size: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// 新建条目输入
#[derive(Debug, Clone)]
pub struct NewClipItemInput {
    pub content_type: ContentType,
    pub feature_tags: Vec<String>,
    pub preview_text: Option<String>,
    pub content_hash: String,
    pub source_app: Option<String>,
    pub source_title: Option<String>,
    pub has_sensitive: bool,
    pub sensitive_tags: Vec<String>,
    pub storage_mode: StorageMode,
    pub created_at: i64,
    pub payloads: Vec<NewClipPayloadInput>,
}

/// 入库或去重置顶结果
#[derive(Debug, Clone, Serialize)]
pub struct InsertClipOutcome {
    pub item_id: String,
    pub deduplicated: bool,
    /// 因队列超限被淘汰的条目 ID（供上层同步清理内存敏感载荷）
    pub evicted_ids: Vec<String>,
    /// 因队列超限被淘汰而需要从磁盘删除的缓存文件路径
    pub evicted_paths: Vec<String>,
}

/// 可编辑规则记录（脱敏规则 / 进程黑名单 / URL 跟踪参数）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleRecord {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub pattern: String,
    pub enabled: bool,
    pub builtin: bool,
}

/// 本地只读 MCP 访问审计记录（不含任何剪贴板正文）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpAccessLog {
    pub id: i64,
    pub created_at: i64,
    pub client_name: Option<String>,
    pub method: String,
    pub tool_name: Option<String>,
    pub args_summary: Option<String>,
    pub result_count: i64,
    pub status: String,
}

/// 启动清理统计报告
#[derive(Debug, Clone, Default, Serialize)]
pub struct StartupCleanupReport {
    pub removed_memory_items: usize,
    pub demoted_expired_pins: usize,
    pub evicted_queue_items: usize,
    pub removed_expired_images: usize,
    pub removed_orphan_files: usize,
}

/// 计算内容 BLAKE3 指纹（十六进制字符串，用于去重）
pub fn compute_content_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// 获取当前 UTC 毫秒时间戳
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
