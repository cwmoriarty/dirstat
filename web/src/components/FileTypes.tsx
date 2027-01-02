import React, { useState, useMemo, useEffect, useCallback, useRef } from 'react';
import { ArrowDown, ArrowUp, Copy, FileText, Tag } from 'lucide-react';
import { ExtensionStat, FileNode } from '../types';
import { formatBytes, getExtensionColor } from '../api/client';
import { computeExtensionsFromNode } from '../utils/treeOps';
import { ContextMenu, type ContextMenuItem, type ContextMenuState } from './ContextMenu';

interface FileTypesProps {
  extensions: ExtensionStat[];
  activeFolderNode?: FileNode | null;
  rootPath?: string;
  onSelectExtension?: (ext: string) => void;
  onCopyText?: (text: string) => void;
}

type SortKey = 'ext' | 'size' | 'allocated' | 'count';

export const FileTypes: React.FC<FileTypesProps> = ({
  extensions,
  activeFolderNode,
  rootPath,
  onSelectExtension,
  onCopyText,
}) => {
  const [filterText, setFilterText] = useState('');
  const [sortBy, setSortBy] = useState<SortKey>('size');
  const [sortAsc, setSortAsc] = useState(false);
  const [scope, setScope] = useState<'all' | 'folder'>('all');
  const [selectedExt, setSelectedExt] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const rowRefs = useRef<Map<string, HTMLTableRowElement>>(new Map());

  const canScopeFolder = Boolean(
    activeFolderNode && activeFolderNode.is_dir && activeFolderNode.path !== rootPath,
  );
  const effectiveScope = canScopeFolder ? scope : 'all';

  const scopedExtensions = useMemo(() => {
    if (effectiveScope === 'folder' && activeFolderNode) {
      return computeExtensionsFromNode(activeFolderNode);
    }
    return extensions;
  }, [effectiveScope, activeFolderNode, extensions]);

  const sortedExtensions = useMemo(() => {
    const q = filterText.trim().toLowerCase();
    const list = q
      ? scopedExtensions.filter((e) => e.ext.toLowerCase().includes(q))
      : [...scopedExtensions];
    list.sort((a, b) => {
      let cmp = 0;
      switch (sortBy) {
        case 'ext':
          cmp = a.ext.localeCompare(b.ext);
          break;
        case 'size':
          cmp = a.size - b.size;
          break;
        case 'allocated':
          cmp = a.allocated - b.allocated;
          break;
        case 'count':
          cmp = a.count - b.count;
          break;
      }
      return sortAsc ? cmp : -cmp;
    });
    return list;
  }, [scopedExtensions, filterText, sortBy, sortAsc]);

  const openMenuAt = useCallback(
    (ext: ExtensionStat, x: number, y: number) => {
      const items: ContextMenuItem[] = [];
      if (onSelectExtension) {
        items.push({
          id: 'show-files',
          label: `Show ${ext.ext} files`,
          icon: <FileText size={14} strokeWidth={1.5} />,
          onSelect: () => onSelectExtension(ext.ext),
        });
      }
      items.push({
        id: 'copy-ext',
        label: 'Copy extension',
        icon: <Copy size={14} strokeWidth={1.5} />,
        onSelect: () => {
          if (onCopyText) onCopyText(ext.ext);
          else navigator.clipboard?.writeText(ext.ext);
        },
      });
      setContextMenu({ x, y, title: ext.ext, items });
    },
    [onCopyText, onSelectExtension],
  );

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (contextMenu || document.querySelector('dialog[open]')) return;
      const tag = document.activeElement?.tagName;
      if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
      if (sortedExtensions.length === 0) return;

      const curIdx = sortedExtensions.findIndex((item) => item.ext === selectedExt);
      const active = curIdx >= 0 ? sortedExtensions[curIdx] : sortedExtensions[0];

      if (e.key === 'ArrowDown') {
        e.preventDefault();
        const nextIdx = curIdx < 0 ? 0 : Math.min(sortedExtensions.length - 1, curIdx + 1);
        const ext = sortedExtensions[nextIdx].ext;
        setSelectedExt(ext);
        rowRefs.current.get(ext)?.scrollIntoView({ block: 'nearest' });
        return;
      }

      if (e.key === 'ArrowUp') {
        e.preventDefault();
        const nextIdx = curIdx <= 0 ? 0 : curIdx - 1;
        const ext = sortedExtensions[nextIdx].ext;
        setSelectedExt(ext);
        rowRefs.current.get(ext)?.scrollIntoView({ block: 'nearest' });
        return;
      }

      if (!active) return;

      if (e.key === 'Enter' && onSelectExtension) {
        e.preventDefault();
        onSelectExtension(active.ext);
        return;
      }

      if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'c') {
        const sel = window.getSelection?.();
        if (sel && sel.toString().length > 0) return;
        e.preventDefault();
        if (onCopyText) onCopyText(active.ext);
        else navigator.clipboard?.writeText(active.ext);
        return;
      }

      if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
        e.preventDefault();
        const rowEl = rowRefs.current.get(active.ext);
        const rect = rowEl?.getBoundingClientRect();
        openMenuAt(
          active,
          rect ? Math.min(window.innerWidth - 230, rect.left + 120) : Math.round(window.innerWidth * 0.5),
          rect ? rect.bottom + 2 : Math.round(window.innerHeight * 0.45),
        );
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [contextMenu, onCopyText, onSelectExtension, openMenuAt, selectedExt, sortedExtensions]);

  const handleSort = (col: SortKey) => {
    if (sortBy === col) {
      setSortAsc(!sortAsc);
    } else {
      setSortBy(col);
      setSortAsc(col === 'ext');
    }
  };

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

  if (extensions.length === 0) {
    return (
      <div className="empty-state">
        <Tag size={24} strokeWidth={1.5} aria-hidden="true" />
        <div className="empty-state-title">No file type data</div>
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
          placeholder="Filter extensions"
          aria-label="Filter file extensions"
          value={filterText}
          onChange={(e) => setFilterText(e.target.value)}
        />
        {canScopeFolder && activeFolderNode && (
          <div className="seg-control" role="group" aria-label="Extension breakdown scope">
            <button
              type="button"
              className={`seg-btn ${effectiveScope === 'all' ? 'active' : ''}`}
              onClick={() => setScope('all')}
            >
              Entire scan
            </button>
            <button
              type="button"
              className={`seg-btn ${effectiveScope === 'folder' ? 'active' : ''}`}
              onClick={() => setScope('folder')}
              title={activeFolderNode.path}
            >
              {activeFolderNode.name}
            </button>
          </div>
        )}
        <span className="text-muted tabular" style={{ fontSize: '12px' }}>
          {sortedExtensions.length.toLocaleString()} types
        </span>
      </div>

      <div tabIndex={0} role="region" aria-label="File types breakdown" className="table-scroll-wrapper">
        <table className="dsm-table">
          <thead>
            <tr>
              <th scope="col" style={{ width: '160px' }} className="sortable" aria-sort={ariaSortFor('ext')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('ext')}>
                  <span>Extension</span> <SortIcon col="ext" />
                </button>
              </th>
              <th scope="col" style={{ width: '200px' }}>Share</th>
              <th scope="col" style={{ width: '104px' }} className="sortable num" aria-sort={ariaSortFor('size')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('size')}>
                  <span>Logical</span> <SortIcon col="size" />
                </button>
              </th>
              <th scope="col" style={{ width: '104px' }} className="sortable num" aria-sort={ariaSortFor('allocated')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('allocated')}>
                  <span>On disk</span> <SortIcon col="allocated" />
                </button>
              </th>
              <th scope="col" style={{ width: '88px' }} className="sortable num" aria-sort={ariaSortFor('count')}>
                <button type="button" className="th-sort-btn" onClick={() => handleSort('count')}>
                  <span>Files</span> <SortIcon col="count" />
                </button>
              </th>
            </tr>
          </thead>
          <tbody>
            {sortedExtensions.map((ext) => {
              const isSelected = selectedExt === ext.ext;
              return (
                <tr
                  key={ext.ext}
                  ref={(el) => {
                    if (el) rowRefs.current.set(ext.ext, el);
                    else rowRefs.current.delete(ext.ext);
                  }}
                  className={`${onSelectExtension ? 'clickable-row' : ''} ${isSelected ? 'is-selected' : ''}`.trim()}
                  aria-selected={isSelected}
                  onClick={() => {
                    setSelectedExt(ext.ext);
                    onSelectExtension?.(ext.ext);
                  }}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    setSelectedExt(ext.ext);
                    openMenuAt(ext, e.clientX, e.clientY);
                  }}
                  title={onSelectExtension ? `View ${ext.ext} files` : undefined}
                >
                  <td>
                    <span className="tag-ext">
                      <span className="color-dot" style={{ backgroundColor: getExtensionColor(ext.ext) }} />
                      {ext.ext}
                    </span>
                  </td>
                  <td>
                    <div className="pct-bar-wrap">
                      <div className="pct-bar-track">
                        <div
                          className="pct-bar-fill"
                          style={{
                            transform: `scaleX(${Math.min(1, Math.max(0, ext.percentage / 100))})`,
                            backgroundColor: getExtensionColor(ext.ext),
                          }}
                        />
                      </div>
                      <span className="pct-val">{ext.percentage.toFixed(1)}%</span>
                    </div>
                  </td>
                  <td className="num tabular">{formatBytes(ext.size)}</td>
                  <td className="num tabular text-muted">{formatBytes(ext.allocated)}</td>
                  <td className="num tabular">{ext.count.toLocaleString()}</td>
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
