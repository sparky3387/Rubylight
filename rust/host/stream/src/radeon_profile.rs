//! A game's Radeon profile (plan item B5): when a stream launches an app that carries
//! `radeon-profile`, the host writes the profile's settings through the journaled Radeon
//! controls and the session restores them when it ends, as it does for a client's own writes
//! (`radeon_session`). The app's choice is validated when it is saved
//! (`butterpollo_media_policy::radeon_profile`). The app's config is the admin's consent: the device
//! needs no host control for it.
//!
//! The write runs on a thread of its own, one at a time: every driver call starts a helper
//! process, and a stream does not wait for it. A failure is loud and the game still starts: it is
//! logged as an error and the session shows the profile as failed with the reason, so the client
//! can say so. Nothing is retried quietly, and nothing is applied that the driver did not take.
//!
//! Order matters when a launch takes the game over from another device: that device's Radeon
//! settings are put back first, so its restore cannot run after the new write and undo it, and
//! the journal takes the PC's own values as the originals. Changing profiles on one device puts
//! back only the settings the earlier profile wrote, not the device's own panel writes.
use crate::{
    radeon_session::{READ_WAIT, locked},
    state::Shared,
};
use butterpollo_media_policy::radeon_profile::{self, Item, Selected};
use butterpollo_session::state::App;
use butterpollo_win_graphics::radeon::{Change, model::Value};
use rubylight_native_api::session::{ProfileState, RadeonProfile};
use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

type ProfileJob = Box<dyn FnOnce(&Shared) + Send>;

/// Single-threaded FIFO queue and actually-applied setting tracker for game
/// Radeon profiles on one host.
#[derive(Default)]
pub(crate) struct ProfileQueue {
    pending: VecDeque<ProfileJob>,
    running: bool,
    applied: BTreeMap<String, Vec<String>>,
}

impl ProfileQueue {
    pub(crate) fn clear_device(&mut self, device: &str) {
        self.applied.remove(device);
    }

    pub(crate) fn clear_all(&mut self) {
        self.applied.clear();
    }
}

struct WorkerGuard {
    h: Shared,
    finished: bool,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if !self.finished {
            locked(&self.h.radeon.profile_queue).running = false;
        }
    }
}

/// The stream's frame rate from a launch `mode` (`WIDTHxHEIGHTxFPS`, the rate may have
/// decimals).
pub fn stream_fps(mode: &str) -> Option<u32> {
    let mut parts = mode.split('x');
    let (_, _, rate, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next()) else {
        return None;
    };
    let rate: f64 = rate.trim().parse().ok()?;
    (rate.is_finite() && rate >= 1.0).then(|| rate.round() as u32)
}

fn change(item: &Item) -> Result<Change, String> {
    let value = match &item.value {
        serde_json::Value::Bool(on) => Value::Bool(*on),
        serde_json::Value::Number(number) if number.is_i64() => {
            Value::Int(number.as_i64().unwrap_or_default())
        }
        serde_json::Value::String(text) => Value::Choice(text.clone()),
        _ => return Err(format!("{}: not a boolean, whole number or text", item.id)),
    };
    Ok(Change {
        id: item.id.clone(),
        value,
    })
}

fn status(
    profile: &str,
    state: ProfileState,
    message: Option<String>,
    ids: &[String],
) -> RadeonProfile {
    RadeonProfile {
        profile: profile.to_owned(),
        state,
        message,
        settings: ids.to_vec(),
    }
}

/// How long a new game's settings wait for the restores of a device that lost its session.
const RELEASE_WAIT: Duration = Duration::from_secs(30);

/// Run `work` on the host's single FIFO profile worker thread. A stream never
/// waits for the driver: every call starts a helper process, and a restore can
/// wait for the worker for minutes. FIFO ordering prevents an older clear or
/// restore from overtaking a newer profile apply.
fn enqueue(h: &Shared, device: &str, work: impl FnOnce(&Shared) + Send + 'static) {
    {
        let mut queue = locked(&h.radeon.profile_queue);
        queue.pending.push_back(Box::new(work));
        if queue.running {
            return;
        }
        queue.running = true;
    }
    let spawned = std::thread::Builder::new()
        .name("radeon-profile".into())
        .spawn({
            let h = h.clone();
            move || {
                let mut guard = WorkerGuard {
                    h: h.clone(),
                    finished: false,
                };
                loop {
                    let next = {
                        let mut queue = locked(&h.radeon.profile_queue);
                        match queue.pending.pop_front() {
                            Some(job) => job,
                            None => {
                                queue.running = false;
                                guard.finished = true;
                                return;
                            }
                        }
                    };
                    {
                        let _one_at_a_time = locked(&h.radeon.profiles);
                        next(&h);
                    }
                    h.radeon.forget();
                    // The session may have ended while the driver wrote.
                    h.session_tick();
                }
            }
        });
    if let Err(error) = spawned {
        let mut queue = locked(&h.radeon.profile_queue);
        queue.pending.clear();
        queue.running = false;
        tracing::error!(device, %error, "the Radeon profile thread could not start; the settings stay journaled until the session ends");
    }
}

