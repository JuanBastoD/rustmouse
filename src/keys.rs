//! Virtual-key names, modifier sets and key combos.
//!
//! This module is pure Rust (no Win32 calls) so it can be unit-tested on any
//! host. Virtual-key codes follow the Win32 `VK_*` table.

use std::fmt;
use std::str::FromStr;

/// A Win32 virtual-key code (`VK_*`), 1..=254.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(pub u8);

/// Generic modifiers used in combos: Ctrl, Shift, Alt, Win.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods(pub u8);

impl Mods {
    pub const NONE: Mods = Mods(0);
    pub const CTRL: Mods = Mods(1);
    pub const SHIFT: Mods = Mods(2);
    pub const ALT: Mods = Mods(4);
    pub const WIN: Mods = Mods(8);

    pub fn contains(self, other: Mods) -> bool {
        self.0 & other.0 == other.0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn union(self, other: Mods) -> Mods {
        Mods(self.0 | other.0)
    }
}

/// The eight physical modifier keys, tracked individually so that the action
/// worker can release exactly the key the user is holding (left vs right).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModKeys(pub u8);

/// (virtual key, generic modifier) for each bit of [`ModKeys`].
pub const MOD_KEY_TABLE: [(u8, Mods); 8] = [
    (vk::LSHIFT, Mods::SHIFT),
    (vk::RSHIFT, Mods::SHIFT),
    (vk::LCONTROL, Mods::CTRL),
    (vk::RCONTROL, Mods::CTRL),
    (vk::LMENU, Mods::ALT),
    (vk::RMENU, Mods::ALT),
    (vk::LWIN, Mods::WIN),
    (vk::RWIN, Mods::WIN),
];

impl ModKeys {
    /// Bit index for a specific modifier virtual key, if it is one.
    pub fn bit_for(vk_code: u8) -> Option<u8> {
        MOD_KEY_TABLE
            .iter()
            .position(|(k, _)| *k == vk_code)
            .map(|i| i as u8)
            .or(match vk_code {
                // Generic codes are mapped to the left-hand key.
                vk::SHIFT => Some(0),
                vk::CONTROL => Some(2),
                vk::MENU => Some(4),
                _ => None,
            })
    }
    pub fn set(&mut self, vk_code: u8, down: bool) {
        if let Some(bit) = Self::bit_for(vk_code) {
            if down {
                self.0 |= 1 << bit;
            } else {
                self.0 &= !(1 << bit);
            }
        }
    }
    pub fn mods(self) -> Mods {
        let mut m = Mods::NONE;
        for (i, (_, g)) in MOD_KEY_TABLE.iter().enumerate() {
            if self.0 & (1 << i) != 0 {
                m = m.union(*g);
            }
        }
        m
    }
    /// The specific virtual keys currently held, in table order.
    pub fn keys(self) -> impl Iterator<Item = u8> {
        MOD_KEY_TABLE
            .iter()
            .enumerate()
            .filter(move |(i, _)| self.0 & (1 << i) != 0)
            .map(|(_, (k, _))| *k)
    }
    pub fn intersect(self, other: ModKeys) -> ModKeys {
        ModKeys(self.0 & other.0)
    }
}

/// True if this virtual key is any of the Shift/Ctrl/Alt/Win keys.
pub fn is_modifier_vk(vk_code: u8) -> bool {
    ModKeys::bit_for(vk_code).is_some() || vk_code == vk::LWIN || vk_code == vk::RWIN
}

/// Keys that need `KEYEVENTF_EXTENDEDKEY` when injected.
pub fn is_extended_vk(vk_code: u8) -> bool {
    matches!(
        vk_code,
        vk::RCONTROL
            | vk::RMENU
            | vk::LWIN
            | vk::RWIN
            | vk::APPS
            | 0x21..=0x28 // PageUp, PageDown, End, Home, arrows
            | 0x2C // PrintScreen
            | 0x2D // Insert
            | 0x2E // Delete
            | 0x6F // Numpad divide
            | 0x90 // NumLock
            | 0xA6..=0xB7 // browser + media + launch keys
    )
}

/// Win32 virtual-key constants used across the crate.
pub mod vk {
    pub const BACK: u8 = 0x08;
    pub const TAB: u8 = 0x09;
    pub const RETURN: u8 = 0x0D;
    pub const SHIFT: u8 = 0x10;
    pub const CONTROL: u8 = 0x11;
    pub const MENU: u8 = 0x12;
    pub const ESCAPE: u8 = 0x1B;
    pub const DELETE: u8 = 0x2E;
    pub const LWIN: u8 = 0x5B;
    pub const RWIN: u8 = 0x5C;
    pub const APPS: u8 = 0x5D;
    pub const F1: u8 = 0x70;
    pub const F13: u8 = 0x7C;
    pub const F24: u8 = 0x87;
    pub const LSHIFT: u8 = 0xA0;
    pub const RSHIFT: u8 = 0xA1;
    pub const LCONTROL: u8 = 0xA2;
    pub const RCONTROL: u8 = 0xA3;
    pub const LMENU: u8 = 0xA4;
    pub const RMENU: u8 = 0xA5;
    pub const VOLUME_MUTE: u8 = 0xAD;
    pub const VOLUME_DOWN: u8 = 0xAE;
    pub const VOLUME_UP: u8 = 0xAF;
    pub const MEDIA_NEXT_TRACK: u8 = 0xB0;
    pub const MEDIA_PREV_TRACK: u8 = 0xB1;
    pub const MEDIA_STOP: u8 = 0xB2;
    pub const MEDIA_PLAY_PAUSE: u8 = 0xB3;
    /// Unassigned key used (like AutoHotkey) to stop a released Alt/Win from
    /// opening the window menu or the Start menu.
    pub const MENU_MASK: u8 = 0xE8;
}

/// Named keys. Matching is case-insensitive; the first name is canonical.
const NAMED: &[(&[&str], u8)] = &[
    (&["Backspace", "Back"], vk::BACK),
    (&["Tab"], vk::TAB),
    (&["Enter", "Return"], vk::RETURN),
    (&["Shift"], vk::SHIFT),
    (&["Ctrl", "Control"], vk::CONTROL),
    (&["Alt", "Menu"], vk::MENU),
    (&["Pause", "Break"], 0x13),
    (&["CapsLock"], 0x14),
    (&["Esc", "Escape"], vk::ESCAPE),
    (&["Space"], 0x20),
    (&["PageUp", "PgUp"], 0x21),
    (&["PageDown", "PgDn"], 0x22),
    (&["End"], 0x23),
    (&["Home"], 0x24),
    (&["Left"], 0x25),
    (&["Up"], 0x26),
    (&["Right"], 0x27),
    (&["Down"], 0x28),
    (&["PrintScreen", "PrtSc"], 0x2C),
    (&["Insert", "Ins"], 0x2D),
    (&["Delete", "Del"], vk::DELETE),
    (&["Win", "LWin"], vk::LWIN),
    (&["RWin"], vk::RWIN),
    (&["Apps", "ContextMenu"], vk::APPS),
    (&["Num0"], 0x60),
    (&["Num1"], 0x61),
    (&["Num2"], 0x62),
    (&["Num3"], 0x63),
    (&["Num4"], 0x64),
    (&["Num5"], 0x65),
    (&["Num6"], 0x66),
    (&["Num7"], 0x67),
    (&["Num8"], 0x68),
    (&["Num9"], 0x69),
    (&["NumMultiply", "NumMul"], 0x6A),
    (&["NumAdd", "NumPlus"], 0x6B),
    (&["NumSubtract", "NumMinus"], 0x6D),
    (&["NumDecimal", "NumDot"], 0x6E),
    (&["NumDivide", "NumDiv"], 0x6F),
    (&["NumLock"], 0x90),
    (&["ScrollLock"], 0x91),
    (&["LShift"], vk::LSHIFT),
    (&["RShift"], vk::RSHIFT),
    (&["LCtrl", "LControl"], vk::LCONTROL),
    (&["RCtrl", "RControl"], vk::RCONTROL),
    (&["LAlt"], vk::LMENU),
    (&["RAlt", "AltGr"], vk::RMENU),
    (&["BrowserBack"], 0xA6),
    (&["BrowserForward"], 0xA7),
    (&["BrowserRefresh"], 0xA8),
    (&["BrowserStop"], 0xA9),
    (&["BrowserSearch"], 0xAA),
    (&["BrowserFavorites"], 0xAB),
    (&["BrowserHome"], 0xAC),
    (&["VolumeMute", "Mute"], vk::VOLUME_MUTE),
    (&["VolumeDown"], vk::VOLUME_DOWN),
    (&["VolumeUp"], vk::VOLUME_UP),
    (&["MediaNext", "NextTrack"], vk::MEDIA_NEXT_TRACK),
    (&["MediaPrev", "PrevTrack"], vk::MEDIA_PREV_TRACK),
    (&["MediaStop"], vk::MEDIA_STOP),
    (&["MediaPlayPause", "PlayPause"], vk::MEDIA_PLAY_PAUSE),
    (&["Semicolon"], 0xBA),
    (&["Equals", "Plus"], 0xBB),
    (&["Comma"], 0xBC),
    (&["Minus"], 0xBD),
    (&["Period", "Dot"], 0xBE),
    (&["Slash"], 0xBF),
    (&["Backtick", "Grave"], 0xC0),
    (&["LBracket"], 0xDB),
    (&["Backslash"], 0xDC),
    (&["RBracket"], 0xDD),
    (&["Quote", "Apostrophe"], 0xDE),
];

impl Key {
    pub fn name(self) -> String {
        let v = self.0;
        if v.is_ascii_uppercase() || v.is_ascii_digit() {
            return (v as char).to_string();
        }
        if (vk::F1..=vk::F24).contains(&v) {
            return format!("F{}", v - vk::F1 + 1);
        }
        if let Some((names, _)) = NAMED.iter().find(|(_, code)| *code == v) {
            return names[0].to_string();
        }
        format!("0x{v:02X}")
    }

