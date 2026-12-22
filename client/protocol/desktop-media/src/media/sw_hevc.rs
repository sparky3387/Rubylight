//! libde265 software HEVC decoding: the last-resort floor when FFmpeg has no HEVC software
//! decoder to open, behind the same `send`/`receive` seam as the FFmpeg `VideoDecoder` and
//! mirroring the rav1d AV1 floor (`media::sw_av1`).
//!
//! A thin hand-written FFI over `de265.h` (no bindings crate): an Annex B access unit — the
//! same bytes the FFmpeg HEVC decoder is fed, `media::VideoDecoder::send_packet` passes, with
//! the trailing shard padding trimmed as its `access_unit` does — goes in with
//! `de265_push_data` plus `de265_push_end_of_frame`, `de265_decode` runs it (WPP/tile worker
//! threads from `de265_start_worker_threads`), and planar pictures come out of
//! `de265_get_next_picture` to be copied into pooled `AVFrame`s (`FRAME_YUV420P`/
//! `FRAME_YUV420P10`, and the 4:4:4 kinds), which the presenter already uploads. libde265
//! stores more than 8-bit samples in the low bits of each 16-bit word, as the
//! `AV_PIX_FMT_YUV420P10LE`/`AV_PIX_FMT_YUV444P10LE` kinds carry them, so its planes copy
//! across respecting their strides (its own `dec265` converts down from the low bits).
//!
//! Only opened by `VideoDecoder::open_for` for the software rung (`Hardware::None`, HEVC) when
//! FFmpeg cannot open its HEVC decoder at all: FFmpeg-first behaviour is unchanged wherever
//! FFmpeg's HEVC decoder opens. Pictures with no presenter kind (monochrome, 4:2:2, bit depths
//! other than 8 and 10) are refused, as the AV1 floor refuses its unshowable shapes.

use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::Arc;

use super::decoder::Received;
use super::ffi::*;
use super::frame::{Frame, FramePool};

/// libde265's `de265_error`: 0 is `DE265_OK`, 1..=21 are errors, 1000 and up are warnings
/// `de265_isOK` accepts.
type De265Error = c_int;
/// `DE265_ERROR_WAITING_FOR_INPUT_DATA`: decoding stalled for want of more input.
const DE265_WAITING_FOR_INPUT_DATA: De265Error = 13;
/// `de265_chroma_420`.
const CHROMA_420: c_int = 1;
/// `de265_chroma_444`.
const CHROMA_444: c_int = 3;

unsafe extern "C" {
    /// `de265_decoder_context` is opaque in `de265.h`.
    fn de265_new_decoder() -> *mut c_void;
    fn de265_free_decoder(context: *mut c_void) -> De265Error;
    /// Starts libde265's WPP/tile worker threads (the 1.1.x spelling of thread counts; there
    /// is no `de265_set_threads` nor thread-merge parameter in this API).
    fn de265_start_worker_threads(context: *mut c_void, threads: c_int) -> De265Error;
    fn de265_push_data(
        context: *mut c_void,
        data: *const c_void,
        length: c_int,
        pts: i64,
        user_data: *mut c_void,
    ) -> De265Error;
    fn de265_push_end_of_frame(context: *mut c_void);
    fn de265_decode(context: *mut c_void, more: *mut c_int) -> De265Error;
    fn de265_flush_data(context: *mut c_void) -> De265Error;
    fn de265_reset(context: *mut c_void);
    fn de265_isOK(error: De265Error) -> c_int;
    /// Removes the next picture from the output queue and releases it for reuse: the returned
    /// image is only valid until the next decoder call, so its planes are copied out at once.
    fn de265_get_next_picture(context: *mut c_void) -> *const c_void;
    fn de265_get_image_width(image: *const c_void, channel: c_int) -> c_int;
    fn de265_get_image_height(image: *const c_void, channel: c_int) -> c_int;
    fn de265_get_chroma_format(image: *const c_void) -> c_int;
    fn de265_get_bits_per_pixel(image: *const c_void, channel: c_int) -> c_int;
    fn de265_get_image_plane(image: *const c_void, channel: c_int, stride: *mut c_int)
    -> *const u8;
    fn de265_get_image_PTS(image: *const c_void) -> i64;
    fn de265_get_image_full_range_flag(image: *const c_void) -> c_int;
    fn de265_get_image_colour_primaries(image: *const c_void) -> c_int;
    fn de265_get_image_transfer_characteristics(image: *const c_void) -> c_int;
    fn de265_get_image_matrix_coefficients(image: *const c_void) -> c_int;
}

