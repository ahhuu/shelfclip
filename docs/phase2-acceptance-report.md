# ShelfClip Phase 2 验收报告与手动测试清单

> 生成时间：2026-12-31（对应规格书 §9 Phase 2 与 §10.2）
> 基线环境：Windows 11 26H2（`build=26300`）、`rustc/cargo 1.97.1`、`node v24.12.0`、WebView2 Runtime `159.0.4402.78`、`backdrop=Acrylic`（`transparency=true`）。

---

## 1. Phase 2 子任务完成矩阵

| 子任务 | 范围 | 关键实现文件 | 状态 |
|---|---|---|---|
| **2.1 窗口、热键与托盘** | 透明材质面板（Win10 纯色/Win11 Acrylic）、鼠标附近/停靠定位与 20px 边缘吸附、失焦自动隐藏（150ms 防抖）、WebView2 隐藏降内存（`SetMemoryUsageTargetLevel`）、全局热键独立注册与冲突追踪、系统托盘与灰阶暂停图标 | `src-tauri/src/platform/window.rs`、`src-tauri/src/hotkey.rs`、`src-tauri/src/tray.rs`、`src-tauri/src/lib.rs` | ✅ 已完成 |
| **2.2 双区卡片列表 UI** | 暂存队列/Pin 钉选区双区切换、类型微标、色值圆点、敏感提示点、缩略图 `assetProtocol` 懒加载（限定 `$LOCALDATA/ShelfClip/cache/**`）、`dnd-kit` 区内拖拽排序、多选批量操作 | `src/components/{TopBar,ZoneTabs,ClipCard,ClipList,ToastBar}.tsx`、`src/stores/{useClipStore,useUiStore}.ts`、`src/styles/cards.css` | ✅ 已完成 |
| **2.3 键盘导航与即时搜索** | `↑`/`↓`、`Shift+↑↓`、`Tab`、`Enter`/`Shift+Enter`/`Ctrl+Enter`、`1-9` 按键帽快选、`Ctrl+P`、`Delete`、`Ctrl+C`、`Ctrl+F`/`/`、三级 `Esc`、输入即搜索（含 IME `isComposing` 保护与 100ms 防抖） | `src/hooks/useKeyboardNav.ts`、`src/stores/useClipStore.ts` | ✅ 已完成 |
| **2.4 无感粘贴与 5 秒撤销** | 三模式无感粘贴（原格式/纯文本/安全脱敏）、`PastingGuard` 防失焦竞态、物理修饰键释放等待、按进程覆盖粘贴快捷键、UIPI 管理员窗口横幅与降级、可选粘贴后 500ms 恢复原剪贴板、软删除/清空 5s 撤销（含内存秘密与缓存延迟清理）与 `Ctrl+Z` | `src-tauri/src/platform/paste.rs`、`src-tauri/src/undo.rs`、`src-tauri/src/db/repository.rs`、`src-tauri/src/commands/clips.rs`、`src/components/ToastBar.tsx` | ✅ 已完成 |
| **2.5 FIFO 队列消费模式** | `queue_order`（FIFO/LIFO）持久化、序号徽标（FIFO 自下而上 `1,2,3...`，第 1 项高亮）、拖拽即时重排消费顺序、全局热键 `Alt+Shift+Q` 后台直发、已消费变灰、耗尽/UIPI 托盘提示脉冲、重置队列、托盘菜单实时剩余计数 | `src-tauri/src/platform/paste.rs`、`src-tauri/src/hotkey.rs`、`src-tauri/src/tray.rs`、`src-tauri/src/commands/{system,clips}.rs`、`src/components/{TopBar,ZoneTabs,ClipList,ClipCard}.tsx` | ✅ 已完成 |

---

## 2. 自动化验证指标

