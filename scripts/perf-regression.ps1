<#
.SYNOPSIS
    ShelfClip 自动化性能回归脚本（冷启动、面板呼出延迟、专用工作集内存、NSIS 安装包体积）。
.DESCRIPTION
    依据规格书 §1.5 / §9 Phase 5 / §10.3，启动 Release 版 shelfclip.exe 的 --perf-probe 模式，
    通过 K32GetProcessMemoryInfo（PROCESS_MEMORY_COUNTERS_EX2）采样主进程及全部 WebView2 子进程的
    专用工作集（PrivateWorkingSetSize），与验收阈值对比并输出表格与 JSON 报告。
    兼容 Windows PowerShell 5.1。
#>
param(
    [string]$ExePath = "src-tauri\target\release\shelfclip.exe",
    [string]$NsisDir = "src-tauri\target\release\bundle\nsis",
    [string]$OutputJson = ""
)

$ErrorActionPreference = "Stop"

# 定义验收阈值（来源：规格书 §1.5 / §9 Phase 5）
$ThresholdInstallerMb = 10.0
$ThresholdStartupMs = 1000
$ThresholdShowMs = 150
$ThresholdHiddenRustMb = 30.0
$ThresholdVisibleTotalMb = 150.0

# 注册 P/Invoke，读取等价任务管理器“详细信息 -> 内存（专用工作集）”的 PrivateWorkingSetSize
$NativeTypeSource = @"
using System;
using System.Runtime.InteropServices;

public static class ShelfClipPerfNative {
    private const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;

    [StructLayout(LayoutKind.Sequential)]
    public struct PROCESS_MEMORY_COUNTERS_EX2 {
        public uint cb;
        public uint PageFaultCount;
        public UIntPtr PeakWorkingSetSize;
        public UIntPtr WorkingSetSize;
        public UIntPtr QuotaPeakPagedPoolUsage;
        public UIntPtr QuotaPagedPoolUsage;
        public UIntPtr QuotaPeakNonPagedPoolUsage;
        public UIntPtr QuotaNonPagedPoolUsage;
        public UIntPtr PagefileUsage;
        public UIntPtr PeakPagefileUsage;
        public UIntPtr PrivateUsage;
        public UIntPtr PrivateWorkingSetSize;
        public ulong SharedCommitUsage;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint desiredAccess, bool inheritHandle, int processId);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr handle);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool K32GetProcessMemoryInfo(
        IntPtr process,
        out PROCESS_MEMORY_COUNTERS_EX2 counters,
        uint cb
    );

    /// 返回指定 PID 的专用工作集字节数；若系统不支持或权限不足则返回 -1
    public static long GetPrivateWorkingSetBytes(int pid) {
        IntPtr handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        if (handle == IntPtr.Zero) {
            return -1;
        }
        try {
            PROCESS_MEMORY_COUNTERS_EX2 counters = new PROCESS_MEMORY_COUNTERS_EX2();
            counters.cb = (uint)Marshal.SizeOf(typeof(PROCESS_MEMORY_COUNTERS_EX2));
            if (K32GetProcessMemoryInfo(handle, out counters, counters.cb)) {
                return (long)counters.PrivateWorkingSetSize.ToUInt64();
            }
            return -1;
        } finally {
            CloseHandle(handle);
        }
    }
}
"@

if (-not ("ShelfClipPerfNative" -as [type])) {
    Add-Type -TypeDefinition $NativeTypeSource -Language CSharp
}

# 读取单个进程的专用工作集字节数（失败时回退到 WorkingSet64 并标注来源）
function Get-SingleProcessMemoryInfo {
    param([int]$ProcessId)

    $privateBytes = [ShelfClipPerfNative]::GetPrivateWorkingSetBytes($ProcessId)
    if ($privateBytes -ge 0) {
        return [pscustomobject]@{
            Bytes  = $privateBytes
            Source = "PrivateWorkingSet"
        }
    }

    try {
        $proc = Get-Process -Id $ProcessId -ErrorAction Stop
        return [pscustomobject]@{
            Bytes  = [int64]$proc.WorkingSet64
            Source = "WorkingSet64Fallback"
        }
    } catch {
        return $null
    }
}

