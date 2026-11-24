//! Safe file-writing helpers: atomic temp-file replacement, symlink
//! preservation, same-file detection, and external-modification checks.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Identity of a file on disk at open/save time, used to notice external
/// modifications or replacements before an in-place incremental save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
        })
    }
}

/// Whether `a` and `b` refer to the same file on disk (handling symlinks,
/// hard links, relative paths, and case-insensitive filesystems).
pub fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
        use std::os::unix::fs::MetadataExt;
        return ma.dev() == mb.dev() && ma.ino() == mb.ino();
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    let norm = |p: &Path| -> Option<(PathBuf, std::ffi::OsString)> {
        let name = p.file_name()?.to_os_string();
        let parent = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        Some((parent, name))
    };
    match (norm(a), norm(b)) {
        (Some((pa, na)), Some((pb, nb))) => {
            if cfg!(windows) {
                pa == pb && na.to_string_lossy().eq_ignore_ascii_case(&nb.to_string_lossy())
            } else {
                pa == pb && na == nb
            }
        }
        _ => a == b,
    }
}

/// If `path` is a symlink whose target exists, return the resolved target so
/// atomic rename updates the target rather than replacing the symlink itself.
pub(crate) fn resolve_target(path: &Path) -> PathBuf {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
        && let Ok(target) = fs::canonicalize(path)
    {
        return target;
    }
    path.to_path_buf()
}

/// A unique temporary file next to a destination that deletes itself on drop
/// unless persisted.
pub(crate) struct TempFile {
    path: PathBuf,
    armed: bool,
}

impl TempFile {
    pub(crate) fn create_next_to(target: &Path) -> Result<Self> {
        let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let pid = std::process::id();
        for _ in 0..64 {
            let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = dir.join(format!(".bookmark-tmp-{pid}-{n}.pdf"));
            match OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(_) => return Ok(Self { path: candidate, armed: true }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).with_context(|| format!("creating temporary file in {}", dir.display())),
            }
        }
        bail!("could not create a temporary file in {}", dir.display())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Atomically replace `target` with this temporary file, keeping `target`'s
    /// permissions when it already exists and syncing data before rename.
    pub(crate) fn persist(mut self, target: &Path) -> Result<()> {
        if let Ok(meta) = fs::metadata(target) {
            let _ = fs::set_permissions(&self.path, meta.permissions());
        }
        if let Ok(f) = fs::File::open(&self.path) {
            let _ = f.sync_all();
        }
        fs::rename(&self.path, target).with_context(|| format!("replacing {}", target.display()))?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Write to `dst` via a unique temporary file in the same directory and rename
/// it into place. Removes the temp file on any error.
pub(crate) fn atomic_write(dst: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let target = resolve_target(dst);
    let tmp = TempFile::create_next_to(&target)?;
    write(tmp.path())?;
    tmp.persist(&target)
}
