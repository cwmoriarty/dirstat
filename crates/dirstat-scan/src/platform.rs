use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "macos")]
use std::ffi::CStr;

#[cfg(all(unix, any(target_os = "linux", test)))]
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(all(unix, any(target_os = "linux", test)))]
use std::os::unix::ffi::OsStringExt;

use serde::{Deserialize, Serialize};

pub type PoolId = u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolInfo {
    pub id: PoolId,
    pub mount_path: String,
    pub fs_type: String,
    pub is_rotational: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtentSummary {
    pub first_lba: u64,
    pub physical_non_shared: u64,
    pub shared_bytes: u64,
    pub extent_digest: Option<[u8; 16]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    pub device: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
}

pub trait PlatformOps: Send + Sync {
    fn pool_for_dev(&self, dev: u64, path: &Path) -> PoolInfo;
    fn inspect_extents(&self, path: &Path, logical_size: u64) -> io::Result<ExtentSummary>;
    /// Fast single-extent LBA lookup used for rotational HDD elevator sorting.
    /// Defaults to `inspect_extents().first_lba`, while `RealPlatform` on Linux issues
    /// a single `FS_IOC_FIEMAP` call with `fm_extent_count = 1`.
    fn first_lba(&self, path: &Path, logical_size: u64) -> io::Result<u64> {
        self.inspect_extents(path, logical_size)
            .map(|summary| summary.first_lba)
    }
    fn dedupe_extents(&self, keeper: &Path, target: &Path, len: u64) -> io::Result<u64>;
    fn mount_points(&self) -> HashSet<PathBuf>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RealPlatform;

impl PlatformOps for RealPlatform {
    fn pool_for_dev(&self, dev: u64, path: &Path) -> PoolInfo {
        real_pool_for_dev(dev, path)
    }

    fn inspect_extents(&self, path: &Path, logical_size: u64) -> io::Result<ExtentSummary> {
        real_inspect_extents(path, logical_size)
    }

    fn first_lba(&self, path: &Path, logical_size: u64) -> io::Result<u64> {
        real_first_lba(path, logical_size)
    }

    fn dedupe_extents(&self, keeper: &Path, target: &Path, len: u64) -> io::Result<u64> {
        real_dedupe_extents(keeper, target, len)
    }

    fn mount_points(&self) -> HashSet<PathBuf> {
        real_mount_points()
    }
}

#[derive(Debug, Default)]
pub struct MockPlatform {
    rotational: HashMap<u64, bool>,
    pools: HashMap<u64, PoolInfo>,
    extents: HashMap<PathBuf, ExtentSummary>,
    mounts: HashSet<PathBuf>,
    reflink_calls: Mutex<Vec<(PathBuf, PathBuf, u64)>>,
}

impl MockPlatform {
    pub fn with_rotational(mut self, dev: u64, is_rotational: bool) -> Self {
        self.rotational.insert(dev, is_rotational);
        self
    }

    pub fn with_pool(mut self, dev: u64, info: PoolInfo) -> Self {
        self.pools.insert(dev, info);
        self
    }

    pub fn with_extent(mut self, path: impl Into<PathBuf>, summary: ExtentSummary) -> Self {
        self.extents.insert(path.into(), summary);
        self
    }

    pub fn with_mount_point(mut self, path: impl Into<PathBuf>) -> Self {
        self.mounts.insert(path.into());
        self
    }

    pub fn recorded_reflinks(&self) -> Vec<(PathBuf, PathBuf, u64)> {
        self.reflink_calls.lock().expect("lock poisoned").clone()
    }
}

impl PlatformOps for MockPlatform {
    fn pool_for_dev(&self, dev: u64, path: &Path) -> PoolInfo {
        if let Some(info) = self.pools.get(&dev) {
            return info.clone();
        }
        PoolInfo {
            id: dev,
            mount_path: path.to_string_lossy().into_owned(),
            fs_type: "mock".to_string(),
            is_rotational: self.rotational.get(&dev).copied().unwrap_or(false),
        }
    }

    fn inspect_extents(&self, path: &Path, logical_size: u64) -> io::Result<ExtentSummary> {
        if let Some(summary) = self.extents.get(path) {
            return Ok(summary.clone());
        }
        Ok(ExtentSummary {
            first_lba: 0,
            physical_non_shared: logical_size,
            shared_bytes: 0,
            extent_digest: None,
        })
    }

    fn dedupe_extents(&self, keeper: &Path, target: &Path, len: u64) -> io::Result<u64> {
        self.reflink_calls.lock().expect("lock poisoned").push((
            keeper.to_path_buf(),
            target.to_path_buf(),
            len,
        ));
        Ok(len)
    }

    fn mount_points(&self) -> HashSet<PathBuf> {
        self.mounts.clone()
    }
}

pub fn is_network_fstype_name(fs_type: &str) -> bool {
    let lower = fs_type.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "nfs"
            | "nfs4"
            | "smbfs"
            | "smb"
            | "smb2"
            | "smb3"
            | "cifs"
            | "webdav"
            | "davfs"
            | "fuse.davfs"
            | "afpfs"
            | "sshfs"
            | "fuse.sshfs"
            | "fuse.rclone"
    )
}

#[cfg(any(target_os = "linux", test))]
fn unescape_proc_mount_field(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let oct = &bytes[i + 1..i + 4];
            if oct.iter().all(|b| (b'0'..=b'7').contains(b)) {
                let val = ((oct[0] - b'0') << 6) | ((oct[1] - b'0') << 3) | (oct[2] - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[cfg(any(target_os = "linux", test))]
fn path_from_escaped_field(raw: &str) -> PathBuf {
    let decoded = unescape_proc_mount_field(raw);
    #[cfg(unix)]
    {
        PathBuf::from(OsString::from_vec(decoded))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&decoded).into_owned())
    }
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_mounts(contents: &str) -> HashMap<PathBuf, MountEntry> {
    let mut map = HashMap::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_ascii_whitespace();
        let (Some(device_raw), Some(mount_raw), Some(fs_type)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let device = String::from_utf8_lossy(&unescape_proc_mount_field(device_raw)).into_owned();
        let mount_point = path_from_escaped_field(mount_raw);
        map.insert(
            mount_point.clone(),
            MountEntry {
                device,
                mount_point,
                fs_type: fs_type.to_string(),
            },
        );
    }
    map
}

fn existing_stat_target(dir: &Path) -> Result<PathBuf, String> {
    for ancestor in dir.ancestors() {
        let probe = if ancestor.as_os_str().is_empty() {
            Path::new(".")
        } else {
            ancestor
        };
        if probe.exists() {
            return Ok(probe.to_path_buf());
        }
    }
    Err(format!(
        "database directory {} has no existing ancestor",
        dir.display()
    ))
}

#[cfg(unix)]
fn path_to_cstring(path: &Path) -> Result<CString, String> {
    #[cfg(unix)]
    let bytes = path.as_os_str().as_bytes();
    #[cfg(not(unix))]
    let owned = path.to_string_lossy().into_owned();
    #[cfg(not(unix))]
    let bytes = owned.as_bytes();

    CString::new(bytes).map_err(|e| format!("invalid path {}: {e}", path.display()))
}

#[cfg(unix)]
fn statfs_for_path(path: &Path) -> Result<libc::statfs, String> {
    let c_path = path_to_cstring(path)?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is a valid aligned `statfs` buffer.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(format!(
            "statfs failed for {}: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `libc::statfs` succeeded and initialized the `statfs` struct.
    Ok(unsafe { stat.assume_init() })
}

#[cfg(any(target_os = "linux", test))]
fn reject_network_mount_from_proc_mounts(
    proc_mounts_contents: &str,
    canonical_target: &Path,
    requested_dir: &Path,
) -> Result<(), String> {
    let mounts = parse_proc_mounts(proc_mounts_contents);
    if let Some(entry) = longest_mount_for_path(&mounts, canonical_target)
        && is_network_fstype_name(&entry.fs_type)
    {
        return Err(format!(
            "refusing to place SQLite database on network filesystem ({}) at {}",
            entry.fs_type,
            requested_dir.display()
        ));
    }
    Ok(())
}

#[cfg(any(windows, test))]
pub(crate) fn is_windows_unc_path_str(s: &str) -> bool {
    if s.starts_with(r"\\?\UNC\") || s.starts_with(r"\\?\unc\") {
        return true;
    }
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(s);
    let norm = stripped.replace('/', "\\");
    norm.starts_with(r"\\")
}

pub fn ensure_local_db_dir(dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let raw_str = dir.to_string_lossy();
        if is_windows_unc_path_str(&raw_str) {
            return Err(format!(
                "refusing to place SQLite database on UNC network path at {}",
                dir.display()
            ));
        }
    }

    let target = existing_stat_target(dir)?;

    #[cfg(target_os = "linux")]
    {
        const NFS_SUPER_MAGIC: u64 = 0x6969;
        const SMB_SUPER_MAGIC: u64 = 0x517B;
        const SMB2_MAGIC_NUMBER: u64 = 0xFE53_4D42;
        const CIFS_MAGIC_NUMBER: u64 = 0xFF53_4D42;

        let stat = statfs_for_path(&target)?;
        #[allow(clippy::unnecessary_cast)]
        let f_type = (stat.f_type as u64) & 0xFFFF_FFFF;
        if matches!(
            f_type,
            NFS_SUPER_MAGIC | SMB_SUPER_MAGIC | SMB2_MAGIC_NUMBER | CIFS_MAGIC_NUMBER
        ) {
            return Err(format!(
                "refusing to place SQLite database on network filesystem (f_type=0x{f_type:x}) at {}",
                dir.display()
            ));
        }

        let canonical = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
        if let Ok(contents) = std::fs::read_to_string("/proc/mounts") {
            reject_network_mount_from_proc_mounts(&contents, &canonical, dir)?;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let stat = statfs_for_path(&target)?;
        // SAFETY: `f_fstypename` is a NUL-terminated C string populated by `libc::statfs`.
        let fs_name = unsafe { CStr::from_ptr(stat.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if is_network_fstype_name(&fs_name) {
            return Err(format!(
                "refusing to place SQLite database on network filesystem ({fs_name}) at {}",
                dir.display()
            ));
        }
        Ok(())
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumePathNameW};
        const DRIVE_REMOTE: u32 = 4;

        let canonical = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
        let canon_str = canonical.to_string_lossy();
        if is_windows_unc_path_str(&canon_str) {
            return Err(format!(
                "refusing to place SQLite database on UNC network path at {}",
                dir.display()
            ));
        }

        let probe_path = strip_extended_win_path(&canonical);
        let mut wide: Vec<u16> = probe_path.as_os_str().encode_wide().collect();
        wide.push(0);
        let mut vol_buf = vec![0u16; 260];
        // SAFETY: `wide` is NUL-terminated UTF-16 and `vol_buf` is valid writable storage.
        let ok = unsafe {
            GetVolumePathNameW(wide.as_ptr(), vol_buf.as_mut_ptr(), vol_buf.len() as u32)
        };
        let root_wide = if ok != 0 {
            let n = vol_buf.iter().position(|&c| c == 0).unwrap_or(0);
            let mut v = vol_buf[..n].to_vec();
            v.push(0);
            v
        } else {
            let s = probe_path.to_string_lossy();
            let b = s.as_bytes();
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                vec![u16::from(b[0]), u16::from(b':'), u16::from(b'\\'), 0]
            } else {
                return Ok(());
            }
        };
        // SAFETY: `root_wide` is NUL-terminated UTF-16.
        let dtype = unsafe { GetDriveTypeW(root_wide.as_ptr()) };
        if dtype == DRIVE_REMOTE {
            return Err(format!(
                "refusing to place SQLite database on remote network drive at {}",
                dir.display()
            ));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = target;
        Ok(())
    }
}

#[cfg(any(target_os = "linux", test))]
fn linux_dev_major_minor(dev: u64) -> (u32, u32) {
    let major = (((dev >> 8) & 0x0fff) | ((dev >> 32) & !0x0fff)) as u32;
    let minor = ((dev & 0x00ff) | ((dev >> 12) & !0x00ff)) as u32;
    (major, minor)
}

#[cfg(any(target_os = "linux", test))]
fn longest_mount_for_path<'a>(
    mounts: &'a HashMap<PathBuf, MountEntry>,
    path: &Path,
) -> Option<&'a MountEntry> {
    mounts
        .values()
        .filter(|entry| path.starts_with(&entry.mount_point))
        .max_by_key(|entry| entry.mount_point.as_os_str().len())
}

#[cfg(any(target_os = "linux", test))]
fn sysfs_block_is_rotational(block_dir: &Path) -> bool {
    const MAX_DEPTH: usize = 16;
    let mut stack = vec![(block_dir.to_path_buf(), 0usize)];
    let mut visited = HashSet::new();

    while let Some((dir, depth)) = stack.pop() {
        let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !visited.insert(canonical.clone()) {
            continue;
        }

        let slaves_dir = canonical.join("slaves");
        let mut pushed_slave = false;
        if depth < MAX_DEPTH
            && let Ok(entries) = std::fs::read_dir(&slaves_dir)
        {
            for entry in entries.flatten() {
                let slave_path = entry.path();
                if slave_path.exists() {
                    stack.push((slave_path, depth + 1));
                    pushed_slave = true;
                }
            }
        }

        if !pushed_slave {
            if let Ok(rot) = std::fs::read_to_string(canonical.join("queue/rotational")) {
                if rot.trim() == "1" {
                    return true;
                }
            } else if canonical.join("partition").exists()
                && let Some(parent) = canonical.parent()
                && let Ok(rot) = std::fs::read_to_string(parent.join("queue/rotational"))
                && rot.trim() == "1"
            {
                return true;
            }
        }
    }

    false
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_getfsstat() -> Vec<libc::statfs> {
    // SAFETY: passing null buffer with size 0 queries the active mount count without blocking.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Vec::new();
    }
    let cap = (count as usize).saturating_add(8);
    let mut entries: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed::<libc::statfs>() }; cap];
    let buf_bytes = cap.saturating_mul(std::mem::size_of::<libc::statfs>());
    let Ok(buf_len) = libc::c_int::try_from(buf_bytes) else {
        return Vec::new();
    };
    // SAFETY: `entries` is valid writable storage of `buf_len` bytes.
    let got = unsafe { libc::getfsstat(entries.as_mut_ptr(), buf_len, libc::MNT_NOWAIT) };
    if got <= 0 {
        return Vec::new();
    }
    entries.truncate((got as usize).min(cap));
    entries
}

#[cfg(target_os = "linux")]
fn real_mount_points() -> HashSet<PathBuf> {
    match std::fs::read_to_string("/proc/mounts") {
        Ok(contents) => parse_proc_mounts(&contents).into_keys().collect(),
        Err(_) => HashSet::new(),
    }
}

#[cfg(target_os = "macos")]
fn real_mount_points() -> HashSet<PathBuf> {
    use std::ffi::OsStr;
    let entries = macos_getfsstat();
    let mut out = HashSet::with_capacity(entries.len().max(1));
    for st in entries {
        // SAFETY: `f_mntonname` is a NUL-terminated C string populated by `getfsstat`.
        let cstr = unsafe { CStr::from_ptr(st.f_mntonname.as_ptr()) };
        let bytes = cstr.to_bytes();
        if !bytes.is_empty() {
            out.insert(PathBuf::from(OsStr::from_bytes(bytes)));
        }
    }
    if out.is_empty() {
        out.insert(PathBuf::from("/"));
    }
    out
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn real_mount_points() -> HashSet<PathBuf> {
    HashSet::from([PathBuf::from("/")])
}

#[cfg(target_os = "linux")]
fn real_pool_for_dev(dev: u64, path: &Path) -> PoolInfo {
    use std::os::unix::fs::MetadataExt;

    let mounts = std::fs::read_to_string("/proc/mounts")
        .map(|s| parse_proc_mounts(&s))
        .unwrap_or_default();
    let mount_entry = longest_mount_for_path(&mounts, path);
    let mount_path = mount_entry
        .map(|m| m.mount_point.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string());
    let fs_type = mount_entry
        .map(|m| m.fs_type.clone())
        .unwrap_or_else(|| "unknown".to_string());

    // Btrfs subvolumes use synthetic `major == 0` `st_dev`s; resolve backing block device from mount.
    let (pool_id, block_dev) = if let Some(entry) = mount_entry
        && let Ok(meta) = std::fs::metadata(&entry.device)
        && meta.rdev() != 0
    {
        (meta.rdev(), meta.rdev())
    } else {
        (dev, dev)
    };

    let (maj, min) = linux_dev_major_minor(block_dev);
    let sysfs_dir = PathBuf::from(format!("/sys/dev/block/{maj}:{min}"));
    let is_rotational = if maj > 0 && sysfs_dir.exists() {
        sysfs_block_is_rotational(&sysfs_dir)
    } else {
        // When major == 0 (e.g. unresolved Btrfs subvolume) or sysfs is absent,
        // default to conservative rotational single-reader scheduling.
        maj == 0
    };

    PoolInfo {
        id: pool_id,
        mount_path,
        fs_type,
        is_rotational,
    }
}

#[cfg(target_os = "macos")]
fn real_pool_for_dev(dev: u64, path: &Path) -> PoolInfo {
    let (mount_path, fs_type) = match existing_stat_target(path).and_then(|t| statfs_for_path(&t)) {
        Ok(stat) => {
            // SAFETY: `f_mntonname` and `f_fstypename` are NUL-terminated C strings from `statfs`.
            let mnt = unsafe { CStr::from_ptr(stat.f_mntonname.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: `f_fstypename` is a NUL-terminated C string from `statfs`.
            let fst = unsafe { CStr::from_ptr(stat.f_fstypename.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            (mnt, fst)
        }
        Err(_) => ("/".to_string(), "unknown".to_string()),
    };

    PoolInfo {
        id: dev,
        mount_path,
        fs_type,
        is_rotational: false,
    }
}

#[cfg(windows)]
fn real_pool_for_dev(dev: u64, path: &Path) -> PoolInfo {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetVolumeInformationW, GetVolumePathNameW,
        OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
    const PROPERTY_STANDARD_QUERY: u32 = 0;

    #[repr(C)]
    struct StoragePropertyQuery {
        property_id: u32,
        query_type: u32,
        additional_parameters: [u8; 1],
    }

    #[repr(C)]
    struct DeviceSeekPenaltyDescriptor {
        version: u32,
        size: u32,
        incurs_seek_penalty: u8,
    }

    let clean = strip_extended_win_path(path);
    let mut wide: Vec<u16> = clean.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut vol_buf = vec![0u16; 260];
    // SAFETY: valid NUL-terminated UTF-16 input and writable buffer.
    let ok_vol =
        unsafe { GetVolumePathNameW(wide.as_ptr(), vol_buf.as_mut_ptr(), vol_buf.len() as u32) };
    let mount_path = if ok_vol != 0 {
        let n = vol_buf.iter().position(|&c| c == 0).unwrap_or(0);
        OsString::from_wide(&vol_buf[..n])
            .to_string_lossy()
            .into_owned()
    } else {
        let s = clean.to_string_lossy();
        let b = s.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            format!("{}:\\", b[0] as char)
        } else {
            "\\".to_string()
        }
    };

    let mut root_wide: Vec<u16> = OsString::from(&mount_path).encode_wide().collect();
    root_wide.push(0);
    let mut serial: u32 = 0;
    let mut fs_buf = vec![0u16; 64];
    // SAFETY: valid buffers passed to GetVolumeInformationW.
    let ok_info = unsafe {
        GetVolumeInformationW(
            root_wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    let fs_type = if ok_info != 0 {
        let n = fs_buf.iter().position(|&c| c == 0).unwrap_or(0);
        let s = OsString::from_wide(&fs_buf[..n])
            .to_string_lossy()
            .to_ascii_lowercase();
        if s.is_empty() {
            "unknown".to_string()
        } else {
            s
        }
    } else {
        "unknown".to_string()
    };

    let pool_id = if serial != 0 { u64::from(serial) } else { dev };

    let mut is_rotational = false;
    let mb = mount_path.as_bytes();
    if mb.len() >= 2 && mb[0].is_ascii_alphabetic() && mb[1] == b':' {
        let dev_path = format!(r"\\.\{}:", mb[0] as char);
        let mut dev_wide: Vec<u16> = OsString::from(&dev_path).encode_wide().collect();
        dev_wide.push(0);
        // SAFETY: desired access 0 queries storage property metadata without admin privileges.
        let handle = unsafe {
            CreateFileW(
                dev_wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            let query = StoragePropertyQuery {
                property_id: STORAGE_DEVICE_SEEK_PENALTY_PROPERTY,
                query_type: PROPERTY_STANDARD_QUERY,
                additional_parameters: [0],
            };
            let mut desc = DeviceSeekPenaltyDescriptor {
                version: 0,
                size: 0,
                incurs_seek_penalty: 0,
            };
            let mut returned: u32 = 0;
            // SAFETY: valid device handle and properly sized `#[repr(C)]` buffers.
            let io_ok = unsafe {
                DeviceIoControl(
                    handle,
                    IOCTL_STORAGE_QUERY_PROPERTY,
                    (&query as *const StoragePropertyQuery).cast(),
                    std::mem::size_of::<StoragePropertyQuery>() as u32,
                    (&mut desc as *mut DeviceSeekPenaltyDescriptor).cast(),
                    std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            // SAFETY: closing owned handle returned by `CreateFileW`.
            unsafe {
                CloseHandle(handle);
            }
            if io_ok != 0 && returned as usize >= std::mem::size_of::<DeviceSeekPenaltyDescriptor>()
            {
                is_rotational = desc.incurs_seek_penalty != 0;
            }
        }
    }

    PoolInfo {
        id: pool_id,
        mount_path,
        fs_type,
        is_rotational,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn real_pool_for_dev(dev: u64, _path: &Path) -> PoolInfo {
    PoolInfo {
        id: dev,
        mount_path: "/".to_string(),
        fs_type: "unknown".to_string(),
        is_rotational: false,
    }
}

#[cfg(any(target_os = "linux", test))]
const FIEMAP_EXTENT_UNKNOWN: u32 = 0x0000_0002;
#[cfg(any(target_os = "linux", test))]
const FIEMAP_EXTENT_DELALLOC: u32 = 0x0000_0004;
#[cfg(any(target_os = "linux", test))]
const FIEMAP_EXTENT_DATA_INLINE: u32 = 0x0000_0200;
#[cfg(any(target_os = "linux", test))]
const FIEMAP_EXTENT_SHARED: u32 = 0x0000_2000;

/// Classifies one Linux `fiemap_extent` into `(counts_for_lba_and_digest, add_shared, add_non_shared)`.
///
/// Delayed-allocation (`DELALLOC` / `UNKNOWN`) and Btrfs inline (`DATA_INLINE`) extents without
/// `FIEMAP_EXTENT_SHARED` still occupy non-shared space even though they have no physical block LBA
/// yet, so they must count toward `physical_non_shared` rather than reporting `0` reclaimable bytes.
#[cfg(any(target_os = "linux", test))]
fn classify_fiemap_extent(fe_flags: u32, fe_physical: u64, fe_length: u64) -> (bool, u64, u64) {
    let is_inline_or_unknown = (fe_flags
        & (FIEMAP_EXTENT_UNKNOWN | FIEMAP_EXTENT_DELALLOC | FIEMAP_EXTENT_DATA_INLINE))
        != 0;
    let has_physical_block = !is_inline_or_unknown && fe_physical > 0;
    if (fe_flags & FIEMAP_EXTENT_SHARED) != 0 {
        (has_physical_block, fe_length, 0)
    } else {
        (has_physical_block, 0, fe_length)
    }
}

#[cfg(target_os = "linux")]
fn real_inspect_extents(path: &Path, logical_size: u64) -> io::Result<ExtentSummary> {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;
    use xxhash_rust::xxh3::Xxh3;

    const FS_IOC_FIEMAP: libc::Ioctl = 0xC020_660Bu32 as libc::Ioctl;
    const FIEMAP_BATCH: usize = 64;
    const FIEMAP_FLAG_SYNC: u32 = 0x0000_0001;
    const FIEMAP_EXTENT_LAST: u32 = 0x0000_0001;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FiemapExtent {
        fe_logical: u64,
        fe_physical: u64,
        fe_length: u64,
        fe_reserved64: [u64; 2],
        fe_flags: u32,
        fe_reserved: [u32; 3],
    }

    #[repr(C)]
    struct Fiemap {
        fm_start: u64,
        fm_length: u64,
        fm_flags: u32,
        fm_mapped_extents: u32,
        fm_extent_count: u32,
        fm_reserved: u32,
        fm_extents: [FiemapExtent; FIEMAP_BATCH],
    }

    const _: () = assert!(std::mem::size_of::<FiemapExtent>() == 56);
    const _: () = assert!(std::mem::size_of::<Fiemap>() == 32 + FIEMAP_BATCH * 56);

    if logical_size == 0 {
        return Ok(ExtentSummary::default());
    }

    let file = File::open(path)?;
    let fd = file.as_raw_fd();

    let mut fm_start: u64 = 0;
    let mut first_lba: u64 = 0;
    let mut physical_non_shared: u64 = 0;
    let mut shared_bytes: u64 = 0;
    let mut hasher = Xxh3::new();
    let mut has_physical_extent = false;
    let mut synced_retry = false;

    loop {
        let mut req = Fiemap {
            fm_start,
            fm_length: u64::MAX - fm_start,
            fm_flags: if synced_retry { FIEMAP_FLAG_SYNC } else { 0 },
            fm_mapped_extents: 0,
            fm_extent_count: FIEMAP_BATCH as u32,
            fm_reserved: 0,
            fm_extents: [FiemapExtent::default(); FIEMAP_BATCH],
        };

        // SAFETY: `fd` is an open file descriptor and `req` is a `#[repr(C)]` `struct fiemap` buffer sized for `FIEMAP_BATCH` extents.
        let rc = unsafe { libc::ioctl(fd, FS_IOC_FIEMAP, &mut req) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
            ) {
                return Ok(ExtentSummary {
                    first_lba: 0,
                    physical_non_shared: logical_size,
                    shared_bytes: 0,
                    extent_digest: None,
                });
            }
            return Err(err);
        }

        let count = req.fm_mapped_extents as usize;
        if count == 0 {
            // Freshly written Linux files may report 0 mapped extents before writeback unless
            // FIEMAP_FLAG_SYNC is passed. Retry once to distinguish unflushed data from sparse holes.
            if fm_start == 0 && !synced_retry {
                synced_retry = true;
                continue;
            }
            break;
        }
        let valid_count = count.min(FIEMAP_BATCH);
        let mut hit_last = false;
        let mut next_start = fm_start;

        for ext in &req.fm_extents[..valid_count] {
            let (has_physical_block, add_shared, add_non_shared) =
                classify_fiemap_extent(ext.fe_flags, ext.fe_physical, ext.fe_length);
            if has_physical_block {
                if first_lba == 0 {
                    first_lba = ext.fe_physical;
                }
                has_physical_extent = true;
                hasher.update(&ext.fe_logical.to_le_bytes());
                hasher.update(&ext.fe_physical.to_le_bytes());
                hasher.update(&ext.fe_length.to_le_bytes());
            }

            shared_bytes = shared_bytes.saturating_add(add_shared);
            physical_non_shared = physical_non_shared.saturating_add(add_non_shared);

            if (ext.fe_flags & FIEMAP_EXTENT_LAST) != 0 {
                hit_last = true;
            }
            next_start = ext.fe_logical.saturating_add(ext.fe_length);
        }

        if hit_last
            || valid_count < FIEMAP_BATCH
            || next_start <= fm_start
            || next_start == u64::MAX
        {
            break;
        }
        fm_start = next_start;
    }

    Ok(ExtentSummary {
        first_lba,
        physical_non_shared,
        shared_bytes,
        extent_digest: has_physical_extent.then(|| hasher.digest128().to_le_bytes()),
    })
}

#[cfg(target_os = "linux")]
fn real_first_lba(path: &Path, logical_size: u64) -> io::Result<u64> {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;

    const FS_IOC_FIEMAP: libc::Ioctl = 0xC020_660Bu32 as libc::Ioctl;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FiemapExtent {
        fe_logical: u64,
        fe_physical: u64,
        fe_length: u64,
        fe_reserved64: [u64; 2],
        fe_flags: u32,
        fe_reserved: [u32; 3],
    }

    #[repr(C)]
    struct FiemapSingle {
        fm_start: u64,
        fm_length: u64,
        fm_flags: u32,
        fm_mapped_extents: u32,
        fm_extent_count: u32,
        fm_reserved: u32,
        fm_extents: [FiemapExtent; 1],
    }

    if logical_size == 0 {
        return Ok(0);
    }

    let file = File::open(path)?;
    let fd = file.as_raw_fd();
    let mut req = FiemapSingle {
        fm_start: 0,
        fm_length: u64::MAX,
        fm_flags: 0,
        fm_mapped_extents: 0,
        fm_extent_count: 1,
        fm_reserved: 0,
        fm_extents: [FiemapExtent::default(); 1],
    };

    // SAFETY: `fd` is an open file descriptor and `req` is a `#[repr(C)]` `struct fiemap` buffer for 1 extent.
    let rc = unsafe { libc::ioctl(fd, FS_IOC_FIEMAP, &mut req) };
    if rc < 0 {
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS)
        ) {
            return Ok(0);
        }
        return Err(err);
    }
    if req.fm_mapped_extents == 0 {
        return Ok(0);
    }
    let ext = req.fm_extents[0];
    let (has_physical_block, _, _) =
        classify_fiemap_extent(ext.fe_flags, ext.fe_physical, ext.fe_length);
    Ok(if has_physical_block {
        ext.fe_physical
    } else {
        0
    })
}

#[cfg(not(target_os = "linux"))]
fn real_inspect_extents(_path: &Path, logical_size: u64) -> io::Result<ExtentSummary> {
    Ok(ExtentSummary {
        first_lba: 0,
        physical_non_shared: logical_size,
        shared_bytes: 0,
        extent_digest: None,
    })
}

#[cfg(not(target_os = "linux"))]
fn real_first_lba(_path: &Path, _logical_size: u64) -> io::Result<u64> {
    Ok(0)
}

/// Returns `true` if a Windows NTFS reparse tag represents a link/junction/exec-alias
/// that must NOT be traversed or opened as a regular file.
/// Allows cloud placeholder/hydrated tags (`0x9000_xxxx`), WOF (`0x8000_0017`), and NTFS dedup (`0x8000_0013`).
pub fn is_windows_link_reparse_tag(tag: u32) -> bool {
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_LX_SYMLINK: u32 = 0xA000_001D;
    const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;

    matches!(
        tag,
        IO_REPARSE_TAG_SYMLINK
            | IO_REPARSE_TAG_MOUNT_POINT
            | IO_REPARSE_TAG_LX_SYMLINK
            | IO_REPARSE_TAG_APPEXECLINK
    )
}

#[cfg(windows)]
fn query_windows_reparse_tag(path: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FileAttributeTagInfo, FindClose, FindFirstFileW, GetFileInformationByHandleEx,
        OPEN_EXISTING, WIN32_FIND_DATAW,
    };

    let ext = to_extended_win_path(path);
    let trimmed_str = ext.to_string_lossy();
    let find_str = if trimmed_str.len() > 3 && trimmed_str.ends_with('\\') {
        trimmed_str.trim_end_matches('\\')
    } else {
        trimmed_str.as_ref()
    };
    let mut wide_find: Vec<u16> = std::ffi::OsStr::new(find_str).encode_wide().collect();
    wide_find.push(0);
    let mut find_data = std::mem::MaybeUninit::<WIN32_FIND_DATAW>::zeroed();
    // SAFETY: `wide_find` is NUL-terminated UTF-16 and `find_data` is writable storage.
    let fhandle = unsafe { FindFirstFileW(wide_find.as_ptr(), find_data.as_mut_ptr()) };
    if fhandle != INVALID_HANDLE_VALUE {
        // SAFETY: `FindFirstFileW` succeeded.
        let data = unsafe { find_data.assume_init() };
        // SAFETY: closing owned search handle.
        unsafe {
            FindClose(fhandle);
        }
        if data.dwReserved0 != 0 {
            return Some(data.dwReserved0);
        }
    }

    let mut wide: Vec<u16> = ext.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: metadata-only open with `FILE_FLAG_OPEN_REPARSE_POINT` does not follow links or hydrate cloud files.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut tag_info = std::mem::MaybeUninit::<FILE_ATTRIBUTE_TAG_INFO>::zeroed();
    // SAFETY: `handle` is valid and `tag_info` matches `FileAttributeTagInfo`.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileAttributeTagInfo,
            tag_info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    // SAFETY: closing owned handle.
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx` succeeded.
    let info = unsafe { tag_info.assume_init() };
    Some(info.ReparseTag)
}

/// Returns `true` on Windows when `path` is a symlink, junction/mount-point, LX symlink,
/// or AppExecLink reparse point. Returns `false` for OneDrive cloud files, WOF compressed files,
/// NTFS dedup files, regular files, and on non-Windows OSes.
pub fn is_windows_link_reparse_point(path: &Path, meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
            return false;
        }
        match query_windows_reparse_tag(path) {
            Some(tag) => is_windows_link_reparse_tag(tag),
            None => true,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (path, meta);
        false
    }
}

/// Opens `path` as a regular file without following symlinks (`O_NOFOLLOW` on Unix,
/// `FILE_FLAG_OPEN_REPARSE_POINT` inspection on Windows) and verifies the opened descriptor
/// is a regular non-cloud-placeholder file.
pub fn open_regular_nofollow(path: &Path, write: bool) -> io::Result<(File, fs::Metadata)> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
            FILE_FLAG_OPEN_REPARSE_POINT, FileAttributeTagInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx,
        };
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        const CLOUD_MASK: u32 = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

        let inspect_handle = |file: &File| -> io::Result<(u32, u32, u64, u64)> {
            let h = file.as_raw_handle();
            let mut tag_info = std::mem::MaybeUninit::<FILE_ATTRIBUTE_TAG_INFO>::zeroed();
            // SAFETY: `h` is a valid open handle owned by `file`.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    h,
                    FileAttributeTagInfo,
                    tag_info.as_mut_ptr().cast(),
                    std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `GetFileInformationByHandleEx` succeeded.
            let ti = unsafe { tag_info.assume_init() };
            let mut bhfi = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
            // SAFETY: `h` is valid and `bhfi` is writable storage.
            let ok_info = unsafe { GetFileInformationByHandle(h, bhfi.as_mut_ptr()) };
            let (dev, ino) = if ok_info != 0 {
                // SAFETY: `GetFileInformationByHandle` succeeded.
                let info = unsafe { bhfi.assume_init() };
                (
                    u64::from(info.dwVolumeSerialNumber),
                    (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
                )
            } else {
                (0, 0)
            };
            Ok((ti.FileAttributes, ti.ReparseTag, dev, ino))
        };

        let open_path = to_extended_win_path(path);
        let file = OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&open_path)?;
        let (attrs, tag, dev, ino) = inspect_handle(&file)?;
        if (attrs & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_DEVICE)) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("path is not a regular file: {}", path.display()),
            ));
        }
        if (attrs & CLOUD_MASK) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to open offline cloud placeholder: {}",
                    path.display()
                ),
            ));
        }
        if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            if is_windows_link_reparse_tag(tag) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "refusing to follow Windows reparse link: {}",
                        path.display()
                    ),
                ));
            }
            // Non-link reparse point (WOF compressed, NTFS dedup, or hydrated Cloud Files):
            // re-open normally so filesystem filters serve real content, then re-verify identity.
            drop(file);
            let real_file = OpenOptions::new()
                .read(true)
                .write(write)
                .open(&open_path)?;
            let (attrs2, tag2, dev2, ino2) = inspect_handle(&real_file)?;
            if (attrs2 & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_DEVICE | CLOUD_MASK)) != 0
                || ((attrs2 & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                    && is_windows_link_reparse_tag(tag2))
                || (ino != 0 && (dev2 != dev || ino2 != ino))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "file changed or became unsafe reparse point: {}",
                        path.display()
                    ),
                ));
            }
            let meta = real_file.metadata()?;
            if !meta.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("path is not a regular file: {}", path.display()),
                ));
            }
            return Ok((real_file, meta));
        }

        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("path is not a regular file: {}", path.display()),
            ));
        }
        Ok((file, meta))
    }

    #[cfg(not(windows))]
    {
        let mut opts = OpenOptions::new();
        opts.read(true).write(write);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.open(path)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("path is not a regular file: {}", path.display()),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let fd = file.as_raw_fd();
            // SAFETY: `fd` is a valid open file descriptor owned by `file`.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            if (flags & libc::O_NONBLOCK) != 0 {
                // SAFETY: `fd` is a valid open file descriptor and clearing `O_NONBLOCK` restores standard blocking I/O on the verified regular file.
                let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
                if rc < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok((file, meta))
    }
}

#[cfg(target_os = "linux")]
fn real_dedupe_extents(keeper: &Path, target: &Path, len: u64) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;

    #[allow(non_upper_case_globals)]
    const FIDEDUPERange: libc::Ioctl = 0xC018_9436u32 as libc::Ioctl;
    const CHUNK_SIZE: u64 = 16 * 1024 * 1024;
    const FILE_DEDUPE_RANGE_DIFFERS: i32 = 1;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FileDedupeRangeInfo {
        dest_fd: i64,
        dest_offset: u64,
        bytes_deduped: u64,
        status: i32,
        reserved: u32,
    }

    #[repr(C)]
    struct FileDedupeRange {
        src_offset: u64,
        src_length: u64,
        dest_count: u16,
        reserved1: u16,
        reserved2: u32,
        info: [FileDedupeRangeInfo; 1],
    }

    const _: () = assert!(std::mem::size_of::<FileDedupeRangeInfo>() == 32);
    const _: () = assert!(std::mem::size_of::<FileDedupeRange>() == 24 + 32);

    if len == 0 {
        return Ok(0);
    }

    let (src_file, src_meta) = open_regular_nofollow(keeper, false)?;
    let (dst_file, dst_meta) = open_regular_nofollow(target, true)?;
    if src_meta.len() != len || dst_meta.len() != len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file length changed before FIDEDUPERange",
        ));
    }
    if (src_meta.dev(), src_meta.ino()) == (dst_meta.dev(), dst_meta.ino()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "keeper and target resolve to the same inode",
        ));
    }
    let src_fd = src_file.as_raw_fd();
    let dst_fd = dst_file.as_raw_fd() as i64;

    let mut offset: u64 = 0;
    let mut total_deduped: u64 = 0;

    while offset < len {
        let chunk_len = (len - offset).min(CHUNK_SIZE);
        let mut req = FileDedupeRange {
            src_offset: offset,
            src_length: chunk_len,
            dest_count: 1,
            reserved1: 0,
            reserved2: 0,
            info: [FileDedupeRangeInfo {
                dest_fd: dst_fd,
                dest_offset: offset,
                bytes_deduped: 0,
                status: 0,
                reserved: 0,
            }],
        };

        // SAFETY: `src_fd` and `dst_fd` are open file descriptors and `req` is a `#[repr(C)]` `file_dedupe_range` with `dest_count = 1` matching `info.len()`.
        let rc = unsafe { libc::ioctl(src_fd, FIDEDUPERange, &mut req) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }

        let info = req.info[0];
        if info.status == FILE_DEDUPE_RANGE_DIFFERS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file contents differ during FIDEDUPERange",
            ));
        }
        if info.status < 0 {
            return Err(io::Error::from_raw_os_error(-info.status));
        }

        total_deduped = total_deduped.saturating_add(info.bytes_deduped);
        offset = offset.saturating_add(chunk_len);
    }

    Ok(total_deduped)
}

#[cfg(not(target_os = "linux"))]
fn real_dedupe_extents(_keeper: &Path, _target: &Path, _len: u64) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "FIDEDUPERange is only supported on Linux",
    ))
}

#[cfg(target_os = "linux")]
fn has_linux_graphical_display() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Reveals `path` in the native OS file manager (`open -R` on macOS FinderStat,
/// `xdg-open` on Linux LinDirStat, `explorer.exe /select,"<path>"` on Windows DirStat).
/// Normalizes macOS APFS `/System/Volumes/Data/...` firmlinked paths back to their
/// user-visible path (e.g. `/Users/...`, `/Applications/...`, `/Library/...`) when both
/// resolve to the exact same `(dev, ino)` so Finder reveals the normal folder instead of
/// the hidden Data mount.
#[cfg(target_os = "macos")]
pub fn normalize_macos_firmlink_path(path: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    const DATA_PREFIX: &str = "/System/Volumes/Data/";
    let raw = path.to_string_lossy();
    let Some(rest) = raw.strip_prefix(DATA_PREFIX) else {
        return path.to_path_buf();
    };
    if rest.is_empty() {
        return path.to_path_buf();
    }
    let candidate = PathBuf::from(format!("/{rest}"));
    if let (Ok(orig_meta), Ok(cand_meta)) =
        (fs::symlink_metadata(path), fs::symlink_metadata(&candidate))
        && orig_meta.dev() == cand_meta.dev()
        && orig_meta.ino() == cand_meta.ino()
    {
        return candidate;
    }
    path.to_path_buf()
}

#[cfg(not(target_os = "macos"))]
pub fn normalize_macos_firmlink_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

fn strip_macos_data_prefix(path: &Path) -> Option<PathBuf> {
    const DATA_PREFIX: &str = "/System/Volumes/Data/";
    let raw = path.to_string_lossy();
    let rest = raw.strip_prefix(DATA_PREFIX)?;
    if rest.is_empty() {
        return None;
    }
    Some(PathBuf::from(format!("/{rest}")))
}

fn push_unique_path(variants: &mut Vec<PathBuf>, p: PathBuf) {
    if !variants.contains(&p) {
        variants.push(p);
    }
}

fn normalize_root_variants(path: &Path, resolve_leaf_canonical: bool) -> Vec<PathBuf> {
    let clean = strip_extended_win_path(&crate::volumes::lexical_clean(path));
    let mut variants = Vec::with_capacity(4);

    push_unique_path(&mut variants, clean.clone());
    if let Some(stripped) = strip_macos_data_prefix(&clean) {
        push_unique_path(&mut variants, stripped);
    }

    let resolved = if resolve_leaf_canonical {
        fs::canonicalize(to_extended_win_path(&clean))
            .ok()
            .map(|p| strip_extended_win_path(&p))
    } else if let (Some(parent), Some(fname)) = (clean.parent(), clean.file_name()) {
        fs::canonicalize(to_extended_win_path(parent))
            .ok()
            .map(|cp| strip_extended_win_path(&cp.join(fname)))
    } else {
        None
    };

    if let Some(res) = resolved {
        if let Some(stripped) = strip_macos_data_prefix(&res) {
            push_unique_path(&mut variants, stripped);
        }
        push_unique_path(&mut variants, res);
    }

    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let snapshot = variants.clone();
        for v in snapshot {
            let norm = normalize_macos_firmlink_path(&v);
            if norm != v {
                push_unique_path(&mut variants, norm);
            }
            if let Ok(rel) = v.strip_prefix("/")
                && !rel.as_os_str().is_empty()
                && !v.starts_with("/System/Volumes/Data")
            {
                let data_cand = Path::new("/System/Volumes/Data").join(rel);
                if let (Ok(m1), Ok(m2)) =
                    (fs::symlink_metadata(&v), fs::symlink_metadata(&data_cand))
                    && m1.dev() == m2.dev()
                    && m1.ino() == m2.ino()
                {
                    push_unique_path(&mut variants, data_cand);
                }
            }
        }
    }

    variants
}

fn path_starts_with_os(candidate: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut c_comps = candidate.components();
        for r_comp in root.components() {
            let Some(c_comp) = c_comps.next() else {
                return false;
            };
            if !c_comp
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&r_comp.as_os_str().to_string_lossy())
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        candidate.starts_with(root)
    }
}

fn path_eq_os(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Returns `true` if `path` is inside (or equal to) at least one root in `allowed_roots`,
/// normalizing macOS `/System/Volumes/Data/...` firmlinks on both sides.
pub fn is_path_in_allowed_roots(path: &Path, allowed_roots: &[PathBuf]) -> bool {
    if !path.is_absolute() || allowed_roots.is_empty() {
        return false;
    }
    let path_variants = normalize_root_variants(path, false);
    for root in allowed_roots {
        if !root.is_absolute() {
            continue;
        }
        let root_variants = normalize_root_variants(root, true);
        for pv in &path_variants {
            for rv in &root_variants {
                if path_starts_with_os(pv, rv) {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns `true` if `path` is strictly beneath at least one root in `allowed_roots`
/// (never equal to any allowed root or its firmlink/canonical equivalent).
pub fn is_path_strictly_in_allowed_roots(path: &Path, allowed_roots: &[PathBuf]) -> bool {
    if !path.is_absolute() || allowed_roots.is_empty() {
        return false;
    }
    let path_variants = normalize_root_variants(path, false);
    let mut inside_any = false;
    for root in allowed_roots {
        if !root.is_absolute() {
            continue;
        }
        let root_variants = normalize_root_variants(root, true);
        for pv in &path_variants {
            for rv in &root_variants {
                if path_eq_os(pv, rv) {
                    return false;
                }
                if path_starts_with_os(pv, rv) {
                    inside_any = true;
                }
            }
        }
    }
    inside_any
}

/// Reveals `path` in the native OS file manager (`open -R` on macOS FinderStat,
/// `xdg-open` on Linux LinDirStat, `explorer.exe /select,"<path>"` on Windows DirStat).
/// Refuses symlinks and unsupported products, checks launch errors on macOS, and avoids blocking HTTP workers.
pub fn reveal_in_file_manager(product: crate::product::ProductKind, path: &Path) -> io::Result<()> {
    reveal_in_file_manager_safe(product, path, false)
}

/// Reveals `path` in the native OS file manager. When `allow_leaf_symlink` is `true`,
/// verifies `symlink_metadata(path)` succeeds without rejecting a leaf symlink and
/// passes the normalized path directly to the OS file manager (or its parent on Linux).
pub fn reveal_in_file_manager_safe(
    product: crate::product::ProductKind,
    path: &Path,
    allow_leaf_symlink: bool,
) -> io::Result<()> {
    use std::process::{Command, Stdio};

    if !product.profile().can_reveal_in_os {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "reveal in file manager is not supported on this product",
        ));
    }
    if !path.is_absolute() || path.to_string_lossy().starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reveal requires an absolute non-option path",
        ));
    }
    let meta = fs::symlink_metadata(to_extended_win_path(path))?;
    if !allow_leaf_symlink
        && (meta.file_type().is_symlink() || is_windows_link_reparse_point(path, &meta))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to reveal symlink target",
        ));
    }

    match product {
        crate::product::ProductKind::FinderStat => {
            #[cfg(target_os = "macos")]
            {
                let reveal_target = normalize_macos_firmlink_path(path);
                let out = Command::new("/usr/bin/open")
                    .arg("-R")
                    .arg(&reveal_target)
                    .stdin(Stdio::null())
                    .output()?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(io::Error::other(if stderr.is_empty() {
                        format!("open -R exited with status {}", out.status)
                    } else {
                        stderr
                    }));
                }
                Ok(())
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (path, Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Reveal in Finder requires macOS",
                ))
            }
        }
        crate::product::ProductKind::LinDirStat => {
            #[cfg(target_os = "linux")]
            {
                if !has_linux_graphical_display() {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "no graphical display available (DISPLAY/WAYLAND_DISPLAY not set)",
                    ));
                }
                let target_dir = if !meta.file_type().is_symlink() && meta.is_dir() {
                    path
                } else {
                    path.parent().unwrap_or(path)
                };
                let mut child = Command::new("xdg-open")
                    .arg(target_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Ok(())
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (meta, path, Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Open in File Manager requires Linux",
                ))
            }
        }
        crate::product::ProductKind::DirStat => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let clean = strip_extended_win_path(path);
                let clean_str = clean.to_string_lossy();
                if clean_str.contains('"') {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid quote in Windows path",
                    ));
                }
                let raw = format!("/select,\"{clean_str}\"");
                let mut child = Command::new("explorer.exe")
                    .raw_arg(raw)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Ok(())
            }
            #[cfg(not(windows))]
            {
                let _ = (meta, path, Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Show in Explorer requires Windows",
                ))
            }
        }
        crate::product::ProductKind::SynDirStat => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "reveal in file manager is not supported on SynDirStat",
        )),
    }
}

