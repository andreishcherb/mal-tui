//! Discord Rich Presence while an episode is playing.
//!
//! Everything here is best effort: playback never waits for Discord, and a failure (Discord not
//! running, wrong application ID, ...) is only logged.

use std::{
    sync::mpsc::{self, Sender},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use discord_rich_presence::{
    DiscordIpc, DiscordIpcClient,
    activity::{Activity, ActivityType, Assets, Button, Timestamps},
};

use crate::config::Config;
use crate::mal::models::anime::Anime;
use crate::utils::errorBus::log_to_file;

/// The presence is shown for as long as this value lives.
pub struct Presence {
    _stop: Sender<()>,
}

struct Show {
    title: String,
    episode: String,
    image: String,
    url: String,
}

impl Presence {
    /// Returns None when presence is turned off, or the anime shouldn't be shown to others.
    pub fn start(anime: &Anime, episode: u32) -> Option<Presence> {
        let config = &Config::global().discord;
        let client_id = config.client_id.trim().to_string();
        if !config.enabled || client_id.is_empty() || is_adult(anime) {
            return None;
        }

        let show = Show {
            title: fit(&anime.display_title()),
            episode: episode_line(episode, anime.num_episodes),
            image: anime.main_picture.large.clone(),
            url: format!("https://myanimelist.net/anime/{}", anime.id),
        };

        let (stop, stopped) = mpsc::channel::<()>();
        thread::spawn(move || {
            let mut client = DiscordIpcClient::new(&client_id);
            if let Err(e) = publish(&mut client, &show) {
                log_to_file(&format!("Discord presence not shown: {e}"));
                return;
            }
            // returns once the `Presence` is dropped and the sender with it
            let _ = stopped.recv();
            let _ = client.clear_activity();
            let _ = client.close();
        });

        Some(Presence { _stop: stop })
    }
}

fn publish(
    client: &mut DiscordIpcClient,
    show: &Show,
) -> Result<(), discord_rich_presence::error::Error> {
    client.connect()?;

    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let mut activity = Activity::new()
        .activity_type(ActivityType::Watching)
        .details(show.title.as_str())
        .state(show.episode.as_str())
        .timestamps(Timestamps::new().start(started))
        .buttons(vec![Button::new("View on MyAnimeList", show.url.as_str())]);

    if show.image.starts_with("https://") {
        activity = activity.assets(
            Assets::new()
                .large_image(show.image.as_str())
                .large_text(show.title.as_str()),
        );
    }

    client.set_activity(activity)
}

fn is_adult(anime: &Anime) -> bool {
    anime.nsfw == "black" || anime.genres.iter().any(|g| g.name == "Hentai")
}

fn episode_line(episode: u32, total: u32) -> String {
    if total >= episode {
        format!("Episode {episode} of {total}")
    } else {
        format!("Episode {episode}")
    }
}

/// Discord rejects text shorter than 2 or longer than 128 characters.
fn fit(text: &str) -> String {
    let mut fitted: String = text.chars().take(128).collect();
    while fitted.chars().count() < 2 {
        fitted.push(' ');
    }
    fitted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_line_leaves_out_an_unknown_total() {
        assert_eq!(episode_line(3, 12), "Episode 3 of 12");
        assert_eq!(episode_line(3, 0), "Episode 3");
    }

    #[test]
    fn text_is_fitted_to_discord_limits() {
        assert_eq!(fit("K"), "K ");
        assert_eq!(fit(&"a".repeat(200)).len(), 128);
    }
}
