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

#[derive(Default)]
pub(super) struct Viewport {
    pub(super) no_wrap: bool,
    pub(super) find: Option<Find>,
    left: usize,
    max_left: usize,
    layout: Option<(usize, usize, bool)>,
    plain: String,
    glyphs: Vec<Glyph>,
    // Index of the first glyph on each visual row, including empty rows.
    rows: Vec<usize>,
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
            Char('/') => {
                self.paused
                    .get_or_insert_with(|| (self.bottom, latest.to_owned()));
                view.find = Some(Find {
                    editing: true,
                    ..Default::default()
                });
            }
            Char('w') => view.no_wrap = !view.no_wrap,
            Left if view.no_wrap => view.left = view.left.saturating_sub(8),
            Right if view.no_wrap && view.left < view.max_left => {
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
    ) {
        if area.is_empty() {
            return;
        }
        let source = self.paused.as_ref().map_or(latest, |(_, s)| s.as_str());
        let log = cache.prepare(source, raw);
        let width = usize::from(area.width);
        let view = &mut self.view;
        let layout = (log.revision, width, view.no_wrap);
        if view.layout != Some(layout) {
            // Retain the source position of the top row across resize and wrap changes.
            let anchor = self.paused.as_ref().and_then(|(row, _)| {
                let start = *view.rows.get(*row)?;
                let end = view
                    .rows
                    .get(*row + 1)
                    .copied()
                    .unwrap_or(view.glyphs.len());
                let line = &view.glyphs[start..end];
                let skip = line.partition_point(|g| g.x < view.left);
                Some(start + skip.min(line.len().saturating_sub(1)))
            });
            let changed = view.layout.is_none_or(|old| old.0 != log.revision);
            // A paused preview stores logical lines. Convert its top line to a
            // wrapped screen row on the first draw after expanding.
            let from_preview = view.layout.is_none();
            view.reflow(log, width);
            if from_preview && let Some((top, _)) = &mut self.paused {
                let byte = view
                    .plain
                    .split_inclusive('\n')
                    .take(*top)
                    .map(str::len)
                    .sum::<usize>();
                *top = view.row_at(view.glyphs.partition_point(|g| g.bytes.start < byte));
            }
            view.layout = Some(layout);
            if let Some(find) = &mut view.find {
                if changed {
                    find.update(&view.plain);
                }
                find.reveal = true;
            }
            if let (Some(index), Some((top, _))) = (anchor, &mut self.paused) {
                *top = view.row_at(index);
                if view.no_wrap
                    && let Some(glyph) = view.glyphs.get(index)
                {
                    view.left = glyph.x.min(view.max_left);
                }
            }
        }
        self.page = usize::from(area.height);
        self.bottom = view.rows.len().saturating_sub(self.page);
        let mut top = self.bottom;
        if let Some((offset, _)) = &mut self.paused {
            if let Some(find) = &mut view.find
                && std::mem::take(&mut find.reveal)
                && let Some(hit) = find.hits.get(find.current)
            {
                let index = view.glyphs.partition_point(|g| g.bytes.end <= hit.start);
                *offset = view.row_at(index).saturating_sub(self.page / 2);
                if view.no_wrap
                    && let Some(glyph) = view.glyphs.get(index)
                {
                    view.left = glyph.x.saturating_sub(width / 4).min(view.max_left);
                }
            }
            *offset = (*offset).min(self.bottom);
            top = *offset;
        }
        view.paint(frame, area, top);
    }
}

impl Viewport {
    fn row_at(&self, index: usize) -> usize {
        self.rows
            .partition_point(|&first| first <= index)
            .saturating_sub(1)
    }

    /// Lay out hard-wrapped rows at grapheme boundaries once per snapshot or resize.
    fn reflow(&mut self, log: &LogView, width: usize) {
        self.rows.clear();
        self.glyphs.clear();
        self.plain.clear();
        self.max_left = 0;
        for line in &log.lines {
            self.rows.push(self.glyphs.len());
            let mut x = 0;
            for g in line.styled_graphemes(Style::default()) {
                let w = usize::from(g.symbol.cell_width());
                if !self.no_wrap && x > 0 && x + w > width {
                    self.rows.push(self.glyphs.len());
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
            self.max_left = self.max_left.max(x.saturating_sub(width));
            self.plain.push('\n');
        }
        self.left = if self.no_wrap {
            self.left.min(self.max_left)
        } else {
            0
        };
    }

    fn paint(&self, frame: &mut Frame, area: Rect, top: usize) {
        let width = usize::from(area.width);
        for (row, y) in (top..self.rows.len()).zip(area.y..area.bottom()) {
            let end = self.rows.get(row + 1).copied().unwrap_or(self.glyphs.len());
            let line = &self.glyphs[self.rows[row]..end];
            let start = line.partition_point(|g| g.x < self.left);
            for g in &line[start..] {
                let x = g.x - self.left;
                if x >= width {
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
                    width - x,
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
    use ratatui::{Terminal, backend::TestBackend};

    fn screen(app: &mut App, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 16)).unwrap();
        terminal.draw(|f| ui::draw(f, "DEMO", app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    fn key(app: &mut App, key: KeyCode) {
        assert!(app.handle_key(key.into()).is_continue());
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
