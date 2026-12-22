//! Studio-grade Obsidian Ruby On-Screen PC Virtual Keyboard overlay (Esc, F1–F12, Tab,
//! sticky & double-tap-locked Shift/Ctrl/Win/Alt modifiers, Arrows, Del/Home/End/PgUp/PgDn,
//! Full & Compact layouts, and full gamepad + mouse/touch navigation).
//!
//! Draws on an opaque/high-contrast Smoked Obsidian / Alabaster Mineral surface with zero
//! backdrop blur so stream frames never incur compositor overhead. Gamepad button legends
//! appear strictly when a controller is the active input source (never for mouse or touch).

use egui::{
    Align2, Color32, Context, CornerRadius, Id, Order, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2, pos2, vec2,
};

use crate::glyphs::{Face, Style};
use crate::strings::{en, tr};
use crate::theme::{Look, obsidian_ruby as ob, regular, semibold, text};

/// Windows virtual-key + Moonlight modifier event emitted by the On-Screen PC Keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcKeyEvent {
    pub vk: u16,
    pub down: bool,
    pub modifiers: u8,
    pub flags: u8,
}

pub const MOD_SHIFT: u8 = 0x01;
pub const MOD_CTRL: u8 = 0x02;
pub const MOD_ALT: u8 = 0x04;
pub const MOD_META: u8 = 0x08;
pub const MOD_EXTENDED: u8 = 0x10;

pub const VK_BACKSPACE: u16 = 0x08;
pub const VK_ENTER: u16 = 0x0D;
pub const VK_SPACE: u16 = 0x20;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_LCTRL: u16 = 0xA2;
pub const VK_LALT: u16 = 0xA4;

/// Sticky one-shot / double-tap-locked modifier state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModifierState {
    #[default]
    Off,
    /// Latched for the next non-modifier key tap, then released automatically.
    Sticky,
    /// Locked across multiple taps until tapped again or released on close.
    Locked,
}

impl ModifierState {
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub const fn is_locked(self) -> bool {
        matches!(self, Self::Locked)
    }
}

/// Virtual keyboard layout density/layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PcKeyboardLayout {
    /// Complete 6-row PC keyboard: Esc, F1–F12, Del, number row, QWERTY, nav & arrows.
    #[default]
    Full,
    /// Large-key 4-row typing board for fast couch/handheld text entry.
    Compact,
}

impl PcKeyboardLayout {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Full => Self::Compact,
            Self::Compact => Self::Full,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Full => tr("Standard"),
            Self::Compact => tr("Compact"),
        }
    }

    fn rows(self) -> &'static [&'static [KeyDef]] {
        match self {
            Self::Full => FULL_ROWS,
            Self::Compact => COMPACT_ROWS,
        }
    }

    fn default_focus(self) -> (usize, usize) {
        match self {
            Self::Full => (3, 5),    // 'G' on home row
            Self::Compact => (2, 4), // 'G' on home row
        }
    }
}

/// Gamepad action routed into the On-Screen PC Keyboard while it is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcGamepadAction {
    Up,
    Down,
    Left,
    Right,
    /// Confirm button (South on Xbox/PS, East when Nintendo layout is swapped): presses focused key.
    PressFocused,
    /// Back button (East on Xbox/PS, South when swapped): closes keyboard & releases all modifiers.
    Close,
    /// West button (X / Square): sends Backspace.
    Backspace,
    /// North button (Y / Triangle): sends Space.
    Space,
    /// Left Shoulder (LB / L1 / L): cycles Shift (`Off -> Sticky -> Locked -> Off`).
    ToggleShift,
    /// Right Shoulder (RB / R1 / R): toggles `Full` / `Compact` layout.
    SwitchLayout,
    /// Start / Menu / Options: sends Enter.
    Enter,
}

/// Transition produced by [`PcKeyboardState::sync_text_field`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFieldAction {
    None,
    AutoOpen,
    AutoClose,
}

/// Runtime state of the On-Screen PC Keyboard overlay.
#[derive(Clone, Debug)]
pub struct PcKeyboardState {
    pub visible: bool,
    pub shift: ModifierState,
    pub ctrl: ModifierState,
    pub alt: ModifierState,
    pub meta: ModifierState,
    pub layout: PcKeyboardLayout,
    pub focus_row: usize,
    pub focus_col: usize,
    /// Controller glyph style when a gamepad is the active input source; `None` for mouse/touch.
    pub pad_style: Option<Style>,
    /// Matches Nightjar's Nintendo face-button swap setting for hint captions.
    pub swap_face_buttons: bool,
    /// True when opened automatically in response to a host text-field focus notification.
    pub auto_opened: bool,
    /// Screen-space bounds of the keyboard panel on the last drawn frame.
    pub last_rect: Option<Rect>,
    closed_by_user: bool,
    last_text_field_focused: bool,
}

impl Default for PcKeyboardState {
    fn default() -> Self {
        let (focus_row, focus_col) = PcKeyboardLayout::Full.default_focus();
        Self {
            visible: false,
            shift: ModifierState::Off,
            ctrl: ModifierState::Off,
            alt: ModifierState::Off,
            meta: ModifierState::Off,
            layout: PcKeyboardLayout::Full,
            focus_row,
            focus_col,
            pad_style: None,
            swap_face_buttons: false,
            auto_opened: false,
            last_rect: None,
            closed_by_user: false,
            last_text_field_focused: false,
        }
    }
}

impl PcKeyboardState {
    /// Opens the keyboard, centering focus if out of range.
    pub fn open(&mut self, auto: bool) {
        self.visible = true;
        self.auto_opened = auto;
        self.closed_by_user = false;
        self.clamp_focus();
    }

    /// Closes the keyboard, releasing every latched or locked modifier cleanly.
    pub fn close(&mut self, out: &mut Vec<PcKeyEvent>) {
        self.release_modifiers(out);
        self.visible = false;
        self.auto_opened = false;
        self.last_rect = None;
    }

    /// Returns `true` once if the user clicked the keyboard's Close button inside [`draw`].
    pub fn take_closed_by_user(&mut self) -> bool {
        std::mem::take(&mut self.closed_by_user)
    }

    /// Synchronizes Desktop auto-open / auto-close with host text-field focus notifications
    /// (`keyboard_follows_text_fields`) when SDL has no native OS on-screen keyboard.
    ///
    /// Never fights a manual close (the caller marks the host field dismissed on manual close),
    /// never closes a manually opened keyboard on `Lower`, and always releases held modifiers on
    /// auto-close.
    pub fn sync_text_field(
        &mut self,
        field_focused: bool,
        follow_enabled: bool,
        has_os_osk: bool,
        suppressed: bool,
        out: &mut Vec<PcKeyEvent>,
    ) -> TextFieldAction {
        let prev = self.last_text_field_focused;
        self.last_text_field_focused = field_focused;
        if has_os_osk || !follow_enabled {
            return TextFieldAction::None;
        }
        if field_focused && !prev && !self.visible && !suppressed {
            self.open(true);
            return TextFieldAction::AutoOpen;
        }
        if !field_focused && prev && self.visible && self.auto_opened {
            self.close(out);
            return TextFieldAction::AutoClose;
        }
        TextFieldAction::None
    }

    /// Current Moonlight modifier bitmask (`Shift | Ctrl | Alt | Meta`).
    pub fn modifiers(&self) -> u8 {
        let mut m = 0u8;
        if self.shift.is_active() {
            m |= MOD_SHIFT;
        }
        if self.ctrl.is_active() {
            m |= MOD_CTRL;
        }
        if self.alt.is_active() {
            m |= MOD_ALT;
        }
        if self.meta.is_active() {
            m |= MOD_META;
        }
        m
    }

