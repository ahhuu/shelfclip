//! 双线程事件驱动剪贴板监听器
//!
//! 架构沿用 Phase 0.4 实测结论：
//! 1. 监听线程（HWND_MESSAGE + AddClipboardFormatListener）仅做暂停检查、序号快路径与元数据快照；
//! 2. 独立工作线程执行退避读取、黑名单过滤、图片落盘、数据库入库与前端事件广播，绝不阻塞消息循环。

use crate::clipboard::image_store::{
    decode_dib_to_rgba, decode_png_bytes_checked, persist_rgba_image, DEFAULT_MAX_IMAGE_PIXELS,
};
use crate::clipboard::pause::PauseController;
use crate::clipboard::reader::{
    build_preview_text, file_name_from_path, is_process_blacklisted, pick_source_process,
    read_clipboard_payload, ClipboardFormats, RawClipboardData, RawImageData, ReadOutcome,
    DEFAULT_MAX_TEXT_BYTES, DEFAULT_OPEN_TIMEOUT_MS,
};
use crate::db::models::{
    compute_content_hash, now_epoch_ms, ContentType, NewClipItemInput, NewClipPayloadInput,
    PayloadFormat, RuleRecord, StorageMode,
};
use crate::db::repository::remove_cache_files;
use crate::db::Database;
use crate::error::AppError;
use crate::paths::AppPaths;
use crate::pipeline::classifier::classify_text;
use crate::pipeline::redact::inspect_and_redact;
use crate::pipeline::secret_store::MemorySecretStore;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use zeroize::Zeroizing;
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
    GetMessageW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, PostMessageW,
    PostQuitMessage, RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WM_CLOSE, WM_DESTROY,
    WNDCLASSW,
};

const WM_CLIPBOARDUPDATE: u32 = 0x031D;

/// 推送给前端的脱敏变更事件（不含任何剪贴板正文）
#[derive(Debug, Clone, Serialize)]
pub struct ClipboardUpdatedEvent {
    pub item_id: String,
    pub content_type: ContentType,
    pub deduplicated: bool,
}

/// 监听线程传递给读取工作线程的轻量触发信号
struct ClipboardTrigger {
    owner_process: Option<String>,
    foreground_process: Option<String>,
    foreground_hwnd_raw: isize,
}

struct ListenerContext {
    app_handle: AppHandle,
    pause_controller: Arc<PauseController>,
    last_self_seq: Arc<AtomicU32>,
    signal_tx: mpsc::Sender<ClipboardTrigger>,
}

thread_local! {
    static LISTENER_CTX: std::cell::RefCell<Option<ListenerContext>> =
        const { std::cell::RefCell::new(None) };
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
        Some(file_name_from_path(&full))
    }
}

fn query_window_title(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..copied as usize]))
    }
}

