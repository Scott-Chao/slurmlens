//! Read-only Slurm commands, response parsing and SSH query lifetimes.

use std::{
    io::{self, Read},
    process::{Child, Command, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Fetch active jobs with the free-form job name last.
pub const QUEUE: &str = "squeue --me --array --noheader \
    --states=PENDING,CONFIGURING,RUNNING,COMPLETING,SUSPENDED,STOPPED,RESIZING,STAGE_OUT \
    --Format='JobID:0|,State:0|,TimeUsed:0|,ReasonList:0|,Name:0'";

/// One live queue row, identified by its full Slurm job ID.
pub struct Job {
    pub id: String,
    pub state: String,
    pub time: String,
    /// Node list for running jobs or the scheduler's reason for a pending job.
    pub node: String,
    pub name: String,
}

pub fn jobs(output: &str, prefix: &str) -> Vec<Job> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(5, '|').map(str::trim);
            let job = Job {
                id: fields.next()?.into(),
                state: fields.next()?.into(),
                time: fields.next()?.into(),
                node: fields.next()?.into(),
                name: fields.next()?.into(),
            };
            job.name.starts_with(prefix).then_some(job)
        })
        .collect()
}

/// Resolve the selected stream through the controller and read its tail.
pub fn log_command(id: &str, stderr: bool) -> io::Result<String> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_digit() || c == b'_' || c == b'+')
    {
        return Err(io::Error::other("Unsupported job ID"));
    }
    let field = if stderr { "StdErr" } else { "StdOut" };
    Ok(format!(
        r#"info=$(scontrol show job {id}) || exit 1
logfile=$(printf '%s\n' "$info" | sed -n 's/^[[:space:]]*{field}=//p')
case "$logfile" in
    ''|none|'(null)') echo '{field} path unavailable' >&2; exit 1 ;;
esac
tail -c 65536 -- "$logfile""#
    ))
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
    /// Spawn a command and start draining both pipes immediately. The event loop collects
    /// completion through [Query::poll].
    pub fn start(host: &str, command: &str) -> io::Result<Self> {
        let mut child = Command::new("ssh")
            .args(["-nT", "-oBatchMode=yes", "--", host, command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Self {
            stdout: drain(child.stdout.take().unwrap()),
            stderr: drain(child.stderr.take().unwrap()),
            ssh: Ssh(child),
            started: Instant::now(),
        })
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
    assert!(log_command("8_2", true).unwrap().contains("StdErr="));
    assert!(log_command("1; echo unexpected", false).is_err());
}
