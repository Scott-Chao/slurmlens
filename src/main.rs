//! Dashboard state, keyboard input and the terminal event loop.

mod activity;
mod activity_ui;
mod config;
mod gpu;
mod highlights;
mod refresh;
mod resource_ui;
mod resources;
mod slurm;
mod theme;
mod ui;
mod visits;

use config::Config;
use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    widgets::TableState,
};
use refresh::Refresh;
use slurm::{Connection, Job};
use std::{
    collections::{HashMap, HashSet},
    io,
    time::Duration,
};

/// Expanded log viewport. Scrolling away from the end freezes the displayed snapshot while
/// newer output continues to arrive.
#[derive(Default)]
struct Reader {
    page: usize,
    bottom: usize,
    // Keep the actual snapshot while reading, even if the remote tail rotates.
    paused: Option<(usize, String)>,
}

impl Reader {
    /// Move by lines or pages. Reaching the bottom resumes following the newest snapshot.
    fn scroll(&mut self, key: KeyCode, latest: &str) {
        let offset = self
            .paused
            .as_ref()
            .map_or(self.bottom, |(top, _)| (*top).min(self.bottom));
        let top = match key {
            KeyCode::Up | KeyCode::Char('k') => offset.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => offset + 1,
            KeyCode::PageUp => offset.saturating_sub(self.page),
            KeyCode::PageDown => offset + self.page,
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => self.bottom,
            _ => return,
        };
        if top >= self.bottom {
            self.paused = None;
        } else {
            self.paused
                .get_or_insert_with(|| (top, latest.to_owned()))
                .0 = top;
        }
    }
}

/// Controller data and independent scroll bounds for the panel that temporarily replaces the
/// log.
#[derive(Default)]
struct DetailView {
    refresh: Refresh,
    data: slurm::Details,
    scroll: u16,
    bottom: u16,
    page: u16,
}

/// Saved Jobs context for cancelling a search or returning from an Activity event.
struct Search {
    previous: String,
    selected: Option<String>,
    offset: usize,
    stderr: bool,
}

/// Owns the loaded snapshots, visible selection and refresh timers for one terminal session.
#[derive(Default)]
struct App {
    live: Vec<Job>,
    recent: Vec<Job>,
    jobs: Vec<Job>,
    history: Refresh,
    resources: resources::Resources,
    activity: activity::Activity,
    inspection: Option<Search>,
    /// Cached log paths keyed by full job ID and stream. The boolean selects stderr.
    paths: HashMap<(String, bool), String>,
    table: TableState,
    queue: Refresh,
    stderr: bool,
    preview: String,
    log: Refresh,
    reader: Option<Reader>,
    details: Option<DetailView>,
    filter: String,
    search: Option<Search>,
}

impl App {
    /// Resolve the current table row against the filtered job list.
    fn selected(&self) -> Option<&Job> {
        self.jobs.get(self.table.selected()?)
    }

    /// Prefer live jobs by full JobID. A job can leave squeue before sacct sees
    /// it, so retain the selected row until accounting supplies its final state.
    fn merge(&mut self) {
        let mut jobs = self.live.clone();
        let mut seen: HashSet<_> = self.live.iter().map(|job| job.id.as_str()).collect();
        jobs.extend(
            self.recent
                .iter()
                .filter(|job| seen.insert(&job.id))
                .cloned(),
        );
        if let Some(old) = self.selected()
            && !seen.contains(old.id.as_str())
        {
            if old.end.is_empty() {
                let mut waiting = old.clone();
                waiting.state = "ACCOUNTING".into();
                jobs.insert(self.live.len(), waiting);
            } else if self.reader.is_some() {
                jobs.push(old.clone());
            }
        }
        let query = self.filter.trim().to_lowercase();
        if !query.is_empty() {
            // A state change must not replace the open view with another match.
            let pinned = self.reader.as_ref().and(self.selected());
            jobs.retain(|job| {
                pinned.is_some_and(|old| old.id == job.id)
                    || [&job.id, &job.name, &job.state, &job.node]
                        .iter()
                        .any(|field| field.to_lowercase().contains(&query))
            });
        }
        self.replace(jobs);
    }

