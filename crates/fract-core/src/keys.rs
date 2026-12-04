//! Key bindings: names like `alt-shift-h` or `lalt-h`, the macOS key codes
//! they stand for, and matching them against keyboard events.
//!
//! Key codes are positions on the keyboard, named after the US (ANSI) layout.
//! With `key-mapping = "colemak"` letters are named after the Colemak layout
//! instead, the same as AeroSpace's `key-mapping.preset = 'colemak'`: `alt-n`
//! is the key that types n on Colemak.
//!
//! Modifiers: `alt` (or `option`), `ctrl`, `cmd`, `shift`. A leading `l` or
//! `r` (`lalt`, `rcmd`) requires that side's key, which AeroSpace cannot do.

use std::collections::HashMap;

use crate::command::Command;

/// Modifier bits of a keyboard event (`CGEventFlags`).
pub const FLAG_SHIFT: u64 = 0x0002_0000;
pub const FLAG_CONTROL: u64 = 0x0004_0000;
pub const FLAG_ALTERNATE: u64 = 0x0008_0000;
pub const FLAG_COMMAND: u64 = 0x0010_0000;
const GENERIC: u64 = FLAG_SHIFT | FLAG_CONTROL | FLAG_ALTERNATE | FLAG_COMMAND;

/// Device-dependent bits that tell the left key from the right one
/// (IOKit's `NX_DEVICE*KEYMASK`).
const LEFT_CONTROL: u64 = 0x0000_0001;
const LEFT_SHIFT: u64 = 0x0000_0002;
const RIGHT_SHIFT: u64 = 0x0000_0004;
const LEFT_COMMAND: u64 = 0x0000_0008;
const RIGHT_COMMAND: u64 = 0x0000_0010;
const LEFT_ALTERNATE: u64 = 0x0000_0020;
const RIGHT_ALTERNATE: u64 = 0x0000_0040;
const RIGHT_CONTROL: u64 = 0x0000_2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyMapping {
    #[default]
    Qwerty,
    Colemak,
}

impl KeyMapping {
    pub fn parse(s: &str) -> Option<KeyMapping> {
        match s {
            "qwerty" => Some(KeyMapping::Qwerty),
            "colemak" => Some(KeyMapping::Colemak),
            _ => None,
        }
    }
}

/// US (ANSI) key codes.
fn qwerty_code(key: &str) -> Option<u16> {
    Some(match key {
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "6" => 22,
        "5" => 23,
        "equal" => 24,
        "9" => 25,
        "7" => 26,
        "minus" => 27,
        "8" => 28,
        "0" => 29,
        "rightSquareBracket" => 30,
        "o" => 31,
        "u" => 32,
        "leftSquareBracket" => 33,
        "i" => 34,
        "p" => 35,
        "enter" => 36,
        "l" => 37,
        "j" => 38,
        "quote" => 39,
        "k" => 40,
        "semicolon" => 41,
        "backslash" => 42,
        "comma" => 43,
        "slash" => 44,
        "n" => 45,
        "m" => 46,
        "period" => 47,
        "tab" => 48,
        "space" => 49,
        "backtick" => 50,
        "backspace" => 51,
        "esc" => 53,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f3" => 99,
        "f8" => 100,
        "f9" => 101,
        "f11" => 103,
        "f10" => 109,
        "f12" => 111,
        "f4" => 118,
        "f2" => 120,
        "f1" => 122,
        "left" => 123,
        "right" => 124,
        "down" => 125,
        "up" => 126,
        _ => return None,
    })
}

/// On Colemak, the US key that sits where this Colemak key is.
fn colemak_to_qwerty(key: &str) -> &str {
    match key {
        "f" => "e",
        "p" => "r",
        "g" => "t",
        "j" => "y",
        "l" => "u",
        "u" => "i",
        "y" => "o",
        "semicolon" => "p",
        "r" => "s",
        "s" => "d",
        "t" => "f",
        "d" => "g",
        "n" => "j",
        "e" => "k",
        "i" => "l",
        "o" => "semicolon",
        "k" => "n",
        other => other,
    }
}

