//! Direct `SDL_hid_*` driver for the physical Steam Controller (2026) over USB (`28de:1302`),
//! Bluetooth LE (`28de:1303`, HID-over-GATT), and its wireless puck (`28de:1304`) across Windows,
//! Linux, and macOS.
//!
//! Claims the vendor HID interface (`usage_page == 0xFF00` on Windows/macOS, or the controller
//! hidraw node on Linux), reads hardware firmware attributes (`0x5500_0008`), announces
//! `LI_CTYPE_STEAM` with full SC26 capabilities, streams buttons/sticks/triggers/dual-trackpad/
//! motion/battery reports (`0x42`, `0x45`, `0x47`), forwards host `0x5504` (`SteamHaptic`) and
//! `0x5505` (`SteamSettings`, filtering link-owned registers on BLE) directly back to hardware,
//! maintains the BLE lizard/watchdog keep-alive, and yields/resumes cleanly under
//! [`crate::usb_arbitration`].
//!
//! Bluetooth LE HID-over-GATT enumeration, `0x45`/`0x47` state handling, keep-alive, and reserved
//! settings filtering follow `jlobue10/moonlight-qt` (`steamcontrollerlink.cpp`, GPL-3.0).
//!
//! Submodules:
//! - [`mapping`]: protocol arrival spec, Moonlight/SDL mapping, synthetic SDL events, and HID
//!   hardware probe/lizard-mode helpers.
//! - [`hid`]: HID device/backend traits, interface filtering/deduplication, and macOS Input
//!   Monitoring failure tracking.
//! - [`backend`]: OS HID backends (`SDL_hid_*` for Windows/macOS and native `/dev/hidraw*` on Linux).
//! - [`controller`]: per-controller state, report decoding, motion pacing, and announcement.
//! - [`worker`]: background `nightjar-sc26` HID worker thread and per-device reader/writer actors.
//! - [`manager`], [`scan`], [`reports`]: [`Sc26Manager`] slot allocation, USB arbitration,
//!   sync/async scanning, report draining/flushing, and host-to-hardware feedback.

use std::time::Duration;

mod backend;
mod controller;
mod hid;
mod manager;
mod mapping;
mod reports;
mod scan;
mod worker;

#[cfg(target_os = "linux")]
pub use backend::LinuxHidrawBackend;
pub use backend::SdlHidBackend;
#[cfg(test)]
pub(crate) use backend::{
    linux_hidiocgfeature, linux_hidiocsfeature, parse_hex_interface, parse_hid_id_uevent,
};
pub(crate) use controller::Sc26Controller;
pub use controller::{
    Sc26Drained, Sc26MenuCursor, Sc26MenuMouseAction, Sc26PointerEvent, Sc26QueuedEvent,
};
#[cfg(test)]
pub(crate) use hid::is_macos_hid_permission_error;
pub use hid::{
    HidBackend, HidDevice, HidDeviceInfo, is_sc26_hid_ids, is_sc26_hid_interface,
    select_sc26_interfaces,
};
pub use manager::Sc26Manager;
pub use mapping::{SC26_JOYSTICK_ID_BASE, sc26_joystick_id};
pub(crate) use mapping::{
    Sc26ChordState, moonlight_buttons_to_sdl_mask, sc26_arrival_spec, sdl_button_bit_to_moonlight,
    synth_removed_event,
};

/// How often the manager rescans for hotplugged physical SC26 HID endpoints.
const RESCAN_INTERVAL: Duration = Duration::from_secs(1);
/// How often a Bluetooth LE SC26 link refreshes lizard-off / IMU settings.
const BLE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(1);
/// Upper bound on HID reports drained per tick so a flood never starves the event loop.
const MAX_REPORTS_PER_TICK: usize = 32;
/// Upper bound on buffered worker input reports if the UI/render loop stalls (lifecycle events are
/// never dropped).
const MAX_QUEUED_INPUT_EVENTS: usize = 128;
/// Upper bound on queued haptic output writes so slow links never build an unbounded backlog.
const MAX_QUEUED_HAPTIC_CMDS: usize = 32;
/// Sentinel slot index for an open wireless puck receiver with no linked controller (or an
/// over-capacity controller beyond `MAX_PADS`).
const UNASSIGNED_SLOT: u8 = u8::MAX;

fn macos_input_monitoring_notice() -> String {
    crate::strings::tr(
        "Allow Nightjar in System Settings › Privacy & Security › Input Monitoring, then reopen Nightjar to use your Steam Controller.",
    )
    .to_owned()
}

#[cfg(test)]
mod tests;