/// Opens a native OS terminal with its working directory set to `dir` (using `.current_dir(dir)`
/// with zero shell interpolation). Unsupported on `SynDirStat`.
pub fn open_in_terminal(product: crate::product::ProductKind, dir: &Path) -> io::Result<()> {
    use std::process::{Command, Stdio};

    if !product.profile().can_open_terminal {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "open in terminal is not supported on this product",
        ));
    }
    if !dir.is_absolute() || dir.to_string_lossy().starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "open in terminal requires an absolute non-option directory path",
        ));
    }
    let meta = fs::symlink_metadata(to_extended_win_path(dir))?;
    if meta.file_type().is_symlink() || is_windows_link_reparse_point(dir, &meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to open terminal on symlink target",
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "open in terminal target must be a directory",
        ));
    }

    match product {
        crate::product::ProductKind::FinderStat => {
            #[cfg(target_os = "macos")]
            {
                let target_dir = normalize_macos_firmlink_path(dir);
                let out = Command::new("/usr/bin/open")
                    .args(["-b", "com.apple.Terminal", "--"])
                    .arg(&target_dir)
                    .current_dir(&target_dir)
                    .stdin(Stdio::null())
                    .output()?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    return Err(io::Error::other(if stderr.is_empty() {
                        format!("open Terminal exited with status {}", out.status)
                    } else {
                        stderr
                    }));
                }
                Ok(())
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (dir, Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Open in Terminal requires macOS for FinderStat",
                ))
            }
        }
        crate::product::ProductKind::DirStat => {
            #[cfg(windows)]
            {
                let clean_dir = strip_extended_win_path(dir);
                let candidates: &[(&str, &[&str])] = &[
                    ("wt.exe", &["-d", "."]),
                    ("powershell.exe", &["-NoExit"]),
                    ("cmd.exe", &[]),
                ];
                for &(exe, args) in candidates {
                    match Command::new(exe)
                        .args(args)
                        .current_dir(&clean_dir)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(mut child) => {
                            std::thread::spawn(move || {
                                let _ = child.wait();
                            });
                            return Ok(());
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                    }
                }
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "no Windows terminal executable found",
                ))
            }
            #[cfg(not(windows))]
            {
                let _ = (dir, Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Open in Terminal requires Windows for DirStat",
                ))
            }
        }
        crate::product::ProductKind::LinDirStat => {
            #[cfg(target_os = "linux")]
            {
                if !has_linux_graphical_display() {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "no graphical display available (DISPLAY/WAYLAND_DISPLAY not set)",
                    ));
                }
                let mut candidates: Vec<std::ffi::OsString> = Vec::with_capacity(9);
                if let Some(env_term) = std::env::var_os("TERMINAL")
                    && !env_term.is_empty()
                {
                    candidates.push(env_term);
                }
                for bin in [
                    "x-terminal-emulator",
                    "gnome-terminal",
                    "konsole",
                    "xfce4-terminal",
                    "kitty",
                    "alacritty",
                    "foot",
                    "xterm",
                ] {
                    candidates.push(std::ffi::OsString::from(bin));
                }
                for bin in candidates {
                    match Command::new(&bin)
                        .current_dir(dir)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(mut child) => {
                            std::thread::spawn(move || {
                                let _ = child.wait();
                            });
                            return Ok(());
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(e) => return Err(e),
                    }
                }
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "no supported Linux terminal emulator found",
                ))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (dir, Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Open in Terminal requires Linux for LinDirStat",
                ))
            }
        }
        crate::product::ProductKind::SynDirStat => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "open in terminal is not supported on SynDirStat",
        )),
    }
}

