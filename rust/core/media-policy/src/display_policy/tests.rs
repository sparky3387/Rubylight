//! Display policy mode, scaling, rotation, letterboxing, and identity tests.

use super::*;
use crate::topology::{Kind, Mode, Node, Position};

mod arrangement;
mod watch;

fn node(id: &str, x: i32) -> Node {
    Node {
        id: id.into(),
        label: id.into(),
        device_id: id.into(),
        kind: Kind::Physical,
        active: true,
        primary: x == 0,
        desired_position: Position { x, y: 0 },
        mode: Mode {
            width: 1920,
            height: 1080,
            refresh_hz: 60.,
        },
    }
}

#[test]
fn a_client_display_scale_is_one_windows_offers() {
    use super::{DISPLAY_SCALE_PARAMETER, client_display_scale};
    let options = |value: &str| {
        std::collections::BTreeMap::from([(DISPLAY_SCALE_PARAMETER.to_owned(), value.to_owned())])
    };
    assert_eq!(client_display_scale(&Default::default()).unwrap(), None);
    assert_eq!(client_display_scale(&options("150")).unwrap(), Some(150));
    assert_eq!(client_display_scale(&options(" 500 ")).unwrap(), Some(500));
    for refused in ["0", "275", "-1", "600", "big", ""] {
        assert!(
            client_display_scale(&options(refused)).is_err(),
            "{refused}"
        );
    }
    // The render scale is a separate option and never reads as a display scale.
    let render = std::collections::BTreeMap::from([("scaleFactor".to_owned(), "200".to_owned())]);
    assert_eq!(client_display_scale(&render).unwrap(), None);
}

#[test]
fn a_kept_resolution_is_width_by_height() {
    use super::parse_resolution;
    assert_eq!(parse_resolution("2560x1440"), Some((2560, 1440)));
    assert_eq!(parse_resolution(" 1920X1080 "), Some((1920, 1080)));
    assert_eq!(parse_resolution("2560x1440x120"), None);
    assert_eq!(parse_resolution("0x1440"), None);
    assert_eq!(parse_resolution(""), None);
}

#[test]
fn the_stream_resolution_cap_is_native_or_a_size_the_display_could_have() {
    use super::parse_max_stream_resolution;
    // Today's behaviour, and what an untouched or reset value reads as.
    for native in ["native", "NATIVE", " Native ", "", "\"native\""] {
        assert_eq!(
            parse_max_stream_resolution(native).unwrap(),
            None,
            "{native}"
        );
    }
    assert_eq!(
        parse_max_stream_resolution("2560x1440").unwrap(),
        Some((2560, 1440))
    );
    assert_eq!(
        parse_max_stream_resolution(" 3840X2160 ").unwrap(),
        Some((3840, 2160))
    );
    for refused in [
        "1440p",
        "nativex",
        "2560",
        "2560x",
        "x1440",
        "319x1440",
        "2560x199",
        "7681x2160",
        "2560x4321",
        "0x0",
    ] {
        assert!(parse_max_stream_resolution(refused).is_err(), "{refused}");
    }
}

#[test]
fn a_capped_stream_keeps_its_shape_inside_the_cap_and_never_grows() {
    use super::capped_encode_size;
    // No cap, or one the request fits in, codes exactly the request.
    assert_eq!(capped_encode_size((3840, 2160), None), (3840, 2160));
    assert_eq!(
        capped_encode_size((1920, 1080), Some((2560, 1440))),
        (1920, 1080)
    );
    // The same shape fills the cap exactly.
    assert_eq!(
        capped_encode_size((3840, 2160), Some((2560, 1440))),
        (2560, 1440)
    );
    // Another shape is fitted, with black bars added by the converter.
    assert_eq!(
        capped_encode_size((3440, 1440), Some((2560, 1440))),
        (2560, 1072)
    );
    assert_eq!(
        capped_encode_size((1920, 1200), Some((2560, 1080))),
        (1728, 1080)
    );
    // An extreme shape keeps a picture the encoder can code.
    assert_eq!(capped_encode_size((16384, 64), Some((320, 200))), (320, 64));
}

