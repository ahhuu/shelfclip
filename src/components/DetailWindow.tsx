import { convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  copyClipItem,
  fetchAppBootstrapInfo,
  getClipItemDetail,
  ocrImageItem,
  ocrImageLayout,
  openLanguageSettings,
  pinImageOverlay,
  saveClipsAsFile,
  saveEditedImage,
} from "../services/tauriApi";
import type {
  AppBootstrapInfo,
  ClipItemDetail,
  EditImageSaveMode,
  OcrLayoutOutcome,
  SaveFileFormat,
} from "../types/ipc";
import {
  extractValidColor,
  formatContentTypeMeta,
  formatRelativeTime,
  formatSensitiveTags,
  formatSourceApp,
} from "../utils/format";
import { ImageAnnotator } from "./ImageAnnotator";

interface DetailWindowProps {
  initialItemId: string;
}

interface BoxSize {
  width: number;
  height: number;
}

/** 判断字符是否为 CJK 汉字或全角标点，用于控制复制时词间是否补空格 */
function isCjkChar(char: string): boolean {
  const code = char.codePointAt(0) ?? 0;
  return (
    (code >= 0x4e00 && code <= 0x9fff) ||
    (code >= 0x3400 && code <= 0x4dbf) ||
    (code >= 0x3000 && code <= 0x303f) ||
    (code >= 0xff00 && code <= 0xffef)
  );
}

/** 判断相邻两个 OCR 词之间在复制时是否需要插入英文空格 */
function needsSpaceBetweenWords(prevText: string, nextText: string): boolean {
  const prevChars = Array.from(prevText.trim());
  const nextChars = Array.from(nextText.trim());
  const lastChar = prevChars[prevChars.length - 1];
  const firstChar = nextChars[0];
  if (!lastChar || !firstChar) return false;
  return !(isCjkChar(lastChar) && isCjkChar(firstChar));
}

/** 复用离屏 Canvas 计算文字渲染宽度，使透明划词层横向比例贴合原图 */
let measureCanvasCtx: CanvasRenderingContext2D | null = null;
function measureTextWidthPx(text: string, fontSizePx: number): number {
  if (!measureCanvasCtx) {
    const canvas = document.createElement("canvas");
    measureCanvasCtx = canvas.getContext("2d");
  }
  if (!measureCanvasCtx) return text.length * fontSizePx * 0.6;
  measureCanvasCtx.font = `400 ${fontSizePx}px "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", sans-serif`;
  return measureCanvasCtx.measureText(text).width;
}

/** 按等比 contain 规则计算图片在容器内的实际渲染宽高 */
function computeContainSize(container: BoxSize, natural: BoxSize): BoxSize {
  if (
    container.width <= 0 ||
    container.height <= 0 ||
    natural.width <= 0 ||
    natural.height <= 0
  ) {
    return { width: 0, height: 0 };
  }
  const scale = Math.min(
    container.width / natural.width,
    container.height / natural.height
  );
  return {
    width: Math.max(1, Math.round(natural.width * scale)),
    height: Math.max(1, Math.round(natural.height * scale)),
  };
}

/** 将应用主题与液态玻璃 CSS 变量同步到当前独立详情窗口 */
function syncVisualVars(info: AppBootstrapInfo) {
  const root = document.documentElement;
  root.dataset.theme = info.theme;
  root.lang = info.language;
  root.dataset.material = info.glass_material;
  root.dataset.specular = info.glass_specular ? "on" : "off";
  root.style.setProperty("--glass-tint-alpha", (info.glass_opacity / 100).toFixed(2));
  root.style.setProperty("--glass-blur-px", `${info.glass_blur_px}px`);
  root.style.setProperty("--glass-saturation", `${info.glass_saturation}%`);
}

