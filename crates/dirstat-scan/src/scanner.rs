use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use crate::bloat::{
    BloatAccumulator, classify_space_category_in_tree, is_dsm_system_or_bloat_dir,
    is_known_dsm_internal_dir, is_traversable_system_cache_root,
};
use crate::models::{
    AccessError, BloatCategory, ExtensionStat, LiveProgressEntry, ScanOptions, ScanPhase,
    ScanProgress, ScanSnapshot, new_uuid_v4, now_rfc3339, now_unix_secs,
};
use crate::platform::{PlatformOps, is_cloud_placeholder_meta};
use crate::product::ProductKind;
use crate::tree::{
    ArenaNode, DirCounts, NodeId, ScanTree, ScanTreeBuilder, extract_extension, join_display_path,
};
use crate::volumes::{extract_volume_root, get_volume_capacity, inspect_btrfs, lexical_clean};

const MAX_ACCESS_ERRORS: usize = 100;
const MAX_SNAPSHOT_BLOAT_FILES: usize = 250_000;
const MAX_SNAPSHOT_FIEMAP_CALLS: usize = 4_096;

const LIVE_MAX_BRANCHES: usize = 512;
const LIVE_MAX_SUBS_PER_BRANCH: usize = 96;
const LIVE_GLOBAL_SUB_BUDGET: usize = 512;
const LIVE_TOP_BRANCHES: usize = 32;
const LIVE_TOP_SUBS: usize = 8;
const LIVE_BRANCH_NONE: u32 = u32::MAX;
const LIVE_SUB_NONE: u16 = u16::MAX;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanEstimate {
    pub estimated_bytes: u64,
    pub estimated_allocated: u64,
    pub estimate_source: Option<&'static str>,
    pub volume_used_bytes: u64,
}

#[derive(Debug)]
pub enum ScanError {
    PathNotFound(PathBuf),
    NotADirectory(PathBuf),
    AlreadyInProgress,
    Cancelled,
    Io(io::Error),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PathNotFound(p) => write!(f, "target path does not exist: {}", p.display()),
            Self::NotADirectory(p) => write!(f, "target path is not a directory: {}", p.display()),
            Self::AlreadyInProgress => write!(f, "a scan is already in progress"),
            Self::Cancelled => write!(f, "scan cancelled by user"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
        }
    }
}

impl std::error::Error for ScanError {}

impl From<io::Error> for ScanError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[repr(align(128))]
struct LiveSubSlot {
    name: String,
    path: String,
    is_dir: bool,
    bytes: AtomicU64,
    allocated: AtomicU64,
    files: AtomicU64,
}

#[repr(align(128))]
struct LiveBranchSlot {
    name: String,
    path: String,
    is_dir: bool,
    bytes: AtomicU64,
    allocated: AtomicU64,
    files: AtomicU64,
    dirs: AtomicU64,
    active_workers: AtomicU32,
    children: OnceLock<Vec<LiveSubSlot>>,
}

#[derive(Default)]
struct LiveTracker {
    branches: OnceLock<Vec<LiveBranchSlot>>,
    sub_budget: AtomicUsize,
}

impl LiveTracker {
    fn reserve_sub_budget(&self, want: usize) -> usize {
        let want = want.min(LIVE_MAX_SUBS_PER_BRANCH);
        if want == 0 {
            return 0;
        }
        let mut cur = self.sub_budget.load(Ordering::Relaxed);
        loop {
            let avail = LIVE_GLOBAL_SUB_BUDGET.saturating_sub(cur);
            let take = want.min(avail);
            if take == 0 {
                return 0;
            }
            match self.sub_budget.compare_exchange_weak(
                cur,
                cur + take,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return take,
                Err(next) => cur = next,
            }
        }
    }

    fn snapshot(&self) -> Vec<LiveProgressEntry> {
        let Some(branches) = self.branches.get() else {
            return Vec::new();
        };
        let include_all_children = branches.len() <= 16;
        let mut indexed: Vec<(usize, u64, u64, u64, u32)> = branches
            .iter()
            .enumerate()
            .map(|(idx, b)| {
                (
                    idx,
                    b.bytes.load(Ordering::Relaxed),
                    b.allocated.load(Ordering::Relaxed),
                    b.files.load(Ordering::Relaxed),
                    b.active_workers.load(Ordering::Relaxed),
                )
            })
            .collect();
        indexed.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| branches[a.0].name.cmp(&branches[b.0].name))
        });
        indexed.truncate(LIVE_TOP_BRANCHES);

        let mut out = Vec::with_capacity(indexed.len());
        for (rank, (idx, bytes, allocated, files, active_workers)) in
            indexed.into_iter().enumerate()
        {
            let slot = &branches[idx];
            let children = if (include_all_children || rank < 6)
                && let Some(subs) = slot.children.get()
            {
                let mut sub_entries: Vec<LiveProgressEntry> = subs
                    .iter()
                    .map(|s| LiveProgressEntry {
                        name: s.name.clone(),
                        path: s.path.clone(),
                        is_dir: s.is_dir,
                        bytes: s.bytes.load(Ordering::Relaxed),
                        allocated: s.allocated.load(Ordering::Relaxed),
                        files: s.files.load(Ordering::Relaxed),
                        active_workers: 0,
                        children: Vec::new(),
                    })
                    .collect();
                sub_entries.sort_by(|a, b| {
                    b.bytes
                        .cmp(&a.bytes)
                        .then_with(|| b.files.cmp(&a.files))
                        .then_with(|| a.name.cmp(&b.name))
                });
                sub_entries.truncate(LIVE_TOP_SUBS);
                sub_entries
            } else {
                Vec::new()
            };

            out.push(LiveProgressEntry {
                name: slot.name.clone(),
                path: slot.path.clone(),
                is_dir: slot.is_dir,
                bytes,
                allocated,
                files,
                active_workers,
                children,
            });
        }
        out
    }
}

#[derive(Default)]
struct ScannerState {
    active: bool,
    start_time: Option<Instant>,
    elapsed_seconds: f64,
    last_error: String,
    latest_result: Option<ScanSnapshot>,
    root_path: String,
    estimated_bytes: u64,
    estimated_allocated: u64,
    estimate_source: Option<String>,
    volume_used_bytes: u64,
    current_path: String,
    cancel_flag: Option<Arc<AtomicBool>>,
    work_queue: Option<Arc<WorkQueue>>,
    live_tracker: Option<Arc<LiveTracker>>,
}

pub struct Scanner {
    platform: Arc<dyn PlatformOps>,
    state: Mutex<ScannerState>,
    phase: AtomicU8,
    scanned_files: AtomicU64,
    scanned_dirs: AtomicU64,
    scanned_bytes: AtomicU64,
    scanned_allocated: AtomicU64,
    tx: broadcast::Sender<ScanProgress>,
}

impl Scanner {
    pub fn new(platform: Arc<dyn PlatformOps>) -> Self {
        let (tx, _) = broadcast::channel(64);
        Self {
            platform,
            state: Mutex::new(ScannerState::default()),
            phase: AtomicU8::new(ScanPhase::Idle.as_u8()),
            scanned_files: AtomicU64::new(0),
            scanned_dirs: AtomicU64::new(0),
            scanned_bytes: AtomicU64::new(0),
            scanned_allocated: AtomicU64::new(0),
            tx,
        }
    }

    pub fn is_active(&self) -> bool {
        self.state.lock().expect("scanner lock poisoned").active
    }

    pub fn cancel(&self) {
        let (flag, queue) = {
            let guard = self.state.lock().expect("scanner lock poisoned");
            if guard.active {
                (guard.cancel_flag.clone(), guard.work_queue.clone())
            } else {
                (None, None)
            }
        };
        if let Some(flag) = flag {
            flag.store(true, Ordering::Release);
        }
        if let Some(queue) = queue {
            queue.wake_all();
        }
    }

    pub fn status(&self) -> ScanProgress {
        let (
            active,
            current_path,
            elapsed,
            error,
            has_result,
            snapshot_id,
            estimated_bytes,
            root_path,
            estimated_allocated,
            estimate_source,
            volume_used_bytes,
            live_tracker,
        ) = {
            let guard = self.state.lock().expect("scanner lock poisoned");
            let elapsed = if guard.active {
                guard
                    .start_time
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(0.0)
            } else {
                guard.elapsed_seconds
            };
            let snapshot_id = guard
                .latest_result
                .as_ref()
                .map(|s| s.id.clone())
                .unwrap_or_default();
            (
                guard.active,
                guard.current_path.clone(),
                elapsed,
                guard.last_error.clone(),
                guard.latest_result.is_some(),
                snapshot_id,
                guard.estimated_bytes,
                guard.root_path.clone(),
                guard.estimated_allocated,
                guard.estimate_source.clone(),
                guard.volume_used_bytes,
                guard.live_tracker.clone(),
            )
        };

        let files = self.scanned_files.load(Ordering::Relaxed);
        let rate = if elapsed > 0.0 {
            (files as f64 / elapsed) as u64
        } else {
            0
        };
        let live_entries = live_tracker
            .as_ref()
            .map(|lt| lt.snapshot())
            .unwrap_or_default();

        ScanProgress {
            active,
            current_path,
            scanned_files: files,
            scanned_dirs: self.scanned_dirs.load(Ordering::Relaxed),
            scanned_bytes: self.scanned_bytes.load(Ordering::Relaxed),
            elapsed_seconds: elapsed,
            scan_rate: rate,
            error,
            has_result,
            snapshot_id,
            estimated_bytes,
            phase: ScanPhase::from_u8(self.phase.load(Ordering::Acquire)),
            root_path,
            scanned_allocated: self.scanned_allocated.load(Ordering::Relaxed),
            estimated_allocated,
            estimate_source,
            volume_used_bytes,
            live_entries,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ScanProgress> {
        self.tx.subscribe()
    }

    pub fn latest_result(&self) -> Option<ScanSnapshot> {
        self.state
            .lock()
            .expect("scanner lock poisoned")
            .latest_result
            .clone()
    }

    pub fn set_latest_result(&self, snap: ScanSnapshot) {
        {
            let mut guard = self.state.lock().expect("scanner lock poisoned");
            guard.latest_result = Some(snap);
        }
        let _ = self.tx.send(self.status());
    }

    pub fn cache_latest_result(&self, snap: ScanSnapshot) {
        let mut guard = self.state.lock().expect("scanner lock poisoned");
        if guard.latest_result.is_none() {
            guard.latest_result = Some(snap);
        }
    }

    pub fn forget_latest_if_id(&self, id: &str) {
        let mut guard = self.state.lock().expect("scanner lock poisoned");
        if guard.latest_result.as_ref().is_some_and(|s| s.id == id) {
            guard.latest_result = None;
        }
    }

    pub fn scan_path(&self, root: &Path, opts: ScanOptions) -> Result<ScanSnapshot, ScanError> {
        self.scan_path_with_hook(root, opts, |_| {})
    }

    pub fn scan_path_with_hook<F>(
        &self,
        root: &Path,
        opts: ScanOptions,
        on_complete: F,
    ) -> Result<ScanSnapshot, ScanError>
    where
        F: FnOnce(&mut ScanSnapshot),
    {
        let estimate = ScanEstimate {
            estimated_bytes: opts.estimated_bytes,
            ..Default::default()
        };
        self.scan_path_with_estimate_and_hook(root, opts, estimate, on_complete)
    }

    pub fn start_scan<F>(
        &self,
        root: &Path,
        opts: ScanOptions,
        on_complete: F,
    ) -> Result<ScanSnapshot, ScanError>
    where
        F: FnOnce(&mut ScanSnapshot),
    {
        let estimate = ScanEstimate {
            estimated_bytes: opts.estimated_bytes,
            ..Default::default()
        };
        self.start_scan_with_estimate(root, opts, estimate, on_complete)
    }

    pub fn start_scan_with_estimate<F>(
        &self,
        root: &Path,
        opts: ScanOptions,
        estimate: ScanEstimate,
        on_complete: F,
    ) -> Result<ScanSnapshot, ScanError>
    where
        F: FnOnce(&mut ScanSnapshot),
    {
        self.scan_path_with_estimate_and_hook(root, opts, estimate, on_complete)
    }

    pub fn scan_path_with_estimate_and_hook<F>(
        &self,
        root: &Path,
        opts: ScanOptions,
        estimate: ScanEstimate,
        on_complete: F,
    ) -> Result<ScanSnapshot, ScanError>
    where
        F: FnOnce(&mut ScanSnapshot),
    {
        let abs_path = clean_abs_path(root)?;
        if is_virtual_system_root(&abs_path) {
            return Err(ScanError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to scan virtual system filesystem: {}",
                    abs_path.display()
                ),
            )));
        }
        let root_meta = match fs::metadata(crate::platform::to_extended_win_path(&abs_path)) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(ScanError::PathNotFound(abs_path));
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                return Err(ScanError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("permission denied accessing {}: {e}", abs_path.display()),
                )));
            }
            Err(e) => return Err(ScanError::Io(e)),
        };
        if !root_meta.is_dir() {
            return Err(ScanError::NotADirectory(abs_path));
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let live_tracker = Arc::new(LiveTracker::default());
        let start_time = Instant::now();
        let root_path_display = abs_path.to_string_lossy().into_owned();
        let effective_estimated_bytes = if estimate.estimated_bytes > 0 {
            estimate.estimated_bytes
        } else {
            opts.estimated_bytes
        };

        {
            let mut guard = self.state.lock().expect("scanner lock poisoned");
            if guard.active {
                return Err(ScanError::AlreadyInProgress);
            }
            guard.active = true;
            guard.start_time = Some(start_time);
            guard.elapsed_seconds = 0.0;
            guard.last_error.clear();
            guard.root_path = root_path_display.clone();
            guard.estimated_bytes = effective_estimated_bytes;
            guard.estimated_allocated = estimate.estimated_allocated;
            guard.estimate_source = estimate.estimate_source.map(str::to_string);
            guard.volume_used_bytes = estimate.volume_used_bytes;
            guard.current_path = root_path_display;
            guard.cancel_flag = Some(Arc::clone(&cancel_flag));
            guard.work_queue = None;
            guard.live_tracker = Some(Arc::clone(&live_tracker));
        }
        self.scanned_files.store(0, Ordering::Relaxed);
        self.scanned_dirs.store(0, Ordering::Relaxed);
        self.scanned_bytes.store(0, Ordering::Relaxed);
        self.scanned_allocated.store(0, Ordering::Relaxed);
        self.set_phase(ScanPhase::Scanning);

        let mut active_guard = ActiveResetGuard {
            scanner: self,
            disarmed: false,
        };

        let root_dev = meta_dev(&root_meta);
        let root_ino = meta_ino(&root_meta);
        let (root_mtime, root_mtime_nsec) = meta_mtime(&root_meta);
        let mounts = self.platform.mount_points();
        let excluder = ExcludeMatcher::compile(&opts.exclude_patterns);

        let is_rotational = self
            .platform
            .pool_for_dev(root_dev, &abs_path)
            .is_rotational;
        let num_workers = if is_rotational {
            2
        } else {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(4, 16)
        };

        let mut worker_arenas: Vec<WorkerArena> =
            (0..num_workers).map(|_| WorkerArena::default()).collect();

        // Seed worker 0 node 0 with the root directory (preserving "C:\" on Windows drives).
        let root_name_str = abs_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                let s = abs_path.to_string_lossy().into_owned();
                if s.is_empty() { "/".to_string() } else { s }
            });
        let root_name_bytes = abs_path.file_name().map(os_str_bytes).unwrap_or_else(|| {
            let raw = os_str_bytes(abs_path.as_os_str());
            if raw.is_empty() { b"/".to_vec() } else { raw }
        });
        let root_is_recycle = is_recycle_dir_name(&root_name_str);
        let root_is_syno_meta = root_name_str == "@eaDir" || root_name_str == "@syno_ea";
        let root_in_dsm = is_dsm_system_or_bloat_dir(&root_name_str);

        let root_off = worker_arenas[0].push_name(&root_name_bytes);
        let root_dev_idx = worker_arenas[0].intern_dev(root_dev);
        worker_arenas[0].nodes.push(RawNode::new(
            u16::MAX,
            u32::MAX,
            0,
            0,
            root_mtime,
            root_mtime_nsec,
            root_ino,
            root_dev_idx,
            root_off.0,
            root_off.1,
            true,
            root_is_recycle,
            root_is_syno_meta,
            false,
            false,
        ));

        let work_queue = Arc::new(WorkQueue::new(WorkItem {
            path: abs_path.clone(),
            worker_id: 0,
            local_idx: 0,
            in_dsm_or_bloat: root_in_dsm,
            branch_idx: LIVE_BRANCH_NONE,
            sub_idx: LIVE_SUB_NONE,
            depth: 0,
        }));
        {
            let mut guard = self.state.lock().expect("scanner lock poisoned");
            guard.work_queue = Some(Arc::clone(&work_queue));
        }

        let seen_inodes: [Mutex<HashSet<(u64, u64)>>; 16] =
            std::array::from_fn(|_| Mutex::new(HashSet::new()));
        let visited_dirs: [Mutex<HashSet<(u64, u64)>>; 16] =
            std::array::from_fn(|_| Mutex::new(HashSet::new()));
        if root_ino != 0 {
            let stripe = ((root_ino.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ root_dev) as usize) & 15;
            visited_dirs[stripe]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((root_dev, root_ino));
        }
        let skip_visited_dirs = cfg!(any(target_os = "macos", windows)) && opts.one_filesystem;
        let hardlink_saved_bytes = AtomicU64::new(0);
        let stale_cutoff = if opts.stale_access_days > 0 {
            Some(now_unix_secs().saturating_sub(i64::from(opts.stale_access_days) * 86_400))
        } else {
            None
        };

        let root_is_slash = abs_path == Path::new("/");
        let root_is_macos_data = abs_path == Path::new("/System/Volumes/Data");

        let ticker_stop = TickerStop::new();
        let ctx = TraverseCtx {
            opts: &opts,
            root_dev,
            root_is_slash,
            root_is_macos_data,
            skip_visited_dirs,
            mounts: &mounts,
            excluder: &excluder,
            cancel_flag: &cancel_flag,
            seen_inodes: &seen_inodes,
            visited_dirs: &visited_dirs,
            hardlink_saved_bytes: &hardlink_saved_bytes,
            stale_cutoff,
            scanner: self,
            live: &live_tracker,
        };

        let scan_result: Result<ScanSnapshot, ScanError> = std::thread::scope(|scope| {
            let stop_ref = &ticker_stop;
            let cancel_ref = &cancel_flag;
            scope.spawn(move || {
                while !stop_ref.wait_timeout(Duration::from_millis(100)) {
                    if cancel_ref.load(Ordering::Relaxed) {
                        break;
                    }
                    let _ = self.tx.send(self.status());
                }
            });
            let _ticker_guard = TickerStopGuard(&ticker_stop);

            std::thread::scope(|worker_scope| {
                let mut handles = Vec::with_capacity(num_workers);
                for (worker_idx, arena) in worker_arenas.iter_mut().enumerate() {
                    let q = work_queue.as_ref();
                    let c = &ctx;
                    handles.push(worker_scope.spawn(move || {
                        run_worker(worker_idx as u16, arena, q, c);
                    }));
                }
                for h in handles {
                    let _ = h.join();
                }
            });

            if cancel_flag.load(Ordering::Acquire) {
                return Err(ScanError::Cancelled);
            }

            self.set_phase(ScanPhase::Merging);

            let mut stale_bytes = 0u64;
            let mut stale_files = 0u64;
            let mut cloud_only_files = 0u64;
            let mut cloud_only_bytes = 0u64;
            let mut snapshot_bloat_roots = Vec::new();
            for arena in &mut worker_arenas {
                stale_bytes = stale_bytes.saturating_add(arena.stale_bytes);
                stale_files = stale_files.saturating_add(arena.stale_files);
                cloud_only_files = cloud_only_files.saturating_add(arena.cloud_only_files);
                cloud_only_bytes = cloud_only_bytes.saturating_add(arena.cloud_only_bytes);
                snapshot_bloat_roots.append(&mut arena.snapshot_roots);
            }

            let Some((mut tree, inaccessible_dirs, access_errors)) =
                merge_worker_arenas(worker_arenas, &cancel_flag)
            else {
                return Err(ScanError::Cancelled);
            };

            let root_path_str = abs_path.to_string_lossy().into_owned();
            let Some((ext_stats, mut bloat_acc, recycle_bytes, syno_meta_bytes)) =
                aggregate_and_sort(
                    &mut tree,
                    &root_path_str,
                    opts.scan_dsm_internals,
                    opts.product,
                    &cancel_flag,
                )
            else {
                return Err(ScanError::Cancelled);
            };

            if opts.product == ProductKind::SynDirStat
                && opts.skip_snapshots
                && opts.scan_dsm_internals
                && !snapshot_bloat_roots.is_empty()
            {
                collect_snapshot_bloat(
                    &snapshot_bloat_roots,
                    self.platform.as_ref(),
                    &opts,
                    &mounts,
                    root_dev,
                    &cancel_flag,
                    &mut bloat_acc,
                );
                if cancel_flag.load(Ordering::Acquire) {
                    return Err(ScanError::Cancelled);
                }
            }

            let bloat_report = bloat_acc.finish(stale_bytes, stale_files, opts.stale_access_days);

            let root_node = tree.node(tree.root_id());
            let root_counts = tree.dir_counts(tree.root_id());
            let total_bytes = root_node.size;
            let total_allocated = root_node.allocated;
            let total_files = root_counts.files;
            let total_dirs = root_counts.dirs;

            let mut extensions: Vec<ExtensionStat> = ext_stats
                .into_iter()
                .map(|(ext, mut st)| {
                    if total_bytes > 0 {
                        st.percentage = (st.size as f64 / total_bytes as f64) * 100.0;
                    }
                    ExtensionStat { ext, ..st }
                })
                .collect();
            extensions.sort_by(|a, b| {
                b.size
                    .cmp(&a.size)
                    .then_with(|| b.count.cmp(&a.count))
                    .then_with(|| a.ext.cmp(&b.ext))
            });

            let vol_info = get_volume_capacity(&abs_path, self.platform.as_ref());
            let btrfs_info = inspect_btrfs(
                &abs_path,
                Some(&vol_info),
                total_allocated,
                self.platform.as_ref(),
            );
            let duration_secs = start_time.elapsed().as_secs_f64();

            let mut snapshot = ScanSnapshot {
                id: new_uuid_v4(),
                created_at: now_rfc3339(),
                volume_path: extract_volume_root(&abs_path),
                root_path: root_path_str,
                total_bytes,
                total_allocated,
                total_files,
                total_dirs,
                duration_secs,
                recycle_bytes,
                syno_meta_bytes,
                hardlink_saved_bytes: hardlink_saved_bytes.load(Ordering::Relaxed),
                cloud_only_files,
                cloud_only_bytes,
                inaccessible_dirs,
                access_errors,
                extensions,
                volume_info: Some(vol_info),
                btrfs_info: Some(btrfs_info),
                bloat_report,
                tree: Arc::new(tree),
            };

            self.set_phase(ScanPhase::Saving);
            on_complete(&mut snapshot);
            Ok(snapshot)
        });

        let snapshot = match scan_result {
            Ok(snap) => snap,
            Err(err) => {
                active_guard.disarm();
                self.finish_failed(err.to_string());
                return Err(err);
            }
        };

        {
            let mut guard = self.state.lock().expect("scanner lock poisoned");
            guard.active = false;
            guard.elapsed_seconds = snapshot.duration_secs;
            guard.cancel_flag = None;
            guard.work_queue = None;
            guard.live_tracker = None;
            guard.latest_result = Some(snapshot.clone());
        }
        self.set_phase(ScanPhase::Idle);
        active_guard.disarm();

        Ok(snapshot)
    }

    fn set_phase(&self, phase: ScanPhase) {
        self.phase.store(phase.as_u8(), Ordering::Release);
        let _ = self.tx.send(self.status());
    }

    fn set_current_path(&self, path: &str) {
        if let Ok(mut guard) = self.state.try_lock() {
            guard.current_path.clear();
            guard.current_path.push_str(path);
        }
    }

    fn finish_failed(&self, err_msg: String) {
        {
            let mut guard = self.state.lock().expect("scanner lock poisoned");
            guard.active = false;
            guard.elapsed_seconds = guard
                .start_time
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0);
            guard.cancel_flag = None;
            guard.work_queue = None;
            guard.live_tracker = None;
            guard.last_error = err_msg;
        }
        self.set_phase(ScanPhase::Idle);
    }
}

