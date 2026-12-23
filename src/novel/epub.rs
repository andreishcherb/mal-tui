// Opening an EPUB: the zip, its package file (title, series, reading order), and the table
// of contents. The parsing is done by functions on plain strings so it can be tested without
// files.

use super::markup::{Token, attr, tokenize};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zip::ZipArchive;

// no single file in a book is anywhere near this: it stops a zip bomb from eating the memory
const MAX_ENTRY: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum EpubError {
    Io(String),
    NotEpub(String),
    Drm,
    Missing(String),
}

impl std::fmt::Display for EpubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EpubError::Io(e) => write!(f, "can't read the file: {e}"),
            EpubError::NotEpub(e) => write!(f, "not a valid EPUB: {e}"),
            EpubError::Drm => write!(f, "this book is DRM-protected, so it can't be opened"),
            EpubError::Missing(name) => write!(f, "the book has no {name}"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metadata {
    pub title: String,
    pub series: Option<String>,
    pub series_index: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TocEntry {
    pub title: String,
    /// which page of the book (by position in the reading order) this entry opens
    pub spine_index: usize,
    pub depth: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub metadata: Metadata,
    /// the pages of the book in reading order, as paths inside the zip
    pub spine: Vec<String>,
    pub toc: Vec<TocEntry>,
}

// ---------- paths ----------

pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() + 1 && text.is_char_boundary(i + 1) && text.is_char_boundary(i + 3) {
            let hex = &text[i + 1..i + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The path inside the zip that `href` (as written in the file at `base_file`) points to:
/// relative to that file's folder, percent-decoded, without a `#fragment`, and with `..` and
/// `.` worked out.
pub fn resolve(base_file: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or("");
    let href = percent_decode(href);
    let mut parts: Vec<&str> = if let Some(absolute) = href.strip_prefix('/') {
        absolute.split('/').collect()
    } else {
        let dir = base_file.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        dir.split('/').chain(href.split('/')).collect()
    };
    let mut out: Vec<&str> = Vec::new();
    for part in parts.drain(..) {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out.join("/")
}

// ---------- the parts of the package ----------

/// The path of the package file, from `META-INF/container.xml`.
pub fn parse_container(xml: &str) -> Option<String> {
    tokenize(xml).into_iter().find_map(|token| match token {
        Token::Start { name, attrs, .. } if name == "rootfile" => {
            attr(&attrs, "full-path").map(|p| p.trim_start_matches('/').to_string())
        }
        _ => None,
    })
}

/// Whether `META-INF/encryption.xml` locks the text. Obfuscated fonts are normal and harmless;
/// anything else means the content itself is encrypted.
pub fn is_drm(encryption_xml: &str) -> bool {
    const FONT_ONLY: [&str; 2] = ["http://www.idpf.org/2008/embedding", "http://ns.adobe.com/pdf/enc#RC"];
    tokenize(encryption_xml).iter().any(|token| match token {
        Token::Start { name, attrs, .. } if name == "encryptionmethod" => {
            attr(attrs, "algorithm").is_some_and(|a| !FONT_ONLY.contains(&a))
        }
        _ => false,
    })
}

// the text of an element: everything up to its closing tag, with the whitespace tidied
fn text_until_end(tokens: &[Token], from: usize, name: &str) -> String {
    let mut text = String::new();
    for token in &tokens[from.min(tokens.len())..] {
        match token {
            Token::Text(t) => text.push_str(t),
            Token::End { name: n } if n == name => break,
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Default)]
struct Item {
    id: String,
    path: String,
    media_type: String,
    properties: String,
}

#[derive(Debug, Default)]
struct Opf {
    metadata: Metadata,
    manifest: Vec<Item>,
    spine: Vec<String>,
    ncx_id: Option<String>,
}

fn parse_opf(xml: &str, opf_path: &str) -> Opf {
    let tokens = tokenize(xml);
    let mut opf = Opf::default();
    let mut in_metadata = false;
    // EPUB 3 describes a series as a "collection" plus separate notes about it
    let mut collections: Vec<(String, String)> = Vec::new();
    let mut positions: Vec<(String, f32)> = Vec::new();
    let mut types: Vec<(String, String)> = Vec::new();

    for (i, token) in tokens.iter().enumerate() {
        match token {
            Token::Start { name, attrs, self_closing } => match name.as_str() {
                "metadata" => in_metadata = !self_closing,
                "title" if in_metadata && opf.metadata.title.is_empty() => {
                    opf.metadata.title = text_until_end(&tokens, i + 1, "title");
                }
                "meta" if in_metadata => {
                    if let (Some(n), Some(content)) = (attr(attrs, "name"), attr(attrs, "content")) {
                        match n {
                            "calibre:series" if !content.trim().is_empty() => {
                                opf.metadata.series = Some(content.trim().to_string());
                            }
                            "calibre:series_index" => {
                                opf.metadata.series_index = content.trim().parse().ok();
                            }
                            _ => {}
                        }
                    }
                    if let Some(property) = attr(attrs, "property") {
                        let text = if *self_closing { String::new() } else { text_until_end(&tokens, i + 1, "meta") };
                        let refines = attr(attrs, "refines").map(|r| r.trim_start_matches('#').to_string());
                        match (property, refines) {
                            ("belongs-to-collection", _) => {
                                collections.push((attr(attrs, "id").unwrap_or("").to_string(), text));
                            }
                            ("group-position", Some(target)) => {
                                if let Ok(position) = text.trim().parse::<f32>() {
                                    positions.push((target, position));
                                }
                            }
                            ("collection-type", Some(target)) => types.push((target, text)),
                            _ => {}
                        }
                    }
                }
                "item" => opf.manifest.push(Item {
                    id: attr(attrs, "id").unwrap_or("").to_string(),
                    path: resolve(opf_path, attr(attrs, "href").unwrap_or("")),
                    media_type: attr(attrs, "media-type").unwrap_or("").to_ascii_lowercase(),
                    properties: attr(attrs, "properties").unwrap_or("").to_string(),
                }),
                "itemref" => {
                    if let Some(idref) = attr(attrs, "idref") {
                        opf.spine.push(idref.to_string());
                    }
                }
                "spine" => opf.ncx_id = attr(attrs, "toc").map(str::to_string),
                _ => {}
            },
            Token::End { name } if name == "metadata" => in_metadata = false,
            _ => {}
        }
    }

    if opf.metadata.series.is_none() {
        let is_series = |id: &str| types.iter().any(|(t, kind)| t == id && kind.trim() == "series");
        let any_typed = collections.iter().any(|(id, _)| types.iter().any(|(t, _)| t == id));
        let chosen = collections.iter().find(|(id, name)| {
            !name.is_empty() && if any_typed { is_series(id) } else { true }
        });
        if let Some((id, name)) = chosen {
            opf.metadata.series = Some(name.clone());
            opf.metadata.series_index = positions.iter().find(|(t, _)| t == id).map(|(_, p)| *p);
        }
    }
    opf
}

// (title, path of the page it opens, how deep it is nested)
type TocItem = (String, String, usize);

/// The table of contents of an EPUB 3 book (its `nav` page).
fn parse_nav(xml: &str, nav_path: &str) -> Vec<TocItem> {
    let tokens = tokenize(xml);
    let is_toc = |attrs: &[(String, String)]| {
        attr(attrs, "type").is_some_and(|t| t.split_whitespace().any(|w| w == "toc"))
    };
    // the nav marked as the table of contents, or else the first one
    let any_toc = tokens.iter().any(|t| matches!(t, Token::Start { name, attrs, .. } if name == "nav" && is_toc(attrs)));

    let mut items = Vec::new();
    let mut inside = false;
    let mut done = false;
    let mut depth = 0usize;
    let mut link: Option<(String, String)> = None;

    for token in &tokens {
        if done {
            break;
        }
        match token {
            Token::Start { name, attrs, self_closing } => match name.as_str() {
                "nav" if !inside && (!any_toc || is_toc(attrs)) => {
                    inside = !self_closing;
                    depth = 0;
                }
                "ol" | "ul" if inside && !self_closing => depth += 1,
                "a" if inside && !self_closing => {
                    link = attr(attrs, "href").map(|h| (h.to_string(), String::new()));
                }
                _ => {}
            },
            Token::End { name } => match name.as_str() {
                "nav" if inside => {
                    inside = false;
                    done = true;
                }
                "ol" | "ul" if inside => depth = depth.saturating_sub(1),
                "a" if inside => {
                    if let Some((href, title)) = link.take() {
                        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !title.is_empty() && !href.is_empty() {
                            items.push((title, resolve(nav_path, &href), depth.saturating_sub(1)));
                        }
                    }
                }
                _ => {}
            },
            Token::Text(text) => {
                if let Some((_, title)) = link.as_mut() {
                    title.push_str(text);
                }
            }
        }
    }
    items
}

/// The table of contents of an EPUB 2 book (its NCX file).
fn parse_ncx(xml: &str, ncx_path: &str) -> Vec<TocItem> {
    let tokens = tokenize(xml);
    let mut items = Vec::new();
    let mut depth = 0usize;
    let mut label = String::new();
    let mut in_text = false;
    for token in &tokens {
        match token {
            Token::Start { name, attrs, self_closing } => match name.as_str() {
                "navpoint" if !self_closing => {
                    depth += 1;
                    label.clear();
                }
                "text" if !self_closing => {
                    in_text = true;
                    label.clear();
                }
                "content" => {
                    if let Some(src) = attr(attrs, "src") {
                        let title = label.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !title.is_empty() {
                            items.push((title, resolve(ncx_path, src), depth.saturating_sub(1)));
                        }
                    }
                }
                _ => {}
            },
            Token::End { name } => match name.as_str() {
                "navpoint" => depth = depth.saturating_sub(1),
                "text" => in_text = false,
                _ => {}
            },
            Token::Text(text) => {
                if in_text {
                    label.push_str(text);
                }
            }
        }
    }
    items
}

fn is_page(media_type: &str) -> bool {
    media_type.starts_with("application/xhtml")
        || media_type == "text/html"
        || media_type == "application/xml"
        || media_type == "text/xml"
        || media_type.starts_with("image/svg")
}

// ---------- the file ----------

pub struct Epub {
    zip: ZipArchive<File>,
}

impl Epub {
    pub fn open(path: &Path) -> Result<Epub, EpubError> {
        let file = File::open(path).map_err(|e| EpubError::Io(e.to_string()))?;
        let zip = ZipArchive::new(file).map_err(|e| EpubError::NotEpub(e.to_string()))?;
        Ok(Epub { zip })
    }

    /// A file inside the book. The name may differ in case or percent-encoding from the
    /// one stored, which books get wrong now and then.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>, EpubError> {
        let stored = self.find(name).ok_or_else(|| EpubError::Missing(name.to_string()))?;
        let entry = self.zip.by_name(&stored).map_err(|e| EpubError::Io(e.to_string()))?;
        let mut data = Vec::new();
        entry
            .take(MAX_ENTRY + 1)
            .read_to_end(&mut data)
            .map_err(|e| EpubError::Io(e.to_string()))?;
        if data.len() as u64 > MAX_ENTRY {
            return Err(EpubError::Io(format!("{name} is too large")));
        }
        Ok(data)
    }

    fn find(&self, name: &str) -> Option<String> {
        let wanted = name.trim_start_matches('/');
        let decoded = percent_decode(wanted);
        let names: Vec<&str> = self.zip.file_names().collect();
        names
            .iter()
            .find(|n| **n == wanted)
            .or_else(|| names.iter().find(|n| **n == decoded))
            .or_else(|| names.iter().find(|n| n.eq_ignore_ascii_case(&decoded)))
            .map(|n| n.to_string())
    }

    pub fn read_text(&mut self, name: &str) -> Result<String, EpubError> {
        let bytes = self.read(name)?;
        Ok(decode_text(&bytes))
    }

    fn opf(&mut self) -> Result<(Opf, String), EpubError> {
        let container = self.read_text("META-INF/container.xml")?;
        let opf_path = parse_container(&container)
            .ok_or_else(|| EpubError::NotEpub("container.xml names no package file".to_string()))?;
        let xml = self.read_text(&opf_path)?;
        Ok((parse_opf(&xml, &opf_path), opf_path))
    }

    /// Just the title and series: enough to recognise a book without reading all of it.
    pub fn metadata(&mut self) -> Result<Metadata, EpubError> {
        Ok(self.opf()?.0.metadata)
    }

    /// Everything needed to read the book. Fails with `Drm` for a locked book.
    pub fn package(&mut self) -> Result<Package, EpubError> {
        if let Ok(encryption) = self.read_text("META-INF/encryption.xml") {
            if is_drm(&encryption) {
                return Err(EpubError::Drm);
            }
        }
        let (opf, _) = self.opf()?;

        let item = |id: &str| opf.manifest.iter().find(|i| i.id == id);
        let mut spine: Vec<String> = opf
            .spine
            .iter()
            .filter_map(|idref| item(idref))
            .filter(|i| is_page(&i.media_type))
            .map(|i| i.path.clone())
            .collect();
        if spine.is_empty() {
            // odd media types: take the reading order as it stands
            spine = opf.spine.iter().filter_map(|idref| item(idref)).map(|i| i.path.clone()).collect();
        }
        if spine.is_empty() {
            return Err(EpubError::NotEpub("the book has no pages".to_string()));
        }

        let nav = opf.manifest.iter().find(|i| i.properties.split_whitespace().any(|p| p == "nav"));
        let ncx = opf
            .ncx_id
            .as_deref()
            .and_then(item)
            .or_else(|| opf.manifest.iter().find(|i| i.media_type == "application/x-dtbncx+xml"));
        let raw_toc = if let Some(nav) = nav {
            self.read_text(&nav.path).map(|xml| parse_nav(&xml, &nav.path)).unwrap_or_default()
        } else if let Some(ncx) = ncx {
            self.read_text(&ncx.path).map(|xml| parse_ncx(&xml, &ncx.path)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let toc = raw_toc
            .into_iter()
            .filter_map(|(title, path, depth)| {
                let index = spine
                    .iter()
                    .position(|p| *p == path)
                    .or_else(|| spine.iter().position(|p| p.eq_ignore_ascii_case(&path)))?;
                Some(TocEntry { title, spine_index: index, depth })
            })
            .collect();

        Ok(Package { metadata: opf.metadata, spine, toc })
    }
}

/// Text as the book wrote it: UTF-8 (with or without a byte-order mark), or UTF-16.
fn decode_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::novel::testing::*;

    #[test]
    fn paths_are_resolved_the_way_a_browser_would() {
        assert_eq!(resolve("OEBPS/content.opf", "text/ch1.xhtml"), "OEBPS/text/ch1.xhtml");
        assert_eq!(resolve("OEBPS/text/ch1.xhtml", "../images/a.png"), "OEBPS/images/a.png");
        assert_eq!(resolve("OEBPS/text/ch1.xhtml", "ch2.xhtml#part"), "OEBPS/text/ch2.xhtml");
        assert_eq!(resolve("content.opf", "a.xhtml"), "a.xhtml");
        assert_eq!(resolve("OEBPS/a.xhtml", "/images/x.png"), "images/x.png");
        assert_eq!(resolve("OEBPS/a.xhtml", "./b/./c.png"), "OEBPS/b/c.png");
        assert_eq!(resolve("OEBPS/a.xhtml", "../../../x.png"), "x.png", "can't climb out of the zip");
        assert_eq!(resolve("OEBPS/a.xhtml", "My%20Pic%C3%A9.png"), "OEBPS/My Picé.png");
    }

    #[test]
    fn percent_decoding_is_safe_on_odd_input() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%"), "%");
        assert_eq!(percent_decode("%4"), "%4");
        assert_eq!(percent_decode(""), "");
    }

    #[test]
    fn the_container_names_the_package_file() {
        assert_eq!(parse_container(CONTAINER).as_deref(), Some("OEBPS/content.opf"));
        assert_eq!(parse_container("<container/>"), None);
        assert_eq!(parse_container(r#"<rootfile full-path="/a/b.opf"/>"#).as_deref(), Some("a/b.opf"));
    }

    #[test]
    fn only_real_encryption_counts_as_drm() {
        let fonts = r#"<encryption><EncryptedData><EncryptionMethod Algorithm="http://www.idpf.org/2008/embedding"/></EncryptedData>
            <EncryptedData><EncryptionMethod Algorithm="http://ns.adobe.com/pdf/enc#RC"/></EncryptedData></encryption>"#;
        assert!(!is_drm(fonts));
        let locked = r#"<encryption><EncryptedData><EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/></EncryptedData></encryption>"#;
        assert!(is_drm(locked));
        assert!(!is_drm("<encryption/>"));
        assert!(is_drm(&format!("{fonts}{locked}")));
    }

    #[test]
    fn the_package_gives_title_series_manifest_and_reading_order() {
        let opf = parse_opf(
            r#"<package><metadata><dc:title>Vol 3 &amp; More</dc:title><dc:title>Second</dc:title>
               <meta name="calibre:series" content=" Sword Art "/><meta name="calibre:series_index" content="3.0"/></metadata>
               <manifest><item id="a" href="t/a.xhtml" media-type="application/xhtml+xml"/>
               <item id="n" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
               <item id="i" href="i%20x.png" media-type="image/png"/></manifest>
               <spine toc="ncx"><itemref idref="a"/><itemref idref="n"/></spine></package>"#,
            "OEBPS/content.opf",
        );
        assert_eq!(opf.metadata.title, "Vol 3 & More", "the first title, entities decoded");
        assert_eq!((opf.metadata.series.as_deref(), opf.metadata.series_index), (Some("Sword Art"), Some(3.0)));
        assert_eq!(opf.spine, ["a", "n"]);
        assert_eq!(opf.ncx_id.as_deref(), Some("ncx"));
        assert_eq!(opf.manifest[0].path, "OEBPS/t/a.xhtml");
        assert_eq!(opf.manifest[2].path, "OEBPS/i x.png");
        assert_eq!(opf.manifest[1].properties, "nav");
    }

    #[test]
    fn an_epub3_series_is_read_from_its_collection() {
        let opf = parse_opf(
            r##"<metadata><dc:title>B</dc:title>
               <meta property="belongs-to-collection" id="c1">Re:Zero</meta>
               <meta refines="#c1" property="collection-type">series</meta>
               <meta refines="#c1" property="group-position">12</meta></metadata>"##,
            "a.opf",
        );
        assert_eq!((opf.metadata.series.as_deref(), opf.metadata.series_index), (Some("Re:Zero"), Some(12.0)));
        // a collection that isn't a series is not the series
        let opf = parse_opf(
            r##"<metadata><meta property="belongs-to-collection" id="s">A Set</meta>
               <meta refines="#s" property="collection-type">set</meta>
               <meta property="belongs-to-collection" id="r">Real Series</meta>
               <meta refines="#r" property="collection-type">series</meta></metadata>"##,
            "a.opf",
        );
        assert_eq!(opf.metadata.series.as_deref(), Some("Real Series"));
        // calibre's own entry wins
        let opf = parse_opf(
            r##"<metadata><meta name="calibre:series" content="Calibre Name"/>
               <meta property="belongs-to-collection" id="c1">Other</meta></metadata>"##,
            "a.opf",
        );
        assert_eq!(opf.metadata.series.as_deref(), Some("Calibre Name"));
    }

    #[test]
    fn the_nav_page_gives_nested_entries_and_ignores_fragments() {
        let xml = r#"<nav epub:type="landmarks"><ol><li><a href="cover.xhtml">Cover</a></li></ol></nav>
            <nav epub:type="toc"><ol>
              <li><a href="ch1.xhtml">One</a></li>
              <li><a href="ch2.xhtml#s">Two <span>more</span></a><ol><li><a href="ch2.xhtml#x">Part</a></li></ol></li>
              <li><span>No link</span></li>
            </ol></nav>"#;
        let items = parse_nav(xml, "OEBPS/nav.xhtml");
        assert_eq!(
            items,
            vec![
                ("One".to_string(), "OEBPS/ch1.xhtml".to_string(), 0),
                ("Two more".to_string(), "OEBPS/ch2.xhtml".to_string(), 0),
                ("Part".to_string(), "OEBPS/ch2.xhtml".to_string(), 1),
            ]
        );
        // with no nav marked as the contents, the first one is used
        let items = parse_nav("<nav><ol><li><a href='a.xhtml'>A</a></li></ol></nav>", "n.xhtml");
        assert_eq!(items, vec![("A".to_string(), "a.xhtml".to_string(), 0)]);
    }

    #[test]
    fn the_ncx_gives_nested_entries() {
        let xml = r#"<ncx><navMap>
            <navPoint id="1"><navLabel><text>Part 1</text></navLabel><content src="p1.xhtml"/>
              <navPoint id="2"><navLabel><text> Chapter  1 </text></navLabel><content src="c1.xhtml#a"/></navPoint>
            </navPoint>
            <navPoint id="3"><navLabel><text>Part 2</text></navLabel><content src="p2.xhtml"/></navPoint>
            </navMap></ncx>"#;
        assert_eq!(
            parse_ncx(xml, "OEBPS/toc.ncx"),
            vec![
                ("Part 1".to_string(), "OEBPS/p1.xhtml".to_string(), 0),
                ("Chapter 1".to_string(), "OEBPS/c1.xhtml".to_string(), 1),
                ("Part 2".to_string(), "OEBPS/p2.xhtml".to_string(), 0),
            ]
        );
    }

    #[test]
    fn a_book_opens_with_its_reading_order_and_contents() {
        let dir = TempDir::new("book");
        let path = sample_epub(dir.path(), "a.epub", "Vol. 2", "Light Novel", "2");
        let mut epub = Epub::open(&path).unwrap();
        let package = epub.package().unwrap();
        assert_eq!(package.metadata.title, "Vol. 2");
        assert_eq!(package.metadata.series.as_deref(), Some("Light Novel"));
        assert_eq!(package.metadata.series_index, Some(2.0));
        assert_eq!(
            package.spine,
            ["OEBPS/text/ch1.xhtml", "OEBPS/text/illus.xhtml", "OEBPS/text/ch2.xhtml"]
        );
        let toc: Vec<(&str, usize, usize)> =
            package.toc.iter().map(|t| (t.title.as_str(), t.spine_index, t.depth)).collect();
        assert_eq!(toc, [("Chapter One", 0, 0), ("Chapter Two", 2, 0), ("A part", 2, 1)]);
        // the metadata alone is available without reading the rest
        assert_eq!(epub.metadata().unwrap().series_index, Some(2.0));
    }

    #[test]
    fn files_are_found_even_when_the_name_is_written_differently() {
        let dir = TempDir::new("names");
        let path = sample_epub(dir.path(), "a.epub", "T", "S", "1");
        let mut epub = Epub::open(&path).unwrap();
        assert!(epub.read("OEBPS/images/pic one.png").is_ok());
        assert!(epub.read("OEBPS/images/pic%20one.png").is_ok(), "percent-encoded");
        assert!(epub.read("oebps/IMAGES/PIC ONE.png").is_ok(), "any case");
        assert!(epub.read("/OEBPS/images/pic one.png").is_ok(), "a leading slash");
        assert_eq!(epub.read("nothing.png"), Err(EpubError::Missing("nothing.png".to_string())));
    }

    #[test]
    fn a_locked_book_is_refused_with_a_clear_reason() {
        let dir = TempDir::new("drm");
        let path = dir.path().join("locked.epub");
        write_zip(
            &path,
            &[
                ("META-INF/container.xml", CONTAINER.as_bytes().to_vec()),
                ("META-INF/encryption.xml", br#"<encryption><EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/></encryption>"#.to_vec()),
                ("OEBPS/content.opf", b"<package/>".to_vec()),
            ],
        );
        let err = Epub::open(&path).unwrap().package().unwrap_err();
        assert_eq!(err, EpubError::Drm);
        assert!(err.to_string().contains("DRM"));
    }

    #[test]
    fn things_that_are_not_books_fail_cleanly() {
        let dir = TempDir::new("bad");
        assert!(matches!(Epub::open(&dir.path().join("missing.epub")), Err(EpubError::Io(_))));
        let text = dir.path().join("notes.epub");
        std::fs::write(&text, "this is not a zip").unwrap();
        assert!(matches!(Epub::open(&text), Err(EpubError::NotEpub(_))));
        // a zip with no container file
        let empty = dir.path().join("empty.epub");
        write_zip(&empty, &[("readme.txt", b"hi".to_vec())]);
        assert!(matches!(Epub::open(&empty).unwrap().package(), Err(EpubError::Missing(_))));
        // a package with nothing to read
        let hollow = dir.path().join("hollow.epub");
        write_zip(
            &hollow,
            &[("META-INF/container.xml", CONTAINER.as_bytes().to_vec()), ("OEBPS/content.opf", b"<package><metadata/></package>".to_vec())],
        );
        assert!(matches!(Epub::open(&hollow).unwrap().package(), Err(EpubError::NotEpub(_))));
    }

    #[test]
    fn text_files_in_other_encodings_are_read() {
        assert_eq!(decode_text(b"\xEF\xBB\xBFhello"), "hello");
        assert_eq!(decode_text("héllo".as_bytes()), "héllo");
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("hi あ".encode_utf16().flat_map(|u| u.to_le_bytes())).collect();
        assert_eq!(decode_text(&utf16), "hi あ");
        let utf16be: Vec<u8> = [0xFE, 0xFF].into_iter().chain("hi".encode_utf16().flat_map(|u| u.to_be_bytes())).collect();
        assert_eq!(decode_text(&utf16be), "hi");
        assert_eq!(decode_text(b"bad \xFF byte"), "bad \u{FFFD} byte");
    }
}
