//! Render the job list and its keyboard controls.

use crate::{App, Job, theme::*};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::{Color, Style, Stylize},
    text::Line,
    widgets::{Block, Borders, Cell, Padding, Paragraph, Row, Table, Wrap},
};

/// Lay out the dashboard within the current terminal size.
pub fn draw(frame: &mut Frame, host: &str, app: &mut App) {
    let area = frame.area();
    frame
        .buffer_mut()
        .set_style(area, Style::new().bg(BACKGROUND).fg(TEXT));
    let list = if app.reader.is_some() {
        0
    } else {
        let overhead = if area.height >= 18 { 3 } else { 2 };
        (area.height.saturating_sub(2) / 2).min((app.jobs.len() as u16).saturating_add(overhead))
    };
    let [header, table, preview, footer] =
        Layout::vertical([Length(1), Length(list), Fill(1), Length(1)]).areas(area);
    draw_header(frame, header, host, app);
    if list > 0 {
        draw_jobs(frame, table, app);
    }
    draw_preview(frame, preview, app);
    draw_footer(frame, footer, app);
}

fn panel(frame: &Frame, focused: bool) -> Block<'static> {
    let block = if frame.area().height >= 18 {
        Block::bordered().border_type(ratatui::widgets::BorderType::Rounded)
    } else {
        Block::new().borders(Borders::TOP)
    };
    block.border_style(if focused { BLUE } else { EDGE })
}

/// Display the host and current refresh status.
fn draw_header(frame: &mut Frame, area: Rect, host: &str, app: &App) {
    let mut line = Line::from(vec![" SlurmLens  ".fg(TEXT).bold(), host.fg(MUTED)]);
    let status = if !app.queue.error.is_empty() {
        format!("Queue {} · {}", app.queue.updated, app.queue.error)
    } else if !app.history.error.is_empty() {
        format!(
            "History unavailable · {} {}",
            app.history.updated, app.history.error
        )
    } else if app.queue.updated.is_empty() {
        "Refreshing…".into()
    } else if app.jobs.is_empty() && app.history.updated.is_empty() {
        "Loading history…".into()
    } else if app.jobs.is_empty() {
        "No matching jobs".into()
    } else {
        String::new()
    };
    if !status.is_empty() {
        line.push_span(format!("  {status}").fg(AMBER));
    } else {
        let count = |state: &str| app.jobs.iter().filter(|j| j.state == state).count();
        let failures = app.jobs.iter().filter(|j| j.failed()).count();
        let mut stats = Line::from(vec![
            format!("{} running  ", count("RUNNING")).fg(GREEN),
            format!("{} pending  ", count("PENDING")).fg(AMBER),
            format!("{failures} failed").fg(RED),
        ])
        .bold();
        if app.history.updated.is_empty() {
            stats.push_span("  history…".fg(MUTED));
        }
        let width = area.width as usize;
        let clock = format!("   {} ", app.queue.updated);
        if line.width() + stats.width() + 2 > width {
            stats = Line::from(format!("{} jobs", app.jobs.len()).fg(MUTED));
        }
        if line.width() + stats.width() + clock.len() + 2 <= width {
            stats.push_span(clock.fg(MUTED));
        }
        if line.width() + stats.width() + 2 <= width {
            let split = area.right() - stats.width() as u16;
            frame.render_widget(stats, Rect::new(split, area.y, area.right() - split, 1));
        }
    }
    frame.render_widget(line, area);
}

fn state_color(job: &Job) -> Color {
    match job.state.as_str() {
        "RUNNING" => GREEN,
        "PENDING" | "ACCOUNTING" => AMBER,
        _ if job.failed() => RED,
        "COMPLETED" | "CANCELLED" => MUTED,
        _ => BLUE,
    }
}