    pub fn modifier_state(&self, vk: u16) -> ModifierState {
        match vk {
            VK_LSHIFT => self.shift,
            VK_LCTRL => self.ctrl,
            VK_LALT => self.alt,
            VK_LWIN => self.meta,
            _ => ModifierState::Off,
        }
    }

    fn modifier_slot(&mut self, vk: u16) -> Option<&mut ModifierState> {
        match vk {
            VK_LSHIFT => Some(&mut self.shift),
            VK_LCTRL => Some(&mut self.ctrl),
            VK_LALT => Some(&mut self.alt),
            VK_LWIN => Some(&mut self.meta),
            _ => None,
        }
    }

    /// Cycles a modifier through `Off -> Sticky -> Locked -> Off`, emitting key-down on
    /// `Off -> Sticky` and key-up on `Locked -> Off`.
    pub fn toggle_modifier(&mut self, vk: u16, out: &mut Vec<PcKeyEvent>) {
        let Some(slot) = self.modifier_slot(vk) else {
            return;
        };
        let next = match *slot {
            ModifierState::Off => ModifierState::Sticky,
            ModifierState::Sticky => ModifierState::Locked,
            ModifierState::Locked => ModifierState::Off,
        };
        *slot = next;
        match next {
            ModifierState::Sticky => out.push(PcKeyEvent {
                vk,
                down: true,
                modifiers: self.modifiers(),
                flags: 0,
            }),
            ModifierState::Locked => {
                // Modifier key is already held down on the host from the Sticky transition.
            }
            ModifierState::Off => out.push(PcKeyEvent {
                vk,
                down: false,
                modifiers: self.modifiers(),
                flags: 0,
            }),
        }
    }

    /// Emits a key tap (down + up) with currently active modifiers, then releases one-shot
    /// `Sticky` modifiers while preserving any `Locked` modifiers (e.g. Shift Lock).
    pub fn tap_key(&mut self, vk: u16, extended: bool, out: &mut Vec<PcKeyEvent>) {
        let mods = self.modifiers() | if extended { MOD_EXTENDED } else { 0 };
        out.push(PcKeyEvent {
            vk,
            down: true,
            modifiers: mods,
            flags: 0,
        });
        out.push(PcKeyEvent {
            vk,
            down: false,
            modifiers: mods,
            flags: 0,
        });
        self.release_sticky_modifiers(out);
    }

    /// Releases only one-shot `Sticky` modifiers (leaving `Locked` modifiers intact).
    pub fn release_sticky_modifiers(&mut self, out: &mut Vec<PcKeyEvent>) {
        for vk in [VK_LSHIFT, VK_LCTRL, VK_LALT, VK_LWIN] {
            if self.modifier_state(vk) == ModifierState::Sticky {
                if let Some(slot) = self.modifier_slot(vk) {
                    *slot = ModifierState::Off;
                }
                out.push(PcKeyEvent {
                    vk,
                    down: false,
                    modifiers: self.modifiers(),
                    flags: 0,
                });
            }
        }
    }

    /// Unconditionally releases every active modifier (`Sticky` and `Locked`).
    pub fn release_modifiers(&mut self, out: &mut Vec<PcKeyEvent>) {
        for vk in [VK_LSHIFT, VK_LCTRL, VK_LALT, VK_LWIN] {
            if self.modifier_state(vk).is_active() {
                if let Some(slot) = self.modifier_slot(vk) {
                    *slot = ModifierState::Off;
                }
                out.push(PcKeyEvent {
                    vk,
                    down: false,
                    modifiers: self.modifiers(),
                    flags: 0,
                });
            }
        }
    }

    /// Switches between [`PcKeyboardLayout::Full`] and [`PcKeyboardLayout::Compact`],
    /// preserving proportional focus position cleanly.
    pub fn set_layout(&mut self, layout: PcKeyboardLayout) {
        if self.layout == layout {
            return;
        }
        let norm_x = self.focused_normalized_x();
        let old_rows = self.layout.rows().len();
        self.layout = layout;
        let new_rows = self.layout.rows();
        self.focus_row = if old_rows <= 1 {
            0
        } else {
            ((self.focus_row * (new_rows.len() - 1) + (old_rows - 1) / 2) / (old_rows - 1))
                .min(new_rows.len() - 1)
        };
        self.focus_col = nearest_col_for_x(new_rows[self.focus_row], norm_x);
    }

    pub fn toggle_layout(&mut self) {
        self.set_layout(self.layout.toggle());
    }

    /// Processes a gamepad navigation or shortcut action. Returns `true` if the keyboard closed.
    pub fn handle_gamepad_action(
        &mut self,
        action: PcGamepadAction,
        out: &mut Vec<PcKeyEvent>,
    ) -> bool {
        if !self.visible {
            return false;
        }
        self.clamp_focus();
        let rows = self.layout.rows();
        match action {
            PcGamepadAction::Up => {
                let norm_x = self.focused_normalized_x();
                self.focus_row = if self.focus_row == 0 {
                    rows.len() - 1
                } else {
                    self.focus_row - 1
                };
                self.focus_col = nearest_col_for_x(rows[self.focus_row], norm_x);
                false
            }
            PcGamepadAction::Down => {
                let norm_x = self.focused_normalized_x();
                self.focus_row = (self.focus_row + 1) % rows.len();
                self.focus_col = nearest_col_for_x(rows[self.focus_row], norm_x);
                false
            }
            PcGamepadAction::Left => {
                let len = rows[self.focus_row].len();
                self.focus_col = if self.focus_col == 0 {
                    len - 1
                } else {
                    self.focus_col - 1
                };
                false
            }
            PcGamepadAction::Right => {
                let len = rows[self.focus_row].len();
                self.focus_col = (self.focus_col + 1) % len;
                false
            }
            PcGamepadAction::PressFocused => {
                let key = rows[self.focus_row][self.focus_col];
                if key.is_mod {
                    self.toggle_modifier(key.vk, out);
                } else {
                    self.tap_key(key.vk, key.extended, out);
                }
                false
            }
            PcGamepadAction::Close => {
                self.close(out);
                true
            }
            PcGamepadAction::Backspace => {
                self.tap_key(VK_BACKSPACE, false, out);
                false
            }
            PcGamepadAction::Space => {
                self.tap_key(VK_SPACE, false, out);
                false
            }
            PcGamepadAction::ToggleShift => {
                self.toggle_modifier(VK_LSHIFT, out);
                false
            }
            PcGamepadAction::SwitchLayout => {
                self.toggle_layout();
                false
            }
            PcGamepadAction::Enter => {
                self.tap_key(VK_ENTER, false, out);
                false
            }
        }
    }

    /// Virtual-key code of the currently focused keycap.
    pub fn focused_key_vk(&self) -> u16 {
        let rows = self.layout.rows();
        let r = self.focus_row.min(rows.len() - 1);
        let c = self.focus_col.min(rows[r].len() - 1);
        rows[r][c].vk
    }

    /// Returns `true` if `pos` (in logical egui points) lies inside the drawn keyboard panel.
    pub fn contains_pointer(&self, pos: Pos2) -> bool {
        self.visible && self.last_rect.is_some_and(|r| r.contains(pos))
    }

    fn clamp_focus(&mut self) {
        let rows = self.layout.rows();
        if self.focus_row >= rows.len() {
            let (r, c) = self.layout.default_focus();
            self.focus_row = r;
            self.focus_col = c;
            return;
        }
        let len = rows[self.focus_row].len();
        if self.focus_col >= len {
            self.focus_col = len.saturating_sub(1);
        }
    }

