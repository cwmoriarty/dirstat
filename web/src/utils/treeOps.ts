import type { BloatReport, CollectedItem, ExtensionStat, FileNode, ScanSnapshot } from '../types';

export function normalizePath(p: string): string {
  if (p.length > 1 && (p.endsWith('/') || p.endsWith('\\'))) {
    // Preserve Windows drive root like "C:\"
    if (/^[a-zA-Z]:[\\/]$/.test(p)) return p;
    return p.slice(0, -1);
  }
  return p;
}

function comparablePath(p: string): string {
  let s = normalizePath(p).replace(/\\/g, '/');
  if (/^[a-zA-Z]:/.test(s)) {
    s = s.toLowerCase();
  }
  return s;
}

export function isSamePath(a: string, b: string): boolean {
  return comparablePath(a) === comparablePath(b);
}

/**
 * Returns true if `child` is identical to `parent` or strictly nested under `parent`.
 */
export function isSameOrDescendantPath(child: string, parent: string): boolean {
  const c = comparablePath(child);
  const p = comparablePath(parent);
  if (c === p) return true;
  if (p === '/') return c.startsWith('/');
  const prefix = p.endsWith('/') ? p : `${p}/`;
  return c.startsWith(prefix);
}

export function isStrictDescendantPath(child: string, parent: string): boolean {
  const c = comparablePath(child);
  const p = comparablePath(parent);
  if (c === p) return false;
  if (p === '/') return c.startsWith('/');
  const prefix = p.endsWith('/') ? p : `${p}/`;
  return c.startsWith(prefix);
}

/**
 * Merges incoming items into the Collector list while preventing nested ancestor/descendant
 * double-counting:
 * - If an ancestor (or same path) is already staged, incoming descendants are ignored.
 * - If descendants are staged and an ancestor is added, the descendants are replaced by the ancestor.
 */
export function mergeCollectedItems(
  existing: CollectedItem[],
  incoming: CollectedItem[],
): CollectedItem[] {
  let next = [...existing];
  let changed = false;

  for (const item of incoming) {
    if (next.some((cur) => isSameOrDescendantPath(item.path, cur.path))) {
      continue;
    }
    next = next.filter((cur) => !isStrictDescendantPath(cur.path, item.path));
    next.push(item);
    changed = true;
  }

  return changed ? next : existing;
}

/**
 * Toggles an item in the Collector list with ancestor/descendant deduplication.
 * - If the exact path is already staged, unstage it.
 * - If an ancestor is already staged, keep the ancestor (no double-counting).
 * - Otherwise drop any staged descendants and stage this item.
 */
