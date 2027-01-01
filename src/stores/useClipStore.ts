import { create } from "zustand";
import {
  clearQueueItems,
  deleteClipItems,
  listClipItems,
  reorderClipItem,
  setClipItemPinned,
  undoLastDelete,
} from "../services/tauriApi";
import type { ClipItem, Zone } from "../types/clip";
import type { DeleteOutcome } from "../types/ipc";
import { computeReorderedPosition } from "../utils/format";

interface ClipStoreState {
  items: ClipItem[];
  activeZone: Zone;
  searchQuery: string;
  selectedIds: string[];
  lastSelectedId: string | null;
  focusedId: string | null;
  loading: boolean;
  loadItems: () => Promise<void>;
  setActiveZone: (zone: Zone) => void;
  setSearchQuery: (query: string) => void;
  setFocusedId: (id: string | null) => void;
  moveFocus: (delta: -1 | 1, extendSelection: boolean) => void;
  resetForPopup: () => void;
  handleCardClick: (id: string, ctrlKey: boolean, shiftKey: boolean) => void;
  clearSelection: () => void;
  togglePin: (item: ClipItem) => Promise<void>;
  removeItems: (ids: string[]) => Promise<DeleteOutcome>;
  clearQueue: () => Promise<DeleteOutcome>;
  undoDelete: (undoId?: number | null) => Promise<number>;
  reorderZone: (zone: Zone, activeId: string, overId: string) => Promise<void>;
}

let searchDebounceTimer: number | null = null;

