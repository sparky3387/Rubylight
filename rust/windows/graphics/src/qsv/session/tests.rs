//! Exercise the real submission, wait, bounds checks, bitrate reset and teardown
//! with a deterministic oneVPL implementation, without opening a graphics driver.

use super::*;
use crate::qsv::runtime::{LEGACY_MEMTYPE_API_MINOR, LEGACY_MIN_API_MINOR};
use crate::qsv::surface::{Shape, SurfaceSlot};
use std::path::Path;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    DelayedWrite,
    PartialOutput,
    Buffering,
    InvalidBounds,
    ChangedBuffer,
    ReducedCapacity,
    UnknownFrameType,
    MissedRecovery,
    ConflictingFlags,
    Software,
    Lost,
    ChangedFormat,
    ChangedReferences,
    ChangedDelay,
    ChangedRateControl,
    ChangedMultiplier,
    NoResetOption,
    ResetNeedsAllocation,
    ResetChangedFormat,
    ResetIgnoredRate,
    ResetLost,
    ReopenChangedRate,
    RejectCodingOptionBuffers,
}

struct Driver {
    mode: Mode,
    params: mfxVideoParam,
    inits: usize,
    reset_queries: usize,
    resets: usize,
    stops: usize,
    submissions: usize,
    syncs: usize,
    force_idr: bool,
    last_mem_type: u16,
}

unsafe extern "C" fn init(_: mfxInitializationParam, out: *mut mfxSession) -> mfxStatus {
    // SAFETY: the session initializer passes a valid output pointer. Only close
    // releases this allocation. params is a zero-initializable C record.
    unsafe {
        *out = Box::into_raw(Box::new(Driver {
            mode: Mode::DelayedWrite,
            params: zeroed(),
            inits: 0,
            reset_queries: 0,
            resets: 0,
            stops: 0,
            submissions: 0,
            syncs: 0,
            force_idr: false,
            last_mem_type: u16::MAX,
        }))
        .cast();
    }
    OK
}

unsafe extern "C" fn close(session: mfxSession) -> mfxStatus {
    // SAFETY: Session calls close exactly once with the allocation returned by init.
    unsafe { drop(Box::from_raw(session.cast::<Driver>())) };
    OK
}

unsafe extern "C" fn query_version(_: mfxSession, out: *mut mfxVersion) -> mfxStatus {
    // SAFETY: create_session supplies a writable version union.
    unsafe { (*out).Version = 2 << 16 };
    OK
}

unsafe extern "C" fn legacy_init(
    implementation: mfxIMPL,
    version: *mut mfxVersion,
    out: *mut mfxSession,
) -> mfxStatus {
    if implementation != (MFX_IMPL_HARDWARE2 | MFX_IMPL_VIA_D3D11) as mfxIMPL
        || version.is_null()
        // SAFETY: the legacy entry point receives a live input/output version.
        || unsafe { (*version).Version } != ((1 << 16) | u32::from(LEGACY_MIN_API_MINOR))
    {
        return mfxStatus_MFX_ERR_UNSUPPORTED;
    }
    // SAFETY: the mock ignores the zero-initialized POD and fills out exactly once.
    unsafe { init(zeroed(), out) }
}

unsafe extern "C" fn legacy_version(_: mfxSession, out: *mut mfxVersion) -> mfxStatus {
    // SAFETY: create_session supplies a writable version union (typical UHD 620 Media SDK 1.28).
    unsafe { (*out).Version = (1 << 16) | 28 };
    OK
}

unsafe extern "C" fn legacy_version_1_13(_: mfxSession, out: *mut mfxVersion) -> mfxStatus {
    // SAFETY: create_session supplies a writable version union.
    unsafe { (*out).Version = (1 << 16) | u32::from(LEGACY_MIN_API_MINOR) };
    OK
}

unsafe extern "C" fn legacy_version_1_19(_: mfxSession, out: *mut mfxVersion) -> mfxStatus {
    // SAFETY: create_session supplies a writable version union.
    unsafe { (*out).Version = (1 << 16) | u32::from(LEGACY_MEMTYPE_API_MINOR) };
    OK
}

