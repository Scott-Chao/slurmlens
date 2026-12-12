//! Read-only Slurm commands, response parsing and the shared SSH connection.

use std::{
    fs,
    io::{self, Read},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Try resource fields first. Mark the basic fallback for older Slurm installations.
pub const QUEUE: &str = r#"
queue() {
    squeue --me --array --noheader --states=PENDING,CONFIGURING,RUNNING,COMPLETING,SUSPENDED,STOPPED,RESIZING,STAGE_OUT --Format="$1"
}
base='JobID:0|,State:0|,TimeUsed:0|,ReasonList:0|,'
if data=$(queue "${base}Account:0|,QOS:0|,tres-alloc:0|,Name:0"); then
    printf '%s\n' "$data"
else
    echo '--jobs-only--'
    queue "${base}Name:0"
fi"#;

/// Fetch job allocations over the last day without individual job steps.
pub const HISTORY: &str = "SLURM_TIME_FORMAT=standard sacct --allocations --noheader --parsable2 \
    --starttime now-1days --format=JobID,State,Elapsed,NodeList,End,ExitCode,Partition,Submit,Start,Timelimit,AllocTRES,WorkDir,JobName";

/// One queue or accounting row. Keep the full Slurm ID, including array indices, when matching
/// snapshots and retrieving logs.
#[derive(Clone, Default)]
pub struct Job {
    pub id: String,
    pub state: String,
    pub time: String,
    /// Node list for running jobs or the scheduler's reason for a pending job.
    pub node: String,
    pub name: String,
    /// An empty end time distinguishes live and unresolved jobs from accounting results.
    pub end: String,
    pub exit: String,
    pub details: Details,
}

/// Additional fields from the controller or the accounting record retained after a job leaves
/// the controller.
#[derive(Clone, Default)]
pub struct Details {
    pub partition: String,
    pub submit: String,
    pub start: String,
    pub limit: String,
    pub controller_state: String,
    pub tres: String,
    pub workdir: String,
    pub stdout: String,
    pub stderr: String,
}

impl Details {
    /// Parse the job description returned by scontrol, including resource fields that vary
    /// across Slurm versions.
    pub fn controller(info: &str) -> Self {
        let field = |name: &str| {
            info.lines()
                .filter(|line| {
                    !matches!(
                        line.trim_start().split_once('='),
                        Some(("Command" | "WorkDir" | "StdOut" | "StdErr" | "Comment", _))
                    )
                })
                .flat_map(str::split_whitespace)
                .find_map(|item| item.strip_prefix(name)?.strip_prefix('='))
                .unwrap_or_default()
        };
        let path = |key: &str| {
            info.lines()
                .find_map(|line| line.trim_start().strip_prefix(key))
                .filter(|value| !matches!(*value, "(null)" | "none"))
                .unwrap_or_default()
                .to_owned()
        };
        let tres = if field("JobState") == "PENDING" {
            field("ReqTRES")
        } else {
            field("AllocTRES")
        };
        Self {
            controller_state: field("JobState").into(),
            partition: field("Partition").into(),
            submit: field("SubmitTime").into(),
            start: field("StartTime").into(),
            limit: field("TimeLimit").into(),
            // Slurm 21.08 reports a single TRES field.
            tres: if tres.is_empty() { field("TRES") } else { tres }.into(),
            workdir: path("WorkDir="),
            stdout: path("StdOut="),
            stderr: path("StdErr="),
        }
    }

    pub fn resource(&self, key: &str) -> &str {
        crate::resources::resource(&self.tres, key).unwrap_or_default()
    }
}

/// Decode the queue body after its timestamp. Return prefix-matching rows and usage counters
/// computed before filtering.
pub fn queue(output: &str, prefix: &str) -> (Vec<Job>, crate::resources::Usage) {
    let basic = output.starts_with("--jobs-only--\n");
    let mut usage = crate::resources::Usage {
        prefix: prefix.into(),
        complete: !basic,
        ..Default::default()
    };
    let jobs = output
        .lines()
        .filter(|line| !line.is_empty() && *line != "--jobs-only--")
        .filter_map(|line| {
            let mut fields = line.splitn(if basic { 5 } else { 8 }, '|').map(str::trim);
            let id = fields.next()?;
            let state = fields.next()?;
            let time = fields.next()?;
            let node = fields.next()?;
            let (account, qos, tres) = if basic {
                ("", "", "")
            } else {
                (fields.next()?, fields.next()?, fields.next()?)
            };
            let name = fields.next()?;
            // QoS user limits span accounts and jobs outside the configured name prefix.
            usage.record(state, name, account, qos, tres);
            name.starts_with(prefix).then(|| Job {
                id: id.into(),
                state: state.into(),
                time: time.into(),
                node: node.into(),
                name: name.into(),
                ..Default::default()
            })
        })
        .collect();
    (jobs, usage)
}

#[cfg(test)]
pub fn jobs(output: &str, prefix: &str) -> Vec<Job> {
    queue(&format!("--jobs-only--\n{output}"), prefix).0
}

impl Job {
    /// Classify terminal states consistently for Activity failures and default log selection.
    pub fn failed(&self) -> bool {
        matches!(
            self.state.as_str(),
            "FAILED" | "TIMEOUT" | "OUT_OF_MEMORY" | "NODE_FAIL" | "BOOT_FAIL" | "PREEMPTED"
        )
    }
}

pub fn history(output: &str, prefix: &str) -> Vec<Job> {
    let mut jobs: Vec<_> = output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(13, '|').map(str::trim);
            let job = Job {
                id: fields.next()?.into(),
                state: fields.next()?.split_whitespace().next()?.into(),
                time: fields.next()?.into(),
                node: fields.next()?.into(),
                end: fields.next()?.into(),
                exit: fields.next()?.into(),
                details: Details {
                    partition: fields.next()?.into(),
                    submit: fields.next()?.into(),
                    start: fields.next()?.into(),
                    limit: fields.next()?.into(),
                    tres: fields.next()?.into(),
                    workdir: fields.next()?.into(),
                    ..Details::default()
                },
                name: fields.next()?.into(),
            };
            (job.end.contains('T') && job.name.starts_with(prefix)).then_some(job)
        })
        .collect();
    jobs.sort_by(|a, b| b.end.cmp(&a.end));
    jobs
}

