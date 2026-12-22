//! Tests for PairedState persistence, snapshots, WebRTC limits, second screen, and migrations.
use super::super::*;
use super::{FILE_BITS, console_client, perm_of, phone, webrtc_client};

#[test]
fn paired_saves_keep_credentials_changed_or_removed_on_disk() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let old = Credentials::new("old".into(), "old-password").unwrap();
    write_json(&p, &old).unwrap();
    let mut s = PairedState::load(&p).unwrap();
    let new = Credentials::new("new".into(), "new-password").unwrap();
    write_json(&p, &new).unwrap();
    s.document["root"]["last_seen"] = 123.into();
    s.save(&p).unwrap();
    assert!(
        Credentials::load(&p)
            .unwrap()
            .unwrap()
            .verifies("new", "new-password")
    );
    assert!(
        !Credentials::load(&p)
            .unwrap()
            .unwrap()
            .verifies("old", "old-password")
    );
    assert_eq!(
        load_json(&p, Value::Null).unwrap()["root"]["last_seen"],
        123
    );
    let mut document = load_json(&p, Value::Null).unwrap();
    for key in ["username", "password", "salt"] {
        document.as_object_mut().unwrap().remove(key);
    }
    write_json(&p, &document).unwrap();
    s.save(&p).unwrap();
    assert!(Credentials::load(&p).unwrap().is_none());
}
#[test]
fn a_paired_snapshot_written_late_never_replaces_a_newer_save() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut s = PairedState::load(&p).unwrap();
    s.document["root"]["last_seen"] = 1.into();
    // Taken under the lock, written after it was released...
    let older = s.snapshot();
    // ...while a newer change was saved meanwhile, by a clone as a transaction saves.
    let mut next = s.clone();
    next.document["root"]["last_seen"] = 2.into();
    next.save(&p).unwrap();
    older.save(&p).unwrap();
    assert_eq!(load_json(&p, Value::Null).unwrap()["root"]["last_seen"], 2);
    // A snapshot taken after that save is written.
    next.document["root"]["last_seen"] = 3.into();
    let newer = next.snapshot();
    next.document["root"]["last_seen"] = 4.into();
    newer.save(&p).unwrap();
    assert_eq!(load_json(&p, Value::Null).unwrap()["root"]["last_seen"], 3);
}

#[test]
fn an_empty_certificate_never_matches_a_tls_peer() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut s = PairedState::load(&p).unwrap();
    s.add_webrtc(&p, webrtc_client(1, "TV"), 32).unwrap();
    // A client record with no WebRTC credentials and no certificate, as a
    // hand edit could leave, matches nothing either.
    let mut blank = webrtc_client(2, "Blank");
    blank.extra.clear();
    s.clients.push(blank);
    for der in [&b""[..], b"\0", b"abc"] {
        assert!(s.client_by_certificate(der).is_none());
    }
    let cert = crate::test_cert(0);
    let der = crypto::certificate_der(&cert).unwrap();
    assert!(s.client_by_certificate(&der).is_none());
    // A real certificate still matches next to them.
    s.clients
        .push(serde_json::from_value(json!({"name":"Phone","uuid":"phone","cert":cert})).unwrap());
    assert_eq!(s.client_by_certificate(&der).unwrap().uuid, "phone");
}
#[test]
fn webrtc_devices_survive_a_reload_and_the_oldest_beyond_the_limit_goes() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut s = PairedState::load(&p).unwrap();
    assert!(
        s.add_webrtc(&p, webrtc_client(1, "A"), 2)
            .unwrap()
            .is_empty()
    );
    s.add_webrtc(&p, webrtc_client(2, "B"), 2).unwrap();
    let dropped = s.add_webrtc(&p, webrtc_client(3, "C"), 2).unwrap();
    assert_eq!(dropped, ["web-1"]);
    let reloaded = PairedState::load(&p).unwrap();
    let names: Vec<_> = reloaded.clients.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["B", "C"]);
    assert!(reloaded.clients.iter().all(Client::is_webrtc));
    assert!(reloaded.webrtc_client(&"03".repeat(16)).is_some());
    assert!(reloaded.webrtc_client(&"01".repeat(16)).is_none());
    // The same client ID or UUID can't be added twice.
    assert!(s.add_webrtc(&p, webrtc_client(3, "C"), 2).is_err());
}

