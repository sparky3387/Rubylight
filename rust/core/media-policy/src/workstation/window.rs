//! Exact client-area capture for a single Work presentation. All coordinates
//! are physical pixels. No resizing, clipping or defaulting to a larger frame.

/// A desktop rectangle in [left, top, right, bottom) order. Windows on a
/// secondary monitor may have negative coordinates.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bounds(pub i32, pub i32, pub i32, pub i32);

impl Bounds {
    fn size(self) -> Option<(u32, u32)> {
        let w = self.2.checked_sub(self.0)?;
        let h = self.3.checked_sub(self.1)?;
        (w > 0 && h > 0).then_some((w as u32, h as u32))
    }
}

/// One observed pairing of the visible frame and the client rectangle.
/// A change of shape or position retires this binding, even when the new
/// window has the same visible width and height.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ClientArea {
    frame: Bounds,
    client: Bounds,
    size: (u32, u32),
}

impl ClientArea {
    pub fn bind(frame: Bounds, client: Bounds, expected: (u32, u32)) -> Option<Self> {
        let size = frame.size()?;
        (client.size()? == expected
            && client.0 >= frame.0
            && client.1 >= frame.1
            && client.2 <= frame.2
            && client.3 <= frame.3)
            .then_some(Self {
                frame,
                client,
                size,
            })
    }

    pub fn matches_pool(self, pool: (i32, i32)) -> bool {
        // Both components come from positive checked i32 differences.
        (self.size.0 as i32, self.size.1 as i32) == pool
    }

    /// The frame pool, reported content and actual GPU texture must agree.
    /// The caller can never interpret an absent crop as a full-window copy.
    pub fn crop(
        self,
        pool: (i32, i32),
        content: (i32, i32),
        texture: (u32, u32),
    ) -> Option<[u32; 4]> {
        if pool != content || self.size != texture || !self.matches_pool(pool) {
            return None;
        }
        // Containment and checked positive dimensions bound all differences.
        Some([
            (self.client.0 - self.frame.0) as u32,
            (self.client.1 - self.frame.1) as u32,
            (self.client.2 - self.frame.0) as u32,
            (self.client.3 - self.frame.1) as u32,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FRAME: Bounds = Bounds(-2010, -40, -70, 1080);
    const CLIENT: Bounds = Bounds(-2000, -10, -80, 1070);
    const SIZE: (u32, u32) = (1920, 1080);
    const POOL: (i32, i32) = (1940, 1120);

    #[test]
    fn only_the_pinned_client_area_is_copied_on_a_negative_origin_display() {
        let area = ClientArea::bind(FRAME, CLIENT, SIZE).unwrap();
        assert_eq!(
            area.crop(POOL, POOL, (1940, 1120)),
            Some([10, 30, 1930, 1110])
        );
        let borderless = ClientArea::bind(CLIENT, CLIENT, SIZE).unwrap();
        assert_eq!(
            borderless.crop((1920, 1080), (1920, 1080), SIZE),
            Some([0, 0, 1920, 1080])
        );
        assert!(ClientArea::bind(FRAME, Bounds(-2000, -9, -80, 1071), SIZE) != Some(area));
    }

    #[test]
    fn stale_pool_empty_content_or_different_texture_is_never_cropped() {
        let area = ClientArea::bind(FRAME, CLIENT, SIZE).unwrap();
        for other in [
            (1939, 1120),
            (1940, 1119),
            (1941, 1120),
            (1940, 1121),
            (0, 0),
            (-1, -1),
        ] {
            let texture = (other.0 as u32, other.1 as u32);
            assert!(area.crop(other, POOL, (1940, 1120)).is_none());
            assert!(area.crop(POOL, other, (1940, 1120)).is_none());
            assert!(area.crop(POOL, POOL, texture).is_none());
            assert!(area.crop(other, other, texture).is_none());
        }
    }

    #[test]
    fn no_partial_overlap_unknown_or_wrapped_geometry_can_expand_the_window() {
        for invalid in [
            Bounds(-2011, -10, -91, 1070),
            Bounds(-1989, -10, -69, 1070),
            Bounds(-2000, -41, -80, 1039),
            Bounds(-2000, 1, -80, 1081),
            Bounds(0, 0, 0, 0),
            Bounds(10, 10, -10, -10),
            Bounds(i32::MIN, 0, i32::MAX, 1),
        ] {
            assert!(ClientArea::bind(FRAME, invalid, SIZE).is_none());
            assert!(ClientArea::bind(invalid, CLIENT, SIZE).is_none());
        }
        assert!(ClientArea::bind(FRAME, CLIENT, (1920, 1079)).is_none());
        assert!(ClientArea::bind(FRAME, Bounds(0, 0, 0, 0), (0, 0)).is_none());
    }
}
