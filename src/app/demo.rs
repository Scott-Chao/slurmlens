//! Reproducible offline session. Feed synthetic Slurm rows through the normal parsers,
//! then reuse the same selection, filtering, summary and rendering code as a live session.

use super::{App, Tab};
use crate::{
    gpu,
    resources::Catalog,
    slurm::{self, Job},
    visits::{Active, Visit},
};
use std::fmt::Write;
use time::UtcOffset;

// 2026-12-12 09:00 UTC. A fixed clock keeps event order and time windows reproducible.
const NOW: i64 = 1_797_066_000;
const ONE_GPU: &str = "cpu=4,mem=16G,gres/gpu=1";
const TRAIN: &str = "cpu=32,mem=128G,gres/gpu=4";
const DELAYED: &str = "84190";

const CATALOG: &str = "atlas|researcher
vision||normal|normal,short
lab|h100|training|training
--limits--
normal|cpu=64,gres/gpu=8|12|160
short|cpu=16,gres/gpu=2|4|8
training|cpu=48,gres/gpu=8|2|4
";
const NODES: &str = "PartitionName=h100 State=UP
PartitionName=a100 State=UP
PartitionName=l40s State=UP
NodeName=h01 State=MIXED Partitions=h100 CfgTRES=gres/gpu=8 AllocTRES=gres/gpu=6
NodeName=a01 State=ALLOCATED Partitions=a100 CfgTRES=gres/gpu=8 AllocTRES=gres/gpu=8
NodeName=a02 State=IDLE Partitions=a100 CfgTRES=gres/gpu=8 AllocTRES=gres/gpu=0
NodeName=l01 State=MIXED Partitions=l40s CfgTRES=gres/gpu=8 AllocTRES=gres/gpu=1";

/// The array has 96 successful, 12 failed, 4 timed out, 8 running and 8 queued tasks.
fn snapshots() -> (String, String) {
    let mut queue = format!(
        "--timed--\n84200|RUNNING|02:40:00|h01|lab|training|{TRAIN}|{}|{}||N/A|train-encoder\n",
        NOW - 10800,
        NOW - 9600
    );
    let mut history = String::new();
    let submit = NOW - 7200;
    for i in 0..128 {
        let id = format!("84231_{i}");
        if i >= 112 {
            let status = if i < 120 {
                "RUNNING|00:00:30|a01"
            } else {
                "PENDING|00:00:00|QOSMaxGRESPerUser"
            };
            writeln!(
                queue,
                "{id}|{status}|vision|normal|{ONE_GPU}|{submit}|{}|84231|{i}|eval-retrieval",
                if i < 120 { NOW - 30 } else { 0 }
            )
            .unwrap();
            continue;
        }
        let (state, exit, elapsed, duration, end) = match i {
            0..=95 => ("COMPLETED", "0:0", "00:02:30", 150, NOW - 5400 + i * 48),
            96..=107 => ("FAILED", "1:0", "00:02:00", 120, NOW - 60 - (107 - i) * 30),
            _ => (
                "TIMEOUT",
                "0:0",
                "00:30:00",
                1800,
                NOW - 900 - (111 - i) * 45,
            ),
        };
        writeln!(
            history,
            "{id}|{state}|{elapsed}|a01|{end}|{exit}|a100|{submit}|{}|00:30:00|{ONE_GPU}|/demo/retrieval|eval-retrieval",
            end - duration
        )
        .unwrap();
    }
    writeln!(
        history,
        "84210|OUT_OF_MEMORY|00:05:00|a02|{}|0:9|a100|{}|{}|01:00:00|{ONE_GPU}|/demo/index|build-index",
        NOW - 4800,
        NOW - 6000,
        NOW - 5100
    )
    .unwrap();
    writeln!(
        history,
        "84025|CANCELLED|00:15:00|a02|{}|0:15|a100|{}|{}|01:00:00|{ONE_GPU}|/demo/index|index-smoke",
        NOW - 28800,
        NOW - 30000,
        NOW - 29700
    )
    .unwrap();
    // The 24-hour window reaches a record with no usable submit time.
    writeln!(
        history,
        "84012|COMPLETED|00:10:00|a02|{}|0:0|a100|Unknown|{}|01:00:00|{ONE_GPU}|/demo/index|prepare-data",
        NOW - 50000,
        NOW - 50600
    )
    .unwrap();
    (queue, history)
}

impl App {
    /// Seed a comparison with a visit four hours ago. One formerly running job is
    /// absent from both snapshots until a manual refresh delivers its final record.
    pub(crate) fn demo() -> Self {
        let mut app = App::default();
        let (queue, history) = snapshots();
        (app.live, app.resources.usage, _) = slurm::queue(&queue, "");
        for job in &mut app.live {
            job.queue_at = NOW;
        }
        app.recent = slurm::history_at(&history, "", UtcOffset::UTC);
        app.resources.catalog = Catalog::parse(CATALOG);
        app.resources.nodes.summary = gpu::summarize(NODES).unwrap();
        for source in [
            &mut app.queue,
            &mut app.history,
            &mut app.resources.lookup,
            &mut app.resources.nodes.refresh,
        ] {
            source.updated = "09:00:00".into();
        }
        app.activity.queue_at = NOW;
        app.activity.history_at = NOW;
        app.activity.offset = Some(UtcOffset::UTC);
        let mut prior = Visit {
            last_visit: NOW - 14400,
            ..Visit::default()
        };
        prior.ended.insert("84025".into(), NOW - 28800);
        prior.ended.insert("84012".into(), NOW - 50000);
        prior.active.insert(
            DELAYED.into(),
            Active {
                submit: NOW - 18000,
                start: NOW - 16200,
                state: "RUNNING".into(),
                missing_since: None,
            },
        );
        app.activity
            .update_with(&app.live, &app.recent, |_| Ok(Some(prior)));
        app.merge();
        app
    }

