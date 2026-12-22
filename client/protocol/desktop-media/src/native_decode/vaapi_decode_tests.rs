//! Cross-platform unit tests for the native VA-API decoder (`native_decode/vaapi_decode.rs`).

use super::*;
use super::super::hevc::{HEVC_DEFAULT_SCALING_LIST_INTER, HEVC_DEFAULT_SCALING_LIST_INTRA};
use crate::latency_bench::{H264_CLIP, HEVC_CLIP};

/// Regression (NUC, Debian libva 2.22): the probe enumerated
/// `/dev/dri/renderD128` but failed with `libva.so.2: undefined symbol:
/// vaGetDisplayDRM`, because display-from-fd creation is exported by
/// `libva-drm.so.2`, not core libva. The Linux loader must therefore
/// resolve it from the DRM library first (core only as the merged-build
/// fallback — see `linux::resolve_get_display_drm`).
#[test]
fn va_get_display_drm_home_is_libva_drm_not_core_libva() {
    assert_eq!(VA_DRM_LIBRARY, "libva-drm.so.2");
    assert_eq!(VA_CORE_LIBRARY, "libva.so.2");
    assert_ne!(VA_DRM_LIBRARY, VA_CORE_LIBRARY);
}

#[test]
fn va_struct_sizes_match_the_c_headers() {
    use std::mem::{offset_of, size_of};
    // `VAConfigAttrib` is exactly {type, value} — no flags field (va.h
    // 2.22); a stray word here would corrupt every config attrib array.
    assert_eq!(size_of::<VaConfigAttrib>(), 8, "VAConfigAttrib");
    assert_eq!(offset_of!(VaConfigAttrib, attrib_type), 0);
    assert_eq!(offset_of!(VaConfigAttrib, value), 4);
    assert_eq!(offset_of!(VaSurfaceAttrib, attrib_type), 0);
    assert_eq!(offset_of!(VaSurfaceAttrib, flags), 4);
    assert_eq!(offset_of!(VaGenericValue, value_type), 0);
    // `VAGenericValue`'s union holds a pointer member: 8-byte aligned on
    // 64-bit (type word, padding, low+high words), 4-byte on 32-bit.
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<VaGenericValue>(), 16, "VAGenericValue");
        assert_eq!(size_of::<VaSurfaceAttrib>(), 24, "VASurfaceAttrib");
        assert_eq!(
            offset_of!(VaGenericValue, padding),
            4,
            "VAGenericValue padding sits between the type word and the union"
        );
        assert_eq!(
            offset_of!(VaGenericValue, i),
            8,
            "VAGenericValue.i sits in the union, after the type word + padding"
        );
        assert_eq!(offset_of!(VaGenericValue, reserved), 12);
        assert_eq!(
            offset_of!(VaSurfaceAttrib, value),
            8,
            "VASurfaceAttrib.value follows type + flags"
        );
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(size_of::<VaGenericValue>(), 8, "VAGenericValue");
        assert_eq!(size_of::<VaSurfaceAttrib>(), 16, "VASurfaceAttrib");
        assert_eq!(
            offset_of!(VaGenericValue, i),
            4,
            "VAGenericValue.i follows the type word"
        );
        assert_eq!(offset_of!(VaSurfaceAttrib, value), 8);
    }
    assert_eq!(size_of::<VaPictureH264>(), 36, "VAPictureH264");
    assert_eq!(
        size_of::<VaPictureParamsH264>(),
        672,
        "VAPictureParameterBufferH264"
    );
    assert_eq!(size_of::<VaIqMatrixH264>(), 240, "VAIQMatrixBufferH264");
    assert_eq!(
        size_of::<VaSliceParamsH264>(),
        3128,
        "VASliceParameterBufferH264"
    );
    assert_eq!(size_of::<VaPictureHevc>(), 28, "VAPictureHEVC");
    assert_eq!(
        size_of::<VaPictureParamsHevc>(),
        604,
        "VAPictureParameterBufferHEVC"
    );
    assert_eq!(
        size_of::<VaSliceParamsHevc>(),
        264,
        "VASliceParameterBufferHEVC"
    );
    assert_eq!(size_of::<VaIqMatrixHevc>(), 1016, "VAIQMatrixBufferHEVC");
}

#[test]
fn va_profiles_map_from_sps_ids() {
    assert_eq!(
        h264_va_profile(66, true),
        Some(VA_PROFILE_H264_CONSTRAINED_BASELINE)
    );
    assert_eq!(h264_va_profile(66, false), Some(VA_PROFILE_H264_BASELINE));
    assert_eq!(h264_va_profile(77, false), Some(VA_PROFILE_H264_MAIN));
    assert_eq!(h264_va_profile(100, false), Some(VA_PROFILE_H264_HIGH));
    assert_eq!(h264_va_profile(110, false), Some(VA_PROFILE_H264_HIGH10));
    assert_eq!(h264_va_profile(122, false), Some(VA_PROFILE_H264_HIGH422));
    assert_eq!(
        h264_va_profile(244, false),
        Some(VA_PROFILE_H264_HIGH444_PREDICTIVE)
    );
    assert_eq!(
        h264_va_profile(88, false),
        None,
        "no VA Extended profile: refused, not mislabelled"
    );
    assert_eq!(h264_va_profile(999, false), None);
    assert_eq!(hevc_va_profile(1), Some(VA_PROFILE_HEVC_MAIN));
    assert_eq!(hevc_va_profile(2), Some(VA_PROFILE_HEVC_MAIN10));
    assert_eq!(hevc_va_profile(4), None);
}

#[test]
fn probe_offer_needs_vld_and_a_profile_for_the_codec() {
    assert!(probe_offers(
        &[VA_PROFILE_H264_HIGH],
        &[VA_ENTRYPOINT_VLD],
        Codec::H264
    ));
    assert!(
        !probe_offers(&[VA_PROFILE_H264_HIGH], &[2], Codec::H264),
        "no VLD entrypoint"
    );
    assert!(
        !probe_offers(&[VA_PROFILE_H264_HIGH], &[VA_ENTRYPOINT_VLD], Codec::Hevc),
        "H.264 profile does not offer HEVC"
    );
    assert!(
        !probe_offers(&[VA_PROFILE_HEVC_MAIN], &[VA_ENTRYPOINT_VLD], Codec::Av1),
        "AV1 refuses this wave"
    );
}

