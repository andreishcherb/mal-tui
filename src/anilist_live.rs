//! Airing countdowns and recommendations from AniList, looked up by MAL id without a login.
//!
//! Drawing code only ever reads the cache. Anything missing is queued for a background
//! thread, which asks for the queued ids together and then has the screen redrawn.

use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, OnceLock, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crate::app::Event;

const API: &str = "https://graphql.anilist.co";
const AIRING: &str = "query ($ids: [Int]) { Page(perPage: 50) { media(idMal_in: $ids, type: ANIME) \
    { idMal nextAiringEpisode { episode airingAt } } } }";
const RECOMMENDED: &str = "query ($id: Int) { Media(idMal: $id, type: ANIME) \
    { recommendations(sort: RATING_DESC, perPage: 10) { nodes { mediaRecommendation \
    { idMal type title { romaji english } } } } } }";

const CAST: &str = "query ($id: Int) { Media(idMal: $id, type: ANIME) \
    { characters(sort: [ROLE, RELEVANCE], perPage: 25) { edges { role \
    node { id name { full } image { medium } } \
    japanese: voiceActors(language: JAPANESE) { id name { full } image { medium } } \
    english: voiceActors(language: ENGLISH) { id name { full } image { medium } } } } } }";

const REVIEWS: &str = "query ($id: Int) { Media(idMal: $id, type: ANIME) \
    { reviews(sort: RATING_DESC, perPage: 10) { nodes { score body(asHtml: false) user { name } } } } }";
// MAL's own API has no reviews. Tenrai is a public, Jikan-compatible mirror
const MAL_REVIEWS: &str = "https://api.tenrai.org/v1/anime";

const KEEP: Duration = Duration::from_secs(30 * 60);
// also how long a request that is still on its way, or failed, is left alone
const RETRY: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Airing(usize),
    Recommended(usize),
    Cast(usize),
    Reviews(usize, Source),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Source {
    #[default]
    Mal,
    AniList,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub author: String,
    /// as the site gives it: out of 10 on MAL, out of 100 on AniList
    pub score: u64,
    pub text: String,
    /// the whole review is marked as a spoiler (MAL)
    pub spoiler: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Recommendation {
    pub mal_id: usize,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    /// the next episode and when it airs, as a unix time
    Airing(Option<(u32, i64)>),
    Recommended(Vec<Recommendation>),
    Cast(Vec<CastMember>),
    Reviews(Vec<Review>),
}

/// A character or a voice actor.
#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub id: usize,
    pub name: String,
    pub image: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CastMember {
    pub character: Person,
    /// "Main", "Supporting" or "Background"
    pub role: String,
    pub japanese: Option<Person>,
    pub english: Option<Person>,
}

#[derive(Debug, PartialEq)]
pub enum Fetched<T> {
    Loading,
    Failed,
    Ready(T),
}

#[derive(Debug, PartialEq)]
pub enum Recommendations {
    Loading,
    Failed,
    Ready(Vec<Recommendation>),
}

struct Entry {
    asked: Instant,
    value: Option<Value>,
    failed: bool,
}

static CACHE: LazyLock<Mutex<HashMap<Key, Entry>>> = LazyLock::new(Default::default);
static QUEUE: OnceLock<mpsc::Sender<Key>> = OnceLock::new();

/// Starts the background thread. Without it (in tests) nothing is ever asked.
pub fn start(app: mpsc::Sender<Event>) {
    let (sender, queued) = mpsc::channel();
    if QUEUE.set(sender).is_err() {
        return;
    }
    thread::spawn(move || {
        while let Ok(first) = queued.recv() {
            // a screen full of anime asks all at once, so wait a moment for the rest
            thread::sleep(Duration::from_millis(200));
            let keys: Vec<Key> = std::iter::once(first).chain(queued.try_iter()).collect();
            let ids: Vec<usize> = keys
                .iter()
                .filter_map(|k| match k {
                    Key::Airing(id) => Some(*id),
                    _ => None,
                })
                .collect();
            for chunk in ids.chunks(50) {
                store_airing(chunk, ask(AIRING, serde_json::json!({ "ids": chunk })));
                app.send(Event::Rerender).ok();
            }
            for key in keys {
                if let Key::Recommended(id) = key {
                    let answer = ask(RECOMMENDED, serde_json::json!({ "id": id }));
                    store(key, answer.and_then(parse_recommended).map(Value::Recommended));
                    app.send(Event::Rerender).ok();
                } else if let Key::Reviews(id, source) = key {
                    let answer = match source {
                        Source::Mal => ask_mal_reviews(id).and_then(parse_mal_reviews),
                        Source::AniList => ask(REVIEWS, serde_json::json!({ "id": id }))
                            .and_then(parse_anilist_reviews),
                    };
                    store(key, answer.map(Value::Reviews));
                    app.send(Event::Rerender).ok();
                } else if let Key::Cast(id) = key {
                    let answer = ask(CAST, serde_json::json!({ "id": id }));
                    store(key, answer.and_then(parse_cast).map(Value::Cast));
                    app.send(Event::Rerender).ok();
                }
            }
        }
    });
}

// the cached value, queueing the key when it is missing or old
fn lookup(key: Key) -> (Option<Value>, bool) {
    let Some(queue) = QUEUE.get() else {
        return (None, false);
    };
    let mut cache = CACHE.lock().unwrap();
    let due = cache.get(&key).is_none_or(|e| {
        let limit = if e.failed || e.value.is_none() { RETRY } else { KEEP };
        e.asked.elapsed() >= limit
    });
    if due {
        let entry = cache.entry(key).or_insert(Entry { asked: Instant::now(), value: None, failed: false });
        entry.asked = Instant::now();
        entry.failed = false;
        queue.send(key).ok();
    }
    cache.get(&key).map_or((None, false), |e| (e.value.clone(), e.failed))
}

// a failure keeps whatever was known before
fn store(key: Key, value: Option<Value>) {
    let mut cache = CACHE.lock().unwrap();
    let entry = cache.entry(key).or_insert(Entry { asked: Instant::now(), value: None, failed: false });
    entry.asked = Instant::now();
    entry.failed = value.is_none();
    if value.is_some() {
        entry.value = value;
    }
}

fn store_airing(ids: &[usize], answer: Option<serde_json::Value>) {
    let found = answer.and_then(parse_airing);
    for id in ids {
        // an id AniList didn't return simply has nothing scheduled
        let value = found.as_ref().map(|f| Value::Airing(f.get(id).copied()));
        store(Key::Airing(*id), value);
    }
}

pub(crate) fn ask(query: &str, variables: serde_json::Value) -> Option<serde_json::Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .into();
    let body = serde_json::json!({ "query": query, "variables": variables });
    agent.post(API).send_json(&body).ok()?.body_mut().read_json().ok()
}

