import { convertFileSrc } from "@tauri-apps/api/core";
import { useSortable } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import type { MouseEvent } from "react";
import { useI18n } from "../i18n";
import {
  copyClipItem,
  ocrImageItem,
  openClipDetailWindow,
  openLanguageSettings,
  pinImageOverlay,
} from "../services/tauriApi";
import { useClipStore } from "../stores/useClipStore";
import { useUiStore } from "../stores/useUiStore";
import type { ClipItem } from "../types/clip";
import type { CopyMode } from "../types/ipc";
import {
  extractValidColor,
  formatContentTypeMeta,
  formatRelativeTime,
  formatSensitiveTags,
  formatSourceApp,
} from "../utils/format";

interface ClipCardProps {
  item: ClipItem;
  isSelected: boolean;
  isFocused: boolean;
  /** 1-9 快速按键帽序号（仅在非队列模式且搜索为空时传递） */
  shortcutNumber?: number;
  /** 队列消费序号徽标（1 表示下一次热键将粘贴的条目） */
  queueNumber?: number;
  /** 当前列表是否处于队列消费模式 */
  isQueueMode?: boolean;
  /** 双击或快捷触发无感粘贴 */
  onTriggerItem: (item: ClipItem, mode: CopyMode) => Promise<void>;
}

/** 单条剪贴板卡片：最多 3 行摘要、类型微标、色值圆点、敏感提示点、缩略图懒加载与悬浮动作条 */
export function ClipCard({
  item,
  isSelected,
  isFocused,
  shortcutNumber,
  queueNumber,
  isQueueMode = false,
  onTriggerItem,
}: ClipCardProps) {
  const handleCardClick = useClipStore((s) => s.handleCardClick);
  const togglePin = useClipStore((s) => s.togglePin);
  const removeItems = useClipStore((s) => s.removeItems);
  const undoDelete = useClipStore((s) => s.undoDelete);
  const openContextMenu = useUiStore((s) => s.openContextMenu);
  const showToast = useUiStore((s) => s.showToast);
  const { lang, t } = useI18n();

  const {
    attributes,
    listeners,
    setNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({ id: item.id });

  const style = {
    transform: CSS.Transform.toString(transform),
    transition,
  };

  const typeMeta = formatContentTypeMeta(item.content_type, lang);
  const swatchColor =
    item.content_type === "color" ? extractValidColor(item.preview_text) : null;
  const thumbUrl =
    item.content_type === "image" && item.thumb_path
      ? convertFileSrc(item.thumb_path)
      : null;
  const isMono = item.content_type === "code" || item.content_type === "log";

  const onClick = (event: MouseEvent<HTMLElement>) => {
    handleCardClick(item.id, event.ctrlKey || event.metaKey, event.shiftKey);
  };

  // 计算右键/更多菜单目标 ID（保持当前分区显示顺序）
  const openMenuForItem = (x: number, y: number) => {
    const store = useClipStore.getState();
    const zoneOrder = store.items.filter((entry) => entry.zone === item.zone);
    let targetIds: string[];
    if (store.selectedIds.includes(item.id)) {
      const selectedSet = new Set(store.selectedIds);
      targetIds = zoneOrder
        .filter((entry) => selectedSet.has(entry.id))
        .map((entry) => entry.id);
    } else {
      store.handleCardClick(item.id, false, false);
      targetIds = [item.id];
    }
    openContextMenu({ x, y, itemIds: targetIds });
  };

  const onContextMenu = (event: MouseEvent<HTMLElement>) => {
    event.preventDefault();
    event.stopPropagation();
    openMenuForItem(event.clientX, event.clientY);
  };

  const handlePinFloat = async () => {
    try {
      const outcome = await pinImageOverlay(item.id);
      showToast(outcome.message, "default", { durationMs: 2600 });
    } catch (error: unknown) {
      showToast(`贴图失败：${String(error)}`, "error");
    }
  };

  const handleOcr = async () => {
    try {
      const outcome = await ocrImageItem(item.id);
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
    } catch (error: unknown) {
      showToast(`OCR 失败：${String(error)}`, "error");
    }
  };

  const handleCopy = async (redacted: boolean) => {
    try {
      await copyClipItem(item.id, redacted ? "redacted" : "original");
      showToast(redacted ? "已复制脱敏文本" : "已复制到剪贴板");
    } catch (error: unknown) {
      showToast(`复制失败：${String(error)}`, "error");
    }
  };

  const handlePin = async () => {
    try {
      await togglePin(item);
      showToast(
        item.zone === "pinned"
          ? "已取消 Pin"
          : item.has_sensitive
            ? "已 Pin（已 DPAPI 加密保存）"
            : "已 Pin 到钉选区"
      );
    } catch (error: unknown) {
      showToast(`Pin 操作失败：${String(error)}`, "error");
    }
  };

  const handleDelete = async () => {
    try {
      const outcome = await removeItems([item.id]);
      if (outcome.deleted_count === 0) return;
      showToast("已删除记录", "default", {
        durationMs: 5000,
        actionLabel: outcome.undo_id !== null ? "撤销" : undefined,
        onAction:
          outcome.undo_id !== null
            ? () => {
                void undoDelete(outcome.undo_id)
                  .then((restored) => {
                    showToast(
                      restored > 0 ? `已恢复 ${restored} 条记录` : "撤销已过期",
                      restored > 0 ? "default" : "warn"
                    );
                  })
                  .catch((error: unknown) => {
                    showToast(`撤销失败：${String(error)}`, "error");
                  });
              }
            : undefined,
      });
    } catch (error: unknown) {
      showToast(`删除失败：${String(error)}`, "error");
    }
  };

  const cardClasses = ["clip-card"];
  if (isSelected) cardClasses.push("selected");
  if (isFocused) cardClasses.push("focused");
  if (isDragging) cardClasses.push("dragging");
  if (item.consumed_at !== null) cardClasses.push("consumed");

  return (
    <article
      ref={setNodeRef}
      style={style}
      data-clip-id={item.id}
      className={cardClasses.join(" ")}
      onClick={onClick}
      onContextMenu={onContextMenu}
      onDoubleClick={() => void onTriggerItem(item, "original")}
      {...attributes}
      {...listeners}
    >
      <div className="card-main">
        {swatchColor && (
          <span
            className="color-swatch"
            style={{ backgroundColor: swatchColor }}
            title={swatchColor}
          />
        )}

        {thumbUrl ? (
          <div className="card-thumb-wrap">
            <img
              src={thumbUrl}
              alt={item.preview_text ?? "剪贴板图片"}
              className="card-thumb"
              loading="lazy"
              decoding="async"
            />
          </div>
        ) : (
          <p className={`card-text ${isMono ? "mono" : ""}`}>
            {item.preview_text ?? "(无预览内容)"}
          </p>
        )}
      </div>

      <div className="card-meta">
        {queueNumber !== undefined && (
          <span
            className={`card-queue-badge ${queueNumber === 1 ? "next" : ""}`}
            title={
              queueNumber === 1
                ? lang === "en-US"
                  ? "Next in queue (press Alt+Q to paste)"
                  : "队列下一项（按 Alt+Q 粘贴）"
                : lang === "en-US"
                  ? `Queue #${queueNumber}`
                  : `队列第 ${queueNumber} 项`
            }
          >
            {queueNumber}
          </span>
        )}
        {isQueueMode && item.consumed_at !== null && (
          <span className="consumed-tag">{t.card.consumed}</span>
        )}
        {shortcutNumber !== undefined && (
          <span className="card-keycap" title={`按 ${shortcutNumber} 快速使用`}>
            {shortcutNumber}
          </span>
        )}
        <span className="type-badge" style={{ color: typeMeta.colorVar }}>
          {typeMeta.label}
        </span>

        {item.has_sensitive && (
          <span
            className="sensitive-dot"
            title={
              lang === "en-US"
                ? `Sensitive: ${formatSensitiveTags(item.sensitive_tags, lang)}`
                : `含敏感信息：${formatSensitiveTags(item.sensitive_tags, lang)}`
            }
          />
        )}

        {item.zone === "pinned" && item.pin_expires_at !== null && (
          <span className="pin-temp-tag" title={t.card.tempPin}>
            {t.card.tempPin}
          </span>
        )}

        <span className="meta-text">{formatSourceApp(item.source_app, lang)}</span>
        <span className="meta-sep">·</span>
        <span className="meta-text">
          {item.content_type === "image" && item.width && item.height
            ? `${item.width}×${item.height}`
            : formatRelativeTime(item.created_at, lang)}
        </span>
      </div>

      <div
        className="card-actions"
        onClick={(event) => event.stopPropagation()}
        onPointerDown={(event) => event.stopPropagation()}
      >
        <button
          type="button"
          className="card-action-btn"
          onClick={() => {
            void openClipDetailWindow(item.id).catch((error: unknown) =>
              showToast(`打开详情失败：${String(error)}`, "error")
            );
          }}
          title={t.card.viewTitle}
        >
          {t.card.view}
        </button>

        <button
          type="button"
          className="card-action-btn"
          onClick={() => void handlePin()}
          title={item.zone === "pinned" ? t.card.unpin : t.card.pin}
        >
          {item.zone === "pinned" ? t.card.unpin : t.card.pin}
        </button>

        {item.has_sensitive && (
          <button
            type="button"
            className="card-action-btn safe"
            onClick={() => void handleCopy(true)}
            title={t.card.redact}
          >
            {t.card.redact}
          </button>
        )}

        {item.content_type === "image" && (
          <>
            <button
              type="button"
              className="card-action-btn"
              onClick={() => void handleOcr()}
              title={t.menu.imgOcr}
            >
              {t.card.ocr}
            </button>
            <button
              type="button"
              className="card-action-btn"
              onClick={() => void handlePinFloat()}
              title={t.menu.imgPinFloat}
            >
              {t.card.pinFloat}
            </button>
          </>
        )}

        <button
          type="button"
          className="card-action-btn"
          onClick={() => void handleCopy(false)}
          title={t.card.copy}
        >
          {t.card.copy}
        </button>

        <button
          type="button"
          className="card-action-btn"
          onClick={(event) => {
            const rect = event.currentTarget.getBoundingClientRect();
            openMenuForItem(rect.left - 180, rect.bottom + 4);
          }}
          title={t.card.more}
        >
          ⋯
        </button>

        <button
          type="button"
          className="card-action-btn danger"
          onClick={() => void handleDelete()}
          title={t.card.del}
        >
          {t.card.del}
        </button>
      </div>
    </article>
  );
}