#[cfg(target_os = "macos")]
static QL_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);

/// Opens macOS Quick Look (`qlmanage -p`) for `path` on `FinderStat`, rejecting symlinks
/// and offline cloud-only placeholders, and replacing any previously spawned Quick Look child.
pub fn quick_look_file(product: crate::product::ProductKind, path: &Path) -> io::Result<()> {
    if !product.profile().can_quick_look {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Quick Look is only supported on macOS FinderStat",
        ));
    }
    if !path.is_absolute() || path.to_string_lossy().starts_with('-') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Quick Look requires an absolute non-option path",
        ));
    }
    let meta = fs::symlink_metadata(to_extended_win_path(path))?;
    if meta.file_type().is_symlink() || is_windows_link_reparse_point(path, &meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to preview symlink target",
        ));
    }
    if is_cloud_placeholder_meta(&meta) || is_cloud_placeholder(path) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Cloud-only file cannot be previewed without downloading",
        ));
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};
        let target = normalize_macos_firmlink_path(path);
        let mut guard = QL_CHILD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut prev) = guard.take() {
            let _ = prev.kill();
            let _ = prev.wait();
        }
        let child = Command::new("/usr/bin/qlmanage")
            .arg("-p")
            .arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        *guard = Some(child);
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Quick Look requires macOS",
        ))
    }
}

