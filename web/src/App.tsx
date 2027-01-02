import React, { useState, useEffect, useCallback, useLayoutEffect, useRef, useMemo } from 'react';
import { X } from 'lucide-react';
import {
  AppSettings,
  BloatEntry,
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
  openInTerminal,
  quickLookPath,
  revealPath,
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
import { computeScanEstimate } from './components/liveScanHelpers';
import { Sidebar, TopBar } from './components/Navigation';
import { Overview } from './components/Overview';
import { LiveScanStage } from './components/LiveScanStage';
import { SunburstView } from './components/SunburstView';
import { TreemapView } from './components/TreemapView';
import { DirectoryTree, type PathSetFilter } from './components/DirectoryTree';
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
  'filetypes',
  'duplicates',
  'history',
  'settings',
];

const ANALYZE_TABS = new Set<ViewTab>([
  'overview',
  'sunburst',
  'treemap',
  'directories',
  'files',
  'filetypes',
]);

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

const SUPPORTS_POPOVER =
  typeof HTMLElement !== 'undefined' &&
  Object.prototype.hasOwnProperty.call(HTMLElement.prototype, 'popover');

type AuthState = 'checking' | 'locked' | 'ready';

interface ToastNotice {
  id: number;
  message: string;
}

function loadInitialTheme(): 'dark' | 'light' {
  const current = localStorage.getItem('dirstat_theme');
  if (current === 'light' || current === 'dark') return current;
  const legacy = localStorage.getItem('syndirstat_theme');
  if (legacy === 'light') return 'light';
  return 'dark';
}

function postDesktopIpc(payload: Record<string, unknown>) {
  const ipc = (window as unknown as { ipc?: { postMessage: (msg: string) => void } }).ipc;
  if (ipc && typeof ipc.postMessage === 'function') {
    try {
      ipc.postMessage(JSON.stringify(payload));
    } catch {
      // Ignore outside desktop shell
    }
  }
}

