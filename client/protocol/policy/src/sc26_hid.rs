//! Platform-independent Steam Controller (2026) (`28de:1302` USB, `28de:1303` Bluetooth LE, and
//! `28de:1304` wireless puck) HID input/battery report decoder, `0x5500_0008` (`SteamAttributes`)
//! feature-report builder, `0x5504`/`0x5505` HID output/feature report encoder, and explicit
//! `0x40_0000` / `0x4000` flag isolation guards.
//!
//! Report layouts, button masks, IMU scaling, Bluetooth LE `0x45`/`0x47` state reports, reserved
//! settings filtering, and feature commands follow Valve's Steam Controller (2026) HID protocol as
//! documented in `Nonary/libvirtualgamepad` (`include/libvirtualgamepad/sc26_usb.h`, MIT),
//! `Nonary/Vibepollo` (`src/steam_controller_protocol.h`, GPL-3.0), `jlobue10/moonlight-qt`
//! (`steamcontrollerprotocol.h`/`steamcontrollerlink.cpp`, GPL-3.0), Linux `hid-steam` (GPL-2.0+),
//! and SDL's `SDL_hidapi_steam_triton.c` (zlib).

use rubylight_protocol::controller_identity::BUTTON_C;
use rubylight_protocol::ps_speaker_pcm::{CTYPE_PS, PS_SPEAKER_CAPABILITY};
use rubylight_protocol::steam_controller::{
    self as sc, LI_CCAP_GRIP_SENSE, LI_CCAP_SC26_BUTTONS, LI_CCAP_STEAM_ATTRIBUTES,
    LI_CCAP_STEAM_HAPTIC, LI_CCAP_STEAM_SETTINGS, LI_CCAP_STICK_TOUCH, LI_CTYPE_STEAM,
    LI_SCATTR_BOARD_REVISION, LI_SCATTR_BOOTLOADER_BUILD_TIME, LI_SCATTR_BUILD_ID,
    LI_SCATTR_CAPABILITIES, LI_SCATTR_FIRMWARE_BUILD_TIME, LI_SCATTR_SERIALS,
    LI_SCATTR_TRANSPORT_BLE, LI_SCATTR_TRANSPORT_PUCK, LI_SCATTR_TRANSPORT_USB,
    STEAM_ATTRIBUTES_BYTES, STEAM_HAPTIC_REPORT_MAX, STEAM_SETTINGS_LOAD_DEFAULTS,
    STEAM_SETTINGS_SET_VALUES, SteamAttributes, SteamHaptic, SteamSettings,
};

use crate::controller::controller_type;
use crate::gamepad_constants::{button, capability};

/// Valve Corporation USB vendor ID.
pub const VALVE_VENDOR_ID: u16 = 0x28DE;
/// Wired Steam Controller (2026, "Ibex") USB product ID.
pub const SC26_USB_PRODUCT_ID: u16 = 0x1302;
/// Steam Controller (2026) Bluetooth LE (HID-over-GATT) product ID.
pub const SC26_BLE_PRODUCT_ID: u16 = 0x1303;
/// Steam Controller (2026) wireless puck ("Proteus") USB product ID.
pub const SC26_PUCK_PRODUCT_ID: u16 = 0x1304;
/// Vendor-defined HID usage page carrying the controller input/output/feature reports.
pub const HID_VENDOR_USAGE_PAGE: u16 = 0xFF00;

/// HID report IDs and byte lengths on the vendor-defined SC26 collection.
pub const FEATURES_REPORT_ID: u8 = 0x01;
pub const FEATURE_REPORT_SIZE: usize = 64;
pub const INPUT_REPORT_ID: u8 = 0x42;
pub const INPUT_REPORT_SIZE: usize = 54;
/// Wireless puck and Bluetooth LE input report (`0x45`, 46 bytes including report ID; 45 ID-less).
pub const INPUT_REPORT_WIRELESS_ID: u8 = 0x45;
/// Wireless/BLE timestamped-pads input report (`0x47`, 46 bytes including report ID; pads +2 bytes).
pub const INPUT_REPORT_TIMESTAMPED_ID: u8 = 0x47;
pub const INPUT_REPORT_WIRELESS_SIZE: usize = 46;
pub const INPUT_PAYLOAD_WIRELESS_SIZE: usize = 45;
pub const BATTERY_REPORT_ID: u8 = 0x43;
pub const BATTERY_REPORT_SIZE: usize = 15;
pub const HAPTIC_ACK_REPORT_ID: u8 = 0x44;
pub const WIRELESS_EVENT_REPORT_ID: u8 = 0x46;
pub const WIRELESS_EVENT_ALT_REPORT_ID: u8 = 0x79;
pub const WIRELESS_EVENT_DISCONNECT: u8 = 1;
pub const WIRELESS_EVENT_CONNECT: u8 = 2;

pub const HAPTIC_RUMBLE_ID: u8 = 0x80;
pub const HAPTIC_PULSE_ID: u8 = 0x81;
pub const HAPTIC_COMMAND_ID: u8 = 0x82;
pub const HAPTIC_LFO_ID: u8 = 0x83;
pub const HAPTIC_SWEEP_ID: u8 = 0x84;
pub const HAPTIC_SCRIPT_ID: u8 = 0x85;

/// HID feature command IDs carried in report `0x01` byte `[1]`.
pub const CMD_CLEAR_DIGITAL_MAPPINGS: u8 = 0x81;
pub const CMD_GET_ATTRIBUTES_VALUES: u8 = 0x83;
pub const CMD_SET_DEFAULT_DIGITAL_MAPPINGS: u8 = 0x85;
pub const CMD_SET_SETTINGS_VALUES: u8 = 0x87;
pub const CMD_LOAD_DEFAULT_SETTINGS: u8 = 0x8E;
pub const CMD_GET_STRING_ATTRIBUTE: u8 = 0xAE;
pub const CMD_GET_DEVICE_INFO: u8 = 0xF2;
/// Steam's wire length byte for `CMD_GET_STRING_ATTRIBUTE` (`0xAE`) requests.
pub const STRING_ATTRIBUTE_REQUEST_LEN: usize = 0x15;

/// Attribute tags returned in `CMD_GET_ATTRIBUTES_VALUES` (`0x83`) 5-byte entries.
pub const ATTR_PRODUCT_ID: u8 = 1;
pub const ATTR_CAPABILITIES: u8 = 2;
pub const ATTR_FIRMWARE_BUILD_TIME: u8 = 4;
pub const ATTR_BOARD_REVISION: u8 = 9;
pub const ATTR_BOOTLOADER_BUILD_TIME: u8 = 10;
pub const ATTR_CONNECTION_INTERVAL_US: u8 = 11;

/// String attribute selectors for `CMD_GET_STRING_ATTRIBUTE` (`0xAE`).
pub const STRING_ATTR_BOARD_SERIAL: u8 = 0x00;
pub const STRING_ATTR_UNIT_SERIAL: u8 = 0x01;

/// Firmware settings register IDs written by `CMD_SET_SETTINGS_VALUES` (`0x87`).
pub const SETTING_LIZARD_MODE: u8 = 9;
pub const SETTING_IMU_MODE: u8 = 48;
pub const SETTING_WIRELESS_PACKET_VERSION: u8 = 49;
pub const SETTING_LEFT_TRACKPAD_CLICK_PRESSURE: u8 = 52;
pub const SETTING_RIGHT_TRACKPAD_CLICK_PRESSURE: u8 = 53;
pub const SETTING_STEAM_WATCHDOG_ENABLE: u8 = 71;
/// Setting IDs owned by the BLE link (keep-alive / report framing / click bits); host `0x5505`
/// writes must not overwrite these over Bluetooth LE.
pub const HOST_SETTINGS_RESERVED: [u8; 6] = [
    SETTING_LIZARD_MODE,
    SETTING_IMU_MODE,
    SETTING_STEAM_WATCHDOG_ENABLE,
    SETTING_WIRELESS_PACKET_VERSION,
    SETTING_LEFT_TRACKPAD_CLICK_PRESSURE,
    SETTING_RIGHT_TRACKPAD_CLICK_PRESSURE,
];
/// Returns whether `setting_id` is reserved for the BLE link and filtered from host `0x5505` writes.
pub const fn is_host_setting_reserved(setting_id: u8) -> bool {
    let mut i = 0;
    while i < HOST_SETTINGS_RESERVED.len() {
        if HOST_SETTINGS_RESERVED[i] == setting_id {
            return true;
        }
        i += 1;
    }
    false
}
/// IMU register value enabling both gyroscope and accelerometer streaming.
pub const IMU_MODE_GYRO_ACCEL: u16 = 0x0018;
/// IMU register value disabling IMU streaming.
pub const IMU_MODE_OFF: u16 = 0x0000;

/// Raw battery charge states in HID report `0x43` byte `[1]`.
pub const CHARGE_RESET: u8 = 0;
pub const CHARGE_DISCHARGING: u8 = 1;
pub const CHARGE_CHARGING: u8 = 2;
pub const CHARGE_SRC_VALIDATE: u8 = 3;
pub const CHARGE_DONE: u8 = 4;

