//! Workstation-scoped USB forwarding guard (`docs/designs/32-workstation-mode.md`, §§3–4).
//!
//! This module is pure and deterministic so every grant, identity, claim, and teardown invariant
//! can be unit-tested without opening real libusb handles:
//!
//! * Only an active `Role::Control` Workstation attachment with verified host isolation, a
//!   matching `(generation, attachment_id)`, and an explicit `PeripheralClass::Usb` grant may
//!   attach USB devices. Viewers can never attach USB devices.
//! * Devices never auto-attach unless explicitly approved by the user for this attach or matching
//!   an explicitly opted-in remembered `(vid, pid, serial_digest)` identity. Disabling opt-in
//!   remembering immediately clears all remembered identities.
//! * A device claimed by an active GameStream session or another workstation generation is
//!   refused so workstation forwarding can never steal or cross-route an existing claim.
//! * USB grant revocation, controller disconnect, handoff (`Continue here`), host isolation loss,
//!   and workstation end immediately detach every attached handle and return the exact detached
//!   handles so callers release the underlying OS / libusb handles right away.

#![deny(clippy::undocumented_unsafe_blocks)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use nightjar_core::usb::wire;

/// How this client participates in the Workstation session.
///
/// Mirrors `nightjar_policy::workstation::Role`: only `Control` may attach peripherals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Control,
    Viewer,
}

/// Peripheral device classes that must be granted explicitly on the host, one class at a time.
///
/// Mirrors `rubylight_native_api::workstation::PeripheralClass`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeripheralClass {
    Playback,
    Microphone,
    Webcam,
    Printer,
    Usb,
    Tablet,
    SecurityKey,
}

/// Stable USB device identity used for explicit opt-in remembering: vendor ID, product ID, and
/// a 32-byte digest of the device's serial identifier (never raw serial text in debug logs).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UsbDeviceIdentity {
    pub vid: u16,
    pub pid: u16,
    pub serial_digest: [u8; 32],
}

impl UsbDeviceIdentity {
    pub const fn new(vid: u16, pid: u16, serial_digest: [u8; 32]) -> Self {
        Self {
            vid,
            pid,
            serial_digest,
        }
    }

    /// Returns whether the vendor and product IDs are nonzero.
    pub const fn is_valid(&self) -> bool {
        self.vid != 0 && self.pid != 0
    }
}

impl fmt::Debug for UsbDeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "UsbDeviceIdentity({:04x}:{:04x}, digest={:02x}{:02x}{:02x}{:02x}..)",
            self.vid,
            self.pid,
            self.serial_digest[0],
            self.serial_digest[1],
            self.serial_digest[2],
            self.serial_digest[3],
        )
    }
}

/// Live host-verified grant snapshot binding USB forwarding to one exact Workstation attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkUsbGrant {
    pub generation: u64,
    pub attachment_id: u64,
    pub role: Role,
    pub peripherals: BTreeSet<PeripheralClass>,
    pub isolation_verified: bool,
}

impl WorkUsbGrant {
    pub fn new(
        generation: u64,
        attachment_id: u64,
        role: Role,
        peripherals: impl IntoIterator<Item = PeripheralClass>,
        isolation_verified: bool,
    ) -> Self {
        Self {
            generation,
            attachment_id,
            role,
            peripherals: peripherals.into_iter().collect(),
            isolation_verified,
        }
    }

    /// Returns whether this grant snapshot has valid nonzero identifiers.
    pub const fn has_valid_ids(&self) -> bool {
        self.generation != 0 && self.attachment_id != 0
    }

    /// Returns whether USB attachment is currently authorized by this grant.
    pub fn allows_usb(&self) -> bool {
        self.has_valid_ids()
            && self.role == Role::Control
            && self.isolation_verified
            && self.peripherals.contains(&PeripheralClass::Usb)
    }
}

