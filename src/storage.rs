//! Shared state directory, nonblocking file locks and private atomic writes.

use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// Resolve the XDG state directory, falling back to the user's local state folder when the
/// override is absent or relative.
pub fn directory() -> Option<PathBuf> {
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|p| p.join(".local/state")))
        .map(|p| p.join("slurmlens"))
}

/// Keep a stable lock across read, merge and rename without blocking the UI.
pub struct Lock(fs::File);

impl Drop for Lock {
    fn drop(&mut self) {
        // A concurrently spawned child can still hold the descriptor until exec.
        let _ = self.0.unlock();
    }
}

pub fn lock(dir: &Path, name: &str) -> io::Result<Lock> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(format!("{name}.lock")))?;
    lock.try_lock()?;
    Ok(Lock(lock))
}

pub fn write_atomic(dir: &Path, name: &str, text: &str) -> io::Result<()> {
    let tmp = dir.join(format!(
        ".{name}-{}-{}.tmp",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&tmp, dir.join(format!("{name}.toml"))));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[test]
fn separate_files_lock_independently_and_release_on_drop() {
    let dir = env::temp_dir().join(format!("lens-lock-{}", std::process::id()));
    let held = lock(&dir, "visits").unwrap();
    assert_eq!(
        lock(&dir, "visits").err().unwrap().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(lock(&dir, "paths").unwrap());
    drop(held);
    drop(lock(&dir, "visits").unwrap());
    fs::remove_dir_all(dir).unwrap();
}
