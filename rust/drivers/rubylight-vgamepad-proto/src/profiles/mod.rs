// Copyright (c) 2026 Chase Payne
// SPDX-License-Identifier: MIT
//
// Ported from Nonary/libvirtualgamepad driver/src/profile.h and profile.cpp.
// Adapted for Rubylight by RamazanKara (https://github.com/RamazanKara/Rubylight).

//! Portable virtual gamepad profiles, HID descriptors, input/output codecs,
//! and DirectInput force feedback.

pub mod dualsense;
pub mod dualshock4;
pub mod generic;
pub mod pid_ff;
pub mod steam_controller;
pub mod switch_pro;
pub mod vhid_input;
pub mod xbox_one;
pub mod xbox_series;

use crate::protocol::Profile;

const HID_DS4_HARDWARE_IDS: &[u16] = utf16_slice!(b"HID\\VID_054C&PID_09CC\0\0");
const HID_DS5_HARDWARE_IDS: &[u16] = utf16_slice!(b"HID\\VID_054C&PID_0CE6\0\0");
const HID_SWITCH_HARDWARE_IDS: &[u16] = utf16_slice!(b"HID\\VID_057E&PID_2009\0\0");
const HID_SWITCH_JOYCON_LEFT_HARDWARE_IDS: &[u16] = utf16_slice!(b"HID\\VID_057E&PID_2006\0\0");
const HID_SWITCH_JOYCON_RIGHT_HARDWARE_IDS: &[u16] = utf16_slice!(b"HID\\VID_057E&PID_2007\0\0");
const HID_SC26_HARDWARE_IDS: &[u16] = utf16_slice!(b"HID\\VID_28DE&PID_1302\0\0");

macro_rules! utf16_slice {
    ($bytes:literal) => {{
        const LEN: usize = $bytes.len();
        const ARR: [u16; LEN] = {
            let mut out = [0u16; LEN];
            let mut i = 0;
            while i < LEN {
                out[i] = $bytes[i] as u16;
                i += 1;
            }
            out
        };
        &ARR
    }};
}
use utf16_slice;

/// Metadata and HID descriptor for an implemented virtual gamepad profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileDefinition {
    pub id: Profile,
    pub report_descriptor: &'static [u8],
    pub vendor_id: u16,
    pub product_id: u16,
    pub version_number: u16,
    pub force_feedback: bool,
    /// `REG_MULTI_SZ` UTF-16 code units (null-terminated list ending with an extra null).
    pub hardware_ids_utf16: &'static [u16],
}

pub const fn is_playstation(profile: Profile) -> bool {
    matches!(profile, Profile::DualShock4 | Profile::DualSense)
}

pub const fn is_xbox(profile: Profile) -> bool {
    matches!(profile, Profile::XboxSeries | Profile::XboxOne)
}

pub const fn is_steam_controller(profile: Profile) -> bool {
    matches!(profile, Profile::SteamController)
}

pub const fn is_switch(profile: Profile) -> bool {
    matches!(
        profile,
        Profile::SwitchPro | Profile::SwitchJoyConLeft | Profile::SwitchJoyConRight
    )
}

const XBOX_SERIES_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::XboxSeries,
    report_descriptor: xbox_series::DESCRIPTOR,
    vendor_id: xbox_series::VENDOR_ID,
    product_id: xbox_series::SERIES_PRODUCT_ID,
    version_number: xbox_series::SERIES_VERSION,
    force_feedback: false,
    hardware_ids_utf16: xbox_series::HARDWARE_IDS_UTF16,
};

const XBOX_ONE_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::XboxOne,
    report_descriptor: xbox_one::DESCRIPTOR,
    vendor_id: xbox_series::VENDOR_ID,
    product_id: xbox_one::PRODUCT_ID,
    version_number: xbox_one::VERSION,
    force_feedback: false,
    hardware_ids_utf16: xbox_one::HARDWARE_IDS_UTF16,
};

const DS4_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::DualShock4,
    report_descriptor: dualshock4::REPORT_DESCRIPTOR,
    vendor_id: dualshock4::VENDOR_ID,
    product_id: dualshock4::PRODUCT_ID,
    version_number: dualshock4::VERSION,
    force_feedback: false,
    hardware_ids_utf16: HID_DS4_HARDWARE_IDS,
};