unsafe fn has_ext_buffer(param: *const mfxVideoParam, id: impl Into<i64>) -> bool {
    let expected = (id.into() as u32).to_le_bytes();
    // SAFETY: caller ensures `param` and its `ExtParam` slice are live.
    unsafe {
        if param.is_null() || (*param).ExtParam.is_null() {
            return false;
        }
        let ptrs = std::slice::from_raw_parts((*param).ExtParam, usize::from((*param).NumExtParam));
        ptrs.iter()
            .any(|&ptr| !ptr.is_null() && (*ptr).BufferId.to_le_bytes() == expected)
    }
}

unsafe extern "C" fn query(
    session: mfxSession,
    input: *mut mfxVideoParam,
    output: *mut mfxVideoParam,
) -> mfxStatus {
    // SAFETY: Query supplies the mock driver, a live output and a live
    // input except for mode 1 where the input must be null.
    unsafe {
        let driver = &mut *session.cast::<Driver>();
        if input.is_null() {
            driver.reset_queries += 1;
            if (*output).NumExtParam != 1
                || (*output).ExtParam.is_null()
                || (*(*output).ExtParam).is_null()
                || (**(*output).ExtParam).BufferId.to_le_bytes()
                    != MFX_EXTBUFF_ENCODER_RESET_OPTION.to_le_bytes()
                || (*output).__bindgen_anon_1.mfx.CodecId
                    != driver.params.__bindgen_anon_1.mfx.CodecId
            {
                return mfxStatus_MFX_ERR_INVALID_VIDEO_PARAM;
            }
            return if driver.mode == Mode::NoResetOption {
                mfxStatus_MFX_ERR_UNSUPPORTED
            } else {
                OK
            };
        }
        if (*input).ExtParam == (*output).ExtParam {
            return mfxStatus_MFX_ERR_INVALID_VIDEO_PARAM;
        }
        if driver.mode == Mode::RejectCodingOptionBuffers
            && (has_ext_buffer(input, MFX_EXTBUFF_CODING_OPTION2)
                || has_ext_buffer(input, MFX_EXTBUFF_CODING_OPTION))
        {
            return mfxStatus_MFX_ERR_UNSUPPORTED;
        }
        if driver.mode == Mode::ChangedFormat {
            (*output).__bindgen_anon_1.mfx.FrameInfo.Shift = 1;
        }
    }
    OK
}

unsafe extern "C" fn configure(session: mfxSession, param: *mut mfxVideoParam) -> mfxStatus {
    // SAFETY: the caller keeps the session and its input parameters alive.
    let driver = unsafe { &mut *session.cast::<Driver>() };
    if driver.inits != driver.stops {
        return mfxStatus_MFX_ERR_UNDEFINED_BEHAVIOR;
    }
    driver.inits += 1;
    // SAFETY: params is a C value. Never retain references to the caller's extensions.
    driver.params = unsafe { *param };
    driver.params.ExtParam = ptr::null_mut();
    driver.params.NumExtParam = 0;
    if driver.mode == Mode::Software {
        WRN_PARTIAL_ACCELERATION
    } else {
        OK
    }
}

unsafe extern "C" fn reset(session: mfxSession, param: *mut mfxVideoParam) -> mfxStatus {
    // SAFETY: Reset receives a live driver and input C parameter, which
    // holds no persistent references after detaching its extensions.
    let driver = unsafe { &mut *session.cast::<Driver>() };
    driver.resets += 1;
    if driver.mode == Mode::RejectCodingOptionBuffers {
        // SAFETY: `param` and its `ExtParam` slice stay live for the duration of Reset.
        let rejected = unsafe {
            has_ext_buffer(param, MFX_EXTBUFF_CODING_OPTION2)
                || has_ext_buffer(param, MFX_EXTBUFF_CODING_OPTION)
        };
        if rejected {
            return mfxStatus_MFX_ERR_UNSUPPORTED;
        }
    }
    match driver.mode {
        Mode::ResetLost => return ERR_DEVICE_LOST,
        Mode::ResetNeedsAllocation | Mode::ReopenChangedRate => {
            return mfxStatus_MFX_ERR_INCOMPATIBLE_VIDEO_PARAM;
        }
        Mode::ResetIgnoredRate => return mfxStatus_MFX_WRN_INCOMPATIBLE_VIDEO_PARAM,
        _ => {}
    }
    // SAFETY: the caller keeps the input alive for the call.
    driver.params = unsafe { *param };
    driver.params.ExtParam = ptr::null_mut();
    driver.params.NumExtParam = 0;
    if driver.mode == Mode::ResetChangedFormat {
        driver.params.__bindgen_anon_1.mfx.FrameInfo.Shift = 1;
    }
    OK
}

