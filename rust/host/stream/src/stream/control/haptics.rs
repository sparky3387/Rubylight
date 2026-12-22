//! Controller feedback, rumble, motion requests, and audio-derived haptics waveform
//! delivery over the control connection.

use super::super::*;
use super::peer::ControlPeer;
use super::socket::ControlSocket;

pub(in crate::stream) const MOTION_EVENT_REQUEST: u16 = 0x5501;

pub const RUMBLE_TRIGGER_DATA: u16 = 0x5500;

pub const RUMBLE_DATA: u16 = 0x010b;

/// Steam Controller (2026) haptic reports, only for a controller whose
/// client announced the real pads (`LI_CCAP_STEAM_HAPTIC`).
pub(crate) const STEAM_HAPTIC_DATA: u16 = 0x5504;

/// Steam Controller settings writes (`LI_CCAP_STEAM_SETTINGS`).
pub(crate) const STEAM_SETTINGS_DATA: u16 = 0x5505;

pub(in crate::stream) const RUMBLE_MARKER: u32 = 0x00c0ffee;

// Channel 0 is available even when an older Moonlight peer negotiates only
// one channel. Sending on channel 1 then fails with InvalidChannel.
pub(in crate::stream) const FEEDBACK_CHANNEL: u8 = 0;

/// What a pass sends for the gamepad thread's reports: feedback messages
/// (reliable) and speaker and haptics waveforms (the haptics channel).
#[derive(Default)]
pub(in crate::stream) struct PadSends {
    pub(in crate::stream) messages: Vec<(u16, Vec<u8>)>,
    pub(in crate::stream) waveforms: Vec<(u16, Vec<u8>)>,
}

/// Whether `s`'s game is frozen by Quick Suspend, so held keys and controller rumble stop.
pub(super) fn game_suspended(h: &Shared, s: &Session) -> bool {
    s.launch.role == Role::Stream && s.launch.nucleus.is_none() && h.quick_suspend.suspended()
}

/// Polls gamepad feedback reports and sends resulting waveforms and reliable feedback
/// messages to `peer_id`.
pub(super) fn send_pad_feedback(
    h: &Shared,
    host: &mut Host<ControlSocket>,
    peer_id: PeerID,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    poll_feedback: bool,
    suspended: bool,
) {
    super::ps_speaker::offer_status(h, p, s);
    let mut stop_messages = if suspended && !p.was_suspended {
        p.rumble.stop_all()
    } else {
        Vec::new()
    };
    p.was_suspended = suspended;
    // The gamepad thread polls feedback every 8 ms; pass on
    // what it found, and the sensors an arrived pad has.
    let mut sends = match (&p.injector, &p.coop) {
        (Some(i), _) => pad_reports(
            i.gamepad_reports(),
            |kind| !suspended && i.feedback_allowed(kind),
            haptics_negotiated(&s.config, host.peer(peer_id).channel_count()),
            &p.controller_audio,
            &mut p.ps_speaker,
            &mut p.controller_pcm,
            &mut p.audio_haptics.arbiter,
            &mut p.rumble,
        ),
        (None, Some(player)) if poll_feedback => pad_reports(
            player.feedback(h),
            |kind| !suspended && player.feedback_allowed(kind),
            haptics_negotiated(&s.config, host.peer(peer_id).channel_count()),
            &p.controller_audio,
            &mut p.ps_speaker,
            &mut p.controller_pcm,
            &mut p.audio_haptics.arbiter,
            &mut p.rumble,
        ),
        _ => PadSends::default(),
    };
    stop_messages.append(&mut sends.messages);
    // A couch-menu tick, asked for through the session's menu state: one
    // short low rumble on the first pad, through the same feedback gate
    // the game's own rumble passes. Held repeats only extend it.
    if s.couch_menu.take_tick() {
        let allowed = match (&p.injector, &p.coop) {
            (Some(i), _) => !suspended && i.feedback_allowed(RUMBLE_DATA),
            (None, Some(player)) if poll_feedback => {
                !suspended && player.feedback_allowed(RUMBLE_DATA)
            }
            _ => false,
        };
        if allowed {
            stop_messages.extend(p.rumble.tick(0));
        }
    }
    stop_messages.extend(p.rumble.tick_due(Instant::now()));
    for (kind, payload) in sends.waveforms {
        p.send_waveform(host, peer_id, s, kind, &payload);
    }
    for (kind, payload) in stop_messages {
        if let Ok(message) = p.encrypt(s, kind, &payload) {
            let _ = host.peer_mut(peer_id).send(
                FEEDBACK_CHANNEL,
                &Packet::new(message, PacketKind::Reliable),
            );
        }
    }
}

