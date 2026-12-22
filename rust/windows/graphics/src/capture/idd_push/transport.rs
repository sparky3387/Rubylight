//! Fence-ring delivery, reshape handling, and periodic health checks
//! for Rubylight virtual display driver frame push sessions.

use super::*;

/// Convert a stream frame period into a millihertz rate hint for the driver's ring header
/// (`0` when unset).
pub(super) fn period_to_millihz(period: Duration) -> u32 {
    if period.is_zero() {
        return 0;
    }
    (1_000_000_000_000u128 / period.as_nanos().max(1)).clamp(1_000, 1_000_000) as u32
}

impl Session {
    pub(in crate::capture) fn set_claim_grid(&mut self, grid: Arc<Mutex<ClaimGrid>>) {
        self.claim_grid = Some(grid);
        self.sync_stream_rate(true);
    }

    pub(super) fn sync_stream_rate(&mut self, force: bool) {
        let rate_mhz = self
            .claim_grid
            .as_ref()
            .map(|grid| period_to_millihz(grid.lock().unwrap().period))
            .unwrap_or(0);
        if force || rate_mhz != self.last_stream_rate_mhz {
            self.last_stream_rate_mhz = rate_mhz;
            self.ring.section.header().set_stream_rate_mhz(rate_mhz);
        }
    }

    pub(super) fn make_ring(
        gpu: &Device,
        compute: Arc<crate::compute::Compute>,
        layout: Layout,
        zero_copy: bool,
        remote: Option<Arc<Remote>>,
    ) -> Result<Ring> {
        Ring::fenced(gpu, compute, layout, zero_copy, remote)
    }

    /// Hand the current fence ring to the driver, importing its textures into the compute
    /// copy handoff when not reading in place.
    pub(super) fn deliver(&mut self) -> Result<()> {
        if !self.zero_copy && self.wants_handoff {
            if self.pool.compute.is_none() {
                match crate::compute::Handoff::new(self.compute.clone(), &self.gpu) {
                    Ok(handoff) => self.pool.compute = Some(handoff),
                    Err(error) => {
                        self.pool.warnings.set("capture_compute", &format!("Compute capture copies unavailable ({error:#}); copying on the graphics queue. Lower game GPU load or update the graphics driver if capture stutters."));
                        self.wants_handoff = false;
                    }
                }
            }
            if let Some(handoff) = &mut self.pool.compute {
                let imported = self.ring.slots.iter().try_for_each(|slot| {
                    handoff.import_shared(&slot.texture, HANDLE(slot.shared.as_raw_handle()))
                });
                if let Err(error) = imported {
                    self.pool.warnings.set("capture_compute", &format!("The Rubylight frame ring cannot use compute copies ({error:#}); copying on the graphics queue."));
                    self.pool.compute = None;
                    self.wants_handoff = false;
                }
            }
        }
        self.sync_stream_rate(true);
        let layout = self.ring.layout;
        let mut delivery = Delivery {
            remote: &self.remote,
            values: Vec::new(),
            adopted: false,
        };
        let mut textures = [0; ring::MAX_SLOTS];
        for (value, slot) in textures.iter_mut().zip(&self.ring.slots) {
            *value = delivery.send(HANDLE(slot.shared.as_raw_handle()))?;
        }
        let ring_req = SetFrameRingRequest {
            session_id: self.monitor.session_id,
            generation: layout.generation,
            slot_count: layout.slot_count,
            width: layout.width,
            height: layout.height,
            format: layout.format,
            header_bytes: ring::SECTION_BYTES as u32,
            adapter_luid_low: self.adapter.0,
            adapter_luid_high: self.adapter.1,
            header_section: delivery.send(HANDLE(self.ring.section.handle.as_raw_handle()))?,
            event: delivery.send(self.frame.raw())?,
            textures,
        };
        let [written, released] = &self.ring.fences.handles;
        let request = SetFenceRingRequest {
            ring: ring_req,
            written_fence: delivery.send(HANDLE(written.as_raw_handle()))?,
            released_fence: delivery.send(HANDLE(released.as_raw_handle()))?,
        };
        request
            .validate()
            .map_err(|e| anyhow::anyhow!("frame ring request: {e}"))?;
        self.control
            .set_fence_ring(&request)
            .context("the Rubylight display driver refused the frame ring")?;
        delivery.adopted = true;
        Ok(())
    }

