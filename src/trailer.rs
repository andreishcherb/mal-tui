//! Trailers: AniList says which video it is, mpv plays it, the browser is the fallback.
//!
//! A trailer isn't an episode, so nothing is recorded and the app stays usable meanwhile.

use std::{
    io::ErrorKind,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

use serde_json::{Value, json};

use crate::{anilist_live, config::Config, send_error};

const QUERY: &str = "query ($id: Int) { Media(idMal: $id, type: ANIME) { trailer { id site } } }";

// one at a time, so that pressing the key twice doesn't open two players
static BUSY: AtomicBool = AtomicBool::new(false);

/// Looks the trailer up and plays it, without holding up the interface.
pub fn watch(mal_id: usize, title: String) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::spawn(move || {
        match anilist_live::ask(QUERY, json!({ "id": mal_id })) {
            None => send_error!("Couldn't ask AniList for the trailer of \"{}\"", title),
            Some(answer) => match trailer_url(&answer) {
                None => send_error!("AniList has no trailer for \"{}\"", title),
                Some(url) => {
                    let external = Config::global().player.disable_default_player;
                    if (external || !play("mpv", &url))
                        && let Err(e) = open::that_detached(&url)
                    {
                        send_error!("Couldn't open the trailer {}: {}", url, e);
                    }
                }
            },
        }
        BUSY.store(false, Ordering::SeqCst);
    });
}

fn trailer_url(answer: &Value) -> Option<String> {
    let trailer = answer.pointer("/data/Media/trailer")?;
    let id = trailer.get("id")?.as_str()?;
    // the id goes into an address, so it has to look like a video id
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return None;
    }
    match trailer.get("site")?.as_str()? {
        "youtube" => Some(format!("https://www.youtube.com/watch?v={id}")),
        "dailymotion" => Some(format!("https://www.dailymotion.com/video/{id}")),
        _ => None,
    }
}

/// False when the player can't show it: not installed, or the video wouldn't load
/// (mpv needs yt-dlp for these sites).
fn play(player: &str, url: &str) -> bool {
    let status = Command::new(player)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        // 4 is mpv being quit by a signal, which is the user's doing
        Ok(status) => matches!(status.code(), Some(0 | 4)),
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => {
            crate::utils::errorBus::log_to_file(&format!("Trailer player failed: {e}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(id: &str, site: &str) -> Value {
        json!({"data":{"Media":{"trailer":{"id":id,"site":site}}}})
    }

    #[test]
    fn known_sites_become_addresses() {
        assert_eq!(trailer_url(&answer("a-B_1", "youtube")).as_deref(), Some("https://www.youtube.com/watch?v=a-B_1"));
        assert!(trailer_url(&answer("x1", "dailymotion")).is_some());
        assert!(trailer_url(&answer("x1", "elsewhere")).is_none());
    }

    #[test]
    fn missing_or_odd_answers_give_no_address() {
        assert!(trailer_url(&json!({"data":{"Media":{"trailer":null}}})).is_none());
        assert!(trailer_url(&answer("a&list=1", "youtube")).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_player_that_is_missing_or_fails_asks_for_the_fallback() {
        assert!(play("true", "x"));
        assert!(!play("false", "x"));
        assert!(!play("no-such-player-here", "x"));
    }
}
