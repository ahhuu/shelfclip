//! ShelfClip Phase 0 子任务 0.1：透明无边框窗口、Acrylic 材质与内存/拖动性能验证
//!
//! 统计口径对齐规格书 §10.3：
//! 通过任务管理器“详细信息”一致的“专用工作集（Private Working Set）”衡量
//! Rust 主进程及所有 msedgewebview2.exe 子进程内存占用。

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::window::{Color, Effect, EffectState, EffectsBuilder};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_DWORD, REG_SZ,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

/// 领域错误类型：统一转换为前端可读字符串，避免非测试代码 panic
#[derive(Debug, Error)]
pub enum SpikeError {
    #[error("不支持的材质模式: {0}")]
    UnsupportedBackdropMode(String),
    #[error("未找到主窗口")]
    MainWindowNotFound,
    #[error("Tauri 窗口操作失败: {0}")]
    Tauri(#[from] tauri::Error),
    #[error("IO 读写失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 序列化失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("共享状态锁异常")]
    StatePoisoned,
    #[error("系统调用失败: {0}")]
    Win32(String),
}

impl Serialize for SpikeError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

/// 系统环境信息（用于判定 Win10/11 与透明降级策略）
#[derive(Debug, Clone, Serialize)]
pub struct EnvInfo {
    pub os_product_name: String,
    pub os_display_version: String,
    pub os_build: u32,
    pub is_windows_11: bool,
    pub transparency_enabled: bool,
    pub low_memory_api_available: bool,
}

/// 单个进程的内存快照（单位：字节转 MB，保留两位小数）
#[derive(Debug, Clone, Serialize)]
pub struct ProcessMemoryItem {
    pub pid: u32,
    pub name: String,
    pub working_set_mb: f64,
    pub private_commit_mb: f64,
    /// 直接通过 PROCESS_MEMORY_COUNTERS_EX2 读取的专用工作集（零子进程开销）
    pub private_working_set_mb: Option<f64>,
}

/// 整棵进程树的内存汇总报告
#[derive(Debug, Clone, Serialize)]
pub struct MemorySnapshot {
    pub label: String,
    pub timestamp_ms: u128,
    pub rust_process: ProcessMemoryItem,
    pub webview_process_count: usize,
    pub webview_working_set_mb: f64,
    pub webview_private_commit_mb: f64,
    pub total_working_set_mb: f64,
    pub total_private_commit_mb: f64,
    /// PowerShell 实测的“专用工作集”（与任务管理器详细信息页一致，可能为 None）
    pub rust_private_working_set_mb: Option<f64>,
    pub webview_private_working_set_mb: Option<f64>,
    pub total_private_working_set_mb: Option<f64>,
    pub processes: Vec<ProcessMemoryItem>,
}

/// 单次隐藏-唤醒基准结果
#[derive(Debug, Clone, Serialize)]
pub struct HideWakeResult {
    pub use_low_memory: bool,
    pub low_memory_applied: bool,
    pub low_memory_note: String,
    pub before_hide: MemorySnapshot,
    pub while_hidden: MemorySnapshot,
    pub after_wake: MemorySnapshot,
    pub show_call_ms: f64,
    pub first_frame_ms: Option<f64>,
}

/// 自动基准完整输出结构（落盘至 spikes/spike-window-mem/benchmark.json）
#[derive(Debug, Clone, Serialize)]
pub struct AutoBenchmarkReport {
    pub env: EnvInfo,
    pub backdrop_results: Vec<BackdropSwitchResult>,
    pub visible_empty_mem: MemorySnapshot,
    pub visible_30_cards_mem: MemorySnapshot,
    pub hide_wake_normal: HideWakeResult,
    pub hide_wake_low_mem: HideWakeResult,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackdropSwitchResult {
    pub mode: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BenchmarkAckPayload {
    pub mode: String,
}

/// 应用共享状态：记录唤醒计时起点、当前材质模式与前端首帧确认通知
#[derive(Default)]
pub struct SpikeState {
    pub current_mode: Mutex<String>,
    pub wake_start: Mutex<Option<Instant>>,
    pub last_first_frame_ms: Mutex<Option<f64>>,
    pub cards_ready: Mutex<bool>,
}

/// 读取注册表 DWORD 值（失败返回 None）
fn read_reg_dword(root: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value_wide: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_wide.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut value_type = REG_DWORD;
        let mut data: u32 = 0;
        let mut data_size = std::mem::size_of::<u32>() as u32;
        let query_ok = RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut data_size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if query_ok && value_type == REG_DWORD {
            Some(data)
        } else {
            None
        }
    }
}

/// 读取注册表字符串值（失败返回 None）
fn read_reg_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let value_wide: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_wide.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut value_type = REG_SZ;
        let mut data_size: u32 = 0;
        let first_ok = RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut data_size),
        )
        .is_ok();
        if !first_ok || data_size == 0 {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buffer = vec![0u8; data_size as usize];
        let query_ok = RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buffer.as_mut_ptr()),
            Some(&mut data_size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !query_ok {
            return None;
        }
        let utf16_units: Vec<u16> = buffer
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .take_while(|&unit| unit != 0)
            .collect();
        Some(String::from_utf16_lossy(&utf16_units))
    }
}

