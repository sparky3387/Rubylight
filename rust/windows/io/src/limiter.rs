//! Stream-owned limiter transactions. Durable originals precede every mutation.
use crate::rtss;
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use butterpollo_media_policy::framegen::{Policy, Provider, Rate};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

mod follow;
pub mod hooks;
mod sign_in;

use follow::{
    Follow, change_clamped, change_followed, next_follow, queue_clamp_enabled, sync_flags,
};
pub use follow::{
    display_read_due, follow_display, follow_queue_clamp, following, pending_sign_in,
    queue_clamping,
};
#[cfg(test)]
use follow::{follows, no_limit, wanted_change};
use sign_in::{PendingSignIn, defer_retarget_sign_in, retarget_pending, status_message};
pub use sign_in::{SignInApply, try_apply_pending_sign_in};

#[derive(Clone, Serialize, Deserialize)]
struct RtssChange {
    root: PathBuf,
    before: BTreeMap<String, Option<u32>>,
    applied: BTreeMap<String, Option<u32>>,
    disabled: bool,
    /// What this host gave RTSS in place of `applied` while the stream's display was too
    /// slow for the cap ([`follow_display`]). A profile that holds these is the host's
    /// doing as well, so restoring replaces them like `applied`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stood_down: Option<BTreeMap<String, Option<u32>>>,
    /// Dynamic queue-clamp rate this host gave RTSS in place of `applied`
    /// ([`follow_queue_clamp`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clamped: Option<BTreeMap<String, Option<u32>>>,
    /// Previously live queue-clamp rate retained in the recovery journal while a new clamp or
    /// stand-down is being applied to RTSS, so a failed write or crash mid-transition still
    /// recognizes the profile value as host-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_clamped: Option<BTreeMap<String, Option<u32>>>,
}
fn default_value(key: &str) -> u32 {
    u32::from(key == "LimitDenominator")
}

fn values_match(
    key: &str,
    current: &BTreeMap<String, Option<u32>>,
    expected: &BTreeMap<String, Option<u32>>,
) -> bool {
    let expected_val = match expected.get(key) {
        Some(Some(val)) => *val,
        Some(None) => default_value(key),
        None => return false,
    };
    if matches!(key, "Limit" | "LimitDenominator") {
        let cur_limit = current
            .get("Limit")
            .copied()
            .flatten()
            .unwrap_or_else(|| default_value("Limit"));
        let cur_denom = current
            .get("LimitDenominator")
            .copied()
            .flatten()
            .unwrap_or_else(|| default_value("LimitDenominator"));
        let exp_limit = expected
            .get("Limit")
            .copied()
            .flatten()
            .unwrap_or_else(|| default_value("Limit"));
        let exp_denom = expected
            .get("LimitDenominator")
            .copied()
            .flatten()
            .unwrap_or_else(|| default_value("LimitDenominator"));
        return rtss::equivalent_cap(cur_limit, cur_denom, exp_limit, exp_denom);
    }
    let current_val = current
        .get(key)
        .copied()
        .flatten()
        .unwrap_or_else(|| default_value(key));
    current_val == expected_val
}

