use std::collections::HashMap;
use std::fmt;
use std::io::{self, BufReader, BufWriter, Read, Write};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};

use crate::models::ScanSnapshot;
use crate::tree::{
    ArenaNode, CHILD_COUNT_MASK, DirCounts, NodeId, ScanTree, ScanTreeBuilder, extract_extension,
};

pub const MAX_CHILDREN_PER_DIR: usize = 2000;
pub const DEFAULT_INITIAL_TREE_DEPTH: usize = 5;
pub const LARGE_TREE_NODE_THRESHOLD: usize = 15_000;

const DST1_MAGIC: &[u8; 4] = b"DST1";
const DST1_VERSION: u16 = 1;
const DST1_PREALLOC_CAP: usize = 65_536;
const DST1_MAX_ERROR_BYTES: usize = 64 * 1024;

pub fn write_snapshot_json(
    w: impl Write,
    snap: &ScanSnapshot,
    max_children: usize,
    include_paths: bool,
) -> io::Result<()> {
    write_snapshot_json_with_depth(w, snap, max_children, include_paths, None)
}

pub fn write_snapshot_json_with_depth(
    w: impl Write,
    snap: &ScanSnapshot,
    max_children: usize,
    include_paths: bool,
    max_depth: Option<usize>,
) -> io::Result<()> {
    let head = serde_json::to_vec(snap).map_err(io::Error::other)?;
    let mut bw = BufWriter::with_capacity(64 * 1024, w);

    if snap.tree.is_empty() {
        bw.write_all(&head)?;
        bw.write_all(b"\n")?;
        return bw.flush();
    }

    if head.len() >= 2 && head.ends_with(b"}") {
        bw.write_all(&head[..head.len() - 1])?;
        if head.len() > 2 {
            bw.write_all(b",")?;
        }
    } else {
        bw.write_all(b"{")?;
    }
    bw.write_all(b"\"root\":")?;

    stream_tree_json(
        &mut bw,
        &snap.tree,
        snap.tree.root_id(),
        &snap.root_path,
        max_children,
        max_depth,
        include_paths,
        false,
    )?;
    bw.write_all(b"}\n")?;
    bw.flush()
}

pub fn write_subtree_json(
    w: impl Write,
    snap: &ScanSnapshot,
    target_path: &str,
    max_children: usize,
    max_depth: Option<usize>,
) -> io::Result<bool> {
    if snap.tree.is_empty() {
        return Ok(false);
    }
    let Some((node_id, resolved_path)) =
        resolve_path_in_tree(&snap.tree, &snap.root_path, target_path)
    else {
        return Ok(false);
    };
    let mut bw = BufWriter::with_capacity(64 * 1024, w);
    stream_tree_json(
        &mut bw,
        &snap.tree,
        node_id,
        &resolved_path,
        max_children,
        max_depth,
        true,
        false,
    )?;
    bw.write_all(b"\n")?;
    bw.flush()?;
    Ok(true)
}

fn is_windows_style_path(norm_slash_path: &str) -> bool {
    let b = norm_slash_path.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || norm_slash_path.starts_with("//")
}

fn resolve_path_in_tree(
    tree: &ScanTree,
    root_path: &str,
    target_path: &str,
) -> Option<(NodeId, String)> {
    let norm = |p: &str| {
        let stripped = crate::platform::strip_extended_win_path_str(p);
        let mut s = stripped.replace('\\', "/");
        // Preserve "/" and "X:/" roots while stripping trailing slashes on deeper paths.
        while s.len() > 1 && s.ends_with('/') {
            let b = s.as_bytes();
            if s.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                break;
            }
            s.pop();
        }
        // Normalize bare "C:" to "C:/" so drive root matches cleanly.
        let b = s.as_bytes();
        if s.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            s.push('/');
        }
        s
    };
    let root_norm = norm(root_path);
    let target_norm = norm(target_path);
    let case_insensitive = cfg!(windows) || is_windows_style_path(&root_norm);
    let eq = |a: &str, b: &str| {
        if case_insensitive {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };

    if target_norm.is_empty() || eq(&target_norm, &root_norm) {
        return Some((tree.root_id(), root_path.to_string()));
    }
    let rel: &str = if root_norm == "/" {
        target_norm.strip_prefix('/')?
    } else if root_norm.ends_with('/') {
        let prefix_len = root_norm.len();
        if target_norm.len() < prefix_len || !eq(&target_norm[..prefix_len], &root_norm) {
            return None;
        }
        &target_norm[prefix_len..]
    } else {
        let prefix_len = root_norm.len();
        if target_norm.len() <= prefix_len || !eq(&target_norm[..prefix_len], &root_norm) {
            return None;
        }
        target_norm[prefix_len..].strip_prefix('/')?
    };

    let mut current = tree.root_id();
    let mut built = root_path.to_string();
    let sep = if root_path.contains('\\') && !root_path.starts_with('/') {
        '\\'
    } else {
        '/'
    };
    for part in rel.split('/').filter(|s| !s.is_empty()) {
        let next = tree
            .children(current)
            .iter()
            .copied()
            .find(|&cid| eq(&tree.name_lossy(cid), part))?;
        let canonical_name = tree.name_lossy(next);
        if !built.ends_with('/') && !built.ends_with('\\') {
            built.push(sep);
        }
        built.push_str(&canonical_name);
        current = next;
    }
    Some((current, built))
}

