import React, { useState, useMemo, useEffect, useDeferredValue, useCallback, useRef } from 'react';
import {
  ArrowDown,
  ArrowUp,
  Check,
  Copy,
  Disc,
  ExternalLink,
  Eye,
  FileText,
  Grid2x2,
  MoreHorizontal,
  Plus,
  Terminal,
} from 'lucide-react';
import { CollectedItem, FileNode, ProductProfile } from '../types';
import { fetchFilesPage, formatBytes, getExtensionColor, revealPath } from '../api/client';
import { ContextMenu, isMacPlatform, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

interface FileListProps {
  rootNode: FileNode | null;
  snapshotId?: string;
  prunedPaths?: Set<string>;
  product?: ProductProfile;
  initialExt?: string;
  onOpenInSunburst?: (path: string) => void;
  onOpenInTreemap?: (path: string) => void;
  onRevealPath?: (path: string) => void;
  onOpenInTerminal?: (path: string) => void;
  onQuickLook?: (path: string) => void;
  onCopyPath?: (path: string) => void;
  collectedPaths?: Set<string>;
  onToggleCollect?: (item: CollectedItem) => void;
}

type SortKey = 'name' | 'ext' | 'size' | 'allocated' | 'mtime';

const FILES_PAGE_SIZE = 200;

function isPathPruned(path: string, pruned?: Set<string>): boolean {
  if (!pruned || pruned.size === 0) return false;
  if (pruned.has(path)) return true;
  for (const removed of pruned) {
    const base = removed.replace(/[\\/]+$/, '');
    if (path.startsWith(`${base}/`) || path.startsWith(`${base}\\`)) {
      return true;
    }
  }
  return false;
}

function parentDirectoryOf(path: string): string | null {
  const cleaned = path.replace(/[\\/]+$/, '');
  const idx = Math.max(cleaned.lastIndexOf('/'), cleaned.lastIndexOf('\\'));
  if (idx < 0) return null;
  if (idx === 0) return '/';
  const parent = cleaned.slice(0, idx);
  return /^[a-zA-Z]:$/.test(parent) ? `${parent}\\` : parent;
}

export const FileList: React.FC<FileListProps> = ({
  rootNode,
  snapshotId,
  prunedPaths,
  product,
  initialExt,
  onOpenInSunburst,
  onOpenInTreemap,
  onRevealPath,
  onOpenInTerminal,
  onQuickLook,
  onCopyPath,
  collectedPaths,
  onToggleCollect,
}) => {
  const [filterText, setFilterText] = useState('');
  const [extFilter, setExtFilter] = useState(initialExt || '');
  const [debouncedFilter, setDebouncedFilter] = useState('');
  const [debouncedExt, setDebouncedExt] = useState(initialExt || '');
  const [minSizeMB, setMinSizeMB] = useState<number>(0);
  const [minAgeDays, setMinAgeDays] = useState<number>(0);
  const [limit, setLimit] = useState(FILES_PAGE_SIZE);
  const [sortBy, setSortBy] = useState<SortKey>('size');
  const [sortAsc, setSortAsc] = useState(false);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const rowRefs = useRef<Map<string, HTMLTableRowElement>>(new Map());

  const [serverItems, setServerItems] = useState<FileNode[]>([]);
  const [serverTotal, setServerTotal] = useState(0);
  const [serverBytes, setServerBytes] = useState(0);
  const [serverHasMore, setServerHasMore] = useState(false);
  const [serverLoading, setServerLoading] = useState(false);
  const [serverLoadingMore, setServerLoadingMore] = useState(false);
  const [serverFailed, setServerFailed] = useState(false);
  const loadMoreAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    if (initialExt !== undefined) {
      setExtFilter(initialExt);
      setDebouncedExt(initialExt);
      setLimit(FILES_PAGE_SIZE);
    }
  }, [initialExt]);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedFilter(filterText);
      setDebouncedExt(extFilter);
    }, 150);
    return () => window.clearTimeout(timer);
  }, [filterText, extFilter]);

  const useServerQuery = Boolean(snapshotId) && !serverFailed;

  useEffect(() => {
    setServerFailed(false);
  }, [snapshotId]);

  useEffect(() => {
    if (!snapshotId) {
      setServerItems([]);
      setServerTotal(0);
      setServerBytes(0);
      setServerHasMore(false);
      return;
    }
    loadMoreAbortRef.current?.abort();
    loadMoreAbortRef.current = null;
    const controller = new AbortController();
    setServerLoading(true);
    setServerLoadingMore(false);

    fetchFilesPage(
      {
        snapshot_id: snapshotId,
        q: debouncedFilter.trim() || undefined,
        ext: debouncedExt.trim() || undefined,
        min_bytes: minSizeMB > 0 ? minSizeMB * 1024 * 1024 : undefined,
        min_age_days: minAgeDays > 0 ? minAgeDays : undefined,
        sort: sortBy,
        dir: sortAsc ? 'asc' : 'desc',
        limit: FILES_PAGE_SIZE,
        offset: 0,
      },
      controller.signal,
    )
      .then((page) => {
        if (controller.signal.aborted) return;
        setServerItems(page.items);
        setServerTotal(page.total_matches);
        setServerBytes(page.total_bytes);
        setServerHasMore(page.has_more);
        setServerFailed(false);
      })
      .catch((err: unknown) => {
        if (controller.signal.aborted) return;
        if (err instanceof DOMException && err.name === 'AbortError') return;
        setServerFailed(true);
      })
      .finally(() => {
        if (!controller.signal.aborted) setServerLoading(false);
      });

    return () => {
      controller.abort();
      loadMoreAbortRef.current?.abort();
      loadMoreAbortRef.current = null;
    };
  }, [snapshotId, debouncedFilter, debouncedExt, minSizeMB, minAgeDays, sortBy, sortAsc]);

  const handleLoadMore = useCallback(() => {
    if (!useServerQuery || !snapshotId) {
      setLimit((l) => l + FILES_PAGE_SIZE);
      return;
    }
    if (serverLoadingMore || !serverHasMore) return;
    loadMoreAbortRef.current?.abort();
    const controller = new AbortController();
    loadMoreAbortRef.current = controller;
    setServerLoadingMore(true);

    fetchFilesPage(
      {
        snapshot_id: snapshotId,
        q: debouncedFilter.trim() || undefined,
        ext: debouncedExt.trim() || undefined,
        min_bytes: minSizeMB > 0 ? minSizeMB * 1024 * 1024 : undefined,
        min_age_days: minAgeDays > 0 ? minAgeDays : undefined,
        sort: sortBy,
        dir: sortAsc ? 'asc' : 'desc',
        limit: FILES_PAGE_SIZE,
        offset: serverItems.length,
      },
      controller.signal,
    )
      .then((page) => {
        if (controller.signal.aborted) return;
        setServerItems((prev) => {
          const seen = new Set(prev.map((f) => f.path));
          const merged = [...prev];
          for (const item of page.items) {
            if (!seen.has(item.path)) {
              seen.add(item.path);
              merged.push(item);
            }
          }
          return merged;
        });
        setServerTotal(page.total_matches);
        setServerBytes(page.total_bytes);
        setServerHasMore(page.has_more);
      })
      .catch((err: unknown) => {
        if (controller.signal.aborted) return;
        if (err instanceof DOMException && err.name === 'AbortError') return;
        setServerFailed(true);
      })
      .finally(() => {
        if (!controller.signal.aborted) setServerLoadingMore(false);
      });
  }, [
    debouncedExt,
    debouncedFilter,
    minAgeDays,
    minSizeMB,
    serverHasMore,
    serverItems.length,
    serverLoadingMore,
    snapshotId,
    sortAsc,
    sortBy,
    useServerQuery,
  ]);

  const handleCopyPath = useCallback(
    (path: string) => {
      if (onCopyPath) onCopyPath(path);
      else navigator.clipboard?.writeText(path);
    },
    [onCopyPath],
  );

  const allFiles = useMemo(() => {
    if (useServerQuery || !rootNode) return [];
    const list: FileNode[] = [];
    const stack: FileNode[] = [rootNode];
    while (stack.length) {
      const n = stack.pop()!;
      if (!n.is_dir) {
        if (!n.is_aggregate) list.push(n);
      } else if (n.children) {
        for (const c of n.children) stack.push(c);
      }
    }
    list.sort((a, b) => b.size - a.size);
    return list;
  }, [rootNode, useServerQuery]);

  const deferredFilter = useDeferredValue(filterText);
  const deferredExt = useDeferredValue(extFilter);

  const { matchedFiles, matchedBytes: localMatchedBytes } = useMemo(() => {
    if (useServerQuery) return { matchedFiles: [] as FileNode[], matchedBytes: 0 };
    const minBytes = minSizeMB * 1024 * 1024;
    const cutoffSec = minAgeDays > 0 ? Math.floor(Date.now() / 1000) - minAgeDays * 86400 : 0;
    const normFilter = deferredFilter.trim().toLowerCase();
    let normExt = deferredExt.trim().toLowerCase();
    if (normExt && !normExt.startsWith('.') && normExt !== '[no extension]') {
      normExt = `.${normExt}`;
    }

    const noFilters = !minBytes && !cutoffSec && !normExt && !normFilter;
    const matched = noFilters
      ? allFiles
      : allFiles.filter((f) => {
          if (f.size < minBytes) return false;
          if (cutoffSec > 0 && (!f.mtime || f.mtime > cutoffSec)) return false;
          if (normExt && (f.ext || '[no extension]').toLowerCase() !== normExt) return false;
          if (normFilter && !f.name.toLowerCase().includes(normFilter) && !f.path.toLowerCase().includes(normFilter)) {
            return false;
          }
          return true;
        });

    let bytes = 0;
    for (let i = 0; i < matched.length; i++) {
      bytes += matched[i].size;
    }

    if (sortBy === 'size') {
      return { matchedFiles: sortAsc ? [...matched].reverse() : matched, matchedBytes: bytes };
    }
    const sorted = [...matched];
    sorted.sort((a, b) => {
      let cmp = 0;
      switch (sortBy) {
        case 'name':
          cmp = (a.name || '').localeCompare(b.name || '');
          break;
        case 'ext':
          cmp = (a.ext || '').localeCompare(b.ext || '');
          break;
        case 'allocated':
          cmp = (a.allocated ?? a.size) - (b.allocated ?? b.size);
          break;
        case 'mtime':
          cmp = (a.mtime || 0) - (b.mtime || 0);
          break;
      }
      return sortAsc ? cmp : -cmp;
    });
    return { matchedFiles: sorted, matchedBytes: bytes };
  }, [allFiles, deferredFilter, deferredExt, minSizeMB, minAgeDays, sortBy, sortAsc, useServerQuery]);

  const { visibleFiles, totalMatches, matchedBytes, hasMore } = useMemo(() => {
    if (!useServerQuery) {
      const slice = matchedFiles.slice(0, limit);
      return {
        visibleFiles: slice,
        totalMatches: matchedFiles.length,
        matchedBytes: localMatchedBytes,
        hasMore: matchedFiles.length > slice.length,
      };
    }
    if (!prunedPaths || prunedPaths.size === 0) {
      return {
        visibleFiles: serverItems,
        totalMatches: serverTotal,
        matchedBytes: serverBytes,
        hasMore: serverHasMore,
      };
    }
    let removedCount = 0;
    let removedBytes = 0;
    const filtered: FileNode[] = [];
    for (const item of serverItems) {
      if (isPathPruned(item.path, prunedPaths)) {
        removedCount += 1;
        removedBytes += item.size;
      } else {
        filtered.push(item);
      }
    }
    return {
      visibleFiles: filtered,
      totalMatches: Math.max(filtered.length, serverTotal - removedCount),
      matchedBytes: Math.max(0, serverBytes - removedBytes),
      hasMore: serverHasMore,
    };
  }, [
    limit,
    localMatchedBytes,
    matchedFiles,
    prunedPaths,
    serverBytes,
    serverHasMore,
    serverItems,
    serverTotal,
    useServerQuery,
  ]);

  const hasActiveFilters = Boolean(filterText || extFilter || minSizeMB > 0 || minAgeDays > 0);

  const handleResetFilters = () => {
    setFilterText('');
    setExtFilter('');
    setDebouncedFilter('');
    setDebouncedExt('');
    setMinSizeMB(0);
    setMinAgeDays(0);
    setLimit(FILES_PAGE_SIZE);
  };

  const handleSort = (col: SortKey) => {
    if (sortBy === col) {
      setSortAsc(!sortAsc);
    } else {
      setSortBy(col);
      setSortAsc(col === 'name' || col === 'ext');
    }
  };

  const openMenuAt = useCallback(
    (file: FileNode, x: number, y: number) => {
      const items: ContextMenuItem[] = [];
      const parentPath = parentDirectoryOf(file.path) || rootNode?.path;

      if (onOpenInSunburst && parentPath) {
        items.push({
          id: 'open-sunburst',
          label: 'Open in Sunburst',
          icon: <Disc size={14} strokeWidth={1.5} />,
          onSelect: () => onOpenInSunburst(parentPath),
        });
      }
      if (onOpenInTreemap && parentPath) {
        items.push({
          id: 'open-treemap',
          label: 'Open in Treemap',
          icon: <Grid2x2 size={14} strokeWidth={1.5} />,
          onSelect: () => onOpenInTreemap(parentPath),
        });
      }
      if (product?.can_quick_look && onQuickLook) {
        items.push({
          id: 'quick-look',
          label: 'Quick Look',
          icon: <Eye size={14} strokeWidth={1.5} />,
          shortcut: 'Space',
          separatorBefore: items.length > 0,
          onSelect: () => onQuickLook(file.path),
        });
      }
      if (product?.can_reveal_in_os) {
        items.push({
          id: 'reveal',
          label: product.reveal_label,
          icon: <ExternalLink size={14} strokeWidth={1.5} />,
          separatorBefore: items.length > 0 && !(product?.can_quick_look && onQuickLook),
          onSelect: () => {
            if (onRevealPath) onRevealPath(file.path);
            else void revealPath(file.path);
          },
        });
      }
      if (product?.can_open_terminal && onOpenInTerminal) {
        items.push({
          id: 'open-terminal',
          label: 'Open in Terminal',
          icon: <Terminal size={14} strokeWidth={1.5} />,
          onSelect: () => onOpenInTerminal(file.path),
        });
      }
      items.push({
        id: 'copy-path',
        label: 'Copy Path',
        icon: <Copy size={14} strokeWidth={1.5} />,
        shortcut: `${isMacPlatform() ? '⌘' : 'Ctrl+'}C`,
        separatorBefore: !product?.can_reveal_in_os && !product?.can_open_terminal && items.length > 0,
        onSelect: () => handleCopyPath(file.path),
      });
      if (onToggleCollect) {
        const staged = Boolean(collectedPaths?.has(file.path));
        items.push({
          id: 'collect',
          label: staged ? 'Unstage from Collector' : 'Stage in Collector',
          icon: staged ? <Check size={14} strokeWidth={1.5} /> : <Plus size={14} strokeWidth={1.5} />,
          separatorBefore: true,
          onSelect: () =>
            onToggleCollect({
              path: file.path,
              name: file.name,
              size: file.size,
              is_dir: false,
            }),
        });
      }

      setContextMenu({ x, y, title: file.name, items });
    },
    [
      collectedPaths,
      handleCopyPath,
      onOpenInSunburst,
      onOpenInTerminal,
      onOpenInTreemap,
      onQuickLook,
      onRevealPath,
      onToggleCollect,
      product?.can_open_terminal,
      product?.can_quick_look,
      product?.can_reveal_in_os,
      product?.reveal_label,
      rootNode?.path,
    ],
  );

  const handleRowContextMenu = (e: React.MouseEvent, file: FileNode) => {
    e.preventDefault();
    setSelectedPath(file.path);
    openMenuAt(file, e.clientX, e.clientY);
  };

  // Keyboard navigation across file rows
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (contextMenu || document.querySelector('dialog[open]')) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
      if (visibleFiles.length === 0) return;

      const curIdx = visibleFiles.findIndex((f) => f.path === selectedPath);
      const activeFile = curIdx >= 0 ? visibleFiles[curIdx] : visibleFiles[0];

      if (e.key === 'ArrowDown') {
        e.preventDefault();
        const nextIdx = curIdx < 0 ? 0 : Math.min(visibleFiles.length - 1, curIdx + 1);
        const p = visibleFiles[nextIdx].path;
        setSelectedPath(p);
        rowRefs.current.get(p)?.scrollIntoView({ block: 'nearest' });
        return;
      }

      if (e.key === 'ArrowUp') {
        e.preventDefault();
        const nextIdx = curIdx <= 0 ? 0 : curIdx - 1;
        const p = visibleFiles[nextIdx].path;
        setSelectedPath(p);
        rowRefs.current.get(p)?.scrollIntoView({ block: 'nearest' });
        return;
      }

      if (!activeFile) return;

      if (e.key === 'Enter' && onOpenInTreemap) {
        const parentPath = parentDirectoryOf(activeFile.path) || rootNode?.path;
        if (parentPath) {
          e.preventDefault();
          onOpenInTreemap(parentPath);
        }
        return;
      }

      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'c') {
        const sel = window.getSelection?.();
        if (sel && sel.toString().length > 0) return;
        e.preventDefault();
        handleCopyPath(activeFile.path);
        return;
      }

      if (e.key === ' ' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        e.preventDefault();
        if (product?.can_quick_look && onQuickLook) {
          onQuickLook(activeFile.path);
        } else if (onToggleCollect) {
          onToggleCollect({
            path: activeFile.path,
            name: activeFile.name,
            size: activeFile.size,
            is_dir: false,
          });
        }
        return;
      }

      if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
        e.preventDefault();
        const rowEl = rowRefs.current.get(activeFile.path);
        const rect = rowEl?.getBoundingClientRect();
        openMenuAt(
          activeFile,
          rect ? Math.min(window.innerWidth - 230, rect.left + 120) : Math.round(window.innerWidth * 0.5),
          rect ? rect.bottom + 2 : Math.round(window.innerHeight * 0.45),
        );
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [
    contextMenu,
    handleCopyPath,
    onOpenInTreemap,
    onQuickLook,
    onToggleCollect,
    openMenuAt,
    product?.can_quick_look,
    rootNode?.path,
    selectedPath,
    visibleFiles,
  ]);

  const ariaSortFor = (col: SortKey): 'ascending' | 'descending' | 'none' =>
    sortBy === col ? (sortAsc ? 'ascending' : 'descending') : 'none';

  const SortIcon = ({ col }: { col: SortKey }) => {
    if (sortBy !== col) return null;
    return sortAsc ? (
      <ArrowUp size={12} strokeWidth={1.5} aria-hidden="true" />
    ) : (
      <ArrowDown size={12} strokeWidth={1.5} aria-hidden="true" />
    );
  };

  if (!rootNode) {
    return (
      <div className="empty-state">
        <FileText size={24} strokeWidth={1.5} aria-hidden="true" />
        <div className="empty-state-title">No scan loaded</div>
      </div>
    );
  }

  return (
    <div className="table-view-container">
      <div className="table-filter-bar">
        <input
          type="search"
          data-view-search
          className="dsm-input"
          placeholder="Search files"
          aria-label="Search files by name or path"
          value={filterText}
          onChange={(e) => {
            setFilterText(e.target.value);
            setLimit(200);
          }}
        />
        <input
          type="text"
          className="dsm-input"
          style={{ width: '120px' }}
          placeholder="Ext (.mkv)"
          aria-label="Filter by file extension"
          value={extFilter}
          onChange={(e) => {
            setExtFilter(e.target.value);
            setLimit(200);
          }}
        />
        <select
          className="dsm-select"
          value={minSizeMB}
          onChange={(e) => {
            setMinSizeMB(Number(e.target.value));
            setLimit(200);
          }}
          aria-label="Minimum file size"
        >
          <option value={0}>Any size</option>
          <option value={10}>&gt; 10 MB</option>
          <option value={100}>&gt; 100 MB</option>
          <option value={1024}>&gt; 1 GB</option>
          <option value={10240}>&gt; 10 GB</option>
        </select>
        <select
          className="dsm-select"
          value={minAgeDays}
          onChange={(e) => {
            setMinAgeDays(Number(e.target.value));
            setLimit(200);
          }}
          aria-label="Modified age"
        >
          <option value={0}>Any age</option>
          <option value={30}>&gt; 30 days</option>
          <option value={180}>&gt; 6 months</option>
          <option value={365}>&gt; 1 year</option>
          <option value={730}>&gt; 2 years</option>
        </select>
        {hasActiveFilters && (
          <button type="button" className="dsm-btn dsm-btn-sm" onClick={handleResetFilters}>
            Reset
          </button>
        )}
        <span className="text-muted tabular" style={{ fontSize: '12px' }}>
          {serverLoading && visibleFiles.length === 0
            ? 'Loading…'
            : `${visibleFiles.length.toLocaleString()} / ${totalMatches.toLocaleString()} · ${formatBytes(matchedBytes)}`}
        </span>
      </div>

      <div tabIndex={0} role="region" aria-label="Files list" className="table-scroll-wrapper">
        <table className="dsm-table file-list-table">
          <thead>
            <tr>
              <th scope="col" style={{ width: '24%', minWidth: '160px' }} className="sortable" aria-sort={ariaSortFor('name')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('name')}>
                  <span>File</span> <SortIcon col="name" />
                </button>
              </th>
              <th scope="col" style={{ minWidth: '140px' }}>Path</th>
              <th scope="col" style={{ width: '84px' }} className="sortable" aria-sort={ariaSortFor('ext')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('ext')}>
                  <span>Type</span> <SortIcon col="ext" />
                </button>
              </th>
              <th scope="col" style={{ width: '88px' }} className="sortable num" aria-sort={ariaSortFor('size')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('size')}>
                  <span>Size</span> <SortIcon col="size" />
                </button>
              </th>
              <th scope="col" style={{ width: '88px' }} className="sortable num" aria-sort={ariaSortFor('allocated')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('allocated')}>
                  <span>On disk</span> <SortIcon col="allocated" />
                </button>
              </th>
              <th scope="col" style={{ width: '96px' }} className="sortable num" aria-sort={ariaSortFor('mtime')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('mtime')}>
                  <span>Modified</span> <SortIcon col="mtime" />
                </button>
              </th>
            </tr>
          </thead>
          <tbody>
            {visibleFiles.map((file) => {
              const isSelected = selectedPath === file.path;
              return (
                <tr
                  key={file.path}
                  ref={(el) => {
                    if (el) rowRefs.current.set(file.path, el);
                    else rowRefs.current.delete(file.path);
                  }}
                  className={isSelected ? 'is-selected' : undefined}
                  aria-selected={isSelected}
                  onClick={() => setSelectedPath(file.path)}
                  onContextMenu={(e) => handleRowContextMenu(e, file)}
                >
                  <td className="file-name-cell" title={file.name}>{file.name}</td>
                  <td className="mono text-muted file-path-td" title={file.path}>
                    <div className="file-path-cell">
                      <span className="file-path-text">{file.path}</span>
                      <div className="row-actions">
                        {collectedPaths?.has(file.path) && (
                          <span className="sunburst-staged-dot" title="Staged in Collector" aria-label="Staged" />
                        )}
                        <button
                          type="button"
                          className="row-menu-btn"
                          aria-haspopup="menu"
                          aria-label={`Actions for ${file.name}`}
                          title="Actions"
                          onClick={(e) => {
                            e.stopPropagation();
                            const rect = e.currentTarget.getBoundingClientRect();
                            setSelectedPath(file.path);
                            openMenuAt(file, rect.right - 220, rect.bottom + 4);
                          }}
                        >
                          <MoreHorizontal size={14} strokeWidth={1.5} aria-hidden="true" />
                        </button>
                      </div>
                    </div>
                  </td>
                  <td>
                    <span className="tag-ext">
                      <span className="color-dot" style={{ backgroundColor: getExtensionColor(file.ext) }} aria-hidden="true" />
                      {file.ext || '—'}
                    </span>
                  </td>
                  <td className="num tabular">{formatBytes(file.size)}</td>
                  <td className="num tabular text-muted">{formatBytes(file.allocated ?? file.size)}</td>
                  <td className="num tabular text-muted">
                    {file.mtime ? new Date(file.mtime * 1000).toLocaleDateString() : '—'}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>

      {hasMore && (
        <div className="table-footer-bar">
          <span className="tabular">
            {Math.max(0, totalMatches - visibleFiles.length).toLocaleString()} more
          </span>
          <button
            type="button"
            className="dsm-btn dsm-btn-sm"
            disabled={serverLoadingMore}
            onClick={handleLoadMore}
          >
            {serverLoadingMore ? 'Loading…' : 'Load 200 more'}
          </button>
        </div>
      )}

      <ContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
    </div>
  );
};
