import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUp,
  Check,
  Copy,
  Disc,
  ExternalLink,
  File,
  Folder,
  Grid2x2,
  Plus,
  Search,
  X,
} from 'lucide-react';
import type { CollectedItem, FileNode, ProductProfile, SizeMetric } from '../types';
import { formatBytes, getExtensionColor, revealPath } from '../api/client';
import {
  computeSunburstArcs,
  hitTestSunburstArc,
  nodeSizeForMetric,
  type SunburstArc,
} from './sunburstLayout';
import { findNodeByPath } from '../utils/treeOps';
import { ContextMenu, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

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
  hydratingPaths?: Set<string>;
}

const BRANCH_PALETTE = [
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
    return theme === 'light' ? '#cbd5e1' : '#343b46';
  }
  if (!arc.node.is_dir && arc.node.ext) {
    return getExtensionColor(arc.node.ext);
  }
  return BRANCH_PALETTE[Math.max(0, arc.topBranchIndex) % BRANCH_PALETTE.length];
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
  hydratingPaths,
}) => {
  const [zoomPath, setZoomPath] = useState<string | null>(focusPath || rootNode?.path || null);
  const [maxRings, setMaxRings] = useState<number>(4);
  const [selectedArc, setSelectedArc] = useState<SunburstArc | null>(null);
  const [activeHoverPath, setActiveHoverPath] = useState<string | null>(null);
  const [copiedPath, setCopiedPath] = useState<string | null>(null);
  const [revealError, setRevealError] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  const zoomNode = useMemo(() => {
    if (!rootNode) return null;
    if (zoomPath) {
      const found = findNodeByPath(rootNode, zoomPath);
      if (found) return found;
    }
    return rootNode;
  }, [rootNode, zoomPath]);

  const zoomToNode = useCallback(
    (target: FileNode) => {
      if (target.is_dir && target.truncated && onExpandTruncated) {
        onExpandTruncated(target.path);
      }
      setZoomPath(target.path);
      setSelectedArc(null);
      setActiveHoverPath(null);
    },
    [onExpandTruncated],
  );

  const stageRef = useRef<HTMLDivElement>(null);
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

  useEffect(() => {
    setZoomPath((prev) => {
      if (focusPath && rootNode && findNodeByPath(rootNode, focusPath)) return focusPath;
      if (prev && rootNode && findNodeByPath(rootNode, prev)) return prev;
      return rootNode?.path || null;
    });
    setSelectedArc(null);
    setActiveHoverPath(null);
    hoveredRef.current = null;
    hoveredIdRef.current = null;
  }, [rootNode, focusPath]);

  useEffect(() => {
    if (zoomNode?.path) {
      onActiveFolderChange?.(zoomNode.path);
    }
  }, [zoomNode?.path, onActiveFolderChange]);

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
  }, []);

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

  const breadcrumbs = useMemo(() => {
    if (!rootNode || !zoomNode) return [];
    const chain: FileNode[] = [rootNode];
    const target = zoomNode.path;
    let cur = rootNode;
    while (cur !== zoomNode && cur.children) {
      const next = cur.children.find(
        (c) =>
          c.is_dir &&
          (c === zoomNode ||
            target === c.path ||
            target.startsWith(`${c.path}/`) ||
            target.startsWith(`${c.path}\\`)),
      );
      if (!next) break;
      chain.push(next);
      cur = next;
    }
    return chain;
  }, [rootNode, zoomNode]);

  const navigateParent = useCallback(() => {
    if (breadcrumbs.length >= 2) {
      zoomToNode(breadcrumbs[breadcrumbs.length - 2]);
    }
  }, [breadcrumbs, zoomToNode]);

  // Keyboard navigation: Escape clears selection first then steps up; Backspace steps up
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (contextMenu || document.querySelector('dialog[open]')) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
      if (e.key === 'Escape') {
        if (selectedArc) {
          e.preventDefault();
          setSelectedArc(null);
        } else if (breadcrumbs.length >= 2) {
          e.preventDefault();
          navigateParent();
        }
      } else if (e.key === 'Backspace') {
        if (breadcrumbs.length >= 2) {
          e.preventDefault();
          navigateParent();
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [breadcrumbs.length, contextMenu, navigateParent, selectedArc]);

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
    const innerR = Math.max(44, outerR * 0.29);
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

    const strokeBg = theme === 'light' ? '#f8f9fa' : '#111418';
    const hubBg = theme === 'light' ? '#ffffff' : '#171b21';
    const hubBorder = theme === 'light' ? '#cfd7df' : '#2e3743';
    const textPrimary = theme === 'light' ? '#14191f' : '#eef2f6';
    const textMuted = theme === 'light' ? '#57606a' : '#9a9aa2';
    const accent = theme === 'light' ? '#2d6a4f' : '#74c69d';

    const { cx, cy, innerR, outerR, ringWidth } = geometry;

    // Subtle instrument guide ring around outer perimeter
    ctx.beginPath();
    ctx.arc(cx, cy, outerR + 4, 0, Math.PI * 2);
    ctx.strokeStyle = theme === 'light' ? 'rgba(20,25,31,0.08)' : 'rgba(255,255,255,0.07)';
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
      grad.addColorStop(0, 'rgba(255,255,255,0.14)');
      grad.addColorStop(0.55, 'rgba(255,255,255,0.0)');
      grad.addColorStop(1, 'rgba(0,0,0,0.16)');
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
        const maxChars = Math.max(4, Math.min(16, Math.floor((arcPx - 12) / 6.5)));
        const label =
          arc.node.name.length > maxChars
            ? `${arc.node.name.slice(0, maxChars - 1)}…`
            : arc.node.name;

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
        ctx.font = '600 10.5px system-ui, -apple-system, sans-serif';
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        ctx.fillText(label, 0, 0);
        ctx.restore();
      }
    }

    // Center instrument hub
    ctx.beginPath();
    ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
    ctx.fillStyle = hubBg;
    ctx.fill();
    ctx.lineWidth = 1.5;
    ctx.strokeStyle = hubBorder;
    ctx.stroke();

    ctx.fillStyle = textPrimary;
    ctx.font = '600 14px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillText(formatBytes(zoomMetricSize), cx, cy - 7);

    const shortName =
      zoomNode.name.length > 14 ? `${zoomNode.name.slice(0, 12)}…` : zoomNode.name || '/';
    ctx.fillStyle = textMuted;
    ctx.font = '500 11px system-ui, -apple-system, sans-serif';
    ctx.fillText(shortName, cx, cy + 11);

    if (breadcrumbs.length > 1) {
      ctx.fillStyle = accent;
      ctx.font = '600 10px system-ui, -apple-system, sans-serif';
      ctx.fillText('▲ Up', cx, cy + 27);
    }
  }, [arcs, breadcrumbs.length, geometry, size, theme, zoomNode, zoomMetricSize]);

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

      const accent = theme === 'light' ? '#2d6a4f' : '#74c69d';
      const hoverStroke = theme === 'light' ? '#14191f' : '#ffffff';
      const hoverTint = theme === 'light' ? 'rgba(20, 25, 31, 0.1)' : 'rgba(255, 255, 255, 0.16)';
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

      if (hovered) {
        highlightArc(hovered, hoverStroke, 2.2, hoverTint);

        const hubBg = theme === 'light' ? '#ffffff' : '#171b21';
        const textPrimary = theme === 'light' ? '#14191f' : '#eef2f6';
        const textMuted = theme === 'light' ? '#57606a' : '#9a9aa2';

        ctx.beginPath();
        ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
        ctx.fillStyle = hubBg;
        ctx.fill();
        ctx.lineWidth = 2;
        ctx.strokeStyle = accent;
        ctx.stroke();

        ctx.fillStyle = textPrimary;
        ctx.font = '600 14px ui-monospace, SFMono-Regular, Menlo, monospace';
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        ctx.fillText(formatBytes(hovered.size), cx, cy - 10);

        const hName =
          hovered.node.name.length > 14 ? `${hovered.node.name.slice(0, 12)}…` : hovered.node.name;
        ctx.fillStyle = textMuted;
        ctx.font = '500 11px system-ui, -apple-system, sans-serif';
        ctx.fillText(hName, cx, cy + 7);

        ctx.fillStyle = accent;
        ctx.font = '600 10.5px ui-monospace, SFMono-Regular, Menlo, monospace';
        ctx.fillText(`${(hovered.fraction * 100).toFixed(1)}%`, cx, cy + 23);
      }
      if (selectedArc) {
        highlightArc(selectedArc, accent, 2.6);
      }
      if (hubHovered && breadcrumbs.length > 1) {
        ctx.beginPath();
        ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
        ctx.strokeStyle = accent;
        ctx.lineWidth = 2.2;
        ctx.stroke();
      }
    },
    [breadcrumbs.length, geometry, selectedArc, size, theme],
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
      canvas.style.cursor = hit || (onHub && breadcrumbs.length > 1) ? 'pointer' : 'default';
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
      navigateParent();
      return;
    }
    if (!hit || hit.isOther) return;
    setSelectedArc(hit);
    if (hit.node.is_dir && ((hit.node.children && hit.node.children.length > 0) || hit.node.truncated)) {
      zoomToNode(hit.node);
    }
  };

  const handleCopyPath = useCallback((path: string) => {
    navigator.clipboard?.writeText(path).then(() => {
      setCopiedPath(path);
      setTimeout(() => setCopiedPath((prev) => (prev === path ? null : prev)), 1400);
    });
  }, []);

  const handleReveal = useCallback(
    async (path: string) => {
      setRevealError(null);
      if (!product.can_reveal_in_os) {
        handleCopyPath(path);
        return;
      }
      try {
        await revealPath(path);
      } catch (err: unknown) {
        setRevealError(err instanceof Error ? err.message : 'Reveal failed');
      }
    },
    [handleCopyPath, product.can_reveal_in_os],
  );

  const openMenuForNode = useCallback(
    (node: FileNode, x: number, y: number) => {
      if (node.is_aggregate) return;
      if (ttRef.current) ttRef.current.style.opacity = '0';
      const canZoom = node.is_dir && ((node.children && node.children.length > 0) || node.truncated);
      const isCollected = collectedPaths.has(node.path);
      const items: ContextMenuItem[] = [];

      if (canZoom) {
        items.push({
          id: 'zoom-in',
          label: 'Zoom In',
          icon: <Folder size={13} strokeWidth={1.6} />,
          onSelect: () => zoomToNode(node),
        });
      }
      if (onOpenInTreemap) {
        const treemapTarget = node.is_dir ? node.path : parentDirectoryOf(node.path) || zoomNode?.path;
        if (treemapTarget) {
          items.push({
            id: 'open-treemap',
            label: 'Open in Treemap',
            icon: <Grid2x2 size={13} strokeWidth={1.6} />,
            onSelect: () => onOpenInTreemap(treemapTarget),
          });
        }
      }
      if (product.can_reveal_in_os) {
        items.push({
          id: 'reveal',
          label: product.reveal_label,
          icon: <ExternalLink size={13} strokeWidth={1.6} />,
          separatorBefore: items.length > 0,
          onSelect: () => handleReveal(node.path),
        });
      }
      items.push({
        id: 'copy-path',
        label: 'Copy Path',
        icon: <Copy size={13} strokeWidth={1.6} />,
        separatorBefore: !product.can_reveal_in_os && items.length > 0,
        onSelect: () => handleCopyPath(node.path),
      });
      items.push({
        id: 'collect',
        label: isCollected ? 'Unstage from Collector' : 'Stage in Collector',
        icon: isCollected ? <Check size={13} strokeWidth={1.75} /> : <Plus size={13} strokeWidth={1.75} />,
        separatorBefore: true,
        onSelect: () =>
          onToggleCollect({
            path: node.path,
            name: node.name,
            size: node.size,
            is_dir: node.is_dir,
          }),
      });
      if (node.is_dir && onFindDuplicates) {
        items.push({
          id: 'find-dupes',
          label: 'Find Duplicates Here',
          icon: <Search size={13} strokeWidth={1.6} />,
          onSelect: () => onFindDuplicates(node.path),
        });
      }

      setContextMenu({ x, y, title: node.name, items });
    },
    [
      collectedPaths,
      handleCopyPath,
      handleReveal,
      onFindDuplicates,
      onOpenInTreemap,
      onToggleCollect,
      product.can_reveal_in_os,
      product.reveal_label,
      zoomNode?.path,
      zoomToNode,
    ],
  );

  const handleCanvasContextMenu = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const { arc } = hitTestClientPoint(e.clientX, e.clientY);
    if (!arc || arc.isOther) return;
    e.preventDefault();
    setSelectedArc(arc);
    openMenuForNode(arc.node, e.clientX, e.clientY);
  };

  if (!rootNode) {
    return (
      <div className="empty-state">
        <Disc size={28} strokeWidth={1.5} aria-hidden="true" />
        <div className="empty-state-title">No scan loaded</div>
        <div className="empty-state-desc">
          Run a scan to inspect storage in concentric radial rings and stage items in the Collector.
        </div>
      </div>
    );
  }

  const parentSize = Math.max(1, zoomMetricSize || 1);
  const isHydratingCurrent = Boolean(zoomNode && hydratingPaths?.has(zoomNode.path));
  const selectedNode = selectedArc && !selectedArc.isOther ? selectedArc.node : null;
  const selectedParentNode =
    selectedArc && selectedArc.parentPath && selectedArc.parentPath !== zoomNode?.path
      ? findNodeByPath(rootNode, selectedArc.parentPath)
      : null;

  return (
    <div className="sunburst-view">
      <div className="treemap-bar">
        <div className="breadcrumbs" role="navigation" aria-label="Sunburst path">
          {breadcrumbs.map((crumb, idx) => (
            <React.Fragment key={crumb.path}>
              {idx > 0 && <span className="crumb-sep">/</span>}
              <button
                type="button"
                className={`crumb-btn ${idx === breadcrumbs.length - 1 ? 'active' : ''}`}
                onClick={() => zoomToNode(crumb)}
              >
                {crumb.name || crumb.path}
              </button>
            </React.Fragment>
          ))}
          {isHydratingCurrent && (
            <span className="hydrating-pill" role="status">
              Loading folder…
            </span>
          )}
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

          <button
            type="button"
            className="dsm-btn dsm-btn-sm"
            disabled={breadcrumbs.length < 2}
            onClick={navigateParent}
            title="Step up one folder (Backspace)"
          >
            <ArrowUp size={14} strokeWidth={1.5} />
            <span>Up</span>
          </button>
        </div>
      </div>

      {revealError && (
        <div className="app-banner app-banner-error" role="alert">
          <span>{revealError}</span>
          <button
            type="button"
            className="dsm-btn dsm-btn-sm"
            onClick={() => setRevealError(null)}
            aria-label="Dismiss error"
          >
            <X size={14} strokeWidth={1.5} />
          </button>
        </div>
      )}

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
              <span className="hydrating-pill">Loading folder…</span>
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
                  ? BRANCH_PALETTE[idx % BRANCH_PALETTE.length]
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
                        zoomToNode(child);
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

                  <div className="sunburst-row-actions row-actions">
                    <button
                      type="button"
                      className={`row-action-btn ${collected ? 'is-active' : ''}`}
                      onClick={() =>
                        onToggleCollect({
                          path: child.path,
                          name: child.name,
                          size: child.size,
                          is_dir: child.is_dir,
                        })
                      }
                      title={collected ? 'Remove from Collector' : 'Add to Collector'}
                    >
                      {collected ? <Check size={12} strokeWidth={1.75} /> : <Plus size={12} strokeWidth={1.75} />}
                      <span>{collected ? 'Staged' : 'Collect'}</span>
                    </button>

                    <button
                      type="button"
                      className="row-action-btn"
                      onClick={() => handleReveal(child.path)}
                      title={product.reveal_label}
                    >
                      {product.can_reveal_in_os ? (
                        <ExternalLink size={12} strokeWidth={1.5} />
                      ) : copiedPath === child.path ? (
                        <Check size={12} strokeWidth={1.5} />
                      ) : (
                        <Copy size={12} strokeWidth={1.5} />
                      )}
                    </button>

                    {child.is_dir && onFindDuplicates && (
                      <button
                        type="button"
                        className="row-action-btn"
                        onClick={() => onFindDuplicates(child.path)}
                        title="Find duplicates in folder"
                      >
                        <Search size={12} strokeWidth={1.5} />
                      </button>
                    )}
                  </div>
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
            <div style={{ display: 'flex', gap: '6px', flexShrink: 0 }}>
              <button
                type="button"
                className={`dsm-btn dsm-btn-sm ${collectedPaths.has(selectedNode.path) ? 'dsm-btn-primary' : ''}`}
                onClick={() =>
                  onToggleCollect({
                    path: selectedNode.path,
                    name: selectedNode.name,
                    size: selectedNode.size,
                    is_dir: selectedNode.is_dir,
                  })
                }
              >
                {collectedPaths.has(selectedNode.path) ? (
                  <Check size={13} strokeWidth={1.75} />
                ) : (
                  <Plus size={13} strokeWidth={1.75} />
                )}
                <span>{collectedPaths.has(selectedNode.path) ? 'Staged' : 'Collect'}</span>
              </button>
              {product.can_reveal_in_os && (
                <button
                  type="button"
                  className="dsm-btn dsm-btn-sm"
                  onClick={() => handleReveal(selectedNode.path)}
                >
                  <ExternalLink size={13} strokeWidth={1.5} />
                  <span>{product.reveal_label}</span>
                </button>
              )}
              <button
                type="button"
                className="dsm-btn dsm-btn-sm"
                onClick={() => handleCopyPath(selectedNode.path)}
              >
                {copiedPath === selectedNode.path ? (
                  <Check size={13} strokeWidth={1.5} />
                ) : (
                  <Copy size={13} strokeWidth={1.5} />
                )}
                <span>{copiedPath === selectedNode.path ? 'Copied' : 'Copy path'}</span>
              </button>
              {selectedParentNode && (
                <button
                  type="button"
                  className="dsm-btn dsm-btn-sm"
                  onClick={() => zoomToNode(selectedParentNode)}
                >
                  <Folder size={13} strokeWidth={1.5} />
                  <span>Zoom parent</span>
                </button>
              )}
              {onFindDuplicates && (
                <button
                  type="button"
                  className="dsm-btn dsm-btn-sm"
                  onClick={() => {
                    const scope = selectedNode.is_dir
                      ? selectedNode.path
                      : selectedParentNode?.path || zoomNode?.path;
                    if (scope) onFindDuplicates(scope);
                  }}
                >
                  <Search size={13} strokeWidth={1.5} />
                  <span>Duplicates</span>
                </button>
              )}
            </div>
          </>
        ) : (
          <span className="treemap-footer-path">
            <span className="mono">{zoomNode?.path}</span>
            {' · '}
            <span className="tabular">{formatBytes(zoomMetricSize)}</span>
            {' · '}
            <span className="tabular">{rankedChildren.length.toLocaleString()} items</span>
          </span>
        )}
      </div>

      <ContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
    </div>
  );
};
