// Manga tab: browse your list, search, and the rankings, and edit list entries.
// MAL only tracks manga (no chapters to read), so this is a tracker: status, score
// and the chapters and volumes read are what you can change. A manga opens in the
// same popup layout as an anime (see widgets/mangapopup.rs).

use super::widgets::mangapopup::{LOGIN_TO_EDIT, MangaPopup, PopupEvent};
use super::widgets::mangareader::{MangaReader, ReaderEvent, ReaderUpdate};
use super::widgets::novelreader::{NovelEvent, NovelReader, NovelUpdate};
use super::widgets::navigatable::Navigatable;
use super::widgets::popup::{Arrows, SelectionPopup};
use super::{BackgroundUpdate, ExtraInfo, Screen};
use crate::add_screen_caching;
use crate::app::{Action, Event};
use crate::config::Config;
use crate::config::navigation::NavDirection;
use crate::mal::MalClient;
use crate::mal::models::manga::{Manga, MangaId, MangaListStatus, pretty_status, theme_status};
use crate::send_error;
use crate::utils::functionStreaming::StreamableRunner;
use crate::utils::imageManager::{HasDisplayableImage, ImageManager};
use crate::utils::input::Input;
use crossterm::event::{KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Margin, Position, Rect};
use ratatui::style::Style;
use ratatui::symbols::{self, border};
use ratatui::text::Text;
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const LIST_FILTERS: [&str; 6] = ["all", "reading", "completed", "on hold", "dropped", "plan to read"];
const TOP_FILTERS: [&str; 9] = [
    "all", "manga", "novels", "oneshots", "doujin", "manhwa", "manhua", "popularity", "favorite",
];

// a small first batch so the screen fills quickly, then bigger ones
const FIRST_BATCH: usize = 20;
const NEXT_BATCH: usize = 100;
// 20 + 4 * 100 = 420 results for rankings and searches, 20 + 11 * 100 = 1120 list entries
const MAX_BATCHES: usize = 5;
const MAX_LIST_BATCHES: usize = 12;

const LOGIN_FOR_LIST: &str = "Log in on the Profile tab to see your manga list";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    MyList,
    Search,
    Top,
}

impl Mode {
    const ALL: [Mode; 3] = [Mode::MyList, Mode::Search, Mode::Top];

    fn index(self) -> usize {
        self as usize
    }

    fn label(self) -> &'static str {
        match self {
            Mode::MyList => "My List",
            Mode::Search => "Search",
            Mode::Top => "Top",
        }
    }

    fn from_label(label: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.label() == label)
    }
}

#[derive(PartialEq, Debug, Clone, Copy)]
enum Focus {
    NavBar,
    Mode,
    Filter, // the status/ranking dropdown, or the search box in Search mode
    Grid,
}

// what a background fetch should load
#[derive(Debug, Clone)]
enum Load {
    List(Option<String>),
    Top(String),
    Search(String),
}

#[derive(Debug, Clone)]
enum LocalEvent {
    Load { mode: usize, what: Load, generation: u64 },
}

#[derive(Debug, Clone)]
enum UpdateJob {
    Set { id: MangaId, status: MangaListStatus, previous: Option<MangaListStatus> },
    Delete { id: MangaId, previous: Option<MangaListStatus> },
}

#[derive(Clone, Default)]
struct ModeData {
    items: Vec<Manga>,
    fetching: bool,
    loaded: bool,
    note: Option<String>,
}

// "plan to read" -> Some("plan_to_read"), "all" -> None
fn list_status_param(label: &str) -> Option<String> {
    if label == "all" { None } else { Some(label.replace(' ', "_")) }
}

fn ranking_param(label: &str) -> String {
    if label == "popularity" { "bypopularity".to_string() } else { label.to_string() }
}