impl RtssChange {
    /// Whether the profile's `key` still holds a value this host wrote. A user's edit made
    /// after it takes precedence. Equivalent rational caps (`2997/25` vs `11988/100`) and
    /// omitted RTSS defaults (`LimitDenominator=1`, `Limit=0`, `SyncLimiter=0`) still match.
    fn ours(&self, key: &str, current: &BTreeMap<String, Option<u32>>) -> bool {
        values_match(key, current, &self.applied)
            || self
                .stood_down
                .as_ref()
                .is_some_and(|values| values_match(key, current, values))
            || self
                .clamped
                .as_ref()
                .is_some_and(|values| values_match(key, current, values))
            || self
                .previous_clamped
                .as_ref()
                .is_some_and(|values| values_match(key, current, values))
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
struct Journal {
    version: u32,
    rtss: Option<RtssChange>,
    /// NVIDIA driver profile changes a 2.6 host journalled. 3.0 cannot restore
    /// them, but must not lose track of them silently; see `take_stale_nvidia`.
    #[serde(default)]
    nvidia: Vec<Json>,
}
#[derive(Default)]
struct State {
    users: usize,
    active: String,
    rate: Option<Rate>,
    directory: PathBuf,
    process: Option<(PathBuf, crate::process::Process)>,
    message: String,
    /// The automatic cap [`follow_display`] takes off and puts back.
    follow: Option<Follow>,
    /// Set once more than one stream overlaps the active lease and held until the
    /// last stream drops, even for explicit caps that have no [`Follow`] state.
    shared: bool,
    /// Monotonic token incremented when a lease opens or closes.
    lease_gen: u64,
    /// Monotonic token for single-stream live retargeting (`retarget_rate`).
    retarget_gen: u64,
    /// `true` while a `retarget_rate` worker is executing RTSS I/O outside [`state()`].
    retarget_busy: bool,
    /// RTSS cap deferred because the stream started before a Windows user signed in.
    pending_sign_in: Option<PendingSignIn>,
}
fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}
/// Serializes slow RTSS process/pipe transitions in `Lease::acquire`, `Lease::drop`, and
/// `retarget_rate` without holding [`state()`] across external I/O. Lock order is strictly
/// `rtss_op()` -> `state()`, never the reverse.
fn rtss_op() -> &'static Mutex<()> {
    static OP: OnceLock<Mutex<()>> = OnceLock::new();
    OP.get_or_init(|| Mutex::new(()))
}
fn follow_for(root: &Path, rate: Rate, follows_display: bool, clamp_on: bool) -> Option<Follow> {
    (follows_display || clamp_on).then(|| Follow {
        id: next_follow(),
        root: root.to_path_buf(),
        rate,
        follows_display,
        standing_down: false,
        queue_clamp: clamp_on,
        clamped_rate: None,
        changing: false,
        failed: false,
        shared: false,
    })
}
fn clone_follow(follow: &Follow) -> Follow {
    Follow {
        id: follow.id,
        root: follow.root.clone(),
        rate: follow.rate,
        follows_display: follow.follows_display,
        standing_down: follow.standing_down,
        queue_clamp: follow.queue_clamp,
        clamped_rate: follow.clamped_rate,
        changing: follow.changing,
        failed: follow.failed,
        shared: follow.shared,
    }
}
fn path(directory: &Path) -> PathBuf {
    directory.join("frame-limiter-recovery.json")
}
fn load(directory: &Path) -> Result<Journal> {
    match std::fs::metadata(path(directory)) {
        Ok(m) if m.len() <= 1024 * 1024 => {
            let j: Journal = serde_json::from_slice(&std::fs::read(path(directory))?)?;
            if j.version != 1 {
                bail!("unsupported frame limiter recovery version");
            }
            Ok(j)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal {
            version: 1,
            ..Default::default()
        }),
        _ => bail!("frame limiter recovery is unreadable or exceeds its size limit"),
    }
}
fn persist(directory: &Path, journal: &Journal) -> Result<()> {
    hooks::persist_json(&path(directory), journal)
}
/// The NVIDIA driver settings a 2.6 host changed for a stream and, after a
/// crash, left in `frame-limiter-recovery.json` (a hybrid AMD and NVIDIA
/// laptop). 3.0 has no NVIDIA code to put them back, so name them for the user
/// and drop the entries, which would otherwise be retained and ignored forever.
/// The warning shows once; if the journal cannot be written it shows again at
/// the next start.
pub fn take_stale_nvidia(directory: &Path) -> Option<String> {
    let mut journal = match load(directory) {
        Ok(journal) => journal,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "frame limiter recovery journal is unreadable");
            return None;
        }
    };
    let message = stale_nvidia_warning(&journal.nvidia)?;
    journal.nvidia.clear();
    if let Err(error) = butterpollo_session::state::write_json(&path(directory), &journal) {
        tracing::warn!(error = %format!("{error:#}"), "the stale NVIDIA entries could not be removed from the recovery journal");
    }
    Some(message)
}
fn stale_nvidia_warning(entries: &[Json]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut names = Vec::new();
    for id in entries.iter().filter_map(|entry| entry["id"].as_u64()) {
        let name = match id {
            0x1083_5002 => "Max Frame Rate".to_string(),
            0x00a8_79cf => "Vertical sync".to_string(),
            0xb0d3_84c0 | 0xb0cc_0875 | 0x0005_f543 | 0x1083_5000 | 0x20d6_90f8 => {
                "Smooth Motion".to_string()
            }
            other => format!("driver setting {other:#010x}"),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let names = if names.is_empty() {
        "frame limit and vertical sync".to_string()
    } else {
        names.join(", ")
    };
    Some(format!(
        "A previous Rubylight 2.6 host stopped before it restored NVIDIA driver settings it changed for a stream ({names}). Rubylight 3.0 cannot restore them. Open NVIDIA Control Panel, Manage 3D settings, and reset the Global profile and the butterpollo.exe program profile."
    ))
}
/// Also used by the Rust crash watcher. Failures leave the journal intact.
pub fn recover(directory: &Path) -> Result<()> {
    restore(directory, &mut None, false)
}
fn restore_live_rtss(
    root: &Path,
    original_disabled: bool,
    restore_values: &BTreeMap<String, Option<u32>>,
) -> Result<()> {
    let before = rtss::wait_ready(root).context("ask RTSS for its state before restoring")?;
    let disabled = if before.flags & 4 == 0 {
        Some(original_disabled)
    } else {
        None
    };
    let restored = rtss::apply(root, restore_values, disabled)
        .context("give RTSS its original frame limit")?;
    let unsupported = confirmed(restore_values, &restored.values, false)
        .map_err(|key| anyhow::anyhow!("RTSS did not confirm restoration of {key}"))?;
    warn_unsupported(&unsupported);
    if disabled.is_some() && (restored.flags & 4 != 0) != original_disabled {
        bail!("RTSS did not restore its original enable state");
    }
    Ok(())
}
/// Restores a host-started RTSS process: on healthy teardown (`!force_stop`),
/// try restoring the live profile through the SDK so transient stream churn
/// keeps RTSS warm and cleanly restored instead of killing and cold-restarting
/// it. If RTSS is unhealthy, unconfirmed, or `force_stop` is set, close the
/// owned process; the profile on disk is already restored.
fn restore_owned_process(
    available: bool,
    alive: bool,
    force_stop: bool,
    restore_live: impl FnOnce() -> Result<()>,
    stop_owned: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if !alive {
        return Ok(false);
    }
    if !force_stop && available {
        match restore_live() {
            Ok(()) => return Ok(true),
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "host-started RTSS did not confirm restoration cleanly; closing it"
                );
            }
        }
    }
    stop_owned()?;
    Ok(false)
}
/// `owned`: the RTSS this host started for the stream. When healthy, restore
/// its live profile via the SDK and retain ownership across transient stream
/// churn; otherwise stop it after restoring the durable profile on disk.
fn restore(
    directory: &Path,
    owned: &mut Option<(PathBuf, crate::process::Process)>,
    force_stop_owned: bool,
) -> Result<()> {
    let mut journal = load(directory)?;
    if let Some(change) = journal.rtss.as_ref() {
        let missing_dir = rtss::is_local_path(&change.root)
            && std::fs::symlink_metadata(&change.root)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if missing_dir && !rtss::running(&change.root) {
            tracing::info!(
                root = %change.root.display(),
                "RTSS installation folder is gone; clearing stale frame limiter recovery entry"
            );
            journal.rtss = None;
            butterpollo_session::state::write_json(&path(directory), &journal)?;
            return Ok(());
        }
        let text = rtss::read(&change.root)?;
        let current = rtss::properties(&text)?;
        let mut restore = BTreeMap::new();
        // A user edit made after our application takes precedence on restore.
        for key in rtss::KEYS {
            if change.ours(key, &current) {
                restore.insert(key.into(), change.before.get(key).copied().flatten());
            }
        }
        // Restore the durable profile even if RTSS's message loop is stalled.
        // Keep the journal until the helper also confirms the live state.
        if !restore.is_empty() {
            rtss::write_profile(&change.root, &restore)?;
        }
        if owned.as_ref().is_some_and(|(root, _)| *root == change.root) {
            let alive = owned
                .as_ref()
                .and_then(|(_, process)| process.exit_code().ok().flatten())
                .is_none();
            let keep_owned = restore_owned_process(
                rtss::available(&change.root),
                alive,
                force_stop_owned,
                || restore_live_rtss(&change.root, change.disabled, &restore),
                || {
                    if let Some((_, process)) = owned.take() {
                        process
                            .stop()
                            .context("close the RTSS started for the stream")?;
                    }
                    Ok(())
                },
            )?;
            if !keep_owned {
                owned.take();
            }
        } else if rtss::available(&change.root) {
            let _process = rtss::start(&change.root)?;
            restore_live_rtss(&change.root, change.disabled, &restore)?;
        } else if rtss::running(&change.root) {
            bail!(
                "RTSS is still running but its hooks are unavailable; retaining exclusive limiter ownership"
            );
        }
        journal.rtss = None;
        butterpollo_session::state::write_json(&path(directory), &journal)?;
    }
    Ok(())
}
/// Whether RTSS's reply (`reported`) holds each value of `wanted`: the
/// key it holds another value for, or the keys it doesn't report at all,
/// which this RTSS doesn't support (its profile file still has them, from
/// [`rtss::write_profile`]). A key originally left out (None) is RTSS's
/// default and can't be told apart. A limit RTSS states another way is the
/// same cap: 2997/25 as 11988/100, a denominator of 0 as 1, and any
/// denominator without a limit (Limit 0 is no cap). Otherwise such a
/// restoration stayed pending forever, holding the limiter at every stream.
/// An unreported `Limit` is never confirmed, and when `applying` a stream's
/// cap, neither is an unreported denominator other than 1.
fn confirmed(
    wanted: &BTreeMap<String, Option<u32>>,
    reported: &BTreeMap<String, Option<u32>>,
    applying: bool,
) -> std::result::Result<Vec<String>, String> {
    let value = |map: &BTreeMap<String, Option<u32>>, key: &str| map.get(key).copied().flatten();
    let same_cap = || {
        let (Some(limit), Some(denominator)) = (
            value(reported, "Limit"),
            value(reported, "LimitDenominator"),
        ) else {
            return false;
        };
        let wanted_limit = match wanted.get("Limit") {
            Some(wanted) => wanted.unwrap_or(0),
            None => limit,
        };
        let wanted_denominator = match wanted.get("LimitDenominator") {
            Some(wanted) => wanted.unwrap_or(1),
            None => denominator,
        };
        rtss::equivalent_cap(limit, denominator, wanted_limit, wanted_denominator)
    };
    let mut unsupported = Vec::new();
    for (key, want) in wanted {
        let Some(want) = *want else { continue };
        match value(reported, key) {
            // No cap is confirmed without the limit itself, and a stream's
            // fractional cap not without its denominator: RTSS could be
            // holding 2997 fps for 29.97.
            None if key == "Limit" => return Err(key.clone()),
            None if applying && key == "LimitDenominator" && want.max(1) != 1 => {
                return Err(key.clone());
            }
            None => unsupported.push(key.clone()),
            Some(got) if got == want => {}
            Some(_) if matches!(key.as_str(), "Limit" | "LimitDenominator") && same_cap() => {}
            Some(_) => return Err(key.clone()),
        }
    }
    Ok(unsupported)
}
/// Says once per host start which keys this RTSS doesn't report
/// ([`confirmed`]).
fn warn_unsupported(keys: &[String]) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !keys.is_empty() && !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            keys = keys.join(", "),
            "this RTSS does not report these frame limiter settings, so Rubylight sets them in its Global profile but cannot confirm them live; RTSS 7.3.7 or newer reports them"
        );
    }
}
/// What the console says when a stream's cap went to RTSS but RTSS didn't
/// report `keys` back ([`confirmed`]).
fn unconfirmed_message(keys: &[String]) -> String {
    format!(
        "RTSS does not report {}, so Rubylight could not confirm them; RTSS 7.3.7 or newer reports them",
        keys.join(", ")
    )
}
/// Whether a stream that ends up with no limiter provider is a fault worth a
/// warning in the host log: the user asked for a cap (`frame_limiter_enable`,
/// or RTSS by name) or a provider failed. `frame_limiter_provider = none`
/// turns limiting off on purpose, and the automatic virtual-display cap on a
/// host without RTSS simply stays off; both are quiet, as the console's
/// warning ([`limiter_warning`]) already is.
fn missing_provider_is_a_fault(explicit: bool, provider: Provider, error: &str) -> bool {
    provider != Provider::None && (explicit || provider == Provider::Rtss || !error.is_empty())
}
/// Whether the configured limiter can apply a cap now: RTSS is installed.
pub fn provider_usable(config: &Config) -> bool {
    rtss::available(&rtss::root(config))
}
/// Says once per host run, not once per launch, that a virtual display's automatic cap needs
/// RTSS. The host keeps that cap off instead ([`Policy::with_provider_available`]); a cap the
/// user asked for still says on every stream that it was not applied.
pub fn warn_automatic_cap_needs_rtss_once(_config: &Config) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            "the virtual display's automatic frame limit needs RivaTuner Statistics Server (RTSS), which is not installed, so games on it run uncapped; install RTSS to cap them at the stream's frame rate"
        );
    }
}
/// `explicit`: the user asked for a cap ("Limit every stream" or a named
/// provider), rather than the automatic virtual-display limit, which simply
/// stays off on a host without RTSS.
fn limiter_warning(
    enabled: bool,
    explicit: bool,
    active: &str,
    error: &str,
    rates: (Option<Rate>, Option<Rate>),
) -> Option<String> {
    if !enabled && rates.1.is_none() {
        return None;
    }
    if active == "none" || active.is_empty() {
        if error.is_empty() && !explicit {
            return None;
        }
        let cause = if error.is_empty() {
            String::new()
        } else {
            format!(" ({error})")
        };
        Some(format!(
            "Frame limiter not applied: no usable RTSS{cause}. Game frame pacing may be uneven; install RTSS or set an in-game frame limit."
        ))
    } else if !error.is_empty() {
        Some(format!(
            "Frame limiter settings were not fully applied ({error}). Check RTSS before relying on the requested cap."
        ))
    } else if let Some(rate) = rates.1
        && rates.0 != rates.1
    {
        Some(if rates.0.is_some() {
            format!(
                "Another stream owns the frame limiter at {rate} fps; this session did not apply its requested cap. Match the other stream or disconnect it before changing the global limit."
            )
        } else {
            format!(
                "Another stream's {rate} fps frame limit also applies to games in this session. Disconnect that stream to remove the cap."
            )
        })
    } else {
        None
    }
}

