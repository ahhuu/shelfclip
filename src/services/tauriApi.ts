import { invoke } from "@tauri-apps/api/core";
import type { ClipItem, Zone } from "../types/clip";
import type {
  AppBootstrapInfo,
  AppSettings,
  CacheCleanupReport,
  CaptureOutcome,
  ClipItemDetail,
  CopyMode,
  DeleteOutcome,
  EditImageSaveMode,
  EditedImageOutcome,
  HotkeyAction,
  HotkeyStatus,
  McpAccessLog,
  McpStatusInfo,
  OcrLanguageInfo,
  OcrLayoutOutcome,
  OcrOutcome,
  PasteOutcome,
  PauseStatus,
  PinExportOutcome,
  PinExportSummary,
  PinImportOutcome,
  PinOverlayOutcome,
  QueueOrder,
  QueuePasteOutcome,
  RegionCommitAction,
  RegionSessionInfo,
  RuleKind,
  RuleRecord,
  SaveFileFormat,
  SaveFileOutcome,
  TransformAction,
  TransformOptions,
  TransformOutcome,
  TransformOutputMode,
} from "../types/ipc";

/** 获取应用启动自检信息（版本、OS 兼容状态、本地数据目录、采集状态） */
export function fetchAppBootstrapInfo(): Promise<AppBootstrapInfo> {
  return invoke<AppBootstrapInfo>("get_app_bootstrap_info");
}

/** 读取单条记录的完整详情（敏感条目仅返回脱敏文本） */
export function getClipItemDetail(itemId: string): Promise<ClipItemDetail> {
  return invoke<ClipItemDetail>("get_clip_item_detail", { itemId });
}

/** 打开或复用独立自适应大小的详情预览窗口 */
export function openClipDetailWindow(itemId: string): Promise<void> {
  return invoke<void>("open_clip_detail_window", { itemId });
}

/** 列出指定分区或全部条目的脱敏元数据（支持关键词过滤） */
export function listClipItems(
  zone?: Zone,
  search?: string
): Promise<ClipItem[]> {
  return invoke<ClipItem[]>("list_clip_items", {
    zone: zone ?? null,
    search: search && search.trim().length > 0 ? search.trim() : null,
  });
}

/** 批量软删除条目（支持 5 秒内撤销） */
export function deleteClipItems(ids: string[]): Promise<DeleteOutcome> {
  return invoke<DeleteOutcome>("delete_clip_items", { ids });
}

/** 软清空暂存队列（Pin 区不受影响，支持 5 秒内撤销） */
export function clearQueueItems(): Promise<DeleteOutcome> {
  return invoke<DeleteOutcome>("clear_queue_items");
}

/** 撤销最近一次软删除或清空操作 */
export function undoLastDelete(undoId?: number | null): Promise<number> {
  return invoke<number>("undo_last_delete", { undoId: undoId ?? null });
}

/** 切换条目 Pin 状态（敏感条目由后端自动执行 Memory <-> DPAPI 迁移） */
export function setClipItemPinned(
  itemId: string,
  pinned: boolean,
  pinExpiresAt?: number | null
): Promise<void> {
  return invoke<void>("set_clip_item_pinned", {
    itemId,
    pinned,
    pinExpiresAt: pinExpiresAt ?? null,
  });
}

/** 更新条目在分区内的拖拽显示顺序 */
export function reorderClipItem(
  itemId: string,
  newPosition: number
): Promise<void> {
  return invoke<void>("reorder_clip_item", { itemId, newPosition });
}

/** 切换剪贴板采集暂停/恢复状态 */
export function setCapturePaused(
  paused: boolean,
  durationMinutes?: number
): Promise<PauseStatus> {
  return invoke<PauseStatus>("set_capture_paused", {
    paused,
    durationMinutes: durationMinutes ?? null,
  });
}

/** 按指定模式将条目安全写入剪贴板（敏感原文仅在 Rust 侧处理） */
export function copyClipItem(itemId: string, mode: CopyMode): Promise<void> {
  return invoke<void>("copy_clip_item", { itemId, mode });
}

/** 无感粘贴条目到呼出前的外部目标窗口 */
export function pasteClipItem(
  itemId: string,
  mode: CopyMode
): Promise<PasteOutcome> {
  return invoke<PasteOutcome>("paste_clip_item", { itemId, mode });
}

/** 隐藏主面板到托盘（自动切换 WebView2 低内存目标） */
export function hideMainPanel(): Promise<void> {
  return invoke<void>("hide_main_panel");
}

