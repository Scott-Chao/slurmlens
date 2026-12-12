//! Render usage, partition capacity and QoS limits as a single scrollable page.

use crate::{
    refresh::Refresh,
    resources::{self, Resources, Totals},
    theme::*,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Stylize},
    text::Line,
    widgets::{Block, BorderType, Borders, Padding, Paragraph, Wrap},
};
use std::collections::BTreeMap;

type Lines = Vec<Line<'static>>;

/// Logical rows and spacing for one resource section before viewport clipping.
struct Panel {
    title: String,
    stamp: String,
    rows: Lines,
    items: std::ops::Range<usize>,
}

impl Panel {
    fn item(&mut self, line: Line<'static>) {
        if self.items.is_empty() {
            self.items.start = self.rows.len();
        }
        self.rows.push(line);
        self.items.end = self.rows.len();
    }

    /// Measure the wrapped panel at its assigned width.
    fn height(&self, width: u16) -> u16 {
        let count = self
            .rows
            .iter()
            .map(|line| {
                if line.width() <= usize::from(width - 4) {
                    1
                } else {
                    Paragraph::new(line.clone())
                        .wrap(Wrap { trim: false })
                        .line_count(width - 4)
                }
            })
            .sum::<usize>();
        count.min(u16::MAX as usize - 2) as u16 + 2
    }

    /// Spend spare rows on separation between items without extending the scroll range.
    fn space(&mut self, spare: u16) -> u16 {
        let gaps = self.items.len().saturating_sub(1);
        if gaps == 0 || gaps > usize::from(spare) {
            return 0;
        }
        let mut spaced = Vec::with_capacity(self.rows.len() + gaps);
        for (i, line) in self.rows.drain(..).enumerate() {
            if i > self.items.start && i < self.items.end {
                spaced.push(Line::default());
            }
            spaced.push(line);
        }
        self.rows = spaced;
        gaps as u16
    }

    fn new(title: &str, refresh: &Refresh) -> Self {
        let mut rows = Vec::new();
        if !refresh.error.is_empty() {
            rows.push(Line::from(refresh.error.clone()).fg(AMBER));
        } else if refresh.updated.is_empty() {
            rows.push(Line::from("Loading…").fg(MUTED));
        }
        Self {
            title: title.into(),
            stamp: refresh.updated.clone(),
            rows,
            items: 0..0,
        }
    }
}

fn memory(mb: u64) -> String {
    if mb.is_multiple_of(1024) {
        format!("{}G", mb / 1024)
    } else if mb < 1024 {
        format!("{mb}M")
    } else {
        format!("{:.1}G", mb as f64 / 1024.)
    }
}

/// Compare resources allocated to matching jobs with their pending requests.
fn personal(res: &Resources, queue: &Refresh, width: usize) -> Panel {
    let mut panel = Panel::new("My jobs", queue);
    let usage = &res.usage;
    if !usage.prefix.is_empty() {
        panel.title.push_str(&format!(" · {}", usage.prefix));
    }
    if queue.updated.is_empty() {
        return panel;
    }
    let cell = (width.saturating_sub(8) / 2).max(10);
    panel.rows.push(Line::from(vec![
        "        ".into(),
        format!("{:>cell$}", "Allocated").fg(GREEN),
        format!("{:>cell$}", "Pending").fg(AMBER),
    ]));
    let values = |t: &Totals| {
        [
            t.jobs.to_string(),
            if t.missing_gpu {
                "?".into()
            } else {
                t.gpu.to_string()
            },
            if t.missing_cpu {
                "?".into()
            } else {
                t.cpu.to_string()
            },
            if t.missing_mem {
                "?".into()
            } else {
                memory(t.memory_mb)
            },
        ]
    };
    for ((label, allocated), pending) in ["Jobs", "GPUs", "CPUs", "Memory"]
        .into_iter()
        .zip(values(&usage.allocated))
        .zip(values(&usage.pending))
    {
        panel.item(Line::from(vec![
            format!("{label:<8}").fg(MUTED),
            format!("{allocated:>cell$}{pending:>cell$}").bold(),
        ]));
    }
    if !usage.complete {
        panel
            .rows
            .push(Line::from("Incomplete queue resource data").fg(AMBER));
    }
    panel
}

/// Draw a bounded proportion using fractional blocks for small differences.
// Leave a visible trace for small nonzero values, and reserve a full bar for the limit.
fn bar(line: &mut Line<'static>, value: u64, total: u64, width: usize, color: Color) {
    let filled = if value >= total {
        width
    } else if value == 0 {
        0
    } else {
        ((value as u128 * width as u128 + total as u128 / 2) / total as u128) as usize
    };
    let filled = if value > 0 && value < total && width > 1 {
        filled.clamp(1, width - 1)
    } else {
        filled
    };
    line.push_span("▅".repeat(filled).fg(color));
    line.push_span("▃".repeat(width - filled).fg(Color::Rgb(62, 70, 96)));
}