unsafe extern "system" fn clipboard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            let seq = GetClipboardSequenceNumber();
            let now_ms = now_epoch_ms();
            let owner_process = GetClipboardOwner().ok().and_then(query_window_process_name);
            let fg_hwnd = GetForegroundWindow();
            let foreground_process = query_window_process_name(fg_hwnd);

            LISTENER_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow().as_ref() {
                    let (is_paused, auto_resumed) = ctx.pause_controller.is_paused_now(now_ms);
                    if auto_resumed {
                        let status = ctx.pause_controller.status(now_ms);
                        crate::tray::sync_tray_pause_state(&ctx.app_handle, false);
                        let _ = ctx.app_handle.emit("pause-status-changed", status);
                        tracing::info!("暂停定时到期，已自动恢复剪贴板采集");
                    }
                    if is_paused {
                        return;
                    }

                    // 序列号快路径抑制（主力抑制仍由工作线程校验 ShelfClip.Internal 格式完成）
                    let self_seq = ctx.last_self_seq.load(Ordering::SeqCst);
                    if self_seq != 0 && seq == self_seq {
                        return;
                    }

                    let _ = ctx.signal_tx.send(ClipboardTrigger {
                        owner_process,
                        foreground_process,
                        foreground_hwnd_raw: fg_hwnd.0 as isize,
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
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct BuiltClipResult {
    input: NewClipItemInput,
    created_files: Vec<String>,
    /// 若条目为敏感且策略为 memory，此处保存待放入 MemorySecretStore 的原始载荷
    memory_payloads: Option<HashMap<PayloadFormat, Zeroizing<String>>>,
}

/// 将读取到的原始数据通过分类器与敏感脱敏引擎组装为入库记录
fn build_clip_input(
    data: RawClipboardData,
    source_app: Option<String>,
    source_title: Option<String>,
    paths: &AppPaths,
    max_image_pixels: u64,
    redact_rules: &[RuleRecord],
    sensitive_policy: &str,
    created_at: i64,
) -> Result<Option<BuiltClipResult>, AppError> {
    let mut payloads = Vec::new();
    let mut feature_tags = Vec::new();
    let mut created_files = Vec::new();

    if data.text_truncated {
        feature_tags.push("truncated".to_string());
    }
    if data.html.is_some() || data.rtf.is_some() {
        feature_tags.push("rich".to_string());
    }

    // 优先级 1：文件列表（CF_HDROP）
    if !data.files.is_empty() {
        let files_json = serde_json::to_string(&data.files)
            .map_err(|err| AppError::Clipboard(format!("序列化文件列表失败: {err}")))?;
        let hash = compute_content_hash(files_json.as_bytes());
        let first_name = data
            .files
            .first()
            .map(|p| file_name_from_path(p))
            .unwrap_or_default();
        let preview = if data.files.len() == 1 {
            first_name
        } else {
            format!("{first_name} 等 {} 个文件", data.files.len())
        };
        payloads.push(NewClipPayloadInput {
            format: PayloadFormat::Files,
            data_text: None,
            file_path: Some(files_json.clone()),
            thumb_path: None,
            byte_size: Some(files_json.len() as i64),
            width: None,
            height: None,
        });
        return Ok(Some(BuiltClipResult {
            input: NewClipItemInput {
                content_type: ContentType::Files,
                feature_tags,
                preview_text: Some(preview),
                content_hash: hash,
                source_app,
                source_title,
                has_sensitive: false,
                sensitive_tags: Vec::new(),
                storage_mode: StorageMode::Plain,
                created_at,
                payloads,
            },
            created_files,
            memory_payloads: None,
        }));
    }

    // 优先级 2：图片（PNG 优先，其次 DIB）
    if let Some(raw_image) = data.image {
        let (width, height, rgba) = match raw_image {
            RawImageData::Png(bytes) => decode_png_bytes_checked(&bytes, max_image_pixels)?,
            RawImageData::Dib(bytes) => decode_dib_to_rgba(&bytes, max_image_pixels)?,
        };
        let persisted = persist_rgba_image(width, height, rgba, paths)?;
        created_files.push(persisted.file_path.clone());
        created_files.push(persisted.thumb_path.clone());

        payloads.push(NewClipPayloadInput {
            format: PayloadFormat::Image,
            data_text: None,
            file_path: Some(persisted.file_path),
            thumb_path: Some(persisted.thumb_path),
            byte_size: Some(persisted.byte_size),
            width: Some(persisted.width as i64),
            height: Some(persisted.height as i64),
        });
        return Ok(Some(BuiltClipResult {
            input: NewClipItemInput {
                content_type: ContentType::Image,
                feature_tags,
                preview_text: Some(format!("图片 {}×{}", persisted.width, persisted.height)),
                content_hash: persisted.content_hash,
                source_app,
                source_title,
                has_sensitive: false,
                sensitive_tags: Vec::new(),
                storage_mode: StorageMode::Plain,
                created_at,
                payloads,
            },
            created_files,
            memory_payloads: None,
        }));
    }

    // 优先级 3：文本（执行类型识别 + 敏感嗅探与打码）
    let main_text = data.text.unwrap_or_default();
    if main_text.is_empty() && data.html.is_none() && data.rtf.is_none() {
        return Ok(None);
    }

    let hash_seed = if !main_text.is_empty() {
        main_text.as_bytes()
    } else if let Some(ref html) = data.html {
        html.as_bytes()
    } else {
        data.rtf.as_deref().unwrap_or("").as_bytes()
    };
    let content_hash = compute_content_hash(hash_seed);

    let classification = classify_text(&main_text, source_app.as_deref());
    for tag in classification.feature_tags {
        if !feature_tags.contains(&tag) {
            feature_tags.push(tag);
        }
    }

    let redaction = inspect_and_redact(&main_text, redact_rules);
    if redaction.has_sensitive && sensitive_policy == "skip" {
        tracing::info!(
            tags = ?redaction.matched_tags,
            "命中敏感规则且策略为完全不记录，已跳过采集"
        );
        return Ok(None);
    }

    let storage_mode = if redaction.has_sensitive {
        feature_tags.push("sensitive".to_string());
        StorageMode::Memory
    } else {
        StorageMode::Plain
    };

    // 摘要始终使用脱敏后文本，确保敏感原文永不进入 preview_text 或前端
    let preview_text = (!main_text.is_empty()).then(|| {
        if redaction.has_sensitive {
            build_preview_text(&redaction.redacted_text)
        } else {
            build_preview_text(&main_text)
        }
    });

    let mut memory_map = if redaction.has_sensitive {
        Some(HashMap::new())
    } else {
        None
    };

    if !main_text.is_empty() {
        let len = main_text.len() as i64;
        if let Some(ref mut map) = memory_map {
            map.insert(PayloadFormat::Text, Zeroizing::new(main_text));
            payloads.push(NewClipPayloadInput {
                format: PayloadFormat::Text,
                data_text: None,
                file_path: None,
                thumb_path: None,
                byte_size: Some(len),
                width: None,
                height: None,
            });
        } else {
            payloads.push(NewClipPayloadInput {
                format: PayloadFormat::Text,
                data_text: Some(main_text),
                file_path: None,
                thumb_path: None,
                byte_size: Some(len),
                width: None,
                height: None,
            });
        }
    }
    if let Some(html) = data.html {
        let len = html.len() as i64;
        if let Some(ref mut map) = memory_map {
            map.insert(PayloadFormat::Html, Zeroizing::new(html));
            payloads.push(NewClipPayloadInput {
                format: PayloadFormat::Html,
                data_text: None,
                file_path: None,
                thumb_path: None,
                byte_size: Some(len),
                width: None,
                height: None,
            });
        } else {
            payloads.push(NewClipPayloadInput {
                format: PayloadFormat::Html,
                data_text: Some(html),
                file_path: None,
                thumb_path: None,
                byte_size: Some(len),
                width: None,
                height: None,
            });
        }
    }
    if let Some(rtf) = data.rtf {
        let len = rtf.len() as i64;
        if let Some(ref mut map) = memory_map {
            map.insert(PayloadFormat::Rtf, Zeroizing::new(rtf));
            payloads.push(NewClipPayloadInput {
                format: PayloadFormat::Rtf,
                data_text: None,
                file_path: None,
                thumb_path: None,
                byte_size: Some(len),
                width: None,
                height: None,
            });
        } else {
            payloads.push(NewClipPayloadInput {
                format: PayloadFormat::Rtf,
                data_text: Some(rtf),
                file_path: None,
                thumb_path: None,
                byte_size: Some(len),
                width: None,
                height: None,
            });
        }
    }

    Ok(Some(BuiltClipResult {
        input: NewClipItemInput {
            content_type: classification.primary_type,
            feature_tags,
            preview_text,
            content_hash,
            source_app,
            source_title,
            has_sensitive: redaction.has_sensitive,
            sensitive_tags: redaction.matched_tags,
            storage_mode,
            created_at,
            payloads,
        },
        created_files,
        memory_payloads: memory_map,
    }))
}

/// 计算监听器异常重启指数退避等待毫秒数（上限 10 秒）
pub fn compute_restart_backoff_ms(consecutive_failures: u32) -> u64 {
    match consecutive_failures {
        0 | 1 => 500,
        2 => 1000,
        3 => 2000,
        4 => 4000,
        5 => 8000,
        _ => 10_000,
    }
}

/// 在 Panic 隔离边界内执行单次剪贴板事件处理（防止异常载荷拖垮工作线程）
fn run_event_isolated<F>(f: F) -> bool
where
    F: FnOnce(),
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(_) => {
            tracing::error!("剪贴板工作线程处理单条事件时发生 Panic，已隔离并继续运行");
            false
        }
    }
}

/// RAII 守卫：确保消息线程无论正常或异常退出都能释放 signal_tx，避免工作线程悬挂
struct ListenerCtxDropGuard;

impl Drop for ListenerCtxDropGuard {
    fn drop(&mut self) {
        LISTENER_CTX.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

/// 启动一对剪贴板监听消息线程 + 退避读取工作线程
fn spawn_listener_pair(
    app_handle: AppHandle,
    db: Arc<Database>,
    paths: AppPaths,
    pause_controller: Arc<PauseController>,
    memory_secrets: Arc<MemorySecretStore>,
    last_self_seq: Arc<AtomicU32>,
) -> Result<(isize, JoinHandle<()>, JoinHandle<()>), AppError> {
    let formats = ClipboardFormats::register()?;
    let (signal_tx, signal_rx) = mpsc::channel::<ClipboardTrigger>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize, String>>(1);

    let worker_app = app_handle.clone();
    let worker_db = Arc::clone(&db);
    let worker_paths = paths.clone();
    let worker_secrets = Arc::clone(&memory_secrets);
    let worker_thread = std::thread::Builder::new()
        .name("shelfclip-clipboard-worker".to_string())
        .spawn(move || {
            while let Ok(trigger) = signal_rx.recv() {
                let _ = run_event_isolated(|| {
                    let blacklist = worker_db
                        .list_enabled_blacklist_processes()
                        .unwrap_or_default();
                    if is_process_blacklisted(
                        trigger.owner_process.as_deref(),
                        trigger.foreground_process.as_deref(),
                        &blacklist,
                    ) {
                        tracing::info!(
                            owner = ?trigger.owner_process,
                            foreground = ?trigger.foreground_process,
                            "命中进程黑名单，跳过剪贴板采集"
                        );
                        return;
                    }

                    let max_text_bytes =
                        worker_db.get_usize_setting("max_text_bytes", DEFAULT_MAX_TEXT_BYTES);
                    let max_image_pixels = worker_db
                        .get_usize_setting("max_image_pixels", DEFAULT_MAX_IMAGE_PIXELS as usize)
                        as u64;
                    let record_title = worker_db.get_bool_setting("record_window_title", false);
                    let sensitive_policy =
                        worker_db.get_string_setting("sensitive_storage_policy", "memory");
                    let redact_rules = worker_db
                        .list_enabled_redact_rules()
                        .unwrap_or_default();

                    let outcome = match read_clipboard_payload(
                        &formats,
                        DEFAULT_OPEN_TIMEOUT_MS,
                        max_text_bytes,
                    ) {
                        Ok(res) => res,
                        Err(err) => {
                            tracing::warn!(error = %err, "读取剪贴板失败，已跳过本次事件");
                            return;
                        }
                    };

                    let data = match outcome {
                        ReadOutcome::SuppressedInternal => return,
                        ReadOutcome::SkippedExcluded(reason) => {
                            tracing::info!(reason, "命中系统排除标记，跳过剪贴板采集");
                            return;
                        }
                        ReadOutcome::Empty => return,
                        ReadOutcome::Data(raw) => raw,
                    };

                    let source_app = pick_source_process(
                        trigger.owner_process.as_deref(),
                        trigger.foreground_process.as_deref(),
                    );
                    let source_title = if record_title && trigger.foreground_hwnd_raw != 0 {
                        query_window_title(HWND(
                            trigger.foreground_hwnd_raw as *mut core::ffi::c_void,
                        ))
                    } else {
                        None
                    };

                    let created_at = now_epoch_ms();
                    let built = match build_clip_input(
                        data,
                        source_app.clone(),
                        source_title,
                        &worker_paths,
                        max_image_pixels,
                        &redact_rules,
                        &sensitive_policy,
                        created_at,
                    ) {
                        Ok(Some(res)) => res,
                        Ok(None) => return,
                        Err(err) => {
                            tracing::warn!(error = %err, "构造剪贴板条目失败，已跳过");
                            return;
                        }
                    };

                    let content_type = built.input.content_type;
                    let has_sensitive = built.input.has_sensitive;
                    let created_files = built.created_files;
                    let memory_payloads = built.memory_payloads;
                    match worker_db.insert_or_bump_clip(built.input) {
                        Ok(insert_res) => {
                            // 图片去重命中时，立刻清理本次临时落盘的重复文件
                            if insert_res.deduplicated && !created_files.is_empty() {
                                remove_cache_files(&created_files);
                            }
                            // 淘汰的队列条目同步从内存敏感库移除并清零
                            if !insert_res.evicted_ids.is_empty() {
                                worker_secrets.remove_ids(&insert_res.evicted_ids);
                            }
                            // 仅在未转存为 DPAPI（即仍为 Memory 模式）时写入内存敏感库
                            if let Some(secret_map) = memory_payloads {
                                let should_store = worker_db
                                    .get_item_storage_mode(&insert_res.item_id)
                                    .map(|(mode, _, _)| mode == StorageMode::Memory)
                                    .unwrap_or(false);
                                if should_store {
                                    worker_secrets
                                        .put_item_payloads(&insert_res.item_id, secret_map);
                                }
                            }
                            tracing::info!(
                                item_id = %insert_res.item_id,
                                content_type = ?content_type,
                                sensitive = has_sensitive,
                                source_app = ?source_app,
                                deduplicated = insert_res.deduplicated,
                                "剪贴板记录已处理"
                            );
                            let _ = worker_app.emit(
                                "clipboard-updated",
                                ClipboardUpdatedEvent {
                                    item_id: insert_res.item_id,
                                    content_type,
                                    deduplicated: insert_res.deduplicated,
                                },
                            );
                        }
                        Err(err) => {
                            remove_cache_files(&created_files);
                            tracing::error!(error = %err, "剪贴板记录入库失败");
                        }
                    }
                });
            }
        })
        .map_err(|err| AppError::Clipboard(format!("启动读取工作线程失败: {err}")))?;

    let msg_thread = std::thread::Builder::new()
        .name("shelfclip-clipboard-msg".to_string())
        .spawn(move || {
            LISTENER_CTX.with(|cell| {
                *cell.borrow_mut() = Some(ListenerContext {
                    app_handle,
                    pause_controller,
                    last_self_seq,
                    signal_tx,
                });
            });
            let _ctx_guard = ListenerCtxDropGuard;

            let hwnd = unsafe {
                let hinst = match GetModuleHandleW(None) {
                    Ok(m) => HINSTANCE(m.0),
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("GetModuleHandleW 失败: {err}")));
                        return;
                    }
                };
                let class_name = w!("ShelfClipClipboardListenerClass");
                let wnd_class = WNDCLASSW {
                    lpfnWndProc: Some(clipboard_wnd_proc),
                    hInstance: hinst,
                    lpszClassName: class_name,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wnd_class);

                let hwnd = match CreateWindowExW(
                    Default::default(),
                    class_name,
                    w!("ShelfClipClipboardListener"),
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
        })
        .map_err(|err| AppError::Clipboard(format!("启动监听消息线程失败: {err}")))?;

    let hwnd_raw = match ready_rx.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(raw)) => raw,
        Ok(Err(msg)) => return Err(AppError::Clipboard(msg)),
        Err(_) => {
            return Err(AppError::Clipboard(
                "等待剪贴板监听消息窗口就绪超时".to_string(),
            ));
        }
    };

    Ok((hwnd_raw, msg_thread, worker_thread))
}

