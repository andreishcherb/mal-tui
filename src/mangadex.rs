// A small MangaDex client, used to read manga in the terminal.
//
// MAL only tracks manga, it has no chapters. MangaDex does, and it keeps the MAL id of
// each manga in its `links`, so a MAL entry can be matched exactly. Reading a chapter takes
// three requests: find the manga, list its chapters, and ask where the pages of one chapter
// are stored (MangaDex serves them from its own network, the "at-home" servers).

use crate::mal::network::send_request;
use serde::Deserialize;
use std::collections::HashMap;

const API: &str = "https://api.mangadex.org";
// MangaDex wants an identifying User-Agent, and turns away generic library ones
const USER_AGENT: &str = concat!("mal-tui/", env!("CARGO_PKG_VERSION"));
// chapters per request (MangaDex allows 500 at most), and a stop for runaway paging
const FEED_PAGE: usize = 500;
const MAX_CHAPTERS: usize = 10_000;
// titles to search with before giving up
const MAX_QUERIES: usize = 3;

pub fn headers() -> Vec<(String, String)> {
    vec![("User-Agent".to_string(), USER_AGENT.to_string())]
}

/// One readable chapter.
#[derive(Debug, Clone, PartialEq)]
pub struct Chapter {
    pub id: String,
    /// the chapter number, when it has one (oneshots don't)
    pub number: Option<f32>,
    /// how the chapter is shown: "12", "12.5" or "Oneshot"
    pub label: String,
    pub title: String,
    pub pages: u32,
}

impl Chapter {
    /// What reading this chapter counts for on MAL, which numbers chapters in whole steps.
    pub fn read_up_to(&self) -> u32 {
        match self.number {
            Some(n) if n >= 0.0 => n.floor() as u32,
            Some(_) => 0,
            None => 1, // a oneshot is the manga's single chapter
        }
    }
}

/// Somewhere to read a manga officially, to be opened in a browser.
#[derive(Debug, Clone, PartialEq)]
pub struct OfficialLink {
    /// what it is and which site it leads to
    pub label: String,
    pub url: String,
}

/// What MangaDex knows about one manga in one language.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listing {
    /// the chapters that can be read here
    pub chapters: Vec<Chapter>,
    /// chapters hosted by an official service: number and address
    pub external: Vec<(Option<f32>, String)>,
    /// the manga's own official pages
    pub links: Vec<OfficialLink>,
    /// why MangaDex has nothing, when only links could be found elsewhere
    pub problem: Option<String>,
}

/// A manga found by `find_manga`.
pub struct Found {
    pub id: String,
    pub links: Vec<OfficialLink>,
}

// The addresses are user-edited data, so only web pages are ever handed to the system.
pub fn web_link(what: &str, url: &str) -> Option<OfficialLink> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.trim_start_matches("www.").to_string();
    Some(OfficialLink { label: format!("{what} on {host}"), url: parsed.to_string() })
}

fn manga_links(links: Option<&HashMap<String, String>>) -> Vec<OfficialLink> {
    [("engtl", "Official English release"), ("raw", "Original release")]
        .iter()
        .filter_map(|(key, what)| web_link(what, links?.get(*key)?))
        .collect()
}

fn external_chapters(items: &[FeedItem]) -> Vec<(Option<f32>, String)> {
    items
        .iter()
        .filter_map(|item| {
            let a = &item.attributes;
            let number = a.chapter.as_deref().and_then(|c| c.trim().parse::<f32>().ok());
            Some((number, a.external_url.clone()?))
        })
        .collect()
}

/// The links worth offering, best first: the official page of the next unread chapter,
/// then the manga's own official pages.
pub fn official_links(listing: &Listing, chapters_read: u32) -> Vec<OfficialLink> {
    let next = listing
        .external
        .iter()
        .filter_map(|(number, url)| number.filter(|n| *n > chapters_read as f32).map(|n| (n, url)))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .and_then(|(n, url)| web_link(&format!("Chapter {n}"), url));
    // no more than can be picked with a number key
    next.into_iter().chain(listing.links.iter().cloned()).take(9).collect()
}

// ---------- what MangaDex sends ----------

#[derive(Debug, Default, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    data: Vec<SearchItem>,
}

#[derive(Debug, Deserialize)]
struct SearchItem {
    id: String,
    #[serde(default)]
    attributes: SearchAttributes,
}

