//! Fake-driver and SDK 13.0 ABI verification tests for the NVENC low-latency
//! overhaul submodules (`d3d12_async`, `rate_control`, `recovery_tuning`,
//! `format_444_rtx`) across API 11.0, 12.0, 12.1, 12.2, and 13.0.
//!
//! NOTE: No NVIDIA GPU runs these tests; every struct layout, version macro,
//! enum value, and call order is verified strictly against vendored
//! `rust/windows/abi/include/nvEncodeAPI.h` (SDK 13.0) and fake driver tables.

use super::*;
use butterpollo_media_policy::RecordedWarnings;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::{Foundation::HANDLE, System::Threading::SetEvent};

#[derive(Default)]
struct FakeBuf {
    bytes: Vec<u8>,
    timestamp: u64,
    idr: bool,
}

#[derive(Default)]
struct OverhaulDriver {
    active: HashSet<usize>,
    resources: HashMap<usize, NV_ENC_BUFFER_FORMAT>,
    mapped: HashSet<usize>,
    outputs: HashMap<usize, Box<FakeBuf>>,
    register_count: usize,
    initialized: Option<(NV_ENC_INITIALIZE_PARAMS, NV_ENC_CONFIG)>,
    reconfigured: Option<(NV_ENC_RECONFIGURE_PARAMS, NV_ENC_CONFIG)>,
    invalidated: Vec<u64>,
    fence_points: Vec<(usize, u64, u64)>,
    d3d12: bool,
    fence_removed: bool,
    engines: i32,
    no_temporal_aq: bool,
    no_dynamic_bitrate: bool,
    no_intra_refresh: bool,
    no_subframe: bool,
    preset_aq_strength: u32,
    submit_status: Option<NVENCSTATUS>,
}

thread_local! { static STATE: RefCell<OverhaulDriver> = RefCell::default(); }

const OUT_FENCE: usize = 0xD120;
const CONV_FENCE: usize = 0xC012;
const ALL_APIS: [ApiVersion; 5] = [
    ApiVersion(11, 0),
    ApiVersion(12, 0),
    ApiVersion(12, 1),
    ApiVersion(12, 2),
    ApiVersion(13, 0),
];

fn with_state<T>(f: impl FnOnce(&mut OverhaulDriver) -> T) -> T {
    STATE.with(|s| f(&mut s.borrow_mut()))
}
fn reset_driver() {
    with_state(|d| *d = OverhaulDriver::default());
}
fn api_of(value: u32) -> ApiVersion {
    ApiVersion((value & 0xff) as u8, ((value >> 24) & 0xf) as u8)
}
unsafe fn session_api(raw: *mut c_void) -> ApiVersion {
    // SAFETY: `open` boxed an `ApiVersion` for `raw`; live until `destroy`.
    unsafe { *raw.cast::<ApiVersion>() }
}

struct AtomicFakeFence(Arc<AtomicU64>);
impl AtomicFakeFence {
    fn new(v: u64) -> Self {
        Self(Arc::new(AtomicU64::new(v)))
    }
}
impl Fence for AtomicFakeFence {
    fn raw(&self) -> *mut c_void {
        OUT_FENCE as *mut c_void
    }
    fn completed(&self) -> Result<u64> {
        anyhow::ensure!(
            !with_state(|d| d.fence_removed),
            "the D3D12 device was removed while NVENC encoded"
        );
        Ok(self.0.load(Ordering::Acquire))
    }
    fn notify(&self, value: u64, event: HANDLE) -> Result<()> {
        if self.0.load(Ordering::Acquire) >= value {
            // SAFETY: `event` is a live manual-reset Win32 event owned by the session.
            unsafe {
                let _ = SetEvent(event);
            }
        }
        Ok(())
    }
}

