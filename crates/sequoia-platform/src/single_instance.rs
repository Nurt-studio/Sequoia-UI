use std::fs::{File, OpenOptions};
use std::path::PathBuf;

/// Single-instance guard backed by an OS file lock (`File::try_lock`,
/// stable since Rust 1.89 — also the workspace MSRV floor).
///
/// The previous implementation used `create_new` + delete-on-drop, which
/// left a stale lock file behind after a crash and blocked every later
/// launch. An OS lock is released by the kernel when the holding process
/// exits (or the handle closes), so a leftover file is harmless: the next
/// acquirer simply locks it again.
pub struct SingleInstance {
    path: PathBuf,
    // Held for the guard's lifetime; dropping it releases the OS lock.
    // Declared before `path` so it drops first on teardown paths that do
    // not run `Drop::drop` (the explicit `Drop` below also removes the
    // file while the lock is held, then this field closes).
    _file: File,
}

impl SingleInstance {
    fn lock_path(app_id: &str) -> PathBuf {
        let safe: String = app_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        std::env::temp_dir().join(format!("sequoia-single-{safe}.lock"))
    }

    pub fn acquire(app_id: &str) -> Result<Self, ()> {
        let path = Self::lock_path(app_id);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|_| ())?;
        file.try_lock().map_err(|_| ())?;
        Ok(Self { path, _file: file })
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn lock_path_for(app_id: &str) -> PathBuf {
        Self::lock_path(app_id)
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_fails_until_drop() {
        let id = format!("test-{}", std::process::id());
        let g = SingleInstance::acquire(&id).expect("pierwsza");
        assert!(SingleInstance::acquire(&id).is_err(), "druga odpada");
        drop(g);
        assert!(
            SingleInstance::acquire(&id).is_ok(),
            "po drop blokada wolna"
        );
    }

    #[test]
    fn leftover_lock_file_from_a_crashed_process_does_not_block() {
        let id = format!("test-stale-{}", std::process::id());
        let path = SingleInstance::lock_path_for(&id);
        // Simulate a crashed predecessor: the file exists but nobody holds
        // the lock (the old create_new implementation failed forever here).
        std::fs::write(&path, []).expect("create leftover lock file");
        let guard = SingleInstance::acquire(&id)
            .expect("stale unlocked lock file must not block acquisition");
        drop(guard);
    }

    #[test]
    fn lock_path_is_sanitized() {
        let p = SingleInstance::lock_path_for("a/b:c d");
        let name = p.file_name().unwrap().to_string_lossy();
        assert!(!name.contains('/') && !name.contains(':') && !name.contains(' '));
    }
}
