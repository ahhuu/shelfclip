# ShelfClip Phase 0 技术验证（Spike）总结报告

> 测试日期：2026-12-30 ～ 2026-12-31
> 测试环境：**Windows 11 26H2**（Build `26300.10251`，x64）｜主显示器 `\\.\DISPLAY5`（`2560×1440`，SDR，`400 nits`）
> 工具链：`node v24.12.0`｜`rustc/cargo 1.97.1`（`stable-x86_64-pc-windows-msvc`）｜VS Build Tools 2022 `17.14.47`｜WebView2 `159.0.4402.78`｜`tauri 2.13.1`｜`windows 0.58.0`
> 原始数据：`spikes/spike-window-mem/benchmark.json`、`spikes/spike-paste/benchmark.json`、`spikes/spike-capture/benchmark.json`、`spikes/spike-clipboard/benchmark.json`

---

## 0. 总体结论

4 个核心技术风险原型均已完成 Release 编译、单元测试与自动化实测，**全部核心指标达标，可进入 Phase 1 正式开发**。

| 子任务 | 验证目标 | 结果 | 关键产出 |
|---|---|---|---|
| **0.1 `spike-window-mem`** | 透明无边框窗口、Acrylic 材质、专用工作集内存、唤醒延迟、WebView2 降内存 | ✅ 通过 | Rust 主进程 **4.50 MB**；显示态 30 卡合计 **84.20 MB**；`LOW` 模式隐藏降至 **68.83 MB**；唤醒首帧 **21.59 ms** |
| **0.2 `spike-paste`** | `Alt+Shift+V` 注册、UIPI 隔离检测、焦点归还与无感粘贴 | ✅ 通过 | 热键无冲突；UIPI 检测可靠；激活式与 `WS_EX_NOACTIVATE` 跨进程成功率均 **100%** |
| **0.3 `spike-capture`** | WGC 单帧静默抓拍、去黄框、受保护窗口、纯黑检测、HDR、缩略图格式对比 | ✅ 通过 | 直调 `windows` 仅 **0.78 MB**；2K 全屏抓拍 **180.85 ms** 且焦点不变；`GetWindowDisplayAffinity` **0 ms** 拦截受保护窗；缩略图锁定 **JPEG (q=82)** |
| **0.4 `spike-clipboard`** | 双线程监听、排除标记、50 次防回环、多格式读取、占用退避重试、延迟渲染 | ✅ 通过 | **5/5 全部通过**；50 次自写 **0 次误触发**；`CF_HDROP`/HTML/PNG/文本完整解析；占用重试与 `WM_RENDERFORMAT` 均成功 |

---

## 1. 分项实测数据

### 1.1 子任务 0.1：窗口材质、内存与唤醒延迟

* 产物大小：Release `9.13 MB`（未裁剪符号/未开 LTO）。
* 统计口径：对齐规格书 §10.3 的**专用工作集（Private Working Set）**，由 `PROCESS_MEMORY_COUNTERS_EX2` 直读（零子进程开销）。

| 场景 | Rust 主进程 | WebView2 (6 进程) | 合计（专用工作集） | 目标上限 | 判定 |
|---|---:|---:|---:|---:|---|
| 显示态 · 空页面 | 4.50 MB | 74.66 MB | **79.16 MB** | ≤ 150 MB | ✅ |
| 显示态 · 30 张模拟卡片 | 4.50 MB | 79.70 MB | **84.20 MB** | ≤ 150 MB | ✅ |
| 隐藏 3s · 普通模式 | 4.52 MB | 76.73 MB | **81.25 MB** | Rust ≤ 30 MB | ✅ |
| 隐藏 3s · `LOW` 内存模式 | 4.52 MB | **64.31 MB** | **68.83 MB** | Rust ≤ 30 MB | ✅ |

