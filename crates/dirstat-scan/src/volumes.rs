use std::path::{Component, Path, PathBuf};

use crate::models::{BtrfsInfo, SharedFolder, VolumeInfo};
use crate::platform::PlatformOps;
#[cfg(target_os = "linux")]
use crate::platform::parse_proc_mounts;

pub fn discover_volumes(_platform: &dyn PlatformOps) -> Vec<VolumeInfo> {
    #[cfg(windows)]
    {
        return discover_windows_volumes();
    }

    #[cfg(not(windows))]
    {
        let mut volumes = Vec::new();
        let syno_os = is_synology_os();

        for i in 1..=32 {
            let vol_path = PathBuf::from(format!("/volume{i}"));
            if vol_path.is_dir() {
                volumes.push(inspect_volume(
                    &vol_path,
                    &format!("Volume {i}"),
                    true,
                    true,
                ));
            }
        }

        for i in 1..=8 {
            let vol_path = PathBuf::from(format!("/volumeUSB{i}"));
            if vol_path.is_dir() {
                volumes.push(inspect_volume(&vol_path, &format!("USB {i}"), true, true));
            }
        }

        if volumes.is_empty() {
            let mut seen_mounts: std::collections::HashSet<PathBuf> =
                std::collections::HashSet::new();
            let mut push_unique = |vol: VolumeInfo| {
                let key = PathBuf::from(&vol.mount_path);
                if seen_mounts.insert(key) {
                    volumes.push(vol);
                }
            };

            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
                && home.is_dir()
            {
                let base = home
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "home".to_string());
                let mut home_vol = inspect_volume(&home, &format!("Home ({base})"), syno_os, false);
                home_vol.shares = collect_quick_subfolders(&home);
                push_unique(home_vol);
            }

            let mac_data = Path::new("/System/Volumes/Data");
            if mac_data.is_dir() {
                let mut mac_vol = inspect_volume(mac_data, "Macintosh HD (Data)", syno_os, false);
                mac_vol.shares = collect_macos_top_folders();
                push_unique(mac_vol);
            }

            // Discover external/mounted drives under /Volumes on macOS (skipping symlinks and APFS internal system volumes)
            let mac_volumes = Path::new("/Volumes");
            if mac_volumes.is_dir()
                && let Ok(entries) = std::fs::read_dir(mac_volumes)
            {
                let mut ext_vols: Vec<PathBuf> = entries
                    .flatten()
                    .filter_map(|e| {
                        let ft = e.file_type().ok()?;
                        if !ft.is_dir() || ft.is_symlink() {
                            return None;
                        }
                        let name = e.file_name();
                        let name_str = name.to_string_lossy();
                        if matches!(
                            name_str.as_ref(),
                            "Recovery"
                                | "Preboot"
                                | "VM"
                                | "Update"
                                | "xarts"
                                | "iSCPreboot"
                                | "Hardware"
                                | "Macintosh HD"
                        ) || name_str.starts_with('.')
                        {
                            return None;
                        }
                        Some(e.path())
                    })
                    .collect();
                ext_vols.sort();
                for p in ext_vols {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned());
                    push_unique(inspect_volume(&p, &name, syno_os, false));
                }
            }

            // Discover mounted local drives on Linux (excluding pseudo/snap/container mounts)
            #[cfg(target_os = "linux")]
            {
                if let Ok(contents) = std::fs::read_to_string("/proc/mounts") {
                    let mut mounts: Vec<_> = parse_proc_mounts(&contents).into_values().collect();
                    mounts.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
                    for m in mounts {
                        let mp = m.mount_point.to_string_lossy();
                        if mp == "/" || is_ignored_linux_mount(&mp, &m.fs_type) {
                            continue;
                        }
                        if m.mount_point.is_dir() {
                            let name = m
                                .mount_point
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| mp.into_owned());
                            push_unique(inspect_volume(&m.mount_point, &name, syno_os, false));
                        }
                    }
                }
            }

            push_unique(inspect_volume(Path::new("/"), "Root (/)", syno_os, false));
        }

        volumes
    }
}