/// Generates and sends audio-derived haptics waveforms for every active peer after input
/// and acks have gone out.
pub(super) fn send_audio_haptics(
    h: &Shared,
    host: &mut Host<ControlSocket>,
    peers: &mut HashMap<PeerID, ControlPeer>,
) {
    for (peer_id, p) in peers {
        let (Some(s), Some(i)) = (p.session.clone(), &p.injector) else {
            continue;
        };
        let allowed = !game_suspended(h, &s)
            && i.feedback_allowed(haptics::PACKET_TYPE)
            && haptics_negotiated(&s.config, host.peer(*peer_id).channel_count());
        let payloads = p.audio_haptics.generate(
            allowed,
            &s.audio_haptics,
            &mut p.controller_pcm,
            Instant::now(),
        );
        for payload in payloads {
            p.send_waveform(host, *peer_id, &s, haptics::PACKET_TYPE, &payload);
        }
    }
}

/// The game's own haptics and rumble reach `arbiter` here, before the same
/// pass generates haptics from game audio, so it already leaves those
/// controllers alone.
#[allow(clippy::too_many_arguments)]
pub(in crate::stream) fn pad_reports(
    reports: impl IntoIterator<Item = PadReport>,
    feedback_allowed: impl Fn(u16) -> bool,
    negotiated: bool,
    controller_audio: &[u8; 16],
    speakers: &mut butterpollo_input_policy::ps_speaker::Speakers,
    pcm: &mut controller_audio::PcmTraffic,
    arbiter: &mut butterpollo_input_policy::audio_haptics::Arbiter,
    rumble: &mut RumbleForwarded,
) -> PadSends {
    let mut sends = PadSends::default();
    for report in reports {
        match report {
            // A bound controller's speaker goes as Nonary's speaker PCM, never as 0x5533 too.
            PadReport::Speaker(frame) if speakers.bound(frame.id) => {
                if frame.created.elapsed() <= haptics::MAX_AGE
                    && let Some(payload) = speakers.block(frame.id, frame.sequence, &frame.samples)
                {
                    pcm.observe(frame.id, controller_audio::SPEAKER, Instant::now());
                    sends.waveforms.push((
                        butterpollo_input_policy::ps_speaker::PS_SPEAKER_PCM_MESSAGE_TYPE,
                        payload,
                    ));
                }
            }
            PadReport::Speaker(frame) => {
                if controller_audio
                    .get(usize::from(frame.id))
                    .is_some_and(|flags| flags & controller_audio::PLAYBACK != 0)
                    && frame.created.elapsed() <= haptics::MAX_AGE
                    && let Some(payload) = frame.payload()
                {
                    pcm.observe(frame.id, controller_audio::SPEAKER, Instant::now());
                    sends.waveforms.push((controller_audio::SPEAKER, payload));
                }
            }
            PadReport::Haptics(mut frame) => {
                if feedback_allowed(haptics::PACKET_TYPE)
                    && negotiated
                    && frame.created.elapsed() <= haptics::MAX_AGE
                    && arbiter.game_frame(&mut frame, Instant::now())
                    && let Some(payload) = frame.payload()
                {
                    pcm.observe(frame.id, haptics::PACKET_TYPE, Instant::now());
                    sends.waveforms.push((haptics::PACKET_TYPE, payload));
                }
            }
            // Its virtual DualSense's USB audio state is not sent to a client that binds speakers.
            PadReport::Feedback { id, kind, .. }
                if kind == controller_audio::CONTROL && speakers.bound(id) => {}
            PadReport::Feedback { id, kind, data } => {
                let packets = feedback_packets(id, kind, &data);
                for (kind, payload) in &packets {
                    arbiter.game_feedback(*kind, payload, Instant::now());
                }
                sends
                    .messages
                    .extend(packets.into_iter().filter(|(kind, payload)| {
                        rumble.forward(feedback_allowed(*kind), *kind, payload)
                    }))
            }
            PadReport::Motion {
                id,
                capabilities,
                rate_hz,
            } => sends
                .messages
                .extend(motion_requests_at_rate(id, capabilities, rate_hz)),
        }
    }
    sends
}

