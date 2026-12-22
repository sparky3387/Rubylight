//! Vulkan implicit layer that offers HDR surface formats on a virtual display.
//!
//! While a Rubylight stream holds its HDR lease (a named event), the layer
//! adds HDR10 (A2B10G10R10, ST2084) and scRGB (R16G16B16A16 float, extended
//! linear) to the formats a Win32 surface reports, so games can enable HDR on
//! a virtual display whose driver does not advertise it. Every other call is
//! passed to the next layer unchanged. The ABI follows Vulkan's `vk_layer.h`
//! and the libvirtualdisplay layer this one replaces.
//!
//! All entry points are called by the Vulkan loader, which guarantees the
//! pointer arguments Vulkan's valid-usage rules describe; each `unsafe` block
//! relies on that contract.
#![warn(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
mod probe;
#[cfg(test)]
use probe::{INJECT_CACHE_TTL, inject_with};
use probe::{InjectCache, inject};
#[cfg(test)]
use std::time::{Duration, Instant};
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{Mutex, OnceLock},
};
type Handle = *mut c_void;
type Function = Option<unsafe extern "system" fn()>;
type Gipa = unsafe extern "system" fn(Handle, *const c_char) -> Function;
type Create = unsafe extern "system" fn(*const CreateInfo, *const c_void, *mut Handle) -> i32;
type Destroy = unsafe extern "system" fn(Handle, *const c_void);
type CreateSurface =
    unsafe extern "system" fn(Handle, *const Win32Surface, *const c_void, *mut u64) -> i32;
type DestroySurface = unsafe extern "system" fn(Handle, u64, *const c_void);
type Formats = unsafe extern "system" fn(Handle, u64, *mut u32, *mut Format) -> i32;
type Formats2 =
    unsafe extern "system" fn(Handle, *const SurfaceInfo, *mut u32, *mut Format2) -> i32;
