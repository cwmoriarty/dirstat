import test from 'node:test';
import assert from 'node:assert/strict';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { build } from 'esbuild';
import type { LiveProgressEntry, ScanProgress } from '../types/index.ts';
import {
  computeLiveSunburstSlices,
  computeScanEstimate,
  formatScanPhase,
  sortLiveEntries,
} from './liveScanHelpers.ts';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const localRequire = createRequire(import.meta.url);

async function loadLiveScanStageComponent() {
  const result = await build({
    entryPoints: [path.join(__dirname, 'LiveScanStage.tsx')],
    bundle: true,
    write: false,
    format: 'cjs',
    platform: 'node',
    external: ['react', 'react-dom', 'lucide-react'],
  });
  const code = result.outputFiles[0].text;
  const mod: { exports: Record<string, unknown> } = { exports: {} };
  const fn = new Function('require', 'module', 'exports', code);
  fn(localRequire, mod, mod.exports);
  return mod.exports.LiveScanStage as React.FC<{
    progress: ScanProgress;
    selectedPath: string;
    theme: 'dark' | 'light';
    onCancelScan?: () => void;
    compact?: boolean;
  }>;
}

function makeProgress(overrides: Partial<ScanProgress> = {}): ScanProgress {
  return {
    active: true,
    phase: 'scanning',
    root_path: '/Users/demo',
    current_path: '/Users/demo/Library/Caches',
    scanned_files: 1200,
    scanned_dirs: 140,
    scanned_bytes: 500_000_000,
    scanned_allocated: 520_000_000,
    elapsed_seconds: 5,
    scan_rate: 240,
    has_result: false,
    ...overrides,
  };
}

test('computeScanEstimate uses allocated bytes for volume_used and logical bytes for previous_scan', () => {
  const volEst = computeScanEstimate(
    makeProgress({
      estimate_source: 'volume_used',
      scanned_bytes: 100_000_000,
      scanned_allocated: 400_000_000,
      estimated_bytes: 1_000_000_000,
      estimated_allocated: 800_000_000,
      elapsed_seconds: 4,
    }),
  );
  assert.equal(volEst.determinate, true);
  assert.equal(volEst.pct, 50);
  assert.equal(volEst.etaSeconds, 4);

  const prevEst = computeScanEstimate(
    makeProgress({
      estimate_source: 'previous_scan',
      scanned_bytes: 250_000_000,
      estimated_bytes: 1_000_000_000,
      elapsed_seconds: 5,
    }),
  );
  assert.equal(prevEst.determinate, true);
  assert.equal(prevEst.pct, 25);
  assert.equal(prevEst.etaSeconds, 15);
});

test('computeScanEstimate returns indeterminate with volumePct context when estimated_bytes is 0', () => {
  const est = computeScanEstimate(
    makeProgress({
      estimated_bytes: 0,
      estimated_allocated: 0,
      scanned_allocated: 200_000_000,
      volume_used_bytes: 1_000_000_000,
    }),
  );
  assert.equal(est.determinate, false);
  assert.equal(est.pct, null);
  assert.equal(est.volumePct, 20);
});

test('formatScanPhase maps idle, scanning, merging, and saving cleanly', () => {
  assert.equal(formatScanPhase('scanning'), 'Scanning');
  assert.equal(formatScanPhase('merging'), 'Merging');
  assert.equal(formatScanPhase('saving'), 'Saving');
  assert.equal(formatScanPhase('idle'), 'Scanning');
  assert.equal(formatScanPhase(undefined), 'Scanning');
});

test('sortLiveEntries orders descending by bytes and trims children', () => {
  const entries: LiveProgressEntry[] = [
    { name: 'small', path: '/small', is_dir: true, bytes: 100, allocated: 100, files: 1, active_workers: 0 },
    {
      name: 'big',
      path: '/big',
      is_dir: true,
      bytes: 900,
      allocated: 900,
      files: 12,
      active_workers: 2,
      children: [
        { name: 'c1', path: '/big/c1', is_dir: true, bytes: 100, allocated: 100, files: 2, active_workers: 0 },
        { name: 'c2', path: '/big/c2', is_dir: true, bytes: 500, allocated: 500, files: 5, active_workers: 1 },
        { name: 'c3', path: '/big/c3', is_dir: true, bytes: 200, allocated: 200, files: 3, active_workers: 0 },
        { name: 'c4', path: '/big/c4', is_dir: true, bytes: 50, allocated: 50, files: 1, active_workers: 0 },
      ],
    },
  ];

  const sorted = sortLiveEntries(entries, 12, 3);
  assert.equal(sorted.length, 2);
  assert.equal(sorted[0].name, 'big');
  assert.equal(sorted[0].children?.length, 3);
  assert.deepEqual(
    sorted[0].children?.map((c) => c.name),
    ['c2', 'c3', 'c1'],
  );

  const slices = computeLiveSunburstSlices(sorted, 1200, 8);
  assert.equal(slices.length, 3); // big + small + Other remainder
  assert.equal(slices[0].name, 'big');
  assert.equal(slices[2].isOther, true);
});

test('LiveScanStage renders determinate progress, phase badge, and live_entries with sub-branches', async () => {
  const LiveScanStage = await loadLiveScanStageComponent();
  const html = renderToStaticMarkup(
    React.createElement(LiveScanStage, {
      selectedPath: '/Users/demo',
      theme: 'dark',
      onCancelScan: () => {},
      progress: makeProgress({
        phase: 'merging',
        estimate_source: 'previous_scan',
        scanned_bytes: 500_000_000,
        estimated_bytes: 1_000_000_000,
        live_entries: [
          {
            name: 'Movies',
            path: '/Users/demo/Movies',
            is_dir: true,
            bytes: 350_000_000,
            allocated: 350_000_000,
            files: 42,
            active_workers: 1,
            children: [
              {
                name: 'Raw',
                path: '/Users/demo/Movies/Raw',
                is_dir: true,
                bytes: 200_000_000,
                allocated: 200_000_000,
                files: 14,
                active_workers: 1,
              },
            ],
          },
        ],
      }),
    }),
  );

  assert.match(html, /<progress[^>]*class="dsm-progress"[^>]*value="50"/);
  assert.match(html, />Merging</);
  assert.match(html, />Movies</);
  assert.match(html, />Raw</);
  assert.match(html, /live-worker-dot/);
  assert.match(html, />Stop</);
});

test('LiveScanStage omits value attribute on <progress> when indeterminate and shows volume context', async () => {
  const LiveScanStage = await loadLiveScanStageComponent();
  const html = renderToStaticMarkup(
    React.createElement(LiveScanStage, {
      selectedPath: '/Users/demo',
      theme: 'light',
      progress: makeProgress({
        phase: 'saving',
        estimated_bytes: 0,
        estimated_allocated: 0,
        scanned_allocated: 300_000_000,
        volume_used_bytes: 1_000_000_000,
        live_entries: [],
      }),
    }),
  );

  assert.match(html, /<progress[^>]*class="dsm-progress"/);
  assert.doesNotMatch(html, /<progress[^>]*value=/);
  assert.match(html, />Saving</);
  assert.match(html, /30% of volume/);
});