/// Validate the job ID before embedding it in a remote shell command.
pub fn detail_command(id: &str) -> io::Result<String> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_digit() || c == b'_' || c == b'+')
    {
        return Err(io::Error::other("Unsupported job ID"));
    }
    Ok(format!("scontrol show job {id}"))
}

/// Read up to 64 KiB from the chosen stream. The first query returns a path header and log
/// bytes together so later reads can bypass the controller.
pub fn log_command(id: &str, stderr: bool, cached: Option<&String>) -> io::Result<String> {
    if let Some(path) = cached {
        let quoted = path.replace('\'', "'\\''");
        return Ok(format!("tail -c 65536 -- '{quoted}'"));
    }
    let query = detail_command(id)?;
    let field = if stderr { "StdErr" } else { "StdOut" };
    Ok(format!(
        r#"info=$({query}) || exit 1
logfile=$(printf '%s\n' "$info" | sed -n 's/^[[:space:]]*{field}=//p')
case "$logfile" in
    ''|none|'(null)') echo '{field} path unavailable' >&2; exit 1 ;;
esac
printf 'path=%s\n' "$logfile"
tail -c 65536 -- "$logfile""#
    ))
}

/// Session-owned SSH control socket. Concurrent dashboard instances use separate directories
/// and close only their own master on drop.
pub struct Connection<'a> {
    host: &'a str,
    socket: PathBuf,
}

impl<'a> Connection<'a> {
    pub fn new(host: &'a str) -> io::Result<Self> {
        // A short, private path keeps concurrent instances and user sockets separate.
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = PathBuf::from(format!("/tmp/slurmlens-{}-{nonce}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self {
            host,
            socket: dir.join("control"),
        })
    }

    fn ssh(&self) -> Command {
        let mut ssh = Command::new("ssh");
        ssh.args(["-nT", "-oBatchMode=yes", "-S"]).arg(&self.socket);
        ssh
    }

    /// Spawn a command and start draining both pipes immediately. The event loop collects
    /// completion through [Query::poll].
    pub fn start(&self, command: &str) -> io::Result<Query> {
        let mut child = self
            .ssh()
            .args([
                "-oControlMaster=auto",
                "-oControlPersist=5m",
                "--",
                self.host,
                command,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Query {
            stdout: drain(child.stdout.take().unwrap()),
            stderr: drain(child.stderr.take().unwrap()),
            ssh: Ssh(child),
            started: Instant::now(),
        })
    }
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        if self.socket.exists() {
            let _ = self
                .ssh()
                .args(["-O", "exit", "--", self.host])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = fs::remove_file(&self.socket);
        }
        let _ = fs::remove_dir(self.socket.parent().unwrap());
    }
}

