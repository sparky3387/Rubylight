//! Windows PS/2 Set 1 scancode and Virtual-Key (`VK_*`) to USB HID Keyboard
//! (Usage Page `0x07`, `0x04..=0xE7`) and Consumer Control (Usage Page `0x0C`)
//! mapping table for Rubylight's first-party VHF virtual keyboard.

/// A target USB HID usage on Rubylight's virtual keyboard device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HidKey {
    /// USB HID Keyboard/Keypad usage (`0x04..=0xE7`).
    Keyboard(u8),
    /// USB HID Consumer Control usage (`0x00E2`, `0x00E9`, `0x00EA`, `0x00CD`, `0x00B5`, `0x00B6`, `0x00B7`).
    Consumer(u16),
}

/// Maps a Consumer Control Windows virtual key to its USB HID Consumer usage.
pub const fn consumer_from_vk(vk: u16) -> Option<HidKey> {
    match vk {
        0xAD => Some(HidKey::Consumer(0x00E2)), // VK_VOLUME_MUTE
        0xAF => Some(HidKey::Consumer(0x00E9)), // VK_VOLUME_UP
        0xAE => Some(HidKey::Consumer(0x00EA)), // VK_VOLUME_DOWN
        0xB3 => Some(HidKey::Consumer(0x00CD)), // VK_MEDIA_PLAY_PAUSE
        0xB0 => Some(HidKey::Consumer(0x00B5)), // VK_MEDIA_NEXT_TRACK
        0xB1 => Some(HidKey::Consumer(0x00B6)), // VK_MEDIA_PREV_TRACK
        0xB2 => Some(HidKey::Consumer(0x00B7)), // VK_MEDIA_STOP
        _ => None,
    }
}

/// Maps a Windows PS/2 Set 1 make scancode (plus `extended` `E0` prefix flag)
/// to a USB HID Keyboard usage ID (`0x04..=0xE7`).
pub const fn from_scancode(scancode: u16, extended: bool) -> Option<HidKey> {
    if extended {
        // Extended Set 1 media / Consumer Control scancodes (`E0 20`, `E0 2E`, etc.).
        if let Some(consumer) = match scancode {
            0x20 => Some(0x00E2), // Volume Mute
            0x30 => Some(0x00E9), // Volume Up
            0x2E => Some(0x00EA), // Volume Down
            0x22 => Some(0x00CD), // Play/Pause
            0x19 => Some(0x00B5), // Next Track
            0x10 => Some(0x00B6), // Previous Track
            0x24 => Some(0x00B7), // Stop
            _ => None,
        } {
            return Some(HidKey::Consumer(consumer));
        }
        let usage = match scancode {
            0x1C => 0x58, // Numpad Enter
            0x1D => 0xE4, // Right Control
            0x35 => 0x54, // Numpad /
            0x37 => 0x46, // Print Screen
            0x38 => 0xE6, // Right Alt (AltGr)
            0x45 => 0x53, // Num Lock (sometimes reported extended)
            0x46 => 0x48, // Ctrl+Break / Pause
            0x47 => 0x4A, // Home
            0x48 => 0x52, // Up Arrow
            0x49 => 0x4B, // Page Up
            0x4B => 0x50, // Left Arrow
            0x4D => 0x4F, // Right Arrow
            0x4F => 0x4D, // End
            0x50 => 0x51, // Down Arrow
            0x51 => 0x4E, // Page Down
            0x52 => 0x49, // Insert
            0x53 => 0x4C, // Delete
            0x5B => 0xE3, // Left GUI (Win)
            0x5C => 0xE7, // Right GUI (Win)
            0x5D => 0x65, // Application / Menu
            _ => return None,
        };
        return Some(HidKey::Keyboard(usage));
    }

    let usage = match scancode {
        0x01 => 0x29, // Escape
        0x02 => 0x1E, // 1
        0x03 => 0x1F, // 2
        0x04 => 0x20, // 3
        0x05 => 0x21, // 4
        0x06 => 0x22, // 5
        0x07 => 0x23, // 6
        0x08 => 0x24, // 7
        0x09 => 0x25, // 8
        0x0A => 0x26, // 9
        0x0B => 0x27, // 0
        0x0C => 0x2D, // -
        0x0D => 0x2E, // =
        0x0E => 0x2A, // Backspace
        0x0F => 0x2B, // Tab
        0x10 => 0x14, // Q
        0x11 => 0x1A, // W
        0x12 => 0x08, // E
        0x13 => 0x15, // R
        0x14 => 0x17, // T
        0x15 => 0x1C, // Y
        0x16 => 0x18, // U
        0x17 => 0x0C, // I
        0x18 => 0x12, // O
        0x19 => 0x13, // P
        0x1A => 0x2F, // [
        0x1B => 0x30, // ]
        0x1C => 0x28, // Enter
        0x1D => 0xE0, // Left Control
        0x1E => 0x04, // A
        0x1F => 0x16, // S
        0x20 => 0x07, // D
        0x21 => 0x09, // F
        0x22 => 0x0A, // G
        0x23 => 0x0B, // H
        0x24 => 0x0D, // J
        0x25 => 0x0E, // K
        0x26 => 0x0F, // L
        0x27 => 0x33, // ;
        0x28 => 0x34, // '
        0x29 => 0x35, // `
        0x2A => 0xE1, // Left Shift
        0x2B => 0x31, // \
        0x2C => 0x1D, // Z
        0x2D => 0x1B, // X
        0x2E => 0x06, // C
        0x2F => 0x19, // V
        0x30 => 0x05, // B
        0x31 => 0x11, // N
        0x32 => 0x10, // M
        0x33 => 0x36, // ,
        0x34 => 0x37, // .
        0x35 => 0x38, // /
        0x36 => 0xE5, // Right Shift
        0x37 => 0x55, // Numpad *
        0x38 => 0xE2, // Left Alt
        0x39 => 0x2C, // Space
        0x3A => 0x39, // Caps Lock
        0x3B => 0x3A, // F1
        0x3C => 0x3B, // F2
        0x3D => 0x3C, // F3
        0x3E => 0x3D, // F4
        0x3F => 0x3E, // F5
        0x40 => 0x3F, // F6
        0x41 => 0x40, // F7
        0x42 => 0x41, // F8
        0x43 => 0x42, // F9
        0x44 => 0x43, // F10
        0x45 => 0x53, // Num Lock
        0x46 => 0x47, // Scroll Lock
        0x47 => 0x5F, // Numpad 7
        0x48 => 0x60, // Numpad 8
        0x49 => 0x61, // Numpad 9
        0x4A => 0x56, // Numpad -
        0x4B => 0x5C, // Numpad 4
        0x4C => 0x5D, // Numpad 5
        0x4D => 0x5E, // Numpad 6
        0x4E => 0x57, // Numpad +
        0x4F => 0x59, // Numpad 1
        0x50 => 0x5A, // Numpad 2
        0x51 => 0x5B, // Numpad 3
        0x52 => 0x62, // Numpad 0
        0x53 => 0x63, // Numpad .
        0x54 => 0x46, // Alt+SysRq / Print Screen
        0x56 => 0x64, // ISO Non-US \ and |
        0x57 => 0x44, // F11
        0x58 => 0x45, // F12
        0x59 => 0x67, // Numpad =
        0x64 => 0x68, // F13
        0x65 => 0x69, // F14
        0x66 => 0x6A, // F15
        0x67 => 0x6B, // F16
        0x68 => 0x6C, // F17
        0x69 => 0x6D, // F18
        0x6A => 0x6E, // F19
        0x6B => 0x6F, // F20
        0x6C => 0x70, // F21
        0x6D => 0x71, // F22
        0x6E => 0x72, // F23
        0x76 => 0x73, // F24
        0x70 => 0x88, // International2 (Katakana/Hiragana)
        0x73 => 0x87, // International1 (Ro)
        0x79 => 0x8A, // International4 (Henkan)
        0x7B => 0x8B, // International5 (Muhenkan)
        0x7D => 0x89, // International3 (Yen)
        _ => return None,
    };
    Some(HidKey::Keyboard(usage))
}