    pub fn is_function_13_24(self) -> bool {
        (vk::F13..=vk::F24).contains(&self.0)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyParseError(pub String);

impl fmt::Display for KeyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for KeyParseError {}

impl FromStr for Key {
    type Err = KeyParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim();
        if t.is_empty() {
            return Err(KeyParseError("tecla vacía".into()));
        }
        if t.len() == 1 {
            let c = t.chars().next().unwrap().to_ascii_uppercase();
            if c.is_ascii_uppercase() || c.is_ascii_digit() {
                return Ok(Key(c as u8));
            }
        }
        if let Some(n) = t
            .strip_prefix('F')
            .or_else(|| t.strip_prefix('f'))
            .and_then(|n| n.parse::<u8>().ok())
        {
            if (1..=24).contains(&n) {
                return Ok(Key(vk::F1 + n - 1));
            }
        }
        if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            return match u8::from_str_radix(hex, 16) {
                Ok(v) if v != 0 && v != 0xFF => Ok(Key(v)),
                _ => Err(KeyParseError(format!("código de tecla inválido: {t}"))),
            };
        }
        NAMED
            .iter()
            .find(|(names, _)| names.iter().any(|n| n.eq_ignore_ascii_case(t)))
            .map(|(_, code)| Key(*code))
            .ok_or_else(|| KeyParseError(format!("tecla desconocida: {t}")))
    }
}

/// `Ctrl+Shift+T`, `F13`, `Alt` (modifiers only) …
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub mods: Mods,
    pub key: Option<Key>,
}

