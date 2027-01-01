import { useEffect, useLayoutEffect, useRef, useState, type MouseEvent } from "react";
import { useI18n } from "../i18n";
import {
  copyClipItem,
  ocrImageItem,
  openClipDetailWindow,
  openLanguageSettings,
  pasteClipItem,
  pinImageOverlay,
  saveClipsAsFile,
  transformClipItems,
} from "../services/tauriApi";
import { useClipStore } from "../stores/useClipStore";
import { useUiStore } from "../stores/useUiStore";
import type { ClipItem } from "../types/clip";
import type {
  CopyMode,
  SaveFileFormat,
  TransformAction,
  TransformOptions,
  TransformOutputMode,
} from "../types/ipc";

const QUICK_CODE_LANGUAGES: ReadonlyArray<{ label: string; value: string }> = [
  { label: "自动", value: "auto" },
  { label: "Rust", value: "rust" },
  { label: "TS", value: "typescript" },
  { label: "Py", value: "python" },
  { label: "JSON", value: "json" },
  { label: "SQL", value: "sql" },
  { label: "Bash", value: "bash" },
];

/**
 * 卡片右键 / Shift+F10 / hover「更多」触发的格式转换菜单
 *
 * 按选中数量与主类型动态展示对应分组；支持默认输出去向切换与 Alt+点击临时仅复制。
 */
