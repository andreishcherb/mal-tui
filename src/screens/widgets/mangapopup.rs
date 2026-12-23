// The manga version of AnimePopup: the same popup, in the same places.
//
//   anime                        manga
//   ------------------------     ------------------------------------
//   Play ▶ (EP n)                Read ▶ (CH n)
//   Related series               Next volume ✓ (VOL n)
//   Play from start              Remove from list
//   Open                         Open
//   status / score / episodes    status / score / chapters
//
// MAL has nothing to play for a manga: "Read" opens the in-terminal reader (see
// mangareader.rs) and the other buttons do tracking actions.

use std::{
    cmp::min,
    sync::{Arc, Mutex, mpsc::Sender},
};

use crate::{
    app::Event,
    config::{Config, navigation::NavDirection},
    mal::{
        MalClient,
        models::manga::{Manga, MangaListStatus, theme_status},
    },
    utils::{
        imageManager::{HasDisplayableImage, ImageManager},
        stringManipulation::format_date,
        terminalCapabilities::TERMINAL_RATIO,
    },
};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Margin, Position, Rect},
    style::{Color, Style, Stylize},
    symbols::{self, border},
    text::Text,
    widgets::{
        Block, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
        Wrap,
    },
};
use tui_widgets::big_text::{BigText, PixelSize};

use super::{infobox::InfoBox, navigatable::Navigatable, popup::{Arrows, SelectionPopup}};

const BUTTON_HEIGHT: u16 = 3;
const RATIO: f32 = 422.0 / 598.0;
// how far past the chapters already read the dropdown reaches while the total is unknown
const CHAPTERS_AHEAD: u32 = 50;

pub const LOGIN_TO_EDIT: &str = "You need to log in to edit your manga list";

const STATUS_OPTIONS: [&str; 6] = [
    "Add to list",
    "Reading",
    "Plan to read",
    "Completed",
    "On hold",
    "Dropped",
];

#[derive(PartialEq, Clone, Debug)]
enum Focus {
    PlayButtons,
    StatusButtons,
    Synopsis,
}

/// What the popup asks the screen to do. The screen owns the data and talks to MAL.
#[derive(Debug, Clone, PartialEq)]
pub enum PopupEvent {
    /// open the reader
    Read,
    /// store this entry for the manga
    Update(MangaListStatus),
    /// take the manga off the list
    Remove,
    Error(String),
}

fn status_of(manga: &Manga) -> MangaListStatus {
    manga.my_list_status.clone().unwrap_or_default()
}

/// The four buttons in the column on the right.
pub fn button_labels(manga: &Manga) -> [String; 4] {
    let s = status_of(manga);
    // novels are tracked by volume, comics by chapter
    let chapters = if crate::novel::is_novel(&manga.media_type) {
        if manga.num_volumes > 0 && s.num_volumes_read >= manga.num_volumes {
            "Read again ▶ (VOL 1)".to_string()
        } else {
            format!("Read ▶ (VOL {})", s.num_volumes_read + 1)
        }
    } else if manga.num_chapters > 0 && s.num_chapters_read >= manga.num_chapters {
        "Read again ▶ (CH 1)".to_string()
    } else {
        format!("Read ▶ (CH {})", s.num_chapters_read + 1)
    };
    let volumes = if manga.num_volumes > 0 && s.num_volumes_read >= manga.num_volumes {
        "All volumes read".to_string()
    } else {
        format!("Next volume ✓ (VOL {})", s.num_volumes_read + 1)
    };
    [chapters, volumes, "Remove from list".to_string(), "Open".to_string()]
}

/// The options of the chapters dropdown: 0 up to the total, or a bit past what is
/// already read while the total is unknown (a manga that is still running).
pub fn chapter_options(manga: &Manga) -> Vec<String> {
    let read = status_of(manga).num_chapters_read;
    let last = if manga.num_chapters > 0 {
        manga.num_chapters
    } else {
        read + CHAPTERS_AHEAD
    };
    (0..=last.max(1)).map(|i| i.to_string()).collect()
}

