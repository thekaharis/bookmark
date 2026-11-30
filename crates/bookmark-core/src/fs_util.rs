//! Safe file-writing helpers: atomic temp-file replacement, symlink
//! preservation, same-file detection, and external-modification checks.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Convert a path to UTF-8 for MuPDF's string-based C APIs.
pub(crate) fn path_to_str(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("path is not valid UTF-8: {}", path.display()))
}

/// Snapshot of a file's identity on disk at open or save time, used to detect
/// external modifications or replacements before an in-place incremental save.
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
    if let (Ok(meta_a), Ok(meta_b)) = (fs::metadata(a), fs::metadata(b)) {
        use std::os::unix::fs::MetadataExt;
        return meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino();
    }
    if let (Ok(canon_a), Ok(canon_b)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return canon_a == canon_b;
    }

    // Fallback when one or both files do not exist yet: canonicalize their parent
    // directories and compare the final file names.
    match (normalize_parent_and_name(a), normalize_parent_and_name(b)) {
        (Some((parent_a, name_a)), Some((parent_b, name_b))) => {
            if cfg!(windows) {
                parent_a == parent_b && name_a.to_string_lossy().eq_ignore_ascii_case(&name_b.to_string_lossy())
            } else {
                parent_a == parent_b && name_a == name_b
            }
        }
        _ => a == b,
    }
}

fn normalize_parent_and_name(path: &Path) -> Option<(PathBuf, OsString)> {
    let file_name = path.file_name()?.to_os_string();
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let canonical_parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    Some((canonical_parent, file_name))
}

/// If `path` is a symlink whose target exists, return the resolved target so
/// atomic rename updates the target rather than replacing the symlink itself.
pub(crate) fn resolve_target(path: &Path) -> PathBuf {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
        && let Ok(target) = fs::canonicalize(path)
    {
        return target;
    }
    path.to_path_buf()
}

/// A unique temporary file created beside a destination path.
/// Automatically deletes itself on drop unless [`TempFile::persist`] succeeds.
pub(crate) struct TempFile {
    path: PathBuf,
    delete_on_drop: bool,
}

impl TempFile {
    pub(crate) fn create_next_to(target: &Path) -> Result<Self> {
        let dir = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = dir.join(format!(".bookmark-tmp-{pid}-{seq}.pdf"));
            match OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(_) => return Ok(Self { path: candidate, delete_on_drop: true }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err).with_context(|| format!("creating temporary file in {}", dir.display())),
            }
        }
        bail!("could not create a temporary file in {}", dir.display())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Atomically replace `target` with this temporary file, preserving existing
    /// permissions and flushing data to disk before renaming.
    pub(crate) fn persist(mut self, target: &Path) -> Result<()> {
        if let Ok(meta) = fs::metadata(target) {
            let _ = fs::set_permissions(&self.path, meta.permissions());
        }
        if let Ok(file) = fs::File::open(&self.path) {
            let _ = file.sync_all();
        }
        fs::rename(&self.path, target).with_context(|| format!("replacing {}", target.display()))?;
        self.delete_on_drop = false;
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.delete_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Write to `dst` via a unique temporary file in the same directory and rename
/// it into place. Removes the temp file on any error.
pub(crate) fn atomic_write(dst: &Path, write_fn: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let target = resolve_target(dst);
    let temp_file = TempFile::create_next_to(&target)?;
    write_fn(temp_file.path())?;
    temp_file.persist(&target)
}
