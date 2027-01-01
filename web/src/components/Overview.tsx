import React, { useState, useMemo, useEffect } from 'react';
import {
  ArrowRight,
  ChevronDown,
  ChevronRight,
  Copy,
  Disc,
  Download,
  ExternalLink,
  FileSpreadsheet,
  FolderOpen,
  FolderTree,
  Grid2x2,
  HardDrive,
  Lock,
  Play,
  Plus,
  Square,
  Trash2,
} from 'lucide-react';
import {
  BloatCategory,
  BloatResponse,
  CollectedItem,
  ProductProfile,
  ScanProgress,
  ScanSnapshot,
  ViewTab,
  VolumeInfo,
} from '../types';
import {
  browseFolderNative,
  fetchBloat,
  findMatchingVolume,
  formatBytes,
  formatDuration,
  getExportUrl,
  getExtensionColor,
  openFullDiskAccess,
} from '../api/client';
import { downloadAuditReport } from '../utils/exportReport';
import { findNodeByPath } from '../utils/treeOps';
import { ContextMenu, isMacPlatform, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

const SYNOLOGY_BLOAT_CATEGORIES: { category: BloatCategory; label: string; filter: string }[] = [
  { category: 'synology_drive', label: '@synologydrive', filter: '@synologydrive' },
  { category: 'recycle_bin', label: '#recycle', filter: '#recycle' },
  { category: 'syno_metadata', label: '@eaDir', filter: '@eaDir' },
  { category: 'docker', label: '@docker', filter: '@docker' },
  { category: 'snapshots', label: '#snapshot', filter: '#snapshot' },
];

interface OverviewProps {
  product: ProductProfile;
  snapshot: ScanSnapshot | null;
  volumes: VolumeInfo[];
  selectedPath: string;
  onNavigateTab: (tab: ViewTab) => void;
  onInspectExtension: (ext: string) => void;
  onInspectDirectoriesFilter: (filter: string) => void;
  onScanPath: (path: string) => void;
  onCancelScan?: () => void;
  onStageItems?: (items: CollectedItem[]) => void;
  onRevealPath?: (path: string) => void;
  onCopyPath?: (path: string) => void;
  onError?: (msg: string) => void;
  scanActive: boolean;
  progress?: ScanProgress;
}

export const Overview: React.FC<OverviewProps> = ({
  product,
  snapshot,
  volumes,
  selectedPath,
  onNavigateTab,
  onInspectExtension,
  onInspectDirectoriesFilter,
  onScanPath,
  onCancelScan,
  onStageItems,
  onRevealPath,
  onCopyPath,
  onError,
  scanActive,
  progress,
}) => {
  const [showAccessDetails, setShowAccessDetails] = useState(false);
  const [bloatResp, setBloatResp] = useState<BloatResponse | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  useEffect(() => {
    if (!snapshot?.id) {
      setBloatResp(null);
      return;
    }
    let active = true;
    fetchBloat(snapshot.id)
      .then((data) => {
        if (active) setBloatResp(data);
      })
      .catch(() => {
        if (active) setBloatResp(null);
      });
    return () => {
      active = false;
    };
  }, [snapshot?.id]);

  const currentVol =
    findMatchingVolume(volumes, snapshot?.root_path || selectedPath) || snapshot?.volume_info;
  const fsLabel =
    currentVol?.filesystem_type && currentVol.filesystem_type !== 'unknown'
      ? currentVol.filesystem_type.toUpperCase()
      : 'Unknown';

  // Top 6 extensions + "Other" for segmented distribution bar
  const distributionSegments = useMemo(() => {
    const exts = snapshot?.extensions || [];
    if (exts.length === 0) return [];
    const top = exts.slice(0, 6).map((e) => ({
      ext: e.ext,
      size: e.size,
      pct: e.percentage,
      color: getExtensionColor(e.ext),
      clickable: true,
    }));
    const otherPct = Math.max(0, 100 - top.reduce((acc, item) => acc + item.pct, 0));
    const otherSize = exts.slice(6).reduce((acc, item) => acc + item.size, 0);
    if (otherSize > 0 && otherPct >= 0.5) {
      top.push({
        ext: 'Other',
        size: otherSize,
        pct: otherPct,
        color: '#52525b',
        clickable: false,
      });
    }
    return top;
  }, [snapshot?.extensions]);

  const handleChooseFolder = async () => {
    try {
      const picked = await browseFolderNative();
      if (picked) {
        onScanPath(picked);
      }
    } catch (err: unknown) {
      onError?.(err instanceof Error ? err.message : 'Failed to open folder picker');
    }
  };

  const showFdaBanner = product.platform === 'macos' && product.full_disk_access === false;

  const fdaBanner = showFdaBanner ? (
    <div className="fda-banner" role="status">
      <span className="fda-banner-msg">
        <Lock size={14} strokeWidth={1.75} className="text-warn" aria-hidden="true" />
        <span>
          Full Disk Access is off. Grant access to scan protected macOS folders.
        </span>
      </span>
      <button
        type="button"
        className="dsm-btn dsm-btn-sm"
        onClick={() => openFullDiskAccess().catch((err: unknown) => onError?.(err instanceof Error ? err.message : 'Could not open Full Disk Access settings'))}
      >
        <ExternalLink size={12} strokeWidth={1.5} aria-hidden="true" />
        <span>Open Full Disk Access</span>
      </button>
    </div>
  ) : null;

  // Zero-state: DaisyDisk-style Drive Cards or focused Live Scan card
  if (!snapshot) {
    const estTotal = progress?.estimated_bytes || 0;
    const estPct =
      scanActive && progress && estTotal > 0
        ? Math.min(99, (progress.scanned_bytes / estTotal) * 100)
        : null;

    return (
      <div className="overview-container">
        {fdaBanner}

        {scanActive && progress ? (
          <div className="panel-box live-scan-card" role="status" aria-live="polite">
            <div className="live-scan-head">
              <div className="live-scan-title">
                <span className="live-dot" aria-hidden="true" />
                <span>Scanning {selectedPath || progress.current_path || 'disk'}</span>
              </div>
              {onCancelScan && (
                <button
                  type="button"
                  className="dsm-btn dsm-btn-danger"
                  onClick={onCancelScan}
                >
                  <Square size={14} strokeWidth={1.75} aria-hidden="true" />
                  <span>Stop</span>
                </button>
              )}
            </div>

            {estPct !== null && (
              <div className="vol-bar-track volume-card-bar" aria-hidden="true">
                <div className="vol-bar-seg vol-bar-primary" style={{ width: `${Math.max(1, estPct)}%` }} />
              </div>
            )}

            <div className="live-scan-stats tabular">
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Files</span>
                <span className="live-scan-stat-val">{progress.scanned_files.toLocaleString()}</span>
              </div>
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Size</span>
                <span className="live-scan-stat-val">{formatBytes(progress.scanned_bytes)}</span>
              </div>
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Rate</span>
                <span className="live-scan-stat-val">
                  {Math.round(progress.scan_rate).toLocaleString()} files/s
                </span>
              </div>
              <div className="live-scan-stat">
                <span className="live-scan-stat-label">Elapsed</span>
                <span className="live-scan-stat-val">
                  {formatDuration(progress.elapsed_seconds) || '1s'}
                </span>
              </div>
            </div>

            {progress.current_path && (
              <div className="live-scan-path mono" title={progress.current_path}>
                {progress.current_path}
              </div>
            )}
          </div>
        ) : (
          <div className="volume-cards-grid">
            {volumes.map((v) => {
              const vTotal = v.total_bytes || 0;
              const vUsed = v.used_bytes || 0;
              const vFree = v.free_bytes || 0;
              const vPurgeable = v.purgeable_bytes || 0;
              const vUsedPct = vTotal > 0 ? Math.min(100, (vUsed / vTotal) * 100) : 0;
              const vPurgePct =
                vTotal > 0 && vPurgeable > 0
                  ? Math.min(Math.max(0, 100 - vUsedPct), (vPurgeable / vTotal) * 100)
                  : 0;
              const vFs =
                v.filesystem_type && v.filesystem_type !== 'unknown'
                  ? v.filesystem_type.toUpperCase()
                  : null;
              const quickShares = (v.shares || []).filter((s) => !s.is_recycle).slice(0, 6);

              return (
                <article
                  key={v.mount_path}
                  className="volume-card"
                  onContextMenu={(e) => {
                    e.preventDefault();
                    const mod = isMacPlatform() ? '⌘' : 'Ctrl+';
                    const items: ContextMenuItem[] = [
                      {
                        id: 'scan-vol',
                        label: `Scan ${v.name}`,
                        icon: <Play size={14} strokeWidth={1.5} />,
                        disabled: scanActive,
                        onSelect: () => onScanPath(v.mount_path),
                      },
                    ];
                    if (product.can_reveal_in_os && onRevealPath) {
                      items.push({
                        id: 'reveal-vol',
                        label: product.reveal_label,
                        icon: <ExternalLink size={14} strokeWidth={1.5} />,
                        separatorBefore: true,
                        onSelect: () => onRevealPath(v.mount_path),
                      });
                    }
                    if (onCopyPath) {
                      items.push({
                        id: 'copy-vol',
                        label: 'Copy Path',
                        icon: <Copy size={14} strokeWidth={1.5} />,
                        shortcut: `${mod}C`,
                        onSelect: () => onCopyPath(v.mount_path),
                      });
                    }
                    setContextMenu({ x: e.clientX, y: e.clientY, title: v.name, items });
                  }}
                >
                  <div className="volume-card-head">
                    <div style={{ minWidth: 0 }}>
                      <div className="volume-card-title" title={v.name}>
                        {v.name}
                      </div>
                      <div className="volume-card-path mono" title={v.mount_path}>
                        {v.mount_path}
                      </div>
                    </div>
                    {vFs && <span className="dsm-badge mono">{vFs}</span>}
                  </div>

                  {vTotal > 0 && (
                    <>
                      <div
                        className="vol-bar-track volume-card-bar"
                        role="img"
                        aria-label={`${formatBytes(vUsed)} used of ${formatBytes(vTotal)}, ${formatBytes(vFree)} free`}
                      >
                        {vUsedPct > 0 && (
                          <div
                            className="vol-bar-seg vol-bar-primary"
                            style={{ width: `${Math.max(0.8, vUsedPct)}%` }}
                            title={`Used: ${formatBytes(vUsed)}`}
                          />
                        )}
                        {vPurgePct > 0 && (
                          <div
                            className="vol-bar-seg vol-bar-purgeable"
                            style={{ width: `${Math.max(0.8, vPurgePct)}%` }}
                            title={`Purgeable: ${formatBytes(vPurgeable)}`}
                          />
                        )}
                      </div>

                      <div className="volume-card-stats tabular">
                        <span>
                          <strong>{formatBytes(vUsed)}</strong> used
                        </span>
                        <span>
                          <strong>{formatBytes(vFree)}</strong> free
                        </span>
                        <span className="text-muted">{formatBytes(vTotal)}</span>
                      </div>

                      {vPurgeable > 0 && (
                        <div className="volume-card-stats tabular" style={{ marginTop: '-6px' }}>
                          <span className="text-warn">
                            {formatBytes(vPurgeable)} purgeable
                          </span>
                        </div>
                      )}
                    </>
                  )}

                  {quickShares.length > 0 && (
                    <div className="volume-card-shares">
                      {quickShares.map((sh) => (
                        <button
                          key={sh.path}
                          type="button"
                          className="volume-share-pill"
                          onClick={() => onScanPath(sh.path)}
                          disabled={scanActive}
                          title={`Scan ${sh.path}`}
                        >
                          <span>{sh.name}</span>
                        </button>
                      ))}
                    </div>
                  )}

                  <div className="volume-card-foot">
                    <span className="tabular text-muted" style={{ fontSize: '12px' }}>
                      {vTotal > 0 ? `${v.percent_used.toFixed(1)}% used` : 'Ready'}
                    </span>
                    <button
                      type="button"
                      className="dsm-btn dsm-btn-sm dsm-btn-primary"
                      disabled={scanActive}
                      onClick={() => onScanPath(v.mount_path)}
                    >
                      <Play size={12} strokeWidth={1.75} aria-hidden="true" />
                      <span>Scan</span>
                    </button>
                  </div>
                </article>
              );
            })}

            {volumes.length === 0 && !product.can_reveal_in_os && (
              <article className="volume-card">
                <div className="volume-card-head">
                  <HardDrive size={18} strokeWidth={1.5} className="text-muted" aria-hidden="true" />
                </div>
                <div className="volume-card-title">No volumes detected</div>
                <p className="text-secondary" style={{ fontSize: '13px' }}>
                  Enter a path above and click Scan.
                </p>
              </article>
            )}
          </div>
        )}

        {!scanActive && product.can_reveal_in_os && (
          <div className="choose-folder-bar">
            <div className="choose-folder-copy">
              <FolderOpen size={16} strokeWidth={1.5} className="text-muted" aria-hidden="true" />
              <span>Scan any other folder, or drop a folder onto this window</span>
            </div>
            <button
              type="button"
              className="dsm-btn dsm-btn-sm"
              disabled={scanActive}
              onClick={handleChooseFolder}
            >
              <FolderOpen size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>Choose Folder…</span>
            </button>
          </div>
        )}

        <ContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
      </div>
    );
  }

  const recycleBytes = snapshot.recycle_bytes ?? 0;
  const hardlinkSaved = snapshot.hardlink_saved_bytes ?? 0;
  const cloudOnlyFiles = snapshot.cloud_only_files ?? 0;
  const cloudOnlyBytes = snapshot.cloud_only_bytes ?? 0;
  const inaccessibleDirs = snapshot.inaccessible_dirs ?? 0;
  const btrfs = snapshot.btrfs_info;
  // Prefer snapshot.bloat_report so live Collector pruning updates Space Radar immediately.
  const bloatReport = snapshot.bloat_report || bloatResp?.bloat_report;
  const primaryPool = bloatResp?.pools?.[0];
  const radarCategories =
    product.bloat_categories.length > 0
      ? product.bloat_categories
      : product.platform === 'synology'
        ? SYNOLOGY_BLOAT_CATEGORIES
        : [];

  const totalBytes = currentVol?.total_bytes ?? 0;
  const usedBytes = currentVol?.used_bytes ?? 0;
  const freeBytes = currentVol?.free_bytes ?? 0;
  const purgeableBytes = currentVol?.purgeable_bytes ?? 0;
  const scannedOnVol = Math.min(usedBytes, snapshot.total_allocated || snapshot.total_bytes);
  const otherUsedBytes = Math.max(0, usedBytes - scannedOnVol);
  const scannedPct = totalBytes > 0 ? Math.min(100, (scannedOnVol / totalBytes) * 100) : 0;
  const otherUsedPct =
    totalBytes > 0 ? Math.min(Math.max(0, 100 - scannedPct), (otherUsedBytes / totalBytes) * 100) : 0;
  const usedPct = totalBytes > 0 ? Math.min(100, (usedBytes / totalBytes) * 100) : 0;
  const occupiedPct = otherUsedBytes > 0 ? Math.min(100, scannedPct + otherUsedPct) : usedPct;
  const purgeablePct =
    totalBytes > 0 && purgeableBytes > 0
      ? Math.min(Math.max(0, 100 - occupiedPct), (purgeableBytes / totalBytes) * 100)
      : 0;

  return (
    <div className="overview-container">
      {fdaBanner}

      <div className="panel-box vol-hero">
        <div className="vol-hero-head">
          <div className="vol-hero-title-group">
            <h2 className="vol-hero-title">{currentVol ? currentVol.name : 'No volume detected'}</h2>
            <div className="vol-hero-sub">
              <span className="mono">{currentVol ? currentVol.mount_path : '—'}</span>
              <span>·</span>
              <span>{fsLabel}</span>
              {btrfs?.is_btrfs && btrfs.compression && btrfs.compression !== 'none' ? (
                <>
                  <span>·</span>
                  <span>{btrfs.compression}</span>
                </>
              ) : null}
            </div>
          </div>

          <div className="vol-hero-cap">
            <div className="vol-hero-cap-box tabular">{currentVol ? formatBytes(totalBytes) : '—'}</div>
            <div className="vol-hero-cap-sub tabular">
              {currentVol ? `${currentVol.percent_used.toFixed(1)}% used` : 'Capacity'}
            </div>
          </div>
        </div>

        <div
          className="vol-bar-track"
          role="img"
          aria-label={
            currentVol
              ? `${formatBytes(usedBytes)} used of ${formatBytes(totalBytes)}, ${formatBytes(freeBytes)} free`
              : 'No volume capacity data'
          }
        >
          {otherUsedBytes > 0 ? (
            <>
              {scannedPct > 0 && (
                <div
                  className="vol-bar-seg vol-bar-primary"
                  style={{ width: `${Math.max(0.6, scannedPct)}%` }}
                  title={`Scanned: ${formatBytes(scannedOnVol)}`}
                />
              )}
              <div
                className="vol-bar-seg vol-bar-other"
                style={{ width: `${otherUsedPct}%` }}
                title={`Other used: ${formatBytes(otherUsedBytes)}`}
              />
            </>
          ) : (
            usedPct > 0 && (
              <div
                className="vol-bar-seg vol-bar-primary"
                style={{ width: `${usedPct}%` }}
                title={`Used: ${formatBytes(usedBytes)}`}
              />
            )
          )}
          {purgeablePct > 0 && (
            <div
              className="vol-bar-seg vol-bar-purgeable"
              style={{ width: `${Math.max(0.6, purgeablePct)}%` }}
              title={`Purgeable: ${formatBytes(purgeableBytes)}`}
            />
          )}
        </div>

        <div className="vol-bar-legend">
          {otherUsedBytes > 0 ? (
            <>
              <div className="vol-legend-item">
                <span className="vol-legend-dot vol-dot-primary" aria-hidden="true" />
                <div>
                  <div className="vol-legend-label">Scanned</div>
                  <div className="vol-legend-val tabular">{formatBytes(scannedOnVol)}</div>
                </div>
              </div>
              <div className="vol-legend-item">
                <span className="vol-legend-dot vol-dot-other" aria-hidden="true" />
                <div>
                  <div className="vol-legend-label">Other used</div>
                  <div className="vol-legend-val tabular">{formatBytes(otherUsedBytes)}</div>
                </div>
              </div>
              <div className="vol-legend-item">
                <span className="vol-legend-dot vol-dot-free" aria-hidden="true" />
                <div>
                  <div className="vol-legend-label">Free</div>
                  <div className="vol-legend-val tabular">{currentVol ? formatBytes(freeBytes) : '—'}</div>
                </div>
              </div>
              {purgeableBytes > 0 && (
                <div className="vol-legend-item" title="macOS APFS purgeable space reclaimable by the OS">
                  <span className="vol-legend-dot vol-dot-purgeable" aria-hidden="true" />
                  <div>
                    <div className="vol-legend-label">Purgeable</div>
                    <div className="vol-legend-val tabular">{formatBytes(purgeableBytes)}</div>
                  </div>
                </div>
              )}
            </>
          ) : (
            <>
              <div className="vol-legend-item">
                <span className="vol-legend-dot vol-dot-primary" aria-hidden="true" />
                <div>
                  <div className="vol-legend-label">Used</div>
                  <div className="vol-legend-val tabular">{currentVol ? formatBytes(usedBytes) : '—'}</div>
                </div>
              </div>
              <div className="vol-legend-item">
                <span className="vol-legend-dot vol-dot-free" aria-hidden="true" />
                <div>
                  <div className="vol-legend-label">Free</div>
                  <div className="vol-legend-val tabular">{currentVol ? formatBytes(freeBytes) : '—'}</div>
                </div>
              </div>
              {purgeableBytes > 0 && (
                <div className="vol-legend-item" title="macOS APFS purgeable space reclaimable by the OS">
                  <span className="vol-legend-dot vol-dot-purgeable" aria-hidden="true" />
                  <div>
                    <div className="vol-legend-label">Purgeable</div>
                    <div className="vol-legend-val tabular">{formatBytes(purgeableBytes)}</div>
                  </div>
                </div>
              )}
            </>
          )}
        </div>
      </div>

      {distributionSegments.length > 0 && (
        <div className="panel-box">
          <h3>Storage composition by file type</h3>
          <div className="dist-bar-wrap">
            <div className="dist-bar-track" role="img" aria-label="Storage share by file extension">
              {distributionSegments.map((seg) => (
                <button
                  key={seg.ext}
                  type="button"
                  className="dist-bar-seg"
                  style={{ width: `${Math.max(1.2, seg.pct)}%`, backgroundColor: seg.color }}
                  aria-label={`${seg.ext}: ${formatBytes(seg.size)} (${seg.pct.toFixed(1)}%)`}
                  title={`${seg.ext}: ${formatBytes(seg.size)} (${seg.pct.toFixed(1)}%)`}
                  onClick={() => seg.clickable && onInspectExtension(seg.ext)}
                />
              ))}
            </div>
            <div className="dist-legend">
              {distributionSegments.map((seg) => (
                <button
                  key={seg.ext}
                  type="button"
                  className="dist-legend-item"
                  onClick={() => seg.clickable && onInspectExtension(seg.ext)}
                >
                  <span className="color-dot" style={{ backgroundColor: seg.color }} />
                  <span className="mono">{seg.ext}</span>
                  <span className="tabular text-muted">{seg.pct.toFixed(1)}%</span>
                </button>
              ))}
            </div>
          </div>
        </div>
      )}

      <div className="overview-split">
        <div className="panel-box">
          <h3>Latest scan summary</h3>
          <div className="summary-list">
            <div className="summary-row">
              <span>Scanned root</span>
              <strong className="mono">{snapshot.root_path}</strong>
            </div>
            <div className="summary-row">
              <span>Total files</span>
              <strong className="tabular">{snapshot.total_files.toLocaleString()}</strong>
            </div>
            <div className="summary-row">
              <span>Total directories</span>
              <strong className="tabular">{snapshot.total_dirs.toLocaleString()}</strong>
            </div>
            <div className="summary-row">
              <span>Logical file size</span>
              <strong className="tabular">{formatBytes(snapshot.total_bytes)}</strong>
            </div>
            <div className="summary-row">
              <span>Physical block allocation</span>
              <strong className="tabular">{formatBytes(snapshot.total_allocated)}</strong>
            </div>
            <div className="summary-row">
              <span>Scan duration</span>
              <strong className="tabular">{snapshot.duration_secs.toFixed(2)}s</strong>
            </div>
            <div className="summary-row">
              <span>Captured</span>
              <strong className="tabular">{new Date(snapshot.created_at).toLocaleString()}</strong>
            </div>
          </div>

          <div className="summary-actions">
            <button
              type="button"
              className="dsm-btn dsm-btn-primary"
              onClick={() => onNavigateTab('sunburst')}
            >
              <Disc size={15} strokeWidth={1.5} />
              <span>Sunburst</span>
              <ArrowRight size={14} strokeWidth={1.5} />
            </button>
            <button
              type="button"
              className="dsm-btn"
              onClick={() => onNavigateTab('treemap')}
            >
              <Grid2x2 size={15} strokeWidth={1.5} />
              <span>Treemap</span>
            </button>
            <button
              type="button"
              className="dsm-btn"
              onClick={() => onNavigateTab('directories')}
            >
              <FolderTree size={15} strokeWidth={1.5} />
              <span>Directories</span>
            </button>
            <button
              type="button"
              className="dsm-btn"
              onClick={() => downloadAuditReport(snapshot, product, currentVol)}
              title="Download standalone HTML/PDF storage audit report"
            >
              <FileSpreadsheet size={15} strokeWidth={1.5} />
              <span>Report</span>
            </button>
            <a className="dsm-btn" href={getExportUrl('csv', snapshot.id)}>
              <Download size={15} strokeWidth={1.5} />
              <span>CSV</span>
            </a>
            <a className="dsm-btn" href={getExportUrl('json', snapshot.id)}>
              <Download size={15} strokeWidth={1.5} />
              <span>JSON</span>
            </a>
          </div>
        </div>

        <div className="panel-box">
          <div className="panel-head-row" style={{ marginBottom: '12px' }}>
            <h3 style={{ margin: 0 }}>{product.radar_title}</h3>
            {primaryPool && (
              <span
                className="dsm-badge"
                title={
                  product.platform === 'synology'
                    ? `Pool ${primaryPool.mount_path}`
                    : primaryPool.mount_path
                }
              >
                {primaryPool.is_rotational ? 'HDD' : 'SSD'} · {primaryPool.fs_type.toUpperCase()}
              </span>
            )}
          </div>

          <div className="summary-list">
            {radarCategories.map(({ category, label, filter }) => {
              const entry = bloatReport?.entries.find((e) => e.category === category);
              const logical =
                entry?.logical_bytes ??
                (category === 'recycle_bin'
                  ? recycleBytes
                  : category === 'syno_metadata'
                    ? snapshot.syno_meta_bytes ?? 0
                    : 0);
              const allocated = entry?.allocated_bytes ?? logical;
              const fileCount = entry?.file_count ?? 0;
              const hasData = logical > 0 || allocated > 0 || fileCount > 0;
              const isTrashCat = category === 'recycle_bin';
              const logicalStr = formatBytes(logical);
              const allocStr = formatBytes(allocated);
              const sizeText =
                logicalStr === allocStr
                  ? logicalStr
                  : `${logicalStr} logical · ${allocStr} alloc`;

              return (
                <div
                  key={category}
                  className="summary-row"
                  onContextMenu={(e) => {
                    if (!hasData) return;
                    e.preventDefault();
                    const items: ContextMenuItem[] = [
                      {
                        id: 'inspect-cat',
                        label: `Inspect ${label}`,
                        icon: <FolderTree size={14} strokeWidth={1.5} />,
                        onSelect: () => onInspectDirectoriesFilter(filter),
                      },
                    ];
                    const firstPath = entry?.paths?.[0];
                    if (firstPath && product.can_reveal_in_os && onRevealPath) {
                      items.push({
                        id: 'reveal-cat',
                        label: product.reveal_label,
                        icon: <ExternalLink size={14} strokeWidth={1.5} />,
                        separatorBefore: true,
                        onSelect: () => onRevealPath(firstPath),
                      });
                    }
                    if (firstPath && onCopyPath) {
                      items.push({
                        id: 'copy-cat',
                        label: 'Copy Path',
                        icon: <Copy size={14} strokeWidth={1.5} />,
                        onSelect: () => onCopyPath(firstPath),
                      });
                    }
                    if (
                      onStageItems &&
                      entry &&
                      entry.paths.length > 0 &&
                      (category === 'recycle_bin' ||
                        category === 'system_caches' ||
                        category === 'developer_data')
                    ) {
                      items.push({
                        id: 'stage-cat',
                        label: 'Stage in Collector',
                        icon: <Plus size={14} strokeWidth={1.75} />,
                        separatorBefore: true,
                        onSelect: () => {
                          const fallbackPerPath = Math.round(logical / entry.paths.length);
                          onStageItems(
                            entry.paths.map((p) => {
                              const found = findNodeByPath(snapshot.root, p);
                              return {
                                path: p,
                                name: p.split(/[\\/]/).filter(Boolean).pop() || p,
                                size: found ? found.size : fallbackPerPath,
                                is_dir: found ? found.is_dir : true,
                              };
                            }),
                          );
                        },
                      });
                    }
                    setContextMenu({ x: e.clientX, y: e.clientY, title: label, items });
                  }}
                >
                  <span className="mono">{label}</span>
                  <div className="bloat-row-val">
                    {hasData ? (
                      <strong className={`tabular ${isTrashCat ? 'text-warn' : ''}`}>
                        {sizeText}
                        {fileCount > 0
                          ? ` (${fileCount.toLocaleString()} ${fileCount === 1 ? 'file' : 'files'})`
                          : ''}
                      </strong>
                    ) : (
                      <span className="tabular text-muted">0 B</span>
                    )}
                    {hasData && (
                      <button
                        type="button"
                        className="dsm-btn dsm-btn-sm"
                        onClick={() => onInspectDirectoriesFilter(filter)}
                      >
                        <Trash2 size={13} strokeWidth={1.5} />
                        <span>Inspect</span>
                      </button>
                    )}
                    {hasData &&
                      onStageItems &&
                      entry &&
                      entry.paths.length > 0 &&
                      (category === 'recycle_bin' ||
                        category === 'system_caches' ||
                        category === 'developer_data') && (
                        <button
                          type="button"
                          className="dsm-btn dsm-btn-sm"
                          onClick={() => {
                            const fallbackPerPath = Math.round(logical / entry.paths.length);
                            onStageItems(
                              entry.paths.map((p) => {
                                const found = findNodeByPath(snapshot.root, p);
                                return {
                                  path: p,
                                  name: p.split(/[\\/]/).filter(Boolean).pop() || p,
                                  size: found ? found.size : fallbackPerPath,
                                  is_dir: found ? found.is_dir : true,
                                };
                              }),
                            );
                          }}
                          title={`Stage ${label} folders in Collector`}
                        >
                          <Plus size={12} strokeWidth={1.75} />
                          <span>Collect</span>
                        </button>
                      )}
                  </div>
                </div>
              );
            })}
            <div className="summary-row">
              <span>Stale files (&gt; {bloatReport?.stale_access_days ?? 365} days)</span>
              {bloatReport && (bloatReport.stale_bytes > 0 || bloatReport.stale_files > 0) ? (
                <strong className="tabular">
                  {formatBytes(bloatReport.stale_bytes)} ({bloatReport.stale_files.toLocaleString()} files)
                </strong>
              ) : (
                <span className="tabular text-muted">0 B</span>
              )}
            </div>
            <div className="summary-row">
              <span>Hardlink deduplication savings</span>
              <strong className="tabular text-positive">{formatBytes(hardlinkSaved)}</strong>
            </div>
            {cloudOnlyFiles > 0 && (
              <div
                className="summary-row"
                title="Cloud placeholders occupy 0 B locally and are never downloaded during scanning or deduplication"
              >
                <span>Cloud-only placeholders</span>
                <strong className="tabular text-secondary">
                  {cloudOnlyFiles.toLocaleString()} {cloudOnlyFiles === 1 ? 'file' : 'files'} ({formatBytes(cloudOnlyBytes)} remote · 0 B local)
                </strong>
              </div>
            )}
            {btrfs?.is_btrfs && (
              <div className="summary-row">
                <span>Btrfs mount options</span>
                <strong className="mono" style={{ fontSize: '12px' }}>
                  {btrfs.compression || 'none'}
                  {btrfs.subvolume ? ` · ${btrfs.subvolume}` : ''}
                </strong>
              </div>
            )}
            {btrfs && (btrfs.unaccounted_gap ?? 0) > 0 && (
              <div className="summary-row">
                <span>Unaccounted volume space</span>
                <strong className="tabular text-secondary">
                  {formatBytes(btrfs.unaccounted_gap || 0)}
                </strong>
              </div>
            )}
            <div className="summary-row">
              <span>Inaccessible folders</span>
              <strong className={`tabular ${inaccessibleDirs > 0 ? 'text-warn' : 'text-positive'}`}>
                {inaccessibleDirs.toLocaleString()}
              </strong>
            </div>
          </div>

          {inaccessibleDirs > 0 && (
            <div className="access-callout">
              <div className="access-callout-header">
                <span className="access-callout-title">
                  <Lock size={15} strokeWidth={1.5} />
                  <span>
                    {inaccessibleDirs} {inaccessibleDirs === 1 ? 'folder was' : 'folders were'} skipped due to permissions
                  </span>
                </span>
                <button
                  type="button"
                  className="dsm-btn dsm-btn-sm"
                  onClick={() => setShowAccessDetails((v) => !v)}
                >
                  {showAccessDetails ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                  <span>{showAccessDetails ? 'Hide' : 'Details'}</span>
                </button>
              </div>
              <p className="text-secondary" style={{ fontSize: '12px', marginTop: '6px' }}>
                {product.platform === 'macos' ? (
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: '8px', flexWrap: 'wrap' }}>
                    <span>
                      On macOS, grant Full Disk Access under System Settings ➔ Privacy &amp; Security ➔ Full Disk Access for <code>{product.name}</code>.
                    </span>
                    <button
                      type="button"
                      className="dsm-btn dsm-btn-sm"
                      onClick={() =>
                        openFullDiskAccess().catch((err: unknown) =>
                          onError?.(
                            err instanceof Error
                              ? err.message
                              : 'Could not open Full Disk Access settings',
                          ),
                        )
                      }
                    >
                      <ExternalLink size={12} strokeWidth={1.5} />
                      <span>Open Full Disk Access</span>
                    </button>
                  </span>
                ) : product.platform === 'linux' ? (
                  <>
                    Some system folders require elevated read permissions or group membership to inspect.
                  </>
                ) : product.platform === 'windows' ? (
                  <>
                    Protected system directories require Administrator access to inspect.
                  </>
                ) : (
                  <>
                    On Synology DSM 7, grant read-only access under Control Panel ➔ Shared Folder ➔ Edit ➔ Permissions ➔ System internal user ➔ <code>syn-dirstat</code>.
                  </>
                )}
              </p>
              {showAccessDetails && snapshot.access_errors && snapshot.access_errors.length > 0 && (
                <div className="access-error-list">
                  {snapshot.access_errors.map((ae) => (
                    <div key={ae.path}>{ae.path}</div>
                  ))}
                </div>
              )}
            </div>
          )}
        </div>
      </div>
      <ContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
    </div>
  );
};
