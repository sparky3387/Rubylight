//! Pure Steam Controller haptic report (`0x80`/`0x81`/`0x82`) decoder shared by Nightjar clients.
//!
//! Ported and adapted from `rust/core/input-policy/src/steam_feedback.rs`, providing both:
//! - Controller-motor rumble synthesis (`SteamRumble`, `SteamPads`, [`MotorSynthesis`]) for
//!   non-SC26 physical controllers (Xbox, DualSense, Switch Pro, MFi/companion rumble grips), and
//! - Crisp phone/tablet LRA [`DeviceHapticEvent`] decoding distinguishing one-shot ticks/clicks
//!   and short `0x81` pulses from sustained continuous vibration and explicit stops.

use super::MAX_GAMEPADS;

/// Bitmask for the left pad / low-frequency rumble motor.
pub const LEFT: u8 = 1;
/// Bitmask for the right pad / high-frequency rumble motor.
pub const RIGHT: u8 = 2;

/// Minimum hold (ms) for an ERM controller motor to spin up on a short `0x81` UI pulse.
pub const MIN_MOTOR_HOLD_MS: u32 = 50;
/// Hold (ms) for `0x82` tick/click commands on ERM controller motors, outlasting Steam's 100 ms re-sends.
pub const CLICK_MOTOR_HOLD_MS: u32 = 150;
/// Safety timeout (ms) for `0x80` rumble reports when re-sends stop or a zero report is lost.
pub const RUMBLE_TIMEOUT_MS: u32 = 200;
/// Maximum hold (ms) for any synthesized continuous haptic or long `0x81` pulse train.
pub const MAX_HOLD_MS: u32 = 10_000;

/// Crisp Android phone LRA pulse duration (ms) for a `0x82` tick (command 1).
pub const DEVICE_TICK_MS: u16 = 10;
/// Crisp Android phone LRA pulse duration (ms) for a `0x82` click (command 2).
pub const DEVICE_CLICK_MS: u16 = 18;
/// Minimum Android phone LRA one-shot duration (ms) for a short `0x81` pulse.
pub const DEVICE_MIN_PULSE_MS: u16 = 12;
/// Maximum `0x81` pulse-train duration (microseconds) classified as a crisp one-shot LRA pulse.
pub const DEVICE_SHORT_PULSE_MAX_US: u64 = 80_000;

/// Tactile shape of a crisp one-shot phone/tablet LRA impulse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevicePulseKind {
    /// `0x82` command 1 (light tick).
    Tick,
    /// `0x82` command 2 (crisp click).
    Click,
    /// Short `0x81` pulse train (`<= 80 ms`).
    Pulse,
}

/// Decoded phone/tablet LRA vibration action for one Steam haptic report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceHapticEvent {
    /// Stop active Steam haptic vibration (`0x82` off, `0x81` repeat/on == 0, `0x80` (0, 0)).
    Stop,
    /// Short tactile impulse (tick, click, or short `0x81` pulse).
    Pulse {
        duration_ms: u16,
        amplitude: u8,
        kind: DevicePulseKind,
    },
    /// Sustained vibration (`0x80` rumble, `0x82` tone/rumble/noise, or long `0x81` pulse train).
    Continuous { amplitude: u8, hold_ms: u32 },
}

/// Controller-motor synthesis parameters decoded from one Steam haptic report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotorSynthesis {
    /// Addressed sides bitmask (`LEFT`, `RIGHT`, or `LEFT | RIGHT`).
    pub sides: u8,
    /// Left / low-frequency motor magnitude (`0..=65535`).
    pub low: u16,
    /// Right / high-frequency motor magnitude (`0..=65535`).
    pub high: u16,
    /// Hold duration in milliseconds (`0` for stop).
    pub hold_ms: u32,
}

/// Stateless decoding of a raw Steam Controller haptic output report (`0x80`/`0x81`/`0x82`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedSteamHaptic {
    pub motor: MotorSynthesis,
    pub device: DeviceHapticEvent,
}

