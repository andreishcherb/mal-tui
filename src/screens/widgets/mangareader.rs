// A manga reader for the terminal: one page at a time, filling the screen.
//
// The pages come from MangaDex (see mangadex.rs). They are downloaded and decoded here, on a
// worker thread, and handed to an ImageManager to be drawn, so the interface never waits for
// the network. Pages are loaded a few ahead of the one you are reading and freed once you are
// well past them, which keeps memory small however long the chapter is.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{Sender, channel},
    },
};

use crate::{
    anilist,
    app::Event,
    config::{
        Config,
        navigation::{NavDirection, Navigation},
    },
    mal::{models::manga::Manga, network::fetch_bytes},
    mangadex::{self, Chapter, Listing, OfficialLink},
    screens::{BackgroundUpdate, widgets::help::key_name},
    utils::{
        imageManager::{HasDisplayableImage, ImageManager},
        terminalCapabilities::TERMINAL_RATIO,
    },
};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Clear, Paragraph, Wrap},
};

// pages kept ready: one behind the current page (for flipping back) and three ahead
const PAGES_BEHIND: usize = 1;
const PAGES_AHEAD: usize = 3;
// width over height of a typical manga page, used until the real size is known
const DEFAULT_PAGE_RATIO: f32 = 0.70;

// every page gets its own id in the ImageManager
static NEXT_PAGE_ID: AtomicUsize = AtomicUsize::new(1);

/// What the worker thread reports back. `generation` says which request it answers, so
/// that the answer to something the reader has moved on from is thrown away.
#[derive(Debug, Clone)]
pub enum ReaderUpdate {
    Chapters { generation: u64, listing: Listing },
    Pages { generation: u64, urls: Vec<String> },
    Failed { generation: u64, message: String },
}

/// What the reader asks the screen to do.
#[derive(Debug, Clone, PartialEq)]
pub enum ReaderEvent {
    /// the last page of a chapter was reached: this many chapters are read now
    MarkRead(u32),
}

enum Command {
    Find {
        generation: u64,
        titles: Vec<String>,
        mal_id: usize,
        language: String,
        nsfw: bool,
    },
    Pages {
        generation: u64,
        chapter_id: String,
        data_saver: bool,
    },
}

struct ImageJob {
    id: usize,
    url: String,
}

#[derive(Clone)]
struct Page {
    id: usize,
    url: String,
}

