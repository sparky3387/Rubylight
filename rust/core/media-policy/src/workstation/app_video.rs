//! Compact, video-only encoder and capture projection for authenticated
//! workstation worker provisioning.
//!
//! Transfers only bounded whole-frame H.264/HEVC/AV1 parameters and an
//! explicit allowlist of GPU and encoder settings read by `ExactWindow` and
//! `Encoder::new_gpu_options`. Refuses unsupported codecs, malformed tuning
//! values, invalid combinations and control characters instead of silently
//! downgrading or changing the selected GPU.

use crate::{encoder_policy, nvenc, rtsp::Negotiated, stream_preset};
use anyhow::{Result, anyhow, bail, ensure};
use butterpollo_config::config::{Config, parse_boolean, parse_integer, unquote};
use rubylight_protocol::hdr;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Keep serialized `AppVideo` well under the 4096-byte control-channel cap.
const MAX_SERIALIZED_BYTES: usize = 3000;
const MAX_ADAPTER_NAME_CHARS: usize = 127;
const MAX_ADAPTER_NAME_BYTES: usize = 256;
const MAX_ADAPTER_PNP_ID_BYTES: usize = 200;

// Only tuning consumed by the worker's encoder belongs here. The host owns
// NVIDIA application profiles and virtual display VSync. Preserve absence so
// the selected preset can supply defaults without erasing explicit overrides.
const ENCODER_TUNING: &[&str] = &[
    "amd_usage",
    "amd_rc",
    "amd_peak_bitrate_ratio",
    "amd_vbv_buffer_frames",
    "amd_max_frame_size",
    "amd_qvbr_quality_level",
    "amd_preanalysis",
    "amd_vbaq",
    "amd_enforce_hrd",
    "amd_coder",
    "amd_ltr_frames",
    "amd_high_motion_quality_boost",
    "amd_smart_access_video",
    "amd_split_frame",
    "amd_av1_latency_mode",
    "amd_av1_screen_content",
    "amd_av1_tiles",
    "nvenc_rate_control",
    "nvenc_target_quality",
    "nvenc_peak_bitrate_ratio",
    "nvenc_twopass",
    "nvenc_spatial_aq",
    "nvenc_temporal_aq",
    "nvenc_split_encode",
    "nvenc_vbv_increase",
    "nvenc_weighted_prediction",
    "nvenc_h264_cavlc",
    "nvenc_insert_filler_data",
    "nvenc_min_qp_h264",
    "nvenc_min_qp_hevc",
    "nvenc_min_qp_av1",
];

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    fn from_u8(codec: u8) -> Result<Self> {
        match codec {
            0 => Ok(Self::H264),
            1 => Ok(Self::Hevc),
            2 => Ok(Self::Av1),
            _ => bail!("workstation video supports only H.264, HEVC or AV1"),
        }
    }

    const fn as_u8(self) -> u8 {
        match self {
            Self::H264 => 0,
            Self::Hevc => 1,
            Self::Av1 => 2,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EncoderChoice {
    #[default]
    Auto,
    Amf,
    Nvenc,
    Qsv,
}

impl EncoderChoice {
    fn is_default(&self) -> bool {
        *self == Self::Auto
    }

    fn parse(raw: &str) -> Result<Self> {
        match unquote(raw.trim()).trim() {
            "" | "auto" => Ok(Self::Auto),
            "amf" | "amdvce" | "amdvce_experimental" | "amdvce_ffmpeg" | "amdvce_legacy" => {
                Ok(Self::Amf)
            }
            "nvenc" | "nvenc_experimental" | "nvenc_legacy" => Ok(Self::Nvenc),
            "qsv" | "quicksync" => Ok(Self::Qsv),
            _ => bail!("unsupported workstation video encoder"),
        }
    }

    const fn as_config(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Amf => Some("amf"),
            Self::Nvenc => Some("nvenc"),
            Self::Qsv => Some("qsv"),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StreamPreset {
    LowestLatency,
    #[default]
    Balanced,
    Reference,
    Workstation,
}

impl StreamPreset {
    fn is_default(&self) -> bool {
        *self == Self::Balanced
    }

    fn parse(raw: &str) -> Result<Self> {
        if unquote(raw.trim()).trim().is_empty() {
            return Ok(Self::Balanced);
        }
        match stream_preset::find(raw).map(|preset| preset.id.as_str()) {
            Some("lowest_latency") => Ok(Self::LowestLatency),
            Some("balanced") => Ok(Self::Balanced),
            Some("reference") => Ok(Self::Reference),
            Some("workstation") => Ok(Self::Workstation),
            _ => bail!("unsupported stream_preset value"),
        }
    }

    const fn as_config(self) -> Option<&'static str> {
        match self {
            Self::LowestLatency => Some("lowest_latency"),
            Self::Balanced => None,
            Self::Reference => Some("reference"),
            Self::Workstation => Some("workstation"),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AmdQuality {
    #[default]
    Speed,
    Balanced,
    Quality,
    Auto,
}

impl AmdQuality {
    fn is_default(&self) -> bool {
        *self == Self::Speed
    }

    fn parse(raw: &str) -> Result<Self> {
        match unquote(raw.trim()).trim() {
            "" | "speed" => Ok(Self::Speed),
            "balanced" => Ok(Self::Balanced),
            "quality" => Ok(Self::Quality),
            "auto" => Ok(Self::Auto),
            _ => bail!("unsupported amd_quality value"),
        }
    }

    const fn as_config(self) -> Option<&'static str> {
        match self {
            Self::Speed => None,
            Self::Balanced => Some("balanced"),
            Self::Quality => Some("quality"),
            Self::Auto => Some("auto"),
        }
    }
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn default_csc_mode() -> u8 {
    2
}

fn is_default_csc_mode(value: &u8) -> bool {
    *value == 2
}

fn default_slices() -> u8 {
    1
}

fn is_default_slices(value: &u8) -> bool {
    *value == 1
}

fn default_nvenc_preset() -> u8 {
    1
}

fn is_default_nvenc_preset(value: &u8) -> bool {
    *value == 1
}

fn raw_setting<'a>(config: &'a Config, key: &str) -> Result<Option<&'a str>> {
    let Some(raw) = config.values.get(key) else {
        return Ok(None);
    };
    ensure!(
        !raw.chars().any(char::is_control),
        "control character in video setting {key}"
    );
    if unquote(raw.trim()).trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(raw.as_str()))
}

fn parse_bool_setting(config: &Config, key: &str, default: bool) -> Result<bool> {
    let Some(raw) = raw_setting(config, key)? else {
        return Ok(default);
    };
    parse_boolean(raw).ok_or_else(|| anyhow!("invalid boolean value for {key}"))
}

fn parse_nvenc_preset(config: &Config) -> Result<u8> {
    let Some(raw) = raw_setting(config, "nvenc_preset")? else {
        return Ok(1);
    };
    let preset =
        parse_integer(raw).ok_or_else(|| anyhow!("invalid integer value for nvenc_preset"))?;
    ensure!(
        (1..=7).contains(&preset),
        "nvenc_preset must be between 1 and 7"
    );
    Ok(preset as u8)
}

fn validate_adapter_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.trim() == name
            && name.len() <= MAX_ADAPTER_NAME_BYTES
            && name.chars().count() <= MAX_ADAPTER_NAME_CHARS
            && !name.chars().any(char::is_control)
            && !name.starts_with('/')
            && !name.contains(['\\', ':', '"'])
            && !name.contains("..")
            && !name
                .chars()
                .any(|ch| matches!(ch,'\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
        "invalid adapter_name"
    );
    Ok(())
}

fn parse_adapter_name(config: &Config) -> Result<Option<String>> {
    let Some(raw) = raw_setting(config, "adapter_name")? else {
        return Ok(None);
    };
    let raw = unquote(raw);
    validate_adapter_name(raw)?;
    Ok(Some(raw.to_owned()))
}

fn validate_adapter_pnp_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= MAX_ADAPTER_PNP_ID_BYTES && !id.chars().any(char::is_control),
        "invalid adapter_pnp_id"
    );
    let mut parts = id.split('\\');
    let (Some(bus), Some(hardware), Some(instance), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        bail!("invalid adapter_pnp_id format");
    };
    ensure!(
        bus.len() >= 2 && bus.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid adapter_pnp_id bus"
    );
    for segment in [hardware, instance] {
        ensure!(
            !segment.is_empty()
                && segment != "."
                && !segment.contains("..")
                && segment.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'&' | b'_' | b'-' | b'.' | b'{' | b'}')
                }),
            "invalid adapter_pnp_id segment"
        );
    }
    Ok(())
}