# 通过父 PID 广度优先遍历，统计主进程及其全部 WebView2 后代进程内存
function Get-ProcessTreeMemorySnapshot {
    param([int]$RootPid)

    $allProcesses = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name
    $childrenByParent = @{}
    $nameByPid = @{}
    foreach ($entry in $allProcesses) {
        $pidVal = [int]$entry.ProcessId
        $parentVal = [int]$entry.ParentProcessId
        $nameByPid[$pidVal] = [string]$entry.Name
        if (-not $childrenByParent.ContainsKey($parentVal)) {
            $childrenByParent[$parentVal] = New-Object System.Collections.Generic.List[int]
        }
        $childrenByParent[$parentVal].Add($pidVal)
    }

    $visited = New-Object "System.Collections.Generic.HashSet[int]"
    $queue = New-Object "System.Collections.Generic.Queue[int]"
    $queue.Enqueue($RootPid)
    [void]$visited.Add($RootPid)

    $rustBytes = [int64]0
    $webviewBytes = [int64]0
    $otherBytes = [int64]0
    $webviewCount = 0
    $metricSource = "PrivateWorkingSet"
    $details = New-Object System.Collections.Generic.List[object]

    while ($queue.Count -gt 0) {
        $currentPid = $queue.Dequeue()
        if ($childrenByParent.ContainsKey($currentPid)) {
            foreach ($childPid in $childrenByParent[$currentPid]) {
                if ($visited.Add($childPid)) {
                    $queue.Enqueue($childPid)
                }
            }
        }

        $memInfo = Get-SingleProcessMemoryInfo -ProcessId $currentPid
        if ($null -eq $memInfo) {
            continue
        }
        if ($memInfo.Source -ne "PrivateWorkingSet") {
            $metricSource = $memInfo.Source
        }

        $procName = ""
        if ($nameByPid.ContainsKey($currentPid)) {
            $procName = $nameByPid[$currentPid]
        }
        $mb = [math]::Round($memInfo.Bytes / 1MB, 2)
        if ($currentPid -eq $RootPid) {
            $rustBytes += $memInfo.Bytes
        } elseif ($procName -like "*webview2*") {
            $webviewBytes += $memInfo.Bytes
            $webviewCount += 1
        } else {
            $otherBytes += $memInfo.Bytes
        }

        $details.Add([pscustomobject]@{
            pid    = $currentPid
            name   = $procName
            mem_mb = $mb
            source = $memInfo.Source
        })
    }

    $totalBytes = $rustBytes + $webviewBytes + $otherBytes
    return [pscustomobject]@{
        rust_mb       = [math]::Round($rustBytes / 1MB, 2)
        webview_mb    = [math]::Round($webviewBytes / 1MB, 2)
        other_mb      = [math]::Round($otherBytes / 1MB, 2)
        total_mb      = [math]::Round($totalBytes / 1MB, 2)
        webview_count = $webviewCount
        metric_source = $metricSource
        processes     = $details
    }
}

# 轮询探针输出 JSON，防止写入瞬间发生读取冲突
function Read-ProbeJsonSafe {
    param([string]$ProbePath)

    if (-not (Test-Path -LiteralPath $ProbePath)) {
        return $null
    }
    try {
        $raw = Get-Content -LiteralPath $ProbePath -Raw -Encoding UTF8 -ErrorAction Stop
        if ([string]::IsNullOrWhiteSpace($raw)) {
            return $null
        }
        return ($raw | ConvertFrom-Json)
    } catch {
        return $null
    }
}

function Wait-ProbeStage {
    param(
        [string]$ProbePath,
        [string[]]$TargetStages,
        [int]$TimeoutSeconds = 20
    )

    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $data = Read-ProbeJsonSafe -ProbePath $ProbePath
        if ($null -ne $data -and ($TargetStages -contains [string]$data.stage)) {
            return $data
        }
        Start-Sleep -Milliseconds 100
    }
    throw "等待探针阶段超时：$($TargetStages -join ', ')"
}

$resolvedExe = (Resolve-Path -LiteralPath $ExePath).Path
if (-not (Test-Path -LiteralPath $resolvedExe)) {
    throw "未找到可执行文件：$ExePath"
}