    /// Reconcile selection by job ID across refreshes. Preserve a valid log snapshot and
    /// refresh details if the selected job changes state.
    fn replace(&mut self, jobs: Vec<Job>) {
        let old = self.selected();
        let index = old.and_then(|old| jobs.iter().position(|job| job.id == old.id));
        let keep_log = old
            .zip(index)
            .is_some_and(|(old, i)| old.state != "PENDING" && jobs[i].state != "PENDING");
        let finished = old
            .zip(index)
            .is_some_and(|(old, i)| old.end.is_empty() && !jobs[i].end.is_empty());
        if self.details.is_some()
            && old
                .zip(index)
                .is_none_or(|(old, i)| old.state != jobs[i].state)
        {
            self.open_details();
        }
        let next = index.unwrap_or(0);
        let failed = jobs.get(next).is_some_and(Job::failed);
        // A newly failed job defaults to stderr unless the user is reading a frozen log.
        let switch = finished && failed && !self.stderr && self.reader.is_none();
        self.table.select((!jobs.is_empty()).then_some(next));
        self.jobs = jobs;
        if !keep_log || switch {
            self.stderr = failed;
            self.schedule_preview();
        } else if finished {
            self.log.request(Duration::ZERO);
        }
    }

    /// Cancel stale work and debounce the next read. Pending jobs show their scheduling reason
    /// without querying log paths.
    fn schedule_preview(&mut self) {
        // Changing jobs or streams cancels the previous query and its timer.
        self.log = Refresh::default();
        if self.selected().is_none() {
            self.reader = None;
            self.details = None;
        } else if let Some(reader) = &mut self.reader {
            reader.paused = None;
        }
        self.preview = match self.selected() {
            None => String::new(),
            Some(job) if job.state == "PENDING" => format!("Waiting · {}", job.node),
            Some(_) => {
                self.log.request(Duration::from_millis(250));
                "Loading…".into()
            }
        };
    }

    /// Change rows within the visible list and schedule data for the newly selected job.
    fn move_by(&mut self, delta: isize) {
        if let Some(index) = self.table.selected() {
            let next = index.saturating_add_signed(delta).min(self.jobs.len() - 1);
            if next != index {
                self.table.select(Some(next));
                if self.details.is_some() {
                    self.open_details();
                }
                self.stderr = self.jobs[next].failed();
                self.schedule_preview();
            }
        }
    }

    /// Capture the job ID rather than a row index because refreshes can reorder jobs.
    fn position(&self) -> Search {
        Search {
            previous: self.filter.clone(),
            selected: self.selected().map(|job| job.id.clone()),
            offset: self.table.offset(),
            stderr: self.stderr,
        }
    }

    fn start_search(&mut self) {
        self.search = Some(self.position());
    }

    /// Apply navigation side effects in one place, including restoring the Jobs selection and
    /// starting or stopping node queries.
    fn change_tab(&mut self, step: isize) {
        let current = if self.activity.visible {
            0
        } else if self.resources.visible {
            2
        } else {
            1
        };
        let next = (current + step).rem_euclid(3);
        if next == 0
            && let Some(position) = self.inspection.take()
        {
            self.details = None;
            self.reader = None;
            self.restore_position(position);
        }
        if self.resources.visible != (next == 2) {
            self.resources.toggle();
        }
        self.activity.visible = next == 0;
    }

    /// Temporarily clear the Jobs filter to reveal the selected event's job. Missing accounting
    /// rows can still be inspected by ID.
    fn inspect_event(&mut self, details: bool) {
        let Some(event) = self.activity.selected() else {
            return;
        };
        let id = event.id.clone();
        let waiting = event.state == "ACCOUNTING";
        if !waiting && !self.live.iter().chain(&self.recent).any(|j| j.id == id) {
            return;
        }
        if self.inspection.is_none() {
            self.inspection = Some(self.position());
        }
        self.reader = None;
        self.details = None;
        self.filter.clear();
        self.merge();
        if waiting && !self.jobs.iter().any(|job| job.id == id) {
            self.jobs.push(Job {
                id: id.clone(),
                state: "ACCOUNTING".into(),
                ..Default::default()
            });
        }
        if let Some(index) = self.jobs.iter().position(|job| job.id == id) {
            self.table.select(Some(index));
            self.stderr = self.jobs[index].failed();
            self.schedule_preview();
            if details {
                self.open_details();
            }
            self.change_tab(1);
        }
    }

