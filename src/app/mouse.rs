//! Hit areas belong to the last rendered frame. Register them beside the labels
//! so a resize, a changing badge or a scrolled table cannot leave stale targets.
use super::{App, Tab};
use crate::{
    activity::Kind,
    theme::{BLUE, MUTED},
};
use ratatui::{
    crossterm::event::KeyCode,
    layout::{Position, Rect},
    style::Stylize,
    text::Line,
};
use std::ops::ControlFlow;

#[derive(Clone, Copy)]
pub(super) enum Panel {
    Jobs,
    Details,
    Log,
    Resources,
    Highlights,
    Events,
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Resume,
    Tab(Tab),
    Key(KeyCode),
    Window(Option<i64>),
    Filter(Option<Kind>),
    Group(usize),
    Event(usize),
    Job(usize),
}

#[derive(Default)]
pub(super) struct Targets {
    clicks: Vec<(Rect, Action)>,
    panels: Vec<(Rect, Panel)>,
}

impl Targets {
    pub fn clear(&mut self) {
        self.clicks.clear();
        self.panels.clear();
    }

    pub fn panel(&mut self, area: Rect, panel: Panel) {
        self.panels.push((area, panel));
    }

    /// Columns are terminal cells measured from the left of the rendered line.
    pub fn add(&mut self, area: Rect, start: usize, len: usize, action: Action) {
        if area.is_empty() || start >= area.width as usize {
            return;
        }
        let width = len.min(area.width as usize - start);
        self.clicks.push((
            Rect::new(area.x + start as u16, area.y, width as u16, 1),
            action,
        ));
    }

    pub fn rows(&mut self, area: Rect, offset: usize, len: usize, action: fn(usize) -> Action) {
        for (row, index) in area.rows().zip(offset..len) {
            self.add(row, 0, row.width as usize, action(index));
        }
    }

    /// A paired hint has two clickable directions. The label advances by default.
    pub fn shortcut(&mut self, area: Rect, x: usize, width: usize, key: &str) {
        use KeyCode::*;
        let (first, second) = match key {
            "↑↓" => (Up, Some((1, Down))),
            "←→" => (Left, Some((1, Right))),
            "PgUp/Dn" => (PageUp, Some((4, PageDown))),
            "gg/G" => (Home, Some((3, Char('G')))),
            "n/N" => (Char('n'), Some((2, Char('N')))),
            "t/T" => (Char('t'), Some((2, Char('T')))),
            "Esc" => (Esc, None),
            "Tab" => (Tab, None),
            "Enter" => (Enter, None),
            _ if key.len() == 1 => (Char(key.as_bytes()[0] as char), None),
            _ => return,
        };
        if let Some((split, next)) = second {
            self.add(area, x, split, Action::Key(first));
            self.add(area, x + split, width - split, Action::Key(next));
        } else {
            self.add(area, x, width, Action::Key(first));
        }
    }

    pub fn hints(&mut self, area: Rect, line: &mut Line<'_>, keys: &[(&str, &str)]) {
        for &(key, label) in keys {
            let x = line.width();
            let name = format!(" {key} ").fg(BLUE).bold();
            let hint = format!("{label} ").fg(MUTED);
            let width = name.width() + hint.width();
            if x + width > area.width as usize {
                break;
            }
            self.shortcut(area, x + 1, width - 2, key);
            line.push_span(name);
            line.push_span(hint);
        }
    }
}

impl App {
    pub(crate) fn wheel(&mut self, x: u16, y: u16, up: bool) {
        let Some(&(area, panel)) = self
            .targets
            .panels
            .iter()
            .find(|(rect, _)| rect.contains(Position::new(x, y)))
        else {
            return;
        };
        self.count = 0;
        self.pending_g = false;
        let page = if up {
            KeyCode::PageUp
        } else {
            KeyCode::PageDown
        };
        let line = if up { KeyCode::Up } else { KeyCode::Down };
        match panel {
            Panel::Jobs if self.search.is_none() => self.jobs_list_key(page, 1),
            Panel::Jobs => {}
            Panel::Details => self.scroll_details(line, 3),
            Panel::Log => {
                let reader = self.reader.as_mut().unwrap_or(&mut self.preview_reader);
                reader.scroll(line, &self.preview, 3);
            }
            Panel::Resources => self.resources.key(page, 1),
            Panel::Highlights | Panel::Events => {
                let highlights = matches!(panel, Panel::Highlights);
                self.activity.highlights.focused = highlights;
                self.list_page = area
                    .height
                    .saturating_sub(if highlights { 2 } else { 3 })
                    .max(1);
                self.activity_key(page, 1);
            }
        }
    }

