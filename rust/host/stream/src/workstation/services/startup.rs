//! Optional, local-only Windows provider provisioning. A startup measurement
//! signs out its own empty child before the listener becomes discoverable.
use super::*;
use crate::workstation::{WorkstationRuntime, recovery::RecoveryJournalV2};
use butterpollo_media_policy::rtsp::{Negotiated, WebRtcCodec};
use butterpollo_session::workstation::child::ChildDesktop;
use butterpollo_session::workstation::setup::{self, SetupRepairKind, WorkstationProvisioning};
use butterpollo_session::workstation::supervisor::RefusalReason;
use butterpollo_win_io::workstation::supervisor::setup as windows;
use butterpollo_win_io::workstation::{
    Edition,
    desktop::SignIn,
    identity::ApprovedExecutable,
    supervisor::{ApprovedApplication, provisioned_desktop},
};
use std::sync::OnceLock;
use std::{
    collections::BTreeMap,
    net::{IpAddr, TcpListener},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Instant,
};

const DISABLED: &str = "Work is off. Choose approved applications and turn on Work in Setup.";
const CONFIG: &str = "Review approved applications, local folder paths and the Work port in Setup.";
const ACL: &str = "Review the host profile permissions. Only SYSTEM and Administrators may own or modify Work setup.";
pub const STALE_SETUP: &str = "Work settings changed or are being saved. Refresh Setup and review the current settings before saving again.";
const CHECKING: &str = "Checking the isolated Windows child and the saved Work settings.";
const READY: &str = "Work is ready.";
const APPS_READY: &str = "Work applications are ready. Windows could not verify isolated full desktop capture. Check the child monitor and hardware encoder, then run verification again.";
const SIGN_OUT: &str =
    "Save your work, sign out of Windows and sign back in to enable automatic child sign-in.";
const BUSY: &str =
    "End the current workstation after saving your work, then apply these settings again.";
const MEASURE: &str = "Windows could not verify the private child display, encoder, input, audio, clipboard and device routes. Check child sign-in and privacy settings before retrying.";
const CLIPBOARD_HISTORY: &str = "Windows Clipboard history is turned on for the signed-in account. Turn off Clipboard history and sync (or use Repair), then try again.";
const CLIPBOARD_ROAMING: &str = "Windows Clipboard sync across devices is turned on for the signed-in account. Turn off Clipboard history and sync (or use Repair), then try again.";
const CLIPBOARD_PRIVACY: &str = "Windows could not verify that Clipboard history and cloud sync are turned off. Open Windows Settings → System → Clipboard (or use Repair), then try again.";
const OWNER_CONSOLE: &str = "Windows could not confirm the active console for Work. Sign in locally, unlock the PC and check that no child session is already running.";
const OWNER_CONTROL: &str = "The Windows Remote Desktop control could not start or stay active in the background. Check the local Remote Desktop components and retry from the unlocked PC.";
const OWNER_SIGN_IN: &str = "Windows could not connect or sign in to the child session. If child sessions were enabled after sign-in, save your work, sign out of Windows and sign back in.";
const OWNER_IDENTITY: &str = "Remote Desktop connected, but Windows could not verify a new child session for the current sign-in. Check for an existing child session before retrying.";
const OWNER_REDIRECTION: &str = "Work could not verify the Remote Desktop redirection settings. Check the Windows policies for clipboard, device, keyboard and audio redirection.";
const OWNER_PLAYBACK: &str = "Work could not set up isolated playback on the PC. Check that the virtual output is separate from the default speakers or turn off isolated playback and retry.";
const OWNER_MICROPHONE: &str = "Work could not set up the private Remote Desktop microphone. Turn off isolated microphone in Setup and retry to check the other routes.";
const OWNER_SECURITY_KEY: &str = "The private Remote Desktop security key channel could not start. Check the Rubylight installation and Windows policies for Remote Desktop plug-ins.";
const CHILD_AUDIO: &str = "Windows could not verify the isolated audio route inside the child session. Check your virtual audio devices or turn off isolated audio/microphone in Setup, then try again.";
const CHILD_MICROPHONE: &str = "Windows could not verify the microphone inside the child session. Check microphone redirection or turn off isolated microphone in Setup and retry.";
const CHILD_DESKTOP: &str = "Windows could not verify the isolated child desktop after sign-in. If you recently enabled child sessions, save your work, sign out of Windows, and sign back in before retrying.";
const RECOVER: &str = "Work recovery could not confirm cleanup. Check the existing Windows child session and recovery journal locally.";