    fn focused_normalized_x(&self) -> f32 {
        let rows = self.layout.rows();
        let row = rows[self.focus_row.min(rows.len() - 1)];
        let col = self.focus_col.min(row.len() - 1);
        let total: f32 = row.iter().map(|k| k.weight).sum();
        if total <= 0.0 {
            return 0.5;
        }
        let before: f32 = row[..col].iter().map(|k| k.weight).sum();
        (before + row[col].weight * 0.5) / total
    }
}

fn nearest_col_for_x(row: &[KeyDef], target_x: f32) -> usize {
    let total: f32 = row.iter().map(|k| k.weight).sum();
    if total <= 0.0 || row.is_empty() {
        return 0;
    }
    let mut cursor = 0.0f32;
    let mut best_col = 0usize;
    let mut best_dist = f32::MAX;
    for (idx, key) in row.iter().enumerate() {
        let start = cursor / total;
        let end = (cursor + key.weight) / total;
        if target_x >= start && target_x <= end {
            return idx;
        }
        let center = (start + end) * 0.5;
        let dist = (center - target_x).abs();
        if dist < best_dist {
            best_dist = dist;
            best_col = idx;
        }
        cursor += key.weight;
    }
    best_col
}

#[derive(Clone, Copy)]
struct KeyDef {
    label: &'static str,
    shifted: Option<&'static str>,
    vk: u16,
    weight: f32,
    is_mod: bool,
    extended: bool,
    special: bool,
}

const fn ka(lower: &'static str, upper: &'static str, vk: u16) -> KeyDef {
    KeyDef {
        label: lower,
        shifted: Some(upper),
        vk,
        weight: 1.0,
        is_mod: false,
        extended: false,
        special: false,
    }
}

const fn ks(label: &'static str, shifted: &'static str, vk: u16, weight: f32) -> KeyDef {
    KeyDef {
        label,
        shifted: Some(shifted),
        vk,
        weight,
        is_mod: false,
        extended: false,
        special: false,
    }
}

const fn kfn(label: &'static str, vk: u16) -> KeyDef {
    KeyDef {
        label,
        shifted: None,
        vk,
        weight: 1.0,
        is_mod: false,
        extended: false,
        special: true,
    }
}

const fn kw(label: &'static str, vk: u16, weight: f32) -> KeyDef {
    KeyDef {
        label,
        shifted: None,
        vk,
        weight,
        is_mod: false,
        extended: false,
        special: true,
    }
}

const fn kspace(weight: f32) -> KeyDef {
    KeyDef {
        label: en("Space"),
        shifted: None,
        vk: VK_SPACE,
        weight,
        is_mod: false,
        extended: false,
        special: false,
    }
}

const fn km(label: &'static str, vk: u16, weight: f32) -> KeyDef {
    KeyDef {
        label,
        shifted: None,
        vk,
        weight,
        is_mod: true,
        extended: false,
        special: true,
    }
}

const fn ke(label: &'static str, vk: u16, weight: f32) -> KeyDef {
    KeyDef {
        label,
        shifted: None,
        vk,
        weight,
        is_mod: false,
        extended: true,
        special: true,
    }
}

const ROW_FN: &[KeyDef] = &[
    kw("Esc", 0x1B, 1.3),
    kfn("F1", 0x70),
    kfn("F2", 0x71),
    kfn("F3", 0x72),
    kfn("F4", 0x73),
    kfn("F5", 0x74),
    kfn("F6", 0x75),
    kfn("F7", 0x76),
    kfn("F8", 0x77),
    kfn("F9", 0x78),
    kfn("F10", 0x79),
    kfn("F11", 0x7A),
    kfn("F12", 0x7B),
    ke(en("Del"), 0x2E, 1.3),
];

const ROW_NUM: &[KeyDef] = &[
    ks("`", "~", 0xC0, 1.0),
    ks("1", "!", 0x31, 1.0),
    ks("2", "@", 0x32, 1.0),
    ks("3", "#", 0x33, 1.0),
    ks("4", "$", 0x34, 1.0),
    ks("5", "%", 0x35, 1.0),
    ks("6", "^", 0x36, 1.0),
    ks("7", "&", 0x37, 1.0),
    ks("8", "*", 0x38, 1.0),
    ks("9", "(", 0x39, 1.0),
    ks("0", ")", 0x30, 1.0),
    ks("-", "_", 0xBD, 1.0),
    ks("=", "+", 0xBB, 1.0),
    kw("⌫", VK_BACKSPACE, 1.6),
];

const ROW_TOP: &[KeyDef] = &[
    kw("Tab", 0x09, 1.4),
    ka("q", "Q", 0x51),
    ka("w", "W", 0x57),
    ka("e", "E", 0x45),
    ka("r", "R", 0x52),
    ka("t", "T", 0x54),
    ka("y", "Y", 0x59),
    ka("u", "U", 0x55),
    ka("i", "I", 0x49),
    ka("o", "O", 0x4F),
    ka("p", "P", 0x50),
    ks("[", "{", 0xDB, 1.0),
    ks("]", "}", 0xDD, 1.0),
    ks("\\", "|", 0xDC, 1.2),
];

const ROW_MID: &[KeyDef] = &[
    ke(en("Home"), 0x24, 1.5),
    ka("a", "A", 0x41),
    ka("s", "S", 0x53),
    ka("d", "D", 0x44),
    ka("f", "F", 0x46),
    ka("g", "G", 0x47),
    ka("h", "H", 0x48),
    ka("j", "J", 0x4A),
    ka("k", "K", 0x4B),
    ka("l", "L", 0x4C),
    ks(";", ":", 0xBA, 1.0),
    ks("'", "\"", 0xDE, 1.0),
    kw(en("Enter"), VK_ENTER, 2.0),
];

const ROW_BOT: &[KeyDef] = &[
    km(en("Shift"), VK_LSHIFT, 1.8),
    ka("z", "Z", 0x5A),
    ka("x", "X", 0x58),
    ka("c", "C", 0x43),
    ka("v", "V", 0x56),
    ka("b", "B", 0x42),
    ka("n", "N", 0x4E),
    ka("m", "M", 0x4D),
    ks(",", "<", 0xBC, 1.0),
    ks(".", ">", 0xBE, 1.0),
    ks("/", "?", 0xBF, 1.0),
    ke("↑", 0x26, 1.2),
    ke("End", 0x23, 1.4),
];

const ROW_MOD: &[KeyDef] = &[
    km(en("Ctrl"), VK_LCTRL, 1.4),
    km("Win", VK_LWIN, 1.3),
    km("Alt", VK_LALT, 1.3),
    kspace(4.8),
    ke("PgUp", 0x21, 1.2),
    ke("PgDn", 0x22, 1.2),
    ke("←", 0x25, 1.1),
    ke("↓", 0x28, 1.1),
    ke("→", 0x27, 1.1),
];

const FULL_ROWS: &[&[KeyDef]] = &[ROW_FN, ROW_NUM, ROW_TOP, ROW_MID, ROW_BOT, ROW_MOD];

const COMPACT_NUM: &[KeyDef] = &[
    ks("1", "!", 0x31, 1.0),
    ks("2", "@", 0x32, 1.0),
    ks("3", "#", 0x33, 1.0),
    ks("4", "$", 0x34, 1.0),
    ks("5", "%", 0x35, 1.0),
    ks("6", "^", 0x36, 1.0),
    ks("7", "&", 0x37, 1.0),
    ks("8", "*", 0x38, 1.0),
    ks("9", "(", 0x39, 1.0),
    ks("0", ")", 0x30, 1.0),
    kw("⌫", VK_BACKSPACE, 1.5),
];

