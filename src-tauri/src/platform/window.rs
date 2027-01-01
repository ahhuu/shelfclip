//! 窗口定位、边缘吸附、目标窗口捕获、UIPI 检测与 WebView2 隐藏降内存
//!
//! 集成 Phase 0.1（SetMemoryUsageTargetLevel）与 Phase 0.2（TargetWindowInfo/UIPI）实测结论。

use crate::commands::settings::read_glass_visual_config;
use crate::db::Database;
use crate::platform::os_compat::apply_window_backdrop;
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId,
};

/// 边缘吸附阈值（物理像素）
pub const EDGE_SNAP_THRESHOLD_PX: i32 = 20;

/// 显示器工作区矩形（物理像素，排除任务栏）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkAreaRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// 窗口几何信息持久化结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedWindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 呼出前捕获的外部目标窗口元信息（用于无感粘贴与 UIPI 提示）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetWindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub window_title: String,
    pub self_elevated: bool,
    pub target_elevated: bool,
    pub uipi_blocked: bool,
}

/// 计算是否受到 UIPI 管理员隔离限制
pub fn compute_uipi_blocked(self_elevated: bool, target_elevated: bool) -> bool {
    target_elevated && !self_elevated
}

unsafe fn read_process_elevation(process_handle: HANDLE) -> Option<bool> {
    let mut token_handle = HANDLE::default();
    if OpenProcessToken(process_handle, TOKEN_QUERY, &mut token_handle).is_err() {
        return None;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned_len = 0u32;
    let ok = GetTokenInformation(
        token_handle,
        TokenElevation,
        Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
        std::mem::size_of::<TOKEN_ELEVATION>() as u32,
        &mut returned_len,
    )
    .is_ok();
    let _ = CloseHandle(token_handle);
    ok.then_some(elevation.TokenIsElevated != 0)
}

fn is_current_process_elevated() -> bool {
    unsafe { read_process_elevation(GetCurrentProcess()).unwrap_or(false) }
}

fn inspect_process_privilege(pid: u32) -> (String, bool) {
    if pid == 0 {
        return ("unknown".to_string(), false);
    }
    unsafe {
        let Ok(process_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (format!("pid:{pid}"), true);
        };
        let mut path_buf = vec![0u16; 1024];
        let mut path_len = path_buf.len() as u32;
        let process_name = if QueryFullProcessImageNameW(
            process_handle,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut path_len,
        )
        .is_ok()
        {
            let full = String::from_utf16_lossy(&path_buf[..path_len as usize]);
            Path::new(&full)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or(full)
        } else {
            format!("pid:{pid}")
        };
        let target_elevated = read_process_elevation(process_handle).unwrap_or(true);
        let _ = CloseHandle(process_handle);
        (process_name, target_elevated)
    }
}

fn read_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

/// 捕获当前外部前台窗口信息（排除自身进程）
pub fn capture_foreground_target(exclude_pid: u32) -> Option<TargetWindowInfo> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == exclude_pid {
            return None;
        }
        let self_elevated = is_current_process_elevated();
        let (process_name, target_elevated) = inspect_process_privilege(pid);
        let window_title = read_window_title(hwnd);
        Some(TargetWindowInfo {
            hwnd: hwnd.0 as isize,
            pid,
            process_name,
            window_title,
            self_elevated,
            target_elevated,
            uipi_blocked: compute_uipi_blocked(self_elevated, target_elevated),
        })
    }
}

/// 计算面板在鼠标附近弹出时的钳位坐标（支持多屏负坐标）
pub fn compute_cursor_popup_position(
    cursor_x: i32,
    cursor_y: i32,
    win_w: i32,
    win_h: i32,
    work_area: WorkAreaRect,
) -> (i32, i32) {
    let desired_x = cursor_x + 12;
    let desired_y = cursor_y - 24;
    let max_x = (work_area.right - win_w).max(work_area.left);
    let max_y = (work_area.bottom - win_h).max(work_area.top);
    (
        desired_x.clamp(work_area.left, max_x),
        desired_y.clamp(work_area.top, max_y),
    )
}

/// 计算屏幕左右边缘吸附坐标（距工作区左/右边缘 ≤ threshold_px 时吸附）
pub fn compute_snapped_position(
    x: i32,
    y: i32,
    win_w: i32,
    win_h: i32,
    work_area: WorkAreaRect,
    threshold_px: i32,
) -> (i32, i32, bool) {
    let mut snapped_x = x;
    let mut snapped = false;

    if (x - work_area.left).abs() <= threshold_px {
        snapped_x = work_area.left;
        snapped = true;
    } else if ((x + win_w) - work_area.right).abs() <= threshold_px {
        snapped_x = work_area.right - win_w;
        snapped = true;
    }

    let max_y = (work_area.bottom - win_h).max(work_area.top);
    let snapped_y = y.clamp(work_area.top, max_y);
    if snapped_y != y {
        snapped = true;
    }

    (snapped_x, snapped_y, snapped)
}

