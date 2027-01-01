//! Phase 6：本地只读 MCP（Model Context Protocol）服务端（stdio 传输）
//!
//! 安全边界（严格对齐规格书 §9 Phase 6）：
//! - 默认关闭：每次工具/资源读取前均实时查询 SQLite `settings.mcp_enabled`，关闭后即时生效；
//! - 零网络监听：仅通过 stdin/stdout（换行分隔 JSON-RPC 2.0）与本地 AI 客户端通信；
//! - 严格只读：仅暴露 `list_clips` / `search_clips` / `get_clip` 与两项只读资源；
//! - 敏感强制脱敏：命中敏感标记或非 `plain` 存储的条目绝不解密 DPAPI、绝不暴露原文或密文；
//! - 访问审计：仅记录时间、客户端名、方法/工具、参数摘要、条数与状态，不记录剪贴板正文。

use crate::db::models::{now_epoch_ms, ClipItem, ContentType, PayloadFormat, StorageMode, Zone};
use crate::db::Database;
use crate::error::AppError;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};

const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";
const MAX_RETURN_LIMIT: usize = 50;
const DEFAULT_RETURN_LIMIT: usize = 20;
const MAX_DETAIL_TEXT_CHARS: usize = 32_768;
const MAX_ARGS_SUMMARY_CHARS: usize = 80;

const RESOURCE_QUEUE_RECENT: &str = "shelfclip://queue/recent";
const RESOURCE_PINNED_LIST: &str = "shelfclip://pinned/list";

/// 按 Unicode 字符边界安全截断字符串
fn truncate_chars(raw: &str, max_chars: usize) -> (String, bool) {
    let mut iter = raw.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    let truncated = iter.next().is_some();
    (collected, truncated)
}

/// 构造无敏感正文的脱敏摘要（供参数审计使用）
fn summarize_args(summary: String) -> String {
    let single_line = summary.replace(['\r', '\n'], " ");
    let (short, truncated) = truncate_chars(single_line.trim(), MAX_ARGS_SUMMARY_CHARS);
    if truncated {
        format!("{short}…")
    } else {
        short
    }
}

/// 判断条目是否必须强制脱敏
fn is_sensitive_item(item: &ClipItem) -> bool {
    item.has_sensitive || item.storage_mode != StorageMode::Plain
}

/// 构造列表/搜索场景的脱敏条目 JSON（绝不包含原文载荷）
fn build_safe_clip_summary(item: &ClipItem) -> Value {
    let redacted = is_sensitive_item(item);
    json!({
        "id": item.id,
        "zone": item.zone.as_str(),
        "content_type": item.content_type.as_str(),
        "preview_text": item.preview_text,
        "source_app": item.source_app,
        "has_sensitive": item.has_sensitive,
        "sensitive_tags": item.sensitive_tags,
        "redacted": redacted,
        "created_at": item.created_at,
        "use_count": item.use_count,
        "width": item.width,
        "height": item.height,
    })
}

/// 解析可选分区参数（"queue" | "pinned" | "all"）
fn parse_zone_filter(raw: Option<&str>) -> Option<Zone> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("queue") => Some(Zone::Queue),
        Some("pinned") => Some(Zone::Pinned),
        _ => None,
    }
}

/// 解析可选内容类型过滤参数
fn parse_content_type_filter(raw: Option<&str>) -> Option<ContentType> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("text") => Some(ContentType::Text),
        Some("code") => Some(ContentType::Code),
        Some("log") => Some(ContentType::Log),
        Some("url") => Some(ContentType::Url),
        Some("color") => Some(ContentType::Color),
        Some("image") => Some(ContentType::Image),
        Some("files") => Some(ContentType::Files),
        _ => None,
    }
}

/// 构造 JSON-RPC 成功响应
fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// 构造 JSON-RPC 错误响应
fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}

/// 本地只读 MCP JSON-RPC 状态机（与 stdio 解耦，便于单元测试）
pub struct McpServerHandler {
    db: Database,
    client_name: Option<String>,
}