#[cfg(windows)]
fn discover_windows_volumes() -> Vec<VolumeInfo> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW, QueryDosDeviceW,
    };

    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_REMOTE: u32 = 4;

    let mut volumes = Vec::new();
    let mut buf = vec![0u16; 512];
    // SAFETY: `buf` is a valid writable UTF-16 buffer of length `buf.len()`.
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len > buf.len() {
        return volumes;
    }

    let mut start = 0;
    while start < len {
        let end = buf[start..len]
            .iter()
            .position(|&c| c == 0)
            .map(|p| start + p)
            .unwrap_or(len);
        if end == start {
            break;
        }
        let slice = &buf[start..end];
        start = end + 1;

        let mut drive_nul: Vec<u16> = slice.to_vec();
        drive_nul.push(0);
        // SAFETY: `drive_nul` is NUL-terminated UTF-16.
        let dtype = unsafe { GetDriveTypeW(drive_nul.as_ptr()) };
        if !matches!(dtype, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_REMOTE) {
            continue;
        }

        // Filter out `subst` virtual drives (WinDirStat #127): QueryDosDeviceW("X:") returns `\??\...`.
        if slice.len() >= 2 && slice[1] == b':' as u16 {
            let dev_name = [slice[0], b':' as u16, 0u16];
            let mut target = vec![0u16; 512];
            // SAFETY: valid NUL-terminated device name and writable buffer.
            let tlen = unsafe {
                QueryDosDeviceW(dev_name.as_ptr(), target.as_mut_ptr(), target.len() as u32)
            } as usize;
            if tlen >= 4
                && target[0] == b'\\' as u16
                && target[1] == b'?' as u16
                && target[2] == b'?' as u16
                && target[3] == b'\\' as u16
            {
                continue;
            }
        }

        let drive_str = OsString::from_wide(slice).to_string_lossy().into_owned();
        let mut label_buf = vec![0u16; 256];
        let mut fs_buf = vec![0u16; 64];
        // SAFETY: valid buffers passed to GetVolumeInformationW.
        let ok = unsafe {
            GetVolumeInformationW(
                drive_nul.as_ptr(),
                label_buf.as_mut_ptr(),
                label_buf.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_buf.as_mut_ptr(),
                fs_buf.len() as u32,
            )
        };
        let label = if ok != 0 {
            let n = label_buf.iter().position(|&c| c == 0).unwrap_or(0);
            OsString::from_wide(&label_buf[..n])
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        };
        let display_name = if label.is_empty() {
            format!("Local Disk ({})", drive_str.trim_end_matches('\\'))
        } else {
            format!("{label} ({})", drive_str.trim_end_matches('\\'))
        };
        let mut vol = inspect_volume(Path::new(&drive_str), &display_name, false, false);
        if ok != 0 {
            let n = fs_buf.iter().position(|&c| c == 0).unwrap_or(0);
            let fst = OsString::from_wide(&fs_buf[..n])
                .to_string_lossy()
                .to_ascii_lowercase();
            if !fst.is_empty() {
                vol.filesystem_type = fst;
            }
        }
        if drive_str.eq_ignore_ascii_case("C:\\")
            && let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from)
            && profile.is_dir()
        {
            vol.shares = collect_quick_subfolders(&profile);
        }
        volumes.push(vol);
    }

    volumes
}

