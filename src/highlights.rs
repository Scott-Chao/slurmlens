//! Group related events for display while keeping links back to individual jobs.

use crate::activity::{Event, Kind};
use ratatui::widgets::TableState;
use std::collections::{BTreeMap, BTreeSet};

/// Group events by name and kind. Failure state, exit code and timeout limit separate distinct
/// failure patterns.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub name: String,
    pub kind: Kind,
    pub state: String,
    pub exit: String,
    pub limit: String,
}

/// A repeated change across distinct job IDs. Matching names alone do not establish a retry
/// relationship.
pub struct Group {
    pub key: Key,
    pub first: i64,
    pub last: i64,
    // Positions in the time-sorted event list, newest first.
    pub members: Vec<usize>,
}

/// Selection and focus for the summary table and the event list opened from it.
#[derive(Default)]
pub struct Highlights {
    pub groups: Vec<Group>,
    pub table: TableState,
    /// Keyboard navigation currently moves between groups.
    pub focused: bool,
    /// The event table is restricted to the selected group's members.
    pub opened: bool,
}

impl Highlights {
    pub fn selected(&self) -> Option<&Group> {
        self.groups.get(self.table.selected()?)
    }

    /// Recompute member indices after sorting or filtering events. Preserve the selected group
    /// by key because its row number can change.
    pub fn rebuild(&mut self, events: &[Event]) {
        let previous = self.selected().map(|g| g.key.clone());
        let mut groups: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
        for (index, event) in events.iter().enumerate() {
            if event.name.is_empty() || event.kind == Kind::Accounting {
                continue;
            }
            let failed = event.kind == Kind::Failed;
            let key = Key {
                name: event.name.clone(),
                kind: event.kind,
                state: if failed {
                    event.state.clone()
                } else {
                    String::new()
                },
                exit: event.exit.clone(),
                limit: event.limit.clone(),
            };
            groups.entry(key).or_default().push(index);
        }
        // A job can have several event types. Keep outcomes prominent in All.
        let mut rows = Vec::new();
        for (key, members) in groups {
            if members.len() < 2 {
                continue;
            }
            let first_id = &events[members[0]].id;
            if members.iter().all(|&i| &events[i].id == first_id) {
                continue;
            }
            rows.push(Group {
                key,
                first: events[*members.last().unwrap()].at,
                last: events[members[0]].at,
                members,
            });
        }
        let outcomes: BTreeSet<_> = rows
            .iter()
            .filter(|g| matches!(g.key.kind, Kind::Failed | Kind::Completed | Kind::Cancelled))
            .map(|g| g.key.name.clone())
            .collect();
        rows.retain(|g| {
            !matches!(g.key.kind, Kind::Submitted | Kind::Started)
                || !outcomes.contains(&g.key.name)
        });
        rows.sort_by_key(|g| {
            let rank = match g.key.kind {
                Kind::Failed => 0,
                Kind::Cancelled => 1,
                Kind::Completed => 2,
                Kind::Started => 3,
                Kind::Submitted => 4,
                Kind::Accounting => 5,
            };
            (rank, std::cmp::Reverse(g.last))
        });
        let index = previous.and_then(|key| rows.iter().position(|g| g.key == key));
        if index.is_none() {
            self.opened = false;
        }
        if rows.is_empty() {
            self.focused = false;
        }
        self.table
            .select((!rows.is_empty()).then_some(index.unwrap_or(0)));
        self.groups = rows;
    }
}

#[test]
fn separate_failure_causes_and_ignore_singletons() {
    use crate::{activity::Activity, slurm};
    let mut a = Activity::default();
    a.queue_at = 100000;
    a.history_at = 100000;
    a.update(&[], &[], None);
    a.history_at += 1000;
    let jobs = slurm::history(
        "1|FAILED|1|n|100111|1:0|p|90000|91000|1||/work|test
2|FAILED|1|n|100112|2:0|p|90000|91000|1||/work|test
3|OUT_OF_MEMORY|1|n|100113|1:0|p|90000|91000|1||/work|test
4|TIMEOUT|1|n|100114|1:0|p|90000|91000|1||/work|test
5|TIMEOUT|1|n|100115|1:0|p|90000|91000|2||/work|test
6|TIMEOUT|1|n|100116|1:0|p|90000|91000|2||/work|test
7|TIMEOUT|1|n|100117|1:0|p|90000|91000|2||/work|other",
        "",
    );
    a.update(&[], &jobs, None);
    assert_eq!(a.counts[&Kind::Failed], 7);
    assert_eq!(a.highlights.groups.len(), 1);
    let g = a.highlights.selected().unwrap();
    assert_eq!((g.first, g.last), (100115, 100116));
    a.open_highlight();
    assert_eq!(
        a.visible_events()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        ["6", "5"]
    );
    a.update(&[], &jobs[1..2], None);
    assert!(a.highlights.groups.is_empty() && !a.highlights.opened);
}
