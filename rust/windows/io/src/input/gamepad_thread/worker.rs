//! Background worker loop, event wait, and controller setup replay for [`super::GamepadThread`].

use super::*;

/// Wait without the queue's lock until an event is queued, a driver signals
/// feedback in `handles` (after the wake event at 0), or `timeout` passes.
fn wait<'a>(
    shared: &'a Shared,
    queue: MutexGuard<'a, Queue>,
    handles: &[HANDLE],
    timeout: Option<Duration>,
) -> MutexGuard<'a, Queue> {
    drop(queue);
    // Rounded up: a wait that ends before its deadline would only spin.
    let ms = timeout.map_or(INFINITE, |timeout| {
        u32::try_from(timeout.as_micros().div_ceil(1000))
            .map_or(INFINITE - 1, |ms| ms.min(INFINITE - 1))
    });
    // SAFETY: the wake event lives in `shared`, and the drivers' events in
    // the pads this thread owns and does not touch while it waits.
    if unsafe { WaitForMultipleObjects(handles, false, ms) } == WAIT_FAILED {
        // Only an invalid handle fails this: loud, and no busy loop.
        tracing::error!(
            error = %windows::core::Error::from_thread(),
            "the virtual controllers' thread could not wait for events"
        );
        std::thread::sleep(timeout.unwrap_or(POLL).min(POLL));
    }
    shared.queue.lock().unwrap()
}

/// The controller a setup event (identity, arrival, Steam Controller
/// attributes) is for.
fn setup_id(event: &Event) -> Option<u8> {
    match event {
        Event::Arrival { id, .. } => Some(*id),
        Event::ControllerIdentity(identity) => Some(identity.controller),
        Event::SteamAttributes(attributes) => Some(attributes.controller),
        _ => None,
    }
}

/// Keeps each controller's latest identity, arrival and Steam Controller
/// attributes while it stays connected. Pads opened anew get them again
/// before any other event, so every pad comes back as the type it was.
pub(super) fn keep_setup(setup: &mut Vec<Event>, event: &Event) {
    if let Event::Controller { active, .. } = event {
        // Drop a controller's stored identity once its previously arrived slot
        // leaves (`active` bit cleared), while still keeping a genuinely pending
        // pre-arrival ControllerIdentity sent before its Arrival while another
        // controller is active (nightjar#395).
        let left_mask = setup.iter().fold(0u16, |mask, kept| match kept {
            Event::Arrival { id, .. } if *id < 16 => mask | (1 << *id),
            _ => mask,
        }) & !active;
        setup.retain(|kept| match kept {
            Event::ControllerIdentity(identity) => {
                identity.controller < 16 && left_mask & (1 << identity.controller) == 0
            }
            Event::SteamAttributes(attributes) => {
                attributes.controller < 16 && left_mask & (1 << attributes.controller) == 0
            }
            _ => setup_id(kept).is_some_and(|id| id < 16 && active & (1 << id) != 0),
        });
        return;
    }
    let Some(id) = setup_id(event) else {
        return;
    };
    // In place: the replayed arrivals keep their order, and with it which
    // driver slot, and so which player number, each pad gets.
    match setup.iter_mut().find(|kept| {
        setup_id(kept) == Some(id) && std::mem::discriminant(*kept) == std::mem::discriminant(event)
    }) {
        Some(kept) => *kept = event.clone(),
        None => setup.push(event.clone()),
    }
}

/// Drops obsolete carried Steam answers from `losses.memory` when a controller
/// leaves or freshly reconnects while the driver handle is closed during #138
/// recovery. `steam_fallbacks` stays carried so the reopened pads clear any
/// active warning on the next controller state.
/// Keeps a battery reported meanwhile, which clients send once, for the pads opened next.
pub(super) fn prune_recovery_memory(losses: &mut Losses, event: &Event) {
    if let Event::Battery { id, state, percent } = event
        && *id < 16
    {
        let memory = losses.memory.get_or_insert_default();
        memory.batteries.insert(u16::from(*id), (*state, *percent));
        return;
    }
    let Some(memory) = losses.memory.as_mut() else {
        return;
    };
    match event {
        Event::Controller { active, .. } => {
            memory
                .steam_at_arrival
                .retain(|i, _| active & (1 << *i) != 0);
            memory.batteries.retain(|i, _| active & (1 << *i) != 0);
        }
        Event::Arrival { id, .. } if *id < 16 => {
            memory.steam_at_arrival.remove(&u16::from(*id));
            memory.batteries.remove(&u16::from(*id));
        }
        _ => {}
    }
}

