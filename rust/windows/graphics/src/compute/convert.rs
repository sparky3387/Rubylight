//! D3D12 compute pointer upload, target allocation and frame conversion dispatch.

use super::*;

/// Prepared pointer upload buffer and copy descriptors for one conversion slot.
pub(super) struct PreparedPointerUploads {
    pub(super) upload_index: usize,
    pub(super) buffer: ID3D12Resource,
    pub(super) copies: Vec<PointerCopy>,
}

/// One staged cursor copy from the converter's upload buffer ring into a
/// newly created pointer texture, recorded on the active conversion slot.
pub(super) struct PointerCopy {
    pub(super) texture: ID3D12Resource,
    pub(super) offset: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pitch: u32,
}

impl Converter {
    /// The pointer shape as a texture on this device, staged for inline upload
    /// on the next conversion slot's command list when it changes.
    pub(crate) fn pointer(&mut self, cursor: &crate::cursor::Cursor) -> Result<ID3D12Resource> {
        self.compute.ensure_active()?;
        self.release_completed();
        if let Some(texture) =
            self.pointers
                .get(cursor.width, cursor.height, cursor.logic, &cursor.pixels)
        {
            return Ok(texture);
        }
        // SAFETY: `self.compute.device` is a live D3D12 device and the texture
        // starts in `COPY_DEST` until the active conversion slot records its
        // `CopyTextureRegion` and transitions it to `NON_PIXEL_SHADER_RESOURCE`.
        unsafe {
            let device = &self.compute.device;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(cursor.width),
                Height: cursor.height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                Alignment: 0,
            };
            let mut texture: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut texture,
            )?;
            let texture = texture.context("no pointer texture")?;
            let pitch = (cursor.width * 4).div_ceil(256) * 256;
            self.pointers.insert(
                cursor.width,
                cursor.height,
                cursor.logic,
                cursor.pixels.clone(),
                texture.clone(),
            );
            self.pointer_epoch = self.pointer_epoch.wrapping_add(1);
            self.pending_pointers.push(PendingPointerUpload {
                texture: texture.clone(),
                width: cursor.width,
                height: cursor.height,
                pitch,
                pixels: cursor.pixels.clone(),
            });
            Ok(texture)
        }
    }

    /// Stage any pending pointer textures into an idle buffer from the
    /// converter's upload ring (matching `compute_menu::menu_upload`).
    /// `self.pending_pointers` stays populated until `submit_slot` commits to
    /// executing the list so a pre-submission error never drops an unexecuted upload.
    pub(super) fn prepare_pointer_uploads(&mut self) -> Result<Option<PreparedPointerUploads>> {
        if self.pending_pointers.is_empty() {
            return Ok(None);
        }
        const PLACEMENT_ALIGN: u64 = 512;
        let mut total_bytes = 0u64;
        let mut copies = Vec::with_capacity(self.pending_pointers.len());
        for pending in &self.pending_pointers {
            let offset = total_bytes.div_ceil(PLACEMENT_ALIGN) * PLACEMENT_ALIGN;
            let size = u64::from(pending.pitch) * u64::from(pending.height);
            total_bytes = offset + size;
            copies.push(PointerCopy {
                texture: pending.texture.clone(),
                offset,
                width: pending.width,
                height: pending.height,
                pitch: pending.pitch,
            });
        }
        let (upload_index, buffer) =
            self.pointer_uploads
                .acquire(&self.compute, total_bytes, "no pointer upload buffer")?;
        // SAFETY: The acquired upload buffer's last copy has finished, it holds
        // `total_bytes`, and each staged copy's `offset + pitch * height` fits.
        unsafe {
            let mut mapped = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut mapped))?;
            for (pending, copy) in self.pending_pointers.iter().zip(&copies) {
                let row = (pending.width * 4) as usize;
                let base = mapped.cast::<u8>().add(copy.offset as usize);
                for y in 0..pending.height as usize {
                    std::ptr::copy_nonoverlapping(
                        pending.pixels.as_ptr().add(y * row),
                        base.add(y * pending.pitch as usize),
                        row.min(pending.pixels.len().saturating_sub(y * row)),
                    );
                }
            }
            buffer.Unmap(0, None);
        }
        Ok(Some(PreparedPointerUploads {
            upload_index,
            buffer,
            copies,
        }))
    }

    /// Record staged pointer texture copies and `COPY_DEST -> NON_PIXEL_SHADER_RESOURCE`
    /// transitions into the open conversion command list before `Dispatch`.
    ///
    /// # Safety
    /// `list` is open on `self.compute.device` and `upload`/`copies` are live
    /// resources prepared by [`Self::prepare_pointer_uploads`].
    pub(super) unsafe fn record_pointer_uploads(
        list: &ID3D12GraphicsCommandList,
        upload: &ID3D12Resource,
        copies: &[PointerCopy],
    ) {
        // SAFETY: Per contract; each `ManuallyDrop` resource ref is dropped immediately
        // after `CopyTextureRegion`, and each texture starts in `COPY_DEST`.
        unsafe {
            for copy in copies {
                let destination = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(copy.texture.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(upload.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: copy.offset,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                Width: copy.width,
                                Height: copy.height,
                                Depth: 1,
                                RowPitch: copy.pitch,
                            },
                        },
                    },
                };
                list.CopyTextureRegion(&destination, 0, 0, 0, &source, None);
                drop(std::mem::ManuallyDrop::into_inner(destination.pResource));
                drop(std::mem::ManuallyDrop::into_inner(source.pResource));
                let mut barriers = [transition(
                    &copy.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )];
                list.ResourceBarrier(&barriers);
                drop_barriers(&mut barriers);
            }
        }
    }
    /// Copy `values` into `slot`'s 256-byte part of the constant buffer.
    ///
    /// # Safety
    /// The slot's last conversion has finished, so the GPU no longer reads it.
    pub(super) unsafe fn write_values(&self, slot: usize) {
        // SAFETY: `mapped` stays mapped for the converter's life and holds `SLOTS` 256-byte
        // slots; the 80 bytes of `values` fit one, and the caller keeps the GPU off it.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.values.as_ptr().cast::<u8>(),
                self.mapped.add(slot * 256),
                std::mem::size_of_val(&self.values),
            );
        }
    }
    /// Order this queue after the capture's copy behind `ready`: on the GPU
    /// when its fence is on this queue's device, else on the CPU.
    pub(super) fn wait_capture(&self, ready: Option<&Ready>) -> Result<()> {
        if let Some(ready) = ready {
            self.compute.wait_ready(ready)?;
        }
        Ok(())
    }
    /// A free output texture's index.
    pub(super) fn target(&mut self) -> Result<usize> {
        for (index, target) in self.targets.iter().enumerate() {
            if target.free()? {
                return Ok(index);
            }
        }
        if self.targets.len() >= self.max_targets {
            // AMF can release its surface reference just before its GPU
            // completion signal. Wait for such a target instead of declaring
            // the bounded pool exhausted and triggering keyframe recovery.
            if let Some((index, target)) = self
                .targets
                .iter()
                .enumerate()
                .find(|(_, target)| Arc::strong_count(&target.texture) == 1)
            {
                wait_fence(&target.fence, target.last()).inspect_err(|_| self.compute.retire())?;
                return Ok(index);
            }
            bail!("compute conversion queue reached its bounded limit");
        }
        // SAFETY: `compute.device` is a live D3D12 device and the description and out-parameter
        // outlive the call.
        unsafe {
            let mut texture: Option<ID3D12Resource> = None;
            self.compute
                .device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(self.width),
                        Height: self.height,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: self.layout.texture_format(),
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        Alignment: 0,
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut texture,
                )
                .context("YUV texture on the compute device")?;
            let texture = texture.context("no YUV texture")?;
            crate::amf::gpu::set_resource_state(&texture, D3D12_RESOURCE_STATE_COMMON)?;
            let index = self.targets.len();
            self.targets.push(Target {
                texture: Arc::new(texture),
                fence: self.compute.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                value: 0,
            });
            self.create_target_uavs(index);
            Ok(index)
        }
    }
    /// Write the permanent UAV descriptor(s) for `self.targets[index]` at
    /// `TARGET_UAV_BASE + index * 2`.
    ///
    /// # Safety
    /// `index < self.targets.len()` and `self.targets[index]` is freshly created
    /// (not referenced by any in-flight command list yet).
    unsafe fn create_target_uavs(&self, index: usize) {
        let device = &self.compute.device;
        let target = &self.targets[index].texture;
        // SAFETY: `self.heap` is live on `device` and holds `MAX_TARGETS * 2` descriptors past
        // `TARGET_UAV_BASE`.
        unsafe {
            let cpu = self.heap.GetCPUDescriptorHandleForHeapStart();
            for (plane, &uav_format) in self.layout.uav_formats().iter().enumerate() {
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + (TARGET_UAV_BASE + index * 2 + plane) * self.increment as usize,
                };
                device.CreateUnorderedAccessView(
                    target.as_ref(),
                    None,
                    Some(&texture_uav(uav_format, plane as u32)),
                    handle,
                );
            }
        }
    }
    /// Update `slot`'s source (`at(0)`) and pointer (`at(1)`) SRVs only when
    /// the resource, format or cache epoch changed.
    ///
    /// # Safety
    /// `slot` is idle on the GPU and `source`/`pointer` live on `self.compute.device`.
    pub(super) unsafe fn update_input_srvs(
        &mut self,
        slot: usize,
        source: &ID3D12Resource,
        format: DXGI_FORMAT,
        pointer: Option<&ID3D12Resource>,
    ) {
        let cache_epoch = self.compute.cache_epoch.load(Ordering::Acquire);
        let source_key = (source.as_raw() as usize, format.0, cache_epoch);
        let pointer_key = (
            pointer.map_or(0, |p| p.as_raw() as usize),
            if pointer.is_some() {
                self.pointer_epoch
            } else {
                0
            },
        );
        // SAFETY: `self.heap` is live on `device` and the caller waited for `slot` to finish.
        unsafe {
            let device = &self.compute.device;
            let cpu = self.heap.GetCPUDescriptorHandleForHeapStart();
            let at = |index: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: cpu.ptr + (slot * VIEWS + index) * self.increment as usize,
            };
            if self.slots[slot].source_srv != Some(source_key) {
                device.CreateShaderResourceView(source, Some(&texture_srv(format)), at(0));
                self.slots[slot].source_srv = Some(source_key);
            }
            if self.slots[slot].pointer_srv != Some(pointer_key) {
                device.CreateShaderResourceView(
                    pointer,
                    Some(&texture_srv(DXGI_FORMAT_R8G8B8A8_UNORM)),
                    at(1),
                );
                self.slots[slot].pointer_srv = Some(pointer_key);
            }
        }
    }
    /// Convert `source` (an RGB texture opened on this device) into a new
    /// YUV texture. The values follow the D3D11 converter's constants.
    pub fn convert(
        &mut self,
        source: &ID3D12Resource,
        format: DXGI_FORMAT,
        pointer: Option<&ID3D12Resource>,
        image: &crate::capture::GpuImage,
    ) -> Result<Converted> {
        self.compute.ensure_active()?;
        self.release_completed();
        validate_colour_input(&self.values)?;
        let ready = image.ready.as_ref();
        let index = self.target()?;
        let target = self.targets[index].texture.clone();
        // AMF updates this private data when it reads a submitted texture. Its
        // native surface release and completion fence make the selected target
        // free; neither returns its resource state to COMMON.
        let state = crate::amf::gpu::resource_state(&target)?;
        ensure_compute_texture_state(state)?;
        let slot = self.slot;
        self.slot = (self.slot + 1) % SLOTS;
        self.compute.wait(self.slots[slot].last())?;
        self.slots[slot].capture = None;
        self.reset_hdr_stats(slot);
        let (entry, block) = self.layout.menu_entry(self.packs_chroma, self.values[11]);
        let menu = self.menu_pass(slot, entry, 0, self.layout.uav_count(), block)?;
        let pointer_uploads = self.prepare_pointer_uploads()?;
        let focus_active = self
            .focus
            .as_deref()
            .is_some_and(|focus| focus.settings.is_some());
        if !focus_active && self.yuv.is_none() {
            let root = root_signature(&self.compute.device, 0, self.layout.uav_count())?;
            let convert = pipeline(&self.compute.device, &root, self.layout.shader_entry())?;
            self.yuv = Some((root, convert));
        }
        // SAFETY: The slot's last conversion has finished (waited above), so its constants and
        // views may be rewritten, and every view and barrier names a live resource on this device.
        unsafe {
            self.write_values(slot);
            self.slots[slot].planar_view = None;
            self.update_input_srvs(slot, source, format, pointer);
            let gpu = self.heap.GetGPUDescriptorHandleForHeapStart();
            let Slot {
                allocator, list, ..
            } = &self.slots[slot];
            let focus = self
                .focus
                .as_deref()
                .filter(|focus| focus.settings.is_some());
            let (root, convert) = match focus {
                Some(focus) => (&focus.root, &focus.convert),
                None => {
                    let (root, convert) = self.yuv.as_ref().expect("YUV pipeline ensured above");
                    (root, convert)
                }
            };
            allocator.Reset()?;
            list.Reset(allocator, convert)?;
            if let Some(uploads) = &pointer_uploads {
                Self::record_pointer_uploads(list, &uploads.buffer, &uploads.copies);
            }
            if let Some(menu) = &menu {
                menu.copy(list);
            }
            let mut barriers = [transition(
                target.as_ref(),
                state,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )];
            list.ResourceBarrier(&barriers);
            drop_barriers(&mut barriers);
            list.SetComputeRootSignature(root);
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootConstantBufferView(
                0,
                self.constants.GetGPUVirtualAddress() + (slot * 256) as u64,
            );
            let target_uav = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: gpu.ptr + ((TARGET_UAV_BASE + index * 2) * self.increment as usize) as u64,
            };
            let table = |which: usize| {
                if which == 2 {
                    target_uav
                } else {
                    D3D12_GPU_DESCRIPTOR_HANDLE {
                        ptr: gpu.ptr + ((slot * VIEWS + which) * self.increment as usize) as u64,
                    }
                }
            };
            list.SetComputeRootDescriptorTable(1, table(0));
            list.SetComputeRootDescriptorTable(2, target_uav);
            if let Some(focus) = focus {
                focus.bind(list);
            }
            let (groups_x, groups_y) = self.layout.dispatch_groups_for(
                self.width,
                self.height,
                self.packs_chroma,
                self.values[11],
            );
            list.Dispatch(groups_x, groups_y, 1);
            if let Some(focus) = focus {
                focus.record(list, slot);
            }
            if let Some(menu) = &menu {
                menu.record(list, self.constants.GetGPUVirtualAddress(), slot, table);
            }
            let mut barriers = [transition(
                target.as_ref(),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )];
            list.ResourceBarrier(&barriers);
            drop_barriers(&mut barriers);
            list.Close()?;
        }
        // The slot's previous conversion has finished (waited above), so its
        // inputs can go; this one's stay until the slot comes round again.
        self.slots[slot].inputs = [
            Some(source.clone()),
            pointer.cloned(),
            menu.as_ref().map(|menu| menu.texture.clone()),
        ];
        self.slots[slot].capture = Some(image.clone());
        self.slots[slot].outputs.clear();
        self.slots[slot].waits.clear();
        if let Some(ready) = ready {
            self.slots[slot].waits.push(ready.fence.clone());
        }
        self.slots[slot].pointer_uploads.clear();
        if let Some(uploads) = &pointer_uploads {
            for copy in &uploads.copies {
                self.slots[slot].pointer_uploads.push(copy.texture.clone());
            }
        }
        // The capture's copy into `source` may still be waiting for DWM.
        let ordered = self
            .compute
            .ensure_active()
            .and_then(|()| self.wait_capture(ready));
        let Slot { fence, list, .. } = &mut self.slots[slot];
        let (compute, overlay, pointer_uploads_ring, pending_pointers) = (
            &self.compute,
            &mut self.menu,
            &mut self.pointer_uploads,
            &mut self.pending_pointers,
        );
        let pointer_upload_index = pointer_uploads.as_ref().map(|uploads| uploads.upload_index);
        let fence = submit_slot(
            fence,
            ordered,
            || {
                overlay.submitting(menu.as_ref());
                if let Some(upload_index) = pointer_upload_index {
                    pointer_uploads_ring.submitting(upload_index);
                    pending_pointers.clear();
                }
            },
            || compute.execute(list).inspect_err(|_| compute.retire()),
        )?;
        if let Some(upload_index) = pointer_upload_index {
            self.pointer_uploads.mark_submitted(upload_index, fence);
        }
        if let Some(menu) = &menu {
            self.menu_submitted(menu, fence);
        }
        // Only now, so a failed wait or submission leaves the age reset pending.
        if let Some(focus) = self.focus.as_deref_mut() {
            focus.recorded(slot);
        }
        if let Some(ready) = ready {
            ready.read_by(&self.compute, fence)?;
        }
        // The encoder's signal for this texture, after the conversion.
        let target = &mut self.targets[index];
        let value = target.last() + 1;
        // SAFETY: `queue` and `target.fence` were created on the same D3D12 device and outlive the
        // call.
        unsafe {
            self.compute
                .queue
                .Signal(&target.fence, value)
                .inspect_err(|_| self.compute.retire())?;
        }
        target.value = value;
        let converted = Converted {
            texture: target.texture.clone(),
            fence: target.fence.clone(),
            value: target.value,
            conversion: fence,
        };
        self.queue_hdr_stats(slot, fence);
        Ok(converted)
    }
}

