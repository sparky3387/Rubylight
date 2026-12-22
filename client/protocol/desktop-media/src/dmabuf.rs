//! VAAPI pictures without a CPU copy (Linux): the decoder thread exports each decoded surface as
//! DMA-BUFs, one layer per plane (`vaExportSurfaceHandle`), and the presenter makes an EGL image of
//! each layer and binds it to the GL texture of that plane in SDL's NV12 texture, which SDL then
//! draws as any other. Ported from moonlight-qt as Moonlight V+ ships it
//! (`EglImageFactory::exportVAImages`, `VAAPIRenderer::exportEGLImages`); SDL's testffmpeg binds the
//! images to SDL's own textures the same way. Either side failing falls back, logged once, to the
//! CPU mapping (`media::Frame::map_to_memory`).
#![cfg_attr(not(target_os = "linux"), allow(dead_code, reason = "DMA-BUF presentation is Linux-specific"))]

/// `VADRMPRIMESurfaceDescriptor` (va/va_drmcommon.h).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Descriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [Object; 4],
    pub num_layers: u32,
    pub layers: [Layer; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Object {
    pub fd: i32,
    pub size: u32,
    pub drm_format_modifier: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Layer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

const fn fourcc(code: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*code)
}

/// The one-plane layers SDL's NV12 texture holds: luma in R8, chroma in GR88 (red U, green V).
pub const DRM_FORMAT_R8: u32 = fourcc(b"R8  ");
pub const DRM_FORMAT_GR88: u32 = fourcc(b"GR88");
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// `DRM_FORMAT_MOD_LINEAR` (`fourcc_mod_code(NONE, 0)`): row-major memory, no tiling.
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

const EGL_NONE: i32 = 0x3038;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_TRUE: i32 = 1;
const EGL_IMAGE_PRESERVED_KHR: i32 = 0x30D2;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: i32 = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: i32 = 0x3444;

/// Checks that `descriptor` is an NV12 picture exported as separate layers: R8 luma, then GR88
/// chroma, one plane each, in objects it lists.
pub fn check_nv12_layers(descriptor: &Descriptor) -> Result<(), String> {
    if descriptor.num_layers != 2 || descriptor.num_objects == 0 || descriptor.num_objects > 4 {
        return Err(format!("the export has {} layers in {} objects, not NV12's two planes", descriptor.num_layers, descriptor.num_objects));
    }
    for (index, (layer, wanted)) in descriptor.layers.iter().zip([DRM_FORMAT_R8, DRM_FORMAT_GR88]).enumerate() {
        if layer.drm_format != wanted || layer.num_planes != 1 {
            return Err(format!(
                "layer {index} is {} with {} planes, not {}",
                fourcc_name(layer.drm_format),
                layer.num_planes,
                fourcc_name(wanted)
            ));
        }
        if layer.object_index[0] >= descriptor.num_objects {
            return Err(format!("layer {index} names object {} of {}", layer.object_index[0], descriptor.num_objects));
        }
    }
    Ok(())
}

/// Stack-allocated `eglCreateImageKHR` attribute list (at most 18 key/value ints plus `EGL_NONE`).
#[derive(Clone, Copy, Debug)]
pub struct LayerAttributes { values: [i32; 21], len: usize }
impl std::ops::Deref for LayerAttributes {
    type Target = [i32];
    fn deref(&self) -> &[i32] { &self.values[..self.len] }
}

/// The `eglCreateImageKHR` attributes of layer `index` of an NV12 picture of `width` x `height`:
/// chroma is half size, rounded up as SDL sizes its chroma texture. The modifier goes along when
/// EGL takes modifiers and the driver named one (a tiled surface read as linear is garbage).
pub fn layer_attributes(descriptor: &Descriptor, index: usize, width: u32, height: u32, modifiers: bool) -> LayerAttributes {
    let layer = &descriptor.layers[index];
    let object = &descriptor.objects[layer.object_index[0] as usize];
    let (w, h) = if index == 0 { (width, height) } else { (width.div_ceil(2), height.div_ceil(2)) };
    let mut values = [
        EGL_LINUX_DRM_FOURCC_EXT, layer.drm_format as i32, EGL_WIDTH, w as i32, EGL_HEIGHT, h as i32,
        EGL_IMAGE_PRESERVED_KHR, EGL_TRUE, EGL_DMA_BUF_PLANE0_FD_EXT, object.fd,
        EGL_DMA_BUF_PLANE0_OFFSET_EXT, layer.offset[0] as i32, EGL_DMA_BUF_PLANE0_PITCH_EXT, layer.pitch[0] as i32,
        EGL_NONE, 0, 0, 0, 0, 0, 0,
    ];
    let mut len = 14;
    if modifiers && object.drm_format_modifier != DRM_FORMAT_MOD_INVALID {
        values[14..18].copy_from_slice(&[
            EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, (object.drm_format_modifier & 0xffff_ffff) as u32 as i32,
            EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, (object.drm_format_modifier >> 32) as u32 as i32,
        ]);
        len = 18;
    }
    values[len] = EGL_NONE;
    LayerAttributes { values, len: len + 1 }
}

/// How a surface's combined Vulkan import may be used (`vulkan_video::imports`): copied
/// into the presenter's planes, or sampled where the decoder wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CombinedImportKind {
    Copy,
    Sample,
}