fn write_tree_dst1(w: &mut impl Write, tree: &ScanTree) -> io::Result<()> {
    let node_count = u32::try_from(tree.nodes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "node count exceeds u32"))?;
    let children_count = u32::try_from(tree.children_ids.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "children count exceeds u32"))?;
    let names_len = u32::try_from(tree.names.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "names blob exceeds u32"))?;
    let devices_count = u32::try_from(tree.devices.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "devices count exceeds u32"))?;
    let dir_counts_len = u32::try_from(tree.dir_counts.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "dir_counts len exceeds u32"))?;
    let errors_len = u32::try_from(tree.errors.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "errors len exceeds u32"))?;

    let mut header = [0u8; 32];
    header[0..4].copy_from_slice(DST1_MAGIC);
    header[4..6].copy_from_slice(&DST1_VERSION.to_le_bytes());
    header[6..8].copy_from_slice(&0u16.to_le_bytes());
    header[8..12].copy_from_slice(&node_count.to_le_bytes());
    header[12..16].copy_from_slice(&children_count.to_le_bytes());
    header[16..20].copy_from_slice(&names_len.to_le_bytes());
    header[20..24].copy_from_slice(&devices_count.to_le_bytes());
    header[24..28].copy_from_slice(&dir_counts_len.to_le_bytes());
    header[28..32].copy_from_slice(&errors_len.to_le_bytes());
    w.write_all(&header)?;

    let mut rec = [0u8; 57];
    for node in &tree.nodes {
        rec[0..8].copy_from_slice(&node.size.to_le_bytes());
        rec[8..16].copy_from_slice(&node.allocated.to_le_bytes());
        rec[16..24].copy_from_slice(&node.mtime.to_le_bytes());
        rec[24..32].copy_from_slice(&node.ino.to_le_bytes());
        rec[32..36].copy_from_slice(&node.name_off.to_le_bytes());
        rec[36..40].copy_from_slice(&node.first_child.to_le_bytes());
        rec[40..44].copy_from_slice(&node.parent.to_le_bytes());
        rec[44..48].copy_from_slice(&node.child_count().to_le_bytes());
        rec[48..52].copy_from_slice(&node.mtime_nsec.to_le_bytes());
        let dev_idx = if usize::from(node.dev_idx) < tree.devices.len() {
            node.dev_idx
        } else {
            u16::MAX
        };
        rec[52..54].copy_from_slice(&node.name_len.to_le_bytes());
        rec[54..56].copy_from_slice(&dev_idx.to_le_bytes());
        rec[56] = node.flags_byte();
        w.write_all(&rec)?;
    }

    for &cid in &tree.children_ids {
        w.write_all(&cid.0.to_le_bytes())?;
    }

    w.write_all(&tree.names)?;

    for &dev in &tree.devices {
        w.write_all(&dev.to_le_bytes())?;
    }

    let mut dc_rec = [0u8; 20];
    for (&nid, counts) in &tree.dir_counts {
        dc_rec[0..4].copy_from_slice(&nid.to_le_bytes());
        dc_rec[4..12].copy_from_slice(&counts.files.to_le_bytes());
        dc_rec[12..20].copy_from_slice(&counts.dirs.to_le_bytes());
        w.write_all(&dc_rec)?;
    }

    for (&nid, msg) in &tree.errors {
        let msg_bytes = msg.as_bytes();
        let clamped_len = msg_bytes.len().min(DST1_MAX_ERROR_BYTES);
        w.write_all(&nid.to_le_bytes())?;
        w.write_all(&(clamped_len as u32).to_le_bytes())?;
        w.write_all(&msg_bytes[..clamped_len])?;
    }

    Ok(())
}

