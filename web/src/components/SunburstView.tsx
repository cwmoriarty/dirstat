import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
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
  File,
  Folder,
  Grid2x2,
  MoreHorizontal,
  Plus,
  Search,
  Terminal,
} from 'lucide-react';
import type { CollectedItem, FileNode, ProductProfile, SizeMetric } from '../types';
import { formatBytes, getExtensionColor, revealPath } from '../api/client';
import {
  computeSunburstArcs,
  hitTestSunburstArc,
  nodeSizeForMetric,
  type SunburstArc,
} from './sunburstLayout';
import { useFolderNavigation } from '../hooks/useFolderNavigation';
import { ContextMenu, isMacPlatform, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

interface SunburstViewProps {
  rootNode: FileNode | null;
  product: ProductProfile;
  theme: 'dark' | 'light';
  focusPath?: string | null;
  sizeMetric?: SizeMetric;
  onSizeMetricChange?: (metric: SizeMetric) => void;
  collectedPaths: Set<string>;
  onToggleCollect: (item: CollectedItem) => void;
  onOpenInTreemap?: (path: string) => void;
  onFindDuplicates?: (path: string) => void;
  onActiveFolderChange?: (path: string) => void;
  onExpandTruncated?: (path: string) => Promise<void> | void;
  onRevealPath?: (path: string) => void;
  onOpenInTerminal?: (path: string) => void;
  onQuickLook?: (path: string) => void;
  onCopyPath?: (path: string) => void;
  hydratingPaths?: Set<string>;
}

const BRANCH_PALETTE_DARK = [
  '#40916c',
  '#52b788',
  '#2b9eb3',
  '#d9a441',
  '#d46b48',
  '#8f7ae6',
  '#d94885',
  '#5a7d9a',
  '#74c69d',
  '#a68a64',
];

const BRANCH_PALETTE_LIGHT = [
  '#2d6a4f',
  '#2b9eb3',
  '#d9a441',
  '#d46b48',
  '#8f7ae6',
  '#40916c',
  '#d94885',
  '#5a7d9a',
  '#52b788',
  '#a68a64',
];

function arcColor(arc: SunburstArc, theme: 'dark' | 'light'): string {
  if (arc.isOther) {
    return theme === 'light' ? '#cbd5e1' : '#2a2a2d';
  }
  if (!arc.node.is_dir && arc.node.ext) {
    return getExtensionColor(arc.node.ext);
  }
  const palette = theme === 'light' ? BRANCH_PALETTE_LIGHT : BRANCH_PALETTE_DARK;
  return palette[Math.max(0, arc.topBranchIndex) % palette.length];
}

function depthAlpha(depth: number): number {
  switch (depth) {
    case 1:
      return 0.96;
    case 2:
      return 0.82;
    case 3:
      return 0.68;
    default:
      return 0.54;
  }
}

function parentDirectoryOf(path: string): string | null {
  const cleaned = path.replace(/[\\/]+$/, '');
  const idx = Math.max(cleaned.lastIndexOf('/'), cleaned.lastIndexOf('\\'));
  if (idx < 0) return null;
  if (idx === 0) return '/';
  const parent = cleaned.slice(0, idx);
  return /^[a-zA-Z]:$/.test(parent) ? `${parent}\\` : parent;
}

function fitCanvasText(ctx: CanvasRenderingContext2D, text: string, maxWidth: number): string {
  if (maxWidth <= 0) return '';
  if (ctx.measureText(text).width <= maxWidth) return text;
  let lo = 0;
  let hi = text.length;
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (ctx.measureText(`${text.slice(0, mid)}…`).width <= maxWidth) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return lo > 0 ? `${text.slice(0, lo)}…` : '…';
}

export const SunburstView: React.FC<SunburstViewProps> = ({
  rootNode,
  product,
  theme,
  focusPath,
  sizeMetric = 'logical',
  onSizeMetricChange,
  collectedPaths,
  onToggleCollect,
  onOpenInTreemap,
  onFindDuplicates,
  onActiveFolderChange,
  onExpandTruncated,
  onRevealPath,
  onOpenInTerminal,
  onQuickLook,
  onCopyPath,
  hydratingPaths,
}) => {
  const [maxRings, setMaxRings] = useState<number>(4);
  const [selectedArc, setSelectedArc] = useState<SunburstArc | null>(null);
  const [activeHoverPath, setActiveHoverPath] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  const stageRef = useRef<HTMLDivElement>(null);
  const breadcrumbsRef = useRef<HTMLDivElement>(null);
  const baseCanvasRef = useRef<HTMLCanvasElement>(null);
  const overlayCanvasRef = useRef<HTMLCanvasElement>(null);
  const hoveredRef = useRef<SunburstArc | null>(null);
  const hoveredIdRef = useRef<string | null>(null);
  const hubHoverRef = useRef<boolean>(false);

  const ttRef = useRef<HTMLDivElement>(null);
  const ttNameRef = useRef<HTMLDivElement>(null);
  const ttPathRef = useRef<HTMLElement>(null);
  const ttSizeRef = useRef<HTMLElement>(null);
  const ttShareRef = useRef<HTMLElement>(null);

  const [size, setSize] = useState<{ width: number; height: number }>({ width: 520, height: 520 });

  const handleNavChange = useCallback(() => {
    setSelectedArc(null);
    setActiveHoverPath(null);
    hoveredRef.current = null;
    hoveredIdRef.current = null;
    if (ttRef.current) ttRef.current.style.opacity = '0';
  }, []);

  const {
    currentNode: zoomNode,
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

  useEffect(() => {
    if (zoomNode?.path) {
      onActiveFolderChange?.(zoomNode.path);
    }
  }, [zoomNode?.path, onActiveFolderChange]);

  // Auto-scroll breadcrumbs to the active folder on the right
  useEffect(() => {
    const el = breadcrumbsRef.current;
    if (el) {
      el.scrollLeft = el.scrollWidth;
    }
  }, [breadcrumbs]);

  useEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const obs = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (rect && rect.width > 0 && rect.height > 0) {
        setSize({ width: Math.floor(rect.width), height: Math.floor(rect.height) });
      }
    });
    obs.observe(el);
    return () => obs.disconnect();
  }, [rootNode]);

  const arcs = useMemo(
    () => computeSunburstArcs(zoomNode, maxRings, 0.012, sizeMetric),
    [zoomNode, maxRings, sizeMetric],
  );

  const arcByPath = useMemo(() => {
    const map = new Map<string, SunburstArc>();
    for (let i = 0; i < arcs.length; i++) {
      if (!arcs[i].isOther) {
        map.set(arcs[i].node.path, arcs[i]);
      }
    }
    return map;
  }, [arcs]);

  const rankedChildren = useMemo(() => {
    if (!zoomNode) return [];
    if (!zoomNode.is_dir || !zoomNode.children) return [zoomNode];
    return [...zoomNode.children]
      .filter((c) => nodeSizeForMetric(c, sizeMetric) > 0 && !c.is_aggregate)
      .sort((a, b) => nodeSizeForMetric(b, sizeMetric) - nodeSizeForMetric(a, sizeMetric))
      .slice(0, 120);
  }, [zoomNode, sizeMetric]);

  const geometry = useMemo(() => {
    const minSide = Math.max(160, Math.min(size.width, size.height));
    const cx = size.width / 2;
    const cy = size.height / 2;
    const outerR = Math.max(72, minSide * 0.455);
    const innerR = Math.max(40, outerR * 0.29);
    const ringWidth = (outerR - innerR) / maxRings;
    return { cx, cy, innerR, outerR, ringWidth };
  }, [size, maxRings]);

  const hitTestClientPoint = useCallback(
    (clientX: number, clientY: number): { onHub: boolean; arc: SunburstArc | null } => {
      const canvas = overlayCanvasRef.current;
      if (!canvas) return { onHub: false, arc: null };
      const rect = canvas.getBoundingClientRect();
      const dx = clientX - rect.left - geometry.cx;
      const dy = clientY - rect.top - geometry.cy;
      const dist = Math.hypot(dx, dy);
      const onHub = dist < geometry.innerR;
      const arc = onHub
        ? null
        : hitTestSunburstArc(arcs, dx, dy, geometry.innerR, geometry.outerR, maxRings);
      return { onHub, arc };
    },
    [arcs, geometry, maxRings],
  );

  const zoomMetricSize = zoomNode ? nodeSizeForMetric(zoomNode, sizeMetric) : 0;

  const drawBase = useCallback(() => {
    const canvas = baseCanvasRef.current;
    if (!canvas || !zoomNode) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.max(1, Math.floor(size.width * dpr));
    canvas.height = Math.max(1, Math.floor(size.height * dpr));
    canvas.style.width = `${size.width}px`;
    canvas.style.height = `${size.height}px`;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, size.width, size.height);

    const isLight = theme === 'light';
    const strokeBg = isLight ? '#f4f4f5' : '#0f0f10';
    const hubBg = isLight ? '#ffffff' : '#19191b';
    const hubBorder = isLight ? '#d4d4d8' : '#2a2a2d';
    const textPrimary = isLight ? '#171717' : '#ededed';
    const textMuted = isLight ? '#6e6e76' : '#8e8e94';

    const { cx, cy, innerR, outerR, ringWidth } = geometry;

    // Subtle perimeter guide ring
    ctx.beginPath();
    ctx.arc(cx, cy, outerR + 4, 0, Math.PI * 2);
    ctx.strokeStyle = isLight ? 'rgba(23,23,23,0.08)' : 'rgba(237,237,237,0.08)';
    ctx.lineWidth = 1;
    ctx.stroke();

    for (let i = 0; i < arcs.length; i++) {
      const arc = arcs[i];
      const r0 = innerR + (arc.depth - 1) * ringWidth + 1;
      const r1 = innerR + arc.depth * ringWidth - 1;
      if (r1 <= r0) continue;

      const a0 = arc.startAngle - Math.PI / 2;
      const a1 = arc.endAngle - Math.PI / 2;

      ctx.beginPath();
      ctx.arc(cx, cy, r1, a0, a1);
      ctx.arc(cx, cy, r0, a1, a0, true);
      ctx.closePath();

      ctx.globalAlpha = depthAlpha(arc.depth);
      ctx.fillStyle = arcColor(arc, theme);
      ctx.fill();

      const grad = ctx.createRadialGradient(cx, cy, r0, cx, cy, r1);
      grad.addColorStop(0, 'rgba(255,255,255,0.12)');
      grad.addColorStop(0.55, 'rgba(255,255,255,0.0)');
      grad.addColorStop(1, 'rgba(0,0,0,0.14)');
      ctx.globalAlpha = 1;
      ctx.fillStyle = grad;
      ctx.fill();

      ctx.strokeStyle = strokeBg;
      ctx.lineWidth = 1.25;
      ctx.stroke();

      const span = arc.endAngle - arc.startAngle;
      const rMid = (r0 + r1) / 2;
      const arcPx = span * rMid;
      if (!arc.isOther && arc.depth <= 2 && span >= 0.24 && arcPx >= 52 && ringWidth >= 26) {
        const midAngle = (a0 + a1) / 2;
        const lx = cx + Math.cos(midAngle) * rMid;
        const ly = cy + Math.sin(midAngle) * rMid;

        ctx.save();
        ctx.translate(lx, ly);
        let rot = midAngle + Math.PI / 2;
        if (midAngle > 0 && midAngle < Math.PI) {
          rot += Math.PI;
        }
        ctx.rotate(rot);
        ctx.fillStyle = '#ffffff';
        ctx.shadowColor = 'rgba(0,0,0,0.55)';
        ctx.shadowBlur = 3;
        ctx.font = '600 11px system-ui, -apple-system, sans-serif';
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        const label = fitCanvasText(ctx, arc.node.name, Math.max(24, arcPx - 14));
        ctx.fillText(label, 0, 0);
        ctx.restore();
      }
    }

    // Center hub: clean 2-line balanced display scaled dynamically to innerR
    ctx.beginPath();
    ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
    ctx.fillStyle = hubBg;
    ctx.fill();
    ctx.lineWidth = 1.5;
    ctx.strokeStyle = hubBorder;
    ctx.stroke();

    const valFont = Math.max(11, Math.min(15, Math.round(innerR * 0.24)));
    const nameFont = Math.max(9, Math.min(11, Math.round(innerR * 0.18)));
    const maxHubW = Math.max(44, (innerR - 10) * 1.78);

    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';

    ctx.fillStyle = textPrimary;
    ctx.font = `600 ${valFont}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.fillText(fitCanvasText(ctx, formatBytes(zoomMetricSize), maxHubW), cx, cy - nameFont * 0.7);

    ctx.fillStyle = textMuted;
    ctx.font = `500 ${nameFont}px system-ui, -apple-system, sans-serif`;
    ctx.fillText(fitCanvasText(ctx, zoomNode.name || '/', maxHubW), cx, cy + nameFont * 0.9);
  }, [arcs, geometry, size, theme, zoomNode, zoomMetricSize]);

  const drawOverlay = useCallback(
    (hovered: SunburstArc | null, hubHovered: boolean) => {
      const canvas = overlayCanvasRef.current;
      if (!canvas) return;
      const dpr = window.devicePixelRatio || 1;
      canvas.width = Math.max(1, Math.floor(size.width * dpr));
      canvas.height = Math.max(1, Math.floor(size.height * dpr));
      canvas.style.width = `${size.width}px`;
      canvas.style.height = `${size.height}px`;
      const ctx = canvas.getContext('2d');
      if (!ctx) return;

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, size.width, size.height);

      const isLight = theme === 'light';
      const accent = isLight ? '#2d6a4f' : '#74c69d';
      const hoverStroke = isLight ? '#171717' : '#ffffff';
      const hoverTint = isLight ? 'rgba(23, 23, 23, 0.1)' : 'rgba(255, 255, 255, 0.16)';
      const { cx, cy, innerR, ringWidth } = geometry;

      const highlightArc = (arc: SunburstArc, stroke: string, lineWidth: number, fillStyle?: string) => {
        const r0 = innerR + (arc.depth - 1) * ringWidth + 1;
        const r1 = innerR + arc.depth * ringWidth - 1;
        const a0 = arc.startAngle - Math.PI / 2;
        const a1 = arc.endAngle - Math.PI / 2;
        ctx.beginPath();
        ctx.arc(cx, cy, r1, a0, a1);
        ctx.arc(cx, cy, r0, a1, a0, true);
        ctx.closePath();
        if (fillStyle) {
          ctx.fillStyle = fillStyle;
          ctx.fill();
        }
        ctx.strokeStyle = stroke;
        ctx.lineWidth = lineWidth;
        ctx.stroke();
      };

      const valFont = Math.max(11, Math.min(15, Math.round(innerR * 0.24)));
      const nameFont = Math.max(9, Math.min(11, Math.round(innerR * 0.18)));
      const maxHubW = Math.max(44, (innerR - 10) * 1.78);

      if (hovered) {
        highlightArc(hovered, hoverStroke, 2.2, hoverTint);

        const hubBg = isLight ? '#ffffff' : '#19191b';
        const textPrimary = isLight ? '#171717' : '#ededed';
        const textMuted = isLight ? '#6e6e76' : '#8e8e94';

        ctx.beginPath();
        ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
        ctx.fillStyle = hubBg;
        ctx.fill();
        ctx.lineWidth = 2;
        ctx.strokeStyle = accent;
        ctx.stroke();

        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';

        ctx.fillStyle = textPrimary;
        ctx.font = `600 ${valFont}px ui-monospace, SFMono-Regular, Menlo, monospace`;
        ctx.fillText(fitCanvasText(ctx, formatBytes(hovered.size), maxHubW), cx, cy - nameFont * 1.15);

        ctx.fillStyle = textMuted;
        ctx.font = `500 ${nameFont}px system-ui, -apple-system, sans-serif`;
        ctx.fillText(fitCanvasText(ctx, hovered.node.name, maxHubW), cx, cy + 2);

        ctx.fillStyle = accent;
        ctx.font = `600 ${Math.max(9, nameFont)}px ui-monospace, SFMono-Regular, Menlo, monospace`;
        ctx.fillText(`${(hovered.fraction * 100).toFixed(1)}%`, cx, cy + nameFont * 1.45);
      }

      if (selectedArc) {
        highlightArc(selectedArc, accent, 2.6);
      }

      // Subtle hover-only upward chevron indicator when hovering hub with a parent folder
      if (hubHovered && canUp && !hovered) {
        ctx.beginPath();
        ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
        ctx.strokeStyle = accent;
        ctx.lineWidth = 2;
        ctx.stroke();

        const chevY = cy - innerR + Math.max(10, innerR * 0.24);
        const chevHalf = Math.max(4, Math.min(6, innerR * 0.09));
        ctx.beginPath();
        ctx.moveTo(cx - chevHalf, chevY + chevHalf * 0.6);
        ctx.lineTo(cx, chevY - chevHalf * 0.4);
        ctx.lineTo(cx + chevHalf, chevY + chevHalf * 0.6);
        ctx.strokeStyle = accent;
        ctx.lineWidth = 1.6;
        ctx.lineCap = 'round';
        ctx.lineJoin = 'round';
        ctx.stroke();
      }
    },
    [canUp, geometry, selectedArc, size, theme],
  );

  useEffect(() => {
    drawBase();
    drawOverlay(hoveredRef.current, hubHoverRef.current);
  }, [drawBase, drawOverlay]);

  const handlePointerMove = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const canvas = overlayCanvasRef.current;
    if (!canvas) return;
    const { onHub, arc: hit } = hitTestClientPoint(e.clientX, e.clientY);

    const changed = hit?.id !== hoveredIdRef.current || onHub !== hubHoverRef.current;
    if (changed) {
      hoveredRef.current = hit;
      hoveredIdRef.current = hit?.id ?? null;
      hubHoverRef.current = onHub;
      canvas.style.cursor = hit || (onHub && canUp) ? 'pointer' : 'default';
      drawOverlay(hit, onHub);
      setActiveHoverPath(hit && !hit.isOther ? hit.node.path : null);

      if (hit) {
        if (ttNameRef.current) ttNameRef.current.textContent = hit.node.name;
        if (ttPathRef.current) ttPathRef.current.textContent = hit.node.path;
        if (ttSizeRef.current) ttSizeRef.current.textContent = formatBytes(hit.size);
        if (ttShareRef.current) ttShareRef.current.textContent = `${(hit.fraction * 100).toFixed(1)}%`;
      }
    }

    if (ttRef.current) {
      if (hit && !contextMenu) {
        const ttW = ttRef.current.offsetWidth || 320;
        const ttH = ttRef.current.offsetHeight || 110;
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
        ttRef.current.style.transform = `translate3d(${tx}px, ${ty}px, 0)`;
        ttRef.current.style.opacity = '1';
      } else {
        ttRef.current.style.opacity = '0';
      }
    }
  };

  const handlePointerLeave = () => {
    if (hoveredRef.current || hubHoverRef.current) {
      hoveredRef.current = null;
      hoveredIdRef.current = null;
      hubHoverRef.current = false;
      drawOverlay(null, false);
      setActiveHoverPath(null);
    }
    if (ttRef.current) ttRef.current.style.opacity = '0';
  };

  const handleSidebarHover = (path: string | null) => {
    setActiveHoverPath(path);
    const matchingArc = path ? arcByPath.get(path) ?? null : null;
    hoveredRef.current = matchingArc;
    hoveredIdRef.current = matchingArc?.id ?? null;
    drawOverlay(matchingArc, false);
  };

  const handleCanvasClick = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const { onHub, arc: hit } = hitTestClientPoint(e.clientX, e.clientY);
    if (onHub) {
      goUp();
      return;
    }
    if (!hit || hit.isOther) return;
    setSelectedArc(hit);
    if (hit.node.is_dir && ((hit.node.children && hit.node.children.length > 0) || hit.node.truncated)) {
      zoomTo(hit.node);
    }
  };

  const handleCopyPath = useCallback(
    (path: string) => {
      if (onCopyPath) {
        onCopyPath(path);
      } else {
        navigator.clipboard?.writeText(path);
      }
    },
    [onCopyPath],
  );

  const handleReveal = useCallback(
    (path: string) => {
      if (onRevealPath) {
        onRevealPath(path);
      } else {
        void revealPath(path);
      }
    },
    [onRevealPath],
  );

  const openMenuForNode = useCallback(
    (node: FileNode, x: number, y: number) => {
      if (node.is_aggregate) return;
      if (ttRef.current) ttRef.current.style.opacity = '0';
      const mod = isMacPlatform() ? '⌘' : 'Ctrl+';
      const canZoom =
        node !== zoomNode &&
        node.is_dir &&
        ((node.children && node.children.length > 0) || node.truncated);
      const isCollected = collectedPaths.has(node.path);
      const items: ContextMenuItem[] = [];

      if (canZoom) {
        items.push({
          id: 'zoom-in',
          label: 'Zoom In',
          icon: <Folder size={14} strokeWidth={1.5} />,
          shortcut: '⏎',
          onSelect: () => zoomTo(node),
        });
      }
      if (node === zoomNode && canUp) {
        items.push({
          id: 'zoom-out',
          label: 'Zoom Out',
          icon: <ArrowUp size={14} strokeWidth={1.5} />,
          shortcut: '⌫',
          onSelect: goUp,
        });
      }
      if (onOpenInTreemap) {
        const treemapTarget = node.is_dir ? node.path : parentDirectoryOf(node.path) || zoomNode?.path;
        if (treemapTarget) {
          items.push({
            id: 'open-treemap',
            label: 'Open in Treemap',
            icon: <Grid2x2 size={14} strokeWidth={1.5} />,
            onSelect: () => onOpenInTreemap(treemapTarget),
          });
        }
      }
      if (!node.is_dir && product.can_quick_look && onQuickLook) {
        items.push({
          id: 'quick-look',
          label: 'Quick Look',
          icon: <Eye size={14} strokeWidth={1.5} />,
          shortcut: 'Space',
          separatorBefore: items.length > 0,
          onSelect: () => onQuickLook(node.path),
        });
      }
      if (product.can_reveal_in_os) {
        items.push({
          id: 'reveal',
          label: product.reveal_label,
          icon: <ExternalLink size={14} strokeWidth={1.5} />,
          separatorBefore: items.length > 0 && !(!node.is_dir && product.can_quick_look && onQuickLook),
          onSelect: () => handleReveal(node.path),
        });
      }
      if (product.can_open_terminal && onOpenInTerminal) {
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
        separatorBefore: !product.can_reveal_in_os && !product.can_open_terminal && items.length > 0,
        onSelect: () => handleCopyPath(node.path),
      });
      if (node !== rootNode) {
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
      if (node.is_dir && onFindDuplicates) {
        items.push({
          id: 'find-dupes',
          label: 'Find Duplicates Here',
          icon: <Search size={14} strokeWidth={1.5} />,
          onSelect: () => onFindDuplicates(node.path),
        });
      }

      setContextMenu({ x, y, title: node.name, items });
    },
    [
      canUp,
      collectedPaths,
      goUp,
      handleCopyPath,
      handleReveal,
      onFindDuplicates,
      onOpenInTerminal,
      onOpenInTreemap,
      onQuickLook,
      onToggleCollect,
      product.can_open_terminal,
      product.can_quick_look,
      product.can_reveal_in_os,
      product.reveal_label,
      rootNode,
      zoomNode,
      zoomTo,
    ],
  );

  // Keyboard parity: Cmd/Ctrl+C, Space (Quick Look), Shift+F10/ContextMenu, Escape
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (contextMenu || document.querySelector('dialog[open]')) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;

      const selectedNode = selectedArc && !selectedArc.isOther ? selectedArc.node : null;
      const target = selectedNode || zoomNode;

      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'c') {
        const sel = window.getSelection?.();
        if (sel && sel.toString().length > 0) return;
        if (target) {
          e.preventDefault();
          handleCopyPath(target.path);
        }
        return;
      }

      if (e.key === ' ' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        if (selectedNode && !selectedNode.is_dir && product.can_quick_look && onQuickLook) {
          e.preventDefault();
          onQuickLook(selectedNode.path);
        }
        return;
      }

      if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
        if (target) {
          e.preventDefault();
          openMenuForNode(
            target,
            Math.round(window.innerWidth * 0.5),
            Math.round(window.innerHeight * 0.45),
          );
        }
        return;
      }

      if (e.key === 'Escape') {
        if (selectedArc) {
          e.preventDefault();
          setSelectedArc(null);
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
    goUp,
    handleCopyPath,
    onQuickLook,
    openMenuForNode,
    product.can_quick_look,
    selectedArc,
    zoomNode,
  ]);

  const handleCanvasContextMenu = (e: React.MouseEvent<HTMLCanvasElement>) => {
    e.preventDefault();
    const { onHub, arc } = hitTestClientPoint(e.clientX, e.clientY);
    if (arc && !arc.isOther) {
      setSelectedArc(arc);
      openMenuForNode(arc.node, e.clientX, e.clientY);
      return;
    }
    if ((onHub || !arc || arc.isOther) && zoomNode) {
      openMenuForNode(zoomNode, e.clientX, e.clientY);
    }
  };

  if (!rootNode) {
    return (
      <div className="empty-state">
        <Disc size={24} strokeWidth={1.5} aria-hidden="true" />
        <div className="empty-state-title">No scan loaded</div>
      </div>
    );
  }

  const parentSize = Math.max(1, zoomMetricSize || 1);
  const isHydratingCurrent = Boolean(zoomNode && hydratingPaths?.has(zoomNode.path));
  const selectedNode = selectedArc && !selectedArc.isOther ? selectedArc.node : null;
  const palette = theme === 'light' ? BRANCH_PALETTE_LIGHT : BRANCH_PALETTE_DARK;

  return (
    <div className="sunburst-view">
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

          <div ref={breadcrumbsRef} className="breadcrumbs" role="navigation" aria-label="Sunburst path">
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
            {isHydratingCurrent && (
              <span className="hydrating-pill" role="status">
                Loading…
              </span>
            )}
          </div>
        </div>

        <div className="treemap-bar-actions">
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

          <label className="tb-label" htmlFor="sunburst-rings">Rings</label>
          <select
            id="sunburst-rings"
            className="dsm-select dsm-select-sm"
            value={maxRings}
            onChange={(e) => setMaxRings(Number(e.target.value))}
          >
            <option value={3}>3</option>
            <option value={4}>4</option>
            <option value={5}>5</option>
          </select>
        </div>
      </div>

      <div className="sunburst-split">
        <div className="sunburst-stage" ref={stageRef}>
          <canvas ref={baseCanvasRef} className="treemap-canvas-layer" />
          <canvas
            ref={overlayCanvasRef}
            className="treemap-canvas-layer"
            onMouseMove={handlePointerMove}
            onMouseLeave={handlePointerLeave}
            onClick={handleCanvasClick}
            onContextMenu={handleCanvasContextMenu}
          />
          {isHydratingCurrent && (
            <div className="sunburst-loading-overlay">
              <span className="hydrating-pill">Loading…</span>
            </div>
          )}
          <div
            ref={ttRef}
            className="treemap-tooltip"
            style={{ left: 0, top: 0, opacity: 0, willChange: 'transform' }}
          >
            <div ref={ttNameRef} className="tt-name" />
            <div className="tt-row">
              <span>Path</span>
              <strong ref={ttPathRef} className="mono" />
            </div>
            <div className="tt-row">
              <span>{sizeMetric === 'allocated' ? 'On disk' : 'Size'}</span>
              <strong ref={ttSizeRef} className="tabular" />
            </div>
            <div className="tt-row">
              <span>Share</span>
              <strong ref={ttShareRef} className="tabular" />
            </div>
          </div>
        </div>

        <aside className="sunburst-sidebar" aria-label="Items in current folder">
          <div className="sunburst-sidebar-head">
            <span className="mono" title={zoomNode?.path}>{zoomNode?.name || '/'}</span>
            <span className="tabular text-muted">{formatBytes(zoomMetricSize)}</span>
          </div>

          <div className="sunburst-list">
            {rankedChildren.map((child, idx) => {
              const childMetricSize = nodeSizeForMetric(child, sizeMetric);
              const pct = Math.min(100, (childMetricSize / parentSize) * 100);
              const collected = collectedPaths.has(child.path);
              const hovered = activeHoverPath === child.path;
              const matchedArc = arcByPath.get(child.path);
              const swatch = matchedArc
                ? arcColor(matchedArc, theme)
                : child.is_dir
                  ? palette[idx % palette.length]
                  : getExtensionColor(child.ext);

              return (
                <div
                  key={child.path}
                  className={`sunburst-row ${collected ? 'is-collected' : ''} ${hovered ? 'is-hovered' : ''}`}
                  onMouseEnter={() => handleSidebarHover(child.path)}
                  onMouseLeave={() => handleSidebarHover(null)}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    openMenuForNode(child, e.clientX, e.clientY);
                  }}
                >
                  <button
                    type="button"
                    className="sunburst-row-main"
                    onClick={() => {
                      if (child.is_dir && ((child.children && child.children.length > 0) || child.truncated)) {
                        zoomTo(child);
                      } else if (matchedArc) {
                        setSelectedArc(matchedArc);
                      }
                    }}
                    title={child.path}
                  >
                    <span className="color-dot" style={{ backgroundColor: swatch }} aria-hidden="true" />
                    <span className="row-icon" aria-hidden="true">
                      {child.is_dir ? <Folder size={14} strokeWidth={1.5} /> : <File size={14} strokeWidth={1.5} />}
                    </span>
                    <span className="sunburst-row-name">{child.name}</span>
                    {hydratingPaths?.has(child.path) && (
                      <span className="hydrating-pill">Loading…</span>
                    )}
                    <span className="sunburst-row-size tabular">{formatBytes(childMetricSize)}</span>
                    <span className="sunburst-row-pct tabular text-muted">{pct.toFixed(1)}%</span>
                  </button>

                  {collected && (
                    <span className="sunburst-staged-dot" title="Staged in Collector" aria-label="Staged" />
                  )}

                  <button
                    type="button"
                    className="row-menu-btn"
                    aria-haspopup="menu"
                    aria-label={`Actions for ${child.name}`}
                    title="Actions"
                    onClick={(e) => {
                      e.stopPropagation();
                      const rect = e.currentTarget.getBoundingClientRect();
                      openMenuForNode(child, rect.right - 220, rect.bottom + 4);
                    }}
                  >
                    <MoreHorizontal size={14} strokeWidth={1.5} aria-hidden="true" />
                  </button>
                </div>
              );
            })}
          </div>
        </aside>
      </div>

      <div className="treemap-footer">
        {selectedNode ? (
          <>
            <span className="treemap-footer-path">
              <strong className="mono">{selectedNode.path}</strong>
              {' · '}
              <span className="tabular">{formatBytes(nodeSizeForMetric(selectedNode, sizeMetric))}</span>
            </span>
            <div className="treemap-footer-end">
              <button
                type="button"
                className="row-menu-btn"
                aria-haspopup="menu"
                aria-label={`Actions for ${selectedNode.name}`}
                title="Actions"
                onClick={(e) => {
                  const rect = e.currentTarget.getBoundingClientRect();
                  openMenuForNode(selectedNode, rect.right - 220, rect.top - 200);
                }}
              >
                <MoreHorizontal size={14} strokeWidth={1.5} aria-hidden="true" />
              </button>
            </div>
          </>
        ) : (
          <>
            <span className="treemap-footer-path">
              <span className="mono">{zoomNode?.path}</span>
              {' · '}
              <span className="tabular">{formatBytes(zoomMetricSize)}</span>
              {' · '}
              <span className="tabular">{rankedChildren.length.toLocaleString()} items</span>
            </span>
            {zoomNode && (
              <div className="treemap-footer-end">
                <button
                  type="button"
                  className="row-menu-btn"
                  aria-haspopup="menu"
                  aria-label={`Actions for ${zoomNode.name}`}
                  title="Actions"
                  onClick={(e) => {
                    const rect = e.currentTarget.getBoundingClientRect();
                    openMenuForNode(zoomNode, rect.right - 220, rect.top - 200);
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