/// One USB device currently attached to the active Workstation session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedUsbHandle {
    pub handle_id: u64,
    pub busid: String,
    pub identity: UsbDeviceIdentity,
    pub generation: u64,
    pub attachment_id: u64,
}

/// Structured refusal returned when a USB attach, detach, or remember request is rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbRefusal {
    /// No active Workstation attachment is bound.
    NoActiveAttachment,
    /// `generation` or `attachment_id` is zero.
    InvalidGrant,
    /// Viewers can never attach USB devices.
    ViewerNotPermitted,
    /// Host isolation evidence is missing or blocked.
    IsolationNotVerified,
    /// `PeripheralClass::Usb` is not explicitly granted on this attachment.
    UsbGrantMissing,
    /// Caller's generation does not match the bound Workstation generation.
    GenerationMismatch { expected: u64, actual: u64 },
    /// Caller's attachment ID does not match the bound attachment ID.
    AttachmentMismatch { expected: u64, actual: u64 },
    /// Bus ID or `(vid, pid)` identity is invalid.
    InvalidDevice,
    /// Device is not explicitly approved and does not match an opted-in remembered identity.
    DeviceNotApproved,
    /// Device is already claimed by an active GameStream USB forwarding session.
    AlreadyClaimedByGameStream,
    /// Device is already claimed by another Workstation generation.
    ClaimedByOtherGeneration { owner_generation: u64 },
    /// Device (bus ID or identity) is already attached in this Workstation session.
    AlreadyAttachedInWorkstation,
    /// Handle ID is unknown or already detached.
    HandleNotFound,
    /// Opt-in identity remembering is disabled, so device identities cannot be retained.
    RememberNotEnabled,
}

/// Why one or more Workstation USB handles were detached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetachReason {
    GrantRevoked,
    ControllerDisconnected,
    Handoff,
    IsolationLost,
    WorkstationEnded,
    ExplicitDetach,
}

/// Exact list of handles detached by a revocation or lifecycle event so callers immediately close
/// their OS / libusb handles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachedHandles {
    pub reason: DetachReason,
    pub handles: Vec<AttachedUsbHandle>,
}

impl DetachedHandles {
    fn new(reason: DetachReason, handles: Vec<AttachedUsbHandle>) -> Self {
        Self { reason, handles }
    }

    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    pub fn len(&self) -> usize {
        self.handles.len()
    }
}

/// Pure guard managing Workstation-scoped USB attachments, opt-in remembered identities,
/// GameStream / cross-generation exclusivity, and immediate teardown on every revocation or
/// lifecycle boundary.
#[derive(Clone, Debug, Default)]
pub struct WorkUsbController {
    active_grant: Option<WorkUsbGrant>,
    attached: BTreeMap<u64, AttachedUsbHandle>,
    next_handle_id: u64,
    gamestream_claims: BTreeSet<String>,
    other_generation_claims: BTreeMap<String, u64>,
    remember_opt_in: bool,
    remembered: BTreeSet<UsbDeviceIdentity>,
}

