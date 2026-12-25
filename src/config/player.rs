use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Player {
    /// Prevent the regular playback method and use an external player instead
    #[serde(default)]
    pub disable_default_player: bool,

    /// Always start episodes from the beginning, instead of where you stopped
    #[serde(default)]
    pub disable_resume: bool,

    /// allways marks the episode as watched after pressing play
    #[serde(default)]
    pub always_complete_episode: bool,

    /// Hook runs before the episode is looked up
    /// Replaces: {title}, {episode}
    pub launching_hook: Option<String>,

    /// Hook to run before playback starts
    /// Replaces: {url}, {referrer}, {title}, {episode}
    pub pre_playback_hook: Option<String>,

    /// Hook to run after playback ends
    /// Replaces:
    /// {url}, {referrer}, {title}, {episode}, {current_time},
    /// {total_time}, {percentage}, {is_completed}, {fully_watched}
    /// referrer might be empty
    pub post_playback_hook: Option<String>,
}