unsafe extern "C" fn applied(session: mfxSession, param: *mut mfxVideoParam) -> mfxStatus {
    // SAFETY: get_video_param supplies a live output for the stored C value.
    unsafe {
        let driver = &*session.cast::<Driver>();
        *param = driver.params;
        let mfx = &mut (*param).__bindgen_anon_1.mfx;
        let enc = &mut mfx.__bindgen_anon_1.__bindgen_anon_1;
        match driver.mode {
            Mode::ChangedReferences => enc.NumRefFrame = 2,
            Mode::ChangedDelay => enc.GopRefDist = 3,
            Mode::ChangedRateControl => enc.RateControlMethod = MFX_RATECONTROL_VBR as u16,
            Mode::ChangedMultiplier => mfx.BRCParamMultiplier = 2,
            Mode::ReopenChangedRate if driver.inits > 1 => enc.__bindgen_anon_2.TargetKbps = 1,
            _ => {}
        }
    }
    OK
}

unsafe extern "C" fn encode(
    session: mfxSession,
    ctrl: *mut mfxEncodeCtrl,
    surface: *mut mfxFrameSurface1,
    output: *mut mfxBitstream,
    sync: *mut mfxSyncPoint,
) -> mfxStatus {
    // SAFETY: submit passes the mock driver handle, a live input surface, and any
    // non-null control pointer refers to a live submission descriptor.
    let driver = unsafe { &mut *session.cast::<Driver>() };
    driver.submissions += 1;
    if !surface.is_null() {
        // SAFETY: `surface` is the live mfxFrameSurface1 submitted by Session::submit.
        driver.last_mem_type = unsafe { (*surface).Data.MemType };
    }
    if driver.mode == Mode::Buffering {
        return ERR_MORE_DATA;
    }
    if driver.mode == Mode::DelayedWrite {
        match driver.submissions {
            1 => return WRN_DEVICE_BUSY,
            2 => return ERR_NOT_ENOUGH_BUFFER,
            _ => {}
        }
    }
    // SAFETY: the caller provides a sync point out parameter. The output
    // descriptor is retained by the session until sync completes.
    unsafe {
        driver.force_idr = !ctrl.is_null() && (*ctrl).FrameType & MFX_FRAMETYPE_IDR as u16 != 0;
        *sync = output.cast();
    }
    OK
}

unsafe extern "C" fn sync(session: mfxSession, point: mfxSyncPoint, _: u32) -> mfxStatus {
    // SAFETY: encode returned the live output descriptor as its sync point.
    let (driver, output) = unsafe {
        (
            &mut *session.cast::<Driver>(),
            &mut *point.cast::<mfxBitstream>(),
        )
    };
    driver.syncs += 1;
    match driver.mode {
        Mode::PartialOutput => return mfxStatus_MFX_ERR_NONE_PARTIAL_OUTPUT,
        Mode::Lost => return ERR_DEVICE_LOST,
        Mode::DelayedWrite if driver.syncs == 1 => return WRN_IN_EXECUTION,
        _ => {}
    }
    if driver.mode == Mode::InvalidBounds {
        output.DataOffset = output.MaxLength;
        output.DataLength = 1;
        return OK;
    }
    if output.MaxLength < 4 || output.Data.is_null() {
        return ERR_NOT_ENOUGH_BUFFER;
    }
    // SAFETY: the session supplies a live output buffer of at least four bytes.
    unsafe { output.Data.add(3).write(42) };
    output.DataOffset = 3;
    output.DataLength = 1;
    if driver.mode == Mode::ChangedBuffer {
        output.Data = ptr::null_mut();
    } else if driver.mode == Mode::ReducedCapacity {
        output.MaxLength = 3;
    }
    output.FrameType = match driver.mode {
        Mode::UnknownFrameType => 0,
        Mode::ConflictingFlags => (MFX_FRAMETYPE_IDR | MFX_FRAMETYPE_P) as u16,
        Mode::MissedRecovery if driver.syncs > 1 => MFX_FRAMETYPE_P as u16,
        _ if driver.force_idr => MFX_FRAMETYPE_IDR as u16,
        _ => MFX_FRAMETYPE_P as u16,
    };
    OK
}

