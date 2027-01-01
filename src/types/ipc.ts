/** 系统兼容性探测信息（由 Rust 后端返回） */
export interface OsCompatInfo {
  display_version: string;
  build_number: number;
  is_windows_11: boolean;
  transparency_enabled: boolean;
  backdrop_mode: "acrylic" | "solid_fallback";
}

/** 本地数据与缓存目录路径（位于 %LOCALAPPDATA%\ShelfClip） */
export interface AppPathsInfo {
  root_dir: string;
  db_path: string;
  images_dir: string;
  thumbs_dir: string;
  logs_dir: string;
}

/** 剪贴板写入模式（与 Rust CopyMode 枚举对齐） */
export type CopyMode =
  | "original"
  | "plain_text"
  | "redacted"
  | "image_body_only"
  | "image_path_only"
  | "image_as_file";

/** 无感粘贴执行状态 */
export type PasteStatus = "pasted" | "uipi_blocked" | "copied_only";

/** 无感粘贴返回结果 */
export interface PasteOutcome {
  status: PasteStatus;
  target_process: string | null;
  focus_restored: boolean;
  message: string;
}

/** 队列消费顺序 */
export type QueueOrder = "fifo" | "lifo";

/** 队列粘贴执行状态 */
export type QueuePasteStatus =
  | "pasted"
  | "empty"
  | "disabled"
  | "uipi_blocked"
  | "copied_only";

/** 队列粘贴结果事件载荷 */
export interface QueuePasteOutcome {
  status: QueuePasteStatus;
  item_id: string | null;
  remaining: number;
  target_process: string | null;
  message: string;
}

/** 格式转换动作（与 Rust TransformAction 枚举对齐） */
export type TransformAction =
  | "strip_formatting"
  | "clean_invisible_chars"
  | "collapse_blank_lines"
  | "trim_whitespace"
  | "normalize_punctuation"
  | "dedent"
  | "wrap_code_block"
  | "extract_error_lines"
  | "strip_url_tracking"
  | "url_to_markdown"
  | "color_to_hex"
  | "color_to_rgb"
  | "color_to_hsl"
  | "merge_newlines"
  | "merge_numbered"
  | "merge_bulleted"
  | "merge_blockquote"
  | "merge_json_array"
  | "merge_csv_column"
  | "redact_safe";

/** 转换输出模式 */
export type TransformOutputMode = "paste" | "copy_only" | "save_as_new";

/** 转换可选参数 */
export interface TransformOptions {
  language?: string;
  context_lines?: number;
}

/** 格式转换结果 */
export interface TransformOutcome {
  output_mode: TransformOutputMode;
  paste_status: PasteStatus | null;
  new_item_id: string | null;
  message: string;
}

/** 另存为目标格式 */
export type SaveFileFormat = "txt" | "md" | "json" | "png" | "jpg";

/** 另存为结果 */
export interface SaveFileOutcome {
  saved: boolean;
  path: string | null;
  message: string;
}

/** 软删除/清空返回结果（支持 5 秒撤销） */
export interface DeleteOutcome {
  deleted_count: number;
  undo_id: number | null;
}

/** 剪贴板采集暂停状态 */
export interface PauseStatus {
  paused: boolean;
  resume_at_ms: number | null;
}

/** 后端广播的剪贴板变更事件（脱敏元数据，不含正文） */
export interface ClipboardUpdatedEvent {
  item_id: string;
  content_type: string;
  deduplicated: boolean;
}

/** 单个全局热键动作标识 */
export type HotkeyAction =
  | "toggle_panel"
  | "queue_paste"
  | "capture_window"
  | "capture_region"
  | "toggle_pause";

/** 可编辑规则类别 */
export type RuleKind = "blacklist_process" | "redact" | "url_tracking_param";

/** 可编辑规则记录 */
export interface RuleRecord {
  id: string;
  kind: RuleKind;
  name: string;
  pattern: string;
  enabled: boolean;
  builtin: boolean;
}

/** 全量应用设置（与 Rust AppSettings 对齐） */
export interface AppSettings {
  popup_position_mode: "cursor" | "dock_right" | "fixed";
  queue_limit: number;
  pin_limit: number;
  image_cache_retention_days: number;
  pause_restore_on_restart: boolean;
  queue_order: QueueOrder;
  language: "zh-CN" | "en-US";
  theme: "system" | "dark" | "light";
  max_text_bytes: number;
  max_image_pixels: number;
  record_window_title: boolean;
  paste_delay_ms: number;
  restore_clipboard_after_paste: boolean;
  transform_default_action: TransformOutputMode;
  app_paste_shortcuts: Record<string, string>;
  sensitive_storage_policy: "memory" | "skip";
  capture_include_cursor: boolean;
  capture_win10_fallback: "wgc" | "print_window";
  glass_material: "acrylic" | "mica" | "tabbed" | "solid";
  glass_opacity: number;
  glass_blur_px: number;
  glass_saturation: number;
  glass_specular: boolean;
}