    /// Route keys between highlights and individual events. Window and filter changes reuse
    /// local snapshots. A reset requests fresh data from both sources.
    fn activity_key(&mut self, key: KeyCode) {
        use KeyCode::*;
        match key {
            Char('t' | 'T') => {
                self.activity
                    .cycle_window(if key == Char('t') { 1 } else { -1 });
                self.activity.rebuild(&self.live, &self.recent);
            }
            Esc if self.activity.highlights.opened => self.activity.close_highlight(),
            Esc if self.activity.highlights.focused => self.activity.highlights.focused = false,
            Char('s') if !self.activity.highlights.groups.is_empty() => {
                if self.activity.highlights.opened {
                    self.activity.close_highlight();
                } else {
                    self.activity.highlights.focused = !self.activity.highlights.focused;
                }
            }
            Enter if self.activity.highlights.focused => self.activity.open_highlight(),
            Char('d') if self.activity.highlights.focused => {}
            Left | Right | Char('h' | 'l') | Esc => {
                self.activity.highlights = Default::default();
                if key == Esc {
                    self.activity.filter = None;
                    self.activity.table.select(None);
                } else {
                    self.activity.cycle(if matches!(key, Left | Char('h')) {
                        -1
                    } else {
                        1
                    });
                }
                self.activity.rebuild(&self.live, &self.recent);
            }
            Enter | Char('d') => self.inspect_event(key == Char('d')),
            Char('r') => self.refresh(),
            Char('C') if self.activity.baseline.is_some() && !self.activity.reset => {
                self.activity.reset = true;
                self.queue.cancel();
                self.history.cancel();
                self.queue.request(Duration::ZERO);
                self.history.request(Duration::ZERO);
            }
            _ => {
                let a = &mut self.activity;
                let (table, len) = if a.highlights.focused {
                    (&mut a.highlights.table, a.highlights.groups.len())
                } else {
                    let len = a.visible_events().len();
                    (&mut a.table, len)
                };
                let Some(index) = table.selected() else {
                    return;
                };
                let last = len - 1;
                let next = match key {
                    Up | Char('k') => index.saturating_sub(1),
                    Down | Char('j') => (index + 1).min(last),
                    PageDown => (index + 10).min(last),
                    PageUp => index.saturating_sub(10),
                    Home => 0,
                    End | Char('G') => last,
                    _ => return,
                };
                table.select(Some(next));
            }
        }
    }

    /// Reapply the saved filter to current snapshots and restore the job and stream if still
    /// present.
    fn restore_position(&mut self, search: Search) {
        self.filter = search.previous;
        self.merge();
        if let Some(id) = search.selected
            && let Some(index) = self.jobs.iter().position(|job| job.id == id)
        {
            *self.table.offset_mut() = search.offset;
            if self.table.selected() != Some(index) || self.stderr != search.stderr {
                if self.details.is_some() {
                    self.open_details();
                }
                self.table.select(Some(index));
                self.stderr = search.stderr;
                self.schedule_preview();
            }
        }
    }

    /// Apply search edits locally. Escape restores the previous context and Enter keeps the
    /// current results.
    fn edit_filter(&mut self, key: KeyCode) {
        match key {
            KeyCode::Char(c) => self.filter.push(c),
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Enter => {
                self.search = None;
                return;
            }
            KeyCode::Esc => {
                let search = self.search.take().unwrap();
                self.restore_position(search);
                return;
            }
            _ => return,
        }
        self.merge();
    }

    /// Start a fresh controller lookup without discarding a paused log.
    fn open_details(&mut self) {
        let mut view = DetailView::default();
        view.refresh.request(Duration::from_millis(250));
        self.details = Some(view);
    }