/// Put back an earlier profile's settings off the launch path.
fn put_back_earlier(h: &Shared, device: &str) {
    let owner = device.to_owned();
    enqueue(h, device, move |h| restore_earlier(h, &owner));
}

fn record_applied(h: &Shared, device: &str, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let mut queue = locked(&h.radeon.profile_queue);
    let entry = queue.applied.entry(device.to_owned()).or_default();
    for id in ids {
        if !entry.contains(id) {
            entry.push(id.clone());
        }
    }
}

/// A stream of `device` launched or resumed `app` at `fps`: apply its Radeon profile, and put
/// back an earlier game's when this one has none or another. Returns at once.
pub fn launched(h: &Shared, device: &str, app: Option<&App>, fps: Option<u32>) {
    let wanted = match app {
        Some(app) => radeon_profile::selected(&app.extra, fps),
        None => Ok(None),
    };
    let previous = h.notes.profile(device);
    let refuse = |profile: &str, message: String| {
        tracing::error!(profile, error = %message, "the app's Radeon profile is not applied");
        h.notes.fail_profile(device, profile, message);
        put_back_earlier(h, device);
    };
    let selected = match wanted {
        Ok(selected) => selected,
        Err(error) => {
            // Saved apps are checked; this is a hand-edited apps file.
            let profile = app
                .and_then(|app| app.extra.get(radeon_profile::PROFILE))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            refuse(profile, format!("{error:#}"));
            return;
        }
    };
    // A built-in profile writes only the settings of the driver this host controls.
    let nvidia = h.radeon.driver() == butterpollo_win_graphics::radeon::Driver::Nvidia;
    let selected = selected.map(|selected| selected.for_driver(nvidia));
    let Some(selected) = selected else {
        let had_applied = locked(&h.radeon.profile_queue).applied.contains_key(device);
        if previous.is_some() || had_applied {
            h.notes.clear_profile(device);
            put_back_earlier(h, device);
        }
        return;
    };
    // A rate the stream did not state cannot be followed: refuse before anything is written.
    if let Some(id) = selected.without_stream_fps() {
        refuse(
            &selected.profile.id,
            format!(
                "{id} follows the stream's frame rate and this launch did not state one, so the profile was not applied"
            ),
        );
        return;
    }
    let Selected { profile, changes } = selected;
    let ids: Vec<String> = changes.iter().map(|item| item.id.clone()).collect();
    // The same app again (a resume, a reconnect) while its settings are in place or on their
    // way: nothing to do. After a session that ended they are gone, and so is `holds`.
    if let Some(previous) = &previous
        && previous.wanted == changes
        && previous.status.profile == profile.id
        && (previous.status.state == ProfileState::Applying
            || (previous.status.state == ProfileState::Applied && h.radeon.holds(device)))
    {
        return;
    }
    let generation = h.notes.begin_profile(
        device,
        status(&profile.id, ProfileState::Applying, None, &ids),
        changes.clone(),
    );
    let (device, profile) = (device.to_owned(), profile.id.clone());
    enqueue(h, &device.clone(), move |h| {
        // A newer launch, or the end of the session, came while this waited.
        if !h.notes.is_current(&device, generation) {
            tracing::info!(device = %device, profile = %profile, "the Radeon profile was superseded before it was written");
            return;
        }
        // Another device's settings go back first: its restore must not run after this write
        // and undo it, and the journal must take the PC's own values as the originals.
        h.release_replaced_settings(&device, RELEASE_WAIT);
        restore_earlier(h, &device);
        if !h.notes.is_current(&device, generation) {
            return;
        }
        let done = match apply(h, &device, changes) {
            Ok(()) => {
                tracing::info!(profile = %profile, settings = ?ids, "Radeon profile applied");
                status(&profile, ProfileState::Applied, None, &ids)
            }
            Err(message) => {
                tracing::error!(profile = %profile, error = %message, "the Radeon profile was not applied; the game runs with the settings it found");
                status(&profile, ProfileState::Failed, Some(message), &[])
            }
        };
        h.notes.finish_profile(&device, generation, done);
    });
}

