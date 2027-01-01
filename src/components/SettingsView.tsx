import { useEffect, useRef, useState } from "react";
import { useI18n } from "../i18n";
import {
  clearAllData,
  clearMcpAccessLogs,
  deleteCustomRule,
  exportPinItems,
  getAppSettings,
  getAutostartEnabled,
  getMcpStatus,
  importPinItems,
  inspectPinExportSummary,
  listMcpAccessLogs,
  listOcrLanguages,
  listRules,
  openDataDir,
  openLanguageSettings,
  resetHotkeys,
  runCacheCleanup,
  saveCustomRule,
  setAutostartEnabled,
  setMcpEnabled,
  setRuleEnabled,
  updateAppSettings,
  updateHotkey,
} from "../services/tauriApi";
import { useClipStore } from "../stores/useClipStore";
import { useUiStore } from "../stores/useUiStore";
import type {
  AppSettings,
  HotkeyAction,
  McpAccessLog,
  McpStatusInfo,
  OcrLanguageInfo,
  PinExportSummary,
  RuleKind,
  RuleRecord,
} from "../types/ipc";

type SettingsSectionId =
  | "general"
  | "hotkeys"
  | "capture"
  | "paste"
  | "privacy"
  | "screenshot"
  | "data"
  | "mcp"
  | "about";

/** 将浏览器 KeyboardEvent 转换为 Tauri Shortcut 标准字符串 */
function formatRecordedShortcut(event: KeyboardEvent): string | null {
  const key = event.key;
  if (
    key === "Control" ||
    key === "Shift" ||
    key === "Alt" ||
    key === "Meta"
  ) {
    return null;
  }

  const mods: string[] = [];
  if (event.ctrlKey) mods.push("Ctrl");
  if (event.altKey) mods.push("Alt");
  if (event.shiftKey) mods.push("Shift");
  if (event.metaKey) mods.push("Super");

  // 为避免误劫持日常输入，要求至少包含一个修饰键或使用功能键 F1-F12
  const isFunctionKey = /^F([1-9]|1[0-2])$/i.test(key);
  if (mods.length === 0 && !isFunctionKey) {
    return "NEED_MOD";
  }

  let mainKey = key;
  if (key.length === 1) {
    mainKey = key === " " ? "Space" : key.toUpperCase();
  } else if (key === "ArrowUp") {
    mainKey = "Up";
  } else if (key === "ArrowDown") {
    mainKey = "Down";
  } else if (key === "ArrowLeft") {
    mainKey = "Left";
  } else if (key === "ArrowRight") {
    mainKey = "Right";
  }

  return [...mods, mainKey].join("+");
}

/**
 * 面板内设置视图（对齐规格书 §4.10 全部分区，含中英文、自启动与 Pin 区导入导出）
 */
