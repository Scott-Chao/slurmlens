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
pub(super) enum Action {
    Tab(Tab),
    Key(KeyCode),
    Window(Option<i64>),
    Filter(Option<Kind>),
    Group(usize),
    Event(usize),
    Job(usize),
}

#[derive(Default)]
pub(super) struct Targets(Vec<(Rect, Action)>);

impl Targets {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Columns are terminal cells measured from the left of the rendered line.
    pub fn add(&mut self, area: Rect, start: usize, len: usize, action: Action) {
        if area.is_empty() || start >= area.width as usize {
            return;
        }
        let width = len.min(area.width as usize - start);
        self.0.push((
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
            "g/G" => (Char('g'), Some((2, Char('G')))),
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
    pub(crate) fn click(&mut self, x: u16, y: u16) -> ControlFlow<()> {
        let Some(&(_, action)) = self
            .targets
            .0
            .iter()
            .find(|(r, _)| r.contains(Position::new(x, y)))
        else {
            return ControlFlow::Continue(());
        };
        self.count = 0;
        match action {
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
        let id = app.jobs[app.table.offset() + 2].id.clone();
        click(&mut app, 110, 32, &id);
        assert_eq!(app.selected().unwrap().id, id);
    }
}