#[test]
fn rotations_are_displayconfig_codes_one_to_four() {
    use super::{rotation_code, rotation_degrees};
    for (code, degrees) in [(1, 0), (2, 90), (3, 180), (4, 270)] {
        assert_eq!(rotation_degrees(code), Some(degrees));
        assert_eq!(rotation_code(degrees), Some(code));
    }
    assert_eq!(rotation_degrees(0), None);
    assert_eq!(rotation_degrees(5), None);
    assert_eq!(rotation_code(45), None);
    assert_eq!(rotation_code(360), None);
}

#[test]
fn a_physical_display_turns_to_the_chosen_angle_or_the_streams_shape() {
    use super::physical_rotation as turn;
    use butterpollo_config::config::DisplayAdjust::{Auto, Disabled, Manual};
    let landscape = (2560, 1440);
    let portrait = (1440, 2560);
    let phone = (1080, 2400);
    assert_eq!(turn(Disabled, 90, 0, landscape, phone), None);
    // A chosen angle, unless the display has it already.
    assert_eq!(turn(Manual, 90, 0, landscape, (1920, 1080)), Some(90));
    assert_eq!(turn(Manual, 0, 270, portrait, phone), Some(0));
    assert_eq!(turn(Manual, 180, 180, landscape, phone), None);
    // A portrait phone turns a landscape display, a landscape stream turns
    // it back; one already in the stream's shape stays as it is.
    assert_eq!(turn(Auto, 0, 0, landscape, phone), Some(90));
    assert_eq!(turn(Auto, 0, 180, landscape, phone), Some(90));
    assert_eq!(turn(Auto, 0, 270, portrait, (2400, 1080)), Some(0));
    assert_eq!(turn(Auto, 0, 270, portrait, phone), None);
    assert_eq!(turn(Auto, 0, 0, landscape, (1920, 1080)), None);
    // A monitor that is portrait upright turns to landscape for a landscape stream.
    assert_eq!(turn(Auto, 0, 0, portrait, (1920, 1080)), Some(90));
    // A square has no shape to follow.
    assert_eq!(turn(Auto, 0, 0, landscape, (1024, 1024)), None);
    assert_eq!(turn(Auto, 0, 0, (1024, 1024), phone), None);
}

#[test]
fn a_turned_physical_display_gets_its_mode_in_its_shape_before_the_turn() {
    use super::mode_before_turn;
    // A portrait phone's mode on a landscape display, which then turns to portrait.
    assert_eq!(mode_before_turn((1080, 2400), (2560, 1440)), (2400, 1080));
    assert_eq!(mode_before_turn((1920, 1080), (2560, 1440)), (1920, 1080));
    assert_eq!(mode_before_turn((1920, 1080), (1440, 2560)), (1080, 1920));
    assert_eq!(mode_before_turn((1024, 1024), (1440, 2560)), (1024, 1024));
}

#[test]
fn a_virtual_display_is_shaped_rather_than_turned() {
    use super::virtual_shape as shape;
    use butterpollo_config::config::DisplayAdjust::{Auto, Disabled, Manual};
    let phone = (1080, 2400);
    assert_eq!(shape(Disabled, 90, (2560, 1440), phone), (2560, 1440));
    assert_eq!(shape(Manual, 90, (1920, 1080), (1920, 1080)), (1080, 1920));
    assert_eq!(shape(Manual, 270, (1080, 2400), phone), (2400, 1080));
    assert_eq!(shape(Manual, 180, (1920, 1080), (1920, 1080)), (1920, 1080));
    assert_eq!(shape(Manual, 0, (1920, 1080), phone), (1920, 1080));
    // A device's landscape display mode takes a portrait phone's shape.
    assert_eq!(shape(Auto, 0, (2560, 1440), phone), (1440, 2560));
    assert_eq!(shape(Auto, 0, phone, phone), phone);
    assert_eq!(shape(Auto, 0, (1440, 2560), (1920, 1080)), (2560, 1440));
    assert_eq!(shape(Auto, 0, (2560, 1440), (1024, 1024)), (2560, 1440));
}

