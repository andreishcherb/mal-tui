//! Episode resolution through [ani-cli-rs](https://github.com/vorlie/ani-cli-rs), used as a
//! library (`ani_lib`) rather than as a subprocess.
//!
//! The flow is the one `ani-cli-rs play` runs: search the catalog, pick the best matching
//! result, list its episodes, resolve the stream links, pick a quality, and (for streams that
//! need it) put them behind the loopback HLS relay. Instead of launching a player, the exact
//! mpv arguments are handed back so mal-tui can run its own hooks and track playback progress.
//!
//! The relay only lives as long as the [`Resolved`] value holds it, so that value has to be kept
//! around until mpv has exited.

use std::{
    future::Future,
    sync::{OnceLock, mpsc},
};

use ani_lib::{
    AniError, AnikotoClient, AnikotoCzClient, CatalogProvider, ErrorReport, HlsRelay,
    Player as AniPlayer, PlayerKind, PlayerOptions, SearchOptions, SearchResult, StreamLink,
    TranslationType, choose_quality, expand_episode_selection, force_hls_relay,
    relay_stream_without_hls_subtitles, requires_hls_relay,
};
use tokio::runtime::{Builder, Runtime};

use super::PlayError;
use crate::config::Config;

/// What the user asked to play, with everything already resolved from config / environment.
pub struct Request {
    /// Titles to search for, in order. The next one is only tried when a search finds nothing.
    pub queries: Vec<String>,
    /// Titles the search results are compared against to pick the right one.
    pub candidates: Vec<String>,
    pub episode: u32,
    pub dub: bool,
    pub allow_adult: bool,
    pub provider: CatalogProvider,
    /// `best`, `worst` or a resolution such as `1080p`.
    pub quality: String,
    /// Skip the host allowlist and send every HLS stream through the relay.
    pub ignore_host_lists: bool,
}

/// A resolved episode, ready for mpv.
pub struct Resolved {
    /// The arguments mpv should be started with. The stream URL is the last one.
    pub mpv_args: Vec<String>,
    /// Keeps the loopback HLS relay (if the stream needs one) serving until dropped.
    _relay: Option<HlsRelay>,
}

/// Resolves an episode. Blocks until done, which is fine since the TUI is suspended while
/// playing anyway.
pub fn resolve(request: Request) -> Result<Resolved, PlayError> {
    block_on(resolve_async(request))?.map_err(to_play_error)
}