/// 获取指定物理点所在显示器的工作区矩形
pub fn monitor_work_area_at(x: i32, y: i32) -> Option<WorkAreaRect> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            Some(WorkAreaRect {
                left: info.rcWork.left,
                top: info.rcWork.top,
                right: info.rcWork.right,
                bottom: info.rcWork.bottom,
            })
        } else {
            None
        }
    }
}

/// 获取当前鼠标物理坐标
pub fn current_cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok().map(|()| (pt.x, pt.y)) }
}

/// 调用 WebView2 ICoreWebView2_19::SetMemoryUsageTargetLevel 调节隐藏/恢复时的内存目标
pub fn set_webview_low_memory(window: &WebviewWindow, low_memory: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows_core_wv2::Interface as _;

    let level = if low_memory {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
    } else {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
    };

    let _ = window.with_webview(move |platform_webview| {
        let result = unsafe {
            platform_webview
                .controller()
                .CoreWebView2()
                .and_then(|core| core.cast::<ICoreWebView2_19>())
                .and_then(|wv19| wv19.SetMemoryUsageTargetLevel(level))
        };
        if let Err(err) = result {
            tracing::debug!(low_memory, error = %err, "调节 WebView2 MemoryUsageTargetLevel 跳过");
        }
    });
}

/// 解析保存的窗口位置与尺寸（同时兼容 JSON 对象及历史二次转义字符串格式）
pub fn parse_saved_window_bounds(raw: &str) -> Option<SavedWindowBounds> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(bounds) = serde_json::from_str::<SavedWindowBounds>(trimmed) {
        return Some(bounds);
    }
    if let Ok(inner_json) = serde_json::from_str::<String>(trimmed) {
        return serde_json::from_str::<SavedWindowBounds>(&inner_json).ok();
    }
    None
}

/// 从数据库读取已记忆的窗口几何信息
pub fn load_saved_window_bounds(db: &Database) -> Option<SavedWindowBounds> {
    db.get_raw_setting("window_bounds")
        .as_deref()
        .and_then(parse_saved_window_bounds)
}

/// 将当前窗口位置与尺寸写入数据库（忽略最小化或异常极小尺寸）
pub fn save_window_bounds(window: &WebviewWindow, state: &AppState) {
    if state.is_programmatic_move.load(Ordering::SeqCst) {
        return;
    }
    if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
        return;
    }
    if let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) {
        if size.width < 360 || size.height < 360 {
            return;
        }
        let bounds = SavedWindowBounds {
            x: pos.x,
            y: pos.y,
            width: size.width,
            height: size.height,
        };
        if let Ok(json) = serde_json::to_string(&bounds) {
            let _ = state.db.set_setting("window_bounds", &json);
        }
    }
}

/// 根据定位模式摆位主面板（"cursor" | "dock_right" | "fixed"）
fn position_window_for_popup(window: &WebviewWindow, state: &AppState) {
    let mode = state.db.get_string_setting("popup_position_mode", "cursor");
    let saved_bounds = load_saved_window_bounds(&state.db);

    // 若存在已记忆的合法尺寸，则先恢复窗口宽高（避免重启后缩回狭窄默认值）
    if let Some(ref bounds) = saved_bounds {
        if bounds.width >= 416 && bounds.height >= 440 {
            let target_area = monitor_work_area_at(bounds.x, bounds.y);
            let max_w = target_area
                .map(|a| (a.right - a.left).max(416) as u32)
                .unwrap_or(1600);
            let max_h = target_area
                .map(|a| (a.bottom - a.top).max(440) as u32)
                .unwrap_or(1200);
            let restored_w = bounds.width.clamp(416, max_w);
            let restored_h = bounds.height.clamp(440, max_h);
            state.is_programmatic_move.store(true, Ordering::SeqCst);
            let _ = window.set_size(PhysicalSize::new(restored_w, restored_h));
            state.is_programmatic_move.store(false, Ordering::SeqCst);
        }
    }

    let outer_size = window
        .outer_size()
        .unwrap_or(PhysicalSize { width: 456, height: 620 });
    let win_w = outer_size.width as i32;
    let win_h = outer_size.height as i32;

    if mode == "fixed" {
        if let Some(bounds) = saved_bounds {
            let work_area = monitor_work_area_at(bounds.x, bounds.y)
                .or_else(|| current_cursor_pos().and_then(|(cx, cy)| monitor_work_area_at(cx, cy)));
            let (target_x, target_y) = if let Some(area) = work_area {
                let (x, y, _) =
                    compute_snapped_position(bounds.x, bounds.y, win_w, win_h, area, 0);
                (x, y)
            } else {
                (bounds.x, bounds.y)
            };
            state.is_programmatic_move.store(true, Ordering::SeqCst);
            let _ = window.set_position(PhysicalPosition::new(target_x, target_y));
            state.is_programmatic_move.store(false, Ordering::SeqCst);
            return;
        }
    }

    let Some((cursor_x, cursor_y)) = current_cursor_pos() else {
        return;
    };
    let Some(work_area) = monitor_work_area_at(cursor_x, cursor_y) else {
        return;
    };

    let (target_x, target_y) = if mode == "dock_right" {
        let x = (work_area.right - win_w).max(work_area.left);
        let y = work_area.top + ((work_area.bottom - work_area.top - win_h).max(0) / 2);
        (x, y)
    } else {
        compute_cursor_popup_position(cursor_x, cursor_y, win_w, win_h, work_area)
    };

    state.is_programmatic_move.store(true, Ordering::SeqCst);
    let _ = window.set_position(PhysicalPosition::new(target_x, target_y));
    state.is_programmatic_move.store(false, Ordering::SeqCst);
}