/// Decodes a raw Steam Controller haptic report (`0x80` rumble, `0x81` pulse, `0x82` command).
///
/// Returns `None` for empty, short, unrenderable (`0x83`/`0x84`/`0x85`, scripts, sweeps, unknown
/// commands), or invalid-side reports.
pub fn decode_steam_haptic(report: &[u8]) -> Option<DecodedSteamHaptic> {
    let &report_id = report.first()?;
    match report_id {
        // Rumble: type u8, intensity u16, left {speed u16, gain s8}, right {speed u16, gain s8}.
        0x80 if report.len() >= 10 => {
            let low = le16(report, 4);
            let high = le16(report, 7);
            if low == 0 && high == 0 {
                Some(DecodedSteamHaptic {
                    motor: MotorSynthesis {
                        sides: LEFT | RIGHT,
                        low: 0,
                        high: 0,
                        hold_ms: 0,
                    },
                    device: DeviceHapticEvent::Stop,
                })
            } else {
                Some(DecodedSteamHaptic {
                    motor: MotorSynthesis {
                        sides: LEFT | RIGHT,
                        low,
                        high,
                        hold_ms: RUMBLE_TIMEOUT_MS,
                    },
                    device: DeviceHapticEvent::Continuous {
                        amplitude: u16_to_amplitude(low.max(high)),
                        hold_ms: RUMBLE_TIMEOUT_MS,
                    },
                })
            }
        }
        // Pulse: side u8 (1=left, 0=right, 2=both), on_us u16, off_us u16, repeat u16.
        0x81 if report.len() >= 8 => {
            let mask = sides(0x81, report[1]);
            if mask == 0 {
                return None;
            }
            let on = u64::from(le16(report, 2));
            let off = u64::from(le16(report, 4));
            let repeat = u64::from(le16(report, 6));
            if repeat == 0 || on == 0 {
                return Some(DecodedSteamHaptic {
                    motor: MotorSynthesis {
                        sides: mask,
                        low: 0,
                        high: 0,
                        hold_ms: 0,
                    },
                    device: DeviceHapticEvent::Stop,
                });
            }
            let period = on + off;
            let mag = ((on * 65535) / period) as u16;
            let train_us = repeat.saturating_mul(period);
            let motor_hold_ms = (train_us / 1000)
                .clamp(u64::from(MIN_MOTOR_HOLD_MS), u64::from(MAX_HOLD_MS))
                as u32;
            let low = if mask & LEFT != 0 { mag } else { 0 };
            let high = if mask & RIGHT != 0 { mag } else { 0 };
            let amplitude = u16_to_amplitude(mag.max(1));
            let device = if train_us <= DEVICE_SHORT_PULSE_MAX_US {
                let duration_ms = train_us
                    .div_ceil(1000)
                    .clamp(u64::from(DEVICE_MIN_PULSE_MS), 80)
                    as u16;
                DeviceHapticEvent::Pulse {
                    duration_ms,
                    amplitude,
                    kind: DevicePulseKind::Pulse,
                }
            } else {
                let hold_ms = (train_us / 1000).clamp(80, u64::from(MAX_HOLD_MS)) as u32;
                DeviceHapticEvent::Continuous { amplitude, hold_ms }
            };
            Some(DecodedSteamHaptic {
                motor: MotorSynthesis {
                    sides: mask,
                    low,
                    high,
                    hold_ms: motor_hold_ms,
                },
                device,
            })
        }
        // Command: side u8 (0=left, 1=right, 2=both), command u8 (0 off, 1 tick, 2 click,
        // 3 tone, 4 rumble, 5 noise), gain_db s8.
        0x82 if report.len() >= 4 => {
            let mask = sides(0x82, report[1]);
            if mask == 0 {
                return None;
            }
            let command = report[2];
            let gain_db = report[3] as i8;
            match command {
                0 => Some(DecodedSteamHaptic {
                    motor: MotorSynthesis {
                        sides: mask,
                        low: 0,
                        high: 0,
                        hold_ms: 0,
                    },
                    device: DeviceHapticEvent::Stop,
                }),
                1 | 2 => {
                    let mag = magnitude_from_db(gain_db);
                    if mag == 0 {
                        return Some(DecodedSteamHaptic {
                            motor: MotorSynthesis {
                                sides: mask,
                                low: 0,
                                high: 0,
                                hold_ms: 0,
                            },
                            device: DeviceHapticEvent::Stop,
                        });
                    }
                    let low = if mask & LEFT != 0 { mag } else { 0 };
                    let high = if mask & RIGHT != 0 { mag } else { 0 };
                    let (duration_ms, kind) = if command == 1 {
                        (DEVICE_TICK_MS, DevicePulseKind::Tick)
                    } else {
                        (DEVICE_CLICK_MS, DevicePulseKind::Click)
                    };
                    Some(DecodedSteamHaptic {
                        motor: MotorSynthesis {
                            sides: mask,
                            low,
                            high,
                            hold_ms: CLICK_MOTOR_HOLD_MS,
                        },
                        device: DeviceHapticEvent::Pulse {
                            duration_ms,
                            amplitude: u16_to_amplitude(mag),
                            kind,
                        },
                    })
                }
                3..=5 => {
                    let mag = magnitude_from_db(gain_db);
                    if mag == 0 {
                        return Some(DecodedSteamHaptic {
                            motor: MotorSynthesis {
                                sides: mask,
                                low: 0,
                                high: 0,
                                hold_ms: 0,
                            },
                            device: DeviceHapticEvent::Stop,
                        });
                    }
                    let low = if mask & LEFT != 0 { mag } else { 0 };
                    let high = if mask & RIGHT != 0 { mag } else { 0 };
                    Some(DecodedSteamHaptic {
                        motor: MotorSynthesis {
                            sides: mask,
                            low,
                            high,
                            hold_ms: MAX_HOLD_MS,
                        },
                        device: DeviceHapticEvent::Continuous {
                            amplitude: u16_to_amplitude(mag),
                            hold_ms: MAX_HOLD_MS,
                        },
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Motor {
    magnitude: u16,
    /// `None` only while stopped: every non-zero magnitude expires at `until_ms`.
    until_ms: Option<u64>,
}

impl Motor {
    fn at(&self, now_ms: u64) -> u16 {
        if self.until_ms.is_none_or(|until| now_ms < until) {
            self.magnitude
        } else {
            0
        }
    }
}

/// One controller's synthesized rumble state: left pad drives the low-frequency motor, right pad
/// drives the high-frequency motor, each with independent expiry deadlines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SteamRumble {
    left: Motor,
    right: Motor,
}

impl SteamRumble {
    /// Folds a raw Steam haptic report in at `now_ms`. Returns the addressed sides bitmask
    /// (`LEFT`, `RIGHT`, or `LEFT | RIGHT`), or `0` if ignored.
    pub fn apply(&mut self, report: &[u8], now_ms: u64) -> u8 {
        let Some(decoded) = decode_steam_haptic(report) else {
            return 0;
        };
        let m = decoded.motor;
        if m.sides & LEFT != 0 {
            self.left = if m.low == 0 || m.hold_ms == 0 {
                Motor::default()
            } else {
                Motor {
                    magnitude: m.low,
                    until_ms: Some(now_ms.saturating_add(u64::from(m.hold_ms))),
                }
            };
        }
        if m.sides & RIGHT != 0 {
            self.right = if m.high == 0 || m.hold_ms == 0 {
                Motor::default()
            } else {
                Motor {
                    magnitude: m.high,
                    until_ms: Some(now_ms.saturating_add(u64::from(m.hold_ms))),
                }
            };
        }
        m.sides
    }

    /// Returns the active `(low, high)` motor magnitudes at `now_ms`.
    pub fn rumble(&self, now_ms: u64) -> (u16, u16) {
        (self.left.at(now_ms), self.right.at(now_ms))
    }

    /// Returns the earliest timestamp after `now_ms` when a running motor expires.
    pub fn deadline_ms(&self, now_ms: u64) -> Option<u64> {
        [self.left, self.right]
            .into_iter()
            .filter(|motor| motor.magnitude != 0)
            .filter_map(|motor| motor.until_ms)
            .filter(|&until| until > now_ms)
            .min()
    }
}

/// Per-slot synthesized Steam rumble tracker across all 16 controller slots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SteamPads {
    pads: [SteamRumble; MAX_GAMEPADS],
    sent: [(u16, u16); MAX_GAMEPADS],
}

impl SteamPads {
    /// Folds a report for `controller` at `now_ms`; slots `>= 16` are ignored.
    pub fn apply(&mut self, controller: u16, report: &[u8], now_ms: u64) -> u8 {
        if let Some(pad) = self.pads.get_mut(usize::from(controller)) {
            pad.apply(report, now_ms)
        } else {
            0
        }
    }

    /// Stops every controller outside the `active` bitmask and drops its pending holds.
    pub fn retain(&mut self, active: u16) {
        for (id, pad) in self.pads.iter_mut().enumerate() {
            if active & (1 << id) == 0 {
                *pad = SteamRumble::default();
            }
        }
    }

    /// Clears all pending holds across all slots (stops arrive via [`Self::changes`]).
    pub fn clear(&mut self) {
        self.retain(0);
    }

    /// Returns `(controller, low, high)` for every slot whose motors changed since the last call.
    pub fn changes(&mut self, now_ms: u64) -> Vec<(u16, u16, u16)> {
        let mut out = Vec::new();
        for (id, (pad, sent)) in self.pads.iter().zip(&mut self.sent).enumerate() {
            let rumble = pad.rumble(now_ms);
            if rumble != *sent {
                *sent = rumble;
                out.push((id as u16, rumble.0, rumble.1));
            }
        }
        out
    }

    /// Returns the earliest upcoming motor-hold expiry across all slots after `now_ms`.
    pub fn next_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        self.pads
            .iter()
            .filter_map(|pad| pad.deadline_ms(now_ms))
            .min()
    }
}

fn le16(report: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([report[at], report[at + 1]])
}

/// The two report families number their sides the opposite way round, as captured from Steam
/// driving the real unit: `0x81` side 1 is left, `0x82` side 0 is left, and side 2 is both.
pub fn sides(report: u8, side: u8) -> u8 {
    match side {
        2 => LEFT | RIGHT,
        0 | 1 if (report == 0x82) == (side == 0) => LEFT,
        0 | 1 => RIGHT,
        _ => 0,
    }
}

/// Converts a gain in dB relative to full scale into a 16-bit motor magnitude; positive gains clip.
pub fn magnitude_from_db(gain_db: i8) -> u16 {
    if gain_db >= 0 {
        return u16::MAX;
    }
    (65535.0 * 10f64.powf(f64::from(gain_db) / 20.0)).round() as u16
}

/// Converts a 16-bit motor magnitude into an Android 8-bit vibrator amplitude (`0` or `1..=255`).
pub fn u16_to_amplitude(mag: u16) -> u8 {
    if mag == 0 {
        return 0;
    }
    ((u32::from(mag) * 255 + 32_767) / 65_535).clamp(1, 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulses_and_commands_number_their_sides_opposite_ways() {
        let now = 1_000;
        for (report, side, expected) in [
            (0x81, 1, LEFT),
            (0x81, 0, RIGHT),
            (0x81, 2, LEFT | RIGHT),
            (0x82, 0, LEFT),
            (0x82, 1, RIGHT),
            (0x82, 2, LEFT | RIGHT),
        ] {
            let mut rumble = SteamRumble::default();
            let bytes = if report == 0x81 {
                vec![0x81, side, 0x90, 0x01, 0x00, 0x00, 0x01, 0x00]
            } else {
                vec![0x82, side, 0x02, 0x00]
            };
            assert_eq!(rumble.apply(&bytes, now), expected);
            let on = |bit| if expected & bit != 0 { u16::MAX } else { 0 };
            assert_eq!(rumble.rumble(now), (on(LEFT), on(RIGHT)));
        }
    }

    #[test]
    fn invalid_sides_change_nothing() {
        let now = 5_000;
        let mut rumble = SteamRumble::default();
        rumble.apply(&[0x82, 2, 4, 0], now);
        let before = rumble;
        for side in [3, 4, 0xff] {
            assert_eq!(decode_steam_haptic(&[0x82, side, 0, 0]), None);
            assert_eq!(decode_steam_haptic(&[0x81, side, 0, 0, 0, 0, 0, 0]), None);
            assert_eq!(rumble.apply(&[0x82, side, 0, 0], now), 0);
            assert_eq!(rumble.apply(&[0x81, side, 0, 0, 0, 0, 0, 0], now), 0);
        }
        assert_eq!(rumble, before);
    }

    #[test]
    fn rumble_0x80_decodes_continuous_and_stops_on_zero_or_timeout() {
        let now = 10_000;
        let report = [0x80, 0, 0xff, 0xff, 0x34, 0x12, 0, 0xcd, 0xab, 0];
        let decoded = decode_steam_haptic(&report).unwrap();
        assert_eq!(
            decoded.motor,
            MotorSynthesis {
                sides: LEFT | RIGHT,
                low: 0x1234,
                high: 0xabcd,
                hold_ms: RUMBLE_TIMEOUT_MS,
            }
        );
        assert_eq!(
            decoded.device,
            DeviceHapticEvent::Continuous {
                amplitude: u16_to_amplitude(0xabcd),
                hold_ms: RUMBLE_TIMEOUT_MS,
            }
        );

        let mut rumble = SteamRumble::default();
        assert_eq!(rumble.apply(&report, now), LEFT | RIGHT);
        assert_eq!(rumble.rumble(now), (0x1234, 0xabcd));
        assert_eq!(
            rumble.deadline_ms(now),
            Some(now + u64::from(RUMBLE_TIMEOUT_MS))
        );
        let late = now + u64::from(RUMBLE_TIMEOUT_MS) - 1;
        assert_eq!(rumble.rumble(late), (0x1234, 0xabcd));
        assert_eq!(rumble.rumble(now + u64::from(RUMBLE_TIMEOUT_MS)), (0, 0));

        // Zero report stops immediately and decodes to Stop on device LRA.
        let stop = [0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let stop_dec = decode_steam_haptic(&stop).unwrap();
        assert_eq!(stop_dec.device, DeviceHapticEvent::Stop);
        assert_eq!(stop_dec.motor.hold_ms, 0);
        rumble.apply(&report, late);
        rumble.apply(&stop, late);
        assert_eq!(rumble.rumble(late), (0, 0));
        assert_eq!(rumble.deadline_ms(late), None);
    }

    #[test]
    fn pulse_0x81_separates_crisp_short_pulses_from_long_trains_and_stops() {
        let now = 2_000;
        // Single 400 us UI click on right pad (side 0).
        let short_ui = [0x81, 0, 0x90, 0x01, 0, 0, 1, 0];
        let short_dec = decode_steam_haptic(&short_ui).unwrap();
        assert_eq!(
            short_dec.motor,
            MotorSynthesis {
                sides: RIGHT,
                low: 0,
                high: u16::MAX,
                hold_ms: MIN_MOTOR_HOLD_MS,
            }
        );
        assert_eq!(
            short_dec.device,
            DeviceHapticEvent::Pulse {
                duration_ms: DEVICE_MIN_PULSE_MS,
                amplitude: 255,
                kind: DevicePulseKind::Pulse,
            }
        );

        // 20 ms pulse train at 50% duty cycle (1 ms on, 1 ms off, 10 repeats) on both pads.
        let mid_pulse = [0x81, 2, 0xe8, 0x03, 0xe8, 0x03, 10, 0];
        let mid_dec = decode_steam_haptic(&mid_pulse).unwrap();
        assert_eq!(mid_dec.motor.low, 32767);
        assert_eq!(mid_dec.motor.high, 32767);
        assert_eq!(mid_dec.motor.hold_ms, MIN_MOTOR_HOLD_MS);
        assert_eq!(
            mid_dec.device,
            DeviceHapticEvent::Pulse {
                duration_ms: 20,
                amplitude: u16_to_amplitude(32767),
                kind: DevicePulseKind::Pulse,
            }
        );

        // 400 ms train at 25% duty cycle (1 ms on, 3 ms off, 100 repeats) on left pad (side 1).
        let long_train = [0x81, 1, 0xe8, 0x03, 0xb8, 0x0b, 100, 0];
        let long_dec = decode_steam_haptic(&long_train).unwrap();
        assert_eq!(
            long_dec.motor,
            MotorSynthesis {
                sides: LEFT,
                low: 16383,
                high: 0,
                hold_ms: 400,
            }
        );
        assert_eq!(
            long_dec.device,
            DeviceHapticEvent::Continuous {
                amplitude: u16_to_amplitude(16383),
                hold_ms: 400,
            }
        );

        // Zero-repeat stops only its addressed side.
        let mut rumble = SteamRumble::default();
        rumble.apply(&long_train, now);
        rumble.apply(&short_ui, now);
        assert_eq!(rumble.rumble(now), (16383, u16::MAX));
        assert_eq!(
            rumble.deadline_ms(now),
            Some(now + u64::from(MIN_MOTOR_HOLD_MS))
        );
        let stop_left = [0x81, 1, 0x90, 0x01, 0, 0, 0, 0];
        assert_eq!(
            decode_steam_haptic(&stop_left).unwrap().device,
            DeviceHapticEvent::Stop
        );
        rumble.apply(&stop_left, now);
        assert_eq!(rumble.rumble(now), (0, u16::MAX));

        // Endless train caps at MAX_HOLD_MS.
        let endless = [0x81, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        let endless_dec = decode_steam_haptic(&endless).unwrap();
        assert_eq!(endless_dec.motor.hold_ms, MAX_HOLD_MS);
        assert_eq!(
            endless_dec.device,
            DeviceHapticEvent::Continuous {
                amplitude: u16_to_amplitude(32767),
                hold_ms: MAX_HOLD_MS,
            }
        );
    }

    #[test]
    fn command_0x82_maps_off_tick_click_and_continuous_commands_with_gain_db() {
        let now = 3_000;
        // Tick (-3 dB) on left (side 0), click (-14 dB) on right (side 1).
        let tick = decode_steam_haptic(&[0x82, 0, 0x01, 0xfd]).unwrap();
        assert_eq!(tick.motor.low, 46395);
        assert_eq!(tick.motor.high, 0);
        assert_eq!(tick.motor.hold_ms, CLICK_MOTOR_HOLD_MS);
        assert_eq!(
            tick.device,
            DeviceHapticEvent::Pulse {
                duration_ms: DEVICE_TICK_MS,
                amplitude: u16_to_amplitude(46395),
                kind: DevicePulseKind::Tick,
            }
        );

        let click = decode_steam_haptic(&[0x82, 1, 0x02, 0xf2]).unwrap();
        assert_eq!(click.motor.low, 0);
        assert_eq!(click.motor.high, 13076);
        assert_eq!(click.motor.hold_ms, CLICK_MOTOR_HOLD_MS);
        assert_eq!(
            click.device,
            DeviceHapticEvent::Pulse {
                duration_ms: DEVICE_CLICK_MS,
                amplitude: u16_to_amplitude(13076),
                kind: DevicePulseKind::Click,
            }
        );

        // Continuous commands 3 (tone), 4 (rumble), 5 (noise) at +6 dB clip to full scale.
        for cmd in 3..=5u8 {
            let cont = decode_steam_haptic(&[0x82, 2, cmd, 0x06]).unwrap();
            assert_eq!(cont.motor.low, u16::MAX);
            assert_eq!(cont.motor.high, u16::MAX);
            assert_eq!(cont.motor.hold_ms, MAX_HOLD_MS);
            assert_eq!(
                cont.device,
                DeviceHapticEvent::Continuous {
                    amplitude: 255,
                    hold_ms: MAX_HOLD_MS,
                }
            );
        }

        // Command 0 stops.
        let off = decode_steam_haptic(&[0x82, 0, 0x00, 0x06]).unwrap();
        assert_eq!(off.device, DeviceHapticEvent::Stop);
        assert_eq!(off.motor.sides, LEFT);

        // Scripts (6), sweeps (7), and unknown commands return None.
        for cmd in 6..=u8::MAX {
            assert_eq!(decode_steam_haptic(&[0x82, 2, cmd, 0x00]), None);
        }

        // Extreme negative gain (-128 dB -> 0 magnitude) cleanly becomes Stop (never amplitude 0 Pulse).
        let silent_tick = decode_steam_haptic(&[0x82, 0, 0x01, 0x80]).unwrap();
        assert_eq!(silent_tick.device, DeviceHapticEvent::Stop);
        assert_eq!(silent_tick.motor.hold_ms, 0);

        // Independent left/right deadlines on SteamRumble.
        let mut rumble = SteamRumble::default();
        rumble.apply(&[0x82, 0, 0x01, 0xfd], now);
        rumble.apply(&[0x82, 1, 0x04, 0x00], now);
        assert_eq!(rumble.rumble(now), (46395, u16::MAX));
        assert_eq!(
            rumble.deadline_ms(now),
            Some(now + u64::from(CLICK_MOTOR_HOLD_MS))
        );
        let after_tick = now + u64::from(CLICK_MOTOR_HOLD_MS);
        assert_eq!(rumble.rumble(after_tick), (0, u16::MAX));
        assert_eq!(
            rumble.deadline_ms(after_tick),
            Some(now + u64::from(MAX_HOLD_MS))
        );
        assert_eq!(rumble.rumble(now + u64::from(MAX_HOLD_MS)), (0, 0));
    }

    #[test]
    fn short_and_unrenderable_reports_are_ignored() {
        for report in [
            &[][..],
            &[0x80, 0, 0, 0, 0xff, 0xff, 0, 0xff],
            &[0x81, 0x01, 0x20, 0x00, 0x40],
            &[0x82, 0, 2],
            &[0x83, 2, 1, 2, 3, 4, 5, 6],
            &[0x84, 2, 1, 2, 3, 4, 5, 6],
            &[0x85, 2, 1],
            &[0x7f, 2, 1, 0],
        ] {
            assert_eq!(decode_steam_haptic(report), None);
        }
    }

    #[test]
    fn steam_pads_tracks_slots_deadlines_and_clears_once() {
        let now = 500;
        let tone = [0x82, 2, 3, 0];
        let mut pads = SteamPads::default();
        pads.apply(0, &tone, now);
        pads.apply(1, &tone, now);
        pads.apply(16, &tone, now);
        assert_eq!(
            pads.changes(now),
            vec![(0, u16::MAX, u16::MAX), (1, u16::MAX, u16::MAX)]
        );
        assert_eq!(pads.changes(now), vec![]);
        assert_eq!(
            pads.next_deadline_ms(now),
            Some(now + u64::from(MAX_HOLD_MS))
        );
        pads.retain(1);
        assert_eq!(pads.changes(now), vec![(1, 0, 0)]);
        pads.clear();
        assert_eq!(pads.changes(now), vec![(0, 0, 0)]);
        assert_eq!(pads.next_deadline_ms(now), None);
    }
}