/// Warning describing the active frame limiter state for a stream with `policy`.
/// Returns `None` while the limiter is cleanly deferred waiting for a Windows user to sign in.
pub fn current_warning(policy: &Policy, explicit: bool) -> Option<String> {
    let state = state().lock().unwrap();
    warning_for_state(&state, policy, explicit)
}

fn warning_for_state(state: &State, policy: &Policy, explicit: bool) -> Option<String> {
    if state.pending_sign_in.is_some() && state.message.is_empty() {
        return None;
    }
    limiter_warning(
        policy.enabled,
        policy.provider != Provider::None
            && (explicit || !policy.follows_display || policy.provider == Provider::Rtss),
        &state.active,
        &state.message,
        (policy.enabled.then_some(policy.rate), state.rate),
    )
}

pub struct Lease;
impl Lease {
    pub fn warning(&self, policy: &Policy, explicit: bool) -> Option<String> {
        current_warning(policy, explicit)
    }
    pub fn acquire(directory: &Path, config: &Config, policy: &Policy) -> Result<Self> {
        let _op = rtss_op().lock().unwrap();
        let (pending_stand_down, pending_clamp, external_state, process, lease_gen) = {
            let mut guard = state().lock().unwrap();
            let state = &mut *guard;
            if state.users != 0 {
                state.users += 1;
                state.shared = true;
                let undo_stand_down = state.follow.as_ref().is_some_and(|f| f.standing_down);
                let undo_clamp = !undo_stand_down
                    && state
                        .follow
                        .as_ref()
                        .is_some_and(|f| f.clamped_rate.is_some());
                if let Some(follow) = state.follow.as_mut() {
                    follow.shared = true;
                    // Invalidate any queued `follow_display`/`follow_queue_clamp` worker before releasing
                    // `state()`, and hold `shared = true` + `users > 1` so no new one spawns.
                    follow.id = next_follow();
                    follow.changing = false;
                }
                sync_flags(state);
                if !undo_stand_down && !undo_clamp {
                    return Ok(Self);
                }
                let external = State {
                    users: state.users,
                    active: state.active.clone(),
                    rate: state.rate,
                    directory: state.directory.clone(),
                    process: None,
                    message: state.message.clone(),
                    follow: state.follow.as_ref().map(clone_follow),
                    shared: state.shared,
                    lease_gen: state.lease_gen,
                    retarget_gen: state.retarget_gen,
                    retarget_busy: false,
                    pending_sign_in: None,
                };
                (
                    undo_stand_down,
                    undo_clamp,
                    Some(external),
                    None,
                    state.lease_gen,
                )
            } else {
                state.directory = directory.into();
                state.active = "none".into();
                state.rate = None;
                state.message.clear();
                state.follow = None;
                state.shared = false;
                state.pending_sign_in = None;
                state.lease_gen = state.lease_gen.wrapping_add(1);
                state.retarget_gen = state.retarget_gen.wrapping_add(1);
                state.retarget_busy = false;
                sync_flags(state);
                let process = state.process.take();
                (false, false, None, process, state.lease_gen)
            }
        };
        if let Some(mut external) = external_state {
            // Execute RTSS unstand-down / unclamp outside the global `state()` lock so telemetry
            // and `status()` readers never stall behind RTSS IPC.
            if pending_stand_down {
                change_followed(&mut external, false, None);
            } else if pending_clamp {
                change_clamped(&mut external, None);
            }
            let mut guard = state().lock().unwrap();
            if let (Some(target), Some(updated)) = (guard.follow.as_mut(), external.follow) {
                target.standing_down = updated.standing_down;
                target.clamped_rate = updated.clamped_rate;
                target.failed = updated.failed;
            }
            sync_flags(&guard);
            return Ok(Self);
        }

        let mut process = process;
        let root = rtss::root(config);
        let use_rtss = policy.enabled
            && matches!(policy.provider, Provider::Auto | Provider::Rtss)
            && rtss::available(&root);
        let clamp_on = queue_clamp_enabled(config);
        let explicit = butterpollo_media_policy::framegen::limiter_mode(config)
            == butterpollo_media_policy::framegen::LimiterMode::Always
            || !policy.follows_display;
        if let Err(error) = recover(directory) {
            if use_rtss && crate::process::is_no_signed_in_user(&error) {
                let pending =
                    PendingSignIn::new(root.clone(), policy.clone(), clamp_on, explicit, lease_gen);
                tracing::info!(
                    root = %root.display(),
                    rate = ?policy.rate.rational(),
                    "no signed-in user yet; RTSS frame limiter recovery and cap wait for sign-in"
                );
                let mut guard = state().lock().unwrap();
                guard.process = process;
                guard.active = "none".into();
                guard.rate = None;
                guard.message.clear();
                guard.follow = None;
                guard.pending_sign_in = Some(pending);
                guard.users = 1;
                sync_flags(&guard);
                return Ok(Self);
            }
            let mut guard = state().lock().unwrap();
            guard.process = process;
            guard.active = "rtss".into();
            guard.rate = None;
            guard.message = format!("{error:#}");
            tracing::warn!(error = %guard.message, "frame limiter recovery remains pending; retaining exclusive limiter ownership");
            guard.users = 1;
            sync_flags(&guard);
            return Ok(Self);
        }
        let mut journal = load(directory)?;
        if !use_rtss
            || process
                .as_ref()
                .is_some_and(|(owned_root, _)| owned_root != &root)
        {
            process.take();
        }
        let (mut active, mut rate, mut message, mut follow, mut pending_sign_in) =
            (String::from("none"), None, String::new(), None, None);
        if use_rtss {
            let applied = apply_cap(
                directory,
                &mut journal,
                &root,
                (policy.rate, policy.sync_limiter),
                &mut process,
            );
            match applied {
                Ok(unsupported) => {
                    active = "rtss".into();
                    rate = Some(policy.rate);
                    follow = follow_for(&root, policy.rate, policy.follows_display, clamp_on);
                    let version = rtss::version(&root);
                    if unsupported.is_empty() {
                        tracing::info!(rate = ?policy.rate.rational(), sync_limiter = policy.sync_limiter, rtss_version = ?version, profile_sdk = rtss::profile_sdk(version), "RTSS frame limit applied and verified");
                    } else {
                        message = unconfirmed_message(&unsupported);
                        tracing::warn!(rate = ?policy.rate.rational(), sync_limiter = policy.sync_limiter, rtss_version = ?version, profile_sdk = rtss::profile_sdk(version), "RTSS frame limit applied but not verified: {}", message);
                    }
                }
                Err(error) => {
                    let restore_failed = journal.rtss.is_some()
                        && match restore(directory, &mut process, true) {
                            Ok(()) => false,
                            Err(restore_error) => {
                                tracing::warn!(error = %format!("{restore_error:#}"), "RTSS frame limiter could not be restored after the failure");
                                true
                            }
                        };
                    if !restore_failed && crate::process::is_no_signed_in_user(&error) {
                        pending_sign_in = Some(PendingSignIn::new(
                            root.clone(),
                            policy.clone(),
                            clamp_on,
                            explicit,
                            lease_gen,
                        ));
                        tracing::info!(
                            root = %root.display(),
                            rate = ?policy.rate.rational(),
                            "no signed-in user yet; RTSS frame limiter waits for sign-in"
                        );
                    } else {
                        message = format!("{error:#}");
                        tracing::warn!(root = %root.display(), error = %message, "RTSS frame limiter could not be applied");
                        if restore_failed {
                            active = "rtss".into();
                        }
                    }
                }
            }
        }
        if active == "none" && policy.enabled && pending_sign_in.is_none() {
            if missing_provider_is_a_fault(explicit, policy.provider, &message) {
                // A user's cap that no provider can apply is a fault, but it is the same fault
                // on every launch: say it once per host run, and keep the rest at DEBUG.
                static WARNED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    tracing::debug!(provider = policy.provider.name(), rtss_root = %root.display(), rtss_available = rtss::available(&root), error = %message, "frame limiter has no available provider");
                } else {
                    tracing::warn!(provider = policy.provider.name(), rtss_root = %root.display(), rtss_available = rtss::available(&root), error = %message, "frame limiter has no available provider");
                }
            } else {
                tracing::debug!(provider = policy.provider.name(), rtss_root = %root.display(), rtss_available = rtss::available(&root), "frame limiter stays off: no provider was asked for or is available");
            }
        }
        let mut guard = state().lock().unwrap();
        guard.active = active;
        guard.rate = rate;
        guard.message = message;
        guard.follow = follow;
        guard.process = process;
        guard.pending_sign_in = pending_sign_in;
        guard.users = 1;
        sync_flags(&guard);
        Ok(Self)
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let _op = rtss_op().lock().unwrap();
        let (directory, mut process) = {
            let mut guard = state().lock().unwrap();
            let state = &mut *guard;
            state.users -= 1;
            if state.users != 0 {
                sync_flags(state);
                return;
            }
            state.follow = None;
            state.shared = false;
            state.pending_sign_in = None;
            state.lease_gen = state.lease_gen.wrapping_add(1);
            state.retarget_gen = state.retarget_gen.wrapping_add(1);
            state.retarget_busy = false;
            sync_flags(state);
            (state.directory.clone(), state.process.take())
        };
        let restored = restore(&directory, &mut process, false);
        if restored.is_ok() {
            let _ = hooks::mark_external(false);
        }
        let mut guard = state().lock().unwrap();
        let state = &mut *guard;
        state.process = process;
        match restored {
            Ok(()) => {
                state.active = "none".into();
                state.rate = None;
                state.message.clear();
            }
            Err(error) => {
                state.message = format!("{error:#}");
                tracing::warn!(error = %state.message, "frame limiter restoration remains pending");
            }
        }
    }
}
type ManagedProcess = Option<(PathBuf, crate::process::Process)>;

