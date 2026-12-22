//! Text input context: the host tells the client when a text field on the PC gains or loses
//! focus, so the client can raise its own keyboard with the right layout (control message
//! 0x553B).
//!
//! The client asks with a [`TextInputRequest`]; the host then sends a [`TextInputNotice`] on
//! every raise, lower or change of the focused field, numbered by `serial`, and the client
//! keeps only the newest ([`is_newer`]). Typed text still goes back as stock UTF-8 text
//! input. Surrounding text is sent only when the client asked, the host allows it, and the
//! field is not sensitive.
//!
//! Request, little-endian: version u8, flags u8 (bit 0 notices, bit 1 surrounding text, bit 2
//! element ids, bit 3 field bounding rect), max_text u16 (0-4096 bytes). Notice: version u8,
//! kind u8, input_type u8, flags u8, serial u32, selection_start u16, selection_end u16 (UTF-16
//! code units, 0xFFFF unknown), text_len u16, reserved u16, then the UTF-8 text. From version 2
//! (`TextInputVersion` 2, only to a client that set bit 2) a u32 element id follows the text: the
//! same for one focused element as long as it lives, another for another element. From version 3
//! (`TextInputVersion` 3, only to a client that set bit 3) four u16 normalized stream coordinates
//! (`left`, `top`, `right`, `bottom` in `0..=65535`) follow the u32 element id. An older host
//! ignores bits it does not know and an older client ignores bytes past the fields it reads.

use alloc::string::String;
use alloc::vec::Vec;

/// Control-stream message type of both directions.
pub const TEXT_INPUT_MESSAGE_TYPE: u16 = 0x553B;
/// Encoded size of a [`TextInputRequest`].
pub const TEXT_INPUT_REQUEST_BYTES: usize = 4;
/// Size of a [`TextInputNotice`] before its text.
pub const TEXT_INPUT_NOTICE_HEADER_BYTES: usize = 16;
/// Most surrounding text a client may ask for, in bytes.
pub const MAX_TEXT_BYTES: u16 = 4096;
/// A selection end the host does not know.
pub const SELECTION_UNKNOWN: u16 = 0xFFFF;
/// Serverinfo element: the host sends notices.
pub const SERVERINFO_FIELD: &str = "TextInputVersion";
/// The [`SERVERINFO_FIELD`] value of a host that supports element ids (v2) and normalized field
/// bounding rectangles (v3) on request; 1 sends neither, 2 sends element ids only.
pub const SERVERINFO_VERSION: u8 = 3;

const VERSION: u8 = 1;
/// The notice version that carries an element id.
const ELEMENT_VERSION: u8 = 2;
/// The notice version that carries an element id and normalized field bounding rectangle.
const FIELD_RECT_VERSION: u8 = 3;
/// Bytes of the element id after a version 2 notice's text.
const ELEMENT_BYTES: usize = 4;
/// Bytes of the normalized field rectangle (`left, top, right, bottom` as four `u16`s).
const FIELD_RECT_BYTES: usize = 8;

/// Normalized bounding rectangle of the focused text field within the streamed display, where
/// `0` is the left/top edge and [`FieldRect::MAX`] (`65535`) is the right/bottom edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldRect {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}

impl FieldRect {
    /// Coordinate value representing 1.0 (right or bottom edge of the streamed display).
    pub const MAX: u16 = u16::MAX;

    /// Whether the rectangle has positive width and height (`left < right && top < bottom`).
    pub fn is_valid(self) -> bool {
        self.left < self.right && self.top < self.bottom
    }

    /// Bottom edge as a fraction of the streamed display's height in `(0.0, 1.0]`.
    pub fn bottom_fraction(self) -> f32 {
        f32::from(self.bottom) / f32::from(Self::MAX)
    }
}

/// Client to host: start or stop notices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextInputRequest {
    /// Send raise and lower notices; false stops them.
    pub notices: bool,
    /// The client wants the field's surrounding text.
    pub surrounding_text: bool,
    /// The client reads version 2 notices, with the focused element's id.
    pub element_ids: bool,
    /// The client reads version 3 notices, with the focused field's normalized bounding rect.
    pub field_rect: bool,
    /// Most text per notice, in bytes; the host cuts at a UTF-8 boundary.
    pub max_text: u16,
}