export function SettingsView() {
  const bootstrapInfo = useUiStore((s) => s.bootstrapInfo);
  const settingsInitialSection = useUiStore((s) => s.settingsInitialSection);
  const closeSettings = useUiStore((s) => s.closeSettings);
  const loadBootstrap = useUiStore((s) => s.loadBootstrap);
  const setHotkeys = useUiStore((s) => s.setHotkeys);
  const setMcpEnabledState = useUiStore((s) => s.setMcpEnabled);
  const setIsRecordingHotkey = useUiStore((s) => s.setIsRecordingHotkey);
  const showToast = useUiStore((s) => s.showToast);
  const loadItems = useClipStore((s) => s.loadItems);
  const { t } = useI18n();

  const [section, setSection] = useState<SettingsSectionId>(() => {
    const valid: SettingsSectionId[] = [
      "general",
      "hotkeys",
      "capture",
      "paste",
      "privacy",
      "screenshot",
      "data",
      "mcp",
      "about",
    ];
    return valid.includes(settingsInitialSection as SettingsSectionId)
      ? (settingsInitialSection as SettingsSectionId)
      : "general";
  });
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [rules, setRules] = useState<RuleRecord[]>([]);
  const [autostartEnabled, setAutostartState] = useState(false);
  const [ocrLanguages, setOcrLanguages] = useState<OcrLanguageInfo[]>([]);
  const [mcpStatus, setMcpStatus] = useState<McpStatusInfo | null>(null);
  const [mcpLogs, setMcpLogs] = useState<McpAccessLog[]>([]);
  const [recordingAction, setRecordingAction] = useState<HotkeyAction | null>(
    null
  );
  const [confirmClearAll, setConfirmClearAll] = useState(false);
  const [exportConfirmSummary, setExportConfirmSummary] =
    useState<PinExportSummary | null>(null);

  // 新增表单状态
  const [newBlacklistProc, setNewBlacklistProc] = useState("");
  const [newAppShortcutProc, setNewAppShortcutProc] = useState("");
  const [newAppShortcutKey, setNewAppShortcutKey] = useState<
    "ctrl_v" | "shift_insert"
  >("shift_insert");
  const [newRedactName, setNewRedactName] = useState("");
  const [newRedactPattern, setNewRedactPattern] = useState("");
  const [newUrlParam, setNewUrlParam] = useState("");

  const refreshMcpData = async () => {
    try {
      const [status, logs] = await Promise.all([
        getMcpStatus(),
        listMcpAccessLogs(50),
      ]);
      setMcpStatus(status);
      setMcpLogs(logs);
      setMcpEnabledState(status.enabled);
    } catch (error: unknown) {
      showToast(`读取 MCP 状态失败：${String(error)}`, "error");
    }
  };

  useEffect(() => {
    void (async () => {
      try {
        const [
          loadedSettings,
          loadedRules,
          loadedAutostart,
          loadedOcrLangs,
          loadedMcp,
          loadedMcpLogs,
        ] = await Promise.all([
          getAppSettings(),
          listRules(),
          getAutostartEnabled().catch(() => false),
          listOcrLanguages().catch(() => []),
          getMcpStatus().catch(() => null),
          listMcpAccessLogs(50).catch(() => []),
        ]);
        setSettings(loadedSettings);
        setRules(loadedRules);
        setAutostartState(loadedAutostart);
        setOcrLanguages(loadedOcrLangs);
        setMcpStatus(loadedMcp);
        setMcpLogs(loadedMcpLogs);
      } catch (error: unknown) {
        showToast(`读取设置失败：${String(error)}`, "error");
      }
    })();
  }, [showToast]);

  const handleToggleMcp = async (nextEnabled: boolean) => {
    try {
      const saved = await setMcpEnabled(nextEnabled);
      setMcpEnabledState(saved);
      setMcpStatus((prev) => (prev ? { ...prev, enabled: saved } : prev));
      showToast(saved ? t.settings.mcp.statusOn : t.settings.mcp.statusOff);
    } catch (error: unknown) {
      showToast(`切换 MCP 失败：${String(error)}`, "error");
    }
  };

  const handleCopyMcpConfig = async () => {
    if (!mcpStatus?.config_snippet) return;
    try {
      await navigator.clipboard.writeText(mcpStatus.config_snippet);
      showToast(t.settings.mcp.copiedToast);
    } catch (error: unknown) {
      showToast(`复制失败：${String(error)}`, "error");
    }
  };

  const handleClearMcpLogs = async () => {
    try {
      const removed = await clearMcpAccessLogs();
      setMcpLogs([]);
      setMcpStatus((prev) => (prev ? { ...prev, recent_log_count: 0 } : prev));
      showToast(`已清空 ${removed} 条访问记录`);
    } catch (error: unknown) {
      showToast(`清空失败：${String(error)}`, "error");
    }
  };

  // 录制全局热键键盘监听
  useEffect(() => {
    setIsRecordingHotkey(recordingAction !== null);
    if (!recordingAction) return;

    const handleRecordKey = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape") {
        setRecordingAction(null);
        return;
      }
      const formatted = formatRecordedShortcut(event);
      if (formatted === null) return;
      if (formatted === "NEED_MOD") {
        showToast("请至少搭配 Ctrl / Alt / Shift 之一", "warn");
        return;
      }

      const targetAction = recordingAction;
      setRecordingAction(null);
      void updateHotkey(targetAction, formatted)
        .then((statuses) => {
          setHotkeys(statuses);
          const item = statuses.find((h) => h.action === targetAction);
          if (item?.error) {
            showToast(`热键冲突：${item.error}`, "error", { durationMs: 3500 });
          } else {
            showToast(`已更新热键为 ${formatted}`);
          }
        })
        .catch((error: unknown) => {
          showToast(`修改热键失败：${String(error)}`, "error");
        });
    };

    window.addEventListener("keydown", handleRecordKey, true);
    return () => window.removeEventListener("keydown", handleRecordKey, true);
  }, [recordingAction, setHotkeys, setIsRecordingHotkey, showToast]);

  const pendingSaveTimerRef = useRef<number | null>(null);
  const pendingSaveDraftRef = useRef<AppSettings | null>(null);

  const persistSettings = async (next: AppSettings, notifySaved = false) => {
    if (pendingSaveTimerRef.current !== null) {
      window.clearTimeout(pendingSaveTimerRef.current);
      pendingSaveTimerRef.current = null;
    }
    pendingSaveDraftRef.current = null;
    setSettings(next);
    try {
      const saved = await updateAppSettings(next);
      setSettings(saved);
      await Promise.all([loadBootstrap(), loadItems()]);
      if (notifySaved) {
        showToast("已保存设置", "default", { durationMs: 1200 });
      }
    } catch (error: unknown) {
      showToast(`保存设置失败：${String(error)}`, "error");
    }
  };

  // 数字输入框防抖保存（350ms 后自动落盘，卸载或失焦时立刻冲刷）
  const scheduleNumericSave = (next: AppSettings) => {
    setSettings(next);
    pendingSaveDraftRef.current = next;
    if (pendingSaveTimerRef.current !== null) {
      window.clearTimeout(pendingSaveTimerRef.current);
    }
    pendingSaveTimerRef.current = window.setTimeout(() => {
      const draft = pendingSaveDraftRef.current;
      pendingSaveTimerRef.current = null;
      pendingSaveDraftRef.current = null;
      if (draft) {
        void persistSettings(draft, true);
      }
    }, 350);
  };

  // 组件卸载（如直接点击「返回」）时立即保存尚未落盘的数字设置草稿
  useEffect(() => {
    return () => {
      if (pendingSaveTimerRef.current !== null) {
        window.clearTimeout(pendingSaveTimerRef.current);
        pendingSaveTimerRef.current = null;
      }
      const draft = pendingSaveDraftRef.current;
      pendingSaveDraftRef.current = null;
      if (draft) {
        void updateAppSettings(draft)
          .then(() => Promise.all([loadBootstrap(), loadItems()]))
          .catch(() => {});
      }
    };
  }, [loadBootstrap, loadItems]);

  const handleToggleAutostart = async (checked: boolean) => {
    try {
      const actual = await setAutostartEnabled(checked);
      setAutostartState(actual);
      showToast(actual ? "已开启开机自启动" : "已关闭开机自启动");
    } catch (error: unknown) {
      showToast(`设置自启动失败：${String(error)}`, "error");
    }
  };

  const handleToggleRule = async (rule: RuleRecord) => {
    try {
      await setRuleEnabled(rule.id, !rule.enabled);
      setRules((prev) =>
        prev.map((item) =>
          item.id === rule.id ? { ...item, enabled: !item.enabled } : item
        )
      );
    } catch (error: unknown) {
      showToast(`切换规则失败：${String(error)}`, "error");
    }
  };

  const handleAddRule = async (
    kind: RuleKind,
    name: string,
    pattern: string,
    onDone: () => void
  ) => {
    if (!name.trim() || !pattern.trim()) {
      showToast("请填写完整内容", "warn");
      return;
    }
    try {
      const created = await saveCustomRule(kind, name, pattern);
      setRules((prev) => [...prev, created]);
      onDone();
      showToast("已添加规则");
    } catch (error: unknown) {
      showToast(`添加失败：${String(error)}`, "error", { durationMs: 3500 });
    }
  };

  const handleDeleteRule = async (id: string) => {
    try {
      await deleteCustomRule(id);
      setRules((prev) => prev.filter((item) => item.id !== id));
      showToast("已删除自定义规则");
    } catch (error: unknown) {
      showToast(`删除失败：${String(error)}`, "error");
    }
  };

  const handleDisableHotkey = async (action: HotkeyAction) => {
    try {
      const statuses = await updateHotkey(action, "");
      setHotkeys(statuses);
      showToast("已禁用该热键");
    } catch (error: unknown) {
      showToast(`禁用失败：${String(error)}`, "error");
    }
  };

  const handleResetHotkeys = async () => {
    try {
      const statuses = await resetHotkeys();
      setHotkeys(statuses);
      showToast("已恢复默认热键");
    } catch (error: unknown) {
      showToast(`恢复失败：${String(error)}`, "error");
    }
  };

  const runExportPins = async (includeSensitiveRedacted: boolean) => {
    setExportConfirmSummary(null);
    try {
      const outcome = await exportPinItems(includeSensitiveRedacted);
      if (!outcome.cancelled) {
        showToast(outcome.message);
      }
    } catch (error: unknown) {
      showToast(`导出失败：${String(error)}`, "error");
    }
  };

  const handleExportPinsClick = async () => {
    try {
      const summary = await inspectPinExportSummary();
      if (summary.text_pins === 0) {
        showToast("暂无可导出的文本类 Pin 记录", "warn");
        return;
      }
      if (summary.sensitive_pins > 0) {
        // 含敏感条目时强制先弹出二次确认卡片，只允许脱敏导出或跳过
        setExportConfirmSummary(summary);
      } else {
        await runExportPins(false);
      }
    } catch (error: unknown) {
      showToast(`检查导出数据失败：${String(error)}`, "error");
    }
  };

  const handleImportPinsClick = async () => {
    try {
      const outcome = await importPinItems();
      if (!outcome.cancelled) {
        await Promise.all([loadItems(), loadBootstrap()]);
        showToast(outcome.message);
      }
    } catch (error: unknown) {
      showToast(`导入失败：${String(error)}`, "error", { durationMs: 3500 });
    }
  };

  const handleClearAll = async () => {
    try {
      const removed = await clearAllData();
      setConfirmClearAll(false);
      await Promise.all([loadItems(), loadBootstrap()]);
      showToast(`已清空全部数据（${removed} 条）`);
    } catch (error: unknown) {
      showToast(`清空失败：${String(error)}`, "error");
    }
  };

  const sectionTabs: ReadonlyArray<{ id: SettingsSectionId; label: string }> = [
    { id: "general", label: t.settings.tabs.general },
    { id: "hotkeys", label: t.settings.tabs.hotkeys },
    { id: "capture", label: t.settings.tabs.capture },
    { id: "paste", label: t.settings.tabs.paste },
    { id: "privacy", label: t.settings.tabs.privacy },
    { id: "screenshot", label: t.settings.tabs.screenshot },
    { id: "data", label: t.settings.tabs.data },
    { id: "mcp", label: t.settings.tabs.mcp },
    { id: "about", label: t.settings.tabs.about },
  ];

  const blacklistRules = rules.filter((r) => r.kind === "blacklist_process");
  const redactRules = rules.filter((r) => r.kind === "redact");
  const urlRules = rules.filter((r) => r.kind === "url_tracking_param");
  const hotkeys = bootstrapInfo?.hotkeys ?? [];

  return (
    <section className="settings-view" aria-label={t.settings.title}>
      <header className="settings-header" data-tauri-drag-region>
        <button
          type="button"
          className="settings-btn"
          onClick={closeSettings}
          title={t.settings.back}
        >
          {t.settings.back}
        </button>
        <span className="settings-title">{t.settings.title}</span>
        <span style={{ width: 48 }} />
      </header>

      <nav className="settings-tabs" aria-label={t.settings.title}>
        {sectionTabs.map((tab) => (
          <button
            key={tab.id}
            type="button"
            className={`settings-tab ${section === tab.id ? "active" : ""}`}
            onClick={() => setSection(tab.id)}
          >
            {tab.label}
          </button>
        ))}
      </nav>

      <div className="settings-body">
        {section === "general" && settings && (
          <>
            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.general.panelSection}
              </div>
              <div className="settings-row">
                <span>{t.settings.general.popupPos}</span>
                <select
                  className="settings-select"
                  value={settings.popup_position_mode}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      popup_position_mode: e.target
                        .value as AppSettings["popup_position_mode"],
                    })
                  }
                >
                  <option value="cursor">{t.settings.general.posCursor}</option>
                  <option value="dock_right">
                    {t.settings.general.posDockRight}
                  </option>
                  <option value="fixed">{t.settings.general.posFixed}</option>
                </select>
              </div>
              <div className="settings-row">
                <span>{t.settings.general.queueLimit}</span>
                <input
                  type="number"
                  min={10}
                  max={100}
                  className="settings-input num"
                  value={settings.queue_limit}
                  onChange={(e) => {
                    const raw = Number(e.target.value);
                    const nextVal = Number.isFinite(raw) ? raw : 30;
                    scheduleNumericSave({ ...settings, queue_limit: nextVal });
                  }}
                  onBlur={(e) => {
                    const raw = Number(e.currentTarget.value);
                    const nextVal = Math.max(10, Math.min(100, Number.isFinite(raw) ? raw : 30));
                    void persistSettings({ ...settings, queue_limit: nextVal }, true);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      const raw = Number(e.currentTarget.value);
                      const nextVal = Math.max(10, Math.min(100, Number.isFinite(raw) ? raw : 30));
                      void persistSettings({ ...settings, queue_limit: nextVal }, true);
                    }
                  }}
                />
              </div>
              <div className="settings-row">
                <span>{t.settings.general.pinLimit}</span>
                <input
                  type="number"
                  min={20}
                  max={500}
                  className="settings-input num"
                  value={settings.pin_limit}
                  onChange={(e) => {
                    const raw = Number(e.target.value);
                    const nextVal = Number.isFinite(raw) ? raw : 200;
                    scheduleNumericSave({ ...settings, pin_limit: nextVal });
                  }}
                  onBlur={(e) => {
                    const raw = Number(e.currentTarget.value);
                    const nextVal = Math.max(20, Math.min(500, Number.isFinite(raw) ? raw : 200));
                    void persistSettings({ ...settings, pin_limit: nextVal }, true);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      const raw = Number(e.currentTarget.value);
                      const nextVal = Math.max(20, Math.min(500, Number.isFinite(raw) ? raw : 200));
                      void persistSettings({ ...settings, pin_limit: nextVal }, true);
                    }
                  }}
                />
              </div>
              <div className="settings-row">
                <span>{t.settings.general.retentionDays}</span>
                <input
                  type="number"
                  min={1}
                  max={365}
                  className="settings-input num"
                  value={settings.image_cache_retention_days}
                  onChange={(e) => {
                    const raw = Number(e.target.value);
                    const nextVal = Number.isFinite(raw) ? raw : 7;
                    scheduleNumericSave({ ...settings, image_cache_retention_days: nextVal });
                  }}
                  onBlur={(e) => {
                    const raw = Number(e.currentTarget.value);
                    const nextVal = Math.max(1, Math.min(365, Number.isFinite(raw) ? raw : 7));
                    void persistSettings(
                      { ...settings, image_cache_retention_days: nextVal },
                      true
                    );
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      const raw = Number(e.currentTarget.value);
                      const nextVal = Math.max(1, Math.min(365, Number.isFinite(raw) ? raw : 7));
                      void persistSettings(
                        { ...settings, image_cache_retention_days: nextVal },
                        true
                      );
                    }
                  }}
                />
              </div>
              <div className="settings-row">
                <span>{t.settings.general.queueOrder}</span>
                <select
                  className="settings-select"
                  value={settings.queue_order}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      queue_order: e.target.value as AppSettings["queue_order"],
                    })
                  }
                >
                  <option value="fifo">{t.settings.general.fifo}</option>
                  <option value="lifo">{t.settings.general.lifo}</option>
                </select>
              </div>
            </div>

            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.general.startupSection}
              </div>
              <label className="settings-row">
                <span>{t.settings.general.autostart}</span>
                <input
                  type="checkbox"
                  checked={autostartEnabled}
                  onChange={(e) => void handleToggleAutostart(e.target.checked)}
                />
              </label>
              <label className="settings-row">
                <span>{t.settings.general.restoreOnRestart}</span>
                <input
                  type="checkbox"
                  checked={settings.pause_restore_on_restart}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      pause_restore_on_restart: e.target.checked,
                    })
                  }
                />
              </label>
              <div className="settings-row">
                <span>{t.settings.general.language}</span>
                <select
                  className="settings-select"
                  value={settings.language}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      language: e.target.value as AppSettings["language"],
                    })
                  }
                >
                  <option value="zh-CN">简体中文</option>
                  <option value="en-US">English</option>
                </select>
              </div>
              <div className="settings-row">
                <span>{t.settings.general.theme}</span>
                <select
                  className="settings-select"
                  value={settings.theme}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      theme: e.target.value as AppSettings["theme"],
                    })
                  }
                >
                  <option value="system">
                    {t.settings.general.themeSystem}
                  </option>
                  <option value="dark">{t.settings.general.themeDark}</option>
                  <option value="light">{t.settings.general.themeLight}</option>
                </select>
              </div>
            </div>

            <div className="settings-section">
              <div className="settings-section-head">
                <span className="settings-section-title">
                  {t.settings.general.visualSection}
                </span>
                <button
                  type="button"
                  className="settings-btn"
                  onClick={() =>
                    void persistSettings({
                      ...settings,
                      glass_material: "acrylic",
                      glass_opacity: 68,
                      glass_blur_px: 24,
                      glass_saturation: 160,
                      glass_specular: true,
                    })
                  }
                >
                  {t.settings.general.resetVisual}
                </button>
              </div>
              <div className="settings-row">
                <span>{t.settings.general.glassMaterial}</span>
                <select
                  className="settings-select"
                  value={settings.glass_material}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      glass_material: e.target
                        .value as AppSettings["glass_material"],
                    })
                  }
                >
                  <option value="acrylic">{t.settings.general.matAcrylic}</option>
                  <option value="mica">{t.settings.general.matMica}</option>
                  <option value="tabbed">{t.settings.general.matTabbed}</option>
                  <option value="solid">{t.settings.general.matSolid}</option>
                </select>
              </div>
              <div className="settings-row">
                <span>{t.settings.general.glassOpacity}</span>
                <span className="settings-range-wrap">
                  <input
                    type="range"
                    min={15}
                    max={95}
                    step={1}
                    className="settings-range"
                    value={settings.glass_opacity}
                    onChange={(e) => {
                      const next = {
                        ...settings,
                        glass_opacity: Number(e.target.value),
                      };
                      setSettings(next);
                      document.documentElement.style.setProperty(
                        "--glass-tint-alpha",
                        (next.glass_opacity / 100).toFixed(2)
                      );
                    }}
                    onMouseUp={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_opacity: Number(e.currentTarget.value),
                      })
                    }
                    onTouchEnd={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_opacity: Number(e.currentTarget.value),
                      })
                    }
                    onKeyUp={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_opacity: Number(e.currentTarget.value),
                      })
                    }
                  />
                  <span className="settings-range-val">
                    {settings.glass_opacity}%
                  </span>
                </span>
              </div>
              <div className="settings-row">
                <span>{t.settings.general.glassBlur}</span>
                <span className="settings-range-wrap">
                  <input
                    type="range"
                    min={0}
                    max={40}
                    step={1}
                    className="settings-range"
                    value={settings.glass_blur_px}
                    onChange={(e) => {
                      const next = {
                        ...settings,
                        glass_blur_px: Number(e.target.value),
                      };
                      setSettings(next);
                      document.documentElement.style.setProperty(
                        "--glass-blur-px",
                        `${next.glass_blur_px}px`
                      );
                    }}
                    onMouseUp={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_blur_px: Number(e.currentTarget.value),
                      })
                    }
                    onTouchEnd={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_blur_px: Number(e.currentTarget.value),
                      })
                    }
                    onKeyUp={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_blur_px: Number(e.currentTarget.value),
                      })
                    }
                  />
                  <span className="settings-range-val">
                    {settings.glass_blur_px}px
                  </span>
                </span>
              </div>
              <div className="settings-row">
                <span>{t.settings.general.glassSaturation}</span>
                <span className="settings-range-wrap">
                  <input
                    type="range"
                    min={100}
                    max={220}
                    step={5}
                    className="settings-range"
                    value={settings.glass_saturation}
                    onChange={(e) => {
                      const next = {
                        ...settings,
                        glass_saturation: Number(e.target.value),
                      };
                      setSettings(next);
                      document.documentElement.style.setProperty(
                        "--glass-saturation",
                        `${next.glass_saturation}%`
                      );
                    }}
                    onMouseUp={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_saturation: Number(e.currentTarget.value),
                      })
                    }
                    onTouchEnd={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_saturation: Number(e.currentTarget.value),
                      })
                    }
                    onKeyUp={(e) =>
                      void persistSettings({
                        ...settings,
                        glass_saturation: Number(e.currentTarget.value),
                      })
                    }
                  />
                  <span className="settings-range-val">
                    {settings.glass_saturation}%
                  </span>
                </span>
              </div>
              <label className="settings-row">
                <span>{t.settings.general.glassSpecular}</span>
                <input
                  type="checkbox"
                  checked={settings.glass_specular}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      glass_specular: e.target.checked,
                    })
                  }
                />
              </label>
            </div>
          </>
        )}

        {section === "hotkeys" && (
          <div className="settings-section">
            <div className="settings-section-head">
              <span className="settings-section-title">
                {t.settings.hotkeys.title}
              </span>
              <button
                type="button"
                className="settings-btn"
                onClick={() => void handleResetHotkeys()}
              >
                {t.settings.hotkeys.resetDefault}
              </button>
            </div>
            <div className="settings-row-sub">{t.settings.hotkeys.hint}</div>
            {hotkeys.map((hk) => {
              const isRecording = recordingAction === hk.action;
              const isConflict = hk.shortcut.length > 0 && !hk.registered;
              return (
                <div
                  key={hk.action}
                  className={`hotkey-card ${isConflict ? "conflict" : ""}`}
                >
                  <div className="hotkey-card-top">
                    <span>
                      {t.settings.hotkeys.labels[hk.action] ?? hk.display_name}
                    </span>
                    <span
                      className={`hotkey-keycap ${isRecording ? "recording" : ""}`}
                    >
                      {isRecording
                        ? t.settings.hotkeys.pressKeys
                        : hk.shortcut || t.settings.hotkeys.unset}
                    </span>
                  </div>
                  <div className="hotkey-card-top">
                    <span className="hotkey-error">
                      {hk.error ? `⚠ ${hk.error}` : ""}
                    </span>
                    <div className="hotkey-actions">
                      <button
                        type="button"
                        className="settings-btn"
                        onClick={() =>
                          setRecordingAction(isRecording ? null : hk.action)
                        }
                      >
                        {isRecording
                          ? t.settings.hotkeys.cancel
                          : t.settings.hotkeys.record}
                      </button>
                      {hk.shortcut && (
                        <button
                          type="button"
                          className="settings-btn"
                          onClick={() => void handleDisableHotkey(hk.action)}
                        >
                          {t.settings.hotkeys.disable}
                        </button>
                      )}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        )}

        {section === "capture" && settings && (
          <>
            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.capture.limitsTitle}
              </div>
              <div className="settings-row">
                <span>{t.settings.capture.maxTextMb}</span>
                <input
                  type="number"
                  min={1}
                  max={20}
                  className="settings-input num"
                  value={Math.round(settings.max_text_bytes / 1_048_576)}
                  onChange={(e) =>
                    scheduleNumericSave({
                      ...settings,
                      max_text_bytes:
                        Math.max(1, Math.min(20, Number(e.target.value) || 2)) *
                        1_048_576,
                    })
                  }
                  onBlur={(e) =>
                    void persistSettings(
                      {
                        ...settings,
                        max_text_bytes:
                          Math.max(1, Math.min(20, Number(e.currentTarget.value) || 2)) *
                          1_048_576,
                      },
                      true
                    )
                  }
                />
              </div>
              <div className="settings-row">
                <span>{t.settings.capture.maxImageMp}</span>
                <input
                  type="number"
                  min={10}
                  max={120}
                  className="settings-input num"
                  value={Math.round(settings.max_image_pixels / 1_000_000)}
                  onChange={(e) =>
                    scheduleNumericSave({
                      ...settings,
                      max_image_pixels:
                        Math.max(10, Math.min(120, Number(e.target.value) || 80)) *
                        1_000_000,
                    })
                  }
                  onBlur={(e) =>
                    void persistSettings(
                      {
                        ...settings,
                        max_image_pixels:
                          Math.max(10, Math.min(120, Number(e.currentTarget.value) || 80)) *
                          1_000_000,
                      },
                      true
                    )
                  }
                />
              </div>
              <label className="settings-row">
                <span>{t.settings.capture.recordTitle}</span>
                <input
                  type="checkbox"
                  checked={settings.record_window_title}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      record_window_title: e.target.checked,
                    })
                  }
                />
              </label>
            </div>

            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.capture.blacklistTitle}
              </div>
              <div className="rule-list">
                {blacklistRules.map((rule) => (
                  <div key={rule.id} className="rule-item">
                    <label className="rule-item-left">
                      <input
                        type="checkbox"
                        checked={rule.enabled}
                        onChange={() => void handleToggleRule(rule)}
                      />
                      <span className="rule-item-text">
                        <span className="rule-item-name">
                          {rule.builtin
                            ? (t.settings.privacy.builtinRuleLabels[rule.id] ??
                              rule.name)
                            : rule.name}
                        </span>
                        <span className="rule-item-pattern">{rule.pattern}</span>
                      </span>
                    </label>
                    {rule.builtin ? (
                      <span className="rule-badge">
                        {t.settings.capture.builtin}
                      </span>
                    ) : (
                      <button
                        type="button"
                        className="settings-btn danger"
                        onClick={() => void handleDeleteRule(rule.id)}
                      >
                        {t.settings.capture.del}
                      </button>
                    )}
                  </div>
                ))}
              </div>
              <div className="settings-add-form">
                <input
                  type="text"
                  className="settings-input grow"
                  placeholder={t.settings.capture.addPlaceholder}
                  value={newBlacklistProc}
                  onChange={(e) => setNewBlacklistProc(e.target.value)}
                />
                <button
                  type="button"
                  className="settings-btn primary"
                  onClick={() =>
                    void handleAddRule(
                      "blacklist_process",
                      newBlacklistProc,
                      newBlacklistProc,
                      () => setNewBlacklistProc("")
                    )
                  }
                >
                  {t.settings.capture.add}
                </button>
              </div>
            </div>
          </>
        )}

        {section === "paste" && settings && (
          <>
            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.paste.behaviorTitle}
              </div>
              <div className="settings-row">
                <span>{t.settings.paste.delayMs}</span>
                <input
                  type="number"
                  min={0}
                  max={1000}
                  className="settings-input num"
                  value={settings.paste_delay_ms}
                  onChange={(e) =>
                    scheduleNumericSave({
                      ...settings,
                      paste_delay_ms: Math.max(0, Math.min(1000, Number(e.target.value) || 0)),
                    })
                  }
                  onBlur={(e) =>
                    void persistSettings(
                      {
                        ...settings,
                        paste_delay_ms: Math.max(0, Math.min(1000, Number(e.currentTarget.value) || 0)),
                      },
                      true
                    )
                  }
                />
              </div>
              <label className="settings-row">
                <span>{t.settings.paste.restoreAfter}</span>
                <input
                  type="checkbox"
                  checked={settings.restore_clipboard_after_paste}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      restore_clipboard_after_paste: e.target.checked,
                    })
                  }
                />
              </label>
              <div className="settings-row">
                <span>{t.settings.paste.defaultTransform}</span>
                <select
                  className="settings-select"
                  value={settings.transform_default_action}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      transform_default_action: e.target
                        .value as AppSettings["transform_default_action"],
                    })
                  }
                >
                  <option value="paste">{t.settings.paste.outPaste}</option>
                  <option value="copy_only">{t.settings.paste.outCopy}</option>
                  <option value="save_as_new">
                    {t.settings.paste.outSaveNew}
                  </option>
                </select>
              </div>
            </div>

            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.paste.appMapTitle}
              </div>
              <div className="settings-row-sub">
                {t.settings.paste.appMapHint}
              </div>
              <div className="rule-list">
                {Object.entries(settings.app_paste_shortcuts).length === 0 ? (
                  <div className="settings-row-sub">
                    {t.settings.paste.appMapEmpty}
                  </div>
                ) : (
                  Object.entries(settings.app_paste_shortcuts).map(
                    ([proc, mode]) => (
                      <div key={proc} className="rule-item">
                        <span className="rule-item-name">{proc}</span>
                        <span className="hotkey-keycap">
                          {mode === "shift_insert" ? "Shift+Insert" : "Ctrl+V"}
                        </span>
                        <button
                          type="button"
                          className="settings-btn danger"
                          onClick={() => {
                            const updated = { ...settings.app_paste_shortcuts };
                            delete updated[proc];
                            void persistSettings({
                              ...settings,
                              app_paste_shortcuts: updated,
                            });
                          }}
                        >
                          {t.settings.capture.del}
                        </button>
                      </div>
                    )
                  )
                )}
              </div>
              <div className="settings-add-form">
                <input
                  type="text"
                  className="settings-input grow"
                  placeholder="WindowsTerminal.exe"
                  value={newAppShortcutProc}
                  onChange={(e) => setNewAppShortcutProc(e.target.value)}
                />
                <select
                  className="settings-select"
                  value={newAppShortcutKey}
                  onChange={(e) =>
                    setNewAppShortcutKey(
                      e.target.value as "ctrl_v" | "shift_insert"
                    )
                  }
                >
                  <option value="shift_insert">Shift+Insert</option>
                  <option value="ctrl_v">Ctrl+V</option>
                </select>
                <button
                  type="button"
                  className="settings-btn primary"
                  onClick={() => {
                    const proc = newAppShortcutProc.trim();
                    if (!proc) {
                      showToast("请输入进程名", "warn");
                      return;
                    }
                    void persistSettings({
                      ...settings,
                      app_paste_shortcuts: {
                        ...settings.app_paste_shortcuts,
                        [proc]: newAppShortcutKey,
                      },
                    });
                    setNewAppShortcutProc("");
                  }}
                >
                  {t.settings.paste.add}
                </button>
              </div>
            </div>
          </>
        )}

        {section === "privacy" && settings && (
          <>
            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.privacy.policyTitle}
              </div>
              <div className="settings-row">
                <span>{t.settings.privacy.sensitiveHandling}</span>
                <select
                  className="settings-select"
                  value={settings.sensitive_storage_policy}
                  onChange={(e) =>
                    void persistSettings({
                      ...settings,
                      sensitive_storage_policy: e.target
                        .value as AppSettings["sensitive_storage_policy"],
                    })
                  }
                >
                  <option value="memory">
                    {t.settings.privacy.policyMemory}
                  </option>
                  <option value="skip">{t.settings.privacy.policySkip}</option>
                </select>
              </div>
              <div className="settings-row-sub">
                {t.settings.privacy.policyHint}
              </div>
            </div>

            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.privacy.redactTitle}
              </div>
              <div className="rule-list">
                {redactRules.map((rule) => (
                  <div key={rule.id} className="rule-item">
                    <label className="rule-item-left">
                      <input
                        type="checkbox"
                        checked={rule.enabled}
                        onChange={() => void handleToggleRule(rule)}
                      />
                      <span className="rule-item-text">
                        <span className="rule-item-name">
                          {rule.builtin
                            ? (t.settings.privacy.builtinRuleLabels[rule.id] ??
                              rule.name)
                            : rule.name}
                        </span>
                        <span className="rule-item-pattern">{rule.pattern}</span>
                      </span>
                    </label>
                    {rule.builtin ? (
                      <span className="rule-badge">
                        {t.settings.privacy.builtin}
                      </span>
                    ) : (
                      <button
                        type="button"
                        className="settings-btn danger"
                        onClick={() => void handleDeleteRule(rule.id)}
                      >
                        {t.settings.privacy.del}
                      </button>
                    )}
                  </div>
                ))}
              </div>
              <div className="settings-add-form">
                <input
                  type="text"
                  className="settings-input grow"
                  placeholder={t.settings.privacy.namePlaceholder}
                  value={newRedactName}
                  onChange={(e) => setNewRedactName(e.target.value)}
                />
                <input
                  type="text"
                  className="settings-input grow"
                  placeholder={t.settings.privacy.regexPlaceholder}
                  value={newRedactPattern}
                  onChange={(e) => setNewRedactPattern(e.target.value)}
                />
                <button
                  type="button"
                  className="settings-btn primary"
                  onClick={() =>
                    void handleAddRule(
                      "redact",
                      newRedactName,
                      newRedactPattern,
                      () => {
                        setNewRedactName("");
                        setNewRedactPattern("");
                      }
                    )
                  }
                >
                  {t.settings.privacy.add}
                </button>
              </div>
            </div>

            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.privacy.urlTitle}
              </div>
              <div className="rule-list">
                {urlRules.map((rule) => (
                  <div key={rule.id} className="rule-item">
                    <label className="rule-item-left">
                      <input
                        type="checkbox"
                        checked={rule.enabled}
                        onChange={() => void handleToggleRule(rule)}
                      />
                      <span className="rule-item-pattern">{rule.pattern}</span>
                    </label>
                    {rule.builtin ? (
                      <span className="rule-badge">
                        {t.settings.privacy.builtin}
                      </span>
                    ) : (
                      <button
                        type="button"
                        className="settings-btn danger"
                        onClick={() => void handleDeleteRule(rule.id)}
                      >
                        {t.settings.privacy.del}
                      </button>
                    )}
                  </div>
                ))}
              </div>
              <div className="settings-add-form">
                <input
                  type="text"
                  className="settings-input grow"
                  placeholder={t.settings.privacy.urlPlaceholder}
                  value={newUrlParam}
                  onChange={(e) => setNewUrlParam(e.target.value)}
                />
                <button
                  type="button"
                  className="settings-btn primary"
                  onClick={() =>
                    void handleAddRule(
                      "url_tracking_param",
                      newUrlParam,
                      newUrlParam,
                      () => setNewUrlParam("")
                    )
                  }
                >
                  {t.settings.privacy.add}
                </button>
              </div>
            </div>
          </>
        )}

        {section === "screenshot" && settings && (
          <div className="settings-section">
            <div className="settings-section-title">
              {t.settings.screenshot.title}
            </div>
            <label className="settings-row">
              <span>{t.settings.screenshot.includeCursor}</span>
              <input
                type="checkbox"
                checked={settings.capture_include_cursor}
                onChange={(e) =>
                  void persistSettings({
                    ...settings,
                    capture_include_cursor: e.target.checked,
                  })
                }
              />
            </label>
            <div className="settings-row">
              <span>{t.settings.screenshot.win10Fallback}</span>
              <select
                className="settings-select"
                value={settings.capture_win10_fallback}
                onChange={(e) =>
                  void persistSettings({
                    ...settings,
                    capture_win10_fallback: e.target
                      .value as AppSettings["capture_win10_fallback"],
                  })
                }
              >
                <option value="wgc">WGC</option>
                <option value="print_window">PrintWindow</option>
              </select>
            </div>
            <div className="settings-row">
              <span>{t.settings.screenshot.thumbFormat}</span>
              <span className="settings-row-sub">JPEG q=82</span>
            </div>
            <div className="settings-row">
              <span>{t.settings.screenshot.ocrLangsTitle}</span>
              <button
                type="button"
                className="settings-btn"
                onClick={() => void openLanguageSettings()}
              >
                {t.settings.screenshot.installLangPack}
              </button>
            </div>
            <div className="settings-row-sub">
              {ocrLanguages.length > 0
                ? ocrLanguages.map((l) => `${l.display_name} (${l.tag})`).join(" · ")
                : t.settings.screenshot.ocrLangsEmpty}
            </div>
          </div>
        )}

        {section === "data" && (
          <>
            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.data.dirTitle}
              </div>
              <div className="settings-path-box">
                {bootstrapInfo?.paths.root_dir ?? "%LOCALAPPDATA%\\ShelfClip"}
              </div>
              <div className="settings-row">
                <button
                  type="button"
                  className="settings-btn"
                  onClick={() =>
                    void runCacheCleanup()
                      .then((report) => {
                        void loadItems();
                        showToast(
                          `已清理：过期图片 ${report.removed_expired_images} · 无主文件 ${report.removed_orphan_files}`
                        );
                      })
                      .catch((error: unknown) =>
                        showToast(`清理失败：${String(error)}`, "error")
                      )
                  }
                >
                  {t.settings.data.cleanCache}
                </button>
                <button
                  type="button"
                  className="settings-btn"
                  onClick={() =>
                    void openDataDir().catch((error: unknown) =>
                      showToast(`打开失败：${String(error)}`, "error")
                    )
                  }
                >
                  {t.settings.data.openDir}
                </button>
              </div>
            </div>

            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.data.pinTransferTitle}
              </div>
              <div className="hotkey-actions">
                <button
                  type="button"
                  className="settings-btn primary"
                  onClick={() => void handleExportPinsClick()}
                >
                  {t.settings.data.exportPins}
                </button>
                <button
                  type="button"
                  className="settings-btn"
                  onClick={() => void handleImportPinsClick()}
                >
                  {t.settings.data.importPins}
                </button>
              </div>

              {exportConfirmSummary && (
                <div className="danger-confirm-box">
                  <span>
                    {t.settings.data.exportConfirmTitle(
                      exportConfirmSummary.sensitive_pins
                    )}
                  </span>
                  <div className="hotkey-actions">
                    <button
                      type="button"
                      className="settings-btn primary"
                      onClick={() => void runExportPins(true)}
                    >
                      {t.settings.data.exportRedactedConfirm}
                    </button>
                    <button
                      type="button"
                      className="settings-btn"
                      onClick={() => void runExportPins(false)}
                    >
                      {t.settings.data.exportSkipSensitive}
                    </button>
                    <button
                      type="button"
                      className="settings-btn"
                      onClick={() => setExportConfirmSummary(null)}
                    >
                      {t.settings.data.cancel}
                    </button>
                  </div>
                </div>
              )}
            </div>

            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.data.dangerTitle}
              </div>
              {!confirmClearAll ? (
                <button
                  type="button"
                  className="settings-btn danger"
                  onClick={() => setConfirmClearAll(true)}
                >
                  {t.settings.data.clearAll}
                </button>
              ) : (
                <div className="danger-confirm-box">
                  <span>{t.settings.data.clearConfirmText}</span>
                  <div className="hotkey-actions">
                    <button
                      type="button"
                      className="settings-btn danger"
                      onClick={() => void handleClearAll()}
                    >
                      {t.settings.data.clearConfirmBtn}
                    </button>
                    <button
                      type="button"
                      className="settings-btn"
                      onClick={() => setConfirmClearAll(false)}
                    >
                      {t.settings.data.cancel}
                    </button>
                  </div>
                </div>
              )}
            </div>
          </>
        )}

        {section === "mcp" && (
          <>
            <div className="settings-section">
              <div className="settings-section-title">
                {t.settings.mcp.title}
              </div>
              <label className="settings-row">
                <span>{t.settings.mcp.enableLabel}</span>
                <input
                  type="checkbox"
                  checked={mcpStatus?.enabled ?? bootstrapInfo?.mcp_enabled ?? false}
                  onChange={(e) => void handleToggleMcp(e.target.checked)}
                />
              </label>
              <div className="settings-row">
                <span className="settings-row-sub">
                  {(mcpStatus?.enabled ?? bootstrapInfo?.mcp_enabled)
                    ? t.settings.mcp.statusOn
                    : t.settings.mcp.statusOff}
                </span>
                {(mcpStatus?.enabled ?? bootstrapInfo?.mcp_enabled) && (
                  <button
                    type="button"
                    className="settings-btn danger"
                    onClick={() => void handleToggleMcp(false)}
                  >
                    {t.settings.mcp.disableNow}
                  </button>
                )}
              </div>
              <div className="settings-row-sub">
                {t.settings.mcp.securityNote}
              </div>
            </div>

            <div className="settings-section">
              <div className="settings-row">
                <div className="settings-section-title">
                  {t.settings.mcp.configTitle}
                </div>
                <button
                  type="button"
                  className="settings-btn primary"
                  onClick={() => void handleCopyMcpConfig()}
                >
                  {t.settings.mcp.copyConfig}
                </button>
              </div>
              <pre className="settings-code-box">
                {mcpStatus?.config_snippet ?? "{}"}
              </pre>
            </div>

            <div className="settings-section">
              <div className="settings-row">
                <div className="settings-section-title">
                  {t.settings.mcp.logsTitle} ({mcpLogs.length})
                </div>
                <div className="hotkey-actions">
                  <button
                    type="button"
                    className="settings-btn"
                    onClick={() => void refreshMcpData()}
                  >
                    {t.settings.mcp.refreshLogs}
                  </button>
                  <button
                    type="button"
                    className="settings-btn danger"
                    disabled={mcpLogs.length === 0}
                    onClick={() => void handleClearMcpLogs()}
                  >
                    {t.settings.mcp.clearLogs}
                  </button>
                </div>
              </div>
              {mcpLogs.length === 0 ? (
                <div className="settings-row-sub">
                  {t.settings.mcp.logsEmpty}
                </div>
              ) : (
                <div className="rule-list">
                  {mcpLogs.map((log) => {
                    const statusLabel =
                      log.status === "ok"
                        ? t.settings.mcp.statusOk
                        : log.status === "denied_disabled"
                          ? t.settings.mcp.statusDenied
                          : t.settings.mcp.statusError;
                    const badgeClass =
                      log.status === "ok"
                        ? "mcp-log-status ok"
                        : log.status === "denied_disabled"
                          ? "mcp-log-status denied"
                          : "mcp-log-status err";
                    const timeStr = new Date(log.created_at).toLocaleTimeString();
                    return (
                      <div key={log.id} className="rule-item">
                        <div className="rule-item-text">
                          <span className="rule-item-name">
                            {timeStr} · {log.tool_name ?? log.method}
                            {log.client_name ? ` (${log.client_name})` : ""}
                          </span>
                          <span className="rule-item-pattern">
                            {log.args_summary ?? "—"} · #{log.result_count}
                          </span>
                        </div>
                        <span className={badgeClass}>{statusLabel}</span>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </>
        )}

        {section === "about" && (
          <div className="settings-section">
            <div className="settings-section-title">
              ShelfClip v{bootstrapInfo?.app_version ?? "0.1.0"}
            </div>
            <div className="settings-row-sub">
              {bootstrapInfo?.os_compat.display_version ?? "Windows"} (build{" "}
              {bootstrapInfo?.os_compat.build_number ?? "-"}) ·{" "}
              {bootstrapInfo?.os_compat.backdrop_mode ?? "-"}
            </div>
            <div className="settings-row-sub">{t.settings.about.offlineNote}</div>
            <div className="settings-section-title" style={{ marginTop: 4 }}>
              {t.settings.about.licensesTitle}
            </div>
            <ul className="license-list">
              <li>Tauri v2 / wry / tao — MIT / Apache-2.0</li>
              <li>React 18 / Zustand / dnd-kit — MIT</li>
              <li>rusqlite (SQLite bundled) — MIT / Public Domain</li>
              <li>windows-rs — MIT / Apache-2.0</li>
              <li>
                blake3 / regex / url / serde / tracing / thiserror / zeroize —
                MIT / Apache-2.0
              </li>
              <li>image (png/jpeg) — MIT / Apache-2.0</li>
            </ul>
          </div>
        )}
      </div>
    </section>
  );
}
