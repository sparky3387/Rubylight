//! Per-surface DMA-BUF Vulkan imports for `VaapiMap`, kept while the decoder's VA-API pool lasts.
//! Each surface is imported once on first use as ONE combined multiplane Vulkan image (two
//! planes for 4:2:0 NV12/P010, or one interleaved plane for 4:4:4 VUYA/VUYX/XV30) and reused
//! across subsequent frames of that surface without re-exporting DMA-BUFs or recreating images.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::*;
use crate::dmabuf::{self, Descriptor, FramesRef, SurfaceCache, CACHE_LIMIT};

/// Monotonic pool generation assigned to each VA-API surface pool in `SurfaceImports`.
static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);

unsafe extern "C" {
    fn av_mallocz(size: usize) -> *mut c_void;
    fn av_free(pointer: *mut c_void);
    fn av_buffer_ref(reference: *const AVBufferRef) -> *mut AVBufferRef;
    /// libavutil/buffer.h (the size a `size_t` since FFmpeg 5); not in the bindings.
    fn av_buffer_create(
        data: *mut u8,
        size: usize,
        free: Option<unsafe extern "C" fn(*mut c_void, *mut u8)>,
        opaque: *mut c_void,
        flags: c_int,
    ) -> *mut AVBufferRef;
}

/// Pure-Rust lock paired with `AVVulkanFramesContext::{lock_frame, unlock_frame}`, removing
/// any dependency on libavutil's private `AVVkFrameInternal` layout.
#[derive(Default)]
struct FrameLock {
    locked: Mutex<bool>,
    released: Condvar,
}

impl FrameLock {
    fn acquire(&self) {
        let mut locked = self.locked.lock().unwrap_or_else(|e| e.into_inner());
        while *locked {
            locked = self.released.wait(locked).unwrap_or_else(|e| e.into_inner());
        }
        *locked = true;
    }

    fn release(&self) {
        let mut locked = self.locked.lock().unwrap_or_else(|e| e.into_inner());
        *locked = false;
        self.released.notify_one();
    }

    fn with<R>(&self, f: impl FnOnce() -> R) -> R {
        struct Guard<'a>(&'a FrameLock);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.release();
            }
        }
        self.acquire();
        let _guard = Guard(self);
        f()
    }
}

/// The renderer's device as the imports use it: its own functions, as `Planes` loads them.
struct ImportDevice {
    instance: ash::Instance,
    physical_device: vk::PhysicalDevice,
    device: ash::Device,
    memory_fd: ash::khr::external_memory_fd::Device,
    /// The property flags of each of the device's memory types.
    memory_types: Vec<vk::MemoryPropertyFlags>,
    /// SDL's queue mutex, taken around `vkDeviceWaitIdle` when draining retired imports on teardown.
    sdl_lock: *mut SDL_Mutex,
    /// Queue family index used for VA-API <-> Vulkan ownership transfers:
    /// `VK_QUEUE_FAMILY_FOREIGN_EXT` when `VK_EXT_queue_family_foreign` is enabled on the SDL
    /// device (required for unproven foreign producers), else `VK_QUEUE_FAMILY_EXTERNAL`.
    external_queue_family: u32,
}

// SAFETY: `ImportDevice` is built once by `of` and only ever used through `&self` — no
// method mutates it, so sharing it cannot race a writer: `instance`, `physical_device`,
// `device` and `memory_fd` are ash handle/function-table wrappers (already `Send`+`Sync`,
// as `SharedDevice`'s identical fields are), every call on them acts on a distinct object
// the caller supplies, `sdl_lock` is SDL's recursive mutex, and `memory_types` is written
// once at construction and read afterwards.
unsafe impl Send for ImportDevice {}
unsafe impl Sync for ImportDevice {}

impl ImportDevice {
    /// # Safety
    /// `gpu` is the renderer's live SDL GPU device, made with `MAP_EXTENSIONS`
    /// (`map_device_context` checked them).
    unsafe fn of(gpu: *mut SDL_GPUDevice) -> Result<Self, String> {
        // SAFETY: Caller guarantees `gpu` is a live SDL GPU device with Vulkan sharing properties.
        unsafe {
            let sdl = SdlVulkan::of_device(gpu)?;
            let props = SDL_GetGPUDeviceProperties(gpu);
            let extensions = super::Extensions(
                SDL_GetNumberProperty(props, super::EXTENSIONS_PROPERTY.as_ptr(), 0) as u32,
            );
            let external_queue_family = if extensions.has_foreign_queue() {
                vk::QUEUE_FAMILY_FOREIGN_EXT
            } else {
                vk::QUEUE_FAMILY_EXTERNAL
            };
            let instance = ash::Instance::load(
                &ash::StaticFn {
                    get_instance_proc_addr: zero_copy::get_instance_proc_addr()?,
                },
                sdl.instance,
            );
            let device = ash::Device::load(instance.fp_v1_0(), sdl.device);
            let memory_fd = ash::khr::external_memory_fd::Device::new(&instance, &device);
            let memory = instance.get_physical_device_memory_properties(sdl.physical_device);
            let memory_types = memory.memory_types[..memory.memory_type_count as usize]
                .iter()
                .map(|kind| kind.property_flags)
                .collect();
            Ok(Self {
                instance,
                physical_device: sdl.physical_device,
                device,
                memory_fd,
                memory_types,
                sdl_lock: sdl.lock,
                external_queue_family,
            })
        }
    }

    /// Whether the driver imports a DMA-BUF of `modifier` as a `format` image with `usage` and
    /// `flags` (the copy reads it as TRANSFER_SRC; sampling needs SAMPLED plus `MUTABLE_FORMAT`
    /// with a non-empty `VkImageFormatListCreateInfo` per `VUID-02313`), as hwcontext_vulkan asks
    /// before its own import; creating one it does not would be undefined.
    unsafe fn check_importable(
        &self,
        format: vk::Format,
        modifier: u64,
        usage: vk::ImageUsageFlags,
        flags: vk::ImageCreateFlags,
    ) -> Result<(), String> {
        let mut drm = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
            .drm_format_modifier(modifier)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut format_list = if flags.contains(vk::ImageCreateFlags::MUTABLE_FORMAT) {
            let Some(view_formats) = compatible_view_formats(format) else {
                return Err(format!(
                    "no compatible plane view format list for mutable DRM-modifier format {}",
                    format.as_raw()
                ));
            };
            Some(vk::ImageFormatListCreateInfo::default().view_formats(view_formats))
        } else {
            None
        };
        let mut info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .flags(flags)
            .push_next(&mut external)
            .push_next(&mut drm);
        if let Some(list) = format_list.as_mut() {
            info = info.push_next(list);
        }
        let mut external_properties = vk::ExternalImageFormatProperties::default();
        let mut properties = vk::ImageFormatProperties2::default().push_next(&mut external_properties);
        // SAFETY: `self.instance` and `self.physical_device` are valid Vulkan handles.
        unsafe {
            self.instance
                .get_physical_device_image_format_properties2(self.physical_device, &info, &mut properties)
        }
        .map_err(|e| format!("the driver does not import Vulkan format {} DMA-BUFs of modifier {modifier:#x} ({e})", format.as_raw()))?;
        if !external_properties
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        {
            return Err(format!("the driver cannot import Vulkan format {} DMA-BUFs of modifier {modifier:#x}", format.as_raw()));
        }
        Ok(())
    }

    /// `modifier`'s memory-plane count and tiling features for `format`, from the driver's
    /// modifier list for the format; none when it lists no such modifier (`modifier_combined_import`).
    fn modifier_properties(&self, format: vk::Format, modifier: u64) -> Option<vk::DrmFormatModifierPropertiesEXT> {
        // SAFETY: `self.instance` and `self.physical_device` are valid Vulkan handles.
        unsafe {
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
            let mut properties = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.physical_device, format, &mut properties);
            let count = list.drm_format_modifier_count as usize;
            if count == 0 {
                return None;
            }
            let mut modifiers = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
            let mut list = vk::DrmFormatModifierPropertiesListEXT::default().drm_format_modifier_properties(&mut modifiers);
            let mut properties = vk::FormatProperties2::default().push_next(&mut list);
            self.instance.get_physical_device_format_properties2(self.physical_device, format, &mut properties);
            modifiers.into_iter().find(|properties| properties.drm_format_modifier == modifier)
        }
    }

    /// What the driver lists for `modifier` in `format` (`modifier_properties`), as plain
    /// values: unlisted when it lists no such modifier.
    fn modifier_info(&self, format: vk::Format, modifier: u64) -> dmabuf::ModifierProperties {
        match self.modifier_properties(format, modifier) {
            Some(properties) => dmabuf::ModifierProperties {
                plane_count: Some(properties.drm_format_modifier_plane_count),
                transfer_src: properties.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::TRANSFER_SRC),
                sampled_image: properties.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE),
            },
            None => dmabuf::ModifierProperties::UNLISTED,
        }
    }

    /// How the surface may be imported as one combined image (`dmabuf::modifier_combined_import`):
    /// the descriptor's modifier matched exactly against the driver's modifier list for
    /// the combined format, whose plane count must be the layers' count, so a
    /// modifier the driver does not list there is refused here instead of becoming
    /// a misplaced image.
    fn modifier_plan(&self, format: vk::Format, modifier: u64, plane_count: u32, want_sampled: bool) -> Result<dmabuf::CombinedImportKind, String> {
        let import_properties = self.modifier_info(format, modifier);
        dmabuf::modifier_combined_import(modifier, modifier, plane_count, import_properties, want_sampled)
    }

    /// Waits up to `COPY_WAIT` for each of `frame`'s semaphores to reach its value, the last
    /// copy's signal: then the GPU no longer reads its images.
    unsafe fn wait(&self, frame: &FrameNow) -> bool {
        let mut semaphores = [vk::Semaphore::null(); 4];
        let mut values = [0u64; 4];
        let mut count = 0usize;
        for index in 0..frame.sem.len().min(4) {
            if frame.sem[index] != vk::Semaphore::null() {
                semaphores[count] = frame.sem[index];
                values[count] = frame.sem_value[index];
                count += 1;
            }
        }
        // SAFETY: Caller guarantees `frame` holds valid timeline semaphores for `self.device`.
        count == 0
            || unsafe {
                self.device.wait_semaphores(
                    &vk::SemaphoreWaitInfo::default()
                        .semaphores(&semaphores[..count])
                        .values(&values[..count]),
                    COPY_WAIT.as_nanos() as u64,
                )
            }
            .is_ok()
    }

    /// Non-blocking check whether every timeline semaphore recorded in `sem`/`sem_value` has
    /// reached its target value.
    unsafe fn semaphores_completed(&self, sem: &[vk::Semaphore; 4], values: &[u64; 4], count: usize) -> bool {
        for index in 0..count.min(4) {
            if sem[index] == vk::Semaphore::null() {
                continue;
            }
            // SAFETY: Caller guarantees `sem[index]` is a live timeline semaphore of `self.device`.
            match unsafe { self.device.get_semaphore_counter_value(sem[index]) } {
                Ok(current) if current >= values[index] => {}
                _ => return false,
            }
        }
        true
    }

    /// Waits for `self.device` to become idle under SDL's queue lock (required by Vulkan external
    /// synchronization rules for `vkDeviceWaitIdle`).
    unsafe fn wait_device_idle(&self) -> bool {
        // SAFETY: `self.sdl_lock` is SDL's recursive queue mutex and `self.device` is live.
        unsafe {
            SDL_LockMutex(self.sdl_lock);
            let idle = self.device.device_wait_idle().is_ok();
            SDL_UnlockMutex(self.sdl_lock);
            idle
        }
    }
}

