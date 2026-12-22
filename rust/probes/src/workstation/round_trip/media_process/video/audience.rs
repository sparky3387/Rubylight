//! Paired viewers sharing one synthetic worker over separate Work mTLS
//! connections and loopback video packets. The access journal is real.
#[path = "audience/emergency.rs"]
mod emergency;

use super::super::super::handoff::{Fixture, confirm, set_grant};
use super::*;
use host::{
    AccessPath::{self, Lan, Wan},
    ActionKind, Attachment,
    access::Grant,
    provider::CoordinatorPhase,
};

const PHONE: Grant = Grant {
    wan: true,
    require_approval: true,
    ..Grant::view_only()
};

fn share(fx: &mut Fixture, id: &str, path: AccessPath) -> Attachment {
    let paired = fx.roster.iter().find(|c| c.uuid == id).unwrap();
    let access = || fx.access.viewer_evidence(&fx.roster, paired, path);
    let device = DeviceSession::new(id, true, true);
    let count = fx.host.workstation().unwrap().attachments().count();
    let attempt = fx
        .host
        .begin_paired_viewer(&fx.owner, device.clone(), access().unwrap())
        .unwrap();
    assert_eq!(fx.host.workstation().unwrap().attachments().count(), count);
    let prompt = fx.host.local_prompt(attempt).unwrap();
    assert!(prompt.viewer && !prompt.handoff && !prompt.resuming);
    assert_eq!(prompt.device_name, paired.name);
    assert_eq!(prompt.presentation, fx.owner.presentation);
    assert_eq!(prompt.path, path);
    assert_eq!(
        *prompt.grant,
        Grant {
            wan: path == Wan,
            ..PHONE
        }
    );
    let approval = confirm(&mut fx.host, attempt);
    let viewer = fx
        .host
        .complete_paired_viewer(attempt, Some(approval), || {
            Some((device.clone(), access()?))
        })
        .unwrap();
    assert_eq!(viewer.role, host::Role::Viewer);
    assert_eq!(viewer.device, id);
    assert_eq!(viewer.presentation, fx.owner.presentation);
    assert_eq!(viewer.input_generation, None);
    viewer
}

struct Visit {
    member: Attachment,
    client: WindowController,
    stamp: FrameStamp,
    tls: TcpPair,
    sender: Sender,
    video: Video,
}
impl Visit {
    fn join(
        host: &mut TestHost,
        member: Attachment,
        feed: &mut Feed<impl WindowSource<Encoded = AccessUnit>>,
    ) -> Self {
        let (mut client, stamp) = attach(&member);
        let mut tls = TcpPair::new(&member);
        if member.role == host::Role::Viewer {
            let denied = Pending::new(&mut client, stamp, 1).unwrap();
            assert!(matches!(
                video::subscribe_workspace(host, &member, denied.request(), &mut [feed]),
                Err(Error::Denied)
            ));
            assert!(denied.negotiate(&client, tls.client(), true).is_err());
        }
        let pending = Pending::new(&mut client, stamp, 2).unwrap();
        let (mut senders, video) = subscribe_paired(
            &mut tls,
            host,
            &member,
            &mut [feed],
            &mut client,
            pending,
            false,
        );
        Self {
            member,
            client,
            stamp,
            tls,
            sender: senders.pop().unwrap(),
            video,
        }
    }

    fn show(
        &mut self,
        host: &mut TestHost,
        feed: &mut Feed<impl WindowSource<Encoded = AccessUnit>>,
        index: u32,
    ) {
        let key = self.client.focused().unwrap();
        let packets = send(host, &self.member, feed, &mut self.sender, 1500 * index);
        let now = 1 + u64::from(index - 1) * 16_666;
        let picture = receive(
            &Loopback::new(),
            &mut self.video,
            &self.client,
            key,
            &packets,
            now,
        );
        self.video
            .present(&mut self.client, picture, |_, frame| {
                frame.data()[512] == 127
            })
            .unwrap();
    }

    fn expect_stale(
        &mut self,
        host: &mut TestHost,
        feed: &mut Feed<impl WindowSource<Encoded = AccessUnit>>,
    ) {
        assert!(
            feed.deliver_video(host, &mut self.sender, 4500, |_, _, _| panic!(
                "former member received a picture"
            ))
            .is_err()
        );
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&self.member)
                .is_err()
        );
    }
}

