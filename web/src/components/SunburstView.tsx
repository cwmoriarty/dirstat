import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUp,
  Check,
  Copy,
  Disc,
  ExternalLink,
  File,
  Folder,
  Plus,
  Search,
} from 'lucide-react';
import type { CollectedItem, FileNode, ProductProfile } from '../types';
import { formatBytes, getExtensionColor, revealPath } from '../api/client';
import { computeSunburstArcs, hitTestSunburstArc, type SunburstArc } from './sunburstLayout';

interface SunburstViewProps {
  rootNode: FileNode | null;
  product: ProductProfile;
  collectedPaths: Set<string>;
  onToggleCollect: (item: CollectedItem) => void;
  onFindDuplicates?: (path: string) => void;
}

const BRANCH_PALETTE = [
  '#2d6a4f',
  '#40916c',
  '#52b788',
  '#2b9eb3',
  '#d46b48',
  '#d9a441',
  '#8f7ae6',
  '#d94885',
  '#5a7d9a',
  '#a68a64',
];

function arcColor(arc: SunburstArc, theme: string): string {
  if (arc.isOther) {
    return theme === 'light' ? '#cbd5e1' : '#3a414d';
  }
  if (!arc.node.is_dir && arc.node.ext) {
    return getExtensionColor(arc.node.ext);
  }
  const base = BRANCH_PALETTE[Math.max(0, arc.topBranchIndex) % BRANCH_PALETTE.length];
  return base;
}

function depthAlpha(depth: number): number {
  switch (depth) {
    case 1:
      return 0.94;
    case 2:
      return 0.78;
    case 3:
      return 0.64;
    default:
      return 0.52;
  }
}

