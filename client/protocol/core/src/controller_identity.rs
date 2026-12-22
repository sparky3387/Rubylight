//! Controller identity: which physical controller a client's gamepad is (input packet magic
//! 0x55000080), and the C button of a Switch 2 controller.
//!
//! Moonlight's arrival packet says a controller's family (Xbox, PlayStation, Nintendo) but
//! not which model it is. A client that knows the USB vendor and product IDs sends them in a
//! [`ControllerIdentity`] on the controller's gamepad channel just before its arrival packet,
//! so the host reads both in order and can give a Switch 2 Pro Controller a matching virtual
//! one. Such a client also sends the Switch 2 controllers' C button as [`BUTTON_C`] in its
//! controller packets. It sends the identity only when the host's serverinfo has
//! [`SERVERINFO_FIELD`]; other hosts never see the packet. [`BUTTON_C`] is also a Steam
//! Controller's left grip touch, so a client keeps the flag for every host and drops only
//! its own C press from a host without the field.
//!
//! Layout (16 bytes): the big-endian length after the length field (12), the magic
//! (little-endian), then `controller u8`, `reserved u8` (0), `vendor u16 LE`, `product u16 LE`
//! and `reserved u16` (0).

/// Input packet magic of a [`ControllerIdentity`].
pub const CONTROLLER_IDENTITY_MAGIC: u32 = 0x5500_0080;
/// Size of a [`ControllerIdentity`], its 4-byte length included.
pub const CONTROLLER_IDENTITY_BYTES: usize = 16;
/// Serverinfo element: the host takes [`ControllerIdentity`] packets and [`BUTTON_C`].
pub const SERVERINFO_FIELD: &str = "ControllerIdentityVersion";
/// The version the host advertises in [`SERVERINFO_FIELD`].
pub const VERSION: u32 = 1;
/// Controller button flag of a Switch 2 controller's C button, after Moonlight's `MISC_FLAG`
/// (0x200000).
pub const BUTTON_C: u32 = 0x40_0000;
/// Nintendo's USB vendor ID.
pub const NINTENDO: u16 = 0x057E;
/// The Switch Joy-Con (L)'s Bluetooth/USB product ID.
pub const SWITCH_JOYCON_LEFT: u16 = 0x2006;
/// The Switch Joy-Con (R)'s Bluetooth/USB product ID.
pub const SWITCH_JOYCON_RIGHT: u16 = 0x2007;
/// Combined Switch Joy-Con (L/R) pair product ID (SDL / joycond / Android combined pairing).
pub const SWITCH_JOYCON_PAIR: u16 = 0x2008;
/// The Switch 2 Joy-Con (R)'s Bluetooth/USB product ID.
pub const SWITCH2_JOYCON_RIGHT: u16 = 0x2066;
/// The Switch 2 Joy-Con (L)'s Bluetooth/USB product ID.
pub const SWITCH2_JOYCON_LEFT: u16 = 0x2067;
/// The Switch 2 Pro Controller's USB product ID.
pub const SWITCH2_PRO: u16 = 0x2069;
/// Valve's USB vendor ID.
pub const VALVE: u16 = 0x28DE;
/// The Steam Deck's integrated controller USB product ID.
pub const STEAM_DECK: u16 = 0x1205;
/// The Steam Controller (2026)'s wired USB product ID.
pub const STEAM_CONTROLLER_2026_USB: u16 = 0x1302;
/// The Steam Controller (2026)'s Bluetooth LE product ID.
pub const STEAM_CONTROLLER_2026_BLE: u16 = 0x1303;
/// The Steam Controller (2026)'s 2.4 GHz wireless puck USB product ID.
pub const STEAM_CONTROLLER_2026_PUCK: u16 = 0x1304;
/// Controller numbers the protocol has.
const MAX_CONTROLLERS: u8 = 16;

/// Which controller a client's gamepad `controller` is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControllerIdentity {
    pub controller: u8,
    pub vendor: u16,
    pub product: u16,
}

/// Why [`ControllerIdentity::decode`] refused a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityError {
    /// Not [`CONTROLLER_IDENTITY_BYTES`] long, or its length field disagrees.
    Length,
    /// Another packet's magic.
    Magic { magic: u32 },
    /// A controller number past the 16 the protocol has.
    Controller { controller: u8 },
}

