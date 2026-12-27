//! Portable OS filesystem adapters: exclusive directory locking, fsync, and atomic replacement.

use std::fs::{self, File, OpenOptions};
use std::path::{Component, Path, PathBuf};

use varta_types::{Result, VartaError};

/// Exclusive process lock on a VartaDB data directory (`.varta.lock`).
#[derive(Debug)]
pub struct DirectoryLock {
    file: File,
    path: PathBuf,
}

impl DirectoryLock {
    /// Acquires an exclusive non-blocking lock on `dir/.varta.lock`.
    /// Rejects symlinks and path traversal, and fails if another process holds the lock.
    pub fn acquire(dir: &Path) -> Result<Self> {
        validate_safe_path(dir)?;
        fs::create_dir_all(dir).map_err(|e| {
            VartaError::storage_error(format!(
                "failed to create data directory '{}': {e}",
                dir.display()
            ))
        })?;

        let meta = fs::symlink_metadata(dir).map_err(|e| {
            VartaError::storage_error(format!("failed to stat '{}': {e}", dir.display()))
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(VartaError::forbidden(format!(
                "data directory '{}' must be a real directory (not a symlink)",
                dir.display()
            )));
        }

        let lock_path = dir.join(".varta.lock");
        if let Ok(lock_meta) = fs::symlink_metadata(&lock_path) {
            if lock_meta.file_type().is_symlink() {
                return Err(VartaError::forbidden(format!(
                    "lock file '{}' must not be a symlink",
                    lock_path.display()
                )));
            }
        }

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to open lock file '{}': {e}",
                    lock_path.display()
                ))
            })?;

        file.try_lock().map_err(|e| {
            VartaError::storage_error(format!(
                "database directory '{}' is already locked by another process: {e}",
                dir.display()
            ))
        })?;

        Ok(Self {
            file,
            path: lock_path,
        })
    }

    /// Returns the path of the lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Validates that `path` contains no parent-directory traversal (`..`) components.
pub fn validate_safe_path(path: &Path) -> Result<()> {
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(VartaError::forbidden(format!(
                "path '{}' contains forbidden '..' traversal component",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Flushes and synchronizes a file's data and metadata to disk.
pub fn sync_file(file: &File) -> Result<()> {
    file.sync_all()
        .map_err(|e| VartaError::storage_error(format!("fsync failed: {e}")))
}

/// Synchronizes directory metadata on Unix, and validates directory existence on non-Unix
/// platforms (NTFS directory-handle `FlushFileBuffers` is unavailable under
/// `#![forbid(unsafe_code)]`; file-level `sync_all()` is still enforced).
pub fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let f = File::open(dir).map_err(|e| {
            VartaError::storage_error(format!(
                "failed to open directory '{}' for fsync: {e}",
                dir.display()
            ))
        })?;
        f.sync_all().map_err(|e| {
            VartaError::storage_error(format!("directory fsync '{}' failed: {e}", dir.display()))
        })?;
    }
    #[cfg(not(unix))]
    {
        if !dir.is_dir() {
            return Err(VartaError::storage_error(format!(
                "directory '{}' does not exist or is not a directory for sync_dir",
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Writes `bytes` to `tmp_path`, fsyncs it, atomically renames to `target_path`, and fsyncs parent dir.
pub fn atomic_write_and_replace(tmp_path: &Path, target_path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;

    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(tmp_path)
        .map_err(|e| {
            VartaError::storage_error(format!(
                "failed to create temp file '{}': {e}",
                tmp_path.display()
            ))
        })?;

    f.write_all(bytes).map_err(|e| {
        VartaError::storage_error(format!(
            "failed to write temp file '{}': {e}",
            tmp_path.display()
        ))
    })?;
    sync_file(&f)?;
    drop(f);

    fs::rename(tmp_path, target_path).map_err(|e| {
        VartaError::storage_error(format!(
            "atomic rename '{}' -> '{}' failed: {e}",
            tmp_path.display(),
            target_path.display()
        ))
    })?;

    if let Some(parent) = target_path.parent() {
        let sync_parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        sync_dir(sync_parent)?;
    }
    Ok(())
}
