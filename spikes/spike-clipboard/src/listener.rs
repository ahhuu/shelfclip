//! 双线程事件驱动剪贴板监听器（HWND_MESSAGE + AddClipboardFormatListener）

use crate::error::ClipboardError;
use crate::formats::{
    file_name_from_path, pick_source_process, read_clipboard_snapshot, ClipboardFormats,
    ClipboardSnapshot, SnapshotDisposition,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardOwner, GetClipboardSequenceNumber,
    RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, GetWindowThreadProcessId, PostMessageW, RegisterClassW, TranslateMessage,
    HWND_MESSAGE, MSG, WM_CLOSE, WM_DESTROY, WNDCLASSW,
};

const WM_CLIPBOARDUPDATE: u32 = 0x031D;

/// 监听线程投递给读取工作线程的轻量事件
struct RawClipboardSignal {
    seq: u32,
    owner_process: Option<String>,
    foreground_process: Option<String>,
    received_at: Instant,
}

/// 监听端最终产出的完整采集事件
#[derive(Debug, Clone, Serialize)]
pub struct ClipCaptureEvent {
    pub seq: u32,
    pub source_app: String,
    pub owner_process: Option<String>,
    pub foreground_process: Option<String>,
    pub snapshot: Option<ClipboardSnapshot>,
    pub error: Option<String>,
    pub processing_ms: f64,
}

/// 监听器运行时上下文（放在静态线程局部避免裸指针跨线程问题）
struct ListenerContext {
    signal_tx: mpsc::Sender<RawClipboardSignal>,
    last_self_seq: Arc<AtomicU32>,
    suppressed_by_seq: Arc<AtomicUsize>,
}

thread_local! {
    static LISTENER_CTX: std::cell::RefCell<Option<ListenerContext>> = const { std::cell::RefCell::new(None) };
}

fn query_window_process_name(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let _ = PathBuf::from(&full);
        Some(file_name_from_path(&full))
    }
}

unsafe extern "system" fn listener_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            let seq = GetClipboardSequenceNumber();
            let owner_process = GetClipboardOwner().ok().and_then(query_window_process_name);
            let foreground_process = query_window_process_name(GetForegroundWindow());

            LISTENER_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow().as_ref() {
                    let self_seq = ctx.last_self_seq.load(Ordering::SeqCst);
                    // 快速路径：命中自写序号直接拦截，不投递读取任务
                    if self_seq != 0 && seq == self_seq {
                        ctx.suppressed_by_seq.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                    let _ = ctx.signal_tx.send(RawClipboardSignal {
                        seq,
                        owner_process,
                        foreground_process,
                        received_at: Instant::now(),
                    });
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = RemoveClipboardFormatListener(hwnd);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 正在运行的双线程剪贴板监听器句柄
pub struct ClipboardListener {
    pub formats: ClipboardFormats,
    pub last_self_seq: Arc<AtomicU32>,
    pub suppressed_by_seq: Arc<AtomicUsize>,
    pub suppressed_by_marker: Arc<AtomicUsize>,
    pub event_rx: mpsc::Receiver<ClipCaptureEvent>,
    hwnd_raw: isize,
    msg_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
}

impl ClipboardListener {
    pub fn start(max_wait_ms: u64) -> Result<Self, ClipboardError> {
        let formats = ClipboardFormats::register()?;
        let last_self_seq = Arc::new(AtomicU32::new(0));
        let suppressed_by_seq = Arc::new(AtomicUsize::new(0));
        let suppressed_by_marker = Arc::new(AtomicUsize::new(0));

        let (signal_tx, signal_rx) = mpsc::channel::<RawClipboardSignal>();
        let (event_tx, event_rx) = mpsc::channel::<ClipCaptureEvent>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);

        let worker_formats = formats;
        let worker_marker_counter = Arc::clone(&suppressed_by_marker);
        let worker_thread = std::thread::spawn(move || {
            while let Ok(signal) = signal_rx.recv() {
                let source_app = pick_source_process(
                    signal.owner_process.as_deref(),
                    signal.foreground_process.as_deref(),
                );
                let snap_res = read_clipboard_snapshot(&worker_formats, max_wait_ms);
                let processing_ms =
                    (signal.received_at.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;

                let event = match snap_res {
                    Ok(snapshot) => {
                        if matches!(snapshot.disposition, SnapshotDisposition::SuppressedInternal) {
                            worker_marker_counter.fetch_add(1, Ordering::SeqCst);
                        }
                        ClipCaptureEvent {
                            seq: signal.seq,
                            source_app,
                            owner_process: signal.owner_process,
                            foreground_process: signal.foreground_process,
                            snapshot: Some(snapshot),
                            error: None,
                            processing_ms,
                        }
                    }
                    Err(err) => ClipCaptureEvent {
                        seq: signal.seq,
                        source_app,
                        owner_process: signal.owner_process,
                        foreground_process: signal.foreground_process,
                        snapshot: None,
                        error: Some(err.to_string()),
                        processing_ms,
                    },
                };
                if event_tx.send(event).is_err() {
                    break;
                }
            }
        });

        let msg_seq = Arc::clone(&last_self_seq);
        let msg_suppressed = Arc::clone(&suppressed_by_seq);
        let msg_thread = std::thread::spawn(move || {
            LISTENER_CTX.with(|cell| {
                *cell.borrow_mut() = Some(ListenerContext {
                    signal_tx,
                    last_self_seq: msg_seq,
                    suppressed_by_seq: msg_suppressed,
                });
            });

            let hwnd = unsafe {
                let hinst = match GetModuleHandleW(None) {
                    Ok(m) => HINSTANCE(m.0),
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("GetModuleHandleW 失败: {err}")));
                        return;
                    }
                };
                let class_name = w!("ShelfClipSpike04ClipboardMsgWnd");
                let wnd_class = WNDCLASSW {
                    lpfnWndProc: Some(listener_wnd_proc),
                    hInstance: hinst,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wnd_class);

                let hwnd = match CreateWindowExW(
                    Default::default(),
                    class_name,
                    w!("ShelfClipSpike04Msg"),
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
                        let _ = ready_tx.send(Err(format!("CreateWindowExW 失败: {err}")));
                        return;
                    }
                };

                if let Err(err) = AddClipboardFormatListener(hwnd) {
                    let _ = DestroyWindow(hwnd);
                    let _ = ready_tx.send(Err(format!("AddClipboardFormatListener 失败: {err}")));
                    return;
                }
                hwnd
            };

            let _ = ready_tx.send(Ok(hwnd.0 as isize));

            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            // 清理线程局部上下文，释放 signal_tx 让工作线程自动退出
            LISTENER_CTX.with(|cell| {
                *cell.borrow_mut() = None;
            });
        });

        let hwnd_raw = match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(raw)) => raw,
            Ok(Err(msg)) => return Err(ClipboardError::Win32(msg)),
            Err(_) => return Err(ClipboardError::Other("等待监听消息窗口就绪超时".to_string())),
        };

        Ok(Self {
            formats,
            last_self_seq,
            suppressed_by_seq,
            suppressed_by_marker,
            event_rx,
            hwnd_raw,
            msg_thread: Some(msg_thread),
            worker_thread: Some(worker_thread),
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
        if let Some(handle) = self.msg_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
    }
}
