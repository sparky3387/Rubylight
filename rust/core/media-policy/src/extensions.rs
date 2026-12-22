//! The 3.0 protocol extensions and what the host offers of them.
//!
//! Each extension is advertised by the host (a serverinfo element, a DESCRIBE
//! line or a control message id) and used only when the client opts in (an
//! ANNOUNCE attribute, a launch parameter or a request message). The host
//! crate's `extensions::offered` fills in [`Offered`] for one stream; until a
//! workstream turns its offer on, that is [`Offered::NONE`], and serverinfo and
//! DESCRIBE stay byte for byte what stock Moonlight and older Nightjars read.
//! The wire formats are in `rubylight_protocol`.
use std::collections::BTreeMap;

use anyhow::{Result, bail};
use rubylight_protocol::{
    audio_ext, clipboard_sync, controller_identity, cursor_shape, fec_gf16, fec_report, frame_warp,
    frame_warp_v2, gamepad_override, hdr, hdr_calibration, keyboard_layout, launch_curtain,
    party_audio, pen, pipeline_rates, quick_suspend, rate_change, session_cipher, stream_dvr,
    text_input, transport_feedback, usb, video_packet, wifi_keepawake,
};

pub use rubylight_protocol::fec_report::FecChoice;

/// The first version of every extension's serverinfo element.
const VERSION: u8 = 1;

/// Away wake relay (`rubylight_traverse::wake_relay`): a paired device on the PC's network wakes
/// it for a device that is away. Proven together with the native `wake.relay` feature.
pub const AWAY_WAKE_RELAY_SERVERINFO_FIELD: &str = "AwayWakeRelayVersion";

/// The `ServerCodecModeSupport` bit of HEVC Main10, which Dolby Vision
/// profile 8 needs.
const HEVC_MAIN10: u32 = 0x200;
/// The `ServerCodecModeSupport` bit of AV1 Main10, which Dolby Vision profile
/// 10 needs.
const AV1_MAIN10: u32 = 0x2_0000;
/// The `ServerCodecModeSupport` bit of PyroWave Main10 (4:2:0), from the
/// separate PyroWave probe.
const PYROWAVE_MAIN10: u32 = 0x0200_0000;

/// The `hdr` formats a host with these `ServerCodecModeSupport` bits offers:
/// HLG on HEVC, AV1 or PyroWave Main10 while `hlg` (`hdr_hlg`) is on, Dolby
/// Vision 8.1 on HEVC Main10 and 10.1 on AV1 Main10 while `dolby_vision`
/// (`hdr_dolby_vision`) is on, and Dolby Vision 8.4, which is HLG underneath,
/// while both are, beside stock PQ. Dolby Vision 8.1 comes with the offer flag
/// `hdr::DV_81_FULL_RANGE`. HLG on PyroWave also sets the offer flag
/// `hdr::PYROWAVE_HLG`, which 3.0 rc hosts never sent. PQ alone is stock HDR
/// and is not listed, so a host with nothing beyond it shows stock clients
/// nothing new.
pub fn hdr_offer(codecs: u32, hlg: bool, dolby_vision: bool) -> u8 {
    let hevc = codecs & HEVC_MAIN10 != 0;
    let av1 = codecs & AV1_MAIN10 != 0;
    let mut formats = 0;
    if hlg && (hevc || av1) {
        formats |= hdr::HLG;
    }
    if hlg && codecs & PYROWAVE_MAIN10 != 0 {
        formats |= hdr::HLG | hdr::PYROWAVE_HLG;
    }
    if dolby_vision && hevc {
        formats |= hdr::DV_81 | hdr::DV_81_FULL_RANGE;
        if hlg {
            formats |= hdr::DV_84;
        }
    }
    if dolby_vision && av1 {
        formats |= hdr::DV_101;
    }
    if formats == 0 { 0 } else { formats | hdr::PQ }
}