const COMPACT_TOP: &[KeyDef] = &[
    ka("q", "Q", 0x51),
    ka("w", "W", 0x57),
    ka("e", "E", 0x45),
    ka("r", "R", 0x52),
    ka("t", "T", 0x54),
    ka("y", "Y", 0x59),
    ka("u", "U", 0x55),
    ka("i", "I", 0x49),
    ka("o", "O", 0x4F),
    ka("p", "P", 0x50),
    ks("-", "_", 0xBD, 1.0),
];

const COMPACT_MID: &[KeyDef] = &[
    ka("a", "A", 0x41),
    ka("s", "S", 0x53),
    ka("d", "D", 0x44),
    ka("f", "F", 0x46),
    ka("g", "G", 0x47),
    ka("h", "H", 0x48),
    ka("j", "J", 0x4A),
    ka("k", "K", 0x4B),
    ka("l", "L", 0x4C),
    kw(en("Enter"), VK_ENTER, 2.0),
];

const COMPACT_BOT: &[KeyDef] = &[
    km(en("Shift"), VK_LSHIFT, 1.6),
    ka("z", "Z", 0x5A),
    ka("x", "X", 0x58),
    ka("c", "C", 0x43),
    ka("v", "V", 0x56),
    ka("b", "B", 0x42),
    ka("n", "N", 0x4E),
    ka("m", "M", 0x4D),
    ks(",", "<", 0xBC, 1.0),
    ks(".", ">", 0xBE, 1.0),
    kspace(2.2),
];

const COMPACT_ROWS: &[&[KeyDef]] = &[COMPACT_NUM, COMPACT_TOP, COMPACT_MID, COMPACT_BOT];

struct Palette {
    panel_fill: Color32,
    panel_rim: Color32,
    panel_rim_top: Color32,
    panel_stroke_w: f32,
    divider: Color32,
    key_alpha: Color32,
    key_special: Color32,
    key_hover: Color32,
    key_pressed: Color32,
    key_rim: Color32,
    key_top_sheen: Color32,
    key_bottom_lip: Color32,
    key_enter_fill: Color32,
    key_enter_rim: Color32,
    key_enter_text: Color32,
    key_text: Color32,
    secondary_text: Color32,
    mod_sticky_fill: Color32,
    mod_locked_fill: Color32,
    mod_rim: Color32,
    mod_text: Color32,
    mod_led: Color32,
    focus_ring: Color32,
    focus_gap: Color32,
    focus_width: f32,
    pill_fill: Color32,
    pill_hover: Color32,
    pill_rim: Color32,
    badge_fill: Color32,
}

impl Palette {
    fn of(look: Look) -> Self {
        match look {
            Look::Day => Self {
                panel_fill: Color32::from_rgba_unmultiplied(243, 244, 247, 250),
                panel_rim: ob::DAY_OUTLINE_VARIANT,
                panel_rim_top: Color32::WHITE,
                panel_stroke_w: 1.0,
                divider: ob::DAY_SEPARATOR,
                key_alpha: ob::DAY_SURFACE_LOWEST,
                key_special: ob::DAY_SURFACE,
                key_hover: ob::DAY_SURFACE_HIGHEST,
                key_pressed: ob::DAY_SURFACE_BRIGHT,
                key_rim: ob::DAY_OUTLINE_VARIANT,
                key_top_sheen: Color32::WHITE,
                key_bottom_lip: Color32::from_rgb(0xC6, 0xCC, 0xDA),
                key_enter_fill: ob::DAY_RUBY_SOFT,
                key_enter_rim: ob::DAY_RUBY_HAIRLINE,
                key_enter_text: ob::DAY_RUBY_TEXT,
                key_text: ob::DAY_ON_SURFACE,
                secondary_text: ob::DAY_ON_SURFACE_VARIANT,
                mod_sticky_fill: ob::DAY_RUBY_FILL,
                mod_locked_fill: ob::DAY_RUBY_FILL_STRONG,
                mod_rim: ob::DAY_RUBY_FILL_STRONG,
                mod_text: ob::DAY_RUBY_ON_FILL,
                mod_led: Color32::WHITE,
                focus_ring: ob::DAY_FOCUS_RING,
                focus_gap: Color32::WHITE,
                focus_width: 2.5,
                pill_fill: ob::DAY_SURFACE,
                pill_hover: ob::DAY_SURFACE_HIGHEST,
                pill_rim: ob::DAY_OUTLINE_VARIANT,
                badge_fill: ob::DAY_SURFACE_HIGH,
            },
            Look::HighContrast => Self {
                panel_fill: ob::HC_CANVAS,
                panel_rim: ob::HC_RIM,
                panel_rim_top: ob::HC_RIM,
                panel_stroke_w: 2.0,
                divider: ob::HC_RIM,
                key_alpha: ob::HC_SURFACE_HIGH,
                key_special: ob::HC_SURFACE_LOW,
                key_hover: ob::HC_SURFACE_BRIGHT,
                key_pressed: ob::HC_RUBY_FILL,
                key_rim: ob::HC_RIM,
                key_top_sheen: Color32::TRANSPARENT,
                key_bottom_lip: Color32::TRANSPARENT,
                key_enter_fill: ob::HC_RUBY_SOFT,
                key_enter_rim: ob::HC_RUBY_TEXT,
                key_enter_text: ob::HC_ON_SURFACE,
                key_text: ob::HC_ON_SURFACE,
                secondary_text: ob::HC_ON_SURFACE,
                mod_sticky_fill: ob::HC_RUBY_FILL,
                mod_locked_fill: ob::HC_RUBY_FILL,
                mod_rim: Color32::WHITE,
                mod_text: Color32::WHITE,
                mod_led: Color32::WHITE,
                focus_ring: ob::HC_FOCUS_RING_COLOR,
                focus_gap: Color32::BLACK,
                focus_width: 3.5,
                pill_fill: ob::HC_SURFACE_HIGH,
                pill_hover: ob::HC_SURFACE_BRIGHT,
                pill_rim: ob::HC_RIM,
                badge_fill: ob::HC_SURFACE_HIGH,
            },
            Look::Night | Look::Oled => Self {
                panel_fill: Color32::from_rgba_unmultiplied(15, 17, 24, 246),
                panel_rim: ob::DRAWER_PANEL_RIM,
                panel_rim_top: ob::DRAWER_PANEL_RIM_TOP,
                panel_stroke_w: 1.0,
                divider: ob::NIGHT_SEPARATOR,
                key_alpha: ob::NIGHT_SURFACE_HIGH,
                key_special: ob::NIGHT_SURFACE_LOW,
                key_hover: ob::NIGHT_SURFACE_BRIGHT,
                key_pressed: ob::RUBY_FILL_STRONG,
                key_rim: ob::NIGHT_OUTLINE_VARIANT,
                key_top_sheen: Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                key_bottom_lip: Color32::from_rgba_unmultiplied(4, 5, 8, 175),
                key_enter_fill: ob::RUBY_SOFT,
                key_enter_rim: ob::RUBY_HAIRLINE,
                key_enter_text: ob::NIGHT_ON_SURFACE,
                key_text: ob::NIGHT_ON_SURFACE,
                secondary_text: ob::NIGHT_ON_SURFACE_VARIANT,
                mod_sticky_fill: ob::RUBY_FILL,
                mod_locked_fill: ob::RUBY_FILL_STRONG,
                mod_rim: ob::RUBY_TEXT,
                mod_text: ob::RUBY_ON_FILL,
                mod_led: Color32::WHITE,
                focus_ring: ob::NIGHT_FOCUS_RING,
                focus_gap: ob::NIGHT_SURFACE_LOWEST,
                focus_width: 2.5,
                pill_fill: ob::NIGHT_SURFACE_HIGH,
                pill_hover: ob::NIGHT_SURFACE_HIGHEST,
                pill_rim: ob::NIGHT_OUTLINE_VARIANT,
                badge_fill: ob::NIGHT_SURFACE_HIGHEST,
            },
        }
    }
}