/// Regression (NUC, Intel iHD): the queried mem-type mask read as 0x0 and
/// session open refused a driver that does offer DRM-PRIME-2, because
/// `VaGenericValue.i` was laid out over the union's padding word. The mask
/// parsing now reads the integer member (see the size/offset pins above);
/// these synthetic attrib arrays pin the mask/pick rules around it.
#[test]
fn surface_mem_type_mask_and_pick_read_the_memory_attrib() {
    fn attrib(attrib_type: u32, i: i32) -> VaSurfaceAttrib {
        VaSurfaceAttrib {
            attrib_type,
            flags: VA_SURFACE_ATTRIB_SETTABLE,
            value: VaGenericValue::integer(i),
        }
    }
    let integer = VaGenericValue::integer(VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 as i32);
    assert_eq!(integer.value_type, VA_GENERIC_VALUE_TYPE_INTEGER);
    assert_eq!(
        integer.i as u32, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
        "the mask value lives in the union's integer member"
    );
    // DRM_PRIME_2 present (iHD's answer alongside VA): mask carries both
    // bits, pick prefers the exportable type.
    let both = (VA_SURFACE_ATTRIB_MEM_TYPE_VA | VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2) as i32;
    let attribs = [
        attrib(1, 0x5652_314e), // PixelFormat (NV12 fourcc): not mem-type
        attrib(VA_SURFACE_ATTRIB_MEMORY_TYPE, both),
    ];
    assert_eq!(
        surface_mem_type_mask(&attribs),
        VA_SURFACE_ATTRIB_MEM_TYPE_VA | VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2
    );
    assert_eq!(
        pick_surface_mem_type(surface_mem_type_mask(&attribs)),
        Some(VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)
    );
    // VA-only: mask is the VA bit, pick falls back to it.
    let va_only = [attrib(
        VA_SURFACE_ATTRIB_MEMORY_TYPE,
        VA_SURFACE_ATTRIB_MEM_TYPE_VA as i32,
    )];
    assert_eq!(
        surface_mem_type_mask(&va_only),
        VA_SURFACE_ATTRIB_MEM_TYPE_VA
    );
    assert_eq!(
        pick_surface_mem_type(surface_mem_type_mask(&va_only)),
        Some(VA_SURFACE_ATTRIB_MEM_TYPE_VA)
    );
    // PRIME_2 alone (no VA bit): still picked.
    assert_eq!(
        pick_surface_mem_type(VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2),
        Some(VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)
    );
    // Absent: no memory attrib (or a zero one) masks to 0 and picks none —
    // the graceful-skip refusal; unrelated attribs never leak bits in.
    assert_eq!(surface_mem_type_mask(&[]), 0);
    assert_eq!(surface_mem_type_mask(&[attrib(1, 123)]), 0);
    assert_eq!(
        surface_mem_type_mask(&[attrib(VA_SURFACE_ATTRIB_MEMORY_TYPE, 0)]),
        0
    );
    assert_eq!(pick_surface_mem_type(0), None);
    // Repeated memory attribs OR together.
    let repeated = [
        attrib(
            VA_SURFACE_ATTRIB_MEMORY_TYPE,
            VA_SURFACE_ATTRIB_MEM_TYPE_VA as i32,
        ),
        attrib(
            VA_SURFACE_ATTRIB_MEMORY_TYPE,
            VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 as i32,
        ),
    ];
    assert_eq!(
        surface_mem_type_mask(&repeated),
        VA_SURFACE_ATTRIB_MEM_TYPE_VA | VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2
    );
}

#[test]
fn ihd_vendor_names_the_mem_type_attrib_quirk() {
    // FFmpeg's iHD quirk match (`AV_VAAPI_DRIVER_QUIRK_ATTRIB_MEMTYPE`):
    // surfaces are allocated with no mem-type attrib on such drivers.
    assert!(surface_mem_type_attrib_unsupported_by(
        "Intel iHD driver - 25.2.3"
    ));
    assert!(surface_mem_type_attrib_unsupported_by(
        "Intel(R) HD Graphics (UBIT)"
    ));
    assert!(!surface_mem_type_attrib_unsupported_by(
        "Mesa Gallium driver 25.0 for AMD"
    ));
    assert!(!surface_mem_type_attrib_unsupported_by(""));
}

/// Regression (NUC, Intel iHD): `vaCreateContext` returned
/// `VA_STATUS_ERROR_ALLOCATION_FAILED` (0x2) after the surfaces were created
/// with no attribs at all on iHD. FFmpeg's frames allocation always sets
/// the NV12 `VASurfaceAttribPixelFormat` attrib and omits only the mem-type
/// attrib under its iHD quirk; the surface batch now carries exactly that.
/// The `flags` word is 0 (the proven C reproducer's bytes): SETTABLE is
/// the capability `vaQuerySurfaceAttributes` reports, and carrying it on
/// the create input was the last byte-level divergence from that array.
#[test]
fn ihd_surfaces_carry_nv12_pixel_format_without_mem_type_attrib() {
    assert_eq!(VA_FOURCC_NV12, 0x3231_564e, "va.h fourcc for NV12");
    assert_eq!(VA_SURFACE_ATTRIB_PIXEL_FORMAT, 1, "va.h enum value");

    let ihd = surface_create_attribs(surface_mem_type_attrib_unsupported_by(
        "Intel iHD driver - 25.2.3",
    ));
    assert_eq!(ihd.len(), 1, "iHD: pixel format only, no mem-type attrib");
    assert_eq!(ihd[0].attrib_type, VA_SURFACE_ATTRIB_PIXEL_FORMAT);
    assert_eq!(
        ihd[0].flags, 0,
        "create inputs carry no capability flags (proven C array)"
    );
    assert_eq!(ihd[0].value.value_type, VA_GENERIC_VALUE_TYPE_INTEGER);
    assert_eq!(ihd[0].value.i as u32, VA_FOURCC_NV12);
    assert!(
        ihd.iter()
            .all(|attrib| attrib.attrib_type != VA_SURFACE_ATTRIB_MEMORY_TYPE),
        "the quirk omits the mem-type attrib, never the pixel format"
    );

    let normal = surface_create_attribs(false);
    assert_eq!(normal.len(), 2, "other drivers also name the VA mem type");
    assert!(normal.iter().any(|attrib| {
        attrib.attrib_type == VA_SURFACE_ATTRIB_PIXEL_FORMAT
            && attrib.value.i as u32 == VA_FOURCC_NV12
    }));
    assert!(normal.iter().any(|attrib| {
        attrib.attrib_type == VA_SURFACE_ATTRIB_MEMORY_TYPE
            && attrib.value.i as u32 == VA_SURFACE_ATTRIB_MEM_TYPE_VA
    }));
}

/// Regression (NUC, Intel iHD): `vaCreateContext` returned
/// `VA_STATUS_ERROR_ALLOCATION_FAILED` (0x2) with `NULL` config attribs
/// after first failing the same way with an unfactored explicit RT-format
/// attrib. The config now carries the `vaGetConfigAttributes`-offered
/// mask masked to the session's single NV12 render target — exactly one
/// `VAConfigAttribRTFormat` entry, never the raw multi-format mask (a
/// config atom must name the format the surfaces/context actually use).
#[test]
fn config_create_attribs_mask_offered_rt_format_to_yuv420() {
    assert_eq!(VA_CONFIG_ATTRIB_RT_FORMAT, 0, "va.h enum value");
    assert_eq!(VA_RT_FORMAT_YUV420, 0x0000_0001, "va.h scalar value");

    let attribs = config_create_attribs(VA_RT_FORMAT_YUV420 | 0x0000_0010 /* RGB32 */);
    assert_eq!(attribs.len(), 1, "one RT-format attrib, nothing else");
    assert_eq!(attribs[0].attrib_type, VA_CONFIG_ATTRIB_RT_FORMAT);
    assert_eq!(
        attribs[0].value, VA_RT_FORMAT_YUV420,
        "the offered mask masked down to the NV12 target this session uses"
    );

    let exact = config_create_attribs(VA_RT_FORMAT_YUV420);
    assert_eq!(
        exact, attribs,
        "an NV12-only offer passes through unchanged"
    );

    let none = config_create_attribs(0x0000_0010);
    assert_eq!(
        none[0].value, 0,
        "no YUV420 offered masks to zero (caller refuses first)"
    );
}