/** 切换队列消费模式（FIFO） */
export function setQueueModeEnabled(enabled: boolean): Promise<void> {
  return invoke<void>("set_queue_mode_enabled", { enabled });
}

/** 切换队列消费顺序（fifo / lifo） */
export function setQueueOrder(order: QueueOrder): Promise<QueueOrder> {
  return invoke<QueueOrder>("set_queue_order", { order });
}

/** 重置暂存区全部已消费标记 */
export function resetQueueConsumed(): Promise<number> {
  return invoke<number>("reset_queue_consumed");
}

/** 手动触发一次队列消费粘贴 */
export function triggerQueuePaste(): Promise<QueuePasteOutcome> {
  return invoke<QueuePasteOutcome>("trigger_queue_paste");
}

/** 临时暂停或恢复主面板失焦自动隐藏（打开右键菜单/弹窗时调用） */
export function setAutoHideSuspended(suspended: boolean): Promise<void> {
  return invoke<void>("set_auto_hide_suspended", { suspended });
}

/** 执行单条或多条条目的格式转换 */
export function transformClipItems(
  itemIds: string[],
  action: TransformAction,
  outputMode: TransformOutputMode,
  options?: TransformOptions
): Promise<TransformOutcome> {
  return invoke<TransformOutcome>("transform_clip_items", {
    itemIds,
    action,
    outputMode,
    options: options ?? null,
  });
}

/** 调用系统原生「另存为」对话框导出条目 */
export function saveClipsAsFile(
  itemIds: string[],
  format: SaveFileFormat
): Promise<SaveFileOutcome> {
  return invoke<SaveFileOutcome>("save_clips_as_file", { itemIds, format });
}

/** 读取全量应用设置 */
export function getAppSettings(): Promise<AppSettings> {
  return invoke<AppSettings>("get_app_settings");
}

/** 保存全量应用设置 */
export function updateAppSettings(settings: AppSettings): Promise<AppSettings> {
  return invoke<AppSettings>("update_app_settings", { settings });
}

/** 更新单个全局热键并重新注册 */
export function updateHotkey(
  action: HotkeyAction,
  shortcut: string
): Promise<HotkeyStatus[]> {
  return invoke<HotkeyStatus[]>("update_hotkey", { action, shortcut });
}

/** 一键恢复默认热键 */
export function resetHotkeys(): Promise<HotkeyStatus[]> {
  return invoke<HotkeyStatus[]>("reset_hotkeys");
}

/** 查询规则列表 */
export function listRules(kind?: RuleKind): Promise<RuleRecord[]> {
  return invoke<RuleRecord[]>("list_rules", { kind: kind ?? null });
}

/** 切换规则启用状态 */
export function setRuleEnabled(id: string, enabled: boolean): Promise<void> {
  return invoke<void>("set_rule_enabled", { id, enabled });
}

/** 新增或编辑自定义规则 */
export function saveCustomRule(
  kind: RuleKind,
  name: string,
  pattern: string,
  id?: string
): Promise<RuleRecord> {
  return invoke<RuleRecord>("save_custom_rule", {
    kind,
    name,
    pattern,
    id: id ?? null,
  });
}

/** 删除自定义规则 */
export function deleteCustomRule(id: string): Promise<void> {
  return invoke<void>("delete_custom_rule", { id });
}

/** 在资源管理器中打开数据目录 */
export function openDataDir(): Promise<void> {
  return invoke<void>("open_data_dir");
}

/** 清空全部剪贴板数据（保留设置与规则） */
export function clearAllData(): Promise<number> {
  return invoke<number>("clear_all_data");
}

/** 读取开机自启动状态 */
export function getAutostartEnabled(): Promise<boolean> {
  return invoke<boolean>("get_autostart_enabled");
}

/** 设置开机自启动开关 */
export function setAutostartEnabled(enabled: boolean): Promise<boolean> {
  return invoke<boolean>("set_autostart_enabled", { enabled });
}

/** 导出前统计 Pin 区与敏感条目数量 */
export function inspectPinExportSummary(): Promise<PinExportSummary> {
  return invoke<PinExportSummary>("inspect_pin_export_summary");
}

/** 导出 Pin 区为 JSON（敏感条目仅脱敏导出或跳过） */
export function exportPinItems(
  includeSensitiveRedacted: boolean
): Promise<PinExportOutcome> {
  return invoke<PinExportOutcome>("export_pin_items", {
    includeSensitiveRedacted,
  });
}