/// Fit columns to terminal width while retaining job identity and state.
fn draw_jobs(frame: &mut Frame, area: Rect, app: &mut App) {
    let position = app.table.selected().map_or(0, |i| i + 1);
    let index = format!(" {position}/{} ", app.jobs.len());
    let mut title = Line::from(" Jobs ".fg(BLUE).bold());
    if !app.filter.is_empty() {
        title.push_span(format!(" /{} ", app.filter).fg(AMBER));
    }
    let mut block = panel(frame, true);
    if title.width() + index.len() + 4 <= area.width as usize {
        block = block.title(Line::from(index.fg(MUTED)).right_aligned());
    }
    block = block.title(title);
    let width = block.inner(area).width;
    let mut widths = vec![Length(if width < 54 { 9 } else { 11 }), Fill(1), Length(13)];
    if width >= 55 {
        widths.push(Length(11));
    }
    if width >= 74 {
        widths.push(Length(14));
    }
    if width >= 108 {
        widths.push(Length(16));
    }
    let columns = widths.len();
    let rows = app.jobs.iter().map(|job| {
        let state = job.state.as_str().fg(state_color(job));
        let end = job.end.get(5..19).unwrap_or("").replace('T', " ");
        Row::new(
            [
                Cell::from(job.id.as_str()),
                job.name.as_str().into(),
                state.into(),
                Line::from(if job.state == "PENDING" {
                    "—"
                } else {
                    job.time.as_str()
                })
                .right_aligned()
                .into(),
                job.node.as_str().into(),
                end.into(),
            ]
            .into_iter()
            .take(columns),
        )
    });
    let labels = [
        "JOB ID",
        "NAME",
        "STATE",
        "ELAPSED",
        "NODE / REASON",
        "ENDED",
    ];
    let labels = labels.into_iter().take(columns).map(|label| {
        if label == "ELAPSED" {
            Line::from(label).right_aligned()
        } else {
            Line::from(label)
        }
    });
    let table = Table::new(rows, widths)
        .column_spacing(if width >= 74 { 2 } else { 1 })
        .block(block)
        .header(Row::new(labels).fg(MUTED))
        .highlight_symbol("› ".fg(BLUE).bold())
        .row_highlight_style(Style::new().bg(SELECTED).bold());
    frame.render_stateful_widget(table, area, &mut app.table);
}

/// Display the latest tail or the frozen reader snapshot. Update scrolling bounds using
/// rendered lines.
fn draw_preview(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(job) = app.selected() else { return };
    let stream = if job.state == "PENDING" {
        "pending"
    } else if app.stderr {
        "stderr"
    } else {
        "stdout"
    };
    let paused = app.reader.as_ref().is_some_and(|r| r.paused.is_some());
    let mut right = Line::from(format!(" {stream} ").fg(if app.stderr { AMBER } else { TEXT }));
    if paused {
        right.push_span(" PAUSED ".fg(AMBER).bold());
    } else if !app.log.updated.is_empty() && area.width >= 55 {
        right.push_span(format!(" {} ", app.log.updated).fg(MUTED));
    }
    let mut block = panel(frame, app.reader.is_some()).padding(Padding::horizontal(1));
    let detailed = area.height >= 10 && area.width >= 62;
    let meta = format!("{} · {}", job.id, job.name);
    if detailed {
        block = block.title(" Logs ".fg(BLUE).bold());
    } else {
        let title = if meta.chars().count() + right.width() + 6 <= area.width as usize {
            &meta
        } else {
            &job.id
        };
        block = block.title(format!(" {title} ").fg(BLUE).bold());
    }
    if !detailed && area.width as usize > job.id.len() + right.width() + 5 {
        block = block.title(right.clone().right_aligned());
    }
    let mut body = block.inner(area);
    frame.render_widget(block, area);
    if detailed {
        let [left, end] = Layout::horizontal([Fill(1), Length(right.width() as u16)])
            .areas(Rect::new(body.x, body.y, body.width, 1));
        frame.render_widget(Line::from(meta), left);
        frame.render_widget(right, end);
        body.y += 1;
        body.height = body.height.saturating_sub(1);
        if body.height >= 9 {
            frame.render_widget(Line::from("─".repeat(body.width as usize)).fg(EDGE), body);
            body.y += 1;
            body.height -= 1;
        }
    }
    if !job.end.is_empty() || job.state == "ACCOUNTING" {
        let [info, rest] = Layout::vertical([Length(1), Fill(1)]).areas(body);
        let detail = if job.end.is_empty() {
            " Waiting for accounting".into()
        } else if body.width < 72 {
            format!(" {} · exit {} · {}", job.state, job.exit, job.workdir)
        } else {
            format!(
                " {} · exit {} · ended {} · {}",
                job.state, job.exit, job.end, job.workdir
            )
        };
        frame.render_widget(Line::from(detail).bold(), info);
        body = rest;
    }
    if !app.log.error.is_empty() && app.log.error != app.preview {
        let [warning, rest] = Layout::vertical([Length(1), Fill(1)]).areas(body);
        frame.render_widget(Line::from(app.log.error.as_str()).fg(AMBER), warning);
        body = rest;
    }
    if let Some(reader) = &mut app.reader {
        let text = reader
            .paused
            .as_ref()
            .map_or(&app.preview, |(_, text)| text);
        let paragraph = Paragraph::new(text.as_str()).wrap(Wrap { trim: false });
        reader.page = body.height as usize;
        reader.bottom = paragraph.line_count(body.width).saturating_sub(reader.page);
        let top = reader
            .paused
            .as_ref()
            .map_or(reader.bottom, |(offset, _)| (*offset).min(reader.bottom));
        frame.render_widget(
            paragraph.scroll((top.min(u16::MAX as usize) as u16, 0)),
            body,
        );
    } else {
        let mut lines: Vec<_> = app
            .preview
            .lines()
            .rev()
            .take(body.height.min(80) as usize)
            .map(log_line)
            .collect();
        lines.reverse();
        frame.render_widget(Paragraph::new(lines), body);
    }
}

