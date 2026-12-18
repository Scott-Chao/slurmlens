//! Nonblocking refresh scheduling. Each query owns its timer and retry policy.
use super::{App, Tab};
use crate::{
    activity::HistoryHeader,
    config::Config,
    gpu, resources,
    slurm::{self, Connection, Query},
    visits,
};
use std::{collections::HashSet, io, path::Path, time::Duration};

impl App {
    /// Request immediate updates for applicable sources. On startup the first queue result
    /// triggers history loading.
    pub(super) fn refresh(&mut self) {
        self.queue.request(Duration::ZERO);
        if let Some(view) = &mut self.details {
            view.refresh.request(Duration::ZERO);
        }
        if self.queue.has_result() {
            self.history.request(Duration::ZERO);
        }
        if self.selected().is_some_and(|job| !job.is_pending()) {
            self.log.request(Duration::ZERO);
        }
    }

    /// Only include timers that tick will poll. A hidden, overdue preview
    /// would otherwise make the terminal loop wake up continuously.
    pub(crate) fn next_wait(&self) -> Option<Duration> {
        let (log, details) = if self.tab == Tab::Jobs {
            (
                self.log.wait(),
                self.details.as_ref().and_then(|view| view.refresh.wait()),
            )
        } else {
            (None, None)
        };
        [
            self.queue.wait(),
            self.history.wait(),
            self.resources.lookup.wait(),
            self.resources.nodes.refresh.wait(),
            log,
            details,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Advance each active source once and report whether any completed query requires a
    /// redraw.
    pub(crate) fn tick(&mut self, connection: &Connection, config: &Config) -> bool {
        // Poll every source even when the first one already requested a redraw.
        let jobs = self.poll_jobs(connection, config);
        let resources = self.poll_resources(connection, config);
        let preview = self.tab == Tab::Jobs && self.poll_preview(connection, config);
        if jobs || preview {
            self.paths.sync(
                visits::directory().as_deref(),
                &self.activity.scope,
                &self.recent,
            );
        }
        jobs || resources || preview
    }

    fn poll_jobs(&mut self, connection: &Connection, config: &Config) -> bool {
        self.poll_job_sources(
            config,
            visits::directory().as_deref(),
            |skip_paths| {
                if skip_paths {
                    connection.start(&format!("skip_paths=1\n{}", slurm::QUEUE))
                } else {
                    connection.start(slurm::QUEUE)
                }
            },
            |with_identity| {
                if with_identity {
                    connection.start(&format!("{}{}", slurm::IDENTITY, slurm::HISTORY))
                } else {
                    connection.start(slurm::HISTORY)
                }
            },
        )
    }

    /// Validate each source before advancing its success clock or replacing its snapshot.
    /// Only a complete pair can establish or reset the saved comparison.
    fn poll_job_sources(
        &mut self,
        config: &Config,
        state_dir: Option<&Path>,
        start_queue: impl FnOnce(bool) -> io::Result<Query>,
        start_history: impl FnOnce(bool) -> io::Result<Query>,
    ) -> bool {
        let mut changed = false;
        let mut failed = false;
        let mut jobs_changed = false;
        let mut partial_jobs = Vec::new();
        let skip_paths = self.skip_queue_paths;
        if let Some(result) = self.queue.poll_with(
            config.refresh_interval,
            || start_queue(skip_paths),
            |output| {
                let (at, body) = output
                    .split_once('\n')
                    .map(|(at, body)| (slurm::epoch(at), body))
                    .filter(|(at, _)| *at > 0)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "Invalid queue timestamp")
                    })?;
                let mut snapshot = slurm::queue_rows(body, &config.job_prefix);
                for job in &mut snapshot.jobs {
                    job.queue_at = at;
                }
                if snapshot.malformed != 0 {
                    partial_jobs = snapshot.jobs;
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Incomplete queue · {} malformed rows", snapshot.malformed),
                    ));
                }
                Ok((at, snapshot))
            },
        ) {
            match result {
                Ok((at, snapshot)) => {
                    self.live = snapshot.jobs;
                    self.resources.usage = snapshot.usage;
                    self.skip_queue_paths = snapshot.format != slurm::QueueFormat::Paths;
                    self.activity.queue_at = at;
                    jobs_changed = true;
                }
                Err(_) => {
                    failed = true;
                    self.resources.usage.complete = false;
                    // Accept the positive evidence from intact rows without
                    // treating missing IDs as departures or recomputing totals.
                    if !partial_jobs.is_empty() {
                        let observed: HashSet<_> =
                            partial_jobs.iter().map(|job| job.id.clone()).collect();
                        partial_jobs.extend(
                            self.live
                                .drain(..)
                                .filter(|job| !observed.contains(&job.id)),
                        );
                        self.live = partial_jobs;
                        jobs_changed = true;
                    }
                }
            }
            if !self.history.has_result() {
                self.history.request(Duration::ZERO);
            }
            changed = true;
        }
        let with_identity = self.activity.scope.cluster.is_empty();
        if let Some(result) = self.history.poll_with(
            config.history_refresh_interval,
            || start_history(with_identity),
            |output| {
                let (header, body) =
                    HistoryHeader::parse(&output, with_identity).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "Invalid accounting timestamp")
                    })?;
                let (jobs, malformed) =
                    slurm::history_rows(body, &config.job_prefix, header.offset);
                if malformed != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid accounting response · {malformed} malformed rows"),
                    ));
                }
                Ok((header, jobs))
            },
        ) {
            match result {
                Ok((header, jobs)) => {
                    self.activity.commit_history_header(header);
                    self.recent = jobs;
                    jobs_changed = true;
                }
                Err(_) => failed = true,
            }
            changed = true;
        }
        if jobs_changed {
            self.merge();
        }
        if changed {
            let queue_good = self.activity.queue_at > 0 && !self.queue.has_error();
            let history_good = self.activity.history_at > 0 && !self.history.has_error();
            self.paths.snapshot(
                if queue_good { &self.live } else { &[] },
                &self.recent,
                self.activity.queue_at,
                self.activity.history_at,
            );
            if failed {
                self.activity.reset = false;
            }
            let waiting_for_pair =
                self.activity.reset && (self.history.pending() || self.queue.pending());
            if queue_good && history_good && !waiting_for_pair {
                self.activity.update(&self.live, &self.recent, state_dir);
            } else {
                // Positive observations can still be shown. Do not carry
                // vanished jobs or persist a comparison on incomplete data.
                self.activity.rebuild(&self.live, &self.recent);
            }
        }
        changed
    }

    /// Collect the session catalog independently of the periodic GPU snapshot. Failed commands
    /// leave previous data available.
    fn poll_resources(&mut self, connection: &Connection, config: &Config) -> bool {
        let mut changed = false;
        let resources = &mut self.resources;
        if let Some(result) = resources.lookup.poll_with(
            0,
            || connection.start(resources::CATALOG),
            |text| {
                resources::Catalog::parse(&text).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "Unrecognized account data")
                })
            },
        ) {
            if let Ok(catalog) = result {
                resources.catalog = Some(catalog);
            }
            changed = true;
        }
        if let Some(result) = resources.nodes.refresh.poll_with(
            config.gpu_refresh_interval,
            || connection.start(gpu::QUERY),
            |text| {
                gpu::summarize(&text)
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid GPU data"))
            },
        ) {
            if let Ok(summary) = result {
                resources.nodes.summary = summary;
            }
            changed = true;
        }
        changed
    }

    /// Update details and the selected log independently. Keep the last successful preview
    /// visible through transient read failures.
    fn poll_preview(&mut self, connection: &Connection, config: &Config) -> bool {
        let Some(job) = self.selected_index().map(|i| &self.jobs[i]) else {
            return false;
        };
        let mut changed = false;
        let at = self.activity.queue_at.max(self.activity.history_at);
        let historical = job.has_ended();
        let exact_run = self
            .inspection
            .as_ref()
            .and_then(|inspection| inspection.terminal.as_ref())
            .filter(|event| event.id == job.id)
            .map(|_| job);
        // Completed jobs get a single snapshot. Manual refresh still works.
        let log_interval = if historical {
            0
        } else {
            config.log_refresh_interval
        };
        if let Some(view) = &mut self.details {
            let interval = if historical {
                0
            } else {
                config.refresh_interval
            };
            if let Some(result) = view.refresh.poll(interval, || {
                connection.start(&slurm::detail_command(&job.id, exact_run)?)
            }) {
                if let Ok(info) = result {
                    view.data = slurm::Details::controller(&info);
                    if exact_run.is_some() {
                        view.data.submit.clone_from(&job.details.submit);
                        view.data.start.clone_from(&job.details.start);
                    }
                    self.paths.observe(job, &view.data, true, at);
                }
                changed = true;
            }
        }
        let cached = self
            .paths
            .get(job)
            .and_then(|paths| paths.stream(self.stderr));
        if let Some(result) = self.log.poll_with(
            log_interval,
            || {
                let command = slurm::log_command(&job.id, self.stderr, cached, exact_run)?;
                connection.start_log(&command)
            },
            |text| {
                let (path, body) = slurm::log_response(&text)?;
                if self.preview != body {
                    body.clone_into(&mut self.preview);
                }
                Ok(path.map(str::to_owned))
            },
        ) {
            if let Ok(Some(path)) = result {
                self.paths.confirm(job, self.stderr, &path, at);
            }
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Kind;
    use std::{fs, process::Command, thread, time::Instant};

    const FIRST_QUEUE: &str = "100000\n--timed--\n\
        1|RUNNING|1|n|a|q|cpu=2|90000|91000||N/A|one\n\
        2|RUNNING|1|n|a|q|cpu=2|90001|91001||N/A|two\n";
    const FIRST_HISTORY: &str = "fixture|cluster\n100000|+0800\n";
    const FAILED: &str = "1|FAILED|2|n|100099|1:0|p|90000|91000|1||/work|one\n";

    fn response(text: &str) -> io::Result<Query> {
        let mut cmd = Command::new("printf");
        cmd.args(["%s", text]);
        Query::local(cmd)
    }

    /// Run exactly the same handlers as SSH completion, but launch a local
    /// printf for a transport success or inject a transport failure.
    fn replies(app: &mut App, dir: &Path, queue: Option<io::Result<&str>>, history: Option<&str>) {
        let mut queue = queue;
        let mut history = history;
        if queue.is_some() {
            app.queue.request(Duration::ZERO);
        }
        if history.is_some() {
            app.history.request(Duration::ZERO);
        }
        let config = Config {
            refresh_interval: 5,
            history_refresh_interval: 5,
            ..Default::default()
        };
        let start = Instant::now();
        while app.queue.pending() || app.history.pending() {
            assert!(start.elapsed() < Duration::from_secs(3));
            app.poll_job_sources(
                &config,
                Some(dir),
                |_| response(queue.take().expect("unexpected queue query")?),
                |_| response(history.take().expect("unexpected accounting query")),
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(queue.is_none() && history.is_none());
    }

    fn state_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "lens-refresh-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ))
    }

    #[test]
    fn valid_history_is_visible_during_queue_failure_without_resetting_the_visit() {
        let dir = state_dir();
        let mut app = App::default();
        replies(&mut app, &dir, Some(Ok(FIRST_QUEUE)), Some(FIRST_HISTORY));
        // A complete queue observed job 1 depart, but accounting had not
        // confirmed what happened. Job 2 is only known from that queue.
        let queue = "100050\n--timed--\n2|RUNNING|3|n|a|q|cpu=2|90001|91001||N/A|two\n";
        replies(&mut app, &dir, Some(Ok(queue)), None);
        assert_eq!(app.activity.counts.get(&Kind::Accounting), Some(&1));
        let state = fs::read(dir.join("visits.toml")).unwrap();
        let at = app.activity.since();
        app.activity.reset = true;
        let history = format!("100100|+0800\n{FAILED}");
        replies(
            &mut app,
            &dir,
            Some(Err(io::Error::other("offline"))),
            Some(&history),
        );
        assert_eq!(app.activity.since(), at);
        assert!(!app.activity.reset);
        assert_eq!(fs::read(dir.join("visits.toml")).unwrap(), state);
        assert_eq!(app.activity.new_failures, 1);
        assert!(app.activity.events.iter().any(|event| event.id == "1"
            && event.kind == Kind::Failed
            && event.at == 100099
            && event.exit == "1:0"));
        assert!(!app.activity.counts.contains_key(&Kind::Accounting));
        assert_eq!(app.live[0].id, "2");
        assert_eq!(app.activity.queue_at, 100050);
        assert_eq!(app.activity.history_at, 100100);
        assert_eq!(app.queue.error, "offline");
        // A healthy pair after the failed manual reset cannot retroactively
        // reset the old boundary or create a second failure for the same event.
        replies(
            &mut app,
            &dir,
            Some(Ok("100101\n--timed--\n\n")),
            Some(&history),
        );
        assert_eq!(app.activity.since(), at);
        assert_eq!(app.activity.counts.get(&Kind::Failed), Some(&1));
        assert_eq!(fs::read(dir.join("visits.toml")).unwrap(), state);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_newer_partial_queue_row_is_not_pre_end_evidence() {
        let dir = state_dir();
        let mut app = App::default();
        replies(&mut app, &dir, Some(Ok(FIRST_QUEUE)), Some(FIRST_HISTORY));
        let history = format!("100100|+0800\n{FAILED}");
        replies(&mut app, &dir, None, Some(&history));
        let mixed =
            "100101\n--timed--\n1|RUNNING|6|n|a|q|cpu=2|90000|91000||N/A|one\n2|RUNNING|1\n";
        replies(&mut app, &dir, Some(Ok(mixed)), None);
        app.activity.set_filter(Some(Kind::Failed));
        app.activity.rebuild(&app.live, &app.recent);
        assert_eq!(app.activity.selected().unwrap().id, "1");
        assert_eq!(app.activity.queue_at, 100000);
        app.inspect_event(false);
        assert!(app.tab == Tab::Activity);
        assert!(app.inspection.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mixed_queue_uses_intact_rows_without_replacing_totals_or_baseline() {
        let dir = state_dir();
        let mut app = App::default();
        replies(&mut app, &dir, Some(Ok(FIRST_QUEUE)), Some(FIRST_HISTORY));
        assert!(app.resources.usage.complete);
        // Make clock-change detection independent of tests finishing within one second.
        app.queue.updated = "last-good-queue".into();
        let visit = fs::read(dir.join("visits.toml")).unwrap();
        let mixed = "100100\n--timed--\n\
            1|RUNNING|6|n|a|q|cpu=2|90000|91000||N/A|one\n\
            2|RUNNING|1\n\
            3|PENDING|0|Priority|a|q|cpu=99|100099|Unknown||N/A|three\n";
        app.activity.reset = true;
        replies(&mut app, &dir, Some(Ok(mixed)), None);
        assert_eq!(
            app.live
                .iter()
                .map(|job| job.id.as_str())
                .collect::<Vec<_>>(),
            ["1", "3", "2"]
        );
        assert_eq!(app.live[0].time, "6");
        assert!(!app.resources.usage.complete);
        assert_eq!(app.resources.usage.allocated.cpu, 4);
        assert_eq!(app.resources.usage.pending.jobs, 0);
        assert_eq!(app.activity.queue_at, 100000);
        assert_eq!(
            app.live.iter().map(|job| job.queue_at).collect::<Vec<_>>(),
            [100100, 100100, 100000]
        );
        assert!(!app.activity.reset);
        assert!(!app.activity.counts.contains_key(&Kind::Accounting));
        assert_eq!(app.queue.updated, "last-good-queue");
        assert!(app.queue.error.contains("Incomplete queue"));
        assert!(app.queue.wait().unwrap() > Duration::from_secs(9));
        assert_eq!(fs::read(dir.join("visits.toml")).unwrap(), visit);
        replies(&mut app, &dir, Some(Ok("broken timestamp\n")), None);
        assert_eq!(app.queue.updated, "last-good-queue");
        assert_eq!(app.queue.error, "Invalid queue timestamp");
        assert!(app.queue.wait().unwrap() > Duration::from_secs(19));
        assert_eq!(app.live.len(), 3);
        replies(&mut app, &dir, Some(Ok("100105\n--paths--\n\n")), None);
        assert!(app.live.is_empty());
        assert!(app.resources.usage.complete);
        assert!(!app.queue.has_error());
        assert_eq!(app.activity.queue_at, 100105);
        assert!(app.queue.wait().unwrap() <= Duration::from_secs(5));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_accounting_never_commits_scope_times_or_replaces_last_good_rows() {
        let dir = state_dir();
        let mut app = App::default();
        replies(
            &mut app,
            &dir,
            Some(Ok(FIRST_QUEUE)),
            Some("wrong|other\n100000|+0600\n1|FAILED|2|truncated\n"),
        );
        assert!(app.activity.scope.cluster.is_empty());
        assert!(app.activity.offset.is_none());
        assert_eq!(app.activity.history_at, 0);
        assert!(!app.history.has_snapshot());
        assert!(app.activity.baseline.is_none());
        assert!(!dir.exists());
        let first = format!("fixture|cluster\n100100|+0800\n{FAILED}");
        replies(&mut app, &dir, None, Some(&first));
        assert_eq!(app.activity.scope.cluster, "cluster");
        assert_eq!(app.activity.history_at, 100100);
        assert_eq!(app.recent[0].id, "1");
        assert_eq!(app.activity.new_failures, 0);
        let visit = fs::read(dir.join("visits.toml")).unwrap();
        app.history.updated = "last-good-history".into();
        replies(&mut app, &dir, None, Some("100150|+0870\n"));
        assert_eq!(app.history.error, "Invalid accounting timestamp");
        replies(
            &mut app,
            &dir,
            None,
            Some("100200|+0400\n2|FAILED|1|n|not-a-time|1:0|p|90001|91001|1||/work|two\n"),
        );
        assert!(app.history.error.contains("Invalid accounting response"));
        assert!(app.history.wait().unwrap() > Duration::from_secs(19));
        assert_eq!(app.activity.history_at, 100100);
        assert_eq!(app.activity.offset.unwrap().whole_hours(), 8);
        assert_eq!(app.history.updated, "last-good-history");
        assert_eq!(app.recent[0].id, "1");
        assert_eq!(fs::read(dir.join("visits.toml")).unwrap(), visit);
        let nonterminal = "100250|+0800\n2|RUNNING|1|n|101000|0:0|p|90001|91001|1||/work|two\n";
        replies(&mut app, &dir, None, Some(nonterminal));
        assert!(!app.history.has_error());
        assert!(app.recent.is_empty());
        assert_eq!(app.activity.history_at, 100250);
        assert!(app.history.wait().unwrap() <= Duration::from_secs(5));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cold_start_shows_known_history_without_a_visit_or_false_new_badge() {
        let dir = state_dir();
        let mut app = App::default();
        let history = format!("fixture|cluster\n100100|+0800\n{FAILED}");
        replies(
            &mut app,
            &dir,
            Some(Err(io::Error::other("offline"))),
            Some(&history),
        );
        assert!(app.activity.baseline.is_none());
        assert!(!dir.exists());
        assert_eq!(app.activity.counts.get(&Kind::Failed), Some(&1));
        assert_eq!(app.activity.new_failures, 0);
        assert!(!app.activity.events.iter().any(|event| event.late));
        let history = format!("100120|+0800\n{FAILED}");
        replies(
            &mut app,
            &dir,
            Some(Ok("100120\n--paths--\n")),
            Some(&history),
        );
        assert!(app.activity.baseline.is_some());
        assert!(!app.activity.counts.contains_key(&Kind::Failed));
        assert_eq!(app.activity.new_failures, 0);
        assert!(app.activity.events.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_array_ranges_do_not_block_initial_or_later_history() {
        let dir = state_dir();
        let mut app = App::default();
        let pending = "12_[0-1%2]|PENDING|0||Unknown|0:0|p|90000|Unknown|1|||other";
        let initial = format!("{FIRST_HISTORY}{pending}\n{FAILED}");
        replies(&mut app, &dir, Some(Ok(FIRST_QUEUE)), Some(&initial));
        assert_eq!(app.recent.len(), 1);
        assert_eq!(app.activity.history_at, 100000);
        let later = format!("100200|+0800\n{pending}");
        replies(&mut app, &dir, None, Some(&later));
        assert_eq!(app.activity.history_at, 100200);
        assert!(app.recent.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
