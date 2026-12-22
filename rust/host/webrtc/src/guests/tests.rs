use super::*;
use crate::sdp::testing::spec;
use butterpollo_session::webrtc::guests::MIN_LIFETIME;
use std::net::{Ipv4Addr, Ipv6Addr};

fn owner() -> Owner {
    Owner {
        spec: spec(VideoCodec::H264, false),
        audio_layout: None,
        followers: Arc::default(),
        input: InputHandle::probe().0,
        session: Weak::new(),
        bind: IpAddr::from([0, 0, 0, 0]),
        networked_owner: true,
    }
}

fn v4(last: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(192, 168, 4, last))
}

/// Guests with an owner streaming and one invite of `permission`; returns its id and token.
fn streaming(permission: Permission) -> (Guests, String, String) {
    let guests = Guests::default();
    guests.owner_started(owner());
    let (invite, token) = guests.create(permission, MIN_LIFETIME, None).unwrap();
    (guests, invite.id, token)
}

fn join(guests: &Guests, peer: IpAddr, token: &str, now: Instant) -> Result<Admission, JoinError> {
    guests.join_at(peer, token, "Sam", now, unix_now(), 0)
}

#[test]
fn the_right_token_joins_with_its_invites_permission_and_a_wrong_one_does_not() {
    let (guests, invite, token) = streaming(Permission::Controller);
    let now = Instant::now();
    let wrong = format!("{}x", &token[..token.len() - 1]);
    assert_eq!(
        join(&guests, v4(9), &wrong, now).err(),
        Some(JoinError::InvalidLink)
    );
    assert_eq!(
        join(&guests, v4(9), "", now).err(),
        Some(JoinError::InvalidLink)
    );

    let admitted = join(&guests, v4(9), &token, now).unwrap();
    assert_eq!(admitted.permission, Permission::Controller);
    assert_eq!(admitted.slot, 0);
    assert_eq!(admitted.name, "Sam");
    let status = guests.status();
    assert_eq!(status.guests.len(), 1);
    assert_eq!(status.guests[0].invite, invite);
    assert_eq!(status.guests[0].permission, Permission::Controller);
}

#[test]
fn an_expired_link_opens_nothing() {
    let (guests, _, token) = streaming(Permission::View);
    let later = unix_now() + MIN_LIFETIME.as_secs() + 1;
    assert_eq!(
        guests
            .join_at(v4(9), &token, "Sam", Instant::now(), later, 0)
            .err(),
        Some(JoinError::InvalidLink)
    );
    assert!(guests.status().guests.is_empty());
}

#[test]
fn wrong_tokens_lock_out_their_address_even_for_the_right_token_but_no_other() {
    let (guests, _, token) = streaming(Permission::View);
    let now = Instant::now();
    for _ in 0..Lookups::LIMIT {
        assert_eq!(
            join(&guests, v4(9), "nope", now).err(),
            Some(JoinError::InvalidLink)
        );
    }
    assert_eq!(
        join(&guests, v4(9), "nope", now).err(),
        Some(JoinError::RateLimited)
    );
    assert_eq!(
        join(&guests, v4(9), &token, now).err(),
        Some(JoinError::RateLimited)
    );
    // Another address of the same /64 is the same site; another network is not.
    let site = |last: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, last));
    for _ in 0..Lookups::LIMIT {
        let _ = join(&guests, site(1), "nope", now);
    }
    assert_eq!(
        join(&guests, site(2), &token, now).err(),
        Some(JoinError::RateLimited)
    );
    assert!(join(&guests, v4(10), &token, now).is_ok());
    // A minute later the address may try again.
    assert!(join(&guests, v4(9), &token, now + Lookups::WINDOW).is_ok());
}

#[test]
fn a_revoked_link_disconnects_its_guests_and_opens_nothing_more() {
    let guests = Guests::default();
    guests.owner_started(owner());
    let (first, first_token) = guests.create(Permission::View, MIN_LIFETIME, None).unwrap();
    let (_, second_token) = guests.create(Permission::View, MIN_LIFETIME, None).unwrap();
    let now = Instant::now();
    let mut revoked = join(&guests, v4(9), &first_token, now).unwrap();
    let mut other = join(&guests, v4(10), &second_token, now).unwrap();

    assert!(guests.revoke(&first.id));
    assert_eq!(revoked.leave.try_recv().ok(), Some(Leave::Revoked));
    assert!(other.leave.try_recv().is_err(), "the other link stays");
    assert_eq!(
        join(&guests, v4(11), &first_token, now).err(),
        Some(JoinError::InvalidLink)
    );
    // Until its guest has gone, the link stays listed, and revoking it again says it was there.
    assert!(guests.status().invites.iter().any(|i| i.id == first.id));
    assert!(guests.revoke(&first.id));
    guests.left(revoked.id);
    assert!(guests.status().invites.iter().all(|i| i.id != first.id));
    assert!(!guests.revoke(&first.id));
}