export const SunburstView: React.FC<SunburstViewProps> = ({
  rootNode,
  product,
  collectedPaths,
  onToggleCollect,
  onFindDuplicates,
}) => {
  const [zoomNode, setZoomNode] = useState<FileNode | null>(rootNode);
  const [maxRings, setMaxRings] = useState<number>(4);
  const [selectedArc, setSelectedArc] = useState<SunburstArc | null>(null);
  const [copiedPath, setCopiedPath] = useState<string | null>(null);
  const [revealError, setRevealError] = useState<string | null>(null);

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
    setZoomNode(rootNode);
    setSelectedArc(null);
    hoveredRef.current = null;
    hoveredIdRef.current = null;
  }, [rootNode]);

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

  const arcs = useMemo(() => computeSunburstArcs(zoomNode, maxRings, 0.012), [zoomNode, maxRings]);

  const breadcrumbs = useMemo(() => {
    if (!rootNode || !zoomNode) return [];
    const chain: FileNode[] = [rootNode];
    const target = zoomNode.path;
    let cur = rootNode;
    while (cur !== zoomNode && cur.children) {
      const next = cur.children.find(
        (c) => c.is_dir && (c === zoomNode || target === c.path || target.startsWith(`${c.path}/`)),
      );
      if (!next) break;
      chain.push(next);
      cur = next;
    }
    return chain;
  }, [rootNode, zoomNode]);

  const rankedChildren = useMemo(() => {
    if (!zoomNode) return [];
    if (!zoomNode.is_dir || !zoomNode.children) return [zoomNode];
    return [...zoomNode.children]
      .filter((c) => c.size > 0 && !c.is_aggregate)
      .sort((a, b) => b.size - a.size)
      .slice(0, 120);
  }, [zoomNode]);

  const geometry = useMemo(() => {
    const minSide = Math.max(200, Math.min(size.width, size.height));
    const cx = size.width / 2;
    const cy = size.height / 2;
    const outerR = Math.max(80, minSide * 0.45);
    const innerR = Math.max(46, outerR * 0.28);
    const ringWidth = (outerR - innerR) / maxRings;
    return { cx, cy, innerR, outerR, ringWidth };
  }, [size, maxRings]);

  const drawBase = useCallback(() => {
    const canvas = baseCanvasRef.current;
    if (!canvas || !zoomNode) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.max(1, Math.floor(size.width * dpr));
    canvas.height = Math.max(1, Math.floor(size.height * dpr));
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, size.width, size.height);

    const theme = document.documentElement.getAttribute('data-theme') || 'dark';
    const strokeBg = theme === 'light' ? '#f8f9fa' : '#111418';
    const hubBg = theme === 'light' ? '#ffffff' : '#171b21';
    const hubBorder = theme === 'light' ? '#d0d7de' : '#2c3440';
    const textPrimary = theme === 'light' ? '#14191f' : '#eef2f6';
    const textMuted = theme === 'light' ? '#57606a' : '#8b949e';

    const { cx, cy, innerR, ringWidth } = geometry;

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

      ctx.globalAlpha = 1;
      ctx.strokeStyle = strokeBg;
      ctx.lineWidth = 1.25;
      ctx.stroke();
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
    ctx.fillText(formatBytes(zoomNode.size), cx, cy - 7);

    const shortName =
      zoomNode.name.length > 14 ? `${zoomNode.name.slice(0, 12)}…` : zoomNode.name || '/';
    ctx.fillStyle = textMuted;
    ctx.font = '500 11px system-ui, -apple-system, sans-serif';
    ctx.fillText(shortName, cx, cy + 11);

    if (breadcrumbs.length > 1) {
      ctx.fillStyle = theme === 'light' ? '#2d6a4f' : '#74c69d';
      ctx.font = '600 10px system-ui, -apple-system, sans-serif';
      ctx.fillText('▲ Up', cx, cy + 26);
    }
  }, [arcs, breadcrumbs.length, geometry, size, zoomNode]);

  const drawOverlay = useCallback(
    (hovered: SunburstArc | null, hubHovered: boolean) => {
      const canvas = overlayCanvasRef.current;
      if (!canvas) return;
      const dpr = window.devicePixelRatio || 1;
      canvas.width = Math.max(1, Math.floor(size.width * dpr));
      canvas.height = Math.max(1, Math.floor(size.height * dpr));
      const ctx = canvas.getContext('2d');
      if (!ctx) return;

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, size.width, size.height);

      const theme = document.documentElement.getAttribute('data-theme') || 'dark';
      const accent = theme === 'light' ? '#2d6a4f' : '#74c69d';
      const { cx, cy, innerR, ringWidth } = geometry;

      const highlightArc = (arc: SunburstArc, stroke: string, lineWidth: number, fillAlpha: number) => {
        const r0 = innerR + (arc.depth - 1) * ringWidth + 1;
        const r1 = innerR + arc.depth * ringWidth - 1;
        const a0 = arc.startAngle - Math.PI / 2;
        const a1 = arc.endAngle - Math.PI / 2;
        ctx.beginPath();
        ctx.arc(cx, cy, r1, a0, a1);
        ctx.arc(cx, cy, r0, a1, a0, true);
        ctx.closePath();
        if (fillAlpha > 0) {
          ctx.fillStyle = `rgba(255, 255, 255, ${fillAlpha})`;
          ctx.fill();
        }
        ctx.strokeStyle = stroke;
        ctx.lineWidth = lineWidth;
        ctx.stroke();
      };

      if (hovered) {
        highlightArc(hovered, '#ffffff', 2.2, 0.14);
      }
      if (selectedArc) {
        highlightArc(selectedArc, accent, 2.6, 0);
      }
      if (hubHovered && breadcrumbs.length > 1) {
        ctx.beginPath();
        ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
        ctx.strokeStyle = accent;
        ctx.lineWidth = 2.2;
        ctx.stroke();
      }
    },
    [breadcrumbs.length, geometry, selectedArc, size],
  );

  useEffect(() => {
    drawBase();
    drawOverlay(hoveredRef.current, hubHoverRef.current);
  }, [drawBase, drawOverlay]);

  const navigateParent = useCallback(() => {
    if (breadcrumbs.length >= 2) {
      setZoomNode(breadcrumbs[breadcrumbs.length - 2]);
      setSelectedArc(null);
    }
  }, [breadcrumbs]);

  const handlePointerMove = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const canvas = overlayCanvasRef.current;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    const dx = e.clientX - rect.left - geometry.cx;
    const dy = e.clientY - rect.top - geometry.cy;
    const dist = Math.hypot(dx, dy);

    const onHub = dist < geometry.innerR;
    const hit = onHub
      ? null
      : hitTestSunburstArc(arcs, dx, dy, geometry.innerR, geometry.outerR, maxRings);

    const changed = hit?.id !== hoveredIdRef.current || onHub !== hubHoverRef.current;
    if (changed) {
      hoveredRef.current = hit;
      hoveredIdRef.current = hit?.id ?? null;
      hubHoverRef.current = onHub;
      canvas.style.cursor = hit || (onHub && breadcrumbs.length > 1) ? 'pointer' : 'default';
      drawOverlay(hit, onHub);

      if (hit) {
        if (ttNameRef.current) ttNameRef.current.textContent = hit.node.name;
        if (ttPathRef.current) ttPathRef.current.textContent = hit.node.path;
        if (ttSizeRef.current) ttSizeRef.current.textContent = formatBytes(hit.size);
        if (ttShareRef.current) ttShareRef.current.textContent = `${(hit.fraction * 100).toFixed(1)}%`;
      }
    }

    if (ttRef.current) {
      if (hit) {
        const tx = Math.max(8, Math.min(window.innerWidth - 360, e.clientX + 14));
        const ty = Math.max(8, Math.min(window.innerHeight - 130, e.clientY + 14));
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
    }
    if (ttRef.current) ttRef.current.style.opacity = '0';
  };

  const handleCanvasClick = () => {
    if (hubHoverRef.current) {
      navigateParent();
      return;
    }
    const hit = hoveredRef.current;
    if (!hit || hit.isOther) return;
    setSelectedArc(hit);
    if (hit.node.is_dir && hit.node.children && hit.node.children.length > 0) {
      setZoomNode(hit.node);
      setSelectedArc(null);
    }
  };

  const handleCopyPath = (path: string) => {
    navigator.clipboard?.writeText(path).then(() => {
      setCopiedPath(path);
      setTimeout(() => setCopiedPath((prev) => (prev === path ? null : prev)), 1400);
    });
  };

  const handleReveal = async (path: string) => {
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
  };

  if (!rootNode) {
    return (
      <div className="empty-state">
        <Disc size={28} strokeWidth={1.5} aria-hidden="true" />
        <div className="empty-state-title">No scan loaded</div>
        <div className="empty-state-desc">
          Run a scan to explore disk usage in concentric radial rings and stage items in the Collector.
        </div>
      </div>
    );
  }

  const parentSize = Math.max(1, zoomNode?.size || 1);

  return (
    <div className="sunburst-view">
      <div className="treemap-toolbar">
        <div className="breadcrumb-bar" role="navigation" aria-label="Sunburst path">
          {breadcrumbs.map((crumb, idx) => (
            <React.Fragment key={crumb.path}>
              {idx > 0 && <span className="breadcrumb-sep">/</span>}
              <button
                type="button"
                className={`breadcrumb-item ${idx === breadcrumbs.length - 1 ? 'active' : ''}`}
                onClick={() => {
                  setZoomNode(crumb);
                  setSelectedArc(null);
                }}
              >
                {crumb.name || crumb.path}
              </button>
            </React.Fragment>
          ))}
        </div>

        <div className="treemap-controls">
          <label className="tb-label" htmlFor="sunburst-rings">Rings</label>
          <select
            id="sunburst-rings"
            className="dsm-select"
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
          >
            <ArrowUp size={14} strokeWidth={1.5} />
            <span>Up</span>
          </button>
        </div>
      </div>

      {revealError && (
        <div className="app-banner app-banner-error" role="alert">
          <span>{revealError}</span>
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
          />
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
              <span>Size</span>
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
            <span className="tabular text-muted">{formatBytes(zoomNode?.size || 0)}</span>
          </div>

          <div className="sunburst-list">
            {rankedChildren.map((child, idx) => {
              const pct = Math.min(100, (child.size / parentSize) * 100);
              const collected = collectedPaths.has(child.path);
              const swatch = child.is_dir
                ? BRANCH_PALETTE[idx % BRANCH_PALETTE.length]
                : getExtensionColor(child.ext);

              return (
                <div
                  key={child.path}
                  className={`sunburst-row ${collected ? 'is-collected' : ''}`}
                >
                  <button
                    type="button"
                    className="sunburst-row-main"
                    onClick={() => {
                      if (child.is_dir && child.children && child.children.length > 0) {
                        setZoomNode(child);
                        setSelectedArc(null);
                      }
                    }}
                    title={child.path}
                  >
                    <span className="color-dot" style={{ backgroundColor: swatch }} aria-hidden="true" />
                    <span className="row-icon" aria-hidden="true">
                      {child.is_dir ? <Folder size={14} strokeWidth={1.5} /> : <File size={14} strokeWidth={1.5} />}
                    </span>
                    <span className="sunburst-row-name">{child.name}</span>
                    <span className="sunburst-row-size tabular">{formatBytes(child.size)}</span>
                    <span className="sunburst-row-pct tabular text-muted">{pct.toFixed(1)}%</span>
                  </button>

                  <div className="sunburst-row-actions">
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
    </div>
  );
};