const DS5_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::DualSense,
    report_descriptor: dualsense::REPORT_DESCRIPTOR,
    vendor_id: dualsense::VENDOR_ID,
    product_id: dualsense::PRODUCT_ID,
    version_number: dualsense::VERSION,
    force_feedback: false,
    hardware_ids_utf16: HID_DS5_HARDWARE_IDS,
};

const SWITCH_PRO_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::SwitchPro,
    report_descriptor: switch_pro::DESCRIPTOR,
    vendor_id: switch_pro::VENDOR_ID,
    product_id: switch_pro::PRODUCT_ID,
    version_number: switch_pro::VERSION,
    force_feedback: false,
    hardware_ids_utf16: HID_SWITCH_HARDWARE_IDS,
};

const SWITCH_JOYCON_LEFT_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::SwitchJoyConLeft,
    report_descriptor: switch_pro::DESCRIPTOR,
    vendor_id: switch_pro::VENDOR_ID,
    product_id: switch_pro::JOYCON_LEFT_PRODUCT_ID,
    version_number: switch_pro::VERSION,
    force_feedback: false,
    hardware_ids_utf16: HID_SWITCH_JOYCON_LEFT_HARDWARE_IDS,
};

const SWITCH_JOYCON_RIGHT_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::SwitchJoyConRight,
    report_descriptor: switch_pro::DESCRIPTOR,
    vendor_id: switch_pro::VENDOR_ID,
    product_id: switch_pro::JOYCON_RIGHT_PRODUCT_ID,
    version_number: switch_pro::VERSION,
    force_feedback: false,
    hardware_ids_utf16: HID_SWITCH_JOYCON_RIGHT_HARDWARE_IDS,
};

const STEAM_CONTROLLER_DEF: ProfileDefinition = ProfileDefinition {
    id: Profile::SteamController,
    report_descriptor: steam_controller::REPORT_DESCRIPTOR,
    vendor_id: steam_controller::VENDOR_ID,
    product_id: steam_controller::PRODUCT_ID,
    version_number: steam_controller::VERSION,
    force_feedback: false,
    hardware_ids_utf16: HID_SC26_HARDWARE_IDS,
};

/// Returns the shipped definition for `profile`, or `None` for reserved/unsupported profiles.
pub const fn find_profile(profile: Profile) -> Option<&'static ProfileDefinition> {
    match profile {
        Profile::GenericHid | Profile::GenericPid | Profile::Xbox360 => None,
        Profile::XboxOne => Some(&XBOX_ONE_DEF),
        Profile::XboxSeries => Some(&XBOX_SERIES_DEF),
        Profile::DualShock4 => Some(&DS4_DEF),
        Profile::DualSense => Some(&DS5_DEF),
        Profile::SwitchPro => Some(&SWITCH_PRO_DEF),
        Profile::SwitchJoyConLeft => Some(&SWITCH_JOYCON_LEFT_DEF),
        Profile::SwitchJoyConRight => Some(&SWITCH_JOYCON_RIGHT_DEF),
        Profile::SteamController => {
            if steam_controller::REPORT_DESCRIPTOR_IS_PROVISIONAL {
                None
            } else {
                Some(&STEAM_CONTROLLER_DEF)
            }
        }
    }
}

