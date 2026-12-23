pub mod discord;
pub mod logging;
pub mod navigation;
pub mod network;
pub mod player;
pub mod theme;

use discord::Discord;
use logging::Logging;
use navigation::Navigation;
use network::Network;
use player::Player;
use theme::Theme;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

static CONFIG: OnceLock<Config> = OnceLock::new();
const CONFIG_FILE: &str = "config.toml";

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Config {
    #[serde(default = "Navigation::default")]
    pub navigation: Navigation,

    #[serde(default = "Network::default")]
    pub network: Network,

    #[serde(default = "Player::default")]
    pub player: Player,

    #[serde(default = "Theme::default")]
    pub theme: Theme,

    #[serde(default = "Logging::default")]
    pub logging: Logging,

    #[serde(default)]
    pub discord: Discord,

    pub allow_nsfw: Option<bool>,

    /// Show titles in romaji (MAL's main title) instead of English.
    pub prefer_romaji: Option<bool>,

    /// Play the dubbed version.
    pub dub: Option<bool>,

    /// Where episodes come from: "anikoto2" (anikoto.cz, the default) or "anikoto"
    /// (the legacy Anikoto API). The `ANI_CLI_RS_PROVIDER` environment variable overrides it.
    pub provider: Option<String>,

    /// Show subtitles in mpv, for both sub and dub.
    pub subtitles: Option<bool>,

    /// Language of the manga chapters to read (a MangaDex language code like "en").
    pub manga_language: Option<String>,

    /// Download smaller, compressed pages when reading manga.
    pub manga_data_saver: Option<bool>,

    /// The folder with your EPUB files, where novels (light novels) are read from.
    pub novel_library: Option<String>,

    /// How many columns wide the text of a novel is at most (the reader never goes wider than
    /// the terminal).
    pub novel_width: Option<u16>,
}

impl Config {
    // initialize the global config done before the app even runs 
    pub fn init() -> &'static Config {
        CONFIG.get_or_init(Self::read_from_file)
    }

    // get the global config
    pub fn global() -> &'static Config {
        CONFIG.get().expect("Config not initialized - call Config::init() first")
    }

    // get the global config without panicking if it hasn't been initialized yet
    pub fn try_global() -> Option<&'static Config> {
        CONFIG.get()
    }

    pub fn default() -> Self {
        Self {
            navigation: Navigation::default(),
            network: Network::default(),
            player: Player::default(),
            theme: Theme::default(),
            logging: Logging::default(),
            discord: Discord::default(),
            allow_nsfw: Some(true),
            prefer_romaji: Some(false),
            dub: Some(false),
            provider: None,
            subtitles: Some(true),
            manga_language: Some("en".to_string()),
            manga_data_saver: Some(false),
            novel_library: None,
            novel_width: Some(80),
        }
    }

    /// The language manga chapters are read in (defaults to English).
    pub fn manga_language(&self) -> String {
        self.manga_language
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .unwrap_or("en")
            .to_string()
    }

    /// The folder novels are read from, with a leading `~` worked out. None when not set.
    pub fn novel_library(&self) -> Option<std::path::PathBuf> {
        let configured = self.novel_library.as_deref()?.trim();
        if configured.is_empty() {
            return None;
        }
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        match (configured.strip_prefix("~/"), configured == "~", home) {
            (Some(rest), _, Some(home)) => Some(home.join(rest)),
            (_, true, Some(home)) => Some(home),
            _ => Some(std::path::PathBuf::from(configured)),
        }
    }

    /// The widest the text of a novel gets: 80 columns unless set, never under 40 or over 140.
    pub fn novel_width(&self) -> usize {
        self.novel_width.unwrap_or(80).clamp(40, 140) as usize
    }

    /// Whether manga pages should be downloaded in the smaller, compressed size.
    pub fn manga_data_saver(&self) -> bool {
        self.manga_data_saver.unwrap_or(false)
    }

    /// Whether titles should be shown in romaji instead of English.
    pub fn prefer_romaji(&self) -> bool {
        self.prefer_romaji.unwrap_or(false)
    }


    // where configs are stored (default)
    pub fn config_dir() -> PathBuf {
        std::env::var("HOME")
            .ok()
            .map(|home| PathBuf::from(home).join(".config/mal-tui"))
            .expect("Failed to get app directory")
    }


    // where logging and such is saved (episodes watched)
    pub fn data_dir() -> PathBuf {
        std::env::var("HOME")
            .ok()
            .map(|home| PathBuf::from(home).join(".local/share/mal-tui"))
            .expect("Failed to get app directory")
    }

    pub fn migrate_from_mal_cli() {
        let old = std::env::var("HOME")
            .map(|home| PathBuf::from(home).join(".local/share/mal-cli"))
            .unwrap_or_default();
        let new = Self::data_dir();

        if old.exists() && !new.exists() {
            let _ = std::fs::create_dir_all(&new);
            for entry in [".mal", "watch_history"] {
                let src = old.join(entry);
                if src.exists() {
                    let dst = new.join(entry);
                    if src.is_dir() {
                        let _ = copy_dir(&src, &dst);
                    } else {
                        let _ = std::fs::copy(&src, &dst);
                    }
                }
            }
        }
    }


    // used to update the config file with new configs
    pub fn save_to_file(config: &Config) {
        let config_path = Self::config_dir();
        if !config_path.exists() {
            std::fs::create_dir_all(&config_path).unwrap_or_else(|_| {
                eprintln!("Failed to create config directory");
            });
        }
        let config_file_path = config_path.join(CONFIG_FILE);
        let toml = toml::to_string(&config)
            .map_err(|e| {
                eprintln!("Failed to serialize config: {}", e);
            })
            .unwrap_or_default();

        std::fs::write(&config_file_path, toml).unwrap_or_else(|_| {
            eprintln!("Failed to write config file");
        });
    }


    // creates default configs if no file exists already
    fn create_if_not_exists() {
        let config_path = Self::config_dir().join(CONFIG_FILE);
        if !config_path.exists() {
            Self::save_to_file(&Config::default());
        }
    }


    // edit the configs
    pub fn open_in_editor() {
        Self::create_if_not_exists();

        let editor = std::env::var("EDITOR")
            .or_else(|_| std::env::var("VISUAL"))
            .unwrap_or("nano".to_string());

        let config_path = Self::config_dir().join(CONFIG_FILE);

        Command::new(editor)
            .arg(config_path)
            .status()
            .map_err(|e| {
                eprintln!(
                    "Failed to open editor: {} try edit manually: ~/.config/mal-tui/config.toml",
                    e
                );
            })
            .ok();
    }


    // read the configs
    pub fn read_from_file() -> Config {
        // in case file generation fails use default
        let config_path = Self::config_dir().join(CONFIG_FILE);
        if !config_path.exists() {
            return Config::default();
        }

        // println!("Loading config from: {:?}", config_path);

        let contents = std::fs::read_to_string(&config_path).unwrap_or_else(|_| {
            eprintln!("Failed to read config file, using default");
            String::new()
        });

        let config: Config = toml::from_str(&contents).unwrap_or_else(|_| {
            eprintln!("Failed to parse config file, using default");
            Config::default()
        });

        config
    }
}

