use std::path::{Component, Path, PathBuf};

use crate::models::{BtrfsInfo, SharedFolder, VolumeInfo};
use crate::platform::PlatformOps;
#[cfg(target_os = "linux")]
use crate::platform::parse_proc_mounts;

pub fn discover_volumes(_platform: &dyn PlatformOps) -> Vec<VolumeInfo> {
    #[cfg(windows)]
    {
        discover_windows_volumes()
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
            let usb_base = PathBuf::from(format!("/volumeUSB{i}"));
            if usb_base.is_dir()
                && let Ok(entries) = std::fs::read_dir(&usb_base)
            {
                let mut shares: Vec<PathBuf> = entries
                    .flatten()
                    .filter_map(|e| {
                        let ft = e.file_type().ok()?;
                        if !ft.is_dir() || ft.is_symlink() {
                            return None;
                        }
                        let name = e.file_name();
                        let name_str = name.to_string_lossy();
                        if name_str.starts_with("usbshare") {
                            Some(e.path())
                        } else {
                            None
                        }
                    })
                    .collect();
                shares.sort();
                for share_path in shares {
                    let share_name = share_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| format!("usbshare{i}"));
                    volumes.push(inspect_volume(
                        &share_path,
                        &format!("USB {i} ({share_name})"),
                        true,
                        true,
                    ));
                }
            }
        }

        for i in 1..=8 {
            let sata_base = PathBuf::from(format!("/volumeSATA{i}"));
            if sata_base.is_dir() {
                let mut found_sub = false;
                if let Ok(entries) = std::fs::read_dir(&sata_base) {
                    let mut shares: Vec<PathBuf> = entries
                        .flatten()
                        .filter_map(|e| {
                            let ft = e.file_type().ok()?;
                            if !ft.is_dir() || ft.is_symlink() {
                                return None;
                            }
                            let name = e.file_name();
                            let name_str = name.to_string_lossy();
                            if name_str.starts_with("satashare") {
                                Some(e.path())
                            } else {
                                None
                            }
                        })
                        .collect();
                    shares.sort();
                    for share_path in shares {
                        found_sub = true;
                        let share_name = share_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| format!("satashare{i}"));
                        volumes.push(inspect_volume(
                            &share_path,
                            &format!("eSATA {i} ({share_name})"),
                            true,
                            true,
                        ));
                    }
                }
                if !found_sub {
                    volumes.push(inspect_volume(
                        &sata_base,
                        &format!("eSATA {i}"),
                        true,
                        true,
                    ));
                }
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
            let has_mac_data = mac_data.is_dir();
            if has_mac_data {
                let mut mac_vol = inspect_volume(mac_data, "Macintosh HD (Data)", syno_os, false);
                mac_vol.shares = collect_macos_top_folders();
                push_unique(mac_vol);
            }

            // Discover mounted external drives under /Volumes on macOS via getfsstat(MNT_NOWAIT)
            // so stale unmounted directories, MNT_DONTBROWSE internal mounts, and hanging network mounts are skipped.
            // Deduplicate against `/` and `/System/Volumes/Data` by `statfs.f_fsid` rather than a hardcoded name.
            #[cfg(target_os = "macos")]
            {
                use std::ffi::{CStr, OsStr};
                use std::os::unix::ffi::OsStrExt;
                let fsid_key = |fsid: libc::fsid_t| -> [i32; 2] {
                    const _: () = assert!(
                        std::mem::size_of::<libc::fsid_t>() == std::mem::size_of::<[i32; 2]>()
                    );
                    // SAFETY: `libc::fsid_t` is a plain `#[repr(C)]` `[i32; 2]` with no padding.
                    unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(fsid) }
                };
                let all_mounts = crate::platform::macos_getfsstat();
                let mut system_fsids: std::collections::HashSet<[i32; 2]> =
                    std::collections::HashSet::new();
                for st in &all_mounts {
                    // SAFETY: `f_mntonname` is a NUL-terminated C string from `getfsstat`.
                    let mnt_bytes = unsafe { CStr::from_ptr(st.f_mntonname.as_ptr()) }.to_bytes();
                    if mnt_bytes == b"/" || mnt_bytes == b"/System/Volumes/Data" {
                        system_fsids.insert(fsid_key(st.f_fsid));
                    }
                }
                let mut ext_vols: Vec<PathBuf> = all_mounts
                    .into_iter()
                    .filter_map(|st| {
                        #[allow(clippy::unnecessary_cast)]
                        if (u64::from(st.f_flags) & (libc::MNT_DONTBROWSE as u64)) != 0 {
                            return None;
                        }
                        if system_fsids.contains(&fsid_key(st.f_fsid)) {
                            return None;
                        }
                        // SAFETY: `f_fstypename` and `f_mntonname` are NUL-terminated C strings from `getfsstat`.
                        let fst =
                            unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) }.to_string_lossy();
                        if crate::platform::is_network_fstype_name(&fst) {
                            return None;
                        }
                        // SAFETY: `f_mntonname` is a NUL-terminated C string from `getfsstat`.
                        let mnt_bytes =
                            unsafe { CStr::from_ptr(st.f_mntonname.as_ptr()) }.to_bytes();
                        let mnt_path = PathBuf::from(OsStr::from_bytes(mnt_bytes));
                        let rel = mnt_path.strip_prefix("/Volumes").ok()?;
                        let mut comps = rel.components();
                        let first = comps.next()?;
                        if comps.next().is_some() {
                            return None;
                        }
                        let name_str = first.as_os_str().to_string_lossy();
                        if matches!(
                            name_str.as_ref(),
                            "Recovery"
                                | "Preboot"
                                | "VM"
                                | "Update"
                                | "xarts"
                                | "iSCPreboot"
                                | "Hardware"
                        ) || name_str.starts_with('.')
                        {
                            return None;
                        }
                        Some(mnt_path)
                    })
                    .collect();
                ext_vols.sort();
                ext_vols.dedup();
                for p in ext_vols {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.to_string_lossy().into_owned());
                    push_unique(inspect_volume(&p, &name, syno_os, false));
                }
            }

            // Discover mounted local drives on Linux (excluding pseudo/snap/container mounts
            // and deduplicating mounts sharing the same st_dev or Btrfs backing device).
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::MetadataExt;
                if let Ok(contents) = std::fs::read_to_string("/proc/mounts") {
                    let parsed = parse_proc_mounts(&contents);
                    let mut seen_devs: std::collections::HashSet<u64> =
                        std::collections::HashSet::new();
                    let mut seen_btrfs_devices: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    if let Ok(root_meta) = std::fs::metadata("/") {
                        seen_devs.insert(root_meta.dev());
                    }
                    if let Some(root_entry) = parsed.get(Path::new("/"))
                        && root_entry.fs_type.eq_ignore_ascii_case("btrfs")
                    {
                        seen_btrfs_devices.insert(root_entry.device.clone());
                    }

                    let mut mounts: Vec<_> = parsed.into_values().collect();
                    mounts.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
                    for m in mounts {
                        let mp = m.mount_point.to_string_lossy();
                        if mp == "/"
                            || is_ignored_linux_mount(&mp, &m.fs_type)
                            || crate::platform::is_network_fstype_name(&m.fs_type)
                        {
                            continue;
                        }
                        if m.fs_type.eq_ignore_ascii_case("btrfs")
                            && !seen_btrfs_devices.insert(m.device.clone())
                        {
                            continue;
                        }
                        let Ok(meta) = std::fs::metadata(&m.mount_point) else {
                            continue;
                        };
                        if !meta.is_dir() || !seen_devs.insert(meta.dev()) {
                            continue;
                        }
                        let name = m
                            .mount_point
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| mp.into_owned());
                        push_unique(inspect_volume(&m.mount_point, &name, syno_os, false));
                    }
                }
            }

            if !has_mac_data {
                push_unique(inspect_volume(Path::new("/"), "Root (/)", syno_os, false));
            }
        }

        volumes
    }
}