/// The libde265 decode thread count for the FFmpeg plumbing's `threads` (pipeline's
/// `software_threads`, capped there at 4): a non-positive count asks for this machine's
/// parallelism, capped so a many-core host does not drown in libde265 workers.
fn thread_count(threads: c_int) -> c_int {
    if threads > 0 {
        return threads.clamp(1, 256);
    }
    std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as c_int
}

/// Whether libde265 accepts `code` (`DE265_OK` or a warning).
fn is_ok(code: De265Error) -> bool {
    // SAFETY: `de265_isOK` is a pure check of the error code.
    unsafe { de265_isOK(code) != 0 }
}

/// A libde265 HEVC decoder with the FFmpeg decoder's seam: [`Self::send`] an access unit with
/// its pts, then [`Self::receive`] pictures until `Received::None`. Decoding runs on
/// libde265's worker threads; the calling thread only pushes input and copies pictures out.
pub(crate) struct SwHevc {
    /// The libde265 decoder context (`de265_new_decoder`'s); null once closed.
    context: *mut c_void,
    /// The empty frame structures pictures are made from, shared with the `VideoDecoder` this
    /// floor stands inside (its own pool for a standalone decoder).
    frames: Arc<FramePool>,
    /// Pts of frames sent whose picture has not come out, in order: a picture's own timestamp
    /// (the pts given at push) is preferred, this is the fallback.
    pending_pts: VecDeque<i64>,
}

// SAFETY: As for `VideoDecoder` (media/decoder.rs): the libde265 context moves between threads
// but is only accessed by its decoder thread (libde265's own worker threads are internal to
// it); pictures it made are the pool's `AVFrame`s.
unsafe impl Send for SwHevc {}

impl SwHevc {
    /// Opens a decoder with `threads` libde265 worker threads (0 asks `thread_count`), making
    /// pictures from `frames` (the uniting `VideoDecoder`'s pool, so pictures recycle the
    /// same structures an FFmpeg decoder's do; a standalone decoder passes a pool of its own).
    pub(super) fn with_pool(threads: c_int, frames: Arc<FramePool>) -> Result<Self, String> {
        // SAFETY: `de265_new_decoder` returns a fresh context or null.
        let context = unsafe { de265_new_decoder() };
        if context.is_null() {
            return Err("libde265 did not open (no decoder context)".into());
        }
        // SAFETY: `context` is the fresh decoder above, not yet freed.
        let started = unsafe { de265_start_worker_threads(context, thread_count(threads)) };
        if !is_ok(started) {
            // SAFETY: `context` is ours to free once.
            unsafe { de265_free_decoder(context) };
            return Err(format!(
                "libde265 did not start its worker threads ({started})"
            ));
        }
        Ok(Self {
            context,
            frames,
            pending_pts: VecDeque::new(),
        })
    }

    /// Whether pictures come out on their own time, not the frame they were sent with: never,
    /// as for the FFmpeg software decoders. (A stream's picture reordering is carried by its
    /// pts, as the FFmpeg HEVC decoder's is.)
    pub(crate) fn asynchronous(&self) -> bool {
        false
    }