/// Display estimated unallocated capacity independently for each visible GPU partition.
fn partitions(res: &Resources, width: usize) -> Panel {
    let mut panel = Panel::new("GPUs by partition", &res.nodes.refresh);
    if panel.stamp.is_empty() {
        return panel;
    }
    let partitions = &res.nodes.summary.partitions;
    if partitions.is_empty() {
        panel
            .rows
            .push(Line::from("No visible GPU partitions").fg(MUTED));
        return panel;
    }
    panel.rows.push(
        Line::from(format!(
            "Partition{:>w$}",
            "Free / total",
            w = width.saturating_sub(9)
        ))
        .fg(MUTED),
    );
    let label = partitions
        .keys()
        .map(|s| Line::from(s.as_str()).width())
        .max()
        .unwrap_or(0)
        .max(10);
    let digits = partitions
        .values()
        .map(|c| c.total.to_string().len())
        .max()
        .unwrap_or(1);
    let meter = width.saturating_sub(label + digits * 2 + 7);
    for (name, c) in partitions {
        let mut line = Line::from(name.clone());
        line.push_span(" ".repeat(label - line.width() + 2));
        let color = if c.free == 0 {
            MUTED
        } else if c.free <= c.total / 10 {
            AMBER
        } else {
            GREEN
        };
        bar(&mut line, c.free, c.total, meter, color);
        line.push_span(format!("  {:>digits$}", c.free).fg(color).bold());
        line.push_span(format!(" / {:>digits$}", c.total).fg(MUTED));
        panel.item(line);
    }
    panel
}

/// Distinguish missing usage or limits from a measured fraction before drawing the bar.
fn quota(line: &mut Line<'static>, used: Option<u64>, limit: Option<&str>, width: usize) {
    line.push_span("  ");
    match (used, limit, limit.and_then(|n| n.parse::<u64>().ok())) {
        (_, Some(""), _) => line.push_span(format!("{:^width$}", "—").fg(MUTED)),
        (_, _, Some(0)) => line.push_span(format!("{:^width$}", "None").fg(RED)),
        (Some(value), _, Some(max)) => {
            let color = if value >= max {
                RED
            } else if value >= max - max / 5 {
                AMBER
            } else {
                BLUE
            };
            bar(line, value, max, width, color);
        }
        _ => line.push_span(format!("{:^width$}", "?").fg(AMBER)),
    }
}

/// Compare per-user queue totals against the cached definitions associated with the user's
/// accounts.
fn qos(res: &Resources, queue: &Refresh, width: usize) -> Panel {
    let mut panel = Panel::new("QoS · quota usage", &res.lookup);
    let Some(catalog) = &res.catalog else {
        return panel;
    };
    panel.stamp = queue.updated.clone();
    let mut names = BTreeMap::<&str, Vec<String>>::new();
    for a in &catalog.accounts {
        let mut account = a.account.clone();
        if !a.partition.is_empty() {
            account.push_str(&format!("@{}", a.partition));
        }
        for q in &a.qos {
            let marker = if q == &a.default { "*" } else { "" };
            names
                .entry(q)
                .or_default()
                .push(format!("{account}{marker}"));
        }
    }
    if names.is_empty() {
        panel
            .rows
            .push(Line::from("No associated QoS visible").fg(MUTED));
        return panel;
    }
    let name_width = names.keys().map(|s| s.len()).max().unwrap_or(0).max(8);
    let accounts = names
        .values()
        .map(|a| a.join(", ").len())
        .max()
        .unwrap_or(0)
        .max(7);
    let show_account = width >= name_width + accounts + 42;
    let label = name_width + if show_account { accounts + 2 } else { 0 };
    let cell = width
        .saturating_sub(label)
        .saturating_div(4)
        .saturating_sub(2)
        .max(4);
    let mut header = format!("{:<name_width$}", "QoS");
    if show_account {
        header.push_str(&format!("  {:<accounts$}", "Account"));
    }
    let labels = if cell >= 6 {
        ["GPUs", "CPUs", "Active", "Submit"]
    } else {
        ["GPU", "CPU", "Run", "All"]
    };
    for name in labels {
        header.push_str(&format!("  {name:^cell$}"));
    }
    panel.rows.push(Line::from(header).fg(MUTED));
    let known = !queue.updated.is_empty() && res.usage.complete;
    for (name, accounts_for_name) in names {
        let mut line = Line::from(format!("{name:<name_width$}"));
        if show_account {
            line.push_span(format!("  {:<accounts$}", accounts_for_name.join(", ")).fg(MUTED));
        }
        let empty = Totals::default();
        let usage = res.usage.by_qos.get(name).unwrap_or(&empty);
        let limits = catalog.limits.get(name);
        // Typed GPU caps do not imply a generic GPU limit.
        let max = |key| limits.map(|limits| resources::resource(&limits.user, key).unwrap_or(""));
        quota(
            &mut line,
            (known && !usage.missing_gpu).then_some(usage.gpu),
            max("gres/gpu"),
            cell,
        );
        quota(
            &mut line,
            (known && !usage.missing_cpu).then_some(usage.cpu),
            max("cpu"),
            cell,
        );
        quota(
            &mut line,
            known.then_some(usage.jobs),
            limits.map(|l| l.jobs.as_str()),
            cell,
        );
        quota(
            &mut line,
            known.then_some(usage.jobs + usage.pending),
            limits.map(|l| l.submit.as_str()),
            cell,
        );
        panel.item(line);
    }
    let mut legend = String::from("— no limit listed    ? unavailable");
    if show_account && catalog.accounts.iter().any(|a| a.qos.contains(&a.default)) {
        legend.push_str("    * default");
    }
    panel.rows.push(Line::from(legend).fg(MUTED));
    panel
}