fn read_tree_dst1_body(r: &mut impl Read) -> io::Result<ScanTree> {
    let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg);

    let mut hdr = [0u8; 28];
    r.read_exact(&mut hdr)?;
    let version = u16::from_le_bytes([hdr[0], hdr[1]]);
    let flags = u16::from_le_bytes([hdr[2], hdr[3]]);
    if version != DST1_VERSION || flags != 0 {
        return Err(invalid("unsupported DST1 tree header version or flags"));
    }
    let node_count = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let children_count = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let names_len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
    let devices_count = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
    let dir_counts_len = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
    let errors_len = u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);

    if children_count > node_count
        || devices_count > u32::from(u16::MAX) + 1
        || dir_counts_len > node_count
        || errors_len > node_count
    {
        return Err(invalid("invalid DST1 section counts"));
    }

    let mut nodes = Vec::with_capacity((node_count as usize).min(DST1_PREALLOC_CAP));
    let mut rec = [0u8; 57];
    for _ in 0..node_count {
        r.read_exact(&mut rec)?;
        let size = u64::from_le_bytes(rec[0..8].try_into().unwrap());
        let allocated = u64::from_le_bytes(rec[8..16].try_into().unwrap());
        let mtime = i64::from_le_bytes(rec[16..24].try_into().unwrap());
        let ino = u64::from_le_bytes(rec[24..32].try_into().unwrap());
        let name_off = u32::from_le_bytes(rec[32..36].try_into().unwrap());
        let first_child = u32::from_le_bytes(rec[36..40].try_into().unwrap());
        let parent = u32::from_le_bytes(rec[40..44].try_into().unwrap());
        let child_count = u32::from_le_bytes(rec[44..48].try_into().unwrap());
        let mtime_nsec = u32::from_le_bytes(rec[48..52].try_into().unwrap());
        let name_len = u16::from_le_bytes(rec[52..54].try_into().unwrap());
        let dev_idx = u16::from_le_bytes(rec[54..56].try_into().unwrap());
        let node_flags = rec[56];

        if child_count > CHILD_COUNT_MASK
            || u64::from(name_off) + u64::from(name_len) > u64::from(names_len)
            || u64::from(first_child) + u64::from(child_count) > u64::from(children_count)
            || (parent != NodeId::NONE.0 && parent >= node_count)
            || (dev_idx != u16::MAX && u32::from(dev_idx) >= devices_count)
        {
            return Err(invalid("DST1 node field out of bounds"));
        }

        nodes.push(ArenaNode::from_dst1_parts(
            size,
            allocated,
            mtime,
            ino,
            name_off,
            first_child,
            parent,
            child_count,
            mtime_nsec,
            name_len,
            dev_idx,
            node_flags,
        ));
    }

    let mut children_ids = Vec::with_capacity((children_count as usize).min(DST1_PREALLOC_CAP));
    let mut u32_buf = [0u8; 4];
    for _ in 0..children_count {
        r.read_exact(&mut u32_buf)?;
        let cid = u32::from_le_bytes(u32_buf);
        if cid >= node_count {
            return Err(invalid("DST1 child NodeId out of bounds"));
        }
        children_ids.push(NodeId(cid));
    }

    let mut names = Vec::with_capacity((names_len as usize).min(DST1_PREALLOC_CAP * 16));
    let read_names = r.take(u64::from(names_len)).read_to_end(&mut names)?;
    if read_names != names_len as usize {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated DST1 names blob",
        ));
    }

    let mut devices = Vec::with_capacity((devices_count as usize).min(DST1_PREALLOC_CAP));
    let mut u64_buf = [0u8; 8];
    for _ in 0..devices_count {
        r.read_exact(&mut u64_buf)?;
        devices.push(u64::from_le_bytes(u64_buf));
    }

    let mut dir_counts = HashMap::with_capacity((dir_counts_len as usize).min(DST1_PREALLOC_CAP));
    let mut dc_rec = [0u8; 20];
    for _ in 0..dir_counts_len {
        r.read_exact(&mut dc_rec)?;
        let nid = u32::from_le_bytes(dc_rec[0..4].try_into().unwrap());
        if nid >= node_count {
            return Err(invalid("DST1 dir_counts NodeId out of bounds"));
        }
        let files = u64::from_le_bytes(dc_rec[4..12].try_into().unwrap());
        let dirs = u64::from_le_bytes(dc_rec[12..20].try_into().unwrap());
        dir_counts.insert(nid, DirCounts { files, dirs });
    }

    let mut errors = HashMap::with_capacity((errors_len as usize).min(DST1_PREALLOC_CAP));
    let mut err_hdr = [0u8; 8];
    for _ in 0..errors_len {
        r.read_exact(&mut err_hdr)?;
        let nid = u32::from_le_bytes(err_hdr[0..4].try_into().unwrap());
        let msg_len = u32::from_le_bytes(err_hdr[4..8].try_into().unwrap()) as usize;
        if nid >= node_count || msg_len > DST1_MAX_ERROR_BYTES {
            return Err(invalid("DST1 error record out of bounds"));
        }
        let mut msg_bytes = Vec::with_capacity(msg_len.min(4096));
        let got = r.take(msg_len as u64).read_to_end(&mut msg_bytes)?;
        if got != msg_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated DST1 error message",
            ));
        }
        let msg = String::from_utf8(msg_bytes)
            .map_err(|_| invalid("DST1 error message is not valid UTF-8"))?;
        errors.insert(nid, msg);
    }

    Ok(ScanTree {
        nodes,
        children_ids,
        names,
        devices,
        dir_counts,
        errors,
    })
}

pub fn write_tree_gzip(w: impl Write, tree: &ScanTree) -> io::Result<()> {
    let bw = BufWriter::with_capacity(64 * 1024, w);
    let mut gz = GzEncoder::new(bw, Compression::fast());
    write_tree_dst1(&mut gz, tree)?;
    let mut bw = gz.finish()?;
    bw.flush()
}

pub fn read_tree_gzip(r: impl Read) -> io::Result<ScanTree> {
    let br = BufReader::with_capacity(64 * 1024, r);
    let gz = GzDecoder::new(br);
    let mut reader = BufReader::with_capacity(64 * 1024, gz);

    let mut prefix = [0u8; 4];
    let mut prefix_len = 0usize;
    while prefix_len < 4 {
        let n = reader.read(&mut prefix[prefix_len..])?;
        if n == 0 {
            break;
        }
        prefix_len += n;
    }

    if prefix_len == 4 && &prefix == DST1_MAGIC {
        return read_tree_dst1_body(&mut reader);
    }

    let combined = io::Cursor::new(prefix[..prefix_len].to_vec()).chain(reader);
    let mut de = serde_json::Deserializer::from_reader(combined);
    de.disable_recursion_limit();

    let mut builder = ScanTreeBuilder::default();
    NodeSeed {
        builder: &mut builder,
        parent: NodeId::NONE,
        depth: 0,
    }
    .deserialize(&mut de)
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    Ok(builder.finish())
}

