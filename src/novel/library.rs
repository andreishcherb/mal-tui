// Finding the books in a folder and working out which one is which MAL entry.
//
// Books are matched by series name: the series the book says it belongs to (calibre and EPUB 3
// both record it), or else its title with the volume number taken off, or else the name of the
// folder it is in. The volume number comes from the same places.

use super::epub::Epub;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

// a huge or looping folder tree must not hang the reader
const MAX_BOOKS: usize = 5000;
const MAX_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Volume {
    pub path: PathBuf,
    pub title: String,
    /// the series the book belongs to, as best it can be told
    pub series: String,
    pub volume: Option<f32>,
    /// the name of the folder the book is in
    pub folder: String,
}

fn regexes() -> &'static (Regex, Regex, Regex, Regex, Regex) {
    static REGEXES: OnceLock<(Regex, Regex, Regex, Regex, Regex)> = OnceLock::new();
    REGEXES.get_or_init(|| {
        (
            // "Vol. 3", "volume 03", "v3", "Book 2", "#4"
            Regex::new(r"(?i)(?:^|[^a-z0-9])(?:vol(?:ume)?|v|book|bk|tome|part|#)\.?\s*0*(\d+(?:\.\d+)?)(?:[^a-z0-9]|$)").unwrap(),
            // "第3巻", "3巻"
            Regex::new(r"(?:第\s*)?(\d+)\s*[巻卷]").unwrap(),
            // a number at the end: "Name 03", "Name_3"
            Regex::new(r"(?:^|[\s_\-–—,(\[])0*(\d{1,3}(?:\.\d+)?)\s*[)\]]?$").unwrap(),
            // the whole volume marker at the end, to take it off a title
            Regex::new(r"(?i)[\s,:;_\-–—]*[(\[]?\s*(?:(?:vol(?:ume)?|v|book|bk|tome|part|#)\.?\s*0*\d+(?:\.\d+)?|第\s*\d+\s*[巻卷]|\d+\s*[巻卷])\s*[)\]]?\s*$").unwrap(),
            // just a number at the end
            Regex::new(r"[\s_\-–—]+0*\d{1,3}(?:\.\d+)?\s*$").unwrap(),
        )
    })
}

/// The volume number a name or title speaks of, if it does.
pub fn volume_from_text(text: &str) -> Option<f32> {
    let (marked, kanji, trailing, _, _) = regexes();
    [marked, kanji, trailing]
        .iter()
        .find_map(|re| re.captures(text.trim()).and_then(|c| c[1].parse::<f32>().ok()))
}

/// A title without its volume number: "Sword Art Online, Vol. 3" -> "Sword Art Online".
pub fn series_from_title(title: &str) -> String {
    let (_, _, _, marker, number) = regexes();
    let title = title.trim();
    for re in [marker, number] {
        let stripped = re.replace(title, "");
        let stripped = stripped.trim();
        if !stripped.is_empty() && stripped != title && !ends_with_volume_word(stripped) {
            return stripped.to_string();
        }
    }
    title.to_string()
}

// "Vol." or "Book": what is left when a title was only a volume label ("Vol. 3")
fn ends_with_volume_word(text: &str) -> bool {
    let lower = text.to_lowercase();
    let last = lower.rsplit(char::is_whitespace).next().unwrap_or("").trim_end_matches('.');
    matches!(last, "vol" | "volume" | "v" | "book" | "bk" | "tome" | "part" | "#")
}

// lowercase letters and digits only, so "Re:Zero" and "re zero" compare equal
pub fn normalize(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

fn describe(path: &Path, root: &Path) -> Option<Volume> {
    let metadata = Epub::open(path).ok()?.metadata().ok()?;
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let title = if metadata.title.is_empty() { stem.clone() } else { metadata.title.clone() };
    let series = metadata.series.clone().unwrap_or_else(|| series_from_title(&title));
    let volume = metadata
        .series_index
        .or_else(|| volume_from_text(&title))
        .or_else(|| volume_from_text(&stem));
    // a book straight in the library folder has no folder of its own
    let folder = path
        .parent()
        .filter(|p| *p != root)
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    Some(Volume { path: path.to_path_buf(), title, series, volume, folder })
}

fn collect(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || found.len() >= MAX_BOOKS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        // file_type() doesn't follow symlinks, which also keeps a loop from running away
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            collect(&path, depth + 1, found);
        } else if kind.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("epub")) {
            if found.len() >= MAX_BOOKS {
                return;
            }
            found.push(path);
        }
    }
}