/// Which readiness check row best explains the last startup refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupBlocker {
    Provider,
    Clipboard,
    Audio,
    Microphone,
    Isolation,
}

pub fn blocker(path: &Path) -> Option<StartupBlocker> {
    match readiness(path) {
        DISABLED | CHECKING | READY | APPS_READY => None,
        CLIPBOARD_HISTORY | CLIPBOARD_ROAMING | CLIPBOARD_PRIVACY => {
            Some(StartupBlocker::Clipboard)
        }
        CHILD_AUDIO | OWNER_PLAYBACK => Some(StartupBlocker::Audio),
        OWNER_MICROPHONE | CHILD_MICROPHONE => Some(StartupBlocker::Microphone),
        OWNER_IDENTITY | OWNER_REDIRECTION | OWNER_SECURITY_KEY | CHILD_DESKTOP | MEASURE => {
            Some(StartupBlocker::Isolation)
        }
        _ => Some(StartupBlocker::Provider),
    }
}

fn measurement_reason(
    error: &butterpollo_session::workstation::provider::ProviderError,
) -> &'static str {
    match RefusalReason::from_error(error) {
        Some(RefusalReason::OwnerConsole) => OWNER_CONSOLE,
        Some(RefusalReason::OwnerControl) => OWNER_CONTROL,
        Some(RefusalReason::OwnerSignIn) => OWNER_SIGN_IN,
        Some(RefusalReason::OwnerIdentity) => OWNER_IDENTITY,
        Some(RefusalReason::OwnerRedirection) => OWNER_REDIRECTION,
        Some(RefusalReason::OwnerPlayback) => OWNER_PLAYBACK,
        Some(RefusalReason::OwnerMicrophone) => OWNER_MICROPHONE,
        Some(RefusalReason::OwnerSecurityKey) => OWNER_SECURITY_KEY,
        Some(RefusalReason::ClipboardHistory) => CLIPBOARD_HISTORY,
        Some(RefusalReason::ClipboardRoaming) => CLIPBOARD_ROAMING,
        Some(RefusalReason::ClipboardPrivacy) => CLIPBOARD_PRIVACY,
        Some(RefusalReason::ChildAudio) => CHILD_AUDIO,
        Some(RefusalReason::ChildMicrophone) => CHILD_MICROPHONE,
        Some(RefusalReason::ChildDesktop) => CHILD_DESKTOP,
        Some(RefusalReason::WorkerCheck) | None => MEASURE,
    }
}
static STATUS: LazyLock<Mutex<BTreeMap<PathBuf, &'static str>>> = LazyLock::new(Default::default);
fn report(path: &Path, message: &'static str) {
    STATUS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(path.into(), message);
}
pub fn readiness(path: &Path) -> &'static str {
    STATUS
        .lock()
        .ok()
        .and_then(|m| m.get(path).copied())
        .unwrap_or(DISABLED)
}

#[derive(Default)]
pub(crate) struct Setup {
    // Lives on Host even before first registration. No global peers or host ownership cycle.
    transport: OnceLock<(IpAddr, Arc<dyn BrowserPeers>)>,
    busy: AtomicBool,
    sign_out: AtomicBool,
    revision: AtomicU64,
}

impl Setup {
    pub(crate) fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn set_busy_for_test(&self, busy: bool) {
        self.busy.store(busy, Ordering::Release);
    }
}

pub(crate) fn cleanup_pending_at(path: &Path) -> bool {
    if readiness(path) == RECOVER {
        return true;
    }
    match RecoveryJournalV2::open(path) {
        Ok(journal) => journal.checkpoint() > 0,
        Err(_) => true,
    }
}

pub fn cleanup_pending(h: &Shared) -> bool {
    cleanup_pending_at(&h.directory)
}

#[cfg(test)]
pub(crate) fn set_cleanup_pending_for_test(path: &Path, pending: bool) {
    report(path, if pending { RECOVER } else { DISABLED });
}
pub fn setup_state(h: &Shared) -> (&'static str, &'static str) {
    let message = readiness(&h.directory);
    let state = match message {
        CHECKING => "checking",
        DISABLED => "unconfigured",
        READY | APPS_READY => "ready",
        SIGN_OUT => "needs_sign_out",
        _ => "blocked",
    };
    (state, message)
}

