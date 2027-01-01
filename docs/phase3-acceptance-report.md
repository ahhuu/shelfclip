# ShelfClip Phase 3 验收报告与手动测试清单

> 生成时间：2026-12-31（对应规格书 §9 Phase 3 与 §10.2）
> 基线环境：Windows 11 26H2（`build=26300`）、`rustc/cargo 1.97.1`、`node v24.12.0`、WebView2 Runtime `159.0.4402.78`。

---

## 1. Phase 3 子任务完成矩阵

| 子任务 | 范围 | 关键实现文件 | 状态 |
|---|---|---|---|
| **3.1 格式转换管线与右键菜单** | 文本清洗（5 项）、代码/日志（缩进/代码块/报错提取）、URL（去跟踪参数/转 Markdown）、颜色（HEX/RGB/HSL 互转）、多选合并（6 种）、安全脱敏、系统原生「另存为」（`.txt`/`.md`/`.json`/`.png`/`.jpg`）、右键 / `Shift+F10` / 悬停 `⋯` 菜单与 `Alt+点仅复制` | `src-tauri/src/pipeline/transform.rs`、`src-tauri/src/commands/transform.rs`、`src-tauri/src/platform/paste.rs`、`src/components/TransformMenu.tsx` | ✅ 已完成 |
| **3.2 完整面板内设置界面** | 适配 `380 × 560 px` 的 8 大分区设置页（通用/热键/采集/粘贴/隐私/截图/数据/关于）、全局热键实时录制与冲突标红、内置/自定义黑名单与脱敏/URL 规则管理、按应用粘贴快捷键映射、打开数据目录与二次确认清空全部数据 | `src-tauri/src/commands/settings.rs`、`src-tauri/src/hotkey.rs`、`src-tauri/src/db/{repository,mod}.rs`、`src/components/SettingsView.tsx`、`src/styles/settings.css` | ✅ 已完成 |
| **3.3 产品化适配与双语** | 开机自启动（默认关闭、仅驻留托盘）、Pin 区 JSON 导入/导出（含敏感条目强制二次确认与脱敏保护）、浅色/深色/跟随系统完整 CSS 变量体系、Windows 高对比度与减少动画适配、零依赖中英文切换（`zh-CN` / `en-US`） | `src-tauri/src/commands/settings.rs`、`src-tauri/src/lib.rs`、`src/styles/{tokens,global,cards,settings}.css`、`src/i18n/index.ts`、`src/components/SettingsView.tsx` | ✅ 已完成 |

### 新增 Rust 依赖（均在规格书 §3.2 预批准范围内）
- `url = "2"`（已在 `Cargo.lock` 存在，零额外体积增长）：URL 解析与查询参数安全剥离。
- `tauri-plugin-dialog = "2"`（`v2.9.0`）：系统原生「另存为」与导入文件选择对话框。
- `tauri-plugin-autostart = "2"`（`v2.7.0`）：Windows 开机自启动管理（携带 `--autostart` 参数）。

---

## 2. 格式转换管线示例输入输出（§9 Phase 3 验收要求）

| 类别 | 动作 | 示例输入 | 示例输出 |
|---|---|---|---|
| 文本清洗 | 清理 NBSP / 零宽 | `"a\u{00A0}b\u{200B}c\u{FEFF}"` | `"a bc"` |
| 文本清洗 | 合并多余空行 | `"l1\r\n\r\n   \r\n\r\nl2"` | `"l1\n\nl2"` |
| 文本清洗 | 修剪首尾空白 | `"  \n  hello   \n\tworld\t \n  "` | `"hello\n\tworld"` |
| 文本清洗 | 全角转半角标点 | `"你好，世界！（测试）：【ok】"` | `"你好,世界!(测试):[ok]"` |
| 代码/日志 | 去除公共缩进 | `"    fn main() {\n        hi();\n    }"` | `"fn main() {\n    hi();\n}"` |
| 代码/日志 | 包裹 Markdown 代码块 | `const doc = "\`\`\`js\n\`\`\`";` | ````~~~~js\nconst doc = "```js\n```";\n~~~~```` |
| 代码/日志 | 提取报错行（±1） | 多行含 `Error:` 与 `Exception:` 日志 | 合并重叠上下文，断开处以 `\n---\n` 分隔 |
| URL | 剥离跟踪参数 | `"文档链接 https://example.com/?utm_source=app。请查看"` | `"文档链接 https://example.com/。请查看"` |
| URL | 转 Markdown 链接 | HTML `<a href="...">Rust <b>文档</b> [v2]</a>` | `"[Rust 文档 \\[v2\\]](https://example.com/doc)"` |
| 颜色 | HEX → RGB | `"#3b82f6"` | `"rgb(59, 130, 246)"` |
| 颜色 | RGBA → HEX | `"rgba(255, 0, 0, 0.5)"` | `"#FF000080"` |
| 颜色 | HEX → HSL | `"#f00"` | `"hsl(0, 100%, 50%)"` |
| 多选合并 | 编号列表 | `["alpha", "beta"]` | `"1. alpha\n2. beta"` |
| 多选合并 | Markdown 引用 | `["alpha", "l1\nl2"]` | `"> alpha\n>\n> l1\n> l2"` |
| 多选合并 | CSV 单列（RFC 4180） | `["alpha", "beta, \"quoted\""]` | `"alpha\n\"beta, \"\"quoted\"\"\""` |
| 安全 | 脱敏输出 | 含 `sk-...` / 邮箱 / 身份证号文本 | 保留结构，敏感片段替换为打码占位符 |

