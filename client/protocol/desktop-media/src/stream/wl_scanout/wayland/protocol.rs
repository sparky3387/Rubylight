//! Raw Wayland color-management-v1 and linux-dmabuf-v1 wire descriptors, listeners, and connection wrapper.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};

use sdl3_sys::everything::*;

use super::super::cm::{PRIMARIES_BT2020, TF_ST2084_PQ};
use super::super::{ColorSupport, DescriptionInfo, DmabufLog, PqParams};
use crate::stream::wl_presentation::wayland::{
    Api, DISPLAY_GET_REGISTRY, Interface, MARSHAL_FLAG_DESTROY, Message, Proxy, Queue,
    REGISTRY_BIND, Shared, SyncFence,
};

const fn message(
    name: &'static CStr,
    signature: &'static CStr,
    types: *const *const Interface,
) -> Message {
    Message {
        name: name.as_ptr(),
        signature: signature.as_ptr(),
        types,
    }
}

const fn interface(
    name: &'static CStr,
    version: c_int,
    methods: &'static [Message],
    events: &'static [Message],
) -> Interface {
    Interface {
        name: name.as_ptr(),
        version,
        method_count: methods.len() as c_int,
        methods: if methods.is_empty() {
            null()
        } else {
            methods.as_ptr()
        },
        event_count: events.len() as c_int,
        events: if events.is_empty() {
            null()
        } else {
            events.as_ptr()
        },
    }
}

// color-management-v1.xml and linux-dmabuf-v1.xml (versions 1 and 4): what wayland-scanner
// would generate. Unused requests are listed so that each opcode is the protocol's.
static NULLS: Shared<[*const Interface; 8]> = Shared([null(); 8]);

static CM_SURFACE_TYPES: Shared<[*const Interface; 2]> = Shared([&CM_SURFACE_IF.0, null()]);
static CM_FEEDBACK_TYPES: Shared<[*const Interface; 2]> = Shared([&CM_FEEDBACK_IF.0, null()]);
static CM_PARAMS_TYPES: Shared<[*const Interface; 1]> = Shared([&PARAMS_IF.0]);
static CM_REQUESTS: Shared<[Message; 7]> = Shared([
    message(c"destroy", c"", NULLS.0.as_ptr()),
    message(c"get_output", c"no", NULLS.0.as_ptr()),
    message(c"get_surface", c"no", CM_SURFACE_TYPES.0.as_ptr()),
    message(c"get_surface_feedback", c"no", CM_FEEDBACK_TYPES.0.as_ptr()),
    message(c"create_icc_creator", c"n", NULLS.0.as_ptr()),
    message(
        c"create_parametric_creator",
        c"n",
        CM_PARAMS_TYPES.0.as_ptr(),
    ),
    message(c"create_windows_scrgb", c"n", NULLS.0.as_ptr()),
]);
static CM_EVENTS: Shared<[Message; 5]> = Shared([
    message(c"supported_intent", c"u", NULLS.0.as_ptr()),
    message(c"supported_feature", c"u", NULLS.0.as_ptr()),
    message(c"supported_tf_named", c"u", NULLS.0.as_ptr()),
    message(c"supported_primaries_named", c"u", NULLS.0.as_ptr()),
    message(c"done", c"", NULLS.0.as_ptr()),
]);
pub(super) static CM_IF: Shared<Interface> = Shared(interface(
    c"wp_color_manager_v1",
    1,
    &CM_REQUESTS.0,
    &CM_EVENTS.0,
));
pub(super) const CM_DESTROY: u32 = 0;
pub(super) const CM_GET_SURFACE: u32 = 2;
const CM_GET_SURFACE_FEEDBACK: u32 = 3;
const CM_CREATE_PARAMETRIC_CREATOR: u32 = 5;

static CM_SURFACE_REQUESTS: Shared<[Message; 3]> = Shared([
    message(c"destroy", c"", NULLS.0.as_ptr()),
    message(c"set_image_description", c"ou", NULLS.0.as_ptr()),
    message(c"unset_image_description", c"", NULLS.0.as_ptr()),
]);
pub(super) static CM_SURFACE_IF: Shared<Interface> = Shared(interface(
    c"wp_color_management_surface_v1",
    1,
    &CM_SURFACE_REQUESTS.0,
    &[],
));
pub(super) const SURFACE_DESTROY: u32 = 0;
pub(super) const SURFACE_SET_IMAGE_DESCRIPTION: u32 = 1;

static IMAGE_TYPES: Shared<[*const Interface; 1]> = Shared([&IMAGE_IF.0]);
static CM_FEEDBACK_REQUESTS: Shared<[Message; 3]> = Shared([
    message(c"destroy", c"", NULLS.0.as_ptr()),
    message(c"get_preferred", c"n", IMAGE_TYPES.0.as_ptr()),
    message(c"get_preferred_parametric", c"n", IMAGE_TYPES.0.as_ptr()),
]);
static CM_FEEDBACK_EVENTS: Shared<[Message; 1]> =
    Shared([message(c"preferred_changed", c"u", NULLS.0.as_ptr())]);
static CM_FEEDBACK_IF: Shared<Interface> = Shared(interface(
    c"wp_color_management_surface_feedback_v1",
    1,
    &CM_FEEDBACK_REQUESTS.0,
    &CM_FEEDBACK_EVENTS.0,
));
pub(super) const FEEDBACK_DESTROY: u32 = 0;
pub(super) const FEEDBACK_GET_PREFERRED: u32 = 1;