export function TransformMenu() {
  const menuRef = useRef<HTMLDivElement>(null);
  const contextMenu = useUiStore((s) => s.contextMenu);
  const closeContextMenu = useUiStore((s) => s.closeContextMenu);
  const bootstrapInfo = useUiStore((s) => s.bootstrapInfo);
  const showToast = useUiStore((s) => s.showToast);
  const allItems = useClipStore((s) => s.items);
  const loadItems = useClipStore((s) => s.loadItems);
  const { t } = useI18n();

  const defaultMode: TransformOutputMode =
    bootstrapInfo?.transform_default_action ?? "paste";
  const [outputMode, setOutputMode] = useState<TransformOutputMode>(defaultMode);
  const [pos, setPos] = useState<{ left: number; top: number }>({
    left: 12,
    top: 48,
  });

  // 每次打开菜单时同步默认输出去向
  useEffect(() => {
    if (contextMenu) {
      setOutputMode(defaultMode);
    }
  }, [contextMenu, defaultMode]);

  // 精确测量菜单尺寸并将坐标钳位至当前面板可视范围内
  useLayoutEffect(() => {
    if (!contextMenu) return;
    const el = menuRef.current;
    const menuWidth = el ? el.offsetWidth : 232;
    const menuHeight = el ? el.offsetHeight : 300;
    const pad = 8;
    const maxLeft = Math.max(pad, window.innerWidth - menuWidth - pad);
    const maxTop = Math.max(pad, window.innerHeight - menuHeight - pad);
    setPos({
      left: Math.min(Math.max(contextMenu.x, pad), maxLeft),
      top: Math.min(Math.max(contextMenu.y, pad), maxTop),
    });
  }, [contextMenu]);

  // 点击菜单外部区域自动关闭
  useEffect(() => {
    if (!contextMenu) return;
    const handleOutside = (event: globalThis.MouseEvent) => {
      if (
        menuRef.current &&
        event.target instanceof Node &&
        !menuRef.current.contains(event.target)
      ) {
        closeContextMenu();
      }
    };
    window.addEventListener("mousedown", handleOutside);
    return () => window.removeEventListener("mousedown", handleOutside);
  }, [contextMenu, closeContextMenu]);

  if (!contextMenu) return null;

  const itemById = new Map<string, ClipItem>(
    allItems.map((item) => [item.id, item])
  );
  const targetItems = contextMenu.itemIds
    .map((id) => itemById.get(id))
    .filter((item): item is ClipItem => item !== undefined);

  if (targetItems.length === 0) return null;

  const isMulti = targetItems.length > 1;
  const firstItem = targetItems[0];
  const isSingleImage = !isMulti && firstItem?.content_type === "image";
  const isSingleTextLike = !isMulti && !isSingleImage && firstItem !== undefined;

  const hasColorFeature =
    isSingleTextLike &&
    (firstItem.content_type === "color" ||
      firstItem.feature_tags.includes("has_color"));
  const hasUrlFeature =
    isSingleTextLike &&
    (firstItem.content_type === "url" ||
      firstItem.feature_tags.includes("has_url"));
  const isCodeOrLog =
    isSingleTextLike &&
    (firstItem.content_type === "code" || firstItem.content_type === "log");

  const resolveEffectiveMode = (event: MouseEvent): TransformOutputMode => {
    // Alt+点击临时改为「仅复制」，不改变设置默认值
    if (event.altKey && outputMode === "paste") {
      return "copy_only";
    }
    return outputMode;
  };

  const runTransform = async (
    event: MouseEvent,
    action: TransformAction,
    options?: TransformOptions
  ) => {
    const effectiveMode = resolveEffectiveMode(event);
    closeContextMenu();
    try {
      const outcome = await transformClipItems(
        targetItems.map((item) => item.id),
        action,
        effectiveMode,
        options
      );
      if (effectiveMode === "save_as_new") {
        await loadItems();
      }
      const isWarn =
        outcome.paste_status === "uipi_blocked" ||
        outcome.paste_status === "copied_only";
      showToast(outcome.message, isWarn ? "warn" : "default", {
        durationMs: isWarn ? 3500 : 2200,
      });
    } catch (error: unknown) {
      showToast(`转换失败：${String(error)}`, "error", { durationMs: 3200 });
    }
  };

  const runImageCopyOrPaste = async (event: MouseEvent, mode: CopyMode) => {
    if (!firstItem) return;
    const effectiveMode = resolveEffectiveMode(event);
    closeContextMenu();
    try {
      if (effectiveMode === "paste") {
        const outcome = await pasteClipItem(firstItem.id, mode);
        if (outcome.status !== "pasted") {
          showToast(outcome.message, "warn", { durationMs: 3500 });
        }
      } else {
        await copyClipItem(firstItem.id, mode);
        showToast("已按指定形态复制到剪贴板");
      }
    } catch (error: unknown) {
      showToast(`操作失败：${String(error)}`, "error");
    }
  };

  const runSaveAs = async (format: SaveFileFormat) => {
    const ids = targetItems.map((item) => item.id);
    closeContextMenu();
    try {
      const outcome = await saveClipsAsFile(ids, format);
      if (outcome.saved) {
        showToast(outcome.message);
      }
    } catch (error: unknown) {
      showToast(`导出失败：${String(error)}`, "error", { durationMs: 3200 });
    }
  };

  return (
    <div
      ref={menuRef}
      className="transform-menu"
      style={{ left: `${pos.left}px`, top: `${pos.top}px` }}
      role="menu"
      aria-label="格式转换菜单"
      onContextMenu={(event) => event.preventDefault()}
    >
      <div className="transform-menu-header">
        <div className="transform-mode-switch" role="group" aria-label="输出方式">
          <button
            type="button"
            className={`transform-mode-btn ${outputMode === "paste" ? "active" : ""}`}
            onClick={() => setOutputMode("paste")}
          >
            {t.menu.paste}
          </button>
          <button
            type="button"
            className={`transform-mode-btn ${outputMode === "copy_only" ? "active" : ""}`}
            onClick={() => setOutputMode("copy_only")}
          >
            {t.menu.copyOnly}
          </button>
          <button
            type="button"
            className={`transform-mode-btn ${outputMode === "save_as_new" ? "active" : ""}`}
            onClick={() => setOutputMode("save_as_new")}
          >
            {t.menu.saveAsNew}
          </button>
        </div>
        <span className="transform-mode-hint">{t.menu.altHint}</span>
      </div>

      {!isMulti && firstItem && (
        <div className="transform-group">
          <button
            type="button"
            className="transform-item"
            onClick={() => {
              closeContextMenu();
              void openClipDetailWindow(firstItem.id).catch((error: unknown) =>
                showToast(`打开详情失败：${String(error)}`, "error")
              );
            }}
          >
            {t.menu.openDetail}
          </button>
        </div>
      )}

      {isMulti && (
        <div className="transform-group">
          <div className="transform-group-title">
            {t.menu.groupMerge(targetItems.length)}
          </div>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "merge_newlines")}
          >
            {t.menu.mergeNewlines}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "merge_numbered")}
          >
            {t.menu.mergeNumbered}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "merge_bulleted")}
          >
            {t.menu.mergeBulleted}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "merge_blockquote")}
          >
            {t.menu.mergeBlockquote}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "merge_json_array")}
          >
            {t.menu.mergeJson}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "merge_csv_column")}
          >
            {t.menu.mergeCsv}
          </button>
        </div>
      )}

      {isSingleImage && (
        <div className="transform-group">
          <div className="transform-group-title">{t.menu.groupImage}</div>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runImageCopyOrPaste(e, "original")}
          >
            {t.menu.imgSmart}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runImageCopyOrPaste(e, "image_body_only")}
          >
            {t.menu.imgBody}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runImageCopyOrPaste(e, "image_path_only")}
          >
            {t.menu.imgPath}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runImageCopyOrPaste(e, "image_as_file")}
          >
            {t.menu.imgFile}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={() => {
              if (!firstItem) return;
              closeContextMenu();
              void ocrImageItem(firstItem.id)
                .then((outcome) => {
                  if (outcome.missing_language_pack) {
                    showToast(outcome.message, "warn", {
                      durationMs: 5000,
                      actionLabel: t.menu.installLangPack,
                      onAction: () => void openLanguageSettings(),
                    });
                  } else {
                    showToast(outcome.message, outcome.ok ? "default" : "warn", {
                      durationMs: 2600,
                    });
                  }
                })
                .catch((error: unknown) =>
                  showToast(`OCR 失败：${String(error)}`, "error")
                );
            }}
          >
            {t.menu.imgOcr}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={() => {
              if (!firstItem) return;
              closeContextMenu();
              void pinImageOverlay(firstItem.id)
                .then((outcome) =>
                  showToast(outcome.message, "default", { durationMs: 2600 })
                )
                .catch((error: unknown) =>
                  showToast(`贴图失败：${String(error)}`, "error")
                );
            }}
          >
            {t.menu.imgPinFloat}
          </button>
        </div>
      )}

      {isSingleTextLike && firstItem.has_sensitive && (
        <div className="transform-group">
          <div className="transform-group-title">{t.menu.groupPrivacy}</div>
          <button
            type="button"
            className="transform-item safe"
            onClick={(e) => void runTransform(e, "redact_safe")}
          >
            {t.menu.redactSafe}
          </button>
        </div>
      )}

      {hasColorFeature && (
        <div className="transform-group">
          <div className="transform-group-title">{t.menu.groupColor}</div>
          <div className="transform-inline-row">
            <button
              type="button"
              className="transform-chip"
              onClick={(e) => void runTransform(e, "color_to_hex")}
            >
              HEX
            </button>
            <button
              type="button"
              className="transform-chip"
              onClick={(e) => void runTransform(e, "color_to_rgb")}
            >
              RGB
            </button>
            <button
              type="button"
              className="transform-chip"
              onClick={(e) => void runTransform(e, "color_to_hsl")}
            >
              HSL
            </button>
          </div>
        </div>
      )}

      {hasUrlFeature && (
        <div className="transform-group">
          <div className="transform-group-title">{t.menu.groupUrl}</div>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "strip_url_tracking")}
          >
            {t.menu.urlStrip}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "url_to_markdown")}
          >
            {t.menu.urlMd}
          </button>
        </div>
      )}

      {isCodeOrLog && (
        <div className="transform-group">
          <div className="transform-group-title">{t.menu.groupCode}</div>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "dedent")}
          >
            {t.menu.dedent}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "wrap_code_block")}
          >
            {t.menu.wrapAuto}
          </button>
          <div className="transform-inline-row">
            {QUICK_CODE_LANGUAGES.map((lang) => (
              <button
                key={lang.value}
                type="button"
                className="transform-chip"
                onClick={(e) =>
                  void runTransform(e, "wrap_code_block", {
                    language: lang.value,
                  })
                }
              >
                {lang.value === "auto" ? t.menu.autoLang : lang.label}
              </button>
            ))}
          </div>
          <button
            type="button"
            className="transform-item"
            onClick={(e) =>
              void runTransform(e, "extract_error_lines", { context_lines: 3 })
            }
          >
            {t.menu.extractErrors}
          </button>
        </div>
      )}

      {isSingleTextLike && (
        <div className="transform-group">
          <div className="transform-group-title">{t.menu.groupCleanup}</div>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "strip_formatting")}
          >
            {t.menu.stripFormatting}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "clean_invisible_chars")}
          >
            {t.menu.cleanInvisible}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "collapse_blank_lines")}
          >
            {t.menu.collapseBlank}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "trim_whitespace")}
          >
            {t.menu.trimWhitespace}
          </button>
          <button
            type="button"
            className="transform-item"
            onClick={(e) => void runTransform(e, "normalize_punctuation")}
          >
            {t.menu.normalizePunct}
          </button>
        </div>
      )}

      <div className="transform-group">
        <div className="transform-group-title">{t.menu.groupSaveAs}</div>
        <div className="transform-inline-row">
          {isSingleImage ? (
            <>
              <button
                type="button"
                className="transform-chip"
                onClick={() => void runSaveAs("png")}
              >
                .png
              </button>
              <button
                type="button"
                className="transform-chip"
                onClick={() => void runSaveAs("jpg")}
              >
                .jpg
              </button>
            </>
          ) : (
            <>
              <button
                type="button"
                className="transform-chip"
                onClick={() => void runSaveAs("txt")}
              >
                .txt
              </button>
              <button
                type="button"
                className="transform-chip"
                onClick={() => void runSaveAs("md")}
              >
                .md
              </button>
              <button
                type="button"
                className="transform-chip"
                onClick={() => void runSaveAs("json")}
              >
                .json
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