#[derive(Debug, Default, Deserialize)]
struct SearchAttributes {
    #[serde(default)]
    title: HashMap<String, String>,
    #[serde(default, rename = "altTitles")]
    alt_titles: Vec<HashMap<String, String>>,
    // null when the manga has no links
    #[serde(default)]
    links: Option<HashMap<String, String>>,
}

#[derive(Debug, Default, Deserialize)]
struct FeedResponse {
    #[serde(default)]
    data: Vec<FeedItem>,
    #[serde(default)]
    total: usize,
}

#[derive(Debug, Deserialize)]
struct FeedItem {
    id: String,
    #[serde(default)]
    attributes: FeedAttributes,
}

#[derive(Debug, Default, Deserialize)]
struct FeedAttributes {
    chapter: Option<String>,
    title: Option<String>,
    #[serde(default)]
    pages: u32,
    #[serde(default, rename = "externalUrl")]
    external_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AtHomeResponse {
    #[serde(rename = "baseUrl")]
    base_url: String,
    chapter: AtHomeChapter,
}

#[derive(Debug, Deserialize)]
struct AtHomeChapter {
    hash: String,
    #[serde(default)]
    data: Vec<String>,
    #[serde(default, rename = "dataSaver")]
    data_saver: Vec<String>,
}

// ---------- the pure parts (tested) ----------

// lowercase letters and digits only, so "Re:Zero" and "re zero" compare equal
fn normalize(title: &str) -> String {
    title.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn all_titles(attributes: &SearchAttributes) -> Vec<String> {
    attributes
        .title
        .values()
        .chain(attributes.alt_titles.iter().flat_map(|t| t.values()))
        .cloned()
        .collect()
}

/// The MangaDex manga that is this MAL entry: the one linking to its MAL id, or else
/// the one with an identical title.
fn pick_manga(results: &[SearchItem], mal_id: usize, titles: &[String]) -> Option<String> {
    let mal_id = mal_id.to_string();
    if let Some(item) = results.iter().find(|item| {
        item.attributes
            .links
            .as_ref()
            .and_then(|links| links.get("mal"))
            .is_some_and(|linked| *linked == mal_id)
    }) {
        return Some(item.id.clone());
    }
    let wanted: Vec<String> = titles.iter().map(|t| normalize(t)).filter(|t| !t.is_empty()).collect();
    results
        .iter()
        .find(|item| {
            all_titles(&item.attributes)
                .iter()
                .any(|title| wanted.contains(&normalize(title)))
        })
        .map(|item| item.id.clone())
}

/// The chapters a reader can open, in reading order. Several groups can upload the same
/// chapter, so one is kept per number (the one with the most pages). Chapters that are
/// only links to another site (nothing to show here) or have no pages are dropped.
fn build_chapters(items: Vec<FeedItem>) -> Vec<Chapter> {
    let mut chosen: Vec<(String, Chapter)> = Vec::new();
    for item in items {
        let a = item.attributes;
        if a.external_url.is_some() || a.pages == 0 {
            continue;
        }
        let number = a.chapter.as_deref().and_then(|c| c.trim().parse::<f32>().ok());
        let label = match (&a.chapter, number) {
            (Some(raw), Some(_)) => raw.trim().to_string(),
            _ => "Oneshot".to_string(),
        };
        // chapters without a number can't be told apart, so each stays
        let key = if number.is_some() { label.clone() } else { item.id.clone() };
        let chapter = Chapter {
            id: item.id,
            number,
            label,
            title: a.title.unwrap_or_default(),
            pages: a.pages,
        };
        match chosen.iter_mut().find(|(k, _)| *k == key) {
            Some((_, existing)) if chapter.pages > existing.pages => *existing = chapter,
            Some(_) => {}
            None => chosen.push((key, chapter)),
        }
    }
    let mut chapters: Vec<Chapter> = chosen.into_iter().map(|(_, c)| c).collect();
    chapters.sort_by(|a, b| match (a.number, b.number) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    chapters
}

/// Where to start: the first chapter after the ones already read. With nothing left
/// after them (MangaDex may stop before your place on MAL) the last chapter, or the
/// first when starting over.
pub fn start_index(chapters: &[Chapter], chapters_read: u32, restart: bool) -> usize {
    if restart || chapters.is_empty() {
        return 0;
    }
    chapters
        .iter()
        .position(|c| c.number.is_some_and(|n| n > chapters_read as f32))
        .unwrap_or(chapters.len() - 1)
}

fn page_urls_from(response: AtHomeResponse, data_saver: bool) -> Vec<String> {
    let (folder, files) = if data_saver && !response.chapter.data_saver.is_empty() {
        ("data-saver", &response.chapter.data_saver)
    } else {
        ("data", &response.chapter.data)
    };
    files
        .iter()
        .map(|file| format!("{}/{}/{}/{}", response.base_url.trim_end_matches('/'), folder, response.chapter.hash, file))
        .collect()
}

fn content_ratings(nsfw: bool) -> Vec<(String, String)> {
    let mut ratings = vec!["safe", "suggestive", "erotica"];
    if nsfw {
        ratings.push("pornographic");
    }
    ratings.into_iter().map(|r| ("contentRating[]".to_string(), r.to_string())).collect()
}

// ---------- the requests (blocking: run them on a worker thread) ----------

fn get<T: serde::de::DeserializeOwned + std::fmt::Debug>(
    path: &str,
    parameters: Vec<(String, String)>,
) -> Result<T, String> {
    send_request::<T>("GET", format!("{}{}", API, path), parameters, headers(), None)
        .map_err(|e| e.to_string())
}

/// The MangaDex id of a MAL manga. Tries the titles in turn, since MangaDex's search
/// matches MAL's romaji title only some of the time.
pub fn find_manga(titles: &[String], mal_id: usize, nsfw: bool) -> Result<Found, String> {
    let mut tried: Vec<String> = Vec::new();
    let mut last_error = None;
    for title in titles {
        let key = normalize(title);
        if key.is_empty() || tried.contains(&key) {
            continue;
        }
        tried.push(key);
        if tried.len() > MAX_QUERIES {
            break;
        }
        let mut parameters = vec![
            ("title".to_string(), title.trim().to_string()),
            ("limit".to_string(), "20".to_string()),
            ("order[relevance]".to_string(), "desc".to_string()),
        ];
        parameters.extend(content_ratings(nsfw));
        match get::<SearchResponse>("/manga", parameters) {
            Ok(response) => {
                if let Some(id) = pick_manga(&response.data, mal_id, titles) {
                    let links = response.data.iter().find(|item| item.id == id);
                    let links = manga_links(links.and_then(|item| item.attributes.links.as_ref()));
                    return Ok(Found { id, links });
                }
            }
            Err(e) => last_error = Some(e),
        }
    }
    match last_error {
        Some(e) => Err(format!("Couldn't search MangaDex: {}", e)),
        None => Err("This manga wasn't found on MangaDex".to_string()),
    }
}

/// The chapters of a MangaDex manga in one language, readable and external.
pub fn listing(found: Found, language: &str, nsfw: bool) -> Result<Listing, String> {
    let manga_id = found.id;
    let mut items = Vec::new();
    let mut offset = 0;
    loop {
        let mut parameters = vec![
            ("translatedLanguage[]".to_string(), language.to_string()),
            ("order[chapter]".to_string(), "asc".to_string()),
            ("limit".to_string(), FEED_PAGE.to_string()),
            ("offset".to_string(), offset.to_string()),
        ];
        parameters.extend(content_ratings(nsfw));
        let page = get::<FeedResponse>(&format!("/manga/{}/feed", manga_id), parameters)?;
        let got = page.data.len();
        items.extend(page.data);
        offset += got;
        if got == 0 || offset >= page.total || offset >= MAX_CHAPTERS {
            break;
        }
    }
    let external = external_chapters(&items);
    Ok(Listing { chapters: build_chapters(items), external, links: found.links, problem: None })
}

/// The image addresses of a chapter's pages, in order.
pub fn pages(chapter_id: &str, data_saver: bool) -> Result<Vec<String>, String> {
    let response = get::<AtHomeResponse>(&format!("/at-home/server/{}", chapter_id), vec![])?;
    Ok(page_urls_from(response, data_saver))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, mal: Option<&str>, title: &str, alts: &[&str]) -> SearchItem {
        SearchItem {
            id: id.to_string(),
            attributes: SearchAttributes {
                title: HashMap::from([("en".to_string(), title.to_string())]),
                alt_titles: alts
                    .iter()
                    .map(|a| HashMap::from([("ja-ro".to_string(), a.to_string())]))
                    .collect(),
                links: mal.map(|m| HashMap::from([("mal".to_string(), m.to_string())])),
            },
        }
    }

    fn feed(id: &str, chapter: Option<&str>, pages: u32, external: Option<&str>) -> FeedItem {
        FeedItem {
            id: id.to_string(),
            attributes: FeedAttributes {
                chapter: chapter.map(str::to_string),
                title: Some(format!("title of {id}")),
                pages,
                external_url: external.map(str::to_string),
            },
        }
    }

    fn numbers(chapters: &[Chapter]) -> Vec<&str> {
        chapters.iter().map(|c| c.label.as_str()).collect()
    }

    #[test]
    fn official_links_put_the_next_chapter_first_and_skip_unsafe_addresses() {
        let links = HashMap::from([
            ("engtl".to_string(), "https://www.example.com/series".to_string()),
            ("raw".to_string(), "file:///etc/passwd".to_string()),
        ]);
        let items = vec![
            feed("a", Some("9"), 0, Some("https://plus.example.org/9")),
            feed("b", Some("11"), 0, Some("https://plus.example.org/11")),
            feed("c", Some("10"), 0, Some("https://plus.example.org/10")),
        ];
        let listing = Listing {
            external: external_chapters(&items),
            links: manga_links(Some(&links)),
            chapters: build_chapters(items),
            problem: None,
        };
        assert!(listing.chapters.is_empty());
        let labels: Vec<String> = official_links(&listing, 9).into_iter().map(|l| l.label).collect();
        assert_eq!(labels, ["Chapter 10 on plus.example.org", "Official English release on example.com"]);
    }

    #[test]
    fn the_manga_that_links_to_the_mal_id_wins_over_a_better_looking_title() {
        let results = vec![
            item("fan-made", None, "Berserk", &[]),
            item("the-one", Some("2"), "Berserk (Official Colored)", &[]),
        ];
        assert_eq!(pick_manga(&results, 2, &["Berserk".to_string()]).as_deref(), Some("the-one"));
    }

    #[test]
    fn without_a_link_an_identical_title_is_enough_but_a_similar_one_is_not() {
        let results = vec![
            item("a", None, "Berserk of Gluttony", &[]),
            item("b", Some("999"), "Vagabond", &["Vagabond: The Wanderer"]),
        ];
        assert_eq!(pick_manga(&results, 1, &["berserk".to_string()]), None);
        assert_eq!(pick_manga(&results, 1, &["VAGABOND".to_string()]).as_deref(), Some("b"));
        // alternative titles count, and punctuation doesn't matter
        assert_eq!(pick_manga(&results, 1, &["Vagabond - The Wanderer".to_string()]).as_deref(), Some("b"));
        assert_eq!(pick_manga(&[], 1, &["x".to_string()]), None);
    }

    #[test]
    fn a_link_to_another_mal_id_is_not_a_match() {
        let results = vec![item("a", Some("20"), "Naruto", &[])];
        assert_eq!(pick_manga(&results, 2, &[]), None);
        assert_eq!(pick_manga(&results, 20, &[]).as_deref(), Some("a"));
    }

    #[test]
    fn search_results_parse_including_a_null_links_field() {
        let json = r#"{"result":"ok","data":[
            {"id":"u1","type":"manga","attributes":{"title":{"en":"Berserk"},"altTitles":[{"ja":"ベルセルク"}],"links":{"mal":"2","al":"30002"}}},
            {"id":"u2","type":"manga","attributes":{"title":{"en":"No links"},"altTitles":[],"links":null}},
            {"id":"u3","type":"manga","attributes":{"title":{}}}
        ],"limit":20,"offset":0,"total":3}"#;
        let parsed: SearchResponse = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.data.len(), 3);
        assert_eq!(pick_manga(&parsed.data, 2, &[]).as_deref(), Some("u1"));
    }

    #[test]
    fn chapters_come_in_numeric_order_and_unreadable_ones_are_dropped() {
        let chapters = build_chapters(vec![
            feed("c10", Some("10"), 20, None),
            feed("c2", Some("2"), 18, None),
            feed("c1", Some("1"), 25, None),
            feed("c1-5", Some("1.5"), 6, None),
            feed("plus", Some("3"), 12, Some("https://mangaplus.shueisha.co.jp/x")),
            feed("empty", Some("4"), 0, None),
        ]);
        assert_eq!(numbers(&chapters), ["1", "1.5", "2", "10"], "10 comes after 2, not after 1");
        assert!(chapters.iter().all(|c| !["plus", "empty"].contains(&c.id.as_str())));
    }

    #[test]
    fn a_chapter_uploaded_by_several_groups_appears_once_with_the_most_pages() {
        let chapters = build_chapters(vec![
            feed("partial", Some("5"), 10, None),
            feed("full", Some("5"), 22, None),
            feed("another", Some("5"), 22, None),
        ]);
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].id, "full", "most pages wins, and the first one on a tie");
        assert_eq!(chapters[0].pages, 22);
    }

    #[test]
    fn oneshots_have_no_number_sort_last_and_count_as_chapter_one() {
        let chapters = build_chapters(vec![
            feed("one", None, 40, None),
            feed("c1", Some("1"), 20, None),
            feed("two", None, 30, None),
        ]);
        assert_eq!(numbers(&chapters), ["1", "Oneshot", "Oneshot"], "unnumbered chapters are kept apart");
        assert_eq!(chapters[1].read_up_to(), 1);
        assert_eq!(chapters[0].read_up_to(), 1);
    }

    #[test]
    fn half_chapters_count_as_the_chapter_before_them() {
        let c = |n: &str| build_chapters(vec![feed("x", Some(n), 5, None)]).remove(0).read_up_to();
        assert_eq!((c("12"), c("12.5"), c("0"), c("100")), (12, 12, 0, 100));
    }

    #[test]
    fn reading_starts_after_what_is_already_read() {
        let chapters = build_chapters(vec![
            feed("a", Some("1"), 5, None),
            feed("b", Some("2"), 5, None),
            feed("c", Some("3"), 5, None),
        ]);
        assert_eq!(start_index(&chapters, 0, false), 0);
        assert_eq!(start_index(&chapters, 1, false), 1);
        assert_eq!(start_index(&chapters, 2, false), 2);
        // MangaDex ends before your place: the last chapter it has
        assert_eq!(start_index(&chapters, 50, false), 2);
        // everything read and starting over
        assert_eq!(start_index(&chapters, 3, true), 0);
        assert_eq!(start_index(&[], 3, false), 0);
        // a half chapter in the middle is read in order
        let with_half = build_chapters(vec![feed("a", Some("1"), 5, None), feed("h", Some("1.5"), 5, None), feed("b", Some("2"), 5, None)]);
        assert_eq!(start_index(&with_half, 1, false), 1, "1.5 is after chapter 1");
    }

    #[test]
    fn page_addresses_are_built_from_the_at_home_server() {
        let json = r#"{"result":"ok","baseUrl":"https://uploads.example.org/","chapter":{"hash":"abc123","data":["1-x.png","2-y.jpg"],"dataSaver":["1-x.jpg","2-y.jpg"]}}"#;
        let parse = || serde_json::from_str::<AtHomeResponse>(json).unwrap();
        assert_eq!(
            page_urls_from(parse(), false),
            ["https://uploads.example.org/data/abc123/1-x.png", "https://uploads.example.org/data/abc123/2-y.jpg"]
        );
        assert_eq!(
            page_urls_from(parse(), true),
            ["https://uploads.example.org/data-saver/abc123/1-x.jpg", "https://uploads.example.org/data-saver/abc123/2-y.jpg"]
        );
        // no compressed pages to offer: the normal ones
        let json = r#"{"baseUrl":"https://h","chapter":{"hash":"h1","data":["a.png"]}}"#;
        let r: AtHomeResponse = serde_json::from_str(json).unwrap();
        assert_eq!(page_urls_from(r, true), ["https://h/data/h1/a.png"]);
    }

    #[test]
    fn the_feed_parses_nulls_and_missing_fields() {
        let json = r#"{"result":"ok","data":[
            {"id":"c1","type":"chapter","attributes":{"volume":null,"chapter":"1","title":"","translatedLanguage":"en","externalUrl":null,"pages":30}},
            {"id":"c2","type":"chapter","attributes":{"chapter":null,"title":null,"pages":12}},
            {"id":"c3","type":"chapter","attributes":{}}
        ],"limit":500,"offset":0,"total":3}"#;
        let parsed: FeedResponse = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.total, 3);
        let chapters = build_chapters(parsed.data);
        assert_eq!(numbers(&chapters), ["1", "Oneshot"], "the empty one has no pages");
    }

    #[test]
    fn nsfw_adds_the_pornographic_rating_only_when_allowed() {
        let ratings = |nsfw| content_ratings(nsfw).into_iter().map(|(_, v)| v).collect::<Vec<_>>();
        assert_eq!(ratings(false), ["safe", "suggestive", "erotica"]);
        assert_eq!(ratings(true), ["safe", "suggestive", "erotica", "pornographic"]);
    }
}
