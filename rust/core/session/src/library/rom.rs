//! Generic ROM-folder emulator profiles, safe `{rom}` command formatting, and ROM title cleanup.
use super::{Game, Launch, Source, file_name_of, folder_key, within};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The configuration key storing the JSON array of emulator ROM profiles.
pub const ROM_PROFILES_KEY: &str = "library_rom_profiles";

/// The maximum number of configured ROM profiles.
pub const MAX_ROM_PROFILES: usize = 64;

/// The maximum number of file extensions allowed on a single ROM profile.
pub const MAX_ROM_EXTENSIONS: usize = 64;

/// Placeholder replaced with the quoted ROM file path when building emulator arguments.
pub const ROM_PLACEHOLDER: &str = "{rom}";

/// One user-configured emulator ROM-folder profile.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RomProfile {
    /// Stable profile identifier (1..=64 ASCII letters, digits, `-`, or `_`).
    pub id: String,
    /// Human-readable profile name shown in the console (e.g. "Switch", "GameCube").
    pub name: String,
    /// Full path to the emulator `.exe` binary.
    pub emulator: PathBuf,
    /// CLI arguments template containing `{rom}` (e.g. `-f -g {rom}`).
    pub args: String,
    /// Full path to the directory containing ROM files.
    pub rom_dir: PathBuf,
    /// Normalized lowercase extensions including a leading dot (e.g. `[".nsp", ".xci"]`).
    pub extensions: Vec<String>,
    /// Whether to scan subdirectories below `rom_dir`.
    #[serde(default)]
    pub recursive: bool,
}

impl RomProfile {
    /// Whether `path` has an extension matching one of this profile's configured extensions.
    pub fn matches_extension(&self, path: &Path) -> bool {
        matches_extension(path, &self.extensions)
    }

    /// Whether a ROM game id (`<profile_id>:<rom_path_key>`) belongs to a file covered by this
    /// profile's directory, recursion mode, and extensions.
    pub fn covers_id(&self, id: &str) -> bool {
        let Some((profile_id, rom_key)) = id.split_once(':') else {
            return false;
        };
        if !profile_id.eq_ignore_ascii_case(&self.id) || rom_key.is_empty() {
            return false;
        }
        let root_key = folder_key(&self.rom_dir.to_string_lossy());
        if !within(rom_key, &root_key) || rom_key == root_key {
            return false;
        }
        let Some(relative) = rom_key
            .strip_prefix(&root_key)
            .and_then(|rest| rest.strip_prefix('\\'))
        else {
            return false;
        };
        if !self.recursive && relative.contains('\\') {
            return false;
        }
        matches_extension(Path::new(rom_key), &self.extensions)
    }
}

/// Stable `launcher-id` for a ROM discovered by `profile`.
pub fn rom_game_id(profile_id: &str, rom_path: &Path) -> String {
    format!("{profile_id}:{}", folder_key(&rom_path.to_string_lossy()))
}

/// Whether `path` is a safe absolute Windows drive path (`C:\...`) or UNC share (`\\server\share`)
/// without device prefixes (`\\.\`, `\\?\`), relative traversal (`.` / `..`), control characters,
/// or alternate data streams.
pub fn valid_profile_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains(['\0', '\r', '\n', '"']) {
        return false;
    }
    if trimmed.starts_with(r"\\.\")
        || trimmed.starts_with(r"\\?\")
        || trimmed.starts_with("//./")
        || trimmed.starts_with("//?/")
    {
        return false;
    }
    let bytes = trimmed.as_bytes();
    // Drive letter path: C:\... or C:/...
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return !trimmed[2..].contains(':')
            && !trimmed[3..]
                .split(['\\', '/'])
                .any(|part| part == "." || part == "..");
    }
    // UNC path: \\server\share... (not \\.\ or \\?\)
    if let Some(rest) = trimmed
        .strip_prefix(r"\\")
        .or_else(|| trimmed.strip_prefix("//"))
    {
        if rest.contains(':') {
            return false;
        }
        let parts: Vec<&str> = rest
            .split(['\\', '/'])
            .filter(|part| !part.is_empty())
            .collect();
        return parts.len() >= 2 && !parts.iter().any(|part| *part == "." || *part == "..");
    }
    false
}

