//! A validated virtual monitor inventory for private Work video. Every
//! window in a subscription must refer to the same worker-observed layout.

use super::{
    Display, Layout, MAX_DISPLAY_DIMENSION, MAX_DISPLAYS, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
    Orientation, ValidationError, checked_bounds,
};

const DISPLAY_BYTES: usize = 24;
const _: () = assert!(MAX_DISPLAY_DIMENSION <= u16::MAX as u32 && MAX_DISPLAYS <= u8::MAX as usize);

/// Immutable and ordered by logical display identity. Construct only from
/// the child desktop, or decode from a bound private worker exchange.
#[derive(Clone, PartialEq, Eq)]
pub struct Topology(Box<[Display]>);

impl Topology {
    pub const MIN_BYTES: usize = 1 + DISPLAY_BYTES;
    pub const MAX_BYTES: usize = 1 + MAX_DISPLAYS * DISPLAY_BYTES;

    pub fn new(displays: &[Display]) -> Result<Self, ValidationError> {
        Layout::validate_displays(displays)?;
        let mut canonical = Box::<[Display]>::from(displays);
        canonical.sort_unstable_by_key(|display| display.id);
        Ok(Self(canonical))
    }

    pub fn displays(&self) -> &[Display] {
        &self.0
    }

    /// The saved placement model requires the whole client area on one
    /// display. Matching by largest overlap would silently move windows.
    pub fn placement_display(
        &self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_pct: u16,
    ) -> Option<u64> {
        if width < MIN_WINDOW_WIDTH || height < MIN_WINDOW_HEIGHT {
            return None;
        }
        let (right, bottom) = checked_bounds(x, y, width, height)?;
        self.0.iter().find_map(|d| {
            let (r, b) = checked_bounds(d.x, d.y, d.width, d.height)?;
            (scale_pct == d.scale_pct && x >= d.x && y >= d.y && right <= r && bottom <= b)
                .then_some(d.id)
        })
    }

    /// Canonical RWVS v3 list. The media pipe hex-encodes exactly these bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(1 + self.0.len() * DISPLAY_BYTES);
        bytes.push(self.0.len() as u8);
        for d in &self.0 {
            bytes.extend_from_slice(&d.id.to_le_bytes());
            bytes.extend_from_slice(&d.x.to_le_bytes());
            bytes.extend_from_slice(&d.y.to_le_bytes());
            bytes.extend_from_slice(&(d.width as u16).to_le_bytes());
            bytes.extend_from_slice(&(d.height as u16).to_le_bytes());
            bytes.extend_from_slice(&d.scale_pct.to_le_bytes());
            bytes.push(match d.orientation {
                Orientation::Landscape => 0,
                Orientation::Portrait => 1,
                Orientation::LandscapeFlipped => 2,
                Orientation::PortraitFlipped => 3,
            });
            bytes.push(u8::from(d.primary));
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&count, body) = bytes.split_first()?;
        let n = usize::from(count);
        if !(1..=MAX_DISPLAYS).contains(&n) || body.len() != n * DISPLAY_BYTES {
            return None;
        }
        let mut displays = Vec::with_capacity(n);
        let mut previous = 0;
        for row in body.as_chunks::<DISPLAY_BYTES>().0 {
            let id = u64::from_le_bytes(row[..8].try_into().ok()?);
            if id <= previous || row[23] > 1 {
                return None;
            }
            previous = id;
            displays.push(Display {
                id,
                x: i32::from_le_bytes(row[8..12].try_into().ok()?),
                y: i32::from_le_bytes(row[12..16].try_into().ok()?),
                width: u16::from_le_bytes([row[16], row[17]]).into(),
                height: u16::from_le_bytes([row[18], row[19]]).into(),
                scale_pct: u16::from_le_bytes([row[20], row[21]]),
                orientation: match row[22] {
                    0 => Orientation::Landscape,
                    1 => Orientation::Portrait,
                    2 => Orientation::LandscapeFlipped,
                    3 => Orientation::PortraitFlipped,
                    _ => return None,
                },
                primary: row[23] == 1,
            });
        }
        Layout::validate_displays(&displays).ok()?;
        Some(Self(displays.into_boxed_slice()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> [Display; 2] {
        let primary = Layout::single_display(1920, 1080).displays[0];
        let left = Display {
            id: u64::MAX,
            x: -720,
            y: -320,
            width: 720,
            height: 1280,
            scale_pct: 175,
            orientation: Orientation::PortraitFlipped,
            primary: false,
        };
        [primary, left]
    }

    #[test]
    fn canonical_even_if_the_worker_enumerates_in_another_order() {
        let [primary, left] = pair();
        let topology = Topology::new(&[left, primary]).unwrap();
        assert_eq!(topology.displays(), &[primary, left]);
        assert!(topology == Topology::new(&[primary, left]).unwrap());
        let bytes = topology.encode();
        assert_eq!(bytes.len(), 49);
        assert_eq!(&bytes[17..25], &[128, 7, 56, 4, 100, 0, 0, 1]);
        assert_eq!(&bytes[33..37], &(-720i32).to_le_bytes());
        assert_eq!(&bytes[47..], &[3, 0]);
        assert!(Topology::decode(&bytes).unwrap() == topology);
        assert_eq!(
            topology.placement_display(-720, -320, 720, 1280, 175),
            Some(left.id)
        );
        assert_eq!(topology.placement_display(-720, -320, 720, 1280, 100), None);
        assert_eq!(topology.placement_display(-100, 0, 500, 300, 175), None);
        assert_eq!(topology.placement_display(i32::MAX, 0, 500, 300, 100), None);
        assert_eq!(topology.placement_display(0, 0, 100, 100, 100), None);
    }

    #[test]
    fn malformed_or_ambiguous_evidence_is_never_normalized_into_a_valid_list() {
        let bytes = Topology::new(&pair()).unwrap().encode();
        for n in 0..bytes.len() {
            assert!(Topology::decode(&bytes[..n]).is_none());
        }
        let mut reversed = bytes.clone();
        reversed[1..].rotate_left(DISPLAY_BYTES);
        assert!(Topology::decode(&reversed).is_none());
        for (index, bad) in [
            (0, 0),
            (0, 17),
            (1, 0),
            (23, 1),
            (23, 4),
            (24, 0),
            (48, 1),
            (48, 2),
        ] {
            let mut altered = bytes.clone();
            altered[index] = bad;
            assert!(Topology::decode(&altered).is_none());
        }
        let mut duplicate = bytes.clone();
        duplicate.copy_within(1..9, 25);
        assert!(Topology::decode(&duplicate).is_none());
        let mut overlap = bytes.clone();
        overlap[33..37].fill(0);
        assert!(Topology::decode(&overlap).is_none());
        let mut extra = bytes;
        extra.push(0);
        assert!(Topology::decode(&extra).is_none());
    }
}