* **WebView2 `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)`**：确认 `tauri 2.13.1` 依赖的 `webview2-com 0.39.1`（配套 `windows-core 0.62.2`）已原生暴露该接口；实测渲染子进程专用 WS 从 `13.83 MB` 压至 `1.12 MB`，总专用 WS 下降 **13.68 MB（-16.6%）**。
* **唤醒到首帧可见耗时**：普通模式 `21.51 ms`（`show()` `0.07 ms`）；`LOW` 内存模式 `21.59 ms`（`show()` `1.12 ms`），远优于 `≤ 150 ms` 目标。
* **材质与环境探测**：`native_acrylic` / `vibrancy_acrylic` / `solid_fallback` 接口均返回成功。注意本机 `HKCU\...\Personalize\EnableTransparency = 0`（系统“透明效果”关闭），且 Win11 注册表 `ProductName` 仍显示 `"Windows 10 Home China"`。

### 1.2 子任务 0.2：全局热键、UIPI 与无感粘贴

* 产物大小：Release `9.30 MB`；单元测试：`3/3` 通过。
* 热键注册：`Alt+Shift+V` 注册成功，无冲突。
* UIPI 探测：自身普通进程 `elevated=false, blocked=false`；受保护系统进程 `csrss.exe (PID 1728)` 被 `OpenProcess` 拒绝，保守判定为 `elevated=true, blocked=true`。

| 测试组 | 模式 | 延迟 | 轮数 | 成功率 | 平均焦点归还 | 平均总耗时 | 显示抢焦点次数 |
|---|---|---:|---:|---:|---:|---:|---:|
| `mode1_50ms` | 激活式 | 50 ms | 10 | **100%** | 7.49 ms | 62.63 ms | — |
| `mode2_50ms` | `WS_EX_NOACTIVATE` | 50 ms | 10 | **100%** | **0.00 ms** | 54.99 ms | **0** |
| `sweep_0ms` | 激活式 | 0 ms | 5 | **100%** | 10.40 ms | 13.87 ms | — |
| `sweep_20ms` | 激活式 | 20 ms | 5 | **100%** | 8.40 ms | 32.38 ms | — |
| `sweep_50ms` | 激活式 | 50 ms | 5 | **100%** | 4.13 ms | 59.38 ms | — |

### 1.3 子任务 0.3：WGC 静默抓拍、受保护窗与缩略图

* 产物大小：Release `0.78 MB`（直调 `windows 0.58`，零额外三方封装）；单元测试：`2/2` 通过。

| 场景 | 结果 | 分辨率 | 耗时 | 去黄框 | 前台 HWND 未变 | `DisplayAffinity` | 关键结论 |
|---|---|---|---:|---|---|---|---|
| 普通彩色窗口 | ✅ 成功 | `626×393` | 236.72 ms | ✅ | ✅ | `0` | 非纯黑（`mean_luma=137.47`） |
| 受保护窗口（`WDA_EXCLUDEFROMCAPTURE`） | ✅ 拦截 | — | **0.00 ms** | — | ✅ | **`17` (`0x11`)** | 未预检时 WGC **不派发帧直接 3000ms 超时**；预检后毫秒级拦截 |
| 主显示器全屏 | ✅ 成功 | `2560×1440` | 180.85 ms | ✅ | ✅ | — | 硬件 D3D11，非纯黑 |

**缩略图格式对比（`2560×1440` 原图 PNG `915.08 KB` / `11.90 ms`，缩放 `8.14 ms` → `360×203`）：**

| 缩略图格式 | 编码耗时 | 文件体积 | 对比 |
|---|---:|---:|---|
| **JPEG (`q=82`)** | 1.35 ms | **13.37 KB** | 推荐（体积仅为无损 WebP 的 **46%**） |
| 无损 WebP | 0.37 ms | 29.27 KB | 体积大 2.19×，需额外引入 `image-webp` |

### 1.4 子任务 0.4：双线程剪贴板监听原型

* 产物大小：Release `0.43 MB`；单元测试：`3/3` 通过。