function announceNotification(message: string) {
  const doc = document as Document & { ariaNotify?: (msg: string) => void };
  if (typeof doc.ariaNotify === 'function') {
    try {
      doc.ariaNotify(message);
    } catch {
      // Fallback live region still announces the message.
    }
  }
}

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
  const [scanAnnouncement, setScanAnnouncement] = useState<string>('');

  const [toast, setToast] = useState<ToastNotice | null>(null);
  const toastElRef = useRef<HTMLDivElement | null>(null);
  const toastFocusedRef = useRef(false);
  const toastPrevFocusRef = useRef<HTMLElement | null>(null);
  const toastTimerRef = useRef<number | null>(null);
  const toastIdRef = useRef(0);

  const [collectedItems, setCollectedItems] = useState<CollectedItem[]>([]);
  const [prunedPaths, setPrunedPaths] = useState<Set<string>>(() => new Set());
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
  const [dirPathFilter, setDirPathFilter] = useState<PathSetFilter | null>(null);
  const [fileExtFilter, setFileExtFilter] = useState<string | undefined>(undefined);
  const [dedupeScopePath, setDedupeScopePath] = useState<string | undefined>(undefined);
  const hydratingPathsRef = useRef<Set<string>>(new Set());
  const [hydratingPaths, setHydratingPaths] = useState<Set<string>>(() => new Set());
  const initialPathScannedRef = useRef(false);
  const lastVolRefreshRef = useRef<number>(0);

  const activeFolderNode = useMemo(
    () => findNodeByPath(snapshot?.root, activeFolderPath),
    [snapshot?.root, activeFolderPath],
  );

  const [settings, setSettings] = useState<AppSettings>(() => ({
    ...DEFAULT_SETTINGS,
    theme: loadInitialTheme(),
  }));
  const settingsRef = useRef(settings);

  const [progress, setProgress] = useState<ScanProgress>(IDLE_PROGRESS);
  const wasActiveRef = useRef(false);
  const loadedSnapshotIdRef = useRef<string | undefined>(undefined);

  const clearToastTimer = useCallback(() => {
    if (toastTimerRef.current !== null) {
      window.clearTimeout(toastTimerRef.current);
      toastTimerRef.current = null;
    }
  }, []);

  const dismissToast = useCallback(
    (restoreFocus = false) => {
      clearToastTimer();
      const el = toastElRef.current;
      const hadFocus = Boolean(el && document.activeElement && el.contains(document.activeElement));
      if (el && SUPPORTS_POPOVER) {
        try {
          if (el.matches(':popover-open')) el.hidePopover();
        } catch {
          // Ignore
        }
      }
      setToast(null);
      if (restoreFocus && hadFocus && toastPrevFocusRef.current && document.contains(toastPrevFocusRef.current)) {
        toastPrevFocusRef.current.focus();
      }
    },
    [clearToastTimer],
  );

  const scheduleToastDismiss = useCallback(
    (id: number) => {
      clearToastTimer();
      toastTimerRef.current = window.setTimeout(() => {
        if (toastFocusedRef.current) return;
        setToast((prev) => (prev && prev.id === id ? null : prev));
      }, 2600);
    },
    [clearToastTimer],
  );

  const showToast = useCallback(
    (message: string) => {
      if (document.querySelector('dialog[open]')) return;
      toastPrevFocusRef.current = document.activeElement as HTMLElement | null;
      toastIdRef.current += 1;
      const id = toastIdRef.current;
      setToast({ id, message });
      announceNotification(message);
      scheduleToastDismiss(id);
    },
    [scheduleToastDismiss],
  );

  useLayoutEffect(() => {
    const el = toastElRef.current;
    if (!toast || !el) return;
    if (SUPPORTS_POPOVER) {
      try {
        if (!el.matches(':popover-open')) {
          el.showPopover();
        }
      } catch {
        // Fallback class handles visibility
      }
    }
    return () => {
      if (SUPPORTS_POPOVER) {
        try {
          if (el.matches(':popover-open')) {
            el.hidePopover();
          }
        } catch {
          // Ignore
        }
      }
    };
  }, [toast]);

  useEffect(() => clearToastTimer, [clearToastTimer]);

  const handleCopyPath = useCallback(
    async (path: string) => {
      try {
        if (navigator.clipboard?.writeText) {
          await navigator.clipboard.writeText(path);
        } else {
          const ta = document.createElement('textarea');
          ta.value = path;
          ta.style.position = 'fixed';
          ta.style.opacity = '0';
          document.body.appendChild(ta);
          ta.select();
          document.execCommand('copy');
          ta.remove();
        }
        showToast('Copied path');
      } catch {
        setErrorMsg('Could not copy path to clipboard');
      }
    },
    [showToast],
  );

  const handleRevealPath = useCallback(
    async (path: string) => {
      setErrorMsg(null);
      if (!product.can_reveal_in_os) {
        await handleCopyPath(path);
        return;
      }
      try {
        await revealPath(path);
        showToast(product.reveal_label);
      } catch (err: unknown) {
        const msg = err instanceof Error ? err.message : `${product.reveal_label} failed`;
        setErrorMsg(`${product.reveal_label} failed: ${msg}`);
      }
    },
    [handleCopyPath, product.can_reveal_in_os, product.reveal_label, showToast],
  );

  const handleOpenInTerminal = useCallback(
    async (path: string) => {
      setErrorMsg(null);
      try {
        await openInTerminal(path);
        showToast('Opened terminal');
      } catch (err: unknown) {
        const msg = err instanceof Error ? err.message : 'Failed to open terminal';
        setErrorMsg(msg);
      }
    },
    [showToast],
  );

  const handleQuickLook = useCallback(async (path: string) => {
    setErrorMsg(null);
    try {
      await quickLookPath(path);
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : 'Failed to open Quick Look';
      setErrorMsg(msg);
    }
  }, []);

  // Theme sync + storage migration + desktop IPC
  useEffect(() => {
    document.documentElement.setAttribute('data-theme', settings.theme);
    localStorage.setItem('dirstat_theme', settings.theme);
    if (localStorage.getItem('syndirstat_theme') !== null) {
      localStorage.removeItem('syndirstat_theme');
    }
    postDesktopIpc({ type: 'theme', theme: settings.theme });
  }, [settings.theme]);

  useEffect(() => {
    document.title = `${product.name} — Storage Analyzer`;
  }, [product.name]);

  // Desktop IPC scan progress relay
  useEffect(() => {
    if (progress.active) {
      const est = computeScanEstimate(progress);
      postDesktopIpc({
        type: 'progress',
        active: true,
        pct: est.determinate && est.pct !== null ? Math.round(est.pct) : null,
      });
    } else {
      postDesktopIpc({ type: 'progress', active: false, pct: null });
    }
  }, [
    progress.active,
    progress.scanned_bytes,
    progress.scanned_allocated,
    progress.estimated_bytes,
    progress.estimated_allocated,
    progress.estimate_source,
  ]);

  // Access lock check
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

  // Global keyboard shortcuts: Cmd/Ctrl+F or / focuses search input, 1-9 switch tabs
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
    lastVolRefreshRef.current = Date.now();
    fetchVolumes()
      .then(setVolumes)
      .catch(() => {});
  }, []);

  // Refresh volumes on throttled window focus (every 5s max)
  useEffect(() => {
    if (authState !== 'ready') return;
    const onFocus = () => {
      if (Date.now() - lastVolRefreshRef.current >= 5000) {
        refreshVolumes();
      }
    };
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [authState, refreshVolumes]);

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

  // Desktop drag-and-drop folder scan event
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

  // Data bootstrap and live scan events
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
        lastVolRefreshRef.current = Date.now();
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
              setPrunedPaths(new Set());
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
        p.has_result &&
        (wasActiveRef.current || (p.snapshot_id && p.snapshot_id !== loadedSnapshotIdRef.current));
      const finishedScan = wasActiveRef.current;
      wasActiveRef.current = false;
      if (finishedScan) refreshVolumes();
      if (isNewCompletion) {
        fetchLatestSnapshot()
          .then((snap) => {
            loadedSnapshotIdRef.current = snap.id;
            setSunburstFocusPath(null);
            setTreemapFocusPath(null);
            setPrunedPaths(new Set());
            setSnapshot(snap);
            if (finishedScan) {
              const msg = `Scan complete: ${snap.total_files.toLocaleString()} files (${formatBytes(snap.total_bytes)})`;
              setScanAnnouncement(msg);
              announceNotification(msg);
            }
          })
          .catch((err: unknown) =>
            setErrorMsg(err instanceof Error ? err.message : 'Failed loading scan result'),
          );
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
      setPrunedPaths(new Set());
      setSnapshot(snap);
      setCurrentTab('treemap');
    } catch (err: unknown) {
      setErrorMsg(err instanceof Error ? err.message : 'Failed to load snapshot');
    }
  }, []);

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

  const handleInspectBloatEntry = useCallback(
    (entry: BloatEntry | undefined, label: string, fallbackFilter: string) => {
      if (entry && entry.paths.length === 1) {
        const onlyPath = entry.paths[0];
        const found = findNodeByPath(snapshot?.root, onlyPath);
        if (found && found.is_dir) {
          setSunburstFocusPath(onlyPath);
          setCurrentTab('sunburst');
          return;
        }
        setDirFilter('');
        setDirPathFilter({ label, paths: [onlyPath] });
        setCurrentTab('directories');
        return;
      }
      if (entry && entry.paths.length > 1) {
        setDirFilter('');
        setDirPathFilter({ label, paths: entry.paths });
        setCurrentTab('directories');
        return;
      }
      setDirPathFilter(null);
      setDirFilter(fallbackFilter);
      setCurrentTab('directories');
    },
    [snapshot?.root],
  );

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
      setPrunedPaths((prev) => {
        const next = new Set(prev);
        for (const p of removedPaths) next.add(p);
        return next;
      });
      setSnapshot((prev) => prunePathsFromSnapshot(prev, removedPaths));
      const verb = action === 'trash' ? `Moved to ${product.trash_label}` : 'Deleted';
      setCollectorNotice(
        `${verb}: ${removedPaths.length} ${removedPaths.length === 1 ? 'item' : 'items'} (${formatBytes(freedBytes)})`,
      );
      refreshVolumes();
    },
    [product.trash_label, refreshVolumes],
  );

  const handleDuplicatePathsRemoved = useCallback(
    (removedPaths: string[]) => {
      setPrunedPaths((prev) => {
        const next = new Set(prev);
        for (const p of removedPaths) next.add(p);
        return next;
      });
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

  // Suppress WebView's raw context menu outside text inputs and selections
  const handleRootContextMenu = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (e.defaultPrevented) return;
    const target = e.target as HTMLElement | null;
    if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)) {
      return;
    }
    const sel = window.getSelection?.();
    if (sel && sel.toString().trim().length > 0) {
      return;
    }
    e.preventDefault();
  }, []);

  if (authState === 'checking') {
    return <div className="dsm-app" />;
  }
  if (authState === 'locked') {
    return <LoginScreen productName={product.name} onSuccess={handleSignedIn} />;
  }

  const isZeroStateLiveAnalyze = !snapshot && progress.active && ANALYZE_TABS.has(currentTab);
  const toastPopoverProps = SUPPORTS_POPOVER
    ? ({ popover: 'manual', id: 'app-toast-popover' } as Record<string, string>)
    : {};

  return (
    <div
      className={`dsm-app ${collectedItems.length > 0 ? 'has-collector-tray' : ''}`}
      onContextMenu={handleRootContextMenu}
    >
      <Sidebar
        product={product}
        currentTab={currentTab}
        onTabChange={setCurrentTab}
        volumes={volumes}
        selectedPath={selectedPath}
      />

      <div className="app-workspace">
        <TopBar
          product={product}
          volumes={volumes}
          selectedPath={selectedPath}
          onPathChange={setSelectedPath}
          onScanPath={handleScanPath}
          onStartScan={() => runScan(selectedPath)}
          onCancelScan={handleCancelScan}
          onError={setErrorMsg}
          progress={progress}
          hideProgressStrip={isZeroStateLiveAnalyze}
          theme={settings.theme}
          onToggleTheme={() =>
            handleUpdateSettings({ theme: settings.theme === 'dark' ? 'light' : 'dark' })
          }
        />

        {errorMsg && (
          <div className="app-banner app-banner-error" role="alert">
            <span>{errorMsg}</span>
            <button
              type="button"
              className="dsm-btn dsm-btn-sm"
              onClick={() => setErrorMsg(null)}
              aria-label="Dismiss error"
            >
              <X size={14} strokeWidth={1.5} aria-hidden="true" />
            </button>
          </div>
        )}

        {collectorNotice && (
          <div className="app-banner app-banner-ok" role="status">
            <span>{collectorNotice}</span>
            <div style={{ display: 'flex', gap: '8px', alignItems: 'center' }}>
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
                <X size={14} strokeWidth={1.5} aria-hidden="true" />
              </button>
            </div>
          </div>
        )}

        <main className="app-main-content">
          {currentTab === 'overview' && (
            <Overview
              product={product}
              theme={settings.theme}
              snapshot={snapshot}
              volumes={volumes}
              selectedPath={selectedPath}
              onInspectExtension={handleInspectExtension}
              onInspectBloatEntry={handleInspectBloatEntry}
              onOpenInSunburst={handleOpenInSunburst}
              onOpenInTreemap={handleOpenInTreemap}
              onScanPath={handleScanPath}
              onCancelScan={handleCancelScan}
              onRefreshVolumes={refreshVolumes}
              onStageItems={handleStageItems}
              onRevealPath={handleRevealPath}
              onOpenInTerminal={handleOpenInTerminal}
              onQuickLook={handleQuickLook}
              onCopyPath={handleCopyPath}
              onError={setErrorMsg}
              scanActive={progress.active}
              progress={progress}
            />
          )}

          {isZeroStateLiveAnalyze && currentTab !== 'overview' && (
            <div className="overview-container">
              <LiveScanStage
                progress={progress}
                selectedPath={selectedPath}
                theme={settings.theme}
              />
            </div>
          )}

          {!isZeroStateLiveAnalyze && currentTab === 'sunburst' && (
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
              onRevealPath={handleRevealPath}
              onOpenInTerminal={handleOpenInTerminal}
              onQuickLook={handleQuickLook}
              onCopyPath={handleCopyPath}
              hydratingPaths={hydratingPaths}
            />
          )}

          {!isZeroStateLiveAnalyze && currentTab === 'treemap' && (
            <TreemapView
              rootNode={snapshot?.root || null}
              product={product}
              theme={settings.theme}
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
              onRevealPath={handleRevealPath}
              onOpenInTerminal={handleOpenInTerminal}
              onQuickLook={handleQuickLook}
              onCopyPath={handleCopyPath}
              hydratingPaths={hydratingPaths}
              collectedPaths={collectedPaths}
              onToggleCollect={handleToggleCollect}
            />
          )}

          {!isZeroStateLiveAnalyze && currentTab === 'directories' && (
            <DirectoryTree
              rootNode={snapshot?.root || null}
              snapshotId={snapshot?.id}
              product={product}
              initialFilter={dirFilter}
              pathSetFilter={dirPathFilter}
              onClearPathSetFilter={() => setDirPathFilter(null)}
              onOpenInSunburst={handleOpenInSunburst}
              onOpenInTreemap={handleOpenInTreemap}
              onFindDuplicates={handleFindDuplicatesAt}
              onExpandTruncated={handleExpandTruncated}
              onRevealPath={handleRevealPath}
              onOpenInTerminal={handleOpenInTerminal}
              onQuickLook={handleQuickLook}
              onCopyPath={handleCopyPath}
              hydratingPaths={hydratingPaths}
              collectedPaths={collectedPaths}
              onToggleCollect={handleToggleCollect}
            />
          )}

          {!isZeroStateLiveAnalyze && currentTab === 'files' && (
            <FileList
              rootNode={snapshot?.root || null}
              snapshotId={snapshot?.id}
              prunedPaths={prunedPaths}
              product={product}
              initialExt={fileExtFilter}
              onOpenInSunburst={handleOpenInSunburst}
              onOpenInTreemap={handleOpenInTreemap}
              onRevealPath={handleRevealPath}
              onOpenInTerminal={handleOpenInTerminal}
              onQuickLook={handleQuickLook}
              onCopyPath={handleCopyPath}
              collectedPaths={collectedPaths}
              onToggleCollect={handleToggleCollect}
            />
          )}

          {!isZeroStateLiveAnalyze && currentTab === 'filetypes' && (
            <FileTypes
              extensions={snapshot?.extensions || []}
              activeFolderNode={activeFolderNode}
              rootPath={snapshot?.root_path}
              onSelectExtension={handleInspectExtension}
              onCopyText={handleCopyPath}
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
              onRevealPath={handleRevealPath}
              onOpenInTerminal={handleOpenInTerminal}
              onQuickLook={handleQuickLook}
              onCopyPath={handleCopyPath}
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

      {/* Polite scan completion live region (never steals focus) */}
      <div className="sr-only" role="status" aria-live="polite" aria-atomic="true">
        {scanAnnouncement}
      </div>

      {/* Persistent accessible Notifications region with Top Layer manual popover */}
      <div className="toast-region" role="region" aria-label="Notifications">
        <p className="sr-only">Notifications</p>
        <div className="sr-only" aria-live="polite" aria-atomic="true">
          {toast ? toast.message : ''}
        </div>
        {toast && (
          <div
            ref={toastElRef}
            {...toastPopoverProps}
            className={`toast-card ${SUPPORTS_POPOVER ? '' : ':popover-open'}`}
            onFocusCapture={() => {
              toastFocusedRef.current = true;
              clearToastTimer();
            }}
            onBlurCapture={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                toastFocusedRef.current = false;
                scheduleToastDismiss(toast.id);
              }
            }}
          >
            <span>{toast.message}</span>
            <button
              type="button"
              className="toast-close"
              {...(SUPPORTS_POPOVER
                ? ({ popovertarget: 'app-toast-popover', popovertargetaction: 'hide' } as Record<string, string>)
                : {})}
              onClick={() => dismissToast(true)}
              aria-label="Close notification"
            >
              <X size={14} strokeWidth={1.5} aria-hidden="true" />
            </button>
          </div>
        )}
      </div>
    </div>
  );
};