unsafe extern "C" fn create_table(table: *mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS {
    // SAFETY: Exclusive live function table passed by `Session::open_version`.
    let t = unsafe { &mut *table };
    assert_eq!(t.version, api_of(t.version).structure(2, false));
    t.nvEncOpenEncodeSessionEx = Some(open);
    t.nvEncGetEncodeCaps = Some(caps);
    t.nvEncGetEncodePresetConfigEx = Some(preset_ex);
    t.nvEncInitializeEncoder = Some(initialize);
    t.nvEncRegisterResource = Some(register);
    t.nvEncUnregisterResource = Some(unregister);
    t.nvEncMapInputResource = Some(map);
    t.nvEncUnmapInputResource = Some(unmap);
    t.nvEncCreateBitstreamBuffer = Some(create_bitstream);
    t.nvEncDestroyBitstreamBuffer = Some(destroy_bitstream);
    t.nvEncEncodePicture = Some(encode_picture);
    t.nvEncLockBitstream = Some(lock_bitstream);
    t.nvEncUnlockBitstream = Some(unlock_bitstream);
    t.nvEncReconfigureEncoder = Some(reconfigure);
    t.nvEncInvalidateRefFrames = Some(invalidate_ref);
    t.nvEncDestroyEncoder = Some(destroy);
    SUCCESS
}
unsafe extern "C" fn open(
    params: *mut NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS,
    raw: *mut *mut c_void,
) -> NVENCSTATUS {
    // SAFETY: Caller passes live params and out-pointer.
    let p = unsafe { &*params };
    let api = api_of(p.apiVersion);
    assert_eq!(p.version, api.structure(1, false));
    let boxed = Box::into_raw(Box::new(api)).cast();
    // SAFETY: Live out-pointer.
    unsafe { *raw = boxed };
    with_state(|d| d.active.insert(boxed as usize));
    SUCCESS
}
unsafe extern "C" fn destroy(raw: *mut c_void) -> NVENCSTATUS {
    with_state(|d| assert!(d.active.remove(&(raw as usize))));
    // SAFETY: `raw` came from `Box::into_raw` in `open`.
    drop(unsafe { Box::from_raw(raw.cast::<ApiVersion>()) });
    SUCCESS
}
unsafe extern "C" fn caps(
    raw: *mut c_void,
    _: GUID,
    params: *mut NV_ENC_CAPS_PARAM,
    val: *mut i32,
) -> NVENCSTATUS {
    // SAFETY: Live params, out-value, and session handle.
    let (api, p) = unsafe { (session_api(raw), &*params) };
    assert_eq!(p.version, api.structure(1, false));
    let v = with_state(|d| match p.capsToQuery {
        _NV_ENC_CAPS_NV_ENC_CAPS_WIDTH_MAX | _NV_ENC_CAPS_NV_ENC_CAPS_HEIGHT_MAX => 8192,
        _NV_ENC_CAPS_NV_ENC_CAPS_NUM_ENCODER_ENGINES => d.engines.max(1),
        _NV_ENC_CAPS_NV_ENC_CAPS_SUPPORTED_RATECONTROL_MODES => 0x3f,
        _NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_TEMPORAL_AQ => i32::from(!d.no_temporal_aq),
        _NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE => i32::from(!d.no_dynamic_bitrate),
        _NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_INTRA_REFRESH
        | _NV_ENC_CAPS_NV_ENC_CAPS_SINGLE_SLICE_INTRA_REFRESH => i32::from(!d.no_intra_refresh),
        _NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_SUBFRAME_READBACK => i32::from(!d.no_subframe),
        _NV_ENC_CAPS_NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT => 0,
        _ => 1,
    });
    // SAFETY: Live out-value.
    unsafe { *val = v };
    SUCCESS
}
unsafe extern "C" fn preset_ex(
    raw: *mut c_void,
    _: GUID,
    _: GUID,
    tuning: NV_ENC_TUNING_INFO,
    cfg: *mut NV_ENC_PRESET_CONFIG,
) -> NVENCSTATUS {
    assert_eq!(tuning, rate_control::ULTRA_LOW_LATENCY_TUNING);
    // SAFETY: Live session handle and preset config.
    let (api, p) = unsafe { (session_api(raw), &mut *cfg) };
    assert_eq!(
        (p.version, p.presetCfg.version),
        (api.preset(), api.config())
    );
    p.presetCfg.frameIntervalP = 4;
    p.presetCfg.rcParams.set_enableLookahead(1);
    p.presetCfg.rcParams.lookaheadDepth = 12;
    p.presetCfg
        .rcParams
        .set_aqStrength(with_state(|d| d.preset_aq_strength));
    SUCCESS
}
unsafe extern "C" fn initialize(
    raw: *mut c_void,
    params: *mut NV_ENC_INITIALIZE_PARAMS,
) -> NVENCSTATUS {
    // SAFETY: Live session handle, initialize params, and boxed `encodeConfig`.
    let (api, p, cfg) = unsafe { (session_api(raw), *params, *(*params).encodeConfig) };
    assert_eq!(p.version, api.initialize());
    assert_eq!(cfg.version, api.config());
    with_state(|d| d.initialized = Some((p, cfg)));
    SUCCESS
}
unsafe extern "C" fn register(
    raw: *mut c_void,
    params: *mut NV_ENC_REGISTER_RESOURCE,
) -> NVENCSTATUS {
    // SAFETY: Live session handle and register params.
    let (api, p) = unsafe { (session_api(raw), &mut *params) };
    assert_eq!(p.version, api.register());
    p.registeredResource = p.resourceToRegister;
    with_state(|d| {
        d.register_count += 1;
        let k = p.registeredResource as usize;
        assert!(d.resources.insert(k, p.bufferFormat).is_none());
    });
    SUCCESS
}
unsafe extern "C" fn unregister(_: *mut c_void, res: NV_ENC_REGISTERED_PTR) -> NVENCSTATUS {
    with_state(|d| {
        assert!(!d.mapped.contains(&(res as usize)));
        assert!(d.resources.remove(&(res as usize)).is_some());
    });
    SUCCESS
}
unsafe extern "C" fn map(raw: *mut c_void, params: *mut NV_ENC_MAP_INPUT_RESOURCE) -> NVENCSTATUS {
    // SAFETY: Live session handle and map params.
    let (api, p) = unsafe { (session_api(raw), &mut *params) };
    assert_eq!(p.version, api.structure(4, false));
    p.mappedResource = p.registeredResource;
    with_state(|d| {
        p.mappedBufferFmt = d.resources[&(p.registeredResource as usize)];
        assert!(d.mapped.insert(p.mappedResource as usize));
    });
    SUCCESS
}
unsafe extern "C" fn unmap(_: *mut c_void, res: NV_ENC_INPUT_PTR) -> NVENCSTATUS {
    with_state(|d| assert!(d.mapped.remove(&(res as usize))));
    SUCCESS
}
unsafe extern "C" fn create_bitstream(
    raw: *mut c_void,
    params: *mut NV_ENC_CREATE_BITSTREAM_BUFFER,
) -> NVENCSTATUS {
    // SAFETY: Live session handle and bitstream params.
    let (api, p) = unsafe { (session_api(raw), &mut *params) };
    assert_eq!(p.version, api.structure(1, false));
    let mut buf = Box::<FakeBuf>::default();
    p.bitstreamBuffer = (&mut *buf as *mut FakeBuf).cast();
    with_state(|d| d.outputs.insert(p.bitstreamBuffer as usize, buf));
    SUCCESS
}
unsafe extern "C" fn destroy_bitstream(_: *mut c_void, out: NV_ENC_OUTPUT_PTR) -> NVENCSTATUS {
    with_state(|d| assert!(d.outputs.remove(&(out as usize)).is_some()));
    SUCCESS
}
unsafe extern "C" fn encode_picture(
    raw: *mut c_void,
    params: *mut NV_ENC_PIC_PARAMS,
) -> NVENCSTATUS {
    // SAFETY: Live session handle and picture params.
    let (api, p) = unsafe { (session_api(raw), &*params) };
    assert_eq!(p.version, api.picture());
    if p.encodePicFlags & _NV_ENC_PIC_FLAGS_NV_ENC_PIC_FLAG_EOS != 0 {
        return SUCCESS;
    }
    with_state(|d| {
        if let Some(status) = d.submit_status {
            return status;
        }
        if d.d3d12 {
            // SAFETY: D3D12 session passes slot-owned boxed input/output structs.
            let (in_r, out_r) = unsafe {
                (
                    &*(p.inputBuffer as *const NV_ENC_INPUT_RESOURCE_D3D12),
                    &*(p.outputBitstream as *const NV_ENC_OUTPUT_RESOURCE_D3D12),
                )
            };
            let v1 = api.structure(1, false);
            let (iw, os) = (in_r.inputFencePoint, out_r.outputFencePoint);
            assert_eq!(
                [in_r.version, out_r.version, iw.version, os.version],
                [v1; 4]
            );
            assert_eq!(
                (iw.bWait(), iw.bSignal(), os.bWait(), os.bSignal()),
                (1, 0, 0, 1)
            );
            assert_eq!(os.pFence as usize, OUT_FENCE);
            assert!(os.signalValue > d.fence_points.last().map_or(0, |f| f.2));
            d.fence_points
                .push((iw.pFence as usize, iw.waitValue, os.signalValue));
            d.outputs.entry(p.outputBitstream as usize).or_default();
        }
        let buf = d.outputs.get_mut(&(p.outputBitstream as usize)).unwrap();
        buf.bytes = p.inputTimeStamp.to_le_bytes().to_vec();
        buf.bytes.resize(16, 0x5a);
        buf.timestamp = p.inputTimeStamp;
        buf.idr = p.encodePicFlags & _NV_ENC_PIC_FLAGS_NV_ENC_PIC_FLAG_FORCEIDR != 0;
        SUCCESS
    })
}
unsafe extern "C" fn lock_bitstream(
    raw: *mut c_void,
    params: *mut NV_ENC_LOCK_BITSTREAM,
) -> NVENCSTATUS {
    // SAFETY: Live session handle and lock params.
    let (api, p) = unsafe { (session_api(raw), &mut *params) };
    assert_eq!(p.version, api.lock());
    assert_eq!(p.doNotWait(), 1);
    with_state(|d| {
        let buf = d.outputs.get_mut(&(p.outputBitstream as usize)).unwrap();
        p.bitstreamBufferPtr = buf.bytes.as_mut_ptr().cast();
        p.bitstreamSizeInBytes = buf.bytes.len() as u32;
        p.outputTimeStamp = buf.timestamp;
        p.hwEncodeStatus = 2;
        p.pictureType = if buf.idr {
            _NV_ENC_PIC_TYPE_NV_ENC_PIC_TYPE_IDR
        } else {
            _NV_ENC_PIC_TYPE_NV_ENC_PIC_TYPE_P
        };
    });
    SUCCESS
}
unsafe extern "C" fn unlock_bitstream(_: *mut c_void, out: NV_ENC_OUTPUT_PTR) -> NVENCSTATUS {
    with_state(|d| {
        if d.d3d12 {
            d.outputs.remove(&(out as usize));
        }
    });
    SUCCESS
}
unsafe extern "C" fn reconfigure(
    raw: *mut c_void,
    params: *mut NV_ENC_RECONFIGURE_PARAMS,
) -> NVENCSTATUS {
    // SAFETY: Live session handle, reconfigure params, and boxed `encodeConfig`.
    let (api, p, cfg) = unsafe {
        (
            session_api(raw),
            *params,
            *(*params).reInitEncodeParams.encodeConfig,
        )
    };
    assert_eq!(p.version, api.reconfigure());
    with_state(|d| d.reconfigured = Some((p, cfg)));
    SUCCESS
}
unsafe extern "C" fn invalidate_ref(_: *mut c_void, frame: u64) -> NVENCSTATUS {
    with_state(|d| d.invalidated.push(frame));
    SUCCESS
}

fn open_session(
    stream: &Negotiated,
    api: ApiVersion,
    settings: &str,
    fence: Option<Rc<dyn Fence>>,
) -> Result<Session> {
    let tuning = Tuning::new(&Config::parse(settings)?, stream)?;
    let rt = Arc::new(Runtime {
        _library: None,
        create: create_table,
        maximum: api,
    });
    let dev = ptr::dangling_mut::<c_void>();
    let kind = _NV_ENC_DEVICE_TYPE_NV_ENC_DEVICE_TYPE_DIRECTX;
    Session::open(
        rt,
        dev,
        kind,
        None,
        fence,
        stream,
        stream.chroma_packing,
        &tuning,
    )
}
fn add_slot(session: &mut Session, key: usize, d3d12: bool) -> Result<usize> {
    let d3d12_in = d3d12.then_some(D3d12Input {
        _resource: None,
        wait: Some((CONV_FENCE as *mut c_void, 1)),
        output: (key | 0x2000) as *mut c_void,
        size: 8192,
        _output: None,
    });
    session.slot(Input {
        key,
        raw: key as *mut c_void,
        kind: _NV_ENC_INPUT_RESOURCE_TYPE_NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
        pitch: 0,
        _texture: None,
        cuda: None,
        d3d12: d3d12_in,
    })
}
fn d3d12_kept(value: u64) -> Option<Kept> {
    Some(Kept::D3d12 {
        _texture: None,
        _fence: None,
        fence: CONV_FENCE as *mut c_void,
        value,
    })
}
fn step(s: &mut Session, slot: usize, idr: bool) -> Result<()> {
    s.submit(slot, None, idr, Instant::now())?;
    assert_eq!(s.poll()?.len(), 1);
    Ok(())
}

#[test]
fn sdk_13_0_and_legacy_api_version_macros_and_abi_layouts() {
    use std::mem::{offset_of, size_of};
    let v13 = ApiVersion(13, 0);
    assert_eq!(v13.initialize(), 0xf007_000d); // NV_ENC_INITIALIZE_PARAMS_VER (nvEncodeAPI.h:2295)
    assert_eq!(v13.config(), 0xf009_000d); // NV_ENC_CONFIG_VER (nvEncodeAPI.h:2200)
    assert_eq!(v13.preset(), 0xf005_000d); // NV_ENC_PRESET_CONFIG_VER (nvEncodeAPI.h:2347)
    assert_eq!(v13.reconfigure(), 0xf002_000d); // NV_ENC_RECONFIGURE_PARAMS_VER (nvEncodeAPI.h:2331)
    assert_eq!(v13.register(), 0x7005_000d); // NV_ENC_REGISTER_RESOURCE_VER (nvEncodeAPI.h:2872)
    assert_eq!(v13.picture(), 0xf007_000d); // NV_ENC_PIC_PARAMS_VER (nvEncodeAPI.h:2628)
    assert_eq!(v13.lock(), 0xf002_000d); // NV_ENC_LOCK_BITSTREAM_VER (nvEncodeAPI.h:2716)
    assert_eq!(v13.event(), 0x7002_000d); // NV_ENC_EVENT_PARAMS_VER (nvEncodeAPI.h:2938)
    assert_eq!(v13.structure(1, false), 0x7001_000d); // RC_PARAMS / CAPS / FENCE_POINT / OPEN_EX
    assert_eq!(v13.structure(2, false), 0x7002_000d); // FUNCTION_LIST_VER (nvEncodeAPI.h:4642)
    assert_eq!(v13.structure(4, false), 0x7004_000d); // MAP_INPUT_RESOURCE_VER (nvEncodeAPI.h:2755)
    assert_eq!(rate_control::ULTRA_LOW_LATENCY_TUNING, 3); // nvEncodeAPI.h:2210
    assert_eq!(_NV_ENC_MULTI_PASS_NV_ENC_MULTI_PASS_DISABLED, 0); // nvEncodeAPI.h:283
    assert_eq!(_NV_ENC_MULTI_PASS_NV_ENC_TWO_PASS_QUARTER_RESOLUTION, 1); // nvEncodeAPI.h:284
    assert_eq!(_NV_ENC_MULTI_PASS_NV_ENC_TWO_PASS_FULL_RESOLUTION, 2); // nvEncodeAPI.h:285
    assert_eq!(_NV_ENC_BUFFER_FORMAT_NV_ENC_BUFFER_FORMAT_AYUV, 0x0400_0000); // nvEncodeAPI.h:403
    assert_eq!(
        _NV_ENC_BUFFER_FORMAT_NV_ENC_BUFFER_FORMAT_YUV444_10BIT,
        0x0010_0000
    ); // line 394
    assert_eq!(_NVENCSTATUS_NV_ENC_ERR_DEVICE_NOT_EXIST, 5); // nvEncodeAPI.h:535
    assert_eq!(size_of::<NV_ENC_FENCE_POINT_D3D12>(), 64);
    assert_eq!(offset_of!(NV_ENC_FENCE_POINT_D3D12, pFence), 8);
    assert_eq!(offset_of!(NV_ENC_FENCE_POINT_D3D12, waitValue), 16);
    assert_eq!(offset_of!(NV_ENC_FENCE_POINT_D3D12, signalValue), 24);
    assert_eq!(size_of::<NV_ENC_INPUT_RESOURCE_D3D12>(), 272);
    assert_eq!(size_of::<NV_ENC_OUTPUT_RESOURCE_D3D12>(), 272);
    let mut rc = NV_ENC_RC_PARAMS::default();
    for s in 0..=15 {
        rc.set_aqStrength(s);
        assert_eq!(rc.aqStrength(), s);
    }
    assert_eq!(rate_control::spatial_aq_strength(true, 99), 15);
    assert_eq!(rate_control::spatial_aq_strength(false, 9), 0);
}

#[test]
fn d3d12_async_ring_reuses_slots_and_enforces_bounded_overlap_across_apis() -> Result<()> {
    let stream = Negotiated {
        codec: 1,
        ..Default::default()
    };
    for &api in &ALL_APIS[1..] {
        reset_driver();
        with_state(|d| d.d3d12 = true);
        let fence = Rc::new(AtomicFakeFence::new(0));
        let done = fence.0.clone();
        let mut s = open_session(&stream, api, "", Some(fence))?;
        assert_eq!(s.d3d12_max_in_flight(), 2);
        let (s0, s1) = (
            add_slot(&mut s, 0x101, true)?,
            add_slot(&mut s, 0x102, true)?,
        );
        assert_eq!(with_state(|d| d.register_count), 4);
        s.submit(s0, d3d12_kept(10), true, Instant::now())?;
        s.submit(s1, d3d12_kept(11), false, Instant::now())?;
        assert_eq!(s.pending.len(), 2);
        with_state(|d| {
            assert_eq!(d.fence_points, [(CONV_FENCE, 10, 1), (CONV_FENCE, 11, 2)]);
        });
        done.store(1, Ordering::Release);
        s.submit(s0, d3d12_kept(12), false, Instant::now())?;
        assert_eq!((s.pending.len(), s.ready.len()), (2, 1));
        assert_eq!(with_state(|d| d.register_count), 4);
        done.store(3, Ordering::Release);
        assert_eq!(s.poll()?.len(), 3);
        assert_eq!(s.d3d12_ring_stats().unwrap().registered_slots, 2);
        drop(s);

        reset_driver();
        with_state(|d| d.d3d12 = true);
        let fence = Rc::new(AtomicFakeFence::new(0));
        let done = fence.0.clone();
        let mut lo = open_session(
            &stream,
            api,
            "stream_preset = lowest_latency\n",
            Some(fence),
        )?;
        assert_eq!(lo.d3d12_max_in_flight(), 1);
        assert_eq!(
            lo.d3d12_max_in_flight()
                .min(butterpollo_media_policy::encoder_backlog::DEFAULT_LIMIT),
            1
        );
        let s0 = add_slot(&mut lo, 0x201, true)?;
        lo.submit(s0, d3d12_kept(20), true, Instant::now())?;
        // A transient >100 ms game spike completes well inside COMPLETION_TIMEOUT (3 s)
        // and must NOT demote D3D12 NVENC to the D3D11 graphics queue.
        let done_delayed = done.clone();
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            done_delayed.store(1, Ordering::Release);
        });
        lo.ensure_d3d12_overlap()?;
        waker.join().unwrap();
        assert!(!lo.d3d12_ring_stats().unwrap().demoted);
        // Short explicit budget still triggers deterministic FenceTimeout demotion.
        lo.submit(s0, d3d12_kept(20), true, Instant::now())?;
        let err = lo
            .ensure_d3d12_overlap_within(Duration::from_millis(5))
            .unwrap_err();
        assert!(d3d12_async::is_d3d12_demote_error(&err), "{err:#}");
        assert_eq!(lo.d3d12_ring_stats().unwrap().overlap_drains, 2);
        done.store(2, Ordering::Release);
        lo.submit(s0, d3d12_kept(21), false, Instant::now())?;
        assert_eq!(lo.pending.len(), 1);
        done.store(3, Ordering::Release);
        assert_eq!(lo.poll()?.len(), 3);
    }
    Ok(())
}

