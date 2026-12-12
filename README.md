# SlurmLens

Browse active Slurm jobs and preview their logs over SSH.

Create `~/.config/slurmlens/config.toml`. If `XDG_CONFIG_HOME` is an absolute path,
use `$XDG_CONFIG_HOME/slurmlens/config.toml` instead.

```toml
host = "lab"          # SSH alias with non-interactive login
job_prefix = "test-"  # Optional job name filter
```

`SLURM_HOST` and `SLURM_JOB_PREFIX` override the corresponding settings.
An empty prefix shows all active jobs for the remote account.
You can skip the file if you set `SLURM_HOST`.

Run `cargo run`. Use ↑/↓ to select a job, `e` to switch between stdout and
stderr, `r` to refresh, and `q` to quit.