pub fn provisioning_revision(h: &Shared) -> u64 {
    h.work_setup.revision.load(Ordering::Acquire)
}

pub fn provisioning(h: &Shared) -> std::result::Result<WorkstationProvisioning, &'static str> {
    let dir = &h.directory;
    let path = setup::policy_path(dir);
    if !windows::policy_exists(&path).map_err(|_| ACL)? {
        return Ok(WorkstationProvisioning::default());
    }
    let _dir = windows::pin_policy(dir, true).map_err(|_| ACL)?;
    let _file = windows::pin_policy(&path, false).map_err(|_| ACL)?;
    setup::load_provisioning(dir)
        .map_err(|_| CONFIG)?
        .ok_or(CONFIG)
}

/// Report the same effective bindings that protect setup saves, including
/// command-line port overrides and both enabled WebRTC listeners.
pub fn host_reserved_ports(h: &Shared) -> std::result::Result<(u16, Vec<u16>), &'static str> {
    let config = h.config.read().map_err(|_| CONFIG)?;
    let mut extra = vec![3389];
    extra.extend(config.dsu_server_port());
    if config.webrtc_server() {
        extra.extend([config.webrtc_port(), config.webrtc_media_port()]);
    }
    let base = match h.port_override {
        Some(port) => port,
        None => config.port().map_err(|_| CONFIG)?,
    };
    Ok((base, extra))
}

fn validate(h: &Shared, policy: &WorkstationProvisioning) -> std::result::Result<(), &'static str> {
    policy.validate().map_err(|_| CONFIG)?;
    let (base, extra) = host_reserved_ports(h)?;
    policy
        .validate_against_host_ports(base, &extra)
        .map_err(|_| "The Work port overlaps a host service. Choose another port.")
}

pub fn start(h: &Shared, bind: IpAddr, browser: Arc<dyn BrowserPeers>) {
    if h.work_setup.transport.set((bind, browser)).is_ok() {
        let _ = configure(h, None, None, None);
    }
}

struct Checking(Shared);
impl Drop for Checking {
    fn drop(&mut self) {
        self.0.work_setup.busy.store(false, Ordering::Release);
    }
}

fn claim_setup(
    h: &Shared,
    expected_revision: Option<u64>,
) -> std::result::Result<Checking, &'static str> {
    let setup = &h.work_setup;
    if setup.busy.swap(true, Ordering::AcqRel) {
        return Err(if expected_revision.is_some() {
            STALE_SETUP
        } else {
            CHECKING
        });
    }
    let guard = Checking(h.clone());
    if expected_revision.is_some_and(|expected| expected != provisioning_revision(h)) {
        return Err(STALE_SETUP);
    }
    if crate::updater::installing(h) {
        return Err(
            "Rubylight is installing an update. Wait for it to restart before changing Work settings.",
        );
    }
    Ok(guard)
}

