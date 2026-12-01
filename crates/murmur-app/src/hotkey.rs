//! Accelerators: the strings the settings store and the tray labels use, and how they read.
//!
//! A port of `src/lib/hotkey.ts`. An accelerator is the shape the backend registers,
//! `"Alt+Space"`, `"Cmd+Shift+D"`, `"F5"`; the backend writes letters and digits as key codes
//! (`"KeyS"`, `"Digit4"`), so both spellings parse. The UI shows HIG tokens in HIG order, with
//! the glyphs `⌃ ⌥ ⇧ ⌘`, which is what a KeyRecorder records into.

use rune::{Key, KeyEvent};

/// A key combination, as a recorder captures it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
    /// The accelerator's key name, for example "Space", "D", "F5". Empty while only modifiers are
    /// held.
    pub key: String,
}

impl Combo {
    /// Whether a modifier is held.
    pub fn has_modifier(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.cmd
    }

    /// Whether the hotkey adapter could register it: a key, and for a letter, a digit or a named
    /// key, at least one modifier.
    pub fn is_complete(&self) -> bool {
        if self.key.is_empty() {
            return false;
        }
        let needs_modifier = matches!(
            self.key.as_str(),
            "Space"
                | "Enter"
                | "Tab"
                | "Up"
                | "Down"
                | "Left"
                | "Right"
                | "Minus"
                | "Equal"
                | "Comma"
                | "Period"
                | "Slash"
                | "Semicolon"
                | "Quote"
                | "BracketLeft"
                | "BracketRight"
                | "Backslash"
                | "Backquote"
                | "Delete"
                | "Home"
                | "End"
                | "PageUp"
                | "PageDown"
                | "Insert"
        ) || is_single_letter_or_digit(&self.key);
        !needs_modifier || self.has_modifier()
    }

    /// The accelerator string, in the order the backend parses.
    pub fn to_accelerator(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.cmd {
            parts.push("Cmd");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(&self.key);
        parts.join("+")
    }

    /// The tokens to draw: `⌃ ⌥ ⇧ ⌘` in HIG order, then the key's glyph.
    pub fn tokens(&self) -> Vec<String> {
        let mut tokens: Vec<String> = Vec::new();
        if self.ctrl {
            tokens.push("⌃".to_owned());
        }
        if self.alt {
            tokens.push("⌥".to_owned());
        }
        if self.shift {
            tokens.push("⇧".to_owned());
        }
        if self.cmd {
            tokens.push("⌘".to_owned());
        }
        if !self.key.is_empty() {
            tokens.push(symbol(&self.key));
        }
        tokens
    }
}

/// A letter or a digit on its own needs a modifier: a bare "D" would swallow typing.
fn is_single_letter_or_digit(key: &str) -> bool {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => c.is_ascii_alphanumeric(),
        _ => false,
    }
}

/// The glyph a key draws as, or its name when it has none.
fn symbol(key: &str) -> String {
    match key {
        "Enter" => "↩",
        "Tab" => "⇥",
        "Up" => "↑",
        "Down" => "↓",
        "Left" => "←",
        "Right" => "→",
        "Minus" => "-",
        "Equal" => "=",
        "Comma" => ",",
        "Period" => ".",
        "Slash" => "/",
        "Semicolon" => ";",
        "Quote" => "'",
        "BracketLeft" => "[",
        "BracketRight" => "]",
        "Backslash" => "\\",
        "Backquote" => "`",
        "Delete" => "⌦",
        "Backspace" => "⌫",
        "Home" => "↖",
        "End" => "↘",
        "PageUp" => "⇞",
        "PageDown" => "⇟",
        "Escape" => "⎋",
        other => other,
    }
    .to_owned()
}

