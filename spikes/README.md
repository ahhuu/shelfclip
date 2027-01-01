# spikes/ — Phase 0 技术验证代码

这里是 ShelfClip 开发初期（Phase 0）的技术验证（spike）代码，**不是产品代码**，不参与正式构建，也不需要维护。保留它们是为了记录关键技术选型的验证过程和结论。

| 目录 | 验证内容 |
| --- | --- |
| `spike-clipboard/` | 剪贴板监听、多格式读取与延迟渲染（delayed rendering） |
| `spike-capture/` | Windows Graphics Capture（WGC）窗口/显示器抓拍与缩略图 |
| `spike-paste/` | 无感粘贴：目标窗口焦点归还与模拟按键（Tauri 原型） |
| `spike-window-mem/` | Tauri 窗口显隐的内存占用（WebView2 隐藏态内存目标） |

验证结论见 [docs/phase0-spike-report.md](../docs/phase0-spike-report.md)。正式实现已全部重写进 `src-tauri/`，与这里的代码没有依赖关系；如需清理仓库，可整目录删除而不影响产品。