unsafe extern "C" fn no_impl(_: mfxSession, _: *mut mfxIMPL) -> mfxStatus {
    mfxStatus_MFX_ERR_UNSUPPORTED
}
unsafe extern "C" fn no_handle(_: mfxSession, _: mfxHandleType, _: mfxHDL) -> mfxStatus {
    mfxStatus_MFX_ERR_UNSUPPORTED
}
unsafe extern "C" fn query_io(
    _: mfxSession,
    _: *mut mfxVideoParam,
    _: *mut mfxFrameAllocRequest,
) -> mfxStatus {
    OK
}
unsafe extern "C" fn stop(session: mfxSession) -> mfxStatus {
    // SAFETY: the driver is live until MFXClose.
    unsafe { (*session.cast::<Driver>()).stops += 1 };
    OK
}

fn runtime() -> Result<Runtime> {
    Ok(Runtime {
        _library: libloading::os::windows::Library::this()?.into(),
        initialize: Some(init),
        init_legacy: None,
        close,
        query_version,
        query_impl: no_impl,
        set_handle: no_handle,
        sync,
        encode_query: query,
        query_io,
        encode_init: configure,
        encode_reset: reset,
        encode_close: stop,
        encode_frame: encode,
        get_video_param: applied,
    })
}

fn start(mode: Mode) -> Result<(SurfaceSlot, Session)> {
    let coded = Negotiated {
        width: 320,
        height: 192,
        fps: 60,
        codec: 0,
        references: 1,
        ..Default::default()
    };
    let mut session = Session::start(runtime()?, Path::new("mock"), 0, &coded)?;
    // SAFETY: init constructed this session from a live Driver.
    unsafe { (*session.raw.cast::<Driver>()).mode = mode };
    session.configure(&coded, 10_000)?;
    let slot = SurfaceSlot::new(
        session.frame_info(),
        Shape::new(&coded)?,
        session.uses_vpl(),
        session.supports_mem_type(),
    )?;
    Ok((slot, session))
}

fn driver(session: &Session) -> &Driver {
    // SAFETY: the mock is synchronous and the borrow ends before another
    // driver call or destruction of the session.
    unsafe { &*session.raw.cast::<Driver>() }
}

#[test]
fn legacy_runtime_uses_selected_adapter_and_declines_av1() -> Result<()> {
    let coded = Negotiated {
        width: 320,
        height: 192,
        fps: 60,
        codec: 1,
        ..Default::default()
    };
    let legacy = Runtime {
        initialize: None,
        init_legacy: Some(legacy_init),
        query_version: legacy_version,
        ..runtime()?
    };
    let mut session = Session::start(legacy, Path::new("mock"), 1, &coded)?;
    assert!(!session.uses_vpl());
    let mut av1 = coded.clone();
    av1.codec = 2;
    assert!(session.configure(&av1, 10_000).is_err());
    session.configure(&coded, 10_000)?;
    let mut slot = SurfaceSlot::new(
        session.frame_info(),
        Shape::new(&coded)?,
        session.uses_vpl(),
        session.supports_mem_type(),
    )?;
    let now = Instant::now();
    assert!(session.submit(&mut slot, true, now, now, 0)?.idr);
    assert_eq!(
        driver(&session).last_mem_type,
        MFX_MEMTYPE_SYSTEM_MEMORY as u16
    );
    Ok(())
}