#[allow(clippy::too_many_arguments)]
fn stream_tree_json(
    w: &mut impl Write,
    tree: &ScanTree,
    start_id: NodeId,
    root_path: &str,
    max_children: usize,
    max_depth: Option<usize>,
    include_paths: bool,
    include_extended_meta: bool,
) -> io::Result<()> {
    enum Step {
        Open {
            id: NodeId,
            is_root: bool,
            depth: usize,
        },
        Comma,
        Aggregate {
            count: usize,
            size: u64,
            allocated: u64,
            files: u64,
        },
        CloseDir {
            pop_path: bool,
        },
    }

    let path_sep = if root_path.contains('\\') && !root_path.contains('/') {
        '\\'
    } else {
        '/'
    };
    let mut path_buf = if include_paths {
        root_path.to_string()
    } else {
        String::new()
    };
    let mut path_lens: Vec<usize> = Vec::new();
    let mut stack = vec![Step::Open {
        id: start_id,
        is_root: true,
        depth: 0,
    }];

    while let Some(step) = stack.pop() {
        match step {
            Step::Comma => {
                w.write_all(b",")?;
            }
            Step::Aggregate {
                count,
                size,
                allocated,
                files,
            } => {
                w.write_all(b"{\"name\":")?;
                let label = format!("{count} smaller items");
                write_json_str(w, &label)?;
                w.write_all(b",\"is_dir\":false,\"size\":")?;
                write_u64(w, size)?;
                w.write_all(b",\"allocated\":")?;
                write_u64(w, allocated)?;
                w.write_all(b",\"mtime\":0,\"ext\":\"[aggregate]\",\"files\":")?;
                write_u64(w, files)?;
                w.write_all(b",\"is_aggregate\":true}")?;
            }
            Step::CloseDir { pop_path } => {
                w.write_all(b"]}")?;
                if pop_path && let Some(prev) = path_lens.pop() {
                    path_buf.truncate(prev);
                }
            }
            Step::Open { id, is_root, depth } => {
                let node = tree.node(id);
                let name = tree.name_lossy(id);

                let pop_path = if include_paths && !is_root {
                    let prev = path_buf.len();
                    path_lens.push(prev);
                    if !path_buf.is_empty() && !path_buf.ends_with('/') && !path_buf.ends_with('\\')
                    {
                        path_buf.push(path_sep);
                    }
                    path_buf.push_str(&name);
                    true
                } else {
                    false
                };

                w.write_all(b"{\"name\":")?;
                write_json_str(w, &name)?;

                if include_paths {
                    w.write_all(b",\"path\":")?;
                    write_json_str(w, &path_buf)?;
                }

                if node.is_dir() {
                    w.write_all(b",\"is_dir\":true")?;
                } else {
                    w.write_all(b",\"is_dir\":false")?;
                }

                w.write_all(b",\"size\":")?;
                write_u64(w, node.size)?;
                w.write_all(b",\"allocated\":")?;
                write_u64(w, node.allocated)?;
                w.write_all(b",\"mtime\":")?;
                write_i64(w, node.mtime)?;

                if !node.is_dir() {
                    let ext = extract_extension(&name);
                    w.write_all(b",\"ext\":")?;
                    write_json_str(w, &ext)?;
                }

                let counts = tree.dir_counts(id);
                if counts.files != 0 {
                    w.write_all(b",\"files\":")?;
                    write_u64(w, counts.files)?;
                }
                if counts.dirs != 0 {
                    w.write_all(b",\"dirs\":")?;
                    write_u64(w, counts.dirs)?;
                }
                if node.is_recycle() {
                    w.write_all(b",\"is_recycle\":true")?;
                }
                if node.is_syno_meta() {
                    w.write_all(b",\"is_syno_meta\":true")?;
                }
                if let Some(err) = tree.node_error(id) {
                    w.write_all(b",\"error\":")?;
                    write_json_str(w, err)?;
                }

                if include_extended_meta {
                    if node.mtime_nsec != 0 {
                        w.write_all(b",\"mtime_nsec\":")?;
                        write_u64(w, u64::from(node.mtime_nsec))?;
                    }
                    if node.ino != 0 {
                        w.write_all(b",\"ino\":")?;
                        write_u64(w, node.ino)?;
                    }
                    if let Some(dev) = tree.dev(id) {
                        w.write_all(b",\"dev\":")?;
                        write_u64(w, dev)?;
                    }
                    if node.has_skipped_children() {
                        w.write_all(b",\"has_skipped_children\":true")?;
                    }
                }

                let children = tree.children(id);
                let at_depth_cap = max_depth.is_some_and(|cap| depth >= cap);
                if children.is_empty() {
                    w.write_all(b"}")?;
                    if pop_path && let Some(prev) = path_lens.pop() {
                        path_buf.truncate(prev);
                    }
                } else if at_depth_cap {
                    w.write_all(b",\"truncated\":true}")?;
                    if pop_path && let Some(prev) = path_lens.pop() {
                        path_buf.truncate(prev);
                    }
                } else {
                    w.write_all(b",\"children\":[")?;
                    let limit = if max_children > 0 && children.len() > max_children {
                        max_children
                    } else {
                        children.len()
                    };

                    stack.push(Step::CloseDir { pop_path });

                    if limit < children.len() {
                        let rest = &children[limit..];
                        let mut agg_size = 0u64;
                        let mut agg_alloc = 0u64;
                        let mut agg_files = 0u64;
                        for &cid in rest {
                            let c = tree.node(cid);
                            agg_size = agg_size.saturating_add(c.size);
                            agg_alloc = agg_alloc.saturating_add(c.allocated);
                            if c.is_dir() {
                                agg_files = agg_files.saturating_add(tree.dir_counts(cid).files);
                            } else {
                                agg_files = agg_files.saturating_add(1);
                            }
                        }
                        stack.push(Step::Aggregate {
                            count: rest.len(),
                            size: agg_size,
                            allocated: agg_alloc,
                            files: agg_files,
                        });
                        if limit > 0 {
                            stack.push(Step::Comma);
                        }
                    }

                    for i in (0..limit).rev() {
                        if i + 1 < limit {
                            stack.push(Step::Comma);
                        }
                        stack.push(Step::Open {
                            id: children[i],
                            is_root: false,
                            depth: depth + 1,
                        });
                    }
                }
            }
        }
    }

    Ok(())
}

fn write_u64(w: &mut impl Write, v: u64) -> io::Result<()> {
    write!(w, "{v}")
}

fn write_i64(w: &mut impl Write, v: i64) -> io::Result<()> {
    write!(w, "{v}")
}