/// Compatible view formats for `VkImageFormatListCreateInfo` when creating a mutable DRM-modifier
/// multi-planar image (`VUID-02313`, `VUID-02353`).
pub(super) fn compatible_view_formats(format: vk::Format) -> Option<&'static [vk::Format]> {
    const NV12: [vk::Format; 3] = [
        vk::Format::G8_B8R8_2PLANE_420_UNORM,
        vk::Format::R8_UNORM,
        vk::Format::R8G8_UNORM,
    ];
    const P010: [vk::Format; 3] = [
        vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
        vk::Format::R16_UNORM,
        vk::Format::R16G16_UNORM,
    ];
    match format {
        vk::Format::G8_B8R8_2PLANE_420_UNORM => Some(&NV12),
        vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16 => Some(&P010),
        _ => None,
    }
}

/// Candidate `VkImageCreateFlags` for sampling a combined VA-API import in place: creating
/// single-plane views (`R8`/`R8G8` or `R16`/`R16G16`) of a multi-planar image requires
/// `MUTABLE_FORMAT` (`VUID-VkImageViewCreateInfo-image-01583`/`01762`), with `EXTENDED_USAGE`
/// preferred when supported and never `DISJOINT` (the combined import binds one DMA-BUF object).
fn combined_sampled_create_flags(plane_count: u32) -> &'static [vk::ImageCreateFlags] {
    const MULTIPLANE: [vk::ImageCreateFlags; 2] = [
        vk::ImageCreateFlags::from_raw(
            vk::ImageCreateFlags::MUTABLE_FORMAT.as_raw()
                | vk::ImageCreateFlags::EXTENDED_USAGE.as_raw(),
        ),
        vk::ImageCreateFlags::MUTABLE_FORMAT,
    ];
    const SINGLE_PLANE: [vk::ImageCreateFlags; 1] = [vk::ImageCreateFlags::empty()];
    if plane_count > 1 {
        &MULTIPLANE
    } else {
        &SINGLE_PLANE
    }
}

/// The Vulkan format of the ONE combined image for a surface whose exported layers are
/// `layer_formats` (DRM fourccs, in layer order): the multiplane combo FFmpeg's
/// `vk_formats_list` (hwcontext_vulkan.c) names for the layers' software format —
/// NV12's R8 + GR88 as `G8_B8R8_2PLANE_420_UNORM`, P010's R16 + GR1616 (`GR32`) as
/// `G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16` — or, for a single layer, that layer's
/// own single-plane format unchanged (`layer_format`). Any other combination is
/// refused visibly: a chroma order this presenter does not read (RG88/RG1616) is
/// not silently swapped into place.
fn combined_format(layer_formats: &[u32]) -> Result<vk::Format, String> {
    use super::vaapi_cuda::{layer_format, DRM_FORMAT_GR1616, DRM_FORMAT_R16};
    match layer_formats {
        [luma, chroma] if *luma == dmabuf::DRM_FORMAT_R8 && *chroma == dmabuf::DRM_FORMAT_GR88 => Ok(vk::Format::G8_B8R8_2PLANE_420_UNORM),
        [luma, chroma] if *luma == DRM_FORMAT_R16 && *chroma == DRM_FORMAT_GR1616 => Ok(vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16),
        [single] => layer_format(*single).ok_or_else(|| format!("no combined Vulkan format for the single layer {single:#010x}")),
        layers => Err(format!("no combined Vulkan format for {} layers {layers:#010x?}", layers.len())),
    }
}

/// One surface's import: one combined multiplane image (slot 0 of the frame) with its
/// imported memory (a `dup` of the single object's DMA-BUF) and a timeline semaphore,
/// in an AVVkFrame FFmpeg's frame lock works on. Mapped frames of the surface share it
/// (`Lent`); it goes when the cache and the last of them let go, which is when no copy
/// reads it (`Drop`).
struct CachedImport {
    vulkan: Arc<ImportDevice>,
    frame: *mut VkFrame,
    /// The image was made to be sampled too (`SAMPLED`), as the driver takes the combined
    /// format and modifier with that usage; else it is only copied from.
    sampled: bool,
    /// The picture's size, for the image extent (plane 0 of a multiplane image).
    size: (u32, u32),
    /// Memory planes of the one combined image: one per descriptor layer.
    plane_count: u32,
    /// Each plane's `(offset, pitch)` from the descriptor, for test diagnostics.
    #[cfg(test)]
    layouts: Vec<(u64, u64)>,
    /// The descriptor modifier and combined Vulkan format the image was created with,
    /// for the mapped test's ANV layout diagnostic.
    #[cfg(test)]
    modifier: u64,
    #[cfg(test)]
    format: vk::Format,
    /// A test-only `dup` of the exported object's DMA-BUF, for the raw-memory diagnostic:
    /// the import's own copy is owned by Vulkan, this one is ours to `pread`.
    #[cfg(test)]
    diagnostic_fd: Option<c_int>,
    /// Generation of the VA-API surface pool this import belongs to, so `Planes` evicts stale
    /// wrapped textures across pool reopens at the same resolution.
    pool_id: u64,
    /// Active `Lent` mapped frames currently holding this `AVVkFrame` across threads.
    /// `SurfaceImports::map` reuses a cached import only when `lent == 0` (avoiding a data race
    /// if FFmpeg emits a duplicate frame of the same `VASurfaceID`, e.g. AV1 `show_existing_frame`).
    lent: AtomicUsize,
    /// Cross-thread lock for FFmpeg `lock_frame`/`unlock_frame`, `Lent::drop`, and reuse updates.
    lock: FrameLock,
}

// SAFETY: The frame is used by one picture at a time: a surface comes back from the decoder,
// and its import is handed out again, only once every frame mapped from it was freed (each one
// holds the surface, `Lent`); FFmpeg's reference counts order those uses across threads.
unsafe impl Send for CachedImport {}
unsafe impl Sync for CachedImport {}