pub fn key_code(key: &str, mapping: KeyMapping) -> Option<u16> {
    match mapping {
        KeyMapping::Qwerty => qwerty_code(key),
        KeyMapping::Colemak => qwerty_code(colemak_to_qwerty(key)),
    }
}

/// A key with its modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Combo {
    pub key: u16,
    /// Which of shift, control, option and command must be down (and no others).
    pub generic: u64,
    /// Left or right keys that must be the ones held.
    pub sided: u64,
}

/// Parses `alt-shift-h`, `lalt-h`, `ctrl-enter`.
pub fn parse_combo(text: &str, mapping: KeyMapping) -> Result<Combo, String> {
    let parts: Vec<&str> = text.split('-').collect();
    let (key, modifiers) = match parts.as_slice() {
        // "alt-minus" is the minus key; a trailing empty part means "-" was the key.
        [.., "", ""] => ("minus", &parts[..parts.len() - 2]),
        [mods @ .., key] => (*key, mods),
        [] => unreachable!("split yields at least one part"),
    };
    let mut combo = Combo { key: 0, generic: 0, sided: 0 };
    for m in modifiers {
        let (generic, sided) = match *m {
            "alt" | "option" => (FLAG_ALTERNATE, 0),
            "lalt" | "loption" => (FLAG_ALTERNATE, LEFT_ALTERNATE),
            "ralt" | "roption" => (FLAG_ALTERNATE, RIGHT_ALTERNATE),
            "ctrl" => (FLAG_CONTROL, 0),
            "lctrl" => (FLAG_CONTROL, LEFT_CONTROL),
            "rctrl" => (FLAG_CONTROL, RIGHT_CONTROL),
            "cmd" => (FLAG_COMMAND, 0),
            "lcmd" => (FLAG_COMMAND, LEFT_COMMAND),
            "rcmd" => (FLAG_COMMAND, RIGHT_COMMAND),
            "shift" => (FLAG_SHIFT, 0),
            "lshift" => (FLAG_SHIFT, LEFT_SHIFT),
            "rshift" => (FLAG_SHIFT, RIGHT_SHIFT),
            other => return Err(format!("unknown modifier {other:?} in {text:?}")),
        };
        combo.generic |= generic;
        combo.sided |= sided;
    }
    combo.key = key_code(key, mapping).ok_or_else(|| format!("unknown key {key:?} in {text:?}"))?;
    Ok(combo)
}

impl Combo {
    /// Whether the combo leaves ordinary typing alone: it holds alt, ctrl or
    /// cmd, or it is a function key. Bindings of the main mode must, or the
    /// key could no longer be typed while Fract runs.
    pub fn safe_for_typing(&self) -> bool {
        const FUNCTION_KEYS: [u16; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
        self.generic & !FLAG_SHIFT != 0 || FUNCTION_KEYS.contains(&self.key)
    }
}

/// The binding table the event tap looks keys up in. Built once per config
/// load and never changed, so the tap can read it without waiting.
#[derive(Clone, Debug, Default)]
pub struct Bindings {
    by_key: HashMap<u16, Vec<(Combo, Vec<Command>)>>,
}

impl PartialEq for Bindings {
    /// The same keys bound to the same commands, in whatever order they
    /// were added.
    fn eq(&self, other: &Bindings) -> bool {
        self.len() == other.len() && self.iter().all(|(combo, commands)| other.get(combo) == Some(commands))
    }
}

impl Bindings {
    /// Binds a key to a sequence of commands, run in order.
    pub fn insert(&mut self, combo: Combo, commands: Vec<Command>) {
        let list = self.by_key.entry(combo.key).or_default();
        list.retain(|(c, _)| *c != combo);
        list.push((combo, commands));
        // Bindings that name a side are more specific: try them first.
        list.sort_by_key(|(c, _)| std::cmp::Reverse(c.sided.count_ones()));
    }

    /// Takes away the binding of exactly these keys, if there is one.
    pub fn remove(&mut self, combo: Combo) {
        if let Some(list) = self.by_key.get_mut(&combo.key) {
            list.retain(|(c, _)| *c != combo);
            if list.is_empty() {
                self.by_key.remove(&combo.key);
            }
        }
    }