/// Ask the client for an arrived pad's accelerometer (kind 1) and gyroscope
/// (kind 2) at 200 Hz, when it has them.
#[cfg(test)]
pub(in crate::stream) fn motion_requests(id: u8, capabilities: u16) -> Vec<(u16, Vec<u8>)> {
    motion_requests_at_rate(id, capabilities, 200)
}

/// Ask the client for an arrived pad's accelerometer (kind 1) and gyroscope
/// (kind 2) at `rate_hz` (`250 Hz` for `vhf_steam`, `200 Hz` for other profiles).
pub(in crate::stream) fn motion_requests_at_rate(
    id: u8,
    capabilities: u16,
    rate_hz: u16,
) -> Vec<(u16, Vec<u8>)> {
    [(0x10, 1), (0x20, 2)]
        .into_iter()
        .filter(|(sensor, _)| capabilities & sensor != 0)
        .map(|(_, kind)| {
            let mut payload = u16::from(id).to_le_bytes().to_vec();
            payload.extend_from_slice(&rate_hz.to_le_bytes());
            payload.push(kind);
            (MOTION_EVENT_REQUEST, payload)
        })
        .collect()
}

pub(in crate::stream) fn haptics_negotiated(
    config: &butterpollo_media_policy::rtsp::Negotiated,
    channels: usize,
) -> bool {
    config.encryption & 1 != 0
        && config.moonlight_features & haptics::FEATURE != 0
        && channels > usize::from(haptics::CHANNEL)
}

/// Whether each controller's main and trigger motors ran in the last rumble
/// this client was sent.
#[derive(Default)]
pub(in crate::stream) struct RumbleForwarded {
    running: [[bool; 2]; 16],
    /// Until when a tick (a short low rumble burst the couch menu asked
    /// for) still holds each controller's main motor, if it is ticking.
    tick_until: [Option<Instant>; 16],
}

/// How long a tick holds its low rumble: long enough to feel, short enough
/// to read as a click beside the game's own feedback.
const TICK_HOLD: std::time::Duration = std::time::Duration::from_millis(70);
/// A tick's main-motor strength: a low rumble, well under a game's.
const TICK_STRENGTH: u8 = 28;

impl RumbleForwarded {
    /// Whether a feedback packet goes out, given whether the injector allows
    /// its kind. With rumble off, a stop still goes out once for motors the
    /// client was last told to run, so they don't keep buzzing; other stops
    /// stay blocked, as VHF repeats them with every lightbar or trigger change.
    pub(in crate::stream) fn forward(&mut self, allowed: bool, kind: u16, payload: &[u8]) -> bool {
        let (motor, id, strengths) = match kind {
            RUMBLE_DATA if payload.len() == 10 => (0, &payload[4..6], &payload[6..]),
            RUMBLE_TRIGGER_DATA if payload.len() == 6 => (1, &payload[..2], &payload[2..]),
            _ => return allowed,
        };
        let id = usize::from(u16::from_le_bytes([id[0], id[1]]));
        // The game's own rumble takes the main motor back from a tick.
        if allowed
            && motor == 0
            && let Some(until) = self.tick_until.get_mut(id)
        {
            *until = None;
        }
        let Some(running) = self.running.get_mut(id).map(|motors| &mut motors[motor]) else {
            return allowed;
        };
        let runs = strengths.iter().any(|byte| *byte != 0);
        if allowed {
            *running = runs;
            true
        } else if !runs && *running {
            *running = false;
            true
        } else {
            false
        }
    }

