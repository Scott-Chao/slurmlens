//! Keep text matching in byte coordinates and navigation in terminal cells.
//! Wrapping only changes the layout, so a match can cross spans and screen rows.
use super::Reader;
use crate::{
    log::LogView,
    theme::{BLUE, MUTED, SELECTED, TEXT},
};
use ratatui::{
    Frame,
    buffer::CellWidth,
    crossterm::event::KeyCode,
    layout::Rect,
    style::{Modifier, Style, Stylize},
    text::Line,
};
use std::ops::Range;

/// One printable grapheme in the current layout. Byte ranges index the plain
/// snapshot, including line breaks but excluding ANSI styling.
struct Glyph {
    bytes: Range<usize>,
    x: usize,
    style: Style,
}

/// Wrapping adds rows, but never changes the order of logical lines.
struct ScreenRow {
    first_glyph: usize,
    logical: usize,
    /// Screen row of the table header, for metric data rows only.
    table_header: Option<usize>,
}

#[derive(Default)]
pub(super) struct Viewport {
    pub(super) no_wrap: bool,
    pub(super) find: Option<Find>,
    left: usize,
    max_left: usize,
    layout: Option<(usize, usize, bool, bool)>,
    plain: String,
    glyphs: Vec<Glyph>,
    rows: Vec<ScreenRow>,
}

#[derive(Default)]
pub(super) struct Find {
    pub(super) editing: bool,
    query: String,
    hits: Vec<Range<usize>>,
    current: usize,
    reveal: bool,
}

impl Find {
    pub(super) fn prompt(&self) -> Line<'_> {
        let count = self.hits.len();
        let n = if count == 0 { 0 } else { self.current + 1 };
        Line::from(vec![
            format!(" {n}/{count}  ").fg(BLUE),
            "/".into(),
            self.query.as_str().into(),
            if self.editing {
                "▏ ".fg(MUTED)
            } else {
                " ".into()
            },
        ])
    }

    fn update(&mut self, text: &str) {
        self.hits.clear();
        if !self.query.is_empty() {
            self.hits
                .extend(text.match_indices(&self.query).map(|(i, s)| i..i + s.len()));
        }
        self.current = 0;
        self.reveal = true;
    }
}

impl Reader {
    /// Search borrows a frozen snapshot. Leaving the prompt keeps the location
    /// readable until the user explicitly returns to the live tail.
    pub(super) fn read_key(&mut self, key: KeyCode, latest: &str) -> bool {
        use KeyCode::*;
        let has_snapshot = self.has_snapshot(latest);
        let view = &mut self.view;
        if let Some(find) = &mut view.find {
            if key == Esc {
                view.find = None;
                return true;
            }
            if find.editing {
                match key {
                    Char(c) if !c.is_control() => find.query.push(c),
                    Backspace => {
                        find.query.pop();
                    }
                    Enter => {
                        find.editing = false;
                        if find.query.is_empty() {
                            view.find = None;
                        }
                        return true;
                    }
                    _ => return true,
                }
                find.update(&view.plain);
                return true;
            }
            if matches!(key, Char('n' | 'N')) {
                let count = find.hits.len();
                if count > 0 {
                    let step = if key == Char('n') { 1 } else { count - 1 };
                    find.current = (find.current + step) % count;
                    find.reveal = true;
                }
                return true;
            }
        }
        match key {
            Char('/') if has_snapshot => {
                self.paused
                    .get_or_insert_with(|| (self.bottom, latest.to_owned()));
                view.find = Some(Find {
                    editing: true,
                    ..Default::default()
                });
            }
            Char('w') => view.no_wrap = !view.no_wrap,
            Left if view.left > 0 => view.left = view.left.saturating_sub(8),
            Right if has_snapshot && view.left < view.max_left => {
                self.paused
                    .get_or_insert_with(|| (self.bottom, latest.to_owned()));
                view.left = (view.left + 8).min(view.max_left);
            }
            End | Char('G') => {
                view.find = None;
                self.paused = None;
                view.left = 0;
            }
            _ => return false,
        }
        true
    }

