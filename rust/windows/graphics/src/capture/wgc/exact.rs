//! Single-use WGC client-area or explicitly pinned child monitor feed.
//! The caller supplies live identity and desktop checks. No fallback, resize,
//! cached crop or held frame from an earlier poll.

use super::*;
use butterpollo_media_policy::{
    os_gate::WGC_CURSOR_SWITCH,
    workstation::window::{Bounds, ClientArea},
};
use std::sync::{Arc, atomic::Ordering};
use windows::{
    Graphics::Capture::IGraphicsCaptureSession6,
    Win32::{
        Foundation::{E_NOINTERFACE, HWND, POINT, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{ClientToScreen, MONITOR_DEFAULTTONULL, MonitorFromWindow},
        },
        UI::{
            HiDpi::{
                AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                GetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{GA_ROOT, GetAncestor, GetClientRect, GetWindowThreadProcessId},
        },
    },
};

const LOST: &str = "the selected window is no longer available";

fn check_session(session: &GraphicsCaptureSession, window: bool) -> Result<()> {
    ensure!(!session.IsCursorCaptureEnabled()?, LOST);
    if window {
        // Older versions do not support adding secondary windows. On
        // versions that do, each dialog needs a separate capture item.
        match session.cast::<IGraphicsCaptureSession6>() {
            Ok(_) => {
                session.SetIncludeSecondaryWindows(false)?;
                ensure!(!session.IncludeSecondaryWindows()?, LOST);
            }
            Err(error) if error.code() == E_NOINTERFACE => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Apply the same bounded DWM scanout correction as normal capture for
/// pacing, without replacing an old or missing stamp with dequeue time.
/// `None` rejects one suspect frame; it never fails the capture item.
fn exact_wgc_timestamp(
    filter: &mut FutureStampFilter,
    now: Instant,
    stamp: Option<Instant>,
) -> Option<Instant> {
    let raw = stamp?;
    if raw.saturating_duration_since(now) > FutureStampFilter::MAX_LEAD {
        return None;
    }
    Some(filter.adjust(now, raw.min(now), Some(raw)))
}

/// Copy an exact frame only after its stamp is admitted. A rejected stamp
/// closes and returns `None` without touching the picture, so the same feed
/// can supply a later fresh frame. Copy and close failures stay errors so an
/// actual capture or identity loss still fails closed.
fn copy_admitted_frame<T>(
    stamp: Option<Instant>,
    copy: impl FnOnce(Instant) -> Result<Option<T>>,
    close: impl FnOnce() -> Result<()>,
) -> Result<Option<T>> {
    let result = match stamp {
        Some(stamp) => copy(stamp),
        None => Ok(None),
    };
    close()?;
    result
}

/// The closure keeps the process pin alive. An error permanently retires the
/// WGC item and the caller must discard queued pictures for this surface.
pub struct ExactWindow<'a> {
    capture: Option<Wgc>,
    verify: Box<dyn Fn() -> Result<()> + 'a>,
    target: ExactTarget,
    _com: ComGuard,
}

enum ExactTarget {
    Window(Target),
    Monitor { handle: usize, size: (u32, u32) },
}
impl ExactTarget {
    fn check(&self, wgc: &Wgc) -> bool {
        match self {
            Self::Window(t) => {
                t.check().is_ok()
                    && matches!(wgc.source, Source::Window(id) if id==t.window.handle())
                    && t.area.matches_pool(wgc.size)
            }
            Self::Monitor { handle, size } => {
                matches!(wgc.source, Source::Monitor(id) if id==*handle)
                    && wgc.size == (size.0 as i32, size.1 as i32)
            }
        }
    }
}

struct Target {
    window: WindowTarget,
    thread: u32,
    monitor: usize,
    size: (u32, u32),
    area: ClientArea,
}

impl Target {
    fn observe(handle: usize, pid: u32, size: (u32, u32)) -> Result<Self> {
        ensure!(
            !matches!(handle, 0 | usize::MAX) && !matches!(pid, 0 | u32::MAX),
            LOST
        );
        window::check_awaited(handle)?;
        let hwnd = HWND(handle as *mut _);
        let mut process = 0;
        let mut cloaked = 0u32;
        // SAFETY: All queries read the window or fill the sized locals. A
        // stale window, invisible desktop or missing monitor is a refusal.
        let (thread, monitor) = unsafe {
            ensure!(
                AreDpiAwarenessContextsEqual(
                    GetThreadDpiAwarenessContext(),
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
                )
                .as_bool(),
                LOST
            );
            ensure!(GetAncestor(hwnd, GA_ROOT) == hwnd, LOST);
            DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4)?;
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
            ensure!(cloaked == 0 && !monitor.is_invalid(), LOST);
            (
                GetWindowThreadProcessId(hwnd, Some(&mut process)),
                monitor.0 as usize,
            )
        };
        ensure!(thread != 0 && process == pid, LOST);
        let display = window::display_of(handle)?;
        ensure!(!display.is_empty(), LOST);
        let window = WindowTarget::new(handle as u64, &display)
            .owned_by(pid)
            .only_client();
        Ok(Self {
            window,
            thread,
            monitor,
            size,
            area: measure(hwnd, size)?,
        })
    }

    fn check(&self) -> Result<()> {
        let fresh = Self::observe(
            self.window.handle(),
            self.window.process.context(LOST)?,
            self.size,
        )?;
        ensure!(
            self.thread == fresh.thread
                && self.monitor == fresh.monitor
                && self.window.display == fresh.window.display
                && self.area == fresh.area,
            LOST
        );
        Ok(())
    }
}

fn frame_bounds(hwnd: HWND) -> Result<Bounds> {
    let mut r = RECT::default();
    // SAFETY: DWM writes exactly one RECT. GetWindowRect includes invisible
    // borders and is not an acceptable replacement when DWM fails.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )?;
    }
    Ok(Bounds(r.left, r.top, r.right, r.bottom))
}

fn measure(hwnd: HWND, size: (u32, u32)) -> Result<ClientArea> {
    let frame = frame_bounds(hwnd)?;
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: Out-pointers refer to live locals. No focus or desktop change.
    unsafe {
        GetClientRect(hwnd, &mut client)?;
        ensure!(ClientToScreen(hwnd, &mut origin).as_bool(), LOST);
    }
    ensure!(
        client.left == 0 && client.top == 0 && frame == frame_bounds(hwnd)?,
        LOST
    );
    let bounds = Bounds(
        origin.x,
        origin.y,
        origin.x.checked_add(client.right).context(LOST)?,
        origin.y.checked_add(client.bottom).context(LOST)?,
    );
    ClientArea::bind(frame, bounds, size).context(LOST)
}

impl<'a> ExactWindow<'a> {
    /// Even a stamp now in the past could have been ahead when first queued.
    /// New viewers must exclude that interval before accepting a picture.
    pub const MAX_CAPTURE_LEAD: Duration = FutureStampFilter::MAX_LEAD;

    /// Requires a limited worker's process/window pin, or the diagnostic's
    /// own synthetic window. No capture is started before the checks pass.
    pub fn open(
        handle: usize,
        pid: u32,
        size: (u32, u32),
        hdr: bool,
        config: &butterpollo_config::config::Config,
        verify: impl Fn() -> Result<()> + 'a,
    ) -> Result<Self> {
        (|| -> Result<Self> {
            verify()?;
            ensure!(
                !crate::process_info::is_system()
                    && crate::process_info::windows_build().is_some_and(|b| b >= WGC_CURSOR_SWITCH),
                LOST
            );
            let com = ComGuard::new()?;
            let target = Target::observe(handle, pid, size)?;
            let display = &target.window.display;
            let (adapter, pnp) = stream_adapter(
                Some(display),
                config.get("adapter_name", ""),
                config.get("adapter_pnp_id", ""),
            );
            let gpu = Device::for_display(display, &adapter, &pnp)?;
            verify()?;
            target.check()?;
            let mut capture = Wgc::prepare_device(gpu, hdr, false, Some(handle), false, true)?;
            capture.follow_resize = false;
            ensure!(capture.closed_token.is_some(), LOST);
            check_session(&capture.session, true)?;
            let mut feed = Self {
                capture: Some(capture),
                verify: Box::new(verify),
                target: ExactTarget::Window(target),
                _com: com,
            };
            feed.recheck()?;
            feed.capture.as_mut().context(LOST)?.start()?;
            feed.recheck()?;
            Ok(feed)
        })()
        .map_err(|_| anyhow::anyhow!("could not open the selected window"))
    }

    /// The caller must attest the limited child and its exact active monitor
    /// on the capture thread before and after each access.
    pub fn open_child_monitor(
        display: &str,
        handle: usize,
        size: (u32, u32),
        hdr: bool,
        config: &butterpollo_config::config::Config,
        verify: impl Fn() -> Result<()> + 'a,
    ) -> Result<Self> {
        verify()?;
        ensure!(
            !display.is_empty()
                && !matches!(handle, 0 | usize::MAX)
                && !crate::process_info::is_system()
                && crate::process_info::windows_build().is_some_and(|b| b >= WGC_CURSOR_SWITCH),
            LOST
        );
        let com = ComGuard::new()?;
        let (adapter, pnp) = stream_adapter(
            Some(display),
            config.get("adapter_name", ""),
            config.get("adapter_pnp_id", ""),
        );
        let gpu = Device::for_display(display, &adapter, &pnp)?;
        verify()?;
        let mut capture =
            Wgc::prepare_exact_device(gpu, hdr, false, None, false, false, Some(handle))?;
        capture.follow_resize = false;
        ensure!(capture.closed_token.is_some(), LOST);
        check_session(&capture.session, false)?;
        let mut feed = Self {
            capture: Some(capture),
            verify: Box::new(verify),
            target: ExactTarget::Monitor { handle, size },
            _com: com,
        };
        feed.recheck()?;
        feed.capture.as_mut().context(LOST)?.start()?;
        feed.recheck()?;
        Ok(feed)
    }

    /// Check again at encode and delivery boundaries. Never resume this
    /// item after a failed observation, even if the same HWND reappears.
    pub fn recheck(&mut self) -> Result<()> {
        let valid = self.capture.as_ref().is_some_and(|wgc| {
            (self.verify)().is_ok()
                && self.target.check(wgc)
                && wgc
                    .item
                    .Size()
                    .is_ok_and(|s| (s.Width, s.Height) == wgc.size)
                && !wgc.closed.load(Ordering::Acquire)
        });
        if !valid {
            self.capture = None;
            bail!(LOST);
        }
        Ok(())
    }

    pub fn next_gpu(&mut self, origin: u64) -> Result<Option<Arc<GpuImage>>> {
        self.recheck()?;
        let result = self.copy_newest(origin);
        if result.is_err() {
            self.capture = None;
            bail!(LOST);
        }
        self.recheck()?;
        result
    }

    /// WGC may stop publishing while an app is idle. After a late join, a
    /// new session on the exact same item supplies a fresh first picture.
    /// Never change the target, reset its clock or reuse pre-join pixels.
    pub fn refresh(&mut self) -> Result<()> {
        self.recheck()?;
        // Taking the capture makes any failure permanent, including a failed
        // privacy setting on the replacement session.
        let mut wgc = self.capture.take().context(LOST)?;
        let window = matches!(self.target, ExactTarget::Window(_));
        let (pool, session) = open_session(
            &wgc.gpu,
            &wgc.item,
            wgc.format,
            windows::Graphics::SizeInt32 {
                Width: wgc.size.0,
                Height: wgc.size.1,
            },
            window,
            false,
            wgc.high_rate,
        )?;
        check_session(&session, window)?;
        ensure!(wgc.held.is_none() && wgc.closed_token.is_some(), LOST);
        wgc.forget_source_textures();
        wgc.replace_session(pool, session)?;
        self.capture = Some(wgc);
        self.recheck()
    }

    fn copy_newest(&mut self, origin: u64) -> Result<Option<Arc<GpuImage>>> {
        let target = &self.target;
        let wgc = self.capture.as_mut().context(LOST)?;
        wgc.check_color_space()?;
        let Some(frame) = newest_capture_frame(
            WGC_FRAME_POOL_CAPACITY,
            || wgc.try_frame(),
            |candidate| {
                let content = candidate.ContentSize()?;
                let surface = candidate.Surface()?.Description()?;
                ensure!(
                    window::frame(
                        wgc.size,
                        (content.Width, content.Height),
                        (surface.Width, surface.Height)
                    ) == window::Frame::Use,
                    LOST
                );
                Ok(())
            },
            |frame| frame.Close().map_err(Into::into),
        )?
        else {
            return Ok(None);
        };
        let detected = Instant::now();
        let (sampled_now, _, raw_stamp) = wgc_presentation(&frame);
        let stamp = exact_wgc_timestamp(&mut wgc.future_stamps, sampled_now, raw_stamp);
        // A single bad timestamp makes only this picture suspect. Never return
        // or encode it, but keep the exact capture item alive so a later valid
        // fresh picture (or a static-window refresh) can use the same feed.
        copy_admitted_frame(
            stamp,
            |stamp| {
                let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                // SAFETY: The texture is held by this open frame throughout
                // the copy. A D3D11 texture's descriptor cannot change.
                let (texture, desc) = unsafe {
                    let texture: ID3D11Texture2D = access.GetInterface()?;
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    texture.GetDesc(&mut desc);
                    (texture, desc)
                };
                let content = frame.ContentSize()?;
                let ([left, top, right, bottom], size) = match target {
                    ExactTarget::Window(t) => (
                        t.area
                            .crop(
                                wgc.size,
                                (content.Width, content.Height),
                                (desc.Width, desc.Height),
                            )
                            .context(LOST)?,
                        t.size,
                    ),
                    ExactTarget::Monitor { size, .. } => {
                        ensure!(
                            (desc.Width, desc.Height) == *size
                                && (content.Width, content.Height) == wgc.size,
                            LOST
                        );
                        ([0, 0, size.0, size.1], *size)
                    }
                };
                let crop = Crop {
                    left,
                    top,
                    right,
                    bottom,
                };
                // Never use the ordinary window crop cache. This exact box is
                // nonempty and inside this immutable texture, including at 1:1.
                let Some(mut image) = wgc.owned.copy(&wgc.gpu, &texture, Some(crop))? else {
                    return Ok(None);
                };
                ensure!((image.width, image.height) == size, LOST);
                image.detected = detected;
                image.captured = stamp;
                image.wgc_stamp = raw_stamp;
                image.published = Instant::now();
                image.origin = origin;
                Ok(Some(Arc::new(image)))
            },
            || frame.Close().map_err(Into::into),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_capture_rejects_bad_clocks_and_preserves_stale_stamps() {
        let base = Instant::now();
        let mut filter = FutureStampFilter::default();

        // Missing SystemRelativeTime is never fabricated.
        assert_eq!(exact_wgc_timestamp(&mut filter, base, None), None);

        // Far-future clocks beyond MAX_LEAD (50 ms) are rejected.
        let far_future = base + FutureStampFilter::MAX_LEAD + Duration::from_millis(1);
        assert_eq!(
            exact_wgc_timestamp(&mut filter, base, Some(far_future)),
            None
        );

        // Stale frames (>= 2s old) preserve their exact stale stamp rather than
        // being masked as `sampled_now`.
        let now = base + Duration::from_secs(5);
        let stale = now - Duration::from_secs(3);
        assert_eq!(
            exact_wgc_timestamp(&mut filter, now, Some(stale)),
            Some(stale)
        );
    }

    #[test]
    fn invalid_timestamp_discards_that_frame_and_later_valid_picture_is_admitted() -> Result<()> {
        let base = Instant::now();
        let mut filter = FutureStampFilter::default();
        let mut copied = 0;
        let mut closed = 0;

        for raw in [
            None,
            Some(base + FutureStampFilter::MAX_LEAD + Duration::from_millis(1)),
        ] {
            let stamp = exact_wgc_timestamp(&mut filter, base, raw);
            let image = copy_admitted_frame(
                stamp,
                |_| {
                    copied += 1;
                    Ok(Some("suspect"))
                },
                || {
                    closed += 1;
                    Ok(())
                },
            )?;
            assert!(image.is_none(), "invalid timestamp must not return a frame");
            assert_eq!(copied, 0, "invalid timestamp must not copy pixels");
            assert_eq!(closed, 1, "discarded frame must still be closed");
            closed = 0;
        }

        // The same feed admits a later valid fresh picture with its real stamp.
        let good_now = base + Duration::from_millis(32);
        let good_raw = good_now - Duration::from_millis(2);
        let stamp = exact_wgc_timestamp(&mut filter, good_now, Some(good_raw));
        let image = copy_admitted_frame(
            stamp,
            |stamp| {
                copied += 1;
                Ok(Some(stamp))
            },
            || {
                closed += 1;
                Ok(())
            },
        )?;
        assert_eq!(image, Some(good_raw));
        assert_eq!(copied, 1);
        assert_eq!(closed, 1);

        // Real copy and close failures still fail closed.
        let copy_error = copy_admitted_frame::<()>(
            Some(good_raw),
            |_| Err(anyhow::anyhow!("capture lost")),
            || Ok(()),
        )
        .unwrap_err();
        assert_eq!(copy_error.to_string(), "capture lost");
        let close_error = copy_admitted_frame::<()>(
            None,
            |_| Ok(Some(())),
            || Err(anyhow::anyhow!("frame close failed")),
        )
        .unwrap_err();
        assert_eq!(close_error.to_string(), "frame close failed");
        Ok(())
    }

    #[test]
    fn invalid_timestamps_discard_only_their_frame_and_do_not_poison_the_feed() {
        let base = Instant::now();
        let mut reference = FutureStampFilter::default();
        let mut filter = FutureStampFilter::default();

        for step in 0..10u32 {
            let t = base + Duration::from_millis(16 * u64::from(step));
            let lead = Duration::from_millis(if step % 2 == 0 { 8 } else { 12 });
            let expected = exact_wgc_timestamp(&mut reference, t, Some(t + lead)).unwrap();

            // Missing and >MAX_LEAD future stamps are discarded rather than
            // fabricated into this dequeue time or failing the feed.
            assert_eq!(exact_wgc_timestamp(&mut filter, t, None), None);
            let invalid = t + FutureStampFilter::MAX_LEAD + Duration::from_micros(1);
            assert_eq!(exact_wgc_timestamp(&mut filter, t, Some(invalid)), None);

            // Rejected frames leave the filter untouched, so the next valid
            // fresh picture is admitted exactly as on the untouched feed.
            let actual = exact_wgc_timestamp(&mut filter, t, Some(t + lead)).unwrap();
            assert_eq!(actual, expected);
            assert!(actual <= t, "admitted stamp must not exceed sampled_now");
        }
    }

    #[test]
    fn late_join_discards_invalid_frame_then_admits_fresh_bounded_picture() {
        let join = Instant::now() + Duration::from_secs(1);
        let mut filter = FutureStampFilter::default();

        // A queued frame with a missing or far-future stamp at the join is not
        // fabricated into a fresh picture and does not retire the feed.
        assert_eq!(exact_wgc_timestamp(&mut filter, join, None), None);
        assert_eq!(
            exact_wgc_timestamp(
                &mut filter,
                join,
                Some(join + FutureStampFilter::MAX_LEAD + Duration::from_millis(1)),
            ),
            None
        );

        // A later valid frame on the same feed is admitted within the bounded
        // capture lead; nothing from the rejected queued frame leaked forward.
        let dequeue = join + Duration::from_millis(12);
        let raw = dequeue - Duration::from_millis(2);
        let paced = exact_wgc_timestamp(&mut filter, dequeue, Some(raw)).unwrap();
        assert_eq!(paced, raw);
        assert!(paced > join);
        assert!(paced <= join + ExactWindow::MAX_CAPTURE_LEAD);
    }

    #[test]
    fn scanout_after_join_does_not_make_a_queued_picture_fresh() {
        let join = Instant::now() + Duration::from_secs(1);
        let raw = join + Duration::from_millis(8);
        for dequeue in [
            join + Duration::from_millis(1),
            join + Duration::from_millis(12),
        ] {
            let mut filter = FutureStampFilter::default();
            let paced = exact_wgc_timestamp(&mut filter, dequeue, Some(raw)).unwrap();
            assert!(paced > join);
            assert!(paced <= join + ExactWindow::MAX_CAPTURE_LEAD);
        }
    }

    #[test]
    fn exact_capture_accounts_for_varying_scanout_lead() {
        let now = Instant::now();
        let mut filter = FutureStampFilter::default();
        let mut prev = None;
        for step in 0..10u32 {
            let t = now + Duration::from_millis(16 * u64::from(step));
            let lead = Duration::from_millis(if step % 2 == 0 { 8 } else { 12 });
            let ts = exact_wgc_timestamp(&mut filter, t, Some(t + lead))
                .expect("bounded DWM scanout lead should be smoothed");
            assert!(ts <= t, "smoothed stamp must not exceed sampled_now");
            if let Some(p) = prev {
                assert!(ts > p, "smoothed stamps must stay monotonic");
            }
            prev = Some(ts);
        }

        // Transitioning back to a normal past stamp stays <= sampled_now and <= raw.
        let past_t = now + Duration::from_millis(180);
        let past_raw = past_t - Duration::from_millis(2);
        let ts = exact_wgc_timestamp(&mut filter, past_t, Some(past_raw))
            .expect("normal past stamp should pass");
        assert!(ts <= past_t && ts <= past_raw);
    }
}
