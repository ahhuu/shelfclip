//! 独立跨进程测试目标窗口（--target-window 模式）
//!
//! 用于自动化跨进程粘贴实测，避免触碰用户自己打开的记事本或其他软件。

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostQuitMessage,
    RegisterClassW, SendMessageW, ShowWindow, TranslateMessage, CW_USEDEFAULT,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, MSG, SW_SHOWNORMAL, WM_CREATE, WM_DESTROY,
    WM_SETFOCUS, WM_SIZE, WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE, WS_VSCROLL,
};

pub const TARGET_WINDOW_TITLE: &str = "ShelfClip-Spike02-Target";
const EDIT_CONTROL_ID: usize = 1001;

static mut EDIT_HWND: isize = 0;

unsafe extern "system" fn target_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            if let Ok(edit) = CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
                0,
                0,
                460,
                260,
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::HMENU(EDIT_CONTROL_ID as *mut core::ffi::c_void),
                HINSTANCE(hinst.0),
                None,
            ) {
                EDIT_HWND = edit.0 as isize;
                let _ = SetFocus(edit);
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            if EDIT_HWND != 0 {
                let _ = SetFocus(HWND(EDIT_HWND as *mut core::ffi::c_void));
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let width = (lparam.0 & 0xFFFF) as i32;
            let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
            if EDIT_HWND != 0 {
                let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                    HWND(EDIT_HWND as *mut core::ffi::c_void),
                    0,
                    0,
                    width,
                    height,
                    true,
                );
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 运行独立测试目标窗口消息循环，直到收到 WM_CLOSE
pub fn run_target_window() {
    unsafe {
        let hinst = match GetModuleHandleW(None) {
            Ok(module) => HINSTANCE(module.0),
            Err(err) => {
                eprintln!("GetModuleHandleW 失败: {err}");
                return;
            }
        };

        let class_name = w!("ShelfClipSpike02TargetClass");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(target_wnd_proc),
            hInstance: hinst,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wnd_class);

        let title_wide: Vec<u16> = TARGET_WINDOW_TITLE
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            class_name,
            PCWSTR(title_wide.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            480,
            300,
            None,
            None,
            hinst,
            None,
        ) else {
            eprintln!("创建测试目标窗口失败");
            return;
        };

        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 通过 WM_GETTEXT 跨进程读取目标窗口 EDIT 子控件文本
pub fn read_edit_text(edit_hwnd: HWND) -> String {
    const WM_GETTEXTLENGTH: u32 = 0x000E;
    const WM_GETTEXT: u32 = 0x000D;
    unsafe {
        let len = SendMessageW(edit_hwnd, WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0)).0 as usize;
        if len == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len + 1];
        let copied = SendMessageW(
            edit_hwnd,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
        )
        .0 as usize;
        String::from_utf16_lossy(&buf[..copied.min(buf.len())])
    }
}

/// 清空目标窗口 EDIT 子控件文本
pub fn clear_edit_text(edit_hwnd: HWND) {
    const WM_SETTEXT: u32 = 0x000C;
    let empty: [u16; 1] = [0];
    unsafe {
        let _ = SendMessageW(
            edit_hwnd,
            WM_SETTEXT,
            WPARAM(0),
            LPARAM(empty.as_ptr() as isize),
        );
    }
}
