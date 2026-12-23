// manga calls on the MAL client: browsing, searching, the user's list and list edits.
// The anime equivalents live in mod.rs; these use the same request plumbing.

use super::{BASE_URL, MalClient};
use crate::config::Config;
use crate::mal::models::manga::{Manga, MangaId, MangaListStatus};
use crate::mal::network::{send_request, send_request_expect_text};
use crate::params;

// authors and serialization need their sub-fields listed, MAL leaves them out otherwise
const MANGA_FIELDS: &str = "id,title,main_picture,alternative_titles,start_date,end_date,synopsis,\
    mean,rank,popularity,num_list_users,media_type,status,genres,my_list_status,num_volumes,\
    num_chapters,authors{first_name,last_name},serialization{name}";

impl MalClient {
    fn nsfw() -> bool {
        Config::global().allow_nsfw.unwrap_or(false)
    }

    /// Ranking lists: all, manga, novels, oneshots, doujin, manhwa, manhua, bypopularity, favorite.
    pub fn get_top_manga(&self, filter: String, offset: usize, limit: usize) -> Option<Vec<Manga>> {
        self.send_request::<Manga>(
            format!("{}/manga/ranking", BASE_URL),
            params![
                "ranking_type" => filter,
                "fields" => MANGA_FIELDS,
                "limit" => limit,
                "offset" => offset,
                "nsfw" => Self::nsfw()
            ],
        )
    }

    /// MAL rejects queries shorter than 3 characters, so callers check first.
    pub fn search_manga(&self, query: String, offset: usize, limit: usize) -> Option<Vec<Manga>> {
        self.send_request::<Manga>(
            format!("{}/manga", BASE_URL),
            params![
                "q" => query,
                "fields" => MANGA_FIELDS,
                "limit" => limit,
                "offset" => offset,
                "nsfw" => Self::nsfw()
            ],
        )
    }

    /// The logged-in user's manga list. `status` is one of reading, completed,
    /// on_hold, dropped, plan_to_read, or None for everything.
    pub fn get_manga_list(&self, status: Option<String>, offset: usize, limit: usize) -> Option<Vec<Manga>> {
        if !Self::user_is_logged_in() {
            return None;
        }
        let mut parameters = params![
            "fields" => MANGA_FIELDS,
            "limit" => limit,
            "offset" => offset,
            "sort" => "list_updated_at",
            "nsfw" => Self::nsfw()
        ];
        if let Some(status) = status {
            parameters.push(("status".to_string(), status));
        }
        self.send_request::<Manga>(format!("{}/users/@me/mangalist", BASE_URL), parameters)
    }

    fn access_token(&self) -> Result<String, String> {
        self.identity
            .read()
            .unwrap()
            .as_ref()
            .map(|identity| identity.access_token.clone())
            .ok_or_else(|| "You need to log in to edit your manga list".to_string())
    }

    /// Creates or updates the user's entry and returns what MAL stored.
    pub fn update_manga_list_status(
        &self,
        id: MangaId,
        status: &MangaListStatus,
    ) -> Result<MangaListStatus, String> {
        let token = self.access_token()?;
        send_request::<MangaListStatus>(
            "PUT",
            format!("{}/manga/{}/my_list_status", BASE_URL, id),
            vec![],
            vec![
                ("Authorization".to_string(), format!("Bearer {}", token)),
                ("Content-Type".to_string(), "application/x-www-form-urlencoded".to_string()),
            ],
            Some(&status.form_body()),
        )
        .map_err(|e| e.to_string())
    }

    /// Removes the manga from the user's list. A manga that wasn't on it counts as removed.
    pub fn delete_manga_list_status(&self, id: MangaId) -> Result<(), String> {
        let token = self.access_token()?;
        match send_request_expect_text(
            "DELETE",
            format!("{}/manga/{}/my_list_status", BASE_URL, id),
            vec![],
            vec![("Authorization".to_string(), format!("Bearer {}", token))],
            None,
        ) {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("404") => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}