/// Regression (NUC, Intel iHD): `vaCreateContext` returned 0x2
/// (`VA_STATUS_ERROR_ALLOCATION_FAILED`) from arguments identical to a
/// plain-C reproducer's, while every earlier call (display, initialize,
/// queries, `vaCreateSurfaces`) succeeded. The one divergence left was
/// the fd mode: Rust opened the render node with `File::open`
/// (read-only), C with `O_RDWR` — GEM allocation inside context creation
/// needs the writable fd. A session therefore tries read+write only;
/// the probe (initialize + queries + terminate, no allocation) may fall
/// back to read-only.
#[test]
fn render_node_open_modes_require_read_write_for_sessions() {
    assert_eq!(
        render_node_open_modes(true),
        &[RenderNodeOpenMode::ReadWrite],
        "session fd is O_RDWR like the proven C reproducer, never read-only"
    );
    assert_eq!(
        render_node_open_modes(false),
        &[RenderNodeOpenMode::ReadWrite, RenderNodeOpenMode::ReadOnly],
        "probe tries O_RDWR first and may fall back to read-only listing"
    );
}

/// Regression (NUC, Intel iHD): `vaCreateContext` returned 0x2 from
/// arguments that looked identical to a plain C reproducer's, while the
/// C array — `[{type=1, flags=0, value.type=1, value.i=VA_FOURCC_NV12}]`
/// — opened fine. The one byte-level divergence was the surface attrib's
/// `flags` word (SETTABLE here, 0 in C). Pin the exact words every
/// open-path attrib constructor emits, so layout or content drift fails
/// here instead of on the GPU gate: surface attribs (pixel-format and,
/// off-iHD, mem-type), the integer generic value, and the config attrib
/// built from the queried RT-format mask 0x20003.
#[test]
fn va_create_attribs_carry_the_proven_c_words() {
    #[cfg(target_pointer_width = "64")]
    {
        let words: [u32; 4] =
            unsafe { std::mem::transmute(VaGenericValue::integer(VA_FOURCC_NV12 as i32)) };
        assert_eq!(
            words,
            [VA_GENERIC_VALUE_TYPE_INTEGER, 0, VA_FOURCC_NV12, 0,],
            "VAGenericValue integer words: type, padding, i (union low), high"
        );
        let pixel_format: [u32; 6] =
            unsafe { std::mem::transmute(surface_create_attribs(true)[0]) };
        assert_eq!(
            pixel_format,
            [
                VA_SURFACE_ATTRIB_PIXEL_FORMAT,
                0,
                VA_GENERIC_VALUE_TYPE_INTEGER,
                0,
                VA_FOURCC_NV12,
                0,
            ],
            "VASurfaceAttrib pixel-format words as the proven C array carries them"
        );
        let mem_type: [u32; 6] =
            unsafe { std::mem::transmute(surface_create_attribs(false)[1]) };
        assert_eq!(
            mem_type,
            [
                VA_SURFACE_ATTRIB_MEMORY_TYPE,
                0,
                VA_GENERIC_VALUE_TYPE_INTEGER,
                0,
                VA_SURFACE_ATTRIB_MEM_TYPE_VA,
                0,
            ],
            "VASurfaceAttrib mem-type words: same shape, VA mem type"
        );
    }
    #[cfg(target_pointer_width = "32")]
    {
        let words: [u32; 2] =
            unsafe { std::mem::transmute(VaGenericValue::integer(VA_FOURCC_NV12 as i32)) };
        assert_eq!(
            words,
            [VA_GENERIC_VALUE_TYPE_INTEGER, VA_FOURCC_NV12],
            "32-bit VAGenericValue: type word, then the union word"
        );
        let pixel_format: [u32; 4] =
            unsafe { std::mem::transmute(surface_create_attribs(true)[0]) };
        assert_eq!(
            pixel_format,
            [
                VA_SURFACE_ATTRIB_PIXEL_FORMAT,
                0,
                VA_GENERIC_VALUE_TYPE_INTEGER,
                VA_FOURCC_NV12,
            ],
            "32-bit VASurfaceAttrib words: type, flags, generic type, i"
        );
    }
    let config_words: [u32; 2] =
        unsafe { std::mem::transmute(config_create_attribs(0x0002_0003)[0]) };
    assert_eq!(
        config_words,
        [VA_CONFIG_ATTRIB_RT_FORMAT, VA_RT_FORMAT_YUV420],
        "VAConfigAttrib words: RT-format type, queried mask masked to YUV420"
    );
}

#[test]
fn surface_pool_count_matches_the_v4l2_ring_formula() {
    assert_eq!(surface_pool_count(0), 4);
    assert_eq!(surface_pool_count(4), 6);
    assert_eq!(surface_pool_count(32), 16);
}

fn entry(slot: usize, poc: i32, pinned: bool) -> PoolEntry {
    PoolEntry {
        slot,
        poc,
        poc_lsb: poc as u32,
        frame_num: poc as u32,
        bottom_poc: poc,
        is_reference: true,
        pinned,
    }
}

#[test]
fn surface_pool_never_reuses_leased_pinned_or_protected_slots() {
    let mut pool = SurfacePool::new(3);
    assert_eq!(pool.alloc(&[]), Some(0), "first empty slot");
    pool.stamp(entry(0, 10, false));
    assert_eq!(pool.alloc(&[]), Some(1));
    pool.stamp(entry(1, 20, true));
    assert_eq!(pool.alloc(&[]), Some(2));
    pool.stamp(entry(2, 30, false));
    // Full: poc 10 is protected by the next picture's lists, 20 pinned, 30 leased.
    pool.acquire_lease(2);
    assert_eq!(
        pool.alloc(&[10]),
        None,
        "every slot leased, pinned or protected"
    );
    pool.release_lease(2);
    assert_eq!(
        pool.alloc(&[10]),
        Some(2),
        "lowest unprotected POC after release"
    );
    pool.stamp(entry(2, 40, false));
    assert_eq!(
        pool.alloc(&[10, 40]),
        None,
        "10 protected, 20 pinned, 40 protected"
    );
    assert_eq!(
        pool.alloc(&[10]),
        Some(2),
        "40 is the lowest unprotected POC now"
    );
}

