//! Endpoint change notifications for the audio route upkeep: an
//! `IMMNotificationClient` that only wakes the upkeep thread, so a default
//! device change or a vanished sink is handled at once instead of at the next
//! one-second poll. The poll stays as the safety net.
//!
//! The callbacks run on a Windows audio service thread. They never call back
//! into WASAPI (Microsoft forbids registering, unregistering or waiting on
//! audio work from inside them) and never touch the audio hot path: they only
//! run the wake closure, which in the host unparks the upkeep thread. A
//! diagnostic listener may also classify the event before it returns.

use anyhow::{Context, Result};
use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{Foundation::PROPERTYKEY, Media::Audio::*},
    core::{PCWSTR, implement},
};

/// The upkeep's safety-net poll: it still runs this often with no event.
pub const POLL: Duration = Duration::from_secs(1);
/// The shortest gap between two upkeep rounds, so a burst of property
/// notifications cannot keep the upkeep asking Windows in a tight loop.
pub const MIN_GAP: Duration = Duration::from_millis(100);

/// What the upkeep runs when an endpoint changes.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// Only local diagnostics can inspect a borrowed notification. Ordinary
/// listeners never read the endpoint string or the property key.
type PropertyCallback = dyn Fn(PCWSTR, &PROPERTYKEY) + Send + Sync;
pub struct PropertyWake(Box<PropertyCallback>);

impl PropertyWake {
    pub(super) fn observe(callback: impl Fn(PCWSTR, &PROPERTYKEY) + Send + Sync + 'static) -> Self {
        Self(Box::new(callback))
    }
}

impl From<Wake> for PropertyWake {
    fn from(wake: Wake) -> Self {
        Self::observe(move |_, _| wake())
    }
}

/// Where a listener registers: the device enumerator, or a fake in tests.
pub trait EndpointEvents {
    fn register(&self, client: &IMMNotificationClient) -> Result<()>;
    fn unregister(&self, client: &IMMNotificationClient) -> Result<()>;
}

impl EndpointEvents for IMMDeviceEnumerator {
    fn register(&self, client: &IMMNotificationClient) -> Result<()> {
        // SAFETY: `client` is a live COM interface; the enumerator AddRefs it.
        unsafe { self.RegisterEndpointNotificationCallback(client) }
            .context("RegisterEndpointNotificationCallback")
    }
    fn unregister(&self, client: &IMMNotificationClient) -> Result<()> {
        // SAFETY: `client` is the live interface registered above.
        unsafe { self.UnregisterEndpointNotificationCallback(client) }
            .context("UnregisterEndpointNotificationCallback")
    }
}

/// Which `IMMNotificationClient` callbacks wake a registered [`EndpointWatch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyFilter {
    /// Wake on every endpoint callback, including `OnPropertyValueChanged` and
    /// `OnDeviceRemoved` (used by live stream upkeep).
    All,
    /// Wake only on endpoint arrival (`OnDeviceAdded`), device state change
    /// (`OnDeviceStateChanged`), or default-device change
    /// (`OnDefaultDeviceChanged`). Ignores `OnPropertyValueChanged` bursts
    /// triggered by format or volume tweaks (used by `PendingRestoreWatch`).
    EndpointChanges,
}

#[implement(IMMNotificationClient)]
struct Listener {
    wake: Wake,
    default_wake: Option<Wake>,
    property_wake: Option<PropertyWake>,
    filter: NotifyFilter,
}

impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        (self.wake)();
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        (self.wake)();
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        if self.filter == NotifyFilter::All {
            (self.wake)();
        }
        Ok(())
    }
    fn OnDefaultDeviceChanged(
        &self,
        _: EDataFlow,
        _: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        if let Some(default_wake) = &self.default_wake {
            (default_wake)();
        } else {
            (self.wake)();
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, id: &PCWSTR, key: &PROPERTYKEY) -> windows::core::Result<()> {
        if let Some(property_wake) = &self.property_wake {
            (property_wake.0)(*id, key);
        } else if self.filter == NotifyFilter::All {
            (self.wake)();
        }
        Ok(())
    }
}