impl McpServerHandler {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            client_name: None,
        }
    }

    /// 检查 MCP 是否在设置中处于启用状态（每次调用实时读取 DB，保证一键关闭即刻生效）
    fn is_enabled(&self) -> bool {
        self.db.get_bool_setting("mcp_enabled", false)
    }

    /// 写入审计日志（忽略审计失败以避免阻塞正常返回）
    fn log_access(
        &self,
        method: &str,
        tool_name: Option<&str>,
        args_summary: Option<String>,
        result_count: usize,
        status: &str,
    ) {
        let _ = self.db.insert_mcp_access_log(
            self.client_name.as_deref(),
            method,
            tool_name,
            args_summary.as_deref(),
            result_count as i64,
            status,
            now_epoch_ms(),
        );
    }

    /// 处理单行 JSON-RPC 输入，通知消息返回 None
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(val) => val,
            Err(_) => {
                let err_resp = jsonrpc_error(Value::Null, -32700, "Parse error");
                return serde_json::to_string(&err_resp).ok();
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // JSON-RPC 通知（无 id）不输出响应
        let Some(req_id) = id else {
            if method == "notifications/initialized" || method == "notifications/cancelled" {
                return None;
            }
            return None;
        };

        let response = match method {
            "initialize" => self.handle_initialize(req_id, &params),
            "ping" => jsonrpc_ok(req_id, json!({})),
            "tools/list" => self.handle_tools_list(req_id),
            "tools/call" => self.handle_tools_call(req_id, &params),
            "resources/list" => self.handle_resources_list(req_id),
            "resources/read" => self.handle_resources_read(req_id, &params),
            _ => jsonrpc_error(req_id, -32601, "Method not found"),
        };

        serde_json::to_string(&response).ok()
    }

    fn handle_initialize(&mut self, id: Value, params: &Value) -> Value {
        if let Some(name) = params
            .get("clientInfo")
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
        {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                let (safe_name, _) = truncate_chars(trimmed, 64);
                self.client_name = Some(safe_name);
            }
        }

        let protocol_version = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(DEFAULT_PROTOCOL_VERSION);

        self.log_access("initialize", None, None, 0, "ok");

        jsonrpc_ok(
            id,
            json!({
                "protocolVersion": protocol_version,
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "shelfclip-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )
    }

    fn handle_tools_list(&self, id: Value) -> Value {
        let readonly_annotations = json!({
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        });

        jsonrpc_ok(
            id,
            json!({
                "tools": [
                    {
                        "name": "list_clips",
                        "description": "只读列出 ShelfClip 暂存区或 Pin 区的剪贴板脱敏摘要（不含敏感原文）。",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "zone": {
                                    "type": "string",
                                    "enum": ["queue", "pinned", "all"],
                                    "description": "分区筛选，默认 all。"
                                },
                                "content_type": {
                                    "type": "string",
                                    "enum": ["text", "code", "log", "url", "color", "image", "files"],
                                    "description": "可选内容类型过滤。"
                                },
                                "limit": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": 50,
                                    "default": 20,
                                    "description": "返回条数上限（1-50）。"
                                }
                            },
                            "additionalProperties": false
                        },
                        "annotations": readonly_annotations
                    },
                    {
                        "name": "search_clips",
                        "description": "按关键词只读检索剪贴板脱敏摘要与非敏感正文（绝不匹配敏感原文）。",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "query": {
                                    "type": "string",
                                    "description": "检索关键词。"
                                },
                                "zone": {
                                    "type": "string",
                                    "enum": ["queue", "pinned", "all"],
                                    "description": "可选分区筛选，默认 all。"
                                },
                                "limit": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": 50,
                                    "default": 20
                                }
                            },
                            "required": ["query"],
                            "additionalProperties": false
                        },
                        "annotations": readonly_annotations
                    },
                    {
                        "name": "get_clip",
                        "description": "按 ID 只读获取单条剪贴板详情；敏感条目仅返回脱敏摘要，不解密也不返回原文。",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "id": {
                                    "type": "string",
                                    "description": "条目 ID。"
                                }
                            },
                            "required": ["id"],
                            "additionalProperties": false
                        },
                        "annotations": readonly_annotations
                    }
                ]
            }),
        )
    }

    fn disabled_tool_result(&self, id: Value, method: &str, tool_name: Option<&str>) -> Value {
        self.log_access(method, tool_name, None, 0, "denied_disabled");
        jsonrpc_ok(
            id,
            json!({
                "isError": true,
                "content": [{
                    "type": "text",
                    "text": "ShelfClip MCP 接口当前已关闭，请在 ShelfClip 设置 -> MCP 中手动开启。"
                }]
            }),
        )
    }

    fn handle_tools_call(&self, id: Value, params: &Value) -> Value {
        let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

        if !self.is_enabled() {
            return self.disabled_tool_result(id, "tools/call", Some(tool_name));
        }

        match tool_name {
            "list_clips" => self.tool_list_clips(id, &args),
            "search_clips" => self.tool_search_clips(id, &args),
            "get_clip" => self.tool_get_clip(id, &args),
            _ => {
                self.log_access("tools/call", Some(tool_name), None, 0, "error");
                jsonrpc_ok(
                    id,
                    json!({
                        "isError": true,
                        "content": [{
                            "type": "text",
                            "text": format!("未知只读工具: {tool_name}")
                        }]
                    }),
                )
            }
        }
    }

    fn tool_list_clips(&self, id: Value, args: &Value) -> Value {
        let zone_raw = args.get("zone").and_then(Value::as_str);
        let type_raw = args.get("content_type").and_then(Value::as_str);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(1, MAX_RETURN_LIMIT))
            .unwrap_or(DEFAULT_RETURN_LIMIT);

        let zone_filter = parse_zone_filter(zone_raw);
        let type_filter = parse_content_type_filter(type_raw);
        let summary = summarize_args(format!(
            "zone={}, type={}, limit={}",
            zone_raw.unwrap_or("all"),
            type_raw.unwrap_or("any"),
            limit
        ));

        let items = match self.db.list_items(zone_filter, None) {
            Ok(list) => list,
            Err(err) => {
                self.log_access("tools/call", Some("list_clips"), Some(summary), 0, "error");
                return jsonrpc_ok(
                    id,
                    json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("读取列表失败: {err}") }]
                    }),
                );
            }
        };

        let results: Vec<Value> = items
            .iter()
            .filter(|item| type_filter.is_none_or(|t| item.content_type == t))
            .take(limit)
            .map(build_safe_clip_summary)
            .collect();

        let count = results.len();
        self.log_access("tools/call", Some("list_clips"), Some(summary), count, "ok");

        let payload_text = serde_json::to_string_pretty(&json!({
            "count": count,
            "items": results
        }))
        .unwrap_or_else(|_| "{}".to_string());

        jsonrpc_ok(
            id,
            json!({
                "content": [{ "type": "text", "text": payload_text }]
            }),
        )
    }

    fn tool_search_clips(&self, id: Value, args: &Value) -> Value {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let zone_raw = args.get("zone").and_then(Value::as_str);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(1, MAX_RETURN_LIMIT))
            .unwrap_or(DEFAULT_RETURN_LIMIT);

        let (safe_q, _) = truncate_chars(query, 32);
        let summary = summarize_args(format!(
            "q=\"{}\", zone={}, limit={}",
            safe_q,
            zone_raw.unwrap_or("all"),
            limit
        ));

        if query.is_empty() {
            self.log_access(
                "tools/call",
                Some("search_clips"),
                Some(summary),
                0,
                "error",
            );
            return jsonrpc_ok(
                id,
                json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "参数 query 不能为空。" }]
                }),
            );
        }

        let zone_filter = parse_zone_filter(zone_raw);
        let items = match self.db.list_items(zone_filter, Some(query)) {
            Ok(list) => list,
            Err(err) => {
                self.log_access(
                    "tools/call",
                    Some("search_clips"),
                    Some(summary),
                    0,
                    "error",
                );
                return jsonrpc_ok(
                    id,
                    json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("搜索失败: {err}") }]
                    }),
                );
            }
        };

        let results: Vec<Value> = items
            .iter()
            .take(limit)
            .map(build_safe_clip_summary)
            .collect();

        let count = results.len();
        self.log_access(
            "tools/call",
            Some("search_clips"),
            Some(summary),
            count,
            "ok",
        );

        let payload_text = serde_json::to_string_pretty(&json!({
            "query": query,
            "count": count,
            "items": results
        }))
        .unwrap_or_else(|_| "{}".to_string());

        jsonrpc_ok(
            id,
            json!({
                "content": [{ "type": "text", "text": payload_text }]
            }),
        )
    }

    fn tool_get_clip(&self, id: Value, args: &Value) -> Value {
        let item_id = args
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let summary = summarize_args(format!("id={item_id}"));

        if item_id.is_empty() {
            self.log_access("tools/call", Some("get_clip"), Some(summary), 0, "error");
            return jsonrpc_ok(
                id,
                json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "参数 id 不能为空。" }]
                }),
            );
        }

        let item = match self.db.get_clip_item_by_id(item_id) {
            Ok(Some(found)) => found,
            Ok(None) => {
                self.log_access(
                    "tools/call",
                    Some("get_clip"),
                    Some(summary),
                    0,
                    "not_found",
                );
                return jsonrpc_ok(
                    id,
                    json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("未找到条目: {item_id}") }]
                    }),
                );
            }
            Err(err) => {
                self.log_access("tools/call", Some("get_clip"), Some(summary), 0, "error");
                return jsonrpc_ok(
                    id,
                    json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("读取条目失败: {err}") }]
                    }),
                );
            }
        };

        let mut detail = build_safe_clip_summary(&item);
        if is_sensitive_item(&item) {
            // 敏感红线：绝不查询或解密 data_text，仅返回脱敏 preview_text 与提示
            if let Some(obj) = detail.as_object_mut() {
                obj.insert("text".to_string(), json!(item.preview_text));
                obj.insert("truncated".to_string(), json!(false));
                obj.insert(
                    "redaction_notice".to_string(),
                    json!("敏感条目仅返回脱敏摘要，不暴露原文"),
                );
            }
        } else if let Ok(payloads) = self.db.get_item_payloads(&item.id) {
            if let Some(text_payload) = payloads.iter().find(|p| p.format == PayloadFormat::Text) {
                let raw_text = text_payload.data_text.as_deref().unwrap_or("");
                let (safe_text, truncated) = truncate_chars(raw_text, MAX_DETAIL_TEXT_CHARS);
                if let Some(obj) = detail.as_object_mut() {
                    obj.insert("text".to_string(), json!(safe_text));
                    obj.insert("truncated".to_string(), json!(truncated));
                }
            }
            if let Some(img_payload) = payloads.iter().find(|p| p.format == PayloadFormat::Image) {
                if let Some(obj) = detail.as_object_mut() {
                    obj.insert("file_path".to_string(), json!(img_payload.file_path));
                    obj.insert("width".to_string(), json!(img_payload.width));
                    obj.insert("height".to_string(), json!(img_payload.height));
                }
            }
        }

        self.log_access("tools/call", Some("get_clip"), Some(summary), 1, "ok");

        let payload_text = serde_json::to_string_pretty(&detail).unwrap_or_else(|_| "{}".to_string());
        jsonrpc_ok(
            id,
            json!({
                "content": [{ "type": "text", "text": payload_text }]
            }),
        )
    }

    fn handle_resources_list(&self, id: Value) -> Value {
        jsonrpc_ok(
            id,
            json!({
                "resources": [
                    {
                        "uri": RESOURCE_QUEUE_RECENT,
                        "name": "Recent Queue Clips",
                        "description": "暂存队列最近 20 条脱敏摘要（只读）。",
                        "mimeType": "application/json"
                    },
                    {
                        "uri": RESOURCE_PINNED_LIST,
                        "name": "Pinned Clips",
                        "description": "Pin 钉选区前 50 条脱敏摘要（只读）。",
                        "mimeType": "application/json"
                    }
                ]
            }),
        )
    }

    fn handle_resources_read(&self, id: Value, params: &Value) -> Value {
        let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
        if !self.is_enabled() {
            return self.disabled_tool_result(id, "resources/read", Some(uri));
        }

        let (zone, limit) = match uri {
            RESOURCE_QUEUE_RECENT => (Zone::Queue, 20usize),
            RESOURCE_PINNED_LIST => (Zone::Pinned, 50usize),
            _ => {
                self.log_access("resources/read", Some(uri), None, 0, "not_found");
                return jsonrpc_error(id, -32002, "Resource not found");
            }
        };

        let items = match self.db.list_items(Some(zone), None) {
            Ok(list) => list,
            Err(err) => {
                self.log_access("resources/read", Some(uri), None, 0, "error");
                return jsonrpc_error(id, -32603, &format!("读取资源失败: {err}"));
            }
        };

        let results: Vec<Value> = items
            .iter()
            .take(limit)
            .map(build_safe_clip_summary)
            .collect();
        let count = results.len();
        self.log_access("resources/read", Some(uri), None, count, "ok");

        let body = serde_json::to_string_pretty(&json!({
            "uri": uri,
            "count": count,
            "items": results
        }))
        .unwrap_or_else(|_| "{}".to_string());

        jsonrpc_ok(
            id,
            json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": body
                }]
            }),
        )
    }
}

