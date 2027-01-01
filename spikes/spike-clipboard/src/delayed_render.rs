//! 真实 Win32 延迟渲染测试宿主（模拟 Office/Excel 的 WM_RENDERFORMAT 慢速生成）

use crate::error::ClipboardError;
use crate::formats::CF_UNICODETEXT;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{
    GlobalFree, SetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, NO_ERROR, WPARAM,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WM_CLOSE, WM_DESTROY,
    WNDCLASSW,
};

const WM_RENDERFORMAT: u32 = 0x0305;
const WM_RENDERALLFORMATS: u32 = 0x0306;
pub const DELAYED_TEXT_VALUE: &str = "DELAYED_RENDER_OK";

fn write_delayed_text_now() {
    let units: Vec<u16> = DELAYED_TEXT_VALUE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let byte_len = units.len() * std::mem::size_of::<u16>();
    unsafe {
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) {
            let ptr = GlobalLock(hmem);
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(
                    units.as_ptr().cast::<u8>(),
                    ptr.cast::<u8>(),
                    byte_len,
                );
                let _ = GlobalUnlock(hmem);
                if SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_err() {
                    let _ = GlobalFree(hmem);
                }
            } else {
                let _ = GlobalFree(hmem);
            }
        }
    }
}

unsafe extern "system" fn delayed_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_RENDERFORMAT => {
            if wparam.0 as u32 == CF_UNICODETEXT {
                // 模拟 Office/Excel 慢速生成剪贴板内容
                std::thread::sleep(Duration::from_millis(120));
                write_delayed_text_now();
            }
            LRESULT(0)
        }
        WM_RENDERALLFORMATS => {
            if OpenClipboard(hwnd).is_ok() {
                write_delayed_text_now();
                let _ = CloseClipboard();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub struct DelayedRenderHost {
    hwnd_raw: isize,
    thread: Option<JoinHandle<()>>,
}

impl DelayedRenderHost {
    /// 启动延迟渲染窗口并立即向剪贴板注册空句柄 CF_UNICODETEXT
    pub fn start_and_offer() -> Result<Self, ClipboardError> {
        let (tx, rx) = mpsc::sync_channel::<Result<isize, String>>(1);

        let thread = std::thread::spawn(move || unsafe {
            let hinst = match GetModuleHandleW(None) {
                Ok(m) => HINSTANCE(m.0),
                Err(err) => {
                    let _ = tx.send(Err(format!("GetModuleHandleW 失败: {err}")));
                    return;
                }
            };
            let class_name = w!("ShelfClipSpike04DelayedHost");
            let wnd_class = WNDCLASSW {
                lpfnWndProc: Some(delayed_wnd_proc),
                hInstance: hinst,
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wnd_class);

            let hwnd = match CreateWindowExW(
                Default::default(),
                class_name,
                w!("DelayedHost"),
                Default::default(),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(err) => {
                    let _ = tx.send(Err(format!("CreateWindowExW 失败: {err}")));
                    return;
                }
            };

            if OpenClipboard(hwnd).is_err() {
                let _ = DestroyWindow(hwnd);
                let _ = tx.send(Err("延迟渲染宿主 OpenClipboard 失败".to_string()));
                return;
            }
            let _ = EmptyClipboard();
            // 传入 NULL 句柄触发标准 Win32 延迟渲染协议；成功时 API 同样返回 NULL，windows-rs 会将其转为 code=0 的 Err
            SetLastError(NO_ERROR);
            let offer_ok = match SetClipboardData(CF_UNICODETEXT, HANDLE(std::ptr::null_mut())) {
                Ok(_) => true,
                Err(err) => err.code().0 == 0,
            };
            let _ = CloseClipboard();
            if !offer_ok {
                let _ = DestroyWindow(hwnd);
                let _ = tx.send(Err("延迟渲染 SetClipboardData(NULL) 失败".to_string()));
                return;
            }

            let _ = tx.send(Ok(hwnd.0 as isize));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });

        let hwnd_raw = match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(raw)) => raw,
            Ok(Err(msg)) => return Err(ClipboardError::Win32(msg)),
            Err(_) => return Err(ClipboardError::Other("等待延迟渲染宿主超时".to_string())),
        };

        Ok(Self {
            hwnd_raw,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        if self.hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd_raw as *mut core::ffi::c_void),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            self.hwnd_raw = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
