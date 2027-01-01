//! 目标窗口捕获与 UIPI（管理员权限隔离）检测模块

use serde::{Deserialize, Serialize};
use std::path::Path;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
};

/// 捕获的目标窗口元信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetWindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub window_title: String,
    pub self_elevated: bool,
    pub target_elevated: bool,
    pub uipi_blocked: bool,
    pub probe_note: String,
}

/// UIPI 探测验证报告（对比自身进程与系统高权限/受保护进程）
#[derive(Debug, Clone, Serialize)]
pub struct UipiProbeReport {
    pub self_pid: u32,
    pub self_elevated: bool,
    pub self_check_blocked: bool,
    pub protected_process_name: Option<String>,
    pub protected_pid: Option<u32>,
    pub protected_detected_elevated: Option<bool>,
    pub protected_check_blocked: Option<bool>,
    pub protected_note: String,
}

/// 计算是否会受 UIPI 限制（非提权进程无法向提权进程注入 SendInput）
pub fn compute_uipi_blocked(self_elevated: bool, target_elevated: bool) -> bool {
    target_elevated && !self_elevated
}

/// 查询当前进程自身是否以管理员权限运行
pub fn is_current_process_elevated() -> bool {
    unsafe {
        let process_handle = GetCurrentProcess();
        read_process_elevation(process_handle).unwrap_or(false)
    }
}

/// 从已打开的进程句柄读取 TokenElevation 标志
unsafe fn read_process_elevation(process_handle: HANDLE) -> Option<bool> {
    let mut token_handle = HANDLE::default();
    if OpenProcessToken(process_handle, TOKEN_QUERY, &mut token_handle).is_err() {
        return None;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned_len = 0u32;
    let query_ok = GetTokenInformation(
        token_handle,
        TokenElevation,
        Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
        std::mem::size_of::<TOKEN_ELEVATION>() as u32,
        &mut returned_len,
    )
    .is_ok();
    let _ = CloseHandle(token_handle);
    if query_ok {
        Some(elevation.TokenIsElevated != 0)
    } else {
        None
    }
}

/// 读取进程可执行文件名与提权状态；若权限不足无法查询，则保守判定为高权限进程
pub fn inspect_process_privilege(pid: u32) -> (String, bool, String) {
    if pid == 0 {
        return ("unknown".to_string(), false, "PID 为 0".to_string());
    }
    unsafe {
        let open_res = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        let Ok(process_handle) = open_res else {
            return (
                format!("pid:{pid}"),
                true,
                "OpenProcess 被拒绝，保守判定为高权限/受保护进程".to_string(),
            );
        };

        // 读取进程镜像路径并提取文件名
        let mut path_buf = vec![0u16; 1024];
        let mut path_len = path_buf.len() as u32;
        let process_name = if QueryFullProcessImageNameW(
            process_handle,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut path_len,
        )
        .is_ok()
        {
            let full_path = String::from_utf16_lossy(&path_buf[..path_len as usize]);
            Path::new(&full_path)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or(full_path)
        } else {
            format!("pid:{pid}")
        };

        let elevated_opt = read_process_elevation(process_handle);
        let _ = CloseHandle(process_handle);

        match elevated_opt {
            Some(is_elevated) => (
                process_name,
                is_elevated,
                if is_elevated {
                    "已确认目标进程处于管理员提权状态".to_string()
                } else {
                    "目标进程为普通权限".to_string()
                },
            ),
            None => (
                process_name,
                true,
                "OpenProcessToken/GetTokenInformation 被拒绝，保守判定为高权限进程".to_string(),
            ),
        }
    }
}

/// 读取指定窗口句柄的标题文本
pub fn read_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

/// 获取指定窗口所属 PID
pub fn get_window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

/// 根据 HWND 组装完整的目标窗口信息（排除自身进程时由调用方决定）
pub fn inspect_window_target(hwnd: HWND) -> Option<TargetWindowInfo> {
    if hwnd.0.is_null() {
        return None;
    }
    let pid = get_window_pid(hwnd);
    let self_elevated = is_current_process_elevated();
    let (process_name, target_elevated, probe_note) = inspect_process_privilege(pid);
    let uipi_blocked = compute_uipi_blocked(self_elevated, target_elevated);
    let window_title = read_window_title(hwnd);

    Some(TargetWindowInfo {
        hwnd: hwnd.0 as isize,
        pid,
        process_name,
        window_title,
        self_elevated,
        target_elevated,
        uipi_blocked,
        probe_note,
    })
}

/// 捕获当前前台窗口信息
pub fn capture_foreground_target() -> Option<TargetWindowInfo> {
    let hwnd = unsafe { GetForegroundWindow() };
    inspect_window_target(hwnd)
}

/// 自动探测自身进程与一个系统高权限/受保护进程，用于验证 UIPI 检测逻辑
pub fn probe_uipi_on_protected_process() -> UipiProbeReport {
    let self_pid = std::process::id();
    let self_elevated = is_current_process_elevated();
    let self_check_blocked = compute_uipi_blocked(self_elevated, self_elevated);

    let candidates = ["winlogon.exe", "services.exe", "lsass.exe", "csrss.exe"];
    let mut found: Option<(u32, String)> = None;

    unsafe {
        if let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            if Process32FirstW(snapshot, &mut entry).is_ok() {
                loop {
                    let end = entry
                        .szExeFile
                        .iter()
                        .position(|&ch| ch == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let exe_name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                    if candidates
                        .iter()
                        .any(|cand| exe_name.eq_ignore_ascii_case(cand))
                    {
                        found = Some((entry.th32ProcessID, exe_name));
                        break;
                    }
                    if Process32NextW(snapshot, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snapshot);
        }
    }

    if let Some((pid, exe_name)) = found {
        let (_, detected_elevated, note) = inspect_process_privilege(pid);
        let blocked = compute_uipi_blocked(self_elevated, detected_elevated);
        UipiProbeReport {
            self_pid,
            self_elevated,
            self_check_blocked,
            protected_process_name: Some(exe_name),
            protected_pid: Some(pid),
            protected_detected_elevated: Some(detected_elevated),
            protected_check_blocked: Some(blocked),
            protected_note: note,
        }
    } else {
        UipiProbeReport {
            self_pid,
            self_elevated,
            self_check_blocked,
            protected_process_name: None,
            protected_pid: None,
            protected_detected_elevated: None,
            protected_check_blocked: None,
            protected_note: "未在进程快照中找到候选系统受保护进程".to_string(),
        }
    }
}