impl CachedImport {
    /// Imports `descriptor`, an exported two-plane 4:2:0 (`import_layers`) or single-layer 4:4:4
    /// (`import_interleaved_layer`) surface of a `width` x `height` picture as ONE combined
    /// multiplane image: `combined_format` of the layers' DRM formats, extent the coded size,
    /// one explicit plane layout per descriptor layer (its offset and pitch), created with
    /// the descriptor's one modifier (`objects[0]`, `dmabuf::combined_import`), its memory
    /// imported once from a `dup` of that object's DMA-BUF, dedicated where the driver
    /// prefers it, bound at 0 (the offsets are in the layouts; a multi-plane image binds
    /// once per memory plane, as FFmpeg's `vulkan_map_from_drm_frame_desc` binds the planes
    /// of a multi-plane layer).
    ///
    /// One image per layer cannot represent a tiled VA surface: the descriptor modifier
    /// describes the whole picture (two memory planes for NV12 Y-tiling) — on a split GR88
    /// image ANV/iHD misplaces the chroma data (samples at even byte positions, complements
    /// at the odd ones, in the mapped-VAAPI diagnostic), and a split image created with the
    /// linear modifier reads the tiled memory as linear, garbling both planes. The combined
    /// multiplane image is the format FFmpeg's `vk_formats_list` names for these layers'
    /// software formats (NV12 as `G8_B8R8_2PLANE_420_UNORM` with R8/R8G8 per-plane
    /// fallbacks, P010 as `G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16` with R16/R16G16), and
    /// the shape its multi-plane Vulkan pictures and the native decode output already use:
    /// sampled and copied through per-plane views and aspects (`PLANE_0`/`PLANE_1`) of the
    /// one image. Like FFmpeg's DMA-BUF sync mapping (`vulkan_map_from_drm_frame_sync` with
    /// `AV_HWFRAME_MAP_READ` only), a real UNDEFINED -> GENERAL transition is submitted
    /// on the renderer's queue and fence-waited before the import is lent, with
    /// read-only `SHADER_SAMPLED_READ` destination access (`transition_imported`,
    /// `sample_state::import_map_transition`), and the image is then stored in GENERAL
    /// with that read access, externally owned as before. The read access is the
    /// discriminator the NUC diagnostic convicts: transitioning truthfully out of
    /// UNDEFINED at the first acquire read 0/128 matching rows, executing the transition
    /// with `MEMORY_READ | MEMORY_WRITE` destination access first (the 83f60e1 shape,
    /// FFmpeg's no-sync `prepare_frame` fallback) discarded the surface VA-API wrote just
    /// the same (128/128 to 0/128), while a merely claimed GENERAL read bit-perfect —
    /// Mesa destroys imported contents on a write-access transition out of UNDEFINED
    /// (Vulkan-Docs#2652), so FFmpeg's sync path never writes there. Every later acquire
    /// (the presenter's copy or sampler) thereafter claims GENERAL truthfully.
    ///
    /// # Safety
    /// `descriptor`'s descriptors are open.
    #[allow(clippy::too_many_arguments)]
    unsafe fn new(
        vulkan: &Arc<ImportDevice>,
        descriptor: &Descriptor,
        width: u32,
        height: u32,
        ten_bit: bool,
        interleaved: bool,
        sample: bool,
        pool_id: u64,
    ) -> Result<Self, String> {
        // SAFETY: Caller guarantees `descriptor`'s file descriptors are open and `vulkan` is live.
        unsafe {
            // The one combined plan for the whole surface (`dmabuf::combined_import`): the
            // descriptor's modifier, one object, one layout per layer.
            let plan = dmabuf::combined_import(descriptor)?;
            let format = if interleaved {
                import_interleaved_layer(descriptor, ten_bit)?
            } else {
                // Validates the two layers against the picture's depth; the image takes
                // their combined multiplane format, not the per-layer formats.
                import_layers(descriptor, ten_bit)?;
                let layer_formats: Vec<u32> = descriptor.layers[..descriptor.num_layers as usize].iter().map(|layer| layer.drm_format).collect();
                combined_format(&layer_formats)?
            };
            // Sampled in place only for 4:2:0 when the driver takes the combined format with
            // SAMPLED usage and the required mutable-format flags for per-plane views, and lists
            // the descriptor modifier for it, at the layers' plane count, with the sampled tiling
            // feature (`modifier_plan`, which never samples an Intel-tiled surface in place —
            // routing keyed off the descriptor modifier, as before): a surface it does not (and
            // all interleaved 4:4:4 surfaces) is copied from.
            let sampled_flags = if !interleaved
                && sample
                && vulkan
                    .modifier_plan(format, plan.modifier, plan.plane_count, true)
                    .is_ok_and(|kind| kind == dmabuf::CombinedImportKind::Sample)
            {
                let sampled_usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::SAMPLED;
                combined_sampled_create_flags(plan.plane_count)
                    .iter()
                    .copied()
                    .find(|&flags| vulkan.check_importable(format, plan.modifier, sampled_usage, flags).is_ok())
            } else {
                None
            };
            let sampled = sampled_flags.is_some();
            let create_flags = sampled_flags.unwrap_or_else(vk::ImageCreateFlags::empty);
            let usage = if sampled {
                vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::SAMPLED
            } else {
                vk::ImageUsageFlags::TRANSFER_SRC
            };
            // Exact-match the one import modifier against the driver's modifier list for the
            // combined format: unlisted, wrong-plane-count or non-transferable modifiers are
            // refused here (visible in the log, then FFmpeg maps the picture) instead of
            // becoming an image that reads as garbage.
            vulkan.modifier_plan(format, plan.modifier, plan.plane_count, false)?;
            vulkan.check_importable(format, plan.modifier, vk::ImageUsageFlags::TRANSFER_SRC, vk::ImageCreateFlags::empty())?;
            let layouts: Vec<vk::SubresourceLayout> = plan.planes[..plan.plane_count as usize]
                .iter()
                .map(|&(offset, pitch)| vk::SubresourceLayout { offset, size: 0, row_pitch: pitch, array_pitch: 0, depth_pitch: 0 })
                .collect();
            // Shown by the mapped-VAAPI test (`stream::vulkan_tests_unix`): the descriptor
            // values this image is created from, against FFmpeg's
            // `vulkan_map_from_drm_frame_desc`, which receives the same numbers.
            #[cfg(test)]
            eprintln!(
                "nightjar-diag: VAAPI import: descriptor num_objects={} num_layers={} object.fd={} object.size={} modifier={:#x} combined_vk_format={} extent={width}x{height} planes={} layouts={:?} sampled={sampled} usage={:#x}",
                descriptor.num_objects,
                descriptor.num_layers,
                descriptor.objects[plan.object_index].fd,
                descriptor.objects[plan.object_index].size,
                plan.modifier,
                format.as_raw(),
                plan.plane_count,
                &plan.planes[..plan.plane_count as usize],
                usage.as_raw(),
            );
            let frame = alloc_frame();
            if frame.is_null() {
                return Err("FFmpeg cannot allocate a Vulkan frame".into());
            }
            // Test builds keep their own dup of the object fd (see `diagnostic_fd`):
            // made from the descriptor's fd here, before the export's fds are closed.
            #[cfg(test)]
            let diagnostic_fd = {
                let duped = libc::dup(descriptor.objects[plan.object_index].fd);
                (duped >= 0).then_some(duped)
            };
            // From here on, `Drop` destroys what was made if a later step fails.
            let import = Self {
                vulkan: vulkan.clone(),
                frame,
                sampled,
                size: (width, height),
                plane_count: plan.plane_count,
                #[cfg(test)]
                layouts: plan.planes[..plan.plane_count as usize].to_vec(),
                #[cfg(test)]
                modifier: plan.modifier,
                #[cfg(test)]
                format,
                #[cfg(test)]
                diagnostic_fd,
                pool_id,
                lent: AtomicUsize::new(0),
                lock: FrameLock::default(),
            };
            let device = &vulkan.device;
            let mut vkf = frame_fields(frame);
            *vkf.tiling = vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT;
            let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(plan.modifier)
                .plane_layouts(&layouts);
            // Every plane layout the descriptor carries, for the combined format.
            explicit.drm_format_modifier_plane_count = plan.plane_count;
            let mut external = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut format_list = if create_flags.contains(vk::ImageCreateFlags::MUTABLE_FORMAT) {
                let view_formats = compatible_view_formats(format).ok_or_else(|| {
                    format!(
                        "no compatible plane view format list for mutable DRM-modifier format {}",
                        format.as_raw()
                    )
                })?;
                Some(vk::ImageFormatListCreateInfo::default().view_formats(view_formats))
            } else {
                None
            };
            let mut info = vk::ImageCreateInfo::default()
                .flags(create_flags)
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D { width, height, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut external)
                .push_next(&mut explicit);
            if let Some(list) = format_list.as_mut() {
                info = info.push_next(list);
            }
            let image = device
                .create_image(&info, None)
                .map_err(|e| format!("the surface (Vulkan format {}, modifier {:#x}) cannot be imported as one combined image ({e})", format.as_raw(), plan.modifier))?;
            vkf.img[0] = image;

            let fd = libc::dup(descriptor.objects[plan.object_index].fd);
            if fd < 0 {
                return Err(format!("the surface's DMA-BUF cannot be duplicated ({})", std::io::Error::last_os_error()));
            }
            let mut fd_properties = vk::MemoryFdPropertiesKHR::default();
            if let Err(e) = vulkan.memory_fd.get_memory_fd_properties(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT, fd, &mut fd_properties) {
                libc::close(fd);
                return Err(format!("the driver does not import the surface's DMA-BUF ({e})"));
            }
            let mut dedicated = vk::MemoryDedicatedRequirements::default();
            let mut needs = vk::MemoryRequirements2::default().push_next(&mut dedicated);
            device.get_image_memory_requirements2(&vk::ImageMemoryRequirementsInfo2::default().image(image), &mut needs);
            let requirements = needs.memory_requirements;
            let Some(kind) = import_memory_type(fd_properties.memory_type_bits, requirements.memory_type_bits, &vulkan.memory_types) else {
                libc::close(fd);
                return Err(format!(
                    "no memory type takes the surface's DMA-BUF (types {:#x}) and its image (types {:#x})",
                    fd_properties.memory_type_bits, requirements.memory_type_bits
                ));
            };
            let mut fd_import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
                .fd(fd);
            let mut dedicated_to = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(kind)
                .push_next(&mut fd_import);
            let allocate = if dedicated.prefers_dedicated_allocation != vk::FALSE || dedicated.requires_dedicated_allocation != vk::FALSE {
                allocate.push_next(&mut dedicated_to)
            } else {
                allocate
            };
            // A successful import owns the descriptor; a failed one leaves it ours.
            let memory = device.allocate_memory(&allocate, None).map_err(|e| {
                libc::close(fd);
                format!("the surface's DMA-BUF cannot be imported ({} bytes, memory type {kind}: {e})", requirements.size)
            })?;
            vkf.mem[0] = memory;
            vkf.size[0] = requirements.size as usize;
            *vkf.flags |= vulkan.memory_types[kind as usize];
            // The combined image is non-disjoint (single DMA-BUF object, plane offsets carried in
            // `pPlaneLayouts`, dedicated allocation when preferred), so bind it once at offset 0:
            // `VkBindImagePlaneMemoryInfo` is only valid with `VK_IMAGE_CREATE_DISJOINT_BIT`
            // (`VUID-VkBindImageMemoryInfo-pNext-01618` / `01631`).
            device
                .bind_image_memory(image, memory, 0)
                .map_err(|e| format!("the surface's imported memory cannot be bound ({e})"))?;
            #[cfg(test)]
            eprintln!(
                "nightjar-diag: VAAPI import: allocation_size={} memory_type={kind} types={:#x} fd_type_bits={:#x} image_type_bits={:#x} dedicated_prefers={} dedicated_requires={}",
                requirements.size,
                vulkan.memory_types[kind as usize].as_raw(),
                fd_properties.memory_type_bits,
                requirements.memory_type_bits,
                dedicated.prefers_dedicated_allocation != vk::FALSE,
                dedicated.requires_dedicated_allocation != vk::FALSE,
            );

            let mut timeline = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            vkf.sem[0] = device
                .create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut timeline), None)
                .map_err(|e| format!("a timeline semaphore cannot be created ({e})"))?;
            vkf.sem_value[0] = 0;
            // Owned externally by VA-API in the canonical DMA-BUF interop layout (`GENERAL`),
            // acquired directly on first use without a map-time round-trip barrier submission.
            vkf.layout[0] = super::sample_state::fresh_import_layout();
            vkf.access.set(0, vk::AccessFlags::empty());
            vkf.queue_family[0] = vulkan.external_queue_family;
            #[cfg(test)]
            eprintln!(
                "nightjar-diag: VAAPI import: ready for direct external acquire: stored layout={:#x} access={:#x} queue_family={} image={:#x}",
                vkf.layout[0].as_raw(),
                vkf.access.get(0).as_raw(),
                vkf.queue_family[0],
                image.as_raw(),
            );
            Ok(import)
        }
    }
}

impl Drop for CachedImport {
    fn drop(&mut self) {
        registry().lock().unwrap_or_else(|e| e.into_inner()).remove(&(self.frame as usize));
        // SAFETY: Objects this import made on the renderer's device, which outlives the decoder
        // and the presenter's pictures; the frame is no picture's any more.
        unsafe {
            #[cfg(test)]
            if let Some(fd) = self.diagnostic_fd {
                libc::close(fd);
            }
            let frame = frame_now(self.frame);
            if !self.vulkan.wait(&frame) {
                note("a kept VAAPI import's last copy did not finish; its Vulkan images stay allocated");
                return;
            }
            let device = &self.vulkan.device;
            for index in 0..frame.img.len() {
                if frame.img[index] != vk::Image::null() {
                    device.destroy_image(frame.img[index], None);
                }
                if frame.mem[index] != vk::DeviceMemory::null() {
                    device.free_memory(frame.mem[index], None);
                }
                if frame.sem[index] != vk::Semaphore::null() {
                    device.destroy_semaphore(frame.sem[index], None);
                }
            }
            free_frame(self.frame);
        }
    }
}