#[test]
fn an_expired_link_with_a_guest_watching_stays_listed_and_can_be_revoked() {
    let (guests, id, token) = streaming(Permission::Controller);
    let mut watching = join(&guests, v4(9), &token, Instant::now()).unwrap();
    // The link expires: it lets nobody new in, and its guest stays.
    guests.inner.lock().unwrap().invites.prune(u64::MAX);
    assert!(
        guests
            .inner
            .lock()
            .unwrap()
            .invites
            .live(0)
            .next()
            .is_none()
    );
    let listed = guests.status();
    assert_eq!(listed.invites.len(), 1);
    assert_eq!(listed.invites[0].id, id);
    assert_eq!(listed.guests[0].invite, id);
    assert!(guests.open(), "a guest is watching");
    assert!(guests.revoke(&id));
    assert_eq!(watching.leave.try_recv().ok(), Some(Leave::Revoked));
    guests.left(watching.id);
    assert!(guests.status().invites.is_empty());
    assert!(
        !guests.open(),
        "no link and nobody watching: the guest port answers nothing"
    );
}

#[test]
fn a_link_carries_the_owners_address_to_its_guests() {
    let guests = Guests::default();
    assert!(!guests.open());
    guests.owner_started(owner());
    let (with, with_token) = guests
        .create(
            Permission::View,
            MIN_LIFETIME,
            Some("home.example.org:47991".into()),
        )
        .unwrap();
    let (_, without_token) = guests.create(Permission::View, MIN_LIFETIME, None).unwrap();
    assert!(guests.open());
    let now = Instant::now();
    assert_eq!(
        join(&guests, v4(9), &with_token, now)
            .unwrap()
            .address
            .as_deref(),
        Some("home.example.org:47991")
    );
    assert_eq!(
        join(&guests, v4(10), &without_token, now).unwrap().address,
        None
    );
    // Revoked, its address is forgotten with it.
    guests.revoke(&with.id);
    assert!(
        !guests
            .inner
            .lock()
            .unwrap()
            .addresses
            .contains_key(&with.id)
    );
}

#[test]
fn a_kicked_guest_is_told_to_leave_and_its_seat_frees_when_it_has() {
    let (guests, _, token) = streaming(Permission::View);
    let now = Instant::now();
    let mut kicked = join(&guests, v4(9), &token, now).unwrap();
    let mut stays = join(&guests, v4(10), &token, now).unwrap();
    assert!(guests.kick(kicked.id));
    assert_eq!(kicked.leave.try_recv().ok(), Some(Leave::Kicked));
    assert!(stays.leave.try_recv().is_err());
    guests.left(kicked.id);
    assert!(!guests.kick(kicked.id));
    assert_eq!(guests.status().guests.len(), 1);
    // Its link still works.
    assert_eq!(join(&guests, v4(9), &token, now).unwrap().slot, kicked.slot);
}

#[test]
fn the_same_device_rejoining_with_the_same_link_replaces_its_ghost_seat() {
    let (guests, _, token) = streaming(Permission::View);
    let now = Instant::now();
    let mut first = join(&guests, v4(9), &token, now).unwrap();
    let same_slot = first.slot;
    // A second seat for the same device and link replaces the first instead of adding one:
    // the ghost connection is told to leave, and the slot comes back at once.
    let mut rejoined = join(&guests, v4(9), &token, now).unwrap();
    assert_eq!(rejoined.slot, same_slot);
    assert_eq!(first.leave.try_recv().ok(), Some(Leave::Replaced));
    assert!(rejoined.leave.try_recv().is_err());
    assert_eq!(guests.status().guests.len(), 1);
    // Another device using the same link is a different guest and keeps its own seat.
    let other = join(&guests, v4(10), &token, now).unwrap();
    assert_ne!(other.slot, same_slot);
    assert_eq!(guests.status().guests.len(), 2);
    assert!(rejoined.leave.try_recv().is_err());
}