/** 独立自适应大小的条目详情预览窗口（支持图片原位划词复制、OCR 对照栏与敏感脱敏提示） */
export function DetailWindow({ initialItemId }: DetailWindowProps) {
  const [itemId, setItemId] = useState(initialItemId);
  const [bootstrap, setBootstrap] = useState<AppBootstrapInfo | null>(null);
  const [detail, setDetail] = useState<ClipItemDetail | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [wrapLines, setWrapLines] = useState(true);
  const [pinnedOnTop, setPinnedOnTop] = useState(true);
  const [statusTip, setStatusTip] = useState<string | null>(null);

  // 图上划词与右侧 OCR 对照栏状态（默认开启图上划词，对照栏按需展开）
  const [liveTextEnabled, setLiveTextEnabled] = useState(true);
  const [showOcrPanel, setShowOcrPanel] = useState(false);
  const [editMode, setEditMode] = useState(false);
  const [ocrNonce, setOcrNonce] = useState(0);
  const [ocrLoading, setOcrLoading] = useState(false);
  const [ocrLayout, setOcrLayout] = useState<OcrLayoutOutcome | null>(null);
  const [ocrText, setOcrText] = useState("");
  const [ocrError, setOcrError] = useState<string | null>(null);

  // 图片容器与原图自然尺寸，用于实时保持 OCR 透明词框与图片像素对齐
  const imageWrapRef = useRef<HTMLDivElement | null>(null);
  const [wrapSize, setWrapSize] = useState<BoxSize>({ width: 0, height: 0 });
  const [naturalSize, setNaturalSize] = useState<BoxSize>({ width: 0, height: 0 });

  const lang: "zh-CN" | "en-US" =
    bootstrap?.language === "en-US" ? "en-US" : "zh-CN";
  const isEn = lang === "en-US";

  const flashTip = useCallback((msg: string) => {
    setStatusTip(msg);
    window.setTimeout(() => {
      setStatusTip((prev) => (prev === msg ? null : prev));
    }, 1800);
  }, []);

  const loadBootstrap = useCallback(async () => {
    try {
      const info = await fetchAppBootstrapInfo();
      setBootstrap(info);
      syncVisualVars(info);
    } catch {
      // 忽略次要视觉读取异常
    }
  }, []);

  const loadDetail = useCallback(async (targetId: string) => {
    setErrorMsg(null);
    setEditMode(false);
    setOcrLayout(null);
    setOcrText("");
    setOcrError(null);
    setNaturalSize({ width: 0, height: 0 });
    try {
      const data = await getClipItemDetail(targetId);
      setDetail(data);
    } catch (error: unknown) {
      setErrorMsg(String(error));
    }
  }, []);

  useEffect(() => {
    void loadBootstrap();
    if (itemId) {
      void loadDetail(itemId);
    }
  }, [itemId, loadBootstrap, loadDetail]);

  // 打开图片详情时自动触发词级 OCR 布局识别（异步后台执行，不阻塞原图首帧显示）
  const detailItemId = detail?.item.id ?? null;
  const detailIsImage = detail?.item.content_type === "image";
  useEffect(() => {
    if (!detailItemId || !detailIsImage) {
      setOcrLoading(false);
      return;
    }

    let cancelled = false;
    setOcrLoading(true);
    setOcrError(null);

    void ocrImageLayout(detailItemId)
      .then((outcome) => {
        if (cancelled) return;
        setOcrLayout(outcome);
        setOcrText(outcome.full_text);
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        setOcrError(String(error));
      })
      .finally(() => {
        if (!cancelled) {
          setOcrLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [detailItemId, detailIsImage, ocrNonce]);

  // 监听图片容器尺寸变化（含窗口缩放、切换右侧对照栏），动态重算 stage 尺寸
  useEffect(() => {
    const node = imageWrapRef.current;
    if (!node || !detailIsImage) return;

    const updateSize = (rect: DOMRectReadOnly) => {
      setWrapSize({ width: rect.width, height: rect.height });
    };

    updateSize(node.getBoundingClientRect());
    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (entry) {
        updateSize(entry.contentRect);
      }
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [detailIsImage, detail?.file_path, showOcrPanel, editMode]);

  // 监听主面板切换查看条目 & 实时同步外观设置
  useEffect(() => {
    const unlistenItem = listen<string>("detail-item-changed", (event) => {
      if (event.payload) {
        setItemId(event.payload);
      }
    });
    const unlistenSettings = listen("settings-updated", () => {
      void loadBootstrap();
    });
    return () => {
      void unlistenItem.then((fn) => fn());
      void unlistenSettings.then((fn) => fn());
    };
  }, [loadBootstrap]);

  // 按 Esc 在编辑态下优先退出编辑，否则关闭独立详情窗口
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        if (editMode) return;
        event.preventDefault();
        void getCurrentWindow().close();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [editMode]);

  const handleSaveEditedImage = useCallback(
    async (pngBase64: string, saveMode: EditImageSaveMode) => {
      if (!detail) return;
      try {
        const outcome = await saveEditedImage(detail.item.id, pngBase64, saveMode);
        flashTip(outcome.message);
        if (saveMode === "overwrite") {
          setEditMode(false);
          await loadDetail(detail.item.id);
          setOcrNonce((prev) => prev + 1);
        } else if (saveMode === "new_card") {
          setEditMode(false);
        }
      } catch (error: unknown) {
        flashTip(String(error));
      }
    },
    [detail, flashTip, loadDetail]
  );

  const handleToggleTop = async () => {
    const next = !pinnedOnTop;
    try {
      await getCurrentWindow().setAlwaysOnTop(next);
      setPinnedOnTop(next);
      flashTip(
        next
          ? isEn
            ? "Pinned on top"
            : "已置顶"
          : isEn
            ? "Unpinned from top"
            : "已取消置顶"
      );
    } catch (error: unknown) {
      flashTip(String(error));
    }
  };

  const handleCopy = async (redacted: boolean) => {
    if (!detail) return;
    try {
      await copyClipItem(detail.item.id, redacted ? "redacted" : "original");
      flashTip(
        redacted
          ? isEn
            ? "Copied redacted text"
            : "已复制脱敏文本"
          : isEn
            ? "Copied to clipboard"
            : "已复制到剪贴板"
      );
    } catch (error: unknown) {
      flashTip(String(error));
    }
  };

  const handleCopyOcrText = async () => {
    if (!ocrText.trim()) return;
    try {
      await navigator.clipboard.writeText(ocrText);
      flashTip(isEn ? "Copied OCR text" : "已复制对照文本");
    } catch (error: unknown) {
      flashTip(String(error));
    }
  };

  const handleSaveAs = async () => {
    if (!detail) return;
    const format: SaveFileFormat =
      detail.item.content_type === "image" ? "png" : "txt";
    try {
      const outcome = await saveClipsAsFile([detail.item.id], format);
      if (outcome.saved) {
        flashTip(outcome.message);
      }
    } catch (error: unknown) {
      flashTip(String(error));
    }
  };

  const handlePinFloat = async () => {
    if (!detail) return;
    try {
      const outcome = await pinImageOverlay(detail.item.id);
      flashTip(outcome.message);
    } catch (error: unknown) {
      flashTip(String(error));
    }
  };

  const handleOcr = async () => {
    if (!detail) return;
    try {
      const outcome = await ocrImageItem(detail.item.id);
      if (outcome.missing_language_pack) {
        void openLanguageSettings();
      }
      flashTip(outcome.message);
    } catch (error: unknown) {
      flashTip(String(error));
    }
  };

  const panelClasses = ["glass-panel", "detail-shell"];
  if (!bootstrap || bootstrap.os_compat.backdrop_mode === "solid_fallback") {
    panelClasses.push("solid-fallback");
  }
  if (bootstrap?.os_compat.is_windows_11) {
    panelClasses.push("win11-native-frame");
  } else if (bootstrap && !bootstrap.os_compat.is_windows_11) {
    panelClasses.push("win10-surface");
  }

  const item = detail?.item;
  const typeMeta = item ? formatContentTypeMeta(item.content_type, lang) : null;
  const isImage = item?.content_type === "image";
  const isMono = item?.content_type === "code" || item?.content_type === "log";
  const swatchColor =
    item?.content_type === "color"
      ? extractValidColor(detail?.full_text ?? item.preview_text)
      : null;
  const fullImgSrc =
    isImage && detail?.file_path ? convertFileSrc(detail.file_path) : null;

  // 自然尺寸优先使用图片 loaded 后的真实尺寸，回退至数据库记录的宽高
  const effectiveNatural = useMemo<BoxSize>(
    () => ({
      width: naturalSize.width || item?.width || 0,
      height: naturalSize.height || item?.height || 0,
    }),
    [naturalSize.height, naturalSize.width, item?.height, item?.width]
  );

  const stageSize = useMemo(
    () => computeContainSize(wrapSize, effectiveNatural),
    [wrapSize, effectiveNatural]
  );

  const canRenderOverlay =
    isImage &&
    liveTextEnabled &&
    Boolean(ocrLayout?.ok) &&
    stageSize.width > 0 &&
    stageSize.height > 0;

  // 根据状态生成底部提示文案
  const footerStatusText = useMemo(() => {
    if (statusTip) return statusTip;
    if (isImage) {
      if (ocrLoading) {
        return isEn ? "Recognizing text…" : "识别文字中…";
      }
      if (ocrError) {
        return isEn ? "OCR failed" : "文字识别失败";
      }
      if (ocrLayout?.missing_language_pack) {
        return isEn
          ? "Windows OCR language pack missing"
          : "未检测到 Windows OCR 语言包";
      }
      if (ocrLayout?.ok) {
        return isEn
          ? `${ocrLayout.lines.length} lines · Drag on image to copy · Esc closes`
          : `已识别 ${ocrLayout.lines.length} 行 · 可直接在图上划词`;
      }
      if (ocrLayout && !ocrLayout.ok) {
        return isEn ? "No selectable text found" : ocrLayout.message;
      }
    }
    return isEn
      ? "Drag to select text · Ctrl+C copies selection · Esc closes"
      : "可划词选择复制 · Esc 关闭窗口";
  }, [isEn, isImage, ocrError, ocrLayout, ocrLoading, statusTip]);

  return (
    <main className={panelClasses.join(" ")}>
      <header className="detail-header" data-tauri-drag-region>
        <div className="detail-meta-group" data-tauri-drag-region>
          {typeMeta && (
            <span className="type-badge" style={{ color: typeMeta.colorVar }}>
              {typeMeta.label}
            </span>
          )}
          {item && (
            <>
              <span className="detail-meta-text">
                {formatSourceApp(item.source_app, lang)}
              </span>
              <span className="meta-sep">·</span>
              <span className="detail-meta-text">
                {formatRelativeTime(item.created_at, lang)}
              </span>
              <span className="meta-sep">·</span>
              <span className="detail-meta-text">
                {isImage
                  ? `${item.width ?? "-"}×${item.height ?? "-"}`
                  : isEn
                    ? `${detail?.char_count ?? 0} chars · ${detail?.line_count ?? 0} lines`
                    : `${detail?.char_count ?? 0} 字 · ${detail?.line_count ?? 0} 行`}
              </span>
            </>
          )}
        </div>

        <div className="detail-header-actions">
          {isImage ? (
            <>
              <button
                type="button"
                className={`icon-btn ${editMode ? "active" : ""}`}
                onClick={() => setEditMode((prev) => !prev)}
                title={
                  isEn
                    ? "Crop, annotate, mosaic or add text"
                    : "裁剪、框选、涂鸦、马赛克或文字标注"
                }
              >
                {isEn ? "Edit" : "标注"}
              </button>
              <button
                type="button"
                className={`icon-btn ${!editMode && liveTextEnabled ? "active" : ""}`}
                disabled={editMode}
                onClick={() => setLiveTextEnabled((prev) => !prev)}
                title={
                  isEn
                    ? "Toggle direct text selection on image"
                    : "开关图片原位划词选择"
                }
              >
                {isEn ? "Live Text" : "划词"}
              </button>
              <button
                type="button"
                className={`icon-btn ${showOcrPanel ? "active" : ""}`}
                onClick={() => setShowOcrPanel((prev) => !prev)}
                title={isEn ? "Toggle OCR text panel" : "开关右侧文字对照栏"}
              >
                {isEn ? "Text" : "对照栏"}
              </button>
            </>
          ) : (
            <button
              type="button"
              className={`icon-btn ${wrapLines ? "active" : ""}`}
              onClick={() => setWrapLines((prev) => !prev)}
            >
              {isEn ? "Wrap" : "换行"}
            </button>
          )}
          <button
            type="button"
            className={`icon-btn ${pinnedOnTop ? "active" : ""}`}
            onClick={() => void handleToggleTop()}
          >
            {isEn ? "Top" : "置顶"}
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => void getCurrentWindow().close()}
            title={isEn ? "Close (Esc)" : "关闭 (Esc)"}
          >
            ×
          </button>
        </div>
      </header>

      {detail?.redacted && (
        <div className="detail-redact-banner">
          {isEn
            ? `Sensitive content masked (${formatSensitiveTags(item?.sensitive_tags ?? [], lang)}). Plaintext is never exposed to the UI.`
            : `已自动脱敏展示（${formatSensitiveTags(item?.sensitive_tags ?? [], lang)}），敏感原文不会传给前端。`}
        </div>
      )}

      {detail?.truncated && (
        <div className="detail-redact-banner">
          {isEn
            ? "Content exceeds preview limit and was truncated. Use Copy or Save As for the full text."
            : "内容超过预览上限已截断展示，如需完整内容请点击「复制」或「另存为」。"}
        </div>
      )}

      <section className={`detail-body ${isImage && fullImgSrc ? "image-split" : ""}`}>
        {errorMsg ? (
          <div className="detail-empty">{errorMsg}</div>
        ) : !detail ? (
          <div className="detail-empty">{isEn ? "Loading…" : "加载中…"}</div>
        ) : isImage && fullImgSrc ? (
          <>
            <div className="detail-image-pane">
              {editMode ? (
                <ImageAnnotator
                  mode="edit"
                  imageUrl={fullImgSrc}
                  language={lang}
                  onEditSave={handleSaveEditedImage}
                  onCancel={() => setEditMode(false)}
                />
              ) : (
              <div className="detail-image-wrap" ref={imageWrapRef}>
                <div
                  className="detail-image-stage"
                  style={
                    stageSize.width > 0 && stageSize.height > 0
                      ? { width: stageSize.width, height: stageSize.height }
                      : undefined
                  }
                >
                  <img
                    src={fullImgSrc}
                    alt={item?.preview_text ?? "Image preview"}
                    className={`detail-image ${canRenderOverlay ? "with-overlay" : ""}`}
                    draggable={false}
                    onLoad={(event) => {
                      const img = event.currentTarget;
                      if (img.naturalWidth > 0 && img.naturalHeight > 0) {
                        setNaturalSize({
                          width: img.naturalWidth,
                          height: img.naturalHeight,
                        });
                      }
                    }}
                  />
                  {canRenderOverlay && ocrLayout && (
                    <div className="ocr-overlay-layer">
                      {ocrLayout.lines.map((line, lineIdx) => {
                        const lineLeft = line.x * stageSize.width;
                        const lineTop = line.y * stageSize.height;
                        const lineWidth = Math.max(1, line.w * stageSize.width);
                        const lineHeight = Math.max(1, line.h * stageSize.height);
                        return (
                          <div
                            key={`${lineIdx}-${line.x.toFixed(4)}-${line.y.toFixed(4)}`}
                            className="ocr-line"
                            style={{
                              left: lineLeft,
                              top: lineTop,
                              width: lineWidth,
                              height: lineHeight,
                            }}
                          >
                            {line.words.map((word, wordIdx) => {
                              const wordLeft =
                                (word.x - line.x) * stageSize.width;
                              const wordTop =
                                (word.y - line.y) * stageSize.height;
                              const wordWidth = Math.max(
                                1,
                                word.w * stageSize.width
                              );
                              const wordHeight = Math.max(
                                1,
                                word.h * stageSize.height
                              );
                              const fontSize = Math.max(8, wordHeight * 0.88);
                              const measured = measureTextWidthPx(
                                word.text,
                                fontSize
                              );
                              // 适度横向缩放透明字形，使鼠标拖选蓝底尽量贴合原图文字
                              const scaleX =
                                measured > 0
                                  ? Math.min(
                                      1.8,
                                      Math.max(0.55, wordWidth / measured)
                                    )
                                  : 1;
                              const nextWord = line.words[wordIdx + 1];
                              const addSpace =
                                nextWord &&
                                needsSpaceBetweenWords(word.text, nextWord.text);
                              return (
                                <span
                                  key={`${lineIdx}-${wordIdx}`}
                                  className="ocr-word-slot"
                                >
                                  <span
                                    className="ocr-word"
                                    style={{
                                      left: wordLeft,
                                      top: wordTop,
                                      width: wordWidth,
                                      height: wordHeight,
                                      fontSize,
                                      lineHeight: `${wordHeight}px`,
                                      transform: `scaleX(${scaleX.toFixed(3)})`,
                                    }}
                                  >
                                    {word.text}
                                  </span>
                                  {addSpace && (
                                    <span
                                      className="ocr-sep"
                                      style={{
                                        left: wordLeft + wordWidth,
                                        top: wordTop,
                                        height: wordHeight,
                                      }}
                                    >
                                      {" "}
                                    </span>
                                  )}
                                </span>
                              );
                            })}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>
              </div>
              )}
            </div>

            {showOcrPanel && (
              <aside className="detail-ocr-panel">
                <div className="detail-ocr-header">
                  <span className="detail-ocr-title">
                    {isEn ? "OCR Text" : "识别文字对照"}
                    {ocrLayout?.language_tag ? ` (${ocrLayout.language_tag})` : ""}
                  </span>
                  <button
                    type="button"
                    className="icon-btn"
                    disabled={!ocrText.trim()}
                    onClick={() => void handleCopyOcrText()}
                  >
                    {isEn ? "Copy text" : "复制文本"}
                  </button>
                </div>

                {ocrLayout?.missing_language_pack && (
                  <div className="detail-ocr-notice">
                    <span>
                      {isEn
                        ? "No Windows OCR language pack installed."
                        : "未检测到 Windows OCR 语言包"}
                    </span>
                    <button
                      type="button"
                      className="icon-btn active"
                      onClick={() => void openLanguageSettings()}
                    >
                      {isEn ? "Install pack" : "安装语言包"}
                    </button>
                  </div>
                )}

                {ocrError && (
                  <div className="detail-ocr-notice">{ocrError}</div>
                )}

                <textarea
                  className="detail-ocr-textarea"
                  value={ocrText}
                  onChange={(event) => setOcrText(event.target.value)}
                  placeholder={
                    ocrLoading
                      ? isEn
                        ? "Recognizing text locally…"
                        : "正在本地识别图片文字…"
                      : isEn
                        ? "No recognized text yet"
                        : "暂无识别结果"
                  }
                  spellCheck={false}
                />
              </aside>
            )}
          </>
        ) : item?.content_type === "files" ? (
          <ul className="detail-files-list">
            {detail.files_list.map((filePath) => (
              <li key={filePath} className="detail-file-item">
                {filePath}
              </li>
            ))}
          </ul>
        ) : (
          <>
            {swatchColor && (
              <div className="detail-color-bar">
                <span
                  className="detail-color-swatch"
                  style={{ backgroundColor: swatchColor }}
                />
                <span className="detail-color-code">{swatchColor}</span>
              </div>
            )}
            <pre
              className={`detail-text ${isMono ? "mono" : ""} ${wrapLines ? "wrap" : "nowrap"}`}
            >
              {detail.full_text ?? ""}
            </pre>
          </>
        )}
      </section>

      <footer className="detail-footer">
        <span className="detail-status-tip">{footerStatusText}</span>
        <div className="detail-footer-actions">
          {isImage && (
            <>
              <button
                type="button"
                className="icon-btn"
                onClick={() => void handleOcr()}
                title={
                  isEn
                    ? "Save recognized text as a new card"
                    : "将识别文字存为新卡片"
                }
              >
                {isEn ? "OCR Card" : "存OCR卡"}
              </button>
              <button
                type="button"
                className="icon-btn"
                onClick={() => void handlePinFloat()}
              >
                {isEn ? "Float" : "贴图"}
              </button>
            </>
          )}
          {detail?.redacted && (
            <button
              type="button"
              className="icon-btn"
              onClick={() => void handleCopy(true)}
            >
              {isEn ? "Copy masked" : "脱敏复制"}
            </button>
          )}
          <button
            type="button"
            className="icon-btn active"
            onClick={() => void handleCopy(false)}
          >
            {isEn ? "Copy all" : "复制全部"}
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => void handleSaveAs()}
          >
            {isEn ? "Save as" : "另存为"}
          </button>
        </div>
      </footer>
    </main>
  );
}