/// What the driver lists for one DRM modifier in one Vulkan format
/// (`VkDrmFormatModifierPropertiesEXT`): its memory-plane count and tiling features,
/// or [`ModifierProperties::UNLISTED`] when it lists no such modifier for the format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModifierProperties {
    pub plane_count: Option<u32>,
    pub transfer_src: bool,
    pub sampled_image: bool,
}

impl ModifierProperties {
    /// The driver lists no such modifier for the format.
    pub const UNLISTED: Self = Self { plane_count: None, transfer_src: false, sampled_image: false };
}

/// Whether a surface exported in `descriptor_modifier` may be imported as ONE combined
/// Vulkan explicit-modifier image in `import_modifier` ([`CombinedImport::modifier`])
/// describing `plane_count` memory planes (one per descriptor layer, see
/// [`combined_import`]), and whether in place: `import_properties` is what the driver
/// lists for `import_modifier` in the combined image's multiplane Vulkan format
/// (`ModifierProperties`: plane count, `transfer_src` and `sampled_image` tiling
/// features).
///
/// The descriptor's one modifier describes the whole picture and decides the
/// combined image's memory planes: for Intel Y-tiling it is a two-memory-plane
/// modifier of the multiplane NV12 format, so the driver must list exactly
/// `plane_count` planes for it in the combined format — a listing with more
/// (an auxiliary/CCS plane) or fewer cannot be described from the descriptor's
/// layouts and is refused (the caller falls back visibly). One image per layer
/// cannot represent such a surface: the descriptor modifier on a split R8 or
/// GR88 image misplaces the chroma layer's data on ANV/iHD (its samples land
/// at even byte positions, their complements at the odd ones, NUC mapped-VAAPI
/// diagnostic), and a split image created linear reads the tiled memory as
/// linear; only the combined multiplane image, with every layer's layout as
/// one of its plane layouts, matches what the modifier describes. Sampling
/// in place is taken only where verified, keyed off the descriptor modifier
/// as before: an Intel-tiled surface (vendor 1, any non-linear token: Y-tile,
/// Tile4) is copied instead, because the mapped-VAAPI picture test on ANV/iHD
/// reads black through the sampled route there.
pub fn modifier_combined_import(
    descriptor_modifier: u64,
    import_modifier: u64,
    plane_count: u32,
    import_properties: ModifierProperties,
    want_sampled: bool,
) -> Result<CombinedImportKind, String> {
    if descriptor_modifier == DRM_FORMAT_MOD_INVALID {
        return Err("the driver named no DRM format modifier for the surface".into());
    }
    if import_modifier != descriptor_modifier {
        return Err(format!("import modifier {import_modifier:#x} does not match descriptor modifier {descriptor_modifier:#x}"));
    }
    match import_properties.plane_count {
        None => Err(format!("the driver does not list modifier {descriptor_modifier:#x} for the combined image's Vulkan format")),
        Some(planes) if planes != plane_count => Err(format!(
            "modifier {descriptor_modifier:#x} has {planes} memory planes, but the combined image describes {plane_count} planes from the descriptor's layers"
        )),
        Some(_) => {
            if !import_properties.transfer_src {
                return Err(format!("the driver does not transfer from modifier {descriptor_modifier:#x} images"));
            }
            let intel_tiled = descriptor_modifier != DRM_FORMAT_MOD_LINEAR && descriptor_modifier >> 56 == 1;
            Ok(if want_sampled && import_properties.sampled_image && !intel_tiled {
                CombinedImportKind::Sample
            } else {
                CombinedImportKind::Copy
            })
        }
    }
}

