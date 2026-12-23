// Turning one page of an EPUB (XHTML) into paragraphs, headings and pictures.

use super::epub::resolve;
use super::markup::{Token, attr, tokenize};

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading { level: u8, text: String },
    Paragraph(String),
    Quote(String),
    Rule,
    /// an empty paragraph, which books use for an extra gap such as a scene break
    Blank,
    /// a picture, as a path inside the zip
    Image { path: String, alt: String },
}

// tags that start and end a block of text
const BLOCK_TAGS: &[&str] = &[
    "p", "div", "section", "article", "aside", "header", "footer", "main", "figure", "figcaption",
    "dd", "dt", "dl", "tr", "table", "pre", "body", "html",
];

// tags whose content is not part of the text: ruby readings (`<rt>`) would otherwise be mixed
// into the words they explain
const HIDDEN_TAGS: &[&str] = &["head", "script", "style", "rt", "rp", "title", "nav"];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Paragraph,
    Heading(u8),
}

struct Builder<'a> {
    doc_path: &'a str,
    blocks: Vec<Block>,
    text: String,
    prefix: String,
    kind: Kind,
    // `None` for a bulleted list, the count so far for a numbered one
    lists: Vec<Option<u32>>,
    quote_depth: usize,
    hidden: Option<(String, usize)>,
}

impl<'a> Builder<'a> {
    fn flush(&mut self) {
        let raw = std::mem::take(&mut self.text);
        let prefix = std::mem::take(&mut self.prefix);
        let had_break = raw.contains('\n');
        let lines: Vec<&str> = raw.split('\n').map(str::trim).collect();
        let body = lines.join("\n");
        let body = body.trim_matches('\n');
        if body.trim().is_empty() {
            if had_break && prefix.is_empty() {
                self.blocks.push(Block::Blank);
            }
            return;
        }
        let text = format!("{prefix}{body}");
        self.blocks.push(match self.kind {
            Kind::Heading(level) => Block::Heading { level, text: text.replace('\n', " ") },
            Kind::Paragraph if self.quote_depth > 0 => Block::Quote(text),
            Kind::Paragraph => Block::Paragraph(text),
        });
    }

    fn picture(&mut self, attrs: &[(String, String)]) {
        let Some(src) = attr(attrs, "src").or_else(|| attr(attrs, "href")) else {
            return;
        };
        if src.is_empty() || src.starts_with("data:") || src.contains("://") {
            return;
        }
        self.flush();
        self.blocks.push(Block::Image {
            path: resolve(self.doc_path, src),
            alt: attr(attrs, "alt").unwrap_or("").trim().to_string(),
        });
    }

    fn start(&mut self, name: &str, attrs: &[(String, String)], self_closing: bool) {
        if HIDDEN_TAGS.contains(&name) {
            if !self_closing {
                self.hidden = Some((name.to_string(), 1));
            }
            return;
        }
        match name {
            "br" => self.text.push('\n'),
            "hr" => {
                self.flush();
                self.blocks.push(Block::Rule);
            }
            "img" | "image" => self.picture(attrs),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.kind = Kind::Heading(name.as_bytes()[1] - b'0');
            }
            "ul" => {
                self.flush();
                self.lists.push(None);
            }
            "ol" => {
                self.flush();
                self.lists.push(Some(0));
            }
            "li" => {
                self.flush();
                self.prefix = match self.lists.last_mut() {
                    Some(Some(count)) => {
                        *count += 1;
                        format!("{count}. ")
                    }
                    _ => "• ".to_string(),
                };
            }
            "blockquote" => {
                self.flush();
                self.quote_depth += 1;
            }
            _ if BLOCK_TAGS.contains(&name) => self.flush(),
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.kind = Kind::Paragraph;
            }
            "ul" | "ol" => {
                self.flush();
                self.lists.pop();
            }
            "li" => self.flush(),
            "blockquote" => {
                self.flush();
                self.quote_depth = self.quote_depth.saturating_sub(1);
            }
            _ if BLOCK_TAGS.contains(&name) => self.flush(),
            _ => {}
        }
    }

    fn text(&mut self, text: &str) {
        for ch in text.chars() {
            if ch.is_whitespace() {
                // runs of whitespace are one space, and lines don't start with one
                if !self.text.is_empty() && !self.text.ends_with(' ') && !self.text.ends_with('\n') {
                    self.text.push(' ');
                }
            } else {
                self.text.push(ch);
            }
        }
    }
}

