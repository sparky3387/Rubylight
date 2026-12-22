//! Capture from Rubylight's own virtual display driver (rust/drivers/rubylight-vdisplay).
//!
//! The driver copies every frame Windows composes for its monitor into textures this session
//! creates and shares with it, stamps the frame's present QPC beside it and sets an event
//! (`rubylight_vdisplay_proto::ring`). No WGC and no Desktop Duplication run: a frame is one
//! GPU copy in the driver.
//!
//! Direct driver push uses the GPU fence ring (`CAP_FENCE_RING`): its textures and fences
//! are created on the capture GPU's D3D12 compute device. The compute conversion reads
//! the ring texture in place, waiting on the GPU for the driver's written fence, and the
//! compute queue signals the released fence once the conversion is done; no D3D11 work runs
//! for it. If the installed driver lacks `CAP_FENCE_RING` or fence setup fails, capture
//! falls back to WGC.
//!
//! It runs for every automatic capture of a display this host created, and for
//! `capture = idd-push`; physical displays, and `capture = wgc` or `ddx`, keep WGC or Desktop
//! Duplication.

use super::*;
use butterpollo_media_policy::WarningSink;
use butterpollo_media_policy::virtual_output::{PushedFrame, PushedFrames};
#[cfg(test)]
use rubylight_vdisplay_proto::control::MonitorStatus;
use rubylight_vdisplay_proto::control::{
    CAP_FENCE_RING, CAP_SCOPED_CLEAR, SetFenceRingRequest, SetFrameRingRequest,
};
#[cfg(test)]
use rubylight_vdisplay_proto::ring::Header;
use rubylight_vdisplay_proto::ring::{self, Consumer, Counters, Kind, Layout, SlotMeta};
use std::os::windows::io::AsRawHandle;
#[cfg(test)]
use std::os::windows::io::OwnedHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HANDLE;

mod vdd;
pub(crate) use vdd::Remote;
pub(super) use vdd::wanted_for;
pub use vdd::{VddBridge, VddControl, VddOwned};

pub(crate) mod cursor;
mod fences;
mod frame_ring;
mod transport;
use cursor::CursorChannel;
use fences::Fences;
pub(crate) use fences::Lent;
pub(super) use frame_ring::wanted;
use frame_ring::*;

pub struct Session {
    pub(super) gpu: Device,
    control: Box<dyn VddControl>,
    monitor: VddOwned,
    remote: Arc<Remote>,
    adapter: (u32, i32),
    ring: Ring,
    /// Where the fence ring's textures and fences live: the capture GPU's compute device.
    compute: Arc<crate::compute::Compute>,
    consumer: Consumer,
    pool: GpuPool,
    /// Whether `pool.compute` (`Handoff`) should be lazily created if copying is needed.
    wants_handoff: bool,
    /// The compute conversion reads ring textures in place (`idd_push_zero_copy`).
    zero_copy: bool,
    frame: Arc<crate::timing::Signal>,
    /// Always-on hardware cursor channel (`CAP_HARDWARE_CURSOR`), attached in `Session::new`
    /// whenever the driver advertises support (matching Desktop Duplication `ddx`); `None`
    /// only when the driver lacks the capability or attachment failed (in which case DWM keeps
    /// compositing the OS cursor into the swap chain).
    cursor: Option<CursorChannel>,
    /// Last published desktop frame, kept only while `cursor` is attached so cursor-only
    /// updates on a static desktop re-publish with the new pointer state.
    last_desktop: Option<Arc<GpuImage>>,
    staging: Option<ID3D11Texture2D>,
    started: bool,
    reshapes: u32,
    opened: Instant,
    next_check: Instant,
    counted: (Instant, Counters),
    claim_grid: Option<Arc<Mutex<ClaimGrid>>>,
    last_stream_rate_mhz: u32,
    /// Released after `Drop` cleared the ring.
    _exclusive: Exclusive,
}