fn parse_adapter_pnp_id(config: &Config) -> Result<Option<String>> {
    let Some(raw) = raw_setting(config, "adapter_pnp_id")? else {
        return Ok(None);
    };
    let raw = unquote(raw);
    validate_adapter_pnp_id(raw)?;
    Ok(Some(raw.to_owned()))
}

/// Bounded video-only settings for provisioning an isolated Work app worker.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppVideo {
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    rate_millihz: u32,
    bitrate_kbps: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    configured_bitrate_kbps: u32,
    #[serde(
        default = "default_csc_mode",
        skip_serializing_if = "is_default_csc_mode"
    )]
    csc_mode: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    hdr: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    sdr_10bit: bool,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    hdr_format: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    dolby_vision_full_range: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    sdr_tone_map: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    yuv444: bool,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    chroma_packing: u8,
    #[serde(default = "default_slices", skip_serializing_if = "is_default_slices")]
    slices: u8,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    references: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    intra_refresh: bool,
    #[serde(default, skip_serializing_if = "EncoderChoice::is_default")]
    encoder: EncoderChoice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adapter_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adapter_pnp_id: Option<String>,
    #[serde(default, skip_serializing_if = "StreamPreset::is_default")]
    stream_preset: StreamPreset,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    encoder_tuning: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "AmdQuality::is_default")]
    amd_quality: AmdQuality,
    #[serde(default, skip_serializing_if = "is_false")]
    amd_realtime_gpu_priority: bool,
    #[serde(
        default = "default_nvenc_preset",
        skip_serializing_if = "is_default_nvenc_preset"
    )]
    nvenc_preset: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    pub nvenc_high_refresh: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    nvenc_realtime_hags: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    hdr_dynamic_metadata: bool,
}

impl AppVideo {
    fn to_negotiated(&self) -> Negotiated {
        Negotiated {
            width: self.width,
            height: self.height,
            fps: self.fps,
            rate_millihz: self.rate_millihz,
            bitrate_kbps: self.bitrate_kbps,
            configured_bitrate_kbps: self.configured_bitrate_kbps,
            csc_mode: self.csc_mode,
            codec: self.codec.as_u8(),
            hdr: self.hdr,
            sdr_10bit: self.sdr_10bit,
            hdr_format: self.hdr_format,
            dolby_vision_full_range: self.dolby_vision_full_range,
            sdr_tone_map: self.sdr_tone_map,
            yuv444: self.yuv444,
            chroma_packing: self.chroma_packing,
            slices: u32::from(self.slices),
            references: u32::from(self.references),
            intra_refresh: self.intra_refresh,
            whole_frames: true,
            ..Negotiated::default()
        }
    }

