//! 本地只读 MCP 状态查询、开关控制与访问审计 IPC 命令

use crate::db::models::McpAccessLog;
use crate::error::AppError;
use crate::state::AppState;
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

/// 返回给前端设置页的 MCP 服务状态与客户端配置模板
#[derive(Debug, Clone, Serialize)]
pub struct McpStatusInfo {
    pub enabled: bool,
    pub transport: &'static str,
    pub executable_path: String,
    pub config_snippet: String,
    pub recent_log_count: usize,
}

/// 生成供 Claude Desktop / Cursor / Antigravity 直接粘贴的 mcpServers 配置 JSON
fn build_mcp_config_snippet(executable_path: &str) -> String {
    let payload = serde_json::json!({
        "mcpServers": {
            "shelfclip": {
                "command": executable_path,
                "args": ["--mcp-stdio"]
            }
        }
    });
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
}

/// 读取当前 MCP 开关状态、可执行文件路径与配置示例
#[tauri::command]
pub fn get_mcp_status(state: State<'_, AppState>) -> Result<McpStatusInfo, AppError> {
    let enabled = state.db.get_bool_setting("mcp_enabled", false);
    let executable_path = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| "shelfclip.exe".to_string());
    let config_snippet = build_mcp_config_snippet(&executable_path);
    let recent_log_count = state.db.list_mcp_access_logs(200)?.len();

    Ok(McpStatusInfo {
        enabled,
        transport: "stdio",
        executable_path,
        config_snippet,
        recent_log_count,
    })
}

/// 开启或关闭本地只读 MCP 接口（持久化至 SQLite，实时对 stdio 子进程生效）
#[tauri::command]
pub fn set_mcp_enabled(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, AppError> {
    state
        .db
        .set_setting("mcp_enabled", if enabled { "true" } else { "false" })?;
    let _ = app.emit("mcp-status-changed", enabled);
    tracing::info!(enabled, "本地只读 MCP 开关已更新");
    Ok(enabled)
}

/// 读取最近的 MCP 访问审计记录（不含任何剪贴板正文）
#[tauri::command]
pub fn list_mcp_access_logs(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<McpAccessLog>, AppError> {
    state.db.list_mcp_access_logs(limit.unwrap_or(50))
}

/// 清空全部 MCP 访问审计记录
#[tauri::command]
pub fn clear_mcp_access_logs(state: State<'_, AppState>) -> Result<usize, AppError> {
    state.db.clear_mcp_access_logs()
}