pub fn configure(
    h: &Shared,
    save: Option<WorkstationProvisioning>,
    repair: Option<SetupRepairKind>,
    expected_revision: Option<u64>,
) -> std::result::Result<(), &'static str> {
    use SetupRepairKind::*;
    let setup = &h.work_setup;
    let (bind, browser) = setup
        .transport
        .get()
        .cloned()
        .ok_or("The installed host is still starting. Try again shortly.")?;
    let guard = claim_setup(h, expected_revision)?;
    if let Some(policy) = &save {
        validate(h, policy)?;
        policy.to_json_pretty().map_err(|_| CONFIG)?;
    }
    if matches!(repair, Some(EnableChildSessions))
        && workstation::inventory()
            .ok()
            .and_then(|i| i.child_sessions_enabled)
            != Some(true)
    {
        windows::enable_children().map_err(|_| "Windows could not enable child sessions. Check the installed service and Windows edition.")?;
        setup.sign_out.store(true, Ordering::Release);
    }
    if matches!(repair, Some(DisableClipboardSync)) {
        windows::disable_clipboard_sync().map_err(|_| "Open Windows Settings, System, Clipboard. Turn off history and sync for the signed-in account.")?;
    }
    if let Some(policy) = save {
        let _dir = windows::pin_policy(&h.directory, true).map_err(|_| ACL)?;
        let path = setup::policy_path(&h.directory);
        if windows::policy_exists(&path).map_err(|_| ACL)? {
            windows::pin_policy(&path, false).map_err(|_| ACL)?;
        }
        let mut shares_only = false;
        if let Some(runtime) = h.work_runtime.get() {
            let mut existing = provisioning(h)?;
            existing.shared_folders.clone_from(&policy.shared_folders);
            shares_only = existing == policy && policy.enabled;
            if !shares_only {
                runtime.retire(h).map_err(|_| BUSY)?;
            }
        }
        if setup::save_provisioning(&h.directory, &policy).is_err() {
            let message =
                "Work settings could not be saved. Check profile permissions and available space.";
            if h.work_runtime.get().is_none() {
                report(&h.directory, message);
            }
            return Err(message);
        }
        // The atomic replacement is visible even if verification or startup fails.
        let saved_revision = next_revision(setup)?;
        if provisioning(h).as_ref() != Ok(&policy) {
            report(&h.directory, ACL);
            return Err(ACL);
        }
        if shares_only && let Some(runtime) = h.work_runtime.get() {
            if runtime.update_policy(h, saved_revision, policy).is_err() {
                runtime.interrupt();
                report(&h.directory, RECOVER);
                return Err(RECOVER);
            }
            report(
                &h.directory,
                if runtime.capabilities().desktop_presentation {
                    READY
                } else {
                    APPS_READY
                },
            );
            return Ok(());
        }
    } else if let Some(runtime) = h.work_runtime.get() {
        if matches!(repair, Some(RetryCleanup)) {
            runtime.retry_cleanup().map_err(|_| RECOVER)?;
        }
        runtime.retire(h).map_err(|_| BUSY)?;
    }
    if setup.sign_out.load(Ordering::Acquire) && provisioning(h)?.enabled {
        report(&h.directory, SIGN_OUT);
        return Ok(());
    }
    report(&h.directory, CHECKING);
    let host = h.clone();
    std::thread::Builder::new()
        .name("work-startup".into())
        .spawn(move || {
            let _guard = guard;
            let result = install(&host, bind, browser, matches!(repair, Some(RetryCleanup)));
            let message = match result {
                Err(reason) => reason,
                Ok(())
                    if host
                        .work_runtime
                        .get()
                        .is_some_and(|r| r.capabilities().desktop_presentation) =>
                {
                    READY
                }
                Ok(()) => APPS_READY,
            };
            report(&host.directory, message);
        })
        .map_err(|_| {
            report(&h.directory, "The Work startup check could not start.");
            "The Work startup check could not start."
        })?;
    Ok(())
}

fn next_revision(setup: &Setup) -> std::result::Result<u64, &'static str> {
    setup
        .revision
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
        .map(|n| n + 1)
        .map_err(|_| RECOVER)
}

fn provider(
    host: Weak<Host>,
    playback: bool,
    microphone: bool,
    initial: u64,
    apps: Approved,
    browser: Arc<dyn BrowserPeers>,
) -> WindowsServices {
    // Internal identities are never inserted into the local launch catalog.
    let mut ids = (1..=(1u64 << 53) - 1)
        .rev()
        .filter(|id| !apps.contains_key(id));
    let desktop_id = ids.next().expect("bounded application catalog");
    let terminal_id = ids.next().expect("bounded application catalog");
    WindowsServices {
        desktop_id,
        terminal_id,
        surfaces: Mutex::default(),
        browser_app: AtomicU64::default(),
        browser_surface: Default::default(),
        desktop_verified: AtomicBool::new(false),
        selected: Arc::default(),
        transfers: Mutex::default(),
        host,
        worker: WorkerLink::default(),
        playback,
        microphone,
        initial,
        apps,
        admission: Mutex::default(),
        started: AtomicBool::new(false),
        playback_route: Arc::default(),
        microphone_route: Arc::default(),
        listening: Arc::default(),
        observed: Mutex::default(),
        counters: Mutex::default(),
        epoch: Arc::new(AtomicU64::new(1)),
        uploads: Mutex::default(),
        policy: Mutex::default(),
        browser,
        sockets: Mutex::default(),
        browser_live: Arc::default(),
        browser_viewers: Mutex::default(),
        browser_drivers: Mutex::default(),
        decision: Mutex::default(),
    }
}

