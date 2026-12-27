//! A locked file that is really free once its owner lets go of it.
use std::{fs::File, ops::Deref};

/// A file that is locked for as long as this lives. Dropping it unlocks the file before closing it.
///
/// Closing alone is not enough: a program that another thread is just starting holds a copy of every open file
/// until it runs, and the lock stays as long as any copy is open. The next caller would be told that work which
/// has already ended is still going on.
pub struct FileLock(File);

impl FileLock {
    /// This does not lock: `file` is locked already, or the caller locks it next (as on Windows, where
    /// `remote_access::file_lock` leaves that to its callers).
    pub fn new(file: File) -> Self { Self(file) }
}

impl Deref for FileLock {
    type Target = File;
    fn deref(&self) -> &File { &self.0 }
}

impl Drop for FileLock {
    fn drop(&mut self) { let _ = self.0.unlock(); }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_lock_is_free_while_a_copy_of_the_file_is_open() {
        let path = std::env::temp_dir().join(format!("basewright-file-lock-{}", std::process::id()));
        let open = || File::options().read(true).write(true).create(true).truncate(false).open(&path).unwrap();
        let file = open();
        file.lock().unwrap();
        let lock = FileLock::new(file);
        // What a program started at this moment gets.
        let copy = lock.try_clone().unwrap();
        assert!(open().try_lock().is_err());
        drop(lock);
        open().try_lock().unwrap();
        drop(copy);
        std::fs::remove_file(path).unwrap();
    }
}
