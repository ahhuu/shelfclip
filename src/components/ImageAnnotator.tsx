import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { EditImageSaveMode, RegionCommitAction } from "../types/ipc";

export type AnnotationTool =
  | "crop"
  | "rect"
  | "ellipse"
  | "arrow"
  | "pen"
  | "mosaic"
  | "text";

type ResizeHandle = "nw" | "n" | "ne" | "e" | "se" | "s" | "sw" | "w";

interface Point {
  x: number;
  y: number;
}

interface CropRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface BaseAnnotation {
  id: number;
}

interface RectAnnotation extends BaseAnnotation {
  type: "rect";
  x: number;
  y: number;
  w: number;
  h: number;
  color: string;
  strokeWidth: number;
}

interface EllipseAnnotation extends BaseAnnotation {
  type: "ellipse";
  x: number;
  y: number;
  w: number;
  h: number;
  color: string;
  strokeWidth: number;
}

interface ArrowAnnotation extends BaseAnnotation {
  type: "arrow";
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  color: string;
  strokeWidth: number;
}

interface PenAnnotation extends BaseAnnotation {
  type: "pen";
  points: Point[];
  color: string;
  strokeWidth: number;
}

interface MosaicAnnotation extends BaseAnnotation {
  type: "mosaic";
  points: Point[];
  brushSize: number;
  blockSize: number;
}

interface TextAnnotation extends BaseAnnotation {
  type: "text";
  x: number;
  y: number;
  text: string;
  color: string;
  fontSize: number;
}

type AnnotationItem =
  | RectAnnotation
  | EllipseAnnotation
  | ArrowAnnotation
  | PenAnnotation
  | MosaicAnnotation
  | TextAnnotation;

interface ActiveTextDraft {
  /** 每次新建/打开输入框的唯一标识，避免每次键入重复触发自动聚焦 */
  draftId: number;
  x: number;
  y: number;
  value: string;
  color: string;
  fontSize: number;
  /** 若正在原地双击编辑已有文字标注，记录其 ID */
  editingId?: number;
}

interface ImageAnnotatorProps {
  mode: "region" | "edit";
  imageUrl: string;
  language: "zh-CN" | "en-US";
  onRegionCommit?: (pngBase64: string, action: RegionCommitAction) => Promise<void> | void;
  onEditSave?: (pngBase64: string, saveMode: EditImageSaveMode) => Promise<void> | void;
  onCancel: () => void;
}

const PALETTE = [
  "#EF4444",
  "#F97316",
  "#FACC15",
  "#22C55E",
  "#3B82F6",
  "#FFFFFF",
  "#111827",
];

const STROKE_PRESETS = [
  { key: "sm", width: 2.5, dot: 5, brush: 22, font: 18 },
  { key: "md", width: 4.5, dot: 8, brush: 34, font: 24 },
  { key: "lg", width: 7.5, dot: 11, brush: 50, font: 34 },
] as const;

const MIN_CROP_SIZE = 8;
const MIN_SHAPE_SIZE = 6;
const MAX_HISTORY_STEPS = 60;
const HANDLES: ResizeHandle[] = ["nw", "n", "ne", "e", "se", "s", "sw", "w"];
const ANNOTATION_FONT =
  '"Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", sans-serif';

let textMeasureCtx: CanvasRenderingContext2D | null = null;
function getTextMeasureCtx(): CanvasRenderingContext2D | null {
  if (!textMeasureCtx) {
    const canvas = document.createElement("canvas");
    textMeasureCtx = canvas.getContext("2d");
  }
  return textMeasureCtx;
}

/** 计算文字标注在原图自然像素坐标系下的包围盒 */
function measureTextBox(item: TextAnnotation): CropRect {
  const lines = item.text.length > 0 ? item.text.split("\n") : [""];
  const lineHeight = item.fontSize * 1.25;
  const ctx = getTextMeasureCtx();
  let maxW = item.fontSize;
  if (ctx) {
    ctx.font = `600 ${item.fontSize}px ${ANNOTATION_FONT}`;
    for (const line of lines) {
      maxW = Math.max(maxW, ctx.measureText(line || " ").width);
    }
  } else {
    for (const line of lines) {
      maxW = Math.max(maxW, line.length * item.fontSize * 0.65);
    }
  }
  return {
    x: item.x,
    y: item.y,
    w: Math.max(MIN_SHAPE_SIZE, Math.ceil(maxW + 6)),
    h: Math.max(item.fontSize, Math.ceil(lines.length * lineHeight + 2)),
  };
}

/** 计算点到线段的最短欧氏距离 */
function pointToSegmentDist(pt: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lenSq = dx * dx + dy * dy;
  if (lenSq <= 0.0001) return Math.hypot(pt.x - a.x, pt.y - a.y);
  const t = clamp(((pt.x - a.x) * dx + (pt.y - a.y) * dy) / lenSq, 0, 1);
  return Math.hypot(pt.x - (a.x + t * dx), pt.y - (a.y + t * dy));
}

/** 命中测试：从顶层到底层查找可移动的标注（矩形/椭圆仅命中边框以便内部继续嵌套绘制） */
function hitTestAnnotations(
  annotations: AnnotationItem[],
  pt: Point,
  hitRadius: number,
  onlyId?: number | null
): AnnotationItem | null {
  for (let i = annotations.length - 1; i >= 0; i -= 1) {
    const item = annotations[i];
    if (onlyId !== undefined && onlyId !== null && item.id !== onlyId) continue;
    if (item.type === "mosaic") continue;

    if (item.type === "rect") {
      const tol = Math.max(hitRadius, item.strokeWidth * 0.75 + 4);
      const inOuter =
        pt.x >= item.x - tol &&
        pt.x <= item.x + item.w + tol &&
        pt.y >= item.y - tol &&
        pt.y <= item.y + item.h + tol;
      if (!inOuter) continue;
      const inInner =
        item.w > tol * 2 &&
        item.h > tol * 2 &&
        pt.x > item.x + tol &&
        pt.x < item.x + item.w - tol &&
        pt.y > item.y + tol &&
        pt.y < item.y + item.h - tol;
      if (!inInner) return item;
    } else if (item.type === "ellipse") {
      const tol = Math.max(hitRadius, item.strokeWidth * 0.75 + 4);
      const rx = Math.max(1, item.w / 2);
      const ry = Math.max(1, item.h / 2);
      const cx = item.x + rx;
      const cy = item.y + ry;
      const nx = (pt.x - cx) / rx;
      const ny = (pt.y - cy) / ry;
      const normDist = Math.hypot(nx, ny);
      if (rx <= tol || ry <= tol) {
        if (normDist <= 1 + tol / Math.max(1, Math.min(rx, ry))) return item;
      } else {
        // 以椭圆径向像素近似距离判断边框命中
        const radialTol = tol / Math.max(1, Math.min(rx, ry));
        if (Math.abs(normDist - 1) <= radialTol) return item;
      }
    } else if (item.type === "arrow") {
      const tol = Math.max(hitRadius, item.strokeWidth * 0.9 + 5);
      if (
        pointToSegmentDist(pt, { x: item.x1, y: item.y1 }, { x: item.x2, y: item.y2 }) <= tol
      ) {
        return item;
      }
    } else if (item.type === "text") {
      const box = measureTextBox(item);
      const pad = 4;
      if (
        pt.x >= box.x - pad &&
        pt.x <= box.x + box.w + pad &&
        pt.y >= box.y - pad &&
        pt.y <= box.y + box.h + pad
      ) {
        return item;
      }
    } else if (item.type === "pen") {
      const tol = Math.max(hitRadius, item.strokeWidth * 0.8 + 4);
      if (item.points.length === 1) {
        if (Math.hypot(pt.x - item.points[0].x, pt.y - item.points[0].y) <= tol) {
          return item;
        }
      } else {
        for (let j = 0; j < item.points.length - 1; j += 1) {
          if (pointToSegmentDist(pt, item.points[j], item.points[j + 1]) <= tol) {
            return item;
          }
        }
      }
    }
  }
  return null;
}