    /// Sends one access unit (Annex B, as the FFmpeg HEVC decoder receives it) with `pts`, in
    /// the FFmpeg seam's codes: 0 when libde265 took it, other negatives when refused. An
    /// empty unit takes nothing: pictures still held come out of `receive`'s drain. The
    /// trailing zero padding of the last shard is trimmed, as `access_unit` trims it for
    /// FFmpeg (its Dolby Vision RPU reading aside, libde265 would read the zeros as stuffing
    /// toward a start code that never comes).
    pub(crate) fn send(&mut self, data: &[u8], pts: i64) -> i32 {
        let data = super::decoder_io::access_unit(data);
        if data.is_empty() {
            return 0;
        }
        if self.context.is_null() {
            return -1;
        }
        let Ok(length) = c_int::try_from(data.len()) else {
            return -1;
        };
        // SAFETY: `context` is this decoder's, not freed; `data` outlives the call (libde265
        // copies what it queues).
        let pushed = unsafe {
            de265_push_data(
                self.context,
                data.as_ptr().cast(),
                length,
                pts,
                ptr::null_mut(),
            )
        };
        if !is_ok(pushed) {
            return -1;
        }
        // SAFETY: `context` is this decoder's, not freed.
        unsafe { de265_push_end_of_frame(self.context) };
        self.pending_pts.push_back(pts);
        0
    }

    /// The next picture libde265 has made, copied into a pooled `Frame`: `Received::None` when
    /// none is ready (more input is wanted, or everything queued has come out),
    /// `Received::Error` on a decode failure or a picture shape nothing here can show
    /// (monochrome, 4:2:2, bit depths other than 8 and 10).
    pub(crate) fn receive(&mut self) -> Received {
        if self.context.is_null() {
            return Received::Error;
        }
        loop {
            let mut more = 0;
            // SAFETY: `context` is this decoder's, not freed; `more` is live to write.
            let code = unsafe { de265_decode(self.context, &mut more) };
            // SAFETY: `context` is this decoder's, not freed. The picture (when one is ready)
            // is removed from the output queue by this, and copied out before any other
            // decoder call is made.
            let image = unsafe { de265_get_next_picture(self.context) };
            if !image.is_null() {
                let frame = self.picture_frame(image);
                return frame.map_or(Received::Error, Received::Frame);
            }
            match code {
                // No picture yet and none can be made without more input: the seam's wait.
                DE265_WAITING_FOR_INPUT_DATA => return Received::None,
                _ if !is_ok(code) => return Received::Error,
                _ if more == 0 => return Received::None,
                // Decoding made progress without a picture (a reordered stream's earlier
                // frames may still be held): decode again.
                _ => {}
            }
        }
    }

    /// Marks the end of the input (`de265_flush_data`): every picture still held (a reordered
    /// stream's tail) comes out of `receive`'s drain. The seam's restart path is [`Self::flush`].
    pub(crate) fn finish(&mut self) {
        if !self.context.is_null() {
            // SAFETY: `context` is this decoder's, not freed.
            unsafe { de265_flush_data(self.context) };
        }
    }

    /// Drops everything libde265 still holds (queued input and reference pictures), for a
    /// stream that starts over or a decoder reopened after a failure.
    pub(crate) fn flush(&mut self) {
        if !self.context.is_null() {
            // SAFETY: `context` is this decoder's, not freed.
            unsafe { de265_reset(self.context) };
        }
        self.pending_pts.clear();
    }