/// What the host offers this client, for serverinfo, DESCRIBE and the checks
/// on what the client then asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Offered {
    /// `rubylight_protocol::hdr` bits the host can encode; 0 is stock HDR only.
    pub hdr_formats: u8,
    /// `FecControlVersion`, `rlFecPercentage` and FEC reports (0x5539).
    pub client_fec: bool,
    /// `BandwidthProbeVersion` and `GET /bandwidth-probe`.
    pub bandwidth_probe: bool,
    /// The USB channel (0x553A). The native `usb` feature is listed separately.
    pub usb: bool,
    /// `audio_ext::CODEC_*` bits; Opus is always implied.
    pub audio_codecs: u8,
    /// 7.1.4: `AudioLayouts` bit 8, the `layout714` lines and 12 channels.
    pub surround_714: bool,
    /// `TextInputVersion` and text input (0x553B).
    pub text_input: bool,
    /// `KeyboardLayoutVersion` and keyboard layouts (0x553E).
    pub keyboard_layout: bool,
    /// `PenBarrelRollVersion`, the `penBarrelRoll` line and its input packet.
    pub pen_barrel_roll: bool,
    /// `CursorShapeVersion` and cursor shape requests (0x5540).
    pub cursor_shape: bool,
    /// `PipelineRatesVersion` and pipeline rate requests (0x553D).
    pub pipeline_rates: bool,
    /// `DisplayScaleVersion` and the `rlDisplayScale` launch option.
    pub display_scale: bool,
    /// `SecondScreenVersion` and the `rlSecondScreen` launch option.
    pub second_screen: bool,
    /// `FrameWarpProtocol` 2 and Frame Warp 2's messages (0x5543-0x5546 and 0x5549). The
    /// host lists no `FrameWarpVersion`: it takes no version 1 request, so a client from before
    /// Frame Warp 2 sees no Frame Warp.
    pub frame_warp: bool,
    /// `ControllerIdentityVersion`: controller identity packets (0x55000080)
    /// and the C button flag.
    pub controller_identity: bool,
    /// Rate changes (0x553C), in the DESCRIBE of a stream whose client launched with
    /// `rlRateChange=1`; no serverinfo element.
    pub rate_change: bool,
    /// Clipboard sync (0x5508), only on a stream whose launch asked with
    /// `rlClipboardSync=1`, so serverinfo never shows it.
    pub clipboard_sync: bool,
    /// Per-packet arrival feedback (0x5547) for congestion control, while
    /// `congestion_control` is on; a DESCRIBE id only, no serverinfo element.
    pub transport_feedback: bool,
    /// `QuickSuspendVersion` and Quick Suspend (0x554B), while `quick_suspend`
    /// is on: a device may pause the running game and resume it.
    pub quick_suspend: bool,
    /// `StreamDvrVersion` and stream DVR requests (0x554A): instant replay and clips. A host
    /// with Stream DVR always offers it; whether it is turned on travels in its answers.
    pub stream_dvr: bool,
    /// `LaunchCurtainVersion`, while `launch_curtain` is on: the host follows a game's start
    /// for a client that keeps a curtain over the stream. A serverinfo element only; the
    /// state (0x5548) is [`Offered::launch_curtain_stream`].
    pub launch_curtain: bool,
    /// The launch curtain's state (0x5548), in the DESCRIBE of a stream whose launch asked
    /// with `rlLaunchCurtain=1`.
    pub launch_curtain_stream: bool,
    /// `NvidiaEnhancements`: the NVIDIA image enhancements the GPU and
    /// driver offer with the NVIDIA component (`nvidia_enhance` bits), which a
    /// launch may ask for with `rlRtxHdr` and `rlRtxVideo`. 0 without it.
    pub nvidia_enhancements: u8,
    /// `MaxVideoPacket` and `a=x-rl-max-packet-size`: the largest video packet
    /// this path accepts, in bytes, for a client whose jumbo packets carry more
    /// than stock Moonlight's 1400. The serverinfo element is the host's cap;
    /// per stream it is the route's MTU less the datagram overhead, rounded down
    /// to 16. 0 is not offered, and then `x-nv-video[0].packetSize` above 1400
    /// is refused.
    pub max_video_packet: u16,
    /// `HdrDynamicControl`: a launch may turn HDR10+ and HDR Vivid off with
    /// `rlHdrDynamic=0`. A serverinfo element only.
    pub hdr_dynamic_control: bool,
    /// `AwayWakeRelayVersion`: Play over the internet and Away wake relay are both on.
    pub away_wake_relay: bool,
    /// `PartyAudioVersion` serverinfo element: Couch Party Audio routing & spatial mix.
    pub party_audio: bool,
    /// Party Audio control channel (`0x554C`), in the DESCRIBE of a stream whose launch asked
    /// with `rlPartyAudio=1`.
    pub party_audio_stream: bool,
    /// `FecGf16Version` and `a=x-rl-video.fecGf16:1`: GF(2^16) Leopard-RS video FEC.
    pub fec_gf16: bool,
    /// `AudioHiResPcmVersion` and `a=x-rl-audio.pcmFormats:<maxHz>,<maxBits>`: Hi-Res PCM and
    /// loss-gated audio redundancy (`x-rl-audio.redundancy:1`).
    pub hires_pcm: Option<audio_ext::PcmFormat>,
    /// `PairingPakeVersion`: certificate-bound SPAKE2 PIN pairing (`/access/v1/pake/*`).
    pub pake_pairing: bool,
    /// `SessionCiphers` and `a=x-rl-cipher:<mask>`: bitmask of session cipher capabilities
    /// (`1` AES-128-GCM, `2` ChaCha20-Poly1305, `4` AEAD audio/mic). `0` offers stock AES only.
    pub session_ciphers: u8,
    /// `LtrAckVersion`: host honours `rlLtrAck=1` to mark LTR frames for `0x0350` acks.
    pub ltr_ack: bool,
    /// `HdrCalibrationVersion`: host honours `rlHdrMinMillinits`, `rlHdrPeakNits`, and
    /// `rlHdrMaxFallNits` launch options for virtual display HDR EDID volume and tone mapping.
    pub hdr_calibration: bool,
    /// `GamepadOverrideVersion`: host honours `rlGamepad` launch option to select a virtual
    /// controller profile for one stream.
    pub gamepad_override: bool,
    /// `WifiKeepAwakeVersion` and `a=x-rl-video.wifiKeepAwake:1`: opt-in idle-gap keep-awake
    /// datagrams on the video UDP socket to prevent aggressive Wi-Fi radio sleep batching.
    pub wifi_keepawake: bool,
}