/// Moonlight `LI_BATTERY_STATE_*` wire values.
pub mod battery_state {
    pub const UNKNOWN: u8 = 0x00;
    pub const NOT_PRESENT: u8 = 0x01;
    pub const DISCHARGING: u8 = 0x02;
    pub const CHARGING: u8 = 0x03;
    pub const NOT_CHARGING: u8 = 0x04;
    pub const FULL: u8 = 0x05;
}

/// Moonlight `LI_TOUCH_EVENT_*` wire values used by [`TrackpadTracker`].
pub mod touch_event {
    pub const DOWN: u8 = 0x01;
    pub const UP: u8 = 0x02;
    pub const MOVE: u8 = 0x03;
    pub const CANCEL_ALL: u8 = 0x07;
}

const ACCEL_COUNTS_PER_G: f32 = 16384.0;
const GRAVITY_MS2: f32 = 9.807;
const GYRO_COUNTS_PER_1000_DPS: f32 = 16384.0;

/// Raw button bitmask in SC26 HID input report `0x42` bytes `[2..6]`.
pub mod sc26_btn {
    pub const A: u32 = 0x0000_0001;
    pub const B: u32 = 0x0000_0002;
    pub const X: u32 = 0x0000_0004;
    pub const Y: u32 = 0x0000_0008;
    pub const QAM: u32 = 0x0000_0010;
    pub const R3: u32 = 0x0000_0020;
    pub const VIEW: u32 = 0x0000_0040;
    pub const R4: u32 = 0x0000_0080;
    pub const R5: u32 = 0x0000_0100;
    pub const R: u32 = 0x0000_0200;
    pub const DPAD_DOWN: u32 = 0x0000_0400;
    pub const DPAD_RIGHT: u32 = 0x0000_0800;
    pub const DPAD_LEFT: u32 = 0x0000_1000;
    pub const DPAD_UP: u32 = 0x0000_2000;
    pub const MENU: u32 = 0x0000_4000;
    pub const L3: u32 = 0x0000_8000;
    pub const STEAM: u32 = 0x0001_0000;
    pub const L4: u32 = 0x0002_0000;
    pub const L5: u32 = 0x0004_0000;
    pub const L: u32 = 0x0008_0000;
    pub const RIGHT_STICK_TOUCH: u32 = 0x0010_0000;
    pub const RIGHT_PAD_TOUCH: u32 = 0x0020_0000;
    pub const RIGHT_PAD_CLICK: u32 = 0x0040_0000;
    pub const RIGHT_TRIGGER_CLICK: u32 = 0x0080_0000;
    pub const LEFT_STICK_TOUCH: u32 = 0x0100_0000;
    pub const LEFT_PAD_TOUCH: u32 = 0x0200_0000;
    pub const LEFT_PAD_CLICK: u32 = 0x0400_0000;
    pub const LEFT_TRIGGER_CLICK: u32 = 0x0800_0000;
    pub const RIGHT_GRIP_TOUCH: u32 = 0x1000_0000;
    pub const LEFT_GRIP_TOUCH: u32 = 0x2000_0000;
}

/// Complete Moonlight button mask advertised on arrival for a physical SC26 controller.
pub const SUPPORTED_BUTTON_FLAGS: u32 = button::A
    | button::B
    | button::X
    | button::Y
    | button::UP
    | button::DOWN
    | button::LEFT
    | button::RIGHT
    | button::PLAY
    | button::BACK
    | button::LS_CLK
    | button::RS_CLK
    | button::LB
    | button::RB
    | button::SPECIAL
    | button::MISC
    | button::PADDLE1
    | button::PADDLE2
    | button::PADDLE3
    | button::PADDLE4
    | sc::LEFT_GRIP_TOUCH_FLAG
    | sc::RIGHT_GRIP_TOUCH_FLAG
    | sc::LEFT_STICK_TOUCH_FLAG
    | sc::RIGHT_STICK_TOUCH_FLAG
    | sc::LEFT_PAD_CLICK_FLAG
    | sc::RIGHT_PAD_CLICK_FLAG
    | sc::LEFT_TRIGGER_CLICK_FLAG
    | sc::RIGHT_TRIGGER_CLICK_FLAG;

/// Capacitive-only touch bits in [`SUPPORTED_BUTTON_FLAGS`]. Touching a grip or stick while
/// holding Guide must not be treated as pressing a digital chord button.
pub const TOUCH_ONLY_FLAGS: u32 = sc::LEFT_GRIP_TOUCH_FLAG
    | sc::RIGHT_GRIP_TOUCH_FLAG
    | sc::LEFT_STICK_TOUCH_FLAG
    | sc::RIGHT_STICK_TOUCH_FLAG;

/// Returns whether `(vid, pid)` is a physical Steam Controller (2026) over USB, Bluetooth LE,
/// or its wireless puck.
pub const fn is_sc26(vid: u16, pid: u16) -> bool {
    vid == VALVE_VENDOR_ID
        && (pid == SC26_USB_PRODUCT_ID || pid == SC26_BLE_PRODUCT_ID || pid == SC26_PUCK_PRODUCT_ID)
}

/// Returns whether `(vid, pid)` is a physical Steam Controller (2026) over Bluetooth LE.
pub const fn is_sc26_ble(vid: u16, pid: u16) -> bool {
    vid == VALVE_VENDOR_ID && pid == SC26_BLE_PRODUCT_ID
}

/// Returns whether `(vid, pid)` is the Steam Controller (2026) wireless puck receiver (`28de:1304`),
/// whose vendor HID collection remains enumerated even when no controller is wirelessly linked.
pub const fn is_sc26_puck(vid: u16, pid: u16) -> bool {
    vid == VALVE_VENDOR_ID && pid == SC26_PUCK_PRODUCT_ID
}

/// Maps a physical SC26 product ID to its `LI_SCATTR_TRANSPORT_*` wire value.
pub const fn transport_for_pid(pid: u16) -> Option<u8> {
    match pid {
        SC26_USB_PRODUCT_ID => Some(LI_SCATTR_TRANSPORT_USB),
        SC26_BLE_PRODUCT_ID => Some(LI_SCATTR_TRANSPORT_BLE),
        SC26_PUCK_PRODUCT_ID => Some(LI_SCATTR_TRANSPORT_PUCK),
        _ => None,
    }
}

/// Human-readable controller name for UI and logging.
pub const fn product_name(pid: u16) -> &'static str {
    match pid {
        SC26_BLE_PRODUCT_ID => "Steam Controller (Bluetooth)",
        SC26_PUCK_PRODUCT_ID => "Steam Controller (Wireless Puck)",
        _ => "Steam Controller",
    }
}

/// Full Moonlight arrival capability mask for a physical Steam Controller (2026).
pub const fn arrival_capabilities(include_motion: bool) -> u16 {
    let base = capability::ANALOG_TRIGGERS
        | capability::RUMBLE
        | capability::TOUCHPAD
        | capability::DUAL_TOUCHPAD
        | capability::BATTERY_STATE
        | LI_CCAP_GRIP_SENSE
        | LI_CCAP_STICK_TOUCH
        | LI_CCAP_STEAM_HAPTIC
        | LI_CCAP_SC26_BUTTONS
        | LI_CCAP_STEAM_SETTINGS
        | LI_CCAP_STEAM_ATTRIBUTES;
    if include_motion {
        base | capability::ACCEL | capability::GYRO
    } else {
        base
    }
}

/// Meaning of button bit `0x0040_0000`, shared between Switch 2 Pro's C button and SC26's left
/// grip touch (`LEFT_GRIP_TOUCH_FLAG`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bit400000Meaning {
    LeftGripTouch,
    Switch2CButton,
    Unused,
}

/// Classifies button bit `0x0040_0000` for `controller_type` and arrival `capabilities`.
pub const fn classify_bit_400000(controller_type: u8, capabilities: u16) -> Bit400000Meaning {
    if controller_type == LI_CTYPE_STEAM || (capabilities & LI_CCAP_GRIP_SENSE) != 0 {
        Bit400000Meaning::LeftGripTouch
    } else if controller_type == controller_type::NINTENDO {
        Bit400000Meaning::Switch2CButton
    } else {
        Bit400000Meaning::Unused
    }
}

/// Enforces `0x0040_0000` isolation between Switch 2 Pro's C button and SC26's left grip touch:
/// - Steam Controllers (and controllers carrying `LI_CCAP_GRIP_SENSE`) keep `0x0040_0000` as
///   `LEFT_GRIP_TOUCH_FLAG` regardless of `ControllerIdentityVersion`.
/// - Nintendo controllers keep `0x0040_0000` as Switch 2 C-button only when the host supports
///   `ControllerIdentityVersion`.
/// - All other controllers clear `0x0040_0000` so stray bits cannot cross-trigger.
pub const fn filter_button_flags(
    controller_type: u8,
    capabilities: u16,
    buttons: u32,
    host_supports_controller_identity: bool,
) -> u32 {
    const _: () = assert!(BUTTON_C == sc::LEFT_GRIP_TOUCH_FLAG);
    match classify_bit_400000(controller_type, capabilities) {
        Bit400000Meaning::LeftGripTouch => buttons,
        Bit400000Meaning::Switch2CButton if host_supports_controller_identity => buttons,
        Bit400000Meaning::Switch2CButton | Bit400000Meaning::Unused => buttons & !BUTTON_C,
    }
}

