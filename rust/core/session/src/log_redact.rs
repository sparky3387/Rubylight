//! Redaction of the host's logs and diagnostics for a support bundle. Out go what identifies the
//! person rather than the problem: IP addresses (loopback and unspecified ones stay, and a local
//! one is marked as such), MAC addresses, user folders on Windows, macOS and Linux, the Windows
//! user names, the PC's name, paired devices' names, the library's game titles, and the value after
//! a secret's name (`pin=`, `token=`, `Bearer`). In stay what support needs to diagnose a stream:
//! error codes, GPU and driver names and versions, codecs, timings, ports, stream IDs and log
//! levels. A known name becomes a mark that keeps lines comparable: `[user]`, `[pc]`,
//! `[device-2]`, `[app-3]`.
//!
//! A version written as four small numbers (`1.2.3.4`) can't be told from an IPv4 address and is
//! redacted as one; driver versions have a group above 255 and stay.

use regex::Regex;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{LazyLock, OnceLock},
};

/// Shorter names are left alone: they would take ordinary words with them.
const MIN_NAME: usize = 3;
/// The default library's apps, which say nothing about anyone.
const PUBLIC_APPS: &[&str] = &["Desktop", "Steam Big Picture"];
/// Profile folders every Windows PC has.
const SHARED_PROFILES: &[&str] = &[
    "public",
    "default",
    "default user",
    "all users",
    "defaultapppool",
    "system",
    "systemprofile",
    "localservice",
    "networkservice",
];

/// A user's home folder in a path, up to the user's name: `C:\Users\` and `Documents and
/// Settings` (any case, either separator), `/Users/` and `/home/`. A name with spaces counts as
/// one only up to the separator after it.
static USER_PATH: LazyLock<Regex> = LazyLock::new(|| {
    let name = r#"[^\\/"'\s:*?<>|]+"#;
    Regex::new(&format!(
        r"(?i)((?:\b[a-z]:)?[\\/]+(?:users|home|documents and settings)[\\/]+)(?:{name}(?: +{name})*([\\/])|{name})"
    ))
    .unwrap()
});
static MAC_COLONS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b[0-9a-f]{2}(?::[0-9a-f]{2}){5}\b").unwrap());
static MAC_DASHES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b[0-9a-f]{2}(?:-[0-9a-f]{2}){5}\b").unwrap());
static MAPPED_V4: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)::ffff:([0-9]{1,3}(?:\.[0-9]{1,3}){3})").unwrap());
static IPV4: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9]{1,3}(?:\.[0-9]{1,3}){3}").unwrap());
/// Groups around a `::`, or five to eight groups without one, with an optional zone.
static IPV6: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:[0-9a-fA-F]{0,4}(?::[0-9a-fA-F]{0,4}){0,6}::[0-9a-fA-F]{0,4}(?::[0-9a-fA-F]{0,4}){0,6}|(?:[0-9a-fA-F]{1,4}:){4,7}[0-9a-fA-F]{1,4})(?:%[A-Za-z0-9_]+)?").unwrap()
});
static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(pin|otp|password|passphrase|passcode|secret|client_?secret|token|access_?token|refresh_?token|api_?token|(?:[a-z0-9_]+_)?api_?key|rikey)("\s*:\s*|\s*[=:]\s*)("(?:\\.|[^"\\\r\n])+"|'(?:\\.|[^'\\\r\n])+'|"[^"\r\n]+$|[^\s",;}]+)"#).unwrap()
});
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(bearer|basic)\s+[A-Za-z0-9+/=._~-]{8,}").unwrap());
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}").unwrap()
});

/// The mark for an address: loopback, unspecified and broadcast stay as they are (`None`).
fn address_mark(address: IpAddr) -> Option<&'static str> {
    let local = match address {
        IpAddr::V4(v4) => {
            if v4.is_loopback() || v4.is_unspecified() || v4.is_broadcast() {
                return None;
            }
            let [a, b, ..] = v4.octets();
            v4.is_private() || v4.is_link_local() || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() {
                return None;
            }
            let first = v6.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    };
    Some(if local { "[lan-ip]" } else { "[ip]" })
}