static INFO_TYPES: Shared<[*const Interface; 1]> = Shared([&INFO_IF.0]);
static IMAGE_REQUESTS: Shared<[Message; 2]> = Shared([
    message(c"destroy", c"", NULLS.0.as_ptr()),
    message(c"get_information", c"n", INFO_TYPES.0.as_ptr()),
]);
static IMAGE_EVENTS: Shared<[Message; 2]> = Shared([
    message(c"failed", c"us", NULLS.0.as_ptr()),
    message(c"ready", c"u", NULLS.0.as_ptr()),
]);
pub(super) static IMAGE_IF: Shared<Interface> = Shared(interface(
    c"wp_image_description_v1",
    1,
    &IMAGE_REQUESTS.0,
    &IMAGE_EVENTS.0,
));
pub(super) const IMAGE_DESTROY: u32 = 0;
pub(super) const IMAGE_GET_INFORMATION: u32 = 1;

static INFO_EVENTS: Shared<[Message; 11]> = Shared([
    message(c"done", c"", NULLS.0.as_ptr()),
    message(c"icc_file", c"hu", NULLS.0.as_ptr()),
    message(c"primaries", c"iiiiiiii", NULLS.0.as_ptr()),
    message(c"primaries_named", c"u", NULLS.0.as_ptr()),
    message(c"tf_power", c"u", NULLS.0.as_ptr()),
    message(c"tf_named", c"u", NULLS.0.as_ptr()),
    message(c"luminances", c"uuu", NULLS.0.as_ptr()),
    message(c"target_primaries", c"iiiiiiii", NULLS.0.as_ptr()),
    message(c"target_luminance", c"uu", NULLS.0.as_ptr()),
    message(c"target_max_cll", c"u", NULLS.0.as_ptr()),
    message(c"target_max_fall", c"u", NULLS.0.as_ptr()),
]);
pub(super) static INFO_IF: Shared<Interface> = Shared(interface(
    c"wp_image_description_info_v1",
    1,
    &[],
    &INFO_EVENTS.0,
));

static PARAMS_REQUESTS: Shared<[Message; 10]> = Shared([
    message(c"create", c"n", IMAGE_TYPES.0.as_ptr()),
    message(c"set_tf_named", c"u", NULLS.0.as_ptr()),
    message(c"set_tf_power", c"u", NULLS.0.as_ptr()),
    message(c"set_primaries_named", c"u", NULLS.0.as_ptr()),
    message(c"set_primaries", c"iiiiiiii", NULLS.0.as_ptr()),
    message(c"set_luminances", c"uuu", NULLS.0.as_ptr()),
    message(
        c"set_mastering_display_primaries",
        c"iiiiiiii",
        NULLS.0.as_ptr(),
    ),
    message(c"set_mastering_luminance", c"uu", NULLS.0.as_ptr()),
    message(c"set_max_cll", c"u", NULLS.0.as_ptr()),
    message(c"set_max_fall", c"u", NULLS.0.as_ptr()),
]);
static PARAMS_IF: Shared<Interface> = Shared(interface(
    c"wp_image_description_creator_params_v1",
    1,
    &PARAMS_REQUESTS.0,
    &[],
));
const PARAMS_CREATE: u32 = 0;
const PARAMS_SET_TF_NAMED: u32 = 1;
const PARAMS_SET_PRIMARIES_NAMED: u32 = 3;
const PARAMS_SET_LUMINANCES: u32 = 5;
const PARAMS_SET_MAX_CLL: u32 = 8;

static DMABUF_FEEDBACK_TYPES: Shared<[*const Interface; 2]> =
    Shared([&DMABUF_FEEDBACK_IF.0, null()]);
static DMABUF_REQUESTS: Shared<[Message; 4]> = Shared([
    message(c"destroy", c"", NULLS.0.as_ptr()),
    message(c"create_params", c"n", NULLS.0.as_ptr()),
    message(
        c"get_default_feedback",
        c"4n",
        DMABUF_FEEDBACK_TYPES.0.as_ptr(),
    ),
    message(
        c"get_surface_feedback",
        c"4no",
        DMABUF_FEEDBACK_TYPES.0.as_ptr(),
    ),
]);
static DMABUF_EVENTS: Shared<[Message; 2]> = Shared([
    message(c"format", c"u", NULLS.0.as_ptr()),
    message(c"modifier", c"3uuu", NULLS.0.as_ptr()),
]);
pub(super) static DMABUF_IF: Shared<Interface> = Shared(interface(
    c"zwp_linux_dmabuf_v1",
    4,
    &DMABUF_REQUESTS.0,
    &DMABUF_EVENTS.0,
));
pub(super) const DMABUF_DESTROY: u32 = 0;
pub(super) const DMABUF_GET_SURFACE_FEEDBACK: u32 = 3;

static DMABUF_FEEDBACK_REQUESTS: Shared<[Message; 1]> =
    Shared([message(c"destroy", c"", NULLS.0.as_ptr())]);
static DMABUF_FEEDBACK_EVENTS: Shared<[Message; 7]> = Shared([
    message(c"done", c"", NULLS.0.as_ptr()),
    message(c"format_table", c"hu", NULLS.0.as_ptr()),
    message(c"main_device", c"a", NULLS.0.as_ptr()),
    message(c"tranche_done", c"", NULLS.0.as_ptr()),
    message(c"tranche_target_device", c"a", NULLS.0.as_ptr()),
    message(c"tranche_formats", c"a", NULLS.0.as_ptr()),
    message(c"tranche_flags", c"u", NULLS.0.as_ptr()),
]);
pub(super) static DMABUF_FEEDBACK_IF: Shared<Interface> = Shared(interface(
    c"zwp_linux_dmabuf_feedback_v1",
    4,
    &DMABUF_FEEDBACK_REQUESTS.0,
    &DMABUF_FEEDBACK_EVENTS.0,
));
pub(super) const DMABUF_FEEDBACK_DESTROY: u32 = 0;
const TRANCHE_SCANOUT: u32 = 1;