// what the grid says while it has nothing to show
fn empty_message(mode: Mode, logged_in: bool, data: &ModeData) -> Option<String> {
    if mode == Mode::MyList && !logged_in {
        return Some(LOGIN_FOR_LIST.to_string());
    }
    if data.fetching {
        return Some("Loading...".to_string());
    }
    if let Some(note) = &data.note {
        return Some(note.clone());
    }
    if mode == Mode::Search && !data.loaded {
        return Some("Type a title (3+ characters) and press Enter".to_string());
    }
    if data.loaded {
        return Some("Nothing here".to_string());
    }
    None
}

#[derive(Clone)]
pub struct MangaScreen {
    app_info: ExtraInfo,
    image_manager: Arc<Mutex<ImageManager>>,

    mode: Mode,
    data: [ModeData; 3],
    navigatables: [Navigatable; 3],
    focus: Focus,

    mode_popup: SelectionPopup,
    list_filter: SelectionPopup,
    top_filter: SelectionPopup,
    search_input: Input,
    search_area: Option<Rect>,

    popup: MangaPopup,
    reader: MangaReader,
    novel_reader: NovelReader,

    bg_sender: Option<Sender<LocalEvent>>,
    update_sender: Option<Sender<UpdateJob>>,
    bg_loaded: bool,
    // bumped on every load; batches of an older load are dropped
    generation: Arc<AtomicU64>,
}