    /// Clamp navigation to the wrapped lines measured by the details renderer.
    fn scroll_details(&mut self, key: KeyCode) {
        let view = self.details.as_mut().unwrap();
        match key {
            KeyCode::Up | KeyCode::Char('k') => view.scroll = view.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                view.scroll = view.scroll.saturating_add(1).min(view.bottom)
            }
            KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(view.page),
            KeyCode::PageDown => {
                view.scroll = view.scroll.saturating_add(view.page).min(view.bottom)
            }
            KeyCode::Home | KeyCode::Char('g') => view.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => view.scroll = view.bottom,
            _ => {}
        }
    }

    /// Request immediate updates for applicable sources. On startup the first queue result
    /// triggers history loading.
    fn refresh(&mut self) {
        self.queue.request(Duration::ZERO);
        if let Some(view) = &mut self.details {
            view.refresh.request(Duration::ZERO);
        }
        if !self.queue.updated.is_empty() || !self.queue.error.is_empty() {
            self.history.request(Duration::ZERO);
        }
        if self.selected().is_some_and(|job| job.state != "PENDING") {
            self.log.request(Duration::ZERO);
        }
    }

    /// Advance each active source once and report whether any completed query requires a
    /// redraw.
    fn tick(&mut self, connection: &Connection, config: &Config) -> bool {
        let mut changed = false;
        let mut snapshot = false;
        if let Some(result) = self
            .queue
            .poll(config.refresh_interval, || connection.start(slurm::QUEUE))
        {
            if let Ok(output) = result {
                if let Some((at, body)) = output.split_once('\n').and_then(|(stamp, body)| {
                    Some((stamp.parse::<i64>().ok().filter(|v| *v > 0)?, body))
                }) {
                    self.activity.queue_at = at;
                    (self.live, self.resources.usage) = slurm::queue(body, &config.job_prefix);
                    self.merge();
                    snapshot = true;
                } else {
                    self.queue.error = "Invalid queue timestamp".into();
                }
            }
            if self.history.updated.is_empty() && self.history.error.is_empty() {
                self.history.request(Duration::ZERO);
            }
            changed = true;
        }
        if let Some(result) = self.history.poll(config.history_refresh_interval, || {
            if self.activity.scope.cluster.is_empty() {
                connection.start(&format!("{}{}", slurm::IDENTITY, slurm::HISTORY))
            } else {
                connection.start(slurm::HISTORY)
            }
        }) {
            if let Ok(output) = result {
                if let Some((body, offset)) = self.activity.history_header(&output) {
                    self.recent = slurm::history_at(body, &config.job_prefix, offset);
                    self.merge();
                    snapshot = true;
                } else {
                    self.history.error = "Invalid accounting timestamp".into();
                }
            }
            changed = true;
        }
        // A manual reset needs both fresh results, even if an earlier refresh failed.
        let waiting_for_pair =
            self.activity.reset && (self.history.pending() || self.queue.pending());
        if changed && !waiting_for_pair {
            if !self.queue.error.is_empty() || !self.history.error.is_empty() {
                self.activity.reset = false;
            } else if snapshot {
                self.activity
                    .update(&self.live, &self.recent, visits::directory().as_deref());
            }
        }
        let resources = &mut self.resources;
        if let Some(result) = resources
            .lookup
            .poll(0, || connection.start(resources::CATALOG))
        {
            if let Ok(snapshot) = result {
                resources.catalog = resources::Catalog::parse(&snapshot);
                if resources.catalog.is_none() {
                    resources.lookup.error = "Unrecognized account data".into();
                }
            }
            changed = true;
        }
        if let Some(result) = resources
            .nodes
            .refresh
            .poll(config.gpu_refresh_interval, || connection.start(gpu::QUERY))
        {
            if let Ok(snapshot) = result {
                resources.nodes.summary = gpu::summarize(&snapshot);
            }
            changed = true;
        }
        if !self.activity.visible
            && !self.resources.visible
            && let Some(job) = self.selected()
        {
            let key = (job.id.clone(), self.stderr);
            let historical = !job.end.is_empty();
            let interval = if !historical {
                config.log_refresh_interval
            } else {
                0
            };
            if let Some(view) = &mut self.details {
                let interval = if historical {
                    0
                } else {
                    config.refresh_interval
                };
                if let Some(result) = view.refresh.poll(interval, || {
                    connection.start(&slurm::detail_command(&key.0)?)
                }) {
                    if let Ok(info) = result {
                        view.data = slurm::Details::controller(&info);
                    }
                    changed = true;
                }
            }
            let cached = self.paths.get(&key);
            if let Some(result) = self.log.poll(interval, || {
                let command = slurm::log_command(&key.0, key.1, cached)?;
                connection.start(&command)
            }) {
                match result {
                    Ok(mut text) => {
                        // Only the initial path lookup prepends metadata. A cached log
                        // can legitimately start with a line that looks like a path.
                        if cached.is_none()
                            && let Some((path, body)) = text.split_once('\n')
                            && let Some(path) = path.strip_prefix("path=")
                        {
                            self.paths.insert(key, path.to_owned());
                            text = body.to_owned();
                        }
                        self.preview = if text.is_empty() {
                            "Empty log · e switches stream".into()
                        } else {
                            text
                        };
                    }
                    Err(_) if self.log.updated.is_empty() => {
                        self.preview = if historical
                            && self.log.error.to_lowercase().contains("invalid job")
                        {
                            "Log path unavailable · job no longer in the controller".into()
                        } else {
                            self.log.error.clone()
                        };
                    }
                    Err(_) => {}
                }
                changed = true;
            }
        }
        changed
    }
}

