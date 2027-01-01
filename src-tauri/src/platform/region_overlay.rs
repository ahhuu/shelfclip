//! 区域截图冻结会话与全屏应用自动降级探测（方案 A：WebView Canvas 原地框选、裁剪与标注）
//!
//! - 普通场景：WGC 快速冻结当前显示器静态帧 -> 保存临时 PNG -> 弹出全屏无边框 WebView2 覆盖层，
//!   用户可在原地微调选区、矩形/椭圆/箭头/涂鸦/马赛克/文字标注；完成自动入架并复制到剪贴板。
//! - 全屏游戏/独占视频场景：静默降级为窗口抓拍，不弹窗、不抢焦点、不进入编辑 UI。

use crate::clipboard::image_store::{decode_png_bytes_checked, DEFAULT_MAX_IMAGE_PIXELS};
use crate::clipboard::writer::{write_clip_item_to_clipboard, CopyMode};
use crate::db::models::PayloadFormat;
use crate::error::AppError;
use crate::platform::capture::{
    capture_monitor_single_frame, execute_window_capture_with_notice,
    persist_and_enqueue_captured_frame, CaptureOutcome, CapturedFrame,
};
use crate::platform::dpapi::base64_decode;
use crate::platform::hud_toast::{show_capture_hud, HudTone};
use crate::platform::pin_image::spawn_pin_image_window;
use crate::platform::window::hide_main_panel;
use crate::state::AppState;
use image::RgbaImage;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, GWL_STYLE,
};

/// 最小有效选区边长（像素），低于此阈值视为误触自动取消
const MIN_SELECTION_PX: u32 = 4;
/// WS_CAPTION 样式位（普通窗口含标题栏，无边框全屏游戏/视频通常不含）
const WS_CAPTION_FLAG: u32 = 0x00C0_0000;
/// 区域截图独立覆盖层窗口标识
pub const REGION_CAPTURE_WINDOW_LABEL: &str = "region-capture";

/// 防重入标志：确保同一时间仅打开一个区域截图覆盖层
static REGION_CAPTURE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// 当前正在进行的区域截图会话元数据（供前端挂载后拉取）
static ACTIVE_REGION_SESSION: Mutex<Option<RegionSessionInfo>> = Mutex::new(None);

/// 传递给前端区域截图覆盖层的冻结帧会话信息
#[derive(Debug, Clone, Serialize)]
pub struct RegionSessionInfo {
    pub session_id: String,
    pub image_path: String,
    pub frame_width: u32,
    pub frame_height: u32,
    pub monitor_left: i32,
    pub monitor_top: i32,
    pub monitor_width: i32,
    pub monitor_height: i32,
    pub hdr_display: bool,
}

/// 像素矩形（用于跨平台/纯函数测试）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectPx {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectPx {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }
}

/// 根据窗口几何、样式、类名与系统通知状态判定是否为全屏/独占全屏应用
pub fn classify_fullscreen_window(
    win_rect: RectPx,
    mon_rect: RectPx,
    work_rect: RectPx,
    style_bits: u32,
    class_name: &str,
    quns_fullscreen: bool,
) -> bool {
    if quns_fullscreen {
        return true;
    }
    let lower_class = class_name.to_ascii_lowercase();
    if matches!(
        lower_class.as_str(),
        "progman" | "workerw" | "shell_traywnd" | "shell_secondarytraywnd"
    ) {
        return false;
    }
    let covers_monitor = win_rect.left <= mon_rect.left
        && win_rect.top <= mon_rect.top
        && win_rect.right >= mon_rect.right
        && win_rect.bottom >= mon_rect.bottom;
    if !covers_monitor {
        return false;
    }

    let has_caption = (style_bits & WS_CAPTION_FLAG) == WS_CAPTION_FLAG;
    let taskbar_exists = work_rect != mon_rect;
    // 无标题栏覆盖全屏（无边框全屏游戏/视频），或覆盖了任务栏区域（非普通最大化窗口）
    !has_caption || taskbar_exists
}

