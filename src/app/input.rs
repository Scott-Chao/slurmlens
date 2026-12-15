//! Keyboard routing. Search owns text input, then global shortcuts take priority
//! over the active tab. Within Jobs, Esc closes one layer at a time.
use super::{App, Tab};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;
use std::{ops::ControlFlow, time::Duration};

/// Shift the viewport along with the selection. Moving only the cursor would
/// scroll just one row on the first PageDown from the top of a full table.
fn page_delta(table: &mut TableState, len: usize, height: u16, key: KeyCode) -> isize {
    let page = usize::from(height.max(1));
    let delta = if key == KeyCode::PageUp {
        -(page as isize)
    } else {
        page as isize
    };
    *table.offset_mut() = table
        .offset()
        .saturating_add_signed(delta)
        .min(len.saturating_sub(page));
    delta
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
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> ControlFlow<()> {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return ControlFlow::Break(());
        }
        if self.search.is_some() {
            self.edit_filter(key.code);
            return ControlFlow::Continue(());
        }
        let pending = std::mem::take(&mut self.count);
        if pending > 0 && key.code == KeyCode::Esc {
            return ControlFlow::Continue(());
        }
        if self.tab == Tab::Jobs
            && self.details.is_none()
            && let Some(reader) = &mut self.reader
            && reader.read_key(key.code, &self.preview)
        {
            return ControlFlow::Continue(());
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

    /// Handle page exits and immediate refreshes before passing movement keys to the panels.
    fn resources_key(&mut self, key: KeyCode, count: u16) {
        match key {
            KeyCode::Esc | KeyCode::Char('g') => self.show_tab(Tab::Jobs),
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
            KeyCode::Char('g') if self.reader.is_none() => self.show_tab(Tab::Resources),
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
                self.details = None;
                self.stderr = key == KeyCode::Char('e') && !self.stderr;
                self.schedule_preview();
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
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-(count as isize)),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(count as isize),
            KeyCode::PageUp | KeyCode::PageDown => {
                let delta = page_delta(&mut self.table, self.jobs.len(), self.list_page, key);
                self.move_by(delta);
            }
            _ => {}
        }
    }

    /// Route keys between highlights and individual events. Window and filter changes reuse
    /// local snapshots. A reset requests fresh data from both sources.
    pub(super) fn activity_key(&mut self, key: KeyCode, count: u16) {
        use KeyCode::{Char, Down, End, Enter, Esc, Home, Left, PageDown, PageUp, Right, Up};
        match key {
            Char('g') => self.show_tab(Tab::Resources),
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
                let a = &mut self.activity;
                let (table, len) = if a.highlights.focused {
                    (&mut a.highlights.table, a.highlights.groups.len())
                } else {
                    let len = a.visible_events().len();
                    (&mut a.table, len)
                };
                let (Some(index), Some(last)) = (table.selected(), len.checked_sub(1)) else {
                    return;
                };
                let next = match key {
                    Up | Char('k') => index.saturating_sub(usize::from(count)),
                    Down | Char('j') => (index + usize::from(count)).min(last),
                    PageUp | PageDown => index
                        .saturating_add_signed(page_delta(table, len, self.list_page, key))
                        .min(last),
                    Home => 0,
                    End | Char('G') => last,
                    _ => return,
                };
                table.select(Some(next));
            }
        }
    }
}