fn open() -> (
    Fixture,
    Feed<impl WindowSource<Encoded = AccessUnit>>,
    Visit,
) {
    let mut fx = Fixture::competing();
    set_grant(&fx.access, &fx.roster, "Phone", PHONE);
    let (mut feed, _) = input::open(&fx.calls, &mut fx.host, &fx.owner, 127);
    let owner = Visit::join(&mut fx.host, fx.owner.clone(), &mut feed);
    (fx, feed, owner)
}

#[test]
fn paired_viewers_share_only_scoped_video_and_never_gain_input_or_layout() {
    let (mut fx, mut feed, mut owner) = open();
    // The tablet has saved control and playback, the phone only has view and WAN.
    let phone = share(&mut fx, "phone", Wan);
    let tablet = share(&mut fx, "tablet", Lan);
    let mut guests = [phone, tablet].map(|member| Visit::join(&mut fx.host, member, &mut feed));
    assert_eq!(fx.host.audience(&fx.owner).unwrap().len(), 2);
    advance(&mut fx.host, &mut feed);
    owner.show(&mut fx.host, &mut feed, 1);
    for guest in &mut guests {
        guest.show(&mut fx.host, &mut feed, 1);
        let key = guest.client.focused().unwrap();
        assert!(work_input::Pending::new(&mut guest.client, key).is_err());
        let (window, incarnation) = guest.sender.window_key();
        let request = work_input::Request {
            window,
            incarnation,
            challenge: [9; 16],
            first_picture: 1,
        };
        assert!(matches!(
            guest.sender.bind_input(&mut fx.host, &mut feed, request),
            Err(work_input::Error::Denied)
        ));
        for action in [
            ActionKind::Input,
            ActionKind::FilesWrite,
            ActionKind::ClipboardRead,
            ActionKind::Peripheral(host::PeripheralClass::Playback),
        ] {
            assert!(fx.host.queue(&guest.member, action).is_err());
        }
    }
    assert!(fx.host.queue(&fx.owner, ActionKind::Input).is_ok());
}

#[test]
fn journal_regrant_fences_old_viewer_and_delayed_disconnect_cannot_touch_the_next() {
    let (mut fx, mut feed, mut owner) = open();
    let first = share(&mut fx, "phone", Wan);
    let mut old = Visit::join(&mut fx.host, first, &mut feed);
    let old_id = old.tls.server.connection_id();
    advance(&mut fx.host, &mut feed);
    owner.show(&mut fx.host, &mut feed, 1);
    old.show(&mut fx.host, &mut feed, 1);

    // Revoke and re-grant after capture without notifying the coordinator.
    advance(&mut fx.host, &mut feed);
    set_grant(&fx.access, &fx.roster, "Phone", Grant::default());
    set_grant(&fx.access, &fx.roster, "Phone", PHONE);
    old.expect_stale(&mut fx.host, &mut feed);
    owner.show(&mut fx.host, &mut feed, 2);

    // Start fresh at both ends of a second connection for the stale token.
    // A local refusal to switch a live connection would not test the host.
    let mut stale_tls = TcpPair::new(&old.member);
    let (mut client, stamp) = attach(&old.member);
    let pending = Pending::new(&mut client, stamp, 3).unwrap();
    let (_negotiation, request) = pending
        .negotiate(&client, stale_tls.client(), false)
        .unwrap();
    assert!(
        stale_tls
            .exchange(&request, |server, record, send| {
                video::subscribe_tls(
                    &mut fx.host,
                    &old.member,
                    server,
                    record,
                    &mut [&mut feed],
                    send,
                )
            })
            .is_err()
    );

    let next = share(&mut fx, "phone", Wan);
    assert_ne!(next.id, old.member.id);
    let mut replacement = Visit::join(&mut fx.host, next, &mut feed);
    old.tls.disconnect();
    assert!(fx.host.member_lost(&old_id).unwrap().is_empty());
    assert!(fx.host.stop_sharing_with(&fx.owner, old.member.id).is_err());
    advance(&mut fx.host, &mut feed);
    owner.show(&mut fx.host, &mut feed, 3);
    replacement.show(&mut fx.host, &mut feed, 3);
}