| 检查项 | 实测结果 | 备注 |
|---|---|---|
| 前端类型检查与打包（`npm run build`） | ✅ 通过（`408 ms`） | CSS `11.64 kB`（gzip `2.77 kB`）；JS `211.97 kB`（gzip `69.37 kB`） |
| Rust 单元测试（`cargo test`） | ✅ **49 / 49 通过**（`0.05 s`） | 新增 2.4 用例 3 条、2.5 用例 2 条（`test_queue_fifo_and_lifo_consumption_drag_and_reset`、`test_queue_order_parsing`） |
| Debug 构建（`cargo build`） | ✅ 0 应用警告（`25.48 MB`） | 仅保留 MSVC `cdylib` 既有的 linker stdout 提示 |
| Release 构建（`cargo build --release`） | ✅ 0 应用警告（`13.86 MB`） | 已启用 `lto="thin"`、`codegen-units=1`、`strip=true`；未压缩 exe 为 `13.86 MB`，后续 NSIS 安装包经压缩预计显著小于 `10 MB` 目标（Phase 5 实测确认） |
| Release 冒烟退出（`--smoke-exit`） | ✅ `EXIT_CODE=0`，`LEFTOVER=NONE` | 从启动到优雅退出仅 ~`261 ms`（含 `250 ms` 冒烟等待） |
| 全局热键注册（日志核验） | ✅ `ok_hotkeys=4` | `Alt+Shift+V` / `Alt+Shift+Q` / `Alt+Shift+W` / `Alt+Shift+X` 全部注册成功 |
| 启动清理与材质探测（日志核验） | ✅ `backdrop=Acrylic` | `is_win11=true`，`transparency=true`，启动清理无异常残留 |

### 内存指标对比（对照 §1.5 目标）

| 场景 | 规格书目标 | Phase 0.1 基线（Private WS） | Phase 2 状态 |
|---|---|---|---|
| 隐藏态 · Rust 主进程 | ≤ 30 MB | `4.50 MB` | 待用户在任务管理器按下方手测清单复核正式版 |
| 隐藏态 · 含 WebView2（`LOW` 降内存） | 尽量降低 | `68.83 MB`（渲染器 `13.83 -> 1.12 MB`） | 已接入 `SetMemoryUsageTargetLevel(LOW/NORMAL)` |
| 打开态 · 全部进程合计（30 张卡片） | ≤ 150 MB | `84.20 MB` | 待按下方手测清单复核满载（30 + 200 含 20 图） |

> 注：未测项（Windows 10 22H2 实机回归、HDR 显示器视觉核验、6 应用真实手测与任务管理器实测）将在 Phase 2/5 人工验收中补齐。

---

## 3. 手动测试清单（§9 Phase 2 + §10.2）

> 建议使用 `src-tauri\target\release\shelfclip.exe` 执行下列测试。

### 3.1 热键呼出、定位与失焦隐藏
- [ ] 启动程序后仅驻留系统托盘，不主动弹出窗口；托盘右键菜单可看到「显示/隐藏面板 / 暂停采集 / 开启队列模式 / 设置 / 退出」。
- [ ] 在任意应用中按 `Alt+Shift+V`，观察面板从鼠标附近弹出：**主观感知应无卡顿（目标 ≤ 150ms）**。
- [ ] 将鼠标移至屏幕右下角及副屏（如有）按 `Alt+Shift+V`，面板自动避开任务栏与屏幕边缘，不溢出可视区。
- [ ] 将面板拖至屏幕左/右边缘 ≤ 20px 松手，面板自动吸附贴边；点击外部窗口后面板自动隐藏；再次打开时保留上次记忆尺寸。

### 3.2 双区卡片、键盘导航与搜索
- [ ] 连续复制文本、代码、多行错误日志、URL、HEX 色值、图片与文件：卡片正确展示对应类型微标、色块圆点、缩略图、来源应用与相对时间。
- [ ] 复制含敏感特征文本（如 `sk-test...` 或手机号）：卡片显示琥珀色敏感点与脱敏摘要；在搜索框输入原文片段**无法命中**，输入脱敏后可见片段可命中。
- [ ] 面板打开后直接输入关键词（含中文输入法拼字）：不误触发快捷键，结果实时过滤；按 `Esc` 依次执行「清空搜索 → 清空多选 → 隐藏面板」。
- [ ] 使用 `↑`/`↓` 移动焦点、`Shift+↑↓` 连续多选、`Tab` 切换暂存区/Pin 区、`1–9`（搜索为空时）快速粘贴、`Ctrl+P` Pin/解Pin、`Ctrl+C` 仅复制不隐藏。

