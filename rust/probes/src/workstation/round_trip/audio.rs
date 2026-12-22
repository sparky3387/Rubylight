//! Private duplex Work audio through a real host coordinator and Nightjar
//! session. All endpoint observations and 48 kHz samples are synthetic.

use super::binding::Paired;
use super::{
    AttachRequest, Calls, CoordinatorPhase, DeviceSession, ProviderError, SCOPE, STAMP, TestHost,
    Worker, accept, client, connected, host,
};
use Direction::{Microphone, Playback};
use host::PeripheralClass::{Microphone as MicGrant, Playback as PlaybackGrant};
use host::provider::audio::{AudioPort, AudioWorker, Link, PlaybackBlock, Route};
use nightjar_core::work_audio::{Audio, Block, Direction, Error, Pending};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Fixture {
    pub(super) replaced: AtomicBool,
    pub(super) at_delivery: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub(super) lost: AtomicBool,
    pub(super) lose_on_check: AtomicU32,
    replace_during_read: AtomicBool,
    unavailable: AtomicBool,
    opened: AtomicU32,
    playback_closed: AtomicU32,
    mic_closed: AtomicU32,
    pub(super) burst: AtomicU32,
    pub(super) expired_prefix: AtomicU32,
    pub(super) reads: AtomicU32,
    pub(super) writes: AtomicU32,
}

impl Fixture {
    fn before_delivery(&self) {
        let revoke = self.at_delivery.lock().unwrap().take();
        if let Some(revoke) = revoke {
            revoke();
        }
    }
}

struct Port(Route, Arc<Calls>);

impl Drop for Port {
    fn drop(&mut self) {
        let f = &self.1.audio;
        match self.0.direction() {
            Playback => &f.playback_closed,
            Microphone => &f.mic_closed,
        }
        .fetch_add(1, SeqCst);
    }
}

fn captured() -> Result<Block, Error> {
    Block::new(Microphone, &[-312; 240])
}

impl AudioPort for Port {
    fn recheck(&self) -> Result<&Route, ProviderError> {
        if self
            .1
            .audio
            .lose_on_check
            .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
            == Ok(1)
        {
            self.1.audio.lost.store(true, SeqCst);
        }
        if self.1.audio.lost.load(SeqCst) || self.1.audio.replaced.load(SeqCst) {
            return Err(ProviderError::Unavailable);
        }
        Ok(&self.0)
    }

    fn playback(
        &mut self,
        limit: usize,
        authorized: &dyn Fn() -> bool,
    ) -> Result<Vec<PlaybackBlock>, ProviderError> {
        assert_eq!(self.0.direction(), Playback);
        let f = &self.1.audio;
        f.before_delivery();
        if !authorized() {
            return Ok(Vec::new());
        }
        f.reads.fetch_add(1, SeqCst);
        if f.replace_during_read.load(SeqCst) {
            f.replaced.store(true, SeqCst);
        }
        let at = Instant::now();
        let count = (f.burst.load(SeqCst) as usize).max(1).min(limit);
        Ok((0..count)
            .map(|index| PlaybackBlock {
                captured: if index < f.expired_prefix.load(SeqCst) as usize {
                    at - Duration::from_millis(50)
                } else {
                    at
                },
                block: Block::new(Playback, &[543 + index as i16; 480]).unwrap(),
            })
            .collect())
    }

    fn microphone(
        &mut self,
        block: &Block,
        _started: Instant,
        authorized: &dyn Fn() -> bool,
    ) -> Result<(), ProviderError> {
        assert_eq!(self.0.direction(), Microphone);
        assert_eq!(block.direction(), Microphone);
        assert_eq!(block.samples(), &[-312; 240]);
        self.1.audio.before_delivery();
        if !authorized() {
            return Ok(());
        }
        self.1.audio.writes.fetch_add(1, SeqCst);
        Ok(())
    }
}

impl AudioWorker for Worker {
    fn open_audio(&mut self, route: &Route) -> Result<Option<Box<dyn AudioPort>>, ProviderError> {
        assert_eq!(route.session().identity.worker_pid, STAMP.pid);
        assert_eq!(route.session().identity.logon_id, STAMP.logon);
        assert_eq!(route.leases(), (11, 15));
        if self.calls.audio.unavailable.load(SeqCst) {
            return Ok(None);
        }
        self.calls.audio.opened.fetch_add(1, SeqCst);
        Ok(Some(Box::new(Port(route.clone(), self.calls.clone()))))
    }
}

