# SlurmLens v0.2.0

## Navigation

Use Tab and Shift+Tab to switch views. A single `g` no longer switches tabs.
Digits count movements, so
`12j` moves down twelve rows. Press `gg` to jump to the top or `G` to
reach the bottom and resume following an expanded log. Esc cancels a count
or a pending `g`.

Scroll the panel under the pointer. Scrolling up pauses the log preview
while the rest of the dashboard continues to refresh.

## Logs and historical jobs

- Pretty mode displays consecutive numeric JSON records and simple Python
  dictionaries as tables. Try job `84200` in the demo. Press Enter and pan
  with the arrow keys, or press `p` for raw values at their original precision.
- Mixed logs recognize worker and launcher timestamps.
- SlurmLens remembers log paths and job identifiers in a private local
  `job_paths.toml` file. This lets you reopen available logs after jobs leave
  the queue. The cache excludes log contents. Entries expire 24 hours after
  completion or, when the end time is unknown, the last sighting.

## Fixes

- Opening a finished job from Activity selects the matching job record.
- Refreshing or switching streams keeps the expanded log reader open.
- Invalid Slurm responses no longer count as successful snapshot refreshes.
