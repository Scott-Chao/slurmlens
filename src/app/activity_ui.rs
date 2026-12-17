//! Render the comparison window, highlights and event evidence from a single Activity snapshot.

use super::{App, mouse::Action};
use crate::{
    activity::{KINDS, Kind, WINDOWS},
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

fn group_label(k: &crate::highlights::Key) -> &'static str {
    match k.state.as_str() {
        "OUT_OF_MEMORY" => "OOM",
        "TIMEOUT" => "Timeout",
        "NODE_FAIL" => "Node failed",
        "BOOT_FAIL" => "Boot failed",
        "PREEMPTED" => "Preempted",
        _ => k.kind.label(),
    }
}

/// Describe the failure fields that distinguish otherwise similar groups.
fn evidence(k: &crate::highlights::Key) -> String {
    if !k.limit.is_empty() {
        format!("limit {}", k.limit)
    } else if !k.exit.is_empty() {
        format!("exit {}", k.exit)
    } else {
        String::new()
    }
}

/// Render grouped changes with the cluster clock and the current group selection.
fn highlights(
    frame: &mut Frame,
    area: Rect,
    h: &mut crate::highlights::Highlights,
    offset: time::UtcOffset,
) {
    let width = area.width;
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if h.focused { BLUE } else { EDGE })
        .padding(ratatui::widgets::Padding::right(1))
        .title(" Highlights · by name ".fg(BLUE).bold());
    if width >= 42 {
        let hint = if h.focused {
            format!(
                " {}/{} ",
                h.table.selected().unwrap_or(0) + 1,
                h.groups.len()
            )
        } else {
            format!(
                " s · {} {} ",
                h.groups.len(),
                if h.groups.len() == 1 {
                    "group"
                } else {
                    "groups"
                }
            )
        };
        block = block.title(Line::from(hint).fg(MUTED).right_aligned());
    }
    let mut widths = vec![Length(if width >= 66 { 16 } else { 14 }), Fill(1)];
    if width >= 66 {
        widths.push(Length(19));
    }
    if width >= 44 {
        widths.push(Length(if width >= 80 { 17 } else { 11 }));
    }
    let rows = h.groups.iter().map(|g| {
        let k = &g.key;
        let label = group_label(k);
        let detail = evidence(k);
        let clock = |at| {
            let date = slurm::timestamp(at, offset);
            date.get(11..if width >= 80 { 19 } else { 16 })
                .unwrap_or("—")
                .to_owned()
        };
        let mut cells = vec![
            Cell::from(format!("{:>3} {}", g.members.len(), label))
                .fg(color(k.kind))
                .bold(),
            Cell::from(k.name.as_str()),
        ];
        if width >= 66 {
            cells.push(Cell::from(detail).fg(MUTED));
        }
        if width >= 44 {
            cells.push(Cell::from(format!("{}–{}", clock(g.first), clock(g.last))).fg(MUTED));
        }
        Row::new(cells)
    });
    let table = Table::new(rows, widths).block(block).column_spacing(2);
    if h.focused {
        frame.render_stateful_widget(
            table
                .highlight_symbol("› ".fg(BLUE))
                .row_highlight_style(Style::new().bg(SELECTED)),
            area,
            &mut h.table,
        );
    } else {
        frame.render_widget(table, area);
    }
}

