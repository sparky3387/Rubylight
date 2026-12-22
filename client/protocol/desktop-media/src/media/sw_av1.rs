//! rav1d software AV1 decoding: the last-resort floor when FFmpeg has no AV1 software decoder
//! to open, behind the same `send`/`receive` seam as the FFmpeg `VideoDecoder`.
//!
//! rav1d is a pure-Rust port of dav1d exposing dav1d's C ABI (`dav1d_open`, `dav1d_send_data`,
//! `dav1d_get_picture`, ...), so this wrapper speaks that ABI directly: an access unit (the same
//! temporal-unit bytes the FFmpeg AV1 decoder is fed, `media::VideoDecoder::send_packet` passes
//! AV1 data through untrimmed) goes in with `dav1d_send_data`, and planar pictures come out of
//! `dav1d_get_picture` to be copied into pooled `AVFrame`s (`FRAME_YUV420P`/`FRAME_YUV420P10`,
//! and the 4:4:4 kinds), which the presenter already uploads.
//!
//! Only opened by `VideoDecoder::open_for` for the software rung (`Hardware::None`, AV1) when
//! FFmpeg cannot open its AV1 decoder at all: FFmpeg-first behaviour is unchanged wherever
//! FFmpeg's AV1 decoder opens (libdav1d builds included).

use std::collections::VecDeque;
use std::ffi::c_int;
use std::ptr::{self, NonNull};
use std::sync::Arc;

use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{DAV1D_PIXEL_LAYOUT_I420, DAV1D_PIXEL_LAYOUT_I444};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_flush,
    dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
};

use super::decoder::Received;
use super::ffi::*;
use super::frame::{Frame, FramePool};

/// The rav1d decode thread count for the FFmpeg plumbing's `threads` (pipeline's
/// `software_threads`, capped there at 4): a non-positive count asks for this machine's
/// parallelism, capped so a many-core host does not drown in rav1d workers (its own default
/// is up to 256 task threads).
fn thread_count(threads: c_int) -> c_int {
    if threads > 0 {
        return threads.clamp(1, 256);
    }
    std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as c_int
}

/// A rav1d AV1 decoder with the FFmpeg decoder's seam: [`Self::send`] an access unit with its
/// pts, then [`Self::receive`] pictures until `Received::None`. Synchronous (`max_frame_delay`
/// 1, as the libdav1d FFmpeg wrapper is opened): a sent frame's picture comes out of the
/// `receive` right after it, tiles still parallel across the task threads.
pub(crate) struct SwAv1 {
    /// The rav1d context (`dav1d_open`'s, an opaque reference count rav1d owns); `None` once
    /// closed.
    context: Option<Dav1dContext>,
    /// The empty frame structures pictures are made from, shared with the `VideoDecoder` this
    /// floor stands inside (its own pool for a standalone decoder).
    frames: Arc<FramePool>,
    /// Pts of frames sent whose picture has not come out, in order: a picture's own timestamp
    /// (the `Dav1dDataProps` set at send) is preferred, this is the fallback.
    pending_pts: VecDeque<i64>,
}

// SAFETY: As for `VideoDecoder` (media/decoder.rs): the rav1d context moves between threads
// but is only accessed by its decoder thread; pictures it made are the pool's `AVFrame`s.
unsafe impl Send for SwAv1 {}

impl SwAv1 {
    /// Opens a decoder with `threads` rav1d task threads (0 asks `thread_count`), making
    /// pictures from `frames` (the uniting `VideoDecoder`'s pool, so pictures recycle the
    /// same structures an FFmpeg decoder's do; a standalone decoder passes a pool of its own).
    pub(super) fn with_pool(threads: c_int, frames: Arc<FramePool>) -> Result<Self, String> {
        // SAFETY: `dav1d_default_settings` writes the whole settings struct; it starts zeroed
        // as the C API's uninitialised `Dav1dSettings` a caller declares.
        let mut settings: Dav1dSettings = unsafe { std::mem::zeroed() };
        // SAFETY: `settings` is a live, aligned `Dav1dSettings` to write the defaults into.
        unsafe { dav1d_default_settings(NonNull::new_unchecked(&mut settings)) };
        settings.n_threads = thread_count(threads);
        // One frame in flight, as FFmpeg's libdav1d wrapper (`max_frame_delay` 1 in
        // `VideoDecoder::open_for`): no frame threading, so no added latency.
        settings.max_frame_delay = 1;
        let mut context: Option<Dav1dContext> = None;
        // SAFETY: `context` is a live `Option<Dav1dContext>` to write the opened context (or
        // `None` on failure) to; `settings` is a live `Dav1dSettings` read for this call.
        let result = unsafe { dav1d_open(NonNull::new(&mut context), NonNull::new(&mut settings)) };
        match (result.0, context) {
            (0, Some(context)) => Ok(Self {
                context: Some(context),
                frames,
                pending_pts: VecDeque::new(),
            }),
            (code, _) => Err(format!("rav1d did not open ({code})")),
        }
    }