/// Computes the maximum HID report buffer size in bytes across all top-level collections
/// and report types (Input, Output, Feature), matching Windows `hidparse.sys` /
/// `vhf!PDO_GetMaxReportBufferLength` (each non-empty report includes its 1-byte report ID).
///
/// Returns `0` if `descriptor` is empty or malformed.
pub fn max_report_buffer_len(descriptor: &[u8]) -> usize {
    #[derive(Clone, Copy, Default)]
    struct GlobalState {
        report_id: u8,
        report_size: u32,
        report_count: u32,
    }

    let mut global = GlobalState::default();
    let mut stack = [GlobalState::default(); 8];
    let mut stack_len = 0usize;
    let mut depth = 0i32;
    let mut off = 0usize;
    let mut max_bytes = 0usize;

    let mut input_bits = [0u32; 256];
    let mut output_bits = [0u32; 256];
    let mut feature_bits = [0u32; 256];

    let flush_collection = |max_bytes: &mut usize,
                            input_bits: &mut [u32; 256],
                            output_bits: &mut [u32; 256],
                            feature_bits: &mut [u32; 256]| {
        for bits in input_bits
            .iter()
            .chain(output_bits.iter())
            .chain(feature_bits.iter())
        {
            if *bits > 0 {
                let bytes = (*bits as usize).div_ceil(8).saturating_add(1);
                if bytes > *max_bytes {
                    *max_bytes = bytes;
                }
            }
        }
        input_bits.fill(0);
        output_bits.fill(0);
        feature_bits.fill(0);
    };

    while off < descriptor.len() {
        let prefix = descriptor[off];
        off += 1;
        if prefix == 0xFE {
            if off + 2 > descriptor.len() {
                return 0;
            }
            let data_len = usize::from(descriptor[off]);
            off += 2;
            if off + data_len > descriptor.len() {
                return 0;
            }
            off += data_len;
            continue;
        }
        let len = if (prefix & 3) == 3 {
            4usize
        } else {
            usize::from(prefix & 3)
        };
        if off + len > descriptor.len() {
            return 0;
        }
        let mut value = 0u32;
        for j in 0..len {
            value |= u32::from(descriptor[off + j]) << (8 * j);
        }
        off += len;

        let ty = (prefix >> 2) & 0x03;
        let tag = (prefix >> 4) & 0x0F;
        match (ty, tag) {
            (1, 0x7) => global.report_size = value,
            (1, 0x8) => {
                if value > 255 {
                    return 0;
                }
                global.report_id = value as u8;
            }
            (1, 0x9) => global.report_count = value,
            (1, 0xA) => {
                if stack_len >= stack.len() {
                    return 0;
                }
                stack[stack_len] = global;
                stack_len += 1;
            }
            (1, 0xB) => {
                if stack_len == 0 {
                    return 0;
                }
                stack_len -= 1;
                global = stack[stack_len];
            }
            (0, 0xA) => {
                depth += 1;
            }
            (0, 0xC) => {
                depth -= 1;
                if depth < 0 {
                    return 0;
                }
                if depth == 0 {
                    flush_collection(
                        &mut max_bytes,
                        &mut input_bits,
                        &mut output_bits,
                        &mut feature_bits,
                    );
                }
            }
            (0, 0x8 | 0x9 | 0xB) => {
                if depth <= 0 {
                    return 0;
                }
                let bits = global.report_size.saturating_mul(global.report_count);
                let idx = usize::from(global.report_id);
                let target = match tag {
                    0x8 => &mut input_bits[idx],
                    0x9 => &mut output_bits[idx],
                    _ => &mut feature_bits[idx],
                };
                *target = target.saturating_add(bits);
            }
            _ => {}
        }
    }

    if depth != 0 || stack_len != 0 {
        return 0;
    }
    max_bytes
}

