import test from 'node:test';
import assert from 'node:assert/strict';
import type { CollectedItem, FileNode, ScanSnapshot } from '../types/index.ts';
import {
  computeExtensionsFromNode,
  findNodeByPath,
  isCloudSyncPath,
  mergeCollectedItems,
  mergeSubtreeAtPath,
  prunePathsFromSnapshot,
  toggleCollectedItem,
} from './treeOps.ts';

function makeFile(name: string, path: string, size: number, ext: string): FileNode {
  return { name, path, is_dir: false, size, allocated: size, mtime: 1700000000, ext };
}

function makeDir(name: string, path: string, children: FileNode[], extra: Partial<FileNode> = {}): FileNode {
  const size = children.reduce((s, c) => s + c.size, 0);
  const files = children.reduce((s, c) => s + (c.is_dir ? c.files ?? 0 : 1), 0);
  const dirs = children.reduce((s, c) => s + (c.is_dir ? (c.dirs ?? 0) + 1 : 0), 0);
  return {
    name,
    path,
    is_dir: true,
    size,
    allocated: size,
    mtime: 1700000000,
    files,
    dirs,
    children,
    ...extra,
  };
}

test('isCloudSyncPath detects OneDrive, iCloud Drive, CloudStorage, Dropbox, and Google Drive', () => {
  assert.equal(isCloudSyncPath('/Users/alice/Library/Mobile Documents/com~apple~CloudDocs/doc.pdf'), true);
  assert.equal(isCloudSyncPath('/Users/alice/Library/CloudStorage/OneDrive-Personal/tax.xlsx'), true);
  assert.equal(isCloudSyncPath('C:\\Users\\alice\\OneDrive - Acme\\deck.pptx'), true);
  assert.equal(isCloudSyncPath('/home/alice/Dropbox/photos/img.jpg'), true);
  assert.equal(isCloudSyncPath('/Users/alice/Google Drive/sheet.csv'), true);
  assert.equal(isCloudSyncPath('/Users/alice/Downloads/installer.dmg'), false);
  assert.equal(isCloudSyncPath('/volume1/media/movie.mkv'), false);
});

test('prunePathsFromSnapshot subtracts freed bytes, bloat_report, recycle_bytes, and syno_meta_bytes live', () => {
  const root = makeDir('root', '/data', [
    makeDir('videos', '/data/videos', [
      makeFile('big.mkv', '/data/videos/big.mkv', 5000, '.mkv'),
      makeFile('keep.mkv', '/data/videos/keep.mkv', 1000, '.mkv'),
    ]),
    makeDir('#recycle', '/data/#recycle', [
      makeFile('old.zip', '/data/#recycle/old.zip', 700, '.zip'),
    ], { is_recycle: true }),
    makeDir('@eaDir', '/data/@eaDir', [
      makeFile('thumb.jpg', '/data/@eaDir/thumb.jpg', 300, '.jpg'),
    ], { is_syno_meta: true }),
    makeDir('docs', '/data/docs', [
      makeFile('a.pdf', '/data/docs/a.pdf', 500, '.pdf'),
    ]),
  ]);

  const snap: ScanSnapshot = {
    id: 'snap-1',
    created_at: '2026-01-01T00:00:00Z',
    volume_path: '/data',
    root_path: '/data',
    total_bytes: 7500,
    total_allocated: 7500,
    total_files: 5,
    total_dirs: 4,
    duration_secs: 0.1,
    recycle_bytes: 700,
    syno_meta_bytes: 300,
    bloat_report: {
      entries: [
        {
          category: 'recycle_bin',
          logical_bytes: 700,
          allocated_bytes: 700,
          file_count: 1,
          paths: ['/data/#recycle'],
        },
        {
          category: 'syno_metadata',
          logical_bytes: 300,
          allocated_bytes: 300,
          file_count: 1,
          paths: ['/data/@eaDir'],
        },
      ],
      stale_bytes: 4000,
      stale_files: 3,
      stale_access_days: 365,
    },
    root,
    extensions: computeExtensionsFromNode(root),
  };

  const pruned = prunePathsFromSnapshot(snap, [
    '/data/videos/big.mkv',
    '/data/docs',
    '/data/#recycle',
    '/data/@eaDir/thumb.jpg',
  ]);
  assert.ok(pruned && pruned.root);
  assert.equal(pruned.total_bytes, 1000);
  assert.equal(pruned.total_files, 1);
  assert.equal(pruned.recycle_bytes, 0);
  assert.equal(pruned.syno_meta_bytes, 0);
  assert.equal(pruned.bloat_report?.entries[0].logical_bytes, 0);
  assert.deepEqual(pruned.bloat_report?.entries[0].paths, []);
  assert.equal(pruned.bloat_report?.entries[1].logical_bytes, 0);
  assert.equal(pruned.bloat_report?.entries[1].file_count, 0);
  assert.deepEqual(pruned.bloat_report?.entries[1].paths, ['/data/@eaDir']);
  assert.equal(pruned.bloat_report?.stale_bytes, 1000);
  assert.equal(pruned.bloat_report?.stale_files, 1);
  assert.equal(pruned.extensions?.length, 1);
  assert.equal(pruned.extensions?.[0].ext, '.mkv');
  assert.equal(pruned.extensions?.[0].size, 1000);
  assert.equal(pruned.extensions?.[0].percentage, 100);
});

