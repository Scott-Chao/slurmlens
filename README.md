# SlurmLens

Browse active Slurm jobs and the last 24 hours of history and preview their logs over SSH.

Create `~/.config/slurmlens/config.toml`. If `XDG_CONFIG_HOME` is an absolute path,
use `$XDG_CONFIG_HOME/slurmlens/config.toml` instead.

```toml
host = "lab"          # SSH alias with non-interactive login
job_prefix = "test-"  # Optional job name filter
refresh_interval = 15     # Queue refresh in seconds
log_refresh_interval = 5  # Selected log refresh in seconds
history_refresh_interval = 120  # Accounting refresh in seconds
```

`SLURM_HOST` and `SLURM_JOB_PREFIX` override the corresponding settings.
An empty prefix shows all jobs in this window for the remote account.
You can skip the file if you set `SLURM_HOST`.

The intervals above are the defaults. Set an interval to `0` to disable that timer.
The first load, selecting a job and manual refresh still work. Each timer
starts after its query finishes. On failure, the last successful snapshot
and its local time stay visible. Retries back off to 2×, 4× and 8× the interval.

SlurmLens reuses a private OpenSSH connection and closes it on exit.

Run `cargo run`. Use ↑/↓ to select a job, `e` to switch between stdout and
stderr, `r` to refresh, and `q` to quit.

Press Enter to expand the current 64 KiB snapshot. Scroll with ↑/↓, j/k or
PageUp/PageDown. Scrolling up freezes the displayed text while new snapshots
arrive. Press g to jump to the top, G to resume at the latest output, and
Esc or q to return to the same row.

Press d to switch the Logs panel to job details. Use ↑/↓ in the list to
compare jobs and PageUp/PageDown to scroll details. Press d or Esc to return
to logs. In the expanded reader, d preserves your reading position.

Details show requested GPUs, CPUs and memory for pending jobs and allocated
resources for running and historical jobs. A dash means the value is unknown.
The panel also shows the partition, timing, working directory and available
stdout and stderr paths.

Active jobs appear first. History loads separately and is sorted by end time.
ACCOUNTING means the selected job left the queue before its final state arrived.
Failed jobs open stderr by default. SlurmLens remembers resolved paths during
the session. Older jobs may have no log path available from the controller.

Press / to filter locally by job ID, name, state or node. Matching ignores
case. Enter applies the filter, Esc cancels editing, and Esc in the list
clears the applied filter.
