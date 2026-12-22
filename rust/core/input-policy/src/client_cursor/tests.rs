use super::*;

thread_local! {
    /// How often this thread worked out whether a shape draws nothing (`shape_blank`).
    pub(super) static BLANK_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Optional hook invoked right after `take()` finishes out-of-lock shape preparation.
    pub(super) static ON_PREPARE: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

fn request(enabled: bool, max_edge: u16) -> [u8; 4] {
    CursorShapeRequest {
        enabled,
        max_edge,
        want_position: false,
        want_state: false,
    }
    .encode()
}

#[test]
fn cursor_position_streams_only_when_opted_in_and_dedups_unchanged_positions() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    // v1 client: want_position is false, so no 0x5542 packets are ever queued.
    assert_eq!(cursor.on_request(&request(true, 96), true, 1), Some(true));
    assert!(cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([960, 540]),
        (1920, 1080)
    ));
    assert!(!cursor.pos_queued());
    assert_eq!(cursor.take_position(1), None);

    // v2 client opting into 0x5542: position changes queue updates even when the shape is unchanged.
    let v2 = CursorShapeRequest {
        enabled: true,
        max_edge: 96,
        want_position: true,
        want_state: false,
    }
    .encode_bytes();
    assert_eq!(cursor.on_request(&v2, true, 1), Some(true));
    assert!(cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([0, 0]),
        (1920, 1080)
    ));
    assert!(cursor.pos_queued());
    // Wrong owner gets nothing.
    assert_eq!(cursor.take_position(2), None);
    let first = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(
        first,
        CursorPosition {
            visible: true,
            x_norm: 0,
            y_norm: 0,
            seq: 1,
        }
    );
    assert!(!cursor.pos_queued());

    // Same shape + same position queues nothing.
    assert!(!cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([0, 0]),
        (1920, 1080)
    ));
    assert!(!cursor.pos_queued());

    // Same shape + moved position queues position only, with seq + 1.
    assert!(cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([1919, 1079]),
        (1920, 1080)
    ));
    let second = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(
        second,
        CursorPosition {
            visible: true,
            x_norm: 65535,
            y_norm: 65535,
            seq: 2,
        }
    );

    // Cursor hides: visible becomes false, keeping the last coordinates.
    assert!(cursor.note_with_position(None, "D1", None, (1920, 1080)));
    let hidden = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(
        hidden,
        CursorPosition {
            visible: false,
            x_norm: 65535,
            y_norm: 65535,
            seq: 3,
        }
    );
}

fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Arc<[u8]> {
    rgba.repeat((width * height) as usize).into()
}

fn pointer(pixels: &Arc<[u8]>, width: u32, height: u32) -> Pointer<'_> {
    Pointer {
        width,
        height,
        hotspot: [1, 2],
        logic: false,
        pixels,
    }
}

fn scale(percent: u32) -> impl FnOnce(&str) -> Option<anyhow::Result<u32>> {
    move |_| Some(Ok(percent))
}

fn decoded(message: Option<Vec<u8>>) -> CursorShape {
    CursorShape::decode(&message.expect("a message")).expect("a valid message")
}

/// Without an offered enable nothing is noted, sent or left out of the video; a disable
/// ends the session.
#[test]
fn only_an_offered_enable_starts_a_session() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    let now = Instant::now();
    assert_eq!(cursor.on_request(&request(true, 96), false, 1), None);
    assert_eq!(cursor.on_request(&[1, 2, 96, 0], true, 1), None);
    assert_eq!(cursor.on_request(&request(true, 128)[..], true, 1), None);
    assert!(!cursor.active());
    assert!(!cursor.note(Some(pointer(&arrow, 4, 4)), "D1"));
    assert_eq!(cursor.take(1, now, scale(100)), None);
    assert_eq!(cursor.on_request(&request(true, 96), true, 1), Some(true));
    assert!(cursor.active());
    assert!(cursor.note(Some(pointer(&arrow, 4, 4)), "D1"));
    // Another control peer on the session gets nothing.
    assert_eq!(cursor.take(2, now, scale(100)), None);
    assert!(matches!(
        decoded(cursor.take(1, now, scale(100))),
        CursorShape::Image { .. }
    ));
    // A disable is taken after the offer went too.
    assert_eq!(
        cursor.on_request(&request(false, 96), false, 1),
        Some(false)
    );
    assert!(!cursor.active());
    assert!(!cursor.note(None, "D1"));
    assert_eq!(cursor.take(1, now + INTERVAL, scale(100)), None);
    // Only the peer that enabled it ends the session, by a disable or when it goes.
    cursor.on_request(&request(true, 96), true, 1);
    assert_eq!(cursor.on_request(&request(false, 96), true, 2), Some(false));
    cursor.end(2);
    assert!(cursor.active());
    cursor.end(1);
    assert!(!cursor.active());
}

/// A shape is sent once a session and shown again by id; it is sent again after it
/// dropped out of the device's 32 most recent, and after a fresh enable.
#[test]
fn shapes_are_cached_by_id() {
    let cursor = ClientCursor::default();
    let mut now = Instant::now();
    cursor.on_request(&request(true, 96), true, 1);
    let shapes: Vec<Arc<[u8]>> = (0..=CACHE_ENTRIES as u8)
        .map(|n| solid(2, 3, [n, 0, 0, 255]))
        .collect();
    let show = |pixels: &Arc<[u8]>, now: Instant| {
        assert!(cursor.note(Some(pointer(pixels, 2, 3)), "D1"));
        decoded(cursor.take(1, now, scale(150)))
    };
    let CursorShape::Image { id: first, image } = show(&shapes[0], now) else {
        panic!("first shape not defined");
    };
    assert_eq!(
        (
            image.width,
            image.height,
            image.hotspot_x,
            image.hotspot_y,
            image.scale
        ),
        (2, 3, 1, 2, 150)
    );
    assert_eq!(image.pixels, shapes[0].to_vec());
    now += INTERVAL;
    assert!(matches!(show(&shapes[1], now), CursorShape::Image { .. }));
    now += INTERVAL;
    // A copy of the first shape in another allocation is the same image.
    let copy: Arc<[u8]> = shapes[0].to_vec().into();
    assert_eq!(show(&copy, now), CursorShape::Show { id: first });
    // 32 other shapes push the first out of the device's cache.
    for shape in &shapes[1..] {
        now += INTERVAL;
        show(shape, now);
    }
    now += INTERVAL;
    assert!(matches!(show(&shapes[0], now), CursorShape::Image { id, .. } if id == first));
    now += INTERVAL;
    assert!(matches!(
        show(&shapes[CACHE_ENTRIES], now),
        CursorShape::Show { .. }
    ));
    // A fresh enable forgets what the device cached.
    cursor.on_request(&request(true, 96), true, 1);
    now += INTERVAL;
    assert!(matches!(
        show(&shapes[CACHE_ENTRIES], now),
        CursorShape::Image { .. }
    ));
}