impl Offered {
    /// Nothing offered: what stock clients see.
    pub const NONE: Offered = Offered {
        hdr_formats: 0,
        client_fec: false,
        bandwidth_probe: false,
        usb: false,
        audio_codecs: 0,
        surround_714: false,
        text_input: false,
        keyboard_layout: false,
        pen_barrel_roll: false,
        cursor_shape: false,
        pipeline_rates: false,
        display_scale: false,
        second_screen: false,
        frame_warp: false,
        controller_identity: false,
        rate_change: false,
        clipboard_sync: false,
        transport_feedback: false,
        quick_suspend: false,
        stream_dvr: false,
        launch_curtain: false,
        launch_curtain_stream: false,
        nvidia_enhancements: 0,
        max_video_packet: 0,
        hdr_dynamic_control: false,
        away_wake_relay: false,
        party_audio: false,
        party_audio_stream: false,
        fec_gf16: false,
        hires_pcm: None,
        pake_pairing: false,
        session_ciphers: 0,
        ltr_ack: false,
        hdr_calibration: false,
        gamepad_override: false,
        wifi_keepawake: false,
    };

    /// The serverinfo elements of what is offered, in a fixed order; none for
    /// [`Offered::NONE`].
    pub fn serverinfo_fields(&self) -> Vec<(&'static str, String)> {
        let version = || VERSION.to_string();
        let mut fields = Vec::new();
        if self.hdr_formats & hdr::ALL != 0 {
            fields.push((hdr::SERVERINFO_FIELD, self.hdr_bits().to_string()));
        }
        if self.max_video_packet != 0 {
            fields.push((
                video_packet::SERVERINFO_FIELD,
                self.max_video_packet.to_string(),
            ));
        }
        if self.client_fec {
            fields.push((fec_report::SERVERINFO_FIELD, version()));
        }
        if self.bandwidth_probe {
            fields.push((crate::bandwidth_probe::SERVERINFO_FIELD, version()));
        }
        if let Some(codecs) = self.codecs() {
            fields.push((audio_ext::CODECS_SERVERINFO_FIELD, codecs.to_string()));
        }
        if self.surround_714 {
            fields.push((
                audio_ext::LAYOUTS_SERVERINFO_FIELD,
                (audio_ext::LAYOUT_MASK_STEREO
                    | audio_ext::LAYOUT_MASK_51
                    | audio_ext::LAYOUT_MASK_71
                    | audio_ext::LAYOUT_MASK_714)
                    .to_string(),
            ));
        }
        if self.text_input {
            fields.push((
                text_input::SERVERINFO_FIELD,
                text_input::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.keyboard_layout {
            fields.push((keyboard_layout::SERVERINFO_FIELD, version()));
        }
        if self.pen_barrel_roll {
            fields.push((pen::SERVERINFO_FIELD, version()));
        }
        if self.cursor_shape {
            fields.push((
                cursor_shape::SERVERINFO_FIELD,
                cursor_shape::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.pipeline_rates {
            fields.push((pipeline_rates::SERVERINFO_FIELD, version()));
        }
        if self.display_scale {
            fields.push((
                crate::display_policy::DISPLAY_SCALE_SERVERINFO_FIELD,
                version(),
            ));
        }
        if self.second_screen {
            fields.push((
                crate::display_policy::SECOND_SCREEN_SERVERINFO_FIELD,
                version(),
            ));
        }
        if self.frame_warp {
            fields.push((
                frame_warp_v2::SERVERINFO_FIELD,
                frame_warp_v2::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.controller_identity {
            fields.push((controller_identity::SERVERINFO_FIELD, version()));
        }
        if self.quick_suspend {
            fields.push((
                quick_suspend::SERVERINFO_FIELD,
                quick_suspend::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.stream_dvr {
            fields.push((
                stream_dvr::SERVERINFO_FIELD,
                stream_dvr::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.launch_curtain {
            fields.push((
                launch_curtain::SERVERINFO_FIELD,
                launch_curtain::SERVERINFO_VERSION.to_string(),
            ));
        }
        let nvidia = self.nvidia_enhancements & crate::nvidia_enhance::ALL;
        if nvidia != 0 {
            fields.push((crate::nvidia_enhance::SERVERINFO_FIELD, nvidia.to_string()));
        }
        if self.hdr_dynamic_control {
            fields.push((hdr::DYNAMIC_SERVERINFO_FIELD, version()));
        }
        if self.away_wake_relay {
            fields.push((AWAY_WAKE_RELAY_SERVERINFO_FIELD, version()));
        }
        if self.party_audio {
            fields.push((
                party_audio::SERVERINFO_FIELD,
                party_audio::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.fec_gf16 {
            fields.push((
                fec_gf16::SERVERINFO_FIELD,
                fec_gf16::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.hires_pcm.is_some() {
            fields.push((
                audio_ext::HIRES_PCM_SERVERINFO_FIELD,
                audio_ext::HIRES_PCM_SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.pake_pairing {
            fields.push((
                session_cipher::PAKE_SERVERINFO_FIELD,
                session_cipher::PAKE_SERVERINFO_VERSION.to_string(),
            ));
        }
        let ciphers = self.cipher_mask();
        if ciphers != 0 {
            fields.push((session_cipher::SERVERINFO_FIELD, ciphers.to_string()));
        }
        if self.ltr_ack {
            fields.push((
                session_cipher::LTR_ACK_SERVERINFO_FIELD,
                session_cipher::LTR_ACK_SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.hdr_calibration {
            fields.push((
                hdr_calibration::SERVERINFO_FIELD,
                hdr_calibration::SERVERINFO_VERSION.to_string(),
            ));
        }
        if self.gamepad_override {
            fields.push((
                gamepad_override::GAMEPAD_OVERRIDE_SERVERINFO_FIELD,
                gamepad_override::GAMEPAD_OVERRIDE_VERSION.to_string(),
            ));
        }
        if self.wifi_keepawake {
            fields.push((
                wifi_keepawake::SERVERINFO_FIELD,
                wifi_keepawake::SERVERINFO_VERSION.to_string(),
            ));
        }
        fields
    }

    /// The DESCRIBE lines of what is offered, appended after the stock answer;
    /// empty for [`Offered::NONE`]. A second `a=x-rl-control:` line lists the
    /// new control messages: clients merge every such line.
    pub fn describe_lines(&self) -> String {
        let mut lines = String::new();
        if self.hdr_formats & hdr::ALL != 0 {
            lines.push_str(&format!(
                "a={}:{}\r\n",
                hdr::DESCRIBE_ATTRIBUTE,
                self.hdr_bits()
            ));
        }
        if self.max_video_packet != 0 {
            lines.push_str(&format!(
                "a={}:{}\r\n",
                video_packet::DESCRIBE_ATTRIBUTE,
                self.max_video_packet
            ));
        }
        if let Some(codecs) = self.codecs() {
            lines.push_str(&format!(
                "a={}:{codecs}\r\n",
                audio_ext::CODECS_DESCRIBE_ATTRIBUTE
            ));
        }
        if self.surround_714 {
            lines.extend(audio_ext::layout_714_lines());
        }
        if self.pen_barrel_roll {
            lines.push_str(&format!("a={}:1\r\n", pen::DESCRIBE_ATTRIBUTE));
        }
        if self.fec_gf16 {
            lines.push_str(&format!("a={}:1\r\n", fec_gf16::DESCRIBE_ATTRIBUTE));
        }
        if self.wifi_keepawake {
            lines.push_str(&format!(
                "a={}:{}\r\n",
                wifi_keepawake::DESCRIBE_ATTRIBUTE,
                wifi_keepawake::SERVERINFO_VERSION
            ));
        }
        if let Some(format) = self.hires_pcm {
            lines.push_str(&format!(
                "a={}:{}\r\n",
                audio_ext::HIRES_PCM_DESCRIBE_ATTRIBUTE,
                format.to_attr()
            ));
        }
        let ciphers = self.cipher_mask();
        if ciphers & (session_cipher::MASK_CHACHA20_POLY1305 | session_cipher::MASK_AEAD_AUDIO_MIC)
            != 0
        {
            lines.push_str(&format!(
                "a={}:{ciphers}\r\n",
                session_cipher::DESCRIBE_ATTRIBUTE
            ));
        }
        let ids = self.control_ids();
        if !ids.is_empty() {
            let ids: Vec<String> = ids.iter().map(|id| format!("{id:#06x}")).collect();
            lines.push_str(&format!("a=x-rl-control:{}\r\n", ids.join(",")));
        }
        lines
    }

    /// The control message ids the host takes for what is offered, ascending.
    pub fn control_ids(&self) -> Vec<u16> {
        let mut ids: Vec<u16> = [
            (self.client_fec, fec_report::FEC_REPORT_MESSAGE_TYPE),
            (self.usb, usb::USB_MESSAGE_TYPE),
            (
                self.clipboard_sync,
                clipboard_sync::CLIPBOARD_SYNC_MESSAGE_TYPE,
            ),
            (self.text_input, text_input::TEXT_INPUT_MESSAGE_TYPE),
            (self.rate_change, rate_change::RATE_CHANGE_MESSAGE_TYPE),
            (
                self.pipeline_rates,
                pipeline_rates::PIPELINE_RATES_MESSAGE_TYPE,
            ),
            (
                self.keyboard_layout,
                keyboard_layout::KEYBOARD_LAYOUT_MESSAGE_TYPE,
            ),
            (
                self.cursor_shape,
                cursor_shape::CURSOR_SHAPE_REQUEST_MESSAGE_TYPE,
            ),
            (
                self.cursor_shape,
                cursor_shape::CURSOR_POSITION_MESSAGE_TYPE,
            ),
            (self.frame_warp, frame_warp::FRAME_WARP_REQUEST_MESSAGE_TYPE),
            (self.frame_warp, frame_warp::FRAME_WARP_MODEL_MESSAGE_TYPE),
            (self.frame_warp, frame_warp::FRAME_WARP_TAGS_MESSAGE_TYPE),
            (self.frame_warp, frame_warp::FRAME_WARP_MASK_MESSAGE_TYPE),
            (
                self.frame_warp,
                frame_warp_v2::FRAME_WARP_V2_META_MESSAGE_TYPE,
            ),
            (
                self.transport_feedback,
                transport_feedback::TRANSPORT_FEEDBACK_MESSAGE_TYPE,
            ),
            (
                self.launch_curtain_stream,
                launch_curtain::LAUNCH_CURTAIN_STATE_MESSAGE_TYPE,
            ),
            (self.stream_dvr, stream_dvr::DVR_STATE_MESSAGE_TYPE),
            (
                self.quick_suspend,
                quick_suspend::QUICK_SUSPEND_MESSAGE_TYPE,
            ),
            (
                self.party_audio_stream,
                party_audio::PARTY_AUDIO_CONTROL_MESSAGE_TYPE,
            ),
        ]
        .into_iter()
        .filter_map(|(offered, id)| offered.then_some(id))
        .collect();
        ids.sort_unstable();
        ids
    }

    /// Refuses an ANNOUNCE that picks something the host did not offer, naming
    /// the attribute. Stock clients send none of these, and their 12-channel
    /// layout, which `Negotiated::validate` now admits, is refused here unless
    /// 7.1.4 is offered.
    pub fn check_announce(&self, n: &crate::rtsp::Negotiated) -> Result<()> {
        let format = n.hdr_format;
        if format != 0 {
            let attribute = hdr::ANNOUNCE_ATTRIBUTE;
            if !hdr::single_bit(format) {
                bail!("{attribute} {format} is not a single HDR format");
            }
            if self.hdr_formats & format == 0 {
                bail!("{attribute} {format} was not offered");
            }
            if !n.hdr {
                bail!("{attribute} {format} needs HDR (x-nv-video[0].dynamicRangeMode)");
            }
            if format & hdr::DOLBY_VISION_HEVC != 0 && n.codec != 1 {
                bail!("{attribute} {format} (Dolby Vision profile 8) needs HEVC");
            }
            if format & hdr::DOLBY_VISION_AV1 != 0 && n.codec != 2 {
                bail!("{attribute} {format} (Dolby Vision profile 10) needs AV1");
            }
            if format == hdr::HLG
                && !(matches!(n.codec, 1 | 2)
                    || n.codec == 3 && self.hdr_formats & hdr::PYROWAVE_HLG != 0)
            {
                bail!("{attribute} {format} (HLG) needs HEVC or AV1, or PyroWave where offered");
            }
        }
        if n.dolby_vision_full_range {
            let attribute = hdr::FULL_RANGE_ANNOUNCE_ATTRIBUTE;
            if self.hdr_formats & hdr::DV_81_FULL_RANGE == 0 {
                bail!("{attribute} was not offered");
            }
            if !(n.codec == 1 && format == hdr::DV_81 && n.hdr && n.full_range()) {
                bail!(
                    "{attribute} needs HEVC, Dolby Vision profile 8.1, HDR and full range (x-nv-video[0].encoderCscMode)"
                );
            }
        }
        let codec = n.audio_codec;
        let attribute = audio_ext::CODEC_ANNOUNCE_ATTRIBUTE;
        if codec > audio_ext::CODEC_OPUS {
            if !codec.is_power_of_two() || self.audio_codecs & codec == 0 {
                bail!("{attribute} {codec} was not offered");
            }
            if !audio_ext::channels_fit(codec, n.audio_channels) {
                bail!(
                    "{attribute} {codec} cannot carry {} channels",
                    n.audio_channels
                );
            }
        }
        if n.audio_channels == audio_ext::CHANNELS_714 && !self.surround_714 {
            bail!("unsupported audio layout: 7.1.4 (12 channels) was not offered");
        }
        // Stock Moonlight never sends more than 1400, so this only refuses a
        // client that asks for jumbo packets the host did not offer.
        if n.packet_size > usize::from(video_packet::STOCK_MAX_VIDEO_PACKET) {
            let attribute = video_packet::ANNOUNCE_ATTRIBUTE;
            // Moonlight rounds its packet size to 16 bytes, and PyroWave's
            // record layout needs it: a size in between would lose records.
            if !n.packet_size.is_multiple_of(16) {
                bail!("{attribute} {} is not a multiple of 16", n.packet_size);
            }
            if self.max_video_packet == 0 {
                bail!(
                    "{attribute} {} was not offered (the most is {})",
                    n.packet_size,
                    video_packet::STOCK_MAX_VIDEO_PACKET
                );
            }
            if n.packet_size > usize::from(self.max_video_packet) {
                bail!(
                    "{attribute} {} exceeds the offered {}",
                    n.packet_size,
                    self.max_video_packet
                );
            }
        }
        if n.fec_gf16 {
            let _ = crate::fec_gf16::FecScheme::negotiate(self.fec_gf16, Some("1"))?;
        }
        if let Some(format) = n.audio_pcm_format() {
            if n.audio_codec != audio_ext::CODEC_PCM {
                bail!(
                    "{} requires PCM audio ({}={})",
                    audio_ext::PCM_FORMAT_ANNOUNCE_ATTRIBUTE,
                    audio_ext::CODEC_ANNOUNCE_ATTRIBUTE,
                    audio_ext::CODEC_PCM
                );
            }
            let _ = crate::audio_passthrough::pcm_format_from_announce(
                Some(&format.to_attr()),
                n.audio_channels,
                self.hires_pcm,
            )?;
        }
        if n.audio_redundancy && self.hires_pcm.is_none() {
            bail!(
                "{} 1 was not offered",
                audio_ext::REDUNDANCY_ANNOUNCE_ATTRIBUTE
            );
        }
        if n.cipher_choice != 0
            && !session_cipher::valid_cipher_choice(self.cipher_mask(), n.cipher_choice)
        {
            bail!(
                "{} {} was not offered",
                session_cipher::CHOICE_ANNOUNCE_ATTRIBUTE,
                n.cipher_choice
            );
        }
        if n.audio_aead && self.cipher_mask() & session_cipher::MASK_AEAD_AUDIO_MIC == 0 {
            bail!(
                "{} 1 was not offered",
                session_cipher::AUDIO_AEAD_ANNOUNCE_ATTRIBUTE
            );
        }
        if n.wifi_keepawake_ms != 0 && !self.wifi_keepawake {
            bail!(
                "{} {} was not offered",
                wifi_keepawake::ANNOUNCE_ATTRIBUTE,
                n.wifi_keepawake_ms
            );
        }
        Ok(())
    }

    /// The `SessionCiphers` and `a=x-rl-cipher` mask: AES-128-GCM is always set when any
    /// cipher extension is offered; 0 when nothing beyond stock AES is offered.
    fn cipher_mask(&self) -> u8 {
        let bits = self.session_ciphers & session_cipher::MASK_ALL;
        if bits & (session_cipher::MASK_CHACHA20_POLY1305 | session_cipher::MASK_AEAD_AUDIO_MIC)
            != 0
        {
            bits | session_cipher::MASK_AES_128_GCM
        } else {
            0
        }
    }

    /// The `HdrFormats` and `hdrFormats` mask: the formats and the offer flags.
    fn hdr_bits(&self) -> u8 {
        self.hdr_formats & (hdr::ALL | hdr::OFFER_FLAGS)
    }

    /// The `AudioCodecs` mask, Opus included, when anything besides Opus is offered.
    fn codecs(&self) -> Option<u8> {
        let codecs = self.audio_codecs & audio_ext::CODECS_ALL;
        (codecs & !audio_ext::CODEC_OPUS != 0).then_some(codecs | audio_ext::CODEC_OPUS)
    }
}

/// The client's `rlFecPercentage` launch choice: [`FecChoice::Host`] when it
/// sent none, an error for a value [`FecChoice::parse`] refuses.
pub fn fec_choice(options: &BTreeMap<String, String>) -> Result<FecChoice> {
    match options.get(fec_report::LAUNCH_PARAMETER) {
        None => Ok(FecChoice::Host),
        Some(value) => match FecChoice::parse(value) {
            Some(choice) => Ok(choice),
            None => bail!("invalid {}", fec_report::LAUNCH_PARAMETER),
        },
    }
}

/// The client's `rlHdrDynamic` launch choice: `Ok(false)` when it asked for a
/// stream without HDR10+ and HDR Vivid (`0`), `Ok(true)` when the host's own
/// setting stays (`1` or absent), an error for anything else.
pub fn hdr_dynamic_choice(options: &BTreeMap<String, String>) -> Result<bool> {
    match options
        .get(hdr::DYNAMIC_LAUNCH_PARAMETER)
        .map(String::as_str)
    {
        None | Some("1") => Ok(true),
        Some("0") => Ok(false),
        Some(_) => bail!("invalid {}", hdr::DYNAMIC_LAUNCH_PARAMETER),
    }
}

/// Applies [`hdr_dynamic_choice`] over `hdr_dynamic_metadata` for one stream;
/// it only ever turns the metadata off. Dolby Vision keeps its own statistics.
pub fn apply_hdr_dynamic(
    config: &mut butterpollo_config::config::Config,
    options: &BTreeMap<String, String>,
) -> Result<()> {
    if !hdr_dynamic_choice(options)? {
        config
            .values
            .insert("hdr_dynamic_metadata".into(), "false".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
