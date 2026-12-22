//! Out-of-band blob references (`KIND_REF = 3`), bidirectional OS clipboard file
//! offers (`KIND_FILES = 4`), on-demand file chunk requests (`KIND_FILE_CHUNK_REQ = 5`),
//! strict path-traversal validation, and canonical content/pixel hashing.
//!
//! Wire JSON format matches Foundation Sunshine (`#633`, `#1385`) and Moonlight V+
//! (`#75`, `#211`, `#214`, `#306`, `#335`) while enforcing `#![no_std]` zero-dependency
//! parsing and defense-in-depth bounds.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Payload threshold above which PNG images or file offers travel out-of-band via `KIND_REF`.
pub const INLINE_THRESHOLD_BYTES: usize = 60_000;
/// Maximum out-of-band clipboard blob size (64 MiB).
pub const MAX_BLOB_BYTES: usize = 64 * 1024 * 1024;
/// Maximum file/directory entries carried in one clipboard file offer.
pub const MAX_CLIPBOARD_FILES: usize = 256;
/// Maximum combined byte size for automatic OS clipboard file copy/paste (512 MiB).
pub const MAX_CLIPBOARD_FILE_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum chunk size for on-demand client -> host file transfer (4 MiB).
pub const MAX_FILE_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Default chunk size requested per pull (1 MiB).
pub const DEFAULT_FILE_CHUNK_BYTES: usize = 1024 * 1024;
/// Maximum directory nesting depth in a clipboard file offer.
pub const MAX_PATH_DEPTH: usize = 32;
/// Maximum relative path byte length.
pub const MAX_PATH_BYTES: usize = 260;

pub const MIME_PNG: &str = "image/png";
pub const MIME_FILE_OFFER: &str = "application/vnd.sunshine.file-offer+json";

/// `KIND_REF = 3` payload: reference to a blob served over paired HTTPS (`/api/v1/clipboard/blob/{id}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobRef {
    pub id: String,
    pub mime: String,
    pub size: u64,
}

impl BlobRef {
    pub fn is_valid(&self) -> bool {
        is_safe_id(&self.id, 1, 128)
            && is_safe_mime(&self.mime)
            && self.size >= 1
            && self.size <= MAX_BLOB_BYTES as u64
    }

    pub fn encode_json(&self) -> Option<String> {
        if !self.is_valid() {
            return None;
        }
        Some(format!(
            "{{\"id\":\"{}\",\"mime\":\"{}\",\"size\":{}}}",
            json_escape(&self.id),
            json_escape(&self.mime),
            self.size
        ))
    }

    pub fn decode_json(bytes: &[u8]) -> Option<Self> {
        let text = core::str::from_utf8(bytes).ok()?;
        let mut p = Parser::new(text);
        p.expect_char('{')?;
        let mut id = None;
        let mut mime = None;
        let mut size = None;
        let mut first = true;
        loop {
            p.skip_ws();
            if p.peek() == Some('}') {
                p.pos += 1;
                break;
            }
            if !first {
                p.expect_char(',')?;
            }
            first = false;
            let key = p.parse_string()?;
            p.expect_char(':')?;
            match key.as_str() {
                "id" => id = Some(p.parse_string()?),
                "mime" => mime = Some(p.parse_string()?),
                "size" => size = Some(p.parse_u64()?),
                _ => p.skip_value()?,
            }
        }
        p.skip_ws();
        if p.pos != p.src.len() {
            return None;
        }
        let value = Self {
            id: id?,
            mime: mime?,
            size: size?,
        };
        value.is_valid().then_some(value)
    }
}

/// One file or directory entry inside a [`FileOffer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOfferEntry {
    pub path: String,
    pub size: u64,
    pub dir: bool,
    pub mtime: i64,
}

/// `KIND_FILES = 4` payload: bidirectional OS clipboard file offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOffer {
    pub version: u8,
    pub id: String,
    pub source: String,
    pub total_size: u64,
    pub expires_in: u32,
    pub files: Vec<FileOfferEntry>,
}

impl FileOffer {
    pub const VERSION: u8 = 2;

