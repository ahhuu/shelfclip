# ShelfClip

**能安全地让 AI 读你的剪贴板。**

ShelfClip 是一个 Windows 剪贴板暂存架与本地清洗中转站：它帮你暂存、分类、清洗复制过的内容，自动识别并脱敏密钥、手机号、身份证号等敏感信息，并提供一个**只读的本地 MCP 接口**，让 Claude Desktop、Cursor 等 AI 工具可以检索你的剪贴板内容——但永远看不到敏感原文。

100% 本地离线，零遥测、零后台联网、不内置自动更新。安装包约 4 MiB，常驻系统托盘。

> 适用系统：Windows 10（1903+ / 22H2）与 Windows 11。核心技术栈：Tauri v2 + Rust + SQLite（WAL）+ Vite / React 18 / TypeScript。

<!-- 截图占位：建议在此处放一张主面板截图（暂存队列 + Pin 区），以及一张 MCP 设置页截图。
     图片放入 docs/assets/ 后，将下面一行取消注释并改好路径：
![ShelfClip 主面板](docs/assets/main-panel.png)
-->

## 为什么需要它

- 复制了报错日志想让 AI 分析，但里面混着密钥和本地路径——ShelfClip 在采集时就完成脱敏，AI 只能读到脱敏摘要。
- 复制了带 `utm_source` 的链接、带零宽字符的文本、全角标点——粘贴前一键清洗。
- 连续复制多段内容要按顺序粘贴——暂存队列 + `Alt+Q` 顺序消费。
- 密码管理器里复制的密码——自动跳过，根本不采集。

## 功能概览

### 采集与分类
- 低开销监听剪贴板，支持文本、HTML、RTF、图片、文件列表多格式采集。
- 自动识别 7 种内容类型：文本、代码、日志、URL、颜色、图片、文件。
- 自动跳过密码管理器等带系统排除标记的来源，以及进程黑名单（内置 KeePass、Bitwarden、1Password 等，可自定义）；BLAKE3 内容哈希去重置顶；可暂停/恢复监听（含定时自动恢复）。

### 双区管理与无感粘贴
- **暂存队列**（默认上限 30，可设 10–100）与 **Pin 钉选区**（默认上限 200，可设 20–500），支持拖拽排序、多选、临时 Pin 到期自动降级。
- **无感粘贴**：呼出前捕获目标窗口，粘贴时归还焦点并模拟按键；支持按应用映射粘贴快捷键（如终端 `Shift+Insert`）、可选粘贴后恢复原剪贴板；管理员窗口自动检测并提示降级为仅复制。
- 删除/清空后 5 秒内可撤销（Toast 或 `Ctrl+Z`）。
- **FIFO / LIFO 队列模式**：`Alt+Q` 按顺序连续粘贴，带序号徽标与已消费置灰。

### 格式转换管线
- 文本清洗：去富文本样式、清理 NBSP/零宽字符、合并多余空行、修剪首尾空白、全角标点转半角。
- 代码与日志：去公共缩进、包裹 Markdown 代码块、提取报错行（含前后 3 行上下文）。
- URL：剥离跟踪参数（`utm_*` / `spm` / `fbclid` 等，可自定义规则）、转为 Markdown 链接。
- 颜色 HEX / RGB / HSL 互转；多选合并（换行拼接、编号列表、Markdown 引用、JSON 数组、CSV 等）。
- 另存为导出 `.txt` / `.md` / `.json` / `.png` / `.jpg`。

### 隐私与敏感数据保护
- 8 类内置脱敏规则：云服务密钥前缀、通用 Token/JWT、SSH/PEM 私钥块、手机号、邮箱、身份证号（校验位）、银行卡（Luhn 校验）、Windows 用户目录路径；支持用户自定义正则规则。
- 未 Pin 的敏感条目默认**仅存内存**，数据库里只有脱敏摘要，退出/重启即消失；也可配置为完全不记录。
- Pin 的敏感条目自动用 **Windows DPAPI**（当前用户）加密落盘，重启后可正常还原粘贴。
- 前端界面、搜索、日志、MCP 均永不接触敏感原文。

### 截图、贴图与 OCR
- `Alt+W` 静默抓拍前台窗口（不抢焦点），`Alt+X` 区域截图（全屏应用自动降级为窗口抓拍）。
- 原生置顶贴图小窗：拖拽、滚轮缩放、`Ctrl/Shift+滚轮` 调透明度。
- 按需本地 Windows OCR（`Windows.Media.Ocr`），识别结果中的敏感信息同样走内存隔离存储。

