//! SQLite 仓储层：CRUD、去重置顶、30 条淘汰、Pin 隔离、临时 Pin 过期与启动清理

use crate::clipboard::image_store::PersistedImage;
use crate::db::models::{
    now_epoch_ms, ClipItem, ClipPayload, ContentType, InsertClipOutcome, McpAccessLog,
    NewClipItemInput, PayloadFormat, RuleRecord, StartupCleanupReport, StorageMode, Zone,
};
use crate::error::AppError;
use crate::paths::AppPaths;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use uuid::Uuid;

/// 置顶增量步长（分数索引，避免每次拖拽全表重排）
const POSITION_STEP: f64 = 1024.0;
const DEFAULT_QUEUE_LIMIT: usize = 30;
const DEFAULT_PIN_LIMIT: usize = 200;

/// 将 Vec<String> 序列化为 JSON 数组文本
fn encode_string_list(items: &[String]) -> String {
    serde_json::to_string(items).unwrap_or_else(|_| "[]".to_string())
}

/// 解析 JSON 字符串数组（异常时安全回退为空数组）
fn decode_string_list(raw: Option<String>) -> Vec<String> {
    raw.and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
        .unwrap_or_default()
}

/// 从查询行映射为 ClipItem（附带 image 载荷的缩略图尺寸元数据）
fn map_clip_item_row(row: &Row<'_>) -> rusqlite::Result<ClipItem> {
    let zone_raw: String = row.get("zone")?;
    let type_raw: String = row.get("content_type")?;
    let storage_raw: String = row.get("storage_mode")?;
    let has_sensitive_int: i64 = row.get("has_sensitive")?;

    Ok(ClipItem {
        id: row.get("id")?,
        zone: Zone::from_db(&zone_raw),
        content_type: ContentType::from_db(&type_raw),
        feature_tags: decode_string_list(row.get("feature_tags")?),
        preview_text: row.get("preview_text")?,
        content_hash: row.get("content_hash")?,
        source_app: row.get("source_app")?,
        source_title: row.get("source_title")?,
        has_sensitive: has_sensitive_int != 0,
        sensitive_tags: decode_string_list(row.get("sensitive_tags")?),
        storage_mode: StorageMode::from_db(&storage_raw),
        position: row.get("position")?,
        consumed_at: row.get("consumed_at")?,
        pin_expires_at: row.get("pin_expires_at")?,
        last_used_at: row.get("last_used_at")?,
        use_count: row.get("use_count")?,
        created_at: row.get("created_at")?,
        thumb_path: row.get("thumb_path")?,
        width: row.get("width")?,
        height: row.get("height")?,
    })
}

/// 在事务内读取整型设置项
fn read_usize_setting_tx(tx: &Transaction<'_>, key: &str, default_value: usize) -> usize {
    tx.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|raw| serde_json::from_str::<usize>(&raw).ok())
    .unwrap_or(default_value)
}

/// 在事务内获取指定分区当前最大 position 值
fn max_zone_position_tx(tx: &Transaction<'_>, zone: Zone) -> Result<f64, AppError> {
    let max_pos: Option<f64> = tx.query_row(
        "SELECT MAX(position) FROM clip_items WHERE zone = ?1",
        params![zone.as_str()],
        |row| row.get(0),
    )?;
    Ok(max_pos.unwrap_or(0.0))
}

/// 在事务内收集指定条目关联的所有图片/缩略图磁盘路径
fn collect_item_cache_paths_tx(
    tx: &Transaction<'_>,
    ids: &[String],
) -> Result<Vec<String>, AppError> {
    let mut paths = Vec::new();
    let mut stmt = tx.prepare(
        "SELECT file_path, thumb_path FROM clip_payloads WHERE item_id = ?1 AND format = 'image'",
    )?;
    for id in ids {
        let rows = stmt.query_map(params![id], |row| {
            let file_path: Option<String> = row.get(0)?;
            let thumb_path: Option<String> = row.get(1)?;
            Ok((file_path, thumb_path))
        })?;
        for pair in rows {
            let (file_path, thumb_path) = pair?;
            if let Some(p) = file_path.filter(|s| !s.is_empty()) {
                paths.push(p);
            }
            if let Some(p) = thumb_path.filter(|s| !s.is_empty()) {
                paths.push(p);
            }
        }
    }
    Ok(paths)
}

/// 在事务内按 created_at 淘汰暂存区超出上限的记录（拖拽改变 position 不影响淘汰顺序）
fn evict_queue_overflow_tx(tx: &Transaction<'_>) -> Result<(Vec<String>, Vec<String>), AppError> {
    let queue_limit = read_usize_setting_tx(tx, "queue_limit", DEFAULT_QUEUE_LIMIT);
    let queue_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM clip_items WHERE zone = 'queue'",
        [],
        |row| row.get(0),
    )?;
    if (queue_count as usize) <= queue_limit {
        return Ok((Vec::new(), Vec::new()));
    }

    let overflow = (queue_count as usize) - queue_limit;
    let mut stmt = tx.prepare(
        "SELECT id FROM clip_items WHERE zone = 'queue' ORDER BY created_at ASC, id ASC LIMIT ?1",
    )?;
    let victim_ids: Vec<String> = stmt
        .query_map(params![overflow as i64], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let evicted_paths = collect_item_cache_paths_tx(tx, &victim_ids)?;
    let mut delete_stmt = tx.prepare("DELETE FROM clip_items WHERE id = ?1")?;
    for id in &victim_ids {
        delete_stmt.execute(params![id])?;
    }
    Ok((victim_ids, evicted_paths))
}

/// 按当前 settings.queue_limit 立即淘汰超出上限的旧暂存条目
pub fn enforce_queue_limit(conn: &mut Connection) -> Result<(Vec<String>, Vec<String>), AppError> {
    let tx = conn.transaction()?;
    let (ids, paths) = evict_queue_overflow_tx(&tx)?;
    tx.commit()?;
    Ok((ids, paths))
}

