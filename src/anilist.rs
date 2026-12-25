// Official links from AniList, for when MangaDex has none. AniList can be asked by MAL id,
// so there is no title matching. Its data is only used to offer links, never pages.

use crate::mangadex::{Listing, OfficialLink, web_link};
use serde::Deserialize;
use std::time::Duration;

const API: &str = "https://graphql.anilist.co";
const QUERY: &str = "query ($id: Int) { Media(idMal: $id, type: MANGA) \
    { externalLinks { url site type language isDisabled } } }";

#[derive(Deserialize)]
struct Response {
    data: Option<Data>,
}

#[derive(Deserialize)]
struct Data {
    #[serde(rename = "Media")]
    media: Option<Media>,
}

#[derive(Deserialize)]
struct Media {
    #[serde(default, rename = "externalLinks")]
    external_links: Option<Vec<Link>>,
}

#[derive(Deserialize)]
struct Link {
    url: Option<String>,
    site: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    language: Option<String>,
    #[serde(rename = "isDisabled")]
    disabled: Option<bool>,
}

// social media and dead links are no use for reading; English ones go first
fn links_from(response: Response) -> Vec<OfficialLink> {
    let mut links = response
        .data
        .and_then(|d| d.media)
        .and_then(|m| m.external_links)
        .unwrap_or_default();
    links.retain(|l| l.kind.as_deref() != Some("SOCIAL") && l.disabled != Some(true));
    links.sort_by_key(|l| l.language.as_deref() != Some("English"));
    links
        .iter()
        .filter_map(|l| {
            let what = match &l.language {
                Some(language) => format!("{} ({language})", l.site),
                None => l.site.clone(),
            };
            web_link(&what, l.url.as_deref()?)
        })
        .collect()
}

fn request(mal_id: usize) -> Result<Response, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let body = serde_json::json!({ "query": QUERY, "variables": { "id": mal_id } });
    agent.post(API).send_json(&body)?.body_mut().read_json()
}

/// The links AniList has for this manga. Empty when there are none or it can't be asked.
pub fn official_links(mal_id: usize) -> Vec<OfficialLink> {
    request(mal_id).map(links_from).unwrap_or_default()
}

/// Fills in links when MangaDex has none, also when MangaDex itself failed.
pub fn fill_in(
    listing: Result<Listing, String>,
    lookup: impl FnOnce() -> Vec<OfficialLink>,
) -> Result<Listing, String> {
    match listing {
        Ok(mut listing) => {
            if listing.links.is_empty() {
                listing.links = lookup();
            }
            Ok(listing)
        }
        Err(problem) => {
            let links = lookup();
            if links.is_empty() {
                return Err(problem);
            }
            Ok(Listing { links, problem: Some(problem), ..Listing::default() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_links_are_kept_and_english_goes_first() {
        let response: Response = serde_json::from_str(r#"{"data":{"Media":{"externalLinks":[
            {"url":"https://a.example/ja","site":"A","type":"INFO","language":"Japanese","isDisabled":false},
            {"url":"https://s.example/x","site":"S","type":"SOCIAL","language":null,"isDisabled":false},
            {"url":"https://d.example/x","site":"D","type":"INFO","language":null,"isDisabled":true},
            {"url":"https://b.example/en","site":"B","type":"INFO","language":"English","isDisabled":false}
        ]}}}"#).unwrap();
        let labels: Vec<String> = links_from(response).into_iter().map(|l| l.label).collect();
        assert_eq!(labels, ["B (English) on b.example", "A (Japanese) on a.example"]);
    }

    #[test]
    fn an_unknown_manga_gives_no_links() {
        let response: Response = serde_json::from_str(r#"{"data":{"Media":null}}"#).unwrap();
        assert!(links_from(response).is_empty());
    }

    #[test]
    fn a_mangadex_failure_stays_when_there_is_nothing_to_offer() {
        assert_eq!(fill_in(Err("not found".into()), Vec::new), Err("not found".to_string()));
        let link = OfficialLink { label: "L".into(), url: "https://l.example".into() };
        let filled = fill_in(Err("not found".into()), || vec![link.clone()]).unwrap();
        assert_eq!((filled.problem.as_deref(), filled.links), (Some("not found"), vec![link]));
    }
}