#[test]
fn hevc_curr_flags_name_before_after_and_long_term() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut info = crate::native_decode::HevcParser::new()
        .parse_access_unit(&clip.samples[0])
        .unwrap();
    info.poc = 10;
    info.short_term_ref_pic_set.delta_poc_s0 = vec![-2];
    info.short_term_ref_pic_set.used_by_curr_pic_s0 = vec![true];
    info.short_term_ref_pic_set.delta_poc_s1 = vec![2];
    info.short_term_ref_pic_set.used_by_curr_pic_s1 = vec![true];
    info.used_by_curr_pic_lt = vec![true, false];
    let flags = |poc| hevc_curr_flags(&info, poc, &[Some(4), Some(3)]);
    assert_eq!(flags(8), Some(VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE));
    assert_eq!(flags(12), Some(VA_PICTURE_HEVC_RPS_ST_CURR_AFTER));
    assert_eq!(
        flags(4),
        Some(VA_PICTURE_HEVC_LONG_TERM_REFERENCE | VA_PICTURE_HEVC_RPS_ST_CURR_LT)
    );
    assert_eq!(flags(3), Some(VA_PICTURE_HEVC_LONG_TERM_REFERENCE));
    assert_eq!(flags(5), None);
}

#[test]
fn h264_surface_reuse_obeys_both_dpb_marking_and_presenter_leases() {
    let clip = crate::mp4::read(H264_CLIP).unwrap();
    let mut parser = crate::native_decode::Parser::new();
    let first = parser
        .parse_access_unit(Codec::H264, &clip.samples[0])
        .unwrap();
    let mut params = VaSessionParams::h264(&first.params).unwrap();
    assert_eq!(params.max_num_ref_frames, 1);
    let mut dpb = H264Dpb::new(&params);
    let mut pool = SurfacePool::new(params.surface_count());
    let surfaces = [11, 12, 13, 14];
    let idr = dpb.prepare(&pool, &surfaces, &first).unwrap();
    assert!(idr.refs.is_empty() && idr.list0.is_empty());
    // The presenter keeps the IDR beyond the frame where it stops being a reference.
    pool.acquire_lease(idr.target);
    let mut previous = idr.curr;
    for sample in &clip.samples[1..] {
        let info = parser.parse_access_unit(Codec::H264, sample).unwrap();
        let next = dpb.prepare(&pool, &surfaces, &info).unwrap();
        assert_eq!(next.refs, [previous]);
        assert_eq!(next.list0, [previous]);
        assert_ne!(next.target, idr.target);
        assert_ne!(next.curr.surface, previous.surface);
        assert_eq!(next.curr.frame_idx, info.frame_num);
        previous = next.curr;
    }
    let restart = dpb.prepare(&pool, &surfaces, &first).unwrap();
    assert!(restart.refs.is_empty() && restart.list0.is_empty());
    assert_ne!(restart.target, idr.target);
    pool.release_lease(idr.target);
    assert_eq!(
        dpb.prepare(&pool, &surfaces, &first).unwrap().target,
        idr.target
    );

    params.max_num_ref_frames = 16;
    assert_eq!(
        params.surface_count(),
        18,
        "references + target + presenter"
    );
}

#[test]
fn h264_builders_pin_fields_from_the_bundled_clip() {
    let clip = crate::mp4::read(H264_CLIP).expect("bundled H.264 clip");
    let mut parser = crate::native_decode::Parser::new();
    let info = parser
        .parse_access_unit(Codec::H264, &clip.samples[0])
        .expect("first AU parses");
    let h264 = info.params.h264.as_ref().unwrap();
    assert!(h264.frame_mbs_only_flag, "the clip is frame pictures");
    let curr = VaRefH264 {
        surface: 7,
        frame_idx: 3,
        flags: VA_PICTURE_H264_SHORT_TERM_REFERENCE,
        top_poc: info.poc,
        bottom_poc: info.poc + info.delta_poc_bottom,
    };
    let pic = build_h264_picture_params(&info, curr, &[]).unwrap();
    assert_eq!(pic.curr_pic.picture_id, 7);
    assert_eq!(pic.curr_pic.frame_idx, 3);
    assert_eq!(
        pic.picture_width_in_mbs_minus1, h264.pic_width_in_mbs_minus1 as u16,
        "SPS width in MBs"
    );
    assert_eq!(pic.bit_depth_luma_minus8, 0, "8-bit clip");
    assert_eq!(
        pic.num_ref_frames,
        info.params.max_num_ref_frames.min(16) as u8
    );
    assert_eq!(pic.frame_num, info.frame_num as u16);
    assert_eq!(
        pic.seq_fields & 0b11,
        info.params.chroma_format_idc as u32,
        "4:2:0"
    );
    assert_ne!(pic.seq_fields & (1 << 4), 0, "frame_mbs_only_flag bit");
    assert_eq!(pic.pic_fields & 1, u32::from(h264.entropy_coding_mode_flag));
    assert_ne!(
        pic.pic_fields & (1 << 10),
        0,
        "reference_pic_flag for the IDR"
    );
    assert_eq!(
        pic.reference_frames[0].flags, VA_PICTURE_H264_INVALID,
        "empty DPB filler"
    );
    assert_eq!(pic.reference_frames[0].picture_id, VA_INVALID_SURFACE);
    let iq = build_h264_iq_matrix(&info).unwrap();
    assert_eq!(iq.scaling_list_4x4, h264.pps_scaling_lists_4x4);
    assert_eq!(iq.scaling_list_8x8[0], h264.pps_scaling_lists_8x8[0]);
    let slice = build_h264_slice_params(&info, 0, &[], &[], 4, 100).unwrap();
    assert_eq!(slice.slice_data_offset, 4);
    assert_eq!(slice.slice_data_size, 100);
    assert_eq!(slice.slice_data_flag, VA_SLICE_DATA_FLAG_ALL);
    assert_eq!(
        slice.slice_data_bit_offset, info.slices[0].header_bit_size as u16,
        "cros-codecs counts the NAL header byte inside header_bit_size, so the VA bit offset is it verbatim (adding 8 again started the driver 8 bits late)"
    );
    assert_eq!(slice.first_mb_in_slice, 0);
    assert_eq!(slice.slice_type, h264_slice_type_raw(info.slice_type));
    assert_eq!(slice.slice_qp_delta, info.slices[0].slice_qp_delta);
    assert_eq!(slice.ref_pic_list0[0].flags, VA_PICTURE_H264_INVALID);
    // The session-params translation accepts the clip and refuses 10-bit shapes.
    let session = VaSessionParams::h264(&info.params).unwrap();
    assert_eq!(session.profile, VA_PROFILE_H264_HIGH);
    assert_eq!((session.coded_width, session.coded_height), (1920, 1088));
    let mut ten_bit = info.params.clone();
    ten_bit.bit_depth_luma = 10;
    assert!(
        VaSessionParams::h264(&ten_bit).is_err(),
        "10-bit refuses this wave"
    );
}