fn collect_quick_subfolders(home: &Path) -> Vec<SharedFolder> {
    let preferred = [
        "Desktop",
        "Documents",
        "Downloads",
        "Applications",
        "Library",
        "Movies",
        "Music",
        "Pictures",
        "Videos",
        "Projects",
    ];
    let mut out = Vec::new();
    for name in preferred {
        let p = home.join(name);
        if p.is_dir() {
            out.push(SharedFolder {
                name: name.to_string(),
                path: p.to_string_lossy().into_owned(),
                is_recycle: false,
            });
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn collect_macos_top_folders() -> Vec<SharedFolder> {
    let mut out = Vec::new();
    for (label, path) in [
        ("Users", "/Users"),
        ("Applications", "/Applications"),
        ("Library", "/Library"),
    ] {
        let p = Path::new(path);
        if p.is_dir() {
            out.push(SharedFolder {
                name: label.to_string(),
                path: path.to_string(),
                is_recycle: false,
            });
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn is_ignored_linux_mount(mount_path: &str, fs_type: &str) -> bool {
    let ignored_fs = matches!(
        fs_type,
        "proc"
            | "sysfs"
            | "devtmpfs"
            | "devpts"
            | "tmpfs"
            | "cgroup"
            | "cgroup2"
            | "pstore"
            | "securityfs"
            | "debugfs"
            | "tracefs"
            | "configfs"
            | "fusectl"
            | "hugetlbfs"
            | "mqueue"
            | "overlay"
            | "squashfs"
            | "autofs"
            | "ramfs"
            | "rpc_pipefs"
            | "nsfs"
            | "binfmt_misc"
            | "efivarfs"
            | "bpf"
    );
    if ignored_fs {
        return true;
    }
    mount_path.starts_with("/proc")
        || mount_path.starts_with("/sys")
        || mount_path.starts_with("/dev")
        || mount_path.starts_with("/run/user")
        || mount_path.starts_with("/run/lock")
        || mount_path.starts_with("/snap")
        || mount_path.starts_with("/boot")
        || mount_path.starts_with("/var/lib/docker")
        || mount_path.starts_with("/var/lib/containers")
}

pub fn get_volume_capacity(path: &Path, _platform: &dyn PlatformOps) -> VolumeInfo {
    let clean = lexical_clean(path);
    let name = clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string());
    inspect_volume(&clean, &name, is_synology_os(), false)
}

pub fn is_synology_os() -> bool {
    Path::new("/etc/synoinfo.conf").exists() || Path::new("/usr/syno").exists()
}

pub fn is_mount_root(path: &Path, platform: &dyn PlatformOps) -> bool {
    let clean = lexical_clean(path);
    if clean == Path::new("/") {
        return true;
    }

    let mounts = platform.mount_points();
    if mounts.contains(&clean) {
        return true;
    }

    #[cfg(unix)]
    {
        let should_fallback_dev = mounts.is_empty()
            || (cfg!(not(target_os = "linux"))
                && mounts.len() == 1
                && mounts.contains(Path::new("/")));
        if should_fallback_dev {
            use std::os::unix::fs::MetadataExt;
            if let (Ok(st), Some(parent)) = (std::fs::metadata(&clean), clean.parent())
                && let Ok(parent_st) = std::fs::metadata(parent)
            {
                return st.dev() != parent_st.dev();
            }
        }
    }

    false
}

pub fn inspect_btrfs(
    target_path: &Path,
    vol_info: Option<&VolumeInfo>,
    scanned_allocated: u64,
    platform: &dyn PlatformOps,
) -> BtrfsInfo {
    let target_is_mount = is_mount_root(target_path, platform);
    #[cfg(target_os = "linux")]
    let mounts_contents = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    let mounts_contents = String::new();

    inspect_btrfs_from_mounts(
        target_path,
        &mounts_contents,
        vol_info,
        scanned_allocated,
        target_is_mount,
    )
}

pub fn inspect_btrfs_from_mounts(
    target_path: &Path,
    mounts_contents: &str,
    vol_info: Option<&VolumeInfo>,
    scanned_allocated: u64,
    target_is_mount_root: bool,
) -> BtrfsInfo {
    let clean_target = lexical_clean(target_path);
    let mut info = BtrfsInfo::default();

    let mut best_len: Option<usize> = None;
    let mut best_fs = String::new();
    let mut best_mount = String::new();
    let mut best_opts = String::new();

    for line in mounts_contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_ascii_whitespace();
        let (Some(_device), Some(mount_raw), Some(fs_type), Some(opts)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let mount_point = unescape_mount_spaces(mount_raw);
        let mount_path = Path::new(&mount_point);
        if clean_target == mount_path || mount_point == "/" || clean_target.starts_with(mount_path)
        {
            let mlen = mount_point.len();
            if best_len.is_none_or(|cur| mlen > cur) {
                best_len = Some(mlen);
                best_mount = mount_point;
                best_fs = fs_type.to_string();
                best_opts = opts.to_string();
            }
        }
    }

    if best_len.is_some() {
        info.mount_point = best_mount;
        info.mount_options = best_opts.clone();
        if best_fs.eq_ignore_ascii_case("btrfs") {
            info.is_btrfs = true;
            info.compression = "none".to_string();
            for opt in best_opts.split(',') {
                if let Some(val) = opt.strip_prefix("compress-force=") {
                    info.compression = val.to_string();
                } else if let Some(val) = opt.strip_prefix("compress=") {
                    info.compression = val.to_string();
                } else if opt == "compress" {
                    info.compression = "zlib".to_string();
                } else if let Some(val) = opt.strip_prefix("subvol=") {
                    info.subvolume = val.to_string();
                }
            }
        }
    }

    if let Some(vol) = vol_info
        && vol.used_bytes > 0
        && target_is_mount_root
        && vol.used_bytes > scanned_allocated
    {
        info.unaccounted_gap = vol.used_bytes - scanned_allocated;
    }

    info
}

pub fn extract_volume_root(path: &Path) -> String {
    let clean = lexical_clean(path);
    let mut comps = clean.components();
    if let Some(Component::RootDir) = comps.next()
        && let Some(Component::Normal(first)) = comps.next()
    {
        let s = first.to_string_lossy();
        if s.starts_with("volume") {
            return format!("/{s}");
        }
    }
    "/".to_string()
}

fn inspect_volume(
    mount_path: &Path,
    name: &str,
    is_syno: bool,
    include_shares: bool,
) -> VolumeInfo {
    let clean = lexical_clean(mount_path);
    let clean_str = clean.to_string_lossy().into_owned();
    let id = clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string());

    let mut info = VolumeInfo {
        id,
        name: name.to_string(),
        mount_path: clean_str.clone(),
        total_bytes: 0,
        used_bytes: 0,
        free_bytes: 0,
        purgeable_bytes: 0,
        percent_used: 0.0,
        filesystem_type: "unknown".to_string(),
        is_synology: is_syno,
        shares: Vec::new(),
    };

    if let Some(fs_stats) = stat_volume_fs(&clean) {
        info.total_bytes = fs_stats.total_bytes;
        info.used_bytes = fs_stats.used_bytes;
        info.free_bytes = fs_stats.free_bytes;
        info.purgeable_bytes = fs_stats.purgeable_bytes;
        info.percent_used = fs_stats.percent_used;
        info.filesystem_type = fs_stats.filesystem_type;
    }

    if include_shares
        && (is_syno || clean_str.starts_with("/volume"))
        && let Ok(entries) = std::fs::read_dir(&clean)
    {
        let mut shares = Vec::new();
        for entry in entries.flatten() {
            if let Ok(ft) = entry.file_type()
                && ft.is_dir()
            {
                let share_name = entry.file_name().to_string_lossy().into_owned();
                if !share_name.starts_with('@') {
                    let is_recycle = share_name == "#recycle";
                    shares.push(SharedFolder {
                        name: share_name,
                        path: entry.path().to_string_lossy().into_owned(),
                        is_recycle,
                    });
                }
            }
        }
        shares.sort_by(|a, b| a.name.cmp(&b.name));
        info.shares = shares;
    }

    info
}

struct FsStats {
    total_bytes: u64,
    used_bytes: u64,
    free_bytes: u64,
    purgeable_bytes: u64,
    percent_used: f64,
    filesystem_type: String,
}

#[cfg(unix)]
fn stat_volume_fs(path: &Path) -> Option<FsStats> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `c_path` is a valid NUL-terminated path and `stat` is a valid aligned `statfs` buffer.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `libc::statfs` succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };

    #[cfg(target_os = "macos")]
    #[allow(clippy::unnecessary_cast)]
    let (block_size, fs_type) = {
        use std::ffi::CStr;
        let bsize = (stat.f_bsize as u64).max(1);
        // SAFETY: `f_fstypename` is a NUL-terminated C string populated by `libc::statfs`.
        let fst = unsafe { CStr::from_ptr(stat.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        (
            bsize,
            if fst.is_empty() {
                "unknown".to_string()
            } else {
                fst
            },
        )
    };

    #[cfg(target_os = "linux")]
    #[allow(clippy::unnecessary_cast)]
    let (block_size, fs_type) = {
        let raw_bsize = if stat.f_frsize > 0 {
            stat.f_frsize
        } else {
            stat.f_bsize
        };
        let bsize = (raw_bsize as u64).max(1);
        let fst = detect_fstype_from_proc(path);
        (bsize, fst)
    };

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[allow(clippy::unnecessary_cast)]
    let (block_size, fs_type) = ((stat.f_bsize as u64).max(1), "unknown".to_string());

    #[allow(clippy::unnecessary_cast)]
    let blocks = stat.f_blocks as u64;
    #[allow(clippy::unnecessary_cast)]
    let bfree = stat.f_bfree as u64;
    #[allow(clippy::unnecessary_cast)]
    let bavail = stat.f_bavail as u64;

    let total_bytes = blocks.saturating_mul(block_size);
    let free_bytes = bavail.saturating_mul(block_size);
    let used_bytes = blocks.saturating_sub(bfree).saturating_mul(block_size);

    let usable = used_bytes.saturating_add(free_bytes);
    let mut percent_used = if usable > 0 {
        (used_bytes as f64 / usable as f64) * 100.0
    } else if total_bytes > 0 {
        (used_bytes as f64 / total_bytes as f64) * 100.0
    } else {
        0.0
    };
    if percent_used > 100.0 {
        percent_used = 100.0;
    }

    #[cfg(target_os = "macos")]
    let purgeable_bytes = macos_purgeable_bytes(path, free_bytes);
    #[cfg(not(target_os = "macos"))]
    let purgeable_bytes = 0;

    Some(FsStats {
        total_bytes,
        used_bytes,
        free_bytes,
        purgeable_bytes,
        percent_used,
        filesystem_type: fs_type,
    })
}

#[cfg(target_os = "macos")]
fn macos_purgeable_bytes(path: &Path, strict_free_bytes: u64) -> u64 {
    use std::ffi::c_void;
    use std::os::unix::ffi::OsStrExt;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFURLVolumeAvailableCapacityForImportantUsageKey: *const c_void;
        fn CFURLCreateFromFileSystemRepresentation(
            allocator: *const c_void,
            buffer: *const u8,
            buf_len: isize,
            is_directory: u8,
        ) -> *const c_void;
        fn CFURLCopyResourcePropertyForKey(
            url: *const c_void,
            key: *const c_void,
            property_value_type_ref_ptr: *mut *const c_void,
            error: *mut *const c_void,
        ) -> u8;
        fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() {
        return 0;
    }

    // SAFETY: CoreFoundation C API called with valid path buffer and released cleanly.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            1,
        );
        if url.is_null() {
            return 0;
        }
        let mut val_ref: *const c_void = std::ptr::null();
        let mut err_ref: *const c_void = std::ptr::null();
        let ok = CFURLCopyResourcePropertyForKey(
            url,
            kCFURLVolumeAvailableCapacityForImportantUsageKey,
            &mut val_ref,
            &mut err_ref,
        );
        CFRelease(url);
        if !err_ref.is_null() {
            CFRelease(err_ref);
        }
        if ok == 0 || val_ref.is_null() {
            return 0;
        }
        let mut important_avail: i64 = 0;
        let got = CFNumberGetValue(
            val_ref,
            K_CF_NUMBER_SINT64_TYPE,
            (&mut important_avail as *mut i64).cast::<c_void>(),
        );
        CFRelease(val_ref);
        if got == 0 || important_avail <= 0 {
            return 0;
        }
        (important_avail as u64).saturating_sub(strict_free_bytes)
    }
}

#[cfg(windows)]
fn stat_volume_fs(path: &Path) -> Option<FsStats> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut free_avail = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;
    // SAFETY: `wide` is NUL-terminated UTF-16 and output pointers are valid.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            &mut total_bytes,
            &mut total_free,
        )
    };
    if ok == 0 {
        return None;
    }
    let used_bytes = total_bytes.saturating_sub(total_free);
    let percent_used = if total_bytes > 0 {
        ((used_bytes as f64 / total_bytes as f64) * 100.0).min(100.0)
    } else {
        0.0
    };
    Some(FsStats {
        total_bytes,
        used_bytes,
        free_bytes: free_avail,
        purgeable_bytes: 0,
        percent_used,
        filesystem_type: "ntfs".to_string(),
    })
}