/// Style log output while preserving the original text for inspection.
fn log_line(text: &str) -> Line<'_> {
    let mut line = Line::default();
    let mut rest = text;
    if let Some(time) = text.get(..8)
        && time.bytes().enumerate().all(|(i, b)| {
            if i == 2 || i == 5 {
                b == b':'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        line.push_span(time.fg(MUTED));
        rest = &text[8..];
    }
    let (prefix, last) = rest.rsplit_once(' ').map_or(("", rest), |(_, last)| {
        (&rest[..rest.len() - last.len()], last)
    });
    let progress = last.strip_suffix('%').or_else(|| {
        last.split_once('/')
            .filter(|(_, d)| d.parse::<u64>().is_ok())
            .map(|(v, _)| v)
    });
    if progress.is_some_and(|v| v.parse::<u64>().is_ok()) {
        line.push_span(prefix);
        line.push_span(last.fg(BLUE).bold());
    } else {
        line.push_span(rest);
    }
    line
}

/// Prioritize shortcuts for the focused panel and fit hints to the available columns.
fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    if app.search.is_some() {
        let input = format!(" /{}▏  Enter apply   Esc cancel", app.filter);
        frame.render_widget(Line::from(input).fg(AMBER), area);
        return;
    }
    let keys: &[_] = if app.reader.is_some() {
        &[
            ("↑↓", "scroll"),
            ("g/G", "ends"),
            ("Esc", "back"),
            ("e", "stream"),
            ("PgUp/Dn", "page"),
            ("r", "refresh"),
        ]
    } else {
        &[
            ("↑↓", "select"),
            ("/", "filter"),
            ("Enter", "expand"),
            ("q", "quit"),
            ("e", "stream"),
            ("r", "refresh"),
        ]
    };
    let mut help = Line::default();
    for (key, label) in keys {
        let hint = format!(" {label} ");
        if help.width() + key.chars().count() + hint.len() + 2 > area.width as usize {
            break;
        }
        help.push_span(format!(" {key}").fg(BLUE).bold());
        help.push_span(hint.fg(MUTED));
    }
    frame.render_widget(help, area);
}

#[test]
fn log_styling_preserves_text() {
    for text in [
        "17:53:37  Processing batch  84/200",
        "10:12:02  100%",
        "日志 第 1/5",
        "",
    ] {
        assert_eq!(log_line(text).to_string(), text);
    }
}
