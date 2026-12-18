//! Account associations and QoS limits are cached independently of live usage.

use crate::{gpu, refresh::Refresh};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

/// Request account associations and per-user QoS definitions separately so restricted limits
/// can be shown as unavailable.
// Resolve the local cluster before looking up associations in a shared SlurmDBD.
// Keep associations even when the site restricts access to QoS definitions.
pub const CATALOG: &str = r#"
user=$(id -un) || exit 1
cluster=$(scontrol show config | awk '$1=="ClusterName" {print $3; exit}')
[ -n "$cluster" ] || { echo "Cannot determine local cluster" >&2; exit 1; }
printf '%s|%s\n' "$cluster" "$user"
sacctmgr -nP show assoc where user="$user" cluster="$cluster" format=Account,Partition,DefaultQOS,QOS || exit 1
printf '%s\n' '--limits--'
sacctmgr -nP show qos format=Name,MaxTRESPU,MaxJobsPU,MaxSubmitPU || :
"#;

/// Session cache of the remote user's associations and visible QoS limits.
#[derive(Default)]
pub struct Catalog {
    pub cluster: String,
    pub user: String,
    pub accounts: Vec<Association>,
    pub limits: BTreeMap<String, Limits>,
}

/// Account access may be partition-specific. Keep the default QoS separate from the allowed
/// set.
pub struct Association {
    pub account: String,
    pub partition: String,
    pub default: String,
    pub qos: BTreeSet<String>,
}

/// Raw per-user Slurm fields. An empty value and an inaccessible definition have different
/// display meanings.
pub struct Limits {
    pub user: String,
    pub jobs: String,
    pub submit: String,
}

impl Catalog {
    /// Decode the identity and association rows before the limits marker. Keep valid
    /// associations when the optional limits query fails.
    pub fn parse(text: &str) -> Option<Self> {
        let (identity, rest) = text.split_once('\n')?;
        let (cluster, user) = identity.split_once('|')?;
        if cluster.is_empty() || user.is_empty() {
            return None;
        }
        let (assoc, limits) = rest.split_once("--limits--\n")?;
        let mut data = Catalog {
            cluster: cluster.into(),
            user: user.into(),
            ..Default::default()
        };
        for line in assoc.lines() {
            let [account, partition, default, list] = columns(line)?;
            let qos = list
                .split(',')
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .map(String::from)
                .collect();
            data.accounts.push(Association {
                account: account.into(),
                partition: partition.into(),
                default: default.into(),
                qos,
            });
        }
        for line in limits.lines() {
            if let Some([name, user, jobs, submit]) = columns(line) {
                data.limits.insert(
                    name.into(),
                    Limits {
                        user: user.into(),
                        jobs: jobs.into(),
                        submit: submit.into(),
                    },
                );
            }
        }
        Some(data)
    }
}

fn columns<const N: usize>(line: &str) -> Option<[&str; N]> {
    line.split('|')
        .map(str::trim)
        .collect::<Vec<_>>()
        .try_into()
        .ok()
}

/// Resource tab state. Queue usage, node capacity and account definitions have different update
/// schedules.
#[derive(Default)]
pub struct Resources {
    pub lookup: Refresh,
    pub catalog: Option<Catalog>,
    pub nodes: gpu::Overview,
    pub usage: Usage,
    pub offset: u16,
    pub bottom: u16,
    pub page: u16,
}

impl Resources {
    /// Stop periodic GPU queries while hidden. The one-time account lookup
    /// can finish in the background and stays cached for this session.
    pub fn leave(&mut self) {
        self.nodes.refresh.cancel();
    }

    /// Request current node data and fetch associations only while the catalog is missing.
    pub fn refresh(&mut self) {
        if self.catalog.is_none() {
            self.lookup.request(Duration::ZERO);
        }
        self.nodes.refresh.request(Duration::ZERO);
    }
}

/// Personal totals use the configured prefix. QoS limits apply across accounts and include jobs
/// outside that prefix.
#[derive(Default)]
pub struct Usage {
    pub allocated: Totals,
    pub pending: Totals,
    pub prefix: String,
    pub by_qos: BTreeMap<String, Totals>,
    /// False when queue fields or states prevent reliable per-user comparisons.
    pub complete: bool,
}

/// Resource sums with separate missing-value flags so partial observations can be distinguished
/// from measured zero.
#[derive(Default)]
pub struct Totals {
    pub jobs: u64,
    pub pending: u64,
    pub gpu: u64,
    pub cpu: u64,
    pub memory_mb: u64,
    pub missing_cpu: bool,
    pub missing_mem: bool,
    pub missing_gpu: bool,
}

/// Find an exact key in a comma-separated Slurm trackable resource (TRES) list.
pub fn resource<'a>(tres: &'a str, key: &str) -> Option<&'a str> {
    tres.split(',')
        .find_map(|item| item.strip_prefix(key)?.strip_prefix('='))
}

