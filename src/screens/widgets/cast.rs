//! The characters of an anime and who voices them, drawn over the whole anime popup.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::Style,
    symbols::border,
    text::Line,
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::{
    anilist_live::{CastMember, Fetched, Person},
    config::{Config, navigation::NavDirection},
    utils::imageManager::HasDisplayableImage,
};

const ROW_HEIGHT: u16 = 6;
const IMAGE_WIDTH: u16 = 9;
// image ids are shared with anime covers, so characters and staff get their own ranges
const CHARACTER_IDS: usize = usize::MAX / 2;
const STAFF_IDS: usize = usize::MAX / 4 * 3;

#[derive(Debug, Default, Clone)]
pub struct CastView {
    first: usize,
    pub english: bool,
}

pub struct Portrait {
    id: usize,
    url: String,
}

impl HasDisplayableImage for Portrait {
    fn get_displayable_image(&self) -> Option<(usize, String)> {
        Some((self.id, self.url.clone()))
    }
}

impl CastView {
    pub fn scroll(&mut self, by: i32, total: usize) {
        self.first = self.first.saturating_add_signed(by as isize).min(total.saturating_sub(1));
    }

    /// Handles a key while the view is open. False when it should close.
    pub fn handle_key(&mut self, key: KeyEvent, total: usize) -> bool {
        let nav = &Config::global().navigation;
        if key.code == KeyCode::Char('c') || nav.is_close(&key.code) {
            return false;
        }
        match nav.get_direction(&key.code) {
            NavDirection::Down => self.scroll(1, total),
            NavDirection::Up => self.scroll(-1, total),
            _ if key.code == KeyCode::Char('v') => self.english = !self.english,
            _ => {}
        }
        true
    }

    /// Draws the text and returns where each portrait belongs.
    pub fn draw(&self, frame: &mut Frame, area: Rect, cast: &Fetched<Vec<CastMember>>) -> Vec<(Portrait, Rect)> {
        let theme = &Config::global().theme;
        let language = if self.english { "English" } else { "Japanese" };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .title(format!("Characters · {language} voices"))
            .title_bottom("↑/↓ scroll · v language · c back")
            .style(Style::default().fg(theme.highlight));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let text = Style::default().fg(theme.text);
        let members = match cast {
            Fetched::Ready(members) if !members.is_empty() => members,
            other => {
                let message = match other {
                    Fetched::Loading => "Asking AniList…",
                    Fetched::Failed => "Couldn't get the characters from AniList",
                    Fetched::Ready(_) => "AniList lists no characters for this one",
                };
                frame.render_widget(Paragraph::new(message).style(text), inner);
                return Vec::new();
            }
        };

        let mut portraits = Vec::new();
        let shown = (inner.height / ROW_HEIGHT).max(1) as usize;
        for (row, member) in members.iter().skip(self.first).take(shown).enumerate() {
            let y = inner.y + row as u16 * ROW_HEIGHT;
            let height = ROW_HEIGHT.min(inner.bottom().saturating_sub(y));
            let [left, name, voice, right] = Layout::horizontal([
                Constraint::Length(IMAGE_WIDTH),
                Constraint::Fill(1),
                Constraint::Fill(1),
                Constraint::Length(IMAGE_WIDTH),
            ])
            .spacing(1)
            .areas(Rect::new(inner.x, y, inner.width, height));
            // leave a blank line between rows
            let picture = |area: Rect| Rect { height: area.height.saturating_sub(1), ..area };

            let actor = if self.english { &member.english } else { &member.japanese };
            let lines = |person: &Person, under: &str| {
                vec![Line::from(person.name.clone()), Line::from(under.to_string()).style(Style::default().fg(theme.secondary))]
            };
            frame.render_widget(
                Paragraph::new(lines(&member.character, &member.role)).style(text).wrap(Wrap { trim: true }),
                name,
            );
            let voiced = match actor {
                Some(actor) => lines(actor, "voice"),
                None => vec![Line::from("-")],
            };
            frame.render_widget(
                Paragraph::new(voiced).style(text).alignment(Alignment::Right).wrap(Wrap { trim: true }),
                voice,
            );

            let mut add = |person: &Person, base: usize, area: Rect| {
                if let Some(url) = &person.image {
                    portraits.push((Portrait { id: base + person.id, url: url.clone() }, picture(area)));
                }
            };
            add(&member.character, CHARACTER_IDS, left);
            if let Some(actor) = actor {
                add(actor, STAFF_IDS, right);
            }
        }
        portraits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn person(id: usize, name: &str) -> Person {
        Person { id, name: name.into(), image: Some(format!("https://example.com/{id}.jpg")) }
    }

    #[test]
    fn draws_the_rows_that_fit_with_their_portraits() {
        Config::init();
        let member = |i: usize| CastMember {
            character: person(i, &format!("Character {i}")),
            role: "Main".into(),
            japanese: Some(person(i, &format!("Seiyuu {i}"))),
            english: None,
        };
        let cast = Fetched::Ready((1..=5).map(member).collect());
        let mut terminal = Terminal::new(TestBackend::new(70, 14)).unwrap();
        let mut view = CastView::default();
        view.scroll(1, 5);
        let mut portraits = Vec::new();
        terminal.draw(|f| portraits = view.draw(f, f.area(), &cast)).unwrap();
        let screen = terminal.backend().to_string();
        println!("{screen}");
        assert!(screen.contains("Character 2") && screen.contains("Seiyuu 3"));
        assert!(!screen.contains("Character 4"));
        // two rows, two portraits each, none sharing an id
        let mut ids: Vec<usize> = portraits.iter().map(|(p, _)| p.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), 4);
    }
}
