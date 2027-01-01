//! 焦点归还、修饰键释放检测与 SendInput 模拟粘贴引擎

use crate::clipboard_io::write_unicode_text;
use crate::error::SpikeError;
use crate::win_target::TargetWindowInfo;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_LCONTROL, VK_LMENU, VK_LSHIFT,
    VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowLongPtrW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
    GWL_EXSTYLE, SW_HIDE, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE,
};

/// 面板交互模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteMode {
    /// 模式 1：激活式面板（支持键盘搜索/导航），粘贴时先归还焦点再隐藏自身
    Activated,
    /// 模式 2：不激活式面板（WS_EX_NOACTIVATE + SW_SHOWNOACTIVATE）
    NoActivate,
}

/// 粘贴按键组合
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteShortcut {
    CtrlV,
    ShiftInsert,
}

/// 粘贴配置项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasteConfig {
    pub mode: PasteMode,
    pub shortcut: PasteShortcut,
    pub pre_paste_delay_ms: u64,
}

impl Default for PasteConfig {
    fn default() -> Self {
        Self {
            mode: PasteMode::Activated,
            shortcut: PasteShortcut::CtrlV,
            pre_paste_delay_ms: 50,
        }
    }
}

/// 单次粘贴执行明细结果
#[derive(Debug, Clone, Serialize)]
pub struct PasteExecutionResult {
    pub mode: PasteMode,
    pub shortcut: PasteShortcut,
    pub pre_paste_delay_ms: u64,
    pub target_process: String,
    pub target_title: String,
    pub target_hwnd: isize,
    pub uipi_skipped: bool,
    pub focus_restored: bool,
    pub webview_stole_focus: bool,
    pub focus_restore_ms: f64,
    pub modifiers_wait_ms: f64,
    pub modifiers_timed_out: bool,
    pub send_input_count: u32,
    pub total_elapsed_ms: f64,
    pub message: String,
}