#[cfg(windows)]
const WIN_DRIVE_REMOVABLE: u32 = 2;
#[cfg(windows)]
const WIN_DRIVE_FIXED: u32 = 3;
#[cfg(windows)]
const WIN_DRIVE_REMOTE: u32 = 4;

#[cfg(windows)]
const WIN_SEM_FAILCRITICALERRORS: u32 = 0x0001;
#[cfg(windows)]
const WIN_SEM_NOOPENFILEERRORBOX: u32 = 0x8000;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetThreadErrorMode(dw_new_mode: u32, lp_old_mode: *mut u32) -> i32;
}

#[cfg(windows)]
struct ThreadErrorModeGuard {
    old_mode: u32,
    active: bool,
}

#[cfg(windows)]
impl Drop for ThreadErrorModeGuard {
    fn drop(&mut self) {
        if self.active {
            let mut ignored: u32 = 0;
            // SAFETY: restores the previous thread error mode saved by `SetThreadErrorMode`.
            unsafe {
                SetThreadErrorMode(self.old_mode, &mut ignored);
            }
        }
    }
}

#[cfg(windows)]
fn probe_windows_drive(drive_str: String, drive_nul: Vec<u16>, dtype: u32) -> Option<VolumeInfo> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;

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
    let short_drive = drive_str.trim_end_matches('\\');
    let display_name = if label.is_empty() {
        match dtype {
            WIN_DRIVE_REMOVABLE => format!("Removable Disk ({short_drive})"),
            WIN_DRIVE_REMOTE => format!("Network Drive ({short_drive})"),
            _ => format!("Local Disk ({short_drive})"),
        }
    } else {
        format!("{label} ({short_drive})")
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
    if matches!(dtype, WIN_DRIVE_REMOVABLE | WIN_DRIVE_REMOTE) && vol.total_bytes == 0 {
        return None;
    }
    Some(vol)
}