/** 剪贴板双区条目状态与操作层（支持键盘焦点与 100ms 搜索防抖） */
export const useClipStore = create<ClipStoreState>((set, get) => ({
  items: [],
  activeZone: "queue",
  searchQuery: "",
  selectedIds: [],
  lastSelectedId: null,
  focusedId: null,
  loading: false,

  loadItems: async () => {
    set({ loading: true });
    try {
      const search = get().searchQuery;
      const items = await listClipItems(undefined, search);
      const validIdSet = new Set(items.map((item) => item.id));
      const zoneItems = items.filter((item) => item.zone === get().activeZone);
      const nextSelected = get().selectedIds.filter((id) => validIdSet.has(id));
      const prevFocus = get().focusedId;
      const focusStillValid =
        prevFocus !== null && zoneItems.some((item) => item.id === prevFocus);
      const nextFocus = focusStillValid
        ? prevFocus
        : (zoneItems[0]?.id ?? null);

      set({
        items,
        selectedIds: nextSelected,
        focusedId: nextFocus,
        loading: false,
      });
    } catch {
      set({ loading: false });
    }
  },

  setActiveZone: (zone) => {
    const zoneItems = get().items.filter((item) => item.zone === zone);
    const firstId = zoneItems[0]?.id ?? null;
    set({
      activeZone: zone,
      selectedIds: firstId ? [firstId] : [],
      lastSelectedId: firstId,
      focusedId: firstId,
    });
  },

  setSearchQuery: (query) => {
    set({ searchQuery: query });
    if (searchDebounceTimer !== null) {
      window.clearTimeout(searchDebounceTimer);
      searchDebounceTimer = null;
    }
    // 清空搜索词时立即刷新；输入过程中 100ms 防抖避免高频查询
    if (query.trim().length === 0) {
      void get().loadItems();
    } else {
      searchDebounceTimer = window.setTimeout(() => {
        searchDebounceTimer = null;
        void get().loadItems();
      }, 100);
    }
  },

  setFocusedId: (id) => {
    set({ focusedId: id });
  },

  moveFocus: (delta, extendSelection) => {
    const { activeZone, items, focusedId, lastSelectedId } = get();
    const zoneItems = items.filter((item) => item.zone === activeZone);
    if (zoneItems.length === 0) return;

    const currentIdx = focusedId
      ? zoneItems.findIndex((item) => item.id === focusedId)
      : -1;
    const nextIdx =
      currentIdx === -1
        ? 0
        : Math.max(0, Math.min(zoneItems.length - 1, currentIdx + delta));
    const targetItem = zoneItems[nextIdx];
    if (!targetItem) return;

    if (extendSelection) {
      const anchorId = lastSelectedId ?? focusedId ?? targetItem.id;
      const anchorIdx = zoneItems.findIndex((item) => item.id === anchorId);
      if (anchorIdx !== -1) {
        const start = Math.min(anchorIdx, nextIdx);
        const end = Math.max(anchorIdx, nextIdx);
        set({
          focusedId: targetItem.id,
          lastSelectedId: anchorId,
          selectedIds: zoneItems.slice(start, end + 1).map((item) => item.id),
        });
        return;
      }
    }

    set({
      focusedId: targetItem.id,
      lastSelectedId: targetItem.id,
      selectedIds: [targetItem.id],
    });
  },

  resetForPopup: () => {
    if (searchDebounceTimer !== null) {
      window.clearTimeout(searchDebounceTimer);
      searchDebounceTimer = null;
    }
    const zoneItems = get().items.filter(
      (item) => item.zone === get().activeZone
    );
    const firstId = zoneItems[0]?.id ?? null;
    set({
      searchQuery: "",
      focusedId: firstId,
      selectedIds: firstId ? [firstId] : [],
      lastSelectedId: firstId,
    });
  },

  handleCardClick: (id, ctrlKey, shiftKey) => {
    const { activeZone, items, selectedIds, lastSelectedId } = get();
    const zoneItems = items.filter((item) => item.zone === activeZone);

    if (shiftKey && lastSelectedId) {
      const anchorIdx = zoneItems.findIndex((item) => item.id === lastSelectedId);
      const targetIdx = zoneItems.findIndex((item) => item.id === id);
      if (anchorIdx !== -1 && targetIdx !== -1) {
        const start = Math.min(anchorIdx, targetIdx);
        const end = Math.max(anchorIdx, targetIdx);
        const rangeIds = zoneItems.slice(start, end + 1).map((item) => item.id);
        set({ selectedIds: rangeIds, focusedId: id });
        return;
      }
    }

    if (ctrlKey) {
      const exists = selectedIds.includes(id);
      const next = exists
        ? selectedIds.filter((existing) => existing !== id)
        : [...selectedIds, id];
      set({ selectedIds: next, lastSelectedId: id, focusedId: id });
      return;
    }

    set({ selectedIds: [id], lastSelectedId: id, focusedId: id });
  },

  clearSelection: () => {
    set({ selectedIds: [], lastSelectedId: null });
  },

  togglePin: async (item) => {
    const nextPinned = item.zone !== "pinned";
    await setClipItemPinned(item.id, nextPinned, null);
    await get().loadItems();
  },

  removeItems: async (ids) => {
    if (ids.length === 0) {
      return { deleted_count: 0, undo_id: null };
    }
    const outcome = await deleteClipItems(ids);
    set({ selectedIds: [], lastSelectedId: null });
    await get().loadItems();
    return outcome;
  },

  clearQueue: async () => {
    const outcome = await clearQueueItems();
    set({ selectedIds: [], lastSelectedId: null, focusedId: null });
    await get().loadItems();
    return outcome;
  },

  undoDelete: async (undoId) => {
    const restored = await undoLastDelete(undoId);
    if (restored > 0) {
      await get().loadItems();
    }
    return restored;
  },

  reorderZone: async (zone, activeId, overId) => {
    if (activeId === overId) return;
    const allItems = get().items;
    const zoneItems = allItems.filter((item) => item.zone === zone);
    const otherItems = allItems.filter((item) => item.zone !== zone);

    const fromIndex = zoneItems.findIndex((item) => item.id === activeId);
    const toIndex = zoneItems.findIndex((item) => item.id === overId);
    if (fromIndex === -1 || toIndex === -1) return;

    const newPosition = computeReorderedPosition(zoneItems, fromIndex, toIndex);

    // 先乐观更新前端显示顺序，失败时回滚重拉
    const updatedZone = [...zoneItems];
    const [moved] = updatedZone.splice(fromIndex, 1);
    if (!moved) return;
    updatedZone.splice(toIndex, 0, { ...moved, position: newPosition });
    set({ items: [...otherItems, ...updatedZone] });

    try {
      await reorderClipItem(activeId, newPosition);
    } catch {
      await get().loadItems();
    }
  },
}));