    pub(super) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        cache: &mut LogView,
        latest: &str,
        raw: bool,
        preview: bool,
    ) {
        if area.is_empty() {
            return;
        }
        let source = self.paused.as_ref().map_or(latest, |(_, s)| s.as_str());
        // Resolve the old screen row before prepare replaces the logical lines.
        let record = self
            .paused
            .as_ref()
            .and_then(|(row, _)| self.view.rows.get(*row))
            .and_then(|row| cache.lines.get(row.logical))
            .map(|line| line.source);
        let log = cache.prepare(source, raw);
        let width = usize::from(area.width);
        let view = &mut self.view;
        let layout = (log.revision, width, view.no_wrap, preview);
        if view.layout != Some(layout) {
            // Retain the source position of the top row across resize and wrap changes.
            let anchor = self.paused.as_ref().and_then(|(row, _)| {
                let start = view.rows.get(*row)?.first_glyph;
                let line = view.row_glyphs(*row);
                let skip = line.partition_point(|g| g.x < view.left);
                Some(start + skip.min(line.len().saturating_sub(1)))
            });
            let changed = view.layout.is_none_or(|old| old.0 != log.revision);
            view.reflow(log, width, preview);
            view.layout = Some(layout);
            if let Some(find) = &mut view.find {
                if changed {
                    find.update(&view.plain);
                }
                find.reveal = true;
            }
            if changed && let (Some(source), Some((top, _))) = (record, &mut self.paused) {
                *top = view
                    .rows
                    .partition_point(|row| log.lines[row.logical].source < source);
                view.left = 0;
            } else if let (Some(index), Some((top, _))) = (anchor, &mut self.paused) {
                *top = view.row_at(index);
                if view.no_wrap
                    && let Some(glyph) = view.glyphs.get(index)
                {
                    view.left = glyph.x.min(view.max_left);
                }
            }
        }
        self.page = usize::from(if preview {
            area.height.min(80)
        } else {
            area.height
        });
        // Following the tail must show the last content row even when a
        // pinned header takes one line at the top.
        let bottom = view.rows.len().saturating_sub(self.page);
        self.bottom = bottom + usize::from(view.page_end(bottom, self.page) < view.rows.len());
        let mut top = self.bottom;
        if let Some((offset, _)) = &mut self.paused {
            if let Some(find) = &mut view.find
                && std::mem::take(&mut find.reveal)
                && let Some(hit) = find.hits.get(find.current)
            {
                let index = view.glyphs.partition_point(|g| g.bytes.end <= hit.start);
                let row = view.row_at(index);
                let anchor = row.saturating_sub(self.page / 2);
                // A two-line viewport leaves only one data row below a pinned header.
                *offset = anchor + usize::from(view.page_end(anchor, self.page) <= row);
                if let Some(glyph) = view.glyphs.get(index) {
                    view.left = glyph.x.saturating_sub(width / 4).min(view.max_left);
                }
            }
            *offset = (*offset).min(self.bottom);
            top = *offset;
        }
        view.paint(frame, area, top, log, preview);
    }
}

impl Viewport {
    fn row_glyphs(&self, row: usize) -> &[Glyph] {
        let end = self
            .rows
            .get(row + 1)
            .map_or(self.glyphs.len(), |next| next.first_glyph);
        &self.glyphs[self.rows[row].first_glyph..end]
    }

    fn row_at(&self, index: usize) -> usize {
        self.rows
            .partition_point(|row| row.first_glyph <= index)
            .saturating_sub(1)
    }

    /// Only pin a header at the top of a table continuation, and only if
    /// there is room to show data beneath it.
    fn pinned_header(&self, top: usize, height: usize) -> Option<usize> {
        if height < 2 {
            return None;
        }
        let header = self.rows.get(top)?.table_header?;
        self.rows
            .get(top + 1)
            .is_some_and(|next| next.table_header == Some(header))
            .then_some(header)
    }

    /// First content row not visible on this page.
    pub(super) fn page_end(&self, top: usize, height: usize) -> usize {
        top + height - usize::from(self.pinned_header(top, height).is_some())
    }