/// Allocates a zero-initialized `AVVkFrame` sized for the linked libavutil without creating a
/// private `AVVkFrameInternal` struct; locking uses `CachedImport::lock` via `FramesContext` hooks.
unsafe fn alloc_frame() -> *mut VkFrame {
    // SAFETY: `StructLayout::linked().frame_size()` covers the linked libavutil `AVVkFrame`.
    unsafe { av_mallocz(StructLayout::linked().frame_size()).cast() }
}

/// Frees an unused `AVVkFrame` allocated by [`alloc_frame`].
///
/// # Safety
/// `frame` is an unused frame of [`alloc_frame`].
unsafe fn free_frame(frame: *mut VkFrame) {
    // SAFETY: Caller guarantees `frame` is an unused frame allocated via `alloc_frame`.
    unsafe { av_free(frame.cast()) };
}

/// The kept imports by their AVVkFrame's address (`AVFrame::data[0]` of a frame mapped from one),
/// weakly: a mapped frame holds its import (`Lent`), so a frame that is in use finds it here.
fn registry() -> &'static std::sync::Mutex<std::collections::HashMap<usize, std::sync::Weak<CachedImport>>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<usize, std::sync::Weak<CachedImport>>>> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

/// A kept import the presenter holds on to while it has textures wrapping its images: they go
/// (on the decoder's thread, when the last holder lets go) only after the presenter let go.
#[derive(Clone)]
pub struct ImportRef(Arc<CachedImport>);

// SAFETY: As `CachedImport`.
unsafe impl Send for ImportRef {}

impl ImportRef {
    /// The image is SAMPLED too.
    pub fn sampled(&self) -> bool {
        self.0.sampled
    }

    /// The one combined image (frame slot 0; slot 1 is null, as for a multiplanar
    /// Vulkan-video picture): its planes are viewed and copied by aspect.
    pub fn image(&self) -> vk::Image {
        // SAFETY: The frame lives as long as the import.
        unsafe {
            let frame = frame_now(self.0.frame);
            frame.img[0]
        }
    }

    /// Memory planes of the combined image: two for 4:2:0, one for interleaved 4:4:4.
    pub fn plane_count(&self) -> u32 {
        self.0.plane_count
    }

    /// Each plane's `(offset, pitch)` from the descriptor, for test diagnostics.
    #[cfg(test)]
    pub fn layouts(&self) -> &[(u64, u64)] {
        &self.0.layouts
    }

    /// Test-only: `pread`s `len` bytes of the exported DMA-BUF object at `offset` —
    /// ground truth of what VA-API wrote, read through this import's own dup fd
    /// (`CachedImport::diagnostic_fd`), bypassing Vulkan and ANV entirely. The surface
    /// was synced at export and the import is lent to this picture alone here, so no
    /// Vulkan synchronization is needed for the read.
    #[cfg(test)]
    pub(crate) fn diagnostic_pread(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        let Some(fd) = self.0.diagnostic_fd else {
            return Err("the import kept no test-only dup of its DMA-BUF object".into());
        };
        let mut bytes = vec![0u8; len];
        let mut read = 0usize;
        while read < len {
            // SAFETY: `fd` is our dup, open for the import's life; the buffer slice is
            // valid for the rest of the read.
            let count = unsafe { libc::pread(fd, bytes.as_mut_ptr().add(read).cast(), len - read, (offset + read as u64) as i64) };
            if count > 0 {
                read += count as usize;
            } else if count == 0 {
                break;
            } else {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("pread at offset {offset} failed after {read} of {len} bytes: {error}"));
            }
        }
        bytes.truncate(read);
        Ok(bytes)
    }

    /// Test-only: plane `plane` read from the raw object at the descriptor's offset and
    /// pitch for that plane, packed tight (`row_bytes` a row, `height` rows): what the
    /// memory holds before ANV's copy-out ever sees it.
    #[cfg(test)]
    pub(crate) fn diagnostic_tight_plane(&self, plane: usize, row_bytes: usize, height: usize) -> Result<Vec<u8>, String> {
        let Some(&(offset, pitch)) = self.layouts().get(plane) else {
            return Err(format!("the import has no plane {plane} ({})", self.layouts().len()));
        };
        let span = self.diagnostic_pread(offset, pitch as usize * height)?;
        Ok(diagnostic_tighten(&span, pitch as usize, row_bytes, height))
    }

    /// Test-only: the whole exported DMA-BUF object this import was made from, `mmap`ed
    /// directly (`PROT_READ`, `MAP_SHARED`, through this import's test-only dup fd) and
    /// copied out — every plane's descriptor span covered (plane `p`'s end is its layout
    /// offset plus `pitch * plane height`, `layer_extent` at the import's size; on the
    /// NUC iHD 128x128 NV12 export that is exactly the object's 24576 bytes: luma at 0
    /// with pitch 128 x 128 rows, chroma at 16384 with pitch 128 x 64 rows). Against
    /// `diagnostic_find_subsequence` a tight software row can then be searched at any
    /// offset of the object, not only at its descriptor offset: found tight elsewhere
    /// than the descriptor offset convicts the supplied plane layout, found nowhere
    /// with the descriptor span garbled convicts the memory itself.
    #[cfg(test)]
    pub(crate) fn diagnostic_mmap_object(&self) -> Result<Vec<u8>, String> {
        let Some(fd) = self.0.diagnostic_fd else {
            return Err("the import kept no test-only dup of its DMA-BUF object".into());
        };
        let (width, height) = self.size();
        let mut map_len = 0usize;
        for plane in 0..self.plane_count() {
            let Some(&(offset, pitch)) = self.layouts().get(plane as usize) else {
                return Err(format!("the import has no plane {plane} ({})", self.layouts().len()));
            };
            let (_, plane_height) = layer_extent(plane as usize, width, height);
            let span_len = (pitch as usize)
                .checked_mul(plane_height as usize)
                .ok_or_else(|| format!("plane {plane} span overflows"))?;
            let end = (offset as usize)
                .checked_add(span_len)
                .ok_or_else(|| format!("plane {plane} mmap length overflows"))?;
            map_len = map_len.max(end);
        }
        if map_len == 0 {
            return Err("the import describes no plane to mmap".into());
        }
        // SAFETY: `fd` is our dup, open for the import's life; `map_len` covers every
        // plane's span within the object (`layouts` came from its descriptor).
        let mapped = unsafe { libc::mmap(std::ptr::null_mut(), map_len, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
        if mapped.is_null() || mapped == libc::MAP_FAILED {
            return Err(format!("mmap of the DMA-BUF object ({map_len} bytes) failed: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: The mapping covers `map_len` bytes for the munmap below; the slice is
        // copied out before unmapping.
        let bytes = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), map_len) }.to_vec();
        // SAFETY: `mapped`/`map_len` are the successful mmap above, unmapped once here.
        unsafe { libc::munmap(mapped, map_len) };
        Ok(bytes)
    }

    /// Test-only: plane `plane` read by `mmap`ing the exported DMA-BUF object itself
    /// (`diagnostic_mmap_object`) and packing its rows tight at the descriptor's offset
    /// and pitch for that plane (`diagnostic_tight_at`): what the memory holds
    /// independent of any Vulkan copy. The `pread` path (`diagnostic_tight_plane`)
    /// cannot be relied on here — DMA-BUF fds are not seekable (`pread` fails `ESPIPE`
    /// on the NUC iHD export) — while the object is mappable, so this is the ground
    /// truth both the pread read and ANV's copy-out are judged against.
    #[cfg(test)]
    pub(crate) fn diagnostic_mmap_plane(&self, plane: usize, row_bytes: usize, height: usize) -> Result<Vec<u8>, String> {
        let Some(&(offset, pitch)) = self.layouts().get(plane) else {
            return Err(format!("the import has no plane {plane} ({})", self.layouts().len()));
        };
        let object = self.diagnostic_mmap_object()?;
        Ok(diagnostic_tight_at(&object, offset, pitch, row_bytes, height))
    }

    /// Test-only: what ANV itself reports for this combined image, plane by plane —
    /// the descriptor modifier's `VkDrmFormatModifierPropertiesEXT` (plane count and
    /// tiling features) for the combined format, and each plane's subresource layout
    /// from `vkGetImageSubresourceLayout2EXT` (its `offset`/`size`/`row_pitch`),
    /// falling back to the always-available core `vkGetImageSubresourceLayout` where
    /// the EXT entry point is not exposed on this device (the device was not made
    /// with `VK_EXT_image_compression_control`, so the layout2 entry point may
    /// legitimately be absent; the proc-address check keeps the ash wrapper's
    /// missing-function stub from ever being called). Against the supplied layouts
    /// (`layouts()`) this tells a wrong import layout from wrong pixels: a queried
    /// plane-1 pitch or offset other than the descriptor's convicts the creation
    /// layouts, queried layouts equal to the supplied ones with garbled copy-out
    /// convict the memory itself.
    #[cfg(test)]
    pub(crate) fn diagnostic_layout_report(&self) -> Vec<String> {
        let vulkan = &self.0.vulkan;
        let image = self.image();
        let mut lines = Vec::new();
        match vulkan.modifier_properties(self.0.format, self.0.modifier) {
            Some(properties) => lines.push(format!(
                "modifier {:#x}: plane_count={} tiling_features={:#x} transfer_src={} sampled={}",
                self.0.modifier,
                properties.drm_format_modifier_plane_count,
                properties.drm_format_modifier_tiling_features.as_raw(),
                properties.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::TRANSFER_SRC),
                properties.drm_format_modifier_tiling_features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE),
            )),
            None => lines.push(format!("modifier {:#x}: not listed for combined format {}", self.0.modifier, self.0.format.as_raw())),
        }
        // SAFETY: `vulkan` is the live device the image was made on.
        let layout2_ext = unsafe { vulkan.instance.get_device_proc_addr(vulkan.device.handle(), c"vkGetImageSubresourceLayout2EXT".as_ptr()) };
        // SAFETY: As above.
        let layout2_khr = unsafe { vulkan.instance.get_device_proc_addr(vulkan.device.handle(), c"vkGetImageSubresourceLayout2KHR".as_ptr()) };
        lines.push(format!("vkGetImageSubresourceLayout2EXT present={} vkGetImageSubresourceLayout2KHR present={}", layout2_ext.is_some(), layout2_khr.is_some()));
        let layout2 = layout2_ext.is_some().then(|| ash::ext::image_compression_control::Device::new(&vulkan.instance, &vulkan.device));
        for plane in 0..self.plane_count() {
            // `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT` requires `MEMORY_PLANE_i_EXT` aspects
            // for `vkGetImageSubresourceLayout*` (`VUID-09433` / `VUID-09435`).
            let aspect = match plane {
                0 => vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                1 => vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
                2 => vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
                _ => vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
            };
            let subresource = vk::ImageSubresource { aspect_mask: aspect, mip_level: 0, array_layer: 0 };
            let (supplied_offset, supplied_pitch) = self.layouts().get(plane as usize).copied().unwrap_or((0, 0));
            // SAFETY: The image is live on `vulkan.device`, made by this import.
            let core = unsafe { vulkan.device.get_image_subresource_layout(image, subresource) };
            let queried = match &layout2 {
                Some(ext) => {
                    let subresource2 = vk::ImageSubresource2EXT::default().image_subresource(subresource);
                    let mut layout = vk::SubresourceLayout2EXT::default();
                    // SAFETY: The EXT entry point resolved non-null above, and the
                    // image/subresource/layout are valid for this call.
                    unsafe { ext.get_image_subresource_layout2(image, &subresource2, &mut layout) };
                    let layout = layout.subresource_layout;
                    format!("layout2_ext(offset={},size={},row_pitch={},array_pitch={})", layout.offset, layout.size, layout.row_pitch, layout.array_pitch)
                }
                None => "layout2_ext(unavailable)".to_string(),
            };
            lines.push(format!(
                "plane {plane} aspect={:#x}: supplied(offset={supplied_offset},pitch={supplied_pitch}) core(offset={},size={},row_pitch={},array_pitch={}) {queried}",
                aspect.as_raw(),
                core.offset,
                core.size,
                core.row_pitch,
                core.array_pitch,
            ));
        }
        lines
    }

    /// The picture's size.
    pub fn size(&self) -> (u32, u32) {
        self.0.size
    }

    /// What names the import: its frame's address.
    pub fn key(&self) -> usize {
        self.0.frame as usize
    }

    /// The VA-API surface pool generation this import belongs to.
    pub fn pool_id(&self) -> u64 {
        self.0.pool_id
    }
}