/// Allocate space between highlights and events according to focus. Report coverage gaps
/// alongside the comparison window.
pub fn draw(frame: &mut Frame, area: Rect, footer: Rect, app: &mut App) {
    let a = &mut app.activity;
    let width = usize::from(area.width);
    let offset = a.offset.unwrap_or(time::UtcOffset::UTC);
    let now = a.queue_at.max(a.history_at);
    let start = a
        .hours
        .map_or_else(|| a.since().max(a.floor()), |h| now - h * 3600);
    let partial = a.since() < a.floor();
    let mut info = Line::from(" ".to_owned());
    if a.baseline.is_none() {
        if a.history_at > 0 {
            info.push_span("Known history · last-visit comparison pending".fg(AMBER));
        } else if !app.queue.error.is_empty() || !app.history.error.is_empty() {
            info.push_span("Comparison unavailable · Tab to view jobs".fg(AMBER));
        } else {
            info.push_span("Loading queue and accounting…".fg(MUTED));
        }
    } else {
        let stamp = slurm::timestamp(start, offset);
        let since = stamp.get(5..16).unwrap_or("").replace('T', " ");
        let elapsed = (now - start).max(0);
        let label = if let Some(hours) = a.hours {
            format!("Last {hours}h · since {since}")
        } else if partial {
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
        } else if a.first && a.hours.is_none() && width > 55 {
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
    // Only the top portion of the status block survives on short terminals.
    let limit = area.height.saturating_sub(3);
    let status_row = |lines: &[Line<'_>]| {
        let offset = Paragraph::new(lines.to_vec())
            .wrap(Wrap { trim: false })
            .line_count(area.width);
        area.rows()
            .take(limit as usize)
            .nth(offset)
            .unwrap_or_default()
    };
    let mut status = vec![info];
    if a.baseline.is_some() {
        let mut windows = Line::from(" t/T ".fg(BLUE).bold());
        let mut row = status_row(&status);
        app.targets.shortcut(row, 1, 3, "t/T");
        for hours in WINDOWS {
            let label = match hours {
                None if width >= 44 => " Since last visit ".to_owned(),
                None => " Visit ".to_owned(),
                Some(h) => format!(" {h}h "),
            };
            if windows.width() + label.len() > width {
                status.push(windows);
                windows = Line::from(" ");
                row = status_row(&status);
            }
            app.targets
                .add(row, windows.width(), label.len(), Action::Window(hours));
            windows.push_span(if a.hours == hours {
                label.bg(SELECTED).fg(BLUE).bold()
            } else {
                label.fg(MUTED)
            });
        }
        status.push(windows);
    }
    if !a.warning.is_empty() {
        status.push(Line::from(format!(" {}", a.warning)).fg(AMBER));
    }
    if a.incomplete {
        status.push(Line::from(" Some event times are unavailable").fg(AMBER));
    }
    if let Some(n) = a.counts.get(&Kind::Accounting) {
        status.push(Line::from(format!(" {n} awaiting accounting")).fg(AMBER));
    }
    if a.baseline.is_some()
        && (a.hours.is_some() || !a.first || !a.counts.is_empty() || a.filter.is_some())
    {
        let mut filters = Line::from(" ");
        let mut row = status_row(&status);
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
                row = status_row(&status);
            }
            app.targets
                .add(row, filters.width(), label.len(), Action::Filter(kind));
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
    let groups = &mut a.highlights;
    let summary_height = if groups.groups.is_empty() || groups.opened {
        0
    } else if groups.focused {
        body.height.min(groups.groups.len().min(8) as u16 + 2)
    } else if body.height >= 8 {
        body.height
            .saturating_sub(5)
            .min(groups.groups.len().min(3) as u16 + 2)
    } else {
        0
    };
    let [highlights_area, body] = Layout::vertical([Length(summary_height), Fill(1)]).areas(body);
    app.targets
        .panel(highlights_area, super::mouse::Panel::Highlights);
    app.targets.panel(body, super::mouse::Panel::Events);
    app.list_page = if groups.focused {
        highlights_area.height.saturating_sub(2)
    } else {
        body.height.saturating_sub(3)
    }
    .max(1);
    if summary_height > 0 {
        highlights(frame, highlights_area, groups, offset);
        let rows = highlights_area.inner(ratatui::layout::Margin::new(1, 1));
        let first = if groups.focused {
            groups.table.offset()
        } else {
            0
        };
        app.targets
            .rows(rows, first, groups.groups.len(), Action::Group);
        app.targets.add(
            highlights_area,
            0,
            width,
            Action::Key(ratatui::crossterm::event::KeyCode::Char('s')),
        );
    }
    let title = if let Some(group) = groups.selected().filter(|_| groups.opened) {
        let mut title = format!(" {} {} ", group.members.len(), group_label(&group.key));
        let detail = evidence(&group.key);
        if !detail.is_empty() {
            title.push_str(&format!("· {detail} "));
        }
        title.push_str(&format!("· {} ", group.key.name));
        title
    } else {
        " Activity ".into()
    };
    let mut panel = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if groups.focused { EDGE } else { BLUE })
        .title(title.clone().fg(BLUE).bold());
    if width >= title.len() + 30 && !app.history.updated.is_empty() {
        panel = panel.title(
            Line::from(format!(" History {} ", app.history.updated))
                .fg(MUTED)
                .right_aligned(),
        );
    }
    if body.height < 3 {
        // The focused highlights fill very short terminals.
    } else if a.events.is_empty() {
        let msg = if !app.queue.error.is_empty() || !app.history.error.is_empty() || a.incomplete {
            "Incomplete data · r to refresh"
        } else if a.baseline.is_none() {
            "Waiting for the first snapshot…"
        } else if a.filter.is_some() {
            "No matching events"
        } else if a.first && a.hours.is_none() {
            "Tracking from this visit · T for the last 24h · Tab for Jobs"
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
        let mut state = a.table;
        let event_rows = a.visible_events().map(|e| {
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
        if a.highlights.focused {
            table = table
                .row_highlight_style(Style::default())
                .highlight_symbol("  ");
        }
        frame.render_stateful_widget(table, body, &mut state);
        a.table = state;
        let inner = body.inner(ratatui::layout::Margin::new(1, 1));
        let [_, rows] = Layout::vertical([Length(1), Fill(1)]).areas(inner);
        app.targets.rows(
            rows,
            state.offset(),
            a.visible_events().len(),
            Action::Event,
        );
    }
    let mut hints = Line::default();
    if !a.highlights.focused && a.selected().is_some_and(|e| e.late) {
        hints.push_span(" Late record ".fg(AMBER));
    }
    let keys: &[(&str, &str)] = if a.highlights.focused {
        &[
            ("↑↓", "select"),
            ("Enter", "open group"),
            ("Esc", "events"),
            ("←→", "filter"),
            ("Tab", "Jobs"),
        ]
    } else if a.highlights.opened {
        &[
            ("Esc", "back"),
            ("↑↓", "select"),
            ("Enter", "job"),
            ("d", "details"),
            ("r", "refresh"),
        ]
    } else {
        &[
            ("s", "summary"),
            ("Tab", "Jobs"),
            ("←→", "filter"),
            ("↑↓", "select"),
            ("Enter", "job"),
            ("C", "reset"),
            ("d", "details"),
            ("r", "refresh"),
            ("q", "quit"),
        ]
    };
    let keys = if keys[0].0 == "s" && a.highlights.groups.is_empty() {
        &keys[1..]
    } else {
        keys
    };
    app.targets.hints(footer, &mut hints, keys);
    frame.render_widget(hints, footer);
}

#[test]
fn activity_filters_and_opens_the_exact_failed_task() {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};
    let mut app = App::default();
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
        assert!(!text.contains("Highlights"));
    }
    assert!(app.handle_key(KeyCode::Left.into()).is_continue());
    assert!(app.handle_key(KeyCode::Left.into()).is_continue());
    assert_eq!(app.activity.filter, Some(Kind::Failed));
    assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
    assert!(app.tab == super::Tab::Jobs && app.stderr);
    assert_eq!(app.selected().unwrap().id, "2_1");
    app.show_tab(super::Tab::Activity);
    assert_eq!(app.filter, "other");
    assert_eq!(app.selected().unwrap().id, "2_2");
    assert_eq!(app.activity.selected().unwrap().id, "2_1");
}

#[test]
fn drill_into_repeated_failures_and_keep_selection_across_refresh() {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};
    let mut app = App::default();
    app.activity.queue_at = 1797090000;
    app.activity
        .history_header("user|lab\n1797090000|+0800\n")
        .unwrap();
    app.activity.update(&[], &[], None);
    app.activity.warning.clear();
    app.activity.first = false;
    app.activity.history_at += 5000;
    app.activity.queue_at += 5000;
    app.queue.updated = "00:58:00".into();
    app.history.updated = "00:57:59".into();
    app.recent = slurm::history(
        "2_1|FAILED|2|n|1797090100|1:0|gpu|1797090001|1797090002|1||/work|probe-score
2_2|FAILED|2|n|1797091200|1:0|gpu|1797090001|1797090003|1||/work|probe-score
2_3|FAILED|2|n|1797091201|2:0|gpu|1797090001|1797090003|1||/work|probe-score
3_1|TIMEOUT|2|n|1797090080|0:0|gpu|1797080001|1797080003|01:00:00||/work|train-7b
3_2|TIMEOUT|2|n|1797090090|0:0|gpu|1797080001|1797080003|01:00:00||/work|train-7b
4_1|COMPLETED|2|n|1797090100|0:0|gpu|1797080001|1797080003|1||/work|eval-batch
4_2|COMPLETED|2|n|1797090102|0:0|gpu|1797080001|1797080003|1||/work|eval-batch",
        "",
    );
    app.merge();
    app.activity.update(&app.live, &app.recent, None);
    let render = |app: &mut App, width: u16, height| {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| super::ui::draw(f, "host", app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|r| r.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let all = render(&mut app, 80, 22);

    assert!(all.contains("2 Failed") && all.contains("exit 1:0") && all.contains("limit 01:00:00"));
    assert_eq!(app.activity.highlights.groups.len(), 3);
    assert!(app.handle_key(KeyCode::Char('s').into()).is_continue());
    let narrow = render(&mut app, 48, 13);

    assert!(narrow.contains("Highlights") && narrow.contains("probe-score"));
    assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
    let group = render(&mut app, 80, 16);
    assert!(group.contains("exit 1:0"));
    assert!(group.contains("2_1") && group.contains("2_2") && !group.contains("2_3"));
    assert!(app.handle_key(KeyCode::Down.into()).is_continue());
    assert_eq!(app.activity.selected().unwrap().id, "2_1");
    app.recent.extend(slurm::history(
        "2_4|FAILED|2|n|1797092000|1:0|gpu|1797090001|1797090003|1||/work|probe-score",
        "",
    ));
    app.activity.update(&app.live, &app.recent, None);
    assert_eq!(app.activity.visible_events().count(), 3);
    assert_eq!(app.activity.selected().unwrap().id, "2_1");
    assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
    assert!(app.stderr && app.tab == super::Tab::Jobs);
    assert_eq!(app.selected().unwrap().id, "2_1");
    app.show_tab(super::Tab::Activity);
    assert_eq!(app.activity.selected().unwrap().id, "2_1");
    assert!(app.handle_key(KeyCode::Esc.into()).is_continue());
    assert!(app.activity.highlights.focused);
    assert!(app.handle_key(KeyCode::Esc.into()).is_continue());
    assert_eq!(app.activity.selected().unwrap().id, "2_1");
    assert!(app.handle_key(KeyCode::Right.into()).is_continue());
    assert_eq!(app.activity.filter, Some(Kind::Submitted));
    assert_eq!(app.activity.highlights.groups.len(), 1);
}
