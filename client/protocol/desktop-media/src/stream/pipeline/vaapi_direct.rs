//! Native VA-API pipeline driver (only when native decoders are enabled — the
//! `native_decoders` setting, with `NIGHTJAR_NATIVE_DECODER` overriding; Linux):
//! the synchronous counterpart of `v4l2_direct` — access units go through Phase 1's
//! parser into the `vaapi_decode` session, and each decoded picture is queued as
//! [`Picture::VaapiVideo`] with its surface lease. The session opens lazily on the
//! first parseable access unit (the SPS/PPS it needs live there, as the other
//! drivers' do), and every failure — parse, open, decode, parameter or size change,
//! stall — is an `Err` the caller turns into the sticky FFmpeg fallback, never a
//! silent decoder switch. No GPU execution is claimed: this rung has not decoded on
//! a real VA-API driver yet (the ignored gate in `vaapi_decode` is the NUC run).
//!
//! Differences from `v4l2_direct`, by the session's contract: decode is synchronous
//! (one access unit in, its picture out — there is no OUTPUT-queue FIFO to
//! attribute). Colour transfers propagate exactly as the other rungs carry them:
//! every parsed VUI transfer (HLG 18/ARIB STD-B67, PQ, SDR, unspecified) rides the
//! picture's meta through `meta_color_trc`, so an HLG picture reaches the
//! presenter's HLG route (`native_picture_route` -> `HlgImported`, as on
//! `v4l2_direct`) instead of being refused here. A same-size parameter change
//! flushes the session
//! (`Session::flush`: context destroyed/recreated); a coded-size change on a
//! keyframe access unit drops the session and parser state, rebuilds fresh, and
//! retries that access unit exactly once — leased surfaces from the old session
//! stay valid (the lease holds the session's inner), so nothing on screen is
//! disturbed. On a non-keyframe, or when the retry fails, the change is refused
//! visibly to FFmpeg.
//!
//! The rung opens only when the presenter can import the session's pictures: on
//! the OpenGL/EGL renderer the DMA-BUF importer takes the lease's exported
//! descriptor (`upload_vaapi`), which is what `Decoder::dmabuf` reports. 10-bit
//! (P010) is refused at the rung: the importer takes NV12 layers only, and the
//! session opens 8-bit streams only this wave.

use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(target_os = "linux")]
use nightjar_core::session;
use nightjar_core::session::{DecodeStatus, VideoSetup};
use nightjar_core::video::Frame;

#[cfg(target_os = "linux")]
use super::Decoded;
use super::Shared;
#[cfg(target_os = "linux")]
use super::native_common::{
    DmabufMetaInput, ParseErrorCtx, Parsed, arm_stall_since, build_dmabuf_meta, check_stall,
    finish_rebuild, frame_pts, handle_parse_error, note_decoded_progress, parsed_display_size,
    parsed_is_keyframe, record_decode_window, record_pipeline_full_drop,
    require_eight_bit_420_dmabuf, resolve_picture_geometry,
};
use super::native_common::{H264HevcParsers, native_codec_of};
use crate::native_decode::Codec;

/// Whether the presenter can import native VA-API pictures: `upload_vaapi` in the
/// presenter hands the lease's descriptor to the EGL DMA-BUF importer on Linux
/// (mirroring `v4l2_direct::presenter_wired`); the call site additionally requires
/// this pipeline's `dmabuf` flag: the OpenGL renderer that imports.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn presenter_wired() -> bool {
    cfg!(target_os = "linux")
}

/// The native rung's pure gate (see [`super::native_common::dmabuf_rung_eligible`]).
#[cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]
pub(super) use super::native_common::dmabuf_rung_eligible as rung_eligible;

/// The decoder name the rung announces.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn decoder_name(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "h264 vaapi (direct)",
        Codec::Hevc => "hevc vaapi (direct)",
        Codec::Av1 => "av1 vaapi (direct)",
    }
}

/// Whether a VA-API render node offers `codec` VLD decode (the rung's probe over
/// `/dev/dri/renderD*`, cached per codec process-wide): the rung preempts FFmpeg's
/// order only when this finds a device. Linux-only libva calls; false elsewhere.
#[cfg(target_os = "linux")]
pub(super) fn probe_found(codec: Codec) -> bool {
    crate::native_decode::vaapi_probe_found(codec)
}

/// Non-Linux: no VA-API node can be probed (see [`probe_found`]).
#[cfg(not(target_os = "linux"))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn probe_found(_codec: Codec) -> bool {
    false
}

