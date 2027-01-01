//! ShelfClip Phase 0 子任务 0.3 入口：
//! - `--auto-bench`：自动测试普通窗口 / 受保护窗口 / 主显示器全屏抓拍与缩略图编码对比
//! - `--capture-foreground-after <secs>`：等待 N 秒后静默抓拍当前前台窗口并保存 PNG
//! - `--demo-window normal|protected`：内部子进程彩色测试窗口

mod error;
mod test_windows;
mod thumb;
mod wgc;

use crate::error::CaptureError;
use crate::test_windows::{run_demo_window, NORMAL_DEMO_TITLE, PROTECTED_DEMO_TITLE};
use crate::thumb::{benchmark_encoding, save_frame_png, EncodingBenchmark};
use crate::wgc::{
    analyze_frame_blackness, capture_monitor_single_frame, capture_window_single_frame,
    detect_display_hdr_status, query_window_display_affinity, FrameBlackStats, HdrDisplayInfo,
};
use serde::Serialize;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, PostMessageW, SetForegroundWindow, WM_CLOSE,
};

#[derive(Debug, Clone, Serialize)]
struct CaptureCaseReport {
    case_name: String,
    ok: bool,
    error: Option<String>,
    width: u32,
    height: u32,
    elapsed_ms: f64,
    driver_mode: String,
    border_disabled: bool,
    cursor_config_applied: bool,
    fg_before: isize,
    fg_after: isize,
    focus_unchanged: bool,
    display_affinity: Option<u32>,
    black_stats: Option<FrameBlackStats>,
    encoding: Option<EncodingBenchmark>,
}

#[derive(Debug, Clone, Serialize)]
struct AutoBenchReport {
    hdr_info: HdrDisplayInfo,
    normal_window: CaptureCaseReport,
    protected_window: CaptureCaseReport,
    primary_monitor: CaptureCaseReport,
}

