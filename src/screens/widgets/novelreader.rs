// A reader for novels (light novels), from EPUB files in your own folder.
//
// All the work on files happens on a worker thread: finding the book, opening it, and turning
// one page of it into text. The screen only lays that text out to the terminal's width and
// draws it. Illustrations are decoded on another thread and shown as pictures, a few ahead of
// where you are.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{Sender, channel},
    },
};

use crate::{
    app::Event,
    config::{
        Config,
        navigation::{NavDirection, Navigation},
    },
    mal::models::manga::Manga,
    novel::{
        content::{Block, blocks_from_html},
        epub::{Epub, Package, TocEntry},
        layout::{Layout, Row, Style as RowStyle, layout},
        library::{self, Volume},
        progress::{self, Progress},
    },
    screens::{
        BackgroundUpdate,
        widgets::{
            help::key_name,
            mangareader::{PageStates, fit_rect},
        },
    },
    utils::imageManager::{HasDisplayableImage, ImageManager},
};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout as UiLayout, Rect},
    style::{Color, Modifier, Style, Stylize},
    symbols::border,
    text::{Line, Span},
    widgets::{Block as UiBlock, Borders, Clear, Paragraph, Wrap},
};

// a screen's height before the first one is drawn
const DEFAULT_HEIGHT: usize = 20;
// lines the mouse wheel moves
const WHEEL_LINES: usize = 3;
// how many screens ahead pictures are loaded
const SCREENS_AHEAD: usize = 3;
// reading again after the end of a book: a position this far in counts as "finished"
const FINISHED_FRACTION: f32 = 0.97;

static NEXT_IMAGE_ID: AtomicUsize = AtomicUsize::new(1);

/// What the worker thread reports. `generation` says which request it answers, so the answer
/// to something the reader has moved on from is thrown away.
#[derive(Debug, Clone)]
pub enum NovelUpdate {
    Opened {
        generation: u64,
        /// all the volumes found, the first time (when searching the library)
        volumes: Option<Vec<Volume>>,
        index: usize,
        title: String,
        toc: Vec<TocEntry>,
        spine_len: usize,
        resume: Option<Progress>,
    },
    Page { generation: u64, spine: usize, blocks: Vec<Block> },
    Failed { generation: u64, message: String },
}

/// What the reader asks the screen to do.
#[derive(Debug, Clone, PartialEq)]
pub enum NovelEvent {
    /// the end of a volume was reached: this many volumes are read now
    VolumeFinished(u32),
}

enum Command {
    Find { generation: u64, library: PathBuf, titles: Vec<String>, volumes_read: u32, restart: bool, progress_file: Option<PathBuf> },
    Open { generation: u64, path: PathBuf, index: usize, progress_file: Option<PathBuf> },
    Page { generation: u64, path: PathBuf, spine: usize },
}

struct ImageJob {
    id: usize,
    book: PathBuf,
    entry: String,
}

struct Picture {
    id: usize,
    entry: String,
}

