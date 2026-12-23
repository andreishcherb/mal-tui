// A forgiving tag reader for the XHTML and XML inside EPUB files.
//
// A strict XML parser would turn away many real books: they are full of `&nbsp;` and other
// entities XML doesn't know, unclosed tags and stray `<`. This reader takes what it can
// from any markup and never fails.

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// `name` is lowercase without a namespace prefix: `<dc:Title>` is "title"
    Start { name: String, attrs: Vec<(String, String)>, self_closing: bool },
    End { name: String },
    /// text with its entities decoded
    Text(String),
}

/// A name without its namespace prefix: "xlink:href" -> "href".
pub fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// The value of an attribute, whatever its namespace prefix.
pub fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(key, _)| local(key) == name).map(|(_, value)| value.as_str())
}

fn named_entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "bull" => '•',
        "middot" => '·',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "deg" => '°',
        "times" => '×',
        "divide" => '÷',
        "plusmn" => '±',
        "frac12" => '½',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "cent" => '¢',
        "sect" => '§',
        "para" => '¶',
        "iexcl" => '¡',
        "iquest" => '¿',
        "agrave" => 'à',
        "aacute" => 'á',
        "acirc" => 'â',
        "atilde" => 'ã',
        "auml" => 'ä',
        "aring" => 'å',
        "aelig" => 'æ',
        "ccedil" => 'ç',
        "egrave" => 'è',
        "eacute" => 'é',
        "ecirc" => 'ê',
        "euml" => 'ë',
        "igrave" => 'ì',
        "iacute" => 'í',
        "icirc" => 'î',
        "iuml" => 'ï',
        "ntilde" => 'ñ',
        "ograve" => 'ò',
        "oacute" => 'ó',
        "ocirc" => 'ô',
        "otilde" => 'õ',
        "ouml" => 'ö',
        "oslash" => 'ø',
        "ugrave" => 'ù',
        "uacute" => 'ú',
        "ucirc" => 'û',
        "uuml" => 'ü',
        "yacute" => 'ý',
        "szlig" => 'ß',
        "Eacute" => 'É',
        "Agrave" => 'À',
        "Auml" => 'Ä',
        "Ouml" => 'Ö',
        "Uuml" => 'Ü',
        "Ntilde" => 'Ñ',
        _ => return None,
    })
}

