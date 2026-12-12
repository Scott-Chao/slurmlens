//! Keyboard routing. Search owns text input, then global shortcuts take priority
//! over the active tab. Within Jobs, Esc closes one layer at a time.
use super::{App, Reader, Tab};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{ops::ControlFlow, time::Duration};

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
        if self.tab == Tab::Jobs
            && self.details.is_none()
            && let Some(reader) = &mut self.reader
            && reader.read_key(key.code, &self.preview)
        {
            return ControlFlow::Continue(());
        }
        match key.code {
            code if self.search.is_some() => self.edit_filter(code),
            KeyCode::Tab => self.show_tab(self.tab.next()),
            KeyCode::BackTab => self.show_tab(self.tab.previous()),
            KeyCode::Char('q') if self.tab != Tab::Jobs => return ControlFlow::Break(()),
            code => match self.tab {
                Tab::Activity => self.activity_key(code),
                Tab::Resources => self.resources_key(code),
                Tab::Jobs => return self.jobs_key(code),
            },
        }
        ControlFlow::Continue(())
    }

    /// Handle page exits and immediate refreshes before passing movement keys to the panels.
    fn resources_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Esc | KeyCode::Char('g') => self.show_tab(Tab::Jobs),
            KeyCode::Char('r') => {
                self.resources.refresh();
                self.queue.request(Duration::ZERO);
            }
            code => self.resources.key(code),
        }
    }

    /// Resolve overlapping shortcuts in order of focus. Details can cover either a preview or
    /// an expanded reader.
    fn jobs_key(&mut self, key: KeyCode) -> ControlFlow<()> {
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
                self.scroll_details(code)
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
                    reader.scroll(code, &self.preview);
                } else {
                    self.jobs_list_key(code);
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Handle list navigation and search once the log reader has released keyboard focus.
    fn jobs_list_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Char('/') => self.start_search(),
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.merge();
            }
            KeyCode::Enter if self.selected().is_some() => {
                self.details = None;
                self.reader = Some(Reader::default());
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            _ => {}
        }
    }

    /// Route keys between highlights and individual events. Window and filter changes reuse
    /// local snapshots. A reset requests fresh data from both sources.
    pub(super) fn activity_key(&mut self, key: KeyCode) {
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
                self.activity.highlights = Default::default();
                if key == Esc {
                    self.activity.filter = None;
                    self.activity.table.select(None);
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
                    Up | Char('k') => index.saturating_sub(1),
                    Down | Char('j') => (index + 1).min(last),
                    PageDown => (index + 10).min(last),
                    PageUp => index.saturating_sub(10),
                    Home => 0,
                    End | Char('G') => last,
                    _ => return,
                };
                table.select(Some(next));
            }
        }
    }
}