static PICKER_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct PickerSingleFlightGuard;

impl Drop for PickerSingleFlightGuard {
    fn drop(&mut self) {
        PICKER_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Opens a native OS folder chooser dialog and returns the selected directory path,
/// or `Ok(None)` when the user cancels or another picker dialog is already open.
pub fn pick_folder_native(product: crate::product::ProductKind) -> io::Result<Option<PathBuf>> {
    use std::process::{Command, Stdio};

    if PICKER_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Ok(None);
    }
    let _single_flight = PickerSingleFlightGuard;

    match product {
        crate::product::ProductKind::FinderStat => {
            #[cfg(target_os = "macos")]
            {
                let out = Command::new("/usr/bin/osascript")
                    .args([
                        "-e",
                        "activate",
                        "-e",
                        "try",
                        "-e",
                        "POSIX path of (choose folder with prompt \"Choose a folder to scan\")",
                        "-e",
                        "on error number -128",
                        "-e",
                        "return \"\"",
                        "-e",
                        "end try",
                    ])
                    .stdin(Stdio::null())
                    .output()?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(io::Error::other(format!(
                        "folder picker failed: {}",
                        stderr.trim()
                    )));
                }
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if raw.is_empty() {
                    Ok(None)
                } else {
                    let trimmed = raw.trim_end_matches('/');
                    let path = if trimmed.is_empty() { "/" } else { trimmed };
                    Ok(Some(PathBuf::from(path)))
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Native Finder folder picker requires macOS",
                ))
            }
        }
        crate::product::ProductKind::LinDirStat => {
            #[cfg(target_os = "linux")]
            {
                if !has_linux_graphical_display() {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "no graphical display available (DISPLAY/WAYLAND_DISPLAY not set)",
                    ));
                }
                let run_kdialog = || -> Option<io::Result<Option<PathBuf>>> {
                    let start_dir = std::env::var_os("HOME")
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| std::ffi::OsString::from("/"));
                    let out = Command::new("kdialog")
                        .arg("--getexistingdirectory")
                        .arg(start_dir)
                        .stdin(Stdio::null())
                        .output()
                        .ok()?;
                    if out.status.success() {
                        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        return Some(Ok((!raw.is_empty()).then(|| PathBuf::from(raw))));
                    }
                    if out.status.code() == Some(1) {
                        return Some(Ok(None));
                    }
                    None
                };
                let run_zenity = || -> Option<io::Result<Option<PathBuf>>> {
                    let out = Command::new("zenity")
                        .args([
                            "--file-selection",
                            "--directory",
                            "--title=Choose a folder to scan",
                        ])
                        .stdin(Stdio::null())
                        .output()
                        .ok()?;
                    if out.status.success() {
                        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        return Some(Ok((!raw.is_empty()).then(|| PathBuf::from(raw))));
                    }
                    if out.status.code() == Some(1) {
                        return Some(Ok(None));
                    }
                    None
                };

                let prefer_kde = std::env::var("XDG_CURRENT_DESKTOP")
                    .map(|v| v.to_ascii_lowercase().contains("kde"))
                    .unwrap_or(false);
                if prefer_kde {
                    if let Some(res) = run_kdialog() {
                        return res;
                    }
                    if let Some(res) = run_zenity() {
                        return res;
                    }
                } else {
                    if let Some(res) = run_zenity() {
                        return res;
                    }
                    if let Some(res) = run_kdialog() {
                        return res;
                    }
                }
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Install zenity or kdialog to use the native folder picker",
                ))
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Native Linux folder picker requires Linux",
                ))
            }
        }
        crate::product::ProductKind::DirStat => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let ps_script = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
                    Add-Type -AssemblyName System.Windows.Forms; \
                    $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
                    $d.Description = 'Choose a folder to scan'; \
                    if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                        [Console]::Write($d.SelectedPath) \
                    }";
                let out = Command::new("powershell.exe")
                    .args(["-NoProfile", "-STA", "-Command", ps_script])
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .output()?;
                if !out.status.success() {
                    return Err(io::Error::other("Windows folder picker failed"));
                }
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                Ok((!raw.is_empty()).then(|| PathBuf::from(raw)))
            }
            #[cfg(not(windows))]
            {
                let _ = (Command::new::<&str>, Stdio::null);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Native Windows folder picker requires Windows",
                ))
            }
        }
        crate::product::ProductKind::SynDirStat => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Native folder picker is not available on SynDirStat",
        )),
    }
}

