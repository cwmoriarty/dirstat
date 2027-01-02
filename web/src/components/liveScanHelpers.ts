import type { LiveProgressEntry, ScanPhase, ScanProgress } from '../types';

export interface ScanEstimate {
  determinate: boolean;
  pct: number | null;
  etaSeconds: number | null;
  volumePct: number | null;
}

export interface LiveSunburstSlice {
  name: string;
  path: string;
  bytes: number;
  startAngle: number;
  endAngle: number;
  isOther: boolean;
  colorIndex: number;
}

export function formatScanPhase(phase?: ScanPhase): string {
  switch (phase) {
    case 'merging':
      return 'Merging';
    case 'saving':
      return 'Saving';
    case 'scanning':
    case 'idle':
    default:
      return 'Scanning';
  }
}

export function computeScanEstimate(progress: ScanProgress): ScanEstimate {
  if (!progress.active) {
    return { determinate: false, pct: null, etaSeconds: null, volumePct: null };
  }

  const useAllocated = progress.estimate_source === 'volume_used';
  const scanned = useAllocated
    ? (progress.scanned_allocated ?? progress.scanned_bytes)
    : progress.scanned_bytes;
  const estimated = useAllocated
    ? (progress.estimated_allocated ?? progress.estimated_bytes ?? 0)
    : (progress.estimated_bytes ?? 0);

  if (estimated > 0 && Number.isFinite(estimated)) {
    const rawPct = (scanned / estimated) * 100;
    const pct = Math.min(99, Math.max(0, Number.isFinite(rawPct) ? rawPct : 0));
    let etaSeconds: number | null = null;
    if (progress.elapsed_seconds >= 3 && scanned > 0 && scanned < estimated) {
      const rate = scanned / progress.elapsed_seconds;
      if (rate > 0 && Number.isFinite(rate)) {
        etaSeconds = (estimated - scanned) / rate;
      }
    }
    return { determinate: true, pct, etaSeconds, volumePct: null };
  }

  const volUsed = progress.volume_used_bytes ?? 0;
  if (volUsed > 0 && Number.isFinite(volUsed)) {
    const scannedAlloc = progress.scanned_allocated ?? progress.scanned_bytes;
    const volumePct = Math.min(100, Math.max(0, (scannedAlloc / volUsed) * 100));
    return { determinate: false, pct: null, etaSeconds: null, volumePct };
  }

  return { determinate: false, pct: null, etaSeconds: null, volumePct: null };
}

export function sortLiveEntries(
  entries?: LiveProgressEntry[],
  limit = 12,
  childLimit = 3,
): LiveProgressEntry[] {
  if (!entries || entries.length === 0) return [];
  return [...entries]
    .filter((e) => e.bytes > 0 || e.active_workers > 0 || e.files > 0)
    .sort((a, b) => b.bytes - a.bytes || a.name.localeCompare(b.name))
    .slice(0, limit)
    .map((entry) => {
      if (!entry.children || entry.children.length === 0) return entry;
      const minSubBytes = entry.bytes >= 10 * 1024 * 1024 ? entry.bytes * 0.005 : 0;
      const topChildren = [...entry.children]
        .filter((c) => c.active_workers > 0 || (c.bytes > 0 && c.bytes >= minSubBytes))
        .sort((a, b) => b.bytes - a.bytes || a.name.localeCompare(b.name))
        .slice(0, childLimit);
      return topChildren.length > 0 ? { ...entry, children: topChildren } : { ...entry, children: undefined };
    });
}

const TWO_PI = Math.PI * 2;

export function computeLiveSunburstSlices(
  entries: LiveProgressEntry[],
  totalScannedBytes: number,
  maxSlices = 8,
): LiveSunburstSlice[] {
  const positive = entries.filter((e) => e.bytes > 0);
  if (positive.length === 0) return [];

  const sumEntries = positive.reduce((acc, e) => acc + e.bytes, 0);
  const denom = Math.max(sumEntries, totalScannedBytes, 1);

  const visible = positive.slice(0, maxSlices);
  const overflowBytes = positive.slice(maxSlices).reduce((acc, e) => acc + e.bytes, 0);
  const remainderBytes = Math.max(0, denom - sumEntries) + overflowBytes;

  const slices: LiveSunburstSlice[] = [];
  let cursor = 0;

  for (let i = 0; i < visible.length; i++) {
    const entry = visible[i];
    const span = (entry.bytes / denom) * TWO_PI;
    if (span < 0.015) continue;
    const end = Math.min(TWO_PI, cursor + span);
    slices.push({
      name: entry.name,
      path: entry.path,
      bytes: entry.bytes,
      startAngle: cursor,
      endAngle: end,
      isOther: false,
      colorIndex: i,
    });
    cursor = end;
  }

  if (remainderBytes > 0 && TWO_PI - cursor >= 0.015) {
    slices.push({
      name: 'Other',
      path: '',
      bytes: remainderBytes,
      startAngle: cursor,
      endAngle: TWO_PI,
      isOther: true,
      colorIndex: -1,
    });
  }

  return slices;
}