/// 启动基于 stdin/stdout 的只读 MCP JSON-RPC 循环（严禁向 stdout 输出任何非协议文本）
pub fn run_stdio_loop(db: Database) -> Result<(), AppError> {
    let mut handler = McpServerHandler::new(db);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    for line_result in reader.lines() {
        let line = line_result?;
        if let Some(reply) = handler.handle_line(&line) {
            writeln!(writer, "{reply}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{compute_content_hash, NewClipItemInput, NewClipPayloadInput};
    use crate::platform::dpapi;

    fn seed_test_db(mcp_enabled: bool) -> (Database, String, String, String, String) {
        let db = Database::open_in_memory().expect("创建内存 SQLite 失败");
        db.set_setting("mcp_enabled", if mcp_enabled { "true" } else { "false" })
            .expect("设置 mcp_enabled 失败");

        let plain_secret_text = "普通备忘：今天记得提交周报 https://example.com";
        let plain_id = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: vec![],
                preview_text: Some(plain_secret_text.to_string()),
                content_hash: compute_content_hash(plain_secret_text.as_bytes()),
                source_app: Some("Notepad.exe".to_string()),
                source_title: None,
                has_sensitive: false,
                sensitive_tags: vec![],
                storage_mode: StorageMode::Plain,
                created_at: 1000,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: Some(plain_secret_text.to_string()),
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(plain_secret_text.len() as i64),
                    width: None,
                    height: None,
                }],
            })
            .expect("插入明文失败")
            .item_id;

        // 模拟仅内存敏感条目（DB 中 data_text 为 NULL，preview 已脱敏）
        let memory_secret_token = "sk-proj-SUPER_SECRET_MEM_99887766";
        let mem_id = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: vec![],
                preview_text: Some("sk-****7766".to_string()),
                content_hash: compute_content_hash(memory_secret_token.as_bytes()),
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
                    byte_size: Some(memory_secret_token.len() as i64),
                    width: None,
                    height: None,
                }],
            })
            .expect("插入内存敏感项失败")
            .item_id;

        // 模拟已 Pin 的 DPAPI 加密敏感条目
        let dpapi_secret_token = "ghp_DPAPI_SECRET_TOKEN_1122334455";
        let ciphertext = dpapi::protect_to_base64(dpapi_secret_token)
            .expect("DPAPI 加密测试数据失败");
        let dpapi_id = db
            .insert_or_bump_clip(NewClipItemInput {
                content_type: ContentType::Text,
                feature_tags: vec![],
                preview_text: Some("ghp_****4455".to_string()),
                content_hash: compute_content_hash(dpapi_secret_token.as_bytes()),
                source_app: Some("WindowsTerminal.exe".to_string()),
                source_title: None,
                has_sensitive: true,
                sensitive_tags: vec!["cloud_key".to_string()],
                storage_mode: StorageMode::Dpapi,
                created_at: 3000,
                payloads: vec![NewClipPayloadInput {
                    format: PayloadFormat::Text,
                    data_text: Some(ciphertext.clone()),
                    file_path: None,
                    thumb_path: None,
                    byte_size: Some(dpapi_secret_token.len() as i64),
                    width: None,
                    height: None,
                }],
            })
            .expect("插入 DPAPI 敏感项失败")
            .item_id;
        db.set_item_pinned(&dpapi_id, true, None).expect("Pin DPAPI 项失败");

        (db, plain_id, mem_id, dpapi_id, ciphertext)
    }

    #[test]
    fn test_mcp_disabled_by_default_blocks_calls_and_logs_denial() {
        let (db, _, _, _, _) = seed_test_db(false);
        let mut handler = McpServerHandler::new(db);

        let init_resp = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","clientInfo":{"name":"test-ai"}}}"#)
            .expect("initialize 必须返回响应");
        assert!(init_resp.contains("shelfclip-mcp"));

        let call_resp = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_clips","arguments":{}}}"#)
            .expect("tools/call 必须返回响应");
        let parsed: Value = serde_json::from_str(&call_resp).expect("解析 JSON 响应");
        assert_eq!(parsed["result"]["isError"], json!(true));
        assert!(call_resp.contains("已关闭"));

        let res_resp = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"shelfclip://queue/recent"}}"#)
            .expect("resources/read 必须返回响应");
        let res_parsed: Value = serde_json::from_str(&res_resp).expect("解析 JSON 响应");
        assert_eq!(res_parsed["result"]["isError"], json!(true));

        let logs = handler.db.list_mcp_access_logs(10).expect("读取审计日志");
        assert_eq!(logs.len(), 3);
        assert_eq!(logs[0].status, "denied_disabled");
        assert_eq!(logs[0].client_name.as_deref(), Some("test-ai"));
    }

    #[test]
    fn test_mcp_readonly_tools_never_expose_sensitive_or_ciphertext() {
        let (db, plain_id, mem_id, dpapi_id, ciphertext) = seed_test_db(true);
        let mut handler = McpServerHandler::new(db);

        let tools_resp = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#)
            .expect("tools/list 响应");
        assert!(tools_resp.contains("list_clips"));
        assert!(tools_resp.contains("search_clips"));
        assert!(tools_resp.contains("get_clip"));
        assert!(tools_resp.contains("\"readOnlyHint\":true"));

        // 1. list_clips 返回脱敏摘要
        let list_resp = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_clips","arguments":{"zone":"all","limit":10}}}"#)
            .expect("list_clips 响应");
        assert!(list_resp.contains(&plain_id));
        assert!(list_resp.contains("sk-****7766"));
        assert!(list_resp.contains("ghp_****4455"));
        assert!(!list_resp.contains("SUPER_SECRET_MEM"));
        assert!(!list_resp.contains("DPAPI_SECRET_TOKEN"));
        assert!(!list_resp.contains(&ciphertext));

        // 2. search_clips 绝不命中敏感原文
        let search_secret = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search_clips","arguments":{"query":"DPAPI_SECRET"}}}"#)
            .expect("search_clips 响应");
        let search_outer: Value = serde_json::from_str(&search_secret).expect("解析外层响应");
        let search_inner: Value = serde_json::from_str(
            search_outer["result"]["content"][0]["text"]
                .as_str()
                .expect("读取 text 内容"),
        )
        .expect("解析内层 JSON");
        assert_eq!(search_inner["count"], json!(0));

        // 3. get_clip 明文项返回正文
        let get_plain = handler
            .handle_line(&format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"get_clip","arguments":{{"id":"{plain_id}"}}}}}}"#
            ))
            .expect("get_clip 明文响应");
        let plain_outer: Value = serde_json::from_str(&get_plain).expect("解析外层响应");
        let plain_inner: Value = serde_json::from_str(
            plain_outer["result"]["content"][0]["text"]
                .as_str()
                .expect("读取 text 内容"),
        )
        .expect("解析内层 JSON");
        assert_eq!(plain_inner["redacted"], json!(false));
        assert!(plain_inner["text"].as_str().unwrap_or("").contains("今天记得提交周报"));

        // 4. get_clip 内存敏感项与 DPAPI 加密项均仅返回脱敏摘要，绝不包含原文或密文
        for target_id in [&mem_id, &dpapi_id] {
            let resp = handler
                .handle_line(&format!(
                    r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"get_clip","arguments":{{"id":"{target_id}"}}}}}}"#
                ))
                .expect("get_clip 敏感响应");
            assert!(resp.contains("仅返回脱敏摘要"));
            assert!(!resp.contains("SUPER_SECRET_MEM"));
            assert!(!resp.contains("DPAPI_SECRET_TOKEN"));
            assert!(!resp.contains(&ciphertext));
        }

        // 5. resources/read 验证
        let pin_res = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"shelfclip://pinned/list"}}"#)
            .expect("resources/read 响应");
        assert!(pin_res.contains("ghp_****4455"));
        assert!(!pin_res.contains(&ciphertext));

        // 6. 运行中一键关闭后，下一次调用立刻被拒绝
        handler
            .db
            .set_setting("mcp_enabled", "false")
            .expect("动态关闭 MCP 失败");
        let after_off = handler
            .handle_line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"list_clips","arguments":{}}}"#)
            .expect("关闭后响应");
        let parsed: Value = serde_json::from_str(&after_off).expect("解析响应");
        assert_eq!(parsed["result"]["isError"], json!(true));
    }

    #[test]
    fn test_mcp_access_log_cap_200_and_clear() {
        let db = Database::open_in_memory().expect("创建内存库");
        for idx in 0..210 {
            db.insert_mcp_access_log(
                Some("client"),
                "tools/call",
                Some("list_clips"),
                Some(&format!("idx={idx}")),
                1,
                "ok",
                1000 + idx,
            )
            .expect("写入日志");
        }
        let logs = db.list_mcp_access_logs(200).expect("查询日志");
        assert_eq!(logs.len(), 200);
        assert_eq!(logs[0].args_summary.as_deref(), Some("idx=209"));

        let removed = db.clear_mcp_access_logs().expect("清空日志");
        assert_eq!(removed, 200);
        assert!(db.list_mcp_access_logs(10).expect("查询").is_empty());
    }
}