/// 将字节数转为 MB，保留两位小数
fn bytes_to_mb(bytes: usize) -> f64 {
    ((bytes as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0
}

/// 读取当前系统环境信息（OS Build、Win11 判定、透明效果开关）
fn collect_env_info() -> EnvInfo {
    let nt_key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let os_product_name =
        read_reg_string(HKEY_LOCAL_MACHINE, nt_key, "ProductName").unwrap_or_default();
    let os_display_version =
        read_reg_string(HKEY_LOCAL_MACHINE, nt_key, "DisplayVersion").unwrap_or_default();
    let os_build = read_reg_string(HKEY_LOCAL_MACHINE, nt_key, "CurrentBuild")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    // Windows 11 的 Build 号从 22000 开始
    let is_windows_11 = os_build >= 22000;
    let transparency_enabled = read_reg_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "EnableTransparency",
    )
    .map(|flag| flag != 0)
    .unwrap_or(true);

    EnvInfo {
        os_product_name,
        os_display_version,
        os_build,
        is_windows_11,
        transparency_enabled,
        low_memory_api_available: true,
    }
}

/// 枚举当前进程及其全部后代进程（PID -> 进程名）
fn collect_descendant_processes(root_pid: u32) -> Result<Vec<(u32, String)>, SpikeError> {
    let mut children_by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut name_by_pid: HashMap<u32, String> = HashMap::new();

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .map_err(|err| SpikeError::Win32(format!("CreateToolhelp32Snapshot: {err}")))?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let end_idx = entry
                    .szExeFile
                    .iter()
                    .position(|&ch| ch == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..end_idx]);
                name_by_pid.insert(entry.th32ProcessID, exe_name);
                children_by_parent
                    .entry(entry.th32ParentProcessID)
                    .or_default()
                    .push(entry.th32ProcessID);
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }

    // BFS 收集自身与全部子孙进程
    let mut visited = HashSet::new();
    let mut queue = vec![root_pid];
    let mut result = Vec::new();

    while let Some(current_pid) = queue.pop() {
        if !visited.insert(current_pid) {
            continue;
        }
        if let Some(name) = name_by_pid.get(&current_pid) {
            result.push((current_pid, name.clone()));
        }
        if let Some(children) = children_by_parent.get(&current_pid) {
            queue.extend(children.iter().copied());
        }
    }

    Ok(result)
}