/// A key name, normalised: `"keys"`, `"KeyS"`, `"arrowup"` and `"S"` all become `"S"`.
fn normalize_key_name(part: &str) -> String {
    if let Some(rest) = part.strip_prefix("Key")
        && rest.len() == 1
    {
        return rest.to_ascii_uppercase();
    }
    if let Some(rest) = part.strip_prefix("Digit")
        && rest.len() == 1
    {
        return rest.to_owned();
    }
    let lower = part.to_ascii_lowercase();
    match lower.as_str() {
        "arrowup" => return "Up".to_owned(),
        "arrowdown" => return "Down".to_owned(),
        "arrowleft" => return "Left".to_owned(),
        "arrowright" => return "Right".to_owned(),
        "return" => return "Enter".to_owned(),
        "esc" => return "Escape".to_owned(),
        "plus" => return "Equal".to_owned(),
        "space" => return "Space".to_owned(),
        "tab" => return "Tab".to_owned(),
        "backspace" => return "Backspace".to_owned(),
        "delete" => return "Delete".to_owned(),
        "home" => return "Home".to_owned(),
        "end" => return "End".to_owned(),
        "pageup" => return "PageUp".to_owned(),
        "pagedown" => return "PageDown".to_owned(),
        "insert" => return "Insert".to_owned(),
        "minus" => return "Minus".to_owned(),
        "equal" => return "Equal".to_owned(),
        "comma" => return "Comma".to_owned(),
        "period" => return "Period".to_owned(),
        "slash" => return "Slash".to_owned(),
        "semicolon" => return "Semicolon".to_owned(),
        "quote" => return "Quote".to_owned(),
        "bracketleft" => return "BracketLeft".to_owned(),
        "bracketright" => return "BracketRight".to_owned(),
        "backslash" => return "Backslash".to_owned(),
        "backquote" => return "Backquote".to_owned(),
        _ => {}
    }
    if lower.len() == 1 && lower.chars().all(|c| c.is_ascii_alphanumeric()) {
        return lower.to_ascii_uppercase();
    }
    if let Some(digits) = lower.strip_prefix('f')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return format!("F{digits}");
    }
    part.to_owned()
}

/// Parses an accelerator. An empty string gives a combo with no key.
pub fn parse_accelerator(accelerator: &str) -> Combo {
    let mut combo = Combo::default();
    for raw in accelerator.split('+') {
        let part = raw.trim();
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => combo.ctrl = true,
            "alt" | "option" => combo.alt = true,
            "shift" => combo.shift = true,
            "cmd" | "command" | "super" | "meta" | "cmdorctrl" | "commandorcontrol" => {
                combo.cmd = true;
            }
            "" => {}
            _ => combo.key = normalize_key_name(part),
        }
    }
    combo
}

/// `"Alt+Space"` reads as `"⌥ Space"`.
pub fn display_accelerator(accelerator: &str) -> String {
    let tokens = parse_accelerator(accelerator).tokens();
    if tokens.is_empty() {
        return String::new();
    }
    tokens.join(" ")
}

/// The key name a `rune` key event stands for, or `None` when it is not a hotkey key.
///
/// Rune reports the character a key types (`Key::Text`) rather than a physical code, so a letter
/// arrives in the user's case and an Option chord arrives as its symbol; the recorder maps the
/// printable range and the named keys, which is what a hotkey needs.
pub fn key_from_event(event: &KeyEvent) -> Option<String> {
    match &event.key {
        Key::Text(text) => {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => {
                    Some(c.to_ascii_uppercase().to_string())
                }
                (Some(c), None) if c.is_ascii_digit() => Some(c.to_string()),
                (Some(' '), None) => Some("Space".to_owned()),
                (Some(c), None) => named_for_char(c),
                _ => None,
            }
        }
        Key::Enter => Some("Enter".to_owned()),
        Key::Tab => Some("Tab".to_owned()),
        Key::Backspace => Some("Backspace".to_owned()),
        Key::Delete => Some("Delete".to_owned()),
        Key::Left => Some("Left".to_owned()),
        Key::Right => Some("Right".to_owned()),
        Key::Up => Some("Up".to_owned()),
        Key::Down => Some("Down".to_owned()),
        Key::Home => Some("Home".to_owned()),
        Key::End => Some("End".to_owned()),
        Key::PageUp => Some("PageUp".to_owned()),
        Key::PageDown => Some("PageDown".to_owned()),
        Key::Insert => Some("Insert".to_owned()),
        Key::Escape => Some("Escape".to_owned()),
        Key::Function(n) => Some(format!("F{n}")),
        _ => None,
    }
}