/// Draws the Obsidian Ruby On-Screen PC Virtual Keyboard anchored above the bottom safe area.
/// Returns any host key events produced on this frame.
pub fn draw(ctx: &Context, state: &mut PcKeyboardState) -> Vec<PcKeyEvent> {
    let mut events = Vec::new();
    if !state.visible {
        state.last_rect = None;
        return events;
    }
    state.clamp_focus();
    let pal = Palette::of(crate::theme::look());
    let safe = super::safe_area::safe_area(ctx);
    let screen = ctx.content_rect();
    let max_w = (screen.width() - safe.left - safe.right - 24.0).clamp(320.0, 960.0);
    let gap = if screen.width() < 480.0 { 3.5 } else { 5.0 };
    let row_h = match state.layout {
        PcKeyboardLayout::Full => (screen.height() * 0.056).clamp(32.0, 48.0).round(),
        PcKeyboardLayout::Compact => (screen.height() * 0.072).clamp(40.0, 56.0).round(),
    };
    let rows = state.layout.rows();
    let shift_active = state.shift.is_active();
    let show_pad_focus = state.pad_style.is_some();

    let area_resp = egui::Area::new(Id::unique("nightjar-pc-keyboard"))
        .order(Order::Foreground)
        .interactable(true)
        .fade_in(false)
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -(safe.bottom + 10.0)))
        .show(ctx, |ui| {
            ui.set_max_width(max_w);
            let bg_idx = ui.painter().add(egui::Shape::Noop);
            let frame = egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    draw_header(ui, state, &pal, &mut events);
                    ui.add_space(6.0);
                    let avail_w = (max_w - 24.0).max(280.0);
                    let mut focused_rect: Option<Rect> = None;
                    for (r_idx, row) in rows.iter().enumerate() {
                        let total_w: f32 = row.iter().map(|k| k.weight).sum();
                        let gaps = gap * (row.len().saturating_sub(1) as f32);
                        let unit = ((avail_w - gaps) / total_w).max(16.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::splat(gap);
                            let mut used = 0.0_f32;
                            for (c_idx, key) in row.iter().enumerate() {
                                let w = if c_idx + 1 == row.len() {
                                    // Absorb sub-pixel flooring on the trailing key so rows align flush.
                                    (avail_w - used).max((unit * key.weight).floor())
                                } else {
                                    let kw = (unit * key.weight).floor();
                                    used += kw + gap;
                                    kw
                                };
                                let (rect, resp) =
                                    ui.allocate_exact_size(vec2(w, row_h), Sense::click());
                                let mod_state = if key.is_mod {
                                    state.modifier_state(key.vk)
                                } else {
                                    ModifierState::Off
                                };
                                let is_focused = show_pad_focus
                                    && state.focus_row == r_idx
                                    && state.focus_col == c_idx;
                                if is_focused {
                                    focused_rect = Some(rect);
                                }
                                draw_keycap(
                                    ui,
                                    rect,
                                    &resp,
                                    key,
                                    shift_active,
                                    mod_state,
                                    row_h,
                                    &pal,
                                );
                                if resp.clicked() {
                                    state.focus_row = r_idx;
                                    state.focus_col = c_idx;
                                    if key.is_mod {
                                        state.toggle_modifier(key.vk, &mut events);
                                    } else {
                                        state.tap_key(key.vk, key.extended, &mut events);
                                    }
                                }
                            }
                        });
                        if r_idx + 1 < rows.len() {
                            ui.add_space(gap);
                        }
                    }
                    // Paint gamepad focus ring above all keycaps so adjacent keys never clip it.
                    if let Some(rect) = focused_rect {
                        let cr = CornerRadius::same(8);
                        ui.painter().rect_stroke(
                            rect.expand(0.5),
                            cr,
                            Stroke::new(2.0, pal.focus_gap),
                            StrokeKind::Outside,
                        );
                        ui.painter().rect_stroke(
                            rect.expand(2.0),
                            CornerRadius::same(9),
                            Stroke::new(pal.focus_width, pal.focus_ring),
                            StrokeKind::Outside,
                        );
                    }
                    if let Some(style) = state.pad_style {
                        ui.add_space(7.0);
                        draw_gamepad_hints(ui, style, state.swap_face_buttons, &pal);
                    }
                });
            let panel = frame.response.rect;
            let cr = CornerRadius::same(14);
            let rect_shape = egui::Shape::Rect(egui::epaint::RectShape::new(
                panel,
                cr,
                pal.panel_fill,
                Stroke::new(pal.panel_stroke_w, pal.panel_rim),
                StrokeKind::Inside,
            ));
            let bg = if pal.panel_stroke_w <= 1.0 {
                let top_inset = 12.0;
                egui::Shape::Vec(vec![
                    rect_shape,
                    egui::Shape::line_segment(
                        [
                            pos2(panel.left() + top_inset, panel.top() + 0.5),
                            pos2(panel.right() - top_inset, panel.top() + 0.5),
                        ],
                        Stroke::new(1.0, pal.panel_rim_top),
                    ),
                ])
            } else {
                rect_shape
            };
            ui.painter().set(bg_idx, bg);
        });
    state.last_rect = state.visible.then_some(area_resp.response.rect);
    events
}

fn draw_header(
    ui: &mut Ui,
    state: &mut PcKeyboardState,
    pal: &Palette,
    events: &mut Vec<PcKeyEvent>,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(
            egui::RichText::new(tr("PC keyboard"))
                .font(semibold(text::LABEL))
                .color(pal.key_text),
        );
        // Active sticky / locked modifier pills for 3 m visibility.
        for (vk, name) in [
            (VK_LCTRL, tr("Ctrl")),
            (VK_LALT, "Alt"),
            (VK_LSHIFT, tr("Shift")),
            (VK_LWIN, "Win"),
        ] {
            let st = state.modifier_state(vk);
            if st.is_active() {
                let badge = if st.is_locked() {
                    format!("{name} · {}", tr("Lock"))
                } else {
                    name.to_owned()
                };
                draw_mod_pill(ui, &badge, st.is_locked(), pal);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // Clean Close [×] button with accessible label.
            let close_label = tr("Close");
            let (close_rect, close_resp) = ui.allocate_exact_size(vec2(32.0, 26.0), Sense::click());
            close_resp
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, close_label));
            let close_fill = if close_resp.is_pointer_button_down_on() {
                pal.key_pressed
            } else if close_resp.hovered() {
                pal.pill_hover
            } else {
                pal.pill_fill
            };
            let cr = CornerRadius::same(7);
            ui.painter().rect(
                close_rect,
                cr,
                close_fill,
                Stroke::new(1.0, pal.pill_rim),
                StrokeKind::Inside,
            );
            let c = close_rect.center();
            let d = 4.5;
            let cross_color = if close_resp.is_pointer_button_down_on() {
                pal.mod_text
            } else {
                pal.key_text
            };
            let stroke = Stroke::new(1.75, cross_color);
            ui.painter()
                .line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], stroke);
            ui.painter()
                .line_segment([pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)], stroke);
            if close_resp.clicked() {
                state.close(events);
                state.closed_by_user = true;
            }
            // Layout toggle pill (Standard / Compact).
            let layout_text = state.layout.label();
            let galley = ui.painter().layout_no_wrap(
                layout_text.to_owned(),
                semibold(text::CAPTION),
                pal.key_text,
            );
            let pill_w = (galley.size().x + 18.0).max(66.0);
            let (pill_rect, pill_resp) = ui.allocate_exact_size(vec2(pill_w, 26.0), Sense::click());
            pill_resp
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, layout_text));
            let pill_fill = if pill_resp.is_pointer_button_down_on() {
                pal.key_pressed
            } else if pill_resp.hovered() {
                pal.pill_hover
            } else {
                pal.pill_fill
            };
            ui.painter().rect(
                pill_rect,
                cr,
                pill_fill,
                Stroke::new(1.0, pal.pill_rim),
                StrokeKind::Inside,
            );
            let text_pos = pill_rect.center() - galley.size() * 0.5;
            if pill_resp.is_pointer_button_down_on() {
                ui.painter()
                    .galley_with_override_text_color(text_pos, galley, pal.mod_text);
            } else {
                ui.painter().galley(text_pos, galley, pal.key_text);
            }
            if pill_resp.clicked() {
                state.toggle_layout();
            }
        });
    });
}