/// 读取单个进程的工作集、专用提交及专用工作集（优先使用零开销 PROCESS_MEMORY_COUNTERS_EX2）
fn query_process_memory(pid: u32, name: String) -> Option<ProcessMemoryItem> {
    unsafe {
        let handle: HANDLE = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .ok()?;
        let mut counters_ex2 = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        let ex2_ok = K32GetProcessMemoryInfo(
            handle,
            (&mut counters_ex2 as *mut PROCESS_MEMORY_COUNTERS_EX2)
                .cast::<PROCESS_MEMORY_COUNTERS>(),
            counters_ex2.cb,
        )
        .as_bool();
        if ex2_ok {
            let _ = CloseHandle(handle);
            return Some(ProcessMemoryItem {
                pid,
                name,
                working_set_mb: bytes_to_mb(counters_ex2.WorkingSetSize),
                private_commit_mb: bytes_to_mb(counters_ex2.PrivateUsage),
                private_working_set_mb: Some(bytes_to_mb(counters_ex2.PrivateWorkingSetSize)),
            });
        }

        // 兼容旧版系统：回退至 PROCESS_MEMORY_COUNTERS_EX，专用工作集由 PowerShell 补采
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = K32GetProcessMemoryInfo(
            handle,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
        .as_bool();
        let _ = CloseHandle(handle);
        if !ok {
            return None;
        }
        Some(ProcessMemoryItem {
            pid,
            name,
            working_set_mb: bytes_to_mb(counters.WorkingSetSize),
            private_commit_mb: bytes_to_mb(counters.PrivateUsage),
            private_working_set_mb: None,
        })
    }
}

use std::os::windows::process::CommandExt;

/// 通过 PowerShell 性能计数器读取“专用工作集（Private Working Set）”，与任务管理器详细信息页口径一致
fn query_private_working_set_map(pids: &[u32]) -> HashMap<u32, f64> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut result = HashMap::new();
    if pids.is_empty() {
        return result;
    }
    let filter_expr = pids
        .iter()
        .map(|pid| format!("IDProcess={pid}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let script = format!(
        "Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter \"{filter_expr}\" | ForEach-Object {{ \"$($_.IDProcess)=$($_.WorkingSetPrivate)\" }}"
    );
    let output = std::process::Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-Command", &script])
        .output();
    if let Ok(out) = output {
        if out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines() {
                let parts: Vec<&str> = line.trim().split('=').collect();
                if parts.len() == 2 {
                    if let (Ok(pid), Ok(bytes)) =
                        (parts[0].parse::<u32>(), parts[1].parse::<usize>())
                    {
                        result.insert(pid, bytes_to_mb(bytes));
                    }
                }
            }
        }
    }
    result
}

/// 采集当前应用整棵进程树的内存快照
fn take_memory_snapshot(label: &str) -> Result<MemorySnapshot, SpikeError> {
    let root_pid = std::process::id();
    let tree = collect_descendant_processes(root_pid)?;
    let mut processes = Vec::new();
    let mut pids = Vec::new();

    for (pid, name) in tree {
        if let Some(item) = query_process_memory(pid, name) {
            if item.private_working_set_mb.is_none() {
                pids.push(item.pid);
            }
            processes.push(item);
        }
    }

    // 仅在 Win32 PROCESS_MEMORY_COUNTERS_EX2 不可用时才回退到 PowerShell 补采
    let fallback_pws_map = if pids.is_empty() {
        HashMap::new()
    } else {
        query_private_working_set_map(&pids)
    };
    for item in &mut processes {
        if item.private_working_set_mb.is_none() {
            item.private_working_set_mb = fallback_pws_map.get(&item.pid).copied();
        }
    }

    let rust_process = processes
        .iter()
        .find(|item| item.pid == root_pid)
        .cloned()
        .ok_or_else(|| SpikeError::Win32("无法读取主进程内存".to_string()))?;

    let mut webview_count = 0usize;
    let mut webview_ws = 0.0f64;
    let mut webview_private = 0.0f64;
    let mut webview_pws = 0.0f64;
    let mut has_any_pws = false;

    for item in &processes {
        if item.pid != root_pid {
            webview_count += 1;
            webview_ws += item.working_set_mb;
            webview_private += item.private_commit_mb;
            if let Some(pws) = item.private_working_set_mb {
                webview_pws += pws;
                has_any_pws = true;
            }
        }
    }

    let rust_pws = rust_process.private_working_set_mb;
    let total_pws = rust_pws.map(|r| {
        let w = if has_any_pws { webview_pws } else { 0.0 };
        ((r + w) * 100.0).round() / 100.0
    });

    let timestamp_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);

    Ok(MemorySnapshot {
        label: label.to_string(),
        timestamp_ms,
        total_working_set_mb: ((rust_process.working_set_mb + webview_ws) * 100.0).round() / 100.0,
        total_private_commit_mb: ((rust_process.private_commit_mb + webview_private) * 100.0)
            .round()
            / 100.0,
        rust_process,
        webview_process_count: webview_count,
        webview_working_set_mb: (webview_ws * 100.0).round() / 100.0,
        webview_private_commit_mb: (webview_private * 100.0).round() / 100.0,
        rust_private_working_set_mb: rust_pws,
        webview_private_working_set_mb: if has_any_pws {
            Some((webview_pws * 100.0).round() / 100.0)
        } else {
            None
        },
        total_private_working_set_mb: total_pws,
        processes,
    })
}

