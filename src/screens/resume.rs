//! Episodes that were left unfinished, newest first. Enter carries on watching.

use super::{ExtraInfo, Screen};
use crate::app::Action;
use crate::config::Config;
use crate::mal::models::WatchHistory;
use crate::mal::models::anime::{Anime, AnimeId};
use crate::player::{StartAt, next_episode, resume_point};

use crossterm::event::{KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, List, ListState, Paragraph};
use std::collections::HashSet;

#[derive(Clone)]
struct Entry {
    id: AnimeId,
    label: String,
}

#[derive(Clone)]
pub struct ResumeScreen {
    info: ExtraInfo,
    entries: Vec<Entry>,
    state: ListState,
    // where the rows were last drawn, inside the border
    rows: Rect,
}

/// The entry under the pointer, in a list scrolled down by `offset`.
fn entry_at(rows: Rect, offset: usize, count: usize, column: u16, row: u16) -> Option<usize> {
    if !rows.contains(Position::new(column, row)) {
        return None;
    }
    let index = offset + (row - rows.y) as usize;
    (index < count).then_some(index)
}

/// Anime ids in the order they were last watched.
fn recent_ids(history: &[WatchHistory]) -> Vec<usize> {
    let mut rows: Vec<&WatchHistory> = history.iter().collect();
    rows.sort_by_key(|h| std::cmp::Reverse(h.id));
    let mut seen = HashSet::new();
    rows.into_iter().map(|h| h.anime_id).filter(|id| seen.insert(*id)).collect()
}

fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

impl ResumeScreen {
    pub fn new(info: ExtraInfo) -> Self {
        let mut screen = Self { info, entries: Vec::new(), state: ListState::default(), rows: Rect::default() };
        screen.load();
        screen
    }

    fn load(&mut self) {
        // no table yet just means nothing has been watched
        let history = self.info.local_db.get::<WatchHistory>(None).unwrap_or_default();
        self.entries = recent_ids(&history)
            .into_iter()
            .filter_map(|id| self.entry(&history, id))
            .collect();
        let last = self.entries.len().checked_sub(1);
        self.state.select(last.map(|last| self.state.selected().unwrap_or(0).min(last)));
    }

    fn entry(&mut self, history: &[WatchHistory], id: usize) -> Option<Entry> {
        // what is already in memory is at least as fresh as the saved copy
        let anime = match self.info.anime_store.get(&id) {
            Some(anime) => (*anime).clone(),
            None => {
                let saved = self.info.local_db.get::<Anime>(Some(&format!("id = {id}"))).ok()?;
                let anime = saved.into_iter().next()?;
                self.info.anime_store.add(anime.clone());
                anime
            }
        };
        let episode = next_episode(anime.my_list_status.num_episodes_watched, anime.num_episodes);
        let StartAt::Seconds(at) = resume_point(history, id, episode) else {
            return None;
        };
        Some(Entry {
            id: anime.id,
            label: format!("{}  ·  episode {}  ·  {}", anime.title, episode, clock(at)),
        })
    }
}

impl Screen for ResumeScreen {
    fn draw(&mut self, frame: &mut Frame) {
        // the top three rows belong to the navbar
        let [_, area] = Layout::vertical([Constraint::Length(3), Constraint::Fill(1)]).areas(frame.area());
        let theme = &Config::global().theme;
        let block = Block::new()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.primary))
            .title(" Continue watching ");

        self.rows = area.inner(Margin::new(1, 1));

        if self.entries.is_empty() {
            let empty = Paragraph::new("Nothing to resume. Unfinished episodes show up here.");
            frame.render_widget(empty.style(Style::default().fg(theme.text)).block(block), area);
            return;
        }

        let list = List::new(self.entries.iter().map(|e| e.label.as_str()))
            .block(block)
            .style(Style::default().fg(theme.text))
            .highlight_style(Style::default().fg(theme.highlight))
            .highlight_symbol("> ");
        frame.render_stateful_widget(list, area, &mut self.state);
    }

    fn handle_keyboard(&mut self, key_event: KeyEvent) -> Option<Action> {
        if key_event.kind == KeyEventKind::Release {
            return None;
        }
        let nav = &Config::global().navigation;
        if nav.is_select(&key_event.code) {
            let entry = self.entries.get(self.state.selected()?)?;
            return Some(Action::PlayAnime(entry.id));
        }
        use crate::config::navigation::NavDirection;
        match nav.get_direction(&key_event.code) {
            NavDirection::Up if key_event.modifiers.contains(crossterm::event::KeyModifiers::CONTROL) => {
                return Some(Action::NavbarSelect(true));
            }
            NavDirection::Up => self.state.select_previous(),
            NavDirection::Down => self.state.select_next(),
            _ => {}
        }
        None
    }

    fn handle_mouse(&mut self, mouse_event: MouseEvent) -> Option<Action> {
        // the top three rows are the navbar
        if mouse_event.row < 3 {
            return Some(Action::NavbarSelect(true));
        }
        let under = entry_at(
            self.rows,
            self.state.offset(),
            self.entries.len(),
            mouse_event.column,
            mouse_event.row,
        );
        match mouse_event.kind {
            MouseEventKind::ScrollUp => self.state.select_previous(),
            MouseEventKind::ScrollDown => self.state.select_next(),
            MouseEventKind::Moved if under.is_some() => self.state.select(under),
            MouseEventKind::Down(MouseButton::Left) => {
                let entry = &self.entries[under?];
                self.state.select(under);
                return Some(Action::PlayAnime(entry.id));
            }
            _ => {}
        }
        None
    }

    fn reload(&mut self) {
        self.load();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: usize, anime_id: usize) -> WatchHistory {
        WatchHistory {
            id,
            anime_id,
            timestamp: String::new(),
            episode: 1,
            current_time: "00:10:00".into(),
            total_time: "00:24:00".into(),
            percentage: 0,
            is_completed: false,
        }
    }

    #[test]
    fn the_most_recently_watched_come_first_and_only_once() {
        assert_eq!(recent_ids(&[row(1, 7), row(3, 7), row(2, 9)]), vec![7, 9]);
    }

    #[test]
    fn the_pointer_finds_the_row_it_is_on() {
        let rows = Rect::new(1, 4, 50, 10);
        assert_eq!(entry_at(rows, 0, 3, 5, 4), Some(0));
        assert_eq!(entry_at(rows, 2, 9, 5, 5), Some(3));
        assert_eq!(entry_at(rows, 0, 3, 5, 7), None);
        assert_eq!(entry_at(rows, 0, 3, 0, 4), None);
    }

    #[test]
    fn positions_read_as_minutes_and_seconds() {
        assert_eq!(clock(595), "9:55");
    }
}