struct Pair {
    calls: Arc<Calls>,
    host: TestHost,
    owner: host::Attachment,
    client: client::WorkSession,
    stamp: client::FrameStamp,
}

impl Pair {
    fn new() -> Self {
        let (calls, host, _, live) = connected();
        let owner = live.attachment;
        let mut client = client::WorkSession::new();
        client.negotiate(client::WorkOffer::Compatible);
        let request = client.begin_attach(SCOPE).unwrap().request;
        let stamp = accept(host.workstation().unwrap(), &mut client, request, &owner);
        for direction in [Playback, Microphone] {
            assert!(Pending::new(&mut client, stamp, direction).is_err());
        }
        client.accept_frame(stamp).unwrap();
        Self {
            calls,
            host,
            owner,
            client,
            stamp,
        }
    }

    fn grant(&mut self, list: &[host::PeripheralClass]) {
        self.host
            .grant(
                "device",
                host::Permissions {
                    viewer: Some(self.owner.presentation),
                    control: true,
                    peripherals: list.iter().copied().collect(),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    fn bind(&mut self, direction: Direction) -> (Link, Audio) {
        let pending = Pending::new(&mut self.client, self.stamp, direction).unwrap();
        let (link, invitation) = self
            .host
            .bind_audio(&self.owner, pending.request())
            .unwrap();
        let audio = pending
            .accept(&self.client, &self.owner.workspace_token(), invitation)
            .unwrap();
        (link, audio)
    }

    fn receive(&mut self, link: Link, playback: &mut Audio, now: Instant) {
        let record = self.host.playback(&self.owner, link).unwrap().unwrap();
        assert_eq!(record.len(), 1016);
        playback
            .receive_playback(&self.client, &record, now)
            .unwrap();
    }
}

#[test]
fn duplex_delivery_authenticates_before_io_and_consumes_each_block_once() {
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant, MicGrant]);
    let (out, mut speakers) = p.bind(Playback);
    let (input, mut mic) = p.bind(Microphone);
    let now = Instant::now();
    let record = p.host.playback(&p.owner, out).unwrap().unwrap();
    assert!(p.host.playback(&p.owner, input).is_err());
    assert!(p.host.microphone(&p.owner, input, &record).is_err());
    assert!(
        speakers
            .microphone(&p.client, || panic!("wrong direction"))
            .is_err()
    );
    speakers.receive_playback(&p.client, &record, now).unwrap();
    speakers
        .play(&p.client, now, |samples| {
            assert_eq!(samples, &[543; 480]);
            Ok(())
        })
        .unwrap();
    assert!(speakers.receive_playback(&p.client, &record, now).is_err());
    assert!(
        speakers
            .play(&p.client, now, |_| panic!("duplicate playout"))
            .is_err()
    );

    let delayed = mic.microphone(&p.client, captured).unwrap();
    let packet = mic.microphone(&p.client, captured).unwrap();
    assert_eq!(packet.len(), 536);
    let mut corrupt = packet.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    assert!(p.host.microphone(&p.owner, out, &packet).is_err());
    assert!(p.host.microphone(&p.owner, input, &corrupt).is_err());
    assert_eq!(p.calls.audio.writes.load(SeqCst), 0);
    p.host.microphone(&p.owner, input, &packet).unwrap();
    for stale in [&packet, &delayed] {
        assert!(p.host.microphone(&p.owner, input, stale).is_err());
    }
    assert_eq!(p.calls.audio.writes.load(SeqCst), 1);
    assert_eq!(p.calls.audio.reads.load(SeqCst), 1);
}

#[test]
fn explicit_grants_and_local_consent_are_independent_across_rebinds() {
    let mut p = Pair::new();
    for direction in [Playback, Microphone] {
        let pending = Pending::new(&mut p.client, p.stamp, direction).unwrap();
        assert!(matches!(
            p.host.bind_audio(&p.owner, pending.request()),
            Err(Error::Denied)
        ));
    }
    assert_eq!(p.calls.audio.opened.load(SeqCst), 0);
    p.grant(&[PlaybackGrant, MicGrant]);
    let (out, mut speakers) = p.bind(Playback);
    let (old, mut mic) = p.bind(Microphone);
    let packet = mic.microphone(&p.client, captured).unwrap();
    p.grant(&[PlaybackGrant]);
    assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 1);
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 0);
    p.client.stop_audio(client::AudioDirection::Microphone);
    assert!(mic.microphone(&p.client, || panic!("no consent")).is_err());
    p.grant(&[PlaybackGrant, MicGrant]);
    assert!(p.host.microphone(&p.owner, old, &packet).is_err());
    let (new, mut fresh) = p.bind(Microphone);
    assert!(p.host.close_audio(&p.owner, old).is_err());
    assert!(p.host.microphone(&p.owner, new, &packet).is_err());
    let fresh_packet = fresh.microphone(&p.client, captured).unwrap();
    p.host.microphone(&p.owner, new, &fresh_packet).unwrap();
    let now = Instant::now();
    p.receive(out, &mut speakers, now);
    p.client.stop_audio(client::AudioDirection::Playback);
    assert!(
        speakers
            .play(&p.client, now, |_| panic!("old output"))
            .is_err()
    );
    p.host.close_audio(&p.owner, out).unwrap();
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);
    assert!(fresh.microphone(&p.client, captured).is_ok());
    p.host.revoke("device").unwrap();
    assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 2);
    assert_eq!(p.calls.audio.writes.load(SeqCst), 1);
}