#[cfg(windows)]
fn discover_windows_volumes() -> Vec<VolumeInfo> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::time::Duration;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetLogicalDriveStringsW, QueryDosDeviceW,
    };

    let mut old_mode: u32 = 0;
    // SAFETY: suppresses OS modal dialogs for empty optical/card-reader drives on this thread.
    let sem_ok = unsafe {
        SetThreadErrorMode(
            WIN_SEM_FAILCRITICALERRORS | WIN_SEM_NOOPENFILEERRORBOX,
            &mut old_mode,
        )
    };
    let _sem_guard = ThreadErrorModeGuard {
        old_mode,
        active: sem_ok != 0,
    };

    let mut volumes = Vec::new();
    let mut buf = vec![0u16; 512];
    // SAFETY: `buf` is a valid writable UTF-16 buffer of length `buf.len()`.
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len > buf.len() {
        return volumes;
    }

    let user_profile = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_dir());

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
        if !matches!(
            dtype,
            WIN_DRIVE_FIXED | WIN_DRIVE_REMOVABLE | WIN_DRIVE_REMOTE
        ) {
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
        let vol_opt = if dtype == WIN_DRIVE_REMOTE {
            // Avoid blocking drive discovery for 20-30s on disconnected/offline SMB shares.
            let (tx, rx) = std::sync::mpsc::channel();
            let ds = drive_str.clone();
            let dn = drive_nul.clone();
            std::thread::spawn(move || {
                let mut old: u32 = 0;
                // SAFETY: suppress modal dialogs on the probe worker thread as well.
                unsafe {
                    SetThreadErrorMode(
                        WIN_SEM_FAILCRITICALERRORS | WIN_SEM_NOOPENFILEERRORBOX,
                        &mut old,
                    );
                }
                let _ = tx.send(probe_windows_drive(ds, dn, dtype));
            });
            rx.recv_timeout(Duration::from_millis(500)).ok().flatten()
        } else {
            probe_windows_drive(drive_str.clone(), drive_nul, dtype)
        };

        let Some(mut vol) = vol_opt else {
            continue;
        };

        if let Some(ref profile) = user_profile {
            let prof_str = profile.to_string_lossy().replace('/', "\\");
            let drv_prefix = drive_str.replace('/', "\\");
            if prof_str
                .to_ascii_lowercase()
                .starts_with(&drv_prefix.to_ascii_lowercase())
            {
                vol.shares = collect_quick_subfolders(profile);
            }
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

#[cfg(not(windows))]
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

#[cfg(any(target_os = "linux", test))]
fn is_ignored_linux_mount(mount_path: &str, fs_type: &str) -> bool {
    if crate::platform::is_network_fstype_name(fs_type) {
        return true;
    }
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
            | "erofs"
            | "autofs"
            | "ramfs"
            | "rpc_pipefs"
            | "nsfs"
            | "binfmt_misc"
            | "efivarfs"
            | "bpf"
            | "fuse.portal"
            | "fuse.gvfsd-fuse"
            | "fuse.snapfuse"
            | "fuse.lxcfs"
    );
    if ignored_fs {
        return true;
    }
    let has_prefix = |prefix: &str| {
        mount_path == prefix
            || (mount_path.starts_with(prefix)
                && mount_path.as_bytes().get(prefix.len()) == Some(&b'/'))
    };
    has_prefix("/proc")
        || has_prefix("/sys")
        || has_prefix("/dev")
        || has_prefix("/run/user")
        || has_prefix("/run/lock")
        || has_prefix("/run/credentials")
        || has_prefix("/snap")
        || has_prefix("/var/snap")
        || has_prefix("/boot")
        || has_prefix("/var/lib/docker")
        || has_prefix("/var/lib/containers")
        || has_prefix("/nix/store")
        || has_prefix("/sysroot")
        || has_prefix("/.snapshots")
        || mount_path.starts_with("/tmp/.mount_")
}

pub fn get_volume_capacity(path: &Path, _platform: &dyn PlatformOps) -> VolumeInfo {
    let clean = lexical_clean(path);
    let name = clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| {
            let s = clean.to_string_lossy().into_owned();
            if s.is_empty() { "/".to_string() } else { s }
        });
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

    if is_windows_drive_root_str(&clean.to_string_lossy()) {
        return true;
    }

    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

        let stripped = crate::platform::strip_extended_win_path(&clean);
        let mut wide: Vec<u16> = stripped.as_os_str().encode_wide().collect();
        wide.push(0);
        let mut vol_buf = vec![0u16; 260];
        // SAFETY: valid NUL-terminated UTF-16 input and writable buffer.
        let ok = unsafe {
            GetVolumePathNameW(wide.as_ptr(), vol_buf.as_mut_ptr(), vol_buf.len() as u32)
        };
        if ok != 0 {
            let n = vol_buf.iter().position(|&c| c == 0).unwrap_or(0);
            let vol_str = OsString::from_wide(&vol_buf[..n])
                .to_string_lossy()
                .into_owned();
            let a = stripped
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase();
            let b = vol_str
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_ascii_lowercase();
            if !a.is_empty() && a == b {
                return true;
            }
        }
    }

    let mounts = platform.mount_points();
    #[cfg(not(unix))]
    {
        mounts.contains(&clean)
    }

    #[cfg(unix)]
    {
        if mounts.contains(&clean) {
            return true;
        }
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
        false
    }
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

