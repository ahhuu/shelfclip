import { useUiStore } from "../stores/useUiStore";

export type Language = "zh-CN" | "en-US";

/** 界面文案强类型字典（零依赖中英文双语切换） */
export interface Messages {
  topBar: {
    paused: string;
    listening: string;
    pauseTitle: string;
    resumeTitle: string;
    queue: string;
    queueTitle: string;
    searchPlaceholder: string;
    clearSearch: string;
    settings: string;
    settingsConflict: string;
    hideTitle: string;
    mcpOpenTitle: string;
    mcpDisableTitle: string;
    mcpDisabledToast: string;
  };
  tabs: {
    queue: string;
    pinned: string;
    clear: string;
    clearTitle: string;
    fifo: string;
    lifo: string;
    remaining: (n: number) => string;
    resetQueue: string;
    uipiWarning: (proc: string) => string;
    selectedCount: (n: number) => string;
    mergeTransform: string;
    batchDelete: string;
    cancel: string;
  };
  list: {
    emptySearch: string;
    emptySearchHint: string;
    emptyQueue: string;
    emptyQueueHint: string;
    emptyPinned: string;
    emptyPinnedHint: string;
  };
  card: {
    consumed: string;
    tempPin: string;
    view: string;
    viewTitle: string;
    pin: string;
    unpin: string;
    redact: string;
    copy: string;
    pinFloat: string;
    ocr: string;
    more: string;
    del: string;
  };
  footer: string;
  menu: {
    paste: string;
    copyOnly: string;
    saveAsNew: string;
    altHint: string;
    openDetail: string;
    groupMerge: (n: number) => string;
    groupImage: string;
    groupPrivacy: string;
    groupColor: string;
    groupUrl: string;
    groupCode: string;
    groupCleanup: string;
    groupSaveAs: string;
    autoLang: string;
    mergeNewlines: string;
    mergeNumbered: string;
    mergeBulleted: string;
    mergeBlockquote: string;
    mergeJson: string;
    mergeCsv: string;
    imgSmart: string;
    imgBody: string;
    imgPath: string;
    imgFile: string;
    imgPinFloat: string;
    imgOcr: string;
    installLangPack: string;
    redactSafe: string;
    urlStrip: string;
    urlMd: string;
    dedent: string;
    wrapAuto: string;
    extractErrors: string;
    stripFormatting: string;
    cleanInvisible: string;
    collapseBlank: string;
    trimWhitespace: string;
    normalizePunct: string;
  };
  settings: {
    back: string;
    title: string;
    tabs: {
      general: string;
      hotkeys: string;
      capture: string;
      paste: string;
      privacy: string;
      screenshot: string;
      data: string;
      mcp: string;
      about: string;
    };
    general: {
      panelSection: string;
      popupPos: string;
      posCursor: string;
      posDockRight: string;
      posFixed: string;
      queueLimit: string;
      pinLimit: string;
      retentionDays: string;
      queueOrder: string;
      fifo: string;
      lifo: string;
      startupSection: string;
      autostart: string;
      restoreOnRestart: string;
      language: string;
      theme: string;
      themeSystem: string;
      themeDark: string;
      themeLight: string;
      visualSection: string;
      glassMaterial: string;
      matAcrylic: string;
      matMica: string;
      matTabbed: string;
      matSolid: string;
      glassOpacity: string;
      glassBlur: string;
      glassSaturation: string;
      glassSpecular: string;
      resetVisual: string;
    };
    hotkeys: {
      title: string;
      resetDefault: string;
      hint: string;
      pressKeys: string;
      unset: string;
      record: string;
      cancel: string;
      disable: string;
      labels: Record<string, string>;
    };
    capture: {
      limitsTitle: string;
      maxTextMb: string;
      maxImageMp: string;
      recordTitle: string;
      blacklistTitle: string;
      builtin: string;
      del: string;
      addPlaceholder: string;
      add: string;
    };
    paste: {
      behaviorTitle: string;
      delayMs: string;
      restoreAfter: string;
      defaultTransform: string;
      outPaste: string;
      outCopy: string;
      outSaveNew: string;
      appMapTitle: string;
      appMapHint: string;
      appMapEmpty: string;
      add: string;
    };
    privacy: {
      policyTitle: string;
      sensitiveHandling: string;
      policyMemory: string;
      policySkip: string;
      policyHint: string;
      redactTitle: string;
      namePlaceholder: string;
      regexPlaceholder: string;
      urlTitle: string;
      urlPlaceholder: string;
      builtin: string;
      del: string;
      add: string;
      builtinRuleLabels: Record<string, string>;
    };
    screenshot: {
      title: string;
      includeCursor: string;
      win10Fallback: string;
      thumbFormat: string;
      ocrLangsTitle: string;
      ocrLangsEmpty: string;
      installLangPack: string;
    };
    data: {
      dirTitle: string;
      openDir: string;
      cleanCache: string;
      pinTransferTitle: string;
      exportPins: string;
      importPins: string;
      exportConfirmTitle: (sensitiveCount: number) => string;
      exportRedactedConfirm: string;
      exportSkipSensitive: string;
      cancel: string;
      dangerTitle: string;
      clearAll: string;
      clearConfirmText: string;
      clearConfirmBtn: string;
    };
    mcp: {
      title: string;
      enableLabel: string;
      disableNow: string;
      statusOn: string;
      statusOff: string;
      securityNote: string;
      configTitle: string;
      copyConfig: string;
      copiedToast: string;
      logsTitle: string;
      refreshLogs: string;
      clearLogs: string;
      logsEmpty: string;
      statusOk: string;
      statusDenied: string;
      statusError: string;
    };
    about: {
      offlineNote: string;
      licensesTitle: string;
    };
  };
}