/// Poll SSH results before drawing, then sleep until input arrives or the earliest timer
/// expires. A timer wakeup alone does not require a redraw.
fn run(terminal: &mut DefaultTerminal, config: &Config) -> io::Result<()> {
    let connection = Connection::new(&config.host)?;
    let mut app = App::default();
    app.activity.scope.host = config.host.clone();
    app.activity.scope.job_prefix = config.job_prefix.clone();
    app.activity.visible = !config.show_gpu;
    if config.show_gpu {
        app.resources.toggle();
    }
    app.refresh();
    let mut redraw = true;
    loop {
        if app.tick(&connection, config) || redraw {
            terminal.draw(|frame| ui::draw(frame, &config.host, &mut app))?;
        }
        let wait = [
            app.queue.wait(),
            app.history.wait(),
            (!app.activity.visible && !app.resources.visible)
                .then(|| app.log.wait())
                .flatten(),
            app.details
                .as_ref()
                .filter(|_| !app.activity.visible && !app.resources.visible)
                .and_then(|view| view.refresh.wait()),
            app.resources.lookup.wait(),
            app.resources.nodes.refresh.wait(),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(wait) = wait
            && !event::poll(wait)?
        {
            redraw = false;
            continue;
        }
        redraw = true;
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                break;
            }
            match key.code {
                code if app.search.is_some() => app.edit_filter(code),
                KeyCode::Tab => app.change_tab(1),
                KeyCode::BackTab => app.change_tab(-1),
                KeyCode::Char('q') if app.activity.visible => break,
                KeyCode::Char('g') if app.activity.visible => app.change_tab(-1),
                code if app.activity.visible => app.activity_key(code),
                KeyCode::Char('g') if app.reader.is_none() || app.resources.visible => {
                    app.resources.toggle()
                }
                KeyCode::Char('q') if app.resources.visible => break,
                KeyCode::Esc if app.resources.visible => app.resources.toggle(),
                KeyCode::Char('r') if app.resources.visible => {
                    app.resources.refresh();
                    app.queue.request(Duration::ZERO);
                }
                code if app.resources.visible => app.resources.key(code),
                KeyCode::Esc | KeyCode::Char('q' | 'd') if app.details.is_some() => {
                    app.details = None;
                }
                KeyCode::Char('r') => app.refresh(),
                code if app.details.is_some()
                    && (app.reader.is_some()
                        || matches!(
                            code,
                            KeyCode::PageUp
                                | KeyCode::PageDown
                                | KeyCode::Home
                                | KeyCode::End
                                | KeyCode::Char('G')
                        )) =>
                {
                    app.scroll_details(code)
                }
                KeyCode::Char('d') if app.selected().is_some() => app.open_details(),
                KeyCode::Esc | KeyCode::Char('q') if app.reader.is_some() => {
                    app.reader = None;
                    app.merge();
                }
                KeyCode::Esc if app.inspection.is_some() => {
                    app.change_tab(-1);
                }
                KeyCode::Char('q') => break,
                KeyCode::Char('e' | 'o') if app.selected().is_some() => {
                    app.details = None;
                    app.stderr = key.code == KeyCode::Char('e') && !app.stderr;
                    app.schedule_preview();
                }
                code if app.reader.is_some() => {
                    app.reader.as_mut().unwrap().scroll(code, &app.preview)
                }

                KeyCode::Char('/') => app.start_search(),
                KeyCode::Esc if !app.filter.is_empty() => {
                    app.filter.clear();
                    app.merge();
                }
                KeyCode::Enter if app.selected().is_some() => {
                    app.details = None;
                    app.reader = Some(Reader::default());
                }
                KeyCode::Up | KeyCode::Char('k') => app.move_by(-1),
                KeyCode::Down | KeyCode::Char('j') => app.move_by(1),
                _ => {}
            }
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let config = config::load().unwrap_or_else(|error| {
        eprintln!("slurmlens: {error}");
        std::process::exit(1);
    });
    ratatui::run(|terminal| run(terminal, &config))
}

#[test]
fn keep_selection_on_refresh() {
    let mut app = App::default();
    app.replace(slurm::jobs("1|RUNNING|0|n|same\n2|RUNNING|0|n|same", ""));
    app.move_by(1);
    app.stderr = true;
    app.log = Refresh::default();
    app.preview = "last snapshot".into();
    app.replace(slurm::jobs("2|RUNNING|0|n|same\n1|RUNNING|0|n|same", ""));
    assert_eq!(app.selected().unwrap().id, "2");
    assert!(app.stderr);
    assert_eq!(app.preview, "last snapshot");
    assert!(app.log.wait().is_none());
    app.replace(vec![]);
    assert!(app.selected().is_none());
}

#[test]
fn new_selection_clears_the_previous_log() {
    let mut app = App::default();
    app.replace(slurm::jobs(
        "1|RUNNING|0|n|same\n2|PENDING|0|Priority|same",
        "",
    ));
    assert!(app.log.wait().is_some());
    app.preview = "old output".into();
    app.stderr = true;
    app.move_by(1);
    assert!(!app.stderr);
    assert!(app.log.wait().is_none());
    assert_eq!(app.preview, "Waiting · Priority");
    app.refresh();
    assert!(app.log.wait().is_none());
    app.replace(slurm::jobs("2|RUNNING|0|n|same", ""));
    assert!(app.log.wait().is_some());
}

#[test]
fn scroll_freezes_the_snapshot_until_end() {
    let mut reader = Reader {
        page: 5,
        bottom: 9,
        paused: None,
    };
    reader.scroll(KeyCode::PageUp, "original");
    reader.scroll(KeyCode::Up, "new");
    assert_eq!(reader.paused, Some((3, "original".into())));
    reader.scroll(KeyCode::Char('g'), "new");
    assert_eq!(reader.paused.as_ref().unwrap().0, 0);
    reader.scroll(KeyCode::Char('G'), "new");
    assert!(reader.paused.is_none());
}

#[test]
fn live_then_accounting_then_failed_history() {
    let mut app = App {
        live: slurm::jobs("4|RUNNING|1|n|test", ""),
        ..App::default()
    };
    app.merge();
    app.live.clear();
    app.merge();
    assert_eq!(app.selected().unwrap().state, "ACCOUNTING");
    app.recent = slurm::history(
        "4|FAILED|1|n|2026-12-12T01:00:00|1:0|p|submit|start|limit||/dir|test",
        "",
    );
    app.merge();
    assert!(app.stderr);
    assert_eq!(app.selected().unwrap().exit, "1:0");
    app.live = slurm::jobs("4|RUNNING|1|n|test", "");
    app.merge();
    assert_eq!(app.jobs.len(), 1);
    assert_eq!(app.selected().unwrap().state, "RUNNING");
}

#[test]
fn filtering_is_local_and_cancel_restores_selection() {
    let mut app = App {
        live: slurm::jobs("1|RUNNING|1|n1|alpha\n2_1|PENDING|0|Priority|beta", ""),
        ..App::default()
    };
    app.merge();
    app.move_by(1);
    app.start_search();
    for c in "RUN".chars() {
        app.edit_filter(KeyCode::Char(c));
    }
    assert_eq!(app.jobs.len(), 1);
    app.edit_filter(KeyCode::Char('q'));
    assert!(app.jobs.is_empty());
    app.edit_filter(KeyCode::Esc);
    assert_eq!(app.selected().unwrap().id, "2_1");
    assert!(app.queue.wait().is_none());
    for text in ["2_1", "BeTa", "priority"] {
        app.filter = text.into();
        app.merge();
        assert_eq!(app.jobs.len(), 1);
        assert_eq!(app.selected().unwrap().id, "2_1");
    }
}

#[test]
fn open_log_survives_a_state_filter_change() {
    let mut app = App {
        live: slurm::jobs("1|RUNNING|0|n|same\n2|RUNNING|0|n|same", ""),
        filter: "running".into(),
        ..App::default()
    };
    app.merge();
    app.reader = Some(Reader::default());
    app.preview = "first".into();
    app.live.remove(0);
    app.merge();
    assert_eq!(app.selected().unwrap().state, "ACCOUNTING");
    app.recent = slurm::history(
        "1|FAILED|1|n|2026-12-12T01:00:00|1:0|p|submit|start|limit||/dir|same",
        "",
    );
    app.merge();
    assert_eq!(app.selected().unwrap().id, "1");
    assert_eq!(app.preview, "first");
    app.reader = None;
    app.merge();
    assert_eq!(app.selected().unwrap().id, "2");
}
