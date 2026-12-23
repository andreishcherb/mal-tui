use serde::{Deserialize, Serialize};
use crossterm::event::KeyCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDirection {
    Up,
    Down,
    Left,
    Right,
    None,
}

fn def_up() -> Vec<KeyCode> {
    vec![KeyCode::Up, KeyCode::Char('k')]
}

fn def_down() -> Vec<KeyCode> {
    vec![KeyCode::Down, KeyCode::Char('j')]
}

fn def_left() -> Vec<KeyCode> {
    vec![KeyCode::Left, KeyCode::Char('h')]
}

fn def_right() -> Vec<KeyCode> {
    vec![KeyCode::Right, KeyCode::Char('l')]
}

fn def_tab_next() -> Vec<KeyCode> {
    vec![KeyCode::Tab]
}

fn def_tab_prev() -> Vec<KeyCode> {
    vec![KeyCode::BackTab]
}

fn def_select() -> Vec<KeyCode> {
    vec![KeyCode::Enter, KeyCode::Char(' ')]
}

fn def_close() -> Vec<KeyCode> {
    vec![KeyCode::Esc, KeyCode::Char('q')]
}

fn def_help() -> Vec<KeyCode> {
    vec![KeyCode::Char('?')]
}

fn def_mouse_capture() -> bool {
    true
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Navigation {

    // basic navigation in the application
    #[serde(default = "def_up")]
    pub nav_up: Vec<KeyCode>,

    #[serde(default = "def_down")]
    pub nav_down: Vec<KeyCode>,

    #[serde(default = "def_left")]
    pub nav_left: Vec<KeyCode>,

    #[serde(default = "def_right")]
    pub nav_right: Vec<KeyCode>,

    // cycle to the next/previous screen from anywhere (e.g. Tab / Shift+Tab)
    #[serde(default = "def_tab_next")]
    pub tab_next: Vec<KeyCode>,

    #[serde(default = "def_tab_prev")]
    pub tab_prev: Vec<KeyCode>,

    #[serde(default = "def_select")]
    pub select: Vec<KeyCode>,

    #[serde(default = "def_close")]
    pub close: Vec<KeyCode>,

    // open the help overlay listing the keybindings
    #[serde(default = "def_help")]
    pub help: Vec<KeyCode>,

    // enable mouse capture in the terimnal for mouse navigation 
    #[serde(default = "def_mouse_capture")]
    pub enable_mouse_capture: bool,
}

impl Default for Navigation {
    fn default() -> Self {
        Self {
            nav_up: def_up(),
            nav_down: def_down(),
            nav_left: def_left(),
            nav_right: def_right(),
            tab_next: def_tab_next(),
            tab_prev: def_tab_prev(),
            select: def_select(),
            close: def_close(),
            help: def_help(),
            enable_mouse_capture: def_mouse_capture(),
        }
    }
}
impl Navigation {
    // get the navigation direction based on the key pressed
    pub fn get_direction(&self, key: &KeyCode) -> NavDirection {
        if self.nav_up.contains(key) {
            NavDirection::Up
        } else if self.nav_down.contains(key) {
            NavDirection::Down
        } else if self.nav_left.contains(key) {
            NavDirection::Left
        } else if self.nav_right.contains(key) {
            NavDirection::Right
        } else {
            NavDirection::None 
        }
    }

    // if the key cycles to the next screen
    pub fn is_tab_next(&self, key: &KeyCode) -> bool {
        self.tab_next.contains(key)
    }

    // if the key cycles to the previous screen
    pub fn is_tab_prev(&self, key: &KeyCode) -> bool {
        self.tab_prev.contains(key)
    }

    // if the select key is pressed
    pub fn is_select(&self, key: &KeyCode) -> bool {
        self.select.contains(key)
    }

    // if the close key is pressed
    pub fn is_close(&self, key: &KeyCode) -> bool {
        self.close.contains(key)
    }

    // if the help key is pressed
    pub fn is_help(&self, key: &KeyCode) -> bool {
        self.help.contains(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_without_a_help_key_still_loads_with_the_default() {
        // what an existing user's config looks like: written before `help` existed
        let nav: Navigation = toml::from_str(
            r#"
            nav_up = ["Up"]
            close = ["Esc"]
            "#,
        )
        .unwrap();
        assert_eq!(nav.help, vec![KeyCode::Char('?')]);
        assert!(nav.is_help(&KeyCode::Char('?')));
        assert!(!nav.is_help(&KeyCode::Char('/')));
        assert_eq!(nav.nav_up, vec![KeyCode::Up]);
    }

    #[test]
    fn help_key_can_be_remapped_like_the_documented_example() {
        let nav: Navigation = toml::from_str(r#"help = [{ Char = "h" }, { F = 1 }]"#).unwrap();
        assert!(nav.is_help(&KeyCode::Char('h')));
        assert!(nav.is_help(&KeyCode::F(1)));
        assert!(!nav.is_help(&KeyCode::Char('?')));
    }

    #[test]
    fn the_readme_example_parses() {
        let nav: Navigation = toml::from_str(r#"help = [{ Char = "?" }]"#).unwrap();
        assert_eq!(nav.help, Navigation::default().help);
    }
}
