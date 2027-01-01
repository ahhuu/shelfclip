import { useCallback, useEffect, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import { ClipList } from "./components/ClipList";
import { SettingsView } from "./components/SettingsView";
import { ToastBar } from "./components/ToastBar";
import { TopBar } from "./components/TopBar";
import { TransformMenu } from "./components/TransformMenu";
import { ZoneTabs } from "./components/ZoneTabs";
import { useKeyboardNav } from "./hooks/useKeyboardNav";
import { useI18n } from "./i18n";
import { copyClipItem, pasteClipItem } from "./services/tauriApi";
import { useClipStore } from "./stores/useClipStore";
import { useUiStore } from "./stores/useUiStore";
import type { ClipItem } from "./types/clip";
import type {
  CaptureOutcome,
  CopyMode,
  HotkeyStatus,
  PauseStatus,
  QueueOrder,
  QueuePasteOutcome,
  TargetWindowInfo,
} from "./types/ipc";

/** ShelfClip 主悬浮面板（Phase 2.4：无感粘贴、UIPI 提示、可选剪贴板恢复与 5 秒撤销删除） */
export function App() {
  const searchInputRef = useRef<HTMLInputElement>(null);
  const bootstrapInfo = useUiStore((s) => s.bootstrapInfo);
  const loadBootstrap = useUiStore((s) => s.loadBootstrap);
  const setPauseStatus = useUiStore((s) => s.setPauseStatus);
  const setQueueMode = useUiStore((s) => s.setQueueMode);
  const setQueueOrder = useUiStore((s) => s.setQueueOrder);
  const setMcpEnabled = useUiStore((s) => s.setMcpEnabled);
  const setHotkeys = useUiStore((s) => s.setHotkeys);
  const setTargetWindow = useUiStore((s) => s.setTargetWindow);
  const closeContextMenu = useUiStore((s) => s.closeContextMenu);
  const openSettings = useUiStore((s) => s.openSettings);
  const activeView = useUiStore((s) => s.activeView);
  const showToast = useUiStore((s) => s.showToast);
  const loadItems = useClipStore((s) => s.loadItems);
  const resetForPopup = useClipStore((s) => s.resetForPopup);
  const { t } = useI18n();

  // 将主题、语言与液态玻璃参数实时同步至根元素 CSS 变量，驱动即拖即变视觉效果
  useEffect(() => {
    const theme = bootstrapInfo?.theme ?? "system";
    const lang = bootstrapInfo?.language ?? "zh-CN";
    const material = bootstrapInfo?.glass_material ?? "acrylic";
    const opacityPct = bootstrapInfo?.glass_opacity ?? 68;
    const blurPx = bootstrapInfo?.glass_blur_px ?? 24;
    const saturationPct = bootstrapInfo?.glass_saturation ?? 160;
    const specular = bootstrapInfo?.glass_specular ?? true;

    const root = document.documentElement;
    root.dataset.theme = theme;
    root.lang = lang;
    root.dataset.material = material;
    root.dataset.specular = specular ? "on" : "off";
    root.style.setProperty("--glass-tint-alpha", (opacityPct / 100).toFixed(2));
    root.style.setProperty("--glass-blur-px", `${blurPx}px`);
    root.style.setProperty("--glass-saturation", `${saturationPct}%`);
  }, [
    bootstrapInfo?.theme,
    bootstrapInfo?.language,
    bootstrapInfo?.glass_material,
    bootstrapInfo?.glass_opacity,
    bootstrapInfo?.glass_blur_px,
    bootstrapInfo?.glass_saturation,
    bootstrapInfo?.glass_specular,
  ]);

  // 统一条目触发入口：无感粘贴到呼出前的外部目标窗口（UIPI/无焦点自动降级为仅复制并提示）
  const handleTriggerItem = useCallback(
    async (item: ClipItem, mode: CopyMode) => {
      try {
        const outcome = await pasteClipItem(item.id, mode);
        if (outcome.status !== "pasted") {
          showToast(outcome.message, "warn", { durationMs: 3500 });
        }
      } catch (error: unknown) {
        showToast(`操作失败：${String(error)}`, "error");
      }
    },
    [showToast]
  );

  const handleCopyOnly = useCallback(
    async (item: ClipItem) => {
      try {
        await copyClipItem(item.id, "original");
        showToast("已复制到剪贴板");
      } catch (error: unknown) {
        showToast(`复制失败：${String(error)}`, "error");
      }
    },
    [showToast]
  );

  useKeyboardNav({
    searchInputRef,
    onTriggerItem: handleTriggerItem,
    onCopyOnly: handleCopyOnly,
  });

  useEffect(() => {
    void loadBootstrap();
    void loadItems();

    const unlistenClipboard = listen("clipboard-updated", () => {
      void loadItems();
    });
    const unlistenPause = listen<PauseStatus>(
      "pause-status-changed",
      (event) => {
        setPauseStatus(event.payload);
      }
    );
    const unlistenQueue = listen<boolean>("queue-mode-changed", (event) => {
      setQueueMode(event.payload);
    });
    const unlistenQueueOrder = listen<QueueOrder>(
      "queue-order-changed",
      (event) => {
        setQueueOrder(event.payload);
      }
    );
    const unlistenQueueResult = listen<QueuePasteOutcome>(
      "queue-paste-result",
      (event) => {
        const outcome = event.payload;
        if (outcome.status !== "disabled") {
          void loadItems();
          const tone =
            outcome.status === "pasted"
              ? "default"
              : outcome.status === "empty" ||
                  outcome.status === "uipi_blocked" ||
                  outcome.status === "copied_only"
                ? "warn"
                : "default";
          showToast(outcome.message, tone, { durationMs: 2800 });
        }
      }
    );
    const unlistenOpenSettings = listen("open-settings", () => {
      openSettings();
    });
    const unlistenHotkeysUpdated = listen<HotkeyStatus[]>(
      "hotkeys-updated",
      (event) => {
        setHotkeys(event.payload);
      }
    );
    const unlistenSettingsUpdated = listen("settings-updated", () => {
      void loadBootstrap();
    });
    const unlistenMcpChanged = listen<boolean>(
      "mcp-status-changed",
      (event) => {
        setMcpEnabled(event.payload);
      }
    );
    const unlistenCaptureCompleted = listen<CaptureOutcome>(
      "capture-completed",
      (event) => {
        const outcome = event.payload;
        if (outcome.ok) {
          void loadItems();
        }
        showToast(outcome.message, outcome.ok ? "default" : "warn", {
          durationMs: 2500,
        });
      }
    );
    const unlistenShown = listen<TargetWindowInfo | null>(
      "panel-shown",
      (event) => {
        closeContextMenu();
        setTargetWindow(event.payload);
        resetForPopup();
        void loadBootstrap();
        void loadItems();
      }
    );

    return () => {
      unlistenClipboard.then((fn) => fn());
      unlistenPause.then((fn) => fn());
      unlistenQueue.then((fn) => fn());
      unlistenQueueOrder.then((fn) => fn());
      unlistenQueueResult.then((fn) => fn());
      unlistenOpenSettings.then((fn) => fn());
      unlistenHotkeysUpdated.then((fn) => fn());
      unlistenSettingsUpdated.then((fn) => fn());
      unlistenMcpChanged.then((fn) => fn());
      unlistenCaptureCompleted.then((fn) => fn());
      unlistenShown.then((fn) => fn());
    };
  }, [
    loadBootstrap,
    loadItems,
    resetForPopup,
    setPauseStatus,
    setQueueMode,
    setQueueOrder,
    setMcpEnabled,
    setHotkeys,
    setTargetWindow,
    closeContextMenu,
    openSettings,
    showToast,
  ]);

  const panelClasses = ["glass-panel"];
  if (
    !bootstrapInfo ||
    bootstrapInfo.os_compat.backdrop_mode === "solid_fallback"
  ) {
    panelClasses.push("solid-fallback");
  }
  if (bootstrapInfo && !bootstrapInfo.os_compat.is_windows_11) {
    panelClasses.push("win10-surface");
  } else if (bootstrapInfo?.os_compat.is_windows_11) {
    panelClasses.push("win11-native-frame");
  }

  return (
    <main className={panelClasses.join(" ")}>
      {activeView === "settings" ? (
        <SettingsView />
      ) : (
        <>
          <TopBar searchInputRef={searchInputRef} />
          <ZoneTabs />
          <ClipList onTriggerItem={handleTriggerItem} />
          <footer className="kbd-footer">{t.footer}</footer>
          <TransformMenu />
        </>
      )}
      <ToastBar />
    </main>
  );
}
