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

/// Slurm 21.08 reports unsupported fields on stderr even when squeue exits
/// successfully. Only a diagnostic naming a path field warrants a downgrade.
pub const QUEUE: &str = r#"
date +%s
export SLURM_TIME_FORMAT=%s
fields='JobID:0|,State:0|,TimeUsed:0|,ReasonList:0|,Account:0|,QOS:0|,tres-alloc:0|,SubmitTime:0|,StartTime:0|,ArrayJobID:0|,ArrayTaskID:0|,'
queue() {
    data=$(squeue --me --array --noheader --states=PENDING,CONFIGURING,RUNNING,COMPLETING,SUSPENDED,STOPPED,RESIZING,STAGE_OUT --Format="${fields}${1}Name:0" 2>&1)
    status=$?
    first=${data%%'
'*}
    case "$first" in
        'squeue: error: Invalid job format specification: StdOut'|'squeue: error: Invalid job format specification: StdErr'|'squeue: error: Invalid job format specification: WorkDir') return 1 ;;
        'squeue: error:'*) echo "$first" >&2; exit 1 ;;
    esac
    if [ "$status" != 0 ]; then echo "$first" >&2; exit 1; fi
    printf '%s\n%s\n' "$2" "$data"
}
if [ -z "$skip_paths" ] && queue 'StdOut:0|:|,StdErr:0|:|,WorkDir:0|:|,' --paths--; then
    exit 0
fi
queue '' --timed--"#;

/// Prepend the remote user and cluster to accounting output until the visit scope is known.
pub const IDENTITY: &str = r#"
user=$(id -un)
cluster=$(scontrol show config | awk '$1=="ClusterName" {print $3; exit}')
printf '%s|%s\n' "$user" "$cluster"
"#;

/// Ask for allocations over the last day, excluding individual steps. The clock and UTC offset
/// precede the rows so local display does not depend on the workstation time zone.
pub const HISTORY: &str = "date '+%s|%z'\nSLURM_TIME_FORMAT=%s sacct --allocations --noheader --parsable2 \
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
    /// Unix seconds on the cluster clock. Zero denotes an unavailable timestamp.
    pub submitted: i64,
    /// Actual start in Unix seconds. Pending jobs can report a predicted start, which is
    /// ignored.
    pub started: i64,
    /// Unix seconds used for comparisons independently of the formatted end time.
    pub ended: i64,
    /// When this row was observed in the queue, including incomplete responses.
    pub queue_at: i64,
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

/// Only expand substitutions whose values are unambiguous in a queue row.
/// An array task's numeric %j cannot be derived from its displayed A_a ID.
fn queue_path(pattern: &str, id: &str, name: &str) -> String {
    if !pattern.starts_with('/') || pattern.contains(['\\', '\u{fffd}']) {
        return String::new();
    }
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let array = id.split_once('_').filter(|(a, i)| numeric(a) && numeric(i));
    let mut path = String::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            path.push(c);
            continue;
        }
        match chars.next() {
            Some('j') if numeric(id) => path.push_str(id),
            Some(token @ ('A' | 'a')) => {
                let Some((parent, task)) = array else {
                    return String::new();
                };
                path.push_str(if token == 'A' { parent } else { task });
            }
            Some('x') if !name.is_empty() && !name.contains(['/', '\u{fffd}']) => {
                path.push_str(name)
            }
            Some('%') => path.push('%'),
            _ => return String::new(),
        }
    }
    path
}

/// Both formats carry timestamps and explicit array task identity.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum QueueFormat {
    Timed,
    Paths,
}

pub struct QueueRows {
    pub jobs: Vec<Job>,
    pub usage: crate::resources::Usage,
    pub format: QueueFormat,
    pub malformed: usize,
}

fn job_id(value: &str) -> bool {
    value.starts_with(|c: char| c.is_ascii_digit())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'_' || b == b'+')
}

fn job_state(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
}

