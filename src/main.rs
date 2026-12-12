//! Dashboard state, keyboard input and the terminal event loop.

mod slurm;
mod ui;

use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    widgets::TableState,
};
use slurm::{Job, Query};
use std::{
    env, io,
    time::{Duration, Instant},
};

/// Owns the loaded snapshots, visible selection and refresh timers for one terminal session.
#[derive(Default)]
struct App {
    jobs: Vec<Job>,
    table: TableState,
    status: String,
    stderr: bool,
    preview: String,
    due: Option<Instant>,
    log: Option<Query>,
}

impl App {
    /// Resolve the cursor against the current job list.
    fn selected(&self) -> Option<&Job> {
        self.jobs.get(self.table.selected()?)
    }

    /// Preserve selection by full job ID when the queue changes order.
    fn replace(&mut self, jobs: Vec<Job>) {
        let index = self
            .selected()
            .and_then(|old| jobs.iter().position(|job| job.id == old.id));
        self.stderr &= index.is_some();
        self.table
            .select((!jobs.is_empty()).then_some(index.unwrap_or(0)));
        self.status = if jobs.is_empty() {
            "No matching jobs".into()
        } else {
            String::new()
        };
        self.jobs = jobs;
        self.schedule_preview();
    }

    /// Cancel stale work and debounce the next read. Pending jobs show their scheduling reason
    /// without querying log paths.
    fn schedule_preview(&mut self) {
        // Dropping the previous query also stops its SSH child.
        self.log = None;
        self.due = None;
        self.preview = match self.selected() {
            None => String::new(),
            Some(job) if job.state == "PENDING" => format!("Waiting · {}", job.node),
            Some(_) => {
                self.due = Some(Instant::now() + Duration::from_millis(250));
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
}

/// Process input and collect SSH results without blocking on the remote queue.
fn run(terminal: &mut DefaultTerminal, host: &str, prefix: &str) -> io::Result<()> {
    let mut app = App {
        status: "Refreshing…".into(),
        ..App::default()
    };
    let mut queue = Some(Query::start(host, slurm::QUEUE)?);
    'draw: loop {
        terminal.draw(|frame| ui::draw(frame, host, &mut app))?;
        while queue.is_some() || app.due.is_some() || app.log.is_some() {
            if let Some(result) = Query::poll(&mut queue) {
                match result {
                    Ok(output) => app.replace(slurm::jobs(&output, prefix)),
                    Err(error) => app.status = format!("Queue unavailable · {error}"),
                }
                continue 'draw;
            }
            if app.due.is_some_and(|due| Instant::now() >= due) {
                app.due = None;
                let id = &app.selected().unwrap().id;
                match slurm::log_command(id, app.stderr).and_then(|cmd| Query::start(host, &cmd)) {
                    Ok(query) => app.log = Some(query),
                    Err(error) => {
                        app.preview = error.to_string();
                        continue 'draw;
                    }
                }
            }
            if let Some(result) = Query::poll(&mut app.log) {
                app.preview = match result {
                    Ok(text) if text.is_empty() => "Empty log · e switches stream".into(),
                    Ok(text) => text,
                    Err(error) => error.to_string(),
                };
                continue 'draw;
            }
            if event::poll(Duration::from_millis(50))? {
                break;
            }
        }
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Up | KeyCode::Char('k') => app.move_by(-1),
                KeyCode::Down | KeyCode::Char('j') => app.move_by(1),
                KeyCode::Char('r') if queue.is_none() => {
                    queue = Some(Query::start(host, slurm::QUEUE)?);
                    app.status = "Refreshing…".into();
                }
                KeyCode::Char('e' | 'o') if app.selected().is_some() => {
                    app.stderr = key.code == KeyCode::Char('e') && !app.stderr;
                    app.schedule_preview();
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let host = env::var("SLURM_HOST").unwrap_or_default();
    if host.is_empty() {
        return Err(io::Error::other("Set SLURM_HOST to your SSH alias"));
    }
    let prefix = env::var("SLURM_JOB_PREFIX").unwrap_or_default();
    ratatui::run(|terminal| run(terminal, &host, &prefix))
}

#[test]
fn keep_selection_on_refresh() {
    let mut app = App::default();
    app.replace(slurm::jobs("1|RUNNING|0|n|same\n2|RUNNING|0|n|same", ""));
    app.move_by(1);
    app.replace(slurm::jobs("2|RUNNING|0|n|same\n1|RUNNING|0|n|same", ""));
    assert_eq!(app.selected().unwrap().id, "2");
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
    assert!(app.due.is_some());
    app.preview = "old output".into();
    app.stderr = true;
    app.move_by(1);
    assert!(!app.stderr);
    assert!(app.due.is_none());
    assert_eq!(app.preview, "Waiting · Priority");
}
