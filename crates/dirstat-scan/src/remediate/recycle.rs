use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::platform::{is_cloud_placeholder, is_windows_link_reparse_point, to_extended_win_path};

use super::{
    HASH_BUF_SIZE, TEMP_SEQ, blake3_file, clear_readonly_if_windows,
    clear_readonly_recursive_if_windows, collect_dir_user_files, has_symlink_ancestor,
    resolve_collision_free_dest, resolve_recycle_location,
};

pub(super) fn check_real_dir_if_exists(
    dir: &Path,
    scan_root: Option<&Path>,
) -> Result<bool, String> {
    if has_symlink_ancestor(dir, scan_root) {
        return Err(format!(
            "refusing #recycle path with symlinked ancestor: {}",
            dir.display()
        ));
    }
    match fs::symlink_metadata(to_extended_win_path(dir)) {
        Ok(meta) => {
            if meta.file_type().is_symlink()
                || is_windows_link_reparse_point(dir, &meta)
                || !meta.is_dir()
            {
                return Err(format!(
                    "refusing unsafe #recycle path (symlink or non-directory): {}",
                    dir.display()
                ));
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("failed to stat #recycle {}: {e}", dir.display())),
    }
}

pub(super) fn ensure_recycle_root(
    recycle_root: &Path,
    allow_create_dsm: bool,
    is_dsm_share: bool,
    scan_root: Option<&Path>,
) -> Result<(), String> {
    if check_real_dir_if_exists(recycle_root, scan_root)? {
        return Ok(());
    }
    if is_dsm_share && !allow_create_dsm {
        return Err(format!(
            "DSM Recycle Bin not enabled at {} (enable Recycle Bin in DSM Control Panel or set create_recycle_if_missing = true)",
            recycle_root.display()
        ));
    }
    if let Some(parent) = recycle_root.parent() {
        if has_symlink_ancestor(parent, scan_root) {
            return Err(format!(
                "refusing recycle parent with symlinked ancestor: {}",
                parent.display()
            ));
        }
        fs::create_dir_all(to_extended_win_path(parent))
            .map_err(|e| format!("failed to create recycle parent {}: {e}", parent.display()))?;
    }
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(to_extended_win_path(recycle_root)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if check_real_dir_if_exists(recycle_root, scan_root)? {
                Ok(())
            } else {
                Err(format!(
                    "failed to verify #recycle directory {}",
                    recycle_root.display()
                ))
            }
        }
        Err(e) => Err(format!(
            "failed to create #recycle directory {}: {e}",
            recycle_root.display()
        )),
    }
}

