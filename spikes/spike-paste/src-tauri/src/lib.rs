//! ShelfClip Phase 0 子任务 0.2：热键呼出 → 焦点归还 → 模拟粘贴验证

mod clipboard_io;
mod error;
mod paste_engine;
mod target_harness;
mod win_target;

use crate::error::SpikeError;
use crate::paste_engine::{
    hide_window_win32, perform_paste_sequence, set_window_no_activate_style,
    show_window_no_activate, PasteConfig, PasteExecutionResult, PasteMode, PasteShortcut,
};
use crate::target_harness::{clear_edit_text, read_edit_text, TARGET_WINDOW_TITLE};
use crate::win_target::{
    capture_foreground_target, inspect_window_target, probe_uipi_on_protected_process,
    TargetWindowInfo, UipiProbeReport,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetForegroundWindow, PostMessageW, SetForegroundWindow, WM_CLOSE,
};

pub fn run_target_harness() {
    target_harness::run_target_window();
}

/// 面板状态快照（传给前端展示）
#[derive(Debug, Clone, Serialize)]
pub struct SpikeStateSnapshot {
    pub hotkey_label: String,
    pub hotkey_registered: bool,
    pub hotkey_message: String,
    pub config: PasteConfig,
    pub current_target: Option<TargetWindowInfo>,
    pub uipi_probe: UipiProbeReport,
}

/// 自动化跨进程测试单轮结果
#[derive(Debug, Clone, Serialize)]
pub struct BenchRoundResult {
    pub round: usize,
    pub token: String,
    pub matched: bool,
    pub focus_kept_on_show: bool,
    pub exec: PasteExecutionResult,
}

/// 一组测试的汇总统计
#[derive(Debug, Clone, Serialize)]
pub struct BenchSuiteSummary {
    pub suite_name: String,
    pub mode: PasteMode,
    pub pre_paste_delay_ms: u64,
    pub rounds: usize,
    pub successes: usize,
    pub success_rate_pct: f64,
    pub avg_focus_restore_ms: f64,
    pub avg_total_elapsed_ms: f64,
    pub show_stole_focus_count: usize,
    pub details: Vec<BenchRoundResult>,
}

/// 完整 0.2 基准报告
#[derive(Debug, Clone, Serialize)]
pub struct AutoBenchReport {
    pub hotkey_label: String,
    pub hotkey_registered: bool,
    pub hotkey_message: String,
    pub uipi_probe: UipiProbeReport,
    pub mode1_activated_50ms: BenchSuiteSummary,
    pub mode2_no_activate_50ms: BenchSuiteSummary,
    pub delay_sweep_mode1: Vec<BenchSuiteSummary>,
}

/// 共享运行时状态
pub struct AppState {
    pub hotkey_label: String,
    pub hotkey_registered: Mutex<bool>,
    pub hotkey_message: Mutex<String>,
    pub config: Mutex<PasteConfig>,
    pub current_target: Mutex<Option<TargetWindowInfo>>,
    pub logs: Mutex<Vec<PasteExecutionResult>>,
}

impl AppState {
    fn new() -> Self {
        Self {
            hotkey_label: "Alt+Shift+V".to_string(),
            hotkey_registered: Mutex::new(false),
            hotkey_message: Mutex::new("尚未注册".to_string()),
            config: Mutex::new(PasteConfig::default()),
            current_target: Mutex::new(None),
            logs: Mutex::new(Vec::new()),
        }
    }
}

/// 提取 Tauri WebviewWindow 的原生 Win32 HWND
fn get_tauri_window_hwnd(window: &WebviewWindow) -> Result<HWND, SpikeError> {
    window
        .hwnd()
        .map(|h| HWND(h.0))
        .map_err(|err| SpikeError::Win32(format!("获取 Tauri HWND 失败: {err}")))
}

/// 按当前模式呼出面板，并记录目标窗口信息
fn open_panel_for_target(app: &AppHandle, state: &Arc<AppState>) {
    let self_pid = std::process::id();
    let captured = capture_foreground_target().filter(|info| info.pid != self_pid);
    if let Ok(mut guard) = state.current_target.lock() {
        *guard = captured.clone();
    }

    let mode = state
        .config
        .lock()
        .map(|cfg| cfg.mode)
        .unwrap_or(PasteMode::Activated);

    if let Some(window) = app.get_webview_window("main") {
        if let Ok(our_hwnd) = get_tauri_window_hwnd(&window) {
            match mode {
                PasteMode::Activated => {
                    set_window_no_activate_style(our_hwnd, false);
                    let _ = window.show();
                    let _ = window.set_focus();
                }
                PasteMode::NoActivate => {
                    set_window_no_activate_style(our_hwnd, true);
                    show_window_no_activate(our_hwnd);
                }
            }
        }
        let _ = window.emit("spike-target-updated", captured);
    }
}

