//! Show changes since the previous successful visit.

use crate::{
    App,
    activity::{KINDS, Kind},
    slurm,
    theme::*,
};
use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Rect},
    style::{Color, Style, Stylize},
    text::Line,
    widgets::{Block, BorderType, Cell, Paragraph, Row, Table, Wrap},
};

fn color(kind: Kind) -> Color {
    match kind {
        Kind::Submitted => BLUE,
        Kind::Started => Color::Rgb(125, 207, 255),
        Kind::Completed => GREEN,
        Kind::Failed => RED,
        Kind::Cancelled => MUTED,
        Kind::Accounting => AMBER,
    }
}

/// Render filtered events with their time range and any gaps in coverage.
pub fn draw(frame: &mut Frame, area: Rect, footer: Rect, app: &mut App) {
    let a = &mut app.activity;
    let width = usize::from(area.width);
    let offset = a.offset.unwrap_or(time::UtcOffset::UTC);
    let now = a.queue_at.max(a.history_at);
    let start = a.since().max(a.floor());
    let partial = a.since() < a.floor();
    let mut info = Line::from(" ".to_owned());
    if a.baseline.is_none() {
        if !app.queue.error.is_empty() || !app.history.error.is_empty() {
            info.push_span("Comparison unavailable · Tab to view jobs".fg(AMBER));
        } else {
            info.push_span("Loading queue and accounting…".fg(MUTED));
        }
    } else {
        let stamp = slurm::timestamp(start, offset);
        let since = stamp.get(5..16).unwrap_or("").replace('T', " ");
        let elapsed = (now - start).max(0);
        let label = if partial {
            "Last 24h · partial coverage".to_owned()
        } else {
            format!(
                "Since {since} · {}h {:02}m",
                elapsed / 3600,
                elapsed % 3600 / 60
            )
        };
        info.push_span(label.bold());
        if a.reset {
            info.push_span("   Resetting…".fg(AMBER));
        } else if a.first && width > 55 {
            info.push_span("   First visit".fg(MUTED));
        }
        if width >= 81 {
            info.push_span(
                format!(
                    "   Cluster time {:+03}:{:02}",
                    offset.whole_hours(),
                    offset.minutes_past_hour().abs()
                )
                .fg(MUTED),
            );
        }
    }
    let mut status = vec![info];
    if !a.warning.is_empty() {
        status.push(Line::from(format!(" {}", a.warning)).fg(AMBER));
    }
    if a.incomplete {
        status.push(Line::from(" Some event times are unavailable").fg(AMBER));
    }
    if let Some(n) = a.counts.get(&Kind::Accounting) {
        status.push(Line::from(format!(" {n} awaiting accounting")).fg(AMBER));
    }
    if a.baseline.is_some() && (!a.first || !a.counts.is_empty() || a.filter.is_some()) {
        let mut filters = Line::from(" ");
        let all: usize = a.counts.values().sum();
        for kind in std::iter::once(None).chain(KINDS.map(Some)) {
            let (name, n, c) = if let Some(k) = kind {
                (k.label(), a.counts.get(&k).copied().unwrap_or(0), color(k))
            } else {
                ("All", all, TEXT)
            };
            let label = format!(" {name} {n} ");
            if filters.width() + label.len() > width {
                status.push(filters);
                filters = Line::from(" ");
            }
            if kind == a.filter {
                filters.push_span(label.bg(SELECTED).fg(c).bold());
            } else {
                filters.push_span(label.fg(if n == 0 { MUTED } else { c }));
            }
        }
        status.push(filters);
    }
    let info = Paragraph::new(status).wrap(Wrap { trim: false });
    let rows = info
        .line_count(area.width)
        .min(usize::from(area.height.saturating_sub(3))) as u16;
    let [summary, body] = Layout::vertical([Length(rows), Fill(1)]).areas(area);
    frame.render_widget(info, summary);
    let mut panel = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(BLUE)
        .title(" Activity ".fg(BLUE).bold());
    if width >= 42 && !app.history.updated.is_empty() {
        panel = panel.title(
            Line::from(format!(" History {} ", app.history.updated))
                .fg(MUTED)
                .right_aligned(),
        );
    }
    if a.events.is_empty() {
        let msg = if !app.queue.error.is_empty() || !app.history.error.is_empty() || a.incomplete {
            "Incomplete data · r to refresh"
        } else if a.baseline.is_none() {
            "Waiting for the first snapshot…"
        } else if a.filter.is_some() {
            "No matching events"
        } else if a.first {
            "Tracking from this visit · Tab to view jobs"
        } else {
            "No changes in the observed window"
        };
        frame.render_widget(
            Paragraph::new(format!("\n {msg}"))
                .fg(MUTED)
                .wrap(Wrap { trim: false })
                .block(panel),
            body,
        );
    } else {
        let wide = width >= 70;
        let mut widths = vec![
            Length(if wide { 14 } else { 8 }),
            Length(11),
            Length(13),
            Fill(1),
        ];
        let mut labels = vec!["TIME", "EVENT", "JOB ID", "NAME"];
        if wide {
            widths.push(Length(15));
            labels.push("LATEST STATE");
        }
        let event_rows = a.events.iter().map(|e| {
            let date = slurm::timestamp(e.at, offset);
            let stamp = if e.kind == Kind::Accounting {
                "—".into()
            } else if wide {
                date.get(5..19).unwrap_or("").replace('T', " ")
            } else {
                date.get(11..19).unwrap_or("").into()
            };
            let mut fields = vec![
                Cell::from(stamp).fg(MUTED),
                Cell::from(e.kind.label()).fg(color(e.kind)),
                Cell::from(e.id.as_str()),
                Cell::from(e.name.as_str()),
            ];
            if wide {
                fields.push(Cell::from(e.state.as_str()).fg(MUTED));
            }
            Row::new(fields)
        });
        let mut table = Table::new(event_rows, widths)
            .block(panel)
            .header(Row::new(labels).fg(MUTED))
            .highlight_symbol("› ".fg(BLUE))
            .row_highlight_style(Style::new().bg(SELECTED).bold());
        if width >= 90 {
            table = table.column_spacing(2);
        }
        frame.render_stateful_widget(table, body, &mut a.table);
    }
    let mut hints = Line::default();
    if a.selected().is_some_and(|e| e.late) {
        hints.push_span(" Late record ".fg(AMBER));
    }
    for (key, label) in [
        ("Tab", "Jobs"),
        ("←→", "filter"),
        ("↑↓", "select"),
        ("Enter", "job"),
        ("C", "reset"),
        ("d", "details"),
        ("r", "refresh"),
        ("q", "quit"),
    ] {
        if hints.width() + key.chars().count() + label.len() + 3 > width {
            break;
        }
        hints.push_span(format!(" {key}").fg(BLUE).bold());
        hints.push_span(format!(" {label} ").fg(MUTED));
    }
    frame.render_widget(hints, footer);
}