#[test]
fn repeated_playback_pulls_reuse_the_bounded_verification_not_full_pin_checks() {
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant]);
    let (out, mut speakers) = p.bind(Playback);
    let observes = p.calls.worker_observes.load(SeqCst);
    let reads = p.calls.audio.reads.load(SeqCst);
    for _ in 0..8 {
        p.receive(out, &mut speakers, Instant::now());
    }
    assert!(p.calls.audio.reads.load(SeqCst) >= reads + 8);
    // Eight pulls within one verification period must not perform the
    // blocking provider/full-pin observation per pull.
    assert!(
        p.calls.worker_observes.load(SeqCst) <= observes + 1,
        "playback pulls still ran full observations"
    );
}

#[test]
fn revocation_isolation_loss_and_route_stop_fence_the_next_playback_batch() {
    // Grant withdrawal: the live playback port is retired and the next pull
    // fails before any queued block can be sealed.
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant]);
    let (out, mut speakers) = p.bind(Playback);
    p.receive(out, &mut speakers, Instant::now());
    p.grant(&[]);
    assert!(p.host.playback(&p.owner, out).is_err());
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);

    // Isolation/lease loss observed by the route check fences the next batch.
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant]);
    let (out, _speakers) = p.bind(Playback);
    p.calls.audio.lost.store(true, SeqCst);
    assert!(p.host.playback(&p.owner, out).is_err());
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);
    assert_eq!(p.host.phase(), CoordinatorPhase::Blocked);

    // Explicit route stop retires the port; a new binding is required.
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant]);
    let (out, _speakers) = p.bind(Playback);
    p.host.close_audio(&p.owner, out).unwrap();
    assert!(p.host.playback(&p.owner, out).is_err());
}

#[test]
fn lost_or_replaced_child_endpoint_retires_both_directions_before_publish() {
    for during in [false, true] {
        let mut p = Pair::new();
        p.grant(&[PlaybackGrant, MicGrant]);
        let (out, _speakers) = p.bind(Playback);
        let (input, mut mic) = p.bind(Microphone);
        let packet = mic.microphone(&p.client, captured).unwrap();
        let f = &p.calls.audio;
        if during {
            f.replace_during_read.store(true, SeqCst);
        } else {
            f.lost.store(true, SeqCst);
        }
        assert!(p.host.playback(&p.owner, out).is_err());
        assert_eq!(f.reads.load(SeqCst), u32::from(during));
        assert_eq!(f.playback_closed.load(SeqCst), 1);
        assert_eq!(f.mic_closed.load(SeqCst), 1);
        assert_eq!(p.host.phase(), CoordinatorPhase::Blocked);
        f.replaced.store(false, SeqCst);
        f.lost.store(false, SeqCst);
        assert!(p.host.microphone(&p.owner, input, &packet).is_err());
        assert_eq!(f.writes.load(SeqCst), 0);
    }
}