#[test]
fn virtual_opt_in_preserves_host_policy_and_device_force_overrides_physical_output() {
    use super::VirtualDisplayRequest;
    let host = VirtualDisplayRequest {
        configured: true,
        ..Default::default()
    };
    assert!(host.uses_virtual(false, || true));
    let physical_app = VirtualDisplayRequest {
        output_override: Some("physical-monitor"),
        ..host
    };
    assert!(!physical_app.requested());
    let forced = VirtualDisplayRequest {
        client_forced: true,
        ..physical_app
    };
    assert!(forced.uses_virtual(false, || true));
    let opt_in = VirtualDisplayRequest {
        client_requested: true,
        client_forced: false,
        ..forced
    };
    assert!(opt_in.uses_virtual(false, || true));
    assert!(!opt_in.uses_virtual(true, || panic!(
        "physical fallback must not query the driver"
    )));
}
#[test]
fn a_virtual_display_offers_the_streams_rate_at_the_clients_resolution() {
    use super::advertised_virtual_rate as offered;
    // A fixed 60 Hz refresh under a 120 fps stream must not hide the stream's
    // rate from the mode list: the client's 20:9 mode has to be offered at 120.
    assert_eq!(offered(60_000, 120_000), 120_000);
    // A configured mode faster than the stream is kept, so the list may offer
    // more than the stream's rate (240 Hz for a 120 fps stream).
    assert_eq!(offered(240_000, 120_000), 240_000);
    assert_eq!(offered(1_000_000, 240_000), 1_000_000);
    // A slower stream keeps the configured mode.
    assert_eq!(offered(60_000, 60_000), 60_000);
    assert_eq!(offered(120_000, 59_940), 120_000);
    // Without a stream rate the applied mode stands.
    assert_eq!(offered(60_000, 0), 60_000);
    assert_eq!(offered(0, 120_000), 120_000);
}

