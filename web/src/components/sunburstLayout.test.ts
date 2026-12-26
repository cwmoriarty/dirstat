import test from 'node:test';
import assert from 'node:assert/strict';
import type { FileNode } from '../types/index.ts';
import { computeSunburstArcs, hitTestSunburstArc } from './sunburstLayout.ts';

function makeFile(name: string, path: string, size: number, ext = '.bin'): FileNode {
  return { name, path, is_dir: false, size, mtime: 1700000000, ext };
}

function makeDir(name: string, path: string, children: FileNode[]): FileNode {
  const size = children.reduce((acc, c) => acc + c.size, 0);
  return { name, path, is_dir: true, size, mtime: 1700000000, children };
}

test('0-byte root and empty tree produce empty arcs with no NaN', () => {
  const emptyRoot: FileNode = { name: 'empty', path: '/empty', is_dir: true, size: 0, mtime: 0, children: [] };
  assert.deepEqual(computeSunburstArcs(emptyRoot), []);

  const zeroFiles = makeDir('zeros', '/zeros', [
    makeFile('a.txt', '/zeros/a.txt', 0, '.txt'),
    makeFile('b.txt', '/zeros/b.txt', 0, '.txt'),
  ]);
  assert.deepEqual(computeSunburstArcs(zeroFiles), []);
});

test('single file root renders one clean full-circle arc without NaN', () => {
  const single = makeFile('movie.mkv', '/movie.mkv', 4_000_000, '.mkv');
  const arcs = computeSunburstArcs(single, 4);
  assert.equal(arcs.length, 1);
  assert.equal(arcs[0].depth, 1);
  assert.equal(arcs[0].startAngle, 0);
  assert.ok(Math.abs(arcs[0].endAngle - Math.PI * 2) < 1e-9);
  assert.equal(Number.isFinite(arcs[0].fraction), true);
  assert.equal(arcs[0].fraction, 1);
});

test('10-level deep tree caps rings at maxRings and stays finite', () => {
  let node: FileNode = makeFile('leaf.mp4', '/l0/l1/l2/l3/l4/l5/l6/l7/l8/l9/leaf.mp4', 1024, '.mp4');
  for (let i = 9; i >= 0; i--) {
    node = makeDir(`l${i}`, `/l${i}`, [node]);
  }
  const arcs = computeSunburstArcs(node, 4);
  assert.equal(arcs.length, 4);
  for (const arc of arcs) {
    assert.ok(arc.depth >= 1 && arc.depth <= 4);
    assert.ok(Number.isFinite(arc.startAngle) && Number.isFinite(arc.endAngle));
    assert.ok(arc.endAngle > arc.startAngle);
  }
});

test('tiny slivers fold into an aggregate arc instead of emitting hundreds of invisible arcs', () => {
  const tinyChildren = Array.from({ length: 60 }, (_, idx) =>
    makeFile(`tiny_${idx}.txt`, `/root/tiny_${idx}.txt`, 10, '.txt'),
  );
  const root = makeDir('root', '/root', [
    makeFile('huge.iso', '/root/huge.iso', 10_000_000_000, '.iso'),
    ...tinyChildren,
  ]);

  const arcs = computeSunburstArcs(root, 4, 0.02);
  assert.ok(arcs.length <= 2, `expected <= 2 arcs after sliver folding, got ${arcs.length}`);
  assert.equal(arcs[0].node.name, 'huge.iso');
  if (arcs.length === 2) {
    assert.equal(arcs[1].isOther, true);
    assert.equal(arcs[1].size, 600);
  }
});

test('polar hit-test resolves ring depth, angle, and ignores center hub and outside radius', () => {
  const root = makeDir('root', '/root', [
    makeDir('alpha', '/root/alpha', [
      makeFile('a1.mp4', '/root/alpha/a1.mp4', 250, '.mp4'),
      makeFile('a2.mp4', '/root/alpha/a2.mp4', 250, '.mp4'),
    ]),
    makeFile('beta.zip', '/root/beta.zip', 500, '.zip'),
  ]);
  const arcs = computeSunburstArcs(root, 3);
  const innerR = 60;
  const outerR = 240; // 3 rings -> 60px per ring: [60..120], [120..180], [180..240]

  // Center hub -> null
  assert.equal(hitTestSunburstArc(arcs, 10, 10, innerR, outerR, 3), null);
  // Outside outerR -> null
  assert.equal(hitTestSunburstArc(arcs, 250, 0, innerR, outerR, 3), null);

  // Angle 0 is at 12 o'clock (dx = 0, dy = -r); alpha spans [0, pi] (right half: dx > 0)
  const hitAlpha = hitTestSunburstArc(arcs, 90, 0, innerR, outerR, 3);
  assert.ok(hitAlpha, 'expected hit in right half of ring 1');
  assert.equal(hitAlpha.node.name, 'alpha');

  // Left half (dx < 0) in ring 1 -> beta.zip (spans [pi, 2pi])
  const hitBeta = hitTestSunburstArc(arcs, -90, 0, innerR, outerR, 3);
  assert.ok(hitBeta, 'expected hit in left half of ring 1');
  assert.equal(hitBeta.node.name, 'beta.zip');

  // Ring 2 in upper-right quadrant (angle = pi/4 -> dx = +106, dy = -106 -> r = 150) -> a1.mp4
  const hitA1 = hitTestSunburstArc(arcs, 106, -106, innerR, outerR, 3);
  assert.ok(hitA1, 'expected hit in ring 2 upper-right quadrant');
  assert.equal(hitA1.node.name, 'a1.mp4');
});
