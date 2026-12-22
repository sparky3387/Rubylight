//! Portable body codec for private Work clipboard items (`RWCB` version 1).
//!
//! The authenticated record layer owns framing and keying; this module encodes and validates
//! one bounded item body. All invalid content maps to [`super::Error::Invalid`].

use std::collections::HashSet;
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

/// Maximum encoded body size: kind byte, two 32-bit dimensions and 32 MiB of RGBA8 pixels.
pub const MAX_ITEM_BYTES: usize = 32 * 1024 * 1024 + 9;

const ITEM_KIND_TEXT: u8 = 1;
const ITEM_KIND_IMAGE: u8 = 2;
const ITEM_KIND_FILES: u8 = 3;

const IMAGE_PREFIX_BYTES: usize = 9;
const MAX_IMAGE_SIDE: u32 = 16_384;
const MAX_IMAGE_RGBA_BYTES: usize = 32 * 1024 * 1024;

/// Windows UTF-16 clipboard text limit, including the terminating NUL, in bytes.
const MAX_TEXT_UTF16_BYTES: usize = 1024 * 1024;
const MAX_TEXT_UTF16_UNITS: usize = MAX_TEXT_UTF16_BYTES / 2 - 1;
const MAX_FILES: usize = 128;
const MAX_FILE_NAME_UTF16: usize = 255;
const FILE_ENTRY_FIXED_BYTES: usize = 64 + 2;

/// One private Work clipboard item body.
#[derive(PartialEq, Eq)]
pub enum Item {
    Text(String),
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Files(Vec<FileEntry>),
}

/// A display-only file reference. It carries no path and grants no filesystem access.
#[derive(PartialEq, Eq)]
pub struct FileEntry {
    pub share: u64,
    pub source: u64,
    pub version: u64,
    pub size: u64,
    pub sha256: [u8; 32],
    pub name: String,
}

impl Item {
    pub fn validate(&self) -> Result<(), super::Error> {
        match self {
            Self::Text(text) => {
                if valid_text(text) {
                    Ok(())
                } else {
                    Err(super::Error::Invalid)
                }
            }
            Self::Image {
                width,
                height,
                rgba,
            } => {
                let expected = image_rgba_len(*width, *height)?;
                if rgba.len() == expected {
                    Ok(())
                } else {
                    Err(super::Error::Invalid)
                }
            }
            Self::Files(entries) => validate_files(entries),
        }
    }

    pub(super) fn encoded_len(&self) -> Result<usize, super::Error> {
        self.validate()?;
        match self {
            Self::Text(text) => {
                let length = 1usize
                    .checked_add(text.len())
                    .ok_or(super::Error::Invalid)?;
                if length > MAX_ITEM_BYTES {
                    return Err(super::Error::Invalid);
                }
                Ok(length)
            }
            Self::Image { rgba, .. } => {
                let length = IMAGE_PREFIX_BYTES
                    .checked_add(rgba.len())
                    .ok_or(super::Error::Invalid)?;
                if length > MAX_ITEM_BYTES {
                    return Err(super::Error::Invalid);
                }
                Ok(length)
            }
            Self::Files(entries) => {
                let _ = u16::try_from(entries.len()).map_err(|_| super::Error::Invalid)?;
                let mut length = 3usize;
                for entry in entries {
                    if u16::try_from(entry.name.len()).is_err() {
                        return Err(super::Error::Invalid);
                    }
                    length = length
                        .checked_add(FILE_ENTRY_FIXED_BYTES)
                        .and_then(|n| n.checked_add(entry.name.len()))
                        .ok_or(super::Error::Invalid)?;
                    if length > MAX_ITEM_BYTES {
                        return Err(super::Error::Invalid);
                    }
                }
                Ok(length)
            }
        }
    }

