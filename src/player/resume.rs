//! Picking up an episode where it was left, using the watch history.

use crate::mal::models::WatchHistory;

/// Less than this into an episode isn't worth resuming.
const MIN_SECONDS: u32 = 30;
/// Start a little before the saved position, to get back into the scene.
const REWIND_SECONDS: u32 = 5;

/// Where mpv should begin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StartAt {
    /// nothing is saved: leave it to mpv and the user's own mpv settings
    Unspecified,
    /// "Play from start" was asked for
    Beginning,
    Seconds(u32),
}

impl StartAt {
    pub fn mpv_args(self) -> Vec<String> {
        // without --no-resume-playback, mpv's "watch later" files override --start
        match self {
            StartAt::Unspecified => vec![],
            StartAt::Beginning => vec!["--no-resume-playback".into()],
            StartAt::Seconds(s) => vec!["--no-resume-playback".into(), format!("--start={s}")],
        }
    }
}

/// The saved position for one episode, from the history rows of one anime.
pub fn resume_point(history: &[WatchHistory], anime_id: usize, episode: u32) -> StartAt {
    let latest = history
        .iter()
        .filter(|h| h.anime_id == anime_id && h.episode == episode as i32)
        // a row without a position (external player, closed before it loaded) says nothing
        .filter(|h| h.is_completed || seconds(&h.current_time) > 0)
        .max_by_key(|h| h.id);

    match latest {
        Some(h) if !h.is_completed && seconds(&h.current_time) >= MIN_SECONDS => {
            StartAt::Seconds(seconds(&h.current_time) - REWIND_SECONDS)
        }
        _ => StartAt::Unspecified,
    }
}

/// The episode after the last watched one. A total of 0 means MAL doesn't know it yet.
pub fn next_episode(watched: u32, total: u32) -> u32 {
    let next = watched + 1;
    if total == 0 { next } else { next.min(total) }
}

/// "HH:MM:SS" in seconds, 0 if it isn't that.
fn seconds(time: &str) -> u32 {
    let parts: Vec<u32> = time.split(':').filter_map(|p| p.parse().ok()).collect();
    match parts[..] {
        [h, m, s] => h * 3600 + m * 60 + s,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: usize, episode: i32, time: &str, done: bool) -> WatchHistory {
        WatchHistory {
            id,
            anime_id: 1,
            timestamp: String::new(),
            episode,
            current_time: time.into(),
            total_time: "00:24:00".into(),
            percentage: 0,
            is_completed: done,
        }
    }

    #[test]
    fn the_next_episode_stays_within_a_known_total() {
        assert_eq!(next_episode(3, 12), 4);
        assert_eq!(next_episode(12, 12), 12);
        assert_eq!(next_episode(1100, 0), 1101);
    }

    #[test]
    fn resumes_the_latest_position_a_little_early() {
        let history = [row(2, 3, "00:10:00", false), row(1, 3, "00:02:00", false)];
        assert_eq!(resume_point(&history, 1, 3), StartAt::Seconds(595));
    }

    #[test]
    fn other_episodes_and_anime_are_ignored() {
        let history = [row(1, 3, "00:10:00", false)];
        assert_eq!(resume_point(&history, 1, 4), StartAt::Unspecified);
        assert_eq!(resume_point(&history, 2, 3), StartAt::Unspecified);
    }

    #[test]
    fn a_finished_or_barely_started_episode_is_not_resumed() {
        let finished = [row(1, 3, "00:10:00", false), row(2, 3, "00:23:00", true)];
        assert_eq!(resume_point(&finished, 1, 3), StartAt::Unspecified);
        assert_eq!(resume_point(&[row(1, 3, "00:00:12", false)], 1, 3), StartAt::Unspecified);
    }

    #[test]
    fn a_row_without_a_position_does_not_erase_the_saved_one() {
        let history = [row(1, 3, "00:10:00", false), row(2, 3, "00:00:00", false)];
        assert_eq!(resume_point(&history, 1, 3), StartAt::Seconds(595));
    }
}
