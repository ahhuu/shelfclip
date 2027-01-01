# ShelfClip Phase 5 产品化与发布验收报告

> 验收日期：2026-12-31  
> 版本：`0.1.0`  
> 验证环境：Windows 11（`CurrentBuild = 26300`），`node v24.12.0`，`rustc/cargo 1.97.1`（`stable-x86_64-pc-windows-msvc`），WebView2 `159.0.4402.78`

---

## 1. Phase 5 交付物总览

| 子任务 | 核心交付 | 关键文件 | 状态 |
| --- | --- | --- | --- |
| **5.1 崩溃与异常兜底** | SQLite `PRAGMA quick_check(1)` + 损坏自动备份重建、全局 Panic Hook（零明文）、剪贴板监听单事件 `catch_unwind` 隔离与指数退避守护线程（`500ms → 10s`） | `src-tauri/src/db/mod.rs`、`src-tauri/src/logging.rs`、`src-tauri/src/clipboard/listener.rs` | 已完成 |
| **5.2 NSIS 双变体打包** | 标准在线按需引导包（`downloadBootstrapper` + LZMA + `currentUser` + 中英文）与离线 WebView2 覆盖配置（`offlineInstaller`） | `src-tauri/tauri.conf.json`、`src-tauri/tauri.offline.conf.json`、`package.json` | 已完成 |
| **5.2 性能回归测试** | `--perf-probe` / `--perf-out` 探针 + PowerShell 5.1 专用工作集（`PrivateWorkingSetSize`）自动化回归脚本 | `src-tauri/src/lib.rs`、`scripts/perf-regression.ps1` | 已完成 |
| **5.2 代码签名准备** | OV / EV / Azure Trusted Signing 方案对比、Tauri v2 配置、GitHub Actions CI 模板与 SmartScreen/杀软误报治理清单 | `docs/code-signing-guide.md` | 已完成 |

---

## 2. 构建与安装包验收数据

| 产物 | 路径 | 精确体积 | 备注 |
| --- | --- | --- | --- |
| 前端 HTML | `dist/index.html` | `0.40 kB`（gzip `0.27 kB`） | `tsc --noEmit && vite build` `998 ms` |
| 前端 CSS | `dist/assets/index-DMvbJ2PO.css` | `22.31 kB`（gzip `4.20 kB`） | 含浅/深/系统/高对比度变量 |
| 前端 JS | `dist/assets/index-DReqvi4L.js` | `259.28 kB`（gzip `81.97 kB`） | React 18 + Zustand + dnd-kit |
| Release 主程序 | `src-tauri/target/release/shelfclip.exe` | `15.29 MB`（`16,033,280 B`） | `lto = "thin"`, `codegen-units = 1`, `strip = true` |
| **NSIS 标准安装包** | `src-tauri/target/release/bundle/nsis/ShelfClip_0.1.0_x64-setup.exe` | **`4.02 MiB`（`4,216,632 B`）** | LZMA 压缩，`downloadBootstrapper`，`currentUser` 免 UAC |

- **离线 WebView2 变体构建命令**（本次仅校验 JSON 配置合法性，未实际下载约 127 MB 离线运行时）：
  - `npm run tauri:build:offline`（等价 `tauri build --config src-tauri/tauri.offline.conf.json`）
- **非阻塞提示**：Tauri CLI 输出 `identifier: "com.shelfclip.app"` 以 `.app` 结尾的 macOS 风格警告，对 Windows 无影响；后续若计划跨平台可调整。

---

## 3. 性能回归实测报告

通过 `powershell -ExecutionPolicy Bypass -File scripts\perf-regression.ps1` 采集。内存指标通过 `K32GetProcessMemoryInfo`（`PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize`）读取，与任务管理器“详细信息 → 内存（专用工作集）”口径一致（规格书 §10.3）。

| 指标 | 实测值 | 验收阈值 | 结果 |
| --- | --- | --- | --- |
| NSIS 标准安装包体积 | `4.02 MB`（`4,216,632 B`） | `≤ 10.0 MB` | **PASS** |
| 冷启动到托盘就绪（`startup_ready_ms`） | `405 ms` | `≤ 1000 ms` | **PASS** |
| 面板首次呼出耗时（`first_show_ms`） | `4 ms` | `≤ 150 ms` | **PASS** |
| 面板热呼出耗时（`warm_show_ms`） | `16 ms` | `≤ 150 ms` | **PASS** |
| 隐藏态 Rust 主进程专用工作集 | `9.34 MB` | `≤ 30.0 MB` | **PASS** |
| 显示态总专用工作集（Rust + WebView2） | `88.49 MB`（Rust `9.37 MB` + WV2 `79.12 MB`，6 子进程） | `≤ 150.0 MB` | **PASS** |

**三阶段进程树内存明细（专用工作集）**

| 阶段 | Rust 主进程 | WebView2 子进程（6 个） | 合计 |
| --- | --- | --- | --- |
| 隐藏态（`LOW` 目标） | `9.34 MB` | `75.01 MB` | `84.36 MB` |
| 显示态（`NORMAL` 目标） | `9.37 MB` | `79.12 MB` | `88.49 MB` |
| 二次隐藏恢复态（`LOW` 目标） | `9.43 MB` | `70.14 MB` | `79.57 MB` |

