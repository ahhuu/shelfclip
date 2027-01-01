//! 内容处理管线：类型识别、敏感嗅探脱敏、内存敏感载荷库与安全读取辅助

pub mod classifier;
pub mod redact;
pub mod secret_store;
pub mod transform;

use crate::db::models::{PayloadFormat, StorageMode};
use crate::db::Database;
use crate::error::AppError;
use crate::pipeline::secret_store::MemorySecretStore;
use crate::platform::dpapi;
use zeroize::Zeroizing;

/// 根据条目存储策略安全解析指定格式的文本载荷（供粘贴与格式转换复用，不直接传给前端）
pub fn resolve_payload_text(
    db: &Database,
    memory_secrets: &MemorySecretStore,
    item_id: &str,
    format: PayloadFormat,
) -> Result<Option<Zeroizing<String>>, AppError> {
    let (storage_mode, _, _) = db.get_item_storage_mode(item_id)?;
    match storage_mode {
        StorageMode::Memory => Ok(memory_secrets.get_payload(item_id, format)),
        StorageMode::Dpapi => {
            let payloads = db.get_item_payloads(item_id)?;
            let Some(found) = payloads
                .into_iter()
                .find(|p| p.format == format)
                .and_then(|p| p.data_text)
            else {
                return Ok(None);
            };
            Ok(Some(dpapi::unprotect_from_base64(&found)?))
        }
        StorageMode::Plain => {
            let payloads = db.get_item_payloads(item_id)?;
            Ok(payloads
                .into_iter()
                .find(|p| p.format == format)
                .and_then(|p| p.data_text)
                .map(Zeroizing::new))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{
        compute_content_hash, ContentType, NewClipItemInput, NewClipPayloadInput, Zone,
    };
    use crate::paths::AppPaths;
    use std::collections::HashMap;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_sensitive_memory_to_dpapi_and_restart_lifecycle() {
        let unique = format!(
            "shelfclip_secret_lifecycle_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let temp_root = std::env::temp_dir().join(unique);
        let paths = AppPaths::from_root(&temp_root);
        paths.ensure_all_dirs().expect("建临时目录");

        let db = Database::open_in_memory().expect("建内存库");
        let memory_store = MemorySecretStore::new();

        // 1. 写入两条未 Pin 的敏感条目（仅内存）
        let insert_mem = |raw: &str, ts: i64| -> String {
            let input = NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: vec!["sensitive".to_string()],
                preview_text: Some("sk-****9999".to_string()),
                content_hash: compute_content_hash(raw.as_bytes()),
                source_app: Some("Code.exe".to_string()),
                source_title: None,
                has_sensitive: true,
                sensitive_tags: vec!["cloud_key".to_string()],
                storage_mode: StorageMode::Memory,
                created_at: ts,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: None,
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(raw.len() as i64),
                    width: None,
                    height: None,
                }],
            };
            let outcome = db.insert_or_bump_clip(input).expect("入库");
            let mut m = HashMap::new();
            m.insert(PayloadFormat::Text, Zeroizing::new(raw.to_string()));
            memory_store.put_item_payloads(&outcome.item_id, m);
            outcome.item_id
        };

        let raw_pinned = "sk-PINNED_SECRET_KEY_123456789999";
        let raw_ephemeral = "sk-EPHEMERAL_SECRET_KEY_1234569999";
        let id_pin = insert_mem(raw_pinned, 100);
        let id_eph = insert_mem(raw_ephemeral, 200);

        // 验证 DB 中明文均为空
        let p_db = db.get_item_payloads(&id_pin).expect("查载荷");
        assert!(p_db[0].data_text.is_none());

        // 2. Pin id_pin：从内存迁移为 DPAPI 密文落盘
        let taken = memory_store.take_item_payloads(&id_pin).expect("取出内存秘密");
        let mut updates = Vec::new();
        for (fmt, secret) in taken {
            updates.push((fmt, Some(dpapi::protect_to_base64(&secret).expect("加密"))));
        }
        db.update_item_storage_and_payloads(&id_pin, StorageMode::Dpapi, &updates)
            .expect("更新存储策略");
        let _ = db.set_item_pinned(&id_pin, true, None).expect("Pin");

        let dpapi_row = db.get_item_payloads(&id_pin).expect("查密文");
        let cipher_text = dpapi_row[0].data_text.as_deref().expect("应有密文");
        assert!(!cipher_text.contains("PINNED_SECRET_KEY"));
        assert!(memory_store.get_payload(&id_pin, PayloadFormat::Text).is_none());

        // 3. 模拟重启：重建空内存库并执行启动清理
        let restarted_memory = MemorySecretStore::new();
        let cleanup = db.run_startup_cleanup(&paths, 500).expect("启动清理");
        assert_eq!(cleanup.removed_memory_items, 1);

        let all_items = db.list_items(None, None).expect("查列表");
        assert_eq!(all_items.len(), 1);
        assert_eq!(all_items[0].id, id_pin);
        assert_eq!(all_items[0].zone, Zone::Pinned);
        assert!(!all_items.iter().any(|i| i.id == id_eph));

        // 重启后 Pin 的 DPAPI 条目可正常解密还原
        let restored = resolve_payload_text(&db, &restarted_memory, &id_pin, PayloadFormat::Text)
            .expect("解密")
            .expect("存在明文");
        assert_eq!(restored.as_str(), raw_pinned);

        // 4. 取消 Pin：切回 Memory，清空 DB 密文
        let mut back_map = HashMap::new();
        back_map.insert(PayloadFormat::Text, restored);
        restarted_memory.put_item_payloads(&id_pin, back_map);
        db.update_item_storage_and_payloads(
            &id_pin,
            StorageMode::Memory,
            &[(PayloadFormat::Text, None)],
        )
        .expect("回退 Memory");
        let _ = db.set_item_pinned(&id_pin, false, None).expect("取消 Pin");
        let cleared_db = db.get_item_payloads(&id_pin).expect("查 DB");
        assert!(cleared_db[0].data_text.is_none());
        assert_eq!(
            resolve_payload_text(&db, &restarted_memory, &id_pin, PayloadFormat::Text)
                .expect("读内存")
                .as_deref()
                .map(String::as_str),
            Some(raw_pinned)
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
