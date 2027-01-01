import type { FileNode, SizeMetric } from '../types';

export function nodeSizeForMetric(node: FileNode, metric: SizeMetric = 'logical'): number {
  return metric === 'allocated' ? (node.allocated ?? node.size) : node.size;
}

export interface SunburstArc {
  id: string;
  node: FileNode;
  parentPath: string;
  depth: number; // 1..maxRings
  startAngle: number; // radians, 0 at 12 o'clock, clockwise to 2*PI
  endAngle: number;
  size: number;
  fraction: number; // share of zoomed root (0..1)
  isOther?: boolean;
  otherCount?: number;
  topBranchIndex: number;
}

const TWO_PI = Math.PI * 2;

/**
 * Pure polar partition for the DaisyDisk-style radial Sunburst view.
 * Guaranteed never to emit NaN on 0-byte, empty, single-file, or deeply nested trees.
 * Tiny sibling slivers below `minAngleRad` fold into a single aggregate arc so
 * canvas rendering and hover hit-testing stay crisp at 60 FPS.
 */
export function computeSunburstArcs(
  root: FileNode | null,
  maxRings = 4,
  minAngleRad = 0.012,
  sizeMetric: SizeMetric = 'logical',
): SunburstArc[] {
  const rootSize = root ? nodeSizeForMetric(root, sizeMetric) : 0;
  if (!root || !Number.isFinite(rootSize) || rootSize <= 0 || maxRings < 1) {
    return [];
  }

  const arcs: SunburstArc[] = [];

  // Single file or empty directory with direct size -> render one clean ring-1 full arc
  if (!root.is_dir || !root.children || root.children.length === 0) {
    arcs.push({
      id: `1:${root.path}`,
      node: root,
      parentPath: root.path,
      depth: 1,
      startAngle: 0,
      endAngle: TWO_PI,
      size: rootSize,
      fraction: 1,
      topBranchIndex: 0,
    });
    return arcs;
  }

  interface Frame {
    parent: FileNode;
    depth: number;
    startAngle: number;
    endAngle: number;
    topBranchIndex: number;
  }

  const stack: Frame[] = [
    {
      parent: root,
      depth: 1,
      startAngle: 0,
      endAngle: TWO_PI,
      topBranchIndex: -1,
    },
  ];

  while (stack.length > 0) {
    const frame = stack.pop()!;
    const kids = frame.parent.children;
    if (!kids || kids.length === 0) continue;

    const span = frame.endAngle - frame.startAngle;
    if (!Number.isFinite(span) || span <= 0) continue;

    const positiveKids = kids.filter((c) => {
      const sz = nodeSizeForMetric(c, sizeMetric);
      return Number.isFinite(sz) && sz > 0;
    });
    if (positiveKids.length === 0) continue;

    let alreadySorted = true;
    for (let i = 1; i < positiveKids.length; i++) {
      if (nodeSizeForMetric(positiveKids[i], sizeMetric) > nodeSizeForMetric(positiveKids[i - 1], sizeMetric)) {
        alreadySorted = false;
        break;
      }
    }
    const sorted = alreadySorted
      ? positiveKids
      : [...positiveKids].sort((a, b) => nodeSizeForMetric(b, sizeMetric) - nodeSizeForMetric(a, sizeMetric));
    const totalChildBytes = sorted.reduce((acc, c) => acc + nodeSizeForMetric(c, sizeMetric), 0);
    if (!Number.isFinite(totalChildBytes) || totalChildBytes <= 0) continue;

    // Denominator is max(parentSize, totalChildBytes) so angles never exceed parent span
    const denom = Math.max(nodeSizeForMetric(frame.parent, sizeMetric), totalChildBytes);
    if (!Number.isFinite(denom) || denom <= 0) continue;

    let cursor = frame.startAngle;
    let otherSize = 0;
    let otherCount = 0;

    for (let i = 0; i < sorted.length; i++) {
      const child = sorted[i];
      const childSize = nodeSizeForMetric(child, sizeMetric);
      const angle = (childSize / denom) * span;
      if (!Number.isFinite(angle) || angle <= 0) continue;

      if (angle < minAngleRad) {
        otherSize += childSize;
        otherCount += 1;
        continue;
      }

      const end = Math.min(frame.endAngle, cursor + angle);
      if (end <= cursor) continue;

      const branchIdx = frame.depth === 1 ? i : frame.topBranchIndex;
      arcs.push({
        id: `${frame.depth}:${child.path}`,
        node: child,
        parentPath: frame.parent.path,
        depth: frame.depth,
        startAngle: cursor,
        endAngle: end,
        size: childSize,
        fraction: childSize / rootSize,
        topBranchIndex: branchIdx,
      });

      if (
        frame.depth < maxRings &&
        child.is_dir &&
        child.children &&
        child.children.length > 0 &&
        end - cursor >= minAngleRad * 1.25
      ) {
        stack.push({
          parent: child,
          depth: frame.depth + 1,
          startAngle: cursor,
          endAngle: end,
          topBranchIndex: branchIdx,
        });
      }

      cursor = end;
    }

    if (otherSize > 0 && otherCount > 0) {
      const otherAngle = (otherSize / denom) * span;
      const end = Math.min(frame.endAngle, cursor + otherAngle);
      if (end > cursor && end - cursor >= 0.002) {
        const synthetic: FileNode = {
          name: `${otherCount.toLocaleString()} smaller ${otherCount === 1 ? 'item' : 'items'}`,
          path: `${frame.parent.path}/*`,
          is_dir: false,
          size: otherSize,
          mtime: frame.parent.mtime,
          is_aggregate: true,
        };
        arcs.push({
          id: `${frame.depth}:${frame.parent.path}:other`,
          node: synthetic,
          parentPath: frame.parent.path,
          depth: frame.depth,
          startAngle: cursor,
          endAngle: end,
          size: otherSize,
          fraction: otherSize / rootSize,
          isOther: true,
          otherCount,
          topBranchIndex: frame.depth === 1 ? sorted.length : frame.topBranchIndex,
        });
      }
    }
  }

  return arcs;
}

/**
 * Polar hit-test from pointer offset `(dx, dy)` relative to sunburst center.
 * Angle 0 is at 12 o'clock and increases clockwise to 2*PI.
 */
export function hitTestSunburstArc(
  arcs: SunburstArc[],
  dx: number,
  dy: number,
  innerR: number,
  outerR: number,
  maxRings = 4,
): SunburstArc | null {
  if (arcs.length === 0 || maxRings < 1 || outerR <= innerR) return null;
  const r = Math.hypot(dx, dy);
  if (!Number.isFinite(r) || r < innerR || r > outerR) return null;

  const ringWidth = (outerR - innerR) / maxRings;
  if (ringWidth <= 0) return null;

  const depth = Math.min(maxRings, Math.floor((r - innerR) / ringWidth) + 1);
  // atan2(dx, -dy) puts 0 at 12 o'clock (0, -1) and advances clockwise
  let angle = Math.atan2(dx, -dy);
  if (angle < 0) angle += TWO_PI;

  for (let i = 0; i < arcs.length; i++) {
    const a = arcs[i];
    if (a.depth !== depth) continue;
    if (angle >= a.startAngle && angle <= a.endAngle) {
      return a;
    }
  }
  return null;
}