impl TextInputRequest {
    const NOTICES: u8 = 1;
    const SURROUNDING_TEXT: u8 = 2;
    const ELEMENT_IDS: u8 = 4;
    const FIELD_RECT: u8 = 8;

    pub fn encode(&self) -> [u8; TEXT_INPUT_REQUEST_BYTES] {
        let flags = [
            (self.notices, Self::NOTICES),
            (self.surrounding_text, Self::SURROUNDING_TEXT),
            (self.element_ids, Self::ELEMENT_IDS),
            (self.field_rect, Self::FIELD_RECT),
        ]
        .iter()
        .filter(|(set, _)| *set)
        .fold(0, |flags, (_, bit)| flags | bit);
        let max = self.max_text.to_le_bytes();
        [VERSION, flags, max[0], max[1]]
    }

    /// Parses a request; version 0 and more than 4096 bytes of text reject it.
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < TEXT_INPUT_REQUEST_BYTES || data[0] == 0 {
            return None;
        }
        let max_text = u16::from_le_bytes([data[2], data[3]]);
        (max_text <= MAX_TEXT_BYTES).then_some(Self {
            notices: data[1] & Self::NOTICES != 0,
            surrounding_text: data[1] & Self::SURROUNDING_TEXT != 0,
            element_ids: data[1] & Self::ELEMENT_IDS != 0,
            field_rect: data[1] & Self::FIELD_RECT != 0,
            max_text,
        })
    }
}

/// What happened to the focused field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// No text field has focus; hide the keyboard.
    Lower,
    /// A text field gained focus; show the keyboard.
    Raise,
    /// The raised field's context changed.
    Update,
}

impl NoticeKind {
    fn wire(self) -> u8 {
        match self {
            Self::Lower => 0,
            Self::Raise => 1,
            Self::Update => 2,
        }
    }

    fn from_wire(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Lower),
            1 => Some(Self::Raise),
            2 => Some(Self::Update),
            _ => None,
        }
    }
}

/// The kind of text the field takes, for the keyboard's layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputType {
    Text,
    Number,
    Decimal,
    Phone,
    Email,
    Url,
    Password,
    Search,
    Multiline,
}

impl InputType {
    const ALL: [Self; 9] = [
        Self::Text,
        Self::Number,
        Self::Decimal,
        Self::Phone,
        Self::Email,
        Self::Url,
        Self::Password,
        Self::Search,
        Self::Multiline,
    ];

    fn wire(self) -> u8 {
        Self::ALL.iter().position(|&kind| kind == self).unwrap_or(0) as u8
    }

    fn from_wire(byte: u8) -> Option<Self> {
        Self::ALL.get(usize::from(byte)).copied()
    }
}

/// Host to client: the focused field's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextInputNotice {
    pub kind: NoticeKind,
    pub input_type: InputType,
    /// Never any text for this field.
    pub sensitive: bool,
    pub no_autocorrect: bool,
    pub no_autocapitalize: bool,
    /// Enter submits rather than starting a new line.
    pub enter_action: bool,
    /// One more than the previous notice's.
    pub serial: u32,
    /// UTF-16 code units into `text`, or [`SELECTION_UNKNOWN`].
    pub selection_start: u16,
    pub selection_end: u16,
    /// Surrounding text, empty unless allowed.
    pub text: String,
    /// The focused element's id, 0 when unknown: a lower, or a version 1 notice. Not 0 (without a
    /// field rect), the notice is encoded as version 2.
    pub element: u32,
    /// The focused field's normalized bounding rectangle within the streamed display (`Some`
    /// encodes as version 3, carrying both `element` and the 8-byte rectangle).
    pub rect: Option<FieldRect>,
}

impl TextInputNotice {
    const SENSITIVE: u8 = 1;
    const NO_AUTOCORRECT: u8 = 2;
    const NO_AUTOCAPITALIZE: u8 = 4;
    const ENTER_ACTION: u8 = 8;