impl HasDisplayableImage for Page {
    fn get_displayable_image(&self) -> Option<(usize, String)> {
        Some((self.id, self.url.clone()))
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Stage {
    Closed,
    Loading(String),
    Failed(String),
    Reading,
}

// what the image thread and the screen need to agree on
#[derive(Default)]
pub(super) struct PageStates {
    // pages that should be (or become) loaded
    pub(super) wanted: HashSet<usize>,
    // loaded pages and their size in pixels
    pub(super) sizes: HashMap<usize, (u32, u32)>,
    pub(super) failed: HashMap<usize, String>,
}

#[derive(Clone)]
pub struct MangaReader {
    stage: Stage,
    generation: u64,
    // the same number, for the worker thread to skip requests that are out of date
    current: Arc<AtomicU64>,

    title: String,
    mal_id: usize,
    titles: Vec<String>,
    language: String,
    nsfw: bool,
    data_saver: bool,
    // where reading starts: chapters already read, and whether to start over
    start: (u32, bool),

    chapters: Vec<Chapter>,
    chapter: usize,
    pages: Vec<Page>,
    page: usize,
    // the last page of this chapter was reached (and reported)
    marked: bool,
    // arriving from the next chapter, go to the end of this one
    to_last_page: bool,
    note: Option<String>,
    // where to read officially, and how a link gets opened
    links: Vec<OfficialLink>,
    open_url: fn(&str) -> Result<(), String>,

    image_manager: Arc<Mutex<ImageManager>>,
    states: Arc<Mutex<PageStates>>,
    update_id: String,
    app_sx: Sender<Event>,
    commands: Option<Sender<Command>>,
    images: Option<Sender<ImageJob>>,
}

/// The largest rectangle with the page's shape that fits in `available`, centered.
pub(super) fn fit_rect(available: Rect, size: Option<(u32, u32)>) -> Rect {
    let ratio = match size {
        Some((w, h)) if w > 0 && h > 0 => w as f32 / h as f32,
        _ => DEFAULT_PAGE_RATIO,
    };
    // a terminal cell is taller than it is wide
    let cells_per_row = ratio * TERMINAL_RATIO;
    let mut height = available.height as f32;
    let mut width = height * cells_per_row;
    if width > available.width as f32 {
        width = available.width as f32;
        height = width / cells_per_row;
    }
    let (width, height) = ((width as u16).max(1).min(available.width), (height as u16).max(1).min(available.height));
    Rect::new(
        available.x + (available.width - width) / 2,
        available.y + (available.height - height) / 2,
        width,
        height,
    )
}

impl MangaReader {
    pub fn new(app_sx: Sender<Event>, update_id: &str) -> Self {
        Self {
            stage: Stage::Closed,
            generation: 0,
            current: Arc::new(AtomicU64::new(0)),
            title: String::new(),
            mal_id: 0,
            titles: Vec::new(),
            language: "en".to_string(),
            nsfw: false,
            data_saver: false,
            start: (0, false),
            chapters: Vec::new(),
            chapter: 0,
            pages: Vec::new(),
            page: 0,
            marked: false,
            to_last_page: false,
            note: None,
            links: Vec::new(),
            open_url: |url| open::that_detached(url).map_err(|e| e.to_string()),
            image_manager: Arc::new(Mutex::new(ImageManager::new())),
            states: Arc::new(Mutex::new(PageStates::default())),
            update_id: update_id.to_string(),
            app_sx,
            commands: None,
            images: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.stage != Stage::Closed
    }

    /// Starts reading a manga: finds it on MangaDex, lists its chapters and opens the first
    /// one that isn't read yet.
    pub fn open(&mut self, manga: &Manga) {
        let config = Config::global();
        let mut titles = vec![manga.title.clone(), manga.alternative_titles.en.clone()];
        titles.extend(manga.alternative_titles.synonyms.iter().cloned());
        self.open_with(
            manga,
            manga.display_title(),
            titles,
            config.manga_language(),
            config.allow_nsfw.unwrap_or(false),
            config.manga_data_saver(),
        );
    }

    fn open_with(
        &mut self,
        manga: &Manga,
        title: String,
        titles: Vec<String>,
        language: String,
        nsfw: bool,
        data_saver: bool,
    ) {
        self.start_threads();
        self.reset_pages();
        self.chapters.clear();
        self.links.clear();
        self.note = None;
        let read = manga.my_list_status.as_ref().map(|s| s.num_chapters_read).unwrap_or(0);
        self.start = (read, manga.num_chapters > 0 && read >= manga.num_chapters);
        self.title = title;
        self.mal_id = manga.id;
        self.titles = titles;
        self.language = language;
        self.nsfw = nsfw;
        self.data_saver = data_saver;
        let generation = self.new_generation();
        self.stage = Stage::Loading(format!("Looking for {} on MangaDex...", self.title));
        self.send(Command::Find {
            generation,
            titles: self.titles.clone(),
            mal_id: self.mal_id,
            language: self.language.clone(),
            nsfw,
        });
    }

    pub fn close(&mut self) {
        self.stage = Stage::Closed;
        self.new_generation(); // whatever is still on its way is not wanted any more
        self.reset_pages();
        self.chapters.clear();
        self.links.clear();
        self.note = None;
    }

    fn new_generation(&mut self) -> u64 {
        self.generation += 1;
        self.current.store(self.generation, Ordering::SeqCst);
        self.generation
    }

    fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            commands.send(command).ok();
        }
    }

    fn fail(&mut self, message: String) {
        self.stage = Stage::Failed(message);
    }

    // ---------- the worker threads ----------

    // started on first use, so nothing runs for someone who never reads
    fn start_threads(&mut self) {
        if self.commands.is_some() {
            return;
        }
        ImageManager::init_with_threads(&self.image_manager, self.app_sx.clone());

        let (commands, command_rx) = channel::<Command>();
        let (images, image_rx) = channel::<ImageJob>();
        self.commands = Some(commands);
        self.images = Some(images);

        // the MangaDex requests
        {
            let (app_sx, update_id, current) =
                (self.app_sx.clone(), self.update_id.clone(), self.current.clone());
            std::thread::spawn(move || {
                while let Ok(command) = command_rx.recv() {
                    let update = match command {
                        Command::Find { generation, titles, mal_id, language, nsfw } => {
                            if current.load(Ordering::SeqCst) != generation {
                                continue;
                            }
                            let listing = mangadex::find_manga(&titles, mal_id, nsfw)
                                .and_then(|found| mangadex::listing(found, &language, nsfw));
                            match anilist::fill_in(listing, || anilist::official_links(mal_id)) {
                                Ok(listing) => ReaderUpdate::Chapters { generation, listing },
                                Err(message) => ReaderUpdate::Failed { generation, message },
                            }
                        }
                        Command::Pages { generation, chapter_id, data_saver } => {
                            if current.load(Ordering::SeqCst) != generation {
                                continue;
                            }
                            match mangadex::pages(&chapter_id, data_saver) {
                                Ok(urls) => ReaderUpdate::Pages { generation, urls },
                                Err(message) => ReaderUpdate::Failed { generation, message },
                            }
                        }
                    };
                    let update = BackgroundUpdate::new(update_id.clone()).set("reader", update);
                    app_sx.send(Event::BackgroundNotice(update)).ok();
                }
            });
        }

        // the page downloads
        {
            let (app_sx, states, manager) =
                (self.app_sx.clone(), self.states.clone(), self.image_manager.clone());
            std::thread::spawn(move || {
                while let Ok(job) = image_rx.recv() {
                    // flipped past it before its turn came
                    if !states.lock().unwrap().wanted.contains(&job.id) {
                        continue;
                    }
                    let result = fetch_bytes(&job.url, &mangadex::headers()).and_then(|bytes| {
                        image::load_from_memory(&bytes).map_err(|e| format!("can't read the image: {e}"))
                    });
                    match result {
                        Ok(decoded) => {
                            // flipped past it while it downloaded: don't keep it
                            if states.lock().unwrap().wanted.contains(&job.id) {
                                let size = (decoded.width(), decoded.height());
                                ImageManager::load_decoded(&manager, job.id, decoded);
                                states.lock().unwrap().sizes.insert(job.id, size);
                            }
                        }
                        Err(message) => {
                            states.lock().unwrap().failed.insert(job.id, message);
                        }
                    }
                    app_sx.send(Event::Rerender).ok();
                }
            });
        }
    }

    // ---------- pages ----------

    // frees every page and forgets what was known about them
    fn reset_pages(&mut self) {
        let mut states = self.states.lock().unwrap();
        for page in &self.pages {
            ImageManager::forget(&self.image_manager, page.id);
        }
        *states = PageStates::default();
        drop(states);
        self.pages.clear();
        self.page = 0;
    }

    // loads the pages around the current one and frees the ones left far behind
    fn update_window(&mut self) {
        if self.pages.is_empty() {
            return;
        }
        let low = self.page.saturating_sub(PAGES_BEHIND);
        let high = (self.page + PAGES_AHEAD).min(self.pages.len() - 1);
        let window: Vec<&Page> = self.pages[low..=high].iter().collect();
        let wanted: HashSet<usize> = window.iter().map(|p| p.id).collect();

        let mut states = self.states.lock().unwrap();
        let before = std::mem::replace(&mut states.wanted, wanted.clone());
        for page in &self.pages {
            if before.contains(&page.id) && !wanted.contains(&page.id) {
                ImageManager::forget(&self.image_manager, page.id);
                states.sizes.remove(&page.id);
                states.failed.remove(&page.id);
            }
        }
        if let Some(images) = &self.images {
            // the page being read first, then the ones after it
            for page in window.iter().filter(|p| !before.contains(&p.id)) {
                images.send(ImageJob { id: page.id, url: page.url.clone() }).ok();
            }
        }
    }

    fn retry_page(&mut self) {
        let Some(page) = self.pages.get(self.page) else {
            return;
        };
        let (id, url) = (page.id, page.url.clone());
        let mut states = self.states.lock().unwrap();
        if states.failed.remove(&id).is_some() {
            if let Some(images) = &self.images {
                images.send(ImageJob { id, url }).ok();
            }
        }
    }

    fn load_chapter(&mut self, index: usize, to_last_page: bool) {
        self.chapter = index;
        self.to_last_page = to_last_page;
        self.reset_pages();
        let generation = self.new_generation();
        let chapter = &self.chapters[index];
        self.stage = Stage::Loading(format!("Loading chapter {}...", chapter.label));
        let command = Command::Pages {
            generation,
            chapter_id: chapter.id.clone(),
            data_saver: self.data_saver,
        };
        self.send(command);
    }

    // after the page changed: load what is needed, and report a finished chapter once
    fn after_page_change(&mut self) -> Option<ReaderEvent> {
        self.update_window();
        if self.page + 1 == self.pages.len() && !self.marked {
            self.marked = true;
            return Some(ReaderEvent::MarkRead(self.chapters[self.chapter].read_up_to()));
        }
        None
    }

    pub fn apply_update(&mut self, update: ReaderUpdate) -> Option<ReaderEvent> {
        let generation = match &update {
            ReaderUpdate::Chapters { generation, .. }
            | ReaderUpdate::Pages { generation, .. }
            | ReaderUpdate::Failed { generation, .. } => *generation,
        };
        if self.stage == Stage::Closed || generation != self.generation {
            return None; // an answer to something that is no longer wanted
        }
        match update {
            ReaderUpdate::Failed { message, .. } => {
                self.fail(message);
                None
            }
            ReaderUpdate::Chapters { listing, .. } => {
                let (read, restart) = self.start;
                self.links = mangadex::official_links(&listing, if restart { 0 } else { read });
                let chapters = listing.chapters;
                if chapters.is_empty() {
                    let mut message = listing.problem.unwrap_or_else(|| {
                        format!("MangaDex has no {} chapters of this manga to read", self.language)
                    });
                    if !self.links.is_empty() {
                        message.push_str("\nRead officially (press a number to open in your browser):");
                        for (i, link) in self.links.iter().enumerate() {
                            message.push_str(&format!("\n{}. {}", i + 1, link.label));
                        }
                    }
                    self.fail(message);
                    return None;
                }
                self.chapters = chapters;
                let index = mangadex::start_index(&self.chapters, read, restart);
                // still readable, but say so when the chapter that comes next isn't there
                let next = read + 1;
                if !restart && !self.links.is_empty() && !self.chapters.iter().any(|c| c.read_up_to() == next) {
                    self.note = Some(format!("Chapter {next} isn't on MangaDex · o read officially"));
                }
                self.load_chapter(index, false);
                None
            }
            ReaderUpdate::Pages { urls, .. } => {
                if urls.is_empty() {
                    self.fail("This chapter has no pages".to_string());
                    return None;
                }
                self.pages = urls
                    .into_iter()
                    .map(|url| Page { id: NEXT_PAGE_ID.fetch_add(1, Ordering::SeqCst), url })
                    .collect();
                self.page = if self.to_last_page { self.pages.len() - 1 } else { 0 };
                self.marked = false;
                self.stage = Stage::Reading;
                self.after_page_change()
            }
        }
    }

    // ---------- turning pages ----------

    fn next_page(&mut self) -> Option<ReaderEvent> {
        if self.page + 1 < self.pages.len() {
            self.page += 1;
            return self.after_page_change();
        }
        // past the last page: on to the next chapter
        self.next_chapter()
    }

    fn previous_page(&mut self) -> Option<ReaderEvent> {
        if self.page > 0 {
            self.page -= 1;
            self.update_window();
        } else if self.chapter > 0 {
            self.load_chapter(self.chapter - 1, true);
        }
        None
    }

    fn next_chapter(&mut self) -> Option<ReaderEvent> {
        if self.chapter + 1 < self.chapters.len() {
            self.load_chapter(self.chapter + 1, false);
        } else {
            self.note = Some("That was the last chapter".to_string());
        }
        None
    }

    fn previous_chapter(&mut self) -> Option<ReaderEvent> {
        if self.chapter > 0 {
            self.load_chapter(self.chapter - 1, false);
        }
        None
    }

    pub fn handle_keyboard(&mut self, key_event: KeyEvent) -> Option<ReaderEvent> {
        self.handle_key_with(&Config::global().navigation, key_event)
    }

    fn handle_key_with(&mut self, nav: &Navigation, key_event: KeyEvent) -> Option<ReaderEvent> {
        if !self.is_open() {
            return None;
        }
        self.note = None;
        if nav.is_close(&key_event.code) {
            self.close();
            return None;
        }
        if matches!(self.stage, Stage::Failed(_)) {
            if let KeyCode::Char(c @ '1'..='9') = key_event.code {
                self.open_link(c as usize - '1' as usize);
            }
            return None;
        }
        if self.stage != Stage::Reading {
            return None; // still loading: closing is all that can be done
        }
        match key_event.code {
            KeyCode::Char('n') => return self.next_chapter(),
            KeyCode::Char('p') => return self.previous_chapter(),
            KeyCode::Char('r') => {
                self.retry_page();
                return None;
            }
            KeyCode::Char('o') => {
                self.open_link(0);
                return None;
            }
            KeyCode::Backspace => return self.previous_page(),
            _ => {}
        }
        if nav.is_select(&key_event.code) {
            return self.next_page();
        }
        match nav.get_direction(&key_event.code) {
            NavDirection::Right | NavDirection::Down => self.next_page(),
            NavDirection::Left | NavDirection::Up => self.previous_page(),
            _ => None,
        }
    }

    fn open_link(&mut self, index: usize) {
        let Some(link) = self.links.get(index) else {
            return;
        };
        self.note = Some(match (self.open_url)(&link.url) {
            Ok(()) => format!("Opened {}", link.label),
            Err(e) => format!("Couldn't open {}: {e}", link.url),
        });
    }

    pub fn handle_mouse(&mut self, mouse_event: MouseEvent) -> Option<ReaderEvent> {
        if self.stage != Stage::Reading {
            return None;
        }
        match mouse_event.kind {
            MouseEventKind::ScrollDown => self.next_page(),
            MouseEventKind::ScrollUp => self.previous_page(),
            _ => None,
        }
    }

    // ---------- drawing ----------

    fn header(&self) -> String {
        match (&self.stage, self.chapters.get(self.chapter)) {
            (Stage::Reading, Some(chapter)) => {
                let name = if chapter.title.is_empty() {
                    format!("Chapter {}", chapter.label)
                } else if chapter.label == "Oneshot" {
                    chapter.title.clone()
                } else {
                    format!("Chapter {} - {}", chapter.label, chapter.title)
                };
                format!("{} · {} · page {}/{}", self.title, name, self.page + 1, self.pages.len())
            }
            _ => self.title.clone(),
        }
    }

    fn footer(&self) -> String {
        if let Some(note) = &self.note {
            return note.clone();
        }
        let nav = &Config::global().navigation;
        let close = nav.close.first().map(key_name).unwrap_or_default();
        match self.stage {
            Stage::Reading => {
                let official = if self.links.is_empty() { "" } else { " · o official" };
                format!("←/→ page · n/p chapter · r retry page{official} · {close} close")
            }
            _ => format!("{close} close"),
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        if !self.is_open() {
            return;
        }
        let theme = &Config::global().theme;
        let area = frame.area();
        frame.render_widget(Clear, area);

        let [header, body, footer] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Fill(1), Constraint::Length(1)])
            .areas(area);
        frame.render_widget(
            Paragraph::new(self.header())
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.secondary).bold()),
            header,
        );
        frame.render_widget(
            Paragraph::new(self.footer())
                .alignment(Alignment::Center)
                .style(Style::default().fg(theme.primary)),
            footer,
        );

        match &self.stage {
            Stage::Loading(message) => self.render_message(frame, body, message, theme.text),
            Stage::Failed(message) => self.render_message(frame, body, message, theme.error),
            Stage::Reading => {
                let Some(page) = self.pages.get(self.page).cloned() else {
                    return;
                };
                let (size, failed) = {
                    let states = self.states.lock().unwrap();
                    (states.sizes.get(&page.id).copied(), states.failed.get(&page.id).cloned())
                };
                match (size, failed) {
                    (Some(size), _) => {
                        let rect = fit_rect(body, Some(size));
                        ImageManager::render_image(&self.image_manager, &page, frame, rect, false);
                    }
                    (None, Some(error)) => {
                        let message = format!("Couldn't load this page: {error}. Press r to try again.");
                        self.render_message(frame, body, &message, theme.error);
                    }
                    (None, None) => self.render_message(frame, body, "Loading page...", theme.text),
                }
            }
            Stage::Closed => {}
        }
    }

    fn render_message(&self, frame: &mut Frame, area: Rect, message: &str, color: ratatui::style::Color) {
        let [_, middle, _] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Fill(1),
                Constraint::Length(3.max(message.lines().count() as u16 + 2)),
                Constraint::Fill(1),
            ])
            .areas(area);
        frame.render_widget(
            Paragraph::new(message.lines().map(|l| Line::from(l.to_string())).collect::<Vec<_>>())
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(color)),
            middle,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use std::sync::mpsc::Receiver;

    struct Harness {
        reader: MangaReader,
        commands: Receiver<Command>,
        images: Receiver<ImageJob>,
    }

    fn harness() -> Harness {
        let (app_sx, _app_rx) = channel();
        let mut reader = MangaReader::new(app_sx, "MangaScreen");
        let (command_tx, commands) = channel();
        let (image_tx, images) = channel();
        reader.commands = Some(command_tx);
        reader.images = Some(image_tx);
        Harness { reader, commands, images }
    }

    fn chapter(id: &str, number: f32) -> Chapter {
        Chapter {
            id: id.to_string(),
            number: Some(number),
            label: number.to_string(),
            title: String::new(),
            pages: 5,
        }
    }

    fn manga(read: u32, total: u32) -> Manga {
        Manga {
            id: 2,
            title: "Berserk".into(),
            num_chapters: total,
            my_list_status: Some(crate::mal::models::manga::MangaListStatus {
                status: "reading".into(),
                num_chapters_read: read,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn listed(chapters: Vec<Chapter>) -> Listing {
        Listing { chapters, ..Listing::default() }
    }

    fn official() -> Listing {
        let link = OfficialLink { label: "Official".into(), url: "https://example.com/x".into() };
        Listing { links: vec![link], ..Listing::default() }
    }

    #[test]
    fn with_nothing_to_read_the_official_links_are_offered() {
        let mut h = harness();
        h.reader.open_url = |_| Ok(());
        h.reader.open_with(&manga(0, 0), "Berserk".into(), vec![], "en".into(), false, false);
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Chapters { generation: g, listing: official() });
        assert!(matches!(&h.reader.stage, Stage::Failed(m) if m.contains("1. Official")));
        press(&mut h, KeyCode::Char('1'));
        assert_eq!(h.reader.note.as_deref(), Some("Opened Official"));
    }

    #[test]
    fn a_missing_next_chapter_is_pointed_out() {
        let mut h = harness();
        h.reader.open_with(&manga(5, 0), "Berserk".into(), vec![], "en".into(), false, false);
        let g = generation(&h);
        let listing = Listing { chapters: vec![chapter("c1", 1.0)], ..official() };
        h.reader.apply_update(ReaderUpdate::Chapters { generation: g, listing });
        assert!(h.reader.note.as_deref().is_some_and(|n| n.starts_with("Chapter 6 isn't")));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn press(h: &mut Harness, code: KeyCode) -> Option<ReaderEvent> {
        h.reader.handle_key_with(&Navigation::default(), key(code))
    }

    fn urls(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("http://pages/{i}.png")).collect()
    }

    fn generation(h: &Harness) -> u64 {
        h.reader.generation
    }

    fn queued_images(h: &Harness) -> Vec<String> {
        h.images.try_iter().map(|j| j.url).collect()
    }

    // opened, with chapters 1..=3 loaded and chapter `start` showing `pages` pages
    fn reading(read: u32, pages: usize) -> Harness {
        let mut h = harness();
        h.reader.open_with(&manga(read, 0), "Berserk".into(), vec!["Berserk".into()], "en".into(), false, false);
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Chapters {
            generation: g,
            listing: listed(vec![chapter("c1", 1.0), chapter("c2", 2.0), chapter("c3", 3.0)]),
        });
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Pages { generation: g, urls: urls(pages) });
        let _ = h.commands.try_iter().count();
        h
    }

    #[test]
    fn opening_searches_with_every_title_and_the_manga_id() {
        let mut h = harness();
        h.reader.open_with(&manga(0, 0), "Berserk".into(), vec!["Berserk".into(), "Berserk EN".into()], "es".into(), true, false);
        assert!(h.reader.is_open());
        assert!(matches!(h.reader.stage, Stage::Loading(_)));
        match h.commands.try_recv().unwrap() {
            Command::Find { titles, mal_id, language, nsfw, .. } => {
                assert_eq!((titles, mal_id, language.as_str(), nsfw), (vec!["Berserk".to_string(), "Berserk EN".to_string()], 2, "es", true));
            }
            _ => panic!("expected a search"),
        }
    }

    #[test]
    fn the_chapters_arriving_open_the_first_unread_one() {
        let mut h = harness();
        h.reader.open_with(&manga(1, 0), "Berserk".into(), vec![], "en".into(), false, false);
        let _ = h.commands.try_recv();
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Chapters {
            generation: g,
            listing: listed(vec![chapter("c1", 1.0), chapter("c2", 2.0), chapter("c3", 3.0)]),
        });
        match h.commands.try_recv().unwrap() {
            Command::Pages { chapter_id, .. } => assert_eq!(chapter_id, "c2", "chapter 1 is read, so chapter 2"),
            _ => panic!("expected the pages of a chapter"),
        }
        // everything read and starting over opens the first chapter
        let mut h = harness();
        h.reader.open_with(&manga(3, 3), "Berserk".into(), vec![], "en".into(), false, false);
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Chapters { generation: g, listing: listed(vec![chapter("c1", 1.0), chapter("c2", 2.0), chapter("c3", 3.0)]), });
        let _ = h.commands.try_recv();
        match h.commands.try_recv().unwrap() {
            Command::Pages { chapter_id, .. } => assert_eq!(chapter_id, "c1"),
            _ => panic!(),
        }
    }

    #[test]
    fn a_manga_with_no_chapters_says_so() {
        let mut h = harness();
        h.reader.open_with(&manga(0, 0), "Berserk".into(), vec![], "pt-br".into(), false, false);
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Chapters { generation: g, listing: listed(vec![]) });
        match &h.reader.stage {
            Stage::Failed(message) => assert!(message.contains("pt-br"), "{message}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn answers_to_old_requests_are_ignored() {
        let mut h = harness();
        h.reader.open_with(&manga(0, 0), "Berserk".into(), vec![], "en".into(), false, false);
        let stale = generation(&h);
        h.reader.close();
        h.reader.open_with(&manga(0, 0), "Berserk".into(), vec![], "en".into(), false, false);
        h.reader.apply_update(ReaderUpdate::Chapters { generation: stale, listing: listed(vec![chapter("c1", 1.0)]), });
        assert!(matches!(h.reader.stage, Stage::Loading(_)), "the old answer changed nothing");
        // and nothing arriving after closing reopens it
        let g = generation(&h);
        h.reader.close();
        h.reader.apply_update(ReaderUpdate::Failed { generation: g, message: "late".into() });
        assert!(!h.reader.is_open());
    }

    #[test]
    fn the_first_pages_are_requested_with_a_window_ahead() {
        let mut h = reading(0, 10);
        assert_eq!(queued_images(&h), urls(10)[0..=3].to_vec(), "the page and three after it");
        assert_eq!(h.reader.page, 0);
    }

    #[test]
    fn turning_pages_loads_ahead_and_frees_the_ones_left_behind() {
        let mut h = reading(0, 10);
        let _ = queued_images(&h);
        // page 2: page 4 joins the window, nothing is left behind yet
        press(&mut h, KeyCode::Right);
        press(&mut h, KeyCode::Right);
        assert_eq!(queued_images(&h), urls(10)[4..=5].to_vec());
        // by page 5 the window is 4..=8, so 0..=3 are freed
        for _ in 0..3 {
            press(&mut h, KeyCode::Right);
        }
        assert_eq!(h.reader.page, 5);
        let wanted: HashSet<usize> = h.reader.states.lock().unwrap().wanted.clone();
        let window: HashSet<usize> = h.reader.pages[4..=8].iter().map(|p| p.id).collect();
        assert_eq!(wanted, window);
        // going back reloads what was freed
        let _ = queued_images(&h);
        for _ in 0..5 {
            press(&mut h, KeyCode::Left);
        }
        assert_eq!(h.reader.page, 0);
        let mut reloaded = queued_images(&h);
        reloaded.sort();
        assert_eq!(reloaded, urls(10)[0..=3].to_vec());
    }

    #[test]
    fn reaching_the_last_page_reports_the_chapter_once() {
        let mut h = reading(0, 3);
        assert_eq!(press(&mut h, KeyCode::Right), None);
        assert_eq!(press(&mut h, KeyCode::Right), Some(ReaderEvent::MarkRead(1)), "chapter 1 is done on its last page");
        // flipping back and forth over the last page doesn't report it again
        press(&mut h, KeyCode::Left);
        assert_eq!(press(&mut h, KeyCode::Right), None);
    }

    #[test]
    fn a_one_page_chapter_is_reported_as_soon_as_it_opens() {
        let mut h = harness();
        h.reader.open_with(&manga(0, 0), "Berserk".into(), vec![], "en".into(), false, false);
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Chapters { generation: g, listing: listed(vec![chapter("c1", 1.0)]), });
        let g = generation(&h);
        assert_eq!(h.reader.apply_update(ReaderUpdate::Pages { generation: g, urls: urls(1) }), Some(ReaderEvent::MarkRead(1)));
    }

    #[test]
    fn past_the_last_page_the_next_chapter_opens() {
        let mut h = reading(0, 2);
        press(&mut h, KeyCode::Right); // last page
        press(&mut h, KeyCode::Right); // past it
        assert!(matches!(h.reader.stage, Stage::Loading(_)));
        match h.commands.try_iter().last().unwrap() {
            Command::Pages { chapter_id, .. } => assert_eq!(chapter_id, "c2"),
            _ => panic!(),
        }
        // its pages arrive: reading again, from the first page, reported when finished
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Pages { generation: g, urls: urls(4) });
        assert_eq!((h.reader.stage.clone(), h.reader.page, h.reader.chapter), (Stage::Reading, 0, 1));
    }

    #[test]
    fn at_the_end_of_the_last_chapter_it_says_so_and_stays() {
        let mut h = reading(2, 2); // chapter 3 of 3
        press(&mut h, KeyCode::Right);
        press(&mut h, KeyCode::Right);
        assert_eq!(h.reader.note.as_deref(), Some("That was the last chapter"));
        assert_eq!(h.reader.stage, Stage::Reading);
        assert_eq!(h.reader.page, 1);
        // any key clears the note
        press(&mut h, KeyCode::Left);
        assert_eq!(h.reader.note, None);
    }

    #[test]
    fn back_from_the_first_page_opens_the_previous_chapter_at_its_last_page() {
        let mut h = reading(1, 3); // chapter 2
        press(&mut h, KeyCode::Left);
        match h.commands.try_iter().last().unwrap() {
            Command::Pages { chapter_id, .. } => assert_eq!(chapter_id, "c1"),
            _ => panic!(),
        }
        let g = generation(&h);
        let reported = h.reader.apply_update(ReaderUpdate::Pages { generation: g, urls: urls(6) });
        assert_eq!(h.reader.page, 5, "the end of the previous chapter");
        assert_eq!(reported, Some(ReaderEvent::MarkRead(1)));
        // at the very first page of the first chapter there is nowhere to go
        let mut h = reading(0, 3);
        press(&mut h, KeyCode::Left);
        assert_eq!((h.reader.page, h.reader.chapter), (0, 0));
    }

    #[test]
    fn n_and_p_jump_between_chapters_and_stop_at_the_ends() {
        let mut h = reading(1, 4); // chapter 2
        press(&mut h, KeyCode::Char('n'));
        assert_eq!(h.reader.chapter, 2);
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Pages { generation: g, urls: urls(4) });
        press(&mut h, KeyCode::Char('n'));
        assert_eq!(h.reader.chapter, 2, "no chapter after the last");
        assert!(h.reader.note.is_some());
        press(&mut h, KeyCode::Char('p'));
        assert_eq!(h.reader.chapter, 1);
    }

    #[test]
    fn select_keys_turn_the_page_and_backspace_goes_back() {
        let mut h = reading(0, 6);
        press(&mut h, KeyCode::Enter);
        press(&mut h, KeyCode::Char(' '));
        assert_eq!(h.reader.page, 2);
        press(&mut h, KeyCode::Backspace);
        assert_eq!(h.reader.page, 1);
        press(&mut h, KeyCode::Char('j'));
        press(&mut h, KeyCode::Char('l'));
        assert_eq!(h.reader.page, 3, "j and l are down and right");
        press(&mut h, KeyCode::Char('h'));
        press(&mut h, KeyCode::Char('k'));
        assert_eq!(h.reader.page, 1);
    }

    #[test]
    fn the_close_keys_close_at_any_time_and_free_everything() {
        for code in [KeyCode::Esc, KeyCode::Char('q')] {
            let mut h = reading(0, 6);
            press(&mut h, code);
            assert!(!h.reader.is_open());
            assert!(h.reader.pages.is_empty() && h.reader.states.lock().unwrap().wanted.is_empty());
        }
        // while still loading, or after a failure, closing works and other keys do nothing
        let mut h = harness();
        h.reader.open_with(&manga(0, 0), "Berserk".into(), vec![], "en".into(), false, false);
        assert_eq!(press(&mut h, KeyCode::Right), None);
        assert!(h.reader.is_open());
        press(&mut h, KeyCode::Esc);
        assert!(!h.reader.is_open());
    }

    #[test]
    fn the_wheel_turns_pages() {
        let mut h = reading(0, 4);
        let scroll = |kind| MouseEvent { kind, column: 0, row: 0, modifiers: KeyModifiers::NONE };
        h.reader.handle_mouse(scroll(MouseEventKind::ScrollDown));
        h.reader.handle_mouse(scroll(MouseEventKind::ScrollDown));
        assert_eq!(h.reader.page, 2);
        h.reader.handle_mouse(scroll(MouseEventKind::ScrollUp));
        assert_eq!(h.reader.page, 1);
    }

    #[test]
    fn a_failed_page_can_be_asked_for_again() {
        let mut h = reading(0, 4);
        let _ = queued_images(&h);
        let id = h.reader.pages[0].id;
        h.reader.states.lock().unwrap().failed.insert(id, "timeout".into());
        press(&mut h, KeyCode::Char('r'));
        assert_eq!(queued_images(&h), vec!["http://pages/0.png".to_string()]);
        assert!(h.reader.states.lock().unwrap().failed.is_empty());
        // a page that didn't fail is left alone
        press(&mut h, KeyCode::Char('r'));
        assert!(queued_images(&h).is_empty());
    }

    #[test]
    fn page_ids_are_unique_across_chapters() {
        let mut h = reading(0, 3);
        let first: Vec<usize> = h.reader.pages.iter().map(|p| p.id).collect();
        press(&mut h, KeyCode::Char('n'));
        let g = generation(&h);
        h.reader.apply_update(ReaderUpdate::Pages { generation: g, urls: urls(3) });
        let second: Vec<usize> = h.reader.pages.iter().map(|p| p.id).collect();
        assert!(first.iter().all(|id| !second.contains(id)));
    }

    #[test]
    fn the_page_is_drawn_as_large_as_it_fits_and_centered() {
        let area = Rect::new(0, 1, 120, 38);
        // a tall page is limited by the height
        let r = fit_rect(area, Some((800, 1200)));
        assert_eq!(r.height, 38);
        assert!(r.width < 120 && r.x > 0 && r.right() <= 120, "{r:?}");
        assert_eq!(r.x, (120 - r.width) / 2, "centered");
        // a double-page spread is limited by the width
        let r = fit_rect(area, Some((2400, 1200)));
        assert_eq!(r.width, 120);
        assert!(r.height < 38 && r.y > 1);
        // a narrow terminal still gets a page
        let r = fit_rect(Rect::new(0, 0, 20, 10), Some((800, 1200)));
        assert!(r.width <= 20 && r.height <= 10 && r.width >= 1 && r.height >= 1);
        // unknown size uses the usual page shape; degenerate areas don't panic
        assert!(fit_rect(area, None).width > 1);
        assert_eq!(fit_rect(Rect::new(0, 0, 0, 0), None), Rect::new(0, 0, 0, 0));
    }
}