### 3.3 无感粘贴与 6 应用兼容性（目标成功率 ≥ 95%，各测 20 次）
- [ ] 在 **记事本**、**Chrome/Edge**、**VS Code**、**Word**、**微信/QQ**、**Windows Terminal** 中各执行 20 次 `Alt+Shift+V` → `Enter`（或双击卡片）：焦点准确归还且内容粘贴到位。
- [ ] 在浏览器/Word 中测试 `Shift+Enter`（纯文本粘贴，去除富文本格式）与敏感条目的 `Ctrl+Enter`（安全脱敏粘贴，原文不泄露）。
- [ ] **UIPI 管理员窗口**：打开「以管理员身份运行」的记事本或 CMD，按 `Alt+Shift+V`，面板顶部应显示琥珀色管理员权限提示横幅；按 `Enter` 后不尝试注入按键，仅写入剪贴板并给出手动 `Ctrl+V` 提示。
- [ ] **可选粘贴后恢复剪贴板**（将 `settings.restore_clipboard_after_paste` 设为 `true` 验证）：粘贴条目后约 500ms，原剪贴板内容自动恢复且不触发监听回环。

### 3.4 5 秒可撤销删除 / 清空
- [ ] 在卡片悬停点「删」、多选批量删除、按 `Delete` 键或点击「清空」暂存区（确认 Pin 区不受影响）：底部出现带「撤销」按钮的 5 秒 Toast。
- [ ] 5 秒内点击「撤销」或按 `Ctrl+Z`：记录完整恢复（包括位置、分区及仅内存敏感条目再次粘贴仍可用）；等待超过 5 秒后再按 `Ctrl+Z`，提示无可用撤销。
- [ ] 在搜索框内输入文字后按 `Ctrl+Z`：应执行输入框原生文本撤销，不误触发删除撤销。

### 3.5 队列消费模式（FIFO / LIFO）
- [ ] 依次复制 `A`、`B`、`C` 三条文本，开启顶部「队列」开关（或托盘菜单「开启队列模式」）：
  - 顶部按钮显示 `队列 (3)`，托盘菜单同步显示 `关闭队列模式 (剩余 3)`。
  - 状态栏显示 `先进先出`、`剩余 3 项 · Alt+Shift+Q`。
  - 卡片自下而上标注 `1`（高亮，`A`）、`2`（`B`）、`3`（`C`）。
- [ ] 关闭队列模式时在外部编辑器按 `Alt+Shift+Q`：不发生任何粘贴。
- [ ] 开启队列模式后，在记事本连续按 3 次 `Alt+Shift+Q`：依次粘出 `A`、`B`、`C`，每次消费后对应卡片变灰并标注「已消费」，剩余数量 `3 → 2 → 1 → 0`；Pin 区条目绝不会被消费。
- [ ] 消费完毕后再按 `Alt+Shift+Q`：不粘贴、托盘图标短暂闪烁并更新 Tooltip 提示「队列已全部消费完成」。
- [ ] 点击「重置队列」：3 条恢复为未消费状态；将 `C` 拖拽到 `A` 下方后再按 `Alt+Shift+Q`，应优先粘出 `C`；点击 `先进先出` 切换为 `后进先出`，序号变为自上而下且按 LIFO 消费。

### 3.6 满载流畅度与内存复核
- [ ] 准备 30 条暂存 + 200 条 Pin（含 ≥ 20 张图片），快速滚动与拖拽排序：无明显掉帧或白屏闪烁。
- [ ] 打开任务管理器「详细信息」，将 `shelfclip.exe` 与其全部 WebView2 子进程的「内存（专用工作集）」相加：
  - 隐藏状态：`shelfclip.exe` 主进程 ≤ `30 MB`。
  - 打开状态：全部进程合计 ≤ `150 MB`。