    /// Project the negotiated stream and host configuration down to bounded,
    /// allowlisted video-only settings for an isolated workstation worker.
    pub fn project(negotiated: &Negotiated, config: &Config) -> Result<Self> {
        negotiated.validate()?;
        ensure!(
            negotiated.whole_frames,
            "workstation video requires whole-frame encoding"
        );
        let codec = Codec::from_u8(negotiated.codec)?;
        let encoder = match raw_setting(config, "encoder")? {
            Some(raw) => EncoderChoice::parse(raw)?,
            None => EncoderChoice::Auto,
        };
        let adapter_name = parse_adapter_name(config)?;
        let adapter_pnp_id = parse_adapter_pnp_id(config)?;
        let stream_preset = match raw_setting(config, "stream_preset")? {
            Some(raw) => StreamPreset::parse(raw)?,
            None => StreamPreset::Balanced,
        };
        let mut encoder_tuning = BTreeMap::new();
        for &key in ENCODER_TUNING {
            if let Some(raw) = raw_setting(config, key)? {
                encoder_tuning.insert(key.to_owned(), raw.to_owned());
            }
        }
        let amd_quality = match raw_setting(config, "amd_quality")? {
            Some(raw) => AmdQuality::parse(raw)?,
            None => AmdQuality::Speed,
        };
        let amd_realtime_gpu_priority =
            parse_bool_setting(config, "amd_realtime_gpu_priority", false)?;
        let nvenc_preset = parse_nvenc_preset(config)?;
        let nvenc_high_refresh = parse_bool_setting(config, "nvenc_high_refresh", false)?;
        let nvenc_realtime_hags = parse_bool_setting(config, "nvenc_realtime_hags", true)?;
        let hdr_dynamic_metadata = parse_bool_setting(config, "hdr_dynamic_metadata", true)?;
        let sdr_tone_map = parse_bool_setting(config, "hdr_sdr_tone_map", negotiated.sdr_tone_map)?;

        let video = Self {
            codec,
            width: negotiated.width,
            height: negotiated.height,
            fps: negotiated.fps,
            rate_millihz: negotiated.rate_millihz,
            bitrate_kbps: negotiated.bitrate_kbps,
            configured_bitrate_kbps: negotiated.configured_bitrate_kbps,
            csc_mode: negotiated.csc_mode,
            hdr: negotiated.hdr,
            sdr_10bit: negotiated.sdr_10bit,
            hdr_format: negotiated.hdr_format,
            dolby_vision_full_range: negotiated.dolby_vision_full_range,
            sdr_tone_map,
            yuv444: negotiated.yuv444,
            chroma_packing: negotiated.chroma_packing,
            slices: negotiated.slices as u8,
            references: negotiated.references as u8,
            intra_refresh: negotiated.intra_refresh,
            encoder,
            adapter_name,
            adapter_pnp_id,
            stream_preset,
            encoder_tuning,
            amd_quality,
            amd_realtime_gpu_priority,
            nvenc_preset,
            nvenc_high_refresh,
            nvenc_realtime_hags,
            hdr_dynamic_metadata,
        };
        video.validate()?;
        Ok(video)
    }

    /// Validate all dimensions, codec/HDR/4:4:4/encoder combinations, adapter
    /// selectors, tuning bounds and serialized size against the worker cap.
    pub fn validate(&self) -> Result<()> {
        self.validated_tuning().map(drop)
    }

