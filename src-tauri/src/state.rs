//! 应用全局共享状态

use crate::clipboard::listener::ClipboardListener;
use crate::clipboard::pause::PauseController;
use crate::db::Database;
use crate::hotkey::{HotkeyAction, HotkeyStatus};
use crate::paths::AppPaths;
use crate::pipeline::secret_store::MemorySecretStore;
use crate::platform::os_compat::OsCompatInfo;
use crate::platform::window::TargetWindowInfo;
use crate::tray::TrayHandles;
use crate::undo::UndoManager;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tracing_appender::non_blocking::WorkerGuard;

/// 应用级运行时状态（随 Tauri App 生命周期存活）
pub struct AppState {
    pub paths: AppPaths,
    pub os_compat: OsCompatInfo,
    pub db: Arc<Database>,
    pub pause_controller: Arc<PauseController>,
    pub memory_secrets: Arc<MemorySecretStore>,
    pub undo_manager: Arc<UndoManager>,
    pub last_self_seq: Arc<AtomicU32>,
    /// 呼出面板前记录的外部前台目标窗口
    pub last_target_window: Mutex<Option<TargetWindowInfo>>,
    /// 全局热键注册状态（用于前端与设置页标红展示冲突）
    pub hotkey_statuses: Mutex<Vec<HotkeyStatus>>,
    /// 热键 ID -> 动作映射
    pub hotkey_bindings: Mutex<Vec<(u32, HotkeyAction)>>,
    /// 队列消费模式开关
    pub queue_mode_enabled: AtomicBool,
    /// 设置页/右键菜单等打开时临时暂停失焦自动隐藏
    pub auto_hide_suspended: AtomicBool,
    /// 无感粘贴焦点切回期间抑制 Focused(false) 重复触发隐藏
    pub is_pasting: AtomicBool,
    /// 防止边缘吸附程序化 set_position 触发递归 Moved 事件
    pub is_programmatic_move: AtomicBool,
    /// 最近一次呼出时间（150ms 防抖避免呼出瞬间误触发失焦隐藏）
    pub last_shown_at: Mutex<Option<Instant>>,
    /// 系统托盘句柄（需长期持有防止图标消失）
    pub tray_handles: Mutex<Option<TrayHandles>>,
    clipboard_listener: Mutex<Option<ClipboardListener>>,
    /// 持有日志后台线程 Guard，防止退出前丢弃未刷盘日志
    _log_guard: Mutex<Option<WorkerGuard>>,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: AppPaths,
        os_compat: OsCompatInfo,
        db: Arc<Database>,
        pause_controller: Arc<PauseController>,
        memory_secrets: Arc<MemorySecretStore>,
        undo_manager: Arc<UndoManager>,
        last_self_seq: Arc<AtomicU32>,
        initial_queue_mode: bool,
        clipboard_listener: Option<ClipboardListener>,
        log_guard: Option<WorkerGuard>,
    ) -> Self {
        Self {
            paths,
            os_compat,
            db,
            pause_controller,
            memory_secrets,
            undo_manager,
            last_self_seq,
            last_target_window: Mutex::new(None),
            hotkey_statuses: Mutex::new(Vec::new()),
            hotkey_bindings: Mutex::new(Vec::new()),
            queue_mode_enabled: AtomicBool::new(initial_queue_mode),
            auto_hide_suspended: AtomicBool::new(false),
            is_pasting: AtomicBool::new(false),
            is_programmatic_move: AtomicBool::new(false),
            last_shown_at: Mutex::new(None),
            tray_handles: Mutex::new(None),
            clipboard_listener: Mutex::new(clipboard_listener),
            _log_guard: Mutex::new(log_guard),
        }
    }

    /// 优雅停止后台剪贴板监听器（在进程退出前调用）
    pub fn stop_clipboard_listener(&self) {
        if let Ok(mut guard) = self.clipboard_listener.lock() {
            if let Some(mut listener) = guard.take() {
                listener.stop();
            }
        }
    }
}
