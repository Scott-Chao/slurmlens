//! Terminal lifecycle and event loop. App owns input, scheduling and rendering.
mod activity;
mod app;
mod config;
mod gpu;
mod highlights;
mod log;
mod refresh;
mod resources;
mod slurm;
mod theme;
mod visits;

use app::{App, ui};
use ratatui::{
    DefaultTerminal,
    crossterm::event::{self, Event, KeyEventKind},
};
use slurm::Connection;
use std::io;

/// Poll SSH results before drawing, then sleep until input arrives or the earliest timer
/// expires. A timer wakeup alone does not require a redraw.
fn run(
    terminal: &mut DefaultTerminal,
    host: &str,
    mut app: App,
    mut tick: impl FnMut(&mut App) -> bool,
) -> io::Result<()> {
    let mut redraw = true;
    loop {
        if tick(&mut app) || redraw {
            terminal.draw(|frame| ui::draw(frame, host, &mut app))?;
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
    let mut args = std::env::args_os().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some(arg), None) if arg == "--demo" => {
            return ratatui::run(|terminal| run(terminal, "DEMO", App::demo(), App::tick_demo));
        }
        (Some(arg), None) if arg == "--help" || arg == "-h" => {
            println!(
                "Usage: slurmlens [--demo]\n  --demo    Explore simulated jobs offline without SSH or configuration"
            );
            return Ok(());
        }
        (None, None) => {}
        _ => {
            eprintln!("Usage: slurmlens [--demo]");
            std::process::exit(2);
        }
    }
    let config = config::load().unwrap_or_else(|error| {
        eprintln!("slurmlens: {error}");
        std::process::exit(1);
    });
    let connection = Connection::new(&config.host)?;
    ratatui::run(|terminal| {
        run(terminal, &config.host, App::new(&config), |app| {
            app.tick(&connection, &config)
        })
    })
}