#[test]
fn a_requested_virtual_display_without_its_driver_streams_the_physical_display() {
    use super::VirtualDisplayRequest;
    let client = VirtualDisplayRequest {
        client_requested: true,
        ..Default::default()
    };
    assert!(client.uses_virtual(false, || true));
    assert!(!client.uses_virtual(false, || false));
    assert!(!client.uses_virtual(true, || true));
    for request in [
        VirtualDisplayRequest {
            client_forced: true,
            ..Default::default()
        },
        VirtualDisplayRequest {
            app_requested: true,
            ..Default::default()
        },
        VirtualDisplayRequest {
            configured: true,
            ..Default::default()
        },
    ] {
        assert!(request.uses_virtual(false, || true));
        assert!(!request.uses_virtual(false, || false));
    }
    let named = VirtualDisplayRequest {
        configured_output: "virtual_display",
        ..Default::default()
    };
    assert!(named.uses_virtual(false, || false));
    let none = VirtualDisplayRequest::default();
    assert!(!none.uses_virtual(false, || panic!("no request needs no driver check")));
    // With no active display there is nothing physical to stream, even
    // when the settings and the app name a physical display.
    let headless = VirtualDisplayRequest {
        headless: true,
        output_override: Some("physical-monitor"),
        ..Default::default()
    };
    assert!(headless.uses_virtual(false, || true));
    assert!(!headless.uses_virtual(false, || false));
    assert!(!headless.uses_virtual(true, || true));
}
#[test]
fn a_client_asking_for_the_physical_display_overrides_the_virtual_display_settings() {
    use super::VirtualDisplayRequest;
    for request in [
        VirtualDisplayRequest {
            configured: true,
            ..Default::default()
        },
        VirtualDisplayRequest {
            app_requested: true,
            ..Default::default()
        },
        VirtualDisplayRequest {
            client_forced: true,
            ..Default::default()
        },
        VirtualDisplayRequest {
            client_requested: true,
            ..Default::default()
        },
    ] {
        assert!(request.requested());
        let physical = VirtualDisplayRequest {
            client_physical: true,
            ..request
        };
        assert!(!physical.requested());
        assert!(!physical.uses_virtual(false, || panic!("no virtual display, no driver check")));
    }
    // Nothing physical to show: a headless host, or an output that names
    // the virtual display itself.
    for request in [
        VirtualDisplayRequest {
            client_physical: true,
            headless: true,
            ..Default::default()
        },
        VirtualDisplayRequest {
            client_physical: true,
            output_override: Some("virtual_display"),
            ..Default::default()
        },
        VirtualDisplayRequest {
            client_physical: true,
            configured_output: "sunshine:virtual_display",
            ..Default::default()
        },
    ] {
        assert!(request.uses_virtual(false, || true));
    }
}
#[test]
fn host_display_choices_parse_and_unknown_values_leave_the_host_in_control() {
    use super::{Arrangement, HostDisplay};
    assert_eq!(HostDisplay::PARAMETER, "hostDisplay");
    assert_eq!(HostDisplay::parse("physical"), Some(HostDisplay::Physical));
    assert_eq!(
        HostDisplay::parse(" Physical "),
        Some(HostDisplay::Physical)
    );
    assert_eq!(
        HostDisplay::parse("exclusive"),
        Some(HostDisplay::Virtual(Arrangement::Exclusive))
    );
    assert_eq!(
        HostDisplay::parse("extended"),
        Some(HostDisplay::Virtual(Arrangement::Extended))
    );
    assert_eq!(
        HostDisplay::parse("extended-primary"),
        Some(HostDisplay::Virtual(Arrangement::Primary))
    );
    for unknown in [
        "",
        " ",
        "default",
        "host",
        "mirror",
        "virtual",
        "0",
        "1",
        "ensure_active",
        "ensure_primary",
        "ensure_only_display",
        "ensure-only-display",
    ] {
        assert_eq!(HostDisplay::parse(unknown), None, "{unknown}");
    }
    for arrangement in [
        Arrangement::Extended,
        Arrangement::Primary,
        Arrangement::Exclusive,
        Arrangement::Isolated,
        Arrangement::PrimaryIsolated,
    ] {
        let choice = HostDisplay::Virtual(arrangement);
        assert_eq!(Arrangement::parse(arrangement.name()).unwrap(), arrangement);
        assert_eq!(HostDisplay::parse(choice.name()), Some(choice));
    }
    assert_eq!(HostDisplay::Physical.name(), "physical");
}
#[test]
fn a_kept_display_serves_a_launch_only_when_it_was_set_up_for_the_same_choice() {
    use super::{Arrangement, HostDisplay};
    let exclusive = Some(HostDisplay::Virtual(Arrangement::Exclusive));
    let extended = Some(HostDisplay::Virtual(Arrangement::Extended));
    // A launch without a choice takes the display as it is.
    for prepared in [None, exclusive, extended, Some(HostDisplay::Physical)] {
        assert!(HostDisplay::reusable(prepared, None));
    }
    assert!(HostDisplay::reusable(exclusive, exclusive));
    assert!(!HostDisplay::reusable(exclusive, extended));
    assert!(!HostDisplay::reusable(None, exclusive));
    assert!(!HostDisplay::reusable(
        exclusive,
        Some(HostDisplay::Physical)
    ));
}
#[test]
fn unapplied_display_modes_are_visible_and_recovery_clears_them() {
    let warnings = crate::TestWarnings::default();
    let requested = (Some((3840, 2160)), Some(116_000), Some(true));
    super::report_mode(&warnings, requested, (1920, 1080, 60_000, false), 116_000);
    let entries = warnings.snapshot();
    assert_eq!(
        entries.iter().map(|w| w.code.as_str()).collect::<Vec<_>>(),
        ["display_hdr", "display_refresh", "display_resolution"]
    );
    assert!(entries[1].message.contains("60.000 Hz"));
    super::report_mode(&warnings, requested, (3840, 2160, 116_000, true), 116_000);
    assert!(warnings.snapshot().is_empty());
    super::report_mode(
        &warnings,
        (None, None, None),
        (3840, 2160, 59_940, false),
        60_000,
    );
    assert!(warnings.snapshot().is_empty());
    super::report_mode(
        &warnings,
        (None, None, None),
        (3840, 2160, 60_000, false),
        116_000,
    );
    assert_eq!(warnings.snapshot()[0].code, "display_refresh");
    // Explicit fractional requests must warn when the display stays on integer 60/120 Hz,
    // and clear once the exact fractional rate is applied.
    super::report_mode(
        &warnings,
        (Some((3840, 2160)), Some(59_940), None),
        (3840, 2160, 60_000, false),
        59_940,
    );
    assert_eq!(warnings.snapshot()[0].code, "display_refresh");
    super::report_mode(
        &warnings,
        (Some((3840, 2160)), Some(59_940), None),
        (3840, 2160, 59_940, false),
        59_940,
    );
    assert!(warnings.snapshot().is_empty());
    // Integer 60 Hz requests still tolerate a physical 59.94 Hz panel.
    super::report_mode(
        &warnings,
        (Some((3840, 2160)), Some(60_000), None),
        (3840, 2160, 59_940, false),
        60_000,
    );
    assert!(warnings.snapshot().is_empty());
}