test('prunePathsFromSnapshot preserves server-accurate extensions on truncated trees using delta subtraction', () => {
  // Deep truncated folder is NOT loaded in client memory, but server extensions include its 8000 bytes of .mp4
  const deepTruncated: FileNode = {
    name: 'deep',
    path: '/data/deep',
    is_dir: true,
    size: 8000,
    allocated: 8000,
    mtime: 1700000000,
    files: 4,
    dirs: 1,
    truncated: true,
  };
  const root = makeDir('root', '/data', [
    deepTruncated,
    makeFile('drop.mkv', '/data/drop.mkv', 2000, '.mkv'),
  ]);

  const snap: ScanSnapshot = {
    id: 'snap-trunc',
    created_at: '2026-01-01T00:00:00Z',
    volume_path: '/data',
    root_path: '/data',
    total_bytes: 10000,
    total_allocated: 10000,
    total_files: 5,
    total_dirs: 2,
    duration_secs: 0.2,
    root,
    extensions: [
      { ext: '.mp4', size: 8000, allocated: 8000, count: 4, percentage: 80 },
      { ext: '.mkv', size: 2000, allocated: 2000, count: 1, percentage: 20 },
    ],
  };

  const pruned = prunePathsFromSnapshot(snap, ['/data/drop.mkv']);
  assert.ok(pruned);
  assert.equal(pruned.total_bytes, 8000);
  assert.equal(pruned.extensions?.length, 1);
  assert.equal(pruned.extensions?.[0].ext, '.mp4');
  assert.equal(pruned.extensions?.[0].size, 8000);
  assert.equal(pruned.extensions?.[0].count, 4);
  assert.equal(pruned.extensions?.[0].percentage, 100);
});

test('prunePathsFromSnapshot falls back to tree walk when snapshot.extensions is absent', () => {
  const root = makeDir('root', '/data', [
    makeFile('keep.png', '/data/keep.png', 1500, '.png'),
    makeFile('drop.jpg', '/data/drop.jpg', 500, '.jpg'),
  ]);
  const snap: ScanSnapshot = {
    id: 'snap-no-ext',
    created_at: '2026-01-01T00:00:00Z',
    volume_path: '/data',
    root_path: '/data',
    total_bytes: 2000,
    total_allocated: 2000,
    total_files: 2,
    total_dirs: 0,
    duration_secs: 0.1,
    root,
  };

  const pruned = prunePathsFromSnapshot(snap, ['/data/drop.jpg']);
  assert.ok(pruned);
  assert.equal(pruned.extensions?.length, 1);
  assert.equal(pruned.extensions?.[0].ext, '.png');
  assert.equal(pruned.extensions?.[0].size, 1500);
  assert.equal(pruned.extensions?.[0].percentage, 100);
});

test('Collector deduplicates nested ancestor/descendant items without double-counting', () => {
  const itemA: CollectedItem = { path: '/a', name: 'a', size: 1000, is_dir: true };
  const itemAB: CollectedItem = { path: '/a/b', name: 'b', size: 400, is_dir: false };
  const itemOther: CollectedItem = { path: '/ab', name: 'ab', size: 300, is_dir: true };

  // Staging /a/b when /a is already staged keeps only /a
  let list = mergeCollectedItems([itemA], [itemAB]);
  assert.deepEqual(list.map((i) => i.path), ['/a']);

  // Staging /ab alongside /a keeps both (prefix boundary check)
  list = mergeCollectedItems(list, [itemOther]);
  assert.deepEqual(list.map((i) => i.path), ['/a', '/ab']);

  // Staging /a when /a/b is already staged replaces /a/b with /a
  const replaced = toggleCollectedItem([itemAB, itemOther], itemA);
  assert.deepEqual(replaced.map((i) => i.path), ['/ab', '/a']);

  // Toggling /a again removes it
  const removed = toggleCollectedItem(replaced, itemA);
  assert.deepEqual(removed.map((i) => i.path), ['/ab']);
});

test('computeExtensionsFromNode scopes accurately to a subfolder', () => {
  const videos = makeDir('videos', '/data/videos', [
    makeFile('clip.mp4', '/data/videos/clip.mp4', 800, '.mp4'),
    makeFile('thumb.jpg', '/data/videos/thumb.jpg', 200, '.jpg'),
  ]);
  const exts = computeExtensionsFromNode(videos);
  assert.equal(exts.length, 2);
  assert.equal(exts[0].ext, '.mp4');
  assert.equal(exts[0].percentage, 80);
  assert.equal(exts[1].ext, '.jpg');
  assert.equal(exts[1].percentage, 20);
});

test('mergeSubtreeAtPath hydrates truncated deep folder and preserves siblings', () => {
  const deepStub: FileNode = {
    name: 'deep',
    path: '/data/a/deep',
    is_dir: true,
    size: 4096,
    mtime: 1700000000,
    files: 2,
    truncated: true,
  };
  const root = makeDir('root', '/data', [
    makeDir('a', '/data/a', [deepStub]),
    makeFile('keep.txt', '/data/keep.txt', 100, '.txt'),
  ]);

  const hydratedSubtree = makeDir('deep', '/data/a/deep', [
    makeFile('inner1.bin', '/data/a/deep/inner1.bin', 2048, '.bin'),
    makeFile('inner2.bin', '/data/a/deep/inner2.bin', 2048, '.bin'),
  ]);

  const merged = mergeSubtreeAtPath(root, '/data/a/deep', hydratedSubtree);
  assert.ok(merged);
  const found = findNodeByPath(merged, '/data/a/deep');
  assert.ok(found);
  assert.equal(found.truncated, false);
  assert.equal(found.children?.length, 2);
  assert.equal(findNodeByPath(merged, '/data/keep.txt')?.size, 100);
});