    /// Whether pictures come out on their own time, not the frame they were sent with: never,
    /// as for the FFmpeg software decoders.
    pub(crate) fn asynchronous(&self) -> bool {
        false
    }

    /// Sends one access unit (a temporal unit, as the FFmpeg AV1 decoder receives it) with
    /// `pts`, in the FFmpeg seam's codes: 0 when rav1d took it, `AGAIN` when a picture still
    /// waits inside (read pictures, then send again), other negatives when refused. An empty
    /// unit takes nothing: pictures still held come out of `receive`'s drain.
    pub(crate) fn send(&mut self, data: &[u8], pts: i64) -> i32 {
        if data.is_empty() {
            return 0;
        }
        let Some(context) = self.context else {
            return -1;
        };
        // SAFETY: `dav1d_data_create` writes a fresh `Dav1dData` owning `data.len()` bytes;
        // writing zeroed first is the C API's uninitialised declaration.
        let mut input: Dav1dData = unsafe { std::mem::zeroed() };
        // SAFETY: `input` is a live `Dav1dData` to write the created buffer into.
        let buffer = unsafe { dav1d_data_create(NonNull::new(&mut input), data.len()) };
        if buffer.is_null() {
            return -12; // AVERROR(ENOMEM)
        }
        // SAFETY: `buffer` is `data.len()` valid bytes rav1d allocated for this `Dav1dData`.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), buffer, data.len()) };
        input.m.timestamp = pts;
        // SAFETY: `context` is this decoder's, not closed; `input` is a live `Dav1dData` whose
        // buffer outlives the call. On success rav1d takes the data (the copy it keeps holds
        // its own reference) and zeroes `input`; on failure it is written back unchanged.
        let result = unsafe { dav1d_send_data(Some(context), NonNull::new(&mut input)) };
        match result.0 {
            0 => {
                self.pending_pts.push_back(pts);
                0
            }
            code => {
                // SAFETY: rav1d refused the data, so `input` is ours again: unref releases it.
                unsafe { dav1d_data_unref(NonNull::new(&mut input)) };
                code
            }
        }
    }

    /// The next picture rav1d has made, copied into a pooled `Frame`: `Received::None` when
    /// none is ready (`AGAIN`), `Received::Error` on a decode failure or a picture shape
    /// nothing here can show (monochrome, 4:2:2, 12-bit).
    pub(crate) fn receive(&mut self) -> Received {
        let Some(context) = self.context else {
            return Received::Error;
        };
        // SAFETY: `dav1d_get_picture` writes the whole picture struct; zeroed is the C API's
        // uninitialised declaration, and every field it sets is then ours to unref.
        let mut picture: Dav1dPicture = unsafe { std::mem::zeroed() };
        // SAFETY: `context` is this decoder's, not closed; `picture` is live to write to.
        let result = unsafe { dav1d_get_picture(Some(context), NonNull::new(&mut picture)) };
        let frame = (result.0 == 0)
            .then(|| self.picture_frame(&picture))
            .flatten();
        // SAFETY: `picture` holds what `dav1d_get_picture` wrote (an empty picture on failure,
        // which unrefs to nothing): released once the planes are copied out, on every path.
        unsafe { dav1d_picture_unref(NonNull::new(&mut picture)) };
        match (result.0, frame) {
            (0, Some(frame)) => Received::Frame(frame),
            // AGAIN (dav1d's -EAGAIN, the seam's `AGAIN`): no picture yet.
            (code, _) if code == super::AGAIN => Received::None,
            _ => Received::Error,
        }
    }