/// Every readable EPUB under `root`.
pub fn scan(root: &Path) -> Vec<Volume> {
    let mut paths = Vec::new();
    collect(root, 0, &mut paths);
    paths.iter().filter_map(|p| describe(p, root)).collect()
}

/// The books that are this MAL entry (any of its titles), in volume order. Where two files
/// are the same volume the first is kept.
pub fn matching(all: &[Volume], titles: &[String]) -> Vec<Volume> {
    let wanted: Vec<String> = titles.iter().map(|t| normalize(t)).filter(|t| !t.is_empty()).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let is_match = |v: &Volume| {
        [v.series.as_str(), &series_from_title(&v.title), v.folder.as_str()]
            .iter()
            .map(|name| normalize(name))
            .any(|name| !name.is_empty() && wanted.contains(&name))
    };
    let mut found: Vec<Volume> = all.iter().filter(|v| is_match(v)).cloned().collect();
    found.sort_by(|a, b| match (a.volume, b.volume) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.path.cmp(&b.path)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.path.cmp(&b.path),
    });
    let mut seen: Vec<f32> = Vec::new();
    found.retain(|v| match v.volume {
        Some(n) if seen.contains(&n) => false,
        Some(n) => {
            seen.push(n);
            true
        }
        None => true,
    });
    found
}

/// The number volume `index` counts as when reading: its own, or its place in the list.
pub fn volume_number(volumes: &[Volume], index: usize) -> u32 {
    volumes
        .get(index)
        .and_then(|v| v.volume)
        .map(|n| n.floor().max(0.0) as u32)
        .unwrap_or(index as u32 + 1)
}