#[test]
fn queued_audio_expires_and_handoff_cannot_redirect_queued_samples() {
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant, MicGrant]);
    let (out, mut speakers) = p.bind(Playback);
    let (input, mut mic) = p.bind(Microphone);
    let now = Instant::now();
    p.receive(out, &mut speakers, now);
    let later = now + Duration::from_secs(1);
    assert!(
        speakers
            .play(&p.client, later, |_| panic!("expired audio"))
            .is_err()
    );
    p.receive(out, &mut speakers, later);
    let record = mic.microphone(&p.client, captured).unwrap();
    let presentation = p.owner.presentation;
    p.host
        .grant(
            "next",
            host::Permissions {
                viewer: Some(presentation),
                control: true,
                peripherals: [PlaybackGrant, MicGrant].into(),
                ..Default::default()
            },
        )
        .unwrap();
    let next = p
        .host
        .handoff_control(
            &p.owner,
            AttachRequest {
                device: DeviceSession::new("next", true, true),
                role: host::Role::Control,
                path: host::AccessPath::Lan,
                presentation,
            },
        )
        .unwrap();
    p.client
        .handoff(p.stamp.generation, p.stamp.selection_revision)
        .unwrap();
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);
    assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 1);
    assert!(
        speakers
            .play(&p.client, later, |_| panic!("old owner"))
            .is_err()
    );
    assert!(mic.microphone(&p.client, || panic!("old mic")).is_err());
    assert!(p.host.microphone(&next.attachment, input, &record).is_err());
    assert!(p.host.microphone(&p.owner, input, &record).is_err());
    assert_eq!(p.calls.audio.writes.load(SeqCst), 0);
}

#[test]
fn viewers_cannot_open_routes_and_unsupported_endpoints_never_use_a_default() {
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant, MicGrant]);
    let presentation = p.owner.presentation;
    p.host
        .grant(
            "guest",
            host::Permissions {
                viewer: Some(presentation),
                ..Default::default()
            },
        )
        .unwrap();
    let viewer = p
        .host
        .admit(AttachRequest {
            device: DeviceSession::new("guest", true, true),
            role: host::Role::Viewer,
            path: host::AccessPath::Lan,
            presentation,
        })
        .unwrap();
    p.calls.audio.unavailable.store(true, SeqCst);
    for direction in [Playback, Microphone] {
        let pending = Pending::new(&mut p.client, p.stamp, direction).unwrap();
        assert!(matches!(
            p.host.bind_audio(&viewer, pending.request()),
            Err(Error::Denied)
        ));
        assert!(matches!(
            p.host.bind_audio(&p.owner, pending.request()),
            Err(Error::Unavailable)
        ));
    }
    assert_eq!(p.calls.audio.opened.load(SeqCst), 0);
    assert_eq!(p.host.phase(), CoordinatorPhase::Active);
    p.calls.audio.unavailable.store(false, SeqCst);
    let (out, mut speakers) = p.bind(Playback);
    assert!(p.host.playback(&viewer, out).is_err());
    assert!(p.host.close_audio(&viewer, out).is_err());
    p.host.disconnect("guest").unwrap();
    p.receive(out, &mut speakers, Instant::now());
    assert_eq!(p.calls.audio.reads.load(SeqCst), 1);
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 0);
}