    pub(super) fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Self::Text(text) => {
                out.push(ITEM_KIND_TEXT);
                out.extend_from_slice(text.as_bytes());
            }
            Self::Image {
                width,
                height,
                rgba,
            } => {
                out.push(ITEM_KIND_IMAGE);
                out.extend_from_slice(&width.to_le_bytes());
                out.extend_from_slice(&height.to_le_bytes());
                out.extend_from_slice(rgba);
            }
            Self::Files(entries) => {
                let count = entries.len() as u16;
                out.push(ITEM_KIND_FILES);
                out.extend_from_slice(&count.to_le_bytes());
                for entry in entries {
                    out.extend_from_slice(&entry.share.to_le_bytes());
                    out.extend_from_slice(&entry.source.to_le_bytes());
                    out.extend_from_slice(&entry.version.to_le_bytes());
                    out.extend_from_slice(&entry.size.to_le_bytes());
                    out.extend_from_slice(&entry.sha256);
                    let name_len = entry.name.len() as u16;
                    out.extend_from_slice(&name_len.to_le_bytes());
                    out.extend_from_slice(entry.name.as_bytes());
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn encode(&self) -> Result<Zeroizing<Vec<u8>>, super::Error> {
        let length = self.encoded_len()?;
        let mut out = Zeroizing::new(Vec::with_capacity(length));
        self.encode_into(&mut out);
        Ok(out)
    }

    pub(super) fn decode_owned(bytes: Zeroizing<Vec<u8>>) -> Result<Self, super::Error> {
        if bytes.is_empty() || bytes.len() > MAX_ITEM_BYTES {
            return Err(super::Error::Invalid);
        }
        match bytes[0] {
            ITEM_KIND_TEXT => decode_text_owned(bytes),
            ITEM_KIND_IMAGE => decode_image_owned(bytes),
            ITEM_KIND_FILES => decode_files(&bytes),
            _ => Err(super::Error::Invalid),
        }
    }

    #[cfg(test)]
    pub(super) fn decode(bytes: &[u8]) -> Result<Self, super::Error> {
        if bytes.is_empty() || bytes.len() > MAX_ITEM_BYTES {
            return Err(super::Error::Invalid);
        }
        match bytes[0] {
            ITEM_KIND_TEXT => decode_text(&bytes[1..]),
            ITEM_KIND_IMAGE => decode_image(bytes),
            ITEM_KIND_FILES => decode_files(bytes),
            _ => Err(super::Error::Invalid),
        }
    }
}

impl Drop for Item {
    fn drop(&mut self) {
        match self {
            Self::Text(text) => text.zeroize(),
            Self::Image { rgba, .. } => rgba.zeroize(),
            Self::Files(_) => {}
        }
    }
}

impl fmt::Debug for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Item")
    }
}

impl Drop for FileEntry {
    fn drop(&mut self) {
        self.name.zeroize();
        self.sha256.zeroize();
    }
}

impl fmt::Debug for FileEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FileEntry")
    }
}

fn valid_text(text: &str) -> bool {
    if text.is_empty() || text.as_bytes().contains(&0) {
        return false;
    }
    // Each UTF-8 codepoint encodes to at most as many UTF-16 units as UTF-8 bytes
    // (1->1, 2->1, 3->1, 4->2) and at least ceil(len / 3) UTF-16 units.
    let len = text.len();
    if len <= MAX_TEXT_UTF16_UNITS {
        return true;
    }
    if len > MAX_TEXT_UTF16_UNITS * 3 {
        return false;
    }
    text.encode_utf16().count() <= MAX_TEXT_UTF16_UNITS
}

fn image_rgba_len(width: u32, height: u32) -> Result<usize, super::Error> {
    if width == 0 || height == 0 || width > MAX_IMAGE_SIDE || height > MAX_IMAGE_SIDE {
        return Err(super::Error::Invalid);
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(super::Error::Invalid)?;
    let bytes = pixels.checked_mul(4).ok_or(super::Error::Invalid)?;
    if bytes == 0 || bytes > MAX_IMAGE_RGBA_BYTES as u64 {
        return Err(super::Error::Invalid);
    }
    usize::try_from(bytes).map_err(|_| super::Error::Invalid)
}

fn validate_files(entries: &[FileEntry]) -> Result<(), super::Error> {
    if entries.is_empty() || entries.len() > MAX_FILES {
        return Err(super::Error::Invalid);
    }
    let mut ids = HashSet::with_capacity(entries.len());
    let mut folded = Vec::with_capacity(entries.len());
    let mut total = 0u64;
    for entry in entries {
        if entry.share == 0 || entry.source == 0 || entry.version == 0 {
            return Err(super::Error::Invalid);
        }
        if !valid_file_name(&entry.name) {
            return Err(super::Error::Invalid);
        }
        if !ids.insert((entry.share, entry.source)) {
            return Err(super::Error::Invalid);
        }
        total = total.checked_add(entry.size).ok_or(super::Error::Invalid)?;
        // Keep the original display names, but reject ambiguous targets on
        // either case mapping. The small bounded set owns only wiped copies.
        let lower = Zeroizing::new(entry.name.to_lowercase());
        let upper = Zeroizing::new(entry.name.to_uppercase());
        if folded.iter().any(|(l, u)| l == &lower || u == &upper) {
            return Err(super::Error::Invalid);
        }
        folded.push((lower, upper));
    }
    Ok(())
}

fn valid_file_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.encode_utf16().count() > MAX_FILE_NAME_UTF16 {
        return false;
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return false;
    }
    if name.chars().any(|c| {
        is_forbidden_name_char(c)
            || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
    }) {
        return false;
    }
    !is_reserved_device(name)
}