/// Bitmask of all public profiles accepted by [`find_profile`].
pub const fn available_profiles() -> u32 {
    let candidates = [
        Profile::GenericHid,
        Profile::GenericPid,
        Profile::Xbox360,
        Profile::XboxOne,
        Profile::XboxSeries,
        Profile::DualShock4,
        Profile::DualSense,
        Profile::SwitchPro,
        Profile::SwitchJoyConLeft,
        Profile::SwitchJoyConRight,
        Profile::SteamController,
    ];
    let mut mask = 0u32;
    let mut i = 0;
    while i < candidates.len() {
        if find_profile(candidates[i]).is_some() {
            mask |= candidates[i].bit();
        }
        i += 1;
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::DEVICE_INTERFACE_GUID;

    #[derive(Clone, Copy, Default)]
    struct ParsedReport {
        id: u8,
        input_bits: usize,
        output_bits: usize,
        feature_bits: usize,
        feature_page: u32,
        feature_usage: u32,
        feature_count: usize,
    }

    struct WalkSummary {
        reports: [ParsedReport; 64],
        report_count: usize,
        top_level_collections: usize,
        app_pages: [u32; 8],
    }

    fn walk_hid_descriptor(data: &[u8]) -> WalkSummary {
        let mut out = WalkSummary {
            reports: [ParsedReport::default(); 64],
            report_count: 0,
            top_level_collections: 0,
            app_pages: [0; 8],
        };
        let mut page = 0u32;
        let mut usage = 0u32;
        let mut id = 0u8;
        let mut size = 0usize;
        let mut count = 0usize;
        let mut depth = 0i32;
        let mut off = 0usize;

        while off < data.len() {
            let prefix = data[off];
            off += 1;
            assert_ne!(prefix, 0xFE, "unexpected long HID item");
            let len = if (prefix & 3) == 3 {
                4usize
            } else {
                usize::from(prefix & 3)
            };
            assert!(off + len <= data.len(), "truncated HID item at {off}");
            let mut value = 0u32;
            for j in 0..len {
                value |= u32::from(data[off + j]) << (8 * j);
            }
            off += len;

            let ty = (prefix >> 2) & 0x03;
            let tag = (prefix >> 4) & 0x0F;
            match (ty, tag) {
                (1, 0x0) => page = value,
                (1, 0x7) => size = value as usize,
                (1, 0x8) => id = value as u8,
                (1, 0x9) => count = value as usize,
                (2, 0x0) => usage = value,
                (0, 0xA) => {
                    if depth == 0 && out.top_level_collections < out.app_pages.len() {
                        out.app_pages[out.top_level_collections] = (page << 16) | usage;
                        out.top_level_collections += 1;
                    }
                    depth += 1;
                }
                (0, 0xC) => {
                    depth -= 1;
                    assert!(depth >= 0, "unbalanced End Collection");
                }
                (0, 0x8 | 0x9 | 0xB) => {
                    assert!(depth > 0, "main item outside collection");
                    let bits = size * count;
                    let idx = out.reports[..out.report_count]
                        .iter()
                        .position(|r| r.id == id)
                        .unwrap_or_else(|| {
                            let i = out.report_count;
                            out.reports[i].id = id;
                            out.report_count += 1;
                            i
                        });
                    match tag {
                        0x8 => out.reports[idx].input_bits += bits,
                        0x9 => out.reports[idx].output_bits += bits,
                        _ => {
                            out.reports[idx].feature_bits += bits;
                            out.reports[idx].feature_page = page;
                            out.reports[idx].feature_usage = usage;
                            out.reports[idx].feature_count = count;
                        }
                    }
                }
                _ => {}
            }
            if ty == 0 {
                usage = 0;
            }
        }
        assert_eq!(depth, 0, "unclosed collection");
        out
    }

    fn find_report(summary: &WalkSummary, id: u8) -> Option<ParsedReport> {
        summary.reports[..summary.report_count]
            .iter()
            .copied()
            .find(|r| r.id == id)
    }

    #[test]
    fn available_profiles_matches_upstream_six_profiles() {
        assert_eq!(available_profiles(), 0x617C);
        assert!(find_profile(Profile::GenericHid).is_none());
        assert!(find_profile(Profile::GenericPid).is_none());
        assert!(find_profile(Profile::Xbox360).is_none());
        assert!(find_profile(Profile::XboxOne).is_some());
        assert!(find_profile(Profile::XboxSeries).is_some());
        assert!(find_profile(Profile::DualShock4).is_some());
        assert!(find_profile(Profile::DualSense).is_some());
        assert!(find_profile(Profile::SwitchPro).is_some());
        assert!(find_profile(Profile::SwitchJoyConLeft).is_some());
        assert!(find_profile(Profile::SwitchJoyConRight).is_some());
        assert!(find_profile(Profile::SteamController).is_some());
        assert_ne!(
            DEVICE_INTERFACE_GUID, 0x27debbf5_1d1e_4e9c_906d_d104b1418b2b,
            "Rubylight interface GUID must stay distinct from Vibeshine's"
        );
    }

    #[test]
    fn shipped_profiles_use_valid_double_nul_terminated_multi_sz_hardware_ids() {
        for profile in [
            Profile::XboxOne,
            Profile::XboxSeries,
            Profile::DualShock4,
            Profile::DualSense,
            Profile::SwitchPro,
            Profile::SwitchJoyConLeft,
            Profile::SwitchJoyConRight,
            Profile::SteamController,
        ] {
            let def = find_profile(profile).unwrap();
            let hw = def.hardware_ids_utf16;
            assert!(hw.len() >= 4, "{profile:?} hardware IDs too short");
            assert_eq!(
                &hw[hw.len() - 2..],
                &[0, 0],
                "{profile:?} missing double NUL"
            );
            assert_ne!(
                hw[hw.len() - 3],
                0,
                "{profile:?} ends with empty string entry"
            );
            assert!(
                !hw[..hw.len() - 1].windows(2).any(|pair| pair == [0, 0]),
                "{profile:?} has premature double NUL"
            );
        }
    }

    #[test]
    fn all_descriptors_parse_with_exact_report_sizes_and_usages() {
        let xs = walk_hid_descriptor(xbox_series::DESCRIPTOR);
        assert_eq!(xs.top_level_collections, 1);
        assert_eq!(
            find_report(&xs, 1).unwrap().input_bits / 8 + 1,
            xbox_series::INPUT_REPORT_SIZE
        );
        assert_eq!(
            find_report(&xs, 3).unwrap().output_bits / 8 + 1,
            xbox_series::OUTPUT_REPORT_SIZE
        );

        let xo = walk_hid_descriptor(xbox_one::DESCRIPTOR);
        assert_eq!(xo.top_level_collections, 1);
        assert_eq!(
            find_report(&xo, 1).unwrap().input_bits / 8 + 1,
            xbox_one::INPUT_REPORT_SIZE
        );
        assert_eq!(
            find_report(&xo, 3).unwrap().output_bits / 8 + 1,
            xbox_series::OUTPUT_REPORT_SIZE
        );

        let ds4 = walk_hid_descriptor(dualshock4::REPORT_DESCRIPTOR);
        assert_eq!(find_report(&ds4, 1).unwrap().input_bits / 8 + 1, 64);
        assert_eq!(find_report(&ds4, 5).unwrap().output_bits / 8 + 1, 32);
        let a3 = find_report(&ds4, 0xA3).unwrap();
        assert_eq!(
            (a3.feature_page, a3.feature_usage, a3.feature_count),
            (0xFF80, 0x43, 48)
        );
        let p12 = find_report(&ds4, 0x12).unwrap();
        assert_eq!(
            (p12.feature_page, p12.feature_usage, p12.feature_count),
            (0xFF02, 0x21, 15)
        );
        let p14 = find_report(&ds4, 0x14).unwrap();
        assert_eq!(
            (p14.feature_page, p14.feature_usage, p14.feature_count),
            (0xFF05, 0x20, 16)
        );
        assert!(find_report(&ds4, 6).is_none());

        let ds5 = walk_hid_descriptor(dualsense::REPORT_DESCRIPTOR);
        assert_eq!(find_report(&ds5, 1).unwrap().input_bits / 8 + 1, 64);
        assert_eq!(find_report(&ds5, 2).unwrap().output_bits / 8 + 1, 48);
        let f85 = find_report(&ds5, 0x85).unwrap();
        assert_eq!(
            (f85.feature_page, f85.feature_usage, f85.feature_count),
            (0xFF00, 0x2D, 2)
        );

        let sw = walk_hid_descriptor(switch_pro::DESCRIPTOR);
        for id in [0x21u8, 0x30, 0x81] {
            assert_eq!(find_report(&sw, id).unwrap().input_bits / 8 + 1, 64);
        }
        for id in [0x01u8, 0x10, 0x80] {
            assert_eq!(find_report(&sw, id).unwrap().output_bits / 8 + 1, 64);
        }

        let sc = walk_hid_descriptor(steam_controller::REPORT_DESCRIPTOR);
        assert_eq!(sc.top_level_collections, 3);
        assert_eq!(&sc.app_pages[..3], &[0x0001_0002, 0x0001_0006, 0xFF00_0001]);
        for r in &sc.reports[..sc.report_count] {
            let bits = r.input_bits + r.output_bits + r.feature_bits;
            assert_eq!(bits % 8, 0);
            assert_eq!(
                steam_controller::report_size(r.id),
                bits / 8 + 1,
                "report {:#x}",
                r.id
            );
        }
        let table_count = (0u8..=255)
            .filter(|&id| steam_controller::report_size(id) != 0)
            .count();
        assert_eq!(table_count, sc.report_count);

        let pid = walk_hid_descriptor(pid_ff::PID_GAMEPAD_DESCRIPTOR);
        assert_eq!(pid.top_level_collections, 2);
        assert_eq!(pid.report_count, pid_ff::PID_REPORT_BITS.len());
        for want in pid_ff::PID_REPORT_BITS {
            let got = find_report(&pid, want.report_id).unwrap();
            assert_eq!(
                got.input_bits, want.input_bits,
                "pid input {}",
                want.report_id
            );
            assert_eq!(
                got.output_bits, want.output_bits,
                "pid output {}",
                want.report_id
            );
            assert_eq!(
                got.feature_bits, want.feature_bits,
                "pid feature {}",
                want.report_id
            );
        }
    }

    #[test]
    fn max_report_buffer_len_matches_vhf_for_all_descriptors() {
        assert_eq!(max_report_buffer_len(xbox_one::DESCRIPTOR), 16);
        assert_eq!(max_report_buffer_len(xbox_series::DESCRIPTOR), 17);
        assert_eq!(max_report_buffer_len(dualshock4::REPORT_DESCRIPTOR), 64);
        assert_eq!(max_report_buffer_len(dualsense::REPORT_DESCRIPTOR), 64);
        assert_eq!(max_report_buffer_len(switch_pro::DESCRIPTOR), 64);
        assert_eq!(
            max_report_buffer_len(steam_controller::REPORT_DESCRIPTOR),
            64
        );
        assert_eq!(
            max_report_buffer_len(vhid_input::KEYBOARD_REPORT_DESCRIPTOR),
            vhid_input::KEYBOARD_REPORT_BYTES
        );
        assert_eq!(
            max_report_buffer_len(vhid_input::MOUSE_REPORT_DESCRIPTOR),
            vhid_input::MOUSE_RELATIVE_REPORT_BYTES
        );
        let ptp = vhid_input::ptp_report_descriptor(0, 0);
        assert_eq!(
            max_report_buffer_len(&ptp),
            1 + vhid_input::PTP_CERTIFICATION_BLOB.len()
        );
        let pid_expected = pid_ff::PID_REPORT_BITS
            .iter()
            .flat_map(|r| [r.input_bits, r.output_bits, r.feature_bits])
            .filter(|&bits| bits > 0)
            .map(|bits| bits.div_ceil(8) + 1)
            .max()
            .unwrap();
        assert_eq!(
            max_report_buffer_len(pid_ff::PID_GAMEPAD_DESCRIPTOR),
            pid_expected
        );

        // Push/Pop restores report size/count and rounds odd bit totals up plus 1 report-ID byte.
        let push_pop_desc = [
            0x05, 0x01, 0x09, 0x05, 0xA1, 0x01, // Collection (Application)
            0x75, 0x08, 0x95, 0x04, // Report Size (8), Report Count (4)
            0xA4, // Push
            0x75, 0x01, 0x95, 0x03, 0x81, 0x02, // 3 input bits
            0xB4, // Pop -> Size (8), Count (4)
            0x81, 0x02, // +32 input bits = 35 bits -> ceil(35/8) + 1 = 6
            0xC0, // End Collection
        ];
        assert_eq!(max_report_buffer_len(&push_pop_desc), 6);

        // Empty or malformed descriptors return 0.
        assert_eq!(max_report_buffer_len(&[]), 0);
        assert_eq!(max_report_buffer_len(&[0xA1, 0x01]), 0); // unclosed collection
        assert_eq!(max_report_buffer_len(&[0xC0]), 0); // unbalanced End Collection
        assert_eq!(max_report_buffer_len(&[0xA1, 0x01, 0xA4, 0xC0]), 0); // unpopped Push
        assert_eq!(max_report_buffer_len(&[0xA1, 0x01, 0xB4, 0xC0]), 0); // Pop underflow
        assert_eq!(max_report_buffer_len(&[0x75]), 0); // truncated short item
        assert_eq!(max_report_buffer_len(&[0xFE, 0x04, 0x01, 0x00]), 0); // truncated long item
    }
}