#[test]
fn admission_refuses_a_guest_the_estimated_uplink_cannot_carry() {
    let (guests, _, token) = streaming(Permission::View);
    let now = Instant::now();
    // The test owner encodes at 20 Mbps: an owner copy plus one guest is 40 Mbps.
    let join_uplink =
        |peer: IpAddr, uplink: u64| guests.join_at(peer, &token, "Sam", now, unix_now(), uplink);
    assert!(
        join_uplink(v4(9), 100_000).is_ok(),
        "100 Mbps carries two copies"
    );
    // Owner + existing guest + this one would be 60 Mbps over a 50 Mbps estimate.
    assert_eq!(
        join_uplink(v4(10), 50_000).err(),
        Some(JoinError::OverBudget)
    );
    assert_eq!(
        guests.status().guests.len(),
        1,
        "the refused guest took no seat"
    );
    // An unknown estimate never refuses.
    assert!(join_uplink(v4(10), 0).is_ok());
    assert_eq!(guests.min_guest_uplink(), Some(100_000));
}

#[test]
fn guest_bwe_notes_feed_a_shared_minimum_that_forgets_departed_guests() {
    let (guests, _, token) = streaming(Permission::Controller);
    let now = Instant::now();
    let fast = join(&guests, v4(9), &token, now).unwrap();
    let slow = join(&guests, v4(10), &token, now).unwrap();
    assert_eq!(guests.min_guest_bwe(), None);
    assert_eq!(guests.note_guest_bwe(fast.id, 18_000), Some(18_000));
    assert_eq!(guests.note_guest_bwe(slow.id, 4_000), Some(4_000));
    assert_eq!(guests.min_guest_bwe(), Some(4_000));
    guests.left(slow.id);
    assert_eq!(guests.min_guest_bwe(), Some(18_000));
    // A note for a guest that has gone changes nothing.
    assert_eq!(guests.note_guest_bwe(slow.id, 500), Some(18_000));
}

#[test]
fn the_status_names_the_stream_codec_while_it_streams() {
    let (guests, _, _token) = streaming(Permission::View);
    assert_eq!(guests.status().codec.as_deref(), Some("h264"));
    // Taken on its own line: passing the locked generation straight to `owner_ended` would
    // keep the guard alive across the call, and `owner_ended` locks `inner` itself.
    let generation = guests.inner.lock().unwrap().generation;
    guests.owner_ended(generation);
    assert_eq!(guests.status().codec, None);
}

#[test]
fn no_guest_joins_without_the_owners_stream_and_that_is_no_wrong_token() {
    let guests = Guests::default();
    let (_, token) = guests.create(Permission::View, MIN_LIFETIME, None).unwrap();
    let now = Instant::now();
    for _ in 0..=Lookups::LIMIT {
        assert_eq!(
            join(&guests, v4(9), &token, now).err(),
            Some(JoinError::NotStreaming)
        );
    }
    guests.owner_started(owner());
    assert!(join(&guests, v4(9), &token, now).is_ok());
}

#[test]
fn the_guests_are_limited_and_a_seat_that_frees_is_taken_again() {
    let (guests, _, token) = streaming(Permission::View);
    let now = Instant::now();
    let seated: Vec<_> = (0..MAX_GUESTS)
        .map(|n| join(&guests, v4(n as u8 + 1), &token, now).unwrap())
        .collect();
    let slots: Vec<_> = seated.iter().map(|a| a.slot).collect();
    assert_eq!(slots, (0..MAX_GUESTS).collect::<Vec<_>>());
    assert_eq!(
        join(&guests, v4(99), &token, now).err(),
        Some(JoinError::Full)
    );
    guests.left(seated[1].id);
    assert_eq!(join(&guests, v4(99), &token, now).unwrap().slot, 1);
}