#[test]
fn d3d12_device_not_exist_and_fence_timeout_demote_stickily_unlike_session_limit() -> Result<()> {
    reset_driver();
    with_state(|d| d.d3d12 = true);
    let fence = Rc::new(AtomicFakeFence::new(1));
    let mut s = open_session(&Negotiated::default(), ApiVersion(13, 0), "", Some(fence))?;
    let slot = add_slot(&mut s, 0x301, true)?;
    let slot2 = add_slot(&mut s, 0x302, true)?;
    s.submit(slot, d3d12_kept(1), true, Instant::now())?;
    with_state(|d| d.submit_status = Some(_NVENCSTATUS_NV_ENC_ERR_DEVICE_NOT_EXIST));
    let err = s
        .submit(slot2, d3d12_kept(2), false, Instant::now())
        .unwrap_err();
    assert!(d3d12_async::is_d3d12_demote_error(&err), "{err:#}");
    let warnings: Arc<dyn Warnings> = Arc::new(RecordedWarnings::default());
    assert!(d3d12_async::safe_drain_and_demote(&mut s, &err, &warnings));
    assert!(s.d3d12_ring_stats().unwrap().demoted && s.pending.is_empty());
    let tmo = anyhow::Error::new(d3d12_async::D3d12DemoteReason::FenceTimeout("t"));
    let rm = anyhow::Error::new(d3d12_async::D3d12DemoteReason::DeviceRemoved);
    assert!(d3d12_async::is_d3d12_demote_error(&tmo) && d3d12_async::is_d3d12_demote_error(&rm));
    let limit = anyhow::anyhow!("open failed").context(SessionLimit { memory: true });
    assert!(!d3d12_async::is_d3d12_demote_error(&limit));
    assert!(!d3d12_async::safe_drain_and_demote(
        &mut s, &limit, &warnings
    ));
    Ok(())
}

