//! Shared dashboard layout and Jobs panels. Activity and Resources draw their own content.

use super::{
    App, Tab,
    mouse::{Action, Panel},
};
use crate::{slurm::Job, theme::*};
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::{Constraint::*, Layout, Rect},
    style::{Color, Style, Stylize},
    text::Line,
    widgets::{Block, Borders, Cell, Padding, Paragraph, Row, Table, Wrap},
};

/// Render shared status and tabs, then give the active page the remaining viewport.
pub fn draw(frame: &mut Frame, host: &str, app: &mut App) {
    app.targets.clear();
    let area = frame.area();
    frame
        .buffer_mut()
        .set_style(area, Style::new().bg(BACKGROUND).fg(TEXT));
    let [header, tabs, content, footer] =
        Layout::vertical([Length(1), Length(1), Fill(1), Length(1)]).areas(area);
    draw_header(frame, header, host, app);
    let tab = |label: &'static str, active: bool| {
        if active {
            label.bg(SELECTED).fg(BLUE).bold()
        } else {
            label.fg(MUTED)
        }
    };
    let failures = app.activity.new_failures;
    let mut tabs_line = Line::from(" ");
    for (page, label, gap) in [
        (Tab::Activity, " Activity ", " "),
        (Tab::Jobs, " Jobs ", "  "),
        (Tab::Resources, " Resources ", ""),
    ] {
        let x = tabs_line.width();
        tabs_line.push_span(tab(label, app.tab == page));
        if page == Tab::Activity && failures > 0 {
            tabs_line.push_span(format!("({failures}) ").fg(RED).bold());
        }
        app.targets
            .add(tabs, x, tabs_line.width() - x, Action::Tab(page));
        tabs_line.push_span(gap);
    }
    if app.pending_g {
        tabs_line.push_span("   g".fg(MUTED));
    } else if app.count > 0 {
        tabs_line.push_span(format!("   {}", app.count).fg(MUTED));
    }
    frame.render_widget(tabs_line, tabs);
    app.list_page = 1;
    match app.tab {
        Tab::Activity => return super::activity_ui::draw(frame, content, footer, app),
        Tab::Resources => {
            app.targets.panel(content, Panel::Resources);
            return super::resource_ui::draw(
                frame,
                content,
                footer,
                &mut app.resources,
                &app.queue,
                &mut app.targets,
            );
        }
        Tab::Jobs => {}
    }
    let list = if app.reader.is_some() {
        0
    } else {
        let overhead = if area.height >= 18 { 3 } else { 2 };
        (content.height / 2).min(
            u16::try_from(app.visible.len())
                .unwrap_or(u16::MAX)
                .saturating_add(overhead),
        )
    };
    let [table, preview] = Layout::vertical([Length(list), Fill(1)]).areas(content);
    if list > 0 {
        app.targets.panel(table, Panel::Jobs);
        draw_jobs(frame, table, app);
    }
    if app.details.is_some() {
        app.targets.panel(preview, Panel::Details);
        draw_details(frame, preview, app);
    } else {
        app.targets.panel(preview, Panel::Log);
        draw_preview(frame, preview, app);
    }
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

