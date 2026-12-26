//! Pictures and GIFs inside reviews: found in the text, loaded in the background, animated.

use crate::app::Event;
use crate::utils::terminalCapabilities::get_picker;

use image::{AnimationDecoder, DynamicImage, ImageFormat, codecs::gif::GifDecoder};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;
use ratatui_image::{Image, Resize, picker::Picker, protocol::Protocol};
use regex::Regex;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc::Sender};
use std::time::{Duration, Instant};

const MAX_BYTES: u64 = 15 * 1024 * 1024;
// longer GIFs are cut off, to keep memory in check
const MAX_FRAMES: usize = 120;

#[derive(Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Picture(String),
}

/// Splits a review into text and pictures: AniList's img220(url) and markdown's ![alt](url).
/// Videos can't be shown in place, so their address stays as text.
pub fn split(text: &str) -> Vec<Piece> {
    static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\bimg\d*%?|!\[[^\]]*\])\(\s*(https://[^\s)]+)\s*\)|\b(?:webm|youtube)\(([^\s)]+)\)")
            .expect("valid media regex")
    });
    let mut pieces = Vec::new();
    let mut plain = String::new();
    let mut end = 0;
    for found in MEDIA.captures_iter(text) {
        let all = found.get(0).expect("the whole match");
        plain.push_str(&text[end..all.start()]);
        end = all.end();
        if let Some(url) = found.get(1) {
            pieces.push(Piece::Text(std::mem::take(&mut plain)));
            pieces.push(Piece::Picture(url.as_str().to_string()));
        } else {
            plain.push_str(&format!("[video: {}]", &found[2]));
        }
    }
    plain.push_str(&text[end..]);
    pieces.push(Piece::Text(plain));
    pieces.retain(|p| !matches!(p, Piece::Text(t) if t.trim().is_empty()));
    pieces
}

enum State {
    Loading,
    Failed,
    /// each frame with how long it stays up
    Ready(Arc<Vec<(Protocol, Duration)>>),
}

/// The pictures of one open review view. They are dropped when it closes.
#[derive(Clone, Default)]
pub struct Pictures {
    loaded: Arc<Mutex<HashMap<(String, u16, u16), State>>>,
    started: Option<Instant>,
    tick_pending: Arc<AtomicBool>,
}

fn middle(area: Rect, width: u16) -> Rect {
    let width = width.min(area.width);
    Rect { x: area.x + (area.width - width) / 2, width, ..area }
}

/// The frame to show at `elapsed`, and how long until the next one.
fn frame_at(delays: &[Duration], elapsed: Duration) -> (usize, Duration) {
    let total: u128 = delays.iter().map(Duration::as_millis).sum();
    let mut at = elapsed.as_millis() % total.max(1);
    for (i, delay) in delays.iter().enumerate() {
        if at < delay.as_millis() {
            return (i, Duration::from_millis((delay.as_millis() - at) as u64));
        }
        at -= delay.as_millis();
    }
    (0, Duration::from_millis(100))
}

fn decode(bytes: &[u8], picker: &Picker, size: Rect) -> Option<Vec<(Protocol, Duration)>> {
    let protocol = |img: DynamicImage| picker.new_protocol(img, size, Resize::Fit(None)).ok();
    if image::guess_format(bytes).ok()? != ImageFormat::Gif {
        let img = image::load_from_memory(bytes).ok()?;
        return Some(vec![(protocol(img)?, Duration::ZERO)]);
    }
    let decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
    let frames: Vec<_> = decoder
        .into_frames()
        .take(MAX_FRAMES)
        .map_while(Result::ok)
        .filter_map(|frame| {
            let (numer, denom) = frame.delay().numer_denom_ms();
            let mut delay = Duration::from_millis((numer / denom.max(1)) as u64);
            // like browsers, treat a missing or tiny delay as a tenth of a second
            if delay < Duration::from_millis(20) {
                delay = Duration::from_millis(100);
            }
            Some((protocol(DynamicImage::ImageRgba8(frame.into_buffer()))?, delay))
        })
        .collect();
    (!frames.is_empty()).then_some(frames)
}

