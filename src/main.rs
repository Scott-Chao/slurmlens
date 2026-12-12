//! Terminal lifecycle and event loop. App owns input, scheduling and rendering.
mod activity;
mod app;
mod config;
mod gpu;
mod highlights;
mod refresh;
mod resources;
mod slurm;
mod theme;
mod visits;

use app::{App, ui};
use config::Config;
use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyEventKind},
};
use slurm::Connection;
use std::io;

/// Poll SSH results before drawing, then sleep until input arrives or the earliest timer
/// expires. A timer wakeup alone does not require a redraw.
fn run(terminal: &mut DefaultTerminal, config: &Config) -> io::Result<()> {
    let connection = Connection::new(&config.host)?;
    let mut app = App::new(config);
    let mut redraw = true;
    loop {
        if app.tick(&connection, config) || redraw {
            terminal.draw(|frame| ui::draw(frame, &config.host, &mut app))?;
        }
        if let Some(wait) = app.next_wait()
            && !event::poll(wait)?
        {
            redraw = false;
            continue;
        }
        redraw = true;
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
            && app.handle_key(key).is_break()
        {
            break;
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