fn spike_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 启动可控测试子进程并等待其顶层窗口就绪
fn spawn_and_wait_demo(protected: bool) -> Result<(Child, HWND), CaptureError> {
    let exe = std::env::current_exe()?;
    let mode_arg = if protected { "protected" } else { "normal" };
    let title = if protected {
        PROTECTED_DEMO_TITLE
    } else {
        NORMAL_DEMO_TITLE
    };
    let mut child = Command::new(exe).args(["--demo-window", mode_arg]).spawn()?;
    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Ok(hwnd) = unsafe { FindWindowW(None, PCWSTR(title_wide.as_ptr())) } {
            if !hwnd.0.is_null() {
                unsafe {
                    let _ = SetForegroundWindow(hwnd);
                }
                std::thread::sleep(Duration::from_millis(250));
                return Ok((child, hwnd));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(CaptureError::Other(format!("等待测试窗口超时: {title}")))
}

/// 优雅关闭测试子进程
fn close_demo_window(mut child: Child, hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    for _ in 0..20 {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// 执行单个测试窗口抓拍场景
fn run_window_case(case_name: &str, protected: bool, out_dir: &PathBuf) -> CaptureCaseReport {
    let (child, target_hwnd) = match spawn_and_wait_demo(protected) {
        Ok(pair) => pair,
        Err(err) => {
            return CaptureCaseReport {
                case_name: case_name.to_string(),
                ok: false,
                error: Some(err.to_string()),
                width: 0,
                height: 0,
                elapsed_ms: 0.0,
                driver_mode: String::new(),
                border_disabled: false,
                cursor_config_applied: false,
                fg_before: 0,
                fg_after: 0,
                focus_unchanged: false,
                display_affinity: None,
                black_stats: None,
                encoding: None,
            };
        }
    };

    let display_affinity = query_window_display_affinity(target_hwnd);
    let fg_before = unsafe { GetForegroundWindow().0 as isize };
    let started = Instant::now();
    let cap_res = capture_window_single_frame(target_hwnd, false);
    let wall_elapsed_ms = (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
    let fg_after = unsafe { GetForegroundWindow().0 as isize };
    close_demo_window(child, target_hwnd);

    match cap_res {
        Ok(frame) => {
            let stats = analyze_frame_blackness(&frame.rgba, frame.width, frame.height);
            let _ = save_frame_png(&frame, &out_dir.join(format!("{case_name}.png")));
            CaptureCaseReport {
                case_name: case_name.to_string(),
                ok: true,
                error: None,
                width: frame.width,
                height: frame.height,
                elapsed_ms: frame.elapsed_ms,
                driver_mode: frame.driver_mode,
                border_disabled: frame.border_disabled,
                cursor_config_applied: frame.cursor_config_applied,
                fg_before,
                fg_after,
                focus_unchanged: fg_before == fg_after,
                display_affinity,
                black_stats: Some(stats),
                encoding: None,
            }
        }
        Err(err) => CaptureCaseReport {
            case_name: case_name.to_string(),
            ok: false,
            error: Some(err.to_string()),
            width: 0,
            height: 0,
            elapsed_ms: wall_elapsed_ms,
            driver_mode: String::new(),
            border_disabled: false,
            cursor_config_applied: false,
            fg_before,
            fg_after,
            focus_unchanged: fg_before == fg_after,
            display_affinity,
            black_stats: None,
            encoding: None,
        },
    }
}

/// 执行全自动 0.3 基准验证
fn run_auto_bench() -> Result<(), CaptureError> {
    let out_dir = spike_dir().join("out");
    std::fs::create_dir_all(&out_dir)?;

    let hdr_info = detect_display_hdr_status();
    let normal_window = run_window_case("normal_window", false, &out_dir);
    let protected_window = run_window_case("protected_window", true, &out_dir);

    let hmonitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let fg_before = unsafe { GetForegroundWindow().0 as isize };
    let monitor_res = capture_monitor_single_frame(hmonitor, false);
    let fg_after = unsafe { GetForegroundWindow().0 as isize };

    let primary_monitor = match monitor_res {
        Ok(frame) => {
            let stats = analyze_frame_blackness(&frame.rgba, frame.width, frame.height);
            let encoding = benchmark_encoding(&frame, &out_dir, "primary_monitor").ok();
            CaptureCaseReport {
                case_name: "primary_monitor".to_string(),
                ok: true,
                error: None,
                width: frame.width,
                height: frame.height,
                elapsed_ms: frame.elapsed_ms,
                driver_mode: frame.driver_mode,
                border_disabled: frame.border_disabled,
                cursor_config_applied: frame.cursor_config_applied,
                fg_before,
                fg_after,
                focus_unchanged: fg_before == fg_after,
                display_affinity: None,
                black_stats: Some(stats),
                encoding,
            }
        }
        Err(err) => CaptureCaseReport {
            case_name: "primary_monitor".to_string(),
            ok: false,
            error: Some(err.to_string()),
            width: 0,
            height: 0,
            elapsed_ms: 0.0,
            driver_mode: String::new(),
            border_disabled: false,
            cursor_config_applied: false,
            fg_before,
            fg_after,
            focus_unchanged: fg_before == fg_after,
            display_affinity: None,
            black_stats: None,
            encoding: None,
        },
    };

    let report = AutoBenchReport {
        hdr_info,
        normal_window,
        protected_window,
        primary_monitor,
    };

    let json = serde_json::to_string_pretty(&report)?;
    let out_json = spike_dir().join("benchmark.json");
    std::fs::write(&out_json, &json)?;
    println!("{json}");
    Ok(())
}

/// 手动体验模式：等待 N 秒后静默抓拍当前前台窗口
fn run_capture_foreground_after(seconds: u64) -> Result<(), CaptureError> {
    println!("将在 {seconds} 秒后静默抓拍当前前台窗口，请切换至目标窗口（如浏览器或无边框游戏）…");
    std::thread::sleep(Duration::from_secs(seconds));

    let fg_before = unsafe { GetForegroundWindow() };
    if fg_before.0.is_null() {
        return Err(CaptureError::Other("未检测到前台窗口".to_string()));
    }
    let frame = capture_window_single_frame(fg_before, false)?;
    let fg_after = unsafe { GetForegroundWindow() };
    let stats = analyze_frame_blackness(&frame.rgba, frame.width, frame.height);
    let out_path = spike_dir().join("out").join("manual_capture.png");
    let (png_ms, png_kb) = save_frame_png(&frame, &out_path)?;

    println!(
        "抓拍完成: {}x{} | 耗时: {} ms | 去黄框: {} | 前台HWND未变: {} | 纯黑: {} | PNG: {} KB ({} ms) | 路径: {}",
        frame.width,
        frame.height,
        frame.elapsed_ms,
        frame.border_disabled,
        fg_before.0 == fg_after.0,
        stats.is_pure_black,
        png_kb,
        png_ms,
        out_path.display()
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|arg| arg == "--demo-window") {
        let protected = args.get(pos + 1).map(|v| v == "protected").unwrap_or(false);
        run_demo_window(protected);
        return;
    }

    if let Some(pos) = args.iter().position(|arg| arg == "--capture-foreground-after") {
        let seconds = args
            .get(pos + 1)
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(3);
        if let Err(err) = run_capture_foreground_after(seconds) {
            eprintln!("手动抓拍失败: {err}");
            std::process::exit(1);
        }
        return;
    }

    if args.iter().any(|arg| arg == "--auto-bench") {
        if let Err(err) = run_auto_bench() {
            eprintln!("自动基准失败: {err}");
            std::process::exit(1);
        }
        return;
    }

    println!("用法: spike-capture.exe --auto-bench | --capture-foreground-after <seconds>");
}
