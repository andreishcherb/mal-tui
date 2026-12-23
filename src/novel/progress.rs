// Remembering where you stopped in each book, in one small JSON file.

use crate::config::Config;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    /// which page of the book (by position in the reading order)
    pub spine: usize,
    /// how far into that page, from 0.0 to 1.0
    pub fraction: f32,
}

pub fn file() -> PathBuf {
    Config::data_dir().join("novel_positions.json")
}

fn read_map(file: &Path) -> Map<String, Value> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn load_from(file: &Path, book: &str) -> Option<Progress> {
    let map = read_map(file);
    let entry = map.get(book)?;
    Some(Progress {
        spine: entry.get("spine")?.as_u64()? as usize,
        fraction: (entry.get("fraction")?.as_f64()? as f32).clamp(0.0, 1.0),
    })
}

/// Stores the position, keeping everyone else's. The file is replaced in one step, so a crash
/// can't leave it half written.
pub fn save_to(file: &Path, book: &str, progress: Progress) -> std::io::Result<()> {
    let mut map = read_map(file);
    map.insert(book.to_string(), json!({ "spine": progress.spine, "fraction": progress.fraction }));
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_string(&Value::Object(map))?)?;
    std::fs::rename(&temporary, file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::novel::testing::TempDir;

    #[test]
    fn a_saved_position_comes_back() {
        let dir = TempDir::new("progress");
        let file = dir.path().join("positions.json");
        assert_eq!(load_from(&file, "a.epub"), None, "nothing saved yet");
        save_to(&file, "a.epub", Progress { spine: 4, fraction: 0.25 }).unwrap();
        assert_eq!(load_from(&file, "a.epub"), Some(Progress { spine: 4, fraction: 0.25 }));
        assert_eq!(load_from(&file, "b.epub"), None);
    }

    #[test]
    fn saving_one_book_keeps_the_others_and_replaces_its_own() {
        let dir = TempDir::new("progress2");
        let file = dir.path().join("sub/positions.json");
        save_to(&file, "a.epub", Progress { spine: 1, fraction: 0.1 }).unwrap();
        save_to(&file, "b.epub", Progress { spine: 2, fraction: 0.2 }).unwrap();
        save_to(&file, "a.epub", Progress { spine: 3, fraction: 0.3 }).unwrap();
        assert_eq!(load_from(&file, "a.epub"), Some(Progress { spine: 3, fraction: 0.3 }));
        assert_eq!(load_from(&file, "b.epub"), Some(Progress { spine: 2, fraction: 0.2 }));
        assert!(!file.with_extension("json.tmp").exists(), "no leftover temporary file");
    }

    #[test]
    fn a_damaged_file_is_treated_as_empty_and_repaired_on_the_next_save() {
        let dir = TempDir::new("progress3");
        let file = dir.path().join("positions.json");
        std::fs::write(&file, "{ this is not json").unwrap();
        assert_eq!(load_from(&file, "a.epub"), None);
        save_to(&file, "a.epub", Progress { spine: 0, fraction: 0.5 }).unwrap();
        assert_eq!(load_from(&file, "a.epub"), Some(Progress { spine: 0, fraction: 0.5 }));
        // wrong kinds of values are not a position
        std::fs::write(&file, r#"{"a.epub":{"spine":"x","fraction":0.5},"b.epub":[1],"c.epub":{"spine":2,"fraction":9.0}}"#).unwrap();
        assert_eq!(load_from(&file, "a.epub"), None);
        assert_eq!(load_from(&file, "b.epub"), None);
        assert_eq!(load_from(&file, "c.epub"), Some(Progress { spine: 2, fraction: 1.0 }), "out-of-range fractions are clamped");
        std::fs::write(&file, "[1,2,3]").unwrap();
        assert_eq!(load_from(&file, "a.epub"), None);
    }
}