async fn resolve_async(request: Request) -> Result<Resolved, AniError> {
    let mode = if request.dub {
        TranslationType::Dub
    } else {
        TranslationType::Sub
    };
    let client = Client::new(request.provider)?;
    let options = SearchOptions {
        allow_adult: request.allow_adult,
        ..SearchOptions::default()
    };

    // The progress lines are printed to the terminal, which is in normal mode while we resolve.
    println!(
        "ani-cli-rs: searching {} ({mode})",
        request.provider
    );
    let mut results = Vec::new();
    for query in &request.queries {
        match client.search(query, mode, options).await {
            Ok(found) if !found.is_empty() => {
                results = found;
                break;
            }
            // nothing under this title, try the next one
            Ok(_) | Err(AniError::NoSearchResults) => {}
            Err(error) => return Err(error),
        }
    }
    // The catalog can list a show more than once (renamed, split into parts, ...) and the closest
    // name isn't always the entry that has the episode. Try the matches in order of closeness.
    let ranked = ranked_matches(&results, &request.candidates);
    if ranked.is_empty() {
        return Err(AniError::NoSearchResults);
    }
    let wanted = request.episode.to_string();
    let mut failure = None;
    let mut chosen = None;
    for show in ranked.into_iter().take(MAX_ENTRIES_TRIED) {
        println!("ani-cli-rs: trying \"{}\"", show.name);
        let available = match client.episodes(&show.id, mode).await {
            Ok(available) => available,
            // this entry has no episodes at all, another one may
            Err(error @ AniError::NoEpisodesAvailable { .. }) => {
                failure.get_or_insert(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        match expand_episode_selection(&wanted, &available) {
            Ok(selected) => match selected.into_iter().next() {
                Some(episode) => {
                    chosen = Some((show, episode));
                    break;
                }
                None => {
                    failure.get_or_insert(AniError::NoEpisodesAvailable {
                        anime: Some(show.name.clone()),
                    });
                }
            },
            Err(error) => {
                println!(
                    "ani-cli-rs: \"{}\" has no episode {wanted} (it lists {})",
                    show.name,
                    describe_range(&available)
                );
                failure.get_or_insert(error);
            }
        }
    }
    let (show, episode) = chosen.ok_or_else(|| failure.unwrap_or(AniError::NoSearchResults))?;

    println!("ani-cli-rs: resolving episode {episode}");
    let streams = client.streams(&show.id, &episode, mode).await?;
    let stream = choose_quality(&streams, &request.quality)
        .cloned()
        .ok_or_else(|| AniError::NoPlayableSources {
            anime: Some(show.name.clone()),
            episode: Some(episode.clone()),
            mode: Some(mode.to_string()),
        })?;

    let needs_relay = if request.ignore_host_lists {
        force_hls_relay(&stream)
    } else {
        requires_hls_relay(&stream)
    };
    let (relay, stream) = if needs_relay {
        let (relay, local) = relay_stream_without_hls_subtitles(&stream).await?;
        (Some(relay), local)
    } else {
        (None, stream)
    };

    Ok(Resolved {
        mpv_args: mpv_args(&stream, &format!("{} Episode {episode}", show.name)),
        _relay: relay,
    })
}

/// The mpv arguments ani-cli-rs itself would use for this stream.
fn mpv_args(stream: &StreamLink, title: &str) -> Vec<String> {
    AniPlayer::new(PlayerOptions {
        executable: "mpv".into(),
        kind: PlayerKind::Mpv,
        no_detach: true,
        exit_after_play: true,
        force_hls_relay: false,
    })
    .command_args(stream, title)
}

/// The catalog to use: `ANI_CLI_RS_PROVIDER`, then the `provider` config key, then ani-cli-rs'
/// own default. An unknown name is reported and ignored.
pub fn configured_provider() -> CatalogProvider {
    let from_env = std::env::var("ANI_CLI_RS_PROVIDER").ok();
    let from_config = Config::try_global().and_then(|config| config.provider.clone());
    match from_env.or(from_config) {
        Some(name) => name.parse().unwrap_or_else(|_| {
            eprintln!("unknown provider \"{name}\", expected anikoto or anikoto2");
            CatalogProvider::default()
        }),
        None => CatalogProvider::default(),
    }
}

/// Adult titles are searched when NSFW is allowed in the config (it is by default), or when
/// ani-cli-rs' own `ANI_CLI_ALLOW_ADULT` is set.
pub fn allow_adult() -> bool {
    let from_env = std::env::var("ANI_CLI_ALLOW_ADULT")
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    from_env
        || Config::try_global()
            .and_then(|config| config.allow_nsfw)
            .unwrap_or(false)
}

/// Same variable ani-cli-rs reads, `best` when unset.
pub fn quality() -> String {
    std::env::var("ANI_CLI_QUALITY").unwrap_or_else(|_| "best".to_string())
}

/// Same variable ani-cli-rs reads.
pub fn ignore_host_lists() -> bool {
    std::env::var("ANI_CLI_IGNORE_HOST_LISTS")
        .map(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// The two ani-cli-rs catalogs behind one type.
enum Client {
    Anikoto(AnikotoClient),
    Anikoto2(AnikotoCzClient),
}

impl Client {
    fn new(provider: CatalogProvider) -> Result<Self, AniError> {
        Ok(match provider {
            CatalogProvider::Anikoto => Self::Anikoto(AnikotoClient::new()?),
            CatalogProvider::Anikoto2 => Self::Anikoto2(AnikotoCzClient::new()?),
        })
    }

    async fn search(
        &self,
        query: &str,
        mode: TranslationType,
        options: SearchOptions,
    ) -> Result<Vec<SearchResult>, AniError> {
        match self {
            Self::Anikoto(client) => client.search_with_options(query, mode, options).await,
            Self::Anikoto2(client) => client.search_with_options(query, mode, options).await,
        }
    }

    async fn episodes(&self, show_id: &str, mode: TranslationType) -> Result<Vec<String>, AniError> {
        match self {
            Self::Anikoto(client) => client.episodes(show_id, mode).await,
            Self::Anikoto2(client) => client.episodes(show_id, mode).await,
        }
    }

    async fn streams(
        &self,
        show_id: &str,
        episode: &str,
        mode: TranslationType,
    ) -> Result<Vec<StreamLink>, AniError> {
        match self {
            Self::Anikoto(client) => client.streams(show_id, episode, mode).await,
            Self::Anikoto2(client) => client.streams(show_id, episode, mode).await,
        }
    }
}

/// How many catalog entries are tried before giving up on an episode.
const MAX_ENTRIES_TRIED: usize = 4;

/// The search results ordered by how close their name is to any of the candidate titles,
/// closest first. Equally close results keep the order the catalog returned them in.
fn ranked_matches<'a>(results: &'a [SearchResult], candidates: &[String]) -> Vec<&'a SearchResult> {
    let candidates: Vec<String> = candidates.iter().map(|title| title.to_lowercase()).collect();
    let mut ranked: Vec<&SearchResult> = results.iter().collect();
    ranked.sort_by_key(|result| {
        let name = result.name.to_lowercase();
        candidates
            .iter()
            .map(|candidate| levenshtein(&name, candidate))
            .min()
            .unwrap_or(usize::MAX)
    });
    ranked
}

/// The closest match, if there is one.
#[cfg(test)]
fn best_match<'a>(results: &'a [SearchResult], candidates: &[String]) -> Option<&'a SearchResult> {
    ranked_matches(results, candidates).into_iter().next()
}

/// "1 to 5" style summary of the episode numbers an entry lists, for error output.
fn describe_range(episodes: &[String]) -> String {
    match (episodes.first(), episodes.last()) {
        (Some(first), Some(last)) if first != last => {
            format!("{} episodes, {first} to {last}", episodes.len())
        }
        (Some(only), _) => format!("episode {only}"),
        _ => "no episodes".to_string(),
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, &ca) in a.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, &cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != cb);
            current.push(substitution.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

/// A readable failure with ani-cli-rs' stable error code, so it can be reported upstream.
fn to_play_error(error: AniError) -> PlayError {
    let report = ErrorReport::from_error(&error);
    let mut message = format!("[{}] {}: {}", report.code.id(), report.title, report.message);
    if let Some(help) = &report.help {
        message.push_str(&format!("\n{help}"));
    }
    match error {
        AniError::NoSearchResults
        | AniError::NoEpisodesAvailable { .. }
        | AniError::InvalidEpisodeSelection { .. }
        | AniError::NoPlayableSources { .. } => PlayError::NoResults(message),
        _ => PlayError::Other(message),
    }
}

/// ani-cli-rs' async API (and the HLS relay's server task) need a runtime that keeps running
/// while mpv is playing, which is long after `resolve` returned. mal-tui calls into the player
/// from its own runtime's thread, where a second runtime can neither be entered with `block_on`
/// nor dropped, so one is kept for the whole process and futures are handed to it.
fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ani-cli-rs")
            .enable_all()
            .build()
            .expect("failed to start the ani-cli-rs runtime")
    })
}