    fn validated_tuning(&self) -> Result<Config> {
        let negotiated = self.to_negotiated();
        negotiated.validate()?;
        ensure!(
            !(self.hdr && self.sdr_10bit),
            "workstation video cannot be both HDR and 10-bit SDR"
        );
        ensure!(
            !(self.hdr && self.codec == Codec::H264),
            "H.264 does not support HDR"
        );
        if self.hdr_format != 0 {
            ensure!(self.hdr, "hdr_format requires HDR");
            ensure!(
                hdr::single_bit(self.hdr_format),
                "hdr_format must select a single known HDR format"
            );
            if self.hdr_format & hdr::DOLBY_VISION_HEVC != 0 {
                ensure!(
                    self.codec == Codec::Hevc,
                    "Dolby Vision profile 8 requires HEVC"
                );
            }
            if self.hdr_format & hdr::DOLBY_VISION_AV1 != 0 {
                ensure!(
                    self.codec == Codec::Av1,
                    "Dolby Vision profile 10 requires AV1"
                );
            }
            if self.hdr_format == hdr::HLG {
                ensure!(
                    matches!(self.codec, Codec::Hevc | Codec::Av1) && self.chroma_packing == 0,
                    "HLG requires non-packed HEVC or AV1"
                );
            }
            if self.hdr_format & hdr::DOLBY_VISION != 0 {
                ensure!(
                    !self.yuv444 && self.chroma_packing == 0,
                    "Dolby Vision requires 4:2:0 video"
                );
            }
        }
        if self.dolby_vision_full_range {
            ensure!(
                self.codec == Codec::Hevc
                    && self.hdr
                    && self.hdr_format == hdr::DV_81
                    && negotiated.full_range(),
                "dolby_vision_full_range requires full-range HEVC Dolby Vision 8.1"
            );
        }
        if self.yuv444 {
            if let Some(reason) = nvenc::sdk_444_refusal(self.codec.as_u8()) {
                bail!("unsupported native 4:4:4 codec: {reason}");
            }
            ensure!(
                !matches!(self.encoder, EncoderChoice::Amf | EncoderChoice::Qsv),
                "native 4:4:4 is not supported by AMF or Intel Quick Sync"
            );
        }
        if matches!(self.encoder, EncoderChoice::Amf | EncoderChoice::Qsv) {
            ensure!(
                !(self.codec == Codec::H264 && negotiated.ten_bit()),
                "10-bit H.264 is not supported by AMF or Intel Quick Sync"
            );
        }
        if let Some(backend) = self.encoder.as_config() {
            encoder_policy::check_hdr(backend, &negotiated)?;
        }
        ensure!(
            (1..=7).contains(&self.nvenc_preset),
            "nvenc_preset must be between 1 and 7"
        );
        if let Some(name) = &self.adapter_name {
            validate_adapter_name(name)?;
        }
        if let Some(id) = &self.adapter_pnp_id {
            validate_adapter_pnp_id(id)?;
        }
        let encoded = serde_json::to_vec(self)?;
        ensure!(
            encoded.len() < MAX_SERIALIZED_BYTES,
            "workstation video settings exceed the serialized size limit"
        );
        // Validate the worker's input independently of the host projection.
        // Never allow arbitrary Config keys through the worker channel.
        let tuning = Config {
            values: self.encoder_tuning.clone(),
        };
        for key in tuning.values.keys() {
            ensure!(
                ENCODER_TUNING.contains(&key.as_str()),
                "unknown encoder tuning setting"
            );
            ensure!(
                raw_setting(&tuning, key)?.is_some(),
                "empty video setting {key}"
            );
        }
        tuning.validate_catalog_values()?;
        encoder_policy::check_amf_rate_limits(&tuning, &|key| tuning.values.contains_key(key))?;
        Ok(tuning)
    }