#[test]
fn rate_control_hardens_ull_vbv_multipass_budget_and_in_place_reconfigure() -> Result<()> {
    let mut uhd = Negotiated {
        codec: 1,
        ..Default::default()
    };
    (uhd.width, uhd.height, uhd.fps) = (3840, 2160, 120);
    for api in ALL_APIS {
        reset_driver();
        let mut over = open_session(&uhd, api, "", None)?;
        let (init, cfg) = with_state(|d| d.initialized.unwrap());
        let rc = cfg.rcParams;
        assert_eq!(init.tuningInfo, rate_control::ULTRA_LOW_LATENCY_TUNING);
        assert_eq!((cfg.gopLength, cfg.frameIntervalP), (u32::MAX, 1));
        assert_eq!((rc.zeroReorderDelay(), rc.enableLookahead()), (1, 0));
        assert_eq!((rc.lookaheadDepth, rc.lowDelayKeyFrameScale), (0, 1));
        assert_eq!(rc.vbvInitialDelay, rc.vbvBufferSize);
        assert!(over.budget.unwrap().over_at_floor);
        assert_eq!(rc.multiPass, _NV_ENC_MULTI_PASS_NV_ENC_MULTI_PASS_DISABLED);

        let slot = add_slot(&mut over, 0x401, false)?;
        over.submit(slot, None, true, Instant::now())?;
        assert!(matches!(
            over.apply_bitrate(35_000, false)?,
            BitrateOutcome::Applied
        ));
        assert_eq!(over.pending.len(), 1);
        with_state(|d| {
            let (rec, rc_cfg) = d.reconfigured.unwrap();
            let r = rc_cfg.rcParams;
            assert_eq!((rec.resetEncoder(), rec.forceIDR()), (0, 0));
            assert_eq!(r.averageBitRate, 35_000_000);
            assert_eq!(
                (r.vbvInitialDelay, r.lowDelayKeyFrameScale),
                (r.vbvBufferSize, 1)
            );
        });
        assert_eq!(over.poll()?.len(), 1);
        drop(over);
    }
    let mut cfg = NV_ENC_CONFIG {
        frameIntervalP: 1,
        ..Default::default()
    };
    cfg.rcParams.set_zeroReorderDelay(1);
    cfg.rcParams.lowDelayKeyFrameScale = 1;
    cfg.rcParams.vbvBufferSize = 400_000;
    cfg.rcParams.vbvInitialDelay = 200_000;
    let params = NV_ENC_RECONFIGURE_PARAMS::default();
    assert!(rate_control::audit_reconfigure(&params, &cfg, true, false).is_err());
    cfg.rcParams.vbvInitialDelay = 400_000;
    assert!(rate_control::audit_reconfigure(&params, &cfg, false, false).is_err());
    assert!(rate_control::audit_reconfigure(&params, &cfg, true, false).is_ok());
    Ok(())
}

