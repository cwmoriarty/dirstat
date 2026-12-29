import type { FileNode, ProductProfile, ScanSnapshot, VolumeInfo } from '../types';
import { formatBytes, getExtensionColor } from '../api/client';
import { computeSunburstArcs } from '../components/sunburstLayout';

const BRANCH_COLORS = [
  '#2d6a4f',
  '#2b9eb3',
  '#d9a441',
  '#d46b48',
  '#8f7ae6',
  '#40916c',
  '#d94885',
  '#5a7d9a',
  '#52b788',
  '#a68a64',
];

function escHtml(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function polarToCartesian(cx: number, cy: number, r: number, angleRad: number): [number, number] {
  const a = angleRad - Math.PI / 2;
  return [cx + r * Math.cos(a), cy + r * Math.sin(a)];
}

function annularSectorPath(
  cx: number,
  cy: number,
  r0: number,
  r1: number,
  startAngle: number,
  endAngle: number,
): string {
  const clampedEnd = Math.min(endAngle, startAngle + Math.PI * 1.999);
  const largeArc = clampedEnd - startAngle > Math.PI ? 1 : 0;
  const [x0, y0] = polarToCartesian(cx, cy, r1, startAngle);
  const [x1, y1] = polarToCartesian(cx, cy, r1, clampedEnd);
  const [x2, y2] = polarToCartesian(cx, cy, r0, clampedEnd);
  const [x3, y3] = polarToCartesian(cx, cy, r0, startAngle);
  return [
    `M ${x0.toFixed(2)} ${y0.toFixed(2)}`,
    `A ${r1.toFixed(2)} ${r1.toFixed(2)} 0 ${largeArc} 1 ${x1.toFixed(2)} ${y1.toFixed(2)}`,
    `L ${x2.toFixed(2)} ${y2.toFixed(2)}`,
    `A ${r0.toFixed(2)} ${r0.toFixed(2)} 0 ${largeArc} 0 ${x3.toFixed(2)} ${y3.toFixed(2)}`,
    'Z',
  ].join(' ');
}

function buildSunburstSvg(root: FileNode | undefined): string {
  if (!root || root.size <= 0) return '';
  const arcs = computeSunburstArcs(root, 3, 0.025);
  const cx = 140;
  const cy = 140;
  const innerR = 44;
  const ringW = 29;

  const paths = arcs
    .map((arc) => {
      const r0 = innerR + (arc.depth - 1) * ringW + 1;
      const r1 = innerR + arc.depth * ringW - 1;
      const fill = arc.isOther
        ? '#cbd5e1'
        : !arc.node.is_dir && arc.node.ext
          ? getExtensionColor(arc.node.ext)
          : BRANCH_COLORS[Math.max(0, arc.topBranchIndex) % BRANCH_COLORS.length];
      const opacity = arc.depth === 1 ? '0.96' : arc.depth === 2 ? '0.78' : '0.62';
      const d = annularSectorPath(cx, cy, r0, r1, arc.startAngle, arc.endAngle);
      return `<path d="${d}" fill="${fill}" fill-opacity="${opacity}" stroke="#ffffff" stroke-width="1"><title>${escHtml(arc.node.name)} — ${escHtml(formatBytes(arc.size))} (${(arc.fraction * 100).toFixed(1)}%)</title></path>`;
    })
    .join('\n');

  const label = root.name.length > 14 ? `${root.name.slice(0, 12)}…` : root.name || '/';
  return `<svg viewBox="0 0 280 280" width="260" height="260" role="img" aria-label="Storage sunburst diagram">
    ${paths}
    <circle cx="${cx}" cy="${cy}" r="${innerR - 2}" fill="#ffffff" stroke="#d0d7de" stroke-width="1.5"/>
    <text x="${cx}" y="${cy - 4}" text-anchor="middle" font-family="ui-monospace,Menlo,monospace" font-size="13" font-weight="600" fill="#14191f">${escHtml(formatBytes(root.size))}</text>
    <text x="${cx}" y="${cy + 13}" text-anchor="middle" font-family="-apple-system,sans-serif" font-size="10.5" fill="#57606a">${escHtml(label)}</text>
  </svg>`;
}

function collectTopItems(root: FileNode | undefined): { topDirs: FileNode[]; topFiles: FileNode[] } {
  if (!root) return { topDirs: [], topFiles: [] };
  const dirs: FileNode[] = [];
  const files: FileNode[] = [];
  const stack: FileNode[] = [...(root.children || [])];
  while (stack.length > 0) {
    const n = stack.pop()!;
    if (n.is_aggregate) continue;
    if (n.is_dir) {
      dirs.push(n);
      if (n.children) {
        for (let i = 0; i < n.children.length; i++) stack.push(n.children[i]);
      }
    } else {
      files.push(n);
    }
  }
  dirs.sort((a, b) => b.size - a.size);
  files.sort((a, b) => b.size - a.size);
  return { topDirs: dirs.slice(0, 15), topFiles: files.slice(0, 15) };
}

/**
 * Generates and downloads a standalone, zero-dependency, print-ready Storage Audit Report (.html).
 * Opens cleanly in any browser and prints directly to PDF.
 */
export function downloadAuditReport(
  snapshot: ScanSnapshot,
  product: ProductProfile,
  volume?: VolumeInfo,
): void {
  const { topDirs, topFiles } = collectTopItems(snapshot.root);
  const totalBytes = Math.max(1, snapshot.total_bytes);
  const sunburstSvg = buildSunburstSvg(snapshot.root);
  const exts = (snapshot.extensions || []).slice(0, 10);
  const bloat = snapshot.bloat_report;

  const dirRows = topDirs
    .map((d) => {
      const pct = ((d.size / totalBytes) * 100).toFixed(1);
      return `<tr>
        <td class="mono path-cell">${escHtml(d.path)}</td>
        <td class="num">${escHtml(formatBytes(d.size))}</td>
        <td class="num">${escHtml(formatBytes(d.allocated ?? d.size))}</td>
        <td class="num">${pct}%</td>
      </tr>`;
    })
    .join('');

  const fileRows = topFiles
    .map((f) => {
      const pct = ((f.size / totalBytes) * 100).toFixed(1);
      return `<tr>
        <td class="mono path-cell">${escHtml(f.path)}</td>
        <td class="mono">${escHtml(f.ext || '—')}</td>
        <td class="num">${escHtml(formatBytes(f.size))}</td>
        <td class="num">${pct}%</td>
      </tr>`;
    })
    .join('');

  const extRows = exts
    .map(
      (e) => `<tr>
        <td class="mono"><span class="dot" style="background:${getExtensionColor(e.ext)}"></span>${escHtml(e.ext)}</td>
        <td class="num">${e.count.toLocaleString()}</td>
        <td class="num">${escHtml(formatBytes(e.size))}</td>
        <td class="num">${e.percentage.toFixed(1)}%</td>
      </tr>`,
    )
    .join('');

  const radarRows = (product.bloat_categories || [])
    .map((spec) => {
      const entry = bloat?.entries.find((e) => e.category === spec.category);
      const logical = entry?.logical_bytes ?? 0;
      const alloc = entry?.allocated_bytes ?? logical;
      return `<tr>
        <td class="mono">${escHtml(spec.label)}</td>
        <td class="num">${escHtml(formatBytes(logical))}</td>
        <td class="num">${escHtml(formatBytes(alloc))}</td>
        <td class="num">${(entry?.file_count ?? 0).toLocaleString()}</td>
      </tr>`;
    })
    .join('');

  const html = `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>${escHtml(product.name)} Storage Audit — ${escHtml(snapshot.root_path)}</title>
<style>
  :root { --accent:#2d6a4f; --border:#d4d8dd; --muted:#57606a; --bg:#f7f8fa; --card:#ffffff; --ink:#14191f; }
  * { box-sizing:border-box; }
  body { margin:0; padding:32px; background:var(--bg); color:var(--ink); font:13px/1.5 -apple-system,BlinkMacSystemFont,"Inter","Segoe UI",sans-serif; }
  .sheet { max-width:960px; margin:0 auto; background:var(--card); border:1px solid var(--border); border-radius:6px; padding:28px 32px; }
  .head { display:flex; justify-content:space-between; align-items:flex-start; gap:16px; border-bottom:2px solid var(--accent); padding-bottom:16px; margin-bottom:20px; }
  h1 { margin:0; font-size:22px; letter-spacing:-0.02em; }
  .sub { color:var(--muted); font-size:12px; margin-top:4px; }
  .mono { font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace; }
  .num { text-align:right; font-variant-numeric:tabular-nums; white-space:nowrap; }
  .kpis { display:grid; grid-template-columns:repeat(4,1fr); gap:12px; margin-bottom:22px; }
  .kpi { border:1px solid var(--border); border-radius:5px; padding:10px 12px; background:#fbfcfd; }
  .kpi-label { font-size:11px; color:var(--muted); text-transform:uppercase; letter-spacing:0.04em; }
  .kpi-val { font-size:17px; font-weight:600; margin-top:2px; font-variant-numeric:tabular-nums; }
  .split { display:grid; grid-template-columns:280px 1fr; gap:22px; align-items:start; margin-bottom:24px; }
  h2 { font-size:14px; margin:20px 0 8px; padding-bottom:4px; border-bottom:1px solid var(--border); letter-spacing:-0.01em; }
  table { width:100%; border-collapse:collapse; font-size:12px; }
  th, td { padding:6px 8px; border-bottom:1px solid #eceff2; text-align:left; }
  th { color:var(--muted); font-weight:600; background:#f8f9fb; }
  .path-cell { max-width:440px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  .dot { display:inline-block; width:8px; height:8px; border-radius:50%; margin-right:6px; vertical-align:middle; }
  .foot { margin-top:24px; padding-top:12px; border-top:1px solid var(--border); display:flex; justify-content:space-between; color:var(--muted); font-size:11px; }
  .print-btn { padding:6px 12px; border:1px solid var(--accent); background:var(--accent); color:#fff; border-radius:4px; cursor:pointer; font-size:12px; font-weight:500; }
  @media print { body { background:#fff; padding:0; } .sheet { border:none; padding:0; } .print-btn { display:none; } }
</style>
</head>
<body>
<div class="sheet">
  <div class="head">
    <div>
      <h1>${escHtml(product.name)} Storage Audit Report</h1>
      <div class="sub mono">${escHtml(snapshot.root_path)}${volume ? ` · ${escHtml(volume.name)} (${escHtml(volume.filesystem_type.toUpperCase())})` : ''}</div>
    </div>
    <div style="text-align:right">
      <button class="print-btn" onclick="window.print()">Print / Save PDF</button>
      <div class="sub mono" style="margin-top:6px">v${escHtml(product.version)} · ${escHtml(new Date(snapshot.created_at).toLocaleString())}</div>
    </div>
  </div>

  <div class="kpis">
    <div class="kpi"><div class="kpi-label">Logical Size</div><div class="kpi-val">${escHtml(formatBytes(snapshot.total_bytes))}</div></div>
    <div class="kpi"><div class="kpi-label">Allocated</div><div class="kpi-val">${escHtml(formatBytes(snapshot.total_allocated))}</div></div>
    <div class="kpi"><div class="kpi-label">Files / Folders</div><div class="kpi-val">${snapshot.total_files.toLocaleString()} / ${snapshot.total_dirs.toLocaleString()}</div></div>
    <div class="kpi"><div class="kpi-label">Scan Time</div><div class="kpi-val">${snapshot.duration_secs.toFixed(2)}s</div></div>
  </div>

  <div class="split">
    <div style="text-align:center">${sunburstSvg}</div>
    <div>
      <h2 style="margin-top:0">${escHtml(product.radar_title)}</h2>
      <table>
        <thead><tr><th>Category</th><th class="num">Logical</th><th class="num">Allocated</th><th class="num">Files</th></tr></thead>
        <tbody>${radarRows}</tbody>
      </table>
      <h2>File Types (Top 10)</h2>
      <table>
        <thead><tr><th>Extension</th><th class="num">Files</th><th class="num">Size</th><th class="num">Share</th></tr></thead>
        <tbody>${extRows}</tbody>
      </table>
    </div>
  </div>

  <h2>Largest Directories (Top 15)</h2>
  <table>
    <thead><tr><th>Path</th><th class="num">Logical</th><th class="num">Allocated</th><th class="num">Share</th></tr></thead>
    <tbody>${dirRows}</tbody>
  </table>

  <h2>Largest Files (Top 15)</h2>
  <table>
    <thead><tr><th>Path</th><th>Type</th><th class="num">Size</th><th class="num">Share</th></tr></thead>
    <tbody>${fileRows}</tbody>
  </table>

  <div class="foot">
    <span>Generated locally by ${escHtml(product.name)} (dirstat.app) — zero cloud upload.</span>
    <span class="mono">Hardlink savings: ${escHtml(formatBytes(snapshot.hardlink_saved_bytes ?? 0))} · Skipped dirs: ${(snapshot.inaccessible_dirs ?? 0).toLocaleString()}</span>
  </div>
</div>
</body>
</html>`;

  const blob = new Blob([html], { type: 'text/html;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  const stamp = new Date(snapshot.created_at).toISOString().slice(0, 10);
  a.href = url;
  a.download = `${product.id}-audit-${stamp}.html`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 5000);
}