/** 整体平移标注并钳位在原图边界内 */
function moveAnnotation(
  item: AnnotationItem,
  dx: number,
  dy: number,
  maxW: number,
  maxH: number
): AnnotationItem {
  if (item.type === "rect" || item.type === "ellipse") {
    return {
      ...item,
      x: clamp(item.x + dx, 0, Math.max(0, maxW - item.w)),
      y: clamp(item.y + dy, 0, Math.max(0, maxH - item.h)),
    };
  }
  if (item.type === "arrow") {
    const minX = Math.min(item.x1, item.x2);
    const maxX = Math.max(item.x1, item.x2);
    const minY = Math.min(item.y1, item.y2);
    const maxY = Math.max(item.y1, item.y2);
    const safeDx = clamp(dx, -minX, maxW - maxX);
    const safeDy = clamp(dy, -minY, maxH - maxY);
    return {
      ...item,
      x1: item.x1 + safeDx,
      y1: item.y1 + safeDy,
      x2: item.x2 + safeDx,
      y2: item.y2 + safeDy,
    };
  }
  if (item.type === "text") {
    const box = measureTextBox(item);
    return {
      ...item,
      x: clamp(item.x + dx, 0, Math.max(0, maxW - box.w)),
      y: clamp(item.y + dy, 0, Math.max(0, maxH - box.h)),
    };
  }
  if (item.type === "pen") {
    if (item.points.length === 0) return item;
    let minX = Infinity;
    let maxX = -Infinity;
    let minY = Infinity;
    let maxY = -Infinity;
    for (const p of item.points) {
      minX = Math.min(minX, p.x);
      maxX = Math.max(maxX, p.x);
      minY = Math.min(minY, p.y);
      maxY = Math.max(maxY, p.y);
    }
    const safeDx = clamp(dx, -minX, maxW - maxX);
    const safeDy = clamp(dy, -minY, maxH - maxY);
    return {
      ...item,
      points: item.points.map((p) => ({ x: p.x + safeDx, y: p.y + safeDy })),
    };
  }
  return item;
}

/** 按 8 向控制点调整矩形或椭圆标注尺寸，保持最小边长并限制在原图内 */
function resizeBoxAnnotation(
  orig: RectAnnotation | EllipseAnnotation,
  handle: ResizeHandle,
  pt: Point,
  maxW: number,
  maxH: number
): RectAnnotation | EllipseAnnotation {
  let left = orig.x;
  let right = orig.x + orig.w;
  let top = orig.y;
  let bottom = orig.y + orig.h;

  if (handle.includes("w")) left = clamp(pt.x, 0, right - MIN_SHAPE_SIZE);
  if (handle.includes("e")) right = clamp(pt.x, left + MIN_SHAPE_SIZE, maxW);
  if (handle.includes("n")) top = clamp(pt.y, 0, bottom - MIN_SHAPE_SIZE);
  if (handle.includes("s")) bottom = clamp(pt.y, top + MIN_SHAPE_SIZE, maxH);

  return {
    ...orig,
    x: left,
    y: top,
    w: Math.max(MIN_SHAPE_SIZE, right - left),
    h: Math.max(MIN_SHAPE_SIZE, bottom - top),
  };
}

function clamp(val: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, val));
}

function normalizeRect(x0: number, y0: number, x1: number, y1: number): CropRect {
  const x = Math.min(x0, x1);
  const y = Math.min(y0, y1);
  return { x, y, w: Math.abs(x1 - x0), h: Math.abs(y1 - y0) };
}

function clampCropRect(rect: CropRect, maxW: number, maxH: number): CropRect {
  const w = clamp(rect.w, MIN_CROP_SIZE, maxW);
  const h = clamp(rect.h, MIN_CROP_SIZE, maxH);
  const x = clamp(rect.x, 0, Math.max(0, maxW - w));
  const y = clamp(rect.y, 0, Math.max(0, maxH - h));
  return { x: Math.round(x), y: Math.round(y), w: Math.round(w), h: Math.round(h) };
}

function isPointInRect(pt: Point, rect: CropRect): boolean {
  return pt.x >= rect.x && pt.x <= rect.x + rect.w && pt.y >= rect.y && pt.y <= rect.y + rect.h;
}

/** 按拖动手柄实时调整裁剪框并保持在原图边界内 */
function resizeCropRect(
  orig: CropRect,
  handle: ResizeHandle,
  pt: Point,
  maxW: number,
  maxH: number
): CropRect {
  let left = orig.x;
  let right = orig.x + orig.w;
  let top = orig.y;
  let bottom = orig.y + orig.h;

  if (handle.includes("w")) left = clamp(pt.x, 0, right - MIN_CROP_SIZE);
  if (handle.includes("e")) right = clamp(pt.x, left + MIN_CROP_SIZE, maxW);
  if (handle.includes("n")) top = clamp(pt.y, 0, bottom - MIN_CROP_SIZE);
  if (handle.includes("s")) bottom = clamp(pt.y, top + MIN_CROP_SIZE, maxH);

  return {
    x: Math.round(left),
    y: Math.round(top),
    w: Math.max(MIN_CROP_SIZE, Math.round(right - left)),
    h: Math.max(MIN_CROP_SIZE, Math.round(bottom - top)),
  };
}

/** 从源像素缓存计算并绘制单个马赛克网格块的平均 RGB（不可逆真实像素化） */
function drawMosaicBlock(
  ctx: CanvasRenderingContext2D,
  srcData: ImageData,
  col: number,
  row: number,
  blockSize: number,
  colorCache: Map<string, string>
) {
  const key = `${blockSize}:${col}:${row}`;
  let fill = colorCache.get(key);
  const bx = col * blockSize;
  const by = row * blockSize;
  const bw = Math.min(blockSize, srcData.width - bx);
  const bh = Math.min(blockSize, srcData.height - by);
  if (bw <= 0 || bh <= 0) return;

  if (!fill) {
    let r = 0;
    let g = 0;
    let b = 0;
    let count = 0;
    const data = srcData.data;
    const stride = srcData.width * 4;
    for (let y = by; y < by + bh; y += 1) {
      const rowOffset = y * stride;
      for (let x = bx; x < bx + bw; x += 1) {
        const idx = rowOffset + x * 4;
        r += data[idx];
        g += data[idx + 1];
        b += data[idx + 2];
        count += 1;
      }
    }
    const safe = Math.max(1, count);
    fill = `rgb(${Math.round(r / safe)}, ${Math.round(g / safe)}, ${Math.round(b / safe)})`;
    colorCache.set(key, fill);
  }
  ctx.fillStyle = fill;
  ctx.fillRect(bx, by, bw, bh);
}