fn draw_mod_pill(ui: &mut Ui, label: &str, locked: bool, pal: &Palette) {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), semibold(text::CAPTION), pal.mod_text);
    let size = vec2(galley.size().x + 14.0, 20.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let fill = if locked {
        pal.mod_locked_fill
    } else {
        pal.mod_sticky_fill
    };
    let cr = CornerRadius::same(6);
    let stroke = if locked {
        Stroke::new(1.0, pal.mod_rim)
    } else {
        Stroke::NONE
    };
    ui.painter()
        .rect(rect, cr, fill, stroke, StrokeKind::Inside);
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, pal.mod_text);
}

#[allow(clippy::too_many_arguments)]
fn draw_keycap(
    ui: &Ui,
    rect: Rect,
    resp: &egui::Response,
    key: &KeyDef,
    shift_active: bool,
    mod_state: ModifierState,
    row_h: f32,
    pal: &Palette,
) {
    let pressed = resp.is_pointer_button_down_on();
    let is_enter = key.vk == VK_ENTER;
    let (fill, rim, rim_w, ink) = match mod_state {
        ModifierState::Locked => (pal.mod_locked_fill, pal.mod_rim, 1.5, pal.mod_text),
        ModifierState::Sticky => (pal.mod_sticky_fill, pal.mod_rim, 1.25, pal.mod_text),
        ModifierState::Off if pressed => (pal.key_pressed, pal.mod_rim, 1.0, pal.mod_text),
        ModifierState::Off if is_enter && resp.hovered() => {
            (pal.mod_sticky_fill, pal.mod_rim, 1.25, pal.mod_text)
        }
        ModifierState::Off if is_enter => (
            pal.key_enter_fill,
            pal.key_enter_rim,
            if pal.panel_stroke_w > 1.0 { 1.5 } else { 1.0 },
            pal.key_enter_text,
        ),
        ModifierState::Off if resp.hovered() => (pal.key_hover, pal.key_rim, 1.0, pal.key_text),
        ModifierState::Off if key.special => (pal.key_special, pal.key_rim, 1.0, pal.key_text),
        ModifierState::Off => (pal.key_alpha, pal.key_rim, 1.0, pal.key_text),
    };
    let cr = CornerRadius::same(7);
    let painter = ui.painter();
    painter.rect(rect, cr, fill, Stroke::new(rim_w, rim), StrokeKind::Inside);
    // Tactile sculpted hardware keycap bevel: subtle bottom lip + top specular catchlight
    // when unpressed (zero blur, omitted in High-Contrast).
    if !pressed && pal.key_bottom_lip.a() > 0 {
        let inset = 6.0;
        let lip_y = rect.bottom() - 1.75;
        let lip = if mod_state.is_active() {
            Color32::from_black_alpha(64)
        } else if is_enter {
            pal.key_enter_rim
        } else {
            pal.key_bottom_lip
        };
        painter.line_segment(
            [
                pos2(rect.left() + inset, lip_y),
                pos2(rect.right() - inset, lip_y),
            ],
            Stroke::new(1.5, lip),
        );
    }
    if !pressed && pal.key_top_sheen.a() > 0 && !mod_state.is_active() {
        let inset = 7.0;
        let sheen_y = rect.top() + 1.25;
        painter.line_segment(
            [
                pos2(rect.left() + inset, sheen_y),
                pos2(rect.right() - inset, sheen_y),
            ],
            Stroke::new(1.0, pal.key_top_sheen),
        );
    }

    let press_dy = if pressed { 1.0 } else { 0.0 };

    // Hardware-style LED indicator on active modifiers: dot for Sticky, bar for Locked.
    if mod_state.is_active() {
        let led_w = if mod_state.is_locked() {
            (rect.width() * 0.38).clamp(14.0, 26.0)
        } else {
            6.0
        };
        let led_h = 2.5;
        let led = Rect::from_center_size(
            pos2(rect.center().x, rect.top() + 5.5 + press_dy),
            vec2(led_w, led_h),
        );
        painter.rect_filled(led, CornerRadius::same(2), pal.mod_led);
    }

    let primary = match key.shifted {
        Some(upper) if shift_active => upper,
        _ => tr(key.label),
    };
    if key.vk == VK_BACKSPACE {
        draw_backspace_icon(
            ui,
            rect.center() + vec2(0.0, press_dy),
            (row_h * 0.42).clamp(14.0, 20.0),
            ink,
        );
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Backspace"));
        return;
    }
    let chars = if primary.is_ascii() {
        primary.len()
    } else {
        primary.chars().count()
    };
    let font_sz = if chars > 3 {
        (row_h * 0.28).clamp(10.0, 12.5)
    } else if chars > 1 {
        (row_h * 0.31).clamp(11.0, 13.5)
    } else {
        (row_h * 0.36).clamp(12.5, 16.0)
    };
    let text_center = if mod_state.is_active() {
        pos2(rect.center().x, rect.center().y + 2.5 + press_dy)
    } else {
        pos2(rect.center().x, rect.center().y - 0.5 + press_dy)
    };
    painter.text(
        text_center,
        Align2::CENTER_CENTER,
        primary,
        semibold(font_sz),
        ink,
    );

    // Subtle secondary shifted legend in top-right corner for punctuation/number keys.
    if let Some(upper) = key.shifted
        && !shift_active
        && !key.label.bytes().all(|b| b.is_ascii_alphabetic())
        && row_h >= 34.0
        && rect.width() >= 30.0
    {
        painter.text(
            pos2(rect.right() - 5.0, rect.top() + 4.0),
            Align2::RIGHT_TOP,
            upper,
            regular(9.5),
            pal.secondary_text,
        );
    }

    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, primary));
}

fn draw_gamepad_hints(ui: &mut Ui, style: Style, swap_face: bool, pal: &Palette) {
    let sep_y = ui.cursor().top();
    let full = ui.available_rect_before_wrap();
    ui.painter().line_segment(
        [pos2(full.left(), sep_y), pos2(full.right(), sep_y)],
        Stroke::new(1.0, pal.divider),
    );
    ui.add_space(5.0);
    let confirm = style.face(if swap_face { Face::East } else { Face::South });
    let cancel = style.face(if swap_face { Face::South } else { Face::East });
    let items: [(&str, Option<&str>); 7] = [
        (confirm, Some(tr("OK"))),
        (cancel, Some(tr("Close"))),
        (style.face(Face::West), None),
        (style.face(Face::North), Some(tr("Space"))),
        (style.left_shoulder(), Some(tr("Shift"))),
        (style.right_shoulder(), Some(tr("Layout"))),
        (style.start(), Some(tr("Enter"))),
    ];
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 4.0);
        for (btn, desc) in items {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let g = ui.painter().layout_no_wrap(
                    btn.to_owned(),
                    semibold(text::CAPTION),
                    pal.key_text,
                );
                let bw = (g.size().x + 10.0).max(20.0);
                let (brect, _) = ui.allocate_exact_size(vec2(bw, 19.0), Sense::hover());
                let cr = CornerRadius::same(5);
                ui.painter().rect(
                    brect,
                    cr,
                    pal.badge_fill,
                    Stroke::new(1.0, pal.key_rim),
                    StrokeKind::Inside,
                );
                ui.painter()
                    .galley(brect.center() - g.size() * 0.5, g, pal.key_text);
                match desc {
                    Some(text) => {
                        ui.label(
                            egui::RichText::new(text)
                                .font(regular(text::CAPTION))
                                .color(pal.secondary_text),
                        );
                    }
                    None => {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(vec2(18.0, 19.0), Sense::hover());
                        draw_backspace_icon(ui, icon_rect.center(), 13.0, pal.secondary_text);
                    }
                }
            });
        }
    });
}