/// The blocks of one page. `doc_path` is where the page lives in the zip, so that the pictures
/// it names can be found.
pub fn blocks_from_html(html: &str, doc_path: &str) -> Vec<Block> {
    let mut builder = Builder {
        doc_path,
        blocks: Vec::new(),
        text: String::new(),
        prefix: String::new(),
        kind: Kind::Paragraph,
        lists: Vec::new(),
        quote_depth: 0,
        hidden: None,
    };
    for token in tokenize(html) {
        if let Some((name, depth)) = builder.hidden.as_mut() {
            match &token {
                // a head that was never closed ends where the body starts
                Token::Start { name: n, .. } if name == "head" && n == "body" => builder.hidden = None,
                Token::Start { name: n, self_closing: false, .. } if n == name => *depth += 1,
                Token::End { name: n } if n == name => {
                    *depth -= 1;
                    if *depth == 0 {
                        builder.hidden = None;
                    }
                }
                _ => {}
            }
            if builder.hidden.is_some() {
                continue;
            }
            if !matches!(&token, Token::Start { name: n, .. } if n == "body") {
                continue;
            }
        }
        match token {
            Token::Start { name, attrs, self_closing } => builder.start(&name, &attrs, self_closing),
            Token::End { name } => builder.end(&name),
            Token::Text(text) => builder.text(&text),
        }
    }
    builder.flush();
    builder.blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocks(html: &str) -> Vec<Block> {
        blocks_from_html(html, "OEBPS/text/ch1.xhtml")
    }

    fn para(t: &str) -> Block {
        Block::Paragraph(t.to_string())
    }

    #[test]
    fn paragraphs_and_headings_come_out_in_order() {
        assert_eq!(
            blocks("<body><h1>Title</h1><p>First.</p><h2 class='x'>Sub</h2><p>Second.</p></body>"),
            vec![
                Block::Heading { level: 1, text: "Title".into() },
                para("First."),
                Block::Heading { level: 2, text: "Sub".into() },
                para("Second."),
            ]
        );
    }

    #[test]
    fn whitespace_and_inline_tags_are_tidied_into_plain_text() {
        assert_eq!(
            blocks("<p>  Hello\n   <em>big</em>   <a href='x'>wide</a>\t world&nbsp;&amp; co.  </p>"),
            vec![para("Hello big wide world & co.")]
        );
        // words split by a tag in the middle stay together
        assert_eq!(blocks("<p>un<b>believ</b>able</p>"), vec![para("unbelievable")]);
    }

    #[test]
    fn line_breaks_stay_inside_a_paragraph_and_an_empty_paragraph_is_a_gap() {
        assert_eq!(blocks("<p>one<br/>two<br />three</p>"), vec![para("one\ntwo\nthree")]);
        assert_eq!(blocks("<p>a</p><p><br/></p><p>b</p>"), vec![para("a"), Block::Blank, para("b")]);
        // an empty paragraph with no break is nothing
        assert_eq!(blocks("<p>a</p><p></p><p>  </p><p>b</p>"), vec![para("a"), para("b")]);
    }

    #[test]
    fn text_outside_paragraphs_is_still_text() {
        assert_eq!(blocks("<body>loose<div>in div<div>nested</div></div>tail</body>"), vec![para("loose"), para("in div"), para("nested"), para("tail")]);
        assert_eq!(blocks("just text"), vec![para("just text")]);
        assert!(blocks("").is_empty());
        assert!(blocks("<html><body></body></html>").is_empty());
    }

    #[test]
    fn pictures_are_found_with_their_paths_worked_out() {
        let found = blocks(
            r#"<div><img src="../images/pic%20one.png" alt=" A cover "/></div>
               <svg><image xlink:href="art.jpg"/></svg><img src="data:image/png;base64,xxxx"/><img src="http://x/y.png"/><img/>"#,
        );
        assert_eq!(
            found,
            vec![
                Block::Image { path: "OEBPS/images/pic one.png".into(), alt: "A cover".into() },
                Block::Image { path: "OEBPS/text/art.jpg".into(), alt: "".into() },
            ]
        );
        // text before a picture is its own paragraph
        assert_eq!(
            blocks(r#"<p>before<img src="a.png"/>after</p>"#),
            vec![para("before"), Block::Image { path: "OEBPS/text/a.png".into(), alt: "".into() }, para("after")]
        );
    }

    #[test]
    fn lists_are_bulleted_or_numbered_and_numbering_restarts() {
        assert_eq!(
            blocks("<ul><li>a</li><li>b</li></ul><ol><li>x</li><li>y</li></ol><ol><li>again</li></ol>"),
            vec![para("• a"), para("• b"), para("1. x"), para("2. y"), para("1. again")]
        );
        assert!(blocks("<ul><li></li></ul>").is_empty(), "an empty item is nothing");
    }

    #[test]
    fn quotes_and_rules() {
        assert_eq!(
            blocks("<p>a</p><blockquote><p>quoted</p><blockquote>deeper</blockquote></blockquote><hr/><p>b</p>"),
            vec![para("a"), Block::Quote("quoted".into()), Block::Quote("deeper".into()), Block::Rule, para("b")]
        );
    }

    #[test]
    fn ruby_readings_head_and_scripts_are_not_text() {
        assert_eq!(blocks("<p><ruby>漢字<rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby>です</p>"), vec![para("漢字です")]);
        assert_eq!(
            blocks("<html><head><title>Book</title><style>p{}</style><script>var a;</script></head><body><p>text</p></body></html>"),
            vec![para("text")]
        );
        assert_eq!(blocks("<p>a<script>x < y</script>b</p>"), vec![para("ab")]);
        // a table of contents page has nothing to read
        assert!(blocks("<nav><ol><li><a href='a'>A</a></li></ol></nav>").is_empty());
    }

    #[test]
    fn a_head_that_is_never_closed_does_not_swallow_the_book() {
        assert_eq!(blocks("<html><head><title>x</title><body><p>text</p></body></html>"), vec![para("text")]);
    }

    #[test]
    fn headings_stay_on_one_line_and_end_cleanly() {
        assert_eq!(
            blocks("<h1>Two<br/>Lines</h1><p>after</p>"),
            vec![Block::Heading { level: 1, text: "Two Lines".into() }, para("after")]
        );
        // an unclosed heading doesn't turn everything after it into headings
        let found = blocks("<h2>Oops<p>body</p>");
        assert_eq!(found[0], Block::Heading { level: 2, text: "Oops".into() });
    }

    #[test]
    fn sloppy_and_hostile_markup_does_not_panic() {
        for html in ["<p><b><i>unclosed", "</p></div></ul>", "<ul><li>a</ul></ol>", "<<<>>>", "<img src=", "&", "<p>\u{0}</p>", "<h9>x</h9>"] {
            let _ = blocks(html);
        }
    }
}