/// Normalizes one ROM file extension (with or without leading `.`) to lowercase `.ext`.
/// Returns `Err` if empty, too long, or containing wildcards, spaces, or path separators.
pub fn normalize_extension(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let body = trimmed.strip_prefix('.').unwrap_or(&trimmed);
    if body.is_empty() || body.len() > 16 {
        return Err(format!(
            "ROM extension {raw:?} must be 1 to 16 characters long"
        ));
    }
    if body.starts_with('.')
        || body.ends_with('.')
        || body.contains("..")
        || !body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "ROM extension {raw:?} may contain only letters, digits, '-', '_' or '.'"
        ));
    }
    Ok(format!(".{body}"))
}

/// Whether `path`'s filename ends with any of `extensions` (case-insensitive, each starting with `.`).
pub fn matches_extension(path: &Path, extensions: &[String]) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = file_name_of(name).to_ascii_lowercase();
    extensions
        .iter()
        .any(|ext| lower.len() > ext.len() && lower.ends_with(ext.as_str()))
}

/// Parses and validates `library_rom_profiles` JSON text into normalized [`RomProfile`] values.
pub fn parse_rom_profiles(text: &str) -> Result<Vec<RomProfile>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(vec![]);
    }
    let raw: Vec<RomProfile> = serde_json::from_str(trimmed).map_err(|error| {
        format!("{ROM_PROFILES_KEY} is not a JSON list of ROM profiles: {error}")
    })?;
    if raw.len() > MAX_ROM_PROFILES {
        return Err(format!(
            "{ROM_PROFILES_KEY} supports at most {MAX_ROM_PROFILES} profiles"
        ));
    }
    let mut ids = BTreeSet::new();
    let mut normalized = Vec::with_capacity(raw.len());
    for profile in raw {
        if !butterpollo_config::config::valid_folder_id(&profile.id) {
            return Err(format!(
                "ROM profile id {:?} must be 1 to 64 ASCII letters, digits, '-' or '_'",
                profile.id
            ));
        }
        let id_key = profile.id.to_ascii_lowercase();
        if !ids.insert(id_key) {
            return Err(format!("ROM profile id {:?} is listed twice", profile.id));
        }
        let name = profile.name.trim().to_owned();
        if name.is_empty() || name.len() > 120 || name.chars().any(char::is_control) {
            return Err(format!(
                "ROM profile {} must have a name (1 to 120 characters)",
                profile.id
            ));
        }
        let emulator_str = profile.emulator.to_string_lossy().trim().to_owned();
        if !valid_profile_path(&emulator_str) {
            return Err(format!(
                "ROM profile {} emulator path must be an absolute path: {}",
                profile.id, emulator_str
            ));
        }
        if !emulator_str.to_ascii_lowercase().ends_with(".exe") {
            return Err(format!(
                "ROM profile {} emulator must be an .exe executable: {}",
                profile.id, emulator_str
            ));
        }
        let args = profile.args.trim().to_owned();
        if args.contains(['\0', '\r', '\n']) {
            return Err(format!(
                "ROM profile {} arguments cannot contain control characters",
                profile.id
            ));
        }
        if !args.contains(ROM_PLACEHOLDER) {
            return Err(format!(
                "ROM profile {} arguments template must contain {ROM_PLACEHOLDER}",
                profile.id
            ));
        }
        tokenize_args(&args).map_err(|error| {
            format!("ROM profile {} arguments are invalid: {error}", profile.id)
        })?;
        let rom_dir_str = profile.rom_dir.to_string_lossy().trim().to_owned();
        if !valid_profile_path(&rom_dir_str) {
            return Err(format!(
                "ROM profile {} ROM folder must be an absolute path: {}",
                profile.id, rom_dir_str
            ));
        }
        if profile.extensions.is_empty() {
            return Err(format!(
                "ROM profile {} must list at least one file extension",
                profile.id
            ));
        }
        if profile.extensions.len() > MAX_ROM_EXTENSIONS {
            return Err(format!(
                "ROM profile {} supports at most {MAX_ROM_EXTENSIONS} extensions",
                profile.id
            ));
        }
        let mut extensions = Vec::with_capacity(profile.extensions.len());
        let mut seen_exts = BTreeSet::new();
        for ext in &profile.extensions {
            let ext = normalize_extension(ext)
                .map_err(|error| format!("ROM profile {}: {error}", profile.id))?;
            if seen_exts.insert(ext.clone()) {
                extensions.push(ext);
            }
        }
        normalized.push(RomProfile {
            id: profile.id,
            name,
            emulator: PathBuf::from(emulator_str),
            args,
            rom_dir: PathBuf::from(rom_dir_str),
            extensions,
            recursive: profile.recursive,
        });
    }
    Ok(normalized)
}

