//! Cache paths only, never log bytes. Each App has a single immutable SSH identity.
//! Job name filters affect collection, not the identity of an observed job.
use crate::{
    slurm::{Details, Job},
    storage,
    visits::Scope,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path};

const DAY: i64 = 86400;
const FILE: &str = "job_paths";

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    host: String,
    cluster: String,
    user: String,
    id: String,
    submitted: i64,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Paths {
    pub workdir: String,
    pub stdout: String,
    pub stderr: String,
    // Controller lookups take precedence over queue templates, independently per stream.
    confirmed_out: bool,
    confirmed_err: bool,
    seen: i64,
    ended: i64,
}

fn valid(path: &str) -> bool {
    path.starts_with('/') && !path.contains('\u{fffd}') && !path.chars().any(char::is_control)
}

impl Paths {
    pub fn stream(&self, stderr: bool) -> Option<&str> {
        let path = if stderr { &self.stderr } else { &self.stdout };
        valid(path).then_some(path)
    }

    fn expired(&self, now: i64) -> bool {
        let last = if self.ended > 0 {
            self.ended
        } else {
            self.seen
        };
        last <= now - DAY
    }

    // Report material changes, checkpointing last-seen times at most hourly
    // when nothing else changed.
    fn merge(&mut self, other: &Self) -> bool {
        let mut changed = other.ended > self.ended || other.seen / 3600 > self.seen / 3600;
        let newer = other.seen >= self.seen;
        for (path, confirmed, incoming, trusted) in [
            (
                &mut self.stdout,
                &mut self.confirmed_out,
                &other.stdout,
                other.confirmed_out,
            ),
            (
                &mut self.stderr,
                &mut self.confirmed_err,
                &other.stderr,
                other.confirmed_err,
            ),
        ] {
            if (path != incoming || trusted != *confirmed)
                && valid(incoming)
                && (path.is_empty() || (trusted && !*confirmed) || (newer && trusted == *confirmed))
            {
                changed = true;
                path.clone_from(incoming);
                *confirmed = trusted;
            }
        }
        if self.workdir != other.workdir
            && valid(&other.workdir)
            && (newer || self.workdir.is_empty())
        {
            changed = true;
            self.workdir.clone_from(&other.workdir);
        }
        self.seen = self.seen.max(other.seen);
        self.ended = self.ended.max(other.ended);
        changed
    }
}

#[derive(Serialize, Deserialize)]
struct State {
    jobs: Vec<Record>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    #[serde(flatten)]
    key: Key,
    #[serde(flatten)]
    paths: Paths,
}

#[derive(Default)]
pub struct Cache {
    // Indexed separately from the shared file so reads never cross host/user boundaries.
    jobs: BTreeMap<(String, i64), Paths>,
    loaded: bool,
    dirty: bool,
    pub unavailable: bool,
    now: i64,
}

impl Cache {
    pub fn get(&self, job: &Job) -> Option<&Paths> {
        self.jobs
            .get(&(job.id.clone(), job.submitted))
            .filter(|p| !p.expired(self.now))
    }

    pub fn observe(&mut self, job: &Job, data: &Details, confirmed: bool, at: i64) {
        self.update(
            job,
            Paths {
                stdout: data.stdout.clone(),
                stderr: data.stderr.clone(),
                workdir: data.workdir.clone(),
                confirmed_out: confirmed,
                confirmed_err: confirmed,
                ..Default::default()
            },
            at,
        );
    }

    /// A successful read confirms only the stream that supplied the path.
    pub fn confirm(&mut self, job: &Job, stderr: bool, path: &str, at: i64) {
        let mut paths = Paths::default();
        if stderr {
            paths.stderr = path.into();
            paths.confirmed_err = true;
        } else {
            paths.stdout = path.into();
            paths.confirmed_out = true;
        }
        self.update(job, paths, at);
    }

    fn update(&mut self, job: &Job, mut paths: Paths, at: i64) {
        if !valid(&paths.stdout) && !valid(&paths.stderr) && !valid(&paths.workdir) {
            return;
        }
        paths.seen = at;
        paths.ended = job.ended;
        let changed = self
            .jobs
            .entry((job.id.clone(), job.submitted))
            .or_default()
            .merge(&paths);
        self.dirty |= job.submitted > 0 && changed;
    }

