# SlurmLens user guide

[Back to the quick start](../README.md)

## Try it offline

Run `slurmlens --demo` (or `cargo run --locked -- --demo` from source). The **DEMO** dashboard
uses a reproducible snapshot without loading configuration, contacting SSH or
reading or writing visit records. Restart to restore the initial scenario.

- Press `s`, Enter, Enter to inspect a group of failures and read one task's
  stderr. Press `d` for details and Esc to step back.
- In Activity, press `r` then Home to see the delayed record for job `84190`.
  The simulation stays paused between actions. Shift+C resets the comparison in memory. Try Shift+T for 24h.
- In Jobs, search for `84231_` to see the array. Tab to Resources to inspect
  partition capacity and per-user QoS limits.

## Connect to a cluster

Create `~/.config/slurmlens/config.toml`. If `XDG_CONFIG_HOME` is an absolute path,
use `$XDG_CONFIG_HOME/slurmlens/config.toml` instead.

```toml
host = "lab"          # SSH alias with non-interactive login
job_prefix = "test-"  # Optional job name filter
refresh_interval = 15     # Queue refresh in seconds
log_refresh_interval = 5  # Selected log refresh in seconds
history_refresh_interval = 120  # Accounting refresh in seconds
show_gpu = false                # Set true to start in Resources
gpu_refresh_interval = 120      # Partition refresh while viewing Resources
```

`SLURM_HOST` and `SLURM_JOB_PREFIX` override the corresponding settings.
An empty prefix shows all jobs in this window for the remote account.
You can skip the file if you set `SLURM_HOST`.

The intervals above are the defaults. Set an interval to `0` to disable that timer.
The first load, selecting a job and manual refresh still work. Each timer
starts after its query finishes. On failure, the last successful snapshot
and its local time stay visible. Retries back off to 2×, 4× and 8× the interval.

SlurmLens reuses a private OpenSSH connection and closes it on exit.

Run `slurmlens` (or `cargo run --locked` from source). Tab and Shift+Tab cycle through Activity, Jobs and Resources.
Press r to refresh and q to quit from a top-level tab.

## Navigation

Click the top tabs or the shortcut labels along the bottom. In Activity, click
a time window or event filter, a highlight to expand it, or an event to open
its job. In Jobs, click a row to select it. Click stdout/stderr or Pretty/Raw
in the log header to switch streams or rendering modes.

The wheel scrolls the panel under the pointer. Lists and Resources move by a
page. Logs and details move by three lines. Scroll up in the preview to freeze
the log without changing jobs. Scroll back to the bottom or click PAUSED to
resume. This works inside tmux when it forwards mouse events. SlurmLens
releases mouse capture on exit.

Use `j` and `k` to move one row or type a count first, e.g. `5j` down five rows
or `12k` up twelve. Esc cancels a pending count. Digits in a filter or log
search remain ordinary text.

| Keys | Movement |
| --- | --- |
| `gg` / `G` or Home / End | Go to the top or bottom. In the expanded log, G resumes live output. |
| Ctrl+u / Ctrl+d | Half a page up or down |
| Ctrl+b / Ctrl+f | A full page up or down |
| Ctrl+y / Ctrl+e | Scroll one line up or down, keeping the selected row if visible |
| `H` / `M` / `L` | Select the first, middle or last visible row in a list |

A single `g` waits for the second key. Esc cancels it. Use Tab or Shift+Tab
to switch tabs. When details are open, paging and Ctrl scrolling target details.

## Activity

Activity opens first unless `show_gpu = true` selects Resources. The first
successful queue and accounting snapshots establish a baseline. Later launches
show events since the previous successful opening. Refreshes keep the current
comparison point fixed. Press **Shift+C** in Activity to refresh both sources
and start a new comparison. If a query fails the previous baseline stays in place.

- Press **t** to cycle through Since last visit, 1h, 6h, 12h and 24h.
  **Shift+T** cycles backwards, so it opens the last 24 hours directly
  from the default view. Both the event list and Highlights use the selected
  window. Switching windows keeps the event filter and saved visit intact.
  The red tab count always tracks failures since the previous visit.
  Shift+C returns to the default window after a successful reset.
- Use ←/→ or h/l to filter by event and ↑/↓ or j/k to select a row. Esc
  clears the event filter.
- Enter opens the corresponding job and its log preview. Press d for details.
  Esc from the job list returns to Activity and restores the previous Jobs filter.
- Submitted, Started, Completed, Failed and Cancelled count events. One job
  can contribute several rows. Estimated start times are excluded. The state
  column shows the latest known status. ACCOUNTING means the job left the
  queue and its outcome is still unknown.
- Event times use the login node's current UTC offset. Refresh clocks use
  local time. History is limited to the last 24 hours. Earlier baselines show
  partial coverage. Late accounting records retain their actual end time.
  Requeued jobs may have a new submit time. Only runs visible in the current
  Slurm queries can be tracked.

Visit records live in `$XDG_STATE_HOME/slurmlens/visits.toml` or
`~/.local/state/slurmlens/visits.toml`. Each SSH host, cluster, remote user
and job prefix has its own comparison point. Records contain job IDs, states
and times. Log contents stay out of this file. Deleting it resets visit history.
If storage is unavailable, Activity works within the current session.

### Highlights

Activity summarizes repeated events above the timeline. Each row covers at
least two distinct job IDs with the same name and event type in the current
comparison window. Failures also match by Slurm state and exit code. Timeouts
match by time limit as well. Matching names alone do not establish retries or
a shared experiment.