/** 绘制单条标注到目标 Canvas（预览层与最终全分辨率导出共用同一套渲染逻辑） */
function renderAnnotation(
  ctx: CanvasRenderingContext2D,
  item: AnnotationItem,
  srcData: ImageData | null,
  mosaicCache: Map<string, string>
) {
  ctx.save();
  if (item.type === "rect") {
    ctx.strokeStyle = item.color;
    ctx.lineWidth = item.strokeWidth;
    ctx.lineJoin = "miter";
    ctx.strokeRect(item.x, item.y, item.w, item.h);
  } else if (item.type === "ellipse") {
    const cx = item.x + item.w / 2;
    const cy = item.y + item.h / 2;
    ctx.strokeStyle = item.color;
    ctx.lineWidth = item.strokeWidth;
    ctx.beginPath();
    ctx.ellipse(cx, cy, Math.max(1, Math.abs(item.w) / 2), Math.max(1, Math.abs(item.h) / 2), 0, 0, Math.PI * 2);
    ctx.stroke();
  } else if (item.type === "arrow") {
    const dx = item.x2 - item.x1;
    const dy = item.y2 - item.y1;
    const len = Math.hypot(dx, dy);
    if (len > 1) {
      const angle = Math.atan2(dy, dx);
      const headLen = Math.max(14, item.strokeWidth * 4.2);
      const shaftEndX = item.x2 - Math.cos(angle) * headLen * 0.65;
      const shaftEndY = item.y2 - Math.sin(angle) * headLen * 0.65;

      ctx.strokeStyle = item.color;
      ctx.fillStyle = item.color;
      ctx.lineWidth = item.strokeWidth;
      ctx.lineCap = "round";
      ctx.beginPath();
      ctx.moveTo(item.x1, item.y1);
      ctx.lineTo(shaftEndX, shaftEndY);
      ctx.stroke();

      ctx.beginPath();
      ctx.moveTo(item.x2, item.y2);
      ctx.lineTo(
        item.x2 - headLen * Math.cos(angle - Math.PI / 6.5),
        item.y2 - headLen * Math.sin(angle - Math.PI / 6.5)
      );
      ctx.lineTo(
        item.x2 - headLen * Math.cos(angle + Math.PI / 6.5),
        item.y2 - headLen * Math.sin(angle + Math.PI / 6.5)
      );
      ctx.closePath();
      ctx.fill();
    }
  } else if (item.type === "pen") {
    if (item.points.length === 1) {
      ctx.fillStyle = item.color;
      ctx.beginPath();
      ctx.arc(item.points[0].x, item.points[0].y, item.strokeWidth / 2, 0, Math.PI * 2);
      ctx.fill();
    } else if (item.points.length > 1) {
      ctx.strokeStyle = item.color;
      ctx.lineWidth = item.strokeWidth;
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.beginPath();
      ctx.moveTo(item.points[0].x, item.points[0].y);
      for (let i = 1; i < item.points.length - 1; i += 1) {
        const midX = (item.points[i].x + item.points[i + 1].x) / 2;
        const midY = (item.points[i].y + item.points[i + 1].y) / 2;
        ctx.quadraticCurveTo(item.points[i].x, item.points[i].y, midX, midY);
      }
      const last = item.points[item.points.length - 1];
      ctx.lineTo(last.x, last.y);
      ctx.stroke();
    }
  } else if (item.type === "mosaic" && srcData) {
    const visited = new Set<string>();
    const radiusBlocks = Math.max(1, Math.ceil(item.brushSize / 2 / item.blockSize));
    const maxCol = Math.ceil(srcData.width / item.blockSize) - 1;
    const maxRow = Math.ceil(srcData.height / item.blockSize) - 1;

    for (const pt of item.points) {
      const centerCol = Math.floor(pt.x / item.blockSize);
      const centerRow = Math.floor(pt.y / item.blockSize);
      for (let dr = -radiusBlocks; dr <= radiusBlocks; dr += 1) {
        for (let dc = -radiusBlocks; dc <= radiusBlocks; dc += 1) {
          const c = clamp(centerCol + dc, 0, maxCol);
          const r = clamp(centerRow + dr, 0, maxRow);
          const cellKey = `${c}:${r}`;
          if (!visited.has(cellKey)) {
            visited.add(cellKey);
            drawMosaicBlock(ctx, srcData, c, r, item.blockSize, mosaicCache);
          }
        }
      }
    }
  } else if (item.type === "text" && item.text.trim().length > 0) {
    const lines = item.text.split("\n");
    const lineHeight = item.fontSize * 1.25;
    ctx.font = `600 ${item.fontSize}px ${ANNOTATION_FONT}`;
    ctx.textBaseline = "top";
    ctx.lineJoin = "round";
    const isLightText =
      item.color.toUpperCase() === "#FFFFFF" || item.color.toUpperCase() === "#FACC15";
    ctx.strokeStyle = isLightText ? "rgba(15, 23, 42, 0.72)" : "rgba(255, 255, 255, 0.68)";
    ctx.lineWidth = Math.max(2, item.fontSize * 0.14);
    ctx.fillStyle = item.color;
    lines.forEach((line, idx) => {
      const ly = item.y + idx * lineHeight;
      ctx.strokeText(line, item.x, ly);
      ctx.fillText(line, item.x, ly);
    });
  }
  ctx.restore();
}

