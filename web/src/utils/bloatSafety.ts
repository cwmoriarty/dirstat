import type { BloatCategory, BloatEntry, CollectorItemResult } from '../types';

const FALLBACK_SAFE_CATEGORIES: ReadonlySet<BloatCategory> = new Set([
  'recycle_bin',
  'developer_data',
  'package_caches',
]);

/**
 * Determines whether a Space Radar entry supports one-click staging in Collector.
 * Explicit backend `reclaim_safety` always takes precedence; `inspect_only` entries
 * (system caches, containers, snapshots, etc.) are never one-click collectible.
 */
export function isBloatEntryCollectible(
  entry: Pick<BloatEntry, 'paths' | 'reclaim_safety'> | undefined,
  category: BloatCategory,
): boolean {
  if (!entry || entry.paths.length === 0) return false;
  if (entry.reclaim_safety === 'safe') return true;
  if (entry.reclaim_safety === 'inspect_only') return false;
  return FALLBACK_SAFE_CATEGORIES.has(category);
}

/**
 * Human-readable status text for a Collector remediation item result.
 */
export function formatCollectorItemStatus(result: CollectorItemResult): string {
  if (result.error) return result.error;
  if (result.status) return result.status;
  if (result.skipped) return 'Skipped';
  return result.succeeded ? 'Ready' : 'Failed';
}