const ZH_CN: Messages = {
  topBar: {
    paused: "已暂停",
    listening: "监听中",
    pauseTitle: "点击暂停剪贴板监听",
    resumeTitle: "点击恢复剪贴板监听",
    queue: "队列",
    queueTitle: "切换 FIFO 队列消费模式 (Alt+Q)",
    searchPlaceholder: "搜索… (输入即搜 / Ctrl+F)",
    clearSearch: "清空搜索",
    settings: "设置",
    settingsConflict: "设置（存在热键冲突）",
    hideTitle: "隐藏到托盘 (Esc)",
    mcpOpenTitle: "MCP 已开启，点击查看访问记录",
    mcpDisableTitle: "一键关闭本地 MCP 接口",
    mcpDisabledToast: "已关闭本地只读 MCP 接口",
  },
  tabs: {
    queue: "暂存队列",
    pinned: "Pin 钉选区",
    clear: "清空",
    clearTitle: "清空暂存队列（不影响 Pin 区）",
    fifo: "先进先出",
    lifo: "后进先出",
    remaining: (n) => `剩余 ${n} 项 · Alt+Q`,
    resetQueue: "重置队列",
    uipiWarning: (proc) =>
      `目标窗口 ${proc} 为管理员权限：将仅复制内容，请手动按 Ctrl+V`,
    selectedCount: (n) => `已选中 ${n} 项`,
    mergeTransform: "合并/转换",
    batchDelete: "批量删除",
    cancel: "取消",
  },
  list: {
    emptySearch: "未找到匹配的记录",
    emptySearchHint: "敏感条目仅支持按脱敏摘要检索",
    emptyQueue: "暂存队列为空",
    emptyQueueHint: "复制文本、代码、链接、色值或图片即可入架",
    emptyPinned: "Pin 钉选区为空",
    emptyPinnedHint: "将重要条目 Pin 住后不会被新复制顶掉",
  },
  card: {
    consumed: "已消费",
    tempPin: "临时",
    view: "查看",
    viewTitle: "在新窗口查看完整详情 (Space)",
    pin: "Pin",
    unpin: "解Pin",
    redact: "脱敏",
    copy: "复制",
    pinFloat: "贴图",
    ocr: "OCR",
    more: "更多转换 / 另存为 (右键 / Shift+F10)",
    del: "删",
  },
  footer: "↑↓ 选择 · Space 查看全文 · Enter 粘贴 · 右键/Shift+F10 转换 · Esc 隐藏",
  menu: {
    paste: "粘贴",
    copyOnly: "仅复制",
    saveAsNew: "存为新卡",
    altHint: "Alt+点仅复制",
    openDetail: "新窗口查看完整详情 (Space)",
    groupMerge: (n) => `多选合并（${n} 项）`,
    groupImage: "图片复制",
    groupPrivacy: "隐私安全",
    groupColor: "颜色转换",
    groupUrl: "URL 处理",
    groupCode: "代码与日志",
    groupCleanup: "文本清洗",
    groupSaveAs: "另存为文件",
    autoLang: "自动",
    mergeNewlines: "换行拼接",
    mergeNumbered: "编号列表 (1. 2. 3.)",
    mergeBulleted: "无序列表 (- ...)",
    mergeBlockquote: "Markdown 引用 (> ...)",
    mergeJson: "JSON 数组",
    mergeCsv: "CSV 单列",
    imgSmart: "智能复制（图+文件+路径）",
    imgBody: "仅图片本体",
    imgPath: "仅文件路径",
    imgFile: "复制为文件 (.png)",
    imgPinFloat: "贴图置顶（滚轮缩放 / Ctrl+滚轮透明）",
    imgOcr: "OCR 提取文字",
    installLangPack: "去安装",
    redactSafe: "脱敏安全输出",
    urlStrip: "剥离跟踪参数 (utm/spm…)",
    urlMd: "转为 Markdown 链接",
    dedent: "去除公共缩进",
    wrapAuto: "包裹 Markdown 代码块（自动语言）",
    extractErrors: "提取报错行（前后 3 行）",
    stripFormatting: "去除富文本样式（纯文本）",
    cleanInvisible: "清理 NBSP / 零宽字符",
    collapseBlank: "合并多余空行",
    trimWhitespace: "修剪首尾空白",
    normalizePunct: "全角标点转半角",
  },
  settings: {
    back: "← 返回",
    title: "设置",
    tabs: {
      general: "通用",
      hotkeys: "热键",
      capture: "采集",
      paste: "粘贴",
      privacy: "隐私",
      screenshot: "截图",
      data: "数据",
      mcp: "MCP",
      about: "关于",
    },
    general: {
      panelSection: "面板与容量",
      popupPos: "呼出位置",
      posCursor: "鼠标附近",
      posDockRight: "右侧停靠",
      posFixed: "记忆固定位置",
      queueLimit: "暂存区上限 (10-100)",
      pinLimit: "Pin 区上限 (20-500)",
      retentionDays: "图片缓存保留天数",
      queueOrder: "队列消费顺序",
      fifo: "先进先出 (FIFO)",
      lifo: "后进先出 (LIFO)",
      startupSection: "启动与外观",
      autostart: "开机自启动（仅驻留托盘）",
      restoreOnRestart: "重启后恢复监听",
      language: "界面语言",
      theme: "主题",
      themeSystem: "跟随系统",
      themeDark: "深色",
      themeLight: "浅色",
      visualSection: "液态玻璃与模糊质感",
      glassMaterial: "窗口材质",
      matAcrylic: "液态玻璃 (Acrylic)",
      matMica: "云母 (Mica)",
      matTabbed: "深层云母 (Mica Alt)",
      matSolid: "纯净磨砂 (Solid)",
      glassOpacity: "玻璃透明度",
      glassBlur: "高斯模糊强度",
      glassSaturation: "色彩饱和度",
      glassSpecular: "边缘镜面高光",
      resetVisual: "恢复默认",
    },
    hotkeys: {
      title: "全局热键",
      resetDefault: "恢复默认",
      hint: "点击「录制」后直接按下新组合键，按 Esc 取消录制。冲突热键不会影响其他功能。",
      pressKeys: "请按键…",
      unset: "未设置",
      record: "录制",
      cancel: "取消",
      disable: "禁用",
      labels: {
        toggle_panel: "呼出/隐藏面板",
        queue_paste: "队列粘贴",
        capture_window: "窗口静默抓拍",
        capture_region: "区域截图",
        toggle_pause: "暂停/恢复采集",
      },
    },
    capture: {
      limitsTitle: "采集限制",
      maxTextMb: "单条文本上限 (MB)",
      maxImageMp: "单图上限 (百万像素)",
      recordTitle: "记录来源窗口标题",
      blacklistTitle: "进程黑名单",
      builtin: "内置",
      del: "删",
      addPlaceholder: "进程名，如 MyVault.exe",
      add: "添加",
    },
    paste: {
      behaviorTitle: "粘贴行为",
      delayMs: "步骤延迟 (ms)",
      restoreAfter: "粘贴后恢复原剪贴板",
      defaultTransform: "转换默认输出",
      outPaste: "直接粘贴",
      outCopy: "仅复制",
      outSaveNew: "存为新卡",
      appMapTitle: "按应用粘贴按键映射",
      appMapHint: "例如部分终端可设置为 Shift+Insert。",
      appMapEmpty: "暂未配置自定义映射",
      add: "添加",
    },
    privacy: {
      policyTitle: "敏感条目策略",
      sensitiveHandling: "未 Pin 敏感内容处理",
      policyMemory: "仅存内存（推荐）",
      policySkip: "完全不记录",
      policyHint:
        "Pin 敏感条目时自动采用 Windows DPAPI 加密落盘；摘要、搜索与日志中永不出现敏感原文。",
      redactTitle: "脱敏嗅探规则",
      namePlaceholder: "规则名",
      regexPlaceholder: "正则，如 TK-\\d{6}",
      urlTitle: "URL 跟踪参数剥离",
      urlPlaceholder: "参数名或前缀，如 ref_*",
      builtin: "内置",
      del: "删",
      add: "添加",
      builtinRuleLabels: {
        redact_cloud_key: "云服务/平台密钥前缀",
        redact_generic_token: "通用 Token / JWT",
        redact_private_key: "SSH/PEM 私钥块",
        redact_phone_cn: "中国大陆手机号",
        redact_email: "电子邮箱",
        redact_id_card_cn: "居民身份证号（含校验位）",
        redact_bank_card: "银行卡号（含 Luhn 校验）",
        redact_win_user_path: "Windows 用户目录路径",
        url_utm: "UTM 参数",
      },
    },
    screenshot: {
      title: "截图选项（Phase 4 生效）",
      includeCursor: "抓拍包含鼠标光标",
      win10Fallback: "Win10 窗口抓拍回退",
      thumbFormat: "缩略图格式",
      ocrLangsTitle: "已安装 OCR 语言包",
      ocrLangsEmpty: "未检测到 OCR 语言包",
      installLangPack: "安装语言包",
    },
    data: {
      dirTitle: "本地数据目录",
      openDir: "打开目录",
      cleanCache: "清理过期与无主缓存",
      pinTransferTitle: "Pin 区导入与导出（JSON）",
      exportPins: "导出 Pin 区",
      importPins: "导入 Pin 区",
      exportConfirmTitle: (n) =>
        `检测到 ${n} 条敏感 Pin 记录：导出时不会包含明文，仅会以脱敏形式写入 JSON。`,
      exportRedactedConfirm: "脱敏导出",
      exportSkipSensitive: "跳过敏感项",
      cancel: "取消",
      dangerTitle: "危险操作",
      clearAll: "清空全部剪贴板数据",
      clearConfirmText:
        "确认清空全部暂存区与 Pin 区记录及缓存图片？设置与规则将保留，此操作不可撤销。",
      clearConfirmBtn: "确认清空",
    },
    mcp: {
      title: "本地只读 MCP 接口（stdio）",
      enableLabel: "允许本地 AI 工具通过 stdio 只读检索",
      disableNow: "一键关闭 MCP",
      statusOn: "已开启（仅本地 stdio，零端口）",
      statusOff: "已关闭（默认安全状态）",
      securityNote:
        "严格只读，不监听任何网络端口；命中敏感标记或 DPAPI 加密的条目永不解密，仅返回脱敏摘要。",
      configTitle: "AI 客户端配置（mcpServers）",
      copyConfig: "复制配置",
      copiedToast: "已复制 MCP 配置 JSON",
      logsTitle: "最近访问记录（不含正文）",
      refreshLogs: "刷新",
      clearLogs: "清空",
      logsEmpty: "暂无 MCP 访问记录",
      statusOk: "成功",
      statusDenied: "已拦截",
      statusError: "异常",
    },
    about: {
      offlineNote:
        "纯本地离线工具：零网络请求、零遥测、不内置自动更新。如需检查新版本，请手动访问项目发布页下载。",
      licensesTitle: "主要开源组件许可",
    },
  },
};