/// The first change is sent at once, then the newest at most every interval; the same
/// pointer noted again or a change back to what the device shows sends nothing.
#[test]
fn changes_are_coalesced() {
    let cursor = ClientCursor::default();
    let start = Instant::now();
    cursor.on_request(&request(true, 96), true, 1);
    assert_eq!(cursor.next_due(), None);
    let arrow = solid(4, 4, [1, 1, 1, 255]);
    let beam = solid(4, 4, [2, 2, 2, 255]);
    let hand = solid(4, 4, [3, 3, 3, 255]);
    assert!(cursor.note(None, "D1"));
    assert_eq!(
        decoded(cursor.take(1, start, scale(100))),
        CursorShape::Hide
    );
    assert!(!cursor.note(None, "D1"));
    assert!(cursor.note(Some(pointer(&arrow, 4, 4)), "D1"));
    assert!(!cursor.note(Some(pointer(&arrow, 4, 4)), "D1"));
    assert_eq!(cursor.next_due(), Some(start + INTERVAL));
    assert_eq!(cursor.take(1, start + INTERVAL / 2, scale(100)), None);
    assert!(cursor.note(Some(pointer(&beam, 4, 4)), "D1"));
    assert!(cursor.note(Some(pointer(&hand, 4, 4)), "D1"));
    let CursorShape::Image { image, .. } = decoded(cursor.take(1, start + INTERVAL, scale(100)))
    else {
        panic!("newest shape not sent");
    };
    assert_eq!(image.pixels, hand.to_vec());
    assert_eq!(cursor.next_due(), None);
    assert_eq!(cursor.take(1, start + INTERVAL * 3, scale(100)), None);
    // Hidden and back within an interval: the device already shows the hand.
    assert!(cursor.note(None, "D1"));
    assert!(cursor.note(Some(pointer(&hand, 4, 4)), "D1"));
    assert_eq!(cursor.take(1, start + INTERVAL * 4, scale(100)), None);
}

/// The scale is read once a display, and a failed read sends 100%.
#[test]
fn the_scale_is_read_per_display() {
    let cursor = ClientCursor::default();
    let mut now = Instant::now();
    cursor.on_request(&request(true, 96), true, 1);
    let a = solid(4, 4, [1, 1, 1, 255]);
    let b = solid(4, 4, [2, 2, 2, 255]);
    let scale_of = |shape: CursorShape| match shape {
        CursorShape::Image { image, .. } => image.scale,
        other => panic!("{other:?}"),
    };
    cursor.note(Some(pointer(&a, 4, 4)), "D1");
    assert_eq!(scale_of(decoded(cursor.take(1, now, scale(250)))), 250);
    cursor.note(Some(pointer(&b, 4, 4)), "D1");
    now += INTERVAL;
    assert_eq!(
        scale_of(decoded(cursor.take(1, now, |_| panic!("read again")))),
        250
    );
    cursor.note(Some(pointer(&a, 4, 4)), "D2");
    now += INTERVAL;
    assert_eq!(
        scale_of(decoded(
            cursor.take(1, now, |_| Some(Err(anyhow::anyhow!("gone"))))
        )),
        100
    );
    cursor.note(Some(pointer(&b, 4, 4)), "D3");
    now += INTERVAL;
    assert_eq!(
        scale_of(decoded(cursor.take(1, now, scale(900)))),
        MAX_SCALE
    );
}

#[test]
fn a_shape_waits_while_its_display_scale_is_read_elsewhere() {
    let cursor = ClientCursor::default();
    let now = Instant::now();
    cursor.on_request(&request(true, 96), true, 1);
    let a = solid(4, 4, [1, 1, 1, 255]);
    cursor.note(Some(pointer(&a, 4, 4)), "D1");
    // The control thread never waits for the lookup: the shape stays pending,
    // with no deadline that would spin the loop meanwhile.
    assert_eq!(cursor.take(1, now, |_| None), None);
    assert_eq!(cursor.next_due(), None);
    assert_eq!(cursor.take(1, now, |_| None), None);
    match decoded(cursor.take(1, now, scale(150))) {
        CursorShape::Image { image, .. } => assert_eq!(image.scale, 150),
        other => panic!("{other:?}"),
    }
    // Hiding the pointer needs no scale.
    cursor.note(None, "D2");
    assert_eq!(
        decoded(cursor.take(1, now + INTERVAL, |_| panic!("no scale needed"))),
        CursorShape::Hide
    );
    // A display change after a sent shape: its deadline has passed, yet while the
    // new display's scale is read the loop gets no deadline to spin on.
    cursor.note(Some(pointer(&a, 4, 4)), "D3");
    assert_eq!(cursor.next_due(), Some(now + INTERVAL * 2));
    assert_eq!(cursor.take(1, now + INTERVAL * 3, |_| None), None);
    assert_eq!(cursor.next_due(), None);
    // The next take after the reader's wake sends it.
    assert!(matches!(
        decoded(cursor.take(1, now + INTERVAL * 3, scale(125))),
        CursorShape::Image { .. } | CursorShape::Show { .. }
    ));
    assert_eq!(cursor.next_due(), None);
}

fn converted(noted: Noted, max_edge: u16, scale: u16) -> CursorImage {
    match image(&noted, max_edge, scale, false) {
        Converted::Image(image) => image,
        Converted::Hidden => panic!("hidden"),
        Converted::Unusable(why) => panic!("{why}"),
    }
}

fn noted(width: u32, height: u32, logic: bool, pixels: Vec<u8>) -> Noted {
    Noted {
        width,
        height,
        hotspot: [0, 0],
        logic,
        pixels: pixels.into(),
        output: "D1".into(),
    }
}

/// Inverting pixels become black with a white outline, a transparent XOR is left out, and
/// opaque logic pixels keep their color.
#[test]
fn inverting_pixels_become_black_with_a_white_outline() {
    // A 3x3 monochrome shape: one inverting pixel in the middle, a no-op XOR at the top
    // left, an opaque red one at the bottom right.
    let mut pixels = vec![0u8; 9 * 4];
    pixels[4 * 4..4 * 4 + 4].copy_from_slice(&[255, 255, 255, 128]);
    pixels[..4].copy_from_slice(&[0, 0, 0, 128]);
    pixels[8 * 4..].copy_from_slice(&[255, 0, 0, 255]);
    let image = converted(noted(3, 3, true, pixels), 96, 100);
    let at = |n: usize| &image.pixels[n * 4..n * 4 + 4];
    assert_eq!(at(4), [0, 0, 0, 255]);
    for outline in [0, 1, 2, 3, 5, 6, 7] {
        assert_eq!(at(outline), [255, 255, 255, 255], "{outline}");
    }
    assert_eq!(at(8), [255, 0, 0, 255]);
    // A color shape keeps its straight alpha.
    let glass = converted(noted(1, 1, false, vec![9, 8, 7, 100]), 96, 100);
    assert_eq!(glass.pixels, [9, 8, 7, 100]);
}

/// Windows' inverted schemes draw an opaque black border (`AND=0, XOR=0`) around an inverting
/// body (`AND=1, XOR=1`). The white outline belongs outside that border, not under it, or the
/// whole cursor is a plain black silhouette on a dark desktop (issue 192).
#[test]
fn an_inverted_scheme_cursor_is_outlined_around_its_black_border() {
    // A 7x7 cursor: a transparent margin, a two-pixel black border, an inverting 3x3 body.
    let mut pixels = vec![0u8; 7 * 7 * 4];
    for y in 1..6 {
        for x in 1..6 {
            let at = y * 7 + x;
            let body = (3..=5).contains(&x) && (3..=5).contains(&y);
            let pixel = if body {
                [255, 255, 255, 128]
            } else {
                [0, 0, 0, 255]
            };
            pixels[at * 4..at * 4 + 4].copy_from_slice(&pixel);
        }
    }
    let image = converted(noted(7, 7, true, pixels), 127, 300);
    let at = |x: usize, y: usize| &image.pixels[(y * 7 + x) * 4..][..4];
    // The body and its whole border stay black, as the host draws them.
    for (x, y) in [(4, 4), (1, 1), (5, 5), (3, 1), (1, 4)] {
        assert_eq!(at(x, y), [0, 0, 0, 255], "{x},{y}");
    }
    // The outline is on the outside of the border, where it can be seen.
    for (x, y) in [
        (0, 0),
        (2, 0),
        (6, 0),
        (0, 2),
        (6, 4),
        (0, 6),
        (3, 6),
        (6, 6),
    ] {
        assert_eq!(at(x, y), [255, 255, 255, 255], "{x},{y}");
    }
}