/// Replaces `&name;`, `&#123;` and `&#x1F;` with the characters they stand for. Anything it
/// doesn't know stays as written.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        // an entity is short: look for its ';' close by
        let decoded = rest[1..]
            .char_indices()
            .take(12)
            .find(|(_, c)| *c == ';')
            .and_then(|(end, _)| {
                let body = &rest[1..1 + end];
                let ch = if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = body.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    named_entity(body)
                };
                ch.map(|c| (c, end + 2))
            });
        match decoded {
            Some((ch, consumed)) => {
                out.push(ch);
                rest = &rest[consumed..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Splits markup into tags and text. Comments, doctypes and processing instructions are
/// dropped, and so is everything inside `<script>` and `<style>`.
pub fn tokenize(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::new();
    let mut text_start = 0;
    let mut i = 0;

    fn flush(tokens: &mut Vec<Token>, text: &str) {
        if !text.is_empty() {
            tokens.push(Token::Text(decode_entities(text)));
        }
    }

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &src[i..];
        if rest.starts_with("<!--") {
            flush(&mut tokens, &src[text_start..i]);
            i = rest.find("-->").map(|e| i + e + 3).unwrap_or(bytes.len());
            text_start = i;
        } else if rest.starts_with("<![CDATA[") {
            flush(&mut tokens, &src[text_start..i]);
            let end = rest.find("]]>").map(|e| i + e).unwrap_or(bytes.len());
            let body = &src[i + 9..end.max(i + 9)];
            if !body.is_empty() {
                tokens.push(Token::Text(body.to_string()));
            }
            i = (end + 3).min(bytes.len());
            text_start = i;
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            flush(&mut tokens, &src[text_start..i]);
            i = rest.find('>').map(|e| i + e + 1).unwrap_or(bytes.len());
            text_start = i;
        } else if rest.starts_with("</") && bytes.get(i + 2).is_some_and(|b| b.is_ascii_alphabetic()) {
            flush(&mut tokens, &src[text_start..i]);
            let end = rest.find('>').map(|e| i + e).unwrap_or(bytes.len());
            let name = src[i + 2..end].trim().to_ascii_lowercase();
            tokens.push(Token::End { name: local(&name).to_string() });
            i = (end + 1).min(bytes.len());
            text_start = i;
        } else if bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) {
            flush(&mut tokens, &src[text_start..i]);
            let (token, next) = parse_start_tag(src, i);
            let raw_text = match &token {
                Token::Start { name, self_closing: false, .. } if name == "script" || name == "style" => Some(name.clone()),
                _ => None,
            };
            tokens.push(token);
            i = next;
            if let Some(name) = raw_text {
                // skip to the matching close tag
                let lower = src[i..].to_ascii_lowercase();
                let close = lower.find(&format!("</{name}")).map(|e| i + e).unwrap_or(bytes.len());
                let end = src[close..].find('>').map(|e| close + e + 1).unwrap_or(bytes.len());
                tokens.push(Token::End { name });
                i = end;
            }
            text_start = i;
        } else {
            // a lone '<' in the text
            i += 1;
        }
    }
    flush(&mut tokens, &src[text_start..]);
    tokens
}

// parses `<name attr="value" ...>` starting at `start` (which is the '<'); returns the token and
// where reading goes on
fn parse_start_tag(src: &str, start: usize) -> (Token, usize) {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let name_start = i;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' && bytes[i] != b'>' {
        i += 1;
    }
    let name = local(&src[name_start..i].to_ascii_lowercase()).to_string();
    let mut attrs = Vec::new();
    let mut self_closing = false;

    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'>' => {
                i += 1;
                break;
            }
            b'/' => {
                if bytes.get(i + 1) == Some(&b'>') {
                    self_closing = true;
                    i += 2;
                    break;
                }
                i += 1;
            }
            _ => {
                let key_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'='
                    && bytes[i] != b'>'
                    && !(bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>'))
                {
                    i += 1;
                }
                let key = src[key_start..i].to_ascii_lowercase();
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let mut value = String::new();
                if bytes.get(i) == Some(&b'=') {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    match bytes.get(i) {
                        Some(&quote) if quote == b'"' || quote == b'\'' => {
                            i += 1;
                            let value_start = i;
                            while i < bytes.len() && bytes[i] != quote {
                                i += 1;
                            }
                            value = decode_entities(&src[value_start..i]);
                            i = (i + 1).min(bytes.len());
                        }
                        _ => {
                            let value_start = i;
                            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                                i += 1;
                            }
                            value = decode_entities(&src[value_start..i]);
                        }
                    }
                }
                if !key.is_empty() {
                    attrs.push((key, value));
                }
            }
        }
    }
    (Token::Start { name, attrs, self_closing }, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(name: &str, attrs: &[(&str, &str)], self_closing: bool) -> Token {
        Token::Start {
            name: name.to_string(),
            attrs: attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            self_closing,
        }
    }

    fn text(t: &str) -> Token {
        Token::Text(t.to_string())
    }

    #[test]
    fn entities_decode_named_decimal_and_hex() {
        assert_eq!(decode_entities("Tom &amp; Jerry"), "Tom & Jerry");
        assert_eq!(decode_entities("a&nbsp;b"), "a\u{a0}b");
        assert_eq!(decode_entities("&#8212;&#x2014;&mdash;"), "———");
        assert_eq!(decode_entities("caf&eacute;"), "café");
        assert_eq!(decode_entities("&#12354;"), "あ");
    }

    #[test]
    fn unknown_or_broken_entities_stay_as_written() {
        assert_eq!(decode_entities("&bogus; & more &"), "&bogus; & more &");
        assert_eq!(decode_entities("fish &chips"), "fish &chips");
        assert_eq!(decode_entities("&#xZZ;"), "&#xZZ;");
        assert_eq!(decode_entities("&#99999999999;"), "&#99999999999;");
        assert_eq!(decode_entities("no entities"), "no entities");
        assert_eq!(decode_entities("&"), "&");
    }

    #[test]
    fn tags_text_and_attributes_are_read() {
        let tokens = tokenize(r#"<p class="a b" id='x'>Hello <b>big</b> world</p>"#);
        assert_eq!(
            tokens,
            vec![
                start("p", &[("class", "a b"), ("id", "x")], false),
                text("Hello "),
                start("b", &[], false),
                text("big"),
                Token::End { name: "b".into() },
                text(" world"),
                Token::End { name: "p".into() },
            ]
        );
    }

    #[test]
    fn namespaces_are_dropped_from_tag_names_and_found_in_attributes() {
        let tokens = tokenize(r#"<dc:Title>x</dc:Title><image xlink:href="a.png" width=10 hidden/>"#);
        assert_eq!(tokens[0], start("title", &[], false));
        assert_eq!(tokens[2], Token::End { name: "title".into() });
        let Token::Start { attrs, self_closing, .. } = &tokens[3] else { panic!() };
        assert!(*self_closing);
        assert_eq!(attr(attrs, "href"), Some("a.png"));
        assert_eq!(attr(attrs, "width"), Some("10"));
        assert_eq!(attr(attrs, "hidden"), Some(""));
        assert_eq!(attr(attrs, "missing"), None);
    }

    #[test]
    fn comments_doctypes_scripts_and_styles_vanish() {
        let tokens = tokenize(
            "<?xml version='1.0'?><!DOCTYPE html><!-- note --><p>a</p><style>p { color: red }</style><script>if (a < b) {}</script><p>b</p>",
        );
        let words: Vec<&Token> = tokens.iter().filter(|t| matches!(t, Token::Text(_))).collect();
        assert_eq!(words, vec![&text("a"), &text("b")]);
    }

    #[test]
    fn cdata_is_text_that_is_not_decoded() {
        assert_eq!(tokenize("<![CDATA[a &amp; <b>]]>"), vec![text("a &amp; <b>")]);
    }

    #[test]
    fn sloppy_markup_never_fails() {
        // a stray '<', a '>' inside a quoted value, an unclosed tag, and nothing at all
        assert_eq!(tokenize("1 < 2"), vec![text("1 < 2")]);
        let t = tokenize(r#"<a title="x > y">link</a>"#);
        let Token::Start { attrs, .. } = &t[0] else { panic!() };
        assert_eq!(attr(attrs, "title"), Some("x > y"));
        assert!(!tokenize("<p>text <b").is_empty());
        assert!(tokenize("").is_empty());
        let _ = tokenize("<");
        let _ = tokenize("<p attr=");
        let _ = tokenize("</");
        let _ = tokenize("<!--");
        let _ = tokenize("<![CDATA[");
    }

    #[test]
    fn multibyte_text_survives() {
        assert_eq!(tokenize("<p>日本語 — ñ</p>")[1], text("日本語 — ñ"));
    }
}