/// Put back what an earlier profile of `device` actually wrote, and nothing else
/// of the device's. Any settings that failed to restore stay tracked so a later
/// profile switch retries them.
fn restore_earlier(h: &Shared, device: &str) {
    let earlier = locked(&h.radeon.profile_queue)
        .applied
        .remove(device)
        .unwrap_or_default();
    if earlier.is_empty() {
        return;
    }
    let mut kept = Vec::new();
    match h.radeon.restore_settings(device, &earlier) {
        Ok(report) if report.is_clean() => {}
        Ok(report) => {
            kept = report.failed().map(|outcome| outcome.id.clone()).collect();
            tracing::error!(
                device,
                "the Radeon settings of the earlier game were not all put back; they stay journaled"
            );
        }
        Err(error) => {
            kept = earlier;
            tracing::error!(
                device,
                error = format!("{error:#}"),
                "the Radeon settings of the earlier game could not be put back; they stay journaled"
            );
        }
    }
    record_applied(h, device, &kept);
}

fn apply(h: &Shared, device: &str, items: Vec<Item>) -> Result<(), String> {
    let worker = h
        .radeon
        .worker()
        .ok_or("this host has no driver settings controls")?;
    let (view, _) = crate::radeon_session::current_view(h);
    let gpu_id = if let Some(listed) = view.gpus.first() {
        let missing: Vec<&str> = items
            .iter()
            .map(|item| item.id.as_str())
            .filter(|id| !listed.settings.iter().any(|setting| setting.id == *id))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "this GPU has no {} setting {}",
                h.radeon.driver().name(),
                missing.join(", ")
            ));
        }
        listed.id
    } else if view.reason.as_deref() == Some("recovering") {
        let adapter = h
            .config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get("adapter_name", "")
            .to_owned();
        worker
            .gpu(Some(&adapter), READ_WAIT)
            .map_err(|error| {
                format!(
                    "the {} driver could not be read: {error}",
                    h.radeon.driver().name()
                )
            })?
            .ok_or("this PC has no GPU the driver settings controls can reach")?
            .id
    } else if matches!(
        view.reason.as_deref(),
        Some("adlx_unavailable" | "nvapi_unavailable")
    ) {
        return Err(view.message.clone().unwrap_or_else(|| {
            format!("the {} driver could not be read", h.radeon.driver().name())
        }));
    } else {
        return Err("this PC has no GPU the driver settings controls can reach".into());
    };
    let changes = items.iter().map(change).collect::<Result<Vec<_>, _>>()?;
    let ids: Vec<String> = changes.iter().map(|change| change.id.clone()).collect();
    let applied = h.radeon.apply(device, gpu_id, changes);
    // Record attempted setting IDs even on partial failure: any setting the
    // driver accepted before failing stays journaled under `device`, and
    // `restore_settings` skips IDs not in the journal cleanly.
    record_applied(h, device, &ids);
    applied.map(drop).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stream_rate_comes_from_the_launch_mode() {
        assert_eq!(stream_fps("2560x1440x120"), Some(120));
        assert_eq!(stream_fps("1920x1080x59.94"), Some(60));
        assert_eq!(stream_fps("1920x1080x0"), None);
        assert_eq!(stream_fps("1920x1080"), None);
        assert_eq!(stream_fps("1x2x3x4"), None);
        assert_eq!(stream_fps(""), None);
        assert_eq!(stream_fps("x"), None);
    }

    #[test]
    fn items_become_driver_changes_or_name_the_setting() {
        let item = |value| Item {
            id: "a.b".into(),
            value,
        };
        assert_eq!(
            change(&item(serde_json::json!(true))).unwrap().value,
            Value::Bool(true)
        );
        assert_eq!(
            change(&item(serde_json::json!(7))).unwrap().value,
            Value::Int(7)
        );
        assert_eq!(
            change(&item(serde_json::json!("on"))).unwrap().value,
            Value::Choice("on".into())
        );
        assert!(
            change(&item(serde_json::json!(1.5)))
                .unwrap_err()
                .contains("a.b")
        );
    }

    mod properties {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            /// The rate is the mode's third field, rounded, when it is a number of at least one.
            #[test]
            fn the_stream_rate_is_the_third_field(
                width in "[0-9]{0,5}", height in "[0-9]{0,5}",
                rate in prop_oneof![any::<f64>().prop_map(|r| r.to_string()), "[0-9.e+-]{0,8}", r"\PC{0,8}"],
                extra in proptest::option::of("[0-9x]{0,4}"),
            ) {
                let mode = format!("{width}x{height}x{rate}{}", extra.as_ref().map_or(String::new(), |e| format!("x{e}")));
                let expected = if extra.is_some() || rate.contains('x') {
                    None
                } else {
                    rate.trim().parse::<f64>().ok().filter(|r| r.is_finite() && *r >= 1.).map(|r| r.round() as u32)
                };
                prop_assert_eq!(stream_fps(&mode), expected);
            }
        }
    }
}