fn copy_dir(src: &PathBuf, dst: &PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let dst_path = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dst_path)?;
        } else {
            std::fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod novel_config_tests {
    use super::*;

    fn config(library: Option<&str>, width: Option<u16>) -> Config {
        Config { novel_library: library.map(str::to_string), novel_width: width, ..Config::default() }
    }

    #[test]
    fn the_library_folder_is_optional_and_expands_the_home_folder() {
        assert_eq!(config(None, None).novel_library(), None);
        assert_eq!(config(Some("  "), None).novel_library(), None);
        assert_eq!(config(Some("/books/ln"), None).novel_library(), Some(std::path::PathBuf::from("/books/ln")));
        if let Some(home) = std::env::var_os("HOME") {
            let home = std::path::PathBuf::from(home);
            assert_eq!(config(Some("~/Books"), None).novel_library(), Some(home.join("Books")));
            assert_eq!(config(Some("~"), None).novel_library(), Some(home));
        }
        // a "~" in the middle is part of the name
        assert_eq!(config(Some("/a/~b"), None).novel_library(), Some(std::path::PathBuf::from("/a/~b")));
    }

    #[test]
    fn the_text_width_has_a_default_and_sane_limits() {
        assert_eq!(config(None, None).novel_width(), 80);
        assert_eq!(config(None, Some(100)).novel_width(), 100);
        assert_eq!(config(None, Some(5)).novel_width(), 40);
        assert_eq!(config(None, Some(9000)).novel_width(), 140);
        assert_eq!(Config::default().novel_width(), 80);
    }

    #[test]
    fn an_old_config_without_the_novel_keys_still_loads() {
        let loaded: Config = toml::from_str("dub = true").unwrap();
        assert_eq!(loaded.novel_library(), None);
        assert_eq!(loaded.novel_width(), 80);
        let loaded: Config = toml::from_str("novel_library = \"/x\"\nnovel_width = 60").unwrap();
        assert_eq!((loaded.novel_library(), loaded.novel_width()), (Some(std::path::PathBuf::from("/x")), 60));
    }
}
