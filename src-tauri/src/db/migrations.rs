//! SQLite Schema 版本管理与内置默认设置/规则初始化（基于 PRAGMA user_version）

use crate::error::AppError;
use rusqlite::Connection;

/// 当前最新数据库 Schema 版本
pub const LATEST_SCHEMA_VERSION: i32 = 3;

/// v1 建表与索引脚本（严格对齐规格书 §7）
const MIGRATION_V1_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS clip_items (
    id              TEXT PRIMARY KEY,
    zone            TEXT NOT NULL DEFAULT 'queue',
    content_type    TEXT NOT NULL,
    feature_tags    TEXT,
    preview_text    TEXT,
    content_hash    TEXT NOT NULL,
    source_app      TEXT,
    source_title    TEXT,
    has_sensitive   INTEGER NOT NULL DEFAULT 0,
    sensitive_tags  TEXT,
    storage_mode    TEXT NOT NULL DEFAULT 'plain',
    position        REAL NOT NULL,
    consumed_at     INTEGER,
    pin_expires_at  INTEGER,
    last_used_at    INTEGER,
    use_count       INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS clip_payloads (
    item_id     TEXT NOT NULL REFERENCES clip_items(id) ON DELETE CASCADE,
    format      TEXT NOT NULL,
    data_text   TEXT,
    file_path   TEXT,
    thumb_path  TEXT,
    byte_size   INTEGER,
    width       INTEGER,
    height      INTEGER,
    PRIMARY KEY (item_id, format)
);

CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rules (
    id       TEXT PRIMARY KEY,
    kind     TEXT NOT NULL,
    name     TEXT NOT NULL,
    pattern  TEXT NOT NULL,
    enabled  INTEGER NOT NULL DEFAULT 1,
    builtin  INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_items_zone_position ON clip_items(zone, position);
CREATE INDEX IF NOT EXISTS idx_items_hash          ON clip_items(content_hash);
CREATE INDEX IF NOT EXISTS idx_items_created       ON clip_items(created_at);
CREATE INDEX IF NOT EXISTS idx_items_pin_expires   ON clip_items(pin_expires_at);
"#;

/// v2 增量脚本：本地只读 MCP 访问审计表（严禁存储剪贴板正文）
const MIGRATION_V2_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mcp_access_logs (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at   INTEGER NOT NULL,
    client_name  TEXT,
    method       TEXT NOT NULL,
    tool_name    TEXT,
    args_summary TEXT,
    result_count INTEGER NOT NULL DEFAULT 0,
    status       TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mcp_logs_created ON mcp_access_logs(created_at DESC);
"#;

/// 默认设置（value 为合法 JSON）
const DEFAULT_SETTINGS: &[(&str, &str)] = &[
    ("queue_limit", "30"),
    ("pin_limit", "200"),
    ("image_cache_retention_days", "7"),
    ("pause_restore_on_restart", "true"),
    ("sensitive_storage_policy", "\"memory\""),
    ("record_window_title", "false"),
    ("paste_delay_ms", "50"),
    ("restore_clipboard_after_paste", "false"),
    ("queue_order", "\"fifo\""),
    ("transform_default_action", "\"paste\""),
    ("language", "\"zh-CN\""),
    ("theme", "\"system\""),
];

/// 内置不可删除规则（builtin = 1）：(id, kind, name, pattern)
const BUILTIN_RULES: &[(&str, &str, &str, &str)] = &[
    // 7 条密码管理器进程黑名单
    ("bl_keepass", "blacklist_process", "KeePass", "KeePass.exe"),
    ("bl_keepassxc", "blacklist_process", "KeePassXC", "KeePassXC.exe"),
    ("bl_bitwarden", "blacklist_process", "Bitwarden", "Bitwarden.exe"),
    ("bl_1password", "blacklist_process", "1Password", "1Password.exe"),
    ("bl_dashlane", "blacklist_process", "Dashlane", "Dashlane.exe"),
    ("bl_lastpass", "blacklist_process", "LastPass", "LastPass.exe"),
    ("bl_enpass", "blacklist_process", "Enpass", "Enpass.exe"),
    // 9 条常见 URL 跟踪参数
    ("url_utm", "url_tracking_param", "UTM 参数", "utm_*"),
    ("url_spm", "url_tracking_param", "SPM", "spm"),
    ("url_fbclid", "url_tracking_param", "fbclid", "fbclid"),
    ("url_gclid", "url_tracking_param", "gclid", "gclid"),
    ("url_msclkid", "url_tracking_param", "msclkid", "msclkid"),
    ("url_mc_eid", "url_tracking_param", "mc_eid", "mc_eid"),
    ("url_igshid", "url_tracking_param", "igshid", "igshid"),
    ("url_yclid", "url_tracking_param", "yclid", "yclid"),
    ("url_hsenc", "url_tracking_param", "_hsenc", "_hsenc"),
    // 8 类内置敏感脱敏规则开关项（实际匹配与校验位验证由 Phase 1.4 redact 引擎执行）
    ("redact_cloud_key", "redact", "云服务/平台密钥前缀", "builtin:cloud_key"),
    ("redact_generic_token", "redact", "通用 Token / JWT", "builtin:generic_token"),
    ("redact_private_key", "redact", "SSH/PEM 私钥块", "builtin:private_key"),
    ("redact_phone_cn", "redact", "中国大陆手机号", "builtin:phone_cn"),
    ("redact_email", "redact", "电子邮箱", "builtin:email"),
    ("redact_id_card_cn", "redact", "居民身份证号（含校验位）", "builtin:id_card_cn"),
    ("redact_bank_card", "redact", "银行卡号（含 Luhn 校验）", "builtin:bank_card"),
    ("redact_win_user_path", "redact", "Windows 用户目录路径", "builtin:win_user_path"),
];

/// 读取当前数据库 Schema 版本号
pub fn read_schema_version(conn: &Connection) -> Result<i32, AppError> {
    let version = conn.query_row("PRAGMA user_version;", [], |row| row.get::<_, i32>(0))?;
    Ok(version)
}

/// 顺序执行数据库迁移并幂等写入内置设置与规则
pub fn run_migrations(conn: &mut Connection) -> Result<i32, AppError> {
    let current = read_schema_version(conn)?;
    if current < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_V1_SCHEMA)?;

        for &(key, value) in DEFAULT_SETTINGS {
            tx.execute(
                "INSERT OR IGNORE INTO settings (key, value) VALUES (?1, ?2)",
                [key, value],
            )?;
        }

        for &(id, kind, name, pattern) in BUILTIN_RULES {
            tx.execute(
                "INSERT OR IGNORE INTO rules (id, kind, name, pattern, enabled, builtin) VALUES (?1, ?2, ?3, ?4, 1, 1)",
                [id, kind, name, pattern],
            )?;
        }

        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }

    let current = read_schema_version(conn)?;
    if current < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(MIGRATION_V2_SCHEMA)?;
        // MCP 本地只读接口默认关闭，需由用户在设置页手动开启
        tx.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('mcp_enabled', 'false')",
            [],
        )?;
        tx.pragma_update(None, "user_version", 2)?;
        tx.commit()?;
    }

    let current = read_schema_version(conn)?;
    if current < 3 {
        let tx = conn.transaction()?;
        // 将旧版默认三键热键平滑升级为方案 A（Alt+V/Q/W/X），保留用户自定义的其他绑定
        for &(key, old_val, new_val) in &[
            ("hotkey_toggle_panel", "\"Alt+Shift+V\"", "\"Alt+V\""),
            ("hotkey_queue_paste", "\"Alt+Shift+Q\"", "\"Alt+Q\""),
            ("hotkey_capture_window", "\"Alt+Shift+W\"", "\"Alt+W\""),
            ("hotkey_capture_region", "\"Alt+Shift+X\"", "\"Alt+X\""),
        ] {
            tx.execute(
                "UPDATE settings SET value = ?1 WHERE key = ?2 AND value = ?3",
                [new_val, key, old_val],
            )?;
        }
        tx.pragma_update(None, "user_version", LATEST_SCHEMA_VERSION)?;
        tx.commit()?;
    }

    read_schema_version(conn)
}
