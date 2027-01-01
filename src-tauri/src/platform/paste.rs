//! 无感粘贴引擎：切回目标窗口、UIPI 拦截、修饰键释放等待、SendInput 注入与可选剪贴板恢复
//!
//! 严格遵循 Phase 0.2 实测结论与规格书 §4.6 优先级：
//! 不打断焦点 > 稳定性 > 功能丰富度。

use crate::clipboard::reader::ClipboardFormats;
use crate::clipboard::writer::{
    build_bundle_for_item, write_bundle, ClipboardBackup, ClipboardWriteBundle, CopyMode,
};
use crate::db::models::now_epoch_ms;
use crate::error::AppError;
use crate::platform::window::{capture_foreground_target, hide_main_panel};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use zeroize::Zeroizing;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsWindow, SetForegroundWindow,
};

/// 粘贴快捷键类型（支持按目标进程覆盖，如终端使用 Shift+Insert）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteShortcut {
    CtrlV,
    ShiftInsert,
}

/// 无感粘贴执行状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteStatus {
    Pasted,
    UipiBlocked,
    CopiedOnly,
}

/// 无感粘贴结果（返回前端用于轻提示反馈）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasteOutcome {
    pub status: PasteStatus,
    pub target_process: Option<String>,
    pub focus_restored: bool,
    pub message: String,
}

/// 队列粘贴执行状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuePasteStatus {
    Pasted,
    Empty,
    Disabled,
    UipiBlocked,
    CopiedOnly,
}

/// 队列粘贴结果（返回前端并同步广播 "queue-paste-result"）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuePasteOutcome {
    pub status: QueuePasteStatus,
    pub item_id: Option<String>,
    pub remaining: usize,
    pub target_process: Option<String>,
    pub message: String,
}

/// 解析队列消费顺序配置（默认先进先出 FIFO）
pub fn is_lifo_queue_order(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case("lifo")
}

/// RAII 守卫：在粘贴切换焦点期间抑制 Focused(false) 重复触发失焦隐藏，并防止并发重入
struct PastingGuard<'a> {
    state: &'a AppState,
}

impl<'a> PastingGuard<'a> {
    fn enter(state: &'a AppState) -> Self {
        state.is_pasting.store(true, Ordering::SeqCst);
        Self { state }
    }

    fn try_enter(state: &'a AppState) -> Option<Self> {
        state
            .is_pasting
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self { state })
    }
}

impl Drop for PastingGuard<'_> {
    fn drop(&mut self) {
        self.state.is_pasting.store(false, Ordering::SeqCst);
    }
}