struct FromNoneOutcome {
    applied: Result<Vec<String>>,
    restore_failed: bool,
}

struct RetargetRequest {
    generation: u64,
    root: PathBuf,
    policy: Policy,
    clamp_on: bool,
    explicit: bool,
}

enum RetargetWork {
    NotifyOnly,
    ActiveRtss {
        directory: PathBuf,
    },
    FromNone {
        directory: PathBuf,
        process: ManagedProcess,
        lease_gen: u64,
    },
}

struct RetargetOps<Avail, StandDown, RetargetCap, ApplyFromNone> {
    rtss_available: Avail,
    stand_down: StandDown,
    retarget_cap: RetargetCap,
    apply_from_none: ApplyFromNone,
}

fn begin_retarget(
    state: &mut State,
    root: &Path,
    policy: &Policy,
    clamp_on: bool,
    explicit: bool,
) -> Option<u64> {
    if state.users != 1
        || state.shared
        || state.follow.as_ref().is_some_and(|follow| follow.shared)
        || (state.active != "rtss" && state.active != "none")
    {
        return None;
    }
    if retarget_pending(state, root.to_path_buf(), policy, clamp_on, explicit, None) {
        return None;
    }
    if !state.retarget_busy
        && state.active == "rtss"
        && policy.enabled
        && matches!(policy.provider, Provider::Auto | Provider::Rtss)
        && state.rate == Some(policy.rate)
        && state.follow.as_ref().is_none_or(|follow| {
            !follow.standing_down
                && !follow.changing
                && follow.clamped_rate.is_none()
                && follow.follows_display == policy.follows_display
        })
    {
        // Cancel any older queued retarget worker before taking the no-op shortcut.
        state.retarget_gen = state.retarget_gen.wrapping_add(1);
        return None;
    }
    state.retarget_gen = state.retarget_gen.wrapping_add(1);
    Some(state.retarget_gen)
}

