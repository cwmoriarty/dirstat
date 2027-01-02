use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use crate::image_dedupe::BitHash;

/// Entry indexed by Pigeonhole Multi-Index Hashing (MIH).
#[derive(Debug, Clone, Copy)]
pub struct BitHashEntry {
    pub item_idx: usize,
    pub hash: BitHash,
}

/// Deduplicated unique-hash node in the MIH candidate graph.
#[derive(Debug, Clone)]
pub struct MihNode {
    pub hash: BitHash,
    pub members: Vec<usize>,
}

/// Verified candidate edge between two distinct unique-hash nodes within `max_hamming`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MihEdge {
    pub u: usize,
    pub v: usize,
    pub dist: u16,
}

/// Result of Pigeonhole MIH candidate discovery.
#[derive(Debug, Clone)]
pub struct MihGraph {
    pub nodes: Vec<MihNode>,
    pub edges: Vec<MihEdge>,
}

#[inline]
fn extract_chunk(hash: &BitHash, start_bit: usize, bit_len: usize) -> u32 {
    debug_assert!(bit_len > 0 && bit_len <= 32);
    let mut out = 0u32;
    let mut remaining = bit_len;
    let mut bit_pos = start_bit;
    let mut shift = 0usize;
    while remaining > 0 {
        let word_idx = bit_pos / 64;
        let bit_in_word = bit_pos % 64;
        let take = remaining.min(64 - bit_in_word);
        let mask = if take == 64 {
            u64::MAX
        } else {
            (1u64 << take) - 1
        };
        let bits = ((hash.words[word_idx] >> bit_in_word) & mask) as u32;
        out |= bits << shift;
        bit_pos += take;
        shift += take;
        remaining -= take;
    }
    out
}

fn build_chunk_specs(total_bits: usize, num_chunks: usize) -> Vec<(usize, usize)> {
    let base = total_bits / num_chunks;
    let rem = total_bits % num_chunks;
    let mut specs = Vec::with_capacity(num_chunks);
    let mut cursor = 0usize;
    for i in 0..num_chunks {
        let len = base + usize::from(i < rem);
        if len > 0 {
            specs.push((cursor, len));
            cursor += len;
        }
    }
    specs
}

