use crate::app::Action;
use crate::config::Config;
use crate::config::navigation::Navigation;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

// widest the popup gets; narrower terminals shrink it
const MAX_WIDTH: u16 = 60;
// width of the key column
const KEY_COLUMN: usize = 18;

/// One line of the help text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelpRow {
    Heading(String),
    Binding { keys: String, action: String },
    Blank,
}

/// How a key is shown to the user ("Enter", "↑", "Shift+Tab", "k", ...).
pub fn key_name(key: &KeyCode) -> String {
    match key {
        KeyCode::Char(' ') => "Space".to_string(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::Enter => "Enter".to_string(),
        KeyCode::Esc => "Esc".to_string(),
        KeyCode::Tab => "Tab".to_string(),
        KeyCode::BackTab => "Shift+Tab".to_string(),
        KeyCode::Up => "↑".to_string(),
        KeyCode::Down => "↓".to_string(),
        KeyCode::Left => "←".to_string(),
        KeyCode::Right => "→".to_string(),
        KeyCode::Backspace => "Backspace".to_string(),
        KeyCode::Delete => "Delete".to_string(),
        KeyCode::Home => "Home".to_string(),
        KeyCode::End => "End".to_string(),
        KeyCode::PageUp => "PageUp".to_string(),
        KeyCode::PageDown => "PageDown".to_string(),
        KeyCode::F(n) => format!("F{n}"),
        other => format!("{other:?}"),
    }
}

/// Several keys that do the same thing: "↑ / k".
fn keys(list: &[KeyCode]) -> String {
    if list.is_empty() {
        return "(not set)".to_string();
    }
    list.iter().map(key_name).collect::<Vec<_>>().join(" / ")
}

fn binding(keys: String, action: &str) -> HelpRow {
    HelpRow::Binding {
        keys,
        action: action.to_string(),
    }
}

/// The help text for the given keybindings, so remapped keys show up correctly.
pub fn help_rows(nav: &Navigation) -> Vec<HelpRow> {
    vec![
        HelpRow::Heading("Moving around".to_string()),
        binding(keys(&nav.nav_up), "Up"),
        binding(keys(&nav.nav_down), "Down"),
        binding(keys(&nav.nav_left), "Left"),
        binding(keys(&nav.nav_right), "Right"),
        binding(keys(&nav.select), "Select an anime or item"),
        binding(keys(&nav.close), "Close a popup"),
        HelpRow::Blank,
        HelpRow::Heading("Screens".to_string()),
        binding(keys(&nav.tab_next), "Next screen"),
        binding(keys(&nav.tab_prev), "Previous screen"),
        binding(
            "Ctrl + move key".to_string(),
            "Jump between parts of a screen",
        ),
        HelpRow::Blank,
        HelpRow::Heading("General".to_string()),
        binding(keys(&nav.help), "Show this help"),
        binding("Ctrl + c".to_string(), "Quit"),
        binding("mal-tui -e".to_string(), "Edit the config (in a shell)"),
    ]
}

#[derive(Clone)]
pub struct HelpPopup {
    toggled: bool,
}

impl HelpPopup {
    pub fn new() -> Self {
        Self { toggled: false }
    }

    pub fn is_open(&self) -> bool {
        self.toggled
    }

    pub fn open(&mut self) {
        self.toggled = true;
    }

    pub fn close(&mut self) {
        self.toggled = false;
    }

    /// Closes on the help key, the close keys (Esc / q) or Enter. Everything
    /// else is swallowed so keys don't leak through to the screen underneath.
    pub fn handle_keyboard(&mut self, key_event: KeyEvent) -> Option<Action> {
        self.handle_keyboard_with(&Config::global().navigation, key_event)
    }

    fn handle_keyboard_with(&mut self, nav: &Navigation, key_event: KeyEvent) -> Option<Action> {
        if !self.toggled {
            return None;
        }
        // a held help key repeats; that must not close what it just opened
        if key_event.kind == KeyEventKind::Repeat && nav.is_help(&key_event.code) {
            return None;
        }
        if nav.is_help(&key_event.code)
            || nav.is_close(&key_event.code)
            || key_event.code == KeyCode::Enter
        {
            self.close();
        }
        None
    }

    pub fn handle_mouse(&mut self, mouse_event: MouseEvent) -> Option<Action> {
        if self.toggled && let MouseEventKind::Down(_) = mouse_event.kind {
            self.close();
        }
        None
    }

    /// Where the popup goes: centered, and never bigger than the terminal.
    fn area(frame_area: Rect, rows: usize) -> Rect {
        // rows + footer line + borders
        let wanted_height = (rows as u16).saturating_add(4);
        let width = MAX_WIDTH.min(frame_area.width.saturating_sub(2));
        let height = wanted_height.min(frame_area.height.saturating_sub(2));
        Rect::new(
            frame_area.x + frame_area.width.saturating_sub(width) / 2,
            frame_area.y + frame_area.height.saturating_sub(height) / 2,
            width,
            height,
        )
    }

    pub fn render(&self, frame: &mut Frame) {
        if !self.toggled {
            return;
        }
        let theme = &Config::global().theme;
        let rows = help_rows(&Config::global().navigation);
        let area = Self::area(frame.area(), rows.len());
        if area.width < 6 || area.height < 4 {
            return; // nothing sensible fits
        }

        let mut lines: Vec<Line> = rows
            .into_iter()
            .map(|row| match row {
                HelpRow::Heading(text) => Line::from(Span::styled(
                    text,
                    Style::default()
                        .fg(theme.primary)
                        .add_modifier(Modifier::BOLD),
                )),
                HelpRow::Binding { keys, action } => Line::from(vec![
                    Span::styled(
                        format!("  {keys:<width$}", width = KEY_COLUMN),
                        Style::default().fg(theme.highlight),
                    ),
                    Span::styled(action, Style::default().fg(theme.text)),
                ]),
                HelpRow::Blank => Line::from(""),
            })
            .collect();
        lines.push(Line::from(""));
        lines.push(
            Line::from(Span::styled(
                "Press ? or Esc to close",
                Style::default().fg(theme.primary),
            ))
            .alignment(Alignment::Center),
        );

        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_set(border::ROUNDED)
                    .title("Help")
                    .border_style(Style::default().fg(theme.primary)),
            ),
            area,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn binding_for<'a>(rows: &'a [HelpRow], action: &str) -> &'a str {
        rows.iter()
            .find_map(|r| match r {
                HelpRow::Binding { keys, action: a } if a == action => Some(keys.as_str()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no row for {action:?}"))
    }

    #[test]
    fn key_names_are_readable() {
        assert_eq!(key_name(&KeyCode::Char('k')), "k");
        assert_eq!(key_name(&KeyCode::Char(' ')), "Space");
        assert_eq!(key_name(&KeyCode::BackTab), "Shift+Tab");
        assert_eq!(key_name(&KeyCode::Up), "↑");
        assert_eq!(key_name(&KeyCode::F(5)), "F5");
        assert_eq!(keys(&[KeyCode::Up, KeyCode::Char('k')]), "↑ / k");
        assert_eq!(keys(&[]), "(not set)");
    }

    #[test]
    fn default_bindings_are_listed() {
        let rows = help_rows(&Navigation::default());
        assert_eq!(binding_for(&rows, "Up"), "↑ / k");
        assert_eq!(binding_for(&rows, "Select an anime or item"), "Enter / Space");
        assert_eq!(binding_for(&rows, "Close a popup"), "Esc / q");
        assert_eq!(binding_for(&rows, "Next screen"), "Tab");
        assert_eq!(binding_for(&rows, "Previous screen"), "Shift+Tab");
        assert_eq!(binding_for(&rows, "Show this help"), "?");
    }

    #[test]
    fn remapped_keys_show_up() {
        let nav = Navigation {
            nav_up: vec![KeyCode::Char('w')],
            help: vec![KeyCode::F(1), KeyCode::Char('h')],
            ..Navigation::default()
        };
        let rows = help_rows(&nav);
        assert_eq!(binding_for(&rows, "Up"), "w");
        assert_eq!(binding_for(&rows, "Show this help"), "F1 / h");
    }

    #[test]
    fn closes_on_help_close_and_enter_but_swallows_other_keys() {
        let nav = Navigation::default();
        for code in [KeyCode::Char('?'), KeyCode::Esc, KeyCode::Char('q'), KeyCode::Enter] {
            let mut popup = HelpPopup::new();
            popup.open();
            assert!(popup.handle_keyboard_with(&nav, press(code)).is_none());
            assert!(!popup.is_open(), "{code:?} should close the help");
        }
        let mut popup = HelpPopup::new();
        popup.open();
        for code in [KeyCode::Char('j'), KeyCode::Tab, KeyCode::Down] {
            assert!(popup.handle_keyboard_with(&nav, press(code)).is_none());
            assert!(popup.is_open(), "{code:?} must not close the help");
        }
    }

    #[test]
    fn a_held_help_key_does_not_close_it() {
        let nav = Navigation::default();
        let mut popup = HelpPopup::new();
        popup.open();
        let mut repeat = press(KeyCode::Char('?'));
        repeat.kind = KeyEventKind::Repeat;
        popup.handle_keyboard_with(&nav, repeat);
        assert!(popup.is_open());
        popup.handle_keyboard_with(&nav, press(KeyCode::Char('?')));
        assert!(!popup.is_open());
    }

    #[test]
    fn closed_popup_ignores_input() {
        let mut popup = HelpPopup::new();
        assert!(popup.handle_keyboard_with(&Navigation::default(), press(KeyCode::Esc)).is_none());
        assert!(!popup.is_open());
    }

    #[test]
    fn popup_area_fits_small_and_large_terminals() {
        let rows = help_rows(&Navigation::default()).len();
        // the app's minimum terminal size is 70x30
        let a = HelpPopup::area(Rect::new(0, 0, 70, 30), rows);
        assert!(a.right() <= 70 && a.bottom() <= 30, "{a:?}");
        assert_eq!(a.width, MAX_WIDTH);
        // a tiny terminal must not produce an area outside the buffer
        let a = HelpPopup::area(Rect::new(0, 0, 20, 8), rows);
        assert!(a.right() <= 20 && a.bottom() <= 8, "{a:?}");
        // a huge one is centered
        let a = HelpPopup::area(Rect::new(0, 0, 200, 60), rows);
        assert_eq!(a.x, (200 - MAX_WIDTH) / 2);
    }
}
