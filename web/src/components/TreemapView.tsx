import React, { useRef, useEffect, useState, useMemo, useCallback, useDeferredValue } from 'react';
import { ArrowUp, Check, ChevronRight, Copy, Disc, ExternalLink, Folder, Grid2x2, MoreHorizontal, Plus, Search } from 'lucide-react';
import { CollectedItem, FileNode, ProductProfile, SizeMetric, TreemapColorBy } from '../types';
import { formatBytes, getExtensionColor, getFileClass, getFileClassColor, revealPath } from '../api/client';
import { computeSquarifiedTreemap, type TreemapBranchBox } from './treemapLayout';
import { nodeSizeForMetric } from './sunburstLayout';
import { findNodeByPath } from '../utils/treeOps';
import { ContextMenu, isMacPlatform, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

interface TreemapViewProps {
  rootNode: FileNode | null;
  product?: ProductProfile;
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

export const TreemapView: React.FC<TreemapViewProps> = ({
  rootNode,
  product,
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
  onCopyPath,
  hydratingPaths,
  collectedPaths,
  onToggleCollect,
}) => {
  const baseCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const overlayCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const containerRef = useRef<HTMLDivElement | null>(null);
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
  const [zoomPath, setZoomPath] = useState<string | null>(focusPath || rootNode?.path || null);
  const [selectedRect, setSelectedRect] = useState<RenderRect | null>(null);
  const [searchQuery, setSearchQuery] = useState('');
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  const currentZoomNode = useMemo(() => {
    if (!rootNode) return null;
    if (zoomPath) {
      const found = findNodeByPath(rootNode, zoomPath);
      if (found) return found;
    }
    return rootNode;
  }, [rootNode, zoomPath]);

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
    const targetPath = focusPath || rootNode?.path || null;
    setZoomPath((prev) => {
      if (focusPath) return focusPath;
      if (prev && rootNode && findNodeByPath(rootNode, prev)) return prev;
      return targetPath;
    });
    hoveredRef.current = null;
    if (tooltipRef.current) {
      tooltipRef.current.style.opacity = '0';
    }
    setSelectedRect(null);
  }, [rootNode, focusPath]);

  useEffect(() => {
    if (currentZoomNode?.path) {
      onActiveFolderChange?.(currentZoomNode.path);
    }
  }, [currentZoomNode?.path, onActiveFolderChange]);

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

  // Compute zero-dependency Squarified layout + O(1) 32x32 spatial hit-test grid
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

  // Base Canvas Layer: 2-axis parabolic pillow cushion shading.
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

    for (let i = 0; i < rects.length; i++) {
      const r = rects[i];
      ctx.fillStyle = r.color;
      ctx.fillRect(r.x0, r.y0, r.w, r.h);

      if (isCushion && r.w > 7 && r.h > 7) {
        const vGrad = ctx.createLinearGradient(r.x0, r.y0, r.x0, r.y1);
        vGrad.addColorStop(0, 'rgba(255, 255, 255, 0.34)');
        vGrad.addColorStop(0.18, 'rgba(255, 255, 255, 0.08)');
        vGrad.addColorStop(0.68, 'rgba(0, 0, 0, 0.06)');
        vGrad.addColorStop(1, 'rgba(0, 0, 0, 0.42)');
        ctx.fillStyle = vGrad;
        ctx.fillRect(r.x0, r.y0, r.w, r.h);

        const hGrad = ctx.createLinearGradient(r.x0, r.y0, r.x1, r.y0);
        hGrad.addColorStop(0, 'rgba(255, 255, 255, 0.24)');
        hGrad.addColorStop(0.2, 'rgba(255, 255, 255, 0.04)');
        hGrad.addColorStop(0.74, 'rgba(0, 0, 0, 0.05)');
        hGrad.addColorStop(1, 'rgba(0, 0, 0, 0.36)');
        ctx.fillStyle = hGrad;
        ctx.fillRect(r.x0, r.y0, r.w, r.h);
      }

      if (r.w > 2 && r.h > 2) {
        ctx.strokeStyle = 'rgba(0, 0, 0, 0.48)';
        ctx.lineWidth = 0.75;
        ctx.strokeRect(r.x0 + 0.375, r.y0 + 0.375, r.w - 0.75, r.h - 0.75);
      }

      if (r.w >= 68 && r.h >= 22) {
        ctx.save();
        ctx.beginPath();
        ctx.rect(r.x0 + 4, r.y0 + 3, r.w - 8, r.h - 6);
        ctx.clip();
        ctx.font = '500 11px -apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", sans-serif';
        ctx.textBaseline = 'top';
        ctx.fillStyle = 'rgba(0, 0, 0, 0.65)';
        ctx.fillText(r.node.name, r.x0 + 6, r.y0 + 6);
        ctx.fillStyle = 'rgba(255, 255, 255, 0.95)';
        ctx.fillText(r.node.name, r.x0 + 5, r.y0 + 5);
        if (r.h >= 38 && r.w >= 88) {
          const tileBytes = formatBytes(nodeSizeForMetric(r.node, sizeMetric));
          ctx.font = '400 10px ui-monospace, SFMono-Regular, Menlo, monospace';
          ctx.fillStyle = 'rgba(0, 0, 0, 0.5)';
          ctx.fillText(tileBytes, r.x0 + 6, r.y0 + 21);
          ctx.fillStyle = 'rgba(255, 255, 255, 0.84)';
          ctx.fillText(tileBytes, r.x0 + 5, r.y0 + 20);
        }
        ctx.restore();
      }
    }

    ctx.strokeStyle = 'rgba(255, 255, 255, 0.18)';
    ctx.lineWidth = 1;
    for (const b of branchBoxes) {
      ctx.strokeRect(b.x0 + 0.5, b.y0 + 0.5, b.w - 1, b.h - 1);
    }
  }, [rects, branchBoxes, canvasSize, shadingMode, sizeMetric]);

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

      if (matchingRects) {
        ctx.fillStyle = 'rgba(10, 10, 12, 0.78)';
        ctx.fillRect(0, 0, width, height);
        ctx.strokeStyle = '#fbbf24';
        ctx.lineWidth = 1.5;
        for (let i = 0; i < matchingRects.length; i++) {
          const r = matchingRects[i];
          ctx.clearRect(r.x0, r.y0, r.w, r.h);
          if (r.w > 2 && r.h > 2) {
            ctx.strokeRect(r.x0 + 0.75, r.y0 + 0.75, Math.max(1, r.w - 1.5), Math.max(1, r.h - 1.5));
          }
        }
      }

      if (hovered) {
        if (hovered.drillTarget) {
          const branch = branchBoxes.find((b) => b.node === hovered.drillTarget);
          if (branch) {
            ctx.strokeStyle = 'rgba(255, 255, 255, 0.45)';
            ctx.lineWidth = 1.5;
            ctx.strokeRect(branch.x0 + 0.5, branch.y0 + 0.5, branch.w - 1, branch.h - 1);
          }
        }
        ctx.strokeStyle = '#ffffff';
        ctx.lineWidth = 2;
        ctx.strokeRect(
          hovered.x0 + 0.5,
          hovered.y0 + 0.5,
          Math.max(1, hovered.w - 1),
          Math.max(1, hovered.h - 1),
        );
      }

      if (selectedRect) {
        ctx.strokeStyle = '#74c69d';
        ctx.lineWidth = 2.5;
        ctx.strokeRect(
          selectedRect.x0 + 0.5,
          selectedRect.y0 + 0.5,
          Math.max(1, selectedRect.w - 1),
          Math.max(1, selectedRect.h - 1),
        );
      }
    },
    [matchingRects, selectedRect, branchBoxes, canvasSize],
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
          ttExtraVal1Ref.current.textContent = 'Grouped: too small to draw at this zoom';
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
            ttExtraVal3Ref.current.textContent = new Date(hit.node.mtime * 1000).toLocaleString();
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

  const zoomToNode = useCallback(
    (target: FileNode | null) => {
      if (!target) return;
      if (target.is_dir && target.truncated && onExpandTruncated) {
        onExpandTruncated(target.path);
      }
      setZoomPath(target.path);
      hoveredRef.current = null;
      if (tooltipRef.current) {
        tooltipRef.current.style.opacity = '0';
      }
      setSelectedRect(null);
    },
    [onExpandTruncated],
  );

  const handleDoubleClick = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const hit = hitTestClientPoint(e.clientX, e.clientY);
    if (!hit) return;
    const nextTarget = e.shiftKey ? hit.parentDir : hit.drillTarget;
    if (nextTarget && nextTarget !== currentZoomNode) {
      zoomToNode(nextTarget);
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

  // Path-guided descent: O(depth x siblings)
  const breadcrumbs = useMemo(() => {
    if (!rootNode || !currentZoomNode) return [];
    const chain: FileNode[] = [rootNode];
    const target = currentZoomNode.path;
    let cur = rootNode;
    while (cur !== currentZoomNode && cur.children) {
      const next = cur.children.find(
        (c) =>
          c.is_dir &&
          (c === currentZoomNode ||
            target === c.path ||
            target.startsWith(`${c.path}/`) ||
            target.startsWith(`${c.path}\\`)),
      );
      if (!next) break;
      chain.push(next);
      cur = next;
    }
    return chain;
  }, [rootNode, currentZoomNode]);

  const navigateParent = useCallback(() => {
    if (breadcrumbs.length >= 2) {
      zoomToNode(breadcrumbs[breadcrumbs.length - 2]);
    }
  }, [breadcrumbs, zoomToNode]);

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
          onSelect: () => zoomToNode(zoomTarget),
        });
      }
      if (breadcrumbs.length >= 2 && node === currentZoomNode) {
        items.push({
          id: 'zoom-out',
          label: 'Zoom Out',
          icon: <ArrowUp size={14} strokeWidth={1.5} />,
          shortcut: '⌫',
          onSelect: navigateParent,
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
      if (product?.can_reveal_in_os) {
        items.push({
          id: 'reveal',
          label: product.reveal_label,
          icon: <ExternalLink size={14} strokeWidth={1.5} />,
          separatorBefore: items.length > 0,
          onSelect: () => doReveal(node.path),
        });
      }
      items.push({
        id: 'copy-path',
        label: 'Copy Path',
        icon: <Copy size={14} strokeWidth={1.5} />,
        shortcut: `${mod}C`,
        separatorBefore: !product?.can_reveal_in_os && items.length > 0,
        onSelect: () => doCopy(node.path),
      });
      if (onToggleCollect && node !== rootNode) {
        const isCollected = Boolean(collectedPaths?.has(node.path));
        items.push({
          id: 'collect',
          label: isCollected ? 'Unstage from Collector' : 'Stage in Collector',
          icon: isCollected ? <Check size={14} strokeWidth={1.75} /> : <Plus size={14} strokeWidth={1.75} />,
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
      breadcrumbs.length,
      collectedPaths,
      currentZoomNode,
      doCopy,
      doReveal,
      navigateParent,
      onFindDuplicates,
      onOpenInSunburst,
      onToggleCollect,
      product?.can_reveal_in_os,
      product?.reveal_label,
      rootNode,
      zoomToNode,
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

    // Fallback: right-click on folder header or background targets the deepest containing branch box.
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
      if (e.key === 'Enter' && selectedRect && !selectedRect.node.is_aggregate) {
        const nextTarget = selectedRect.node.is_dir ? selectedRect.node : selectedRect.parentDir;
        if (nextTarget && nextTarget !== currentZoomNode) {
          e.preventDefault();
          zoomToNode(nextTarget);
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
      if (e.key === 'Backspace' || (e.altKey && e.key === 'ArrowUp')) {
        e.preventDefault();
        navigateParent();
      } else if (e.key === 'Escape') {
        setSelectedRect(null);
        setSearchQuery('');
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [contextMenu, currentZoomNode, doCopy, navigateParent, openMenuForNode, selectedRect, zoomToNode]);

  if (!rootNode) {
    return (
      <div className="empty-state">
        <Grid2x2 size={28} strokeWidth={1.5} />
        <div className="empty-state-title">No scan loaded</div>
        <div className="empty-state-desc">
          Select a volume or folder path in the toolbar and click Scan to generate a treemap.
        </div>
      </div>
    );
  }

  const isHydratingCurrent = Boolean(currentZoomNode && hydratingPaths?.has(currentZoomNode.path));

  return (
    <div className="treemap-view-wrapper">
      <div className="treemap-bar">
        <div className="breadcrumbs" aria-label="Folder breadcrumbs">
          {breadcrumbs.map((crumb, idx) => (
            <React.Fragment key={crumb.path}>
              {idx > 0 && (
                <span className="crumb-sep" aria-hidden="true">
                  <ChevronRight size={14} strokeWidth={1.5} />
                </span>
              )}
              <button
                type="button"
                className={`crumb-btn ${idx === breadcrumbs.length - 1 ? 'active' : ''}`}
                onClick={() => idx < breadcrumbs.length - 1 && zoomToNode(crumb)}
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
              Loading folder…
            </span>
          )}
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
            placeholder="Filter view"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            aria-label="Highlight matching files in treemap"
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
            <option value="extension">By extension</option>
            <option value="class">By file class</option>
            <option value="folder">By branch</option>
            <option value="depth">By depth</option>
          </select>

          <button
            type="button"
            className="dsm-btn dsm-btn-sm"
            disabled={breadcrumbs.length < 2}
            onClick={navigateParent}
          >
            <ArrowUp size={14} strokeWidth={1.5} />
            <span>Up</span>
          </button>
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
            <span>Logical size</span>
            <strong ref={ttSizeRef} className="tabular" />
          </div>
          <div className="tt-row">
            <span>Allocated</span>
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
                <MoreHorizontal size={16} strokeWidth={1.5} aria-hidden="true" />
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
                  title="Folder actions"
                  onClick={(e) => {
                    const rect = e.currentTarget.getBoundingClientRect();
                    openMenuForNode(currentZoomNode, null, rect.right - 220, rect.top - 200);
                  }}
                >
                  <MoreHorizontal size={16} strokeWidth={1.5} aria-hidden="true" />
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