#[test]
fn refresh_matching_distinguishes_fractional_ntsc_from_integer_neighbors() {
    for (fractional, integer) in [
        (23_976, 24_000),
        (23_980, 24_000),
        (29_970, 30_000),
        (59_940, 60_000),
        (119_880, 120_000),
        (143_980, 144_000),
        (239_760, 240_000),
    ] {
        // Explicit fractional request rejects integer neighbor.
        assert!(!super::refresh_matches(fractional, integer));
        // Exact symmetric comparison rejects both directions (for restoration).
        assert!(!super::refresh_matches_exact(fractional, integer));
        assert!(!super::refresh_matches_exact(integer, fractional));
        // Integer request tolerates nominal fractional physical panel.
        assert!(super::refresh_matches(integer, fractional));
        // Exact match succeeds within 5 mHz.
        assert!(super::refresh_matches(fractional, fractional));
        assert!(super::refresh_matches_exact(fractional, fractional));
    }
    // 23.980 from clientRefreshRateX100:2398 matches true 24000/1001 = 23_976 (4 mHz).
    assert!(super::refresh_matches(23_980, 23_976));
    assert!(super::refresh_matches_exact(23_980, 23_976));
}

#[test]
fn other_shapes_are_centred_with_bars() {
    // The 32:9 desktop on a 16:10 tablet.
    assert_eq!(letterbox((5120, 1440), (2560, 1600)), (0, 440, 2560, 720));
    // A 16:9 source on a tall phone stream.
    assert_eq!(letterbox((1920, 1080), (1968, 2184)), (0, 538, 1968, 1106));
    assert_eq!(letterbox((3840, 2160), (1920, 1080)), (0, 0, 1920, 1080));
    // Within a pixel of the stream's shape fills it.
    assert_eq!(letterbox((1921, 1080), (1920, 1080)), (0, 0, 1920, 1080));
    assert_eq!(letterbox((0, 0), (1920, 1080)), (0, 0, 1920, 1080));
}
#[test]
fn touch_on_a_letterboxed_stream_lands_on_the_picture_not_the_bars() {
    // A 16:9 display on a 4:3 iPad stream: bars above and below.
    let ipad = picture((2560, 1440), (2732, 2048)).unwrap();
    assert_eq!(ipad, (0, 256, 2732, 1536));
    let at = |x: f64, y: f64| stream_to_picture((x, y), (2732, 2048), ipad);
    assert_eq!(at(0., 256. / 2048.), (0., 0.));
    assert_eq!(at(1., 1792. / 2048.), (1., 1.));
    assert_eq!(at(0.5, 0.5), (0.5, 0.5));
    // On a bar: the picture's edge.
    assert_eq!(at(0.25, 0.), (0.25, 0.));
    assert_eq!(at(0.25, 1.), (0.25, 1.));
    // A display of the stream's shape fills it: nothing to map.
    assert_eq!(picture((3840, 2160), (1920, 1080)), None);
    assert_eq!(picture((1920, 1080), (0, 0)), None);
}
#[test]
fn a_cursor_clip_maps_onto_the_stream_inclusive_and_clamped_to_the_display() {
    // A 1920x1080 display right of a 2560-wide primary one, streamed at its own size.
    let display = (2560, 0, 4480, 1080);
    let stream = (1920, 1080);
    let close = |got: [(f64, f64); 2], want: [(f64, f64); 2]| {
        for (g, w) in got.iter().zip(want) {
            assert!(
                (g.0 - w.0).abs() < 1e-9 && (g.1 - w.1).abs() < 1e-9,
                "{got:?} != {want:?}"
            );
        }
    };
    let clip = |rect| clip_in_stream(rect, display, stream).unwrap();
    // The whole display: its first and last pixels.
    close(clip(display), [(0., 0.), (1919. / 1920., 1079. / 1080.)]);
    // An RTS window's client area.
    close(
        clip((2560 + 480, 270, 2560 + 1440, 810)),
        [(0.25, 0.25), (1439. / 1920., 809. / 1080.)],
    );
    // A 1x1 lock: both points the same.
    let [a, b] = clip((2560 + 960, 540, 2560 + 961, 541));
    assert_eq!(a, b);
    close([a, b], [(0.5, 0.5), (0.5, 0.5)]);
    // An empty clip is the same lock.
    assert_eq!(clip((2560 + 960, 540, 2560 + 960, 540)), [a, b]);
    // Partly off the display (across both monitors): it ends at the display's edge.
    close(
        clip((2000, -100, 2560 + 960, 540)),
        [(0., 0.), (959. / 1920., 539. / 1080.)],
    );
    // Wholly off it (on the primary): it collapses onto the nearest edge.
    let [a, b] = clip((100, 100, 500, 400));
    assert_eq!(a, (0., 100. / 1080.));
    assert_eq!(b, (0., 399. / 1080.));
    // No stream size: the display fills it.
    assert_eq!(
        clip_in_stream(display, display, (0, 0)),
        Some(clip(display))
    );
    // A display with no area has no clip.
    assert_eq!(clip_in_stream(display, (0, 0, 0, 1080), stream), None);
}
#[test]
fn a_cursor_clip_on_a_letterboxed_display_lands_on_the_picture() {
    // A 16:9 display on a 4:3 iPad stream: bars above and below, picture (0, 256, 2732, 1536).
    let display = (0, 0, 2560, 1440);
    let stream = (2732, 2048);
    let [top_left, bottom_right] = clip_in_stream(display, display, stream).unwrap();
    assert_eq!(top_left, (0., 256. / 2048.));
    assert!((bottom_right.0 - 2559. / 2560.).abs() < 1e-9);
    assert!((bottom_right.1 - (256. + 1439. / 1440. * 1536.) / 2048.).abs() < 1e-9);
    // Back through absolute input's mapping: the clip's corners are the display's.
    let back = stream_to_picture(top_left, stream, (0, 256, 2732, 1536));
    assert_eq!(back, (0., 0.));
    // A 1x1 lock in the middle of the display, the middle of the stream.
    let [a, b] = clip_in_stream((1280, 720, 1281, 721), display, stream).unwrap();
    assert_eq!(a, b);
    assert!(
        (a.0 - 0.5).abs() < 1e-9 && (a.1 - 0.5).abs() < 1e-9,
        "{a:?}"
    );
}
#[test]
fn device_display_modes_parse_like_vibepollo() {
    use crate::framegen::Rate;
    assert_eq!(
        parse_display_mode("1920x1080x59.94"),
        Some((1920, 1080, Rate(59940)))
    );
    assert_eq!(
        parse_display_mode(" 2560X1600x120 "),
        Some((2560, 1600, Rate(120000)))
    );
    for bad in [
        "",
        "1920x1080",
        "1920x1080x0",
        "0x1080x60",
        "1920x1080x60x1",
        "axbxc",
    ] {
        assert_eq!(parse_display_mode(bad), None, "{bad}");
    }
}
#[test]
fn unsupported_physical_resolutions_keep_the_current_mode_and_rate() {
    let odyssey = [
        (5120, 1440, 240),
        (5120, 1440, 120),
        (5120, 1440, 60),
        (3840, 1080, 60),
        (2560, 1440, 120),
        (2560, 1440, 60),
    ];
    let current = (5120, 1440, 240_000);
    // The tablet case: no 2560x1600 mode; keep 5120x1440, use 120 Hz.
    assert_eq!(
        physical_mode(&odyssey, (Some((2560, 1600)), Some(120_000)), current),
        (5120, 1440, 120_000)
    );
    // A supported request is applied as asked.
    assert_eq!(
        physical_mode(&odyssey, (Some((2560, 1440)), Some(120_000)), current),
        (2560, 1440, 120_000)
    );
    // A refresh the chosen resolution lacks keeps the current one.
    assert_eq!(
        physical_mode(&odyssey, (None, Some(144_000)), current),
        (5120, 1440, 240_000)
    );
    // A fractional request is kept when the nearest whole-hertz mode exists.
    assert_eq!(
        physical_mode(&odyssey, (None, Some(119_880)), current),
        (5120, 1440, 119_880)
    );
    // A display that only exposes Windows GDI's truncated NTSC label (59/119/23)
    // still admits the fractional request and retains its fractional current rate.
    let ntsc_tv = [(3840, 2160, 23), (3840, 2160, 59), (3840, 2160, 119)];
    assert_eq!(
        physical_mode(&ntsc_tv, (None, Some(59_940)), (3840, 2160, 119_880)),
        (3840, 2160, 59_940)
    );
    assert_eq!(
        physical_mode(&ntsc_tv, (None, Some(23_976)), (3840, 2160, 59_940)),
        (3840, 2160, 23_976)
    );
    assert_eq!(
        physical_mode(&ntsc_tv, (None, Some(144_000)), (3840, 2160, 59_940)),
        (3840, 2160, 59_940)
    );
    // A resolution that only lacks the current refresh takes its highest.
    assert_eq!(
        physical_mode(&odyssey, (Some((3840, 1080)), Some(120_000)), current),
        (3840, 1080, 60_000)
    );
    assert_eq!(
        physical_mode(&[], (Some((1, 1)), Some(60_000)), current),
        current
    );
}

