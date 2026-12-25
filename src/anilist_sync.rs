//! One-way list sync: what changes on the MAL list is repeated on AniList.
//!
//! MAL stays the source of truth; nothing is ever read back into it. Changes are sent by one
//! background thread, so they arrive in the order they were made.

use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::config::Config;
use crate::mal::models::anime::watch_status_to_api;
use crate::send_error;

const API: &str = "https://graphql.anilist.co";
const AUTHORIZE: &str = "https://anilist.co/api/v2/oauth/authorize";
const TOKEN: &str = "https://anilist.co/api/v2/oauth/token";
const PIN: &str = "https://anilist.co/api/v2/oauth/pin";

const FIND: &str = "query ($id: Int) { Media(idMal: $id, type: ANIME) { id mediaListEntry { id } } }";
const SAVE: &str = "mutation ($mediaId: Int, $status: MediaListStatus, $progress: Int, $scoreRaw: Int) \
    { SaveMediaListEntry(mediaId: $mediaId, status: $status, progress: $progress, scoreRaw: $scoreRaw) { id } }";
const DELETE: &str = "mutation ($id: Int) { DeleteMediaListEntry(id: $id) { deleted } }";

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub mal_id: usize,
    pub title: String,
    /// the MAL list status; "add_to_list" means it was removed from the list
    pub status: String,
    pub progress: u32,
    /// 0 to 10, 0 being not rated
    pub score: u8,
}

fn anilist_status(status: &str) -> Option<&'static str> {
    match status {
        "watching" => Some("CURRENT"),
        "completed" => Some("COMPLETED"),
        "on_hold" => Some("PAUSED"),
        "dropped" => Some("DROPPED"),
        "plan_to_watch" => Some("PLANNING"),
        _ => None,
    }
}

type Ask<'a> = dyn FnMut(&str, Value) -> Result<Value, String> + 'a;

fn apply(change: &Change, ask: &mut Ask) -> Result<(), String> {
    // loaded entries spell it "on hold", edited ones "on_hold"
    let status = anilist_status(&watch_status_to_api(change.status.clone()));
    // only an explicit removal deletes; any other unknown status changes nothing
    if status.is_none() && change.status != "add_to_list" {
        return Ok(());
    }
    let found = ask(FIND, json!({ "id": change.mal_id }))?;
    let media = found.pointer("/data/Media").ok_or("unexpected answer")?;
    let Some(status) = status else {
        if let Some(entry) = media.pointer("/mediaListEntry/id") {
            ask(DELETE, json!({ "id": entry }))?;
        }
        return Ok(());
    };
    let mut variables = json!({
        "mediaId": media.get("id").ok_or("unexpected answer")?,
        "status": status,
        "progress": change.progress,
    });
    // not rated on MAL must not wipe a rating given on AniList
    if change.score > 0 {
        variables["scoreRaw"] = json!(u32::from(change.score) * 10);
    }
    ask(SAVE, variables)?;
    Ok(())
}

// one GraphQL request, waiting and retrying when AniList says it is being asked too often
fn request(url: &str, token: &str, query: &str, variables: Value) -> Result<Value, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let body = json!({ "query": query, "variables": variables });
    for _ in 0..3 {
        let mut response = agent
            .post(url)
            .header("Authorization", &format!("Bearer {token}"))
            .send_json(&body)
            .map_err(|e| e.to_string())?;
        if response.status() == 429 {
            let wait = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse().ok())
                .unwrap_or(60);
            thread::sleep(Duration::from_secs(wait));
            continue;
        }
        let status = response.status();
        let answer: Value = response.body_mut().read_json().map_err(|e| format!("{status}: {e}"))?;
        if let Some(message) = answer.pointer("/errors/0/message").and_then(Value::as_str) {
            return Err(message.to_string());
        }
        if !status.is_success() {
            return Err(status.to_string());
        }
        return Ok(answer);
    }
    Err("AniList is busy".to_string())
}

fn token_file() -> PathBuf {
    Config::data_dir().join("anilist_token")
}

fn token() -> Option<String> {
    let token = std::fs::read_to_string(token_file()).ok()?;
    let token = token.trim().to_string();
    (!token.is_empty()).then_some(token)
}

static QUEUE: OnceLock<mpsc::Sender<Change>> = OnceLock::new();
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Queues a change for AniList. Does nothing when not logged in to AniList.
pub fn push(change: Change) {
    // unit tests must never touch a real account
    if cfg!(test) || token().is_none() {
        return;
    }
    let queue = QUEUE.get_or_init(|| {
        let (sender, changes) = mpsc::channel::<Change>();
        thread::spawn(move || {
            for change in changes {
                if let Some(token) = token()
                    && let Err(e) = apply(&change, &mut |q, v| request(API, &token, q, v))
                {
                    send_error!("Couldn't sync \"{}\" to AniList: {}", change.title, e);
                }
                PENDING.fetch_sub(1, Ordering::SeqCst);
            }
        });
        sender
    });
    PENDING.fetch_add(1, Ordering::SeqCst);
    queue.send(change).ok();
}

