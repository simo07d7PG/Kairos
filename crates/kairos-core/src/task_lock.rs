//! Exclusive lock on a task directory, so one task never runs twice at once.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::Path,
};

const LOCK_FILE: &str = "run.lock";

/// Held while a task runs. The OS releases it if the process dies.
#[derive(Debug)]
pub struct TaskLock {
    _file: File,
}

impl TaskLock {
    /// Locks `dir` (created if missing). `Ok(None)` means another run holds it.
    pub fn try_acquire(dir: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Whether a run currently holds the lock on `dir`. A directory without
    /// a lock file is not held.
    pub fn is_held(dir: &Path) -> bool {
        let Ok(file) = OpenOptions::new().write(true).open(dir.join(LOCK_FILE)) else {
            return false;
        };
        matches!(file.try_lock(), Err(TryLockError::WouldBlock))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_fails_until_the_first_is_dropped() {
        let root = tempfile::tempdir().expect("temp dir");
        let dir = root.path().join("task");
        let first = TaskLock::try_acquire(&dir).expect("io").expect("free");
        assert!(TaskLock::is_held(&dir));
        assert!(TaskLock::try_acquire(&dir).expect("io").is_none());
        drop(first);
        assert!(!TaskLock::is_held(&dir));
        assert!(TaskLock::try_acquire(&dir).expect("io").is_some());
    }

    #[test]
    fn directory_without_lock_file_is_free() {
        let root = tempfile::tempdir().expect("temp dir");
        assert!(!TaskLock::is_held(root.path()));
    }
}