fn is_forbidden_name_char(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0001}'..='\u{E007F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

fn is_reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    let stem = stem.trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered_device(&upper, "COM")
        || numbered_device(&upper, "LPT")
}

fn numbered_device(upper: &str, prefix: &str) -> bool {
    matches!(
        upper.strip_prefix(prefix),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

#[cfg(test)]
fn decode_text(bytes: &[u8]) -> Result<Item, super::Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| super::Error::Invalid)?;
    if !valid_text(text) {
        return Err(super::Error::Invalid);
    }
    Ok(Item::Text(text.to_owned()))
}

fn decode_text_owned(mut bytes: Zeroizing<Vec<u8>>) -> Result<Item, super::Error> {
    let len = bytes.len() - 1;
    if len == 0 {
        return Err(super::Error::Invalid);
    }
    bytes.copy_within(1.., 0);
    bytes[len] = 0;
    bytes.truncate(len);
    let raw = std::mem::take(&mut *bytes);
    match String::from_utf8(raw) {
        Ok(mut text) => {
            if !valid_text(&text) {
                text.zeroize();
                return Err(super::Error::Invalid);
            }
            Ok(Item::Text(text))
        }
        Err(err) => {
            let mut invalid = err.into_bytes();
            invalid.zeroize();
            Err(super::Error::Invalid)
        }
    }
}

#[cfg(test)]
fn decode_image(bytes: &[u8]) -> Result<Item, super::Error> {
    if bytes.len() < IMAGE_PREFIX_BYTES {
        return Err(super::Error::Invalid);
    }
    let width = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let height = u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
    let rgba_len = image_rgba_len(width, height)?;
    let total = IMAGE_PREFIX_BYTES
        .checked_add(rgba_len)
        .ok_or(super::Error::Invalid)?;
    if total != bytes.len() || total > MAX_ITEM_BYTES {
        return Err(super::Error::Invalid);
    }
    Ok(Item::Image {
        width,
        height,
        rgba: bytes[IMAGE_PREFIX_BYTES..].to_vec(),
    })
}

fn decode_image_owned(mut bytes: Zeroizing<Vec<u8>>) -> Result<Item, super::Error> {
    if bytes.len() < IMAGE_PREFIX_BYTES {
        return Err(super::Error::Invalid);
    }
    let width = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let height = u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
    let rgba_len = image_rgba_len(width, height)?;
    let total = IMAGE_PREFIX_BYTES
        .checked_add(rgba_len)
        .ok_or(super::Error::Invalid)?;
    if total != bytes.len() || total > MAX_ITEM_BYTES {
        return Err(super::Error::Invalid);
    }
    bytes.copy_within(IMAGE_PREFIX_BYTES.., 0);
    bytes[rgba_len..].zeroize();
    bytes.truncate(rgba_len);
    let rgba = std::mem::take(&mut *bytes);
    Ok(Item::Image {
        width,
        height,
        rgba,
    })
}

fn decode_files(bytes: &[u8]) -> Result<Item, super::Error> {
    if bytes.len() < 3 {
        return Err(super::Error::Invalid);
    }
    let count = usize::from(u16::from_le_bytes([bytes[1], bytes[2]]));
    if !(1..=MAX_FILES).contains(&count) {
        return Err(super::Error::Invalid);
    }
    let mut entries = Vec::with_capacity(count);
    let mut cursor = 3usize;
    for _ in 0..count {
        let share = take_u64(bytes, &mut cursor)?;
        let source = take_u64(bytes, &mut cursor)?;
        let version = take_u64(bytes, &mut cursor)?;
        let size = take_u64(bytes, &mut cursor)?;
        let sha256: [u8; 32] = take(bytes, &mut cursor, 32)?
            .try_into()
            .map_err(|_| super::Error::Invalid)?;
        let name_len = usize::from(take_u16(bytes, &mut cursor)?);
        let raw_name = take(bytes, &mut cursor, name_len)?;
        let name = std::str::from_utf8(raw_name).map_err(|_| super::Error::Invalid)?;
        if name_len > MAX_FILE_NAME_UTF16 * 3 {
            return Err(super::Error::Invalid);
        }
        entries.push(FileEntry {
            share,
            source,
            version,
            size,
            sha256,
            name: name.to_owned(),
        });
    }
    if cursor != bytes.len() {
        return Err(super::Error::Invalid);
    }
    validate_files(&entries)?;
    Ok(Item::Files(entries))
}

