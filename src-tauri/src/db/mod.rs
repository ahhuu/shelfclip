//! SQLite 数据库连接与线程安全封装（WAL + 外键约束 + PRAGMA user_version 迁移）

pub mod migrations;
pub mod models;
pub mod repository;

use crate::db::migrations::run_migrations;
use crate::db::models::{
    ClipItem, ClipPayload, InsertClipOutcome, McpAccessLog, NewClipItemInput, PayloadFormat,
    RuleRecord, StartupCleanupReport, StorageMode, Zone,
};
use crate::error::AppError;
use crate::paths::AppPaths;
use rusqlite::Connection;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// 线程安全 SQLite 数据库句柄
pub struct Database {
    conn: Mutex<Connection>,
    pub schema_version: i32,
}

impl Database {
    /// 打开本地 SQLite 数据库文件，开启 WAL 与外键并执行顺序迁移
    #[allow(dead_code)]
    pub fn open(db_path: &Path) -> Result<Self, AppError> {
        let (db, _) = Self::open_with_recovery(db_path)?;
        Ok(db)
    }

    /// 打开并校验 SQLite 完整性；若损坏则自动备份为 `.corrupt.<ts>.bak` 并重建空库
    pub fn open_with_recovery(db_path: &Path) -> Result<(Self, Option<String>), AppError> {
        match Self::try_open_and_verify(db_path) {
            Ok(db) => Ok((db, None)),
            Err(first_err) if db_path.is_file() => {
                tracing::error!(
                    error = %first_err,
                    db = %db_path.display(),
                    "检测到数据库损坏或无法打开，准备备份并重建"
                );
                let backup_path = backup_corrupted_db_files(db_path)?;
                let fresh_db = Self::try_open_and_verify(db_path)?;
                Ok((fresh_db, Some(backup_path)))
            }
            Err(err) => Err(err),
        }
    }

    fn try_open_and_verify(db_path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(db_path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let check_result: String =
            conn.query_row("PRAGMA quick_check(1);", [], |row| row.get(0))?;
        if !check_result.eq_ignore_ascii_case("ok") {
            return Err(AppError::Clipboard(format!(
                "SQLite 完整性校验失败: {check_result}"
            )));
        }

        let schema_version = run_migrations(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            schema_version,
        })
    }