/** 从 JSON 导入 Pin 区 */
export function importPinItems(): Promise<PinImportOutcome> {
  return invoke<PinImportOutcome>("import_pin_items");
}

/** 静默抓拍当前前台窗口 */
export function captureForegroundWindow(): Promise<CaptureOutcome> {
  return invoke<CaptureOutcome>("capture_foreground_window");
}

/** 静默抓拍当前显示器全屏 */
export function captureCurrentMonitor(): Promise<CaptureOutcome> {
  return invoke<CaptureOutcome>("capture_current_monitor");
}

/** 触发区域截图（全屏应用自动降级为窗口静默抓拍） */
export function captureRegion(): Promise<CaptureOutcome> {
  return invoke<CaptureOutcome>("capture_region");
}

/** 获取当前活动区域截图冻结帧会话信息 */
export function getRegionCaptureSession(): Promise<RegionSessionInfo | null> {
  return invoke<RegionSessionInfo | null>("get_region_capture_session");
}

/** 提交区域截图裁剪标注结果 */
export function commitRegionCapture(
  sessionId: string,
  pngBase64: string,
  action: RegionCommitAction
): Promise<CaptureOutcome> {
  return invoke<CaptureOutcome>("commit_region_capture", {
    sessionId,
    pngBase64,
    action,
  });
}

/** 取消当前区域截图会话并关闭覆盖层 */
export function cancelRegionCapture(sessionId?: string): Promise<void> {
  return invoke<void>("cancel_region_capture", {
    sessionId: sessionId ?? null,
  });
}

/** 保存预览大图裁剪/标注后的图片 */
export function saveEditedImage(
  itemId: string,
  pngBase64: string,
  mode: EditImageSaveMode
): Promise<EditedImageOutcome> {
  return invoke<EditedImageOutcome>("save_edited_image", {
    itemId,
    pngBase64,
    mode,
  });
}

/** 将指定图片作为独立无边框置顶贴图小窗显示 */
export function pinImageOverlay(itemId: string): Promise<PinOverlayOutcome> {
  return invoke<PinOverlayOutcome>("pin_image_overlay", { itemId });
}

/** 关闭全部已打开的贴图置顶小窗 */
export function closeAllPinOverlays(): Promise<number> {
  return invoke<number>("close_all_pin_overlays");
}

/** 对图片条目执行按需 Windows OCR 提取文字并存为新卡片 */
export function ocrImageItem(
  itemId: string,
  languageTag?: string
): Promise<OcrOutcome> {
  return invoke<OcrOutcome>("ocr_image_item", {
    itemId,
    languageTag: languageTag ?? null,
  });
}

/** 识别图片词级 OCR 布局（用于详情窗口图上划词与右侧对照栏，不生成新卡片） */
export function ocrImageLayout(
  itemId: string,
  languageTag?: string
): Promise<OcrLayoutOutcome> {
  return invoke<OcrLayoutOutcome>("ocr_image_layout", {
    itemId,
    languageTag: languageTag ?? null,
  });
}

/** 列出当前系统已安装的 OCR 语言包 */
export function listOcrLanguages(): Promise<OcrLanguageInfo[]> {
  return invoke<OcrLanguageInfo[]>("list_ocr_languages");
}

/** 打开 Windows 语言与区域设置页 */
export function openLanguageSettings(): Promise<void> {
  return invoke<void>("open_language_settings");
}

/** 手动执行过期未 Pin 图片与无主缓存文件清理 */
export function runCacheCleanup(): Promise<CacheCleanupReport> {
  return invoke<CacheCleanupReport>("run_cache_cleanup");
}

/** 读取本地只读 MCP 状态、可执行路径与配置片段 */
export function getMcpStatus(): Promise<McpStatusInfo> {
  return invoke<McpStatusInfo>("get_mcp_status");
}

/** 开启或关闭本地只读 MCP 接口（实时生效） */
export function setMcpEnabled(enabled: boolean): Promise<boolean> {
  return invoke<boolean>("set_mcp_enabled", { enabled });
}

/** 读取最近的 MCP 访问审计记录 */
export function listMcpAccessLogs(limit?: number): Promise<McpAccessLog[]> {
  return invoke<McpAccessLog[]>("list_mcp_access_logs", {
    limit: limit ?? 50,
  });
}

/** 清空 MCP 访问审计记录 */
export function clearMcpAccessLogs(): Promise<number> {
  return invoke<number>("clear_mcp_access_logs");
}
