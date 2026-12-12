//! Render the job list and its keyboard controls.

use crate::App;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout},
    style::Stylize,
    text::Line,
    widgets::{Block, Borders, Cell, Paragraph, Row, Table},
};

/// Lay out the dashboard within the current terminal size.
pub fn draw(frame: &mut Frame, host: &str, app: &mut App) {
    let [header, area, preview, footer] =
        Layout::vertical([Length(1), Fill(1), Fill(1), Length(1)]).areas(frame.area());
    let status = if !app.queue.error.is_empty() {
        format!("Error · {}", app.queue.error)
    } else if app.queue.updated.is_empty() {
        "Refreshing…".into()
    } else if app.jobs.is_empty() {
        "No matching jobs".into()
    } else {
        String::new()
    };
    frame.render_widget(
        Line::from(vec![
            " SlurmLens  ".cyan().bold(),
            host.into(),
            "   Queue ".into(),
            app.queue.updated.as_str().into(),
            "  ".into(),
            status.yellow(),
        ]),
        header,
    );
    let mut widths = vec![Length(13), Fill(1), Length(12)];
    if area.width >= 55 {
        widths.push(Length(12));
    }
    if area.width >= 75 {
        widths.push(Length(20));
    }
    let columns = widths.len();
    let rows = app.jobs.iter().map(|job| {
        let state = match job.state.as_str() {
            "RUNNING" => job.state.as_str().green(),
            "PENDING" => job.state.as_str().yellow(),
            _ => job.state.as_str().cyan(),
        };
        Row::new(
            [
                Cell::from(job.id.as_str()),
                job.name.as_str().into(),
                state.into(),
                job.time.as_str().into(),
                job.node.as_str().into(),
            ]
            .into_iter()
            .take(columns),
        )
    });
    let table = Table::new(rows, widths)
        .header(
            Row::new(
                ["JOB ID", "NAME", "STATE", "TIME", "NODE / REASON"]
                    .into_iter()
                    .take(columns),
            )
            .bold(),
        )
        .highlight_symbol("› ")
        .row_highlight_style(ratatui::style::Style::new().reversed());
    frame.render_stateful_widget(table, area, &mut app.table);
    if let Some(job) = app.selected() {
        let stream = if job.state == "PENDING" {
            "pending"
        } else if app.stderr {
            "stderr"
        } else {
            "stdout"
        };
        let mut title = Line::from(format!(" {} · {stream} ", job.id).cyan().bold());
        if !app.log.updated.is_empty() {
            title.push_span(format!("· {} ", app.log.updated));
        }
        if !app.log.error.is_empty() {
            title.push_span(format!("· Error: {} ", app.log.error).yellow());
        } else {
            title.push_span(format!("· {} ", job.name).cyan());
        }
        let block = Block::default().borders(Borders::TOP).title(title);
        let height = preview.height.saturating_sub(1).min(80);
        let mut lines: Vec<_> = app
            .preview
            .lines()
            .rev()
            .take(height as usize)
            .map(Line::from)
            .collect();
        lines.reverse();
        frame.render_widget(Paragraph::new(lines).block(block), preview);
    }
    frame.render_widget(
        Line::from(" ↑↓ select   e stdout/stderr   r refresh   q quit").cyan(),
        footer,
    );
}