#[cfg(test)]
mod upload_ring_tests {
    use super::{SLOTS, UploadPick, pick_upload};

    #[test]
    fn upload_ring_avoids_blocking_while_slots_remain_available() {
        let completed = |fence: u64| fence <= 10;
        // Empty ring pushes without waiting.
        assert_eq!(pick_upload(&[], 4096, SLOTS, completed), UploadPick::Push);
        // Active slot 0 (`fence == 11`) forces a push into slot 1 rather than waiting.
        assert_eq!(
            pick_upload(&[(4096, 11)], 4096, SLOTS, completed),
            UploadPick::Push
        );
        // Slot 0 completed (`fence == 10`), slot 1 active -> reuses smallest fitting completed slot.
        assert_eq!(
            pick_upload(&[(8192, 9), (4096, 10), (4096, 12)], 4096, SLOTS, completed),
            UploadPick::Reuse(1)
        );
        // Completed undersized buffer is replaced in place without waiting on active slots.
        assert_eq!(
            pick_upload(&[(2048, 8), (4096, 11)], 4096, SLOTS, completed),
            UploadPick::Replace(0)
        );
        // Only when all SLOTS buffers are still in flight does the ring wait on the oldest fence.
        assert_eq!(
            pick_upload(
                &[(4096, 14), (4096, 12), (4096, u64::MAX), (4096, 13)],
                4096,
                SLOTS,
                completed
            ),
            UploadPick::Wait(1)
        );
    }
}
