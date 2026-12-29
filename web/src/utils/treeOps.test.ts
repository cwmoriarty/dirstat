import test from 'node:test';
import assert from 'node:assert/strict';
import type { FileNode, ScanSnapshot } from '../types/index.ts';
import {
  computeExtensionsFromNode,
  findNodeByPath,
  isCloudSyncPath,
  mergeSubtreeAtPath,
  prunePathsFromSnapshot,
} from './treeOps.ts';

function makeFile(name: string, path: string, size: number, ext: string): FileNode {
  return { name, path, is_dir: false, size, allocated: size, mtime: 1700000000, ext };
}

function makeDir(name: string, path: string, children: FileNode[]): FileNode {
  const size = children.reduce((s, c) => s + c.size, 0);
  const files = children.reduce((s, c) => s + (c.is_dir ? c.files ?? 0 : 1), 0);
  const dirs = children.reduce((s, c) => s + (c.is_dir ? (c.dirs ?? 0) + 1 : 0), 0);
  return { name, path, is_dir: true, size, allocated: size, mtime: 1700000000, files, dirs, children };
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

test('prunePathsFromSnapshot subtracts freed bytes up ancestors and updates totals live', () => {
  const root = makeDir('root', '/data', [
    makeDir('videos', '/data/videos', [
      makeFile('big.mkv', '/data/videos/big.mkv', 5000, '.mkv'),
      makeFile('keep.mkv', '/data/videos/keep.mkv', 1000, '.mkv'),
    ]),
    makeDir('docs', '/data/docs', [
      makeFile('a.pdf', '/data/docs/a.pdf', 500, '.pdf'),
    ]),
  ]);

  const snap: ScanSnapshot = {
    id: 'snap-1',
    created_at: '2026-01-01T00:00:00Z',
    volume_path: '/data',
    root_path: '/data',
    total_bytes: 6500,
    total_allocated: 6500,
    total_files: 3,
    total_dirs: 2,
    duration_secs: 0.1,
    root,
    extensions: computeExtensionsFromNode(root),
  };

  const pruned = prunePathsFromSnapshot(snap, ['/data/videos/big.mkv', '/data/docs']);
  assert.ok(pruned && pruned.root);
  assert.equal(pruned.total_bytes, 1000);
  assert.equal(pruned.total_files, 1);
  assert.equal(pruned.total_dirs, 1);
  assert.equal(pruned.root.size, 1000);
  assert.equal(pruned.root.children?.length, 1);
  assert.equal(pruned.root.children?.[0].name, 'videos');
  assert.equal(pruned.root.children?.[0].size, 1000);
  assert.equal(pruned.extensions?.length, 1);
  assert.equal(pruned.extensions?.[0].ext, '.mkv');
  assert.equal(pruned.extensions?.[0].percentage, 100);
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