fn memory_mb(mem: &str) -> Option<u64> {
    let units = match mem.as_bytes().last()? {
        b'M' => 1,
        b'G' => 1024,
        b'T' => 1024 * 1024,
        _ => return mem.parse().ok(),
    };
    mem[..mem.len() - 1].parse::<u64>().ok()?.checked_mul(units)
}

impl Totals {
    fn add(&mut self, tres: &str) {
        self.jobs += 1;
        let cpu = resource(tres, "cpu").and_then(|v| v.parse::<u64>().ok());
        let mem = resource(tres, "mem").and_then(memory_mb);
        let gpu = gpu::gpus(tres);
        self.missing_cpu |= cpu.is_none();
        self.missing_mem |= mem.is_none();
        self.missing_gpu |= gpu.is_none() && (cpu.is_none() || tres.contains("gres/gpu"));
        self.cpu += cpu.unwrap_or_default();
        self.memory_mb += mem.unwrap_or_default();
        self.gpu += gpu.unwrap_or_default();
    }
}

impl Usage {
    /// Count pending requests separately from allocations. Include all user jobs when tracking
    /// QoS submission counts.
    pub fn record(&mut self, state: &str, name: &str, account: &str, qos: &str, tres: &str) {
        if qos.is_empty() || account.is_empty() {
            self.complete = false;
        }
        let pending = state == "PENDING";
        let selected = name.starts_with(&self.prefix);
        let qos = self.by_qos.entry(qos.into()).or_default();
        if pending {
            qos.pending += 1;
            if selected {
                self.pending.add(tres);
            }
        } else if matches!(state, "RUNNING" | "CONFIGURING" | "COMPLETING") {
            qos.add(tres);
            if selected {
                self.allocated.add(tres);
            }
        } else {
            self.complete = false;
        }
    }
}

impl Resources {
    /// Scroll the resource panels within the bounds computed during the last draw.
    pub fn key(&mut self, key: ratatui::crossterm::event::KeyCode, count: u16) {
        use ratatui::crossterm::event::KeyCode::*;
        self.offset = match key {
            Up | Char('k') => self.offset.saturating_sub(count),
            Down | Char('j') => self.offset.saturating_add(count),
            PageUp => self.offset.saturating_sub(self.page),
            PageDown => self.offset.saturating_add(self.page),
            Home => 0,
            End | Char('G') => self.bottom,
            _ => self.offset,
        }
        .min(self.bottom);
    }
}

#[test]
fn associations_are_cached_across_refresh_and_tab_changes() {
    let mut res = Resources::default();
    res.refresh();
    assert!(res.lookup.wait().is_some());
    res.lookup.cancel();
    res.catalog = Catalog::parse(
        "lab|user\na||normal|normal,debug\nb|gpu|short|normal,short\n--limits--\nnormal|cpu=8,gres/gpu=4|2|5\n",
    );
    res.refresh();
    res.leave();
    assert!(res.nodes.refresh.wait().is_none());
    res.refresh();
    assert!(res.lookup.wait().is_none() && res.nodes.refresh.wait().is_some());
    let catalog = res.catalog.unwrap();
    assert_eq!(catalog.accounts.len(), 2);
    assert_eq!(catalog.accounts[1].partition, "gpu");
    assert_eq!(catalog.accounts[0].default, "normal");
    assert_eq!(catalog.limits["normal"].submit, "5");
}

#[test]
fn associations_survive_restricted_qos_definitions() {
    let catalog = Catalog::parse("lab|user\na|||normal,debug\n--limits--\n").unwrap();
    assert_eq!(catalog.accounts[0].qos.len(), 2);
    assert!(catalog.limits.is_empty());
    assert!(Catalog::parse("lab|user\n").is_none());
}

#[test]
fn user_limits_include_other_accounts_and_prefixes() {
    let (jobs, usage, _) = crate::slurm::queue(
        "--timed--\n1|RUNNING|1|node|a|normal|cpu=8,mem=16G,gres/gpu=2,gres/gpu:a=2|1|2||N/A|test|a
2|RUNNING|1|node|b|normal|cpu=4,mem=1024M,gres/gpu:b=1|1|2||N/A|other
3_1|PENDING|0|Priority|a|normal|cpu=16,mem=32G,gres/gpu=4|1|2||N/A|test-pending",
        "test",
    );
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].name, "test|a");
    assert_eq!(usage.allocated.gpu, 2);
    assert_eq!(usage.pending.gpu, 4);
    let normal = &usage.by_qos["normal"];
    assert_eq!(
        (normal.gpu, normal.cpu, normal.memory_mb),
        (3, 12, 17 * 1024)
    );
    assert_eq!((normal.jobs, normal.pending), (2, 1));
}