fn download(url: &str) -> Option<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .https_only(true)
        .build()
        .into();
    let mut response = agent.get(url).call().ok()?;
    response.body_mut().with_config().limit(MAX_BYTES).read_to_vec().ok()
}

impl Pictures {
    pub fn draw(&mut self, frame: &mut Frame, area: Rect, url: &str, app: &Sender<Event>) {
        let key = (url.to_string(), area.width, area.height);
        let mut loaded = self.loaded.lock().unwrap();
        let state = loaded.entry(key.clone()).or_insert_with(|| {
            let (slot, app) = (self.loaded.clone(), app.clone());
            std::thread::spawn(move || {
                let size = Rect::new(0, 0, key.1, key.2);
                let frames = download(&key.0).and_then(|b| decode(&b, get_picker(), size));
                let state = frames.map_or(State::Failed, |f| State::Ready(Arc::new(f)));
                slot.lock().unwrap().insert(key, state);
                app.send(Event::Rerender).ok();
            });
            State::Loading
        });

        let frames = match state {
            State::Loading => return frame.render_widget(Paragraph::new("[loading picture...]"), area),
            State::Failed => {
                return frame.render_widget(Paragraph::new(format!("[picture: {url}]")), area);
            }
            State::Ready(frames) => frames.clone(),
        };
        drop(loaded);

        let delays: Vec<Duration> = frames.iter().map(|f| f.1).collect();
        let elapsed = self.started.get_or_insert_with(Instant::now).elapsed();
        let (index, wait) = frame_at(&delays, elapsed);
        // the picture keeps its shape, so it is usually narrower than the space: put it in the middle
        let picture = &frames[index].0;
        frame.render_widget(Image::new(picture), middle(area, picture.area().width));

        // one wake-up at a time, asked for only while an animation is on screen
        if frames.len() > 1 && !self.tick_pending.swap(true, Ordering::SeqCst) {
            let (pending, app) = (self.tick_pending.clone(), app.clone());
            std::thread::spawn(move || {
                std::thread::sleep(wait);
                pending.store(false, Ordering::SeqCst);
                app.send(Event::Rerender).ok();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Frame as GifFrame, RgbaImage, codecs::gif::GifEncoder};

    #[test]
    fn pictures_are_taken_out_of_the_text() {
        let pieces = split("Hi img220(https://x/a.gif) and ![b](https://x/b.png) webm(https://x/c.webm)");
        assert_eq!(pieces[1], Piece::Picture("https://x/a.gif".into()));
        assert_eq!(pieces[3], Piece::Picture("https://x/b.png".into()));
        assert_eq!(pieces[4], Piece::Text(" [video: https://x/c.webm]".into()));
        assert_eq!(split("img(http://x/plain.png)").len(), 1);
    }

    #[test]
    fn a_gif_keeps_its_frames() {
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        for shade in [0u8, 255] {
            let pixels = RgbaImage::from_pixel(16, 16, image::Rgba([shade, shade, shade, 255]));
            encoder.encode_frame(GifFrame::new(pixels)).unwrap();
        }
        drop(encoder);
        let picker = Picker::from_fontsize((8, 16));
        assert_eq!(decode(&bytes, &picker, Rect::new(0, 0, 10, 5)).unwrap().len(), 2);
    }

    #[test]
    fn a_narrow_picture_is_placed_in_the_middle() {
        assert_eq!(middle(Rect::new(2, 0, 20, 5), 10), Rect::new(7, 0, 10, 5));
    }

    #[test]
    fn the_animation_loops() {
        let delays = [Duration::from_millis(100), Duration::from_millis(50)];
        assert_eq!(frame_at(&delays, Duration::from_millis(120)), (1, Duration::from_millis(30)));
        assert_eq!(frame_at(&delays, Duration::from_millis(150)).0, 0);
    }
}
