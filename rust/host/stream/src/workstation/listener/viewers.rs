//! Keep live view-only transports on their exact pinned sources across a
//! publisher disconnect. No new source or controller authority is created.

use super::*;

pub(super) struct Audience {
    pub members: Vec<(Viewer, Vec<video::Sender>)>,
    pub started: Instant,
}

pub(super) struct SharedFeeds<S: WindowSource> {
    pub feeds: Vec<Feed<S>>,
    pub ids: Vec<u64>,
    pub audience: Audience,
}

/// Resolves the browser feed index only when `feeds` and `ids` are strictly
/// aligned and the selected index is in bounds, preventing out-of-bounds
/// panics or cross-application misrouting if inputs ever diverge.
fn select_browser_track(feeds_len: usize, ids: &[u64], target: Option<u64>) -> Option<usize> {
    if feeds_len != ids.len() {
        return None;
    }
    browser_track(ids, target).filter(|&index| index < feeds_len)
}

/// Keep the same sender (including its original encrypted track index) for
/// each surviving window. The next negotiated layout assigns fresh indices.
pub(super) fn retire_window<S: WindowSource>(
    feeds: &mut Vec<Feed<S>>,
    ids: &mut Vec<u64>,
    members: &mut [(Viewer, Vec<video::Sender>)],
    index: usize,
) {
    feeds.remove(index).retire();
    ids.remove(index);
    for (_, outputs) in members {
        if index < outputs.len() {
            outputs.remove(index);
        }
    }
}

fn viewer_packet_authorized(
    stopping: bool,
    expected: &Attachment,
    auth_gate: &VideoAuthGate<'_>,
    recheck_locked: impl FnOnce() -> bool,
) -> bool {
    !stopping && expected.viewer_current() && auth_gate.allow(recheck_locked)
}

pub(super) struct ViewerRelay<'a, D: ChildDesktop> {
    pub live: &'a Mutex<Live<D>>,
    pub auth_epoch: &'a AtomicU64,
    pub owner_grant: Option<&'a (dyn Fn() -> bool + Send + Sync)>,
    pub h: &'a Shared,
    pub services: &'a dyn Services,
    pub publisher: &'a Attachment,
}

impl<D: ChildDesktop> ViewerRelay<'_, D> {
    fn stopping(&self) -> bool {
        self.h.stop.load(Ordering::Acquire)
            || self.h.restart.load(Ordering::Acquire)
            || self.h.work_access.disconnect_pending()
    }

    /// The socket write is outside the coordinator lock. Check the original
    /// publisher, the recipient and its exact encrypted route before each
    /// packet, including packets from the middle of a large keyframe.
    pub(super) fn deliver<S: WindowSource<Encoded = AccessUnit>>(
        &self,
        members: &mut Vec<(Viewer, Vec<video::Sender>)>,
        feed: &mut Feed<S>,
        index: usize,
        timestamp: u32,
        scratch: &mut PacketScratch,
    ) -> Result<(), Error> {
        if members.is_empty() {
            return Ok(());
        }
        let mut current = 0;
        while current < members.len() {
            let auth_gate = VideoAuthGate::snapshot(self.auth_epoch, self.owner_grant);
            if self.stopping()
                || !self
                    .live
                    .lock()
                    .is_ok_and(|live| live.publisher_surface_live(self.publisher))
            {
                return Err(Error::Denied);
            }
            let (viewer, senders) = &mut members[current];
            if senders.is_empty() {
                current += 1;
                continue;
            }
            let Some(sender) = senders.get_mut(index) else {
                members.remove(current);
                continue;
            };
            let staged = stage_video_packets_unlocked(feed, self.live, sender, timestamp, scratch);
            let keep = match staged {
                Ok(Some((owner, track))) => {
                    let expected = &viewer.member;
                    let authorized = || {
                        viewer_packet_authorized(self.stopping(), expected, &auth_gate, || {
                            self.live.lock().is_ok_and(|live| {
                                live.publisher_surface_live(self.publisher)
                                    && live.allows_video_packet(expected, track)
                            })
                        })
                    };
                    let ok = deliver_staged_video(
                        self.services,
                        authorized,
                        expected,
                        &owner,
                        track,
                        scratch.as_slice(),
                        Instant::now() + VIDEO_PICTURE_SEND_BUDGET,
                        |record, limit| viewer.socket.send_until(record, limit),
                    )
                    .is_ok();
                    // Reclaim the viewer's leased packet buffers immediately outside
                    // the coordinator lock before advancing to the next viewer, removing
                    // a failed viewer, or returning to idle waits in `continue_viewers`.
                    scratch.clear();
                    ok
                }
                Ok(None) => true,
                Err(_) => false,
            };
            if keep {
                current += 1;
            } else {
                members.remove(current);
            }
        }
        Ok(())
    }
}