/// What pressing one of the first three buttons (not "Open") does. Reading needs no
/// account; the buttons that change the list do.
pub fn button_event(manga: &Manga, button: usize, logged_in: bool) -> Option<PopupEvent> {
    if button == 0 {
        return Some(PopupEvent::Read);
    }
    if !matches!(button, 1..=2) {
        return None;
    }
    if !logged_in {
        return Some(PopupEvent::Error(LOGIN_TO_EDIT.to_string()));
    }
    let mut status = status_of(manga);
    match button {
        1 => status
            .add_volumes(1, manga.num_volumes)
            .then_some(PopupEvent::Update(status)),
        _ => manga.my_list_status.is_some().then_some(PopupEvent::Remove),
    }
}

/// What picking `selection` in dropdown `index` (status, score, chapters) does.
pub fn selection_event(
    manga: &Manga,
    index: usize,
    selection: &str,
    logged_in: bool,
) -> Option<PopupEvent> {
    if !logged_in {
        return Some(PopupEvent::Error(LOGIN_TO_EDIT.to_string()));
    }
    let current = manga.my_list_status.clone();
    match index {
        0 => {
            if selection == STATUS_OPTIONS[0] {
                // "Add to list" on a manga that is on the list takes it off
                return current.is_some().then_some(PopupEvent::Remove);
            }
            let mut status = current.unwrap_or_default();
            status.status = selection.to_lowercase().replace(' ', "_");
            if status.status == "completed" && manga.num_chapters > 0 {
                status.num_chapters_read = manga.num_chapters;
            }
            Some(PopupEvent::Update(status))
        }
        1 => {
            let Some(mut status) = current else {
                return Some(PopupEvent::Error("Add the manga to your list first".to_string()));
            };
            status.score = selection.parse().unwrap_or(0); // "Not rated" -> 0
            Some(PopupEvent::Update(status))
        }
        2 => {
            let chapters: u32 = selection.parse().unwrap_or(0);
            if current.is_none() && chapters == 0 {
                return None;
            }
            let mut status = current.unwrap_or_default();
            status.num_chapters_read = chapters;
            if status.status.is_empty() {
                status.status = "reading".to_string();
            }
            Some(PopupEvent::Update(status))
        }
        _ => None,
    }
}