fn parse_generic_mod(tok: &str) -> Option<Mods> {
    match tok.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(Mods::CTRL),
        "shift" => Some(Mods::SHIFT),
        "alt" => Some(Mods::ALT),
        "win" => Some(Mods::WIN),
        _ => None,
    }
}

impl FromStr for KeyCombo {
    type Err = KeyParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut mods = Mods::NONE;
        let mut key = None;
        let tokens: Vec<&str> = s.split('+').map(str::trim).collect();
        if tokens.iter().any(|t| t.is_empty()) {
            return Err(KeyParseError(format!("combinación mal escrita: '{s}'")));
        }
        for tok in tokens {
            if key.is_none() {
                if let Some(m) = parse_generic_mod(tok) {
                    mods = mods.union(m);
                    continue;
                }
            }
            if key.is_some() {
                return Err(KeyParseError(format!(
                    "solo se permite una tecla principal en '{s}'"
                )));
            }
            key = Some(tok.parse::<Key>()?);
        }
        Ok(KeyCombo { mods, key })
    }
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::new();
        for (m, n) in [
            (Mods::CTRL, "Ctrl"),
            (Mods::SHIFT, "Shift"),
            (Mods::ALT, "Alt"),
            (Mods::WIN, "Win"),
        ] {
            if self.mods.contains(m) {
                parts.push(n.into());
            }
        }
        if let Some(k) = self.key {
            parts.push(k.name());
        }
        f.write_str(&parts.join("+"))
    }
}