fn resolve_spike_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn append_paste_log(entry: &PasteExecutionResult) {
    let path = resolve_spike_dir().join("paste_log.json");
    let mut history: Vec<serde_json::Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if let Ok(val) = serde_json::to_value(entry) {
        history.push(val);
        if let Ok(text) = serde_json::to_string_pretty(&history) {
            let _ = std::fs::write(path, text);
        }
    }
}

#[tauri::command]
fn get_spike_state(state: State<'_, Arc<AppState>>) -> Result<SpikeStateSnapshot, SpikeError> {
    Ok(SpikeStateSnapshot {
        hotkey_label: state.hotkey_label.clone(),
        hotkey_registered: *state
            .hotkey_registered
            .lock()
            .map_err(|_| SpikeError::StatePoisoned)?,
        hotkey_message: state
            .hotkey_message
            .lock()
            .map_err(|_| SpikeError::StatePoisoned)?
            .clone(),
        config: state
            .config
            .lock()
            .map_err(|_| SpikeError::StatePoisoned)?
            .clone(),
        current_target: state
            .current_target
            .lock()
            .map_err(|_| SpikeError::StatePoisoned)?
            .clone(),
        uipi_probe: probe_uipi_on_protected_process(),
    })
}

#[tauri::command]
fn set_paste_config(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    config: PasteConfig,
) -> Result<PasteConfig, SpikeError> {
    let mut guard = state
        .config
        .lock()
        .map_err(|_| SpikeError::StatePoisoned)?;
    *guard = config.clone();
    drop(guard);

    if let Some(window) = app.get_webview_window("main") {
        if let Ok(our_hwnd) = get_tauri_window_hwnd(&window) {
            set_window_no_activate_style(our_hwnd, config.mode == PasteMode::NoActivate);
        }
    }
    Ok(config)
}

#[tauri::command]
async fn execute_paste(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    text: String,
) -> Result<PasteExecutionResult, SpikeError> {
    let window = app
        .get_webview_window("main")
        .ok_or(SpikeError::MainWindowNotFound)?;
    let our_hwnd_raw = get_tauri_window_hwnd(&window)?.0 as isize;
    let target = state
        .current_target
        .lock()
        .map_err(|_| SpikeError::StatePoisoned)?
        .clone()
        .ok_or(SpikeError::NoTargetWindow)?;
    let config = state
        .config
        .lock()
        .map_err(|_| SpikeError::StatePoisoned)?
        .clone();

    let result = tauri::async_runtime::spawn_blocking(move || {
        let hwnd = HWND(our_hwnd_raw as *mut core::ffi::c_void);
        perform_paste_sequence(hwnd, &target, &text, &config)
    })
    .await
    .map_err(|err| SpikeError::Win32(format!("粘贴线程异常: {err}")))??;

    append_paste_log(&result);
    if let Ok(mut logs) = state.logs.lock() {
        logs.push(result.clone());
    }
    Ok(result)
}

#[tauri::command]
fn get_paste_logs(state: State<'_, Arc<AppState>>) -> Result<Vec<PasteExecutionResult>, SpikeError> {
    Ok(state
        .logs
        .lock()
        .map_err(|_| SpikeError::StatePoisoned)?
        .clone())
}

#[tauri::command]
fn hide_panel(app: AppHandle) -> Result<(), SpikeError> {
    if let Some(window) = app.get_webview_window("main") {
        let hwnd = get_tauri_window_hwnd(&window)?;
        hide_window_win32(hwnd);
    }
    Ok(())
}