    /// Rebuild the ring at the shape the driver reported, before any frame was taken.
    pub(super) fn reshape(&mut self, width: u32, height: u32, format: u32) -> Result<()> {
        self.reshapes += 1;
        anyhow::ensure!(
            self.reshapes <= RESHAPES_BEFORE_FIRST_FRAME,
            "the Rubylight display surface keeps changing shape"
        );
        let mut layout = self.ring.layout;
        layout.width = width;
        layout.height = height;
        layout.format = format;
        layout.generation = next_generation(layout.generation);
        tracing::info!(
            width,
            height,
            format,
            "rebuilding the Rubylight frame ring for the composed surface"
        );
        let next = Self::make_ring(
            &self.gpu,
            self.compute.clone(),
            layout,
            self.zero_copy,
            Some(self.remote.clone()),
        )?;
        let old_keys: Vec<usize> = self
            .ring
            .slots
            .iter()
            .map(|slot| slot.texture.as_raw() as usize)
            .collect();
        self.last_desktop = None;
        // Synchronously clear and drain the previous fence ring before dropping
        // its shared D3D12 resources (#148).
        self.clear_ring();
        self.ring = next;
        // Evict old ring textures from `Handoff::imported` / caches after
        // `Fences::drop` drained their `Compute::foreign` references so
        // copy-mode reshapes and `Verdict::Renew` never leak 8 full-frame textures.
        self.pool.forget_source_keys(&old_keys);
        self.compute = self.ring.fences.compute.clone();
        self.consumer = Consumer::new(layout.generation, layout.slot_count);
        self.opened = Instant::now();
        self.deliver()
    }

    pub(super) fn check(&mut self) -> Result<()> {
        if let Some(loss) = crate::device_loss::DeviceLost::d3d11(&self.gpu.device) {
            return Err(loss.into());
        }
        if let Some(loss) = crate::device_loss::DeviceLost::d3d12(&self.compute.device) {
            return Err(loss.into());
        }
        self.sync_stream_rate(false);
        let header = self.ring.section.header();
        if let Some(reason) = fence_failure_reason(
            header.status().0,
            self.started,
            self.opened.elapsed(),
            header.counters(),
            self.ring.fences.failed.load(Ordering::Acquire),
            self.ring.fences.compute.is_stuck(),
        ) {
            self.ring.fences.failed.store(true, Ordering::Release);
            bail!("GPU fence transport {reason}; reopen capture")
        }
        match verdict(header.status(), header.surface(), self.started) {
            Verdict::Fine => {}
            Verdict::Renew => {
                // Same shape, new resources and fences: all old frame readers keep their
                // own ownership until done. This is not an unstable-shape retry.
                let reshapes = self.reshapes;
                self.reshapes = 0;
                let layout = self.ring.layout;
                let renewed = self.reshape(layout.width, layout.height, layout.format);
                self.reshapes = reshapes;
                self.started = false;
                return renewed;
            }
            Verdict::Reshape(width, height, format) => return self.reshape(width, height, format),
            Verdict::DeviceLost => {
                // The driver lost its own device even where this process's
                // host devices above still probe healthy: report the same
                // typed loss, so recovery does not treat it as a generic
                // reopen that skips device-loss handling.
                return Err(crate::device_loss::DeviceLost(
                    windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED.0,
                )
                .into());
            }
            Verdict::Fail(message) => bail!(message),
        }
        let counters = header.counters();
        if self.counted.0.elapsed() >= COUNTERS_EVERY {
            crate::compute::drain_retained();
            let last = std::mem::replace(&mut self.counted, (Instant::now(), counters)).1;
            tracing::debug!(
                target: "idd_push",
                acquired = counters.acquired.saturating_sub(last.acquired),
                pushed = counters.pushed.saturating_sub(last.pushed),
                dropped = counters.dropped.saturating_sub(last.dropped),
                overwritten = counters.overwritten.saturating_sub(last.overwritten),
                "Rubylight frame ring counters"
            );
        }
        if self.started {
            anyhow::ensure!(
                !stalled(header.heartbeat(), qpc_now(), qpc_frequency(), DRAIN_STALL),
                "the Rubylight display driver stopped delivering frames"
            );
        } else {
            anyhow::ensure!(
                self.opened.elapsed() < FIRST_FRAME_TIMEOUT,
                "the Rubylight display driver delivered no frame"
            );
        }
        Ok(())
    }
}