/// Decode queue rows independently. Resource usage spans accounts/jobs outside the name
/// prefix, so a malformed row affects coverage even if the other rows do not match it.
pub fn queue_rows(output: &str, prefix: &str) -> QueueRows {
    let (marker, rows) = output.split_once('\n').unwrap_or_default();
    let format = if marker == "--paths--" {
        QueueFormat::Paths
    } else {
        QueueFormat::Timed
    };
    let mut snapshot = QueueRows {
        jobs: Vec::new(),
        usage: crate::resources::Usage {
            prefix: prefix.into(),
            complete: true,
            ..Default::default()
        },
        format,
        malformed: 0,
    };
    if !matches!(marker, "--paths--" | "--timed--") {
        snapshot.malformed = 1;
        snapshot.usage.complete = false;
        return snapshot;
    }
    for line in rows.lines().filter(|line| !line.trim().is_empty()) {
        let row = (|| {
            let mut fields = line.splitn(12, '|').map(str::trim);
            let id = fields.next()?;
            let state = fields.next()?;
            let time = fields.next()?;
            let node = fields.next()?;
            let (account, qos, tres) = (fields.next()?, fields.next()?, fields.next()?);
            let submitted = epoch(fields.next()?);
            let start = epoch(fields.next()?);
            let started = if state == "PENDING" { 0 } else { start };
            // Slurm 21.08 can print the parent ID for every task under --Format.
            // Use the explicit index so the key matches sacct even for siblings.
            let parent = fields.next()?;
            let task = fields.next()?;
            let full_id;
            let id = if parent.parse::<u64>().is_ok() && task.parse::<u32>().is_ok() {
                full_id = format!("{parent}_{task}");
                full_id.as_str()
            } else {
                id
            };
            let tail = fields.next()?;
            let mut details = Details::default();
            let name = if format == QueueFormat::Paths {
                // Keep ordinary pipes and spaces in filenames and job names.
                let mut parts = tail.split("|:|");
                let out = parts.next()?;
                let err = parts.next()?;
                let dir = parts.next()?;
                let name = parts.next()?;
                if parts.next().is_some() {
                    return None;
                }
                let name = name.trim();
                details.stdout = queue_path(out, id, name);
                details.stderr = queue_path(err, id, name);
                if dir.starts_with('/') && !dir.contains('\u{fffd}') {
                    details.workdir = dir.into();
                }
                name
            } else {
                tail
            };
            if !job_id(id) || !job_state(state) || name.is_empty() {
                return None;
            }
            snapshot.usage.record(state, name, account, qos, tres);
            Some(name.starts_with(prefix).then(|| Job {
                id: id.into(),
                state: state.into(),
                time: time.into(),
                node: node.into(),
                name: name.into(),
                submitted,
                started,
                details,
                ..Default::default()
            }))
        })();
        match row {
            Some(job) => snapshot.jobs.extend(job),
            None => snapshot.malformed += 1,
        }
    }
    snapshot.usage.complete &= snapshot.malformed == 0;
    snapshot
}

/// The Demo uses the same parser with known complete fixtures.
pub fn queue(output: &str, prefix: &str) -> (Vec<Job>, crate::resources::Usage, QueueFormat) {
    let rows = queue_rows(output, prefix);
    (rows.jobs, rows.usage, rows.format)
}

#[cfg(test)]
pub fn jobs(output: &str, prefix: &str) -> Vec<Job> {
    let mut rows = String::from("--timed--\n");
    for line in output.lines() {
        let fourth = line.match_indices('|').nth(3).unwrap().0;
        let (head, name) = (&line[..fourth], &line[fourth + 1..]);
        rows.push_str(&format!("{head}|a|q||0|0||N/A|{name}\n"));
    }
    queue(&rows, prefix).0
}

impl Job {
    pub fn has_ended(&self) -> bool {
        self.ended > 0
    }
    pub fn is_pending(&self) -> bool {
        self.state == "PENDING"
    }

    /// Classify terminal states consistently for Activity failures and default log selection.
    pub fn failed(&self) -> bool {
        matches!(
            self.state.as_str(),
            "FAILED" | "TIMEOUT" | "OUT_OF_MEMORY" | "NODE_FAIL" | "BOOT_FAIL" | "PREEMPTED"
        )
    }
}

pub(crate) fn epoch(value: &str) -> i64 {
    value
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0 && time::OffsetDateTime::from_unix_timestamp(*n).is_ok())
        .unwrap_or_default()
}