    /// `image` as a pooled `Frame`: its planes copied into an `AVFrame` buffer of the matching
    /// pixel format, so `Frame::info` names the `FRAME_YUV420P*`/`FRAME_YUV444P*` kinds the
    /// presenter uploads. `None` for a shape with no such kind. Callers must copy the planes
    /// out before the next decoder call (`de265_get_next_picture` has already released the
    /// picture into libde265's reuse).
    fn picture_frame(&mut self, image: *const c_void) -> Option<Frame> {
        // SAFETY: `image` is the picture just taken from this decoder, live until the next
        // decoder call; every getter here only reads it.
        let (chroma, luma_bits, chroma_bits) = unsafe {
            (
                de265_get_chroma_format(image),
                de265_get_bits_per_pixel(image, 0),
                de265_get_bits_per_pixel(image, 1),
            )
        };
        let format = match (chroma, luma_bits, chroma_bits) {
            (CHROMA_420, 8, 8) => AV_PIX_FMT_YUV420P,
            (CHROMA_420, 10, 10) => AV_PIX_FMT_YUV420P10LE,
            (CHROMA_444, 8, 8) => AV_PIX_FMT_YUV444P,
            (CHROMA_444, 10, 10) => AV_PIX_FMT_YUV444P10LE,
            _ => return None,
        };
        let ten_bit = luma_bits == 10;
        let frame = Frame::pooled(&self.frames)?;
        let raw = frame.raw_ptr()?;
        // SAFETY: `raw` is a live, empty pooled frame; libde265's planes are read only (copied
        // out here, before any further decoder call), and the strides are libde265's byte
        // strides, checked against the row sizes in `copy_plane`.
        unsafe {
            let target = &mut *raw;
            target.width = de265_get_image_width(image, 0);
            target.height = de265_get_image_height(image, 0);
            if target.width <= 0 || target.height <= 0 {
                return None;
            }
            target.format = format;
            if av_frame_get_buffer(raw, 32) < 0 {
                return None;
            }
            for plane in 0..3usize {
                let channel = plane as c_int;
                let cols = de265_get_image_width(image, channel);
                let rows = de265_get_image_height(image, channel);
                if cols <= 0 || rows <= 0 {
                    return None;
                }
                let mut stride = 0;
                let source = de265_get_image_plane(image, channel, &mut stride);
                copy_plane(
                    source,
                    stride,
                    target.data[plane],
                    target.linesize[plane],
                    rows as usize,
                    cols as usize,
                    ten_bit,
                )?;
            }
            let queued = self.pending_pts.pop_front();
            let image_pts = de265_get_image_PTS(image);
            target.pts = if image_pts != i64::MIN {
                image_pts
            } else {
                queued.unwrap_or(0)
            };
            // The SPS colour description, in the AVCOL numbering FFmpeg's HEVC decoder writes
            // (unspecified 2 when the stream carries none, as libde265's SPS defaults do).
            target.color_primaries = de265_get_image_colour_primaries(image) as _;
            target.color_trc = de265_get_image_transfer_characteristics(image) as _;
            target.colorspace = de265_get_image_matrix_coefficients(image) as _;
            // AVCOL_RANGE_LIMITED 1 / FULL 2, from the VUI full-range flag.
            target.color_range = if de265_get_image_full_range_flag(image) != 0 {
                2
            } else {
                1
            };
            // No chroma-location getter in this API: the unspecified 0 `FrameInfo` reads as
            // left-sited chroma, as HEVC's default (chroma_sample_loc_type 0) is.
        }
        Some(frame)
    }
}

impl Drop for SwHevc {
    fn drop(&mut self) {
        if !self.context.is_null() {
            // SAFETY: `context` holds this decoder's libde265 context, freed once here.
            unsafe { de265_free_decoder(self.context) };
            self.context = ptr::null_mut();
        }
    }
}

