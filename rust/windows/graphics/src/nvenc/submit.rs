//! NVENC picture submission, D3D12 fence-point wiring, per-frame HDR10 metadata,
//! QP delta map attachment, and oversize scene-cut keyframe re-encoding.

use super::*;

/// Whether `slot` currently holds a live NVENC input or D3D12 output mapping.
fn slot_mapped(slot: &Slot) -> bool {
    !slot.mapped.is_null()
        || slot
            .d3d12
            .as_ref()
            .is_some_and(|resources| !resources.mapped.is_null())
}

impl Session {
    /// Whether any non-pending slot still holds an NVENC input or D3D12 output
    /// mapping after a failed `nvEncUnmapInputResource`. Per `nvEncodeAPI.h:4134`,
    /// the client must not access or remap a surface while it remains mapped by
    /// the encoder, so any failed unmap is fatal for the session.
    pub(super) fn has_unmap_failure(&self) -> bool {
        self.slots.iter().enumerate().any(|(index, slot)| {
            slot_mapped(slot) && !self.pending.iter().any(|pending| pending.slot == index)
        })
    }

    /// Refuse all further submissions or polls once any `nvEncUnmapInputResource`
    /// call has failed so no surface can be written to or remapped while the
    /// driver may still hold it (`nvEncodeAPI.h:4134`).
    pub(super) fn check_unmap_healthy(&self) -> Result<()> {
        if self.has_unmap_failure() {
            bail!(
                "NVENC failed to unmap a previously mapped surface; refusing to reuse or remap surfaces until the encoder is recreated"
            );
        }
        Ok(())
    }