#[test]
fn the_owners_stream_ending_disconnects_every_guest_but_an_old_streams_end_does_not() {
    let guests = Guests::default();
    let first = guests.owner_started(owner());
    let (_, token) = guests.create(Permission::View, MIN_LIFETIME, None).unwrap();
    let now = Instant::now();
    let mut old = join(&guests, v4(9), &token, now).unwrap();

    // The owner switched streams: the old stream's guests go, its end changes nothing after.
    let second = guests.owner_started(owner());
    assert_ne!(first, second);
    assert_eq!(old.leave.try_recv().ok(), Some(Leave::OwnerEnded));
    guests.left(old.id);
    let mut current = join(&guests, v4(9), &token, now).unwrap();
    guests.owner_ended(first);
    assert!(current.leave.try_recv().is_err());
    assert!(guests.status().streaming);

    guests.owner_ended(second);
    assert_eq!(current.leave.try_recv().ok(), Some(Leave::OwnerEnded));
    assert!(!guests.status().streaming);
    assert_eq!(
        join(&guests, v4(10), &token, now).err(),
        Some(JoinError::NotStreaming)
    );
}

#[test]
fn the_status_never_shows_a_token() {
    let (guests, _, token) = streaming(Permission::ControllerKeyboardMouse);
    join(&guests, v4(9), &token, Instant::now()).unwrap();
    let shown = serde_json::to_string(&guests.status()).unwrap();
    assert!(!shown.contains(&token), "{shown}");
    assert!(shown.contains("\"streaming\":true"), "{shown}");
}

#[test]
fn no_keyframe_is_asked_for_without_the_owners_session() {
    let guests = Guests::default();
    assert!(!guests.keyframe(&Weak::new(), Instant::now()));
    guests.owner_started(owner());
    assert!(!guests.keyframe(&owner().session, Instant::now()));
    // Nor is the lock taken: the owner's frame thread asks while the panel lists.
    let held = guests.inner.lock().unwrap();
    assert!(!guests.keyframe(&Weak::new(), Instant::now()));
    drop(held);
}

#[test]
fn sockets_that_have_not_joined_are_limited_per_address_and_in_all() {
    let guests = Guests::default();
    let now = Instant::now();
    let open = |peer| guests.open_socket(peer, now);
    for _ in 0..MAX_SOCKETS_PER_PEER {
        assert_eq!(open(v4(9)), Ok(()));
    }
    assert_eq!(open(v4(9)), Err(JoinError::Busy));
    guests.close_socket(v4(9));
    assert_eq!(open(v4(9)), Ok(()));

    let site = |last: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, last));
    for n in 0..MAX_SOCKETS_PER_PEER {
        assert_eq!(open(site(n as u16)), Ok(()));
    }
    assert_eq!(
        open(site(99)),
        Err(JoinError::Busy),
        "one /64 is one address"
    );

    let mut last = 10;
    while guests.inner.lock().unwrap().pending.values().sum::<usize>() < MAX_SOCKETS {
        assert_eq!(open(v4(last)), Ok(()));
        last += 1;
    }
    // A refusal leaves nothing behind: addresses rotating through refusals cannot grow the map.
    let counted = guests.inner.lock().unwrap().pending.len();
    for n in 0..1000u16 {
        assert_eq!(open(site(1000 + n)), Err(JoinError::Busy));
        let rotating = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, n, 0, 0, 0, 1));
        assert_eq!(open(rotating), Err(JoinError::Busy));
    }
    assert_eq!(guests.inner.lock().unwrap().pending.len(), counted);
    assert_eq!(open(v4(200)), Err(JoinError::Busy));
    // A socket that joins no longer counts: the next page gets in.
    guests.close_socket(v4(9));
    assert_eq!(open(v4(200)), Ok(()));
    // Closed down to none, an address has no entry left.
    for _ in 0..MAX_SOCKETS_PER_PEER {
        guests.close_socket(v4(9));
    }
    assert!(!guests.inner.lock().unwrap().pending.contains_key(&v4(9)));
}

#[test]
fn a_page_that_sends_no_token_counts_as_a_wrong_one() {
    let (guests, _, token) = streaming(Permission::View);
    let now = Instant::now();
    for _ in 0..5 {
        assert_eq!(guests.open_socket(v4(9), now), Ok(()));
        guests.unanswered(v4(9), now);
        guests.close_socket(v4(9));
    }
    // That address now waits before it may open another socket, and its right token waits too.
    assert_eq!(guests.open_socket(v4(9), now), Err(JoinError::RateLimited));
    assert_eq!(
        join(&guests, v4(9), &token, now).err(),
        Some(JoinError::RateLimited)
    );
    assert!(!guests.inner.lock().unwrap().pending.contains_key(&v4(9)));
    // Another address is not held up by it.
    assert_eq!(guests.open_socket(v4(10), now), Ok(()));
}

