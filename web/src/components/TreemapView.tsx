import React, { useRef, useEffect, useState, useMemo, useCallback, useDeferredValue } from 'react';
import {
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Check,
  ChevronRight,
  Copy,
  Disc,
  ExternalLink,
  Eye,
  Folder,
  Grid2x2,
  MoreHorizontal,
  Plus,
  Search,
  Terminal,
} from 'lucide-react';
import { CollectedItem, FileNode, ProductProfile, SizeMetric, TreemapColorBy } from '../types';
import { formatBytes, getExtensionColor, getFileClass, getFileClassColor, revealPath } from '../api/client';
import { computeSquarifiedTreemap, type TreemapBranchBox } from './treemapLayout';
import { nodeSizeForMetric } from './sunburstLayout';
import { useFolderNavigation } from '../hooks/useFolderNavigation';
import { ContextMenu, isMacPlatform, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

interface TreemapViewProps {
  rootNode: FileNode | null;
  product?: ProductProfile;
  theme: 'dark' | 'light';
  focusPath?: string | null;
  shadingMode: 'cushion' | 'flat';
  colorBy: TreemapColorBy;
  minRectSize: number;
  sizeMetric?: SizeMetric;
  onSizeMetricChange?: (metric: SizeMetric) => void;
  onShadingChange: (mode: 'cushion' | 'flat') => void;
  onColorByChange: (mode: TreemapColorBy) => void;
  onOpenInSunburst?: (path: string) => void;
  onFindDuplicates?: (scopePath: string) => void;
  onActiveFolderChange?: (path: string) => void;
  onExpandTruncated?: (path: string) => Promise<void> | void;
  onRevealPath?: (path: string) => void;
  onOpenInTerminal?: (path: string) => void;
  onQuickLook?: (path: string) => void;
  onCopyPath?: (path: string) => void;
  hydratingPaths?: Set<string>;
  collectedPaths?: Set<string>;
  onToggleCollect?: (item: CollectedItem) => void;
}

interface RenderRect {
  node: FileNode;
  drillTarget: FileNode | null;
  parentDir: FileNode | null;
  x0: number;
  y0: number;
  x1: number;
  y1: number;
  w: number;
  h: number;
  depth: number;
  color: string;
  useDarkInk: boolean;
  lowerName: string;
  lowerPath: string;
}

type BranchBox = TreemapBranchBox;

const GRID_DIM = 32;

function aggregateParentPath(aggPath: string): string {
  const stripped = aggPath.replace(/[\\/]\u2026$|\u2026$/, '');
  if (!stripped) return '/';
  if (/^[a-zA-Z]:$/.test(stripped)) return `${stripped}\\`;
  return stripped;
}

function srgbToLinear(c: number): number {
  const v = c / 255;
  return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
}

function hslToRgb(h: number, sPct: number, lPct: number): [number, number, number] {
  const s = sPct / 100;
  const l = lPct / 100;
  const c = (1 - Math.abs(2 * l - 1)) * s;
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
  const m = l - c / 2;
  let r = 0;
  let g = 0;
  let b = 0;
  if (h < 60) [r, g, b] = [c, x, 0];
  else if (h < 120) [r, g, b] = [x, c, 0];
  else if (h < 180) [r, g, b] = [0, c, x];
  else if (h < 240) [r, g, b] = [0, x, c];
  else if (h < 300) [r, g, b] = [x, 0, c];
  else [r, g, b] = [c, 0, x];
  return [Math.round((r + m) * 255), Math.round((g + m) * 255), Math.round((b + m) * 255)];
}

const luminanceCache = new Map<string, number>();

function relativeLuminance(color: string): number {
  const cached = luminanceCache.get(color);
  if (cached !== undefined) return cached;

  let r = 100;
  let g = 100;
  let b = 100;

  if (color.startsWith('#') && (color.length === 7 || color.length === 4)) {
    if (color.length === 7) {
      r = parseInt(color.slice(1, 3), 16);
      g = parseInt(color.slice(3, 5), 16);
      b = parseInt(color.slice(5, 7), 16);
    } else {
      r = parseInt(color[1] + color[1], 16);
      g = parseInt(color[2] + color[2], 16);
      b = parseInt(color[3] + color[3], 16);
    }
  } else {
    const m = /hsl\(\s*([\d.]+)\s*,\s*([\d.]+)%\s*,\s*([\d.]+)%\s*\)/i.exec(color);
    if (m) {
      [r, g, b] = hslToRgb(Number(m[1]) % 360, Number(m[2]), Number(m[3]));
    }
  }

  const lum = 0.2126 * srgbToLinear(r) + 0.7152 * srgbToLinear(g) + 0.0722 * srgbToLinear(b);
  luminanceCache.set(color, lum);
  return lum;
}

function truncateText(ctx: CanvasRenderingContext2D, text: string, maxW: number): string {
  if (maxW <= 0) return '';
  if (ctx.measureText(text).width <= maxW) return text;
  let lo = 0;
  let hi = text.length;
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (ctx.measureText(`${text.slice(0, mid)}…`).width <= maxW) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return lo > 0 ? `${text.slice(0, lo)}…` : '…';
}

export const TreemapView: React.FC<TreemapViewProps> = ({
  rootNode,
  product,
  theme,
  focusPath,
  shadingMode,
  colorBy,
  minRectSize,
  sizeMetric = 'logical',
  onSizeMetricChange,
  onShadingChange,
  onColorByChange,
  onOpenInSunburst,
  onFindDuplicates,
  onActiveFolderChange,
  onExpandTruncated,
  onRevealPath,
  onOpenInTerminal,
  onQuickLook,
  onCopyPath,
  hydratingPaths,
  collectedPaths,
  onToggleCollect,
}) => {
  const baseCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const overlayCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const breadcrumbsRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const tooltipRef = useRef<HTMLDivElement | null>(null);
  const ttNameRef = useRef<HTMLDivElement | null>(null);
  const ttPathLabelRef = useRef<HTMLSpanElement | null>(null);
  const ttPathValRef = useRef<HTMLElement | null>(null);
  const ttSizeRef = useRef<HTMLElement | null>(null);
  const ttAllocRef = useRef<HTMLElement | null>(null);
  const ttExtraLabel1Ref = useRef<HTMLSpanElement | null>(null);
  const ttExtraVal1Ref = useRef<HTMLElement | null>(null);
  const ttExtraRow2Ref = useRef<HTMLDivElement | null>(null);
  const ttExtraLabel2Ref = useRef<HTMLSpanElement | null>(null);
  const ttExtraVal2Ref = useRef<HTMLElement | null>(null);
  const ttExtraRow3Ref = useRef<HTMLDivElement | null>(null);
  const ttExtraVal3Ref = useRef<HTMLElement | null>(null);
  const hoveredRef = useRef<RenderRect | null>(null);

  const [canvasSize, setCanvasSize] = useState<{ width: number; height: number }>({ width: 0, height: 0 });
  const [selectedRect, setSelectedRect] = useState<RenderRect | null>(null);
  const [searchQuery, setSearchQuery] = useState('');
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  const handleNavChange = useCallback(() => {
    hoveredRef.current = null;
    if (tooltipRef.current) {
      tooltipRef.current.style.opacity = '0';
    }
    setSelectedRect(null);
  }, []);

  const {
    currentNode: currentZoomNode,
    breadcrumbs,
    canBack,
    canForward,
    canUp,
    back,
    forward,
    zoomTo,
    goUp,
  } = useFolderNavigation({
    rootNode,
    focusPath,
    onExpandTruncated,
    onNavigate: handleNavChange,
    disabled: Boolean(contextMenu),
  });

  // Release canvas GPU/backing stores on unmount
  useEffect(() => {
    const baseEl = baseCanvasRef.current;
    const overlayEl = overlayCanvasRef.current;
    return () => {
      if (baseEl) {
        baseEl.width = 0;
        baseEl.height = 0;
      }
      if (overlayEl) {
        overlayEl.width = 0;
        overlayEl.height = 0;
      }
    };
  }, []);

  useEffect(() => {
    if (currentZoomNode?.path) {
      onActiveFolderChange?.(currentZoomNode.path);
    }
  }, [currentZoomNode?.path, onActiveFolderChange]);

  // Auto-scroll breadcrumbs to the right
  useEffect(() => {
    const el = breadcrumbsRef.current;
    if (el) {
      el.scrollLeft = el.scrollWidth;
    }
  }, [breadcrumbs]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const updateSize = () => {
      const w = Math.floor(el.clientWidth);
      const h = Math.floor(el.clientHeight);
      setCanvasSize((prev) => (prev.width === w && prev.height === h ? prev : { width: w, height: h }));
    };

    updateSize();
    const ro = new ResizeObserver(updateSize);
    ro.observe(el);
    return () => ro.disconnect();
  }, [rootNode]);

  const branchHue = useCallback((name: string): number => {
    let h = 0;
    for (let i = 0; i < name.length; i++) {
      h = (h << 5) - h + name.charCodeAt(i);
      h |= 0;
    }
    return Math.abs(h) % 360;
  }, []);

  const { rects, branchBoxes, spatialGrid } = useMemo<{
    rects: RenderRect[];
    branchBoxes: BranchBox[];
    spatialGrid: RenderRect[][];
  }>(() => {
    const emptyGrid: RenderRect[][] = [];
    if (!currentZoomNode || canvasSize.width <= 0 || canvasSize.height <= 0) {
      return { rects: [], branchBoxes: [], spatialGrid: emptyGrid };
    }

    const { leaves: rawLeaves, branches } = computeSquarifiedTreemap(
      currentZoomNode,
      canvasSize.width,
      canvasSize.height,
      Math.max(1, minRectSize),
      sizeMetric,
    );

    const leaves: RenderRect[] = [];
    const grid: RenderRect[][] = Array.from({ length: GRID_DIM * GRID_DIM }, () => []);
    const cellW = canvasSize.width / GRID_DIM;
    const cellH = canvasSize.height / GRID_DIM;

    for (let i = 0; i < rawLeaves.length; i++) {
      const leaf = rawLeaves[i];
      let color = '#6b7280';
      if (leaf.node.is_aggregate) {
        color = getExtensionColor('[aggregate]');
      } else if (leaf.node.is_dir) {
        color = getExtensionColor('[folder]');
      } else if (colorBy === 'extension') {
        color = getExtensionColor(leaf.node.ext || '[no extension]');
      } else if (colorBy === 'class') {
        color = getFileClassColor(leaf.node);
      } else if (colorBy === 'folder') {
        const key = leaf.drillTarget?.name || leaf.parentDir?.name || leaf.node.name;
        color = `hsl(${branchHue(key)}, 54%, 44%)`;
      } else if (colorBy === 'depth') {
        const lightness = Math.max(24, 60 - leaf.depth * 6);
        color = `hsl(152, 42%, ${lightness}%)`;
      }

      const rr: RenderRect = {
        node: leaf.node,
        drillTarget: leaf.drillTarget,
        parentDir: leaf.parentDir,
        x0: leaf.x0,
        y0: leaf.y0,
        x1: leaf.x1,
        y1: leaf.y1,
        w: leaf.w,
        h: leaf.h,
        depth: leaf.depth,
        color,
        useDarkInk: relativeLuminance(color) > 0.36,
        lowerName: leaf.node.name.toLowerCase(),
        lowerPath: leaf.node.path.toLowerCase(),
      };
      leaves.push(rr);

      const gx0 = Math.max(0, Math.min(GRID_DIM - 1, Math.floor(rr.x0 / cellW)));
      const gx1 = Math.max(0, Math.min(GRID_DIM - 1, Math.floor(rr.x1 / cellW)));
      const gy0 = Math.max(0, Math.min(GRID_DIM - 1, Math.floor(rr.y0 / cellH)));
      const gy1 = Math.max(0, Math.min(GRID_DIM - 1, Math.floor(rr.y1 / cellH)));
      for (let gy = gy0; gy <= gy1; gy++) {
        for (let gx = gx0; gx <= gx1; gx++) {
          grid[gy * GRID_DIM + gx].push(rr);
        }
      }
    }

    return { rects: leaves, branchBoxes: branches, spatialGrid: grid };
  }, [currentZoomNode, canvasSize, colorBy, minRectSize, sizeMetric, branchHue]);

  const hitTestClientPoint = useCallback(
    (clientX: number, clientY: number): RenderRect | null => {
      const canvas = overlayCanvasRef.current;
      if (!canvas || canvasSize.width <= 0 || canvasSize.height <= 0 || spatialGrid.length === 0) {
        return null;
      }
      const rect = canvas.getBoundingClientRect();
      const x = clientX - rect.left;
      const y = clientY - rect.top;
      if (x < 0 || y < 0 || x > canvasSize.width || y > canvasSize.height) return null;

      const gx = Math.max(0, Math.min(GRID_DIM - 1, Math.floor((x / canvasSize.width) * GRID_DIM)));
      const gy = Math.max(0, Math.min(GRID_DIM - 1, Math.floor((y / canvasSize.height) * GRID_DIM)));
      const bucket = spatialGrid[gy * GRID_DIM + gx];
      for (let i = 0; i < bucket.length; i++) {
        const r = bucket[i];
        if (x >= r.x0 && x <= r.x1 && y >= r.y0 && y <= r.y1) {
          return r;
        }
      }
      return null;
    },
    [canvasSize, spatialGrid],
  );

  const normalizedQuery = searchQuery.trim().toLowerCase();
  const deferredQuery = useDeferredValue(normalizedQuery);

  const matchingRects = useMemo(() => {
    if (!deferredQuery) return null;
    const hits: RenderRect[] = [];
    for (let i = 0; i < rects.length; i++) {
      const r = rects[i];
      if (r.lowerName.includes(deferredQuery) || r.lowerPath.includes(deferredQuery)) {
        hits.push(r);
      }
    }
    return hits;
  }, [rects, deferredQuery]);

  const matchCount = matchingRects ? matchingRects.length : 0;

  // Base Canvas Layer: softened cushion shading, measured text truncation, luminance-checked label ink
  useEffect(() => {
    const canvas = baseCanvasRef.current;
    if (!canvas || canvasSize.width <= 0 || canvasSize.height <= 0) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const { width, height } = canvasSize;
    const dpr = window.devicePixelRatio || 1;

    canvas.width = width * dpr;
    canvas.height = height * dpr;
    canvas.style.width = `${width}px`;
    canvas.style.height = `${height}px`;

    ctx.resetTransform();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, width, height);

    const isCushion = shadingMode === 'cushion';
    const isLight = theme === 'light';
    const tileStroke = isLight ? 'rgba(0, 0, 0, 0.2)' : 'rgba(0, 0, 0, 0.44)';

    for (let i = 0; i < rects.length; i++) {
      const r = rects[i];
      ctx.fillStyle = r.color;
      ctx.fillRect(r.x0, r.y0, r.w, r.h);

      if (isCushion && r.w > 7 && r.h > 7) {
        const vGrad = ctx.createLinearGradient(r.x0, r.y0, r.x0, r.y1);
        vGrad.addColorStop(0, 'rgba(255, 255, 255, 0.18)');
        vGrad.addColorStop(0.26, 'rgba(255, 255, 255, 0.02)');
        vGrad.addColorStop(0.74, 'rgba(0, 0, 0, 0.04)');
        vGrad.addColorStop(1, 'rgba(0, 0, 0, 0.24)');
        ctx.fillStyle = vGrad;
        ctx.fillRect(r.x0, r.y0, r.w, r.h);

        const hGrad = ctx.createLinearGradient(r.x0, r.y0, r.x1, r.y0);
        hGrad.addColorStop(0, 'rgba(255, 255, 255, 0.12)');
        hGrad.addColorStop(0.28, 'rgba(255, 255, 255, 0.0)');
        hGrad.addColorStop(0.76, 'rgba(0, 0, 0, 0.03)');
        hGrad.addColorStop(1, 'rgba(0, 0, 0, 0.2)');
        ctx.fillStyle = hGrad;
        ctx.fillRect(r.x0, r.y0, r.w, r.h);
      }

      if (r.w > 2 && r.h > 2) {
        ctx.strokeStyle = tileStroke;
        ctx.lineWidth = 0.75;
        ctx.strokeRect(r.x0 + 0.375, r.y0 + 0.375, r.w - 0.75, r.h - 0.75);
      }

      if (r.w >= 64 && r.h >= 22) {
        const maxLabelW = r.w - 10;
        ctx.font = '500 11px -apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", sans-serif';
        ctx.textBaseline = 'top';
        const fittedName = truncateText(ctx, r.node.name, maxLabelW);

        if (r.useDarkInk) {
          ctx.fillStyle = '#141415';
          ctx.fillText(fittedName, r.x0 + 5, r.y0 + 5);
        } else {
          ctx.fillStyle = 'rgba(0, 0, 0, 0.45)';
          ctx.fillText(fittedName, r.x0 + 6, r.y0 + 6);
          ctx.fillStyle = '#ffffff';
          ctx.fillText(fittedName, r.x0 + 5, r.y0 + 5);
        }

        if (r.h >= 38 && r.w >= 84) {
          const tileBytes = formatBytes(nodeSizeForMetric(r.node, sizeMetric));
          ctx.font = '400 10px ui-monospace, SFMono-Regular, Menlo, monospace';
          const fittedBytes = truncateText(ctx, tileBytes, maxLabelW);
          if (r.useDarkInk) {
            ctx.fillStyle = 'rgba(20, 20, 21, 0.82)';
            ctx.fillText(fittedBytes, r.x0 + 5, r.y0 + 20);
          } else {
            ctx.fillStyle = 'rgba(0, 0, 0, 0.38)';
            ctx.fillText(fittedBytes, r.x0 + 6, r.y0 + 21);
            ctx.fillStyle = 'rgba(255, 255, 255, 0.88)';
            ctx.fillText(fittedBytes, r.x0 + 5, r.y0 + 20);
          }
        }
      }
    }

    ctx.strokeStyle = isLight ? 'rgba(0, 0, 0, 0.28)' : 'rgba(255, 255, 255, 0.22)';
    ctx.lineWidth = 1;
    for (const b of branchBoxes) {
      ctx.strokeRect(b.x0 + 0.5, b.y0 + 0.5, b.w - 1, b.h - 1);
    }
  }, [rects, branchBoxes, canvasSize, shadingMode, sizeMetric, theme]);

  // Overlay Canvas Layer: theme-aware search dim & dual-stroke hover/selection borders
  const drawOverlay = useCallback(
    (hovered: RenderRect | null) => {
      const canvas = overlayCanvasRef.current;
      if (!canvas || canvasSize.width <= 0 || canvasSize.height <= 0) return;
      const ctx = canvas.getContext('2d');
      if (!ctx) return;

      const { width, height } = canvasSize;
      const dpr = window.devicePixelRatio || 1;

      if (canvas.width !== width * dpr || canvas.height !== height * dpr) {
        canvas.width = width * dpr;
        canvas.height = height * dpr;
        canvas.style.width = `${width}px`;
        canvas.style.height = `${height}px`;
      }

      ctx.resetTransform();
      ctx.scale(dpr, dpr);
      ctx.clearRect(0, 0, width, height);

      const isLight = theme === 'light';
      const accent = isLight ? '#2d6a4f' : '#74c69d';

      if (matchingRects) {
        ctx.fillStyle = isLight ? 'rgba(244, 244, 245, 0.78)' : 'rgba(10, 10, 12, 0.78)';
        ctx.fillRect(0, 0, width, height);
        ctx.strokeStyle = isLight ? '#b45309' : '#fbbf24';
        ctx.lineWidth = 1.5;
        for (let i = 0; i < matchingRects.length; i++) {
          const r = matchingRects[i];
          ctx.clearRect(r.x0, r.y0, r.w, r.h);
          if (r.w > 2 && r.h > 2) {
            ctx.strokeRect(r.x0 + 0.75, r.y0 + 0.75, Math.max(1, r.w - 1.5), Math.max(1, r.h - 1.5));
          }
        }
      }

      const drawDualRect = (r: RenderRect, innerColor: string, outerW: number, innerW: number) => {
        const w = Math.max(1, r.w - 1);
        const h = Math.max(1, r.h - 1);
        ctx.strokeStyle = '#0f0f10';
        ctx.lineWidth = outerW;
        ctx.strokeRect(r.x0 + 0.5, r.y0 + 0.5, w, h);
        ctx.strokeStyle = innerColor;
        ctx.lineWidth = innerW;
        ctx.strokeRect(r.x0 + 0.5, r.y0 + 0.5, w, h);
      };

      if (hovered) {
        if (hovered.drillTarget) {
          const branch = branchBoxes.find((b) => b.node === hovered.drillTarget);
          if (branch) {
            ctx.strokeStyle = isLight ? 'rgba(15, 15, 16, 0.45)' : 'rgba(255, 255, 255, 0.45)';
            ctx.lineWidth = 1.5;
            ctx.strokeRect(branch.x0 + 0.5, branch.y0 + 0.5, branch.w - 1, branch.h - 1);
          }
        }
        drawDualRect(hovered, '#ffffff', 3, 1.5);
      }

      if (selectedRect) {
        drawDualRect(selectedRect, accent, 3.5, 2);
      }
    },
    [matchingRects, selectedRect, branchBoxes, canvasSize, theme],
  );

  useEffect(() => {
    drawOverlay(hoveredRef.current);
  }, [drawOverlay]);

  const updateTooltipDom = useCallback(
    (hit: RenderRect) => {
      if (ttNameRef.current) ttNameRef.current.textContent = hit.node.name;
      if (ttPathLabelRef.current) {
        ttPathLabelRef.current.textContent = hit.node.is_aggregate ? 'In folder' : 'Path';
      }
      if (ttPathValRef.current) {
        ttPathValRef.current.textContent = hit.node.is_aggregate
          ? aggregateParentPath(hit.node.path)
          : hit.node.path;
      }
      if (ttSizeRef.current) ttSizeRef.current.textContent = formatBytes(hit.node.size);
      if (ttAllocRef.current) {
        ttAllocRef.current.textContent = formatBytes(hit.node.allocated ?? hit.node.size);
      }
      if (hit.node.is_aggregate) {
        if (ttExtraLabel1Ref.current) ttExtraLabel1Ref.current.textContent = 'Contents';
        if (ttExtraVal1Ref.current) {
          ttExtraVal1Ref.current.className = '';
          ttExtraVal1Ref.current.textContent = 'Grouped small items';
        }
        if (ttExtraRow2Ref.current) ttExtraRow2Ref.current.style.display = 'none';
        if (ttExtraRow3Ref.current) ttExtraRow3Ref.current.style.display = 'none';
      } else {
        if (ttExtraLabel1Ref.current) ttExtraLabel1Ref.current.textContent = 'Type';
        if (ttExtraVal1Ref.current) {
          ttExtraVal1Ref.current.className = 'mono';
          ttExtraVal1Ref.current.textContent = hit.node.is_dir
            ? `Folder · ${(hit.node.files || 0).toLocaleString()} files`
            : hit.node.ext || '[no extension]';
        }
        if (ttExtraRow2Ref.current) {
          if (colorBy === 'class' && !hit.node.is_dir) {
            ttExtraRow2Ref.current.style.display = '';
            if (ttExtraLabel2Ref.current) ttExtraLabel2Ref.current.textContent = 'Class';
            if (ttExtraVal2Ref.current) ttExtraVal2Ref.current.textContent = getFileClass(hit.node);
          } else {
            ttExtraRow2Ref.current.style.display = 'none';
          }
        }
        if (ttExtraRow3Ref.current) {
          ttExtraRow3Ref.current.style.display = '';
          if (ttExtraVal3Ref.current) {
            ttExtraVal3Ref.current.textContent = hit.node.mtime
              ? new Date(hit.node.mtime * 1000).toLocaleString()
              : '—';
          }
        }
      }
    },
    [colorBy],
  );

  const handleMouseMove = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const hit = hitTestClientPoint(e.clientX, e.clientY);

    if (hit !== hoveredRef.current) {
      hoveredRef.current = hit;
      drawOverlay(hit);
      if (hit) {
        updateTooltipDom(hit);
      }
    }

    if (tooltipRef.current) {
      if (hit && !contextMenu) {
        const ttW = tooltipRef.current.offsetWidth || 380;
        const ttH = tooltipRef.current.offsetHeight || 160;
        const rawX = e.clientX + 14;
        const rawY = e.clientY + 14;
        const tx =
          rawX + ttW > window.innerWidth - 8
            ? Math.max(8, e.clientX - ttW - 14)
            : Math.max(8, rawX);
        const ty =
          rawY + ttH > window.innerHeight - 8
            ? Math.max(8, e.clientY - ttH - 14)
            : Math.max(8, rawY);
        tooltipRef.current.style.transform = `translate3d(${tx}px, ${ty}px, 0)`;
        tooltipRef.current.style.opacity = '1';
      } else {
        tooltipRef.current.style.opacity = '0';
      }
    }
  };

  const handleMouseLeave = () => {
    if (hoveredRef.current !== null) {
      hoveredRef.current = null;
      drawOverlay(null);
    }
    if (tooltipRef.current) {
      tooltipRef.current.style.opacity = '0';
    }
  };

  const handleClick = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const hit = hitTestClientPoint(e.clientX, e.clientY);
    if (hit) {
      setSelectedRect(hit);
    }
  };

  const handleDoubleClick = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const hit = hitTestClientPoint(e.clientX, e.clientY);
    if (!hit) return;
    const nextTarget = e.shiftKey ? hit.parentDir : hit.drillTarget;
    if (nextTarget && nextTarget !== currentZoomNode) {
      zoomTo(nextTarget);
    }
  };

  const doReveal = useCallback(
    (path: string) => {
      if (onRevealPath) {
        onRevealPath(path);
      } else {
        void revealPath(path);
      }
    },
    [onRevealPath],
  );

  const doCopy = useCallback(
    (path: string) => {
      if (onCopyPath) {
        onCopyPath(path);
      } else {
        navigator.clipboard?.writeText(path);
      }
    },
    [onCopyPath],
  );

  const openMenuForNode = useCallback(
    (node: FileNode, parentDir: FileNode | null, x: number, y: number) => {
      if (tooltipRef.current) tooltipRef.current.style.opacity = '0';
      const mod = isMacPlatform() ? '⌘' : 'Ctrl+';
      const items: ContextMenuItem[] = [];
      const zoomTarget = node.is_dir ? node : parentDir;

      if (zoomTarget && zoomTarget !== currentZoomNode) {
        items.push({
          id: 'zoom-in',
          label: node.is_dir ? 'Zoom In' : 'Zoom to Folder',
          icon: <Folder size={14} strokeWidth={1.5} />,
          shortcut: node.is_dir ? '⏎' : undefined,
          onSelect: () => zoomTo(zoomTarget),
        });
      }
      if (canUp && node === currentZoomNode) {
        items.push({
          id: 'zoom-out',
          label: 'Zoom Out',
          icon: <ArrowUp size={14} strokeWidth={1.5} />,
          shortcut: '⌫',
          onSelect: goUp,
        });
      }
      if (onOpenInSunburst) {
        const sunburstTarget = node.is_dir ? node.path : parentDir?.path || currentZoomNode?.path;
        if (sunburstTarget) {
          items.push({
            id: 'open-sunburst',
            label: 'Open in Sunburst',
            icon: <Disc size={14} strokeWidth={1.5} />,
            onSelect: () => onOpenInSunburst(sunburstTarget),
          });
        }
      }
      if (!node.is_dir && product?.can_quick_look && onQuickLook) {
        items.push({
          id: 'quick-look',
          label: 'Quick Look',
          icon: <Eye size={14} strokeWidth={1.5} />,
          shortcut: 'Space',
          separatorBefore: items.length > 0,
          onSelect: () => onQuickLook(node.path),
        });
      }
      if (product?.can_reveal_in_os) {
        items.push({
          id: 'reveal',
          label: product.reveal_label,
          icon: <ExternalLink size={14} strokeWidth={1.5} />,
          separatorBefore: items.length > 0 && !(!node.is_dir && product?.can_quick_look && onQuickLook),
          onSelect: () => doReveal(node.path),
        });
      }
      if (product?.can_open_terminal && onOpenInTerminal) {
        items.push({
          id: 'open-terminal',
          label: 'Open in Terminal',
          icon: <Terminal size={14} strokeWidth={1.5} />,
          onSelect: () => onOpenInTerminal(node.path),
        });
      }
      items.push({
        id: 'copy-path',
        label: 'Copy Path',
        icon: <Copy size={14} strokeWidth={1.5} />,
        shortcut: `${mod}C`,
        separatorBefore: !product?.can_reveal_in_os && !product?.can_open_terminal && items.length > 0,
        onSelect: () => doCopy(node.path),
      });
      if (onToggleCollect && node !== rootNode) {
        const isCollected = Boolean(collectedPaths?.has(node.path));
        items.push({
          id: 'collect',
          label: isCollected ? 'Unstage from Collector' : 'Stage in Collector',
          icon: isCollected ? <Check size={14} strokeWidth={1.5} /> : <Plus size={14} strokeWidth={1.5} />,
          separatorBefore: true,
          onSelect: () =>
            onToggleCollect({
              path: node.path,
              name: node.name,
              size: node.size,
              is_dir: node.is_dir,
            }),
        });
      }
      if (onFindDuplicates) {
        const scope = node.is_dir ? node.path : parentDir?.path || currentZoomNode?.path;
        if (scope) {
          items.push({
            id: 'find-dupes',
            label: 'Find Duplicates Here',
            icon: <Search size={14} strokeWidth={1.5} />,
            onSelect: () => onFindDuplicates(scope),
          });
        }
      }

      setContextMenu({ x, y, title: node.name, items });
    },
    [
      canUp,
      collectedPaths,
      currentZoomNode,
      doCopy,
      doReveal,
      goUp,
      onFindDuplicates,
      onOpenInSunburst,
      onOpenInTerminal,
      onQuickLook,
      onToggleCollect,
      product?.can_open_terminal,
      product?.can_quick_look,
      product?.can_reveal_in_os,
      product?.reveal_label,
      rootNode,
      zoomTo,
    ],
  );

  const handleContextMenu = (e: React.MouseEvent<HTMLCanvasElement>) => {
    e.preventDefault();
    const hit = hitTestClientPoint(e.clientX, e.clientY);
    if (hit) {
      if (hit.node.is_aggregate) {
        const parentNode = hit.parentDir || currentZoomNode;
        if (parentNode) {
          openMenuForNode(parentNode, null, e.clientX, e.clientY);
        }
        return;
      }
      setSelectedRect(hit);
      openMenuForNode(hit.node, hit.parentDir, e.clientX, e.clientY);
      return;
    }

    const canvas = overlayCanvasRef.current;
    if (canvas) {
      const bounds = canvas.getBoundingClientRect();
      const x = e.clientX - bounds.left;
      const y = e.clientY - bounds.top;
      for (let i = branchBoxes.length - 1; i >= 0; i--) {
        const b = branchBoxes[i];
        if (x >= b.x0 && x <= b.x0 + b.w && y >= b.y0 && y <= b.y0 + b.h) {
          openMenuForNode(b.node, currentZoomNode, e.clientX, e.clientY);
          return;
        }
      }
    }
    if (currentZoomNode) {
      openMenuForNode(currentZoomNode, null, e.clientX, e.clientY);
    }
  };

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (contextMenu || document.querySelector('dialog[open]')) return;
      if (document.activeElement === searchInputRef.current) {
        if (e.key === 'Escape') {
          setSearchQuery('');
          searchInputRef.current?.blur();
        }
        return;
      }
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') {
        return;
      }
      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'c') {
        const sel = window.getSelection?.();
        if (sel && sel.toString().length > 0) return;
        const target = selectedRect && !selectedRect.node.is_aggregate ? selectedRect.node : currentZoomNode;
        if (target) {
          e.preventDefault();
          doCopy(target.path);
        }
        return;
      }
      if (e.key === ' ' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        if (
          selectedRect &&
          !selectedRect.node.is_aggregate &&
          !selectedRect.node.is_dir &&
          product?.can_quick_look &&
          onQuickLook
        ) {
          e.preventDefault();
          onQuickLook(selectedRect.node.path);
        }
        return;
      }
      if (e.key === 'Enter' && selectedRect && !selectedRect.node.is_aggregate) {
        const nextTarget = selectedRect.node.is_dir ? selectedRect.node : selectedRect.parentDir;
        if (nextTarget && nextTarget !== currentZoomNode) {
          e.preventDefault();
          zoomTo(nextTarget);
        }
        return;
      }
      if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
        const target = selectedRect && !selectedRect.node.is_aggregate ? selectedRect.node : currentZoomNode;
        if (target) {
          e.preventDefault();
          openMenuForNode(
            target,
            selectedRect?.parentDir || null,
            Math.round(window.innerWidth * 0.5),
            Math.round(window.innerHeight * 0.45),
          );
        }
        return;
      }
      if (e.key === 'Escape') {
        if (searchQuery) {
          e.preventDefault();
          setSearchQuery('');
        } else if (selectedRect) {
          e.preventDefault();
          setSelectedRect(null);
        } else if (canUp) {
          e.preventDefault();
          goUp();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [
    canUp,
    contextMenu,
    currentZoomNode,
    doCopy,
    goUp,
    onQuickLook,
    openMenuForNode,
    product?.can_quick_look,
    searchQuery,
    selectedRect,
    zoomTo,
  ]);

  if (!rootNode) {
    return (
      <div className="empty-state">
        <Grid2x2 size={24} strokeWidth={1.5} aria-hidden="true" />
        <div className="empty-state-title">No scan loaded</div>
      </div>
    );
  }

  const isHydratingCurrent = Boolean(currentZoomNode && hydratingPaths?.has(currentZoomNode.path));

  return (
    <div className="treemap-view-wrapper">
      <div className="treemap-bar">
        <div className="treemap-nav-left">
          <div className="nav-history-group" role="group" aria-label="Folder navigation">
            <button
              type="button"
              className="nav-icon-btn"
              disabled={!canBack}
              onClick={back}
              aria-label="Back"
              title="Back"
            >
              <ArrowLeft size={14} strokeWidth={1.5} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="nav-icon-btn"
              disabled={!canForward}
              onClick={forward}
              aria-label="Forward"
              title="Forward"
            >
              <ArrowRight size={14} strokeWidth={1.5} aria-hidden="true" />
            </button>
            <button
              type="button"
              className="nav-icon-btn"
              disabled={!canUp}
              onClick={goUp}
              aria-label="Up one folder"
              title="Up"
            >
              <ArrowUp size={14} strokeWidth={1.5} aria-hidden="true" />
            </button>
          </div>

          <div ref={breadcrumbsRef} className="breadcrumbs" aria-label="Folder breadcrumbs">
            {breadcrumbs.map((crumb, idx) => (
              <React.Fragment key={crumb.path}>
                {idx > 0 && (
                  <span className="crumb-sep" aria-hidden="true">
                    <ChevronRight size={12} strokeWidth={1.5} />
                  </span>
                )}
                <button
                  type="button"
                  className={`crumb-btn ${idx === breadcrumbs.length - 1 ? 'active' : ''}`}
                  onClick={() => idx < breadcrumbs.length - 1 && zoomTo(crumb)}
                  title={crumb.path}
                >
                  {crumb.name || crumb.path}
                </button>
              </React.Fragment>
            ))}
            {currentZoomNode && (
              <span className="zoom-meta tabular">
                · {formatBytes(nodeSizeForMetric(currentZoomNode, sizeMetric))} · {(currentZoomNode.files || 0).toLocaleString()} files
              </span>
            )}
            {isHydratingCurrent && (
              <span className="hydrating-pill" role="status">
                Loading…
              </span>
            )}
          </div>
        </div>

        <div className="treemap-bar-actions">
          {normalizedQuery && (
            <span className="match-count tabular">
              {matchCount.toLocaleString()} {matchCount === 1 ? 'match' : 'matches'}
            </span>
          )}
          <input
            ref={searchInputRef}
            type="search"
            data-view-search
            className="dsm-input dsm-search-sm"
            placeholder="Filter"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            aria-label="Filter treemap"
          />

          {onSizeMetricChange && (
            <div className="seg-control" role="group" aria-label="Size metric">
              <button
                type="button"
                className={`seg-btn ${sizeMetric === 'logical' ? 'active' : ''}`}
                aria-pressed={sizeMetric === 'logical'}
                onClick={() => onSizeMetricChange('logical')}
              >
                Logical
              </button>
              <button
                type="button"
                className={`seg-btn ${sizeMetric === 'allocated' ? 'active' : ''}`}
                aria-pressed={sizeMetric === 'allocated'}
                onClick={() => onSizeMetricChange('allocated')}
              >
                On disk
              </button>
            </div>
          )}

          <div className="seg-control" role="group" aria-label="Shading mode">
            <button
              type="button"
              className={`seg-btn ${shadingMode === 'cushion' ? 'active' : ''}`}
              onClick={() => onShadingChange('cushion')}
            >
              Cushion
            </button>
            <button
              type="button"
              className={`seg-btn ${shadingMode === 'flat' ? 'active' : ''}`}
              onClick={() => onShadingChange('flat')}
            >
              Flat
            </button>
          </div>

          <select
            className="dsm-select dsm-select-sm"
            value={colorBy}
            onChange={(e) => onColorByChange(e.target.value as TreemapColorBy)}
            aria-label="Color treemap by"
          >
            <option value="extension">Extension</option>
            <option value="class">File class</option>
            <option value="folder">Branch</option>
            <option value="depth">Depth</option>
          </select>
        </div>
      </div>

      <div className="treemap-canvas-container" ref={containerRef}>
        <canvas ref={baseCanvasRef} className="treemap-canvas-layer" />
        <canvas
          ref={overlayCanvasRef}
          className="treemap-canvas-layer"
          onMouseMove={handleMouseMove}
          onMouseLeave={handleMouseLeave}
          onClick={handleClick}
          onDoubleClick={handleDoubleClick}
          onContextMenu={handleContextMenu}
        />

        <div
          ref={tooltipRef}
          className="treemap-tooltip"
          style={{ left: 0, top: 0, opacity: 0, willChange: 'transform' }}
        >
          <div ref={ttNameRef} className="tt-name" />
          <div className="tt-row">
            <span ref={ttPathLabelRef}>Path</span>
            <strong ref={ttPathValRef} className="mono" />
          </div>
          <div className="tt-row">
            <span>Logical</span>
            <strong ref={ttSizeRef} className="tabular" />
          </div>
          <div className="tt-row">
            <span>On disk</span>
            <strong ref={ttAllocRef} className="tabular" />
          </div>
          <div className="tt-row">
            <span ref={ttExtraLabel1Ref}>Type</span>
            <strong ref={ttExtraVal1Ref} className="mono" />
          </div>
          <div ref={ttExtraRow2Ref} className="tt-row" style={{ display: 'none' }}>
            <span ref={ttExtraLabel2Ref}>Class</span>
            <strong ref={ttExtraVal2Ref} />
          </div>
          <div ref={ttExtraRow3Ref} className="tt-row">
            <span>Modified</span>
            <strong ref={ttExtraVal3Ref} className="tabular" />
          </div>
        </div>
      </div>

      <div className="treemap-footer">
        {selectedRect && !selectedRect.node.is_aggregate ? (
          <>
            <span className="treemap-footer-path">
              <strong className="mono">{selectedRect.node.path}</strong>
              {' · '}
              <span className="tabular">
                {formatBytes(nodeSizeForMetric(selectedRect.node, sizeMetric))}
              </span>
            </span>
            <div className="treemap-footer-end">
              <button
                type="button"
                className="row-menu-btn"
                aria-haspopup="menu"
                aria-label={`Actions for ${selectedRect.node.name}`}
                title="Actions"
                onClick={(e) => {
                  const rect = e.currentTarget.getBoundingClientRect();
                  openMenuForNode(selectedRect.node, selectedRect.parentDir, rect.right - 220, rect.top - 200);
                }}
              >
                <MoreHorizontal size={14} strokeWidth={1.5} aria-hidden="true" />
              </button>
            </div>
          </>
        ) : (
          <>
            <span className="treemap-footer-path">
              <span className="mono">{currentZoomNode?.path}</span>
              {' · '}
              <span className="tabular">{rects.length.toLocaleString()} tiles</span>
            </span>
            {currentZoomNode && (
              <div className="treemap-footer-end">
                <button
                  type="button"
                  className="row-menu-btn"
                  aria-haspopup="menu"
                  aria-label={`Actions for ${currentZoomNode.name}`}
                  title="Actions"
                  onClick={(e) => {
                    const rect = e.currentTarget.getBoundingClientRect();
                    openMenuForNode(currentZoomNode, null, rect.right - 220, rect.top - 200);
                  }}
                >
                  <MoreHorizontal size={14} strokeWidth={1.5} aria-hidden="true" />
                </button>
              </div>
            )}
          </>
        )}
      </div>

      <ContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
    </div>
  );
};