/// 插入新记录；若 content_hash 已存在则去重置顶并更新 last_used_at
pub fn insert_or_bump_clip(
    conn: &mut Connection,
    input: NewClipItemInput,
) -> Result<InsertClipOutcome, AppError> {
    let tx = conn.transaction()?;

    // 1. 去重探测：命中相同指纹则不新增，直接顶至所在分区顶部
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT id, zone FROM clip_items WHERE content_hash = ?1 ORDER BY created_at DESC LIMIT 1",
            params![input.content_hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    if let Some((existing_id, zone_raw)) = existing {
        let zone = Zone::from_db(&zone_raw);
        let next_pos = max_zone_position_tx(&tx, zone)? + POSITION_STEP;
        tx.execute(
            "UPDATE clip_items
             SET position = ?1,
                 last_used_at = ?2,
                 source_app = COALESCE(?3, source_app),
                 consumed_at = CASE WHEN zone = 'queue' THEN NULL ELSE consumed_at END
             WHERE id = ?4",
            params![next_pos, input.created_at, input.source_app, existing_id],
        )?;
        tx.commit()?;
        return Ok(InsertClipOutcome {
            item_id: existing_id,
            deduplicated: true,
            evicted_ids: Vec::new(),
            evicted_paths: Vec::new(),
        });
    }

    // 2. 新增记录（UUID v7 天然按时间递增）
    let item_id = Uuid::now_v7().to_string();
    let next_pos = max_zone_position_tx(&tx, Zone::Queue)? + POSITION_STEP;
    let feature_tags_json = encode_string_list(&input.feature_tags);
    let sensitive_tags_json = encode_string_list(&input.sensitive_tags);

    tx.execute(
        "INSERT INTO clip_items (
            id, zone, content_type, feature_tags, preview_text, content_hash,
            source_app, source_title, has_sensitive, sensitive_tags, storage_mode,
            position, consumed_at, pin_expires_at, last_used_at, use_count, created_at
        ) VALUES (
            ?1, 'queue', ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9, ?10,
            ?11, NULL, NULL, ?12, 0, ?13
        )",
        params![
            item_id,
            input.content_type.as_str(),
            feature_tags_json,
            input.preview_text,
            input.content_hash,
            input.source_app,
            input.source_title,
            if input.has_sensitive { 1i64 } else { 0i64 },
            sensitive_tags_json,
            input.storage_mode.as_str(),
            next_pos,
            input.created_at,
            input.created_at,
        ],
    )?;

    // 仅内存敏感条目不得将正文写入磁盘 SQLite
    let is_memory_only = input.storage_mode == StorageMode::Memory;
    let mut payload_stmt = tx.prepare(
        "INSERT INTO clip_payloads (
            item_id, format, data_text, file_path, thumb_path, byte_size, width, height
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for payload in input.payloads {
        let safe_data_text = if is_memory_only {
            None
        } else {
            payload.data_text
        };
        payload_stmt.execute(params![
            item_id,
            payload.format.as_str(),
            safe_data_text,
            payload.file_path,
            payload.thumb_path,
            payload.byte_size,
            payload.width,
            payload.height,
        ])?;
    }
    drop(payload_stmt);

    // 3. 按 created_at 执行队列上限淘汰
    let (evicted_ids, evicted_paths) = evict_queue_overflow_tx(&tx)?;
    tx.commit()?;

    Ok(InsertClipOutcome {
        item_id,
        deduplicated: false,
        evicted_ids,
        evicted_paths,
    })
}

/// 查询条目列表（按分区显示顺序倒序排列；搜索永不匹配敏感原文载荷）
pub fn list_items(
    conn: &Connection,
    zone: Option<Zone>,
    search: Option<&str>,
) -> Result<Vec<ClipItem>, AppError> {
    let keyword = search.map(str::trim).filter(|s| !s.is_empty());
    let like_pattern = keyword.map(|kw| format!("%{}%", kw.to_lowercase()));

    let sql = "
        SELECT
            ci.id, ci.zone, ci.content_type, ci.feature_tags, ci.preview_text,
            ci.content_hash, ci.source_app, ci.source_title, ci.has_sensitive,
            ci.sensitive_tags, ci.storage_mode, ci.position, ci.consumed_at,
            ci.pin_expires_at, ci.last_used_at, ci.use_count, ci.created_at,
            img.thumb_path, img.width, img.height
        FROM clip_items ci
        LEFT JOIN clip_payloads img
            ON img.item_id = ci.id AND img.format = 'image'
        WHERE (?1 IS NULL OR ci.zone = ?1)
          AND (
              ?2 IS NULL
              OR LOWER(COALESCE(ci.preview_text, '')) LIKE ?2
              OR LOWER(COALESCE(ci.source_app, '')) LIKE ?2
              OR (
                  ci.has_sensitive = 0
                  AND EXISTS (
                      SELECT 1 FROM clip_payloads tp
                      WHERE tp.item_id = ci.id
                        AND tp.format = 'text'
                        AND LOWER(COALESCE(tp.data_text, '')) LIKE ?2
                  )
              )
          )
        ORDER BY ci.position DESC, ci.created_at DESC
    ";

    let zone_param = zone.map(Zone::as_str);
    let mut stmt = conn.prepare(sql)?;
    let items = stmt
        .query_map(params![zone_param, like_pattern], map_clip_item_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

/// 统计暂存区与 Pin 区条目数
pub fn count_zones(conn: &Connection) -> Result<(usize, usize), AppError> {
    let queue_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM clip_items WHERE zone = 'queue'",
        [],
        |row| row.get(0),
    )?;
    let pinned_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM clip_items WHERE zone = 'pinned'",
        [],
        |row| row.get(0),
    )?;
    Ok((queue_count as usize, pinned_count as usize))
}

/// 读取指定条目的主类型、存储模式、敏感标志与分区
pub fn get_item_meta(
    conn: &Connection,
    item_id: &str,
) -> Result<(ContentType, StorageMode, bool, Zone), AppError> {
    let row = conn
        .query_row(
            "SELECT content_type, storage_mode, has_sensitive, zone FROM clip_items WHERE id = ?1",
            params![item_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(item_id.to_string()))?;
    Ok((
        ContentType::from_db(&row.0),
        StorageMode::from_db(&row.1),
        row.2,
        Zone::from_db(&row.3),
    ))
}

/// 读取指定条目的来源应用进程名
pub fn get_item_source_app(conn: &Connection, item_id: &str) -> Result<Option<String>, AppError> {
    let source_app: Option<Option<String>> = conn
        .query_row(
            "SELECT source_app FROM clip_items WHERE id = ?1",
            params![item_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(source_app.flatten())
}

/// 读取指定条目的存储模式与敏感标志
pub fn get_item_storage_mode(conn: &Connection, item_id: &str) -> Result<(StorageMode, bool, Zone), AppError> {
    let (_, mode, sensitive, zone) = get_item_meta(conn, item_id)?;
    Ok((mode, sensitive, zone))
}

/// 记录条目被使用（复制或粘贴），不改变队列 consumed_at 标记
pub fn record_item_used(conn: &Connection, item_id: &str, now_ms: i64) -> Result<(), AppError> {
    conn.execute(
        "UPDATE clip_items SET last_used_at = ?1, use_count = use_count + 1 WHERE id = ?2",
        params![now_ms, item_id],
    )?;
    Ok(())
}

/// 在事务内原子更新条目存储模式及多格式文本载荷（用于 Memory <-> Dpapi 切换）
pub fn update_item_storage_and_payloads(
    conn: &mut Connection,
    item_id: &str,
    storage_mode: StorageMode,
    payload_updates: &[(PayloadFormat, Option<String>)],
) -> Result<(), AppError> {
    let tx = conn.transaction()?;
    let affected = tx.execute(
        "UPDATE clip_items SET storage_mode = ?1 WHERE id = ?2",
        params![storage_mode.as_str(), item_id],
    )?;
    if affected == 0 {
        return Err(AppError::NotFound(item_id.to_string()));
    }
    let mut stmt = tx.prepare(
        "UPDATE clip_payloads SET data_text = ?1 WHERE item_id = ?2 AND format = ?3",
    )?;
    for (format, data_text) in payload_updates {
        stmt.execute(params![data_text, item_id, format.as_str()])?;
    }
    drop(stmt);
    tx.commit()?;
    Ok(())
}

/// 读取指定条目的全部载荷（仅供 Rust 内部安全路径使用）
pub fn get_item_payloads(conn: &Connection, item_id: &str) -> Result<Vec<ClipPayload>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT item_id, format, data_text, file_path, thumb_path, byte_size, width, height
         FROM clip_payloads WHERE item_id = ?1",
    )?;
    let payloads = stmt
        .query_map(params![item_id], |row| {
            let fmt_raw: String = row.get("format")?;
            Ok(ClipPayload {
                item_id: row.get("item_id")?,
                format: PayloadFormat::from_db(&fmt_raw),
                data_text: row.get("data_text")?,
                file_path: row.get("file_path")?,
                thumb_path: row.get("thumb_path")?,
                byte_size: row.get("byte_size")?,
                width: row.get("width")?,
                height: row.get("height")?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(payloads)
}

/// 仅更新条目显示顺序（拖拽排序不改变 created_at，不影响 FIFO 淘汰）
pub fn update_item_position(
    conn: &Connection,
    item_id: &str,
    new_position: f64,
) -> Result<(), AppError> {
    if !new_position.is_finite() {
        return Err(AppError::InvalidArgument("position 必须为有限数值".to_string()));
    }
    let affected = conn.execute(
        "UPDATE clip_items SET position = ?1 WHERE id = ?2",
        params![new_position, item_id],
    )?;
    if affected == 0 {
        return Err(AppError::NotFound(item_id.to_string()));
    }
    Ok(())
}

/// 切换条目的 Pin 状态（支持临时 Pin 到期时间戳），返回 (被淘汰 IDs, 被淘汰缓存路径)
pub fn set_item_pinned(
    conn: &mut Connection,
    item_id: &str,
    pinned: bool,
    pin_expires_at: Option<i64>,
) -> Result<(Vec<String>, Vec<String>), AppError> {
    let tx = conn.transaction()?;
    let current_zone_raw: Option<String> = tx
        .query_row(
            "SELECT zone FROM clip_items WHERE id = ?1",
            params![item_id],
            |row| row.get(0),
        )
        .optional()?;
    let current_zone = current_zone_raw
        .map(|z| Zone::from_db(&z))
        .ok_or_else(|| AppError::NotFound(item_id.to_string()))?;

    let mut evicted_ids = Vec::new();
    let mut evicted_paths = Vec::new();
    if pinned {
        if current_zone != Zone::Pinned {
            let pin_limit = read_usize_setting_tx(&tx, "pin_limit", DEFAULT_PIN_LIMIT);
            let pin_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM clip_items WHERE zone = 'pinned'",
                [],
                |row| row.get(0),
            )?;
            if (pin_count as usize) >= pin_limit {
                return Err(AppError::PinLimitReached(pin_limit));
            }
            let next_pos = max_zone_position_tx(&tx, Zone::Pinned)? + POSITION_STEP;
            tx.execute(
                "UPDATE clip_items SET zone = 'pinned', position = ?1, pin_expires_at = ?2, consumed_at = NULL WHERE id = ?3",
                params![next_pos, pin_expires_at, item_id],
            )?;
        } else {
            tx.execute(
                "UPDATE clip_items SET pin_expires_at = ?1 WHERE id = ?2",
                params![pin_expires_at, item_id],
            )?;
        }
    } else if current_zone == Zone::Pinned {
        let next_pos = max_zone_position_tx(&tx, Zone::Queue)? + POSITION_STEP;
        tx.execute(
            "UPDATE clip_items SET zone = 'queue', position = ?1, pin_expires_at = NULL WHERE id = ?2",
            params![next_pos, item_id],
        )?;
        let (ids, paths) = evict_queue_overflow_tx(&tx)?;
        evicted_ids = ids;
        evicted_paths = paths;
    }

    tx.commit()?;
    Ok((evicted_ids, evicted_paths))
}

/// 将所有已到期的临时 Pin 降级回暂存区（不直接删除），并触发正常队列淘汰
pub fn process_expired_pins(
    conn: &mut Connection,
    now_ms: i64,
) -> Result<(usize, Vec<String>), AppError> {
    let tx = conn.transaction()?;
    let mut stmt = tx.prepare(
        "SELECT id FROM clip_items WHERE zone = 'pinned' AND pin_expires_at IS NOT NULL AND pin_expires_at <= ?1",
    )?;
    let expired_ids: Vec<String> = stmt
        .query_map(params![now_ms], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let mut next_pos = max_zone_position_tx(&tx, Zone::Queue)?;
    let mut update_stmt = tx.prepare(
        "UPDATE clip_items SET zone = 'queue', pin_expires_at = NULL, position = ?1 WHERE id = ?2",
    )?;
    for id in &expired_ids {
        next_pos += POSITION_STEP;
        update_stmt.execute(params![next_pos, id])?;
    }
    drop(update_stmt);

    let evicted_paths = if expired_ids.is_empty() {
        Vec::new()
    } else {
        let (_, paths) = evict_queue_overflow_tx(&tx)?;
        paths
    };
    tx.commit()?;
    Ok((expired_ids.len(), evicted_paths))
}

/// 原子替换指定图片条目的原图/缩略图载荷并返回旧缓存文件路径（供调用方清理）
pub fn replace_image_item_payload(
    conn: &mut Connection,
    item_id: &str,
    persisted: &PersistedImage,
    preview_text: &str,
    now_ms: i64,
) -> Result<Vec<String>, AppError> {
    let tx = conn.transaction()?;

    // 校验条目存在且为图片类型
    let content_type: Option<String> = tx
        .query_row(
            "SELECT content_type FROM clip_items WHERE id = ?1",
            params![item_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(ct) = content_type else {
        return Err(AppError::NotFound(item_id.to_string()));
    };
    if ContentType::from_db(&ct) != ContentType::Image {
        return Err(AppError::InvalidArgument(
            "仅支持覆盖图片条目的图像载荷".to_string(),
        ));
    }

    // 读取旧文件路径，提交后再清理磁盘旧文件避免事务回滚丢失
    let old_pair: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT file_path, thumb_path FROM clip_payloads WHERE item_id = ?1 AND format = 'image'",
            params![item_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut old_paths = Vec::new();
    if let Some((fp, tp)) = old_pair {
        if let Some(path) = fp {
            if path != persisted.file_path {
                old_paths.push(path);
            }
        }
        if let Some(path) = tp {
            if path != persisted.thumb_path {
                old_paths.push(path);
            }
        }
    }

    tx.execute(
        "UPDATE clip_items SET content_hash = ?1, preview_text = ?2, last_used_at = ?3 WHERE id = ?4",
        params![persisted.content_hash, preview_text, now_ms, item_id],
    )?;

    let updated_rows = tx.execute(
        "UPDATE clip_payloads
         SET file_path = ?1, thumb_path = ?2, byte_size = ?3, width = ?4, height = ?5
         WHERE item_id = ?6 AND format = 'image'",
        params![
            persisted.file_path,
            persisted.thumb_path,
            persisted.byte_size,
            persisted.width as i64,
            persisted.height as i64,
            item_id,
        ],
    )?;
    if updated_rows == 0 {
        tx.execute(
            "INSERT INTO clip_payloads (
                item_id, format, data_text, file_path, thumb_path, byte_size, width, height
            ) VALUES (?1, 'image', NULL, ?2, ?3, ?4, ?5, ?6)",
            params![
                item_id,
                persisted.file_path,
                persisted.thumb_path,
                persisted.byte_size,
                persisted.width as i64,
                persisted.height as i64,
            ],
        )?;
    }

    tx.commit()?;
    Ok(old_paths)
}

/// 已删除条目的完整快照（用于 5 秒可撤销删除/清空）
#[derive(Debug, Clone)]
pub struct DeletedItemSnapshot {
    pub item: ClipItem,
    pub payloads: Vec<ClipPayload>,
}

/// 在事务内读取指定 ID 列表的完整快照（含载荷，不包含磁盘文件删除）
fn snapshot_items_tx(
    tx: &Transaction<'_>,
    ids: &[String],
) -> Result<Vec<DeletedItemSnapshot>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut item_stmt = tx.prepare(
        "SELECT
            ci.id, ci.zone, ci.content_type, ci.feature_tags, ci.preview_text,
            ci.content_hash, ci.source_app, ci.source_title, ci.has_sensitive,
            ci.sensitive_tags, ci.storage_mode, ci.position, ci.consumed_at,
            ci.pin_expires_at, ci.last_used_at, ci.use_count, ci.created_at,
            img.thumb_path, img.width, img.height
         FROM clip_items ci
         LEFT JOIN clip_payloads img
             ON img.item_id = ci.id AND img.format = 'image'
         WHERE ci.id = ?1",
    )?;
    let mut payload_stmt = tx.prepare(
        "SELECT item_id, format, data_text, file_path, thumb_path, byte_size, width, height
         FROM clip_payloads WHERE item_id = ?1",
    )?;

    let mut snapshots = Vec::with_capacity(ids.len());
    for id in ids {
        let item_opt = item_stmt
            .query_row(params![id], map_clip_item_row)
            .optional()?;
        let Some(item) = item_opt else {
            continue;
        };
        let payloads = payload_stmt
            .query_map(params![id], |row| {
                let fmt_raw: String = row.get("format")?;
                Ok(ClipPayload {
                    item_id: row.get("item_id")?,
                    format: PayloadFormat::from_db(&fmt_raw),
                    data_text: row.get("data_text")?,
                    file_path: row.get("file_path")?,
                    thumb_path: row.get("thumb_path")?,
                    byte_size: row.get("byte_size")?,
                    width: row.get("width")?,
                    height: row.get("height")?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        snapshots.push(DeletedItemSnapshot { item, payloads });
    }
    Ok(snapshots)
}

/// 读取指定 ID 列表的完整快照（供测试或上层调用）
#[allow(dead_code)]
pub fn snapshot_items(
    conn: &Connection,
    ids: &[String],
) -> Result<Vec<DeletedItemSnapshot>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let tx = conn.unchecked_transaction()?;
    snapshot_items_tx(&tx, ids)
}

/// 软删除指定条目：仅从数据库移除并返回快照与关联缓存路径（暂不删除磁盘文件，交由撤销窗口过期后清理）
pub fn delete_items_returning_snapshots(
    conn: &mut Connection,
    ids: &[String],
) -> Result<(Vec<DeletedItemSnapshot>, Vec<String>), AppError> {
    if ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let tx = conn.transaction()?;
    let snapshots = snapshot_items_tx(&tx, ids)?;
    let snapshot_ids: Vec<String> = snapshots.iter().map(|s| s.item.id.clone()).collect();
    let cache_paths = collect_item_cache_paths_tx(&tx, &snapshot_ids)?;
    let mut stmt = tx.prepare("DELETE FROM clip_items WHERE id = ?1")?;
    for id in &snapshot_ids {
        stmt.execute(params![id])?;
    }
    drop(stmt);
    tx.commit()?;
    Ok((snapshots, cache_paths))
}

/// 软清空暂存区（Pin 区不受影响）：返回快照与关联缓存路径（暂不删除磁盘文件）
pub fn clear_queue_returning_snapshots(
    conn: &mut Connection,
) -> Result<(Vec<DeletedItemSnapshot>, Vec<String>), AppError> {
    let tx = conn.transaction()?;
    let mut stmt = tx.prepare("SELECT id FROM clip_items WHERE zone = 'queue'")?;
    let ids: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let snapshots = snapshot_items_tx(&tx, &ids)?;
    let cache_paths = collect_item_cache_paths_tx(&tx, &ids)?;
    tx.execute("DELETE FROM clip_items WHERE zone = 'queue'", [])?;
    tx.commit()?;
    Ok((snapshots, cache_paths))
}

/// 在单事务内恢复一批已删除快照（INSERT OR IGNORE 完整保留原 ID、分区、排序、存储模式与时间戳）
pub fn restore_deleted_snapshots(
    conn: &mut Connection,
    snapshots: &[DeletedItemSnapshot],
) -> Result<usize, AppError> {
    if snapshots.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut item_stmt = tx.prepare(
        "INSERT OR IGNORE INTO clip_items (
            id, zone, content_type, feature_tags, preview_text, content_hash,
            source_app, source_title, has_sensitive, sensitive_tags, storage_mode,
            position, consumed_at, pin_expires_at, last_used_at, use_count, created_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15, ?16, ?17
        )",
    )?;
    let mut payload_stmt = tx.prepare(
        "INSERT OR IGNORE INTO clip_payloads (
            item_id, format, data_text, file_path, thumb_path, byte_size, width, height
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;

    let mut restored_count = 0usize;
    for snap in snapshots {
        let item = &snap.item;
        let inserted = item_stmt.execute(params![
            item.id,
            item.zone.as_str(),
            item.content_type.as_str(),
            encode_string_list(&item.feature_tags),
            item.preview_text,
            item.content_hash,
            item.source_app,
            item.source_title,
            if item.has_sensitive { 1i64 } else { 0i64 },
            encode_string_list(&item.sensitive_tags),
            item.storage_mode.as_str(),
            item.position,
            item.consumed_at,
            item.pin_expires_at,
            item.last_used_at,
            item.use_count,
            item.created_at,
        ])?;
        if inserted > 0 {
            restored_count += 1;
            let is_memory_only = item.storage_mode == StorageMode::Memory;
            for payload in &snap.payloads {
                // 仅内存敏感条目恢复时依然绝不允许将明文写入磁盘 SQLite
                let safe_data_text = if is_memory_only {
                    None
                } else {
                    payload.data_text.as_deref()
                };
                payload_stmt.execute(params![
                    payload.item_id,
                    payload.format.as_str(),
                    safe_data_text,
                    payload.file_path,
                    payload.thumb_path,
                    payload.byte_size,
                    payload.width,
                    payload.height,
                ])?;
            }
        }
    }
    drop(item_stmt);
    drop(payload_stmt);
    tx.commit()?;
    Ok(restored_count)
}

/// 删除指定条目并返回需要从磁盘清理的缓存文件路径
#[allow(dead_code)]
pub fn delete_items(conn: &mut Connection, ids: &[String]) -> Result<Vec<String>, AppError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let tx = conn.transaction()?;
    let cache_paths = collect_item_cache_paths_tx(&tx, ids)?;
    let mut stmt = tx.prepare("DELETE FROM clip_items WHERE id = ?1")?;
    for id in ids {
        stmt.execute(params![id])?;
    }
    drop(stmt);
    tx.commit()?;
    Ok(cache_paths)
}

/// 清空暂存区（Pin 区不受影响），返回 (删除条数, 被删 IDs, 被删缓存路径)
pub fn clear_queue(conn: &mut Connection) -> Result<(usize, Vec<String>, Vec<String>), AppError> {
    let tx = conn.transaction()?;
    let mut stmt = tx.prepare("SELECT id FROM clip_items WHERE zone = 'queue'")?;
    let ids: Vec<String> = stmt
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let cache_paths = collect_item_cache_paths_tx(&tx, &ids)?;
    let removed = tx.execute("DELETE FROM clip_items WHERE zone = 'queue'", [])?;
    tx.commit()?;
    Ok((removed, ids, cache_paths))
}

/// 查询下一条待消费队列条目 ID（FIFO 按 position 升序自下而上；LIFO 按 position 降序自上而下）
pub fn next_unconsumed_queue_item_id(
    conn: &Connection,
    lifo: bool,
) -> Result<Option<String>, AppError> {
    let sql = if lifo {
        "SELECT id FROM clip_items WHERE zone = 'queue' AND consumed_at IS NULL ORDER BY position DESC, created_at DESC LIMIT 1"
    } else {
        "SELECT id FROM clip_items WHERE zone = 'queue' AND consumed_at IS NULL ORDER BY position ASC, created_at ASC LIMIT 1"
    };
    let next_id = conn.query_row(sql, [], |row| row.get(0)).optional()?;
    Ok(next_id)
}

/// 统计暂存区尚未消费的条目数量
pub fn count_unconsumed_queue(conn: &Connection) -> Result<usize, AppError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM clip_items WHERE zone = 'queue' AND consumed_at IS NULL",
        [],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

/// 标记队列条目已消费并累加使用次数
pub fn mark_consumed(conn: &Connection, item_id: &str, now_ms: i64) -> Result<(), AppError> {
    conn.execute(
        "UPDATE clip_items SET consumed_at = ?1, last_used_at = ?1, use_count = use_count + 1 WHERE id = ?2",
        params![now_ms, item_id],
    )?;
    Ok(())
}

/// 重置暂存区所有已消费标记
pub fn reset_queue_consumed(conn: &Connection) -> Result<usize, AppError> {
    let affected = conn.execute(
        "UPDATE clip_items SET consumed_at = NULL WHERE zone = 'queue' AND consumed_at IS NOT NULL",
        [],
    )?;
    Ok(affected)
}

/// 读取单个设置项 JSON 字符串
pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>, AppError> {
    let val = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(val)
}

/// 写入单个设置项（校验 value 为合法 JSON）
pub fn set_setting(conn: &Connection, key: &str, json_value: &str) -> Result<(), AppError> {
    let _: serde_json::Value = serde_json::from_str(json_value)
        .map_err(|err| AppError::InvalidArgument(format!("设置值非合法 JSON: {err}")))?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, json_value],
    )?;
    Ok(())
}

/// 读取全部设置项
pub fn list_settings(conn: &Connection) -> Result<HashMap<String, String>, AppError> {
    let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
    let mut map = HashMap::new();
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for pair in rows {
        let (k, v) = pair?;
        map.insert(k, v);
    }
    Ok(map)
}

/// 列出规则（可选按 kind 过滤）
pub fn list_rules(conn: &Connection, kind: Option<&str>) -> Result<Vec<RuleRecord>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, name, pattern, enabled, builtin
         FROM rules
         WHERE (?1 IS NULL OR kind = ?1)
         ORDER BY builtin DESC, id ASC",
    )?;
    let rules = stmt
        .query_map(params![kind], |row| {
            Ok(RuleRecord {
                id: row.get("id")?,
                kind: row.get("kind")?,
                name: row.get("name")?,
                pattern: row.get("pattern")?,
                enabled: row.get::<_, i64>("enabled")? != 0,
                builtin: row.get::<_, i64>("builtin")? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rules)
}

/// 切换规则启用状态（内置规则与自定义规则均允许启停）
pub fn set_rule_enabled(conn: &Connection, id: &str, enabled: bool) -> Result<(), AppError> {
    let affected = conn.execute(
        "UPDATE rules SET enabled = ?1 WHERE id = ?2",
        params![if enabled { 1i64 } else { 0i64 }, id],
    )?;
    if affected == 0 {
        return Err(AppError::NotFound(id.to_string()));
    }
    Ok(())
}

/// 新增或更新自定义规则（禁止覆盖内置规则的名称与模式）
pub fn upsert_rule(conn: &Connection, rule: &RuleRecord) -> Result<(), AppError> {
    let existing_builtin: Option<i64> = conn
        .query_row(
            "SELECT builtin FROM rules WHERE id = ?1",
            params![rule.id],
            |row| row.get(0),
        )
        .optional()?;
    if matches!(existing_builtin, Some(flag) if flag != 0) {
        return Err(AppError::RuleProtected(rule.id.clone()));
    }

    conn.execute(
        "INSERT INTO rules (id, kind, name, pattern, enabled, builtin)
         VALUES (?1, ?2, ?3, ?4, ?5, 0)
         ON CONFLICT(id) DO UPDATE SET
             name = excluded.name,
             pattern = excluded.pattern,
             enabled = excluded.enabled",
        params![
            rule.id,
            rule.kind,
            rule.name,
            rule.pattern,
            if rule.enabled { 1i64 } else { 0i64 },
        ],
    )?;
    Ok(())
}

/// 删除自定义规则（内置规则返回 RuleProtected 禁止删除）
pub fn delete_custom_rule(conn: &Connection, id: &str) -> Result<(), AppError> {
    let builtin: Option<i64> = conn
        .query_row("SELECT builtin FROM rules WHERE id = ?1", params![id], |row| {
            row.get(0)
        })
        .optional()?;
    match builtin {
        None => Err(AppError::NotFound(id.to_string())),
        Some(flag) if flag != 0 => Err(AppError::RuleProtected(id.to_string())),
        Some(_) => {
            conn.execute("DELETE FROM rules WHERE id = ?1", params![id])?;
            Ok(())
        }
    }
}

/// 清空全部剪贴板数据（暂存区 + Pin 区），保留设置与规则，返回 (删除条数, 待删缓存路径)
pub fn clear_all_clip_data(conn: &mut Connection) -> Result<(usize, Vec<String>), AppError> {
    let tx = conn.transaction()?;
    let mut cache_paths = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT file_path, thumb_path FROM clip_payloads WHERE format = 'image'",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })?;
        for pair in rows {
            let (file_path, thumb_path) = pair?;
            if let Some(path) = file_path.filter(|s| !s.is_empty()) {
                cache_paths.push(path);
            }
            if let Some(path) = thumb_path.filter(|s| !s.is_empty()) {
                cache_paths.push(path);
            }
        }
    }

    let removed = tx.execute("DELETE FROM clip_items", [])?;
    tx.commit()?;
    Ok((removed, cache_paths))
}

/// 安全移除一批缓存文件（不存在时静默忽略）
pub fn remove_cache_files(paths: &[String]) {
    for raw in paths {
        let p = Path::new(raw);
        if p.is_file() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// 启动清理：清除 memory 残留 + 处理到期临时 Pin + 清理无主缓存文件
pub fn run_startup_cleanup(
    conn: &mut Connection,
    paths: &AppPaths,
    now_ms: i64,
) -> Result<StartupCleanupReport, AppError> {
    let mut report = StartupCleanupReport::default();
    let mut paths_to_remove = Vec::new();

    // 1. 删除所有 storage_mode='memory' 残留记录
    {
        let tx = conn.transaction()?;
        let mut stmt = tx.prepare("SELECT id FROM clip_items WHERE storage_mode = 'memory'")?;
        let memory_ids: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        paths_to_remove.extend(collect_item_cache_paths_tx(&tx, &memory_ids)?);
        let removed = tx.execute("DELETE FROM clip_items WHERE storage_mode = 'memory'", [])?;
        report.removed_memory_items = removed;
        tx.commit()?;
    }

    // 2. 处理已到期的临时 Pin 并触发队列淘汰
    let (demoted, evicted_paths) = process_expired_pins(conn, now_ms)?;
    report.demoted_expired_pins = demoted;
    report.evicted_queue_items = evicted_paths.len();
    paths_to_remove.extend(evicted_paths);

    // 2.5 清理超过保留天数的未 Pin 图片记录（Pin 区图片永不自动过期删除）
    {
        let tx = conn.transaction()?;
        let retention_days = read_usize_setting_tx(&tx, "image_cache_retention_days", 7).clamp(1, 365);
        let cutoff_ms = now_ms.saturating_sub((retention_days as i64).saturating_mul(86_400_000));
        let mut stmt = tx.prepare(
            "SELECT id FROM clip_items
             WHERE zone = 'queue'
               AND content_type = 'image'
               AND COALESCE(last_used_at, created_at) < ?1",
        )?;
        let expired_img_ids: Vec<String> = stmt
            .query_map(params![cutoff_ms], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        if !expired_img_ids.is_empty() {
            paths_to_remove.extend(collect_item_cache_paths_tx(&tx, &expired_img_ids)?);
            let mut del_stmt = tx.prepare("DELETE FROM clip_items WHERE id = ?1")?;
            for id in &expired_img_ids {
                del_stmt.execute(params![id])?;
            }
            drop(del_stmt);
            report.removed_expired_images = expired_img_ids.len();
        }
        tx.commit()?;
    }

    // 清理上述数据库已移除条目的磁盘文件
    remove_cache_files(&paths_to_remove);

    // 3. 收集仍在数据库被引用的全部图片/缩略图路径，删除无主缓存文件
    let mut referenced = HashSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT file_path, thumb_path FROM clip_payloads WHERE format = 'image'",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })?;
        for pair in rows {
            let (file_path, thumb_path) = pair?;
            if let Some(p) = file_path {
                if let Ok(canon) = std::fs::canonicalize(&p) {
                    referenced.insert(canon);
                }
            }
            if let Some(p) = thumb_path {
                if let Ok(canon) = std::fs::canonicalize(&p) {
                    referenced.insert(canon);
                }
            }
        }
    }

    for dir in [&paths.images_dir, &paths.thumbs_dir] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if !entry_path.is_file() {
                continue;
            }
            let canon = std::fs::canonicalize(&entry_path).unwrap_or_else(|_| entry_path.clone());
            if !referenced.contains(&canon) && std::fs::remove_file(&entry_path).is_ok() {
                report.removed_orphan_files += 1;
            }
        }
    }

    let _ = now_epoch_ms();
    Ok(report)
}

/// MCP 访问日志最大保留条数
pub const MAX_MCP_ACCESS_LOGS: i64 = 200;

/// 按 ID 读取单条卡片元数据（不含文本载荷，供 MCP get_clip 使用）
pub fn get_clip_item_by_id(conn: &Connection, item_id: &str) -> Result<Option<ClipItem>, AppError> {
    let item = conn
        .query_row(
            "SELECT
                ci.id, ci.zone, ci.content_type, ci.feature_tags, ci.preview_text,
                ci.content_hash, ci.source_app, ci.source_title, ci.has_sensitive,
                ci.sensitive_tags, ci.storage_mode, ci.position, ci.consumed_at,
                ci.pin_expires_at, ci.last_used_at, ci.use_count, ci.created_at,
                img.thumb_path, img.width, img.height
             FROM clip_items ci
             LEFT JOIN clip_payloads img
                 ON img.item_id = ci.id AND img.format = 'image'
             WHERE ci.id = ?1",
            params![item_id],
            map_clip_item_row,
        )
        .optional()?;
    Ok(item)
}

/// 写入一条 MCP 访问审计记录，并自动裁剪保留最新 200 条
#[allow(clippy::too_many_arguments)]
pub fn insert_mcp_access_log(
    conn: &Connection,
    client_name: Option<&str>,
    method: &str,
    tool_name: Option<&str>,
    args_summary: Option<&str>,
    result_count: i64,
    status: &str,
    now_ms: i64,
) -> Result<(), AppError> {
    conn.execute(
        "INSERT INTO mcp_access_logs (
            created_at, client_name, method, tool_name, args_summary, result_count, status
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            now_ms,
            client_name,
            method,
            tool_name,
            args_summary,
            result_count,
            status
        ],
    )?;
    // 仅保留最新 MAX_MCP_ACCESS_LOGS 条审计记录，避免 SQLite 无限膨胀
    conn.execute(
        "DELETE FROM mcp_access_logs
         WHERE id NOT IN (
             SELECT id FROM mcp_access_logs ORDER BY id DESC LIMIT ?1
         )",
        params![MAX_MCP_ACCESS_LOGS],
    )?;
    Ok(())
}

/// 查询最近的 MCP 访问审计记录（按时间倒序）
pub fn list_mcp_access_logs(conn: &Connection, limit: usize) -> Result<Vec<McpAccessLog>, AppError> {
    let clamped = limit.clamp(1, MAX_MCP_ACCESS_LOGS as usize) as i64;
    let mut stmt = conn.prepare(
        "SELECT id, created_at, client_name, method, tool_name, args_summary, result_count, status
         FROM mcp_access_logs
         ORDER BY id DESC
         LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![clamped], |row| {
            Ok(McpAccessLog {
                id: row.get("id")?,
                created_at: row.get("created_at")?,
                client_name: row.get("client_name")?,
                method: row.get("method")?,
                tool_name: row.get("tool_name")?,
                args_summary: row.get("args_summary")?,
                result_count: row.get("result_count")?,
                status: row.get("status")?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// 清空全部 MCP 访问审计记录，返回删除条数
pub fn clear_mcp_access_logs(conn: &Connection) -> Result<usize, AppError> {
    let removed = conn.execute("DELETE FROM mcp_access_logs", [])?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrations::{read_schema_version, run_migrations, LATEST_SCHEMA_VERSION};
    use crate::db::models::{compute_content_hash, NewClipPayloadInput};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_memory_db() -> Connection {
        let mut conn = Connection::open_in_memory().expect("创建内存 SQLite 失败");
        conn.pragma_update(None, "foreign_keys", "ON").expect("启用外键失败");
        let _ = run_migrations(&mut conn).expect("执行迁移失败");
        conn
    }

    fn make_text_input(text: &str, created_at: i64) -> NewClipItemInput {
        NewClipItemInput {
            content_type: ContentType::Text,
            feature_tags: Vec::new(),
            preview_text: Some(text.to_string()),
            content_hash: compute_content_hash(text.as_bytes()),
            source_app: Some("Code.exe".to_string()),
            source_title: None,
            has_sensitive: false,
            sensitive_tags: Vec::new(),
            storage_mode: StorageMode::Plain,
            created_at,
            payloads: vec![NewClipPayloadInput {
                format: PayloadFormat::Text,
                data_text: Some(text.to_string()),
                file_path: None,
                thumb_path: None,
                byte_size: Some(text.len() as i64),
                width: None,
                height: None,
            }],
        }
    }

    #[test]
    fn test_migrations_idempotent_and_seeds() {
        let mut conn = make_memory_db();
        assert_eq!(read_schema_version(&conn).expect("读版本"), LATEST_SCHEMA_VERSION);
        let rules_before = list_rules(&conn, None).expect("读规则").len();
        assert!(rules_before >= 24);

        // 重复迁移必须完全幂等
        let version_again = run_migrations(&mut conn).expect("重复迁移");
        assert_eq!(version_again, LATEST_SCHEMA_VERSION);
        let rules_after = list_rules(&conn, None).expect("再读规则").len();
        assert_eq!(rules_before, rules_after);
    }

    #[test]
    fn test_dedup_bumps_to_top_without_duplicating() {
        let mut conn = make_memory_db();
        let first = insert_or_bump_clip(&mut conn, make_text_input("alpha", 100)).expect("插 alpha");
        let _second = insert_or_bump_clip(&mut conn, make_text_input("beta", 200)).expect("插 beta");
        let dup = insert_or_bump_clip(&mut conn, make_text_input("alpha", 300)).expect("重复 alpha");

        assert!(dup.deduplicated);
        assert_eq!(dup.item_id, first.item_id);

        let items = list_items(&conn, Some(Zone::Queue), None).expect("查询队列");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, first.item_id);
        assert_eq!(items[0].last_used_at, Some(300));
    }

    #[test]
    fn test_queue_evicts_oldest_created_at_ignoring_drag_order() {
        let mut conn = make_memory_db();
        let mut ids = Vec::new();
        for i in 1..=30 {
            let outcome = insert_or_bump_clip(
                &mut conn,
                make_text_input(&format!("item_{i}"), 1000 + i),
            )
            .expect("插入测试条目");
            ids.push(outcome.item_id);
        }

        // 将最早创建的 item_1 拖拽到最顶部
        update_item_position(&conn, &ids[0], 999_999.0).expect("更新拖拽顺序");

        // 再插入 5 条新记录，共 35 条；必须淘汰 created_at 最早的 item_1..item_5
        for i in 31..=35 {
            let _ = insert_or_bump_clip(
                &mut conn,
                make_text_input(&format!("item_{i}"), 1000 + i),
            )
            .expect("插入溢出条目");
        }

        let remaining = list_items(&conn, Some(Zone::Queue), None).expect("查询队列");
        assert_eq!(remaining.len(), 30);
        let remaining_ids: HashSet<String> = remaining.into_iter().map(|i| i.id).collect();
        for evicted_idx in 0..5 {
            assert!(!remaining_ids.contains(&ids[evicted_idx]));
        }
        assert!(remaining_ids.contains(&ids[5]));
    }

    #[test]
    fn test_pin_isolated_from_eviction_and_respects_limit() {
        let mut conn = make_memory_db();
        set_setting(&conn, "pin_limit", "2").expect("设置 pin 上限");

        let p1 = insert_or_bump_clip(&mut conn, make_text_input("pin_1", 10)).expect("插 p1");
        let p2 = insert_or_bump_clip(&mut conn, make_text_input("pin_2", 20)).expect("插 p2");
        let p3 = insert_or_bump_clip(&mut conn, make_text_input("pin_3", 30)).expect("插 p3");

        set_item_pinned(&mut conn, &p1.item_id, true, None).expect("Pin p1");
        set_item_pinned(&mut conn, &p2.item_id, true, None).expect("Pin p2");
        let err = set_item_pinned(&mut conn, &p3.item_id, true, None).expect_err("应触发上限");
        assert!(matches!(err, AppError::PinLimitReached(2)));

        // 插入 35 条新队列条目，Pin 区应完好无损
        for i in 1..=35 {
            let _ = insert_or_bump_clip(&mut conn, make_text_input(&format!("q_{i}"), 100 + i))
                .expect("插队列");
        }
        let (q_count, p_count) = count_zones(&conn).expect("统计分区");
        assert_eq!(q_count, 30);
        assert_eq!(p_count, 2);
    }

    #[test]
    fn test_expired_temp_pin_demotes_to_queue() {
        let mut conn = make_memory_db();
        let temp_pin = insert_or_bump_clip(&mut conn, make_text_input("temp_pin", 10)).expect("插临时 Pin");
        set_item_pinned(&mut conn, &temp_pin.item_id, true, Some(500)).expect("设临时 Pin");

        let (demoted, _) = process_expired_pins(&mut conn, 600).expect("执行到期处理");
        assert_eq!(demoted, 1);

        let queue_items = list_items(&conn, Some(Zone::Queue), None).expect("查队列");
        assert!(queue_items.iter().any(|i| i.id == temp_pin.item_id && i.pin_expires_at.is_none()));
        let (_, p_count) = count_zones(&conn).expect("统计分区");
        assert_eq!(p_count, 0);
    }

    #[test]
    fn test_startup_cleanup_memory_and_orphan_files() {
        let unique = format!(
            "shelfclip_db_cleanup_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let temp_root = std::env::temp_dir().join(unique);
        let paths = AppPaths::from_root(&temp_root);
        paths.ensure_all_dirs().expect("创建临时目录");

        let kept_img = paths.images_dir.join("kept.png");
        let orphan_img = paths.images_dir.join("orphan.png");
        let orphan_thumb = paths.thumbs_dir.join("orphan.jpg");
        std::fs::write(&kept_img, "png").expect("写保留图");
        std::fs::write(&orphan_img, "old").expect("写无主原图");
        std::fs::write(&orphan_thumb, "old").expect("写无主缩略图");

        let mut conn = make_memory_db();
        // 写入有效引用图片条目
        let img_input = NewClipItemInput {
            content_type: ContentType::Image,
            feature_tags: Vec::new(),
            preview_text: Some("截图".to_string()),
            content_hash: compute_content_hash(b"kept_img"),
            source_app: Some("ShelfClip".to_string()),
            source_title: None,
            has_sensitive: false,
            sensitive_tags: Vec::new(),
            storage_mode: StorageMode::Plain,
            created_at: 100,
            payloads: vec![NewClipPayloadInput {
                format: PayloadFormat::Image,
                data_text: None,
                file_path: Some(kept_img.to_string_lossy().to_string()),
                thumb_path: None,
                byte_size: Some(3),
                width: Some(10),
                height: Some(10),
            }],
        };
        let _ = insert_or_bump_clip(&mut conn, img_input).expect("插图片");

        // 写入 memory 残留敏感条目
        let mut mem_input = make_text_input("sk-secret-raw", 200);
        mem_input.preview_text = Some("sk-****".to_string());
        mem_input.has_sensitive = true;
        mem_input.storage_mode = StorageMode::Memory;
        let _ = insert_or_bump_clip(&mut conn, mem_input).expect("插内存敏感条目");

        let report = run_startup_cleanup(&mut conn, &paths, 1000).expect("执行启动清理");
        assert_eq!(report.removed_memory_items, 1);
        assert_eq!(report.removed_orphan_files, 2);
        assert!(kept_img.exists());
        assert!(!orphan_img.exists());
        assert!(!orphan_thumb.exists());

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn test_search_never_matches_sensitive_plaintext() {
        let mut conn = make_memory_db();
        let mut sensitive_input = make_text_input("sk-ULTRA_SECRET_TOKEN_9999", 100);
        sensitive_input.preview_text = Some("sk-****9999".to_string());
        sensitive_input.has_sensitive = true;
        sensitive_input.storage_mode = StorageMode::Dpapi;
        let _ = insert_or_bump_clip(&mut conn, sensitive_input).expect("插敏感条目");

        let hit_secret = list_items(&conn, None, Some("ULTRA_SECRET")).expect("搜原文");
        assert!(hit_secret.is_empty());

        let hit_masked = list_items(&conn, None, Some("9999")).expect("搜脱敏摘要");
        assert_eq!(hit_masked.len(), 1);
    }

    #[test]
    fn test_builtin_rule_cannot_be_deleted() {
        let conn = make_memory_db();
        let err = delete_custom_rule(&conn, "bl_keepass").expect_err("内置规则应受保护");
        assert!(matches!(err, AppError::RuleProtected(_)));

        let custom = RuleRecord {
            id: "custom_demo".to_string(),
            kind: "blacklist_process".to_string(),
            name: "测试黑名单".to_string(),
            pattern: "SecretApp.exe".to_string(),
            enabled: true,
            builtin: false,
        };
        upsert_rule(&conn, &custom).expect("新增自定义规则");
        delete_custom_rule(&conn, "custom_demo").expect("删除自定义规则");
    }

    #[test]
    fn test_queue_fifo_and_lifo_consumption_drag_and_reset() {
        let mut conn = make_memory_db();
        let item_a = insert_or_bump_clip(&mut conn, make_text_input("first-A", 100)).expect("插 A");
        let item_b = insert_or_bump_clip(&mut conn, make_text_input("second-B", 200)).expect("插 B");
        let item_c = insert_or_bump_clip(&mut conn, make_text_input("third-C", 300)).expect("插 C");
        let pinned_d = insert_or_bump_clip(&mut conn, make_text_input("pinned-D", 400)).expect("插 D");
        let _ = set_item_pinned(&mut conn, &pinned_d.item_id, true, None).expect("Pin D");

        assert_eq!(count_unconsumed_queue(&conn).expect("统计未消费"), 3);

        // FIFO 顺序应为 A -> B -> C -> None，且绝不包含 Pin 区的 D
        assert_eq!(
            next_unconsumed_queue_item_id(&conn, false).expect("FIFO 1"),
            Some(item_a.item_id.clone())
        );
        mark_consumed(&conn, &item_a.item_id, 1000).expect("消费 A");

        assert_eq!(
            next_unconsumed_queue_item_id(&conn, false).expect("FIFO 2"),
            Some(item_b.item_id.clone())
        );
        mark_consumed(&conn, &item_b.item_id, 1001).expect("消费 B");

        assert_eq!(
            next_unconsumed_queue_item_id(&conn, false).expect("FIFO 3"),
            Some(item_c.item_id.clone())
        );
        mark_consumed(&conn, &item_c.item_id, 1002).expect("消费 C");

        assert_eq!(next_unconsumed_queue_item_id(&conn, false).expect("FIFO 4"), None);
        assert_eq!(count_unconsumed_queue(&conn).expect("消费完统计"), 0);

        // 重置队列后 3 条全部恢复未消费
        let reset_count = reset_queue_consumed(&conn).expect("重置队列");
        assert_eq!(reset_count, 3);
        assert_eq!(count_unconsumed_queue(&conn).expect("重置后统计"), 3);

        // 拖拽调整：将 C 的 position 调至低于 A，FIFO 应优先取出 C
        update_item_position(&conn, &item_c.item_id, 1.0).expect("拖拽 C");
        assert_eq!(
            next_unconsumed_queue_item_id(&conn, false).expect("拖拽后 FIFO"),
            Some(item_c.item_id.clone())
        );

        // LIFO 顺序应优先取出 position 最高的 B
        assert_eq!(
            next_unconsumed_queue_item_id(&conn, true).expect("LIFO"),
            Some(item_b.item_id.clone())
        );
    }

    #[test]
    fn test_startup_cleanup_evicts_expired_unpinned_images_only() {
        let unique = format!(
            "shelfclip_expired_img_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let temp_root = std::env::temp_dir().join(unique);
        let paths = AppPaths::from_root(&temp_root);
        paths.ensure_all_dirs().expect("建临时目录");

        let make_img_file = |name: &str| {
            let p = paths.images_dir.join(name);
            std::fs::write(&p, "png").expect("写图片");
            p
        };
        let old_queue_img = make_img_file("old_q.png");
        let fresh_queue_img = make_img_file("fresh_q.png");
        let old_pin_img = make_img_file("old_p.png");

        let mut conn = make_memory_db();
        let day_ms: i64 = 86_400_000;
        let now_ms: i64 = 30 * day_ms;

        let insert_img = |conn: &mut Connection, file: &std::path::Path, hash: &str, ts: i64| {
            insert_or_bump_clip(
                conn,
                NewClipItemInput {
                    content_type: ContentType::Image,
                    feature_tags: Vec::new(),
                    preview_text: Some(hash.to_string()),
                    content_hash: compute_content_hash(hash.as_bytes()),
                    source_app: Some("ShelfClip".to_string()),
                    source_title: None,
                    has_sensitive: false,
                    sensitive_tags: Vec::new(),
                    storage_mode: StorageMode::Plain,
                    created_at: ts,
                    payloads: vec![NewClipPayloadInput {
                        format: PayloadFormat::Image,
                        data_text: None,
                        file_path: Some(file.to_string_lossy().to_string()),
                        thumb_path: None,
                        byte_size: Some(3),
                        width: Some(10),
                        height: Some(10),
                    }],
                },
            )
            .expect("插图片")
        };

        let _ = insert_img(&mut conn, &old_queue_img, "old_q", now_ms - 10 * day_ms);
        let _ = insert_img(&mut conn, &fresh_queue_img, "fresh_q", now_ms - 2 * day_ms);
        let pin_item = insert_img(&mut conn, &old_pin_img, "old_p", now_ms - 20 * day_ms);
        let _ = set_item_pinned(&mut conn, &pin_item.item_id, true, None).expect("Pin 老图");

        let report = run_startup_cleanup(&mut conn, &paths, now_ms).expect("清理");
        assert_eq!(report.removed_expired_images, 1);
        assert!(!old_queue_img.exists());
        assert!(fresh_queue_img.exists());
        assert!(old_pin_img.exists());

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn test_clear_all_clip_data_preserves_settings_and_rules() {
        let mut conn = make_memory_db();
        let _ = insert_or_bump_clip(&mut conn, make_text_input("q1", 100)).expect("插队列");
        let p = insert_or_bump_clip(&mut conn, make_text_input("p1", 200)).expect("插 Pin");
        let _ = set_item_pinned(&mut conn, &p.item_id, true, None).expect("Pin");

        let (removed, _) = clear_all_clip_data(&mut conn).expect("清空全部");
        assert_eq!(removed, 2);
        assert_eq!(count_zones(&conn).expect("统计"), (0, 0));
        assert!(list_rules(&conn, None).expect("查规则").len() >= 24);
        assert!(get_setting(&conn, "queue_limit").expect("查设置").is_some());
    }

    #[test]
    fn test_replace_image_item_payload_updates_metadata_and_returns_old_paths() {
        let mut conn = make_memory_db();
        let inserted = insert_or_bump_clip(
            &mut conn,
            NewClipItemInput {
                content_type: ContentType::Image,
                feature_tags: vec!["capture".to_string()],
                preview_text: Some("原图 100×80".to_string()),
                content_hash: compute_content_hash(b"orig_img"),
                source_app: Some("ShelfClip".to_string()),
                source_title: None,
                has_sensitive: false,
                sensitive_tags: Vec::new(),
                storage_mode: StorageMode::Plain,
                created_at: 100,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Image,
                    data_text: None,
                    file_path: Some("C:\\old\\orig.png".to_string()),
                    thumb_path: Some("C:\\old\\orig.jpg".to_string()),
                    byte_size: Some(1234),
                    width: Some(100),
                    height: Some(80),
                }],
            },
        )
        .expect("插图片");

        let replacement = PersistedImage {
            content_hash: compute_content_hash(b"edited_img"),
            file_path: "C:\\new\\edited.png".to_string(),
            thumb_path: "C:\\new\\edited.jpg".to_string(),
            byte_size: 2048,
            width: 120,
            height: 90,
        };
        let old_paths = replace_image_item_payload(
            &mut conn,
            &inserted.item_id,
            &replacement,
            "编辑图片 120×90",
            999,
        )
        .expect("覆盖图片");

        assert_eq!(old_paths.len(), 2);
        assert!(old_paths.contains(&"C:\\old\\orig.png".to_string()));
        assert!(old_paths.contains(&"C:\\old\\orig.jpg".to_string()));

        let payloads = get_item_payloads(&conn, &inserted.item_id).expect("查载荷");
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0].file_path.as_deref(), Some("C:\\new\\edited.png"));
        assert_eq!(payloads[0].thumb_path.as_deref(), Some("C:\\new\\edited.jpg"));
        assert_eq!(payloads[0].width, Some(120));
        assert_eq!(payloads[0].height, Some(90));
        assert_eq!(payloads[0].byte_size, Some(2048));
    }
}
