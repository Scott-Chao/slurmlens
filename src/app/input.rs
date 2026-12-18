//! Keyboard routing. Search owns text input, then global shortcuts take priority
//! over the active tab. Within Jobs, Esc closes one layer at a time.
use super::{App, Tab};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;
use std::{ops::ControlFlow, time::Duration};

/// Move the viewport and cursor together for paging. Single-line Vim
/// scrolling only moves the cursor when it would otherwise leave the screen.
fn scroll_table(
    table: &mut TableState,
    len: usize,
    height: u16,
    delta: isize,
    keep_cursor: bool,
) -> isize {
    let page = usize::from(height.max(1));
    let top = table
        .offset()
        .saturating_add_signed(delta)
        .min(len.saturating_sub(page));
    *table.offset_mut() = top;
    if keep_cursor && let Some(i) = table.selected() {
        return i.clamp(top, top + page - 1) as isize - i as isize;
    }
    delta
}

fn table_delta(table: &mut TableState, len: usize, height: u16, key: KeyCode, count: u16) -> isize {
    use KeyCode::*;
    let Some(index) = table.selected() else {
        return 0;
    };
    let first = table.offset();
    let last = (first + usize::from(height.max(1)))
        .min(len)
        .saturating_sub(1);
    let target = match key {
        Up | Char('k') => return -(count as isize),
        Down | Char('j') => return count as isize,
        PageUp | PageDown => {
            let page = height.max(1) as isize;
            return scroll_table(
                table,
                len,
                height,
                if key == PageUp { -page } else { page },
                false,
            );
        }
        Home => 0,
        End | Char('G') => len.saturating_sub(1),
        Char('H') => first,
        Char('M') => (first + last) / 2,
        Char('L') => last,
        _ => return 0,
    };
    target as isize - index as isize
}

impl Tab {
    fn next(self) -> Self {
        match self {
            Self::Activity => Self::Jobs,
            Self::Jobs => Self::Resources,
            Self::Resources => Self::Activity,
        }
    }

    fn previous(self) -> Self {
        match self {
            Self::Activity => Self::Resources,
            Self::Jobs => Self::Activity,
            Self::Resources => Self::Jobs,
        }
    }
}

impl App {
    /// Dispatch a key press and return a break only when the terminal loop should exit. Search
    /// captures ordinary shortcuts, including q.
    pub(crate) fn handle_key(&mut self, mut key: KeyEvent) -> ControlFlow<()> {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return ControlFlow::Break(());
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control {
            if self.search.is_none()
                && !(self.tab == Tab::Jobs
                    && self.details.is_none()
                    && self
                        .reader
                        .as_ref()
                        .and_then(|r| r.view.find.as_ref())
                        .is_some_and(|f| f.editing))
            {
                self.count = 0;
                self.pending_g = false;
                self.control_scroll(key.code);
            }
            return ControlFlow::Continue(());
        }
        if self.search.is_some() {
            self.edit_filter(key.code);
            return ControlFlow::Continue(());
        }
        let pending = std::mem::take(&mut self.count);
        let pending_g = std::mem::take(&mut self.pending_g);
        if (pending > 0 || pending_g) && key.code == KeyCode::Esc {
            return ControlFlow::Continue(());
        }
        if self.tab == Tab::Jobs
            && self.details.is_none()
            && let Some(reader) = &mut self.reader
            && reader.read_key(key.code, &self.preview)
        {
            return ControlFlow::Continue(());
        }
        if key.code == KeyCode::Char('g') {
            if !pending_g {
                self.pending_g = true;
                return ControlFlow::Continue(());
            }
            key.code = KeyCode::Home;
        }
        // Text entry above owns digits. Unrelated commands discard the prefix.
        let count = match key.code {
            KeyCode::Char(c @ '0'..='9') if key.modifiers.is_empty() => {
                self.count = pending
                    .saturating_mul(10)
                    .saturating_add(u16::from(c as u8 - b'0'));
                return ControlFlow::Continue(());
            }
            KeyCode::Char('j' | 'k') => pending.max(1),
            _ => 1,
        };
        match key.code {
            KeyCode::Tab => self.show_tab(self.tab.next()),
            KeyCode::BackTab => self.show_tab(self.tab.previous()),
            KeyCode::Char('q') if self.tab != Tab::Jobs => return ControlFlow::Break(()),
            code => match self.tab {
                Tab::Activity => self.activity_key(code, count),
                Tab::Resources => self.resources_key(code, count),
                Tab::Jobs => return self.jobs_key(code, count),
            },
        }
        ControlFlow::Continue(())
    }

    fn activity_table(&mut self) -> (&mut TableState, usize) {
        let a = &mut self.activity;
        if a.highlights.focused {
            (&mut a.highlights.table, a.highlights.groups.len())
        } else {
            let len = a.visible_events().len();
            (&mut a.table, len)
        }
    }