/// The kept import `frame`, a Vulkan frame mapped from VAAPI, shows (none for any other frame).
///
/// # Safety
/// `frame` is a live AVFrame.
pub unsafe fn import_of(frame: *const AVFrame) -> Option<ImportRef> {
    // SAFETY: Caller guarantees `frame` is a live AVFrame.
    let key = unsafe { (*frame).data[0] as usize };
    registry().lock().unwrap_or_else(|e| e.into_inner()).get(&key)?.upgrade().map(ImportRef)
}

/// A lent VA-API picture whose GPU timeline semaphore wait timed out at drop time: retained
/// (holding both `source` and `import`'s `lent` count) until the semaphore completes or the
/// device goes idle at teardown so neither VA-API nor Vulkan destroys in-use memory.
struct RetiredLent {
    source: *mut AVFrame,
    import: Arc<CachedImport>,
    sem: [vk::Semaphore; 4],
    sem_value: [u64; 4],
    count: usize,
}

// SAFETY: `source` is an owned FFmpeg `AVFrame` reference exclusively accessed when retiring.
unsafe impl Send for RetiredLent {}

impl RetiredLent {
    unsafe fn release(mut self) {
        self.import.lent.fetch_sub(1, Ordering::Release);
        // SAFETY: Owned `av_frame_clone` reference created in `lend()`.
        unsafe { av_frame_free(&mut self.source) };
    }
}

/// Synchronized retirement queue shared between `SurfaceImports` (strong owner) and `Lent`
/// (weak handle). `SurfaceImports::drop` sets `closed = true` and drains `entries` under the
/// same mutex acquisition so a concurrent `Lent::drop` can never enqueue after teardown drains.
#[derive(Default)]
struct RetiredQueue {
    closed: bool,
    entries: Vec<RetiredLent>,
}

/// What a mapped frame of a kept import holds (its `buf[0]`'s opaque): its VAAPI picture, so the
/// surface is the presenter's until the frame is freed, and the import.
struct Lent {
    source: *mut AVFrame,
    import: Arc<CachedImport>,
    retired: std::sync::Weak<std::sync::Mutex<RetiredQueue>>,
}

fn import_by_frame(frame: *const VkFrame) -> Option<Arc<CachedImport>> {
    let key = frame as usize;
    // Drop the registry guard before locking `import.lock` so `unlock_frame` never deadlocks.
    registry().lock().unwrap_or_else(|e| e.into_inner()).get(&key)?.upgrade()
}

/// `AVVulkanFramesContext::lock_frame` hook for frames backed by [`CachedImport`].
///
/// # Safety
/// `frame` may be any `VkFrame` belonging to this frames context (or unregistered, in which case
/// it is ignored cleanly).
pub(super) unsafe extern "C" fn lock_frame(_frames: *mut AVHWFramesContext, frame: *mut VkFrame) {
    if let Some(import) = import_by_frame(frame) {
        import.lock.acquire();
    }
}