struct ActiveResetGuard<'a> {
    scanner: &'a Scanner,
    disarmed: bool,
}

impl ActiveResetGuard<'_> {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for ActiveResetGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            self.scanner.finish_failed(String::new());
        }
    }
}

struct TickerStop {
    flag: Mutex<bool>,
    cvar: Condvar,
}

impl TickerStop {
    fn new() -> Self {
        Self {
            flag: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }

    fn signal(&self) {
        let mut guard = self.flag.lock().expect("ticker lock poisoned");
        *guard = true;
        self.cvar.notify_all();
    }

    fn wait_timeout(&self, dur: Duration) -> bool {
        let guard = self.flag.lock().expect("ticker lock poisoned");
        if *guard {
            return true;
        }
        let (guard, _) = self
            .cvar
            .wait_timeout(guard, dur)
            .expect("ticker lock poisoned");
        *guard
    }
}

struct TickerStopGuard<'a>(&'a TickerStop);

impl Drop for TickerStopGuard<'_> {
    fn drop(&mut self) {
        self.0.signal();
    }
}

struct WorkItemGuard<'a> {
    queue: &'a WorkQueue,
    completed: bool,
}

impl<'a> WorkItemGuard<'a> {
    fn new(queue: &'a WorkQueue) -> Self {
        Self {
            queue,
            completed: false,
        }
    }

    fn complete(mut self) {
        self.completed = true;
        self.queue.complete_one();
    }
}

impl Drop for WorkItemGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.queue.complete_one();
            self.queue.wake_all();
        }
    }
}

struct WorkItem {
    path: PathBuf,
    worker_id: u16,
    local_idx: u32,
    in_dsm_or_bloat: bool,
    branch_idx: u32,
    sub_idx: u16,
    depth: u8,
}

struct WorkQueueState {
    items: VecDeque<WorkItem>,
    in_flight: usize,
}

struct WorkQueue {
    state: Mutex<WorkQueueState>,
    cvar: Condvar,
}

impl WorkQueue {
    fn new(initial: WorkItem) -> Self {
        let mut items = VecDeque::new();
        items.push_back(initial);
        Self {
            state: Mutex::new(WorkQueueState {
                items,
                in_flight: 1,
            }),
            cvar: Condvar::new(),
        }
    }

    fn pop(&self, cancel: &AtomicBool) -> Option<WorkItem> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.load(Ordering::Acquire) {
                return None;
            }
            if let Some(item) = guard.items.pop_back() {
                return Some(item);
            }
            if guard.in_flight == 0 {
                return None;
            }
            guard = self.cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn push_batch(&self, batch: Vec<WorkItem>) {
        let count = batch.len();
        if count == 0 {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.in_flight += count;
        for item in batch {
            guard.items.push_back(item);
        }
        if count == 1 {
            self.cvar.notify_one();
        } else {
            self.cvar.notify_all();
        }
    }

    fn complete_one(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.in_flight = guard.in_flight.saturating_sub(1);
        if guard.in_flight == 0 {
            self.cvar.notify_all();
        }
    }

    fn wake_all(&self) {
        let _guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.cvar.notify_all();
    }
}

const RAW_FLAG_IS_DIR: u8 = 1 << 0;
const RAW_FLAG_IS_RECYCLE: u8 = 1 << 1;
const RAW_FLAG_IS_SYNO_META: u8 = 1 << 2;
const RAW_FLAG_HAS_SKIPPED_CHILDREN: u8 = 1 << 3;
const RAW_FLAG_HAS_ERROR: u8 = 1 << 4;

struct RawNode {
    size: u64,
    allocated: u64,
    mtime: i64,
    ino: u64,
    parent_local: u32,
    mtime_nsec: u32,
    name_off: u32,
    parent_worker: u16,
    name_len: u16,
    dev_idx: u16,
    flags: u8,
}

const _: () = assert!(std::mem::size_of::<RawNode>() <= 56);

impl RawNode {
    #[allow(clippy::too_many_arguments)]
    fn new(
        parent_worker: u16,
        parent_local: u32,
        size: u64,
        allocated: u64,
        mtime: i64,
        mtime_nsec: u32,
        ino: u64,
        dev_idx: u16,
        name_off: u32,
        name_len: u16,
        is_dir: bool,
        is_recycle: bool,
        is_syno_meta: bool,
        has_skipped_children: bool,
        has_error: bool,
    ) -> Self {
        let mut flags = 0u8;
        if is_dir {
            flags |= RAW_FLAG_IS_DIR;
        }
        if is_recycle {
            flags |= RAW_FLAG_IS_RECYCLE;
        }
        if is_syno_meta {
            flags |= RAW_FLAG_IS_SYNO_META;
        }
        if has_skipped_children {
            flags |= RAW_FLAG_HAS_SKIPPED_CHILDREN;
        }
        if has_error {
            flags |= RAW_FLAG_HAS_ERROR;
        }
        Self {
            size,
            allocated,
            mtime,
            ino,
            parent_local,
            mtime_nsec,
            name_off,
            parent_worker,
            name_len,
            dev_idx,
            flags,
        }
    }

    fn is_dir(&self) -> bool {
        (self.flags & RAW_FLAG_IS_DIR) != 0
    }

    fn is_recycle(&self) -> bool {
        (self.flags & RAW_FLAG_IS_RECYCLE) != 0
    }

    fn is_syno_meta(&self) -> bool {
        (self.flags & RAW_FLAG_IS_SYNO_META) != 0
    }

    fn has_skipped_children(&self) -> bool {
        (self.flags & RAW_FLAG_HAS_SKIPPED_CHILDREN) != 0
    }

    fn has_error(&self) -> bool {
        (self.flags & RAW_FLAG_HAS_ERROR) != 0
    }
}

#[derive(Default)]
struct WorkerArena {
    nodes: Vec<RawNode>,
    names: Vec<u8>,
    devs: Vec<u64>,
    skipped_dirs: Vec<(u16, u32)>,
    dir_errors: Vec<(u16, u32, String, String)>,
    snapshot_roots: Vec<PathBuf>,
    stale_bytes: u64,
    stale_files: u64,
    cloud_only_files: u64,
    cloud_only_bytes: u64,
}

impl WorkerArena {
    fn push_name(&mut self, bytes: &[u8]) -> (u32, u16) {
        let clamped = bytes.len().min(u16::MAX as usize);
        let off = self.names.len() as u32;
        self.names.extend_from_slice(&bytes[..clamped]);
        (off, clamped as u16)
    }

    fn intern_dev(&mut self, dev: u64) -> u16 {
        if let Some(pos) = self.devs.iter().position(|&d| d == dev) {
            return pos as u16;
        }
        if self.devs.len() >= u16::MAX as usize {
            return u16::MAX;
        }
        let idx = self.devs.len() as u16;
        self.devs.push(dev);
        idx
    }
}

struct TraverseCtx<'a> {
    opts: &'a ScanOptions,
    root_dev: u64,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    root_is_slash: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    root_is_macos_data: bool,
    skip_visited_dirs: bool,
    mounts: &'a HashSet<PathBuf>,
    excluder: &'a ExcludeMatcher,
    cancel_flag: &'a AtomicBool,
    seen_inodes: &'a [Mutex<HashSet<(u64, u64)>>; 16],
    visited_dirs: &'a [Mutex<HashSet<(u64, u64)>>; 16],
    hardlink_saved_bytes: &'a AtomicU64,
    stale_cutoff: Option<i64>,
    scanner: &'a Scanner,
    live: &'a LiveTracker,
}

impl TraverseCtx<'_> {
    fn mark_dir_visited(&self, dev: u64, ino: u64) -> bool {
        if self.skip_visited_dirs || ino == 0 {
            return true;
        }
        let stripe = ((ino.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ dev) as usize) & 15;
        self.visited_dirs[stripe]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((dev, ino))
    }
}

#[derive(Clone, Copy)]
struct LiveDirectFile {
    name_off: u32,
    name_len: u16,
    bytes: u64,
    allocated: u64,
}

struct DirScanResult {
    pending_subdirs: Vec<WorkItem>,
    dir_files: u64,
    dir_bytes: u64,
    dir_alloc: u64,
    direct_files: Vec<LiveDirectFile>,
}

struct WorkerProgressAcc<'a> {
    scanner: &'a Scanner,
    live: &'a LiveTracker,
    cur_branch: u32,
    cur_sub: u16,
    acc_bytes: u64,
    acc_alloc: u64,
    acc_files: u64,
    acc_dirs: u64,
    batch_dirs: u32,
}

impl<'a> WorkerProgressAcc<'a> {
    fn new(scanner: &'a Scanner, live: &'a LiveTracker) -> Self {
        Self {
            scanner,
            live,
            cur_branch: LIVE_BRANCH_NONE,
            cur_sub: LIVE_SUB_NONE,
            acc_bytes: 0,
            acc_alloc: 0,
            acc_files: 0,
            acc_dirs: 0,
            batch_dirs: 0,
        }
    }

    fn enter_item(&mut self, branch_idx: u32, sub_idx: u16) {
        if branch_idx == self.cur_branch && sub_idx == self.cur_sub {
            return;
        }
        self.flush();
        if branch_idx != self.cur_branch {
            if let Some(branches) = self.live.branches.get() {
                if self.cur_branch != LIVE_BRANCH_NONE
                    && let Some(prev) = branches.get(self.cur_branch as usize)
                {
                    prev.active_workers.fetch_sub(1, Ordering::Relaxed);
                }
                if branch_idx != LIVE_BRANCH_NONE
                    && let Some(next) = branches.get(branch_idx as usize)
                {
                    next.active_workers.fetch_add(1, Ordering::Relaxed);
                }
            }
            self.cur_branch = branch_idx;
        }
        self.cur_sub = sub_idx;
    }