/// Show queue health and counts for the current context, or cluster identity on Resources.
fn draw_header(frame: &mut Frame, area: Rect, host: &str, app: &App) {
    let mut line = Line::from(vec![" SlurmLens  ".fg(TEXT).bold(), host.fg(MUTED)]);
    if app.tab == Tab::Resources {
        if let Some(catalog) = &app.resources.catalog {
            line.push_span(format!("  {} @ {}", catalog.user, catalog.cluster).fg(TEXT));
        }
        frame.render_widget(line, area);
        return;
    }
    let status = if app.queue.has_error() {
        format!("Queue {} · {}", app.queue.updated, app.queue.error)
    } else if app.history.has_error() {
        format!(
            "History unavailable · {} {}",
            app.history.updated, app.history.error
        )
    } else if !app.queue.has_snapshot() {
        "Refreshing…".into()
    } else if app.tab == Tab::Jobs && app.visible.is_empty() && !app.history.has_snapshot() {
        "Loading history…".into()
    } else if app.tab == Tab::Jobs && app.visible.is_empty() {
        "No matching jobs".into()
    } else {
        String::new()
    };
    if !status.is_empty() {
        line.push_span(format!("  {status}").fg(AMBER));
    } else {
        let activity = app.tab == Tab::Activity;
        let total = if activity {
            app.live.len()
        } else {
            app.visible.len()
        };
        let count = |state: &str| {
            if activity {
                app.live.iter().filter(|j| j.state == state).count()
            } else {
                app.visible_jobs().filter(|j| j.state == state).count()
            }
        };
        let mut stats = Line::from(vec![
            format!("{} running  ", count("RUNNING")).fg(GREEN),
            format!("{} pending", count("PENDING")).fg(AMBER),
        ])
        .bold();
        if !app.history.has_snapshot() {
            stats.push_span("  history…".fg(MUTED));
        }
        let width = area.width as usize;
        let clock = format!("   {} ", app.queue.updated);
        if line.width() + stats.width() + 2 > width {
            stats = Line::from(format!("{total} jobs").fg(MUTED));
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
    let index = format!(" {position}/{} ", app.visible.len());
    let mut title = Line::from(
        if app.inspection.is_some() {
            " Jobs · Esc to Activity "
        } else {
            " Jobs "
        }
        .fg(BLUE)
        .bold(),
    );
    if app.inspection.is_some() {
        let border = usize::from(frame.area().height >= 18);
        app.targets.add(
            area,
            border + " Jobs · ".chars().count(),
            "Esc to Activity".len(),
            Action::Tab(Tab::Activity),
        );
    }
    if !app.filter.is_empty() {
        title.push_span(format!(" /{} ", app.filter).fg(AMBER));
    }
    let mut block = panel(frame, true);
    if title.width() + index.len() + 4 <= area.width as usize {
        block = block.title(Line::from(index.fg(MUTED)).right_aligned());
    }
    block = block.title(title);
    let inner = block.inner(area);
    app.list_page = inner.height.saturating_sub(1).max(1);
    let width = inner.width;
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
    let rows = app.visible.iter().map(|&i| {
        let job = &app.jobs[i];
        let state = job.state.as_str().fg(state_color(job));
        let end = job.end.get(5..19).unwrap_or("").replace('T', " ");
        Row::new(
            [
                Cell::from(job.id.as_str()),
                job.name.as_str().into(),
                state.into(),
                Line::from(if job.is_pending() {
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
    let [_, rows] = Layout::vertical([Length(1), Fill(1)]).areas(inner);
    app.targets
        .rows(rows, app.table.offset(), app.visible.len(), Action::Job);
}

fn known(value: &str) -> &str {
    match value {
        "" | "Unknown" | "N/A" | "(null)" => "—",
        other => other,
    }
}

/// Wrap long paths for the details panel without discarding their final components.
fn path_lines(label: &str, path: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut label = label;
    let clean = path.replace(char::is_control, " ");
    let mut rest = clean.as_str();
    let available = width.saturating_sub(12).max(4);
    while !rest.is_empty() {
        let mut used = 0;
        let mut end = 0;
        for grapheme in Line::from(rest).styled_graphemes(Style::default()) {
            used += Line::from(grapheme.symbol).width();
            if used > available {
                break;
            }
            end += grapheme.symbol.len();
        }
        if end == 0 {
            end = rest.len();
        }
        if end < rest.len()
            && let Some(slash) = rest[..end].rfind('/')
            && slash > 0
        {
            end = slash + 1;
        }
        lines.push(Line::from(vec![
            format!("{label:<12}").fg(MUTED),
            rest[..end].to_owned().fg(TEXT),
        ]));
        rest = &rest[end..];
        label = "";
    }
    lines
}

/// Combine recorded job fields with controller data and measure the scrollable area after
/// layout.
fn draw_details(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(job) = app.selected_index().map(|i| &app.jobs[i]) else {
        return;
    };
    let view = app.details.as_ref().unwrap();
    let refresh = &view.refresh;
    let mut block = panel(frame, app.reader.is_some())
        .padding(Padding::horizontal(1))
        .title(format!(" Details · {} ", job.id).fg(BLUE).bold());
    let status = if refresh.has_error() {
        "Unavailable"
    } else if !refresh.has_snapshot() {
        "Loading…"
    } else {
        &refresh.updated
    };
    if area.width as usize > job.id.len() + status.len() + 18 {
        block = block.title(Line::from(format!(" {status} ").fg(MUTED)).right_aligned());
    }
    let body = block.inner(area);
    frame.render_widget(block, area);
    if body.is_empty() {
        return;
    }
    let data = if !job.has_ended() {
        &view.data
    } else {
        &job.details
    };
    let cached = app.paths.get(job);
    let path = |stderr| {
        let current = if stderr {
            &view.data.stderr
        } else {
            &view.data.stdout
        };
        if current.is_empty() {
            cached.and_then(|p| p.stream(stderr)).unwrap_or_default()
        } else {
            current.as_str()
        }
    };
    let workdir = if data.workdir.is_empty() {
        cached.map_or("", |p| p.workdir.as_str())
    } else {
        &data.workdir
    };
    let state = if data.controller_state.is_empty() {
        &job.state
    } else {
        &data.controller_state
    };
    let pending = state == "PENDING";
    let gpus = crate::gpu::gpus(&data.tres)
        .map(|n| n.to_string())
        .unwrap_or_default();
    let width = usize::from(body.width);
    let field = |label: &str, value: &str| {
        Line::from(vec![
            format!("{label:<12}").fg(MUTED),
            known(value).to_owned().fg(TEXT),
        ])
    };
    let mut lines = vec![Line::from(vec![
        format!("{:<12}", job.state).fg(state_color(job)).bold(),
        job.name.clone().bold(),
    ])];
    if state != &job.state {
        lines.push(field("Controller", state));
    }
    let resources = if pending { "Requested" } else { "Allocated" };
    let mut resource_line = Line::from(format!("{resources:<12}").fg(MUTED));
    for (label, value) in [
        ("GPUs", gpus.as_str()),
        ("CPUs", data.resource("cpu")),
        ("Memory", data.resource("mem")),
    ] {
        let item_width = label.len() + 1 + known(value).len();
        if resource_line.width() > 12 {
            if resource_line.width() + 4 + item_width > width {
                lines.push(resource_line);
                resource_line = Line::from("            ");
            } else {
                resource_line.push_span("    ");
            }
        }
        resource_line.push_span(format!("{label} ").fg(MUTED));
        resource_line.push_span(known(value).to_owned().bold());
    }
    lines.push(resource_line);
    let mut pair = |mut left: Line<'static>, right: Line<'static>| {
        let column = width / 2;
        if width >= 66 && left.width() + 3 <= column && column + right.width() <= width {
            left.push_span(" ".repeat(column - left.width()));
            left.spans.extend(right.spans);
            lines.push(left);
        } else {
            lines.extend([left, right]);
        }
    };
    pair(
        field("Partition", &data.partition),
        field(if job.is_pending() { "Reason" } else { "Nodes" }, &job.node),
    );
    pair(
        field("Submitted", &data.submit),
        field(if pending { "Est. start" } else { "Started" }, &data.start),
    );
    pair(
        field("Time limit", &data.limit),
        field("Elapsed", &job.time),
    );
    if job.has_ended() {
        pair(field("Ended", &job.end), field("Exit code", &job.exit));
    }
    lines.push(Line::from("─".repeat(width)).fg(EDGE));
    for (label, value) in [
        ("WorkDir", workdir),
        ("stdout", path(false)),
        ("stderr", path(true)),
    ] {
        lines.extend(path_lines(label, known(value), width));
    }
    if app.paths.unavailable {
        lines.push(Line::from("Path cache unavailable · session only").fg(AMBER));
    } else if cached.is_some_and(|p| p.stream(false).is_some() || p.stream(true).is_some())
        && job.has_ended()
        && view.data.stdout.is_empty()
        && view.data.stderr.is_empty()
    {
        lines.push(Line::from("Log paths from local cache").fg(MUTED));
    }
    if refresh.has_error() {
        let error = if refresh.error.to_lowercase().contains("invalid job") {
            "Job no longer in controller · uncached paths unavailable"
        } else {
            &refresh.error
        };
        lines.push(Line::from(error).fg(AMBER));
        if refresh.has_snapshot() {
            lines.push(
                Line::from(format!("Last controller update · {}", refresh.updated)).fg(MUTED),
            );
        }
    }
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let page = body.height;
    let bottom = paragraph
        .line_count(body.width)
        .saturating_sub(page as usize)
        .min(u16::MAX as usize) as u16;
    let scroll = view.scroll.min(bottom);
    frame.render_widget(paragraph.scroll((scroll, 0)), body);
    let view = app.details.as_mut().unwrap();
    view.page = page;
    view.bottom = bottom;
    view.scroll = scroll;
}

/// Display the latest tail or the frozen reader snapshot. Update scrolling bounds using
/// rendered lines.
fn draw_preview(frame: &mut Frame, area: Rect, app: &mut App) {
    let Some(job) = app.selected_index().map(|i| &app.jobs[i]) else {
        return;
    };
    let stream = if job.is_pending() {
        "pending"
    } else if app.stderr {
        "stderr"
    } else {
        "stdout"
    };
    let paused = app
        .reader
        .as_ref()
        .unwrap_or(&app.preview_reader)
        .paused
        .is_some();
    let mut right = Line::from(format!(" {stream} ").fg(if app.stderr { AMBER } else { TEXT }));
    let mode_start = right.width();
    right.push_span(if app.raw_log {
        " · Raw".fg(MUTED)
    } else {
        " · Pretty".fg(MUTED)
    });
    let wrap_start = right.width();
    if app.reader.as_ref().is_some_and(|r| r.view.no_wrap) {
        right.push_span(" · No wrap".fg(MUTED));
    }
    let pause_start = right.width();
    if paused {
        right.push_span(" PAUSED ".fg(AMBER).bold());
    } else if app.log.has_snapshot() && area.width >= 55 {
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
    let controls = |targets: &mut super::mouse::Targets, rect: Rect| {
        let enabled = app.search.is_none()
            && !app
                .reader
                .as_ref()
                .is_some_and(|r| r.view.find.as_ref().is_some_and(|f| f.editing));
        if !enabled {
            return;
        }
        if !job.is_pending() {
            targets.add(rect, 0, mode_start, Action::Key(KeyCode::Char('e')));
        }
        targets.add(
            rect,
            mode_start,
            wrap_start - mode_start,
            Action::Key(KeyCode::Char('p')),
        );
        if pause_start > wrap_start {
            targets.add(
                rect,
                wrap_start,
                pause_start - wrap_start,
                Action::Key(KeyCode::Char('w')),
            );
        }
        if paused {
            targets.add(rect, pause_start, " PAUSED ".len(), Action::Resume);
        }
    };
    if !detailed && area.width as usize > job.id.len() + right.width() + 5 {
        let width = right.width() as u16;
        let x = area.right() - u16::from(frame.area().height >= 18) - width;
        if area.height > 0 {
            controls(&mut app.targets, Rect::new(x, area.y, width, 1));
        }
        block = block.title(right.clone().right_aligned());
    }
    let mut body = block.inner(area);
    frame.render_widget(block, area);
    if detailed {
        let [left, end] = Layout::horizontal([Fill(1), Length(right.width() as u16)])
            .areas(Rect::new(body.x, body.y, body.width, 1));
        frame.render_widget(Line::from(meta), left);
        controls(&mut app.targets, end);
        frame.render_widget(right, end);
        body.y += 1;
        body.height = body.height.saturating_sub(1);
        if body.height >= 9 {
            frame.render_widget(Line::from("─".repeat(body.width as usize)).fg(EDGE), body);
            body.y += 1;
            body.height -= 1;
        }
    }
    if job.has_ended() || job.state == "ACCOUNTING" {
        let [info, rest] = Layout::vertical([Length(1), Fill(1)]).areas(body);
        let detail = if !job.has_ended() {
            " Waiting for accounting".into()
        } else if body.width < 72 {
            format!(
                " {} · exit {} · {}",
                job.state, job.exit, job.details.workdir
            )
        } else {
            format!(
                " {} · exit {} · ended {} · {}",
                job.state, job.exit, job.end, job.details.workdir
            )
        };
        frame.render_widget(Line::from(detail).bold(), info);
        body = rest;
    }
    let error = (app.log.has_error()).then(|| {
        if job.has_ended()
            && !app.log.has_snapshot()
            && app.log.error.to_lowercase().contains("invalid job")
        {
            "Log path unavailable · job no longer in the controller"
        } else {
            &app.log.error
        }
    });
    let preview = app.reader.is_none();
    let reader = app.reader.as_mut().unwrap_or(&mut app.preview_reader);
    if !reader.has_snapshot(&app.preview) {
        let status = if job.is_pending() {
            Line::from(format!("Waiting · {}", job.node)).fg(MUTED)
        } else if let Some(error) = error {
            Line::from(error).fg(AMBER)
        } else if !app.log.has_snapshot() {
            Line::from("Loading…").fg(MUTED)
        } else {
            Line::from("Empty log · e switches stream").fg(MUTED)
        };
        frame.render_widget(Paragraph::new(status).wrap(Wrap { trim: false }), body);
        return;
    }
    if let Some(error) = error {
        let [warning, rest] = Layout::vertical([Length(1), Fill(1)]).areas(body);
        frame.render_widget(Line::from(error).fg(AMBER), warning);
        body = rest;
    }
    reader.draw(
        frame,
        body,
        &mut app.log_view,
        &app.preview,
        app.raw_log,
        preview,
    );
}

/// Prioritize shortcuts for the focused panel and fit hints to the available columns.
fn draw_footer(frame: &mut Frame, area: Rect, app: &mut App) {
    if app.details.is_none()
        && let Some(find) = app.reader.as_ref().and_then(|r| r.view.find.as_ref())
    {
        let mut prompt = find.prompt();
        let keys = if find.editing {
            [("Enter", "apply"), ("Esc", "cancel")]
        } else {
            [("n/N", "jump"), ("Esc", "close")]
        };
        app.targets.hints(area, &mut prompt, &keys);
        frame.render_widget(prompt, area);
        return;
    }
    if app.search.is_some() {
        let mut line = Line::from(format!(" /{}▏ ", app.filter).fg(AMBER));
        app.targets
            .hints(area, &mut line, &[("Enter", "apply"), ("Esc", "cancel")]);
        frame.render_widget(line, area);
        return;
    }
    let keys: &[_] = if app.details.is_some() && app.reader.is_none() {
        &[
            ("↑↓", "select"),
            ("d", "logs"),
            ("/", "filter"),
            ("PgUp/Dn", "page"),
            ("Enter", "expand log"),
            ("r", "refresh"),
            ("Tab", "resources"),
        ]
    } else if app.details.is_some() {
        &[
            ("Esc", "back"),
            ("↑↓", "scroll"),
            ("PgUp/Dn", "page"),
            ("r", "refresh"),
        ]
    } else if app.reader.is_some() {
        &[
            ("↑↓", "scroll"),
            ("/", "find"),
            ("w", "wrap"),
            ("←→", "pan"),
            ("gg/G", "ends"),
            ("Esc", "back"),
            ("d", "details"),
            ("e", "stream"),
            ("p", "raw/pretty"),
            ("PgUp/Dn", "page"),
            ("r", "refresh"),
        ]
    } else {
        &[
            ("↑↓", "select"),
            ("/", "filter"),
            ("Enter", "expand"),
            ("d", "details"),
            ("q", "quit"),
            ("e", "stream"),
            ("p", "raw/pretty"),
            ("r", "refresh"),
            ("Tab", "resources"),
        ]
    };
    let mut help = Line::default();
    app.targets.hints(area, &mut help, keys);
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
        assert_eq!(
            crate::log::LogView::default()
                .prepare(text, false)
                .lines
                .first()
                .map(|line| line.text.to_string())
                .unwrap_or_default(),
            text
        );
    }
}

#[test]
fn dashboard_preserves_selection_and_status_colors() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App {
        tab: Tab::Jobs,
        ..App::default()
    };
    app.replace(crate::slurm::jobs("12|RUNNING|18:00|node|probe", ""));
    app.queue.updated = "12:00:00".into();
    app.history.updated = "12:00:00".into();
    for (width, height) in [(96, 25), (80, 24), (48, 13)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, "lab", &mut app)).unwrap();
        let cells = terminal.backend().buffer().content();
        let text: String = cells.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("Resources") && text.contains("RUNNING"));
        assert!(
            cells
                .iter()
                .any(|c| c.symbol() == "R" && c.bg == SELECTED && c.fg == GREEN)
        );
    }
}

#[test]
fn details_scroll_independently_and_return_to_paused_log() {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};
    let mut app = App {
        tab: Tab::Jobs,
        live: crate::slurm::jobs("1|RUNNING|0|n|same\n2_1|RUNNING|0|n|same", ""),
        filter: "same".into(),
        ..App::default()
    };
    app.merge();
    app.move_by(1);
    *app.table.offset_mut() = 1;
    app.paths.observe(
        &app.jobs[1],
        &crate::slurm::Details {
            stdout: "/cached/out".into(),
            ..Default::default()
        },
        true,
        100,
    );
    app.reader = Some(super::Reader {
        paused: Some((5, "snapshot".into())),
        ..Default::default()
    });
    app.open_details();
    app.details.as_mut().unwrap().data =
        crate::slurm::Details::controller("JobState=RUNNING\n TRES=cpu=4,gres/gpu=2,mem=16G");
    let mut terminal = Terminal::new(TestBackend::new(42, 13)).unwrap();
    terminal.draw(|f| draw(f, "lab", &mut app)).unwrap();
    app.scroll_details(KeyCode::End, 1);
    terminal.draw(|f| draw(f, "lab", &mut app)).unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("/cached/out"));
    app.details = None;
    assert_eq!(app.selected().unwrap().id, "2_1");
    assert_eq!(app.table.offset(), 1);
    assert_eq!(app.filter, "same");
    assert_eq!(app.reader.unwrap().paused.unwrap().0, 5);
}

#[test]
fn details_replace_only_logs_and_follow_selection() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App {
        tab: Tab::Jobs,
        live: crate::slurm::jobs("1|PENDING|0|Priority|same\n2|RUNNING|0|node|same", ""),
        ..App::default()
    };
    app.merge();
    app.open_details();
    app.details.as_mut().unwrap().data = crate::slurm::Details::controller(
        "JobState=PENDING\n TRES=cpu=4,gres/gpu=0\n WorkDir=/first",
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut render = |app: &mut App| -> String {
        terminal.draw(|f| draw(f, "lab", app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    };
    let text = render(&mut app);
    assert!(text.contains("Jobs") && text.contains("Resources") && text.contains("Details · 1"));
    assert!(text.contains("Requested   GPUs 0") && text.contains("/first"));
    app.move_by(1);
    let text = render(&mut app);
    assert!(text.contains("Details · 2") && text.contains("Allocated   GPUs —"));
    assert!(!text.contains("/first"));
}

#[test]
fn detail_columns_adapt_to_terminal_width() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App {
        tab: Tab::Jobs,
        live: crate::slurm::jobs("8134|RUNNING|18:32|gpu-01|probe-gen", ""),
        ..App::default()
    };
    app.merge();
    app.open_details();
    let view = app.details.as_mut().unwrap();
    view.refresh.updated = "16:37:40".into();
    view.data = crate::slurm::Details::controller(
        "JobState=RUNNING
   Partition=compute
   SubmitTime=2026-12-12T14:20:00
   StartTime=2026-12-12T16:19:08
   TimeLimit=1-00:00:00
   TRES=cpu=16,gres/gpu=2,mem=128G
   WorkDir=/scratch/research/实验/december/probe-generation
   StdOut=/scratch/research/experiments/december/probe-generation/logs/8134.stdout
   StdErr=/scratch/research/experiments/december/probe-generation/logs/8134.stderr",
    );
    for width in [80, 48] {
        let mut terminal = Terminal::new(TestBackend::new(width, 31)).unwrap();
        terminal.draw(|f| draw(f, "lab", &mut app)).unwrap();
        let rows: Vec<String> = terminal
            .backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect();
        let rows = &rows[rows
            .iter()
            .position(|row| row.contains("Details ·"))
            .unwrap()..];
        let find = |s: &str| {
            rows.iter()
                .find(|row| row.contains(s))
                .unwrap()
                .find(s)
                .unwrap()
        };
        assert!(rows.iter().any(|row| row.contains("8134.stdout")));
        assert_eq!(find("compute"), find("2026-12-12T14"));
        assert_eq!(find("gpu-01"), find("2026-12-12T16"));
        assert_eq!(find("compute") == find("gpu-01"), width == 48);
    }
}