/// Maps only layout-independent Windows Virtual-Key codes (`VK_*`) — modifiers,
/// function keys, navigation, numpad, Win/Apps/Pause/Lock/Enter/Tab/Esc/Backspace/Space,
/// and media/Consumer Control keys — to USB HID usages. Layout-dependent alphanumeric and
/// OEM punctuation VKs (`A..Z`, `0..9`, `VK_OEM_*`) intentionally return `None` so non-US
/// host layouts (e.g. QWERTZ/AZERTY) stay on `SendInput` when `KEYEVENTF_SCANCODE` is unset.
pub const fn from_layout_independent_vk(vk: u16, extended: bool) -> Option<HidKey> {
    if let Some(consumer) = consumer_from_vk(vk) {
        return Some(consumer);
    }
    let usage = match vk {
        0x08 => 0x2A, // VK_BACK
        0x09 => 0x2B, // VK_TAB
        0x0D => {
            if extended {
                0x58
            } else {
                0x28
            }
        }
        0x10 | 0xA0 => 0xE1,
        0xA1 => 0xE5,
        0x11 | 0xA2 => 0xE0,
        0xA3 => 0xE4,
        0x12 | 0xA4 => 0xE2,
        0xA5 => 0xE6,
        0x13 => 0x48, // VK_PAUSE
        0x14 => 0x39, // VK_CAPITAL
        0x1B => 0x29, // VK_ESCAPE
        0x20 => 0x2C, // VK_SPACE
        0x21 => 0x4B,
        0x22 => 0x4E,
        0x23 => 0x4D,
        0x24 => 0x4A,
        0x25 => 0x50,
        0x26 => 0x52,
        0x27 => 0x4F,
        0x28 => 0x51,
        0x2C => 0x46, // VK_SNAPSHOT
        0x2D => 0x49,
        0x2E => 0x4C,
        0x5B => 0xE3, // VK_LWIN
        0x5C => 0xE7, // VK_RWIN
        0x5D => 0x65, // VK_APPS
        0x60 => 0x62, // VK_NUMPAD0
        0x61..=0x69 => 0x59 + (vk as u8 - 0x61),
        0x6A => 0x55,
        0x6B => 0x57,
        0x6D => 0x56,
        0x6E => 0x63,
        0x6F => 0x54,
        0x70..=0x7B => 0x3A + (vk as u8 - 0x70),
        0x7C..=0x87 => 0x68 + (vk as u8 - 0x7C),
        0x90 => 0x53, // VK_NUMLOCK
        0x91 => 0x47, // VK_SCROLL
        _ => return None,
    };
    Some(HidKey::Keyboard(usage))
}