    /// Start the previous page without leaving a gap before the current one.
    pub(super) fn previous_page(&self, top: usize, height: usize) -> usize {
        let previous = top.saturating_sub(height);
        previous + usize::from(self.page_end(previous, height) < top)
    }

    /// Lay out hard-wrapped rows at grapheme boundaries once per snapshot or resize.
    fn reflow(&mut self, log: &LogView, width: usize, preview: bool) {
        self.rows.clear();
        self.glyphs.clear();
        self.plain.clear();
        self.max_left = 0;
        let mut header_row = None;
        for (i, line) in log.lines.iter().enumerate() {
            let wrap = !preview && !self.no_wrap && line.table.is_none();
            let table_header = line.table.and_then(|table| {
                if log.tables[table].header == i {
                    header_row = Some(self.rows.len());
                    None
                } else {
                    header_row
                }
            });
            self.rows.push(ScreenRow {
                first_glyph: self.glyphs.len(),
                logical: i,
                table_header,
            });
            let mut x = 0;
            for g in line.text.styled_graphemes(Style::default()) {
                let w = usize::from(g.symbol.cell_width());
                if wrap && x > 0 && x + w > width {
                    self.rows.push(ScreenRow {
                        first_glyph: self.glyphs.len(),
                        logical: i,
                        table_header: None,
                    });
                    x = 0;
                }
                let start = self.plain.len();
                self.plain.push_str(g.symbol);
                self.glyphs.push(Glyph {
                    bytes: start..self.plain.len(),
                    x,
                    style: g.style,
                });
                x += w;
            }
            if !wrap && !preview {
                self.max_left = self.max_left.max(x.saturating_sub(width));
            }
            self.plain.push('\n');
        }
        self.left = self.left.min(self.max_left);
    }