/// 探测指定前台窗口是否为全屏/独占全屏应用
pub fn is_foreground_fullscreen(hwnd: HWND) -> bool {
    let quns_fullscreen = unsafe {
        SHQueryUserNotificationState().is_ok_and(|state| {
            state == QUNS_BUSY
                || state == QUNS_RUNNING_D3D_FULL_SCREEN
                || state == QUNS_PRESENTATION_MODE
        })
    };
    if quns_fullscreen {
        return true;
    }
    if hwnd.0.is_null()
        || !unsafe { IsWindow(hwnd).as_bool() }
        || unsafe { IsIconic(hwnd).as_bool() }
    {
        return false;
    }

    let mut class_buf = [0u16; 128];
    let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
    let class_name = if class_len > 0 {
        String::from_utf16_lossy(&class_buf[..class_len as usize])
    } else {
        String::new()
    };

    let mut win_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_err() {
        return false;
    }

    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mon_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmonitor, &mut mon_info) }.as_bool() {
        return false;
    }

    let style_bits = unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 };
    classify_fullscreen_window(
        RectPx {
            left: win_rect.left,
            top: win_rect.top,
            right: win_rect.right,
            bottom: win_rect.bottom,
        },
        RectPx {
            left: mon_info.rcMonitor.left,
            top: mon_info.rcMonitor.top,
            right: mon_info.rcMonitor.right,
            bottom: mon_info.rcMonitor.bottom,
        },
        RectPx {
            left: mon_info.rcWork.left,
            top: mon_info.rcWork.top,
            right: mon_info.rcWork.right,
            bottom: mon_info.rcWork.bottom,
        },
        style_bits,
        &class_name,
        false,
    )
}

/// 规范化框选矩形并钳位至图像边界；边长小于 MIN_SELECTION_PX 返回 None
#[allow(dead_code)]
pub fn normalize_selection_rect(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    max_w: u32,
    max_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    let max_x = max_w as i32;
    let max_y = max_h as i32;
    let left = x0.min(x1).clamp(0, max_x) as u32;
    let top = y0.min(y1).clamp(0, max_y) as u32;
    let right = x0.max(x1).clamp(0, max_x) as u32;
    let bottom = y0.max(y1).clamp(0, max_y) as u32;
    let width = right.saturating_sub(left);
    let height = bottom.saturating_sub(top);
    if width < MIN_SELECTION_PX || height < MIN_SELECTION_PX {
        return None;
    }
    Some((left, top, width, height))
}

