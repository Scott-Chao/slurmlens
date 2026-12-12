//! Render the job list and its keyboard controls.

use crate::App;
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout},
    style::Stylize,
    text::Line,
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap},
};

/// Lay out the dashboard within the current terminal size.
pub fn draw(frame: &mut Frame, host: &str, app: &mut App) {
    let list = if app.reader.is_some() {
        Length(0)
    } else {
        Fill(1)
    };
    let [header, area, preview, footer] =
        Layout::vertical([Length(1), list, Fill(1), Length(1)]).areas(frame.area());
    let status = if !app.queue.error.is_empty() {
        format!("Error · {}", app.queue.error)
    } else if app.queue.updated.is_empty() {
        "Refreshing…".into()
    } else if !app.history.error.is_empty() {
        format!("History unavailable · {}", app.history.error)
    } else if app.jobs.is_empty() && app.history.updated.is_empty() {
        "Loading history…".into()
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
            if app.filter.is_empty() {
                String::new()
            } else {
                format!(" /{} · {} matches", app.filter, app.jobs.len())
            }
            .cyan(),
        ]),
        header,
    );
    if app.reader.is_none() {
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
                _ if job.failed() => job.state.as_str().red(),
                "PENDING" | "ACCOUNTING" => job.state.as_str().yellow(),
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
    }
    if let Some(job) = app.selected() {
        let preview = if !job.end.is_empty() || job.state == "ACCOUNTING" {
            let [info, body] = Layout::vertical([Length(1), Fill(1)]).areas(preview);
            let detail = if job.end.is_empty() {
                " Waiting for accounting".into()
            } else {
                format!(
                    " {} · exit {} · ended {} · {}",
                    job.state, job.exit, job.end, job.workdir
                )
            };
            frame.render_widget(Line::from(detail), info);
            body
        } else {
            preview
        };
        let stream = if job.state == "PENDING" {
            "pending"
        } else if app.stderr {
            "stderr"
        } else {
            "stdout"
        };
        let mut title = Line::from(format!(" {} · {stream} ", job.id).cyan().bold());
        if app.reader.as_ref().is_some_and(|r| r.paused.is_some()) {
            title.push_span("· PAUSED ".yellow());
        } else if !app.log.updated.is_empty() {
            title.push_span(format!("· {} ", app.log.updated));
        }
        if !app.log.error.is_empty() {
            title.push_span(format!("· Error: {} ", app.log.error).yellow());
        } else {
            title.push_span(format!("· {} ", job.name).cyan());
        }
        let block = Block::default().borders(Borders::TOP).title(title);
        if let Some(reader) = &mut app.reader {
            let text = reader
                .paused
                .as_ref()
                .map_or(&app.preview, |(_, text)| text);
            let paragraph = Paragraph::new(text.as_str()).wrap(Wrap { trim: false });
            reader.page = preview.height.saturating_sub(1) as usize;
            reader.bottom = paragraph
                .line_count(preview.width)
                .saturating_sub(reader.page);
            let top = if let Some((offset, _)) = &reader.paused {
                (*offset).min(reader.bottom)
            } else {
                reader.bottom
            };
            frame.render_widget(
                paragraph
                    .block(block)
                    .scroll((top.min(u16::MAX as usize) as u16, 0)),
                preview,
            );
        } else {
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
    }
    if app.search.is_some() {
        let input = format!(" /{}▏  Enter apply   Esc cancel", app.filter);
        frame.render_widget(Line::from(input).yellow(), footer);
        return;
    }
    let help = if app.reader.is_some() {
        " ↑↓ scroll   PgUp/PgDn page   g/G top/end   e stream   Esc/q back"
    } else {
        " ↑↓ select   / filter   Enter expand   e stdout/stderr   r refresh   q quit"
    };
    frame.render_widget(Line::from(help).cyan(), footer);
}
