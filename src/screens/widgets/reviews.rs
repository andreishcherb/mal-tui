//! Reviews from MyAnimeList and AniList, covering the anime popup.

use super::review_html;
use super::review_media::{Piece, Pictures, split};
use crate::anilist_live::{self, Fetched, Review, Source};
use crate::app::Event;
use crate::config::Config;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::sync::mpsc::Sender;

/// rows a picture takes, fewer if the popup is shorter
const PICTURE_ROWS: usize = 14;

/// One row of the view: text, or the first of the rows set aside for a picture.
struct Row {
    line: Line<'static>,
    picture: Option<String>,
}

impl From<Line<'static>> for Row {
    fn from(line: Line<'static>) -> Self {
        Self { line, picture: None }
    }
}

#[derive(Clone, Default)]
pub struct ReviewsView {
    source: Source,
    top: usize,
    show_spoilers: bool,
    pictures: Pictures,
}

/// AniList marks spoilers inside the text as ~!like this!~
fn hide_spoilers(text: &str) -> String {
    let mut parts = text.split("~!");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        out.push_str("[spoiler hidden]");
        if let Some((_, after)) = part.split_once("!~") {
            out.push_str(after);
        }
    }
    out
}

impl ReviewsView {
    pub fn scroll(&mut self, by: isize) {
        self.top = self.top.saturating_add_signed(by);
    }

    /// False when the view should close.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return true;
        }
        let nav = &Config::global().navigation;
        if nav.is_close(&key.code) || key.code == KeyCode::Char('v') {
            return false;
        }
        use crate::config::navigation::NavDirection;
        match nav.get_direction(&key.code) {
            NavDirection::Up => self.scroll(-1),
            NavDirection::Down => self.scroll(1),
            NavDirection::Left => (self.source, self.top) = (Source::Mal, 0),
            NavDirection::Right => (self.source, self.top) = (Source::AniList, 0),
            _ if key.code == KeyCode::Char('s') => self.show_spoilers = !self.show_spoilers,
            _ => {}
        }
        true
    }

    fn rows(&self, reviews: &[Review], width: usize, picture_rows: usize) -> Vec<Row> {
        let theme = &Config::global().theme;
        let out_of = if self.source == Source::Mal { 10 } else { 100 };
        let mut rows: Vec<Row> = Vec::new();
        for review in reviews {
            let header = format!("{}  ·  {}/{}", review.author, review.score, out_of);
            rows.push(Line::styled(header, Style::default().fg(theme.highlight)).centered().into());
            let text = if self.show_spoilers {
                review.text.clone()
            } else if review.spoiler {
                "[spoiler review hidden, press s to show]".to_string()
            } else {
                hide_spoilers(&review.text)
            };
            for piece in split(&review_html::images(&text)) {
                match piece {
                    Piece::Text(text) => {
                        rows.extend(review_html::lines(text.trim(), width).into_iter().map(Row::from))
                    }
                    Piece::Picture(url) => {
                        let line = Line::from("[picture: scroll to see it]").centered();
                        rows.push(Row { line, picture: Some(url) });
                        rows.extend((1..picture_rows).map(|_| Line::default().into()));
                    }
                }
            }
            rows.push(Line::default().into());
        }
        rows
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, mal_id: usize, app: &Sender<Event>) {
        let theme = &Config::global().theme;
        let name = match self.source {
            Source::Mal => "[MAL]  AniList",
            Source::AniList => "MAL  [AniList]",
        };
        let block = Block::new()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.primary))
            .title(format!(" Reviews: {name} · ←/→ source · s: spoilers · v: back "));
        let inner = block.inner(area);

        let height = inner.height as usize;
        let picture_rows = PICTURE_ROWS.min(height).max(1);
        let message = |text| vec![Row::from(Line::from(text))];
        let rows = match anilist_live::reviews(mal_id, self.source) {
            Fetched::Loading => message("Loading..."),
            Fetched::Failed => message("Couldn't get reviews from this site"),
            Fetched::Ready(list) if list.is_empty() => message("No reviews here yet"),
            Fetched::Ready(list) => self.rows(&list, inner.width as usize, picture_rows),
        };
        // stop at the last screenful, but keep the place while loading
        if rows.len() > 1 {
            self.top = self.top.min(rows.len().saturating_sub(height));
        }
        let shown: Vec<&Row> = rows.iter().skip(self.top).take(height).collect();
        let lines: Vec<Line> = shown.iter().map(|r| r.line.clone()).collect();

        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(lines).style(Style::default().fg(theme.text)).block(block), area);

        // a terminal picture can't be cut in half, so it shows once all its rows are in view
        for (y, row) in shown.iter().enumerate() {
            if let Some(url) = &row.picture
                && y + picture_rows <= height
            {
                let place = Rect::new(inner.x, inner.y + y as u16, inner.width, picture_rows as u16);
                frame.render_widget(Clear, place);
                self.pictures.draw(frame, place, url, app);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_spoilers_are_hidden_even_if_left_open() {
        assert_eq!(hide_spoilers("a ~!b!~ c"), "a [spoiler hidden] c");
        assert_eq!(hide_spoilers("a ~!b"), "a [spoiler hidden]");
    }
}
