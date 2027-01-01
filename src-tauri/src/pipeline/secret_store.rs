//! 仅内存敏感载荷库（用于未 Pin 敏感条目，重启即失，释放时自动清零）

use crate::db::models::PayloadFormat;
use std::collections::HashMap;
use std::sync::Mutex;
use zeroize::Zeroizing;

type ItemSecretMap = HashMap<PayloadFormat, Zeroizing<String>>;

/// 进程内敏感明文存储（基于 Zeroizing<String>，移除或 Drop 时覆写清零）
#[derive(Default)]
pub struct MemorySecretStore {
    entries: Mutex<HashMap<String, ItemSecretMap>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 保存或覆盖某条目的全部敏感文本载荷
    pub fn put_item_payloads(&self, item_id: &str, payloads: ItemSecretMap) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(item_id.to_string(), payloads);
        }
    }

    /// 读取某条目的指定格式敏感载荷（返回 Zeroizing 副本）
    #[allow(dead_code)]
    pub fn get_payload(&self, item_id: &str, format: PayloadFormat) -> Option<Zeroizing<String>> {
        self.entries
            .lock()
            .ok()
            .and_then(|guard| guard.get(item_id).and_then(|m| m.get(&format)).cloned())
    }

    /// 取出并移除某条目的全部敏感载荷（用于 Pin 时迁移至 DPAPI 加密落盘）
    pub fn take_item_payloads(&self, item_id: &str) -> Option<ItemSecretMap> {
        self.entries
            .lock()
            .ok()
            .and_then(|mut guard| guard.remove(item_id))
    }

    /// 批量移除条目（删除/淘汰/清空队列时调用，触发内存清零）
    pub fn remove_ids(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.entries.lock() {
            for id in ids {
                guard.remove(id);
            }
        }
    }

    /// 清空全部内存敏感条目（清空全部数据时调用，丢弃 Zeroizing 缓冲自动清零）
    pub fn clear_all(&self) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.clear();
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.lock().map(|g| g.len()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_memory_secret_store_lifecycle() {
        let store = MemorySecretStore::new();
        let mut map = HashMap::new();
        map.insert(PayloadFormat::Text, Zeroizing::new("secret-val".to_string()));
        store.put_item_payloads("item_1", map);
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.get_payload("item_1", PayloadFormat::Text).as_deref().map(String::as_str),
            Some("secret-val")
        );

        let taken = store.take_item_payloads("item_1");
        assert!(taken.is_some());
        assert_eq!(store.len(), 0);

        let mut map2 = HashMap::new();
        map2.insert(PayloadFormat::Text, Zeroizing::new("secret-2".to_string()));
        store.put_item_payloads("item_2", map2);
        store.remove_ids(&["item_2".to_string()]);
        assert_eq!(store.len(), 0);
    }
}