    pub fn validate(&self) -> bool {
        if self.version != Self::VERSION
            || !is_hex_id(&self.id, 16, 128)
            || !matches!(self.source.as_str(), "clipboard" | "send")
            || self.files.is_empty()
            || self.files.len() > MAX_CLIPBOARD_FILES
            || self.expires_in == 0
            || self.expires_in > 86_400
        {
            return false;
        }
        let mut sum: u64 = 0;
        let mut seen: Vec<(String, bool)> = Vec::with_capacity(self.files.len());
        for entry in &self.files {
            if !validate_relative_path(&entry.path) {
                return false;
            }
            if entry.dir && entry.size != 0 {
                return false;
            }
            let lower = entry.path.to_lowercase();
            let is_ancestor = |parent: &str, child: &str| {
                child.starts_with(parent) && child.as_bytes().get(parent.len()) == Some(&b'/')
            };
            if seen.iter().any(|(prev, prev_dir)| {
                prev == &lower
                    || (!*prev_dir && is_ancestor(prev, &lower))
                    || (!entry.dir && is_ancestor(&lower, prev))
            }) {
                return false;
            }
            seen.push((lower, entry.dir));
            let Some(next) = sum.checked_add(entry.size) else {
                return false;
            };
            sum = next;
        }
        sum == self.total_size && sum <= MAX_CLIPBOARD_FILE_TOTAL_BYTES
    }

    pub fn encode_json(&self) -> Option<String> {
        if !self.validate() {
            return None;
        }
        let mut out = format!(
            "{{\"version\":{},\"id\":\"{}\",\"type\":\"files\",\"source\":\"{}\",\"total_size\":{},\"expires_in\":{},\"files\":[",
            self.version, self.id, self.source, self.total_size, self.expires_in
        );
        for (i, entry) in self.files.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"path\":\"{}\",\"size\":{},\"dir\":{},\"mtime\":{}}}",
                json_escape(&entry.path),
                entry.size,
                if entry.dir { "true" } else { "false" },
                entry.mtime
            ));
        }
        out.push_str("]}");
        Some(out)
    }

    pub fn decode_json(bytes: &[u8]) -> Option<Self> {
        let text = core::str::from_utf8(bytes).ok()?;
        let mut p = Parser::new(text);
        p.expect_char('{')?;
        let mut version = None;
        let mut id = None;
        let mut kind_type = None;
        let mut source = None;
        let mut total_size = None;
        let mut expires_in = None;
        let mut files = None;
        let mut first = true;
        loop {
            p.skip_ws();
            if p.peek() == Some('}') {
                p.pos += 1;
                break;
            }
            if !first {
                p.expect_char(',')?;
            }
            first = false;
            let key = p.parse_string()?;
            p.expect_char(':')?;
            match key.as_str() {
                "version" => version = Some(u8::try_from(p.parse_u64()?).ok()?),
                "id" => id = Some(p.parse_string()?),
                "type" => kind_type = Some(p.parse_string()?),
                "source" => source = Some(p.parse_string()?),
                "total_size" => total_size = Some(p.parse_u64()?),
                "expires_in" => expires_in = Some(u32::try_from(p.parse_u64()?).ok()?),
                "files" => files = Some(p.parse_file_entries()?),
                _ => p.skip_value()?,
            }
        }
        p.skip_ws();
        if p.pos != p.src.len() {
            return None;
        }
        if kind_type.as_deref() != Some("files") {
            return None;
        }
        let offer = Self {
            version: version?,
            id: id?,
            source: source.unwrap_or_else(|| "clipboard".to_string()),
            total_size: total_size?,
            expires_in: expires_in.unwrap_or(3600),
            files: files?,
        };
        offer.validate().then_some(offer)
    }
}

/// `KIND_FILE_CHUNK_REQ = 5` payload: host requests a byte range of a client-offered file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChunkRequest {
    pub ticket: String,
    pub id: String,
    pub index: u32,
    pub offset: u64,
    pub length: u32,
}

impl FileChunkRequest {
    pub fn is_valid(&self) -> bool {
        is_hex_id(&self.ticket, 16, 128)
            && is_hex_id(&self.id, 16, 128)
            && self.length >= 1
            && self.length <= MAX_FILE_CHUNK_BYTES as u32
            && (self.index as usize) < MAX_CLIPBOARD_FILES
    }

    pub fn encode_json(&self) -> Option<String> {
        if !self.is_valid() {
            return None;
        }
        Some(format!(
            "{{\"ticket\":\"{}\",\"id\":\"{}\",\"index\":{},\"offset\":{},\"length\":{}}}",
            self.ticket, self.id, self.index, self.offset, self.length
        ))
    }

