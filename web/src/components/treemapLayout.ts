import type { FileNode, SizeMetric } from '../types';

export interface TreemapLeafRect {
  node: FileNode;
  drillTarget: FileNode | null;
  parentDir: FileNode | null;
  x0: number;
  y0: number;
  x1: number;
  y1: number;
  w: number;
  h: number;
  depth: number;
}

export interface TreemapBranchBox {
  node: FileNode;
  x0: number;
  y0: number;
  w: number;
  h: number;
}

export interface TreemapLayoutResult {
  leaves: TreemapLeafRect[];
  branches: TreemapBranchBox[];
}

interface LayoutNode {
  data: FileNode;
  value: number;
  depth: number;
  parentDir: FileNode | null;
  topBranch: FileNode | null;
  children: LayoutNode[] | null;
}

interface RectBox {
  x0: number;
  y0: number;
  x1: number;
  y1: number;
}

const TARGET_RATIO = 1.2;

/**
 * Zero-dependency Bruls-Huizing-van Wijk Squarified Treemap layout.
 * Produces tight, aspect-balanced rectangles inside [0..width, 0..height] with
 * visibility pruning so multi-million-file volumes lay out in a few milliseconds.
 */
export function computeSquarifiedTreemap(
  root: FileNode | null,
  width: number,
  height: number,
  minAreaPx = 4,
  sizeMetric: SizeMetric = 'logical',
): TreemapLayoutResult {
  const metricSize = (n: FileNode): number =>
    sizeMetric === 'allocated' ? (n.allocated ?? n.size) : n.size;

  const rootMetric = root ? metricSize(root) : 0;
  if (!root || !Number.isFinite(rootMetric) || rootMetric <= 0 || width <= 0 || height <= 0) {
    return { leaves: [], branches: [] };
  }

  const viewArea = width * height;
  const minArea = Math.max(1, minAreaPx);
  const bytesThreshold = (minArea * Math.max(1, rootMetric)) / viewArea;

  const buildTree = (
    node: FileNode,
    depth: number,
    parentDir: FileNode | null,
    topBranch: FileNode | null,
  ): LayoutNode | null => {
    const nodeVal = metricSize(node);
    if (!Number.isFinite(nodeVal) || nodeVal <= 0) return null;

    const nextTopBranch = depth === 1 && node.is_dir ? node : topBranch;
    const shouldExpand =
      node.is_dir &&
      node.children &&
      node.children.length > 0 &&
      (depth === 0 || nodeVal >= bytesThreshold * 2);

    if (!shouldExpand) {
      return {
        data: node,
        value: nodeVal,
        depth,
        parentDir,
        topBranch: nextTopBranch,
        children: null,
      };
    }

    const kept: LayoutNode[] = [];
    let restSize = 0;
    let restAlloc = 0;
    let restItems = 0;

    for (let i = 0; i < node.children!.length; i++) {
      const c = node.children![i];
      const cVal = metricSize(c);
      if (!Number.isFinite(cVal) || cVal <= 0) continue;
      if (cVal >= bytesThreshold) {
        const built = buildTree(c, depth + 1, depth === 0 ? null : node, nextTopBranch);
        if (built && built.value > 0) kept.push(built);
      } else {
        restSize += c.size;
        restAlloc += c.allocated ?? c.size;
        restItems += c.is_dir ? Math.max(1, c.files || 0) : c.is_aggregate ? c.files || 1 : 1;
      }
    }

    const restVal = sizeMetric === 'allocated' ? restAlloc : restSize;
    if (restVal > 0) {
      const sep = node.path.includes('\\') ? '\\' : '/';
      const prefix = node.path.endsWith(sep) ? node.path : `${node.path}${sep}`;
      const aggNode: FileNode = {
        name: `${restItems.toLocaleString()} small items`,
        path: `${prefix}\u2026`,
        is_dir: false,
        size: restSize,
        allocated: restAlloc,
        mtime: 0,
        ext: '[aggregate]',
        files: restItems,
        is_aggregate: true,
      };
      kept.push({
        data: aggNode,
        value: restVal,
        depth: depth + 1,
        parentDir: depth === 0 ? null : node,
        topBranch: nextTopBranch,
        children: null,
      });
    }

    if (kept.length === 0) {
      return {
        data: node,
        value: nodeVal,
        depth,
        parentDir,
        topBranch: nextTopBranch,
        children: null,
      };
    }

    kept.sort((a, b) => b.value - a.value);
    let sum = 0;
    for (let i = 0; i < kept.length; i++) sum += kept[i].value;

    return {
      data: node,
      value: sum,
      depth,
      parentDir,
      topBranch: nextTopBranch,
      children: kept,
    };
  };

  const tree = buildTree(root, 0, null, null);
  if (!tree || tree.value <= 0) {
    return { leaves: [], branches: [] };
  }

  const leaves: TreemapLeafRect[] = [];
  const branches: TreemapBranchBox[] = [];

  const layoutNode = (node: LayoutNode, rect: RectBox) => {
    const x0 = Math.round(rect.x0);
    const y0 = Math.round(rect.y0);
    const x1 = Math.round(rect.x1);
    const y1 = Math.round(rect.y1);
    const w = x1 - x0;
    const h = y1 - y0;
    if (w <= 0 || h <= 0) return;

    if (node.depth === 1 && node.data.is_dir && w > 6 && h > 6) {
      branches.push({ node: node.data, x0, y0, w, h });
    }

    if (!node.children || node.children.length === 0) {
      if (w * h >= minArea) {
        leaves.push({
          node: node.data,
          drillTarget: node.topBranch || (node.data.is_dir ? node.data : null),
          parentDir: node.parentDir,
          x0,
          y0,
          x1,
          y1,
          w,
          h,
          depth: node.depth,
        });
      }
      return;
    }

    // Apply 1px outer padding for root and 1px inner spacing between siblings when space permits.
    const pad = node.depth === 0 ? 1 : 0;
    const ix0 = rect.x0 + pad;
    const iy0 = rect.y0 + pad;
    const ix1 = rect.x1 - pad;
    const iy1 = rect.y1 - pad;
    if (ix1 - ix0 <= 0 || iy1 - iy0 <= 0) return;

    const childRects = squarifyChildren(node.children, node.value, ix0, iy0, ix1, iy1, TARGET_RATIO);
    for (let i = 0; i < node.children.length; i++) {
      const cr = childRects[i];
      if (!cr) continue;
      // Subtle 1px gap between sibling tiles when large enough
      const gap = cr.x1 - cr.x0 > 4 && cr.y1 - cr.y0 > 4 ? 0.5 : 0;
      layoutNode(node.children[i], {
        x0: cr.x0 + gap,
        y0: cr.y0 + gap,
        x1: cr.x1 - gap,
        y1: cr.y1 - gap,
      });
    }
  };

  layoutNode(tree, { x0: 0, y0: 0, x1: width, y1: height });
  return { leaves, branches };
}