    pub(crate) fn click(&mut self, x: u16, y: u16) -> ControlFlow<()> {
        let Some(&(_, action)) = self
            .targets
            .clicks
            .iter()
            .find(|(r, _)| r.contains(Position::new(x, y)))
        else {
            return ControlFlow::Continue(());
        };
        self.count = 0;
        self.pending_g = false;
        match action {
            Action::Resume => {
                let reader = self.reader.as_mut().unwrap_or(&mut self.preview_reader);
                reader.read_key(KeyCode::End, &self.preview);
            }
            Action::Key(key) => return self.handle_key(key.into()),
            Action::Tab(tab) => {
                if tab != self.tab {
                    // Keep the visible filter but finish editing before leaving Jobs.
                    self.search = None;
                    self.show_tab(tab);
                }
            }
            Action::Window(hours) => {
                self.activity.set_window(hours);
                self.activity.rebuild(&self.live, &self.recent);
            }
            Action::Filter(kind) => {
                self.activity.set_filter(kind);
                self.activity.rebuild(&self.live, &self.recent);
            }
            Action::Group(i) => {
                self.activity.highlights.table.select(Some(i));
                self.activity.open_highlight();
            }
            Action::Event(i) => {
                self.activity.highlights.focused = false;
                self.activity.table.select(Some(i));
                self.inspect_event(false);
            }
            Action::Job(i) => {
                self.search = None;
                if let Some(current) = self.table.selected() {
                    self.move_by(i as isize - current as isize);
                }
            }
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ui;
    use ratatui::{Terminal, backend::TestBackend};

    /// Locate labels in the rendered cells, independently of the hit map.
    fn click(app: &mut App, width: u16, height: u16, label: &str) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, "DEMO", app)).unwrap();
        let cells = terminal.backend().buffer().content();
        let chars = label.chars().map(|c| c.to_string()).collect::<Vec<_>>();
        let i = cells
            .windows(chars.len())
            .position(|row| row.iter().zip(&chars).all(|(c, w)| c.symbol() == w))
            .unwrap_or_else(|| panic!("missing {label} at {width}"));
        let x = (i % width as usize) as u16;
        let y = (i / width as usize) as u16;
        assert!(app.click(x, y).is_continue());
        app.tick_demo();
    }

    #[test]
    fn preview_wheel_freezes_and_resumes_without_selecting_another_job() {
        let mut app = App::demo();
        click(&mut app, 100, 30, "Jobs");
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut draw = |app: &mut App| {
            terminal.draw(|f| ui::draw(f, "DEMO", app)).unwrap();
        };
        app.preview = (0..120).map(|i| format!("line {i}\n")).collect();
        draw(&mut app);
        let job = app.table.selected();
        let bottom = app.preview_reader.bottom;
        app.wheel(10, 24, true);
        app.preview.push_str("new output");
        draw(&mut app);
        let (top, text) = app.preview_reader.paused.as_ref().unwrap();
        assert_eq!(*top, bottom - 3);
        assert!(!text.contains("new output"));
        assert_eq!(job, app.table.selected());
        app.wheel(10, 24, false);
        draw(&mut app);
        assert!(app.preview_reader.paused.is_none());
        assert_eq!(app.preview_reader.bottom, bottom + 1);
        app.wheel(10, 24, true);
        app.wheel(10, 6, false);
        assert_ne!(job, app.table.selected());
        assert!(app.preview_reader.paused.is_none());
    }

    #[test]
    fn expanded_log_keeps_the_frozen_preview_and_scrolls_by_three_rows() {
        let mut app = App::demo();
        click(&mut app, 100, 30, "Jobs");
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        app.preview = "x".repeat(110) + &"\nline".repeat(100);
        terminal.draw(|f| ui::draw(f, "DEMO", &mut app)).unwrap();
        for _ in 0..10 {
            app.wheel(10, 24, true);
        }
        let top = app.preview_reader.paused.as_ref().unwrap().0;
        app.preview = "updated".into();
        assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
        terminal.draw(|f| ui::draw(f, "DEMO", &mut app)).unwrap();
        app.wheel(10, 6, true);
        let (row, text) = app.reader.unwrap().paused.unwrap();
        assert_eq!(row, top + 1 - 3);
        assert!(text.starts_with('x'));
    }

    #[test]
    fn tabs_footer_and_log_controls_track_size_and_badge() {
        let mut app = App::demo();
        for (width, height) in [(110, 32), (50, 16)] {
            click(&mut app, width, height, "Jobs");
            assert_eq!(app.tab, Tab::Jobs);
            click(&mut app, width, height, "Pretty");
            assert!(app.raw_log);
            click(&mut app, width, height, "Raw");
            assert!(!app.raw_log);
            click(&mut app, width, height, "stdout");
            assert!(app.stderr);
            click(&mut app, width, height, "stderr");
            click(&mut app, width, height, "expand");
            assert!(app.reader.is_some());
            click(&mut app, width, height, "wrap");
            assert!(app.reader.as_ref().unwrap().view.no_wrap);
            click(&mut app, width, height, "Resources");
            assert_eq!(app.tab, Tab::Resources);
            click(&mut app, width, height, "Esc");
            assert_eq!(app.tab, Tab::Jobs);
            assert!(app.handle_key(KeyCode::Esc.into()).is_continue());
            click(&mut app, width, height, "Activity");
            assert_eq!(app.tab, Tab::Activity);
        }
    }

    #[test]
    fn wrapped_activity_filters_and_drill_down() {
        for width in [32, 50, 80, 120] {
            let mut app = App::demo();
            click(&mut app, width, 38, "24h");
            assert_eq!(app.activity.hours, Some(24));
            click(&mut app, width, 38, "Failed");
            assert_eq!(app.activity.filter, Some(Kind::Failed));
            click(&mut app, width, 38, "12 Failed");
            assert!(app.activity.highlights.opened);
            click(&mut app, width, 38, "›");
            assert_eq!(app.tab, Tab::Jobs);
            assert_eq!(app.selected().unwrap().id, "84231_107");
        }
    }

    #[test]
    fn click_uses_the_scrolled_job_offset_and_exits_filter_editing() {
        let mut app = App::demo();
        click(&mut app, 110, 32, "Jobs");
        click(&mut app, 110, 32, "filter");
        assert!(app.search.is_some());
        click(&mut app, 110, 32, "apply");
        assert!(app.search.is_none());
        assert!(app.handle_key(KeyCode::PageDown.into()).is_continue());
        let id = app.jobs[app.visible[app.table.offset() + 2]].id.clone();
        click(&mut app, 110, 32, &id);
        assert_eq!(app.selected().unwrap().id, id);
    }
}