fn ask_mal_reviews(mal_id: usize) -> Option<serde_json::Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .build()
        .into();
    agent.get(format!("{MAL_REVIEWS}/{mal_id}/reviews")).call().ok()?.body_mut().read_json().ok()
}

fn parse_mal_reviews(answer: serde_json::Value) -> Option<Vec<Review>> {
    let data = answer.get("data")?.as_array()?;
    Some(
        data.iter()
            .filter_map(|r| {
                Some(Review {
                    author: r.pointer("/user/username")?.as_str()?.to_string(),
                    score: r.get("score").and_then(|s| s.as_u64()).unwrap_or(0),
                    text: r.get("review")?.as_str()?.to_string(),
                    spoiler: r.get("is_spoiler").and_then(|s| s.as_bool()).unwrap_or(false),
                })
            })
            .collect(),
    )
}

fn parse_anilist_reviews(answer: serde_json::Value) -> Option<Vec<Review>> {
    let nodes = answer.pointer("/data/Media/reviews/nodes")?.as_array()?;
    Some(
        nodes
            .iter()
            .filter_map(|r| {
                Some(Review {
                    author: r.pointer("/user/name")?.as_str()?.to_string(),
                    score: r.get("score").and_then(|s| s.as_u64()).unwrap_or(0),
                    text: r.get("body")?.as_str()?.replace("<br>", "\n"),
                    spoiler: false,
                })
            })
            .collect(),
    )
}

