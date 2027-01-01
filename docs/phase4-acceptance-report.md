# ShelfClip Phase 4 验收报告与手动测试清单

> 生成时间：2026-12-31（对应规格书 §9 Phase 4 与 §10.2）
> 基线环境：Windows 11 26H2（`build=26300`）、`rustc/cargo 1.97.1`、`node v24.12.0`、WebView2 Runtime `159.0.4402.78`。
> **零新增第三方依赖**：Phase 4 全部基于既有 `windows 0.58`（按需启用 WinRT / D3D11 / DXGI / `PrintWindow` / OCR 特性）与 `image 0.25` 实现。

---

## 1. Phase 4 子任务完成矩阵

| 子任务 | 范围 | 关键实现文件 | 状态 |
|---|---|---|---|
| **4.1 窗口/全屏静默抓拍** | `Alt+Shift+W` 窗口静默抓拍、托盘全屏抓拍、`GetWindowDisplayAffinity` `0ms` 拦截受保护窗口、纯黑帧拒绝入架、Win11 去黄框、Win10 可选 `PrintWindow(PW_RENDERFULLCONTENT)` 回退、HDR SDR 捕获与 Reinhard 色调映射工具、PNG + JPEG q=82 缩略图入架 | `src-tauri/src/platform/capture.rs`、`src-tauri/src/commands/capture.rs`、`src-tauri/src/hotkey.rs`、`src-tauri/src/tray.rs` | ✅ 已完成 |
| **4.2 区域截图与全屏自动降级** | `Alt+Shift+X` Win32 原生冻结画面框选覆盖层（双缓冲压暗/原亮对比、实时尺寸胶囊、反向拖拽规范化、`< 4px` 取消、右键/`Esc` 取消）、全屏/独占全屏检测（`SHQueryUserNotificationState` + 无标题栏/任务栏覆盖判定 + 壳层窗口排除）自动降级为窗口静默抓拍 | `src-tauri/src/platform/region_overlay.rs`、`src-tauri/src/platform/capture.rs`、`src-tauri/src/commands/capture.rs` | ✅ 已完成 |
| **4.3 贴图置顶无边框小窗** | 独立 Win32 轻量线程分层置顶窗口（不额外启动 WebView2 进程）、拖动、滚轮缩放（`0.2×~4.0×`）、`Ctrl/Shift+滚轮` 调透明度（`20%~100%`）、右键快捷菜单、双击/`Esc` 关闭、应用退出自动清理 | `src-tauri/src/platform/pin_image.rs`、`src-tauri/src/commands/capture.rs`、`src/components/{ClipCard,TransformMenu}.tsx` | ✅ 已完成 |
| **4.4 OCR 提取与缓存保留清理** | `Windows.Media.Ocr` 本地按需提取（自动去中文冗余字间空格、保留英文空格、超大图等比缩放、缺失语言包检测与一键打开系统设置）、OCR 敏感文本自动走 `MemorySecretStore`、未 Pin 图片按 `image_cache_retention_days` 自动过期清理（Pin 区永不误删）与设置页手动清理入口 | `src-tauri/src/platform/ocr.rs`、`src-tauri/src/db/{models,repository}.rs`、`src-tauri/src/commands/{capture,settings}.rs`、`src/components/{ClipCard,TransformMenu,SettingsView}.tsx` | ✅ 已完成 |

---

## 2. 自动化验证指标

| 检查项 | 实测结果 | 备注 |
|---|---|---|
| 前端类型检查与打包（`npm run build`） | ✅ 通过（`1.17 s`） | CSS `22.31 kB`（gzip `4.20 kB`）；JS `259.28 kB`（gzip `81.97 kB`） |
| Rust 单元测试（`cargo test`） | ✅ **70 / 70 通过**（`0.11 s`） | Phase 4 新增 10 组测试（capture 3 + region/fullscreen 2 + pin_image 2 + ocr 2 + expired image cleanup 1） |
| Debug 构建（`cargo build`） | ✅ **0 应用警告**（`27.76 MB`） | 仅保留既有 MSVC `cdylib` linker stdout 提示（已顺带清理 3.3 的 1 处未使用导入） |
| Release 构建（`cargo build --release`） | ✅ **0 应用警告**（`15.20 MB`） | 较 Phase 3（`14.87 MB`）仅增加 `0.33 MB` |
| Release 冒烟退出（`--smoke-exit`） | ✅ `EXIT_CODE=0`，`LEFTOVER=NONE` | 退出路径自动关闭全部贴图小窗并终结撤销批次 |

---

## 3. 手动测试清单（§9 Phase 4 + §10.2）

### 3.1 窗口与全屏静默抓拍
- [ ] 在浏览器、VS Code 或任意无边框全屏游戏中按 `Alt+Shift+W`：全程**无弹窗、前台焦点窗口不发生变化**，托盘提示抓拍完成，打开 ShelfClip 看到新图片卡片与清晰缩略图。
- [ ] 在托盘右键点击「全屏抓拍」：完整抓取前台窗口所在显示器画面入架。
- [ ] 对受保护窗口（开启 `WDA_EXCLUDEFROMCAPTURE` 的窗口或 DRM 视频播放器）执行抓拍：不入架、不白等卡顿，托盘提示「该窗口禁止截图」。

### 3.2 区域截图与全屏降级
- [ ] 在普通桌面上按 `Alt+Shift+X`：弹出压暗冻结画面覆盖层，鼠标拖拽框选时选区内恢复原亮并显示蓝色边框与像素尺寸；松手后裁剪图片入架。
- [ ] 测试反向拖拽（右下 → 左上）、微小点击（`< 4px`）自动取消、右键或 `Esc` 取消。
- [ ] 在全屏/无边框全屏应用前台状态下按 `Alt+Shift+X`：不弹出框选层、不切出全屏，自动降级为窗口静默抓拍并提示降级原因。

### 3.3 图片动作与贴图置顶
- [ ] 在图片卡片右键菜单执行「复制为文件 (.png)」，在 Windows 资源管理器或桌面按 `Ctrl+V`：**直接生成 `.png` 文件**。
- [ ] 在聊天软件或浏览器富文本区测试「智能复制 / 仅图片本体 / 仅文件路径」三种形态。
- [ ] 点击图片卡片悬停「贴图」（或右键「贴图置顶」）：弹出无边框置顶小窗，验证左键拖动、滚轮缩放、`Ctrl+滚轮` 调透明度、右键菜单重置尺寸/透明度、双击或 `Esc` 关闭，以及同时开启多张贴图后退出主程序全部自动关闭。

### 3.4 OCR 按需提取与缓存保留清理
- [ ] 对包含中英文报错文字的截图卡片点击「OCR」（或右键「OCR 提取文字」）：生成的新文本卡片内容准确、中文无多余字间空格、英文空格保留正常。
- [ ] 对含 API Key / 手机号等敏感文字的截图执行 OCR：新卡片仅展示脱敏摘要，敏感原文不落盘。
- [ ] 在「设置 → 截图」核验已安装 OCR 语言包列表与「安装语言包」按钮跳转（`ms-settings:regionlanguage`）。
- [ ] 在「设置 → 数据」点击「清理过期与无主缓存」，确认提示清理数量且 Pin 区老图片绝不会被误删。