fn run_retarget_worker<Avail, StandDown, RetargetCap, ApplyFromNone>(
    state_lock: &Mutex<State>,
    op_lock: &Mutex<()>,
    request: RetargetRequest,
    ops: RetargetOps<Avail, StandDown, RetargetCap, ApplyFromNone>,
    on_done: impl FnOnce(),
) where
    Avail: FnOnce(&Path) -> bool,
    StandDown: FnOnce(&Path, &Path) -> Result<()>,
    RetargetCap: FnOnce(&Path, &Path, (Rate, u32)) -> Result<Vec<String>>,
    ApplyFromNone:
        FnOnce(&Path, &Path, (Rate, u32), &mut ManagedProcess) -> Option<FromNoneOutcome>,
{
    let RetargetRequest {
        generation,
        root,
        policy,
        clamp_on,
        explicit,
    } = request;
    let enabled = policy.enabled;
    let provider = policy.provider;
    let rate = policy.rate;
    let sync_limiter = policy.sync_limiter;
    let follows_display = policy.follows_display;
    let should_notify = {
        let _op = op_lock.lock().unwrap();
        let rtss_available = (ops.rtss_available)(&root);
        let use_rtss =
            enabled && matches!(provider, Provider::Auto | Provider::Rtss) && rtss_available;
        let action = {
            let mut guard = state_lock.lock().unwrap();
            let state = &mut *guard;
            if state.users == 0 || state.retarget_gen != generation {
                None
            } else if state.users != 1
                || state.shared
                || state.follow.as_ref().is_some_and(|follow| follow.shared)
                || retarget_pending(
                    state,
                    root.clone(),
                    &policy,
                    clamp_on,
                    explicit,
                    Some(rtss_available),
                )
            {
                Some(RetargetWork::NotifyOnly)
            } else if state.active == "rtss" {
                state.retarget_busy = true;
                if let Some(follow) = state.follow.as_mut() {
                    follow.id = next_follow();
                    follow.changing = true;
                }
                Some(RetargetWork::ActiveRtss {
                    directory: state.directory.clone(),
                })
            } else if state.active == "none" && use_rtss {
                state.retarget_busy = true;
                Some(RetargetWork::FromNone {
                    directory: state.directory.clone(),
                    process: state.process.take(),
                    lease_gen: state.lease_gen,
                })
            } else {
                Some(RetargetWork::NotifyOnly)
            }
        };
        match action {
            None => false,
            Some(RetargetWork::NotifyOnly) => true,
            Some(RetargetWork::ActiveRtss { directory }) => {
                if !use_rtss {
                    let result = (ops.stand_down)(&directory, &root);
                    let mut guard = state_lock.lock().unwrap();
                    let state = &mut *guard;
                    state.retarget_busy = false;
                    match result {
                        Ok(()) => {
                            state.rate = None;
                            state.message.clear();
                            state.follow = None;
                            sync_flags(state);
                            tracing::info!("RTSS frame limiter stood down after live mode change");
                        }
                        Err(error) => {
                            if let Some(follow) = state.follow.as_mut() {
                                follow.changing = false;
                            }
                            tracing::warn!(
                                error = %format!("{error:#}"),
                                "RTSS frame limiter could not stand down after live mode change"
                            );
                        }
                    }
                } else {
                    let result = (ops.retarget_cap)(&directory, &root, (rate, sync_limiter));
                    let mut guard = state_lock.lock().unwrap();
                    let state = &mut *guard;
                    state.retarget_busy = false;
                    match result {
                        Ok(unsupported) => {
                            state.rate = Some(rate);
                            state.message = if unsupported.is_empty() {
                                String::new()
                            } else {
                                unconfirmed_message(&unsupported)
                            };
                            state.follow = follow_for(&root, rate, follows_display, clamp_on);
                            sync_flags(state);
                            tracing::info!(
                                rate = ?rate.rational(),
                                sync_limiter,
                                "RTSS frame limit retargeted after live FPS change"
                            );
                        }
                        Err(error) => {
                            if let Some(follow) = state.follow.as_mut() {
                                follow.changing = false;
                            }
                            tracing::warn!(
                                rate = ?rate.rational(),
                                error = %format!("{error:#}"),
                                "RTSS frame limiter could not retarget after live FPS change"
                            );
                        }
                    }
                }
                true
            }
            Some(RetargetWork::FromNone {
                directory,
                mut process,
                lease_gen,
            }) => {
                let applied =
                    (ops.apply_from_none)(&directory, &root, (rate, sync_limiter), &mut process);
                let mut guard = state_lock.lock().unwrap();
                let state = &mut *guard;
                state.retarget_busy = false;
                state.process = process;
                if let Some(FromNoneOutcome {
                    applied,
                    restore_failed,
                }) = applied
                {
                    match applied {
                        Ok(unsupported) => {
                            state.active = "rtss".into();
                            state.rate = Some(rate);
                            state.message = if unsupported.is_empty() {
                                String::new()
                            } else {
                                unconfirmed_message(&unsupported)
                            };
                            state.follow = follow_for(&root, rate, follows_display, clamp_on);
                            state.pending_sign_in = None;
                            sync_flags(state);
                            tracing::info!(
                                rate = ?rate.rational(),
                                sync_limiter,
                                "RTSS frame limit applied after live FPS change"
                            );
                        }
                        Err(error)
                            if !restore_failed && crate::process::is_no_signed_in_user(&error) =>
                        {
                            defer_retarget_sign_in(
                                state, lease_gen, root, policy, clamp_on, explicit,
                            );
                        }
                        Err(error) => {
                            state.message = format!("{error:#}");
                            if restore_failed {
                                state.active = "rtss".into();
                                state.rate = None;
                            }
                            sync_flags(state);
                            tracing::warn!(
                                rate = ?rate.rational(),
                                restore_failed,
                                error = %state.message,
                                "RTSS frame limiter could not be applied after live FPS change"
                            );
                        }
                    }
                }
                true
            }
        }
    };
    if should_notify {
        on_done();
    }
}

