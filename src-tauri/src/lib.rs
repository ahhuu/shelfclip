//! ShelfClip 后端装配入口（Phase 2.1：全局热键、系统托盘、定位吸附、失焦隐藏与低内存）

mod clipboard;
mod commands;
mod db;
mod error;
mod hotkey;
mod logging;
mod mcp;
mod paths;
mod pipeline;
mod platform;
mod state;
mod tray;
mod undo;

use crate::clipboard::listener::ClipboardListener;
use crate::clipboard::pause::PauseController;
use crate::db::models::now_epoch_ms;
use crate::db::Database;
use crate::paths::AppPaths;
use crate::pipeline::secret_store::MemorySecretStore;
use crate::commands::settings::read_glass_visual_config;
use crate::platform::os_compat::{apply_window_backdrop, detect_os_compat};
use crate::platform::window::{
    hide_main_panel, save_window_bounds, set_webview_low_memory, show_main_panel,
    snap_window_if_near_edge,
};
use crate::state::AppState;
use crate::undo::UndoManager;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{Manager, RunEvent, WindowEvent};
use tauri_plugin_global_shortcut::ShortcutState;

/// 原子写入性能回归探针 JSON 文件（避免 Windows GUI 子系统无 stdout）
fn write_perf_probe_json(output_path: &PathBuf, payload: &serde_json::Value) {
    let Ok(bytes) = serde_json::to_vec_pretty(payload) else {
        return;
    };
    let tmp_path = output_path.with_extension("json.tmp");
    if std::fs::write(&tmp_path, &bytes).is_ok() {
        if std::fs::rename(&tmp_path, output_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            let _ = std::fs::write(output_path, &bytes);
        }
    } else {
        let _ = std::fs::write(output_path, &bytes);
    }
}

/// 解析 --perf-out <path> 参数，未指定时回退到临时目录
fn parse_perf_out_path(args: &[String]) -> PathBuf {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--perf-out" {
            if let Some(val) = iter.next() {
                if !val.trim().is_empty() {
                    return PathBuf::from(val);
                }
            }
        } else if let Some(val) = arg.strip_prefix("--perf-out=") {
            if !val.trim().is_empty() {
                return PathBuf::from(val);
            }
        }
    }
    std::env::temp_dir().join("shelfclip_perf_probe.json")
}

/// 解析 --mcp-db <path> 参数（供测试或自定义 DB 路径使用）
fn parse_mcp_db_path(args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--mcp-db" {
            if let Some(val) = iter.next() {
                if !val.trim().is_empty() {
                    return Some(PathBuf::from(val));
                }
            }
        } else if let Some(val) = arg.strip_prefix("--mcp-db=") {
            if !val.trim().is_empty() {
                return Some(PathBuf::from(val));
            }
        }
    }
    None
}