    /// Whether the key with these modifiers is bound, on either side.
    pub fn has(&self, combo: Combo) -> bool {
        self.by_key.get(&combo.key).is_some_and(|list| list.iter().any(|(c, _)| c.generic == combo.generic))
    }

    /// The commands bound to exactly these keys.
    pub fn get(&self, combo: Combo) -> Option<&[Command]> {
        self.by_key.get(&combo.key)?.iter().find(|(c, _)| *c == combo).map(|(_, commands)| commands.as_slice())
    }

    /// Every binding.
    pub fn iter(&self) -> impl Iterator<Item = (Combo, &[Command])> {
        self.by_key.values().flatten().map(|(c, commands)| (*c, commands.as_slice()))
    }

    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    pub fn len(&self) -> usize {
        self.by_key.values().map(Vec::len).sum()
    }

    /// The commands for a key press with these event flags, if any.
    pub fn find(&self, key: u16, flags: u64) -> Option<&[Command]> {
        self.by_key
            .get(&key)?
            .iter()
            .find(|(c, _)| flags & GENERIC == c.generic && flags & c.sided == c.sided)
            .map(|(_, commands)| commands.as_slice())
    }

    /// Every command bound in this table.
    pub fn commands(&self) -> impl Iterator<Item = &Command> {
        self.by_key.values().flatten().flat_map(|(_, commands)| commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::parse;
    use crate::layout::Direction;

    #[test]
    fn combos_parse_with_either_layout() {
        let c = parse_combo("alt-shift-h", KeyMapping::Qwerty).unwrap();
        assert_eq!((c.key, c.generic, c.sided), (4, FLAG_ALTERNATE | FLAG_SHIFT, 0));
        // On Colemak, n sits where j is on a US keyboard.
        assert_eq!(parse_combo("alt-n", KeyMapping::Colemak).unwrap().key, 38);
        assert_eq!(parse_combo("alt-h", KeyMapping::Colemak).unwrap().key, 4);
        assert_eq!(parse_combo("alt-minus", KeyMapping::Qwerty).unwrap().key, 27);
        assert_eq!(parse_combo("alt--", KeyMapping::Qwerty).unwrap().key, 27);
        assert!(parse_combo("hyper-h", KeyMapping::Qwerty).unwrap_err().contains("modifier"));
        assert!(parse_combo("alt-enterr", KeyMapping::Qwerty).unwrap_err().contains("unknown key"));
        assert!(!parse_combo("h", KeyMapping::Qwerty).unwrap().safe_for_typing());
        assert!(!parse_combo("shift-h", KeyMapping::Qwerty).unwrap().safe_for_typing());
        assert!(parse_combo("f5", KeyMapping::Qwerty).unwrap().safe_for_typing());
        assert!(parse_combo("ctrl-h", KeyMapping::Qwerty).unwrap().safe_for_typing());
    }

    #[test]
    fn matching_requires_exact_modifiers_and_the_named_side() {
        let mut b = Bindings::default();
        b.insert(parse_combo("alt-h", KeyMapping::Qwerty).unwrap(), vec![parse("focus left").unwrap()]);
        b.insert(parse_combo("ralt-h", KeyMapping::Qwerty).unwrap(), vec![parse("move left").unwrap()]);
        let left_alt = FLAG_ALTERNATE | LEFT_ALTERNATE;
        let right_alt = FLAG_ALTERNATE | RIGHT_ALTERNATE;
        assert_eq!(b.find(4, left_alt), Some(&[Command::Focus(Direction::Left)][..]));
        assert_eq!(b.find(4, right_alt), Some(&[Command::Move(Direction::Left)][..]));
        assert_eq!(b.find(4, left_alt | FLAG_SHIFT), None, "an extra modifier is a different shortcut");
        assert_eq!(b.find(4, 0), None);
        // Caps lock and the function-key bit do not matter.
        assert_eq!(b.find(4, left_alt | 0x0001_0000 | 0x0080_0000), Some(&[Command::Focus(Direction::Left)][..]));
        assert_eq!(b.len(), 2);
    }
}
