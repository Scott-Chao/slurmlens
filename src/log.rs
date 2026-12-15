//! Convert one bounded log snapshot to safe, styled lines. Never forward remote
//! terminal commands to the local terminal, even in the raw view.

mod metrics;

use crate::theme::{AMBER, BLUE, MUTED, RED};
use ansi_to_tui::IntoText;
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
};
use regex::Regex;
use std::sync::LazyLock;

/// One logical line before wrapping. An inserted header points at its first
/// record so switching to Raw can always recover the original position.
pub struct LogLine {
    pub text: Line<'static>,
    pub source: usize,
    pub table: Option<usize>,
}

pub struct MetricTable {
    pub header: usize,
    pub column_ends: Vec<usize>,
}

/// Cache by snapshot contents because a paused reader can outlive many refreshes.
#[derive(Default)]
pub struct LogView {
    source: String,
    raw: bool,
    pub revision: usize,
    pub lines: Vec<LogLine>,
    pub tables: Vec<MetricTable>,
}

impl LogView {
    fn format_lines(&mut self, input: Vec<Line<'static>>, raw: bool) {
        self.lines.clear();
        self.tables.clear();
        let count = input.len();
        let mut lines = input.into_iter();
        while !lines.as_slice().is_empty() {
            let source = count - lines.len();
            if !raw && let Some(block) = metrics::table(lines.as_slice()) {
                let table = Some(self.tables.len());
                self.tables.push(MetricTable {
                    header: self.lines.len(),
                    column_ends: block.ends,
                });
                self.lines.push(LogLine {
                    text: block.header,
                    source,
                    table,
                });
                for (i, text) in block.rows.into_iter().enumerate() {
                    self.lines.push(LogLine {
                        text,
                        source: source + i,
                        table,
                    });
                    lines.next();
                }
            } else {
                self.lines.push(LogLine {
                    text: lines.next().unwrap(),
                    source,
                    table: None,
                });
            }
        }
    }

    pub fn prepare(&mut self, source: &str, raw: bool) -> &Self {
        if self.raw != raw || self.source != source {
            self.revision += 1;
            self.format_lines(render(source, raw), raw);
            self.source.clear();
            self.source.push_str(source);
            self.raw = raw;
        }
        self
    }
}