/// `text` with each match of `pattern` that `replace` returns a replacement for, given the match
/// and the characters just before and after it, replaced. Borrows when nothing changes.
fn replace_checked<'a>(
    text: &'a str,
    pattern: &Regex,
    replace: impl Fn(&str, Option<char>, Option<char>) -> Option<&'static str>,
) -> Cow<'a, str> {
    let mut output: Option<String> = None;
    let mut last = 0;
    for found in pattern.find_iter(text) {
        let before = text[..found.start()].chars().next_back();
        let after = text[found.end()..].chars().next();
        if let Some(replacement) = replace(found.as_str(), before, after) {
            let out = output.get_or_insert_with(|| String::with_capacity(text.len()));
            out.push_str(&text[last..found.start()]);
            out.push_str(replacement);
            last = found.end();
        }
    }
    match output {
        Some(mut out) => {
            out.push_str(&text[last..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(text),
    }
}

fn apply_cow<'a>(text: Cow<'a, str>, f: impl FnOnce(&str) -> Cow<'_, str>) -> Cow<'a, str> {
    match f(text.as_ref()) {
        Cow::Borrowed(_) => text,
        Cow::Owned(owned) => Cow::Owned(owned),
    }
}

fn word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// A name the redactor was told and the mark that replaces it.
struct Name {
    text: String,
    lower: String,
    mark: String,
    ignore_case: bool,
}

/// Fallback literal entry used only if a regex chunk cannot compile within bounds.
struct FallbackName {
    text: String,
    lower: String,
    mark: String,
    ignore_case: bool,
}

/// One longest-first matching step: either a compiled regex chunk or a single literal fallback.
enum NameStep {
    Regex(Regex),
    Fallback(FallbackName),
}

/// Bounded per-chunk regex limits so huge libraries never panic or allocate hundreds of MiB.
const CHUNK_MAX_NAMES: usize = 256;
const CHUNK_MAX_PATTERN_BYTES: usize = 16 * 1024;
const CHUNK_REGEX_SIZE_LIMIT: usize = 32 << 20;

/// Lazily sorted, chunked name matcher with O(1) mark lookup and panic-free fallback.
struct CompiledNames {
    steps: Vec<NameStep>,
    exact_marks: HashMap<String, String>,
    folded_marks: HashMap<String, String>,
}

impl CompiledNames {
    fn build(names: &[Name]) -> Self {
        Self::build_with_limit(names, CHUNK_REGEX_SIZE_LIMIT)
    }

    fn build_with_limit(names: &[Name], size_limit: usize) -> Self {
        let mut order: Vec<&Name> = names.iter().collect();
        // Longest first so a name inside a longer one does not leave the rest behind.
        order.sort_by_key(|n| std::cmp::Reverse(n.text.chars().count()));

        let mut exact_marks = HashMap::with_capacity(order.len());
        let mut folded_marks = HashMap::new();
        for n in &order {
            exact_marks.insert(n.text.clone(), n.mark.clone());
            if n.ignore_case {
                folded_marks.insert(n.lower.clone(), n.mark.clone());
            }
        }

        let mut steps = Vec::new();
        let mut chunk: Vec<&Name> = Vec::new();
        let mut chunk_bytes = 0usize;
        for name in order {
            let escaped_len =
                regex::escape(&name.text).len() + if name.ignore_case { 6 } else { 1 };
            if !chunk.is_empty()
                && (chunk.len() >= CHUNK_MAX_NAMES
                    || chunk_bytes + escaped_len > CHUNK_MAX_PATTERN_BYTES)
            {
                compile_chunk(&chunk, size_limit, &mut steps);
                chunk.clear();
                chunk_bytes = 0;
            }
            chunk.push(name);
            chunk_bytes += escaped_len;
        }
        if !chunk.is_empty() {
            compile_chunk(&chunk, size_limit, &mut steps);
        }

        Self {
            steps,
            exact_marks,
            folded_marks,
        }
    }

    fn mark(&self, found: &str) -> &str {
        if let Some(mark) = self.exact_marks.get(found) {
            return mark.as_str();
        }
        let lower = found.to_lowercase();
        self.folded_marks
            .get(&lower)
            .map_or("[redacted]", String::as_str)
    }

    fn redact<'a>(&self, mut text: Cow<'a, str>) -> Cow<'a, str> {
        for step in &self.steps {
            match step {
                NameStep::Regex(pattern) => {
                    let replaced = replace_name_pattern(text.as_ref(), pattern, self);
                    if let Cow::Owned(first) = replaced {
                        // Second pass only when the first pass matched: a match takes the separator
                        // after it, which an adjacent match may need as its leading separator.
                        text = match replace_name_pattern(&first, pattern, self) {
                            Cow::Borrowed(_) => Cow::Owned(first),
                            Cow::Owned(second) => Cow::Owned(second),
                        };
                    }
                }
                NameStep::Fallback(name) => {
                    text = apply_cow(text, |s| replace_fallback_name(s, name));
                }
            }
        }
        text
    }
}