fn is_windows_drive_root_str(s: &str) -> bool {
    let stripped = crate::platform::strip_extended_win_path_str(s);
    let trimmed = stripped.trim_end_matches(['\\', '/']);
    let b = trimmed.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn volume_id_for_path(clean: &Path) -> String {
    let raw = clean.to_string_lossy();
    let stripped = crate::platform::strip_extended_win_path_str(&raw);
    if is_windows_drive_root_str(&stripped) {
        let drive = stripped.as_bytes()[0].to_ascii_lowercase() as char;
        return drive.to_string();
    }
    clean
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string())
}

pub fn extract_volume_root(path: &Path) -> String {
    let clean = lexical_clean(path);
    let raw = clean.to_string_lossy();
    let stripped = crate::platform::strip_extended_win_path_str(&raw);
    let sb = stripped.as_bytes();
    if sb.len() >= 2 && sb[0].is_ascii_alphabetic() && sb[1] == b':' {
        let drive = sb[0].to_ascii_uppercase() as char;
        return format!("{drive}:\\");
    }
    if let Some(rest) = stripped.strip_prefix(r"\\") {
        let mut parts = rest.split('\\').filter(|s| !s.is_empty());
        if let (Some(server), Some(share)) = (parts.next(), parts.next()) {
            return format!(r"\\{server}\{share}");
        }
    }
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
    let id = volume_id_for_path(&clean);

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
    let is_apfs = cfg!(target_os = "macos") && fs_type.eq_ignore_ascii_case("apfs");
    let used_bytes = if is_apfs {
        // On APFS (especially macOS 13+ sealed root snapshot `/`), `f_blocks - f_bfree` only
        // reflects the single volume's blocks rather than the shared container, contradicting
        // `f_bavail`. Computing `total - free` keeps `used_bytes`, `free_bytes`, and `percent_used` consistent.
        total_bytes.saturating_sub(free_bytes)
    } else {
        blocks.saturating_sub(bfree).saturating_mul(block_size)
    };

    let usable = if is_apfs {
        total_bytes
    } else {
        used_bytes.saturating_add(free_bytes)
    };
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
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNameW,
    };

    let clean = crate::platform::strip_extended_win_path(path);
    let mut wide: Vec<u16> = clean.as_os_str().encode_wide().collect();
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

    let mut vol_buf = vec![0u16; 260];
    // SAFETY: `wide` is NUL-terminated UTF-16 and `vol_buf` is valid writable storage.
    let ok_vol =
        unsafe { GetVolumePathNameW(wide.as_ptr(), vol_buf.as_mut_ptr(), vol_buf.len() as u32) };
    let root_wide = if ok_vol != 0 {
        let n = vol_buf.iter().position(|&c| c == 0).unwrap_or(0);
        let mut v = vol_buf[..n].to_vec();
        v.push(0);
        v
    } else {
        let root = extract_volume_root(&clean);
        let mut v: Vec<u16> = OsString::from(root).encode_wide().collect();
        v.push(0);
        v
    };
    let mut fs_buf = vec![0u16; 64];
    // SAFETY: valid NUL-terminated volume root and writable `fs_buf`.
    let ok_fs = unsafe {
        GetVolumeInformationW(
            root_wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_buf.as_mut_ptr(),
            fs_buf.len() as u32,
        )
    };
    let filesystem_type = if ok_fs != 0 {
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

    Some(FsStats {
        total_bytes,
        used_bytes,
        free_bytes: free_avail,
        purgeable_bytes: 0,
        percent_used,
        filesystem_type,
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
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            match &bytes[i + 1..i + 4] {
                b"040" => {
                    out.push(' ');
                    i += 4;
                    continue;
                }
                b"011" => {
                    out.push('\t');
                    i += 4;
                    continue;
                }
                b"012" => {
                    out.push('\n');
                    i += 4;
                    continue;
                }
                b"134" => {
                    out.push('\\');
                    i += 4;
                    continue;
                }
                _ => {}
            }
        }
        let ch = raw[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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
        assert_eq!(extract_volume_root(Path::new(r"C:\Users\alice")), r"C:\");
        assert_eq!(extract_volume_root(Path::new(r"\\?\d:\Projects")), r"D:\");
        assert_eq!(
            extract_volume_root(Path::new(r"\\nas\media\movies")),
            r"\\nas\media"
        );
        assert_eq!(volume_id_for_path(Path::new(r"C:\")), "c");
        assert_eq!(volume_id_for_path(Path::new(r"D:\")), "d");
        assert!(is_mount_root(Path::new(r"C:\"), &RealPlatform));
    }

    #[test]
    fn unescape_mount_spaces_and_linux_mount_filters_work() {
        assert_eq!(
            unescape_mount_spaces(r"/mnt/My\040Drive\011tab\012nl\134end\134040"),
            "/mnt/My Drive\ttab\nnl\\end\\040"
        );
        assert!(is_ignored_linux_mount("/run/user/1000/doc", "fuse.portal"));
        assert!(is_ignored_linux_mount(
            "/run/user/1000/gvfs",
            "fuse.gvfsd-fuse"
        ));
        assert!(is_ignored_linux_mount("/nix/store", "ext4"));
        assert!(is_ignored_linux_mount("/var/snap/firefox/common", "ext4"));
        assert!(is_ignored_linux_mount(
            "/tmp/.mount_AppImg123",
            "fuse.appimage"
        ));
        assert!(is_ignored_linux_mount("/run/credentials/systemd", "tmpfs"));
        assert!(is_ignored_linux_mount("/sysroot", "btrfs"));
        assert!(is_ignored_linux_mount("/.snapshots", "btrfs"));
        assert!(is_ignored_linux_mount("/mnt/img", "erofs"));
        assert!(is_ignored_linux_mount("/mnt/nas", "nfs"));
        assert!(is_ignored_linux_mount("/mnt/nas4", "nfs4"));
        assert!(is_ignored_linux_mount("/mnt/smb", "cifs"));
        assert!(is_ignored_linux_mount("/mnt/ssh", "fuse.sshfs"));
        assert!(!is_ignored_linux_mount("/mnt/data", "ext4"));
        assert!(!is_ignored_linux_mount("/home", "btrfs"));
    }

    #[test]
    fn discovers_volumes_on_host_with_valid_capacity() {
        let vols = discover_volumes(&RealPlatform);
        assert!(!vols.is_empty());
        let cap = get_volume_capacity(Path::new("/"), &RealPlatform);
        assert!(cap.total_bytes > 0);
        assert_ne!(cap.filesystem_type, "");
        #[cfg(target_os = "macos")]
        {
            if cap.filesystem_type.eq_ignore_ascii_case("apfs") {
                assert_eq!(
                    cap.used_bytes,
                    cap.total_bytes.saturating_sub(cap.free_bytes)
                );
            }
            if Path::new("/System/Volumes/Data").is_dir() {
                assert!(
                    !vols.iter().any(|v| v.mount_path == "/"),
                    "should not emit duplicate Root (/) alongside Macintosh HD (Data)"
                );
            }
        }
    }
}