#[test]
fn a_hosts_name_is_its_address_without_the_port() {
    assert_eq!(host_name("192.168.4.69:47990"), "192.168.4.69");
    assert_eq!(host_name("[2001:db8::1]:47990"), "2001:db8::1");
    assert_eq!(host_name("home.example.org"), "home.example.org");
}

#[tokio::test]
async fn an_internet_link_keeps_the_guest_ports_wanted_while_it_works_or_its_guest_watches() {
    let guests = Guests::default();
    guests.owner_started(owner());
    assert!(!guests.internet_wanted());
    // A link for the local network never asks for them, though it wakes the task, which maps
    // them with automatic port forwarding on.
    guests.create(Permission::View, MIN_LIFETIME, None).unwrap();
    assert!(!guests.internet_wanted());
    assert_eq!(guests.internet_round(), 0);
    tokio::time::timeout(Duration::from_secs(1), guests.mapping_changed())
        .await
        .unwrap();
    // The dialog's "On the internet" asks before any link exists, for a while, and wakes the
    // port mapping task.
    assert_eq!(guests.prepare_internet(), 1);
    assert!(guests.internet_wanted());
    tokio::time::timeout(Duration::from_secs(1), guests.mapping_changed())
        .await
        .unwrap();
    let past = Instant::now() + INTERNET_PREPARE + Duration::from_secs(1);
    assert!(
        !guests
            .inner
            .lock()
            .unwrap()
            .internet_wanted(unix_now(), past)
    );
    assert!(!guests.internet_wanted());
    // An internet link holds them and is listed as one.
    let (invite, token) = guests
        .create_for(
            Permission::Controller,
            MIN_LIFETIME,
            Some("203.0.113.5:47991".into()),
            true,
        )
        .unwrap();
    assert_eq!(guests.internet_round(), 2);
    tokio::time::timeout(Duration::from_secs(1), guests.mapping_changed())
        .await
        .unwrap();
    assert!(guests.internet_wanted());
    assert!(
        guests
            .status()
            .invites
            .iter()
            .any(|i| i.id == invite.id && i.internet)
    );
    // A guest who joined with it keeps them past the link's expiry...
    let admitted = join(&guests, v4(9), &token, Instant::now()).unwrap();
    assert_eq!(admitted.address.as_deref(), Some("203.0.113.5:47991"));
    let later = unix_now() + MIN_LIFETIME.as_secs() + 1;
    assert!(
        guests
            .inner
            .lock()
            .unwrap()
            .internet_wanted(later, Instant::now())
    );
    // ...and past a revoke, until it has left.
    assert!(guests.revoke(&invite.id));
    assert!(guests.internet_wanted());
    guests.left(admitted.id);
    assert!(guests.inner.lock().unwrap().internet.is_empty());
    tokio::time::timeout(Duration::from_secs(1), guests.mapping_changed())
        .await
        .unwrap();
    assert!(!guests.internet_wanted());

    // Revoking an internet link nobody watches with lets go of the ports at once.
    let (other, _) = guests
        .create_for(Permission::View, MIN_LIFETIME, None, true)
        .unwrap();
    assert!(guests.internet_wanted());
    assert!(guests.revoke(&other.id));
    assert!(!guests.internet_wanted());
}

#[test]
fn shared_guest_network_state_expires_without_polling_guests() {
    let net = Arc::new(GuestNetworkState::default());
    let guests = Guests::with_network(net.clone());
    guests.owner_started(owner());

    // prepare_internet expires automatically on `net` with zero calls back into `Guests`.
    guests.prepare_internet();
    let now = Instant::now();
    assert!(net.internet_wanted_at(unix_now(), now));
    assert!(net.next_expiry().is_some());
    let after_prepare = now + INTERNET_PREPARE + Duration::from_secs(1);
    assert!(!net.internet_wanted_at(unix_now(), after_prepare));

    // An internet invite expires automatically on `net`, unless a guest joined with it.
    let (invite, token) = guests
        .create_for(Permission::View, MIN_LIFETIME, None, true)
        .unwrap();
    let after_invite = invite.expires;
    assert!(net.open_at(invite.expires - 1));
    assert!(net.internet_wanted_at(invite.expires - 1, now));
    assert!(!net.open_at(after_invite));
    assert!(!net.internet_wanted_at(after_invite, now));

    // Once a guest joins, `sync_network` marks them joined so expiry does not drop their ports.
    let admitted = join(&guests, v4(9), &token, now).unwrap();
    assert!(net.open_at(after_invite + 60));
    assert!(net.internet_wanted_at(after_invite + 60, now));
    guests.left(admitted.id);
    assert!(!net.open_at(after_invite + 60));
    assert!(!net.internet_wanted_at(after_invite + 60, now));
}