impl HasDisplayableImage for Picture {
    fn get_displayable_image(&self) -> Option<(usize, String)> {
        Some((self.id, self.entry.clone()))
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Stage {
    Closed,
    Loading(String),
    Failed(String),
    Reading,
}

// ---------- the work done on the worker thread ----------

fn book_title(package: &Package, path: &Path) -> String {
    if package.metadata.title.is_empty() {
        path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    } else {
        package.metadata.title.clone()
    }
}

// the saved position, unless it is the end of the book: then reading starts again
fn saved_position(progress_file: &Option<PathBuf>, path: &Path, spine_len: usize) -> Option<Progress> {
    let file = progress_file.as_ref()?;
    let saved = progress::load_from(file, &path.to_string_lossy())?;
    let finished = saved.spine + 1 >= spine_len && saved.fraction >= FINISHED_FRACTION;
    (!finished && saved.spine < spine_len).then_some(saved)
}

fn open_book(
    generation: u64,
    path: &Path,
    index: usize,
    volumes: Option<Vec<Volume>>,
    progress_file: &Option<PathBuf>,
) -> Result<(NovelUpdate, Package), String> {
    let package = Epub::open(path).and_then(|mut e| e.package()).map_err(|e| format!("{}: {}", path.display(), e))?;
    let update = NovelUpdate::Opened {
        generation,
        volumes,
        index,
        title: book_title(&package, path),
        toc: package.toc.clone(),
        spine_len: package.spine.len(),
        resume: saved_position(progress_file, path, package.spine.len()),
    };
    Ok((update, package))
}

fn find_and_open(
    generation: u64,
    library_dir: &Path,
    titles: &[String],
    volumes_read: u32,
    restart: bool,
    progress_file: &Option<PathBuf>,
) -> Result<(NovelUpdate, Package), String> {
    if !library_dir.is_dir() {
        return Err(format!("The novel library folder doesn't exist: {}", library_dir.display()));
    }
    let all = library::scan(library_dir);
    let volumes = library::matching(&all, titles);
    if volumes.is_empty() {
        let name = titles.iter().find(|t| !t.trim().is_empty()).map(String::as_str).unwrap_or("this novel");
        return Err(format!(
            "Couldn't find \"{}\" in {} ({} EPUB books looked at). Books are matched by series name, from the book's own details or its title or folder name.",
            name,
            library_dir.display(),
            all.len()
        ));
    }
    let index = library::start_index(&volumes, volumes_read, restart);
    // starting over means starting at the beginning, not where the last read ended
    let progress_file = if restart { &None } else { progress_file };
    let path = volumes[index].path.clone();
    open_book(generation, &path, index, Some(volumes), progress_file)
}

fn load_page(cache: &mut Option<(PathBuf, Package)>, path: &Path, spine: usize) -> Result<Vec<Block>, String> {
    let mut epub = Epub::open(path).map_err(|e| e.to_string())?;
    if cache.as_ref().is_none_or(|(p, _)| p != path) {
        *cache = Some((path.to_path_buf(), epub.package().map_err(|e| e.to_string())?));
    }
    let package = &cache.as_ref().unwrap().1;
    let entry = package.spine.get(spine).ok_or_else(|| "That page is not in the book".to_string())?;
    let html = epub.read_text(entry).map_err(|e| e.to_string())?;
    Ok(blocks_from_html(&html, entry))
}

/// How far through the book, as a percentage. It never says 100 before the very end of the book.
fn percent(spine: usize, spine_len: usize, fraction: f32, at_end: bool) -> u32 {
    if at_end {
        return 100;
    }
    let whole = (spine as f32 + fraction.clamp(0.0, 1.0)) / spine_len.max(1) as f32;
    (whole * 100.0).round().clamp(0.0, 99.0) as u32
}

// ---------- the reader ----------

#[derive(Clone)]
pub struct NovelReader {
    stage: Stage,
    generation: u64,
    // the same number, for the worker thread to skip requests that are out of date
    current: Arc<AtomicU64>,

    novel_title: String,
    titles: Vec<String>,
    start: (u32, bool),
    volumes: Vec<Volume>,
    volume: usize,
    book_title: String,
    toc: Vec<TocEntry>,
    spine_len: usize,
    spine: usize,

    blocks: Vec<Block>,
    layout: Layout,
    layout_width: usize,
    width_setting: usize,
    height: usize,
    top: usize,

    // a position to go to when the page arrives, as a fraction of the page
    resume: Option<f32>,
    // moving forward or back through the book (for skipping empty pages)
    forward: bool,
    // arriving from the next page: land on the end of this one
    to_end: bool,
    finished: bool,
    // the volume's end was reached by paging past an empty last page
    finish_pending: bool,
    contents: Option<usize>,
    note: Option<String>,

    image_ids: Vec<usize>,
    progress_file: Option<PathBuf>,

    image_manager: Arc<Mutex<ImageManager>>,
    states: Arc<Mutex<PageStates>>,
    update_id: String,
    app_sx: Sender<Event>,
    commands: Option<Sender<Command>>,
    images: Option<Sender<ImageJob>>,
}

impl NovelReader {
    pub fn new(app_sx: Sender<Event>, update_id: &str) -> Self {
        Self {
            stage: Stage::Closed,
            generation: 0,
            current: Arc::new(AtomicU64::new(0)),
            novel_title: String::new(),
            titles: Vec::new(),
            start: (0, false),
            volumes: Vec::new(),
            volume: 0,
            book_title: String::new(),
            toc: Vec::new(),
            spine_len: 0,
            spine: 0,
            blocks: Vec::new(),
            layout: Layout::default(),
            layout_width: 0,
            width_setting: 80,
            height: DEFAULT_HEIGHT,
            top: 0,
            resume: None,
            forward: true,
            to_end: false,
            finished: false,
            finish_pending: false,
            contents: None,
            note: None,
            image_ids: Vec::new(),
            progress_file: None,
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

    /// Starts reading a novel: finds its volumes in the library folder and opens the first one
    /// that isn't read yet, where you left off.
    pub fn open(&mut self, manga: &Manga) {
        let config = Config::global();
        let mut titles = vec![manga.title.clone(), manga.alternative_titles.en.clone(), manga.alternative_titles.ja.clone()];
        titles.extend(manga.alternative_titles.synonyms.iter().cloned());
        self.open_with(manga, manga.display_title(), titles, config.novel_library(), config.novel_width(), Some(progress::file()));
    }

    fn open_with(
        &mut self,
        manga: &Manga,
        title: String,
        titles: Vec<String>,
        library_dir: Option<PathBuf>,
        width: usize,
        progress_file: Option<PathBuf>,
    ) {
        self.reset();
        let read = manga.my_list_status.as_ref().map(|s| s.num_volumes_read).unwrap_or(0);
        self.start = (read, manga.num_volumes > 0 && read >= manga.num_volumes);
        self.novel_title = title;
        self.titles = titles;
        self.width_setting = width;
        self.progress_file = progress_file;
        let Some(library_dir) = library_dir else {
            let config_file = Config::config_dir().join("config.toml");
            self.stage = Stage::Failed(format!(
                "To read novels, set novel_library in {} to the folder with your EPUB files.",
                config_file.display()
            ));
            return;
        };
        self.start_threads();
        let generation = self.new_generation();
        self.stage = Stage::Loading(format!("Looking for {} in your library...", self.novel_title));
        self.send(Command::Find {
            generation,
            library: library_dir,
            titles: self.titles.clone(),
            volumes_read: self.start.0,
            restart: self.start.1,
            progress_file: self.progress_file.clone(),
        });
    }

    pub fn close(&mut self) {
        self.save_position();
        self.new_generation(); // whatever is still on its way is not wanted any more
        self.reset();
        self.stage = Stage::Closed;
    }

    // forgets the book that was open
    fn reset(&mut self) {
        self.reset_images();
        self.volumes.clear();
        self.volume = 0;
        self.book_title.clear();
        self.toc.clear();
        self.spine_len = 0;
        self.spine = 0;
        self.blocks.clear();
        self.layout = Layout::default();
        self.layout_width = 0;
        self.top = 0;
        self.resume = None;
        self.forward = true;
        self.to_end = false;
        self.finished = false;
        self.finish_pending = false;
        self.contents = None;
        self.note = None;
        self.stage = Stage::Loading(String::new());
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

    // ---------- the worker threads ----------

    // started on first use, so nothing runs for someone who never reads a novel
    fn start_threads(&mut self) {
        if self.commands.is_some() {
            return;
        }
        ImageManager::init_with_threads(&self.image_manager, self.app_sx.clone());
        let (commands, command_rx) = channel::<Command>();
        let (images, image_rx) = channel::<ImageJob>();
        self.commands = Some(commands);
        self.images = Some(images);

        {
            let (app_sx, update_id, current) = (self.app_sx.clone(), self.update_id.clone(), self.current.clone());
            std::thread::spawn(move || {
                let mut cache: Option<(PathBuf, Package)> = None;
                while let Ok(command) = command_rx.recv() {
                    let generation = match &command {
                        Command::Find { generation, .. } | Command::Open { generation, .. } | Command::Page { generation, .. } => *generation,
                    };
                    if current.load(Ordering::SeqCst) != generation {
                        continue;
                    }
                    let update = match command {
                        Command::Find { generation, library, titles, volumes_read, restart, progress_file } => {
                            match find_and_open(generation, &library, &titles, volumes_read, restart, &progress_file) {
                                Ok((update, package)) => {
                                    if let NovelUpdate::Opened { volumes: Some(v), index, .. } = &update {
                                        cache = Some((v[*index].path.clone(), package));
                                    }
                                    update
                                }
                                Err(message) => NovelUpdate::Failed { generation, message },
                            }
                        }
                        Command::Open { generation, path, index, progress_file } => {
                            match open_book(generation, &path, index, None, &progress_file) {
                                Ok((update, package)) => {
                                    cache = Some((path, package));
                                    update
                                }
                                Err(message) => NovelUpdate::Failed { generation, message },
                            }
                        }
                        Command::Page { generation, path, spine } => match load_page(&mut cache, &path, spine) {
                            Ok(blocks) => NovelUpdate::Page { generation, spine, blocks },
                            Err(message) => NovelUpdate::Failed { generation, message },
                        },
                    };
                    let update = BackgroundUpdate::new(update_id.clone()).set("novel", update);
                    app_sx.send(Event::BackgroundNotice(update)).ok();
                }
            });
        }

        {
            let (app_sx, states, manager) = (self.app_sx.clone(), self.states.clone(), self.image_manager.clone());
            std::thread::spawn(move || {
                while let Ok(job) = image_rx.recv() {
                    if !states.lock().unwrap().wanted.contains(&job.id) {
                        continue; // paged past it before its turn came
                    }
                    let result = Epub::open(&job.book)
                        .and_then(|mut e| e.read(&job.entry))
                        .map_err(|e| e.to_string())
                        .and_then(|bytes| image::load_from_memory(&bytes).map_err(|e| format!("can't read the picture: {e}")));
                    match result {
                        Ok(decoded) => {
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

    // ---------- pictures ----------

    fn reset_images(&mut self) {
        let mut states = self.states.lock().unwrap();
        for id in &self.image_ids {
            ImageManager::forget(&self.image_manager, *id);
        }
        *states = PageStates::default();
        drop(states);
        self.image_ids.clear();
    }

    // loads the pictures of this screen and the next few, and frees the others
    fn update_images(&mut self) {
        let mut wanted_images: Vec<usize> = Vec::new();
        let mut start = self.top;
        for _ in 0..SCREENS_AHEAD {
            let end = self.layout.page_end(start, self.height);
            for row in start..end {
                if let Some(Row::Image(i)) = self.layout.rows.get(row) {
                    wanted_images.push(*i);
                }
            }
            let next = self.layout.next_top(start, self.height);
            if next == start {
                break;
            }
            start = next;
        }
        let wanted: std::collections::HashSet<usize> =
            wanted_images.iter().filter_map(|i| self.image_ids.get(*i).copied()).collect();

        let mut states = self.states.lock().unwrap();
        let before = std::mem::replace(&mut states.wanted, wanted.clone());
        for id in before.difference(&wanted) {
            ImageManager::forget(&self.image_manager, *id);
            states.sizes.remove(id);
            states.failed.remove(id);
        }
        let (Some(images), Some(volume)) = (&self.images, self.volumes.get(self.volume)) else {
            return;
        };
        for index in wanted_images {
            let Some(id) = self.image_ids.get(index).copied() else { continue };
            if before.contains(&id) {
                continue;
            }
            images.send(ImageJob { id, book: volume.path.clone(), entry: self.layout.images[index].path.clone() }).ok();
        }
    }

    // ---------- moving through the book ----------

    fn request_page(&mut self, spine: usize, forward: bool, to_end: bool) {
        self.spine = spine;
        self.forward = forward;
        self.to_end = to_end;
        self.reset_images();
        self.blocks.clear();
        self.layout = Layout::default();
        self.top = 0;
        self.contents = None;
        self.stage = Stage::Loading("Loading...".to_string());
        let generation = self.new_generation();
        if let Some(volume) = self.volumes.get(self.volume) {
            let command = Command::Page { generation, path: volume.path.clone(), spine };
            self.send(command);
        }
    }

    fn open_volume(&mut self, index: usize) {
        self.save_position();
        self.reset_images();
        self.blocks.clear();
        self.layout = Layout::default();
        self.contents = None;
        self.finished = false;
        self.finish_pending = false;
        self.volume = index;
        let generation = self.new_generation();
        self.stage = Stage::Loading(format!("Opening volume {}...", index + 1));
        let command = Command::Open {
            generation,
            path: self.volumes[index].path.clone(),
            index,
            progress_file: self.progress_file.clone(),
        };
        self.send(command);
    }

    // the last screen of the last page of the book is in view
    fn at_book_end(&self) -> bool {
        self.spine + 1 == self.spine_len && self.layout.at_end(self.top, self.height)
    }

    fn volume_number(&self) -> u32 {
        library::volume_number(&self.volumes, self.volume)
    }

    fn save_position(&self) {
        if self.stage != Stage::Reading {
            return;
        }
        let (Some(file), Some(volume)) = (&self.progress_file, self.volumes.get(self.volume)) else {
            return;
        };
        // the end of the book is saved as the very end, however short the last page is
        let fraction = if self.at_book_end() { 1.0 } else { self.layout.fraction(self.top) };
        let progress = Progress { spine: self.spine, fraction };
        progress::save_to(file, &volume.path.to_string_lossy(), progress).ok();
    }

    // after the position changed: load what is needed, remember the place, and notice the end
    fn after_move(&mut self) -> Option<NovelEvent> {
        self.update_images();
        self.save_position();
        if !self.finished && self.at_book_end() {
            self.finished = true;
            return Some(NovelEvent::VolumeFinished(self.volume_number()));
        }
        None
    }

    fn arrived(&mut self, blocks: Vec<Block>) -> Option<NovelEvent> {
        let width = if self.layout_width > 0 { self.layout_width } else { self.width_setting };
        self.layout = layout(&blocks, width);
        self.layout_width = width;
        self.blocks = blocks;
        // pictures are named by their position on the page
        self.image_ids = self.layout.images.iter().map(|_| NEXT_IMAGE_ID.fetch_add(1, Ordering::SeqCst)).collect();
        let resume = self.resume.take();
        let to_end = std::mem::take(&mut self.to_end);
        if self.layout.is_empty() {
            return self.skip_empty_page();
        }
        self.stage = Stage::Reading;
        self.top = if to_end {
            self.layout.last_top(self.height)
        } else if let Some(fraction) = resume {
            self.layout.top_for_fraction(fraction)
        } else {
            0
        };
        let mut event = self.after_move();
        if std::mem::take(&mut self.finish_pending) && !self.finished {
            self.finished = true;
            event = Some(NovelEvent::VolumeFinished(self.volume_number()));
        }
        event
    }

    // a page with nothing to show (a hidden contents page, a blank): go on in the same direction
    fn skip_empty_page(&mut self) -> Option<NovelEvent> {
        if self.forward && self.spine + 1 < self.spine_len {
            self.request_page(self.spine + 1, true, false);
        } else if !self.forward && self.spine > 0 {
            self.request_page(self.spine - 1, false, true);
        } else if self.forward && self.spine > 0 {
            // empty pages at the very end: the book ended on the page before them
            self.finish_pending = true;
            self.request_page(self.spine - 1, false, true);
        } else {
            self.stage = Stage::Failed("There is nothing to read here.".to_string());
        }
        None
    }

    pub fn apply_update(&mut self, update: NovelUpdate) -> Option<NovelEvent> {
        let generation = match &update {
            NovelUpdate::Opened { generation, .. } | NovelUpdate::Page { generation, .. } | NovelUpdate::Failed { generation, .. } => *generation,
        };
        if self.stage == Stage::Closed || generation != self.generation {
            return None; // an answer to something that is no longer wanted
        }
        match update {
            NovelUpdate::Failed { message, .. } => {
                self.stage = Stage::Failed(message);
                None
            }
            NovelUpdate::Opened { volumes, index, title, toc, spine_len, resume, .. } => {
                if let Some(volumes) = volumes {
                    self.volumes = volumes;
                }
                self.volume = index;
                self.book_title = title;
                self.toc = toc;
                self.spine_len = spine_len;
                self.finished = false;
                let (spine, fraction) = match resume {
                    Some(p) => (p.spine.min(spine_len.saturating_sub(1)), Some(p.fraction)),
                    None => (0, None),
                };
                self.request_page(spine, true, false);
                self.resume = fraction;
                None
            }
            NovelUpdate::Page { spine, blocks, .. } => {
                if spine != self.spine {
                    return None;
                }
                self.arrived(blocks)
            }
        }
    }

    fn next_page(&mut self) -> Option<NovelEvent> {
        if !self.layout.at_end(self.top, self.height) {
            self.top = self.layout.next_top(self.top, self.height);
            return self.after_move();
        }
        // past the end of this page of the book
        if self.spine + 1 < self.spine_len {
            self.request_page(self.spine + 1, true, false);
        } else {
            self.note = Some(if self.volume + 1 < self.volumes.len() {
                "End of the volume. Press ] for the next one.".to_string()
            } else {
                "End of the book".to_string()
            });
        }
        None
    }

    fn previous_page(&mut self) -> Option<NovelEvent> {
        if self.top > 0 {
            self.top = self.layout.prev_top(self.top, self.height);
            return self.after_move();
        }
        if self.spine > 0 {
            self.request_page(self.spine - 1, false, true);
        }
        None
    }

    fn scroll(&mut self, lines: usize, down: bool) -> Option<NovelEvent> {
        for _ in 0..lines {
            self.top = if down {
                self.layout.scroll_down(self.top, self.height)
            } else {
                self.layout.scroll_up(self.top)
            };
        }
        self.after_move()
    }

    // the pages that start a chapter, from the table of contents (or every page without one)
    fn chapter_starts(&self) -> Vec<usize> {
        if self.toc.is_empty() {
            (0..self.spine_len).collect()
        } else {
            let mut starts: Vec<usize> = self.toc.iter().map(|t| t.spine_index).collect();
            starts.sort_unstable();
            starts.dedup();
            starts
        }
    }

    fn next_chapter(&mut self) -> Option<NovelEvent> {
        match self.chapter_starts().into_iter().find(|&s| s > self.spine) {
            Some(spine) => self.request_page(spine, true, false),
            None => self.note = Some("That was the last chapter".to_string()),
        }
        None
    }

    fn previous_chapter(&mut self) -> Option<NovelEvent> {
        match self.chapter_starts().into_iter().filter(|&s| s < self.spine).max() {
            Some(spine) => self.request_page(spine, true, false),
            None if self.top > 0 => {
                self.top = 0;
                return self.after_move();
            }
            None => self.note = Some("That was the first chapter".to_string()),
        }
        None
    }

    fn next_volume(&mut self) -> Option<NovelEvent> {
        if self.volume + 1 < self.volumes.len() {
            self.open_volume(self.volume + 1);
        } else {
            self.note = Some("That's the last volume in your library".to_string());
        }
        None
    }

    fn previous_volume(&mut self) -> Option<NovelEvent> {
        if self.volume > 0 {
            self.open_volume(self.volume - 1);
        } else {
            self.note = Some("That's the first volume in your library".to_string());
        }
        None
    }

    // ---------- the contents list ----------

    fn contents_items(&self) -> Vec<TocEntry> {
        if self.toc.is_empty() {
            (0..self.spine_len)
                .map(|i| TocEntry { title: format!("Section {}", i + 1), spine_index: i, depth: 0 })
                .collect()
        } else {
            self.toc.clone()
        }
    }

    fn open_contents(&mut self) {
        let items = self.contents_items();
        if items.is_empty() {
            return;
        }
        let here = items.iter().rposition(|t| t.spine_index <= self.spine).unwrap_or(0);
        self.contents = Some(here);
    }

    fn contents_key(&mut self, nav: &Navigation, key_event: KeyEvent, cursor: usize) -> Option<NovelEvent> {
        let items = self.contents_items();
        if nav.is_close(&key_event.code) || key_event.code == KeyCode::Char('t') {
            self.contents = None;
            return None;
        }
        let last = items.len().saturating_sub(1);
        if nav.is_select(&key_event.code) {
            if let Some(item) = items.get(cursor) {
                let spine = item.spine_index;
                self.request_page(spine, true, false);
            }
            return None;
        }
        let moved = match key_event.code {
            KeyCode::PageDown => (cursor + 10).min(last),
            KeyCode::PageUp => cursor.saturating_sub(10),
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ => match nav.get_direction(&key_event.code) {
                NavDirection::Down | NavDirection::Right => (cursor + 1).min(last),
                NavDirection::Up | NavDirection::Left => cursor.saturating_sub(1),
                _ => cursor,
            },
        };
        self.contents = Some(moved);
        None
    }

    // ---------- input ----------

    pub fn handle_keyboard(&mut self, key_event: KeyEvent) -> Option<NovelEvent> {
        self.handle_key_with(&Config::global().navigation, key_event)
    }

    fn handle_key_with(&mut self, nav: &Navigation, key_event: KeyEvent) -> Option<NovelEvent> {
        if !self.is_open() {
            return None;
        }
        self.note = None;
        if let Some(cursor) = self.contents {
            return self.contents_key(nav, key_event, cursor);
        }
        if nav.is_close(&key_event.code) {
            self.close();
            return None;
        }
        if self.stage != Stage::Reading {
            return None; // still loading, or failed: closing is all that can be done
        }
        match key_event.code {
            KeyCode::Char('n') => return self.next_chapter(),
            KeyCode::Char('p') => return self.previous_chapter(),
            KeyCode::Char(']') => return self.next_volume(),
            KeyCode::Char('[') => return self.previous_volume(),
            KeyCode::Char('t') => {
                self.open_contents();
                return None;
            }
            KeyCode::PageDown => return self.next_page(),
            KeyCode::PageUp | KeyCode::Backspace => return self.previous_page(),
            _ => {}
        }
        if nav.is_select(&key_event.code) {
            return self.next_page();
        }
        match nav.get_direction(&key_event.code) {
            NavDirection::Right => self.next_page(),
            NavDirection::Left => self.previous_page(),
            NavDirection::Down => self.scroll(1, true),
            NavDirection::Up => self.scroll(1, false),
            _ => None,
        }
    }

    pub fn handle_mouse(&mut self, mouse_event: MouseEvent) -> Option<NovelEvent> {
        if self.stage != Stage::Reading || self.contents.is_some() {
            return None;
        }
        match mouse_event.kind {
            MouseEventKind::ScrollDown => self.scroll(WHEEL_LINES, true),
            MouseEventKind::ScrollUp => self.scroll(WHEEL_LINES, false),
            _ => None,
        }
    }

    // ---------- drawing ----------

    fn chapter_title(&self) -> Option<&str> {
        self.toc.iter().rfind(|t| t.spine_index <= self.spine).map(|t| t.title.as_str())
    }

    fn header(&self) -> String {
        if self.stage != Stage::Reading {
            return self.novel_title.clone();
        }
        let percent = percent(self.spine, self.spine_len, self.layout.fraction(self.top), self.at_book_end());
        let mut parts = vec![self.novel_title.clone()];
        if !self.book_title.is_empty() && self.book_title != self.novel_title {
            parts.push(self.book_title.clone());
        }
        if let Some(chapter) = self.chapter_title() {
            parts.push(chapter.to_string());
        }
        parts.push(format!("{percent}%"));
        parts.join(" · ")
    }

    fn footer(&self) -> String {
        if let Some(note) = &self.note {
            return note.clone();
        }
        let close = Config::global().navigation.close.first().map(key_name).unwrap_or_default();
        match self.stage {
            Stage::Reading => format!("←/→ page · ↑/↓ line · n/p chapter · [/] volume · t contents · {close} close"),
            _ => format!("{close} close"),
        }
    }

    // fits the page to the width and height it is drawn at, keeping the place in the text
    fn ensure_layout(&mut self, width: usize, height: usize) {
        self.height = height.max(1);
        if width != self.layout_width && !self.blocks.is_empty() {
            let place = self.layout.fraction(self.top);
            self.layout = layout(&self.blocks, width);
            self.top = self.layout.top_for_fraction(place);
            self.layout_width = width;
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        if !self.is_open() {
            return;
        }
        let theme = &Config::global().theme;
        let area = frame.area();
        frame.render_widget(Clear, area);

        let [header, body, footer] = UiLayout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Fill(1), Constraint::Length(1)])
            .areas(area);
        frame.render_widget(
            Paragraph::new(self.header()).alignment(Alignment::Center).style(Style::default().fg(theme.secondary).bold()),
            header,
        );
        frame.render_widget(
            Paragraph::new(self.footer()).alignment(Alignment::Center).style(Style::default().fg(theme.primary)),
            footer,
        );

        match self.stage.clone() {
            Stage::Loading(message) => self.render_message(frame, body, &message, theme.text),
            Stage::Failed(message) => self.render_message(frame, body, &message, theme.error),
            Stage::Reading => self.render_page(frame, body),
            Stage::Closed => {}
        }
        if let Some(cursor) = self.contents {
            self.render_contents(frame, area, cursor);
        }
    }

    fn render_message(&self, frame: &mut Frame, area: Rect, message: &str, color: Color) {
        let [_, middle, _] = UiLayout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Fill(1), Constraint::Length(4), Constraint::Fill(1)])
            .areas(area);
        let inner = Rect::new(middle.x + 2, middle.y, middle.width.saturating_sub(4), middle.height);
        frame.render_widget(
            Paragraph::new(message.to_string())
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .style(Style::default().fg(color)),
            inner,
        );
    }

    fn render_page(&mut self, frame: &mut Frame, body: Rect) {
        let theme = &Config::global().theme;
        let width = self.width_setting.min(body.width.saturating_sub(2) as usize).max(20);
        self.ensure_layout(width, body.height as usize);
        if self.layout.is_empty() {
            return self.render_message(frame, body, "There is nothing to read here.", theme.text);
        }
        let end = self.layout.page_end(self.top, self.height);

        if let Some(Row::Image(index)) = self.layout.rows.get(self.top) {
            let id = self.image_ids.get(*index).copied().unwrap_or(0);
            let (size, failed) = {
                let states = self.states.lock().unwrap();
                (states.sizes.get(&id).copied(), states.failed.get(&id).cloned())
            };
            match (size, failed) {
                (Some(size), _) => {
                    let picture = Picture { id, entry: self.layout.images[*index].path.clone() };
                    ImageManager::render_image(&self.image_manager, &picture, frame, fit_rect(body, Some(size)), false);
                }
                (None, Some(error)) => {
                    let message = format!("Couldn't show this picture: {error}");
                    self.render_message(frame, body, &message, theme.error);
                }
                (None, None) => self.render_message(frame, body, "Loading picture...", theme.text),
            }
            return;
        }

        let lines: Vec<Line> = self.layout.rows[self.top..end]
            .iter()
            .map(|row| match row {
                Row::Text { text, style } => {
                    let span = match style {
                        RowStyle::Heading => Span::styled(text.clone(), Style::default().fg(theme.secondary).add_modifier(Modifier::BOLD)),
                        RowStyle::Quote => Span::styled(text.clone(), Style::default().fg(theme.text).add_modifier(Modifier::ITALIC)),
                        RowStyle::Center => Span::styled(text.clone(), Style::default().fg(theme.primary)),
                        RowStyle::Normal => Span::styled(text.clone(), Style::default().fg(theme.text)),
                    };
                    let line = Line::from(span);
                    if matches!(style, RowStyle::Heading | RowStyle::Center) { line.alignment(Alignment::Center) } else { line }
                }
                _ => Line::from(""),
            })
            .collect();
        let column_width = (self.layout_width as u16).min(body.width);
        let column = Rect::new(body.x + (body.width - column_width) / 2, body.y, column_width, body.height);
        frame.render_widget(Paragraph::new(lines), column);
    }

    fn render_contents(&self, frame: &mut Frame, area: Rect, cursor: usize) {
        let theme = &Config::global().theme;
        let items = self.contents_items();
        let width = area.width.saturating_sub(4).min(70);
        let height = ((items.len() + 2) as u16).min(area.height.saturating_sub(4)).max(3);
        let popup = Rect::new(area.x + (area.width.saturating_sub(width)) / 2, area.y + (area.height.saturating_sub(height)) / 2, width, height);
        frame.render_widget(Clear, popup);
        let block = UiBlock::default()
            .borders(Borders::ALL)
            .border_set(border::ROUNDED)
            .title("Contents")
            .border_style(Style::default().fg(theme.primary));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        let visible = inner.height as usize;
        let offset = cursor.saturating_sub(visible / 2).min(items.len().saturating_sub(visible));
        let lines: Vec<Line> = items
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible)
            .map(|(i, item)| {
                let indent = "  ".repeat(item.depth.min(4));
                let text: String = format!("{indent}{}", item.title).chars().take(inner.width.saturating_sub(3) as usize).collect();
                if i == cursor {
                    Line::from(Span::styled(format!("▸ {text}"), Style::default().fg(theme.highlight).bold()))
                } else {
                    Line::from(Span::styled(format!("  {text}"), Style::default().fg(theme.text)))
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::novel::testing::*;
    use crossterm::event::KeyModifiers;
    use std::sync::mpsc::Receiver;

    struct Harness {
        reader: NovelReader,
        commands: Receiver<Command>,
        images: Receiver<ImageJob>,
    }

    fn harness() -> Harness {
        let (app_sx, _app_rx) = channel();
        let mut reader = NovelReader::new(app_sx, "MangaScreen");
        let (command_tx, commands) = channel();
        let (image_tx, images) = channel();
        reader.commands = Some(command_tx);
        reader.images = Some(image_tx);
        Harness { reader, commands, images }
    }

    fn novel(volumes_read: u32, total: u32) -> Manga {
        Manga {
            id: 15,
            title: "Light Novel".into(),
            num_volumes: total,
            media_type: "light_novel".into(),
            my_list_status: Some(crate::mal::models::manga::MangaListStatus {
                status: "reading".into(),
                num_volumes_read: volumes_read,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn volume(n: f32) -> Volume {
        Volume {
            path: PathBuf::from(format!("/books/v{n}.epub")),
            title: format!("Light Novel {n}"),
            series: "Light Novel".into(),
            volume: Some(n),
            folder: String::new(),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn press(h: &mut Harness, code: KeyCode) -> Option<NovelEvent> {
        h.reader.handle_key_with(&Navigation::default(), key(code))
    }

    fn generation(h: &Harness) -> u64 {
        h.reader.generation
    }

    fn toc(entries: &[(&str, usize)]) -> Vec<TocEntry> {
        entries.iter().map(|(t, s)| TocEntry { title: t.to_string(), spine_index: *s, depth: 0 }).collect()
    }

    // ten short paragraphs: with a screen height of 4 that is several screens
    fn text_blocks(n: usize) -> Vec<Block> {
        (0..n).map(|i| Block::Paragraph(format!("paragraph {i}"))).collect()
    }

    fn pending(h: &Harness) -> Vec<String> {
        h.commands
            .try_iter()
            .map(|c| match c {
                Command::Find { .. } => "find".to_string(),
                Command::Open { index, .. } => format!("open {index}"),
                Command::Page { spine, .. } => format!("page {spine}"),
            })
            .collect()
    }

    // open with a book of `spine_len` pages: volumes 1..=3, volume `index` open, page 0 shown
    fn reading(index: usize, spine_len: usize, blocks: Vec<Block>) -> Harness {
        let mut h = harness();
        h.reader.open_with(&novel(index as u32, 3), "Light Novel".into(), vec!["Light Novel".into()], Some(PathBuf::from("/books")), 40, None);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Opened {
            generation: g,
            volumes: Some(vec![volume(1.0), volume(2.0), volume(3.0)]),
            index,
            title: format!("Volume {}", index + 1),
            toc: toc(&[("Chapter 1", 0), ("Chapter 2", 2), ("Chapter 3", 4)]),
            spine_len,
            resume: None,
        });
        let g = generation(&h);
        h.reader.height = 4;
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks });
        let _ = pending(&h);
        h
    }

    #[test]
    fn opening_without_a_library_folder_explains_what_to_set() {
        let mut h = harness();
        h.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], None, 80, None);
        match &h.reader.stage {
            Stage::Failed(message) => assert!(message.contains("novel_library") && message.contains("config.toml"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert!(pending(&h).is_empty(), "nothing was started");
        press(&mut h, KeyCode::Esc);
        assert!(!h.reader.is_open());
    }

    #[test]
    fn opening_searches_the_library_with_every_title_and_what_is_read() {
        let mut h = harness();
        h.reader.open_with(&novel(2, 5), "Light Novel".into(), vec!["Light Novel".into(), "ライトノベル".into()], Some(PathBuf::from("/books")), 80, None);
        assert!(matches!(h.reader.stage, Stage::Loading(_)));
        match h.commands.try_recv().unwrap() {
            Command::Find { library, titles, volumes_read, restart, .. } => {
                assert_eq!((library, titles.len(), volumes_read, restart), (PathBuf::from("/books"), 2, 2, false));
            }
            _ => panic!("expected a search"),
        }
        // everything read: starting over
        let mut h = harness();
        h.reader.open_with(&novel(5, 5), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 80, None);
        assert!(matches!(h.commands.try_recv().unwrap(), Command::Find { restart: true, .. }));
    }

    #[test]
    fn once_the_book_is_open_its_first_page_is_asked_for() {
        let mut h = harness();
        h.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 80, None);
        let _ = pending(&h);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Opened {
            generation: g, volumes: Some(vec![volume(1.0)]), index: 0, title: "V1".into(), toc: vec![], spine_len: 3, resume: None,
        });
        assert_eq!(pending(&h), ["page 0"]);
        // with a saved position it asks for that page instead
        let mut h = harness();
        h.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 80, None);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Opened {
            generation: g, volumes: Some(vec![volume(1.0)]), index: 0, title: "V1".into(), toc: vec![], spine_len: 3,
            resume: Some(Progress { spine: 2, fraction: 0.5 }),
        });
        let _ = h.commands.try_recv(); // the search
        assert_eq!(h.reader.spine, 2);
        assert_eq!(h.reader.resume, Some(0.5));
    }

    #[test]
    fn failures_and_stale_answers() {
        let mut h = harness();
        h.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 80, None);
        let stale = generation(&h);
        h.reader.close();
        h.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 80, None);
        h.reader.apply_update(NovelUpdate::Failed { generation: stale, message: "old".into() });
        assert!(matches!(h.reader.stage, Stage::Loading(_)), "an old answer changes nothing");
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Failed { generation: g, message: "No EPUB found".into() });
        assert_eq!(h.reader.stage, Stage::Failed("No EPUB found".into()));
        // nothing arriving after closing reopens it
        h.reader.close();
        h.reader.apply_update(NovelUpdate::Failed { generation: generation(&h), message: "late".into() });
        assert!(!h.reader.is_open());
    }

    #[test]
    fn pages_turn_by_screens_and_a_screen_is_the_height_of_the_terminal() {
        let mut h = reading(0, 3, text_blocks(10));
        // 10 paragraphs with blank lines between: 19 rows, 4 rows to a screen
        assert_eq!((h.reader.stage.clone(), h.reader.top), (Stage::Reading, 0));
        press(&mut h, KeyCode::Right);
        let second = h.reader.top;
        assert!(second > 0 && second <= 4, "{second}");
        press(&mut h, KeyCode::Char(' '));
        assert!(h.reader.top > second);
        press(&mut h, KeyCode::Left);
        assert_eq!(h.reader.top, second);
        press(&mut h, KeyCode::Backspace);
        assert_eq!(h.reader.top, 0);
        press(&mut h, KeyCode::Down);
        assert_eq!(h.reader.top, 1, "down is one line");
        press(&mut h, KeyCode::Char('k'));
        assert_eq!(h.reader.top, 0);
    }

    #[test]
    fn the_end_of_a_page_leads_to_the_next_and_back_to_the_previous_at_its_end() {
        let mut h = reading(0, 3, text_blocks(2));
        press(&mut h, KeyCode::Right); // the page is one screen: this is past it
        assert_eq!(pending(&h), ["page 1"]);
        assert!(matches!(h.reader.stage, Stage::Loading(_)));
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 1, blocks: text_blocks(12) });
        assert_eq!((h.reader.spine, h.reader.top), (1, 0));
        // going back from the first screen of page 1 lands on the end of page 0
        press(&mut h, KeyCode::Left);
        assert_eq!(pending(&h), ["page 0"]);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: text_blocks(12) });
        assert_eq!(h.reader.spine, 0);
        assert!(h.reader.layout.at_end(h.reader.top, h.reader.height), "at the end of the page");
        // at the very start of the book there is nowhere further back
        let mut h = reading(0, 3, text_blocks(2));
        press(&mut h, KeyCode::Left);
        assert!(pending(&h).is_empty());
    }

    #[test]
    fn the_last_screen_of_the_last_page_finishes_the_volume_once() {
        let mut h = reading(1, 1, text_blocks(2)); // volume 2, a book of one page
        // already at the end when it opened: reported then
        assert!(h.reader.finished, "the one short page ends the book");
        assert_eq!(press(&mut h, KeyCode::Right), None, "and not reported again");
        assert_eq!(h.reader.note.as_deref(), Some("End of the volume. Press ] for the next one."));
        // the report names the volume (2 here, from its number)
        let mut h = harness();
        h.reader.open_with(&novel(1, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 40, None);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Opened { generation: g, volumes: Some(vec![volume(1.0), volume(2.0)]), index: 1, title: "V2".into(), toc: vec![], spine_len: 1, resume: None });
        let g = generation(&h);
        assert_eq!(h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: text_blocks(2) }), Some(NovelEvent::VolumeFinished(2)));
    }

    #[test]
    fn a_long_last_page_finishes_only_when_its_end_is_in_view() {
        let mut h = reading(0, 1, text_blocks(10));
        assert!(!h.reader.finished);
        let mut finished = None;
        for _ in 0..10 {
            finished = finished.or(press(&mut h, KeyCode::Right));
        }
        assert_eq!(finished, Some(NovelEvent::VolumeFinished(1)));
    }

    #[test]
    fn the_end_of_the_book_says_so_and_points_to_the_next_volume() {
        let mut h = reading(2, 1, text_blocks(2)); // the last volume
        press(&mut h, KeyCode::Right);
        assert_eq!(h.reader.note.as_deref(), Some("End of the book"));
        assert_eq!(h.reader.stage, Stage::Reading);
        press(&mut h, KeyCode::Left);
        assert_eq!(h.reader.note, None, "any key clears the note");
    }

    #[test]
    fn empty_pages_are_skipped_in_the_direction_of_travel() {
        let mut h = reading(0, 4, text_blocks(2));
        press(&mut h, KeyCode::Right);
        let _ = pending(&h);
        let g = generation(&h);
        // page 1 is empty (a hidden contents page): page 2 is asked for
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 1, blocks: vec![] });
        assert_eq!(pending(&h), ["page 2"]);
        // going back over an empty page asks for the one before it, to land on its end
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 2, blocks: text_blocks(2) });
        press(&mut h, KeyCode::Left);
        assert_eq!(pending(&h), ["page 1"]);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 1, blocks: vec![] });
        assert_eq!(pending(&h), ["page 0"]);
    }

    #[test]
    fn empty_pages_at_the_end_of_the_book_still_finish_the_volume() {
        let mut h = reading(0, 3, text_blocks(2));
        press(&mut h, KeyCode::Right); // past page 0
        let _ = pending(&h);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 1, blocks: text_blocks(2) });
        assert!(!h.reader.finished, "page 2 still follows");
        press(&mut h, KeyCode::Right);
        let _ = pending(&h);
        let g = generation(&h);
        // the last page is empty: the book ended on the page before it
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 2, blocks: vec![] });
        assert_eq!(pending(&h), ["page 1"]);
        let g = generation(&h);
        let event = h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 1, blocks: text_blocks(2) });
        assert_eq!(event, Some(NovelEvent::VolumeFinished(1)));
        // a book that is empty throughout has nothing to read
        let mut h = reading(0, 1, text_blocks(2));
        h.reader.request_page(0, true, false);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: vec![] });
        assert!(matches!(h.reader.stage, Stage::Failed(_)));
    }

    #[test]
    fn chapters_follow_the_table_of_contents() {
        let mut h = reading(0, 6, text_blocks(2)); // chapters start at pages 0, 2 and 4
        press(&mut h, KeyCode::Char('n'));
        assert_eq!(pending(&h), ["page 2"]);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 2, blocks: text_blocks(2) });
        press(&mut h, KeyCode::Char('n'));
        assert_eq!(pending(&h), ["page 4"]);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 4, blocks: text_blocks(2) });
        press(&mut h, KeyCode::Char('n'));
        assert_eq!(h.reader.note.as_deref(), Some("That was the last chapter"));
        press(&mut h, KeyCode::Char('p'));
        assert_eq!(pending(&h), ["page 2"]);
        // and back to the start of the book, where "previous" goes to the top of the page
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 2, blocks: text_blocks(2) });
        press(&mut h, KeyCode::Char('p'));
        assert_eq!(pending(&h), ["page 0"]);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: text_blocks(10) });
        press(&mut h, KeyCode::Right);
        press(&mut h, KeyCode::Char('p'));
        assert_eq!(h.reader.top, 0);
        press(&mut h, KeyCode::Char('p'));
        assert_eq!(h.reader.note.as_deref(), Some("That was the first chapter"));
    }

    #[test]
    fn volumes_open_with_the_bracket_keys() {
        let mut h = reading(1, 3, text_blocks(2)); // volume 2 of 3
        press(&mut h, KeyCode::Char(']'));
        assert_eq!(pending(&h), ["open 2"]);
        assert!(matches!(h.reader.stage, Stage::Loading(_)));
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Opened { generation: g, volumes: None, index: 2, title: "V3".into(), toc: vec![], spine_len: 2, resume: None });
        assert_eq!((h.reader.volume, h.reader.volumes.len()), (2, 3), "the list of volumes is kept");
        assert_eq!(pending(&h), ["page 0"]);
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: text_blocks(2) });
        press(&mut h, KeyCode::Char(']'));
        assert_eq!(h.reader.note.as_deref(), Some("That's the last volume in your library"));
        press(&mut h, KeyCode::Char('['));
        assert_eq!(pending(&h), ["open 1"]);
        let mut h = reading(0, 3, text_blocks(2));
        press(&mut h, KeyCode::Char('['));
        assert_eq!(h.reader.note.as_deref(), Some("That's the first volume in your library"));
    }

    #[test]
    fn the_contents_list_jumps_to_a_chapter() {
        let mut h = reading(0, 6, text_blocks(2));
        press(&mut h, KeyCode::Char('t'));
        assert_eq!(h.reader.contents, Some(0), "starts on the current chapter");
        press(&mut h, KeyCode::Down);
        press(&mut h, KeyCode::Char('j'));
        press(&mut h, KeyCode::Down);
        assert_eq!(h.reader.contents, Some(2), "stops at the last entry");
        press(&mut h, KeyCode::Up);
        assert_eq!(press(&mut h, KeyCode::Enter), None);
        assert_eq!(pending(&h), ["page 2"], "Chapter 2 starts on page 2");
        assert_eq!(h.reader.contents, None);
        // closing the list leaves the reader open
        let mut h = reading(0, 6, text_blocks(2));
        press(&mut h, KeyCode::Char('t'));
        press(&mut h, KeyCode::Esc);
        assert!(h.reader.is_open() && h.reader.contents.is_none());
        press(&mut h, KeyCode::Char('t'));
        press(&mut h, KeyCode::Char('t'));
        assert!(h.reader.contents.is_none(), "t again closes it too");
    }

    #[test]
    fn a_book_without_a_contents_list_offers_its_sections() {
        let mut h = reading(0, 3, text_blocks(2));
        h.reader.toc.clear();
        h.reader.spine = 1;
        press(&mut h, KeyCode::Char('t'));
        assert_eq!(h.reader.contents, Some(1));
        assert_eq!(h.reader.contents_items().len(), 3);
        assert_eq!(h.reader.contents_items()[2].title, "Section 3");
        // and n/p move by page
        press(&mut h, KeyCode::Esc);
        press(&mut h, KeyCode::Char('n'));
        assert_eq!(pending(&h), ["page 2"]);
    }

    #[test]
    fn the_place_is_remembered_and_comes_back() {
        let dir = TempDir::new("reader-progress");
        let file = dir.path().join("positions.json");
        let mut h = harness();
        h.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 40, Some(file.clone()));
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Opened { generation: g, volumes: Some(vec![volume(1.0)]), index: 0, title: "V1".into(), toc: vec![], spine_len: 3, resume: None });
        let g = generation(&h);
        h.reader.height = 4;
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: text_blocks(10) });
        press(&mut h, KeyCode::Right);
        press(&mut h, KeyCode::Right);
        let top = h.reader.top;
        let rows = h.reader.layout.rows.len();
        press(&mut h, KeyCode::Esc); // closing saves
        let saved = progress::load_from(&file, "/books/v1.epub").expect("a position was saved");
        assert_eq!(saved.spine, 0);
        assert!((saved.fraction - top as f32 / (rows - 1) as f32).abs() < 0.01, "{saved:?}");
        // reopening lands in the same place (the page arrives with the saved fraction)
        let mut h2 = harness();
        h2.reader.height = 4;
        h2.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 40, Some(file));
        let g = generation(&h2);
        h2.reader.apply_update(NovelUpdate::Opened { generation: g, volumes: Some(vec![volume(1.0)]), index: 0, title: "V1".into(), toc: vec![], spine_len: 3, resume: Some(saved) });
        let g = generation(&h2);
        h2.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: text_blocks(10) });
        assert_eq!(h2.reader.top, top);
    }

    #[test]
    fn the_percentage_reaches_100_only_at_the_end_of_the_book() {
        assert_eq!(percent(0, 7, 0.0, false), 0);
        assert_eq!(percent(3, 7, 0.5, false), 50);
        assert_eq!(percent(6, 7, 0.99, false), 99, "near the end is not the end");
        assert_eq!(percent(6, 7, 0.0, true), 100);
        assert_eq!(percent(0, 0, 0.0, false), 0, "an empty book doesn't divide by zero");
        assert_eq!(percent(2, 4, 9.0, false), 75, "a nonsense fraction is clamped");
    }

    #[test]
    fn a_finished_volume_is_saved_as_finished_and_reopens_from_the_start() {
        let dir = TempDir::new("finished-progress");
        let file = dir.path().join("positions.json");
        let mut h = harness();
        h.reader.open_with(&novel(0, 3), "Light Novel".into(), vec![], Some(PathBuf::from("/books")), 40, Some(file.clone()));
        let g = generation(&h);
        h.reader.apply_update(NovelUpdate::Opened { generation: g, volumes: Some(vec![volume(1.0)]), index: 0, title: "V1".into(), toc: vec![], spine_len: 1, resume: None });
        let g = generation(&h);
        h.reader.height = 20;
        // a short last page: the top never moves, but the end is in view
        h.reader.apply_update(NovelUpdate::Page { generation: g, spine: 0, blocks: text_blocks(2) });
        assert!(h.reader.at_book_end() && h.reader.finished);
        press(&mut h, KeyCode::Esc);
        let saved = progress::load_from(&file, "/books/v1.epub").unwrap();
        assert_eq!(saved.fraction, 1.0);
        assert_eq!(saved_position(&Some(file), Path::new("/books/v1.epub"), 1), None, "so reading starts again from the top");
    }

    #[test]
    fn a_new_width_keeps_the_place_in_the_text() {
        let mut h = reading(0, 3, (0..30).map(|i| Block::Paragraph(format!("word {i} ").repeat(12))).collect());
        h.reader.ensure_layout(40, 4);
        for _ in 0..6 {
            press(&mut h, KeyCode::Right);
        }
        let before = h.reader.layout.fraction(h.reader.top);
        h.reader.ensure_layout(70, 4);
        assert_eq!(h.reader.layout_width, 70);
        assert!((h.reader.layout.fraction(h.reader.top) - before).abs() < 0.05, "stayed near the same place");
        h.reader.ensure_layout(70, 9);
        assert_eq!(h.reader.height, 9);
    }

    #[test]
    fn pictures_are_requested_as_their_screen_comes_near() {
        let image = |n: usize| Block::Image { path: format!("img{n}.png"), alt: String::new() };
        let mut blocks = vec![Block::Paragraph("intro".into()), image(0)];
        blocks.extend(text_blocks(3));
        blocks.push(image(1));
        let mut h = reading(0, 1, blocks);
        // the screen after the intro is the first picture; the second is further away
        let requested: Vec<String> = h.images.try_iter().map(|j| j.entry).collect();
        assert_eq!(requested.first().map(String::as_str), Some("img0.png"));
        // paging on asks for the next picture and the first one is not asked for again
        press(&mut h, KeyCode::Right);
        press(&mut h, KeyCode::Right);
        let later: Vec<String> = h.images.try_iter().map(|j| j.entry).collect();
        assert!(!later.contains(&"img0.png".to_string()), "{later:?}");
        // a picture seen is freed once it is far behind
        let id0 = h.reader.image_ids[0];
        assert!(!h.reader.states.lock().unwrap().wanted.contains(&id0) || h.reader.top <= 2);
    }

    #[test]
    fn closing_forgets_the_book_and_frees_the_pictures() {
        let mut h = reading(0, 3, vec![Block::Image { path: "a.png".into(), alt: String::new() }]);
        assert!(!h.reader.image_ids.is_empty());
        press(&mut h, KeyCode::Esc);
        assert!(!h.reader.is_open());
        assert!(h.reader.image_ids.is_empty() && h.reader.states.lock().unwrap().wanted.is_empty());
        assert!(h.reader.volumes.is_empty() && h.reader.blocks.is_empty());
    }

    #[test]
    fn the_wheel_scrolls_by_lines_and_nothing_happens_while_loading() {
        let mut h = reading(0, 3, text_blocks(10));
        let wheel = |kind| MouseEvent { kind, column: 0, row: 0, modifiers: KeyModifiers::NONE };
        h.reader.handle_mouse(wheel(MouseEventKind::ScrollDown));
        assert_eq!(h.reader.top, WHEEL_LINES);
        h.reader.handle_mouse(wheel(MouseEventKind::ScrollUp));
        assert_eq!(h.reader.top, 0);
        h.reader.request_page(1, true, false);
        assert_eq!(h.reader.handle_mouse(wheel(MouseEventKind::ScrollDown)), None);
        assert_eq!(press(&mut h, KeyCode::Right), None, "keys other than close do nothing while loading");
    }

    // ---------- the worker's work, on real files ----------

    fn library_with(books: &[(&str, &str, &str, &str)]) -> TempDir {
        let dir = TempDir::new("reader-library");
        for (file, title, series, index) in books {
            sample_epub(dir.path(), file, title, series, index);
        }
        dir
    }

    #[test]
    fn the_right_volume_is_found_and_opened() {
        let dir = library_with(&[
            ("a1.epub", "Light Novel, Vol. 1", "Light Novel", "1"),
            ("a2.epub", "Light Novel, Vol. 2", "Light Novel", "2"),
            ("a3.epub", "Light Novel, Vol. 3", "Light Novel", "3"),
            ("b1.epub", "Another Story, Vol. 1", "Another Story", "1"),
        ]);
        let titles = vec!["Light Novel".to_string()];
        // one volume read: the second is next
        let (update, _) = find_and_open(7, dir.path(), &titles, 1, false, &None).unwrap();
        let NovelUpdate::Opened { generation, volumes, index, title, toc, spine_len, resume } = update else { panic!() };
        assert_eq!((generation, index, spine_len, resume), (7, 1, 3, None));
        assert_eq!(title, "Light Novel, Vol. 2");
        assert_eq!(volumes.unwrap().len(), 3, "only this series");
        assert_eq!(toc.len(), 3);
        // nothing read: the first; everything read and starting over: the first again
        assert!(matches!(find_and_open(1, dir.path(), &titles, 0, false, &None).unwrap().0, NovelUpdate::Opened { index: 0, .. }));
        assert!(matches!(find_and_open(1, dir.path(), &titles, 3, true, &None).unwrap().0, NovelUpdate::Opened { index: 0, .. }));
    }

    #[test]
    fn problems_finding_a_book_are_explained() {
        let dir = library_with(&[("a1.epub", "Light Novel, Vol. 1", "Light Novel", "1")]);
        let err = find_and_open(1, dir.path(), &["Missing Series".to_string()], 0, false, &None).unwrap_err();
        assert!(err.contains("Missing Series") && err.contains("1 EPUB"), "{err}");
        let err = find_and_open(1, &dir.path().join("nope"), &["x".to_string()], 0, false, &None).unwrap_err();
        assert!(err.contains("doesn't exist"), "{err}");
        // a book that can't be opened says why
        let locked = TempDir::new("locked-library");
        write_zip(
            &locked.path().join("l.epub"),
            &[
                ("META-INF/container.xml", CONTAINER.as_bytes().to_vec()),
                ("META-INF/encryption.xml", br#"<encryption><EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/></encryption>"#.to_vec()),
                ("OEBPS/content.opf", br#"<package><metadata><dc:title>Locked, Vol. 1</dc:title><meta name="calibre:series" content="Locked"/></metadata></package>"#.to_vec()),
            ],
        );
        let err = find_and_open(1, locked.path(), &["Locked".to_string()], 0, false, &None).unwrap_err();
        assert!(err.contains("DRM"), "{err}");
    }

    #[test]
    fn a_saved_position_is_offered_unless_it_is_the_end_of_the_book() {
        let dir = library_with(&[("a1.epub", "Light Novel, Vol. 1", "Light Novel", "1")]);
        let file = dir.path().join("positions/saved.json");
        let book = dir.path().join("a1.epub");
        let titles = vec!["Light Novel".to_string()];
        let saved = Some(file.clone());
        progress::save_to(&file, &book.to_string_lossy(), Progress { spine: 1, fraction: 0.4 }).unwrap();
        let NovelUpdate::Opened { resume, .. } = find_and_open(1, dir.path(), &titles, 0, false, &saved).unwrap().0 else { panic!() };
        assert_eq!(resume, Some(Progress { spine: 1, fraction: 0.4 }));
        // starting over ignores it
        let NovelUpdate::Opened { resume, .. } = find_and_open(1, dir.path(), &titles, 1, true, &saved).unwrap().0 else { panic!() };
        assert_eq!(resume, None);
        // the end of the book is not a place to resume from
        progress::save_to(&file, &book.to_string_lossy(), Progress { spine: 2, fraction: 1.0 }).unwrap();
        let NovelUpdate::Opened { resume, .. } = find_and_open(1, dir.path(), &titles, 0, false, &saved).unwrap().0 else { panic!() };
        assert_eq!(resume, None);
        // a position past the book's pages (the book changed) is ignored
        progress::save_to(&file, &book.to_string_lossy(), Progress { spine: 40, fraction: 0.1 }).unwrap();
        let NovelUpdate::Opened { resume, .. } = find_and_open(1, dir.path(), &titles, 0, false, &saved).unwrap().0 else { panic!() };
        assert_eq!(resume, None);
    }

    #[test]
    fn pages_come_out_as_text_and_pictures() {
        let dir = library_with(&[("a1.epub", "Light Novel, Vol. 1", "Light Novel", "1")]);
        let book = dir.path().join("a1.epub");
        let mut cache = None;
        let first = load_page(&mut cache, &book, 0).unwrap();
        assert_eq!(
            first,
            vec![
                Block::Heading { level: 1, text: "Chapter One".into() },
                Block::Paragraph("It was a dark night.".into()),
                Block::Paragraph("Nothing & no one moved.".into()),
            ]
        );
        assert!(cache.is_some(), "the book's contents are remembered between pages");
        assert_eq!(
            load_page(&mut cache, &book, 1).unwrap(),
            vec![Block::Image { path: "OEBPS/images/pic one.png".into(), alt: "the cover".into() }]
        );
        assert!(load_page(&mut cache, &book, 9).is_err());
        assert!(load_page(&mut None, &dir.path().join("missing.epub"), 0).is_err());
        // the picture itself can be read from the book by that path
        let bytes = Epub::open(&book).unwrap().read("OEBPS/images/pic one.png").unwrap();
        assert!(image::load_from_memory(&bytes).is_ok());
    }
}