#[test]
fn a_second_screen_maps_to_its_device_and_no_pairing_can_name_one() {
    assert_eq!(device_uuid("abc"), "abc");
    assert_eq!(device_uuid("abc#screen2"), "abc");
    assert_eq!(second_screen_uuid("abc"), "abc#screen2");
    assert_eq!(second_screen_uuid("abc#screen2"), "abc#screen2");
    let screen = phone("Tab").second_screen();
    assert_eq!(
        (screen.uuid.as_str(), screen.name.as_str()),
        ("phone-Tab#screen2", "Tab (second screen)")
    );
    assert_eq!(screen.clone().second_screen().uuid, screen.uuid);
    // Each screen reads only the display mode and scale it kept itself.
    let mut tab = phone("Tab");
    tab.extra
        .insert(REMEMBERED_RESOLUTION.into(), json!("2560x1600"));
    tab.extra.insert(REMEMBERED_SCALE.into(), json!(150));
    let second = tab.clone().second_screen();
    assert!(!second.extra.contains_key(REMEMBERED_RESOLUTION));
    assert!(!second.extra.contains_key(REMEMBERED_SCALE));
    tab.extra.insert(
        screen_setting(&second.uuid, REMEMBERED_RESOLUTION),
        json!("1920x1080"),
    );
    assert_eq!(
        screen_setting(&second.uuid, REMEMBERED_RESOLUTION),
        "remembered_resolution#screen2"
    );
    assert_eq!(
        screen_setting(&tab.uuid, REMEMBERED_SCALE),
        REMEMBERED_SCALE
    );
    let second = tab.clone().second_screen();
    assert_eq!(second.extra[REMEMBERED_RESOLUTION], json!("1920x1080"));
    assert!(!second.extra.contains_key(REMEMBERED_SCALE));
    assert_eq!(tab.extra[REMEMBERED_RESOLUTION], json!("2560x1600"));
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut s = PairedState::load(&p).unwrap();
    s.add(&p, phone("Tab")).unwrap();
    // A second device can't pair as the first one's second screen, nor with any '#'.
    for uuid in ["phone-Tab#screen2", "other#x"] {
        let mut impostor = phone("Other");
        impostor.uuid = uuid.into();
        assert!(s.add(&p, impostor).is_err(), "{uuid}");
        let mut web = webrtc_client(9, "Web");
        web.uuid = uuid.into();
        assert!(s.add_webrtc(&p, web, 32).is_err(), "{uuid}");
    }
    assert_eq!(s.clients.len(), 1);
    // One already in the file, imported or edited, gets a UUID of its own on load.
    let mut impostor = phone("Other");
    impostor.uuid = "phone-Tab#screen2".into();
    let mut document = load_json(&p, json!({})).unwrap();
    document["root"]["named_devices"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::to_value(&impostor).unwrap());
    write_json(&p, &document).unwrap();
    let reloaded = PairedState::load(&p).unwrap();
    let other = reloaded.clients.iter().find(|c| c.name == "Other").unwrap();
    assert!(!other.uuid.contains('#'), "{}", other.uuid);
    assert_ne!(device_uuid(&other.uuid), "phone-Tab");
}