/// Crisp vector backspace glyph (`⌫`) independent of bundled font coverage.
fn draw_backspace_icon(ui: &Ui, center: Pos2, size: f32, color: Color32) {
    let hw = size * 0.62;
    let hh = size * 0.42;
    let tip_x = center.x - hw;
    let body_l = center.x - hw * 0.35;
    let right = center.x + hw;
    let top = center.y - hh;
    let bot = center.y + hh;
    let stroke = Stroke::new((size * 0.11).clamp(1.25, 1.85), color);
    let pts = [
        pos2(tip_x, center.y),
        pos2(body_l, top),
        pos2(right, top),
        pos2(right, bot),
        pos2(body_l, bot),
    ];
    ui.painter()
        .add(egui::Shape::closed_line(pts.to_vec(), stroke));
    let cx = (body_l + right) * 0.5;
    let d = hh * 0.46;
    ui.painter().line_segment(
        [pos2(cx - d, center.y - d), pos2(cx + d, center.y + d)],
        stroke,
    );
    ui.painter().line_segment(
        [pos2(cx + d, center.y - d), pos2(cx - d, center.y + d)],
        stroke,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticky_modifier_combines_and_releases_after_key_tap() {
        let mut st = PcKeyboardState {
            visible: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        st.toggle_modifier(VK_LCTRL, &mut out); // Off -> Sticky (Ctrl down)
        assert_eq!(st.ctrl, ModifierState::Sticky);
        assert_eq!(out.len(), 1);
        assert_eq!(
            (out[0].vk, out[0].down, out[0].modifiers),
            (VK_LCTRL, true, MOD_CTRL)
        );

        out.clear();
        st.tap_key(0x43, false, &mut out); // C
        assert_eq!(
            st.ctrl,
            ModifierState::Off,
            "sticky Ctrl releases after chord tap"
        );
        assert_eq!(out.len(), 3);
        assert_eq!(
            (out[0].vk, out[0].down, out[0].modifiers),
            (0x43, true, MOD_CTRL)
        );
        assert_eq!(
            (out[1].vk, out[1].down, out[1].modifiers),
            (0x43, false, MOD_CTRL)
        );
        assert_eq!(
            (out[2].vk, out[2].down, out[2].modifiers),
            (VK_LCTRL, false, 0)
        );
    }

    #[test]
    fn double_tap_modifier_locks_across_taps_and_releases_on_close() {
        let mut st = PcKeyboardState {
            visible: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        // Tap 1: Off -> Sticky (emits key down).
        st.toggle_modifier(VK_LSHIFT, &mut out);
        assert_eq!(st.shift, ModifierState::Sticky);
        assert_eq!(out.len(), 1);
        assert!(out[0].down);

        // Tap 2: Sticky -> Locked (stays down on host, no duplicate key-down).
        out.clear();
        st.toggle_modifier(VK_LSHIFT, &mut out);
        assert_eq!(st.shift, ModifierState::Locked);
        assert!(out.is_empty());

        // Key tap preserves Locked Shift while releasing Sticky Ctrl.
        st.toggle_modifier(VK_LCTRL, &mut out);
        out.clear();
        st.tap_key(0x41, false, &mut out); // A
        assert_eq!(st.shift, ModifierState::Locked, "locked Shift stays active");
        assert_eq!(st.ctrl, ModifierState::Off, "sticky Ctrl released");
        assert_eq!(out[0].modifiers, MOD_SHIFT | MOD_CTRL);
        assert_eq!(
            out[2],
            PcKeyEvent {
                vk: VK_LCTRL,
                down: false,
                modifiers: MOD_SHIFT,
                flags: 0
            }
        );

        // Close unconditionally releases Locked Shift too.
        out.clear();
        st.close(&mut out);
        assert!(!st.visible);
        assert_eq!(st.shift, ModifierState::Off);
        assert_eq!(
            out,
            vec![PcKeyEvent {
                vk: VK_LSHIFT,
                down: false,
                modifiers: 0,
                flags: 0
            }]
        );
    }

    #[test]
    fn third_tap_unlocks_locked_modifier() {
        let mut st = PcKeyboardState {
            visible: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        st.toggle_modifier(VK_LSHIFT, &mut out); // Sticky
        st.toggle_modifier(VK_LSHIFT, &mut out); // Locked
        out.clear();
        st.toggle_modifier(VK_LSHIFT, &mut out); // Off
        assert_eq!(st.shift, ModifierState::Off);
        assert_eq!(
            out,
            vec![PcKeyEvent {
                vk: VK_LSHIFT,
                down: false,
                modifiers: 0,
                flags: 0
            }]
        );
    }

    #[test]
    fn gamepad_navigation_wraps_cleanly_and_tracks_horizontal_position() {
        let mut st = PcKeyboardState {
            visible: true,
            focus_row: 0,
            focus_col: 0,
            ..Default::default()
        };
        let mut out = Vec::new();
        assert_eq!(st.focused_key_vk(), 0x1B); // Esc

        // Left wraps to trailing key in row 0 (Del).
        assert!(!st.handle_gamepad_action(PcGamepadAction::Left, &mut out));
        assert_eq!(st.focus_row, 0);
        assert_eq!(st.focused_key_vk(), 0x2E); // Del

        // Right wraps back to Esc.
        st.handle_gamepad_action(PcGamepadAction::Right, &mut out);
        assert_eq!((st.focus_row, st.focus_col), (0, 0));

        // Up from row 0 wraps to bottom row (row 5: Ctrl).
        st.handle_gamepad_action(PcGamepadAction::Up, &mut out);
        assert_eq!(st.focus_row, FULL_ROWS.len() - 1);
        assert_eq!(st.focused_key_vk(), VK_LCTRL);

        // Move to Space (col 3 on row 5) and press Up: lands near middle of row 4 (V/B/N).
        st.focus_col = 3;
        assert_eq!(st.focused_key_vk(), VK_SPACE);
        st.handle_gamepad_action(PcGamepadAction::Up, &mut out);
        assert_eq!(st.focus_row, 4);
        assert!(
            matches!(st.focused_key_vk(), 0x43 | 0x56 | 0x42 | 0x4E),
            "Up from Space should land near center of bottom alpha row, got {:#x}",
            st.focused_key_vk()
        );

        // Down from bottom row wraps back to row 0.
        st.focus_row = FULL_ROWS.len() - 1;
        st.handle_gamepad_action(PcGamepadAction::Down, &mut out);
        assert_eq!(st.focus_row, 0);
    }

    #[test]
    fn gamepad_actions_press_backspace_space_shift_layout_enter_and_close() {
        let mut st = PcKeyboardState {
            visible: true,
            focus_row: 2,
            focus_col: 1, // 'Q'
            ..Default::default()
        };
        let mut out = Vec::new();

        // LB toggles Shift Sticky.
        assert!(!st.handle_gamepad_action(PcGamepadAction::ToggleShift, &mut out));
        assert_eq!(st.shift, ModifierState::Sticky);

        // A presses focused 'Q' with Shift, then releases Sticky Shift.
        out.clear();
        assert!(!st.handle_gamepad_action(PcGamepadAction::PressFocused, &mut out));
        assert_eq!(st.shift, ModifierState::Off);
        assert_eq!(
            (out[0].vk, out[0].down, out[0].modifiers),
            (0x51, true, MOD_SHIFT)
        );
        assert_eq!(
            (out[1].vk, out[1].down, out[1].modifiers),
            (0x51, false, MOD_SHIFT)
        );
        assert_eq!((out[2].vk, out[2].down), (VK_LSHIFT, false));

        // X sends Backspace.
        out.clear();
        st.handle_gamepad_action(PcGamepadAction::Backspace, &mut out);
        assert_eq!(
            out,
            vec![
                PcKeyEvent {
                    vk: VK_BACKSPACE,
                    down: true,
                    modifiers: 0,
                    flags: 0
                },
                PcKeyEvent {
                    vk: VK_BACKSPACE,
                    down: false,
                    modifiers: 0,
                    flags: 0
                },
            ]
        );

        // Y sends Space.
        out.clear();
        st.handle_gamepad_action(PcGamepadAction::Space, &mut out);
        assert_eq!(
            (out[0].vk, out[0].down, out[1].vk, out[1].down),
            (VK_SPACE, true, VK_SPACE, false)
        );

        // Start sends Enter.
        out.clear();
        st.handle_gamepad_action(PcGamepadAction::Enter, &mut out);
        assert_eq!(
            (out[0].vk, out[0].down, out[1].vk, out[1].down),
            (VK_ENTER, true, VK_ENTER, false)
        );

        // RB switches layout Full -> Compact -> Full, keeping focus valid.
        st.handle_gamepad_action(PcGamepadAction::SwitchLayout, &mut out);
        assert_eq!(st.layout, PcKeyboardLayout::Compact);
        assert!(st.focus_row < COMPACT_ROWS.len());
        assert!(st.focus_col < COMPACT_ROWS[st.focus_row].len());
        st.handle_gamepad_action(PcGamepadAction::SwitchLayout, &mut out);
        assert_eq!(st.layout, PcKeyboardLayout::Full);

        // B closes keyboard and releases even a locked modifier.
        st.toggle_modifier(VK_LSHIFT, &mut out);
        st.toggle_modifier(VK_LSHIFT, &mut out);
        assert_eq!(st.shift, ModifierState::Locked);
        out.clear();
        assert!(st.handle_gamepad_action(PcGamepadAction::Close, &mut out));
        assert!(!st.visible);
        assert_eq!(st.shift, ModifierState::Off);
        assert_eq!(
            out,
            vec![PcKeyEvent {
                vk: VK_LSHIFT,
                down: false,
                modifiers: 0,
                flags: 0
            }]
        );
    }

    #[test]
    fn text_field_follow_auto_opens_and_auto_closes_without_fighting_manual_control() {
        let mut st = PcKeyboardState::default();
        let mut out = Vec::new();

        // With OS OSK available, Desktop built-in PC keyboard does NOT auto-open.
        assert_eq!(
            st.sync_text_field(true, true, true, false, &mut out),
            TextFieldAction::None
        );
        assert!(!st.visible);

        // Reset edge, then host focuses a text field on Desktop (no OS OSK).
        st.sync_text_field(false, true, false, false, &mut out);
        assert_eq!(
            st.sync_text_field(true, true, false, false, &mut out),
            TextFieldAction::AutoOpen
        );
        assert!(st.visible && st.auto_opened);

        // Latch Ctrl while open; host lowers field -> auto-close & release Ctrl!
        st.toggle_modifier(VK_LCTRL, &mut out);
        out.clear();
        assert_eq!(
            st.sync_text_field(false, true, false, false, &mut out),
            TextFieldAction::AutoClose
        );
        assert!(!st.visible && !st.auto_opened);
        assert_eq!(st.ctrl, ModifierState::Off);
        assert_eq!(
            out,
            vec![PcKeyEvent {
                vk: VK_LCTRL,
                down: false,
                modifiers: 0,
                flags: 0
            }]
        );

        // Manual close while field stays focused does NOT reopen on continued focus.
        assert_eq!(
            st.sync_text_field(true, true, false, false, &mut out),
            TextFieldAction::AutoOpen
        );
        st.close(&mut out);
        assert_eq!(
            st.sync_text_field(true, true, false, false, &mut out),
            TextFieldAction::None
        );
        assert!(!st.visible);

        // Manually opened keyboard is NOT auto-closed when host lowers a text field.
        st.open(false);
        assert_eq!(
            st.sync_text_field(false, true, false, false, &mut out),
            TextFieldAction::None
        );
        assert!(st.visible);
    }

    #[test]
    fn pc_keyboard_draws_cleanly_when_visible() {
        crate::theme::own_palette();
        let ctx = Context::default();
        crate::theme::apply(&ctx);
        let mut st = PcKeyboardState {
            visible: true,
            pad_style: Some(Style::Xbox),
            shift: ModifierState::Sticky,
            ..Default::default()
        };
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let events = draw(ui.ctx(), &mut st);
            assert!(events.is_empty());
        });
        assert!(!out.shapes.is_empty());
        assert!(st.last_rect.is_some());
        out.textures_delta.clear();
    }

    #[test]
    #[ignore = "writes PNGs when NIGHTJAR_PC_KB_SHOT_DIR is set"]
    fn pc_keyboard_visual_check_screenshots() {
        let Some(dir) = std::env::var_os("NIGHTJAR_PC_KB_SHOT_DIR").map(std::path::PathBuf::from)
        else {
            return;
        };
        std::fs::create_dir_all(&dir).expect("create shot dir");
        crate::theme::own_palette();
        for (name, look, pad, layout) in [
            (
                "dark-gamepad",
                Look::Night,
                Some(Style::Xbox),
                PcKeyboardLayout::Full,
            ),
            (
                "light-gamepad",
                Look::Day,
                Some(Style::PlayStation),
                PcKeyboardLayout::Full,
            ),
            (
                "dark-mouse-compact",
                Look::Night,
                None,
                PcKeyboardLayout::Compact,
            ),
        ] {
            let ctx = Context::default();
            crate::theme::apply(&ctx);
            crate::theme::set_over_video(&ctx, false);
            crate::theme::set_theme_look(&ctx, look, false);
            let (w, h) = (1280usize, 720usize);
            let mut canvas = crate::shot::Canvas::new(w, h);
            let mut st = PcKeyboardState {
                visible: true,
                shift: if name == "dark-mouse-compact" {
                    ModifierState::Off
                } else {
                    ModifierState::Sticky
                },
                ctrl: if name == "dark-gamepad" {
                    ModifierState::Locked
                } else {
                    ModifierState::Off
                },
                layout,
                focus_row: 2,
                focus_col: 4,
                pad_style: pad,
                ..Default::default()
            };
            let bg = if look == Look::Day {
                Color32::from_rgb(225, 229, 238)
            } else {
                Color32::from_rgb(22, 28, 42)
            };
            let mut last_primitives = Vec::new();
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32))),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    ui.painter().rect_filled(
                        Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32)),
                        CornerRadius::ZERO,
                        bg,
                    );
                    let _ = draw(ui.ctx(), &mut st);
                });
                canvas.update_textures(&out.textures_delta);
                out.textures_delta.clear();
                last_primitives = ctx.tessellate(out.shapes, 1.0);
            }
            canvas.paint(&last_primitives, 1.0);
            canvas.save(&dir.join(format!("pc-keyboard-check-{name}.png")));
        }
    }
}