#[test]
fn legacy_media_sdk_gates_p010_and_retries_without_unsupported_coding_buffers() -> Result<()> {
    let sdr = Negotiated {
        width: 320,
        height: 192,
        fps: 60,
        codec: 0,
        ..Default::default()
    };
    let hdr = Negotiated {
        codec: 1,
        hdr: true,
        ..sdr.clone()
    };

    // Media SDK 1.13 supports 8-bit encoding, leaves reserved `mfxFrameData::MemType` zero,
    // and retries when older drivers refuse mfxExtCodingOption2 / mfxExtCodingOption, while
    // declining 10-bit P010.
    let legacy_13 = Runtime {
        initialize: None,
        init_legacy: Some(legacy_init),
        query_version: legacy_version_1_13,
        ..runtime()?
    };
    let mut session = Session::start(legacy_13, Path::new("mock"), 1, &sdr)?;
    assert!(!session.supports_mem_type());
    assert!(!session.supports_p010());
    assert!(session.configure(&hdr, 10_000).is_err());
    // SAFETY: init constructed this session from a live Driver.
    unsafe { (*session.raw.cast::<Driver>()).mode = Mode::RejectCodingOptionBuffers };
    session.configure(&sdr, 10_000)?;
    assert!(!session.coding2_enabled && !session.coding1_enabled);
    let mut slot = SurfaceSlot::new(
        session.frame_info(),
        Shape::new(&sdr)?,
        session.uses_vpl(),
        session.supports_mem_type(),
    )?;
    let now = Instant::now();
    assert!(session.submit(&mut slot, true, now, now, 0)?.idr);
    assert_eq!(driver(&session).last_mem_type, 0);
    // Bitrate Reset must keep the narrowed extension list rather than reattaching rejected buffers.
    session.change_bitrate(15_000)?;
    assert_eq!(session.applied_bitrate(), 15_000);
    assert_eq!(driver(&session).inits, 1);
    assert_eq!(driver(&session).resets, 1);

    // Media SDK 1.19+ sets `MemType` and accepts 10-bit P010 HEVC.
    let legacy_19 = Runtime {
        initialize: None,
        init_legacy: Some(legacy_init),
        query_version: legacy_version_1_19,
        ..runtime()?
    };
    let mut hdr_session = Session::start(legacy_19, Path::new("mock"), 1, &hdr)?;
    assert!(hdr_session.supports_mem_type());
    assert!(hdr_session.supports_p010());
    hdr_session.configure(&hdr, 10_000)?;
    let mut hdr_slot = SurfaceSlot::new(
        hdr_session.frame_info(),
        Shape::new(&hdr)?,
        hdr_session.uses_vpl(),
        hdr_session.supports_mem_type(),
    )?;
    assert!(hdr_session.submit(&mut hdr_slot, true, now, now, 0)?.idr);
    assert_eq!(
        driver(&hdr_session).last_mem_type,
        MFX_MEMTYPE_SYSTEM_MEMORY as u16
    );
    Ok(())
}

#[test]
fn submission_retries_busy_grows_waits_and_resets() -> Result<()> {
    let (mut slot, mut session) = start(Mode::DelayedWrite)?;
    let now = Instant::now();
    for (index, keyframe) in [true, false, true].into_iter().enumerate() {
        if index == 2 {
            session.change_bitrate(30_000)?;
        }
        let output = session.submit(&mut slot, false, now, now, 64)?;
        assert_eq!(output.bytes, [42]);
        assert_eq!(output.idr, keyframe);
    }
    assert_eq!(session.frame_index(), 3);
    assert_eq!(session.applied_bitrate(), 30_000);
    assert!(session.bitstream.len() > MIN_BITSTREAM_BYTES);
    Ok(())
}