/// One surface's combined explicit Vulkan import plan (`vulkan_video::imports`): ONE
/// image in the multiplane format the descriptor's layer formats stand for
/// (`vulkan_video::imports::combined_format`), with one memory plane per descriptor
/// layer at that layer's offset and pitch (`va_drmcommon.h`'s
/// `layers[].offset[plane]`/`pitch[plane]`, the values FFmpeg's VAAPI-to-DRM export
/// copies verbatim), created with the one modifier — never a list the driver chooses
/// among (`VkImageDrmFormatModifierListCreateInfoEXT` is not used). The modifier is
/// the single object's own (`objects[0]`), the one the descriptor names for the
/// whole picture; the caller still exact-matches it against the driver's modifier
/// properties for the combined format (`modifier_combined_import`), whose plane
/// count must equal `plane_count`. Refusing here is for a descriptor one combined
/// image cannot describe: a layer with more than one plane, layers not all in the
/// single object (one image binds one imported DMA-BUF at offset 0, the layouts
/// carrying the planes' offsets), no layers, or no modifier named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CombinedImport {
    /// The single object the image's memory is imported from: always object 0.
    pub object_index: usize,
    /// The one modifier the image is created with: the descriptor's own, for the
    /// whole picture.
    pub modifier: u64,
    /// Memory planes the explicit layouts describe: one per descriptor layer
    /// (two for a separate-layer NV12/P010 export, one for an interleaved 4:4:4).
    pub plane_count: u32,
    /// Each plane's `(offset, pitch)` in layer order, up to `plane_count`.
    pub planes: [(u64, u64); 4],
}

/// `descriptor` as a [`CombinedImport`], or why one combined image cannot describe it.
pub fn combined_import(descriptor: &Descriptor) -> Result<CombinedImport, String> {
    if descriptor.num_objects != 1 {
        return Err(format!(
            "the export has {} objects, not the one object a combined import binds",
            descriptor.num_objects
        ));
    }
    if descriptor.num_layers == 0 || descriptor.num_layers as usize > descriptor.layers.len() {
        return Err(format!(
            "the export has {} layers, not the one or two a combined import describes",
            descriptor.num_layers
        ));
    }
    let modifier = descriptor.objects[0].drm_format_modifier;
    if modifier == DRM_FORMAT_MOD_INVALID {
        return Err("the driver named no DRM format modifier for the surface".into());
    }
    let mut planes = [(0u64, 0u64); 4];
    for (index, layer) in descriptor.layers[..descriptor.num_layers as usize].iter().enumerate() {
        if layer.num_planes != 1 {
            return Err(format!(
                "layer {index} has {} planes, not the one plane per layer a combined import carries",
                layer.num_planes
            ));
        }
        if layer.object_index[0] != 0 {
            return Err(format!(
                "layer {index} names object {}, not the single object 0 a combined import binds",
                layer.object_index[0]
            ));
        }
        planes[index] = (u64::from(layer.offset[0]), u64::from(layer.pitch[0]));
    }
    Ok(CombinedImport {
        object_index: 0,
        modifier,
        plane_count: descriptor.num_layers,
        planes,
    })
}