/// Meaning of arrival capability bit `0x4000`, scoped strictly by `controller_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap4000Meaning {
    /// `LI_CCAP_STEAM_ATTRIBUTES` on `LI_CTYPE_STEAM` (`0x04`).
    SteamAttributes,
    /// `PS_SPEAKER_CAPABILITY` on `LI_CTYPE_PS` (`0x02`).
    PlayStationSpeaker,
    Unused,
}

/// Classifies capability bit `0x4000` strictly by controller type.
pub const fn classify_cap_4000(controller_type: u8) -> Cap4000Meaning {
    const _: () = assert!(LI_CCAP_STEAM_ATTRIBUTES == PS_SPEAKER_CAPABILITY);
    match controller_type {
        LI_CTYPE_STEAM => Cap4000Meaning::SteamAttributes,
        CTYPE_PS => Cap4000Meaning::PlayStationSpeaker,
        _ => Cap4000Meaning::Unused,
    }
}

/// Masks arrival capabilities to bits valid for `controller_type`, keeping `0x4000` strictly scoped
/// to `LI_CTYPE_STEAM` (Steam attributes) vs `LI_CTYPE_PS` (PlayStation speaker) and preventing
/// non-Steam controllers from advertising `LI_CCAP_STEAM_HAPTIC` / `LI_CCAP_STEAM_SETTINGS`.
pub const fn scope_capabilities(controller_type: u8, capabilities: u16) -> u16 {
    match controller_type {
        LI_CTYPE_STEAM => capabilities,
        CTYPE_PS => capabilities & !(LI_CCAP_STEAM_HAPTIC | LI_CCAP_STEAM_SETTINGS),
        _ => {
            capabilities
                & !(LI_CCAP_STEAM_ATTRIBUTES | LI_CCAP_STEAM_HAPTIC | LI_CCAP_STEAM_SETTINGS)
        }
    }
}

/// Decoded state of one SC26 capacitive trackpad.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackpadState {
    pub touched: bool,
    /// Normalized horizontal position in `[0.0, 1.0]` (left to right).
    pub x: f32,
    /// Normalized vertical position in `[0.0, 1.0]` (top to bottom).
    pub y: f32,
    /// Normalized force/pressure in `[0.0, 1.0]`.
    pub pressure: f32,
}

/// Decoded physical SC26 HID input report (`0x42`, 54 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputReport {
    pub sequence: u8,
    /// Moonlight button flags, including upper SC26 touch/click flags (`0x0040_0000..=0x2000_0000`).
    pub buttons: u32,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_stick: (i16, i16),
    pub right_stick: (i16, i16),
    pub left_pad: TrackpadState,
    pub right_pad: TrackpadState,
    pub imu_timestamp: u32,
    /// Accelerometer in Moonlight axis convention (`m/s^2`).
    pub accel_ms2: [f32; 3],
    /// Gyroscope in Moonlight axis convention (`deg/s`).
    pub gyro_dps: [f32; 3],
}

/// Decoded physical SC26 HID battery report (`0x43`, 15 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryReport {
    /// Moonlight `LI_BATTERY_STATE_*`.
    pub state: u8,
    /// Battery percentage clamped to `0..=100`.
    pub percentage: u8,
}

/// One Moonlight `ControllerTouch` update emitted by [`TrackpadTracker`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackpadEvent {
    /// `0` = left trackpad, `1` = right trackpad.
    pub touchpad: u8,
    /// `touch_event::DOWN`, `MOVE`, `UP`, or `CANCEL_ALL`.
    pub event: u8,
    pub pointer_id: u32,
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

/// Tracks touch down/move/up lifecycle transitions for both SC26 trackpads.
#[derive(Clone, Copy, Debug, Default)]
pub struct TrackpadTracker {
    active: [bool; 2],
    last_xy_p: [(f32, f32, f32); 2],
}

impl TrackpadTracker {
    /// Produces `DOWN`/`MOVE`/`UP` events for the left (`0`) and right (`1`) trackpads.
    pub fn update(
        &mut self,
        left: TrackpadState,
        right: TrackpadState,
    ) -> [Option<TrackpadEvent>; 2] {
        [self.step(0, left), self.step(1, right)]
    }

    fn step(&mut self, pad: usize, state: TrackpadState) -> Option<TrackpadEvent> {
        let was_active = self.active[pad];
        let pointer_id = pad as u32;
        if state.touched {
            let next = (state.x, state.y, state.pressure);
            let event = if !was_active {
                self.active[pad] = true;
                self.last_xy_p[pad] = next;
                touch_event::DOWN
            } else if self.last_xy_p[pad] != next {
                self.last_xy_p[pad] = next;
                touch_event::MOVE
            } else {
                return None;
            };
            Some(TrackpadEvent {
                touchpad: pad as u8,
                event,
                pointer_id,
                x: state.x,
                y: state.y,
                pressure: state.pressure,
            })
        } else if was_active {
            self.active[pad] = false;
            let (x, y, _) = self.last_xy_p[pad];
            self.last_xy_p[pad] = (x, y, 0.0);
            Some(TrackpadEvent {
                touchpad: pad as u8,
                event: touch_event::UP,
                pointer_id,
                x,
                y,
                pressure: 0.0,
            })
        } else {
            None
        }
    }

    /// Cancels all active contacts on both trackpads (disconnect, USB-forward yield, stream end).
    pub fn cancel_all(&mut self) -> [Option<TrackpadEvent>; 2] {
        let mut out = [None, None];
        for (pad, slot) in out.iter_mut().enumerate() {
            if self.active[pad] {
                self.active[pad] = false;
                *slot = Some(TrackpadEvent {
                    touchpad: pad as u8,
                    event: touch_event::CANCEL_ALL,
                    pointer_id: pad as u32,
                    x: 0.0,
                    y: 0.0,
                    pressure: 0.0,
                });
            }
        }
        out
    }
}

fn le_i16(bytes: &[u8], at: usize) -> i16 {
    i16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn trigger_i16_to_u8(raw: i16) -> u8 {
    if raw <= 0 {
        0
    } else {
        (((i32::from(raw) * 255) + 16383) / 32767).min(255) as u8
    }
}

fn pad_x_to_unit(raw: i16) -> f32 {
    ((i32::from(raw) + 32768) as f32 / 65535.0).clamp(0.0, 1.0)
}

fn pad_y_to_unit(raw: i16) -> f32 {
    ((32768 - i32::from(raw)) as f32 / 65535.0).clamp(0.0, 1.0)
}

fn pad_pressure_to_unit(raw: u16) -> f32 {
    (((u32::from(raw) << 1).min(65535)) as f32 / 65535.0).clamp(0.0, 1.0)
}

/// Maps raw SC26 HID button bits (`report[2..6]`) into Moonlight 32-bit button flags, matching
/// the exact inverse of `rubylight-vgamepad-proto`'s `sc26_buttons`.
pub const fn decode_buttons(raw: u32) -> u32 {
    const MAP: [(u32, u32); 28] = [
        (sc26_btn::A, button::A),
        (sc26_btn::B, button::B),
        (sc26_btn::X, button::X),
        (sc26_btn::Y, button::Y),
        (sc26_btn::DPAD_UP, button::UP),
        (sc26_btn::DPAD_DOWN, button::DOWN),
        (sc26_btn::DPAD_LEFT, button::LEFT),
        (sc26_btn::DPAD_RIGHT, button::RIGHT),
        (sc26_btn::VIEW, button::PLAY),
        (sc26_btn::MENU, button::BACK),
        (sc26_btn::L3, button::LS_CLK),
        (sc26_btn::R3, button::RS_CLK),
        (sc26_btn::L, button::LB),
        (sc26_btn::R, button::RB),
        (sc26_btn::STEAM, button::SPECIAL),
        (sc26_btn::QAM, button::MISC),
        (sc26_btn::R4, button::PADDLE1),
        (sc26_btn::L4, button::PADDLE2),
        (sc26_btn::R5, button::PADDLE3),
        (sc26_btn::L5, button::PADDLE4),
        (sc26_btn::LEFT_GRIP_TOUCH, sc::LEFT_GRIP_TOUCH_FLAG),
        (sc26_btn::RIGHT_GRIP_TOUCH, sc::RIGHT_GRIP_TOUCH_FLAG),
        (sc26_btn::LEFT_STICK_TOUCH, sc::LEFT_STICK_TOUCH_FLAG),
        (sc26_btn::RIGHT_STICK_TOUCH, sc::RIGHT_STICK_TOUCH_FLAG),
        (sc26_btn::LEFT_PAD_CLICK, sc::LEFT_PAD_CLICK_FLAG),
        (sc26_btn::RIGHT_PAD_CLICK, sc::RIGHT_PAD_CLICK_FLAG),
        (sc26_btn::LEFT_TRIGGER_CLICK, sc::LEFT_TRIGGER_CLICK_FLAG),
        (sc26_btn::RIGHT_TRIGGER_CLICK, sc::RIGHT_TRIGGER_CLICK_FLAG),
    ];
    let mut out = 0u32;
    let mut i = 0;
    while i < MAP.len() {
        let (from, to) = MAP[i];
        if (raw & from) != 0 {
            out |= to;
        }
        i += 1;
    }
    out
}

/// Wireless link connection state event carried in HID reports `0x46` and `0x79`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WirelessEvent {
    Disconnected,
    Connected,
}

