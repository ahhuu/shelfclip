import { useEffect, type RefObject } from "react";
import { hideMainPanel, openClipDetailWindow } from "../services/tauriApi";
import { useClipStore } from "../stores/useClipStore";
import { useUiStore } from "../stores/useUiStore";
import type { ClipItem } from "../types/clip";
import type { CopyMode } from "../types/ipc";

interface UseKeyboardNavOptions {
  searchInputRef: RefObject<HTMLInputElement>;
  onTriggerItem: (item: ClipItem, mode: CopyMode) => Promise<void>;
  onCopyOnly: (item: ClipItem) => Promise<void>;
}

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName.toLowerCase();
  return tag === "input" || tag === "textarea" || target.isContentEditable;
}

/**
 * 面板内全局键盘导航与输入即搜索 Hook（对齐规格书 §5）
 *
 * 支持：↑/↓、Shift+↑↓、Tab、Enter/Shift+Enter/Ctrl+Enter、1-9、Ctrl+P、
 * Delete、Ctrl+C、Ctrl+F / "/"、Esc 三级响应、输入即搜索（含 IME 保护）。
 */
export function useKeyboardNav({
  searchInputRef,
  onTriggerItem,
  onCopyOnly,
}: UseKeyboardNavOptions) {
  const focusedId = useClipStore((s) => s.focusedId);

  // 键盘移动焦点时自动将对应卡片滚动入视野
  useEffect(() => {
    if (!focusedId) return;
    const selector = `[data-clip-id="${CSS.escape(focusedId)}"]`;
    const element = document.querySelector(selector);
    if (element instanceof HTMLElement) {
      element.scrollIntoView({ block: "nearest" });
    }
  }, [focusedId]);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      // 中文输入法拼字期间不劫持任何按键
      if (event.isComposing) return;

      const store = useClipStore.getState();
      const uiStore = useUiStore.getState();

      // 设置页打开期间屏蔽暂存架导航快捷键，仅保留非录制态 Esc 返回
      if (uiStore.activeView === "settings") {
        if (event.key === "Escape" && !uiStore.isRecordingHotkey) {
          event.preventDefault();
          uiStore.closeSettings();
        }
        return;
      }

      const inInput = isEditableElement(event.target);
      const zoneItems = store.items.filter(
        (item) => item.zone === store.activeZone
      );
      const focusedItem =
        zoneItems.find((item) => item.id === store.focusedId) ??
        zoneItems[0] ??
        null;
      const hasPrimaryMod = event.ctrlKey || event.metaKey;

      // Esc 四级响应：关闭转换菜单 → 清空搜索 → 清空多选 → 隐藏面板
      if (event.key === "Escape") {
        event.preventDefault();
        if (uiStore.contextMenu !== null) {
          uiStore.closeContextMenu();
        } else if (store.searchQuery.length > 0) {
          store.setSearchQuery("");
          searchInputRef.current?.blur();
        } else if (store.selectedIds.length > 1) {
          store.clearSelection();
        } else {
          void hideMainPanel();
        }
        return;
      }

      // Shift+F10 / ContextMenu 键打开格式转换菜单
      if (
        ((event.shiftKey && event.key === "F10") ||
          event.key === "ContextMenu") &&
        focusedItem
      ) {
        event.preventDefault();
        const selectedSet = new Set(store.selectedIds);
        const targetIds = selectedSet.has(focusedItem.id)
          ? zoneItems
              .filter((entry) => selectedSet.has(entry.id))
              .map((entry) => entry.id)
          : [focusedItem.id];
        const selector = `[data-clip-id="${CSS.escape(focusedItem.id)}"]`;
        const el = document.querySelector(selector);
        const rect = el instanceof HTMLElement ? el.getBoundingClientRect() : null;
        uiStore.openContextMenu({
          x: rect ? rect.left + 24 : Math.floor(window.innerWidth / 2) - 100,
          y: rect ? rect.bottom + 2 : Math.floor(window.innerHeight / 3),
          itemIds: targetIds,
        });
        return;
      }

      // Ctrl+F 或非输入态 "/" 聚焦搜索框
      if (
        (hasPrimaryMod && event.key.toLowerCase() === "f") ||
        (!inInput && !hasPrimaryMod && !event.altKey && event.key === "/")
      ) {
        event.preventDefault();
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
        return;
      }

      // Tab 在暂存队列与 Pin 钉选区之间切换
      if (event.key === "Tab" && !hasPrimaryMod && !event.altKey) {
        event.preventDefault();
        store.setActiveZone(
          store.activeZone === "queue" ? "pinned" : "queue"
        );
        return;
      }

      // ↑ / ↓ 上下移动焦点；Shift+↑↓ 扩展连续多选
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        store.moveFocus(event.key === "ArrowDown" ? 1 : -1, event.shiftKey);
        return;
      }

      // Enter 原格式 / Shift+Enter 纯文本 / Ctrl+Enter 安全脱敏
      if (event.key === "Enter" && focusedItem) {
        event.preventDefault();
        if (hasPrimaryMod) {
          if (!focusedItem.has_sensitive) {
            uiStore.showToast("当前条目不含敏感信息", "warn");
            return;
          }
          void onTriggerItem(focusedItem, "redacted");
        } else if (event.shiftKey) {
          void onTriggerItem(focusedItem, "plain_text");
        } else {
          void onTriggerItem(focusedItem, "original");
        }
        return;
      }

      // Ctrl+P 快捷 Pin / 取消 Pin
      if (
        hasPrimaryMod &&
        !event.shiftKey &&
        event.key.toLowerCase() === "p" &&
        focusedItem
      ) {
        event.preventDefault();
        void store
          .togglePin(focusedItem)
          .then(() => {
            uiStore.showToast(
              focusedItem.zone === "pinned"
                ? "已取消 Pin"
                : focusedItem.has_sensitive
                  ? "已 Pin（DPAPI 加密保存）"
                  : "已 Pin 到钉选区"
            );
          })
          .catch((error: unknown) => {
            uiStore.showToast(`Pin 操作失败：${String(error)}`, "error");
          });
        return;
      }

      // Ctrl+C 仅复制到剪贴板不隐藏（输入框内有选中文本时放行原生复制）
      if (
        hasPrimaryMod &&
        !event.shiftKey &&
        event.key.toLowerCase() === "c" &&
        focusedItem
      ) {
        if (inInput && event.target instanceof HTMLInputElement) {
          const hasSelection =
            (event.target.selectionEnd ?? 0) >
            (event.target.selectionStart ?? 0);
          if (hasSelection) return;
        }
        event.preventDefault();
        void onCopyOnly(focusedItem);
        return;
      }

      // Ctrl+Z 撤销最近一次软删除/清空（输入框内放行原生文本撤销）
      if (
        hasPrimaryMod &&
        !event.shiftKey &&
        !event.altKey &&
        event.key.toLowerCase() === "z" &&
        !inInput
      ) {
        event.preventDefault();
        void store
          .undoDelete()
          .then((restored) => {
            uiStore.showToast(
              restored > 0
                ? `已恢复 ${restored} 条记录`
                : "没有可撤销的删除记录"
            );
          })
          .catch((error: unknown) => {
            uiStore.showToast(`撤销失败：${String(error)}`, "error");
          });
        return;
      }

      // Delete 删除选中或焦点条目（输入框内保留原生退格/删除编辑）
      if (event.key === "Delete" && !inInput) {
        const targetIds =
          store.selectedIds.length > 0
            ? store.selectedIds
            : focusedItem
              ? [focusedItem.id]
              : [];
        if (targetIds.length > 0) {
          event.preventDefault();
          void store
            .removeItems(targetIds)
            .then((outcome) => {
              if (outcome.deleted_count === 0) return;
              const message =
                outcome.deleted_count > 1
                  ? `已删除 ${outcome.deleted_count} 条记录`
                  : "已删除记录";
              uiStore.showToast(message, "default", {
                durationMs: 5000,
                actionLabel: outcome.undo_id !== null ? "撤销" : undefined,
                onAction:
                  outcome.undo_id !== null
                    ? () => {
                        void store
                          .undoDelete(outcome.undo_id)
                          .then((restored) => {
                            uiStore.showToast(
                              restored > 0
                                ? `已恢复 ${restored} 条记录`
                                : "撤销已过期",
                              restored > 0 ? "default" : "warn"
                            );
                          })
                          .catch((error: unknown) => {
                            uiStore.showToast(`撤销失败：${String(error)}`, "error");
                          });
                      }
                    : undefined,
              });
            })
            .catch((error: unknown) => {
              uiStore.showToast(`删除失败：${String(error)}`, "error");
            });
        }
        return;
      }

      // Space 空格键在新窗口查看当前焦点卡片完整详情（非输入态）
      if (
        event.key === " " &&
        !inInput &&
        !hasPrimaryMod &&
        !event.altKey &&
        !event.shiftKey &&
        focusedItem
      ) {
        event.preventDefault();
        void openClipDetailWindow(focusedItem.id).catch((error: unknown) => {
          uiStore.showToast(`打开详情失败：${String(error)}`, "error");
        });
        return;
      }

      // 1-9 数字快速触发（仅在非输入态且搜索为空时生效）
      if (
        !inInput &&
        !hasPrimaryMod &&
        !event.altKey &&
        !event.shiftKey &&
        store.searchQuery.length === 0 &&
        /^[1-9]$/.test(event.key)
      ) {
        const index = Number(event.key) - 1;
        const targetItem = zoneItems[index];
        if (targetItem) {
          event.preventDefault();
          void onTriggerItem(targetItem, "original");
        }
        return;
      }

      // 输入即搜索：非输入态键入单个可打印字符时自动聚焦搜索框并写入
      if (
        !inInput &&
        !hasPrimaryMod &&
        !event.altKey &&
        event.key.length === 1 &&
        event.key !== " "
      ) {
        event.preventDefault();
        searchInputRef.current?.focus();
        store.setSearchQuery(store.searchQuery + event.key);
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [onCopyOnly, onTriggerItem, searchInputRef]);
}
