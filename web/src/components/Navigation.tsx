import React, { useMemo, useState } from 'react';
import {
  ChevronDown,
  Copy,
  Disc,
  FileText,
  Folder,
  FolderOpen,
  FolderTree,
  Grid2x2,
  HardDrive,
  History,
  LayoutGrid,
  Moon,
  Play,
  Settings,
  Square,
  Sun,
  Tag,
  type LucideIcon,
} from 'lucide-react';
import { ProductProfile, ScanProgress, ViewTab, VolumeInfo } from '../types';
import { browseFolderNative, findMatchingVolume, formatBytes, formatDuration } from '../api/client';
import { computeScanEstimate, formatScanPhase } from './liveScanHelpers';
import { ContextMenu, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

interface SidebarProps {
  product: ProductProfile;
  currentTab: ViewTab;
  onTabChange: (tab: ViewTab) => void;
  volumes: VolumeInfo[];
  selectedPath: string;
}

const ANALYZE_TABS: { id: ViewTab; label: string; Icon: LucideIcon }[] = [
  { id: 'overview', label: 'Overview', Icon: LayoutGrid },
  { id: 'sunburst', label: 'Sunburst', Icon: Disc },
  { id: 'treemap', label: 'Treemap', Icon: Grid2x2 },
  { id: 'directories', label: 'Directories', Icon: FolderTree },
  { id: 'files', label: 'Files', Icon: FileText },
  { id: 'filetypes', label: 'File types', Icon: Tag },
];

const MAINTAIN_TABS: { id: ViewTab; label: string; Icon: LucideIcon }[] = [
  { id: 'duplicates', label: 'Duplicates', Icon: Copy },
  { id: 'history', label: 'History', Icon: History },
];

export const Sidebar: React.FC<SidebarProps> = ({
  product,
  currentTab,
  onTabChange,
  volumes,
  selectedPath,
}) => {
  const activeVol = findMatchingVolume(volumes, selectedPath) || volumes[0];

  return (
    <aside className="app-sidebar" aria-label="Sidebar">
      <div className="sidebar-brand">
        <svg className="dsm-brand-mark" viewBox="0 0 20 20" fill="none" aria-hidden="true">
          <rect x="1" y="1" width="10" height="11" rx="2" fill="currentColor" opacity="0.9" />
          <rect x="13" y="1" width="6" height="6" rx="1.5" fill="var(--accent)" />
          <rect x="13" y="9" width="6" height="10" rx="1.5" fill="currentColor" opacity="0.45" />
          <rect x="1" y="14" width="10" height="5" rx="1.5" fill="currentColor" opacity="0.25" />
        </svg>
        <span>{product.name}</span>
      </div>

      <nav className="sidebar-nav" aria-label="Views">
        <div className="sidebar-group-label">Analyze</div>
        {ANALYZE_TABS.map(({ id, label, Icon }) => (
          <button
            key={id}
            type="button"
            className={`sidebar-nav-btn ${currentTab === id ? 'active' : ''}`}
            aria-current={currentTab === id ? 'page' : undefined}
            onClick={() => onTabChange(id)}
            title={label}
          >
            <Icon size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>{label}</span>
          </button>
        ))}

        <div className="sidebar-group-label">Maintain</div>
        {MAINTAIN_TABS.map(({ id, label, Icon }) => (
          <button
            key={id}
            type="button"
            className={`sidebar-nav-btn ${currentTab === id ? 'active' : ''}`}
            aria-current={currentTab === id ? 'page' : undefined}
            onClick={() => onTabChange(id)}
            title={label}
          >
            <Icon size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>{label}</span>
          </button>
        ))}
      </nav>

      <div className="sidebar-footer">
        {activeVol && activeVol.total_bytes > 0 && (
          <div className="sidebar-vol-box" title={`${activeVol.mount_path} (${activeVol.filesystem_type})`}>
            <div className="sidebar-vol-head">
              <span className="sidebar-vol-name">{activeVol.name}</span>
              <span className="sidebar-vol-pct tabular mono">{activeVol.percent_used.toFixed(0)}%</span>
            </div>
            <div className="vol-cap-track">
              <div
                className={`vol-cap-fill ${
                  activeVol.percent_used > 90 ? 'danger' : activeVol.percent_used > 75 ? 'warn' : ''
                }`}
                style={{ transform: `scaleX(${Math.min(1, Math.max(0, activeVol.percent_used / 100))})` }}
              />
            </div>
            <div className="sidebar-vol-meta tabular mono">
              {formatBytes(activeVol.free_bytes)} free of {formatBytes(activeVol.total_bytes)}
            </div>
          </div>
        )}

        <button
          type="button"
          className={`sidebar-nav-btn ${currentTab === 'settings' ? 'active' : ''}`}
          aria-current={currentTab === 'settings' ? 'page' : undefined}
          onClick={() => onTabChange('settings')}
          title="Settings"
        >
          <Settings size={16} strokeWidth={1.5} aria-hidden="true" />
          <span>Settings</span>
        </button>
      </div>
    </aside>
  );
};

interface TopBarProps {
  product: ProductProfile;
  volumes: VolumeInfo[];
  selectedPath: string;
  onPathChange: (path: string) => void;
  onScanPath: (path: string) => void;
  onStartScan: () => void;
  onCancelScan: () => void;
  onError?: (msg: string) => void;
  progress: ScanProgress;
  hideProgressStrip?: boolean;
  theme: 'dark' | 'light';
  onToggleTheme: () => void;
}

export const TopBar: React.FC<TopBarProps> = ({
  product,
  volumes,
  selectedPath,
  onPathChange,
  onScanPath,
  onStartScan,
  onCancelScan,
  onError,
  progress,
  hideProgressStrip = false,
  theme,
  onToggleTheme,
}) => {
  const [targetMenu, setTargetMenu] = useState<ContextMenuState | null>(null);
  const activeVol = findMatchingVolume(volumes, selectedPath);
  const estimate = useMemo(() => computeScanEstimate(progress), [progress]);
  const phaseLabel = formatScanPhase(progress.phase);
  const etaText = estimate.etaSeconds !== null ? formatDuration(estimate.etaSeconds) : null;

  const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      if (e.nativeEvent.isComposing || e.keyCode === 229) return;
      e.preventDefault();
      if (!progress.active && selectedPath.trim()) {
        onStartScan();
      }
    }
  };

  const handleBrowse = async () => {
    try {
      const picked = await browseFolderNative();
      if (picked) {
        onPathChange(picked);
      }
    } catch (err: unknown) {
      onError?.(err instanceof Error ? err.message : 'Failed to open folder picker');
    }
  };

  const openTargetPicker = (e: React.MouseEvent<HTMLButtonElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const items: ContextMenuItem[] = [];
    volumes.forEach((v, idx) => {
      items.push({
        id: `vol-${v.mount_path}`,
        label: v.name,
        shortcut: v.total_bytes > 0 ? `${formatBytes(v.free_bytes)} free` : undefined,
        icon: <HardDrive size={14} strokeWidth={1.5} />,
        separatorBefore: idx > 0,
        onSelect: () => onScanPath(v.mount_path),
      });
      if (v.shares) {
        v.shares.slice(0, 6).forEach((s) => {
          items.push({
            id: `share-${s.path}`,
            label: s.name,
            icon: <Folder size={14} strokeWidth={1.5} />,
            onSelect: () => onScanPath(s.path),
          });
        });
      }
    });
    if (product.can_reveal_in_os) {
      items.push({
        id: 'browse-folder',
        label: 'Choose folder…',
        icon: <FolderOpen size={14} strokeWidth={1.5} />,
        separatorBefore: items.length > 0,
        onSelect: () => {
          void handleBrowse();
        },
      });
    }
    setTargetMenu({
      x: rect.left,
      y: rect.bottom + 4,
      title: 'Locations',
      items,
    });
  };

  const triggerLabel = activeVol ? activeVol.name : 'Locations';

  return (
    <header className="app-header">
      <div className="workspace-topbar">
        <div className="target-combobox">
          <button
            type="button"
            className="target-vol-trigger"
            onClick={openTargetPicker}
            aria-haspopup="menu"
            aria-expanded={Boolean(targetMenu)}
            title="Select volume or folder"
          >
            <HardDrive size={14} strokeWidth={1.5} aria-hidden="true" />
            <span className="target-vol-label">{triggerLabel}</span>
            <ChevronDown size={12} strokeWidth={1.5} aria-hidden="true" />
          </button>

          <input
            id="scan-path-input"
            name="scan_path"
            type="text"
            className="target-path-input"
            value={selectedPath}
            onChange={(e) => onPathChange(e.target.value)}
            onKeyDown={handleKeyDown}
            placeholder={
              product.platform === 'macos'
                ? '/Users'
                : product.platform === 'linux'
                  ? '/home'
                  : product.platform === 'windows'
                    ? 'C:\\'
                    : '/volume1'
            }
            aria-label="Target directory path"
          />
        </div>

        <div className="topbar-actions">
          {product.can_reveal_in_os && (
            <button
              type="button"
              className="dsm-btn"
              onClick={handleBrowse}
              disabled={progress.active}
              title="Choose folder"
            >
              <FolderOpen size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>Browse</span>
            </button>
          )}

          {progress.active ? (
            <button type="button" className="dsm-btn dsm-btn-danger" onClick={onCancelScan}>
              <Square size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>Stop</span>
            </button>
          ) : (
            <button
              type="button"
              className="dsm-btn dsm-btn-primary"
              onClick={onStartScan}
              disabled={!selectedPath.trim()}
            >
              <Play size={14} strokeWidth={1.5} aria-hidden="true" />
              <span>Scan</span>
            </button>
          )}

          <button
            type="button"
            className="icon-square-btn"
            onClick={onToggleTheme}
            aria-label={theme === 'dark' ? 'Light mode' : 'Dark mode'}
            title={theme === 'dark' ? 'Light mode' : 'Dark mode'}
          >
            {theme === 'dark' ? (
              <Sun size={16} strokeWidth={1.5} aria-hidden="true" />
            ) : (
              <Moon size={16} strokeWidth={1.5} aria-hidden="true" />
            )}
          </button>
        </div>
      </div>

      {progress.active && !hideProgressStrip && (
        <div className="scan-progress" role="status" aria-live="polite">
          <div className="scan-progress-strip">
            <div className="scan-progress-meta tabular">
              <span className="live-dot" aria-hidden="true" />
              <span className="dsm-badge dsm-badge-accent">{phaseLabel}</span>
              {estimate.determinate && estimate.pct !== null ? (
                <span>
                  <strong>{estimate.pct.toFixed(0)}%</strong>
                  {etaText ? <span className="text-muted"> · {etaText} left</span> : null}
                </span>
              ) : estimate.volumePct !== null ? (
                <span className="text-muted">{estimate.volumePct.toFixed(0)}% of volume</span>
              ) : null}
              <span>
                <strong>{progress.scanned_files.toLocaleString()}</strong> files
              </span>
              <span>
                <strong>{formatBytes(progress.scanned_bytes)}</strong>
              </span>
              <span className="text-muted">
                {Math.round(progress.scan_rate).toLocaleString()} files/s
              </span>
              <span className="text-muted">{formatDuration(progress.elapsed_seconds)}</span>
            </div>
            <div className="scan-progress-path" title={progress.current_path}>
              {progress.current_path}
            </div>
          </div>
          <progress
            className="dsm-progress dsm-progress-slim"
            max={100}
            value={estimate.determinate && estimate.pct !== null ? estimate.pct : undefined}
            aria-label="Scan progress"
          />
        </div>
      )}

      <ContextMenu menu={targetMenu} onClose={() => setTargetMenu(null)} />
    </header>
  );
};