impl MangaScreen {
    pub fn new(info: ExtraInfo) -> Self {
        // logged out there is no list to show, so start on the rankings
        let mode = if MalClient::user_is_logged_in() { Mode::MyList } else { Mode::Top };
        let grid = || Navigatable::new((3, 2));
        let app_sx = info.app_sx.clone();

        Self {
            app_info: info,
            image_manager: Arc::new(Mutex::new(ImageManager::new())),
            mode,
            data: Default::default(),
            navigatables: [grid(), grid(), grid()],
            focus: Focus::NavBar,
            mode_popup: SelectionPopup::new()
                .with_arrows(Arrows::Static)
                .add_options(Mode::ALL.map(|m| m.label()))
                .with_selected_option(mode.label().to_string()),
            list_filter: SelectionPopup::new()
                .with_arrows(Arrows::Static)
                .add_options(LIST_FILTERS),
            top_filter: SelectionPopup::new()
                .with_arrows(Arrows::Static)
                .add_options(TOP_FILTERS),
            search_input: Input::new().placeholder("Search manga"),
            search_area: None,
            popup: MangaPopup::new(app_sx.clone()),
            reader: MangaReader::new(app_sx.clone(), "MangaScreen"),
            novel_reader: NovelReader::new(app_sx, "MangaScreen"),
            bg_sender: None,
            update_sender: None,
            bg_loaded: false,
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    fn filter_popup_mut(&mut self) -> Option<&mut SelectionPopup> {
        match self.mode {
            Mode::MyList => Some(&mut self.list_filter),
            Mode::Top => Some(&mut self.top_filter),
            Mode::Search => None,
        }
    }

    // ---------- loading ----------

    fn request(&mut self, mode: Mode, what: Load) {
        let Some(sender) = &self.bg_sender else {
            return;
        };
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // an older load for another mode is dropped, so that mode must load again when revisited
        for (i, data) in self.data.iter_mut().enumerate() {
            if i != mode.index() && data.fetching {
                data.fetching = false;
                data.loaded = false;
            }
        }
        let data = &mut self.data[mode.index()];
        *data = ModeData { fetching: true, ..Default::default() };
        self.navigatables[mode.index()].back_to_start();
        sender.send(LocalEvent::Load { mode: mode.index(), what, generation }).ok();
    }

    // load a mode the first time it is shown
    fn ensure_loaded(&mut self, mode: Mode) {
        let data = &self.data[mode.index()];
        if data.loaded || data.fetching {
            return;
        }
        match mode {
            Mode::MyList if MalClient::user_is_logged_in() => {
                let label = self.list_filter.get_selected_option().unwrap_or_default();
                self.request(mode, Load::List(list_status_param(&label)));
            }
            Mode::Top => {
                let label = self.top_filter.get_selected_option().unwrap_or_default();
                self.request(mode, Load::Top(ranking_param(&label)));
            }
            _ => {}
        }
    }

    fn set_mode(&mut self, label: &str) {
        if let Some(mode) = Mode::from_label(label) {
            self.mode = mode;
            self.ensure_loaded(mode);
        }
    }

    fn refresh_current(&mut self) {
        match self.mode {
            Mode::MyList => {
                if MalClient::user_is_logged_in() {
                    let label = self.list_filter.get_selected_option().unwrap_or_default();
                    self.request(Mode::MyList, Load::List(list_status_param(&label)));
                }
            }
            Mode::Top => {
                let label = self.top_filter.get_selected_option().unwrap_or_default();
                self.request(Mode::Top, Load::Top(ranking_param(&label)));
            }
            Mode::Search => {}
        }
    }

    fn submit_search(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.chars().count() < 3 {
            self.data[Mode::Search.index()].note = Some("Type at least 3 characters".to_string());
            return;
        }
        self.request(Mode::Search, Load::Search(text));
    }

    fn fetch(
        app_sx: &Sender<Event>,
        client: &Arc<MalClient>,
        id: &str,
        mode: usize,
        what: &Load,
        generation: u64,
        current: &Arc<AtomicU64>,
    ) {
        let max_batches = if matches!(what, Load::List(_)) { MAX_LIST_BATCHES } else { MAX_BATCHES };
        let batches = StreamableRunner::new()
            .with_batch_size(FIRST_BATCH)
            .change_batch_size_at(1, NEXT_BATCH)
            .stop_at(max_batches)
            // a short batch means the list is over
            .stop_early();

        for mangas in batches.run(|offset, limit| {
            if current.load(Ordering::SeqCst) != generation {
                return None; // nobody is looking at this any more
            }
            match what {
                Load::List(status) => client.get_manga_list(status.clone(), offset, limit),
                Load::Top(filter) => client.get_top_manga(filter.clone(), offset, limit),
                Load::Search(query) => client.search_manga(query.clone(), offset, limit),
            }
        }) {
            if current.load(Ordering::SeqCst) != generation {
                return;
            }
            let update = BackgroundUpdate::new(id.to_string())
                .set("mangas", mangas)
                .set("mode", mode)
                .set("generation", generation);
            app_sx.send(Event::BackgroundNotice(update)).ok();
        }

        // an empty or failed load still has to stop the "Loading..." text
        if current.load(Ordering::SeqCst) == generation {
            let update = BackgroundUpdate::new(id.to_string())
                .set("done", true)
                .set("mode", mode)
                .set("generation", generation);
            app_sx.send(Event::BackgroundNotice(update)).ok();
        }
    }

    // ---------- editing ----------

    // shows `status` on every copy of the manga: the lists and the open popup
    fn set_status_everywhere(&mut self, id: MangaId, status: Option<MangaListStatus>) {
        for data in self.data.iter_mut() {
            for manga in data.items.iter_mut().filter(|m| m.id == id) {
                manga.my_list_status = status.clone();
            }
        }
        self.popup.set_status(id, status);
    }

    // what the popup asked for: show it right away, then tell MAL
    fn apply_popup_event(&mut self, event: PopupEvent) -> Option<Action> {
        let id = self.popup.manga().id;
        let previous = self.popup.manga().my_list_status.clone();
        let job = match event {
            PopupEvent::Error(message) => return Some(Action::ShowError(message)),
            PopupEvent::Read => {
                // a novel is read from your own EPUB files, a comic from MangaDex
                if crate::novel::is_novel(&self.popup.manga().media_type) {
                    self.novel_reader.open(self.popup.manga());
                } else {
                    self.reader.open(self.popup.manga());
                }
                return None;
            }
            PopupEvent::Update(status) => {
                self.set_status_everywhere(id, Some(status.clone()));
                UpdateJob::Set { id, status, previous }
            }
            PopupEvent::Remove => {
                self.set_status_everywhere(id, None);
                UpdateJob::Delete { id, previous }
            }
        };
        match &self.update_sender {
            Some(sender) => {
                sender.send(job).ok();
                None
            }
            None => Some(Action::ShowError(LOGIN_TO_EDIT.to_string())),
        }
    }

    fn through_popup(
        &mut self,
        handle: impl FnOnce(&mut MangaPopup) -> Option<PopupEvent>,
    ) -> Option<Action> {
        let event = handle(&mut self.popup);
        event.and_then(|event| self.apply_popup_event(event))
    }

    fn through_reader(
        &mut self,
        handle: impl FnOnce(&mut MangaReader) -> Option<ReaderEvent>,
    ) -> Option<Action> {
        let event = handle(&mut self.reader);
        event.and_then(|event| self.apply_reader_event(event))
    }

    fn through_novel_reader(
        &mut self,
        handle: impl FnOnce(&mut NovelReader) -> Option<NovelEvent>,
    ) -> Option<Action> {
        let event = handle(&mut self.novel_reader);
        event.and_then(|event| self.apply_novel_event(event))
    }

    // reaching the end of a volume counts it as read, since novels are counted by volume.
    // Without an account there is no list to update.
    fn apply_novel_event(&mut self, event: NovelEvent) -> Option<Action> {
        let NovelEvent::VolumeFinished(volume) = event;
        if !MalClient::user_is_logged_in() {
            return None;
        }
        let manga = self.popup.manga();
        let mut status = manga.my_list_status.clone().unwrap_or_default();
        if !status.finish_volume(volume, manga.num_volumes) {
            return None; // already counted, maybe a volume that is being read again
        }
        self.apply_popup_event(PopupEvent::Update(status))
    }

    // reaching a chapter's last page counts it as read, the way an episode watched to the
    // end does for an anime. Without an account there is no list to update.
    fn apply_reader_event(&mut self, event: ReaderEvent) -> Option<Action> {
        let ReaderEvent::MarkRead(chapters) = event;
        if !MalClient::user_is_logged_in() {
            return None;
        }
        let manga = self.popup.manga();
        let current = manga.my_list_status.as_ref().map(|s| s.num_chapters_read).unwrap_or(0);
        if chapters <= current {
            return None; // already read, maybe a chapter that is being read again
        }
        let mut status = manga.my_list_status.clone().unwrap_or_default();
        status.add_chapters((chapters - current) as i32, manga.num_chapters);
        self.apply_popup_event(PopupEvent::Update(status))
    }

    fn open_selected(&mut self) {
        let i = self.mode.index();
        if let Some(manga) = self.navigatables[i].get_selected_item(&self.data[i].items) {
            self.popup.open(manga.clone());
        }
    }
}

struct MangaBox;

impl MangaBox {
    fn render(
        manga: &Manga,
        image_manager: &Arc<Mutex<ImageManager>>,
        frame: &mut Frame,
        area: Rect,
        highlight: bool,
    ) {
        let theme = &Config::global().theme;
        let status = manga.my_list_status.as_ref();
        let status_color = status
            .map(|s| theme.status_color(theme_status(&s.status)))
            .unwrap_or(theme.text);
        let block_color = if highlight { theme.highlight } else { status_color };
        let text_color = theme.text;

        frame.render_widget(
            Block::new()
                .borders(Borders::ALL)
                .border_style(block_color)
                .border_set(border::ROUNDED),
            area,
        );

        let [title_area, info_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(2), Constraint::Fill(1)])
            .areas(area);
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_set(symbols::border::Set {
                    top_right: symbols::line::VERTICAL_LEFT,
                    top_left: symbols::line::VERTICAL_RIGHT,
                    ..symbols::border::ROUNDED
                })
                .style(Style::default().fg(block_color)),
            info_area,
        );
        frame.render_widget(
            Paragraph::new(Text::styled(manga.display_title(), Style::default().fg(text_color)))
                .alignment(Alignment::Center)
                .block(Block::default().padding(Padding::new(2, 2, 1, 0))),
            title_area,
        );

        let [image_area, info_area] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .areas(info_area);
        if manga.get_displayable_image().is_some() {
            ImageManager::render_image(image_manager, manga, frame, image_area.inner(Margin::new(1, 1)), true);
        }

        let [info_area, user_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Fill(1), Constraint::Length(2)])
            .areas(info_area);
        let [labels, values] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Fill(1), Constraint::Fill(1)])
            .areas(info_area);

        let score = if manga.mean > 0.0 { format!("{:.2}", manga.mean) } else { "-".to_string() };
        frame.render_widget(
            Paragraph::new(Text::styled("Scr: \nTyp: \nChp: \nVol: \nSta: ", Style::default().fg(text_color)))
                .alignment(Alignment::Center)
                .block(Block::default().padding(Padding::new(0, 0, 1, 1))),
            labels,
        );
        frame.render_widget(
            Paragraph::new(Text::styled(
                format!(
                    "{}\n{}\n{}\n{}\n{}",
                    score,
                    pretty_status(&manga.media_type),
                    manga.chapters_text(),
                    manga.volumes_text(),
                    pretty_status(&manga.status),
                ),
                Style::default().fg(text_color),
            ))
            .block(Block::default().padding(Padding::new(0, 1, 1, 1))),
            values,
        );

        let mine = match status {
            Some(s) if s.score > 0 => format!("{} ★{}", pretty_status(&s.status), s.score),
            Some(s) => pretty_status(&s.status),
            None => String::new(),
        };
        frame.render_widget(
            Paragraph::new(Text::styled(mine, Style::default().fg(if highlight { theme.highlight } else { status_color })))
                .alignment(Alignment::Center)
                .block(Block::default().padding(Padding::new(0, 2, 0, 1))),
            user_area,
        );
    }
}

