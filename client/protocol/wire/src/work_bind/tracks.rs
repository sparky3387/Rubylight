//! Pure canonical codec for paired Work video track lists (`RWBN` kinds 5 and 6).
//! Encodes and validates the exact `RWVS` track descriptions and optional
//! workspace application mappings plus canonical monitor topology.

use super::Error::Invalid;
use crate::work_video::{Application, MAX_TRACKS, Track};
use rubylight_native_api::workspace::Topology;

const TRACK_BYTES: usize = 58;
const APP_BYTES: usize = 16;
const _: () = assert!(MAX_TRACKS <= u8::MAX as usize);

pub(super) const MIN_ORDINARY_BYTES: usize = 1 + TRACK_BYTES;
pub(super) const MAX_ORDINARY_BYTES: usize = 1 + MAX_TRACKS * TRACK_BYTES;
pub(super) const MIN_WORKSPACE_BYTES: usize = MIN_ORDINARY_BYTES + APP_BYTES + Topology::MIN_BYTES;

pub(super) fn ordinary_size(len: usize) -> bool {
    (MIN_ORDINARY_BYTES..=MAX_ORDINARY_BYTES).contains(&len)
        && (len - 1).is_multiple_of(TRACK_BYTES)
}

pub(super) const MAX_BYTES: usize =
    1 + MAX_TRACKS * (TRACK_BYTES + APP_BYTES) + Topology::MAX_BYTES;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Tracks {
    pub(super) tracks: Vec<Track>,
    pub(super) apps: Vec<Application>,
    pub(super) topology: Option<Topology>,
}

fn u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("8-byte track field"))
}

fn u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().expect("4-byte track field"))
}

fn i32_le(bytes: &[u8]) -> i32 {
    i32::from_le_bytes(bytes.try_into().expect("4-byte track field"))
}

fn decode_bool(byte: u8) -> super::Result<bool> {
    match byte {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Invalid),
    }
}

fn decode_track(row: &[u8; TRACK_BYTES]) -> super::Result<Track> {
    Ok(Track {
        window: u64_le(&row[0..8]),
        incarnation: u64_le(&row[8..16]),
        base: u64_le(&row[16..24]),
        x: i32_le(&row[24..28]),
        y: i32_le(&row[28..32]),
        width: u32_le(&row[32..36]),
        height: u32_le(&row[36..40]),
        scale_pct: u16::from_le_bytes([row[40], row[41]]),
        video_width: u32_le(&row[42..46]),
        video_height: u32_le(&row[46..50]),
        format: u32_le(&row[50..54]),
        colorspace: row[54],
        hdr: decode_bool(row[55])?,
        packing: row[56],
        full_range: decode_bool(row[57])?,
    })
}

fn validate(
    tracks: &[Track],
    apps: &[Application],
    topology: Option<&Topology>,
) -> super::Result<()> {
    if !(1..=MAX_TRACKS).contains(&tracks.len()) {
        return Err(Invalid);
    }
    match topology {
        None if !apps.is_empty() => return Err(Invalid),
        Some(_) if apps.len() != tracks.len() => return Err(Invalid),
        _ => {}
    }
    for (i, track) in tracks.iter().enumerate() {
        track.validate().map_err(|_| Invalid)?;
        if tracks[..i].iter().any(|prev| prev.window == track.window) {
            return Err(Invalid);
        }
        if topology.is_some_and(|t| {
            t.placement_display(track.x, track.y, track.width, track.height, track.scale_pct)
                .is_none()
        }) {
            return Err(Invalid);
        }
    }
    for (i, app) in apps.iter().enumerate() {
        if app.id == 0 || app.reopen == Some(0) || apps[..i].iter().any(|prev| prev.id == app.id) {
            return Err(Invalid);
        }
    }
    Ok(())
}

pub(super) fn encode(
    tracks: &[Track],
    apps: &[Application],
    topology: Option<&Topology>,
) -> super::Result<Vec<u8>> {
    validate(tracks, apps, topology)?;
    let encoded_topology = topology.map(Topology::encode);
    let total = 1
        + tracks.len() * TRACK_BYTES
        + apps.len() * APP_BYTES
        + encoded_topology.as_ref().map_or(0, Vec::len);
    if total > MAX_BYTES {
        return Err(Invalid);
    }
    let mut out = Vec::with_capacity(total);
    crate::work_video::describe(tracks, apps, encoded_topology.as_deref(), |bytes| {
        out.extend_from_slice(bytes);
    });
    debug_assert_eq!(out.len(), total);
    Ok(out)
}

