use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Discord {
    /// Show what you are watching on your Discord profile (Rich Presence). Off by default.
    #[serde(default)]
    pub enabled: bool,

    /// Application ID from https://discord.com/developers/applications
    /// The application's name is what Discord shows after "Watching".
    #[serde(default)]
    pub client_id: String,
}