#[cfg(test)]
mod modifier_import_tests {
    use super::*;

    /// `I915_FORMAT_MOD_Y_TILED` (`fourcc_mod_code(INTEL, 2)`).
    const INTEL_Y_TILED: u64 = (1 << 56) | 2;
    /// An AMD-vendor tiled modifier (vendor 2).
    const AMD_TILED: u64 = (2 << 56) | 0x8020;

    fn listed(plane_count: u32, transfer_src: bool, sampled_image: bool) -> ModifierProperties {
        ModifierProperties { plane_count: Some(plane_count), transfer_src, sampled_image }
    }

    #[test]
    fn modifier_combined_import_refuses_what_a_combined_image_cannot_describe() {
        assert!(
            modifier_combined_import(DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_INVALID, 1, listed(1, true, true), true).is_err(),
            "no modifier named"
        );
        assert!(
            modifier_combined_import(INTEL_Y_TILED, DRM_FORMAT_MOD_LINEAR, 2, listed(2, true, true), false).is_err(),
            "the import modifier is the descriptor's, never a substitute"
        );
        assert!(
            modifier_combined_import(INTEL_Y_TILED, INTEL_Y_TILED, 2, ModifierProperties::UNLISTED, true).is_err(),
            "descriptor modifier not listed for the combined format"
        );
        assert!(
            modifier_combined_import(DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_LINEAR, 2, listed(2, false, true), false).is_err(),
            "no transfer out of the image"
        );
        // The driver's plane count for the modifier must be the descriptor layers'
        // count: fewer cannot hold the planes, more (an auxiliary/CCS plane) has a
        // layout the descriptor does not carry.
        assert!(
            modifier_combined_import(INTEL_Y_TILED, INTEL_Y_TILED, 2, listed(1, true, true), false).is_err(),
            "a one-plane listing cannot describe the two descriptor planes"
        );
        assert!(
            modifier_combined_import(INTEL_Y_TILED, INTEL_Y_TILED, 2, listed(3, true, true), false).is_err(),
            "an auxiliary third plane has no layout in the descriptor"
        );
        assert!(
            modifier_combined_import(INTEL_Y_TILED, INTEL_Y_TILED, 1, listed(2, true, true), false).is_err(),
            "a single-layer descriptor under a two-plane modifier is refused"
        );
    }