/// Interpret common single-line progress updates. A trailing CR without a
/// replacement leaves the last frame visible. Raw exposes the original controls.
fn normalize(input: &str, raw: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut start = 0;
    while let Some(c) = chars.next() {
        match c {
            '\n' => {
                out.push(c);
                start = out.len();
            }
            c if raw && c.is_control() => out.extend(c.escape_default()),
            '\r' => {
                if chars.peek().is_some_and(|c| !matches!(c, '\n' | '\r')) {
                    out.truncate(start);
                }
            }
            '\t' => out.push_str("    "),
            '\x1b' => match chars.next_if(|c| matches!(c, '[' | ']' | 'P' | '_' | '^' | 'X')) {
                Some('[') => {
                    let mut params = String::new();
                    while let Some(c) = chars.next_if(|c| (' '..='~').contains(c)) {
                        if ('@'..='~').contains(&c) {
                            if c == 'm' && params.bytes().all(|b| b.is_ascii_digit() || b == b';') {
                                out.push_str("\x1b[");
                                out.push_str(&params);
                                out.push('m');
                            }
                            break;
                        }
                        params.push(c);
                    }
                }
                Some(_) => {
                    while let Some(c) = chars.next_if(|c| *c != '\n') {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                None => {}
            },
            c if !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out
}

fn render(input: &str, raw: bool) -> Vec<Line<'static>> {
    let clean = normalize(input, raw);
    if raw {
        return clean
            .lines()
            .map(|line| Line::raw(line.to_owned()))
            .collect();
    }
    let mut text = if clean.contains('\x1b') {
        clean
            .into_text()
            .unwrap_or_else(|_| Text::raw(normalize(input, true)))
    } else {
        Text::raw(clean)
    };
    for line in &mut text.lines {
        let mut styled = Vec::new();
        for mut span in std::mem::take(&mut line.spans) {
            // Keep the dashboard background after SGR reset. Suppress conceal and blink.
            let style = &mut span.style;
            if style.fg == Some(Color::Reset) {
                style.fg = None;
            }
            if style.bg == Some(Color::Reset) {
                style.bg = None;
            }
            style
                .add_modifier
                .remove(Modifier::HIDDEN | Modifier::SLOW_BLINK | Modifier::RAPID_BLINK);
            if span.content.chars().any(char::is_control) {
                span.content.to_mut().retain(|c| !c.is_control());
            }
            if style.fg.is_some() || style.bg.is_some() || !style.add_modifier.is_empty() {
                styled.push(span);
            } else {
                highlight(span, &mut styled);
            }
        }
        line.spans = styled;
    }
    text.lines
}

/// Accents are limited to markers. Leave message bodies, metrics and paths alone.
fn highlight(span: Span<'static>, out: &mut Vec<Span<'static>>) {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        // Dated timestamps also occur after log levels, rank prefixes and
        // launcher messages. Restrict bare clocks to avoid matching PCI IDs.
        let clock = r"(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:[.,]\d+)?(?:Z|[+-]\d\d:?\d\d)?";
        let date = r"(?:\d{4}[-/]\d\d[-/]\d\d|\d\d/\d\d/\d{4}|\d\d-\d\d|[IWEF]\d{4})";
        let muted = format!(
            r"(?P<muted>\[(?:{date}[ T])?{clock}\]|\b{date}[ T]{clock}\b|^{clock}\b|\b(?:DEBUG|INFO)\b)"
        );
        Regex::new(
            &[
                muted.as_str(),
                r"(?P<warn>\bWARN(?:ING)?\b)",
                r"(?P<error>\b(?:ERROR|FATAL|Traceback|[A-Za-z_]*(?:Error|Exception):|error:))",
                r"\b(?:\d{1,3}%|\d+/\d+\b)",
            ]
            .join("|"),
        )
        .unwrap()
    });
    let text = span.content.as_ref();
    let mut from = 0;
    for cap in TOKEN.captures_iter(text) {
        let token = cap.get(0).unwrap();
        if token.start() > from {
            out.push(Span::raw(text[from..token.start()].to_owned()));
        }
        let color = if cap.name("muted").is_some() {
            MUTED
        } else if cap.name("warn").is_some() {
            AMBER
        } else if cap.name("error").is_some() {
            RED
        } else {
            BLUE
        };
        out.push(Span::styled(
            token.as_str().to_owned(),
            Style::new().fg(color),
        ));
        from = token.end();
    }
    if from == 0 {
        out.push(span);
    } else if from < text.len() {
        out.push(Span::raw(text[from..].to_owned()));
    }
}

#[test]
fn progress_and_untrusted_controls() {
    let input = "job\t1\r\n10%\r20%\r100%\r\n\x1b]0;title\x07safe\x1b[2J!\x1b[31";
    let lines = render(input, false);
    assert_eq!(
        lines.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["job    1", "100%", "safe!"]
    );
    let raw = render(input, true);
    assert!(raw[1].to_string().contains(r"10%\r20%"));
    assert!(
        raw.iter()
            .all(|l| !l.to_string().chars().any(char::is_control))
    );
}

#[test]
fn respect_ansi_and_leave_metrics_plain() {
    let lines = render(
        "\x1b[32mERROR\x1b[0m loss=0.123\nWARNING: CUDA\nTraceback\nValueError: bad",
        false,
    );
    assert_eq!(lines[0].spans[0].style.fg, Some(Color::Green));
    assert_eq!(lines[0].spans[1].style.fg, None);
    assert_eq!(lines[1].spans[0].style.fg, Some(AMBER));
    assert_eq!(lines[2].spans[0].style.fg, Some(RED));
    assert_eq!(lines[3].spans[0].style.fg, Some(RED));
}

#[test]
fn mute_training_timestamps_without_coloring_metrics() {
    for stamp in [
        "[2026-12-13 00:05:41]",
        "[00:05:41]",
        "[2026-12-13 00:05:41,123]",
        "00:05:41",
    ] {
        let input = format!("{stamp} step 50/506 epoch 0 loss 0.296343 lr 9.882e-05 grad 1.0163");
        let line = &render(&input, false)[0];
        assert_eq!(line.to_string(), input);
        assert_eq!(line.spans[0].content, stamp);
        assert_eq!(line.spans[0].style.fg, Some(MUTED));
        assert_eq!(line.spans[1].style.fg, None);
        assert_eq!(line.spans[2].content, "50/506");
        assert_eq!(line.spans[2].style.fg, Some(BLUE));
        assert_eq!(line.spans[3].style.fg, None);
        assert_eq!(line.spans.len(), 4);
    }
}

#[test]
fn recognize_dated_clocks_inside_launcher_and_worker_logs() {
    for (prefix, stamp) in [
        ("\x1b[32m(worker)\x1b[0m INFO ", "12-15 11:20:30"),
        ("[rank0]:[", "W1215 11:20:30.123456789"),
        ("started ", "2026-12-15T11:20:30+08:00"),
        ("start=", "2026-12-15T11:20:30+0800"),
        ("", "[2026-12-15T11:20:30Z]"),
        ("", "2026/12/15 11:20:30"),
        ("", "12/15/2026 11:20:30"),
    ] {
        let lines = render(&format!("{prefix}{stamp} message"), false);
        assert!(
            lines[0]
                .spans
                .iter()
                .any(|s| s.content == stamp && s.style.fg == Some(MUTED)),
            "{stamp}"
        );
    }
    for line in render("GPU0: 0000:00:00.0\n0000:00:00.0", false) {
        assert_eq!(line.spans[0].style.fg, None);
    }
}

#[test]
fn headers_share_the_first_record_and_do_not_shift_later_sources() {
    let text = "{'step': 1}\n{'step': 2}\nWARNING\n{'loss': 0.25}\n{'loss': 0.5}";
    let mut cache = LogView::default();
    let pretty = cache.prepare(text, false);
    assert_eq!(pretty.tables.len(), 2);
    assert_eq!(pretty.tables[1].header, 4);
    let positions: Vec<_> = pretty.lines.iter().map(|l| (l.source, l.table)).collect();
    assert_eq!(
        positions,
        [
            (0, Some(0)),
            (0, Some(0)),
            (1, Some(0)),
            (2, None),
            (3, Some(1)),
            (3, Some(1)),
            (4, Some(1))
        ]
    );
    let raw = cache.prepare(text, true);
    assert!(raw.tables.is_empty());
    assert_eq!(raw.lines.len(), 5);
    assert!(
        raw.lines
            .iter()
            .enumerate()
            .all(|(i, l)| l.source == i && l.table.is_none())
    );
}