#[test]
fn disconnect_and_network_change_require_fresh_consent_without_restarting_child() {
    for roam in [false, true] {
        let mut p = Pair::new();
        p.grant(&[PlaybackGrant, MicGrant]);
        let (old, mut mic) = p.bind(Microphone);
        let packet = mic.microphone(&p.client, captured).unwrap();
        let (out, mut speakers) = p.bind(Playback);
        let now = Instant::now();
        p.receive(out, &mut speakers, now);
        let before = p.host.owned_session().unwrap().clone();
        if roam {
            let (_, result) = p
                .host
                .recheck_access("device", host::AccessPath::Wan)
                .unwrap();
            assert!(result.is_err());
            p.client.connection_lost();
        } else {
            p.host.disconnect("device").unwrap();
            assert!(!p.client.disconnect().signed_out);
        }
        assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 1);
        assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);
        assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
        assert_eq!(p.host.owned_session(), Some(&before));
        let req = p.client.begin_attach(SCOPE).unwrap().request;
        let new = p
            .host
            .resume(AttachRequest {
                device: DeviceSession::new("device", true, true),
                role: host::Role::Control,
                path: host::AccessPath::Lan,
                presentation: p.owner.presentation,
            })
            .unwrap();
        p.owner = new.attachment;
        p.stamp = accept(p.host.workstation().unwrap(), &mut p.client, req, &p.owner);
        p.client.accept_frame(p.stamp).unwrap();
        assert!(
            speakers
                .play(&p.client, now, |_| panic!("pre-resume audio"))
                .is_err()
        );
        assert!(
            mic.microphone(&p.client, || panic!("pre-resume consent"))
                .is_err()
        );
        assert!(p.host.microphone(&p.owner, old, &packet).is_err());
        let (input, mut fresh) = p.bind(Microphone);
        assert!(p.host.microphone(&p.owner, input, &packet).is_err());
        let current = fresh.microphone(&p.client, captured).unwrap();
        p.host.microphone(&p.owner, input, &current).unwrap();
        assert_eq!(p.calls.audio.writes.load(SeqCst), 1);
        assert_eq!(p.calls.connected.load(SeqCst), 1);
        assert_eq!(p.host.owned_session(), Some(&before));
    }
}

#[test]
fn paired_revocation_during_io_survives_immediate_regrant() {
    use host::access::Grant;
    for direction in [Playback, Microphone] {
        let grant = Grant {
            control: true,
            playback: true,
            microphone: true,
            ..Grant::view_only()
        };
        super::with_grant_change(grant, |calls, controller, owner, change| {
            let mut client = client::WorkSession::new();
            client.negotiate(client::WorkOffer::Compatible);
            let request = client.begin_attach(SCOPE).unwrap().request;
            let stamp = accept(
                controller.workstation().unwrap(),
                &mut client,
                request,
                &owner,
            );
            client.accept_frame(stamp).unwrap();
            let mut p = Pair {
                calls,
                host: controller,
                owner,
                client,
                stamp,
            };
            let (out, _speakers) = p.bind(Playback);
            let (input, mut mic) = p.bind(Microphone);
            let packet = mic.microphone(&p.client, captured).unwrap();
            *p.calls.audio.at_delivery.lock().unwrap() = Some(change);
            match direction {
                Playback => assert!(p.host.playback(&p.owner, out).is_err()),
                Microphone => assert!(p.host.microphone(&p.owner, input, &packet).is_err()),
            }
            assert!(p.calls.audio.at_delivery.lock().unwrap().is_none());
            assert_eq!(p.calls.audio.writes.load(SeqCst), 0);
            assert_eq!(p.calls.audio.reads.load(SeqCst), 0);
            assert!(
                p.host
                    .workstation()
                    .unwrap()
                    .permissions("device")
                    .is_none()
            );
            assert!(p.host.published_frame().is_none());
            assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);
            assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 1);
        });
    }
}

