//! Win32 原生无边框置顶贴图小窗：拖动、滚轮缩放、Ctrl/Shift+滚轮透明、右键菜单与双击/Esc 关闭
//!
//! 每张贴图运行在独立轻量 OS 线程中，不额外创建 WebView2 进程，内存与 CPU 占用极低。

use crate::clipboard::image_store::{decode_png_bytes_checked, DEFAULT_MAX_IMAGE_PIXELS};
use crate::error::AppError;
use serde::Serialize;
use std::cell::RefCell;
use std::path::Path;
use std::sync::{Mutex, Once, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, DeleteDC,
    DeleteObject, EndPaint, GetDC, GetMonitorInfoW, GetStockObject, InvalidateRect,
    MonitorFromPoint, Rectangle, ReleaseDC, SelectObject, SetDIBits, SetStretchBltMode,
    StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC,
    HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, NULL_BRUSH, PAINTSTRUCT, PS_SOLID, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowRect, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes, SetWindowPos, TrackPopupMenu,
    TranslateMessage, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, IDC_SIZEALL, LWA_ALPHA, MF_SEPARATOR,
    MF_STRING, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

const MIN_PIN_DIMENSION: u32 = 80;
const MENU_RESET_SIZE: usize = 1;
const MENU_ALPHA_100: usize = 2;
const MENU_ALPHA_75: usize = 3;
const MENU_ALPHA_50: usize = 4;
const MENU_CLOSE: usize = 5;

static REGISTER_PIN_CLASS: Once = Once::new();
static OPEN_PIN_WINDOWS: OnceLock<Mutex<Vec<isize>>> = OnceLock::new();

fn pin_registry() -> &'static Mutex<Vec<isize>> {
    OPEN_PIN_WINDOWS.get_or_init(|| Mutex::new(Vec::new()))
}

fn register_pin_hwnd(hwnd: HWND) -> usize {
    let Ok(mut guard) = pin_registry().lock() else {
        return 0;
    };
    guard.push(hwnd.0 as isize);
    guard.len()
}

fn unregister_pin_hwnd(hwnd: HWND) {
    if let Ok(mut guard) = pin_registry().lock() {
        guard.retain(|&raw| raw != hwnd.0 as isize);
    }
}

