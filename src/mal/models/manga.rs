use crate::config::Config;
use crate::mal::models::anime::{AlternativeTitles, Pictures};
use crate::mal::network::{Fetchable, Identifier, send_request};
use crate::utils::imageManager::HasDisplayableImage;
use serde::Deserialize;
use std::fmt::Debug;

pub type MangaId = usize;

/// "plan_to_read" -> "Plan to read"
pub fn pretty_status(status: &str) -> String {
    let spaced = status.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The theme only has colors for the anime wording of a status.
pub fn theme_status(status: &str) -> &str {
    match status {
        "reading" => "watching",
        "plan_to_read" => "plan_to_watch",
        other => other,
    }
}

/// The user's entry for a manga. An empty `status` means "not on the list".
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct MangaListStatus {
    pub status: String,
    pub score: u8,
    pub num_volumes_read: u32,
    pub num_chapters_read: u32,
    pub is_rereading: bool,
    pub updated_at: String,
}

impl MangaListStatus {
    /// Adds (or removes) chapters, staying between 0 and the total when it is
    /// known. Returns false when nothing changed.
    pub fn add_chapters(&mut self, delta: i32, total_chapters: u32) -> bool {
        let mut new = (self.num_chapters_read as i64 + delta as i64).max(0);
        if total_chapters > 0 {
            new = new.min(total_chapters as i64);
        }
        let new = new as u32;
        if new == self.num_chapters_read {
            return false;
        }
        self.num_chapters_read = new;
        if delta > 0 {
            if self.status.is_empty() || self.status == "plan_to_read" {
                self.status = "reading".to_string();
            }
            if total_chapters > 0 && new == total_chapters {
                self.status = "completed".to_string();
            }
        } else if self.status == "completed" {
            self.status = "reading".to_string();
        }
        true
    }

    /// Marks volumes up to `volume` as read: what finishing a light novel's volume means, since
    /// novels are counted in volumes. Never moves backwards. Finishing the last volume completes
    /// the entry. Returns false when nothing changed.
    pub fn finish_volume(&mut self, volume: u32, total_volumes: u32) -> bool {
        let volume = if total_volumes > 0 { volume.min(total_volumes) } else { volume };
        if volume <= self.num_volumes_read {
            return false;
        }
        self.num_volumes_read = volume;
        if self.status.is_empty() || self.status == "plan_to_read" {
            self.status = "reading".to_string();
        }
        if total_volumes > 0 && volume >= total_volumes {
            self.status = "completed".to_string();
        }
        true
    }

    /// Adds (or removes) volumes read, staying between 0 and the total when it is
    /// known. Returns false when nothing changed.
    pub fn add_volumes(&mut self, delta: i32, total_volumes: u32) -> bool {
        let mut new = (self.num_volumes_read as i64 + delta as i64).max(0);
        if total_volumes > 0 {
            new = new.min(total_volumes as i64);
        }
        let new = new as u32;
        if new == self.num_volumes_read {
            return false;
        }
        self.num_volumes_read = new;
        if delta > 0 && (self.status.is_empty() || self.status == "plan_to_read") {
            self.status = "reading".to_string();
        }
        true
    }

    /// The `application/x-www-form-urlencoded` body of a list update.
    pub fn form_body(&self) -> String {
        format!(
            "status={}&score={}&num_volumes_read={}&num_chapters_read={}&is_rereading={}",
            self.status, self.score, self.num_volumes_read, self.num_chapters_read, self.is_rereading
        )
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Named {
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Person {
    pub first_name: String,
    pub last_name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AuthorEntry {
    pub node: Person,
    pub role: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SerializationEntry {
    pub node: Named,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Manga {
    pub id: MangaId,
    pub title: String,
    pub main_picture: Pictures,
    pub alternative_titles: AlternativeTitles,
    pub start_date: String,
    pub end_date: String,
    pub synopsis: String,
    pub mean: f32,
    pub rank: usize,
    pub popularity: usize,
    pub num_list_users: usize,
    pub media_type: String,
    pub status: String,
    pub genres: Vec<Named>,
    pub num_volumes: u32,
    pub num_chapters: u32,
    pub authors: Vec<AuthorEntry>,
    pub serialization: Vec<SerializationEntry>,
    pub my_list_status: Option<MangaListStatus>,
}

fn usable(text: &str) -> bool {
    !text.is_empty() && text != "N/A"
}

impl Manga {
    /// English title unless romaji is preferred (or there is no English one).
    pub fn display_title(&self) -> String {
        let en = &self.alternative_titles.en;
        if !Config::global().prefer_romaji() && usable(en) {
            en.clone()
        } else if !self.title.is_empty() {
            self.title.clone()
        } else {
            en.clone()
        }
    }

    /// The chapter count, or "?" while the manga is still running.
    pub fn chapters_text(&self) -> String {
        if self.num_chapters == 0 { "?".to_string() } else { self.num_chapters.to_string() }
    }

    pub fn volumes_text(&self) -> String {
        if self.num_volumes == 0 { "?".to_string() } else { self.num_volumes.to_string() }
    }
}

impl HasDisplayableImage for Manga {
    fn get_displayable_image(&self) -> Option<(usize, String)> {
        let pic = &self.main_picture;
        if usable(&pic.large) {
            Some((self.id, pic.large.clone()))
        } else if usable(&pic.medium) {
            Some((self.id, pic.medium.clone()))
        } else {
            None
        }
    }
}

// one entry of a list response. Ranking and search put the user's entry inside
// the node (`my_list_status`); a user's own list puts it beside it (`list_status`)
#[derive(Debug, Deserialize)]
pub struct MangaEntry {
    pub node: Manga,
    #[serde(default)]
    pub list_status: Option<MangaListStatus>,
}

#[derive(Debug, Default, Deserialize)]
pub struct MangaResponse {
    #[serde(default)]
    pub data: Vec<MangaEntry>,
}

impl Fetchable for Manga {
    type Response = MangaResponse;
    type Output = Vec<Manga>;

    fn fetch(
        identifier: Identifier,
        url: String,
        parameters: Vec<(String, String)>,
    ) -> Result<Self::Response, Box<dyn std::error::Error>> {
        send_request::<MangaResponse>("GET", url, parameters, identifier.to_headers(), None)
    }

    fn from_response(response: Self::Response) -> Self::Output {
        response
            .data
            .into_iter()
            .map(|entry| {
                let mut manga = entry.node;
                if entry.list_status.is_some() {
                    manga.my_list_status = entry.list_status;
                }
                // an entry that came back with no status at all isn't on the list
                if manga.my_list_status.as_ref().is_some_and(|s| s.status.is_empty()) {
                    manga.my_list_status = None;
                }
                manga
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on_list(status: &str, chapters: u32) -> MangaListStatus {
        MangaListStatus { status: status.to_string(), num_chapters_read: chapters, ..Default::default() }
    }

    #[test]
    fn adding_a_chapter_starts_reading_and_finishes_on_the_last_one() {
        let mut s = MangaListStatus::default();
        assert!(s.add_chapters(1, 3));
        assert_eq!((s.status.as_str(), s.num_chapters_read), ("reading", 1));
        let mut s = on_list("plan_to_read", 0);
        assert!(s.add_chapters(1, 3));
        assert_eq!(s.status, "reading");
        s.add_chapters(1, 3);
        s.add_chapters(1, 3);
        assert_eq!((s.status.as_str(), s.num_chapters_read), ("completed", 3));
        // can't go past the total
        assert!(!s.add_chapters(1, 3));
        assert_eq!(s.num_chapters_read, 3);
    }

    #[test]
    fn removing_a_chapter_reopens_a_completed_manga_and_stops_at_zero() {
        let mut s = on_list("completed", 3);
        assert!(s.add_chapters(-1, 3));
        assert_eq!((s.status.as_str(), s.num_chapters_read), ("reading", 2));
        let mut s = on_list("reading", 0);
        assert!(!s.add_chapters(-1, 3));
        assert_eq!(s.num_chapters_read, 0);
    }

    #[test]
    fn chapters_are_unbounded_while_the_total_is_unknown() {
        let mut s = on_list("reading", 1000);
        assert!(s.add_chapters(1, 0));
        assert_eq!((s.status.as_str(), s.num_chapters_read), ("reading", 1001));
    }

    #[test]
    fn volumes_follow_the_same_rules_as_chapters() {
        let mut s = MangaListStatus::default();
        assert!(s.add_volumes(1, 5));
        assert_eq!((s.status.as_str(), s.num_volumes_read), ("reading", 1));
        for _ in 0..10 {
            s.add_volumes(1, 5);
        }
        assert_eq!(s.num_volumes_read, 5, "stops at the total");
        assert!(!s.add_volumes(1, 5));
        assert!(s.add_volumes(-1, 5));
        assert_eq!(s.num_volumes_read, 4);
        let mut s = on_list("reading", 0);
        assert!(!s.add_volumes(-1, 5), "can't go below zero");
        assert!(s.add_volumes(3, 0), "no limit while the total is unknown");
        let mut s = on_list("completed", 3);
        assert!(s.add_volumes(1, 0));
        assert_eq!(s.status, "completed", "a finished manga stays finished");
    }

    #[test]
    fn statuses_are_prettified() {
        assert_eq!(pretty_status("plan_to_read"), "Plan to read");
        assert_eq!(pretty_status("reading"), "Reading");
        assert_eq!(pretty_status(""), "");
    }

    #[test]
    fn finishing_a_volume_counts_it_and_never_goes_backwards() {
        let mut s = MangaListStatus::default();
        assert!(s.finish_volume(1, 5));
        assert_eq!((s.status.as_str(), s.num_volumes_read), ("reading", 1));
        assert!(!s.finish_volume(1, 5), "already counted");
        assert!(!s.finish_volume(0, 5));
        assert!(s.finish_volume(3, 5), "skipping ahead counts the volumes before it");
        assert_eq!(s.num_volumes_read, 3);
        assert!(!s.finish_volume(2, 5), "re-reading an earlier volume changes nothing");
        assert_eq!(s.num_volumes_read, 3);
    }

    #[test]
    fn finishing_the_last_volume_completes_the_entry() {
        let mut s = on_list("reading", 0);
        assert!(s.finish_volume(5, 5));
        assert_eq!((s.status.as_str(), s.num_volumes_read), ("completed", 5));
        // more volumes than the total is capped to it
        let mut s = on_list("plan_to_read", 0);
        assert!(s.finish_volume(9, 5));
        assert_eq!((s.status.as_str(), s.num_volumes_read), ("completed", 5));
        // while the total is unknown it stays reading
        let mut s = on_list("plan_to_read", 0);
        assert!(s.finish_volume(2, 0));
        assert_eq!((s.status.as_str(), s.num_volumes_read), ("reading", 2));
    }

    #[test]
    fn theme_colors_use_the_anime_wording() {
        assert_eq!(theme_status("reading"), "watching");
        assert_eq!(theme_status("plan_to_read"), "plan_to_watch");
        assert_eq!(theme_status("completed"), "completed");
        assert_eq!(theme_status("on_hold"), "on_hold");
    }

    #[test]
    fn form_body_uses_the_field_names_mal_expects() {
        let s = MangaListStatus {
            status: "reading".into(),
            score: 8,
            num_volumes_read: 2,
            num_chapters_read: 15,
            is_rereading: false,
            updated_at: String::new(),
        };
        assert_eq!(
            s.form_body(),
            "status=reading&score=8&num_volumes_read=2&num_chapters_read=15&is_rereading=false"
        );
    }

    #[test]
    fn parses_a_user_list_entry_with_the_status_beside_the_node() {
        let json = r#"{"data":[{"node":{"id":2,"title":"Berserk","num_chapters":0,"num_volumes":42,
            "media_type":"manga","status":"currently_publishing","mean":9.47,
            "main_picture":{"medium":"http://x/m.jpg","large":"http://x/l.jpg"},
            "authors":[{"node":{"id":1868,"first_name":"Kentarou","last_name":"Miura"},"role":"Story & Art"}],
            "serialization":[{"node":{"id":2,"name":"Young Animal"}}],
            "genres":[{"id":1,"name":"Action"}]},
            "list_status":{"status":"reading","score":10,"num_volumes_read":5,"num_chapters_read":61,
            "is_rereading":false,"updated_at":"2026-01-01T00:00:00+00:00"}}],"paging":{}}"#;
        let list = Manga::from_response(serde_json::from_str(json).unwrap());
        assert_eq!(list.len(), 1);
        let m = &list[0];
        assert_eq!((m.id, m.title.as_str(), m.num_volumes, m.num_chapters), (2, "Berserk", 42, 0));
        assert_eq!(m.chapters_text(), "?");
        assert_eq!(m.volumes_text(), "42");
        assert_eq!((m.authors[0].node.first_name.as_str(), m.authors[0].node.last_name.as_str(), m.authors[0].role.as_str()), ("Kentarou", "Miura", "Story & Art"));
        assert_eq!(m.serialization[0].node.name, "Young Animal");
        assert_eq!(m.genres[0].name, "Action");
        let s = m.my_list_status.as_ref().unwrap();
        assert_eq!((s.status.as_str(), s.score, s.num_chapters_read, s.num_volumes_read), ("reading", 10, 61, 5));
        assert_eq!(m.get_displayable_image(), Some((2, "http://x/l.jpg".to_string())));
    }

    #[test]
    fn parses_a_ranking_entry_with_the_status_inside_the_node_and_tolerates_missing_fields() {
        let json = r#"{"data":[
            {"node":{"id":5,"title":"A","my_list_status":{"status":"completed","score":9,"num_chapters_read":3}},"ranking":{"rank":1}},
            {"node":{"id":6,"title":"B"},"ranking":{"rank":2}},
            {"node":{"id":7,"title":"C","my_list_status":{}}}
        ],"paging":{}}"#;
        let list = Manga::from_response(serde_json::from_str(json).unwrap());
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].my_list_status.as_ref().unwrap().status, "completed");
        assert!(list[1].my_list_status.is_none());
        assert!(list[2].my_list_status.is_none(), "an empty status object means not on the list");
        // no picture at all: nothing to display (and nothing to fetch)
        assert_eq!(list[1].get_displayable_image(), None);
    }

    #[test]
    fn an_empty_response_is_an_empty_list() {
        let list = Manga::from_response(serde_json::from_str("{}").unwrap());
        assert!(list.is_empty());
    }

}