    fn paint(&self, frame: &mut Frame, area: Rect, top: usize, log: &LogView, preview: bool) {
        let width = usize::from(area.width);
        let header = self.pinned_header(top, usize::from(area.height));
        let content = header.into_iter().chain(top..self.rows.len());
        for (row, y) in content.zip(area.y..area.bottom()) {
            let logical = self.rows[row].logical;
            let line = &log.lines[logical];
            let glyphs = self.row_glyphs(row);
            let table = line.table.map(|i| &log.tables[i]);
            // A wide table can pan independently of wrapped messages. Clamp
            // smaller tables to their own width so they never slide offscreen.
            let mut left = if self.no_wrap { self.left } else { 0 };
            let mut available = width;
            let mut first = left;
            if let Some(t) = table {
                let ends = &t.column_ends;
                let total = *ends.last().unwrap();
                let is_header = logical == t.header;
                left = self.left.min(total.saturating_sub(width));
                first = left;
                let start = ends.partition_point(|&end| end <= left);
                let column_start = if start == 0 { 0 } else { ends[start - 1] + 2 };
                if left > column_start {
                    frame.buffer_mut().set_string(area.x, y, "…", MUTED);
                    first += 1;
                    if !is_header {
                        // Panning into padding is safe; panning into a value
                        // must not leave a fragment that looks like a number.
                        let from = glyphs.partition_point(|g| g.x < column_start);
                        let cut_value = glyphs[from..]
                            .iter()
                            .take_while(|g| g.x < first && g.x < ends[start])
                            .any(|g| !self.plain[g.bytes.clone()].trim().is_empty());
                        if cut_value {
                            first = ends[start].max(first);
                        }
                    }
                }
                if total > left + width {
                    let margin = if width >= 6 { 5 } else { 1 };
                    let visible = ends.partition_point(|&end| end <= left + width - margin);
                    available = ends[..visible]
                        .last()
                        .copied()
                        .unwrap_or(0)
                        .saturating_sub(left);
                    if is_header {
                        let hidden = ends.len() - visible;
                        let hint = if margin == 5 {
                            format!(" …+{hidden:<2}")
                        } else {
                            "…".into()
                        };
                        // A shortened label still identifies an oversized
                        // column. Its data, unlike the label, must stay whole.
                        if available == 0 {
                            available = width - margin;
                        }
                        frame
                            .buffer_mut()
                            .set_string(area.right() - margin as u16, y, hint, MUTED);
                    } else if available == 0 {
                        frame
                            .buffer_mut()
                            .set_string(area.right() - 1, y, "…", MUTED);
                    }
                }
            } else if preview && line.text.width() > width {
                available -= 1;
                frame
                    .buffer_mut()
                    .set_string(area.right() - 1, y, "…", MUTED);
            }
            let start = glyphs.partition_point(|g| g.x < first);
            for g in &glyphs[start..] {
                let x = g.x - left;
                if x >= available {
                    break;
                }
                let mut style = g.style;
                if let Some(find) = &self.find {
                    let i = find.hits.partition_point(|h| h.end <= g.bytes.start);
                    if find.hits.get(i).is_some_and(|h| h.start < g.bytes.end) {
                        style = if i == find.current {
                            style.bg(SELECTED).fg(TEXT)
                        } else {
                            style.add_modifier(Modifier::UNDERLINED)
                        };
                    }
                }
                frame.buffer_mut().set_stringn(
                    area.x + x as u16,
                    y,
                    &self.plain[g.bytes.clone()],
                    available - x,
                    style,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Tab, ui};
    use KeyCode::*;
    use ratatui::{
        Terminal,
        backend::TestBackend,
        crossterm::event::{KeyEvent, KeyModifiers},
    };
    use std::collections::BTreeSet;

    fn screen_rows(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, "DEMO", app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    fn screen(app: &mut App, width: u16) -> String {
        screen_rows(app, width, 16).concat()
    }

    fn key(app: &mut App, key: KeyCode) {
        assert!(app.handle_key(key.into()).is_continue());
    }

    #[test]
    fn demo_exercises_the_same_pretty_and_raw_pipeline() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        for c in "/84200".chars() {
            key(&mut app, Char(c));
        }
        key(&mut app, Enter);
        app.tick_demo();
        let pretty = screen(&mut app, 94);
        assert!(
            pretty.contains("0.36800") && !pretty.contains("0.36800000"),
            "{pretty}"
        );
        key(&mut app, Char('p'));
        assert!(screen(&mut app, 94).contains("0.36800000"));
    }

    fn training_log() -> App {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        app.preview=(100..145).map(|step|format!(
            "{{'step': {step}, 'loss': 0.521410048, 'learning_rate': 2.500005e-5, 'supervised_tokens_seen': 3875253050, 'speed': 48947.2903}}\n"
        )).collect();
        app
    }

    #[test]
    fn clipped_metrics_pin_headers_pan_and_keep_messages_visible() {
        let mut app = training_log();
        let text = screen(&mut app, 52);
        assert!(
            text.contains("step") && text.contains("…+") && text.contains("144"),
            "{text}"
        );
        app.preview.push_str("WARNING: saving");
        key(&mut app, Enter);
        let text = screen(&mut app, 52);
        assert!(
            text.contains("learning_rate") && text.contains("0.52141") && !text.contains("48947")
        );
        for _ in 0..8 {
            key(&mut app, Right);
        }
        let text = screen(&mut app, 52);
        assert!(
            text.contains("speed") && text.contains("48947") && text.contains("WARNING: saving"),
            "{text}"
        );
        key(&mut app, Char('G'));
        assert!(screen(&mut app, 52).contains("step"));
        for c in "/48947".chars() {
            key(&mut app, Char(c));
        }
        key(&mut app, Enter);
        let text = screen(&mut app, 52);
        assert!(text.contains("1/45") && text.contains("48947"));
    }

    #[test]
    fn paging_in_both_directions_shows_every_metric_record_and_message() {
        let ctrl = |c| KeyEvent::new(Char(c), KeyModifiers::CONTROL);
        let visible_steps = |app: &mut App| -> BTreeSet<u16> {
            screen_rows(app, 86, 16)
                .iter()
                .filter_map(|row| {
                    let row = row.trim();
                    row.strip_prefix("OBS ")
                        .or_else(|| row.strip_prefix("{'step': "))
                        .unwrap_or(row)
                        .split_whitespace()
                        .next()?
                        .trim_end_matches(',')
                        .parse()
                        .ok()
                })
                .filter(|step| (100..145).contains(step))
                .collect()
        };
        let all_steps = (100..145).collect::<BTreeSet<_>>();
        for (up, down) in [(PageUp.into(), PageDown.into()), (ctrl('b'), ctrl('f'))] {
            for mixed in [false, true] {
                let mut app = training_log();
                if mixed {
                    app.preview = app
                        .preview
                        .lines()
                        .enumerate()
                        .map(|(i, line)| {
                            if matches!(i, 0 | 13 | 14 | 29 | 42 | 44) {
                                // Exercise wrapped text before, between and after tables.
                                format!("OBS {} {}\n", 100 + i, "note ".repeat(22))
                            } else {
                                format!("{line}\n")
                            }
                        })
                        .collect();
                }
                key(&mut app, Enter);
                let mut backward = visible_steps(&mut app);
                assert!(backward.contains(&144));
                for _ in 0..8 {
                    assert!(app.handle_key(up).is_continue());
                    backward.extend(visible_steps(&mut app));
                }
                assert_eq!(backward, all_steps, "paging up: {up:?}, mixed={mixed}");

                let mut forward = visible_steps(&mut app);
                for _ in 0..8 {
                    assert!(app.handle_key(down).is_continue());
                    forward.extend(visible_steps(&mut app));
                }
                assert_eq!(forward, all_steps, "paging down: {down:?}, mixed={mixed}");
                assert!(app.reader.as_ref().unwrap().paused.is_none());
            }
        }
    }

    #[test]
    fn a_narrow_metric_table_omits_partial_values_and_can_pan_to_full_values() {
        let mut app = training_log();
        app.preview = concat!(
            "{\"total_supervised_tokens_seen\": 3875253050, \"loss\": 0.52141}\n",
            "{\"total_supervised_tokens_seen\": -4875253050, \"loss\": 0.61111}\n",
        )
        .into();
        for expanded in [false, true] {
            if expanded {
                key(&mut app, Enter);
            }
            let narrow = screen_rows(&mut app, 32, 18);
            assert!(narrow.iter().any(|row| row.contains("…+2")));
            assert!(
                narrow
                    .iter()
                    .all(|row| !row.contains("38752") && !row.contains("-4875")),
                "{narrow:?}"
            );
            assert_eq!(
                narrow
                    .iter()
                    .filter(|row| row.trim_matches([' ', '│']) == "…")
                    .count(),
                2
            );
        }
        key(&mut app, Right);
        let panned = screen_rows(&mut app, 32, 18).concat();
        assert!(panned.contains("3875253050") && panned.contains("-4875253050"));
        key(&mut app, Char('p'));
        let raw = screen(&mut app, 90);
        assert!(raw.contains("\"total_supervised_tokens_seen\": 3875253050"));
    }

    #[test]
    fn panning_across_a_wide_integer_never_shows_just_its_suffix() {
        let mut app = training_log();
        app.preview = concat!(
            "{\"counter\": 18446744073709551615, \"ok\": 1}\n",
            "{\"counter\": -9223372036854775808, \"ok\": 0}\n",
        )
        .into();
        key(&mut app, Enter);
        screen_rows(&mut app, 24, 18);
        key(&mut app, Right);
        let panned = screen_rows(&mut app, 24, 18).concat();
        assert!(panned.contains("ok"));
        assert!(
            !panned.contains("9551615") && !panned.contains("4775808"),
            "{panned}"
        );
    }

    #[test]
    fn raw_uses_original_records_after_scroll_and_refresh() {
        let mut app = training_log();
        key(&mut app, Enter);
        screen(&mut app, 64);
        key(&mut app, PageUp);
        screen(&mut app, 64);
        let reader = app.reader.as_ref().unwrap();
        let row = &reader.view.rows[reader.paused.as_ref().unwrap().0];
        let source = app.log_view.lines[row.logical].source;
        app.preview = "replacement".into();
        key(&mut app, Char('p'));
        let text = screen(&mut app, 64);
        assert!(
            text.contains(&format!("'step': {}", source + 100)) && text.contains("0.521410048"),
            "{text}"
        );
        key(&mut app, Char('p'));
        let text = screen(&mut app, 64);
        assert!(text.contains("learning_rate") && text.contains("0.52141"));
        key(&mut app, Char('G'));
        assert!(screen(&mut app, 64).contains("replacement"));
    }

    #[test]
    fn search_handles_styles_wrap_and_live_updates() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        app.preview = format!(
            "{}loss=\x1b[32m0.1\x1b[0m\nloss=0.1\n{}",
            "界".repeat(23),
            "after\n".repeat(32)
        );
        key(&mut app, Enter);
        screen(&mut app, 52);
        for c in "/loss=0.1".chars() {
            key(&mut app, Char(c));
        }
        key(&mut app, Enter);
        app.preview = "new snapshot".into();
        assert!(screen(&mut app, 52).contains("1/2"));
        key(&mut app, Char('N'));
        assert!(screen(&mut app, 52).contains("2/2"));
        key(&mut app, Char('n'));
        key(&mut app, Char('w'));
        let text = screen(&mut app, 42);
        assert!(text.contains("1/2") && text.contains("loss=0.1"));
        assert!(app.reader.as_ref().unwrap().view.left > 0);
        key(&mut app, Esc);
        assert!(app.reader.is_some() && app.search.is_none());
        key(&mut app, Char('G'));
        assert!(screen(&mut app, 52).contains("new snapshot"));
    }

    #[test]
    fn preview_clips_and_reader_pans_without_splitting_wide_text() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        app.preview = format!("{}END", "界".repeat(35));
        assert!(screen(&mut app, 52).contains('…'));
        key(&mut app, Enter);
        assert!(screen(&mut app, 52).contains("END"));
        key(&mut app, Char('w'));
        assert!(!screen(&mut app, 52).contains("END"));
        for _ in 0..6 {
            key(&mut app, Right);
        }
        assert!(screen(&mut app, 52).contains("END"));
        key(&mut app, Left);
        assert!(!screen(&mut app, 52).contains("END"));
    }

    #[test]
    fn rewrapping_anchors_the_visible_part_of_a_long_line() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        app.preview = format!(
            "{}MARK{}\n{}",
            "x".repeat(110),
            "z".repeat(40),
            "tail\n".repeat(28)
        );
        key(&mut app, Enter);
        key(&mut app, Char('w'));
        screen(&mut app, 52);
        key(&mut app, Home);
        for _ in 0..13 {
            key(&mut app, Right);
        }
        assert!(screen(&mut app, 52).contains("MARK"));
        key(&mut app, Char('w'));
        assert!(screen(&mut app, 52).contains("MARK"));
        assert_eq!(app.reader.as_ref().unwrap().paused.as_ref().unwrap().0, 2);
    }

