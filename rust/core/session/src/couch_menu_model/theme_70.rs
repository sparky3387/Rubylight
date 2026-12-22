//! The couch menu's Rubylight 7.0 colours ("Studio Console Cards"): the
//! single home of every colour the panel draws. They mirror the dark tokens
//! of `rust/web/src/styles/tokens.css`, and a test keeps the two equal.

/// An opaque sRGB colour.
pub type Rgb = [u8; 3];

const fn hex(value: u32) -> Rgb {
    [(value >> 16) as u8, (value >> 8) as u8, value as u8]
}

/// The container behind everything.
pub const STAGE: Rgb = hex(0x0d0f14);
/// Subtle recessed surface for the telemetry bar, locked rows, and value pills.
pub const SURFACE_SUB: Rgb = hex(0x11141c);
/// A row card.
pub const CARD: Rgb = hex(0x161922);
/// Subtle 1-px card rim separating row cards from `STAGE`.
pub const CARD_RIM: Rgb = hex(0x222736);
/// The container border and the rule under the header (`--media-line`).
pub const HAIRLINE: Rgb = hex(0x2b3140);
/// Specular top rim along the outer studio shell (`--line-strong`).
pub const EDGE_TOP: Rgb = hex(0x363e52);
/// A slider's rail and an off switch's track.
pub const TRACK: Rgb = hex(0x2b3140);
/// Labels, the title and messages (`--ink`).
pub const INK: Rgb = hex(0xf5f7fa);
/// Values (`--ink-2`).
pub const INK_2: Rgb = hex(0xc8cedb);
/// Section labels, notes, the hint and locked rows (`--muted`).
pub const MUTED: Rgb = hex(0x9aa3b5);
/// The focused row's card (`--accent`).
pub const FOCUS: Rgb = hex(0xce1e49);
/// Controls on the focused card (`--accent-strong`).
pub const FOCUS_STRONG: Rgb = hex(0xab153b);
/// High-contrast recessed trough for off switches, unfilled slider rails, and choice pills on `FOCUS`.
pub const FOCUS_TROUGH: Rgb = hex(0x400615);
/// Crisp luminous rim on the focused card (`>= 3.0:1` vs `STAGE` and `CARD`).
pub const FOCUS_RIM: Rgb = hex(0xf46082);
/// Soft outer ruby halo painted into the gutter around the focused card.
pub const FOCUS_GLOW: Rgb = hex(0x521226);
/// Text on the focused card.
pub const FOCUS_INK: Rgb = hex(0xffffff);
/// The header badge (`--brand`).
pub const BRAND: Rgb = hex(0xc41242);
/// An on switch (`--ok`).
pub const OK: Rgb = hex(0x45e0a0);
/// `--warn`, used for confirmation banners and warning accents.
pub const WARN: Rgb = hex(0xf5b041);
/// A failure message (`--danger`).
pub const ERROR: Rgb = hex(0xff7070);
/// Warm amber-tinted banner surface for confirm prompts.
pub const BANNER_WARN_BG: Rgb = hex(0x241d12);
/// Crimson-tinted banner surface for error messages.
pub const BANNER_ERR_BG: Rgb = hex(0x261317);
/// Cool slate banner surface for lock reasons and command readouts.
pub const BANNER_INFO_BG: Rgb = hex(0x151924);

#[cfg(test)]
mod tests {
    use super::*;

    const TOKENS: &str = include_str!("../../../../web/src/styles/tokens.css");

    fn luminance(colour: Rgb) -> f64 {
        let [r, g, b] = colour.map(|c| {
            let c = f64::from(c) / 255.;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// The value of `--name` in the block that starts with `selector`.
    fn token(selector: &str, name: &str) -> Rgb {
        let start = TOKENS.find(selector).expect(selector);
        let block = &TOKENS[start..start + TOKENS[start..].find('}').unwrap()];
        let key = format!("--{name}:");
        let at = block.find(&key).unwrap_or_else(|| panic!("{name}")) + key.len();
        let value = block[at..].trim_start();
        let digits = value.strip_prefix('#').unwrap();
        hex(u32::from_str_radix(&digits[..6], 16).unwrap())
    }

    #[test]
    fn couch_menu_theme_70_matches_the_console_tokens() {
        let dark = ":root[data-theme='dark'] {";
        for (name, colour) in [
            ("accent", FOCUS),
            ("accent-strong", FOCUS_STRONG),
            ("ink", INK),
            ("ink-2", INK_2),
            ("muted", MUTED),
            ("ok", OK),
            ("warn", WARN),
            ("danger", ERROR),
            ("brand", BRAND),
            ("line-strong", EDGE_TOP),
        ] {
            assert_eq!(token(dark, name), colour, "--{name}");
        }
        assert_eq!(token(":root {", "media-line"), HAIRLINE);
    }

    #[test]
    fn couch_menu_theme_70_meets_wcag_contrast() {
        for ground in [STAGE, CARD] {
            for (name, ink) in [
                ("ink", INK),
                ("ink-2", INK_2),
                ("muted", MUTED),
                ("error", ERROR),
            ] {
                let ratio = contrast(ink, ground);
                assert!(ratio >= 4.5, "{name} on {ground:?}: {ratio:.2}");
            }
            for (name, graphic) in [
                ("ok", OK),
                ("warn", WARN),
                ("focus", FOCUS),
                ("muted", MUTED),
            ] {
                let ratio = contrast(graphic, ground);
                assert!(ratio >= 3.0, "{name} on {ground:?}: {ratio:.2}");
            }
        }
        let ratio = contrast(FOCUS_INK, FOCUS);
        assert!(ratio >= 4.5, "focus ink: {ratio:.2}");
        // The focused card's controls: recessed trough, bright focus rim, and white knob.
        assert!(contrast(FOCUS_INK, FOCUS_STRONG) >= 3.0);
        assert!(
            contrast(FOCUS_TROUGH, FOCUS) >= 3.0,
            "focus trough on focus: {:.2}",
            contrast(FOCUS_TROUGH, FOCUS)
        );
        assert!(contrast(FOCUS_INK, FOCUS_TROUGH) >= 4.5);
        assert!(contrast(FOCUS_RIM, STAGE) >= 3.0);
        assert!(contrast(FOCUS_RIM, CARD) >= 3.0);
        // Telemetry strip and status banners.
        assert!(contrast(INK_2, SURFACE_SUB) >= 4.5);
        assert!(contrast(INK, BANNER_WARN_BG) >= 4.5);
        assert!(contrast(WARN, BANNER_WARN_BG) >= 3.0);
        assert!(contrast(ERROR, BANNER_ERR_BG) >= 4.5);
        assert!(contrast(INK, BANNER_INFO_BG) >= 4.5);
    }
}