pub(super) fn run<P: Pads>(
    shared: &Arc<Shared>,
    mut open: impl FnMut() -> Result<P>,
    reports: &mpsc::Sender<PadReport>,
    poll: Polling,
) {
    let attach_wake: Arc<dyn Fn() + Send + Sync> = {
        let shared = Arc::clone(shared);
        Arc::new(move || shared.wake())
    };
    // Mock workers must not boost their priority or register a Windows task.
    #[cfg(not(test))]
    let _priority = crate::os_helpers::InputPriority::enter();
    let report = |report| {
        if !shared.parked.load(Ordering::Acquire) && reports.send(report).is_ok() {
            shared.feedback_pending.store(true, Ordering::SeqCst);
            if let Some(waker) = shared.feedback_waker.lock().unwrap().as_ref() {
                let _ = waker.send(&[1]);
            }
        }
    };
    // Synthesized Steam Controller rumble, sent whenever a motor changes.
    let mut steam = SteamPads::default();
    let send_steam = |steam: &mut SteamPads| {
        for (id, low, high) in steam.changes(Instant::now()) {
            report(PadReport::Feedback {
                id,
                kind: RUMBLE_DATA,
                data: [low.to_le_bytes(), high.to_le_bytes()].concat(),
            });
        }
    };
    let mut pads: Option<P> = None;
    let mut retry: Option<Instant> = None;
    let mut poll_at = Instant::now();
    // Feedback is polled while a pad is plugged in and once more after the
    // last one leaves, which forgets its last report; otherwise the thread
    // sleeps until an event comes.
    let mut polling = false;
    let mut known_controllers = 0u16;
    let mut synced_warnings_version = 0u64;
    let mut last_haptics_retained = u16::MAX;
    let mut last_audio_retained = u16::MAX;
    let mut events = VecDeque::new();
    let mut guides = VecDeque::new();
    let mut handles = Vec::new();
    let mut stats = Stats::default();
    let mut queued = None;
    // What pads opened anew need to plug each controller as the type it was,
    // and the driver's recent refusals of the pads' handle (#138).
    let mut setup = Vec::new();
    let mut losses = Losses::default();
    // Arrived controllers whose pad games can't see yet, and the failed start told last.
    let mut waiting = 0u16;
    let mut told = None;
    let stopping = || shared.stop.load(Ordering::Acquire);
    let now_ready = |controllers: u16| {
        shared.ready.fetch_or(controllers, Ordering::Release);
        drop(shared.queue.lock());
        shared.wake.notify_all();
    };
    let sync_warnings = |pads_now: &mut P, synced: &mut u64| {
        if shared.warnings_version.load(Ordering::Acquire) != *synced {
            let current_warnings = {
                let guard = shared.warnings.lock().unwrap();
                *synced = shared.warnings_version.load(Ordering::Acquire);
                guard.clone()
            };
            pads_now.warnings(current_warnings);
        }
    };
    let sync_audio_ready = |audio_ready: u16| -> bool {
        let previous = shared.audio_ready.swap(audio_ready, Ordering::AcqRel);
        let newly_ready = audio_ready & !previous;
        if newly_ready != 0 {
            shared.audio_input.lock().unwrap().arrived_mask(newly_ready);
            shared.audio_input_pending.store(true, Ordering::Release);
            return true;
        }
        false
    };
    loop {
        let (release, pending_policy) = {
            let mut queue = shared.queue.lock().unwrap();
            loop {
                if stopping() {
                    // Dropping the pads unplugs them.
                    return;
                }
                if queue.release
                    || queue.policy.is_some()
                    || !queue.guide_overrides.is_empty()
                    || !queue.events.is_empty()
                    || (pads.is_some() && shared.audio_input_pending.load(Ordering::Acquire))
                {
                    queued = queue.oldest.take();
                    let taken = queue.take_into(&mut events, &mut guides);
                    shared.release_pending.store(false, Ordering::Release);
                    break taken;
                }
                if pads.as_ref().is_some_and(|pads| {
                    pads.attach_ready()
                        || pads.audio_out_ready()
                        || ((polling || pads.plugged()) && pads.feedback_ready())
                }) {
                    break (false, None);
                }
                handles.clear();
                handles.push(HANDLE(shared.wake_event.as_raw_handle()));
                if let Some(pads) = &pads {
                    pads.wait_handles(&mut handles);
                }
                if !polling && !pads.as_ref().is_some_and(P::plugged) {
                    match reopen_at(pads.is_some(), retry, &setup, &losses) {
                        Some(at) => {
                            let now = Instant::now();
                            if now >= at {
                                break (false, None);
                            }
                            queue = wait(shared, queue, &handles, Some(at - now));
                        }
                        None => queue = wait(shared, queue, &handles, None),
                    }
                    continue;
                }
                let now = Instant::now();
                if now >= poll_at {
                    break (false, None);
                }
                queue = wait(shared, queue, &handles, Some(poll_at - now));
            }
        };
        if let Some(policy) = pending_policy
            && let Some(pads_now) = &mut pads
        {
            sync_warnings(pads_now, &mut synced_warnings_version);
            if let Err(error) = pads_now.set_policy(policy)
                && !pads_now.lost()
            {
                shared.warnings.lock().unwrap().event("input_gamepad_injection", format!("Controller policy update failed ({error:#}); some controls may not work. Check the selected gamepad profile and virtual driver."), butterpollo_session::session::EVENT_PERIOD);
            }
            shared
                .steam_pads
                .store(pads_now.steam_pads(), Ordering::Release);
        }
        let fresh_arrival = events
            .iter()
            .any(|event| matches!(event, Event::Arrival { .. }));
        if release && let Some(pads) = &mut pads {
            let released = pads.release_all();
            // The old iteration may already have drained audio when release
            // was queued. Only replay after the device has been suspended.
            {
                let mut audio = shared.audio_input.lock().unwrap();
                audio.replay_status();
                shared.audio_input_pending.store(true, Ordering::Release);
            }
            if let Err(error) = released
                && !pads.lost()
            {
                shared.warnings.lock().unwrap().event("input_gamepad_injection", format!("Controller release failed ({error:#}); held controls may remain active. Check the virtual gamepad driver."), butterpollo_session::session::EVENT_PERIOD);
            }
        }
        if release {
            // Released or parked at session end: no rumble outlives it.
            steam.retain(0);
            send_steam(&mut steam);
            last_haptics_retained = u16::MAX;
            last_audio_retained = u16::MAX;
        }
        if forget_lost(shared, &mut pads, &mut losses, &mut retry, &poll) {
            (known_controllers, polling) = (0, false);
            synced_warnings_version = 0;
            last_haptics_retained = u16::MAX;
            last_audio_retained = u16::MAX;
            steam.retain(0);
            send_steam(&mut steam);
        }
        if shared.fresh.swap(false, Ordering::AcqRel) {
            // A new stream or launch: pads the driver refused, even those
            // opened only seldom, open at its first input, and refusals
            // count anew.
            if pads.is_none() && (losses.count > 0 || losses.open_failures > 0) {
                retry = None;
            }
            // What the refused pads kept still goes to the next ones.
            let memory = losses.memory.take();
            if std::mem::take(&mut losses).warned {
                shared.warnings.lock().unwrap().clear(DRIVER_LOST);
            }
            losses.memory = memory;
            // Pads kept from an earlier stream: the sign-in keyboard they started may have the
            // scale of another layout.
            if let Some(pads_now) = &mut pads {
                pads_now.refresh_sign_in_keyboard();
            }
        }
        // The sign-in screen came to the front with a keyboard started while something else was
        // (one atomic load when nothing is due).
        if let Some(pads_now) = &mut pads {
            pads_now.refresh_due_keyboard();
        }
        if fresh_arrival && (losses.count > 0 || losses.open_failures > 0 || retry.is_some()) {
            // A controller freshly reconnected (e.g. after AFK/idle disconnect):
            // reset retry/backoff immediately instead of sitting in 60 s SLOW_RETRY (#138).
            if pads.is_none() {
                retry = None;
            }
            if losses.reset_on_arrival() {
                shared.warnings.lock().unwrap().clear(DRIVER_LOST);
            }
        }
        if reopen_at(pads.is_some(), retry, &setup, &losses).is_some_and(|at| Instant::now() >= at)
            && let Some(mut opened) = open_driver(shared, &mut open, &mut losses, &mut retry, &poll)
        {
            opened.set_wake(Arc::clone(&attach_wake));
            // The controllers arrive again without waiting for input.
            pads = Some(opened);
            synced_warnings_version = 0;
            last_haptics_retained = u16::MAX;
            last_audio_retained = u16::MAX;
            for kept in std::mem::take(&mut setup).into_iter().rev() {
                events.push_front(kept);
            }
        }
        while let Some(pressed) = guides.pop_front() {
            if stopping() {
                return;
            }
            if shared.release_pending.load(Ordering::Acquire) {
                guides.clear();
                break;
            }
            if pressed
                && pads.is_none()
                && retry.is_none_or(|at| Instant::now() >= at)
                && let Some(mut opened) =
                    open_driver(shared, &mut open, &mut losses, &mut retry, &poll)
            {
                opened.set_wake(Arc::clone(&attach_wake));
                pads = Some(opened);
                synced_warnings_version = 0;
                last_haptics_retained = u16::MAX;
                last_audio_retained = u16::MAX;
                for kept in std::mem::take(&mut setup).into_iter().rev() {
                    events.push_front(kept);
                }
            }
            if let Some(pads_now) = &mut pads {
                sync_warnings(pads_now, &mut synced_warnings_version);
                if let Err(error) = pads_now.set_guide_override(pressed)
                    && !pads_now.lost()
                {
                    tracing::debug!(%error, pressed, "guide button hotkey injection failed");
                }
                if forget_lost(shared, &mut pads, &mut losses, &mut retry, &poll) {
                    (known_controllers, polling) = (0, false);
                    synced_warnings_version = 0;
                    last_haptics_retained = u16::MAX;
                    last_audio_retained = u16::MAX;
                    steam.retain(0);
                    send_steam(&mut steam);
                    guides.clear();
                    break;
                }
            }
        }
        let depth = events.len();
        while let Some(event) = events.pop_front() {
            if stopping() {
                return;
            }
            if shared.release_pending.load(Ordering::Acquire) {
                break;
            }
            if pads.is_none() {
                prune_recovery_memory(&mut losses, &event);
                // Stopped, the driver waits `poll.slow_retry()` for input.
                if retry.is_some_and(|at| Instant::now() < at) {
                    keep_setup(&mut setup, &event);
                    continue;
                }
                let Some(mut opened) =
                    open_driver(shared, &mut open, &mut losses, &mut retry, &poll)
                else {
                    keep_setup(&mut setup, &event);
                    continue;
                };
                opened.set_wake(Arc::clone(&attach_wake));
                pads = Some(opened);
                synced_warnings_version = 0;
                last_haptics_retained = u16::MAX;
                last_audio_retained = u16::MAX;
                if !setup.is_empty() {
                    // The controllers arrive again first, on pads opened after
                    // the driver refused the last ones' handle or after it
                    // could not be opened. Merge a fresh Arrival in place so the
                    // same controller is not applied twice.
                    if matches!(event, Event::Arrival { .. }) {
                        keep_setup(&mut setup, &event);
                    } else {
                        events.push_front(event);
                    }
                    for kept in std::mem::take(&mut setup).into_iter().rev() {
                        events.push_front(kept);
                    }
                    continue;
                }
            }
            let Some(pads_now) = &mut pads else { continue };
            sync_warnings(pads_now, &mut synced_warnings_version);
            match &event {
                Event::Arrival { id, .. } if *id < 16 => {
                    shared
                        .haptics
                        .lock()
                        .unwrap()
                        .retain_controllers(!(1 << *id));
                    shared
                        .speaker
                        .lock()
                        .unwrap()
                        .retain_controllers(!(1 << *id));
                    steam.retain(!(1 << *id));
                    send_steam(&mut steam);
                    last_haptics_retained = u16::MAX;
                    last_audio_retained = u16::MAX;
                }
                Event::Controller { active, .. } if *active != last_haptics_retained => {
                    shared.haptics.lock().unwrap().retain_controllers(*active);
                    shared.speaker.lock().unwrap().retain_controllers(*active);
                    steam.retain(*active);
                    send_steam(&mut steam);
                    last_haptics_retained = *active;
                }
                _ => {}
            }
            let applied = pads_now.apply(&event);
            if sync_audio_ready(pads_now.audio_ready()) {
                poll_at = Instant::now();
            }
            shared
                .steam_pads
                .store(pads_now.steam_pads(), Ordering::Release);
            keep_setup(&mut setup, &event);
            if pads_now.lost() {
                // Not the profile's fault: the pads are closed and the
                // driver opened again, which the log says.
                if forget_lost(shared, &mut pads, &mut losses, &mut retry, &poll) {
                    (known_controllers, polling) = (0, false);
                    synced_warnings_version = 0;
                    last_haptics_retained = u16::MAX;
                    last_audio_retained = u16::MAX;
                    steam.retain(0);
                    send_steam(&mut steam);
                }
                continue;
            }
            for (id, capabilities) in pads_now.motion_requests() {
                let rate_hz = pads_now.motion_rate_hz(u16::from(id));
                tracing::debug!(
                    controller = id,
                    rate_hz,
                    "asking the client for controller motion"
                );
                report(PadReport::Motion {
                    id,
                    capabilities,
                    rate_hz,
                });
            }
            match applied {
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), "controller input failed");
                    if let Some((at, why)) = pads_now.start_failure() {
                        told = Some(at);
                        tell_start_failure(shared, &why);
                        continue;
                    }
                    shared.warnings.lock().unwrap().event("input_gamepad_injection", "Controller input failed; some controls may not work. Check the selected gamepad profile and virtual driver.", butterpollo_session::session::EVENT_PERIOD);
                }
                Ok(()) => {
                    if losses.warned && losses.recovered(Instant::now()) {
                        shared.warnings.lock().unwrap().clear(DRIVER_LOST);
                    }
                    match &event {
                        Event::Arrival { id, .. } if *id < 16 => {
                            known_controllers |= 1 << *id;
                            {
                                let mut audio = shared.audio_input.lock().unwrap();
                                audio.arrived(u16::from(*id));
                                shared.audio_input_pending.store(true, Ordering::Release);
                            }
                            shared
                                .prepared_vhf_xbox
                                .store(pads_now.vhf_xbox_pads(), Ordering::Release);
                            // A pad that starts aside is ready when games can see it.
                            let bit = 1u16 << *id;
                            if pads_now.unstarted() & bit != 0 {
                                waiting |= bit;
                                // A new launch hears of an older failure too.
                                told = None;
                            } else {
                                waiting &= !bit;
                                now_ready(bit);
                            }
                        }
                        Event::Controller { id, active, .. } => {
                            let bit = if *id < 16 { 1u16 << *id } else { 0 };
                            let arrived =
                                bit != 0 && (*active & bit) != 0 && (known_controllers & bit) == 0;
                            let removed = (known_controllers & !*active) != 0;
                            if arrived || removed || *active != last_audio_retained {
                                let mut audio = shared.audio_input.lock().unwrap();
                                if *active != last_audio_retained {
                                    audio.retain_controllers(*active);
                                    last_audio_retained = *active;
                                }
                                if arrived {
                                    audio.arrived(*id);
                                    shared.audio_input_pending.store(true, Ordering::Release);
                                }
                                known_controllers = (known_controllers | (bit & *active)) & *active;
                                shared.ready.fetch_and(*active, Ordering::Release);
                            }
                        }
                        _ => {}
                    }
                    if let Event::Arrival {
                        id, capabilities, ..
                    } = event
                        && pads_now.motion_supported(u16::from(id))
                    {
                        let capabilities =
                            pads_now.motion_capabilities(u16::from(id), capabilities);
                        let rate_hz = pads_now.motion_rate_hz(u16::from(id));
                        report(PadReport::Motion {
                            id,
                            capabilities,
                            rate_hz,
                        });
                    }
                }
            }
        }
        // Preserve unapplied controller setup (Arrival, Identity, SteamAttributes) when
        // release_all interrupts delivery, discarding only controller state/haptic traffic.
        for event in events.drain(..) {
            if pads.is_none() {
                prune_recovery_memory(&mut losses, &event);
            }
            keep_setup(&mut setup, &event);
        }
        let now = Instant::now();
        if let Some(queued) = queued.take()
            && depth > 0
            && pads.is_some()
        {
            stats.batch(queued, depth, now);
        }
        // A driver's completed feedback request is forwarded at once and its
        // next request started, not left to the next tick.
        if let Some(pads) = &mut pads
            && (pads.attach_ready()
                || ((polling || pads.plugged()) && (now >= poll_at || pads.feedback_ready())))
        {
            if let Err(error) = pads.refresh() {
                tracing::debug!(%error, "controller refresh failed");
            }
            for (id, capabilities) in pads.motion_requests() {
                let rate_hz = pads.motion_rate_hz(u16::from(id));
                tracing::debug!(
                    controller = id,
                    rate_hz,
                    "asking the client for controller motion"
                );
                report(PadReport::Motion {
                    id,
                    capabilities,
                    rate_hz,
                });
            }
            sync_audio_ready(pads.audio_ready());
            shared
                .steam_pads
                .store(pads.steam_pads(), Ordering::Release);
            let feedback = pads.feedback();
            let drained = pads.feedback_drained();
            // The poll above took in the pads that started aside meanwhile.
            waiting &= known_controllers;
            if waiting != 0 {
                let there = waiting & !pads.unstarted();
                if there != 0 {
                    waiting &= !there;
                    now_ready(there);
                }
                if let Some((at, why)) = pads.start_failure()
                    && told != Some(at)
                {
                    told = Some(at);
                    tell_start_failure(shared, &why);
                }
            }
            // Anchor the next poll deadline after `refresh()` and `feedback()` finish so a
            // stalled driver call (e.g. WUDFHost under CPU load) cannot leave `poll_at`
            // already expired and trigger back-to-back blocking polls with no cooldown.
            let polled_at = Instant::now();
            poll_at = poll.next(polled_at);
            for (id, kind, data) in feedback {
                report(PadReport::Feedback { id, kind, data });
            }
            stats.poll(drained, polled_at);
            if let Some(window) = stats.take_due(polled_at) {
                window.log();
            }
            let steam_haptics = pads.steam_haptics();
            if shared.haptics_on.load(Ordering::Acquire) && !shared.parked.load(Ordering::Acquire) {
                for haptic in &steam_haptics {
                    steam.apply(haptic, polled_at);
                }
            } else {
                steam.retain(0);
            }
            send_steam(&mut steam);
            drain_waveform_out(shared, pads, polled_at);
            polling = pads.plugged();
            if !polling {
                // The last pad left: the next line covers only the next pads.
                stats = Stats::default();
            }
        }
        // Forward DualSense speaker/haptics frames immediately when produced
        // instead of waiting for the next 8 ms feedback poll tick.
        if let Some(pads) = &mut pads
            && pads.audio_out_ready()
        {
            drain_waveform_out(shared, pads, Instant::now());
        }
        // Drain controller audio input on every wake outside the 8 ms feedback poll gate
        // so USB microphone PCM and audio status do not wait for the next poll tick.
        if let Some(pads) = &mut pads
            && shared.audio_input_pending.load(Ordering::Acquire)
        {
            let audio_input = {
                let mut queue = shared.audio_input.lock().unwrap();
                shared.audio_input_pending.store(false, Ordering::Release);
                queue.take(Instant::now())
            };
            for input in audio_input {
                if !shared.parked.load(Ordering::Acquire) {
                    pads.audio(input.id, input.kind, &input.payload);
                }
            }
        }
        // A feedback poll the driver refused: no more polls on that handle.
        if forget_lost(shared, &mut pads, &mut losses, &mut retry, &poll) {
            (known_controllers, polling) = (0, false);
            synced_warnings_version = 0;
            last_haptics_retained = u16::MAX;
            last_audio_retained = u16::MAX;
            steam.retain(0);
            send_steam(&mut steam);
        }
    }
}