fn first_author(manga: &Manga) -> String {
    manga
        .authors
        .first()
        .map(|a| {
            [a.node.first_name.as_str(), a.node.last_name.as_str()]
                .iter()
                .filter(|s| !s.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "?".to_string())
}

fn first_of(list: Vec<&str>) -> String {
    list.first().map(|s| s.to_string()).unwrap_or_else(|| "?".to_string())
}

fn or_question_mark(text: &str) -> String {
    if text.is_empty() { "?".to_string() } else { text.to_string() }
}

#[derive(Clone)]
pub struct MangaPopup {
    manga: Manga,
    toggled: bool,
    buttons: Vec<String>,
    button_nav: Navigatable,
    status_buttons: Vec<SelectionPopup>,
    status_nav: Navigatable,
    image_manager: Arc<Mutex<ImageManager>>,
    focus: Focus,
    synopsis_scroll: u16,

    //cache
    popup_area: Option<Rect>,
    synopsis_area: Option<Rect>,
}

impl MangaPopup {
    pub fn new(app_sx: Sender<Event>) -> Self {
        let image_manager = Arc::new(Mutex::new(ImageManager::new()));
        ImageManager::init_with_threads(&image_manager, app_sx);
        Self {
            manga: Manga::default(),
            toggled: false,
            buttons: Vec::new(),
            button_nav: Navigatable::new((4, 1)),
            status_buttons: Vec::new(),
            status_nav: Navigatable::new((1, 3)),
            image_manager,
            focus: Focus::PlayButtons,
            synopsis_scroll: 0,
            popup_area: None,
            synopsis_area: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.toggled
    }

    pub fn manga(&self) -> &Manga {
        &self.manga
    }

    pub fn open(&mut self, manga: Manga) {
        self.manga = manga;
        self.toggled = true;
        self.focus = Focus::PlayButtons;
        self.synopsis_scroll = 0;
        self.button_nav = Navigatable::new((4, 1));
        self.status_nav = Navigatable::new((1, 3));
        self.update_buttons();
    }

    pub fn close(&mut self) {
        self.toggled = false;
    }

    /// Shows a new list entry for the open manga (after an edit, or after one failed).
    pub fn set_status(&mut self, id: usize, status: Option<MangaListStatus>) {
        if self.manga.id == id {
            self.manga.my_list_status = status;
            self.update_buttons();
        }
    }

    fn update_buttons(&mut self) {
        self.buttons = button_labels(&self.manga).to_vec();
        let status = status_of(&self.manga);
        let on_list = self.manga.my_list_status.is_some();
        let total = self.manga.chapters_text();

        self.status_buttons = vec![
            SelectionPopup::new()
                .add_options(STATUS_OPTIONS)
                .with_color(Config::global().theme.status_color(theme_status(&status.status)))
                .with_arrows(Arrows::Static)
                .with_selected_option(if on_list {
                    status.status.replace('_', " ")
                } else {
                    STATUS_OPTIONS[0].to_string()
                })
                .clone(),
            SelectionPopup::new()
                .add_option("Not rated")
                .add_options(["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"])
                .with_arrows(Arrows::Static)
                .with_selected_option(if status.score == 0 {
                    "Not rated".to_string()
                } else {
                    status.score.to_string()
                })
                .clone(),
            SelectionPopup::new()
                .add_options(chapter_options(&self.manga))
                .with_arrows(Arrows::Static)
                .with_selected_option(status.num_chapters_read.to_string())
                .with_displaying_format(format!("{{}} / {}", total))
                .clone(),
        ];
    }

    fn open_mal_page(&self) -> Option<PopupEvent> {
        match open::that(format!("https://myanimelist.net/manga/{}", self.manga.id)) {
            Ok(_) => None,
            Err(e) => Some(PopupEvent::Error(format!("Failed to open manga page: {}", e))),
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        if !self.toggled {
            return;
        }
        let manga = self.manga.clone();
        let area = frame.area();

        let [height, width] = [area.height * 8 / 10, area.width * 7 / 10];
        let popup_area = Rect::new(
            area.x + (area.width.saturating_sub(width)) / 2,
            area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        );

        self.popup_area = Some(popup_area);

        // clear the space for the popup
        frame.render_widget(Clear, popup_area);

        // craete the border arond the whole popup
        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .style(Style::default().fg(Config::global().theme.secondary));
        frame.render_widget(block, popup_area);

        // split the popup up so we can get the area for the bottons ont he right side
        let [left, right] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Fill(1), Constraint::Percentage(30)])
            .areas(popup_area);
        //buttons area
        let [_, bottom_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Fill(1),
                Constraint::Length(self.buttons.len() as u16 * BUTTON_HEIGHT + 1),
            ])
            .areas(right);

        // now create borders that makes the top and left connect to the rest
        let (right_set, right_border) = (
            symbols::border::Set {
                bottom_left: symbols::line::ROUNDED_BOTTOM_RIGHT,
                top_right: symbols::line::ROUNDED_BOTTOM_RIGHT,
                ..symbols::border::ROUNDED
            },
            Borders::ALL,
        );
        let right_block = Block::default()
            .borders(right_border)
            .border_set(right_set)
            .style(Style::default().fg(Config::global().theme.secondary));
        let buttons_area = Rect::new(
            bottom_area.x + 1,
            bottom_area.y + 1,
            bottom_area.width.saturating_sub(1),
            bottom_area.height.saturating_sub(1),
        );
        frame.render_widget(right_block, bottom_area);

        // add the buttons
        self.button_nav
            .construct(&self.buttons, buttons_area, |button, area, highlighted| {
                let button_text = Text::styled(
                    button.to_string(),
                    Style::default().fg(if highlighted && self.focus == Focus::PlayButtons {
                        Config::global().theme.highlight
                    } else {
                        Config::global().theme.text
                    }),
                );
                let button_paragraph = Paragraph::new(button_text)
                    .block(Block::default().borders(Borders::ALL).border_set(border::ROUNDED))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(if highlighted && self.focus == Focus::PlayButtons {
                        Config::global().theme.highlight
                    } else {
                        Config::global().theme.primary
                    }));
                frame.render_widget(button_paragraph, area);
            });

        // the rest of the popup
        // the image
        let image_height = bottom_area.y.saturating_sub(popup_area.y).saturating_sub(3);
        let image_width = (image_height as f32 * RATIO * TERMINAL_RATIO) as u16;
        let image_area = Rect {
            x: popup_area.x + 4,
            y: popup_area.y + 2,
            width: image_width,
            height: image_height,
        };

        // (a manga without a cover has nothing to fetch; asking would raise an error popup)
        if manga.get_displayable_image().is_some() {
            ImageManager::render_image(&self.image_manager, &manga, frame, image_area, true);
        }

        //title and info area
        let [title_area, info_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Fill(1)])
            .areas(popup_area.inner(Margin::new(1, 1)));
        let title_area_x = image_area.x + image_area.width + 3;
        let title_area = Rect {
            x: title_area_x,
            y: title_area.y,
            width: popup_area.x + popup_area.width.saturating_sub(title_area_x).saturating_sub(2),
            height: title_area.height,
        };
        let info_area = Rect {
            x: title_area.x,
            y: info_area.y,
            width: title_area.width.saturating_sub(1),
            height: info_area.height.saturating_sub(buttons_area.height),
        };

        let title = manga.display_title();

        let title_text = Paragraph::new(title)
            .alignment(Alignment::Center)
            .style(Style::default().fg(Config::global().theme.secondary).bold());

        frame.render_widget(title_text, title_area.inner(Margin::new(0, 1)));

        //synopsis
        let synopsis_area = Rect {
            x: left.x + 1,
            y: bottom_area.y,
            width: left.width.saturating_sub(1),
            height: bottom_area.height.saturating_sub(1),
        };

        self.synopsis_area = Some(synopsis_area);

        // Calculate the content height for scrollbar
        let content_height = manga.synopsis.lines().count() as u16;
        let visible_height = synopsis_area.height.saturating_sub(2); // Account for borders

        // Create the paragraph widget
        let synopsis_text = Paragraph::new(manga.synopsis.clone())
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .title("Synopsis")
                    .style(Style::default().fg(if self.focus == Focus::Synopsis {
                        Config::global().theme.highlight
                    } else {
                        Config::global().theme.primary
                    })),
            )
            .alignment(Alignment::Left)
            .wrap(Wrap { trim: true })
            .style(Style::default().fg(Config::global().theme.text))
            .scroll((self.synopsis_scroll, 0));

        // Render the paragraph
        frame.render_widget(synopsis_text, synopsis_area);

        // Create and render scrollbar if content is longer than visible area
        if content_height > visible_height {
            let scrollbar = Scrollbar::default()
                .orientation(ScrollbarOrientation::VerticalRight)
                .begin_symbol(Some("↑"))
                .end_symbol(Some("↓"))
                .track_symbol(Some("│"))
                .thumb_symbol("█")
                .style(Style::default().fg(if self.focus == Focus::Synopsis {
                    Config::global().theme.highlight
                } else {
                    Config::global().theme.primary
                }));

            let mut scrollbar_state =
                ScrollbarState::new(content_height as usize).position(self.synopsis_scroll as usize);

            frame.render_stateful_widget(
                scrollbar,
                synopsis_area.inner(Margin { vertical: 1, horizontal: 0 }), // Position scrollbar inside borders
                &mut scrollbar_state,
            );
        }

        // right side next to image and above buttons
        let [_score, info_area, _buttons] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(0), Constraint::Fill(1), Constraint::Length(3)])
            .areas(info_area);

        // score text
        let big_text = BigText::builder()
            .style(Style::default().fg(Color::White))
            .pixel_size(PixelSize::Sextant)
            .lines(vec![manga.mean.to_string().into()])
            .build();
        let [_, big_area_vertical] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Fill(1), Constraint::Length(5)])
            .areas(info_area);
        let [_, big_text_area] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Fill(1), Constraint::Length(20)])
            .areas(big_area_vertical);

        // info area
        let [_, info_area_one, _, info_area_two] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(8),
                Constraint::Length(2),
                Constraint::Length(8),
            ])
            .areas(info_area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .title("Manga Info")
            .style(Style::default().fg(Config::global().theme.primary));

        frame.render_widget(block, info_area);
        frame.render_widget(big_text, big_text_area);

        let status = status_of(&manga);
        let start_year = manga.start_date.get(..4).unwrap_or("").to_string();

        InfoBox::new()
            .add_ranked_item("Ranked", manga.rank.to_string())
            .add_ranked_item("Popularity", manga.popularity.to_string())
            .add_text_item("Members", manga.num_list_users.to_string())
            .add_row()
            .add_text_item("Start", or_question_mark(&start_year))
            .add_text_item("type", manga.media_type.to_string())
            .add_text_item("author", first_author(&manga))
            .add_row()
            .add_text_item(
                "Chapters",
                format!("{}/{}", status.num_chapters_read, manga.chapters_text()),
            )
            .add_text_item(
                "Volumes",
                format!("{}/{}", status.num_volumes_read, manga.volumes_text()),
            )
            .add_text_item(
                "Serial",
                first_of(manga.serialization.iter().map(|s| s.node.name.as_str()).collect()),
            )
            .add_row()
            .add_text_item("Status", manga.status.to_string())
            .add_text_item("Genre", first_of(manga.genres.iter().map(|g| g.name.as_str()).collect()))
            .add_text_item("Id", manga.id.to_string())
            .render(frame, info_area_one, Margin::new(8, 0), Config::global().theme.primary);

        let updated = if status.updated_at.is_empty() {
            "?".to_string()
        } else {
            format_date(&status.updated_at)
        };
        InfoBox::new()
            .add_text_item("Updated", updated)
            .add_row()
            .add_text_item(
                "Started",
                if manga.start_date.is_empty() { "?".to_string() } else { format_date(&manga.start_date) },
            )
            .add_row()
            .add_text_item(
                "Ended",
                if manga.end_date.is_empty() { "?".to_string() } else { format_date(&manga.end_date) },
            )
            .render(frame, info_area_two, Margin::new(8, 0), Config::global().theme.primary);

        // buttons within info area
        let status_buttons_area = Rect {
            x: _buttons.x + (_buttons.width / 10),
            y: _buttons.y,
            width: _buttons.width * 8 / 10,
            height: 3,
        };

        self.status_nav.construct_mut(
            &mut self.status_buttons,
            status_buttons_area,
            |dropdown, area, highlighted| {
                dropdown.render(frame, area, highlighted && self.focus == Focus::StatusButtons);
            },
        );
    }

    fn selection_made(&mut self, selection: String, index: usize) -> Option<PopupEvent> {
        selection_event(&self.manga, index, &selection, MalClient::user_is_logged_in())
    }

    pub fn handle_keyboard(&mut self, key_event: KeyEvent) -> Option<PopupEvent> {
        let nav = &Config::global().navigation;

        match self.focus {
            Focus::PlayButtons => {
                match nav.get_direction(&key_event.code) {
                    NavDirection::Down => {
                        self.button_nav.move_down();
                    }
                    NavDirection::Up => {
                        if self.button_nav.get_selected_index() == 0 {
                            self.focus = Focus::StatusButtons;
                        }
                        self.button_nav.move_up();
                    }
                    NavDirection::Left => {
                        self.focus = Focus::Synopsis;
                    }
                    _ => {}
                }

                if nav.is_select(&key_event.code) {
                    let button = self.button_nav.get_selected_index();
                    return match button {
                        // open the manga page in the browser
                        3 => self.open_mal_page(),
                        _ => button_event(&self.manga, button, MalClient::user_is_logged_in()),
                    };
                }
            }
            Focus::StatusButtons => {
                if let Some((dropdown, index)) = self
                    .status_nav
                    .get_selected_item_mut_and_index(&mut self.status_buttons)
                {
                    match (dropdown.is_open(), nav.get_direction(&key_event.code)) {
                        (false, NavDirection::Right) => {
                            self.status_nav.move_right();
                            return None;
                        }
                        (false, NavDirection::Left) => {
                            if self.status_nav.get_selected_index() == 0 {
                                self.focus = Focus::Synopsis;
                            }
                            self.status_nav.move_left();
                            return None;
                        }
                        (false, NavDirection::Down) => {
                            self.focus = Focus::PlayButtons;
                            if let Some(button) =
                                self.status_nav.get_selected_item_mut(&mut self.status_buttons)
                            {
                                button.close();
                            }
                        }
                        (true, _) => {
                            if let Some(selection) = dropdown.handle_input(key_event) {
                                dropdown.set_color(Color::White);
                                return self.selection_made(selection, index);
                            }
                            return None;
                        }
                        _ => {
                            if let Some(selection) = dropdown.handle_input(key_event) {
                                dropdown.set_color(Color::White);
                                return self.selection_made(selection, index);
                            }
                            if nav.is_close(&key_event.code) {
                                self.close();
                                return None;
                            }
                        }
                    }
                }
            }

            Focus::Synopsis => match nav.get_direction(&key_event.code) {
                NavDirection::Down => {
                    self.synopsis_scroll =
                        min(self.synopsis_scroll + 1, self.manga.synopsis.len() as u16);
                }
                NavDirection::Up => {
                    self.synopsis_scroll = self.synopsis_scroll.saturating_sub(1);
                }
                NavDirection::Right => {
                    self.focus = Focus::PlayButtons;
                }
                NavDirection::Left => {
                    self.focus = Focus::StatusButtons;
                }
                _ => {}
            },
        }

        if nav.is_close(&key_event.code) {
            self.close();
        }

        None
    }

    pub fn handle_mouse(&mut self, mouse_event: MouseEvent) -> Option<PopupEvent> {
        let p_area = self.popup_area?;
        let pos = Position::new(mouse_event.column, mouse_event.row);
        let is_click = matches!(mouse_event.kind, MouseEventKind::Down(_));

        // the status buttons
        let dropdown = match self.status_nav.get_selected_item_mut(&mut self.status_buttons) {
            Some(d) if d.is_open() => Some(d),
            _ => self
                .status_nav
                .get_hovered_item_mut(&mut self.status_buttons, mouse_event),
        };

        if let Some(dropdown) = dropdown {
            self.focus = Focus::StatusButtons;
            if let Some(selection) = dropdown.handle_mouse(mouse_event) {
                dropdown.set_color(Color::White);
                let index = self.status_nav.get_selected_index();
                return self.selection_made(selection, index);
            };
            return None;
        }

        // the synopsis area
        if let Some(s_area) = self.synopsis_area
            && s_area.contains(pos)
        {
            self.focus = Focus::Synopsis;
            match mouse_event.kind {
                MouseEventKind::ScrollUp => {
                    self.synopsis_scroll = self.synopsis_scroll.saturating_sub(1);
                }
                MouseEventKind::ScrollDown => {
                    self.synopsis_scroll += 1;
                }
                _ => {}
            }
            return None;
        }

        // close the whole popup
        if is_click && !p_area.contains(pos) {
            self.close();
            return None;
        }

        // the buttons
        if self.button_nav.get_hovered_index(mouse_event).is_some() {
            self.focus = Focus::PlayButtons;
            if is_click {
                return self.handle_keyboard(KeyEvent::new(
                    KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                ));
            }
            return None;
        };

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mal::models::manga::{Manga, MangaListStatus};

    fn manga(chapters: u32, volumes: u32, status: Option<(&str, u32, u32)>) -> Manga {
        Manga {
            id: 7,
            num_chapters: chapters,
            num_volumes: volumes,
            my_list_status: status.map(|(s, c, v)| MangaListStatus {
                status: s.to_string(),
                num_chapters_read: c,
                num_volumes_read: v,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn updated(event: Option<PopupEvent>) -> MangaListStatus {
        match event {
            Some(PopupEvent::Update(s)) => s,
            other => panic!("expected an update, got {other:?}"),
        }
    }

    #[test]
    fn button_labels_name_the_chapter_to_read_and_the_next_volume() {
        let l = button_labels(&manga(139, 34, Some(("reading", 12, 3))));
        assert_eq!(l[0], "Read ▶ (CH 13)");
        assert_eq!(l[1], "Next volume ✓ (VOL 4)");
        assert_eq!((l[2].as_str(), l[3].as_str()), ("Remove from list", "Open"));
        // not on the list yet: the first chapter
        assert_eq!(button_labels(&manga(139, 34, None))[0], "Read ▶ (CH 1)");
        // everything read: start over
        let l = button_labels(&manga(10, 2, Some(("completed", 10, 2))));
        assert_eq!((l[0].as_str(), l[1].as_str()), ("Read again ▶ (CH 1)", "All volumes read"));
        // unknown totals never run out
        let l = button_labels(&manga(0, 0, Some(("reading", 400, 40))));
        assert_eq!((l[0].as_str(), l[1].as_str()), ("Read ▶ (CH 401)", "Next volume ✓ (VOL 41)"));
    }

    #[test]
    fn a_novels_read_button_counts_volumes() {
        let novel = |volumes: u32, read: u32| {
            let mut m = manga(0, volumes, Some(("reading", 0, read)));
            m.media_type = "light_novel".to_string();
            m
        };
        assert_eq!(button_labels(&novel(5, 1))[0], "Read ▶ (VOL 2)");
        assert_eq!(button_labels(&novel(5, 5))[0], "Read again ▶ (VOL 1)");
        assert_eq!(button_labels(&novel(0, 7))[0], "Read ▶ (VOL 8)", "unknown total never runs out");
        let mut plain = manga(0, 3, None);
        plain.media_type = "novel".to_string();
        assert_eq!(button_labels(&plain)[0], "Read ▶ (VOL 1)");
        // a manga is still counted by chapter
        assert_eq!(button_labels(&manga(10, 3, Some(("reading", 4, 1))))[0], "Read ▶ (CH 5)");
    }

    #[test]
    fn the_chapter_dropdown_covers_the_total_or_reaches_past_what_is_read() {
        let o = chapter_options(&manga(5, 0, None));
        assert_eq!((o.first().map(String::as_str), o.last().map(String::as_str), o.len()), (Some("0"), Some("5"), 6));
        let o = chapter_options(&manga(0, 0, Some(("reading", 100, 0))));
        assert_eq!(o.last().map(String::as_str), Some("150"));
        // never an empty dropdown
        assert_eq!(chapter_options(&manga(0, 0, None)).len(), 51);
    }

    #[test]
    fn the_read_button_opens_the_reader_with_or_without_an_account() {
        for logged_in in [true, false] {
            assert_eq!(button_event(&manga(20, 0, None), 0, logged_in), Some(PopupEvent::Read));
            assert_eq!(button_event(&manga(20, 0, Some(("completed", 20, 0))), 0, logged_in), Some(PopupEvent::Read));
        }
    }

    #[test]
    fn the_next_volume_button_adds_one() {
        let s = updated(button_event(&manga(0, 5, Some(("reading", 3, 1))), 1, true));
        assert_eq!(s.num_volumes_read, 2);
        assert_eq!(button_event(&manga(0, 5, Some(("reading", 3, 5))), 1, true), None);
    }

    #[test]
    fn remove_only_works_on_a_manga_that_is_on_the_list() {
        assert_eq!(button_event(&manga(5, 0, Some(("reading", 1, 0))), 2, true), Some(PopupEvent::Remove));
        assert_eq!(button_event(&manga(5, 0, None), 2, true), None);
    }

    #[test]
    fn editing_while_logged_out_explains_why_nothing_happens() {
        let err = Some(PopupEvent::Error(LOGIN_TO_EDIT.to_string()));
        for button in 1..=2 {
            assert_eq!(button_event(&manga(5, 0, None), button, false), err);
        }
        for index in 0..=2 {
            assert_eq!(selection_event(&manga(5, 0, None), index, "1", false), err);
        }
        // Open and Read need no account
        assert_eq!(button_event(&manga(5, 0, None), 3, false), None);
        assert_eq!(button_event(&manga(5, 0, None), 0, false), Some(PopupEvent::Read));
    }

    #[test]
    fn picking_a_status_stores_it_the_way_mal_spells_it() {
        let s = updated(selection_event(&manga(10, 0, None), 0, "Plan to read", true));
        assert_eq!(s.status, "plan_to_read");
        let s = updated(selection_event(&manga(10, 0, Some(("reading", 3, 0))), 0, "On hold", true));
        assert_eq!((s.status.as_str(), s.num_chapters_read), ("on_hold", 3));
        // completing reads every chapter when the total is known, and keeps the count when not
        let s = updated(selection_event(&manga(10, 0, Some(("reading", 3, 0))), 0, "Completed", true));
        assert_eq!(s.num_chapters_read, 10);
        let s = updated(selection_event(&manga(0, 0, Some(("reading", 3, 0))), 0, "Completed", true));
        assert_eq!(s.num_chapters_read, 3);
    }

    #[test]
    fn add_to_list_removes_a_listed_manga_and_does_nothing_otherwise() {
        assert_eq!(selection_event(&manga(10, 0, Some(("reading", 3, 0))), 0, "Add to list", true), Some(PopupEvent::Remove));
        assert_eq!(selection_event(&manga(10, 0, None), 0, "Add to list", true), None);
    }

    #[test]
    fn scoring_needs_a_list_entry_and_not_rated_clears_the_score() {
        assert_eq!(
            selection_event(&manga(10, 0, None), 1, "8", true),
            Some(PopupEvent::Error("Add the manga to your list first".to_string()))
        );
        let s = updated(selection_event(&manga(10, 0, Some(("reading", 1, 0))), 1, "8", true));
        assert_eq!(s.score, 8);
        let mut m = manga(10, 0, Some(("reading", 1, 0)));
        m.my_list_status.as_mut().unwrap().score = 8;
        assert_eq!(updated(selection_event(&m, 1, "Not rated", true)).score, 0);
    }

    #[test]
    fn picking_a_chapter_sets_the_count_and_adds_the_manga_if_needed() {
        let s = updated(selection_event(&manga(10, 0, Some(("reading", 3, 0))), 2, "7", true));
        assert_eq!(s.num_chapters_read, 7);
        let s = updated(selection_event(&manga(10, 0, None), 2, "4", true));
        assert_eq!((s.status.as_str(), s.num_chapters_read), ("reading", 4));
        // chapter 0 on a manga that isn't listed isn't worth an entry
        assert_eq!(selection_event(&manga(10, 0, None), 2, "0", true), None);
    }

    #[test]
    fn the_author_and_other_first_items_fall_back_to_a_question_mark() {
        assert_eq!(first_author(&Manga::default()), "?");
        assert_eq!(first_of(vec![]), "?");
        assert_eq!(first_of(vec!["Action", "Drama"]), "Action");
        assert_eq!(or_question_mark(""), "?");
    }
}