impl Session {
    pub(super) fn new(
        name: &str,
        hdr: bool,
        config: &butterpollo_config::config::Config,
        warnings: Arc<dyn WarningSink>,
        vdd: Option<&dyn VddBridge>,
    ) -> Result<Self> {
        let vdd = vdd.context("Rubylight virtual display driver bridge is not configured")?;
        let monitor = vdd.owned_display(name)?.with_context(|| {
            format!("{name} is not a display this host created with the Rubylight display driver")
        })?;
        let exclusive = Exclusive::claim(monitor.session_id).with_context(|| {
            format!("another stream with different capture settings already captures {name} from the Rubylight display driver")
        })?;
        let control = vdd.open_control()?;
        let status = control.query(monitor.session_id)?;
        let render = (status.render_luid_low, status.render_luid_high);
        // Open on the GPU the display renders on, resolved as its render
        // adapter was, not on whichever adapter Windows lists it under.
        let luid = super::luid_resolve::capture_luid(
            render,
            config.get("adapter_name", ""),
            config.get("adapter_pnp_id", ""),
            super::gpus,
        )
        .inspect_err(|error| warnings.set(super::luid_resolve::WARNING, &format!("{error:#}")))?;
        warnings.clear(super::luid_resolve::WARNING);
        let gpu = match luid {
            Some(luid) => Device::for_display_on(name, luid)?,
            None => Device::for_display(name, "", "")?,
        };
        // SAFETY: the device is live; GetAdapter and GetDesc return owned values.
        let adapter = unsafe {
            let desc = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?;
            (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart)
        };
        if render != (0, 0) && render != adapter {
            bail!(
                "the Rubylight display renders on GPU {:08x}:{:08x}, but capture opened on {:08x}:{:08x}",
                render.1,
                render.0,
                adapter.1,
                adapter.0
            );
        }
        if let Some(failures) = FAILURES
            .lock()
            .unwrap()
            .excluded(FenceScope::new(&monitor, adapter))
        {
            bail!(
                "its frame ring failed {failures} times before delivering a frame; capturing with WGC until the display is recreated, the driver restarts or it renders on another GPU"
            );
        }
        if let Err(error) = crate::gpu_priority::configure(&gpu, config) {
            tracing::debug!(%error, "GPU priority remains at the process default");
        }
        let remote = Arc::new(Remote::open(monitor.wudf_pid)?);
        let pool = GpuPool::with_warnings(warnings.clone());
        // Defer `Handoff` (its command queue and shared fences) until a copy path
        // actually runs: default zero-copy rings never copy through `pool`.
        if control.caps() & CAP_FENCE_RING == 0 {
            let warning = "The installed Rubylight display driver does not support the GPU fence transport. Update the display driver; capturing with WGC for now.";
            tracing::warn!(output = %name, "{warning}");
            warnings.set("capture_fence_ring", warning);
            bail!("{warning}");
        }
        let compute = match crate::compute::Compute::for_device_for_config(&gpu.device, config) {
            Ok(compute) => compute,
            Err(error) => {
                let warning = format!(
                    "Direct driver push requires D3D12 compute ({error:#}); capturing with WGC."
                );
                tracing::warn!(output = %name, "{warning}");
                warnings.set("capture_fence_ring", &warning);
                bail!("{warning}");
            }
        };
        let wants_handoff = true;
        let zero_copy = config.boolean("idd_push_zero_copy", true);
        warnings.clear("capture_fence_ring");
        // Before the first frame the driver may not know the surface yet: guess from the
        // display's colour state, and rebuild once it reports the real one.
        let native_hdr = hdr
            || gpu
                .color_description()?
                .is_some_and(|d| d.color_space == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
        let (width, height, format) = ring_shape(&status, native_hdr);
        let layout = Layout {
            kind: Kind::Fence,
            slot_count: ring::DEFAULT_SLOTS as u32,
            width,
            height,
            format,
            generation: next_generation(status.ring_generation),
        };
        let frame = Arc::new(crate::timing::Signal::new()?);
        let ring = Self::make_ring(
            &gpu,
            compute.clone(),
            layout,
            zero_copy,
            Some(remote.clone()),
        )?;
        let now = Instant::now();
        let mut session = Self {
            gpu,
            control,
            monitor,
            remote,
            adapter,
            consumer: Consumer::new(layout.generation, layout.slot_count),
            ring,
            compute,
            pool,
            wants_handoff,
            zero_copy,
            frame,
            cursor: None,
            last_desktop: None,
            staging: None,
            started: false,
            reshapes: 0,
            opened: now,
            next_check: now,
            counted: (now, Counters::default()),
            claim_grid: None,
            last_stream_rate_mhz: 0,
            _exclusive: exclusive,
        };
        // Always arm hardware cursor separation before `session.deliver()` whenever the driver
        // advertises `CAP_HARDWARE_CURSOR` (matching Desktop Duplication `ddx`). Waiting
        // briefly for `rlvd-cursor`'s initial `sync_arm` ensures Frame 1 seeded by `deliver()`
        // already sees `State::Active` and caches `last_desktop` on a static desktop. Streams
        // that keep the cursor in video (`leave_pointer_out == false`) composite `image.cursor`
        // directly in the GPU/CPU encoder with HDR white-level scaling instead of dynamically
        // disarming the driver mid-stream (`#222`, `nightjar#262`, `nightjar#278`, `#216`).
        if cursor::driver_supports_hardware_cursor(session.control.caps()) {
            match CursorChannel::attach(
                &*session.control,
                &session.remote,
                session.monitor.session_id,
                session.frame.raw(),
            ) {
                Ok(channel) => {
                    channel.wait_initial_arm(&session.frame, Duration::from_millis(50));
                    let _ = session.frame.reset();
                    session.cursor = Some(channel);
                }
                Err(error) => {
                    tracing::warn!(
                        session = session.monitor.session_id,
                        error = %format!("{error:#}"),
                        "Rubylight virtual display hardware cursor unavailable; keeping the OS cursor in video"
                    );
                }
            }
        }
        session.deliver()?;
        tracing::info!(
            output = %name,
            width,
            height,
            format,
            ring = ?session.ring.layout.kind,
            target = session.monitor.target,
            compute = true,
            in_place = session.zero_copy,
            hardware_cursor = session.cursor.is_some(),
            gpu = %session.gpu.display.adapter,
            capture_luid = ?session.adapter,
            render_luid = ?render,
            "capturing from the Rubylight display driver's frame push"
        );
        Ok(session)
    }

    pub(super) fn frame_signal(&self) -> &crate::timing::Signal {
        &self.frame
    }
    pub(super) fn pending_frame(&self) -> bool {
        self.consumer
            .wanted(self.ring.section.header().latest())
            .is_some()
            || self.cursor.as_ref().is_some_and(CursorChannel::pending)
    }

    pub(super) fn carry_pointer(&self) -> Option<crate::cursor::Carried> {
        self.cursor.as_ref().map(CursorChannel::carry)
    }

    pub(super) fn resume_pointer(&mut self, carried: crate::cursor::Carried) -> Result<()> {
        if let Some(channel) = &mut self.cursor {
            channel.resume(&self.gpu, carried)?;
        }
        Ok(())
    }

    pub(super) fn next_frame(&mut self) -> Result<Option<Image>> {
        self.next_gpu(0)?
            .map(|image| image.readback(&mut self.staging))
            .transpose()
    }

    pub(super) fn next_gpu(&mut self, origin: u64) -> Result<Option<std::sync::Arc<GpuImage>>> {
        let now = Instant::now();
        if now >= self.next_check {
            self.next_check = now + Duration::from_millis(100);
            if let Err(error) = self.check() {
                if !self.started && crate::device_loss::DeviceLost::from_error(&error).is_none() {
                    let failures = FAILURES
                        .lock()
                        .unwrap()
                        .failed(FenceScope::new(&self.monitor, self.adapter));
                    tracing::warn!(error = %format!("{error:#}"), failures, "the Rubylight frame ring failed before its first frame");
                }
                return Err(error);
            }
        }
        // Release a uniquely held copy-pool cache slot before acquiring a new desktop frame so
        // copy-mode rings never backpressure on their own `last_desktop` cache.
        if !self.zero_copy
            && !self.pool.has_capacity()
            && self.last_desktop.as_ref().is_some_and(|image| {
                Arc::strong_count(image) == 1 && Arc::strong_count(&image.texture) == 2
            })
        {
            self.last_desktop = None;
        }
        let next = self.take_newest()?;
        if let Some((frame, mut image)) = next {
            if let Some(channel) = &mut self.cursor {
                match channel.sync(&self.gpu, Some(image.pixel)) {
                    Ok(sync) => {
                        image.cursor =
                            cursor::sanitize_cursor_for_surface(sync.cursor, image.pixel);
                        image.separated_cursor = sync.active;
                    }
                    Err(error) => {
                        tracing::warn!(
                            error = %format!("{error:#}"),
                            "hardware cursor sync failed; keeping pointer unseparated"
                        );
                        image.cursor = None;
                        image.separated_cursor = false;
                    }
                }
            }
            (image.captured, image.wgc_stamp) =
                qpc_timestamps(frame.presented().min(i64::MAX as u64) as i64);
            image.published = Instant::now();
            image.origin = origin;
            // This exact, immutable host timestamp also appears in the stream's claim
            // trace, joining driver identity to the selected image without changing
            // frame ownership or carrying diagnostic metadata through every backend.
            tracing::trace!(
                target: "idd_push",
                seq = frame.seq,
                frame = frame.frame_number,
                acquired_qpc = frame.acquired,
                scanout_qpc = frame.scanout,
                host_acquired = ?image.acquired,
                "image"
            );
            let image = std::sync::Arc::new(image);
            // Only cache frames whose texture has no baked-in DWM software cursor; clear any
            // previous cache when a non-separated frame arrives so an Inactive -> Active flip
            // never re-publishes a frame with a frozen software cursor underneath.
            if cursor::should_cache_last_desktop(self.cursor.is_some(), image.separated_cursor) {
                self.last_desktop = Some(image.clone());
            } else {
                self.last_desktop = None;
            }
            return Ok(Some(image));
        }

        // Static desktop: re-publish the cached desktop when hardware cursor visibility,
        // position, shape, or active state changes (skipping hidden-to-hidden mouse-look).
        if let Some(channel) = &mut self.cursor {
            let was_shown = channel.shown();
            let pixel = self.last_desktop.as_ref().map(|image| image.pixel);
            let sync = match channel.sync(&self.gpu, pixel) {
                Ok(sync) => sync,
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "hardware cursor sync failed on static desktop"
                    );
                    return Ok(None);
                }
            };
            if sync.changed
                && let Some(cached) = &self.last_desktop
            {
                if sync.active && !was_shown && !channel.shown() {
                    return Ok(None);
                }
                let mut image = (**cached).clone();
                let stamp = Instant::now();
                image.cursor = cursor::sanitize_cursor_for_surface(sync.cursor, image.pixel);
                image.separated_cursor = sync.active;
                image.captured = stamp;
                image.wgc_stamp = None;
                image.acquired = stamp;
                image.published = stamp;
                // Keep the cached desktop frame's non-zero origin so repeat caches (AMF and
                // PyroWave) recognize that the desktop pixels did not change when client_cursor
                // leaves the pointer out of the video.
                if image.origin == 0 {
                    image.origin = origin;
                }
                image.desktop_updated = false;
                return Ok(Some(std::sync::Arc::new(image)));
            }
        }
        Ok(None)
    }

    /// Record `meta`'s frame as consumed (taken from the ring at QPC `taken`).
    fn finish(&mut self, meta: &SlotMeta, taken: u64) -> PushedFrame {
        self.consumer.consumed(meta.seq);
        self.ring
            .section
            .header()
            .set_consumed(self.consumer.last());
        if !self.started {
            FAILURES.lock().unwrap().delivered(self.monitor.session_id);
        }
        self.started = true;
        let frequency = qpc_frequency();
        tracing::trace!(
            target: "idd_push",
            seq = meta.seq,
            frame = meta.frame_number,
            scanout_ahead_us = qpc_micros(meta.acquire_qpc, meta.present_qpc, frequency),
            driver_us = qpc_micros(meta.acquire_qpc, meta.publish_qpc, frequency),
            handoff_us = qpc_micros(meta.publish_qpc, taken, frequency),
            "frame"
        );
        PushedFrame {
            seq: meta.seq,
            frame_number: meta.frame_number,
            acquired: meta.acquire_qpc,
            scanout: meta.present_qpc,
        }
    }

    /// The newest frame of a fence ring. Read in place, the slot is the image's until its
    /// last clone drops, and the compute conversion waits for the driver's copy on the GPU;
    /// copied, the capture's D3D11 device waits for that copy, copies and frees the slot
    /// behind its copy at once.
    fn take_fenced(&mut self, fences: &Arc<Fences>) -> Result<Option<(PushedFrame, GpuImage)>> {
        if !self.zero_copy && !self.pool.has_capacity() {
            return Ok(None);
        }
        let header = self.ring.section.header();
        let Some((index, seq)) = self.consumer.claim(&header) else {
            // Nothing new, or the driver is refilling that slot with a newer frame; its
            // publish wakes the next poll.
            return Ok(None);
        };
        let detected = Instant::now();
        let taken = qpc_now().max(0) as u64;
        let meta = header.slot(index);
        let slot = &self.ring.slots[index];
        if self.zero_copy {
            let compute_read = Arc::new(AtomicBool::new(false));
            let lent = Lent {
                fences: fences.clone(),
                slot: index,
                seq,
                d3d11: Mutex::new(false),
                compute_read: compute_read.clone(),
            };
            let ready =
                crate::compute::Ready::on(&fences.compute, fences.written.clone(), u64::from(seq))
                    .with_compute_read(compute_read);
            let mut image = lend_fenced_slot(&self.gpu, slot, index, lent, ready);
            image.detected = detected;
            return Ok(Some((self.finish(&meta, taken), image)));
        }
        let copied = fences
            .order_d3d11(seq)
            .and_then(|()| self.pool.copy(&self.gpu, &slot.texture, None));
        let image = match copied {
            Ok(image) => image,
            Err(error) => {
                // Never signal `released11` after a failed order/copy: a post-submit
                // compute handoff failure may still be reading `slot.texture`.
                fences.mark_ordering_failed();
                return Err(error);
            }
        };
        // The copy is queued on this device (or ordered before it by the compute handoff),
        // so freeing now cannot let the driver overwrite pixels still being read.
        fences.free(index, seq, false, false)?;
        let Some(mut image) = image else {
            return Ok(None);
        };
        image.detected = detected;
        Ok(Some((self.finish(&meta, taken), image)))
    }
}