#[cfg(not(any(unix, windows)))]
fn stat_volume_fs(_path: &Path) -> Option<FsStats> {
    None
}

#[cfg(target_os = "linux")]
fn detect_fstype_from_proc(path: &Path) -> String {
    let Ok(contents) = std::fs::read_to_string("/proc/mounts") else {
        return "unknown".to_string();
    };
    let mounts = parse_proc_mounts(&contents);
    mounts
        .values()
        .filter(|entry| path.starts_with(&entry.mount_point))
        .max_by_key(|entry| entry.mount_point.as_os_str().len())
        .map(|entry| entry.fs_type.clone())
        .unwrap_or_else(|| "unknown".to_string())
}

fn unescape_mount_spaces(raw: &str) -> String {
    raw.replace("\\040", " ")
}

pub fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(c) => out.push(c),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::RealPlatform;

    #[test]
    fn parses_btrfs_mount_options_and_gap() {
        let mounts = "/dev/mapper/cachedev_0 /volume1 btrfs rw,relatime,compress=zstd:1,subvol=/@volume1 0 0\n";
        let vol = VolumeInfo {
            id: "volume1".to_string(),
            name: "Volume 1".to_string(),
            mount_path: "/volume1".to_string(),
            total_bytes: 1_000_000,
            used_bytes: 600_000,
            free_bytes: 400_000,
            purgeable_bytes: 0,
            percent_used: 60.0,
            filesystem_type: "btrfs".to_string(),
            is_synology: true,
            shares: Vec::new(),
        };
        let info =
            inspect_btrfs_from_mounts(Path::new("/volume1"), mounts, Some(&vol), 450_000, true);
        assert!(info.is_btrfs);
        assert_eq!(info.mount_point, "/volume1");
        assert_eq!(info.compression, "zstd:1");
        assert_eq!(info.subvolume, "/@volume1");
        assert_eq!(info.unaccounted_gap, 150_000);
    }

    #[test]
    fn extracts_synology_volume_roots() {
        assert_eq!(
            extract_volume_root(Path::new("/volume1/media/movies")),
            "/volume1"
        );
        assert_eq!(
            extract_volume_root(Path::new("/volumeUSB1/share")),
            "/volumeUSB1"
        );
        assert_eq!(extract_volume_root(Path::new("/Users/cwm/data")), "/");
    }

    #[test]
    fn discovers_volumes_on_host_with_valid_capacity() {
        let vols = discover_volumes(&RealPlatform);
        assert!(!vols.is_empty());
        let cap = get_volume_capacity(Path::new("/"), &RealPlatform);
        assert!(cap.total_bytes > 0);
        assert_ne!(cap.filesystem_type, "");
    }
}