/// Exact Pigeonhole Multi-Index Hashing over 64-bit or 256-bit `BitHash` values.
///
/// Guarantees 100% recall (zero false negatives) for all pairs with Hamming distance
/// `<= max_hamming`. Returns `None` if `cancel` is triggered.
pub fn find_mih_candidates(
    entries: &[BitHashEntry],
    bits: u16,
    max_hamming: u32,
    cancel: &AtomicBool,
) -> Option<MihGraph> {
    if entries.is_empty() {
        return Some(MihGraph {
            nodes: Vec::new(),
            edges: Vec::new(),
        });
    }

    // Step 1: Collapse identical hashes into unique nodes so exact duplicates are O(1).
    let mut by_hash: HashMap<[u64; 4], usize> = HashMap::with_capacity(entries.len());
    let mut nodes: Vec<MihNode> = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(&node_idx) = by_hash.get(&entry.hash.words) {
            nodes[node_idx].members.push(entry.item_idx);
        } else {
            let node_idx = nodes.len();
            by_hash.insert(entry.hash.words, node_idx);
            nodes.push(MihNode {
                hash: entry.hash,
                members: vec![entry.item_idx],
            });
        }
    }

    if max_hamming == 0 || nodes.len() < 2 {
        return Some(MihGraph {
            nodes,
            edges: Vec::new(),
        });
    }

    let total_bits: usize = if bits <= 64 { 64 } else { 256 };
    let num_chunks = (max_hamming as usize + 1).min(total_bits);

    // If the pigeonhole chunk width falls below 6 bits (only for very loose thresholds on 64-bit),
    // fall back to parallelized direct pairwise scan across deduplicated unique nodes.
    let min_chunk_bits = total_bits / num_chunks;
    if min_chunk_bits < 6 || nodes.len() <= 256 {
        let edges_opt: Option<Vec<MihEdge>> = (0..nodes.len())
            .into_par_iter()
            .map(|i| {
                if cancel.load(Ordering::Acquire) {
                    return None;
                }
                let hi = nodes[i].hash;
                let mut local = Vec::new();
                for (j, nj) in nodes.iter().enumerate().skip(i + 1) {
                    let dist = hi.hamming_distance(&nj.hash);
                    if dist <= max_hamming {
                        local.push(MihEdge {
                            u: i,
                            v: j,
                            dist: dist as u16,
                        });
                    }
                }
                Some(local)
            })
            .try_reduce(Vec::new, |mut acc, mut part| {
                acc.append(&mut part);
                Some(acc)
            });
        let mut edges = edges_opt?;
        edges.sort_unstable_by_key(|e| (e.u, e.v));
        return Some(MihGraph { nodes, edges });
    }

    // Step 2: Build `m = max_hamming + 1` inverted chunk tables in parallel.
    let specs = build_chunk_specs(total_bits, num_chunks);
    let tables: Option<Vec<HashMap<u32, Vec<usize>>>> = specs
        .par_iter()
        .map(|&(start, len)| {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            let mut table: HashMap<u32, Vec<usize>> = HashMap::new();
            for (idx, node) in nodes.iter().enumerate() {
                let key = extract_chunk(&node.hash, start, len);
                table.entry(key).or_default().push(idx);
            }
            table.retain(|_, bucket| bucket.len() >= 2);
            Some(table)
        })
        .collect();
    let tables = tables?;

    // Step 3: Query each node across all `m` tables in parallel, collecting only `u < v`
    // and deduplicating locally per query node before exact Hamming verification.
    let edges_opt: Option<Vec<MihEdge>> = (0..nodes.len())
        .into_par_iter()
        .map(|u| {
            if u.is_multiple_of(128) && cancel.load(Ordering::Acquire) {
                return None;
            }
            let hu = nodes[u].hash;
            let mut seen_v: HashSet<usize> = HashSet::new();
            let mut local = Vec::new();
            for (t_idx, &(start, len)) in specs.iter().enumerate() {
                let key = extract_chunk(&hu, start, len);
                if let Some(bucket) = tables[t_idx].get(&key) {
                    for &v in bucket {
                        if v <= u || !seen_v.insert(v) {
                            continue;
                        }
                        let dist = hu.hamming_distance(&nodes[v].hash);
                        if dist <= max_hamming {
                            local.push(MihEdge {
                                u,
                                v,
                                dist: dist as u16,
                            });
                        }
                    }
                }
            }
            Some(local)
        })
        .try_reduce(Vec::new, |mut acc, mut part| {
            acc.append(&mut part);
            Some(acc)
        });

    let mut edges = edges_opt?;
    edges.sort_unstable_by_key(|e| (e.u, e.v));
    Some(MihGraph { nodes, edges })
}

/// A non-chaining star-pivot cluster of duplicate item indices.
#[derive(Debug, Clone, PartialEq)]
pub struct StarCluster {
    pub pivot: usize,
    pub members: Vec<usize>,
}