fn compile_chunk(chunk: &[&Name], size_limit: usize, steps: &mut Vec<NameStep>) {
    let mut alts = String::new();
    for (idx, n) in chunk.iter().enumerate() {
        if idx > 0 {
            alts.push('|');
        }
        if n.ignore_case {
            alts.push_str("(?i:");
            alts.push_str(&regex::escape(&n.text));
            alts.push(')');
        } else {
            alts.push_str(&regex::escape(&n.text));
        }
    }
    let expr = format!(r"(^|[^\p{{L}}\p{{N}}_])({alts})($|[^\p{{L}}\p{{N}}_])");
    match regex::RegexBuilder::new(&expr)
        .size_limit(size_limit)
        .build()
    {
        Ok(regex) => steps.push(NameStep::Regex(regex)),
        Err(_) if chunk.len() > 1 => {
            let mid = chunk.len() / 2;
            compile_chunk(&chunk[..mid], size_limit, steps);
            compile_chunk(&chunk[mid..], size_limit, steps);
        }
        Err(_) => {
            for n in chunk {
                steps.push(NameStep::Fallback(FallbackName {
                    text: n.text.clone(),
                    lower: n.lower.clone(),
                    mark: n.mark.clone(),
                    ignore_case: n.ignore_case,
                }));
            }
        }
    }
}

fn replace_name_pattern<'a>(
    text: &'a str,
    pattern: &Regex,
    compiled: &CompiledNames,
) -> Cow<'a, str> {
    pattern.replace_all(text, |c: &regex::Captures| {
        format!("{}{}{}", &c[1], compiled.mark(&c[2]), &c[3])
    })
}