#[test]
fn shared_viewer_renews_only_the_surviving_window_after_the_first_capture_retires() {
    let mut fx = Fixture::competing();
    set_grant(&fx.access, &fx.roster, "Phone", PHONE);
    let (mut first, _) = input::open(&fx.calls, &mut fx.host, &fx.owner, 118);
    let (mut second, _) = input::open(&fx.calls, &mut fx.host, &fx.owner, 127);
    let mut owner = Visit::join(&mut fx.host, fx.owner.clone(), &mut second);
    let member = share(&mut fx, "phone", Lan);
    let (mut client, stamp) = attach(&member);
    let mut tls = TcpPair::new(&member);
    let pending = Pending::new(&mut client, stamp, 1).unwrap();
    let (mut senders, mut video) = subscribe_paired(
        &mut tls,
        &mut fx.host,
        &member,
        &mut [&mut first, &mut second],
        &mut client,
        pending,
        false,
    );
    let key = client.snapshot().unwrap().surfaces[1].key;
    let id = owner.tls.server.connection_id();
    owner.tls.disconnect();
    fx.host.member_lost(&id).unwrap();
    first.retire();
    senders.remove(0);
    // The remaining sender still uses its original index and key.
    advance(&mut fx.host, &mut second);
    let packets = send(&mut fx.host, &member, &mut second, &mut senders[0], 1500);
    let picture = receive(&Loopback::new(), &mut video, &client, key, &packets, 1);
    video
        .present(&mut client, picture, |_, frame| frame.data()[512] == 127)
        .unwrap();
    let pending = Pending::new(&mut client, stamp, 2).unwrap();
    let (mut renewed, video) = subscribe_paired(
        &mut tls,
        &mut fx.host,
        &member,
        &mut [&mut second],
        &mut client,
        pending,
        false,
    );
    assert_eq!(renewed.len(), 1);
    assert_ne!(client.focused(), Some(key));
    let mut guest = Visit {
        member,
        client,
        stamp,
        tls,
        sender: renewed.pop().unwrap(),
        video,
    };
    advance(&mut fx.host, &mut second);
    guest.show(&mut fx.host, &mut second, 2);
}

#[test]
fn shared_video_survives_the_owner_leaving_until_the_last_viewer_grant_is_lost() {
    let (mut fx, mut feed, mut owner) = open();
    let member = share(&mut fx, "phone", Lan);
    let mut guest = Visit::join(&mut fx.host, member, &mut feed);
    advance(&mut fx.host, &mut feed);
    owner.show(&mut fx.host, &mut feed, 1);
    guest.show(&mut fx.host, &mut feed, 1);
    let id = owner.tls.server.connection_id();
    owner.tls.disconnect();
    assert_eq!(
        fx.host.member_lost(&id).unwrap().disconnect,
        Some(fx.owner.id)
    );
    assert_eq!(fx.host.workstation().unwrap().owner(), None);
    assert_eq!(fx.host.phase(), CoordinatorPhase::Active);
    advance(&mut fx.host, &mut feed);
    owner.expect_stale(&mut fx.host, &mut feed);
    guest.show(&mut fx.host, &mut feed, 2);

    // A client requests a keyframe by renewing the video route. The shared
    // source cannot be opened through a new connection or local subscription.
    assert!(feed.subscribe(&mut fx.host, &guest.member).is_err());
    let mut other = TcpPair::new(&guest.member);
    let (mut client, stamp) = attach(&guest.member);
    let pending = Pending::new(&mut client, stamp, 3).unwrap();
    let (_, request) = pending.negotiate(&client, other.client(), false).unwrap();
    assert!(
        other
            .exchange(&request, |server, record, send| {
                video::subscribe_tls(
                    &mut fx.host,
                    &guest.member,
                    server,
                    record,
                    &mut [&mut feed],
                    send,
                )
            })
            .is_err()
    );

    let before = guest.client.focused();
    let pending = Pending::new(&mut guest.client, guest.stamp, 3).unwrap();
    let (mut senders, video) = subscribe_paired(
        &mut guest.tls,
        &mut fx.host,
        &guest.member,
        &mut [&mut feed],
        &mut guest.client,
        pending,
        false,
    );
    guest.video = video;
    let mut old = std::mem::replace(&mut guest.sender, senders.pop().unwrap());
    assert_ne!(before, guest.client.focused());
    advance(&mut fx.host, &mut feed);
    assert!(
        feed.deliver_video(&mut fx.host, &mut old, 4500, |_, _, _| panic!(
            "old viewer key remained active"
        ))
        .is_err()
    );
    guest.show(&mut fx.host, &mut feed, 3);
    advance(&mut fx.host, &mut feed);
    set_grant(&fx.access, &fx.roster, "Phone", Grant::default());
    guest.expect_stale(&mut fx.host, &mut feed);
    assert!(feed.advance(&mut fx.host, 6000).is_err());
    assert_eq!(fx.host.workstation().unwrap().owner(), None);
    assert_eq!(fx.host.phase(), CoordinatorPhase::Detached);
    assert!(fx.host.owned_session().is_some());
}