    fn record_dir(&mut self, files: u64, bytes: u64, alloc: u64) {
        self.acc_dirs = self.acc_dirs.saturating_add(1);
        self.acc_files = self.acc_files.saturating_add(files);
        self.acc_bytes = self.acc_bytes.saturating_add(bytes);
        self.acc_alloc = self.acc_alloc.saturating_add(alloc);
        self.batch_dirs = self.batch_dirs.saturating_add(1);
        if self.batch_dirs >= 32 || self.acc_files >= 1024 {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.acc_dirs == 0 && self.acc_files == 0 && self.acc_bytes == 0 && self.acc_alloc == 0 {
            self.batch_dirs = 0;
            return;
        }

        if self.acc_dirs > 0 {
            self.scanner
                .scanned_dirs
                .fetch_add(self.acc_dirs, Ordering::Relaxed);
        }
        if self.acc_files > 0 {
            self.scanner
                .scanned_files
                .fetch_add(self.acc_files, Ordering::Relaxed);
        }
        if self.acc_bytes > 0 {
            self.scanner
                .scanned_bytes
                .fetch_add(self.acc_bytes, Ordering::Relaxed);
        }
        if self.acc_alloc > 0 {
            self.scanner
                .scanned_allocated
                .fetch_add(self.acc_alloc, Ordering::Relaxed);
        }

        if self.cur_branch != LIVE_BRANCH_NONE
            && let Some(branches) = self.live.branches.get()
            && let Some(slot) = branches.get(self.cur_branch as usize)
        {
            if self.acc_bytes > 0 {
                slot.bytes.fetch_add(self.acc_bytes, Ordering::Relaxed);
            }
            if self.acc_alloc > 0 {
                slot.allocated.fetch_add(self.acc_alloc, Ordering::Relaxed);
            }
            if self.acc_files > 0 {
                slot.files.fetch_add(self.acc_files, Ordering::Relaxed);
            }
            if self.acc_dirs > 0 {
                slot.dirs.fetch_add(self.acc_dirs, Ordering::Relaxed);
            }
            if self.cur_sub != LIVE_SUB_NONE
                && let Some(subs) = slot.children.get()
                && let Some(sub) = subs.get(self.cur_sub as usize)
            {
                if self.acc_bytes > 0 {
                    sub.bytes.fetch_add(self.acc_bytes, Ordering::Relaxed);
                }
                if self.acc_alloc > 0 {
                    sub.allocated.fetch_add(self.acc_alloc, Ordering::Relaxed);
                }
                if self.acc_files > 0 {
                    sub.files.fetch_add(self.acc_files, Ordering::Relaxed);
                }
            }
        }

        self.acc_bytes = 0;
        self.acc_alloc = 0;
        self.acc_files = 0;
        self.acc_dirs = 0;
        self.batch_dirs = 0;
    }
}

impl Drop for WorkerProgressAcc<'_> {
    fn drop(&mut self) {
        self.flush();
        if self.cur_branch != LIVE_BRANCH_NONE
            && let Some(branches) = self.live.branches.get()
            && let Some(prev) = branches.get(self.cur_branch as usize)
        {
            prev.active_workers.fetch_sub(1, Ordering::Relaxed);
        }
        self.cur_branch = LIVE_BRANCH_NONE;
    }
}

fn init_live_branches_depth0(
    root_path: &Path,
    arena: &WorkerArena,
    pending_subdirs: &mut [WorkItem],
    mut direct_files: Vec<LiveDirectFile>,
    live: &LiveTracker,
) {
    let root_path_str = root_path.to_string_lossy();
    let mut slots =
        Vec::with_capacity((pending_subdirs.len() + direct_files.len()).min(LIVE_MAX_BRANCHES + 1));
    let mut has_overflow = false;
    let mut overflow_bytes = 0u64;
    let mut overflow_alloc = 0u64;
    let mut overflow_files = 0u64;

    for sub in pending_subdirs.iter_mut() {
        if slots.len() < LIVE_MAX_BRANCHES {
            sub.branch_idx = slots.len() as u32;
            let name = sub
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| sub.path.to_string_lossy().into_owned());
            slots.push(LiveBranchSlot {
                name,
                path: sub.path.to_string_lossy().into_owned(),
                is_dir: true,
                bytes: AtomicU64::new(0),
                allocated: AtomicU64::new(0),
                files: AtomicU64::new(0),
                dirs: AtomicU64::new(0),
                active_workers: AtomicU32::new(0),
                children: OnceLock::new(),
            });
        } else {
            sub.branch_idx = LIVE_MAX_BRANCHES as u32;
            has_overflow = true;
        }
    }

    let rem = LIVE_MAX_BRANCHES.saturating_sub(slots.len());
    if direct_files.len() > rem {
        if rem > 0 {
            direct_files.select_nth_unstable_by(rem, |a, b| b.bytes.cmp(&a.bytes));
        }
        for f in &direct_files[rem..] {
            overflow_bytes = overflow_bytes.saturating_add(f.bytes);
            overflow_alloc = overflow_alloc.saturating_add(f.allocated);
            overflow_files = overflow_files.saturating_add(1);
            has_overflow = true;
        }
        direct_files.truncate(rem);
    }

    for f in direct_files {
        let raw_name = &arena.names[f.name_off as usize..f.name_off as usize + f.name_len as usize];
        let name = String::from_utf8_lossy(raw_name).into_owned();
        let path = join_display_path(&root_path_str, &name);
        slots.push(LiveBranchSlot {
            name,
            path,
            is_dir: false,
            bytes: AtomicU64::new(f.bytes),
            allocated: AtomicU64::new(f.allocated),
            files: AtomicU64::new(1),
            dirs: AtomicU64::new(0),
            active_workers: AtomicU32::new(0),
            children: OnceLock::new(),
        });
    }

    if has_overflow {
        slots.push(LiveBranchSlot {
            name: "Other root items".to_string(),
            path: root_path_str.into_owned(),
            is_dir: true,
            bytes: AtomicU64::new(overflow_bytes),
            allocated: AtomicU64::new(overflow_alloc),
            files: AtomicU64::new(overflow_files),
            dirs: AtomicU64::new(0),
            active_workers: AtomicU32::new(0),
            children: OnceLock::new(),
        });
    }

    let _ = live.branches.set(slots);
}

fn init_live_children_depth1(
    dir_path: &Path,
    branch_idx: u32,
    arena: &WorkerArena,
    pending_subdirs: &mut [WorkItem],
    mut direct_files: Vec<LiveDirectFile>,
    live: &LiveTracker,
) {
    if branch_idx as usize >= LIVE_MAX_BRANCHES {
        return;
    }
    let want = pending_subdirs
        .len()
        .saturating_add(direct_files.len())
        .min(LIVE_MAX_SUBS_PER_BRANCH);
    let budget = live.reserve_sub_budget(want);
    if budget == 0 {
        return;
    }
    let Some(branches) = live.branches.get() else {
        return;
    };
    let Some(slot) = branches.get(branch_idx as usize) else {
        return;
    };

    let dir_path_str = dir_path.to_string_lossy();
    let mut sub_slots = Vec::with_capacity(budget);

    for sub in pending_subdirs.iter_mut().take(budget) {
        sub.sub_idx = sub_slots.len() as u16;
        let name = sub
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| sub.path.to_string_lossy().into_owned());
        sub_slots.push(LiveSubSlot {
            name,
            path: sub.path.to_string_lossy().into_owned(),
            is_dir: true,
            bytes: AtomicU64::new(0),
            allocated: AtomicU64::new(0),
            files: AtomicU64::new(0),
        });
    }

    let rem = budget.saturating_sub(sub_slots.len());
    if rem > 0 && !direct_files.is_empty() {
        if direct_files.len() > rem {
            direct_files.select_nth_unstable_by(rem, |a, b| b.bytes.cmp(&a.bytes));
            direct_files.truncate(rem);
        }
        for f in direct_files {
            let raw_name =
                &arena.names[f.name_off as usize..f.name_off as usize + f.name_len as usize];
            let name = String::from_utf8_lossy(raw_name).into_owned();
            let path = join_display_path(&dir_path_str, &name);
            sub_slots.push(LiveSubSlot {
                name,
                path,
                is_dir: false,
                bytes: AtomicU64::new(f.bytes),
                allocated: AtomicU64::new(f.allocated),
                files: AtomicU64::new(1),
            });
        }
    }

    let _ = slot.children.set(sub_slots);
}

fn is_recycle_dir_name(name: &str) -> bool {
    name == "#recycle"
        || name.eq_ignore_ascii_case("$Recycle.Bin")
        || name.eq_ignore_ascii_case("RECYCLER")
}

fn is_snapshot_dir_name(name: &str) -> bool {
    matches!(
        name,
        "#snapshot"
            | "@sharesnap"
            | ".snapshots"
            | "timeshift"
            | ".MobileBackups"
            | ".MobileBackups.trash"
            | ".timemachine"
    ) || name.eq_ignore_ascii_case("System Volume Information")
}

fn run_worker(worker_id: u16, arena: &mut WorkerArena, queue: &WorkQueue, ctx: &TraverseCtx<'_>) {
    #[cfg(target_os = "macos")]
    let mut bulk_buf = vec![0u8; 128 * 1024];
    #[cfg(target_os = "macos")]
    let mut cpath_buf = Vec::with_capacity(512);

    let mut acc = WorkerProgressAcc::new(ctx.scanner, ctx.live);
    let mut dir_counter = 0u32;
    let mut next_local: Option<WorkItem> = None;
    let mut active_guard: Option<WorkItemGuard<'_>> = None;

    loop {
        let item = if let Some(local) = next_local.take() {
            local
        } else {
            if let Some(g) = active_guard.take() {
                g.complete();
            }
            match queue.pop(ctx.cancel_flag) {
                Some(item) => {
                    active_guard = Some(WorkItemGuard::new(queue));
                    item
                }
                None => break,
            }
        };

        if ctx.cancel_flag.load(Ordering::Relaxed) {
            if let Some(g) = active_guard.take() {
                g.complete();
            }
            queue.wake_all();
            break;
        }

        acc.enter_item(item.branch_idx, item.sub_idx);
        if dir_counter & 31 == 0 {
            ctx.scanner.set_current_path(&item.path.to_string_lossy());
        }
        dir_counter = dir_counter.wrapping_add(1);

        #[allow(unused_mut)]
        let mut scan_res: Option<DirScanResult> = None;
        #[allow(unused_mut)]
        let mut access_err: Option<String> = None;

        #[cfg(target_os = "macos")]
        {
            match scan_dir_macos_bulk(worker_id, &item, arena, ctx, &mut bulk_buf, &mut cpath_buf) {
                MacosBulkOutcome::Done(res) => scan_res = Some(res),
                MacosBulkOutcome::AccessError(err_msg) => access_err = Some(err_msg),
                MacosBulkOutcome::Fallback => {}
            }
        }

        #[cfg(windows)]
        {
            match scan_dir_windows_bulk(worker_id, &item, arena, ctx) {
                WindowsBulkOutcome::Done(res) => scan_res = Some(res),
                WindowsBulkOutcome::AccessError(err_msg) => access_err = Some(err_msg),
                WindowsBulkOutcome::Fallback => {}
            }
        }

        if let Some(err_msg) = access_err {
            arena.dir_errors.push((
                item.worker_id,
                item.local_idx,
                item.path.to_string_lossy().into_owned(),
                err_msg,
            ));
            arena.skipped_dirs.push((item.worker_id, item.local_idx));
            acc.record_dir(0, 0, 0);
            continue;
        }

        let mut result = match scan_res {
            Some(res) => res,
            None => match scan_dir_read_dir(worker_id, &item, arena, ctx) {
                Ok(res) => res,
                Err(err) => {
                    arena.dir_errors.push((
                        item.worker_id,
                        item.local_idx,
                        item.path.to_string_lossy().into_owned(),
                        err.to_string(),
                    ));
                    arena.skipped_dirs.push((item.worker_id, item.local_idx));
                    acc.record_dir(0, 0, 0);
                    continue;
                }
            },
        };

        if item.depth == 0 {
            init_live_branches_depth0(
                &item.path,
                arena,
                &mut result.pending_subdirs,
                result.direct_files,
                ctx.live,
            );
        } else if item.depth == 1 {
            init_live_children_depth1(
                &item.path,
                item.branch_idx,
                arena,
                &mut result.pending_subdirs,
                result.direct_files,
                ctx.live,
            );
        }

        acc.record_dir(result.dir_files, result.dir_bytes, result.dir_alloc);

        if !result.pending_subdirs.is_empty() && !ctx.cancel_flag.load(Ordering::Relaxed) {
            next_local = result.pending_subdirs.pop();
            if !result.pending_subdirs.is_empty() {
                queue.push_batch(result.pending_subdirs);
            }
        }
    }

    drop(acc);
    if let Some(g) = active_guard.take() {
        g.complete();
    }
    queue.wake_all();
}

fn scan_dir_read_dir(
    worker_id: u16,
    item: &WorkItem,
    arena: &mut WorkerArena,
    ctx: &TraverseCtx<'_>,
) -> io::Result<DirScanResult> {
    let dir_to_read = crate::platform::to_extended_win_path(&item.path);
    let read_dir = fs::read_dir(&dir_to_read)?;

    let mut pending_subdirs = Vec::new();
    let mut direct_files = Vec::new();
    let mut dir_files = 0u64;
    let mut dir_bytes = 0u64;
    let mut dir_alloc = 0u64;
    let has_excluder = !ctx.excluder.is_empty();
    let track_direct = item.depth <= 1;
    let child_depth = item.depth.saturating_add(1);
    #[cfg(windows)]
    let check_hardlinks_all = dir_path_has_hardlink_hotspot(&item.path);

    for entry_res in read_dir {
        if ctx.cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) => {
                arena.skipped_dirs.push((item.worker_id, item.local_idx));
                continue;
            }
        };

        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => {
                arena.skipped_dirs.push((item.worker_id, item.local_idx));
                continue;
            }
        };

        let resolved = match resolve_entry(hint_from_file_type(&ft), || entry.metadata()) {
            Ok(r) => r,
            Err(_) => {
                arena.skipped_dirs.push((item.worker_id, item.local_idx));
                continue;
            }
        };

        let os_name = entry.file_name();

        match resolved {
            ResolvedEntry::Skip => continue,
            ResolvedEntry::Dir(cached_meta) => {
                let entry_path = item.path.join(&os_name);
                if is_virtual_system_dir(&entry_path) {
                    continue;
                }

                #[cfg(target_os = "macos")]
                if ctx.root_is_slash && entry_path == Path::new("/System/Volumes/Data") {
                    continue;
                }

                let name_lossy = os_name.to_string_lossy();

                if ctx.opts.skip_snapshots && is_snapshot_dir_name(&name_lossy) {
                    if ctx.opts.product == ProductKind::SynDirStat && ctx.opts.scan_dsm_internals {
                        arena.snapshot_roots.push(entry_path);
                    }
                    continue;
                }

                if !ctx.opts.scan_dsm_internals && is_known_dsm_internal_dir(&name_lossy) {
                    continue;
                }

                if has_excluder && ctx.excluder.matches(&entry_path, &name_lossy) {
                    arena.skipped_dirs.push((item.worker_id, item.local_idx));
                    continue;
                }

                let meta = match cached_meta {
                    Some(m) => m,
                    None => match entry.metadata() {
                        Ok(m) => m,
                        Err(_) => {
                            arena.skipped_dirs.push((item.worker_id, item.local_idx));
                            continue;
                        }
                    },
                };
                if meta.file_type().is_symlink()
                    || !meta.is_dir()
                    || crate::platform::is_windows_link_reparse_point(&entry_path, &meta)
                {
                    continue;
                }

                #[cfg(target_os = "macos")]
                {
                    use std::os::macos::fs::MetadataExt;
                    const SF_FIRMLINK: u32 = 0x0080_0000;
                    if ctx.root_is_macos_data && (meta.st_flags() & SF_FIRMLINK) != 0 {
                        continue;
                    }
                }

                let dev = meta_dev(&meta);
                if ctx.opts.one_filesystem
                    && should_skip_mount_boundary(&entry_path, dev, ctx.root_dev, ctx.mounts)
                {
                    continue;
                }

                let (mtime, mtime_nsec) = meta_mtime(&meta);
                let ino = meta_ino(&meta);
                if !ctx.mark_dir_visited(dev, ino) {
                    continue;
                }
                let (name_off, name_len) = push_os_name(arena, &os_name);
                let dev_idx = arena.intern_dev(dev);
                let child_local = arena.nodes.len() as u32;
                let is_recycle = is_recycle_dir_name(&name_lossy);
                let is_syno_meta = name_lossy == "@eaDir" || name_lossy == "@syno_ea";
                let child_in_dsm = item.in_dsm_or_bloat || is_dsm_system_or_bloat_dir(&name_lossy);

                arena.nodes.push(RawNode::new(
                    item.worker_id,
                    item.local_idx,
                    0,
                    0,
                    mtime,
                    mtime_nsec,
                    ino,
                    dev_idx,
                    name_off,
                    name_len,
                    true,
                    is_recycle,
                    is_syno_meta,
                    false,
                    false,
                ));

                pending_subdirs.push(WorkItem {
                    path: entry_path,
                    worker_id,
                    local_idx: child_local,
                    in_dsm_or_bloat: child_in_dsm,
                    branch_idx: item.branch_idx,
                    sub_idx: item.sub_idx,
                    depth: child_depth,
                });
            }
            ResolvedEntry::File(cached_meta) => {
                #[cfg(windows)]
                let entry_path = item.path.join(&os_name);
                #[cfg(not(windows))]
                let entry_path = if has_excluder {
                    Some(item.path.join(&os_name))
                } else {
                    None
                };

                if has_excluder {
                    let name_lossy = os_name.to_string_lossy();
                    #[cfg(windows)]
                    let path_ref = &entry_path;
                    #[cfg(not(windows))]
                    let path_ref = entry_path.as_deref().expect("excluder path constructed");
                    if ctx.excluder.matches(path_ref, &name_lossy) {
                        arena.skipped_dirs.push((item.worker_id, item.local_idx));
                        continue;
                    }
                }

                let meta = match cached_meta {
                    Some(m) => m,
                    None => match entry.metadata() {
                        Ok(m) => m,
                        Err(_) => {
                            arena.skipped_dirs.push((item.worker_id, item.local_idx));
                            continue;
                        }
                    },
                };
                if !meta.file_type().is_file() {
                    continue;
                }
                #[cfg(windows)]
                if crate::platform::is_windows_link_reparse_point(&entry_path, &meta) {
                    continue;
                }

                let logical_size = meta.len();
                let is_cloud = is_cloud_placeholder_meta(&meta);
                let (mtime, mtime_nsec) = meta_mtime(&meta);
                let atime = if ctx.stale_cutoff.is_some() {
                    meta_atime(&meta)
                } else {
                    mtime
                };
                let (dev, ino, nlink, raw_alloc) = if is_cloud {
                    (meta_dev(&meta), meta_ino(&meta), meta_nlink(&meta), 0)
                } else {
                    #[cfg(windows)]
                    {
                        windows_file_alloc(&entry_path, &meta, logical_size, check_hardlinks_all)
                    }
                    #[cfg(not(windows))]
                    {
                        (
                            meta_dev(&meta),
                            meta_ino(&meta),
                            meta_nlink(&meta),
                            raw_blocks_bytes(&meta),
                        )
                    }
                };
                let (allocated, is_dup_hardlink) = compute_allocated_raw(
                    nlink,
                    raw_alloc,
                    dev,
                    ino,
                    logical_size,
                    is_cloud,
                    ctx.seen_inodes,
                );
                if is_cloud {
                    arena.cloud_only_files = arena.cloud_only_files.saturating_add(1);
                    arena.cloud_only_bytes = arena.cloud_only_bytes.saturating_add(logical_size);
                }

                if is_dup_hardlink {
                    ctx.hardlink_saved_bytes
                        .fetch_add(logical_size, Ordering::Relaxed);
                }

                if !item.in_dsm_or_bloat
                    && let Some(cutoff) = ctx.stale_cutoff
                    && atime.max(mtime) < cutoff
                {
                    arena.stale_bytes = arena.stale_bytes.saturating_add(logical_size);
                    arena.stale_files = arena.stale_files.saturating_add(1);
                }

                dir_files += 1;
                dir_bytes = dir_bytes.saturating_add(logical_size);
                dir_alloc = dir_alloc.saturating_add(allocated);

                let (name_off, name_len) = push_os_name(arena, &os_name);
                let dev_idx = arena.intern_dev(dev);
                if track_direct {
                    direct_files.push(LiveDirectFile {
                        name_off,
                        name_len,
                        bytes: logical_size,
                        allocated,
                    });
                }
                arena.nodes.push(RawNode::new(
                    item.worker_id,
                    item.local_idx,
                    logical_size,
                    allocated,
                    mtime,
                    mtime_nsec,
                    ino,
                    dev_idx,
                    name_off,
                    name_len,
                    false,
                    false,
                    false,
                    false,
                    false,
                ));
            }
        }
    }

    Ok(DirScanResult {
        pending_subdirs,
        dir_files,
        dir_bytes,
        dir_alloc,
        direct_files,
    })
}