#[test]
fn previous_virtual_driver_identity_vectors_use_windows_guid_bytes() {
    assert_eq!(
        virtual_display_id("f773d31b-43da-470c-80d5-02e777a6d993"),
        0xed9b7be9fc3f0b82
    );
    assert_eq!(virtual_display_id("example-client"), 0xbce6a166cf4c68bc);
    assert_eq!(
        virtual_identity("example-client"),
        *uuid::Uuid::parse_str("f12b4b23-a6df-5a22-8eed-f5aaef994ef8")
            .unwrap()
            .as_bytes()
    );
    let combined = app_client_identity(
        "f773d31b-43da-470c-80d5-02e777a6d993",
        "d9428888-122b-11e1-b85c-61cd3cbb3210",
    );
    assert_eq!(
        app_client_identity(&combined, "d9428888-122b-11e1-b85c-61cd3cbb3210"),
        "f773d31b-43da-470c-80d5-02e777a6d993"
    );
}
#[test]
fn libdisplaydevice_uuid_vectors_survive_the_unstable_driver_instance_counter() {
    let path = r"\\?\DISPLAY#ACI27EC#5&4FD2DE4&5&UID4352";
    let edid: Vec<u8> = (0..128).collect();
    let expected = "{ccbebcd3-0583-5b71-92e4-6e28da2e07ff}";
    assert_eq!(
        legacy_device_id(path, Some(r"DISPLAY\ACI27EC\5&4FD2DE4&5&UID4352"), &edid),
        expected
    );
    assert_eq!(
        legacy_device_id(path, Some(r"DISPLAY\ACI27EC\5&4FD2DE4&99&UID4352"), &edid),
        expected
    );
    assert_eq!(
        legacy_device_id(path, None, &[]),
        "{3355dc9e-a978-5cee-9a57-36824dcba1e6}"
    );
    assert_ne!(
        legacy_device_id(path, Some(r"DISPLAY\ACI27EC\5&4FD2DE4&5&UID4353"), &edid),
        expected
    );
}
#[test]
fn retained_render_scale_precedence_and_odd_resolution_vectors() {
    assert_eq!(render_dimensions(1920, 1080, 150, 100), (2880, 1620));
    assert_eq!(render_dimensions(1920, 1080, 150, 200), (3840, 2160));
    assert_eq!(render_dimensions(1365, 767, 75, 100), (1022, 574));
    assert_eq!(render_dimensions(1920, 1080, -1, 100), (1920, 1080));
    assert_eq!(render_dimensions(1920, 1080, i64::MAX, 100), (1920, 1080));
}