fn install(
    h: &Shared,
    bind: IpAddr,
    browser: Arc<dyn BrowserPeers>,
    cleanup: bool,
) -> std::result::Result<(), &'static str> {
    let policy = provisioning(h)?;
    validate(h, &policy)?;
    if cleanup {
        let _dir = windows::pin_policy(&h.directory, true).map_err(|_| ACL)?;
        let services = provider(
            Arc::downgrade(h),
            false,
            false,
            0,
            Approved::new(),
            browser.clone(),
        );
        RecoveryJournalV2::open(&h.directory)
            .and_then(|mut j| j.unwind(0, &services))
            .map_err(|_| RECOVER)?;
    }
    if !policy.enabled {
        return Err(DISABLED);
    }
    let _dir = windows::pin_policy(&h.directory, true).map_err(|_| ACL)?;
    if policy.applications.is_empty()
        && policy.presentation_default == setup::PresentationMode::Apps
    {
        return Err(CONFIG);
    }
    if !matches!(
        workstation::windows_edition(),
        Some(Edition::Pro | Edition::Education | Edition::Enterprise)
    ) {
        return Err("Work requires a verified Windows Pro, Education, or Enterprise edition.");
    }
    if !butterpollo_win_io::process::is_system() {
        return Err("Start the installed host service in the signed-in console session.");
    }
    const PARENT: &str = "Enable Windows child sessions before signing in. Close any existing child session and sign in at the PC.";
    workstation::inventory()
        .and_then(|i| i.check_child_parent())
        .map_err(|_| PARENT)?;
    workstation::rdp::check()
        .map_err(|_| "Windows Remote Desktop must own the loopback RDP listener.")?;
    let config = h.config.read().map_err(|_| CONFIG)?.clone();
    let video = Negotiated::webrtc(1280, 720, 30, WebRtcCodec::H264, false, 8000, 2);
    let initial = policy.applications.first().map_or(0, |a| a.id);
    let mut apps = Approved::new();
    let mut images = vec![];
    for app in &policy.applications {
        let image = ApprovedExecutable::pin(&app.path).map_err(|_| CONFIG)?;
        images.push(ApprovedApplication::new(app.id, image, &video, &config).map_err(|_| CONFIG)?);
        apps.insert(app.id, Default::default());
    }
    let mut services = provider(
        Arc::downgrade(h),
        policy.playback,
        policy.microphone,
        initial,
        apps,
        browser,
    );
    services.worker = services.worker.with_video(
        butterpollo_media_policy::workstation::app_video::AppVideo::project(&video, &config)
            .map_err(|_| CONFIG)?,
    );
    h.work_setup.revision.fetch_max(1, Ordering::AcqRel);
    services.policy = Mutex::new((provisioning_revision(h), policy.clone()));
    if policy.presentation_default == setup::PresentationMode::Desktop {
        services
            .selected
            .store(services.desktop_id, Ordering::Release);
    }
    let services = Arc::new(services);
    let mut journal = RecoveryJournalV2::open(&h.directory).map_err(|_| RECOVER)?;
    journal.unwind(0, &*services).map_err(|_| RECOVER)?;
    let mut check = provisioned_desktop(
        SignIn::Automatic,
        images.clone(),
        services.worker.clone(),
        policy.playback,
        policy.microphone,
    )
    .map_err(|_| CONFIG)?;
    if !live(h) {
        return Err(DISABLED);
    }
    journal.prepare(1, vec![desktop(1)]).map_err(|_| RECOVER)?;
    let proof = measure(&mut check, &services);
    let closed = check.end(1);
    drop(check);
    // Always perform the independent ownership check, even on a failed
    // helper acknowledgement. An uncertain desktop remains journalled.
    let restored = journal.unwind(0, &*services);
    let proof = measurement_result(proof, closed.is_ok(), restored.is_ok())?;
    policy.check_runnable(services.capabilities().desktop_presentation).map_err(|_| "Windows could not verify isolated full desktop capture. Check the child display, WGC and hardware encoder in Setup.")?;
    if !live(h) || provisioning(h)? != policy {
        return Err(DISABLED);
    }
    let socket = TcpListener::bind((bind, policy.port))
        .map_err(|_| "The configured Work TLS port is unavailable. Choose a free port in Setup.")?;
    WorkstationRuntime::register(h, &proof, services, socket, SignIn::Automatic, images).map_err(
        |_| "Work registration failed. Check the TLS identity, local policy and recovery journal.",
    )
}
fn measurement_result<T>(
    proof: Result<T>,
    closed: bool,
    restored: bool,
) -> std::result::Result<T, &'static str> {
    if !restored {
        let stage = if proof.is_err() {
            "measurement_and_restore_err"
        } else if !closed {
            "close_and_restore_err"
        } else {
            "restore_err"
        };
        tracing::warn!(stage, reason = RECOVER, "Work startup recovery incomplete");
        return Err(RECOVER);
    }
    let proof = proof.map_err(|err| {
        let reason = measurement_reason(&err);
        tracing::warn!(
            stage = "measurement_err",
            reason,
            "Work startup measurement failed"
        );
        reason
    })?;
    if !closed {
        tracing::warn!(
            stage = "close_err",
            reason = RECOVER,
            "Work startup close unconfirmed"
        );
        return Err(RECOVER);
    }
    Ok(proof)
}

