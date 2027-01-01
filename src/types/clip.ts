/** 条目所在分区 */
export type Zone = "queue" | "pinned";

/** 剪贴板主类型 */
export type ContentType =
  | "text"
  | "code"
  | "log"
  | "url"
  | "color"
  | "image"
  | "files";

/** 正文存储策略 */
export type StorageMode = "plain" | "memory" | "dpapi";

/** 脱敏卡片列表项（与 Rust db::models::ClipItem 严格对齐，不含敏感原文） */
export interface ClipItem {
  id: string;
  zone: Zone;
  content_type: ContentType;
  feature_tags: string[];
  preview_text: string | null;
  content_hash: string;
  source_app: string | null;
  source_title: string | null;
  has_sensitive: boolean;
  sensitive_tags: string[];
  storage_mode: StorageMode;
  position: number;
  consumed_at: number | null;
  pin_expires_at: number | null;
  last_used_at: number | null;
  use_count: number;
  created_at: number;
  thumb_path: string | null;
  width: number | null;
  height: number | null;
}