/// 从紧排布 RGBA8 图像中按矩形裁剪区域
#[allow(dead_code)]
pub fn crop_rgba_region(
    rgba: &[u8],
    frame_w: u32,
    frame_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<Vec<u8>, AppError> {
    if w == 0 || h == 0 || x.saturating_add(w) > frame_w || y.saturating_add(h) > frame_h {
        return Err(AppError::InvalidArgument("裁剪区域超出屏幕边界".to_string()));
    }
    let src_stride = (frame_w as usize).saturating_mul(4);
    let dst_stride = (w as usize).saturating_mul(4);
    let expected_src = src_stride.saturating_mul(frame_h as usize);
    if rgba.len() < expected_src {
        return Err(AppError::Clipboard("源图像缓冲区不足".to_string()));
    }

    let mut cropped = vec![0u8; dst_stride.saturating_mul(h as usize)];
    for row in 0..(h as usize) {
        let src_start = ((y as usize) + row) * src_stride + (x as usize) * 4;
        let dst_start = row * dst_stride;
        cropped[dst_start..dst_start + dst_stride]
            .copy_from_slice(&rgba[src_start..src_start + dst_stride]);
    }
    Ok(cropped)
}

/// 解码前端传回的 PNG Base64 字符串（兼容可选 data:image/png;base64, 前缀）
pub fn decode_png_data_url_or_base64(input: &str) -> Result<Vec<u8>, AppError> {
    let trimmed = input.trim();
    let payload = trimmed
        .strip_prefix("data:image/png;base64,")
        .or_else(|| trimmed.strip_prefix("data:image/PNG;base64,"))
        .unwrap_or(trimmed);
    if payload.is_empty() {
        return Err(AppError::InvalidArgument("导出的图片数据为空".to_string()));
    }
    let clean: String = payload.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
    base64_decode(&clean)
}

/// 读取当前活动区域截图会话元数据
pub fn get_active_region_session() -> Option<RegionSessionInfo> {
    ACTIVE_REGION_SESSION.lock().ok().and_then(|g| g.clone())
}

/// 清理指定（或当前）区域截图会话、临时冻结帧文件与防重入标志
pub fn cleanup_region_session(session_id: Option<&str>) {
    let removed = if let Ok(mut guard) = ACTIVE_REGION_SESSION.lock() {
        let should_clear = match (guard.as_ref(), session_id) {
            (Some(active), Some(target)) => active.session_id == target,
            (Some(_), None) => true,
            (None, _) => true,
        };
        if should_clear {
            guard.take()
        } else {
            None
        }
    } else {
        None
    };

    if let Some(info) = removed {
        let _ = std::fs::remove_file(&info.image_path);
    }
    if session_id.is_none() || get_active_region_session().is_none() {
        REGION_CAPTURE_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// 关闭区域截图覆盖层窗口（若存在）
fn close_region_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(REGION_CAPTURE_WINDOW_LABEL) {
        let _ = win.hide();
        let _ = win.close();
    }
}

/// 取消当前区域截图会话并关闭覆盖层
pub fn cancel_region_capture_blocking(app: &AppHandle, session_id: Option<&str>) {
    close_region_window(app);
    cleanup_region_session(session_id);
}

/// 提交用户在区域截图覆盖层框选并标注后的最终 PNG（支持入架并复制 / 贴图 / 另存为）
pub fn commit_region_capture_blocking(
    app: &AppHandle,
    state: &AppState,
    session_id: &str,
    png_base64: &str,
    action: &str,
) -> Result<CaptureOutcome, AppError> {
    let png_bytes = decode_png_data_url_or_base64(png_base64)?;
    let max_pixels = state
        .db
        .get_usize_setting("max_image_pixels", DEFAULT_MAX_IMAGE_PIXELS as usize)
        as u64;
    let (width, height, rgba) = decode_png_bytes_checked(&png_bytes, max_pixels)?;
    let hdr_display = get_active_region_session()
        .map(|s| s.hdr_display)
        .unwrap_or(false);

    // 先关闭覆盖层并清理冻结帧，确保界面瞬间收起且不遮挡系统另存为弹窗
    close_region_window(app);
    cleanup_region_session(Some(session_id));

    let frame = CapturedFrame {
        width,
        height,
        rgba,
        elapsed_ms: 0.0,
        border_disabled: true,
        cursor_config_applied: false,
        driver_mode: "region_canvas".to_string(),
        hdr_display,
    };

    match action {
        "save_as" => {
            let selected_path = app
                .dialog()
                .file()
                .set_file_name("shelfclip-capture.png")
                .add_filter("PNG 图片", &["png"])
                .blocking_save_file();
            let Some(file_path) = selected_path else {
                return Ok(CaptureOutcome {
                    ok: false,
                    item_id: None,
                    width,
                    height,
                    mode: "region".to_string(),
                    deduplicated: false,
                    focus_unchanged: false,
                    hdr_display,
                    message: "已取消保存".to_string(),
                });
            };
            let dst_path = file_path
                .into_path()
                .map_err(|err| AppError::Clipboard(format!("解析保存路径失败: {err}")))?;
            std::fs::write(&dst_path, &png_bytes)?;

            // 同时入架保存，方便用户之后在历史中再次找到这张截图
            let mut outcome = persist_and_enqueue_captured_frame(
                app,
                state,
                frame,
                Some("ShelfClip".to_string()),
                "region",
                false,
            )?;
            let display_name = dst_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "shelfclip-capture.png".to_string());
            outcome.message = format!("已保存为 {display_name}");
            show_capture_hud(
                "✓ 区域截图已保存",
                format!("{width}×{height} · {display_name}"),
                HudTone::Success,
            );
            Ok(outcome)
        }
        "pin_float" => {
            let outcome = persist_and_enqueue_captured_frame(
                app,
                state,
                frame,
                Some("ShelfClip".to_string()),
                "region",
                false,
            )?;
            if let Some(ref item_id) = outcome.item_id {
                let payloads = state.db.get_item_payloads(item_id)?;
                if let Some(file_path) = payloads
                    .into_iter()
                    .find(|p| p.format == PayloadFormat::Image)
                    .and_then(|p| p.file_path)
                {
                    let _ = spawn_pin_image_window(&file_path)?;
                }
            }
            Ok(outcome)
        }
        _ => {
            // 默认完成动作（Enter / 双击 / 勾）：入架并自动复制到剪贴板，贴合微信截图习惯
            let mut outcome = persist_and_enqueue_captured_frame(
                app,
                state,
                frame,
                Some("ShelfClip".to_string()),
                "region",
                false,
            )?;
            if let Some(ref item_id) = outcome.item_id {
                if let Err(err) = write_clip_item_to_clipboard(
                    &state.db,
                    &state.memory_secrets,
                    item_id,
                    CopyMode::Original,
                    &state.last_self_seq,
                ) {
                    tracing::warn!(error = %err, "区域截图写入剪贴板失败（已成功入架）");
                } else {
                    outcome.message = format!("已区域截图 {width}×{height}（已复制）");
                    show_capture_hud(
                        "✓ 区域截图成功",
                        format!("{width}×{height} · 已存入暂存架并复制到剪贴板"),
                        HudTone::Success,
                    );
                }
            }
            Ok(outcome)
        }
    }
}

/// 执行区域截图：若检测到前台为全屏/独占全屏应用，自动降级为窗口静默抓拍（避免切出应用）
pub fn execute_region_capture(app: &AppHandle, state: &AppState) -> Result<CaptureOutcome, AppError> {
    if REGION_CAPTURE_ACTIVE
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        if let Some(existing) = app.get_webview_window(REGION_CAPTURE_WINDOW_LABEL) {
            let _ = existing.show();
            let _ = existing.set_focus();
            return Ok(CaptureOutcome {
                ok: false,
                item_id: None,
                width: 0,
                height: 0,
                mode: "region".to_string(),
                deduplicated: false,
                focus_unchanged: false,
                hdr_display: false,
                message: "正在进行区域截图".to_string(),
            });
        }
        // 上一次窗口已被外部销毁但标志未释放时，自愈清理后继续本次截图
        cleanup_region_session(None);
        if REGION_CAPTURE_ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(CaptureOutcome {
                ok: false,
                item_id: None,
                width: 0,
                height: 0,
                mode: "region".to_string(),
                deduplicated: false,
                focus_unchanged: false,
                hdr_display: false,
                message: "正在进行区域截图".to_string(),
            });
        }
    }

    // 1. 优先探测全屏应用：若前台为全屏游戏/视频，绝不弹窗抢焦点，直接降级为窗口静默抓拍
    let fg_hwnd = unsafe { GetForegroundWindow() };
    let mut fg_pid = 0u32;
    if !fg_hwnd.0.is_null() {
        unsafe {
            let _ = GetWindowThreadProcessId(fg_hwnd, Some(&mut fg_pid));
        }
    }
    if !fg_hwnd.0.is_null()
        && fg_pid != std::process::id()
        && is_foreground_fullscreen(fg_hwnd)
    {
        tracing::info!("检测到前台为全屏应用，区域截图自动降级为窗口静默抓拍");
        REGION_CAPTURE_ACTIVE.store(false, Ordering::SeqCst);
        return execute_window_capture_with_notice(
            app,
            state,
            Some("检测到全屏应用，已自动降级为窗口静默抓拍"),
            Some("window_fallback"),
        );
    }

    // 2. 若主面板可见，先隐藏并稍等片刻以免将面板冻结进截图底图
    let panel_visible = app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false);
    if panel_visible {
        hide_main_panel(app);
        std::thread::sleep(Duration::from_millis(80));
    }

    // 3. 抓取鼠标所在显示器的完整静态帧
    let mut cursor = POINT::default();
    let _ = unsafe { GetCursorPos(&mut cursor) };
    let hmonitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY) };
    let mut mon_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmonitor, &mut mon_info) }.as_bool() {
        REGION_CAPTURE_ACTIVE.store(false, Ordering::SeqCst);
        return Err(AppError::Clipboard("无法获取当前显示器坐标信息".to_string()));
    }
    let mon_rect = RectPx {
        left: mon_info.rcMonitor.left,
        top: mon_info.rcMonitor.top,
        right: mon_info.rcMonitor.right,
        bottom: mon_info.rcMonitor.bottom,
    };

    let include_cursor = state.db.get_bool_setting("capture_include_cursor", false);
    let frozen = match capture_monitor_single_frame(hmonitor, include_cursor) {
        Ok(frame) => frame,
        Err(err) => {
            REGION_CAPTURE_ACTIVE.store(false, Ordering::SeqCst);
            return Err(err);
        }
    };

    // 4. 冻结帧写入缓存目录（位于 $LOCALDATA/ShelfClip/cache/** 以兼容 assetProtocol）
    let session_id = Uuid::now_v7().to_string();
    if let Err(err) = std::fs::create_dir_all(&state.paths.thumbs_dir) {
        REGION_CAPTURE_ACTIVE.store(false, Ordering::SeqCst);
        return Err(err.into());
    }
    let freeze_path = state
        .paths
        .thumbs_dir
        .join(format!("region_freeze_{session_id}.png"));
    let rgba_img = match RgbaImage::from_raw(frozen.width, frozen.height, frozen.rgba) {
        Some(img) => img,
        None => {
            REGION_CAPTURE_ACTIVE.store(false, Ordering::SeqCst);
            return Err(AppError::Clipboard("冻结帧像素缓冲与尺寸不匹配".to_string()));
        }
    };
    if let Err(err) = rgba_img.save(&freeze_path) {
        REGION_CAPTURE_ACTIVE.store(false, Ordering::SeqCst);
        return Err(err.into());
    }

    let session = RegionSessionInfo {
        session_id: session_id.clone(),
        image_path: freeze_path.to_string_lossy().to_string(),
        frame_width: frozen.width,
        frame_height: frozen.height,
        monitor_left: mon_rect.left,
        monitor_top: mon_rect.top,
        monitor_width: mon_rect.width().max(1),
        monitor_height: mon_rect.height().max(1),
        hdr_display: frozen.hdr_display,
    };
    if let Ok(mut guard) = ACTIVE_REGION_SESSION.lock() {
        *guard = Some(session);
    }

    // 5. 在后台线程创建全屏无边框置顶 WebView2 覆盖层，使用物理像素精确贴合显示器（兼容多 DPI）
    close_region_window(app);
    let url = format!("index.html?window=region&sessionId={session_id}");
    let build_res = WebviewWindowBuilder::new(
        app,
        REGION_CAPTURE_WINDOW_LABEL,
        WebviewUrl::App(url.into()),
    )
    .title("ShelfClip 区域截图")
    .decorations(false)
    .transparent(false)
    .shadow(false)
    .resizable(false)
    .skip_taskbar(true)
    .always_on_top(true)
    .visible(false)
    .build();

    let window = match build_res {
        Ok(win) => win,
        Err(err) => {
            cleanup_region_session(Some(&session_id));
            return Err(AppError::Clipboard(format!("创建区域截图覆盖层失败: {err}")));
        }
    };

    let mon_w = mon_rect.width().max(1) as u32;
    let mon_h = mon_rect.height().max(1) as u32;
    let _ = window.set_position(Position::Physical(PhysicalPosition::new(
        mon_rect.left,
        mon_rect.top,
    )));
    let _ = window.set_size(Size::Physical(PhysicalSize::new(mon_w, mon_h)));
    let _ = window.show();
    let _ = window.set_focus();

    Ok(CaptureOutcome {
        ok: true,
        item_id: None,
        width: frozen.width,
        height: frozen.height,
        mode: "region_pending".to_string(),
        deduplicated: false,
        focus_unchanged: false,
        hdr_display: frozen.hdr_display,
        message: "请在屏幕上框选并标注截图区域".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fullscreen_detection_rules() {
        let mon = RectPx {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let work = RectPx {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };

        // QUNS 独占全屏
        assert!(classify_fullscreen_window(work, mon, work, WS_CAPTION_FLAG, "Game", true));

        // 桌面壳层窗口绝不算全屏
        assert!(!classify_fullscreen_window(mon, mon, work, 0, "Progman", false));
        assert!(!classify_fullscreen_window(mon, mon, work, 0, "WorkerW", false));

        // 无边框全屏游戏/视频
        assert!(classify_fullscreen_window(mon, mon, work, 0, "UnrealWindow", false));

        // 普通最大化 Chrome / VS Code（带 WS_CAPTION 且仅占 rcWork）不误判
        assert!(!classify_fullscreen_window(
            work,
            mon,
            work,
            WS_CAPTION_FLAG,
            "Chrome_WidgetWin_1",
            false
        ));
    }

    #[test]
    fn test_normalize_selection_and_crop_rgba() {
        // 反向拖拽（右下 -> 左上）与边界钳位
        let rect = normalize_selection_rect(12, 14, -5, 2, 10, 10).expect("有效选区");
        assert_eq!(rect, (0, 2, 10, 8));

        // 过小选区自动取消
        assert!(normalize_selection_rect(10, 10, 12, 12, 100, 100).is_none());

        // 4x4 图像裁剪右下角 2x2 并验证像素值
        let mut img = vec![0u8; 4 * 4 * 4];
        for y in 0..4u8 {
            for x in 0..4u8 {
                let idx = ((y * 4 + x) * 4) as usize;
                img[idx] = x * 10;
                img[idx + 1] = y * 10;
                img[idx + 2] = 99;
                img[idx + 3] = 255;
            }
        }
        let cropped = crop_rgba_region(&img, 4, 4, 2, 2, 2, 2).expect("裁剪成功");
        assert_eq!(cropped.len(), 2 * 2 * 4);
        assert_eq!(&cropped[0..4], &[20, 20, 99, 255]); // (2,2)
        assert_eq!(&cropped[12..16], &[30, 30, 99, 255]); // (3,3)
    }

    #[test]
    fn test_decode_png_data_url_or_base64() {
        // "hello" 的标准 Base64
        let raw = decode_png_data_url_or_base64("aGVsbG8=").expect("裸 base64 解码");
        assert_eq!(raw, b"hello");

        let data_url = decode_png_data_url_or_base64("data:image/png;base64,aGVsbG8=\n")
            .expect("data URL 解码");
        assert_eq!(data_url, b"hello");

        assert!(decode_png_data_url_or_base64("   ").is_err());
    }
}