fn merge_worker_arenas(
    arenas: Vec<WorkerArena>,
    cancel_flag: &AtomicBool,
) -> Option<(ScanTree, u64, Vec<AccessError>)> {
    let mut node_offsets = Vec::with_capacity(arenas.len());
    let mut name_offsets = Vec::with_capacity(arenas.len());
    let mut total_nodes = 0usize;
    let mut total_name_bytes = 0usize;

    for arena in &arenas {
        node_offsets.push(total_nodes as u32);
        name_offsets.push(total_name_bytes as u32);
        total_nodes += arena.nodes.len();
        total_name_bytes += arena.names.len();
    }

    let mut builder = ScanTreeBuilder::default();
    builder.nodes.reserve(total_nodes);
    builder.names.reserve(total_name_bytes);

    let mut all_skipped_dirs: Vec<(u16, u32)> = Vec::new();
    let mut all_dir_errors: Vec<(u16, u32, String, String)> = Vec::new();

    for (w_idx, mut arena) in arenas.into_iter().enumerate() {
        if cancel_flag.load(Ordering::Relaxed) {
            return None;
        }
        let name_base = name_offsets[w_idx];
        builder.names.append(&mut arena.names);
        let global_dev_map: Vec<u16> = arena
            .devs
            .iter()
            .map(|&dev| builder.intern_device(Some(dev)))
            .collect();

        for (i, raw) in arena.nodes.into_iter().enumerate() {
            if (i & 4095) == 0 && cancel_flag.load(Ordering::Relaxed) {
                return None;
            }
            let parent = if raw.parent_worker == u16::MAX {
                NodeId::NONE
            } else {
                NodeId(node_offsets[raw.parent_worker as usize] + raw.parent_local)
            };
            let dev_idx = if raw.dev_idx == u16::MAX {
                u16::MAX
            } else {
                global_dev_map
                    .get(raw.dev_idx as usize)
                    .copied()
                    .unwrap_or(u16::MAX)
            };
            builder.nodes.push(ArenaNode::new(
                raw.is_dir(),
                raw.size,
                raw.allocated,
                raw.mtime,
                raw.mtime_nsec,
                raw.ino,
                dev_idx,
                name_base + raw.name_off,
                raw.name_len,
                parent,
                raw.is_recycle(),
                raw.is_syno_meta(),
                raw.has_skipped_children(),
                raw.has_error(),
            ));
        }

        all_skipped_dirs.append(&mut arena.skipped_dirs);
        all_dir_errors.append(&mut arena.dir_errors);
        // `arena` (and its `nodes` + `names` buffers) drops here before moving to the next worker
        // and before `builder.finish()` allocates `children_ids`, cutting peak RAM.
    }

    if cancel_flag.load(Ordering::Relaxed) {
        return None;
    }

    let mut inaccessible_dirs = 0u64;
    let mut access_errors = Vec::new();
    for (w, local) in all_skipped_dirs {
        let global = (node_offsets[w as usize] + local) as usize;
        if let Some(n) = builder.nodes.get_mut(global) {
            n.set_has_skipped_children(true);
        }
    }
    for (w, local, path, err_msg) in all_dir_errors {
        let global = node_offsets[w as usize] + local;
        if let Some(n) = builder.nodes.get_mut(global as usize) {
            n.set_has_error(true);
            n.set_has_skipped_children(true);
        }
        builder.errors.insert(global, err_msg.clone());
        inaccessible_dirs += 1;
        if access_errors.len() < MAX_ACCESS_ERRORS {
            access_errors.push(AccessError {
                path,
                error: err_msg,
            });
        }
    }

    Some((builder.finish(), inaccessible_dirs, access_errors))
}

fn update_ext_stat_from_name(
    ext_stats: &mut HashMap<String, ExtensionStat>,
    name_bytes: &[u8],
    size: u64,
    allocated: u64,
) {
    let mut stack_buf = [0u8; 16];
    let ext_str: &str = if let Some(dot_idx) = name_bytes.iter().rposition(|&b| b == b'.')
        && dot_idx > 0
        && dot_idx < name_bytes.len() - 1
    {
        let raw_ext = &name_bytes[dot_idx..];
        if raw_ext.is_ascii() {
            if raw_ext.len() <= 16 && !raw_ext.iter().any(|&b| b == b' ' || b == b'\t') {
                for (dst, &src) in stack_buf[..raw_ext.len()].iter_mut().zip(raw_ext) {
                    *dst = src.to_ascii_lowercase();
                }
                std::str::from_utf8(&stack_buf[..raw_ext.len()]).unwrap_or("[no extension]")
            } else {
                "[no extension]"
            }
        } else {
            let owned = extract_extension(&String::from_utf8_lossy(name_bytes));
            if let Some(st) = ext_stats.get_mut(owned.as_str()) {
                st.size = st.size.saturating_add(size);
                st.allocated = st.allocated.saturating_add(allocated);
                st.count = st.count.saturating_add(1);
            } else {
                ext_stats.insert(
                    owned.clone(),
                    ExtensionStat {
                        ext: owned,
                        size,
                        allocated,
                        count: 1,
                        percentage: 0.0,
                    },
                );
            }
            return;
        }
    } else {
        "[no extension]"
    };

    if let Some(st) = ext_stats.get_mut(ext_str) {
        st.size = st.size.saturating_add(size);
        st.allocated = st.allocated.saturating_add(allocated);
        st.count = st.count.saturating_add(1);
    } else {
        let key = ext_str.to_string();
        ext_stats.insert(
            key.clone(),
            ExtensionStat {
                ext: key,
                size,
                allocated,
                count: 1,
                percentage: 0.0,
            },
        );
    }
}

fn aggregate_and_sort(
    tree: &mut ScanTree,
    root_path: &str,
    scan_dsm_internals: bool,
    product: ProductKind,
    cancel_flag: &AtomicBool,
) -> Option<(HashMap<String, ExtensionStat>, BloatAccumulator, u64, u64)> {
    let mut ext_stats: HashMap<String, ExtensionStat> = HashMap::new();
    let mut bloat_acc = BloatAccumulator::default();
    let mut recycle_bytes = 0u64;
    let mut syno_meta_bytes = 0u64;

    if tree.is_empty() {
        return Some((ext_stats, bloat_acc, recycle_bytes, syno_meta_bytes));
    }

    // Only gate `@*` DSM Space Radar on `scan_dsm_internals` when running SynDirStat.
    let classify_enabled = product != ProductKind::SynDirStat || scan_dsm_internals;
    let path_sep = if root_path.contains('\\') && !root_path.starts_with('/') {
        '\\'
    } else {
        '/'
    };

    struct Frame {
        id: NodeId,
        in_recycle: bool,
        in_syno_meta: bool,
        bloat_cat: Option<BloatCategory>,
        is_bloat_root: bool,
        is_traversable_cache: bool,
        next_child_idx: usize,
        end_child_idx: usize,
        path_prev_len: Option<usize>,
    }

    let root_id = tree.root_id();
    let root_node = tree.node(root_id);
    if !root_node.is_dir() {
        return Some((ext_stats, bloat_acc, recycle_bytes, syno_meta_bytes));
    }

    let mut path_buf = root_path.to_string();
    let root_name = tree.name_lossy(root_id).into_owned();
    let root_bloat = if classify_enabled {
        classify_space_category_in_tree(
            product,
            tree,
            root_id,
            None,
            &root_name,
            Path::new(&path_buf),
        )
    } else {
        None
    };
    let root_traversable = root_bloat == Some(BloatCategory::SystemCaches)
        && is_traversable_system_cache_root(product, Path::new(&path_buf));

    let mut traversable_sub_stack: Vec<(u64, u64, u64)> = Vec::new();
    if root_traversable {
        traversable_sub_stack.push((0, 0, 0));
    }

    let root_first = root_node.first_child as usize;
    let root_end = root_first + root_node.child_count() as usize;
    let mut stack = vec![Frame {
        id: root_id,
        in_recycle: root_node.is_recycle() || is_recycle_dir_name(&root_name),
        in_syno_meta: root_node.is_syno_meta() || root_name == "@eaDir" || root_name == "@syno_ea",
        bloat_cat: root_bloat,
        is_bloat_root: root_bloat.is_some(),
        is_traversable_cache: root_traversable,
        next_child_idx: root_first,
        end_child_idx: root_end,
        path_prev_len: None,
    }];

    let mut step_counter = 0u32;
    while !stack.is_empty() {
        if (step_counter & 1023) == 0 && cancel_flag.load(Ordering::Relaxed) {
            return None;
        }
        step_counter = step_counter.wrapping_add(1);

        let next_child_dir = {
            let top = stack.last_mut().expect("non-empty stack");
            let mut found = None;
            while top.next_child_idx < top.end_child_idx {
                let cid = tree.children_ids[top.next_child_idx];
                top.next_child_idx += 1;
                if tree.nodes[cid.0 as usize].is_dir() {
                    found = Some((
                        cid,
                        top.id,
                        top.in_recycle,
                        top.in_syno_meta,
                        top.bloat_cat,
                        top.is_traversable_cache,
                    ));
                    break;
                }
            }
            found
        };

        if let Some((
            cid,
            parent_id,
            parent_recycle,
            parent_syno,
            parent_bloat,
            parent_traversable,
        )) = next_child_dir
        {
            let cnode = &tree.nodes[cid.0 as usize];
            let prev_len = path_buf.len();
            let cname = tree.name_lossy(cid);
            if !path_buf.is_empty() && !path_buf.ends_with('/') && !path_buf.ends_with('\\') {
                path_buf.push(path_sep);
            }
            path_buf.push_str(&cname);

            let c_recycle = parent_recycle || cnode.is_recycle() || is_recycle_dir_name(&cname);
            let c_syno =
                parent_syno || cnode.is_syno_meta() || cname == "@eaDir" || cname == "@syno_ea";
            let own_bloat = if classify_enabled && (parent_bloat.is_none() || parent_traversable) {
                classify_space_category_in_tree(
                    product,
                    tree,
                    cid,
                    Some(parent_id),
                    &cname,
                    Path::new(&path_buf),
                )
            } else {
                None
            };
            let c_traversable = own_bloat == Some(BloatCategory::SystemCaches)
                && is_traversable_system_cache_root(product, Path::new(&path_buf));
            if c_traversable {
                traversable_sub_stack.push((0, 0, 0));
            }
            let c_bloat = own_bloat.or(parent_bloat);
            let c_first = cnode.first_child as usize;
            let c_end = c_first + cnode.child_count() as usize;

            stack.push(Frame {
                id: cid,
                in_recycle: c_recycle,
                in_syno_meta: c_syno,
                bloat_cat: c_bloat,
                is_bloat_root: own_bloat.is_some(),
                is_traversable_cache: c_traversable,
                next_child_idx: c_first,
                end_child_idx: c_end,
                path_prev_len: Some(prev_len),
            });
            continue;
        }

        let frame = stack.pop().expect("non-empty stack");
        let node = &tree.nodes[frame.id.0 as usize];
        let first = node.first_child as usize;
        let count = node.child_count() as usize;
        let mut dir_logical = 0u64;
        let mut dir_allocated = 0u64;
        let mut dir_files = 0u64;
        let mut dir_dirs = 0u64;
        let mut any_child_skipped = node.has_skipped_children();

        for idx in first..first + count {
            let cid = tree.children_ids[idx];
            let child = &tree.nodes[cid.0 as usize];
            dir_logical = dir_logical.saturating_add(child.size);
            dir_allocated = dir_allocated.saturating_add(child.allocated);

            if child.is_dir() {
                let c_counts = tree.dir_counts.get(&cid.0).copied().unwrap_or_default();
                dir_files = dir_files.saturating_add(c_counts.files);
                dir_dirs = dir_dirs.saturating_add(1).saturating_add(c_counts.dirs);
                if child.has_skipped_children() {
                    any_child_skipped = true;
                }
            } else {
                dir_files = dir_files.saturating_add(1);
                if frame.in_recycle {
                    recycle_bytes = recycle_bytes.saturating_add(child.size);
                }
                if frame.in_syno_meta {
                    syno_meta_bytes = syno_meta_bytes.saturating_add(child.size);
                }

                let name_bytes = &tree.names
                    [child.name_off as usize..child.name_off as usize + child.name_len as usize];
                update_ext_stat_from_name(&mut ext_stats, name_bytes, child.size, child.allocated);
            }
        }

        if frame.is_traversable_cache {
            let (sub_l, sub_a, sub_f) = traversable_sub_stack.pop().unwrap_or((0, 0, 0));
            let rem_l = dir_logical.saturating_sub(sub_l);
            let rem_a = dir_allocated.saturating_sub(sub_a);
            let rem_f = dir_files.saturating_sub(sub_f);
            if rem_l > 0 || rem_a > 0 || rem_f > 0 {
                bloat_acc.record_dir_root(
                    BloatCategory::SystemCaches,
                    path_buf.clone(),
                    rem_l,
                    rem_a,
                    rem_f,
                );
            }
            if let Some(outer) = traversable_sub_stack.last_mut() {
                outer.0 = outer.0.saturating_add(dir_logical);
                outer.1 = outer.1.saturating_add(dir_allocated);
                outer.2 = outer.2.saturating_add(dir_files);
            }
        } else if frame.is_bloat_root
            && let Some(cat) = frame.bloat_cat
        {
            bloat_acc.record_dir_root(cat, path_buf.clone(), dir_logical, dir_allocated, dir_files);
            if let Some(outer) = traversable_sub_stack.last_mut() {
                outer.0 = outer.0.saturating_add(dir_logical);
                outer.1 = outer.1.saturating_add(dir_allocated);
                outer.2 = outer.2.saturating_add(dir_files);
            }
        }

        if let Some(prev_len) = frame.path_prev_len {
            path_buf.truncate(prev_len);
        }

        let dnode = &mut tree.nodes[frame.id.0 as usize];
        dnode.size = dir_logical;
        dnode.allocated = dir_allocated;
        if any_child_skipped {
            dnode.set_has_skipped_children(true);
        }
        tree.dir_counts.insert(
            frame.id.0,
            DirCounts {
                files: dir_files,
                dirs: dir_dirs,
            },
        );

        let nodes_ref = &tree.nodes;
        let names_ref = &tree.names;
        tree.children_ids[first..first + count].sort_by(|&a, &b| {
            let na = &nodes_ref[a.0 as usize];
            let nb = &nodes_ref[b.0 as usize];
            nb.size.cmp(&na.size).then_with(|| {
                let sa =
                    &names_ref[na.name_off as usize..na.name_off as usize + na.name_len as usize];
                let sb =
                    &names_ref[nb.name_off as usize..nb.name_off as usize + nb.name_len as usize];
                sa.cmp(sb)
            })
        });
    }

    Some((ext_stats, bloat_acc, recycle_bytes, syno_meta_bytes))
}