/// 关闭全部已打开的贴图置顶小窗（在退出或手动清理时调用）
pub fn close_all_pin_windows() -> usize {
    let handles = if let Ok(mut guard) = pin_registry().lock() {
        std::mem::take(&mut *guard)
    } else {
        Vec::new()
    };
    let count = handles.len();
    for raw in handles {
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        unsafe {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    count
}

/// 打开贴图置顶窗口结果
#[derive(Debug, Clone, Serialize)]
pub struct PinOverlayOutcome {
    pub window_count: usize,
    pub width: u32,
    pub height: u32,
    pub message: String,
}

/// 计算贴图初始显示尺寸（保持宽高比、不超过工作区上限、不主动放大原图）
pub fn compute_initial_pin_size(img_w: u32, img_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if img_w == 0 || img_h == 0 {
        return (MIN_PIN_DIMENSION, MIN_PIN_DIMENSION);
    }
    let scale_w = if img_w > max_w && max_w > 0 {
        (max_w as f64) / (img_w as f64)
    } else {
        1.0
    };
    let scale_h = if img_h > max_h && max_h > 0 {
        (max_h as f64) / (img_h as f64)
    } else {
        1.0
    };
    let scale = scale_w.min(scale_h).min(1.0);
    let w = ((img_w as f64) * scale).round().max(1.0) as u32;
    let h = ((img_h as f64) * scale).round().max(1.0) as u32;
    (w, h)
}

/// 计算滚轮缩放后的倍率与像素尺寸（倍率限制在 0.2~4.0，最小边长 80px）
pub fn compute_zoomed_size(
    orig_w: u32,
    orig_h: u32,
    current_scale: f64,
    wheel_steps: i32,
) -> (f64, u32, u32) {
    let factor = 1.10_f64.powi(wheel_steps);
    let next_scale = (current_scale * factor).clamp(0.2, 4.0);
    let min_scale_w = (MIN_PIN_DIMENSION.min(orig_w) as f64) / (orig_w.max(1) as f64);
    let min_scale_h = (MIN_PIN_DIMENSION.min(orig_h) as f64) / (orig_h.max(1) as f64);
    let final_scale = next_scale.max(min_scale_w.max(min_scale_h)).clamp(0.2, 4.0);
    let w = ((orig_w as f64) * final_scale).round().max(1.0) as u32;
    let h = ((orig_h as f64) * final_scale).round().max(1.0) as u32;
    (final_scale, w, h)
}

/// 计算滚轮调节透明度后的值与 Alpha 字节（限制 0.20~1.00）
pub fn compute_next_opacity(current_opacity: f64, wheel_steps: i32) -> (f64, u8) {
    let next = (current_opacity + (wheel_steps as f64) * 0.08).clamp(0.2, 1.0);
    let alpha = (next * 255.0).round().clamp(51.0, 255.0) as u8;
    (next, alpha)
}

struct PinWindowState {
    img_dc: HDC,
    img_bmp: HBITMAP,
    img_old: HGDIOBJ,
    orig_w: u32,
    orig_h: u32,
    cur_w: u32,
    cur_h: u32,
    scale: f64,
    opacity: f64,
    dragging: bool,
    drag_cursor_x: i32,
    drag_cursor_y: i32,
    drag_win_x: i32,
    drag_win_y: i32,
}

thread_local! {
    static PIN_STATE: RefCell<Option<PinWindowState>> = const { RefCell::new(None) };
}

unsafe fn apply_opacity(hwnd: HWND, opacity: f64) {
    let clamped = opacity.clamp(0.2, 1.0);
    let alpha = (clamped * 255.0).round().clamp(51.0, 255.0) as u8;
    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
}

unsafe fn show_pin_context_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let _ = AppendMenuW(menu, MF_STRING, MENU_RESET_SIZE, w!("原始尺寸 (100%)"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, MENU_ALPHA_100, w!("透明度 100%"));
    let _ = AppendMenuW(menu, MF_STRING, MENU_ALPHA_75, w!("透明度 75%"));
    let _ = AppendMenuW(menu, MF_STRING, MENU_ALPHA_50, w!("透明度 50%"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, MENU_CLOSE, w!("关闭贴图 (双击 / Esc)"));

    let mut cursor = POINT::default();
    let _ = GetCursorPos(&mut cursor);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        cursor.x,
        cursor.y,
        0,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);

    match cmd.0 as usize {
        MENU_RESET_SIZE => {
            let new_size = PIN_STATE.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let state = borrow.as_mut()?;
                state.scale = 1.0;
                state.cur_w = state.orig_w;
                state.cur_h = state.orig_h;
                Some((state.cur_w, state.cur_h))
            });
            if let Some((w, h)) = new_size {
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    0,
                    0,
                    w as i32,
                    h as i32,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        MENU_ALPHA_100 | MENU_ALPHA_75 | MENU_ALPHA_50 => {
            let target = match cmd.0 as usize {
                MENU_ALPHA_75 => 0.75,
                MENU_ALPHA_50 => 0.50,
                _ => 1.0,
            };
            PIN_STATE.with(|cell| {
                if let Some(ref mut state) = *cell.borrow_mut() {
                    state.opacity = target;
                }
            });
            apply_opacity(hwnd, target);
        }
        MENU_CLOSE => {
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}

unsafe extern "system" fn pin_wndproc(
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
            PIN_STATE.with(|cell| {
                if let Some(ref state) = *cell.borrow() {
                    let dst_w = state.cur_w as i32;
                    let dst_h = state.cur_h as i32;
                    let mem_dc = CreateCompatibleDC(hdc);
                    let back_bmp = CreateCompatibleBitmap(hdc, dst_w, dst_h);
                    let old_back = SelectObject(mem_dc, back_bmp);

                    let _ = SetStretchBltMode(mem_dc, HALFTONE);
                    let _ = StretchBlt(
                        mem_dc,
                        0,
                        0,
                        dst_w,
                        dst_h,
                        state.img_dc,
                        0,
                        0,
                        state.orig_w as i32,
                        state.orig_h as i32,
                        SRCCOPY,
                    );

                    // 1px 蓝色细边框，避免纯白截图与浅色背景融为一体
                    let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00FA_A560));
                    let old_pen = SelectObject(mem_dc, pen);
                    let old_brush = SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
                    let _ = Rectangle(mem_dc, 0, 0, dst_w, dst_h);
                    let _ = SelectObject(mem_dc, old_brush);
                    let _ = SelectObject(mem_dc, old_pen);
                    let _ = DeleteObject(pen);

                    let _ = BitBlt(hdc, 0, 0, dst_w, dst_h, mem_dc, 0, 0, SRCCOPY);
                    let _ = SelectObject(mem_dc, old_back);
                    let _ = DeleteObject(back_bmp);
                    let _ = DeleteDC(mem_dc);
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let mut rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rect);
            PIN_STATE.with(|cell| {
                if let Some(ref mut state) = *cell.borrow_mut() {
                    state.dragging = true;
                    state.drag_cursor_x = cursor.x;
                    state.drag_cursor_y = cursor.y;
                    state.drag_win_x = rect.left;
                    state.drag_win_y = rect.top;
                }
            });
            let _ = SetCapture(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let move_target = PIN_STATE.with(|cell| {
                let borrow = cell.borrow();
                let state = borrow.as_ref()?;
                if !state.dragging {
                    return None;
                }
                let mut cursor = POINT::default();
                let _ = GetCursorPos(&mut cursor);
                Some((
                    state.drag_win_x + (cursor.x - state.drag_cursor_x),
                    state.drag_win_y + (cursor.y - state.drag_cursor_y),
                ))
            });
            if let Some((x, y)) = move_target {
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            PIN_STATE.with(|cell| {
                if let Some(ref mut state) = *cell.borrow_mut() {
                    state.dragging = false;
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_pin_context_menu(hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as u16 as i16) as i32;
            let steps = if delta == 0 {
                0
            } else if delta.abs() < 120 {
                delta.signum()
            } else {
                delta / 120
            };
            if steps == 0 {
                return LRESULT(0);
            }
            let mod_held =
                GetKeyState(VK_CONTROL.0 as i32) < 0 || GetKeyState(VK_SHIFT.0 as i32) < 0;

            if mod_held {
                let next_opacity = PIN_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let state = borrow.as_mut()?;
                    let (op, _) = compute_next_opacity(state.opacity, steps);
                    state.opacity = op;
                    Some(op)
                });
                if let Some(op) = next_opacity {
                    apply_opacity(hwnd, op);
                }
            } else {
                let next_size = PIN_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let state = borrow.as_mut()?;
                    let (scale, w, h) =
                        compute_zoomed_size(state.orig_w, state.orig_h, state.scale, steps);
                    state.scale = scale;
                    state.cur_w = w;
                    state.cur_h = h;
                    Some((w, h))
                });
                if let Some((w, h)) = next_size {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND::default(),
                        0,
                        0,
                        w as i32,
                        h as i32,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            unregister_pin_hwnd(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 解码本地 PNG 并在独立 Win32 线程启动置顶贴图小窗
pub fn spawn_pin_image_window(image_path: &str) -> Result<PinOverlayOutcome, AppError> {
    if !Path::new(image_path).is_file() {
        return Err(AppError::NotFound(format!("原图文件不存在: {image_path}")));
    }
    let png_bytes = std::fs::read(image_path)?;
    let (orig_w, orig_h, rgba) = decode_png_bytes_checked(&png_bytes, DEFAULT_MAX_IMAGE_PIXELS)?;

    // 根据鼠标所在显示器工作区计算初始尺寸与错落居中位置
    let mut cursor = POINT::default();
    let _ = unsafe { GetCursorPos(&mut cursor) };
    let hmonitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY) };
    let mut mon_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (work_left, work_top, work_w, work_h) = if unsafe {
        GetMonitorInfoW(hmonitor, &mut mon_info)
    }
    .as_bool()
    {
        (
            mon_info.rcWork.left,
            mon_info.rcWork.top,
            (mon_info.rcWork.right - mon_info.rcWork.left).max(320) as u32,
            (mon_info.rcWork.bottom - mon_info.rcWork.top).max(240) as u32,
        )
    } else {
        (0, 0, 1920, 1040)
    };

    let (init_w, init_h) =
        compute_initial_pin_size(orig_w, orig_h, (work_w * 6) / 10, (work_h * 6) / 10);
    let init_scale = (init_w as f64) / (orig_w.max(1) as f64);
    let existing_count = pin_registry().lock().map(|g| g.len()).unwrap_or(0);
    let cascade = ((existing_count % 6) as i32) * 24;
    let init_x = work_left + (((work_w.saturating_sub(init_w)) / 2) as i32) + cascade;
    let init_y = work_top + (((work_h.saturating_sub(init_h)) / 2) as i32) + cascade;

    // 预转换为自顶向下 32-bit BGRA，缩短窗口线程启动时间
    let pixel_count = (orig_w as usize).saturating_mul(orig_h as usize);
    let mut bgra = vec![0u8; pixel_count * 4];
    for (idx, px) in rgba.chunks_exact(4).take(pixel_count).enumerate() {
        let base = idx * 4;
        bgra[base] = px[2];
        bgra[base + 1] = px[1];
        bgra[base + 2] = px[0];
        bgra[base + 3] = 255;
    }

    std::thread::spawn(move || unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let class_name: PCWSTR = w!("ShelfClipPinImageWindow");
        REGISTER_PIN_CLASS.call_once(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(pin_wndproc),
                hInstance: hinstance.into(),
                hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });

        let screen_dc = GetDC(HWND::default());
        let img_dc = CreateCompatibleDC(screen_dc);
        let img_bmp = CreateCompatibleBitmap(screen_dc, orig_w as i32, orig_h as i32);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: orig_w as i32,
                biHeight: -(orig_h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let _ = SetDIBits(
            img_dc,
            img_bmp,
            0,
            orig_h,
            bgra.as_ptr().cast(),
            &bmi,
            DIB_RGB_COLORS,
        );
        let img_old = SelectObject(img_dc, img_bmp);
        let _ = ReleaseDC(HWND::default(), screen_dc);

        PIN_STATE.with(|cell| {
            *cell.borrow_mut() = Some(PinWindowState {
                img_dc,
                img_bmp,
                img_old,
                orig_w,
                orig_h,
                cur_w: init_w,
                cur_h: init_h,
                scale: init_scale,
                opacity: 1.0,
                dragging: false,
                drag_cursor_x: 0,
                drag_cursor_y: 0,
                drag_win_x: init_x,
                drag_win_y: init_y,
            });
        });

        let hwnd_res = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class_name,
            w!("ShelfClip 贴图"),
            WS_POPUP | WS_VISIBLE,
            init_x,
            init_y,
            init_w as i32,
            init_h as i32,
            HWND::default(),
            None,
            hinstance,
            None,
        );
        if let Ok(hwnd) = hwnd_res {
            let _ = register_pin_hwnd(hwnd);
            apply_opacity(hwnd, 1.0);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        PIN_STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().take() {
                let _ = SelectObject(state.img_dc, state.img_old);
                let _ = DeleteObject(state.img_bmp);
                let _ = DeleteDC(state.img_dc);
            }
        });
    });

    Ok(PinOverlayOutcome {
        window_count: existing_count + 1,
        width: init_w,
        height: init_h,
        message: "已贴图置顶（滚轮缩放 · Ctrl+滚轮透明 · 双击关闭）".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_initial_pin_size_respects_bounds_and_aspect() {
        // 小图不主动放大
        assert_eq!(compute_initial_pin_size(320, 200, 1000, 600), (320, 200));
        // 大图按宽高比等比缩放进工作区
        let (w, h) = compute_initial_pin_size(2000, 1000, 800, 600);
        assert_eq!((w, h), (800, 400));
        // 竖图以高度为约束
        let (vw, vh) = compute_initial_pin_size(1000, 2000, 800, 600);
        assert_eq!((vw, vh), (300, 600));
    }

    #[test]
    fn test_zoom_and_opacity_clamping() {
        let (s_up, w_up, _) = compute_zoomed_size(500, 500, 1.0, 2);
        assert!(s_up > 1.2 && w_up > 600);
        let (s_max, _, _) = compute_zoomed_size(500, 500, 3.8, 10);
        assert!((s_max - 4.0).abs() < 1e-6);
        let (s_min, w_min, _) = compute_zoomed_size(1000, 1000, 0.25, -10);
        assert!((s_min - 0.2).abs() < 1e-6);
        assert!(w_min >= MIN_PIN_DIMENSION);

        let (op_low, alpha_low) = compute_next_opacity(0.25, -5);
        assert!((op_low - 0.2).abs() < 1e-6);
        assert_eq!(alpha_low, 51);
        let (op_high, alpha_high) = compute_next_opacity(0.95, 5);
        assert!((op_high - 1.0).abs() < 1e-6);
        assert_eq!(alpha_high, 255);
    }
}