/// The (coded size, VA profile, bit depth, chroma format) a session was opened for;
/// any change requires rebuilding `VaapiSession` because `VAConfig`/`VAProfile` and surface
/// RT formats are immutable after `vaCreateConfig`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OpenedKey {
    pub(super) size: (u32, u32),
    pub(super) profile: i32,
    pub(super) bit_depth: u8,
    pub(super) chroma_format_idc: u8,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyChangeAction {
    Keep,
    RebuildSession,
    Refuse,
}

/// Decides whether a mid-stream session parameter change reuses the open session, rebuilds a
/// fresh session on a keyframe (once per submit), or refuses to the FFmpeg fallback.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn classify_key_change(
    opened: OpenedKey,
    incoming: OpenedKey,
    is_keyframe: bool,
    already_rebuilt: bool,
) -> KeyChangeAction {
    if opened == incoming {
        return KeyChangeAction::Keep;
    }
    if !already_rebuilt && super::rebuild_decision(super::RebuildKind::ParameterChange, is_keyframe)
    {
        KeyChangeAction::RebuildSession
    } else {
        KeyChangeAction::Refuse
    }
}

/// Live native VA-API decoder state owned by [`super::Decoder`]. The first access
/// unit that parses opens the session; until then non-IDR pictures are dropped
/// asking for a key frame, as the other drivers' session-less states do.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) struct VaapiDirect {
    setup: VideoSetup,
    shared: Arc<Shared>,
    codec: Codec,
    parsers: H264HevcParsers,
    #[cfg(target_os = "linux")]
    session: Option<crate::native_decode::VaapiSession>,
    /// The (coded size, VA profile, bit depth, chroma) the session was opened for:
    /// any change mid-stream rebuilds once on a keyframe (else refuses visibly).
    #[cfg(target_os = "linux")]
    opened_key: Option<OpenedKey>,
    last_decoded_count: u64,
    stall_since_us: Option<u64>,
    said_full: bool,
    /// In-rung session rebuilds this stream (size/profile change on a keyframe):
    /// counted for the log line, deliberately uncapped — see
    /// `pipeline::rebuild_decision`.
    rebuilds: u64,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl VaapiDirect {
    pub(super) fn new(setup: VideoSetup, shared: Arc<Shared>) -> Self {
        let last_decoded_count = shared.counters.decoded.load(Ordering::Relaxed);
        let codec = native_codec_of(&setup);
        Self {
            setup,
            shared,
            codec,
            parsers: H264HevcParsers::new(),
            #[cfg(target_os = "linux")]
            session: None,
            #[cfg(target_os = "linux")]
            opened_key: None,
            last_decoded_count,
            stall_since_us: None,
            said_full: false,
            rebuilds: 0,
        }
    }

    /// Submits one access unit. `Err(reason)` means the native path cannot run for
    /// this stream and the caller falls back to FFmpeg stickily; a pool with every
    /// surface leased (`PipelineFull` on decode) drops this access unit counted,
    /// and the stall bound (1.5 s) decides if that persists into a fallback.
    pub(super) fn submit_frame(&mut self, frame: &Frame) -> Result<DecodeStatus, String> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = frame;
            Err("the native VA-API decoder is Linux-only".to_owned())
        }
        #[cfg(target_os = "linux")]
        self.submit_frame_linux(frame)
    }
}

#[cfg(target_os = "linux")]
impl VaapiDirect {
    /// Drops the session and the active codec's parser state for an in-rung
    /// rebuild: the retry of the same (keyframe) access unit re-seeds the parser
    /// and opens a fresh session at the new size. Pictures already leased to the
    /// presenter keep their old session's inner alive (the lease holds it), so
    /// dropping the session here cannot disturb what is on screen. The
    /// decoded-count sync re-bases to the shared counter and the stall clock
    /// restarts with the new session; the shared counters keep running, and no
    /// refused state is touched — the stream was never refused.
    fn reset_for_rebuild(&mut self) {
        self.session = None;
        self.opened_key = None;
        self.parsers.reset(self.codec);
        self.last_decoded_count = self.shared.counters.decoded.load(Ordering::Relaxed);
        finish_rebuild(
            &mut self.stall_since_us,
            &mut self.said_full,
            &mut self.rebuilds,
        );
    }