fn measure(d: &mut impl ChildDesktop, services: &WindowsServices) -> Result<IsolationEvidence> {
    let started = Instant::now();
    let step = |stage: &'static str| {
        tracing::warn!(
            stage,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Work startup measurement step failed"
        );
        Unavailable
    };
    let link = &services.worker;
    let pair = d.connect(1).inspect_err(|err| {
        tracing::warn!(
            stage = "connect_err",
            reason = RefusalReason::from_error(err)
                .map(RefusalReason::code)
                .unwrap_or("unspecified"),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Work startup measurement step failed"
        );
    })?;
    let pin = d
        .pinned_worker(1)
        .map_err(|_| step("pin_err"))?
        .ok_or_else(|| step("pin_missing"))?;
    let session = ProviderSession {
        generation: 1,
        identity: pin.target.clone(),
    };
    let first = link.observe(&session).map_err(|_| step("observe1_err"))?;
    require(first.session == pin && d.recheck(1).map_err(|_| step("recheck1_err"))? == pair)
        .map_err(|_| step("session_mismatch1"))?;
    let verified = first.verify().map_err(|_| step("verify_err"))?;
    let probe = link
        .call(
            &session,
            Operation::Desktop {
                app: services.desktop_id,
                generation: session.generation,
            },
            &|| services.active(),
        )
        .map_err(|_| step("desktop_probe_err"))?;
    services.desktop_verified.store(
        matches!(probe, Answer::Frame(n) if n != 0),
        Ordering::Release,
    );
    let next = link.observe(&session).map_err(|_| step("observe2_err"))?;
    verified
        .revalidate(&next)
        .map_err(|_| step("revalidate_err"))?;
    require(
        d.recheck(1).map_err(|_| step("recheck2_err"))? == pair
            && d.pinned_worker(1).map_err(|_| step("pin2_err"))?.as_ref() == Some(&pin),
    )
    .map_err(|_| step("session_mismatch2"))?;
    Ok(next)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_writers_of_one_setup_revision_have_exactly_one_winner() {
        let fixture = crate::state::test_support::Fixture::new();
        let host = &fixture.host;
        let gate = std::sync::Barrier::new(2);
        // Exercise the same writer guard without requiring an elevated
        // test process to own the disposable profile as Administrators.
        let save = |port| {
            gate.wait();
            let _guard = claim_setup(host, Some(0))?;
            setup::save_provisioning(
                &host.directory,
                &WorkstationProvisioning {
                    port,
                    ..Default::default()
                },
            )
            .unwrap();
            next_revision(&host.work_setup)?;
            Ok::<_, &'static str>(port)
        };
        let (a, b) = std::thread::scope(|scope| {
            let other = scope.spawn(|| save(55422));
            let local = save(55423);
            (other.join().unwrap(), local)
        });
        let winner = match (a, b) {
            (Ok(port), Err(STALE_SETUP)) | (Err(STALE_SETUP), Ok(port)) => port,
            _ => panic!("expected exactly one accepted save"),
        };
        assert_eq!(provisioning_revision(host), 1);
        assert!(matches!(claim_setup(host, Some(0)), Err(STALE_SETUP)));
        assert_eq!(
            setup::load_provisioning(&host.directory)
                .unwrap()
                .unwrap()
                .port,
            winner
        );
        assert!(claim_setup(host, Some(1)).is_ok());
        assert!(claim_setup(host, None).is_ok());
    }
    #[test]
    fn cleanup_preserves_the_original_failure_when_restoration_is_confirmed() {
        for closed in [false, true] {
            assert_eq!(
                measurement_result::<()>(Err(Unavailable), closed, true),
                Err(MEASURE)
            );
            assert_eq!(
                measurement_result::<()>(Err(Unavailable), closed, false),
                Err(RECOVER)
            );
        }
        assert_eq!(measurement_result(Ok(()), false, true), Err(RECOVER));
        assert_eq!(measurement_result(Ok(()), true, true), Ok(()));
    }
    #[test]
    fn owner_refusals_select_the_failed_check_without_masking_uncertain_cleanup() {
        use RefusalReason::*;
        use StartupBlocker::*;
        let path = Path::new("workstation-owner-blocker-test");
        for (reason, message, row) in [
            (OwnerConsole, OWNER_CONSOLE, Provider),
            (OwnerControl, OWNER_CONTROL, Provider),
            (OwnerSignIn, OWNER_SIGN_IN, Provider),
            (OwnerIdentity, OWNER_IDENTITY, Isolation),
            (OwnerRedirection, OWNER_REDIRECTION, Isolation),
            (OwnerPlayback, OWNER_PLAYBACK, Audio),
            (OwnerMicrophone, OWNER_MICROPHONE, Microphone),
            (ChildMicrophone, CHILD_MICROPHONE, Microphone),
            (OwnerSecurityKey, OWNER_SECURITY_KEY, Isolation),
        ] {
            let proof = Err::<(), _>(reason.into_error());
            assert_eq!(measurement_result(proof.clone(), false, true), Err(message));
            assert_eq!(measurement_result(proof, true, false), Err(RECOVER));
            report(path, message);
            assert_eq!(blocker(path), Some(row));
        }
        report(path, DISABLED);
    }

    #[test]
    fn measurement_result_maps_typed_refusal_reasons_to_actionable_messages() {
        assert_eq!(
            measurement_result::<()>(
                Err(RefusalReason::ClipboardHistory.into_error()),
                true,
                true
            ),
            Err(CLIPBOARD_HISTORY)
        );
        assert_eq!(
            measurement_result::<()>(
                Err(RefusalReason::ClipboardRoaming.into_error()),
                true,
                true
            ),
            Err(CLIPBOARD_ROAMING)
        );
        assert_eq!(
            measurement_result::<()>(
                Err(RefusalReason::ClipboardPrivacy.into_error()),
                true,
                true
            ),
            Err(CLIPBOARD_PRIVACY)
        );
        assert_eq!(
            measurement_result::<()>(Err(RefusalReason::ChildAudio.into_error()), true, true),
            Err(CHILD_AUDIO)
        );
        assert_eq!(
            measurement_result::<()>(Err(RefusalReason::ChildDesktop.into_error()), true, true),
            Err(CHILD_DESKTOP)
        );
        let dir = std::path::Path::new("workstation-blocker-test");
        report(dir, DISABLED);
        assert_eq!(blocker(dir), None);
        report(dir, CLIPBOARD_HISTORY);
        assert_eq!(blocker(dir), Some(StartupBlocker::Clipboard));
        report(dir, CHILD_AUDIO);
        assert_eq!(blocker(dir), Some(StartupBlocker::Audio));
        report(dir, CHILD_DESKTOP);
        assert_eq!(blocker(dir), Some(StartupBlocker::Isolation));
        report(dir, SIGN_OUT);
        assert_eq!(blocker(dir), Some(StartupBlocker::Provider));
        report(dir, DISABLED);
    }

    #[derive(Default)]
    struct Closed(AtomicBool);
    impl BrowserPeers for Closed {
        fn signal(&self, _: u64, _: BrowserSession, _: &Value) -> anyhow::Result<Option<Value>> {
            panic!("unbound browser")
        }
        fn pending(&self, _: &Attachment) -> bool {
            false
        }
        fn video(&self, _: &Attachment, _: &AccessUnit) -> bool {
            panic!("unbound video")
        }
        fn close(&self, _: u64) {}
        fn interrupt(&self) {
            self.0.store(true, Ordering::Release)
        }
    }
    #[test]
    fn windows_services_require_a_live_supervisor_and_keep_unowned_recovery_pending() {
        let peers = Arc::new(Closed::default());
        let provider = provider(Weak::new(), false, false, 1, Approved::new(), peers.clone());
        let session = ProviderSession {
            generation: 1,
            identity: butterpollo_session::workstation::SessionIdentity {
                provider: "native child session".into(),
                session_id: 1,
                account: "unverified".into(),
                logon_id: 1,
                desktop: r"WinSta0\Default".into(),
                worker_pid: std::process::id(),
                worker_created: 1,
            },
        };
        assert!(provider.observe(&session).is_err());
        assert!(provider.inventory(&session).is_err());
        assert!(
            provider
                .first_frame(&session, PresentationId::new())
                .is_err()
        );
        assert!(provider.revision(&session).is_err());
        assert!(provider.approved().is_none());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut reader = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let connection = Arc::new(listener.accept().unwrap().0);
        provider
            .sockets
            .lock()
            .unwrap()
            .push(Arc::downgrade(&connection));
        let guard = provider.observed.lock().unwrap();
        provider.interrupt();
        assert!(peers.0.load(Ordering::Acquire));
        assert_eq!(std::io::Read::read(&mut reader, &mut [0u8; 1]).unwrap(), 0);
        drop(guard);
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let mut j = RecoveryJournalV2::open(&dir).unwrap();
        let mut unowned = desktop(1);
        unowned.owner = "different-owner".into();
        j.prepare(1, vec![unowned]).unwrap();
        assert!(j.unwind(0, &provider).is_err());
        assert_eq!(RecoveryJournalV2::open(&dir).unwrap().checkpoint(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn policy_cannot_supply_isolation_credentials_or_duplicate_approvals() {
        let mut p = serde_json::json!({"enabled":true,"port":55421,"applications":[{"id":1,"path":"C:\\Work\\app.exe"}]});
        let parses = |v: &Value| {
            WorkstationProvisioning::parse_json(&serde_json::to_vec(v).unwrap()).is_ok()
        };
        assert!(parses(&p));
        p["evidence"] = true.into();
        assert!(!parses(&p));
        p.as_object_mut().unwrap().remove("evidence");
        let duplicate = p["applications"][0].clone();
        p["applications"].as_array_mut().unwrap().push(duplicate);
        assert!(!parses(&p));
        assert!(WorkstationProvisioning::parse_json(&[0; setup::MAX_POLICY_BYTES + 1]).is_err());
    }

    #[test]
    fn cleanup_pending_detects_persisted_recovery_journal_even_when_disabled_and_unregistered() {
        let fixture = crate::state::test_support::Fixture::new();
        let host = &fixture.host;
        assert_eq!(readiness(&host.directory), DISABLED);
        assert!(host.work_runtime.get().is_none());

        // Absent journal: returns false and must NOT create a journal file on disk.
        let journal_path = host.directory.join("workstation-recovery-v2.json");
        assert!(!journal_path.exists());
        assert!(!cleanup_pending_at(&host.directory));
        assert!(!host.workstation_busy());
        assert!(!journal_path.exists());

        // Persisted non-empty journal: both cleanup_pending_at and Host::workstation_busy()
        // return true even when readiness == DISABLED and no WorkstationRuntime is registered.
        let mut journal = RecoveryJournalV2::open(&host.directory).unwrap();
        journal.prepare(1, vec![desktop(1)]).unwrap();
        assert!(journal_path.exists());
        assert_eq!(readiness(&host.directory), DISABLED);
        assert!(cleanup_pending_at(&host.directory));
        assert!(host.workstation_busy());

        // Once unwound/empty, both return false again.
        struct NoopRecovery;
        impl crate::workstation::recovery::Recovery for NoopRecovery {
            fn restore_if_owned(
                &self,
                _: &crate::workstation::recovery::Mutation,
            ) -> anyhow::Result<crate::workstation::recovery::Outcome> {
                Ok(crate::workstation::recovery::Outcome::Restored)
            }
        }
        journal.unwind(0, &NoopRecovery).unwrap();
        assert_eq!(journal.checkpoint(), 0);
        assert!(!cleanup_pending_at(&host.directory));
        assert!(!host.workstation_busy());

        // Unparseable/corrupt journal on disk: fail closed (true).
        std::fs::write(&journal_path, b"{not-valid-json").unwrap();
        assert!(cleanup_pending_at(&host.directory));
        assert!(host.workstation_busy());
    }
}
