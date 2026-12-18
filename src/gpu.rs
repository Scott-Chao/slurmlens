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
pub fn summarize(snapshot: &str) -> Option<Summary> {
    let mut partitions = BTreeMap::new();
    for line in snapshot.lines().filter(|line| !line.trim().is_empty()) {
        let state = field(line, "State");
        if state.is_empty() {
            return None;
        }
        if !field(line, "PartitionName").is_empty() {
            if state != "UP" {
                continue;
            }
            let exclusive = field(line, "OverSubscribe") == "EXCLUSIVE";
            partitions.insert(
                field(line, "PartitionName"),
                (exclusive, Capacity::default()),
            );
            continue;
        }
        if field(line, "NodeName").is_empty() {
            return None;
        }
        let cfg = field(line, "CfgTRES");
        if cfg.is_empty() {
            return None;
        }
        if !cfg.contains("gres/gpu") {
            continue;
        }
        let total = gpus(cfg)?;
        if total == 0 {
            continue;
        }
        let alloc = field(line, "AllocTRES");
        let free = if state == "IDLE" || state == "MIXED" {
            let allocated = if alloc.contains("gres/gpu") {
                gpus(alloc)?
            } else if alloc.split(',').any(|v| {
                v.strip_prefix("cpu=")
                    .is_some_and(|n| n.parse::<u64>().is_ok())
            }) || line.split_whitespace().any(|f| f == "AllocTRES=")
            {
                0
            } else {
                return None;
            };
            total.checked_sub(allocated)?
        } else {
            0
        };
        for name in field(line, "Partitions").split(',') {
            if let Some((exclusive, capacity)) = partitions.get_mut(name) {
                capacity.total += total;
                if state == "IDLE" || (state == "MIXED" && !*exclusive) {
                    capacity.free += free;
                }
            }
        }
    }
    Some(Summary {
        partitions: partitions
            .into_iter()
            .filter(|(_, (_, c))| c.total > 0)
            .map(|(name, (_, c))| (name.to_owned(), c))
            .collect(),
    })
}

#[test]
fn shared_nodes_and_typed_gpu_counts() {
    let data = "PartitionName=A State=UP OverSubscribe=EXCLUSIVE
PartitionName=B State=UP
PartitionName=C State=DOWN
NodeName=n1 State=MIXED Partitions=A,B CfgTRES=gres/gpu=4,gres/gpu:a=4 AllocTRES=gres/gpu:a=1
NodeName=n2 State=IDLE+DRAIN Partitions=B CfgTRES=gres/gpu:b=2
NodeName=n3 State=IDLE Partitions=C CfgTRES=gres/gpu=8 AllocTRES=";
    let summary = summarize(data).unwrap();
    assert_eq!(summary.partitions.len(), 2);
    assert_eq!(summary.partitions["A"].free, 0);
    assert_eq!(summary.partitions["B"], Capacity { free: 3, total: 6 });
}

#[test]
fn distinguish_empty_and_invalid_capacity() {
    assert!(summarize("").unwrap().partitions.is_empty());
    assert!(summarize("unexpected").is_none());
    let base = "PartitionName=A State=UP\nNodeName=n State=MIXED Partitions=A CfgTRES=gres/gpu=4";
    assert!(summarize(base).is_none());
    for value in ["", "cpu=2", "gres/gpu=0"] {
        assert_eq!(
            summarize(&format!("{base} AllocTRES={value}"))
                .unwrap()
                .partitions["A"]
                .free,
            4
        );
    }
    assert!(summarize(&format!("{base} AllocTRES=gres/gpu=x")).is_none());
}