#[test]
fn tls_audio_requires_live_grants_and_cleans_up_failed_replies() {
    let mut p = Pair::new();
    let mut tls = super::binding::Connection::new(&p.owner);
    let request = |p: &mut Pair, tls: &mut super::binding::Connection, direction| {
        Pending::new(&mut p.client, p.stamp, direction)
            .unwrap()
            .negotiate(&p.client, &mut tls.client)
            .unwrap()
    };
    let (_, denied) = request(&mut p, &mut tls, Playback);
    assert!(
        tls.request(&denied, |s, r, send| p
            .host
            .bind_audio_tls(&p.owner, s, r, send))
            .is_err()
    );
    p.grant(&[PlaybackGrant, MicGrant]);
    assert!(matches!(
        tls.request(&denied, |s, r, send| p
            .host
            .bind_audio_tls(&p.owner, s, r, send)),
        Err(Error::Stale)
    ));
    assert_eq!(p.calls.audio.opened.load(SeqCst), 0);

    let (_, lost) = request(&mut p, &mut tls, Playback);
    let lost = tls.send_to_server(&lost);
    assert!(matches!(
        p.host
            .bind_audio_tls(&p.owner, &mut tls.server, &lost, |_| false),
        Err(Error::Unavailable)
    ));
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);

    let (pending, req) = request(&mut p, &mut tls, Playback);
    let (out, reply) = tls
        .request(&req, |s, r, send| {
            p.host.bind_audio_tls(&p.owner, s, r, send)
        })
        .unwrap();
    let mut speakers = pending.accept(&p.client, &mut tls.client, &reply).unwrap();
    let (pending, req) = request(&mut p, &mut tls, Microphone);
    let (input, reply) = tls
        .request(&req, |s, r, send| {
            p.host.bind_audio_tls(&p.owner, s, r, send)
        })
        .unwrap();
    let mut mic = pending.accept(&p.client, &mut tls.client, &reply).unwrap();
    let now = Instant::now();
    let packet = p.host.playback(&p.owner, out).unwrap().unwrap();
    speakers
        .receive_playback(&p.client, &tls.send_to_client(&packet), now)
        .unwrap();
    speakers
        .play(&p.client, now, |samples| {
            assert_eq!(samples, &[543; 480]);
            Ok(())
        })
        .unwrap();
    let packet = mic.microphone(&p.client, captured).unwrap();
    p.host
        .microphone(&p.owner, input, &tls.send_to_server(&packet))
        .unwrap();
    assert_eq!(p.calls.audio.writes.load(SeqCst), 1);

    p.host.close_audio(&p.owner, input).unwrap();
    let (pending, req) = request(&mut p, &mut tls, Microphone);
    let (input, reply) = tls
        .request(&req, |s, r, send| {
            p.host.bind_audio_tls(&p.owner, s, r, send)
        })
        .unwrap();
    nightjar_core::work_audio::stop(&mut p.client, Microphone);
    assert!(pending.accept(&p.client, &mut tls.client, &reply).is_err());
    p.host.close_audio(&p.owner, input).unwrap();
    p.host.close_audio(&p.owner, out).unwrap();
    assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 2);
}

#[test]
fn tls_loss_discards_buffered_audio_without_detaching_a_replacement() {
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant, MicGrant]);
    let mut tls = super::binding::TcpPair::new(&p.owner);
    let bind = |p: &mut Pair, tls: &mut super::binding::TcpPair, direction| {
        let (pending, req) = Pending::new(&mut p.client, p.stamp, direction)
            .unwrap()
            .negotiate(&p.client, tls.client())
            .unwrap();
        let (link, reply) = tls
            .request(&req, |s, r, send| {
                p.host.bind_audio_tls(&p.owner, s, r, send)
            })
            .unwrap();
        let stream = pending.accept(&p.client, tls.client(), &reply).unwrap();
        (link, stream)
    };
    let (link, mut speaker) = bind(&mut p, &mut tls, Playback);
    let (_, mut mic) = bind(&mut p, &mut tls, Microphone);
    let now = Instant::now();
    let packet = p.host.playback(&p.owner, link).unwrap().unwrap();
    speaker
        .receive_playback(&p.client, &tls.send_to_client(&packet), now)
        .unwrap();
    let client_id = tls.client.connection_id();
    let server_id = tls.server.connection_id();
    let before = p.host.owned_session().cloned().unwrap();
    tls.disconnect();

    // Loss can be observed before the event loop sees the delayed close.
    assert!(p.client.presented_frame().is_none());
    assert!(
        speaker
            .play(&p.client, now, |_| panic!("queued audio after loss"))
            .is_err()
    );
    assert!(
        mic.microphone(&p.client, || panic!("capture after loss"))
            .is_err()
    );
    assert!(p.host.playback(&p.owner, link).is_err());
    assert_eq!(p.calls.audio.reads.load(SeqCst), 1);
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 1);
    assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 1);
    assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
    assert_eq!(p.host.owned_session(), Some(&before));
    assert!(!p.client.controller_lost(&client_id).is_empty());

    let req = p.client.begin_attach(SCOPE).unwrap().request;
    p.owner = p
        .host
        .resume(AttachRequest {
            device: DeviceSession::new("device", true, true),
            role: host::Role::Control,
            path: host::AccessPath::Lan,
            presentation: p.owner.presentation,
        })
        .unwrap()
        .attachment;
    p.stamp = accept(p.host.workstation().unwrap(), &mut p.client, req, &p.owner);
    p.client.accept_frame(p.stamp).unwrap();
    let mut next = super::binding::TcpPair::new(&p.owner);
    let (fresh, mut replacement) = bind(&mut p, &mut next, Playback);
    assert!(p.host.controller_lost(&server_id).unwrap().is_empty());
    assert!(p.client.controller_lost(&client_id).is_empty());
    p.receive(fresh, &mut replacement, now);
    assert!(
        p.host
            .controller_lost(&next.server.connection_id())
            .unwrap()
            .stop_media
    );
    assert!(
        !p.client
            .controller_lost(&next.client.connection_id())
            .is_empty()
    );
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 2);
}

