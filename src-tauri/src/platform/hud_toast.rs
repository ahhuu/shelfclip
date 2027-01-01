//! 全屏置顶无焦点抓拍通知卡片（Windows 11 Fluent 2 纯白高质感样式，纯 Win32 实现）
//!
//! 设计特性：
//! - `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED`：
//!   始终置于普通窗口与无边框全屏应用之上，不抢焦点、点击完全穿透、不出现在任务栏与 Alt+Tab；
//! - 纯净暖白卡片 `RGB(252,253,255)` + Win11 原生 8px 硬件圆角与柔和投影 + 细腻冷银边框；
//! - 内嵌 ShelfClip 液态玻璃 Logo（`42×42` Lanczos3 抗锯齿缩放并 Alpha 混合到白底）；
//! - 右侧 `18px` 丝滑三次缓出滑入 + 淡入 → `2400ms` 停留 → `220ms` 柔和淡出销毁。

use image::imageops::{resize, FilterType};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    GetMonitorInfoW, MonitorFromWindow, SelectObject, SetBkMode, SetDIBitsToDevice, SetTextColor,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_RIGHT, DT_SINGLELINE, DT_VCENTER, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    PeekMessageW, PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes, SetWindowPos,
    ShowWindow, TranslateMessage, HWND_TOPMOST, LWA_ALPHA, MSG, PM_REMOVE, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

/// 通知状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudTone {
    Success,
    Error,
}

/// 通知卡片几何尺寸与边距（贴合 Windows 11 原生 Toast 比例）
pub const HUD_WIDTH_PX: i32 = 360;
pub const HUD_HEIGHT_PX: i32 = 82;
pub const HUD_MARGIN_PX: i32 = 20;
const LOGO_SIZE: u32 = 42;
const LOGO_X: i32 = 16;
const LOGO_Y: i32 = (HUD_HEIGHT_PX - LOGO_SIZE as i32) / 2;

/// 卡片纯白底色（RGB 252,253,255）
const BG_RGB: (u8, u8, u8) = (252, 253, 255);
const BG_COLORREF: COLORREF = COLORREF(0x00FF_FDFC); // 0x00BBGGRR

/// 内嵌高清应用 Logo PNG（打包进二进制，零外部文件依赖）
const EMBEDDED_LOGO_PNG: &[u8] = include_bytes!("../../icons/128x128.png");

/// 原子代数：每弹出一次新通知自增，旧卡片立即退出防重叠
static HUD_GENERATION: AtomicU64 = AtomicU64::new(0);

/// 解码并预混 Logo 到纯白卡片底色（返回顶向下的 32 位 BGRA 缓冲）
fn decode_logo_bgra_on_white(png_bytes: &[u8], target_size: u32) -> Option<Vec<u8>> {
    let rgba_img = image::load_from_memory(png_bytes).ok()?.to_rgba8();
    let scaled = resize(&rgba_img, target_size, target_size, FilterType::Lanczos3);
    let mut bgra = Vec::with_capacity((target_size * target_size * 4) as usize);
    for px in scaled.pixels() {
        let a = px[3] as f32 / 255.0;
        let inv = 1.0 - a;
        let r = (px[0] as f32 * a + BG_RGB.0 as f32 * inv).round().clamp(0.0, 255.0) as u8;
        let g = (px[1] as f32 * a + BG_RGB.1 as f32 * inv).round().clamp(0.0, 255.0) as u8;
        let b = (px[2] as f32 * a + BG_RGB.2 as f32 * inv).round().clamp(0.0, 255.0) as u8;
        bgra.push(b);
        bgra.push(g);
        bgra.push(r);
        bgra.push(255);
    }
    Some(bgra)
}

fn cached_logo_bgra() -> Option<&'static [u8]> {
    static CACHE: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    CACHE
        .get_or_init(|| decode_logo_bgra_on_white(EMBEDDED_LOGO_PNG, LOGO_SIZE))
        .as_deref()
}

/// 计算通知卡片在目标矩形右下角的坐标（防小屏幕越界）
pub fn compute_hud_position(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    width: i32,
    height: i32,
    margin: i32,
) -> (i32, i32) {
    let x = (right - width - margin).max(left);
    let y = (bottom - height - margin).max(top);
    (x, y)
}

/// 去除标题中旧版前导符号（如 "✓ " / "✕ "），配合右侧优雅徽标避免视觉重复
fn strip_leading_symbol(raw: &str) -> &str {
    raw.trim_start_matches(['✓', '✕', '×', ' ']).trim()
}

/// 当前线程绘制载荷
struct HudPaintData {
    title: String,
    subtitle: String,
    tone: HudTone,
}

thread_local! {
    static HUD_PAINT: RefCell<Option<HudPaintData>> = const { RefCell::new(None) };
}

