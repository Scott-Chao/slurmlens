//! Persist minimal visit snapshots separately for each host, cluster, user and job prefix.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// Identity of a comparison history. Different users, clusters and job prefixes must never
/// share a baseline.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Scope {
    pub host: String,
    pub cluster: String,
    pub user: String,
    pub job_prefix: String,
}

/// Last known state of a live job, sufficient to recognize a new start or an accounting delay.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Active {
    pub submit: i64,
    pub start: i64,
    pub state: String,
    /// Previous observation time in Unix seconds, preserved across refreshes so missing jobs
    /// eventually expire.
    pub missing_since: Option<i64>,
}

/// Minimal checkpoint for one scope. Log contents, paths and job names stay out of the state
/// file.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Visit {
    pub scope: Scope,
    /// Unix seconds through which both queue and accounting snapshots were observed.
    pub last_visit: i64,
    pub active: BTreeMap<String, Active>,
    // Only the identity and finish time are needed to recognize late accounting.
    pub ended: BTreeMap<String, i64>,
}

/// Versioned on-disk container shared by all configured scopes.
#[derive(Serialize, Deserialize)]
struct State {
    version: u32,
    visits: Vec<Visit>,
}

/// Resolve the XDG state directory, falling back to the user's local state folder when the
/// override is absent or relative.
pub fn directory() -> Option<PathBuf> {
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|p| p.join(".local/state")))
        .map(|p| p.join("slurmlens"))
}

/// Atomically replace this scope's checkpoint and return the preceding visit, if any. Reject
/// stale writes, lock contention and unreadable state so the caller can fall back to
/// session-only tracking.
// Hold a separate, stable lock across read, merge and rename. Never wait on the UI thread.
pub fn record(dir: &Path, visit: Visit) -> io::Result<Option<Visit>> {
    let _lock = lock(dir, "visits")?;
    let path = dir.join("visits.toml");
    let mut state = match fs::read_to_string(&path) {
        Ok(text) => {
            toml::from_str::<State>(&text).map_err(|_| io::Error::other("Invalid visits.toml"))?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => State {
            version: 1,
            visits: vec![],
        },
        Err(e) => return Err(e),
    };
    if state.version != 1 {
        return Err(io::Error::other("Unsupported visits.toml version"));
    }
    let old = state
        .visits
        .iter()
        .position(|v| v.scope == visit.scope)
        .map(|i| state.visits.swap_remove(i));
    if old
        .as_ref()
        .is_some_and(|v| v.last_visit > visit.last_visit)
    {
        return Err(io::Error::other("Newer visit already recorded"));
    }
    let mut visit = visit;
    if let Some(last) = &old {
        visit.carry_missing(last);
    }
    state.visits.push(visit);
    let text = toml::to_string(&state).map_err(io::Error::other)?;
    write_atomic(dir, "visits", &text)?;
    Ok(old)
}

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

impl Visit {
    /// Retain unresolved IDs for up to one day. A live row or final accounting record takes
    /// precedence over a carried entry.
    pub fn carry_missing(&mut self, prior: &Visit) {
        for (id, old) in &prior.active {
            let since = old.missing_since.unwrap_or(prior.last_visit);
            if since >= self.last_visit - 86400
                && !self.ended.contains_key(id)
                && !self.active.contains_key(id)
            {
                let mut missing = old.clone();
                missing.missing_since = Some(since);
                self.active.insert(id.clone(), missing);
            }
        }
    }
}

#[test]
fn visits_are_isolated_private_and_atomic() {
    use std::os::unix::fs::PermissionsExt;
    let dir = env::temp_dir().join(format!(
        "slurmlens-test-{}-{}",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let mut visit = Visit {
        last_visit: 42,
        ..Visit::default()
    };
    visit.active.insert("1_3".into(), Active::default());
    assert!(record(&dir, visit.clone()).unwrap().is_none());
    visit.scope.job_prefix = "other".into();
    assert!(record(&dir, visit.clone()).unwrap().is_none());
    visit.scope.job_prefix.clear();
    visit.last_visit = 50;
    assert_eq!(record(&dir, visit.clone()).unwrap().unwrap().last_visit, 42);
    let path = dir.join("visits.toml");
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::write(&path, "bad file").unwrap();
    assert!(record(&dir, visit).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "bad file");
    fs::remove_dir_all(dir).unwrap();
}
