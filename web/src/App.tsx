import React, { useState, useEffect, useCallback, useRef, useMemo } from 'react';
import { X } from 'lucide-react';
import {
  AppSettings,
  CollectedItem,
  CollectorAction,
  ProductProfile,
  SizeMetric,
  ViewTab,
  VolumeInfo,
  ScanSnapshot,
  ScanProgress,
} from './types';
import {
  AUTH_REQUIRED_EVENT,
  fetchAuthStatus,
  fetchProductProfile,
  fetchSubtree,
  fetchVolumes,
  fetchSettings,
  formatBytes,
  saveSettings,
  startScan,
  cancelScan,
  fetchHistory,
  fetchLatestSnapshot,
  fetchSnapshotById,
  subscribeScanEvents,
} from './api/client';
import {
  findNodeByPath,
  mergeCollectedItems,
  mergeSubtreeAtPath,
  prunePathsFromSnapshot,
  toggleCollectedItem,
} from './utils/treeOps';
import { Navigation } from './components/Navigation';
import { Overview } from './components/Overview';
import { SunburstView } from './components/SunburstView';
import { TreemapView } from './components/TreemapView';
import { DirectoryTree } from './components/DirectoryTree';
import { FileList } from './components/FileList';
import { DuplicatesView } from './components/DuplicatesView';
import { FileTypes } from './components/FileTypes';
import { HistoryView } from './components/HistoryView';
import { SettingsView } from './components/SettingsView';
import { LoginScreen } from './components/LoginScreen';
import { CollectorTray } from './components/CollectorTray';

const DEFAULT_PRODUCT: ProductProfile = {
  id: 'dirstat',
  name: 'DirStat',
  platform: 'linux',
  version: '4.0.0',
  radar_title: 'Space Radar',
  trash_label: 'Trash',
  reveal_label: 'Copy Path',
  can_reveal_in_os: false,
  supports_desktop_window: false,
  supports_video_dedupe: false,
  supports_reflink: false,
  daemon_features: false,
  default_port: 8742,
  bloat_categories: [],
};

const DEFAULT_SETTINGS: AppSettings = {
  retention_days: 30,
  max_snapshots: 25,
  theme: 'dark',
  treemap_shading: 'cushion',
  treemap_color_by: 'extension',
  min_rect_size: 4,
  skip_snapshots: true,
  one_filesystem: true,
  scan_dsm_internals: true,
  stale_access_days: 365,
  exclude_patterns: [],
  alerts: {
    webhook_url: '',
    volume_percent_threshold: 0,
    growth_gb_threshold: 0,
  },
};

const TAB_ORDER: ViewTab[] = [
  'overview',
  'sunburst',
  'treemap',
  'directories',
  'files',
  'duplicates',
  'filetypes',
  'history',
  'settings',
];

const IDLE_PROGRESS: ScanProgress = {
  active: false,
  current_path: '',
  scanned_files: 0,
  scanned_dirs: 0,
  scanned_bytes: 0,
  elapsed_seconds: 0,
  scan_rate: 0,
  has_result: false,
};

type AuthState = 'checking' | 'locked' | 'ready';