/// 运行一组跨进程自动化粘贴验证
fn run_bench_suite(
    window: &WebviewWindow,
    our_hwnd: HWND,
    target_hwnd: HWND,
    edit_hwnd: HWND,
    suite_name: &str,
    mode: PasteMode,
    pre_paste_delay_ms: u64,
    rounds: usize,
) -> Result<BenchSuiteSummary, SpikeError> {
    let target_info = inspect_window_target(target_hwnd).ok_or(SpikeError::NoTargetWindow)?;
    let config = PasteConfig {
        mode,
        shortcut: PasteShortcut::CtrlV,
        pre_paste_delay_ms,
    };

    let mut details = Vec::with_capacity(rounds);
    let mut successes = 0usize;
    let mut sum_focus_ms = 0.0f64;
    let mut sum_total_ms = 0.0f64;
    let mut show_stole_focus_count = 0usize;

    for round in 1..=rounds {
        clear_edit_text(edit_hwnd);
        unsafe {
            let _ = SetForegroundWindow(target_hwnd);
        }
        std::thread::sleep(Duration::from_millis(80));

        // 模拟热键呼出面板
        match mode {
            PasteMode::Activated => {
                set_window_no_activate_style(our_hwnd, false);
                let _ = window.show();
                let _ = window.set_focus();
            }
            PasteMode::NoActivate => {
                set_window_no_activate_style(our_hwnd, true);
                show_window_no_activate(our_hwnd);
            }
        }
        std::thread::sleep(Duration::from_millis(120));

        let fg_after_show = unsafe { GetForegroundWindow() };
        let focus_kept_on_show = fg_after_show.0 == target_hwnd.0;
        if mode == PasteMode::NoActivate && !focus_kept_on_show {
            show_stole_focus_count += 1;
        }

        let token = format!("SHELFCLIP_{suite_name}_{round}");
        let exec = perform_paste_sequence(our_hwnd, &target_info, &token, &config)?;
        // 给目标 EDIT 控件一点时间处理 WM_PASTE 消息
        std::thread::sleep(Duration::from_millis(90));
        let actual_text = read_edit_text(edit_hwnd);
        let matched = actual_text.trim() == token;
        if matched {
            successes += 1;
        }
        sum_focus_ms += exec.focus_restore_ms;
        sum_total_ms += exec.total_elapsed_ms;

        details.push(BenchRoundResult {
            round,
            token,
            matched,
            focus_kept_on_show,
            exec,
        });
    }

    let r = rounds.max(1) as f64;
    Ok(BenchSuiteSummary {
        suite_name: suite_name.to_string(),
        mode,
        pre_paste_delay_ms,
        rounds,
        successes,
        success_rate_pct: ((successes as f64 / r) * 10000.0).round() / 100.0,
        avg_focus_restore_ms: ((sum_focus_ms / r) * 100.0).round() / 100.0,
        avg_total_elapsed_ms: ((sum_total_ms / r) * 100.0).round() / 100.0,
        show_stole_focus_count,
        details,
    })
}