    /// Drops everything rav1d still holds (queued input and reference pictures), for a stream
    /// that starts over or a decoder reopened after a failure.
    pub(crate) fn flush(&mut self) {
        if let Some(context) = self.context {
            // SAFETY: `context` is this decoder's, not closed.
            unsafe { dav1d_flush(context) };
        }
        self.pending_pts.clear();
    }

    /// `picture` as a pooled `Frame`: its planes copied into an `AVFrame` buffer of the
    /// matching pixel format, so `Frame::info` names the `FRAME_YUV420P*`/`FRAME_YUV444P*`
    /// kinds the presenter uploads. `None` for a shape with no such kind.
    fn picture_frame(&mut self, picture: &Dav1dPicture) -> Option<Frame> {
        let (width, height) = (picture.p.w, picture.p.h);
        if width <= 0 || height <= 0 {
            return None;
        }
        let format = match (picture.p.layout, picture.p.bpc) {
            (layout, 8) if layout == DAV1D_PIXEL_LAYOUT_I420 => AV_PIX_FMT_YUV420P,
            (layout, 10) if layout == DAV1D_PIXEL_LAYOUT_I420 => AV_PIX_FMT_YUV420P10LE,
            (layout, 8) if layout == DAV1D_PIXEL_LAYOUT_I444 => AV_PIX_FMT_YUV444P,
            (layout, 10) if layout == DAV1D_PIXEL_LAYOUT_I444 => AV_PIX_FMT_YUV444P10LE,
            _ => return None,
        };
        // Width/height in samples of one plane; chroma is half-size (rounded up) unless 4:4:4.
        let chroma444 = picture.p.layout == DAV1D_PIXEL_LAYOUT_I444;
        let plane_size = |plane: usize| -> (usize, usize) {
            if plane == 0 || chroma444 {
                (width as usize, height as usize)
            } else {
                ((width as usize).div_ceil(2), (height as usize).div_ceil(2))
            }
        };
        let frame = Frame::pooled(&self.frames)?;
        let raw = frame.raw_ptr()?;
        // SAFETY: `raw` is a live, empty pooled frame; rav1d's planes are read only (copied
        // out before the picture is unreffed), and the strides are dav1d's byte strides,
        // checked against the row sizes in `copy_plane`.
        unsafe {
            let target = &mut *raw;
            target.width = width;
            target.height = height;
            target.format = format;
            if av_frame_get_buffer(raw, 32) < 0 {
                return None;
            }
            for plane in 0..3 {
                let source = picture.data[plane]?.as_ptr().cast::<u8>();
                let (cols, rows) = plane_size(plane);
                // 8-bit planes are bytes; rav1d's 16-bit-detabbed output (10-bit here) is
                // u16 samples in the low bits, as `AV_PIX_FMT_YUV420P10LE` planes are.
                let row_bytes = cols * if picture.p.bpc == 8 { 1 } else { 2 };
                let stride = if plane == 0 {
                    picture.stride[0]
                } else {
                    picture.stride[1]
                };
                copy_plane(
                    source,
                    stride,
                    target.data[plane],
                    target.linesize[plane],
                    rows,
                    row_bytes,
                )?;
            }
            let queued = self.pending_pts.pop_front();
            target.pts = if picture.m.timestamp != i64::MIN {
                picture.m.timestamp
            } else {
                queued.unwrap_or(0)
            };
            if let Some(seq) = picture.seq_hdr {
                let seq = seq.as_ref();
                if seq.color_description_present != 0 {
                    target.color_primaries = seq.pri as _;
                    target.color_trc = seq.trc as _;
                    target.colorspace = seq.mtrx as _;
                }
                // dav1d's 0/1 limited/full flag, as FFmpeg's colour ranges.
                target.color_range = if seq.color_range != 0 { 2 } else { 1 };
                // AV1's chroma position (CSP_VERTICAL 1, CSP_COLOCATED 2) as FFmpeg's
                // locations (TOP 2 counts centred, LEFT 1 does not; `centred_chroma`).
                target.chroma_location = match seq.chr {
                    1 => 2,
                    2 => 1,
                    _ => 0,
                };
            }
        }
        Some(frame)
    }
}

impl Drop for SwAv1 {
    fn drop(&mut self) {
        if self.context.is_some() {
            // SAFETY: `context` holds this decoder's rav1d context, to be taken back and
            // closed once; rav1d writes `None` back into it.
            unsafe { dav1d_close(NonNull::new(&mut self.context)) };
        }
    }
}