    pub fn decode_json(bytes: &[u8]) -> Option<Self> {
        let text = core::str::from_utf8(bytes).ok()?;
        let mut p = Parser::new(text);
        p.expect_char('{')?;
        let mut ticket = None;
        let mut id = None;
        let mut index = None;
        let mut offset = None;
        let mut length = None;
        let mut first = true;
        loop {
            p.skip_ws();
            if p.peek() == Some('}') {
                p.pos += 1;
                break;
            }
            if !first {
                p.expect_char(',')?;
            }
            first = false;
            let key = p.parse_string()?;
            p.expect_char(':')?;
            match key.as_str() {
                "ticket" => ticket = Some(p.parse_string()?),
                "id" => id = Some(p.parse_string()?),
                "index" => index = Some(u32::try_from(p.parse_u64()?).ok()?),
                "offset" => offset = Some(p.parse_u64()?),
                "length" => length = Some(u32::try_from(p.parse_u64()?).ok()?),
                _ => p.skip_value()?,
            }
        }
        p.skip_ws();
        if p.pos != p.src.len() {
            return None;
        }
        let req = Self {
            ticket: ticket?,
            id: id?,
            index: index?,
            offset: offset?,
            length: length?,
        };
        req.is_valid().then_some(req)
    }
}

/// Validates a relative wire path inside a [`FileOffer`] against directory traversal,
/// absolute paths, Windows drive letters, alternate data streams, reserved device names,
/// trailing dots/spaces, control characters, and excessive nesting.
pub fn validate_relative_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path.chars().any(|c| {
            c.is_control()
                || crate::filename_safety::is_format_character(c)
                || matches!(c, '<' | '>' | '"' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let mut depth = 0usize;
    for seg in path.split('/') {
        depth += 1;
        if depth > MAX_PATH_DEPTH
            || seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.ends_with('.')
            || seg.ends_with(' ')
            || crate::filename_safety::is_reserved_stem(seg)
        {
            return false;
        }
    }
    depth >= 1
}

pub fn is_hex_id(id: &str, min_len: usize, max_len: usize) -> bool {
    (min_len..=max_len).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn is_safe_id(id: &str, min_len: usize, max_len: usize) -> bool {
    (min_len..=max_len).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_safe_mime(mime: &str) -> bool {
    (1..=128).contains(&mime.len())
        && mime
            .bytes()
            .all(|b| (0x21..=0x7E).contains(&b) && b != b'"' && b != b'\\')
}

// ── Canonical Content & Pixel Hashing (FNV-1a 64-bit) ────────────────────────

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv_byte(mut h: u64, b: u8) -> u64 {
    h ^= u64::from(b);
    h.wrapping_mul(FNV_PRIME)
}

#[inline]
fn fnv_slice(mut h: u64, data: &[u8]) -> u64 {
    for &b in data {
        h = fnv_byte(h, b);
    }
    h
}

/// Content hash over raw bytes tagged by content kind.
pub fn content_hash_bytes(tag: u8, data: &[u8]) -> u64 {
    let h = fnv_byte(FNV_OFFSET, tag);
    let h = fnv_slice(h, &(data.len() as u64).to_le_bytes());
    fnv_slice(h, data)
}

/// Content hash over UTF-8 text normalizing `\r\n` to `\n` so CRLF/LF conversions never bounce.
pub fn content_hash_text(text: &str) -> u64 {
    let mut h = fnv_byte(FNV_OFFSET, 1);
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            h = fnv_byte(h, b'\n');
            i += 2;
        } else {
            h = fnv_byte(h, bytes[i]);
            i += 1;
        }
    }
    h
}

/// Canonical pixel hash over `(width, height, RGBA8888)` so platform lossless re-encodes
/// (Windows `CF_DIBV5`, macOS TIFF/PNG, Android `Bitmap.compress`) match and suppress echoes.
pub fn content_hash_rgba(width: u32, height: u32, rgba: &[u8]) -> u64 {
    let mut h = fnv_byte(FNV_OFFSET, 2);
    h = fnv_slice(h, &width.to_le_bytes());
    h = fnv_slice(h, &height.to_le_bytes());
    fnv_slice(h, rgba)
}

/// Canonical manifest hash over a [`FileOffer`]'s sorted `(path, size, dir)` tuples.
pub fn content_hash_file_offer(offer: &FileOffer) -> u64 {
    let mut items: Vec<(&str, u64, bool)> = offer
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.size, f.dir))
        .collect();
    items.sort_unstable();
    let mut h = fnv_byte(FNV_OFFSET, 4);
    for (path, size, dir) in items {
        h = fnv_slice(h, path.as_bytes());
        h = fnv_byte(h, 0);
        h = fnv_slice(h, &size.to_le_bytes());
        h = fnv_byte(h, u8::from(dir));
    }
    h
}