/// Windows Black scheme cursors are masked (`logic = true`) with an opaque black body and an
/// opaque white border, and no inverting pixels: `outline` must leave them untouched.
#[test]
fn windows_black_scheme_without_inverting_pixels_is_not_outlined() {
    let mut pixels = vec![0u8; 5 * 5 * 4];
    for y in 1..=3 {
        for x in 1..=3 {
            let at = y * 5 + x;
            let pixel = if (x, y) == (2, 2) {
                [0, 0, 0, 255]
            } else {
                [255, 255, 255, 255]
            };
            pixels[at * 4..at * 4 + 4].copy_from_slice(&pixel);
        }
    }
    let image = converted(noted(5, 5, true, pixels), 127, 100);
    let at = |x: usize, y: usize| &image.pixels[(y * 5 + x) * 4..][..4];
    assert_eq!(at(2, 2), [0, 0, 0, 255]);
    assert_eq!(at(1, 1), [255, 255, 255, 255]);
    for (x, y) in [(0, 0), (2, 0), (4, 0), (0, 2), (4, 2), (0, 4), (4, 4)] {
        assert_eq!(at(x, y), [0, 0, 0, 0], "{x},{y}");
    }
}

/// Opaque colored pixels touching an inverting pixel keep their color and are not expanded
/// into the white outline's black-glyph flood fill.
#[test]
fn masked_colored_pixels_touching_an_inverting_pixel_are_not_outlined() {
    let mut pixels = vec![0u8; 5 * 5 * 4];
    // Center pixel is inverting; its right neighbor is opaque red.
    pixels[(2 * 5 + 2) * 4..(2 * 5 + 2) * 4 + 4].copy_from_slice(&[255, 255, 255, 128]);
    pixels[(2 * 5 + 3) * 4..(2 * 5 + 3) * 4 + 4].copy_from_slice(&[255, 0, 0, 255]);
    let image = converted(noted(5, 5, true, pixels), 127, 100);
    let at = |x: usize, y: usize| &image.pixels[(y * 5 + x) * 4..][..4];
    assert_eq!(at(2, 2), [0, 0, 0, 255]);
    assert_eq!(at(3, 2), [255, 0, 0, 255]);
    // Transparent neighbors of the inverting pixel get the white outline.
    for (x, y) in [(1, 1), (2, 1), (3, 1), (1, 2), (1, 3), (2, 3), (3, 3)] {
        assert_eq!(at(x, y), [255, 255, 255, 255], "{x},{y}");
    }
    // Transparent neighbors of only the red pixel stay transparent.
    for (x, y) in [(4, 1), (4, 2), (4, 3)] {
        assert_eq!(at(x, y), [0, 0, 0, 0], "{x},{y}");
    }
}

/// A shape past the device's edge is shrunk with its hotspot and scale; an invisible one
/// hides the pointer and a malformed one is not sent.
#[test]
fn large_and_unusable_shapes() {
    let mut big = noted(128, 64, false, [0, 0, 255, 255].repeat(128 * 64));
    big.hotspot = [127, 32];
    let image = converted(big.clone(), 96, 200);
    assert_eq!((image.width, image.height), (96, 48));
    assert_eq!((image.hotspot_x, image.hotspot_y), (95, 24));
    assert_eq!(image.scale, 150);
    assert!(
        image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 255, 255])
    );
    // Shrunk below 100% the scale stays at the least the protocol takes.
    let image = converted(big, 32, 100);
    assert_eq!((image.width, image.height, image.scale), (32, 16, 100));
    // Half transparent: the color is weighted by alpha.
    let mut pixels = [0u8; 8];
    pixels[..4].copy_from_slice(&[200, 100, 50, 255]);
    let image = converted(noted(2, 1, false, pixels.to_vec()), 1, 100);
    assert_eq!(image.pixels, [200, 100, 50, 128]);
    assert!(matches!(
        image_of(noted(2, 2, false, vec![0; 16])),
        Converted::Hidden
    ));
    assert!(matches!(
        image_of(noted(2, 2, true, [0, 0, 0, 128].repeat(4))),
        Converted::Hidden
    ));
    assert!(matches!(
        image_of(noted(2, 2, false, vec![255; 12])),
        Converted::Unusable(_)
    ));
    assert!(matches!(
        image_of(noted(0, 2, false, Vec::new())),
        Converted::Unusable(_)
    ));
    // Hidden shapes are sent as HIDE, malformed ones as DEFAULT.
    let cursor = ClientCursor::default();
    cursor.on_request(&request(true, 96), true, 1);
    let clear: Arc<[u8]> = vec![0; 16].into();
    cursor.note(Some(pointer(&clear, 2, 2)), "D1");
    let now = Instant::now();
    assert_eq!(decoded(cursor.take(1, now, scale(100))), CursorShape::Hide);
    let short: Arc<[u8]> = vec![255; 12].into();
    cursor.note(Some(pointer(&short, 2, 2)), "D1");
    assert_eq!(
        decoded(cursor.take(1, now + INTERVAL, scale(100))),
        CursorShape::Default
    );
}

fn image_of(noted: Noted) -> Converted {
    image(&noted, 96, 100, false)
}

/// A client that asked for more than 96 px a side gets the host's full extent, so the desktop
/// can draw a shrunk pointer at the size the host drew it (issue 232).
#[test]
fn a_cursor_past_127_keeps_its_original_extent_for_a_v2_client() {
    let mut big = noted(256, 256, false, [0, 0, 255, 255].repeat(256 * 256));
    big.hotspot = [200, 100];
    let Converted::Image(shrunk) = image(&big, 127, 400, true) else {
        panic!("not an image");
    };
    assert_eq!((shrunk.width, shrunk.height), (127, 127));
    assert_eq!((shrunk.original_width, shrunk.original_height), (256, 256));
    assert_eq!(shrunk.scale, 198, "400% shrunk by 127/256");
    assert_eq!((shrunk.hotspot_x, shrunk.hotspot_y), (99, 50));
    // A version 1 client gets the legacy edge and no original extent.
    let Converted::Image(old) = image(&big, 96, 400, false) else {
        panic!("not an image");
    };
    assert_eq!((old.width, old.height), (96, 96));
    assert_eq!((old.original_width, old.original_height), (0, 0));
    assert_eq!(old.scale, 150);
}

/// A client that asked for the version 1 edge gets version 1 images: a pre-change Nightjar
/// rejects version 2, so a new host must never send it there.
#[test]
fn an_old_client_gets_version_1_images_within_its_96_edge() {
    let cursor = ClientCursor::default();
    cursor.on_request(&request(true, 96), true, 1);
    let big = solid(256, 256, [30, 40, 50, 255]);
    cursor.note(Some(pointer(&big, 256, 256)), "D1");
    let wire = cursor.take(1, Instant::now(), scale(400)).expect("a shape");
    assert_eq!(wire[0], 1, "version 1 to a client that asked for 96");
    let CursorShape::Image { image, .. } = CursorShape::decode(&wire).expect("a valid shape")
    else {
        panic!("not an image");
    };
    assert_eq!((image.width, image.height), (96, 96));
    assert_eq!((image.original_width, image.original_height), (0, 0));
    assert_eq!(image.scale, 150);
}