    fn text_allowed(&self) -> bool {
        self.text.is_empty()
            || (!self.sensitive
                && self.input_type != InputType::Password
                && self.text.len() <= usize::from(MAX_TEXT_BYTES))
    }

    /// The wire form, or `None` for text in a sensitive or password field, past 4096 bytes, or an
    /// invalid (zero-area/inverted) [`FieldRect`].
    pub fn encode(&self) -> Option<Vec<u8>> {
        if !self.text_allowed() || !self.rect.is_none_or(FieldRect::is_valid) {
            return None;
        }
        let flags = [
            (self.sensitive, Self::SENSITIVE),
            (self.no_autocorrect, Self::NO_AUTOCORRECT),
            (self.no_autocapitalize, Self::NO_AUTOCAPITALIZE),
            (self.enter_action, Self::ENTER_ACTION),
        ]
        .iter()
        .filter(|(set, _)| *set)
        .fold(0, |flags, (_, bit)| flags | bit);
        let version = if self.rect.is_some() {
            FIELD_RECT_VERSION
        } else if self.element != 0 {
            ELEMENT_VERSION
        } else {
            VERSION
        };
        let extra = match version {
            FIELD_RECT_VERSION => ELEMENT_BYTES + FIELD_RECT_BYTES,
            ELEMENT_VERSION => ELEMENT_BYTES,
            _ => 0,
        };
        let mut out = Vec::with_capacity(TEXT_INPUT_NOTICE_HEADER_BYTES + self.text.len() + extra);
        out.extend_from_slice(&[version, self.kind.wire(), self.input_type.wire(), flags]);
        out.extend_from_slice(&self.serial.to_le_bytes());
        out.extend_from_slice(&self.selection_start.to_le_bytes());
        out.extend_from_slice(&self.selection_end.to_le_bytes());
        out.extend_from_slice(&(self.text.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(self.text.as_bytes());
        if version >= ELEMENT_VERSION {
            out.extend_from_slice(&self.element.to_le_bytes());
        }
        if let Some(rect) = self.rect {
            out.extend_from_slice(&rect.left.to_le_bytes());
            out.extend_from_slice(&rect.top.to_le_bytes());
            out.extend_from_slice(&rect.right.to_le_bytes());
            out.extend_from_slice(&rect.bottom.to_le_bytes());
        }
        Some(out)
    }

    /// Parses a notice. Version 0, an unknown kind or input type, text that is not UTF-8,
    /// past 4096 bytes or in a sensitive or password field, a short message, a missing element id
    /// from version 2, and a missing or invalid non-zero field rectangle from version 3 reject it.
    /// Bytes past those are ignored.
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < TEXT_INPUT_NOTICE_HEADER_BYTES || data[0] == 0 {
            return None;
        }
        let u16_at = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]);
        let text_len = usize::from(u16_at(12));
        let text_end = TEXT_INPUT_NOTICE_HEADER_BYTES + text_len;
        let text = data.get(TEXT_INPUT_NOTICE_HEADER_BYTES..text_end)?;
        let element = if data[0] >= ELEMENT_VERSION {
            let id = data.get(text_end..text_end + ELEMENT_BYTES)?;
            u32::from_le_bytes([id[0], id[1], id[2], id[3]])
        } else {
            0
        };
        let rect = if data[0] >= FIELD_RECT_VERSION {
            let rect_start = text_end + ELEMENT_BYTES;
            let raw = data.get(rect_start..rect_start + FIELD_RECT_BYTES)?;
            let rect = FieldRect {
                left: u16::from_le_bytes([raw[0], raw[1]]),
                top: u16::from_le_bytes([raw[2], raw[3]]),
                right: u16::from_le_bytes([raw[4], raw[5]]),
                bottom: u16::from_le_bytes([raw[6], raw[7]]),
            };
            if rect.left == 0 && rect.top == 0 && rect.right == 0 && rect.bottom == 0 {
                None
            } else if rect.is_valid() {
                Some(rect)
            } else {
                return None;
            }
        } else {
            None
        };
        let notice = Self {
            kind: NoticeKind::from_wire(data[1])?,
            input_type: InputType::from_wire(data[2])?,
            sensitive: data[3] & Self::SENSITIVE != 0,
            no_autocorrect: data[3] & Self::NO_AUTOCORRECT != 0,
            no_autocapitalize: data[3] & Self::NO_AUTOCAPITALIZE != 0,
            enter_action: data[3] & Self::ENTER_ACTION != 0,
            serial: u32::from_le_bytes([data[4], data[5], data[6], data[7]]),
            selection_start: u16_at(8),
            selection_end: u16_at(10),
            text: String::from_utf8(text.to_vec()).ok()?,
            element,
            rect,
        };
        notice.text_allowed().then_some(notice)
    }
}