# 检查是否已有正在运行的 shelfclip 进程，避免单实例机制转发后探针进程直接退出
$existing = Get-Process -Name "shelfclip" -ErrorAction SilentlyContinue
if ($existing) {
    throw "检测到已有 shelfclip 进程正在运行（PID: $($existing.Id -join ', ')），请先退出后再执行回归测试。"
}

# 读取标准 NSIS 安装包体积
$installerFile = $null
$installerMb = $null
$installerBytes = $null
if (Test-Path -LiteralPath $NsisDir) {
    $installerFile = Get-ChildItem -LiteralPath $NsisDir -Filter "*-setup.exe" |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if ($null -ne $installerFile) {
        $installerBytes = [int64]$installerFile.Length
        $installerMb = [math]::Round($installerBytes / 1MB, 2)
    }
}

$probeTempPath = Join-Path $env:TEMP ("shelfclip_perf_probe_" + [guid]::NewGuid().ToString("N") + ".json")
$startedProc = $null

try {
    $argList = @("--perf-probe", "--perf-out", $probeTempPath)
    $startedProc = Start-Process -FilePath $resolvedExe -ArgumentList $argList -PassThru

    # 阶段 1：隐藏态稳定后采样
    $stage1 = Wait-ProbeStage -ProbePath $probeTempPath -TargetStages @("hidden_ready", "panel_visible", "completed") -TimeoutSeconds 20
    $rootPid = [int]$stage1.pid
    Start-Sleep -Milliseconds 1200
    $hiddenMem = Get-ProcessTreeMemorySnapshot -RootPid $rootPid

    # 阶段 2：显示态稳定后采样
    $stage2 = Wait-ProbeStage -ProbePath $probeTempPath -TargetStages @("panel_visible", "completed") -TimeoutSeconds 20
    Start-Sleep -Milliseconds 1200
    $visibleMem = Get-ProcessTreeMemorySnapshot -RootPid $rootPid

    # 阶段 3：二次隐藏恢复态采样
    $stage3 = Wait-ProbeStage -ProbePath $probeTempPath -TargetStages @("completed") -TimeoutSeconds 20
    $rehiddenMem = Get-ProcessTreeMemorySnapshot -RootPid $rootPid

    # 等待进程自行优雅退出
    if (-not $startedProc.WaitForExit(15000)) {
        Write-Warning "探针进程未在 15s 内自动退出，执行强制清理。"
        Stop-Process -Id $startedProc.Id -Force -ErrorAction SilentlyContinue
    }
    $exitCode = $startedProc.ExitCode
} finally {
    if ($null -ne $startedProc -and -not $startedProc.HasExited) {
        Stop-Process -Id $startedProc.Id -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $probeTempPath) {
        Remove-Item -LiteralPath $probeTempPath -Force -ErrorAction SilentlyContinue
    }
}

# 汇总各指标通过状态
$checks = New-Object System.Collections.Generic.List[object]

function Add-Check {
    param(
        [string]$Name,
        [string]$Actual,
        [string]$Target,
        [bool]$Passed
    )
    $status = if ($Passed) { "PASS" } else { "FAIL" }
    $checks.Add([pscustomobject]@{
        metric = $Name
        actual = $Actual
        target = $Target
        status = $status
    })
}

if ($null -ne $installerMb) {
    Add-Check -Name "NSIS 标准安装包体积" -Actual ("{0:N2} MB ({1} B)" -f $installerMb, $installerBytes) -Target ("<= {0:N1} MB" -f $ThresholdInstallerMb) -Passed ($installerMb -le $ThresholdInstallerMb)
} else {
    Add-Check -Name "NSIS 标准安装包体积" -Actual "未找到安装包" -Target ("<= {0:N1} MB" -f $ThresholdInstallerMb) -Passed $false
}