#[test]
fn hevc_builders_pin_fields_from_the_bundled_clip() {
    let clip = crate::mp4::read(HEVC_CLIP).expect("bundled HEVC clip");
    let mut parser = crate::native_decode::HevcParser::new();
    let info = parser
        .parse_access_unit(&clip.samples[0])
        .expect("first AU parses");
    let params = VaSessionParams::hevc(&info.params).expect("8-bit clip opens");
    assert_eq!(params.profile, VA_PROFILE_HEVC_MAIN);
    assert_eq!((params.coded_width, params.coded_height), (1920, 1080));
    let pic = build_hevc_picture_params(&info, 9, &[]).unwrap();
    assert_eq!(pic.curr_pic.picture_id, 9);
    assert_eq!(pic.curr_pic.pic_order_cnt, info.poc);
    assert_eq!(pic.pic_width_in_luma_samples, 1920);
    assert_eq!(pic.pic_height_in_luma_samples, 1080);
    assert_eq!(pic.pic_fields & 0b11, 1, "chroma_format_idc 4:2:0");
    assert_eq!(pic.bit_depth_luma_minus8, 0);
    assert_eq!(
        pic.sps_max_dec_pic_buffering_minus1 as u32,
        info.max_dec_pic_buffering_minus1
    );
    assert_ne!(
        pic.slice_parsing_fields & (1 << 12),
        0,
        "IdrPicFlag on the first AU"
    );
    assert_eq!(pic.reference_frames[0].flags, VA_PICTURE_HEVC_INVALID);
    let iq = build_hevc_iq_matrix(&info).unwrap();
    let default_lists;
    let lists = if info.params.pps_scaling_list_data_present_flag {
        &info.params.pps_scaling_lists
    } else if info.params.scaling_list_data_present_flag {
        &info.params.scaling_lists
    } else {
        default_lists = hevc_default_scaling_lists();
        &default_lists
    };
    assert_eq!(iq.scaling_list_4x4, lists.scaling_list_4x4);
    assert_eq!(iq.scaling_list_16x16, lists.scaling_list_16x16);
    let slice = build_hevc_slice_params(&info, 0, &[], &[], 3, 100).unwrap();
    assert_eq!(slice.slice_data_offset, 3);
    assert_eq!(slice.slice_data_size, 100);
    assert_eq!(slice.slice_segment_address, 0);
    assert_eq!(
        info.slices[0].header_bit_size % 8,
        0,
        "byte_alignment() pads the parsed header to a whole byte"
    );
    assert!(
        info.slices[0].header_bit_size >= 16,
        "cros-codecs counts the 16-bit NAL header inside header_bit_size"
    );
    assert_eq!(
        slice.slice_data_byte_offset,
        info.slices[0].header_bit_size.div_ceil(8) as u32,
        "header_bit_size already includes the NAL header (FFmpeg's data_offset); adding 2 again started CABAC 2 bytes late (NUC DECODING_ERROR)"
    );
    assert_eq!(
        slice.ref_pic_list[0][0], 0xff,
        "no references on the first AU"
    );
    assert_eq!(
        slice.long_slice_flags & 1,
        1,
        "LastSliceOfPic for a one-slice picture"
    );
    assert_eq!(
        (slice.long_slice_flags >> 2) & 0b11,
        hevc_slice_type_raw(info.slice_type),
        "HEVC raw slice_type"
    );
}

/// Regression: the parser stores the two signalled 32x32 scaling lists in
/// slots 0 and 3 (cros-codecs steps matrixId by 3 for that size; slot 1 is
/// never written), so the VA IQ matrix must take slots 0 and 3 — taking
/// [1] handed the driver a zero chroma 32x32 list and zero DC coefficient.
/// FFmpeg's `sl[3][i * 3]` and this tree's Vulkan/D3D12 builders agree.
#[test]
fn hevc_iq_matrix_takes_32x32_slots_0_and_3() {
    let clip = crate::mp4::read(HEVC_CLIP).expect("bundled HEVC clip");
    let mut parser = crate::native_decode::HevcParser::new();
    let info = parser
        .parse_access_unit(&clip.samples[0])
        .expect("first AU parses");
    let mut info = info;
    info.params.pps_scaling_list_data_present_flag = false;
    info.params.scaling_list_data_present_flag = true;
    info.params.scaling_lists.scaling_list_32x32[1] = [7; 64];
    info.params.scaling_lists.scaling_list_32x32[3] = [9; 64];
    info.params.scaling_lists.scaling_list_dc_coef_minus8_32x32 = [0, 5, 0, 8, 0, 0];
    let iq = build_hevc_iq_matrix(&info).unwrap();
    assert_eq!(
        iq.scaling_list_32x32[0],
        info.params.scaling_lists.scaling_list_32x32[0]
    );
    assert_eq!(
        iq.scaling_list_32x32[1], info.params.scaling_lists.scaling_list_32x32[3],
        "second 32x32 list is slot 3, not the never-written slot 1"
    );
    assert_eq!(
        iq.scaling_list_dc_32x32,
        [8, 16],
        "DC coefficients follow slots 0 and 3, plus 8"
    );
}

/// Regression (NUC iHD gate): the bench clip's first AU carries WPP entry
/// points the VA-API rung refused wholesale (`num_entry_point_offsets > 0`).
/// The slice parameters now carry the segment's count and subsets-array
/// start, and the subsets buffer carries its raw `entry_point_offset_minus1`
/// values.
#[test]
fn hevc_tiled_clip_slice_params_carry_entry_point_subsets() {
    let clip = crate::mp4::read(HEVC_CLIP).expect("bundled HEVC clip");
    let mut parser = crate::native_decode::HevcParser::new();
    let info = parser
        .parse_access_unit(&clip.samples[0])
        .expect("first AU parses");
    assert!(
        info.num_entry_point_offsets > 0,
        "the clip AU is the entry-point stream the gate refused"
    );
    let slice = build_hevc_slice_params(&info, 0, &[], &[], 3, 100).unwrap();
    assert_eq!(
        slice.num_entry_point_offsets as u32, info.num_entry_point_offsets,
        "slice count mirrors the signalled count"
    );
    assert_eq!(
        slice.entry_offset_to_subset_array, 0,
        "first segment starts the array"
    );
    let subsets = build_hevc_subsets_buffer(&info).unwrap();
    assert_eq!(
        subsets, info.slices[0].entry_point_offset_minus1,
        "subsets buffer carries the raw minus-1 values"
    );
    assert_eq!(subsets.len(), slice.num_entry_point_offsets as usize);
    // Pinned from the clip's first AU (WPP sync: 17 CTB rows, hence 16 entry
    // points; sizes are the signalled minus-1 values, row 0 largest on the IDR).
    assert_eq!(slice.num_entry_point_offsets, 16);
    assert_eq!(subsets[..3], [11011, 10568, 10420]);
    assert_eq!(subsets[15], 91, "last WPP row's signalled size minus 1");
    assert_eq!(info.slices[0].entry_point_offsets[0], 11012);
    // A second segment's offsets start after the first segment's in the array.
    let mut two = info.clone();
    let mut second = two.slices[0].clone();
    second.entry_point_offset_minus1 = vec![10, 20];
    second.entry_point_offsets = vec![11, 31];
    two.slices.push(second);
    let second_params = build_hevc_slice_params(&two, 1, &[], &[], 3, 100).unwrap();
    assert_eq!(second_params.num_entry_point_offsets, 2);
    assert_eq!(
        second_params.entry_offset_to_subset_array, slice.num_entry_point_offsets,
        "second segment starts where the first segment's entries end"
    );
    let mut expected = subsets.clone();
    expected.extend_from_slice(&[10, 20]);
    assert_eq!(build_hevc_subsets_buffer(&two).unwrap(), expected);
    assert_eq!(VA_SUBSETS_PARAMETER_BUFFER_TYPE, 57);
}

