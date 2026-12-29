import React, { useState, useMemo, useEffect } from 'react';
import {
  ArrowRight,
  ChevronDown,
  ChevronRight,
  Disc,
  Download,
  ExternalLink,
  FileSpreadsheet,
  FolderTree,
  Grid2x2,
  Lock,
  Plus,
  Trash2,
} from 'lucide-react';
import { BloatCategory, BloatResponse, CollectedItem, ProductProfile, ScanSnapshot, ViewTab, VolumeInfo } from '../types';
import { fetchBloat, findMatchingVolume, formatBytes, getExportUrl, getExtensionColor, openFullDiskAccess } from '../api/client';
import { downloadAuditReport } from '../utils/exportReport';

const BLOAT_CATEGORIES: { category: BloatCategory; label: string; filter: string }[] = [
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
  onStageItems?: (items: CollectedItem[]) => void;
  scanActive: boolean;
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
  onStageItems,
  scanActive,
}) => {
  const [showAccessDetails, setShowAccessDetails] = useState(false);
  const [bloatResp, setBloatResp] = useState<BloatResponse | null>(null);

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

  const recycleBytes = snapshot?.recycle_bytes ?? 0;
  const hardlinkSaved = snapshot?.hardlink_saved_bytes ?? 0;
  const cloudOnlyFiles = snapshot?.cloud_only_files ?? 0;
  const cloudOnlyBytes = snapshot?.cloud_only_bytes ?? 0;
  const inaccessibleDirs = snapshot?.inaccessible_dirs ?? 0;
  const btrfs = snapshot?.btrfs_info;
  const bloatReport = bloatResp?.bloat_report || snapshot?.bloat_report;
  const primaryPool = bloatResp?.pools?.[0];

  const totalBytes = currentVol?.total_bytes ?? 0;
  const usedBytes = currentVol?.used_bytes ?? 0;
  const freeBytes = currentVol?.free_bytes ?? 0;
  const purgeableBytes = currentVol?.purgeable_bytes ?? 0;
  const scannedOnVol = snapshot ? Math.min(usedBytes, snapshot.total_allocated || snapshot.total_bytes) : 0;
  const otherUsedBytes = snapshot ? Math.max(0, usedBytes - scannedOnVol) : 0;
  const scannedPct = totalBytes > 0 ? (scannedOnVol / totalBytes) * 100 : 0;
  const otherUsedPct = totalBytes > 0 ? (otherUsedBytes / totalBytes) * 100 : 0;
  const usedPct = totalBytes > 0 ? (usedBytes / totalBytes) * 100 : 0;

  return (
    <div className="overview-container">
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
          {snapshot && otherUsedBytes > 0 ? (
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
                style={{ width: `${Math.min(100 - scannedPct, otherUsedPct)}%` }}
                title={`Other used: ${formatBytes(otherUsedBytes)}`}
              />
            </>
          ) : (
            usedPct > 0 && (
              <div
                className="vol-bar-seg vol-bar-primary"
                style={{ width: `${Math.min(100, usedPct)}%` }}
                title={`Used: ${formatBytes(usedBytes)}`}
              />
            )
          )}
        </div>

        <div className="vol-bar-legend">
          {snapshot && otherUsedBytes > 0 ? (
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
          {snapshot ? (
            <>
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
            </>
          ) : (
            <div className="quick-start">
              <p className="text-secondary">
                {product.platform === 'synology'
                  ? 'Pick a volume or shared folder to map. Scans are read-only and run in the background.'
                  : 'Pick a drive or folder to map. Scans are read-only and run in the background.'}
              </p>
              <div className="quick-start-list">
                {volumes.flatMap((v) => [
                  { key: v.mount_path, label: v.name, path: v.mount_path, used: v.used_bytes, isVolume: true },
                  ...(v.shares || [])
                    .filter((sh) => !sh.is_recycle)
                    .slice(0, 8)
                    .map((sh) => ({ key: sh.path, label: sh.name, path: sh.path, used: 0, isVolume: false })),
                ]).map((item) => (
                  <div key={item.key} className={`quick-start-row ${item.isVolume ? '' : 'is-share'}`}>
                    <div className="quick-start-label">
                      <span>{item.label}</span>
                      <span className="mono text-muted">{item.path}</span>
                    </div>
                    {item.isVolume && item.used > 0 && (
                      <span className="tabular text-muted">{formatBytes(item.used)} used</span>
                    )}
                    <button
                      type="button"
                      className={`dsm-btn dsm-btn-sm ${item.isVolume ? 'dsm-btn-primary' : ''}`}
                      disabled={scanActive}
                      onClick={() => onScanPath(item.path)}
                    >
                      Scan
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>

        <div className="panel-box">
          <div className="panel-head-row" style={{ marginBottom: '12px' }}>
            <h3 style={{ margin: 0 }}>{product.radar_title}</h3>
            {primaryPool && (
              <span className="dsm-badge" title={`Pool ${primaryPool.mount_path}`}>
                {primaryPool.is_rotational ? 'HDD' : 'SSD'} · {primaryPool.fs_type.toUpperCase()}
              </span>
            )}
          </div>
          {snapshot ? (
            <>
              <div className="summary-list">
                {(product.bloat_categories.length > 0 ? product.bloat_categories : BLOAT_CATEGORIES).map(({ category, label, filter }) => {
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
                  return (
                    <div key={category} className="summary-row">
                      <span className="mono">{label}</span>
                      <div className="bloat-row-val">
                        {hasData ? (
                          <strong className={`tabular ${isTrashCat ? 'text-warn' : ''}`}>
                            {formatBytes(logical)} logical · {formatBytes(allocated)} alloc
                            {fileCount > 0 ? ` (${fileCount.toLocaleString()} ${fileCount === 1 ? 'file' : 'files'})` : ''}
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
                                const perPathBytes = Math.round(logical / entry.paths.length);
                                onStageItems(
                                  entry.paths.map((p) => ({
                                    path: p,
                                    name: p.split('/').filter(Boolean).pop() || p,
                                    size: perPathBytes,
                                    is_dir: true,
                                  })),
                                );
                              }}
                              title={`Stage ${label} folders in Collector Tray`}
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
                  <span>
                    Stale files (&gt; {bloatReport?.stale_access_days ?? 365} days)
                  </span>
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
                  <div className="summary-row" title="Cloud placeholders occupy 0 B locally and are never downloaded during scanning or deduplication">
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
                          onClick={() => openFullDiskAccess().catch(() => {})}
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
            </>
          ) : (
            <ul className="insight-list">
              <li>
                <strong>Hardlink deduplication:</strong> Shared inodes are counted once in physical allocation while keeping logical sizes intact.
              </li>
              {product.platform === 'macos' ? (
                <>
                  <li>
                    <strong>macOS Space Radar:</strong> Tracks <code>Library/Caches</code>, Xcode <code>DerivedData</code>, simulators, containers, and <code>.Trash</code>.
                  </li>
                  <li>
                    <strong>Safe cleanup:</strong> Stage files in the Collector Tray and move them to macOS Trash, or reveal any item directly in Finder.
                  </li>
                </>
              ) : product.platform === 'linux' ? (
                <>
                  <li>
                    <strong>Linux Space Radar:</strong> Tracks package caches, systemd journals, Docker/Podman storage, snapshots, and FreeDesktop Trash.
                  </li>
                  <li>
                    <strong>Safe cleanup:</strong> Stage files in the Collector Tray, move them to Trash, or reclaim space via Btrfs reflink deduplication.
                  </li>
                </>
              ) : product.platform === 'windows' ? (
                <>
                  <li>
                    <strong>Windows Space Radar:</strong> Tracks <code>$Recycle.Bin</code>, temp caches, build directories, WSL/Docker data, and <code>Windows.old</code>.
                  </li>
                  <li>
                    <strong>Safe cleanup:</strong> Stage files in the Collector Tray and move them to Recycle Bin, or show any item in File Explorer.
                  </li>
                </>
              ) : (
                <>
                  <li>
                    <strong>Btrfs CoW and compression:</strong> Copy-on-write clones and transparent zstd/zlib compression reduce physical blocks relative to logical bytes.
                  </li>
                  <li>
                    <strong>Snapshot isolation:</strong> Read-only <code>#snapshot</code> and <code>@sharesnap</code> trees are skipped by default to avoid double-counting.
                  </li>
                </>
              )}
            </ul>
          )}
        </div>
      </div>
    </div>
  );
};