/// Tokenizes a CLI argument template into individual arguments, supporting double-quoted segments
/// with Windows `CommandLineToArgvW` backslash-quote escaping.
fn tokenize_args(template: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_quotes = false;
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let mut slashes = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    slashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.extend(std::iter::repeat_n('\\', slashes / 2));
                    if slashes % 2 == 1 {
                        current.push('"');
                        in_token = true;
                    } else {
                        in_quotes = !in_quotes;
                        in_token = true;
                    }
                } else {
                    current.extend(std::iter::repeat_n('\\', slashes));
                    in_token = true;
                }
            }
            '"' => {
                in_quotes = !in_quotes;
                in_token = true;
            }
            c if c.is_ascii_whitespace() && !in_quotes => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            c => {
                current.push(c);
                in_token = true;
            }
        }
    }
    if in_quotes {
        return Err("unclosed double quote in arguments template".into());
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Quotes one argument for Windows `CommandLineToArgvW` / `CreateProcessW`.
pub fn quote_win_arg(arg: &str) -> String {
    let mut result = String::with_capacity(arg.len() + 2);
    result.push('"');
    let mut slashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        if ch == '"' {
            result.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
        } else {
            result.extend(std::iter::repeat_n('\\', slashes));
        }
        slashes = 0;
        result.push(ch);
    }
    result.extend(std::iter::repeat_n('\\', slashes * 2));
    result.push('"');
    result
}

/// Formats `template` by replacing `{rom}` with `rom_path` safely for `CreateProcessW`
/// (no shell execution; every substituted or whitespace/quote-containing argument is properly
/// quoted so filenames with spaces, quotes, `&`, `|`, `%`, `!`, `^`, etc. remain a single literal
/// argument).
pub fn format_args(template: &str, rom_path: &Path) -> Result<String, String> {
    let rom = rom_path.to_string_lossy();
    if rom.contains(['\0', '\r', '\n']) {
        return Err("ROM path contains control characters".into());
    }
    if template.contains(['\0', '\r', '\n']) {
        return Err("arguments template contains control characters".into());
    }
    let tokens = tokenize_args(template)?;
    let mut formatted = Vec::with_capacity(tokens.len());
    for token in tokens {
        let had_rom = token.contains(ROM_PLACEHOLDER);
        let expanded = if had_rom {
            token.replace(ROM_PLACEHOLDER, &rom)
        } else {
            token
        };
        let needs_quoting = had_rom
            || expanded.is_empty()
            || expanded
                .chars()
                .any(|c| c.is_ascii_whitespace() || c == '"');
        if needs_quoting {
            formatted.push(quote_win_arg(&expanded));
        } else {
            formatted.push(expanded);
        }
    }
    Ok(formatted.join(" "))
}

/// Strips common ROM metadata tags from a filename stem to produce a clean display title.
///
/// Strips `[...]` and `{...}` groups and common metadata parentheticals such as `(USA)`,
/// `(Europe)`, `(En,Fr,De)`, `(Rev 1)`, `(v1.0)`, `(Beta)`, `(Unl)`, while keeping disc numbers
/// like `(Disc 1)` and release years like `(2016)`.
pub fn clean_rom_title(stem: &str) -> String {
    clean_rom_title_impl(stem, false)
}

/// Like [`clean_rom_title`], and also strips multi-disc indicators such as `(Disc 1)`,
/// `(Disc 1 of 2)`, or `(Side A)` and 4-digit release years such as `(1998)` / `(2016)` for
/// cover-art search queries (e.g. SteamGridDB).
pub fn clean_rom_artwork_query(title: &str) -> String {
    clean_rom_title_impl(title, true)
}