fn collect_snapshot_bloat(
    snap_roots: &[PathBuf],
    platform: &dyn PlatformOps,
    opts: &ScanOptions,
    mounts: &HashSet<PathBuf>,
    root_dev: u64,
    cancel_flag: &AtomicBool,
    bloat_acc: &mut BloatAccumulator,
) {
    let mut seen_inodes = HashSet::new();
    let mut visited_dirs = HashSet::new();
    let mut files_seen = 0usize;
    let mut fiemap_calls = 0usize;

    for snap_root in snap_roots {
        if cancel_flag.load(Ordering::Relaxed) || files_seen >= MAX_SNAPSHOT_BLOAT_FILES {
            break;
        }
        let mut logical_sum = 0u64;
        let mut alloc_sum = 0u64;
        let mut file_count = 0u64;
        // Store directory paths instead of open `ReadDir` handles so at most one FD is open at any depth.
        let mut dir_stack: Vec<PathBuf> = vec![snap_root.clone()];

        while let Some(dir) = dir_stack.pop() {
            if cancel_flag.load(Ordering::Relaxed) || files_seen >= MAX_SNAPSHOT_BLOAT_FILES {
                break;
            }
            let Ok(rd) = fs::read_dir(crate::platform::to_extended_win_path(&dir)) else {
                continue;
            };
            let mut pending_subdirs = Vec::new();
            for entry_res in rd {
                if cancel_flag.load(Ordering::Relaxed) || files_seen >= MAX_SNAPSHOT_BLOAT_FILES {
                    break;
                }
                let Ok(entry) = entry_res else {
                    continue;
                };
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                let Ok(resolved) = resolve_entry(hint_from_file_type(&ft), || entry.metadata())
                else {
                    continue;
                };
                let path = dir.join(entry.file_name());
                let meta = match resolved {
                    ResolvedEntry::Skip => continue,
                    ResolvedEntry::Dir(cached_meta) => {
                        let meta = match cached_meta {
                            Some(m) => m,
                            None => {
                                let Ok(m) = entry.metadata() else {
                                    continue;
                                };
                                m
                            }
                        };
                        let dev = meta_dev(&meta);
                        let ino = meta_ino(&meta);
                        if !meta.file_type().is_symlink()
                            && meta.is_dir()
                            && !crate::platform::is_windows_link_reparse_point(&path, &meta)
                            && (!opts.one_filesystem
                                || !should_skip_mount_boundary(&path, dev, root_dev, mounts))
                            && (ino == 0 || visited_dirs.insert((dev, ino)))
                        {
                            pending_subdirs.push(path);
                        }
                        continue;
                    }
                    ResolvedEntry::File(cached_meta) => {
                        let meta = match cached_meta {
                            Some(m) => m,
                            None => {
                                let Ok(m) = entry.metadata() else {
                                    continue;
                                };
                                m
                            }
                        };
                        if !meta.file_type().is_file()
                            || crate::platform::is_windows_link_reparse_point(&path, &meta)
                        {
                            continue;
                        }
                        meta
                    }
                };
                files_seen += 1;
                file_count += 1;
                let logical = meta.len();
                logical_sum = logical_sum.saturating_add(logical);

                let dev = meta_dev(&meta);
                let ino = meta_ino(&meta);
                if meta_nlink(&meta) > 1 && !seen_inodes.insert((dev, ino)) {
                    continue;
                }

                let mut allocated = raw_blocks_bytes(&meta);
                if allocated == 0 && logical > 0 && logical <= 4096 {
                    allocated = logical;
                }
                if fiemap_calls < MAX_SNAPSHOT_FIEMAP_CALLS && logical > 0 {
                    fiemap_calls += 1;
                    if let Ok(ext) = platform.inspect_extents(&path, logical)
                        && ext.shared_bytes > 0
                    {
                        allocated = ext.physical_non_shared;
                    }
                }
                alloc_sum = alloc_sum.saturating_add(allocated);
            }
            // `rd` drops before descending into `pending_subdirs`.
            for sub in pending_subdirs.into_iter().rev() {
                dir_stack.push(sub);
            }
        }

        bloat_acc.record_dir_root(
            BloatCategory::Snapshots,
            snap_root.to_string_lossy().into_owned(),
            logical_sum,
            alloc_sum,
            file_count,
        );
    }
}

pub(crate) fn should_skip_mount_boundary(
    entry_path: &Path,
    entry_dev: u64,
    root_dev: u64,
    mounts: &HashSet<PathBuf>,
) -> bool {
    if !mounts.is_empty() {
        if mounts.contains(entry_path) {
            return true;
        }
        #[cfg(not(target_os = "linux"))]
        {
            if mounts.len() == 1 && mounts.contains(Path::new("/")) && entry_dev != root_dev {
                return true;
            }
        }
        return false;
    }
    entry_dev != root_dev
}

fn is_virtual_system_dir(path: &Path) -> bool {
    matches!(path.to_str(), Some("/proc" | "/sys" | "/dev" | "/run"))
}

fn is_virtual_system_root(path: &Path) -> bool {
    let Some(s) = path.to_str() else {
        return false;
    };
    for root in ["/proc", "/sys", "/dev", "/run"] {
        if s == root || (s.starts_with(root) && s.as_bytes().get(root.len()) == Some(&b'/')) {
            return true;
        }
    }
    false
}

fn clean_abs_path(path: &Path) -> io::Result<PathBuf> {
    let abs = if path.is_relative() {
        std::env::current_dir()?.join(path)
    } else {
        path.to_path_buf()
    };
    Ok(lexical_clean(&abs))
}

fn is_abs_exclude_pattern(p: &str) -> bool {
    let b = p.as_bytes();
    p.starts_with('/')
        || p.starts_with('\\')
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

fn normalize_exclude_path(raw: &str) -> String {
    let stripped = crate::platform::strip_extended_win_path_str(raw);
    let mut norm = stripped.replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') {
        let b = norm.as_bytes();
        if norm.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            break;
        }
        norm.pop();
    }
    norm
}

#[derive(Debug, Default)]
struct ExcludeMatcher {
    abs_prefixes: Vec<(String, bool)>,
    name_globs: Vec<String>,
}

impl ExcludeMatcher {
    fn compile(patterns: &[String]) -> Self {
        let mut m = Self::default();
        for raw in patterns {
            let p = raw.trim();
            if p.is_empty() {
                continue;
            }
            if is_abs_exclude_pattern(p) {
                let norm = normalize_exclude_path(p);
                let win_style = cfg!(windows)
                    || (norm.len() >= 2
                        && norm.as_bytes()[0].is_ascii_alphabetic()
                        && norm.as_bytes()[1] == b':')
                    || norm.starts_with("//");
                let cleaned = if win_style {
                    norm.to_ascii_lowercase()
                } else {
                    lexical_clean(Path::new(&norm))
                        .to_string_lossy()
                        .into_owned()
                };
                if cleaned != "/" && !cleaned.is_empty() {
                    m.abs_prefixes.push((cleaned, win_style));
                }
            } else {
                m.name_globs.push(p.to_string());
            }
        }
        m
    }

    fn is_empty(&self) -> bool {
        self.abs_prefixes.is_empty() && self.name_globs.is_empty()
    }

    fn matches(&self, full_path: &Path, base_name: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        if !self.abs_prefixes.is_empty() {
            let full_norm = normalize_exclude_path(&full_path.to_string_lossy());
            let mut full_lower: Option<String> = None;
            for (prefix, case_insensitive) in &self.abs_prefixes {
                let hay = if *case_insensitive {
                    full_lower
                        .get_or_insert_with(|| full_norm.to_ascii_lowercase())
                        .as_str()
                } else {
                    full_norm.as_str()
                };
                if hay == prefix.as_str()
                    || (hay.starts_with(prefix.as_str())
                        && (prefix.ends_with('/')
                            || hay.as_bytes().get(prefix.len()) == Some(&b'/')))
                {
                    return true;
                }
            }
        }
        for glob in &self.name_globs {
            #[cfg(windows)]
            let matched = glob_match(&glob.to_ascii_lowercase(), &base_name.to_ascii_lowercase());
            #[cfg(not(windows))]
            let matched = glob_match(glob, base_name);
            if matched {
                return true;
            }
        }
        false
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    if !pattern.contains(['*', '?', '[']) {
        return pattern == text;
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_chars(&p, &t)
}

fn glob_match_chars(p: &[char], t: &[char]) -> bool {
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_char_class(&p[pi..], t[ti]) {
                if matched {
                    pi += next_pi;
                    ti += 1;
                    continue;
                }
            } else if p[pi] == t[ti] {
                pi += 1;
                ti += 1;
                continue;
            }
            if let Some(sp) = star_pi {
                pi = sp + 1;
                star_ti += 1;
                ti = star_ti;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(p: &[char], ch: char) -> Option<(bool, usize)> {
    let mut i = 1usize;
    if i >= p.len() {
        return None;
    }
    let negate = p[i] == '!' || p[i] == '^';
    if negate {
        i += 1;
    }
    let mut matched = false;
    let first = i;
    while i < p.len() {
        if p[i] == ']' && i > first {
            return Some((if negate { !matched } else { matched }, i + 1));
        }
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let start = p[i];
            let end = p[i + 2];
            if start <= ch && ch <= end {
                matched = true;
            }
            i += 3;
        } else {
            if p[i] == ch {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryHint {
    Dir,
    File,
    Skip,
    Unknown,
}

#[derive(Debug)]
pub(crate) enum ResolvedEntry {
    Dir(Option<fs::Metadata>),
    File(Option<fs::Metadata>),
    Skip,
}

pub(crate) fn hint_from_file_type(ft: &fs::FileType) -> EntryHint {
    if ft.is_symlink() || is_special_file_type(ft) {
        EntryHint::Skip
    } else if ft.is_dir() {
        EntryHint::Dir
    } else if ft.is_file() {
        EntryHint::File
    } else {
        EntryHint::Unknown
    }
}

pub(crate) fn resolve_entry(
    hint: EntryHint,
    get_meta: impl FnOnce() -> io::Result<fs::Metadata>,
) -> io::Result<ResolvedEntry> {
    match hint {
        EntryHint::Skip => Ok(ResolvedEntry::Skip),
        EntryHint::Dir => Ok(ResolvedEntry::Dir(None)),
        EntryHint::File => Ok(ResolvedEntry::File(None)),
        EntryHint::Unknown => {
            let meta = get_meta()?;
            let mft = meta.file_type();
            if mft.is_symlink() || is_special_file_type(&mft) {
                Ok(ResolvedEntry::Skip)
            } else if mft.is_dir() {
                Ok(ResolvedEntry::Dir(Some(meta)))
            } else if mft.is_file() {
                Ok(ResolvedEntry::File(Some(meta)))
            } else {
                Ok(ResolvedEntry::Skip)
            }
        }
    }
}

#[cfg(unix)]
fn is_special_file_type(ft: &fs::FileType) -> bool {
    use std::os::unix::fs::FileTypeExt;
    ft.is_block_device() || ft.is_char_device() || ft.is_fifo() || ft.is_socket()
}

#[cfg(not(unix))]
fn is_special_file_type(_ft: &fs::FileType) -> bool {
    false
}

#[cfg(unix)]
fn push_os_name(arena: &mut WorkerArena, s: &std::ffi::OsStr) -> (u32, u16) {
    use std::os::unix::ffi::OsStrExt;
    arena.push_name(s.as_bytes())
}

#[cfg(not(unix))]
fn push_os_name(arena: &mut WorkerArena, s: &std::ffi::OsStr) -> (u32, u16) {
    arena.push_name(s.to_string_lossy().as_bytes())
}

#[cfg(unix)]
fn os_str_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}

#[cfg(not(unix))]
fn os_str_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().as_bytes().to_vec()
}

#[cfg(unix)]
fn meta_dev(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.dev()
}

#[cfg(not(unix))]
fn meta_dev(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(unix)]
fn meta_ino(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn meta_ino(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(unix)]
fn meta_nlink(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.nlink()
}

#[cfg(not(unix))]
fn meta_nlink(_meta: &fs::Metadata) -> u64 {
    1
}

#[cfg(unix)]
fn meta_mtime(meta: &fs::Metadata) -> (i64, u32) {
    use std::os::unix::fs::MetadataExt;
    (meta.mtime(), meta.mtime_nsec().clamp(0, 999_999_999) as u32)
}

#[cfg(not(unix))]
fn meta_mtime(meta: &fs::Metadata) -> (i64, u32) {
    use std::time::UNIX_EPOCH;
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
        .unwrap_or((0, 0))
}

#[cfg(unix)]
fn meta_atime(meta: &fs::Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    meta.atime()
}

#[cfg(not(unix))]
fn meta_atime(meta: &fs::Metadata) -> i64 {
    use std::time::UNIX_EPOCH;
    meta.accessed()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn raw_blocks_bytes(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
#[allow(dead_code)]
fn raw_blocks_bytes(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(windows)]
fn dir_path_has_hardlink_hotspot(dir: &Path) -> bool {
    let lower = dir.to_string_lossy().to_ascii_lowercase();
    lower.contains("winsxs") || lower.contains("system32") || lower.contains("programdata")
}

#[cfg(windows)]
fn windows_compressed_file_size(path: &Path, logical_size: u64) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};

    let ext_path = crate::platform::to_extended_win_path(path);
    let mut wide: Vec<u16> = ext_path.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut high: u32 = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16 and `high` is valid writable storage.
    let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
    if low == INVALID_FILE_SIZE && io::Error::last_os_error().raw_os_error() != Some(0) {
        logical_size
    } else {
        (u64::from(high) << 32) | u64::from(low)
    }
}

#[cfg(windows)]
fn windows_file_alloc(
    path: &Path,
    meta: &fs::Metadata,
    logical_size: u64,
    check_hardlinks_all: bool,
) -> (u64, u64, u64, u64) {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_SPARSE_FILE,
    };

    let attrs = meta.file_attributes();
    let raw_alloc = if (attrs & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED)) != 0 {
        windows_compressed_file_size(path, logical_size)
    } else {
        logical_size
    };

    // Query NTFS file identity and link count for files >= 64 KiB or inside hardlink-heavy
    // Windows system directories (`WinSxS`, `System32`, `ProgramData`) using a metadata-only
    // handle (desired_access = 0).
    let (dev, ino, nlink) = if logical_size >= 16_384 || check_hardlinks_all {
        crate::platform::file_dev_ino_nlink(path, meta).unwrap_or((0, 0, 1))
    } else {
        (0, 0, 1)
    };

    (dev, ino, nlink, raw_alloc)
}

#[cfg(windows)]
enum WindowsBulkOutcome {
    Done(DirScanResult),
    AccessError(String),
    Fallback,
}

#[cfg(windows)]
fn win_filetime_to_unix(ft: windows_sys::Win32::Foundation::FILETIME) -> (i64, u32) {
    const WINDOWS_EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    if ticks < WINDOWS_EPOCH_DIFF_100NS {
        return (0, 0);
    }
    let unix_100ns = ticks - WINDOWS_EPOCH_DIFF_100NS;
    let secs = (unix_100ns / 10_000_000) as i64;
    let nsec = ((unix_100ns % 10_000_000) * 100) as u32;
    (secs, nsec)
}

#[cfg(windows)]
fn scan_dir_windows_bulk(
    worker_id: u16,
    item: &WorkItem,
    arena: &mut WorkerArena,
    ctx: &TraverseCtx<'_>,
) -> WindowsBulkOutcome {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND,
        HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
        FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
    };

    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    const CLOUD_MASK: u32 = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

    struct FindHandleGuard(HANDLE);
    impl Drop for FindHandleGuard {
        fn drop(&mut self) {
            if self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: closes owned search handle opened by `FindFirstFileExW`.
                unsafe {
                    FindClose(self.0);
                }
            }
        }
    }

    let ext_dir = crate::platform::to_extended_win_path(&item.path);
    let mut pattern: Vec<u16> = ext_dir.as_os_str().encode_wide().collect();
    if pattern.last().copied() != Some(b'\\' as u16) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut find_data = std::mem::MaybeUninit::<WIN32_FIND_DATAW>::zeroed();
    // SAFETY: `pattern` is NUL-terminated UTF-16 and `find_data` is writable `WIN32_FIND_DATAW`.
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            find_data.as_mut_ptr().cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = io::Error::last_os_error();
        let code = err.raw_os_error().map(|c| c as u32);
        return match code {
            Some(c) if c == ERROR_FILE_NOT_FOUND || c == ERROR_NO_MORE_FILES => {
                WindowsBulkOutcome::Done(DirScanResult {
                    pending_subdirs: Vec::new(),
                    dir_files: 0,
                    dir_bytes: 0,
                    dir_alloc: 0,
                    direct_files: Vec::new(),
                })
            }
            Some(c) if c == ERROR_ACCESS_DENIED || c == ERROR_PATH_NOT_FOUND => {
                WindowsBulkOutcome::AccessError(err.to_string())
            }
            _ => WindowsBulkOutcome::Fallback,
        };
    }
    let _guard = FindHandleGuard(handle);

    let mut pending_subdirs = Vec::new();
    let mut direct_files = Vec::new();
    let mut dir_files = 0u64;
    let mut dir_bytes = 0u64;
    let mut dir_alloc = 0u64;
    let has_excluder = !ctx.excluder.is_empty();
    let track_direct = item.depth <= 1;
    let child_depth = item.depth.saturating_add(1);
    let check_hardlinks_all = dir_path_has_hardlink_hotspot(&item.path);

    // SAFETY: `FindFirstFileExW` succeeded and initialized `find_data`.
    let mut data = unsafe { find_data.assume_init() };
    loop {
        if ctx.cancel_flag.load(Ordering::Relaxed) {
            break;
        }

        let name_len_u16 = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name_slice = &data.cFileName[..name_len_u16];
        let is_dot = (name_len_u16 == 1 && name_slice[0] == b'.' as u16)
            || (name_len_u16 == 2 && name_slice[0] == b'.' as u16 && name_slice[1] == b'.' as u16);

        if name_len_u16 > 0 && !is_dot {
            let attrs = data.dwFileAttributes;
            let is_device = (attrs & FILE_ATTRIBUTE_DEVICE) != 0;
            let is_link_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                && crate::platform::is_windows_link_reparse_tag(data.dwReserved0);

            if !is_device && !is_link_reparse {
                let os_name = OsString::from_wide(name_slice);
                if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                    let entry_path = item.path.join(&os_name);
                    let name_lossy = os_name.to_string_lossy();
                    let mut skip = false;
                    if ctx.opts.skip_snapshots && is_snapshot_dir_name(&name_lossy) {
                        if ctx.opts.product == ProductKind::SynDirStat
                            && ctx.opts.scan_dsm_internals
                        {
                            arena.snapshot_roots.push(entry_path.clone());
                        }
                        skip = true;
                    } else if (!ctx.opts.scan_dsm_internals
                        && is_known_dsm_internal_dir(&name_lossy))
                        || (ctx.opts.one_filesystem
                            && should_skip_mount_boundary(&entry_path, 0, ctx.root_dev, ctx.mounts))
                    {
                        skip = true;
                    } else if has_excluder && ctx.excluder.matches(&entry_path, &name_lossy) {
                        arena.skipped_dirs.push((item.worker_id, item.local_idx));
                        skip = true;
                    }

                    if !skip {
                        let (mtime, mtime_nsec) = win_filetime_to_unix(data.ftLastWriteTime);
                        let (name_off, name_len) = arena.push_name(name_lossy.as_bytes());
                        let dev_idx = arena.intern_dev(0);
                        let child_local = arena.nodes.len() as u32;
                        let is_recycle = is_recycle_dir_name(&name_lossy);
                        let is_syno_meta = name_lossy == "@eaDir" || name_lossy == "@syno_ea";
                        let child_in_dsm =
                            item.in_dsm_or_bloat || is_dsm_system_or_bloat_dir(&name_lossy);

                        arena.nodes.push(RawNode::new(
                            item.worker_id,
                            item.local_idx,
                            0,
                            0,
                            mtime,
                            mtime_nsec,
                            0,
                            dev_idx,
                            name_off,
                            name_len,
                            true,
                            is_recycle,
                            is_syno_meta,
                            false,
                            false,
                        ));
                        pending_subdirs.push(WorkItem {
                            path: entry_path,
                            worker_id,
                            local_idx: child_local,
                            in_dsm_or_bloat: child_in_dsm,
                            branch_idx: item.branch_idx,
                            sub_idx: item.sub_idx,
                            depth: child_depth,
                        });
                    }
                } else {
                    let name_lossy = os_name.to_string_lossy();
                    let logical_size =
                        (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
                    let is_cloud = (attrs & CLOUD_MASK) != 0;
                    let needs_compressed = !is_cloud
                        && (attrs & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED)) != 0;
                    let needs_hardlink =
                        !is_cloud && (logical_size >= 16_384 || check_hardlinks_all);
                    let entry_path = if has_excluder || needs_compressed || needs_hardlink {
                        Some(item.path.join(&os_name))
                    } else {
                        None
                    };

                    let excluded = if has_excluder {
                        let p = entry_path.as_deref().expect("excluder path");
                        ctx.excluder.matches(p, &name_lossy)
                    } else {
                        false
                    };
                    if excluded {
                        arena.skipped_dirs.push((item.worker_id, item.local_idx));
                    } else {
                        let (mtime, mtime_nsec) = win_filetime_to_unix(data.ftLastWriteTime);
                        let atime = if ctx.stale_cutoff.is_some() {
                            win_filetime_to_unix(data.ftLastAccessTime).0
                        } else {
                            mtime
                        };
                        let raw_alloc = if is_cloud {
                            0
                        } else if needs_compressed {
                            windows_compressed_file_size(
                                entry_path.as_deref().expect("compressed path"),
                                logical_size,
                            )
                        } else {
                            logical_size
                        };
                        let (dev, ino, nlink) = if needs_hardlink {
                            crate::platform::file_dev_ino_nlink_win(
                                entry_path.as_deref().expect("hardlink path"),
                            )
                            .unwrap_or((0, 0, 1))
                        } else {
                            (0, 0, 1)
                        };

                        let (allocated, is_dup_hardlink) = compute_allocated_raw(
                            nlink,
                            raw_alloc,
                            dev,
                            ino,
                            logical_size,
                            is_cloud,
                            ctx.seen_inodes,
                        );
                        if is_cloud {
                            arena.cloud_only_files = arena.cloud_only_files.saturating_add(1);
                            arena.cloud_only_bytes =
                                arena.cloud_only_bytes.saturating_add(logical_size);
                        }
                        if is_dup_hardlink {
                            ctx.hardlink_saved_bytes
                                .fetch_add(logical_size, Ordering::Relaxed);
                        }
                        if !item.in_dsm_or_bloat
                            && let Some(cutoff) = ctx.stale_cutoff
                            && atime.max(mtime) < cutoff
                        {
                            arena.stale_bytes = arena.stale_bytes.saturating_add(logical_size);
                            arena.stale_files = arena.stale_files.saturating_add(1);
                        }

                        dir_files += 1;
                        dir_bytes = dir_bytes.saturating_add(logical_size);
                        dir_alloc = dir_alloc.saturating_add(allocated);

                        let (name_off, name_len) = arena.push_name(name_lossy.as_bytes());
                        let dev_idx = arena.intern_dev(dev);
                        if track_direct {
                            direct_files.push(LiveDirectFile {
                                name_off,
                                name_len,
                                bytes: logical_size,
                                allocated,
                            });
                        }
                        arena.nodes.push(RawNode::new(
                            item.worker_id,
                            item.local_idx,
                            logical_size,
                            allocated,
                            mtime,
                            mtime_nsec,
                            ino,
                            dev_idx,
                            name_off,
                            name_len,
                            false,
                            false,
                            false,
                            false,
                            false,
                        ));
                    }
                }
            }
        }

        // SAFETY: `handle` is valid and `data` is writable `WIN32_FIND_DATAW`.
        let next_ok = unsafe { FindNextFileW(handle, &mut data) };
        if next_ok == 0 {
            let err_code = io::Error::last_os_error().raw_os_error().map(|c| c as u32);
            if err_code != Some(ERROR_NO_MORE_FILES) {
                arena.skipped_dirs.push((item.worker_id, item.local_idx));
            }
            break;
        }
    }