/// Copies `rows` rows of `row_bytes` from a dav1d plane (byte stride `stride`, possibly
/// negative, its data pointer then at the last row dav1d points from) into an `AVFrame`
/// plane. `None` when either stride cannot hold a row.
fn copy_plane(
    source: *const u8,
    stride: isize,
    target: *mut u8,
    target_stride: c_int,
    rows: usize,
    row_bytes: usize,
) -> Option<()> {
    if stride.unsigned_abs() < row_bytes {
        return None;
    }
    let target_stride = usize::try_from(target_stride)
        .ok()
        .filter(|&width| width >= row_bytes)?;
    if source.is_null() || target.is_null() {
        return None;
    }
    if let Some(last_row) = rows.checked_sub(1) {
        isize::try_from(last_row).ok()?.checked_mul(stride)?;
        let last_target_end = last_row
            .checked_mul(target_stride)?
            .checked_add(row_bytes)?;
        isize::try_from(last_target_end).ok()?;
    }
    // SAFETY: The caller checked the source plane holds `rows` rows of `row_bytes` at this
    // stride (dav1d's layout for the picture's size: `source` is row 0 even when `stride`
    // is negative, stepping by `row * stride` bytes per row) and the target is an `AVFrame`
    // plane of at least that row size, and all byte offsets fit in `isize`, so every copy
    // stays inside both planes.
    unsafe {
        for row in 0..rows {
            ptr::copy_nonoverlapping(
                source.offset(row as isize * stride),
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

    /// The bundled 1080p60 AV1 clip's samples (temporal units, as a stream's frames).
    fn clip() -> crate::mp4::Clip {
        crate::mp4::read(crate::latency_bench::AV1_CLIP).expect("the bundled AV1 clip")
    }

    /// Sends one sample and takes its picture, as the pipeline's `feed` does: `AGAIN` reads
    /// the ready pictures first, then the frame goes again.
    fn decode_one(decoder: &mut SwAv1, sample: &[u8], pts: i64) -> Option<Frame> {
        let mut status = decoder.send(sample, pts);
        if status == AGAIN {
            while matches!(decoder.receive(), Received::Frame(_)) {}
            status = decoder.send(sample, pts);
        }
        assert_eq!(status, 0, "rav1d refused frame {pts} ({status})");
        let mut picture = None;
        loop {
            match decoder.receive() {
                Received::Frame(frame) => picture = Some(frame),
                Received::None => return picture,
                Received::Error => panic!("rav1d failed frame {pts}"),
            }
        }
    }

    #[test]
    fn threads_plumbing_is_clamped_to_rav1ds_limits() {
        assert_eq!(
            thread_count(3),
            3,
            "the pipeline's software_threads pass through"
        );
        assert_eq!(thread_count(999), 256, "rav1d's own maximum");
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
    fn decodes_the_bundled_av1_clip_into_presentable_pictures() {
        let clip = clip();
        assert_eq!(
            (clip.codec, clip.width, clip.height),
            (crate::mp4::Codec::Av1, 1920, 1080)
        );
        let mut decoder = SwAv1::with_pool(0, Arc::new(FramePool::new())).expect("rav1d opens");
        assert!(!decoder.asynchronous());
        let mut first = None;
        for (index, sample) in clip.samples.iter().enumerate() {
            let picture = decode_one(&mut decoder, sample, index as i64)
                .unwrap_or_else(|| panic!("frame {index} made no picture"));
            let info = picture.info();
            assert_eq!((info.width, info.height), (1920, 1080), "frame {index}");
            assert_eq!(info.pts, index as i64, "frame {index} keeps its pts");
            assert!(
                info.kind == super::super::FRAME_YUV420P
                    || info.kind == super::super::FRAME_YUV420P10,
                "frame {index} is a presenter planar kind, got {} ten_bit {}",
                info.kind,
                info.ten_bit
            );
            if first.is_none() {
                first = Some(picture);
            } else {
                // Later pictures recycle the pool; this one only needs to exist.
                assert!(!picture.info().data[0].is_null());
            }
        }
        // The first picture really decoded (not a black plane): its luma varies. It stays
        // held while its planes are read (dropping it would unref the buffers).
        let first = first.expect("the key frame's picture");
        let info = first.info();
        let mut seen = [false; 256];
        // SAFETY: The picture is held by `first`, a live 1920-wide plane of the clip's size.
        unsafe {
            for row in 0..4 {
                let line = info.data[0].add(row * info.linesize[0] as usize);
                for &byte in std::slice::from_raw_parts(line, 256) {
                    seen[byte as usize] = true;
                }
            }
        }
        assert!(
            seen.iter().filter(|&&v| v).count() > 1,
            "the key frame's luma is not one flat colour"
        );
    }

    /// The `gpu_bench` pattern, for the CPU floor: decode the bundled 1080p60 AV1 clip in
    /// passes and report the median frame time (warmup pass excluded, key frames excluded),
    /// which is the 60 fps capability of the software rung. Release build.
    #[test]
    #[ignore = "cpu bench: run in release with --ignored --nocapture"]
    fn bench_sw_av1_decode_latency() {
        let clip = clip();
        let threads = thread_count(0);
        let mut decoder = SwAv1::with_pool(0, Arc::new(FramePool::new())).expect("rav1d opens");
        let mut times: Vec<u128> = Vec::new();
        let mut pictures = 0;
        for pass in 0..5 {
            // Each pass starts again at the key frame, as a stream's IDR would.
            decoder.flush();
            for (index, sample) in clip.samples.iter().enumerate() {
                let started = Instant::now();
                if decode_one(&mut decoder, sample, index as i64).is_some() {
                    pictures += 1;
                    if pass > 0 && index > 0 {
                        times.push(started.elapsed().as_nanos());
                    }
                }
            }
        }
        assert!(
            pictures >= clip.samples.len(),
            "every pass decoded the clip ({pictures} pictures)"
        );
        times.sort_unstable();
        let median_ns = times[times.len() / 2];
        let median_ms = median_ns as f64 / 1_000_000.0;
        eprintln!(
            "BENCH bench_sw_av1_decode_latency codec=av1 api=rav1d threads={} {}x{} median_us={} median_ms={median_ms:.3} fps_equiv={:.1}",
            threads,
            clip.width,
            clip.height,
            median_ns / 1000,
            1000.0 / median_ms,
        );
        assert!(
            median_ns < 16_666_667,
            "rav1d must decode 1080p60 (median {median_ms:.3} ms/frame); run in release"
        );
    }

    #[test]
    fn copy_plane_handles_negative_stride_and_isize_min_safely() {
        let mut src = vec![0xAAu8; 4];
        let mut dst = vec![0u8; 4];
        // Regression: `isize::MIN.abs()` panicked instead of succeeding cleanly for 1 row
        // and rejecting multi-row stride overflow cleanly.
        assert!(copy_plane(src.as_ptr(), isize::MIN, dst.as_mut_ptr(), 4, 1, 4).is_some());
        assert_eq!(dst, vec![0xAA; 4]);
        assert!(copy_plane(src.as_ptr(), isize::MIN, dst.as_mut_ptr(), 4, 3, 4).is_none());
        // Regression: `rows * stride` overflow and sub-row negative stride must return `None`.
        assert!(copy_plane(src.as_ptr(), isize::MAX, dst.as_mut_ptr(), 4, 3, 4).is_none());
        assert!(copy_plane(src.as_ptr(), -2, dst.as_mut_ptr(), 4, 2, 4).is_none());

        // Bottom-up dav1d plane: `source` points to row 0 at the highest row offset,
        // and each subsequent row steps backward by `stride = -6`.
        src = vec![
            30, 31, 32, 33, 0xff, 0xff, // row 2 (lowest address)
            20, 21, 22, 23, 0xff, 0xff, // row 1
            10, 11, 12, 13, 0xff, 0xff, // row 0 (highest address, `source`)
        ];
        dst = vec![0u8; 15];
        let row0_ptr = unsafe { src.as_ptr().add(12) };
        assert!(copy_plane(row0_ptr, -6, dst.as_mut_ptr(), 5, 3, 4).is_some());
        assert_eq!(
            dst,
            vec![
                10, 11, 12, 13, 0, // row 0
                20, 21, 22, 23, 0, // row 1
                30, 31, 32, 33, 0, // row 2
            ]
        );
    }
}