/// A pointer the video thread notes after the control loop's look is sent on
/// its next one, and the gate stays set while a coalesced shape waits out its
/// window.
#[test]
fn a_pointer_noted_after_the_loops_look_is_sent_on_the_next_one() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    let other = solid(4, 4, [40, 50, 60, 255]);
    let now = Instant::now();
    cursor.on_request(&request(true, 96), true, 1);
    // A quiet pass: the gate the control loop reads says nothing waits, and
    // the wait's own deadline is none either.
    assert!(!cursor.queued());
    assert_eq!(cursor.take(1, now, scale(100)), None);
    assert_eq!(cursor.next_due(), None);
    // The video thread notes a change after the look above.
    assert!(cursor.note(Some(pointer(&arrow, 4, 4)), "D1"));
    assert!(cursor.queued(), "the next pass sees the shape");
    assert_eq!(cursor.next_due(), None, "the first shape is not coalesced");
    assert!(matches!(
        decoded(cursor.take(1, now, scale(100))),
        CursorShape::Image { .. }
    ));
    assert!(!cursor.queued());
    assert_eq!(cursor.next_due(), None, "nothing waits");
    // A change inside the 16 ms window: nothing goes out now, but the gate
    // stays set, and the wait reports when the newest shape is due.
    assert!(cursor.note(Some(pointer(&other, 4, 4)), "D1"));
    assert!(cursor.queued());
    assert_eq!(
        cursor.take(1, now + Duration::from_millis(8), scale(100)),
        None,
        "coalesced"
    );
    assert!(cursor.queued(), "the newest shape still waits");
    assert_eq!(cursor.next_due(), Some(now + INTERVAL));
    assert!(matches!(
        decoded(cursor.take(1, now + INTERVAL, scale(100))),
        CursorShape::Image { .. }
    ));
    assert!(!cursor.queued(), "the last shape cleared the gate");
}

#[test]
fn follow_output_recomputes_scale_after_monitor_switch() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    let now = Instant::now();
    // No active cursor session or hidden pointer -> no-op.
    assert!(!cursor.follow_output("D2"));
    cursor.on_request(&request(true, 96), true, 1);
    assert!(cursor.note(None, "D1"));
    assert!(!cursor.follow_output("D2"));
    let _ = cursor.take(1, now, scale(100));

    assert!(cursor.note(Some(pointer(&arrow, 4, 4)), "D1"));
    assert!(matches!(
        decoded(cursor.take(1, now + INTERVAL, |out| {
            assert_eq!(out, "D1");
            Some(Ok(100))
        })),
        CursorShape::Image { ref image, .. } if image.scale == 100
    ));
    // Following the same output is a no-op; switching to D2 queries D2's scale.
    assert!(!cursor.follow_output("D1"));
    assert!(cursor.follow_output("D2"));
    assert!(cursor.queued());
    assert!(matches!(
        decoded(cursor.take(1, now + INTERVAL * 2, |out| {
            assert_eq!(out, "D2");
            Some(Ok(200))
        })),
        CursorShape::Image { ref image, .. } if image.scale == 200
    ));
}

#[test]
fn cursor_position_seq_stays_monotonic_across_disable_and_reenable() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    let enable = CursorShapeRequest {
        enabled: true,
        max_edge: 96,
        want_position: true,
        want_state: false,
    }
    .encode_bytes();
    let disable = CursorShapeRequest {
        enabled: false,
        max_edge: 96,
        want_position: false,
        want_state: false,
    }
    .encode_bytes();

    assert_eq!(cursor.on_request(&enable, true, 1), Some(true));
    assert!(cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([100, 100]),
        (1920, 1080),
    ));
    let first = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(first.seq, 1);

    assert!(cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([200, 150]),
        (1920, 1080),
    ));
    let second = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(second.seq, 2);

    // Disable and re-enable (and also re-enable directly without disabling):
    // seq must stay strictly greater than prior packets so in-flight unreliable
    // 0x5542 packets cannot poison the client's monotonic filter.
    assert_eq!(cursor.on_request(&disable, true, 1), Some(false));
    assert_eq!(cursor.on_request(&enable, true, 1), Some(true));
    assert!(cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([300, 200]),
        (1920, 1080),
    ));
    let third = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(third.seq, 3);

    assert_eq!(cursor.on_request(&enable, true, 1), Some(true));
    assert!(cursor.note_with_position(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([400, 250]),
        (1920, 1080),
    ));
    let fourth = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(fourth.seq, 4);
}

fn state_request(enabled: bool) -> Vec<u8> {
    CursorShapeRequest {
        enabled,
        max_edge: 127,
        want_position: true,
        want_state: true,
    }
    .encode_bytes()
}

fn position_request() -> Vec<u8> {
    CursorShapeRequest {
        enabled: true,
        max_edge: 127,
        want_position: true,
        want_state: false,
    }
    .encode_bytes()
}

/// The state taken for `owner`, decoded, and whether it goes reliably too.
fn taken_state(cursor: &ClientCursor, owner: usize) -> Option<(CursorState, bool)> {
    cursor.take_state(owner).map(|(bytes, reliable)| {
        assert_eq!(bytes.len(), 20);
        (
            CursorState::decode(&bytes).expect("a valid state"),
            reliable,
        )
    })
}

fn frame(separated: bool, visible: bool, position: (u16, u16)) -> FrameCursor {
    FrameCursor {
        separated,
        visible,
        blank: false,
        position,
    }
}

fn os(showing: bool, position: Option<(u16, u16)>) -> Option<OsCursor> {
    Some(OsCursor {
        showing,
        position,
        clip: None,
    })
}

fn state(visible: bool, composited: bool, (x_norm, y_norm): (u16, u16)) -> CursorState {
    CursorState {
        visible,
        composited,
        x_norm,
        y_norm,
        clip: None,
        seq: 0,
    }
}

/// Spec 4.4: the capture decides while it separates the pointer; Windows decides while the
/// pointer is in the video, and for a cursor the capture cannot see. A hidden cursor keeps its
/// last visible position.
#[test]
fn the_state_comes_from_the_capture_or_from_windows() {
    let last = (100, 200);
    let frame_at = (1000, 2000);
    let os_at = (3000, 4000);
    // Windows' reading: None before the first; Some((showing, on the streamed display)).
    let (shown, hidden, elsewhere) = (Some((true, true)), Some((false, true)), Some((true, false)));
    // (separated, the capture shows it, Windows) -> (visible, composited, position)
    let cases = [
        // Separated and shown by the capture: the frame, whatever Windows says.
        ((true, true, shown), (true, false, frame_at)),
        ((true, true, hidden), (true, false, frame_at)),
        ((true, true, None), (true, false, frame_at)),
        // Separated, hidden by the capture, shown by Windows on the display: software-drawn.
        ((true, false, shown), (true, true, os_at)),
        // Separated and hidden in both (SetCursor(NULL), hiding while typing): frozen.
        ((true, false, hidden), (false, false, last)),
        // Windows shows it on another display: hidden here.
        ((true, false, elsewhere), (false, false, last)),
        // No reading yet: not showing.
        ((true, false, None), (false, false, last)),
        // Not separated: in the video, visible as Windows says, at its position.
        ((false, false, shown), (true, true, os_at)),
        ((false, false, hidden), (false, true, last)),
        ((false, false, elsewhere), (false, true, last)),
        ((false, false, None), (false, true, last)),
    ];
    for ((separated, captured, windows), (visible, composited, at)) in cases {
        let frame = frame(separated, captured, frame_at);
        let os = windows.and_then(|(showing, on)| os(showing, on.then_some(os_at)));
        assert_eq!(
            derive_state(frame, os, last),
            state(visible, composited, at),
            "{frame:?} {os:?}"
        );
    }
    // The clip is always Windows', whoever gives the rest.
    let clip = Some([10, 20, 30, 40]);
    for frame in [frame(true, true, frame_at), frame(false, false, frame_at)] {
        let os = Some(OsCursor {
            showing: false,
            position: None,
            clip,
        });
        assert_eq!(derive_state(frame, os, last).clip, clip);
    }
    // A separated shape that draws nothing is hidden, whatever Windows says (it shows the
    // empty image as a cursor), and keeps the last visible position.
    for windows in [shown, hidden, elsewhere, None] {
        let blank = FrameCursor {
            blank: true,
            ..frame(true, true, frame_at)
        };
        let os = windows.and_then(|(showing, on)| os(showing, on.then_some(os_at)));
        assert_eq!(
            derive_state(blank, os, last),
            state(false, false, last),
            "{os:?}"
        );
    }
}