#[test]
fn spatial_aq_strength_and_sdk_13_temporal_aq_are_strictly_gated() -> Result<()> {
    let stream = Negotiated::default();
    let (v13, on_cfg) = (
        ApiVersion(13, 0),
        "nvenc_spatial_aq = true\nnvenc_temporal_aq = true\n",
    );
    reset_driver();
    with_state(|d| d.preset_aq_strength = 7);
    let on = open_session(&stream, v13, on_cfg, None)?;
    let (_, cfg) = with_state(|d| d.initialized.unwrap());
    let rc = cfg.rcParams;
    assert_eq!((rc.enableAQ(), rc.aqStrength()), (1, 7));
    assert_eq!((rc.enableLookahead(), cfg.frameIntervalP), (0, 1));
    assert_eq!(rc.enableTemporalAQ(), 1);
    drop(on);

    reset_driver();
    with_state(|d| (d.preset_aq_strength, d.no_temporal_aq) = (7, true));
    let off_cfg = "nvenc_spatial_aq = false\nnvenc_temporal_aq = true\n";
    let off = open_session(&stream, v13, off_cfg, None)?;
    let rc = with_state(|d| d.initialized.unwrap().1.rcParams);
    assert_eq!(
        (rc.enableAQ(), rc.aqStrength(), rc.enableTemporalAQ()),
        (0, 0, 0)
    );
    drop(off);
    assert_eq!(rate_control::spatial_aq_strength(false, 7), 0);
    assert_eq!(rate_control::spatial_aq_strength(true, 99), 15);
    Ok(())
}