fn clean_rom_title_impl(raw: &str, for_artwork: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = strip_bracket_groups(trimmed, '[', ']');
    let stripped = strip_bracket_groups(&stripped, '{', '}');
    let stripped = strip_metadata_parens(&stripped, for_artwork);
    let spaced = stripped.replace('_', " ");
    let spaced = replace_dot_separators(&spaced);
    let collapsed: String = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = collapsed
        .trim_matches(|c: char| matches!(c, ' ' | '-' | '–' | '—' | ','))
        .trim();
    let cleaned = restore_trailing_article(cleaned);
    if cleaned.is_empty() {
        trimmed.to_owned()
    } else {
        cleaned
    }
}

/// Replaces `.` with spaces in dot-separated stems like `Super.Mario.Odyssey` while leaving
/// normal titles with spaces (`Dr. Mario`), leading-dot names (`.hack`), and single-letter
/// acronyms (`S.T.A.L.K.E.R.`) intact.
fn replace_dot_separators(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.contains(' ')
        || trimmed.starts_with('.')
        || !trimmed.contains('.')
    {
        return input.to_owned();
    }
    let parts: Vec<&str> = trimmed
        .trim_end_matches('.')
        .split('.')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() >= 2 && parts.iter().filter(|part| part.len() >= 2).count() >= 2 {
        parts.join(" ")
    } else {
        input.to_owned()
    }
}

/// Moves a No-Intro/Redump trailing article (`, The`, `, A`, `, An`) to the front, handling both
/// plain titles (`Witcher, The` -> `The Witcher`) and titles with a subtitle separator
/// (`Legend of Zelda, The - Ocarina of Time` -> `The Legend of Zelda - Ocarina of Time`).
fn restore_trailing_article(title: &str) -> String {
    let lower = title.to_ascii_lowercase();
    for (suffix, article) in [(", the", "The"), (", an", "An"), (", a", "A")] {
        if lower.ends_with(suffix) {
            let base = title[..title.len() - suffix.len()].trim();
            if !base.is_empty() {
                return format!("{article} {base}");
            }
        }
        for sep in [" - ", ": ", " – ", " — "] {
            let needle = format!("{suffix}{sep}");
            if let Some(pos) = lower.find(&needle) {
                let main = title[..pos].trim();
                let rest = &title[pos + suffix.len()..];
                if !main.is_empty() {
                    return format!("{article} {main}{rest}");
                }
            }
        }
    }
    title.to_owned()
}