---

## 3. 自动化验证指标

| 检查项 | 实测结果 | 备注 |
|---|---|---|
| 前端类型检查与打包（`npm run build`） | ✅ 通过（`494 ms`） | CSS `22.31 kB`（gzip `4.20 kB`）；JS `256.32 kB`（gzip `81.20 kB`） |
| Rust 单元测试（`cargo test`） | ✅ **60 / 60 通过**（`0.06 s`） | Phase 3 新增 11 组测试（转换 6 + 设置/规则 3 + Pin 导入导出 2） |
| Debug 构建（`cargo build`） | ✅ 通过（`27.12 MB`） | 仅 1 处非阻塞 `unused_imports`（`commands/settings.rs` 的 `dpapi`，将在 Phase 4.1 顺带清理）+ 既有 MSVC linker stdout |
| Release 构建（`cargo build --release`） | ✅ 通过（`14.87 MB`） | 较 Phase 2（`13.86 MB`）增加 `1.01 MB`（含 dialog / autostart / url / 设置与转换 UI）；NSIS LZMA 压缩包预计在 Phase 5 满足 ≤ `10 MB` 目标 |
| Release 冒烟退出（`--smoke-exit`） | ✅ `EXIT_CODE=0`，`LEFTOVER=NONE` | 无残留进程 |

---

## 4. 手动测试清单（§9 Phase 3 + §10.2）

### 4.1 格式转换管线与另存为
- [ ] 右键普通文本卡片、按 `Shift+F10` 或悬停点击 `⋯`：菜单正常弹出且不超出 `380 × 560` 面板边界；按 `Esc` 优先关闭菜单。
- [ ] 在菜单顶部切换「粘贴 / 仅复制 / 存为新卡」，并在「粘贴」模式下按住 `Alt` 点击任一转换项，确认本次临时改为仅复制。
- [ ] 分别测试：带零宽字符与多余空行的文本清洗、缩进代码去缩进并包裹代码块（手选 `Rust`/`TS`/`Py` 语言）、多行报错日志提取 ±3 行、带 `utm_source`/`spm` 参数且紧邻中文标点的 URL 去参、HTML 超链接转 Markdown、色值 `HEX ↔ RGB ↔ HSL`。
- [ ] 多选 ≥ 2 条卡片后点击顶部「合并/转换」，逐项验证 6 种合并格式；点击「另存为」导出 `.txt` / `.md` / `.json`，并对图片卡片导出 `.png` / `.jpg`（确认透明 PNG 转 JPG 为白底）。
- [ ] 敏感条目点击「脱敏安全输出」并切换为「存为新卡」：新卡片同样仅展示脱敏摘要，不落明文。

### 4.2 设置界面 8 分区、热键与规则
- [ ] 点击顶部 `⚙` 或托盘右键「设置」进入设置页；切换全部 8 个标签页，确认无横向溢出或文字截断。
- [ ] 在「热键」页录制新组合键（如 `Alt+Shift+K`），立即在外部应用按下验证生效；尝试录制单字母无修饰键确认被拦截；模拟冲突热键确认出现红框提示且顶部 `⚙` 出现红点；点击「禁用」与「恢复默认」。
- [ ] 在「采集」页新增自定义进程黑名单并确认复制该进程内容被跳过；在「隐私」页输入非法正则确认被拒绝并提示错误，输入合法自定义脱敏正则确认新增/启停/删除正常，确认内置规则不可删除。
- [ ] 在「粘贴」页修改步骤延迟或为 `WindowsTerminal.exe` 添加 `Shift+Insert` 映射，重启应用确认设置持久化保留。
- [ ] 在「数据」页点击「打开目录」确认弹出 `%LOCALAPPDATA%\ShelfClip`；点击「清空全部剪贴板数据」确认需二次点击确认，清空后暂存区与 Pin 区归零且设置与规则保留。

### 4.3 自启动、Pin 导入导出、主题与双语
- [ ] 开启「开机自启动」，确认 Windows 启动项已注册（测试后按需关闭）。
- [ ] 准备含普通 Pin 与 DPAPI 敏感 Pin 的钉选区，点击「导出 Pin 区」：确认弹出二次确认卡片，选择「脱敏导出」后检查 JSON 文件**绝不包含敏感原文**；选择「跳过敏感项」后仅导出普通项。
- [ ] 点击「导入 Pin 区」导入刚才的 JSON：重复条目被自动跳过，新条目直接进入 Pin 区。
- [ ] 在「通用」页切换主题（跟随系统 / 深色 / 浅色）与语言（简体中文 / English）：确认界面颜色、输入框、右键菜单、设置页与底部提示即时切换且对比度清晰。
- [ ] 开启 Windows 高对比度模式与系统「减少动画」设置，确认装饰阴影/毛玻璃与过渡动效正确关闭。