    WindowsBulkOutcome::Done(DirScanResult {
        pending_subdirs,
        dir_files,
        dir_bytes,
        dir_alloc,
        direct_files,
    })
}

fn compute_allocated_raw(
    nlink: u64,
    raw_alloc_bytes: u64,
    dev: u64,
    ino: u64,
    logical_size: u64,
    is_cloud_placeholder: bool,
    seen_inodes: &[Mutex<HashSet<(u64, u64)>>; 16],
) -> (u64, bool) {
    if is_cloud_placeholder {
        return (0, false);
    }
    if nlink > 1 {
        let stripe = ((ino.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ dev) as usize) & 15;
        let mut guard = seen_inodes[stripe].lock().expect("inode lock poisoned");
        let is_new = guard.insert((dev, ino));
        drop(guard);
        if !is_new {
            return (0, true);
        }
    }
    // Preserve 0 allocated bytes for sparse files (> 4 KiB) while handling tiny inline extents.
    let allocated = if raw_alloc_bytes == 0 && logical_size > 0 && logical_size <= 4096 {
        logical_size
    } else {
        raw_alloc_bytes
    };
    (allocated, false)
}

#[cfg(target_os = "macos")]
enum MacosBulkOutcome {
    Done(DirScanResult),
    AccessError(String),
    Fallback,
}

