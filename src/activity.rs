//! Derive events from queue and accounting snapshots, including late arrivals.

use crate::{
    slurm::Job,
    visits::{self, Active, Scope, Visit},
};
use ratatui::widgets::TableState;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use time::UtcOffset;

/// A lifecycle transition or an observation that final accounting is still missing.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub enum Kind {
    Submitted,
    Started,
    Completed,
    Failed,
    Cancelled,
    Accounting,
}
use Kind::*;

/// Selectable event filters. Unresolved accounting rows appear in the combined view.
pub const KINDS: [Kind; 5] = [Submitted, Started, Completed, Failed, Cancelled];
impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Submitted => "Submitted",
            Started => "Started",
            Completed => "Completed",
            Failed => "Failed",
            Cancelled => "Cancelled",
            Accounting => "Accounting",
        }
    }
}

/// Evidence of a single change. A job can contribute several events to the same window.
#[derive(Clone)]
pub struct Event {
    pub id: String,
    pub name: String,
    pub state: String,
    pub kind: Kind,
    /// Remote Unix seconds used for ordering and deduplication.
    pub at: i64,
    /// A change discovered at or before the comparison boundary after the previous snapshot.
    pub late: bool,
}

/// Session comparison state and derived rows. Refreshes replace observations while the visit
/// baseline stays fixed until an explicit reset.
#[derive(Default)]
pub struct Activity {
    pub visible: bool,
    pub scope: Scope,
    pub queue_at: i64,
    pub history_at: i64,
    /// Login node UTC offset from the latest valid accounting header.
    pub offset: Option<UtcOffset>,
    /// Reference snapshot for the visit comparison and new-failure badge.
    pub baseline: Option<Visit>,
    pub first: bool,
    /// A user-requested reset awaiting fresh queue and accounting results.
    pub reset: bool,
    pub warning: String,
    /// Signals gaps in timestamp data or history coverage.
    pub incomplete: bool,
    pub events: Vec<Event>,
    pub counts: BTreeMap<Kind, usize>,
    pub filter: Option<Kind>,
    pub table: TableState,
    /// Latest combined snapshot, including jobs waiting for accounting.
    observed: Visit,
}

