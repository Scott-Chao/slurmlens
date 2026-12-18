//! Shared application state. Input changes the selection and schedules work.
//! Polling updates snapshots, then the UI renders them without starting SSH queries.
mod activity_ui;
mod demo;
mod input;
mod mouse;
mod polling;
mod reader;
mod resource_ui;
#[cfg(test)]
mod tests;
pub(super) mod ui;

use crate::{
    activity,
    config::Config,
    refresh::Refresh,
    resources,
    slurm::{self, Job},
};
use ratatui::{crossterm::event::KeyCode, widgets::TableState};
use std::{collections::HashSet, time::Duration};

/// The single active dashboard page. Both rendering and polling use this value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Activity,
    Jobs,
    Resources,
}

// Debounce arrow-key navigation so skipped rows do not each start an SSH query.
const PREVIEW_DELAY: Duration = Duration::from_millis(250);

/// Log viewport for either the clipped preview or expanded reader. Scrolling away from the end freezes the displayed snapshot while
/// newer output continues to arrive.
#[derive(Default)]
struct Reader {
    view: reader::Viewport,
    page: usize,
    bottom: usize,
    // Keep the actual snapshot while reading, even if the remote tail rotates.
    paused: Option<(usize, String)>,
}

impl Reader {
    fn has_snapshot(&self, latest: &str) -> bool {
        self.paused.is_some() || !latest.is_empty()
    }