    /// Expand validated video settings into default-backed `Negotiated` and
    /// allowlist-only `Config` values for the isolated worker.
    pub fn expand(&self) -> Result<(Negotiated, Config)> {
        let mut config = self.validated_tuning()?;
        let negotiated = self.to_negotiated();
        if let Some(encoder) = self.encoder.as_config() {
            config.values.insert("encoder".into(), encoder.into());
        }
        if let Some(name) = &self.adapter_name {
            config.values.insert("adapter_name".into(), name.clone());
        }
        if let Some(id) = &self.adapter_pnp_id {
            config.values.insert("adapter_pnp_id".into(), id.clone());
        }
        if let Some(preset) = self.stream_preset.as_config() {
            config.values.insert("stream_preset".into(), preset.into());
        }
        if let Some(quality) = self.amd_quality.as_config() {
            config.values.insert("amd_quality".into(), quality.into());
        }
        if self.amd_realtime_gpu_priority {
            config
                .values
                .insert("amd_realtime_gpu_priority".into(), "true".into());
        }
        if self.nvenc_preset != 1 {
            config
                .values
                .insert("nvenc_preset".into(), self.nvenc_preset.to_string());
        }
        if self.nvenc_high_refresh {
            config
                .values
                .insert("nvenc_high_refresh".into(), "true".into());
        }
        if !self.nvenc_realtime_hags {
            config
                .values
                .insert("nvenc_realtime_hags".into(), "false".into());
        }
        if !self.hdr_dynamic_metadata {
            config
                .values
                .insert("hdr_dynamic_metadata".into(), "false".into());
        }
        if self.sdr_tone_map {
            config
                .values
                .insert("hdr_sdr_tone_map".into(), "true".into());
        }
        Ok((negotiated, config))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_protocol::packed444;

    fn base_negotiated() -> Negotiated {
        Negotiated {
            whole_frames: true,
            ..Negotiated::default()
        }
    }

    #[test]
    fn worker_preserves_explicit_tuning_and_keeps_host_driver_settings_private() {
        let stream = base_negotiated();
        let mut config = Config::parse("stream_preset=lowest_latency\nnvenc_latency_over_power=false\nnvidia_virtual_display_vsync=true").unwrap();
        let empty = AppVideo::project(&stream, &config).unwrap();
        let original = serde_json::to_string(&empty).unwrap();
        assert!(!original.contains("encoder_tuning"));
        assert!(serde_json::from_str::<AppVideo>(&original).unwrap() == empty);

        let settings = [
            ("amd_usage", "lowlatency_high_quality"),
            ("amd_rc", "qvbr"),
            ("amd_peak_bitrate_ratio", "1.25"),
            ("amd_vbv_buffer_frames", "0.5"),
            ("amd_max_frame_size", "3"),
            ("amd_qvbr_quality_level", "32"),
            ("amd_preanalysis", "true"),
            ("amd_vbaq", "enabled"),
            ("amd_enforce_hrd", "true"),
            ("amd_coder", "cavlc"),
            ("amd_ltr_frames", "0"),
            ("amd_high_motion_quality_boost", "disabled"),
            ("amd_smart_access_video", "enabled"),
            ("amd_split_frame", "disabled"),
            ("amd_av1_latency_mode", "lowest"),
            ("amd_av1_screen_content", "enabled"),
            ("amd_av1_tiles", "4"),
            ("nvenc_rate_control", "vbr"),
            ("nvenc_target_quality", "41"),
            ("nvenc_peak_bitrate_ratio", "1.25"),
            ("nvenc_twopass", "full_res"),
            ("nvenc_spatial_aq", "true"),
            ("nvenc_temporal_aq", "true"),
            ("nvenc_split_encode", "four_strips"),
            ("nvenc_vbv_increase", "350"),
            ("nvenc_weighted_prediction", "true"),
            ("nvenc_h264_cavlc", "true"),
            ("nvenc_insert_filler_data", "false"),
            ("nvenc_min_qp_h264", "10"),
            ("nvenc_min_qp_hevc", "15"),
            ("nvenc_min_qp_av1", "62"),
        ];
        for (key, value) in settings {
            config.values.insert(key.to_owned(), value.to_owned());
        }
        let video = AppVideo::project(&stream, &config).unwrap();
        let bytes = serde_json::to_vec(&video).unwrap();
        assert!(bytes.len() < MAX_SERIALIZED_BYTES);
        let decoded: AppVideo = serde_json::from_slice(&bytes).unwrap();
        let (stream, mut worker) = decoded.expand().unwrap();
        stream_preset::fill(&mut worker);
        for (key, value) in settings {
            assert_eq!(worker.get(key, ""), value, "{key}");
        }
        assert!(!worker.values.contains_key("nvenc_latency_over_power"));
        assert!(!worker.values.contains_key("nvidia_virtual_display_vsync"));
        assert!(!encoder_policy::amf_offers_invalidation(&worker));
        assert_eq!(encoder_policy::amf_ltr_frames(&worker, &stream), 0);
        let tuning = nvenc::Tuning::new(&worker, &stream).unwrap();
        assert_eq!(tuning.vbv_increase, 350);
        assert!(tuning.spatial_aq);
        assert_eq!(tuning.split, 4);
    }

    #[test]
    fn worker_rejects_unlisted_or_malformed_encoder_tuning_before_expansion() {
        let stream = base_negotiated();
        let mut video =
            serde_json::to_value(AppVideo::project(&stream, &Config::default()).unwrap()).unwrap();
        for (key, value) in [
            ("prep_cmd", "something"),
            ("nvenc_latency_over_power", "false"),
            ("nvidia_virtual_display_vsync", "true"),
            ("amd_ltr_frames", "5"),
            ("amd_max_frame_size", "0.5"),
            ("amd_preanalysis", "true\n"),
            ("amd_av1_tiles", "3"),
            ("nvenc_twopass", "unknown"),
            ("nvenc_spatial_aq", ""),
        ] {
            video["encoder_tuning"] = serde_json::json!({ (key): value });
            let decoded: AppVideo = serde_json::from_value(video.clone()).unwrap();
            assert!(decoded.validate().is_err(), "{key}");
            assert!(decoded.expand().is_err(), "{key}");
            if ENCODER_TUNING.contains(&key) && !value.is_empty() {
                let mut config = Config::default();
                config.values.insert(key.into(), value.into());
                assert!(AppVideo::project(&stream, &config).is_err(), "{key}");
            }
        }
    }

    #[test]
    fn preserves_codecs_hdr_444_and_allowlisted_tuning_across_round_trip() {
        let mut host_config = Config::default();
        host_config.values.insert("encoder".into(), "amdvce".into());
        host_config
            .values
            .insert("adapter_name".into(), "AMD Radeon RX 7900 XT".into());
        host_config.values.insert(
            "adapter_pnp_id".into(),
            r"PCI\VEN_1002&DEV_744C&SUBSYS_0E3A1002&REV_C8\6&12345678&0&0008".into(),
        );
        host_config
            .values
            .insert("stream_preset".into(), "lowest_latency".into());
        host_config
            .values
            .insert("amd_quality".into(), "balanced".into());
        host_config
            .values
            .insert("amd_realtime_gpu_priority".into(), "true".into());
        host_config.values.insert("nvenc_preset".into(), "5".into());
        host_config
            .values
            .insert("nvenc_high_refresh".into(), "true".into());
        host_config
            .values
            .insert("nvenc_realtime_hags".into(), "false".into());
        host_config
            .values
            .insert("hdr_dynamic_metadata".into(), "false".into());
        host_config
            .values
            .insert("hdr_sdr_tone_map".into(), "true".into());

        let negotiated = Negotiated {
            width: 2560,
            height: 1440,
            fps: 120,
            rate_millihz: 119_880,
            bitrate_kbps: 80_000,
            configured_bitrate_kbps: 100_000,
            csc_mode: 3,
            codec: 1,
            hdr: true,
            hdr_format: hdr::DV_81,
            dolby_vision_full_range: true,
            slices: 4,
            references: 6,
            intra_refresh: true,
            ..base_negotiated()
        };

        let projected = AppVideo::project(&negotiated, &host_config).unwrap();
        let bytes = serde_json::to_vec(&projected).unwrap();
        assert!(bytes.len() < MAX_SERIALIZED_BYTES);
        let decoded: AppVideo = serde_json::from_slice(&bytes).unwrap();
        assert!(projected == decoded);
        decoded.validate().unwrap();

        let (expanded_n, expanded_c) = decoded.expand().unwrap();
        expanded_n.validate().unwrap();
        assert_eq!(expanded_n.width, 2560);
        assert_eq!(expanded_n.height, 1440);
        assert_eq!(expanded_n.fps, 120);
        assert_eq!(expanded_n.rate_millihz, 119_880);
        assert_eq!(expanded_n.bitrate_kbps, 80_000);
        assert_eq!(expanded_n.configured_bitrate_kbps, 100_000);
        assert_eq!(expanded_n.csc_mode, 3);
        assert_eq!(expanded_n.codec, 1);
        assert!(expanded_n.hdr);
        assert!(!expanded_n.sdr_10bit);
        assert_eq!(expanded_n.hdr_format, hdr::DV_81);
        assert!(expanded_n.dolby_vision_full_range);
        assert!(expanded_n.sdr_tone_map);
        assert!(!expanded_n.yuv444);
        assert_eq!(expanded_n.chroma_packing, 0);
        assert_eq!(expanded_n.slices, 4);
        assert_eq!(expanded_n.references, 6);
        assert!(expanded_n.intra_refresh);
        assert!(expanded_n.whole_frames);

        assert_eq!(expanded_c.get("encoder", "auto"), "amf");
        assert_eq!(expanded_c.get("adapter_name", ""), "AMD Radeon RX 7900 XT");
        assert_eq!(
            expanded_c.get("adapter_pnp_id", ""),
            r"PCI\VEN_1002&DEV_744C&SUBSYS_0E3A1002&REV_C8\6&12345678&0&0008"
        );
        assert_eq!(
            expanded_c.get("stream_preset", "balanced"),
            "lowest_latency"
        );
        assert_eq!(expanded_c.get("amd_quality", "speed"), "balanced");
        assert!(expanded_c.boolean("amd_realtime_gpu_priority", false));
        assert_eq!(expanded_c.integer("nvenc_preset", 1), 5);
        assert!(expanded_c.boolean("nvenc_high_refresh", false));
        assert!(!expanded_c.boolean("nvenc_realtime_hags", true));
        assert!(!expanded_c.hdr_dynamic_metadata());
        assert!(expanded_c.hdr_sdr_tone_map());

        let reprojected = AppVideo::project(&expanded_n, &expanded_c).unwrap();
        assert!(projected == reprojected);

        // Packed 4:4:4 (including odd window geometry) and native 4:4:4.
        let packed = Negotiated {
            width: 1919,
            height: 1079,
            codec: 2,
            hdr: true,
            chroma_packing: packed444::LAYERED_VERSION,
            ..base_negotiated()
        };
        let mut qsv_cfg = Config::default();
        qsv_cfg.values.insert("encoder".into(), "quicksync".into());
        let packed_video = AppVideo::project(&packed, &qsv_cfg).unwrap();
        let (packed_n, packed_c) = packed_video.expand().unwrap();
        assert_eq!(
            (packed_n.width, packed_n.height, packed_n.codec),
            (1919, 1079, 2)
        );
        assert_eq!(packed_n.chroma_packing, packed444::LAYERED_VERSION);
        assert!(packed_n.hdr && !packed_n.yuv444);
        assert_eq!(packed_c.get("encoder", "auto"), "qsv");

        let native_444 = Negotiated {
            codec: 1,
            sdr_10bit: true,
            yuv444: true,
            ..base_negotiated()
        };
        let mut nv_cfg = Config::default();
        nv_cfg.values.insert("encoder".into(), "nvenc".into());
        let native_video = AppVideo::project(&native_444, &nv_cfg).unwrap();
        let (native_n, native_c) = native_video.expand().unwrap();
        assert!(native_n.yuv444 && native_n.sdr_10bit && !native_n.hdr);
        assert_eq!(native_c.get("encoder", "auto"), "nvenc");

        // Worst-case valid payload stays well under 3000 bytes.
        let mut max_cfg = host_config;
        max_cfg
            .values
            .insert("adapter_name".into(), "G".repeat(MAX_ADAPTER_NAME_CHARS));
        let max_pnp = format!(
            "PCI\\{}\\{}",
            "V".repeat(90),
            "I".repeat(MAX_ADAPTER_PNP_ID_BYTES - 95)
        );
        max_cfg.values.insert("adapter_pnp_id".into(), max_pnp);
        let max_video = AppVideo::project(&negotiated, &max_cfg).unwrap();
        assert!(serde_json::to_vec(&max_video).unwrap().len() < MAX_SERIALIZED_BYTES);
    }

    #[test]
    fn does_not_leak_unrelated_config_or_non_video_negotiated_fields() {
        let negotiated = Negotiated {
            display_width: 3840,
            display_height: 2160,
            launch_fec: 50,
            vrr_low_latency: true,
            pyrowave_records: true,
            pyrowave_client_link_mbps: 2500,
            client_wireless: true,
            client_recv_buf_kib: 4096,
            pyrowave_client_pace_mbps: 1200,
            pyrowave_row_order: true,
            packet_size: 1392,
            min_fec: 4,
            audio_channels: 8,
            audio_packet_ms: 10,
            audio_quality: true,
            encryption: 7,
            reliable_control: 1,
            moonlight_features: 0x01,
            video_qos: false,
            audio_qos: false,
            mic: true,
            mic_single_pkcs7: true,
            audio_codec: 2,
            ss_audio_codec_accept: Some("secret-audio-token".into()),
            audio_unchunked: true,
            capture_timing: true,
            fec_gf16: true,
            audio_pcm_rate_hz: 96_000,
            audio_pcm_bits: 24,
            audio_redundancy: true,
            cipher_choice: 2,
            audio_aead: true,
            ..base_negotiated()
        };

        let mut config = Config::default();
        config.values.insert("encoder".into(), "amf".into());
        for (key, value) in [
            ("credentials_file", r"C:\ProgramData\Butterpollo\creds.json"),
            ("file_state", r"C:\ProgramData\Butterpollo\state.json"),
            ("cert", r"C:\ProgramData\Butterpollo\cert.pem"),
            ("pkey", r"C:\ProgramData\Butterpollo\key.pem"),
            (
                "shared_folders",
                r#"[{"id":"docs","name":"Docs","path":"D:\\Secret"}]"#,
            ),
            ("nucleus_path", r"D:\Tools\Nucleus"),
            ("dvr_directory", r"D:\Clips"),
            ("output_name", r"\\.\DISPLAY1"),
            ("port", "47989"),
            ("sunshine_name", "SecretHost"),
            ("audio_sink", "Headphones"),
            ("capture", "ddx"),
            ("probe_amf_properties", "Usage=1"),
            ("encoder_focus", "centre"),
            ("encoder_focus_verify", "true"),
            ("rtx_hdr", "true"),
            ("wgc_user_helper", "true"),
            ("prep_cmd", "cmd.exe /c whoami"),
            ("unknown_setting", "leaked-value"),
        ] {
            config.values.insert(key.into(), value.into());
        }

        let projected = AppVideo::project(&negotiated, &config).unwrap();
        let json = serde_json::to_string(&projected).unwrap();
        for forbidden in [
            "secret-audio-token",
            "credentials_file",
            "creds.json",
            "file_state",
            "cert.pem",
            "key.pem",
            "shared_folders",
            "nucleus_path",
            "dvr_directory",
            "output_name",
            "SecretHost",
            "probe_amf_properties",
            "encoder_focus",
            "prep_cmd",
            "whoami",
            "unknown_setting",
            "leaked-value",
        ] {
            assert!(!json.contains(forbidden), "unexpected leak: {forbidden}");
        }

        let (expanded_n, expanded_c) = projected.expand().unwrap();
        assert_eq!(expanded_c.values.len(), 1);
        assert_eq!(
            expanded_c.values.get("encoder").map(String::as_str),
            Some("amf")
        );

        let defaults = Negotiated::default();
        assert_eq!(expanded_n.display_width, defaults.display_width);
        assert_eq!(expanded_n.display_height, defaults.display_height);
        assert_eq!(expanded_n.launch_fec, defaults.launch_fec);
        assert_eq!(expanded_n.vrr_low_latency, defaults.vrr_low_latency);
        assert_eq!(expanded_n.pyrowave_records, defaults.pyrowave_records);
        assert_eq!(expanded_n.client_wireless, defaults.client_wireless);
        assert_eq!(expanded_n.packet_size, defaults.packet_size);
        assert_eq!(expanded_n.min_fec, defaults.min_fec);
        assert_eq!(expanded_n.audio_channels, defaults.audio_channels);
        assert_eq!(expanded_n.encryption, defaults.encryption);
        assert_eq!(expanded_n.mic, defaults.mic);
        assert_eq!(expanded_n.ss_audio_codec_accept, None);
        assert_eq!(expanded_n.fec_gf16, defaults.fec_gf16);
        assert_eq!(expanded_n.cipher_choice, defaults.cipher_choice);
        assert_eq!(expanded_n.audio_aead, defaults.audio_aead);
    }

    #[test]
    fn refuses_unsupported_modes_invalid_widths_and_bad_combinations() {
        let default_cfg = Config::default();

        // Whole-frame requirement and unsupported codecs.
        assert!(AppVideo::project(&Negotiated::default(), &default_cfg).is_err());
        for bad_codec in [3, 4, 255] {
            let n = Negotiated {
                codec: bad_codec,
                ..base_negotiated()
            };
            assert!(AppVideo::project(&n, &default_cfg).is_err());
        }

        // Invalid widths/heights and rate/bitrate bounds.
        for bad in [
            Negotiated {
                width: 0,
                ..base_negotiated()
            },
            Negotiated {
                width: 62,
                ..base_negotiated()
            },
            Negotiated {
                width: 16386,
                ..base_negotiated()
            },
            Negotiated {
                width: 1921,
                ..base_negotiated()
            },
            Negotiated {
                width: 128,
                codec: 1,
                chroma_packing: packed444::VERSION,
                ..base_negotiated()
            },
            Negotiated {
                height: 8194,
                codec: 1,
                chroma_packing: packed444::VERSION,
                ..base_negotiated()
            },
            Negotiated {
                fps: 0,
                ..base_negotiated()
            },
            Negotiated {
                rate_millihz: 500,
                ..base_negotiated()
            },
            Negotiated {
                bitrate_kbps: 0,
                ..base_negotiated()
            },
            Negotiated {
                bitrate_kbps: 2_000_001,
                ..base_negotiated()
            },
            Negotiated {
                csc_mode: 6,
                ..base_negotiated()
            },
            Negotiated {
                slices: 17,
                ..base_negotiated()
            },
            Negotiated {
                references: 17,
                ..base_negotiated()
            },
        ] {
            assert!(AppVideo::project(&bad, &default_cfg).is_err());
        }

        // Unsupported HDR / 4:4:4 / codec / encoder combinations.
        let mut amf_cfg = Config::default();
        amf_cfg.values.insert("encoder".into(), "amf".into());
        let mut qsv_cfg = Config::default();
        qsv_cfg.values.insert("encoder".into(), "qsv".into());

        for (n, cfg) in [
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    sdr_10bit: true,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 0,
                    hdr: true,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: false,
                    hdr_format: hdr::PQ,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 2,
                    hdr: true,
                    hdr_format: hdr::DV_81,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    hdr_format: hdr::DV_101,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    hdr_format: hdr::DV_81 | hdr::HLG,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    hdr_format: hdr::DV_81_FULL_RANGE,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    hdr_format: hdr::DV_81,
                    dolby_vision_full_range: true,
                    csc_mode: 2,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    hdr_format: hdr::DV_81,
                    yuv444: true,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    hdr_format: hdr::HLG,
                    chroma_packing: packed444::VERSION,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 2,
                    yuv444: true,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    yuv444: true,
                    chroma_packing: packed444::VERSION,
                    ..base_negotiated()
                },
                &default_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    yuv444: true,
                    ..base_negotiated()
                },
                &amf_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    yuv444: true,
                    ..base_negotiated()
                },
                &qsv_cfg,
            ),
            (
                Negotiated {
                    codec: 0,
                    sdr_10bit: true,
                    ..base_negotiated()
                },
                &amf_cfg,
            ),
            (
                Negotiated {
                    codec: 1,
                    hdr: true,
                    hdr_format: hdr::DV_81,
                    ..base_negotiated()
                },
                &qsv_cfg,
            ),
        ] {
            assert!(AppVideo::project(&n, cfg).is_err());
        }
    }

    #[test]
    fn rejects_malicious_tuning_control_characters_and_unknown_json_fields() {
        let base = base_negotiated();
        for (key, bad_value) in [
            ("encoder", "software"),
            ("encoder", "pyrowave"),
            ("encoder", "mediafoundation"),
            ("encoder", "AMF"),
            ("encoder", "amf\n"),
            ("stream_preset", "turbo"),
            ("amd_quality", "ultra"),
            ("nvenc_preset", "0"),
            ("nvenc_preset", "8"),
            ("nvenc_preset", "-1"),
            ("nvenc_preset", "fast"),
            ("nvenc_preset", "3\t"),
            ("amd_realtime_gpu_priority", "maybe"),
            ("nvenc_realtime_hags", "2"),
            ("hdr_dynamic_metadata", "true\0"),
            ("hdr_sdr_tone_map", "invalid"),
            ("adapter_name", "GPU\nEvil"),
            ("adapter_name", "GPU\x1b[31m"),
            ("adapter_name", r"C:\Windows\System32\cmd.exe"),
            ("adapter_name", "../evil"),
            ("adapter_name", "C:/Windows/app.exe"),
            ("adapter_name", "/private/app"),
            ("adapter_name", "GPU\u{202e}exe"),
            ("adapter_name", " LeadingSpace"),
            ("adapter_pnp_id", r"C:\Windows\System32"),
            (
                "adapter_pnp_id",
                r"\\.\pipe\Butterpollo.Workstation.Owner.1",
            ),
            ("adapter_pnp_id", r"..\VEN_1002\0"),
            ("adapter_pnp_id", r"PCI\VEN_1002\0\extra"),
            ("adapter_pnp_id", r"PCI\VEN_1002\0;calc"),
            ("adapter_pnp_id", "PCI\\VEN_1002\\0\r"),
        ] {
            let mut cfg = Config::default();
            cfg.values.insert(key.into(), bad_value.into());
            assert!(
                AppVideo::project(&base, &cfg).is_err(),
                "expected rejection for {key}={bad_value:?}"
            );
        }

        // Oversized adapter selectors.
        let mut long_name = Config::default();
        long_name.values.insert(
            "adapter_name".into(),
            "A".repeat(MAX_ADAPTER_NAME_CHARS + 1),
        );
        assert!(AppVideo::project(&base, &long_name).is_err());

        let mut long_pnp = Config::default();
        long_pnp.values.insert(
            "adapter_pnp_id".into(),
            format!("PCI\\{}\\{}", "A".repeat(100), "B".repeat(100)),
        );
        assert!(AppVideo::project(&base, &long_pnp).is_err());

        // Strict serde deny_unknown_fields and closed enum variants.
        for bad_json in [
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"extra":1}"#,
            r#"{"codec":"pyrowave","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000}"#,
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"encoder":"software"}"#,
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"amd_quality":"ultra"}"#,
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"stream_preset":"fast"}"#,
        ] {
            assert!(
                serde_json::from_str::<AppVideo>(bad_json).is_err(),
                "expected serde rejection for {bad_json}"
            );
        }

        // Structurally typed JSON with invalid semantics must fail validate() and expand().
        for invalid_semantic_json in [
            r#"{"codec":"h264","width":1921,"height":1080,"fps":60,"bitrate_kbps":20000}"#,
            r#"{"codec":"hevc","width":128,"height":1080,"fps":60,"bitrate_kbps":20000,"chroma_packing":1}"#,
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"nvenc_preset":9}"#,
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"adapter_name":""}"#,
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"adapter_name":"GPU\u0000"}"#,
            r#"{"codec":"h264","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"adapter_pnp_id":"C:\\Windows\\System32"}"#,
            r#"{"codec":"hevc","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"hdr":true,"sdr_10bit":true}"#,
            r#"{"codec":"av1","width":1920,"height":1080,"fps":60,"bitrate_kbps":20000,"yuv444":true}"#,
        ] {
            let parsed: AppVideo = serde_json::from_str(invalid_semantic_json).unwrap();
            assert!(
                parsed.validate().is_err(),
                "expected validate() rejection for {invalid_semantic_json}"
            );
            assert!(
                parsed.expand().is_err(),
                "expected expand() rejection for {invalid_semantic_json}"
            );
        }
    }
}
