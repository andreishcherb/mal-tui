// Fitting text to the terminal: wrapping to a width, and cutting the result into screens.
//
// A pause in the text is a row, and so is a picture. A screen is either a run of text rows or a
// single picture, so an illustration always gets a page to itself.

use super::content::Block;
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Normal,
    Heading,
    Quote,
    Center,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Text { text: String, style: Style },
    Blank,
    /// the picture at this position in `Layout::images`
    Image(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageRef {
    pub path: String,
    pub alt: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub rows: Vec<Row>,
    pub images: Vec<ImageRef>,
}

// ---------- wrapping ----------

struct Unit {
    text: String,
    width: usize,
    space_before: bool,
}

// A line cut into pieces that can't be split: a word, or one wide character. Japanese and
// Chinese have no spaces, so a line may break between any two of their characters.
fn units(line: &str) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    let mut word = String::new();
    let mut word_width = 0;
    let mut word_space = false;
    let mut space = false;

    for ch in line.chars() {
        if ch.is_whitespace() {
            if !word.is_empty() {
                units.push(Unit { text: std::mem::take(&mut word), width: word_width, space_before: word_space });
                word_width = 0;
            }
            space = true;
            continue;
        }
        let width = ch.width().unwrap_or(0);
        if width >= 2 {
            if !word.is_empty() {
                units.push(Unit { text: std::mem::take(&mut word), width: word_width, space_before: word_space });
                word_width = 0;
            }
            units.push(Unit { text: ch.to_string(), width, space_before: space });
            space = false;
            continue;
        }
        if width == 0 && word.is_empty() {
            // an accent or other mark with no letter of its own in this word: keep it with
            // what came before
            if let Some(last) = units.last_mut() {
                last.text.push(ch);
            }
            continue;
        }
        if word.is_empty() {
            word_space = space;
            space = false;
        }
        word.push(ch);
        word_width += width;
    }
    if !word.is_empty() {
        units.push(Unit { text: word, width: word_width, space_before: word_space });
    }
    units
}

/// Cuts `text` into lines no wider than `width` columns. Explicit line breaks are kept.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let units = units(line);
        if units.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_width = 0;
        for unit in units {
            let gap = usize::from(!current.is_empty() && unit.space_before);
            if current_width + gap + unit.width <= width {
                if gap == 1 {
                    current.push(' ');
                }
                current.push_str(&unit.text);
                current_width += gap + unit.width;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
            }
            if unit.width <= width {
                current = unit.text;
                current_width = unit.width;
            } else {
                // a word longer than the line: cut it where the line ends
                for ch in unit.text.chars() {
                    let w = ch.width().unwrap_or(0);
                    if current_width + w > width && !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                        current_width = 0;
                    }
                    current.push(ch);
                    current_width += w;
                }
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    lines
}

// ---------- laying out a page ----------

// one empty row between blocks of text: none at the start, none twice, none next to a picture
fn gap(rows: &mut Vec<Row>) {
    if !matches!(rows.last(), None | Some(Row::Blank) | Some(Row::Image(_))) {
        rows.push(Row::Blank);
    }
}

pub fn layout(blocks: &[Block], width: usize) -> Layout {
    let width = width.max(8);
    let mut rows: Vec<Row> = Vec::new();
    let mut images: Vec<ImageRef> = Vec::new();
    let text = |line: String, style: Style| Row::Text { text: line, style };

    for block in blocks {
        match block {
            Block::Paragraph(t) => {
                gap(&mut rows);
                rows.extend(wrap(t, width).into_iter().map(|l| text(l, Style::Normal)));
            }
            Block::Quote(t) => {
                gap(&mut rows);
                rows.extend(wrap(t, width.saturating_sub(4)).into_iter().map(|l| text(format!("    {l}"), Style::Quote)));
            }
            Block::Heading { text: t, .. } => {
                gap(&mut rows);
                rows.extend(wrap(t, width).into_iter().map(|l| text(l, Style::Heading)));
                rows.push(Row::Blank);
            }
            Block::Rule => {
                gap(&mut rows);
                rows.push(text("* * *".to_string(), Style::Center));
                rows.push(Row::Blank);
            }
            Block::Blank => {
                if !rows.is_empty() && !matches!(rows.last(), Some(Row::Image(_))) {
                    gap(&mut rows);
                    rows.push(Row::Blank);
                }
            }
            Block::Image { path, alt } => {
                while matches!(rows.last(), Some(Row::Blank)) {
                    rows.pop();
                }
                images.push(ImageRef { path: path.clone(), alt: alt.clone() });
                rows.push(Row::Image(images.len() - 1));
            }
        }
    }
    while matches!(rows.last(), Some(Row::Blank)) {
        rows.pop();
    }
    Layout { rows, images }
}

