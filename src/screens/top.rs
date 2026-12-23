use super::ExtraInfo;
use super::widgets::animebox::AnimeBox;
use super::widgets::navigatable::Navigatable;
use super::widgets::popup::{Arrows, SelectionPopup};
use super::{BackgroundUpdate, Screen};
use crate::add_screen_caching;
use crate::app::{Action, Event};
use crate::config::Config;
use crate::config::navigation::NavDirection;
use crate::mal::models::anime::{Anime, AnimeId};
use crate::utils::functionStreaming::StreamableRunner;
use crate::utils::imageManager::ImageManager;
use crossterm::event::{KeyEvent, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Margin};
use ratatui::style::Style;
use ratatui::symbols::border;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

// the ranking types MAL's /anime/ranking accepts, in the order they are listed.
// "popularity" is shown to the user, but the API calls it "bypopularity".
const RANKING_FILTERS: [&str; 9] = [
    "all",
    "airing",
    "upcoming",
    "tv",
    "ova",
    "movie",
    "special",
    "popularity",
    "favorite",
];

// how much of a ranking is loaded: a small first batch so the screen fills
// quickly, then bigger ones. 20 + 4 * 100 = 420 shows.
const FIRST_BATCH: usize = 20;
const NEXT_BATCH: usize = 100;
const MAX_BATCHES: usize = 5;

#[derive(Debug, Clone)]
enum LocalEvent {
    // (ranking type for the API, generation this request belongs to)
    Switch(String, u64),
}

#[derive(PartialEq, Debug, Clone)]
enum Focus {
    NavBar,
    Filter,
    AnimeList,
}

#[derive(Clone)]
pub struct TopScreen {
    animes: Vec<AnimeId>,
    image_manager: Arc<Mutex<ImageManager>>,
    app_info: ExtraInfo,

    navigatable: Navigatable,
    focus: Focus,
    filter_popup: SelectionPopup,

    fetching: bool,
    bg_sender: Option<Sender<LocalEvent>>,
    bg_loaded: bool,

    // bumped on every filter switch. A fetch that belongs to an older value
    // stops early, and its late batches are ignored, so switching filters
    // quickly can't mix two rankings together.
    generation: Arc<AtomicU64>,
}

impl TopScreen {
    pub fn new(info: ExtraInfo) -> Self {
        let mut popup = SelectionPopup::new().with_arrows(Arrows::Static);
        for filter in RANKING_FILTERS {
            popup = popup.add_option(filter);
        }

        Self {
            animes: Vec::new(),
            image_manager: Arc::new(Mutex::new(ImageManager::new())),
            app_info: info,
            navigatable: Navigatable::new((3, 2)),
            focus: Focus::NavBar,
            filter_popup: popup,
            fetching: false,
            bg_sender: None,
            bg_loaded: false,
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    fn api_filter(filter: &str) -> String {
        if filter == "popularity" {
            "bypopularity".to_string()
        } else {
            filter.to_string()
        }
    }

    // start loading a different ranking
    fn switch_filter(&mut self, filter: String) {
        let Some(sender) = &self.bg_sender else {
            return;
        };
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.animes.clear();
        self.navigatable.back_to_start();
        self.fetching = true;
        sender
            .send(LocalEvent::Switch(Self::api_filter(&filter), generation))
            .ok();
    }

    fn selected_label(&self) -> String {
        self.filter_popup
            .get_selected_option()
            .unwrap_or_else(|| RANKING_FILTERS[0].to_string())
    }

    // fetch one ranking and stream it to the screen in batches
    fn fetch_ranking(
        app_sx: &Sender<Event>,
        mal_client: &Arc<crate::mal::MalClient>,
        id: &str,
        filter: &str,
        generation: u64,
        current: &Arc<AtomicU64>,
    ) {
        let batches = StreamableRunner::new()
            .with_batch_size(FIRST_BATCH)
            .change_batch_size_at(1, NEXT_BATCH)
            .stop_at(MAX_BATCHES)
            // a short batch means the ranking is over: no need to ask for more
            .stop_early();

        for animes in batches.run(|offset, limit| {
            // don't start another request for a ranking nobody is looking at
            if current.load(Ordering::SeqCst) != generation {
                return None;
            }
            mal_client.get_top_anime(filter.to_string(), offset, limit)
        }) {
            if current.load(Ordering::SeqCst) != generation {
                return;
            }
            let anime_ids = animes.iter().map(|a: &Anime| a.id).collect::<Vec<_>>();
            let update = BackgroundUpdate::new(id.to_string())
                .set("animes", animes)
                .set("anime_ids", anime_ids)
                .set("generation", generation);
            app_sx.send(Event::BackgroundNotice(update)).ok();
        }

        // an empty or failed ranking still has to stop the "Loading..." text
        if current.load(Ordering::SeqCst) == generation {
            let update = BackgroundUpdate::new(id.to_string())
                .set("done", true)
                .set("generation", generation);
            app_sx.send(Event::BackgroundNotice(update)).ok();
        }
    }
}

impl Screen for TopScreen {
    add_screen_caching!();

    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        frame.render_widget(Clear, area);

        let [_top, bottom] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Percentage(100)])
            .areas(area);

