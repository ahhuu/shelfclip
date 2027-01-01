//! ShelfClip Phase 0 子任务 0.4 入口：
//! - `--auto-bench`：自动运行排除格式、50 次防回环、多格式读取、占用退避重试、延迟渲染 5 项测试
//! - `--watch <seconds>`：监听真实剪贴板 N 秒并打印每次采集结果

mod delayed_render;
mod error;
mod formats;
mod listener;

use crate::delayed_render::{DelayedRenderHost, DELAYED_TEXT_VALUE};
use crate::error::ClipboardError;
use crate::formats::{
    backup_unicode_text, minimal_png_bytes, write_internal_text, write_multi_format_sample,
    write_plain_text, write_text_with_marker, SnapshotDisposition,
};
use crate::listener::{ClipCaptureEvent, ClipboardListener};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};

#[derive(Debug, Clone, Serialize)]
struct ExclusionTestReport {
    exclude_monitor_skipped: bool,
    history_zero_skipped: bool,
    viewer_ignore_skipped: bool,
    history_one_captured: bool,
    passed: bool,
}

#[derive(Debug, Clone, Serialize)]
struct LoopbackTestReport {
    writes_sent: usize,
    captured_events: usize,
    suppressed_by_seq: usize,
    suppressed_by_marker: usize,
    passed: bool,
}

