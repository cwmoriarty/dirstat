import test from 'node:test';
import assert from 'node:assert/strict';
import type { FileNode } from '../types/index.ts';
import { computeSquarifiedTreemap } from './treemapLayout.ts';

function makeFile(name: string, path: string, size: number, ext = '.bin'): FileNode {
  return { name, path, is_dir: false, size, mtime: 1700000000, ext };
}

function makeDir(name: string, path: string, children: FileNode[]): FileNode {
  const size = children.reduce((acc, c) => acc + c.size, 0);
  return { name, path, is_dir: true, size, mtime: 1700000000, files: children.length, children };
}

test('empty or zero-size treemap inputs produce empty layout cleanly', () => {
  assert.deepEqual(computeSquarifiedTreemap(null, 800, 600), { leaves: [], branches: [] });
  const emptyDir = makeDir('empty', '/empty', []);
  assert.deepEqual(computeSquarifiedTreemap(emptyDir, 800, 600), { leaves: [], branches: [] });
  assert.deepEqual(computeSquarifiedTreemap(makeFile('a', '/a', 100), 0, 600), {
    leaves: [],
    branches: [],
  });
});

test('single file fills the canvas within bounds', () => {
  const root = makeFile('disk.img', '/disk.img', 500_000_000, '.img');
  const { leaves, branches } = computeSquarifiedTreemap(root, 640, 480, 4);
  assert.equal(branches.length, 0);
  assert.equal(leaves.length, 1);
  assert.equal(leaves[0].node.name, 'disk.img');
  assert.ok(leaves[0].x0 >= 0 && leaves[0].x1 <= 640);
  assert.ok(leaves[0].y0 >= 0 && leaves[0].y1 <= 480);
  assert.ok(leaves[0].w >= 638 && leaves[0].h >= 478);
});

test('nested directories emit branch boxes, drill targets, and non-overlapping tiles inside bounds', () => {
  const root = makeDir('root', '/root', [
    makeDir('movies', '/root/movies', [
      makeFile('a.mkv', '/root/movies/a.mkv', 600, '.mkv'),
      makeFile('b.mkv', '/root/movies/b.mkv', 400, '.mkv'),
    ]),
    makeDir('photos', '/root/photos', [
      makeFile('p1.jpg', '/root/photos/p1.jpg', 300, '.jpg'),
      makeFile('p2.jpg', '/root/photos/p2.jpg', 200, '.jpg'),
    ]),
    makeFile('archive.zip', '/root/archive.zip', 500, '.zip'),
  ]);

  const W = 1000;
  const H = 600;
  const { leaves, branches } = computeSquarifiedTreemap(root, W, H, 4);

  assert.equal(branches.length, 2);
  assert.equal(leaves.length, 5);

  for (const r of leaves) {
    assert.ok(r.x0 >= 0 && r.x1 <= W, `x out of bounds: ${r.x0}..${r.x1}`);
    assert.ok(r.y0 >= 0 && r.y1 <= H, `y out of bounds: ${r.y0}..${r.y1}`);
    assert.ok(r.w > 0 && r.h > 0);
  }

  // Verify no pair of leaf tiles overlaps in interior pixels
  for (let i = 0; i < leaves.length; i++) {
    for (let j = i + 1; j < leaves.length; j++) {
      const a = leaves[i];
      const b = leaves[j];
      const overlapX = Math.min(a.x1, b.x1) - Math.max(a.x0, b.x0);
      const overlapY = Math.min(a.y1, b.y1) - Math.max(a.y0, b.y0);
      assert.ok(
        overlapX <= 0 || overlapY <= 0,
        `tiles ${a.node.name} and ${b.node.name} overlapped by ${overlapX}x${overlapY}`,
      );
    }
  }

  const aLeaf = leaves.find((l) => l.node.name === 'a.mkv');
  assert.ok(aLeaf);
  assert.equal(aLeaf.drillTarget?.name, 'movies');
  assert.equal(aLeaf.parentDir?.name, 'movies');
});

test('sub-pixel tiny files collapse into a single small items aggregate tile', () => {
  const tinies = Array.from({ length: 200 }, (_, i) =>
    makeFile(`t${i}.txt`, `/root/t${i}.txt`, 5, '.txt'),
  );
  const root = makeDir('root', '/root', [
    makeFile('huge.iso', '/root/huge.iso', 1_000_000_000, '.iso'),
    makeFile('medium.iso', '/root/medium.iso', 200_000_000, '.iso'),
    ...tinies,
  ]);

  const { leaves } = computeSquarifiedTreemap(root, 800, 600, 4);
  assert.ok(leaves.length <= 3, `expected <= 3 tiles after visibility pruning, got ${leaves.length}`);
  assert.ok(leaves.some((l) => l.node.name === 'huge.iso'));
});