#[test]
fn the_first_device_of_either_kind_gets_everything_and_later_ones_view_only() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    // A TV first, then a phone: the phone is a later device.
    let mut s = PairedState::load(&p).unwrap();
    assert_eq!(s.new_device_permission(), FIRST_DEVICE_PERMISSION);
    s.add_webrtc(&p, webrtc_client(1, "TV"), 32).unwrap();
    assert_eq!(perm_of(&s, "TV"), FIRST_DEVICE_PERMISSION);
    assert_eq!(s.new_device_permission(), LATER_DEVICE_PERMISSION);
    // A phone first, then a TV.
    let p = d.path().join("other.json");
    let mut s = PairedState::load(&p).unwrap();
    s.add(&p, phone("Phone")).unwrap();
    s.add_webrtc(&p, webrtc_client(2, "TV"), 32).unwrap();
    assert_eq!(perm_of(&s, "TV"), LATER_DEVICE_PERMISSION);
    // Two TVs: the first of them may do everything, the second may not,
    // whatever permissions the record arrived with.
    let p = d.path().join("tvs.json");
    let mut s = PairedState::load(&p).unwrap();
    s.add_webrtc(&p, webrtc_client(3, "One"), 32).unwrap();
    s.add_webrtc(&p, webrtc_client(4, "Two"), 32).unwrap();
    assert_eq!(perm_of(&s, "One"), FIRST_DEVICE_PERMISSION);
    assert_eq!(perm_of(&s, "Two"), LATER_DEVICE_PERMISSION);
    let reloaded = PairedState::load(&p).unwrap();
    assert_eq!(perm_of(&reloaded, "Two"), LATER_DEVICE_PERMISSION);
}

#[test]
fn file_transfer_given_by_a_test_build_is_taken_back_once() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut tested = phone("Tested");
    tested.perm = 0x071f1f00;
    write_json(&p, &json!({"root":{"named_devices":[tested]}})).unwrap();
    let mut s = PairedState::load(&p).unwrap();
    assert_eq!(perm_of(&s, "Tested"), 0x07131f00);
    // Ticked again in the console, the bits stay.
    s.clients[0].perm |= FILE_BITS;
    s.save(&p).unwrap();
    let saved = load_json(&p, Value::Null).unwrap();
    assert_eq!(saved["root"]["rubylight_state_version"], 2);
    let reloaded = PairedState::load(&p).unwrap();
    assert_eq!(perm_of(&reloaded, "Tested"), 0x071f1f00);
    // A later version's file is left as it is.
    let mut later = saved;
    later["root"]["rubylight_state_version"] = json!(7);
    write_json(&p, &later).unwrap();
    let s = PairedState::load(&p).unwrap();
    assert_eq!(perm_of(&s, "Tested"), 0x071f1f00);
    assert_eq!(s.document["root"]["rubylight_state_version"], 7);
}
#[test]
fn a_learned_demotion_from_extended_primary_is_dropped_once() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let cert = |name: &str, index: usize| (name.to_owned(), crate::test_cert(index));
    let (demoted, demoted_cert) = cert("Demoted", 0);
    let (only, only_cert) = cert("Only on 2", 1);
    let (picked, picked_cert) = cert("Picked", 2);
    let (host, host_cert) = cert("Host", 3);
    write_json(
        &p,
        &json!({"root":{"named_devices":[
            {"name":demoted,"uuid":"a","cert":demoted_cert,
             "virtual_display_layout":"extended",
             "virtual_display_layout_learned_over":"extended_primary"},
            {"name":only,"uuid":"b","cert":only_cert,
             "virtual_display_layout":"exclusive",
             "virtual_display_layout_learned_over":"extended_primary"},
            {"name":picked,"uuid":"c","cert":picked_cert,
             "virtual_display_layout":"extended",
             "virtual_display_layout_learned_over":"extended_primary",
             "virtual_display_layout_set_by_user":true},
            {"name":host,"uuid":"d","cert":host_cert}
        ]}}),
    )
    .unwrap();
    let s = PairedState::load(&p).unwrap();
    let extra = |name: &str| {
        s.clients
            .iter()
            .find(|c| c.name == name)
            .unwrap()
            .extra
            .clone()
    };
    // Issue #33: Windows moved the primary back during an extended_primary stream; that is
    // not the user's layout, so the device follows the host setting again.
    assert!(!extra(&demoted).contains_key("virtual_display_layout"));
    assert!(!extra(&demoted).contains_key(LEARNED_OVER));
    // The user's "Show only on 2" from the same stream is theirs and stays.
    assert_eq!(extra(&only)["virtual_display_layout"], json!("exclusive"));
    assert_eq!(extra(&only)[LEARNED_OVER], json!("extended_primary"));
    // A layout picked in the console stays, and a device with none stays without one.
    assert_eq!(extra(&picked)["virtual_display_layout"], json!("extended"));
    assert!(!extra(&host).contains_key("virtual_display_layout"));
    // The file is written with the version, and a later load leaves it alone.
    s.save(&p).unwrap();
    let reloaded = PairedState::load(&p).unwrap();
    assert!(
        reloaded
            .clients
            .iter()
            .all(|c| c.name != demoted || !c.extra.contains_key("virtual_display_layout"))
    );
    // A later version's file is not migrated.
    let mut later = load_json(&p, Value::Null).unwrap();
    later["root"]["rubylight_state_version"] = json!(7);
    later["root"]["named_devices"][0]["virtual_display_layout"] = json!("extended");
    later["root"]["named_devices"][0][LEARNED_OVER] = json!("extended_primary");
    write_json(&p, &later).unwrap();
    let s = PairedState::load(&p).unwrap();
    assert_eq!(
        s.clients[0].extra["virtual_display_layout"],
        json!("extended")
    );
}