#[derive(Debug, Clone, Serialize)]
struct MultiFormatTestReport {
    passed: bool,
    source_app: String,
    owner_process: Option<String>,
    foreground_process: Option<String>,
    formats_present: Vec<String>,
    text_bytes: usize,
    html_bytes: usize,
    png_bytes: usize,
    files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ContentionRetryReport {
    passed: bool,
    lock_hold_ms: u64,
    open_attempts: u32,
    open_wait_ms: f64,
    processing_ms: f64,
    text_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct DelayedRenderReport {
    passed: bool,
    expected_text: String,
    actual_text: Option<String>,
    processing_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
struct AutoBenchReport {
    exclusion_test: ExclusionTestReport,
    loopback_test: LoopbackTestReport,
    multi_format_test: MultiFormatTestReport,
    contention_retry_test: ContentionRetryReport,
    delayed_render_test: DelayedRenderReport,
    all_passed: bool,
}

fn spike_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn drain_events(listener: &ClipboardListener, wait_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    while Instant::now() < deadline {
        if listener
            .event_rx
            .recv_timeout(Duration::from_millis(30))
            .is_err()
        {
            continue;
        }
    }
}

fn recv_matching_event<F>(
    listener: &ClipboardListener,
    timeout_ms: u64,
    predicate: F,
) -> Option<ClipCaptureEvent>
where
    F: Fn(&ClipCaptureEvent) -> bool,
{
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        let remain = deadline.saturating_duration_since(Instant::now());
        match listener.event_rx.recv_timeout(remain.min(Duration::from_millis(100))) {
            Ok(ev) if predicate(&ev) => return Some(ev),
            Ok(_) => continue,
            Err(_) => continue,
        }
    }
    None
}

fn run_auto_bench() -> Result<(), ClipboardError> {
    let original_backup = backup_unicode_text();
    let listener = ClipboardListener::start(500)?;
    std::thread::sleep(Duration::from_millis(150));
    drain_events(&listener, 100);

    // 测试 1：排除格式识别
    write_text_with_marker("SECRET_1", listener.formats.exclude_monitor, &1u32.to_le_bytes())?;
    let ev_excl = recv_matching_event(&listener, 800, |e| {
        matches!(
            e.snapshot.as_ref().map(|s| &s.disposition),
            Some(SnapshotDisposition::SkippedExcluded)
        )
    });
    let exclude_monitor_skipped = ev_excl
        .as_ref()
        .and_then(|e| e.snapshot.as_ref())
        .and_then(|s| s.reason.as_deref())
        == Some("ExcludeClipboardContentFromMonitorProcessing");

    write_text_with_marker(
        "SECRET_2",
        listener.formats.can_include_history,
        &0u32.to_le_bytes(),
    )?;
    let ev_hist0 = recv_matching_event(&listener, 800, |e| {
        matches!(
            e.snapshot.as_ref().map(|s| &s.disposition),
            Some(SnapshotDisposition::SkippedExcluded)
        )
    });
    let history_zero_skipped = ev_hist0
        .as_ref()
        .and_then(|e| e.snapshot.as_ref())
        .and_then(|s| s.reason.as_deref())
        == Some("CanIncludeInClipboardHistory=0");

    write_text_with_marker("SECRET_3", listener.formats.viewer_ignore, &1u32.to_le_bytes())?;
    let ev_ignore = recv_matching_event(&listener, 800, |e| {
        matches!(
            e.snapshot.as_ref().map(|s| &s.disposition),
            Some(SnapshotDisposition::SkippedExcluded)
        )
    });
    let viewer_ignore_skipped = ev_ignore
        .as_ref()
        .and_then(|e| e.snapshot.as_ref())
        .and_then(|s| s.reason.as_deref())
        == Some("Clipboard Viewer Ignore");

    write_text_with_marker(
        "ALLOW_HISTORY_1",
        listener.formats.can_include_history,
        &1u32.to_le_bytes(),
    )?;
    let ev_hist1 = recv_matching_event(&listener, 800, |e| {
        e.snapshot
            .as_ref()
            .and_then(|s| s.text_preview.as_deref())
            == Some("ALLOW_HISTORY_1")
    });
    let history_one_captured = ev_hist1.is_some();

    let exclusion_test = ExclusionTestReport {
        exclude_monitor_skipped,
        history_zero_skipped,
        viewer_ignore_skipped,
        history_one_captured,
        passed: exclude_monitor_skipped
            && history_zero_skipped
            && viewer_ignore_skipped
            && history_one_captured,
    };

    // 测试 2：连续 50 次自写防回环
    drain_events(&listener, 100);
    let seq_before = listener.suppressed_by_seq.load(Ordering::SeqCst);
    let marker_before = listener.suppressed_by_marker.load(Ordering::SeqCst);
    let writes_sent = 50usize;
    for i in 1..=writes_sent {
        let _ = write_internal_text(
            &format!("INTERNAL_LOOP_{i}"),
            &listener.formats,
            &listener.last_self_seq,
        )?;
        std::thread::sleep(Duration::from_millis(12));
    }
    let mut loopback_captured = 0usize;
    let wait_deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < wait_deadline {
        if let Ok(ev) = listener.event_rx.recv_timeout(Duration::from_millis(40)) {
            if matches!(
                ev.snapshot.as_ref().map(|s| &s.disposition),
                Some(SnapshotDisposition::Captured)
            ) {
                loopback_captured += 1;
            }
        }
    }
    let suppressed_by_seq = listener.suppressed_by_seq.load(Ordering::SeqCst) - seq_before;
    let suppressed_by_marker =
        listener.suppressed_by_marker.load(Ordering::SeqCst) - marker_before;
    let loopback_test = LoopbackTestReport {
        writes_sent,
        captured_events: loopback_captured,
        suppressed_by_seq,
        suppressed_by_marker,
        passed: loopback_captured == 0,
    };

    // 测试 3：多格式读取（文本 + HTML + PNG + CF_HDROP）
    let png = minimal_png_bytes();
    let sample_files = ["C:\\Temp\\shelfclip_a.png", "D:\\code\\demo_b.txt"];
    write_multi_format_sample(
        &listener.formats,
        "MULTI_FORMAT_OK",
        "Version:0.9\r\n<html><body><b>ShelfClip</b></body></html>",
        &png,
        &sample_files,
    )?;
    let ev_multi = recv_matching_event(&listener, 1000, |e| {
        e.snapshot
            .as_ref()
            .and_then(|s| s.text_preview.as_deref())
            == Some("MULTI_FORMAT_OK")
    });
    let multi_format_test = if let Some(ev) = ev_multi {
        if let Some(snap) = ev.snapshot {
            let passed = snap.text_bytes > 0
                && snap.html_bytes > 0
                && snap.png_bytes == png.len()
                && snap.files == sample_files;
            MultiFormatTestReport {
                passed,
                source_app: ev.source_app,
                owner_process: ev.owner_process,
                foreground_process: ev.foreground_process,
                formats_present: snap.formats_present,
                text_bytes: snap.text_bytes,
                html_bytes: snap.html_bytes,
                png_bytes: snap.png_bytes,
                files: snap.files,
            }
        } else {
            MultiFormatTestReport {
                passed: false,
                source_app: ev.source_app,
                owner_process: ev.owner_process,
                foreground_process: ev.foreground_process,
                formats_present: Vec::new(),
                text_bytes: 0,
                html_bytes: 0,
                png_bytes: 0,
                files: Vec::new(),
            }
        }
    } else {
        MultiFormatTestReport {
            passed: false,
            source_app: String::new(),
            owner_process: None,
            foreground_process: None,
            formats_present: Vec::new(),
            text_bytes: 0,
            html_bytes: 0,
            png_bytes: 0,
            files: Vec::new(),
        }
    };

    // 测试 4：直接验证剪贴板被占用 180ms 时的退避重试（另一线程持有锁期间立即触发读取）
    // 注：Win32 仅在 CloseClipboard() 后才投递 WM_CLIPBOARDUPDATE，因此用同步屏障确保读取线程在锁持有期内发起首次 OpenClipboard
    drain_events(&listener, 80);
    write_plain_text("CONTENTION_RETRY_OK")?;
    let _ = recv_matching_event(&listener, 500, |e| {
        e.snapshot
            .as_ref()
            .and_then(|s| s.text_preview.as_deref())
            == Some("CONTENTION_RETRY_OK")
    });
    let lock_hold_ms = 180u64;
    let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel::<bool>(1);
    // 创建一个独立隐藏消息窗作为占用方 HWND（OpenClipboard(None) 与跨线程读取均会互斥）
    let locker = std::thread::spawn(move || unsafe {
        use windows::core::w;
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE,
        };
        let hinst = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).unwrap_or_default();
        let temp_wnd = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("ShelfClipLockHolder"),
            Default::default(),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinst,
            None,
        );
        if let Ok(holder_hwnd) = temp_wnd {
            let ok = OpenClipboard(holder_hwnd).is_ok();
            let _ = locked_tx.send(ok);
            if ok {
                std::thread::sleep(Duration::from_millis(lock_hold_ms));
                let _ = CloseClipboard();
            }
            let _ = DestroyWindow(holder_hwnd);
        } else {
            let _ = locked_tx.send(false);
        }
    });
    let lock_acquired = locked_rx.recv_timeout(Duration::from_secs(1)).unwrap_or(false);
    let retry_started = Instant::now();
    let retry_snap = if lock_acquired {
        crate::formats::read_clipboard_snapshot(&listener.formats, 500).ok()
    } else {
        None
    };
    let retry_elapsed_ms = (retry_started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
    let _ = locker.join();
    let contention_retry_test = if let Some(snap) = retry_snap {
        ContentionRetryReport {
            passed: snap.text_preview.as_deref() == Some("CONTENTION_RETRY_OK")
                && snap.open_attempts >= 2,
            lock_hold_ms,
            open_attempts: snap.open_attempts,
            open_wait_ms: snap.open_wait_ms,
            processing_ms: retry_elapsed_ms,
            text_preview: snap.text_preview,
        }
    } else {
        ContentionRetryReport {
            passed: false,
            lock_hold_ms,
            open_attempts: 0,
            open_wait_ms: 0.0,
            processing_ms: retry_elapsed_ms,
            text_preview: None,
        }
    };

    // 测试 5：真实 Win32 延迟渲染（WM_RENDERFORMAT 模拟 120ms 慢生成）
    drain_events(&listener, 80);
    let delayed_host = DelayedRenderHost::start_and_offer()?;
    let ev_delayed = recv_matching_event(&listener, 2000, |e| {
        e.snapshot
            .as_ref()
            .and_then(|s| s.text_preview.as_deref())
            == Some(DELAYED_TEXT_VALUE)
    });
    delayed_host.stop();
    let delayed_render_test = if let Some(ev) = ev_delayed {
        let actual = ev.snapshot.and_then(|s| s.text_preview);
        DelayedRenderReport {
            passed: actual.as_deref() == Some(DELAYED_TEXT_VALUE),
            expected_text: DELAYED_TEXT_VALUE.to_string(),
            actual_text: actual,
            processing_ms: ev.processing_ms,
        }
    } else {
        DelayedRenderReport {
            passed: false,
            expected_text: DELAYED_TEXT_VALUE.to_string(),
            actual_text: None,
            processing_ms: 0.0,
        }
    };

    listener.stop();

    // 恢复用户原纯文本剪贴板
    if let Some(backup) = original_backup {
        let _ = write_plain_text(&backup);
    }

    let all_passed = exclusion_test.passed
        && loopback_test.passed
        && multi_format_test.passed
        && contention_retry_test.passed
        && delayed_render_test.passed;

    let report = AutoBenchReport {
        exclusion_test,
        loopback_test,
        multi_format_test,
        contention_retry_test,
        delayed_render_test,
        all_passed,
    };

    let json = serde_json::to_string_pretty(&report)?;
    std::fs::write(spike_dir().join("benchmark.json"), &json)?;
    println!("{json}");
    Ok(())
}

fn run_watch(seconds: u64) -> Result<(), ClipboardError> {
    let listener = ClipboardListener::start(500)?;
    println!("正在监听系统剪贴板（{seconds} 秒），请尝试从不同软件复制内容…");
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if let Ok(ev) = listener.event_rx.recv_timeout(Duration::from_millis(200)) {
            println!(
                "[seq={}] source={} (owner={:?}, fg={:?}) | {} ms | {:?}",
                ev.seq,
                ev.source_app,
                ev.owner_process,
                ev.foreground_process,
                ev.processing_ms,
                ev.snapshot
            );
        }
    }
    listener.stop();
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|arg| arg == "--watch") {
        let secs = args
            .get(pos + 1)
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(15);
        if let Err(err) = run_watch(secs) {
            eprintln!("监听失败: {err}");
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

    println!("用法: spike-clipboard.exe --auto-bench | --watch <seconds>");
}