/// Place personal usage and capacity side by side when space permits, then clamp scrolling to
/// the measured page.
pub fn draw(frame: &mut Frame, area: Rect, footer: Rect, res: &mut Resources, queue: &Refresh) {
    if area.width < 5 || area.height == 0 {
        return;
    }
    let width = area.width - 4;
    let split = area.width >= 78;
    let left = if split {
        (area.width / 5 * 2).clamp(34, 52)
    } else {
        area.width
    };
    let right = if split {
        area.width - left - 1
    } else {
        area.width
    };
    let mut jobs = personal(res, queue, usize::from(left - 4));
    let mut gpu = partitions(res, usize::from(right - 4));
    let mut limits = qos(res, queue, usize::from(width));
    let jobs_height = jobs.height(left);
    let gpu_height = gpu.height(right);
    let limits_height = limits.height(area.width);
    let top_height = if split {
        jobs_height.max(gpu_height)
    } else {
        jobs_height.saturating_add(gpu_height)
    };
    // Use spare rows for spacing without adding scroll distance.
    let spare = area
        .height
        .saturating_sub(top_height.saturating_add(limits_height));
    let gap = limits.space(spare);
    let limits_height = limits_height + gap;
    let spare = spare - gap;
    let (jobs_height, gpu_height) = if split {
        let budget = top_height.saturating_add(spare);
        let jobs_height = jobs_height + jobs.space(budget - jobs_height);
        let gpu_height = gpu_height + gpu.space(budget - gpu_height);
        let height = jobs_height.max(gpu_height);
        (height, height)
    } else {
        let gap = gpu.space(spare);
        (jobs_height + jobs.space(spare - gap), gpu_height + gap)
    };
    let gpu_top = if split { 0 } else { jobs_height };
    let limits_top = gpu_top.saturating_add(gpu_height);
    let height = limits_top.saturating_add(limits_height);
    let panels = [
        (jobs, area.x, left, 0, jobs_height),
        (gpu, area.right() - right, right, gpu_top, limits_top),
        (limits, area.x, area.width, limits_top, height),
    ];
    res.page = area.height;
    res.bottom = height.saturating_sub(area.height);
    res.offset = res.offset.min(res.bottom);
    let end = res.offset.saturating_add(area.height);
    for (panel, x, width, top, bottom) in panels {
        if top >= end || bottom <= res.offset {
            continue;
        }
        let Panel {
            title, stamp, rows, ..
        } = panel;
        let body = Paragraph::new(rows).wrap(Wrap { trim: false });
        let start = top.max(res.offset);
        let rect = Rect::new(
            x,
            area.y + (start - res.offset),
            width,
            bottom.min(end) - start,
        );
        let mut borders = Borders::LEFT | Borders::RIGHT;
        if bottom <= end {
            borders |= Borders::BOTTOM;
        }
        let mut block = Block::new()
            .border_type(BorderType::Rounded)
            .border_style(EDGE)
            .padding(Padding::horizontal(1));
        if top >= res.offset {
            borders |= Borders::TOP;
            if !stamp.is_empty() && title.len() + stamp.len() + 9 < width as usize {
                block = block.title(Line::from(format!(" {stamp} ").fg(MUTED)).right_aligned());
            }
            block = block.title(format!(" {title} ").fg(BLUE).bold());
        }
        let scroll = res.offset.saturating_sub(top).saturating_sub(1);
        frame.render_widget(body.block(block.borders(borders)).scroll((scroll, 0)), rect);
    }
    let mut help = Line::default();
    for (key, label) in [
        ("Esc", "Jobs"),
        ("↑↓", "scroll"),
        ("r", "refresh"),
        ("q", "quit"),
        ("PgUp/Dn", "page"),
    ] {
        if help.width() + key.chars().count() + label.len() + 3 > footer.width as usize {
            break;
        }
        help.push_span(format!(" {key}").fg(BLUE).bold());
        help.push_span(format!(" {label} ").fg(MUTED));
    }
    if res.bottom > 0 && help.width() + 12 < footer.width as usize {
        help.push_span(format!("  {}/{}", res.offset + 1, res.bottom + 1).fg(MUTED));
    }
    frame.render_widget(help, footer);
}
#[test]
fn resource_tabs_render_usage_capacity_and_limits() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = super::App::default();
    app.queue.updated = "12:34:56".into();
    app.show_tab(super::Tab::Resources);
    let res = &mut app.resources;
    res.usage = crate::slurm::queue(
        "1|RUNNING|1|n|research|normal|cpu=16,mem=128G,gres/gpu=2|job",
        "",
    )
    .1;
    res.lookup.updated = "12:34:55".into();
    res.catalog = resources::Catalog::parse(
        "lab|user\nresearch||normal|normal,debug\nother|gpu|short|short,normal\n--limits--\nnormal|cpu=160,gres/gpu=16|16|20\nshort||1|\n",
    );
    res.nodes.refresh.updated = "12:34:55".into();
    res.nodes.summary = crate::gpu::summarize(
        "PartitionName=A State=UP AllowQos=normal
PartitionName=B State=UP
NodeName=n1 State=MIXED Partitions=A CfgTRES=gres/gpu=8 AllocTRES=gres/gpu=6 CPUTot=128 CPUAlloc=64 RealMemory=524288 AllocMem=131072
NodeName=n2 State=IDLE Partitions=B CfgTRES=gres/gpu=8 CPUTot=128 CPUAlloc=0 RealMemory=524288 AllocMem=0",
    );
    for (width, height) in [(100, 24), (80, 24), (48, 24), (80, 17)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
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
        let pos = |label: &str| rows.iter().position(|r| r.contains(label)).unwrap();
        assert_eq!(pos("My jobs") == pos("GPUs by partition"), width >= 78);
        assert!(pos("Allocated") < pos("Memory") && pos("Memory") < pos("QoS ·"));
        if width >= 78 {
            assert_eq!(
                pos("128G") - pos("│ Jobs"),
                if height >= 24 { 6 } else { 3 }
            );
        }
        assert_eq!(
            pos("normal") - pos("debug"),
            if height >= 24 { 2 } else { 1 }
        );
        assert_eq!(app.resources.bottom, 0);
        assert_eq!(text.matches("╭").count(), 3);
        assert!(!text.contains("Cluster") && !text.contains("2/16"));
        assert!(
            text.lines()
                .any(|line| line.contains("normal") && line.contains("▅▃"))
        );
        for value in ["2 / 8", "8 / 8", "normal", "▅", "?", "—"] {
            assert!(text.contains(value), "{value}");
        }
    }
}