    /// 供测试或内存模式使用
    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, AppError> {
        let mut conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let schema_version = run_migrations(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            schema_version,
        })
    }

    pub fn run_startup_cleanup(
        &self,
        paths: &AppPaths,
        now_ms: i64,
    ) -> Result<StartupCleanupReport, AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::run_startup_cleanup(&mut conn, paths, now_ms)
    }

    /// 按当前 queue_limit 立即淘汰超出上限的旧队列条目并返回被淘汰 ID
    pub fn enforce_queue_limit(&self) -> Result<Vec<String>, AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let (evicted_ids, evicted_paths) = repository::enforce_queue_limit(&mut conn)?;
        repository::remove_cache_files(&evicted_paths);
        Ok(evicted_ids)
    }

    pub fn insert_or_bump_clip(
        &self,
        input: NewClipItemInput,
    ) -> Result<InsertClipOutcome, AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let outcome = repository::insert_or_bump_clip(&mut conn, input)?;
        repository::remove_cache_files(&outcome.evicted_paths);
        Ok(outcome)
    }

    pub fn list_items(
        &self,
        zone: Option<Zone>,
        search: Option<&str>,
    ) -> Result<Vec<ClipItem>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::list_items(&conn, zone, search)
    }

    pub fn get_item_payloads(&self, item_id: &str) -> Result<Vec<ClipPayload>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::get_item_payloads(&conn, item_id)
    }

    pub fn get_item_meta(
        &self,
        item_id: &str,
    ) -> Result<(crate::db::models::ContentType, StorageMode, bool, Zone), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::get_item_meta(&conn, item_id)
    }

    pub fn get_item_storage_mode(
        &self,
        item_id: &str,
    ) -> Result<(StorageMode, bool, Zone), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::get_item_storage_mode(&conn, item_id)
    }

    /// 读取指定条目的来源进程名（用于代码语言启发式猜测）
    pub fn get_item_source_app(&self, item_id: &str) -> Result<Option<String>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::get_item_source_app(&conn, item_id)
    }

    pub fn record_item_used(&self, item_id: &str, now_ms: i64) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::record_item_used(&conn, item_id, now_ms)
    }

    pub fn update_item_storage_and_payloads(
        &self,
        item_id: &str,
        storage_mode: StorageMode,
        payload_updates: &[(PayloadFormat, Option<String>)],
    ) -> Result<(), AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::update_item_storage_and_payloads(&mut conn, item_id, storage_mode, payload_updates)
    }

    /// 原子替换指定图片条目的图像载荷并清理被替换的旧缓存文件
    pub fn replace_image_item_payload(
        &self,
        item_id: &str,
        persisted: &crate::clipboard::image_store::PersistedImage,
        preview_text: &str,
        now_ms: i64,
    ) -> Result<(), AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let old_paths =
            repository::replace_image_item_payload(&mut conn, item_id, persisted, preview_text, now_ms)?;
        repository::remove_cache_files(&old_paths);
        Ok(())
    }

    pub fn count_zones(&self) -> Result<(usize, usize), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::count_zones(&conn)
    }

    /// 查询下一条待消费队列条目 ID（lifo=false 为 FIFO）
    pub fn next_unconsumed_queue_item_id(&self, lifo: bool) -> Result<Option<String>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::next_unconsumed_queue_item_id(&conn, lifo)
    }

    /// 统计暂存区尚未消费的条目数量
    pub fn count_unconsumed_queue(&self) -> Result<usize, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::count_unconsumed_queue(&conn)
    }

    /// 标记队列条目已消费并累加使用次数
    pub fn mark_consumed(&self, item_id: &str, now_ms: i64) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::mark_consumed(&conn, item_id, now_ms)
    }

    /// 重置暂存区所有已消费标记，返回重置条数
    pub fn reset_queue_consumed(&self) -> Result<usize, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::reset_queue_consumed(&conn)
    }

    #[allow(dead_code)]
    pub fn delete_items(&self, ids: &[String]) -> Result<(), AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let cache_paths = repository::delete_items(&mut conn, ids)?;
        repository::remove_cache_files(&cache_paths);
        Ok(())
    }

    /// 软删除指定条目，返回完整快照与待延迟清理的缓存路径（用于 5 秒撤销）
    pub fn delete_items_returning_snapshots(
        &self,
        ids: &[String],
    ) -> Result<(Vec<repository::DeletedItemSnapshot>, Vec<String>), AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::delete_items_returning_snapshots(&mut conn, ids)
    }

    /// 软清空暂存区（Pin 区不受影响），返回完整快照与待延迟清理的缓存路径（用于 5 秒撤销）
    pub fn clear_queue_returning_snapshots(
        &self,
    ) -> Result<(Vec<repository::DeletedItemSnapshot>, Vec<String>), AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::clear_queue_returning_snapshots(&mut conn)
    }

    /// 在单事务内恢复一批已删除快照，返回实际恢复条数
    pub fn restore_deleted_snapshots(
        &self,
        snapshots: &[repository::DeletedItemSnapshot],
    ) -> Result<usize, AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::restore_deleted_snapshots(&mut conn, snapshots)
    }

    /// 清空暂存区，返回 (删除条数, 被删 IDs 供清理内存秘密)
    #[allow(dead_code)]
    pub fn clear_queue(&self) -> Result<(usize, Vec<String>), AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let (removed, deleted_ids, cache_paths) = repository::clear_queue(&mut conn)?;
        repository::remove_cache_files(&cache_paths);
        Ok((removed, deleted_ids))
    }

    /// 切换 Pin 状态，返回因取消 Pin 触发队列淘汰的 ID 列表
    pub fn set_item_pinned(
        &self,
        item_id: &str,
        pinned: bool,
        pin_expires_at: Option<i64>,
    ) -> Result<Vec<String>, AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let (evicted_ids, evicted_paths) =
            repository::set_item_pinned(&mut conn, item_id, pinned, pin_expires_at)?;
        repository::remove_cache_files(&evicted_paths);
        Ok(evicted_ids)
    }

    pub fn update_item_position(&self, item_id: &str, new_position: f64) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::update_item_position(&conn, item_id, new_position)
    }

    /// 列出已启用的进程黑名单（用于剪贴板采集过滤）
    pub fn list_enabled_blacklist_processes(&self) -> Result<Vec<String>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let rules = repository::list_rules(&conn, Some("blacklist_process"))?;
        Ok(rules
            .into_iter()
            .filter(|rule| rule.enabled)
            .map(|rule| rule.pattern)
            .collect())
    }

    /// 列出已启用的脱敏规则（内置 + 用户自定义）
    pub fn list_enabled_redact_rules(&self) -> Result<Vec<RuleRecord>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let rules = repository::list_rules(&conn, Some("redact"))?;
        Ok(rules.into_iter().filter(|rule| rule.enabled).collect())
    }

    /// 列出已启用的 URL 跟踪参数匹配模式（精确或前缀通配如 utm_*）
    pub fn list_enabled_url_tracking_params(&self) -> Result<Vec<String>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let rules = repository::list_rules(&conn, Some("url_tracking_param"))?;
        Ok(rules
            .into_iter()
            .filter(|rule| rule.enabled)
            .map(|rule| rule.pattern)
            .collect())
    }

    /// 读取全部设置键值对（供设置页/导出使用）
    #[allow(dead_code)]
    pub fn list_settings(&self) -> Result<std::collections::HashMap<String, String>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::list_settings(&conn)
    }

    /// 查询全部或指定类型的规则列表
    pub fn list_rules(&self, kind: Option<&str>) -> Result<Vec<RuleRecord>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::list_rules(&conn, kind)
    }

    /// 切换规则启用状态
    pub fn set_rule_enabled(&self, id: &str, enabled: bool) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::set_rule_enabled(&conn, id, enabled)
    }

    /// 新增或更新自定义规则（内置规则受保护）
    pub fn upsert_rule(&self, rule: &RuleRecord) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::upsert_rule(&conn, rule)
    }

    /// 删除自定义规则（内置规则受保护）
    pub fn delete_custom_rule(&self, id: &str) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::delete_custom_rule(&conn, id)
    }

    /// 清空全部剪贴板条目及关联图片缓存（保留设置与规则）
    pub fn clear_all_clip_data(&self) -> Result<usize, AppError> {
        let mut conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        let (removed, cache_paths) = repository::clear_all_clip_data(&mut conn)?;
        repository::remove_cache_files(&cache_paths);
        Ok(removed)
    }

    /// 读取设置项原始 JSON 文本（用于对象/数组类型设置项如 window_bounds）
    pub fn get_raw_setting(&self, key: &str) -> Option<String> {
        let conn = self.conn.lock().ok()?;
        repository::get_setting(&conn, key).ok().flatten()
    }

    /// 读取布尔设置项（解析失败时回退默认值）
    pub fn get_bool_setting(&self, key: &str, default_val: bool) -> bool {
        let Ok(conn) = self.conn.lock() else {
            return default_val;
        };
        repository::get_setting(&conn, key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<bool>(&raw).ok())
            .unwrap_or(default_val)
    }

    /// 读取整型设置项（解析失败时回退默认值）
    pub fn get_usize_setting(&self, key: &str, default_val: usize) -> usize {
        let Ok(conn) = self.conn.lock() else {
            return default_val;
        };
        repository::get_setting(&conn, key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<usize>(&raw).ok())
            .unwrap_or(default_val)
    }

    /// 读取字符串设置项（解析失败时回退默认值）
    pub fn get_string_setting(&self, key: &str, default_val: &str) -> String {
        let Ok(conn) = self.conn.lock() else {
            return default_val.to_string();
        };
        repository::get_setting(&conn, key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<String>(&raw).ok())
            .unwrap_or_else(|| default_val.to_string())
    }

    /// 写入 JSON 设置项
    pub fn set_setting(&self, key: &str, json_value: &str) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::set_setting(&conn, key, json_value)
    }

    /// 按 ID 读取单条卡片元数据（供 MCP get_clip 使用）
    pub fn get_clip_item_by_id(&self, item_id: &str) -> Result<Option<ClipItem>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::get_clip_item_by_id(&conn, item_id)
    }

    /// 写入一条 MCP 访问审计记录（自动保留最新 200 条）
    #[allow(clippy::too_many_arguments)]
    pub fn insert_mcp_access_log(
        &self,
        client_name: Option<&str>,
        method: &str,
        tool_name: Option<&str>,
        args_summary: Option<&str>,
        result_count: i64,
        status: &str,
        now_ms: i64,
    ) -> Result<(), AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::insert_mcp_access_log(
            &conn,
            client_name,
            method,
            tool_name,
            args_summary,
            result_count,
            status,
            now_ms,
        )
    }

    /// 查询最近的 MCP 访问审计记录
    pub fn list_mcp_access_logs(&self, limit: usize) -> Result<Vec<McpAccessLog>, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::list_mcp_access_logs(&conn, limit)
    }

    /// 清空全部 MCP 访问审计记录
    pub fn clear_mcp_access_logs(&self) -> Result<usize, AppError> {
        let conn = self.conn.lock().map_err(|_| AppError::StatePoisoned)?;
        repository::clear_mcp_access_logs(&conn)
    }
}