/// Gives queued changes a chance to be sent before the program ends.
pub fn finish(limit: Duration) {
    let started = Instant::now();
    while PENDING.load(Ordering::SeqCst) > 0 && started.elapsed() < limit {
        thread::sleep(Duration::from_millis(50));
    }
}

fn prompt(question: &str) -> io::Result<String> {
    print!("{question}");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_string())
}

/// `--anilist-login`
pub fn login() -> Result<(), String> {
    println!("1. Open https://anilist.co/settings/developer and create a client.");
    println!("2. Set its Redirect URL to {PIN}\n");
    let ask = |q| prompt(q).map_err(|e| e.to_string());
    let id = ask("Client ID: ")?;
    let secret = ask("Client secret (used once, not stored): ")?;
    let url = url::Url::parse_with_params(
        AUTHORIZE,
        [("client_id", id.as_str()), ("redirect_uri", PIN), ("response_type", "code")],
    )
    .map_err(|e| e.to_string())?;
    println!("\nApprove access in your browser, then paste the code shown:\n{url}\n");
    open::that_detached(url.as_str()).ok();
    let code = ask("Code: ")?;

    let answer: Value = ureq::post(TOKEN)
        .send_json(json!({
            "grant_type": "authorization_code",
            "client_id": id,
            "client_secret": secret,
            "redirect_uri": PIN,
            "code": code,
        }))
        .map_err(|e| format!("AniList refused the login: {e}"))?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())?;
    let token = answer.get("access_token").and_then(Value::as_str).ok_or("no token in the answer")?;
    save_token(token).map_err(|e| e.to_string())?;
    println!("Logged in. Changes to your list will now be copied to AniList.");
    Ok(())
}

fn save_token(token: &str) -> io::Result<()> {
    std::fs::create_dir_all(Config::data_dir())?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // the token can do anything the account can, so only its owner may read it
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(token_file())?.write_all(token.as_bytes())
}

/// `--anilist-logout`
pub fn logout() -> Result<(), String> {
    match std::fs::remove_file(token_file()) {
        Ok(()) => println!("Logged out of AniList."),
        Err(e) if e.kind() == io::ErrorKind::NotFound => println!("Not logged in to AniList."),
        Err(e) => return Err(e.to_string()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};

    fn change(status: &str, score: u8) -> Change {
        Change { mal_id: 1, title: "T".into(), status: status.into(), progress: 4, score }
    }

    // runs a change against a pretend AniList and returns what was asked
    fn sent(change: Change) -> Vec<(String, Value)> {
        let mut calls = Vec::new();
        apply(&change, &mut |query, variables| {
            calls.push((query.to_string(), variables));
            Ok(json!({"data":{"Media":{"id":100,"mediaListEntry":{"id":7}}}}))
        })
        .unwrap();
        calls
    }

    #[test]
    fn progress_status_and_score_are_saved() {
        let calls = sent(change("on_hold", 8));
        assert_eq!(calls[1].0, SAVE);
        assert_eq!(calls[1].1, json!({"mediaId":100,"status":"PAUSED","progress":4,"scoreRaw":80}));
    }

    #[test]
    fn both_spellings_of_a_status_are_synced() {
        for (status, expected) in [("on hold", "PAUSED"), ("on-hold", "PAUSED"), ("plan to watch", "PLANNING")] {
            assert_eq!(sent(change(status, 0))[1].1["status"], expected);
        }
    }

    #[test]
    fn no_score_is_left_alone() {
        assert!(sent(change("watching", 0))[1].1.get("scoreRaw").is_none());
    }

    #[test]
    fn only_an_explicit_removal_deletes() {
        assert_eq!(sent(change("add_to_list", 0))[1], (DELETE.to_string(), json!({"id":7})));
        assert!(sent(change("", 5)).is_empty());
    }

    #[test]
    fn a_rate_limited_request_is_retried() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for reply in [
                "429 Too Many Requests\r\nretry-after: 0\r\ncontent-length: 0\r\n\r\n",
                "200 OK\r\ncontent-length: 11\r\n\r\n{\"data\":{}}",
            ] {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                let reply = format!("HTTP/1.1 {}", reply.replacen("\r\n", "\r\nconnection: close\r\n", 1));
                reader.get_mut().write_all(reply.as_bytes()).unwrap();
            }
        });
        assert_eq!(request(&url, "t", "q", json!({})), Ok(json!({"data":{}})));
        server.join().unwrap();
    }
}
