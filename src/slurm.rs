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
    assert!(log_command("8_2", true).unwrap().contains("StdErr="));
    assert!(log_command("1; echo unexpected", false).is_err());
}