#[test]
fn connecting_a_guest_requests_keyframe_immediately_without_prior_throttle_burn() {
    use butterpollo_session::session::Role;
    use butterpollo_stream::state::test_support::Fixture;
    let f = Fixture::new();
    let session = f.session(f.client(u32::MAX), Role::Stream);
    // Clear initial stream-start IDR flag.
    assert!(session.idr.swap(false, std::sync::atomic::Ordering::AcqRel));
    let guests = Guests::default();
    let now = Instant::now();
    // Without a premature pre-ICE keyframe call, Connected triggers an IDR on the first tick.
    assert!(guests.keyframe(&Arc::downgrade(&session), now));
    assert!(session.idr.load(std::sync::atomic::Ordering::Acquire));
    // A second request within KEYFRAME_INTERVAL is throttled (confirming why pre-ICE burn broke it).
    assert!(!guests.keyframe(&Arc::downgrade(&session), now + Duration::from_millis(100)));
}

#[test]
fn a_lossy_guest_backs_off_and_the_owner_gets_fewer_keyframes() {
    use butterpollo_session::session::Role;
    use butterpollo_stream::state::test_support::Fixture;
    use keyframe_backoff::KeyframeBackoff;
    let f = Fixture::new();
    let session = f.session(f.client(u32::MAX), Role::Stream);
    let weak = Arc::downgrade(&session);
    let guests = Guests::default();
    let start = Instant::now();
    let mut lossy = KeyframeBackoff::default();
    assert!(lossy.request(start, true, || guests.keyframe(&weak, start)));
    // Its transport asks every 250 ms for 30 s. The shared 2 s allowance alone let 15 through;
    // with its backoff it has 5, at 2, 6, 14, 22 and 30 s.
    let granted = (1..=120u64)
        .filter(|i| {
            let now = start + Duration::from_millis(i * 250);
            lossy.request(now, false, || guests.keyframe(&weak, now))
        })
        .count();
    assert_eq!(granted, 5);
    // A guest that joins meanwhile gets its first picture within the shared allowance.
    let mut joining = KeyframeBackoff::default();
    let now = start + Duration::from_millis(32_500);
    assert!(joining.request(now, true, || guests.keyframe(&weak, now)));
    // And the lossy guest's return after an outage is not held back by its backoff.
    let back = start + Duration::from_millis(35_000);
    assert!(!lossy.ready(back));
    assert!(lossy.request(back, true, || guests.keyframe(&weak, back)));
}

