import test from 'node:test';
import assert from 'node:assert/strict';
import type { VolumeInfo } from '../types/index.ts';
import { findMatchingVolume, formatBytes, formatDuration } from './client.ts';

test('formatBytes promotes boundary values like 1048500 cleanly to 1.00 MB', () => {
  assert.equal(formatBytes(0), '0 B');
  assert.equal(formatBytes(512), '512 B');
  assert.equal(formatBytes(1024), '1.00 KB');
  assert.equal(formatBytes(1048500), '1.00 MB');
  assert.equal(formatBytes(-1048500), '-1.00 MB');
  assert.equal(formatBytes(1024 * 1024 * 1024), '1.00 GB');
});

test('formatDuration promotes 59.6s to 1 min and 3599.6s to 1 h', () => {
  assert.equal(formatDuration(0), '1s');
  assert.equal(formatDuration(59.4), '59s');
  assert.equal(formatDuration(59.6), '1 min');
  assert.equal(formatDuration(3599.6), '1 h');
  assert.equal(formatDuration(5400), '1 h 30 min');
  assert.equal(formatDuration(-5), '');
});

test('findMatchingVolume matches bare Windows drive letters like D: against D:\\', () => {
  const volumes: VolumeInfo[] = [
    {
      id: 'c',
      name: 'Local Disk (C:)',
      mount_path: 'C:\\',
      total_bytes: 500_000_000_000,
      used_bytes: 200_000_000_000,
      free_bytes: 300_000_000_000,
      percent_used: 40,
      filesystem_type: 'ntfs',
      is_synology: false,
    },
    {
      id: 'd',
      name: 'Data (D:)',
      mount_path: 'D:\\',
      total_bytes: 1_000_000_000_000,
      used_bytes: 400_000_000_000,
      free_bytes: 600_000_000_000,
      percent_used: 40,
      filesystem_type: 'ntfs',
      is_synology: false,
    },
  ];

  assert.equal(findMatchingVolume(volumes, 'D:')?.id, 'd');
  assert.equal(findMatchingVolume(volumes, 'd:')?.id, 'd');
  assert.equal(findMatchingVolume(volumes, 'D:\\Projects')?.id, 'd');
  assert.equal(findMatchingVolume(volumes, 'C:\\Users')?.id, 'c');
});