/// `AVVulkanFramesContext::unlock_frame` hook paired with [`lock_frame`].
///
/// # Safety
/// `frame` must correspond to a prior [`lock_frame`] call on the same frame.
pub(super) unsafe extern "C" fn unlock_frame(_frames: *mut AVHWFramesContext, frame: *mut VkFrame) {
    if let Some(import) = import_by_frame(frame) {
        import.lock.release();
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        // SAFETY: The import's frame and our own reference to the picture.
        unsafe {
            // `Planes` keeps a picture until its copy is done, so this does not wait; a picture
            // freed earlier (its reference could not be kept) waits for the copy, as FFmpeg's
            // own unmap does, before VA-API may decode into the surface again. Locking
            // `import.lock` avoids racing concurrent `sem_value` writes when the same
            // `CachedImport` is also active in another lent frame (e.g. AV1 `show_existing_frame`).
            let snapshot = self.import.lock.with(|| frame_now(self.import.frame));
            if !self.import.vulkan.wait(&snapshot) {
                let mut sem = [vk::Semaphore::null(); 4];
                let mut sem_value = [0u64; 4];
                let mut count = 0usize;
                for index in 0..snapshot.sem.len().min(4) {
                    if snapshot.sem[index] != vk::Semaphore::null() {
                        sem[count] = snapshot.sem[index];
                        sem_value[count] = snapshot.sem_value[index];
                        count += 1;
                    }
                }
                let enqueued = if let Some(queue) = self.retired.upgrade() {
                    let mut guard = queue.lock().unwrap_or_else(|e| e.into_inner());
                    if !guard.closed {
                        // Retain the source reference and `lent` count in `SurfaceImports::retired`
                        // until the semaphore finishes or teardown verifies `vkDeviceWaitIdle`.
                        let source = std::mem::replace(&mut self.source, std::ptr::null_mut());
                        guard.entries.push(RetiredLent {
                            source,
                            import: self.import.clone(),
                            sem,
                            sem_value,
                            count,
                        });
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if enqueued {
                    note("a mapped VAAPI picture's copy did not finish; retiring its surface until GPU completion");
                    return;
                }
                if self.import.vulkan.wait_device_idle() {
                    self.import.lent.fetch_sub(1, Ordering::Release);
                    av_frame_free(&mut self.source);
                    return;
                }
                // Device failed even `vkDeviceWaitIdle` (device lost): keep `source` and `lent`
                // held so nothing recycles or destroys GPU-referenced memory.
                note("a mapped VAAPI picture's copy did not finish and vkDeviceWaitIdle failed; quarantining its surface");
                self.source = std::ptr::null_mut();
                return;
            }
            // Release after `snapshot` and semaphore wait finish so `SurfaceImports::map`
            // never runs `ready_for_reuse` concurrently with this drop.
            self.import.lent.fetch_sub(1, Ordering::Release);
            av_frame_free(&mut self.source);
        }
    }
}

unsafe extern "C" fn give_back(opaque: *mut c_void, _data: *mut u8) {
    // SAFETY: `opaque` was created with `Box::into_raw(Box::new(Lent { .. }))` in `lend`.
    unsafe { drop(Box::from_raw(opaque.cast::<Lent>())) };
}

/// The imports of the surfaces of the pool pictures come from now (`SurfaceCache`), and the
/// renderer's device they are made on.
pub struct SurfaceImports {
    vulkan: Arc<ImportDevice>,
    cache: SurfaceCache<Arc<CachedImport>>,
    /// Monotonic generation ID of the current surface pool.
    pool_id: u64,
    /// The frames context whose surfaces the cache holds imports of, kept alive with it so
    /// no other pool takes its address (the cache's key).
    _pool: FramesRef,
    /// `dmabuf::export`'s, which only the OpenGL import sets.
    decline: Arc<AtomicBool>,
    /// New imports are made to be sampled where the driver takes them so (`SAMPLE_ENVIRONMENT`).
    sample: bool,
    /// Surfaces whose `Lent::drop` timeline wait timed out; reaped once their semaphores complete
    /// or closed and drained atomically via `vkDeviceWaitIdle` when `SurfaceImports` drops (no
    /// `Arc` cycle with `ImportDevice`).
    retired: Arc<std::sync::Mutex<RetiredQueue>>,
}

impl SurfaceImports {
    /// Frees any retired lent imports whose GPU timeline semaphores have since reached their
    /// release values.
    fn reap_retired(&self) {
        let mut ready = Vec::new();
        {
            let mut guard = self.retired.lock().unwrap_or_else(|e| e.into_inner());
            let mut idx = 0;
            while idx < guard.entries.len() {
                // SAFETY: `self.vulkan` owns every retired semaphore while its `CachedImport` lives.
                let done = unsafe {
                    self.vulkan.semaphores_completed(
                        &guard.entries[idx].sem,
                        &guard.entries[idx].sem_value,
                        guard.entries[idx].count,
                    )
                };
                if done {
                    ready.push(guard.entries.swap_remove(idx));
                } else {
                    idx += 1;
                }
            }
        }
        for entry in ready {
            // SAFETY: Its timeline semaphores have completed; dropping releases `source` and `lent`.
            unsafe { entry.release() };
        }
    }
    /// The imports for VAAPI pictures on the renderer `gpu`, unless `NIGHTJAR_DMABUF_CACHE=0`
    /// or its device cannot be loaded; which path the pictures take goes to the log.
    ///
    /// # Safety
    /// As `ImportDevice::of`.
    pub(super) unsafe fn start(gpu: *mut SDL_GPUDevice) -> Option<Self> {
        if !dmabuf::caching() {
            note(&format!("VAAPI pictures are imported into Vulkan anew for every picture: {}=0", dmabuf::CACHE_ENVIRONMENT));
            return None;
        }
        // SAFETY: Caller guarantees `gpu` is a live SDL GPU device with Vulkan sharing properties.
        match unsafe { ImportDevice::of(gpu) } {
            Ok(vulkan) => {
                note("VAAPI pictures are imported into Vulkan once per decoder surface, kept while the pool lasts");
                Some(Self {
                    vulkan: Arc::new(vulkan),
                    cache: SurfaceCache::new(CACHE_LIMIT),
                    pool_id: NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed),
                    _pool: FramesRef::none(),
                    decline: Arc::new(AtomicBool::new(false)),
                    sample: sample_switched_on(std::env::var_os(SAMPLE_ENVIRONMENT).as_deref()),
                    retired: Arc::new(std::sync::Mutex::new(RetiredQueue::default())),
                })
            }
            Err(why) => {
                note(&format!("VAAPI pictures are imported into Vulkan anew for every picture: {why}"));
                None
            }
        }
    }

    /// Maps the two-plane 4:2:0 or single-layer 4:4:4 VAAPI picture `source` into `target`, an
    /// empty frame, as a frame of `frames` (`VaapiMap`'s, marked `MAPPED`) whose images are the
    /// surface's kept import, made now if the surface has none. True when it was kept. On an
    /// error `target` is empty again.
    ///
    /// # Safety
    /// `source` is a live VAAPI frame, `target` an empty one, `frames` a live Vulkan frames
    /// context on the renderer's device.
    pub(super) unsafe fn map(
        &mut self,
        source: *const AVFrame,
        target: *mut AVFrame,
        frames: *mut AVBufferRef,
        ten_bit: bool,
        interleaved: bool,
    ) -> Result<(bool, std::time::Instant), super::VaapiMapError> {
        // SAFETY: Caller guarantees `source`, `target`, and `frames` are live FFmpeg objects as documented.
        unsafe {
            // Syncs the surface: the decode is done before any copy reads it.
            let (export, synced_at) = dmabuf::export_timed_typed(source, &self.decline).map_err(|err| match err {
                dmabuf::ExportError::DecodeError(msg) => super::VaapiMapError::DecodeError(msg),
                dmabuf::ExportError::Export(msg) => super::VaapiMapError::Fallback(msg),
            })?;
            // Reap retired imports after `vaSyncSurface` (still before cache lookup) so the GPU
            // sync stage timer measures libva's wait alone and reaping is billed to hand-off.
            self.reap_retired();
            let generation = export.generation();
            // Another pool or size: its surfaces are other buffers. The old imports go once no
            // mapped frame uses them.
            let (changed, gone) = self.cache.retarget(generation);
            drop(gone);
            if changed {
                self._pool = FramesRef::of(export.frames());
                self.pool_id = NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed);
            }
            let (import, reuse_ready, hit) = match self.cache.get(export.surface()) {
                Some(import) if can_reuse_cached_import(import.lent.load(Ordering::Acquire)) => {
                    (import.clone(), true, true)
                }
                Some(import) => {
                    // Duplicate live reference to the same VA-API surface (e.g. AV1
                    // `show_existing_frame`): reuse the cached `CachedImport` (and its wrapped
                    // SDL textures) instead of allocating an uncached import + blocking fence
                    // wait, while keeping its tracked layout/semaphore state untouched until all
                    // lent holders finish.
                    (import.clone(), false, true)
                }
                None => {
                    let import = Arc::new(
                        CachedImport::new(
                            &self.vulkan,
                            export.descriptor().map_err(super::VaapiMapError::Fallback)?,
                            generation.width,
                            generation.height,
                            ten_bit,
                            interleaved,
                            self.sample,
                            self.pool_id,
                        )
                        .map_err(super::VaapiMapError::Fallback)?,
                    );
                    registry().lock().unwrap_or_else(|e| e.into_inner()).insert(import.frame as usize, Arc::downgrade(&import));
                    drop(self.cache.insert(export.surface(), import.clone()));
                    (import, false, false)
                }
            };
            // The exported descriptors close here; the imports hold their own.
            drop(export);
            // A cache hit (verified `lent == 0` with Acquire ordering) is readied for reuse;
            // a newly created import keeps its creation layout (GENERAL, SHADER_READ) and an
            // already-lent cached import preserves the active holder's synchronization state.
            if reuse_ready {
                let external_qf = self.vulkan.external_queue_family;
                import.lock.with(|| ready_for_reuse(&mut frame_fields(import.frame), external_qf));
            }
            lend(target, source, frames, import, Arc::downgrade(&self.retired))
                .map_err(super::VaapiMapError::Fallback)?;
            Ok((hit, synced_at))
        }
    }
}

impl Drop for SurfaceImports {
    fn drop(&mut self) {
        self.reap_retired();
        // Close and drain atomically under the mutex so a concurrent `Lent::drop` that already
        // upgraded its weak handle sees `closed == true` and runs `wait_device_idle()` itself.
        let remaining = {
            let mut guard = self.retired.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            std::mem::take(&mut guard.entries)
        };
        if remaining.is_empty() {
            return;
        }
        // SAFETY: `self.vulkan` is live; wait for device idle before releasing retired VA-API
        // surfaces and Vulkan imports so `vkDestroyDevice` sees no leaked objects (`VUID-05137`).
        if unsafe { self.vulkan.wait_device_idle() } {
            for entry in remaining {
                // SAFETY: Device is idle, so no GPU command still reads `entry`.
                unsafe { entry.release() };
            }
        } else {
            note("vkDeviceWaitIdle failed while draining retired VAAPI imports; keeping them allocated");
            std::mem::forget(remaining);
        }
    }
}

/// Makes `target` a Vulkan frame of `frames` showing `import`'s images, holding `source` and
/// the import until it is freed (`Lent`).
///
/// # Safety
/// As `SurfaceImports::map`.
unsafe fn lend(
    target: *mut AVFrame,
    source: *const AVFrame,
    frames: *mut AVBufferRef,
    import: Arc<CachedImport>,
    retired: std::sync::Weak<std::sync::Mutex<RetiredQueue>>,
) -> Result<(), String> {
    // SAFETY: Caller guarantees `target`, `source`, and `frames` are valid per `SurfaceImports::map`.
    unsafe {
        let held = av_frame_clone(source);
        if held.is_null() {
            return Err("the VAAPI picture cannot be referenced (out of memory)".into());
        }
        let vkf = import.frame;
        import.lent.fetch_add(1, Ordering::AcqRel);
        let opaque = Box::into_raw(Box::new(Lent {
            source: held,
            import,
            retired,
        }));
        let buffer = av_buffer_create(vkf.cast(), StructLayout::linked().frame_size(), Some(give_back), opaque.cast(), 0);
        if buffer.is_null() {
            drop(Box::from_raw(opaque));
            return Err("FFmpeg cannot allocate the mapped picture's buffer".into());
        }
        (*target).buf[0] = buffer;
        (*target).data[0] = vkf.cast();
        (*target).format = AV_PIX_FMT_VULKAN;
        (*target).width = (*source).width;
        (*target).height = (*source).height;
        (*target).hw_frames_ctx = av_buffer_ref(frames);
        if (*target).hw_frames_ctx.is_null() {
            av_frame_unref(target);
            return Err("FFmpeg cannot reference the Vulkan frames context".into());
        }
        Ok(())
    }
}

/// Test-only: packs a pitched raw span (`pitch` bytes a row in memory) into tight rows
/// (`row_bytes` a row) — row `y` from span offset `y * pitch`, zero-padded where the
/// span ran out, so a short read reads as a short plane instead of panicking.
#[cfg(test)]
fn diagnostic_tighten(span: &[u8], pitch: usize, row_bytes: usize, height: usize) -> Vec<u8> {
    let mut tight = Vec::with_capacity(row_bytes * height);
    for y in 0..height {
        let (start, end) = (y * pitch, (y * pitch + row_bytes).min(span.len()));
        if start < end {
            tight.extend_from_slice(&span[start..end]);
        }
        tight.resize((y + 1) * row_bytes, 0);
    }
    tight
}

/// Test-only: the first offset of `needle` as a contiguous subsequence of `object`, or
/// `None` — where in the whole DMA-BUF object (`diagnostic_mmap_object`) a tight software
/// row actually sits. An empty needle is found at 0; a needle longer than the object is
/// nowhere. Pure, so the scan's reading is testable without a surface.
#[cfg(test)]
pub(crate) fn diagnostic_find_subsequence(object: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > object.len() {
        return None;
    }
    object.windows(needle.len()).position(|window| window == needle)
}

/// Test-only: rows read tight from a whole-object span at `offset` with row pitch `pitch`
/// (`diagnostic_tighten` over the span from `offset`; an offset past the object reads as
/// a zero-padded tight plane, never a panic). Reading at the descriptor's plane offset
/// reproduces `diagnostic_mmap_plane`; reading at an offset the scan found
/// (`diagnostic_find_subsequence`) scores the object there against the software plane.
#[cfg(test)]
pub(crate) fn diagnostic_tight_at(object: &[u8], offset: u64, pitch: u64, row_bytes: usize, height: usize) -> Vec<u8> {
    let start = usize::try_from(offset).unwrap_or(usize::MAX);
    let span = object.get(start..).unwrap_or(&[]);
    diagnostic_tighten(span, pitch as usize, row_bytes, height)
}