        let [_, middle, _] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(20),
                Constraint::Percentage(60),
                Constraint::Percentage(20),
            ])
            .areas(bottom);

        let [header_area, _, anime_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(1),
                Constraint::Fill(1),
            ])
            .areas(middle);

        let [title_area, filter_area] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(70), Constraint::Percentage(30)])
            .areas(header_area);

        // "Top anime: all   #12 of 420" (or "Loading..." while the first batch is on its way)
        let title = if self.animes.is_empty() && self.fetching {
            format!("Top anime: {}   Loading...", self.selected_label())
        } else if self.animes.is_empty() {
            format!("Top anime: {}   nothing to show", self.selected_label())
        } else {
            format!(
                "Top anime: {}   #{} of {}{}",
                self.selected_label(),
                self.navigatable.get_selected_index() + 1,
                self.animes.len(),
                if self.fetching { "+" } else { "" },
            )
        };
        let title_color = if self.focus == Focus::AnimeList {
            Config::global().theme.highlight
        } else {
            Config::global().theme.primary
        };
        frame.render_widget(
            Paragraph::new(title)
                .alignment(Alignment::Center)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_set(border::ROUNDED),
                )
                .style(Style::default().fg(title_color)),
            title_area,
        );

        if self.animes.is_empty() && self.fetching {
            let [_, line, _] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Fill(1),
                    Constraint::Length(1),
                    Constraint::Fill(1),
                ])
                .areas(anime_area);
            frame.render_widget(
                Paragraph::new("Loading...")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Config::global().theme.primary)),
                line.inner(Margin::new(1, 0)),
            );
        } else {
            self.navigatable
                .construct(&self.animes, anime_area, |anime_id, area, highlight| {
                    if let Some(anime) = self.app_info.anime_store.get(anime_id) {
                        AnimeBox::render(
                            &anime,
                            &self.image_manager,
                            frame,
                            area,
                            highlight && self.focus == Focus::AnimeList,
                        );
                    }
                });
        }

        self.filter_popup
            .render(frame, filter_area, self.focus == Focus::Filter);
    }

    fn handle_keyboard(&mut self, key_event: KeyEvent) -> Option<Action> {
        let modifier = key_event
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL);
        let nav = &Config::global().navigation;

        match self.focus {
            // the navbar was just deselected: land on the filter selector
            Focus::NavBar => {
                self.focus = Focus::Filter;
            }

            Focus::Filter => {
                if modifier {
                    match nav.get_direction(&key_event.code) {
                        NavDirection::Up => {
                            self.filter_popup.close();
                            self.focus = Focus::NavBar;
                            return Some(Action::NavbarSelect(true));
                        }
                        NavDirection::Down => {
                            self.filter_popup.close();
                            self.focus = Focus::AnimeList;
                        }
                        _ => {}
                    }
                    return None;
                }

                if let Some(filter) = self.filter_popup.handle_input(key_event) {
                    self.switch_filter(filter);
                }
            }

            Focus::AnimeList => {
                if modifier {
                    if nav.get_direction(&key_event.code) == NavDirection::Up {
                        self.focus = Focus::Filter;
                    }
                    return None;
                }

                match nav.get_direction(&key_event.code) {
                    NavDirection::Down => self.navigatable.move_down(),
                    NavDirection::Up => self.navigatable.move_up(),
                    NavDirection::Right => self.navigatable.move_right(),
                    NavDirection::Left => self.navigatable.move_left(),
                    _ => {}
                }

                if nav.is_select(&key_event.code)
                    && let Some(anime_id) = self.navigatable.get_selected_item(&self.animes)
                    && let Some(anime) = self.app_info.anime_store.get(anime_id)
                {
                    return Some(Action::ShowOverlay(anime.id));
                }
            }
        }

        None
    }

    fn handle_mouse(&mut self, mouse_event: MouseEvent) -> Option<Action> {
        if mouse_event.row < 3 {
            self.focus = Focus::NavBar;
            return Some(Action::NavbarSelect(true));
        }

        if self.filter_popup.is_hovered(mouse_event) || self.filter_popup.is_open() {
            self.focus = Focus::Filter;
            if let Some(filter) = self.filter_popup.handle_mouse(mouse_event) {
                self.switch_filter(filter);
            }
            return None;
        }

        if self.navigatable.is_hovered(mouse_event) {
            self.focus = Focus::AnimeList;
            self.navigatable.handle_scroll(mouse_event);
        }

        if self.navigatable.get_hovered_index(mouse_event).is_some()
            && let MouseEventKind::Down(_) = mouse_event.kind
        {
            let anime_id = self.navigatable.get_selected_item(&self.animes)?;
            return Some(Action::ShowOverlay(*anime_id));
        }

        None
    }

    fn background(&mut self) -> Option<JoinHandle<()>> {
        if self.bg_loaded {
            return None;
        }
        self.bg_loaded = true;
        self.fetching = true;

        let (sender, receiver) = channel::<LocalEvent>();
        self.bg_sender = Some(sender);

        let id = self.get_name();
        let info = self.app_info.clone();
        let current = self.generation.clone();
        let first_generation = current.load(Ordering::SeqCst);
        let first_filter = Self::api_filter(&self.selected_label());

        ImageManager::init_with_threads(&self.image_manager, info.app_sx.clone());

        Some(std::thread::spawn(move || {
            Self::fetch_ranking(
                &info.app_sx,
                &info.mal_client,
                &id,
                &first_filter,
                first_generation,
                &current,
            );

            while let Ok(event) = receiver.recv() {
                match event {
                    LocalEvent::Switch(filter, generation) => {
                        // skip requests that were already replaced by a newer one
                        if current.load(Ordering::SeqCst) != generation {
                            continue;
                        }
                        Self::fetch_ranking(
                            &info.app_sx,
                            &info.mal_client,
                            &id,
                            &filter,
                            generation,
                            &current,
                        );
                    }
                }
            }
        }))
    }

    fn apply_update(&mut self, mut update: BackgroundUpdate) {
        // batches of a ranking the user already switched away from
        if update.take::<u64>("generation") != Some(self.generation.load(Ordering::SeqCst)) {
            return;
        }
        if let Some(ids) = update.take::<Vec<AnimeId>>("anime_ids") {
            self.animes.extend(ids);
        }
        if update.take::<bool>("done").is_some() {
            self.fetching = false;
        }
    }
}
