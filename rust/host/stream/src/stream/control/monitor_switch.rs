//! Non-blocking control-loop detector and asynchronous worker for live mid-stream
//! monitor switching (`Ctrl + Alt + Shift + F1`–`F12`).

use super::super::*;
use super::peer::ControlPeer;

/// Guardrail checking whether session `s` under effective `config` may switch monitors.
pub(in crate::stream) fn monitor_switch_allowed(s: &Session, config: &Config) -> bool {
    s.launch.role == Role::Stream
        && s.launch.nucleus.is_none()
        && s.launch.guest().is_none()
        && s.monitor_switch_eligible.load(Ordering::Acquire)
        && s.launch
            .client
            .allows(butterpollo_input_policy::input::KEYBOARD_PERMISSION)
        && !butterpollo_session::background::enabled(config)
        && !config::output_name(config).trim().starts_with("window:")
}

/// Filters queued keyboard events for `p` before couch-menu handling and queues any
/// matched monitor switch non-blockingly for the background worker.
pub(super) fn filter_input(
    h: &Shared,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    monitor_switches: &std::sync::mpsc::SyncSender<(Arc<Session>, u8)>,
) {
    if butterpollo_input_policy::couch_menu::Shared::is_open(s.couch_menu.load()) {
        p.monitor_switch.reset();
        return;
    }
    if !p
        .inputs
        .iter()
        .any(|event| matches!(event, input::Input::Keyboard { .. }))
    {
        return;
    }
    let allowed = match p.config(h, s) {
        Ok(config) => monitor_switch_allowed(s, &config),
        Err(error) => {
            tracing::debug!(%error, "effective config unavailable for monitor switch check");
            false
        }
    };
    p.inputs.retain(|event| {
        let input::Input::Keyboard {
            key,
            modifiers,
            down,
            ..
        } = *event
        else {
            return true;
        };
        match p.monitor_switch.on_key(key, modifiers, down, allowed) {
            butterpollo_input_policy::monitor_switch::Action::Pass => true,
            butterpollo_input_policy::monitor_switch::Action::Swallow => false,
            butterpollo_input_policy::monitor_switch::Action::Switch(idx) => {
                let _ = monitor_switches.try_send((s.clone(), idx));
                false
            }
        }
    });
}

/// Spawns the worker thread servicing matched monitor-switch requests off the ENet loop.
pub(super) fn spawn_worker(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
) -> Result<std::sync::mpsc::SyncSender<(Arc<Session>, u8)>> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<(Arc<Session>, u8)>(16);
    let host = h.clone();
    let wake = control_wake.clone();
    thread::Builder::new()
        .name("monitor switch".into())
        .spawn(move || {
            for (session, index) in rx {
                if host.stop.load(Ordering::Acquire) || session.stopping() {
                    continue;
                }
                switch_monitor(&host, &wake, &session, index);
            }
        })?;
    Ok(tx)
}

fn switch_monitor(h: &Shared, control_wake: &Arc<UdpSocket>, s: &Arc<Session>, index: u8) {
    let Ok(config) = effective_config(h, &s.launch) else {
        return;
    };
    if !monitor_switch_allowed(s, &config) {
        return;
    }
    let prepared = {
        let mut targets = h.monitor_targets.lock().unwrap();
        targets.retain(|_, target| target.strong_count() > 0);
        targets.get(&s.launch.id).and_then(Weak::upgrade)
    };

    #[cfg(any(test, feature = "test-support"))]
    let fixture_displays = h
        .reconnect_fixture()
        .map(|f| f.monitor_displays.lock().unwrap().clone());
    #[cfg(not(any(test, feature = "test-support")))]
    let fixture_displays: Option<Vec<String>> = None;

    let active: Vec<String> = if let Some(displays) = fixture_displays {
        displays
    } else {
        let enumerated = butterpollo_win_io::input::on_input_desktop(|| {
            butterpollo_win_graphics::capture::displays()
        });
        match enumerated {
            Ok(list) => list.into_iter().map(|d| d.display_name).collect(),
            Err(error) => {
                tracing::warn!(
                    client = %s.launch.client.name,
                    %error,
                    "cannot enumerate active displays for monitor switch"
                );
                return;
            }
        }
    };

    let Some(selected) = butterpollo_media_policy::monitor_switch::select_display(&active, index)
    else {
        return;
    };

    if let Some(prepared) = prepared {
        apply_selection(h, control_wake, s, Some(&prepared), &selected);
        #[cfg(any(test, feature = "test-support"))]
        return;
    }

    #[cfg(any(test, feature = "test-support"))]
    if let Some(fixture) = h.reconnect_fixture() {
        fixture
            .monitor_switches
            .lock()
            .unwrap()
            .push(selected.clone());
        apply_selection(h, control_wake, s, None, &selected);
    }
}

