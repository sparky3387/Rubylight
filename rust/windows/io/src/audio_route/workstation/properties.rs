//! Read-only evidence for the two listeners on the same playback exercise.
//! One bit per endpoint scope and property category makes duplicate callbacks
//! idempotent. No callback ID, key or property value is retained.

use super::{ADAPTER, CONTAINER, FRIENDLY, PinRefusal, PlaybackCandidate, SilentProperties};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Instant,
};
use windows::{
    Win32::{Foundation::PROPERTYKEY, Media::Audio::*},
    core::{GUID, PCWSTR},
};

// Audio driver INFs call this endpoint volume property PKEY_VolumeAPO_DefaultVol.
// It has no constant in the SDK bindings. Match the exact pair, never the
// entire property set. A callback alone cannot establish a live level change.
const VOLUME_APO_DEFAULT: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9855c4cd_df8c_449c_a181_8191b68bd06c),
    pid: 0,
};

// Every category stays latched, including a startup default-volume callback.
const CATEGORIES: [(&str, &[PROPERTYKEY]); 6] = [
    (
        "format",
        &[PKEY_AudioEngine_DeviceFormat, PKEY_AudioEngine_OEMFormat],
    ),
    (
        "routing",
        &[
            PKEY_AudioEndpoint_Association,
            PKEY_AudioEndpoint_GUID,
            CONTAINER,
        ],
    ),
    ("name", &[FRIENDLY, ADAPTER]),
    ("volume_apo_default", &[VOLUME_APO_DEFAULT]),
    (
        "other",
        &[
            PKEY_AudioEndpoint_Default_VolumeInDb,
            PKEY_AudioEndpoint_Disable_SysFx,
            PKEY_AudioEndpoint_FormFactor,
            PKEY_AudioEndpoint_FullRangeSpeakers,
            PKEY_AudioEndpoint_JackSubType,
            PKEY_AudioEndpoint_PhysicalSpeakers,
            PKEY_AudioEndpoint_Supports_EventDriven_Mode,
            PKEY_AudioEndpoint_ControlPanelPageProvider,
        ],
    ),
    ("unknown", &[]),
];

// A driver may publish PKEY_VolumeAPO_DefaultVol when *any* child app
// starts an audio stream. It is not a change to the endpoint's routing.
// Only accept this exact key after the pin's separate live volume watcher
// is registered. All other property and device notifications stay terminal.
#[derive(Clone, Default)]
pub(super) struct PlaybackProperties(Arc<OnceLock<String>>);

impl PlaybackProperties {
    pub(super) fn bind(&self, id: &str) -> Result<()> {
        ensure!(
            !id.is_empty() && self.0.set(id.to_owned()).is_ok(),
            PinRefusal::Watch
        );
        Ok(())
    }

    pub(super) fn listener(self, retire: super::Wake) -> super::PropertyWake {
        super::PropertyWake::observe(move |id, key| {
            // SAFETY: IMMNotificationClient borrows the ID for this callback.
            if !unsafe { self.volume_default(id, key) } {
                retire();
            }
        })
    }

    unsafe fn volume_default(&self, id: PCWSTR, key: &PROPERTYKEY) -> bool {
        *key == VOLUME_APO_DEFAULT
            && !id.is_null()
            && self.0.get().is_some_and(|pinned| {
                // SAFETY: non-null, live notification string supplied by the caller.
                matches!(unsafe { endpoint_scope(pinned, id) }, Scope::Pinned)
            })
    }
}

/// SAFETY: id is a non-null Windows callback's live NUL-terminated ID.
unsafe fn endpoint_scope(pinned: &str, id: PCWSTR) -> Scope {
    // Never scan an unbounded OS string. Normal Core Audio IDs are
    // short ASCII strings. Leave unusual IDs unattributed.
    let mut matches = true;
    for i in 0..128 {
        // SAFETY: id is live until this callback returns. Stop at NUL.
        let unit = unsafe { *id.as_ptr().add(i) };
        if unit == 0 {
            return if i == 0 {
                Scope::Unknown
            } else if matches && i == pinned.len() {
                Scope::Pinned
            } else {
                Scope::Other
            };
        }
        if !(0x21..=0x7e).contains(&unit) {
            return Scope::Unknown;
        }
        matches &= pinned
            .as_bytes()
            .get(i)
            .is_some_and(|b| b.eq_ignore_ascii_case(&(unit as u8)));
    }
    Scope::Unknown
}

#[derive(Clone, Copy)]
enum Scope {
    Pinned,
    Other,
    Unknown,
}

impl Scope {
    fn bit(self, category: usize) -> u32 {
        const { assert!((Scope::Unknown as usize + 1) * CATEGORIES.len() <= u32::BITS as usize) };
        1 << (self as usize * CATEGORIES.len() + category)
    }
}