/** 统一图片裁剪与标注 Canvas 引擎（同时服务于微信式全屏区域截图与预览大图编辑） */
export function ImageAnnotator({
  mode,
  imageUrl,
  language,
  onRegionCommit,
  onEditSave,
  onCancel,
}: ImageAnnotatorProps) {
  const isEn = language === "en-US";
  const isRegion = mode === "region";

  const stageWrapRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const textInputRef = useRef<HTMLTextAreaElement | null>(null);
  const srcCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const srcImageDataRef = useRef<ImageData | null>(null);
  const mosaicCacheRef = useRef<Map<string, string>>(new Map());
  const nextIdRef = useRef(1);

  const [loadError, setLoadError] = useState<string | null>(null);
  const [naturalSize, setNaturalSize] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [displaySize, setDisplaySize] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [busy, setBusy] = useState(false);

  // 区域截图初始处于 selecting 阶段，预览大图直接处于 annotating 阶段
  const [phase, setPhase] = useState<"selecting" | "annotating">(
    isRegion ? "selecting" : "annotating"
  );
  const [cropRect, setCropRect] = useState<CropRect | null>(null);
  const [tool, setTool] = useState<AnnotationTool>(isRegion ? "crop" : "rect");
  const [color, setColor] = useState<string>(PALETTE[0]);
  const [strokeIdx, setStrokeIdx] = useState<number>(1);
  const [annotations, setAnnotations] = useState<AnnotationItem[]>([]);
  const [undoStack, setUndoStack] = useState<AnnotationItem[][]>([]);
  const [redoStack, setRedoStack] = useState<AnnotationItem[][]>([]);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [hoverMovable, setHoverMovable] = useState(false);
  const [draftAnnotation, setDraftAnnotation] = useState<AnnotationItem | null>(null);
  const [textDraft, setTextDraft] = useState<ActiveTextDraft | null>(null);

  // 维护最新标注列表引用，确保拖拽/文本提交时保存准确的撤销快照
  const annotationsRef = useRef<AnnotationItem[]>([]);
  useEffect(() => {
    annotationsRef.current = annotations;
  }, [annotations]);

  // 拖拽交互状态 ref（避免高频 mousemove 触发闭包过期）
  const dragRef = useRef<
    | { kind: "none" }
    | { kind: "select"; start: Point }
    | { kind: "moveCrop"; start: Point; orig: CropRect }
    | { kind: "resizeCrop"; handle: ResizeHandle; orig: CropRect }
    | {
        kind: "moveAnnotation";
        id: number;
        start: Point;
        origItem: AnnotationItem;
        preSnapshot: AnnotationItem[];
        moved: boolean;
      }
    | {
        kind: "resizeAnnotation";
        id: number;
        handle: ResizeHandle;
        origItem: RectAnnotation | EllipseAnnotation;
        preSnapshot: AnnotationItem[];
        moved: boolean;
      }
    | {
        kind: "resizeArrow";
        id: number;
        endpoint: "start" | "end";
        origItem: ArrowAnnotation;
        preSnapshot: AnnotationItem[];
        moved: boolean;
      }
    | { kind: "draw"; item: AnnotationItem; start: Point }
  >({ kind: "none" });

  // 安全加载图片为同源 Blob URL，彻底规避 asset.localhost -> tauri.localhost 的 Canvas 污染
  useEffect(() => {
    let active = true;
    let objectUrl: string | null = null;
    setLoadError(null);
    setNaturalSize({ w: 0, h: 0 });
    mosaicCacheRef.current.clear();

    const loadImg = async () => {
      try {
        let imgSrc = imageUrl;
        try {
          const response = await fetch(imageUrl);
          if (response.ok) {
            const blob = await response.blob();
            objectUrl = URL.createObjectURL(blob);
            imgSrc = objectUrl;
          }
        } catch {
          // 回退到 direct URL + crossOrigin
        }

        const img = new Image();
        img.crossOrigin = "anonymous";
        await new Promise<void>((resolve, reject) => {
          img.onload = () => resolve();
          img.onerror = () => reject(new Error(isEn ? "Failed to load image" : "图片加载失败"));
          img.src = imgSrc;
        });

        if (!active) return;
        const off = document.createElement("canvas");
        off.width = img.naturalWidth;
        off.height = img.naturalHeight;
        const offCtx = off.getContext("2d");
        if (!offCtx) {
          throw new Error(isEn ? "Canvas 2D unavailable" : "无法初始化 Canvas 绘图上下文");
        }
        offCtx.drawImage(img, 0, 0);
        srcCanvasRef.current = off;
        try {
          srcImageDataRef.current = offCtx.getImageData(0, 0, off.width, off.height);
        } catch {
          srcImageDataRef.current = null;
        }
        setNaturalSize({ w: img.naturalWidth, h: img.naturalHeight });
        if (!isRegion) {
          setCropRect({ x: 0, y: 0, w: img.naturalWidth, h: img.naturalHeight });
          setPhase("annotating");
        }
      } catch (err: unknown) {
        if (!active) return;
        setLoadError(String(err));
      }
    };

    void loadImg();
    return () => {
      active = false;
      if (objectUrl) {
        URL.revokeObjectURL(objectUrl);
      }
    };
  }, [imageUrl, isEn, isRegion]);

  // 监听舞台容器尺寸，计算 Canvas 在屏幕上的精确 CSS 显示尺寸
  useEffect(() => {
    const wrap = stageWrapRef.current;
    if (!wrap || naturalSize.w <= 0 || naturalSize.h <= 0) return;

    const recalc = (rect: { width: number; height: number }) => {
      if (isRegion) {
        setDisplaySize({ w: Math.max(1, rect.width), h: Math.max(1, rect.height) });
        return;
      }
      const scale = Math.min(rect.width / naturalSize.w, rect.height / naturalSize.h);
      setDisplaySize({
        w: Math.max(1, Math.round(naturalSize.w * scale)),
        h: Math.max(1, Math.round(naturalSize.h * scale)),
      });
    };

    recalc(wrap.getBoundingClientRect());
    const ro = new ResizeObserver((entries) => {
      if (entries[0]) recalc(entries[0].contentRect);
    });
    ro.observe(wrap);
    return () => ro.disconnect();
  }, [isRegion, naturalSize.h, naturalSize.w]);

  // 实时重绘 Canvas（原图 + 已提交标注 + 正在绘制的预览标注）
  useEffect(() => {
    const canvas = canvasRef.current;
    const srcCanvas = srcCanvasRef.current;
    if (!canvas || !srcCanvas || naturalSize.w <= 0 || naturalSize.h <= 0) return;
    if (canvas.width !== naturalSize.w || canvas.height !== naturalSize.h) {
      canvas.width = naturalSize.w;
      canvas.height = naturalSize.h;
    }
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(srcCanvas, 0, 0);

    for (const item of annotations) {
      // 原地编辑已有文字标注时暂时隐藏底图上的旧文字，避免与输入框重影
      if (textDraft?.editingId !== undefined && item.id === textDraft.editingId) {
        continue;
      }
      renderAnnotation(ctx, item, srcImageDataRef.current, mosaicCacheRef.current);
    }
    if (draftAnnotation) {
      renderAnnotation(ctx, draftAnnotation, srcImageDataRef.current, mosaicCacheRef.current);
    }
  }, [annotations, draftAnnotation, naturalSize.h, naturalSize.w, textDraft?.editingId]);

  // 仅在新建/打开文字输入框时通过 rAF 聚焦，避免每次按键或 pointerdown 默认失焦打断输入
  const activeDraftId = textDraft?.draftId ?? null;
  useEffect(() => {
    if (activeDraftId === null) return;
    const rafId = window.requestAnimationFrame(() => {
      textInputRef.current?.focus();
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [activeDraftId]);

  const strokePreset = STROKE_PRESETS[strokeIdx] ?? STROKE_PRESETS[1];
  const scaleFactor = useMemo(() => {
    if (displaySize.w <= 0 || naturalSize.w <= 0) return 1;
    return clamp(naturalSize.w / displaySize.w, 1, 2.5);
  }, [displaySize.w, naturalSize.w]);

  const toNaturalPoint = useCallback(
    (clientX: number, clientY: number): Point | null => {
      const canvas = canvasRef.current;
      if (!canvas || naturalSize.w <= 0 || naturalSize.h <= 0) return null;
      const rect = canvas.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return null;
      return {
        x: clamp(((clientX - rect.left) / rect.width) * naturalSize.w, 0, naturalSize.w),
        y: clamp(((clientY - rect.top) / rect.height) * naturalSize.h, 0, naturalSize.h),
      };
    },
    [naturalSize.h, naturalSize.w]
  );

  const pushHistory = useCallback((snapshot: AnnotationItem[]) => {
    setUndoStack((prev) => {
      const next = [...prev, snapshot];
      return next.length > MAX_HISTORY_STEPS
        ? next.slice(next.length - MAX_HISTORY_STEPS)
        : next;
    });
    setRedoStack([]);
  }, []);

  const commitTextDraft = useCallback(
    (draft: ActiveTextDraft | null) => {
      if (!draft) return;
      const trimmed = draft.value.trim();
      setTextDraft(null);
      const current = annotationsRef.current;

      if (draft.editingId !== undefined) {
        pushHistory(current);
        if (!trimmed) {
          setAnnotations(current.filter((item) => item.id !== draft.editingId));
          setSelectedId((prev) => (prev === draft.editingId ? null : prev));
        } else {
          const nextText = draft.value.replace(/\r\n/g, "\n").trimEnd();
          setAnnotations(
            current.map((item) =>
              item.id === draft.editingId && item.type === "text"
                ? { ...item, text: nextText, color: draft.color, fontSize: draft.fontSize }
                : item
            )
          );
          setSelectedId(draft.editingId);
        }
        return;
      }

      if (!trimmed) return;
      const newItem: TextAnnotation = {
        id: nextIdRef.current++,
        type: "text",
        x: draft.x,
        y: draft.y,
        text: draft.value.replace(/\r\n/g, "\n").trimEnd(),
        color: draft.color,
        fontSize: draft.fontSize,
      };
      pushHistory(current);
      setAnnotations([...current, newItem]);
      setSelectedId(newItem.id);
    },
    [pushHistory]
  );

  const handleUndo = useCallback(() => {
    commitTextDraft(textDraft);
    setUndoStack((prevStack) => {
      if (prevStack.length === 0) return prevStack;
      const prevSnapshot = prevStack[prevStack.length - 1];
      const current = annotationsRef.current;
      setRedoStack((r) => [current, ...r]);
      setAnnotations(prevSnapshot);
      setSelectedId((sel) =>
        sel !== null && prevSnapshot.some((it) => it.id === sel) ? sel : null
      );
      return prevStack.slice(0, -1);
    });
  }, [commitTextDraft, textDraft]);

  const handleRedo = useCallback(() => {
    setRedoStack((prevRedo) => {
      if (prevRedo.length === 0) return prevRedo;
      const [nextState, ...rest] = prevRedo;
      const current = annotationsRef.current;
      setUndoStack((u) => {
        const next = [...u, current];
        return next.length > MAX_HISTORY_STEPS
          ? next.slice(next.length - MAX_HISTORY_STEPS)
          : next;
      });
      setAnnotations(nextState);
      setSelectedId((sel) =>
        sel !== null && nextState.some((it) => it.id === sel) ? sel : null
      );
      return rest;
    });
  }, []);

  const handleClearAnnotations = useCallback(() => {
    const current = annotationsRef.current;
    if (current.length === 0) return;
    pushHistory(current);
    setAnnotations([]);
    setSelectedId(null);
  }, [pushHistory]);

  const handleDeleteSelected = useCallback(() => {
    if (selectedId === null) return;
    const current = annotationsRef.current;
    if (!current.some((item) => item.id === selectedId)) {
      setSelectedId(null);
      return;
    }
    pushHistory(current);
    setAnnotations(current.filter((item) => item.id !== selectedId));
    setSelectedId(null);
  }, [pushHistory, selectedId]);

  const handleSelectColor = useCallback(
    (nextColor: string) => {
      setColor(nextColor);
      // 输入文字过程中点击色板实时预览更新当前草稿颜色
      setTextDraft((prev) => (prev ? { ...prev, color: nextColor } : null));
      if (selectedId === null) return;
      const current = annotationsRef.current;
      const target = current.find((item) => item.id === selectedId);
      if (!target || target.type === "mosaic" || target.color === nextColor) return;
      pushHistory(current);
      setAnnotations(
        current.map((item) =>
          item.id === selectedId && item.type !== "mosaic"
            ? { ...item, color: nextColor }
            : item
        )
      );
    },
    [pushHistory, selectedId]
  );

  const handleSelectStroke = useCallback(
    (nextIdx: number) => {
      setStrokeIdx(nextIdx);
      const preset = STROKE_PRESETS[nextIdx] ?? STROKE_PRESETS[1];
      const nextFont = Math.round(preset.font * scaleFactor);
      // 输入文字过程中点击粗细按钮实时调整字号
      setTextDraft((prev) => (prev ? { ...prev, fontSize: nextFont } : null));
      if (selectedId === null) return;
      const current = annotationsRef.current;
      const target = current.find((item) => item.id === selectedId);
      if (!target || target.type === "mosaic") return;
      pushHistory(current);
      const nextWidth = Number((preset.width * scaleFactor).toFixed(2));
      setAnnotations(
        current.map((item) => {
          if (item.id !== selectedId) return item;
          if (item.type === "text") return { ...item, fontSize: nextFont };
          if (item.type === "mosaic") return item;
          return { ...item, strokeWidth: nextWidth };
        })
      );
    },
    [pushHistory, scaleFactor, selectedId]
  );

  /** 将当前裁剪区域 + 全部标注合成导出为全分辨率无损 PNG Base64 */
  const exportCroppedPngBase64 = useCallback((): string | null => {
    const srcCanvas = srcCanvasRef.current;
    if (!srcCanvas || naturalSize.w <= 0 || naturalSize.h <= 0) return null;

    const effectiveCrop = cropRect
      ? clampCropRect(cropRect, naturalSize.w, naturalSize.h)
      : { x: 0, y: 0, w: naturalSize.w, h: naturalSize.h };

    // 先在完整尺寸合成标注，再裁剪目标选区（确保马赛克采样与跨边界笔触完全一致）
    const full = document.createElement("canvas");
    full.width = naturalSize.w;
    full.height = naturalSize.h;
    const fullCtx = full.getContext("2d");
    if (!fullCtx) return null;
    fullCtx.drawImage(srcCanvas, 0, 0);
    for (const item of annotations) {
      renderAnnotation(fullCtx, item, srcImageDataRef.current, mosaicCacheRef.current);
    }

    const out = document.createElement("canvas");
    out.width = Math.max(1, effectiveCrop.w);
    out.height = Math.max(1, effectiveCrop.h);
    const outCtx = out.getContext("2d");
    if (!outCtx) return null;
    outCtx.drawImage(
      full,
      effectiveCrop.x,
      effectiveCrop.y,
      effectiveCrop.w,
      effectiveCrop.h,
      0,
      0,
      out.width,
      out.height
    );
    const dataUrl = out.toDataURL("image/png");
    const commaIdx = dataUrl.indexOf(",");
    return commaIdx >= 0 ? dataUrl.slice(commaIdx + 1) : dataUrl;
  }, [annotations, cropRect, naturalSize.h, naturalSize.w]);

  const triggerRegionCommit = useCallback(
    async (action: RegionCommitAction) => {
      if (busy || !onRegionCommit) return;
      if (textDraft) commitTextDraft(textDraft);
      const b64 = exportCroppedPngBase64();
      if (!b64) return;
      setBusy(true);
      try {
        await onRegionCommit(b64, action);
      } finally {
        setBusy(false);
      }
    },
    [busy, commitTextDraft, exportCroppedPngBase64, onRegionCommit, textDraft]
  );

  const triggerEditSave = useCallback(
    async (saveMode: EditImageSaveMode) => {
      if (busy || !onEditSave) return;
      if (textDraft) commitTextDraft(textDraft);
      const b64 = exportCroppedPngBase64();
      if (!b64) return;
      setBusy(true);
      try {
        await onEditSave(b64, saveMode);
      } finally {
        setBusy(false);
      }
    },
    [busy, commitTextDraft, exportCroppedPngBase64, onEditSave, textDraft]
  );

  // 键盘快捷键：Ctrl+Z / Ctrl+Y / Delete / Enter / Esc
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const inTextarea = target?.tagName === "TEXTAREA";

      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (textDraft) {
          setTextDraft(null);
          return;
        }
        if (selectedId !== null) {
          setSelectedId(null);
          return;
        }
        onCancel();
        return;
      }

      if (inTextarea) return;

      if (
        (event.key === "Delete" || event.key === "Backspace") &&
        selectedId !== null
      ) {
        event.preventDefault();
        handleDeleteSelected();
        return;
      }

      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "z") {
        event.preventDefault();
        if (event.shiftKey) {
          handleRedo();
        } else {
          handleUndo();
        }
        return;
      }

      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "y") {
        event.preventDefault();
        handleRedo();
        return;
      }

      if (isRegion && phase === "annotating" && cropRect && event.key === "Enter") {
        event.preventDefault();
        void triggerRegionCommit("finish");
      }
    };

    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [
    cropRect,
    handleDeleteSelected,
    handleRedo,
    handleUndo,
    isRegion,
    onCancel,
    phase,
    selectedId,
    textDraft,
    triggerRegionCommit,
  ]);

  const handleCanvasPointerDown = (event: React.PointerEvent<HTMLCanvasElement>) => {
    if (event.button !== 0 || busy) return;
    const pt = toNaturalPoint(event.clientX, event.clientY);
    if (!pt) return;

    if (textDraft) {
      commitTextDraft(textDraft);
      // 文字工具下点击画布空白处优先提交当前文字，避免误开多余空框
      if (tool === "text") {
        event.preventDefault();
        return;
      }
    }

    if (isRegion && phase === "selecting") {
      dragRef.current = { kind: "select", start: pt };
      setCropRect({ x: pt.x, y: pt.y, w: 0, h: 0 });
      event.currentTarget.setPointerCapture(event.pointerId);
      return;
    }

    if (tool === "crop") {
      setSelectedId(null);
      if (cropRect && isPointInRect(pt, cropRect)) {
        dragRef.current = { kind: "moveCrop", start: pt, orig: { ...cropRect } };
        event.currentTarget.setPointerCapture(event.pointerId);
      } else if (isRegion) {
        dragRef.current = { kind: "select", start: pt };
        setCropRect({ x: pt.x, y: pt.y, w: 0, h: 0 });
        setPhase("selecting");
        event.currentTarget.setPointerCapture(event.pointerId);
      }
      return;
    }

    // 优先命中已有标注（矩形/椭圆仅命中边框、画笔仅在已选中时拖动、马赛克不可拖动）
    if (phase === "annotating" && tool !== "mosaic") {
      const hitRadius = Math.max(8, 10 * scaleFactor);
      const onlySelected = tool === "pen" ? selectedId : undefined;
      const hit =
        tool === "pen" && selectedId === null
          ? null
          : hitTestAnnotations(annotationsRef.current, pt, hitRadius, onlySelected);
      if (hit) {
        setSelectedId(hit.id);
        if (hit.type !== "mosaic") {
          setColor(hit.color);
        }
        dragRef.current = {
          kind: "moveAnnotation",
          id: hit.id,
          start: pt,
          origItem: hit,
          preSnapshot: annotationsRef.current,
          moved: false,
        };
        event.currentTarget.setPointerCapture(event.pointerId);
        return;
      }
    }

    setSelectedId(null);

    if (tool === "text") {
      // 阻止 pointerdown 后续触发默认 mousedown 失焦，保证新建 textarea 立刻保持焦点
      event.preventDefault();
      setTextDraft({
        draftId: nextIdRef.current++,
        x: pt.x,
        y: pt.y,
        value: "",
        color,
        fontSize: Math.round(strokePreset.font * scaleFactor),
      });
      return;
    }

    const scaledWidth = Number((strokePreset.width * scaleFactor).toFixed(2));
    const id = nextIdRef.current++;
    let item: AnnotationItem;
    if (tool === "rect") {
      item = { id, type: "rect", x: pt.x, y: pt.y, w: 0, h: 0, color, strokeWidth: scaledWidth };
    } else if (tool === "ellipse") {
      item = { id, type: "ellipse", x: pt.x, y: pt.y, w: 0, h: 0, color, strokeWidth: scaledWidth };
    } else if (tool === "arrow") {
      item = { id, type: "arrow", x1: pt.x, y1: pt.y, x2: pt.x, y2: pt.y, color, strokeWidth: scaledWidth };
    } else if (tool === "mosaic") {
      const blockSize = Math.max(8, Math.round(12 * scaleFactor));
      const brushSize = Math.round(strokePreset.brush * scaleFactor);
      item = { id, type: "mosaic", points: [pt], brushSize, blockSize };
    } else {
      item = { id, type: "pen", points: [pt], color, strokeWidth: scaledWidth };
    }

    dragRef.current = { kind: "draw", item, start: pt };
    setDraftAnnotation(item);
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handleHandlePointerDown = (
    handle: ResizeHandle,
    event: React.PointerEvent<HTMLDivElement>
  ) => {
    event.stopPropagation();
    if (event.button !== 0 || !cropRect || busy) return;
    if (textDraft) commitTextDraft(textDraft);
    dragRef.current = { kind: "resizeCrop", handle, orig: { ...cropRect } };
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handleShapeHandlePointerDown = (
    item: RectAnnotation | EllipseAnnotation,
    handle: ResizeHandle,
    event: React.PointerEvent<HTMLDivElement>
  ) => {
    event.stopPropagation();
    if (event.button !== 0 || busy) return;
    if (textDraft) commitTextDraft(textDraft);
    dragRef.current = {
      kind: "resizeAnnotation",
      id: item.id,
      handle,
      origItem: item,
      preSnapshot: annotationsRef.current,
      moved: false,
    };
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handleArrowHandlePointerDown = (
    item: ArrowAnnotation,
    endpoint: "start" | "end",
    event: React.PointerEvent<HTMLDivElement>
  ) => {
    event.stopPropagation();
    if (event.button !== 0 || busy) return;
    if (textDraft) commitTextDraft(textDraft);
    dragRef.current = {
      kind: "resizeArrow",
      id: item.id,
      endpoint,
      origItem: item,
      preSnapshot: annotationsRef.current,
      moved: false,
    };
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handlePointerMoveGlobal = (event: React.PointerEvent<HTMLElement>) => {
    const drag = dragRef.current;
    const pt = toNaturalPoint(event.clientX, event.clientY);
    if (!pt) return;

    if (drag.kind === "none") {
      if (phase === "annotating" && tool !== "crop" && tool !== "mosaic" && !textDraft) {
        const hitRadius = Math.max(8, 10 * scaleFactor);
        const canHit =
          tool !== "pen" || selectedId !== null;
        const hit = canHit
          ? hitTestAnnotations(
              annotationsRef.current,
              pt,
              hitRadius,
              tool === "pen" ? selectedId : undefined
            )
          : null;
        const nextHover = hit !== null;
        setHoverMovable((prev) => (prev === nextHover ? prev : nextHover));
      } else {
        setHoverMovable((prev) => (prev ? false : prev));
      }
      return;
    }

    if (drag.kind === "select") {
      setCropRect(normalizeRect(drag.start.x, drag.start.y, pt.x, pt.y));
    } else if (drag.kind === "moveCrop") {
      const dx = pt.x - drag.start.x;
      const dy = pt.y - drag.start.y;
      setCropRect(
        clampCropRect(
          { x: drag.orig.x + dx, y: drag.orig.y + dy, w: drag.orig.w, h: drag.orig.h },
          naturalSize.w,
          naturalSize.h
        )
      );
    } else if (drag.kind === "resizeCrop") {
      setCropRect(resizeCropRect(drag.orig, drag.handle, pt, naturalSize.w, naturalSize.h));
    } else if (drag.kind === "moveAnnotation") {
      const dx = pt.x - drag.start.x;
      const dy = pt.y - drag.start.y;
      if (Math.hypot(dx, dy) >= 1) {
        drag.moved = true;
      }
      const nextItem = moveAnnotation(drag.origItem, dx, dy, naturalSize.w, naturalSize.h);
      setAnnotations((prev) => prev.map((it) => (it.id === drag.id ? nextItem : it)));
    } else if (drag.kind === "resizeAnnotation") {
      drag.moved = true;
      const nextItem = resizeBoxAnnotation(
        drag.origItem,
        drag.handle,
        pt,
        naturalSize.w,
        naturalSize.h
      );
      setAnnotations((prev) => prev.map((it) => (it.id === drag.id ? nextItem : it)));
    } else if (drag.kind === "resizeArrow") {
      drag.moved = true;
      const nextItem: ArrowAnnotation =
        drag.endpoint === "start"
          ? { ...drag.origItem, x1: pt.x, y1: pt.y }
          : { ...drag.origItem, x2: pt.x, y2: pt.y };
      setAnnotations((prev) => prev.map((it) => (it.id === drag.id ? nextItem : it)));
    } else if (drag.kind === "draw") {
      const { item, start } = drag;
      let updated: AnnotationItem;
      if (item.type === "rect" || item.type === "ellipse") {
        const r = normalizeRect(start.x, start.y, pt.x, pt.y);
        updated = { ...item, ...r };
      } else if (item.type === "arrow") {
        updated = { ...item, x2: pt.x, y2: pt.y };
      } else if (item.type === "pen" || item.type === "mosaic") {
        updated = { ...item, points: [...item.points, pt] };
      } else {
        updated = item;
      }
      dragRef.current = { kind: "draw", item: updated, start };
      setDraftAnnotation(updated);
    }
  };

  const handlePointerUpGlobal = () => {
    const drag = dragRef.current;
    if (drag.kind === "none") return;
    dragRef.current = { kind: "none" };

    if (drag.kind === "select") {
      setCropRect((prev) => {
        if (!prev || prev.w < MIN_CROP_SIZE || prev.h < MIN_CROP_SIZE) {
          setPhase("selecting");
          return null;
        }
        setPhase("annotating");
        return clampCropRect(prev, naturalSize.w, naturalSize.h);
      });
    } else if (
      drag.kind === "moveAnnotation" ||
      drag.kind === "resizeAnnotation" ||
      drag.kind === "resizeArrow"
    ) {
      if (drag.moved) {
        pushHistory(drag.preSnapshot);
      }
    } else if (drag.kind === "draw") {
      const finished = drag.item;
      setDraftAnnotation(null);
      const isValid =
        finished.type === "rect" || finished.type === "ellipse"
          ? finished.w >= 3 || finished.h >= 3
          : finished.type === "arrow"
            ? Math.hypot(finished.x2 - finished.x1, finished.y2 - finished.y1) >= 4
            : finished.type === "pen" || finished.type === "mosaic"
              ? finished.points.length >= 1
              : true;
      if (isValid) {
        const current = annotationsRef.current;
        pushHistory(current);
        setAnnotations([...current, finished]);
        // 绘制矩形/椭圆/箭头后自动选中，方便立刻拖动手柄微调
        if (
          finished.type === "rect" ||
          finished.type === "ellipse" ||
          finished.type === "arrow"
        ) {
          setSelectedId(finished.id);
        }
      }
    }
  };

  const handleContextMenu = (event: React.MouseEvent) => {
    event.preventDefault();
    if (!isRegion) return;
    if (textDraft) {
      setTextDraft(null);
      return;
    }
    if (phase === "annotating") {
      // 右键清空选区并回到重新框选态（对齐微信截图习惯）
      setCropRect(null);
      setPhase("selecting");
      setAnnotations([]);
      setUndoStack([]);
      setRedoStack([]);
      setSelectedId(null);
      setTool("crop");
    } else {
      onCancel();
    }
  };

  const handleDoubleClick = (event: React.MouseEvent<HTMLCanvasElement>) => {
    if (textDraft) return;
    const pt = toNaturalPoint(event.clientX, event.clientY);
    if (!pt) return;

    // 双击已有文字标注即可原地编辑内容
    const hitRadius = Math.max(8, 10 * scaleFactor);
    const hit = hitTestAnnotations(annotationsRef.current, pt, hitRadius);
    if (hit && hit.type === "text") {
      setSelectedId(hit.id);
      setTextDraft({
        draftId: nextIdRef.current++,
        x: hit.x,
        y: hit.y,
        value: hit.text,
        color: hit.color,
        fontSize: hit.fontSize,
        editingId: hit.id,
      });
      return;
    }

    if (!isRegion || phase !== "annotating" || !cropRect) return;
    if (hit && (hit.type === "rect" || hit.type === "ellipse" || hit.type === "arrow")) {
      return;
    }
    if (isPointInRect(pt, cropRect)) {
      void triggerRegionCommit("finish");
    }
  };

  // 将 natural 坐标转换为相对当前 canvas 显示尺寸的 CSS 像素坐标
  const cssCrop = useMemo(() => {
    if (!cropRect || naturalSize.w <= 0 || naturalSize.h <= 0 || displaySize.w <= 0 || displaySize.h <= 0) {
      return null;
    }
    const sx = displaySize.w / naturalSize.w;
    const sy = displaySize.h / naturalSize.h;
    return {
      left: cropRect.x * sx,
      top: cropRect.y * sy,
      width: cropRect.w * sx,
      height: cropRect.h * sy,
    };
  }, [cropRect, displaySize.h, displaySize.w, naturalSize.h, naturalSize.w]);

  const showCropOverlay =
    cssCrop !== null && (isRegion || tool === "crop");

  const hasCustomCrop =
    cropRect !== null &&
    (cropRect.x > 0 ||
      cropRect.y > 0 ||
      cropRect.w < naturalSize.w ||
      cropRect.h < naturalSize.h);

  // 计算微信式浮动工具栏的屏幕位置（选区下方优先，贴底时自动翻转到上方）
  const floatingToolbarStyle = useMemo<React.CSSProperties | undefined>(() => {
    if (!isRegion || phase !== "annotating" || !cssCrop) return undefined;
    const estToolbarH = 46;
    const estToolbarW = Math.min(760, window.innerWidth - 16);
    const spaceBelow = window.innerHeight - (cssCrop.top + cssCrop.height);
    let top: number;
    if (spaceBelow >= estToolbarH + 12) {
      top = cssCrop.top + cssCrop.height + 8;
    } else if (cssCrop.top >= estToolbarH + 12) {
      top = cssCrop.top - estToolbarH - 8;
    } else {
      top = Math.max(10, cssCrop.top + cssCrop.height - estToolbarH - 8);
    }
    const left = clamp(
      cssCrop.left + cssCrop.width - estToolbarW,
      8,
      Math.max(8, window.innerWidth - estToolbarW - 8)
    );
    return { top, left };
  }, [cssCrop, isRegion, phase]);

  const selectedAnnotation = useMemo(
    () =>
      selectedId !== null
        ? (annotations.find((item) => item.id === selectedId) ?? null)
        : null,
    [annotations, selectedId]
  );

  const canvasCursor = useMemo(() => {
    if (isRegion && phase === "selecting") return "crosshair";
    if (tool === "crop") return "move";
    if (hoverMovable && tool !== "mosaic") return "move";
    if (tool === "text") return "text";
    return "crosshair";
  }, [hoverMovable, isRegion, phase, tool]);

  const toolbarElement = (
    <div
      className={`annotator-toolbar ${isRegion ? "is-floating" : "is-docked"}`}
      style={floatingToolbarStyle}
      onPointerDown={(e) => e.stopPropagation()}
      onMouseDown={(e) => {
        // 阻止点击工具栏色板/粗细按钮时让正在输入的文本框失去焦点
        e.preventDefault();
        e.stopPropagation();
      }}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <div className="annotator-group">
        {(
          [
            ["crop", isEn ? "Crop" : "裁剪"],
            ["rect", isEn ? "Rect" : "矩形"],
            ["ellipse", isEn ? "Oval" : "椭圆"],
            ["arrow", isEn ? "Arrow" : "箭头"],
            ["pen", isEn ? "Pen" : "画笔"],
            ["mosaic", isEn ? "Mosaic" : "马赛克"],
            ["text", isEn ? "Text" : "文字"],
          ] as Array<[AnnotationTool, string]>
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            className={`annotator-btn ${tool === id ? "active" : ""}`}
            onClick={() => {
              if (textDraft) commitTextDraft(textDraft);
              if (id === "crop") setSelectedId(null);
              setTool(id);
            }}
          >
            {label}
          </button>
        ))}
      </div>

      <span className="annotator-divider" />

      <div className="annotator-group">
        {PALETTE.map((hex) => (
          <button
            key={hex}
            type="button"
            className={`annotator-color-dot ${color === hex ? "active" : ""}`}
            style={{ backgroundColor: hex }}
            onClick={() => handleSelectColor(hex)}
            title={hex}
          />
        ))}
      </div>

      <span className="annotator-divider" />

      <div className="annotator-group">
        {STROKE_PRESETS.map((preset, idx) => (
          <button
            key={preset.key}
            type="button"
            className={`annotator-width-btn ${strokeIdx === idx ? "active" : ""}`}
            onClick={() => handleSelectStroke(idx)}
            title={isEn ? `Size ${idx + 1}` : `粗细 ${idx + 1}`}
          >
            <span
              className="annotator-width-dot"
              style={{ width: preset.dot, height: preset.dot }}
            />
          </button>
        ))}
      </div>

      <span className="annotator-divider" />

      <div className="annotator-group">
        <button
          type="button"
          className="annotator-btn"
          disabled={undoStack.length === 0}
          onClick={handleUndo}
          title="Ctrl+Z"
        >
          {isEn ? "Undo" : "撤销"}
        </button>
        <button
          type="button"
          className="annotator-btn"
          disabled={redoStack.length === 0}
          onClick={handleRedo}
          title="Ctrl+Y"
        >
          {isEn ? "Redo" : "重做"}
        </button>
        <button
          type="button"
          className="annotator-btn"
          disabled={annotations.length === 0}
          onClick={handleClearAnnotations}
        >
          {isEn ? "Clear" : "清空"}
        </button>
      </div>

      <span className="annotator-divider" />

      {isRegion ? (
        <div className="annotator-group">
          <button
            type="button"
            className="annotator-btn"
            disabled={busy}
            onClick={() => void triggerRegionCommit("pin_float")}
          >
            {isEn ? "Float" : "贴图"}
          </button>
          <button
            type="button"
            className="annotator-btn"
            disabled={busy}
            onClick={() => void triggerRegionCommit("save_as")}
          >
            {isEn ? "Save" : "另存"}
          </button>
          <button
            type="button"
            className="annotator-btn danger"
            disabled={busy}
            onClick={onCancel}
            title="Esc"
          >
            {isEn ? "Cancel" : "取消"}
          </button>
          <button
            type="button"
            className="annotator-btn primary"
            disabled={busy}
            onClick={() => void triggerRegionCommit("finish")}
            title="Enter"
          >
            {isEn ? "Done" : "完成"}
          </button>
        </div>
      ) : (
        <div className="annotator-group">
          {hasCustomCrop && (
            <button
              type="button"
              className="annotator-btn"
              onClick={() =>
                setCropRect({ x: 0, y: 0, w: naturalSize.w, h: naturalSize.h })
              }
            >
              {isEn ? "Reset crop" : "重置裁剪"}
            </button>
          )}
          <button
            type="button"
            className="annotator-btn"
            disabled={busy}
            onClick={() => void triggerEditSave("copy_only")}
          >
            {isEn ? "Copy" : "仅复制"}
          </button>
          <button
            type="button"
            className="annotator-btn"
            disabled={busy}
            onClick={() => void triggerEditSave("overwrite")}
          >
            {isEn ? "Overwrite" : "覆盖原图"}
          </button>
          <button
            type="button"
            className="annotator-btn primary"
            disabled={busy}
            onClick={() => void triggerEditSave("new_card")}
          >
            {isEn ? "Save as new" : "存为新卡"}
          </button>
          <button
            type="button"
            className="annotator-btn danger"
            disabled={busy}
            onClick={onCancel}
            title="Esc"
          >
            {isEn ? "Exit" : "退出"}
          </button>
        </div>
      )}
    </div>
  );

  if (loadError) {
    return (
      <div className={`annotator-root ${isRegion ? "is-region" : "is-edit"}`}>
        <div className="annotator-error">
          <span>{loadError}</span>
          <button type="button" className="annotator-btn active" onClick={onCancel}>
            {isEn ? "Close" : "关闭"}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div
      className={`annotator-root ${isRegion ? "is-region" : "is-edit"}`}
      onPointerMove={handlePointerMoveGlobal}
      onPointerUp={handlePointerUpGlobal}
      onContextMenu={handleContextMenu}
    >
      {!isRegion && naturalSize.w > 0 && toolbarElement}

      <div className="annotator-stage-wrap" ref={stageWrapRef}>
        {naturalSize.w <= 0 ? (
          <div className="annotator-loading">
            {isEn ? "Preparing image…" : "正在加载图像…"}
          </div>
        ) : (
          <div
            className="annotator-canvas-box"
            style={
              isRegion
                ? undefined
                : { width: displaySize.w || undefined, height: displaySize.h || undefined }
            }
          >
            <canvas
              ref={canvasRef}
              className="annotator-canvas"
              style={{ cursor: canvasCursor }}
              onPointerDown={handleCanvasPointerDown}
              onDoubleClick={handleDoubleClick}
            />

            {/* 暗色镂空遮罩：选区内部 100% 原始亮度无偏色 */}
            {showCropOverlay && cssCrop && (
              <div className="annotator-mask-layer">
                <div
                  className="annotator-dim"
                  style={{ left: 0, top: 0, right: 0, height: Math.max(0, cssCrop.top) }}
                />
                <div
                  className="annotator-dim"
                  style={{
                    left: 0,
                    top: cssCrop.top,
                    width: Math.max(0, cssCrop.left),
                    height: Math.max(0, cssCrop.height),
                  }}
                />
                <div
                  className="annotator-dim"
                  style={{
                    left: cssCrop.left + cssCrop.width,
                    top: cssCrop.top,
                    right: 0,
                    height: Math.max(0, cssCrop.height),
                  }}
                />
                <div
                  className="annotator-dim"
                  style={{
                    left: 0,
                    top: cssCrop.top + cssCrop.height,
                    right: 0,
                    bottom: 0,
                  }}
                />
              </div>
            )}

            {/* 全屏尚未框选时的整屏微暗蒙层 */}
            {isRegion && !cssCrop && (
              <div className="annotator-mask-layer">
                <div className="annotator-dim" style={{ inset: 0 }} />
              </div>
            )}

            {/* 选区高亮边框、实时像素尺寸与 8 向手柄 */}
            {showCropOverlay && cssCrop && cropRect && (
              <>
                <div
                  className="annotator-selection-box"
                  style={{
                    left: cssCrop.left,
                    top: cssCrop.top,
                    width: cssCrop.width,
                    height: cssCrop.height,
                  }}
                />
                <div
                  className="annotator-size-badge"
                  style={{
                    left: clamp(cssCrop.left, 4, Math.max(4, displaySize.w - 108)),
                    top: cssCrop.top >= 28 ? cssCrop.top - 26 : cssCrop.top + 6,
                  }}
                >
                  {Math.round(cropRect.w)} × {Math.round(cropRect.h)}
                </div>

                {phase === "annotating" &&
                  HANDLES.map((handle) => {
                    const left =
                      handle.includes("w")
                        ? cssCrop.left
                        : handle.includes("e")
                          ? cssCrop.left + cssCrop.width
                          : cssCrop.left + cssCrop.width / 2;
                    const top =
                      handle.includes("n")
                        ? cssCrop.top
                        : handle.includes("s")
                          ? cssCrop.top + cssCrop.height
                          : cssCrop.top + cssCrop.height / 2;
                    return (
                      <div
                        key={handle}
                        className={`annotator-handle ${handle}`}
                        style={{ left, top }}
                        onPointerDown={(e) => handleHandlePointerDown(handle, e)}
                      />
                    );
                  })}
              </>
            )}

            {/* 已选中标注的可调节边框与控制点（支持矩形/椭圆 8 向缩放、箭头两端拖动与文字选框） */}
            {selectedAnnotation &&
              tool !== "crop" &&
              !textDraft &&
              naturalSize.w > 0 &&
              naturalSize.h > 0 &&
              displaySize.w > 0 &&
              displaySize.h > 0 && (() => {
                const sx = displaySize.w / naturalSize.w;
                const sy = displaySize.h / naturalSize.h;
                if (
                  selectedAnnotation.type === "rect" ||
                  selectedAnnotation.type === "ellipse"
                ) {
                  const left = selectedAnnotation.x * sx;
                  const top = selectedAnnotation.y * sy;
                  const width = selectedAnnotation.w * sx;
                  const height = selectedAnnotation.h * sy;
                  return (
                    <>
                      <div
                        className="annotator-shape-selection"
                        style={{ left, top, width, height }}
                      />
                      {HANDLES.map((handle) => {
                        const hx = handle.includes("w")
                          ? left
                          : handle.includes("e")
                            ? left + width
                            : left + width / 2;
                        const hy = handle.includes("n")
                          ? top
                          : handle.includes("s")
                            ? top + height
                            : top + height / 2;
                        return (
                          <div
                            key={`shape-${selectedAnnotation.id}-${handle}`}
                            className={`annotator-shape-handle ${handle}`}
                            style={{ left: hx, top: hy }}
                            onPointerDown={(e) =>
                              handleShapeHandlePointerDown(selectedAnnotation, handle, e)
                            }
                          />
                        );
                      })}
                    </>
                  );
                }
                if (selectedAnnotation.type === "arrow") {
                  return (
                    <>
                      <div
                        className="annotator-shape-handle endpoint"
                        style={{
                          left: selectedAnnotation.x1 * sx,
                          top: selectedAnnotation.y1 * sy,
                        }}
                        onPointerDown={(e) =>
                          handleArrowHandlePointerDown(selectedAnnotation, "start", e)
                        }
                      />
                      <div
                        className="annotator-shape-handle endpoint"
                        style={{
                          left: selectedAnnotation.x2 * sx,
                          top: selectedAnnotation.y2 * sy,
                        }}
                        onPointerDown={(e) =>
                          handleArrowHandlePointerDown(selectedAnnotation, "end", e)
                        }
                      />
                    </>
                  );
                }
                if (selectedAnnotation.type === "text") {
                  const box = measureTextBox(selectedAnnotation);
                  return (
                    <div
                      className="annotator-shape-selection"
                      style={{
                        left: box.x * sx - 3,
                        top: box.y * sy - 2,
                        width: box.w * sx + 6,
                        height: box.h * sy + 4,
                      }}
                    />
                  );
                }
                return null;
              })()}

            {/* 行内文字输入浮框 */}
            {textDraft && displaySize.w > 0 && naturalSize.w > 0 && (() => {
              const lines = textDraft.value.split("\n");
              const longestLen = lines.reduce(
                (max, line) => Math.max(max, Array.from(line).length),
                6
              );
              const leftPx = clamp(
                (textDraft.x / naturalSize.w) * displaySize.w,
                4,
                Math.max(4, displaySize.w - 130)
              );
              const topPx = clamp(
                (textDraft.y / naturalSize.h) * displaySize.h,
                4,
                Math.max(4, displaySize.h - 42)
              );
              return (
                <textarea
                  ref={textInputRef}
                  className="annotator-text-input"
                  rows={Math.max(1, lines.length)}
                  cols={Math.min(48, Math.max(8, longestLen + 2))}
                  style={{
                    left: leftPx,
                    top: topPx,
                    color: textDraft.color,
                    fontSize: Math.max(
                      14,
                      Math.round((textDraft.fontSize / naturalSize.w) * displaySize.w)
                    ),
                  }}
                  value={textDraft.value}
                  onPointerDown={(e) => e.stopPropagation()}
                  onMouseDown={(e) => e.stopPropagation()}
                  onChange={(e) =>
                    setTextDraft((prev) => (prev ? { ...prev, value: e.target.value } : null))
                  }
                  onBlur={() => commitTextDraft(textDraft)}
                  onKeyDown={(e) => {
                    if (e.key === "Escape") {
                      e.preventDefault();
                      e.stopPropagation();
                      setTextDraft(null);
                    } else if (e.key === "Enter" && !e.shiftKey) {
                      e.preventDefault();
                      commitTextDraft(textDraft);
                    }
                  }}
                  placeholder={isEn ? "Type text…" : "输入文字…"}
                />
              );
            })()}
          </div>
        )}
      </div>

      {isRegion && phase === "selecting" && !cropRect && (
        <div className="annotator-hint-pill">
          {isEn
            ? "Drag to select region · Right-click or Esc cancels"
            : "拖拽框选截图区域 · 右键或 Esc 取消"}
        </div>
      )}

      {isRegion && phase === "annotating" && cropRect && toolbarElement}
    </div>
  );
}
