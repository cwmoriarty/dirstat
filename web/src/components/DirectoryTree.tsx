import React, { useState, useMemo, useEffect, useDeferredValue, useCallback, useRef } from 'react';
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Disc,
  ExternalLink,
  Eye,
  File,
  Folder,
  FolderOpen,
  FolderTree,
  Grid2x2,
  Layers,
  Lock,
  MoreHorizontal,
  Plus,
  Search,
  Terminal,
  Trash2,
  X,
} from 'lucide-react';
import { CollectedItem, FileNode, ProductProfile } from '../types';
import { formatBytes, revealPath } from '../api/client';
import { isSameOrDescendantPath } from '../utils/treeOps';
import { ContextMenu, isMacPlatform, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

export interface PathSetFilter {
  label: string;
  paths: string[];
}

interface DirectoryTreeProps {
  rootNode: FileNode | null;
  snapshotId?: string;
  product?: ProductProfile;
  initialFilter?: string;
  pathSetFilter?: PathSetFilter | null;
  onClearPathSetFilter?: () => void;
  onOpenInSunburst?: (path: string) => void;
  onOpenInTreemap?: (path: string) => void;
  onFindDuplicates?: (path: string) => void;
  onExpandTruncated?: (path: string) => Promise<void> | void;
  onRevealPath?: (path: string) => void;
  onOpenInTerminal?: (path: string) => void;
  onQuickLook?: (path: string) => void;
  onCopyPath?: (path: string) => void;
  hydratingPaths?: Set<string>;
  collectedPaths?: Set<string>;
  onToggleCollect?: (item: CollectedItem) => void;
}

type SortKey = 'name' | 'size' | 'allocated' | 'files' | 'dirs' | 'mtime';

interface FlatRow {
  type: 'node' | 'more' | 'loading';
  key: string;
  node?: FileNode;
  depth: number;
  remaining?: number;
  parentPath?: string;
}

const DEFAULT_CHILD_LIMIT = 200;
const FILTER_ROW_CAP = 500;

function parentDirectoryOf(path: string): string | null {
  const cleaned = path.replace(/[\\/]+$/, '');
  const idx = Math.max(cleaned.lastIndexOf('/'), cleaned.lastIndexOf('\\'));
  if (idx < 0) return null;
  if (idx === 0) return '/';
  const parent = cleaned.slice(0, idx);
  return /^[a-zA-Z]:$/.test(parent) ? `${parent}\\` : parent;
}

function isRecycleDirName(name: string): boolean {
  const lower = name.toLowerCase();
  return name === '#recycle' || name === '.Trash' || lower === '$recycle.bin';
}

export const DirectoryTree: React.FC<DirectoryTreeProps> = ({
  rootNode,
  snapshotId,
  product,
  initialFilter,
  pathSetFilter,
  onClearPathSetFilter,
  onOpenInSunburst,
  onOpenInTreemap,
  onFindDuplicates,
  onExpandTruncated,
  onRevealPath,
  onOpenInTerminal,
  onQuickLook,
  onCopyPath,
  hydratingPaths,
  collectedPaths,
  onToggleCollect,
}) => {
  const [expandedPaths, setExpandedPaths] = useState<Set<string>>(new Set());
  const [childLimits, setChildLimits] = useState<Record<string, number>>({});
  const [sortBy, setSortBy] = useState<SortKey>('size');
  const [sortAsc, setSortAsc] = useState(false);
  const [filterText, setFilterText] = useState(initialFilter || '');
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const rowRefs = useRef<Map<string, HTMLTableRowElement>>(new Map());

  useEffect(() => {
    if (initialFilter !== undefined) {
      setFilterText(initialFilter);
    }
  }, [initialFilter]);

  const rootPath = rootNode?.path ?? null;
  useEffect(() => {
    if (rootPath) {
      setExpandedPaths(new Set([rootPath]));
      setChildLimits({});
      setSelectedKey(rootPath);
    } else {
      setExpandedPaths(new Set());
      setChildLimits({});
      setSelectedKey(null);
    }
  }, [snapshotId, rootPath]);

  const toggleExpand = useCallback(
    (node: FileNode) => {
      const path = node.path;
      const willExpand = !expandedPaths.has(path);
      if (willExpand && node.truncated && onExpandTruncated) {
        onExpandTruncated(path);
      }
      setExpandedPaths((prev) => {
        const next = new Set(prev);
        if (next.has(path)) {
          next.delete(path);
        } else {
          next.add(path);
        }
        return next;
      });
    },
    [expandedPaths, onExpandTruncated],
  );

  const handleHeaderClick = (col: SortKey) => {
    if (sortBy === col) {
      setSortAsc(!sortAsc);
    } else {
      setSortBy(col);
      setSortAsc(col === 'name');
    }
  };

  const totalRootSize = rootNode?.size || 1;

  const sortChildren = useCallback(
    (children: FileNode[]) =>
      sortBy === 'size' && !sortAsc
        ? children
        : [...children].sort((a, b) => {
            if (sortBy === 'name') {
              const cmp = (a.name || '').localeCompare(b.name || '');
              return sortAsc ? cmp : -cmp;
            }
            const getVal = (n: FileNode): number => {
              switch (sortBy) {
                case 'size':
                  return n.size;
                case 'allocated':
                  return n.allocated ?? n.size;
                case 'files':
                  return n.is_dir ? n.files || 0 : 1;
                case 'dirs':
                  return n.is_dir ? n.dirs || 0 : 0;
                case 'mtime':
                  return n.mtime || 0;
              }
            };
            const diff = getVal(a) - getVal(b);
            return sortAsc ? diff : -diff;
          }),
    [sortAsc, sortBy],
  );

  const deferredFilter = useDeferredValue(filterText);
  const normalizedFilter = deferredFilter.trim().toLowerCase();
  const hasPathSet = Boolean(pathSetFilter && pathSetFilter.paths.length > 0);

  const { flattenedRows, filterCapped } = useMemo(() => {
    if (!rootNode) return { flattenedRows: [] as FlatRow[], filterCapped: false };
    const rows: FlatRow[] = [];
    let capped = false;

    if (normalizedFilter || hasPathSet) {
      const targetPaths = pathSetFilter?.paths ?? [];
      const visible = new Set<FileNode>();
      const mark = (node: FileNode): boolean => {
        let selfHit = false;
        if (!node.is_aggregate) {
          const textOk = !normalizedFilter || node.name.toLowerCase().includes(normalizedFilter);
          const pathOk =
            !hasPathSet ||
            targetPaths.some(
              (tp) => isSameOrDescendantPath(node.path, tp) || isSameOrDescendantPath(tp, node.path),
            );
          if (hasPathSet && !normalizedFilter) {
            selfHit = targetPaths.some((tp) => isSameOrDescendantPath(node.path, tp));
          } else {
            selfHit = textOk && pathOk;
          }
        }
        let childHit = false;
        if (node.children) {
          for (const c of node.children) {
            if (mark(c)) childHit = true;
          }
        }
        if (selfHit || childHit) visible.add(node);
        return selfHit || childHit;
      };
      mark(rootNode);

      const traverseFiltered = (node: FileNode, depth: number) => {
        if (rows.length >= FILTER_ROW_CAP) {
          capped = true;
          return;
        }
        if (!visible.has(node)) return;

        rows.push({ type: 'node', key: node.path, node, depth });
        if (node.is_dir && node.children) {
          for (const child of sortChildren(node.children)) {
            if (rows.length >= FILTER_ROW_CAP) {
              capped = true;
              break;
            }
            traverseFiltered(child, depth + 1);
          }
        }
      };

      traverseFiltered(rootNode, 0);
      return { flattenedRows: rows, filterCapped: capped };
    }

    const traverse = (node: FileNode, depth: number) => {
      rows.push({ type: 'node', key: node.path, node, depth });

      if (node.is_dir && expandedPaths.has(node.path)) {
        if (node.children && node.children.length > 0) {
          const sorted = sortChildren(node.children);
          const cap = childLimits[node.path] || DEFAULT_CHILD_LIMIT;
          const visible = sorted.slice(0, cap);

          for (const child of visible) {
            traverse(child, depth + 1);
          }

          if (sorted.length > visible.length) {
            rows.push({
              type: 'more',
              key: `${node.path}::more`,
              depth: depth + 1,
              remaining: sorted.length - visible.length,
              parentPath: node.path,
            });
          }
        } else if (hydratingPaths?.has(node.path)) {
          rows.push({
            type: 'loading',
            key: `${node.path}::loading`,
            depth: depth + 1,
            parentPath: node.path,
          });
        }
      }
    };

    traverse(rootNode, 0);
    return { flattenedRows: rows, filterCapped: false };
  }, [rootNode, expandedPaths, childLimits, hydratingPaths, sortChildren, normalizedFilter, hasPathSet, pathSetFilter]);

  const nodeRows = useMemo(() => flattenedRows.filter((r) => r.type === 'node' && r.node), [flattenedRows]);

  const openMenuAt = useCallback(
    (node: FileNode, x: number, y: number) => {
      if (node.is_aggregate) return;
      const items: ContextMenuItem[] = [];
      const hasKids =
        node.is_dir && (Boolean(node.children && node.children.length > 0) || Boolean(node.truncated));

      if (hasKids) {
        items.push({
          id: 'toggle-expand',
          label: expandedPaths.has(node.path) ? 'Collapse Folder' : 'Expand Folder',
          icon: <FolderOpen size={14} strokeWidth={1.5} />,
          onSelect: () => toggleExpand(node),
        });
      }
      if (onOpenInSunburst && !node.error) {
        const target = node.is_dir ? node.path : parentDirectoryOf(node.path) || rootNode?.path;
        if (target) {
          items.push({
            id: 'open-sunburst',
            label: 'Open in Sunburst',
            icon: <Disc size={14} strokeWidth={1.5} />,
            onSelect: () => onOpenInSunburst(target),
          });
        }
      }
      if (onOpenInTreemap && !node.error) {
        const target = node.is_dir ? node.path : parentDirectoryOf(node.path) || rootNode?.path;
        if (target) {
          items.push({
            id: 'open-treemap',
            label: 'Open in Treemap',
            icon: <Grid2x2 size={14} strokeWidth={1.5} />,
            onSelect: () => onOpenInTreemap(target),
          });
        }
      }
      if (!node.is_dir && product?.can_quick_look && onQuickLook) {
        items.push({
          id: 'quick-look',
          label: 'Quick Look',
          icon: <Eye size={14} strokeWidth={1.5} />,
          shortcut: 'Space',
          separatorBefore: items.length > 0,
          onSelect: () => onQuickLook(node.path),
        });
      }
      if (product?.can_reveal_in_os) {
        items.push({
          id: 'reveal',
          label: product.reveal_label,
          icon: <ExternalLink size={14} strokeWidth={1.5} />,
          separatorBefore: items.length > 0 && !(!node.is_dir && product?.can_quick_look && onQuickLook),
          onSelect: () => {
            if (onRevealPath) onRevealPath(node.path);
            else void revealPath(node.path);
          },
        });
      }
      if (product?.can_open_terminal && onOpenInTerminal) {
        items.push({
          id: 'open-terminal',
          label: 'Open in Terminal',
          icon: <Terminal size={14} strokeWidth={1.5} />,
          onSelect: () => onOpenInTerminal(node.path),
        });
      }
      items.push({
        id: 'copy-path',
        label: 'Copy Path',
        icon: <Copy size={14} strokeWidth={1.5} />,
        shortcut: `${isMacPlatform() ? '⌘' : 'Ctrl+'}C`,
        separatorBefore: !product?.can_reveal_in_os && !product?.can_open_terminal && items.length > 0,
        onSelect: () => {
          if (onCopyPath) onCopyPath(node.path);
          else navigator.clipboard?.writeText(node.path);
        },
      });
      if (!node.error && onToggleCollect) {
        const staged = Boolean(collectedPaths?.has(node.path));
        items.push({
          id: 'collect',
          label: staged ? 'Unstage from Collector' : 'Stage in Collector',
          icon: staged ? <Check size={14} strokeWidth={1.5} /> : <Plus size={14} strokeWidth={1.5} />,
          separatorBefore: true,
          onSelect: () =>
            onToggleCollect({
              path: node.path,
              name: node.name,
              size: node.size,
              is_dir: node.is_dir,
            }),
        });
      }
      if (node.is_dir && !node.error && onFindDuplicates) {
        items.push({
          id: 'find-dupes',
          label: 'Find Duplicates Here',
          icon: <Search size={14} strokeWidth={1.5} />,
          onSelect: () => onFindDuplicates(node.path),
        });
      }

      setContextMenu({ x, y, title: node.name, items });
    },
    [
      collectedPaths,
      expandedPaths,
      onCopyPath,
      onFindDuplicates,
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
      toggleExpand,
    ],
  );

  const handleRowContextMenu = (e: React.MouseEvent, node: FileNode) => {
    if (node.is_aggregate) return;
    e.preventDefault();
    setSelectedKey(node.path);
    openMenuAt(node, e.clientX, e.clientY);
  };

  // Keyboard navigation across tree rows
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (contextMenu || document.querySelector('dialog[open]')) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
      if (nodeRows.length === 0) return;

      const curIdx = nodeRows.findIndex((r) => r.key === selectedKey);
      const activeRow = curIdx >= 0 ? nodeRows[curIdx] : nodeRows[0];
      const activeNode = activeRow?.node;

      if (e.key === 'ArrowDown') {
        e.preventDefault();
        const nextIdx = curIdx < 0 ? 0 : Math.min(nodeRows.length - 1, curIdx + 1);
        const key = nodeRows[nextIdx].key;
        setSelectedKey(key);
        rowRefs.current.get(key)?.scrollIntoView({ block: 'nearest' });
        return;
      }

      if (e.key === 'ArrowUp') {
        e.preventDefault();
        const nextIdx = curIdx <= 0 ? 0 : curIdx - 1;
        const key = nodeRows[nextIdx].key;
        setSelectedKey(key);
        rowRefs.current.get(key)?.scrollIntoView({ block: 'nearest' });
        return;
      }

      if (!activeNode) return;

      if (e.key === 'ArrowRight' && !normalizedFilter && !hasPathSet) {
        const hasKids =
          activeNode.is_dir &&
          (Boolean(activeNode.children && activeNode.children.length > 0) || Boolean(activeNode.truncated));
        if (hasKids) {
          e.preventDefault();
          if (!expandedPaths.has(activeNode.path)) {
            toggleExpand(activeNode);
          } else if (curIdx >= 0 && curIdx + 1 < nodeRows.length && nodeRows[curIdx + 1].depth > activeRow.depth) {
            const nextKey = nodeRows[curIdx + 1].key;
            setSelectedKey(nextKey);
            rowRefs.current.get(nextKey)?.scrollIntoView({ block: 'nearest' });
          }
        }
        return;
      }

      if (e.key === 'ArrowLeft' && !normalizedFilter && !hasPathSet) {
        e.preventDefault();
        if (activeNode.is_dir && expandedPaths.has(activeNode.path)) {
          toggleExpand(activeNode);
        } else if (curIdx > 0) {
          for (let i = curIdx - 1; i >= 0; i--) {
            if (nodeRows[i].depth < activeRow.depth) {
              const parentKey = nodeRows[i].key;
              setSelectedKey(parentKey);
              rowRefs.current.get(parentKey)?.scrollIntoView({ block: 'nearest' });
              break;
            }
          }
        }
        return;
      }

      if (e.key === 'Enter' && !activeNode.is_aggregate && !activeNode.error) {
        const target = activeNode.is_dir ? activeNode.path : parentDirectoryOf(activeNode.path) || rootNode?.path;
        if (target && onOpenInTreemap) {
          e.preventDefault();
          onOpenInTreemap(target);
        }
        return;
      }

      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'c') {
        const sel = window.getSelection?.();
        if (sel && sel.toString().length > 0) return;
        if (!activeNode.is_aggregate) {
          e.preventDefault();
          if (onCopyPath) onCopyPath(activeNode.path);
          else navigator.clipboard?.writeText(activeNode.path);
        }
        return;
      }

      if (e.key === ' ' && !e.metaKey && !e.ctrlKey && !e.altKey && !activeNode.is_aggregate) {
        e.preventDefault();
        if (!activeNode.is_dir && product?.can_quick_look && onQuickLook) {
          onQuickLook(activeNode.path);
        } else if (!activeNode.error && onToggleCollect) {
          onToggleCollect({
            path: activeNode.path,
            name: activeNode.name,
            size: activeNode.size,
            is_dir: activeNode.is_dir,
          });
        }
        return;
      }

      if ((e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) && !activeNode.is_aggregate) {
        e.preventDefault();
        const rowEl = rowRefs.current.get(activeRow.key);
        const rect = rowEl?.getBoundingClientRect();
        openMenuAt(
          activeNode,
          rect ? Math.min(window.innerWidth - 230, rect.left + 120) : Math.round(window.innerWidth * 0.5),
          rect ? rect.bottom + 2 : Math.round(window.innerHeight * 0.45),
        );
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [
    contextMenu,
    expandedPaths,
    hasPathSet,
    nodeRows,
    normalizedFilter,
    onCopyPath,
    onOpenInTreemap,
    onQuickLook,
    onToggleCollect,
    openMenuAt,
    product?.can_quick_look,
    rootNode?.path,
    selectedKey,
    toggleExpand,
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
        <FolderTree size={24} strokeWidth={1.5} aria-hidden="true" />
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
          placeholder="Filter folders"
          aria-label="Filter folders and files"
          value={filterText}
          onChange={(e) => setFilterText(e.target.value)}
        />
        {hasPathSet && pathSetFilter && (
          <span className="chip chip-active mono" title={pathSetFilter.paths.join('\n')}>
            <span>
              {pathSetFilter.label} ({pathSetFilter.paths.length})
            </span>
            {onClearPathSetFilter && (
              <button
                type="button"
                className="chip-remove"
                onClick={onClearPathSetFilter}
                aria-label="Clear path filter"
              >
                <X size={12} strokeWidth={1.5} aria-hidden="true" />
              </button>
            )}
          </span>
        )}
        <span className="text-muted tabular" style={{ fontSize: '12px' }}>
          {nodeRows.length.toLocaleString()} visible
          {filterCapped ? ` (cap ${FILTER_ROW_CAP})` : ''}
        </span>
      </div>

      <div tabIndex={0} role="region" aria-label="Directory breakdown" className="table-scroll-wrapper">
        <table className="dsm-table">
          <thead>
            <tr>
              <th scope="col" style={{ minWidth: '220px' }} className="sortable" aria-sort={ariaSortFor('name')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('name')}>
                  <span>Name</span> <SortIcon col="name" />
                </button>
              </th>
              <th scope="col" style={{ width: '128px' }}>Share</th>
              <th scope="col" style={{ width: '88px' }} className="sortable num" aria-sort={ariaSortFor('size')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('size')}>
                  <span>Size</span> <SortIcon col="size" />
                </button>
              </th>
              <th scope="col" style={{ width: '88px' }} className="sortable num" aria-sort={ariaSortFor('allocated')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('allocated')}>
                  <span>On disk</span> <SortIcon col="allocated" />
                </button>
              </th>
              <th scope="col" style={{ width: '68px' }} className="sortable num" aria-sort={ariaSortFor('files')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('files')}>
                  <span>Files</span> <SortIcon col="files" />
                </button>
              </th>
              <th scope="col" style={{ width: '60px' }} className="sortable num col-dirs" aria-sort={ariaSortFor('dirs')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('dirs')}>
                  <span>Dirs</span> <SortIcon col="dirs" />
                </button>
              </th>
              <th scope="col" style={{ width: '96px' }} className="sortable num" aria-sort={ariaSortFor('mtime')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('mtime')}>
                  <span>Modified</span> <SortIcon col="mtime" />
                </button>
              </th>
            </tr>
          </thead>
          <tbody>
            {flattenedRows.map((row) => {
              if (row.type === 'loading') {
                return (
                  <tr key={row.key}>
                    <td colSpan={7}>
                      <div style={{ paddingLeft: `${row.depth * 20 + 24}px` }}>
                        <span className="hydrating-pill">Loading…</span>
                      </div>
                    </td>
                  </tr>
                );
              }

              if (row.type === 'more' && row.parentPath) {
                return (
                  <tr key={row.key}>
                    <td colSpan={7}>
                      <div style={{ paddingLeft: `${row.depth * 20}px` }}>
                        <button
                          type="button"
                          className="dsm-btn dsm-btn-sm"
                          onClick={() =>
                            setChildLimits((prev) => ({
                              ...prev,
                              [row.parentPath!]: (prev[row.parentPath!] || DEFAULT_CHILD_LIMIT) + 200,
                            }))
                          }
                        >
                          Show 200 more ({row.remaining?.toLocaleString()} remaining)
                        </button>
                      </div>
                    </td>
                  </tr>
                );
              }

              const node = row.node!;
              const isExpanded = expandedPaths.has(node.path) || Boolean(normalizedFilter) || hasPathSet;
              const hasKids =
                node.is_dir && (Boolean(node.children && node.children.length > 0) || Boolean(node.truncated));
              const pct = Math.min(100, (node.size / totalRootSize) * 100);
              const isHydrating = Boolean(hydratingPaths?.has(node.path));
              const isSelected = selectedKey === row.key;

              return (
                <tr
                  key={row.key}
                  ref={(el) => {
                    if (el) rowRefs.current.set(row.key, el);
                    else rowRefs.current.delete(row.key);
                  }}
                  className={isSelected ? 'is-selected' : undefined}
                  aria-selected={isSelected}
                  onClick={() => setSelectedKey(row.key)}
                  onDoubleClick={() => node.is_dir && toggleExpand(node)}
                  onContextMenu={(e) => handleRowContextMenu(e, node)}
                >
                  <td>
                    <div className="tree-cell" style={{ paddingLeft: `${row.depth * 20}px` }}>
                      <button
                        type="button"
                        className="expander-btn"
                        disabled={!hasKids || Boolean(normalizedFilter) || hasPathSet}
                        onClick={(e) => {
                          e.stopPropagation();
                          if (node.is_dir) toggleExpand(node);
                        }}
                        aria-label={isExpanded ? 'Collapse folder' : 'Expand folder'}
                      >
                        {hasKids ? (
                          isExpanded ? (
                            <ChevronDown size={12} strokeWidth={1.5} />
                          ) : (
                            <ChevronRight size={12} strokeWidth={1.5} />
                          )
                        ) : null}
                      </button>
                      <span className="row-icon" aria-hidden="true">
                        {node.is_dir ? (
                          node.error ? (
                            <Lock size={14} strokeWidth={1.5} className="text-warn" />
                          ) : node.is_recycle || isRecycleDirName(node.name) ? (
                            <Trash2 size={14} strokeWidth={1.5} />
                          ) : isExpanded ? (
                            <FolderOpen size={14} strokeWidth={1.5} />
                          ) : (
                            <Folder size={14} strokeWidth={1.5} />
                          )
                        ) : node.is_aggregate ? (
                          <Layers size={14} strokeWidth={1.5} />
                        ) : (
                          <File size={14} strokeWidth={1.5} />
                        )}
                      </span>
                      <span
                        className={node.is_aggregate ? 'text-muted' : undefined}
                        title={node.error ? `${node.path} — ${node.error}` : node.path}
                      >
                        {node.name}
                      </span>
                      {isHydrating && <span className="hydrating-pill">Loading…</span>}
                      <div className="row-actions">
                        {node.is_dir && !node.error && onOpenInTreemap && (
                          <button
                            type="button"
                            className="row-action-btn"
                            onClick={(e) => {
                              e.stopPropagation();
                              onOpenInTreemap(node.path);
                            }}
                            title="Open in Treemap"
                          >
                            <Grid2x2 size={12} strokeWidth={1.5} aria-hidden="true" />
                            <span>Treemap</span>
                          </button>
                        )}
                        {!node.is_aggregate && collectedPaths?.has(node.path) && (
                          <span className="sunburst-staged-dot" title="Staged in Collector" aria-label="Staged" />
                        )}
                        {!node.is_aggregate && (
                          <button
                            type="button"
                            className="row-menu-btn"
                            aria-haspopup="menu"
                            aria-label={`Actions for ${node.name}`}
                            title="Actions"
                            onClick={(e) => {
                              e.stopPropagation();
                              const rect = e.currentTarget.getBoundingClientRect();
                              setSelectedKey(node.path);
                              openMenuAt(node, rect.right - 220, rect.bottom + 4);
                            }}
                          >
                            <MoreHorizontal size={14} strokeWidth={1.5} aria-hidden="true" />
                          </button>
                        )}
                      </div>
                    </div>
                  </td>
                  <td>
                    <div className="pct-bar-wrap">
                      <div className="pct-bar-track">
                        <div className="pct-bar-fill" style={{ transform: `scaleX(${pct / 100})` }} />
                      </div>
                      <span className="pct-val">{pct.toFixed(1)}%</span>
                    </div>
                  </td>
                  <td className="num tabular">{formatBytes(node.size)}</td>
                  <td className="num tabular text-muted">{formatBytes(node.allocated ?? node.size)}</td>
                  <td className="num tabular">{node.is_dir ? (node.files || 0).toLocaleString() : '1'}</td>
                  <td className="num tabular col-dirs">{node.is_dir ? (node.dirs || 0).toLocaleString() : '0'}</td>
                  <td className="num tabular text-muted">
                    {node.mtime ? new Date(node.mtime * 1000).toLocaleDateString() : '—'}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>

      <ContextMenu menu={contextMenu} onClose={() => setContextMenu(null)} />
    </div>
  );
};