// ---------- screens ----------

impl Layout {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn is_image(&self, row: usize) -> bool {
        matches!(self.rows.get(row), Some(Row::Image(_)))
    }

    // the first row that isn't an empty one
    fn skip_blanks(&self, mut row: usize) -> usize {
        while matches!(self.rows.get(row), Some(Row::Blank)) && row + 1 < self.rows.len() {
            row += 1;
        }
        row
    }

    /// Where a screen that starts at `top` ends (the first row after it). A screen is up to
    /// `height` rows of text, or one picture.
    pub fn page_end(&self, top: usize, height: usize) -> usize {
        if top >= self.rows.len() {
            return self.rows.len();
        }
        if self.is_image(top) {
            return top + 1;
        }
        let mut end = top;
        while end < self.rows.len() && end - top < height.max(1) && !self.is_image(end) {
            end += 1;
        }
        end
    }

    /// Whether the screen at `top` shows the last row.
    pub fn at_end(&self, top: usize, height: usize) -> bool {
        self.page_end(top, height) >= self.rows.len()
    }

    /// Where the next screen starts, or `top` itself when this is the last one.
    pub fn next_top(&self, top: usize, height: usize) -> usize {
        let end = self.page_end(top, height);
        if end >= self.rows.len() { top } else { self.skip_blanks(end) }
    }

    /// Where the screen before the one at `top` starts.
    pub fn prev_top(&self, top: usize, height: usize) -> usize {
        if top == 0 {
            return 0;
        }
        if self.is_image(top - 1) {
            return top - 1;
        }
        let mut start = top;
        while start > 0 && top - start < height.max(1) && !self.is_image(start - 1) {
            start -= 1;
        }
        while start + 1 < top && matches!(self.rows.get(start), Some(Row::Blank)) {
            start += 1;
        }
        start.min(top - 1)
    }

    /// One row down (a picture counts as one step), without running past the end.
    pub fn scroll_down(&self, top: usize, height: usize) -> usize {
        if self.is_image(top) {
            return if top + 1 < self.rows.len() { top + 1 } else { top };
        }
        if self.at_end(top, height) { top } else { top + 1 }
    }

    pub fn scroll_up(&self, top: usize) -> usize {
        top.saturating_sub(1)
    }

    /// How far into the page `top` is, as 0.0 to 1.0, so a position survives a change of width.
    pub fn fraction(&self, top: usize) -> f32 {
        if self.rows.len() <= 1 { 0.0 } else { top as f32 / (self.rows.len() - 1) as f32 }
    }

