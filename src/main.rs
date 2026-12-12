//! Dashboard state, keyboard input and the terminal event loop.

mod slurm;
mod ui;

use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    widgets::TableState,
};
use slurm::{Job, Query};
use std::{env, io, time::Duration};

/// Owns the loaded snapshots, visible selection and refresh timers for one terminal session.
#[derive(Default)]
struct App {
    jobs: Vec<Job>,
    table: TableState,
    status: String,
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
            .and_then(|old| jobs.iter().position(|job| job.id == old.id))
            .unwrap_or(0);
        self.table.select((!jobs.is_empty()).then_some(index));
        self.status = if jobs.is_empty() {
            "No matching jobs".into()
        } else {
            String::new()
        };
        self.jobs = jobs;
    }

    /// Move the cursor within the current job list.
    fn move_by(&mut self, delta: isize) {
        if let Some(index) = self.table.selected() {
            self.table.select(Some(
                index.saturating_add_signed(delta).min(self.jobs.len() - 1),
            ));
        }
    }
}

/// Process input and collect SSH results without blocking on the remote queue.
fn run(terminal: &mut DefaultTerminal, host: &str, prefix: &str) -> io::Result<()> {
    let mut app = App::default();
    let mut queue = None;
    let mut refresh = true;
    loop {
        if refresh {
            queue = Some(Query::start(host, slurm::QUEUE)?);
            app.status = "Refreshing…".into();
            refresh = false;
        }
        terminal.draw(|frame| ui::draw(frame, host, &mut app))?;
        while queue.is_some() {
            if let Some(result) = Query::poll(&mut queue) {
                match result {
                    Ok(output) => app.replace(slurm::jobs(&output, prefix)),
                    Err(error) => app.status = format!("Queue unavailable · {error}"),
                }
                terminal.draw(|frame| ui::draw(frame, host, &mut app))?;
                break;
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
                KeyCode::Char('r') if queue.is_none() => refresh = true,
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