| 测试项 | 实测结果 | 判定 |
|---|---|---|
| 排除格式识别 | `ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory=0`、`Clipboard Viewer Ignore` 全部跳过；`CanIncludeInClipboardHistory=1` 正常采集 | ✅ |
| 连续 50 次自写防回环 | `writes_sent=50`，**`captured_events=0`**，`suppressed_by_marker=50` | ✅ |
| 多格式读取 | `CF_UNICODETEXT` (15B)、`HTML Format` (55B)、`PNG` (67B)、`CF_HDROP` (2 文件) 全部解析；`owner=null` 时准确回退 `foreground` | ✅ |
| 占用退避重试（锁 `180 ms`） | `open_attempts=5`，`open_wait_ms=241.48 ms`，成功读回 `CONTENTION_RETRY_OK` | ✅ |
| 延迟渲染（`WM_RENDERFORMAT` `120 ms`） | 成功读回 `DELAYED_RENDER_OK`，耗时 `120.37 ms`，消息循环零阻塞 | ✅ |

---

## 2. 锁定到正式工程的关键架构决策

1. **系统版本与透明降级**：严禁使用注册表 `ProductName` 判断 Win11，统一以 **`CurrentBuild >= 22000`** 判定；监听 `EnableTransparency`，关闭时自动回退纯色半透明基底。
2. **背景材质与隐藏降内存**：Win11 优先使用 Tauri v2 内置 `set_effects(Effect::Acrylic)`；隐藏面板时默认调用 `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)`，唤醒时恢复 `NORMAL`。注意正式工程中引入 `webview2-com` 需与 `wry` 使用的 `0.39.1` 及其 `windows-core 0.62.2` 对齐。
3. **粘贴策略**：默认使用**激活式面板**，遵守“**先 `SetForegroundWindow(target)` 再隐藏自身 → 轮询确认焦点 → 等物理修饰键释放 → 默认 `50 ms` 延迟 → `SendInput`**”；保留 `WS_EX_NOACTIVATE` 作为可选模式备选；UIPI 检测命中提权窗口时跳过注入并提示手动粘贴。
4. **截图与缩略图**：**直调 `windows` crate WGC**（不引入 `windows-capture`）；抓拍前先调用 `GetWindowDisplayAffinity(hwnd)` 预检拦截受保护窗口，单帧超时设为 `1000 ms`，抓拍后保留纯黑帧检测兜底；缩略图锁定 **JPEG (`q=82`, 宽 360px)**，正式工程不启用 `image` 的 `webp` 特性。
5. **剪贴板监听与防回环**：采用 **`HWND_MESSAGE` 监听线程 + 独立读取工作线程**；防回环必须以 **`ShelfClip.Internal` 私有格式标记为主力**（连续高频写入时 `GetClipboardSequenceNumber` 可能被新写入覆盖，仅作辅助快路径）；来源进程以 `GetClipboardOwner` 为主、`GetForegroundWindow` 回退；若后续需延迟渲染写入，注意 `windows-rs` 会将 `SetClipboardData(NULL)` 合法返回 `NULL` 误包为 `Err(code=0)`。
6. **构建环境备忘**：当前机器 `tauri-winres` 未自动在 `$PATH` 定位到 Windows SDK 的 `rc.exe`，编译脚本/CI 需传入 `RC=C:\Program Files (x86)\Windows Kits\10\bin\10.0.22621.0\x64\rc.exe`。

---

## 3. 本机未覆盖、留待后续补测的事项

1. **Windows 10 22H2 实测**：Win10 下 Acrylic 拖动帧率、`window-vibrancy` 表现、WGC 无法去黄框的闪现表现及 `PrintWindow(PW_RENDERFULLCONTENT)` 回退路径（可在 Phase 5 冒烟前于 Win10 实体机/虚拟机补测）。
2. **HDR 显示器视觉核验**：本机主屏为 SDR；HDR（`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`）下的色调映射策略留待 Phase 4 在 HDR 显示器环境验证。
3. **真实日常软件手测**：
   * 0.1 打开系统“透明效果”后手动拖动体验 Acrylic 质感；
   * 0.2 在记事本 / Chrome / VS Code / Word / 微信 / Windows Terminal（含管理员终端）按 `Alt+Shift+V` 验证粘贴及“模式 2 鼠标点击 WebView2 是否抢焦点”；
   * 0.3 对浏览器/无边框游戏运行 `--capture-foreground-after 3` 验证无黄框与不切出；
   * 0.4 对真实密码管理器、Office/Excel、资源管理器运行 `spike-clipboard.exe --watch 20` 核验来源识别与排除行为。