    fn find(app: &mut App, pattern: &str) {
        key(app, Char('/'));
        for c in pattern.chars() {
            key(app, Char(c));
        }
        key(app, Enter);
    }

    fn fail_log_read(app: &mut App, error: &str) {
        app.log.request(std::time::Duration::ZERO);
        assert!(
            app.log
                .poll(0, || Err(std::io::Error::other(error)))
                .unwrap()
                .is_err()
        );
    }

    fn assert_status_without_snapshot(app: &mut App, status: &str) {
        assert!(screen(app, 96).contains(status));
        for code in [Char('/'), PageUp, Home, Right] {
            key(app, code);
        }
        let reader = app.reader.as_ref().unwrap();
        assert!(
            reader.paused.is_none() && reader.view.find.is_none(),
            "{status}"
        );
        assert!(!screen(app, 96).contains("PAUSED"));
    }

    #[test]
    fn search_before_the_first_log_does_not_freeze_loading_or_a_read_error() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        key(&mut app, Enter);
        assert_status_without_snapshot(&mut app, "Loading…");
        fail_log_read(&mut app, "Temporary read failure");
        assert_status_without_snapshot(&mut app, "Temporary read failure");

        app.log.request(std::time::Duration::ZERO);
        assert!(app.tick_demo());
        let body = screen(&mut app, 96);
        assert!(body.contains("Checkpoint saved") && !body.contains("PAUSED"));
        assert!(!body.contains("Loading…") && !body.contains("Temporary read failure"));
    }

    #[test]
    fn waiting_and_empty_log_statuses_are_not_searchable() {
        let mut pending = App::default();
        pending.replace(crate::slurm::jobs("1|PENDING|0|Priority|job", ""));
        pending.show_tab(Tab::Jobs);
        key(&mut pending, Enter);
        assert_status_without_snapshot(&mut pending, "Waiting · Priority");

        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        key(&mut app, Enter);
        key(&mut app, Char('e'));
        assert!(app.stderr && app.tick_demo());
        assert_status_without_snapshot(&mut app, "Empty log · e switches stream");
        // A later refresh supplies a real body for the same selected job and stream.
        let i = app.table.selected().unwrap();
        app.jobs[i].state = "FAILED".into();
        app.log.request(std::time::Duration::ZERO);
        assert!(app.tick_demo());
        let body = screen(&mut app, 96);
        assert!(app.stderr && body.contains("FileNotFoundError"));
        assert!(!body.contains("PAUSED") && !body.contains("Empty log"));
    }

    #[test]
    fn a_real_loading_line_survives_an_error_and_stays_searchable_if_the_tail_empties() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        assert!(app.tick_demo());
        key(&mut app, Enter);
        app.preview = "Loading…".into();
        let last_good = app.log.updated.clone();
        fail_log_read(&mut app, "Temporary read failure");
        let body = screen(&mut app, 96);
        assert!(body.contains("Loading…") && body.contains("Temporary read failure"));
        assert_eq!(app.log.updated, last_good);
        find(&mut app, "Temporary read failure");
        assert!(screen(&mut app, 96).contains("0/0  /Temporary read failure"));
        key(&mut app, Esc);

        // The live file is now empty, but search can still use the real frozen body.
        app.preview.clear();
        app.log.error.clear();
        find(&mut app, "Loading…");
        let body = screen(&mut app, 96);
        assert!(body.contains("1/1  /Loading…") && body.contains("PAUSED"));
        key(&mut app, Char('G'));
        assert_status_without_snapshot(&mut app, "Empty log · e switches stream");
    }

    #[test]
    fn stdout_shortcut_only_resets_the_reader_on_a_real_stream_change() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        for c in "/84231_107".chars() {
            key(&mut app, Char(c));
        }
        key(&mut app, Enter);
        assert!(app.stderr);
        key(&mut app, Char('o'));
        assert!(!app.stderr && app.tick_demo());
        key(&mut app, Enter);
        screen(&mut app, 96);
        find(&mut app, "batch");
        let paused = app.reader.as_ref().unwrap().paused.clone();
        let updated = app.log.updated.clone();
        let before = screen(&mut app, 96);
        assert!(paused.is_some() && before.contains("/batch"));
        assert!(app.log.wait().is_none());

        key(&mut app, Char('o'));
        assert!(!app.stderr);
        assert_eq!(app.reader.as_ref().unwrap().paused, paused);
        assert_eq!(app.log.updated, updated);
        assert!(app.log.wait().is_none());
        assert_eq!(screen(&mut app, 96), before);

        key(&mut app, Char('e'));
        assert!(app.stderr && app.log.wait().is_some());
        let reader = app.reader.as_ref().unwrap();
        assert!(reader.paused.is_none() && reader.view.find.is_none());
        assert!(app.tick_demo());
        assert!(screen(&mut app, 96).contains("FileNotFoundError"));
    }

    #[test]
    fn editing_search_captures_shortcuts_and_switching_stream_clears_matches() {
        let mut app = App::demo();
        app.show_tab(Tab::Jobs);
        app.tick_demo();
        key(&mut app, Enter);
        screen(&mut app, 90);
        for c in "/qwpne".chars() {
            key(&mut app, Char(c));
        }
        assert!(!app.raw_log && !app.stderr);
        assert!(screen(&mut app, 90).contains("0/0  /qwpne"));
        key(&mut app, Enter);
        key(&mut app, Char('e'));
        assert!(app.stderr);
        let reader = app.reader.unwrap();
        assert!(reader.paused.is_none() && reader.view.find.is_none());
    }
}