/// The name of the key that types `c` on a US layout, when it has one.
fn named_for_char(c: char) -> Option<String> {
    let name = match c {
        '-' => "Minus",
        '=' => "Equal",
        ',' => "Comma",
        '.' => "Period",
        '/' => "Slash",
        ';' => "Semicolon",
        '\'' => "Quote",
        '[' => "BracketLeft",
        ']' => "BracketRight",
        '\\' => "Backslash",
        '`' => "Backquote",
        _ => return None,
    };
    Some(name.to_owned())
}

/// The combo a key event represents, with modifiers from the event.
pub fn combo_from_event(event: &KeyEvent) -> Combo {
    Combo {
        ctrl: event.mods.ctrl,
        alt: event.mods.alt,
        shift: event.mods.shift,
        cmd: event.mods.cmd || event.mods.logo,
        key: key_from_event(event).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Mods;

    fn press(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    fn with_mods(alt: bool, shift: bool, cmd: bool) -> Mods {
        Mods {
            alt,
            shift,
            cmd,
            ..Mods::default()
        }
    }

    #[test]
    fn an_accelerator_round_trips() {
        let combo = parse_accelerator("Alt+Space");
        assert!(combo.alt && !combo.cmd && combo.key == "Space");
        assert_eq!(combo.to_accelerator(), "Alt+Space");
        assert_eq!(combo.tokens(), vec!["⌥".to_owned(), "Space".to_owned()]);

        let combo = parse_accelerator("Cmd+Shift+KeyD");
        assert_eq!(combo.key, "D", "the backend writes letters as key codes");
        assert_eq!(combo.to_accelerator(), "Cmd+Shift+D");
        assert_eq!(display_accelerator("Cmd+Shift+KeyD"), "⇧ ⌘ D");
    }

    #[test]
    fn a_letter_alone_is_not_a_hotkey() {
        assert!(!parse_accelerator("D").is_complete());
        assert!(parse_accelerator("Alt+D").is_complete());
        assert!(
            parse_accelerator("F5").is_complete(),
            "a function key needs none"
        );
        assert!(!parse_accelerator("").is_complete());
    }

    #[test]
    fn a_key_event_becomes_a_combo() {
        let combo = combo_from_event(&press(
            Key::Text("d".to_owned()),
            with_mods(true, false, false),
        ));
        assert_eq!(combo.key, "D");
        assert!(combo.alt);
        assert_eq!(combo.to_accelerator(), "Alt+D");

        let combo = combo_from_event(&press(
            Key::Text(" ".to_owned()),
            with_mods(true, false, false),
        ));
        assert_eq!(combo.key, "Space", "a space arrives as text");
        assert_eq!(combo.to_accelerator(), "Alt+Space");

        let combo = combo_from_event(&press(
            Key::Text("4".to_owned()),
            with_mods(false, true, true),
        ));
        assert_eq!(combo.to_accelerator(), "Cmd+Shift+4");

        assert_eq!(
            key_from_event(&press(Key::Escape, Mods::default())).as_deref(),
            Some("Escape")
        );
        assert_eq!(
            key_from_event(&press(Key::Function(5), Mods::default())).as_deref(),
            Some("F5")
        );
        assert_eq!(
            key_from_event(&press(Key::Enter, Mods::default())).as_deref(),
            Some("Enter")
        );
    }

    #[test]
    fn an_empty_accelerator_has_no_tokens() {
        assert_eq!(display_accelerator(""), "");
        assert!(parse_accelerator("").tokens().is_empty());
    }
}