#[test]
fn activity_filters_and_opens_the_exact_failed_task() {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};
    let mut app = App::default();
    app.activity.visible = true;
    app.activity.queue_at = 1797090000;
    app.activity
        .history_header("user|lab\n1797090000|+0800\n")
        .unwrap();
    app.activity.update(&[], &[], None);
    app.activity.warning.clear();
    app.activity.queue_at += 200;
    app.activity.history_at += 200;
    app.queue.updated = "12:30:00".into();
    app.history.updated = "12:29:59".into();
    app.filter = "other".into();
    app.recent = slurm::history(
        "2_1|FAILED|2|n|1797090100|1:0|gpu|1797090001|1797090002|1||/work|test
2_2|COMPLETED|2|n|1797090101|0:0|gpu|1797090001|1797090003|1||/work|other",
        "",
    );
    app.merge();
    app.activity.update(&app.live, &app.recent, None);
    for width in [100, 80, 48] {
        let mut terminal = Terminal::new(TestBackend::new(width, 16)).unwrap();
        terminal
            .draw(|f| super::ui::draw(f, "host", &mut app))
            .unwrap();
        let rows: Vec<String> = terminal
            .backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|r| r.iter().map(|c| c.symbol()).collect())
            .collect();
        let text = rows.join("\n");
        assert!(text.contains("Activity") && text.contains("Failed 1") && text.contains("2_1"));
    }
    app.activity_key(KeyCode::Left);
    app.activity_key(KeyCode::Left);
    assert_eq!(app.activity.filter, Some(Kind::Failed));
    app.activity_key(KeyCode::Enter);
    assert!(!app.activity.visible && app.stderr);
    assert_eq!(app.selected().unwrap().id, "2_1");
    app.change_tab(-1);
    assert_eq!(app.filter, "other");
    assert_eq!(app.selected().unwrap().id, "2_2");
    assert_eq!(app.activity.selected().unwrap().id, "2_1");
}
