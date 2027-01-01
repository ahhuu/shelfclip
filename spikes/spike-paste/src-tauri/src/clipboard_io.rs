//! 最小纯文本剪贴板写入封装（Win32 CF_UNICODETEXT）

use crate::error::SpikeError;
use std::time::Duration;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

/// Win32 CF_UNICODETEXT 标准格式常量
const CF_UNICODETEXT: u32 = 13;

/// 将 UTF-8 文本以 CF_UNICODETEXT 写入系统剪贴板（带占用重试）
pub fn write_unicode_text(text: &str) -> Result<(), SpikeError> {
    let utf16_units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16_units.len() * std::mem::size_of::<u16>();

    // 其他软件可能短暂占用剪贴板，最多重试 5 次、间隔 20ms
    let mut opened = false;
    for attempt in 0..5 {
        let open_res = unsafe { OpenClipboard(None) };
        if open_res.is_ok() {
            opened = true;
            break;
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if !opened {
        return Err(SpikeError::Clipboard("OpenClipboard 多次重试仍被占用".to_string()));
    }

    let write_res: Result<(), SpikeError> = unsafe {
        if let Err(err) = EmptyClipboard() {
            return Err(SpikeError::Clipboard(format!("EmptyClipboard 失败: {err}")));
        }

        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)
            .map_err(|err| SpikeError::Clipboard(format!("GlobalAlloc 失败: {err}")))?;
        let locked_ptr = GlobalLock(hmem);
        if locked_ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err(SpikeError::Clipboard("GlobalLock 返回空指针".to_string()));
        }

        std::ptr::copy_nonoverlapping(
            utf16_units.as_ptr().cast::<u8>(),
            locked_ptr.cast::<u8>(),
            byte_len,
        );
        let _ = GlobalUnlock(hmem);

        // SetClipboardData 成功后所有权转移给系统剪贴板，仅在失败时手动释放 hmem
        if let Err(err) = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)) {
            let _ = GlobalFree(hmem);
            return Err(SpikeError::Clipboard(format!("SetClipboardData 失败: {err}")));
        }
        Ok(())
    };

    unsafe {
        let _ = CloseClipboard();
    }
    write_res
}