/// A game that hides the cursor with an empty image: the capture and Windows both show a
/// cursor, yet nothing of it can be seen, so the state is hidden (both ways) at the last
/// visible position, which a re-centring empty cursor does not move; a visible shape shows it
/// again at the frame's position.
#[test]
fn a_shape_that_draws_nothing_is_a_hidden_cursor() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    let empty = solid(4, 4, [10, 20, 30, 0]);
    let note = |pixels: &Arc<[u8]>, [x, y]: [i32; 2]| {
        cursor.note_frame(
            Some(pointer(pixels, 4, 4)),
            "D1",
            Some([x, y]),
            (1920, 1080),
            true,
            Some(Instant::now()),
        )
    };
    let at = |x: i32, y: i32| {
        (
            CursorPosition::normalize(x, 1920),
            CursorPosition::normalize(y, 1080),
        )
    };
    cursor.on_request(&state_request(true), true, 1);
    // GetCursorInfo shows the empty image as a cursor.
    cursor.note_os(
        1,
        OsCursor {
            showing: true,
            position: Some((40000, 40000)),
            clip: None,
        },
    );
    note(&arrow, [100, 100]);
    let (shown, _) = taken_state(&cursor, 1).unwrap();
    assert_eq!((shown.visible, shown.composited), (true, false));
    note(&empty, [500, 500]);
    let (hidden, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert_eq!(
        (
            hidden.visible,
            hidden.composited,
            hidden.x_norm,
            hidden.y_norm
        ),
        (false, false, at(100, 100).0, at(100, 100).1)
    );
    // The game re-centres its empty cursor: still hidden where it was last seen.
    note(&empty, [960, 540]);
    assert_eq!(cursor.take_state(1), None);
    // A visible shape again: shown at the frame's position, both ways.
    note(&arrow, [960, 540]);
    let (back, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert_eq!(
        (back.visible, back.composited, back.x_norm, back.y_norm),
        (true, false, at(960, 540).0, at(960, 540).1)
    );
}

/// The state takes a shape for a hidden cursor exactly when 0x5541 sends it as HIDE, by the
/// same function: a color shape with no alpha, and a monochrome or masked one of transparent
/// and no-op XOR pixels; one opaque or inverting pixel draws.
#[test]
fn a_state_hides_exactly_the_shapes_0x5541_sends_as_hide() {
    let four = |first: [u8; 4], rest: [u8; 4]| [first, rest, rest, rest].concat();
    let shapes = [
        (
            "transparent color",
            false,
            four([9, 9, 9, 0], [9, 9, 9, 0]),
            true,
        ),
        ("faint color", false, four([9, 9, 9, 1], [0; 4]), false),
        (
            "no-op XOR",
            true,
            four([0, 0, 0, 128], [0, 0, 0, 128]),
            true,
        ),
        (
            "transparent mask",
            true,
            four([255, 255, 255, 0], [0; 4]),
            true,
        ),
        (
            "one inverting pixel",
            true,
            four([255, 255, 255, 128], [0, 0, 0, 128]),
            false,
        ),
        (
            "one opaque mask pixel",
            true,
            four([0, 0, 0, 255], [0, 0, 0, 128]),
            false,
        ),
    ];
    for (name, logic, pixels, hidden) in shapes {
        let cursor = ClientCursor::default();
        cursor.on_request(&state_request(true), true, 1);
        let pixels: Arc<[u8]> = pixels.into();
        cursor.note_frame(
            Some(Pointer {
                width: 2,
                height: 2,
                hotspot: [0, 0],
                logic,
                pixels: &pixels,
            }),
            "D1",
            Some([10, 10]),
            (1920, 1080),
            true,
            Some(Instant::now()),
        );
        let shape = decoded(cursor.take(1, Instant::now(), scale(100)));
        assert_eq!(shape == CursorShape::Hide, hidden, "{name}: {shape:?}");
        let (state, _) = taken_state(&cursor, 1).unwrap();
        assert_eq!(state.visible, !hidden, "{name}");
        assert!(!state.composited, "{name}");
    }
}

/// Whether a shape draws nothing is worked out on the control thread's take, once a shape: not
/// by the frame path, not per frame or per pass, and not while the capture hides the pointer.
#[test]
fn a_shape_is_scanned_once_however_many_frames_show_it() {
    let scans = || BLANK_SCANS.with(std::cell::Cell::get);
    let cursor = ClientCursor::default();
    cursor.on_request(&state_request(true), true, 1);
    let empty = solid(4, 4, [0; 4]);
    let before = scans();
    for x in 0..10 {
        cursor.note_frame(
            Some(pointer(&empty, 4, 4)),
            "D1",
            Some([x, 0]),
            (1920, 1080),
            true,
            Some(Instant::now()),
        );
        assert_eq!(scans(), before + usize::from(x > 0), "not in note_frame");
        cursor.take_state(1);
        cursor.take_state(1);
    }
    assert_eq!(scans(), before + 1);
    // The same pixels in another allocation are another shape.
    let copy = solid(4, 4, [0; 4]);
    cursor.note_frame(
        Some(pointer(&copy, 4, 4)),
        "D1",
        Some([0, 0]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    );
    cursor.take_state(1);
    assert_eq!(scans(), before + 2);
    // A hidden pointer needs no look at any shape.
    cursor.note_frame(None, "D1", None, (1920, 1080), true, Some(Instant::now()));
    cursor.take_state(1);
    assert_eq!(scans(), before + 2);
}

#[test]
fn windows_fractions_normalize_like_positions() {
    assert_eq!(normalize_fraction(0.), 0);
    assert_eq!(normalize_fraction(1.), 65535);
    assert_eq!(normalize_fraction(0.5), 32768);
    assert_eq!(normalize_fraction(-0.25), 0);
    assert_eq!(normalize_fraction(1.5), 65535);
    assert_eq!(normalize_fraction(f64::NAN), 0);
    assert_eq!(
        OsCursor::from_fractions(true, Some((0.25, 0.75)), Some([(0., 0.5), (0.5, 1.)])),
        OsCursor {
            showing: true,
            position: Some((16384, 49151)),
            clip: Some([0, 32768, 32768, 65535]),
        }
    );
    assert_eq!(
        OsCursor::from_fractions(false, None, None),
        OsCursor::default()
    );
}

/// A state session's first state goes both ways; a move alone goes unreliable, any other
/// change both ways; an unchanged state sends nothing. One seq counts them all.
#[test]
fn a_state_session_sends_changes_with_the_reliable_copy_only_beyond_the_position() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    assert_eq!(cursor.on_request(&state_request(true), true, 1), Some(true));
    assert!(cursor.state_session());
    // Nothing before the first frame.
    cursor.note_os(1, OsCursor::default());
    assert_eq!(cursor.take_state(1), None);
    assert!(cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([0, 0]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    ));
    // Version 1 positions are not sent to a state session.
    assert!(!cursor.pos_queued());
    assert_eq!(cursor.take_position(1), None);
    // Only the owner gets states.
    assert_eq!(cursor.take_state(2), None);
    let (first, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable, "the first state goes both ways");
    assert_eq!(
        first,
        CursorState {
            visible: true,
            composited: false,
            x_norm: 0,
            y_norm: 0,
            clip: None,
            seq: 1,
        }
    );
    assert_eq!(cursor.take_state(1), None, "unchanged");

    // A move alone: unreliable.
    assert!(cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([1919, 1079]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    ));
    assert!(!cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([1919, 1079]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    ));
    let (moved, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(!reliable);
    assert_eq!((moved.x_norm, moved.y_norm, moved.seq), (65535, 65535, 2));

    // A clip from Windows: both ways. Another peer's reading is ignored.
    let clip = Some([100, 200, 300, 400]);
    cursor.note_os(
        2,
        OsCursor {
            showing: true,
            position: Some((5, 5)),
            clip: Some([0, 0, 1, 1]),
        },
    );
    assert_eq!(cursor.take_state(1), None);
    cursor.note_os(
        1,
        OsCursor {
            showing: true,
            position: Some((65535, 65535)),
            clip,
        },
    );
    let (clipped, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert_eq!((clipped.clip, clipped.seq), (clip, 3));

    // The cursor hides: both ways, at its last visible position.
    assert!(cursor.note_frame(None, "D1", None, (1920, 1080), true, Some(Instant::now())));
    cursor.note_os(
        1,
        OsCursor {
            showing: false,
            position: Some((65535, 65535)),
            clip,
        },
    );
    let (hidden, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert_eq!(
        (hidden.visible, hidden.composited, hidden.x_norm, hidden.seq),
        (false, false, 65535, 4)
    );
    // Windows moving a hidden cursor changes nothing.
    cursor.note_os(
        1,
        OsCursor {
            showing: false,
            position: Some((7, 7)),
            clip,
        },
    );
    assert_eq!(cursor.take_state(1), None);
}

/// The client's absolute position, as the input path decodes it: `x` across the reference
/// size less one, as sent.
fn absolute(x: i16, y: i16) -> Input {
    Input::Absolute {
        x,
        y,
        width: 1919,
        height: 1079,
    }
}

/// A game that keeps its visible cursor on one spot and puts it back after every move. Once a
/// frame noted after the client's input shows the cursor where none of the client's latest
/// absolute positions put it, or after relative input, the unchanged state goes again,
/// unreliable with the next seq, so the client hears the re-centring. An echo of the client's own
/// position, a stale frame, a hidden cursor and one in the video never go again.
#[test]
fn the_pc_holding_its_cursor_against_the_clients_input_sends_the_state_again() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    assert_eq!(cursor.on_request(&state_request(true), true, 1), Some(true));
    let mut now = Instant::now();
    let mut tick = || {
        now += Duration::from_millis(1);
        now
    };
    let centre_at = |at: Option<Instant>| {
        cursor.note_frame(
            Some(pointer(&arrow, 4, 4)),
            "D1",
            Some([960, 540]),
            (1920, 1080),
            true,
            at,
        )
    };
    assert!(centre_at(Some(tick())));
    let (first, _) = taken_state(&cursor, 1).unwrap();
    assert!(first.visible && !first.composited);
    assert_eq!(cursor.take_state(1), None, "unchanged");
    let again = |seq: u32| {
        let (state, reliable) = taken_state(&cursor, 1).expect("the state again");
        assert!(!reliable, "only the position was reported");
        assert_eq!(state, CursorState { seq, ..first });
    };

    // Relative input: nothing until a post-injection capture sample, then that spot again, once.
    let t_rel = tick();
    cursor.note_mouse_input(&[Input::Relative { x: 5, y: 0 }], t_rel);
    assert_eq!(cursor.take_state(1), None, "no frame after the input yet");
    assert!(
        centre_at(Some(tick())),
        "post-injection capture marking motion.fresh must wake control loop"
    );
    assert!(
        !centre_at(Some(tick())),
        "already-fresh motion must not wake repeatedly"
    );
    assert_eq!(cursor.take_state(2), None, "another peer's pass");
    again(first.seq + 1);
    assert_eq!(cursor.take_state(1), None, "once per input");
    assert!(!centre_at(Some(tick())));
    assert_eq!(cursor.take_state(1), None, "a frame without input");

    // The client put its cursor elsewhere and a post-injection frame still shows the centre: held.
    let t_abs = tick();
    cursor.note_mouse_input(&[absolute(1500, 540)], t_abs);
    assert!(centre_at(Some(tick())));
    again(first.seq + 2);

    // The client's own position at the centre: an echo, never sent again, and the fresh frame
    // ends the wait.
    let t_echo = tick();
    cursor.note_mouse_input(&[absolute(1500, 540), absolute(960, 540)], t_echo);
    assert!(centre_at(Some(tick())));
    assert_eq!(cursor.take_state(1), None, "where the client put it");
    // So does a newer position the frame catches up with only later.
    let t_catchup = tick();
    cursor.note_mouse_input(&[absolute(1000, 540)], t_catchup);
    assert!(centre_at(Some(tick())));
    assert_eq!(
        cursor.take_state(1),
        None,
        "the centre was the client's a moment ago"
    );

    // Only the latest positions count: once the centre is old, the PC holds it there.
    let moves: Vec<Input> = (0..INJECTED_POSITIONS as i16)
        .map(|step| absolute(1100 + step, 540))
        .collect();
    let t_moves = tick();
    cursor.note_mouse_input(&moves, t_moves);
    assert!(centre_at(Some(tick())));
    again(first.seq + 3);

    // A hidden cursor: its unchanged state does not go again.
    assert!(cursor.note_frame(None, "D1", None, (1920, 1080), true, Some(tick())));
    let (hidden, _) = taken_state(&cursor, 1).unwrap();
    assert!(!hidden.visible);
    let t_hid = tick();
    cursor.note_mouse_input(&[Input::Relative { x: 5, y: 0 }], t_hid);
    cursor.note_frame(None, "D1", None, (1920, 1080), true, Some(tick()));
    assert_eq!(cursor.take_state(1), None, "hidden");

    // Nor a cursor in the video.
    cursor.note_os(
        1,
        OsCursor {
            showing: true,
            position: Some((32768, 32768)),
            clip: None,
        },
    );
    cursor.note_frame(None, "D1", None, (1920, 1080), false, Some(tick()));
    let (composited, _) = taken_state(&cursor, 1).unwrap();
    assert!(composited.visible && composited.composited);
    let t_comp = tick();
    cursor.note_mouse_input(&[Input::Relative { x: 5, y: 0 }], t_comp);
    cursor.note_frame(None, "D1", None, (1920, 1080), false, Some(tick()));
    assert_eq!(cursor.take_state(1), None, "composited");
}

/// Re-encoding a reused pre-input frame (`captured_at == None`) or noting a capture acquired
/// before the client's mouse input finished injecting (`captured_at < injected_at`) must not
/// mark `motion.fresh` or resend the initial position (which would warp the client pointer
/// backwards on its first absolute move).
#[test]
fn reused_and_pre_injection_frames_do_not_resend_stale_cursor_position() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    assert_eq!(cursor.on_request(&state_request(true), true, 1), Some(true));
    let t0 = Instant::now();
    let note_centre = |captured_at: Option<Instant>| {
        cursor.note_frame(
            Some(pointer(&arrow, 4, 4)),
            "D1",
            Some([960, 540]),
            (1920, 1080),
            true,
            captured_at,
        )
    };
    assert!(note_centre(Some(t0)));
    let (first, _) = taken_state(&cursor, 1).unwrap();

    // First absolute mouse move finishes injecting at t0 + 5 ms; the client never sent (960, 540).
    let injected_at = t0 + Duration::from_millis(5);
    cursor.note_mouse_input(&[absolute(1500, 540)], injected_at);

    // 1. Re-encoding the reused pre-input image (`captured_at == None`) must NOT resend.
    assert!(!note_centre(None));
    assert_eq!(
        cursor.take_state(1),
        None,
        "reused frame must not trigger a backwards warp resend"
    );

    // 2. A fresh capture acquired BEFORE injection finished (`t0 + 4 ms < t0 + 5 ms`) must NOT resend.
    assert!(!note_centre(Some(t0 + Duration::from_millis(4))));
    assert_eq!(
        cursor.take_state(1),
        None,
        "pre-injection capture must not trigger a backwards warp resend"
    );

    // 3. A newer input arriving after a post-injection capture resets freshness until another
    //    post-injection capture arrives.
    assert!(note_centre(Some(injected_at + Duration::from_millis(1))));
    let injected_at_2 = injected_at + Duration::from_millis(2);
    cursor.note_mouse_input(&[absolute(1520, 540)], injected_at_2);
    assert!(!note_centre(None));
    assert_eq!(
        cursor.take_state(1),
        None,
        "newer input must wait for a capture after its own injection"
    );

    // 4. Once a genuinely post-injection capture still shows (960, 540), the host wakes and resends.
    assert!(note_centre(Some(injected_at_2)));
    let (resent, reliable) = taken_state(&cursor, 1).expect("post-injection held cursor resends");
    assert!(!reliable);
    assert_eq!(
        resent,
        CursorState {
            seq: first.seq + 1,
            ..first
        }
    );
}

/// A request without state ignores the input; input without mouse motion is nothing to judge.
#[test]
fn only_mouse_motion_in_a_state_session_is_noted() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    assert_eq!(cursor.on_request(&state_request(true), true, 1), Some(true));
    assert!(cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([960, 540]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    ));
    assert!(taken_state(&cursor, 1).is_some());
    cursor.note_mouse_input(
        &[Input::MouseButton {
            button: 1,
            down: true,
        }],
        Instant::now(),
    );
    cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([960, 540]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    );
    assert_eq!(cursor.take_state(1), None, "a click moves nothing");
}

/// The capture loses separation (idd-push re-arming, a large cursor): the cursor is in the
/// video, visible as Windows says rather than hidden, and the state says so both ways.
#[test]
fn a_frame_without_separation_reports_windows_cursor_as_composited() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    cursor.on_request(&state_request(true), true, 1);
    cursor.note_os(
        1,
        OsCursor {
            showing: true,
            position: Some((40000, 30000)),
            clip: None,
        },
    );
    cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([960, 540]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    );
    let (separated, _) = taken_state(&cursor, 1).unwrap();
    assert!(separated.visible && !separated.composited);
    assert_eq!(separated.x_norm, CursorPosition::normalize(960, 1920));
    // The frame path notes no pointer while it is in the video.
    assert!(cursor.note_frame(None, "D1", None, (1920, 1080), false, Some(Instant::now())));
    let (composited, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert_eq!(
        (
            composited.visible,
            composited.composited,
            composited.x_norm,
            composited.y_norm
        ),
        (true, true, 40000, 30000)
    );
    // Windows moves the cursor in the video: a move alone.
    cursor.note_os(
        1,
        OsCursor {
            showing: true,
            position: Some((41000, 30000)),
            clip: None,
        },
    );
    let (moved, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(!reliable);
    assert_eq!((moved.x_norm, moved.composited), (41000, true));
    // Separation back: the capture's cursor again, both ways.
    cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([0, 0]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    );
    let (back, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert_eq!(
        (back.visible, back.composited, back.x_norm),
        (true, false, 0)
    );
}

/// Version 1 positions and version 2 states share one seq, which never goes back across
/// disables and re-enables; each fresh state enable sends its first state both ways again.
#[test]
fn positions_and_states_share_one_seq_across_enables() {
    let cursor = ClientCursor::default();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    let note = |x: i32| {
        cursor.note_frame(
            Some(pointer(&arrow, 4, 4)),
            "D1",
            Some([x, 10]),
            (1920, 1080),
            true,
            Some(Instant::now()),
        )
    };
    cursor.on_request(&position_request(), true, 1);
    assert!(!cursor.state_session());
    note(1);
    assert_eq!(
        cursor.take_state(1),
        None,
        "a version 2 request gets no state"
    );
    let position = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(position.seq, 1);

    cursor.on_request(&state_request(true), true, 1);
    note(2);
    let (first, reliable) = taken_state(&cursor, 1).unwrap();
    assert_eq!((first.seq, reliable), (2, true));
    note(3);
    assert_eq!(taken_state(&cursor, 1).unwrap().0.seq, 3);

    // Re-enabled straight away: a fresh session, its first state both ways.
    cursor.on_request(&state_request(true), true, 1);
    note(3);
    let (again, reliable) = taken_state(&cursor, 1).unwrap();
    assert_eq!((again.seq, reliable), (4, true));

    // Disabled, then positions again.
    assert_eq!(
        cursor.on_request(&state_request(false), true, 1),
        Some(false)
    );
    assert!(!cursor.state_session());
    assert_eq!(cursor.take_state(1), None);
    cursor.on_request(&position_request(), true, 1);
    note(4);
    let position = CursorPosition::decode(&cursor.take_position(1).unwrap()).unwrap();
    assert_eq!(position.seq, 5);

    // A state session's peer going ends it.
    cursor.on_request(&state_request(true), true, 1);
    assert!(cursor.state_session());
    cursor.end(2);
    assert!(cursor.state_session());
    cursor.end(1);
    assert!(!cursor.state_session());
}

/// After a display switch the next state goes out both ways even unchanged, so the clip the
/// control loop maps onto the new display is never lost.
#[test]
fn follow_output_sends_the_next_state_both_ways() {
    let cursor = ClientCursor::default();
    cursor.on_request(&state_request(true), true, 1);
    // A hidden pointer: the shape session has nothing to refresh, the state session does.
    assert!(cursor.note_frame(None, "D1", None, (1920, 1080), true, Some(Instant::now())));
    let (first, _) = taken_state(&cursor, 1).unwrap();
    assert_eq!(cursor.take_state(1), None);
    assert!(cursor.follow_output("D2"));
    let (resent, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert_eq!(resent, CursorState { seq: 2, ..first });
    assert_eq!(cursor.take_state(1), None, "only once");
    // A session without state is as before.
    cursor.on_request(&position_request(), true, 1);
    assert!(cursor.note(None, "D1"));
    assert!(!cursor.follow_output("D2"));
}

/// While Windows has `CURSOR_SUPPRESSED` set (after touch/pen input from e.g. Void Link),
/// `OsCursor::showing` is false even though `position` is on the streamed display and `hCursor`
/// is non-null. With separated capture hiding the cursor too, `derive_state` and `take_state`
/// must report hidden (`visible = false, composited = false`) and never falsely claim a
/// DWM-composited cursor in the video.
#[test]
fn cursor_suppressed_does_not_report_composited_cursor() {
    let last = (1200, 2400);
    let suppressed_os = OsCursor {
        showing: false,
        position: Some((5000, 6000)),
        clip: None,
    };
    let separated_hidden = frame(true, false, last);
    let derived = derive_state(separated_hidden, Some(suppressed_os), last);
    assert_eq!(derived, state(false, false, last));
    assert!(!derived.composited);

    // End-to-end through ClientCursor state session: suppressed OS cursor never tells the
    // desktop client `composited = true`, and once cursor wake restores the separated hardware
    // cursor, the client immediately receives `visible = true, composited = false`.
    let cursor = ClientCursor::default();
    cursor.on_request(&state_request(true), true, 1);
    cursor.note_os(1, suppressed_os);
    assert!(cursor.note_frame(None, "D1", None, (1920, 1080), true, Some(Instant::now())));
    let (suppressed_state, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert!(!suppressed_state.visible);
    assert!(!suppressed_state.composited);

    let arrow = solid(4, 4, [10, 20, 30, 255]);
    cursor.note_os(
        1,
        OsCursor {
            showing: true,
            position: Some((5000, 6000)),
            clip: None,
        },
    );
    assert!(cursor.note_frame(
        Some(pointer(&arrow, 4, 4)),
        "D1",
        Some([960, 540]),
        (1920, 1080),
        true,
        Some(Instant::now()),
    ));
    let (woken, reliable) = taken_state(&cursor, 1).unwrap();
    assert!(reliable);
    assert!(woken.visible);
    assert!(!woken.composited);
}

#[test]
fn acquiring_a_cursor_generation_sees_its_mode_before_acknowledging() {
    let cursor = ClientCursor::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    std::thread::scope(|scope| {
        // Only the generation publishes the change to the reader. Wait for
        // its acknowledgement before allowing a subsequent mode to race it.
        scope.spawn(|| {
            for generation in 1..=1024 {
                let enabled = generation % 2 == 1;
                cursor.on_request(&state_request(enabled), true, 1);
                while cursor.needs_frame() {
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
            }
        });
        for expected in 1..=1024 {
            let generation = loop {
                let generation = cursor.toggle_gen();
                if generation >= expected {
                    break generation;
                }
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            };
            assert_eq!(cursor.active(), expected % 2 == 1);
            assert_eq!(cursor.state_session(), expected % 2 == 1);
            cursor.observe_frame(generation);
        }
    });
}

#[test]
fn cursor_session_toggle_requests_immediate_frame_pass() {
    let cursor = ClientCursor::default();
    assert!(!cursor.needs_frame());
    // Disabling an inactive session does not force a frame.
    assert_eq!(cursor.on_request(&request(false, 96), true, 1), Some(false));
    assert!(!cursor.needs_frame());

    // Enabling bumps toggle_gen so needs_frame stays true until observed.
    assert_eq!(cursor.on_request(&request(true, 96), true, 1), Some(true));
    assert!(cursor.needs_frame());
    let g1 = cursor.toggle_gen();
    let arrow = solid(4, 4, [10, 20, 30, 255]);
    assert!(cursor.note(Some(pointer(&arrow, 4, 4)), "D1"));
    // A concurrent disable landing after the video loop snapshotted `g1` must not be wiped
    // when that pass finishes and calls `observe_frame(g1)`.
    assert_eq!(cursor.on_request(&request(false, 96), true, 1), Some(false));
    cursor.observe_frame(g1);
    assert!(cursor.needs_frame());
    let g2 = cursor.toggle_gen();
    cursor.observe_frame(g2);
    assert!(!cursor.needs_frame());

    // Output switches must not clear a pending toggle frame pass.
    assert_eq!(cursor.on_request(&request(true, 96), true, 7), Some(true));
    let _ = cursor.follow_output("D2");
    assert!(cursor.needs_frame());
    cursor.observe_frame(cursor.toggle_gen());
    assert!(!cursor.needs_frame());

    // Ending an active owner's session marks `needs_frame` too.
    cursor.end(7);
    assert!(cursor.needs_frame());
}

#[test]
fn take_releases_state_lock_during_shrink_and_drops_superseded_shapes() {
    let cursor = Arc::new(ClientCursor::default());
    cursor.on_request(&request(true, 96), true, 1);

    let first = solid(256, 256, [10, 20, 30, 255]);
    let second = solid(64, 64, [40, 50, 60, 255]);
    assert!(cursor.note(Some(pointer(&first, 256, 256)), "D1"));

    // Verify `self.state.lock()` is NOT held during out-of-lock image preparation.
    let lock_free = Arc::new(AtomicBool::new(false));
    {
        let cursor = cursor.clone();
        let lock_free = lock_free.clone();
        ON_PREPARE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                lock_free.store(cursor.state.try_lock().is_ok(), Ordering::Relaxed);
            }));
        });
    }
    let payload = cursor.take(1, Instant::now(), scale(100));
    ON_PREPARE.with(|slot| *slot.borrow_mut() = None);
    assert!(
        lock_free.load(Ordering::Relaxed),
        "state.lock() must not be held while preparing/encoding cursor"
    );
    assert!(payload.is_some());

    // A newer shape arriving during out-of-lock preparation supersedes the in-flight shape.
    let t1 = Instant::now() + INTERVAL;
    let third = solid(48, 48, [70, 80, 90, 255]);
    assert!(cursor.note(Some(pointer(&second, 64, 64)), "D1"));
    {
        let cursor = cursor.clone();
        let third = third.clone();
        ON_PREPARE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                assert!(cursor.note(Some(pointer(&third, 48, 48)), "D1"));
            }));
        });
    }
    let superseded = cursor.take(1, t1, scale(100));
    ON_PREPARE.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(superseded, None);
    assert!(cursor.queued());
    match decoded(cursor.take(1, t1, scale(100))) {
        CursorShape::Image { image, .. } => assert_eq!((image.width, image.height), (48, 48)),
        other => panic!("expected latest 48x48 cursor image, got {other:?}"),
    }
}