impl Screen for MangaScreen {
    add_screen_caching!();

    fn captures_text(&self) -> bool {
        !self.popup.is_open()
            && !self.reader.is_open()
            && !self.novel_reader.is_open()
            && self.focus == Focus::Filter
            && self.mode == Mode::Search
    }

    fn blocks_tab_navigation(&self) -> bool {
        self.popup.is_open() || self.reader.is_open() || self.novel_reader.is_open()
    }

    // the reader fills the whole terminal, the top rows included
    fn uses_navbar(&self) -> bool {
        !self.reader.is_open() && !self.novel_reader.is_open()
    }

    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        frame.render_widget(Clear, area);
        let theme = &Config::global().theme;

        let [_top, bottom] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Percentage(100)])
            .areas(area);
        let [_, middle, _] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(20), Constraint::Percentage(60), Constraint::Percentage(20)])
            .areas(bottom);
        let [header, _, grid_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Length(1), Constraint::Fill(1)])
            .areas(middle);
        let [mode_area, filter_area] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
            .areas(header);

        let i = self.mode.index();
        let logged_in = MalClient::user_is_logged_in();
        match empty_message(self.mode, logged_in, &self.data[i]).filter(|_| self.data[i].items.is_empty()) {
            Some(message) => {
                let [_, line, _] = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Fill(1), Constraint::Length(1), Constraint::Fill(1)])
                    .areas(grid_area);
                frame.render_widget(
                    Paragraph::new(message)
                        .alignment(Alignment::Center)
                        .style(Style::default().fg(theme.primary)),
                    line.inner(Margin::new(1, 0)),
                );
            }
            None => {
                self.navigatables[i].construct(&self.data[i].items, grid_area, |manga, area, highlight| {
                    MangaBox::render(manga, &self.image_manager, frame, area, highlight && self.focus == Focus::Grid);
                });
            }
        }

        self.mode_popup.render(frame, mode_area, self.focus == Focus::Mode);
        match self.mode {
            Mode::MyList => self.list_filter.render(frame, filter_area, self.focus == Focus::Filter),
            Mode::Top => self.top_filter.render(frame, filter_area, self.focus == Focus::Filter),
            Mode::Search => {
                let focused = self.focus == Focus::Filter;
                frame.render_widget(
                    Paragraph::new(self.search_input.value())
                        .block(
                            Block::default()
                                .borders(Borders::ALL)
                                .title("Search (Enter)")
                                .border_set(border::ROUNDED),
                        )
                        .style(Style::default().fg(if focused { theme.highlight } else { theme.primary })),
                    filter_area,
                );
                self.search_area = Some(filter_area);
                self.search_input.render_cursor(frame, filter_area.x + 1, filter_area.y + 1, focused);
            }
        }

        self.popup.render(frame);
        self.reader.render(frame);
        self.novel_reader.render(frame);
    }

    fn handle_keyboard(&mut self, key_event: KeyEvent) -> Option<Action> {
        if self.novel_reader.is_open() {
            return self.through_novel_reader(|reader| reader.handle_keyboard(key_event));
        }
        if self.reader.is_open() {
            return self.through_reader(|reader| reader.handle_keyboard(key_event));
        }
        if self.popup.is_open() {
            return self.through_popup(|popup| popup.handle_keyboard(key_event));
        }
        let modifier = key_event.modifiers.contains(KeyModifiers::CONTROL);
        let nav = &Config::global().navigation;

        match self.focus {
            // the navbar was just left: land on the mode selector
            Focus::NavBar => self.focus = Focus::Mode,

            Focus::Mode => {
                if modifier {
                    match nav.get_direction(&key_event.code) {
                        NavDirection::Up => {
                            self.mode_popup.close();
                            self.focus = Focus::NavBar;
                            return Some(Action::NavbarSelect(true));
                        }
                        NavDirection::Right => {
                            self.mode_popup.close();
                            self.focus = Focus::Filter;
                        }
                        NavDirection::Down => {
                            self.mode_popup.close();
                            self.focus = Focus::Grid;
                        }
                        _ => {}
                    }
                    return None;
                }
                if let Some(label) = self.mode_popup.handle_input(key_event) {
                    self.set_mode(&label);
                }
            }

            Focus::Filter => {
                if modifier {
                    match nav.get_direction(&key_event.code) {
                        NavDirection::Up => {
                            if let Some(popup) = self.filter_popup_mut() {
                                popup.close();
                            }
                            self.focus = Focus::NavBar;
                            return Some(Action::NavbarSelect(true));
                        }
                        NavDirection::Left => {
                            if let Some(popup) = self.filter_popup_mut() {
                                popup.close();
                            }
                            self.focus = Focus::Mode;
                            return None;
                        }
                        NavDirection::Down => {
                            if let Some(popup) = self.filter_popup_mut() {
                                popup.close();
                            }
                            self.focus = Focus::Grid;
                            return None;
                        }
                        _ => {}
                    }
                }

                if self.mode == Mode::Search {
                    if let Some(text) = self.search_input.handle_event(key_event, false) {
                        self.submit_search(text);
                    }
                } else if !modifier
                    && let Some(popup) = self.filter_popup_mut()
                    && popup.handle_input(key_event).is_some()
                {
                    self.refresh_current();
                }
            }

            Focus::Grid => {
                if modifier {
                    if nav.get_direction(&key_event.code) == NavDirection::Up {
                        self.focus = Focus::Filter;
                    }
                    return None;
                }
                let nav_grid = &mut self.navigatables[self.mode.index()];
                match nav.get_direction(&key_event.code) {
                    NavDirection::Down => nav_grid.move_down(),
                    NavDirection::Up => nav_grid.move_up(),
                    NavDirection::Right => nav_grid.move_right(),
                    NavDirection::Left => nav_grid.move_left(),
                    _ => {}
                }
                if nav.is_select(&key_event.code) {
                    self.open_selected();
                }
            }
        }
        None
    }

    fn handle_mouse(&mut self, mouse_event: MouseEvent) -> Option<Action> {
        if self.novel_reader.is_open() {
            return self.through_novel_reader(|reader| reader.handle_mouse(mouse_event));
        }
        if self.reader.is_open() {
            return self.through_reader(|reader| reader.handle_mouse(mouse_event));
        }
        if self.popup.is_open() {
            return self.through_popup(|popup| popup.handle_mouse(mouse_event));
        }
        if mouse_event.row < 3 {
            self.focus = Focus::NavBar;
            return Some(Action::NavbarSelect(true));
        }

        if self.mode_popup.is_hovered(mouse_event) || self.mode_popup.is_open() {
            self.focus = Focus::Mode;
            if let Some(label) = self.mode_popup.handle_mouse(mouse_event) {
                self.set_mode(&label);
            }
            return None;
        }

        if self.mode == Mode::Search {
            let click = Position::new(mouse_event.column, mouse_event.row);
            if let MouseEventKind::Down(_) = mouse_event.kind
                && self.search_area.is_some_and(|a| a.contains(click))
            {
                self.focus = Focus::Filter;
                return None;
            }
        } else {
            let popup = if self.mode == Mode::MyList { &mut self.list_filter } else { &mut self.top_filter };
            if popup.is_hovered(mouse_event) || popup.is_open() {
                self.focus = Focus::Filter;
                if popup.handle_mouse(mouse_event).is_some() {
                    self.refresh_current();
                }
                return None;
            }
        }

        let i = self.mode.index();
        if self.navigatables[i].is_hovered(mouse_event) {
            self.focus = Focus::Grid;
            self.navigatables[i].handle_scroll(mouse_event);
        }
        if self.navigatables[i].get_hovered_index(mouse_event).is_some()
            && let MouseEventKind::Down(_) = mouse_event.kind
        {
            self.open_selected();
        }
        None
    }

    fn background(&mut self) -> Option<JoinHandle<()>> {
        if self.bg_loaded {
            return None;
        }
        self.bg_loaded = true;

        let (sender, receiver) = channel::<LocalEvent>();
        let (update_sender, update_receiver) = channel::<UpdateJob>();
        self.bg_sender = Some(sender);
        self.update_sender = Some(update_sender);

        let id = self.get_name();
        let info = self.app_info.clone();
        let current = self.generation.clone();
        ImageManager::init_with_threads(&self.image_manager, info.app_sx.clone());

        // list edits run one at a time on their own thread, so a slow download of
        // a ranking never delays them and quick edits reach MAL in order
        {
            let (id, info) = (id.clone(), info.clone());
            std::thread::spawn(move || {
                while let Ok(job) = update_receiver.recv() {
                    let (manga_id, previous, result) = match job {
                        UpdateJob::Set { id, status, previous } => {
                            (id, previous, info.mal_client.update_manga_list_status(id, &status).map(|_| ()))
                        }
                        UpdateJob::Delete { id, previous } => {
                            (id, previous, info.mal_client.delete_manga_list_status(id))
                        }
                    };
                    if let Err(e) = result {
                        send_error!("Failed to update the manga list: {}", e);
                        // put back what MAL still has
                        let update = BackgroundUpdate::new(id.clone()).set("status_update", (manga_id, previous));
                        info.app_sx.send(Event::BackgroundNotice(update)).ok();
                    }
                }
            });
        }

        // the first load, now that there is a thread to do it
        let mode = self.mode;
        self.ensure_loaded(mode);

        Some(std::thread::spawn(move || {
            while let Ok(event) = receiver.recv() {
                match event {
                    LocalEvent::Load { mode, what, generation } => {
                        // skip loads that were already replaced by a newer one
                        if current.load(Ordering::SeqCst) != generation {
                            continue;
                        }
                        Self::fetch(&info.app_sx, &info.mal_client, &id, mode, &what, generation, &current);
                    }
                }
            }
        }))
    }

    fn apply_update(&mut self, mut update: BackgroundUpdate) {
        // the novel reader's answers from the worker that reads the EPUB files
        if let Some(novel_update) = update.take::<NovelUpdate>("novel") {
            if let Some(event) = self.novel_reader.apply_update(novel_update) {
                self.apply_novel_event(event);
            }
            return;
        }
        // the reader's answers from MangaDex
        if let Some(reader_update) = update.take::<ReaderUpdate>("reader") {
            if let Some(event) = self.reader.apply_update(reader_update) {
                self.apply_reader_event(event);
            }
            return;
        }
        // a failed edit: show what MAL still has
        if let Some((id, status)) = update.take::<(MangaId, Option<MangaListStatus>)>("status_update") {
            self.set_status_everywhere(id, status);
            return;
        }
        // batches of a load the user already replaced
        if update.take::<u64>("generation") != Some(self.generation.load(Ordering::SeqCst)) {
            return;
        }
        let Some(mode) = update.take::<usize>("mode") else {
            return;
        };
        let Some(data) = self.data.get_mut(mode) else {
            return;
        };
        if let Some(mangas) = update.take::<Vec<Manga>>("mangas") {
            data.items.extend(mangas);
        }
        if update.take::<bool>("done").is_some() {
            data.fetching = false;
            data.loaded = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_map_to_what_the_api_expects() {
        assert_eq!(list_status_param("all"), None);
        assert_eq!(list_status_param("plan to read").as_deref(), Some("plan_to_read"));
        assert_eq!(list_status_param("on hold").as_deref(), Some("on_hold"));
        assert_eq!(list_status_param("reading").as_deref(), Some("reading"));
        assert_eq!(ranking_param("popularity"), "bypopularity");
        assert_eq!(ranking_param("manhwa"), "manhwa");
    }

    #[test]
    fn every_filter_label_is_a_valid_api_value() {
        let valid_status = ["reading", "completed", "on_hold", "dropped", "plan_to_read"];
        for label in LIST_FILTERS {
            if let Some(param) = list_status_param(label) {
                assert!(valid_status.contains(&param.as_str()), "{label}");
            }
        }
        let valid_rankings = [
            "all", "manga", "novels", "oneshots", "doujin", "manhwa", "manhua", "bypopularity", "favorite",
        ];
        for label in TOP_FILTERS {
            assert!(valid_rankings.contains(&ranking_param(label).as_str()), "{label}");
        }
    }

    #[test]
    fn modes_round_trip_through_their_labels() {
        for (i, mode) in Mode::ALL.into_iter().enumerate() {
            assert_eq!(Mode::from_label(mode.label()), Some(mode));
            assert_eq!(mode.index(), i);
        }
        assert_eq!(Mode::from_label("nope"), None);
    }

    #[test]
    fn the_empty_grid_explains_itself() {
        let idle = ModeData::default();
        assert_eq!(empty_message(Mode::MyList, false, &idle).as_deref(), Some(LOGIN_FOR_LIST));
        assert_eq!(empty_message(Mode::Top, false, &ModeData { fetching: true, ..Default::default() }).as_deref(), Some("Loading..."));
        assert_eq!(
            empty_message(Mode::Search, true, &idle).as_deref(),
            Some("Type a title (3+ characters) and press Enter")
        );
        let note = ModeData { note: Some("Type at least 3 characters".into()), ..Default::default() };
        assert_eq!(empty_message(Mode::Search, true, &note).as_deref(), Some("Type at least 3 characters"));
        let loaded = ModeData { loaded: true, ..Default::default() };
        assert_eq!(empty_message(Mode::Top, true, &loaded).as_deref(), Some("Nothing here"));
        // a ranking that hasn't been asked for yet shows nothing
        assert_eq!(empty_message(Mode::Top, true, &idle), None);
    }

}