/// Move the actual feeds, signed senders, sockets and timestamp origin together.
/// The native publisher loop has already discharged its controller pin.
/// WebRTC peers can share one selected track with the surviving paired viewers.
#[allow(clippy::too_many_arguments)]
pub(super) fn continue_viewers<D, S>(
    coordinator: Arc<Mutex<Live<D>>>,
    auth_epoch: Arc<AtomicU64>,
    owner_grant: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    services: Arc<dyn Services>,
    h: Shared,
    owner: Attachment,
    token: u64,
    mut shared: SharedFeeds<S>,
) where
    D: ChildDesktop + Send + 'static,
    S: WindowSource<Encoded = AccessUnit> + Send + 'static,
{
    let mut claim = BrowserClaim::new(services.clone(), owner.clone(), token);
    let relay = ViewerRelay {
        live: &coordinator,
        auth_epoch: auth_epoch.as_ref(),
        owner_grant: owner_grant.as_deref(),
        h: &h,
        services: services.as_ref(),
        publisher: &owner,
    };
    let mut video_scratch = PacketScratch::default();
    let mut browser: Option<(usize, Attachment, Receiver)> = None;
    loop {
        let exit = 'stream: loop {
            if relay.stopping() || services.browser_driver_stop_requested(&owner, token) {
                break BrowserExit::Stopped;
            }
            let subscriber = {
                let Ok(live) = coordinator.lock() else {
                    break BrowserExit::Failed;
                };
                if !live.publisher_surface_live(&owner) {
                    break BrowserExit::Closed;
                }
                // A stale WebRTC membership cannot revoke a native viewer.
                services
                    .browser_viewer_member(&owner)
                    .filter(|viewer| source_member_live(&*live, &owner, Some(viewer)).1)
            };
            let SharedFeeds {
                feeds,
                ids,
                audience,
            } = &mut shared;
            if feeds.len() != ids.len() {
                break BrowserExit::Failed;
            }
            audience
                .members
                .retain_mut(|(viewer, outputs)| viewer.poll(&coordinator, feeds, outputs).is_ok());
            let native = !audience.members.is_empty();
            let pending = services.browser_pending(&owner);
            if !native && subscriber.is_none() {
                break if pending {
                    BrowserExit::Failed
                } else {
                    BrowserExit::Idle
                };
            }
            let target = services.browser_video_app();
            // The grant may already be exchanged before work-attach resolves
            // the selected application. Keep pins but perform no idle capture.
            if !native && !pending {
                butterpollo_win_graphics::timing::wait(Duration::from_millis(15));
                continue;
            }
            if !native && (ids.len() != 1 || ids.first().copied() != target) {
                prune_browser_feeds(feeds, ids, target, false);
            }
            let selected = select_browser_track(feeds.len(), ids, target);
            if !pending
                || browser.as_ref().is_some_and(|(index, member, _)| {
                    Some(*index) != selected || Some(member) != subscriber.as_ref()
                })
            {
                browser = None;
            }
            if pending && browser.is_none() {
                if let (Some(index), Some(viewer)) = (selected, subscriber) {
                    let Ok(mut live) = coordinator.lock() else {
                        break BrowserExit::Failed;
                    };
                    if let Some(feed) = feeds.get_mut(index)
                        && let Ok(receiver) = feed.subscribe(&mut *live, &viewer)
                    {
                        browser = Some((index, viewer, receiver));
                    } else if !native {
                        break BrowserExit::Failed;
                    }
                } else if !native {
                    break BrowserExit::Failed;
                }
            }
            if feeds.is_empty() {
                break BrowserExit::Failed;
            }
            let mut failed = None;
            for (index, feed) in feeds.iter_mut().enumerate() {
                if relay.stopping() || services.browser_driver_stop_requested(&owner, token) {
                    break 'stream BrowserExit::Stopped;
                }
                match feed.advance_unlocked(&*coordinator, u32::MAX) {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(_) => {
                        failed = Some(index);
                        break;
                    }
                }
                if let Some((track, _, receiver)) = &mut browser
                    && *track == index
                {
                    let Some(&app_id) = ids.get(index) else {
                        break 'stream BrowserExit::Failed;
                    };
                    let mut key = false;
                    if feed
                        .deliver_unlocked(&*coordinator, receiver, |m, _, unit| {
                            key = services.browser_video(m, app_id, unit);
                            true
                        })
                        .is_err()
                    {
                        browser = None;
                    } else if key {
                        feed.request_keyframe();
                    }
                }
                let timestamp = (audience.started.elapsed().as_micros() * 90 / 1000) as u32;
                if relay
                    .deliver(
                        &mut audience.members,
                        feed,
                        index,
                        timestamp,
                        &mut video_scratch,
                    )
                    .is_err()
                {
                    break 'stream BrowserExit::Closed;
                }
            }
            if let Some(index) = failed {
                // A failed isolation check stops the whole stream. Losing
                // one capture target must not revoke healthy sibling tracks.
                let affected = {
                    let Ok(mut live) = coordinator.lock() else {
                        break BrowserExit::Failed;
                    };
                    if live.recheck_isolation().is_err() || !live.publisher_surface_live(&owner) {
                        break BrowserExit::Failed;
                    }
                    if let Some(app) = services.browser_video_app()
                        && ids.get(index).copied() == Some(app)
                    {
                        services.browser_pending_visits(&owner)
                    } else {
                        Vec::new()
                    }
                };
                retire_window(feeds, ids, &mut audience.members, index);
                services.publisher_pinned(&owner, ids);
                if let Some((track, _, _)) = &mut browser {
                    if *track == index {
                        browser = None;
                    } else if *track > index {
                        *track -= 1;
                    }
                }
                close_pending_visits(services.as_ref(), affected);
                if feeds.is_empty() {
                    break BrowserExit::Failed;
                }
            }
            butterpollo_win_graphics::timing::wait(Duration::from_millis(4));
        };
        let finish = {
            let _live = coordinator.lock();
            finish_browser_driver(&mut claim, services.as_ref(), &owner, exit)
        };
        let failed = match finish {
            BrowserDriverFinish::Keep => continue,
            BrowserDriverFinish::Release => Vec::new(),
            BrowserDriverFinish::Failed(visits) => visits,
        };
        drop(browser);
        for feed in &mut shared.feeds {
            feed.retire();
        }
        drop(shared);
        claim.release();
        close_pending_visits(services.as_ref(), failed);
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        recovery::{Mutation, Outcome, Recovery},
        worker::{self, Action, Inventory, Services},
    };
    use butterpollo_session::{
        state::Client,
        workstation::{
            AccessPath, ClipboardBoundary, DeviceBoundary, Effects, InputBoundary,
            IsolationEvidence, LockPolicy, MediaBoundary, PresentationId, SessionEvidence,
            SessionIdentity,
            access::{AccessStore, Grant, Update},
            provider::{
                Coordinator, DeviceSession, ProviderError, ProviderFrame, ProviderSession,
                ProviderStart, WorkstationProvider,
            },
        },
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;

    struct ViewerEmitStub;

    impl Recovery for ViewerEmitStub {
        fn restore_if_owned(&self, _: &Mutation) -> anyhow::Result<Outcome> {
            Ok(Outcome::AlreadyReleased)
        }
    }

    impl Services for ViewerEmitStub {
        fn interrupt(&self) {}
        fn approved(&self) -> Option<butterpollo_session::workstation::catalog::Approved> {
            Some(Default::default())
        }
        fn observe(&self, _: &ProviderSession) -> worker::Result<IsolationEvidence> {
            unreachable!()
        }
        fn first_frame(
            &self,
            _: &ProviderSession,
            _: PresentationId,
        ) -> worker::Result<ProviderFrame> {
            unreachable!()
        }
        fn effects(&self, _: u64, _: Effects) -> worker::Result<()> {
            Ok(())
        }
        fn shutdown(&self, _: u64) -> worker::Result<()> {
            Ok(())
        }
        fn inventory(&self, _: &ProviderSession) -> worker::Result<Inventory> {
            Ok(Inventory::default())
        }
        fn plan(&self, _: u64, _: &Action) -> worker::Result<Vec<Mutation>> {
            Ok(vec![])
        }
        fn execute(
            &self,
            _: &ProviderSession,
            _: &Action,
            _: &dyn Fn() -> bool,
        ) -> worker::Result<()> {
            Ok(())
        }
        fn emit(
            &self,
            m: &Attachment,
            track: (u64, u64),
            packets: &[Vec<u8>],
            send: &mut dyn FnMut(&[u8]) -> bool,
        ) -> bool {
            if packets.is_empty() {
                return false;
            }
            for packet in packets {
                let Ok(record) = work_bind::video_record(m.generation, track, packet) else {
                    return false;
                };
                if !send(&record) {
                    return false;
                }
            }
            true
        }
    }

    struct StubProvider {
        sample: u64,
    }

    impl StubProvider {
        fn identity() -> SessionIdentity {
            SessionIdentity {
                provider: "test".into(),
                session_id: 2,
                account: "test".into(),
                logon_id: 3,
                desktop: "default".into(),
                worker_pid: 4,
                worker_created: 5,
            }
        }
    }

    impl WorkstationProvider for StubProvider {
        fn initialize(
            &mut self,
            request: &ProviderStart,
        ) -> Result<ProviderSession, ProviderError> {
            Ok(ProviderSession {
                generation: request.generation,
                identity: Self::identity(),
            })
        }

        fn observe(
            &mut self,
            _session: &ProviderSession,
        ) -> Result<IsolationEvidence, ProviderError> {
            self.sample += 1;
            Ok(IsolationEvidence {
                sample: self.sample,
                session: SessionEvidence {
                    target: Self::identity(),
                    console_session_id: 1,
                    console_account: "test".into(),
                    target_active: true,
                    console_active: true,
                },
                media: MediaBoundary {
                    display_lease: 1,
                    audio_lease: 2,
                    display_bound: true,
                    audio_bound: true,
                },
                input: InputBoundary {
                    desktop_lease: 3,
                    targets_worker: true,
                    console_isolated: true,
                    supported: true,
                },
                clipboard: ClipboardBoundary {
                    clipboard_lease: 4,
                    isolated: true,
                },
                device: DeviceBoundary {
                    device_lease: 5,
                    isolated: true,
                },
            })
        }

        fn first_frame(
            &mut self,
            session: &ProviderSession,
            presentation: PresentationId,
        ) -> Result<ProviderFrame, ProviderError> {
            Ok(ProviderFrame {
                identity: session.identity.clone(),
                presentation,
                sequence: 1,
            })
        }

        fn apply_effects(&mut self, _: u64, _: Effects) -> Result<(), ProviderError> {
            Ok(())
        }

        fn shutdown(&mut self, _: u64) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    #[test]
    fn viewer_relay_gate_cuts_off_revoked_or_edited_viewer_immediately_even_with_live_owner_grant()
    {
        let dir =
            std::env::temp_dir().join(format!("rl-viewer-relay-gate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = AccessStore::new(&dir);

        let make_client = |uuid: &str, name: &str| Client {
            name: name.into(),
            cert: butterpollo_crypto::crypto::Identity::generate()
                .unwrap()
                .certificate,
            uuid: uuid.into(),
            perm: butterpollo_session::native::VIEW,
            enabled: true,
            extra: BTreeMap::new(),
        };
        let clients = [
            make_client("controller-1", "Controller"),
            make_client("viewer-1", "Viewer"),
        ];

        let snap = store.snapshot(&clients).unwrap();
        let ctrl_id = snap
            .devices
            .iter()
            .find(|d| d.name == "Controller")
            .unwrap()
            .id
            .clone();
        let viewer_id = snap
            .devices
            .iter()
            .find(|d| d.name == "Viewer")
            .unwrap()
            .id
            .clone();

        let snap = store
            .update(
                &clients,
                Update::Grant {
                    expected_revision: snap.revision,
                    id: ctrl_id,
                    grant: Grant {
                        control: true,
                        ..Grant::view_only()
                    },
                },
            )
            .unwrap();
        let snap = store
            .update(
                &clients,
                Update::Grant {
                    expected_revision: snap.revision,
                    id: viewer_id.clone(),
                    grant: Grant::view_only(),
                },
            )
            .unwrap();

        let owner_access = store
            .control_evidence(&clients, &clients[0], AccessPath::Lan)
            .unwrap();
        let owner_watch = owner_access.watch_grant();

        let mut coordinator = Coordinator::new(StubProvider { sample: 0 });
        let pres = PresentationId::new();
        let owner_dev = DeviceSession::new("controller-1", true, true);
        let attempt = coordinator
            .begin_paired_start(
                owner_dev.clone(),
                owner_access,
                pres,
                LockPolicy::DisconnectOnLock,
            )
            .unwrap();
        let live_owner = coordinator
            .complete_paired_start(attempt, None, || {
                Some((
                    owner_dev.clone(),
                    store
                        .control_evidence(&clients, &clients[0], AccessPath::Lan)
                        .unwrap(),
                ))
            })
            .unwrap()
            .attachment;

        let viewer_dev = DeviceSession::new("viewer-1", true, true);
        let v_access = store
            .viewer_evidence(&clients, &clients[1], AccessPath::Lan)
            .unwrap();
        let v_attempt = coordinator
            .begin_paired_viewer(&live_owner, viewer_dev.clone(), v_access)
            .unwrap();
        let viewer = coordinator
            .complete_paired_viewer(v_attempt, None, || {
                Some((
                    viewer_dev.clone(),
                    store
                        .viewer_evidence(&clients, &clients[1], AccessPath::Lan)
                        .unwrap(),
                ))
            })
            .unwrap();
        assert!(viewer.viewer_current());

        // `auth_epoch` stays unchanged and `owner_watch()` stays true while ONLY the
        // viewer's grant is edited/revoked mid-picture.
        let auth_epoch = AtomicU64::new(7);
        let gate = VideoAuthGate::snapshot(&auth_epoch, Some(&owner_watch));
        let locked_rechecks = AtomicUsize::new(0);
        let packets = vec![vec![1u8; 64], vec![2u8; 64], vec![3u8; 64]];
        let mut sent = 0usize;
        let mut rev = snap.revision;

        let res = deliver_staged_video(
            &ViewerEmitStub,
            || {
                viewer_packet_authorized(false, &viewer, &gate, || {
                    locked_rechecks.fetch_add(1, Ordering::AcqRel);
                    true
                })
            },
            &viewer,
            &viewer,
            (10, 20),
            &packets,
            Instant::now() + Duration::from_secs(2),
            |_, _| {
                sent += 1;
                if sent == 1 {
                    // Even a same-value edit to the viewer's grant rotates grant_id
                    // and invalidates the live ViewerPermit without touching owner_grant or auth_epoch.
                    let updated = store
                        .update(
                            &clients,
                            Update::Grant {
                                expected_revision: rev,
                                id: viewer_id.clone(),
                                grant: Grant::view_only(),
                            },
                        )
                        .unwrap();
                    rev = updated.revision;
                }
                Ok(())
            },
        );
        assert_eq!(res, Err(Error::Unavailable));
        assert_eq!(
            sent, 1,
            "edited viewer must be cut off immediately before packet 2"
        );
        assert!(owner_watch(), "controller grant remained live throughout");
        assert!(!viewer.viewer_current());
        assert_eq!(
            locked_rechecks.load(Ordering::Acquire),
            0,
            "lock-free ViewerPermit check must reject immediately without relying on auth_epoch"
        );

        // Re-admit the viewer and verify full revocation also cuts off mid-picture immediately.
        let _ = coordinator.revoke("viewer-1");
        let v_access2 = store
            .viewer_evidence(&clients, &clients[1], AccessPath::Lan)
            .unwrap();
        let v_attempt2 = coordinator
            .begin_paired_viewer(&live_owner, viewer_dev.clone(), v_access2)
            .unwrap();
        let viewer2 = coordinator
            .complete_paired_viewer(v_attempt2, None, || {
                Some((
                    viewer_dev.clone(),
                    store
                        .viewer_evidence(&clients, &clients[1], AccessPath::Lan)
                        .unwrap(),
                ))
            })
            .unwrap();
        assert!(viewer2.viewer_current());

        let mut sent2 = 0usize;
        let res2 = deliver_staged_video(
            &ViewerEmitStub,
            || {
                viewer_packet_authorized(false, &viewer2, &gate, || {
                    locked_rechecks.fetch_add(1, Ordering::AcqRel);
                    true
                })
            },
            &viewer2,
            &viewer2,
            (10, 20),
            &packets,
            Instant::now() + Duration::from_secs(2),
            |_, _| {
                sent2 += 1;
                if sent2 == 1 {
                    store
                        .update(
                            &clients,
                            Update::Grant {
                                expected_revision: rev,
                                id: viewer_id.clone(),
                                grant: Grant::default(),
                            },
                        )
                        .unwrap();
                }
                Ok(())
            },
        );
        assert_eq!(res2, Err(Error::Unavailable));
        assert_eq!(
            sent2, 1,
            "revoked viewer must be cut off immediately before packet 2"
        );
        assert!(owner_watch(), "controller grant remained live throughout");
        assert!(!viewer2.viewer_current());
        assert_eq!(locked_rechecks.load(Ordering::Acquire), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn browser_track_selection_preserves_surviving_feed_after_stalled_slot_and_rejects_mismatch() {
        // After worker A stalls on teardown in [A=101, B=202], reconciled handoff
        // keeps B at index 0 with its exact viewer sender and rejects stalled A.
        let mut feeds = Vec::new();
        let mut ids = vec![101u64, 202];
        let mut members = vec![("viewer-1", vec!["sender_A", "sender_B"])];
        assert!(collect_drained_slots(
            vec![None, Some("feed_B")],
            &mut feeds,
            &mut ids,
            &mut members,
        ));
        let selected_b = select_browser_track(feeds.len(), &ids, Some(202));
        assert_eq!(selected_b, Some(0));
        assert_eq!(feeds[selected_b.unwrap()], "feed_B");
        assert_eq!(members[0].1[selected_b.unwrap()], "sender_B");
        assert_eq!(select_browser_track(feeds.len(), &ids, Some(101)), None);

        // Defensively reject misaligned feeds/ids rather than indexing out of bounds
        // or mapping app A onto app B's surviving feed.
        assert_eq!(select_browser_track(1, &[101, 202], Some(202)), None);
        assert_eq!(select_browser_track(1, &[101, 202], Some(101)), None);
    }
}
