//! 5 秒可撤销删除/清空暂存管理器（仅保留最近一批，超时或退出时自动清零内存秘密并删盘）

use crate::db::models::PayloadFormat;
use crate::db::repository::{self, DeletedItemSnapshot};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

/// 撤销批次超时清理窗口（比前端 5 秒提示多留 500ms 缓冲，避免边界竞态）
const UNDO_RETENTION_MS: u64 = 5500;

/// 暂存的一批已删除记录（Drop 时自动覆写内存中的 Zeroizing 敏感明文）
pub struct PendingUndoBatch {
    pub undo_id: u64,
    pub snapshots: Vec<DeletedItemSnapshot>,
    pub memory_secrets: HashMap<String, HashMap<PayloadFormat, Zeroizing<String>>>,
    pub cache_paths: Vec<String>,
}

/// 线程安全的单批次撤销管理器
pub struct UndoManager {
    pending: Mutex<Option<PendingUndoBatch>>,
    next_id: AtomicU64,
}

impl Default for UndoManager {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoManager {
    pub fn new() -> Self {
        Self {
            pending: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    /// 暂存一批刚软删除的记录，立即终结上一批并启动 5.5s 超时清理定时器
    pub fn stage_deleted(
        self: &Arc<Self>,
        snapshots: Vec<DeletedItemSnapshot>,
        memory_secrets: HashMap<String, HashMap<PayloadFormat, Zeroizing<String>>>,
        cache_paths: Vec<String>,
    ) -> u64 {
        let undo_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let prev_batch = if let Ok(mut guard) = self.pending.lock() {
            guard.replace(PendingUndoBatch {
                undo_id,
                snapshots,
                memory_secrets,
                cache_paths,
            })
        } else {
            None
        };

        // 上一批未撤销记录立即落定：删除磁盘缓存并释放内存秘密
        if let Some(old) = prev_batch {
            finalize_batch(old);
        }

        // 启动轻量定时线程，到期且 undo_id 仍匹配时终结该批次
        let manager = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(UNDO_RETENTION_MS));
            let expired = if let Ok(mut guard) = manager.pending.lock() {
                if guard.as_ref().is_some_and(|b| b.undo_id == undo_id) {
                    guard.take()
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(batch) = expired {
                finalize_batch(batch);
            }
        });

        undo_id
    }

    /// 取出待撤销批次（传入 expected_id 时仅匹配对应批次，防止误撤销旧操作）
    pub fn take_for_restore(&self, expected_id: Option<u64>) -> Option<PendingUndoBatch> {
        let mut guard = self.pending.lock().ok()?;
        let should_take = match (guard.as_ref(), expected_id) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(batch), Some(target)) => batch.undo_id == target,
        };
        if should_take {
            guard.take()
        } else {
            None
        }
    }

    /// 立即终结当前暂存批次（在进程退出或冒烟退出前调用）
    pub fn finalize_now(&self) {
        let pending = self.pending.lock().ok().and_then(|mut guard| guard.take());
        if let Some(batch) = pending {
            finalize_batch(batch);
        }
    }
}

/// 删除延迟清理的缓存文件并释放内存敏感明文（Zeroizing 自动清零）
fn finalize_batch(batch: PendingUndoBatch) {
    repository::remove_cache_files(&batch.cache_paths);
    tracing::debug!(
        undo_id = batch.undo_id,
        items = batch.snapshots.len(),
        removed_files = batch.cache_paths.len(),
        "撤销窗口已过期，已完成删除终结清理"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{
        compute_content_hash, ContentType, NewClipItemInput, NewClipPayloadInput, StorageMode, Zone,
    };
    use crate::db::Database;
    use crate::pipeline::secret_store::MemorySecretStore;

    #[test]
    fn test_soft_delete_and_undo_restores_items_payloads_and_secrets() {
        let db = Database::open_in_memory().expect("建库");
        let memory = MemorySecretStore::new();
        let manager = Arc::new(UndoManager::new());

        // 插入 1 条普通条目和 1 条仅内存敏感条目
        let plain_res = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: Vec::new(),
                preview_text: Some("hello undo".to_string()),
                content_hash: compute_content_hash(b"hello undo"),
                source_app: Some("notepad.exe".to_string()),
                source_title: None,
                has_sensitive: false,
                sensitive_tags: Vec::new(),
                storage_mode: StorageMode::Plain,
                created_at: 1000,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: Some("hello undo".to_string()),
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(10),
                    width: None,
                    height: None,
                }],
            })
            .expect("插入普通条目");

        let secret_res = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: vec!["sensitive".to_string()],
                preview_text: Some("sk-****".to_string()),
                content_hash: compute_content_hash(b"sk-secret-value-123"),
                source_app: Some("Code.exe".to_string()),
                source_title: None,
                has_sensitive: true,
                sensitive_tags: vec!["cloud_key".to_string()],
                storage_mode: StorageMode::Memory,
                created_at: 2000,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: None,
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(19),
                    width: None,
                    height: None,
                }],
            })
            .expect("插入敏感条目");

        let mut sec_map = HashMap::new();
        sec_map.insert(
            PayloadFormat::Text,
            Zeroizing::new("sk-secret-value-123".to_string()),
        );
        memory.put_item_payloads(&secret_res.item_id, sec_map);

        // 软删除两条并暂存进 UndoManager
        let ids = vec![plain_res.item_id.clone(), secret_res.item_id.clone()];
        let (snapshots, cache_paths) = db.delete_items_returning_snapshots(&ids).expect("软删除");
        let mut removed_secrets = HashMap::new();
        for id in &ids {
            if let Some(m) = memory.take_item_payloads(id) {
                removed_secrets.insert(id.clone(), m);
            }
        }
        assert_eq!(db.count_zones().expect("统计"), (0, 0));
        assert_eq!(memory.len(), 0);

        let undo_id = manager.stage_deleted(snapshots, removed_secrets, cache_paths);
        // 传入错误 undo_id 不得取出
        assert!(manager.take_for_restore(Some(undo_id + 99)).is_none());

        // 正确撤销并恢复数据库 + 内存秘密
        let batch = manager.take_for_restore(Some(undo_id)).expect("取出批次");
        let restored = db
            .restore_deleted_snapshots(&batch.snapshots)
            .expect("恢复快照");
        assert_eq!(restored, 2);
        for (item_id, map) in batch.memory_secrets {
            memory.put_item_payloads(&item_id, map);
        }

        // 校验记录、存储模式、SQLite 不落明文及内存明文均已还原
        let items = db.list_items(Some(Zone::Queue), None).expect("查询队列");
        assert_eq!(items.len(), 2);

        let plain_payloads = db
            .get_item_payloads(&plain_res.item_id)
            .expect("读取普通载荷");
        assert_eq!(plain_payloads[0].data_text.as_deref(), Some("hello undo"));

        let secret_payloads = db
            .get_item_payloads(&secret_res.item_id)
            .expect("读取敏感载荷");
        assert!(secret_payloads[0].data_text.is_none());
        assert_eq!(
            memory
                .get_payload(&secret_res.item_id, PayloadFormat::Text)
                .as_deref()
                .map(String::as_str),
            Some("sk-secret-value-123")
        );
    }
}
