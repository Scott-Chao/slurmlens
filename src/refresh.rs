//! Schedule one remote data source independently of the terminal redraw rate.

use crate::slurm::Query;
use std::{
    io,
    time::{Duration, Instant},
};

/// Tracks one scheduled or running query. Failures preserve the last successful timestamp and
/// double the retry delay up to eight times the configured interval.
#[derive(Default)]
pub struct Refresh {
    query: Option<Query>,
    /// Monotonic deadline for the next launch. Cleared while a query is running.
    due: Option<Instant>,
    failures: u32,
    /// Local wall-clock label for the last successful command, independent of remote event
    /// times.
    pub updated: String,
    pub error: String,
}

impl Refresh {
    pub fn has_snapshot(&self) -> bool {
        !self.updated.is_empty()
    }
    pub fn has_error(&self) -> bool {
        !self.error.is_empty()
    }
    pub fn has_result(&self) -> bool {
        self.has_snapshot() || self.has_error()
    }

    /// Hidden sources are not polled. Retry interrupted reads when visible again,
    /// including one-shot requests for completed jobs.
    pub fn suspend(&mut self) {
        if self.query.take().is_some() {
            self.request(Duration::ZERO);
        }
    }

    /// Count running and immediately due work. A future periodic refresh must not hold up a
    /// manual Activity reset.
    pub fn pending(&self) -> bool {
        self.query.is_some() || self.due.is_some_and(|d| d <= Instant::now())
    }

    /// Drop the running query and its deadline while preserving the previous result status.
    pub fn cancel(&mut self) {
        self.query = None;
        self.due = None;
    }

    /// Schedule a launch after the given delay. Repeated requests replace the deadline unless a
    /// command is already running.
    pub fn request(&mut self, delay: Duration) {
        if self.query.is_none() {
            self.due = Some(Instant::now() + delay);
        }
    }

    /// Return the time until launch, a short polling delay for running work, or None for an
    /// idle source.
    pub fn wait(&self) -> Option<Duration> {
        if self.query.is_some() {
            Some(Duration::from_millis(50))
        } else {
            self.due
                .map(|due| due.saturating_duration_since(Instant::now()))
        }
    }

    /// Start a due query or collect its result without blocking the UI.
    /// None means no result yet. An interval of zero disables automatic retries
    /// and periodic refresh, but still allows explicit requests.
    pub fn poll(
        &mut self,
        interval: u32,
        start: impl FnOnce() -> io::Result<Query>,
    ) -> Option<io::Result<String>> {
        self.poll_with(interval, start, Ok)
    }

    /// A successful command is not a successful refresh until its payload is usable.
    pub fn poll_with<T>(
        &mut self,
        interval: u32,
        start: impl FnOnce() -> io::Result<Query>,
        validate: impl FnOnce(String) -> io::Result<T>,
    ) -> Option<io::Result<T>> {
        let result = if self.due.is_some_and(|due| due <= Instant::now()) {
            self.due = None;
            match start() {
                Ok(query) => {
                    self.query = Some(query);
                    return None;
                }
                Err(error) => Err(error),
            }
        } else {
            Query::poll(&mut self.query)?
        }
        .and_then(validate);

        match &result {
            Ok(_) => {
                self.failures = 0;
                self.error.clear();
                self.updated = local_time();
            }
            Err(error) => {
                self.failures = (self.failures + 1).min(3);
                self.error = error.to_string();
            }
        }
        // Count from completion, never catch up with a burst of missed requests.
        if interval > 0 {
            self.request(Duration::from_secs(u64::from(interval) << self.failures));
        }
        Some(result)
    }
}

fn local_time() -> String {
    time::OffsetDateTime::now_local()
        .map(|t| format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second()))
        .unwrap_or_else(|_| "--:--:--".into())
}

#[test]
fn failures_keep_last_success_and_back_off_until_manual_retry() {
    let mut refresh = Refresh {
        updated: "12:00:00".into(),
        ..Refresh::default()
    };
    for seconds in [10, 20, 40, 40] {
        refresh.request(Duration::ZERO);
        let _ = refresh.poll(5, || Err(io::Error::other("disconnected")));
        assert_eq!(refresh.updated, "12:00:00");
        assert_eq!(refresh.error, "disconnected");
        let wait = refresh.wait().unwrap();
        assert!(wait <= Duration::from_secs(seconds));
        assert!(wait > Duration::from_secs(seconds - 1));
    }
    refresh.request(Duration::ZERO);
    let _ = refresh.poll(0, || Err(io::Error::other("offline")));
    assert_eq!(refresh.error, "offline");
    assert!(refresh.wait().is_none());
}