Add-Check -Name "冷启动到托盘就绪" -Actual ("{0} ms" -f $stage3.startup_ready_ms) -Target ("<= {0} ms" -f $ThresholdStartupMs) -Passed ([double]$stage3.startup_ready_ms -le $ThresholdStartupMs)
Add-Check -Name "面板首次呼出耗时" -Actual ("{0} ms" -f $stage3.first_show_ms) -Target ("<= {0} ms" -f $ThresholdShowMs) -Passed ([double]$stage3.first_show_ms -le $ThresholdShowMs)
Add-Check -Name "面板热呼出耗时" -Actual ("{0} ms" -f $stage3.warm_show_ms) -Target ("<= {0} ms" -f $ThresholdShowMs) -Passed ([double]$stage3.warm_show_ms -le $ThresholdShowMs)
Add-Check -Name "隐藏态 Rust 主进程专用工作集" -Actual ("{0:N2} MB ({1})" -f $hiddenMem.rust_mb, $hiddenMem.metric_source) -Target ("<= {0:N1} MB" -f $ThresholdHiddenRustMb) -Passed ($hiddenMem.rust_mb -le $ThresholdHiddenRustMb)
Add-Check -Name "显示态总专用工作集(Rust+WebView2)" -Actual ("{0:N2} MB (Rust {1:N2} + WV2 {2:N2}, {3} 子进程)" -f $visibleMem.total_mb, $visibleMem.rust_mb, $visibleMem.webview_mb, $visibleMem.webview_count) -Target ("<= {0:N1} MB" -f $ThresholdVisibleTotalMb) -Passed ($visibleMem.total_mb -le $ThresholdVisibleTotalMb)

$exeFile = Get-Item -LiteralPath $resolvedExe
$report = [pscustomobject]@{
    timestamp        = (Get-Date).ToString("yyyy-MM-ddTHH:mm:ssK")
    exe_path         = $resolvedExe
    exe_size_bytes   = [int64]$exeFile.Length
    exe_size_mb      = [math]::Round($exeFile.Length / 1MB, 2)
    installer_path   = if ($null -ne $installerFile) { $installerFile.FullName } else { $null }
    installer_bytes  = $installerBytes
    installer_mb     = $installerMb
    probe            = $stage3
    exit_code        = $exitCode
    memory_hidden    = $hiddenMem
    memory_visible   = $visibleMem
    memory_rehidden  = $rehiddenMem
    checks           = $checks
}

Write-Host ""
Write-Host "=== ShelfClip 性能回归测试报告 ===" -ForegroundColor Cyan
Write-Host ("OS Build: {0} | Win11: {1} | Backdrop: {2} | Hotkeys OK: {3}" -f $stage3.os_build, $stage3.is_windows_11, $stage3.backdrop, $stage3.ok_hotkeys)
Write-Host ("Release EXE: {0:N2} MB | Exit Code: {1}" -f $report.exe_size_mb, $exitCode)
$checks | Format-Table -AutoSize
Write-Host ("隐藏态明细: Rust {0:N2} MB | WebView2 {1:N2} MB ({2} 进程) | 合计 {3:N2} MB" -f $hiddenMem.rust_mb, $hiddenMem.webview_mb, $hiddenMem.webview_count, $hiddenMem.total_mb)
Write-Host ("显示态明细: Rust {0:N2} MB | WebView2 {1:N2} MB ({2} 进程) | 合计 {3:N2} MB" -f $visibleMem.rust_mb, $visibleMem.webview_mb, $visibleMem.webview_count, $visibleMem.total_mb)
Write-Host ("二次隐藏态: Rust {0:N2} MB | WebView2 {1:N2} MB ({2} 进程) | 合计 {3:N2} MB" -f $rehiddenMem.rust_mb, $rehiddenMem.webview_mb, $rehiddenMem.webview_count, $rehiddenMem.total_mb)

$jsonText = $report | ConvertTo-Json -Depth 6
if (-not [string]::IsNullOrWhiteSpace($OutputJson)) {
    $parentDir = Split-Path -Parent $OutputJson
    if (-not [string]::IsNullOrWhiteSpace($parentDir) -and -not (Test-Path -LiteralPath $parentDir)) {
        New-Item -ItemType Directory -Path $parentDir -Force | Out-Null
    }
    Set-Content -LiteralPath $OutputJson -Value $jsonText -Encoding UTF8
    Write-Host ("已保存 JSON 报告：{0}" -f $OutputJson)
}

Write-Host ""
Write-Host "--- JSON_SUMMARY_BEGIN ---"
Write-Host $jsonText
Write-Host "--- JSON_SUMMARY_END ---"

$failedCount = @($checks | Where-Object { $_.status -eq "FAIL" }).Count
if ($failedCount -gt 0) {
    Write-Warning ("存在 {0} 项指标未达阈值，请核查以上数据。" -f $failedCount)
    exit 1
}
exit 0