fn take<'a>(bytes: &'a [u8], cursor: &mut usize, length: usize) -> Result<&'a [u8], super::Error> {
    let end = (*cursor).checked_add(length).ok_or(super::Error::Invalid)?;
    let slice = bytes.get(*cursor..end).ok_or(super::Error::Invalid)?;
    *cursor = end;
    Ok(slice)
}

fn take_u16(bytes: &[u8], cursor: &mut usize) -> Result<u16, super::Error> {
    let raw: [u8; 2] = take(bytes, cursor, 2)?
        .try_into()
        .map_err(|_| super::Error::Invalid)?;
    Ok(u16::from_le_bytes(raw))
}

fn take_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, super::Error> {
    let raw: [u8; 8] = take(bytes, cursor, 8)?
        .try_into()
        .map_err(|_| super::Error::Invalid)?;
    Ok(u64::from_le_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_ok(item: &Item) -> Vec<u8> {
        match item.encode() {
            Ok(bytes) => bytes.as_slice().to_vec(),
            Err(_) => panic!("encode should succeed"),
        }
    }

    fn decode_ok(bytes: &[u8]) -> Item {
        match Item::decode(bytes) {
            Ok(item) => item,
            Err(_) => panic!("decode should succeed"),
        }
    }

    fn validate_invalid(item: &Item) -> bool {
        matches!(item.validate(), Err(super::super::Error::Invalid))
    }

    fn encode_invalid(item: &Item) -> bool {
        matches!(item.encode(), Err(super::super::Error::Invalid))
    }

    fn decode_invalid(bytes: &[u8]) -> bool {
        matches!(Item::decode(bytes), Err(super::super::Error::Invalid))
    }

    fn raw_files(entries: &[FileEntry]) -> Vec<u8> {
        let mut out = vec![ITEM_KIND_FILES];
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for entry in entries {
            out.extend_from_slice(&entry.share.to_le_bytes());
            out.extend_from_slice(&entry.source.to_le_bytes());
            out.extend_from_slice(&entry.version.to_le_bytes());
            out.extend_from_slice(&entry.size.to_le_bytes());
            out.extend_from_slice(&entry.sha256);
            out.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            out.extend_from_slice(entry.name.as_bytes());
        }
        out
    }

    fn entry(share: u64, source: u64, version: u64, name: &str) -> FileEntry {
        FileEntry {
            share,
            source,
            version,
            size: 0,
            sha256: [0xA5; 32],
            name: name.to_owned(),
        }
    }

    #[test]
    fn exact_body_layouts_and_roundtrips() {
        assert_eq!(MAX_ITEM_BYTES, 33_554_441);

        let text = Item::Text("hi".to_owned());
        assert_eq!(encode_ok(&text), b"\x01hi".to_vec());
        assert_eq!(decode_ok(&encode_ok(&text)), text);

        let image = Item::Image {
            width: 2,
            height: 1,
            rgba: vec![9, 8, 7, 6, 5, 4, 3, 2],
        };
        assert_eq!(
            encode_ok(&image),
            vec![2, 2, 0, 0, 0, 1, 0, 0, 0, 9, 8, 7, 6, 5, 4, 3, 2]
        );
        assert_eq!(decode_ok(&encode_ok(&image)), image);

        let file = entry(1, 2, 3, "a.txt");
        let files = Item::Files(vec![file]);
        let mut expected = vec![3, 1, 0];
        expected.extend_from_slice(&1u64.to_le_bytes());
        expected.extend_from_slice(&2u64.to_le_bytes());
        expected.extend_from_slice(&3u64.to_le_bytes());
        expected.extend_from_slice(&0u64.to_le_bytes());
        expected.extend_from_slice(&[0xA5; 32]);
        expected.extend_from_slice(&5u16.to_le_bytes());
        expected.extend_from_slice(b"a.txt");
        assert_eq!(encode_ok(&files), expected);
        assert_eq!(decode_ok(&encode_ok(&files)), files);
    }

    #[test]
    fn text_bounds_and_canonical_rejection() {
        let max_units = MAX_TEXT_UTF16_BYTES / 2 - 1;
        let at_limit = Item::Text("a".repeat(max_units));
        assert!(at_limit.validate().is_ok());
        assert_eq!(decode_ok(&encode_ok(&at_limit)), at_limit);

        let over_limit = Item::Text("a".repeat(max_units + 1));
        assert!(validate_invalid(&over_limit));
        assert!(encode_invalid(&over_limit));
        assert!(validate_invalid(&Item::Text(String::new())));
        assert!(validate_invalid(&Item::Text("a\0b".to_owned())));

        assert!(decode_invalid(&[]));
        assert!(decode_invalid(&[ITEM_KIND_TEXT]));
        assert!(decode_invalid(&[ITEM_KIND_TEXT, 0xff]));
        assert!(decode_invalid(&[ITEM_KIND_TEXT, b'a', 0]));
        assert!(decode_invalid(&[9, b'a']));
    }

    #[test]
    fn image_bounds_and_canonical_rejection() {
        let one = Item::Image {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 4],
        };
        let bytes = encode_ok(&one);
        assert!(decode_invalid(&bytes[..bytes.len() - 1]));
        let mut trailing = bytes;
        trailing.push(0);
        assert!(decode_invalid(&trailing));

        for image in [
            Item::Image {
                width: 0,
                height: 1,
                rgba: Vec::new(),
            },
            Item::Image {
                width: 1,
                height: 0,
                rgba: Vec::new(),
            },
            Item::Image {
                width: MAX_IMAGE_SIDE + 1,
                height: 1,
                rgba: Vec::new(),
            },
            Item::Image {
                width: 16_384,
                height: 513,
                rgba: Vec::new(),
            },
            Item::Image {
                width: 1,
                height: 1,
                rgba: vec![0; 3],
            },
        ] {
            assert!(validate_invalid(&image));
            assert!(encode_invalid(&image));
        }

        // Large declared dimensions fail before any pixel allocation.
        assert!(decode_invalid(&[2, 0, 0x40, 0, 0, 0, 0x40, 0, 0]));
        assert!(decode_invalid(&[2, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]));
        assert!(decode_invalid(&[2, 1, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3]));
    }

    #[test]
    fn files_roundtrip_zero_size_and_count_bounds() {
        let files = Item::Files(vec![
            entry(1, 2, 3, "empty.bin"),
            FileEntry {
                share: 1,
                source: 3,
                version: 4,
                size: 123_456_789,
                sha256: [7; 32],
                name: "Report.TXT".to_owned(),
            },
            entry(2, 2, 9, "Ünïcode 名前.txt"),
        ]);
        assert!(files.validate().is_ok());
        assert_eq!(decode_ok(&encode_ok(&files)), files);

        assert!(validate_invalid(&Item::Files(Vec::new())));
        assert!(encode_invalid(&Item::Files(Vec::new())));
        assert!(decode_invalid(&[ITEM_KIND_FILES, 0, 0]));

        let max_entries = (0..MAX_FILES as u64)
            .map(|i| entry(1, i + 1, 1, &format!("f{i}.txt")))
            .collect::<Vec<_>>();
        let max_item = Item::Files(max_entries);
        assert!(max_item.validate().is_ok());
        assert_eq!(decode_ok(&encode_ok(&max_item)), max_item);

        let too_many = (0..=MAX_FILES as u64)
            .map(|i| entry(1, i + 1, 1, &format!("f{i}.txt")))
            .collect::<Vec<_>>();
        let too_many = Item::Files(too_many);
        assert!(validate_invalid(&too_many));
        assert!(encode_invalid(&too_many));
        assert!(decode_invalid(&[ITEM_KIND_FILES, 129, 0]));
    }

    #[test]
    fn file_ids_and_names_are_validated() {
        for bad in [
            entry(0, 1, 1, "a.txt"),
            entry(1, 0, 1, "a.txt"),
            entry(1, 1, 0, "a.txt"),
        ] {
            let item = Item::Files(vec![bad]);
            assert!(validate_invalid(&item));
            assert!(encode_invalid(&item));
        }

        let mut too_big = entry(1, 1, 1, "first");
        too_big.size = u64::MAX;
        let mut more = entry(1, 2, 1, "second");
        more.size = 1;
        assert!(validate_invalid(&Item::Files(vec![too_big, more])));

        let duplicate_id = Item::Files(vec![entry(7, 8, 1, "a.txt"), entry(7, 8, 2, "b.txt")]);
        assert!(validate_invalid(&duplicate_id));
        assert!(encode_invalid(&duplicate_id));
        assert!(decode_invalid(&raw_files(&[
            entry(7, 8, 1, "a.txt"),
            entry(7, 8, 2, "b.txt"),
        ])));

        for (first, second) in [("Report.txt", "report.TXT"), ("Ä.txt", "ä.TXT")] {
            let item = Item::Files(vec![entry(1, 1, 1, first), entry(1, 2, 1, second)]);
            assert!(validate_invalid(&item), "{first:?}/{second:?}");
            assert!(encode_invalid(&item));
            assert!(decode_invalid(&raw_files(&[
                entry(1, 1, 1, first),
                entry(1, 2, 1, second),
            ])));
        }

        let bad_names = [
            "LPT¹.txt",
            "com²",
            "COM³.log",
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "a:b",
            "CON",
            "con.txt",
            "NUL.tar.gz",
            "PRN",
            "AUX",
            "COM1",
            "com9.log",
            "LPT1",
            "LPT9",
            "CONIN$",
            "CONOUT$",
            "a\nb",
            "a\0b",
            "a\u{202E}b",
            "a\u{200B}b",
            "a\u{FEFF}b",
            "trailing.",
            "trailing ",
            "<bad",
            "a?b",
            "a*b",
            "a|b",
            "a\"b",
        ];
        for bad in bad_names {
            let item = Item::Files(vec![entry(1, 1, 1, bad)]);
            assert!(validate_invalid(&item), "{bad:?}");
            assert!(encode_invalid(&item), "{bad:?}");
            assert!(
                decode_invalid(&raw_files(&[entry(1, 1, 1, bad)])),
                "{bad:?}"
            );
        }
        let too_long = "a".repeat(MAX_FILE_NAME_UTF16 + 1);
        let item = Item::Files(vec![entry(1, 1, 1, &too_long)]);
        assert!(validate_invalid(&item));

        let safe_names = [
            Item::Files(vec![entry(1, 1, 1, "CONSOLE.txt")]),
            Item::Files(vec![entry(1, 1, 1, "COM10.txt")]),
            Item::Files(vec![entry(1, 1, 1, ".hidden")]),
        ];
        for item in safe_names {
            assert!(item.validate().is_ok());
        }
    }

    #[test]
    fn files_decode_rejects_truncation_trailing_and_bad_utf8() {
        let bytes = encode_ok(&Item::Files(vec![entry(1, 2, 3, "a.txt")]));
        assert!(decode_invalid(&[ITEM_KIND_FILES, 1]));
        assert!(decode_invalid(&bytes[..bytes.len() - 1]));
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(decode_invalid(&trailing));

        let mut bad_utf8 = bytes.clone();
        *bad_utf8.last_mut().unwrap() = 0xff;
        assert!(decode_invalid(&bad_utf8));

        let mut bad_len = bytes;
        bad_len[67..69].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(decode_invalid(&bad_len));
    }

    #[test]
    fn debug_redacts_payload_and_metadata() {
        let text = Item::Text("very-secret-text".to_owned());
        let debug = format!("{text:?}");
        assert_eq!(debug, "Item");
        assert!(!debug.contains("secret"));

        let image = Item::Image {
            width: 0x1234_5678,
            height: 2,
            rgba: vec![0xAA, 0xBB],
        };
        let debug = format!("{image:?}");
        assert_eq!(debug, "Item");
        assert!(!debug.contains("1234"));

        let file = entry(0xDEAD_BEEF, 1, 2, "secret.txt");
        let debug_entry = format!("{file:?}");
        assert_eq!(debug_entry, "FileEntry");
        assert!(!debug_entry.contains("secret"));
        assert!(!debug_entry.contains("DEAD"));

        let files = Item::Files(vec![file]);
        let debug = format!("{files:?}");
        assert_eq!(debug, "Item");
        assert!(!debug.contains("secret"));
    }
}
