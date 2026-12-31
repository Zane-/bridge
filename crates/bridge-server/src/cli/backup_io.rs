//! Safe, owner-only filesystem helpers for `bridge backup` and `bridge restore`.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

const COPY_BUF_BYTES: usize = 64 * 1024;

/// Removes a staging directory on drop unless explicitly disarmed after commit.
pub(super) struct StagingGuard {
    path: PathBuf,
    active: bool,
}

impl StagingGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    pub(super) fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Validates that `path` names a concrete new directory (not `/`, `.`, or `..`) and returns
/// `(parent_dir, leaf_name)`.
pub(super) fn validate_target_dir_path(path: &Path) -> Result<(PathBuf, &OsStr)> {
    let Some(name) = path.file_name() else {
        bail!("backup path '{}' must name a directory", path.display());
    };
    if matches!(
        path.components().next_back(),
        Some(Component::CurDir | Component::ParentDir | Component::RootDir)
    ) {
        bail!(
            "backup path '{}' must name a concrete new directory",
            path.display()
        );
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Ok((parent, name))
}

/// Returns the parent directory of `db_path`, defaulting bare filenames to `"."`.
pub(super) fn db_parent_dir(db_path: &Path) -> PathBuf {
    match db_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Generates a unique hidden sibling directory path under `parent`.
pub(super) fn unique_sibling_dir(parent: &Path, prefix: &str) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    parent.join(format!(".{prefix}-{}-{nanos}-{seq}", std::process::id()))
}

/// Creates a new directory with owner-only (`0700`) permissions on Unix.
pub(super) fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .with_context(|| format!("create private directory '{}'", path.display()))
}

/// Creates and fsyncs a new file with owner-only (`0600`) permissions on Unix.
pub(super) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .with_context(|| format!("create '{}'", path.display()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("write '{}'", path.display()))
}

/// Streams a regular (non-symlink) file and returns `(size_bytes, lowercase_sha256_hex)`.
pub(super) fn hash_regular_file(path: &Path) -> Result<(u64, String)> {
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("inspect '{}'", path.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "'{}' must be a regular file (not a symlink or directory)",
            path.display()
        );
    }
    let mut file = File::open(path).with_context(|| format!("open '{}'", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; COPY_BUF_BYTES];
    let mut total = 0_u64;
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("read '{}'", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// Stream-copies a regular (non-symlink) file into a new owner-only (`0600`) file,
/// fsyncs it, and returns `(size_bytes, lowercase_sha256_hex)`.
pub(super) fn copy_and_hash(src: &Path, dst: &Path) -> Result<(u64, String)> {
    let meta =
        fs::symlink_metadata(src).with_context(|| format!("inspect source '{}'", src.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "source '{}' must be a regular file (not a symlink or directory)",
            src.display()
        );
    }
    let mut reader = File::open(src).with_context(|| format!("open source '{}'", src.display()))?;
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut writer = opts
        .open(dst)
        .with_context(|| format!("create destination '{}'", dst.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; COPY_BUF_BYTES];
    let mut total = 0_u64;
    loop {
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("read source '{}'", src.display()))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .with_context(|| format!("write destination '{}'", dst.display()))?;
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    writer
        .sync_all()
        .with_context(|| format!("sync destination '{}'", dst.display()))?;
    Ok((total, hex::encode(hasher.finalize())))
}

/// Best-effort directory fsync so renames and newly created files are durable on Unix.
pub(super) fn sync_dir(path: &Path) {
    #[cfg(unix)]
    {
        if let Ok(dir) = File::open(path) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}