    pub fn snapshot(&mut self, live: &[Job], recent: &[Job], queue_at: i64, history_at: i64) {
        self.now = queue_at.max(history_at);
        for job in live {
            self.observe(job, &job.details, false, queue_at);
        }
        for job in recent {
            if job.ended > 0
                && let Some(p) = self.jobs.get_mut(&(job.id.clone(), job.submitted))
                && p.ended != job.ended
            {
                p.ended = job.ended;
                self.dirty = true;
            }
        }
        self.jobs.retain(|_, p| {
            let expired = p.expired(self.now);
            self.dirty |= expired;
            !expired
        });
    }

    pub fn sync(&mut self, dir: Option<&Path>, scope: &Scope, recent: &[Job]) {
        if self.now == 0
            || scope.host.is_empty()
            || scope.cluster.is_empty()
            || scope.user.is_empty()
            || (self.loaded && !self.dirty)
        {
            return;
        }
        self.unavailable = dir.is_none_or(|dir| self.merge_file(dir, scope, recent).is_err());
    }

    fn merge_file(&mut self, dir: &Path, scope: &Scope, recent: &[Job]) -> io::Result<()> {
        let _lock = storage::lock(dir, FILE)?;
        let mut changed = false;
        let mut disk = match fs::read_to_string(dir.join("job_paths.toml")) {
            Ok(text) => {
                let state: State = toml::from_str(&text).map_err(io::Error::other)?;
                state.jobs.into_iter().map(|r| (r.key, r.paths)).collect()
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        let key_for = |id: &str, submitted| Key {
            host: scope.host.clone(),
            cluster: scope.cluster.clone(),
            user: scope.user.clone(),
            id: id.to_owned(),
            submitted,
        };
        // A run can finish while the dashboard is closed. Reconcile the first
        // history snapshot before discarding old last-seen timestamps.
        if !self.loaded {
            for job in recent {
                if let Some(p) = disk.get_mut(&key_for(&job.id, job.submitted))
                    && job.ended > p.ended
                {
                    p.ended = job.ended;
                    changed = true;
                }
            }
        }
        for ((id, submitted), paths) in &self.jobs {
            // No timestamp means the job can only be identified within this session.
            if *submitted <= 0 {
                continue;
            }
            let key = key_for(id, *submitted);
            changed |= disk.entry(key).or_default().merge(paths);
        }
        let before_pruning = disk.len();
        disk.retain(|_, p| !p.expired(self.now));
        for (key, paths) in &disk {
            if key.host == scope.host
                && key.cluster == scope.cluster
                && key.user == scope.user
                && key.submitted > 0
            {
                self.jobs
                    .insert((key.id.clone(), key.submitted), paths.clone());
            }
        }
        if changed || disk.len() != before_pruning {
            let state = State {
                jobs: disk
                    .into_iter()
                    .map(|(key, paths)| Record { key, paths })
                    .collect(),
            };
            storage::write_atomic(
                dir,
                FILE,
                &toml::to_string(&state).map_err(io::Error::other)?,
            )?;
        }
        self.loaded = true;
        self.dirty = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, os::unix::fs::PermissionsExt, path::PathBuf};

    fn fixture() -> (PathBuf, Scope, Job) {
        let dir = env::temp_dir().join(format!(
            "lens-paths-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        let scope = Scope {
            host: "login".into(),
            cluster: "lab".into(),
            user: "me".into(),
            ..Default::default()
        };
        let job = Job {
            id: "42_7".into(),
            submitted: 100,
            details: Details {
                stdout: "/logs/main".into(),
                stderr: "/logs/error".into(),
                workdir: "/user/project".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        (dir, scope, job)
    }

    #[test]
    fn writes_one_table_per_job() {
        let (dir, scope, job) = fixture();
        let mut other = job.clone();
        other.id = "42_8".into();
        other.details.stdout = "/logs/42_8".into();
        let mut cache = Cache::default();
        cache.snapshot(&[job, other], &[], 300, 300);
        cache.sync(Some(&dir), &scope, &[]);
        let text = fs::read_to_string(dir.join("job_paths.toml")).unwrap();
        assert_eq!(text.lines().filter(|line| *line == "[[jobs]]").count(), 2);
        assert!(text.lines().any(|line| line == r#"stdout = "/logs/42_8""#));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restart_requires_the_same_submission_and_scope() {
        let (dir, scope, mut job) = fixture();
        let mut first = Cache::default();
        first.snapshot(std::slice::from_ref(&job), &[], 200, 200);
        first.sync(Some(&dir), &scope, &[]);
        assert!(!first.unavailable);
        let file = dir.join("job_paths.toml");
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        first.snapshot(std::slice::from_ref(&job), &[], 215, 200);
        assert!(!first.dirty);
        for other in [
            Scope {
                host: "other".into(),
                ..scope.clone()
            },
            Scope {
                cluster: "other".into(),
                ..scope.clone()
            },
            Scope {
                user: "other".into(),
                ..scope.clone()
            },
        ] {
            let mut cache = Cache::default();
            cache.snapshot(&[], &[], 300, 300);
            cache.sync(Some(&dir), &other, &[]);
            assert!(!cache.unavailable);
            assert!(cache.get(&job).is_none());
        }
        let mut second = Cache::default();
        job.ended = DAY + 240;
        second.snapshot(&[], std::slice::from_ref(&job), DAY + 300, DAY + 300);
        second.sync(Some(&dir), &scope, std::slice::from_ref(&job));
        assert!(!second.unavailable);
        assert_eq!(second.get(&job).unwrap().stream(true), Some("/logs/error"));
        job.submitted += 1;
        assert!(second.get(&job).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn long_jobs_expire_one_day_after_end_or_last_observation() {
        let (dir, scope, mut job) = fixture();
        let mut cache = Cache::default();
        cache.snapshot(std::slice::from_ref(&job), &[], 200, 200);
        cache.snapshot(std::slice::from_ref(&job), &[], DAY * 3, DAY * 3);
        assert!(cache.get(&job).is_some());
        let mut missing = job.clone();
        missing.id = "99".into();
        cache.observe(&missing, &missing.details, false, DAY * 3);
        job.ended = DAY * 3 + 60;
        cache.snapshot(&[], std::slice::from_ref(&job), DAY * 4, DAY * 4);
        assert!(cache.get(&missing).is_none());
        assert!(cache.get(&job).is_some());
        cache.sync(Some(&dir), &scope, &[]);
        cache.snapshot(&[], &[], DAY * 4 + 60, DAY * 4);
        cache.sync(Some(&dir), &scope, &[]);
        assert!(cache.get(&job).is_none());
        assert!(
            !fs::read_to_string(dir.join("job_paths.toml"))
                .unwrap()
                .contains("/logs/")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_writers_merge_streams_and_leave_invalid_files_intact() {
        let (dir, scope, job) = fixture();
        let mut a = Cache::default();
        let mut b = Cache::default();
        for cache in [&mut a, &mut b] {
            cache.snapshot(std::slice::from_ref(&job), &[], 200, 200);
        }
        let lock = storage::lock(&dir, FILE).unwrap();
        a.sync(Some(&dir), &scope, &[]);
        assert!(a.unavailable && a.get(&job).is_some());
        drop(lock);
        a.confirm(&job, false, "/actual", 201);
        a.sync(Some(&dir), &scope, &[]);
        b.confirm(&job, true, "/actual.err", 202);
        b.sync(Some(&dir), &scope, &[]);
        b.snapshot(std::slice::from_ref(&job), &[], 250, 250);
        let saved = b.get(&job).unwrap();
        assert_eq!(saved.stdout, "/actual");
        assert_eq!(saved.stderr, "/actual.err");
        let file = dir.join("job_paths.toml");
        fs::write(&file, "bad file").unwrap();
        b.snapshot(&[job], &[], 3800, 3800);
        b.sync(Some(&dir), &scope, &[]);
        assert!(b.unavailable);
        assert_eq!(fs::read_to_string(file).unwrap(), "bad file");
        fs::remove_dir_all(dir).unwrap();
    }
}