// ── Minimal no_std JSON Codec ────────────────────────────────────────────────

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.src.as_bytes().get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn expect_char(&mut self, expected: char) -> Option<()> {
        self.skip_ws();
        let ch = self.peek()?;
        if ch == expected {
            self.pos += ch.len_utf8();
            Some(())
        } else {
            None
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.expect_char('"')?;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let ch = self.peek()?;
            self.pos += ch.len_utf8();
            match ch {
                '"' => return Some(out),
                '\\' => {
                    let esc = self.peek()?;
                    self.pos += esc.len_utf8();
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\x08'),
                        'f' => out.push('\x0c'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let hex = self.src.get(self.pos..self.pos + 4)?;
                            self.pos += 4;
                            let code = u16::from_str_radix(hex, 16).ok()?;
                            let c = if (0xD800..=0xDBFF).contains(&code) {
                                let low_esc = self.src.get(self.pos..self.pos + 6)?;
                                if !low_esc.starts_with("\\u") {
                                    return None;
                                }
                                let low_hex = low_esc.get(2..6)?;
                                self.pos += 6;
                                let low = u16::from_str_radix(low_hex, 16).ok()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return None;
                                }
                                let cp = 0x10000
                                    + ((u32::from(code) - 0xD800) << 10)
                                    + (u32::from(low) - 0xDC00);
                                char::from_u32(cp)?
                            } else if (0xDC00..=0xDFFF).contains(&code) {
                                return None;
                            } else {
                                char::from_u32(u32::from(code))?
                            };
                            out.push(c);
                        }
                        _ => return None,
                    }
                }
                c if (c as u32) < 0x20 => return None,
                c => out.push(c),
            }
        }
        None
    }

    fn parse_u64(&mut self) -> Option<u64> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.src.as_bytes().get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        self.src[start..self.pos].parse::<u64>().ok()
    }

    fn parse_i64(&mut self) -> Option<i64> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while let Some(b) = self.src.as_bytes().get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digits_start {
            return None;
        }
        self.src[start..self.pos].parse::<i64>().ok()
    }

    fn parse_bool(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.src[self.pos..].starts_with("true") {
            self.pos += 4;
            Some(true)
        } else if self.src[self.pos..].starts_with("false") {
            self.pos += 5;
            Some(false)
        } else {
            None
        }
    }

    fn parse_file_entries(&mut self) -> Option<Vec<FileOfferEntry>> {
        self.expect_char('[')?;
        let mut out = Vec::new();
        let mut first = true;
        loop {
            self.skip_ws();
            if self.peek() == Some(']') {
                self.pos += 1;
                break;
            }
            if !first {
                self.expect_char(',')?;
            }
            first = false;
            if out.len() >= MAX_CLIPBOARD_FILES {
                return None;
            }
            self.expect_char('{')?;
            let mut path = None;
            let mut size = None;
            let mut dir = None;
            let mut mtime = None;
            let mut ffirst = true;
            loop {
                self.skip_ws();
                if self.peek() == Some('}') {
                    self.pos += 1;
                    break;
                }
                if !ffirst {
                    self.expect_char(',')?;
                }
                ffirst = false;
                let key = self.parse_string()?;
                self.expect_char(':')?;
                match key.as_str() {
                    "path" => path = Some(self.parse_string()?),
                    "size" => size = Some(self.parse_u64()?),
                    "dir" => dir = Some(self.parse_bool()?),
                    "mtime" => mtime = Some(self.parse_i64()?),
                    _ => self.skip_value()?,
                }
            }
            out.push(FileOfferEntry {
                path: path?,
                size: size.unwrap_or(0),
                dir: dir.unwrap_or(false),
                mtime: mtime.unwrap_or(0),
            });
        }
        Some(out)
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        if self.depth >= 16 {
            return None;
        }
        match self.peek()? {
            '"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            '{' => {
                self.depth += 1;
                self.pos += 1;
                let mut first = true;
                loop {
                    self.skip_ws();
                    if self.peek() == Some('}') {
                        self.pos += 1;
                        self.depth -= 1;
                        return Some(());
                    }
                    if !first {
                        self.expect_char(',')?;
                    }
                    first = false;
                    let _ = self.parse_string()?;
                    self.expect_char(':')?;
                    self.skip_value()?;
                }
            }
            '[' => {
                self.depth += 1;
                self.pos += 1;
                let mut first = true;
                loop {
                    self.skip_ws();
                    if self.peek() == Some(']') {
                        self.pos += 1;
                        self.depth -= 1;
                        return Some(());
                    }
                    if !first {
                        self.expect_char(',')?;
                    }
                    first = false;
                    self.skip_value()?;
                }
            }
            't' | 'f' => {
                let _ = self.parse_bool()?;
                Some(())
            }
            'n' if self.src[self.pos..].starts_with("null") => {
                self.pos += 4;
                Some(())
            }
            '-' | '0'..='9' => {
                if self.peek() == Some('-') {
                    self.pos += 1;
                }
                while let Some(b) = self.src.as_bytes().get(self.pos) {
                    if b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Some(())
            }
            _ => None,
        }
    }
}