/// wl_array.
#[repr(C)]
struct WlArray {
    size: usize,
    alloc: usize,
    data: *mut c_void,
}

type Data = *mut c_void;
type Nothing = unsafe extern "C" fn(Data, *mut Proxy);
type OneU = unsafe extern "C" fn(Data, *mut Proxy, u32);
type TwoU = unsafe extern "C" fn(Data, *mut Proxy, u32, u32);
type ThreeU = unsafe extern "C" fn(Data, *mut Proxy, u32, u32, u32);
type EightI = unsafe extern "C" fn(Data, *mut Proxy, i32, i32, i32, i32, i32, i32, i32, i32);
type Fd = unsafe extern "C" fn(Data, *mut Proxy, i32, u32);
type Array = unsafe extern "C" fn(Data, *mut Proxy, *mut WlArray);

// Listeners, laid out as C does.
#[repr(C)]
struct RegistryListener {
    global: unsafe extern "C" fn(Data, *mut Proxy, u32, *const c_char, u32),
    global_remove: OneU,
}
#[repr(C)]
pub(super) struct CmListener {
    pub(super) intent: OneU,
    pub(super) feature: OneU,
    pub(super) tf: OneU,
    pub(super) primaries: OneU,
    pub(super) done: Nothing,
}
#[repr(C)]
struct ChangedListener {
    changed: OneU,
}
#[repr(C)]
pub(super) struct ImageListener {
    pub(super) failed: unsafe extern "C" fn(Data, *mut Proxy, u32, *const c_char),
    pub(super) ready: OneU,
}
#[repr(C)]
pub(super) struct InfoListener {
    pub(super) done: Nothing,
    icc_file: Fd,
    primaries: EightI,
    primaries_named: OneU,
    tf_power: OneU,
    tf_named: OneU,
    luminances: ThreeU,
    target_primaries: EightI,
    target_luminance: TwoU,
    target_max_cll: OneU,
    target_max_fall: OneU,
}
#[repr(C)]
pub(super) struct DmabufListener {
    format: OneU,
    modifier: ThreeU,
}
#[repr(C)]
pub(super) struct DmabufFeedbackListener {
    pub(super) done: Nothing,
    format_table: Fd,
    main_device: Array,
    tranche_done: Nothing,
    tranche_target_device: Array,
    tranche_formats: Array,
    tranche_flags: OneU,
}

struct RegistryData {
    globals: Vec<(u32, String, u32)>,
}
#[derive(Default)]
pub(super) struct CmData {
    pub(super) support: ColorSupport,
    pub(super) done: bool,
}
#[derive(Default)]
pub(super) struct ChangedData {
    pub(super) changed: bool,
}
#[derive(Default)]
pub(super) struct ImageData {
    pub(super) state: Option<Result<(), String>>,
}
#[derive(Default)]
pub(super) struct InfoData {
    pub(super) info: DescriptionInfo,
    pub(super) done: bool,
}
#[derive(Default)]
pub(super) struct DmabufData {
    table: Vec<(u32, u64)>,
    tranches: Vec<(bool, Vec<(u32, u64)>)>,
    flags: u32,
    indices: Vec<u16>,
    pub(super) log: DmabufLog,
    pub(super) dirty: bool,
}