impl PushedFrames for Session {
    type Image = GpuImage;

    fn take_newest(&mut self) -> Result<Option<(PushedFrame, GpuImage)>> {
        let fences = self.ring.fences.clone();
        self.take_fenced(&fences)
    }
}

#[cfg(test)]
fn pixel_of(texture: &ID3D11Texture2D) -> Result<(u32, u32, Pixel)> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `texture` is a live texture and `desc` a live local.
    unsafe { texture.GetDesc(&mut desc) };
    Ok((desc.Width, desc.Height, ring_pixel(desc.Format)?))
}

fn in_place_cached(
    gpu: &Device,
    texture: Arc<ID3D11Texture2D>,
    (width, height, pixel): (u32, u32, Pixel),
    ready: crate::compute::Ready,
    lease: bridge::Lease,
) -> GpuImage {
    let now = Instant::now();
    GpuImage {
        cursor: None,
        separated_cursor: false,
        width,
        height,
        pixel,
        captured: now,
        detected: now,
        wgc_stamp: None,
        acquired: now,
        published: now,
        gpu: gpu.clone(),
        texture,
        ready: Some(ready),
        lease: Some(Arc::new(lease)),
        focus: None,
        origin: 0,
        desktop_updated: true,
    }
}

/// An image of fence-ring `slot`, read in place using its cached immutable shape.
fn lend_fenced_slot(
    gpu: &Device,
    slot: &Slot,
    index: usize,
    lent: Lent,
    ready: crate::compute::Ready,
) -> GpuImage {
    in_place_cached(
        gpu,
        slot.texture.clone(),
        slot.shape,
        ready,
        bridge::Lease::fenced(index, lent),
    )
}