### 外观与设置
- 9 大设置分区：通用、热键（实时录制与冲突高亮）、采集、粘贴、隐私、截图、数据、MCP、关于。
- 浅色/深色/跟随系统主题、高对比度、减少动画、中英文双语（`zh-CN` / `en-US`）实时切换；开机自启动（仅驻留托盘）。

## 安装

### 方式一：GitHub Releases（推荐）
从 [Releases](../../releases) 下载 `ShelfClip_0.1.0_x64-setup.exe`，双击安装（免 UAC，当前用户安装；若系统缺失 WebView2 运行时会自动拉取在线 Bootstrapper）。

### 方式二：自行构建
需要 Windows + Rust 工具链 + Node.js：

```powershell
npm ci
npm run tauri:build
```

产物在 `src-tauri\target\release\bundle\nsis\`。离线环境可用内嵌 WebView2 的变体：

```powershell
npm run tauri:build:offline
```

## 让 AI 读你的剪贴板（MCP 接入）

MCP 接口默认关闭，需手动开启：

1. 打开 ShelfClip 主面板 → **设置（⚙）→ MCP** → 开启「允许本地 AI 工具通过 stdio 只读检索」。
2. 点击「**复制配置**」，把生成的 JSON 粘贴到 AI 客户端（如 Claude Desktop、Cursor）的 `mcpServers` 配置中。配置形如：

```json
{
  "mcpServers": {
    "shelfclip": {
      "command": "<安装目录>\\shelfclip.exe",
      "args": ["--mcp-stdio"]
    }
  }
}
```

暴露的只读能力：
- 工具：`list_clips`（脱敏摘要列表）、`search_clips`（检索摘要与非敏感正文）、`get_clip`（单条详情，敏感条目绝不解密）。
- 资源：`shelfclip://queue/recent`（最近 20 条暂存摘要）、`shelfclip://pinned/list`（前 50 条 Pin 摘要）。

安全控制：纯本地 stdio 传输，不监听任何网络端口；开启后主面板顶部常驻 `MCP` 徽标与一键关闭按钮，关闭后立刻拦截下一次调用；每次访问写入本地审计记录（不含正文）。

## 隐私设计

- **100% 本地**：数据保存在 `%LOCALAPPDATA%\ShelfClip\`（SQLite 主库 + 图片缓存 + 日志），零遥测、零后台联网、不内置自动更新。
- **敏感隔离**：见上文「隐私与敏感数据保护」——内存隔离、DPAPI 加密、脱敏摘要三层防线。
- **最小权限**：Tauri 权限声明仅开放必要的窗口操作；资源协议范围限定在自身缓存目录。
- **损坏兜底**：数据库损坏时自动备份并重建可用空库。

## 快捷键（默认，均可在设置中改绑或禁用）

| 热键 | 功能 |
| --- | --- |
| `Alt+V` | 呼出 / 隐藏主面板 |
| `Alt+Q` | 队列模式按顺序粘贴下一条 |
| `Alt+W` | 静默抓拍当前前台窗口 |
| `Alt+X` | 区域截图 |

面板内：`↑`/`↓` 移动，`Enter` 无感粘贴，`Shift+Enter` 纯文本粘贴，`Ctrl+Enter` 脱敏粘贴，`Ctrl+C` 仅复制，`Ctrl+P` 钉选，`Delete` 删除，`Ctrl+Z` 撤销，`Ctrl+F` 或直接输入搜索，`Esc` 关闭。

## 开发

```powershell
npm ci                 # 安装前端依赖
npm run dev            # 仅前端开发服务器
npm run build          # 类型检查 + 前端构建
cargo test --manifest-path src-tauri/Cargo.toml   # Rust 单元测试
npm run tauri:build    # 打包 NSIS 安装包
npm run perf:regression  # 性能回归（冷启动、呼出延迟、包体积）
```

仓库结构：`src/` 前端（React/TS），`src-tauri/` Rust 后端，`docs/` 交付说明与各阶段验收报告，`spikes/` Phase 0 技术验证代码（见其 README），根目录两份 `shelfclip-*提示词文档*.md` 是开发过程留档。

更完整的功能清单、命令行参数与手动验证清单见 [docs/v0.1.0-delivery-guide.md](docs/v0.1.0-delivery-guide.md)。

## 许可证

本项目采用 [MIT 许可证](LICENSE) 开源。