/// 开启 Win11 浅色卡片原生圆角裁切与冷银灰细边框（自带原生柔和阴影）
fn apply_hud_win11_light_card(hwnd: HWND) {
    type DwmSetWindowAttributeFn =
        unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWCP_ROUND: u32 = 2;
    // 细腻冷银灰 RGB(214, 220, 230) -> COLORREF 0x00E6DCD6
    const BORDER_LIGHT: u32 = 0x00E6_DCD6;

    unsafe {
        let Ok(dwm) = LoadLibraryW(w!("dwmapi.dll")) else {
            return;
        };
        let Some(addr) = GetProcAddress(dwm, s!("DwmSetWindowAttribute")) else {
            return;
        };
        let func: DwmSetWindowAttributeFn = std::mem::transmute(addr);

        let dark_mode: u32 = 0; // 浅色原生投影与圆角
        let _ = func(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_mode as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let pref = DWMWCP_ROUND;
        let _ = func(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let border = BORDER_LIGHT;
        let _ = func(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// GDI 绘制 Win11 纯白系统通知样式（左侧高清 Logo + 顶部品牌行 + 清晰双行文案）
unsafe fn paint_hud_window(hdc: HDC, width: i32, height: i32, data: &HudPaintData) {
    let bg_brush = CreateSolidBrush(BG_COLORREF);
    let full_rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    FillRect(hdc, &full_rect, bg_brush);
    let _ = DeleteObject(bg_brush);

    // 左侧绘制高清抗锯齿 ShelfClip Logo
    if let Some(bgra) = cached_logo_bgra() {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: LOGO_SIZE as i32,
                biHeight: -(LOGO_SIZE as i32), // 顶向下
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        SetDIBitsToDevice(
            hdc,
            LOGO_X,
            LOGO_Y,
            LOGO_SIZE,
            LOGO_SIZE,
            0,
            0,
            0,
            LOGO_SIZE,
            bgra.as_ptr().cast(),
            &bmi,
            DIB_RGB_COLORS,
        );
    }

    let _ = SetBkMode(hdc, TRANSPARENT);
    let text_left = LOGO_X + LOGO_SIZE as i32 + 14;
    let text_right = width - 16;

    // 顶部品牌行（左："ShelfClip" 柔和灰，右：精致状态小字）
    let brand_font = CreateFontW(
        -11,
        0,
        0,
        0,
        FW_MEDIUM.0 as i32,
        0,
        0,
        0,
        1,
        0,
        0,
        5, // CLEARTYPE_QUALITY
        0,
        w!("Microsoft YaHei UI"),
    );
    let old_font = SelectObject(hdc, brand_font);
    let _ = SetTextColor(hdc, COLORREF(0x008A_7D72)); // RGB(114, 125, 138)
    let mut brand_wide: Vec<u16> = "ShelfClip".encode_utf16().collect();
    let mut brand_rect = RECT {
        left: text_left,
        top: 12,
        right: text_right - 56,
        bottom: 27,
    };
    let _ = DrawTextW(
        hdc,
        &mut brand_wide,
        &mut brand_rect,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );

    let (badge_text, badge_color) = match data.tone {
        // 柔和翡翠绿 RGB(16, 150, 104) 与克制柔红 RGB(214, 58, 58)
        HudTone::Success => ("✓ 成功", COLORREF(0x0068_9610)),
        HudTone::Error => ("✕ 失败", COLORREF(0x003A_3AD6)),
    };
    let _ = SetTextColor(hdc, badge_color);
    let mut badge_wide: Vec<u16> = badge_text.encode_utf16().collect();
    let mut badge_rect = RECT {
        left: text_right - 56,
        top: 12,
        right: text_right,
        bottom: 27,
    };
    let _ = DrawTextW(
        hdc,
        &mut badge_wide,
        &mut badge_rect,
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );

    // 主标题（深炭黑 RGB 24,28,36 -> 0x00241C18）
    let title_font = CreateFontW(
        -14,
        0,
        0,
        0,
        FW_SEMIBOLD.0 as i32,
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        w!("Microsoft YaHei UI"),
    );
    let _ = SelectObject(hdc, title_font);
    let _ = SetTextColor(hdc, COLORREF(0x0024_1C18));
    let clean_title = strip_leading_symbol(&data.title);
    let mut title_wide: Vec<u16> = clean_title.encode_utf16().collect();
    let mut title_rect = RECT {
        left: text_left,
        top: 29,
        right: text_right,
        bottom: 50,
    };
    let _ = DrawTextW(
        hdc,
        &mut title_wide,
        &mut title_rect,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );

    // 副标题（清晰石板灰 RGB 92,102,120 -> 0x0078665C）
    let sub_font = CreateFontW(
        -12,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        w!("Microsoft YaHei UI"),
    );
    let _ = SelectObject(hdc, sub_font);
    let _ = SetTextColor(hdc, COLORREF(0x0078_665C));
    let mut sub_wide: Vec<u16> = data.subtitle.encode_utf16().collect();
    let mut sub_rect = RECT {
        left: text_left,
        top: 50,
        right: text_right,
        bottom: 69,
    };
    let _ = DrawTextW(
        hdc,
        &mut sub_wide,
        &mut sub_rect,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );

    let _ = SelectObject(hdc, old_font);
    let _ = DeleteObject(brand_font);
    let _ = DeleteObject(title_font);
    let _ = DeleteObject(sub_font);
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            HUD_PAINT.with(|cell| {
                if let Some(ref data) = *cell.borrow() {
                    paint_hud_window(hdc, HUD_WIDTH_PX, HUD_HEIGHT_PX, data);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 在独立后台线程异步弹出 Win11 纯白风格右下角置顶通知（不抢焦点、点击穿透）
pub fn show_capture_hud(title: impl Into<String>, subtitle: impl Into<String>, tone: HudTone) {
    let title_str = title.into();
    let subtitle_str = subtitle.into();
    let my_gen = HUD_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

    std::thread::spawn(move || unsafe {
        let fg = GetForegroundWindow();
        let monitor = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (left, top, right, bottom) = if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcMonitor;
            (r.left, r.top, r.right, r.bottom)
        } else {
            (0, 0, 1920, 1080)
        };
        let (target_x, target_y) = compute_hud_position(
            left,
            top,
            right,
            bottom,
            HUD_WIDTH_PX,
            HUD_HEIGHT_PX,
            HUD_MARGIN_PX,
        );

        let Ok(hmod) = GetModuleHandleW(None) else {
            return;
        };
        let hinstance = HINSTANCE(hmod.0);
        let class_name: PCWSTR = w!("ShelfClipCaptureHudLightClass");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(hud_wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        HUD_PAINT.with(|cell| {
            *cell.borrow_mut() = Some(HudPaintData {
                title: title_str,
                subtitle: subtitle_str,
                tone,
            });
        });

        let slide_offset = 18;
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TRANSPARENT
                | WS_EX_LAYERED,
            class_name,
            w!("ShelfClip Notification"),
            WS_POPUP,
            target_x + slide_offset,
            target_y,
            HUD_WIDTH_PX,
            HUD_HEIGHT_PX,
            HWND::default(),
            None,
            hinstance,
            None,
        ) else {
            HUD_PAINT.with(|cell| {
                let _ = cell.borrow_mut().take();
            });
            return;
        };

        apply_hud_win11_light_card(hwnd);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        // 160ms 三次缓出滑入+淡入 -> 2400ms 停留 -> 220ms 柔和淡出
        let start = Instant::now();
        let fade_in = Duration::from_millis(160);
        let hold_end = fade_in + Duration::from_millis(2400);
        let total = hold_end + Duration::from_millis(220);
        let mut msg = MSG::default();

        while start.elapsed() < total && HUD_GENERATION.load(Ordering::SeqCst) == my_gen {
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let elapsed = start.elapsed();
            let (alpha, cur_x) = if elapsed < fade_in {
                let t = (elapsed.as_secs_f32() / fade_in.as_secs_f32()).clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - t).powi(3);
                let a = (ease * 246.0).clamp(0.0, 246.0) as u8;
                let dx = ((1.0 - ease) * slide_offset as f32).round() as i32;
                (a, target_x + dx)
            } else if elapsed <= hold_end {
                (246, target_x)
            } else {
                let p = ((elapsed - hold_end).as_secs_f32() / 0.22).clamp(0.0, 1.0);
                (((1.0 - p) * 246.0).clamp(0.0, 246.0) as u8, target_x)
            };
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                cur_x,
                target_y,
                HUD_WIDTH_PX,
                HUD_HEIGHT_PX,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
            std::thread::sleep(Duration::from_millis(16));
        }

        let _ = DestroyWindow(hwnd);
        HUD_PAINT.with(|cell| {
            let _ = cell.borrow_mut().take();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_hud_position_bottom_right_and_clamp() {
        let (x, y) = compute_hud_position(0, 0, 1920, 1080, HUD_WIDTH_PX, HUD_HEIGHT_PX, HUD_MARGIN_PX);
        assert_eq!((x, y), (1920 - HUD_WIDTH_PX - HUD_MARGIN_PX, 1080 - HUD_HEIGHT_PX - HUD_MARGIN_PX));

        let (cx, cy) = compute_hud_position(-300, 0, 0, 60, HUD_WIDTH_PX, HUD_HEIGHT_PX, HUD_MARGIN_PX);
        assert_eq!((cx, cy), (-300, 0));
    }

    #[test]
    fn test_embedded_logo_decodes_and_blends_on_white() {
        let bgra = decode_logo_bgra_on_white(EMBEDDED_LOGO_PNG, LOGO_SIZE)
            .expect("内嵌 Logo 解码失败");
        assert_eq!(bgra.len(), (LOGO_SIZE * LOGO_SIZE * 4) as usize);
        // 左上透明角混合纯白后应为纯白 (255, 253, 252)
        assert_eq!((bgra[0], bgra[1], bgra[2], bgra[3]), (255, 253, 252, 255));
        assert_eq!(strip_leading_symbol("✓ 窗口抓拍成功"), "窗口抓拍成功");
    }
}