/// Format an epoch using the login node's reported UTC offset.
pub fn timestamp(epoch: i64, offset: time::UtcOffset) -> String {
    let Ok(dt) = time::OffsetDateTime::from_unix_timestamp(epoch) else {
        return String::new();
    };
    let dt = dt.to_offset(offset);
    format!(
        "{}T{:02}:{:02}:{:02}",
        dt.date(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

#[cfg(test)]
pub fn history(output: &str, prefix: &str) -> Vec<Job> {
    history_at(output, prefix, time::UtcOffset::UTC)
}

/// The Demo uses the same parser with known complete fixtures.
pub fn history_at(output: &str, prefix: &str, offset: time::UtcOffset) -> Vec<Job> {
    history_rows(output, prefix, offset).0
}

fn accounting_time(value: &str, offset: time::UtcOffset) -> Option<i64> {
    let t = epoch(value);
    if t > 0 {
        return Some(t);
    }
    // Some sites return the default ISO local time even with SLURM_TIME_FORMAT.
    let (date, clock) = value.split_once('T')?;
    let (year, rest) = date.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    let (hour, rest) = clock.split_once(':')?;
    let (minute, second) = rest.split_once(':')?;
    let date = time::Date::from_calendar_date(
        year.parse().ok()?,
        time::Month::try_from(month.parse::<u8>().ok()?).ok()?,
        day.parse().ok()?,
    )
    .ok()?;
    let t = date
        .with_hms(
            hour.parse().ok()?,
            minute.parse().ok()?,
            second.parse().ok()?,
        )
        .ok()?
        .assume_offset(offset)
        .unix_timestamp();
    (t > 0).then_some(t)
}

/// Separate final records, valid nonterminal rows, and malformed input. A running job may
/// have an estimated End; that does not make it an accounting event.
pub fn history_rows(output: &str, prefix: &str, offset: time::UtcOffset) -> (Vec<Job>, usize) {
    let mut jobs = Vec::new();
    let mut malformed = 0;
    for line in output.lines().filter(|line| !line.trim().is_empty()) {
        let row = (|| {
            let mut fields = line.splitn(13, '|').map(str::trim);
            let id = fields.next()?;
            let state = fields
                .next()?
                .split_whitespace()
                .next()?
                .trim_end_matches('+');
            let mut job = Job {
                id: id.into(),
                state: state.into(),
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
                ..Job::default()
            };
            // Grouped pending arrays can have IDs like 42_[0-3%2]. Only
            // records used as history need an individually addressable ID.
            if job.name.is_empty() {
                return None;
            }
            if !job.name.starts_with(prefix) {
                return Some(None);
            }
            if matches!(
                state,
                "PENDING"
                    | "CONFIGURING"
                    | "RUNNING"
                    | "COMPLETING"
                    | "SUSPENDED"
                    | "STOPPED"
                    | "RESIZING"
                    | "STAGE_OUT"
                    | "SIGNALING"
                    | "REQUEUED"
                    | "REQUEUE_FED"
                    | "REQUEUE_HOLD"
                    | "RESV_DEL_HOLD"
            ) {
                return Some(None);
            }
            if !job_id(id) || !job_state(state) {
                return None;
            }
            let ended = accounting_time(&job.end, offset);
            let missing_end = matches!(
                job.end.as_str(),
                "" | "0" | "Unknown" | "N/A" | "None" | "(null)"
            );
            if ended.is_none() && !missing_end {
                return None;
            }
            let Some(ended) = ended else {
                // Known terminal states need a usable End. Unknown states with no End
                // can be other nonterminal states on different Slurm versions.
                return if job.failed()
                    || matches!(state, "CANCELLED" | "COMPLETED" | "DEADLINE" | "REVOKED")
                {
                    None
                } else {
                    Some(None)
                };
            };
            let convert = |s: &mut String| {
                let t = accounting_time(s, offset).unwrap_or_default();
                if t > 0 {
                    *s = timestamp(t, offset);
                }
                t
            };
            job.submitted = convert(&mut job.details.submit);
            job.started = convert(&mut job.details.start);
            job.ended = ended;
            job.end = timestamp(ended, offset);
            Some(Some(job))
        })();
        match row {
            Some(job) => jobs.extend(job),
            None => malformed += 1,
        }
    }
    jobs.sort_by_key(|job| std::cmp::Reverse(job.ended));
    (jobs, malformed)
}

/// Validate the job ID before embedding it in a remote shell command.
pub fn detail_command(id: &str, exact_run: Option<&Job>) -> io::Result<String> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_digit() || c == b'_' || c == b'+')
    {
        return Err(io::Error::other("Unsupported job ID"));
    }
    let Some(job) = exact_run else {
        return Ok(format!("scontrol show job {id}"));
    };
    if job.id != id || job.submitted <= 0 || job.ended <= 0 || !job_state(&job.state) {
        return Err(io::Error::other("Historical job identity unavailable"));
    }

    // Verify the same controller response that supplies details or a log path.
    // scontrol can return a new run under the same ID between queue refreshes.
    Ok(format!(
        r#"record=$(SLURM_TIME_FORMAT=%s scontrol show job {id}) || exit 1
if ! printf '%s\n' "$record" | awk '
    $1 ~ /^JobId=/ {{ jobs++ }}
    $1 ~ /^JobState=/ {{ states++; state = $1 }}
    $1 ~ /^SubmitTime=/ {{ submits++; submit = $1 }}
    $1 ~ /^StartTime=/ {{
        starts++; start = $1
        for (i = 2; i <= NF; i++)
            if ($i ~ /^EndTime=/) {{ ends++; end = $i }}
    }}
    END {{
        if ({started} == 0 && start ~ /^StartTime=(Unknown|None|N\/A|\(null\))$/)
            start = "StartTime=0"
        exit !(jobs == 1 && states == 1 && submits == 1 && starts == 1 && ends == 1 &&
               state == "JobState={state}" && submit == "SubmitTime={submitted}" &&
               start == "StartTime={started}" && end == "EndTime={ended}")
    }}'
then
    echo 'Controller record does not match the historical run' >&2
    exit 1
fi
printf '%s\n' "$record""#,
        submitted = job.submitted,
        started = job.started,
        ended = job.ended,
        state = job.state,
    ))
}

/// Always frame the response: cache contents may change while SSH is in flight.
/// A missing or unreadable cached file gets one controller lookup in the same SSH call.
pub fn log_command(
    id: &str,
    stderr: bool,
    cached: Option<&str>,
    exact_run: Option<&Job>,
) -> io::Result<String> {
    let query = detail_command(id, exact_run)?;
    let lookup = if exact_run.is_some() {
        format!("info=$({query}) || exit 1")
    } else {
        format!(
            r#"if [ -n "$cached" ]; then
    info=$({query} 2>/dev/null) || {{ echo 'Cached log missing or unreadable · controller unavailable' >&2; exit 1; }}
else
    info=$({query}) || exit 1
fi"#
        )
    };
    let field = if stderr { "StdErr" } else { "StdOut" };
    let cached = cached.unwrap_or_default().replace('\'', "'\\''");
    Ok(format!(
        r#"cached='{cached}'
if [ -f "$cached" ] && [ -r "$cached" ]; then
    printf 'cached\n'
    exec tail -c 65536 -- "$cached"
fi
{lookup}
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
        self.spawn(command, false)
    }

    /// Preserve control bytes only for the log renderer. Diagnostics and metadata
    /// continue to use the ordinary text-only transport.
    pub fn start_log(&self, command: &str) -> io::Result<Query> {
        self.spawn(command, true)
    }

    fn spawn(&self, command: &str, log: bool) -> io::Result<Query> {
        let mut ssh = self.ssh();
        ssh.args([
            "-oControlMaster=auto",
            "-oControlPersist=5m",
            "--",
            self.host,
            command,
        ]);
        Query::spawn(ssh, log)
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
fn drain(mut pipe: impl Read + Send + 'static, log: bool) -> JoinHandle<io::Result<String>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if !log {
            text.retain(|c| c == '\n' || !c.is_control());
        }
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
    fn spawn(mut command: Command, log: bool) -> io::Result<Self> {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Self {
            stdout: drain(child.stdout.take().unwrap(), log),
            stderr: drain(child.stderr.take().unwrap(), false),
            ssh: Ssh(child),
            started: Instant::now(),
        })
    }

    #[cfg(test)]
    pub fn local(command: Command) -> io::Result<Self> {
        Self::spawn(command, true)
    }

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
    assert!(
        log_command("8_2", true, None, None)
            .unwrap()
            .contains("StdErr=")
    );
    assert!(log_command("1; echo unexpected", false, None, None).is_err());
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

#[test]
fn queue_paths_keep_names_and_expand_only_known_fields() {
    let output = "--paths--\n123|RUNNING|1|n|a|q||100|110|123|N/A|/my logs/%x-%j.out|:|/err/%%-%j|:|/work dir|:|name|extra\n42|PENDING|0|Priority|a|q||99|123|42|9|/out/%A_%a|:|/err/%j|:|/work|:|array";
    let mixed = queue_rows(&format!("{output}|:|extra"), "");
    assert_eq!((mixed.jobs.len(), mixed.malformed), (1, 1));
    let (rows, _, format) = queue(output, "");
    assert!(format == QueueFormat::Paths);
    assert_eq!(rows[0].details.stdout, "/my logs/name|extra-123.out");
    assert_eq!(rows[0].details.stderr, "/err/%-123");
    assert_eq!(rows[0].details.workdir, "/work dir");
    assert_eq!(rows[1].id, "42_9");
    assert_eq!(rows[1].details.stdout, "/out/42_9");
    assert!(rows[1].details.stderr.is_empty());
    assert_eq!(rows[1].started, 0);
    assert_eq!(queue(output, "array").0.len(), 1);
    for pattern in ["none", "relative", "/log/%t", "/%04j", "/log/%"] {
        assert!(queue_path(pattern, "1", "job").is_empty());
    }
}

#[test]
fn historical_details_and_log_fallback_require_the_same_controller_run() {
    let job = &history("42_9|FAILED|1|n|130|1:0|p|100|110|1||/work|trial", "")[0];
    let details = detail_command(&job.id, Some(job)).unwrap();
    let log = log_command(&job.id, false, Some("/missing/task.log"), Some(job)).unwrap();
    let run = |command: &str, record: &str| {
        Command::new("sh")
            .arg("-c")
            .arg(format!(
                "scontrol() {{ printf '%s\\n' \"$RECORD\"; }}\n\
                 tail() {{ printf 'read %s\\n' \"$4\"; }}\n{command}"
            ))
            .env("RECORD", record)
            .output()
            .unwrap()
    };

    let matching = "JobId=123 JobName=trial
   JobState=FAILED Reason=NonZeroExitCode
   SubmitTime=100 EligibleTime=100
   StartTime=110 EndTime=130 Deadline=N/A
   StdOut=/work/original.log";
    let out = run(&details, matching);
    assert!(out.status.success());
    assert_eq!(
        Details::controller(&String::from_utf8(out.stdout).unwrap()).stdout,
        "/work/original.log"
    );
    let out = run(&log, matching);
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        b"path=/work/original.log\nread /work/original.log\n"
    );

    for (field, replacement) in [
        ("SubmitTime=100", "SubmitTime=131"),
        ("StartTime=110", "StartTime=132"),
        ("EndTime=130", "EndTime=150"),
        ("JobState=FAILED", "JobState=RUNNING"),
        ("StartTime=110 EndTime=130", "StartTime=110"),
        ("JobId=123", "JobId=123\nJobId=124"),
    ] {
        let reused = matching
            .replace(field, replacement)
            .replace("/work/original.log", "/work/different-run.log");
        for command in [&details, &log] {
            let out = run(command, &reused);
            assert!(!out.status.success(), "{reused}");
            assert!(out.stdout.is_empty());
            assert!(
                String::from_utf8(out.stderr)
                    .unwrap()
                    .contains("historical run")
            );
        }
    }
}

#[test]
fn cached_log_reads_quote_paths_and_retry_missing_files_once() {
    let path = std::env::temp_dir().join(format!("lens-{}-' test.log", std::process::id()));
    fs::write(&path, "path=/not-a-header\nbody").unwrap();
    let path = path.to_str().unwrap();
    let run = |cached| {
        Command::new("sh")
            .arg("-c")
            .arg(format!(
                "scontrol() {{ echo lookup >&2; printf 'StdOut=%s\\n' \"$ACTUAL\"; }}\n{}",
                log_command("42_9", false, Some(cached), None).unwrap()
            ))
            .env("ACTUAL", path)
            .output()
            .unwrap()
    };
    let out = run(path);
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(out.stdout, b"cached\npath=/not-a-header\nbody");
    let out = run("/missing/task.log");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("path={path}\npath=/not-a-header\nbody")
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn queue_coverage_distinguishes_valid_empty_and_mixed_rows() {
    for empty in ["--paths--\n\n", "--timed--\n"] {
        let rows = queue_rows(empty, "");
        assert!(rows.jobs.is_empty());
        assert_eq!(rows.malformed, 0);
    }
    let mixed = "--timed--\n7|RUNNING|0:20|n1|lab|q|cpu=2|1|2|7|N/A|one\n8|PENDING|0:00";
    let rows = queue_rows(mixed, "unused-prefix");
    assert!(rows.jobs.is_empty());
    assert_eq!(rows.usage.by_qos["q"].jobs, 1);
    assert!(!rows.usage.complete);
    assert_eq!(rows.malformed, 1);
}

#[test]
fn accounting_keeps_finished_rows_separate_from_nonterminal_and_truncated_rows() {
    let body = "1|RUNNING|2|n|105000|0:0|p|90000|91000|1||/work|one\n\
        2|PENDING|0||Unknown|0:0|p|92000|Unknown|1||/work|two\n\
        3|FAILED|1|n|103000|1:0|p|90000|91000|1||/work|three\n\
        4|CANCELLED by 100|1|n|2026-12-11T12:00:00|0:0|p|90000|91000|1||/work|four\n\
        5|FAILED|1|n|Invalid|1:0|p|94000|95000|1||/work|five\n\
        7|RUNNING|0\n";
    let (rows, malformed) = history_rows(body, "", time::UtcOffset::UTC);
    assert_eq!(
        rows.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(),
        ["4", "3"]
    );
    assert_eq!(malformed, 2);
    let (rows, malformed) = history_rows("\n", "", time::UtcOffset::UTC);
    assert!(rows.is_empty());
    assert_eq!(malformed, 0);
}

pub fn log_response(text: &str) -> io::Result<(Option<&str>, &str)> {
    match text.split_once('\n') {
        Some(("cached", body)) => Ok((None, body)),
        Some((header, body)) if header.starts_with("path=/") => Ok((Some(&header[5..]), body)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid log header",
        )),
    }
}

#[test]
fn log_headers_preserve_body() {
    assert_eq!(
        log_response("cached\npath=/body").unwrap(),
        (None, "path=/body")
    );
    assert_eq!(log_response("path=/log\n").unwrap(), (Some("/log"), ""));
    for bad in ["cached", "unknown\ntext", "path=\n"] {
        assert!(log_response(bad).is_err());
    }
}

#[test]
fn history_validates_task_ids_only_for_relevant_records() {
    let pending = "42_[0-1%2]|PENDING|0||Unknown|0:0|p|99|Unknown|1|||train";
    let done = "42_2|COMPLETED|1|n|101|0:0|p|99|100|1|||train";
    let parse = |body: &str, prefix| history_rows(body, prefix, time::UtcOffset::UTC);
    for prefix in ["", "train"] {
        let (rows, bad) = parse(&format!("{pending}\n{done}"), prefix);
        assert_eq!(bad, 0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "42_2");
    }
    let invalid = done.replace("42_2", "42_[0-1]");
    assert_eq!(parse(&invalid, "other").1, 0);
    assert_eq!(parse(&invalid, "train").1, 1);
    assert_eq!(parse("42|PENDING", "other").1, 1);
}

#[test]
fn only_unsupported_path_fields_enable_the_timed_queue() {
    let run = |diagnostic: &str, status: &str| {
        Command::new("sh")
            .arg("-c")
            .arg(format!(
                r#"
squeue() {{
    case "$*" in
        *StdOut*) echo "squeue: error: $DIAG" >&2; return "$STATUS" ;;
        *) echo '42|RUNNING|1|n|a|q|cpu=1|99|100|42|7|train' ;;
    esac
}}
{QUEUE}"#
            ))
            .env("DIAG", diagnostic)
            .env("STATUS", status)
            .output()
            .unwrap()
    };
    for field in ["StdOut", "StdErr", "WorkDir"] {
        let output = run(&format!("Invalid job format specification: {field}"), "0");
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        let rows = queue_rows(text.split_once('\n').unwrap().1, "");
        assert!(rows.format == QueueFormat::Timed);
        assert_eq!(rows.jobs[0].id, "42_7");
        assert_eq!(rows.jobs[0].submitted, 99);
    }
    for msg in [
        "Permission denied",
        "Connection refused",
        "Invalid job format specification: ArrayTaskID",
    ] {
        let output = run(msg, "1");
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr).unwrap().contains(msg));
    }
    assert_eq!(queue_rows("", "").malformed, 1);
}
