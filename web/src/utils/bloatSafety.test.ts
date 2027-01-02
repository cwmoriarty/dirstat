import test from 'node:test';
import assert from 'node:assert/strict';
import type { BloatEntry, CollectorItemResult } from '../types/index.ts';
import { formatCollectorItemStatus, isBloatEntryCollectible } from './bloatSafety.ts';

test('isBloatEntryCollectible respects explicit backend reclaim_safety over category defaults', () => {
  const safeSystemCaches: BloatEntry = {
    category: 'system_caches',
    logical_bytes: 5000,
    allocated_bytes: 5000,
    file_count: 10,
    paths: ['/tmp/cache'],
    reclaim_safety: 'safe',
  };
  assert.equal(isBloatEntryCollectible(safeSystemCaches, 'system_caches'), true);

  const inspectOnlyRecycle: BloatEntry = {
    category: 'recycle_bin',
    logical_bytes: 5000,
    allocated_bytes: 5000,
    file_count: 10,
    paths: ['/data/#recycle'],
    reclaim_safety: 'inspect_only',
  };
  assert.equal(isBloatEntryCollectible(inspectOnlyRecycle, 'recycle_bin'), false);
});

test('isBloatEntryCollectible falls back only to safe categories when reclaim_safety is omitted', () => {
  const mk = (category: BloatEntry['category']): BloatEntry => ({
    category,
    logical_bytes: 1024,
    allocated_bytes: 1024,
    file_count: 3,
    paths: ['/some/path'],
  });

  assert.equal(isBloatEntryCollectible(mk('recycle_bin'), 'recycle_bin'), true);
  assert.equal(isBloatEntryCollectible(mk('developer_data'), 'developer_data'), true);
  assert.equal(isBloatEntryCollectible(mk('package_caches'), 'package_caches'), true);

  assert.equal(isBloatEntryCollectible(mk('system_caches'), 'system_caches'), false);
  assert.equal(isBloatEntryCollectible(mk('docker'), 'docker'), false);
  assert.equal(isBloatEntryCollectible(mk('snapshots'), 'snapshots'), false);
  assert.equal(isBloatEntryCollectible(mk('synology_drive'), 'synology_drive'), false);
  assert.equal(
    isBloatEntryCollectible({ ...mk('recycle_bin'), paths: [] }, 'recycle_bin'),
    false,
  );
  assert.equal(isBloatEntryCollectible(undefined, 'recycle_bin'), false);
});

test('formatCollectorItemStatus handles updated CollectorItemResult fields cleanly', () => {
  const withError: CollectorItemResult = {
    path: '/a',
    bytes: 1000,
    freed_bytes: 0,
    succeeded: false,
    skipped: false,
    status: 'failed',
    error: 'Permission denied',
  };
  assert.equal(formatCollectorItemStatus(withError), 'Permission denied');

  const withStatus: CollectorItemResult = {
    path: '/b',
    bytes: 1000,
    freed_bytes: 0,
    succeeded: false,
    skipped: true,
    status: 'protected_system_path',
  };
  assert.equal(formatCollectorItemStatus(withStatus), 'protected_system_path');

  const skippedOnly: CollectorItemResult = {
    path: '/c',
    bytes: 1000,
    freed_bytes: 0,
    succeeded: false,
    skipped: true,
  };
  assert.equal(formatCollectorItemStatus(skippedOnly), 'Skipped');

  const succeededItem: CollectorItemResult = {
    path: '/d',
    bytes: 1000,
    freed_bytes: 1000,
    succeeded: true,
    skipped: false,
    status: 'trashed',
    dest_path: '/Users/demo/.Trash/d',
  };
  assert.equal(formatCollectorItemStatus(succeededItem), 'trashed');
});