#[test]
fn tls_another_connection_cannot_share_the_current_control_attachment() {
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant, MicGrant]);
    let mut active = super::binding::Connection::new(&p.owner);
    let mut other = super::binding::Connection::new(&p.owner);
    let (pending, req) = Pending::new(&mut p.client, p.stamp, Playback)
        .unwrap()
        .negotiate(&p.client, &mut active.client)
        .unwrap();
    let (link, reply) = active
        .request(&req, |s, r, send| {
            p.host.bind_audio_tls(&p.owner, s, r, send)
        })
        .unwrap();
    let mut speaker = pending
        .accept(&p.client, &mut active.client, &reply)
        .unwrap();
    let alternate = Pending::new(&mut p.client, p.stamp, Microphone).unwrap();
    let request = alternate.request();
    assert!(alternate.negotiate(&p.client, &mut other.client).is_err());
    let (_, raw) = other
        .client
        .begin(rubylight_wire::work_bind::Request::Audio(request))
        .unwrap();
    assert!(matches!(
        other.request(&raw, |s, r, send| p
            .host
            .bind_audio_tls(&p.owner, s, r, send)),
        Err(Error::Conflict)
    ));
    assert!(
        p.host
            .controller_lost(&other.server.connection_id())
            .unwrap()
            .is_empty()
    );
    assert!(
        p.client
            .controller_lost(&other.client.connection_id())
            .is_empty()
    );
    assert_eq!(p.calls.audio.opened.load(SeqCst), 1);
    p.receive(link, &mut speaker, Instant::now());
}

#[test]
fn tls_loss_at_audio_callback_prevents_read_or_write() {
    for direction in [Playback, Microphone] {
        let mut p = Pair::new();
        p.grant(&[PlaybackGrant, MicGrant]);
        let mut tls = super::binding::TcpPair::new(&p.owner);
        let (pending, req) = Pending::new(&mut p.client, p.stamp, direction)
            .unwrap()
            .negotiate(&p.client, tls.client())
            .unwrap();
        let (link, reply) = tls
            .request(&req, |s, r, send| {
                p.host.bind_audio_tls(&p.owner, s, r, send)
            })
            .unwrap();
        let mut stream = pending.accept(&p.client, tls.client(), &reply).unwrap();
        let record = (direction == Microphone).then(|| {
            let packet = stream.microphone(&p.client, captured).unwrap();
            tls.send_to_server(&packet)
        });
        let audio = &p.calls.audio;
        *audio.at_delivery.lock().unwrap() = Some(Box::new(move || drop(tls.server)));
        if let Some(record) = record {
            assert!(p.host.microphone(&p.owner, link, &record).is_err());
            assert_eq!(audio.mic_closed.load(SeqCst), 1);
        } else {
            assert!(p.host.playback(&p.owner, link).is_err());
            assert_eq!(audio.playback_closed.load(SeqCst), 1);
        }
        assert!(audio.at_delivery.lock().unwrap().is_none());
        assert_eq!(audio.reads.load(SeqCst), 0);
        assert_eq!(audio.writes.load(SeqCst), 0);
        assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
    }
}