export const App: React.FC = () => {
  const [authState, setAuthState] = useState<AuthState>('checking');
  const [authEnabled, setAuthEnabled] = useState(false);
  const [sessionKey, setSessionKey] = useState(0);
  const [product, setProduct] = useState<ProductProfile>(DEFAULT_PRODUCT);

  const [currentTab, setCurrentTab] = useState<ViewTab>('overview');
  const [volumes, setVolumes] = useState<VolumeInfo[]>([]);
  const [selectedPath, setSelectedPath] = useState<string>('');
  const [snapshot, setSnapshot] = useState<ScanSnapshot | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [collectorNotice, setCollectorNotice] = useState<string | null>(null);
  const [collectedItems, setCollectedItems] = useState<CollectedItem[]>([]);
  const [sizeMetric, setSizeMetric] = useState<SizeMetric>('logical');

  const collectedPaths = useMemo(
    () => new Set(collectedItems.map((i) => i.path)),
    [collectedItems],
  );

  // Cross-tab navigation handoffs
  const [sunburstFocusPath, setSunburstFocusPath] = useState<string | null>(null);
  const [treemapFocusPath, setTreemapFocusPath] = useState<string | null>(null);
  const [activeFolderPath, setActiveFolderPath] = useState<string | null>(null);
  const [dirFilter, setDirFilter] = useState<string | undefined>(undefined);
  const [fileExtFilter, setFileExtFilter] = useState<string | undefined>(undefined);
  const [dedupeScopePath, setDedupeScopePath] = useState<string | undefined>(undefined);
  const hydratingPathsRef = useRef<Set<string>>(new Set());
  const [hydratingPaths, setHydratingPaths] = useState<Set<string>>(() => new Set());
  const initialPathScannedRef = useRef(false);

  const activeFolderNode = useMemo(
    () => findNodeByPath(snapshot?.root, activeFolderPath),
    [snapshot?.root, activeFolderPath],
  );

  const [settings, setSettings] = useState<AppSettings>(() => ({
    ...DEFAULT_SETTINGS,
    theme: localStorage.getItem('syndirstat_theme') === 'light' ? 'light' : 'dark',
  }));
  const settingsRef = useRef(settings);

  const [progress, setProgress] = useState<ScanProgress>(IDLE_PROGRESS);
  const wasActiveRef = useRef(false);
  const loadedSnapshotIdRef = useRef<string | undefined>(undefined);

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', settings.theme);
    localStorage.setItem('syndirstat_theme', settings.theme);
  }, [settings.theme]);

  useEffect(() => {
    document.title = `${product.name} — Storage Analyzer`;
  }, [product.name]);

  // Access lock: check once, and re-lock whenever any request reports auth_required.
  useEffect(() => {
    fetchProductProfile()
      .then(setProduct)
      .catch(() => {});
    fetchAuthStatus().then((st) => {
      setAuthEnabled(st.enabled);
      setAuthState(st.enabled && !st.authenticated ? 'locked' : 'ready');
    });
    const onAuthRequired = () => {
      setAuthEnabled(true);
      setAuthState('locked');
    };
    window.addEventListener(AUTH_REQUIRED_EVENT, onAuthRequired);
    return () => window.removeEventListener(AUTH_REQUIRED_EVENT, onAuthRequired);
  }, []);

  // Global keyboard shortcuts: Cmd/Ctrl+F or / focuses current view's filter input, 1-9 switch tabs
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (document.querySelector('dialog[open]')) return;
      if (e.isComposing || e.keyCode === 229) return;

      if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'f') {
        const searchEl = document.querySelector<HTMLInputElement>('[data-view-search]');
        if (searchEl) {
          e.preventDefault();
          searchEl.focus();
          searchEl.select();
        }
        return;
      }

      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
      if (e.key === '/') {
        const searchEl = document.querySelector<HTMLInputElement>('[data-view-search]');
        if (searchEl) {
          e.preventDefault();
          setTimeout(() => {
            searchEl.focus();
            searchEl.select();
          }, 0);
        }
        return;
      }
      const num = parseInt(e.key, 10);
      if (num >= 1 && num <= TAB_ORDER.length) {
        setCurrentTab(TAB_ORDER[num - 1]);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const refreshVolumes = useCallback(() => {
    fetchVolumes()
      .then(setVolumes)
      .catch(() => {});
  }, []);

  const runScan = useCallback(async (path: string) => {
    if (!path.trim()) return;
    setErrorMsg(null);
    try {
      await startScan(path, {
        skip_snapshots: settingsRef.current.skip_snapshots,
        one_filesystem: settingsRef.current.one_filesystem,
      });
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to start scan');
    }
  }, []);

  const handleScanPath = useCallback(
    (path: string) => {
      setSelectedPath(path);
      runScan(path);
    },
    [runScan],
  );

  // Desktop drag-and-drop folder scan event emitted by dirstat-desktop
  useEffect(() => {
    const onDropPath = (e: Event) => {
      const detail = (e as CustomEvent<string | { path?: string }>).detail;
      const dropped = typeof detail === 'string' ? detail : detail?.path;
      if (dropped && dropped.trim()) {
        handleScanPath(dropped.trim());
      }
    };
    window.addEventListener('dirstat:drop-path', onDropPath);
    return () => window.removeEventListener('dirstat:drop-path', onDropPath);
  }, [handleScanPath]);

  // Data bootstrap and live scan events; restarts after a successful sign-in.
  useEffect(() => {
    if (authState !== 'ready') return;
    let mounted = true;

    const init = async () => {
      try {
        const [prod, vols, serverSettings] = await Promise.all([
          fetchProductProfile().catch(() => DEFAULT_PRODUCT),
          fetchVolumes(),
          fetchSettings().catch(() => settingsRef.current),
        ]);
        if (!mounted) return;
        setProduct(prod);
        setVolumes(vols);
        settingsRef.current = serverSettings;
        setSettings(serverSettings);

        const initialPath = prod.initial_path?.trim();
        if (initialPath && !initialPathScannedRef.current) {
          initialPathScannedRef.current = true;
          setSelectedPath(initialPath);
          runScan(initialPath);
        } else {
          setSelectedPath((prev) => prev || vols[0]?.mount_path || '');
        }

        const recent = await fetchHistory(1).catch(() => []);
        if (mounted && recent.length > 0) {
          try {
            const latest = await fetchLatestSnapshot();
            if (mounted) {
              loadedSnapshotIdRef.current = latest.id;
              setSnapshot(latest);
            }
          } catch {
            // No previous snapshot yet
          }
        }
      } catch (err: unknown) {
        if (mounted) setErrorMsg(err instanceof Error ? err.message : 'Initialization failed');
      }
    };
    init();

    const unsub = subscribeScanEvents((p) => {
      setProgress(p);
      if (p.active) {
        wasActiveRef.current = true;
        return;
      }
      if (p.error) setErrorMsg(p.error);
      const isNewCompletion =
        p.has_result && (wasActiveRef.current || (p.snapshot_id && p.snapshot_id !== loadedSnapshotIdRef.current));
      const finishedScan = wasActiveRef.current;
      wasActiveRef.current = false;
      if (finishedScan) refreshVolumes();
      if (isNewCompletion) {
        fetchLatestSnapshot()
          .then((snap) => {
            loadedSnapshotIdRef.current = snap.id;
            setSunburstFocusPath(null);
            setTreemapFocusPath(null);
            setSnapshot(snap);
          })
          .catch((err: unknown) => setErrorMsg(err instanceof Error ? err.message : 'Failed loading scan result'));
      }
    });

    return () => {
      mounted = false;
      unsub();
    };
  }, [authState, sessionKey, refreshVolumes, runScan]);

  const handleCancelScan = useCallback(async () => {
    try {
      await cancelScan();
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to stop scan');
    }
  }, []);

  const handleLoadSnapshot = useCallback(async (id: string) => {
    setErrorMsg(null);
    try {
      const snap = await fetchSnapshotById(id);
      loadedSnapshotIdRef.current = snap.id;
      setSunburstFocusPath(null);
      setTreemapFocusPath(null);
      setSnapshot(snap);
      setCurrentTab('treemap');
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to load snapshot');
    }
  }, []);

  // Side effects stay out of the state updater (it may run twice); the ref keeps rapid
  // successive patches from overwriting each other.
  const handleUpdateSettings = useCallback((patch: Partial<AppSettings>) => {
    const next = { ...settingsRef.current, ...patch };
    settingsRef.current = next;
    setSettings(next);
    saveSettings(next).catch((err: unknown) =>
      setErrorMsg(err instanceof Error ? `Settings not saved: ${err.message}` : 'Settings not saved'),
    );
  }, []);

  const handleInspectExtension = useCallback((ext: string) => {
    setFileExtFilter(ext);
    setCurrentTab('files');
  }, []);

  const handleInspectDirectoriesFilter = useCallback((filter: string) => {
    setDirFilter(filter);
    setCurrentTab('directories');
  }, []);

  const handleOpenInSunburst = useCallback((path: string) => {
    setSunburstFocusPath(path);
    setCurrentTab('sunburst');
  }, []);

  const handleOpenInTreemap = useCallback((path: string) => {
    setTreemapFocusPath(path);
    setCurrentTab('treemap');
  }, []);

  const handleFindDuplicatesAt = useCallback((path: string) => {
    setDedupeScopePath(path);
    setCurrentTab('duplicates');
  }, []);

  const handleToggleCollect = useCallback((item: CollectedItem) => {
    setCollectedItems((prev) => toggleCollectedItem(prev, item));
  }, []);

  const handleStageItems = useCallback((incoming: CollectedItem[]) => {
    setCollectedItems((prev) => mergeCollectedItems(prev, incoming));
  }, []);

  const handleRemoveCollected = useCallback((path: string) => {
    setCollectedItems((prev) => prev.filter((item) => item.path !== path));
  }, []);

  const handleClearCollected = useCallback(() => {
    setCollectedItems([]);
  }, []);

  const handleExpandTruncated = useCallback(
    async (path: string) => {
      const snapId = snapshot?.id;
      if (!snapId || hydratingPathsRef.current.has(path)) return;
      hydratingPathsRef.current.add(path);
      setHydratingPaths(new Set(hydratingPathsRef.current));
      try {
        const subtree = await fetchSubtree(path, snapId);
        setSnapshot((prev) => {
          if (!prev || prev.id !== snapId || !prev.root) return prev;
          const merged = mergeSubtreeAtPath(prev.root, path, subtree);
          return merged ? { ...prev, root: merged } : prev;
        });
      } catch (err: unknown) {
        setErrorMsg(err instanceof Error ? err.message : 'Failed to load folder subtree');
      } finally {
        hydratingPathsRef.current.delete(path);
        setHydratingPaths(new Set(hydratingPathsRef.current));
      }
    },
    [snapshot?.id],
  );

  const handleCollectorCompleted = useCallback(
    (removedPaths: string[], freedBytes: number, action: CollectorAction) => {
      const removedSet = new Set(removedPaths);
      setCollectedItems((prev) => prev.filter((item) => !removedSet.has(item.path)));
      setSnapshot((prev) => prunePathsFromSnapshot(prev, removedPaths));
      const verb = action === 'trash' ? `Moved to ${product.trash_label}` : 'Deleted';
      setCollectorNotice(
        `${verb}: ${removedPaths.length} ${removedPaths.length === 1 ? 'item' : 'items'} (${formatBytes(freedBytes)}).`,
      );
      refreshVolumes();
    },
    [product.trash_label, refreshVolumes],
  );

  const handleDuplicatePathsRemoved = useCallback(
    (removedPaths: string[]) => {
      setSnapshot((prev) => prunePathsFromSnapshot(prev, removedPaths));
      refreshVolumes();
    },
    [refreshVolumes],
  );

  const handleSignedIn = useCallback(() => {
    setAuthState('ready');
    setSessionKey((k) => k + 1);
  }, []);

  const handleSignedOut = useCallback(() => {
    setSnapshot(null);
    setVolumes([]);
    setAuthState('locked');
  }, []);

  if (authState === 'checking') {
    return <div className="dsm-app" />;
  }
  if (authState === 'locked') {
    return <LoginScreen productName={product.name} onSuccess={handleSignedIn} />;
  }

  return (
    <div className={`dsm-app ${collectedItems.length > 0 ? 'has-collector-tray' : ''}`}>
      <Navigation
        product={product}
        currentTab={currentTab}
        onTabChange={setCurrentTab}
        volumes={volumes}
        selectedPath={selectedPath}
        onPathChange={setSelectedPath}
        onStartScan={() => runScan(selectedPath)}
        onCancelScan={handleCancelScan}
        onError={setErrorMsg}
        progress={progress}
        theme={settings.theme}
        onToggleTheme={() => handleUpdateSettings({ theme: settings.theme === 'dark' ? 'light' : 'dark' })}
      />

      {errorMsg && (
        <div className="app-banner app-banner-error" role="alert">
          <span>{errorMsg}</span>
          <button type="button" className="dsm-btn dsm-btn-sm" onClick={() => setErrorMsg(null)} aria-label="Dismiss error">
            <X size={14} strokeWidth={1.5} />
          </button>
        </div>
      )}

      {collectorNotice && (
        <div className="app-banner app-banner-ok" role="status">
          <span>{collectorNotice}</span>
          <div style={{ display: 'flex', gap: '6px', alignItems: 'center' }}>
            {snapshot?.root_path && !progress.active && (
              <button
                type="button"
                className="dsm-btn dsm-btn-sm dsm-btn-primary"
                onClick={() => {
                  setCollectorNotice(null);
                  runScan(snapshot.root_path);
                }}
              >
                Rescan
              </button>
            )}
            <button
              type="button"
              className="dsm-btn dsm-btn-sm"
              onClick={() => setCollectorNotice(null)}
              aria-label="Dismiss notice"
            >
              <X size={14} strokeWidth={1.5} />
            </button>
          </div>
        </div>
      )}

      <main className="app-main-content">
        {currentTab === 'overview' && (
          <Overview
            product={product}
            snapshot={snapshot}
            volumes={volumes}
            selectedPath={selectedPath}
            onNavigateTab={setCurrentTab}
            onInspectExtension={handleInspectExtension}
            onInspectDirectoriesFilter={handleInspectDirectoriesFilter}
            onScanPath={handleScanPath}
            onCancelScan={handleCancelScan}
            onStageItems={handleStageItems}
            onError={setErrorMsg}
            scanActive={progress.active}
            progress={progress}
          />
        )}

        {currentTab === 'sunburst' && (
          <SunburstView
            rootNode={snapshot?.root || null}
            product={product}
            theme={settings.theme}
            focusPath={sunburstFocusPath}
            sizeMetric={sizeMetric}
            onSizeMetricChange={setSizeMetric}
            collectedPaths={collectedPaths}
            onToggleCollect={handleToggleCollect}
            onOpenInTreemap={handleOpenInTreemap}
            onFindDuplicates={handleFindDuplicatesAt}
            onActiveFolderChange={setActiveFolderPath}
            onExpandTruncated={handleExpandTruncated}
            hydratingPaths={hydratingPaths}
          />
        )}

        {currentTab === 'treemap' && (
          <TreemapView
            rootNode={snapshot?.root || null}
            product={product}
            focusPath={treemapFocusPath}
            shadingMode={settings.treemap_shading}
            colorBy={settings.treemap_color_by}
            minRectSize={settings.min_rect_size}
            sizeMetric={sizeMetric}
            onSizeMetricChange={setSizeMetric}
            onShadingChange={(mode) => handleUpdateSettings({ treemap_shading: mode })}
            onColorByChange={(mode) => handleUpdateSettings({ treemap_color_by: mode })}
            onOpenInSunburst={handleOpenInSunburst}
            onFindDuplicates={handleFindDuplicatesAt}
            onActiveFolderChange={setActiveFolderPath}
            onExpandTruncated={handleExpandTruncated}
            hydratingPaths={hydratingPaths}
            collectedPaths={collectedPaths}
            onToggleCollect={handleToggleCollect}
          />
        )}

        {currentTab === 'directories' && (
          <DirectoryTree
            rootNode={snapshot?.root || null}
            snapshotId={snapshot?.id}
            product={product}
            initialFilter={dirFilter}
            onOpenInSunburst={handleOpenInSunburst}
            onOpenInTreemap={handleOpenInTreemap}
            onFindDuplicates={handleFindDuplicatesAt}
            onExpandTruncated={handleExpandTruncated}
            hydratingPaths={hydratingPaths}
            collectedPaths={collectedPaths}
            onToggleCollect={handleToggleCollect}
          />
        )}

        {currentTab === 'files' && (
          <FileList
            rootNode={snapshot?.root || null}
            product={product}
            initialExt={fileExtFilter}
            onOpenInSunburst={handleOpenInSunburst}
            onOpenInTreemap={handleOpenInTreemap}
            collectedPaths={collectedPaths}
            onToggleCollect={handleToggleCollect}
          />
        )}

        {currentTab === 'duplicates' && (
          <DuplicatesView
            product={product}
            snapshotId={snapshot?.id}
            rootPath={snapshot?.root_path}
            scopePath={dedupeScopePath}
            onClearScope={() => setDedupeScopePath(undefined)}
            onPathsRemoved={handleDuplicatePathsRemoved}
          />
        )}

        {currentTab === 'filetypes' && (
          <FileTypes
            extensions={snapshot?.extensions || []}
            activeFolderNode={activeFolderNode}
            rootPath={snapshot?.root_path}
            onSelectExtension={handleInspectExtension}
          />
        )}

        {currentTab === 'history' && (
          <HistoryView
            product={product}
            onLoadSnapshot={handleLoadSnapshot}
            latestSnapshotId={snapshot?.id}
            defaultPath={selectedPath}
          />
        )}

        {currentTab === 'settings' && (
          <SettingsView
            product={product}
            settings={settings}
            onUpdateSettings={handleUpdateSettings}
            authEnabled={authEnabled}
            onAuthChanged={setAuthEnabled}
            onSignedOut={handleSignedOut}
          />
        )}
      </main>

      <CollectorTray
        items={collectedItems}
        product={product}
        onRemoveItem={handleRemoveCollected}
        onClearAll={handleClearCollected}
        onCompleted={handleCollectorCompleted}
      />
    </div>
  );
};