fn apply_cap_from_none(
    directory: &Path,
    root: &Path,
    cap: (Rate, u32),
    process: &mut ManagedProcess,
) -> Option<FromNoneOutcome> {
    let Ok(mut journal) = load(directory) else {
        return None;
    };
    if journal.rtss.is_some() {
        return None;
    }
    let applied = apply_cap(directory, &mut journal, root, cap, process);
    let restore_failed =
        applied.is_err() && journal.rtss.is_some() && restore(directory, process, true).is_err();
    Some(FromNoneOutcome {
        applied,
        restore_failed,
    })
}

/// Retarget an active single-stream RTSS frame limit after a live stream FPS or mode change.
/// Runs asynchronously on a worker thread so the encode loop never stalls on RTSS IPC, then
/// invokes `on_done` after releasing all limiter locks so callers can refresh warnings.
pub fn retarget_rate(config: &Config, policy: &Policy, on_done: impl FnOnce() + Send + 'static) {
    let clamp_on = queue_clamp_enabled(config);
    let root = rtss::root(config);
    let policy = policy.clone();
    let explicit = butterpollo_media_policy::framegen::limiter_mode(config)
        == butterpollo_media_policy::framegen::LimiterMode::Always
        || !policy.follows_display;
    let generation = {
        let mut state = state().lock().unwrap();
        begin_retarget(&mut state, &root, &policy, clamp_on, explicit)
    };
    let Some(generation) = generation else {
        on_done();
        return;
    };
    let request = RetargetRequest {
        generation,
        root,
        policy,
        clamp_on,
        explicit,
    };
    let spawned = std::thread::Builder::new()
        .name("limiter-retarget".into())
        .spawn(move || {
            run_retarget_worker(
                state(),
                rtss_op(),
                request,
                RetargetOps {
                    rtss_available: rtss::available,
                    stand_down: stand_down_for_retarget,
                    retarget_cap: apply_retarget_cap,
                    apply_from_none: apply_cap_from_none,
                },
                on_done,
            );
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "the frame limiter could not retarget: no thread");
    }
}
fn apply_retarget_cap(
    directory: &Path,
    root: &Path,
    (rate, sync_limiter): (Rate, u32),
) -> Result<Vec<String>> {
    let mut journal = load(directory)?;
    let Some(change) = journal.rtss.as_mut().filter(|change| change.root == root) else {
        bail!("the stream's frame limit is no longer in the recovery journal");
    };
    let current = rtss::properties(&rtss::read(root)?)?;
    let (numerator, denominator) = rate.rational();
    let wanted: BTreeMap<String, Option<u32>> = BTreeMap::from([
        ("Limit".into(), Some(numerator)),
        ("LimitDenominator".into(), Some(denominator)),
        ("SyncLimiter".into(), Some(sync_limiter)),
    ]);
    if let Some(key) = wanted.keys().find(|key| !change.ours(key, &current)) {
        bail!("RTSS's {key} was changed during the stream");
    }
    // Keep the previously live cap in `previous_clamped` until RTSS confirms the new cap so
    // a crash or failed write mid-transition still recognizes both caps as host-owned.
    change.previous_clamped = change
        .clamped
        .take()
        .or_else(|| Some(change.applied.clone()));
    change.applied = wanted.clone();
    persist(directory, &journal)?;
    let reply = rtss::apply(root, &wanted, Some(false))?;
    if reply.flags & 4 != 0 {
        bail!("RTSS did not confirm the requested rational frame limit");
    }
    let unsupported = confirmed(&wanted, &reply.values, true)
        .map_err(|key| anyhow::anyhow!("RTSS did not confirm {key}"))?;
    warn_unsupported(&unsupported);
    if let Some(change) = journal.rtss.as_mut() {
        let pruned = change.stood_down.take().is_some()
            | change.clamped.take().is_some()
            | change.previous_clamped.take().is_some();
        if pruned {
            let _ = persist(directory, &journal);
        }
    }
    Ok(unsupported)
}
fn stand_down_for_retarget(directory: &Path, root: &Path) -> Result<()> {
    let mut journal = load(directory)?;
    let Some(change) = journal.rtss.as_mut().filter(|change| change.root == root) else {
        bail!("the stream's frame limit is no longer in the recovery journal");
    };
    let current = rtss::properties(&rtss::read(root)?)?;
    let wanted: BTreeMap<String, Option<u32>> = BTreeMap::from([
        ("Limit".into(), Some(0)),
        ("LimitDenominator".into(), Some(1)),
    ]);
    if let Some(key) = wanted.keys().find(|key| !change.ours(key, &current)) {
        bail!("RTSS's {key} was changed during the stream");
    }
    if change.stood_down.is_none() {
        change.stood_down = Some(wanted.clone());
        persist(directory, &journal)?;
    }
    let reply = rtss::apply(root, &wanted, None)?;
    let unsupported = confirmed(&wanted, &reply.values, false)
        .map_err(|key| anyhow::anyhow!("RTSS did not confirm {key}"))?;
    warn_unsupported(&unsupported);
    if let Some(change) = journal.rtss.as_mut() {
        let pruned = change.clamped.take().is_some() | change.previous_clamped.take().is_some();
        if pruned {
            let _ = persist(directory, &journal);
        }
    }
    Ok(())
}
/// Journal RTSS's values as they are and give it a stream's cap. `process`: the RTSS this
/// host started, if it had to.
fn apply_cap(
    directory: &Path,
    journal: &mut Journal,
    root: &Path,
    (rate, sync_limiter): (Rate, u32),
    process: &mut Option<(PathBuf, crate::process::Process)>,
) -> Result<Vec<String>> {
    // A failed restoration retains our process until recovery
    // succeeds. start() returns None for that still-running RTSS;
    // replacing its owner with None would kill it on reconnect.
    if process
        .as_ref()
        .is_some_and(|(_, p)| p.exit_code().ok().flatten().is_some())
    {
        *process = None;
    }
    let started_now = if let Some(started) = rtss::start(root)? {
        *process = Some((root.into(), started));
        true
    } else {
        false
    };
    let reply = match rtss::wait_ready(root) {
        Ok(reply) => reply,
        Err(error) => {
            if started_now {
                *process = None;
            }
            return Err(error);
        }
    };
    let text = rtss::read(root)?;
    let (numerator, denominator) = rate.rational();
    let change = RtssChange {
        root: root.into(),
        before: rtss::properties(&text)?,
        applied: BTreeMap::from([
            ("Limit".into(), Some(numerator)),
            ("LimitDenominator".into(), Some(denominator)),
            ("SyncLimiter".into(), Some(sync_limiter)),
        ]),
        disabled: reply.flags & 4 != 0,
        stood_down: None,
        clamped: None,
        previous_clamped: None,
    };
    journal.rtss = Some(change.clone());
    persist(directory, journal)?;
    let reply = rtss::apply(root, &change.applied, Some(false))?;
    if reply.flags & 4 != 0 {
        bail!("RTSS did not confirm the requested rational frame limit");
    }
    confirmed(&change.applied, &reply.values, true)
        .map_err(|_| anyhow::anyhow!("RTSS did not confirm the requested rational frame limit"))
}
/// The rate RTSS holds games to while a stream holds the frame limiter, if it limits.
pub fn active_rate() -> Option<Rate> {
    let state = state().lock().unwrap();
    (state.users > 0
        && state.active == "rtss"
        && !state.follow.as_ref().is_some_and(|f| f.standing_down))
    .then(|| {
        state
            .follow
            .as_ref()
            .and_then(|f| f.clamped_rate)
            .or(state.rate)
    })
    .flatten()
}
pub fn status(config: &Config) -> Json {
    let root = rtss::root(config);
    let configured = config.get("rtss_install_path", "");
    let (active, message, waiting_for_sign_in) = {
        let state = state().lock().unwrap();
        (
            state.active.clone(),
            state.message.clone(),
            state.pending_sign_in.is_some(),
        )
    };
    let available = rtss::available(&root);
    let mode = butterpollo_media_policy::framegen::limiter_mode(config);
    let configured_provider = if mode == butterpollo_media_policy::framegen::LimiterMode::Off {
        "none"
    } else {
        "auto"
    };
    json!({"status":true,"enabled":mode != butterpollo_media_policy::framegen::LimiterMode::Off,
        "configured_provider":configured_provider,
        "active_provider":if active.is_empty(){"none"}else{&active},
        "rtss_available":available,"configured_path":configured,"path_configured":!configured.is_empty(),
        "resolved_path":root,"path_exists":root.is_dir(),"hooks_found":available,
        "rtss_version":rtss::version(&root).map(|v| v.map(|part| part.to_string()).join(".")),"profile_found":root.join("Profiles/Global").is_file(),
        "can_bootstrap_profile":available,"process_running":rtss::running(&root),
        "message":status_message(&message, waiting_for_sign_in)})
}

#[cfg(test)]
mod tests;