#[test]
fn rejects_partial_acceleration_or_driver_format_substitution() {
    assert!(start(Mode::Software).is_err());
    assert!(start(Mode::ChangedFormat).is_err());
    assert!(start(Mode::ChangedReferences).is_err());
    assert!(start(Mode::ChangedDelay).is_err());
    assert!(start(Mode::ChangedRateControl).is_err());
    assert!(start(Mode::ChangedMultiplier).is_err());
}

#[test]
fn rejected_or_incorrect_resets_reinitialize_once_at_the_current_rate() -> Result<()> {
    for mode in [
        Mode::NoResetOption,
        Mode::ResetNeedsAllocation,
        Mode::ResetChangedFormat,
        Mode::ResetIgnoredRate,
    ] {
        let (mut slot, mut session) = start(mode)?;
        let now = Instant::now();
        session.submit(&mut slot, true, now, now, 0)?;
        session.change_bitrate(7_500)?;
        assert_eq!(session.applied_bitrate(), 7_500);
        assert_eq!(session.frame_info().Shift, 0);
        assert!(session.submit(&mut slot, false, now, now, 0)?.idr);
        assert!(!session.submit(&mut slot, false, now, now, 0)?.idr);
        session.change_bitrate(7_500)?;
        let d = driver(&session);
        assert_eq!((d.inits, d.stops, d.reset_queries), (2, 1, 1));
        assert_eq!(d.resets, usize::from(mode != Mode::NoResetOption));
    }
    Ok(())
}

#[test]
fn a_failed_reopen_or_lost_device_blocks_submission_without_retrying() -> Result<()> {
    for mode in [Mode::ResetLost, Mode::ReopenChangedRate] {
        let (mut slot, mut session) = start(mode)?;
        assert!(session.change_bitrate(7_500).is_err());
        assert_eq!(session.lost().is_some(), mode == Mode::ResetLost);
        assert!(session.change_bitrate(7_500).is_err());
        let now = Instant::now();
        assert!(session.submit(&mut slot, false, now, now, 0).is_err());
        let d = driver(&session);
        assert_eq!(d.inits, if mode == Mode::ResetLost { 1 } else { 2 });
        assert_eq!((d.resets, d.submissions), (1, 0));
    }
    Ok(())
}

#[test]
fn high_rates_are_scaled_once_and_the_reset_capability_is_cached() -> Result<()> {
    let (_slot, mut session) = start(Mode::DelayedWrite)?;
    session.change_bitrate(120_001)?;
    assert_eq!(session.applied_bitrate(), 120_000);
    assert!(session.at_bitrate(120_001));
    session.change_bitrate(120_001)?;
    session.change_bitrate(10_000)?;
    let d = driver(&session);
    assert_eq!((d.inits, d.reset_queries, d.resets), (1, 1, 2));
    Ok(())
}

#[test]
fn never_delivers_incomplete_or_invalid_output() -> Result<()> {
    for mode in [
        Mode::PartialOutput,
        Mode::Buffering,
        Mode::Lost,
        Mode::InvalidBounds,
        Mode::ReducedCapacity,
        Mode::ChangedBuffer,
        Mode::UnknownFrameType,
        Mode::ConflictingFlags,
    ] {
        let (mut slot, mut session) = start(mode)?;
        let now = Instant::now();
        assert!(session.submit(&mut slot, false, now, now, 0).is_err());
        assert_eq!(session.lost().is_some(), mode == Mode::Lost);
        assert!(session.ready().is_err());
        assert!(session.change_bitrate(20_000).is_err());
    }
    Ok(())
}

#[test]
fn ignored_recovery_request_cannot_publish_a_delta_as_a_join_picture() -> Result<()> {
    let (mut slot, mut session) = start(Mode::MissedRecovery)?;
    let now = Instant::now();
    assert!(session.submit(&mut slot, false, now, now, 0)?.idr);
    assert!(!session.submit(&mut slot, false, now, now, 0)?.idr);
    assert!(session.submit(&mut slot, true, now, now, 0).is_err());
    assert!(driver(&session).force_idr);
    assert!(session.ready().is_err());
    assert_eq!(session.frame_index(), 2);
    Ok(())
}