    /// `Descriptor` is handed to libva's `vaExportSurfaceHandle` as a
    /// `VADRMPRIMESurfaceDescriptor` (va_drmcommon.h): the field order below is that struct's,
    /// so a swapped `offset`/`pitch` (or a wrong layer stride) would silently read garbage
    /// plane layouts where they are consumed (`layer_attributes`, `layer_layout`).
    #[test]
    fn descriptor_layout_is_va_drmcommon_s() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(Object, fd), 0);
        assert_eq!(offset_of!(Object, size), 4);
        assert_eq!(offset_of!(Object, drm_format_modifier), 8);
        assert_eq!(std::mem::size_of::<Object>(), 16);
        assert_eq!(offset_of!(Layer, drm_format), 0);
        assert_eq!(offset_of!(Layer, num_planes), 4);
        assert_eq!(offset_of!(Layer, object_index), 8);
        assert_eq!(offset_of!(Layer, offset), 24);
        assert_eq!(offset_of!(Layer, pitch), 40);
        assert_eq!(std::mem::size_of::<Layer>(), 56);
        assert_eq!(offset_of!(Descriptor, fourcc), 0);
        assert_eq!(offset_of!(Descriptor, width), 4);
        assert_eq!(offset_of!(Descriptor, height), 8);
        assert_eq!(offset_of!(Descriptor, num_objects), 12);
        assert_eq!(offset_of!(Descriptor, objects), 16);
        assert_eq!(offset_of!(Descriptor, num_layers), 80);
        assert_eq!(offset_of!(Descriptor, layers), 84);
    }

    #[test]
    fn modifier_combined_import_samples_only_where_verified() {
        // Routing is keyed off the descriptor modifier, as the split import's was:
        // Intel-tiled is copied even where the driver lists sampling, everything
        // else is sampled where verified.
        let own = |modifier: u64, planes: u32, properties: ModifierProperties, want_sampled: bool| {
            modifier_combined_import(modifier, modifier, planes, properties, want_sampled).unwrap()
        };
        assert_eq!(own(DRM_FORMAT_MOD_LINEAR, 1, listed(1, true, true), true), CombinedImportKind::Sample, "linear single plane, sampled, wanted");
        assert_eq!(own(DRM_FORMAT_MOD_LINEAR, 2, listed(2, true, true), true), CombinedImportKind::Sample, "split linear layers: sampled where verified");
        assert_eq!(own(INTEL_Y_TILED, 2, listed(2, true, true), true), CombinedImportKind::Copy, "Intel-tiled on ANV/iHD: copied, never sampled in place");
        assert_eq!(own(INTEL_Y_TILED, 1, listed(1, true, true), true), CombinedImportKind::Copy, "Intel-tiled single plane: copied as before");
        assert_eq!(own(AMD_TILED, 2, listed(2, true, true), true), CombinedImportKind::Sample, "AMD-tiled: sampled as before");
        assert_eq!(own(DRM_FORMAT_MOD_LINEAR, 1, listed(1, true, false), true), CombinedImportKind::Copy, "the driver does not sample it");
        assert_eq!(own(DRM_FORMAT_MOD_LINEAR, 1, listed(1, true, true), false), CombinedImportKind::Copy, "the caller does not want sampling");
    }

    /// The NUC iHD export (128x128 NV12, one object): luma at offset 0, chroma at 16384, both
    /// pitches 128 (bytes a row: 128 R8 samples, 64 GR88 samples), the object's modifier
    /// `fourcc_mod_code(INTEL, 2)` (Y-tiling), the token the driver named.
    fn nuc_descriptor() -> Descriptor {
        let mut descriptor = Descriptor {
            fourcc: fourcc(b"NV12"),
            width: 128,
            height: 128,
            num_objects: 1,
            num_layers: 2,
            ..Default::default()
        };
        descriptor.objects[0] = Object { fd: 7, size: 24576, drm_format_modifier: 0x0100_0000_0000_0002 };
        descriptor.layers[0] = Layer {
            drm_format: DRM_FORMAT_R8,
            num_planes: 1,
            object_index: [0, 0, 0, 0],
            offset: [0, 0, 0, 0],
            pitch: [128, 0, 0, 0],
        };
        descriptor.layers[1] = Layer {
            drm_format: DRM_FORMAT_GR88,
            num_planes: 1,
            object_index: [0, 0, 0, 0],
            offset: [16384, 0, 0, 0],
            pitch: [128, 0, 0, 0],
        };
        descriptor
    }

    #[test]
    fn combined_import_is_one_image_for_the_nuc_descriptor_at_the_layers_layouts() {
        // The NUC shape as one combined image: the descriptor's own Intel Y-tiled
        // modifier (two memory planes of the multiplane format), object 0 bound
        // once at 0, luma and chroma layouts in layer order.
        let plan = combined_import(&nuc_descriptor()).unwrap();
        assert_eq!(plan.modifier, 0x0100_0000_0000_0002, "the descriptor's Intel Y-tiled modifier, objects[0]");
        assert_eq!(plan.object_index, 0);
        assert_eq!(plan.plane_count, 2);
        assert_eq!(plan.planes[0], (0, 128), "luma at offset 0, pitch 128");
        assert_eq!(plan.planes[1], (16384, 128), "chroma at offset 16384, pitch 128");

        // A single-layer descriptor (4:4:4 interleaved) is the same one-plane plan
        // in its own modifier, unchanged.
        let mut descriptor = nuc_descriptor();
        descriptor.num_layers = 1;
        let plan = combined_import(&descriptor).unwrap();
        assert_eq!(plan.modifier, 0x0100_0000_0000_0002, "single layer: the descriptor's modifier");
        assert_eq!(plan.plane_count, 1);
        assert_eq!(plan.planes[0], (0, 128));

        // A multi-layer linear descriptor is already linear.
        let mut descriptor = nuc_descriptor();
        descriptor.objects[0].drm_format_modifier = DRM_FORMAT_MOD_LINEAR;
        let plan = combined_import(&descriptor).unwrap();
        assert_eq!(plan.modifier, DRM_FORMAT_MOD_LINEAR);
        assert_eq!(plan.planes[1], (16384, 128));
    }

    #[test]
    fn combined_import_refuses_what_one_image_cannot_describe() {
        let mut descriptor = nuc_descriptor();
        descriptor.layers[1].num_planes = 2;
        assert!(combined_import(&descriptor).is_err(), "a multi-plane layer's second layout is not carried per layer");

        let mut descriptor = nuc_descriptor();
        descriptor.layers[1].object_index[0] = 1;
        assert!(combined_import(&descriptor).is_err(), "a layer in another object cannot bind with object 0 at offset 0");

        let mut descriptor = nuc_descriptor();
        descriptor.num_objects = 2;
        assert!(combined_import(&descriptor).is_err(), "a multi-object export is refused visibly, not bound partially");

        let mut descriptor = nuc_descriptor();
        descriptor.objects[0].drm_format_modifier = DRM_FORMAT_MOD_INVALID;
        assert!(combined_import(&descriptor).is_err(), "no modifier named");

        let mut descriptor = nuc_descriptor();
        descriptor.num_layers = 0;
        assert!(combined_import(&descriptor).is_err(), "no layers");
    }
}