/// 切换窗口背景材质（支持 Tauri 原生 Acrylic、window-vibrancy Acrylic、纯色降级）
fn apply_backdrop_mode(window: &WebviewWindow, mode: &str) -> Result<String, SpikeError> {
    // 先清理已有效果，避免两种方案叠加导致渲染异常
    let _ = window.set_effects(None);
    let _ = window_vibrancy::clear_acrylic(window);
    let _ = window_vibrancy::clear_mica(window);

    match mode {
        "native_acrylic" => {
            let effects = EffectsBuilder::new()
                .effect(Effect::Acrylic)
                .state(EffectState::Active)
                .radius(12.0)
                .color(Color(20, 20, 24, 140))
                .build();
            window.set_effects(effects)?;
            Ok("已应用 Tauri v2 原生 Acrylic (set_effects)".to_string())
        }
        "vibrancy_acrylic" => {
            window_vibrancy::apply_acrylic(window, Some((20, 20, 24, 140)))
                .map_err(|err| SpikeError::Win32(format!("window-vibrancy apply_acrylic: {err}")))?;
            Ok("已应用 window-vibrancy Acrylic".to_string())
        }
        "solid_fallback" => Ok("已清除系统模糊材质，回退至纯色半透明降级".to_string()),
        other => Err(SpikeError::UnsupportedBackdropMode(other.to_string())),
    }
}

/// 获取系统环境信息命令
#[tauri::command]
fn get_env_info() -> EnvInfo {
    collect_env_info()
}

/// 切换材质命令
#[tauri::command]
fn set_backdrop_mode(
    window: WebviewWindow,
    state: State<'_, Arc<SpikeState>>,
    mode: String,
) -> Result<String, SpikeError> {
    let message = apply_backdrop_mode(&window, &mode)?;
    let mut current = state
        .current_mode
        .lock()
        .map_err(|_| SpikeError::StatePoisoned)?;
    *current = mode;
    Ok(message)
}

/// 采集当前内存快照命令
#[tauri::command]
fn measure_memory(label: Option<String>) -> Result<MemorySnapshot, SpikeError> {
    let snapshot_label = label.unwrap_or_else(|| "manual".to_string());
    take_memory_snapshot(&snapshot_label)
}

/// 前端在窗口显示后的 requestAnimationFrame 回调确认，用于精确计算呼出到首帧耗时
#[tauri::command]
fn report_first_frame(state: State<'_, Arc<SpikeState>>) -> Result<Option<f64>, SpikeError> {
    let mut wake_start_guard = state
        .wake_start
        .lock()
        .map_err(|_| SpikeError::StatePoisoned)?;
    if let Some(started_at) = wake_start_guard.take() {
        let elapsed_ms = (started_at.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
        let mut last_frame_guard = state
            .last_first_frame_ms
            .lock()
            .map_err(|_| SpikeError::StatePoisoned)?;
        *last_frame_guard = Some(elapsed_ms);
        return Ok(Some(elapsed_ms));
    }
    Ok(None)
}

/// 调用 WebView2 ICoreWebView2_19::SetMemoryUsageTargetLevel 调节隐藏/恢复时的内存目标
fn set_webview_memory_level(window: &WebviewWindow, low_memory: bool) -> (bool, String) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows_core_wv2::Interface as _;

    let level = if low_memory {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
    } else {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
    };
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

    let dispatch_res = window.with_webview(move |platform_webview| {
        let result = unsafe {
            platform_webview
                .controller()
                .CoreWebView2()
                .map_err(|err| format!("获取 ICoreWebView2 失败: {err}"))
                .and_then(|core| {
                    core.cast::<ICoreWebView2_19>()
                        .map_err(|err| format!("转换为 ICoreWebView2_19 失败: {err}"))
                })
                .and_then(|wv19| {
                    wv19.SetMemoryUsageTargetLevel(level)
                        .map_err(|err| format!("SetMemoryUsageTargetLevel 失败: {err}"))
                })
        };
        let _ = tx.send(result);
    });

    if let Err(err) = dispatch_res {
        return (false, format!("with_webview 调度失败: {err}"));
    }

    match rx.recv_timeout(Duration::from_millis(800)) {
        Ok(Ok(())) => {
            let label = if low_memory { "LOW" } else { "NORMAL" };
            (true, format!("已切换 WebView2 MemoryUsageTargetLevel = {label}"))
        }
        Ok(Err(msg)) => (false, msg),
        Err(_) => (false, "等待 WebView2 UI 线程返回超时".to_string()),
    }
}