#[test]
fn is_shape_blank_matches_straight_for_opaque_transparent_logic_and_invalid_inputs() {
    let mk = |w, h, logic, pixels: Vec<u8>| Noted {
        width: w,
        height: h,
        hotspot: [0, 0],
        logic,
        pixels: pixels.into(),
        output: "D1".into(),
    };
    let cases = [
        mk(1024, 1024, false, vec![0; 1024 * 1024 * 4]),
        mk(1024, 1024, true, [0, 0, 0, 128].repeat(1024 * 1024)),
        mk(
            2,
            2,
            false,
            vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 1],
        ),
        mk(
            2,
            2,
            true,
            vec![0, 0, 0, 128, 0, 0, 0, 0, 255, 255, 255, 128, 0, 0, 0, 0],
        ),
        mk(
            2,
            2,
            true,
            vec![0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        ),
        mk(0, 4, false, vec![]),
        mk(1025, 1, false, vec![0; 1025 * 4]),
        mk(2, 2, false, vec![0; 4]),
    ];
    for noted in &cases {
        assert_eq!(
            is_shape_blank(noted),
            matches!(straight(noted), Err(Converted::Hidden)),
            "{}x{} logic={}",
            noted.width,
            noted.height,
            noted.logic
        );
    }
}

#[test]
fn end_reports_whether_an_active_session_ended_for_video_wake() {
    let cursor = ClientCursor::default();
    assert!(!cursor.end(1));

    assert_eq!(cursor.on_request(&request(true, 96), true, 1), Some(true));
    assert!(cursor.needs_frame());
    cursor.observe_frame(cursor.toggle_gen());
    assert!(!cursor.needs_frame());

    // Another peer leaving does not end peer 1's session or need a video wake.
    assert!(!cursor.end(2));
    assert!(cursor.active());
    assert!(!cursor.needs_frame());

    // Owner leaving ends the session, marks a frame needed, and returns true so the
    // host wakes a static-desktop video loop immediately (#222).
    assert!(cursor.end(1));
    assert!(!cursor.active());
    assert!(cursor.needs_frame());
    assert!(!cursor.end(1));
}