/// Decodes a wireless event report (`0x46` or `0x79`, at least 2 bytes).
pub const fn decode_wireless_event(report: &[u8]) -> Option<WirelessEvent> {
    if report.len() < 2
        || (report[0] != WIRELESS_EVENT_REPORT_ID && report[0] != WIRELESS_EVENT_ALT_REPORT_ID)
    {
        return None;
    }
    match report[1] {
        WIRELESS_EVENT_DISCONNECT => Some(WirelessEvent::Disconnected),
        WIRELESS_EVENT_CONNECT => Some(WirelessEvent::Connected),
        _ => None,
    }
}

/// Decodes an ID-less SC26 input payload (at least 45 bytes, as delivered by BLE GATT
/// notifications or after stripping the leading report ID byte from `0x42`, `0x45`, or `0x47`).
///
/// When `timestamped` is `true` (`0x47`), a 2-byte pad timestamp precedes the trackpad fields
/// (shifting both pads by +2 bytes) and the IMU timestamp occupies 2 bytes (`[31..33]`).
pub fn decode_input_payload(payload: &[u8], timestamped: bool) -> Option<InputReport> {
    if payload.len() < INPUT_PAYLOAD_WIRELESS_SIZE {
        return None;
    }
    let sequence = payload[0];
    let raw_buttons = le_u32(payload, 1);
    let buttons = decode_buttons(raw_buttons);

    let left_trigger = trigger_i16_to_u8(le_i16(payload, 5));
    let right_trigger = trigger_i16_to_u8(le_i16(payload, 7));
    let left_stick = (le_i16(payload, 9), le_i16(payload, 11));
    let right_stick = (le_i16(payload, 13), le_i16(payload, 15));

    let pad_shift = if timestamped { 2 } else { 0 };
    let left_touched = (raw_buttons & sc26_btn::LEFT_PAD_TOUCH) != 0;
    let right_touched = (raw_buttons & sc26_btn::RIGHT_PAD_TOUCH) != 0;
    let left_pad = TrackpadState {
        touched: left_touched,
        x: if left_touched {
            pad_x_to_unit(le_i16(payload, 17 + pad_shift))
        } else {
            0.0
        },
        y: if left_touched {
            pad_y_to_unit(le_i16(payload, 19 + pad_shift))
        } else {
            0.0
        },
        pressure: if left_touched {
            pad_pressure_to_unit(le_u16(payload, 21 + pad_shift))
        } else {
            0.0
        },
    };
    let right_pad = TrackpadState {
        touched: right_touched,
        x: if right_touched {
            pad_x_to_unit(le_i16(payload, 23 + pad_shift))
        } else {
            0.0
        },
        y: if right_touched {
            pad_y_to_unit(le_i16(payload, 25 + pad_shift))
        } else {
            0.0
        },
        pressure: if right_touched {
            pad_pressure_to_unit(le_u16(payload, 27 + pad_shift))
        } else {
            0.0
        },
    };

    let imu_timestamp = if timestamped {
        u32::from(le_u16(payload, 31))
    } else {
        le_u32(payload, 29)
    };
    let (ax, ay, az) = (
        f32::from(le_i16(payload, 33)),
        f32::from(le_i16(payload, 35)),
        f32::from(le_i16(payload, 37)),
    );
    let (gx, gy, gz) = (
        f32::from(le_i16(payload, 39)),
        f32::from(le_i16(payload, 41)),
        f32::from(le_i16(payload, 43)),
    );
    let accel_scale = GRAVITY_MS2 / ACCEL_COUNTS_PER_G;
    let gyro_scale = 1000.0 / GYRO_COUNTS_PER_1000_DPS;

    Some(InputReport {
        sequence,
        buttons,
        left_trigger,
        right_trigger,
        left_stick,
        right_stick,
        left_pad,
        right_pad,
        imu_timestamp,
        // Inverse of `apply_accel_milli` / `apply_gyro_milli`: SC26 [x, -z, y] -> Moonlight [x, y, z].
        accel_ms2: [ax * accel_scale, az * accel_scale, -ay * accel_scale],
        gyro_dps: [gx * gyro_scale, gz * gyro_scale, -gy * gyro_scale],
    })
}

/// Decodes a physical SC26 HID input report (`0x42` wired 54B, `0x45` wireless/BLE 46B, or
/// `0x47` wireless/BLE timestamped-pads 46B).
pub fn decode_input_report(report: &[u8]) -> Option<InputReport> {
    let &id = report.first()?;
    match id {
        INPUT_REPORT_ID if report.len() >= INPUT_REPORT_SIZE => {
            decode_input_payload(&report[1..], false)
        }
        INPUT_REPORT_WIRELESS_ID if report.len() >= INPUT_REPORT_WIRELESS_SIZE => {
            decode_input_payload(&report[1..], false)
        }
        INPUT_REPORT_TIMESTAMPED_ID if report.len() >= INPUT_REPORT_WIRELESS_SIZE => {
            decode_input_payload(&report[1..], true)
        }
        _ => None,
    }
}

/// Decodes an ID-less SC26 battery payload (at least 2 bytes, as delivered over BLE GATT).
pub fn decode_battery_payload(payload: &[u8]) -> Option<BatteryReport> {
    if payload.len() < 2 {
        return None;
    }
    let state = match payload[0] {
        CHARGE_DISCHARGING => battery_state::DISCHARGING,
        CHARGE_CHARGING => battery_state::CHARGING,
        CHARGE_SRC_VALIDATE => battery_state::NOT_CHARGING,
        CHARGE_DONE => battery_state::FULL,
        _ => battery_state::UNKNOWN,
    };
    Some(BatteryReport {
        state,
        percentage: payload[1].min(100),
    })
}

/// Decodes a physical SC26 HID battery report (`0x43`, at least 15 bytes).
pub fn decode_battery_report(report: &[u8]) -> Option<BatteryReport> {
    if report.len() < BATTERY_REPORT_SIZE || report[0] != BATTERY_REPORT_ID {
        return None;
    }
    decode_battery_payload(&report[1..])
}

/// Expected HID output report length for an SC26 haptic report ID (`0x80..=0x85`).
pub const fn haptic_report_size(report_id: u8) -> Option<usize> {
    match report_id {
        HAPTIC_RUMBLE_ID => Some(10),
        HAPTIC_PULSE_ID => Some(8),
        HAPTIC_COMMAND_ID => Some(4),
        HAPTIC_LFO_ID => Some(10),
        HAPTIC_SWEEP_ID => Some(9),
        HAPTIC_SCRIPT_ID => Some(4),
        _ => None,
    }
}

/// Encodes a host `0x5504` (`SteamHaptic`) message into a validated HID output report buffer
/// and byte count ready for `SDL_hid_write` or Android USB interrupt OUT / `SET_REPORT`.
pub fn encode_haptic_output_report(
    haptic: &SteamHaptic,
) -> Option<([u8; STEAM_HAPTIC_REPORT_MAX], usize)> {
    let report = haptic.report();
    let &id = report.first()?;
    let expected = haptic_report_size(id)?;
    if report.len() != expected || expected > STEAM_HAPTIC_REPORT_MAX {
        return None;
    }
    let mut out = [0u8; STEAM_HAPTIC_REPORT_MAX];
    out[..expected].copy_from_slice(report);
    Some((out, expected))
}

/// Encodes a host `0x5505` (`SteamSettings`) message into a 64-byte SC26 HID feature report (`0x01`).
pub fn encode_settings_feature_report(
    settings: &SteamSettings,
) -> Option<[u8; FEATURE_REPORT_SIZE]> {
    let triples = settings.triples();
    let mut out = [0u8; FEATURE_REPORT_SIZE];
    out[0] = FEATURES_REPORT_ID;
    out[1] = settings.command;
    match settings.command {
        STEAM_SETTINGS_SET_VALUES => {
            let payload_len = triples.len() * 3;
            if payload_len > FEATURE_REPORT_SIZE - 3 {
                return None;
            }
            out[2] = payload_len as u8;
            for (i, triple) in triples.iter().enumerate() {
                out[3 + i * 3..6 + i * 3].copy_from_slice(triple);
            }
            Some(out)
        }
        STEAM_SETTINGS_LOAD_DEFAULTS if triples.is_empty() => {
            out[2] = 0;
            Some(out)
        }
        _ => None,
    }
}

/// Encodes a host `0x5505` (`SteamSettings`) message into a 64-byte SC26 HID feature report
/// (`0x01`), stripping [`HOST_SETTINGS_RESERVED`] triples owned by a Bluetooth LE link.
/// Returns `None` if `STEAM_SETTINGS_SET_VALUES` leaves zero non-reserved triples to write.
pub fn encode_filtered_settings_feature_report(
    settings: &SteamSettings,
) -> Option<[u8; FEATURE_REPORT_SIZE]> {
    let triples = settings.triples();
    let mut out = [0u8; FEATURE_REPORT_SIZE];
    out[0] = FEATURES_REPORT_ID;
    out[1] = settings.command;
    match settings.command {
        STEAM_SETTINGS_SET_VALUES => {
            let mut kept = 0usize;
            for triple in triples {
                if is_host_setting_reserved(triple[0]) {
                    continue;
                }
                let at = 3 + kept * 3;
                if at + 3 > FEATURE_REPORT_SIZE {
                    break;
                }
                out[at..at + 3].copy_from_slice(triple);
                kept += 1;
            }
            if kept == 0 {
                return None;
            }
            out[2] = (kept * 3) as u8;
            Some(out)
        }
        STEAM_SETTINGS_LOAD_DEFAULTS if triples.is_empty() => {
            out[2] = 0;
            Some(out)
        }
        _ => None,
    }
}

