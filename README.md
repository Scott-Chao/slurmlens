# SlurmLens

[![License: MIT](docs/badges/license.svg)](LICENSE)
[![Language: Rust](docs/badges/rust.svg)](Cargo.toml)
![Platform: Linux](docs/badges/linux.svg)
[![Cluster access: read-only](docs/badges/access.svg)](#why-slurmlens)
[![Demo: no cluster needed](docs/badges/demo.svg)](#try-it-offline)

**What changed in your experiments while you were away?**

SlurmLens is a read-only terminal dashboard for researchers running experiments
on Slurm. Open it after a night of runs to see what changed, decide what needs
a closer look, and get to the job record or log behind it.

![SlurmLens Activity in the offline demo: 12 failures with exit code 1:0, four timeouts and 96 completions for eval-retrieval.](docs/images/activity.png)

## Why SlurmLens?

`squeue` shows what is running or waiting now. `tail` shows what one job wrote.
When you return to a busy cluster, you still have to work out what changed
since you last looked, which failures share a symptom, and what to inspect first.

- **Start with what changed.** Activity compares against your last successful
  visit, within the history your site makes available. It groups repeated
  failures by job name, state and exit code so you can pick where to look.
- **Follow a summary to the evidence.** Open an individual job to inspect its
  full JobID, exit status, working directory and available logs. A Slurm
  `COMPLETED` state and a log that ends at 84 of 200 batches tell you different
  things. SlurmLens puts those records within reach; you decide what counts as
  a successful experiment.
- **Keep control of the cluster.** SlurmLens queries your login node through
  OpenSSH and reads logs on demand. No remote service, batch-script changes or
  agent integration are required. It never submits, cancels or reruns jobs,
  whether you launched them by hand or automated the submission.

## Try it offline

[Install a binary](#install) and run `slurmlens --demo`, or try it directly
from the source tree with a recent stable Rust toolchain:

```sh
cargo run --locked -- --demo
```

The demo uses synthetic data, skips SSH and configuration, and leaves
visit history untouched. Restart it to get the same snapshot.

1. **Activity** · Press `s` to select the 12 failures with exit code `1:0`.
   Press **Enter** to see the individual tasks.
2. **Jobs** · Press **Enter** again. Task `84231_107` failed because it
   couldn't find an embeddings shard. Press `d` to check the working
   directory and log paths.
3. **Resources** · Press **Tab**. The demo shows eight unallocated A100s,
   but the user has reached the GPU limit for the `normal` QoS. Press
   `q` to quit.

<details>
<summary>Jobs · Inspect stderr for a single array task</summary>

![Demo Jobs filtered to 84231_107, showing the exit code and a FileNotFoundError in evaluate.py.](docs/images/jobs.png)

</details>

<details>
<summary>Resources · Compare allocations, pending requests and quota usage</summary>

![Demo Resources showing 12 allocated GPUs, eight requested and the normal QoS GPU limit reached.](docs/images/resources.png)

</details>

## Install

### Linux binary

For x86-64 Linux with glibc 2.39 or newer (including Ubuntu 24.04 in WSL2), look for
the `.tar.gz` archive and `SHA256SUMS` in **GitHub Releases**. If no
matching build is available, [build from source](#from-source). Run these
commands in the download directory, substituting the release tag:

```sh
version=v0.1.0
name="slurmlens-$version-x86_64-unknown-linux-gnu"
sha256sum -c SHA256SUMS &&
  tar -xzf "$name.tar.gz" &&
  install -Dm755 "$name/slurmlens" "$HOME/.local/bin/slurmlens" &&
  "$HOME/.local/bin/slurmlens" --demo
```

Add `~/.local/bin` to your `PATH` to run `slurmlens` by name. The Linux
archive targets Ubuntu 24.04. If your system reports a missing glibc
version, build locally instead.

### From source

On Linux, including Linux inside WSL2, run this from the source tree:

```sh
cargo install --locked --path .
```

Make sure Cargo's binary directory (normally `~/.cargo/bin`) is on your
`PATH`. The demo has been checked on x86-64 Linux under WSL2. Native
Windows is not supported.

## Connect to a cluster

Use an SSH alias that can run commands without a password prompt. Replace
`lab` with your alias. Check that Slurm is available in a non-interactive
shell, then launch the dashboard:

```sh
ssh -o BatchMode=yes lab 'squeue --me'
SLURM_HOST=lab slurmlens
```

To save the alias, create `~/.config/slurmlens/config.toml`:

```toml
host = "lab"
# job_prefix = "eval-"  # Optional: show only jobs whose names start with eval-
```

The first successful queue and accounting queries establish a local
baseline. On later visits, **Activity** shows changes since the previous
opening, up to 24 hours back. Press **Shift+T** to see the last 24 hours
immediately. Use **Tab** to switch views, `r` to refresh and `q` to quit
from a top-level view.

**What you can see depends on your site.** The login node needs `squeue`
and `scontrol`. History uses `sacct`, and QoS discovery uses `sacctmgr`.
Slurm versions and permissions vary. Live jobs remain accessible without
accounting. SlurmLens [caches observed log paths](docs/usage.md#how-historical-log-paths-are-recovered)
locally for up to 24 hours after a job ends. Log previews still need a readable
remote file. Log contents stay out of the cache.

See the [user guide](docs/usage.md) for refresh settings, local state,
mouse and keyboard controls, log search and how to interpret resource limits.

## License

[MIT](LICENSE)