/// Test-only: copies plane `plane` (0, luma, or 1, chroma, of a two-plane 4:2:0 import) of
/// `import`'s image straight to a tightly packed host buffer (the plane's own extent, samples
/// a row interleaved as the layer holds them, 1 or 2 bytes a sample), bypassing the presenter's
/// plane copy and draw, so `stream::vulkan_tests_unix` can tell a wrong import layout from wrong
/// pixels downstream of it. A mapped import holds ONE combined image, so plane 1 is its
/// `PLANE_1` subresource copied at the chroma extent, as the presenter's copy path copies
/// it (`Planes::record_and_submit`); the acquire/release barriers span the whole image
/// (the COLOR range, covering every plane) and its one stored layout. The image is acquired and released back to
/// VA-API as the presenter's copy acquires and releases it (`sample_state::acquire`/`release`),
/// and the frame's stored layout is left at the release's GENERAL, across the fence wait. The
/// AVVkFrame semaphores are not touched: the surface was synced on export and this runs on the
/// test's thread. `diagnostic_plane0_straight` is the same copy with no acquire/release
/// barriers at all (the image is copied in GENERAL, its stored layout and the frame's
/// tracking untouched): run before `diagnostic_plane0` on a fresh import it separates a
/// discard at the acquire barrier (straight perfect, acquired black) from contents already
/// gone before any diagnostic barrier (both black).
#[cfg(test)]
pub(crate) unsafe fn diagnostic_plane0(import: &ImportRef, gpu: *mut SDL_GPUDevice, ten_bit: bool, plane: usize) -> Result<Vec<u8>, String> {
    // SAFETY: As `diagnostic_plane_copy`.
    unsafe { diagnostic_plane_copy(import, gpu, ten_bit, plane, false) }
}

/// The barrier-free straight copy of `diagnostic_plane0` (see its doc).
///
/// # Safety
/// As `diagnostic_plane0`.
#[cfg(test)]
pub(crate) unsafe fn diagnostic_plane0_straight(import: &ImportRef, gpu: *mut SDL_GPUDevice, ten_bit: bool, plane: usize) -> Result<Vec<u8>, String> {
    // SAFETY: As `diagnostic_plane_copy`.
    unsafe { diagnostic_plane_copy(import, gpu, ten_bit, plane, true) }
}

