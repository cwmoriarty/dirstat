import React, { useState, useMemo, useEffect } from 'react';
import {
  ChevronDown,
  ChevronRight,
  Copy,
  Disc,
  Download,
  ExternalLink,
  Eye,
  File,
  FileSpreadsheet,
  Folder,
  FolderOpen,
  FolderTree,
  Grid2x2,
  HardDrive,
  Lock,
  Play,
  Plus,
  RefreshCw,
  Terminal,
} from 'lucide-react';
import {
  BloatCategory,
  BloatEntry,
  BloatResponse,
  CollectedItem,
  FileNode,
  ProductProfile,
  ScanProgress,
  ScanSnapshot,
  VolumeInfo,
} from '../types';
import {
  browseFolderNative,
  fetchBloat,
  findMatchingVolume,
  formatBytes,
  getExportUrl,
  getExtensionColor,
  openFullDiskAccess,
} from '../api/client';
import { downloadAuditReport } from '../utils/exportReport';
import { findNodeByPath } from '../utils/treeOps';
import { isBloatEntryCollectible } from '../utils/bloatSafety';
import { LiveScanStage } from './LiveScanStage';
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
  theme: 'dark' | 'light';
  snapshot: ScanSnapshot | null;
  volumes: VolumeInfo[];
  selectedPath: string;
  onInspectExtension: (ext: string) => void;
  onInspectBloatEntry: (entry: BloatEntry | undefined, label: string, fallbackFilter: string) => void;
  onOpenInSunburst: (path: string) => void;
  onOpenInTreemap: (path: string) => void;
  onScanPath: (path: string) => void;
  onCancelScan?: () => void;
  onRefreshVolumes?: () => void;
  onStageItems?: (items: CollectedItem[]) => void;
  onRevealPath?: (path: string) => void;
  onOpenInTerminal?: (path: string) => void;
  onQuickLook?: (path: string) => void;
  onCopyPath?: (path: string) => void;
  onError?: (msg: string) => void;
  scanActive: boolean;
  progress?: ScanProgress;
}