/// Probes whether the current process has macOS Full Disk Access (`Some(true/false)` on macOS,
/// `None` on non-macOS).
pub fn has_macos_full_disk_access() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let safari = home.join("Library/Safari");
            match fs::read_dir(&safari) {
                Ok(_) => return Some(true),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Some(false),
                Err(_) => {}
            }
        }
        let tcc_db = Path::new("/Library/Application Support/com.apple.TCC/TCC.db");
        match File::open(tcc_db) {
            Ok(_) => Some(true),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Some(false),
            Err(_) => Some(false),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Opens macOS System Settings -> Privacy & Security -> Full Disk Access.
pub fn open_full_disk_access_settings(product: crate::product::ProductKind) -> io::Result<()> {
    use std::process::{Command, Stdio};

    if product != crate::product::ProductKind::FinderStat {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Full Disk Access settings are macOS-only",
        ));
    }
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("open exited with {status}")))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (Command::new::<&str>, Stdio::null);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Full Disk Access settings require macOS",
        ))
    }
}

/// Returns `true` if `meta` belongs to an offline cloud placeholder (macOS `SF_DATALESS` or
/// Windows OneDrive/Cloud Files `RECALL_ON_DATA_ACCESS` / `RECALL_ON_OPEN` / `OFFLINE`).
/// Reuses already-fetched metadata to avoid an extra `lstat` / `GetFileAttributesW` syscall.
pub fn is_cloud_placeholder_meta(meta: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x4000_0000;
        (meta.st_flags() & SF_DATALESS) != 0
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        let attrs = meta.file_attributes();
        (attrs
            & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_OFFLINE))
            != 0
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = meta;
        false
    }
}