/// Runs a future on [`runtime`] and waits for its result.
fn block_on<F>(future: F) -> Result<F::Output, PlayError>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (sender, receiver) = mpsc::sync_channel(1);
    runtime().spawn(async move {
        let _ = sender.send(future.await);
    });
    receiver
        .recv()
        .map_err(|_| PlayError::Other("the ani-cli-rs task stopped unexpectedly".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(name: &str) -> SearchResult {
        SearchResult {
            id: format!("anikoto2:{name}"),
            name: name.to_string(),
            episodes: 12.0,
            provider: CatalogProvider::Anikoto2,
        }
    }

    fn titles(titles: &[&str]) -> Vec<String> {
        titles.iter().map(|title| title.to_string()).collect()
    }

    #[test]
    fn levenshtein_counts_edits() {
        assert_eq!(levenshtein("", ""), 0);
        assert_eq!(levenshtein("abc", ""), 3);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("same", "same"), 0);
        assert_eq!(levenshtein("añb", "anb"), 1);
    }

    #[test]
    fn picks_the_closest_title() {
        let results = [
            result("Sword Art Online: Alicization"),
            result("Sword Art Online"),
            result("Sword Art Online II"),
        ];
        let best = best_match(&results, &titles(&["Sword Art Online"])).unwrap();
        assert_eq!(best.name, "Sword Art Online");
    }

    #[test]
    fn matching_ignores_case() {
        let results = [result("ONE PIECE FILM: RED"), result("One Piece")];
        let best = best_match(&results, &titles(&["one piece"])).unwrap();
        assert_eq!(best.name, "One Piece");
    }

    #[test]
    fn any_candidate_title_can_match() {
        // MAL calls it "Sousou no Frieren", the catalog uses the English name
        let results = [
            result("Frieren: Beyond Journey's End"),
            result("Sousou no Frieren Mini Anime"),
        ];
        let candidates = titles(&["Sousou no Frieren", "Frieren: Beyond Journey's End"]);
        let best = best_match(&results, &candidates).unwrap();
        assert_eq!(best.name, "Frieren: Beyond Journey's End");
    }

    #[test]
    fn ties_go_to_the_first_result() {
        let results = [result("Naruto"), result("Naruto")];
        let best = best_match(&results, &titles(&["Naruto"])).unwrap();
        assert!(std::ptr::eq(best, &results[0]));
    }

    #[test]
    fn ranking_orders_every_result_by_closeness() {
        let results = [
            result("Steel Ball Run (Dub)"),
            result("Steel Ball Run: JoJo's Bizarre Adventure"),
            result("JoJo's Bizarre Adventure: Steel Ball Run"),
        ];
        let ranked = ranked_matches(&results, &titles(&["Steel Ball Run: JoJo's Bizarre Adventure"]));
        let names: Vec<&str> = ranked.iter().map(|result| result.name.as_str()).collect();
        assert_eq!(names[0], "Steel Ball Run: JoJo's Bizarre Adventure");
        assert_eq!(ranked.len(), 3, "nothing is dropped, later entries are fallbacks");
    }

    #[test]
    fn episode_ranges_are_described() {
        let list = |n: usize| (1..=n).map(|i| i.to_string()).collect::<Vec<_>>();
        assert_eq!(describe_range(&list(5)), "5 episodes, 1 to 5");
        assert_eq!(describe_range(&list(1)), "episode 1");
        assert_eq!(describe_range(&[]), "no episodes");
    }

    #[test]
    fn no_results_means_no_match() {
        assert!(best_match(&[], &titles(&["anything"])).is_none());
    }

    #[test]
    fn mpv_arguments_end_with_the_url_and_keep_the_referrer() {
        let stream = StreamLink {
            url: "https://media.example/a.m3u8".into(),
            resolution: "1080p".into(),
            hls: true,
            provider: "Default".into(),
            downloadable: true,
            headers: ani_lib::RequestHeaders {
                referer: Some("https://ref.example/".into()),
                ..Default::default()
            },
            subtitles: vec![ani_lib::SubtitleTrack {
                label: "English".into(),
                url: "https://media.example/en.vtt".into(),
                default: true,
            }],
        };
        let args = mpv_args(&stream, "Frieren Episode 1");

        assert_eq!(args.last().map(String::as_str), Some("https://media.example/a.m3u8"));
        assert!(args.contains(&"--referrer=https://ref.example/".to_string()));
        assert!(args.contains(&"--sub-file=https://media.example/en.vtt".to_string()));
        assert!(args.contains(&"--force-media-title=Frieren Episode 1".to_string()));
    }

    #[test]
    fn expected_failures_are_reported_as_missing_episodes() {
        assert!(matches!(
            to_play_error(AniError::NoSearchResults),
            PlayError::NoResults(message) if message.starts_with("[ACL-")
        ));
        assert!(matches!(
            to_play_error(AniError::EmptySearchQuery),
            PlayError::Other(_)
        ));
    }

    /// mal-tui calls into the player from inside its own tokio runtime, which is the case that
    /// panics if a second runtime is entered or dropped there.
    #[tokio::test(flavor = "multi_thread")]
    async fn resolving_works_from_inside_another_runtime() {
        assert_eq!(block_on(async { 6 * 7 }).unwrap(), 42);
        // and again, the runtime is shared and must survive its first use
        assert_eq!(block_on(async { "again" }).unwrap(), "again");
    }

    #[test]
    fn resolving_works_without_a_runtime() {
        assert_eq!(block_on(async { 1 + 1 }).unwrap(), 2);
    }
}