// SAFETY (all listeners): `data` is the `Box::into_raw` pointer the listener was added with,
// which stays allocated until after its proxy is destroyed; libwayland calls them from the
// dispatch of our private queue, on the thread dispatching it, never at the same time as
// anything else touching the allocation.
unsafe extern "C" fn registry_global(
    data: Data,
    _: *mut Proxy,
    name: u32,
    interface: *const c_char,
    version: u32,
) {
    // SAFETY: `interface` is a NUL-terminated string from libwayland.
    let interface = unsafe { CStr::from_ptr(interface) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: `data` points to `Conn::registry_data`, mutated sequentially on our private queue.
    unsafe {
        (*data.cast::<RegistryData>())
            .globals
            .push((name, interface, version))
    };
}
unsafe extern "C" fn ignore_u(_: Data, _: *mut Proxy, _: u32) {}
unsafe extern "C" fn ignore_uuu(_: Data, _: *mut Proxy, _: u32, _: u32, _: u32) {}
unsafe extern "C" fn ignore_array(_: Data, _: *mut Proxy, _: *mut WlArray) {}
unsafe extern "C" fn cm_intent(data: Data, _: *mut Proxy, value: u32) {
    ColorSupport::add(
        unsafe { &mut (*data.cast::<CmData>()).support.intents },
        value,
    );
}
unsafe extern "C" fn cm_feature(data: Data, _: *mut Proxy, value: u32) {
    ColorSupport::add(
        unsafe { &mut (*data.cast::<CmData>()).support.features },
        value,
    );
}
unsafe extern "C" fn cm_tf(data: Data, _: *mut Proxy, value: u32) {
    ColorSupport::add(unsafe { &mut (*data.cast::<CmData>()).support.tfs }, value);
}
unsafe extern "C" fn cm_primaries(data: Data, _: *mut Proxy, value: u32) {
    ColorSupport::add(
        unsafe { &mut (*data.cast::<CmData>()).support.primaries },
        value,
    );
}
unsafe extern "C" fn cm_done(data: Data, _: *mut Proxy) {
    unsafe { (*data.cast::<CmData>()).done = true };
}
unsafe extern "C" fn preferred_changed(data: Data, _: *mut Proxy, _identity: u32) {
    unsafe { (*data.cast::<ChangedData>()).changed = true };
}
unsafe extern "C" fn image_failed(data: Data, _: *mut Proxy, cause: u32, message: *const c_char) {
    let message = if message.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(message) }
            .to_string_lossy()
            .into_owned()
    };
    unsafe {
        (*data.cast::<ImageData>()).state = Some(Err(format!(
            "the compositor refused the description (cause {cause}: {message})"
        )))
    };
}
unsafe extern "C" fn image_ready(data: Data, _: *mut Proxy, _identity: u32) {
    unsafe { (*data.cast::<ImageData>()).state = Some(Ok(())) };
}
fn info<'a>(data: Data) -> &'a mut InfoData {
    // SAFETY: as for every listener.
    unsafe { &mut *data.cast::<InfoData>() }
}
unsafe extern "C" fn info_done(data: Data, _: *mut Proxy) {
    info(data).done = true;
}
unsafe extern "C" fn info_icc(data: Data, _: *mut Proxy, fd: i32, _size: u32) {
    info(data).info.icc = true;
    // SAFETY: the event hands us the descriptor.
    unsafe { libc::close(fd) };
}
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn info_primaries(
    data: Data,
    _: *mut Proxy,
    rx: i32,
    ry: i32,
    gx: i32,
    gy: i32,
    bx: i32,
    by: i32,
    wx: i32,
    wy: i32,
) {
    info(data).info.primaries = Some([rx, ry, gx, gy, bx, by, wx, wy]);
}
unsafe extern "C" fn info_primaries_named(data: Data, _: *mut Proxy, value: u32) {
    info(data).info.primaries_named = Some(value);
}
unsafe extern "C" fn info_tf_power(data: Data, _: *mut Proxy, value: u32) {
    info(data).info.tf_power = Some(value);
}
unsafe extern "C" fn info_tf_named(data: Data, _: *mut Proxy, value: u32) {
    info(data).info.tf_named = Some(value);
}
unsafe extern "C" fn info_luminances(
    data: Data,
    _: *mut Proxy,
    min: u32,
    max: u32,
    reference: u32,
) {
    info(data).info.luminances = Some((min, max, reference));
}
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn info_target_primaries(
    _: Data,
    _: *mut Proxy,
    _: i32,
    _: i32,
    _: i32,
    _: i32,
    _: i32,
    _: i32,
    _: i32,
    _: i32,
) {
}
unsafe extern "C" fn info_target_luminance(data: Data, _: *mut Proxy, min: u32, max: u32) {
    info(data).info.target_luminance = Some((min, max));
}
unsafe extern "C" fn info_target_max_cll(data: Data, _: *mut Proxy, value: u32) {
    info(data).info.target_max_cll = Some(value);
}
fn dmabuf<'a>(data: Data) -> &'a mut DmabufData {
    // SAFETY: as for every listener.
    unsafe { &mut *data.cast::<DmabufData>() }
}
unsafe extern "C" fn feedback_done(data: Data, _: *mut Proxy) {
    let data = dmabuf(data);
    let tranches = std::mem::take(&mut data.tranches);
    data.log.add(&tranches);
    data.dirty = true;
}
unsafe extern "C" fn feedback_format_table(data: Data, _: *mut Proxy, fd: i32, size: u32) {
    let data = dmabuf(data);
    data.table.clear();
    let size = size as usize;
    if size > 0 {
        // SAFETY: the compositor's table, read only, unmapped before the descriptor closes;
        // 16 bytes per entry: format (u32), padding, modifier (u64).
        unsafe {
            let map = libc::mmap(null_mut(), size, libc::PROT_READ, libc::MAP_PRIVATE, fd, 0);
            if map != libc::MAP_FAILED {
                let bytes = std::slice::from_raw_parts(map.cast::<u8>(), size);
                data.table = bytes
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(|entry| {
                        (
                            u32::from_ne_bytes(entry[..4].try_into().unwrap()),
                            u64::from_ne_bytes(entry[8..].try_into().unwrap()),
                        )
                    })
                    .collect();
                libc::munmap(map, size);
            }
        }
    }
    // SAFETY: the event hands us the descriptor.
    unsafe { libc::close(fd) };
}
unsafe extern "C" fn feedback_tranche_done(data: Data, _: *mut Proxy) {
    let data = dmabuf(data);
    let formats = data
        .indices
        .drain(..)
        .filter_map(|index| data.table.get(usize::from(index)).copied())
        .collect();
    data.tranches
        .push((data.flags & TRANCHE_SCANOUT != 0, formats));
    data.flags = 0;
}
unsafe extern "C" fn feedback_tranche_formats(data: Data, _: *mut Proxy, array: *mut WlArray) {
    // SAFETY: libwayland's array of u16 indices, valid during the call.
    let indices = unsafe {
        let array = &*array;
        if array.data.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(array.data.cast::<u16>(), array.size / 2)
        }
    };
    dmabuf(data).indices.extend_from_slice(indices);
}
unsafe extern "C" fn feedback_tranche_flags(data: Data, _: *mut Proxy, flags: u32) {
    dmabuf(data).flags = flags;
}