/// 自动化跨进程基准入口（--auto-bench）
fn spawn_auto_bench(app: AppHandle, state: Arc<AppState>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1200));
        let Some(window) = app.get_webview_window("main") else {
            app.exit(1);
            return;
        };
        let Ok(our_hwnd) = get_tauri_window_hwnd(&window) else {
            app.exit(1);
            return;
        };

        // 拉起独立测试目标窗口子进程
        let current_exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(_) => {
                app.exit(1);
                return;
            }
        };
        let mut child = match std::process::Command::new(current_exe)
            .arg("--target-window")
            .spawn()
        {
            Ok(proc) => proc,
            Err(_) => {
                app.exit(1);
                return;
            }
        };

        // 等待目标顶层窗口与 EDIT 子控件创建就绪
        let title_wide: Vec<u16> = TARGET_WINDOW_TITLE
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let started = Instant::now();
        let mut target_hwnd = HWND::default();
        let mut edit_hwnd = HWND::default();
        while started.elapsed() < Duration::from_secs(5) {
            if let Ok(found) = unsafe { FindWindowW(None, PCWSTR(title_wide.as_ptr())) } {
                if let Ok(edit) = unsafe { FindWindowExW(found, None, w!("EDIT"), None) } {
                    target_hwnd = found;
                    edit_hwnd = edit;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        if target_hwnd.0.is_null() || edit_hwnd.0.is_null() {
            let _ = child.kill();
            let _ = child.wait();
            app.exit(1);
            return;
        }

        let uipi_probe = probe_uipi_on_protected_process();
        let suite_res = (|| -> Result<AutoBenchReport, SpikeError> {
            let mode1 = run_bench_suite(
                &window,
                our_hwnd,
                target_hwnd,
                edit_hwnd,
                "mode1_50ms",
                PasteMode::Activated,
                50,
                10,
            )?;
            let mode2 = run_bench_suite(
                &window,
                our_hwnd,
                target_hwnd,
                edit_hwnd,
                "mode2_50ms",
                PasteMode::NoActivate,
                50,
                10,
            )?;
            let mut delay_sweep = Vec::new();
            for delay in [0u64, 20, 50] {
                delay_sweep.push(run_bench_suite(
                    &window,
                    our_hwnd,
                    target_hwnd,
                    edit_hwnd,
                    &format!("sweep_{delay}ms"),
                    PasteMode::Activated,
                    delay,
                    5,
                )?);
            }

            Ok(AutoBenchReport {
                hotkey_label: state.hotkey_label.clone(),
                hotkey_registered: *state
                    .hotkey_registered
                    .lock()
                    .map_err(|_| SpikeError::StatePoisoned)?,
                hotkey_message: state
                    .hotkey_message
                    .lock()
                    .map_err(|_| SpikeError::StatePoisoned)?
                    .clone(),
                uipi_probe,
                mode1_activated_50ms: mode1,
                mode2_no_activate_50ms: mode2,
                delay_sweep_mode1: delay_sweep,
            })
        })();

        // 优雅关闭目标窗口子进程并清理
        unsafe {
            let _ = PostMessageW(target_hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        let mut exited = false;
        for _ in 0..20 {
            if let Ok(Some(_)) = child.try_wait() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
        }

        if let Ok(report) = suite_res {
            let out_path = resolve_spike_dir().join("benchmark.json");
            if let Ok(json_text) = serde_json::to_string_pretty(&report) {
                let _ = std::fs::write(out_path, json_text);
            }
            app.exit(0);
        } else {
            app.exit(1);
        }
    });
}

fn setup_tray(app: &AppHandle, state: Arc<AppState>) -> Result<(), SpikeError> {
    let show_item = MenuItemBuilder::with_id("show", "呼出测试面板 (Alt+Shift+V)").build(app)?;
    let quit_item = MenuItemBuilder::with_id("quit", "退出 Spike 0.2").build(app)?;
    let menu = MenuBuilder::new(app)
        .items(&[&show_item, &quit_item])
        .build()?;

    let mut tray = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("ShelfClip Spike 0.2 (Alt+Shift+V)")
        .on_menu_event(move |app_handle, event| match event.id().as_ref() {
            "show" => open_panel_for_target(app_handle, &state),
            "quit" => app_handle.exit(0),
            _ => {}
        });

    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    let _ = tray.build(app)?;
    Ok(())
}

pub fn run() {
    let state = Arc::new(AppState::new());
    let auto_bench = std::env::args().any(|arg| arg == "--auto-bench");
    let setup_state = Arc::clone(&state);
    let shortcut = Shortcut::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyV);
    let shortcut_state = Arc::clone(&state);

    let builder = tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, pressed_shortcut, event| {
                    if event.state() == ShortcutState::Pressed && pressed_shortcut == &shortcut {
                        open_panel_for_target(app, &shortcut_state);
                    }
                })
                .build(),
        )
        .manage(state)
        .setup(move |app| {
            let _ = setup_tray(app.handle(), Arc::clone(&setup_state));

            // 注册全局热键 Alt+Shift+V 并记录冲突情况
            let reg_res = app.global_shortcut().register(shortcut);
            match reg_res {
                Ok(()) => {
                    if let Ok(mut ok) = setup_state.hotkey_registered.lock() {
                        *ok = true;
                    }
                    if let Ok(mut msg) = setup_state.hotkey_message.lock() {
                        *msg = "Alt+Shift+V 全局热键注册成功".to_string();
                    }
                }
                Err(err) => {
                    if let Ok(mut ok) = setup_state.hotkey_registered.lock() {
                        *ok = false;
                    }
                    if let Ok(mut msg) = setup_state.hotkey_message.lock() {
                        *msg = format!("Alt+Shift+V 注册失败（可能被其他程序占用）: {err}");
                    }
                }
            }

            if auto_bench {
                spawn_auto_bench(app.handle().clone(), Arc::clone(&setup_state));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_spike_state,
            set_paste_config,
            execute_paste,
            get_paste_logs,
            hide_panel,
        ]);

    if let Err(err) = builder.run(tauri::generate_context!()) {
        eprintln!("Spike 0.2 运行失败: {err}");
    }
}
