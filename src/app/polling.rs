//! Nonblocking refresh scheduling. Each query owns its timer and retry policy.
use super::{App, Tab};
use crate::{
    config::Config,
    gpu, resources,
    slurm::{self, Connection},
    visits,
};
use std::time::Duration;

impl App {
    /// Request immediate updates for applicable sources. On startup the first queue result
    /// triggers history loading.
    pub(super) fn refresh(&mut self) {
        self.queue.request(Duration::ZERO);
        if let Some(view) = &mut self.details {
            view.refresh.request(Duration::ZERO);
        }
        if !self.queue.updated.is_empty() || !self.queue.error.is_empty() {
            self.history.request(Duration::ZERO);
        }
        if self.selected().is_some_and(|job| job.state != "PENDING") {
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

    /// Merge queue and accounting responses as they arrive. A manual baseline reset waits for
    /// both queries and is abandoned if either fails.
    fn poll_jobs(&mut self, connection: &Connection, config: &Config) -> bool {
        let mut changed = false;
        if let Some(result) = self.queue.poll(config.refresh_interval, || {
            if self.skip_queue_paths {
                connection.start(&format!("skip_paths=1\n{}", slurm::QUEUE))
            } else {
                connection.start(slurm::QUEUE)
            }
        }) {
            if let Ok(output) = result {
                if let Some((at, body)) = output.split_once('\n').and_then(|(stamp, body)| {
                    Some((stamp.parse::<i64>().ok().filter(|v| *v > 0)?, body))
                }) {
                    let format;
                    (self.live, self.resources.usage, format) =
                        slurm::queue(body, &config.job_prefix);
                    // Remember the negotiated format across refreshes.
                    self.skip_queue_paths = format != slurm::QueueFormat::Paths;
                    self.activity.queue_at = at;
                    self.merge();
                } else {
                    self.queue.error = "Invalid queue timestamp".into();
                }
            }
            if self.history.updated.is_empty() && self.history.error.is_empty() {
                self.history.request(Duration::ZERO);
            }
            changed = true;
        }
        if let Some(result) = self.history.poll(config.history_refresh_interval, || {
            if self.activity.scope.cluster.is_empty() {
                connection.start(&format!("{}{}", slurm::IDENTITY, slurm::HISTORY))
            } else {
                connection.start(slurm::HISTORY)
            }
        }) {
            if let Ok(output) = result {
                if let Some((body, offset)) = self.activity.history_header(&output) {
                    self.recent = slurm::history_at(body, &config.job_prefix, offset);
                    self.merge();
                } else {
                    self.history.error = "Invalid accounting timestamp".into();
                }
            }
            changed = true;
        }
        if changed {
            self.paths.snapshot(
                &self.live,
                &self.recent,
                self.activity.queue_at,
                self.activity.history_at,
            );
        }
        // A manual reset needs both fresh results, even if an earlier refresh failed.
        let waiting_for_pair =
            self.activity.reset && (self.history.pending() || self.queue.pending());
        if changed && !waiting_for_pair {
            if !self.queue.error.is_empty() || !self.history.error.is_empty() {
                self.activity.reset = false;
            } else {
                self.activity
                    .update(&self.live, &self.recent, visits::directory().as_deref());
            }
        }

        changed
    }

    /// Collect the session catalog independently of the periodic GPU snapshot. Failed commands
    /// leave previous data available.
    fn poll_resources(&mut self, connection: &Connection, config: &Config) -> bool {
        let mut changed = false;
        let resources = &mut self.resources;
        if let Some(result) = resources
            .lookup
            .poll(0, || connection.start(resources::CATALOG))
        {
            if let Ok(snapshot) = result {
                resources.catalog = resources::Catalog::parse(&snapshot);
                if resources.catalog.is_none() {
                    resources.lookup.error = "Unrecognized account data".into();
                }
            }
            changed = true;
        }
        if let Some(result) = resources
            .nodes
            .refresh
            .poll(config.gpu_refresh_interval, || connection.start(gpu::QUERY))
        {
            if let Ok(snapshot) = result {
                resources.nodes.summary = gpu::summarize(&snapshot);
            }
            changed = true;
        }

        changed
    }

    /// Update details and the selected log independently. Keep the last successful preview
    /// visible through transient read failures.
    fn poll_preview(&mut self, connection: &Connection, config: &Config) -> bool {
        let Some(job) = self.table.selected().and_then(|i| self.jobs.get(i)) else {
            return false;
        };
        let mut changed = false;
        let at = self.activity.queue_at.max(self.activity.history_at);
        let historical = !job.end.is_empty();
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
                connection.start(&slurm::detail_command(&job.id)?)
            }) {
                if let Ok(info) = result {
                    view.data = slurm::Details::controller(&info);
                    self.paths.observe(job, &view.data, true, at);
                }
                changed = true;
            }
        }
        let cached = self
            .paths
            .get(job)
            .and_then(|paths| paths.stream(self.stderr));
        if let Some(result) = self.log.poll(log_interval, || {
            let command = slurm::log_command(&job.id, self.stderr, cached)?;
            connection.start_log(&command)
        }) {
            match result {
                Ok(text) => {
                    let (header, body) = text.split_once('\n').unwrap_or(("", &text));
                    if let Some(path) = header.strip_prefix("path=") {
                        self.paths.confirm(job, self.stderr, path, at);
                    }
                    self.preview = if body.is_empty() {
                        "Empty log · e switches stream".into()
                    } else {
                        body.to_owned()
                    };
                }
                Err(_) if self.log.updated.is_empty() => {
                    self.preview =
                        if historical && self.log.error.to_lowercase().contains("invalid job") {
                            "Log path unavailable · job no longer in the controller".into()
                        } else {
                            self.log.error.clone()
                        };
                }
                Err(_) => {}
            }
            changed = true;
        }
        changed
    }
}