    /// One tick on controller `id`: a short low rumble on its main motor,
    /// stopped by [`RumbleForwarded::tick_due`] once the hold runs out.
    /// While a tick already holds the motor a new one only extends it, and
    /// while the game's own rumble runs there is nothing to add. The caller
    /// has already checked that rumble feedback is allowed: a tick is sent
    /// like any other packet here, never around that check.
    pub(in crate::stream) fn tick(&mut self, id: u16) -> Vec<(u16, Vec<u8>)> {
        let index = usize::from(id);
        let Some(until) = self.tick_until.get_mut(index) else {
            return Vec::new();
        };
        let end = Instant::now() + TICK_HOLD;
        if until.is_some() {
            *until = Some(end);
            return Vec::new();
        }
        if self.running[index][0] {
            return Vec::new();
        }
        *until = Some(end);
        self.running[index][0] = true;
        let mut payload = RUMBLE_MARKER.to_le_bytes().to_vec();
        payload.extend_from_slice(&id.to_le_bytes());
        payload.extend_from_slice(&[TICK_STRENGTH, 0, 0, 0]);
        vec![(RUMBLE_DATA, payload)]
    }

    /// The zero packet for each tick whose hold ran out, clearing it: called
    /// on every feedback pass, so a tick stops itself without another ask.
    /// A tick the game took over in [`RumbleForwarded::forward`] is already
    /// cleared there and sends nothing.
    pub(in crate::stream) fn tick_due(&mut self, now: Instant) -> Vec<(u16, Vec<u8>)> {
        let mut stops = Vec::new();
        for (index, until) in self.tick_until.iter_mut().enumerate() {
            if until.is_some_and(|end| now >= end) {
                *until = None;
                if std::mem::replace(&mut self.running[index][0], false) {
                    let mut payload = RUMBLE_MARKER.to_le_bytes().to_vec();
                    payload.extend_from_slice(&(index as u16).to_le_bytes());
                    payload.extend_from_slice(&[0; 4]);
                    stops.push((RUMBLE_DATA, payload));
                }
            }
        }
        stops
    }

    /// Zero-strength packets for every controller whose main or trigger motors
    /// this client was last told to run, clearing their running state.
    pub(in crate::stream) fn stop_all(&mut self) -> Vec<(u16, Vec<u8>)> {
        self.tick_until = [None; 16];
        let mut stops = Vec::new();
        for (id, motors) in self.running.iter_mut().enumerate() {
            let id_bytes = (id as u16).to_le_bytes();
            if std::mem::take(&mut motors[0]) {
                let mut payload = RUMBLE_MARKER.to_le_bytes().to_vec();
                payload.extend_from_slice(&id_bytes);
                payload.extend_from_slice(&[0; 4]);
                stops.push((RUMBLE_DATA, payload));
            }
            if std::mem::take(&mut motors[1]) {
                let mut payload = id_bytes.to_vec();
                payload.extend_from_slice(&[0; 4]);
                stops.push((RUMBLE_TRIGGER_DATA, payload));
            }
        }
        stops
    }
}