    fn submit_frame_linux(&mut self, frame: &Frame) -> Result<DecodeStatus, String> {
        use crate::media::Picture;
        use crate::native_decode::vaapi_decode::{VaSessionParams, VaapiDecodeError};

        let now_us = session::now_us();
        let decoded_now = self.shared.counters.decoded.load(Ordering::Relaxed);
        note_decoded_progress(
            &mut self.last_decoded_count,
            &mut self.stall_since_us,
            decoded_now,
        );
        check_stall(self.stall_since_us, now_us, "native VA-API video")?;

        let started = session::now_us();
        // Parse -> open/flush -> decode, retried exactly once after an in-rung
        // rebuild (`rebuilt`): a coded-size change on a keyframe drops the session
        // and parser state and re-runs this body on the same access unit, whose
        // parameter sets re-seed the fresh parser and open the fresh session.
        let mut rebuilt = false;
        'attempt: loop {
            if self.codec == Codec::Av1 {
                return Err(
                    "native VA-API decoder requested but AV1 is not supported (H.264/HEVC only); falling back to FFmpeg"
                        .into(),
                );
            }
            let parsed = match self.parsers.parse_access_unit(self.codec, frame.data()) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return handle_parse_error(
                        &self.shared,
                        &mut self.stall_since_us,
                        ParseErrorCtx {
                            started,
                            waiting_for_idr: self.session.is_none(),
                            rebuilt,
                            frame_type: frame.frame_type,
                            backend_label: "native VA-API",
                            codec: self.codec,
                        },
                        error,
                    );
                }
            };
            // HLG (transfer 18) is accepted here, as on the V4L2 rung: the
            // parsed transfer rides each picture's meta at queue time via
            // `meta_color_trc`, where the presenter's HLG route
            // (`hdr && color_trc == TRC_HLG`) draws it.
            // 8-bit 4:2:0 only: the rung admits nothing else (the EGL importer takes
            // NV12 layers and the session opens 8-bit only), so a stream outside
            // that shape parsed here refuses visibly and is never copied through
            // another path.
            require_eight_bit_420_dmabuf(
                &self.shared,
                &parsed,
                "native VA-API",
                "10-bit and 4:4:4 are refused here, not copied",
            )?;
            let (params, bit_depth, chroma_format_idc) = match &parsed {
                Parsed::H264(info) => (
                    VaSessionParams::h264(&info.params),
                    info.params.bit_depth_luma,
                    info.params.chroma_format_idc,
                ),
                Parsed::Hevc(info) => (
                    VaSessionParams::hevc(&info.params),
                    info.params.bit_depth_luma_minus8.saturating_add(8),
                    info.params.chroma_format_idc,
                ),
                Parsed::Av1(_) => {
                    return Err(
                        "native VA-API decoder requested but AV1 is not supported (H.264/HEVC only); falling back to FFmpeg"
                            .into(),
                    );
                }
            };
            let params = params
                .map_err(|error| format!("native VA-API session parameters refused: {error}"))?;
            let key = OpenedKey {
                size: (params.coded_width, params.coded_height),
                profile: params.profile,
                bit_depth,
                chroma_format_idc,
            };

            if self.session.is_none() {
                let session = crate::native_decode::VaapiSession::open_first(params)
                    .map_err(|error| format!("native VA-API session refused: {error}"))?;
                eprintln!(
                    "nightjar: video decoder {} ({})",
                    decoder_name(self.codec),
                    session.path()
                );
                arm_stall_since(&mut self.stall_since_us, started);
                self.opened_key = Some(key);
                self.session = Some(session);
            } else if let Some(opened) = self.opened_key {
                match classify_key_change(
                    opened,
                    key,
                    parsed_is_keyframe(&parsed, frame.frame_type),
                    rebuilt,
                ) {
                    KeyChangeAction::Keep => {}
                    KeyChangeAction::RebuildSession => {
                        eprintln!(
                            "nightjar: native VA-API stream parameters changed mid-stream ({}x{} profile {} to {}x{} profile {}) on a keyframe; rebuilding the session and retrying this access unit once",
                            opened.size.0,
                            opened.size.1,
                            opened.profile,
                            key.size.0,
                            key.size.1,
                            key.profile,
                        );
                        self.reset_for_rebuild();
                        rebuilt = true;
                        continue 'attempt;
                    }
                    KeyChangeAction::Refuse => {
                        self.shared
                            .counters
                            .decode_errors
                            .fetch_add(1, Ordering::Relaxed);
                        return Err(format!(
                            "native VA-API stream parameters changed mid-stream ({}x{} profile {} to {}x{} profile {}); refusing instead of reusing incompatible VA config/surfaces, falling back to FFmpeg",
                            opened.size.0,
                            opened.size.1,
                            opened.profile,
                            key.size.0,
                            key.size.1,
                            key.profile,
                        ));
                    }
                }
            }

            let session = self.session.as_ref().expect("opened above");
            let decode_once = || match &parsed {
                Parsed::H264(info) => session.decode_h264(frame.data(), info),
                Parsed::Hevc(info) => session.decode_hevc(frame.data(), info),
                Parsed::Av1(_) => unreachable!("AV1 refused before VA-API decode"),
            };
            let decoded = match decode_once() {
                Ok(decoded) => decoded,
                Err(VaapiDecodeError::PipelineFull) => {
                    let _ = self.shared.evict_oldest();
                    match decode_once() {
                        Ok(decoded) => decoded,
                        Err(VaapiDecodeError::PipelineFull) => {
                            return Ok(record_pipeline_full_drop(
                                &self.shared,
                                &mut self.stall_since_us,
                                &mut self.said_full,
                                started,
                                "nightjar: native VA-API: every surface is leased or referenced, dropping this frame (counted, not repeated)",
                            ));
                        }
                        Err(error) => {
                            self.shared
                                .counters
                                .decode_errors
                                .fetch_add(1, Ordering::Relaxed);
                            return Err(format!("native VA-API decode failed: {error}"));
                        }
                    }
                }
                Err(error) => {
                    self.shared
                        .counters
                        .decode_errors
                        .fetch_add(1, Ordering::Relaxed);
                    return Err(format!("native VA-API decode failed: {error}"));
                }
            };

            let ready = session::now_us();
            let counters = &self.shared.counters;
            counters.decoded.fetch_add(1, Ordering::Relaxed);
            counters.record_decode_us(ready.saturating_sub(started));
            record_decode_window(&self.shared, frame.enqueue_time_us, started, ready);
            self.stall_since_us = None;

            let (p_display_w, p_display_h) = parsed_display_size(&parsed);
            let setup = self.setup;
            let pts = frame_pts(frame.number, frame.rtp_timestamp);
            let (lease_w, lease_h) = decoded.lease.coded_size();
            let (width, height, coded_width, coded_height, visible) =
                resolve_picture_geometry(setup, p_display_w, p_display_h, lease_w, lease_h);
            let meta = build_dmabuf_meta(DmabufMetaInput {
                setup: &setup,
                parsed: &parsed,
                width,
                height,
                coded_width,
                coded_height,
                ten_bit: false,
                pts,
                session_generation: decoded.lease.generation(),
            });
            self.shared.queue(Decoded {
                picture: Picture::VaapiVideo {
                    lease: Box::new(decoded.lease),
                    meta,
                },
                setup,
                rtp: frame.rtp_timestamp,
                number: frame.number,
                receive_us: frame.receive_time_us,
                enqueue_us: frame.enqueue_time_us,
                input_us: started,
                ready_us: ready,
                host_latency: frame.host_processing_latency,
                capture_start_host_us: frame.capture_start_host_us,
                early: 0,
                first_block_us: 0,
                visible,
            });
            break;
        }
        Ok(DecodeStatus::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presenter_wiring_gates_the_rung_on_its_lease_contract() {
        // Pin the presenter entry itself (via the `VideoTexture` type path: the
        // `upload` module is private to `present`, the method is `pub(crate)`), so
        // deleting `upload_vaapi` fails to compile here; also pin the lease
        // contract the presenter consumes (coded size + descriptor), plus the
        // wiring flag actually gating the rung.
        #[cfg(target_os = "linux")]
        {
            let _upload_entry = crate::stream::present::VideoTexture::upload_vaapi;
            let _descriptor = crate::native_decode::VaapiOutputLease::descriptor;
            let _coded_size = crate::native_decode::VaapiOutputLease::coded_size;
            let _generation = crate::native_decode::VaapiOutputLease::generation;
            assert!(
                presenter_wired(),
                "the Linux presenter imports native VA-API pictures (upload_vaapi)"
            );
        }
        #[cfg(not(target_os = "linux"))]
        assert!(
            !presenter_wired(),
            "no DMA-BUF import entry off Linux: the rung stays refused"
        );
        assert_eq!(
            rung_eligible(
                true,
                Codec::H264,
                false,
                false,
                0,
                false,
                presenter_wired(),
                true,
                true
            ),
            presenter_wired(),
            "with every other condition met the rung opens exactly where the presenter can import"
        );
    }

    #[test]
    fn same_size_profile_change_rebuilds_instead_of_flushing_stale_config() {
        let base = OpenedKey {
            size: (1920, 1080),
            profile: 7,
            bit_depth: 8,
            chroma_format_idc: 1,
        };
        assert_eq!(
            classify_key_change(base, base, false, false),
            KeyChangeAction::Keep
        );
        let new_profile = OpenedKey {
            profile: 18,
            ..base
        };
        assert_eq!(
            classify_key_change(base, new_profile, true, false),
            KeyChangeAction::RebuildSession,
            "same-size profile change on keyframe must recreate VAConfig via session rebuild"
        );
        assert_eq!(
            classify_key_change(base, new_profile, false, false),
            KeyChangeAction::Refuse,
            "non-keyframe profile change must refuse cleanly"
        );
        assert_eq!(
            classify_key_change(base, new_profile, true, true),
            KeyChangeAction::Refuse,
            "second mismatch after rebuild must refuse"
        );
    }
}