/// Says why a controller's pad did not start. A launch that waits for it passes this on.
fn tell_start_failure(shared: &Shared, why: &str) {
    shared.warnings.lock().unwrap().event("input_gamepad_injection", format!("The virtual controller did not start: {why}. Check Rubylight's gamepad driver or choose another controller type."), butterpollo_session::session::EVENT_PERIOD);
}

/// Drains buffered DualSense speaker and haptics frames from `pads` into `shared`
/// and signals `feedback_waker` when anything was queued.
fn drain_waveform_out<P: Pads>(shared: &Shared, pads: &mut P, now: Instant) {
    let mut wake_feedback = false;
    let speaker = pads.speaker();
    if !speaker.is_empty() && !shared.parked.load(Ordering::Acquire) {
        let mut queue = shared.speaker.lock().unwrap();
        for frame in speaker {
            queue.push(frame, now);
        }
        shared.feedback_pending.store(true, Ordering::SeqCst);
        wake_feedback = true;
    }
    let pcm = pads.haptics();
    if !pcm.is_empty() && !shared.parked.load(Ordering::Acquire) {
        let mut queue = shared.haptics.lock().unwrap();
        for frame in pcm {
            queue.push(frame, now);
        }
        shared.feedback_pending.store(true, Ordering::SeqCst);
        wake_feedback = true;
    }
    if wake_feedback && let Some(waker) = shared.feedback_waker.lock().unwrap().as_ref() {
        let _ = waker.send(&[1]);
    }
}
