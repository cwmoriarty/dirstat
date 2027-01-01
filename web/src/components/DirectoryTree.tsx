import React, { useState, useMemo, useEffect, useDeferredValue, useCallback } from 'react';
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Disc,
  ExternalLink,
  File,
  Folder,
  FolderOpen,
  FolderTree,
  Grid2x2,
  Layers,
  Lock,
  Plus,
  Search,
  Trash2,
} from 'lucide-react';
import { CollectedItem, FileNode, ProductProfile } from '../types';
import { formatBytes, revealPath } from '../api/client';
import { ContextMenu, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

interface DirectoryTreeProps {
  rootNode: FileNode | null;
  snapshotId?: string;
  product?: ProductProfile;
  initialFilter?: string;
  onOpenInSunburst?: (path: string) => void;
  onOpenInTreemap?: (path: string) => void;
  onFindDuplicates?: (path: string) => void;
  onExpandTruncated?: (path: string) => Promise<void> | void;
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

export const DirectoryTree: React.FC<DirectoryTreeProps> = ({
  rootNode,
  snapshotId,
  product,
  initialFilter,
  onOpenInSunburst,
  onOpenInTreemap,
  onFindDuplicates,
  onExpandTruncated,
  hydratingPaths,
  collectedPaths,
  onToggleCollect,
}) => {
  const [expandedPaths, setExpandedPaths] = useState<Set<string>>(new Set());
  const [childLimits, setChildLimits] = useState<Record<string, number>>({});
  const [sortBy, setSortBy] = useState<SortKey>('size');
  const [sortAsc, setSortAsc] = useState(false);
  const [filterText, setFilterText] = useState(initialFilter || '');
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);

  useEffect(() => {
    if (initialFilter !== undefined) {
      setFilterText(initialFilter);
    }
  }, [initialFilter]);

  // Reset expansion state ONLY when snapshotId or root path changes — never on rootNode object identity.
  const rootPath = rootNode?.path ?? null;
  useEffect(() => {
    if (rootPath) {
      setExpandedPaths(new Set([rootPath]));
      setChildLimits({});
    } else {
      setExpandedPaths(new Set());
      setChildLimits({});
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

  const { flattenedRows, filterCapped } = useMemo(() => {
    if (!rootNode) return { flattenedRows: [] as FlatRow[], filterCapped: false };
    const rows: FlatRow[] = [];
    let capped = false;

    if (normalizedFilter) {
      const visible = new Set<FileNode>();
      const mark = (node: FileNode): boolean => {
        let hit = !node.is_aggregate && node.name.toLowerCase().includes(normalizedFilter);
        if (node.children) {
          for (const c of node.children) {
            if (mark(c)) hit = true;
          }
        }
        if (hit) visible.add(node);
        return hit;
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
  }, [rootNode, expandedPaths, childLimits, hydratingPaths, sortChildren, normalizedFilter]);

  const handleRowContextMenu = (e: React.MouseEvent, node: FileNode) => {
    if (node.is_aggregate) return;
    e.preventDefault();
    const items: ContextMenuItem[] = [];
    const hasKids =
      node.is_dir && (Boolean(node.children && node.children.length > 0) || Boolean(node.truncated));

    if (hasKids) {
      items.push({
        id: 'toggle-expand',
        label: expandedPaths.has(node.path) ? 'Collapse Folder' : 'Expand Folder',
        icon: <FolderOpen size={13} strokeWidth={1.6} />,
        onSelect: () => toggleExpand(node),
      });
    }
    if (onOpenInSunburst && !node.error) {
      const target = node.is_dir ? node.path : parentDirectoryOf(node.path) || rootNode?.path;
      if (target) {
        items.push({
          id: 'open-sunburst',
          label: 'Open in Sunburst',
          icon: <Disc size={13} strokeWidth={1.6} />,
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
          icon: <Grid2x2 size={13} strokeWidth={1.6} />,
          onSelect: () => onOpenInTreemap(target),
        });
      }
    }
    if (product?.can_reveal_in_os) {
      items.push({
        id: 'reveal',
        label: product.reveal_label,
        icon: <ExternalLink size={13} strokeWidth={1.6} />,
        separatorBefore: items.length > 0,
        onSelect: () => revealPath(node.path).catch(() => {}),
      });
    }
    items.push({
      id: 'copy-path',
      label: 'Copy Path',
      icon: <Copy size={13} strokeWidth={1.6} />,
      separatorBefore: !product?.can_reveal_in_os && items.length > 0,
      onSelect: () => {
        navigator.clipboard?.writeText(node.path);
      },
    });
    if (!node.error && onToggleCollect) {
      const staged = Boolean(collectedPaths?.has(node.path));
      items.push({
        id: 'collect',
        label: staged ? 'Unstage from Collector' : 'Stage in Collector',
        icon: staged ? <Check size={13} strokeWidth={1.75} /> : <Plus size={13} strokeWidth={1.75} />,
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
        icon: <Search size={13} strokeWidth={1.6} />,
        onSelect: () => onFindDuplicates(node.path),
      });
    }

    setContextMenu({ x: e.clientX, y: e.clientY, title: node.name, items });
  };

  const ariaSortFor = (col: SortKey): 'ascending' | 'descending' | 'none' =>
    sortBy === col ? (sortAsc ? 'ascending' : 'descending') : 'none';

  const SortIcon = ({ col }: { col: SortKey }) => {
    if (sortBy !== col) return null;
    return sortAsc ? <ArrowUp size={12} strokeWidth={1.75} aria-hidden="true" /> : <ArrowDown size={12} strokeWidth={1.75} aria-hidden="true" />;
  };

  if (!rootNode) {
    return (
      <div className="empty-state">
        <FolderTree size={28} strokeWidth={1.5} aria-hidden="true" />
        <div className="empty-state-title">No scan loaded</div>
        <div className="empty-state-desc">
          Run a scan or load a saved snapshot from History to inspect the directory hierarchy.
        </div>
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
          placeholder="Filter folders and files"
          aria-label="Filter folders and files"
          value={filterText}
          onChange={(e) => setFilterText(e.target.value)}
        />
        <span className="text-muted tabular" style={{ fontSize: '12px' }}>
          {flattenedRows.filter((r) => r.type === 'node').length.toLocaleString()} visible
          {filterCapped ? ` (capped at ${FILTER_ROW_CAP})` : ''}
        </span>
      </div>

      <div tabIndex={0} role="region" aria-label="Directory breakdown" className="table-scroll-wrapper">
        <table className="dsm-table">
          <thead>
            <tr>
              <th scope="col" className="sortable" aria-sort={ariaSortFor('name')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('name')}>
                  <span>Name</span> <SortIcon col="name" />
                </button>
              </th>
              <th scope="col" style={{ width: '160px' }}>Share</th>
              <th scope="col" style={{ width: '104px' }} className="sortable num" aria-sort={ariaSortFor('size')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('size')}>
                  <span>Size</span> <SortIcon col="size" />
                </button>
              </th>
              <th scope="col" style={{ width: '104px' }} className="sortable num" aria-sort={ariaSortFor('allocated')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('allocated')}>
                  <span>Allocated</span> <SortIcon col="allocated" />
                </button>
              </th>
              <th scope="col" style={{ width: '80px' }} className="sortable num" aria-sort={ariaSortFor('files')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('files')}>
                  <span>Files</span> <SortIcon col="files" />
                </button>
              </th>
              <th scope="col" style={{ width: '80px' }} className="sortable num" aria-sort={ariaSortFor('dirs')}>
                <button type="button" className="th-sort-btn" onClick={() => handleHeaderClick('dirs')}>
                  <span>Dirs</span> <SortIcon col="dirs" />
                </button>
              </th>
              <th scope="col" style={{ width: '112px' }} className="sortable num" aria-sort={ariaSortFor('mtime')}>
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
                      <div style={{ paddingLeft: `${row.depth * 20 + 26}px` }}>
                        <span className="hydrating-pill">Loading folder…</span>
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
              const isExpanded = expandedPaths.has(node.path) || Boolean(normalizedFilter);
              const hasKids =
                node.is_dir && (Boolean(node.children && node.children.length > 0) || Boolean(node.truncated));
              const pct = Math.min(100, (node.size / totalRootSize) * 100);
              const isHydrating = Boolean(hydratingPaths?.has(node.path));

              return (
                <tr
                  key={row.key}
                  onDoubleClick={() => node.is_dir && toggleExpand(node)}
                  onContextMenu={(e) => handleRowContextMenu(e, node)}
                >
                  <td>
                    <div className="tree-cell" style={{ paddingLeft: `${row.depth * 20}px` }}>
                      <button
                        type="button"
                        className="expander-btn"
                        disabled={!hasKids || Boolean(normalizedFilter)}
                        onClick={(e) => {
                          e.stopPropagation();
                          if (node.is_dir) toggleExpand(node);
                        }}
                        aria-label={isExpanded ? 'Collapse folder' : 'Expand folder'}
                      >
                        {hasKids ? (
                          isExpanded ? (
                            <ChevronDown size={14} strokeWidth={1.5} />
                          ) : (
                            <ChevronRight size={14} strokeWidth={1.5} />
                          )
                        ) : null}
                      </button>
                      <span className="row-icon" aria-hidden="true">
                        {node.is_dir ? (
                          node.error ? (
                            <Lock size={15} strokeWidth={1.5} className="text-warn" />
                          ) : node.is_recycle || node.name === '#recycle' ? (
                            <Trash2 size={16} strokeWidth={1.5} />
                          ) : isExpanded ? (
                            <FolderOpen size={16} strokeWidth={1.5} />
                          ) : (
                            <Folder size={16} strokeWidth={1.5} />
                          )
                        ) : node.is_aggregate ? (
                          <Layers size={16} strokeWidth={1.5} />
                        ) : (
                          <File size={16} strokeWidth={1.5} />
                        )}
                      </span>
                      <span
                        className={node.is_aggregate ? 'text-muted' : undefined}
                        title={
                          node.is_aggregate
                            ? 'Smallest items in this folder, grouped to keep the view fast'
                            : node.error
                              ? `${node.path} — ${node.error}`
                              : node.path
                        }
                      >
                        {node.name}
                      </span>
                      {isHydrating && <span className="hydrating-pill">Loading folder…</span>}
                      <div className="row-actions">
                        {node.is_dir && !node.error && onOpenInTreemap && (
                          <button
                            type="button"
                            className="row-action-btn"
                            onClick={(e) => {
                              e.stopPropagation();
                              onOpenInTreemap(node.path);
                            }}
                            title="Zoom to folder in Treemap"
                          >
                            <Grid2x2 size={12} strokeWidth={1.5} />
                            <span>Treemap</span>
                          </button>
                        )}
                        {!node.is_aggregate && !node.error && onToggleCollect && (
                          <button
                            type="button"
                            className={`row-action-btn ${collectedPaths?.has(node.path) ? 'is-active' : ''}`}
                            onClick={(e) => {
                              e.stopPropagation();
                              onToggleCollect({
                                path: node.path,
                                name: node.name,
                                size: node.size,
                                is_dir: node.is_dir,
                              });
                            }}
                            title={collectedPaths?.has(node.path) ? 'Remove from Collector' : 'Add to Collector'}
                          >
                            {collectedPaths?.has(node.path) ? (
                              <Check size={12} strokeWidth={1.75} />
                            ) : (
                              <Plus size={12} strokeWidth={1.75} />
                            )}
                            <span>{collectedPaths?.has(node.path) ? 'Staged' : 'Collect'}</span>
                          </button>
                        )}
                        {!node.is_aggregate && product?.can_reveal_in_os && (
                          <button
                            type="button"
                            className="row-action-btn"
                            onClick={(e) => {
                              e.stopPropagation();
                              revealPath(node.path).catch(() => {});
                            }}
                            title={product.reveal_label}
                          >
                            <ExternalLink size={12} strokeWidth={1.5} />
                          </button>
                        )}
                      </div>
                    </div>
                  </td>
                  <td>
                    <div className="pct-bar-wrap">
                      <div className="pct-bar-track">
                        <div className="pct-bar-fill" style={{ width: `${pct}%` }} />
                      </div>
                      <span className="pct-val">{pct.toFixed(1)}%</span>
                    </div>
                  </td>
                  <td className="num tabular">{formatBytes(node.size)}</td>
                  <td className="num tabular text-muted">{formatBytes(node.allocated ?? node.size)}</td>
                  <td className="num tabular">{node.is_dir ? (node.files || 0).toLocaleString() : '1'}</td>
                  <td className="num tabular">{node.is_dir ? (node.dirs || 0).toLocaleString() : '0'}</td>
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
