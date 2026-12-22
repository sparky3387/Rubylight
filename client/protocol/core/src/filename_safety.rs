//! Shared Windows filename-safety rules for both the Rubylight host and Nightjar clients.
//!
//! Keeping the reserved Windows device names and invisible Unicode formatting characters
//! in `rubylight-protocol` ensures host validation and client upload sanitization never drift.

/// Windows reserved device names that cannot be used as a file stem (with or without
/// an extension or trailing spaces), compared ASCII case-insensitively.
pub const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3",
    "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Whether `name` has a reserved Windows device stem (such as `CON`, `CON.txt`,
/// `CON .txt`, or `LPT¹`), compared ASCII case-insensitively.
pub fn is_reserved_stem(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    RESERVED
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
}

/// Invisible formatting characters (Unicode category Cf) that can make a
/// name look like another: bidirectional marks, embeddings, overrides and
/// isolates, zero-width spaces and joiners of words, the byte order mark.
/// The zero-width joiner and non-joiner stay allowed: emoji sequences and
/// Persian and Indic words need them.
pub fn is_format_character(c: char) -> bool {
    matches!(
        c as u32,
        0xAD
            | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B
            | 0x200E..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_stems_match_windows_rules() {
        for name in [
            "CON",
            "con",
            "NUL.txt",
            "aux .log",
            "CONIN$",
            "com9.bin",
            "LPT1",
            "LPT¹.dat",
            "com²",
            "lpt³ ",
        ] {
            assert!(is_reserved_stem(name), "expected reserved: {name:?}");
        }
        for name in ["console.txt", "null.txt", "COM10", "LPT10.txt", "notes.md"] {
            assert!(!is_reserved_stem(name), "expected allowed: {name:?}");
        }
        assert!(RESERVED.contains(&"CON"));
        assert!(RESERVED.contains(&"LPT³"));
    }

    #[test]
    fn format_characters_block_bidi_and_zwsp_but_allow_zwj_zwnj() {
        for c in [
            '\u{ad}',
            '\u{600}',
            '\u{61c}',
            '\u{180e}',
            '\u{200b}',
            '\u{200e}',
            '\u{200f}',
            '\u{202a}',
            '\u{202e}',
            '\u{2060}',
            '\u{2064}',
            '\u{2066}',
            '\u{206f}',
            '\u{feff}',
            '\u{fff9}',
            '\u{fffb}',
            '\u{e0001}',
            '\u{e0020}',
            '\u{e007f}',
        ] {
            assert!(
                is_format_character(c),
                "expected format char: U+{:04X}",
                c as u32
            );
        }
        for c in ['a', ' ', '\u{200c}', '\u{200d}', 'é', '中'] {
            assert!(
                !is_format_character(c),
                "expected allowed char: U+{:04X}",
                c as u32
            );
        }
    }
}