pub fn reviews(mal_id: usize, source: Source) -> Fetched<Vec<Review>> {
    match lookup(Key::Reviews(mal_id, source)) {
        (Some(Value::Reviews(list)), _) => Fetched::Ready(list),
        (_, true) => Fetched::Failed,
        _ => Fetched::Loading,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AiringMedia {
    id_mal: Option<usize>,
    next_airing_episode: Option<NextEpisode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NextEpisode {
    episode: u32,
    airing_at: i64,
}

fn parse_airing(answer: serde_json::Value) -> Option<HashMap<usize, (u32, i64)>> {
    let media = answer.pointer("/data/Page/media")?.clone();
    let media: Vec<AiringMedia> = serde_json::from_value(media).ok()?;
    Some(
        media
            .into_iter()
            .filter_map(|m| {
                let next = m.next_airing_episode?;
                Some((m.id_mal?, (next.episode, next.airing_at)))
            })
            .collect(),
    )
}

fn parse_recommended(answer: serde_json::Value) -> Option<Vec<Recommendation>> {
    let nodes = answer.pointer("/data/Media/recommendations/nodes")?.as_array()?;
    Some(
        nodes
            .iter()
            .filter_map(|node| {
                let media = node.get("mediaRecommendation")?;
                // without a MAL id it can't be opened here
                let mal_id = media.get("idMal")?.as_u64()? as usize;
                if media.get("type")?.as_str()? != "ANIME" {
                    return None;
                }
                let title = ["english", "romaji"]
                    .iter()
                    .find_map(|k| media.pointer(&format!("/title/{k}"))?.as_str())?;
                Some(Recommendation { mal_id, title: title.to_string() })
            })
            .collect(),
    )
}

fn parse_person(value: &serde_json::Value) -> Option<Person> {
    Some(Person {
        id: value.get("id")?.as_u64()? as usize,
        name: value.pointer("/name/full")?.as_str()?.to_string(),
        image: value.pointer("/image/medium").and_then(|v| v.as_str()).map(str::to_string),
    })
}

fn parse_cast(answer: serde_json::Value) -> Option<Vec<CastMember>> {
    let edges = answer.pointer("/data/Media/characters/edges")?.as_array()?;
    let first = |edge: &serde_json::Value, key: &str| parse_person(edge.get(key)?.get(0)?);
    Some(
        edges
            .iter()
            .filter_map(|edge| {
                let role = edge.get("role").and_then(|r| r.as_str()).unwrap_or_default();
                let mut role = role.to_lowercase();
                if let Some(initial) = role.get_mut(0..1) {
                    initial.make_ascii_uppercase();
                }
                Some(CastMember {
                    character: parse_person(edge.get("node")?)?,
                    role,
                    japanese: first(edge, "japanese"),
                    english: first(edge, "english"),
                })
            })
            .collect(),
    )
}

pub fn cast(mal_id: usize) -> Fetched<Vec<CastMember>> {
    match lookup(Key::Cast(mal_id)) {
        (Some(Value::Cast(list)), _) => Fetched::Ready(list),
        (_, true) => Fetched::Failed,
        _ => Fetched::Loading,
    }
}

fn until(airing_at: i64, now: i64) -> String {
    let minutes = (airing_at - now + 59) / 60;
    match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
        _ if airing_at <= now => "aired".to_string(),
        (0, 0, m) => format!("in {m}m"),
        (0, h, m) => format!("in {h}h {m}m"),
        (d, h, _) => format!("in {d}d {h}h"),
    }
}

/// The next episode and how long until it airs, such as (9, "in 2d 4h").
pub fn countdown(mal_id: usize, status: &str) -> Option<(u32, String)> {
    if status == "finished" {
        return None;
    }
    match lookup(Key::Airing(mal_id)).0 {
        Some(Value::Airing(Some((episode, at)))) => {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
            Some((episode, until(at, now)))
        }
        _ => None,
    }
}

pub fn recommendations(mal_id: usize) -> Recommendations {
    match lookup(Key::Recommended(mal_id)) {
        (Some(Value::Recommended(list)), _) => Recommendations::Ready(list),
        (_, true) => Recommendations::Failed,
        _ => Recommendations::Loading,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_cast_is_read_with_missing_voices_and_pictures() {
        let answer = json!({"data":{"Media":{"characters":{"edges":[{
            "role":"MAIN",
            "node":{"id":1,"name":{"full":"A"},"image":{"medium":null}},
            "japanese":[{"id":2,"name":{"full":"B"},"image":{"medium":"https://x/b.jpg"}}],
            "english":[]}]}}}});
        let cast = parse_cast(answer).unwrap();
        assert_eq!((cast[0].role.as_str(), cast[0].character.image.as_deref()), ("Main", None));
        assert_eq!(cast[0].japanese.as_ref().map(|p| p.name.as_str()), Some("B"));
        assert!(cast[0].english.is_none());
    }

    #[test]
    fn reviews_are_read_from_both_sites() {
        let mal = parse_mal_reviews(json!({"data":[
            {"user":{"username":"a"},"score":8,"review":"Good","is_spoiler":true}]})).unwrap();
        assert_eq!((mal[0].score, mal[0].spoiler), (8, true));
        let anilist = parse_anilist_reviews(json!({"data":{"Media":{"reviews":{"nodes":[
            {"user":{"name":"b"},"score":75,"body":"one<br>two"}]}}}})).unwrap();
        assert_eq!(anilist[0].text, "one\ntwo");
        assert_eq!(parse_mal_reviews(json!({"error":"down"})), None);
    }

    #[test]
    fn countdowns_read_naturally() {
        assert_eq!(until(2 * 86400 + 4 * 3600, 0), "in 2d 4h");
        assert_eq!(until(5 * 3600 + 12 * 60, 0), "in 5h 12m");
        assert_eq!(until(30, 0), "in 1m");
        assert_eq!(until(10, 20), "aired");
    }

    #[test]
    fn airing_answers_are_read_by_mal_id() {
        let answer = json!({"data":{"Page":{"media":[
            {"idMal":1,"nextAiringEpisode":{"episode":9,"airingAt":100}},
            {"idMal":2,"nextAiringEpisode":null}]}}});
        assert_eq!(parse_airing(answer), Some(HashMap::from([(1, (9, 100))])));
        assert_eq!(parse_airing(json!({"errors":[]})), None);
    }

    #[test]
    fn only_anime_with_a_mal_id_are_recommended() {
        let rec = |id: serde_json::Value, kind: &str| {
            json!({"mediaRecommendation":{"idMal":id,"type":kind,"title":{"romaji":"R","english":null}}})
        };
        let answer = json!({"data":{"Media":{"recommendations":{"nodes":[
            rec(json!(5), "ANIME"), rec(json!(null), "ANIME"), rec(json!(6), "MANGA"),
            {"mediaRecommendation":null}]}}}});
        assert_eq!(parse_recommended(answer), Some(vec![Recommendation { mal_id: 5, title: "R".into() }]));
    }
}