impl Activity {
    /// The first response includes the remote identity. Only commit it after
    /// validating the clock, so a malformed response can be retried in full.
    pub fn history_header<'a>(&mut self, output: &'a str) -> Option<(&'a str, UtcOffset)> {
        let (identity, output) = if self.scope.cluster.is_empty() {
            let (line, rest) = output.split_once('\n')?;
            (Some(line.split_once('|')?), rest)
        } else {
            (None, output)
        };
        let (stamp, body) = output.split_once('\n')?;
        let (clock, zone) = stamp.split_once('|')?;
        let at = clock.parse::<i64>().ok().filter(|v| *v > 0)?;
        // Remote date +%z yields a signed HHMM offset, including half-hour zones.
        if zone.len() != 5 || !zone.starts_with(['+', '-']) {
            return None;
        }
        let z: i32 = zone.parse().ok()?;
        if !(-2359..=2359).contains(&z) || (z % 100).abs() >= 60 {
            return None;
        }
        let offset = UtcOffset::from_whole_seconds((z / 100 * 60 + z % 100) * 60).ok()?;
        if let Some((user, cluster)) = identity {
            self.scope.user = user.into();
            self.scope.cluster = cluster.into();
        }
        self.offset = Some(offset);
        self.history_at = at;
        Some((body, offset))
    }

    /// Resolve the cursor in the filtered event list.
    pub fn selected(&self) -> Option<&Event> {
        self.events.get(self.table.selected()?)
    }

    /// Rotate the event filter and clear the old row selection before rebuilding.
    pub fn cycle(&mut self, step: isize) {
        let options = [
            None,
            Some(Submitted),
            Some(Started),
            Some(Completed),
            Some(Failed),
            Some(Cancelled),
        ];
        let i = options.iter().position(|k| *k == self.filter).unwrap_or(0);
        self.filter = options[(i as isize + step).rem_euclid(options.len() as isize) as usize];
        self.table.select(None);
    }

    /// Return the saved comparison boundary in Unix seconds, or zero before initialization.
    pub fn since(&self) -> i64 {
        self.baseline.as_ref().map_or(0, |v| v.last_visit)
    }

    /// Earliest timestamp covered by the one-day query relative to the newest snapshot.
    pub fn floor(&self) -> i64 {
        self.queue_at.max(self.history_at) - 86400
    }

    /// Compare against a fixed visit throughout the session. Only opening the
    /// dashboard or explicitly resetting it writes a baseline for the next visit.
    pub fn update(&mut self, live: &[Job], history: &[Job], dir: Option<&Path>) {
        // The older snapshot bounds the period covered by both queries.
        let now = self.queue_at.min(self.history_at);
        if now <= 0 {
            return;
        }
        let mut snapshot = Visit {
            scope: self.scope.clone(),
            last_visit: now,
            ..Default::default()
        };
        for job in live {
            snapshot.active.insert(
                job.id.clone(),
                Active {
                    submit: job.submitted,
                    start: job.started,
                    state: job.state.clone(),
                    missing_since: None,
                },
            );
        }
        for job in history {
            if job.ended >= self.floor() {
                snapshot.ended.insert(job.id.clone(), job.ended);
            }
        }
        snapshot.carry_missing(&self.observed);
        if self.baseline.is_none() || self.reset {
            let previous = if self.scope.cluster.is_empty() || self.scope.user.is_empty() {
                Err(std::io::Error::other("Cluster identity unavailable"))
            } else {
                dir.ok_or_else(|| std::io::Error::other("No local state directory"))
                    .and_then(|dir| visits::record(dir, snapshot.clone()))
            };
            self.warning = previous
                .as_ref()
                .err()
                .map(|e| format!("Session only · {e}"))
                .unwrap_or_default();
            let previous = previous.ok().flatten();
            self.first = previous.is_none() && !self.reset;
            if let Some(old) = &previous {
                snapshot.carry_missing(old);
            }
            self.baseline = Some(if self.reset {
                snapshot.clone()
            } else {
                previous.unwrap_or_else(|| snapshot.clone())
            });
            self.reset = false;
            self.filter = None;
            self.table = TableState::default();
        }
        self.observed = snapshot;
        self.rebuild(live, history);
    }

    /// Compare both sources against the saved visit, including late accounting records.
    pub fn rebuild(&mut self, live: &[Job], history: &[Job]) {
        let Some(base) = &self.baseline else { return };
        let since = base.last_visit;
        let floor = self.floor();
        let selected = self.selected().map(|e| (e.id.clone(), e.kind, e.at));
        let mut events = Vec::new();
        let mut seen = BTreeSet::new();
        let mut incomplete = false;
        let waiting = self
            .observed
            .active
            .iter()
            .filter_map(|(id, entry)| {
                entry.missing_since.map(|_| Job {
                    id: id.clone(),
                    state: "ACCOUNTING".into(),
                    submitted: entry.submit,
                    started: entry.start,
                    ..Default::default()
                })
            })
            .collect::<Vec<_>>();
        for job in live.iter().chain(history).chain(&waiting) {
            let old = base.active.get(&job.id);
            let ended = job.ended;
            let recorded = base.ended.get(&job.id) == Some(&ended);
            if ended > 0 && (recorded || ended < floor) {
                continue;
            }
            if job.submitted == 0
                || (!job.end.is_empty() && ended == 0)
                || (job.started == 0 && matches!(job.state.as_str(), "RUNNING" | "COMPLETED"))
            {
                incomplete = true;
            }
            let mut emit = |kind, at, late| {
                if at > 0
                    && at >= floor
                    && (at > since || late)
                    && seen.insert((job.id.as_str(), kind, at))
                {
                    events.push(Event {
                        id: job.id.clone(),
                        name: job.name.clone(),
                        state: job.state.clone(),
                        kind,
                        at,
                        late,
                    });
                }
            };
            if old.is_none_or(|o| o.submit != job.submitted) {
                emit(Submitted, job.submitted, job.submitted == since);
            }
            if job.state != "PENDING" && old.is_none_or(|o| o.start != job.started) {
                let newly_started =
                    old.is_some_and(|o| o.state == "PENDING") && job.started <= since;
                emit(Started, job.started, newly_started || job.started == since);
            }
            let kind = match job.state.as_str() {
                "COMPLETED" => Completed,
                "CANCELLED" => Cancelled,
                _ if job.failed() => Failed,
                _ => continue,
            };
            // Even a whole run may reach sacct only after the previous visit.
            emit(kind, ended, ended <= since);
        }
        for (id, active) in &self.observed.active {
            if let Some(at) = active.missing_since {
                events.push(Event {
                    id: id.clone(),
                    name: String::new(),
                    state: "ACCOUNTING".into(),
                    kind: Accounting,
                    at,
                    late: false,
                });
            }
        }
        events.sort_by(|a, b| {
            b.at.cmp(&a.at)
                .then(b.kind.cmp(&a.kind))
                .then(a.id.cmp(&b.id))
        });
        self.incomplete = incomplete;
        self.counts.clear();
        for e in &events {
            *self.counts.entry(e.kind).or_default() += 1;
        }
        events.retain(|e| self.filter.is_none_or(|kind| kind == e.kind));
        let index = selected.and_then(|(id, kind, at)| {
            events
                .iter()
                .position(|e| e.id == id && e.kind == kind && e.at == at)
        });
        self.table
            .select((!events.is_empty()).then_some(index.unwrap_or(0)));
        self.events = events;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slurm;

    fn session(now: i64) -> Activity {
        Activity {
            queue_at: now,
            history_at: now,
            scope: Scope {
                user: "user".into(),
                cluster: "lab".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn two_visits_refresh_and_manual_reset() {
        let dir = std::env::temp_dir().join(format!(
            "slurmlens-activity-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        let mut evening = session(100000);
        let (queued, _) = slurm::queue(
            "--timed--\n1|PENDING|0|Priority|a|q|cpu=1|90000|120000|test",
            "",
        );
        evening.update(&queued, &[], Some(&dir));
        assert!(evening.first && evening.events.is_empty());
        assert_eq!(evening.baseline.unwrap().active["1"].start, 0);
        let mut morning = session(130000);
        let (running, _) = slurm::queue("--timed--\n1|RUNNING|2|n|a|q|cpu=1|90000|110000|test", "");
        let recent = slurm::history(
            "2_1|FAILED|2|n|125000|1:0|gpu|111000|112000|1||/work|test
2_2|COMPLETED|2|n|126000|0:0|gpu|111000|112000|1||/work|test
3|CANCELLED|0|n|121000|0:0|gpu|90000|Unknown|1||/work|test",
            "",
        );
        morning.update(&running, &recent, Some(&dir));
        assert_eq!(morning.since(), 100000);
        assert_eq!(
            morning.counts,
            BTreeMap::from([
                (Submitted, 2),
                (Started, 3),
                (Completed, 1),
                (Failed, 1),
                (Cancelled, 1)
            ])
        );
        morning.filter = Some(Failed);
        morning.history_at = 140000;
        morning.queue_at = 140000;
        morning.update(&running, &recent, Some(&dir));
        assert_eq!(morning.events.len(), 1);
        assert_eq!(morning.selected().unwrap().id, "2_1");
        assert_eq!(morning.since(), 100000);
        let mut next = session(140010);
        next.update(&running, &recent, Some(&dir));
        assert_eq!(next.since(), 130000);
        assert!(next.events.is_empty());
        next.queue_at = 150000;
        next.history_at = 150000;
        next.reset = true;
        next.update(&running, &recent, Some(&dir));
        assert!(next.events.is_empty() && next.since() == 150000);
        let mut after = session(151000);
        after.update(&running, &recent, Some(&dir));
        assert_eq!(after.since(), 150000);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disappearing_job_remains_until_late_accounting_arrives() {
        let mut a = session(100000);
        let (running, _) = slurm::queue("--timed--\n4|RUNNING|1|n|a|q|cpu=1|95000|96000|test", "");
        a.update(&running, &[], None);
        a.queue_at += 60;
        a.update(&[], &[], None);
        assert_eq!(a.counts[&Accounting], 1);
        let ended = slurm::history(
            "4|OUT_OF_MEMORY|1|n|99999|1:0|gpu|95000|96000|1||/work|test",
            "",
        );
        a.history_at += 120;
        a.update(&[], &ended, None);
        a.update(&[], &ended, None);
        assert_eq!(a.events.len(), 1);
        assert_eq!(a.events[0].kind, Failed);
        assert!(a.events[0].late);
    }

    #[test]
    fn partial_coverage_excludes_old_events_but_includes_recent_end() {
        let mut a = session(200000);
        a.baseline = Some(Visit {
            last_visit: 100000,
            ..Default::default()
        });
        let history = slurm::history(
            "5|COMPLETED|1|n|190000|0:0|gpu|105000|106000|1||/work|test",
            "",
        );
        a.update(&[], &history, None);
        assert!(a.floor() > a.since());
        assert_eq!(a.events.len(), 1);
        assert_eq!(a.events[0].kind, Completed);
    }
}

#[test]
fn bad_history_header_keeps_previous_identity_and_clock() {
    let mut activity = Activity::default();
    assert!(activity.history_header("user|lab\nbad|+0800\n").is_none());
    assert!(activity.scope.cluster.is_empty());
    assert!(activity.offset.is_none());

    let (body, offset) = activity
        .history_header("user|lab\n123|-0330\nrecords")
        .unwrap();
    assert_eq!(body, "records");
    assert_eq!(offset.whole_seconds(), -12600);
    assert!(activity.history_header("124|+0860\n").is_none());
    assert!(activity.history_header("bad|+0100\n").is_none());
    assert_eq!(activity.history_at, 123);
    assert_eq!(activity.offset, Some(offset));
    assert_eq!(activity.scope.cluster, "lab");
    assert!(activity.history_header("125|+0800\n").is_some());
}