    pub(super) fn submit(
        &mut self,
        slot: usize,
        texture: Option<Kept>,
        idr: bool,
        presentation: Instant,
    ) -> Result<()> {
        self.submit_frame(slot, texture, idr, presentation, None, false)
    }
    pub(super) fn submit_frame(
        &mut self,
        slot: usize,
        texture: Option<Kept>,
        idr: bool,
        presentation: Instant,
        again: Option<Again>,
        skip_cuda_copy: bool,
    ) -> Result<()> {
        self.check_unmap_healthy()?;
        if again.is_none() && self.d3d12.is_some() {
            self.ensure_d3d12_overlap()?;
        }
        let guard = self.guard()?;
        let frame = again.map_or(self.next, |again| again.frame);
        self.check_d3d12_slot_capacity()?;
        if self.pending.len() >= MAX_PENDING
            || self.pending.iter().any(|p| p.slot == slot)
            || slot_mapped(&self.slots[slot])
        {
            bail!("NVENC input is still in flight");
        }
        // A D3D12 picture waits on the GPU for its conversion's fence.
        let wait = match (&self.d3d12, &texture) {
            (None, _) => None,
            (Some(_), Some(Kept::D3d12 { fence, value, .. })) => Some((*fence, *value)),
            (Some(_), _) => bail!("a D3D12 NVENC frame needs its conversion's fence"),
        };
        if let Some(signal) = self.slots[slot].event.as_ref() {
            signal.reset()?;
        }
        if skip_cuda_copy {
            if self.slots[slot].input.cuda.is_some() {
                self.surfaces_444.record_cuda_copy_skipped();
            }
        } else if let (Some(input), Some(guard)) =
            (self.slots[slot].input.cuda.as_mut(), guard.as_ref())
        {
            input.copy(guard)?;
        }
        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: self.api.structure(4, false),
            registeredResource: self.slots[slot].registered,
            ..Default::default()
        };
        // SAFETY: `registered` is this slot's live registration and no pending frame has it mapped
        // (checked above).
        let status = unsafe { (self.functions.nvEncMapInputResource.unwrap())(self.raw, &mut map) };
        self.check(status, "map encoder input")?;
        self.slots[slot].mapped = map.mappedResource;
        if map.mappedResource.is_null() || map.mappedBufferFmt != self.input_buffer_format() {
            if !self.slots[slot].mapped.is_null() {
                // SAFETY: `mapped` was just mapped above and no picture consumed it.
                let unmap_status = unsafe {
                    (self.functions.nvEncUnmapInputResource.unwrap())(
                        self.raw,
                        self.slots[slot].mapped,
                    )
                };
                if unmap_status == SUCCESS {
                    self.slots[slot].mapped = ptr::null_mut();
                } else {
                    tracing::error!(
                        status = unmap_status,
                        "NVENC failed to unmap incompatible input; session must be recreated"
                    );
                    self.check(unmap_status, "unmap incompatible input")?;
                }
            }
            bail!("NVENC mapped an incompatible input");
        }
        let mut signal = None;
        let mut input = map.mappedResource;
        if let Some((fence, value)) = wait {
            let mut output = NV_ENC_MAP_INPUT_RESOURCE {
                version: self.api.structure(4, false),
                registeredResource: self.slots[slot].d3d12.as_ref().unwrap().registered,
                ..Default::default()
            };
            // SAFETY: The registration is this slot's live D3D12 output, which no pending frame
            // has mapped (checked above).
            let status =
                unsafe { (self.functions.nvEncMapInputResource.unwrap())(self.raw, &mut output) };
            if status != SUCCESS || output.mappedResource.is_null() {
                // SAFETY: `mapped` is the input mapping made above, which no picture took.
                let unmap_status = unsafe {
                    (self.functions.nvEncUnmapInputResource.unwrap())(
                        self.raw,
                        self.slots[slot].mapped,
                    )
                };
                if unmap_status == SUCCESS {
                    self.slots[slot].mapped = ptr::null_mut();
                } else {
                    tracing::error!(
                        status = unmap_status,
                        "NVENC failed to unmap input after D3D12 output map failure; session must be recreated"
                    );
                    self.check(unmap_status, "unmap input after D3D12 output map failure")?;
                }
                self.check(status, "map D3D12 output")?;
                bail!("NVENC mapped no D3D12 output");
            }
            let session = self.d3d12.as_mut().unwrap();
            session.value += 1;
            signal = Some(session.value);
            let resources = self.slots[slot].d3d12.as_mut().unwrap();
            input = d3d12_async::chain_fence_points(
                self.api,
                resources,
                map.mappedResource,
                fence,
                value,
                output.mappedResource,
                session.fence.raw(),
                session.value,
            );
        }
        let metadata = self.encoded_metadata();
        let metadata_changed = metadata != self.submitted_metadata;
        let rollover_idr = again.is_none()
            && !idr
            && !self.force_idr
            && !metadata_changed
            && self.needs_idr_rollover(frame);
        if rollover_idr {
            tracing::info!(
                frame,
                "forcing HEVC keyframe rollover before 2^15 picture order count"
            );
        }
        let idr = idr || self.force_idr || metadata_changed || rollover_idr;
        // The session's picture parameters, zeroed once at open: this resets
        // the fields that change per frame and leaves the rest -- the
        // reserved areas NV_ENC_PIC_PARAMS requires to stay zero included --
        // as they are.
        let (pitch, output, event) = (
            self.slots[slot].input.pitch,
            self.slots[slot].output,
            self.slots[slot]
                .event
                .as_ref()
                .map_or(ptr::null_mut(), |signal| signal.raw().0),
        );
        self.picture.inputPitch = pitch;
        self.picture.frameIdx = frame as u32;
        self.picture.inputTimeStamp = frame;
        self.picture.inputBuffer = input;
        self.picture.outputBitstream = output;
        self.picture.completionEvent = event;
        self.picture.bufferFmt = map.mappedBufferFmt;
        self.picture.encodePicFlags = if idr {
            _NV_ENC_PIC_FLAGS_NV_ENC_PIC_FLAG_FORCEIDR
                | _NV_ENC_PIC_FLAGS_NV_ENC_PIC_FLAG_OUTPUT_SPSPPS
        } else {
            0
        };
        self.picture.qpDeltaMap = ptr::null_mut();
        self.picture.qpDeltaMapSize = 0;
        if self.stream.hdr && !self.stream.hlg() && self.api >= ApiVersion(13, 0) {
            *self.slots[slot].metadata.mastering = *self.metadata.mastering;
            *self.slots[slot].metadata.light = *self.metadata.light;
            let mastering_ptr = if self.slots[slot].metadata.mastering.maxLuma != 0 {
                self.slots[slot].metadata.mastering.as_mut()
            } else {
                ptr::null_mut()
            };
            let light_ptr = if self.slots[slot].metadata.light.maxContentLightLevel != 0
                || self.slots[slot].metadata.light.maxPicAverageLightLevel != 0
            {
                self.slots[slot].metadata.light.as_mut()
            } else {
                ptr::null_mut()
            };
            if self.stream.codec == 1 {
                self.picture.codecPicParams.hevcPicParams.pMasteringDisplay = mastering_ptr;
                self.picture.codecPicParams.hevcPicParams.pMaxCll = light_ptr;
            } else if self.stream.codec == 2 {
                self.picture.codecPicParams.av1PicParams.pMasteringDisplay = mastering_ptr;
                self.picture.codecPicParams.av1PicParams.pMaxCll = light_ptr;
            }
        }
        // Encoder focus: the map the encoder set for this frame, never on a
        // keyframe or a frame encoded again.
        let map = self.next_map.take();
        let map = if self.qp_map && !idr && again.is_none() {
            map
        } else {
            // A map left over from a frame that cannot carry one keeps its
            // buffer for the next that does.
            if let Some(mut map) = map {
                map.clear();
                self.map_scratch = map;
            }
            None
        };
        if let Some(map) = map {
            // The slot's last frame is complete, so its map's buffer
            // becomes the next map's scratch.
            let mut done = std::mem::replace(&mut self.slots[slot].deltas, map);
            done.clear();
            self.map_scratch = done;
            self.picture.qpDeltaMap = self.slots[slot].deltas.as_mut_ptr();
            self.picture.qpDeltaMapSize = self.slots[slot].deltas.len() as u32;
        }
        let measured =
            std::mem::take(&mut self.measure_next) && self.block_stats && again.is_none();
        let submitted = Instant::now();
        let started = again.map_or(submitted, |again| again.started);
        // SAFETY: `self.picture` points at the slot's mapped input, output buffer, boxed metadata
        // and delta map, which all stay alive while the slot is in `pending`.
        let status =
            unsafe { (self.functions.nvEncEncodePicture.unwrap())(self.raw, &mut self.picture) };
        if status != SUCCESS && status != _NVENCSTATUS_NV_ENC_ERR_NEED_MORE_INPUT {
            self.force_idr |= idr;
            // The input stays registered; only this frame's mapping goes.
            // Keep handles set if unmapping fails so cleanup retries them and
            // `has_unmap_failure()` fatally blocks any subsequent surface reuse
            // or remap (`nvEncodeAPI.h:4134`).
            // SAFETY: `mapped` is the mapping made above, which the rejected picture never took.
            let input_unmap = unsafe {
                (self.functions.nvEncUnmapInputResource.unwrap())(self.raw, self.slots[slot].mapped)
            };
            if input_unmap == SUCCESS {
                self.slots[slot].mapped = ptr::null_mut();
            } else {
                tracing::error!(
                    status = input_unmap,
                    "NVENC failed to unmap input after rejected submit; session must be recreated"
                );
            }
            let output_unmap = if let Some(resources) = self.slots[slot].d3d12.as_mut() {
                // SAFETY: The D3D12 output mapping made above, which the rejected picture never
                // took.
                let unmap = unsafe {
                    (self.functions.nvEncUnmapInputResource.unwrap())(self.raw, resources.mapped)
                };
                if unmap == SUCCESS {
                    resources.mapped = ptr::null_mut();
                } else {
                    tracing::error!(
                        status = unmap,
                        "NVENC failed to unmap D3D12 output after rejected submit; session must be recreated"
                    );
                }
                unmap
            } else {
                SUCCESS
            };
            if input_unmap != SUCCESS {
                self.check(input_unmap, "unmap input after rejected submit")?;
            }
            if output_unmap != SUCCESS {
                self.check(output_unmap, "unmap D3D12 output after rejected submit")?;
            }
            self.check(status, "submit picture")?;
        }
        if let (Some(d3d12), Some(signal)) = (&mut self.d3d12, signal) {
            d3d12.submitted = d3d12.submitted.max(signal);
        }
        self.force_idr = false;
        self.submitted_metadata = metadata;
        let after_invalidation = self.references.confirmation(idr);
        self.slots[slot].signaled = false;
        let frame_cap_bytes = again
            .and_then(|again| again.frame_cap_bytes)
            .or_else(|| self.frame_cap());
        let frame_cap_target = again
            .and_then(|again| again.frame_cap_target)
            .or(self.frame_cap_target);
        let vbv_bytes = again.and_then(|again| again.vbv_bytes).or_else(|| {
            let bits = self.config.rcParams.vbvBufferSize;
            (bits > 0).then(|| u64::from(bits).div_ceil(8))
        });
        let scales_keyframe_cap =
            again.map_or_else(|| self.can_scale_keyframe_cap(), |a| a.scales_keyframe_cap);
        let pending_entry = Pending {
            slot,
            frame,
            started,
            submitted,
            presentation,
            after_invalidation,
            idr,
            reencoded: again.is_some(),
            frame_cap_bytes,
            frame_cap_target,
            vbv_bytes,
            scales_keyframe_cap,
            cut_limit: self.cut_limit,
            streams: self.subframe && !idr && !after_invalidation && frame_cap_bytes.is_some(),
            units: None,
            signal,
            measured,
            hdr_metadata: self.hdr_metadata,
            _converted: texture,
        };
        if let Some(worker) = &self.output_thread {
            worker.push_job(output_thread::OutputJob {
                slot,
                frame,
                output: output as usize,
                event: event as isize,
                submitted,
                headroom: self.dynamic_headroom,
            });
        }
        self.pending.push_back(pending_entry);
        if again.is_none() {
            self.next = self
                .next
                .checked_add(1)
                .context("NVENC frame index overflow")?;
        }
        Ok(())
    }
    /// Whether `encoded`, `pending`'s output, goes back to NVENC as a keyframe
    /// instead of to the client: the rule AMF follows
    /// ([`crate::amf::reencodes_cut`]), for an inter frame past the stream's
    /// full-FEC bound (`fec_whole`) that the VBV did not hold, while nothing
    /// submitted after it can reference it (`self.pending.is_empty()`).
    ///
    /// Keeping this invariant prevents >4-FEC-block inter frames from leaving
    /// without full parity (where a single lost packet corrupts references and
    /// triggers a multi-frame recovery freeze); at high refresh rates when the
    /// GPU already has the next frame in flight, `pending.is_empty()` is false
    /// so back-to-back double-encodes never stack, and D3D12/async sessions
    /// submit the replacement IDR without blocking the stream thread (with
    /// [`KeyframeCapScale`] tightening VBV if the re-encoded IDR overshoots).
    pub(super) fn reencodes(&self, pending: &Pending, encoded: &Encoded) -> bool {
        !self.subframe
            && crate::amf::reencodes_cut(
                encoded.idr || pending.idr || pending.reencoded,
                encoded.bytes.len() as u64,
                pending.cut_limit,
                self.pending.is_empty(),
            )
    }
    /// Submit `cut`'s input again as a keyframe with its frame number. The
    /// keyframe resets the references, so a later repair names only it.
    pub(super) fn reencode(&mut self, cut: &Pending) -> Result<()> {
        self.submit_frame(
            cut.slot,
            cut._converted.clone(),
            true,
            cut.presentation,
            Some(Again {
                frame: cut.frame,
                started: cut.started,
                frame_cap_bytes: cut.frame_cap_bytes,
                frame_cap_target: cut.frame_cap_target,
                vbv_bytes: cut.vbv_bytes,
                scales_keyframe_cap: cut.scales_keyframe_cap,
            }),
            true,
        )?;
        self.reencoded_cuts += 1;
        Ok(())
    }
}
