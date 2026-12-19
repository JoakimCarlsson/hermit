//! Keyboard key descriptions for `Input.dispatchKeyEvent`.

use crate::error::{Error, Result};

/// Modifier bit for Alt.
pub const ALT: u32 = 1;
/// Modifier bit for Control.
pub const CONTROL: u32 = 2;
/// Modifier bit for Meta (Command).
pub const META: u32 = 4;
/// Modifier bit for Shift.
pub const SHIFT: u32 = 8;

/// A key as CDP wants it described.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyDef {
    /// DOM `key` value.
    pub key: String,
    /// DOM `code` value, possibly empty.
    pub code: String,
    /// Windows virtual key code, 0 when unknown.
    pub vk: i64,
    /// Text the key inserts, when it inserts any.
    pub text: Option<String>,
}

/// A parsed key chord: modifiers plus the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    /// Modifier bit mask.
    pub modifiers: u32,
    /// The main key.
    pub key: KeyDef,
}

/// Maps a modifier name (`Control`, `Ctrl`, `Alt`, `Shift`, `Meta`, `Cmd`) to its bit.
pub fn modifier_bit(name: &str) -> Option<u32> {
    match name.to_lowercase().as_str() {
        "alt" | "option" => Some(ALT),
        "control" | "ctrl" => Some(CONTROL),
        "meta" | "cmd" | "command" => Some(META),
        "shift" => Some(SHIFT),
        _ => None,
    }
}

/// Describes a named or single-character key.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] for an unknown key name.
pub fn key_def(name: &str) -> Result<KeyDef> {
    let named = |key: &str, code: &str, vk: i64, text: Option<&str>| KeyDef {
        key: key.into(),
        code: code.into(),
        vk,
        text: text.map(str::to_string),
    };
    let def = match name.to_lowercase().as_str() {
        "enter" | "return" => named("Enter", "Enter", 13, Some("\r")),
        "tab" => named("Tab", "Tab", 9, None),
        "escape" | "esc" => named("Escape", "Escape", 27, None),
        "backspace" => named("Backspace", "Backspace", 8, None),
        "delete" | "del" => named("Delete", "Delete", 46, None),
        "insert" => named("Insert", "Insert", 45, None),
        "arrowup" | "up" => named("ArrowUp", "ArrowUp", 38, None),
        "arrowdown" | "down" => named("ArrowDown", "ArrowDown", 40, None),
        "arrowleft" | "left" => named("ArrowLeft", "ArrowLeft", 37, None),
        "arrowright" | "right" => named("ArrowRight", "ArrowRight", 39, None),
        "home" => named("Home", "Home", 36, None),
        "end" => named("End", "End", 35, None),
        "pageup" => named("PageUp", "PageUp", 33, None),
        "pagedown" => named("PageDown", "PageDown", 34, None),
        "space" => named(" ", "Space", 32, Some(" ")),
        lower => {
            if let Some(n) = lower
                .strip_prefix('f')
                .and_then(|d| d.parse::<i64>().ok())
                .filter(|n| (1..=12).contains(n))
            {
                return Ok(named(&format!("F{n}"), &format!("F{n}"), 111 + n, None));
            }
            let mut chars = name.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return Err(Error::InvalidArgument(format!("unknown key {name:?}")));
            };
            let upper = c.to_ascii_uppercase();
            let (code, vk) = if c.is_ascii_alphabetic() {
                (format!("Key{upper}"), upper as i64)
            } else if c.is_ascii_digit() {
                (format!("Digit{c}"), c as i64)
            } else if c == ' ' {
                ("Space".to_string(), 32)
            } else {
                (String::new(), 0)
            };
            KeyDef {
                key: c.to_string(),
                code,
                vk,
                text: Some(c.to_string()),
            }
        }
    };
    Ok(def)
}

/// Parses a chord such as `Enter`, `a`, `Control+a` or `Ctrl+Shift+Tab`,
/// merging in extra `modifiers` given separately.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] for an unknown key or modifier.
pub fn parse_chord(spec: &str, extra_modifiers: &[String]) -> Result<Chord> {
    let mut modifiers = 0;
    for m in extra_modifiers {
        modifiers |= modifier_bit(m)
            .ok_or_else(|| Error::InvalidArgument(format!("unknown modifier {m:?}")))?;
    }
    let (mods_part, key_part) = match spec.rfind('+') {
        Some(i) if i + 1 < spec.len() => (&spec[..i], &spec[i + 1..]),
        _ => ("", spec),
    };
    for m in mods_part.split('+').filter(|m| !m.is_empty()) {
        modifiers |= modifier_bit(m)
            .ok_or_else(|| Error::InvalidArgument(format!("unknown modifier {m:?}")))?;
    }
    let mut key = key_def(key_part)?;
    if modifiers & SHIFT != 0 && key.key.chars().count() == 1 {
        key.key = key.key.to_uppercase();
        key.text = key.text.map(|t| t.to_uppercase());
    }
    Ok(Chord { modifiers, key })
}

/// Editing command Chrome should run for a Control/Meta chord, if any.
pub fn editing_command(chord: &Chord) -> Option<&'static str> {
    if chord.modifiers & (CONTROL | META) == 0 {
        return None;
    }
    match chord.key.key.to_lowercase().as_str() {
        "a" => Some("selectAll"),
        "c" => Some("copy"),
        "x" => Some("cut"),
        "v" => Some("paste"),
        "z" => Some("undo"),
        "y" => Some("redo"),
        _ => None,
    }
}

/// Decodes standard base64 (with or without padding), ignoring whitespace.
///
/// # Errors
/// Returns [`Error::Page`] on an invalid character.
pub fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in input.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Err(Error::Page("invalid base64".into())),
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain chord parses to a single key.
    #[test]
    fn parse_simple() {
        let c = parse_chord("Enter", &[]).unwrap();
        assert_eq!(c.modifiers, 0);
        assert_eq!(c.key.vk, 13);
    }

    /// Modifiers come from the spec and the extra list.
    #[test]
    fn parse_modifiers() {
        let c = parse_chord("Ctrl+a", &["Shift".to_string()]).unwrap();
        assert_eq!(c.modifiers, CONTROL | SHIFT);
        assert_eq!(editing_command(&c), Some("selectAll"));
    }

    /// Unknown keys are rejected.
    #[test]
    fn parse_unknown() {
        assert!(parse_chord("Bogus", &[]).is_err());
    }

    /// Base64 decoding round trips a known value.
    #[test]
    fn base64() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGk").unwrap(), b"hi");
    }
}