/// 执行“隐藏 3 秒 → 唤醒并测首帧延迟”基准
fn perform_hide_wake(
    window: &WebviewWindow,
    state: &Arc<SpikeState>,
    use_low_memory: bool,
) -> Result<HideWakeResult, SpikeError> {
    let label_prefix = if use_low_memory { "low_mem" } else { "normal" };
    let before_hide = take_memory_snapshot(&format!("{label_prefix}_before_hide"))?;

    window.hide()?;
    let (low_memory_applied, low_memory_note) = if use_low_memory {
        set_webview_memory_level(window, true)
    } else {
        (false, "普通隐藏模式（未调用降内存接口）".to_string())
    };

    // 留出 3 秒供系统与 WebView2 回收工作集
    std::thread::sleep(Duration::from_secs(3));
    let while_hidden = take_memory_snapshot(&format!("{label_prefix}_hidden_3s"))?;

    // 清空上次首帧耗时并记录唤醒起点
    {
        let mut wake_guard = state
            .wake_start
            .lock()
            .map_err(|_| SpikeError::StatePoisoned)?;
        *wake_guard = Some(Instant::now());
        let mut last_frame_guard = state
            .last_first_frame_ms
            .lock()
            .map_err(|_| SpikeError::StatePoisoned)?;
        *last_frame_guard = None;
    }

    let show_started = Instant::now();
    if use_low_memory && low_memory_applied {
        let _ = set_webview_memory_level(window, false);
    }
    window.show()?;
    let _ = window.set_focus();
    let show_call_ms = (show_started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;

    // 通知前端立刻安排 requestAnimationFrame 确认首帧可见
    let _ = window.emit("spike-measure-frame", ());

    // 最多等待 1.5 秒接收前端首帧确认
    let mut first_frame_ms = None;
    for _ in 0..75 {
        std::thread::sleep(Duration::from_millis(20));
        if let Ok(guard) = state.last_first_frame_ms.lock() {
            if let Some(value) = *guard {
                first_frame_ms = Some(value);
                break;
            }
        }
    }

    std::thread::sleep(Duration::from_millis(300));
    let after_wake = take_memory_snapshot(&format!("{label_prefix}_after_wake"))?;

    Ok(HideWakeResult {
        use_low_memory,
        low_memory_applied,
        low_memory_note,
        before_hide,
        while_hidden,
        after_wake,
        show_call_ms,
        first_frame_ms,
    })
}

/// 手动触发隐藏-唤醒测试命令
#[tauri::command]
async fn run_hide_wake_benchmark(
    app: AppHandle,
    state: State<'_, Arc<SpikeState>>,
    use_low_memory: bool,
) -> Result<HideWakeResult, SpikeError> {
    let window = app
        .get_webview_window("main")
        .ok_or(SpikeError::MainWindowNotFound)?;
    let shared_state = Arc::clone(&state);
    tauri::async_runtime::spawn_blocking(move || {
        perform_hide_wake(&window, &shared_state, use_low_memory)
    })
    .await
    .map_err(|err| SpikeError::Win32(format!("基准线程异常: {err}")))?
}

/// 前端通知模拟卡片渲染完成
#[tauri::command]
fn ack_cards_rendered(state: State<'_, Arc<SpikeState>>) -> Result<(), SpikeError> {
    let mut guard = state
        .cards_ready
        .lock()
        .map_err(|_| SpikeError::StatePoisoned)?;
    *guard = true;
    Ok(())
}

/// 计算基准报告输出路径（spikes/spike-window-mem/benchmark.json）
fn resolve_benchmark_output_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(|parent| parent.join("benchmark.json"))
        .unwrap_or_else(|| PathBuf::from("benchmark.json"))
}