/// Where to start reading: the first volume after the ones already read. With none left the
/// last one, or the first when starting over.
pub fn start_index(volumes: &[Volume], volumes_read: u32, restart: bool) -> usize {
    if restart || volumes.is_empty() {
        return 0;
    }
    (0..volumes.len())
        .find(|&i| volume_number(volumes, i) > volumes_read)
        .unwrap_or(volumes.len() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::novel::testing::*;

    fn volume(series: &str, title: &str, number: Option<f32>, folder: &str, path: &str) -> Volume {
        Volume {
            path: PathBuf::from(path),
            title: title.to_string(),
            series: series.to_string(),
            volume: number,
            folder: folder.to_string(),
        }
    }

    #[test]
    fn volume_numbers_are_read_from_the_usual_spellings() {
        for (text, expected) in [
            ("Sword Art Online, Vol. 3", Some(3.0)),
            ("Sword Art Online Volume 03", Some(3.0)),
            ("SAO v07", Some(7.0)),
            ("Spice and Wolf Book 12", Some(12.0)),
            ("Tome 4", Some(4.0)),
            ("Re Zero #9", Some(9.0)),
            ("Name Vol.2.5", Some(2.5)),
            ("Overlord 第6巻", Some(6.0)),
            ("オーバーロード 3巻", Some(3.0)),
            ("Some Novel 04", Some(4.0)),
            ("Some Novel_04", Some(4.0)),
            ("Some Novel (2)", Some(2.0)),
            ("No Number Here", None),
            ("Level 5 Judgment", None),
            ("", None),
        ] {
            assert_eq!(volume_from_text(text), expected, "{text:?}");
        }
    }

    #[test]
    fn the_series_is_the_title_without_its_volume() {
        for (title, expected) in [
            ("Sword Art Online, Vol. 3", "Sword Art Online"),
            ("Sword Art Online: Volume 03", "Sword Art Online"),
            ("Overlord (Vol. 2)", "Overlord"),
            ("Overlord [v02]", "Overlord"),
            ("Konosuba 03", "Konosuba"),
            ("Overlord 第6巻", "Overlord"),
            ("Standalone Novel", "Standalone Novel"),
            ("Vol. 3", "Vol. 3"),
            ("  Spaced Out  ", "Spaced Out"),
        ] {
            assert_eq!(series_from_title(title), expected, "{title:?}");
        }
    }

    #[test]
    fn names_compare_without_punctuation_or_case() {
        assert_eq!(normalize("Re:Zero kara — Hajimeru!"), "rezerokarahajimeru");
        assert_eq!(normalize("ソードアート・オンライン"), "ソードアートオンライン");
        assert_eq!(normalize("!!!"), "");
    }

    #[test]
    fn a_library_is_scanned_through_its_folders() {
        let dir = TempDir::new("library");
        sample_epub(dir.path(), "sao/SAO 1.epub", "Sword Art Online, Vol. 1", "Sword Art Online", "1");
        sample_epub(&dir.path().join("deep/er"), "x.epub", "No Series Here 05", "", "");
        std::fs::write(dir.path().join("notes.txt"), "not a book").unwrap();
        std::fs::write(dir.path().join("broken.epub"), "not a zip").unwrap();
        sample_epub(&dir.path().join(".hidden"), "h.epub", "Hidden", "", "");
        let books = scan(dir.path());
        let mut titles: Vec<&str> = books.iter().map(|b| b.title.as_str()).collect();
        titles.sort();
        assert_eq!(titles, ["No Series Here 05", "Sword Art Online, Vol. 1"], "broken, hidden and non-books are skipped");
        let sao = books.iter().find(|b| b.title.starts_with("Sword")).unwrap();
        assert_eq!((sao.series.as_str(), sao.volume, sao.folder.as_str()), ("Sword Art Online", Some(1.0), "sao"));
        let other = books.iter().find(|b| b.title.starts_with("No Series")).unwrap();
        assert_eq!((other.series.as_str(), other.volume, other.folder.as_str()), ("No Series Here", Some(5.0), "er"));
        assert!(scan(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn a_manga_entry_finds_its_volumes_in_order() {
        let all = vec![
            volume("Overlord", "Overlord, Vol. 3", Some(3.0), "", "c.epub"),
            volume("Overlord", "Overlord, Vol. 1", Some(1.0), "", "a.epub"),
            volume("Overlord", "Overlord, Vol. 2", Some(2.0), "", "b.epub"),
            volume("Konosuba", "Konosuba 1", Some(1.0), "", "k.epub"),
        ];
        let found = matching(&all, &["Overlord".to_string()]);
        let numbers: Vec<f32> = found.iter().filter_map(|v| v.volume).collect();
        assert_eq!(numbers, [1.0, 2.0, 3.0]);
        // any of the entry's titles will do, in any case and punctuation
        assert_eq!(matching(&all, &["Nothing".to_string(), "OVERLORD!".to_string()]).len(), 3);
        assert!(matching(&all, &["Nothing".to_string()]).is_empty());
        assert!(matching(&all, &[]).is_empty());
        assert!(matching(&all, &["".to_string(), "  ".to_string()]).is_empty());
    }

    #[test]
    fn a_book_is_matched_by_title_or_by_the_folder_it_is_in() {
        let all = vec![
            volume("Some Other Name", "Overlord 02", Some(2.0), "", "a.epub"),
            volume("Unrelated Series", "x", Some(1.0), "Overlord", "b.epub"),
        ];
        assert_eq!(matching(&all, &["Overlord".to_string()]).len(), 2);
        // a similar name is not the same series
        assert!(matching(&all, &["Overlord Side Story".to_string()]).is_empty());
    }

    #[test]
    fn the_same_volume_twice_keeps_the_first_and_unnumbered_books_follow() {
        let all = vec![
            volume("S", "S 1 (copy)", Some(1.0), "", "z.epub"),
            volume("S", "S 1", Some(1.0), "", "a.epub"),
            volume("S", "S extra", None, "", "m.epub"),
            volume("S", "S 2", Some(2.0), "", "b.epub"),
        ];
        let found = matching(&all, &["S".to_string()]);
        let paths: Vec<&str> = found.iter().map(|v| v.path.to_str().unwrap()).collect();
        assert_eq!(paths, ["a.epub", "b.epub", "m.epub"]);
    }

    #[test]
    fn reading_starts_after_the_volumes_already_read() {
        let v = |n: f32| volume("S", "S", Some(n), "", "x");
        let volumes = vec![v(1.0), v(2.0), v(3.0)];
        assert_eq!(start_index(&volumes, 0, false), 0);
        assert_eq!(start_index(&volumes, 1, false), 1);
        assert_eq!(start_index(&volumes, 2, false), 2);
        assert_eq!(start_index(&volumes, 9, false), 2, "past the last: the last one");
        assert_eq!(start_index(&volumes, 3, true), 0, "starting over");
        assert_eq!(start_index(&[], 3, false), 0);
        // volumes without numbers count by their place
        let plain = vec![volume("S", "a", None, "", "a"), volume("S", "b", None, "", "b")];
        assert_eq!((volume_number(&plain, 0), volume_number(&plain, 1)), (1, 2));
        assert_eq!(start_index(&plain, 1, false), 1);
        assert_eq!(volume_number(&volumes, 7), 8);
    }
}