#[cfg(test)]
unsafe fn diagnostic_plane_copy(import: &ImportRef, gpu: *mut SDL_GPUDevice, ten_bit: bool, plane: usize, straight: bool) -> Result<Vec<u8>, String> {
    // SAFETY: Caller guarantees `gpu` is the renderer's live SDL GPU device and `import`'s
    // picture is not being copied or sampled concurrently (the mapped test's own thread).
    unsafe {
        let sdl = SdlVulkan::of_device(gpu)?;
        let instance = ash::Instance::load(
            &ash::StaticFn {
                get_instance_proc_addr: zero_copy::get_instance_proc_addr()?,
            },
            sdl.instance,
        );
        let device = ash::Device::load(instance.fp_v1_0(), sdl.device);
        if plane as u32 >= import.plane_count() {
            return Err(format!("the diagnostic plane {plane} does not exist on a {}-plane import", import.plane_count()));
        }
        // The one combined image's subresource for this plane: `PLANE_0`/`PLANE_1` of a
        // two-plane import, `COLOR` of a one-plane (interleaved) one.
        let aspect = if import.plane_count() == 2 {
            if plane == 0 { vk::ImageAspectFlags::PLANE_0 } else { vk::ImageAspectFlags::PLANE_1 }
        } else {
            vk::ImageAspectFlags::COLOR
        };
        let (width, height) = import.size();
        // The layer's own extent (`layer_extent`/`Planes::plane_size`): luma at the picture
        // size, chroma at half of it, rounded up, with both chroma components interleaved.
        let (extent_width, extent_height) = if plane == 0 {
            (width, height)
        } else {
            (width.div_ceil(2), height.div_ceil(2))
        };
        let components = if plane == 0 { 1 } else { 2 };
        let row_bytes = extent_width as usize * components * if ten_bit { 2 } else { 1 };
        let size = row_bytes * extent_height as usize;
        let now = frame_now(import.0.frame);
        let image = now.img[0];
        eprintln!(
            "nightjar-diag: diagnostic copy plane {plane} straight={straight}: image {:#x} aspect={:#x} planes={} layouts={:?} stored_layout={} access={:#x} queue_family={} sem_value={}",
            image.as_raw(),
            aspect.as_raw(),
            import.plane_count(),
            import.layouts(),
            now.layout[0].as_raw(),
            now.access[0].as_raw(),
            now.queue_family[0],
            now.sem_value[0],
        );
        if image == vk::Image::null() {
            return Err(format!("the import has no plane-{plane} subresource"));
        }
        let external = super::sample_state::is_external_queue_family(now.queue_family[0]);
        let (src_queue, dst_queue) = if external {
            (now.queue_family[0], sdl.family)
        } else {
            (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
        };
        let after_layout = if external { vk::ImageLayout::GENERAL } else { vk::ImageLayout::TRANSFER_SRC_OPTIMAL };
        let pool = device
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(sdl.family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
            .map_err(|e| format!("a diagnostic command pool cannot be created ({e})"))?;
        let commands = device
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default().command_pool(pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1),
            )
            .map_err(|e| format!("a diagnostic command buffer cannot be allocated ({e})"))?[0];
        let fence = device
            .create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None)
            .map_err(|e| format!("a diagnostic fence cannot be created ({e})"))?;
        let buffer = device
            .create_buffer(
                &vk::BufferCreateInfo::default().size(size as u64).usage(vk::BufferUsageFlags::TRANSFER_DST).sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )
            .map_err(|e| format!("a diagnostic staging buffer cannot be created ({e})"))?;
        let requirements = device.get_buffer_memory_requirements(buffer);
        let memory_types = instance.get_physical_device_memory_properties(sdl.physical_device);
        let usable = |index: &usize| requirements.memory_type_bits & (1 << index) != 0;
        let kind = (0..memory_types.memory_type_count as usize)
            .filter(usable)
            .find(|&index| {
                memory_types.memory_types[index]
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)
            })
            .ok_or("no host-visible coherent memory type holds the diagnostic staging buffer")?;
        let memory = device
            .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(kind as u32), None)
            .map_err(|e| format!("diagnostic staging memory cannot be allocated ({e})"))?;
        device.bind_buffer_memory(buffer, memory, 0).map_err(|e| format!("diagnostic staging memory cannot be bound ({e})"))?;
        // The whole combined image, every plane, as the presenter's copy barrier spans it;
        // the copy itself reads only this plane's aspect subresource.
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        device.wait_for_fences(&[fence], true, COPY_WAIT.as_nanos() as u64).map_err(|e| format!("waiting for the diagnostic fence failed ({e})"))?;
        device.reset_fences(&[fence]).map_err(|e| format!("the diagnostic fence cannot be reset ({e})"))?;
        device.reset_command_buffer(commands, vk::CommandBufferResetFlags::empty()).map_err(|e| format!("the diagnostic command buffer cannot be reset ({e})"))?;
        device
            .begin_command_buffer(commands, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
            .map_err(|e| format!("the diagnostic command buffer cannot be begun ({e})"))?;
        if !straight {
            device.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().image_memory_barriers(&[vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(now.access[0])
                    .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .old_layout(now.layout[0])
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_queue_family_index(src_queue)
                    .dst_queue_family_index(dst_queue)
                    .image(image)
                    .subresource_range(range)]),
            );
        }
        device.cmd_copy_image_to_buffer(
            commands,
            image,
            if straight {
                vk::ImageLayout::GENERAL
            } else {
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL
            },
            buffer,
            &[vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: aspect,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D { width: extent_width, height: extent_height, depth: 1 })],
        );
        if !straight {
            device.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().image_memory_barriers(&[vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .dst_stage_mask(vk::PipelineStageFlags2::NONE)
                    .dst_access_mask(vk::AccessFlags2::NONE)
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(after_layout)
                    .src_queue_family_index(dst_queue)
                    .dst_queue_family_index(src_queue)
                    .image(image)
                    .subresource_range(range)]),
            );
        }
        device.end_command_buffer(commands).map_err(|e| format!("the diagnostic command buffer cannot be ended ({e})"))?;
        let buffers = [commands];
        let submit = vk::SubmitInfo::default().command_buffers(&buffers);
        SDL_LockMutex(sdl.lock);
        let submitted = device.queue_submit(sdl.queue, &[submit], fence);
        SDL_UnlockMutex(sdl.lock);
        submitted.map_err(|e| format!("the diagnostic copy cannot be submitted ({e})"))?;
        device.wait_for_fences(&[fence], true, COPY_WAIT.as_nanos() as u64).map_err(|e| format!("the diagnostic copy did not finish ({e})"))?;
        if !straight {
            frame_fields(import.0.frame).layout[0] = after_layout;
        }
        let mapped = device.map_memory(memory, 0, size as u64, vk::MemoryMapFlags::empty()).map_err(|e| format!("diagnostic staging memory cannot be mapped ({e})"))?;
        let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), size).to_vec();
        device.unmap_memory(memory);
        device.free_memory(memory, None);
        device.destroy_buffer(buffer, None);
        device.destroy_fence(fence, None);
        device.destroy_command_pool(pool, None);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dmabuf::{Descriptor, Layer, Object, DRM_FORMAT_GR88, DRM_FORMAT_R8};

    /// The DRM fourccs are passed through `super::vaapi_cuda`'s constants here.
    fn r16() -> u32 {
        super::super::vaapi_cuda::DRM_FORMAT_R16
    }
    fn gr1616() -> u32 {
        super::super::vaapi_cuda::DRM_FORMAT_GR1616
    }

    #[test]
    fn combined_format_maps_the_layer_pairs_ffmpeg_names() {
        // FFmpeg's `vk_formats_list`: NV12 and P010, whose per-plane fallbacks are
        // exactly the layer formats a split import used to create.
        assert!(combined_format(&[DRM_FORMAT_R8, DRM_FORMAT_GR88]).unwrap() == vk::Format::G8_B8R8_2PLANE_420_UNORM);
        assert!(combined_format(&[r16(), gr1616()]).unwrap() == vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16);
        // A single layer keeps its single-plane format unchanged.
        assert!(combined_format(&[DRM_FORMAT_R8]).unwrap() == vk::Format::R8_UNORM);
        assert!(combined_format(&[DRM_FORMAT_GR88]).unwrap() == vk::Format::R8G8_UNORM);
        assert!(combined_format(&[r16()]).unwrap() == vk::Format::R16_UNORM);
    }

    #[test]
    fn combined_format_refuses_what_it_cannot_name() {
        assert!(combined_format(&[]).is_err(), "no layers");
        assert!(combined_format(&[DRM_FORMAT_GR88, DRM_FORMAT_R8]).is_err(), "chroma first is not a surface");
        assert!(combined_format(&[DRM_FORMAT_R8, r16()]).is_err(), "mixed depths");
        assert!(combined_format(&[r16(), DRM_FORMAT_GR88]).is_err(), "mixed depths, other way");
        assert!(combined_format(&[DRM_FORMAT_R8, DRM_FORMAT_GR88, DRM_FORMAT_R8]).is_err(), "three layers");
        // RG88/RG1616 carry the chroma components in the other order (FFmpeg's
        // vaapi table lists them as alternates): refused, never swapped silently.
        let rg88 = u32::from_le_bytes(*b"RG88");
        assert!(combined_format(&[DRM_FORMAT_R8, rg88]).is_err(), "RG88 chroma order is not read here");
    }

    /// The NUC iHD export (128x128 NV12, one object, modifier `0x0100_0000_0000_0002`):
    /// luma at offset 0 / pitch 128, chroma at offset 16384 / pitch 128.
    fn nuc_descriptor() -> Descriptor {
        let mut descriptor = Descriptor { fourcc: u32::from_le_bytes(*b"NV12"), width: 128, height: 128, num_objects: 1, num_layers: 2, ..Default::default() };
        descriptor.objects[0] = Object { fd: 7, size: 24576, drm_format_modifier: 0x0100_0000_0000_0002 };
        descriptor.layers[0] = Layer { drm_format: DRM_FORMAT_R8, num_planes: 1, object_index: [0, 0, 0, 0], offset: [0, 0, 0, 0], pitch: [128, 0, 0, 0] };
        descriptor.layers[1] = Layer { drm_format: DRM_FORMAT_GR88, num_planes: 1, object_index: [0, 0, 0, 0], offset: [16384, 0, 0, 0], pitch: [128, 0, 0, 0] };
        descriptor
    }

    #[test]
    fn the_nuc_descriptor_plans_one_combined_image_with_two_layouts() {
        let descriptor = nuc_descriptor();
        let plan = crate::dmabuf::combined_import(&descriptor).unwrap();
        let layer_formats: Vec<u32> = descriptor.layers[..descriptor.num_layers as usize].iter().map(|layer| layer.drm_format).collect();
        // One image: the combined format, the descriptor's modifier, the coded extent
        // (plane 0; plane 1 is half of it, `layer_extent`), two plane layouts.
        assert!(combined_format(&layer_formats).unwrap() == vk::Format::G8_B8R8_2PLANE_420_UNORM);
        assert_eq!(plan.modifier, 0x0100_0000_0000_0002, "objects[0]'s modifier");
        assert_eq!(plan.object_index, 0, "one object bound once at offset 0");
        assert_eq!(plan.plane_count, 2);
        assert_eq!(plan.planes[..2], [(0, 128), (16384, 128)]);
        assert_eq!(layer_extent(0, 128, 128), (128, 128), "plane 0 extent is the image extent");
        assert_eq!(layer_extent(1, 128, 128), (64, 64), "plane 1 extent is half, rounded up");
        assert_eq!(layer_extent(0, 1919, 1081), (1919, 1081));
        assert_eq!(layer_extent(1, 1919, 1081), (960, 541));
        // The same descriptor, ten-bit depths, plans the other combined format.
        let mut ten = nuc_descriptor();
        ten.layers[0].drm_format = r16();
        ten.layers[1].drm_format = gr1616();
        let formats: Vec<u32> = ten.layers[..2].iter().map(|layer| layer.drm_format).collect();
        assert!(combined_format(&formats).unwrap() == vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16);
    }

    #[test]
    fn diagnostic_tighten_reads_each_row_at_the_pitch() {
        // Pitch 256 with 128-byte tight rows: row 1 comes from offset 256, not 128 —
        // the distinction the raw plane-1 read exists to make.
        let span: Vec<u8> = (0..512u32).map(|i| (i % 251) as u8).collect();
        let tight = diagnostic_tighten(&span, 256, 128, 2);
        assert_eq!(tight.len(), 256);
        assert_eq!(&tight[..128], &span[..128], "row 0 at offset 0");
        assert_eq!(&tight[128..], &span[256..384], "row 1 at offset pitch");
        // Pitch equal to the tight row is the identity, and a short span zero-pads.
        assert_eq!(diagnostic_tighten(&span[..128], 128, 128, 1).as_slice(), &span[..128]);
        let short = diagnostic_tighten(&span[..16], 128, 128, 1);
        assert_eq!(short.len(), 128);
        assert_eq!(&short[..16], &span[..16]);
        assert!(short[16..].iter().all(|&byte| byte == 0), "the missing tail reads as zero");
    }

    /// The whole-object scan the mapped diagnostic runs on the NUC export: a tight software
    /// chroma row hidden in the object away from its descriptor offset is found there, and
    /// tight there it scores exact, while tight at the descriptor offset — where the object
    /// holds the NUC garble's `[s, ~s]` pairs — scores far below it. The relationships are
    /// the export's (garble at the descriptor offset, tight row somewhere in the object);
    /// only the sizes are shrunk.
    #[test]
    fn diagnostic_object_scan_finds_a_tight_row_away_from_its_descriptor_offset() {
        // The software chroma plane (128 bytes) and its row 0's first 64 bytes.
        let software_chroma: Vec<u8> = (0..128u32).map(|i| (i * 7 + 3) as u8).collect();
        let needle = &software_chroma[..64];
        let mut object = vec![0u8; 4096];
        // At the descriptor offset (1024) the object holds `[s, ~s]` pairs instead.
        for (i, &sample) in software_chroma.iter().take(64).enumerate() {
            object[1024 + 2 * i] = sample;
            object[1024 + 2 * i + 1] = !sample;
        }
        // The tight row itself, contiguous, at 3000.
        object[3000..3000 + 64].copy_from_slice(needle);
        assert_eq!(diagnostic_find_subsequence(&object, needle), Some(3000), "the tight row is found where it sits");
        let at_found = diagnostic_tight_at(&object, 3000, 128, 128, 1);
        assert_eq!(&at_found[..64], needle, "tight at the found offset is the software row");
        let at_descriptor = diagnostic_tight_at(&object, 1024, 128, 128, 1);
        let exact_at_descriptor = at_descriptor.iter().zip(&software_chroma).filter(|(a, b)| a == b).count();
        assert!(exact_at_descriptor < 64, "tight at the descriptor offset is garbled ({exact_at_descriptor} exact of {})", software_chroma.len());
        // Nowhere, empty and over-long needles, and the first of two occurrences.
        assert_eq!(diagnostic_find_subsequence(&object, &[0xFF; 8]), None, "no such tight row in the object");
        assert_eq!(diagnostic_find_subsequence(&object, &[]), Some(0), "an empty needle is found at 0");
        assert_eq!(diagnostic_find_subsequence(&object, &vec![0u8; 8192]), None, "longer than the object is nowhere");
        assert_eq!(diagnostic_find_subsequence(&[1, 2, 1, 2, 3], &[1, 2]), Some(0), "the first occurrence wins");
    }

    /// `diagnostic_tight_at` reads each row at `pitch` from its base offset, and an offset
    /// past the object zero-pads instead of panicking.
    #[test]
    fn diagnostic_tight_at_reads_rows_at_pitch_from_an_offset() {
        let object: Vec<u8> = (0..512u32).map(|i| (i % 251) as u8).collect();
        let tight = diagnostic_tight_at(&object, 16, 256, 128, 2);
        assert_eq!(tight.len(), 256);
        assert_eq!(&tight[..128], &object[16..144], "row 0 at the base offset");
        assert_eq!(&tight[128..], &object[272..400], "row 1 at base offset plus pitch");
        let past = diagnostic_tight_at(&object, 100_000, 128, 128, 1);
        assert_eq!(past.len(), 128);
        assert!(past.iter().all(|&byte| byte == 0), "past the object reads as zero");
    }

    #[test]
    fn import_device_stays_send_and_sync_for_its_arc() {
        // `SurfaceImports` and every `CachedImport` hold the device in an `Arc`, shared
        // across threads: it must stay `Send`+`Sync` (clippy's `arc_with_non_send_sync`
        // fires on the `Arc::new` in `SurfaceImports::start` otherwise).
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<super::ImportDevice>();
        assert_send_sync::<std::sync::Arc<super::ImportDevice>>();
    }

    #[test]
    fn alloc_frame_and_frame_lock_work_without_private_internal_mutex() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // `alloc_frame` zero-initializes the frame (`internal == null`) and `free_frame` frees
        // it cleanly via `av_free` without touching `AVVkFrameInternal`.
        let frame = unsafe { super::alloc_frame() };
        assert!(!frame.is_null());
        let now = unsafe { super::frame_now(frame) };
        assert!(now.internal.is_null());
        // Unregistered frames are safely ignored by lock/unlock hooks.
        unsafe {
            super::lock_frame(ptr::null_mut(), frame);
            super::unlock_frame(ptr::null_mut(), frame);
            super::free_frame(frame);
        }

        // `FrameLock` enforces strict mutual exclusion across threads for `lock_frame`/`unlock_frame`
        // pairs without holding `registry()`.
        let lock = Arc::new(super::FrameLock::default());
        let in_flight = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..4 {
            let lock = lock.clone();
            let in_flight = in_flight.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..200 {
                    lock.with(|| {
                        let prev = in_flight.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(prev, 0, "FrameLock must exclude concurrent holders");
                        std::thread::yield_now();
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn combined_sampled_create_flags_require_mutable_format_for_multiplane_only() {
        let two_plane = super::combined_sampled_create_flags(2);
        assert_eq!(two_plane.len(), 2);
        assert!(
            two_plane[0].contains(vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE),
            "multi-plane sampled imports prefer MUTABLE_FORMAT | EXTENDED_USAGE"
        );
        assert!(
            two_plane[1] == vk::ImageCreateFlags::MUTABLE_FORMAT,
            "multi-plane fallback still requires MUTABLE_FORMAT for per-plane views"
        );
        assert!(
            two_plane.iter().all(|f| !f.contains(vk::ImageCreateFlags::DISJOINT)),
            "single-object combined imports are non-disjoint"
        );
        assert!(
            super::combined_sampled_create_flags(1) == [vk::ImageCreateFlags::empty()],
            "single-plane imports need no multi-plane view flags"
        );
    }
}