/// Past the iHD subsets capacity (440 entries) the builders refuse visibly
/// with the capacity named, instead of truncating into the driver struct.
#[test]
fn hevc_entry_point_overflow_refuses_with_the_capacity_named() {
    let clip = crate::mp4::read(HEVC_CLIP).expect("bundled HEVC clip");
    let mut parser = crate::native_decode::HevcParser::new();
    let mut info = parser
        .parse_access_unit(&clip.samples[0])
        .expect("first AU parses");
    let over = HEVC_SUBSET_MAX_ENTRY_POINTS + 1;
    info.slices[0].entry_point_offset_minus1 = vec![0; over];
    info.slices[0].entry_point_offsets = (1..=over as u32).collect();
    info.num_entry_point_offsets = over as u32;
    let named_capacity = |error: &VaapiDecodeError| {
        matches!(error, VaapiDecodeError::BadParams(message)
            if message.contains("440"))
    };
    assert!(
        named_capacity(&build_hevc_subsets_buffer(&info).unwrap_err()),
        "subsets builder refuses over-capacity counts"
    );
    assert!(
        named_capacity(&build_hevc_slice_params(&info, 0, &[], &[], 3, 100).unwrap_err()),
        "slice builder refuses over-capacity counts"
    );
    // Exactly at capacity still builds (the boundary is inclusive).
    info.slices[0].entry_point_offset_minus1 = vec![0; HEVC_SUBSET_MAX_ENTRY_POINTS];
    info.slices[0].entry_point_offsets = (1..=HEVC_SUBSET_MAX_ENTRY_POINTS as u32).collect();
    assert_eq!(
        build_hevc_subsets_buffer(&info).unwrap().len(),
        HEVC_SUBSET_MAX_ENTRY_POINTS
    );
    assert_eq!(
        build_hevc_slice_params(&info, 0, &[], &[], 3, 100)
            .unwrap()
            .num_entry_point_offsets as usize,
        HEVC_SUBSET_MAX_ENTRY_POINTS
    );
}

#[test]
fn slice_span_finds_the_start_code_before_the_nal_header() {
    let au = [0u8, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x41, 3];
    assert_eq!(slice_data_span_in(&au, 4, 7), Some((0, 4)));
    assert_eq!(slice_data_span_in(&au, 10, 12), Some((7, 3)));
    assert_eq!(slice_data_span_in(&au, 0, 2), Some((0, 0)), "raw head NAL");
    assert_eq!(slice_data_span_in(&au, 4, 99), None, "range past the AU");
}

#[test]
fn hevc_long_term_lists_resolve_aliases_without_reusing_a_leased_surface() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = crate::native_decode::HevcParser::new();
    parser.parse_access_unit(&clip.samples[0]).unwrap();
    let mut info = parser.parse_access_unit(&clip.samples[1]).unwrap();
    info.params.log2_max_pic_order_cnt_lsb_minus4 = 4;
    info.poc = 257;
    info.pic_order_cnt_lsb = 1;
    info.num_ref_idx_l0_active_minus1 = 0;
    info.short_term_ref_pic_set = Default::default();
    info.short_term_ref_pic_set.delta_poc_s0 = vec![-1];
    info.short_term_ref_pic_set.used_by_curr_pic_s0 = vec![false];
    info.short_term_ref_poc_deltas = vec![-1];
    info.num_long_term_sps = 0;
    info.num_long_term_pics = 1;
    info.poc_lsb_lt = vec![0];
    info.used_by_curr_pic_lt = vec![true];
    info.delta_poc_msb_present_flag = vec![false];
    info.delta_poc_msb_cycle_lt = vec![1];

    // The first slot has the same low bits as the desired anchor.
    let surfaces = [11, 12, 13, 14];
    let mut pool = SurfacePool::new(surfaces.len());
    pool.stamp(PoolEntry {
        poc_lsb: 0,
        ..entry(0, 256, false)
    });
    pool.stamp(entry(1, 0, false));
    pool.acquire_lease(0);
    assert!(matches!(
        pool.prepare_hevc(&surfaces, &info),
        Err(VaapiDecodeError::BadParams(_))
    ));
    info.delta_poc_msb_present_flag[0] = true;
    let picture = pool.prepare_hevc(&surfaces, &info).unwrap();
    assert_eq!(picture.refs[0].flags, 0, "retained for future use");
    assert_eq!(picture.refs[usize::from(picture.list0[0])].poc, 0);

    // 256 drops out of the reference set while the presenter still holds
    // it. It can neither alias the IDR nor be used as a decode target.
    info.poc = 258;
    info.pic_order_cnt_lsb = 2;
    pool.prepare_hevc(&surfaces, &info).unwrap();
    info.poc = 259;
    info.pic_order_cnt_lsb = 3;
    info.delta_poc_msb_present_flag[0] = false;
    let picture = pool.prepare_hevc(&surfaces, &info).unwrap();
    assert_ne!(picture.target, 0);
    assert_eq!(picture.refs[usize::from(picture.list0[0])].poc, 0);
    pool.release_lease(0);
    assert_eq!(pool.alloc(&[]), Some(0));
}

#[test]
fn hevc_rotating_long_term_references_survive_poc_wrap_without_surface_exhaustion() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = crate::native_decode::HevcParser::new();
    let idr = parser.parse_access_unit(&clip.samples[0]).unwrap();
    let mut info = parser.parse_access_unit(&clip.samples[1]).unwrap();
    info.params.log2_max_pic_order_cnt_lsb_minus4 = 4;
    info.num_ref_idx_l0_active_minus1 = 0;
    info.short_term_ref_pic_set = Default::default();
    info.num_long_term_sps = 0;

    // The 720p60 stream had eight surfaces, a retained IDR and three
    // rotating anchors. The presenter keeps the last successful lease.
    let surfaces = [11, 12, 13, 14, 15, 16, 17, 18];
    let mut pool = SurfacePool::new(surfaces.len());
    let first = pool.prepare_hevc(&surfaces, &idr).unwrap();
    let mut held = first.target;
    pool.acquire_lease(held);
    let mut anchors = [Some(0), None, None, None];
    let mut drops = 0;
    let mut first_drop = None;
    for number in 2..=1423 {
        let poc = number - 1;
        let mark = (number % 4 == 0).then(|| ((number / 4 - 1) % 3 + 1) as usize);
        if let Some(slot) = mark {
            anchors[slot] = None;
        }
        info.poc = poc;
        info.pic_order_cnt_lsb = (poc & 255) as u32;
        let mut active: Vec<i32> = anchors.iter().flatten().copied().collect();
        active.sort_unstable_by(|a, b| b.cmp(a));
        let short = !active.contains(&(poc - 1));
        info.short_term_ref_pic_set.delta_poc_s0 = vec![-1; usize::from(short)];
        info.short_term_ref_pic_set.used_by_curr_pic_s0 = vec![true; usize::from(short)];
        info.short_term_ref_poc_deltas = info.short_term_ref_pic_set.delta_poc_s0.clone();
        info.num_long_term_pics = active.len() as u8;
        info.poc_lsb_lt = active.iter().map(|p| (p & 255) as u32).collect();
        info.delta_poc_msb_present_flag = vec![true; active.len()];
        info.delta_poc_msb_cycle_lt = active
            .iter()
            .map(|p| (poc / 256 - p / 256) as u32)
            .collect();
        info.used_by_curr_pic_lt = active.iter().map(|p| *p == poc - 1).collect();
        if let Some(slot) = mark {
            anchors[slot] = Some(poc);
        }
        match pool.prepare_hevc(&surfaces, &info) {
            Ok(picture) => {
                assert_ne!(picture.target, held);
                assert_eq!(picture.refs.len(), active.len() + usize::from(short));
                assert_eq!(picture.refs[usize::from(picture.list0[0])].poc, poc - 1);
                pool.release_lease(held);
                held = picture.target;
                pool.acquire_lease(held);
            }
            Err(VaapiDecodeError::PipelineFull) => {
                first_drop.get_or_insert(number);
                drops += 1;
            }
            Err(error) => panic!("frame {number}: {error}"),
        }
    }
    assert_eq!((first_drop, drops), (None, 0));
}