impl ControllerIdentity {
    /// Whether this is a Switch 2 Pro Controller.
    pub fn is_switch2_pro(&self) -> bool {
        is_switch2_pro(self.vendor, self.product)
    }

    /// Whether this is a Steam Deck's integrated controller.
    pub fn is_steam_deck(&self) -> bool {
        is_steam_deck(self.vendor, self.product)
    }

    /// Whether this is a physical Steam Controller (2026) over USB, BLE, or its wireless puck.
    pub fn is_steam_controller_2026(&self) -> bool {
        is_steam_controller_2026(self.vendor, self.product)
    }

    pub fn encode(&self) -> [u8; CONTROLLER_IDENTITY_BYTES] {
        let mut out = [0; CONTROLLER_IDENTITY_BYTES];
        out[..4].copy_from_slice(&((CONTROLLER_IDENTITY_BYTES - 4) as u32).to_be_bytes());
        out[4..8].copy_from_slice(&CONTROLLER_IDENTITY_MAGIC.to_le_bytes());
        out[8] = self.controller;
        out[10..12].copy_from_slice(&self.vendor.to_le_bytes());
        out[12..14].copy_from_slice(&self.product.to_le_bytes());
        out
    }

    /// A whole packet, its length field included. Reserved bytes are ignored.
    pub fn decode(b: &[u8]) -> Result<Self, IdentityError> {
        if b.len() != CONTROLLER_IDENTITY_BYTES
            || u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize != b.len() - 4
        {
            return Err(IdentityError::Length);
        }
        let magic = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        if magic != CONTROLLER_IDENTITY_MAGIC {
            return Err(IdentityError::Magic { magic });
        }
        if b[8] >= MAX_CONTROLLERS {
            return Err(IdentityError::Controller { controller: b[8] });
        }
        Ok(Self {
            controller: b[8],
            vendor: u16::from_le_bytes([b[10], b[11]]),
            product: u16::from_le_bytes([b[12], b[13]]),
        })
    }
}

/// Whether USB `vendor` and `product` are a Switch 2 Pro Controller.
pub fn is_switch2_pro(vendor: u16, product: u16) -> bool {
    vendor == NINTENDO && product == SWITCH2_PRO
}

/// Whether USB/Bluetooth `vendor` and `product` are an individual Nintendo Joy-Con (L)
/// (Switch 1 `0x2006` or Switch 2 `0x2067`).
pub fn is_switch_joycon_left(vendor: u16, product: u16) -> bool {
    vendor == NINTENDO && matches!(product, SWITCH_JOYCON_LEFT | SWITCH2_JOYCON_LEFT)
}

/// Whether USB/Bluetooth `vendor` and `product` are an individual Nintendo Joy-Con (R)
/// (Switch 1 `0x2007` or Switch 2 `0x2066`).
pub fn is_switch_joycon_right(vendor: u16, product: u16) -> bool {
    vendor == NINTENDO && matches!(product, SWITCH_JOYCON_RIGHT | SWITCH2_JOYCON_RIGHT)
}

/// Whether USB `vendor` and `product` are a Steam Deck's integrated controller.
pub fn is_steam_deck(vendor: u16, product: u16) -> bool {
    vendor == VALVE && product == STEAM_DECK
}