/// Whether `serial` came after `than`, across the u32 wrap.
pub fn is_newer(serial: u32, than: u32) -> bool {
    (serial.wrapping_sub(than) as i32) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice() -> TextInputNotice {
        TextInputNotice {
            kind: NoticeKind::Raise,
            input_type: InputType::Email,
            sensitive: false,
            no_autocorrect: true,
            no_autocapitalize: true,
            enter_action: false,
            serial: 41,
            selection_start: 3,
            selection_end: 3,
            text: "zoë@".into(),
            element: 0,
            rect: None,
        }
    }

    #[test]
    fn requests_round_trip() {
        let request = TextInputRequest {
            notices: true,
            surrounding_text: true,
            element_ids: false,
            field_rect: false,
            max_text: 4096,
        };
        assert_eq!(request.encode(), [1, 3, 0x00, 0x10]);
        assert_eq!(TextInputRequest::decode(&request.encode()), Some(request));
        let ids = TextInputRequest {
            element_ids: true,
            ..request
        };
        assert_eq!(ids.encode(), [1, 7, 0x00, 0x10]);
        assert_eq!(TextInputRequest::decode(&ids.encode()), Some(ids));
        let with_rect = TextInputRequest {
            element_ids: true,
            field_rect: true,
            ..request
        };
        assert_eq!(with_rect.encode(), [1, 15, 0x00, 0x10]);
        assert_eq!(
            TextInputRequest::decode(&with_rect.encode()),
            Some(with_rect)
        );
        let stop = TextInputRequest::default();
        assert_eq!(stop.encode(), [1, 0, 0, 0]);
        assert_eq!(
            TextInputRequest::decode(&[2, 1, 0, 1, 7]),
            Some(TextInputRequest {
                notices: true,
                surrounding_text: false,
                element_ids: false,
                field_rect: false,
                max_text: 256,
            })
        );
        let too_much = TextInputRequest {
            max_text: 4097,
            ..request
        };
        assert_eq!(TextInputRequest::decode(&too_much.encode()), None);
        assert_eq!(TextInputRequest::decode(&[0, 1, 0, 0]), None);
        assert_eq!(TextInputRequest::decode(&[1, 1, 0]), None);
    }

    #[test]
    fn notices_round_trip() {
        let wire = notice().encode().unwrap();
        assert_eq!(wire.len(), TEXT_INPUT_NOTICE_HEADER_BYTES + 5);
        assert_eq!(wire[..4], [1, 1, 4, 6]);
        assert_eq!(wire[4..8], 41u32.to_le_bytes());
        assert_eq!(wire[12..16], [5, 0, 0, 0]);
        assert_eq!(TextInputNotice::decode(&wire), Some(notice()));
        // A later version: the element id and rect after the text, then bytes this one ignores.
        let sample_rect = FieldRect {
            left: 1000,
            top: 2000,
            right: 5000,
            bottom: 3000,
        };
        let mut longer = wire.clone();
        longer[0] = 4;
        longer.extend_from_slice(&7u32.to_le_bytes());
        longer.extend_from_slice(&sample_rect.left.to_le_bytes());
        longer.extend_from_slice(&sample_rect.top.to_le_bytes());
        longer.extend_from_slice(&sample_rect.right.to_le_bytes());
        longer.extend_from_slice(&sample_rect.bottom.to_le_bytes());
        longer.extend_from_slice(b"tail");
        assert_eq!(
            TextInputNotice::decode(&longer),
            Some(TextInputNotice {
                element: 7,
                rect: Some(sample_rect),
                ..notice()
            })
        );
        assert_eq!(TextInputNotice::decode(&wire[..wire.len() - 1]), None);

        for (wire, input_type) in InputType::ALL.into_iter().enumerate() {
            let notice = TextInputNotice {
                input_type,
                text: String::new(),
                ..notice()
            };
            let encoded = notice.encode().unwrap();
            assert_eq!(encoded[2], wire as u8);
            assert_eq!(TextInputNotice::decode(&encoded), Some(notice));
        }
        let lower = TextInputNotice {
            kind: NoticeKind::Lower,
            sensitive: true,
            enter_action: true,
            selection_start: SELECTION_UNKNOWN,
            selection_end: SELECTION_UNKNOWN,
            text: String::new(),
            ..notice()
        };
        let encoded = lower.encode().unwrap();
        assert_eq!(encoded[1], 0);
        assert_eq!(encoded[3], 1 | 2 | 4 | 8);
        assert_eq!(TextInputNotice::decode(&encoded), Some(lower));
    }

    /// A notice with an element id is version 2 with the id after the text; one without is
    /// byte for byte version 1, which older clients read, and they skip the id of a version 2.
    #[test]
    fn element_ids_follow_the_text_from_version_2() {
        let v1 = notice().encode().unwrap();
        assert_eq!(v1[0], 1);
        assert_eq!(v1.len(), TEXT_INPUT_NOTICE_HEADER_BYTES + 5);
        let with_id = TextInputNotice {
            element: 0xA1B2_C3D4,
            ..notice()
        };
        let v2 = with_id.encode().unwrap();
        assert_eq!(v2[0], 2);
        assert_eq!(v2[1..v1.len()], v1[1..]);
        assert_eq!(v2[v1.len()..], [0xD4, 0xC3, 0xB2, 0xA1]);
        assert_eq!(TextInputNotice::decode(&v2), Some(with_id.clone()));
        // A version 1 reader: the same header and text, the id ignored as trailing bytes.
        let mut as_v1 = v2.clone();
        as_v1[0] = 1;
        assert_eq!(TextInputNotice::decode(&as_v1), Some(notice()));
        // Version 2 without its id is short.
        assert_eq!(TextInputNotice::decode(&v2[..v2.len() - 1]), None);
        let mut no_id = v1.clone();
        no_id[0] = 2;
        assert_eq!(TextInputNotice::decode(&no_id), None);
        // A lower has no element and stays version 1.
        let lower = TextInputNotice {
            kind: NoticeKind::Lower,
            text: String::new(),
            ..notice()
        };
        assert_eq!(lower.encode().unwrap()[0], 1);
    }

    /// A notice carrying a field bounding rectangle encodes as version 3 with the 8-byte
    /// rectangle after the 4-byte element id; version 1 and 2 readers still parse the prefix
    /// cleanly and reject truncated or inverted version 3 payloads.
    #[test]
    fn field_rect_follows_element_id_from_version_3() {
        let rect = FieldRect {
            left: 6554,
            top: 32768,
            right: 58982,
            bottom: 39321,
        };
        let with_rect = TextInputNotice {
            element: 0x0102_0304,
            rect: Some(rect),
            ..notice()
        };
        let v3 = with_rect.encode().unwrap();
        assert_eq!(v3[0], 3);
        assert_eq!(v3.len(), TEXT_INPUT_NOTICE_HEADER_BYTES + 5 + 4 + 8);
        assert_eq!(TextInputNotice::decode(&v3), Some(with_rect));

        // Version 3 with element = 0 (client asked for rect without element_ids) still works.
        let rect_only = TextInputNotice {
            element: 0,
            rect: Some(rect),
            ..notice()
        };
        let v3_no_id = rect_only.encode().unwrap();
        assert_eq!(v3_no_id[0], 3);
        assert_eq!(TextInputNotice::decode(&v3_no_id), Some(rect_only));

        // Truncated v3 payload is rejected.
        assert_eq!(TextInputNotice::decode(&v3[..v3.len() - 1]), None);

        // Inverted or zero-area rect is rejected on both encode and decode.
        for bad in [
            FieldRect {
                left: 100,
                top: 100,
                right: 100,
                bottom: 200,
            },
            FieldRect {
                left: 200,
                top: 100,
                right: 100,
                bottom: 200,
            },
            FieldRect {
                left: 100,
                top: 200,
                right: 200,
                bottom: 100,
            },
        ] {
            assert_eq!(
                TextInputNotice {
                    rect: Some(bad),
                    ..notice()
                }
                .encode(),
                None
            );
            let mut mutated = v3.clone();
            let at = TEXT_INPUT_NOTICE_HEADER_BYTES + 5 + 4;
            mutated[at..at + 2].copy_from_slice(&bad.left.to_le_bytes());
            mutated[at + 2..at + 4].copy_from_slice(&bad.top.to_le_bytes());
            mutated[at + 4..at + 6].copy_from_slice(&bad.right.to_le_bytes());
            mutated[at + 6..at + 8].copy_from_slice(&bad.bottom.to_le_bytes());
            assert_eq!(TextInputNotice::decode(&mutated), None);
        }

        // All-zero rect bytes in a v3 payload decode as `rect: None`.
        let mut zero_rect = v3.clone();
        let at = TEXT_INPUT_NOTICE_HEADER_BYTES + 5 + 4;
        zero_rect[at..at + 8].fill(0);
        assert_eq!(
            TextInputNotice::decode(&zero_rect),
            Some(TextInputNotice {
                element: 0x0102_0304,
                rect: None,
                ..notice()
            })
        );
    }

    #[test]
    fn private_or_bad_notices_are_refused() {
        let password = TextInputNotice {
            input_type: InputType::Password,
            ..notice()
        };
        let sensitive = TextInputNotice {
            sensitive: true,
            ..notice()
        };
        let long = TextInputNotice {
            text: "a".repeat(4097),
            input_type: InputType::Multiline,
            ..notice()
        };
        for refused in [&password, &sensitive, &long] {
            assert_eq!(refused.encode(), None, "{:?}", refused.input_type);
        }
        assert!(
            TextInputNotice {
                text: "a".repeat(4096),
                ..notice()
            }
            .encode()
            .is_some()
        );
        // The same refusals on the way in.
        let wire = notice().encode().unwrap();
        let patched = |at: usize, byte: u8| {
            let mut wire = wire.clone();
            wire[at] = byte;
            TextInputNotice::decode(&wire)
        };
        assert_eq!(patched(2, 6), None, "password with text");
        assert_eq!(patched(3, 1), None, "sensitive with text");
        assert_eq!(patched(0, 0), None, "version 0");
        assert_eq!(patched(1, 3), None, "unknown kind");
        assert_eq!(patched(2, 9), None, "unknown input type");
        assert_eq!(patched(16 + 2, 0xFF), None, "not UTF-8");
        let mut huge = vec_of(TEXT_INPUT_NOTICE_HEADER_BYTES + 4097);
        huge[..16].copy_from_slice(&wire[..16]);
        huge[12..14].copy_from_slice(&4097u16.to_le_bytes());
        assert_eq!(TextInputNotice::decode(&huge), None, "past 4096 bytes");
    }

    fn vec_of(len: usize) -> Vec<u8> {
        alloc::vec![b'a'; len]
    }

    #[test]
    fn newer_serials_win_across_the_wrap() {
        assert!(is_newer(2, 1));
        assert!(!is_newer(1, 1));
        assert!(!is_newer(1, 2));
        assert!(is_newer(0, u32::MAX));
        assert!(is_newer(5, u32::MAX - 5));
        assert!(!is_newer(u32::MAX, 0));
    }
}