/// 启动 ShelfClip 主程序
pub fn run() {
    let process_start = Instant::now();
    let cli_args: Vec<String> = std::env::args().collect();

    // --mcp-stdio 模式：在初始化 Tauri GUI / WebView2 / 单实例锁之前截获，纯 stdio 通信
    if cli_args.iter().any(|arg| arg == "--mcp-stdio") {
        let db_path = match parse_mcp_db_path(&cli_args) {
            Some(custom) => custom,
            None => match AppPaths::resolve_default() {
                Ok(paths) => paths.db_path,
                Err(err) => {
                    eprintln!("ShelfClip MCP 解析数据目录失败: {err}");
                    return;
                }
            },
        };
        let (db, _) = match Database::open_with_recovery(&db_path) {
            Ok(opened) => opened,
            Err(err) => {
                eprintln!("ShelfClip MCP 打开数据库失败: {err}");
                return;
            }
        };
        // 注意：MCP 子进程严禁执行 run_startup_cleanup，防止误删桌面主进程中的内存敏感元数据
        if let Err(err) = mcp::run_stdio_loop(db) {
            eprintln!("ShelfClip MCP stdio 运行异常: {err}");
        }
        return;
    }

    let smoke_exit = cli_args.iter().any(|arg| arg == "--smoke-exit");
    let smoke_detail = cli_args.iter().any(|arg| arg == "--smoke-detail");
    let perf_probe = cli_args.iter().any(|arg| arg == "--perf-probe");
    let perf_out_path = perf_probe.then(|| parse_perf_out_path(&cli_args));

    // 单实例插件必须首位注册，确保重复启动立刻转发给现有实例并退出
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tracing::info!("检测到二次启动，已唤起现有实例");
            show_main_panel(app);
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        hotkey::handle_hotkey_triggered(app, shortcut.id());
                    }
                })
                .build(),
        )
        .on_window_event(|window, event| {
            // 若区域截图覆盖层被 Alt+F4 或系统销毁，确保释放防重入状态并清理临时冻结帧
            if window.label() == crate::platform::region_overlay::REGION_CAPTURE_WINDOW_LABEL {
                if matches!(event, WindowEvent::Destroyed) {
                    crate::platform::region_overlay::cleanup_region_session(None);
                }
                return;
            }
            if window.label() != "main" {
                return;
            }
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    // 关闭窗口不退出进程，转为隐藏到系统托盘
                    api.prevent_close();
                    hide_main_panel(window.app_handle());
                }
                WindowEvent::Focused(false) => {
                    if let Some(state) = window.app_handle().try_state::<AppState>() {
                        if state.auto_hide_suspended.load(Ordering::SeqCst)
                            || state.is_pasting.load(Ordering::SeqCst)
                        {
                            return;
                        }
                        let recently_shown = state
                            .last_shown_at
                            .lock()
                            .ok()
                            .and_then(|opt| *opt)
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(150));
                        if !recently_shown && window.is_visible().unwrap_or(false) {
                            hide_main_panel(window.app_handle());
                        }
                    }
                }
                WindowEvent::Moved(_) => {
                    if let Some(state) = window.app_handle().try_state::<AppState>() {
                        if let Some(ww) = window.app_handle().get_webview_window("main") {
                            snap_window_if_near_edge(&ww, &state);
                            save_window_bounds(&ww, &state);
                        }
                    }
                }
                WindowEvent::Resized(_) => {
                    if let Some(state) = window.app_handle().try_state::<AppState>() {
                        if let Some(ww) = window.app_handle().get_webview_window("main") {
                            save_window_bounds(&ww, &state);
                        }
                    }
                }
                _ => {}
            }
        })
        .setup(move |app| {
            let paths = AppPaths::resolve_default()?;
            paths.ensure_all_dirs()?;

            let log_guard = match logging::init_logging(&paths.logs_dir) {
                Ok(guard) => Some(guard),
                Err(err) => {
                    eprintln!("日志初始化失败: {err}");
                    None
                }
            };
            logging::install_panic_hook();

            let (db_raw, recovered_backup) = Database::open_with_recovery(&paths.db_path)?;
            let db = Arc::new(db_raw);
            let cleanup = db.run_startup_cleanup(&paths, now_epoch_ms())?;

            // 按设置决定重启后的初始暂停状态（默认重启恢复为监听）
            let restore_on_restart = db.get_bool_setting("pause_restore_on_restart", true);
            let initial_paused = if restore_on_restart {
                false
            } else {
                db.get_bool_setting("capture_paused", false)
            };
            let pause_controller = Arc::new(PauseController::new(initial_paused));
            let memory_secrets = Arc::new(MemorySecretStore::new());
            let undo_manager = Arc::new(UndoManager::new());
            let last_self_seq = Arc::new(AtomicU32::new(0));

            let clipboard_listener = match ClipboardListener::start(
                app.handle().clone(),
                Arc::clone(&db),
                paths.clone(),
                Arc::clone(&pause_controller),
                Arc::clone(&memory_secrets),
                Arc::clone(&last_self_seq),
            ) {
                Ok(listener) => Some(listener),
                Err(err) => {
                    tracing::error!(error = %err, "剪贴板监听器启动失败");
                    None
                }
            };

            let os_compat = detect_os_compat();
            if let Some(window) = app.get_webview_window("main") {
                let visual = read_glass_visual_config(&db);
                apply_window_backdrop(&window, &os_compat, &visual);
                // 默认启动驻留托盘并立即进入 WebView2 低内存目标
                set_webview_low_memory(&window, true);
            }

            let state = AppState::new(
                paths,
                os_compat.clone(),
                db,
                pause_controller,
                memory_secrets,
                undo_manager,
                last_self_seq,
                false,
                clipboard_listener,
                log_guard,
            );
            app.manage(state);

            let mut ok_hotkeys = 0usize;
            if let Some(managed_state) = app.try_state::<AppState>() {
                let hotkey_statuses = hotkey::register_all_hotkeys(app.handle(), &managed_state);
                ok_hotkeys = hotkey_statuses.iter().filter(|h| h.registered).count();
                tracing::info!(ok_hotkeys, "全局热键初始化完成");

                match tray::setup_tray(app.handle(), initial_paused, false) {
                    Ok(handles) => {
                        if let Ok(mut guard) = managed_state.tray_handles.lock() {
                            *guard = Some(handles);
                        }
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "系统托盘初始化失败");
                    }
                }

                if let Some(ref backup_path) = recovered_backup {
                    tracing::warn!(backup = %backup_path, "数据库损坏已自动备份并重建");
                    tray::flash_tray_notice(
                        app.handle(),
                        "ShelfClip：检测到数据库损坏，已自动备份并重建",
                        Duration::from_secs(4),
                    );
                }
            }

            let startup_ready_ms = process_start.elapsed().as_millis() as u64;

            tracing::info!(
                version = env!("CARGO_PKG_VERSION"),
                build = os_compat.build_number,
                is_win11 = os_compat.is_windows_11,
                transparency = os_compat.transparency_enabled,
                backdrop = ?os_compat.backdrop_mode,
                cleanup_memory = cleanup.removed_memory_items,
                cleanup_expired_pins = cleanup.demoted_expired_pins,
                cleanup_evicted = cleanup.evicted_queue_items,
                cleanup_expired_images = cleanup.removed_expired_images,
                cleanup_orphans = cleanup.removed_orphan_files,
                initial_paused,
                startup_ready_ms,
                "ShelfClip 启动初始化完成"
            );

            if let Some(out_path) = perf_out_path.clone() {
                tracing::info!(output = %out_path.display(), "检测到 --perf-probe，启动性能回归探针");
                let handle = app.handle().clone();
                let os_build = os_compat.build_number;
                let is_win11 = os_compat.is_windows_11;
                let backdrop_label = format!("{:?}", os_compat.backdrop_mode);
                std::thread::spawn(move || {
                    let pid = std::process::id();
                    // 阶段 1：托盘就绪且主面板隐藏（WebView2 LOW 内存模式）
                    let stage1 = serde_json::json!({
                        "stage": "hidden_ready",
                        "pid": pid,
                        "version": env!("CARGO_PKG_VERSION"),
                        "os_build": os_build,
                        "is_windows_11": is_win11,
                        "backdrop": backdrop_label,
                        "ok_hotkeys": ok_hotkeys,
                        "startup_ready_ms": startup_ready_ms,
                    });
                    write_perf_probe_json(&out_path, &stage1);
                    std::thread::sleep(Duration::from_millis(2200));

                    // 阶段 2：在主线程呼出主面板并记录首次显示耗时
                    let show_start = Instant::now();
                    let (tx1, rx1) = std::sync::mpsc::sync_channel::<()>(1);
                    let handle_show1 = handle.clone();
                    let _ = handle.run_on_main_thread(move || {
                        show_main_panel(&handle_show1);
                        let _ = tx1.send(());
                    });
                    let _ = rx1.recv_timeout(Duration::from_secs(5));
                    let first_show_ms = show_start.elapsed().as_millis() as u64;

                    let stage2 = serde_json::json!({
                        "stage": "panel_visible",
                        "pid": pid,
                        "version": env!("CARGO_PKG_VERSION"),
                        "os_build": os_build,
                        "is_windows_11": is_win11,
                        "backdrop": backdrop_label,
                        "ok_hotkeys": ok_hotkeys,
                        "startup_ready_ms": startup_ready_ms,
                        "first_show_ms": first_show_ms,
                    });
                    write_perf_probe_json(&out_path, &stage2);
                    std::thread::sleep(Duration::from_millis(2200));

                    // 阶段 3：隐藏后再次呼出测热呼出耗时，最后回到隐藏态供回归脚本采样
                    let (tx_h1, rx_h1) = std::sync::mpsc::sync_channel::<()>(1);
                    let handle_h1 = handle.clone();
                    let _ = handle.run_on_main_thread(move || {
                        hide_main_panel(&handle_h1);
                        let _ = tx_h1.send(());
                    });
                    let _ = rx_h1.recv_timeout(Duration::from_secs(5));
                    std::thread::sleep(Duration::from_millis(1000));

                    let warm_start = Instant::now();
                    let (tx2, rx2) = std::sync::mpsc::sync_channel::<()>(1);
                    let handle_show2 = handle.clone();
                    let _ = handle.run_on_main_thread(move || {
                        show_main_panel(&handle_show2);
                        let _ = tx2.send(());
                    });
                    let _ = rx2.recv_timeout(Duration::from_secs(5));
                    let warm_show_ms = warm_start.elapsed().as_millis() as u64;

                    let (tx_h2, rx_h2) = std::sync::mpsc::sync_channel::<()>(1);
                    let handle_h2 = handle.clone();
                    let _ = handle.run_on_main_thread(move || {
                        hide_main_panel(&handle_h2);
                        let _ = tx_h2.send(());
                    });
                    let _ = rx_h2.recv_timeout(Duration::from_secs(5));
                    std::thread::sleep(Duration::from_millis(1500));

                    let stage3 = serde_json::json!({
                        "stage": "completed",
                        "pid": pid,
                        "version": env!("CARGO_PKG_VERSION"),
                        "os_build": os_build,
                        "is_windows_11": is_win11,
                        "backdrop": backdrop_label,
                        "ok_hotkeys": ok_hotkeys,
                        "startup_ready_ms": startup_ready_ms,
                        "first_show_ms": first_show_ms,
                        "warm_show_ms": warm_show_ms,
                    });
                    write_perf_probe_json(&out_path, &stage3);
                    std::thread::sleep(Duration::from_millis(600));

                    if let Some(state) = handle.try_state::<AppState>() {
                        let _ = crate::platform::pin_image::close_all_pin_windows();
                        state.undo_manager.finalize_now();
                        state.stop_clipboard_listener();
                    }
                    handle.exit(0);
                });
            } else if smoke_detail {
                tracing::info!("检测到 --smoke-detail，执行独立详情窗口防死锁冒烟测试");
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(250));
                    let first_item_id = handle
                        .try_state::<AppState>()
                        .and_then(|s| s.db.list_items(None, None).ok())
                        .and_then(|list| list.into_iter().next().map(|it| it.id));

                    let open_ok = if let Some(ref id) = first_item_id {
                        commands::clips::open_clip_detail_window_blocking(&handle, id).is_ok()
                    } else {
                        // 库为空时仍走完整 WebviewWindowBuilder 创建链路验证无死锁
                        let build_res = tauri::WebviewWindowBuilder::new(
                            &handle,
                            "detail-preview",
                            tauri::WebviewUrl::App("index.html?window=detail&itemId=".into()),
                        )
                        .title("ShelfClip — 详情预览")
                        .inner_size(520.0, 360.0)
                        .decorations(false)
                        .transparent(true)
                        .visible(false)
                        .build();
                        if let Ok(win) = build_res {
                            if let Some(st) = handle.try_state::<AppState>() {
                                let visual = commands::settings::read_glass_visual_config(&st.db);
                                apply_window_backdrop(&win, &st.os_compat, &visual);
                            }
                            let _ = win.show();
                            true
                        } else {
                            false
                        }
                    };

                    std::thread::sleep(Duration::from_millis(800));
                    if let Some(detail_win) = handle.get_webview_window("detail-preview") {
                        let _ = detail_win.close();
                    }
                    std::thread::sleep(Duration::from_millis(200));
                    if let Some(state) = handle.try_state::<AppState>() {
                        let _ = crate::platform::pin_image::close_all_pin_windows();
                        state.undo_manager.finalize_now();
                        state.stop_clipboard_listener();
                    }
                    handle.exit(if open_ok { 0 } else { 2 });
                });
            } else if smoke_exit {
                tracing::info!("检测到 --smoke-exit，执行冒烟退出");
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(250));
                    if let Some(state) = handle.try_state::<AppState>() {
                        let _ = crate::platform::pin_image::close_all_pin_windows();
                        state.undo_manager.finalize_now();
                        state.stop_clipboard_listener();
                    }
                    handle.exit(0);
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::system::get_app_bootstrap_info,
            commands::system::show_main_panel,
            commands::system::hide_main_panel,
            commands::system::set_auto_hide_suspended,
            commands::system::get_last_target_window,
            commands::system::set_queue_mode_enabled,
            commands::system::set_queue_order,
            commands::clips::list_clip_items,
            commands::clips::get_clip_item_detail,
            commands::clips::open_clip_detail_window,
            commands::clips::delete_clip_items,
            commands::clips::clear_queue_items,
            commands::clips::undo_last_delete,
            commands::clips::set_clip_item_pinned,
            commands::clips::reorder_clip_item,
            commands::clips::copy_clip_item,
            commands::clips::paste_clip_item,
            commands::clips::reset_queue_consumed,
            commands::clips::trigger_queue_paste,
            commands::transform::transform_clip_items,
            commands::transform::save_clips_as_file,
            commands::settings::get_app_settings,
            commands::settings::update_app_settings,
            commands::settings::update_hotkey,
            commands::settings::reset_hotkeys,
            commands::settings::list_rules,
            commands::settings::set_rule_enabled,
            commands::settings::save_custom_rule,
            commands::settings::delete_custom_rule,
            commands::settings::open_data_dir,
            commands::settings::clear_all_data,
            commands::settings::run_cache_cleanup,
            commands::settings::get_autostart_enabled,
            commands::settings::set_autostart_enabled,
            commands::settings::inspect_pin_export_summary,
            commands::settings::export_pin_items,
            commands::settings::import_pin_items,
            commands::capture::capture_foreground_window,
            commands::capture::capture_current_monitor,
            commands::capture::capture_region,
            commands::capture::get_region_capture_session,
            commands::capture::commit_region_capture,
            commands::capture::cancel_region_capture,
            commands::capture::save_edited_image,
            commands::capture::pin_image_overlay,
            commands::capture::close_all_pin_overlays,
            commands::capture::ocr_image_item,
            commands::capture::ocr_image_layout,
            commands::capture::list_ocr_languages,
            commands::capture::open_language_settings,
            commands::mcp::get_mcp_status,
            commands::mcp::set_mcp_enabled,
            commands::mcp::list_mcp_access_logs,
            commands::mcp::clear_mcp_access_logs,
            commands::clips::get_capture_pause_status,
            commands::clips::set_capture_paused,
        ]);

    let app = match builder.build(tauri::generate_context!()) {
        Ok(instance) => instance,
        Err(err) => {
            tracing::error!(error = %err, "ShelfClip 构建应用实例失败");
            eprintln!("ShelfClip 启动失败: {err}");
            return;
        }
    };

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::Exit) {
            if let Some(region_win) =
                app_handle.get_webview_window(crate::platform::region_overlay::REGION_CAPTURE_WINDOW_LABEL)
            {
                let _ = region_win.close();
            }
            crate::platform::region_overlay::cleanup_region_session(None);
            if let Some(detail_win) = app_handle.get_webview_window("detail-preview") {
                let _ = detail_win.close();
            }
            if let Some(state) = app_handle.try_state::<AppState>() {
                let _ = crate::platform::pin_image::close_all_pin_windows();
                state.undo_manager.finalize_now();
                state.stop_clipboard_listener();
            }
        }
    });
}