    fn control_scroll(&mut self, key: KeyCode) {
        use KeyCode::{Char, Down, Up};
        let line = match key {
            Char('b' | 'u' | 'y') => Up,
            Char('f' | 'd' | 'e') => Down,
            _ => return,
        };
        let single = matches!(key, Char('y' | 'e'));
        let rows = |height: u16| match key {
            Char('b' | 'f') => height.max(1),
            Char('u' | 'd') => (height / 2).max(1),
            _ => 1,
        };
        let height = self.list_page;
        let delta = rows(height) as isize * if line == Up { -1 } else { 1 };
        match self.tab {
            Tab::Resources => self.resources.key(line, rows(self.resources.page)),
            Tab::Activity => {
                let (table, len) = self.activity_table();
                let step = scroll_table(table, len, height, delta, single);
                if let Some(i) = table.selected() {
                    table.select(Some(
                        i.saturating_add_signed(step).min(len.saturating_sub(1)),
                    ));
                }
            }
            Tab::Jobs => {
                if let Some(view) = &self.details {
                    self.scroll_details(line, rows(view.page));
                } else if let Some(reader) = &mut self.reader {
                    let motion = match key {
                        Char('b') => KeyCode::PageUp,
                        Char('f') => KeyCode::PageDown,
                        _ => line,
                    };
                    reader.scroll(motion, &self.preview, rows(reader.page as u16));
                } else {
                    let step =
                        scroll_table(&mut self.table, self.visible.len(), height, delta, single);
                    self.move_by(step);
                }
            }
        }
    }

    /// Handle page exits and immediate refreshes before passing movement keys to the panels.
    fn resources_key(&mut self, key: KeyCode, count: u16) {
        match key {
            KeyCode::Esc => self.show_tab(Tab::Jobs),
            KeyCode::Char('r') => {
                self.resources.refresh();
                self.queue.request(Duration::ZERO);
            }
            code => self.resources.key(code, count),
        }
    }

    /// Resolve overlapping shortcuts in order of focus. Details can cover either a preview or
    /// an expanded reader.
    fn jobs_key(&mut self, key: KeyCode, count: u16) -> ControlFlow<()> {
        match key {
            KeyCode::Esc | KeyCode::Char('q' | 'd') if self.details.is_some() => {
                self.details = None;
            }
            KeyCode::Char('p') if self.details.is_none() => self.raw_log = !self.raw_log,
            KeyCode::Char('r') => self.refresh(),
            code if self.details.is_some()
                && (self.reader.is_some()
                    || matches!(
                        code,
                        KeyCode::PageUp
                            | KeyCode::PageDown
                            | KeyCode::Home
                            | KeyCode::End
                            | KeyCode::Char('G')
                    )) =>
            {
                self.scroll_details(code, count)
            }
            KeyCode::Char('d') if self.selected().is_some() => self.open_details(),
            KeyCode::Esc | KeyCode::Char('q') if self.reader.is_some() => {
                self.reader = None;
                self.merge();
            }
            KeyCode::Esc if self.inspection.is_some() => {
                self.show_tab(Tab::Activity);
            }
            KeyCode::Char('q') => return ControlFlow::Break(()),
            KeyCode::Char('e' | 'o') if self.selected().is_some() => {
                let stderr = key == KeyCode::Char('e') && !self.stderr;
                if stderr != self.stderr {
                    self.details = None;
                    self.stderr = stderr;
                    self.schedule_preview();
                }
            }
            code => {
                if let Some(reader) = &mut self.reader {
                    reader.scroll(code, &self.preview, count);
                } else {
                    self.jobs_list_key(code, count);
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Handle list navigation and search once the log reader has released keyboard focus.
    pub(super) fn jobs_list_key(&mut self, key: KeyCode, count: u16) {
        match key {
            KeyCode::Char('/') => self.start_search(),
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.merge();
            }
            KeyCode::Enter if self.selected().is_some() => {
                self.details = None;
                self.reader = Some(std::mem::take(&mut self.preview_reader));
            }
            _ => {
                let delta = table_delta(
                    &mut self.table,
                    self.visible.len(),
                    self.list_page,
                    key,
                    count,
                );
                self.move_by(delta);
            }
        }
    }

    /// Route keys between highlights and individual events. Window and filter changes reuse
    /// local snapshots. A reset requests fresh data from both sources.
    pub(super) fn activity_key(&mut self, key: KeyCode, count: u16) {
        use KeyCode::{Char, Enter, Esc, Left, Right};
        match key {
            Char('t' | 'T') => {
                self.activity
                    .cycle_window(if key == Char('t') { 1 } else { -1 });
                self.activity.rebuild(&self.live, &self.recent);
            }
            Esc if self.activity.highlights.opened => self.activity.close_highlight(),
            Esc if self.activity.highlights.focused => self.activity.highlights.focused = false,
            Char('s') if !self.activity.highlights.groups.is_empty() => {
                if self.activity.highlights.opened {
                    self.activity.close_highlight();
                } else {
                    self.activity.highlights.focused = !self.activity.highlights.focused;
                }
            }
            Enter if self.activity.highlights.focused => self.activity.open_highlight(),
            Char('d') if self.activity.highlights.focused => {}
            Left | Right | Char('h' | 'l') | Esc => {
                if key == Esc {
                    self.activity.set_filter(None);
                } else {
                    self.activity.cycle(if matches!(key, Left | Char('h')) {
                        -1
                    } else {
                        1
                    });
                }
                self.activity.rebuild(&self.live, &self.recent);
            }
            Enter | Char('d') => self.inspect_event(key == Char('d')),
            Char('r') => self.refresh(),
            Char('C') if self.activity.baseline.is_some() && !self.activity.reset => {
                self.activity.reset = true;
                self.queue.cancel();
                self.history.cancel();
                self.queue.request(Duration::ZERO);
                self.history.request(Duration::ZERO);
            }
            _ => {
                let height = self.list_page;
                let (table, len) = self.activity_table();
                let delta = table_delta(table, len, height, key, count);
                if let Some(i) = table.selected() {
                    table.select(Some(
                        i.saturating_add_signed(delta).min(len.saturating_sub(1)),
                    ));
                }
            }
        }
    }
}