/// Builds a 64-byte HID feature report (`0x01`) for any feature command and payload.
pub fn build_feature_request(command: u8, payload: &[u8]) -> [u8; FEATURE_REPORT_SIZE] {
    let mut out = [0u8; FEATURE_REPORT_SIZE];
    let len = payload.len().min(FEATURE_REPORT_SIZE - 3);
    out[0] = FEATURES_REPORT_ID;
    out[1] = command;
    out[2] = len as u8;
    out[3..3 + len].copy_from_slice(&payload[..len]);
    out
}

pub fn build_get_attributes_request() -> [u8; FEATURE_REPORT_SIZE] {
    build_feature_request(CMD_GET_ATTRIBUTES_VALUES, &[])
}

pub fn build_get_string_attribute_request(tag: u8) -> [u8; FEATURE_REPORT_SIZE] {
    let mut payload = [0u8; STRING_ATTRIBUTE_REQUEST_LEN];
    payload[0] = tag;
    build_feature_request(CMD_GET_STRING_ATTRIBUTE, &payload)
}

pub fn build_get_device_info_request(subcommand: u8) -> [u8; FEATURE_REPORT_SIZE] {
    build_feature_request(CMD_GET_DEVICE_INFO, &[subcommand])
}

pub fn build_clear_digital_mappings_request() -> [u8; FEATURE_REPORT_SIZE] {
    build_feature_request(CMD_CLEAR_DIGITAL_MAPPINGS, &[])
}

pub fn build_set_default_digital_mappings_request() -> [u8; FEATURE_REPORT_SIZE] {
    build_feature_request(CMD_SET_DEFAULT_DIGITAL_MAPPINGS, &[])
}

pub fn build_load_default_settings_request() -> [u8; FEATURE_REPORT_SIZE] {
    build_feature_request(CMD_LOAD_DEFAULT_SETTINGS, &[])
}

pub fn build_disable_lizard_mode_request() -> [u8; FEATURE_REPORT_SIZE] {
    build_feature_request(CMD_SET_SETTINGS_VALUES, &[SETTING_LIZARD_MODE, 0, 0])
}

/// Builds the combined SC26 link setup / keep-alive or teardown restore feature report (`0x87`):
/// - Active (`active == true`): disables lizard mode (`9 = 0`) and sets IMU mode (`48 = 0x18`
///   when `imu_enabled`, else `0`), leaving `SETTING_STEAM_WATCHDOG_ENABLE` (`71`) untouched so
///   the firmware's lizard-mode safety watchdog stays enabled and recovers lizard mode if the app
///   crashes or loses the link.
/// - Teardown (`active == false`): re-enables lizard mode (`9 = 1`), turns off IMU (`48 = 0`),
///   and explicitly re-enables `SETTING_STEAM_WATCHDOG_ENABLE` (`71 = 1`).
pub fn build_link_settings_request(active: bool, imu_enabled: bool) -> [u8; FEATURE_REPORT_SIZE] {
    if active {
        let imu = if imu_enabled {
            IMU_MODE_GYRO_ACCEL
        } else {
            IMU_MODE_OFF
        }
        .to_le_bytes();
        build_feature_request(
            CMD_SET_SETTINGS_VALUES,
            &[SETTING_LIZARD_MODE, 0, 0, SETTING_IMU_MODE, imu[0], imu[1]],
        )
    } else {
        build_feature_request(
            CMD_SET_SETTINGS_VALUES,
            &[
                SETTING_LIZARD_MODE,
                1,
                0,
                SETTING_IMU_MODE,
                0,
                0,
                SETTING_STEAM_WATCHDOG_ENABLE,
                1,
                0,
            ],
        )
    }
}

pub fn build_set_imu_mode_request(enabled: bool) -> [u8; FEATURE_REPORT_SIZE] {
    let mode = if enabled {
        IMU_MODE_GYRO_ACCEL
    } else {
        IMU_MODE_OFF
    }
    .to_le_bytes();
    build_feature_request(
        CMD_SET_SETTINGS_VALUES,
        &[SETTING_IMU_MODE, mode[0], mode[1]],
    )
}

fn copy_printable_ascii(dst: &mut [u8; 16], src: &[u8]) -> bool {
    let mut tmp = [0u8; 16];
    let mut n = 0usize;
    for &b in src.iter().take(15) {
        if b == 0 {
            break;
        }
        if !(0x20..=0x7E).contains(&b) {
            return false;
        }
        tmp[n] = b;
        n += 1;
    }
    if n == 0 {
        return false;
    }
    *dst = tmp;
    true
}

/// Incrementally assembles a `0x5500_0008` [`SteamAttributes`] payload from physical SC26 HID
/// feature report replies (`0x83`, `0xAE`, `0xF2`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AttributesBuilder {
    attrs: SteamAttributes,
}

impl AttributesBuilder {
    pub fn new(controller: u8, transport: u8) -> Self {
        Self {
            attrs: SteamAttributes {
                controller,
                transport,
                ..Default::default()
            },
        }
    }

    pub fn for_pid(controller: u8, pid: u16) -> Option<Self> {
        Some(Self::new(controller, transport_for_pid(pid)?))
    }

    /// Parses a `CMD_GET_ATTRIBUTES_VALUES` (`0x83`) feature reply (`report[0] == 0x01`).
    pub fn apply_attributes_reply(&mut self, report: &[u8]) -> bool {
        if report.len() < 3
            || report[0] != FEATURES_REPORT_ID
            || report[1] != CMD_GET_ATTRIBUTES_VALUES
        {
            return false;
        }
        let len = usize::from(report[2]).min(report.len() - 3);
        let payload = &report[3..3 + len];
        let mut applied = false;
        for entry in payload.as_chunks::<5>().0 {
            let tag = entry[0];
            let value = u32::from_le_bytes([entry[1], entry[2], entry[3], entry[4]]);
            match tag {
                ATTR_FIRMWARE_BUILD_TIME => {
                    self.attrs.firmware_build_time = value;
                    self.attrs.valid_mask |= LI_SCATTR_FIRMWARE_BUILD_TIME;
                    applied = true;
                }
                ATTR_BOOTLOADER_BUILD_TIME => {
                    self.attrs.bootloader_build_time = value;
                    self.attrs.valid_mask |= LI_SCATTR_BOOTLOADER_BUILD_TIME;
                    applied = true;
                }
                ATTR_BOARD_REVISION => {
                    self.attrs.board_revision = value;
                    self.attrs.valid_mask |= LI_SCATTR_BOARD_REVISION;
                    applied = true;
                }
                ATTR_CAPABILITIES => {
                    self.attrs.capabilities = value;
                    self.attrs.valid_mask |= LI_SCATTR_CAPABILITIES;
                    applied = true;
                }
                ATTR_PRODUCT_ID | ATTR_CONNECTION_INTERVAL_US => {}
                _ => {}
            }
        }
        applied
    }

    /// Parses a `CMD_GET_STRING_ATTRIBUTE` (`0xAE`) feature reply (`0x00` board, `0x01` unit).
    pub fn apply_string_attribute_reply(&mut self, report: &[u8]) -> bool {
        if report.len() < 5
            || report[0] != FEATURES_REPORT_ID
            || report[1] != CMD_GET_STRING_ATTRIBUTE
        {
            return false;
        }
        let len = usize::from(report[2]).min(report.len() - 3);
        if len < 2 {
            return false;
        }
        let tag = report[3];
        let text = &report[4..3 + len];
        let ok = match tag {
            STRING_ATTR_BOARD_SERIAL => copy_printable_ascii(&mut self.attrs.board_serial, text),
            STRING_ATTR_UNIT_SERIAL => copy_printable_ascii(&mut self.attrs.unit_serial, text),
            _ => false,
        };
        if ok {
            self.attrs.valid_mask |= LI_SCATTR_SERIALS;
        }
        ok
    }

    /// Parses a `CMD_GET_DEVICE_INFO` (`0xF2`, subcommand `0`) feature reply.
    pub fn apply_device_info_reply(&mut self, report: &[u8]) -> bool {
        if report.len() < 44
            || report[0] != FEATURES_REPORT_ID
            || report[1] != CMD_GET_DEVICE_INFO
            || report[3] != 0
        {
            return false;
        }
        let fw = le_u32(report, 4);
        if fw != 0 {
            self.attrs.firmware_build_time = fw;
            self.attrs.valid_mask |= LI_SCATTR_FIRMWARE_BUILD_TIME;
        }
        let rev = le_u32(report, 8);
        if rev != 0 {
            self.attrs.board_revision = rev;
            self.attrs.valid_mask |= LI_SCATTR_BOARD_REVISION;
        }
        if copy_printable_ascii(&mut self.attrs.build_id, &report[12..28]) {
            self.attrs.valid_mask |= LI_SCATTR_BUILD_ID;
        }
        if copy_printable_ascii(&mut self.attrs.unit_serial, &report[28..44]) {
            self.attrs.valid_mask |= LI_SCATTR_SERIALS;
        }
        self.attrs.valid_mask != 0
    }