/// Partitions verified similarity edges `(a, b, sim_pct)` using Star-Pivot Medoid Clustering.
///
/// Unlike single-linkage `UnionFind`, every member in a cluster is directly verified against the
/// cluster's highest-degree pivot, preventing transitive chaining across burst photo sequences.
pub fn partition_star_clusters(edges: &[(usize, usize, f32)]) -> Vec<StarCluster> {
    if edges.is_empty() {
        return Vec::new();
    }

    let mut adj: HashMap<usize, Vec<(usize, f32)>> = HashMap::new();
    for &(a, b, sim) in edges {
        if a == b {
            continue;
        }
        adj.entry(a).or_default().push((b, sim));
        adj.entry(b).or_default().push((a, sim));
    }

    for nbrs in adj.values_mut() {
        nbrs.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
        nbrs.dedup_by_key(|(id, _)| *id);
    }

    let mut vertices: Vec<usize> = adj.keys().copied().collect();
    vertices.sort_unstable();

    let mut assigned: HashSet<usize> = HashSet::with_capacity(vertices.len());
    let mut clusters: Vec<StarCluster> = Vec::new();

    // Rank candidates by initial degree desc, mean similarity desc, then vertex index asc.
    let mut order: Vec<(usize, usize, f32)> = vertices
        .iter()
        .map(|&v| {
            let nbrs = &adj[&v];
            let deg = nbrs.len();
            let mean_sim = if deg == 0 {
                0.0
            } else {
                nbrs.iter().map(|(_, s)| *s).sum::<f32>() / (deg as f32)
            };
            (v, deg, mean_sim)
        })
        .collect();
    order.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    for (pivot, _, _) in order {
        if assigned.contains(&pivot) {
            continue;
        }
        let mut members = vec![pivot];
        if let Some(nbrs) = adj.get(&pivot) {
            for &(nbr, _) in nbrs {
                if !assigned.contains(&nbr) {
                    members.push(nbr);
                }
            }
        }
        if members.len() >= 2 {
            for &m in &members {
                assigned.insert(m);
            }
            clusters.push(StarCluster { pivot, members });
        }
    }

    clusters
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deterministic_hash(bits: u16, seed: u64) -> BitHash {
        let mut h = BitHash::new(bits);
        let word_count = if bits <= 64 { 1 } else { 4 };
        let mut s = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        for w in &mut h.words[..word_count] {
            s = (s ^ (s >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            s = (s ^ (s >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *w = s ^ (s >> 31);
        }
        h
    }

    fn flip_k_bits(mut h: BitHash, positions: &[usize]) -> BitHash {
        for &p in positions {
            h.words[p / 64] ^= 1u64 << (p % 64);
        }
        h
    }

    #[test]
    fn mih_256bit_and_64bit_match_bruteforce_with_100_percent_recall() {
        let cancel = AtomicBool::new(false);
        for &(bits, max_hamming) in &[(64u16, 4u32), (256u16, 13u32), (256u16, 20u32)] {
            let mut entries = Vec::new();
            for i in 0..400usize {
                let base = deterministic_hash(bits, i as u64);
                entries.push(BitHashEntry {
                    item_idx: entries.len(),
                    hash: base,
                });
                if i % 20 == 0 {
                    // Near-duplicate at exact boundary `max_hamming`.
                    let flips: Vec<usize> = (0..max_hamming as usize)
                        .map(|k| (k * 7 + i) % usize::from(bits))
                        .collect();
                    let mut uniq_flips = flips;
                    uniq_flips.sort_unstable();
                    uniq_flips.dedup();
                    entries.push(BitHashEntry {
                        item_idx: entries.len(),
                        hash: flip_k_bits(base, &uniq_flips),
                    });
                }
                if i % 50 == 0 {
                    // Exact duplicate.
                    entries.push(BitHashEntry {
                        item_idx: entries.len(),
                        hash: base,
                    });
                }
            }

            let mut expected_pairs: HashSet<(usize, usize)> = HashSet::new();
            for i in 0..entries.len() {
                for j in (i + 1)..entries.len() {
                    if entries[i].hash.hamming_distance(&entries[j].hash) <= max_hamming {
                        expected_pairs.insert((entries[i].item_idx, entries[j].item_idx));
                    }
                }
            }

            let graph = find_mih_candidates(&entries, bits, max_hamming, &cancel).unwrap();
            let mut found_pairs: HashSet<(usize, usize)> = HashSet::new();
            for node in &graph.nodes {
                for a in 0..node.members.len() {
                    for b in (a + 1)..node.members.len() {
                        let lo = node.members[a].min(node.members[b]);
                        let hi = node.members[a].max(node.members[b]);
                        found_pairs.insert((lo, hi));
                    }
                }
            }
            for edge in &graph.edges {
                for &a in &graph.nodes[edge.u].members {
                    for &b in &graph.nodes[edge.v].members {
                        found_pairs.insert((a.min(b), a.max(b)));
                    }
                }
            }

            assert_eq!(
                found_pairs, expected_pairs,
                "MIH recall/precision mismatch for {bits}-bit r={max_hamming}"
            );
        }
    }

    #[test]
    fn star_pivot_prevents_transitive_chaining_on_linear_burst() {
        // Chain: 0-1-2-3-4 where 0 and 4 are NOT directly similar.
        let edges = vec![(0, 1, 95.0), (1, 2, 96.0), (2, 3, 95.0), (3, 4, 95.0)];
        let clusters = partition_star_clusters(&edges);
        for c in &clusters {
            let has_0 = c.members.contains(&0);
            let has_4 = c.members.contains(&4);
            assert!(
                !(has_0 && has_4),
                "endpoints 0 and 4 must never be transitively chained into one cluster: {clusters:?}"
            );
        }
        assert!(!clusters.is_empty());
    }
}