/// A registered listener. Dropping it unregisters the listener and releases
/// every reference this side holds, so its lifetime is the owner's (the
/// stream's audio route upkeep).
pub struct EndpointWatch {
    source: Box<dyn EndpointEvents>,
    client: IMMNotificationClient,
}

impl EndpointWatch {
    /// Register with the Windows device enumerator; the caller's thread has
    /// COM initialized. Wakes on all `IMMNotificationClient` callbacks.
    pub fn new(wake: Wake) -> Result<Self> {
        Self::new_filtered(wake, NotifyFilter::All)
    }

    /// Register with the Windows device enumerator using `filter`; the caller's
    /// thread has COM initialized.
    pub fn new_filtered(wake: Wake, filter: NotifyFilter) -> Result<Self> {
        Self::register_filtered(Box::new(super::policy::enumerator()?), wake, filter)
    }

    /// Separate fixed causes for a diagnostic that must stop on every
    /// callback, including property changes and removals. No device ID or
    /// property value leaves the device callback.
    pub fn diagnostic(topology: Wake, defaults: Wake, properties: PropertyWake) -> Result<Self> {
        let source = Box::new(super::policy::enumerator()?);
        let client: IMMNotificationClient = Listener {
            wake: topology,
            default_wake: Some(defaults),
            property_wake: Some(properties),
            filter: NotifyFilter::All,
        }
        .into();
        source.register(&client)?;
        Ok(Self { source, client })
    }

    /// Register with the Windows device enumerator for deferred restore retries,
    /// routing endpoint topology events (`OnDeviceAdded`, `OnDeviceStateChanged`)
    /// to `on_topology` and default-device changes (`OnDefaultDeviceChanged`) to
    /// `on_default` while ignoring removals and property-value bursts.
    pub fn new_restore_watch(on_topology: Wake, on_default: Wake) -> Result<Self> {
        Self::register_restore_watch(
            Box::new(super::policy::enumerator()?),
            on_topology,
            on_default,
        )
    }

    /// Register with `source`; on failure nothing stays registered.
    pub fn register(source: Box<dyn EndpointEvents>, wake: Wake) -> Result<Self> {
        Self::register_filtered(source, wake, NotifyFilter::All)
    }

    /// Register with `source` using `filter`; on failure nothing stays registered.
    pub fn register_filtered(
        source: Box<dyn EndpointEvents>,
        wake: Wake,
        filter: NotifyFilter,
    ) -> Result<Self> {
        let client: IMMNotificationClient = Listener {
            wake,
            default_wake: None,
            property_wake: None,
            filter,
        }
        .into();
        source.register(&client)?;
        Ok(Self { source, client })
    }

    /// Register with `source` using separate topology and default-change wakes.
    pub fn register_restore_watch(
        source: Box<dyn EndpointEvents>,
        on_topology: Wake,
        on_default: Wake,
    ) -> Result<Self> {
        let client: IMMNotificationClient = Listener {
            wake: on_topology,
            default_wake: Some(on_default),
            property_wake: None,
            filter: NotifyFilter::EndpointChanges,
        }
        .into();
        source.register(&client)?;
        Ok(Self { source, client })
    }
}

impl Drop for EndpointWatch {
    fn drop(&mut self) {
        if let Err(error) = self.source.unregister(&self.client) {
            tracing::warn!("audio endpoint notifications not unregistered: {error:#}");
        }
    }
}

/// Wait for the next upkeep round: until a wake unparks this thread or
/// [`POLL`] passes, then at least [`MIN_GAP`] after `last_round`. A wake
/// during the gap is kept by the park token and runs one more round after it.
pub fn park_until_round(last_round: Instant) {
    thread::park_timeout(POLL);
    let since = last_round.elapsed();
    if since < MIN_GAP {
        thread::sleep(MIN_GAP - since);
    }
}

#[cfg(test)]
mod tests;