    pub fn build(&self) -> SteamAttributes {
        self.attrs
    }

    pub fn build_for_slot(&self, controller: u8) -> SteamAttributes {
        let mut attrs = self.attrs;
        attrs.controller = controller;
        attrs
    }

    pub fn encode_packet(&self) -> [u8; STEAM_ATTRIBUTES_BYTES] {
        self.attrs.encode()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_protocol::steam_controller::STEAM_ATTRIBUTES_MAGIC;

    #[test]
    fn detects_usb_and_puck_product_ids_and_transports() {
        assert!(is_sc26(0x28DE, 0x1302));
        assert!(is_sc26(0x28DE, 0x1304));
        assert!(is_sc26_puck(0x28DE, 0x1304));
        assert!(!is_sc26_puck(0x28DE, 0x1302));
        assert!(!is_sc26_puck(0x28DE, 0x1303));
        assert!(!is_sc26(0x28DE, 0x1205)); // Steam Deck
        assert!(!is_sc26(0x054C, 0x0CE6)); // DualSense
        assert_eq!(transport_for_pid(0x1302), Some(LI_SCATTR_TRANSPORT_USB));
        assert_eq!(transport_for_pid(0x1304), Some(LI_SCATTR_TRANSPORT_PUCK));
        assert_eq!(transport_for_pid(0x1205), None);
    }

    #[test]
    fn decodes_input_report_buttons_axes_trackpads_and_imu() {
        let mut raw = [0u8; INPUT_REPORT_SIZE];
        raw[0] = INPUT_REPORT_ID;
        raw[1] = 42;
        let bits = sc26_btn::A
            | sc26_btn::VIEW
            | sc26_btn::MENU
            | sc26_btn::R4
            | sc26_btn::L5
            | sc26_btn::QAM
            | sc26_btn::STEAM
            | sc26_btn::LEFT_GRIP_TOUCH
            | sc26_btn::RIGHT_GRIP_TOUCH
            | sc26_btn::LEFT_STICK_TOUCH
            | sc26_btn::RIGHT_STICK_TOUCH
            | sc26_btn::LEFT_PAD_TOUCH
            | sc26_btn::RIGHT_PAD_TOUCH
            | sc26_btn::LEFT_PAD_CLICK
            | sc26_btn::RIGHT_PAD_CLICK
            | sc26_btn::LEFT_TRIGGER_CLICK
            | sc26_btn::RIGHT_TRIGGER_CLICK;
        raw[2..6].copy_from_slice(&bits.to_le_bytes());
        raw[6..8].copy_from_slice(&32767i16.to_le_bytes()); // full LT
        raw[8..10].copy_from_slice(&16384i16.to_le_bytes()); // ~half RT
        raw[10..12].copy_from_slice(&1234i16.to_le_bytes());
        raw[12..14].copy_from_slice(&(-5678i16).to_le_bytes());
        raw[14..16].copy_from_slice(&(-32768i16).to_le_bytes());
        raw[16..18].copy_from_slice(&32767i16.to_le_bytes());
        // Left trackpad center-left, top, half pressure.
        raw[18..20].copy_from_slice(&(-16384i16).to_le_bytes());
        raw[20..22].copy_from_slice(&32767i16.to_le_bytes());
        raw[22..24].copy_from_slice(&16384u16.to_le_bytes());
        // Right trackpad right edge, bottom, full pressure.
        raw[24..26].copy_from_slice(&32767i16.to_le_bytes());
        raw[26..28].copy_from_slice(&(-32768i16).to_le_bytes());
        raw[28..30].copy_from_slice(&32767u16.to_le_bytes());
        raw[30..34].copy_from_slice(&99_000u32.to_le_bytes());
        // SC26 accel [x, -z, y]: 1g on Moonlight +Y -> sc26[2] = 16384; -1g on +Z -> sc26[1] = 16384.
        raw[34..36].copy_from_slice(&0i16.to_le_bytes());
        raw[36..38].copy_from_slice(&16384i16.to_le_bytes());
        raw[38..40].copy_from_slice(&16384i16.to_le_bytes());
        // SC26 gyro: +1000 dps on Moonlight X (sc26[0]=16384), +500 dps on Moonlight Z (sc26[1]=-8192).
        raw[40..42].copy_from_slice(&16384i16.to_le_bytes());
        raw[42..44].copy_from_slice(&(-8192i16).to_le_bytes());
        raw[44..46].copy_from_slice(&0i16.to_le_bytes());

        let decoded = decode_input_report(&raw).expect("valid 0x42 report");
        assert_eq!(decoded.sequence, 42);
        assert_eq!(
            decoded.buttons,
            button::A
                | button::PLAY
                | button::BACK
                | button::PADDLE1
                | button::PADDLE4
                | button::MISC
                | button::SPECIAL
                | sc::LEFT_GRIP_TOUCH_FLAG
                | sc::RIGHT_GRIP_TOUCH_FLAG
                | sc::LEFT_STICK_TOUCH_FLAG
                | sc::RIGHT_STICK_TOUCH_FLAG
                | sc::LEFT_PAD_CLICK_FLAG
                | sc::RIGHT_PAD_CLICK_FLAG
                | sc::LEFT_TRIGGER_CLICK_FLAG
                | sc::RIGHT_TRIGGER_CLICK_FLAG
        );
        assert_eq!(decoded.left_trigger, 255);
        assert_eq!(decoded.right_trigger, 128);
        assert_eq!(decoded.left_stick, (1234, -5678));
        assert_eq!(decoded.right_stick, (-32768, 32767));
        assert!(decoded.left_pad.touched);
        assert!((decoded.left_pad.x - 0.25).abs() < 0.001);
        assert!(decoded.left_pad.y < 0.001);
        assert!((decoded.left_pad.pressure - 0.5).abs() < 0.001);
        assert!(decoded.right_pad.touched);
        assert!((decoded.right_pad.x - 1.0).abs() < 0.001);
        assert!((decoded.right_pad.y - 1.0).abs() < 0.001);
        assert!((decoded.right_pad.pressure - 1.0).abs() < 0.001);
        assert_eq!(decoded.imu_timestamp, 99_000);
        assert!(decoded.accel_ms2[0].abs() < 0.001);
        assert!((decoded.accel_ms2[1] - 9.807).abs() < 0.01);
        assert!((decoded.accel_ms2[2] + 9.807).abs() < 0.01);
        assert!((decoded.gyro_dps[0] - 1000.0).abs() < 0.1);
        assert!(decoded.gyro_dps[1].abs() < 0.1);
        assert!((decoded.gyro_dps[2] - 500.0).abs() < 0.1);

        // Short or wrong report ID rejected.
        assert!(decode_input_report(&raw[..53]).is_none());
        let mut wrong_id = raw;
        wrong_id[0] = 0x43;
        assert!(decode_input_report(&wrong_id).is_none());
    }

    #[test]
    fn trackpad_tracker_emits_down_move_up_and_cancel_all_independently() {
        let mut tracker = TrackpadTracker::default();
        let left = TrackpadState {
            touched: true,
            x: 0.2,
            y: 0.3,
            pressure: 0.5,
        };
        let right = TrackpadState {
            touched: true,
            x: 0.8,
            y: 0.7,
            pressure: 0.9,
        };
        let evs = tracker.update(left, right);
        assert_eq!(evs[0].unwrap().event, touch_event::DOWN);
        assert_eq!(evs[0].unwrap().touchpad, 0);
        assert_eq!(evs[1].unwrap().event, touch_event::DOWN);
        assert_eq!(evs[1].unwrap().touchpad, 1);

        // Unchanged coordinates emit nothing.
        assert_eq!(tracker.update(left, right), [None, None]);

        // Left moves, right lifts.
        let left_moved = TrackpadState { x: 0.4, ..left };
        let evs = tracker.update(left_moved, TrackpadState::default());
        assert_eq!(evs[0].unwrap().event, touch_event::MOVE);
        assert_eq!(evs[1].unwrap().event, touch_event::UP);

        // Cancel clears only still-active left pad.
        let cancel = tracker.cancel_all();
        assert_eq!(cancel[0].unwrap().event, touch_event::CANCEL_ALL);
        assert!(cancel[1].is_none());
    }

    #[test]
    fn decodes_battery_reports_across_charge_states() {
        let mut raw = [0u8; BATTERY_REPORT_SIZE];
        raw[0] = BATTERY_REPORT_ID;
        for (charge, level, expected_state, expected_pct) in [
            (CHARGE_DISCHARGING, 77, battery_state::DISCHARGING, 77),
            (CHARGE_CHARGING, 50, battery_state::CHARGING, 50),
            (CHARGE_SRC_VALIDATE, 80, battery_state::NOT_CHARGING, 80),
            (CHARGE_DONE, 100, battery_state::FULL, 100),
            (CHARGE_RESET, 150, battery_state::UNKNOWN, 100),
        ] {
            raw[1] = charge;
            raw[2] = level;
            let b = decode_battery_report(&raw).unwrap();
            assert_eq!(
                b,
                BatteryReport {
                    state: expected_state,
                    percentage: expected_pct
                }
            );
        }
        assert!(decode_battery_report(&raw[..14]).is_none());
    }

    #[test]
    fn builds_steam_attributes_packet_from_feature_replies() {
        let mut builder = AttributesBuilder::for_pid(2, SC26_PUCK_PRODUCT_ID).unwrap();
        let mut attr_reply = [0u8; FEATURE_REPORT_SIZE];
        attr_reply[0] = FEATURES_REPORT_ID;
        attr_reply[1] = CMD_GET_ATTRIBUTES_VALUES;
        attr_reply[2] = 20;
        let entries = [
            (ATTR_FIRMWARE_BUILD_TIME, 0x6A4D_85E3u32),
            (ATTR_BOOTLOADER_BUILD_TIME, 0x68D2_F92Eu32),
            (ATTR_BOARD_REVISION, 0x4Au32),
            (ATTR_CAPABILITIES, 0x0001_0203u32),
        ];
        for (i, (tag, val)) in entries.into_iter().enumerate() {
            attr_reply[3 + i * 5] = tag;
            attr_reply[4 + i * 5..8 + i * 5].copy_from_slice(&val.to_le_bytes());
        }
        assert!(builder.apply_attributes_reply(&attr_reply));

        let mut dev_info = [0u8; FEATURE_REPORT_SIZE];
        dev_info[0] = FEATURES_REPORT_ID;
        dev_info[1] = CMD_GET_DEVICE_INFO;
        dev_info[2] = 41;
        dev_info[3] = 0;
        dev_info[12..24].copy_from_slice(b"26e1f7ef1955");
        dev_info[28..38].copy_from_slice(b"FXA1234567");
        assert!(builder.apply_device_info_reply(&dev_info));

        let mut board_serial = [0u8; FEATURE_REPORT_SIZE];
        board_serial[0] = FEATURES_REPORT_ID;
        board_serial[1] = CMD_GET_STRING_ATTRIBUTE;
        board_serial[2] = 20;
        board_serial[3] = STRING_ATTR_BOARD_SERIAL;
        board_serial[4..12].copy_from_slice(b"BX987654");
        assert!(builder.apply_string_attribute_reply(&board_serial));

        let packet = builder.encode_packet();
        assert_eq!(
            u32::from_be_bytes([packet[0], packet[1], packet[2], packet[3]]),
            80
        );
        assert_eq!(
            u32::from_le_bytes([packet[4], packet[5], packet[6], packet[7]]),
            STEAM_ATTRIBUTES_MAGIC
        );
        let decoded = SteamAttributes::decode(&packet).unwrap();
        assert_eq!(decoded.controller, 2);
        assert_eq!(decoded.transport, LI_SCATTR_TRANSPORT_PUCK);
        assert_eq!(decoded.firmware_build_time, 0x6A4D_85E3);
        assert_eq!(decoded.bootloader_build_time, 0x68D2_F92E);
        assert_eq!(decoded.board_revision, 0x4A);
        assert_eq!(decoded.capabilities, 0x0001_0203);
        assert_eq!(&decoded.build_id[..12], b"26e1f7ef1955");
        assert_eq!(&decoded.unit_serial[..10], b"FXA1234567");
        assert_eq!(&decoded.board_serial[..8], b"BX987654");
    }

    #[test]
    fn encodes_haptic_output_and_settings_feature_reports() {
        let haptic =
            SteamHaptic::new(0, &[0x80, 0, 0x10, 0, 0x34, 0x12, 0, 0x78, 0x56, 0]).unwrap();
        let (buf, len) = encode_haptic_output_report(&haptic).unwrap();
        assert_eq!(len, 10);
        assert_eq!(&buf[..len], haptic.report());

        let wrong_len = SteamHaptic::new(0, &[0x80, 1, 2]).unwrap();
        assert!(encode_haptic_output_report(&wrong_len).is_none());
        let unknown_id = SteamHaptic::new(0, &[0x99, 1, 2, 3]).unwrap();
        assert!(encode_haptic_output_report(&unknown_id).is_none());

        let triples = [[SETTING_LIZARD_MODE, 0, 0], [SETTING_IMU_MODE, 0x18, 0]];
        let settings = SteamSettings::new(1, STEAM_SETTINGS_SET_VALUES, &triples).unwrap();
        let feat = encode_settings_feature_report(&settings).unwrap();
        assert_eq!(feat[0], FEATURES_REPORT_ID);
        assert_eq!(feat[1], STEAM_SETTINGS_SET_VALUES);
        assert_eq!(feat[2], 6);
        assert_eq!(&feat[3..9], &[9, 0, 0, 48, 0x18, 0]);

        let defaults = SteamSettings::new(1, STEAM_SETTINGS_LOAD_DEFAULTS, &[]).unwrap();
        let feat = encode_settings_feature_report(&defaults).unwrap();
        assert_eq!(
            &feat[..3],
            &[FEATURES_REPORT_ID, STEAM_SETTINGS_LOAD_DEFAULTS, 0]
        );
    }

    #[test]
    fn isolates_0x40_0000_between_switch2_c_button_and_sc26_left_grip_touch() {
        let bit = BUTTON_C;
        assert_eq!(bit, sc::LEFT_GRIP_TOUCH_FLAG);
        assert_eq!(bit, 0x0040_0000);

        // Steam Controller (2026): always LeftGripTouch, preserved even without ControllerIdentityVersion.
        assert_eq!(
            classify_bit_400000(LI_CTYPE_STEAM, arrival_capabilities(true)),
            Bit400000Meaning::LeftGripTouch
        );
        assert_eq!(
            filter_button_flags(
                LI_CTYPE_STEAM,
                arrival_capabilities(true),
                bit | button::A,
                false
            ),
            bit | button::A
        );

        // Switch 2 Pro (Nintendo without grip sense): Switch2CButton, gated on ControllerIdentityVersion.
        assert_eq!(
            classify_bit_400000(controller_type::NINTENDO, capability::GYRO),
            Bit400000Meaning::Switch2CButton
        );
        assert_eq!(
            filter_button_flags(
                controller_type::NINTENDO,
                capability::GYRO,
                bit | button::A,
                false
            ),
            button::A
        );
        assert_eq!(
            filter_button_flags(
                controller_type::NINTENDO,
                capability::GYRO,
                bit | button::A,
                true
            ),
            bit | button::A
        );

        // Generic Xbox / PlayStation without grip sense: never leaks 0x40_0000.
        for kind in [
            controller_type::UNKNOWN,
            controller_type::XBOX,
            controller_type::PS,
        ] {
            assert_eq!(classify_bit_400000(kind, 0), Bit400000Meaning::Unused);
            assert_eq!(
                filter_button_flags(kind, 0, bit | button::B, true),
                button::B
            );
        }
    }

    #[test]
    fn preserves_0x4000_scoping_between_steam_attributes_and_ps_speaker() {
        assert_eq!(
            classify_cap_4000(LI_CTYPE_STEAM),
            Cap4000Meaning::SteamAttributes
        );
        assert_eq!(
            classify_cap_4000(CTYPE_PS),
            Cap4000Meaning::PlayStationSpeaker
        );
        assert_eq!(
            classify_cap_4000(controller_type::XBOX),
            Cap4000Meaning::Unused
        );

        let sc26_caps = arrival_capabilities(true);
        assert_ne!(sc26_caps & LI_CCAP_STEAM_ATTRIBUTES, 0);
        assert_eq!(scope_capabilities(LI_CTYPE_STEAM, sc26_caps), sc26_caps);

        // PlayStation keeps 0x4000 (speaker) but never advertises Steam haptics/settings.
        let ps_dirty = PS_SPEAKER_CAPABILITY
            | LI_CCAP_STEAM_HAPTIC
            | LI_CCAP_STEAM_SETTINGS
            | capability::RUMBLE;
        assert_eq!(
            scope_capabilities(CTYPE_PS, ps_dirty),
            PS_SPEAKER_CAPABILITY | capability::RUMBLE
        );

        // Xbox / Nintendo never advertise 0x4000 or Steam haptics/settings.
        assert_eq!(
            scope_capabilities(controller_type::XBOX, sc26_caps),
            sc26_caps & !(LI_CCAP_STEAM_ATTRIBUTES | LI_CCAP_STEAM_HAPTIC | LI_CCAP_STEAM_SETTINGS)
        );
    }

    #[test]
    fn bad_device_info_reply_does_not_clobber_valid_unit_serial() {
        let mut builder = AttributesBuilder::for_pid(0, SC26_USB_PRODUCT_ID).unwrap();
        let mut unit_reply = [0u8; FEATURE_REPORT_SIZE];
        unit_reply[0] = FEATURES_REPORT_ID;
        unit_reply[1] = CMD_GET_STRING_ATTRIBUTE;
        unit_reply[2] = 7;
        unit_reply[3] = STRING_ATTR_UNIT_SERIAL;
        unit_reply[4..10].copy_from_slice(b"GOOD01");
        assert!(builder.apply_string_attribute_reply(&unit_reply));
        assert_eq!(&builder.build().unit_serial[..6], b"GOOD01");

        // Follow-up 0xAE reply with non-ASCII / empty serial must keep GOOD01 intact.
        let mut bad_unit = [0u8; FEATURE_REPORT_SIZE];
        bad_unit[0] = FEATURES_REPORT_ID;
        bad_unit[1] = CMD_GET_STRING_ATTRIBUTE;
        bad_unit[2] = 7;
        bad_unit[3] = STRING_ATTR_UNIT_SERIAL;
        bad_unit[4] = 0x01; // non-printable control byte
        assert!(!builder.apply_string_attribute_reply(&bad_unit));
        assert_eq!(&builder.build().unit_serial[..6], b"GOOD01");

        // Follow-up 0xF2 reply with non-ASCII serial must also keep GOOD01 intact.
        let mut bad_info = [0u8; FEATURE_REPORT_SIZE];
        bad_info[0] = FEATURES_REPORT_ID;
        bad_info[1] = CMD_GET_DEVICE_INFO;
        bad_info[2] = 48;
        bad_info[28] = 0x01;
        builder.apply_device_info_reply(&bad_info);
        assert_eq!(&builder.build().unit_serial[..6], b"GOOD01");
        assert_ne!(builder.build().valid_mask & LI_SCATTR_SERIALS, 0);
    }

    #[test]
    fn detects_ble_product_id_and_decodes_wireless_0x45_and_timestamped_0x47_reports() {
        assert!(is_sc26(0x28DE, 0x1303));
        assert!(is_sc26_ble(0x28DE, 0x1303));
        assert!(!is_sc26_ble(0x28DE, 0x1302));
        assert_eq!(transport_for_pid(0x1303), Some(LI_SCATTR_TRANSPORT_BLE));
        assert_eq!(product_name(0x1303), "Steam Controller (Bluetooth)");

        // 46-byte wireless/BLE 0x45 input report.
        let mut r45 = [0u8; INPUT_REPORT_WIRELESS_SIZE];
        r45[0] = INPUT_REPORT_WIRELESS_ID;
        r45[1] = 7;
        let bits = sc26_btn::B | sc26_btn::LEFT_PAD_TOUCH | sc26_btn::RIGHT_GRIP_TOUCH;
        r45[2..6].copy_from_slice(&bits.to_le_bytes());
        r45[6..8].copy_from_slice(&32767i16.to_le_bytes());
        r45[18..20].copy_from_slice(&16384i16.to_le_bytes());
        r45[20..22].copy_from_slice(&(-16384i16).to_le_bytes());
        r45[22..24].copy_from_slice(&16384u16.to_le_bytes());
        r45[40..42].copy_from_slice(&16384i16.to_le_bytes()); // +1000 dps gyro X

        let d45 = decode_input_report(&r45).expect("0x45 decoded");
        assert_eq!(d45.sequence, 7);
        assert_eq!(d45.buttons, button::B | sc::RIGHT_GRIP_TOUCH_FLAG);
        assert_eq!(d45.left_trigger, 255);
        assert!(d45.left_pad.touched);
        assert!((d45.left_pad.x - 0.75).abs() < 0.001);
        assert!((d45.left_pad.y - 0.75).abs() < 0.001);
        assert!((d45.gyro_dps[0] - 1000.0).abs() < 0.1);
        // ID-less 45-byte payload matches identical decoding.
        assert_eq!(decode_input_payload(&r45[1..], false), Some(d45));
        assert!(decode_input_report(&r45[..45]).is_none());

        // 46-byte timestamped 0x47 report: pads shifted by +2 bytes.
        let mut r47 = [0u8; INPUT_REPORT_WIRELESS_SIZE];
        r47[0] = INPUT_REPORT_TIMESTAMPED_ID;
        r47[1] = 8;
        let bits47 = sc26_btn::Y | sc26_btn::RIGHT_PAD_TOUCH;
        r47[2..6].copy_from_slice(&bits47.to_le_bytes());
        // Pad timestamp at [18..20], left pad at [20..26], right pad at [26..32], imu_ts at [32..34].
        r47[26..28].copy_from_slice(&(-32768i16).to_le_bytes()); // right pad x = 0.0
        r47[28..30].copy_from_slice(&32767i16.to_le_bytes()); // right pad y = 0.0
        r47[30..32].copy_from_slice(&32767u16.to_le_bytes()); // right pad p = 1.0
        r47[32..34].copy_from_slice(&0x1234u16.to_le_bytes());
        r47[38..40].copy_from_slice(&16384i16.to_le_bytes()); // accel +1g on Moonlight Y
        let d47 = decode_input_report(&r47).expect("0x47 decoded");
        assert_eq!(d47.buttons, button::Y);
        assert!(d47.right_pad.touched);
        assert!(d47.right_pad.x < 0.001);
        assert!(d47.right_pad.y < 0.001);
        assert!((d47.right_pad.pressure - 1.0).abs() < 0.001);
        assert_eq!(d47.imu_timestamp, 0x1234);
        assert!((d47.accel_ms2[1] - 9.807).abs() < 0.01);

        // Wireless connect/disconnect events and ID-less BLE battery.
        assert_eq!(
            decode_wireless_event(&[WIRELESS_EVENT_REPORT_ID, WIRELESS_EVENT_DISCONNECT]),
            Some(WirelessEvent::Disconnected)
        );
        assert_eq!(
            decode_wireless_event(&[WIRELESS_EVENT_ALT_REPORT_ID, WIRELESS_EVENT_CONNECT]),
            Some(WirelessEvent::Connected)
        );
        assert_eq!(
            decode_battery_payload(&[CHARGE_DISCHARGING, 64]),
            Some(BatteryReport {
                state: battery_state::DISCHARGING,
                percentage: 64
            })
        );
    }

    #[test]
    fn filters_reserved_ble_settings_and_builds_link_keepalive() {
        for id in HOST_SETTINGS_RESERVED {
            assert!(is_host_setting_reserved(id));
        }
        assert!(!is_host_setting_reserved(10)); // non-reserved host setting

        let all_reserved = SteamSettings::new(
            0,
            STEAM_SETTINGS_SET_VALUES,
            &[
                [SETTING_LIZARD_MODE, 1, 0],
                [SETTING_IMU_MODE, 0, 0],
                [SETTING_STEAM_WATCHDOG_ENABLE, 1, 0],
                [SETTING_WIRELESS_PACKET_VERSION, 2, 0],
                [SETTING_LEFT_TRACKPAD_CLICK_PRESSURE, 0xFF, 0xFF],
                [SETTING_RIGHT_TRACKPAD_CLICK_PRESSURE, 0xFF, 0xFF],
            ],
        )
        .unwrap();
        assert!(encode_filtered_settings_feature_report(&all_reserved).is_none());

        let mixed = SteamSettings::new(
            0,
            STEAM_SETTINGS_SET_VALUES,
            &[
                [SETTING_LIZARD_MODE, 1, 0],
                [45, 0x34, 0x12], // e.g. LED / haptic setting kept
                [SETTING_STEAM_WATCHDOG_ENABLE, 1, 0],
            ],
        )
        .unwrap();
        let feat = encode_filtered_settings_feature_report(&mixed).expect("one triple kept");
        assert_eq!(feat[0], FEATURES_REPORT_ID);
        assert_eq!(feat[1], STEAM_SETTINGS_SET_VALUES);
        assert_eq!(feat[2], 3);
        assert_eq!(&feat[3..6], &[45, 0x34, 0x12]);

        let keepalive = build_link_settings_request(true, true);
        assert_eq!(keepalive[0], FEATURES_REPORT_ID);
        assert_eq!(keepalive[1], CMD_SET_SETTINGS_VALUES);
        assert_eq!(keepalive[2], 6);
        assert_eq!(
            &keepalive[3..9],
            &[SETTING_LIZARD_MODE, 0, 0, SETTING_IMU_MODE, 0x18, 0]
        );
        // Active link settings must never disable SETTING_STEAM_WATCHDOG_ENABLE (71).
        for triple in keepalive[3..3 + usize::from(keepalive[2])]
            .as_chunks::<3>()
            .0
        {
            assert_ne!(
                triple[0], SETTING_STEAM_WATCHDOG_ENABLE,
                "active link settings must not clear firmware watchdog"
            );
        }

        let keepalive_no_imu = build_link_settings_request(true, false);
        assert_eq!(keepalive_no_imu[2], 6);
        assert_eq!(
            &keepalive_no_imu[3..9],
            &[SETTING_LIZARD_MODE, 0, 0, SETTING_IMU_MODE, 0, 0]
        );

        let restore = build_link_settings_request(false, false);
        assert_eq!(restore[0], FEATURES_REPORT_ID);
        assert_eq!(restore[1], CMD_SET_SETTINGS_VALUES);
        assert_eq!(restore[2], 9);
        assert_eq!(
            &restore[3..12],
            &[
                SETTING_LIZARD_MODE,
                1,
                0,
                SETTING_IMU_MODE,
                0,
                0,
                SETTING_STEAM_WATCHDOG_ENABLE,
                1,
                0
            ]
        );
    }
}