export const Overview: React.FC<OverviewProps> = ({
  product,
  theme,
  snapshot,
  volumes,
  selectedPath,
  onInspectExtension,
  onInspectBloatEntry,
  onOpenInSunburst,
  onOpenInTreemap,
  onScanPath,
  onCancelScan,
  onRefreshVolumes,
  onStageItems,
  onRevealPath,
  onOpenInTerminal,
  onQuickLook,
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

  // Top 8 direct children for the Top folders panel
  const topFolders = useMemo(() => {
    const kids = snapshot?.root?.children;
    if (!kids || kids.length === 0) return [];
    return [...kids]
      .filter((c) => !c.is_aggregate && c.size > 0)
      .sort((a, b) => b.size - a.size)
      .slice(0, 8);
  }, [snapshot?.root?.children]);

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

  const openNodeMenu = (node: FileNode, x: number, y: number) => {
    const mod = isMacPlatform() ? '⌘' : 'Ctrl+';
    const items: ContextMenuItem[] = [];
    if (node.is_dir) {
      items.push({
        id: 'sunburst-node',
        label: 'Open in Sunburst',
        icon: <Disc size={14} strokeWidth={1.5} />,
        onSelect: () => onOpenInSunburst(node.path),
      });
      items.push({
        id: 'treemap-node',
        label: 'Open in Treemap',
        icon: <Grid2x2 size={14} strokeWidth={1.5} />,
        onSelect: () => onOpenInTreemap(node.path),
      });
    }
    if (!node.is_dir && product.can_quick_look && onQuickLook) {
      items.push({
        id: 'quicklook-node',
        label: 'Quick Look',
        icon: <Eye size={14} strokeWidth={1.5} />,
        shortcut: 'Space',
        separatorBefore: items.length > 0,
        onSelect: () => onQuickLook(node.path),
      });
    }
    if (product.can_reveal_in_os && onRevealPath) {
      items.push({
        id: 'reveal-node',
        label: product.reveal_label,
        icon: <ExternalLink size={14} strokeWidth={1.5} />,
        separatorBefore: items.length > 0 && !(product.can_quick_look && !node.is_dir),
        onSelect: () => onRevealPath(node.path),
      });
    }
    if (product.can_open_terminal && onOpenInTerminal) {
      items.push({
        id: 'terminal-node',
        label: 'Open in Terminal',
        icon: <Terminal size={14} strokeWidth={1.5} />,
        onSelect: () => onOpenInTerminal(node.path),
      });
    }
    if (onCopyPath) {
      items.push({
        id: 'copy-node',
        label: 'Copy Path',
        icon: <Copy size={14} strokeWidth={1.5} />,
        shortcut: `${mod}C`,
        onSelect: () => onCopyPath(node.path),
      });
    }
    if (onStageItems) {
      items.push({
        id: 'stage-node',
        label: 'Stage in Collector',
        icon: <Plus size={14} strokeWidth={1.5} />,
        separatorBefore: true,
        onSelect: () =>
          onStageItems([
            {
              path: node.path,
              name: node.name,
              size: node.size,
              is_dir: node.is_dir,
            },
          ]),
      });
    }
    setContextMenu({ x, y, title: node.name, items });
  };

  const showFdaBanner = product.platform === 'macos' && product.full_disk_access === false;

  const fdaBanner = showFdaBanner ? (
    <div className="fda-banner" role="status">
      <span className="fda-banner-msg">
        <Lock size={14} strokeWidth={1.5} className="text-warn" aria-hidden="true" />
        <span>Full Disk Access is off</span>
      </span>
      <button
        type="button"
        className="dsm-btn dsm-btn-sm"
        onClick={() =>
          openFullDiskAccess().catch((err: unknown) =>
            onError?.(err instanceof Error ? err.message : 'Could not open Full Disk Access settings'),
          )
        }
      >
        <ExternalLink size={14} strokeWidth={1.5} aria-hidden="true" />
        <span>Open Settings</span>
      </button>
    </div>
  ) : null;

  // Zero-state: Live scan stage or volume cards
  if (!snapshot) {
    return (
      <div className="overview-container">
        {fdaBanner}

        {scanActive && progress ? (
          <LiveScanStage
            progress={progress}
            selectedPath={selectedPath}
            theme={theme}
          />
        ) : (
          <>
            <div className="volumes-section-head">
              <h2>Volumes</h2>
              <div className="volumes-section-actions">
                {product.can_reveal_in_os && (
                  <button
                    type="button"
                    className="dsm-btn dsm-btn-sm"
                    disabled={scanActive}
                    onClick={handleChooseFolder}
                  >
                    <FolderOpen size={14} strokeWidth={1.5} aria-hidden="true" />
                    <span>Choose folder</span>
                  </button>
                )}
                {onRefreshVolumes && (
                  <button
                    type="button"
                    className="icon-square-btn"
                    onClick={onRefreshVolumes}
                    aria-label="Refresh volumes"
                    title="Refresh volumes"
                  >
                    <RefreshCw size={14} strokeWidth={1.5} aria-hidden="true" />
                  </button>
                )}
              </div>
            </div>

            <div className="volume-cards-grid">
              {volumes.map((v) => {
                const vTotal = v.total_bytes || 0;
                const vUsed = v.used_bytes || 0;
                const vFree = v.free_bytes || 0;
                const vPurgeable = Math.min(vUsed, v.purgeable_bytes || 0);
                const vNonPurgeableUsed = Math.max(0, vUsed - vPurgeable);
                const vUsedPct = vTotal > 0 ? Math.min(100, (vNonPurgeableUsed / vTotal) * 100) : 0;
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
                      if (product.can_open_terminal && onOpenInTerminal) {
                        items.push({
                          id: 'terminal-vol',
                          label: 'Open in Terminal',
                          icon: <Terminal size={14} strokeWidth={1.5} />,
                          onSelect: () => onOpenInTerminal(v.mount_path),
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
                          aria-label={`${formatBytes(vNonPurgeableUsed)} used, ${formatBytes(vFree)} free of ${formatBytes(vTotal)}`}
                        >
                          {vUsedPct > 0 && (
                            <div
                              className="vol-bar-seg vol-bar-primary"
                              style={{ transform: `scaleX(${Math.max(0.008, vUsedPct / 100)})` }}
                              title={`Used: ${formatBytes(vNonPurgeableUsed)}`}
                            />
                          )}
                          {vPurgePct > 0 && (
                            <div
                              className="vol-bar-seg vol-bar-purgeable"
                              style={{
                                transform: `translateX(${vUsedPct}%) scaleX(${Math.max(0.008, vPurgePct / 100)})`,
                              }}
                              title={`Purgeable: ${formatBytes(vPurgeable)}`}
                            />
                          )}
                        </div>

                        <div className="volume-card-stats tabular">
                          <span>
                            <strong>{formatBytes(vNonPurgeableUsed)}</strong> used
                          </span>
                          <span>
                            <strong>{formatBytes(vFree)}</strong> free
                          </span>
                          <span className="text-muted">{formatBytes(vTotal)}</span>
                        </div>

                        {vPurgeable > 0 && (
                          <div className="volume-card-stats tabular" style={{ marginTop: '-4px' }}>
                            <span className="text-warn">{formatBytes(vPurgeable)} purgeable</span>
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
                            title={sh.path}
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
                        <Play size={14} strokeWidth={1.5} aria-hidden="true" />
                        <span>Scan</span>
                      </button>
                    </div>
                  </article>
                );
              })}

              {volumes.length === 0 && (
                <article className="volume-card">
                  <div className="volume-card-head">
                    <HardDrive size={16} strokeWidth={1.5} className="text-muted" aria-hidden="true" />
                  </div>
                  <div className="volume-card-title">No volumes detected</div>
                </article>
              )}
            </div>
          </>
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
  const purgeableBytes = Math.min(usedBytes, currentVol?.purgeable_bytes ?? 0);
  const nonPurgeableUsed = Math.max(0, usedBytes - purgeableBytes);
  const scannedOnVol = Math.min(nonPurgeableUsed, snapshot.total_allocated || snapshot.total_bytes);
  const otherUsedBytes = Math.max(0, nonPurgeableUsed - scannedOnVol);

  const scannedPct = totalBytes > 0 ? Math.min(100, (scannedOnVol / totalBytes) * 100) : 0;
  const otherUsedPct =
    totalBytes > 0 ? Math.min(Math.max(0, 100 - scannedPct), (otherUsedBytes / totalBytes) * 100) : 0;
  const usedPct = totalBytes > 0 ? Math.min(100, (nonPurgeableUsed / totalBytes) * 100) : 0;
  const occupiedPct = otherUsedBytes > 0 ? Math.min(100, scannedPct + otherUsedPct) : usedPct;
  const purgeablePct =
    totalBytes > 0 && purgeableBytes > 0
      ? Math.min(Math.max(0, 100 - occupiedPct), (purgeableBytes / totalBytes) * 100)
      : 0;

  const rootTotalForFolders = Math.max(1, snapshot.root?.size || snapshot.total_bytes || 1);
  const maxFolderBytes = Math.max(1, topFolders[0]?.size ?? 1);

  return (
    <div className="overview-container">
      {fdaBanner}

      {scanActive && progress && (
        <LiveScanStage
          compact
          progress={progress}
          selectedPath={selectedPath}
          theme={theme}
          onCancelScan={onCancelScan}
        />
      )}

      <div className="panel-box vol-hero">
        <div className="vol-hero-head">
          <div className="vol-hero-title-group">
            <div className="vol-hero-title-row">
              <h2 className="vol-hero-title">{currentVol ? currentVol.name : 'No volume detected'}</h2>
              {onRefreshVolumes && (
                <button
                  type="button"
                  className="icon-square-btn"
                  onClick={onRefreshVolumes}
                  aria-label="Refresh volumes"
                  title="Refresh volumes"
                >
                  <RefreshCw size={14} strokeWidth={1.5} aria-hidden="true" />
                </button>
              )}
            </div>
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
              ? `${formatBytes(nonPurgeableUsed)} used, ${formatBytes(freeBytes)} free of ${formatBytes(totalBytes)}`
              : 'No volume capacity data'
          }
        >
          {otherUsedBytes > 0 ? (
            <>
              {scannedPct > 0 && (
                <div
                  className="vol-bar-seg vol-bar-primary"
                  style={{ transform: `scaleX(${Math.max(0.006, scannedPct / 100)})` }}
                  title={`Scanned: ${formatBytes(scannedOnVol)}`}
                />
              )}
              <div
                className="vol-bar-seg vol-bar-other"
                style={{
                  transform: `translateX(${scannedPct}%) scaleX(${Math.max(0.004, otherUsedPct / 100)})`,
                }}
                title={`Other used: ${formatBytes(otherUsedBytes)}`}
              />
            </>
          ) : (
            usedPct > 0 && (
              <div
                className="vol-bar-seg vol-bar-primary"
                style={{ transform: `scaleX(${Math.max(0.006, usedPct / 100)})` }}
                title={`Used: ${formatBytes(nonPurgeableUsed)}`}
              />
            )
          )}
          {purgeablePct > 0 && (
            <div
              className="vol-bar-seg vol-bar-purgeable"
              style={{
                transform: `translateX(${occupiedPct}%) scaleX(${Math.max(0.006, purgeablePct / 100)})`,
              }}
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
            </>
          ) : (
            <div className="vol-legend-item">
              <span className="vol-legend-dot vol-dot-primary" aria-hidden="true" />
              <div>
                <div className="vol-legend-label">Used</div>
                <div className="vol-legend-val tabular">
                  {currentVol ? formatBytes(nonPurgeableUsed) : '—'}
                </div>
              </div>
            </div>
          )}
          {purgeableBytes > 0 && (
            <div className="vol-legend-item" title="APFS purgeable space">
              <span className="vol-legend-dot vol-dot-purgeable" aria-hidden="true" />
              <div>
                <div className="vol-legend-label">Purgeable</div>
                <div className="vol-legend-val tabular">{formatBytes(purgeableBytes)}</div>
              </div>
            </div>
          )}
          <div className="vol-legend-item">
            <span className="vol-legend-dot vol-dot-free" aria-hidden="true" />
            <div>
              <div className="vol-legend-label">Free</div>
              <div className="vol-legend-val tabular">{currentVol ? formatBytes(freeBytes) : '—'}</div>
            </div>
          </div>
        </div>
      </div>

      <div className="overview-asymmetric">
        {topFolders.length > 0 && (
          <div className="panel-box">
            <h3>Top folders</h3>
            <div className="top-folders-list">
              {topFolders.map((item) => {
                const pct = (item.size / rootTotalForFolders) * 100;
                const barScale = Math.max(0.02, Math.min(1, item.size / maxFolderBytes));
                return (
                  <button
                    key={item.path}
                    type="button"
                    className="top-folder-row"
                    title={item.path}
                    onClick={() => {
                      if (item.is_dir) {
                        onOpenInSunburst(item.path);
                      } else if (product.can_quick_look && onQuickLook) {
                        onQuickLook(item.path);
                      } else if (onRevealPath) {
                        onRevealPath(item.path);
                      }
                    }}
                    onContextMenu={(e) => {
                      e.preventDefault();
                      openNodeMenu(item, e.clientX, e.clientY);
                    }}
                  >
                    <span className="top-folder-name">
                      <span className="row-icon" aria-hidden="true">
                        {item.is_dir ? (
                          <Folder size={14} strokeWidth={1.5} />
                        ) : (
                          <File size={14} strokeWidth={1.5} />
                        )}
                      </span>
                      <span>{item.name}</span>
                    </span>
                    <span className="top-folder-bar-track" aria-hidden="true">
                      <span
                        className="top-folder-bar-fill"
                        style={{ display: 'block', transform: `scaleX(${barScale})` }}
                      />
                    </span>
                    <span className="top-folder-size tabular">{formatBytes(item.size)}</span>
                    <span className="top-folder-pct tabular">{pct.toFixed(1)}%</span>
                  </button>
                );
              })}
            </div>
          </div>
        )}

        <div className="panel-box">
          <h3>Scan summary</h3>
          <div className="summary-list">
            <div className="summary-row">
              <span>Root</span>
              <strong className="mono">{snapshot.root_path}</strong>
            </div>
            <div className="summary-row">
              <span>Files</span>
              <strong className="tabular">{snapshot.total_files.toLocaleString()}</strong>
            </div>
            <div className="summary-row">
              <span>Folders</span>
              <strong className="tabular">{snapshot.total_dirs.toLocaleString()}</strong>
            </div>
            <div className="summary-row">
              <span>Logical</span>
              <strong className="tabular">{formatBytes(snapshot.total_bytes)}</strong>
            </div>
            <div className="summary-row">
              <span>On disk</span>
              <strong className="tabular">{formatBytes(snapshot.total_allocated)}</strong>
            </div>
            <div className="summary-row">
              <span>Duration</span>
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
              className="dsm-btn dsm-btn-sm"
              onClick={() => downloadAuditReport(snapshot, product, currentVol)}
            >
              <FileSpreadsheet size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>Report</span>
            </button>
            <a className="dsm-btn dsm-btn-sm" href={getExportUrl('csv', snapshot.id)}>
              <Download size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>CSV</span>
            </a>
            <a className="dsm-btn dsm-btn-sm" href={getExportUrl('json', snapshot.id)}>
              <Download size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>JSON</span>
            </a>
          </div>
        </div>
      </div>

      {distributionSegments.length > 0 && (
        <div className="panel-box">
          <h3>File types</h3>
          <div className="dist-bar-wrap">
            <div className="dist-bar-track" role="img" aria-label="Storage share by file type">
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

      <div className="panel-box">
        <div className="panel-head-row" style={{ marginBottom: '12px' }}>
          <h3 style={{ margin: 0 }}>{product.radar_title}</h3>
          {primaryPool && (
            <span className="dsm-badge" title={primaryPool.mount_path}>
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
            const canCollect = hasData && Boolean(onStageItems) && isBloatEntryCollectible(entry, category);
            const logicalStr = formatBytes(logical);
            const allocStr = formatBytes(allocated);
            const sizeText =
              logicalStr === allocStr ? logicalStr : `${logicalStr} · ${allocStr} on disk`;

            const stageEntry = () => {
              if (!onStageItems || !entry || entry.paths.length === 0) return;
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
            };

            return (
              <div
                key={category}
                className="bloat-row"
                onContextMenu={(e) => {
                  if (!hasData) return;
                  e.preventDefault();
                  const items: ContextMenuItem[] = [
                    {
                      id: 'inspect-cat',
                      label: `Inspect ${label}`,
                      icon: <FolderTree size={14} strokeWidth={1.5} />,
                      onSelect: () => onInspectBloatEntry(entry, label, filter),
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
                  if (firstPath && product.can_open_terminal && onOpenInTerminal) {
                    items.push({
                      id: 'terminal-cat',
                      label: 'Open in Terminal',
                      icon: <Terminal size={14} strokeWidth={1.5} />,
                      onSelect: () => onOpenInTerminal(firstPath),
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
                  if (canCollect) {
                    items.push({
                      id: 'stage-cat',
                      label: 'Stage in Collector',
                      icon: <Plus size={14} strokeWidth={1.5} />,
                      separatorBefore: true,
                      onSelect: stageEntry,
                    });
                  }
                  setContextMenu({ x: e.clientX, y: e.clientY, title: label, items });
                }}
              >
                <span className="bloat-row-label mono" title={label}>
                  {label}
                </span>

                <span className={`bloat-row-size tabular ${hasData && isTrashCat ? 'text-warn' : hasData ? '' : 'text-muted'}`}>
                  {hasData ? (
                    <>
                      {sizeText}
                      {fileCount > 0 ? (
                        <span className="text-muted"> ({fileCount.toLocaleString()})</span>
                      ) : null}
                    </>
                  ) : (
                    '0 B'
                  )}
                </span>

                <div className="bloat-row-actions">
                  {hasData && (
                    <button
                      type="button"
                      className="dsm-btn dsm-btn-sm"
                      onClick={() => onInspectBloatEntry(entry, label, filter)}
                    >
                      <FolderTree size={14} strokeWidth={1.5} aria-hidden="true" />
                      <span>Inspect</span>
                    </button>
                  )}
                  {canCollect && (
                    <button
                      type="button"
                      className="dsm-btn dsm-btn-sm"
                      onClick={stageEntry}
                      title={`Stage ${label} in Collector`}
                    >
                      <Plus size={14} strokeWidth={1.5} aria-hidden="true" />
                      <span>Collect</span>
                    </button>
                  )}
                </div>
              </div>
            );
          })}

          <div className="summary-row">
            <span>Stale (&gt; {bloatReport?.stale_access_days ?? 365}d)</span>
            {bloatReport && (bloatReport.stale_bytes > 0 || bloatReport.stale_files > 0) ? (
              <strong className="tabular">
                {formatBytes(bloatReport.stale_bytes)} ({bloatReport.stale_files.toLocaleString()})
              </strong>
            ) : (
              <span className="tabular text-muted">0 B</span>
            )}
          </div>
          <div className="summary-row">
            <span>Hardlink savings</span>
            <strong className="tabular text-positive">{formatBytes(hardlinkSaved)}</strong>
          </div>
          {cloudOnlyFiles > 0 && (
            <div className="summary-row">
              <span>Cloud-only</span>
              <strong className="tabular text-secondary">
                {cloudOnlyFiles.toLocaleString()} ({formatBytes(cloudOnlyBytes)} remote · 0 B local)
              </strong>
            </div>
          )}
          {btrfs?.is_btrfs && (
            <div className="summary-row">
              <span>Btrfs</span>
              <strong className="mono" style={{ fontSize: '12px' }}>
                {btrfs.compression || 'none'}
                {btrfs.subvolume ? ` · ${btrfs.subvolume}` : ''}
              </strong>
            </div>
          )}
          {btrfs && (btrfs.unaccounted_gap ?? 0) > 0 && (
            <div className="summary-row">
              <span>Unaccounted space</span>
              <strong className="tabular text-secondary">
                {formatBytes(btrfs.unaccounted_gap || 0)}
              </strong>
            </div>
          )}
          <div className="summary-row">
            <span>Skipped folders</span>
            <strong className={`tabular ${inaccessibleDirs > 0 ? 'text-warn' : 'text-positive'}`}>
              {inaccessibleDirs.toLocaleString()}
            </strong>
          </div>
        </div>

        {inaccessibleDirs > 0 && (
          <div className="access-callout">
            <div className="access-callout-header">
              <span className="access-callout-title">
                <Lock size={14} strokeWidth={1.5} aria-hidden="true" />
                <span>
                  {inaccessibleDirs} {inaccessibleDirs === 1 ? 'folder' : 'folders'} skipped
                </span>
              </span>
              <div style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
                {product.platform === 'macos' && (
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
                    <ExternalLink size={14} strokeWidth={1.5} aria-hidden="true" />
                    <span>Full Disk Access</span>
                  </button>
                )}
                <button
                  type="button"
                  className="dsm-btn dsm-btn-sm"
                  onClick={() => setShowAccessDetails((v) => !v)}
                >
                  {showAccessDetails ? (
                    <ChevronDown size={12} strokeWidth={1.5} aria-hidden="true" />
                  ) : (
                    <ChevronRight size={12} strokeWidth={1.5} aria-hidden="true" />
                  )}
                  <span>{showAccessDetails ? 'Hide' : 'Paths'}</span>
                </button>
              </div>
            </div>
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

      <ContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
    </div>
  );
};