    /// Move by lines or pages. Reaching the bottom resumes following the newest snapshot.
    fn scroll(&mut self, key: KeyCode, latest: &str, count: u16) {
        if !self.has_snapshot(latest) {
            return;
        }
        let offset = self
            .paused
            .as_ref()
            .map_or(self.bottom, |(top, _)| (*top).min(self.bottom));
        let top = match key {
            KeyCode::Up | KeyCode::Char('k') => offset.saturating_sub(usize::from(count)),
            KeyCode::Down | KeyCode::Char('j') => offset + usize::from(count),
            KeyCode::PageUp => self.view.previous_page(offset, self.page),
            KeyCode::PageDown => self.view.page_end(offset, self.page),
            KeyCode::Home => 0,
            KeyCode::End | KeyCode::Char('G') => self.bottom,
            _ => return,
        };
        if top >= self.bottom && self.view.find.is_none() {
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
struct JobsPosition {
    filter: String,
    selected: Option<String>,
    offset: usize,
    stderr: bool,
}

struct Inspection {
    previous: JobsPosition,
    terminal: Option<activity::Event>,
}

/// Owns the loaded snapshots, visible selection and refresh timers for one terminal session.
#[derive(Default)]
pub(super) struct App {
    tab: Tab,
    targets: mouse::Targets,
    // Queue and accounting snapshots are independent. Visible indices refer to the merged jobs.
    live: Vec<Job>,
    recent: Vec<Job>,
    jobs: Vec<Job>,
    visible: Vec<usize>,
    history: Refresh,
    resources: resources::Resources,
    activity: activity::Activity,
    inspection: Option<Inspection>,
    paths: crate::paths::Cache,
    table: TableState,
    /// Visible rows of the focused list, excluding borders and the column header.
    list_page: u16,
    /// Pending Vim-style decimal prefix. Applied in a single selection change.
    count: u16,
    pending_g: bool,
    queue: Refresh,
    skip_queue_paths: bool,
    stderr: bool,
    /// Last successfully read log body. Query status belongs in the UI, not the reader.
    preview: String,
    /// Last known submission for the selected JobID, for reading continuity only.
    /// Path lookups still use the timestamp in the job snapshot.
    log_submission: Option<(String, i64)>,
    preview_reader: Reader,
    log_view: crate::log::LogView,
    raw_log: bool,
    log: Refresh,
    reader: Option<Reader>,
    details: Option<DetailView>,
    filter: String,
    search: Option<JobsPosition>,
}

impl App {
    /// Apply the configured visit scope and startup tab, then schedule the initial queue query.
    pub(super) fn new(config: &Config) -> Self {
        let mut app = Self::default();
        app.activity.scope.host.clone_from(&config.host);
        app.activity.scope.job_prefix.clone_from(&config.job_prefix);
        if config.show_gpu {
            app.show_tab(Tab::Resources);
        }
        app.refresh();
        app
    }

    /// Apply navigation side effects in one place, including restoring the Jobs selection and
    /// starting or stopping node queries.
    fn show_tab(&mut self, next: Tab) {
        if self.tab == next {
            return;
        }
        // An Activity drill-down temporarily borrows Jobs, including its filter and scroll position.
        if next == Tab::Activity {
            self.restore_inspection();
        }
        if self.tab == Tab::Jobs {
            self.log.suspend();
            if let Some(details) = &mut self.details {
                details.refresh.suspend();
            }
        }
        if self.tab == Tab::Resources {
            self.resources.leave();
        }
        if next == Tab::Resources {
            self.resources.refresh();
        }
        self.tab = next;
    }

    /// Resolve the current table row against the filtered job list.
    fn selected(&self) -> Option<&Job> {
        self.selected_index().map(|i| &self.jobs[i])
    }

    fn selected_index(&self) -> Option<usize> {
        self.visible.get(self.table.selected()?).copied()
    }

    /// Prefer live jobs by full JobID, except for the exact final record opened from Activity.
    /// A job that leaves squeue may still be waiting for its final accounting record.
    fn merge(&mut self) {
        let pinned = self
            .inspection
            .as_ref()
            .and_then(|inspection| inspection.terminal.as_ref());
        if let Some(event) = pinned
            && self.ended_evidence(event).is_none()
        {
            // A refresh can reveal a requeue or remove the matching history.
            // Stop inspecting before requesting anything under the reused JobID.
            if self.tab == Tab::Jobs {
                self.show_tab(Tab::Activity);
            } else {
                self.restore_inspection();
            }
            return;
        }
        self.replace(self.merged_jobs());
    }

    fn merged_jobs(&self) -> Vec<Job> {
        let pinned = self.inspection.as_ref().and_then(|i| i.terminal.as_ref());
        let live = self
            .live
            .iter()
            .filter(|job| pinned.is_none_or(|e| e.id != job.id));
        let mut jobs: Vec<_> = live.clone().cloned().collect();
        let live_count = jobs.len();
        let mut seen: HashSet<_> = live.map(|job| job.id.as_str()).collect();
        jobs.extend(
            self.recent
                .iter()
                .filter(|job| seen.insert(&job.id))
                .cloned(),
        );
        if let Some(old) = self.selected()
            && !seen.contains(old.id.as_str())
        {
            if !old.has_ended() {
                let mut waiting = old.clone();
                waiting.state = "ACCOUNTING".into();
                jobs.insert(live_count, waiting);
            } else if self.reader.is_some() {
                jobs.push(old.clone());
            }
        }
        jobs
    }

    fn visible_jobs(&self) -> impl ExactSizeIterator<Item = &Job> {
        self.visible.iter().map(|&i| &self.jobs[i])
    }

    fn replace(&mut self, jobs: Vec<Job>) {
        let old = self.selected().cloned();
        self.jobs = jobs;
        self.refilter(old.as_ref(), None);
    }

    /// Reuse the merged rows on each search edit. Resolve the final selection
    /// before changing the log stream or scheduling requests.
    fn refilter(&mut self, old: Option<&Job>, restore: Option<JobsPosition>) {
        let query = self.filter.trim().to_lowercase();
        self.visible.clear();
        for (i, job) in self.jobs.iter().enumerate() {
            if query.is_empty()
                || (self.reader.is_some() && old.is_some_and(|o| o.id == job.id))
                || [&job.id, &job.name, &job.state, &job.node]
                    .iter()
                    .any(|f| f.to_lowercase().contains(&query))
            {
                self.visible.push(i);
            }
        }
        self.reconcile_selection(old, restore);
    }

    fn reconcile_selection(&mut self, old: Option<&Job>, restore: Option<JobsPosition>) {
        let restored = restore.as_ref().and_then(|pos| {
            let id = pos.selected.as_ref()?;
            self.visible_jobs().position(|j| &j.id == id)
        });
        let index = restored
            .or_else(|| old.and_then(|old| self.visible_jobs().position(|job| job.id == old.id)));
        let next = index.unwrap_or(0);
        let selected = self.visible.get(next).map(|&i| &self.jobs[i]);
        let failed = selected.is_some_and(Job::failed);
        let matched = old.zip(selected).filter(|(a, b)| a.id == b.id);
        let keep_log = matched.is_some_and(|(old, new)| {
            let prior_submit = self
                .log_submission
                .as_ref()
                .filter(|(id, _)| *id == old.id)
                .map_or(old.submitted, |(_, at)| *at);
            (new.submitted == 0 || prior_submit == 0 || new.submitted == prior_submit)
                && !old.is_pending()
                && !new.is_pending()
        });
        let finished = matched.is_some_and(|(old, new)| !old.has_ended() && new.has_ended());
        let changed_key = matched.is_some_and(|(old, new)| old.submitted != new.submitted);
        if self.details.is_some()
            && matched.is_none_or(|(old, new)| old.state != new.state || changed_key)
        {
            self.open_details();
        }

        // A newly failed job defaults to stderr unless the user is reading a frozen log.
        let switch = finished
            && failed
            && !self.stderr
            && self.reader.is_none()
            && self.preview_reader.paused.is_none();
        self.table
            .select((!self.visible.is_empty()).then_some(next));
        let stream = if let (Some(_), Some(pos)) = (restored, restore) {
            *self.table.offset_mut() = pos.offset;
            pos.stderr
        } else if !keep_log || switch {
            failed
        } else {
            self.stderr
        };
        if !keep_log || stream != self.stderr {
            self.stderr = stream;
            self.schedule_preview();
        } else {
            self.remember_submission();
            if finished || changed_key && self.log.pending() {
                // Cancel an older tail before requesting the final read or changing its cache key.
                self.log.cancel();
                self.log.request(Duration::ZERO);
            }
        }
    }

    fn remember_submission(&mut self) {
        let Some(job) = self.selected() else {
            self.log_submission = None;
            return;
        };
        if job.submitted > 0 {
            self.log_submission = Some((job.id.clone(), job.submitted));
        } else if self
            .log_submission
            .as_ref()
            .is_some_and(|(id, _)| *id != job.id)
        {
            self.log_submission = None;
        }
    }

    /// Cancel stale work and debounce the next read. Pending jobs show their scheduling reason
    /// without querying log paths.
    fn schedule_preview(&mut self) {
        self.remember_submission();
        // Changing jobs or streams cancels the previous query and its timer.
        self.preview_reader = Reader::default();
        self.log = Refresh::default();
        if self.selected().is_none() {
            self.reader = None;
            self.details = None;
        } else if let Some(reader) = &mut self.reader {
            *reader = Reader::default();
        }
        self.preview.clear();
        if self.selected().is_some_and(|job| !job.is_pending()) {
            self.log.request(PREVIEW_DELAY);
        }
    }

    /// Change rows within the visible list and schedule data for the newly selected job.
    fn move_by(&mut self, delta: isize) {
        if let Some(index) = self.table.selected() {
            let next = index
                .saturating_add_signed(delta)
                .min(self.visible.len() - 1);
            if next != index {
                self.table.select(Some(next));
                if self.details.is_some() {
                    self.open_details();
                }
                self.stderr = self.jobs[self.visible[next]].failed();
                self.schedule_preview();
            }
        }
    }

    /// Capture the job ID rather than a row index because refreshes can reorder jobs.
    fn position(&self) -> JobsPosition {
        JobsPosition {
            filter: self.filter.clone(),
            selected: self.selected().map(|job| job.id.clone()),
            offset: self.table.offset(),
            stderr: self.stderr,
        }
    }

    fn start_search(&mut self) {
        self.search = Some(self.position());
    }

    /// The event must still name the same accounting record, even if it is now the
    /// only row for the ID. A competing live row is safe to replace only when it
    /// describes the same run before its end. The controller is queried by ID.
    fn ended_evidence(&self, event: &activity::Event) -> Option<&Job> {
        let mut recent = self.recent.iter().filter(|job| job.id == event.id);
        let recorded = recent.next()?;
        if recent.next().is_some()
            || recorded.ended != event.at
            || recorded.submitted != event.submitted
            || recorded.started != event.started
            || recorded.state != event.state
            || (event.kind == activity::Kind::Failed && recorded.exit != event.exit)
        {
            return None;
        }
        let mut live = self.live.iter().filter(|job| job.id == event.id);
        if let Some(current) = live.next()
            && (live.next().is_some()
                || recorded.submitted == 0
                || current.submitted != recorded.submitted
                || current.started != recorded.started
                || !(1..recorded.ended).contains(&current.queue_at))
        {
            return None;
        }
        Some(recorded)
    }

    /// Temporarily clear the Jobs filter to reveal the selected event's job. Missing accounting
    /// rows can still be inspected by ID.
    fn inspect_event(&mut self, details: bool) {
        let Some(event) = self.activity.selected().cloned() else {
            return;
        };
        let id = event.id.clone();
        let waiting = event.state == "ACCOUNTING";
        let ended = matches!(
            event.kind,
            activity::Kind::Completed | activity::Kind::Failed | activity::Kind::Cancelled
        );
        if ended {
            if self.ended_evidence(&event).is_none() {
                return;
            }
        } else if !waiting && !self.live.iter().chain(&self.recent).any(|j| j.id == id) {
            return;
        }
        if self.inspection.is_none() {
            self.inspection = Some(Inspection {
                previous: self.position(),
                terminal: ended.then_some(event),
            });
        }
        self.reader = None;
        self.details = None;
        self.filter.clear();
        let mut jobs = self.merged_jobs();
        if waiting
            && !jobs.iter().any(|job| job.id == id)
            && let Some(job) = self.activity.waiting_job(&id)
        {
            jobs.push(job);
        }
        if let Some(index) = jobs.iter().position(|job| job.id == id) {
            self.visible = (0..jobs.len()).collect();
            self.jobs = jobs;
            self.table.select(Some(index));
            self.stderr = self.jobs[index].failed();
            self.schedule_preview();
            if details {
                self.open_details();
            }
            self.show_tab(Tab::Jobs);
        }
    }

    fn restore_inspection(&mut self) {
        if let Some(inspection) = self.inspection.take() {
            self.details = None;
            self.reader = None;
            if inspection.terminal.is_some() {
                // The ordinary list can contain a different run of the same ID.
                // Re-enter it without carrying the inspected log or its queries.
                self.table.select(None);
            }
            self.restore_position(inspection.previous);
        }
    }

    /// Reapply the saved filter to current snapshots and restore the job and stream if still
    /// present.
    fn restore_position(&mut self, position: JobsPosition) {
        let old = self.selected().cloned();
        self.filter.clone_from(&position.filter);
        self.jobs = self.merged_jobs();
        self.refilter(old.as_ref(), Some(position));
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
                if let Some(position) = self.search.take() {
                    self.restore_position(position);
                }
                return;
            }
            _ => return,
        }
        let old = self.selected().cloned();
        self.refilter(old.as_ref(), None);
    }

    /// Start a fresh controller lookup without discarding a paused log.
    fn open_details(&mut self) {
        let mut view = DetailView::default();
        view.refresh.request(PREVIEW_DELAY);
        self.details = Some(view);
    }

    /// Clamp navigation to the wrapped lines measured by the details renderer.
    fn scroll_details(&mut self, key: KeyCode, count: u16) {
        let Some(view) = &mut self.details else {
            return;
        };
        match key {
            KeyCode::Up | KeyCode::Char('k') => view.scroll = view.scroll.saturating_sub(count),
            KeyCode::Down | KeyCode::Char('j') => {
                view.scroll = view.scroll.saturating_add(count).min(view.bottom)
            }
            KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(view.page),
            KeyCode::PageDown => {
                view.scroll = view.scroll.saturating_add(view.page).min(view.bottom)
            }
            KeyCode::Home => view.scroll = 0,
            KeyCode::End | KeyCode::Char('G') => view.scroll = view.bottom,
            _ => {}
        }
    }
}