fn fourcc_name(code: u32) -> String {
    let bytes = code.to_le_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        String::from_utf8_lossy(&bytes).trim_end().to_owned()
    } else {
        format!("{code:#010x}")
    }
}

/// The SDL renderers whose NV12 textures take imported planes: only the OpenGL one, which picks
/// the red-green chroma shader (`SDL_RENDER_OPENGL_NV12_RG_SHADER`) once, when it makes the
/// texture. OpenGL ES reads that hint at every draw, so its imported chroma would be sampled as
/// luminance-alpha (alpha of GR88 is 1: a colour cast with no error).
pub fn imports_into(renderer_name: &str) -> bool {
    renderer_name == "opengl"
}

/// Zero-copy is on unless `NIGHTJAR_DMABUF=0` asks for the CPU mapping (A/B measurements).
pub fn enabled_by_environment(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|value| value != "0")
}

/// Set to 0, every VAAPI picture is exported (`vaExportSurfaceHandle`) and imported anew, as
/// before, instead of once per decoder surface: the way out should a driver mishandle imports
/// that outlive a picture. It covers the OpenGL import (`Importer`) and Vulkan's
/// (`vulkan_video::VaapiMap`).
pub const CACHE_ENVIRONMENT: &str = "NIGHTJAR_DMABUF_CACHE";

/// What `CACHE_ENVIRONMENT` asks for: imports kept per surface, unless 0.
pub fn cache_switched_on(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|value| value != "0")
}

/// `cache_switched_on` of the environment, read once.
pub fn caching() -> bool {
    static CACHING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHING.get_or_init(|| cache_switched_on(std::env::var_os(CACHE_ENVIRONMENT).as_deref()))
}

/// Which pool's surfaces a cache holds imports of: the frames context (its address, kept alive by
/// a reference the cache holds, so no other context can take it) and the picture size the
/// imports were made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation {
    pub frames: usize,
    pub width: u32,
    pub height: u32,
}

/// Imports of a decoder's surfaces (`T`: EGL images, or Vulkan images and their memory), one per
/// surface id, for the surfaces of one frames context. They stay as long as the pool does, so a
/// surface the decoder hands out again is not exported or imported again; a new pool (a decoder
/// reset, another size) drops them all.
pub struct SurfaceCache<T> {
    generation: Option<Generation>,
    entries: Vec<(u32, T)>,
    limit: usize,
}