/** 单个全局热键注册状态 */
export interface HotkeyStatus {
  action: HotkeyAction;
  display_name: string;
  shortcut: string;
  registered: boolean;
  error: string | null;
}

/** 呼出前捕获的外部目标窗口信息 */
export interface TargetWindowInfo {
  hwnd: number;
  pid: number;
  process_name: string;
  window_title: string;
  self_elevated: boolean;
  target_elevated: boolean;
  uipi_blocked: boolean;
}

/** 应用启动自检信息 */
export interface AppBootstrapInfo {
  app_name: string;
  app_version: string;
  os_compat: OsCompatInfo;
  paths: AppPathsInfo;
  db_schema_version: number;
  queue_count: number;
  pinned_count: number;
  queue_limit: number;
  pin_limit: number;
  pause_status: PauseStatus;
  hotkeys: HotkeyStatus[];
  queue_mode_enabled: boolean;
  queue_order: QueueOrder;
  transform_default_action: TransformOutputMode;
  mcp_enabled: boolean;
  theme: "system" | "dark" | "light";
  language: "zh-CN" | "en-US";
  glass_material: "acrylic" | "mica" | "tabbed" | "solid";
  glass_opacity: number;
  glass_blur_px: number;
  glass_saturation: number;
  glass_specular: boolean;
}

/** Pin 区导出前摘要 */
export interface PinExportSummary {
  total_pins: number;
  text_pins: number;
  sensitive_pins: number;
  skipped_image_pins: number;
}

/** Pin 区导出结果 */
export interface PinExportOutcome {
  exported: number;
  skipped_sensitive: number;
  skipped_images: number;
  cancelled: boolean;
  path: string | null;
  message: string;
}

/** Pin 区导入结果 */
export interface PinImportOutcome {
  imported: number;
  skipped_duplicates: number;
  skipped_limit: number;
  cancelled: boolean;
  message: string;
}

/** 静默抓拍/截图完成事件与结果 */
export interface CaptureOutcome {
  ok: boolean;
  item_id: string | null;
  width: number;
  height: number;
  mode: string;
  deduplicated: boolean;
  focus_unchanged: boolean;
  hdr_display: boolean;
  message: string;
}

/** 贴图置顶小窗结果 */
export interface PinOverlayOutcome {
  window_count: number;
  width: number;
  height: number;
  message: string;
}

/** 已安装的 Windows OCR 语言包 */
export interface OcrLanguageInfo {
  tag: string;
  display_name: string;
}

/** OCR 执行结果 */
export interface OcrOutcome {
  ok: boolean;
  item_id: string | null;
  language_tag: string | null;
  char_count: number;
  missing_language_pack: boolean;
  message: string;
}

/** OCR 单个词（或单个汉字）的归一化边界框（0..1，相对原始图片尺寸） */
export interface OcrWordBox {
  text: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

/** OCR 文本行及其词级边界框集合 */
export interface OcrLineBox {
  text: string;
  x: number;
  y: number;
  w: number;
  h: number;
  words: OcrWordBox[];
}

/** 详情窗口图上划词与对照栏使用的 OCR 布局结果（不创建新卡片） */
export interface OcrLayoutOutcome {
  ok: boolean;
  language_tag: string | null;
  full_text: string;
  lines: OcrLineBox[];
  missing_language_pack: boolean;
  message: string;
}

/** 缓存与启动清理统计报告 */
export interface CacheCleanupReport {
  removed_memory_items: number;
  demoted_expired_pins: number;
  evicted_queue_items: number;
  removed_expired_images: number;
  removed_orphan_files: number;
}

/** 本地只读 MCP 状态与客户端配置信息 */
export interface McpStatusInfo {
  enabled: boolean;
  transport: "stdio";
  executable_path: string;
  config_snippet: string;
  recent_log_count: number;
}

/** 独立详情预览窗口返回载荷（敏感条目仅含脱敏文本） */
export interface ClipItemDetail {
  item: import("./clip").ClipItem;
  full_text: string | null;
  file_path: string | null;
  files_list: string[];
  char_count: number;
  line_count: number;
  truncated: boolean;
  redacted: boolean;
}

/** 本地只读 MCP 访问审计记录（不含剪贴板正文） */
export interface McpAccessLog {
  id: number;
  created_at: number;
  client_name: string | null;
  method: string;
  tool_name: string | null;
  args_summary: string | null;
  result_count: number;
  status: string;
}

/** 区域截图冻结帧会话信息 */
export interface RegionSessionInfo {
  session_id: string;
  image_path: string;
  frame_width: number;
  frame_height: number;
  monitor_left: number;
  monitor_top: number;
  monitor_width: number;
  monitor_height: number;
  hdr_display: boolean;
}

/** 区域截图覆盖层提交动作 */
export type RegionCommitAction = "finish" | "pin_float" | "save_as";

/** 预览大图编辑保存模式 */
export type EditImageSaveMode = "new_card" | "overwrite" | "copy_only";

/** 预览大图裁剪/标注保存结果 */
export interface EditedImageOutcome {
  ok: boolean;
  item_id: string | null;
  width: number;
  height: number;
  message: string;
}