/// Removes balanced `open..close` groups from `input`. Unmatched delimiters stay intact.
fn strip_bracket_groups(input: &str, open: char, close: char) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(open) {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + open.len_utf8()..];
        let mut depth = 1usize;
        let mut end = None;
        for (idx, ch) in after_open.char_indices() {
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    end = Some(idx);
                    break;
                }
            }
        }
        if let Some(close_idx) = end {
            rest = &after_open[close_idx + close.len_utf8()..];
            out.push(' ');
        } else {
            out.push(open);
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

/// Removes `(...)` groups whose content is recognized ROM metadata.
fn strip_metadata_parens(input: &str, strip_disc: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('(') {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 1..];
        if let Some(close_idx) = after_open.find(')') {
            let inner = &after_open[..close_idx];
            if is_rom_metadata_tag(inner, strip_disc) {
                out.push(' ');
            } else {
                out.push('(');
                out.push_str(inner);
                out.push(')');
            }
            rest = &after_open[close_idx + 1..];
        } else {
            out.push('(');
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

fn is_rom_metadata_tag(inner: &str, for_artwork: bool) -> bool {
    let normalized = inner.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    // Keep standalone 4-digit release years like (2016) or (1998) in display titles,
    // but strip them from SteamGridDB cover-art search queries.
    if normalized.len() == 4 && normalized.bytes().all(|b| b.is_ascii_digit()) {
        if for_artwork
            && normalized
                .parse::<u16>()
                .is_ok_and(|year| (1970..=2099).contains(&year))
        {
            return true;
        }
        return false;
    }
    if for_artwork && is_disc_tag(&normalized) {
        return true;
    }
    if is_single_metadata_tag(&normalized) {
        return true;
    }
    // Comma, plus, or slash separated lists of regions / languages (e.g. "USA, Europe", "En,Fr,De").
    let parts: Vec<&str> = normalized
        .split([',', '+', '/'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    parts.len() > 1
        && parts
            .iter()
            .all(|part| is_region_or_language_token(part) || is_single_metadata_tag(part))
}

fn is_disc_tag(tag: &str) -> bool {
    for prefix in ["disc ", "disk ", "cd ", "side ", "track "] {
        if let Some(rest) = tag.strip_prefix(prefix) {
            let rest = rest.trim();
            if !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b' ' | b'/'))
            {
                let words: Vec<&str> = rest.split_whitespace().collect();
                let valid_count = match words.as_slice() {
                    [only] => !only.is_empty(),
                    [num, "of", total] => {
                        num.bytes().all(|b| b.is_ascii_alphanumeric())
                            && total.bytes().all(|b| b.is_ascii_alphanumeric())
                    }
                    _ => false,
                };
                if valid_count {
                    return true;
                }
            }
        }
    }
    if let Some(rest) = tag.strip_prefix("cd").or_else(|| tag.strip_prefix("disc")) {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn is_region_or_language_token(token: &str) -> bool {
    const REGIONS_AND_LANGS: &[&str] = &[
        // Regions
        "usa",
        "us",
        "u",
        "europe",
        "eur",
        "eu",
        "e",
        "japan",
        "jpn",
        "jp",
        "j",
        "world",
        "w",
        "asia",
        "korea",
        "kor",
        "kr",
        "australia",
        "aus",
        "au",
        "france",
        "fra",
        "germany",
        "ger",
        "spain",
        "spa",
        "italy",
        "ita",
        "uk",
        "gb",
        "china",
        "chn",
        "cn",
        "taiwan",
        "twn",
        "tw",
        "brazil",
        "bra",
        "br",
        "canada",
        "can",
        "netherlands",
        "ned",
        "sweden",
        "swe",
        "russia",
        "rus",
        "scandinavia",
        "unknown",
        "unk",
        "ntsc",
        "ntsc-u",
        "ntsc-j",
        "pal",
        "pal-e",
        // Languages
        "en",
        "en-us",
        "en-gb",
        "ja",
        "fr",
        "fr-ca",
        "de",
        "es",
        "es-mx",
        "it",
        "nl",
        "pt",
        "pt-br",
        "sv",
        "no",
        "da",
        "fi",
        "zh",
        "zh-cn",
        "zh-tw",
        "ko",
        "pl",
        "ru",
        "cs",
        "hu",
        "tr",
        "el",
        "he",
        "ar",
        "ca",
        "ro",
        "sk",
        "sl",
        "hr",
        "bg",
        "multi",
    ];
    if REGIONS_AND_LANGS.contains(&token) {
        return true;
    }
    if let Some(rest) = token
        .strip_prefix("multi-")
        .or_else(|| token.strip_prefix("multi"))
    {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn is_single_metadata_tag(tag: &str) -> bool {
    if is_region_or_language_token(tag) {
        return true;
    }
    // Version tags: v1.0, v1.02, v0, v65536, ver 1.1, version 2
    if let Some(rest) = tag.strip_prefix('v')
        && rest.starts_with(|c: char| c.is_ascii_digit())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return true;
    }
    // Bare dotted version tags: (1.0), (1.0.1), (2.14)
    if tag.contains('.')
        && !tag.contains("..")
        && tag.starts_with(|c: char| c.is_ascii_digit())
        && tag.ends_with(|c: char| c.is_ascii_digit())
        && tag.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return true;
    }
    // Console serial IDs such as (SLUS-00594), (BLUS30443), (CUSA00419), or 16-hex Switch title IDs.
    if is_console_serial_tag(tag) {
        return true;
    }
    for prefix in [
        "ver ", "ver.", "version ", "rev ", "rev.", "build ", "beta ", "proto ", "alt ",
    ] {
        if let Some(rest) = tag.strip_prefix(prefix) {
            let rest = rest.trim();
            if !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b' '))
            {
                return true;
            }
        }
    }
    const EXACT_TAGS: &[&str] = &[
        "beta",
        "proto",
        "prototype",
        "demo",
        "sample",
        "promo",
        "kiosk",
        "unl",
        "unlicensed",
        "pirate",
        "hack",
        "alt",
        "update",
        "dlc",
        "patch",
        "virtual console",
        "switch online",
        "eshop",
        "arcade",
        "homebrew",
        "aftermarket",
        "debug",
        "test",
        "sgb enhanced",
        "gb compatible",
        "rumble version",
        "competition cart",
        "lodgenet",
        "np",
        "aga",
        "ecs",
        "cd32",
        "nsp",
        "xci",
        "chd",
        "iso",
        "rvz",
        "cso",
        "gba",
        "gbc",
        "nes",
        "snes",
        "n64",
        "nds",
        "3ds",
        "gc",
        "wii",
        "psx",
        "ps1",
        "ps2",
        "psp",
        "switch",
        "trimmed",
        "decrypted",
        "encrypted",
    ];
    EXACT_TAGS.contains(&tag)
}

/// Whether `tag` (already lowercased and trimmed) looks like a console serial/product ID such as
/// `slus-00594`, `blus30443`, `cusa00419`, `sces-00001`, or a 16-hex-digit title ID.
fn is_console_serial_tag(tag: &str) -> bool {
    if tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    let letters = tag.bytes().take_while(u8::is_ascii_alphabetic).count();
    if !(3..=4).contains(&letters) {
        return false;
    }
    let rest = &tag[letters..];
    let digits = rest
        .strip_prefix('-')
        .or_else(|| rest.strip_prefix('_'))
        .unwrap_or(rest);
    (4..=6).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Extracts the filename stem of `rom_path` by stripping the matching configured extension
/// (case-insensitive), falling back to [`Path::file_stem`].
fn rom_stem(rom_path: &Path, extensions: &[String]) -> Option<String> {
    let file_name = rom_path.file_name()?.to_string_lossy();
    let file_name = file_name_of(&file_name);
    let lower = file_name.to_ascii_lowercase();
    if let Some(ext) = extensions
        .iter()
        .filter(|ext| lower.len() > ext.len() && lower.ends_with(ext.as_str()))
        .max_by_key(|ext| ext.len())
    {
        let cut = file_name.len() - ext.len();
        return Some(file_name[..cut].to_owned());
    }
    Path::new(file_name)
        .file_stem()?
        .to_str()
        .map(str::to_owned)
}

/// Windows profiles can use either slash even when read by a non-Windows build.
fn emulator_folder(path: &Path) -> Option<&Path> {
    if cfg!(not(windows))
        && let Some(raw) = path.to_str()
        && let Some((folder, _)) = raw.rsplit_once(['\\', '/'])
        && !folder.is_empty()
    {
        // A program in the root of C:\ must keep the slash after the drive letter.
        let end = folder.len() + usize::from(folder.ends_with(':'));
        return Some(Path::new(&raw[..end]));
    }
    path.parent().filter(|dir| !dir.as_os_str().is_empty())
}

/// Builds a [`Game`] record for a discovered ROM file under `profile`.
pub fn rom_game(profile: &RomProfile, rom_path: &Path, emulator_available: bool) -> Option<Game> {
    let stem = rom_stem(rom_path, &profile.extensions)?;
    let name = clean_rom_title(&stem);
    if name.is_empty() {
        return None;
    }
    let id = rom_game_id(&profile.id, rom_path);
    let emu_dir = emulator_folder(&profile.emulator).unwrap_or(&profile.rom_dir);
    let (launch, unavailable_reason) = if emulator_available {
        match format_args(&profile.args, rom_path) {
            Ok(arguments) => (
                Some(Launch::Program {
                    program: profile.emulator.to_string_lossy().into_owned(),
                    arguments,
                }),
                None,
            ),
            Err(error) => (None, Some(error)),
        }
    } else {
        (
            None,
            Some(format!(
                "Emulator executable not found: {}",
                profile.emulator.display()
            )),
        )
    };
    let mut game = Game::new(Source::Rom, id, name, emu_dir, launch);
    game.unavailable_reason = unavailable_reason;
    Some(game)
}