#[test]
fn hevc_ref_list_indices_resolve_by_poc() {
    let clip = crate::mp4::read(HEVC_CLIP).expect("bundled HEVC clip");
    let mut parser = crate::native_decode::HevcParser::new();
    let mut infos = Vec::new();
    for au in &clip.samples[..4.min(clip.samples.len())] {
        infos.push(parser.parse_access_unit(au).expect("clip AU parses"));
    }
    // Pretend the first three pictures occupy reference slots 0..2 at their POCs;
    // the fourth picture's lists must name them by index where used.
    let refs: Vec<_> = infos[..3].iter().map(|info| info.poc).collect();
    let info = &infos[3.min(infos.len() - 1)];
    let (list0, n0, list1, n1) = hevc_ref_list_indices(info, &refs, &[]);
    for (index, entry) in list0[..n0].iter().enumerate() {
        assert_ne!(*entry, 0xff, "list0 entry {index} resolves");
        assert!((*entry as usize) < refs.len());
    }
    for (index, entry) in list1[..n1].iter().enumerate() {
        assert_ne!(*entry, 0xff, "list1 entry {index} resolves");
        assert!((*entry as usize) < refs.len());
    }
    assert!(n0 <= 15 && n1 <= 15);
}

#[test]
fn h264_dpb_prepare_applies_rplm_and_slot_based_ltr_frame_idx() {
    use crate::native_decode::types::{MmcoOp, RefPicListModification};
    let clip = crate::mp4::read(H264_CLIP).unwrap();
    let mut parser = crate::native_decode::Parser::new();
    let first = parser
        .parse_access_unit(Codec::H264, &clip.samples[0])
        .unwrap();
    let mut params = VaSessionParams::h264(&first.params).unwrap();
    params.max_num_ref_frames = 4;
    let mut dpb = H264Dpb::new(&params);
    let mut pool = SurfacePool::new(params.surface_count());
    let surfaces = [10, 11, 12, 13, 14, 15];

    // Frame 0: IDR with long_term_reference_flag = true -> LT0, frame_idx = 0 (not info.frame_num!).
    let mut idr = first.clone();
    idr.frame_num = 5;
    idr.poc = 0;
    idr.ref_marking.long_term_reference_flag = true;
    let p0 = dpb.prepare(&pool, &surfaces, &idr).unwrap();
    assert_eq!(p0.curr.flags, VA_PICTURE_H264_LONG_TERM_REFERENCE);
    assert_eq!(
        p0.curr.frame_idx, 0,
        "IDR with long_term_reference_flag must report long_term_frame_idx 0"
    );

    // Frame 1: non-reference frame sharing frame_num = 5 must NOT inherit LT flags.
    let mut non_ref = first.clone();
    non_ref.is_idr = false;
    non_ref.is_reference = false;
    non_ref.nal_ref_idc = 0;
    non_ref.frame_num = 5;
    non_ref.poc = 2;
    non_ref.slice_type = SliceKind::P;
    let p1 = dpb.prepare(&pool, &surfaces, &non_ref).unwrap();
    assert_eq!(p1.curr.flags, 0);
    assert_eq!(p1.curr.frame_idx, 5);

    // Frame 2: short-term reference frame_num = 1, poc = 4.
    let mut st = first.clone();
    st.is_idr = false;
    st.frame_num = 1;
    st.poc = 4;
    st.slice_type = SliceKind::P;
    let p2 = dpb.prepare(&pool, &surfaces, &st).unwrap();
    assert_eq!(p2.curr.flags, VA_PICTURE_H264_SHORT_TERM_REFERENCE);
    assert_eq!(p2.curr.frame_idx, 1);

    // Frame 3: P-slice with num_ref_idx_l0_active = 1 and RPLM selecting LT0 (p0.curr.surface).
    // Without RPLM, default list0 would contain [p2.curr] (frame_num = 1).
    let mut rfi = first.clone();
    rfi.is_idr = false;
    rfi.frame_num = 2;
    rfi.poc = 6;
    rfi.slice_type = SliceKind::P;
    rfi.num_ref_idx_l0_active = 1;
    rfi.ref_list_modification_l0 = vec![
        RefPicListModification {
            modification_of_pic_nums_idc: 2,
            abs_diff_pic_num_minus1: 0,
            long_term_pic_num: 0,
        },
        RefPicListModification {
            modification_of_pic_nums_idc: 3,
            abs_diff_pic_num_minus1: 0,
            long_term_pic_num: 0,
        },
    ];
    let p3 = dpb.prepare(&pool, &surfaces, &rfi).unwrap();
    assert_eq!(p3.list0.len(), 1);
    assert_eq!(
        p3.list0[0].surface, p0.curr.surface,
        "RPLM idc=2 must place LT0 into RefPicList0[0]"
    );
    assert_eq!(p3.list0[0].frame_idx, 0);
    assert_eq!(p3.list0[0].flags, VA_PICTURE_H264_LONG_TERM_REFERENCE);
    let slice_params = build_h264_slice_params(&rfi, 0, &p3.list0, &p3.list1, 4, 100).unwrap();
    assert_eq!(slice_params.ref_pic_list0[0].picture_id, p0.curr.surface);
    assert_eq!(slice_params.ref_pic_list0[0].frame_idx, 0);
    assert_eq!(
        slice_params.ref_pic_list0[0].flags,
        VA_PICTURE_H264_LONG_TERM_REFERENCE
    );

    // Frame 4: MMCO op 5 + op 4 + op 6 (LT2) with coded frame_num = 9 (resets slot.frame_num = 0).
    // Slot-based lookup still sees LT2 and sets curr.frame_idx = 2.
    let mut op5_op6 = first;
    op5_op6.is_idr = false;
    op5_op6.frame_num = 9;
    op5_op6.poc = 12;
    op5_op6.slice_type = SliceKind::P;
    op5_op6.ref_marking.adaptive = true;
    op5_op6.ref_marking.ops = vec![
        MmcoOp {
            operation: 5,
            difference_of_pic_nums_minus1: 0,
            long_term_pic_num: 0,
            long_term_frame_idx: 0,
            max_long_term_frame_idx_plus1: 0,
        },
        MmcoOp {
            operation: 4,
            difference_of_pic_nums_minus1: 0,
            long_term_pic_num: 0,
            long_term_frame_idx: 0,
            max_long_term_frame_idx_plus1: 3,
        },
        MmcoOp {
            operation: 6,
            difference_of_pic_nums_minus1: 0,
            long_term_pic_num: 0,
            long_term_frame_idx: 2,
            max_long_term_frame_idx_plus1: 0,
        },
    ];
    pool.acquire_lease(p3.target);
    let p4 = dpb.prepare(&pool, &surfaces, &op5_op6).unwrap();
    assert_eq!(p4.curr.flags, VA_PICTURE_H264_LONG_TERM_REFERENCE);
    assert_eq!(p4.curr.frame_idx, 2);
    pool.release_lease(p3.target);
}

