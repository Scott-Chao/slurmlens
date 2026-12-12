//! Estimate unallocated GPU capacity from partition membership and node state.

use crate::refresh::Refresh;
use std::collections::BTreeMap;

/// Fetch partitions before nodes so each node can be assigned to all known active partitions in
/// one pass.
pub const QUERY: &str = "scontrol -o show partition && scontrol -o show node";

/// Latest capacity snapshot and its independent refresh schedule.
#[derive(Default)]
pub struct Overview {
    pub refresh: Refresh,
    pub summary: Summary,
}

/// Configured GPUs and the unallocated subset on eligible nodes. Scheduling policies may
/// further restrict access.
#[derive(Default, Debug, PartialEq)]
pub struct Capacity {
    pub free: u64,
    pub total: u64,
}

/// Per-partition capacities. Shared nodes appear in each partition, so the rows cannot be
/// summed into a cluster total.
#[derive(Default)]
pub struct Summary {
    pub partitions: BTreeMap<String, Capacity>,
}

fn field<'a>(line: &'a str, name: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|f| f.strip_prefix(name)?.strip_prefix('='))
        .unwrap_or_default()
}

/// Prefer the aggregate GPU count. Adding typed counts to it would count
/// the same GPUs twice. Missing counts stay unknown, distinct from zero.
pub fn gpus(tres: &str) -> Option<u64> {
    let mut typed = None;
    for (key, value) in tres.split(',').filter_map(|item| item.split_once('=')) {
        if key == "gres/gpu" {
            return value.parse().ok();
        }
        if key.starts_with("gres/gpu:") {
            typed = Some(typed.unwrap_or(0u64).checked_add(value.parse().ok()?)?);
        }
    }
    typed
}

/// Include GPU partitions in the UP state. Count free capacity on idle nodes and on mixed nodes
/// only when the partition allows sharing.
pub fn summarize(snapshot: &str) -> Summary {
    let mut partitions = BTreeMap::new();
    for line in snapshot.lines() {
        let state = field(line, "State");
        if line.starts_with("PartitionName=") && state == "UP" {
            let exclusive = field(line, "OverSubscribe") == "EXCLUSIVE";
            partitions.insert(
                field(line, "PartitionName"),
                (exclusive, Capacity::default()),
            );
        }
        if !line.starts_with("NodeName=") {
            continue;
        }
        let total = gpus(field(line, "CfgTRES")).unwrap_or_default();
        if total == 0 {
            continue;
        }
        let free = total.saturating_sub(gpus(field(line, "AllocTRES")).unwrap_or_default());
        for name in field(line, "Partitions").split(',') {
            if let Some((exclusive, capacity)) = partitions.get_mut(name) {
                capacity.total += total;
                if state == "IDLE" || (state == "MIXED" && !*exclusive) {
                    capacity.free += free;
                }
            }
        }
    }
    Summary {
        partitions: partitions
            .into_iter()
            .filter(|(_, (_, c))| c.total > 0)
            .map(|(name, (_, c))| (name.to_owned(), c))
            .collect(),
    }
}

#[test]
fn shared_nodes_and_typed_gpu_counts() {
    let data = "PartitionName=A State=UP OverSubscribe=EXCLUSIVE
PartitionName=B State=UP
PartitionName=C State=DOWN
NodeName=n1 State=MIXED Partitions=A,B CfgTRES=gres/gpu=4,gres/gpu:a=4 AllocTRES=gres/gpu:a=1
NodeName=n2 State=IDLE+DRAIN Partitions=B CfgTRES=gres/gpu:b=2
NodeName=n3 State=IDLE Partitions=C CfgTRES=gres/gpu=8";
    let summary = summarize(data);
    assert_eq!(summary.partitions.len(), 2);
    assert_eq!(summary.partitions["A"].free, 0);
    assert_eq!(summary.partitions["B"], Capacity { free: 3, total: 6 });
}