impl WorkUsbController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current active Workstation grant snapshot, if attached.
    pub fn active_grant(&self) -> Option<&WorkUsbGrant> {
        self.active_grant.as_ref()
    }

    /// All currently attached Workstation USB handles in handle-ID order.
    pub fn attached_handles(&self) -> Vec<AttachedUsbHandle> {
        self.attached.values().cloned().collect()
    }

    /// Number of USB handles currently attached to the active Workstation session.
    pub fn attached_count(&self) -> usize {
        self.attached.len()
    }

    /// True while at least one USB device is attached to the Workstation session.
    pub fn is_usb_active(&self) -> bool {
        !self.attached.is_empty()
    }

    /// Whether explicit opt-in remembering of approved USB device identities is enabled.
    pub fn remember_opt_in(&self) -> bool {
        self.remember_opt_in
    }

    /// Enables or disables opt-in remembering of approved device identities.
    ///
    /// Turning opt-in off immediately clears every remembered identity so unopted devices are
    /// never retained.
    pub fn set_remember_opt_in(&mut self, enabled: bool) {
        self.remember_opt_in = enabled;
        if !enabled {
            self.remembered.clear();
        }
    }

    /// Explicitly remembers `identity` when opt-in remembering is enabled.
    pub fn remember_identity(&mut self, identity: UsbDeviceIdentity) -> Result<(), UsbRefusal> {
        if !self.remember_opt_in {
            return Err(UsbRefusal::RememberNotEnabled);
        }
        if !identity.is_valid() {
            return Err(UsbRefusal::InvalidDevice);
        }
        self.remembered.insert(identity);
        Ok(())
    }

    /// Removes `identity` from the remembered set.
    pub fn forget_identity(&mut self, identity: &UsbDeviceIdentity) -> bool {
        self.remembered.remove(identity)
    }

    /// Clears all remembered identities while leaving the opt-in toggle unchanged.
    pub fn clear_remembered(&mut self) {
        self.remembered.clear();
    }

    /// Returns the currently remembered identities (always empty when opt-in is disabled).
    pub fn remembered_identities(&self) -> &BTreeSet<UsbDeviceIdentity> {
        &self.remembered
    }

    /// True only when opt-in remembering is enabled and `identity` was explicitly remembered.
    pub fn is_remembered(&self, identity: &UsbDeviceIdentity) -> bool {
        self.remember_opt_in && self.remembered.contains(identity)
    }

    /// Registers a USB `busid` as claimed by an active GameStream session so Workstation mode
    /// cannot attach it while GameStream holds it.
    pub fn claim_for_gamestream(&mut self, busid: impl Into<String>) -> Result<(), UsbRefusal> {
        let busid = busid.into();
        if !wire::valid_busid(&busid) {
            return Err(UsbRefusal::InvalidDevice);
        }
        if self.attached.values().any(|h| h.busid == busid) {
            return Err(UsbRefusal::AlreadyAttachedInWorkstation);
        }
        self.gamestream_claims.insert(busid);
        Ok(())
    }

    /// Releases a GameStream claim on `busid`.
    pub fn release_gamestream_claim(&mut self, busid: &str) -> bool {
        self.gamestream_claims.remove(busid)
    }

    /// Records a USB `busid` still claimed by another Workstation generation (`owner_generation`).
    pub fn register_other_generation_claim(
        &mut self,
        busid: impl Into<String>,
        owner_generation: u64,
    ) -> Result<(), UsbRefusal> {
        let busid = busid.into();
        if owner_generation == 0 {
            return Err(UsbRefusal::InvalidGrant);
        }
        if !wire::valid_busid(&busid) {
            return Err(UsbRefusal::InvalidDevice);
        }
        if self.attached.values().any(|h| h.busid == busid) {
            return Err(UsbRefusal::AlreadyAttachedInWorkstation);
        }
        self.other_generation_claims.insert(busid, owner_generation);
        Ok(())
    }

    /// Releases an external generation claim on `busid`.
    pub fn release_other_generation_claim(&mut self, busid: &str) -> bool {
        self.other_generation_claims.remove(busid).is_some()
    }

    /// Activates or updates the live [`WorkUsbGrant`] for the current Workstation attachment.
    ///
    /// If handles are attached and the incoming grant changes `(generation, attachment_id)`,
    /// loses isolation, downgrades from `Role::Control`, or revokes `PeripheralClass::Usb`, all
    /// attached handles are detached immediately and returned so callers close OS handles right
    /// away.
    pub fn activate_grant(
        &mut self,
        grant: WorkUsbGrant,
    ) -> Result<Option<DetachedHandles>, UsbRefusal> {
        if !grant.has_valid_ids() {
            return Err(UsbRefusal::InvalidGrant);
        }
        let detach_reason = self.active_grant.as_ref().and_then(|previous| {
            if !grant.isolation_verified {
                Some(DetachReason::IsolationLost)
            } else if previous.generation != grant.generation
                || previous.attachment_id != grant.attachment_id
            {
                Some(DetachReason::Handoff)
            } else if !grant.allows_usb() {
                Some(DetachReason::GrantRevoked)
            } else {
                None
            }
        });
        let detached = detach_reason.map(|reason| self.drain_all(reason));
        if grant.isolation_verified {
            self.active_grant = Some(grant);
        } else {
            self.active_grant = None;
        }
        Ok(detached.filter(|d| !d.is_empty()))
    }

    /// Attaches an explicitly user-approved USB device for `(generation, attachment_id)`.
    ///
    /// When `remember` is `true`, opt-in remembering must already be enabled (otherwise returns
    /// [`UsbRefusal::RememberNotEnabled`] without attaching or retaining the identity).
    pub fn attach_explicit(
        &mut self,
        generation: u64,
        attachment_id: u64,
        busid: &str,
        identity: UsbDeviceIdentity,
        remember: bool,
    ) -> Result<AttachedUsbHandle, UsbRefusal> {
        if remember && !self.remember_opt_in {
            return Err(UsbRefusal::RememberNotEnabled);
        }
        self.validate_attach(generation, attachment_id, busid, identity)?;
        if remember {
            self.remembered.insert(identity);
        }
        Ok(self.insert_handle(generation, attachment_id, busid, identity))
    }

    /// Attaches a USB device automatically ONLY if opt-in remembering is enabled and `identity`
    /// was previously remembered. Unapproved devices are always refused with
    /// [`UsbRefusal::DeviceNotApproved`].
    pub fn attach_remembered(
        &mut self,
        generation: u64,
        attachment_id: u64,
        busid: &str,
        identity: UsbDeviceIdentity,
    ) -> Result<AttachedUsbHandle, UsbRefusal> {
        self.validate_attach(generation, attachment_id, busid, identity)?;
        if !self.is_remembered(&identity) {
            return Err(UsbRefusal::DeviceNotApproved);
        }
        Ok(self.insert_handle(generation, attachment_id, busid, identity))
    }

    /// Detaches one explicitly named USB handle.
    pub fn detach_handle(&mut self, handle_id: u64) -> Result<AttachedUsbHandle, UsbRefusal> {
        self.attached
            .remove(&handle_id)
            .ok_or(UsbRefusal::HandleNotFound)
    }

    /// Immediately revokes `PeripheralClass::Usb` on the active grant and detaches every attached
    /// USB handle.
    pub fn revoke_usb_grant(&mut self) -> DetachedHandles {
        if let Some(grant) = self.active_grant.as_mut() {
            grant.peripherals.remove(&PeripheralClass::Usb);
        }
        self.drain_all(DetachReason::GrantRevoked)
    }

    /// Controller disconnected: clears the active attachment grant and immediately detaches all
    /// attached USB handles.
    pub fn on_controller_disconnect(&mut self) -> DetachedHandles {
        self.active_grant = None;
        self.drain_all(DetachReason::ControllerDisconnected)
    }

    /// Controller handoff (`Continue here`): clears the previous controller grant and immediately
    /// detaches all attached USB handles before the new controller can attach.
    pub fn on_handoff(&mut self) -> DetachedHandles {
        self.active_grant = None;
        self.drain_all(DetachReason::Handoff)
    }

    /// Host isolation lost or session blocked: clears the active grant and immediately detaches
    /// all attached USB handles.
    pub fn on_isolation_lost(&mut self) -> DetachedHandles {
        self.active_grant = None;
        self.drain_all(DetachReason::IsolationLost)
    }

    /// Workstation ended (signed out): clears the active grant and immediately detaches all
    /// attached USB handles.
    pub fn on_workstation_end(&mut self) -> DetachedHandles {
        self.active_grant = None;
        self.drain_all(DetachReason::WorkstationEnded)
    }

    fn validate_attach(
        &self,
        generation: u64,
        attachment_id: u64,
        busid: &str,
        identity: UsbDeviceIdentity,
    ) -> Result<(), UsbRefusal> {
        if generation == 0 || attachment_id == 0 {
            return Err(UsbRefusal::InvalidGrant);
        }
        let grant = self
            .active_grant
            .as_ref()
            .ok_or(UsbRefusal::NoActiveAttachment)?;
        if grant.role != Role::Control {
            return Err(UsbRefusal::ViewerNotPermitted);
        }
        if !grant.isolation_verified {
            return Err(UsbRefusal::IsolationNotVerified);
        }
        if !grant.peripherals.contains(&PeripheralClass::Usb) {
            return Err(UsbRefusal::UsbGrantMissing);
        }
        if grant.generation != generation {
            return Err(UsbRefusal::GenerationMismatch {
                expected: grant.generation,
                actual: generation,
            });
        }
        if grant.attachment_id != attachment_id {
            return Err(UsbRefusal::AttachmentMismatch {
                expected: grant.attachment_id,
                actual: attachment_id,
            });
        }
        if !wire::valid_busid(busid) || !identity.is_valid() {
            return Err(UsbRefusal::InvalidDevice);
        }
        if self.gamestream_claims.contains(busid) {
            return Err(UsbRefusal::AlreadyClaimedByGameStream);
        }
        if let Some(&owner_generation) = self.other_generation_claims.get(busid)
            && owner_generation != generation
        {
            return Err(UsbRefusal::ClaimedByOtherGeneration { owner_generation });
        }
        if self
            .attached
            .values()
            .any(|h| h.busid == busid || h.identity == identity)
        {
            return Err(UsbRefusal::AlreadyAttachedInWorkstation);
        }
        Ok(())
    }

    fn insert_handle(
        &mut self,
        generation: u64,
        attachment_id: u64,
        busid: &str,
        identity: UsbDeviceIdentity,
    ) -> AttachedUsbHandle {
        self.next_handle_id += 1;
        let handle = AttachedUsbHandle {
            handle_id: self.next_handle_id,
            busid: busid.to_owned(),
            identity,
            generation,
            attachment_id,
        };
        self.attached.insert(handle.handle_id, handle.clone());
        handle
    }

    fn drain_all(&mut self, reason: DetachReason) -> DetachedHandles {
        let handles = std::mem::take(&mut self.attached).into_values().collect();
        DetachedHandles::new(reason, handles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control_usb_grant(generation: u64, attachment_id: u64) -> WorkUsbGrant {
        WorkUsbGrant::new(
            generation,
            attachment_id,
            Role::Control,
            [PeripheralClass::Playback, PeripheralClass::Usb],
            true,
        )
    }

    fn sample_device(tag: u8) -> UsbDeviceIdentity {
        UsbDeviceIdentity::new(0x1234, 0x5600 | u16::from(tag), [tag; 32])
    }

    #[test]
    fn refuses_attach_without_active_grant_or_with_invalid_ids() {
        let mut ctrl = WorkUsbController::new();
        assert_eq!(
            ctrl.attach_explicit(1, 10, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::NoActiveAttachment)
        );
        assert_eq!(
            ctrl.activate_grant(control_usb_grant(0, 10)),
            Err(UsbRefusal::InvalidGrant)
        );
        assert_eq!(
            ctrl.activate_grant(control_usb_grant(1, 0)),
            Err(UsbRefusal::InvalidGrant)
        );
        ctrl.activate_grant(control_usb_grant(1, 10)).unwrap();
        assert_eq!(
            ctrl.attach_explicit(0, 10, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::InvalidGrant)
        );
        assert_eq!(
            ctrl.attach_explicit(1, 0, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::InvalidGrant)
        );
    }

    #[test]
    fn viewer_can_never_attach_usb_even_if_usb_class_listed() {
        let mut ctrl = WorkUsbController::new();
        let viewer_grant = WorkUsbGrant::new(2, 20, Role::Viewer, [PeripheralClass::Usb], true);
        assert!(!viewer_grant.allows_usb());
        ctrl.activate_grant(viewer_grant).unwrap();
        assert_eq!(
            ctrl.attach_explicit(2, 20, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::ViewerNotPermitted)
        );
        assert_eq!(ctrl.attached_count(), 0);
    }

    #[test]
    fn refuses_without_explicit_usb_peripheral_grant_or_verified_isolation() {
        let mut ctrl = WorkUsbController::new();
        let no_usb = WorkUsbGrant::new(
            3,
            30,
            Role::Control,
            [
                PeripheralClass::Playback,
                PeripheralClass::Microphone,
                PeripheralClass::Tablet,
                PeripheralClass::SecurityKey,
            ],
            true,
        );
        assert!(!no_usb.allows_usb());
        ctrl.activate_grant(no_usb).unwrap();
        assert_eq!(
            ctrl.attach_explicit(3, 30, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::UsbGrantMissing)
        );

        let unverified = WorkUsbGrant::new(3, 30, Role::Control, [PeripheralClass::Usb], false);
        assert!(!unverified.allows_usb());
        ctrl.activate_grant(unverified).unwrap();
        // Unverified isolation clears active_grant, refusing all attaches.
        assert_eq!(
            ctrl.attach_explicit(3, 30, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::NoActiveAttachment)
        );
    }

    #[test]
    fn enforces_exact_generation_and_attachment_id_binding() {
        let mut ctrl = WorkUsbController::new();
        ctrl.activate_grant(control_usb_grant(5, 50)).unwrap();

        assert_eq!(
            ctrl.attach_explicit(4, 50, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::GenerationMismatch {
                expected: 5,
                actual: 4
            })
        );
        assert_eq!(
            ctrl.attach_explicit(5, 49, "1-2.1", sample_device(1), false),
            Err(UsbRefusal::AttachmentMismatch {
                expected: 50,
                actual: 49
            })
        );
        let handle = ctrl
            .attach_explicit(5, 50, "1-2.1", sample_device(1), false)
            .unwrap();
        assert_eq!(handle.generation, 5);
        assert_eq!(handle.attachment_id, 50);
        assert_eq!(ctrl.attached_count(), 1);
    }

    #[test]
    fn rejects_invalid_device_busid_and_zero_vid_pid() {
        let mut ctrl = WorkUsbController::new();
        ctrl.activate_grant(control_usb_grant(1, 10)).unwrap();

        assert_eq!(
            ctrl.attach_explicit(1, 10, "", sample_device(1), false),
            Err(UsbRefusal::InvalidDevice)
        );
        assert_eq!(
            ctrl.attach_explicit(1, 10, "-bad", sample_device(1), false),
            Err(UsbRefusal::InvalidDevice)
        );
        assert_eq!(
            ctrl.attach_explicit(
                1,
                10,
                "1-2.1",
                UsbDeviceIdentity::new(0, 0x1234, [1; 32]),
                false
            ),
            Err(UsbRefusal::InvalidDevice)
        );
        assert_eq!(
            ctrl.attach_explicit(
                1,
                10,
                "1-2.1",
                UsbDeviceIdentity::new(0x1234, 0, [1; 32]),
                false
            ),
            Err(UsbRefusal::InvalidDevice)
        );
    }

    #[test]
    fn opt_in_remembered_identities_never_auto_attach_unapproved_or_retain_when_disabled() {
        let mut ctrl = WorkUsbController::new();
        ctrl.activate_grant(control_usb_grant(1, 10)).unwrap();
        let dev = sample_device(7);

        // Opt-in is off by default: remembering is refused and auto-attach is refused.
        assert!(!ctrl.remember_opt_in());
        assert_eq!(
            ctrl.remember_identity(dev),
            Err(UsbRefusal::RememberNotEnabled)
        );
        assert_eq!(
            ctrl.attach_explicit(1, 10, "1-2.1", dev, true),
            Err(UsbRefusal::RememberNotEnabled)
        );
        assert_eq!(
            ctrl.attach_remembered(1, 10, "1-2.1", dev),
            Err(UsbRefusal::DeviceNotApproved)
        );
        assert!(ctrl.remembered_identities().is_empty());

        // Enable opt-in and explicitly approve + remember one device.
        ctrl.set_remember_opt_in(true);
        let h1 = ctrl.attach_explicit(1, 10, "1-2.1", dev, true).unwrap();
        assert!(ctrl.is_remembered(&dev));
        ctrl.detach_handle(h1.handle_id).unwrap();

        // Remembered device can attach via attach_remembered; unapproved sibling cannot.
        let h2 = ctrl.attach_remembered(1, 10, "1-2.1", dev).unwrap();
        assert_eq!(h2.identity, dev);
        assert_eq!(
            ctrl.attach_remembered(1, 10, "1-2.2", sample_device(8)),
            Err(UsbRefusal::DeviceNotApproved)
        );
        ctrl.detach_handle(h2.handle_id).unwrap();

        // Disabling opt-in immediately wipes remembered identities.
        ctrl.set_remember_opt_in(false);
        assert!(ctrl.remembered_identities().is_empty());
        assert!(!ctrl.is_remembered(&dev));
        assert_eq!(
            ctrl.attach_remembered(1, 10, "1-2.1", dev),
            Err(UsbRefusal::DeviceNotApproved)
        );
    }

    #[test]
    fn refuses_device_claimed_by_gamestream_or_other_generation_or_duplicate() {
        let mut ctrl = WorkUsbController::new();
        ctrl.activate_grant(control_usb_grant(10, 100)).unwrap();

        ctrl.claim_for_gamestream("1-3.1").unwrap();
        assert_eq!(
            ctrl.attach_explicit(10, 100, "1-3.1", sample_device(1), false),
            Err(UsbRefusal::AlreadyClaimedByGameStream)
        );
        assert!(ctrl.release_gamestream_claim("1-3.1"));

        ctrl.register_other_generation_claim("1-3.2", 9).unwrap();
        assert_eq!(
            ctrl.attach_explicit(10, 100, "1-3.2", sample_device(2), false),
            Err(UsbRefusal::ClaimedByOtherGeneration {
                owner_generation: 9
            })
        );
        assert!(ctrl.release_other_generation_claim("1-3.2"));

        // Attach succeeds once external claims are released; duplicates and reverse GameStream claim fail.
        let h = ctrl
            .attach_explicit(10, 100, "1-3.1", sample_device(1), false)
            .unwrap();
        assert_eq!(
            ctrl.attach_explicit(10, 100, "1-3.1", sample_device(3), false),
            Err(UsbRefusal::AlreadyAttachedInWorkstation)
        );
        assert_eq!(
            ctrl.attach_explicit(10, 100, "1-3.9", sample_device(1), false),
            Err(UsbRefusal::AlreadyAttachedInWorkstation)
        );
        assert_eq!(
            ctrl.claim_for_gamestream("1-3.1"),
            Err(UsbRefusal::AlreadyAttachedInWorkstation)
        );
        assert_eq!(ctrl.detach_handle(h.handle_id), Ok(h));
        assert_eq!(ctrl.detach_handle(999), Err(UsbRefusal::HandleNotFound));
    }

    #[test]
    fn immediate_detach_returns_all_handles_on_every_revocation_and_lifecycle_event() {
        type DetachTrigger = fn(&mut WorkUsbController) -> DetachedHandles;
        let scenarios: [(DetachReason, DetachTrigger); 5] = [
            (
                DetachReason::GrantRevoked,
                WorkUsbController::revoke_usb_grant,
            ),
            (
                DetachReason::ControllerDisconnected,
                WorkUsbController::on_controller_disconnect,
            ),
            (DetachReason::Handoff, WorkUsbController::on_handoff),
            (
                DetachReason::IsolationLost,
                WorkUsbController::on_isolation_lost,
            ),
            (
                DetachReason::WorkstationEnded,
                WorkUsbController::on_workstation_end,
            ),
        ];

        for (expected_reason, trigger) in scenarios {
            let mut ctrl = WorkUsbController::new();
            ctrl.activate_grant(control_usb_grant(7, 70)).unwrap();
            let h1 = ctrl
                .attach_explicit(7, 70, "1-1.1", sample_device(1), false)
                .unwrap();
            let h2 = ctrl
                .attach_explicit(7, 70, "1-1.2", sample_device(2), false)
                .unwrap();
            assert!(ctrl.is_usb_active());

            let detached = trigger(&mut ctrl);
            assert_eq!(detached.reason, expected_reason);
            assert_eq!(detached.handles, vec![h1, h2]);
            assert!(!ctrl.is_usb_active());
            assert_eq!(ctrl.attached_count(), 0);

            // Subsequent attach on the old grant must fail immediately.
            assert!(
                ctrl.attach_explicit(7, 70, "1-1.1", sample_device(1), false)
                    .is_err(),
                "post-{expected_reason:?} attach must be refused"
            );
        }
    }

    #[test]
    fn activate_grant_transition_detaches_old_handles_on_handoff_revocation_or_isolation_loss() {
        let mut ctrl = WorkUsbController::new();
        ctrl.activate_grant(control_usb_grant(1, 10)).unwrap();
        let h1 = ctrl
            .attach_explicit(1, 10, "1-4.1", sample_device(1), false)
            .unwrap();

        // Handoff to a new attachment_id immediately detaches previous controller's handles.
        let detached = ctrl
            .activate_grant(control_usb_grant(1, 11))
            .unwrap()
            .expect("handoff must detach prior handles");
        assert_eq!(detached.reason, DetachReason::Handoff);
        assert_eq!(detached.handles, vec![h1]);

        let h2 = ctrl
            .attach_explicit(1, 11, "1-4.1", sample_device(1), false)
            .unwrap();

        // Live grant update removing PeripheralClass::Usb immediately detaches handles.
        let revoked_grant =
            WorkUsbGrant::new(1, 11, Role::Control, [PeripheralClass::Playback], true);
        let detached = ctrl
            .activate_grant(revoked_grant)
            .unwrap()
            .expect("revoked USB grant must detach handles");
        assert_eq!(detached.reason, DetachReason::GrantRevoked);
        assert_eq!(detached.handles, vec![h2]);

        // Re-grant, attach, then lose isolation via grant sync.
        ctrl.activate_grant(control_usb_grant(1, 11)).unwrap();
        let h3 = ctrl
            .attach_explicit(1, 11, "1-4.1", sample_device(1), false)
            .unwrap();
        let blocked_grant = WorkUsbGrant::new(1, 11, Role::Control, [PeripheralClass::Usb], false);
        let detached = ctrl
            .activate_grant(blocked_grant)
            .unwrap()
            .expect("isolation loss must detach handles");
        assert_eq!(detached.reason, DetachReason::IsolationLost);
        assert_eq!(detached.handles, vec![h3]);
        assert!(ctrl.active_grant().is_none());
    }

    #[test]
    fn device_identity_debug_never_exposes_full_serial_digest() {
        let dev = UsbDeviceIdentity::new(0x046D, 0xC52B, [0xAB; 32]);
        let rendered = format!("{dev:?}");
        assert!(rendered.contains("046d:c52b"));
        assert!(rendered.contains("abababab.."));
        assert!(!rendered.contains(&"ab".repeat(32)));
    }
}
