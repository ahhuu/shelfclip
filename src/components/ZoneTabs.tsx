import { useI18n } from "../i18n";
import { resetQueueConsumed, setQueueOrder } from "../services/tauriApi";
import { useClipStore } from "../stores/useClipStore";
import { useUiStore } from "../stores/useUiStore";
import type { QueueOrder } from "../types/ipc";

/** 双区切换栏、UIPI 高权限提示条与多选批量操作条 */
export function ZoneTabs() {
  const items = useClipStore((s) => s.items);
  const activeZone = useClipStore((s) => s.activeZone);
  const setActiveZone = useClipStore((s) => s.setActiveZone);
  const selectedIds = useClipStore((s) => s.selectedIds);
  const clearSelection = useClipStore((s) => s.clearSelection);
  const removeItems = useClipStore((s) => s.removeItems);
  const clearQueue = useClipStore((s) => s.clearQueue);
  const undoDelete = useClipStore((s) => s.undoDelete);
  const loadItems = useClipStore((s) => s.loadItems);
  const bootstrapInfo = useUiStore((s) => s.bootstrapInfo);
  const setQueueOrderStore = useUiStore((s) => s.setQueueOrder);
  const openContextMenu = useUiStore((s) => s.openContextMenu);
  const targetWindow = useUiStore((s) => s.targetWindow);
  const showToast = useUiStore((s) => s.showToast);
  const { t } = useI18n();

  const queueItems = items.filter((item) => item.zone === "queue");
  const queueCount = queueItems.length;
  const pinnedCount = items.filter((item) => item.zone === "pinned").length;
  const queueLimit = bootstrapInfo?.queue_limit ?? 30;
  const pinLimit = bootstrapInfo?.pin_limit ?? 200;
  const unconsumedCount = queueItems.filter(
    (item) => item.consumed_at === null
  ).length;
  const consumedCount = queueCount - unconsumedCount;
  const queueMode = bootstrapInfo?.queue_mode_enabled ?? false;
  const queueOrder: QueueOrder = bootstrapInfo?.queue_order ?? "fifo";

  const handleToggleQueueOrder = async () => {
    const nextOrder: QueueOrder = queueOrder === "fifo" ? "lifo" : "fifo";
    try {
      const saved = await setQueueOrder(nextOrder);
      setQueueOrderStore(saved);
      showToast(
        saved === "fifo"
          ? "已切换为先进先出 (FIFO)"
          : "已切换为后进先出 (LIFO)"
      );
    } catch (error: unknown) {
      showToast(`切换失败：${String(error)}`, "error");
    }
  };

  const handleResetQueue = async () => {
    try {
      const count = await resetQueueConsumed();
      await loadItems();
      showToast(
        count > 0 ? `已重置 ${count} 条已消费标记` : "暂无已消费条目"
      );
    } catch (error: unknown) {
      showToast(`重置失败：${String(error)}`, "error");
    }
  };

  const showUndoToast = (message: string, undoId: number | null) => {
    showToast(message, "default", {
      durationMs: 5000,
      actionLabel: undoId !== null ? "撤销" : undefined,
      onAction:
        undoId !== null
          ? () => {
              void undoDelete(undoId)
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
  };

  const handleClearQueue = async () => {
    try {
      const outcome = await clearQueue();
      if (outcome.deleted_count > 0) {
        showUndoToast(
          `已清空暂存区（${outcome.deleted_count} 条）`,
          outcome.undo_id
        );
      } else {
        showToast("暂存区已为空");
      }
    } catch (error: unknown) {
      showToast(`清空失败：${String(error)}`, "error");
    }
  };

  const handleBatchDelete = async () => {
    try {
      const outcome = await removeItems(selectedIds);
      if (outcome.deleted_count > 0) {
        showUndoToast(`已删除 ${outcome.deleted_count} 条记录`, outcome.undo_id);
      }
    } catch (error: unknown) {
      showToast(`删除失败：${String(error)}`, "error");
    }
  };

  return (
    <>
      <div className="zone-tabs-bar">
        <div className="zone-tabs" role="tablist" aria-label="暂存架分区">
          <button
            type="button"
            role="tab"
            aria-selected={activeZone === "queue"}
            className={`zone-tab ${activeZone === "queue" ? "active" : ""}`}
            onClick={() => setActiveZone("queue")}
          >
            {t.tabs.queue} ({queueCount}/{queueLimit})
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeZone === "pinned"}
            className={`zone-tab ${activeZone === "pinned" ? "active" : ""}`}
            onClick={() => setActiveZone("pinned")}
          >
            {t.tabs.pinned} ({pinnedCount}/{pinLimit})
          </button>
        </div>

        {activeZone === "queue" && queueCount > 0 && (
          <button
            type="button"
            className="zone-tab-action"
            onClick={() => void handleClearQueue()}
            title={t.tabs.clearTitle}
          >
            {t.tabs.clear}
          </button>
        )}
      </div>

      {queueMode && activeZone === "queue" && (
        <div className="queue-status-bar">
          <div className="queue-status-left">
            <button
              type="button"
              className="queue-order-pill"
              onClick={() => void handleToggleQueueOrder()}
            >
              {queueOrder === "fifo" ? t.tabs.fifo : t.tabs.lifo}
            </button>
            <span className="queue-remaining-text">
              {t.tabs.remaining(unconsumedCount)}
            </span>
          </div>
          {consumedCount > 0 && (
            <button
              type="button"
              className="queue-reset-btn"
              onClick={() => void handleResetQueue()}
            >
              {t.tabs.resetQueue}
            </button>
          )}
        </div>
      )}

      {targetWindow?.uipi_blocked && (
        <div className="uipi-banner" role="alert">
          {t.tabs.uipiWarning(targetWindow.process_name)}
        </div>
      )}

      {selectedIds.length > 1 && (
        <div className="batch-bar">
          <span>{t.tabs.selectedCount(selectedIds.length)}</span>
          <div className="batch-actions">
            <button
              type="button"
              className="batch-btn"
              onClick={(event) => {
                const selectedSet = new Set(selectedIds);
                const orderedIds = items
                  .filter(
                    (item) =>
                      item.zone === activeZone && selectedSet.has(item.id)
                  )
                  .map((item) => item.id);
                const rect = event.currentTarget.getBoundingClientRect();
                openContextMenu({
                  x: rect.left,
                  y: rect.bottom + 4,
                  itemIds: orderedIds,
                });
              }}
            >
              {t.tabs.mergeTransform}
            </button>
            <button
              type="button"
              className="batch-btn danger"
              onClick={() => void handleBatchDelete()}
            >
              {t.tabs.batchDelete}
            </button>
            <button type="button" className="batch-btn" onClick={clearSelection}>
              {t.tabs.cancel}
            </button>
          </div>
        </div>
      )}
    </>
  );
}