/// Copies `rows` rows of `cols` samples from a libde265 plane (byte stride `stride`, possibly
/// wider than a row) into an `AVFrame` plane: 8-bit planes are bytes, 10-bit planes 16-bit
/// words holding the sample in the low bits, as the target kinds carry them. `None` when
/// either stride cannot hold a row.
fn copy_plane(
    source: *const u8,
    stride: c_int,
    target: *mut u8,
    target_stride: c_int,
    rows: usize,
    cols: usize,
    ten_bit: bool,
) -> Option<()> {
    let bytes_per_sample = if ten_bit { 2 } else { 1 };
    let row_bytes = cols.checked_mul(bytes_per_sample)?;
    let stride = usize::try_from(stride)
        .ok()
        .filter(|&width| width >= row_bytes)?;
    let target_stride = usize::try_from(target_stride)
        .ok()
        .filter(|&width| width >= row_bytes)?;
    if source.is_null() || target.is_null() {
        return None;
    }
    // SAFETY: The caller checked the source plane holds `rows` rows of `cols` samples at this
    // stride (libde265's layout for the picture's size) and the target is an `AVFrame` plane of
    // at least that row size, so every copy stays inside both planes.
    unsafe {
        for row in 0..rows {
            ptr::copy_nonoverlapping(
                source.add(row * stride),
                target.add(row * target_stride),
                row_bytes,
            );
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::AGAIN;
    use super::*;

    /// The bundled 1080p60 HEVC clip's samples (access units, as a stream's frames).
    fn clip() -> crate::mp4::Clip {
        crate::mp4::read(crate::latency_bench::HEVC_CLIP).expect("the bundled HEVC clip")
    }

    /// Sends one sample and takes the picture it makes ready (a reordered stream may hold
    /// it — or an earlier frame's — for a later sample), as the pipeline's `feed` does:
    /// `AGAIN` reads the ready pictures first, then the frame goes again.
    fn decode_step(decoder: &mut SwHevc, sample: &[u8], pts: i64) -> Option<Frame> {
        let mut status = decoder.send(sample, pts);
        if status == AGAIN {
            while matches!(decoder.receive(), Received::Frame(_)) {}
            status = decoder.send(sample, pts);
        }
        assert_eq!(status, 0, "libde265 refused frame {pts} ({status})");
        let mut picture = None;
        loop {
            match decoder.receive() {
                Received::Frame(frame) => picture = Some(frame),
                Received::None => return picture,
                Received::Error => panic!("libde265 failed frame {pts}"),
            }
        }
    }

    /// Drains every picture still held (the end of the input), as a stream's last frames do.
    fn drain(decoder: &mut SwHevc) -> Vec<Frame> {
        decoder.finish();
        let mut pictures = Vec::new();
        loop {
            match decoder.receive() {
                Received::Frame(frame) => pictures.push(frame),
                Received::None => return pictures,
                Received::Error => panic!("libde265 failed while draining"),
            }
        }
    }

    #[test]
    fn threads_plumbing_is_clamped_to_libde265s_limits() {
        assert_eq!(
            thread_count(3),
            3,
            "the pipeline's software_threads pass through"
        );
        assert_eq!(thread_count(999), 256, "the worker cap");
        assert_eq!(thread_count(1), 1);
        let automatic = thread_count(0);
        assert!(
            (1..=8).contains(&automatic),
            "the automatic count is capped, got {automatic}"
        );
        assert!(
            (1..=8).contains(&thread_count(-2)),
            "a negative count asks automatic too"
        );
    }

    #[test]
    fn decodes_the_bundled_hevc_clip_into_presentable_pictures() {
        let clip = clip();
        assert_eq!(
            (clip.codec, clip.width, clip.height),
            (crate::mp4::Codec::Hevc, 1920, 1080)
        );
        let mut decoder = SwHevc::with_pool(0, Arc::new(FramePool::new())).expect("libde265 opens");
        assert!(!decoder.asynchronous());
        let mut pictures: Vec<Frame> = Vec::new();
        for (index, sample) in clip.samples.iter().enumerate() {
            if let Some(picture) = decode_step(&mut decoder, sample, index as i64) {
                pictures.push(picture);
            }
        }
        pictures.extend(drain(&mut decoder));
        assert_eq!(
            pictures.len(),
            clip.samples.len(),
            "every sample made exactly one picture"
        );
        // Each frame's pts exactly once (reordering carries pictures on their own pts), every
        // picture the clip's size and the 8-bit 4:2:0 kind the presenter uploads.
        let mut seen_pts = vec![false; clip.samples.len()];
        for picture in &pictures {
            let info = picture.info();
            assert_eq!((info.width, info.height), (1920, 1080));
            assert_eq!(info.kind, super::super::FRAME_YUV420P);
            assert_eq!(info.ten_bit, 0);
            let pts = usize::try_from(info.pts).expect("a pts of the clip's own");
            assert!(!seen_pts[pts], "pts {pts} made two pictures");
            seen_pts[pts] = true;
        }
        assert!(
            seen_pts.iter().all(|&seen| seen),
            "no sample's picture is missing"
        );
        // The first picture really decoded (not a black plane): its luma varies and checksums
        // non-zero. It stays held while its planes are read (dropping it would unref the
        // buffers the pool structure recycles).
        let info = pictures[0].info();
        let mut seen = [false; 256];
        let mut checksum: u64 = 0;
        // SAFETY: The picture is held by `pictures`, a live 1920-wide plane of the clip's size.
        unsafe {
            for row in 0..4 {
                let line = info.data[0].add(row * info.linesize[0] as usize);
                for &byte in std::slice::from_raw_parts(line, 256) {
                    seen[byte as usize] = true;
                    checksum = checksum.wrapping_add(u64::from(byte));
                }
            }
        }
        assert!(
            checksum != 0,
            "the first frame's sampled luma checksums non-zero"
        );
        assert!(
            seen.iter().filter(|&&v| v).count() > 1,
            "the first frame's luma is not one flat colour"
        );
    }

    #[test]
    fn decodes_the_10_bit_444_fixture_into_low_bit_samples() {
        let mut decoder = SwHevc::with_pool(0, Arc::new(FramePool::new())).expect("libde265 opens");
        assert_eq!(
            decoder.send(include_bytes!("../../tests/fixtures/hevc-444-10.bin"), 7),
            0
        );
        let mut picture = None;
        for _ in 0..4 {
            match decoder.receive() {
                Received::Frame(frame) => {
                    picture = Some(frame);
                    break;
                }
                Received::None => {}
                Received::Error => panic!("libde265 failed the 10-bit fixture"),
            }
        }
        let picture = picture.expect("the 10-bit fixture's picture");
        let info = picture.info();
        assert_eq!(
            (info.kind, info.ten_bit, info.width, info.height, info.pts),
            (super::super::FRAME_YUV444P10, 1, 256, 256, 7)
        );
        // Every sample is the fixture's 10-bit code, in the low bits of its word, as
        // `FRAME_YUV444P10` carries them (libde265's 16-bit containers hold them so).
        for plane in 0..3 {
            for y in 0..256 {
                // SAFETY: a 256x256 10-bit 4:4:4 picture's planes hold 256 words per row.
                let row = unsafe {
                    std::slice::from_raw_parts(
                        info.data[plane]
                            .add(y * info.linesize[plane] as usize)
                            .cast::<u16>(),
                        256,
                    )
                };
                let expected: Vec<u16> = (0..256)
                    .map(|x| super::super::hevc_444_10_fixture_code(plane, x, y))
                    .collect();
                assert_eq!(row, &expected[..], "10-bit plane {plane} row {y}");
            }
        }
    }

    /// The `gpu_bench` pattern, for the CPU floor: decode the bundled 1080p60 HEVC clip in
    /// passes and report the median frame time (warmup pass excluded, key frames excluded),
    /// which is the 60 fps capability of the software rung. Release build.
    #[test]
    #[ignore = "cpu bench: run in release with --ignored --nocapture"]
    fn bench_sw_hevc_decode_latency() {
        let clip = clip();
        let threads = thread_count(0);
        let mut decoder = SwHevc::with_pool(0, Arc::new(FramePool::new())).expect("libde265 opens");
        let mut times: Vec<u128> = Vec::new();
        let mut pictures = 0;
        for pass in 0..5 {
            // Each pass starts again at the key frame, as a stream's IDR would.
            decoder.flush();
            for (index, sample) in clip.samples.iter().enumerate() {
                let started = Instant::now();
                if decode_step(&mut decoder, sample, index as i64).is_some() {
                    pictures += 1;
                    if pass > 0 && index > 0 {
                        times.push(started.elapsed().as_nanos());
                    }
                }
            }
            pictures += drain(&mut decoder).len();
        }
        assert!(
            pictures >= 5 * clip.samples.len(),
            "every pass decoded the clip ({pictures} pictures)"
        );
        times.sort_unstable();
        let median_ns = times[times.len() / 2];
        let median_ms = median_ns as f64 / 1_000_000.0;
        eprintln!(
            "BENCH bench_sw_hevc_decode_latency codec=hevc api=libde265 threads={} {}x{} median_us={} median_ms={median_ms:.3} fps_equiv={:.1}",
            threads,
            clip.width,
            clip.height,
            median_ns / 1000,
            1000.0 / median_ms,
        );
        assert!(
            median_ns < 16_666_667,
            "libde265 must decode 1080p60 (median {median_ms:.3} ms/frame); run in release"
        );
    }
}