#[test]
fn hevc_iq_matrix_uses_table_defaults_when_scaling_lists_absent() {
    let clip = crate::mp4::read(HEVC_CLIP).expect("bundled HEVC clip");
    let mut parser = crate::native_decode::HevcParser::new();
    let mut info = parser
        .parse_access_unit(&clip.samples[0])
        .expect("first AU parses");
    info.params.scaling_list_enabled_flag = true;
    info.params.scaling_list_data_present_flag = false;
    info.params.scaling_lists = Default::default();
    info.params.pps_scaling_list_data_present_flag = false;
    info.params.pps_scaling_lists = Default::default();

    let iq = build_hevc_iq_matrix(&info).unwrap();
    assert_eq!(iq.scaling_list_4x4, [[16; 16]; 6]);
    assert_eq!(iq.scaling_list_8x8[0], HEVC_DEFAULT_SCALING_LIST_INTRA);
    assert_eq!(iq.scaling_list_8x8[3], HEVC_DEFAULT_SCALING_LIST_INTER);
    assert_eq!(iq.scaling_list_16x16[0], HEVC_DEFAULT_SCALING_LIST_INTRA);
    assert_eq!(iq.scaling_list_16x16[5], HEVC_DEFAULT_SCALING_LIST_INTER);
    assert_eq!(iq.scaling_list_32x32[0], HEVC_DEFAULT_SCALING_LIST_INTRA);
    assert_eq!(iq.scaling_list_32x32[1], HEVC_DEFAULT_SCALING_LIST_INTER);
    assert_eq!(iq.scaling_list_dc_16x16, [16; 6]);
    assert_eq!(iq.scaling_list_dc_32x32, [16; 2]);
}

#[test]
fn hevc_ref_list_indices_build_gpb_l1_bidirectional_and_modified_lists() {
    let clip = crate::mp4::read(HEVC_CLIP).expect("bundled HEVC clip");
    let mut parser = crate::native_decode::HevcParser::new();
    let _ = parser
        .parse_access_unit(&clip.samples[0])
        .expect("first AU parses");
    let mut info = parser
        .parse_access_unit(&clip.samples[1])
        .expect("second AU parses");

    // 1) GPB / low-delay B frame: StCurrAfter empty, StCurrBefore has [8, 6], LtCurr has [0].
    // Refs in slot order: [0 (POC 0), 1 (POC 6), 2 (POC 8)].
    info.slice_type = SliceKind::B;
    info.poc = 10;
    info.num_ref_idx_l0_active_minus1 = 2;
    info.num_ref_idx_l1_active_minus1 = 2;
    info.short_term_ref_pic_set = Default::default();
    info.short_term_ref_pic_set.delta_poc_s0 = vec![-2, -4];
    info.short_term_ref_pic_set.used_by_curr_pic_s0 = vec![true, true];
    info.short_term_ref_poc_deltas = vec![-2, -4];
    info.num_long_term_sps = 0;
    info.num_long_term_pics = 1;
    info.used_by_curr_pic_lt = vec![true];
    info.ref_pic_list_modification = Default::default();
    let refs = [0, 6, 8];
    let lt = [Some(0)];
    let (l0, n0, l1, n1) = hevc_ref_list_indices(&info, &refs, &lt);
    assert_eq!(
        &l0[..n0],
        &[2, 1, 0],
        "L0: StCurrBefore, StCurrAfter, LtCurr"
    );
    assert_eq!(
        &l1[..n1],
        &[2, 1, 0],
        "GPB L1 must include StCurrBefore and LtCurr (not all-0xFF)"
    );

    // 2) Bidirectional B frame with both StCurrBefore [8] and StCurrAfter [12] and LtCurr [0]:
    // L0 = [8 (2), 12 (3), 0 (0)], L1 = [12 (3), 8 (2), 0 (0)].
    let refs_bi = [0, 6, 8, 12];
    info.short_term_ref_pic_set.delta_poc_s0 = vec![-2];
    info.short_term_ref_pic_set.used_by_curr_pic_s0 = vec![true];
    info.short_term_ref_pic_set.delta_poc_s1 = vec![2];
    info.short_term_ref_pic_set.used_by_curr_pic_s1 = vec![true];
    info.short_term_ref_poc_deltas = vec![-2, 2];
    let (l0, n0, l1, n1) = hevc_ref_list_indices(&info, &refs_bi, &lt);
    assert_eq!(&l0[..n0], &[2, 3, 0]);
    assert_eq!(&l1[..n1], &[3, 2, 0]);

    // 3) HEVC ref_pic_list_modification reordering L0=[LtCurr(2), StCurrAfter(1)] and L1=[StCurrBefore(1), LtCurr(2)].
    info.num_ref_idx_l0_active_minus1 = 1;
    info.num_ref_idx_l1_active_minus1 = 1;
    info.ref_pic_list_modification
        .ref_pic_list_modification_flag_l0 = true;
    info.ref_pic_list_modification.list_entry_l0 = vec![2, 1];
    info.ref_pic_list_modification
        .ref_pic_list_modification_flag_l1 = true;
    info.ref_pic_list_modification.list_entry_l1 = vec![1, 2];
    let (l0, n0, l1, n1) = hevc_ref_list_indices(&info, &refs_bi, &lt);
    assert_eq!(&l0[..n0], &[0, 3]);
    assert_eq!(&l1[..n1], &[2, 0]);

    // 4) P-slice includes StCurrAfter in L0 if used and leaves L1 empty even when l1_active > 0.
    info.slice_type = SliceKind::P;
    info.ref_pic_list_modification = Default::default();
    info.num_ref_idx_l0_active_minus1 = 2;
    let (l0, n0, _l1, n1) = hevc_ref_list_indices(&info, &refs_bi, &lt);
    assert_eq!(&l0[..n0], &[2, 3, 0]);
    assert_eq!(n1, 0);
}