const SUCCESS: i32 = 0;
const INCOMPLETE: i32 = 5;
const FAILED: i32 = -3;
const MAX_FORMATS: u32 = 4096;
#[repr(C)]
pub struct CreateInfo {
    kind: u32,
    next: *const c_void,
    flags: u32,
    app: *const c_void,
    layers: u32,
    layer_names: *const *const c_char,
    extensions: u32,
    extension_names: *const *const c_char,
}
#[repr(C)]
pub struct Win32Surface {
    kind: u32,
    next: *const c_void,
    flags: u32,
    instance: Handle,
    window: Handle,
}
#[repr(C)]
pub struct SurfaceInfo {
    kind: u32,
    next: *const c_void,
    surface: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    format: i32,
    color_space: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Format2 {
    kind: u32,
    next: *mut c_void,
    format: Format,
}
impl Default for Format2 {
    fn default() -> Self {
        Self {
            kind: 1000119002,
            next: ptr::null_mut(),
            format: Format::default(),
        }
    }
}
const IMAGE_COMPRESSION_PROPERTIES_EXT: u32 = 1000338003;
#[repr(C)]
struct VulkanHeader {
    kind: u32,
    next: *mut VulkanHeader,
}
#[repr(C)]
struct ImageCompressionProperties {
    kind: u32,
    next: *mut VulkanHeader,
    flags: u32,
    fixed_rate_flags: u32,
}
/// Populate known `VkSurfaceFormat2KHR` `pNext` extension structures on
/// layer-injected entries so callers do not observe uninitialized values.
///
/// # Safety
/// Every pointer in the `next` chain is null or points to a valid Vulkan output
/// structure whose `sType` matches its C layout.
unsafe fn fill_known_pnext(mut next: *mut c_void) {
    // Bound chain traversal on untrusted/malformed caller chains.
    for _ in 0..32 {
        if next.is_null() {
            break;
        }
        // SAFETY: callers guarantee each `pNext` node begins with `{ sType, pNext }`.
        // Copy `kind` and `next` before creating any `&mut` to the same node so
        // the shared reference does not stay alive across a mutable alias.
        let (kind, next_ptr) = unsafe {
            let header = &*(next as *const VulkanHeader);
            (header.kind, header.next.cast::<c_void>())
        };
        if kind == IMAGE_COMPRESSION_PROPERTIES_EXT {
            // SAFETY: `sType == VK_STRUCTURE_TYPE_IMAGE_COMPRESSION_PROPERTIES_EXT` identifies `ImageCompressionProperties`.
            let props = unsafe { &mut *(next as *mut ImageCompressionProperties) };
            props.flags = 0;
            props.fixed_rate_flags = 0;
        }
        next = next_ptr;
    }
}
#[repr(C)]
struct Link {
    next: *mut Link,
    gipa: Gipa,
    physical_gipa: Function,
}
#[repr(C)]
struct Chain<L> {
    kind: u32,
    next: *const c_void,
    function: i32,
    link: *mut L,
}
#[repr(C)]
struct DeviceLink {
    next: *mut DeviceLink,
    gipa: Gipa,
    gdpa: Gipa,
}
#[cfg(test)]
type DeviceChain = Chain<DeviceLink>;
trait LinkNext: Sized {
    fn next_link(&self) -> *mut Self;
}
impl LinkNext for Link {
    fn next_link(&self) -> *mut Self {
        self.next
    }
}
impl LinkNext for DeviceLink {
    fn next_link(&self) -> *mut Self {
        self.next
    }
}
/// Locate the Vulkan loader's layer link node (`kind`, `function == 0`) in
/// `first` and advance its `link` to the next layer.
///
/// # Safety
/// `first` is null or heads a valid `VkBaseInStructure` `pNext` chain whose
/// matching `kind` entry is `Chain<L>`.
unsafe fn take_loader_link<L: LinkNext>(first: *const c_void, kind: u32) -> Option<*mut L> {
    let mut chain = first as *mut Chain<L>;
    // SAFETY: callers guarantee each node in `first` begins with `{ sType, pNext }`.
    unsafe {
        for _ in 0..128 {
            if chain.is_null() {
                return None;
            }
            if (*chain).kind == kind && (*chain).function == 0 {
                let link = (*chain).link;
                if link.is_null() {
                    return None;
                }
                (*chain).link = (*link).next_link();
                return Some(link);
            }
            chain = (*chain).next as *mut Chain<L>;
        }
    }
    None
}
#[repr(C)]
pub struct Negotiation {
    kind: i32,
    next: *mut c_void,
    version: u32,
    gipa: Option<Gipa>,
    gdpa: Option<Gipa>,
    physical_gipa: Option<Gipa>,
}
#[derive(Clone, Copy)]
struct Instance {
    handle: usize,
    next: Gipa,
    physical_next: Option<Gipa>,
    destroy: Option<Destroy>,
    create_surface: Option<CreateSurface>,
    destroy_surface: Option<DestroySurface>,
    formats: Option<Formats>,
    formats2: Option<Formats2>,
}
#[derive(Default)]
struct State {
    instances: BTreeMap<usize, Instance>,
    devices: BTreeMap<usize, Gipa>,
    surfaces: BTreeMap<u64, (usize, usize)>,
    inject: InjectCache,
}
fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}
/// The loader's dispatch table pointer, which identifies the instance or
/// device behind a dispatchable handle and is shared by its child objects.
///
/// # Safety
/// `handle` is null or a dispatchable Vulkan handle.
unsafe fn key(handle: Handle) -> Option<usize> {
    // SAFETY: a dispatchable handle points at its dispatch table pointer.
    unsafe {
        if handle.is_null() {
            None
        } else {
            Some(*(handle.cast::<usize>()))
        }
    }
}
/// The instance a dispatchable handle belongs to.
///
/// # Safety
/// `handle` is null or a dispatchable Vulkan handle, as for [`key`].
unsafe fn instance(handle: Handle) -> Option<Instance> {
    // SAFETY: forwarded from the caller.
    let key = unsafe { key(handle) }?;
    state().lock().ok()?.instances.get(&key).copied()
}
fn extend(formats: &mut Vec<Format>) {
    for additional in [
        Format {
            format: 97,
            color_space: 1000104002,
        },
        Format {
            format: 64,
            color_space: 1000104008,
        },
    ] {
        if !formats
            .iter()
            .any(|f| f.color_space == additional.color_space)
        {
            formats.push(additional);
        }
    }
}
unsafe extern "system" fn create(
    info: *const CreateInfo,
    allocator: *const c_void,
    result: *mut Handle,
) -> i32 {
    // SAFETY: called as vkCreateInstance with a valid create info whose pNext chain
    // holds the loader's layer link (VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
    // 47); the next layer's vkGetInstanceProcAddr returns functions with the
    // signatures they are transmuted to.
    unsafe {
        if info.is_null() || result.is_null() {
            return FAILED;
        }
        let Some(link) = take_loader_link::<Link>((*info).next, 47) else {
            return FAILED;
        };
        let next = (*link).gipa;
        let physical_next = std::mem::transmute::<Function, Option<Gipa>>((*link).physical_gipa);
        let Some(next_create) = next(ptr::null_mut(), c"vkCreateInstance".as_ptr()) else {
            return FAILED;
        };
        let next_create: Create = std::mem::transmute(next_create);
        let code = next_create(info, allocator, result);
        if code != SUCCESS {
            return code;
        }
        let Some(key) = key(*result) else {
            return FAILED;
        };
        macro_rules! load {
            ($name:literal, $ty:ty) => {
                std::mem::transmute::<Function, Option<$ty>>(next(*result, $name.as_ptr()))
            };
        }
        let data = Instance {
            handle: *result as usize,
            next,
            physical_next,
            destroy: load!(c"vkDestroyInstance", Destroy),
            create_surface: load!(c"vkCreateWin32SurfaceKHR", CreateSurface),
            destroy_surface: load!(c"vkDestroySurfaceKHR", DestroySurface),
            formats: load!(c"vkGetPhysicalDeviceSurfaceFormatsKHR", Formats),
            formats2: load!(c"vkGetPhysicalDeviceSurfaceFormats2KHR", Formats2),
        };
        if let Ok(mut s) = state().lock() {
            s.instances.insert(key, data);
        }
        SUCCESS
    }
}
unsafe extern "system" fn destroy(handle: Handle, allocator: *const c_void) {
    // SAFETY: called as vkDestroyInstance on an instance created through `create`;
    // `next` is that instance's own vkDestroyInstance.
    unsafe {
        let data = key(handle).and_then(|key| {
            state().lock().ok().and_then(|mut s| {
                s.surfaces.retain(|_, (owner, _)| *owner != key);
                s.instances.remove(&key)
            })
        });
        if let Some(next) = data.and_then(|d| d.destroy) {
            next(handle, allocator);
        }
    }
}
unsafe extern "system" fn create_surface(
    handle: Handle,
    info: *const Win32Surface,
    allocator: *const c_void,
    surface: *mut u64,
) -> i32 {
    // SAFETY: called as vkCreateWin32SurfaceKHR; `info` and `surface` are valid
    // when non-null, and `surface` holds the new handle on success.
    unsafe {
        let Some(next) = instance(handle).and_then(|d| d.create_surface) else {
            return FAILED;
        };
        let code = next(handle, info, allocator, surface);
        if code == SUCCESS
            && !info.is_null()
            && !surface.is_null()
            && let Some(owner) = key(handle)
            && let Ok(mut s) = state().lock()
        {
            s.surfaces
                .insert(*surface, (owner, (*info).window as usize));
        }
        code
    }
}
unsafe extern "system" fn destroy_surface(handle: Handle, surface: u64, allocator: *const c_void) {
    // SAFETY: called as vkDestroySurfaceKHR on an instance this layer recorded.
    unsafe {
        if let Ok(mut s) = state().lock() {
            s.surfaces.remove(&surface);
        }
        if let Some(next) = instance(handle).and_then(|d| d.destroy_surface) {
            next(handle, surface, allocator);
        }
    }
}
unsafe extern "system" fn create_device(
    physical: Handle,
    info: *const c_void,
    allocator: *const c_void,
    device: *mut Handle,
) -> i32 {
    // SAFETY: called as vkCreateDevice with a valid create info whose pNext chain
    // holds the loader's layer link (VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
    // 48); the next layer's functions have the signatures they are transmuted to.
    unsafe {
        if info.is_null() || device.is_null() {
            return FAILED;
        }
        let Some(link) = take_loader_link::<DeviceLink>((*(info.cast::<CreateInfo>())).next, 48)
        else {
            return FAILED;
        };
        let gipa = (*link).gipa;
        let gdpa = (*link).gdpa;
        let Some(data) = instance(physical) else {
            return FAILED;
        };
        let Some(next) = gipa(data.handle as Handle, c"vkCreateDevice".as_ptr()) else {
            return FAILED;
        };
        let next: unsafe extern "system" fn(
            Handle,
            *const c_void,
            *const c_void,
            *mut Handle,
        ) -> i32 = std::mem::transmute(next);
        let result = next(physical, info, allocator, device);
        if result == SUCCESS
            && let Some(key) = key(*device)
            && let Ok(mut state) = state().lock()
        {
            state.devices.insert(key, gdpa);
        }
        result
    }
}
unsafe extern "system" fn destroy_device(device: Handle, allocator: *const c_void) {
    // SAFETY: called as vkDestroyDevice on a device created through `create_device`,
    // whose recorded vkGetDeviceProcAddr returns its vkDestroyDevice.
    unsafe {
        let next = key(device)
            .and_then(|key| state().lock().ok().and_then(|mut s| s.devices.remove(&key)));
        if let Some(next) = next.and_then(|gdpa| gdpa(device, c"vkDestroyDevice".as_ptr())) {
            let next: Destroy = std::mem::transmute(next);
            next(device, allocator);
        }
    }
}
unsafe fn copy_formats(
    formats: &[Format],
    count: *mut u32,
    mut write: impl FnMut(usize, Format),
) -> i32 {
    // SAFETY: `count` is valid, and `write` runs only for indices within `*count`.
    let written = unsafe {
        let written = (*count as usize).min(formats.len());
        for (i, format) in formats[..written].iter().enumerate() {
            write(i, *format);
        }
        *count = written as u32;
        written
    };
    if written < formats.len() {
        INCOMPLETE
    } else {
        SUCCESS
    }
}
/// # Safety
/// `count` is valid when non-null, and `next` writes `*base` only on `SUCCESS`.
unsafe fn base_count<A: Copy, T>(
    next: unsafe extern "system" fn(Handle, A, *mut u32, *mut T) -> i32,
    device: Handle,
    arg: A,
    surface: u64,
    count: *mut u32,
    out: *mut T,
) -> Result<u32, i32> {
    // SAFETY: Caller guarantees `count` and `out` satisfy `next`'s Vulkan contract.
    unsafe {
        if !inject(surface) {
            return Err(next(device, arg, count, out));
        }
        let mut base = 0;
        if next(device, arg, &mut base, ptr::null_mut()) != SUCCESS || base > MAX_FORMATS {
            return Err(next(device, arg, count, out));
        }
        Ok(base)
    }
}
unsafe extern "system" fn formats(
    device: Handle,
    surface: u64,
    count: *mut u32,
    out: *mut Format,
) -> i32 {
    // SAFETY: called as vkGetPhysicalDeviceSurfaceFormatsKHR: `count` is valid when
    // non-null and `out`, when non-null, has room for `*count` formats.
    unsafe {
        let Some(next) = instance(device).and_then(|d| d.formats) else {
            return FAILED;
        };
        if count.is_null() {
            return FAILED;
        }
        let mut base = match base_count(next, device, surface, surface, count, out) {
            Ok(b) => b,
            Err(code) => return code,
        };
        let mut values = Vec::with_capacity(base as usize + 2);
        if base > 0 {
            values.resize(base as usize, Format::default());
            let code = next(device, surface, &mut base, values.as_mut_ptr());
            if !matches!(code, SUCCESS | INCOMPLETE) || base as usize > values.len() {
                return next(device, surface, count, out);
            }
            values.truncate(base as usize);
        }
        extend(&mut values);
        if out.is_null() {
            *count = values.len() as u32;
            SUCCESS
        } else {
            copy_formats(&values, count, |i, format| *out.add(i) = format)
        }
    }
}
unsafe extern "system" fn formats2(
    device: Handle,
    info: *const SurfaceInfo,
    count: *mut u32,
    out: *mut Format2,
) -> i32 {
    // SAFETY: called as vkGetPhysicalDeviceSurfaceFormats2KHR: `info` and `count`
    // are valid when non-null and `out`, when non-null, has room for `*count`
    // entries whose sType and pNext the caller set.
    unsafe {
        let Some(next) = instance(device).and_then(|d| d.formats2) else {
            return FAILED;
        };
        if count.is_null() {
            return FAILED;
        }
        if info.is_null() {
            return next(device, info, count, out);
        }
        let mut base = match base_count(next, device, info, (*info).surface, count, out) {
            Ok(b) => b,
            Err(code) => return code,
        };
        if out.is_null() {
            let mut values = Vec::with_capacity(base as usize + 2);
            if base > 0 {
                let mut raw = vec![Format2::default(); base as usize];
                let code = next(device, info, &mut base, raw.as_mut_ptr());
                if !matches!(code, SUCCESS | INCOMPLETE) || base as usize > raw.len() {
                    return next(device, info, count, out);
                }
                values.extend(raw[..base as usize].iter().map(|v| v.format));
            }
            extend(&mut values);
            *count = values.len() as u32;
            return SUCCESS;
        }
        let capacity = *count as usize;
        if capacity == 0 {
            let mut empty = Vec::new();
            extend(&mut empty);
            *count = 0;
            return if base == 0 && empty.is_empty() {
                SUCCESS
            } else {
                INCOMPLETE
            };
        }
        // Let the next layer fill caller-owned `out` entries directly, including
        // their `pNext` chains, before appending any injected HDR formats.
        let mut base_written = capacity as u32;
        let code = next(device, info, &mut base_written, out);
        if !matches!(code, SUCCESS | INCOMPLETE)
            || base_written as usize > capacity
            || base_written > MAX_FORMATS
        {
            return next(device, info, count, out);
        }
        let base_written = base_written as usize;
        if code == INCOMPLETE {
            *count = base_written as u32;
            return INCOMPLETE;
        }
        let mut values: Vec<_> = (0..base_written).map(|i| (*out.add(i)).format).collect();
        extend(&mut values);
        copy_formats(&values, count, |i, format| {
            if i >= base_written {
                let entry = out.add(i);
                (*entry).format = format;
                fill_known_pnext((*entry).next);
            }
        })
    }
}
/// Convert a non-null layer entry point pointer to `PFN_vkVoidFunction`.
///
/// # Safety
/// `f` points to an `unsafe extern "system" fn` whose ABI matches the queried Vulkan command.
unsafe fn proc_fn(f: *const ()) -> Function {
    // SAFETY: Caller guarantees `f` is a valid `extern "system"` function pointer.
    Some(unsafe { std::mem::transmute::<*const (), unsafe extern "system" fn()>(f) })
}
/// The layer's `vkGetInstanceProcAddr`: its own entry points by name,
/// everything else from the next layer.
///
/// # Safety
/// Called by the Vulkan loader: `handle` is null or a `VkInstance`, and
/// `name` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkGetInstanceProcAddr(
    handle: Handle,
    name: *const c_char,
) -> Function {
    // SAFETY: `name` is NUL-terminated; each returned entry point is erased to
    // PFN_vkVoidFunction, as the API defines.
    unsafe {
        if name.is_null() {
            return None;
        }
        let cmd = CStr::from_ptr(name).to_bytes();
        // The Khronos Vulkan loader itself queries
        // `next_gipa(*created_instance, "vkCreateInstance")` with a non-null,
        // not-yet-registered instance pointer (`loader/loader.c`), and outer
        // implicit layers do the same. Resolve these loader bootstrap commands
        // before checking `state().instances`, matching
        // `loader_gpa_instance_terminator` (#292).
        match cmd {
            b"vkGetInstanceProcAddr" => return proc_fn(vkGetInstanceProcAddr as *const ()),
            b"vkCreateInstance" => return proc_fn(create as *const ()),
            b"vk_layerGetPhysicalDeviceProcAddr" => {
                return proc_fn(vkGetPhysicalDeviceProcAddr as *const ());
            }
            b"vkCreateDevice" if handle.is_null() => {
                // Match Vulkan-Loader's `loader_gpa_instance_terminator` compatibility
                // allowance for layers (such as RTSS) that query `vkCreateDevice` with NULL.
                return proc_fn(create_device as *const ());
            }
            _ => {}
        }
        if handle.is_null() {
            return None;
        }
        let d = instance(handle)?;
        match cmd {
            b"vkCreateDevice" => proc_fn(create_device as *const ()),
            b"vkGetDeviceProcAddr" => proc_fn(vkGetDeviceProcAddr as *const ()),
            b"vkDestroyInstance" => proc_fn(destroy as *const ()),
            b"vkCreateWin32SurfaceKHR" => d
                .create_surface
                .and_then(|_| proc_fn(create_surface as *const ())),
            b"vkDestroySurfaceKHR" => d
                .destroy_surface
                .and_then(|_| proc_fn(destroy_surface as *const ())),
            b"vkGetPhysicalDeviceSurfaceFormatsKHR" => {
                d.formats.and_then(|_| proc_fn(formats as *const ()))
            }
            b"vkGetPhysicalDeviceSurfaceFormats2KHR" => {
                d.formats2.and_then(|_| proc_fn(formats2 as *const ()))
            }
            _ => (d.next)(handle, name),
        }
    }
}
/// The layer's `vkGetDeviceProcAddr`.
///
/// # Safety
/// Called by the Vulkan loader: `device` is a `VkDevice` created through
/// this layer, and `name` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkGetDeviceProcAddr(device: Handle, name: *const c_char) -> Function {
    // SAFETY: `name` is NUL-terminated; each returned entry point is erased to
    // PFN_vkVoidFunction, as the API defines.
    unsafe {
        if name.is_null() {
            return None;
        }
        let gdpa = key(device).and_then(|key| {
            state()
                .lock()
                .ok()
                .and_then(|s| s.devices.get(&key).copied())
        })?;
        match CStr::from_ptr(name).to_bytes() {
            b"vkGetDeviceProcAddr" => proc_fn(vkGetDeviceProcAddr as *const ()),
            b"vkDestroyDevice" => proc_fn(destroy_device as *const ()),
            _ => gdpa(device, name),
        }
    }
}
/// The layer's `vkGetPhysicalDeviceProcAddr`: physical-device commands it hooks
/// or the next layer's `pfnNextGetPhysicalDeviceProcAddr`.
///
/// # Safety
/// Called by the Vulkan loader: `handle` is null or a `VkInstance`, and
/// `name` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkGetPhysicalDeviceProcAddr(
    handle: Handle,
    name: *const c_char,
) -> Function {
    // SAFETY: `name` is NUL-terminated; each returned physical-device entry
    // point is erased to PFN_vkVoidFunction, as the API defines.
    unsafe {
        if name.is_null() {
            return None;
        }
        let d = instance(handle)?;
        match CStr::from_ptr(name).to_bytes() {
            b"vkGetPhysicalDeviceSurfaceFormatsKHR" => {
                d.formats.and_then(|_| proc_fn(formats as *const ()))
            }
            b"vkGetPhysicalDeviceSurfaceFormats2KHR" => {
                d.formats2.and_then(|_| proc_fn(formats2 as *const ()))
            }
            _ => d.physical_next.and_then(|next| next(handle, name)),
        }
    }
}
/// Loader-layer interface negotiation (version 2).
///
/// # Safety
/// `info` is null or a valid `VkNegotiateLayerInterface`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn vkNegotiateLoaderLayerInterfaceVersion(
    info: *mut Negotiation,
) -> i32 {
    // SAFETY: the loader passes a valid VkNegotiateLayerInterface or null.
    unsafe {
        if info.is_null() || (*info).kind != 1 || (*info).version < 1 {
            return FAILED;
        }
        (*info).version = (*info).version.min(2);
        (*info).gipa = Some(vkGetInstanceProcAddr);
        (*info).gdpa = Some(vkGetDeviceProcAddr);
        if (*info).version >= 2 {
            (*info).physical_gipa = Some(vkGetPhysicalDeviceProcAddr);
        }
        SUCCESS
    }
}
#[cfg(test)]
mod tests;
