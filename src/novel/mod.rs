// Reading novels (light novels, ranobe) from EPUB files in the terminal.
//
// MAL only tracks novels, it has no text, and there is no free service for them the way
// MangaDex is for manga. So the reader opens EPUB files you already have: it looks for the
// book in a folder you name in the config (`novel_library`), reads the book's text and
// pictures, and shows them one page at a time.
//
//   markup    a forgiving tag reader (EPUB pages are web pages, and real ones are often sloppy)
//   epub      opening the zip, the package file, the table of contents, DRM detection
//   content   turning one page of an EPUB into paragraphs, headings and pictures
//   layout    wrapping text to the terminal's width and cutting it into screens
//   library   finding the books in a folder and matching them to a MAL entry
//   progress  remembering where you stopped in each book

pub mod content;
pub mod epub;
pub mod layout;
pub mod library;
pub mod markup;
pub mod progress;

/// Whether a MAL media type is a novel rather than a comic.
pub fn is_novel(media_type: &str) -> bool {
    matches!(media_type, "novel" | "light_novel")
}

#[cfg(test)]
pub mod testing {
    //! Builds small EPUB files for the tests.
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// A folder that is removed when it goes out of scope.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "mal-tui-test-{}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst),
                name
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    /// Writes a zip with the given (name, bytes) entries.
    pub fn write_zip(path: &Path, entries: &[(&str, Vec<u8>)]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    pub const CONTAINER: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

    pub fn page(body: &str) -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>x</title></head><body>{body}</body></html>"#
        )
        .into_bytes()
    }

    /// A small valid PNG.
    pub fn png() -> Vec<u8> {
        let mut out = Vec::new();
        let image = image::RgbImage::from_fn(8, 12, |x, y| image::Rgb([(x * 30) as u8, (y * 20) as u8, 120]));
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// An EPUB with a calibre series, two chapters, an illustration page and both kinds of
    /// table of contents. Returns its path.
    pub fn sample_epub(dir: &Path, file: &str, title: &str, series: &str, index: &str) -> PathBuf {
        let opf = format!(
            r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>{title}</dc:title>
    <dc:identifier id="id">x</dc:identifier>
    <meta name="calibre:series" content="{series}"/>
    <meta name="calibre:series_index" content="{index}"/>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="c1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ill" href="text/illus.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="img" href="images/pic one.png" media-type="image/png"/>
  </manifest>
  <spine><itemref idref="c1"/><itemref idref="ill"/><itemref idref="c2"/></spine>
</package>"#
        );
        let nav = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
<nav epub:type="toc"><ol>
<li><a href="text/ch1.xhtml">Chapter One</a></li>
<li><a href="text/ch2.xhtml#start">Chapter <span>Two</span></a><ol><li><a href="text/ch2.xhtml#sub">A part</a></li></ol></li>
</ol></nav></body></html>"#;
        let path = dir.join(file);
        write_zip(
            &path,
            &[
                ("mimetype", b"application/epub+zip".to_vec()),
                ("META-INF/container.xml", CONTAINER.as_bytes().to_vec()),
                ("OEBPS/content.opf", opf.into_bytes()),
                ("OEBPS/nav.xhtml", nav.as_bytes().to_vec()),
                ("OEBPS/text/ch1.xhtml", page("<h1>Chapter One</h1><p>It was a dark night.</p><p>Nothing &amp; no one moved.</p>")),
                ("OEBPS/text/illus.xhtml", page(r#"<div><img src="../images/pic%20one.png" alt="the cover"/></div>"#)),
                ("OEBPS/text/ch2.xhtml", page("<h1>Chapter Two</h1><p>Morning came.</p>")),
                ("OEBPS/images/pic one.png", png()),
            ],
        );
        path
    }
}
