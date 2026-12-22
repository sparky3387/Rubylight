//! Wrap the Rust D3D11 converter's GPU texture in AMF's native surface ABI.

use crate::{
    amf::{check, validate_surface},
    capture::{Device, GpuImage, Pixel},
};
use anyhow::{Context, Result};
use butterpollo_win_abi::amf::*;
use std::{
    ptr,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use windows::{Win32::Graphics::Direct3D11::ID3D11Texture2D, core::Interface};
pub(crate) fn boolean(value: bool) -> AMFVariantStruct {
    AMFVariantStruct {
        type_: AMF_VARIANT_TYPE_AMF_VARIANT_BOOL,
        __bindgen_anon_1: AMFVariantStruct__bindgen_ty_1 {
            boolValue: u8::from(value),
        },
    }
}
pub(crate) struct Surface(pub *mut AMFSurface);
impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null surface from a CreateSurfaceFrom* call in this file, and
        // this `Surface` owns the one reference it returned.
        unsafe {
            if !self.0.is_null()
                && !(*self.0).pVtbl.is_null()
                && let Some(release) = (*(*self.0).pVtbl).Release
            {
                release(self.0);
            }
        }
    }
}
/// AMF can retain an input after emitting its output PTS. Keep the pool's Arc
/// until its native release callback, using one stable observer for the whole
/// encoder lifetime. Surface.h specifies the callback runs before internal
/// resources are released, so its key names a still-live native surface.
/// The surfaces are few (`AMF_SURFACE_LIMIT`), so a vector found by a scan
/// holds them: no allocation per frame, unlike a map node and a box.
#[repr(C)]
pub(crate) struct Ownership {
    observer: AMFSurfaceObserver,
    textures: Mutex<Vec<(usize, Held)>>,
    released: Condvar,
}
/// What an input surface keeps alive until AMF releases it.
pub(crate) enum Held {
    D3d11 {
        _texture: Arc<ID3D11Texture2D>,
    },
    D3d12 {
        _texture: Arc<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
    },
    #[cfg(test)]
    Nothing,
}
static OBSERVER: AMFSurfaceObserverVtbl = AMFSurfaceObserverVtbl {
    OnSurfaceDataRelease: Some(released),
};
unsafe extern "C" fn released(observer: *mut AMFSurfaceObserver, surface: *mut AMFSurface) {
    if observer.is_null() {
        return;
    }
    // SAFETY: AMF passes back the observer from `Ownership::raw`, the first field of a boxed
    // #[repr(C)] Ownership that the encoder keeps until AMF is terminated.
    let ownership = unsafe { &*observer.cast::<Ownership>() };
    if let Ok(mut textures) = ownership.textures.lock() {
        if let Some(index) = textures
            .iter()
            .position(|(key, _)| *key == surface as usize)
        {
            textures.swap_remove(index);
        }
        ownership.released.notify_all();
    }
}
impl Ownership {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            observer: AMFSurfaceObserver { pVtbl: &OBSERVER },
            textures: Mutex::new(Vec::with_capacity(
                butterpollo_media_policy::encoder_backlog::AMF_SURFACE_LIMIT + 1,
            )),
            released: Condvar::new(),
        })
    }
    pub fn retained(&self) -> usize {
        self.textures.lock().unwrap().len()
    }
    /// The number of held textures, waiting bounded by `timeout` for a
    /// native release while `limit` or more are held. One lock covers both
    /// the count and the wait it decides, so a release between them cannot
    /// be missed. The caller bounds this wait to keep draining output.
    pub fn wait_below(&self, limit: usize, timeout: Duration) -> usize {
        let (textures, _) = self
            .released
            .wait_timeout_while(self.textures.lock().unwrap(), timeout, |textures| {
                textures.len() >= limit
            })
            .unwrap();
        textures.len()
    }
    /// Keep `owner` alive until AMF releases `surface`.
    pub(crate) fn hold(&self, surface: *mut AMFSurface, owner: Held) {
        let mut textures = self.textures.lock().unwrap();
        // A surface AMF already released and handed out again replaces its
        // old owner, as a map insert would.
        match textures
            .iter_mut()
            .find(|(key, _)| *key == surface as usize)
        {
            Some((_, held)) => *held = owner,
            None => textures.push((surface as usize, owner)),
        }
    }
    fn raw(&mut self) -> *mut AMFSurfaceObserver {
        &mut self.observer
    }
}
pub(crate) struct Converter {
    pub color: crate::gpu_color::Converter,
    pub source: (u32, u32, Pixel),
}
impl Converter {
    pub fn new(
        gpu: &Device,
        config: &butterpollo_media_policy::rtsp::Negotiated,
        source: (u32, u32, Pixel),
    ) -> Result<Self> {
        Ok(Self {
            color: crate::gpu_color::Converter::new(gpu, config, source)?,
            source,
        })
    }
    pub fn convert(
        &mut self,
        context: *mut AMFContext,
        image: &GpuImage,
        ownership: &mut Ownership,
    ) -> Result<(Surface, Arc<ID3D11Texture2D>)> {
        let texture = self.color.convert(image)?;
        wrap(context, &texture, ownership)
    }
}
/// `texture` as an AMF input surface, kept alive until AMF releases it.
pub(crate) fn wrap(
    context: *mut AMFContext,
    texture: &Arc<ID3D11Texture2D>,
    ownership: &mut Ownership,
) -> Result<(Surface, Arc<ID3D11Texture2D>)> {
    // SAFETY: `context` is a live AMF context, `ownership` is boxed so the observer address stays
    // valid, and `texture` is held in it until AMF releases the surface.
    unsafe {
        let mut surface = ptr::null_mut();
        check(((*(*context).pVtbl).CreateSurfaceFromDX11Native.unwrap())(
            context,
            texture.as_raw(),
            &mut surface,
            ownership.raw(),
        ))
        .context("AMF wrap native texture")?;
        if surface.is_null() {
            anyhow::bail!("AMF returned no native surface");
        }
        let owned = Surface(surface);
        validate_surface(owned.0, "AMF wrap native texture")?;
        ownership.hold(
            owned.0,
            Held::D3d11 {
                _texture: texture.clone(),
            },
        );
        Ok((owned, texture.clone()))
    }
}
/// AMF's context interface with D3D12 (`AMFContext2`). Only the D3D12
/// entries are named; the rest of the table is AMFContext1's.
#[repr(C)]
struct Context2Vtbl {
    _context1: [usize; 65],
    init_dx12:
        unsafe extern "C" fn(*mut std::ffi::c_void, *mut std::ffi::c_void, i32) -> AMF_RESULT,
    _get_dx12_device: usize,
    _lock_dx12: usize,
    _unlock_dx12: usize,
    surface_from_dx12: unsafe extern "C" fn(
        *mut std::ffi::c_void,
        *mut std::ffi::c_void,
        *mut *mut AMFSurface,
        *mut AMFSurfaceObserver,
    ) -> AMF_RESULT,
}
#[repr(C)]
struct Context2 {
    vtable: *const Context2Vtbl,
}
/// AMFContext2's interface ID.
const CONTEXT2: AMFGuid = AMFGuid {
    data1: 0x726241d3,
    data2: 0xbd46,
    data3: 0x4e90,
    data41: 0x99,
    data42: 0x68,
    data43: 0x93,
    data44: 0xe0,
    data45: 0x7e,
    data46: 0xa2,
    data47: 0x98,
    data48: 0x4d,
};
/// Tracks which `(texture, fence)` pairs already have AMF's `FENCE` private
/// data interface attached, avoiding a redundant `SetPrivateDataInterface`
/// COM call every frame for the compute converter's reused target pool.
struct FenceBindings<T> {
    bound: Vec<(std::sync::Weak<T>, usize)>,
}
impl<T> Default for FenceBindings<T> {
    fn default() -> Self {
        Self { bound: Vec::new() }
    }
}
impl<T> FenceBindings<T> {
    fn is_bound(&self, texture: &Arc<T>, fence_id: usize) -> bool {
        let ptr = Arc::as_ptr(texture);
        self.bound
            .iter()
            .any(|(kept, id)| *id == fence_id && kept.as_ptr() == ptr && kept.strong_count() > 0)
    }
    fn record(&mut self, texture: &Arc<T>, fence_id: usize) {
        let ptr = Arc::as_ptr(texture);
        self.bound.retain(|(kept, _)| kept.strong_count() > 0);
        if let Some((_, id)) = self.bound.iter_mut().find(|(kept, _)| kept.as_ptr() == ptr) {
            *id = fence_id;
        } else {
            self.bound.push((Arc::downgrade(texture), fence_id));
        }
    }
}
/// The context's D3D12 interface.
pub(crate) struct D3d12Context {
    raw: *mut Context2,
    fences: FenceBindings<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
}
impl D3d12Context {
    pub fn new(context: *mut AMFContext) -> Result<Self> {
        // SAFETY: `context` is a live AMF context, and QueryInterface writes an added reference to
        // an AMFContext2 into `interface`, which is checked for null.
        unsafe {
            let mut interface = ptr::null_mut();
            check(((*(*context).pVtbl).QueryInterface.unwrap())(
                context,
                &CONTEXT2,
                &mut interface,
            ))
            .context("AMF without D3D12 support")?;
            if interface.is_null() {
                anyhow::bail!("AMF returned no D3D12 context");
            }
            Ok(Self {
                raw: interface.cast(),
                fences: FenceBindings::default(),
            })
        }
    }
    pub fn init(&self, device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Result<()> {
        // SAFETY: `self.raw` is the live AMFContext2 from `new`, whose table has InitDX12 right after
        // AMFContext1's 65 entries, and `device` is a live D3D12 device.
        unsafe {
            check(((*(*self.raw).vtable).init_dx12)(
                self.raw.cast(),
                device.as_raw(),
                120,
            ))
            .context("AMF InitDX12")
        }
    }
    /// `texture` as an AMF input surface, kept alive until AMF releases it.
    pub fn wrap(
        &self,
        texture: &Arc<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
        ownership: &mut Ownership,
    ) -> Result<Surface> {
        // SAFETY: `self.raw` is the live AMFContext2, `ownership` is boxed so the observer address
        // stays valid, and `texture` is held in it until AMF releases the surface.
        unsafe {
            let mut surface = ptr::null_mut();
            check(((*(*self.raw).vtable).surface_from_dx12)(
                self.raw.cast(),
                texture.as_raw(),
                &mut surface,
                ownership.raw(),
            ))
            .context("AMF wrap D3D12 texture")?;
            if surface.is_null() {
                anyhow::bail!("AMF returned no D3D12 surface");
            }
            let owned = Surface(surface);
            validate_surface(owned.0, "AMF wrap D3D12 texture")?;
            ownership.hold(
                owned.0,
                Held::D3d12 {
                    _texture: texture.clone(),
                },
            );
            Ok(owned)
        }
    }
    /// Tell AMF to wait for `fence` to reach `value` before reading `texture`
    /// (in the COMMON state). AMF signals the fence again when it has read the
    /// texture and records the new value on the fence, so the fence must be the
    /// texture's alone. Binds `FENCE` private data once per live
    /// `(texture, fence)` pair.
    pub fn synchronize(
        &mut self,
        texture: &Arc<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
        fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
        value: u64,
    ) -> Result<()> {
        set_resource_state(
            texture,
            windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COMMON,
        )?;
        let fence_id = fence.as_raw() as usize;
        // SAFETY: `texture` and `fence` are live D3D12 objects, and each data pointer refers to a
        // local of exactly the size passed.
        unsafe {
            if !self.fences.is_bound(texture, fence_id) {
                texture.SetPrivateDataInterface(&FENCE, fence)?;
                self.fences.record(texture, fence_id);
            }
            fence.SetPrivateData(&FENCE_VALUE, 8, Some((&value as *const u64).cast()))?;
        }
        Ok(())
    }
}
impl Drop for D3d12Context {
    fn drop(&mut self) {
        // SAFETY: `self.raw` holds the one reference QueryInterface added in `new`, and entry 1 of
        // AMFContext1's table is Release.
        unsafe {
            let release: unsafe extern "C" fn(*mut std::ffi::c_void) -> amf_long =
                std::mem::transmute((*(*self.raw).vtable)._context1[1]);
            release(self.raw.cast());
        }
    }
}
// AMF's D3D12 synchronisation private data (core/D3D12AMF.h).
const RESOURCE_STATE: windows::core::GUID = windows::core::GUID::from_values(
    0x452da9bf,
    0x4ad7,
    0x47a5,
    [0xa6, 0x9b, 0x96, 0xd3, 0x23, 0x76, 0xf2, 0xf3],
);
const FENCE: windows::core::GUID = windows::core::GUID::from_values(
    0x910a7928,
    0x57bd,
    0x4b04,
    [0x91, 0xa3, 0xe7, 0xb8, 0x04, 0x12, 0xcd, 0xa5],
);
const FENCE_VALUE: windows::core::GUID = windows::core::GUID::from_values(
    0x62a693d3,
    0xbb4a,
    0x46c9,
    [0xa5, 0x04, 0x9a, 0x8e, 0x97, 0xbf, 0xf0, 0x56],
);
/// AMF records its last transition here as well. Recycled inputs may remain in
/// COPY_SOURCE after encoding; the next conversion must transition from that state.
pub(crate) fn resource_state(
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
) -> Result<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES> {
    let mut state = 0u32;
    let mut size = std::mem::size_of_val(&state) as u32;
    // SAFETY: The borrowed resource is live; GetPrivateData writes at most the
    // supplied four bytes to this initialized local, whose returned size is checked.
    unsafe {
        texture.GetPrivateData(
            &RESOURCE_STATE,
            &mut size,
            Some((&mut state as *mut u32).cast()),
        )
    }
    .context("reading the AMF input resource state")?;
    anyhow::ensure!(size == 4, "invalid AMF input resource state size {size}");
    Ok(windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES(
        state as i32,
    ))
}

pub(crate) fn set_resource_state(
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    state: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
) -> Result<()> {
    let state = state.0 as u32;
    // SAFETY: The borrowed resource is live and SetPrivateData copies exactly the
    // supplied four bytes from this local before returning.
    unsafe { texture.SetPrivateData(&RESOURCE_STATE, 4, Some((&state as *const u32).cast())) }
        .context("recording the AMF input resource state")
}
/// The value last recorded on `fence` for AMF, by us or by AMF.
pub(crate) fn fence_value(
    fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
) -> Option<u64> {
    let mut value = 0u64;
    let mut size = 8u32;
    // SAFETY: `fence` is live, and `value` is a local u64 whose 8-byte size is passed in `size`.
    unsafe {
        fence
            .GetPrivateData(
                &FENCE_VALUE,
                &mut size,
                Some((&mut value as *mut u64).cast()),
            )
            .ok()?;
    }
    (size == 8).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn ownership_wait_wakes_on_release_and_keeps_held_surface_until_callback() {
        let mut ownership = Ownership::new();
        let surface = std::ptr::dangling_mut::<AMFSurface>();
        ownership.hold(surface, Held::Nothing);
        ownership.wait_below(1, Duration::ZERO);
        assert_eq!(ownership.retained(), 1);
        let observer = ownership.raw() as usize;
        let surface_key = surface as usize;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(10));
                // SAFETY: The boxed observer stays alive until the scoped
                // thread joins. The callback only uses the fake surface as
                // a map key, exactly as when AMF releases a native surface.
                unsafe {
                    released(
                        observer as *mut AMFSurfaceObserver,
                        surface_key as *mut AMFSurface,
                    )
                };
            });
            let started = Instant::now();
            ownership.wait_below(1, Duration::from_secs(5));
            assert_eq!(ownership.retained(), 0);
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "release did not wake capacity wait"
            );
        });
        // A release before waiting is also observed without waiting for the
        // timeout, even though its notification has already happened.
        let started = Instant::now();
        ownership.wait_below(1, Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_release_drops_only_its_own_surface_and_a_reused_surface_replaces_its_owner() {
        let mut ownership = Ownership::new();
        let observer = ownership.raw();
        let first = std::ptr::dangling_mut::<AMFSurface>();
        let second = first.wrapping_byte_add(64);
        let third = first.wrapping_byte_add(128);
        for surface in [first, second, third, second] {
            ownership.hold(surface, Held::Nothing);
        }
        assert_eq!(ownership.retained(), 3);
        // SAFETY: The boxed observer is alive; the fake surfaces are only keys.
        unsafe { released(observer, second) };
        assert_eq!(ownership.retained(), 2);
        // SAFETY: As above; a surface AMF never held is ignored.
        unsafe { released(observer, second) };
        assert_eq!(ownership.retained(), 2);
        // SAFETY: As above.
        unsafe {
            released(observer, first);
            released(observer, third);
        }
        assert_eq!(ownership.retained(), 0);
    }

    #[test]
    fn fence_bindings_track_live_texture_fence_pairs_and_prune_dropped_textures() {
        let mut bindings = FenceBindings::<u32>::default();
        let a = Arc::new(1);
        let b = Arc::new(2);
        assert!(!bindings.is_bound(&a, 100));
        bindings.record(&a, 100);
        assert!(bindings.is_bound(&a, 100));
        assert!(!bindings.is_bound(&a, 200), "different fence rebinds");
        assert!(!bindings.is_bound(&b, 100), "different texture binds");
        bindings.record(&b, 200);
        assert!(bindings.is_bound(&a, 100));
        assert!(bindings.is_bound(&b, 200));
        // Rebinding `a` to a new fence replaces its entry without growing.
        bindings.record(&a, 300);
        assert!(!bindings.is_bound(&a, 100));
        assert!(bindings.is_bound(&a, 300));
        assert_eq!(bindings.bound.len(), 2);
        // Dropping `a` allows the next record to prune its dead Weak entry.
        drop(a);
        let c = Arc::new(3);
        bindings.record(&c, 400);
        assert_eq!(bindings.bound.len(), 2);
        assert!(bindings.is_bound(&b, 200));
        assert!(bindings.is_bound(&c, 400));
    }
}