/// An image of fence-ring texture `index`, read in place (for tests that pass a raw texture).
#[cfg(test)]
fn lend_fenced(
    gpu: &Device,
    texture: &ID3D11Texture2D,
    index: usize,
    lent: Lent,
    ready: crate::compute::Ready,
) -> Result<GpuImage> {
    let shape = pixel_of(texture)?;
    Ok(in_place_cached(
        gpu,
        Arc::new(texture.clone()),
        shape,
        ready,
        bridge::Lease::fenced(index, lent),
    ))
}

impl Session {
    /// Synchronously clear the active ring in the display driver (waiting for
    /// `rlvd-swapchain` to drain its D3D11 GPU work and drop its shared handles)
    /// and then CPU-wait up to a bounded budget on the latest driver `written`
    /// fence before releasing D3D12 shared textures and fences (#148).
    pub(super) fn clear_ring(&self) {
        if self.remote.has_exited() {
            tracing::debug!("Rubylight display driver exited; skipping frame ring clear wait");
            let _ = self.ring.fences.wait_written_within(Duration::ZERO);
            return;
        }
        let started = Instant::now();
        let cleared = if self.control.caps() & CAP_SCOPED_CLEAR != 0 {
            self.control
                .clear_frame_ring_generation(self.monitor.session_id, self.ring.layout.generation)
        } else {
            self.control.clear_frame_ring(self.monitor.session_id)
        };
        let wait_budget = match cleared {
            Ok(()) => Duration::from_secs(2)
                .saturating_sub(started.elapsed())
                .min(Duration::from_millis(250)),
            Err(error) => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "Rubylight frame ring was already gone"
                );
                Duration::ZERO
            }
        };
        if !self.ring.fences.wait_written_within(wait_budget) {
            self.ring.fences.mark_clear_timed_out();
        }
    }
    /// Disarm hardware cursor separation in the driver before closing the shared section.
    pub(super) fn clear_cursor(&mut self) {
        let Some(channel) = self.cursor.take() else {
            return;
        };
        if !self.remote.has_exited()
            && let Err(error) = self
                .control
                .clear_hardware_cursor(self.monitor.session_id, channel.generation)
        {
            tracing::debug!(
                error = %format!("{error:#}"),
                "Rubylight hardware cursor was already cleared"
            );
        }
        drop(channel);
    }

    /// Ensure hardware cursor separation stays armed when supported. Never dynamically disarms
    /// mid-stream (`#222`, `nightjar#262`, `nightjar#278`, `#216`): streams that show the
    /// cursor in video (`leave_pointer_out == false`) composite `image.cursor` directly on the
    /// encoder GPU with HDR white-level scaling, avoiding IddCx's `0xc000000d` disarm failure.
    /// Teardown disarms exclusively via [`Self::clear_cursor`] in [`Drop`].
    pub(super) fn set_hardware_cursor(&mut self, enabled: bool) {
        if !enabled
            || self.cursor.is_some()
            || !cursor::driver_supports_hardware_cursor(self.control.caps())
        {
            return;
        }
        match CursorChannel::attach(
            &*self.control,
            &self.remote,
            self.monitor.session_id,
            self.frame.raw(),
        ) {
            Ok(channel) => {
                tracing::info!(
                    session = self.monitor.session_id,
                    generation = channel.generation,
                    "armed Rubylight virtual display hardware cursor"
                );
                self.cursor = Some(channel);
            }
            Err(error) => {
                tracing::warn!(
                    session = self.monitor.session_id,
                    error = %format!("{error:#}"),
                    "Rubylight virtual display hardware cursor unavailable; keeping the OS cursor in video"
                );
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Drop any cached desktop snapshot before tearing down ring leases/fences (#148).
        self.last_desktop = None;
        self.clear_cursor();
        // Wait for the driver to drain D3D11 and release its duplicates before
        // `self.ring` and `self.compute` drop. Only this ring generation is
        // cleared so one registered since (another process's, say) stays.
        self.clear_ring();
    }
}

// SAFETY: the D3D11 objects live on a multithread-protected device, the section view is used
// only through atomics, and every handle is owned; the session moves between threads with
// the capture, never shared.
unsafe impl Send for Session {}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod fence_tests;