static REGISTRY_LISTENER: RegistryListener = RegistryListener {
    global: registry_global,
    global_remove: ignore_u,
};
pub(super) static CM_LISTENER: CmListener = CmListener {
    intent: cm_intent,
    feature: cm_feature,
    tf: cm_tf,
    primaries: cm_primaries,
    done: cm_done,
};
static CHANGED_LISTENER: ChangedListener = ChangedListener {
    changed: preferred_changed,
};
pub(super) static IMAGE_LISTENER: ImageListener = ImageListener {
    failed: image_failed,
    ready: image_ready,
};
pub(super) static INFO_LISTENER: InfoListener = InfoListener {
    done: info_done,
    icc_file: info_icc,
    primaries: info_primaries,
    primaries_named: info_primaries_named,
    tf_power: info_tf_power,
    tf_named: info_tf_named,
    luminances: info_luminances,
    target_primaries: info_target_primaries,
    target_luminance: info_target_luminance,
    target_max_cll: info_target_max_cll,
    target_max_fall: ignore_u,
};
pub(super) static DMABUF_LISTENER: DmabufListener = DmabufListener {
    format: ignore_u,
    modifier: ignore_uuu,
};
pub(super) static DMABUF_FEEDBACK_LISTENER: DmabufFeedbackListener = DmabufFeedbackListener {
    done: feedback_done,
    format_table: feedback_format_table,
    main_device: ignore_array,
    tranche_done: feedback_tranche_done,
    tranche_target_device: ignore_array,
    tranche_formats: feedback_tranche_formats,
    tranche_flags: feedback_tranche_flags,
};

/// SDL's Wayland connection with a private event queue (as `wl_presentation::Feedback` has):
/// SDL's event thread never dispatches what is made here. Dropped after what it made.
pub(super) struct Conn {
    pub(super) api: Box<Api>,
    display: *mut c_void,
    pub(super) surface: *mut Proxy,
    queue: *mut Queue,
    registry: *mut Proxy,
    registry_data: *mut RegistryData,
    registry_sync: Option<SyncFence>,
}

impl Conn {
    /// Opens a private Wayland queue and sends `wl_display.get_registry` + `wl_display.sync`
    /// asynchronously without blocking on a round trip.
    pub(super) fn begin(window: *mut SDL_Window) -> Result<Self, String> {
        // SAFETY: a live window; the pointers are SDL's own Wayland objects.
        let (display, surface) = unsafe {
            let props = SDL_GetWindowProperties(window);
            (
                SDL_GetPointerProperty(props, SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER, null_mut()),
                SDL_GetPointerProperty(props, SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER, null_mut()),
            )
        };
        if display.is_null() || surface.is_null() {
            return Err("the window is not a Wayland one".into());
        }
        Self::begin_with_api(Api::load()?, display, surface)
    }

    pub(super) fn begin_with_api(
        api: Api,
        display: *mut c_void,
        surface: *mut Proxy,
    ) -> Result<Self, String> {
        let api = Box::new(api);
        // SAFETY: live display; every object made here belongs to the private queue, and any
        // early return after constructing `Conn` tears down via `Conn::drop`.
        unsafe {
            let queue = (api.create_queue)(display);
            if queue.is_null() {
                return Err("no Wayland event queue".into());
            }
            let registry_data = Box::into_raw(Box::new(RegistryData {
                globals: Vec::new(),
            }));
            let mut conn = Conn {
                api,
                display,
                surface,
                queue,
                registry: null_mut(),
                registry_data,
                registry_sync: None,
            };
            let wrapper = (conn.api.create_wrapper)(display);
            if wrapper.is_null() {
                return Err("no Wayland display wrapper".into());
            }
            (conn.api.set_queue)(wrapper, queue);
            let version = (conn.api.get_version)(wrapper);
            conn.registry = (conn.api.marshal_flags)(
                wrapper,
                DISPLAY_GET_REGISTRY,
                conn.api.registry_interface,
                version,
                0,
                null_mut::<c_void>(),
            );
            (conn.api.wrapper_destroy)(wrapper);
            if conn.registry.is_null() {
                return Err("no Wayland registry".into());
            }
            conn.listen(conn.registry, &REGISTRY_LISTENER, conn.registry_data.cast());
            conn.registry_sync = SyncFence::issue(&conn.api, display, queue);
            if conn.registry_sync.is_none() {
                return Err("no Wayland sync callback".into());
            }
            conn.flush();
            Ok(conn)
        }
    }

    pub(super) fn registry_ready(&mut self) -> bool {
        let Some(sync) = &self.registry_sync else {
            return true;
        };
        if !sync.is_done() {
            return false;
        }
        if let Some(sync) = self.registry_sync.take() {
            // SAFETY: `sync` was issued on `self.api`.
            unsafe { sync.destroy(&self.api) };
        }
        true
    }

    pub(super) fn open(window: *mut SDL_Window) -> Result<Self, String> {
        let mut conn = Self::begin(window)?;
        while !conn.registry_ready() {
            if !conn.roundtrip() {
                return Err("the Wayland registry round trip failed".into());
            }
        }
        Ok(conn)
    }

    pub(super) fn globals(&self) -> &[(u32, String, u32)] {
        // SAFETY: `self.registry_data` stays heap-pinned until `Conn::drop` after `registry`
        // and `queue` teardown; no dispatch runs concurrently with `globals()`.
        unsafe { &(*self.registry_data).globals }
    }

    /// Binds the global `interface` names at its version, at most `max_version`.
    ///
    /// # Safety
    /// `self.registry` must be live and `interface` a valid Wayland interface descriptor.
    pub(super) unsafe fn bind(
        &self,
        interface: &'static Interface,
        max_version: u32,
    ) -> Option<*mut Proxy> {
        // SAFETY: a static NUL-terminated name.
        let wanted = unsafe { CStr::from_ptr(interface.name) }.to_str().ok()?;
        let &(name, _, version) = self.globals().iter().find(|(_, have, _)| have == wanted)?;
        let version = version.min(max_version);
        // SAFETY: our live registry; wl_registry.bind's "usun".
        let bound = unsafe {
            (self.api.marshal_flags)(
                self.registry,
                REGISTRY_BIND,
                interface,
                version,
                0,
                name,
                interface.name,
                version,
                null_mut::<c_void>(),
            )
        };
        (!bound.is_null()).then_some(bound)
    }