> **口径说明**：`first_show_ms`（`4 ms`）与 `warm_show_ms`（`16 ms`）测量主线程调度至 `show_main_panel` Win32/Tauri 调用返回耗时；实际屏幕可见还包含 1–2 帧合成器刷新（约 `16–33 ms`），整体仍远低于 `150 ms` 目标。探针退出码 `0`，无残留进程。

---

## 4. 自动化测试与稳定性验证汇总

- **Rust 单元测试**：`cargo test --manifest-path src-tauri/Cargo.toml` → **`73 passed; 0 failed; 0 ignored`**（`0.10 s`），`0` 应用编译警告（仅 1 条预期 MSVC `cdylib` 链接器提示）。
- **核心兜底验证**：
  - 损坏数据库自动备份为 `data.db.corrupt.<timestamp>.bak`、清理陈旧 `-wal`/`-shm` 并重建（`test_corrupted_database_is_backed_up_and_rebuilt`）。
  - 剪贴板监听单事件异常隔离不崩溃（`test_panic_catch_isolates_malformed_event`）。
  - 监听器退避重启策略（`500ms → 10s` 封顶，`test_restart_backoff_exponential_and_capped`）。
  - Panic Hook 已挂载，仅记录线程名/位置/错误消息，绝不落盘剪贴板正文。
- **前端构建**：`npm run build` 零 TypeScript / Vite 错误。
- **复现命令**：
  - `npm run tauri:build`（标准 NSIS 包）
  - `npm run tauri:build:offline`（离线 WebView2 变体）
  - `npm run perf:regression`（自动化性能回归）

---

## 5. Win10 22H2 + Win11 24H2 全功能冒烟手测清单

> 本机自动化已覆盖 **Windows 11 Build 26300**；公开发布前请在 **Windows 10 22H2** 与 **Windows 11 24H2** 实机/虚拟机逐项勾选确认。

### 5.1 安装、启动与卸载
1. 运行 `ShelfClip_0.1.0_x64-setup.exe`（普通用户权限）：无 UAC 弹窗即可完成安装，安装目录、开始菜单与系统托盘图标正常。
2. 重复双击启动程序：仅保留单实例，自动唤起已有面板。
3. 卸载后重启检查：快捷方式与程序文件移除干净（核对用户数据目录保留/清理行为符合预期）。

### 5.2 面板材质、热键与焦点
1. Win11 24H2 检查 Acrylic 亚克力圆角；Win10 22H2 检查透明/降级底色与清晰度，无黑边或文字发虚。
2. 测试 4 组默认全局热键：`Alt+Shift+V`（呼出/隐藏）、`Alt+Shift+Q`（队列粘贴）、`Alt+Shift+W`（静默窗口抓拍）、`Alt+Shift+X`（区域截图）；在设置中修改热键与制造冲突，确认冲突提示与重启持久化。
3. 失焦 150ms 后自动隐藏、边缘 20px 吸附、托盘暂停/恢复（灰度图标状态一致）。

### 5.3 剪贴板采集、双区管理与无感粘贴
1. 连续复制文本、HTML、RTF、图片、文件及敏感信息（如 API Key / 身份证号）：确认去重、分类徽标、色块与敏感提示点正确。
2. 在密码管理器复制密码或带排除标记内容：确认不被采集。
3. 在记事本、Chrome/Edge、VS Code、Word、微信/QQ、Windows Terminal 6 类目标中执行无感粘贴与管理员窗口提示，确认焦点归还与撤销删除（5 秒 Toast / `Ctrl+Z`）。
4. 开启 FIFO / LIFO 队列模式，拖拽排序后按 `Alt+Shift+Q` 顺序消费并测试队列重置。

### 5.4 格式转换、设置与多语言
1. 右键菜单 / `Shift+F10` 执行文本清洗、去 tracking URL、HEX/RGB/HSL 转换、多选合并、安全脱敏粘贴与另存为 `.txt`/`.md`/`.json`/`.png`/`.jpg`。
2. 切换浅色/深色/系统主题、高对比度、减少动画、`zh-CN` / `en-US`，确认即时生效且重启保留。
3. 执行 Pin 区导出 JSON（确认敏感条目强制脱敏与二次确认）与导入去重，验证开机自启动开关。

### 5.5 WGC 截图、原生贴图与 OCR
1. `Alt+Shift+W` 静默抓拍普通窗口与浏览器，验证前台 HWND 不变；对受保护窗口（DRM）验证 0ms 拦截提示。
2. `Alt+Shift+X` 区域截图与全屏应用自动降级窗口抓拍。
3. 将图片贴图置顶，测试拖拽、滚轮缩放、透明度调节、双击/`Esc` 关闭及退出自动清理。
4. 对中英文报错弹窗截图按需执行 OCR，验证识别结果与缺少语言包时的设置页引导；含敏感信息 OCR 结果仅入内存不落盘。

### 5.6 稳定性与损坏兜底
1. 手动损坏 `%LOCALAPPDATA%\ShelfClip\data.db` 后启动：确认托盘弹出恢复通知、原文件备份为 `data.db.corrupt.<ts>.bak` 且程序可正常新建/读取数据。
2. 退出程序并重启：确认未 Pin 敏感条目（`storage_mode='memory'`）彻底消失，已 Pin 敏感条目（`storage_mode='dpapi'`）可正常解密还原。