/// 构建系统托盘菜单
fn setup_tray(app: &AppHandle) -> Result<(), SpikeError> {
    let show_item = MenuItemBuilder::with_id("show", "显示窗口").build(app)?;
    let hide_item = MenuItemBuilder::with_id("hide", "隐藏窗口").build(app)?;
    let quit_item = MenuItemBuilder::with_id("quit", "退出 Spike 0.1").build(app)?;
    let menu = MenuBuilder::new(app)
        .items(&[&show_item, &hide_item, &quit_item])
        .build()?;

    let mut tray_builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("ShelfClip Spike 0.1")
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "show" => {
                if let Some(window) = app_handle.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            "hide" => {
                if let Some(window) = app_handle.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            "quit" => {
                app_handle.exit(0);
            }
            _ => {}
        });

    if let Some(icon) = app.default_window_icon() {
        tray_builder = tray_builder.icon(icon.clone());
    }
    let _ = tray_builder.build(app)?;
    Ok(())
}

/// 启动自动化基准并写出 JSON 报告
fn spawn_auto_benchmark(app: AppHandle, state: Arc<SpikeState>) {
    std::thread::spawn(move || {
        // 等待 WebView2 初始化并渲染首帧
        std::thread::sleep(Duration::from_secs(2));
        let Some(window) = app.get_webview_window("main") else {
            return;
        };

        let env = collect_env_info();
        let mut backdrop_results = Vec::new();

        for mode in ["native_acrylic", "vibrancy_acrylic", "solid_fallback"] {
            let result = match apply_backdrop_mode(&window, mode) {
                Ok(message) => BackdropSwitchResult {
                    mode: mode.to_string(),
                    ok: true,
                    message,
                },
                Err(err) => BackdropSwitchResult {
                    mode: mode.to_string(),
                    ok: false,
                    message: err.to_string(),
                },
            };
            backdrop_results.push(result);
            std::thread::sleep(Duration::from_millis(400));
        }

        // 默认回到原生 Acrylic 进行内存实测
        let _ = apply_backdrop_mode(&window, "native_acrylic");
        std::thread::sleep(Duration::from_secs(1));
        let visible_empty_mem = match take_memory_snapshot("visible_empty") {
            Ok(snap) => snap,
            Err(_) => return,
        };

        // 通知前端渲染 30 条模拟卡片
        if let Ok(mut guard) = state.cards_ready.lock() {
            *guard = false;
        }
        let _ = window.emit("spike-render-cards", 30usize);
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(50));
            if let Ok(guard) = state.cards_ready.lock() {
                if *guard {
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
        let visible_30_cards_mem = match take_memory_snapshot("visible_30_cards") {
            Ok(snap) => snap,
            Err(_) => return,
        };

        let hide_wake_normal = match perform_hide_wake(&window, &state, false) {
            Ok(res) => res,
            Err(_) => return,
        };
        let hide_wake_low_mem = match perform_hide_wake(&window, &state, true) {
            Ok(res) => res,
            Err(_) => return,
        };

        let report = AutoBenchmarkReport {
            env,
            backdrop_results,
            visible_empty_mem,
            visible_30_cards_mem,
            hide_wake_normal,
            hide_wake_low_mem,
        };

        let output_path = resolve_benchmark_output_path();
        if let Ok(json_text) = serde_json::to_string_pretty(&report) {
            let _ = std::fs::write(&output_path, json_text);
        }
        let _ = window.emit("spike-auto-done", output_path.to_string_lossy().to_string());
    });
}

/// 应用主入口
pub fn run() {
    let state = Arc::new(SpikeState::default());
    let auto_bench = std::env::args().any(|arg| arg == "--auto-bench");
    let setup_state = Arc::clone(&state);

    let result = tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            let _ = setup_tray(app.handle());
            if let Some(window) = app.get_webview_window("main") {
                // 启动时默认应用 Tauri v2 原生 Acrylic（若系统关闭透明效果则降级）
                let env = collect_env_info();
                let initial_mode = if env.transparency_enabled {
                    "native_acrylic"
                } else {
                    "solid_fallback"
                };
                let _ = apply_backdrop_mode(&window, initial_mode);
            }
            if auto_bench {
                spawn_auto_benchmark(app.handle().clone(), Arc::clone(&setup_state));
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_env_info,
            set_backdrop_mode,
            measure_memory,
            report_first_frame,
            run_hide_wake_benchmark,
            ack_cards_rendered,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = result {
        eprintln!("Spike 0.1 运行失败: {err}");
    }
}