/// More entries than a pool has surfaces (FFmpeg's VAAPI pools are a few tens): the oldest go.
pub const CACHE_LIMIT: usize = 64;

impl<T> SurfaceCache<T> {
    pub fn new(limit: usize) -> Self {
        Self { generation: None, entries: Vec::new(), limit: limit.max(1) }
    }

    /// Makes the cache one of `generation`'s surfaces; the entries of another one come back, for
    /// the caller to destroy, with whether the generation changed (the caller swaps its frames
    /// context reference then).
    pub fn retarget(&mut self, generation: Generation) -> (bool, Vec<T>) {
        if self.generation == Some(generation) {
            return (false, Vec::new());
        }
        self.generation = Some(generation);
        (true, self.drain())
    }

    pub fn get(&self, surface: u32) -> Option<&T> {
        self.entries.iter().find(|(id, _)| *id == surface).map(|(_, entry)| entry)
    }

    /// Keeps `entry` for `surface`; what that surface held before and, over the limit, the oldest
    /// entries come back, for the caller to destroy.
    pub fn insert(&mut self, surface: u32, entry: T) -> Vec<T> {
        let mut gone: Vec<T> = Vec::new();
        if let Some(at) = self.entries.iter().position(|(id, _)| *id == surface) {
            gone.push(self.entries.remove(at).1);
        }
        while self.entries.len() >= self.limit {
            gone.push(self.entries.remove(0).1);
        }
        self.entries.push((surface, entry));
        gone
    }

    /// Everything, for the caller to destroy; the generation stays.
    pub fn drain(&mut self) -> Vec<T> {
        self.entries.drain(..).map(|(_, entry)| entry).collect()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// The minor of DRM render node `name`, a device path or a sysfs entry (`/dev/dri/renderD129`,
/// `renderD129`); none for any other node.
pub fn render_node_minor(name: &str) -> Option<u32> {
    name.rsplit('/').next()?.strip_prefix("renderD")?.parse().ok()
}

/// Where VAAPI opens for the OpenGL renderer, and the log line that says so. FFmpeg's default
/// device is the first render node (`nodes`, those in /dev/dri), on a hybrid PC often the
/// integrated GPU, whose tiled pictures the other GPU's EGL refuses to import, so every picture
/// would go through memory. VAAPI opens on `display`, the render node of the GPU the renderer's
/// EGL display runs on, when that is another one than the default; otherwise on the default
/// device (none), as it always has: when it is the display's GPU (every single-GPU PC), or when
/// the display's node is unknown (`display`'s error) or not among `nodes`.
pub fn display_vaapi_node(display: Result<u32, String>, nodes: &[u32]) -> (Option<u32>, String) {
    let path = |minor: u32| format!("/dev/dri/renderD{minor}");
    match display {
        Err(why) => (None, format!("VAAPI opens on the default device: the OpenGL renderer's GPU is unknown ({why})")),
        Ok(minor) if !nodes.contains(&minor) => {
            let listed: Vec<_> = nodes.iter().map(|&node| path(node)).collect();
            (None, format!("VAAPI opens on the default device: the OpenGL renderer's GPU, {}, is not among the render nodes here ({})", path(minor), listed.join(", ")))
        }
        Ok(minor) if nodes.iter().min() == Some(&minor) => {
            (None, format!("VAAPI opens on the default device {}, the OpenGL renderer's GPU", path(minor)))
        }
        Ok(minor) => (
            Some(minor),
            format!(
                "VAAPI opens on {}, the OpenGL renderer's GPU, instead of the default device {} (another GPU), so its pictures import without a copy",
                path(minor),
                nodes.iter().min().map_or_else(String::new, |&default| path(default))
            ),
        ),
    }
}

// Linux and macOS (unix): DMA-BUF export/EGL import on Linux, VideoToolbox slot stub on macOS.
#[cfg(unix)]
mod linux;
// Linux and macOS (unix): re-export platform DMA-BUF export and importer types.
#[cfg(unix)]
pub use linux::*;

#[cfg(test)]
mod tests;