pub(super) fn decode(bytes: &[u8], workspace: bool) -> super::Result<Tracks> {
    if bytes.len() > MAX_BYTES {
        return Err(Invalid);
    }
    let (&count, rest) = bytes.split_first().ok_or(Invalid)?;
    let count = usize::from(count);
    if !(1..=MAX_TRACKS).contains(&count) {
        return Err(Invalid);
    }
    let (track_bytes, tail) = rest.split_at_checked(count * TRACK_BYTES).ok_or(Invalid)?;
    let (app_bytes, topology): (&[u8], Option<Topology>) = if workspace {
        let (app_bytes, topo_bytes) = tail.split_at_checked(count * APP_BYTES).ok_or(Invalid)?;
        let topology = Topology::decode(topo_bytes).ok_or(Invalid)?;
        (app_bytes, Some(topology))
    } else {
        if !tail.is_empty() {
            return Err(Invalid);
        }
        (&[], None)
    };

    let (rows, rem) = track_bytes.as_chunks::<TRACK_BYTES>();
    debug_assert!(rem.is_empty());
    let mut tracks = Vec::with_capacity(rows.len());
    for row in rows {
        tracks.push(decode_track(row)?);
    }

    let (app_rows, app_rem) = app_bytes.as_chunks::<APP_BYTES>();
    debug_assert!(app_rem.is_empty());
    let mut apps = Vec::with_capacity(app_rows.len());
    for row in app_rows {
        let id = u64_le(&row[0..8]);
        let reopen = u64_le(&row[8..16]);
        apps.push(Application {
            id,
            reopen: (reopen != 0).then_some(reopen),
        });
    }

    validate(&tracks, &apps, topology.as_ref())?;
    Ok(Tracks {
        tracks,
        apps,
        topology,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_native_api::workspace::{Display, MAX_DISPLAYS, Orientation};

    fn sample_tracks() -> Vec<Track> {
        vec![
            Track {
                window: 0x0102_0304_0506_0708,
                incarnation: 0x1112_1314_1516_1718,
                base: 0x2122_2324_2526_2728,
                x: 10,
                y: 20,
                width: 1280,
                height: 720,
                scale_pct: 100,
                video_width: 1920,
                video_height: 1080,
                format: 0x0100,
                colorspace: 1,
                hdr: false,
                packing: 0,
                full_range: false,
            },
            Track {
                window: 0x3132_3334_3536_3738,
                incarnation: 0x4142_4344_4546_4748,
                base: 15,
                x: -1000,
                y: -100,
                width: 640,
                height: 360,
                scale_pct: 150,
                video_width: 1280,
                video_height: 720,
                format: 0x0200,
                colorspace: 2,
                hdr: true,
                packing: 1,
                full_range: true,
            },
        ]
    }

    fn sample_apps() -> Vec<Application> {
        vec![
            Application {
                id: 0x0a0b_0c0d_0e0f_1011,
                reopen: Some(0x1a1b_1c1d_1e1f_2021),
            },
            Application {
                id: 0x2a2b_2c2d_2e2f_3031,
                reopen: None,
            },
        ]
    }

    fn sample_topology() -> Topology {
        Topology::new(&[
            Display {
                id: 1,
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale_pct: 100,
                orientation: Orientation::Landscape,
                primary: true,
            },
            Display {
                id: 2,
                x: -1080,
                y: -200,
                width: 1080,
                height: 1920,
                scale_pct: 150,
                orientation: Orientation::Portrait,
                primary: false,
            },
        ])
        .unwrap()
    }

    #[test]
    fn deterministic_vectors_and_round_trips() {
        assert_eq!(MAX_BYTES, 2754);
        let tracks = sample_tracks();
        let apps = sample_apps();
        let topology = sample_topology();

        let expected: &[u8] = &[
            0x02, 0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x18, 0x17, 0x16, 0x15, 0x14,
            0x13, 0x12, 0x11, 0x28, 0x27, 0x26, 0x25, 0x24, 0x23, 0x22, 0x21, 0x0a, 0x00, 0x00,
            0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0xd0, 0x02, 0x00, 0x00, 0x64,
            0x00, 0x80, 0x07, 0x00, 0x00, 0x38, 0x04, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01,
            0x00, 0x00, 0x00, 0x38, 0x37, 0x36, 0x35, 0x34, 0x33, 0x32, 0x31, 0x48, 0x47, 0x46,
            0x45, 0x44, 0x43, 0x42, 0x41, 0x0f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18,
            0xfc, 0xff, 0xff, 0x9c, 0xff, 0xff, 0xff, 0x80, 0x02, 0x00, 0x00, 0x68, 0x01, 0x00,
            0x00, 0x96, 0x00, 0x00, 0x05, 0x00, 0x00, 0xd0, 0x02, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x00, 0x02, 0x01, 0x01, 0x01, 0x11, 0x10, 0x0f, 0x0e, 0x0d, 0x0c, 0x0b, 0x0a, 0x21,
            0x20, 0x1f, 0x1e, 0x1d, 0x1c, 0x1b, 0x1a, 0x31, 0x30, 0x2f, 0x2e, 0x2d, 0x2c, 0x2b,
            0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x07,
            0x38, 0x04, 0x64, 0x00, 0x00, 0x01, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0xc8, 0xfb, 0xff, 0xff, 0x38, 0xff, 0xff, 0xff, 0x38, 0x04, 0x80, 0x07, 0x96, 0x00,
            0x01, 0x00,
        ];

        let workspace_bytes = encode(&tracks, &apps, Some(&topology)).unwrap();
        assert_eq!(workspace_bytes, expected);
        let decoded_workspace = decode(&workspace_bytes, true).unwrap();
        assert!(
            decoded_workspace
                == Tracks {
                    tracks: tracks.clone(),
                    apps: apps.clone(),
                    topology: Some(topology),
                }
        );

        let ordinary_bytes = encode(&tracks, &[], None).unwrap();
        assert_eq!(ordinary_bytes, &expected[..1 + 2 * TRACK_BYTES]);
        let decoded_ordinary = decode(&ordinary_bytes, false).unwrap();
        assert!(
            decoded_ordinary
                == Tracks {
                    tracks,
                    apps: Vec::new(),
                    topology: None,
                }
        );

        assert_eq!(decode(&workspace_bytes, false).err(), Some(Invalid));
        assert_eq!(decode(&ordinary_bytes, true).err(), Some(Invalid));

        // Ordinary video does not require workspace topology containment or min window size.
        let small = Track {
            width: 100,
            height: 80,
            x: -5000,
            ..sample_tracks()[0]
        };
        let small_bytes = encode(&[small], &[], None).unwrap();
        assert!(decode(&small_bytes, false).unwrap().tracks == vec![small]);
    }

    #[test]
    fn rejects_bad_lengths_and_partial_pairs() {
        let tracks = sample_tracks();
        let apps = sample_apps();
        let topology = sample_topology();
        let ordinary = encode(&tracks, &[], None).unwrap();
        let workspace = encode(&tracks, &apps, Some(&topology)).unwrap();

        assert_eq!(decode(&[], false).err(), Some(Invalid));
        assert_eq!(decode(&[], true).err(), Some(Invalid));
        let oversize = vec![1u8; MAX_BYTES + 1];
        assert_eq!(decode(&oversize, false).err(), Some(Invalid));
        assert_eq!(decode(&oversize, true).err(), Some(Invalid));

        for bad_count in [0u8, (MAX_TRACKS + 1) as u8, u8::MAX] {
            let mut bad = ordinary.clone();
            bad[0] = bad_count;
            assert_eq!(decode(&bad, false).err(), Some(Invalid));
            let mut bad_ws = workspace.clone();
            bad_ws[0] = bad_count;
            assert_eq!(decode(&bad_ws, true).err(), Some(Invalid));
        }

        for len in 0..ordinary.len() {
            assert_eq!(decode(&ordinary[..len], false).err(), Some(Invalid));
        }
        for len in 0..workspace.len() {
            assert_eq!(decode(&workspace[..len], true).err(), Some(Invalid));
        }

        let mut extra_ordinary = ordinary;
        extra_ordinary.push(0);
        assert_eq!(decode(&extra_ordinary, false).err(), Some(Invalid));
        let mut extra_workspace = workspace;
        extra_workspace.push(0);
        assert_eq!(decode(&extra_workspace, true).err(), Some(Invalid));

        assert_eq!(encode(&[], &[], None).err(), Some(Invalid));
        assert_eq!(encode(&[], &[], Some(&topology)).err(), Some(Invalid));
        assert_eq!(encode(&tracks, &apps, None).err(), Some(Invalid));
        assert_eq!(encode(&tracks, &[], Some(&topology)).err(), Some(Invalid));
        assert_eq!(
            encode(&tracks, &apps[..1], Some(&topology)).err(),
            Some(Invalid)
        );
        assert_eq!(
            encode(&tracks[..1], &apps, Some(&topology)).err(),
            Some(Invalid)
        );
    }

    #[test]
    fn rejects_bad_fields_flags_ids_and_placement() {
        let tracks = sample_tracks();
        let apps = sample_apps();
        let topology = sample_topology();
        let ordinary = encode(&tracks[..1], &[], None).unwrap();
        let workspace = encode(&tracks, &apps, Some(&topology)).unwrap();

        // Unknown boolean flag values on the wire (hdr at +55, full_range at +57).
        for offset in [1 + 55, 1 + 57] {
            for bad in [2u8, u8::MAX] {
                let mut mutated = ordinary.clone();
                mutated[offset] = bad;
                assert_eq!(decode(&mutated, false).err(), Some(Invalid));
            }
        }

        // Invalid Track fields on encode.
        let invalid_tracks = [
            Track {
                window: 0,
                ..tracks[0]
            },
            Track {
                incarnation: 0,
                ..tracks[0]
            },
            Track {
                base: u64::MAX,
                ..tracks[0]
            },
            Track {
                width: 0,
                ..tracks[0]
            },
            Track {
                scale_pct: 49,
                ..tracks[0]
            },
            Track {
                format: 0x9999,
                ..tracks[0]
            },
            Track {
                colorspace: 3,
                ..tracks[0]
            },
            Track {
                hdr: true,
                ..tracks[0]
            },
            Track {
                packing: 99,
                ..tracks[0]
            },
        ];
        for bad in invalid_tracks {
            assert_eq!(encode(&[bad], &[], None).err(), Some(Invalid));
        }
        // Invalid Track field on decode (colorspace = 3, zero window).
        let mut bad_cs = ordinary.clone();
        bad_cs[1 + 54] = 3;
        assert_eq!(decode(&bad_cs, false).err(), Some(Invalid));
        let mut zero_win = ordinary;
        zero_win[1..9].fill(0);
        assert_eq!(decode(&zero_win, false).err(), Some(Invalid));

        // Duplicate window IDs on encode and decode.
        let mut dup_win = tracks.clone();
        dup_win[1].window = dup_win[0].window;
        assert_eq!(encode(&dup_win, &[], None).err(), Some(Invalid));
        let mut dup_win_wire = workspace.clone();
        dup_win_wire.copy_within(1..9, 1 + TRACK_BYTES);
        assert_eq!(decode(&dup_win_wire, true).err(), Some(Invalid));

        // Zero, duplicate, and Some(0) reopen application IDs.
        let zero_app = [
            Application {
                id: 0,
                reopen: None,
            },
            apps[1],
        ];
        assert_eq!(
            encode(&tracks, &zero_app, Some(&topology)).err(),
            Some(Invalid)
        );
        let dup_app = [
            apps[0],
            Application {
                id: apps[0].id,
                reopen: None,
            },
        ];
        assert_eq!(
            encode(&tracks, &dup_app, Some(&topology)).err(),
            Some(Invalid)
        );
        let zero_reopen = [
            Application {
                id: apps[0].id,
                reopen: Some(0),
            },
            apps[1],
        ];
        assert_eq!(
            encode(&tracks, &zero_reopen, Some(&topology)).err(),
            Some(Invalid)
        );

        let apps_start = 1 + 2 * TRACK_BYTES;
        let mut zero_app_wire = workspace.clone();
        zero_app_wire[apps_start..apps_start + 8].fill(0);
        assert_eq!(decode(&zero_app_wire, true).err(), Some(Invalid));
        let mut dup_app_wire = workspace.clone();
        dup_app_wire.copy_within(apps_start..apps_start + 8, apps_start + APP_BYTES);
        assert_eq!(decode(&dup_app_wire, true).err(), Some(Invalid));

        // Workspace placement containment, min size, and scale matching.
        let bad_placements = [
            Track {
                x: -100,
                y: 20,
                width: 640,
                height: 360,
                scale_pct: 100,
                ..tracks[0]
            },
            Track {
                x: 2000,
                y: 20,
                ..tracks[0]
            },
            Track {
                scale_pct: 150,
                ..tracks[0]
            },
            Track {
                width: 159,
                height: 360,
                ..tracks[0]
            },
            Track {
                width: 320,
                height: 119,
                ..tracks[0]
            },
        ];
        for bad in bad_placements {
            assert_eq!(
                encode(&[bad], &apps[..1], Some(&topology)).err(),
                Some(Invalid)
            );
        }
        // Wire scale mismatch against topology (change track 0 scale_pct from 100 to 150).
        let mut bad_scale_wire = workspace.clone();
        bad_scale_wire[1 + 40..1 + 42].copy_from_slice(&150u16.to_le_bytes());
        assert_eq!(decode(&bad_scale_wire, true).err(), Some(Invalid));

        // Corrupt topology tail (zero displays, bad primary flag).
        let topo_start = apps_start + 2 * APP_BYTES;
        let mut bad_topo = workspace.clone();
        bad_topo[topo_start] = 0;
        assert_eq!(decode(&bad_topo, true).err(), Some(Invalid));
        let mut bad_primary = workspace;
        bad_primary[topo_start + 24] = 2;
        assert_eq!(decode(&bad_primary, true).err(), Some(Invalid));
    }

    #[test]
    fn accepts_max_count_and_rejects_overflow() {
        let displays: Vec<Display> = (0..MAX_DISPLAYS)
            .map(|i| Display {
                id: (i + 1) as u64,
                x: (i as i32) * 640,
                y: 0,
                width: 640,
                height: 480,
                scale_pct: 100,
                orientation: Orientation::Landscape,
                primary: i == 0,
            })
            .collect();
        let topology = Topology::new(&displays).unwrap();

        let template = sample_tracks()[0];
        let tracks: Vec<Track> = (0..MAX_TRACKS)
            .map(|i| Track {
                window: (i + 1) as u64,
                incarnation: (i + 10) as u64,
                base: i as u64,
                x: ((i % MAX_DISPLAYS) as i32) * 640,
                y: 0,
                width: 320,
                height: 240,
                scale_pct: 100,
                ..template
            })
            .collect();
        let apps: Vec<Application> = (0..MAX_TRACKS)
            .map(|i| Application {
                id: (i + 101) as u64,
                reopen: (i % 2 == 0).then_some((i + 1001) as u64),
            })
            .collect();

        let workspace_bytes = encode(&tracks, &apps, Some(&topology)).unwrap();
        assert_eq!(workspace_bytes.len(), MAX_BYTES);
        let decoded_ws = decode(&workspace_bytes, true).unwrap();
        assert!(
            decoded_ws
                == Tracks {
                    tracks: tracks.clone(),
                    apps: apps.clone(),
                    topology: Some(topology.clone()),
                }
        );

        let ordinary_bytes = encode(&tracks, &[], None).unwrap();
        assert_eq!(ordinary_bytes.len(), 1 + MAX_TRACKS * TRACK_BYTES);
        let decoded_ord = decode(&ordinary_bytes, false).unwrap();
        assert!(
            decoded_ord
                == Tracks {
                    tracks: tracks.clone(),
                    apps: Vec::new(),
                    topology: None,
                }
        );

        let mut too_many_tracks = tracks;
        too_many_tracks.push(Track {
            window: (MAX_TRACKS + 1) as u64,
            ..template
        });
        let mut too_many_apps = apps;
        too_many_apps.push(Application {
            id: (MAX_TRACKS + 101) as u64,
            reopen: None,
        });
        assert_eq!(encode(&too_many_tracks, &[], None).err(), Some(Invalid));
        assert_eq!(
            encode(&too_many_tracks, &too_many_apps, Some(&topology)).err(),
            Some(Invalid)
        );
    }
}