/// 将损坏的 SQLite 主文件备份为 `.corrupt.<ts>.bak`，并清理旧 `-wal` / `-shm` 副文件
fn backup_corrupted_db_files(db_path: &Path) -> Result<String, AppError> {
    let ts_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let base_name = db_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data.db");
    let backup_path = db_path.with_file_name(format!("{base_name}.corrupt.{ts_secs}.bak"));

    if let Err(_rename_err) = std::fs::rename(db_path, &backup_path) {
        std::fs::copy(db_path, &backup_path)?;
        let _ = std::fs::remove_file(db_path);
    }

    for suffix in ["-wal", "-shm"] {
        let sidecar = db_path.with_file_name(format!("{base_name}{suffix}"));
        if sidecar.exists() {
            let _ = std::fs::remove_file(&sidecar);
        }
    }

    Ok(backup_path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrations::LATEST_SCHEMA_VERSION;
    use crate::db::models::{compute_content_hash, ContentType, NewClipItemInput, NewClipPayloadInput};

    #[test]
    fn test_corrupted_database_is_backed_up_and_rebuilt() {
        let unique = format!(
            "shelfclip_db_recover_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let temp_dir = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&temp_dir).expect("创建临时目录");
        let db_path = temp_dir.join("data.db");
        let wal_path = temp_dir.join("data.db-wal");
        let garbage = b"NOT_A_VALID_SQLITE_DATABASE_HEADER_1234567890";
        std::fs::write(&db_path, garbage).expect("写入损坏数据库");
        std::fs::write(&wal_path, b"stale wal bytes").expect("写入旧 WAL");

        let (db, backup_opt) = Database::open_with_recovery(&db_path).expect("损坏应自动恢复");
        let backup_path = backup_opt.expect("应返回备份路径");
        assert!(Path::new(&backup_path).is_file());
        assert_eq!(std::fs::read(&backup_path).expect("读备份"), garbage);
        // 旧 WAL 副文件已被清理（重建后可能重新生成新的合法 WAL，但内容不再是损坏字节）
        assert_ne!(
            std::fs::read(&wal_path).ok().as_deref(),
            Some(b"stale wal bytes".as_slice())
        );
        assert_eq!(db.schema_version, LATEST_SCHEMA_VERSION);
        assert_eq!(db.count_zones().expect("统计分区"), (0, 0));

        // 确认重建后的数据库可正常写入
        let _ = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: Vec::new(),
                preview_text: Some("recovered".to_string()),
                content_hash: compute_content_hash(b"recovered"),
                source_app: Some("notepad.exe".to_string()),
                source_title: None,
                has_sensitive: false,
                sensitive_tags: Vec::new(),
                storage_mode: StorageMode::Plain,
                created_at: 100,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: Some("recovered".to_string()),
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(9),
                    width: None,
                    height: None,
                }],
            })
            .expect("写入恢复后记录");
        assert_eq!(db.count_zones().expect("二次统计"), (1, 0));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