fn apply_selection(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    s: &Arc<Session>,
    prepared: Option<&crate::display_session::Ready>,
    selected: &str,
) {
    if s.stopping() {
        return;
    }
    if let Some(prepared) = prepared {
        let Some((output, changed)) = prepared.apply_monitor_switch(h, s, selected) else {
            tracing::debug!(
                client = %s.launch.client.name,
                selected = %selected,
                "ignoring monitor switch after owner stream disconnected or changed"
            );
            return;
        };
        let prepared_display = prepared.prepared_display_target().0;
        let overridden = butterpollo_media_policy::monitor_switch::override_for_selection(
            selected,
            &prepared_display,
        )
        .is_some();
        tracing::info!(
            client = %s.launch.client.name,
            selected = %selected,
            prepared = %prepared_display,
            overridden,
            output = %output,
            changed,
            "switched stream monitor"
        );
    } else {
        crate::display_session::Ready::publish_monitor_switch_outputs(h, s, selected, selected);
    }
    let _ = control_wake.send(&[1]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_input_policy::monitor_switch::{
        MODIFIER_ALT, MODIFIER_CTRL, MODIFIER_SHIFT, VK_CONTROL, VK_F1, VK_MENU, VK_SHIFT,
    };

    #[test]
    fn filter_input_queues_switches_swallows_fkeys_and_ignores_open_couch_menu() {
        let f = crate::state::test_support::Fixture::new();
        let client = f.client(u32::MAX);
        let launch = f.launch(client, Role::Stream);
        let session = Session::new(launch.clone(), Default::default());
        let mut peer = ControlPeer::new(
            &f.host,
            &launch,
            rusty_enet::PeerID(0),
            Some(session.clone()),
            &ControlSeqMemory::default(),
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(16);

        let f2 = VK_F1 + 1;
        // Before display setup publishes eligibility, shortcuts pass through untouched.
        peer.inputs = vec![
            input::Input::Keyboard {
                key: f2,
                modifiers: MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SHIFT,
                flags: 0,
                down: true,
            },
            input::Input::Keyboard {
                key: f2,
                modifiers: 0,
                flags: 0,
                down: false,
            },
        ];
        filter_input(&f.host, &mut peer, &session, &tx);
        assert_eq!(peer.inputs.len(), 2);
        assert!(rx.try_recv().is_err());

        session
            .monitor_switch_eligible
            .store(true, Ordering::Release);
        peer.inputs = vec![
            input::Input::Keyboard {
                key: VK_CONTROL,
                modifiers: 0,
                flags: 0,
                down: true,
            },
            input::Input::Keyboard {
                key: VK_MENU,
                modifiers: MODIFIER_CTRL,
                flags: 0,
                down: true,
            },
            input::Input::Keyboard {
                key: VK_SHIFT,
                modifiers: MODIFIER_CTRL | MODIFIER_ALT,
                flags: 0,
                down: true,
            },
            input::Input::Keyboard {
                key: f2,
                modifiers: MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SHIFT,
                flags: 0,
                down: true,
            },
            input::Input::Keyboard {
                key: f2,
                modifiers: MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SHIFT,
                flags: 0,
                down: true,
            },
            input::Input::Keyboard {
                key: f2,
                modifiers: 0,
                flags: 0,
                down: false,
            },
        ];
        filter_input(&f.host, &mut peer, &session, &tx);
        assert_eq!(peer.inputs.len(), 3);
        assert!(peer.inputs.iter().all(|e| matches!(
            e,
            input::Input::Keyboard { key, .. } if matches!(*key, VK_CONTROL | VK_MENU | VK_SHIFT)
        )));
        let (_, idx) = rx.try_recv().expect("switch 2 should be queued");
        assert_eq!(idx, 2);
        assert!(rx.try_recv().is_err());

        // While the couch menu is open, Ctrl+Alt+Shift+F2 passes through untouched.
        assert!(
            peer.couch
                .follow(&session, || effective_config(&f.host, &session.launch))
        );
        session.couch_menu.open().unwrap();
        peer.inputs = vec![input::Input::Keyboard {
            key: f2,
            modifiers: MODIFIER_CTRL | MODIFIER_ALT | MODIFIER_SHIFT,
            flags: 0,
            down: true,
        }];
        filter_input(&f.host, &mut peer, &session, &tx);
        assert_eq!(peer.inputs.len(), 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn apply_selection_updates_override_owner_and_guest_outputs_only() {
        let f = crate::state::test_support::Fixture::new();
        let owner_client = f.client(u32::MAX);
        let owner_launch = f.launch(owner_client, Role::Stream);
        let owner = Session::new(owner_launch.clone(), Default::default());

        let guest_client = f.client(u32::MAX);
        let mut guest_launch = f.launch(guest_client, Role::Stream);
        guest_launch.options.insert(
            butterpollo_session::multiclient::LAUNCH_OPTION.into(),
            "1".into(),
        );
        let guest = Session::new(guest_launch.clone(), Default::default());

        let mut remote_client = f.client(u32::MAX);
        remote_client.uuid = "remote-monitor".into();
        let remote_launch = f.launch(remote_client, Role::RemoteMonitor);
        let remote = Session::new(remote_launch.clone(), Default::default());

        *owner.output.write().unwrap() = r"\\.\DISPLAY1".into();
        *guest.output.write().unwrap() = r"\\.\DISPLAY1".into();
        *remote.output.write().unwrap() = r"\\.\DISPLAY1".into();

        let shared = Arc::new(crate::display_session::MonitorOverride::default());
        let owner_prep = crate::display_session::test_support::active_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let ready = owner_prep.display.clone();
        let guest_ready = crate::display_session::test_support::retained_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        // Simulate an earlier owner Ready still held by a shared capture worker across reconnect.
        let earlier_owner_ready = crate::display_session::test_support::retained_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let owner_gen = ready.bind_monitor_override(shared.clone(), true).unwrap();
        owner
            .monitor_switch_generation
            .store(owner_gen, Ordering::Release);
        guest_ready.bind_monitor_override(shared.clone(), false);
        earlier_owner_ready.bind_monitor_override(shared, true);
        {
            let mut targets = f.host.monitor_targets.lock().unwrap();
            targets.insert(owner_launch.id.clone(), Arc::downgrade(&ready));
        }
        {
            let mut sessions = f.host.sessions.lock().unwrap();
            sessions
                .active
                .insert(owner_launch.id.clone(), owner.clone());
            sessions
                .active
                .insert(guest_launch.id.clone(), guest.clone());
            sessions
                .active
                .insert(remote_launch.id.clone(), remote.clone());
        }

        let wake_rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        wake_rx.set_nonblocking(true).unwrap();
        let wake_tx = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        wake_tx.connect(wake_rx.local_addr().unwrap()).unwrap();

        apply_selection(&f.host, &wake_tx, &owner, Some(&ready), r"\\.\DISPLAY2");
        assert!(ready.has_monitor_override());
        assert_eq!(ready.output(), r"\\.\DISPLAY2");
        assert!(guest_ready.has_monitor_override());
        assert_eq!(guest_ready.output(), r"\\.\DISPLAY2");
        assert_eq!(earlier_owner_ready.output(), r"\\.\DISPLAY2");
        assert_eq!(*owner.output.read().unwrap(), r"\\.\DISPLAY2");
        assert_eq!(*guest.output.read().unwrap(), r"\\.\DISPLAY2");
        assert_eq!(*remote.output.read().unwrap(), r"\\.\DISPLAY1");
        assert!(wake_rx.recv(&mut [0; 4]).is_ok());

        // A dual-screen secondary session does not move guests when it switches monitors.
        let mut screen2_client = f.client(u32::MAX);
        screen2_client.uuid =
            butterpollo_session::state::second_screen_uuid(&owner_launch.client.uuid);
        let screen2_launch = f.launch(screen2_client, Role::Stream);
        let screen2 = Session::new(screen2_launch, Default::default());
        let screen2_prep = crate::display_session::test_support::active_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY3",
        );
        let screen2_ready = screen2_prep.display.clone();
        let screen2_gen = screen2_ready.monitor_override_generation().unwrap();
        screen2
            .monitor_switch_generation
            .store(screen2_gen, Ordering::Release);
        apply_selection(
            &f.host,
            &wake_tx,
            &screen2,
            Some(&screen2_ready),
            r"\\.\DISPLAY4",
        );
        assert_eq!(*screen2.output.read().unwrap(), r"\\.\DISPLAY4");
        assert_eq!(*guest.output.read().unwrap(), r"\\.\DISPLAY2");
        assert_eq!(guest_ready.output(), r"\\.\DISPLAY2");

        // Switching back to the prepared display clears the override across owner, guest, and shared source.
        apply_selection(&f.host, &wake_tx, &owner, Some(&ready), r"\\.\DISPLAY1");
        assert!(!ready.has_monitor_override());
        assert_eq!(ready.output(), r"\\.\DISPLAY1");
        assert!(!guest_ready.has_monitor_override());
        assert_eq!(guest_ready.output(), r"\\.\DISPLAY1");
        assert_eq!(earlier_owner_ready.output(), r"\\.\DISPLAY1");
        assert_eq!(*owner.output.read().unwrap(), r"\\.\DISPLAY1");
        assert_eq!(*guest.output.read().unwrap(), r"\\.\DISPLAY1");
        assert_eq!(*remote.output.read().unwrap(), r"\\.\DISPLAY1");
    }

    #[test]
    fn apply_selection_updates_shared_scope_non_guest_followers_and_cursors() {
        use butterpollo_input_policy::client_cursor::{CursorShapeRequest, Pointer};

        let f = crate::state::test_support::Fixture::new();
        let mut owner_client = f.client(u32::MAX);
        owner_client.uuid = "device-a".into();
        let owner_launch = f.launch(owner_client, Role::Stream);
        let owner = Session::new(owner_launch.clone(), Default::default());

        let mut peer_client = f.client(u32::MAX);
        peer_client.uuid = "device-b".into();
        let peer_launch = f.launch(peer_client, Role::Stream);
        let peer = Session::new(peer_launch.clone(), Default::default());

        let mut other_client = f.client(u32::MAX);
        other_client.uuid = "device-c".into();
        let other_launch = f.launch(other_client, Role::Stream);
        let other = Session::new(other_launch.clone(), Default::default());

        *owner.switch_scope.write().unwrap() = Some("shared-scope".into());
        *peer.switch_scope.write().unwrap() = Some("shared-scope".into());
        *other.switch_scope.write().unwrap() = Some("device-c".into());

        *owner.output.write().unwrap() = r"\\.\DISPLAY1".into();
        *peer.output.write().unwrap() = r"\\.\DISPLAY1".into();
        *other.output.write().unwrap() = r"\\.\DISPLAY3".into();

        // Arm client-drawn cursor sessions on peer and unrelated session, drain initial shape,
        // and confirm only the shared-scope follower is re-queued when owner switches monitors.
        let req = CursorShapeRequest {
            enabled: true,
            max_edge: 96,
            want_position: false,
            want_state: false,
        }
        .encode();
        let pixels: Arc<[u8]> = Arc::from(vec![255u8; 4 * 4 * 4]);
        let ptr = Pointer {
            width: 4,
            height: 4,
            hotspot: [0, 0],
            logic: false,
            pixels: &pixels,
        };
        for (sess, disp) in [(&peer, r"\\.\DISPLAY1"), (&other, r"\\.\DISPLAY3")] {
            assert_eq!(sess.client_cursor.on_request(&req, true, 1), Some(true));
            assert!(sess.client_cursor.note(Some(ptr), disp));
            assert!(
                sess.client_cursor
                    .take(1, Instant::now(), |_| Some(Ok(100)))
                    .is_some()
            );
            assert!(!sess.client_cursor.queued());
        }

        let shared = Arc::new(crate::display_session::MonitorOverride::default());
        let owner_prep = crate::display_session::test_support::active_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let owner_ready = owner_prep.display.clone();
        let peer_ready = crate::display_session::test_support::retained_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let owner_gen = owner_ready
            .bind_monitor_override(shared.clone(), true)
            .unwrap();
        owner
            .monitor_switch_generation
            .store(owner_gen, Ordering::Release);
        peer_ready.bind_monitor_override(shared, false);
        {
            let mut sessions = f.host.sessions.lock().unwrap();
            sessions
                .active
                .insert(owner_launch.id.clone(), owner.clone());
            sessions.active.insert(peer_launch.id.clone(), peer.clone());
            sessions
                .active
                .insert(other_launch.id.clone(), other.clone());
        }

        let wake_rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        wake_rx.set_nonblocking(true).unwrap();
        let wake_tx = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        wake_tx.connect(wake_rx.local_addr().unwrap()).unwrap();

        apply_selection(
            &f.host,
            &wake_tx,
            &owner,
            Some(&owner_ready),
            r"\\.\DISPLAY2",
        );
        assert_eq!(*owner.output.read().unwrap(), r"\\.\DISPLAY2");
        assert_eq!(*peer.output.read().unwrap(), r"\\.\DISPLAY2");
        assert!(peer.client_cursor.queued());
        assert_eq!(*other.output.read().unwrap(), r"\\.\DISPLAY3");
        assert!(!other.client_cursor.queued());
    }

    #[test]
    fn apply_selection_rejects_in_flight_switch_after_last_owner_disconnects() {
        let f = crate::state::test_support::Fixture::new();
        let mut owner_client = f.client(u32::MAX);
        owner_client.uuid = "device-a".into();
        let owner_launch = f.launch(owner_client, Role::Stream);
        let owner = Session::new(owner_launch.clone(), Default::default());

        let mut peer_client = f.client(u32::MAX);
        peer_client.uuid = "device-b".into();
        let peer_launch = f.launch(peer_client, Role::Stream);
        let peer = Session::new(peer_launch.clone(), Default::default());

        *owner.switch_scope.write().unwrap() = Some("shared-scope".into());
        *peer.switch_scope.write().unwrap() = Some("shared-scope".into());
        *owner.output.write().unwrap() = r"\\.\DISPLAY1".into();
        *peer.output.write().unwrap() = r"\\.\DISPLAY1".into();

        let shared = Arc::new(crate::display_session::MonitorOverride::default());
        let owner_prep = crate::display_session::test_support::active_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let owner_ready = owner_prep.display.clone();
        let peer_ready = crate::display_session::test_support::retained_output(
            &f.host,
            &Config::default(),
            r"\\.\DISPLAY1",
        );
        let owner_gen = owner_ready
            .bind_monitor_override(shared.clone(), true)
            .unwrap();
        owner
            .monitor_switch_generation
            .store(owner_gen, Ordering::Release);
        peer_ready.bind_monitor_override(shared.clone(), false);
        {
            let mut sessions = f.host.sessions.lock().unwrap();
            sessions
                .active
                .insert(owner_launch.id.clone(), owner.clone());
            sessions.active.insert(peer_launch.id.clone(), peer.clone());
        }

        let wake_rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        wake_rx.set_nonblocking(true).unwrap();
        let wake_tx = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        wake_tx.connect(wake_rx.local_addr().unwrap()).unwrap();

        // Owner disconnects while the worker still holds an upgraded `Arc<Ready>`.
        drop(owner_prep);
        apply_selection(
            &f.host,
            &wake_tx,
            &owner,
            Some(&owner_ready),
            r"\\.\DISPLAY2",
        );
        assert!(!shared.is_set());
        assert!(!owner_ready.has_monitor_override());
        assert_eq!(owner_ready.output(), r"\\.\DISPLAY1");
        assert_eq!(peer_ready.output(), r"\\.\DISPLAY1");
        assert_eq!(*owner.output.read().unwrap(), r"\\.\DISPLAY1");
        assert_eq!(*peer.output.read().unwrap(), r"\\.\DISPLAY1");
        assert!(wake_rx.recv(&mut [0; 4]).is_err());

        // Even if the same retained `Ready` resumes under a new session before the
        // old session's worker runs (and before `owner.stopping()` is observed), the
        // stale ownership generation must not mutate the resumed session's override.
        let resumed_prep = owner_ready
            .clone()
            .resume(&f.host.directory, &Config::default(), Default::default())
            .unwrap();
        let resumed_gen = resumed_prep
            .display
            .bind_monitor_override(shared.clone(), true)
            .unwrap();
        assert_ne!(resumed_gen, owner_gen);

        apply_selection(
            &f.host,
            &wake_tx,
            &owner,
            Some(&owner_ready),
            r"\\.\DISPLAY2",
        );
        assert!(!shared.is_set());
        assert!(!resumed_prep.display.has_monitor_override());
        assert_eq!(resumed_prep.display.output(), r"\\.\DISPLAY1");
        assert_eq!(peer_ready.output(), r"\\.\DISPLAY1");
        assert_eq!(*peer.output.read().unwrap(), r"\\.\DISPLAY1");
        assert!(wake_rx.recv(&mut [0; 4]).is_err());

        // The resumed session itself, holding the new generation, can switch monitors.
        let mut resumed_client = f.client(u32::MAX);
        resumed_client.uuid = "device-a".into();
        let resumed_launch = f.launch(resumed_client, Role::Stream);
        let resumed_owner = Session::new(resumed_launch, Default::default());
        *resumed_owner.switch_scope.write().unwrap() = Some("shared-scope".into());
        *resumed_owner.output.write().unwrap() = r"\\.\DISPLAY1".into();
        resumed_owner
            .monitor_switch_generation
            .store(resumed_gen, Ordering::Release);
        apply_selection(
            &f.host,
            &wake_tx,
            &resumed_owner,
            Some(&resumed_prep.display),
            r"\\.\DISPLAY2",
        );
        assert!(shared.is_set());
        assert_eq!(resumed_prep.display.output(), r"\\.\DISPLAY2");
        assert_eq!(*resumed_owner.output.read().unwrap(), r"\\.\DISPLAY2");
        assert_eq!(*peer.output.read().unwrap(), r"\\.\DISPLAY2");
        assert!(wake_rx.recv(&mut [0; 4]).is_ok());
    }
}