/// Whether USB `vendor` and `product` are a physical Steam Controller (2026)
/// over USB (`0x1302`), Bluetooth LE (`0x1303`), or its 2.4 GHz wireless puck (`0x1304`).
pub fn is_steam_controller_2026(vendor: u16, product: u16) -> bool {
    vendor == VALVE
        && matches!(
            product,
            STEAM_CONTROLLER_2026_USB | STEAM_CONTROLLER_2026_BLE | STEAM_CONTROLLER_2026_PUCK
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Switch 2 Pro Controller as controller 2, byte for byte.
    const CAPTURED: [u8; 16] = [
        0x00, 0x00, 0x00, 0x0c, 0x80, 0x00, 0x00, 0x55, 0x02, 0x00, 0x7e, 0x05, 0x69, 0x20, 0x00,
        0x00,
    ];

    #[test]
    fn a_switch2_pro_identity_round_trips_the_reference_bytes() {
        let identity = ControllerIdentity {
            controller: 2,
            vendor: NINTENDO,
            product: SWITCH2_PRO,
        };
        assert_eq!(identity.encode(), CAPTURED);
        assert_eq!(ControllerIdentity::decode(&CAPTURED), Ok(identity));
        assert!(identity.is_switch2_pro());
        assert!(!is_switch2_pro(NINTENDO, 0x2009));
        assert!(!is_switch2_pro(0x054c, SWITCH2_PRO));
    }

    #[test]
    fn valve_steam_deck_and_steam_controller_2026_identities_are_distinct() {
        let deck = ControllerIdentity {
            controller: 0,
            vendor: VALVE,
            product: STEAM_DECK,
        };
        assert!(deck.is_steam_deck());
        assert!(!deck.is_steam_controller_2026());
        for pid in [
            STEAM_CONTROLLER_2026_USB,
            STEAM_CONTROLLER_2026_BLE,
            STEAM_CONTROLLER_2026_PUCK,
        ] {
            let sc26 = ControllerIdentity {
                controller: 0,
                vendor: VALVE,
                product: pid,
            };
            assert!(sc26.is_steam_controller_2026(), "pid {pid:#x}");
            assert!(!sc26.is_steam_deck(), "pid {pid:#x}");
        }
        // Legacy 2015 Steam Controller (wired 0x1102 / dongle 0x1142) and non-Valve IDs are neither.
        for (vendor, product) in [
            (VALVE, 0x1102),
            (VALVE, 0x1142),
            (0x054C, STEAM_CONTROLLER_2026_PUCK),
            (NINTENDO, STEAM_DECK),
        ] {
            assert!(!is_steam_controller_2026(vendor, product));
            assert!(!is_steam_deck(vendor, product));
        }
    }

    #[test]
    fn malformed_identities_are_refused() {
        assert_eq!(
            ControllerIdentity::decode(&CAPTURED[..15]),
            Err(IdentityError::Length)
        );
        let mut length = CAPTURED;
        length[3] = 13;
        assert_eq!(
            ControllerIdentity::decode(&length),
            Err(IdentityError::Length)
        );
        let mut magic = CAPTURED;
        magic[4] = 0x0b;
        assert_eq!(
            ControllerIdentity::decode(&magic),
            Err(IdentityError::Magic { magic: 0x5500_000B })
        );
        let mut controller = CAPTURED;
        controller[8] = 16;
        assert_eq!(
            ControllerIdentity::decode(&controller),
            Err(IdentityError::Controller { controller: 16 })
        );
        // Reserved bytes are ignored, so later versions can use them.
        let mut reserved = CAPTURED;
        reserved[9] = 1;
        reserved[15] = 1;
        assert!(ControllerIdentity::decode(&reserved).is_ok());
    }

    #[test]
    fn individual_nintendo_joycon_identities_are_distinct_from_pro_and_pair() {
        assert!(is_switch_joycon_left(NINTENDO, SWITCH_JOYCON_LEFT));
        assert!(is_switch_joycon_left(NINTENDO, SWITCH2_JOYCON_LEFT));
        assert!(!is_switch_joycon_left(NINTENDO, SWITCH_JOYCON_RIGHT));
        assert!(!is_switch_joycon_left(NINTENDO, SWITCH_JOYCON_PAIR));
        assert!(!is_switch_joycon_left(NINTENDO, 0x2009));

        assert!(is_switch_joycon_right(NINTENDO, SWITCH_JOYCON_RIGHT));
        assert!(is_switch_joycon_right(NINTENDO, SWITCH2_JOYCON_RIGHT));
        assert!(!is_switch_joycon_right(NINTENDO, SWITCH_JOYCON_LEFT));
        assert!(!is_switch_joycon_right(NINTENDO, SWITCH_JOYCON_PAIR));
        assert!(!is_switch_joycon_right(0x054C, SWITCH_JOYCON_RIGHT));
    }

    #[test]
    fn the_c_button_follows_moonlights_last_flag() {
        assert_eq!(BUTTON_C, 0x20_0000 << 1);
    }
}