/// 剪贴板监听服务句柄（内置守护线程，异常退出时指数退避自动重启）
pub struct ClipboardListener {
    shutdown: Arc<AtomicBool>,
    active_hwnd: Arc<AtomicIsize>,
    supervisor_thread: Option<JoinHandle<()>>,
}

impl ClipboardListener {
    /// 启动受守护的双线程剪贴板监听
    pub fn start(
        app_handle: AppHandle,
        db: Arc<Database>,
        paths: AppPaths,
        pause_controller: Arc<PauseController>,
        memory_secrets: Arc<MemorySecretStore>,
        last_self_seq: Arc<AtomicU32>,
    ) -> Result<Self, AppError> {
        let (initial_hwnd, initial_msg, initial_worker) = spawn_listener_pair(
            app_handle.clone(),
            Arc::clone(&db),
            paths.clone(),
            Arc::clone(&pause_controller),
            Arc::clone(&memory_secrets),
            Arc::clone(&last_self_seq),
        )?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let active_hwnd = Arc::new(AtomicIsize::new(initial_hwnd));
        let sup_shutdown = Arc::clone(&shutdown);
        let sup_hwnd = Arc::clone(&active_hwnd);

        let supervisor_thread = std::thread::Builder::new()
            .name("shelfclip-clipboard-supervisor".to_string())
            .spawn(move || {
                let mut current_msg = initial_msg;
                let mut current_worker = initial_worker;
                let mut consecutive_failures = 0u32;

                loop {
                    let run_started = Instant::now();
                    let _ = current_msg.join();
                    let _ = current_worker.join();
                    sup_hwnd.store(0, Ordering::SeqCst);

                    if sup_shutdown.load(Ordering::SeqCst) {
                        break;
                    }

                    // 稳定运行超过 60 秒视为一次新故障，重置退避计数
                    if run_started.elapsed() >= Duration::from_secs(60) {
                        consecutive_failures = 0;
                    }
                    consecutive_failures += 1;
                    if consecutive_failures > 10 {
                        tracing::error!("剪贴板监听连续异常超过 10 次，已停止自动重启");
                        crate::tray::flash_tray_notice(
                            &app_handle,
                            "ShelfClip：剪贴板监听连续异常，已停止自动重启",
                            Duration::from_secs(4),
                        );
                        break;
                    }

                    let backoff_ms = compute_restart_backoff_ms(consecutive_failures);
                    tracing::warn!(
                        attempt = consecutive_failures,
                        backoff_ms,
                        "剪贴板监听线程异常退出，准备自动重启"
                    );

                    // 可中断退避睡眠，确保退出时不被阻塞
                    let mut waited = 0u64;
                    while waited < backoff_ms {
                        if sup_shutdown.load(Ordering::SeqCst) {
                            return;
                        }
                        let step = (backoff_ms - waited).min(100);
                        std::thread::sleep(Duration::from_millis(step));
                        waited += step;
                    }

                    match spawn_listener_pair(
                        app_handle.clone(),
                        Arc::clone(&db),
                        paths.clone(),
                        Arc::clone(&pause_controller),
                        Arc::clone(&memory_secrets),
                        Arc::clone(&last_self_seq),
                    ) {
                        Ok((new_hwnd, new_msg, new_worker)) => {
                            sup_hwnd.store(new_hwnd, Ordering::SeqCst);
                            current_msg = new_msg;
                            current_worker = new_worker;
                            tracing::info!(attempt = consecutive_failures, "剪贴板监听已自动恢复");
                            crate::tray::flash_tray_notice(
                                &app_handle,
                                "ShelfClip：剪贴板监听异常已自动恢复",
                                Duration::from_secs(2),
                            );
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "剪贴板监听自动重启失败，将在下次退避重试");
                            let (dummy_hwnd, dummy_msg, dummy_worker) = (
                                0isize,
                                std::thread::spawn(|| {}),
                                std::thread::spawn(|| {}),
                            );
                            sup_hwnd.store(dummy_hwnd, Ordering::SeqCst);
                            current_msg = dummy_msg;
                            current_worker = dummy_worker;
                        }
                    }
                }
            })
            .map_err(|err| AppError::Clipboard(format!("启动监听守护线程失败: {err}")))?;