/// Own the local SSH child so cancellation also reaps the process.
struct Ssh(Child);

impl Drop for Ssh {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Drain both pipes concurrently so large responses cannot stall SSH.
fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<io::Result<String>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        text.retain(|c| c == '\n' || !c.is_control());
        Ok(text)
    })
}

/// One in-flight SSH command with independent pipe readers and a timeout measured from launch.
pub struct Query {
    ssh: Ssh,
    stdout: JoinHandle<io::Result<String>>,
    stderr: JoinHandle<io::Result<String>>,
    started: Instant,
}

impl Query {
    /// Leave unfinished work in the slot. Take it on completion or after 15 seconds, returning
    /// stdout on success or the first diagnostic on failure.
    pub fn poll(slot: &mut Option<Self>) -> Option<io::Result<String>> {
        let query = slot.as_mut()?;
        let status = query.ssh.0.try_wait();
        if matches!(status, Ok(None)) && query.started.elapsed() < Duration::from_secs(15) {
            return None;
        }
        let query = slot.take().unwrap();
        Some(match status {
            Ok(Some(status)) if status.success() => query.stdout.join().unwrap(),
            Ok(Some(status)) => {
                let error = query.stderr.join().unwrap().unwrap_or_default();
                Err(io::Error::other(
                    error
                        .lines()
                        .next()
                        .unwrap_or(&status.to_string())
                        .to_owned(),
                ))
            }
            Ok(None) => Err(io::Error::other("SSH timed out")),
            Err(error) => Err(error),
        })
    }
}

#[test]
fn filter_jobs_and_keep_array_ids() {
    let output = "7|RUNNING|0:20|n1|other\n8_2|PENDING|0:00|(Priority)|test-a|b\n";
    let jobs = jobs(output, "test-");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, "8_2");
    assert_eq!(jobs[0].name, "test-a|b");
}

#[test]
fn only_job_ids_enter_the_remote_command() {
    assert!(log_command("8_2", true, None).unwrap().contains("StdErr="));
    assert!(log_command("1; echo unexpected", false, None).is_err());
}

#[test]
fn history_uses_end_time_and_keeps_array_tasks() {
    let jobs = history(
        "1|RUNNING|0|n|Unknown|0:0|p|submit|start|limit||/tmp|test
2|CANCELLED by 1|1|n|2026-12-11T12:00:00|0:0|p|submit|start|limit||/tmp|test
3_4|FAILED|2|n|2026-12-11T14:00:00|1:0|p|submit|start|limit|cpu=4,gres/gpu=2|/work dir|test-a
4|FAILED|2|n|2026-12-11T14:00:00|1:0|p|submit|start|limit||/tmp|other",
        "test",
    );
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].id, "3_4");
    assert!(jobs[0].failed());
    assert_eq!(jobs[0].details.workdir, "/work dir");
    assert_eq!(jobs[0].details.resource("gres/gpu"), "2");
    assert_eq!(jobs[1].state, "CANCELLED");
}

#[test]
fn controller_preserves_paths_and_selects_resources_by_state() {
    let pending = Details::controller(
        "JobState=PENDING Reason=Priority
   Partition=lab
   RunTime=00:00:00 TimeLimit=01:00:00
   TRES=cpu=4,mem=16G,gres/gpu=0
   WorkDir=/work dir
   StdOut=/work dir/out.log
   StdErr=(null)",
    );
    assert_eq!(pending.partition, "lab");
    assert_eq!(pending.limit, "01:00:00");
    assert_eq!(pending.stdout, "/work dir/out.log");
    assert!(pending.stderr.is_empty());
    assert_eq!(crate::gpu::gpus(&pending.tres), Some(0));
    assert_eq!(crate::gpu::gpus("cpu=2"), None);
    for (state, count) in [("PENDING", 1), ("RUNNING", 3)] {
        let data = Details::controller(&format!(
            "JobState={state}\n ReqTRES=gres/gpu=1\n AllocTRES=gres/gpu:a=1,gres/gpu:b=2"
        ));
        assert_eq!(crate::gpu::gpus(&data.tres), Some(count));
    }
}