/// Returns `true` if `path` is an offline cloud placeholder (macOS `SF_DATALESS` or
/// Windows OneDrive/Cloud Files `RECALL_ON_DATA_ACCESS` / `RECALL_ON_OPEN` / `OFFLINE`).
/// Opening such files would force the OS to download remote data onto disk.
pub fn is_cloud_placeholder(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        std::fs::symlink_metadata(path)
            .map(|m| is_cloud_placeholder_meta(&m))
            .unwrap_or(false)
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
        };
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        let ext = to_extended_win_path(path);
        let mut wide: Vec<u16> = ext.as_os_str().encode_wide().collect();
        wide.push(0);
        // SAFETY: `wide` is NUL-terminated UTF-16.
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return false;
        }
        (attrs
            & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_OFFLINE))
            != 0
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = path;
        false
    }
}

/// Identifies if `path` lives inside a known cloud-synced folder where local deletion
/// also deletes remotely synced files.
pub fn is_cloud_sync_path(path: &Path) -> Option<&'static str> {
    let norm = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    if norm.contains("/library/mobile documents")
        || norm.contains("/icloud drive")
        || norm.contains("/iclouddrive")
    {
        return Some("iCloud Drive");
    }
    if norm.contains("/onedrive") {
        return Some("OneDrive");
    }
    if norm.contains("/library/cloudstorage/") {
        return Some("Cloud Storage");
    }
    if norm.contains("/dropbox") {
        return Some("Dropbox");
    }
    if norm.contains("/google drive") || norm.contains("/googledrive") {
        return Some("Google Drive");
    }
    None
}