impl KeyCombo {
    /// The virtual keys to press for the generic modifiers of this combo.
    pub fn modifier_vks(&self) -> impl Iterator<Item = u8> + '_ {
        [
            (Mods::CTRL, vk::LCONTROL),
            (Mods::SHIFT, vk::LSHIFT),
            (Mods::ALT, vk::LMENU),
            (Mods::WIN, vk::LWIN),
        ]
        .into_iter()
        .filter(|(m, _)| self.mods.contains(*m))
        .map(|(_, k)| k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keys() {
        assert_eq!("a".parse::<Key>().unwrap(), Key(b'A'));
        assert_eq!("F13".parse::<Key>().unwrap(), Key(vk::F13));
        assert_eq!("f24".parse::<Key>().unwrap(), Key(vk::F24));
        assert_eq!("esc".parse::<Key>().unwrap(), Key(vk::ESCAPE));
        assert_eq!("0x7C".parse::<Key>().unwrap(), Key(vk::F13));
        assert!("F25".parse::<Key>().is_err());
        assert!("nope".parse::<Key>().is_err());
        assert!("0xFF".parse::<Key>().is_err());
    }

    #[test]
    fn combo_roundtrip() {
        for s in [
            "Ctrl+Shift+T",
            "Alt+Left",
            "F13",
            "Ctrl+Alt",
            "Win+D",
            "Ctrl+0x7D",
        ] {
            let c: KeyCombo = s.parse().unwrap();
            let again: KeyCombo = c.to_string().parse().unwrap();
            assert_eq!(c, again, "{s}");
        }
        let c: KeyCombo = "shift+ctrl+t".parse().unwrap();
        assert_eq!(c.to_string(), "Ctrl+Shift+T");
        assert!("Ctrl++T".parse::<KeyCombo>().is_err());
        assert!("Ctrl+A+B".parse::<KeyCombo>().is_err());
    }

    #[test]
    fn mod_keys_tracking() {
        let mut m = ModKeys::default();
        m.set(vk::LCONTROL, true);
        m.set(vk::RMENU, true);
        assert_eq!(m.mods(), Mods::CTRL.union(Mods::ALT));
        assert_eq!(m.keys().collect::<Vec<_>>(), vec![vk::LCONTROL, vk::RMENU]);
        m.set(vk::LCONTROL, false);
        assert_eq!(m.mods(), Mods::ALT);
        assert!(is_modifier_vk(vk::LWIN));
        assert!(!is_modifier_vk(b'A'));
    }
}