/// 构造单次按键事件
fn key_event(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// 构造粘贴组合键序列（4 个事件：修饰键按下 -> 主键按下 -> 主键抬起 -> 修饰键抬起）
pub fn build_paste_inputs(shortcut: PasteShortcut) -> Vec<INPUT> {
    match shortcut {
        PasteShortcut::CtrlV => vec![
            key_event(VK_CONTROL, false),
            key_event(VK_V, false),
            key_event(VK_V, true),
            key_event(VK_CONTROL, true),
        ],
        PasteShortcut::ShiftInsert => vec![
            key_event(VK_SHIFT, false),
            key_event(VK_INSERT, false),
            key_event(VK_INSERT, true),
            key_event(VK_SHIFT, true),
        ],
    }
}

/// 根据目标进程名与设置 JSON 解析应使用的粘贴快捷键（忽略大小写）
pub fn resolve_shortcut_for_app(process_name: &str, overrides_json: &str) -> PasteShortcut {
    let Ok(map) = serde_json::from_str::<HashMap<String, String>>(overrides_json) else {
        return PasteShortcut::CtrlV;
    };
    let lower_target = process_name.trim().to_ascii_lowercase();
    for (proc_key, mode_val) in map {
        if proc_key.trim().to_ascii_lowercase() == lower_target {
            return match mode_val.trim().to_ascii_lowercase().as_str() {
                "shift_insert" | "shift+insert" => PasteShortcut::ShiftInsert,
                _ => PasteShortcut::CtrlV,
            };
        }
    }
    PasteShortcut::CtrlV
}

/// 检查物理修饰键是否全部松开，避免与用户的 Ctrl/Shift/Alt/Win 叠加触发错误快捷键
fn wait_for_modifiers_released(timeout: Duration) {
    const MODIFIER_VKS: [VIRTUAL_KEY; 10] = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
    ];
    let deadline = Instant::now() + timeout;
    loop {
        let any_down = unsafe {
            MODIFIER_VKS
                .iter()
                .any(|&vk| (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0)
                || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0
        };
        if !any_down || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 轮询确认目标窗口真正成为前台焦点（80ms 未成功时自动重试一次 SetForegroundWindow）
fn wait_for_foreground(target_hwnd: HWND, timeout: Duration) -> bool {
    let start = Instant::now();
    let deadline = start + timeout;
    let mut retried = false;

    loop {
        let current = unsafe { GetForegroundWindow() };
        if current == target_hwnd {
            return true;
        }
        if !retried && start.elapsed() >= Duration::from_millis(80) {
            retried = true;
            unsafe {
                let _ = SetForegroundWindow(target_hwnd);
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 将多格式剪贴板载荷包无感粘贴到呼出前的外部目标窗口（共享给条目粘贴与格式转换粘贴）
pub fn paste_bundle_to_target(
    app: &AppHandle,
    state: &AppState,
    bundle: &ClipboardWriteBundle,
    log_context: &str,
) -> Result<PasteOutcome, AppError> {
    let restore_after_paste = state
        .db
        .get_bool_setting("restore_clipboard_after_paste", false);
    let paste_delay_ms = state.db.get_usize_setting("paste_delay_ms", 50).min(1000) as u64;
    let overrides_json = state.db.get_string_setting("app_paste_shortcuts", "{}");

    // 1. 若开启“粘贴后恢复原剪贴板”，先捕获备份（瞬时失败仅记警告，不阻断粘贴）
    let formats = ClipboardFormats::register()?;
    let backup = if restore_after_paste {
        match ClipboardBackup::capture(&formats) {
            Ok(snapshot) => Some(snapshot),
            Err(err) => {
                tracing::warn!(error = %err, "备份原剪贴板失败，将跳过粘贴后恢复");
                None
            }
        }
    } else {
        None
    };

    // 2. 原子写入目标载荷（带 ShelfClip.Internal 防回环标记）
    let _ = write_bundle(bundle, &formats, &state.last_self_seq)?;

    // 3. 校验呼出前捕获的目标窗口有效性及 UIPI 管理员隔离状态
    let target = state.last_target_window.lock().ok().and_then(|g| g.clone());
    let Some(target_info) = target else {
        hide_main_panel(app);
        return Ok(PasteOutcome {
            status: PasteStatus::CopiedOnly,
            target_process: None,
            focus_restored: false,
            message: "已复制到剪贴板（未检测到目标窗口）".to_string(),
        });
    };

    let target_hwnd = HWND(target_info.hwnd as *mut core::ffi::c_void);
    let target_valid = target_info.hwnd != 0 && unsafe { IsWindow(target_hwnd).as_bool() };
    if !target_valid {
        hide_main_panel(app);
        return Ok(PasteOutcome {
            status: PasteStatus::CopiedOnly,
            target_process: Some(target_info.process_name),
            focus_restored: false,
            message: "目标窗口已关闭，已复制到剪贴板".to_string(),
        });
    }

    if target_info.uipi_blocked {
        hide_main_panel(app);
        tracing::info!(
            target = %target_info.process_name,
            "目标为管理员高权限窗口，受 UIPI 限制仅执行复制不发送按键"
        );
        return Ok(PasteOutcome {
            status: PasteStatus::UipiBlocked,
            target_process: Some(target_info.process_name.clone()),
            focus_restored: false,
            message: format!(
                "目标窗口 {} 为管理员权限，已复制到剪贴板，请手动按 Ctrl+V",
                target_info.process_name
            ),
        });
    }

    // 4. 在隐藏自身前先将焦点切回目标窗口（保留 Windows 前台转移信任链）
    let focus_restored = {
        let _guard = PastingGuard::enter(state);
        unsafe {
            let _ = SetForegroundWindow(target_hwnd);
        }
        hide_main_panel(app);
        wait_for_foreground(target_hwnd, Duration::from_millis(300))
    };

    if !focus_restored {
        tracing::warn!(target = %target_info.process_name, "未能切回目标窗口，跳过 SendInput");
        return Ok(PasteOutcome {
            status: PasteStatus::CopiedOnly,
            target_process: Some(target_info.process_name),
            focus_restored: false,
            message: "未能切回目标窗口，已复制到剪贴板，请手动粘贴".to_string(),
        });
    }

    // 5. 等待物理修饰键全部松开，并留出应用响应剪贴板变更的稳定延迟
    wait_for_modifiers_released(Duration::from_millis(1000));
    if paste_delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(paste_delay_ms));
    }

    // 6. 注入粘贴组合键
    let shortcut = resolve_shortcut_for_app(&target_info.process_name, &overrides_json);
    let inputs = build_paste_inputs(shortcut);
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        tracing::warn!(sent, expected = inputs.len(), "SendInput 未完整注入按键序列");
        return Ok(PasteOutcome {
            status: PasteStatus::CopiedOnly,
            target_process: Some(target_info.process_name),
            focus_restored: true,
            message: "按键注入被拦截，已复制到剪贴板，请手动粘贴".to_string(),
        });
    }

    // 7. 可选：等待目标应用读取粘贴板后再恢复原剪贴板内容（避免阻塞粘贴返回）
    if let Some(backup_snapshot) = backup {
        let last_self_seq = Arc::clone(&state.last_self_seq);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            if let Err(err) = backup_snapshot.restore(&formats, &last_self_seq) {
                tracing::warn!(error = %err, "粘贴后恢复原剪贴板失败");
            } else {
                tracing::debug!("已安全恢复原剪贴板内容（带防回环标记）");
            }
        });
    }

    tracing::info!(
        context = %log_context,
        target = %target_info.process_name,
        shortcut = ?shortcut,
        "无感粘贴完成"
    );

    Ok(PasteOutcome {
        status: PasteStatus::Pasted,
        target_process: Some(target_info.process_name),
        focus_restored: true,
        message: "已粘贴".to_string(),
    })
}

/// 执行条目无感粘贴全流程（应在 spawn_blocking 工作线程调用，避免阻塞异步运行时与 UI）
pub fn execute_seamless_paste(
    app: &AppHandle,
    state: &AppState,
    item_id: &str,
    mode: CopyMode,
) -> Result<PasteOutcome, AppError> {
    let bundle = build_bundle_for_item(&state.db, &state.memory_secrets, item_id, mode)?;
    let outcome = paste_bundle_to_target(app, state, &bundle, item_id)?;
    let _ = state.db.record_item_used(item_id, now_epoch_ms());
    Ok(outcome)
}

/// 直接将纯文本转换结果无感粘贴到目标窗口（不修改原条目）
pub fn execute_seamless_paste_text(
    app: &AppHandle,
    state: &AppState,
    text: Zeroizing<String>,
) -> Result<PasteOutcome, AppError> {
    let bundle = ClipboardWriteBundle {
        text: Some(text),
        ..Default::default()
    };
    paste_bundle_to_target(app, state, &bundle, "transform")
}

/// 执行队列消费粘贴（支持热键后台直接触发或面板内调用，防并发重入）
pub fn execute_queue_paste(
    app: &AppHandle,
    state: &AppState,
) -> Result<QueuePasteOutcome, AppError> {
    if !state.queue_mode_enabled.load(Ordering::SeqCst) {
        return Ok(QueuePasteOutcome {
            status: QueuePasteStatus::Disabled,
            item_id: None,
            remaining: 0,
            target_process: None,
            message: "队列模式未开启".to_string(),
        });
    }

    // 防止用户连按热键触发并发交错粘贴
    let Some(_paste_guard) = PastingGuard::try_enter(state) else {
        return Ok(QueuePasteOutcome {
            status: QueuePasteStatus::Disabled,
            item_id: None,
            remaining: state.db.count_unconsumed_queue().unwrap_or(0),
            target_process: None,
            message: "正在执行粘贴，请稍候".to_string(),
        });
    };

    let order_raw = state.db.get_string_setting("queue_order", "fifo");
    let lifo = is_lifo_queue_order(&order_raw);
    let Some(item_id) = state.db.next_unconsumed_queue_item_id(lifo)? else {
        crate::tray::flash_tray_notice(
            app,
            "ShelfClip：队列已全部消费完成",
            Duration::from_secs(2),
        );
        let outcome = QueuePasteOutcome {
            status: QueuePasteStatus::Empty,
            item_id: None,
            remaining: 0,
            target_process: None,
            message: "队列已全部消费完成".to_string(),
        };
        let _ = app.emit("queue-paste-result", outcome.clone());
        return Ok(outcome);
    };

    let panel_visible = app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    let target = if panel_visible {
        state.last_target_window.lock().ok().and_then(|g| g.clone())
    } else {
        capture_foreground_target(std::process::id())
    };

    let restore_after_paste = state
        .db
        .get_bool_setting("restore_clipboard_after_paste", false);
    let paste_delay_ms = state.db.get_usize_setting("paste_delay_ms", 50).min(1000) as u64;
    let overrides_json = state.db.get_string_setting("app_paste_shortcuts", "{}");

    // 1. 可选备份原剪贴板
    let formats = if restore_after_paste {
        ClipboardFormats::register().ok()
    } else {
        None
    };
    let backup = if let Some(ref fmts) = formats {
        match ClipboardBackup::capture(fmts) {
            Ok(snapshot) => Some(snapshot),
            Err(err) => {
                tracing::warn!(error = %err, "队列粘贴前备份原剪贴板失败");
                None
            }
        }
    } else {
        None
    };

    // 2. 原子写入目标条目（带防回环标记）
    crate::clipboard::writer::write_clip_item_to_clipboard(
        &state.db,
        &state.memory_secrets,
        &item_id,
        CopyMode::Original,
        &state.last_self_seq,
    )?;

    // 3. 校验目标窗口有效性（无有效目标时不标记已消费，避免丢失队列顺序）
    let Some(target_info) = target else {
        if panel_visible {
            hide_main_panel(app);
        }
        let remaining = state.db.count_unconsumed_queue().unwrap_or(0);
        let outcome = QueuePasteOutcome {
            status: QueuePasteStatus::CopiedOnly,
            item_id: Some(item_id),
            remaining,
            target_process: None,
            message: "未检测到目标窗口，已复制到剪贴板".to_string(),
        };
        let _ = app.emit("queue-paste-result", outcome.clone());
        return Ok(outcome);
    };

    let target_hwnd = HWND(target_info.hwnd as *mut core::ffi::c_void);
    let target_valid = target_info.hwnd != 0 && unsafe { IsWindow(target_hwnd).as_bool() };
    if !target_valid {
        if panel_visible {
            hide_main_panel(app);
        }
        let remaining = state.db.count_unconsumed_queue().unwrap_or(0);
        let outcome = QueuePasteOutcome {
            status: QueuePasteStatus::CopiedOnly,
            item_id: Some(item_id),
            remaining,
            target_process: Some(target_info.process_name),
            message: "目标窗口已关闭，已复制到剪贴板".to_string(),
        };
        let _ = app.emit("queue-paste-result", outcome.clone());
        return Ok(outcome);
    }

    // UIPI 管理员隔离：已将第 1 项写入剪贴板供手动粘贴，推进已消费标记并托盘提示
    if target_info.uipi_blocked {
        if panel_visible {
            hide_main_panel(app);
        }
        state.db.mark_consumed(&item_id, now_epoch_ms())?;
        let remaining = state.db.count_unconsumed_queue()?;
        crate::tray::sync_tray_queue_state(app, true);
        crate::tray::flash_tray_notice(
            app,
            "目标为管理员权限，已复制队列第 1 项，请手动 Ctrl+V",
            Duration::from_secs(3),
        );
        let outcome = QueuePasteOutcome {
            status: QueuePasteStatus::UipiBlocked,
            item_id: Some(item_id),
            remaining,
            target_process: Some(target_info.process_name),
            message: format!("目标为管理员权限，已复制队列第 1 项（剩余 {remaining} 项），请手动 Ctrl+V"),
        };
        let _ = app.emit("clipboard-updated", ());
        let _ = app.emit("queue-paste-result", outcome.clone());
        return Ok(outcome);
    }

    // 4. 若面板当前可见，先归还焦点并隐藏面板
    if panel_visible {
        unsafe {
            let _ = SetForegroundWindow(target_hwnd);
        }
        hide_main_panel(app);
        let focus_restored = wait_for_foreground(target_hwnd, Duration::from_millis(300));
        if !focus_restored {
            let remaining = state.db.count_unconsumed_queue().unwrap_or(0);
            let outcome = QueuePasteOutcome {
                status: QueuePasteStatus::CopiedOnly,
                item_id: Some(item_id),
                remaining,
                target_process: Some(target_info.process_name),
                message: "未能切回目标窗口，已复制到剪贴板".to_string(),
            };
            let _ = app.emit("queue-paste-result", outcome.clone());
            return Ok(outcome);
        }
    }

    // 5. 等待热键（如 Alt+Shift+Q）物理修饰键释放并留出响应延迟
    wait_for_modifiers_released(Duration::from_millis(1000));
    if paste_delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(paste_delay_ms));
    }

    // 6. 注入粘贴组合键
    let shortcut = resolve_shortcut_for_app(&target_info.process_name, &overrides_json);
    let inputs = build_paste_inputs(shortcut);
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        let remaining = state.db.count_unconsumed_queue().unwrap_or(0);
        let outcome = QueuePasteOutcome {
            status: QueuePasteStatus::CopiedOnly,
            item_id: Some(item_id),
            remaining,
            target_process: Some(target_info.process_name),
            message: "按键注入被拦截，已复制到剪贴板".to_string(),
        };
        let _ = app.emit("queue-paste-result", outcome.clone());
        return Ok(outcome);
    }

    // 7. 标记消费、同步托盘计数、可选恢复原剪贴板
    state.db.mark_consumed(&item_id, now_epoch_ms())?;
    let remaining = state.db.count_unconsumed_queue()?;
    crate::tray::sync_tray_queue_state(app, true);

    if let (Some(backup_snapshot), Some(fmts)) = (backup, formats) {
        let last_self_seq = Arc::clone(&state.last_self_seq);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            if let Err(err) = backup_snapshot.restore(&fmts, &last_self_seq) {
                tracing::warn!(error = %err, "队列粘贴后恢复原剪贴板失败");
            }
        });
    }

    if remaining == 0 {
        crate::tray::flash_tray_notice(
            app,
            "ShelfClip：队列已全部消费完成",
            Duration::from_secs(2),
        );
    }

    tracing::info!(
        item_id = %item_id,
        target = %target_info.process_name,
        remaining,
        lifo,
        "队列粘贴完成"
    );

    let outcome = QueuePasteOutcome {
        status: QueuePasteStatus::Pasted,
        item_id: Some(item_id),
        remaining,
        target_process: Some(target_info.process_name),
        message: format!("已队列粘贴（剩余 {remaining} 项）"),
    };
    let _ = app.emit("clipboard-updated", ());
    let _ = app.emit("queue-paste-result", outcome.clone());
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paste_input_sequences() {
        let ctrl_v = build_paste_inputs(PasteShortcut::CtrlV);
        assert_eq!(ctrl_v.len(), 4);
        unsafe {
            assert_eq!(ctrl_v[0].Anonymous.ki.wVk, VK_CONTROL);
            assert_eq!(ctrl_v[0].Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(ctrl_v[1].Anonymous.ki.wVk, VK_V);
            assert_eq!(ctrl_v[2].Anonymous.ki.wVk, VK_V);
            assert_eq!(ctrl_v[2].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(ctrl_v[3].Anonymous.ki.wVk, VK_CONTROL);
            assert_eq!(ctrl_v[3].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
        }

        let shift_ins = build_paste_inputs(PasteShortcut::ShiftInsert);
        assert_eq!(shift_ins.len(), 4);
        unsafe {
            assert_eq!(shift_ins[0].Anonymous.ki.wVk, VK_SHIFT);
            assert_eq!(shift_ins[1].Anonymous.ki.wVk, VK_INSERT);
            assert_eq!(shift_ins[2].Anonymous.ki.wVk, VK_INSERT);
            assert_eq!(shift_ins[2].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(shift_ins[3].Anonymous.ki.wVk, VK_SHIFT);
            assert_eq!(shift_ins[3].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
        }
    }

    #[test]
    fn test_app_shortcut_override_case_insensitive() {
        let overrides = r#"{"WindowsTerminal.exe": "shift_insert", "cmd.exe": "Shift+Insert", "Code.exe": "ctrl_v"}"#;
        assert_eq!(
            resolve_shortcut_for_app("windowsterminal.exe", overrides),
            PasteShortcut::ShiftInsert
        );
        assert_eq!(
            resolve_shortcut_for_app("CMD.EXE", overrides),
            PasteShortcut::ShiftInsert
        );
        assert_eq!(
            resolve_shortcut_for_app("code.exe", overrides),
            PasteShortcut::CtrlV
        );
        assert_eq!(
            resolve_shortcut_for_app("notepad.exe", overrides),
            PasteShortcut::CtrlV
        );
        assert_eq!(
            resolve_shortcut_for_app("notepad.exe", "invalid-json"),
            PasteShortcut::CtrlV
        );
    }

    #[test]
    fn test_queue_order_parsing() {
        assert!(!is_lifo_queue_order("fifo"));
        assert!(is_lifo_queue_order("lifo"));
        assert!(is_lifo_queue_order(" LIFO "));
        assert!(!is_lifo_queue_order("unknown"));
    }
}