#[test]
fn recovery_tuning_enforces_split_exclusions_dpb_rfi_and_intra_refresh() -> Result<()> {
    let hevc = Negotiated {
        codec: 1,
        ..Default::default()
    };
    let h264 = Negotiated {
        codec: 0,
        intra_refresh: true,
        ..Default::default()
    };
    for api in ALL_APIS {
        reset_driver();
        with_state(|d| d.engines = 2);
        let s = open_session(&h264, api, "nvenc_split_encode = forced\n", None)?;
        let (init, cfg) = with_state(|d| d.initialized.unwrap());
        assert_eq!(init.splitEncodeMode(), 0);
        // SAFETY: H.264 union member is active and plain data.
        let c = unsafe { cfg.encodeCodecConfig.h264Config };
        assert_eq!(
            (c.enableIntraRefresh(), c.singleSliceIntraRefresh()),
            (1, 1)
        );
        assert_eq!(c.intraRefreshPeriod, recovery_tuning::INTRA_REFRESH_PERIOD);
        assert_eq!(c.intraRefreshCnt, recovery_tuning::INTRA_REFRESH_COUNT);
        drop(s);

        for mode in ["auto", "forced", "two_strips"] {
            reset_driver();
            with_state(|d| d.engines = 2);
            let wp = format!("nvenc_weighted_prediction = true\nnvenc_split_encode = {mode}\n");
            let s = open_session(&hevc, api, &wp, None)?;
            let init = with_state(|d| d.initialized.unwrap().0);
            assert_eq!(init.enableWeightedPrediction(), 1);
            assert_eq!(
                init.splitEncodeMode(),
                if api.modern_depth() {
                    SPLIT_DISABLED
                } else {
                    0
                }
            );
            drop(s);
        }
    }
    let mut bad = NV_ENC_INITIALIZE_PARAMS::default();
    bad.set_splitEncodeMode(2);
    bad.set_enableSubFrameWrite(1);
    assert!(recovery_tuning::verify_split_invariants(ApiVersion(13, 0), 1, &bad).is_err());
    bad.set_enableSubFrameWrite(0);
    bad.set_enableWeightedPrediction(1);
    assert!(recovery_tuning::verify_split_invariants(ApiVersion(13, 0), 1, &bad).is_err());
    bad.set_splitEncodeMode(0);
    assert!(recovery_tuning::verify_split_invariants(ApiVersion(13, 0), 1, &bad).is_err());
    assert!(recovery_tuning::verify_split_invariants(ApiVersion(12, 1), 1, &bad).is_ok());
    bad.set_splitEncodeMode(2);
    bad.set_enableWeightedPrediction(0);
    assert!(recovery_tuning::verify_split_invariants(ApiVersion(13, 0), 0, &bad).is_err());
    assert!(recovery_tuning::verify_split_invariants(ApiVersion(12, 1), 1, &bad).is_err());

    reset_driver();
    let h264_uhd = Negotiated {
        codec: 0,
        width: 3840,
        height: 2160,
        intra_refresh: true,
        references: 1,
        ..Default::default()
    };
    let sliced = open_session(&h264_uhd, ApiVersion(13, 0), "", None)?;
    assert!(sliced.subframe);
    // SAFETY: H.264 union member is active.
    let ir = unsafe { with_state(|d| d.initialized.unwrap().1.encodeCodecConfig.h264Config) };
    assert_eq!(ir.enableIntraRefresh(), 0);
    drop(sliced);

    reset_driver();
    let mut s = open_session(&hevc, ApiVersion(13, 0), "", None)?;
    let slot = add_slot(&mut s, 0x501, false)?;
    for f in 1..=10 {
        step(&mut s, slot, f == 1)?;
    }
    assert!(s.invalidate(8, 8)?);
    with_state(|d| assert_eq!(d.invalidated, [8, 9, 10]));
    step(&mut s, slot, false)?;
    step(&mut s, slot, false)?;
    assert!(s.invalidate(8, 11)?);
    with_state(|d| assert_eq!(d.invalidated, [8, 9, 10, 11, 12]));
    step(&mut s, slot, false)?;
    assert!(s.invalidate(8, 11)?);
    with_state(|d| assert_eq!(d.invalidated.len(), 5));
    assert!(!s.invalidate(6, 6)?);
    Ok(())
}