export function toggleCollectedItem(
  existing: CollectedItem[],
  item: CollectedItem,
): CollectedItem[] {
  if (existing.some((cur) => isSamePath(cur.path, item.path))) {
    return existing.filter((cur) => !isSamePath(cur.path, item.path));
  }
  return mergeCollectedItems(existing, [item]);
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
        if (isSameOrDescendantPath(target, c.path)) {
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

function isRecycleNode(node: FileNode): boolean {
  if (node.is_recycle) return true;
  const lower = node.name.toLowerCase();
  return lower === '#recycle' || lower === '.trash' || lower === '$recycle.bin';
}

function isSynoMetaNode(node: FileNode): boolean {
  return Boolean(node.is_syno_meta) || node.name === '@eaDir';
}

function collectRemovedSubtreeMetrics(
  rootRemoved: FileNode,
  inRecycle: boolean,
  inSynoMeta: boolean,
  extDeltas: Map<string, { size: number; allocated: number; count: number }>,
): { recycleBytes: number; synoMetaBytes: number } {
  let recycleBytes = 0;
  let synoMetaBytes = 0;

  interface StackItem {
    node: FileNode;
    countedRecycle: boolean;
    countedSyno: boolean;
  }

  const stack: StackItem[] = [
    {
      node: rootRemoved,
      countedRecycle: false,
      countedSyno: false,
    },
  ];

  while (stack.length > 0) {
    const { node, countedRecycle, countedSyno } = stack.pop()!;
    let nextCountedRecycle = countedRecycle;
    let nextCountedSyno = countedSyno;

    if (!countedRecycle && (inRecycle || isRecycleNode(node))) {
      recycleBytes += node.size;
      nextCountedRecycle = true;
    }
    if (!countedSyno && (inSynoMeta || isSynoMetaNode(node))) {
      synoMetaBytes += node.size;
      nextCountedSyno = true;
    }

    if (node.is_dir) {
      if (node.children) {
        for (let i = 0; i < node.children.length; i++) {
          stack.push({
            node: node.children[i],
            countedRecycle: nextCountedRecycle,
            countedSyno: nextCountedSyno,
          });
        }
      }
    } else if (!node.is_aggregate) {
      const ext = node.ext && node.ext.trim() ? node.ext.toLowerCase() : '[no extension]';
      const alloc = node.allocated ?? node.size;
      const cur = extDeltas.get(ext);
      if (cur) {
        cur.size += node.size;
        cur.allocated += alloc;
        cur.count += 1;
      } else {
        extDeltas.set(ext, { size: node.size, allocated: alloc, count: 1 });
      }
    }
  }

  return { recycleBytes, synoMetaBytes };
}

function pruneBloatReport(
  report: BloatReport | undefined,
  origRoot: FileNode,
  removedNodes: FileNode[],
  nextTotalBytes: number,
  nextTotalFiles: number,
): BloatReport | undefined {
  if (!report) return report;

  const nextEntries = report.entries.map((entry) => {
    if (entry.paths.length === 0) return entry;

    let logicalSub = 0;
    let allocSub = 0;
    let filesSub = 0;
    const nextPaths: string[] = [];

    for (const entryPath of entry.paths) {
      const coveringNode = removedNodes.find((rn) => isSameOrDescendantPath(entryPath, rn.path));
      if (coveringNode) {
        const origNode = findNodeByPath(origRoot, entryPath);
        if (origNode) {
          logicalSub += origNode.size;
          allocSub += origNode.allocated ?? origNode.size;
          filesSub += origNode.is_dir ? origNode.files ?? 0 : 1;
        } else if (isSamePath(coveringNode.path, entryPath)) {
          logicalSub += coveringNode.size;
          allocSub += coveringNode.allocated ?? coveringNode.size;
          filesSub += coveringNode.is_dir ? coveringNode.files ?? 0 : 1;
        }
        continue;
      }

      nextPaths.push(entryPath);
      for (const rn of removedNodes) {
        if (isStrictDescendantPath(rn.path, entryPath)) {
          logicalSub += rn.size;
          allocSub += rn.allocated ?? rn.size;
          filesSub += rn.is_dir ? rn.files ?? 0 : 1;
        }
      }
    }

    if (nextPaths.length === 0) {
      return {
        ...entry,
        logical_bytes: 0,
        allocated_bytes: 0,
        file_count: 0,
        paths: [],
      };
    }

    if (logicalSub === 0 && allocSub === 0 && filesSub === 0 && nextPaths.length === entry.paths.length) {
      return entry;
    }

    return {
      ...entry,
      logical_bytes: Math.max(0, entry.logical_bytes - logicalSub),
      allocated_bytes: Math.max(0, entry.allocated_bytes - allocSub),
      file_count: Math.max(0, entry.file_count - filesSub),
      paths: nextPaths,
    };
  });

  return {
    ...report,
    entries: nextEntries,
    stale_bytes: Math.min(report.stale_bytes, nextTotalBytes),
    stale_files: Math.min(report.stale_files, nextTotalFiles),
  };
}

/**
 * Immutably prunes removed files/folders from the active ScanSnapshot in memory,
 * updating ancestor sizes/counts, bloat report, recycle/metadata counters, and
 * extension deltas (preserving server-accurate totals on truncated trees).
 */
export function prunePathsFromSnapshot(
  snapshot: ScanSnapshot | null,
  removedPaths: string[],
): ScanSnapshot | null {
  if (!snapshot || !snapshot.root || removedPaths.length === 0) return snapshot;

  const normalizedRemoved = new Set(removedPaths.map(comparablePath));
  const removedNodes: FileNode[] = [];
  const extDeltas = new Map<string, { size: number; allocated: number; count: number }>();
  let removedRecycleBytes = 0;
  let removedSynoMetaBytes = 0;

  interface PruneDelta {
    node: FileNode | null;
    removedBytes: number;
    removedAllocated: number;
    removedFiles: number;
    removedDirs: number;
  }

  const prune = (
    node: FileNode,
    ancestorRecycle: boolean,
    ancestorSynoMeta: boolean,
  ): PruneDelta => {
    const curRecycle = ancestorRecycle || isRecycleNode(node);
    const curSynoMeta = ancestorSynoMeta || isSynoMetaNode(node);
    const norm = comparablePath(node.path);

    if (normalizedRemoved.has(norm)) {
      removedNodes.push(node);
      const metrics = collectRemovedSubtreeMetrics(node, curRecycle, curSynoMeta, extDeltas);
      removedRecycleBytes += metrics.recycleBytes;
      removedSynoMetaBytes += metrics.synoMetaBytes;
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
      const res = prune(child, curRecycle, curSynoMeta);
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

  const result = prune(snapshot.root, false, false);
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

  const nextTotalBytes = Math.max(0, snapshot.total_bytes - result.removedBytes);
  const nextTotalAllocated = Math.max(0, snapshot.total_allocated - result.removedAllocated);
  const nextTotalFiles = Math.max(0, snapshot.total_files - result.removedFiles);
  const nextTotalDirs = Math.max(0, snapshot.total_dirs - result.removedDirs);

  let nextExtensions: ExtensionStat[];
  if (snapshot.extensions !== undefined) {
    const updatedStats: ExtensionStat[] = [];
    for (let i = 0; i < snapshot.extensions.length; i++) {
      const stat = snapshot.extensions[i];
      const delta = extDeltas.get(stat.ext.toLowerCase());
      if (!delta) {
        updatedStats.push({ ...stat });
        continue;
      }
      const nextSize = Math.max(0, stat.size - delta.size);
      const nextAlloc = Math.max(0, stat.allocated - delta.allocated);
      const nextCount = Math.max(0, stat.count - delta.count);
      if (nextSize > 0 || nextCount > 0) {
        updatedStats.push({
          ...stat,
          size: nextSize,
          allocated: nextAlloc,
          count: nextCount,
          percentage: 0,
        });
      }
    }
    const totalExtBytes = Math.max(
      1,
      updatedStats.reduce((sum, s) => sum + s.size, 0),
    );
    for (let i = 0; i < updatedStats.length; i++) {
      updatedStats[i].percentage = (updatedStats[i].size / totalExtBytes) * 100;
    }
    updatedStats.sort((a, b) => b.size - a.size);
    nextExtensions = updatedStats;
  } else {
    nextExtensions = computeExtensionsFromNode(nextRoot);
  }

  return {
    ...snapshot,
    root: nextRoot,
    total_bytes: nextTotalBytes,
    total_allocated: nextTotalAllocated,
    total_files: nextTotalFiles,
    total_dirs: nextTotalDirs,
    recycle_bytes:
      snapshot.recycle_bytes !== undefined
        ? Math.max(0, snapshot.recycle_bytes - removedRecycleBytes)
        : undefined,
    syno_meta_bytes:
      snapshot.syno_meta_bytes !== undefined
        ? Math.max(0, snapshot.syno_meta_bytes - removedSynoMetaBytes)
        : undefined,
    bloat_report: pruneBloatReport(
      snapshot.bloat_report,
      snapshot.root,
      removedNodes,
      nextTotalBytes,
      nextTotalFiles,
    ),
    extensions: nextExtensions,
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
      if (isSameOrDescendantPath(target, c.path)) {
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