fn replace_fallback_name<'a>(text: &'a str, name: &FallbackName) -> Cow<'a, str> {
    if name.text.is_empty() {
        return Cow::Borrowed(text);
    }
    if !name.ignore_case {
        let mut output: Option<String> = None;
        let mut last = 0;
        let mut search = 0;
        while let Some(rel) = text[search..].find(&name.text) {
            let start = search + rel;
            let end = start + name.text.len();
            let before = text[..start].chars().next_back();
            let after = text[end..].chars().next();
            if !word(before) && !word(after) {
                let out = output.get_or_insert_with(|| String::with_capacity(text.len()));
                out.push_str(&text[last..start]);
                out.push_str(&name.mark);
                last = end;
                search = end;
            } else {
                let step = text[start..].chars().next().map_or(1, char::len_utf8);
                search = start + step;
            }
        }
        return match output {
            Some(mut out) => {
                out.push_str(&text[last..]);
                Cow::Owned(out)
            }
            None => Cow::Borrowed(text),
        };
    }
    // Case-insensitive character-aligned scan when regex compilation fell back.
    // Flatten `c.to_lowercase()` with each source char's `(start_byte, end_byte)` span so
    // multi-char lowercase expansions (e.g. Turkish 'İ' -> 'i' + '\u{0307}') match accurately.
    let needle: Vec<char> = name.lower.chars().collect();
    let mut folded: Vec<(char, usize, usize)> = Vec::with_capacity(text.len());
    for (start_byte, c) in text.char_indices() {
        let end_byte = start_byte + c.len_utf8();
        for lower in c.to_lowercase() {
            folded.push((lower, start_byte, end_byte));
        }
    }
    if needle.is_empty() || folded.len() < needle.len() {
        return Cow::Borrowed(text);
    }
    let mut output: Option<String> = None;
    let mut last_byte = 0;
    let mut i = 0;
    while i + needle.len() <= folded.len() {
        let end_idx = i + needle.len();
        let starts_at_source_char = i == 0 || folded[i].1 != folded[i - 1].1;
        let ends_at_source_char =
            end_idx == folded.len() || folded[end_idx].1 != folded[end_idx - 1].1;
        if starts_at_source_char
            && ends_at_source_char
            && folded[i..end_idx]
                .iter()
                .zip(needle.iter())
                .all(|((c, _, _), want)| c == want)
        {
            let start_byte = folded[i].1;
            let end_byte = folded[end_idx - 1].2;
            let before = text[..start_byte].chars().next_back();
            let after = text[end_byte..].chars().next();
            if !word(before) && !word(after) {
                let out = output.get_or_insert_with(|| String::with_capacity(text.len()));
                out.push_str(&text[last_byte..start_byte]);
                out.push_str(&name.mark);
                last_byte = end_byte;
                i = end_idx;
                continue;
            }
        }
        i += 1;
    }
    match output {
        Some(mut out) => {
            out.push_str(&text[last_byte..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(text),
    }
}

/// Redacts lines with the names it was told and the patterns every line gets.
#[derive(Default)]
pub struct Redactor {
    names: Vec<Name>,
    /// Lowercased names already added, for O(1) deduplication.
    seen: HashSet<String>,
    /// Lazily sorted & compiled matcher; built at the first line after names were added.
    compiled: OnceLock<CompiledNames>,
    devices: usize,
    apps: usize,
}

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    fn add(&mut self, name: &str, mark: String, ignore_case: bool) -> bool {
        let name = name.trim();
        if name.chars().count() < MIN_NAME {
            return false;
        }
        let lower = name.to_lowercase();
        if !self.seen.insert(lower.clone()) {
            return false;
        }
        self.names.push(Name {
            text: name.to_owned(),
            lower,
            mark,
            ignore_case,
        });
        self.compiled = OnceLock::new();
        true
    }

    /// Compiled chunked name matcher, built lazily once; `None` without names.
    fn compiled_names(&self) -> Option<&CompiledNames> {
        if self.names.is_empty() {
            return None;
        }
        Some(
            self.compiled
                .get_or_init(|| CompiledNames::build(&self.names)),
        )
    }

    /// A Windows user name; a profile every PC has is left alone.
    pub fn user(&mut self, name: &str) {
        let lower = name.trim().to_lowercase();
        if !SHARED_PROFILES.contains(&lower.as_str()) && !lower.ends_with('$') {
            self.add(name, "[user]".into(), true);
        }
    }

    /// The PC's name, or the name clients show for it.
    pub fn pc(&mut self, name: &str) {
        self.add(name, "[pc]".into(), true);
    }

    /// A paired device's name.
    pub fn device(&mut self, name: &str) {
        let mark = format!("[device-{}]", self.devices + 1);
        if self.add(name, mark, false) {
            self.devices += 1;
        }
    }

    /// An app's title; the default library's apps are left alone.
    pub fn app(&mut self, name: &str) {
        if PUBLIC_APPS.contains(&name.trim()) {
            return;
        }
        let mark = format!("[app-{}]", self.apps + 1);
        if self.add(name, mark, false) {
            self.apps += 1;
        }
    }

    /// One line (or any text) with every name and pattern redacted.
    pub fn line(&self, line: &str) -> String {
        // Secrets and e-mail first: a name inside one would otherwise leave the rest behind.
        let mut text = Cow::Borrowed(line);
        text = apply_cow(text, |s| EMAIL.replace_all(s, "[email]"));
        text = apply_cow(text, |s| BEARER.replace_all(s, "$1 [redacted]"));
        text = apply_cow(text, |s| {
            SECRET.replace_all(s, |c: &regex::Captures| {
                let val = &c[3];
                if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
                    format!("{}{}\"[redacted]\"", &c[1], &c[2])
                } else if val.len() >= 2 && val.starts_with('\'') && val.ends_with('\'') {
                    format!("{}{}'[redacted]'", &c[1], &c[2])
                } else if val.starts_with('"') {
                    format!("{}{}\"[redacted]", &c[1], &c[2])
                } else {
                    format!("{}{}[redacted]", &c[1], &c[2])
                }
            })
        });
        if let Some(compiled) = self.compiled_names() {
            text = compiled.redact(text);
        }
        // After the names: a known name with a space goes whole before the path takes a word.
        text = apply_cow(text, |s| USER_PATH.replace_all(s, "${1}[user]${2}"));
        text = apply_cow(text, |s| MAC_COLONS.replace_all(s, "[mac]"));
        text = apply_cow(text, |s| MAC_DASHES.replace_all(s, "[mac]"));
        text = apply_cow(text, |s| {
            MAPPED_V4.replace_all(s, |c: &regex::Captures| {
                match c[1].parse::<Ipv4Addr>().ok().map(IpAddr::V4) {
                    Some(address) => {
                        address_mark(address).map_or_else(|| c[0].to_owned(), str::to_owned)
                    }
                    None => c[0].to_owned(),
                }
            })
        });
        text = apply_cow(text, |s| {
            replace_checked(s, &IPV4, |found, before, after| {
                // Part of a longer dotted number, such as a version: not an address.
                if word(before) || before == Some('.') || word(after) || after == Some('.') {
                    return None;
                }
                address_mark(IpAddr::V4(found.parse().ok()?))
            })
        });
        text = apply_cow(text, |s| {
            replace_checked(s, &IPV6, |found, before, after| {
                // `module::path` and `HH:MM:SS` sit next to letters or digits; an address doesn't.
                if word(before) || word(after) || before == Some(':') || after == Some(':') {
                    return None;
                }
                let address = found.split('%').next()?.parse::<Ipv6Addr>().ok()?;
                address_mark(IpAddr::V6(address))
            })
        });
        text.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor() -> Redactor {
        let mut r = Redactor::new();
        r.user("alice");
        r.user("Public");
        r.pc("GAMING-PC");
        r.device("Alice's Galaxy Fold");
        r.device("TV");
        r.app("Cyberpunk 2077");
        r.app("Desktop");
        r
    }

    #[test]
    fn addresses_names_paths_and_secrets_leave_and_diagnostics_stay() {
        let r = redactor();
        let line = r#"2026-10-10T12:00:47.149150Z  INFO butterpollo::nvhttp: launch client="Alice's Galaxy Fold" peer=192.168.4.20:50123 app="Cyberpunk 2077" from fd00:1:2:3::9 via 203.0.113.9 mac=AA:BB:CC:DD:EE:FF adapter=aa-bb-cc-dd-ee-01 dir=C:\Users\alice\AppData\Local\Rubylight user=ALICE pc=gaming-pc pin=1234 token="abcdef123456" Authorization: Bearer abcdefghijklmnop mail=alice@example.com"#;
        let out = r.line(line);
        for leaked in [
            "Galaxy",
            "192.168.4.20",
            "Cyberpunk",
            "fd00:1:2:3::9",
            "203.0.113.9",
            "AA:BB",
            "aa-bb",
            "alice",
            "ALICE",
            "gaming-pc",
            "1234",
            "abcdef123456",
            "abcdefghijklmnop",
            "example.com",
        ] {
            assert!(!out.contains(leaked), "{leaked} in {out}");
        }
        for kept in [
            "2026-10-10T12:00:47.149150Z  INFO butterpollo::nvhttp: launch",
            "client=\"[device-1]\"",
            "peer=[lan-ip]:50123",
            "app=\"[app-1]\"",
            "from [lan-ip] via [ip]",
            "mac=[mac] adapter=[mac]",
            r"dir=C:\Users\[user]\AppData\Local\Rubylight",
            "user=[user] pc=[pc] pin=[redacted] token=\"[redacted]\"",
            "Bearer [redacted]",
            "mail=[email]",
        ] {
            assert!(out.contains(kept), "{kept} not in {out}");
        }
    }

    #[test]
    fn what_support_needs_to_diagnose_a_stream_stays() {
        let r = redactor();
        for line in [
            "2026-10-10T12:00:47.149150Z  WARN butterpollo_win_graphics::amf: slow encoder call call=\"AMF SubmitInput\" elapsed_ms=34160",
            "2026-10-10T12:00:47.150002Z  WARN butterpollo_core::session: GPU device lost: DXGI_ERROR_DEVICE_RESET (0x887A0007). Rebuilding capture and encoder",
            "No video encoder available: NVENC could not start on NVIDIA GeForce RTX 4070. code=\"video_encoder\"",
            "adapter=\"AMD Radeon RX 7900 XT\" driver=32.0.12033.1030 codec=hevc 3840x2160@120 bitrate_kbps=80000 rtt_ms=2.4",
            "stream_id=9f986184-4b55-405e-8ead-be60f61e6943 loopback 127.0.0.1:47989 [::1]:47984 any 0.0.0.0 ::",
            "stream 00:01:23 chroma 4:4:4 Desktop capture via Desktop Duplication on display \\\\.\\DISPLAY1",
            "token expired; refresh token rotated; pairing PIN required in the web interface",
        ] {
            assert_eq!(r.line(line), line);
        }
    }

    #[test]
    fn macos_linux_and_forward_slash_user_paths_are_scrubbed() {
        let r = Redactor::new();
        assert_eq!(
            r.line("/Users/bob/Library/Logs and /home/carol/.config and C:/Users/Dave/x"),
            "/Users/[user]/Library/Logs and /home/[user]/.config and C:/Users/[user]/x"
        );
    }

    #[test]
    fn a_large_library_is_one_pattern_and_each_title_keeps_its_mark() {
        let mut r = Redactor::new();
        for n in 1..=3000 {
            r.app(&format!("Game Title {n}"));
        }
        r.user("alice");
        assert_eq!(
            r.line("launch app=\"Game Title 2999\" user=ALICE then Game Title 7"),
            "launch app=\"[app-2999]\" user=[user] then [app-7]"
        );
    }

    #[test]
    fn a_user_folder_with_a_space_goes_whole() {
        let mut r = Redactor::new();
        // Known, as every profile folder of this PC is, and unknown (another PC's path).
        r.user("John Smith");
        r.user("systemprofile");
        assert_eq!(
            r.line(r"open C:\Users\John Smith\Videos and D:\Documents and Settings\Ann Lee\x.mp4"),
            r"open C:\Users\[user]\Videos and D:\Documents and Settings\[user]\x.mp4"
        );
        assert_eq!(
            r.line(r"C:\Windows\system32\config\systemprofile\AppData"),
            r"C:\Windows\system32\config\systemprofile\AppData"
        );
    }

    #[test]
    fn a_name_inside_a_longer_word_and_a_short_name_stay() {
        let mut r = Redactor::new();
        r.app("Max");
        r.device("PC");
        assert_eq!(
            r.line("Maximum bitrate on PC for Max."),
            "Maximum bitrate on PC for [app-1]."
        );
    }

    #[test]
    fn ipv4_mapped_addresses_are_marked_once() {
        let r = Redactor::new();
        assert_eq!(
            r.line("peer=[::ffff:192.168.1.5]:5000 other=::ffff:8.8.8.8"),
            "peer=[[lan-ip]]:5000 other=[ip]"
        );
    }

    #[test]
    fn dedup_longest_first_adjacent_matches_and_large_library_never_panic() {
        let mut r = Redactor::new();
        // Duplicate additions (differing by case or whitespace) keep a single mark and index.
        r.app("Cyberpunk");
        r.app("  cyberpunk  ");
        r.app("Cyberpunk 2077");
        r.app("CYBERPUNK 2077");
        r.device("Steam Deck");
        r.device("steam deck");
        assert_eq!(r.apps, 2);
        assert_eq!(r.devices, 1);

        // Longest name wins even though shorter was inserted first, and adjacent names both redact.
        assert_eq!(
            r.line("Cyberpunk 2077 Cyberpunk Steam Deck Steam Deck"),
            "[app-2] [app-1] [device-1] [device-1]"
        );

        // Huge library across multiple chunks compiles cleanly without panicking.
        let mut big = Redactor::new();
        for n in 1..=5_000 {
            big.app(&format!("Very Long Steam Game Title Number {n:04}"));
        }
        big.user("bob_smith");
        assert_eq!(
            big.line("app=\"Very Long Steam Game Title Number 4999\" user=BOB_SMITH"),
            "app=\"[app-4999]\" user=[user]"
        );

        // Direct fallback literal matcher also respects word boundaries and case folding.
        let fallback_exact = FallbackName {
            text: "Max".into(),
            lower: "max".into(),
            mark: "[app-1]".into(),
            ignore_case: false,
        };
        assert_eq!(
            replace_fallback_name("Maximum Max Max.", &fallback_exact),
            "Maximum [app-1] [app-1]."
        );
        let fallback_ci = FallbackName {
            text: "Alice".into(),
            lower: "alice".into(),
            mark: "[user]".into(),
            ignore_case: true,
        };
        assert_eq!(
            replace_fallback_name("Malice ALICE alice!", &fallback_ci),
            "Malice [user] [user]!"
        );
    }

    #[test]
    fn fallback_runs_in_longest_first_order_and_handles_multichar_unicode_folding() {
        // 1) A long fallback name must still execute BEFORE a shorter regex substring so the
        //    shorter regex cannot chew off part of the longer name and leak the remainder.
        let long = Name {
            text: "Cyberpunk 2077 Phantom Liberty Edition".into(),
            lower: "cyberpunk 2077 phantom liberty edition".into(),
            mark: "[app-long]".into(),
            ignore_case: false,
        };
        let short = Name {
            text: "Cyberpunk".into(),
            lower: "cyberpunk".into(),
            mark: "[app-short]".into(),
            ignore_case: false,
        };
        let short_regex = Regex::new(r"(^|[^\p{L}\p{N}_])(Cyberpunk)($|[^\p{L}\p{N}_])").unwrap();
        let mut exact_marks = HashMap::new();
        exact_marks.insert(long.text.clone(), long.mark.clone());
        exact_marks.insert(short.text.clone(), short.mark.clone());
        let mixed = CompiledNames {
            steps: vec![
                NameStep::Fallback(FallbackName {
                    text: long.text.clone(),
                    lower: long.lower.clone(),
                    mark: long.mark.clone(),
                    ignore_case: long.ignore_case,
                }),
                NameStep::Regex(short_regex),
            ],
            exact_marks,
            folded_marks: HashMap::new(),
        };
        assert_eq!(
            mixed
                .redact(Cow::Borrowed(
                    "app=\"Cyberpunk 2077 Phantom Liberty Edition\" and Cyberpunk"
                ))
                .as_ref(),
            "app=\"[app-long]\" and [app-short]"
        );

        // Also verify `build_with_limit` emits steps strictly in longest-first order when regex
        // compilation hits the size limit on every chunk and falls back.
        let names = [short, long];
        let all_fallback = CompiledNames::build_with_limit(&names, 1);
        assert!(
            all_fallback
                .steps
                .iter()
                .all(|s| matches!(s, NameStep::Fallback(_)))
        );
        assert_eq!(
            all_fallback
                .redact(Cow::Borrowed(
                    "Cyberpunk 2077 Phantom Liberty Edition / Cyberpunk"
                ))
                .as_ref(),
            "[app-long] / [app-short]"
        );

        // 2) Turkish 'İ' (U+0130) expands to two chars ('i' + '\u{0307}') on `to_lowercase()`.
        //    Fallback matching must handle the multi-char expansion and exact UTF-8 byte spans.
        let istanbul = FallbackName {
            text: "İstanbul".into(),
            lower: "İstanbul".to_lowercase(),
            mark: "[pc]".into(),
            ignore_case: true,
        };
        assert_eq!(
            replace_fallback_name("host=İSTANBUL peer=i\u{0307}stanbul!", &istanbul),
            "host=[pc] peer=[pc]!"
        );
        assert_eq!(replace_fallback_name("İSTANBUL", &istanbul), "[pc]");
        // Must not partially match `'i'` inside `'İ'` when the needle doesn't include `'\u{0307}'`.
        let ali = FallbackName {
            text: "Ali".into(),
            lower: "ali".into(),
            mark: "[user]".into(),
            ignore_case: true,
        };
        assert_eq!(
            replace_fallback_name("user=ALİ user=ALI", &ali),
            "user=ALİ user=[user]"
        );
    }

    #[test]
    fn json_secrets_multiword_passphrases_api_keys_and_five_part_oids_redact_safely() {
        let r = redactor();
        let input = r#"{"token": "my multi word token", "steamgriddb_api_key":"sgdb-999", "rikey": "deadbeef0123", "clientSecret":"s e c", "accessToken": "tok-1"} passphrase='hello world' password="unclosed secret"#;
        let out = r.line(input);
        for leaked in [
            "my multi word token",
            "sgdb-999",
            "deadbeef0123",
            "s e c",
            "tok-1",
            "hello world",
            "unclosed secret",
        ] {
            assert!(!out.contains(leaked), "{leaked} leaked in {out}");
        }
        assert!(out.contains(r#""token": "[redacted]""#), "{out}");
        assert!(
            out.contains(r#""steamgriddb_api_key":"[redacted]""#),
            "{out}"
        );
        assert!(out.contains(r#"passphrase='[redacted]'"#), "{out}");
        assert!(out.contains(r#"password="[redacted]"#), "{out}");
        // Five-segment OIDs and versions must stay untouched.
        assert_eq!(r.line("oid=1.2.840.113549.1"), "oid=1.2.840.113549.1");
        assert_eq!(r.line("version 1.2.3.4.5 ok"), "version 1.2.3.4.5 ok");
    }
}