fn write_json_str(w: &mut impl Write, s: &str) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    w.write_all(b"\"")?;
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            if b >= 0x20 && b != b'"' && b != b'\\' {
                i += 1;
                continue;
            }
            w.write_all(&bytes[start..i])?;
            match b {
                b'"' => w.write_all(b"\\\"")?,
                b'\\' => w.write_all(b"\\\\")?,
                b'\n' => w.write_all(b"\\n")?,
                b'\r' => w.write_all(b"\\r")?,
                b'\t' => w.write_all(b"\\t")?,
                _ => {
                    let esc = [
                        b'\\',
                        b'u',
                        b'0',
                        b'0',
                        HEX[(b >> 4) as usize],
                        HEX[(b & 0x0f) as usize],
                    ];
                    w.write_all(&esc)?;
                }
            }
            i += 1;
            start = i;
            continue;
        }

        // Escape U+2028 (E2 80 A8) and U+2029 (E2 80 A9) for JS embedding safety.
        if b == 0xE2 && i + 2 < bytes.len() && bytes[i + 1] == 0x80 {
            if bytes[i + 2] == 0xA8 {
                w.write_all(&bytes[start..i])?;
                w.write_all(b"\\u2028")?;
                i += 3;
                start = i;
                continue;
            }
            if bytes[i + 2] == 0xA9 {
                w.write_all(&bytes[start..i])?;
                w.write_all(b"\\u2029")?;
                i += 3;
                start = i;
                continue;
            }
        }
        i += 1;
    }

    w.write_all(&bytes[start..])?;
    w.write_all(b"\"")
}

const MAX_TREE_JSON_DEPTH: usize = 1024;

struct NodeSeed<'a> {
    builder: &'a mut ScanTreeBuilder,
    parent: NodeId,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for NodeSeed<'_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if self.depth > MAX_TREE_JSON_DEPTH {
            return Err(de::Error::custom("tree JSON exceeds maximum nesting depth"));
        }
        deserializer.deserialize_any(NodeVisitor {
            builder: self.builder,
            parent: self.parent,
            depth: self.depth,
        })
    }
}

struct NodeVisitor<'a> {
    builder: &'a mut ScanTreeBuilder,
    parent: NodeId,
    depth: usize,
}

impl<'de> Visitor<'de> for NodeVisitor<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a FileNode JSON object or null")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(())
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let my_id = self.builder.push_placeholder(self.parent);
        let mut name = String::new();
        let mut is_dir = false;
        let mut size = 0u64;
        let mut allocated = 0u64;
        let mut mtime = 0i64;
        let mut mtime_nsec = 0u32;
        let mut ino = 0u64;
        let mut dev: Option<u64> = None;
        let mut files = 0u64;
        let mut dirs = 0u64;
        let mut is_recycle = false;
        let mut is_syno_meta = false;
        let mut has_skipped_children = false;
        let mut error = String::new();

        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "name" => name = map.next_value()?,
                "is_dir" => is_dir = map.next_value()?,
                "size" => size = map.next_value::<i64>()?.max(0) as u64,
                "allocated" => allocated = map.next_value::<i64>()?.max(0) as u64,
                "mtime" => mtime = map.next_value()?,
                "mtime_nsec" => mtime_nsec = map.next_value()?,
                "ino" => ino = map.next_value()?,
                "dev" => dev = Some(map.next_value()?),
                "files" => files = map.next_value::<i64>()?.max(0) as u64,
                "dirs" => dirs = map.next_value::<i64>()?.max(0) as u64,
                "is_recycle" => is_recycle = map.next_value()?,
                "is_syno_meta" => is_syno_meta = map.next_value()?,
                "has_skipped_children" => has_skipped_children = map.next_value()?,
                "error" => error = map.next_value()?,
                "children" => {
                    map.next_value_seed(ChildrenSeed {
                        builder: self.builder,
                        parent: my_id,
                        depth: self.depth + 1,
                    })?;
                }
                _ => {
                    let _ = map.next_value::<de::IgnoredAny>()?;
                }
            }
        }

        let (name_off, name_len) = self.builder.push_name(name.as_bytes());
        let dev_idx = self.builder.intern_device(dev);
        let has_error = !error.is_empty();
        self.builder.nodes[my_id.0 as usize] = ArenaNode::new(
            is_dir,
            size,
            allocated,
            mtime,
            mtime_nsec,
            ino,
            dev_idx,
            name_off,
            name_len,
            self.parent,
            is_recycle,
            is_syno_meta,
            has_skipped_children,
            has_error,
        );
        if is_dir && (files != 0 || dirs != 0) {
            self.builder
                .dir_counts
                .insert(my_id.0, DirCounts { files, dirs });
        }
        if has_error {
            self.builder.errors.insert(my_id.0, error);
        }

        Ok(())
    }
}

struct ChildrenSeed<'a> {
    builder: &'a mut ScanTreeBuilder,
    parent: NodeId,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for ChildrenSeed<'_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_option(ChildrenOptionVisitor {
            builder: self.builder,
            parent: self.parent,
            depth: self.depth,
        })
    }
}

struct ChildrenOptionVisitor<'a> {
    builder: &'a mut ScanTreeBuilder,
    parent: NodeId,
    depth: usize,
}

impl<'de> Visitor<'de> for ChildrenOptionVisitor<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of child FileNode objects or null")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(())
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_seq(ChildrenVisitor {
            builder: self.builder,
            parent: self.parent,
            depth: self.depth,
        })
    }
}

struct ChildrenVisitor<'a> {
    builder: &'a mut ScanTreeBuilder,
    parent: NodeId,
    depth: usize,
}