#[test]
fn guest_departure_and_replacement_restore_shared_bitrate_and_followers_uplink() {
    use butterpollo_session::session::Role;
    use butterpollo_stream::state::test_support::Fixture;

    let f = Fixture::new();
    let session = f.session(f.client(u32::MAX), Role::Stream);
    let ceiling = session.bitrate.load(Ordering::Acquire);
    let followers = Arc::new(Followers::default());

    let guests = Guests::default();
    guests.owner_started(Owner {
        spec: spec(VideoCodec::H264, false),
        audio_layout: None,
        followers: followers.clone(),
        input: InputHandle::probe().0,
        session: Arc::downgrade(&session),
        bind: IpAddr::from([127, 0, 0, 1]),
        networked_owner: true,
    });
    let (_, token) = guests
        .create(Permission::Controller, MIN_LIFETIME, None)
        .unwrap();
    let now = Instant::now();

    let fast = guests
        .join_at(v4(9), &token, "Fast", now, unix_now(), 120_000)
        .unwrap();
    let slow = guests
        .join_at(v4(10), &token, "Slow", now, unix_now(), 70_000)
        .unwrap();
    followers.set_uplink_kbps(guests.min_guest_uplink().unwrap_or(0));
    assert_eq!(followers.uplink_kbps(), 70_000);

    // Slow guest pulls shared bitrate down; fast guest improves, but stays capped by slow guest.
    guests.apply_guest_bwe(fast.id, 16_000, &session);
    guests.apply_guest_bwe(slow.id, 4_000, &session);
    assert_eq!(session.bitrate.load(Ordering::Acquire), 4_000);

    // When the slow guest leaves, both `session.bitrate` and `followers.uplink_kbps` restore
    // to the remaining guest's levels immediately without waiting for another BWE tick.
    guests.left(slow.id);
    assert_eq!(session.bitrate.load(Ordering::Acquire), 16_000);
    assert_eq!(followers.uplink_kbps(), 120_000);

    // When the last guest leaves, bitrate restores to the ceiling (or owner BWE) and uplink to 0.
    guests.left(fast.id);
    assert_eq!(session.bitrate.load(Ordering::Acquire), ceiling);
    assert_eq!(followers.uplink_kbps(), 0);

    // Ghost replacement of a slow guest restores bitrate/uplink too.
    let mut ghost = guests
        .join_at(v4(11), &token, "Rejoin", now, unix_now(), 50_000)
        .unwrap();
    followers.set_uplink_kbps(guests.min_guest_uplink().unwrap_or(0));
    guests.apply_guest_bwe(ghost.id, 5_000, &session);
    assert_eq!(session.bitrate.load(Ordering::Acquire), 5_000);

    let rejoined = guests
        .join_at(v4(11), &token, "Rejoin", now, unix_now(), 0)
        .unwrap();
    assert_eq!(ghost.leave.try_recv().ok(), Some(Leave::Replaced));
    assert_eq!(session.bitrate.load(Ordering::Acquire), ceiling);
    assert_eq!(followers.uplink_kbps(), 0);
    guests.left(rejoined.id);
}

#[test]
fn guest_bwe_respects_bitrate_adaptation_off_even_on_departure() {
    use butterpollo_session::session::Role;
    use butterpollo_stream::state::test_support::Fixture;

    let f = Fixture::new();
    let session = f.session(f.client(u32::MAX), Role::Stream);
    let initial = session.bitrate.load(Ordering::Acquire);
    let guests = Guests::default();
    guests.owner_started(Owner {
        spec: spec(VideoCodec::H264, false),
        audio_layout: None,
        followers: Arc::default(),
        input: InputHandle::probe().0,
        session: Arc::downgrade(&session),
        bind: IpAddr::from([127, 0, 0, 1]),
        networked_owner: true,
    });
    guests.set_bitrate_adaptation(false);
    let seat = guests.seat_for_test();
    assert_eq!(guests.apply_guest_bwe(seat, 3_000, &session), None);
    assert_eq!(session.bitrate.load(Ordering::Acquire), initial);
    guests.left(seat);
    assert_eq!(session.bitrate.load(Ordering::Acquire), initial);
}

#[test]
fn pc_owned_guest_room_does_not_overcount_owner_stream_on_uplink_budget() {
    let guests = Guests::default();
    guests.owner_started(Owner {
        networked_owner: false,
        ..owner()
    });
    let (_, token) = guests.create(Permission::View, MIN_LIFETIME, None).unwrap();
    let now = Instant::now();
    // Test owner encodes at 20 Mbps. Without a networked owner stream, the first guest needs
    // 20 Mbps (not 40 Mbps), so a 25 Mbps uplink admits it.
    let first = guests
        .join_at(v4(9), &token, "Sam", now, unix_now(), 25_000)
        .expect("first guest fits on 25 Mbps without a networked owner stream");
    assert_eq!(guests.status().guests.len(), 1);
    // A second guest needs 40 Mbps total (2 guests), so 35 Mbps is over budget while 45 Mbps fits.
    assert_eq!(
        guests
            .join_at(v4(10), &token, "Sam", now, unix_now(), 35_000)
            .err(),
        Some(JoinError::OverBudget)
    );
    assert!(
        guests
            .join_at(v4(10), &token, "Sam", now, unix_now(), 45_000)
            .is_ok()
    );
    // Rejoining replaces the existing seat (still 2 streams = 40 Mbps).
    let rejoined = guests
        .join_at(v4(9), &token, "Sam", now, unix_now(), 45_000)
        .expect("rejoin is net-zero streams");
    assert_eq!(rejoined.slot, first.slot);
}