    /// # Safety
    /// `proxy` must be live and `listener`/`data` valid for its interface and lifetime.
    pub(super) unsafe fn listen<L>(
        &self,
        proxy: *mut Proxy,
        listener: &'static L,
        data: *mut c_void,
    ) {
        // SAFETY: a live proxy of ours and the listener table of its interface.
        unsafe { (self.api.add_listener)(proxy, (listener as *const L).cast(), data) };
    }

    pub(super) fn version(&self, proxy: *mut Proxy) -> u32 {
        // SAFETY: a live proxy of ours.
        unsafe { (self.api.get_version)(proxy) }
    }

    pub(super) fn roundtrip(&self) -> bool {
        // SAFETY: SDL's live display and our queue.
        unsafe { (self.api.roundtrip_queue)(self.display, self.queue) >= 0 }
    }

    /// Reads what arrived without blocking and dispatches our queue.
    pub(super) fn pump(&self) {
        // SAFETY: SDL's live display and our queue; the read protocol shared with SDL's thread.
        unsafe {
            if (self.api.prepare_read_queue)(self.display, self.queue) == 0 {
                (self.api.flush)(self.display);
                let mut fd = libc::pollfd {
                    fd: (self.api.get_fd)(self.display),
                    events: libc::POLLIN,
                    revents: 0,
                };
                if libc::poll(&mut fd, 1, 0) > 0 && fd.revents & libc::POLLIN != 0 {
                    (self.api.read_events)(self.display);
                } else {
                    (self.api.cancel_read)(self.display);
                }
            }
            (self.api.dispatch_queue_pending)(self.display, self.queue);
        }
    }

    pub(super) fn flush(&self) {
        // SAFETY: SDL's live display.
        unsafe { (self.api.flush)(self.display) };
    }

    /// Sends `proxy`'s destructor request `opcode` (0 for all of these protocols); null is none.
    pub(super) fn destroy(&self, proxy: *mut Proxy, opcode: u32) {
        if !proxy.is_null() {
            // SAFETY: a live proxy of ours, destroyed once.
            unsafe {
                (self.api.marshal_flags)(
                    proxy,
                    opcode,
                    null(),
                    (self.api.get_version)(proxy),
                    MARSHAL_FLAG_DESTROY,
                )
            };
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // SAFETY: our own objects, destroyed once, after those made from them;
        // `registry_data` is reclaimed strictly after `registry` and `queue` teardown.
        unsafe {
            if let Some(sync) = self.registry_sync.take() {
                sync.destroy(&self.api);
            }
            if !self.registry.is_null() {
                (self.api.destroy)(self.registry);
            }
            (self.api.flush)(self.display);
            (self.api.queue_destroy)(self.queue);
            drop(Box::from_raw(self.registry_data));
        }
    }
}

/// A proxy with its listener's heap-pinned state.
pub(super) struct Object<T> {
    pub(super) proxy: *mut Proxy,
    data: *mut T,
}

impl<T: Default> Object<T> {
    /// # Safety
    /// `proxy` must be null or live on `conn` and match `listener`'s interface; the owner must
    /// destroy `proxy` before dropping `Object`.
    pub(super) unsafe fn new<L>(
        conn: &Conn,
        proxy: *mut Proxy,
        listener: &'static L,
    ) -> Option<Self> {
        if proxy.is_null() {
            return None;
        }
        let data = Box::into_raw(Box::<T>::default());
        // SAFETY: `data` stays heap-pinned until `Object::drop` after `proxy` is destroyed.
        unsafe { conn.listen(proxy, listener, data.cast()) };
        Some(Self { proxy, data })
    }