#[test]
fn format_444_surface_pool_and_rtx_pool_transition_behave_deterministically() -> Result<()> {
    use butterpollo_media_policy::nvenc::Input444;
    use format_444_rtx::{
        PoolAction as A, PoolSurfaceDesc as D, RtxPoolStats, RtxPoolTransition, Surface444Pool,
        validate_444_registration as check444,
    };
    const DX: u32 = _NV_ENC_INPUT_RESOURCE_TYPE_NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
    const CU: u32 = _NV_ENC_INPUT_RESOURCE_TYPE_NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR;
    const AYUV: u32 = _NV_ENC_BUFFER_FORMAT_NV_ENC_BUFFER_FORMAT_AYUV;
    const P16: u32 = _NV_ENC_BUFFER_FORMAT_NV_ENC_BUFFER_FORMAT_YUV444_10BIT;

    let mut ayuv = Surface444Pool::default();
    ayuv.configure(&Negotiated {
        codec: 1,
        yuv444: true,
        ..Default::default()
    });
    ayuv.record_registered(0x4441, 1920, 1080, 0, DX, AYUV)?;
    ayuv.record_hit(0x4441);
    ayuv.record_hit(0x4441);
    let st = ayuv.stats();
    assert_eq!(
        (st.mode, st.pooled_slots, st.hits),
        (Some(Input444::Ayuv), 1, 2)
    );
    assert!(check444(Input444::Ayuv, 1920, 1920 * 4, DX, AYUV).is_err());

    let mut p16 = Surface444Pool::default();
    p16.configure(&Negotiated {
        codec: 1,
        hdr: true,
        yuv444: true,
        ..Default::default()
    });
    p16.record_registered(0x4442, 1920, 1080, 4096, CU, P16)?;
    p16.record_hit(0x4442);
    p16.record_cuda_copy_skipped();
    assert_eq!((p16.stats().hits, p16.stats().cuda_copies_skipped), (1, 1));
    assert!(check444(Input444::Planar16, 1920, 3842, CU, P16).is_err());

    let mut rtx = RtxPoolTransition::default();
    let sdr = D {
        width: 1920,
        height: 1080,
        pixel: Pixel::Bgra8,
        shareable: true,
        has_gpu_fence: true,
    };
    let hdr = D {
        pixel: Pixel::RgbaF16,
        ..sdr
    };
    let plain = D {
        shareable: false,
        has_gpu_fence: false,
        ..sdr
    };
    let no_fence = D {
        has_gpu_fence: false,
        ..sdr
    };
    assert_eq!(rtx.evaluate(sdr, true), A::Initial);
    assert_eq!(rtx.evaluate(sdr, true), A::SwapViaFence);
    assert_eq!(rtx.evaluate(no_fence, true), A::SwapViaFence);
    assert_eq!(rtx.evaluate(hdr, true), A::DrainAndRebuildConverter);
    assert_eq!(rtx.evaluate(hdr, true), A::SwapViaFence);
    assert_eq!(rtx.evaluate(sdr, true), A::DrainAndRebuildConverter);
    assert_eq!(rtx.evaluate(plain, true), A::DrainAndRebuildSession);
    assert_eq!(rtx.active(), Some(plain));
    assert_eq!(
        rtx.stats(),
        RtxPoolStats {
            swaps_via_fence: 3,
            converter_rebuilds: 2,
            session_rebuilds: 1
        }
    );

    // D3D11 sessions (`on_compute == false`) do not need NT-shareable surfaces, so flipping
    // `shareable` on an identical `(width, height, pixel)` surface swaps via fence without
    // draining or rebuilding `gpu_color::Converter`.
    let mut d3d11_rtx = RtxPoolTransition::default();
    assert_eq!(d3d11_rtx.evaluate(sdr, false), A::Initial);
    assert_eq!(d3d11_rtx.evaluate(plain, false), A::SwapViaFence);
    assert_eq!(d3d11_rtx.evaluate(sdr, false), A::SwapViaFence);
    assert_eq!(d3d11_rtx.evaluate(hdr, false), A::DrainAndRebuildConverter);
    assert_eq!(
        d3d11_rtx.stats(),
        RtxPoolStats {
            swaps_via_fence: 2,
            converter_rebuilds: 1,
            session_rebuilds: 0
        }
    );
    Ok(())
}
