import type { RefObject } from "react";
import { useI18n } from "../i18n";
import {
  hideMainPanel,
  setCapturePaused,
  setMcpEnabled,
  setQueueModeEnabled,
} from "../services/tauriApi";
import { useClipStore } from "../stores/useClipStore";
import { useUiStore } from "../stores/useUiStore";

interface TopBarProps {
  searchInputRef: RefObject<HTMLInputElement>;
}

/** 顶部极简控制栏：暂停开关、队列模式开关、搜索框、隐藏按钮 */
export function TopBar({ searchInputRef }: TopBarProps) {
  const items = useClipStore((s) => s.items);
  const searchQuery = useClipStore((s) => s.searchQuery);
  const setSearchQuery = useClipStore((s) => s.setSearchQuery);
  const bootstrapInfo = useUiStore((s) => s.bootstrapInfo);
  const setPauseStatus = useUiStore((s) => s.setPauseStatus);
  const setQueueMode = useUiStore((s) => s.setQueueMode);
  const setMcpEnabledState = useUiStore((s) => s.setMcpEnabled);
  const openSettings = useUiStore((s) => s.openSettings);
  const showToast = useUiStore((s) => s.showToast);
  const { t } = useI18n();

  const isPaused = bootstrapInfo?.pause_status.paused ?? false;
  const queueMode = bootstrapInfo?.queue_mode_enabled ?? false;
  const mcpEnabled = bootstrapInfo?.mcp_enabled ?? false;
  const hasHotkeyConflict = (bootstrapInfo?.hotkeys ?? []).some(
    (h) => h.shortcut.length > 0 && !h.registered
  );
  const unconsumedCount = items.filter(
    (item) => item.zone === "queue" && item.consumed_at === null
  ).length;

  const handleTogglePause = async () => {
    try {
      const next = await setCapturePaused(!isPaused);
      setPauseStatus(next);
      showToast(next.paused ? "已暂停采集" : "已恢复监听");
    } catch (error: unknown) {
      showToast(`切换失败：${String(error)}`, "error");
    }
  };

  const handleToggleQueue = async () => {
    try {
      const next = !queueMode;
      await setQueueModeEnabled(next);
      setQueueMode(next);
      showToast(next ? "已开启队列模式" : "已关闭队列模式");
    } catch (error: unknown) {
      showToast(`切换失败：${String(error)}`, "error");
    }
  };

  return (
    <header className="top-bar" data-tauri-drag-region>
      <button
        type="button"
        className={`icon-btn ${isPaused ? "paused" : ""}`}
        onClick={() => void handleTogglePause()}
        title={isPaused ? t.topBar.resumeTitle : t.topBar.pauseTitle}
      >
        {isPaused ? t.topBar.paused : t.topBar.listening}
      </button>

      <button
        type="button"
        className={`icon-btn ${queueMode ? "active" : ""}`}
        onClick={() => void handleToggleQueue()}
        title={t.topBar.queueTitle}
      >
        {queueMode ? `${t.topBar.queue} (${unconsumedCount})` : t.topBar.queue}
      </button>

      {mcpEnabled && (
        <span className="mcp-pill-group">
          <button
            type="button"
            className="icon-btn active mcp-pill-btn"
            onClick={() => openSettings("mcp")}
            title={t.topBar.mcpOpenTitle}
          >
            MCP
          </button>
          <button
            type="button"
            className="icon-btn mcp-pill-close"
            onClick={() => {
              void setMcpEnabled(false)
                .then(() => {
                  setMcpEnabledState(false);
                  showToast(t.topBar.mcpDisabledToast);
                })
                .catch((error: unknown) =>
                  showToast(`关闭失败：${String(error)}`, "error")
                );
            }}
            title={t.topBar.mcpDisableTitle}
          >
            ×
          </button>
        </span>
      )}

      <div className="search-wrap">
        <input
          ref={searchInputRef}
          type="text"
          className="search-input"
          placeholder={t.topBar.searchPlaceholder}
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
        />
        {searchQuery && (
          <button
            type="button"
            className="search-clear"
            onClick={() => setSearchQuery("")}
            title={t.topBar.clearSearch}
          >
            ×
          </button>
        )}
      </div>

      <button
        type="button"
        className="icon-btn"
        onClick={() => openSettings()}
        title={hasHotkeyConflict ? t.topBar.settingsConflict : t.topBar.settings}
      >
        ⚙{hasHotkeyConflict && <span className="settings-dot" />}
      </button>

      <button
        type="button"
        className="icon-btn"
        onClick={() => void hideMainPanel()}
        title={t.topBar.hideTitle}
      >
        —
      </button>
    </header>
  );
}