    /// Complete requests synchronously. No timers, SSH commands or visit files are
    /// needed, including when the user resets the comparison.
    pub(crate) fn tick_demo(&mut self) -> bool {
        let refresh = self.queue.pending();
        if refresh {
            self.queue.cancel();
            self.history.cancel();
            if !self.recent.iter().any(|j| j.id == DELAYED) {
                let row = format!(
                    "{DELAYED}|COMPLETED|04:29:50|a02|{}|0:0|a100|{}|{}|06:00:00|{ONE_GPU}|/demo/export|export-vectors",
                    NOW - 10,
                    NOW - 18000,
                    NOW - 16200
                );
                self.recent
                    .splice(0..0, slurm::history_at(&row, "", UtcOffset::UTC));
                self.merge();
            }
            self.activity
                .update_with(&self.live, &self.recent, |_| Ok(None));
        }
        self.resources.nodes.refresh.cancel();
        if self.tab != Tab::Jobs {
            return refresh;
        }
        let log = self.log.wait().is_some();
        let details = self
            .details
            .as_ref()
            .is_some_and(|v| v.refresh.wait().is_some());
        if !log && !details {
            return refresh;
        }
        self.log.cancel();
        let Some(job) = self.selected() else {
            return refresh;
        };
        let data = details_for(job);
        if log {
            match log_for(job, self.stderr) {
                Ok(text) => {
                    self.preview = text;
                    self.log.updated = "09:00:00".into();
                    self.log.error.clear();
                }
                Err(error) => self.log.error = error.into(),
            }
        }
        if let Some(view) = &mut self.details {
            view.refresh.cancel();
            view.refresh.updated = "09:00:00".into();
            view.data = data;
        }
        true
    }
}

/// Keep the controller fields consistent with the queue and accounting records.
fn details_for(job: &Job) -> slurm::Details {
    if job.state == "ACCOUNTING" {
        return Default::default();
    }
    let mut data = job.details.clone();
    if job.end.is_empty() {
        let training = job.id == "84200";
        data.partition = if training { "h100" } else { "a100" }.into();
        data.tres = if training { TRAIN } else { ONE_GPU }.into();
        data.limit = if training { "04:00:00" } else { "00:30:00" }.into();
        data.workdir = if training {
            "/demo/encoder"
        } else {
            "/demo/retrieval"
        }
        .into();
        data.submit = slurm::timestamp(job.submitted, UtcOffset::UTC);
        if job.started > 0 {
            data.start = slurm::timestamp(job.started, UtcOffset::UTC);
        }
    }
    data.stdout = format!("{}/{}.out", data.workdir, job.id);
    data.stderr = format!("{}/{}.err", data.workdir, job.id);
    data
}

fn log_for(job: &Job, stderr: bool) -> Result<String, &'static str> {
    if job.state == "ACCOUNTING" {
        return Err("Awaiting accounting · log path unavailable");
    }
    if stderr {
        let message = match job.state.as_str() {
            "FAILED" => {
                "Traceback (most recent call last):\n  File \"evaluate.py\", line 84, in load_shard\nFileNotFoundError: missing embeddings shard"
            }
            "OUT_OF_MEMORY" => "slurmstepd: error: Detected 1 oom_kill event",
            "TIMEOUT" => "slurmstepd: CANCELLED DUE TO TIME LIMIT",
            _ => return Ok(String::new()),
        };
        return Ok(format!("Job {} · stderr\n{message}", job.id));
    }
    let mut text = format!("Job {} · {}\n", job.id, job.name);
    if job.id == "84200" {
        for step in 1..=48 {
            writeln!(text,"08:{:02}:{:02} INFO  epoch 3/10  step {step:04}  loss={:.4}  lr=2.5e-5  grad_norm=0.231  memory=32145MB", 53+step/10,step%10*6, 0.56-step as f64*0.003).unwrap();
        }
        text.push_str("INFO 12-13 08:57:54  Switching to structured metrics\n");
        for step in 49..=64 {
            writeln!(
                text,
                r#"{{"event":"step","rank":0,"step":{step},"loss":{:.8},"lr":2.500005e-5,"grad_norm":0.231,"supervised_tokens_seen":{},"peak_gib":31.39}}"#,
                0.56 - step as f64 * 0.003, step * 65536
            ).unwrap();
        }
        text.push_str("[rank 0] \x1b[1mCheckpoint saved\x1b[0m  /demo/encoder/step-64.pt\nWARNING: validation cache is nearly full\nValidation: 20%|██        | 20/100\rValidation: 64%|██████▍   | 64/100 [00:32<00:18, 2.00it/s]");
        return Ok(text);
    }
    let count = match job.state.as_str() {
        "COMPLETED" => 100,
        "FAILED" => 4,
        _ => 64,
    };
    for i in 1..=count {
        writeln!(text, "[{}] {}   batch {i:03}/100", job.id, job.name).unwrap();
    }
    if job.state == "COMPLETED" {
        writeln!(
            text,
            "Saved results to {}/{}.json",
            job.details.workdir, job.id
        )
        .unwrap();
    }
    Ok(text)
}
