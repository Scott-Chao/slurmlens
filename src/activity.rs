//! Derive events from queue and accounting snapshots, including late arrivals.

use crate::{
    slurm::{self, Job},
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

/// Window choices in keyboard order. None selects the saved visit, numeric values are hours
/// before the newest snapshot.
pub const WINDOWS: [Option<i64>; 5] = [None, Some(1), Some(6), Some(12), Some(24)];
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
    /// Submission and actual start of the observed run, when Slurm provided them.
    pub submitted: i64,
    pub started: i64,
    /// A change discovered at or before the comparison boundary after the previous snapshot.
    pub late: bool,
    pub exit: String,
    pub limit: String,
}

/// Session comparison state and derived rows. Refreshes replace observations while the visit
/// baseline stays fixed until an explicit reset.
#[derive(Default)]
pub struct Activity {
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
    /// Selected rolling window. None compares against the saved visit.
    pub hours: Option<i64>,
    pub new_failures: usize,
    pub filter: Option<Kind>,
    pub table: TableState,
    pub highlights: crate::highlights::Highlights,
    /// Latest combined snapshot, including jobs waiting for accounting.
    observed: Visit,
}

pub struct HistoryHeader {
    at: i64,
    pub offset: UtcOffset,
    identity: Option<(String, String)>,
}

impl HistoryHeader {
    /// Reading a header is side-effect free: the caller still has to validate the rows.
    pub fn parse(output: &str, with_identity: bool) -> Option<(Self, &str)> {
        let (identity, output) = if with_identity {
            let (line, rest) = output.split_once('\n')?;
            let (user, cluster) = line.split_once('|')?;
            if cluster.contains('|') {
                return None;
            }
            (Some((user.into(), cluster.into())), rest)
        } else {
            (None, output)
        };
        let (stamp, body) = output.split_once('\n')?;
        let (clock, zone) = stamp.split_once('|')?;
        let at = slurm::epoch(clock);
        if at == 0 || zone.len() != 5 || !zone.starts_with(['+', '-']) {
            return None;
        }
        // Remote date +%z yields a signed HHMM offset, including half-hour zones.
        let z: i32 = zone.parse().ok()?;
        if !(-2359..=2359).contains(&z) || (z % 100).abs() >= 60 {
            return None;
        }
        let offset = UtcOffset::from_whole_seconds((z / 100 * 60 + z % 100) * 60).ok()?;
        Some((
            Self {
                at,
                offset,
                identity,
            },
            body,
        ))
    }
}

impl Activity {
    pub fn commit_history_header(&mut self, header: HistoryHeader) {
        if let Some((user, cluster)) = header.identity {
            self.scope.user = user;
            self.scope.cluster = cluster;
        }
        self.offset = Some(header.offset);
        self.history_at = header.at;
    }