    pub fn top_for_fraction(&self, fraction: f32) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        let row = (fraction.clamp(0.0, 1.0) * (self.rows.len() - 1) as f32).round() as usize;
        row.min(self.rows.len() - 1)
    }

    /// The start of the last screen.
    pub fn last_top(&self, height: usize) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        self.prev_top(self.rows.len(), height).min(self.rows.len() - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(t: &str) -> Block {
        Block::Paragraph(t.to_string())
    }

    fn texts(layout: &Layout) -> Vec<String> {
        layout
            .rows
            .iter()
            .map(|r| match r {
                Row::Text { text, .. } => text.clone(),
                Row::Blank => "·".to_string(),
                Row::Image(i) => format!("[image {i}]"),
            })
            .collect()
    }

    #[test]
    fn words_wrap_at_the_width() {
        assert_eq!(wrap("the quick brown fox jumps", 10), ["the quick", "brown fox", "jumps"]);
        assert_eq!(wrap("exactly ten", 11), ["exactly ten"]);
        assert_eq!(wrap("exactly ten", 10), ["exactly", "ten"]);
        assert_eq!(wrap("", 10), [""]);
        assert_eq!(wrap("one", 10), ["one"]);
    }

    #[test]
    fn a_word_longer_than_the_line_is_cut() {
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a abcdefgh b", 5), ["a", "abcde", "fgh b"]);
    }

    #[test]
    fn japanese_wraps_between_characters_by_display_width() {
        // each character is two columns wide
        assert_eq!(wrap("これはテストです", 8), ["これはテ", "ストです"]);
        // mixed text keeps english words whole and counts the wide characters double
        assert_eq!(wrap("Hello 世界 foo", 9), ["Hello 世", "界 foo"]);
        assert_eq!(wrap("日本語", 3), ["日", "本", "語"], "an odd width wastes a column rather than splitting a character");
    }

    #[test]
    fn explicit_line_breaks_are_kept_including_empty_lines() {
        assert_eq!(wrap("one\ntwo", 10), ["one", "two"]);
        assert_eq!(wrap("one\n\ntwo", 10), ["one", "", "two"]);
    }

    #[test]
    fn combining_marks_take_no_room() {
        assert_eq!(wrap("e\u{301}e\u{301}e\u{301}", 3).len(), 1);
        assert_eq!(wrap("a \u{301}b", 10).len(), 1, "a stray mark doesn't panic");
    }

    #[test]
    fn nonsense_widths_do_not_panic() {
        assert!(!wrap("some text", 0).is_empty());
        assert!(!wrap("日本", 1).is_empty());
        for w in 0..5 {
            let _ = wrap("a 日本語 mix of ünïcode", w);
        }
    }

    #[test]
    fn paragraphs_are_separated_by_one_empty_row() {
        let l = layout(&[p("aaa bbb"), p("ccc")], 20);
        assert_eq!(texts(&l), ["aaa bbb", "·", "ccc"]);
        assert!(layout(&[], 20).is_empty());
    }

    #[test]
    fn headings_are_set_apart_and_centered_rules_are_stars() {
        let l = layout(&[p("before"), Block::Heading { level: 1, text: "Chapter".into() }, p("after"), Block::Rule, p("end")], 20);
        assert_eq!(texts(&l), ["before", "·", "Chapter", "·", "after", "·", "* * *", "·", "end"]);
        assert!(matches!(&l.rows[2], Row::Text { style: Style::Heading, .. }));
        assert!(matches!(&l.rows[6], Row::Text { style: Style::Center, .. }));
        // a heading at the very start has no empty row above it
        let l = layout(&[Block::Heading { level: 1, text: "T".into() }, p("x")], 20);
        assert_eq!(texts(&l), ["T", "·", "x"]);
    }

    #[test]
    fn a_blank_block_makes_a_bigger_gap_and_quotes_are_indented() {
        let l = layout(&[p("a"), Block::Blank, p("b")], 20);
        assert_eq!(texts(&l), ["a", "·", "·", "b"]);
        // the quote is wrapped four columns narrower than the page
        let l = layout(&[p("a"), Block::Quote("quoted words here".into())], 12);
        assert_eq!(texts(&l), ["a", "·", "    quoted", "    words", "    here"]);
        // nothing at the start or end
        assert_eq!(texts(&layout(&[Block::Blank, p("a"), Block::Blank], 20)), ["a"]);
    }

    #[test]
    fn pictures_stand_alone_without_empty_rows_around_them() {
        let image = Block::Image { path: "a.png".into(), alt: "A".into() };
        let l = layout(&[p("before"), image.clone(), p("after"), image], 20);
        assert_eq!(texts(&l), ["before", "[image 0]", "after", "[image 1]"]);
        assert_eq!(l.images.len(), 2);
        assert_eq!(l.images[0], ImageRef { path: "a.png".into(), alt: "A".into() });
    }

    // rows: 10 lines of text
    fn ten() -> Layout {
        Layout { rows: (0..10).map(|i| Row::Text { text: i.to_string(), style: Style::Normal }).collect(), images: vec![] }
    }

    #[test]
    fn screens_follow_each_other_and_stop_at_the_end() {
        let l = ten();
        assert_eq!((l.page_end(0, 4), l.next_top(0, 4)), (4, 4));
        assert_eq!(l.next_top(4, 4), 8);
        assert!(!l.at_end(4, 4));
        assert!(l.at_end(8, 4), "rows 8 and 9 end the page");
        assert_eq!(l.next_top(8, 4), 8, "no screen after the last");
        assert!(l.at_end(0, 10) && l.at_end(0, 50));
    }

    #[test]
    fn going_back_by_a_screen() {
        let l = ten();
        assert_eq!(l.prev_top(8, 4), 4);
        assert_eq!(l.prev_top(4, 4), 0);
        assert_eq!(l.prev_top(2, 4), 0);
        assert_eq!(l.prev_top(0, 4), 0);
        assert_eq!(l.last_top(4), 6, "the last full screen ends at the last row");
        assert_eq!(Layout::default().last_top(4), 0);
    }

    #[test]
    fn a_picture_is_its_own_screen() {
        let l = Layout {
            rows: vec![
                Row::Text { text: "a".into(), style: Style::Normal },
                Row::Text { text: "b".into(), style: Style::Normal },
                Row::Image(0),
                Row::Text { text: "c".into(), style: Style::Normal },
            ],
            images: vec![ImageRef { path: "x".into(), alt: String::new() }],
        };
        assert_eq!(l.page_end(0, 10), 2, "text stops before the picture");
        assert_eq!(l.next_top(0, 10), 2);
        assert_eq!(l.page_end(2, 10), 3, "the picture alone");
        assert_eq!(l.next_top(2, 10), 3);
        assert_eq!(l.prev_top(3, 10), 2);
        assert_eq!(l.prev_top(2, 10), 0);
        assert_eq!(l.scroll_down(2, 10), 3);
        assert_eq!(l.scroll_down(3, 10), 3);
    }

    #[test]
    fn a_screen_never_starts_on_an_empty_row() {
        let l = layout(&[p("one two three four five six"), p("seven"), p("eight")], 6);
        // rows: one two / three / four / five / six / · / seven / · / eight
        let rows = texts(&l);
        let top = l.next_top(0, 5);
        assert!(!matches!(l.rows[top], Row::Blank), "{rows:?} starts at {top}");
        let back = l.prev_top(l.rows.len() - 1, 3);
        assert!(!matches!(l.rows[back], Row::Blank), "{rows:?} goes back to {back}");
    }

    #[test]
    fn scrolling_by_a_line_stops_when_the_end_is_in_view() {
        let l = ten();
        assert_eq!(l.scroll_down(0, 4), 1);
        assert_eq!(l.scroll_down(6, 4), 6, "rows 6-9 already show the end");
        assert_eq!(l.scroll_down(5, 4), 6);
        assert_eq!(l.scroll_up(3), 2);
        assert_eq!(l.scroll_up(0), 0);
    }

    #[test]
    fn a_position_survives_a_new_width_as_a_fraction() {
        let l = ten();
        assert_eq!(l.fraction(0), 0.0);
        assert_eq!(l.fraction(9), 1.0);
        assert_eq!(l.top_for_fraction(0.5), 5);
        assert_eq!(l.top_for_fraction(2.0), 9);
        assert_eq!(l.top_for_fraction(-1.0), 0);
        assert_eq!(Layout::default().top_for_fraction(0.5), 0);
        assert_eq!(Layout::default().fraction(0), 0.0);
    }
}
