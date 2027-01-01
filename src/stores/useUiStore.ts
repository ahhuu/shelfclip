import { create } from "zustand";
import { fetchAppBootstrapInfo, setAutoHideSuspended } from "../services/tauriApi";
import type {
  AppBootstrapInfo,
  HotkeyStatus,
  PauseStatus,
  QueueOrder,
  TargetWindowInfo,
} from "../types/ipc";

/** 底部轻提示消息可选动作配置 */
export interface ToastOptions {
  actionLabel?: string;
  onAction?: () => void;
  durationMs?: number;
}

/** 底部轻提示消息类型 */
export interface ToastState {
  id: number;
  message: string;
  tone: "default" | "warn" | "error";
  actionLabel?: string;
  onAction?: () => void;
}

/** 转换右键菜单定位与目标条目集合 */
export interface ContextMenuState {
  x: number;
  y: number;
  itemIds: string[];
}

interface UiStoreState {
  bootstrapInfo: AppBootstrapInfo | null;
  targetWindow: TargetWindowInfo | null;
  toast: ToastState | null;
  contextMenu: ContextMenuState | null;
  activeView: "shelf" | "settings";
  settingsInitialSection: string;
  isRecordingHotkey: boolean;
  loadBootstrap: () => Promise<void>;
  setPauseStatus: (status: PauseStatus) => void;
  setQueueMode: (enabled: boolean) => void;
  setQueueOrder: (order: QueueOrder) => void;
  setMcpEnabled: (enabled: boolean) => void;
  setHotkeys: (hotkeys: HotkeyStatus[]) => void;
  setTargetWindow: (target: TargetWindowInfo | null) => void;
  openContextMenu: (menu: ContextMenuState) => void;
  closeContextMenu: () => void;
  openSettings: (section?: string) => void;
  closeSettings: () => void;
  setIsRecordingHotkey: (recording: boolean) => void;
  showToast: (
    message: string,
    tone?: "default" | "warn" | "error",
    options?: ToastOptions
  ) => void;
  clearToast: () => void;
}

let toastTimerId: number | null = null;
let nextToastSeq = 1;

/** UI 状态管理（启动自检、托盘同步、目标窗口、轻提示） */
export const useUiStore = create<UiStoreState>((set) => ({
  bootstrapInfo: null,
  targetWindow: null,
  toast: null,
  contextMenu: null,
  activeView: "shelf",
  settingsInitialSection: "general",
  isRecordingHotkey: false,

  loadBootstrap: async () => {
    try {
      const info = await fetchAppBootstrapInfo();
      set({ bootstrapInfo: info });
    } catch (error: unknown) {
      set({
        toast: {
          id: nextToastSeq++,
          message: `初始化失败：${String(error)}`,
          tone: "error",
        },
      });
    }
  },

  setPauseStatus: (status) => {
    set((state) => ({
      bootstrapInfo: state.bootstrapInfo
        ? { ...state.bootstrapInfo, pause_status: status }
        : null,
    }));
  },

  setQueueMode: (enabled) => {
    set((state) => ({
      bootstrapInfo: state.bootstrapInfo
        ? { ...state.bootstrapInfo, queue_mode_enabled: enabled }
        : null,
    }));
  },

  setQueueOrder: (order) => {
    set((state) => ({
      bootstrapInfo: state.bootstrapInfo
        ? { ...state.bootstrapInfo, queue_order: order }
        : null,
    }));
  },

  setMcpEnabled: (enabled) => {
    set((state) => ({
      bootstrapInfo: state.bootstrapInfo
        ? { ...state.bootstrapInfo, mcp_enabled: enabled }
        : null,
    }));
  },

  setHotkeys: (hotkeys) => {
    set((state) => ({
      bootstrapInfo: state.bootstrapInfo
        ? { ...state.bootstrapInfo, hotkeys }
        : null,
    }));
  },

  setTargetWindow: (target) => {
    set({ targetWindow: target });
  },

  openContextMenu: (menu) => {
    set({ contextMenu: menu });
    void setAutoHideSuspended(true);
  },

  closeContextMenu: () => {
    set((state) => {
      if (state.contextMenu !== null && state.activeView !== "settings") {
        void setAutoHideSuspended(false);
      }
      return { contextMenu: null };
    });
  },

  openSettings: (section) => {
    set({
      contextMenu: null,
      activeView: "settings",
      settingsInitialSection: section ?? "general",
      isRecordingHotkey: false,
    });
    void setAutoHideSuspended(true);
  },

  closeSettings: () => {
    set({ activeView: "shelf", isRecordingHotkey: false });
    void setAutoHideSuspended(false);
  },

  setIsRecordingHotkey: (recording) => {
    set({ isRecordingHotkey: recording });
  },

  showToast: (message, tone = "default", options) => {
    if (toastTimerId !== null) {
      window.clearTimeout(toastTimerId);
      toastTimerId = null;
    }
    const id = nextToastSeq++;
    const durationMs = options?.durationMs ?? (options?.actionLabel ? 5000 : 2000);
    set({
      toast: {
        id,
        message,
        tone,
        actionLabel: options?.actionLabel,
        onAction: options?.onAction,
      },
    });
    toastTimerId = window.setTimeout(() => {
      set((state) => (state.toast?.id === id ? { toast: null } : state));
      toastTimerId = null;
    }, durationMs);
  },

  clearToast: () => {
    if (toastTimerId !== null) {
      window.clearTimeout(toastTimerId);
      toastTimerId = null;
    }
    set({ toast: null });
  },
}));