pub(super) fn create_subdir_no_symlink(base_dir: &Path, rel_sub: &Path) -> Result<(), String> {
    let mut cur = base_dir.to_path_buf();
    for comp in rel_sub.components() {
        let Component::Normal(seg) = comp else {
            return Err(format!(
                "invalid relative recycle path component in {}",
                rel_sub.display()
            ));
        };
        cur.push(seg);
        match fs::symlink_metadata(to_extended_win_path(&cur)) {
            Ok(meta) => {
                if meta.file_type().is_symlink()
                    || is_windows_link_reparse_point(&cur, &meta)
                    || !meta.is_dir()
                {
                    return Err(format!(
                        "refusing symlink or non-directory under #recycle: {}",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(to_extended_win_path(&cur)) {
                    Ok(()) => {}
                    Err(ce) if ce.kind() == io::ErrorKind::AlreadyExists => {
                        let meta =
                            fs::symlink_metadata(to_extended_win_path(&cur)).map_err(|se| {
                                format!("failed to stat recycle dir {}: {se}", cur.display())
                            })?;
                        if meta.file_type().is_symlink()
                            || is_windows_link_reparse_point(&cur, &meta)
                            || !meta.is_dir()
                        {
                            return Err(format!(
                                "refusing symlink or non-directory under #recycle: {}",
                                cur.display()
                            ));
                        }
                    }
                    Err(ce) => {
                        return Err(format!(
                            "failed to create recycle subdirectory {}: {ce}",
                            cur.display()
                        ));
                    }
                }
            }
            Err(e) => {
                return Err(format!(
                    "failed to stat recycle subdirectory {}: {e}",
                    cur.display()
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn move_to_recycle(
    clean_keeper: &Path,
    clean_target: &Path,
    scan_root: &str,
    create_recycle_if_missing: bool,
    is_dir: bool,
) -> Result<PathBuf, String> {
    let scan_root_opt = (!scan_root.trim().is_empty()).then(|| Path::new(scan_root));
    let loc = resolve_recycle_location(clean_target, clean_keeper, scan_root)?;
    ensure_recycle_root(
        &loc.recycle_root,
        create_recycle_if_missing,
        loc.is_dsm_share,
        scan_root_opt,
    )?;

    if let Some(rel_parent) = loc.rel_path.parent()
        && !rel_parent.as_os_str().is_empty()
    {
        create_subdir_no_symlink(&loc.recycle_root, rel_parent)?;
    }

    let empty_reserved = HashSet::new();
    let dest = resolve_collision_free_dest(&loc.recycle_root, &loc.rel_path, &empty_reserved);
    if has_symlink_ancestor(&dest, scan_root_opt) {
        return Err(format!(
            "refusing recycle destination with symlinked ancestor: {}",
            dest.display()
        ));
    }

    match fs::rename(
        to_extended_win_path(clean_target),
        to_extended_win_path(&dest),
    ) {
        Ok(()) => Ok(dest),
        Err(e) if is_exdev_error(&e) => {
            if is_dir {
                copy_verify_remove_dir(clean_target, &dest)?;
            } else {
                copy_verify_remove_file(clean_target, &dest)?;
            }
            Ok(dest)
        }
        Err(e) => Err(format!(
            "failed to move {} to {}: {e}",
            clean_target.display(),
            dest.display()
        )),
    }
}

pub(super) fn is_exdev_error(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(libc::EXDEV)
    }
    #[cfg(windows)]
    {
        // ERROR_NOT_SAME_DEVICE = 17
        err.raw_os_error() == Some(17)
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

pub(super) fn copy_verify_remove_file(src: &Path, dest: &Path) -> Result<(), String> {
    if is_cloud_placeholder(src) {
        return Err(format!(
            "refusing cross-device copy of offline cloud placeholder: {}",
            src.display()
        ));
    }
    let dest_parent = dest
        .parent()
        .ok_or_else(|| format!("invalid dest parent for {}", dest.display()))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dest = dest_parent.join(format!(".syndirstat-mv-{}-{seq}.tmp", std::process::id()));

    let src_hash = blake3_file(src).map_err(|e| {
        format!(
            "failed to read source {} during EXDEV fallback: {e}",
            src.display()
        )
    })?;

    let copy_res = (|| -> io::Result<()> {
        let (mut reader, _meta) = crate::platform::open_regular_nofollow(src, false)?;
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to_extended_win_path(&tmp_dest))?;
        let mut buf = vec![0u8; HASH_BUF_SIZE];
        let mut hasher = blake3::Hasher::new();
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
        }
        writer.sync_all()?;
        if hasher.finalize() != src_hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "checksum mismatch after cross-device copy",
            ));
        }
        drop(writer);
        fs::rename(to_extended_win_path(&tmp_dest), to_extended_win_path(dest))?;
        sync_dir_best_effort(dest_parent);
        Ok(())
    })();

    if let Err(e) = copy_res {
        let _ = fs::remove_file(to_extended_win_path(&tmp_dest));
        return Err(format!(
            "cross-device recycle copy failed ({} -> {}): {e}",
            src.display(),
            dest.display()
        ));
    }

    clear_readonly_if_windows(src);
    fs::remove_file(to_extended_win_path(src)).map_err(|e| {
        format!(
            "copied {} to {} but failed to remove original: {e}",
            src.display(),
            dest.display()
        )
    })?;
    Ok(())
}

pub(super) fn dir_snapshot_signature(
    files: &BTreeMap<PathBuf, fs::Metadata>,
) -> Vec<(PathBuf, u64, i64, u32)> {
    files
        .iter()
        .map(|(rel, meta)| {
            let (msec, mnsec) = super::meta_mtime(meta);
            (rel.clone(), meta.len(), msec, mnsec)
        })
        .collect()
}

pub(super) fn sync_dir_best_effort(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

pub(super) fn copy_verify_remove_dir(src: &Path, dest: &Path) -> Result<(), String> {
    copy_verify_remove_dir_with_hook(src, dest, || Ok(()))
}

pub(super) fn copy_verify_remove_dir_with_hook<F>(
    src: &Path,
    dest: &Path,
    post_copy_hook: F,
) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    let dest_parent = dest
        .parent()
        .ok_or_else(|| format!("invalid dest parent for {}", dest.display()))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dest = dest_parent.join(format!(
        ".syndirstat-mvdir-{}-{seq}.tmp",
        std::process::id()
    ));

    let copy_res = (|| -> Result<(), String> {
        fs::create_dir_all(to_extended_win_path(&tmp_dest))
            .map_err(|e| format!("failed creating temp dir {}: {e}", tmp_dest.display()))?;
        let initial_files = collect_dir_user_files(src)?;
        let initial_sig = dir_snapshot_signature(&initial_files);
        let mut buf = vec![0u8; HASH_BUF_SIZE];

        for (rel, init_meta) in &initial_files {
            let s_file = src.join(rel);
            let d_file = tmp_dest.join(rel);
            if is_cloud_placeholder(&s_file) {
                return Err(format!(
                    "refusing cross-device copy of offline cloud placeholder: {}",
                    s_file.display()
                ));
            }
            if let Some(p) = d_file.parent() {
                fs::create_dir_all(to_extended_win_path(p))
                    .map_err(|e| format!("failed creating dir {}: {e}", p.display()))?;
            }
            let (mut reader, src_meta) = crate::platform::open_regular_nofollow(&s_file, false)
                .map_err(|e| format!("failed opening {}: {e}", s_file.display()))?;
            let (init_sec, init_nsec) = super::meta_mtime(init_meta);
            let (cur_sec, cur_nsec) = super::meta_mtime(&src_meta);
            if src_meta.len() != init_meta.len() || cur_sec != init_sec || cur_nsec != init_nsec {
                return Err(format!(
                    "source file {} changed during cross-device copy; move aborted",
                    s_file.display()
                ));
            }

            let mut writer = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(to_extended_win_path(&d_file))
                .map_err(|e| format!("failed creating {}: {e}", d_file.display()))?;
            let mut hasher = blake3::Hasher::new();
            let mut copied = 0u64;
            loop {
                let n = reader
                    .read(&mut buf)
                    .map_err(|e| format!("failed reading {}: {e}", s_file.display()))?;
                if n == 0 {
                    break;
                }
                writer
                    .write_all(&buf[..n])
                    .map_err(|e| format!("failed writing {}: {e}", d_file.display()))?;
                hasher.update(&buf[..n]);
                copied = copied.saturating_add(n as u64);
            }
            if copied != src_meta.len() {
                return Err(format!(
                    "copied length mismatch for {} ({} != {})",
                    s_file.display(),
                    copied,
                    src_meta.len()
                ));
            }
            writer
                .sync_all()
                .map_err(|e| format!("failed syncing {}: {e}", d_file.display()))?;
            let dst_meta = writer
                .metadata()
                .map_err(|e| format!("failed stating {}: {e}", d_file.display()))?;
            if dst_meta.len() != src_meta.len() {
                return Err(format!(
                    "destination length mismatch for {} ({} != {})",
                    d_file.display(),
                    dst_meta.len(),
                    src_meta.len()
                ));
            }
            drop(writer);
            if let Some(p) = d_file.parent() {
                sync_dir_best_effort(p);
            }

            let src_hash = hasher.finalize();
            let dst_hash = blake3_file(&d_file)
                .map_err(|e| format!("failed verifying {}: {e}", d_file.display()))?;
            if src_hash != dst_hash {
                return Err(format!("checksum mismatch copying {}", s_file.display()));
            }
        }

        post_copy_hook()?;

        let final_files = collect_dir_user_files(src)?;
        if dir_snapshot_signature(&final_files) != initial_sig {
            return Err(format!(
                "source directory {} changed during cross-device copy; move aborted",
                src.display()
            ));
        }

        fs::rename(to_extended_win_path(&tmp_dest), to_extended_win_path(dest)).map_err(|e| {
            format!(
                "failed renaming {} -> {}: {e}",
                tmp_dest.display(),
                dest.display()
            )
        })?;
        sync_dir_best_effort(dest_parent);
        Ok(())
    })();

    if let Err(e) = copy_res {
        clear_readonly_recursive_if_windows(&tmp_dest);
        let _ = fs::remove_dir_all(to_extended_win_path(&tmp_dest));
        return Err(e);
    }

    clear_readonly_recursive_if_windows(src);
    fs::remove_dir_all(to_extended_win_path(src)).map_err(|e| {
        format!(
            "copied {} to {} but failed to remove original: {e}",
            src.display(),
            dest.display()
        )
    })?;
    Ok(())
}
