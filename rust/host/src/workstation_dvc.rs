//! Registry-free DVC entry point embedded in the host. The owner installs
//! its factory in this exact module before handing the path to mstscax.
use std::{ffi::c_void, sync::OnceLock};

type Factory = unsafe extern "system" fn(*const c_void, *mut u32, *mut *mut c_void) -> i32;
static FACTORY: OnceLock<Factory> = OnceLock::new();

#[unsafe(no_mangle)]
extern "system" fn SetWorkstationFactory(factory: Factory) -> bool {
    FACTORY.set(factory).is_ok()
}

#[unsafe(no_mangle)]
unsafe extern "system" fn VirtualChannelGetInstance(
    iid: *const c_void,
    count: *mut u32,
    objects: *mut *mut c_void,
) -> i32 {
    let Some(factory) = FACTORY.get() else {
        return 0x8000_4002u32 as i32;
    };
    // SAFETY: pass the DVC ABI arguments unchanged to the in-process owner.
    unsafe { factory(iid, count, objects) }
}