#[cfg(target_os = "macos")]
fn scan_dir_macos_bulk(
    worker_id: u16,
    item: &WorkItem,
    arena: &mut WorkerArena,
    ctx: &TraverseCtx<'_>,
    buf: &mut [u8],
    cpath_buf: &mut Vec<u8>,
) -> MacosBulkOutcome {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    const ATTR_BIT_MAP_COUNT: u16 = 5;
    const ATTR_CMN_NAME: u32 = 0x0000_0001;
    const ATTR_CMN_DEVID: u32 = 0x0000_0002;
    const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
    const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
    const ATTR_CMN_ACCTIME: u32 = 0x0000_1000;
    const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
    const ATTR_CMN_FILEID: u32 = 0x0200_0000;
    const ATTR_CMN_ERROR: u32 = 0x2000_0000;
    const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
    const SF_FIRMLINK: u32 = 0x0080_0000;
    const SF_DATALESS: u32 = 0x4000_0000;

    const ATTR_DIR_MOUNTSTATUS: u32 = 0x0000_0004;
    const DIR_MNTSTATUS_MNTPOINT: u32 = 0x0000_0001;
    const DIR_MNTSTATUS_TRIGGER: u32 = 0x0000_0002;

    const ATTR_FILE_LINKCOUNT: u32 = 0x0000_0001;
    const ATTR_FILE_ALLOCSIZE: u32 = 0x0000_0004;
    const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;

    const VREG: u32 = 1;
    const VDIR: u32 = 2;

    #[repr(C)]
    struct AttrList {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    unsafe extern "C" {
        fn getattrlistbulk(
            dirfd: libc::c_int,
            attrlist: *mut AttrList,
            attrbuf: *mut libc::c_void,
            bufsize: libc::size_t,
            options: u64,
        ) -> libc::c_int;
    }

    struct FdGuard(libc::c_int);
    impl Drop for FdGuard {
        fn drop(&mut self) {
            if self.0 >= 0 {
                // SAFETY: owned directory descriptor opened via `libc::open`.
                unsafe {
                    libc::close(self.0);
                }
            }
        }
    }

    let path_bytes = item.path.as_os_str().as_bytes();
    if path_bytes.contains(&0) {
        return MacosBulkOutcome::Fallback;
    }
    cpath_buf.clear();
    cpath_buf.extend_from_slice(path_bytes);
    cpath_buf.push(0);

    // SAFETY: `cpath_buf` is a valid NUL-terminated path string without interior NULs.
    let fd = unsafe {
        libc::open(
            cpath_buf.as_ptr().cast::<libc::c_char>(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::EACCES | libc::EPERM | libc::ENOENT | libc::ENOTDIR) => {
                MacosBulkOutcome::AccessError(err.to_string())
            }
            _ => MacosBulkOutcome::Fallback,
        };
    }
    let _fd_guard = FdGuard(fd);

    let mut commonattr = ATTR_CMN_RETURNED_ATTRS
        | ATTR_CMN_NAME
        | ATTR_CMN_DEVID
        | ATTR_CMN_OBJTYPE
        | ATTR_CMN_MODTIME
        | ATTR_CMN_FLAGS
        | ATTR_CMN_FILEID
        | ATTR_CMN_ERROR;
    if ctx.stale_cutoff.is_some() {
        commonattr |= ATTR_CMN_ACCTIME;
    }

    let mut attrlist = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr,
        volattr: 0,
        dirattr: ATTR_DIR_MOUNTSTATUS,
        fileattr: ATTR_FILE_LINKCOUNT | ATTR_FILE_ALLOCSIZE | ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };

    let read_u32 = |slice: &[u8], off: &mut usize, end: usize| -> Option<u32> {
        let next = off.checked_add(4)?;
        if next > end {
            return None;
        }
        let v = u32::from_ne_bytes([
            slice[*off],
            slice[*off + 1],
            slice[*off + 2],
            slice[*off + 3],
        ]);
        *off = next;
        Some(v)
    };
    let read_i32 = |slice: &[u8], off: &mut usize, end: usize| -> Option<i32> {
        Some(read_u32(slice, off, end)? as i32)
    };
    let read_u64 = |slice: &[u8], off: &mut usize, end: usize| -> Option<u64> {
        let next = off.checked_add(8)?;
        if next > end {
            return None;
        }
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&slice[*off..next]);
        *off = next;
        Some(u64::from_ne_bytes(arr))
    };
    let read_i64 = |slice: &[u8], off: &mut usize, end: usize| -> Option<i64> {
        Some(read_u64(slice, off, end)? as i64)
    };

    let mut pending_subdirs = Vec::new();
    let mut direct_files = Vec::new();
    let mut dir_files = 0u64;
    let mut dir_bytes = 0u64;
    let mut dir_alloc = 0u64;
    let mut processed_any_batch = false;
    let has_excluder = !ctx.excluder.is_empty();
    let track_direct = item.depth <= 1;
    let child_depth = item.depth.saturating_add(1);

    loop {
        if ctx.cancel_flag.load(Ordering::Relaxed) {
            break;
        }
        // SAFETY: `fd` is open, `attrlist` and `buf` are valid writable buffers.
        let count = unsafe {
            getattrlistbulk(
                fd,
                &mut attrlist,
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                0,
            )
        };
        if count == 0 {
            break;
        }
        if count < 0 {
            let err = io::Error::last_os_error();
            if !processed_any_batch
                && matches!(
                    err.raw_os_error(),
                    Some(libc::ENOTSUP | libc::ENOSYS | libc::EINVAL)
                )
            {
                return MacosBulkOutcome::Fallback;
            }
            if !processed_any_batch {
                return MacosBulkOutcome::AccessError(err.to_string());
            }
            arena.skipped_dirs.push((item.worker_id, item.local_idx));
            break;
        }
        processed_any_batch = true;

        let mut cursor = 0usize;
        for _ in 0..count {
            if ctx.cancel_flag.load(Ordering::Relaxed) {
                break;
            }
            let entry_start = cursor;
            let Some(entry_len) = read_u32(buf, &mut cursor, buf.len()).map(|v| v as usize) else {
                break;
            };
            if entry_len < 24 || entry_start.saturating_add(entry_len) > buf.len() {
                break;
            }
            let entry_end = entry_start + entry_len;

            let (Some(ret_cmn), Some(_ret_vol), Some(ret_dir), Some(ret_file), Some(_ret_fork)) = (
                read_u32(buf, &mut cursor, entry_end),
                read_u32(buf, &mut cursor, entry_end),
                read_u32(buf, &mut cursor, entry_end),
                read_u32(buf, &mut cursor, entry_end),
                read_u32(buf, &mut cursor, entry_end),
            ) else {
                cursor = entry_end;
                continue;
            };

            // Per Apple `man 2 getattrlistbulk`: ATTR_CMN_ERROR is always packed IMMEDIATELY
            // after ATTR_CMN_RETURNED_ATTRS (before ATTR_CMN_NAME).
            let entry_err = if (ret_cmn & ATTR_CMN_ERROR) != 0 {
                read_u32(buf, &mut cursor, entry_end).unwrap_or(0)
            } else {
                0
            };

            let mut name_slice: &[u8] = &[];
            if (ret_cmn & ATTR_CMN_NAME) != 0 {
                let ref_base = cursor;
                if let (Some(data_off), Some(data_len)) = (
                    read_i32(buf, &mut cursor, entry_end),
                    read_u32(buf, &mut cursor, entry_end),
                ) && data_off >= 0
                {
                    let start = ref_base.saturating_add(data_off as usize);
                    let end = start.saturating_add(data_len as usize);
                    if end <= entry_end {
                        let raw = &buf[start..end];
                        let trimmed = raw
                            .iter()
                            .position(|&b| b == 0)
                            .map_or(raw, |nul| &raw[..nul]);
                        name_slice = trimmed;
                    }
                }
            }

            let dev = if (ret_cmn & ATTR_CMN_DEVID) != 0 {
                read_i32(buf, &mut cursor, entry_end).unwrap_or(0) as u64
            } else {
                ctx.root_dev
            };
            let obj_type = if (ret_cmn & ATTR_CMN_OBJTYPE) != 0 {
                read_u32(buf, &mut cursor, entry_end).unwrap_or(0)
            } else {
                0
            };
            let (mtime, mtime_nsec) = if (ret_cmn & ATTR_CMN_MODTIME) != 0 {
                let sec = read_i64(buf, &mut cursor, entry_end).unwrap_or(0);
                let nsec = read_i64(buf, &mut cursor, entry_end)
                    .unwrap_or(0)
                    .clamp(0, 999_999_999) as u32;
                (sec, nsec)
            } else {
                (0, 0)
            };
            let atime = if (ret_cmn & ATTR_CMN_ACCTIME) != 0 {
                let sec = read_i64(buf, &mut cursor, entry_end).unwrap_or(0);
                let _ = read_i64(buf, &mut cursor, entry_end);
                sec
            } else {
                mtime
            };
            let flags = if (ret_cmn & ATTR_CMN_FLAGS) != 0 {
                read_u32(buf, &mut cursor, entry_end).unwrap_or(0)
            } else {
                0
            };
            let ino = if (ret_cmn & ATTR_CMN_FILEID) != 0 {
                read_u64(buf, &mut cursor, entry_end).unwrap_or(0)
            } else {
                0
            };

            let dir_mountstatus = if (ret_dir & ATTR_DIR_MOUNTSTATUS) != 0 {
                read_u32(buf, &mut cursor, entry_end).unwrap_or(0)
            } else {
                0
            };

            let nlink = if (ret_file & ATTR_FILE_LINKCOUNT) != 0 {
                u64::from(read_u32(buf, &mut cursor, entry_end).unwrap_or(1))
            } else {
                1
            };
            let alloc_size = if (ret_file & ATTR_FILE_ALLOCSIZE) != 0 {
                read_i64(buf, &mut cursor, entry_end).unwrap_or(0).max(0) as u64
            } else {
                0
            };
            let data_len = if (ret_file & ATTR_FILE_DATALENGTH) != 0 {
                read_i64(buf, &mut cursor, entry_end).unwrap_or(0).max(0) as u64
            } else {
                0
            };

            cursor = entry_end;

            if entry_err != 0 || name_slice.is_empty() || name_slice == b"." || name_slice == b".."
            {
                if entry_err != 0 {
                    arena.skipped_dirs.push((item.worker_id, item.local_idx));
                }
                continue;
            }

            if obj_type == VDIR {
                let name_lossy = String::from_utf8_lossy(name_slice);
                let entry_path = item.path.join(OsStr::from_bytes(name_slice));
                if is_virtual_system_dir(&entry_path) {
                    continue;
                }
                if ctx.root_is_slash && entry_path == Path::new("/System/Volumes/Data") {
                    continue;
                }
                if ctx.root_is_macos_data && (flags & SF_FIRMLINK) != 0 {
                    continue;
                }
                if ctx.opts.skip_snapshots && is_snapshot_dir_name(&name_lossy) {
                    if ctx.opts.product == ProductKind::SynDirStat && ctx.opts.scan_dsm_internals {
                        arena.snapshot_roots.push(entry_path);
                    }
                    continue;
                }
                if !ctx.opts.scan_dsm_internals && is_known_dsm_internal_dir(&name_lossy) {
                    continue;
                }
                if has_excluder && ctx.excluder.matches(&entry_path, &name_lossy) {
                    arena.skipped_dirs.push((item.worker_id, item.local_idx));
                    continue;
                }
                if ctx.opts.one_filesystem
                    && ((dir_mountstatus & (DIR_MNTSTATUS_MNTPOINT | DIR_MNTSTATUS_TRIGGER)) != 0
                        || should_skip_mount_boundary(&entry_path, dev, ctx.root_dev, ctx.mounts))
                {
                    continue;
                }
                if !ctx.mark_dir_visited(dev, ino) {
                    continue;
                }

                let (name_off, name_len) = arena.push_name(name_slice);
                let dev_idx = arena.intern_dev(dev);
                let child_local = arena.nodes.len() as u32;
                let is_recycle = is_recycle_dir_name(&name_lossy);
                let is_syno_meta = name_lossy == "@eaDir" || name_lossy == "@syno_ea";
                let child_in_dsm = item.in_dsm_or_bloat || is_dsm_system_or_bloat_dir(&name_lossy);

                arena.nodes.push(RawNode::new(
                    item.worker_id,
                    item.local_idx,
                    0,
                    0,
                    mtime,
                    mtime_nsec,
                    ino,
                    dev_idx,
                    name_off,
                    name_len,
                    true,
                    is_recycle,
                    is_syno_meta,
                    false,
                    false,
                ));
                pending_subdirs.push(WorkItem {
                    path: entry_path,
                    worker_id,
                    local_idx: child_local,
                    in_dsm_or_bloat: child_in_dsm,
                    branch_idx: item.branch_idx,
                    sub_idx: item.sub_idx,
                    depth: child_depth,
                });
            } else if obj_type == VREG {
                if has_excluder {
                    let name_lossy = String::from_utf8_lossy(name_slice);
                    let entry_path = item.path.join(OsStr::from_bytes(name_slice));
                    if ctx.excluder.matches(&entry_path, &name_lossy) {
                        arena.skipped_dirs.push((item.worker_id, item.local_idx));
                        continue;
                    }
                }

                let is_cloud = (flags & SF_DATALESS) != 0;
                let (allocated, is_dup_hardlink) = compute_allocated_raw(
                    nlink,
                    alloc_size,
                    dev,
                    ino,
                    data_len,
                    is_cloud,
                    ctx.seen_inodes,
                );
                if is_cloud {
                    arena.cloud_only_files = arena.cloud_only_files.saturating_add(1);
                    arena.cloud_only_bytes = arena.cloud_only_bytes.saturating_add(data_len);
                }
                if is_dup_hardlink {
                    ctx.hardlink_saved_bytes
                        .fetch_add(data_len, Ordering::Relaxed);
                }

                if !item.in_dsm_or_bloat
                    && let Some(cutoff) = ctx.stale_cutoff
                    && atime.max(mtime) < cutoff
                {
                    arena.stale_bytes = arena.stale_bytes.saturating_add(data_len);
                    arena.stale_files = arena.stale_files.saturating_add(1);
                }

                dir_files += 1;
                dir_bytes = dir_bytes.saturating_add(data_len);
                dir_alloc = dir_alloc.saturating_add(allocated);

                let (name_off, name_len) = arena.push_name(name_slice);
                let dev_idx = arena.intern_dev(dev);
                if track_direct {
                    direct_files.push(LiveDirectFile {
                        name_off,
                        name_len,
                        bytes: data_len,
                        allocated,
                    });
                }
                arena.nodes.push(RawNode::new(
                    item.worker_id,
                    item.local_idx,
                    data_len,
                    allocated,
                    mtime,
                    mtime_nsec,
                    ino,
                    dev_idx,
                    name_off,
                    name_len,
                    false,
                    false,
                    false,
                    false,
                    false,
                ));
            }
        }
    }

    MacosBulkOutcome::Done(DirScanResult {
        pending_subdirs,
        dir_files,
        dir_bytes,
        dir_alloc,
        direct_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::BloatCategory;
    use crate::platform::{ExtentSummary, MockPlatform, RealPlatform};
    #[cfg(unix)]
    use crate::tree_json::write_snapshot_json;
    use std::fs::{File, FileTimes};
    use std::time::SystemTime;

    #[test]
    fn scans_bloat_hardlinks_symlinks_excludes_and_stale_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::create_dir_all(root.join("@synologydrive")).unwrap();
        fs::create_dir_all(root.join("#recycle")).unwrap();
        fs::create_dir_all(root.join("@eaDir")).unwrap();
        fs::create_dir_all(root.join("@docker/overlay2")).unwrap();
        fs::create_dir_all(root.join("#snapshot/snap1")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join("media")).unwrap();

        fs::write(root.join("@synologydrive/chunk.bin"), vec![1u8; 1000]).unwrap();
        fs::write(root.join("#recycle/old.mkv"), vec![2u8; 2000]).unwrap();
        fs::write(root.join("@eaDir/thumb.jpg"), vec![3u8; 500]).unwrap();
        fs::write(root.join("@docker/overlay2/layer.tar"), vec![4u8; 4000]).unwrap();
        fs::write(root.join("#snapshot/snap1/dup.bin"), vec![5u8; 8000]).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), vec![6u8; 9000]).unwrap();

        // 400-day-old regular user file
        let stale_path = root.join("media/archive.bin");
        fs::write(&stale_path, vec![7u8; 1500]).unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(400 * 86_400);
        let f = File::options().write(true).open(&stale_path).unwrap();
        f.set_times(
            FileTimes::new()
                .set_accessed(old_time)
                .set_modified(old_time),
        )
        .unwrap();

        // Hardlinked pair (16 KiB ensures distinct disk blocks on APFS/ext4/btrfs)
        let hl1 = root.join("media/orig.dat");
        let hl2 = root.join("media/link.dat");
        fs::write(&hl1, vec![8u8; 16 * 1024]).unwrap();
        fs::hard_link(&hl1, &hl2).unwrap();

        // External symlink pointing outside root
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.bin"), vec![9u8; 50_000]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), root.join("escape_link")).unwrap();

        let scanner = Scanner::new(Arc::new(RealPlatform));
        let opts = ScanOptions {
            skip_snapshots: true,
            one_filesystem: true,
            scan_dsm_internals: true,
            stale_access_days: 365,
            exclude_patterns: vec!["node_modules".to_string()],
            estimated_bytes: 0,
            ..Default::default()
        };
        let snap = scanner.scan_path(root, opts).unwrap();

        let expected_active_bytes = 1000 + 2000 + 500 + 4000 + 1500 + (16 * 1024) + (16 * 1024);
        assert_eq!(snap.total_bytes, expected_active_bytes);
        assert_eq!(snap.total_files, 7);
        assert_eq!(snap.hardlink_saved_bytes, 16 * 1024);
        assert_eq!(snap.recycle_bytes, 2000);
        assert_eq!(snap.syno_meta_bytes, 500);

        let drive = snap
            .bloat_report
            .get(BloatCategory::SynologyDrive)
            .expect("missing SynologyDrive bloat entry");
        assert_eq!(drive.logical_bytes, 1000);
        assert_eq!(drive.file_count, 1);

        let recycle = snap
            .bloat_report
            .get(BloatCategory::RecycleBin)
            .expect("missing RecycleBin bloat entry");
        assert_eq!(recycle.logical_bytes, 2000);
        assert_eq!(recycle.file_count, 1);

        let ea = snap
            .bloat_report
            .get(BloatCategory::SynoMetadata)
            .expect("missing SynoMetadata bloat entry");
        assert_eq!(ea.logical_bytes, 500);
        assert_eq!(ea.file_count, 1);

        let docker = snap
            .bloat_report
            .get(BloatCategory::Docker)
            .expect("missing Docker bloat entry");
        assert_eq!(docker.logical_bytes, 4000);
        assert_eq!(docker.file_count, 1);

        let snaps = snap
            .bloat_report
            .get(BloatCategory::Snapshots)
            .expect("missing Snapshots bloat entry");
        assert_eq!(snaps.logical_bytes, 8000);
        assert_eq!(snaps.file_count, 1);

        assert_eq!(snap.bloat_report.stale_bytes, 1500);
        assert_eq!(snap.bloat_report.stale_files, 1);
        assert_eq!(snap.bloat_report.stale_access_days, 365);

        // Root node had `node_modules` excluded, so has_skipped_children must be set
        assert!(snap.tree.node(snap.tree.root_id()).has_skipped_children());
        // `media` had no excluded/EACCES children, so has_skipped_children must be false
        let media_id = snap
            .tree
            .children(snap.tree.root_id())
            .iter()
            .copied()
            .find(|&id| snap.tree.name_lossy(id) == "media")
            .unwrap();
        assert!(!snap.tree.node(media_id).has_skipped_children());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_filename_serializes_lossy_json_while_preserving_raw_os_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let raw_bytes = b"bad_\xff_name.bin";
        let raw_name = OsStr::from_bytes(raw_bytes);
        let raw_path = root.join(raw_name);

        let scanner = Scanner::new(Arc::new(RealPlatform));

        match fs::write(&raw_path, vec![42u8; 128]) {
            Ok(()) => {
                let snap = scanner.scan_path(root, ScanOptions::default()).unwrap();
                let mut json_buf = Vec::new();
                write_snapshot_json(&mut json_buf, &snap, 0, true).unwrap();
                let json_str =
                    String::from_utf8(json_buf).expect("JSON output must be valid UTF-8");
                assert!(
                    json_str.contains("bad_\u{fffd}_name.bin"),
                    "expected replacement char in JSON: {json_str}"
                );
                let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
                assert_eq!(
                    parsed["root"]["children"][0]["name"].as_str(),
                    Some("bad_\u{fffd}_name.bin")
                );

                let child_id = snap.tree.children(snap.tree.root_id())[0];
                let os_path = snap.tree.node_os_path(child_id, root);
                assert_eq!(os_path.file_name().unwrap(), raw_name);
                assert_eq!(fs::metadata(&os_path).unwrap().len(), 128);
            }
            Err(e) if e.raw_os_error() == Some(libc::EILSEQ) => {
                // macOS APFS forbids non-UTF8 bytes on disk; verify ScanTree + write_snapshot_json +
                // node_os_path -> fs::metadata preserves raw 0xff all the way to the OS syscall.
                let mut builder = ScanTreeBuilder::default();
                let (r_off, r_len) = builder.push_name(b"root");
                builder.nodes.push(ArenaNode::new(
                    true,
                    128,
                    4096,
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
                let (c_off, c_len) = builder.push_name(raw_bytes);
                builder.nodes.push(ArenaNode::new(
                    false,
                    128,
                    4096,
                    0,
                    0,
                    2,
                    0,
                    c_off,
                    c_len,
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
                let snap = ScanSnapshot {
                    id: "apfs-fallback".to_string(),
                    created_at: now_rfc3339(),
                    volume_path: "/".to_string(),
                    root_path: root.to_string_lossy().into_owned(),
                    total_bytes: 128,
                    total_allocated: 4096,
                    total_files: 1,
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
                    bloat_report: Default::default(),
                    tree: Arc::new(tree),
                };

                let mut json_buf = Vec::new();
                write_snapshot_json(&mut json_buf, &snap, 0, true).unwrap();
                let json_str =
                    String::from_utf8(json_buf).expect("JSON output must be valid UTF-8");
                assert!(json_str.contains("bad_\u{fffd}_name.bin"));

                let child_id = snap.tree.children(snap.tree.root_id())[0];
                let os_path = snap.tree.node_os_path(child_id, root);
                assert_eq!(os_path.file_name().unwrap(), raw_name);
                // On APFS the file wasn't created due to EILSEQ; verify the OS path preserves raw 0xff.
                let meta_err = fs::metadata(&os_path).unwrap_err();
                assert!(matches!(
                    meta_err.raw_os_error(),
                    Some(libc::EILSEQ | libc::ENOENT)
                ));
            }
            Err(e) => panic!("unexpected fs::write error: {e}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn inaccessible_directory_records_error_and_marks_skipped_children() {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: `geteuid()` has no preconditions and is thread-safe.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let parent = root.join("album");
        let locked = parent.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(parent.join("track.flac"), vec![1u8; 2048]).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let scanner = Scanner::new(Arc::new(RealPlatform));
        let snap = scanner.scan_path(root, ScanOptions::default()).unwrap();

        // Restore permissions so TempDir cleanup succeeds cleanly.
        let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o755));

        assert_eq!(snap.inaccessible_dirs, 1);
        assert_eq!(snap.access_errors.len(), 1);
        assert!(snap.tree.node(snap.tree.root_id()).has_skipped_children());

        let album_id = snap
            .tree
            .children(snap.tree.root_id())
            .iter()
            .copied()
            .find(|&id| snap.tree.name_lossy(id) == "album")
            .unwrap();
        assert!(snap.tree.node(album_id).has_skipped_children());

        let locked_id = snap
            .tree
            .children(album_id)
            .iter()
            .copied()
            .find(|&id| snap.tree.name_lossy(id) == "locked")
            .unwrap();
        assert!(snap.tree.node(locked_id).has_error());
        assert!(snap.tree.node_error(locked_id).is_some());
    }

    #[test]
    fn scanner_cancel_and_concurrent_scan_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for i in 0..30 {
            let sub = root.join(format!("d_{i:02}"));
            fs::create_dir_all(&sub).unwrap();
            for j in 0..20 {
                fs::write(sub.join(format!("f_{j:02}.dat")), b"data").unwrap();
            }
        }

        let scanner = Arc::new(Scanner::new(Arc::new(RealPlatform)));
        let s2 = Arc::clone(&scanner);
        let root_clone = root.to_path_buf();
        let handle = std::thread::spawn(move || s2.scan_path(&root_clone, ScanOptions::default()));

        // Wait briefly for scan to become active or finish.
        for _ in 0..200 {
            if scanner.is_active() {
                // Concurrent scan attempt while active should return AlreadyInProgress
                let dup = scanner.scan_path(root, ScanOptions::default());
                if let Err(ScanError::AlreadyInProgress) = dup {
                    scanner.cancel();
                    break;
                }
                scanner.cancel();
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        let res = handle.join().unwrap();
        assert!(matches!(res, Ok(_) | Err(ScanError::Cancelled)));
        assert!(!scanner.is_active());
    }

    #[test]
    fn btrfs_subvolumes_traverse_while_mount_points_stop() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("photos")).unwrap();
        fs::create_dir_all(root.join("usb_mount")).unwrap();
        fs::write(root.join("photos/pic.jpg"), vec![1u8; 512]).unwrap();
        fs::write(root.join("usb_mount/ext.bin"), vec![2u8; 4096]).unwrap();

        let platform = Arc::new(
            MockPlatform::default()
                .with_mount_point(root)
                .with_mount_point(root.join("usb_mount")),
        );
        let scanner = Scanner::new(platform);
        let snap = scanner
            .scan_path(
                root,
                ScanOptions {
                    one_filesystem: true,
                    ..ScanOptions::default()
                },
            )
            .unwrap();
        assert_eq!(snap.total_files, 1);
        assert_eq!(snap.total_bytes, 512);

        let mounts = HashSet::from([PathBuf::from("/"), PathBuf::from("/volume1")]);
        assert!(!should_skip_mount_boundary(
            Path::new("/volume1/photos"),
            99,
            42,
            &mounts
        ));
        let mounts_with_usb = HashSet::from([
            PathBuf::from("/"),
            PathBuf::from("/volume1"),
            PathBuf::from("/volume1/usb_mount"),
        ]);
        assert!(should_skip_mount_boundary(
            Path::new("/volume1/usb_mount"),
            100,
            42,
            &mounts_with_usb
        ));
        assert!(should_skip_mount_boundary(
            Path::new("/mnt/other"),
            100,
            42,
            &HashSet::new()
        ));
    }

    #[test]
    fn snapshot_bloat_respects_fiemap_shared_extents_without_polluting_user_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::create_dir_all(root.join("#snapshot/GMT+00")).unwrap();
        fs::write(root.join("docs/a.txt"), vec![1u8; 1024]).unwrap();
        let snap_file = root.join("#snapshot/GMT+00/a.txt");
        fs::write(&snap_file, vec![1u8; 4096]).unwrap();

        let platform = Arc::new(MockPlatform::default().with_extent(
            &snap_file,
            ExtentSummary {
                first_lba: 100,
                physical_non_shared: 512,
                shared_bytes: 3584,
                extent_digest: None,
            },
        ));
        let scanner = Scanner::new(platform);
        let snap = scanner
            .scan_path(
                root,
                ScanOptions {
                    skip_snapshots: true,
                    scan_dsm_internals: true,
                    ..ScanOptions::default()
                },
            )
            .unwrap();

        assert_eq!(snap.total_files, 1);
        assert_eq!(snap.total_bytes, 1024);
        let snap_entry = snap.bloat_report.get(BloatCategory::Snapshots).unwrap();
        assert_eq!(snap_entry.logical_bytes, 4096);
        assert_eq!(snap_entry.allocated_bytes, 512);
        assert_eq!(snap_entry.file_count, 1);
    }

    #[test]
    fn scanner_handles_missing_and_non_dir_paths_and_subscribes_progress() {
        let scanner = Scanner::new(Arc::new(RealPlatform));
        let mut rx = scanner.subscribe();

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("single.txt");
        fs::write(&file, b"hello").unwrap();

        assert!(matches!(
            scanner.scan_path(&dir.path().join("does_not_exist"), ScanOptions::default()),
            Err(ScanError::PathNotFound(_))
        ));
        assert!(matches!(
            scanner.scan_path(&file, ScanOptions::default()),
            Err(ScanError::NotADirectory(_))
        ));

        fs::write(dir.path().join("ok.txt"), b"world").unwrap();
        let snap = scanner
            .scan_path(dir.path(), ScanOptions::default())
            .unwrap();
        assert!(!scanner.is_active());
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert!(
            events.iter().any(|e| e.phase == ScanPhase::Scanning),
            "expected Scanning phase event"
        );
        assert!(
            events.iter().any(|e| e.phase == ScanPhase::Merging),
            "expected Merging phase event"
        );
        assert!(
            events.iter().any(|e| e.phase == ScanPhase::Saving),
            "expected Saving phase event"
        );
        let final_prog = events.last().expect("at least one progress event");
        assert!(!final_prog.active);
        assert_eq!(final_prog.phase, ScanPhase::Idle);
        assert!(final_prog.has_result);
        assert_eq!(final_prog.snapshot_id, snap.id);
    }

    #[test]
    fn exclude_matcher_handles_globs_and_prefixes() {
        let m = ExcludeMatcher::compile(&[
            "*.tmp".to_string(),
            "/volume1/scratch".to_string(),
            "cache-[0-9]".to_string(),
        ]);
        assert!(m.matches(Path::new("/a/b/foo.tmp"), "foo.tmp"));
        assert!(m.matches(Path::new("/volume1/scratch/file"), "file"));
        assert!(!m.matches(Path::new("/volume1/scratch2/file"), "file"));
        assert!(m.matches(Path::new("/a/cache-3"), "cache-3"));
        assert!(!m.matches(Path::new("/a/cache-x"), "cache-x"));
    }

    #[test]
    fn respects_skip_snapshots_false_and_scan_dsm_internals_false() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("#snapshot/s1")).unwrap();
        fs::create_dir_all(root.join("#recycle")).unwrap();
        fs::create_dir_all(root.join("@docker")).unwrap();
        fs::write(root.join("#snapshot/s1/a.bin"), vec![1u8; 500]).unwrap();
        fs::write(root.join("#recycle/b.bin"), vec![2u8; 300]).unwrap();
        fs::write(root.join("@docker/c.bin"), vec![3u8; 700]).unwrap();
        fs::write(root.join("live.bin"), vec![4u8; 200]).unwrap();

        let scanner = Scanner::new(Arc::new(RealPlatform));

        let with_snaps = scanner
            .scan_path(
                root,
                ScanOptions {
                    skip_snapshots: false,
                    scan_dsm_internals: true,
                    ..ScanOptions::default()
                },
            )
            .unwrap();
        assert_eq!(with_snaps.total_bytes, 500 + 300 + 700 + 200);
        assert_eq!(
            with_snaps
                .bloat_report
                .get(BloatCategory::Snapshots)
                .unwrap()
                .logical_bytes,
            500
        );

        let no_internals = scanner
            .scan_path(
                root,
                ScanOptions {
                    skip_snapshots: true,
                    scan_dsm_internals: false,
                    ..ScanOptions::default()
                },
            )
            .unwrap();
        assert_eq!(no_internals.total_bytes, 300 + 200);
        assert_eq!(no_internals.recycle_bytes, 300);
        assert!(no_internals.bloat_report.entries.is_empty());
    }

    #[test]
    fn cancelled_scan_retains_error_and_emits_single_terminal_progress() {
        use crate::platform::{ExtentSummary, PoolInfo};
        use std::sync::OnceLock;

        struct CancelOnMountCheckPlatform {
            scanner: OnceLock<Arc<Scanner>>,
        }

        impl PlatformOps for CancelOnMountCheckPlatform {
            fn pool_for_dev(&self, dev: u64, path: &Path) -> PoolInfo {
                PoolInfo {
                    id: dev,
                    mount_path: path.to_string_lossy().into_owned(),
                    fs_type: "mock".to_string(),
                    is_rotational: false,
                }
            }

            fn inspect_extents(
                &self,
                _path: &Path,
                logical_size: u64,
            ) -> io::Result<ExtentSummary> {
                Ok(ExtentSummary {
                    first_lba: 0,
                    physical_non_shared: logical_size,
                    shared_bytes: 0,
                    extent_digest: None,
                })
            }

            fn dedupe_extents(&self, _keeper: &Path, _target: &Path, _len: u64) -> io::Result<u64> {
                Err(io::Error::new(io::ErrorKind::Unsupported, "mock"))
            }

            fn mount_points(&self) -> HashSet<PathBuf> {
                if let Some(s) = self.scanner.get() {
                    s.cancel();
                }
                HashSet::new()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file.bin"), b"payload").unwrap();

        let platform = Arc::new(CancelOnMountCheckPlatform {
            scanner: OnceLock::new(),
        });
        let scanner = Arc::new(Scanner::new(platform.clone()));
        platform.scanner.set(Arc::clone(&scanner)).ok();

        let mut rx = scanner.subscribe();
        let res = scanner.scan_path(dir.path(), ScanOptions::default());
        assert!(matches!(res, Err(ScanError::Cancelled)));
        assert!(!scanner.is_active());
        assert_eq!(scanner.status().error, ScanError::Cancelled.to_string());

        let mut terminal_events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if !ev.active {
                terminal_events.push(ev);
            }
        }
        assert_eq!(terminal_events.len(), 1);
        assert_eq!(terminal_events[0].error, ScanError::Cancelled.to_string());
    }

    #[test]
    fn unknown_dtype_falls_back_to_metadata_for_dirs_files_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("subdir");
        let file = dir.path().join("file.bin");
        fs::create_dir_all(&sub).unwrap();
        fs::write(&file, b"abc").unwrap();

        let dir_res = resolve_entry(EntryHint::Unknown, || fs::symlink_metadata(&sub)).unwrap();
        assert!(matches!(dir_res, ResolvedEntry::Dir(Some(m)) if m.is_dir()));

        let file_res = resolve_entry(EntryHint::Unknown, || fs::symlink_metadata(&file)).unwrap();
        assert!(matches!(file_res, ResolvedEntry::File(Some(m)) if m.is_file()));

        #[cfg(unix)]
        {
            let link = dir.path().join("link_to_sub");
            std::os::unix::fs::symlink(&sub, &link).unwrap();
            let link_res =
                resolve_entry(EntryHint::Unknown, || fs::symlink_metadata(&link)).unwrap();
            assert!(matches!(link_res, ResolvedEntry::Skip));
        }

        let err_res = resolve_entry(EntryHint::Unknown, || {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        assert!(err_res.is_err());
    }

    #[test]
    fn exclude_matcher_supports_windows_prefixes_and_scan_dsm_internals_preserves_at_types() {
        let m = ExcludeMatcher::compile(&[r"C:\Users\Alice\AppData".to_string()]);
        assert!(m.matches(Path::new(r"c:/users/alice/appdata/local/tmp"), "tmp"));
        assert!(m.matches(Path::new(r"C:\USERS\ALICE\APPDATA"), "APPDATA"));
        assert!(!m.matches(Path::new(r"C:\Users\Alice\AppData2\x"), "x"));

        // scan_dsm_internals=false skips @docker but keeps node_modules/@types!
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("node_modules/@types")).unwrap();
        fs::create_dir_all(dir.path().join("@docker")).unwrap();
        fs::create_dir_all(dir.path().join("$Recycle.Bin")).unwrap();
        fs::write(
            dir.path().join("node_modules/@types/index.d.ts"),
            vec![1u8; 400],
        )
        .unwrap();
        fs::write(dir.path().join("@docker/layer.bin"), vec![2u8; 600]).unwrap();
        fs::write(dir.path().join("$Recycle.Bin/old.bin"), vec![3u8; 250]).unwrap();

        let scanner = Scanner::new(Arc::new(RealPlatform));
        let snap = scanner
            .scan_path(
                dir.path(),
                ScanOptions {
                    scan_dsm_internals: false,
                    product: ProductKind::DirStat,
                    ..ScanOptions::default()
                },
            )
            .unwrap();
        assert_eq!(snap.total_bytes, 400 + 250);
        assert_eq!(snap.recycle_bytes, 250);

        // Snapshot directory names include System Volume Information and .timemachine.
        assert!(is_snapshot_dir_name("System Volume Information"));
        assert!(is_snapshot_dir_name("system volume information"));
        assert!(is_snapshot_dir_name(".timemachine"));
        assert!(is_virtual_system_root(Path::new("/proc")));
        assert!(is_virtual_system_root(Path::new("/proc/123")));
        assert!(is_virtual_system_root(Path::new("/sys/kernel")));
        assert!(!is_virtual_system_root(Path::new("/proc_backup")));
    }

    #[cfg(unix)]
    #[test]
    fn root_permission_denied_is_not_reported_as_path_not_found() {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: `geteuid()` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let locked_parent = dir.path().join("locked");
        let child = locked_parent.join("target");
        fs::create_dir_all(&child).unwrap();
        fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o000)).unwrap();

        let scanner = Scanner::new(Arc::new(RealPlatform));
        let err = scanner
            .scan_path(&child, ScanOptions::default())
            .unwrap_err();
        let _ = fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o755));

        assert!(
            matches!(err, ScanError::Io(ref ioe) if ioe.kind() == io::ErrorKind::PermissionDenied),
            "expected PermissionDenied Io error, got: {err:?}"
        );
    }

    #[test]
    fn work_item_guard_completes_on_panic_preventing_condvar_deadlock() {
        let q = WorkQueue::new(WorkItem {
            path: PathBuf::from("/tmp"),
            worker_id: 0,
            local_idx: 0,
            in_dsm_or_bloat: false,
            branch_idx: LIVE_BRANCH_NONE,
            sub_idx: LIVE_SUB_NONE,
            depth: 0,
        });
        let cancel = AtomicBool::new(false);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(_item) = q.pop(&cancel) {
                let _guard = WorkItemGuard::new(&q);
                panic!("simulated worker panic");
            }
        }));
        // Queue must cleanly return None rather than deadlocking forever.
        assert!(q.pop(&cancel).is_none());
    }

    #[test]
    fn live_tracker_scan_phase_and_estimate_populate_progress_accurately() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("big/sub_a")).unwrap();
        fs::create_dir_all(root.join("big/sub_b")).unwrap();
        fs::create_dir_all(root.join("small")).unwrap();
        fs::write(root.join("big/sub_a/v1.bin"), vec![1u8; 16_384]).unwrap();
        fs::write(root.join("big/sub_b/v2.bin"), vec![2u8; 8_192]).unwrap();
        fs::write(root.join("small/s.txt"), vec![3u8; 1_024]).unwrap();
        fs::write(root.join("top_file.dat"), vec![4u8; 4_096]).unwrap();

        let scanner = Scanner::new(Arc::new(RealPlatform));
        let mut rx = scanner.subscribe();
        let estimate = ScanEstimate {
            estimated_bytes: 30_000,
            estimated_allocated: 32_768,
            estimate_source: Some("previous_snapshot"),
            volume_used_bytes: 1_000_000,
        };

        let mut saving_status = None;
        let snap = scanner
            .start_scan_with_estimate(
                root,
                ScanOptions {
                    product: ProductKind::FinderStat,
                    ..ScanOptions::default()
                },
                estimate,
                |_| {
                    saving_status = Some(scanner.status());
                },
            )
            .unwrap();

        let st = saving_status.expect("on_complete hook must run");
        assert_eq!(st.phase, ScanPhase::Saving);
        assert_eq!(st.root_path, snap.root_path);
        assert_eq!(st.estimated_bytes, 30_000);
        assert_eq!(st.estimated_allocated, 32_768);
        assert_eq!(st.estimate_source.as_deref(), Some("previous_snapshot"));
        assert_eq!(st.volume_used_bytes, 1_000_000);
        assert_eq!(st.scanned_bytes, snap.total_bytes);
        assert_eq!(st.scanned_allocated, snap.total_allocated);
        assert_eq!(st.scanned_files, 4);

        // Live entries must be sorted descending by bytes with depth-2 children populated.
        assert_eq!(st.live_entries.len(), 3);
        assert_eq!(st.live_entries[0].name, "big");
        assert_eq!(st.live_entries[0].bytes, 16_384 + 8_192);
        assert_eq!(st.live_entries[0].files, 2);
        assert_eq!(st.live_entries[0].active_workers, 0);
        assert_eq!(st.live_entries[0].children.len(), 2);
        assert_eq!(st.live_entries[0].children[0].name, "sub_a");
        assert_eq!(st.live_entries[0].children[0].bytes, 16_384);
        assert_eq!(st.live_entries[0].children[1].name, "sub_b");
        assert_eq!(st.live_entries[0].children[1].bytes, 8_192);

        assert_eq!(st.live_entries[1].name, "top_file.dat");
        assert!(!st.live_entries[1].is_dir);
        assert_eq!(st.live_entries[1].bytes, 4_096);

        assert_eq!(st.live_entries[2].name, "small");
        assert_eq!(st.live_entries[2].bytes, 1_024);

        let mut phases = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            phases.push(ev.phase);
        }
        assert!(phases.contains(&ScanPhase::Scanning));
        assert!(phases.contains(&ScanPhase::Merging));
        assert!(phases.contains(&ScanPhase::Saving));
        assert_eq!(phases.last(), Some(&ScanPhase::Idle));
    }

    #[test]
    fn space_radar_runs_when_scan_dsm_internals_false_and_subtracts_nested_package_caches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Simulate macOS Library/Caches with nested Homebrew + pip + residual Safari cache,
        // plus a Rust project target vs an unrelated target folder.
        let caches = root.join("Library/Caches");
        fs::create_dir_all(caches.join("Homebrew")).unwrap();
        fs::create_dir_all(caches.join("pip")).unwrap();
        fs::create_dir_all(caches.join("com.apple.Safari")).unwrap();
        fs::write(caches.join("Homebrew/pkg.tar"), vec![1u8; 10_000]).unwrap();
        fs::write(caches.join("pip/wheel.whl"), vec![2u8; 4_000]).unwrap();
        fs::write(caches.join("com.apple.Safari/cache.db"), vec![3u8; 6_000]).unwrap();

        let rust_proj = root.join("code/mycrate");
        fs::create_dir_all(rust_proj.join("target/debug")).unwrap();
        fs::write(rust_proj.join("Cargo.toml"), b"[package]\nname=\"x\"\n").unwrap();
        fs::write(rust_proj.join("target/debug/app"), vec![4u8; 7_000]).unwrap();

        let non_rust = root.join("docs/target");
        fs::create_dir_all(&non_rust).unwrap();
        fs::write(non_rust.join("notes.txt"), vec![5u8; 3_000]).unwrap();

        let scanner = Scanner::new(Arc::new(RealPlatform));
        let snap = scanner
            .scan_path(
                root,
                ScanOptions {
                    scan_dsm_internals: false,
                    product: ProductKind::FinderStat,
                    ..ScanOptions::default()
                },
            )
            .unwrap();

        let pkg = snap
            .bloat_report
            .get(BloatCategory::PackageCaches)
            .expect("expected PackageCaches");
        assert_eq!(pkg.logical_bytes, 14_000);
        assert_eq!(pkg.file_count, 2);
        assert_eq!(pkg.reclaim_safety, "safe");

        let sys = snap
            .bloat_report
            .get(BloatCategory::SystemCaches)
            .expect("expected residual SystemCaches");
        assert_eq!(sys.logical_bytes, 6_000);
        assert_eq!(sys.file_count, 1);
        assert_eq!(sys.reclaim_safety, "inspect_only");

        let dev = snap
            .bloat_report
            .get(BloatCategory::DeveloperData)
            .expect("expected Rust target DeveloperData");
        assert_eq!(dev.logical_bytes, 7_000);
        assert_eq!(dev.file_count, 1);
        assert_eq!(dev.reclaim_safety, "safe");
    }
}