#[test]
fn tls_socket_cannot_be_reused_by_another_local_session_with_identical_frame_stamps() {
    let mut first = Pair::new();
    let mut second = Pair::new();
    assert_eq!(first.stamp, second.stamp);
    let mut tls = super::binding::Connection::new(&first.owner);
    let _pending = Pending::new(&mut first.client, first.stamp, Playback)
        .unwrap()
        .negotiate(&first.client, &mut tls.client)
        .unwrap();
    let wrong = Pending::new(&mut second.client, second.stamp, Microphone).unwrap();
    assert!(matches!(
        wrong.negotiate(&second.client, &mut tls.client),
        Err(Error::Stale)
    ));
    first.client.disconnect();
    let late = Pending::new(&mut second.client, second.stamp, Playback).unwrap();
    assert!(matches!(
        late.negotiate(&second.client, &mut tls.client),
        Err(Error::Stale)
    ));
    let mut fresh = super::binding::Connection::new(&second.owner);
    let right = Pending::new(&mut second.client, second.stamp, Playback).unwrap();
    assert!(right.negotiate(&second.client, &mut fresh.client).is_ok());
}

#[test]
fn socket_refused_microphone_preserves_playback_and_requires_a_new_request() {
    let mut p = Pair::new();
    p.grant(&[PlaybackGrant]);
    let mut tls = super::binding::TcpPair::new(&p.owner);
    let (pending, req) = Pending::new(&mut p.client, p.stamp, Playback)
        .unwrap()
        .negotiate(&p.client, tls.client())
        .unwrap();
    let (out, reply) = tls
        .request(&req, |s, r, send| {
            p.host.bind_audio_tls(&p.owner, s, r, send)
        })
        .unwrap();
    let mut speaker = pending.accept(&p.client, tls.client(), &reply).unwrap();

    let (pending, req) = Pending::new(&mut p.client, p.stamp, Microphone)
        .unwrap()
        .negotiate(&p.client, tls.client())
        .unwrap();
    tls.client.send(&req).unwrap();
    tls.server.receive().unwrap();
    // An existing channel can deliver while a different bind is outstanding.
    let now = Instant::now();
    let playback = p.host.playback(&p.owner, out).unwrap().unwrap();
    tls.server.send(&playback).unwrap();
    let denied = tls
        .server
        .respond(|s, r, send| p.host.bind_audio_tls(&p.owner, s, r, |reply| send(reply)));
    assert!(matches!(denied, Err(Error::Denied)));
    speaker
        .receive_playback(&p.client, &tls.client.receive().unwrap(), now)
        .unwrap();
    let refusal = tls.client.receive().unwrap();
    assert_eq!(refusal[7], 2);
    assert!(matches!(
        pending.accept(&p.client, tls.client(), &refusal),
        Err(Error::Denied)
    ));
    assert_eq!(p.calls.audio.opened.load(SeqCst), 1);
    speaker
        .play(&p.client, now, |samples| {
            assert_eq!(samples, &[543; 480]);
            Ok(())
        })
        .unwrap();

    p.grant(&[PlaybackGrant, MicGrant]);
    let (next, req) = Pending::new(&mut p.client, p.stamp, Microphone)
        .unwrap()
        .negotiate(&p.client, tls.client())
        .unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            p.host.bind_audio_tls(&p.owner, s, r, send)
        })
        .unwrap();
    let mut mic = next.accept(&p.client, tls.client(), &reply).unwrap();
    let packet = mic.microphone(&p.client, captured).unwrap();
    p.host
        .microphone(&p.owner, link, &tls.send_to_server(&packet))
        .unwrap();
    assert_eq!(p.calls.audio.writes.load(SeqCst), 1);
    assert_eq!(p.calls.audio.playback_closed.load(SeqCst), 0);
}

#[test]
fn microphone_waiting_in_the_worker_expires_without_a_write_or_replay() {
    let mut p = Pair::new();
    p.grant(&[MicGrant]);
    let (link, mut mic) = p.bind(Microphone);
    let late = mic.microphone(&p.client, captured).unwrap();
    *p.calls.audio.at_delivery.lock().unwrap() = Some(Box::new(|| {
        std::thread::sleep(nightjar_core::work_audio::PLAYBACK_EXPIRY + Duration::from_millis(10));
    }));
    p.host.microphone(&p.owner, link, &late).unwrap();
    assert_eq!(p.calls.audio.writes.load(SeqCst), 0);
    assert!(p.host.microphone(&p.owner, link, &late).is_err());
    let fresh = mic.microphone(&p.client, captured).unwrap();
    p.host.microphone(&p.owner, link, &fresh).unwrap();
    assert_eq!(p.calls.audio.writes.load(SeqCst), 1);
    assert_eq!(p.calls.audio.mic_closed.load(SeqCst), 0);
}