/// 呼出并聚焦主面板（呼出前先记录外部前台目标窗口）
pub fn show_main_panel(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let Some(window) = app.get_webview_window("main") else {
        return;
    };

    let target = capture_foreground_target(std::process::id());
    if let Ok(mut guard) = state.last_target_window.lock() {
        *guard = target.clone();
    }

    set_webview_low_memory(&window, false);
    position_window_for_popup(&window, &state);
    let visual = read_glass_visual_config(&state.db);
    apply_window_backdrop(&window, &state.os_compat, &visual);

    if let Ok(mut shown_at) = state.last_shown_at.lock() {
        *shown_at = Some(Instant::now());
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    let _ = tauri::Emitter::emit(&window, "panel-shown", target);
}

/// 隐藏主面板到托盘（记忆当前尺寸位置并切换 WebView2 低内存模式）
pub fn hide_main_panel(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let Some(window) = app.get_webview_window("main") else {
        return;
    };

    save_window_bounds(&window, &state);

    let _ = window.hide();
    set_webview_low_memory(&window, true);
}

/// 切换主面板显示/隐藏状态
pub fn toggle_main_panel(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        hide_main_panel(app);
    } else {
        show_main_panel(app);
    }
}

/// 处理拖拽移动后的 20px 左右边缘吸附（带防递归标志）
pub fn snap_window_if_near_edge(window: &WebviewWindow, state: &AppState) {
    if state.is_programmatic_move.load(Ordering::SeqCst) {
        return;
    }
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else {
        return;
    };
    let center_x = pos.x + (size.width as i32) / 2;
    let center_y = pos.y + (size.height as i32) / 2;
    let Some(work_area) = monitor_work_area_at(center_x, center_y) else {
        return;
    };

    let (sx, sy, changed) = compute_snapped_position(
        pos.x,
        pos.y,
        size.width as i32,
        size.height as i32,
        work_area,
        EDGE_SNAP_THRESHOLD_PX,
    );
    if changed {
        state.is_programmatic_move.store(true, Ordering::SeqCst);
        let _ = window.set_position(PhysicalPosition::new(sx, sy));
        state.is_programmatic_move.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cursor_popup_clamps_on_edges_and_negative_monitor() {
        let primary = WorkAreaRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        // 右下角鼠标不应让窗口溢出工作区
        let (x, y) = compute_cursor_popup_position(1900, 1020, 380, 560, primary);
        assert_eq!(x, 1920 - 380);
        assert_eq!(y, 1040 - 560);

        // 位于主屏左侧的副屏（负坐标）
        let left_monitor = WorkAreaRect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let (lx, ly) = compute_cursor_popup_position(-1915, 10, 380, 560, left_monitor);
        assert_eq!(lx, -1903);
        assert_eq!(ly, 0);
    }

    #[test]
    fn test_edge_snapping_20px_threshold() {
        let area = WorkAreaRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let (lx, _, l_snapped) = compute_snapped_position(15, 100, 380, 560, area, 20);
        assert!(l_snapped);
        assert_eq!(lx, 0);

        let (rx, _, r_snapped) = compute_snapped_position(1525, 100, 380, 560, area, 20);
        assert!(r_snapped);
        assert_eq!(rx, 1540);

        let (mx, _, m_snapped) = compute_snapped_position(500, 100, 380, 560, area, 20);
        assert!(!m_snapped);
        assert_eq!(mx, 500);
    }

    #[test]
    fn test_uipi_blocked_truth_table() {
        assert!(!compute_uipi_blocked(false, false));
        assert!(compute_uipi_blocked(false, true));
        assert!(!compute_uipi_blocked(true, false));
        assert!(!compute_uipi_blocked(true, true));
    }

    #[test]
    fn test_saved_window_bounds_roundtrip_and_legacy_string() {
        let raw_obj = r#"{"x":320,"y":180,"width":480,"height":640}"#;
        let parsed = parse_saved_window_bounds(raw_obj).expect("解析 JSON 对象失败");
        assert_eq!((parsed.x, parsed.y, parsed.width, parsed.height), (320, 180, 480, 640));

        // 兼容历史二次转义字符串格式
        let wrapped = serde_json::to_string(raw_obj).expect("转义");
        let parsed_legacy = parse_saved_window_bounds(&wrapped).expect("解析历史字符串失败");
        assert_eq!(parsed_legacy.x, 320);
        assert_eq!(parsed_legacy.width, 480);

        let db = Database::open_in_memory().expect("内存库");
        db.set_setting("window_bounds", raw_obj).expect("写入");
        let loaded = load_saved_window_bounds(&db).expect("从 DB 读取 window_bounds 失败");
        assert_eq!((loaded.x, loaded.y), (320, 180));
    }
}
