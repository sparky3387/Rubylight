//! A private game worker keeps this registration across capture restarts.
//! A HID arrival or removal invalidates the original inventory even if
//! Windows restores the same device list before the worker polls again.

use super::{Exposure, Snapshot, sample, stable};
use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use windows::Win32::Devices::{
    DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0_0,
        CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CM_Register_Notification,
        CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
    },
    HumanInterfaceDevice::GUID_DEVINTERFACE_HID,
};

/// Negative evidence only. A quiet watch cannot establish a private input
/// route, cover every XInput implementation or authorize controller input.
pub struct ControllerWatch {
    listener: Listener,
    baseline: Snapshot,
}

impl ControllerWatch {
    pub fn acquire() -> Result<Self, Exposure> {
        let listener = Listener::register()?;
        let baseline = stable(sample, sample)?;
        let exposure = baseline.exposure();
        if exposure.blocks_launch() {
            return Err(exposure);
        }
        let watch = Self { listener, baseline };
        if !watch.unchanged() {
            return Err(Exposure::Changed);
        }
        Ok(watch)
    }

    /// Cheap enough to check on either side of every packet and picture.
    pub fn unchanged(&self) -> bool {
        !self.listener.changed.load(Ordering::Acquire)
    }

    /// Re-enumerate only at launch, selection and capture boundaries.
    pub fn recheck(&self) -> Result<(), Exposure> {
        verify(&self.listener.changed, &self.baseline, || {
            stable(sample, sample)
        })
    }
}

fn verify(
    changed: &AtomicBool,
    baseline: &Snapshot,
    read: impl FnOnce() -> Result<Snapshot, Exposure>,
) -> Result<(), Exposure> {
    if changed.load(Ordering::Acquire) {
        return Err(Exposure::Changed);
    }
    let refusal = match read() {
        Ok(now) if &now == baseline && !changed.load(Ordering::Acquire) => return Ok(()),
        Ok(_) => Exposure::Changed,
        Err(reason) => reason,
    };
    changed.store(true, Ordering::Release);
    Err(refusal)
}

struct Listener {
    handle: HCMNOTIFICATION,
    changed: Arc<AtomicBool>,
}

impl Listener {
    fn register() -> Result<Self, Exposure> {
        let mut filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        filter.u.DeviceInterface = CM_NOTIFY_FILTER_0_0 {
            ClassGuid: GUID_DEVINTERFACE_HID,
        };
        let changed = Arc::new(AtomicBool::new(false));
        let mut handle = HCMNOTIFICATION::default();
        // SAFETY: the sized filter and output handle are valid for the call.
        // The atomic has a stable address until unregister drains callbacks.
        let result = unsafe {
            CM_Register_Notification(
                &filter,
                Some(Arc::as_ptr(&changed).cast()),
                Some(notify),
                &mut handle,
            )
        };
        if result != CR_SUCCESS {
            return Err(Exposure::Unknown);
        }
        if handle.is_invalid() {
            // Registration succeeded but we cannot prove teardown is safe.
            std::mem::forget(changed);
            return Err(Exposure::Unknown);
        }
        Ok(Self { handle, changed })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: only this owner unregisters, outside the callback. Windows
        // waits for in-flight callbacks before successful return. On failure
        // preserve just the callback context for the rest of the worker.
        if unsafe { CM_Unregister_Notification(self.handle) } != CR_SUCCESS {
            std::mem::forget(self.changed.clone());
        }
    }
}

unsafe extern "system" fn notify(
    _: HCMNOTIFICATION,
    context: *const c_void,
    _: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    // SAFETY: Listener supplies a live atomic. Do not query devices, inspect
    // the interface path, block, or unregister in a PnP callback.
    unsafe { &*context.cast::<AtomicBool>() }.store(true, Ordering::Release);
    0
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample_device;
    use super::*;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL, CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL,
    };

    fn signal(flag: &AtomicBool, action: CM_NOTIFY_ACTION) {
        // SAFETY: the live flag outlasts this synchronous callback. The
        // callback ignores the event body and registration handle.
        let result = unsafe {
            notify(
                HCMNOTIFICATION::default(),
                std::ptr::from_ref(flag).cast(),
                action,
                std::ptr::null(),
                0,
            )
        };
        assert_eq!(result, 0);
    }

    #[test]
    fn a_transient_interface_change_during_or_between_samples_is_permanent() {
        for during in [false, true] {
            let changed = AtomicBool::new(false);
            let baseline = sample_device();
            assert_eq!(verify(&changed, &baseline, || Ok(sample_device())), Ok(()));
            let interrupt = || {
                signal(&changed, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL);
                signal(&changed, CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL);
            };
            if !during {
                interrupt();
            }
            assert_eq!(
                verify(&changed, &baseline, || {
                    assert!(during);
                    interrupt();
                    Ok(sample_device())
                }),
                Err(Exposure::Changed)
            );
            assert_eq!(
                verify(&changed, &baseline, || panic!()),
                Err(Exposure::Changed)
            );
        }
    }

    #[test]
    fn replacement_or_missing_inventory_retires_the_original_watch() {
        let mut replacement = sample_device();
        replacement.collections.values_mut().next().unwrap().handle += 1;
        // Equal safety classifications cannot identify the original device.
        assert_eq!(replacement.exposure(), sample_device().exposure());
        for (result, reason) in [
            (Ok(replacement), Exposure::Changed),
            (Err(Exposure::Unknown), Exposure::Unknown),
        ] {
            let changed = AtomicBool::new(false);
            let baseline = sample_device();
            assert_eq!(verify(&changed, &baseline, || result), Err(reason));
            assert_eq!(
                verify(&changed, &baseline, || panic!()),
                Err(Exposure::Changed)
            );
        }
    }

    #[test]
    fn windows_registration_owns_and_releases_only_its_callback_context() {
        let listener = Listener::register().unwrap();
        let changed = Arc::downgrade(&listener.changed);
        signal(&listener.changed, CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL);
        assert!(listener.changed.load(Ordering::Acquire));
        drop(listener);
        assert!(changed.upgrade().is_none());
    }
}