        tracing::info!("剪贴板双线程监听器已启动");
        Ok(Self {
            shutdown,
            active_hwnd,
            supervisor_thread: Some(supervisor_thread),
        })
    }

    /// 优雅停止守护线程及底层监听线程（幂等，仅首次真正停机时记录日志）
    pub fn stop(&mut self) {
        let was_active = self.supervisor_thread.is_some();
        self.shutdown.store(true, Ordering::SeqCst);
        let hwnd_raw = self.active_hwnd.swap(0, Ordering::SeqCst);
        if hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut core::ffi::c_void),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Some(handle) = self.supervisor_thread.take() {
            let _ = handle.join();
        }
        if was_active {
            tracing::info!("剪贴板双线程监听器已优雅停止");
        }
    }
}

impl Drop for ClipboardListener {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_restart_backoff_exponential_and_capped() {
        assert_eq!(compute_restart_backoff_ms(1), 500);
        assert_eq!(compute_restart_backoff_ms(2), 1000);
        assert_eq!(compute_restart_backoff_ms(3), 2000);
        assert_eq!(compute_restart_backoff_ms(4), 4000);
        assert_eq!(compute_restart_backoff_ms(5), 8000);
        assert_eq!(compute_restart_backoff_ms(6), 10_000);
        assert_eq!(compute_restart_backoff_ms(99), 10_000);
    }

    #[test]
    fn test_panic_catch_isolates_malformed_event() {
        let ok = run_event_isolated(|| {
            panic!("模拟异常载荷触发 panic");
        });
        assert!(!ok);
        let next_ok = run_event_isolated(|| {});
        assert!(next_ok);
    }
}