#[cfg(windows)]
pub(crate) fn file_dev_ino_nlink_win(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, OPEN_EXISTING,
    };
    let ext = to_extended_win_path(path);
    let mut wide: Vec<u16> = ext.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is valid NUL-terminated UTF-16; desired access 0 reads metadata only.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // SAFETY: `handle` is valid and `info` is valid writable storage.
    let ok = unsafe { GetFileInformationByHandle(handle, info.as_mut_ptr()) };
    // SAFETY: closing owned handle returned by `CreateFileW`.
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandle` succeeded.
    let info = unsafe { info.assume_init() };
    let dev = u64::from(info.dwVolumeSerialNumber);
    let ino = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let nlink = u64::from(info.nNumberOfLinks.max(1));
    if ino == 0 {
        None
    } else {
        Some((dev, ino, nlink))
    }
}

/// Returns `(dev, ino, nlink)` uniquely identifying the underlying file on Unix (via `stat`)
/// and Windows NTFS/ReFS (via `GetFileInformationByHandle`). Returns `None` if the
/// filesystem does not expose a stable non-zero file index (e.g. FAT32).
pub fn file_dev_ino_nlink(path: &Path, meta: &fs::Metadata) -> Option<(u64, u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        Some((meta.dev(), meta.ino(), meta.nlink()))
    }
    #[cfg(windows)]
    {
        let _ = meta;
        file_dev_ino_nlink_win(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, meta);
        None
    }
}

/// Returns `(dev, ino)` uniquely identifying the underlying file on Unix (via `stat`)
/// and Windows NTFS/ReFS (via `GetFileInformationByHandle`). Returns `None` if the
/// filesystem does not expose a stable non-zero file index (e.g. FAT32).
pub fn file_dev_ino(path: &Path, meta: &fs::Metadata) -> Option<(u64, u64)> {
    file_dev_ino_nlink(path, meta).map(|(dev, ino, _)| (dev, ino))
}

pub(crate) fn strip_extended_win_path_str(s: &str) -> Cow<'_, str> {
    if let Some(rest) = s
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| s.strip_prefix(r"\\?\unc\"))
    {
        Cow::Owned(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        Cow::Borrowed(rest)
    } else {
        Cow::Borrowed(s)
    }
}

/// Strips Win32 verbatim extended-length prefixes (`\\?\UNC\` -> `\\`, `\\?\` -> ``) on Windows.
/// Safe no-op on non-Windows platforms.
pub fn strip_extended_win_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        match strip_extended_win_path_str(&s) {
            Cow::Borrowed(b) if b.len() == s.len() => path.to_path_buf(),
            other => PathBuf::from(other.into_owned()),
        }
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[cfg(any(windows, test))]
pub(crate) fn to_extended_win_path_str(s: &str) -> Option<String> {
    if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        return None;
    }
    let norm = s.replace('/', "\\");
    if norm.starts_with(r"\\?\") || norm.starts_with(r"\\.\") {
        return None;
    }
    let utf16_len = norm.encode_utf16().count();
    let has_trailing_space_or_dot = norm.split('\\').any(|seg| {
        !seg.is_empty() && seg != "." && seg != ".." && (seg.ends_with(' ') || seg.ends_with('.'))
    });
    if utf16_len < 200 && !has_trailing_space_or_dot {
        return None;
    }
    if let Some(rest) = norm.strip_prefix(r"\\") {
        return Some(format!(r"\\?\UNC\{rest}"));
    }
    let bytes = norm.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.len() == 2 {
            return Some(format!(r"\\?\{norm}\"));
        }
        if bytes[2] == b'\\' {
            return Some(format!(r"\\?\{norm}"));
        }
    }
    None
}

/// Prepends the Win32 extended-length path prefix (`\\?\` or `\\?\UNC\`) on Windows when
/// UTF-16 length >= 200 or any path segment has a trailing space/dot, normalizing `/` -> `\`
/// and never double-prefixing. No-op on non-Windows.
pub fn to_extended_win_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(ext) = to_extended_win_path_str(&s) {
            return PathBuf::from(ext);
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_network_fstype_names() {
        assert!(is_network_fstype_name("nfs"));
        assert!(is_network_fstype_name("smbfs"));
        assert!(is_network_fstype_name("cifs"));
        assert!(is_network_fstype_name("webdav"));
        assert!(!is_network_fstype_name("apfs"));
        assert!(!is_network_fstype_name("btrfs"));
    }

    #[test]
    fn ensure_local_db_dir_accepts_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_local_db_dir(dir.path()).is_ok());
    }

    #[test]
    fn ensure_local_db_dir_accepts_nonexistent_child_under_local_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("index").join("sub");
        assert!(ensure_local_db_dir(&nested).is_ok());
    }

    #[test]
    fn ensure_local_db_dir_accepts_relative_nonexistent_dir() {
        assert!(ensure_local_db_dir(Path::new("new_db_dir")).is_ok());
        assert!(ensure_local_db_dir(Path::new("nested/new_db_dir")).is_ok());
    }

    #[test]
    fn reject_network_mount_from_proc_mounts_catches_fuse_network_mounts() {
        let sample = "/dev/root / ext4 rw 0 0\n\
                      /dev/vg1/vol1 /volume1 btrfs rw 0 0\n\
                      user@host:/srv /mnt/ssh fuse.sshfs rw 0 0\n\
                      https://dav.example.com /mnt/dav fuse.davfs rw 0 0\n\
                      remote:bucket /mnt/rclone fuse.rclone rw 0 0\n\
                      https://dav2.example.com /mnt/webdav webdav rw 0 0\n";

        assert!(
            reject_network_mount_from_proc_mounts(
                sample,
                Path::new("/volume1/@syndirstat"),
                Path::new("/volume1/@syndirstat")
            )
            .is_ok()
        );

        for (mount, expected_fs) in [
            ("/mnt/ssh/db", "fuse.sshfs"),
            ("/mnt/dav/db", "fuse.davfs"),
            ("/mnt/rclone/db", "fuse.rclone"),
            ("/mnt/webdav/db", "webdav"),
        ] {
            let err =
                reject_network_mount_from_proc_mounts(sample, Path::new(mount), Path::new(mount))
                    .unwrap_err();
            assert!(
                err.contains(expected_fs),
                "expected {expected_fs} in error: {err}"
            );
        }
    }

    #[test]
    fn linux_mounts_parser_unescapes_octal_spaces() {
        let sample = "/dev/mapper/cachedev_0 /volume1 btrfs rw,relatime,compress=zstd:1 0 0\n\
                      /dev/sdr1 /volumeUSB1/usb\\040share ext4 rw 0 0\n";
        let mounts = parse_proc_mounts(sample);
        assert!(mounts.contains_key(Path::new("/volume1")));
        assert!(mounts.contains_key(Path::new("/volumeUSB1/usb share")));
    }

    #[test]
    fn mock_platform_reports_configured_extents_and_rotational() {
        let extent = ExtentSummary {
            first_lba: 4096,
            physical_non_shared: 128,
            shared_bytes: 64,
            extent_digest: Some([7u8; 16]),
        };
        let mock = MockPlatform::default()
            .with_rotational(42, true)
            .with_extent("/volume1/a.bin", extent.clone())
            .with_mount_point("/volume1");

        assert!(mock.pool_for_dev(42, Path::new("/volume1")).is_rotational);
        assert!(!mock.pool_for_dev(43, Path::new("/volume2")).is_rotational);
        assert_eq!(
            mock.inspect_extents(Path::new("/volume1/a.bin"), 192)
                .unwrap(),
            extent
        );
        assert_eq!(
            mock.dedupe_extents(
                Path::new("/volume1/a.bin"),
                Path::new("/volume1/b.bin"),
                192
            )
            .unwrap(),
            192
        );
        assert_eq!(
            mock.recorded_reflinks(),
            vec![(
                PathBuf::from("/volume1/a.bin"),
                PathBuf::from("/volume1/b.bin"),
                192
            )]
        );
        assert!(mock.mount_points().contains(Path::new("/volume1")));
    }

    #[test]
    fn linux_dev_major_minor_decodes_kernel_dev_t() {
        // 8:16 => (16 & 0xff) | ((8 & 0xfff) << 8) = 0x0810
        assert_eq!(linux_dev_major_minor(0x0810), (8, 16));
        // 259:257 (nvme extended minor >= 256)
        let dev: u64 = ((259u64 & 0x0fff) << 8) | (257u64 & 0xff) | ((257u64 & !0xff) << 12);
        assert_eq!(linux_dev_major_minor(dev), (259, 257));
    }

    #[test]
    fn longest_mount_for_path_picks_nested_mount() {
        let sample = "/dev/root / ext4 rw 0 0\n\
                      /dev/vg1/vol1 /volume1 btrfs rw 0 0\n\
                      /dev/sdr1 /volume1/usb ext4 rw 0 0\n";
        let mounts = parse_proc_mounts(sample);
        let found = longest_mount_for_path(&mounts, Path::new("/volume1/usb/file.mkv")).unwrap();
        assert_eq!(found.mount_point, Path::new("/volume1/usb"));
        assert_eq!(found.fs_type, "ext4");
    }

    #[test]
    fn sysfs_slave_walk_detects_rotational_leaf_and_ssd_leaf() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path().join("9_0");
        let sda_queue = md.join("slaves/sda/queue");
        let nvme_queue = dir.path().join("259_0/queue");
        std::fs::create_dir_all(&sda_queue).unwrap();
        std::fs::create_dir_all(&nvme_queue).unwrap();
        std::fs::write(sda_queue.join("rotational"), "1\n").unwrap();
        std::fs::write(nvme_queue.join("rotational"), "0\n").unwrap();

        assert!(sysfs_block_is_rotational(&md));
        assert!(!sysfs_block_is_rotational(&dir.path().join("259_0")));
    }

    #[test]
    fn sysfs_partition_falls_back_to_parent_disk_rotational() {
        let dir = tempfile::tempdir().unwrap();

        // Direct HDD partition: <sys>/devices/.../sda/sda3/{partition} + sda/queue/rotational = 1
        let sda = dir.path().join("devices/sda");
        let sda3 = sda.join("sda3");
        std::fs::create_dir_all(sda.join("queue")).unwrap();
        std::fs::create_dir_all(&sda3).unwrap();
        std::fs::write(sda.join("queue/rotational"), "1\n").unwrap();
        std::fs::write(sda3.join("partition"), "3\n").unwrap();
        assert!(sysfs_block_is_rotational(&sda3));

        // Direct NVMe partition: nvme0n1/nvme0n1p1/{partition} + nvme0n1/queue/rotational = 0
        let nvme = dir.path().join("devices/nvme0n1");
        let nvme_p1 = nvme.join("nvme0n1p1");
        std::fs::create_dir_all(nvme.join("queue")).unwrap();
        std::fs::create_dir_all(&nvme_p1).unwrap();
        std::fs::write(nvme.join("queue/rotational"), "0\n").unwrap();
        std::fs::write(nvme_p1.join("partition"), "1\n").unwrap();
        assert!(!sysfs_block_is_rotational(&nvme_p1));

        // MDADM/LVM array backed by symlinked partition slave: md2/slaves/sda5 -> ../../devices/sda/sda5
        #[cfg(unix)]
        {
            let sda5 = sda.join("sda5");
            std::fs::create_dir_all(&sda5).unwrap();
            std::fs::write(sda5.join("partition"), "5\n").unwrap();

            let md2 = dir.path().join("block/md2");
            std::fs::create_dir_all(md2.join("slaves")).unwrap();
            std::os::unix::fs::symlink(&sda5, md2.join("slaves/sda5")).unwrap();
            assert!(sysfs_block_is_rotational(&md2));

            let dev_symlink = dir.path().join("dev_block_8_5");
            std::os::unix::fs::symlink(&sda5, &dev_symlink).unwrap();
            assert!(sysfs_block_is_rotational(&dev_symlink));
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_nofollow_rejects_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real_file = dir.path().join("real.txt");
        let link_file = dir.path().join("link.txt");
        std::fs::write(&real_file, b"hello").unwrap();
        std::os::unix::fs::symlink(&real_file, &link_file).unwrap();

        let err = open_regular_nofollow(&link_file, false).unwrap_err();
        assert_ne!(err.kind(), io::ErrorKind::NotFound);

        let dir_err = open_regular_nofollow(dir.path(), false).unwrap_err();
        assert_eq!(dir_err.kind(), io::ErrorKind::InvalidInput);

        let (_file, meta) = open_regular_nofollow(&real_file, false).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.len(), 5);
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_nofollow_rejects_fifo_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe.fifo");
        let c_fifo = path_to_cstring(&fifo).unwrap();
        // SAFETY: `c_fifo` is a valid NUL-terminated path for creating a temporary test FIFO.
        let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", io::Error::last_os_error());

        let err = open_regular_nofollow(&fifo, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn classify_fiemap_extent_counts_delalloc_and_inline_as_non_shared() {
        assert_eq!(
            classify_fiemap_extent(FIEMAP_EXTENT_UNKNOWN | FIEMAP_EXTENT_DELALLOC, 0, 131_072),
            (false, 0, 131_072)
        );
        assert_eq!(
            classify_fiemap_extent(FIEMAP_EXTENT_DATA_INLINE, 0, 2048),
            (false, 0, 2048)
        );
        assert_eq!(
            classify_fiemap_extent(FIEMAP_EXTENT_SHARED, 4096, 65_536),
            (true, 65_536, 0)
        );
        assert_eq!(classify_fiemap_extent(0, 8192, 65_536), (true, 0, 65_536));
    }

    #[test]
    fn detects_cloud_sync_paths_for_safety_warnings() {
        assert_eq!(
            is_cloud_sync_path(Path::new(
                "/Users/a/Library/Mobile Documents/com~apple~CloudDocs/doc.pdf"
            )),
            Some("iCloud Drive")
        );
        assert_eq!(
            is_cloud_sync_path(Path::new(r"C:\Users\alice\OneDrive\Work\deck.pptx")),
            Some("OneDrive")
        );
        assert_eq!(
            is_cloud_sync_path(Path::new("/Users/a/Dropbox/photos")),
            Some("Dropbox")
        );
        assert_eq!(
            is_cloud_sync_path(Path::new("/Users/a/Downloads/archive.zip")),
            None
        );
    }

    #[test]
    fn strip_and_extend_win_path_helpers_handle_unc_long_and_trailing_space_dot() {
        assert_eq!(
            strip_extended_win_path_str(r"\\?\C:\Users\alice\file.txt"),
            r"C:\Users\alice\file.txt"
        );
        assert_eq!(
            strip_extended_win_path_str(r"\\?\UNC\nas\share\doc.pdf"),
            r"\\nas\share\doc.pdf"
        );
        assert_eq!(
            strip_extended_win_path_str("/volume1/media"),
            "/volume1/media"
        );

        // Short normal path stays untouched.
        assert_eq!(to_extended_win_path_str(r"C:\Users\alice\ok.txt"), None);
        // Already prefixed never double-prefixes.
        assert_eq!(to_extended_win_path_str(r"\\?\C:\Users\alice\ok.txt"), None);
        // Long path (>= 200 UTF-16 units) normalizes `/` -> `\` and prefixes `\\?\`.
        let long = format!("C:/{}", "a/".repeat(110));
        let extended = to_extended_win_path_str(&long).unwrap();
        assert!(extended.starts_with(r"\\?\C:\"));
        assert!(!extended.contains('/'));
        // Trailing space or dot segment triggers `\\?\` even when short.
        assert_eq!(
            to_extended_win_path_str(r"C:\Users\alice\folder \file.txt").as_deref(),
            Some(r"\\?\C:\Users\alice\folder \file.txt")
        );
        assert_eq!(
            to_extended_win_path_str("C:/Users/alice/trailing./file.txt").as_deref(),
            Some(r"\\?\C:\Users\alice\trailing.\file.txt")
        );
        // Long UNC path uses `\\?\UNC\`.
        let long_unc = format!(r"\\server\share\{}", "dir\\".repeat(60));
        let ext_unc = to_extended_win_path_str(&long_unc).unwrap();
        assert!(ext_unc.starts_with(r"\\?\UNC\server\share\"));

        // UNC detection catches standard and verbatim UNC paths.
        assert!(is_windows_unc_path_str(r"\\server\share\db"));
        assert!(is_windows_unc_path_str(r"\\?\UNC\server\share\db"));
        assert!(!is_windows_unc_path_str(r"C:\Users\alice\db"));
    }

    #[test]
    fn windows_reparse_tag_classification_allows_cloud_wof_dedup_and_rejects_links() {
        assert!(is_windows_link_reparse_tag(0xA000_000C)); // SYMLINK
        assert!(is_windows_link_reparse_tag(0xA000_0003)); // MOUNT_POINT
        assert!(is_windows_link_reparse_tag(0xA000_001D)); // LX_SYMLINK
        assert!(is_windows_link_reparse_tag(0x8000_001B)); // APPEXECLINK

        assert!(!is_windows_link_reparse_tag(0x9000_001A)); // CLOUD
        assert!(!is_windows_link_reparse_tag(0x9000_101A)); // CLOUD_1
        assert!(!is_windows_link_reparse_tag(0x8000_0017)); // WOF
        assert!(!is_windows_link_reparse_tag(0x8000_0013)); // DEDUP
    }

    #[test]
    fn file_dev_ino_nlink_and_macos_mount_points_and_fda_probe() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.bin");
        fs::write(&f, b"hello").unwrap();
        let meta = fs::metadata(&f).unwrap();
        let (dev, ino, nlink) = file_dev_ino_nlink(&f, &meta).unwrap();
        assert!(ino != 0);
        assert!(nlink >= 1);
        assert_eq!(file_dev_ino(&f, &meta), Some((dev, ino)));

        #[cfg(target_os = "macos")]
        {
            let mounts = real_mount_points();
            assert!(mounts.contains(Path::new("/")));
            assert!(has_macos_full_disk_access().is_some());
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(has_macos_full_disk_access(), None);
        }
    }

    #[test]
    fn allowed_roots_handles_macos_firmlink_equivalence_and_strict_checks() {
        #[cfg(unix)]
        {
            let roots = vec![PathBuf::from("/Users/alice")];
            assert!(is_path_in_allowed_roots(
                Path::new("/System/Volumes/Data/Users/alice/Downloads/f.zip"),
                &roots
            ));
            assert!(is_path_strictly_in_allowed_roots(
                Path::new("/System/Volumes/Data/Users/alice/Downloads/f.zip"),
                &roots
            ));
            assert!(is_path_in_allowed_roots(
                Path::new("/System/Volumes/Data/Users/alice"),
                &roots
            ));
            assert!(!is_path_strictly_in_allowed_roots(
                Path::new("/System/Volumes/Data/Users/alice"),
                &roots
            ));
            assert!(!is_path_in_allowed_roots(
                Path::new("/System/Volumes/Data/Users/alice2/f.zip"),
                &roots
            ));

            let data_roots = vec![PathBuf::from("/System/Volumes/Data/Users/alice")];
            assert!(is_path_in_allowed_roots(
                Path::new("/Users/alice/Documents/a.txt"),
                &data_roots
            ));
            assert!(!is_path_strictly_in_allowed_roots(
                Path::new("/Users/alice"),
                &data_roots
            ));
        }

        #[cfg(windows)]
        {
            let roots = vec![PathBuf::from(r"C:\Users\Alice")];
            assert!(is_path_in_allowed_roots(
                Path::new(r"c:\users\alice\Downloads\f.zip"),
                &roots
            ));
            assert!(is_path_strictly_in_allowed_roots(
                Path::new(r"C:\Users\Alice\Downloads\f.zip"),
                &roots
            ));
            assert!(is_path_in_allowed_roots(
                Path::new(r"c:\users\alice"),
                &roots
            ));
            assert!(!is_path_strictly_in_allowed_roots(
                Path::new(r"c:\users\alice"),
                &roots
            ));
            assert!(!is_path_in_allowed_roots(
                Path::new(r"C:\Users\Alice2\f.zip"),
                &roots
            ));
        }
    }

    #[test]
    fn open_in_terminal_quick_look_and_reveal_safe_enforce_product_and_input_guards() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.txt");
        fs::write(&file, b"hi").unwrap();

        // SynDirStat must reject terminal, quick look, and reveal
        assert_eq!(
            open_in_terminal(crate::product::ProductKind::SynDirStat, dir.path())
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            quick_look_file(crate::product::ProductKind::SynDirStat, &file)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            quick_look_file(crate::product::ProductKind::LinDirStat, &file)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            reveal_in_file_manager_safe(crate::product::ProductKind::SynDirStat, &file, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );

        // open_in_terminal rejects non-directory and option-like paths
        assert_eq!(
            open_in_terminal(crate::product::ProductKind::FinderStat, &file)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            open_in_terminal(crate::product::ProductKind::FinderStat, Path::new("-rf"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        // Symlinks rejected when allow_leaf_symlink = false and for Quick Look / Terminal
        #[cfg(unix)]
        {
            let link = dir.path().join("link.txt");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(
                reveal_in_file_manager_safe(crate::product::ProductKind::FinderStat, &link, false)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(
                quick_look_file(crate::product::ProductKind::FinderStat, &link)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }
}
