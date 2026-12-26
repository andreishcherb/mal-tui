//! The HTML that reviewers mix into their text, turned into styled and wrapped lines.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use regex::Regex;
use std::sync::LazyLock;

type Styled = Vec<(char, Modifier)>;

// not a style that gets drawn: it marks the characters of lines that belong in the middle
const CENTERED: Modifier = Modifier::HIDDEN;

/// <img src="..."> in the form the picture splitter reads.
pub fn images(text: &str) -> String {
    static IMG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<img\b[^>]*?\ssrc\s*=\s*["'](https://[^"'\s>]+)["'][^>]*>"#).expect("valid img regex")
    });
    IMG.replace_all(text, "img($1)").into_owned()
}

fn entities(text: &str) -> String {
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&(#x[0-9a-fA-F]+|#\d+|[a-z]+);").expect("valid entity regex"));
    ENTITY
        .replace_all(text, |c: &regex::Captures| {
            let name = &c[1];
            let found = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "hellip" => Some('…'),
                _ if name.starts_with("#x") => u32::from_str_radix(&name[2..], 16).ok().and_then(char::from_u32),
                _ => name.strip_prefix('#').and_then(|n| n.parse().ok()).and_then(char::from_u32),
            };
            found.map_or_else(|| c[0].to_string(), String::from)
        })
        .into_owned()
}

/// Known tags become formatting. Anything else, such as "<3", stays as written.
fn parse(html: &str) -> Styled {
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)<(/?)(b|strong|i|em|u|s|del|strike|br|p|div|center|h[1-6]|ul|ol|li|hr|blockquote|a|span|sup|sub|code|pre|img)\b([^<>]*)>",
        )
        .expect("valid tag regex")
    });
    static HREF: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#).expect("valid href regex"));

    let mut out = Styled::new();
    // how many of each are open: bold, italic, underline, strikethrough
    let mut open = [0u32; 4];
    let mut link: Option<String> = None;
    // open <center> and heading tags
    let mut centered = 0u32;
    let mut end = 0;
    let push = |out: &mut Styled, text: &str, open: &[u32; 4], centered: u32| {
        let kinds = [Modifier::BOLD, Modifier::ITALIC, Modifier::UNDERLINED, Modifier::CROSSED_OUT];
        let style = kinds
            .iter()
            .zip(open)
            .filter(|(_, n)| **n > 0)
            .fold(Modifier::empty(), |all, (m, _)| all | *m);
        let style = if centered > 0 { style | CENTERED } else { style };
        out.extend(entities(text).chars().map(|c| (c, style)));
    };
    // a block tag starts a new line, without piling up empty ones
    let new_line = |out: &mut Styled| {
        if out.last().is_some_and(|c| c.0 != '\n') {
            out.push(('\n', Modifier::empty()));
        }
    };

    for tag in TAG.captures_iter(html) {
        let all = tag.get(0).expect("the whole match");
        push(&mut out, &html[end..all.start()], &open, centered);
        end = all.end();
        let closing = !tag[1].is_empty();
        let name = tag[2].to_ascii_lowercase();
        let kind = match name.as_str() {
            "b" | "strong" => Some(0),
            "i" | "em" => Some(1),
            "u" => Some(2),
            "s" | "del" | "strike" => Some(3),
            heading if heading.len() == 2 && heading.starts_with('h') && heading != "hr" => {
                new_line(&mut out);
                centered = if closing { centered.saturating_sub(1) } else { centered + 1 };
                Some(0)
            }
            _ => None,
        };
        if let Some(kind) = kind {
            open[kind] = if closing { open[kind].saturating_sub(1) } else { open[kind] + 1 };
            if closing && name.starts_with('h') {
                new_line(&mut out);
            }
            continue;
        }
        match name.as_str() {
            "br" => out.push(('\n', Modifier::empty())),
            "center" => {
                new_line(&mut out);
                centered = if closing { centered.saturating_sub(1) } else { centered + 1 };
            }
            "p" | "div" | "ul" | "ol" | "blockquote" | "pre" => new_line(&mut out),
            "li" if !closing => {
                new_line(&mut out);
                push(&mut out, "• ", &open, centered);
            }
            "hr" => {
                new_line(&mut out);
                push(&mut out, "────────", &open, centered);
                new_line(&mut out);
            }
            "a" if !closing => link = HREF.captures(&tag[3]).map(|c| c[1].to_string()),
            "a" => {
                if let Some(url) = link.take() {
                    push(&mut out, &format!(" ({url})"), &open, centered);
                }
            }
            _ => {}
        }
    }
    push(&mut out, &html[end..], &open, centered);
    while out.last().is_some_and(|c| c.0 == '\n') {
        out.pop();
    }
    out
}

fn line(chars: &[(char, Modifier)]) -> Line<'static> {
    let spans: Vec<Span> = chars
        .chunk_by(|a, b| a.1 == b.1)
        .map(|run| {
            let text: String = run.iter().map(|c| c.0).collect();
            Span::styled(text, Style::default().add_modifier(run[0].1 - CENTERED))
        })
        .collect();
    let line = Line::from(spans);
    if chars.iter().any(|c| c.1.contains(CENTERED)) { line.centered() } else { line }
}

/// The text as lines no wider than `width`.
pub fn lines(html: &str, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in parse(html).split(|c| c.0 == '\n') {
        let mut current = Styled::new();
        for word in paragraph.split(|c| c.0.is_whitespace()).filter(|w| !w.is_empty()) {
            if !current.is_empty() {
                if current.len() + 1 + word.len() > width {
                    lines.push(line(&current));
                    current.clear();
                } else {
                    // the space keeps the style only inside a formatted stretch
                    let before = current[current.len() - 1].1;
                    current.push((' ', before & word[0].1));
                }
            }
            // a word longer than a line is cut
            for c in word {
                if current.len() == width {
                    lines.push(line(&current));
                    current.clear();
                }
                current.push(*c);
            }
        }
        lines.push(line(&current));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(html: &str, width: usize) -> Vec<String> {
        lines(html, width).iter().map(ToString::to_string).collect()
    }

    #[test]
    fn long_text_wraps_and_keeps_paragraphs() {
        assert_eq!(plain("aa bb cc\n\nabcdefg", 5), ["aa bb", "cc", "", "abcde", "fg"]);
    }

    #[test]
    fn tags_become_formatting() {
        let spans = &lines("a <b>bold <i>both</i></b> end", 40)[0].spans;
        assert!(spans.iter().any(|s| s.content.contains("both")
            && s.style.add_modifier.contains(Modifier::BOLD | Modifier::ITALIC)));
        assert_eq!(plain("<p>one</p><ul><li>two</li></ul>x<br>y", 40), ["one", "• two", "x", "y"]);
    }

    #[test]
    fn headings_and_centered_text_sit_in_the_middle() {
        use ratatui::layout::Alignment;
        let found = lines("<h1>Title</h1>body<center>mid</center>after", 40);
        let middle: Vec<bool> = found.iter().map(|l| l.alignment == Some(Alignment::Center)).collect();
        assert_eq!(middle, [true, false, true, false]);
    }

    #[test]
    fn links_entities_and_things_that_only_look_like_tags() {
        assert_eq!(plain("<a href=\"https://x/\">here</a>", 40), ["here (https://x/)"]);
        assert_eq!(plain("I <3 it &amp; a < b &#33; <center>&lt;b&gt;</center>", 40), ["I <3 it & a < b !", "<b>"]);
        assert_eq!(images("<img width=\"9\" src=\"https://x/a.gif\">"), "img(https://x/a.gif)");
    }
}