Press **s** to focus Highlights, ↑/↓ to select a group and Enter to list its
events. Enter on an event opens the job. Esc steps back through the views.
The summary shows up to three groups initially, with failures first. In All,
a grouped outcome takes precedence over submission and start summaries for
the same name. Use ←/→ to see those summaries separately. The event counts
and timeline still include individual events.

## Jobs

Use ↑/↓ to select a job, `e` to switch between stdout and
stderr, `r` to refresh, and `q` to quit.

Press `p` in the log preview or reader to toggle Pretty and Raw. Pretty preserves
ANSI colors, dims timestamps and highlights level labels, exceptions and progress.
It shows the last update of common single-line progress bars and expands tabs to
four spaces. Raw shows control characters as escapes, including overwritten
progress updates. Neither mode runs terminal commands. A snapshot can start
mid-sequence, so complex terminal layouts may not be reproduced exactly.

Pretty aligns consecutive flat JSON objects and simple Python dictionaries
with similar keys and numeric metrics into tables. Repeated columns stay visible,
missing values leave blank cells, and ordinary messages break the table.
Integers retain their digits. Floats display about five significant digits.
Press `p` for the original precision or to search the original field syntax.
Nested records and unsupported formats stay as text.

Table rows stay on one line. A header ending in `…+2` means two columns extend
past the right edge. Press Enter and use ←/→ to pan even when ordinary text
wraps. Press `G` to reset the horizontal position and follow new output.
Try job `84200` in the offline demo.

Press Enter to expand the current 64 KiB snapshot. Scroll with ↑/↓, j/k or
PageUp/PageDown. Scrolling up freezes the displayed text while new snapshots
arrive. Press gg to jump to the top, G to resume at the latest output, and
Esc or q to return to the same row.

Press d to switch the Logs panel to job details. Use ↑/↓ in the list to
compare jobs and PageUp/PageDown to scroll details. Press d or Esc to return
to logs. In the expanded reader, d preserves your reading position.

In the expanded reader, press `w` to toggle wrapping. With wrapping off, use
←/→ to pan horizontally. A clipped preview ends with an ellipsis.

Press `/` in the reader to freeze the displayed snapshot and search its visible
text, including lines outside the viewport. Matching is literal and case-sensitive.
Press Enter to finish typing, then `n` or `N` to cycle through matches. Esc closes
search and keeps the reading position. Press `G` to resume following the latest
snapshot. Search never downloads older output.

Details show requested GPUs, CPUs and memory for pending jobs and allocated
resources for running and historical jobs. A dash means the value is unknown.
The panel also shows the partition, timing, working directory and available
stdout and stderr paths.

Active jobs appear first. History loads separately and is sorted by end time.
ACCOUNTING means the selected job left the queue before its final state arrived.
Failed jobs open stderr by default.

### How historical log paths are recovered

On supported clusters the normal queue refresh collects stdout, stderr and
working directories for jobs matching your configured prefix, even on other
tabs. SlurmLens reads log **contents** only for the selected job. A controller
lookup can fill in missing paths or correct a missing or unreadable file path.
SlurmLens skips ambiguous filename substitutions, including `%j` when only an
array ID and task index are available.

A private `job_paths.toml` beside `visits.toml` stores paths and identifying
metadata. It never contains log text. A match requires the SSH host, cluster,
remote user, full job ID and submission time. Without these fields or writable
storage, paths are available only in memory. The offline demo skips this cache.

Records expire 24 hours after the job ends, or after its last recorded sighting
if the end time is unknown. While SlurmLens runs, unchanged jobs have their
last sighting checkpointed hourly. Expired records are pruned on refresh or
restart. Close all instances and delete `job_paths.toml` to clear the cache
without resetting Activity.

Jobs that finish between snapshots may have no known path once the controller
drops them. The cache cannot restore deleted files or locate separate training
logs written by the program.

Press / to filter locally by job ID, name, state, node or queue reason. Matching ignores
case. Enter applies the filter, Esc cancels editing, and Esc in the list
clears the applied filter.

## Resources

Use ↑/↓, j/k, PageUp/PageDown, Home and End to scroll.
Esc returns to Jobs. Your filter, selection and paused log stay in place.

- **My jobs** separates allocations from pending requests. It uses the configured
  job name prefix. The temporary / filter only affects Jobs.
- **GPUs by partition** shows unallocated GPUs over configured capacity in UP
  partitions. Longer bars indicate more free capacity. Only IDLE and eligible
  MIXED nodes contribute free GPUs. A node may appear in multiple partitions.
  Reservations and scheduling policies can still prevent a job from starting.
- **QoS** bars show the fraction of each configured per-user limit in use.
  Active counts active jobs and Submit includes pending jobs. The totals cover
  the remote login across all accounts and job prefixes. Amber indicates at
  least 80% and red indicates a reached limit. A dash means no generic limit
  was listed, a question mark means unavailable, and None marks a zero limit.
  When space permits, the Account column shows associations, with @partition
  for partition-specific entries and * for the default QoS. Association alone
  does not guarantee eligibility or capture every site or shared limit.

The first visit queries Slurm account associations and QoS definitions with
sacctmgr. Successful discovery is cached for this session. Restart to pick up
policy changes. Missing accounting access leaves the other panels usable.
Queue usage follows refresh_interval. Partition polling stops on leaving
Resources. Press r to refresh live data and retry failed account discovery.
