//! 可控彩色测试窗口与 WDA_EXCLUDEFROMCAPTURE 受保护测试窗口

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, PostQuitMessage,
    RegisterClassW, SetWindowDisplayAffinity, ShowWindow, TranslateMessage, CW_USEDEFAULT, MSG,
    SW_SHOWNORMAL, WDA_EXCLUDEFROMCAPTURE, WM_DESTROY, WM_PAINT, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

pub const NORMAL_DEMO_TITLE: &str = "ShelfClip-Spike03-Normal";
pub const PROTECTED_DEMO_TITLE: &str = "ShelfClip-Spike03-Protected";

unsafe extern "system" fn demo_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let half_w = (rect.right - rect.left) / 2;

            // 左侧绘制明亮蓝色块，右侧绘制明亮橙色块，确保明显非黑
            let left_rect = RECT {
                left: rect.left,
                top: rect.top,
                right: rect.left + half_w,
                bottom: rect.bottom,
            };
            let right_rect = RECT {
                left: rect.left + half_w,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            };
            let blue_brush = CreateSolidBrush(COLORREF(0x00F6_823B));
            let orange_brush = CreateSolidBrush(COLORREF(0x0016_73F9));
            let _ = FillRect(hdc, &left_rect, blue_brush);
            let _ = FillRect(hdc, &right_rect, orange_brush);
            let _ = DeleteObject(blue_brush);
            let _ = DeleteObject(orange_brush);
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

/// 运行彩色测试窗口（protected = true 时设置 WDA_EXCLUDEFROMCAPTURE）
pub fn run_demo_window(protected: bool) {
    unsafe {
        let hinst = match GetModuleHandleW(None) {
            Ok(module) => HINSTANCE(module.0),
            Err(err) => {
                eprintln!("GetModuleHandleW 失败: {err}");
                return;
            }
        };

        let class_name = w!("ShelfClipSpike03DemoClass");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(demo_wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wnd_class);

        let title = if protected {
            PROTECTED_DEMO_TITLE
        } else {
            NORMAL_DEMO_TITLE
        };
        let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            class_name,
            PCWSTR(title_wide.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            640,
            400,
            None,
            None,
            hinst,
            None,
        ) else {
            eprintln!("创建测试窗口失败");
            return;
        };

        if protected {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }

        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