/// 给窗口句柄附加或移除 WS_EX_NOACTIVATE 扩展样式
pub fn set_window_no_activate_style(hwnd: HWND, enable: bool) {
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        let next = if enable { current | flag } else { current & !flag };
        if next != current {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

/// 使用 SW_SHOWNOACTIVATE 显示面板（不抢夺目标窗口焦点）
pub fn show_window_no_activate(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// 隐藏面板
pub fn hide_window_win32(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// 构造键盘输入事件
fn key_event(vk: VIRTUAL_KEY, is_key_up: bool) -> INPUT {
    let flags = if is_key_up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// 生成粘贴组合键的 SendInput 序列（先按修饰键、再按主键、最后逆序抬起）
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

/// 检测物理修饰键是否仍有任意一个处于按下状态
fn any_modifier_pressed() -> bool {
    const MODIFIERS: [VIRTUAL_KEY; 9] = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
    ];
    const WIN_KEYS: [VIRTUAL_KEY; 2] = [VK_LWIN, VK_RWIN];
    unsafe {
        for vk in MODIFIERS.into_iter().chain(WIN_KEYS) {
            if (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 {
                return true;
            }
        }
    }
    false
}

/// 等待所有物理修饰键释放（最多等待 timeout_ms 毫秒）
fn wait_for_modifiers_release(timeout_ms: u64) -> (f64, bool) {
    let started = Instant::now();
    let deadline = Duration::from_millis(timeout_ms);
    while any_modifier_pressed() {
        if started.elapsed() >= deadline {
            return (elapsed_ms(started), true);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    (elapsed_ms(started), false)
}

/// 等待目标 HWND 成为当前前台窗口（最多 300ms，中途重试一次 SetForegroundWindow）
fn restore_foreground_window(target_hwnd: HWND) -> (bool, f64) {
    let started = Instant::now();
    let timeout = Duration::from_millis(300);
    let mut retried = false;

    unsafe {
        while started.elapsed() < timeout {
            if GetForegroundWindow().0 == target_hwnd.0 {
                return (true, elapsed_ms(started));
            }
            if !retried && started.elapsed() >= Duration::from_millis(80) {
                let _ = SetForegroundWindow(target_hwnd);
                retried = true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let ok = GetForegroundWindow().0 == target_hwnd.0;
        (ok, elapsed_ms(started))
    }
}

fn elapsed_ms(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

/// 执行完整无感粘贴流程：写剪贴板 → 焦点归还与隐藏 → 等修饰键释放 → 延迟 → SendInput
pub fn perform_paste_sequence(
    our_hwnd: HWND,
    target: &TargetWindowInfo,
    text: &str,
    config: &PasteConfig,
) -> Result<PasteExecutionResult, SpikeError> {
    let total_started = Instant::now();
    write_unicode_text(text)?;

    // UIPI 隔离保护：目标窗口为管理员权限且当前为普通权限时，仅写入剪贴板不注入按键
    if target.uipi_blocked {
        hide_window_win32(our_hwnd);
        return Ok(PasteExecutionResult {
            mode: config.mode,
            shortcut: config.shortcut,
            pre_paste_delay_ms: config.pre_paste_delay_ms,
            target_process: target.process_name.clone(),
            target_title: target.window_title.clone(),
            target_hwnd: target.hwnd,
            uipi_skipped: true,
            focus_restored: false,
            webview_stole_focus: false,
            focus_restore_ms: 0.0,
            modifiers_wait_ms: 0.0,
            modifiers_timed_out: false,
            send_input_count: 0,
            total_elapsed_ms: elapsed_ms(total_started),
            message: "目标窗口为管理员权限（UIPI 隔离），已复制内容，请手动粘贴".to_string(),
        });
    }

    let target_hwnd = HWND(target.hwnd as *mut core::ffi::c_void);
    let mut webview_stole_focus = false;

    let (focus_restored, focus_restore_ms) = match config.mode {
        PasteMode::Activated => {
            // 关键顺序：在隐藏自身前先调用 SetForegroundWindow(target)，确保当前仍持有前台权
            unsafe {
                let _ = SetForegroundWindow(target_hwnd);
            }
            hide_window_win32(our_hwnd);
            restore_foreground_window(target_hwnd)
        }
        PasteMode::NoActivate => {
            let fg_before_hide = unsafe { GetForegroundWindow() };
            if fg_before_hide.0 != target_hwnd.0 {
                webview_stole_focus = true;
                unsafe {
                    let _ = SetForegroundWindow(target_hwnd);
                }
            }
            hide_window_win32(our_hwnd);
            restore_foreground_window(target_hwnd)
        }
    };

    let (modifiers_wait_ms, modifiers_timed_out) = wait_for_modifiers_release(1000);

    if config.pre_paste_delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(config.pre_paste_delay_ms));
    }

    let inputs = build_paste_inputs(config.shortcut);
    let sent_count = unsafe {
        SendInput(
            &inputs,
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    let expected = inputs.len() as u32;
    let message = if sent_count == expected && focus_restored {
        "已成功注入粘贴按键".to_string()
    } else if !focus_restored {
        format!("焦点未能确认回到目标窗口（SendInput={sent_count}/{expected}）")
    } else {
        format!("SendInput 仅发送 {sent_count}/{expected} 个事件")
    };

    Ok(PasteExecutionResult {
        mode: config.mode,
        shortcut: config.shortcut,
        pre_paste_delay_ms: config.pre_paste_delay_ms,
        target_process: target.process_name.clone(),
        target_title: target.window_title.clone(),
        target_hwnd: target.hwnd,
        uipi_skipped: false,
        focus_restored,
        webview_stole_focus,
        focus_restore_ms,
        modifiers_wait_ms,
        modifiers_timed_out,
        send_input_count: sent_count,
        total_elapsed_ms: elapsed_ms(total_started),
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win_target::compute_uipi_blocked;

    #[test]
    fn test_ctrl_v_input_sequence() {
        let inputs = build_paste_inputs(PasteShortcut::CtrlV);
        assert_eq!(inputs.len(), 4);
        unsafe {
            assert_eq!(inputs[0].Anonymous.ki.wVk, VK_CONTROL);
            assert_eq!(inputs[0].Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(inputs[1].Anonymous.ki.wVk, VK_V);
            assert_eq!(inputs[1].Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(inputs[2].Anonymous.ki.wVk, VK_V);
            assert_eq!(inputs[2].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(inputs[3].Anonymous.ki.wVk, VK_CONTROL);
            assert_eq!(inputs[3].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
        }
    }

    #[test]
    fn test_shift_insert_input_sequence() {
        let inputs = build_paste_inputs(PasteShortcut::ShiftInsert);
        assert_eq!(inputs.len(), 4);
        unsafe {
            assert_eq!(inputs[0].Anonymous.ki.wVk, VK_SHIFT);
            assert_eq!(inputs[0].Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(inputs[1].Anonymous.ki.wVk, VK_INSERT);
            assert_eq!(inputs[1].Anonymous.ki.dwFlags, KEYBD_EVENT_FLAGS(0));
            assert_eq!(inputs[2].Anonymous.ki.wVk, VK_INSERT);
            assert_eq!(inputs[2].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
            assert_eq!(inputs[3].Anonymous.ki.wVk, VK_SHIFT);
            assert_eq!(inputs[3].Anonymous.ki.dwFlags, KEYEVENTF_KEYUP);
        }
    }

    #[test]
    fn test_uipi_blocked_truth_table() {
        assert!(!compute_uipi_blocked(false, false));
        assert!(compute_uipi_blocked(false, true));
        assert!(!compute_uipi_blocked(true, false));
        assert!(!compute_uipi_blocked(true, true));
    }
}