/// Each list is bounded by the fixed vocabulary above. No event counts are
/// reported because the same event can arrive on both listeners.
#[derive(Serialize)]
pub struct PropertyChanges {
    pinned: Vec<&'static str>,
    other: Vec<&'static str>,
    unknown: Vec<&'static str>,
    /// Local clock only. The probe emits elapsed times separately so the
    /// original, closed set of aggregate labels stays backwards compatible.
    #[serde(skip)]
    pub callbacks: Option<CallbackTimes>,
}

/// Arrival times across both listeners. Windows can deliver a callback
/// after the underlying change. Repeated deliveries may extend the span.
pub struct CallbackTimes {
    pub origin: Instant,
    pub first_ms: u64,
    pub last_ms: u64,
    pub observed_ms: u64,
}

/// A separate strict watcher for the measurement after Windows logon.
/// The original listeners stay armed, including their startup refusals.
/// This object cannot select a device, authorize a stream or clear a latch.
pub struct SilenceWindow {
    original: Weak<SilentProperties>,
    version: u64,
    strict: PlaybackCandidate,
    opened: Instant,
}

impl SilentProperties {
    // Both listeners advance version before entering the callback body.
    // Do not sample across a pending callback, even a duplicate of an
    // already reported property, or an exhausted notification counter.
    fn checkpoint(&self) -> Result<u64> {
        let version = self.version.load(Ordering::SeqCst);
        ensure!(
            (1..u64::MAX).contains(&version)
                && self.evidence.pinned.get().is_some()
                && self.evidence.completed.load(Ordering::SeqCst) == version - 1
                && self.version.load(Ordering::SeqCst) == version,
            PinRefusal::Notification
        );
        Ok(version)
    }
}

impl SilenceWindow {
    pub fn open(original: &PlaybackCandidate) -> Result<Self> {
        let properties = original
            .0
            .watch
            .silence
            .as_ref()
            .context(PinRefusal::Watch)?;
        let version = properties.checkpoint()?;
        original.recheck()?;
        // A new subscription on the same thread, checking every property
        // strictly, must independently select the exact original inventory.
        let strict = PlaybackCandidate::acquire()?;
        ensure!(
            *strict.0.state.borrow() == *original.0.state.borrow(),
            PinRefusal::UnstableInventory
        );
        let window = Self {
            original: Arc::downgrade(properties),
            version,
            strict,
            opened: Instant::now(),
        };
        // The RDP owner may already hold a clone from startup. Bind that
        // existing route to both listeners before a worker can be published.
        // Neither another window nor its removal can revive a lost guard.
        ensure!(
            properties
                .interval
                .set(super::LiveInterval {
                    version,
                    events: Arc::downgrade(&window.strict.0.watch.events),
                })
                .is_ok(),
            PinRefusal::Watch
        );
        window.recheck(original)?;
        Ok(window)
    }

    pub fn recheck(&self, original: &PlaybackCandidate) -> Result<()> {
        let properties = original
            .0
            .watch
            .silence
            .as_ref()
            .context(PinRefusal::Watch)?;
        ensure!(
            Weak::ptr_eq(&self.original, &Arc::downgrade(properties))
                && properties.checkpoint()? == self.version,
            PinRefusal::Notification
        );
        original.recheck()?;
        self.strict.recheck()?;
        original.0.watch.check()?;
        ensure!(
            properties.checkpoint()? == self.version,
            PinRefusal::Notification
        );
        self.strict.0.watch.check()
    }

    /// Return local monotonic timestamps only after the final paired check.
    /// Counts, device identities and the object itself stay inside this module.
    pub fn finish(self, original: &PlaybackCandidate) -> Result<(Instant, Instant, Instant)> {
        let properties = self.original.upgrade().context(PinRefusal::Watch)?;
        let origin = properties
            .evidence
            .pinned
            .get()
            .context(PinRefusal::Watch)?
            .1;
        let end = Instant::now();
        self.recheck(original)?;
        Ok((origin, self.opened, end))
    }
}

pub(super) struct Evidence {
    // Set on the acquiring thread before arming the exercise. The pinned
    // render ID has already passed valid_render_endpoint_id.
    pub(super) pinned: OnceLock<(String, Instant)>,
    seen: AtomicU32,
    first_ms: AtomicU64,
    last_ms: AtomicU64,
    completed: AtomicU64,
}

impl Default for Evidence {
    fn default() -> Self {
        Self {
            pinned: OnceLock::new(),
            seen: AtomicU32::new(0),
            first_ms: AtomicU64::new(u64::MAX),
            last_ms: AtomicU64::new(0),
            completed: AtomicU64::new(0),
        }
    }
}

