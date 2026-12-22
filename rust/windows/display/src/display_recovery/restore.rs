//! Journal replay and per-display restoration after a host crash or interrupted session.

use super::{Entry, Journal, Mode, dpi, hooks, put_back};
use anyhow::{Context, Result, bail};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Keep the original value until restoration succeeds (or the operation
/// establishes that the user has since changed it).
pub(super) fn restored<T>(pending: &mut Option<T>, result: Result<()>) -> Result<()> {
    result?;
    *pending = None;
    Ok(())
}

/// How long a physical display may be absent from every available target
/// before its journal entry expires. A display still listed among the
/// available targets keeps its entry; only one gone from all of them
/// expires, after this grace. "Available" is driver-dependent: a
/// powered-off HDMI display can drop its EDID, taking the DXGI enumeration
/// path with it, and vanish from the available targets while staying
/// cabled — connected-but-off does not always stay available.
pub(super) const ABSENT_EXPIRY_GRACE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Whether an entry for a display absent from all available targets has
/// expired. A Rubylight virtual display expires on its second consecutive
/// absence (the first-seen stamp records the first; a single absence may
/// be a transient enumeration miss, and once the stamp exists the host
/// that owned the device is gone, so no time grace applies). A physical
/// one expires after [`ABSENT_EXPIRY_GRACE`] from its stamp.
pub(super) fn expired_absent(
    virtual_display: bool,
    absent_since_unix_ms: Option<u64>,
    now_unix_ms: u64,
) -> bool {
    let Some(since) = absent_since_unix_ms else {
        return false;
    };
    if virtual_display {
        return true;
    }
    let grace_ms = u64::try_from(ABSENT_EXPIRY_GRACE.as_millis()).unwrap_or(u64::MAX);
    now_unix_ms.saturating_sub(since) >= grace_ms
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Whether an entry carries per-display settings (as opposed to the global
/// limiter/audio/arrangement/baseline entries recovery also keeps).
fn is_display_entry(entry: &Entry) -> bool {
    entry.profile.is_some()
        || entry.hdr.is_some()
        || entry.mode.is_some()
        || entry.mode_rate.is_some()
        || entry.position.is_some()
        || entry.rotation.is_some()
        || entry.scale.is_some()
}

/// Keep only the drifted displays in a DPI baseline: a baseline whose
/// scales settled is cleared, one still drifting stays for the next retry,
/// like every other entry a failed restore keeps.
pub(crate) fn retain_drifted_baseline(
    baseline: &mut Option<BTreeMap<String, u32>>,
    drifted: &[String],
) {
    let Some(map) = baseline else {
        return;
    };
    map.retain(|id, _| drifted.iter().any(|drifted| drifted == id));
    if map.is_empty() {
        *baseline = None;
    }
}

/// The same for a restore that covers every entry at once, such as the
/// frame limiter or the audio route.
pub(super) fn restored_all(
    kept: &mut Journal,
    stale_only: bool,
    flag: fn(&mut Entry) -> &mut bool,
    result: Result<()>,
) -> Result<()> {
    result?;
    for entry in kept.entries.values_mut() {
        if !stale_only || entry.stale {
            *flag(entry) = false;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoverScope {
    /// Skip live entries owned by this running process (only replay `stale` leftovers).
    StaleOnlyIfOwned,
    /// Replay every entry in the journal, even when this process owns the journal (`reset()`).
    All,
}

/// Undo what an interrupted host changed. Every step is attempted even when
/// an earlier one fails, and the failures are reported together. A display
/// that is not connected now, such as a TV that was switched off, keeps its
/// own HDR, colour profile, mode and position entries for a later recovery:
/// Windows remembers those settings per display, so they would otherwise
/// stay changed. Failed per-display changes and arrangement restoration are
/// kept for a later recovery as well.
pub(super) fn recover(path: &Path) -> Result<()> {
    recover_with_scope(path, RecoverScope::StaleOnlyIfOwned)
}

pub(super) fn recover_with_scope(path: &Path, scope: RecoverScope) -> Result<()> {
    // Switching to the active input desktop (Winlogon or Default) avoids
    // Access Denied when restoring display HDR or modes across lock transitions.
    crate::desktop::on_input_desktop(|| recover_inline(path, scope))
}

fn recover_inline(path: &Path, scope: RecoverScope) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let journal: Journal = serde_json::from_slice(&std::fs::read(path)?)?;
    let current_pid = std::process::id();
    let stale_only = matches!(scope, RecoverScope::StaleOnlyIfOwned) && journal.pid == current_pid;
    let directory = path.parent().context("journal directory missing")?;
    let mut failures = Vec::new();
    let mut step = |what: &str, result: Result<()>| {
        if let Err(error) = result {
            failures.push(format!("{what}: {error:#}"));
        }
    };
    let mut kept = Journal {
        pid: if stale_only { current_pid } else { 0 },
        started: if stale_only { journal.started } else { 0 },
        entries: journal
            .entries
            .iter()
            .map(|(id, entry)| {
                if stale_only && !entry.stale {
                    (id.clone(), entry.clone())
                } else {
                    let mut copied = entry.display_settings();
                    copied.stale = entry.stale;
                    (id.clone(), copied)
                }
            })
            .collect(),
    };
    if journal
        .entries
        .values()
        .any(|e| (!stale_only || e.stale) && e.external)
    {
        step(
            "frame limiter",
            restored_all(
                &mut kept,
                stale_only,
                |e| &mut e.external,
                hooks::limiter(directory),
            ),
        );
    }
    if journal
        .entries
        .values()
        .any(|e| (!stale_only || e.stale) && e.audio)
    {
        step(
            "audio routing",
            restored_all(
                &mut kept,
                stale_only,
                |e| &mut e.audio,
                hooks::audio(directory),
            ),
        );
    }
    let mut pending_arrangements = BTreeMap::new();
    for (id, entry) in journal
        .entries
        .iter()
        .filter(|(_, e)| !stale_only || e.stale)
    {
        if let Some((before, applied)) = &entry.arrangement {
            let result = crate::display_arrangement::restore_arrangement(before, applied);
            if result.is_err() {
                pending_arrangements.insert(id.clone(), (entry.arrangement.clone(), entry.stale));
            }
            step("display arrangement", result);
        }
    }
    let monitors = crate::display::monitors().unwrap_or_else(|error| {
        step("display list", Err(error));
        Vec::new()
    });
    // Every available target (connected, switched off or not), so a display
    // that is merely off keeps its entry while one gone from all targets
    // can expire. A failed query expires nothing this round.
    let available_ids: Option<BTreeSet<String>> =
        crate::display::Topology::query_all().ok().map(|topology| {
            topology
                .available_basic_monitors()
                .into_iter()
                .map(|monitor| monitor.device_id)
                .collect()
        });
    // Entries expired this round, quarantined aside below instead of
    // silently vanishing from the rewritten journal.
    let mut expired: Vec<(String, Entry)> = Vec::new();
    // Scales put back below, checked once the layout is restored.
    let mut scales = BTreeMap::new();
    let has_pending_arrangements = !pending_arrangements.is_empty();
    for (id, (arrangement, stale)) in pending_arrangements {
        let kept_entry = kept.entries.entry(id).or_default();
        kept_entry.arrangement = arrangement;
        kept_entry.stale = stale;
    }
    for entry in kept
        .entries
        .values_mut()
        .filter(|entry| (!stale_only || entry.stale) && entry.microphone)
    {
        let result = hooks::microphone(directory);
        // An unplugged original microphone must remain recoverable after a
        // later restart, just like a display that is temporarily unavailable.
        entry.microphone = result.is_err();
        step("microphone routing", result);
    }
    for (id, entry) in journal
        .entries
        .iter()
        .filter(|(_, e)| !stale_only || e.has_stale_pending())
    {
        let Some(m) = monitors.iter().find(|m| &m.device_id == id) else {
            // Absent from the active displays. Kept while it is still an
            // available target, and for a grace after it vanishes from all
            // of them; expired entries are quarantined aside below, never
            // silently dropped. "Available" is driver-dependent — a
            // powered-off HDMI display can drop its EDID/DXGI path and
            // vanish from the targets while staying cabled. A virtual
            // display's entry expires on its second consecutive absence:
            // the stamp set on the first absence proves the driver took
            // the device with it.
            // Never expire an entry that still has a live non-stale subsystem.
            if (!stale_only || !entry.has_live_subsystem())
                && is_display_entry(entry)
                && let Some(available) = &available_ids
                && !available.contains(id)
            {
                let absent_since = kept
                    .entries
                    .get(id)
                    .and_then(|pending| pending.absent_since_unix_ms);
                if expired_absent(entry.virtual_display, absent_since, now_unix_ms()) {
                    tracing::warn!(
                        display = %entry.output,
                        device_id = %id,
                        virtual_display = entry.virtual_display,
                        "display recovery entry expired: the display is absent from every available target"
                    );
                    expired.push((id.clone(), entry.clone()));
                    kept.entries.remove(id);
                } else if absent_since.is_none()
                    && let Some(pending) = kept.entries.get_mut(id)
                {
                    pending.absent_since_unix_ms = Some(now_unix_ms());
                }
            }
            // Each other setting is restored later only if the display still
            // has the value the stream applied.
            continue;
        };
        let pending = kept.entries.get_mut(id).expect("copied display entry");
        pending.absent_since_unix_ms = None;
        let what = |setting: &str| format!("{} {setting}", m.display_name);
        if (!stale_only || entry.is_profile_stale())
            && let Some((previous, applied, system)) = &entry.profile
        {
            let result = restored(
                &mut pending.profile,
                crate::hdr_profile::restore(m, previous.as_deref(), applied, *system),
            );
            if result.is_ok() {
                pending.profile_stale = None;
            }
            step(&what("colour profile"), result);
        }
        if stale_only && !entry.stale {
            continue;
        }
        if let Some((previous, applied)) = entry.hdr {
            let result = if crate::display::hdr_matches_applied(
                m.hdr_enabled,
                m.hdr_requested,
                applied,
            ) {
                tracing::info!(
                    output = %m.display_name,
                    previous,
                    applied,
                    current = m.hdr_enabled,
                    requested = m.hdr_requested,
                    "restoring HDR after a stream"
                );
                crate::display::set_hdr(m, previous)
            } else {
                tracing::info!(
                    output = %m.display_name,
                    previous,
                    applied,
                    current = m.hdr_enabled,
                    requested = m.hdr_requested,
                    "leaving HDR as it is; the display no longer has the value the stream applied"
                );
                Ok(())
            };
            step(&what("HDR"), restored(&mut pending.hdr, result));
        }
        // Before the mode: the mode applied was recorded in the shape the
        // display had before it turned.
        if let Some((previous, applied)) = entry.rotation {
            step(
                &what("rotation"),
                restored(
                    &mut pending.rotation,
                    put_back(
                        crate::display::rotation(id),
                        previous,
                        applied,
                        |previous| crate::display::set_rotation(id, previous),
                    ),
                ),
            );
        }
        if let Some((previous, applied)) = entry.mode {
            step(
                &what("mode"),
                restored(
                    &mut pending.mode,
                    crate::display::mode(&m.display_name).and_then(|current| {
                        if (
                            current.dmPelsWidth,
                            current.dmPelsHeight,
                            current.dmDisplayFrequency,
                        ) == applied
                        {
                            crate::display::set_mode(
                                &m.display_name,
                                previous.0,
                                previous.1,
                                previous.2,
                            )
                        } else {
                            Ok(())
                        }
                    }),
                ),
            );
        }
        if let Some((previous, applied)) = entry.mode_rate {
            step(
                &what("mode and refresh"),
                restored(
                    &mut pending.mode_rate,
                    (|| {
                        let current = crate::display::mode(&m.display_name)?;
                        let rate = crate::display::Topology::query()?.refresh(id)?;
                        let now = (current.dmPelsWidth, current.dmPelsHeight, rate.0);
                        // A stream that ended cleanly recorded the mode the
                        // display actually took, so it is put back only while
                        // the display still has it: a change the user made
                        // since stays. After a crash the recorded mode may be
                        // the one requested before the apply, which the display
                        // may have taken only in part: the original comes back
                        // while the display shows nothing but requested or
                        // original values.
                        if !restore_mode_needed(entry.mode_rate_requested, now, applied, previous) {
                            return Ok(());
                        }
                        crate::display::Topology::set_mode_rate_exact(
                            id,
                            previous.0,
                            previous.1,
                            butterpollo_media_policy::framegen::Rate(previous.2),
                        )?;
                        Ok(())
                    })(),
                ),
            );
        }
        if let Some((previous, applied)) = entry.scale {
            step(
                &what("scale"),
                restored(
                    &mut pending.scale,
                    crate::display::dpi_scale(m).and_then(|current| {
                        if !restore_scale_needed(entry.scale_requested, current, applied, previous)
                        {
                            return Ok(());
                        }
                        crate::display::set_dpi_scale(m, previous)?;
                        scales.insert(id.clone(), previous);
                        Ok(())
                    }),
                ),
            );
        }
    }
    step(
        "display positions",
        (|| {
            let mut topology = crate::display::Topology::query()?;
            let nodes = topology.nodes()?;
            let positions = journal
                .entries
                .iter()
                .filter(|(_, entry)| !stale_only || entry.is_position_stale())
                .filter_map(|(id, entry)| {
                    let (before, applied) = entry.position?;
                    nodes
                        .iter()
                        .find(|n| &n.device_id == id && n.desired_position == applied)
                        .map(|_| (id.clone(), before))
                })
                .collect::<BTreeMap<_, _>>();
            if !positions.is_empty() {
                topology.set_positions(&positions)?;
            }
            for (id, pending) in &mut kept.entries {
                if (!stale_only || pending.is_position_stale())
                    && nodes.iter().any(|node| &node.device_id == id)
                {
                    pending.position = None;
                    pending.position_stale = None;
                }
            }
            Ok(())
        })(),
    );
    for (id, entry) in journal
        .entries
        .iter()
        .filter(|(_, e)| !stale_only || e.stale)
    {
        // An entry expired above is no longer kept; its activation/baseline
        // steps are not replayed for a display that is gone for good.
        let Some(pending) = kept.entries.get_mut(id) else {
            continue;
        };
        if let Some((before, applied)) = &entry.activation {
            step(
                "display activation",
                restored(
                    &mut pending.activation,
                    (|| {
                        if applied.is_empty() || crate::display_arrangement::unchanged(applied)? {
                            before.restore()?;
                        }
                        Ok(())
                    })(),
                ),
            );
        }
        if let Some((snapshot, excluded)) = &entry.baseline {
            step(
                "saved display layout",
                restored(&mut pending.baseline, snapshot.restore_excluding(excluded)),
            );
        }
    }
    // Last, as every step above can make Windows move a scale: the physical
    // baseline from before a virtual display, and the scales put back above.
    for entry in journal.entries.values().filter(|e| !stale_only || e.stale) {
        if let Some(baseline) = &entry.dpi_baseline {
            for (id, percent) in baseline {
                scales.entry(id.clone()).or_insert(*percent);
            }
        }
    }
    if !scales.is_empty() {
        if !stale_only {
            // The dead host's virtual display can still be listed for a few
            // seconds, and Windows can move a scale again as it leaves.
            dpi::wait_for_virtual_displays(dpi::LEAVE_AFTER_CRASH, || false);
        }
        let outcome = dpi::settle(&scales, |_, set| set());
        // Preserve per-display `entry.scale` for any display whose scale drifted
        // back during settle (previously cleared when `set_dpi_scale` succeeded).
        for id in &outcome.drifted {
            if let Some(orig) = journal.entries.get(id)
                && (!stale_only || orig.stale)
                && let Some(scale_pair) = orig.scale
            {
                let kept_entry = kept.entries.entry(id.clone()).or_default();
                if kept_entry.output.is_empty() {
                    kept_entry.output = orig.output.clone();
                }
                kept_entry.scale = Some(scale_pair);
                kept_entry.scale_requested = orig.scale_requested;
                kept_entry.virtual_display |= orig.virtual_display;
                if orig.stale {
                    kept_entry.stale = true;
                }
            }
        }
        // Keep `dpi_baseline` entries for displays that drifted AND for absent
        // displays that are still connected (e.g. waking/inactive) or while an
        // arrangement restore is still pending so their baseline is not wiped.
        let mut keep_baseline = outcome.drifted.clone();
        for id in &outcome.absent {
            if (has_pending_arrangements
                || available_ids
                    .as_ref()
                    .is_none_or(|available| available.contains(id)))
                && !keep_baseline.contains(id)
            {
                keep_baseline.push(id.clone());
            }
        }
        for entry in kept.entries.values_mut().filter(|e| !stale_only || e.stale) {
            retain_drifted_baseline(&mut entry.dpi_baseline, &keep_baseline);
        }
        if !outcome.drifted.is_empty() {
            step(
                "Windows scale",
                Err(anyhow::anyhow!(
                    "did not stay on {}",
                    outcome.drifted.join(", ")
                )),
            );
        }
    }
    // Keep a valid document so interrupted reads never see partial JSON. Non-stale
    // entries keep this host's PID/start token; un-recovered crash entries have
    // no live lease when `stale_only` is false.
    kept.entries.retain(|_, entry| entry.pending());
    if !stale_only {
        for entry in kept.entries.values_mut() {
            entry.stale = false;
            entry.profile_stale = None;
            entry.position_stale = None;
        }
    } else {
        for entry in kept.entries.values_mut() {
            if !entry.guard_pending() {
                if entry.is_profile_stale() {
                    entry.profile_stale = Some(true);
                }
                if entry.is_position_stale() {
                    entry.position_stale = Some(true);
                }
                entry.stale = false;
            }
        }
    }
    // Quarantine expired entries beside the journal, as corrupt journals
    // are, instead of losing them with the rewrite. If the copy cannot be
    // written the entries stay in the journal for a later recovery.
    if !expired.is_empty() {
        let aside = directory.join("display-recovery.expired.json");
        let quarantined: BTreeMap<String, Entry> = expired.iter().cloned().collect();
        match butterpollo_session::state::write_json(&aside, &quarantined) {
            Ok(()) => tracing::warn!(
                quarantined = %aside.display(),
                displays = expired.len(),
                "expired display recovery entries quarantined"
            ),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "could not quarantine expired display recovery entries; keeping them in the journal");
                for (id, entry) in expired {
                    kept.entries.entry(id).or_insert(entry);
                }
            }
        }
    }
    butterpollo_session::state::write_json(path, &kept)?;
    if !failures.is_empty() {
        bail!("display recovery incomplete: {}", failures.join("; "));
    }
    Ok(())
}

/// Whether the scale a stream left on a display is put back. A clean end
/// recorded the scale that landed, so it is put back only while the display
/// still has it. After a crash inside the apply (`requested`) the original
/// comes back whenever the display shows anything else: Windows may have
/// landed on a scale of its own.
pub(super) fn restore_scale_needed(
    requested: bool,
    current: u32,
    applied: u32,
    previous: u32,
) -> bool {
    current != previous && (requested || current == applied)
}

/// Whether the mode a stream left on a display is put back. `requested`: the
/// journal recorded the mode requested before the apply, not the one that
/// landed. A clean end records the mode the display actually took, so it is
/// put back only while the display still has it. A crash inside the apply
/// leaves the requested mode, and the display may have taken only part of it
/// (a TV takes the resolution and keeps its old rate): every part of its mode
/// is then the requested or the original one, so the original comes back only
/// when the resolution and the refresh each are. Any other mode, such as one
/// the user set by hand after the crash, stays.
pub(crate) fn restore_mode_needed(
    requested: bool,
    current: Mode,
    applied: Mode,
    previous: Mode,
) -> bool {
    let size = |mode: Mode| (mode.0, mode.1);
    let rate_matches = butterpollo_media_policy::display_policy::refresh_matches_exact;
    let mode_matches = |a: Mode, b: Mode| size(a) == size(b) && rate_matches(a.2, b.2);
    mode_matches(current, applied)
        || (requested
            && [applied, previous]
                .iter()
                .any(|m| size(*m) == size(current))
            && [applied, previous]
                .iter()
                .any(|m| rate_matches(m.2, current.2)))
}
