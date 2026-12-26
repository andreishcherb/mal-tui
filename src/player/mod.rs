mod discord;
mod provider;
mod resume;
mod video_player;

use crate::{mal::models::anime::Anime, player::video_player::VideoPlayer};
use crate::config::Config;
pub use self::video_player::PlayError;
pub use self::video_player::PlayResult;
pub use self::resume::{StartAt, next_episode, resume_point};

use std::sync::atomic::{AtomicBool, Ordering};

/// set by the -d / --dub cli flag, overrides the `dub` config for this run
pub static DUB: AtomicBool = AtomicBool::new(false);
use std::process::Command;
use regex::Regex;
use shell_escape::escape;

/// the video url is the last mpv argument that isn't a --flag
fn mpv_url(args: &[String]) -> &str {
    args.iter().rfind(|a| !a.starts_with("--")).map(|s| s.as_str()).unwrap_or("")
}

/// the value of `--key=` in the mpv arguments ani-cli-rs hands over
fn mpv_flag<'a>(args: Option<&'a [String]>, key: &str) -> Option<&'a str> {
    let prefix = format!("--{}=", key);
    args?.iter().find_map(|a| a.strip_prefix(prefix.as_str()))
}

pub struct AnimePlayer {
    video_player: VideoPlayer,
}

impl std::fmt::Display for PlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlayError::NotReleased(anime) => write!(
                f,
                "\"{}\"\nis not yet released.",
                if anime.alternative_titles.en.is_empty() {
                    anime.title.clone()
                } else {
                    anime.alternative_titles.en.clone()
                }
            ),
            PlayError::CommandFailed {
                stderr,
                exit_code,
                stdout,
            } => {
                write!(
                    f,
                    "mpv replied:\nError: {}\nExit code: {}\nOutput: {}",
                    stderr, exit_code, stdout
                )
            }
            PlayError::NotFound(msg) => write!(f, "Can't find what's needed to play: \n{}", msg),
            PlayError::NoResults(msg) => write!(
                f,
                "ani-cli-rs replied:\nError: {}\nthe anime might not be available yet",
                msg
            ),
            PlayError::Other(msg) => write!(f, "Error running ani-cli-rs: \n{}", msg),
        }
    }
}

impl AnimePlayer {
    pub fn new() -> Self {
        AnimePlayer {
            video_player: VideoPlayer::new(),
        }
    }

    pub fn play_anime(&self, anime: &Anime, episode: u32, start: StartAt) -> Result<PlayResult, PlayError> {
        // hook
        if let Some(hook) = Config::global().player.launching_hook.clone()
            && let Err(e) = self.run_command(&hook, anime, episode, None, None)
        {
            eprintln!("Failed to run launching hook: {}", e);
        };

        ratatui::restore();


        // keep `resolved` alive until mpv is done, it holds the HLS relay the stream may go through
        let resolved = self.resolve(anime, episode)?;
        // options go in front, the stream URL has to stay last
        let args: Vec<String> = start.mpv_args().into_iter().chain(resolved.mpv_args.iter().cloned()).collect();
        let loc = args.as_slice();

        // hook
        if let Some(hook) = Config::global().player.pre_playback_hook.clone()
            && let Err(e) = self.run_command(&hook, anime, episode, Some(loc), None)
        {
            eprintln!("Failed to run pre-playback hook: {}", e);
        };

        let result = if Config::global().player.disable_default_player {
            PlayResult {
                current_time: "00:00:00".to_string(),
                total_time: "00:00:00".to_string(),
                is_completed: false,
                fully_watched: false,
                percentage: 0,
                episode,
            }
        } else {
            // shown until mpv exits
            let _presence = discord::Presence::start(anime, episode);
            self.video_player.play(loc, episode)?
        };

        // hook
        if let Some(hook) = Config::global().player.post_playback_hook.clone()
            && let Err(e) = self.run_command(&hook, anime, episode, Some(loc), Some(&result))
        {
            eprintln!("Failed to run post-playback hook: {}", e);
        };

        // mark as completed
        if Config::global().player.always_complete_episode {
            return Ok(PlayResult {
                current_time: "00:00:00".to_string(),
                total_time: "00:00:00".to_string(),
                is_completed: true,
                fully_watched: true,
                percentage: 100,
                episode,
            });
        }

        Ok(result)
    }

    /// Finds the episode through ani-cli-rs and returns the arguments mpv should be started with.
    fn resolve(&self, anime: &Anime, episode: u32) -> Result<provider::Resolved, PlayError> {
        // search by the main title first, the english one is the fallback. Results are
        // compared against every title MAL has, since a catalog may use any of them.
        let known = |title: &String| !title.is_empty() && !title.eq_ignore_ascii_case("n/a");
        let mut queries = vec![anime.title.clone()];
        queries.push(anime.alternative_titles.en.clone());
        queries.retain(known);
        queries.dedup();

        let mut candidates = queries.clone();
        candidates.extend(anime.alternative_titles.synonyms.iter().filter(|t| known(t)).cloned());
        candidates.push(anime.alternative_titles.ja.clone());
        candidates.retain(known);

        provider::resolve(provider::Request {
            queries,
            candidates,
            episode,
            dub: DUB.load(Ordering::Relaxed) || Config::global().dub.unwrap_or(false),
            allow_adult: provider::allow_adult(),
            provider: provider::configured_provider(),
            quality: provider::quality(),
            ignore_host_lists: provider::ignore_host_lists(),
        })
    }

    fn run_command(
        &self,
        command: &str,
        anime: &Anime,
        episode: u32,
        mpv_args: Option<&[String]>,
        result: Option<&PlayResult>,
    ) -> Result<(), String> {
        // any other {key} is the value of --key= in the mpv arguments from ani-cli-rs. a key that
        // isn't there stays as written, it may be shell syntax like awk's {print}
        let key_regex = Regex::new(r"\{([a-z0-9_-]+)\}").unwrap();
        let cmd = key_regex.replace_all(command, |caps: &regex::Captures| {
            let value = match &caps[1] {
                "title" => anime.title.clone(),
                "episode" => episode.to_string(),
                "url" => mpv_args.map(mpv_url).unwrap_or("").to_string(),
                "referer" | "referrer" => mpv_flag(mpv_args, "referrer").unwrap_or("").to_string(),
                "current_time" => result.map(|r| r.current_time.clone()).unwrap_or_default(),
                "total_time" => result.map(|r| r.total_time.clone()).unwrap_or_default(),
                "percentage" => result.map(|r| r.percentage.to_string()).unwrap_or_default(),
                "is_completed" => result.map(|r| r.is_completed.to_string()).unwrap_or_default(),
                "fully_watched" => result.map(|r| r.fully_watched.to_string()).unwrap_or_default(),
                key => match mpv_flag(mpv_args, key) {
                    Some(value) => value.to_string(),
                    None => return caps[0].to_string(),
                },
            };
            escape(value.into()).to_string()
        });

        #[cfg(unix)]
        let status = Command::new("sh")
            .arg("-c")
            .arg(cmd.as_ref())
            .status()
            .map_err(|e| format!("Failed to run hook: {}", e))?;

        #[cfg(windows)]
        let status = Command::new("cmd")
            .arg("/C")
            .arg(cmd.as_ref())
            .status()
            .map_err(|e| format!("Failed to run hook: {}", e))?;

        if !status.success() {
            return Err(format!("Hook exited with status: {:?}", status.code()));
        }

        Ok(())
    }
}