    #[cfg(test)]
    pub fn history_header<'a>(&mut self, output: &'a str) -> Option<(&'a str, UtcOffset)> {
        let (header, body) = HistoryHeader::parse(output, self.scope.cluster.is_empty())?;
        let offset = header.offset;
        self.commit_history_header(header);
        Some((body, offset))
    }

    /// Resolve the selected group's member indices against the current event list, or iterate
    /// all filtered rows.
    pub fn visible_events(&self) -> impl ExactSizeIterator<Item = &Event> {
        let members = self
            .highlights
            .selected()
            .filter(|_| self.highlights.opened);
        let len = members.map_or(self.events.len(), |g| g.members.len());
        (0..len).map(move |i| &self.events[members.map_or(i, |g| g.members[i])])
    }

    /// Resolve the cursor relative to the visible rows, including inside a highlight.
    pub fn selected(&self) -> Option<&Event> {
        self.visible_events().nth(self.table.selected()?)
    }

    /// Move focus into the group's events and select its newest member.
    pub fn open_highlight(&mut self) {
        self.highlights.focused = false;
        self.highlights.opened = true;
        self.table = TableState::default().with_selected(Some(0));
    }

    /// Translate the selected member back to its position in the full event list.
    pub fn close_highlight(&mut self) {
        let index = self
            .highlights
            .selected()
            .and_then(|g| g.members.get(self.table.selected()?).copied());
        self.highlights.opened = false;
        self.highlights.focused = true;
        self.table.select(index);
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
        self.set_filter(options[(i as isize + step).rem_euclid(options.len() as isize) as usize]);
    }

    pub fn set_filter(&mut self, filter: Option<Kind>) {
        self.highlights = Default::default();
        self.filter = filter;
        self.table.select(None);
    }

    /// Change the time range without changing the event filter or writing a checkpoint.
    pub fn cycle_window(&mut self, step: isize) {
        let i = WINDOWS.iter().position(|h| *h == self.hours).unwrap_or(0);
        self.set_window(WINDOWS[(i as isize + step).rem_euclid(WINDOWS.len() as isize) as usize]);
    }

    pub fn set_window(&mut self, hours: Option<i64>) {
        self.hours = hours;
        self.table = TableState::default();
        self.highlights = Default::default();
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
        self.update_with(live, history, |snapshot| {
            if snapshot.scope.cluster.is_empty() || snapshot.scope.user.is_empty() {
                return Err(std::io::Error::other("Cluster identity unavailable"));
            }
            let dir = dir.ok_or_else(|| std::io::Error::other("No local state directory"))?;
            visits::record(dir, snapshot.clone())
        });
    }

    /// Only initialization and reset invoke the checkpoint callback. Offline sessions
    /// can supply a simulated previous visit without accessing the filesystem.
    pub(crate) fn update_with(
        &mut self,
        live: &[Job],
        history: &[Job],
        checkpoint: impl FnOnce(&Visit) -> std::io::Result<Option<Visit>>,
    ) {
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
            let previous = checkpoint(&snapshot);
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
            if self.reset {
                self.hours = None;
            }
            self.reset = false;
            self.filter = None;
            self.table = TableState::default();
            self.highlights = Default::default();
        }
        self.observed = snapshot;
        self.rebuild(live, history);
    }

    /// Recover the identity actually observed before a job left the queue.
    pub fn waiting_job(&self, id: &str) -> Option<Job> {
        Self::accounting_job(id, self.observed.active.get(id)?)
    }

    fn accounting_job(id: &str, entry: &Active) -> Option<Job> {
        entry.missing_since.map(|_| Job {
            id: id.into(),
            state: "ACCOUNTING".into(),
            submitted: entry.submit,
            started: entry.start,
            ..Default::default()
        })
    }

    /// Derive events locally from both snapshots. Visit mode includes newly discovered late
    /// records. Rolling windows use event time even for previously seen jobs. Restore selection
    /// by job ID, event kind and timestamp after sorting.
    pub fn rebuild(&mut self, live: &[Job], history: &[Job]) {
        let base = self.baseline.as_ref();
        if base.is_none() && self.history_at == 0 {
            return;
        }
        let since = self.since();
        let now = self.queue_at.max(self.history_at);
        let floor = self.floor();
        // Before a complete first pair we can show known history, not a comparison
        // with the last visit or a "new since then" badge.
        let start = self
            .hours
            .map(|hours| now - hours * 3600)
            .or_else(|| base.is_none().then_some(floor));
        let live = if base.is_some() { live } else { &[] };
        // The tab badge always reports new failures, independently of the viewed window.
        let mut new_failures = BTreeSet::new();
        let selected = self.selected().map(|e| (e.id.clone(), e.kind, e.at));
        let mut events = Vec::new();
        let mut seen = BTreeSet::new();
        let mut incomplete = false;
        let accounted: BTreeSet<_> = history
            .iter()
            .filter(|job| job.submitted > 0 && job.ended > 0)
            .map(|job| (job.id.as_str(), job.submitted))
            .collect();
        let waiting = self
            .observed
            .active
            .iter()
            .filter(|(id, entry)| !accounted.contains(&(id.as_str(), entry.submit)))
            .filter_map(|(id, entry)| Self::accounting_job(id, entry))
            .collect::<Vec<_>>();
        let live = live.iter().filter(|job| {
            // An older queue row cannot change the evidence from a final record
            // of that same submission. The Jobs list keeps its live-first order.
            !accounted.contains(&(job.id.as_str(), job.submitted))
        });
        for job in live.chain(history).chain(&waiting) {
            let old = base
                .and_then(|b| b.active.get(&job.id))
                .filter(|_| start.is_none());
            let ended = job.ended;
            let recorded = base.is_some_and(|b| b.ended.get(&job.id) == Some(&ended));
            if base.is_some() && ended > 0 && ended >= floor && !recorded && job.failed() {
                new_failures.insert((job.id.as_str(), ended));
            }
            if ended > 0 && ((start.is_none() && recorded) || ended < start.unwrap_or(floor)) {
                continue;
            }
            if job.submitted == 0
                || (!job.end.is_empty() && ended == 0)
                || (job.started == 0 && matches!(job.state.as_str(), "RUNNING" | "COMPLETED"))
            {
                incomplete = true;
            }
            let mut emit = |kind, at, late| {
                let included = match start {
                    Some(from) => (from..=now).contains(&at),
                    None => at >= floor && (at > since || late),
                };
                if at > 0 && included && seen.insert((job.id.as_str(), kind, at)) {
                    events.push(Event {
                        id: job.id.clone(),
                        name: job.name.clone(),
                        state: job.state.clone(),
                        kind,
                        at,
                        submitted: job.submitted,
                        started: job.started,
                        late: start.is_none() && late,
                        exit: if kind == Failed {
                            job.exit.clone()
                        } else {
                            String::new()
                        },
                        limit: if kind == Failed && job.state == "TIMEOUT" {
                            job.details.limit.clone()
                        } else {
                            String::new()
                        },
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
            if accounted.contains(&(id.as_str(), active.submit)) {
                continue;
            }
            if let Some(at) = active
                .missing_since
                .filter(|at| start.is_none_or(|from| *at >= from))
            {
                events.push(Event {
                    id: id.clone(),
                    name: String::new(),
                    state: "ACCOUNTING".into(),
                    kind: Accounting,
                    at,
                    submitted: active.submit,
                    started: active.start,
                    late: false,
                    exit: String::new(),
                    limit: String::new(),
                });
            }
        }
        events.sort_by(|a, b| {
            b.at.cmp(&a.at)
                .then(b.kind.cmp(&a.kind))
                .then(a.id.cmp(&b.id))
        });
        self.incomplete = incomplete;
        self.new_failures = new_failures.len();
        self.counts.clear();
        for e in &events {
            *self.counts.entry(e.kind).or_default() += 1;
        }
        events.retain(|e| self.filter.is_none_or(|kind| kind == e.kind));
        self.highlights.rebuild(&events);
        self.events = events;
        let index = selected.and_then(|(id, kind, at)| {
            self.visible_events()
                .position(|e| e.id == id && e.kind == kind && e.at == at)
        });
        self.table
            .select((!self.events.is_empty()).then_some(index.unwrap_or(0)));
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
        let (queued, _, _) = slurm::queue(
            "--timed--\n1|PENDING|0|Priority|a|q|cpu=1|90000|120000||N/A|test",
            "",
        );
        evening.update(&queued, &[], Some(&dir));
        assert!(evening.first && evening.events.is_empty());
        assert_eq!(evening.baseline.unwrap().active["1"].start, 0);
        let mut morning = session(130000);
        let (running, _, _) = slurm::queue(
            "--timed--\n1|RUNNING|2|n|a|q|cpu=1|90000|110000||N/A|test",
            "",
        );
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
        let (running, _, _) = slurm::queue(
            "--timed--\n4|RUNNING|1|n|a|q|cpu=1|95000|96000||N/A|test",
            "",
        );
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

    #[test]
    fn rolling_windows_include_seen_events_and_keep_the_visit_badge() {
        let mut a = session(200000);
        let (live, _, _) = slurm::queue(
            "--timed--\n4|RUNNING|1|n|a|q|cpu=1|196000|199900||N/A|test",
            "",
        );
        let mut history = slurm::history(
            "1|FAILED|1|n|196400|1:0|gpu|110000|111000|1||/work|test
2|FAILED|1|n|178400|1:0|gpu|110000|111000|1||/work|test
3|FAILED|1|n|156800|1:0|gpu|110000|111000|1||/work|test
5|FAILED|1|n|113600|1:0|gpu|110000|111000|1||/work|test
6|FAILED|1|n|113599|1:0|gpu|110000|111000|1||/work|test",
            "",
        );
        a.update(&live, &history, None);
        assert!(a.events.is_empty());
        for (hours, failures) in [(1, 1), (6, 2), (12, 3), (24, 4)] {
            a.cycle_window(1);
            a.rebuild(&live, &history);
            assert_eq!(a.hours, Some(hours));
            assert_eq!(a.counts[&Failed], failures);
            assert_eq!(a.counts[&Started], 1);
            assert_eq!(a.counts.contains_key(&Submitted), hours > 1);
            assert_eq!(a.new_failures, 0);
            assert!(!a.events.iter().any(|e| e.late));
        }
        a.open_highlight();
        a.filter = Some(Failed);
        a.queue_at += 1;
        a.history_at += 1;
        history.extend(slurm::history(
            "7|FAILED|1|n|200001|1:0|gpu|110000|111000|1||/work|test",
            "",
        ));
        a.update(&live, &history, None);
        assert_eq!(a.new_failures, 1);
        assert_eq!(a.visible_events().len(), 4);
        a.cycle_window(1);
        a.rebuild(&live, &history);
        assert_eq!(a.hours, None);
        assert!(!a.highlights.opened);
        assert_eq!(a.since(), 200000);
        assert_eq!(a.filter, Some(Failed));
        assert_eq!(a.events.len(), 1);
        assert_eq!(a.events[0].id, "7");
        a.cycle_window(-1);
        assert_eq!(a.hours, Some(24));
        a.reset = true;
        a.update(&live, &history, None);
        assert_eq!(a.hours, None);
        assert_eq!(a.new_failures, 0);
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