impl Evidence {
    /// SAFETY: id is null or a Windows callback's live NUL-terminated ID.
    pub(super) unsafe fn record(&self, id: PCWSTR, key: &PROPERTYKEY) {
        if let Some((_, origin)) = self.pinned.get() {
            self.received(u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX));
        }
        // SAFETY: the string is borrowed only for this notification.
        let scope = unsafe { self.scope(id) };
        let category = CATEGORIES
            .iter()
            .position(|(_, keys)| keys.contains(key))
            .unwrap_or(CATEGORIES.len() - 1);
        self.seen.fetch_or(scope.bit(category), Ordering::SeqCst);
        self.completed.fetch_add(1, Ordering::SeqCst);
    }

    fn received(&self, ms: u64) {
        self.first_ms.fetch_min(ms, Ordering::SeqCst);
        self.last_ms.fetch_max(ms, Ordering::SeqCst);
    }

    unsafe fn scope(&self, id: PCWSTR) -> Scope {
        let Some((pinned, _)) = self.pinned.get().filter(|_| !id.is_null()) else {
            return Scope::Unknown;
        };
        // SAFETY: the string is borrowed only for this notification.
        unsafe { endpoint_scope(pinned, id) }
    }

    pub(super) fn report(&self, version: &AtomicU64) -> PropertyChanges {
        // The refusal is latched before recording. Withhold timing if a
        // callback is still in flight or crosses the snapshot, even when
        // its category was already seen on the other listener.
        let before = version.load(Ordering::SeqCst);
        let complete = self.completed.load(Ordering::SeqCst).checked_add(1) == Some(before);
        let seen = self.seen.load(Ordering::SeqCst);
        let callbacks = self.pinned.get().and_then(|&(_, origin)| {
            let first_ms = self.first_ms.load(Ordering::SeqCst);
            let last_ms = self.last_ms.load(Ordering::SeqCst);
            let observed_ms = u64::try_from(origin.elapsed().as_millis()).ok()?;
            (complete
                && first_ms <= last_ms
                && last_ms <= observed_ms
                && version.load(Ordering::SeqCst) == before)
                .then_some(CallbackTimes {
                    origin,
                    first_ms,
                    last_ms,
                    observed_ms,
                })
        });
        let labels = |scope: Scope| {
            CATEGORIES
                .iter()
                .enumerate()
                .filter_map(|(i, (label, _))| (seen & scope.bit(i) != 0).then_some(*label))
                .collect()
        };
        PropertyChanges {
            pinned: labels(Scope::Pinned),
            other: labels(Scope::Other),
            unknown: labels(Scope::Unknown),
            callbacks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use windows::core::w;

    #[test]
    fn a_silent_interval_requires_both_callbacks_closed_and_never_resets_history() {
        let properties = SilentProperties::default();
        let events = AtomicU64::default();
        assert!(properties.checkpoint().is_err());
        properties
            .evidence
            .pinned
            .set(("test".into(), Instant::now()))
            .unwrap();
        properties.version.store(1, Ordering::SeqCst);
        let initial = properties.checkpoint().unwrap();
        for expected in [2, 3] {
            properties.notify(&events);
            assert!(properties.checkpoint().is_err());
            // SAFETY: this test ID is a static NUL-terminated string.
            unsafe { properties.evidence.record(w!("test"), &FRIENDLY) };
            assert_eq!(properties.checkpoint().unwrap(), expected);
            assert_ne!(properties.checkpoint().unwrap(), initial);
            assert_eq!(
                properties.evidence.report(&properties.version).pinned,
                ["name"]
            );
        }
        properties.version.store(u64::MAX, Ordering::SeqCst);
        properties
            .evidence
            .completed
            .store(u64::MAX - 1, Ordering::SeqCst);
        assert!(properties.checkpoint().is_err());
    }

    #[test]
    fn callback_timing_requires_every_latched_notification_to_finish() {
        let evidence = Evidence::default();
        let origin = Instant::now() - std::time::Duration::from_secs(1);
        evidence.pinned.set(("test".into(), origin)).unwrap();
        let version = AtomicU64::new(1);
        assert!(evidence.report(&version).callbacks.is_none());
        version.store(2, Ordering::SeqCst);
        assert!(evidence.report(&version).callbacks.is_none());
        // SAFETY: the test ID is a static NUL-terminated string.
        unsafe { evidence.record(w!("test"), &FRIENDLY) };
        let prior = evidence.report(&version).callbacks.unwrap();
        assert_eq!(prior.first_ms, prior.last_ms);
        version.store(3, Ordering::SeqCst);
        let pending = evidence.report(&version);
        assert!(pending.callbacks.is_none());
        assert_eq!(pending.pinned, ["name"]);
        // An earlier timestamp may be published after a later callback.
        evidence.received(0);
        evidence.completed.fetch_add(1, Ordering::SeqCst);
        let span = evidence.report(&version).callbacks.unwrap();
        assert_eq!(span.first_ms, 0);
        assert_eq!(span.last_ms, prior.last_ms);
        assert!(span.last_ms <= span.observed_ms);
    }

    #[test]
    fn only_the_bound_output_default_volume_property_uses_the_control_watch() {
        let active = PlaybackProperties::default();
        let id = w!("render");
        // SAFETY: the two strings are static. A null ID must be rejected.
        unsafe {
            assert!(!active.volume_default(id, &VOLUME_APO_DEFAULT));
            active.bind("RENDER").unwrap();
            assert!(active.volume_default(id, &VOLUME_APO_DEFAULT));
            assert!(!active.volume_default(PCWSTR::null(), &VOLUME_APO_DEFAULT));
            assert!(!active.volume_default(w!("other"), &VOLUME_APO_DEFAULT));
            for key in [
                FRIENDLY,
                CONTAINER,
                ADAPTER,
                PKEY_AudioEngine_DeviceFormat,
                PKEY_AudioEndpoint_GUID,
                PROPERTYKEY::default(),
                PROPERTYKEY {
                    pid: 1,
                    ..VOLUME_APO_DEFAULT
                },
            ] {
                assert!(!active.volume_default(id, &key));
            }
        }
        assert!(active.bind("other").is_err());
    }

    #[test]
    fn duplicate_notifications_yield_only_fixed_labels_per_endpoint_scope() {
        let evidence = Evidence::default();
        let pinned = "{0.0.0.00000000}.{aaaaaaaa-1111-2222-3333-444444444444}";
        evidence
            .pinned
            .set((pinned.into(), Instant::now()))
            .unwrap();
        let output = w!("{0.0.0.00000000}.{AAAAAAAA-1111-2222-3333-444444444444}");
        let other = w!("{0.0.0.00000000}.{aaaaaaaa-1111-2222-3333-444444444445}");
        // SAFETY: both IDs are static, NUL-terminated strings.
        unsafe {
            for _ in 0..100 {
                evidence.record(output, &FRIENDLY);
                evidence.record(output, &PKEY_AudioEngine_DeviceFormat);
                evidence.record(output, &PKEY_AudioEngine_OEMFormat);
                evidence.record(other, &CONTAINER);
                evidence.record(other, &PKEY_AudioEndpoint_FormFactor);
                evidence.record(other, &PROPERTYKEY::default());
            }
        }
        assert_eq!(
            serde_json::to_value(evidence.report(&AtomicU64::new(601))).unwrap(),
            json!({"pinned":["format","name"],"other":["routing","other","unknown"],"unknown":[]})
        );
    }

    #[test]
    fn only_the_exact_volume_property_gets_the_fixed_label() {
        let evidence = Evidence::default();
        evidence
            .pinned
            .set(("test".into(), Instant::now()))
            .unwrap();
        let key = PROPERTYKEY {
            fmtid: GUID::from_u128(0x9855c4cd_df8c_449c_a181_8191b68bd06c),
            pid: 0,
        };
        // SAFETY: Each ID is static and NUL-terminated, or null.
        unsafe {
            evidence.record(w!("test"), &key);
            evidence.record(w!("TEST"), &key);
            evidence.record(w!("elsewhere"), &PROPERTYKEY { pid: 1, ..key });
            evidence.record(w!("elsewhere"), &PKEY_AudioEndpoint_Default_VolumeInDb);
            evidence.record(PCWSTR::null(), &key);
            evidence.record(PCWSTR::null(), &PROPERTYKEY::default());
        }
        assert_eq!(
            serde_json::to_value(evidence.report(&AtomicU64::new(7))).unwrap(),
            json!({"pinned":["volume_apo_default"],"other":["other","unknown"],
                "unknown":["volume_apo_default","unknown"]})
        );
    }

    #[test]
    fn unpinned_or_unreadable_ids_remain_unattributed() {
        let evidence = Evidence::default();
        let mut long = [b'x' as u16; 129];
        long[128] = 0;
        // SAFETY: each ID is null or live and NUL-terminated until record returns.
        unsafe {
            evidence.record(w!("before-pin"), &FRIENDLY);
            evidence
                .pinned
                .set(("test".into(), Instant::now()))
                .unwrap();
            evidence.record(PCWSTR::null(), &PKEY_AudioEngine_DeviceFormat);
            evidence.record(w!(""), &CONTAINER);
            evidence.record(w!("é"), &PKEY_AudioEndpoint_FormFactor);
            evidence.record(PCWSTR(long.as_ptr()), &PROPERTYKEY::default());
        }
        assert_eq!(
            serde_json::to_value(evidence.report(&AtomicU64::new(0))).unwrap(),
            json!({"pinned":[],"other":[],"unknown":["format","routing","name","other","unknown"]})
        );
    }
}