#[test]
fn the_consoles_own_device_gets_everything_and_leaves_the_first_device_its_permissions() {
    let d = tempfile::tempdir().unwrap();
    // The console streams first; the first phone is still the first device.
    let p = d.path().join("phone.json");
    let mut s = PairedState::load(&p).unwrap();
    s.add_webrtc(&p, console_client(1, "admin"), 32).unwrap();
    assert_eq!(s.clients[0].console(), Some("admin"));
    assert_eq!(perm_of(&s, "Console (admin)"), FIRST_DEVICE_PERMISSION);
    assert_eq!(s.new_device_permission(), FIRST_DEVICE_PERMISSION);
    // GameStream pairing gives the phone what the host offers before it adds it.
    s.add(&p, phone("Phone")).unwrap();
    assert_eq!(s.new_device_permission(), LATER_DEVICE_PERMISSION);
    // The same for a TV.
    let p = d.path().join("tv.json");
    let mut s = PairedState::load(&p).unwrap();
    s.add_webrtc(&p, console_client(1, "admin"), 32).unwrap();
    s.add_webrtc(&p, webrtc_client(2, "TV"), 32).unwrap();
    assert_eq!(perm_of(&s, "TV"), FIRST_DEVICE_PERMISSION);
    s.add_webrtc(&p, webrtc_client(3, "Second TV"), 32).unwrap();
    assert_eq!(perm_of(&s, "Second TV"), LATER_DEVICE_PERMISSION);
    // A console device added after other devices still gets everything, in one save.
    s.add_webrtc(&p, console_client(4, "other"), 32).unwrap();
    let reloaded = PairedState::load(&p).unwrap();
    assert_eq!(
        perm_of(&reloaded, "Console (other)"),
        FIRST_DEVICE_PERMISSION
    );
    assert_eq!(reloaded.clients.last().unwrap().console(), Some("other"));
    // A device with a certificate is never a console's, whatever its record says.
    let mut tls = phone("Marked");
    tls.extra
        .insert("webrtc".into(), json!({"console": "admin"}));
    assert_eq!(tls.console(), None);
}
#[test]
fn the_consoles_own_devices_neither_count_towards_the_webrtc_limit_nor_go() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut s = PairedState::load(&p).unwrap();
    s.add_webrtc(&p, console_client(1, "admin"), 2).unwrap();
    s.add_webrtc(&p, webrtc_client(2, "A"), 2).unwrap();
    s.add_webrtc(&p, webrtc_client(3, "B"), 2).unwrap();
    // At the limit, the console's device unpairs nothing.
    assert!(
        s.add_webrtc(&p, console_client(4, "other"), 2)
            .unwrap()
            .is_empty()
    );
    // A third TV unpairs the oldest TV, never a console's device.
    assert_eq!(
        s.add_webrtc(&p, webrtc_client(5, "C"), 2).unwrap(),
        ["web-2"]
    );
    let names: Vec<_> = PairedState::load(&p)
        .unwrap()
        .clients
        .iter()
        .map(|c| c.name.clone())
        .collect();
    assert_eq!(names, ["Console (admin)", "B", "Console (other)", "C"]);
}
#[test]
fn a_repeated_webrtc_client_id_is_skipped_but_kept_in_the_file() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let first = serde_json::to_value(webrtc_client(1, "First")).unwrap();
    let mut second = serde_json::to_value(webrtc_client(1, "Second")).unwrap();
    second["uuid"] = json!("web-other");
    write_json(
        &p,
        &json!({"root":{"named_devices":[first, second.clone()]}}),
    )
    .unwrap();
    let s = PairedState::load(&p).unwrap();
    assert_eq!(s.clients.len(), 1);
    assert_eq!(s.clients[0].name, "First");
    s.save(&p).unwrap();
    let saved = load_json(&p, Value::Null).unwrap();
    assert!(
        saved["root"]["named_devices"]
            .as_array()
            .unwrap()
            .contains(&second)
    );
}
#[test]
fn a_webrtc_devices_retired_overrides_are_replaced_on_load() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut tv = serde_json::to_value(webrtc_client(1, "TV")).unwrap();
    tv["config_overrides"] = json!({"gamepad": "ds4"});
    write_json(&p, &json!({"root":{"named_devices":[tv]}})).unwrap();
    let s = PairedState::load(&p).unwrap();
    assert_eq!(
        s.clients[0].extra["config_overrides"],
        json!({"gamepad": "vhf_ds4"})
    );
}
#[test]
fn a_device_without_a_certificate_or_valid_webrtc_credentials_is_still_skipped() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let short =
        json!({"name":"Short","uuid":"s","cert":"","webrtc":{"clientId":"ab","secret":"cd"}});
    let none = json!({"name":"None","uuid":"n","cert":""});
    write_json(&p, &json!({"root":{"named_devices":[short, none]}})).unwrap();
    let s = PairedState::load(&p).unwrap();
    assert!(s.clients.is_empty());
    s.save(&p).unwrap();
    let saved = load_json(&p, Value::Null).unwrap();
    let kept: Vec<_> = saved["root"]["named_devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["uuid"].as_str().unwrap())
        .collect();
    assert_eq!(kept, ["s", "n"]);
}
#[test]
fn malformed_devices_are_preserved_without_blocking_usable_pairings() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let cert = crate::test_cert(0);
    let malformed = json!({"name":"Malformed","uuid":"broken","perm":[]});
    let unreadable =
        json!({"name":"Unreadable","uuid":"bad-cert","cert":"bad","perm":1,"enabled":true});
    write_json(
        &p,
        &json!({"root":{"named_devices":[malformed, unreadable,
            {"name":"Phone","uuid":"valid","cert":cert}
        ]}}),
    )
    .unwrap();
    let s = PairedState::load(&p).unwrap();
    assert_eq!(s.clients.len(), 1);
    assert_eq!(s.clients[0].uuid, "valid");
    s.save(&p).unwrap();
    let saved = load_json(&p, Value::Null).unwrap();
    assert_eq!(saved["root"]["named_devices"][0], malformed);
    assert_eq!(saved["root"]["named_devices"][1], unreadable);
    let mut reloaded = PairedState::load(&p).unwrap();
    reloaded.remove(&p, "valid").unwrap();
    assert_eq!(
        load_json(&p, Value::Null).unwrap()["root"]["named_devices"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(PairedState::load(&p).unwrap().clients.is_empty());
    reloaded.clear();
    reloaded.save(&p).unwrap();
    assert_eq!(
        load_json(&p, Value::Null).unwrap()["root"]["named_devices"],
        json!([])
    );
}

#[test]
fn bad_existing_state_is_not_replaced() {
    // A file that is not JSON at all is never silently replaced: its bytes
    // survive verbatim in a `<file>.bad.<unix-seconds>` sibling, and the
    // host starts with an empty paired state instead of not starting.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    std::fs::write(&p, b"broken").unwrap();
    let state = PairedState::load(&p).unwrap();
    assert!(state.clients.is_empty());
    assert!(!state.unique_id.is_empty());
    assert_eq!(
        state.document["root"]["uniqueid"].as_str(),
        Some(state.unique_id.as_str())
    );
    assert_eq!(state.document["root"]["named_devices"], json!([]));
    assert!(!p.exists());
    let backups: Vec<_> = std::fs::read_dir(d.path())
        .unwrap()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("state.json.bad."))
        })
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert_eq!(std::fs::read(&backups[0]).unwrap(), b"broken");
    let name = backups[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let seconds = name.strip_prefix("state.json.bad.").unwrap();
    assert!(
        !seconds.is_empty() && seconds.bytes().all(|b| b.is_ascii_digit()),
        "{name}"
    );
    // The fresh state persists as a sane default on the next save.
    state.save(&p).unwrap();
    let reloaded = PairedState::load(&p).unwrap();
    assert!(reloaded.clients.is_empty());
    assert_eq!(reloaded.unique_id, state.unique_id);
    // Parseable-but-wrong-shaped JSON stays strict: it errors and the file
    // is left untouched, with no backup made.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    for wrong in [
        &b"[]"[..],
        &b"{\"root\":123}"[..],
        &b"{\"root\":{\"uniqueid\":123,\"named_devices\":[]}}"[..],
        &b"{\"root\":{\"uniqueid\":\"x\",\"named_devices\":{}}}"[..],
    ] {
        std::fs::write(&p, wrong).unwrap();
        assert!(
            PairedState::load(&p).is_err(),
            "{}",
            String::from_utf8_lossy(wrong)
        );
        assert_eq!(std::fs::read(&p).unwrap(), wrong);
    }
    assert!(
        std::fs::read_dir(d.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .all(|entry| !entry.file_name().to_string_lossy().contains(".bad."))
    );
}
#[test]
fn a_byte_order_mark_is_skipped_and_a_blank_file_reads_as_missing() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    std::fs::write(&p, b"\xef\xbb\xbf{\"root\":{\"uniqueid\":\"same-id\"}}").unwrap();
    assert_eq!(
        load_json(&p, json!(null)).unwrap(),
        json!({"root":{"uniqueid":"same-id"}})
    );
    assert_eq!(PairedState::load(&p).unwrap().unique_id, "same-id");
    for blank in [&b""[..], b"\xef\xbb\xbf", b" \r\n\t"] {
        std::fs::write(&p, blank).unwrap();
        assert_eq!(
            load_json(&p, json!({"apps":[]})).unwrap(),
            json!({"apps":[]})
        );
        assert!(PairedState::load(&p).unwrap().clients.is_empty());
    }
    std::fs::write(&p, b"\xef\xbb\xbf broken").unwrap();
    assert!(load_json(&p, json!(null)).is_err());
}
#[test]
fn atomic_state_replacement_and_unknown_fields() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    write_json(
        &p,
        &json!({"root":{"uniqueid":"same-id","named_devices":[],"other":[1,2]}}),
    )
    .unwrap();
    let s = PairedState::load(&p).unwrap();
    s.save(&p).unwrap();
    let n = load_json(&p, json!(null)).unwrap();
    assert_eq!(n["root"]["other"], json!([1, 2]));
    assert_eq!(n["root"]["uniqueid"], "same-id");
}
#[test]
fn pairing_a_known_certificate_again_keeps_the_device_and_duplicates_load() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let cert = crate::test_cert(0);
    let client = |name: &str, uuid: &str| Client {
        name: name.into(),
        cert: cert.clone(),
        uuid: uuid.into(),
        perm: 0x0300_0000,
        enabled: true,
        extra: BTreeMap::new(),
    };
    let mut s = PairedState::load(&p).unwrap();
    s.add(&p, client("Phone", "a")).unwrap();
    s.clients[0].perm = 0x071f_1f00;
    s.add(&p, client("Phone again", "b")).unwrap();
    assert_eq!(s.clients.len(), 1);
    assert_eq!(s.clients[0].uuid, "a");
    assert_eq!(s.clients[0].perm, 0x071f_1f00);
    assert_eq!(s.clients[0].name, "Phone again");
    // A Vibepollo profile that lists the certificate twice still loads.
    let mut doubled = s.clone();
    doubled.clients.push(client("Phone", "a"));
    doubled.save(&p).unwrap();
    let loaded = PairedState::load(&p).unwrap();
    assert_eq!(loaded.clients.len(), 1);
    let der = loaded.clients[0].der().unwrap();
    assert!(loaded.client_by_certificate(&der).is_some());
}
#[test]
fn a_device_with_a_vigembus_controller_type_gets_its_vhf_pad() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let cert = crate::test_cert(0);
    let mut s = PairedState::load(&p).unwrap();
    s.add(
        &p,
        Client {
            name: "Phone".into(),
            cert,
            uuid: "a".into(),
            perm: 0x071f_1f00,
            enabled: true,
            extra: BTreeMap::from([(
                "config_overrides".into(),
                json!({"gamepad": "x360", "keyboard": "true"}),
            )]),
        },
    )
    .unwrap();
    let loaded = PairedState::load(&p).unwrap();
    assert_eq!(
        loaded.clients[0].extra["config_overrides"],
        json!({"gamepad": "vhf_xbox_one", "keyboard": "true"})
    );
}
#[test]
fn property_tree_empty_lists_and_unreadable_certificates_load() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let write = |document: Value| std::fs::write(&p, document.to_string()).unwrap();
    write(json!({"root":{"uniqueid":"same-id","named_devices":"","devices":""}}));
    let s = PairedState::load(&p).unwrap();
    assert!(s.clients.is_empty());
    assert_eq!(s.unique_id, "same-id");
    let cert = crate::test_cert(0);
    write(json!({"root":{"uniqueid":"same-id","named_devices":[
            {"name":"Broken","cert":"not a certificate","uuid":"a"},
            {"name":"Phone","cert":cert,"uuid":"b",
             "do":"","undo":"","config_overrides":"","other":""}
        ],"devices":[{"certs":""}]}}));
    let s = PairedState::load(&p).unwrap();
    assert_eq!(s.clients.len(), 1);
    let phone = &s.clients[0];
    assert_eq!(phone.name, "Phone");
    assert_eq!(phone.extra["do"], json!([]));
    assert_eq!(phone.extra["undo"], json!([]));
    assert_eq!(phone.extra["config_overrides"], json!({}));
    assert_eq!(phone.extra["other"], "");
}
#[test]
fn corrupt_state_copy_fallback_replaces_corrupt_file_so_saves_keep_working() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let backup = d.path().join("state.json.bad.1");
    std::fs::write(&p, b"{corrupt").unwrap();
    let default = PairedState::default_document();
    quarantine_corrupt_file(&p, &backup, &default, |_, _| {
        Err(std::io::Error::other("locked"))
    })
    .unwrap();
    assert_eq!(std::fs::read(&backup).unwrap(), b"{corrupt");
    let mut state = PairedState::load(&p).unwrap();
    state
        .add(
            &p,
            Client {
                name: "Recovered".into(),
                cert: crate::test_cert(0),
                uuid: "rec".into(),
                perm: FIRST_DEVICE_PERMISSION,
                enabled: true,
                extra: BTreeMap::new(),
            },
        )
        .unwrap();
    let der = state.clients[0].der().unwrap();
    assert_eq!(state.client_by_certificate(&der).unwrap().uuid, "rec");

    // Cache stays valid even after direct mutation of `clients`.
    state.clients.push(Client {
        name: "Direct".into(),
        cert: crate::test_cert(1),
        uuid: "dir".into(),
        perm: FIRST_DEVICE_PERMISSION,
        enabled: true,
        extra: BTreeMap::new(),
    });
    let der2 = state.clients[1].der().unwrap();
    assert_eq!(state.client_by_certificate(&der2).unwrap().uuid, "dir");
}

#[test]
fn cloned_paired_state_owns_independent_cert_cache() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("state.json");
    let mut state = PairedState::load(&p).unwrap();
    state
        .add(
            &p,
            Client {
                name: "One".into(),
                cert: crate::test_cert(0),
                uuid: "one".into(),
                perm: FIRST_DEVICE_PERMISSION,
                enabled: true,
                extra: BTreeMap::new(),
            },
        )
        .unwrap();
    let mut cloned = state.clone();
    cloned.clients[0].cert = crate::test_cert(1);
    let der1 = state.clients[0].der().unwrap();
    let der2 = cloned.clients[0].der().unwrap();
    assert!(cloned.client_by_certificate(&der2).is_some());
    assert_eq!(state.client_by_certificate(&der1).unwrap().uuid, "one");
    assert!(state.client_by_certificate(&der2).is_none());
}