/// Resolves a Windows keyboard event (`vk`, optional Set 1 `scancode`, and
/// `extended` flag) to a USB HID usage on Rubylight's virtual keyboard.
///
/// When `scancode == 0` (`KEYEVENTF_SCANCODE` unset), only layout-independent VKs map
/// onto VHF so non-US layouts (`always_send_scancodes = false`) never get mangled through
/// US QWERTY usages; layout-dependent keys fall back to `SendInput`.
pub const fn resolve(vk: u16, scancode: u16, extended: bool) -> Option<HidKey> {
    if let Some(consumer) = consumer_from_vk(vk) {
        return Some(consumer);
    }
    if scancode != 0
        && let Some(key) = from_scancode(scancode, extended)
    {
        return Some(key);
    }
    if vk != 0 {
        return from_layout_independent_vk(vk, extended);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_alphanumerics_modifiers_navigation_and_media_keys() {
        assert_eq!(from_scancode(0x1E, false), Some(HidKey::Keyboard(0x04))); // A
        assert_eq!(from_scancode(0x1D, false), Some(HidKey::Keyboard(0xE0))); // LCtrl
        assert_eq!(from_scancode(0x1D, true), Some(HidKey::Keyboard(0xE4))); // RCtrl
        assert_eq!(from_scancode(0x38, false), Some(HidKey::Keyboard(0xE2))); // LAlt
        assert_eq!(from_scancode(0x38, true), Some(HidKey::Keyboard(0xE6))); // RAlt
        assert_eq!(from_scancode(0x48, true), Some(HidKey::Keyboard(0x52))); // Up
        assert_eq!(from_scancode(0x48, false), Some(HidKey::Keyboard(0x60))); // Numpad 8
        assert_eq!(from_scancode(0x5B, true), Some(HidKey::Keyboard(0xE3))); // LWin
        assert_eq!(from_scancode(0x56, false), Some(HidKey::Keyboard(0x64))); // ISO \

        assert_eq!(resolve(0xAD, 0, false), Some(HidKey::Consumer(0x00E2))); // Mute
        assert_eq!(resolve(0xAF, 0, false), Some(HidKey::Consumer(0x00E9))); // Vol Up
        assert_eq!(resolve(0x5B, 0, true), Some(HidKey::Keyboard(0xE3))); // VK_LWIN
        assert_eq!(resolve(0x7B, 0, false), Some(HidKey::Keyboard(0x45))); // VK_F12
        assert_eq!(resolve(0x87, 0, false), Some(HidKey::Keyboard(0x73))); // VK_F24
        assert_eq!(resolve(0, 0, false), None);

        // Extended Set 1 media / Consumer Control scancodes (when normalized key zeroes wVk).
        assert_eq!(resolve(0, 0x20, true), Some(HidKey::Consumer(0x00E2))); // Mute
        assert_eq!(resolve(0, 0x30, true), Some(HidKey::Consumer(0x00E9))); // Vol Up
        assert_eq!(resolve(0, 0x2E, true), Some(HidKey::Consumer(0x00EA))); // Vol Down
        assert_eq!(resolve(0, 0x22, true), Some(HidKey::Consumer(0x00CD))); // Play/Pause
        assert_eq!(resolve(0, 0x19, true), Some(HidKey::Consumer(0x00B5))); // Next Track
        assert_eq!(resolve(0, 0x10, true), Some(HidKey::Consumer(0x00B6))); // Prev Track
        assert_eq!(resolve(0, 0x24, true), Some(HidKey::Consumer(0x00B7))); // Stop

        // Layout-dependent VKs without scancode (`KEYEVENTF_SCANCODE` unset) must stay on
        // SendInput so non-US host layouts (e.g. German QWERTZ Z/Y) are never mangled.
        assert_eq!(resolve(0x41, 0, false), None); // VK 'A'
        assert_eq!(resolve(0x5A, 0, false), None); // VK 'Z'
        assert_eq!(resolve(0x31, 0, false), None); // VK '1'
        assert_eq!(resolve(0xBA, 0, false), None); // VK_OEM_1
        // With a physical scancode, they route through VHF cleanly.
        assert_eq!(resolve(0x41, 0x1E, false), Some(HidKey::Keyboard(0x04)));
    }
}