impl<'de> Visitor<'de> for ChildrenVisitor<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an array of child FileNode objects")
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while seq
            .next_element_seed(NodeSeed {
                builder: self.builder,
                parent: self.parent,
                depth: self.depth,
            })?
            .is_some()
        {}
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BloatReport, ScanSnapshot};
    use crate::tree::{ArenaNode, DirCounts, NodeId, ScanTree};
    use std::collections::HashMap;
    use std::sync::Arc;

    #[test]
    fn write_snapshot_json_escapes_and_folds_aggregate_tail() {
        let mut nodes = vec![ArenaNode::new(
            true,
            0,
            0,
            100,
            0,
            1,
            0,
            0,
            3,
            NodeId::NONE,
            false,
            false,
            false,
            false,
        )];
        let mut names = b"big".to_vec();
        let mut children_ids = Vec::new();
        let mut total_size = 0u64;
        for i in 0..10u64 {
            let name = format!("f{i}.bin");
            let off = names.len() as u32;
            names.extend_from_slice(name.as_bytes());
            let sz = 100 - i;
            total_size += sz;
            let nid = NodeId(nodes.len() as u32);
            nodes.push(ArenaNode::new(
                false,
                sz,
                sz,
                50,
                0,
                10 + i,
                0,
                off,
                name.len() as u16,
                NodeId(0),
                false,
                false,
                false,
                false,
            ));
            children_ids.push(nid);
        }
        nodes[0].size = total_size;
        nodes[0].allocated = total_size;
        nodes[0].set_child_range(0, 10);

        let tree = ScanTree {
            nodes,
            children_ids,
            names,
            devices: vec![1],
            dir_counts: HashMap::from([(0, DirCounts { files: 10, dirs: 0 })]),
            errors: HashMap::new(),
        };

        let snap = ScanSnapshot {
            id: "snap-1".to_string(),
            created_at: "2026-12-03T18:00:00Z".to_string(),
            volume_path: "/volume1".to_string(),
            root_path: "/volume1/big".to_string(),
            total_bytes: total_size,
            total_allocated: total_size,
            total_files: 10,
            total_dirs: 0,
            duration_secs: 0.1,
            recycle_bytes: 0,
            syno_meta_bytes: 0,
            hardlink_saved_bytes: 0,
            cloud_only_files: 0,
            cloud_only_bytes: 0,
            inaccessible_dirs: 0,
            access_errors: Vec::new(),
            extensions: Vec::new(),
            volume_info: None,
            btrfs_info: None,
            bloat_report: BloatReport::default(),
            tree: Arc::new(tree),
        };

        let mut buf = Vec::new();
        write_snapshot_json(&mut buf, &snap, 4, false).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(v["id"], "snap-1");
        assert!(v.get("bloat_report").is_some());
        let kids = v["root"]["children"].as_array().unwrap();
        assert_eq!(kids.len(), 5);
        assert!(kids[0].get("path").is_none());
        let agg = &kids[4];
        assert_eq!(agg["is_aggregate"], true);
        assert_eq!(agg["ext"], "[aggregate]");
        assert_eq!(agg["files"], 6);
        assert_eq!(agg["size"], 561);
    }

    #[test]
    fn write_snapshot_json_escapes_special_characters_and_includes_paths() {
        let tricky = [
            "quote\"name",
            "back\\slash",
            "new\nline",
            "tab\tname",
            "ctl\x01x",
            "日本語.mkv",
            "sep\u{2028}x",
        ];
        let mut builder = ScanTreeBuilder::default();
        let (r_off, r_len) = builder.push_name(b"share");
        builder.nodes.push(ArenaNode::new(
            true,
            tricky.len() as u64,
            tricky.len() as u64,
            0,
            0,
            1,
            0,
            r_off,
            r_len,
            NodeId::NONE,
            false,
            false,
            false,
            false,
        ));
        for (idx, name) in tricky.iter().enumerate() {
            let (off, len) = builder.push_name(name.as_bytes());
            builder.nodes.push(ArenaNode::new(
                false,
                1,
                1,
                0,
                0,
                (idx + 2) as u64,
                0,
                off,
                len,
                NodeId(0),
                false,
                false,
                false,
                false,
            ));
        }
        builder.dir_counts.insert(
            0,
            DirCounts {
                files: tricky.len() as u64,
                dirs: 0,
            },
        );
        let tree = builder.finish();
        let snap = ScanSnapshot {
            id: "esc".to_string(),
            created_at: "2026-12-03T18:00:00Z".to_string(),
            volume_path: "/volume1".to_string(),
            root_path: "/volume1/share".to_string(),
            total_bytes: tricky.len() as u64,
            total_allocated: tricky.len() as u64,
            total_files: tricky.len() as u64,
            total_dirs: 0,
            duration_secs: 0.01,
            recycle_bytes: 0,
            syno_meta_bytes: 0,
            hardlink_saved_bytes: 0,
            cloud_only_files: 0,
            cloud_only_bytes: 0,
            inaccessible_dirs: 0,
            access_errors: Vec::new(),
            extensions: Vec::new(),
            volume_info: None,
            btrfs_info: None,
            bloat_report: BloatReport::default(),
            tree: Arc::new(tree),
        };

        let mut buf = Vec::new();
        write_snapshot_json(&mut buf, &snap, 0, true).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(v["root"]["path"], "/volume1/share");
        let kids = v["root"]["children"].as_array().unwrap();
        assert_eq!(kids.len(), tricky.len());
        for (i, want) in tricky.iter().enumerate() {
            assert_eq!(kids[i]["name"], *want);
            assert_eq!(kids[i]["path"], format!("/volume1/share/{want}"));
        }
    }

    #[test]
    fn tree_gzip_round_trips_and_decodes_v1_json() {
        let legacy_json = br#"{"name":"share","is_dir":true,"size":1024,"allocated":4096,"mtime":1700000000,"files":1,"dirs":1,"children":[{"name":"sub","is_dir":true,"size":1024,"allocated":4096,"mtime":1700000000,"files":1,"is_recycle":true,"children":[{"name":"old.mkv","is_dir":false,"size":1024,"allocated":4096,"mtime":1700000000,"ext":".mkv"}]}]}"#;
        let mut gz = Vec::new();
        {
            let mut enc = GzEncoder::new(&mut gz, Compression::fast());
            enc.write_all(legacy_json).unwrap();
            enc.finish().unwrap();
        }

        let hydrated = read_tree_gzip(gz.as_slice()).unwrap();
        assert_eq!(hydrated.node(hydrated.root_id()).size, 1024);
        let sub_id = hydrated.children(hydrated.root_id())[0];
        assert!(hydrated.node(sub_id).is_recycle());
        let file_id = hydrated.children(sub_id)[0];
        assert_eq!(hydrated.name_lossy(file_id), "old.mkv");

        let mut reencoded = Vec::new();
        write_tree_gzip(&mut reencoded, &hydrated).unwrap();
        let round2 = read_tree_gzip(reencoded.as_slice()).unwrap();
        assert_eq!(round2.len(), hydrated.len());
        assert_eq!(round2.node(round2.root_id()).size, 1024);
    }

    #[test]
    fn tree_gzip_preserves_extended_metadata_fields() {
        let mut builder = ScanTreeBuilder::default();
        let dev_idx = builder.intern_device(Some(42));
        let (r_off, r_len) = builder.push_name(b"root");
        builder.nodes.push(ArenaNode::new(
            true,
            2048,
            4096,
            1_700_000_000,
            123_456_789,
            10,
            dev_idx,
            r_off,
            r_len,
            NodeId::NONE,
            false,
            false,
            true,
            false,
        ));
        let (f_off, f_len) = builder.push_name(b"data.bin");
        builder.nodes.push(ArenaNode::new(
            false,
            2048,
            4096,
            1_700_000_001,
            987_654_321,
            99,
            dev_idx,
            f_off,
            f_len,
            NodeId(0),
            false,
            false,
            false,
            false,
        ));
        builder
            .dir_counts
            .insert(0, DirCounts { files: 1, dirs: 0 });
        let tree = builder.finish();

        let mut gz = Vec::new();
        write_tree_gzip(&mut gz, &tree).unwrap();
        let decoded = read_tree_gzip(gz.as_slice()).unwrap();

        let r = decoded.node(decoded.root_id());
        assert!(r.has_skipped_children());
        assert_eq!(r.mtime_nsec, 123_456_789);
        assert_eq!(decoded.dev(decoded.root_id()), Some(42));

        let f_id = decoded.children(decoded.root_id())[0];
        let f = decoded.node(f_id);
        assert_eq!(f.ino, 99);
        assert_eq!(f.mtime_nsec, 987_654_321);
        assert_eq!(decoded.dev(f_id), Some(42));
    }

    #[test]
    fn tree_gzip_handles_empty_tree_round_trip() {
        let empty = ScanTree::default();
        let mut gz = Vec::new();
        write_tree_gzip(&mut gz, &empty).unwrap();
        let decoded = read_tree_gzip(gz.as_slice()).unwrap();
        assert!(decoded.is_empty());
    }

    #[test]
    fn depth_capped_snapshot_marks_truncated_and_subtree_expands_deep_path() {
        let mut b = ScanTreeBuilder::default();
        let (r_off, r_len) = b.push_name(b"root");
        b.nodes.push(ArenaNode::new(
            true,
            100,
            100,
            0,
            0,
            0,
            u16::MAX,
            r_off,
            r_len,
            NodeId::NONE,
            false,
            false,
            false,
            false,
        ));
        let (a_off, a_len) = b.push_name(b"a");
        b.nodes.push(ArenaNode::new(
            true,
            100,
            100,
            0,
            0,
            1,
            u16::MAX,
            a_off,
            a_len,
            NodeId(0),
            false,
            false,
            false,
            false,
        ));
        let (b_off, b_len) = b.push_name(b"b");
        b.nodes.push(ArenaNode::new(
            true,
            100,
            100,
            0,
            0,
            2,
            u16::MAX,
            b_off,
            b_len,
            NodeId(1),
            false,
            false,
            false,
            false,
        ));
        let (f_off, f_len) = b.push_name(b"deep.bin");
        b.nodes.push(ArenaNode::new(
            false,
            100,
            100,
            0,
            0,
            3,
            u16::MAX,
            f_off,
            f_len,
            NodeId(2),
            false,
            false,
            false,
            false,
        ));
        b.dir_counts.insert(0, DirCounts { files: 1, dirs: 2 });
        b.dir_counts.insert(1, DirCounts { files: 1, dirs: 1 });
        b.dir_counts.insert(2, DirCounts { files: 1, dirs: 0 });
        let tree = b.finish();

        let snap = ScanSnapshot {
            id: "depth-1".to_string(),
            created_at: "2026-12-28T00:00:00Z".to_string(),
            volume_path: "/".to_string(),
            root_path: "/root".to_string(),
            total_bytes: 100,
            total_allocated: 100,
            total_files: 1,
            total_dirs: 2,
            duration_secs: 0.01,
            recycle_bytes: 0,
            syno_meta_bytes: 0,
            hardlink_saved_bytes: 0,
            cloud_only_files: 0,
            cloud_only_bytes: 0,
            inaccessible_dirs: 0,
            access_errors: Vec::new(),
            extensions: Vec::new(),
            volume_info: None,
            btrfs_info: None,
            bloat_report: Default::default(),
            tree: std::sync::Arc::new(tree),
        };

        let mut capped = Vec::new();
        write_snapshot_json_with_depth(&mut capped, &snap, 100, true, Some(1)).unwrap();
        let val: serde_json::Value = serde_json::from_slice(&capped).unwrap();
        assert_eq!(val["root"]["children"][0]["name"], "a");
        assert_eq!(val["root"]["children"][0]["truncated"], true);

        let mut sub = Vec::new();
        assert!(write_subtree_json(&mut sub, &snap, "/root/a", 100, Some(3)).unwrap());
        let sub_val: serde_json::Value = serde_json::from_slice(&sub).unwrap();
        assert_eq!(sub_val["name"], "a");
        assert_eq!(sub_val["children"][0]["children"][0]["name"], "deep.bin");
    }

    #[test]
    fn resolve_path_in_tree_handles_windows_case_insensitivity_and_mixed_separators() {
        let mut b = ScanTreeBuilder::default();
        let (r_off, r_len) = b.push_name(br"C:\");
        b.nodes.push(ArenaNode::new(
            true,
            10,
            10,
            0,
            0,
            0,
            u16::MAX,
            r_off,
            r_len,
            NodeId::NONE,
            false,
            false,
            false,
            false,
        ));
        let (u_off, u_len) = b.push_name(b"Users");
        b.nodes.push(ArenaNode::new(
            true,
            10,
            10,
            0,
            0,
            1,
            u16::MAX,
            u_off,
            u_len,
            NodeId(0),
            false,
            false,
            false,
            false,
        ));
        let (a_off, a_len) = b.push_name(b"Alice");
        b.nodes.push(ArenaNode::new(
            true,
            10,
            10,
            0,
            0,
            2,
            u16::MAX,
            a_off,
            a_len,
            NodeId(1),
            false,
            false,
            false,
            false,
        ));
        let tree = b.finish();

        let (nid, resolved) = resolve_path_in_tree(&tree, r"C:\", r"c:/users/ALICE/").unwrap();
        assert_eq!(nid, NodeId(2));
        assert_eq!(resolved, r"C:\Users\Alice");

        let (root_nid, root_resolved) = resolve_path_in_tree(&tree, r"C:\", r"\\?\c:\").unwrap();
        assert_eq!(root_nid, NodeId(0));
        assert_eq!(root_resolved, r"C:\");
    }

    #[test]
    fn tree_gzip_accepts_null_children_field() {
        let json_with_null_children =
            br#"{"name":"empty","is_dir":true,"size":0,"allocated":0,"mtime":0,"children":null}"#;
        let mut gz = Vec::new();
        {
            let mut enc = GzEncoder::new(&mut gz, Compression::fast());
            enc.write_all(json_with_null_children).unwrap();
            enc.finish().unwrap();
        }
        let tree = read_tree_gzip(gz.as_slice()).unwrap();
        assert_eq!(tree.len(), 1);
        assert_eq!(tree.name_lossy(tree.root_id()), "empty");
        assert!(tree.children(tree.root_id()).is_empty());
    }

    #[test]
    fn dst1_codec_writes_magic_round_trips_deep_tree_and_rejects_corrupt_headers() {
        // Build a 1,500-level deep tree (exceeds MAX_TREE_JSON_DEPTH = 1024) with errors & raw bytes.
        let mut b = ScanTreeBuilder::default();
        let dev_idx = b.intern_device(Some(999));
        let mut parent = NodeId::NONE;
        for depth in 0..1500u32 {
            let name = if depth == 1499 {
                b"leaf_\xff.bin".as_slice()
            } else {
                b"d".as_slice()
            };
            let (off, len) = b.push_name(name);
            let is_dir = depth < 1499;
            let nid = NodeId(b.nodes.len() as u32);
            b.nodes.push(ArenaNode::new(
                is_dir,
                512,
                4096,
                1_700_000_000 + i64::from(depth),
                42,
                u64::from(depth + 1),
                dev_idx,
                off,
                len,
                parent,
                depth == 1,
                depth == 2,
                depth == 0,
                depth == 3,
            ));
            if is_dir {
                b.dir_counts.insert(
                    nid.0,
                    DirCounts {
                        files: 1,
                        dirs: u64::from(1498 - depth),
                    },
                );
            }
            if depth == 3 {
                b.errors.insert(nid.0, "permission denied".to_string());
            }
            parent = nid;
        }
        let tree = b.finish();

        let mut gz = Vec::new();
        write_tree_gzip(&mut gz, &tree).unwrap();

        // Confirm DST1 magic prefix inside gzip stream.
        let mut raw = Vec::new();
        GzDecoder::new(gz.as_slice()).read_to_end(&mut raw).unwrap();
        assert_eq!(&raw[..4], b"DST1");

        let decoded = read_tree_gzip(gz.as_slice()).unwrap();
        assert_eq!(decoded.len(), 1500);
        assert_eq!(decoded.name_bytes(NodeId(1499)), b"leaf_\xff.bin");
        assert!(decoded.node(NodeId(1)).is_recycle());
        assert!(decoded.node(NodeId(2)).is_syno_meta());
        assert!(decoded.node(NodeId(0)).has_skipped_children());
        assert!(decoded.node(NodeId(3)).has_error());
        assert_eq!(decoded.node_error(NodeId(3)), Some("permission denied"));
        assert_eq!(decoded.dev(NodeId(1499)), Some(999));

        // Corrupt/truncated header claiming huge counts must fail cleanly without OOM.
        let mut bad_hdr = [0u8; 32];
        bad_hdr[0..4].copy_from_slice(b"DST1");
        bad_hdr[4..6].copy_from_slice(&1u16.to_le_bytes());
        bad_hdr[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut bad_gz = Vec::new();
        {
            let mut enc = GzEncoder::new(&mut bad_gz, Compression::fast());
            enc.write_all(&bad_hdr).unwrap();
            enc.finish().unwrap();
        }
        assert!(read_tree_gzip(bad_gz.as_slice()).is_err());
    }
}