#[test]
fn quota_bars_distinguish_empty_partial_full_and_missing() {
    let render = |used, limit| {
        let mut line = Line::default();
        quota(&mut line, used, limit, 6);
        line.to_string()
    };
    assert_eq!(render(Some(0), Some("4")), "  ▃▃▃▃▃▃");
    assert_eq!(render(Some(2), Some("4")), "  ▅▅▅▃▃▃");
    assert_eq!(render(Some(100), Some("4")), "  ▅▅▅▅▅▅");
    assert!(render(Some(0), Some("")).contains('—'));
    assert!(render(None, Some("4")).contains('?'));
    assert!(render(Some(1), None).contains('?'));
}

#[test]
fn short_viewports_can_scroll_to_unavailable_accounting() {
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyCode};
    let mut app = super::App::default();
    app.show_tab(super::Tab::Resources);
    app.resources.nodes.refresh.updated = "12:00:00".into();
    app.resources.lookup.error = "Accounting unavailable".into();
    app.resources.nodes.summary = crate::gpu::summarize(
        "PartitionName=cpu State=UP\nNodeName=n State=MIXED Partitions=cpu CPUTot=16 CPUAlloc=4",
    );
    let mut terminal = Terminal::new(TestBackend::new(48, 10)).unwrap();
    terminal
        .draw(|f| super::ui::draw(f, "host", &mut app))
        .unwrap();
    assert!(app.resources.bottom > 0);
    app.resources.key(KeyCode::End);
    terminal
        .draw(|f| super::ui::draw(f, "host", &mut app))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("No visible GPU partitions"));
    assert!(text.contains("Accounting unavailable"));
}
