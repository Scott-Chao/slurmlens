//! Dashboard state, keyboard input and the terminal event loop.

mod config;
mod refresh;
mod slurm;
mod ui;

use config::Config;
use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    widgets::TableState,
};
use refresh::Refresh;
use slurm::{Connection, Job};
use std::{io, time::Duration};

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

/// Owns the loaded snapshots, visible selection and refresh timers for one terminal session.
#[derive(Default)]
struct App {
    jobs: Vec<Job>,
    table: TableState,
    queue: Refresh,
    stderr: bool,
    preview: String,
    log: Refresh,
    reader: Option<Reader>,
}

impl App {
    /// Resolve the cursor against the current job list.
    fn selected(&self) -> Option<&Job> {
        self.jobs.get(self.table.selected()?)
    }

    /// Preserve selection by full job ID when the queue changes order.
    fn replace(&mut self, jobs: Vec<Job>) {
        let old = self.selected();
        let index = old.and_then(|old| jobs.iter().position(|job| job.id == old.id));
        let keep_log = old
            .zip(index)
            .is_some_and(|(old, i)| old.state != "PENDING" && jobs[i].state != "PENDING");
        self.stderr &= keep_log;
        self.table
            .select((!jobs.is_empty()).then_some(index.unwrap_or(0)));
        self.jobs = jobs;
        if !keep_log {
            self.schedule_preview();
        }
    }

    /// Cancel stale work and debounce the next read. Pending jobs show their scheduling reason
    /// without querying log paths.
    fn schedule_preview(&mut self) {
        // Changing jobs or streams cancels the previous query and its timer.
        self.log = Refresh::default();
        if self.selected().is_none() {
            self.reader = None;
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

    /// Move the cursor within the current job list.
    fn move_by(&mut self, delta: isize) {
        if let Some(index) = self.table.selected() {
            let next = index.saturating_add_signed(delta).min(self.jobs.len() - 1);
            if next != index {
                self.table.select(Some(next));
                self.stderr = false;
                self.schedule_preview();
            }
        }
    }

    /// Schedule fresh data for the current view.
    fn refresh(&mut self) {
        self.queue.request(Duration::ZERO);
        if self.selected().is_some_and(|job| job.state != "PENDING") {
            self.log.request(Duration::ZERO);
        }
    }

    /// Advance each active source once and report whether any completed query requires a
    /// redraw.
    fn tick(&mut self, connection: &Connection, config: &Config) -> bool {
        let mut changed = false;
        if let Some(result) = self
            .queue
            .poll(config.refresh_interval, || connection.start(slurm::QUEUE))
        {
            if let Ok(output) = result {
                self.replace(slurm::jobs(&output, &config.job_prefix));
            }
            changed = true;
        }
        if let Some(index) = self.table.selected()
            && let Some(result) = self.log.poll(config.log_refresh_interval, || {
                let command = slurm::log_command(&self.jobs[index].id, self.stderr)?;
                connection.start(&command)
            })
        {
            match result {
                Ok(text) if text.is_empty() => {
                    self.preview = "Empty log · e switches stream".into()
                }
                Ok(text) => self.preview = text,
                Err(_) if self.log.updated.is_empty() => self.preview.clear(),
                Err(_) => {}
            }
            changed = true;
        }
        changed
    }
}

/// Poll SSH results before drawing, then sleep until input arrives or the earliest timer
/// expires. A timer wakeup alone does not require a redraw.
fn run(terminal: &mut DefaultTerminal, config: &Config) -> io::Result<()> {
    let connection = Connection::new(&config.host)?;
    let mut app = App::default();
    app.refresh();
    let mut redraw = true;
    loop {
        if app.tick(&connection, config) || redraw {
            terminal.draw(|frame| ui::draw(frame, &config.host, &mut app))?;
        }
        let wait = app.queue.wait().into_iter().chain(app.log.wait()).min();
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
                KeyCode::Esc | KeyCode::Char('q') if app.reader.is_some() => app.reader = None,
                KeyCode::Char('q') => break,
                KeyCode::Char('r') => app.refresh(),
                KeyCode::Char('e' | 'o') if app.selected().is_some() => {
                    app.stderr = key.code == KeyCode::Char('e') && !app.stderr;
                    app.schedule_preview();
                }
                code if app.reader.is_some() => {
                    app.reader.as_mut().unwrap().scroll(code, &app.preview)
                }
                KeyCode::Enter if app.selected().is_some() => app.reader = Some(Reader::default()),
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
