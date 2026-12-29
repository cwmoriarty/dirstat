import type { ExtensionStat, FileNode, ScanSnapshot } from '../types';

function normalizePath(p: string): string {
  if (p.length > 1 && (p.endsWith('/') || p.endsWith('\\'))) {
    return p.slice(0, -1);
  }
  return p;
}

/**
 * Checks whether a path resides inside a cloud-synced folder where deleting files
 * propagates deletions to cloud storage and other synced devices.
 */
export function isCloudSyncPath(rawPath: string): boolean {
  const lower = rawPath.replace(/\\/g, '/').toLowerCase();
  const segments = lower.split('/').filter(Boolean);
  for (let i = 0; i < segments.length; i++) {
    const seg = segments[i];
    if (
      seg === 'onedrive' ||
      seg.startsWith('onedrive - ') ||
      seg.startsWith('onedrive-') ||
      seg === 'dropbox' ||
      seg === 'google drive' ||
      seg === 'googledrive' ||
      seg === 'cloudstorage' ||
      seg === 'icloud drive' ||
      seg === 'pcloud drive' ||
      seg === 'box sync'
    ) {
      return true;
    }
    if (seg === 'library' && segments[i + 1] === 'mobile documents') {
      return true;
    }
  }
  return false;
}

export function findNodeByPath(
  root: FileNode | null | undefined,
  targetPath: string | null | undefined,
): FileNode | null {
  if (!root || !targetPath) return null;
  const target = normalizePath(targetPath);
  const walk = (node: FileNode): FileNode | null => {
    const cur = normalizePath(node.path);
    if (cur === target) return node;
    if (node.children) {
      for (let i = 0; i < node.children.length; i++) {
        const c = node.children[i];
        const cp = normalizePath(c.path);
        if (
          target === cp ||
          target.startsWith(`${cp}/`) ||
          target.startsWith(`${cp}\\`)
        ) {
          const hit = walk(c);
          if (hit) return hit;
        }
      }
    }
    return null;
  };
  return walk(root);
}

/**
 * Computes sorted ExtensionStat[] scoped to any folder (or the entire scan root).
 * Enables instant folder-scoped File Types analysis without a backend round-trip.
 */
export function computeExtensionsFromNode(node: FileNode | null | undefined): ExtensionStat[] {
  if (!node) return [];
  const stats = new Map<string, { size: number; allocated: number; count: number }>();
  let totalBytes = 0;

  const stack: FileNode[] = [node];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (cur.is_dir) {
      if (cur.children) {
        for (let i = 0; i < cur.children.length; i++) {
          stack.push(cur.children[i]);
        }
      }
    } else if (!cur.is_aggregate) {
      const ext = cur.ext && cur.ext.trim() ? cur.ext.toLowerCase() : '[no extension]';
      const entry = stats.get(ext);
      const alloc = cur.allocated ?? cur.size;
      totalBytes += cur.size;
      if (entry) {
        entry.size += cur.size;
        entry.allocated += alloc;
        entry.count += 1;
      } else {
        stats.set(ext, { size: cur.size, allocated: alloc, count: 1 });
      }
    }
  }

  const denom = Math.max(1, totalBytes);
  return Array.from(stats.entries())
    .map(([ext, s]) => ({
      ext,
      size: s.size,
      allocated: s.allocated,
      count: s.count,
      percentage: (s.size / denom) * 100,
    }))
    .sort((a, b) => b.size - a.size);
}

/**
 * Immutably prunes removed files/folders from the active ScanSnapshot in memory,
 * updating ancestor sizes/counts and refreshing extensions immediately after cleanup.
 */