    pub(super) fn data(&self) -> *mut T {
        self.data
    }
}

impl<T> Drop for Object<T> {
    fn drop(&mut self) {
        // SAFETY: `self.data` was allocated with `Box::into_raw` in `Object::new` and every
        // owner destroys `self.proxy` before dropping `Object`.
        unsafe { drop(Box::from_raw(self.data)) };
    }
}

/// wp_color_manager_v1 at version 1, with what it supports.
///
/// # Safety
/// `conn` must hold a live Wayland display and registry.
pub(super) unsafe fn manager(conn: &Conn) -> Result<Object<CmData>, String> {
    let proxy =
        unsafe { conn.bind(&CM_IF.0, 1) }.ok_or("the compositor offers no wp_color_manager_v1")?;
    let manager = unsafe { Object::<CmData>::new(conn, proxy, &CM_LISTENER) }
        .ok_or("wp_color_manager_v1 could not be bound")?;
    let data = manager.data();
    // SAFETY: `data` stays heap-pinned until `manager` drops after proxy destruction, read between dispatches.
    if !conn.roundtrip() || !unsafe { (*data).done } {
        conn.destroy(manager.proxy, CM_DESTROY);
        return Err("wp_color_manager_v1 told nothing it supports".into());
    }
    Ok(manager)
}

/// # Safety
/// `conn` and `manager` must be live Wayland objects on the same queue.
pub(super) unsafe fn color_feedback(
    conn: &Conn,
    manager: &Object<CmData>,
) -> Result<Object<ChangedData>, String> {
    // SAFETY: a live manager; get_surface_feedback's "no" with SDL's surface.
    let proxy = unsafe {
        (conn.api.marshal_flags)(
            manager.proxy,
            CM_GET_SURFACE_FEEDBACK,
            &CM_FEEDBACK_IF.0,
            conn.version(manager.proxy),
            0,
            null_mut::<c_void>(),
            conn.surface,
        )
    };
    unsafe { Object::new(conn, proxy, &CHANGED_LISTENER) }
        .ok_or_else(|| "no colour surface feedback".into())
}

/// Asks for a PQ BT.2020 description with `params`' luminances; its ready or failed comes later.
///
/// # Safety
/// `conn` and `manager` must be live, with features checked by `hdr_label`.
pub(super) unsafe fn create_pq(
    conn: &Conn,
    manager: &Object<CmData>,
    params: PqParams,
) -> Result<Object<ImageData>, String> {
    let version = conn.version(manager.proxy);
    // SAFETY: a live manager whose features `hdr_label` checked; each request's signature.
    unsafe {
        let creator = (conn.api.marshal_flags)(
            manager.proxy,
            CM_CREATE_PARAMETRIC_CREATOR,
            &PARAMS_IF.0,
            version,
            0,
            null_mut::<c_void>(),
        );
        if creator.is_null() {
            return Err("no parametric creator".into());
        }
        (conn.api.marshal_flags)(
            creator,
            PARAMS_SET_TF_NAMED,
            null(),
            version,
            0,
            TF_ST2084_PQ,
        );
        (conn.api.marshal_flags)(
            creator,
            PARAMS_SET_PRIMARIES_NAMED,
            null(),
            version,
            0,
            PRIMARIES_BT2020,
        );
        (conn.api.marshal_flags)(
            creator,
            PARAMS_SET_LUMINANCES,
            null(),
            version,
            0,
            params.min_lum,
            params.max_lum,
            params.reference,
        );
        if params.max_cll > 0 {
            (conn.api.marshal_flags)(
                creator,
                PARAMS_SET_MAX_CLL,
                null(),
                version,
                0,
                params.max_cll,
            );
        }
        // create is the creator's destructor.
        let proxy = (conn.api.marshal_flags)(
            creator,
            PARAMS_CREATE,
            &IMAGE_IF.0,
            version,
            MARSHAL_FLAG_DESTROY,
            null_mut::<c_void>(),
        );
        Object::new(conn, proxy, &IMAGE_LISTENER).ok_or_else(|| "no image description".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::wl_presentation::wayland::{Feedback, MarshalFlags};

    #[test]
    fn conn_and_object_listeners_survive_moves_across_dispatches_and_early_drop() {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Clone, Copy)]
        struct ListenerPtrs(*const c_void, *mut c_void);
        // SAFETY: `StubWorld` is guarded by a mutex and used only by this single-thread test.
        unsafe impl Send for ListenerPtrs {}

        #[derive(Default)]
        struct StubWorld {
            next_id: usize,
            fail_at: Option<&'static str>,
            listeners: HashMap<usize, ListenerPtrs>,
            destroyed_proxies: Vec<usize>,
            queue_destroys: usize,
            destroyed_before_queue: usize,
        }

        static WORLD: Mutex<Option<StubWorld>> = Mutex::new(None);
        static REGISTRY_IF: Shared<Interface> = Shared(interface(c"wl_registry", 1, &[], &[]));
        static DUMMY_DISPLAY: AtomicUsize = AtomicUsize::new(0xD150);
        static DUMMY_SURFACE: AtomicUsize = AtomicUsize::new(0x50F0);

        fn with_world<R>(f: impl FnOnce(&mut StubWorld) -> R) -> R {
            let mut guard = WORLD.lock().unwrap_or_else(|e| e.into_inner());
            f(guard.get_or_insert_with(StubWorld::default))
        }

        unsafe extern "C" fn stub_create_queue(_: *mut c_void) -> *mut Queue {
            with_world(|w| {
                if w.fail_at == Some("queue") {
                    return null_mut();
                }
                std::ptr::without_provenance_mut(0x2100)
            })
        }
        unsafe extern "C" fn stub_queue_destroy(queue: *mut Queue) {
            assert_eq!(queue as usize, 0x2100);
            with_world(|w| {
                w.queue_destroys += 1;
                w.destroyed_before_queue = w.destroyed_proxies.len();
            });
        }
        unsafe extern "C" fn stub_create_wrapper(_: *mut c_void) -> *mut c_void {
            with_world(|w| {
                if w.fail_at == Some("wrapper") {
                    return null_mut();
                }
                std::ptr::without_provenance_mut(0x3100)
            })
        }
        unsafe extern "C" fn stub_get_version(_: *mut Proxy) -> u32 {
            1
        }
        unsafe extern "C" fn stub_marshal(
            proxy: *mut Proxy,
            _opcode: u32,
            interface: *const Interface,
            _version: u32,
            flags: u32,
        ) -> *mut Proxy {
            if flags & MARSHAL_FLAG_DESTROY != 0 {
                with_world(|w| w.destroyed_proxies.push(proxy as usize));
                return null_mut();
            }
            let iface = if interface.is_null() {
                ""
            } else {
                unsafe { CStr::from_ptr((*interface).name) }
                    .to_str()
                    .unwrap_or("")
            };
            with_world(|w| {
                if (iface == "wl_registry" && w.fail_at == Some("registry"))
                    || (iface == "wl_callback" && w.fail_at == Some("sync"))
                {
                    return null_mut();
                }
                w.next_id += 1;
                std::ptr::without_provenance_mut(w.next_id)
            })
        }
        unsafe extern "C" fn stub_add_listener(
            proxy: *mut Proxy,
            listener: *const c_void,
            data: *mut c_void,
        ) -> c_int {
            with_world(|w| {
                w.listeners
                    .insert(proxy as usize, ListenerPtrs(listener, data));
            });
            0
        }
        unsafe extern "C" fn stub_destroy(proxy: *mut Proxy) {
            with_world(|w| w.destroyed_proxies.push(proxy as usize));
        }

        let make_api = || {
            let mut api = Feedback::test_stub_api();
            api.create_queue = stub_create_queue;
            api.queue_destroy = stub_queue_destroy;
            api.create_wrapper = stub_create_wrapper;
            api.get_version = stub_get_version;
            api.marshal_flags = unsafe {
                std::mem::transmute::<
                    unsafe extern "C" fn(*mut Proxy, u32, *const Interface, u32, u32) -> *mut Proxy,
                    MarshalFlags,
                >(stub_marshal)
            };
            api.add_listener = stub_add_listener;
            api.destroy = stub_destroy;
            api.registry_interface = &raw const REGISTRY_IF.0;
            api
        };

        let display = (&raw const DUMMY_DISPLAY).cast_mut().cast();
        let surface = (&raw const DUMMY_SURFACE).cast_mut().cast();

        // 1. Early-return Drop safety across all fallible steps in `Conn::begin_with_api`.
        for (stage, expect_queue_destroy) in
            [("queue", 0), ("wrapper", 1), ("registry", 1), ("sync", 1)]
        {
            *WORLD.lock().unwrap_or_else(|e| e.into_inner()) = Some(StubWorld {
                fail_at: Some(stage),
                ..Default::default()
            });
            assert!(Conn::begin_with_api(make_api(), display, surface).is_err());
            assert_eq!(
                with_world(|w| w.queue_destroys),
                expect_queue_destroy,
                "stage {stage}"
            );
        }

        // 2. Move `Conn` & `Object<T>` by value before and between dispatches.
        *WORLD.lock().unwrap_or_else(|e| e.into_inner()) = Some(StubWorld::default());
        let conn =
            Conn::begin_with_api(make_api(), display, surface).expect("Conn::begin_with_api");
        let conn = Vec::from([conn]).pop().expect("moved Conn");

        // `registry` is proxy #1, `sync` is proxy #2.
        let reg_ptrs = with_world(|w| w.listeners[&1]);
        let global_fn = unsafe { (*reg_ptrs.0.cast::<RegistryListener>()).global };
        unsafe {
            global_fn(
                reg_ptrs.1,
                std::ptr::without_provenance_mut(1),
                10,
                c"wp_color_manager_v1".as_ptr(),
                1,
            );
        }
        assert_eq!(conn.globals().len(), 1);
        assert_eq!(conn.globals()[0].1, "wp_color_manager_v1");

        // Subsequent dispatch after `conn.globals()` must still hold a valid `*mut RegistryData`.
        unsafe {
            global_fn(
                reg_ptrs.1,
                std::ptr::without_provenance_mut(1),
                11,
                c"zwp_linux_dmabuf_v1".as_ptr(),
                4,
            );
        }
        assert_eq!(conn.globals().len(), 2);

        // Bind `Object<CmData>` (#3) and `Object<DmabufData>` (#4), moving both across containers.
        let cm_proxy = unsafe { conn.bind(&CM_IF.0, 1) }.expect("bind cm");
        let cm = unsafe { Object::<CmData>::new(&conn, cm_proxy, &CM_LISTENER) }.expect("cm obj");
        let mut cm_slot = Some(cm);
        let cm = cm_slot.take().expect("moved Object<CmData>");

        let cm_ptrs = with_world(|w| w.listeners[&3]);
        let cm_table = unsafe { &*cm_ptrs.0.cast::<CmListener>() };
        unsafe {
            (cm_table.tf)(cm_ptrs.1, cm_proxy, TF_ST2084_PQ);
            (cm_table.done)(cm_ptrs.1, cm_proxy);
        }
        assert!(unsafe { (*cm.data()).done });

        let dmabuf_proxy: *mut Proxy = std::ptr::without_provenance_mut(4);
        let dmabuf =
            unsafe { Object::<DmabufData>::new(&conn, dmabuf_proxy, &DMABUF_FEEDBACK_LISTENER) }
                .expect("dmabuf obj");
        let dmabuf = Vec::from([dmabuf]).pop().expect("moved Object<DmabufData>");
        let dmabuf_ptrs = with_world(|w| w.listeners[&(dmabuf.proxy as usize)]);
        let dmabuf_table = unsafe { &*dmabuf_ptrs.0.cast::<DmabufFeedbackListener>() };
        unsafe {
            (dmabuf_table.tranche_flags)(dmabuf_ptrs.1, dmabuf.proxy, TRANCHE_SCANOUT);
            (dmabuf_table.done)(dmabuf_ptrs.1, dmabuf.proxy);
        }

        // Emulate `Probe::sync` reading/clearing fields between dispatches, then dispatch again.
        unsafe {
            assert!((*dmabuf.data()).dirty);
            (*dmabuf.data()).dirty = false;
            assert_eq!((*dmabuf.data()).log.feedbacks, 1);
            (dmabuf_table.done)(dmabuf_ptrs.1, dmabuf.proxy);
            assert!((*dmabuf.data()).dirty);
            assert_eq!((*dmabuf.data()).log.feedbacks, 2);
        }

        // Null proxy produces `None` without leaking.
        assert!(
            unsafe { Object::<ChangedData>::new(&conn, null_mut(), &CHANGED_LISTENER) }.is_none()
        );

        // Destroy proxies before dropping `Object`s and `Conn`.
        conn.destroy(cm.proxy, CM_DESTROY);
        drop(cm);
        conn.destroy(dmabuf.proxy, DMABUF_FEEDBACK_DESTROY);
        drop(dmabuf);
        drop(conn);

        let _ = DUMMY_SURFACE.load(Ordering::Relaxed);
        with_world(|w| {
            assert_eq!(w.queue_destroys, 1);
            assert_eq!(w.destroyed_before_queue, w.destroyed_proxies.len());
            for id in [1usize, 2, 3, 4] {
                assert!(
                    w.destroyed_proxies.contains(&id),
                    "proxy {id} was not destroyed"
                );
            }
        });
    }
}
