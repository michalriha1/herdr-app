//! Herdr's (GPUI's) key names to the key events CEF expects. On macOS CEF
//! rebuilds an NSEvent from `native_key_code` and `character`, so those must
//! match what AppKit would have sent.

use serde_json::Value;

pub const SHIFT: u32 = 1 << 1;
pub const CONTROL: u32 = 1 << 2;
pub const ALT: u32 = 1 << 3;
pub const LEFT_MOUSE: u32 = 1 << 4;
pub const MIDDLE_MOUSE: u32 = 1 << 5;
pub const RIGHT_MOUSE: u32 = 1 << 6;
pub const COMMAND: u32 = 1 << 7;
pub const IS_REPEAT: u32 = 1 << 13;

/// `{shift, control, alt, platform}` (and a held `button`) to CEF event flags.
pub fn modifiers(value: &Value) -> u32 {
    let m = &value["mods"];
    let on = |k: &str| m[k].as_bool().unwrap_or(false);
    let mut flags = 0;
    if on("shift") { flags |= SHIFT; }
    if on("control") { flags |= CONTROL; }
    if on("alt") { flags |= ALT; }
    if on("platform") { flags |= COMMAND; }
    match value["held"].as_str() {
        Some("left") => flags |= LEFT_MOUSE,
        Some("right") => flags |= RIGHT_MOUSE,
        Some("middle") => flags |= MIDDLE_MOUSE,
        _ => {}
    }
    flags
}

/// A key: (Windows virtual key, macOS key code, the character AppKit reports).
pub struct Key {
    pub windows: i32,
    pub mac: i32,
    pub character: u16,
    /// Whether it types (a CHAR event follows the key down).
    pub types: bool,
}

pub fn key(name: &str, key_char: Option<&str>) -> Option<Key> {
    let typed = key_char.and_then(|c| c.encode_utf16().next());
    let special = |windows: i32, mac: i32, character: u16, types: bool| Some(Key { windows, mac, character, types });
    match name {
        "enter" => special(0x0D, 0x24, 0x0D, true),
        "escape" => special(0x1B, 0x35, 0x1B, false),
        "backspace" => special(0x08, 0x33, 0x7F, false),
        "tab" => special(0x09, 0x30, 0x09, true),
        "space" => special(0x20, 0x31, 0x20, true),
        "left" => special(0x25, 0x7B, 0xF702, false),
        "right" => special(0x27, 0x7C, 0xF703, false),
        "up" => special(0x26, 0x7E, 0xF700, false),
        "down" => special(0x28, 0x7D, 0xF701, false),
        "home" => special(0x24, 0x73, 0xF729, false),
        "end" => special(0x23, 0x77, 0xF72B, false),
        "pageup" => special(0x21, 0x74, 0xF72C, false),
        "pagedown" => special(0x22, 0x79, 0xF72D, false),
        "delete" => special(0x2E, 0x75, 0xF728, false),
        _ => {
            if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<i32>().ok())
                && (1..=12).contains(&n)
            {
                const MAC: [i32; 12] = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F];
                return special(0x6F + n, MAC[(n - 1) as usize], 0xF703 + n as u16, false);
            }
            let mut chars = name.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                // Something we have no code for (an IME key, a media key): type its text.
                return typed.map(|character| Key { windows: 0, mac: 0, character, types: true });
            };
            let lower = c.to_ascii_lowercase();
            let (windows, mac) = match lower {
                'a'..='z' => (lower.to_ascii_uppercase() as i32, LETTERS[(lower as u8 - b'a') as usize]),
                '0'..='9' => (lower as i32, DIGITS[(lower as u8 - b'0') as usize]),
                '-' => (0xBD, 0x1B),
                '=' => (0xBB, 0x18),
                '[' => (0xDB, 0x21),
                ']' => (0xDD, 0x1E),
                ';' => (0xBA, 0x29),
                '\'' => (0xDE, 0x27),
                ',' => (0xBC, 0x2B),
                '.' => (0xBE, 0x2F),
                '/' => (0xBF, 0x2C),
                '\\' => (0xDC, 0x2A),
                '`' => (0xC0, 0x32),
                _ => (0, 0),
            };
            let character = typed.unwrap_or(c as u16);
            Some(Key { windows, mac, character, types: true })
        }
    }
}

const LETTERS: [i32; 26] = [
    0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F, 0x23, 0x0C, 0x0F,
    0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
];
const DIGITS: [i32; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