export function prunePathsFromSnapshot(
  snapshot: ScanSnapshot | null,
  removedPaths: string[],
): ScanSnapshot | null {
  if (!snapshot || !snapshot.root || removedPaths.length === 0) return snapshot;

  const normalizedRemoved = new Set(removedPaths.map(normalizePath));

  interface PruneDelta {
    node: FileNode | null;
    removedBytes: number;
    removedAllocated: number;
    removedFiles: number;
    removedDirs: number;
  }

  const prune = (node: FileNode): PruneDelta => {
    const norm = normalizePath(node.path);
    if (normalizedRemoved.has(norm)) {
      return {
        node: null,
        removedBytes: node.size,
        removedAllocated: node.allocated ?? node.size,
        removedFiles: node.is_dir ? node.files ?? 0 : 1,
        removedDirs: node.is_dir ? (node.dirs ?? 0) + 1 : 0,
      };
    }

    if (!node.is_dir || !node.children || node.children.length === 0) {
      return {
        node,
        removedBytes: 0,
        removedAllocated: 0,
        removedFiles: 0,
        removedDirs: 0,
      };
    }

    let changed = false;
    let totalRemovedBytes = 0;
    let totalRemovedAlloc = 0;
    let totalRemovedFiles = 0;
    let totalRemovedDirs = 0;
    const nextChildren: FileNode[] = [];

    for (let i = 0; i < node.children.length; i++) {
      const child = node.children[i];
      const res = prune(child);
      if (res.node !== child) changed = true;
      if (res.node !== null) nextChildren.push(res.node);
      totalRemovedBytes += res.removedBytes;
      totalRemovedAlloc += res.removedAllocated;
      totalRemovedFiles += res.removedFiles;
      totalRemovedDirs += res.removedDirs;
    }

    if (!changed) {
      return {
        node,
        removedBytes: 0,
        removedAllocated: 0,
        removedFiles: 0,
        removedDirs: 0,
      };
    }

    nextChildren.sort((a, b) => b.size - a.size);
    const updated: FileNode = {
      ...node,
      size: Math.max(0, node.size - totalRemovedBytes),
      allocated: Math.max(0, (node.allocated ?? node.size) - totalRemovedAlloc),
      files: Math.max(0, (node.files ?? 0) - totalRemovedFiles),
      dirs: Math.max(0, (node.dirs ?? 0) - totalRemovedDirs),
      children: nextChildren,
    };

    return {
      node: updated,
      removedBytes: totalRemovedBytes,
      removedAllocated: totalRemovedAlloc,
      removedFiles: totalRemovedFiles,
      removedDirs: totalRemovedDirs,
    };
  };

  const result = prune(snapshot.root);
  if (result.node === snapshot.root) return snapshot;

  const nextRoot: FileNode =
    result.node ?? {
      ...snapshot.root,
      size: 0,
      allocated: 0,
      files: 0,
      dirs: 0,
      children: [],
    };

  return {
    ...snapshot,
    root: nextRoot,
    total_bytes: Math.max(0, snapshot.total_bytes - result.removedBytes),
    total_allocated: Math.max(0, snapshot.total_allocated - result.removedAllocated),
    total_files: Math.max(0, snapshot.total_files - result.removedFiles),
    total_dirs: Math.max(0, snapshot.total_dirs - result.removedDirs),
    extensions: computeExtensionsFromNode(nextRoot),
  };
}

/**
 * Immutably merges a lazily hydrated subtree (fetched from GET /api/tree?path=...)
 * into the active root tree, clearing its `truncated` flag.
 */
export function mergeSubtreeAtPath(
  root: FileNode | null,
  targetPath: string,
  subtree: FileNode,
): FileNode | null {
  if (!root) return null;
  const target = normalizePath(targetPath);

  const replace = (node: FileNode): FileNode => {
    const norm = normalizePath(node.path);
    if (norm === target) {
      return {
        ...subtree,
        path: node.path,
        truncated: false,
      };
    }
    if (!node.is_dir || !node.children) return node;
    let changed = false;
    const nextChildren = node.children.map((c) => {
      const cp = normalizePath(c.path);
      if (target === cp || target.startsWith(`${cp}/`) || target.startsWith(`${cp}\\`)) {
        const updated = replace(c);
        if (updated !== c) changed = true;
        return updated;
      }
      return c;
    });
    return changed ? { ...node, children: nextChildren } : node;
  };

  return replace(root);
}
