import React, { useEffect, useMemo, useRef, useState } from 'react';
import { ChevronDown, ChevronRight, File, Folder, Square } from 'lucide-react';
import type { ScanProgress } from '../types';
import { formatBytes, formatDuration } from '../api/client';
import {
  computeLiveSunburstSlices,
  computeScanEstimate,
  formatScanPhase,
  sortLiveEntries,
} from './liveScanHelpers';

interface LiveScanStageProps {
  progress: ScanProgress;
  selectedPath: string;
  theme: 'dark' | 'light';
  onCancelScan?: () => void;
  compact?: boolean;
}

const LIVE_SLICE_DARK = [
  '#40916c',
  '#52b788',
  '#74c69d',
  '#2d6a4f',
  '#4a6359',
  '#484a51',
  '#3a3b40',
  '#2f3035',
];

const LIVE_SLICE_LIGHT = [
  '#2d6a4f',
  '#40916c',
  '#52b788',
  '#23533d',
  '#6b7f75',
  '#8b939c',
  '#a1a1aa',
  '#cbd5e1',
];

export const LiveScanStage: React.FC<LiveScanStageProps> = ({
  progress,
  selectedPath,
  theme,
  onCancelScan,
  compact = false,
}) => {
  const [expanded, setExpanded] = useState(true);
  const canvasWrapRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [canvasSize, setCanvasSize] = useState<{ width: number; height: number }>({
    width: 260,
    height: 260,
  });

  const estimate = useMemo(() => computeScanEstimate(progress), [progress]);
  const phaseLabel = formatScanPhase(progress.phase);
  const targetLabel = progress.root_path || selectedPath || progress.current_path || 'disk';
  const topEntries = useMemo(
    () => sortLiveEntries(progress.live_entries, compact ? 5 : 12, compact ? 0 : 3),
    [progress.live_entries, compact],
  );
  const maxEntryBytes = useMemo(
    () => Math.max(1, topEntries[0]?.bytes ?? 1),
    [topEntries],
  );
  const slices = useMemo(
    () => (compact ? [] : computeLiveSunburstSlices(topEntries, progress.scanned_bytes, 8)),
    [compact, topEntries, progress.scanned_bytes],
  );

  useEffect(() => {
    if (compact) return;
    const el = canvasWrapRef.current;
    if (!el) return;
    const measure = () => {
      const w = Math.floor(el.clientWidth);
      const h = Math.floor(el.clientHeight);
      if (w > 0 && h > 0) {
        setCanvasSize((prev) => (prev.width === w && prev.height === h ? prev : { width: w, height: h }));
      }
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [compact]);

  useEffect(() => {
    if (compact) return;
    const canvas = canvasRef.current;
    if (!canvas || canvasSize.width <= 0 || canvasSize.height <= 0) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.max(1, Math.floor(canvasSize.width * dpr));
    canvas.height = Math.max(1, Math.floor(canvasSize.height * dpr));
    canvas.style.width = `${canvasSize.width}px`;
    canvas.style.height = `${canvasSize.height}px`;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, canvasSize.width, canvasSize.height);

    const minSide = Math.max(160, Math.min(canvasSize.width, canvasSize.height));
    const cx = canvasSize.width / 2;
    const cy = canvasSize.height / 2;
    const outerR = Math.max(68, minSide * 0.42);
    const innerR = Math.max(46, outerR * 0.62);

    const isLight = theme === 'light';
    const strokeBg = isLight ? '#f4f4f5' : '#0f0f10';
    const trackBg = isLight ? '#e4e4e7' : '#232325';
    const hubBg = isLight ? '#ffffff' : '#19191b';
    const hubBorder = isLight ? '#d4d4d8' : '#2a2a2d';
    const textPrimary = isLight ? '#171717' : '#ededed';
    const textSecondary = isLight ? '#525252' : '#a1a1a6';
    const textMuted = isLight ? '#6e6e76' : '#8e8e94';
    const palette = isLight ? LIVE_SLICE_LIGHT : LIVE_SLICE_DARK;

    // Base ring track
    ctx.beginPath();
    ctx.arc(cx, cy, outerR, 0, Math.PI * 2);
    ctx.arc(cx, cy, innerR, Math.PI * 2, 0, true);
    ctx.closePath();
    ctx.fillStyle = trackBg;
    ctx.fill();

    for (let i = 0; i < slices.length; i++) {
      const s = slices[i];
      const a0 = s.startAngle - Math.PI / 2;
      const a1 = s.endAngle - Math.PI / 2;
      ctx.beginPath();
      ctx.arc(cx, cy, outerR, a0, a1);
      ctx.arc(cx, cy, innerR, a1, a0, true);
      ctx.closePath();
      ctx.fillStyle = s.isOther ? trackBg : palette[s.colorIndex % palette.length];
      ctx.fill();
      ctx.strokeStyle = strokeBg;
      ctx.lineWidth = 1.5;
      ctx.stroke();
    }

    // Center hub
    ctx.beginPath();
    ctx.arc(cx, cy, innerR - 2, 0, Math.PI * 2);
    ctx.fillStyle = hubBg;
    ctx.fill();
    ctx.strokeStyle = hubBorder;
    ctx.lineWidth = 1;
    ctx.stroke();

    const valFont = Math.max(12, Math.min(16, Math.round(innerR * 0.27)));
    const subFont = Math.max(10, Math.min(12, Math.round(innerR * 0.19)));

    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillStyle = textPrimary;
    ctx.font = `600 ${valFont}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.fillText(formatBytes(progress.scanned_bytes), cx, cy - subFont * 1.15);

    ctx.fillStyle = textSecondary;
    ctx.font = `500 ${subFont}px -apple-system, BlinkMacSystemFont, "Inter", sans-serif`;
    ctx.fillText(`${progress.scanned_files.toLocaleString()} files`, cx, cy + 2);

    ctx.fillStyle = textMuted;
    ctx.font = `500 ${Math.max(10, subFont - 1)}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.fillText(`${Math.round(progress.scan_rate).toLocaleString()} /s`, cx, cy + subFont * 1.45);
  }, [compact, canvasSize, slices, theme, progress.scanned_bytes, progress.scanned_files, progress.scan_rate]);

  const etaText = estimate.etaSeconds !== null ? formatDuration(estimate.etaSeconds) : null;
  const pctSummary =
    estimate.determinate && estimate.pct !== null
      ? `${estimate.pct.toFixed(0)}%${etaText ? ` · ${etaText} left` : ''}`
      : estimate.volumePct !== null
        ? `${estimate.volumePct.toFixed(0)}% of volume`
        : null;

  if (compact) {
    return (
      <div className="panel-box live-scan-mini" role="status" aria-live="polite">
        <div className="live-scan-mini-head">
          <button
            type="button"
            className="live-scan-mini-toggle"
            aria-expanded={expanded}
            onClick={() => setExpanded((v) => !v)}
          >
            {expanded ? (
              <ChevronDown size={12} strokeWidth={1.5} aria-hidden="true" />
            ) : (
              <ChevronRight size={12} strokeWidth={1.5} aria-hidden="true" />
            )}
            <span className="live-dot" aria-hidden="true" />
            <span>Live scan</span>
            <span className="dsm-badge dsm-badge-accent">{phaseLabel}</span>
          </button>

          <div className="live-scan-meta-right tabular">
            {pctSummary && <strong>{pctSummary}</strong>}
            <span>{formatBytes(progress.scanned_bytes)}</span>
            <span className="text-muted">
              {Math.round(progress.scan_rate).toLocaleString()} files/s
            </span>
          </div>
        </div>

        <progress
          className="dsm-progress"
          max={100}
          value={estimate.determinate && estimate.pct !== null ? estimate.pct : undefined}
          aria-label="Rescan progress"
        />

        {expanded && topEntries.length > 0 && (
          <div className="live-entry-list">
            {topEntries.map((entry) => (
              <div key={entry.path} className="live-entry-row">
                <div className="live-entry-name" title={entry.path}>
                  <span className="row-icon" aria-hidden="true">
                    {entry.is_dir ? (
                      <Folder size={14} strokeWidth={1.5} />
                    ) : (
                      <File size={14} strokeWidth={1.5} />
                    )}
                  </span>
                  <span>{entry.name}</span>
                  {entry.active_workers > 0 && (
                    <span className="live-worker-dot" aria-hidden="true" />
                  )}
                </div>
                <div className="live-entry-bar-track" aria-hidden="true">
                  <div
                    className="live-entry-bar-fill"
                    style={{
                      transform: `scaleX(${Math.max(0.02, Math.min(1, entry.bytes / maxEntryBytes))})`,
                    }}
                  />
                </div>
                <span className="live-entry-size tabular">{formatBytes(entry.bytes)}</span>
                <span className="live-entry-files tabular">
                  {entry.files.toLocaleString()}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>
    );
  }

  return (
    <div className="panel-box live-scan-stage" role="status" aria-live="polite">
      <div className="live-scan-head">
        <div className="live-scan-title-group">
          <span className="live-dot" aria-hidden="true" />
          <span className="live-scan-title mono" title={targetLabel}>
            Scanning {targetLabel}
          </span>
          <span className="dsm-badge dsm-badge-accent">{phaseLabel}</span>
        </div>

        <div className="live-scan-meta-right tabular">
          {pctSummary && <strong>{pctSummary}</strong>}
          <span>{Math.round(progress.scan_rate).toLocaleString()} files/s</span>
          <span className="text-muted">{formatDuration(progress.elapsed_seconds) || '1s'}</span>
          {onCancelScan && (
            <button
              type="button"
              className="dsm-btn dsm-btn-sm dsm-btn-danger"
              onClick={onCancelScan}
            >
              <Square size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>Stop</span>
            </button>
          )}
        </div>
      </div>

      <progress
        className="dsm-progress"
        max={100}
        value={estimate.determinate && estimate.pct !== null ? estimate.pct : undefined}
        aria-label="Scan progress"
      />

      <div className="live-scan-grid">
        <div className="live-entries-panel">
          {topEntries.length > 0 ? (
            <div className="live-entry-list">
              {topEntries.map((entry) => (
                <React.Fragment key={entry.path}>
                  <div className="live-entry-row">
                    <div className="live-entry-name" title={entry.path}>
                      <span className="row-icon" aria-hidden="true">
                        {entry.is_dir ? (
                          <Folder size={14} strokeWidth={1.5} />
                        ) : (
                          <File size={14} strokeWidth={1.5} />
                        )}
                      </span>
                      <span>{entry.name}</span>
                      {entry.active_workers > 0 && (
                        <span className="live-worker-dot" title="Active worker" aria-hidden="true" />
                      )}
                    </div>
                    <div className="live-entry-bar-track" aria-hidden="true">
                      <div
                        className="live-entry-bar-fill"
                        style={{
                          transform: `scaleX(${Math.max(0.02, Math.min(1, entry.bytes / maxEntryBytes))})`,
                        }}
                      />
                    </div>
                    <span className="live-entry-size tabular">{formatBytes(entry.bytes)}</span>
                    <span className="live-entry-files tabular">
                      {entry.files.toLocaleString()}
                    </span>
                  </div>

                  {entry.children &&
                    entry.children.map((sub) => (
                      <div key={sub.path} className="live-entry-row is-sub">
                        <div className="live-entry-name" title={sub.path}>
                          <span className="row-icon" aria-hidden="true">
                            {sub.is_dir ? (
                              <Folder size={12} strokeWidth={1.5} />
                            ) : (
                              <File size={12} strokeWidth={1.5} />
                            )}
                          </span>
                          <span>{sub.name}</span>
                          {sub.active_workers > 0 && (
                            <span className="live-worker-dot" aria-hidden="true" />
                          )}
                        </div>
                        <div className="live-entry-bar-track" aria-hidden="true">
                          <div
                            className="live-entry-bar-fill"
                            style={{
                              transform: `scaleX(${Math.max(0.02, Math.min(1, sub.bytes / Math.max(1, entry.bytes)))})`,
                            }}
                          />
                        </div>
                        <span className="live-entry-size tabular">{formatBytes(sub.bytes)}</span>
                        <span className="live-entry-files tabular">
                          {sub.files.toLocaleString()}
                        </span>
                      </div>
                    ))}
                </React.Fragment>
              ))}
            </div>
          ) : (
            <div className="live-scan-stats tabular">
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Files</span>
                <span className="live-scan-stat-val">{progress.scanned_files.toLocaleString()}</span>
              </div>
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Folders</span>
                <span className="live-scan-stat-val">{progress.scanned_dirs.toLocaleString()}</span>
              </div>
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Size</span>
                <span className="live-scan-stat-val">{formatBytes(progress.scanned_bytes)}</span>
              </div>
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Elapsed</span>
                <span className="live-scan-stat-val">
                  {formatDuration(progress.elapsed_seconds) || '1s'}
                </span>
              </div>
            </div>
          )}
        </div>

        <div className="live-sunburst-panel" ref={canvasWrapRef}>
          <canvas ref={canvasRef} className="treemap-canvas-layer" />
        </div>
      </div>

      {progress.current_path && (
        <div className="live-scan-path mono" title={progress.current_path}>
          {progress.current_path}
        </div>
      )}
    </div>
  );
};