const EN_US: Messages = {
  topBar: {
    paused: "Paused",
    listening: "Live",
    pauseTitle: "Click to pause clipboard capture",
    resumeTitle: "Click to resume clipboard capture",
    queue: "Queue",
    queueTitle: "Toggle FIFO queue mode (Alt+Q)",
    searchPlaceholder: "Search… (type or Ctrl+F)",
    clearSearch: "Clear search",
    settings: "Settings",
    settingsConflict: "Settings (hotkey conflict)",
    hideTitle: "Hide to tray (Esc)",
    mcpOpenTitle: "MCP active, click to view access logs",
    mcpDisableTitle: "Disable local MCP now",
    mcpDisabledToast: "Local read-only MCP disabled",
  },
  tabs: {
    queue: "Queue",
    pinned: "Pinned",
    clear: "Clear",
    clearTitle: "Clear queue (keeps Pinned items)",
    fifo: "FIFO",
    lifo: "LIFO",
    remaining: (n) => `${n} left · Alt+Q`,
    resetQueue: "Reset",
    uipiWarning: (proc) =>
      `${proc} runs elevated: content will be copied only, press Ctrl+V manually`,
    selectedCount: (n) => `${n} selected`,
    mergeTransform: "Transform",
    batchDelete: "Delete",
    cancel: "Cancel",
  },
  list: {
    emptySearch: "No matching items",
    emptySearchHint: "Sensitive items match masked previews only",
    emptyQueue: "Queue is empty",
    emptyQueueHint: "Copy text, code, URLs, colors, or images to start",
    emptyPinned: "Pinned zone is empty",
    emptyPinnedHint: "Pin important items so they are never evicted",
  },
  card: {
    consumed: "Used",
    tempPin: "Temp",
    view: "View",
    viewTitle: "Open full detail window (Space)",
    pin: "Pin",
    unpin: "Unpin",
    redact: "Safe",
    copy: "Copy",
    pinFloat: "Float",
    ocr: "OCR",
    more: "Transforms / Save as (Right-click / Shift+F10)",
    del: "Del",
  },
  footer: "↑↓ Move · Space Detail · Enter Paste · Right-click/Shift+F10 Transform · Esc Hide",
  menu: {
    paste: "Paste",
    copyOnly: "Copy",
    saveAsNew: "New card",
    altHint: "Alt+Click copies only",
    openDetail: "Open detail window (Space)",
    groupMerge: (n) => `Merge (${n} items)`,
    groupImage: "Image actions",
    groupPrivacy: "Privacy",
    groupColor: "Color convert",
    groupUrl: "URL tools",
    groupCode: "Code & log",
    groupCleanup: "Text cleanup",
    groupSaveAs: "Save as file",
    autoLang: "Auto",
    mergeNewlines: "Join with newlines",
    mergeNumbered: "Numbered list (1. 2. 3.)",
    mergeBulleted: "Bulleted list (- ...)",
    mergeBlockquote: "Markdown quote (> ...)",
    mergeJson: "JSON array",
    mergeCsv: "CSV column",
    imgSmart: "Smart copy (image+file+path)",
    imgBody: "Image data only",
    imgPath: "File path only",
    imgFile: "Copy as file (.png)",
    imgPinFloat: "Pin on top (Wheel zoom / Ctrl+Wheel opacity)",
    imgOcr: "Extract text (OCR)",
    installLangPack: "Install",
    redactSafe: "Redacted safe output",
    urlStrip: "Strip tracking params (utm/spm…)",
    urlMd: "Convert to Markdown link",
    dedent: "Remove common indent",
    wrapAuto: "Wrap Markdown code block (auto)",
    extractErrors: "Extract error lines (±3)",
    stripFormatting: "Strip formatting (plain text)",
    cleanInvisible: "Remove NBSP / zero-width chars",
    collapseBlank: "Collapse extra blank lines",
    trimWhitespace: "Trim whitespace",
    normalizePunct: "Full-width to half-width punct.",
  },
  settings: {
    back: "← Back",
    title: "Settings",
    tabs: {
      general: "General",
      hotkeys: "Hotkeys",
      capture: "Capture",
      paste: "Paste",
      privacy: "Privacy",
      screenshot: "Capture+",
      data: "Data",
      mcp: "MCP",
      about: "About",
    },
    general: {
      panelSection: "Panel & limits",
      popupPos: "Popup position",
      posCursor: "Near cursor",
      posDockRight: "Dock right",
      posFixed: "Saved position",
      queueLimit: "Queue limit (10-100)",
      pinLimit: "Pin limit (20-500)",
      retentionDays: "Image cache days",
      queueOrder: "Queue order",
      fifo: "FIFO (oldest first)",
      lifo: "LIFO (newest first)",
      startupSection: "Startup & theme",
      autostart: "Launch at startup (tray only)",
      restoreOnRestart: "Resume capture on restart",
      language: "Language",
      theme: "Theme",
      themeSystem: "System",
      themeDark: "Dark",
      themeLight: "Light",
      visualSection: "Liquid Glass & Blur",
      glassMaterial: "Backdrop material",
      matAcrylic: "Liquid Glass (Acrylic)",
      matMica: "Mica",
      matTabbed: "Mica Alt (Tabbed)",
      matSolid: "Frosted Solid",
      glassOpacity: "Glass opacity",
      glassBlur: "Gaussian blur",
      glassSaturation: "Saturation",
      glassSpecular: "Specular edge highlight",
      resetVisual: "Reset",
    },
    hotkeys: {
      title: "Global hotkeys",
      resetDefault: "Reset",
      hint: "Click Record and press a shortcut combo (Esc cancels). Conflicts never block other features.",
      pressKeys: "Press keys…",
      unset: "Unset",
      record: "Record",
      cancel: "Cancel",
      disable: "Disable",
      labels: {
        toggle_panel: "Toggle panel",
        queue_paste: "Queue paste",
        capture_window: "Silent window capture",
        capture_region: "Region capture",
        toggle_pause: "Pause/Resume capture",
      },
    },
    capture: {
      limitsTitle: "Capture limits",
      maxTextMb: "Max text size (MB)",
      maxImageMp: "Max image size (MP)",
      recordTitle: "Record window title",
      blacklistTitle: "Process blacklist",
      builtin: "Built-in",
      del: "Del",
      addPlaceholder: "Process, e.g. MyVault.exe",
      add: "Add",
    },
    paste: {
      behaviorTitle: "Paste behavior",
      delayMs: "Step delay (ms)",
      restoreAfter: "Restore clipboard after paste",
      defaultTransform: "Default transform output",
      outPaste: "Paste",
      outCopy: "Copy only",
      outSaveNew: "New card",
      appMapTitle: "Per-app paste shortcut",
      appMapHint: "e.g. set Shift+Insert for certain terminals.",
      appMapEmpty: "No overrides configured",
      add: "Add",
    },
    privacy: {
      policyTitle: "Sensitive policy",
      sensitiveHandling: "Unpinned sensitive items",
      policyMemory: "Memory only (recommended)",
      policySkip: "Do not record",
      policyHint:
        "Pinned sensitive items are encrypted via Windows DPAPI. Plaintext never appears in previews, search, or logs.",
      redactTitle: "Redaction rules",
      namePlaceholder: "Rule name",
      regexPlaceholder: "Regex, e.g. TK-\\d{6}",
      urlTitle: "URL tracking params",
      urlPlaceholder: "Param or prefix, e.g. ref_*",
      builtin: "Built-in",
      del: "Del",
      add: "Add",
      builtinRuleLabels: {
        redact_cloud_key: "Cloud / platform key prefixes",
        redact_generic_token: "Generic Token / JWT",
        redact_private_key: "SSH / PEM private key block",
        redact_phone_cn: "Mainland China phone number",
        redact_email: "Email address",
        redact_id_card_cn: "China ID number (checksum)",
        redact_bank_card: "Bank card (Luhn check)",
        redact_win_user_path: "Windows user directory path",
        url_utm: "UTM params",
      },
    },
    screenshot: {
      title: "Screenshot options (Phase 4)",
      includeCursor: "Include mouse cursor",
      win10Fallback: "Win10 capture fallback",
      thumbFormat: "Thumbnail format",
      ocrLangsTitle: "Installed OCR languages",
      ocrLangsEmpty: "No OCR language pack found",
      installLangPack: "Install language",
    },
    data: {
      dirTitle: "Local data directory",
      openDir: "Open folder",
      cleanCache: "Clean expired & orphan cache",
      pinTransferTitle: "Pin zone JSON transfer",
      exportPins: "Export Pins",
      importPins: "Import Pins",
      exportConfirmTitle: (n) =>
        `${n} sensitive Pin item(s) found: plaintext will NOT be exported, only redacted text.`,
      exportRedactedConfirm: "Export redacted",
      exportSkipSensitive: "Skip sensitive",
      cancel: "Cancel",
      dangerTitle: "Danger zone",
      clearAll: "Clear all clipboard data",
      clearConfirmText:
        "Clear all Queue and Pinned records plus cached images? Settings and rules are kept. This cannot be undone.",
      clearConfirmBtn: "Confirm clear",
    },
    mcp: {
      title: "Local Read-Only MCP (stdio)",
      enableLabel: "Allow local AI tools to read via stdio",
      disableNow: "Disable MCP now",
      statusOn: "Enabled (local stdio only, zero ports)",
      statusOff: "Disabled (safe default)",
      securityNote:
        "Strictly read-only with no listening network port. Sensitive or DPAPI-encrypted items are never decrypted and return masked previews only.",
      configTitle: "AI Client Config (mcpServers)",
      copyConfig: "Copy config",
      copiedToast: "Copied MCP config JSON",
      logsTitle: "Recent access logs (no content)",
      refreshLogs: "Refresh",
      clearLogs: "Clear",
      logsEmpty: "No MCP access logs yet",
      statusOk: "OK",
      statusDenied: "Blocked",
      statusError: "Error",
    },
    about: {
      offlineNote:
        "100% local offline utility: zero network requests, zero telemetry, no background auto-update.",
      licensesTitle: "Open-source licenses",
    },
  },
};

const DICTIONARIES: Record<Language, Messages> = {
  "zh-CN": ZH_CN,
  "en-US": EN_US,
};

/** 实时读取当前语言对应的文案字典 */
export function useI18n(): { lang: Language; t: Messages } {
  const rawLang = useUiStore((s) => s.bootstrapInfo?.language);
  const lang: Language = rawLang === "en-US" ? "en-US" : "zh-CN";
  return { lang, t: DICTIONARIES[lang] };
}
