import type { ClipItem, ContentType } from "../types/clip";

/** 类型微标显示信息 */
export interface ContentTypeMeta {
  label: string;
  colorVar: string;
}

const CONTENT_TYPE_META: Record<ContentType, { zh: string; en: string; colorVar: string }> = {
  text: { zh: "文本", en: "Text", colorVar: "var(--type-text)" },
  code: { zh: "代码", en: "Code", colorVar: "var(--type-code)" },
  log: { zh: "日志", en: "Log", colorVar: "var(--type-log)" },
  url: { zh: "链接", en: "Link", colorVar: "var(--type-url)" },
  color: { zh: "色值", en: "Color", colorVar: "var(--type-color)" },
  image: { zh: "图片", en: "Image", colorVar: "var(--type-image)" },
  files: { zh: "文件", en: "Files", colorVar: "var(--type-files)" },
};

const SENSITIVE_TAG_LABELS: Record<string, { zh: string; en: string }> = {
  private_key: { zh: "私钥", en: "Private key" },
  cloud_key: { zh: "云密钥", en: "Cloud key" },
  generic_token: { zh: "令牌/密码", en: "Token/Secret" },
  id_card_cn: { zh: "身份证号", en: "ID card" },
  bank_card: { zh: "银行卡号", en: "Bank card" },
  phone_cn: { zh: "手机号", en: "Phone" },
  email: { zh: "邮箱", en: "Email" },
  win_user_path: { zh: "用户目录", en: "User path" },
};

const STANDALONE_COLOR_RE =
  /^(?:#(?:[0-9a-f]{3}|[0-9a-f]{6}|[0-9a-f]{8})|(?:rgba?|hsla?)\([^)]+\))$/i;

/** 返回类型对应的极简微标名称与低饱和色变量 */
export function formatContentTypeMeta(
  contentType: ContentType,
  lang: "zh-CN" | "en-US" = "zh-CN"
): ContentTypeMeta {
  const entry = CONTENT_TYPE_META[contentType] ?? CONTENT_TYPE_META.text;
  return {
    label: lang === "en-US" ? entry.en : entry.zh,
    colorVar: entry.colorVar,
  };
}

/** 格式化相对时间（中英文双语） */
export function formatRelativeTime(
  epochMs: number,
  lang: "zh-CN" | "en-US" = "zh-CN"
): string {
  const diffSeconds = Math.max(0, Math.floor((Date.now() - epochMs) / 1000));
  if (lang === "en-US") {
    if (diffSeconds < 45) return "Just now";
    const diffMinutes = Math.floor(diffSeconds / 60);
    if (diffMinutes < 60) return `${diffMinutes}m ago`;
    const diffHours = Math.floor(diffMinutes / 60);
    if (diffHours < 24) return `${diffHours}h ago`;
    const diffDays = Math.floor(diffHours / 24);
    if (diffDays < 30) return `${diffDays}d ago`;
    return new Date(epochMs).toLocaleDateString("en-US");
  }
  if (diffSeconds < 45) return "刚刚";
  const diffMinutes = Math.floor(diffSeconds / 60);
  if (diffMinutes < 60) return `${diffMinutes} 分钟前`;
  const diffHours = Math.floor(diffMinutes / 60);
  if (diffHours < 24) return `${diffHours} 小时前`;
  const diffDays = Math.floor(diffHours / 24);
  if (diffDays < 30) return `${diffDays} 天前`;
  return new Date(epochMs).toLocaleDateString("zh-CN");
}

/** 若预览文本为合法 CSS 色值则返回该字符串，用于在卡片左侧渲染实时色块圆点 */
export function extractValidColor(preview: string | null): string | null {
  if (!preview) return null;
  const trimmed = preview.trim();
  if (!STANDALONE_COLOR_RE.test(trimmed)) return null;
  return trimmed;
}

/** 将命中敏感类别数组格式化为双语悬浮提示 */
export function formatSensitiveTags(
  tags: string[],
  lang: "zh-CN" | "en-US" = "zh-CN"
): string {
  if (tags.length === 0) return lang === "en-US" ? "Sensitive data" : "敏感信息";
  return tags
    .map((tag) => {
      if (tag.startsWith("custom:")) {
        return lang === "en-US" ? "Custom sensitive rule" : "自定义敏感规则";
      }
      const entry = SENSITIVE_TAG_LABELS[tag];
      if (!entry) return tag;
      return lang === "en-US" ? entry.en : entry.zh;
    })
    .join(" / ");
}

/** 精简来源进程名（去除 .exe 后缀以保持卡片克制清爽） */
export function formatSourceApp(
  sourceApp: string | null,
  lang: "zh-CN" | "en-US" = "zh-CN"
): string {
  if (!sourceApp) return lang === "en-US" ? "Unknown" : "未知来源";
  return sourceApp.replace(/\.exe$/i, "");
}

/**
 * 计算拖拽后的分数索引 position（列表按 position 倒序排列，顶部值更大）。
 * 仅修改单个被拖拽条目的 position，避免全表重排。
 */
export function computeReorderedPosition(
  items: ClipItem[],
  fromIndex: number,
  toIndex: number
): number {
  const step = 1024;
  if (items.length <= 1 || fromIndex === toIndex) {
    return items[fromIndex]?.position ?? step;
  }

  const reordered = [...items];
  const [moved] = reordered.splice(fromIndex, 1);
  if (!moved) return step;
  reordered.splice(toIndex, 0, moved);

  const above = reordered[toIndex - 1];
  const below = reordered[toIndex + 1];

  if (!above && below) {
    return below.position + step;
  }
  if (above && !below) {
    return above.position - step;
  }
  if (above && below) {
    return (above.position + below.position) / 2;
  }
  return step;
}