function squarifyChildren(
  nodes: LayoutNode[],
  totalValue: number,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  ratio: number,
): RectBox[] {
  const out: RectBox[] = new Array(nodes.length);
  if (nodes.length === 0 || totalValue <= 0) return out;

  let rx0 = x0;
  let ry0 = y0;
  const rx1 = x1;
  const ry1 = y1;
  let remainingValue = totalValue;
  let i = 0;

  while (i < nodes.length && remainingValue > 0) {
    const dx = rx1 - rx0;
    const dy = ry1 - ry0;
    if (dx <= 0 || dy <= 0) break;

    const valueScale = (dx * dy) / remainingValue;
    const side = Math.min(dx, dy);
    const sideSq = side * side * ratio;

    // Seed row with next positive node
    let rowSum = nodes[i].value;
    let rowMax = rowSum;
    let rowMin = rowSum;
    let bestWorst = Math.max(
      (sideSq * rowMax) / (rowSum * rowSum * valueScale),
      (rowSum * rowSum * valueScale) / (sideSq * rowMin),
    );
    let end = i + 1;

    while (end < nodes.length) {
      const v = nodes[end].value;
      if (v <= 0) {
        end++;
        continue;
      }
      const nextSum = rowSum + v;
      const nextMin = Math.min(rowMin, v);
      const nextMax = Math.max(rowMax, v);
      const denom = nextSum * nextSum * valueScale;
      const nextWorst = Math.max((sideSq * nextMax) / denom, denom / (sideSq * nextMin));
      if (nextWorst > bestWorst) break;
      rowSum = nextSum;
      rowMin = nextMin;
      rowMax = nextMax;
      bestWorst = nextWorst;
      end++;
    }

    // Place the strip along the shorter edge (horizontal slice if dy >= dx? Wait: standard squarify fills along the shorter side)
    const frac = Math.min(1, rowSum / remainingValue);
    if (dx >= dy) {
      // Wide remaining box: carve a vertical column on the left of width dx * frac
      const colW = dx * frac;
      let cy = ry0;
      for (let k = i; k < end; k++) {
        const h = rowSum > 0 ? dy * (nodes[k].value / rowSum) : 0;
        const ny = k === end - 1 ? ry1 : cy + h;
        out[k] = { x0: rx0, y0: cy, x1: rx0 + colW, y1: ny };
        cy = ny;
      }
      rx0 += colW;
    } else {
      // Tall remaining box: carve a horizontal row along the top of height dy * frac
      const rowH = dy * frac;
      let cx = rx0;
      for (let k = i; k < end; k++) {
        const w = rowSum > 0 ? dx * (nodes[k].value / rowSum) : 0;
        const nx = k === end - 1 ? rx1 : cx + w;
        out[k] = { x0: cx, y0: ry0, x1: nx, y1: ry0 + rowH };
        cx = nx;
      }
      ry0 += rowH;
    }

    remainingValue -= rowSum;
    i = end;
  }

  return out;
}