pub fn feedback_packets(id: u16, kind: u16, data: &[u8]) -> Vec<(u16, Vec<u8>)> {
    if kind == controller_audio::CONTROL && data.len() == 12 {
        return vec![(kind, data.to_vec())];
    }
    // Steam Controller haptics and settings, already the control packets'
    // payloads with the controller in them.
    if (kind == STEAM_HAPTIC_DATA && data.len() == 15)
        || (kind == STEAM_SETTINGS_DATA && data.len() == 31)
    {
        return vec![(kind, data.to_vec())];
    }
    if (kind == RUMBLE_DATA && data.len() == 4)
        || (kind == 0x5502 && data.len() == 3)
        || (kind == 0x5503 && data.len() == 23)
    {
        let mut payload = if kind == RUMBLE_DATA {
            RUMBLE_MARKER.to_le_bytes().to_vec()
        } else {
            vec![]
        };
        payload.extend_from_slice(&id.to_le_bytes());
        payload.extend_from_slice(data);
        return vec![(kind, payload)];
    }
    let mut result = vec![];
    if matches!(kind, 4 | 5) && data.len() >= 8 {
        let mut rumble = RUMBLE_MARKER.to_le_bytes().to_vec();
        rumble.extend_from_slice(&id.to_le_bytes());
        rumble.extend_from_slice(&data[..4]);
        result.push((RUMBLE_DATA, rumble));
        if kind == 4 {
            result.push((
                RUMBLE_TRIGGER_DATA,
                [&id.to_le_bytes()[..], &data[4..8]].concat(),
            ));
        } else if kind == 5 && data[7] & 1 != 0 {
            result.push((0x5502, [&id.to_le_bytes()[..], &data[4..7]].concat()));
        }
        if kind == 5 && data.len() == 32 && data[7] & 2 != 0 {
            // moonlight-common-c: id, event flags (0x08 left, 0x04 right),
            // left type, right type, then each trigger's ten parameters.
            // The driver reports both triggers at once.
            let mut trigger = id.to_le_bytes().to_vec();
            trigger.extend_from_slice(&[0x0c, data[10], data[21]]);
            trigger.extend_from_slice(&data[11..21]);
            trigger.extend_from_slice(&data[22..32]);
            result.push((0x5503, trigger));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rumble_stop_all_silences_only_running_motors_once() {
        let mut rumble = RumbleForwarded::default();
        let main = feedback_packets(2, RUMBLE_DATA, &[1, 0, 2, 0]).remove(0).1;
        assert!(rumble.forward(true, RUMBLE_DATA, &main));
        let mut trig = 2u16.to_le_bytes().to_vec();
        trig.extend_from_slice(&[3, 0, 0, 0]);
        assert!(rumble.forward(true, RUMBLE_TRIGGER_DATA, &trig));

        let stops = rumble.stop_all();
        assert_eq!(stops.len(), 2);
        assert_eq!(stops[0].0, RUMBLE_DATA);
        assert_eq!(&stops[0].1[4..], &[2, 0, 0, 0, 0, 0]);
        assert_eq!(stops[1], (RUMBLE_TRIGGER_DATA, vec![2, 0, 0, 0, 0, 0]));
        assert!(rumble.stop_all().is_empty());
    }

    #[test]
    fn a_tick_rumbles_low_once_and_stops_after_its_hold() {
        let mut rumble = RumbleForwarded::default();
        let now = Instant::now();
        let tick = rumble.tick(1);
        assert_eq!(tick.len(), 1);
        assert_eq!(tick[0].0, RUMBLE_DATA);
        assert_eq!(&tick[0].1[4..6], &[1, 0]);
        assert_eq!(&tick[0].1[6..], &[TICK_STRENGTH, 0, 0, 0]);
        // A repeat while it holds sends nothing (the caller extends it).
        assert!(rumble.tick(1).is_empty());
        assert!(rumble.tick_due(now).is_empty(), "not due yet");
        let due = rumble.tick_due(now + TICK_HOLD * 2);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].0, RUMBLE_DATA);
        assert_eq!(&due[0].1[4..], &[1, 0, 0, 0, 0, 0]);
        assert!(
            rumble.tick_due(now + TICK_HOLD * 4).is_empty(),
            "stopped once"
        );
        // A tick while the game's motor runs adds nothing, and the game's
        // next packet takes a ticking motor back without a stop of ours.
        let main = feedback_packets(1, RUMBLE_DATA, &[9, 0, 0, 0]).remove(0).1;
        assert!(rumble.forward(true, RUMBLE_DATA, &main));
        assert!(rumble.tick(1).is_empty(), "the game already rumbles");
        rumble.stop_all();
        assert_eq!(rumble.tick(1).len(), 1);
        assert!(rumble.forward(true, RUMBLE_DATA, &main));
        assert!(
            rumble.tick_due(now + TICK_HOLD * 8).is_empty(),
            "the game took over"
        );
    }
}
