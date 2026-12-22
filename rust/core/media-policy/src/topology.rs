//! Checked client display placements independent of Windows display handles.
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Physical,
    Client,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Left,
    Right,
    Above,
    Below,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Alignment {
    Start,
    Center,
    End,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub anchor_kind: Kind,
    pub anchor_id: String,
    pub edge: Edge,
    pub alignment: Alignment,
    pub gap_px: u32,
    #[serde(default)]
    pub primary: bool,
    /// Exact pixel offset along the shared edge (from the anchor's top-left corner),
    /// preserved when a placement is remembered from Windows Display Settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_px: Option<i32>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Layout {
    pub version: u32,
    pub placements: BTreeMap<String, Placement>,
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            version: 1,
            placements: BTreeMap::new(),
        }
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
}
/// A proposed desktop position for one active display in an interactive arrangement.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProposedPosition {
    pub device_id: String,
    pub x: i32,
    pub y: i32,
    #[serde(default)]
    pub primary: Option<bool>,
    /// Keep this display cloned with the named display: they currently share
    /// one desktop rectangle and must share the proposed one too. Additive;
    /// older clients omit it and identical positions are still accepted for a
    /// group that is already cloned today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_of: Option<String>,
}
/// Axis-aligned desktop rectangle in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}
impl Rect {
    pub fn from_node(node: &Node) -> Self {
        Self {
            x: i64::from(node.desired_position.x),
            y: i64::from(node.desired_position.y),
            width: i64::from(node.mode.width),
            height: i64::from(node.mode.height),
        }
    }
    /// Strictly overlapping interior area (touching along an edge is NOT an overlap).
    pub fn overlaps(self, other: Self) -> bool {
        self.x < other.x + other.width
            && self.x + self.width > other.x
            && self.y < other.y + other.height
            && self.y + self.height > other.y
    }
    /// Shares a non-zero edge segment with `other` without overlapping.
    pub fn touches(self, other: Self) -> bool {
        if self.overlaps(other) {
            return false;
        }
        let shared_y = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        let shared_x = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let touch_x =
            (self.x + self.width == other.x || other.x + other.width == self.x) && shared_y > 0;
        let touch_y =
            (self.y + self.height == other.y || other.y + other.height == self.y) && shared_x > 0;
        touch_x || touch_y
    }
}
/// Whether every rectangle belongs to a single edge-connected component.
pub fn are_contiguous(rects: &[Rect]) -> bool {
    if rects.len() <= 1 {
        return true;
    }
    let mut visited = vec![false; rects.len()];
    let mut queue = std::collections::VecDeque::new();
    visited[0] = true;
    queue.push_back(0);
    let mut seen = 1;
    while let Some(i) = queue.pop_front() {
        for j in 0..rects.len() {
            if !visited[j] && rects[i].touches(rects[j]) {
                visited[j] = true;
                seen += 1;
                queue.push_back(j);
            }
        }
    }
    seen == rects.len()
}
/// Validate a proposed desktop arrangement against the current active displays.
/// Enforces:
/// - Every active display is accounted for with valid coordinates within bounds
/// - Exactly one primary display, positioned at `(0, 0)`
/// - Zero overlapping display interiors
/// - Contiguous (edge-connected) layout so Windows CCD accepts it cleanly
pub fn validate_arrangement(current: &[Node], proposed: &[ProposedPosition]) -> Result<Vec<Node>> {
    let active: Vec<&Node> = current.iter().filter(|n| n.active).collect();
    if active.is_empty() {
        bail!("no active displays to arrange");
    }
    if proposed.is_empty() || proposed.len() > 256 {
        bail!("invalid display arrangement count");
    }
    let mut seen_ids = BTreeSet::new();
    let mut by_id = BTreeMap::new();
    for item in proposed {
        if item.device_id.trim().is_empty() {
            bail!("display arrangement item is missing device_id");
        }
        if !seen_ids.insert(item.device_id.as_str()) {
            bail!("duplicate display in arrangement: {}", item.device_id);
        }
        if item.x.unsigned_abs() > 1_000_000 || item.y.unsigned_abs() > 1_000_000 {
            bail!("display position exceeds the limit");
        }
        by_id.insert(item.device_id.as_str(), item);
    }
    if by_id.len() != active.len() {
        bail!(
            "arrangement must include every active display ({} expected, {} provided)",
            active.len(),
            by_id.len()
        );
    }
    // Clone groups in the current layout: active displays sharing one
    // position and size today. Windows reports each clone target as its own
    // node on the source rectangle, so a kept clone group legitimately
    // overlaps itself and must be validated once, as one rectangle.
    let clone_groups: Vec<Vec<String>> = {
        let mut by_rect: BTreeMap<(i32, i32, u32, u32), Vec<String>> = BTreeMap::new();
        for node in &active {
            by_rect
                .entry((
                    node.desired_position.x,
                    node.desired_position.y,
                    node.mode.width,
                    node.mode.height,
                ))
                .or_default()
                .push(node.device_id.clone());
        }
        by_rect
            .into_values()
            .filter(|group| group.len() > 1)
            .collect()
    };
    let same_clone_group = |a: &str, b: &str| {
        clone_groups
            .iter()
            .any(|group| group.iter().any(|id| id == a) && group.iter().any(|id| id == b))
    };
    for item in proposed {
        if let Some(target) = &item.clone_of {
            if target == &item.device_id || !same_clone_group(&item.device_id, target) {
                bail!(
                    "display {} cannot keep a clone group with {}; they are not cloned today",
                    item.device_id,
                    target
                );
            }
            let Some(other) = by_id.get(target.as_str()) else {
                bail!("arrangement is missing cloned display {target}");
            };
            if (other.x, other.y) != (item.x, item.y) {
                bail!(
                    "cloned displays {} and {} must share one proposed position",
                    item.device_id,
                    target
                );
            }
        }
    }
    let mut updated = Vec::with_capacity(active.len());
    let mut explicit_primaries = 0usize;
    for node in &active {
        let Some(item) = by_id.get(node.device_id.as_str()) else {
            bail!("arrangement is missing active display {}", node.device_id);
        };
        if node.mode.width == 0 || node.mode.height == 0 {
            bail!("display {} has no reported resolution", node.device_id);
        }
        let mut next = (*node).clone();
        next.desired_position = Position {
            x: item.x,
            y: item.y,
        };
        if let Some(primary) = item.primary {
            next.primary = primary;
            if primary {
                explicit_primaries += 1;
            }
        }
        updated.push(next);
    }
    let any_explicit_primary = proposed.iter().any(|p| p.primary.is_some());
    if explicit_primaries > 1 {
        bail!("only one display may be primary");
    }
    if any_explicit_primary && explicit_primaries == 1 {
        for node in &mut updated {
            let explicit = by_id
                .get(node.device_id.as_str())
                .and_then(|item| item.primary)
                .unwrap_or(false);
            node.primary = explicit;
        }
    }
    let primary_count = updated.iter().filter(|n| n.primary).count();
    if primary_count != 1 {
        bail!("arrangement must designate exactly one primary display");
    }
    let primary = updated.iter().find(|n| n.primary).unwrap();
    if primary.desired_position != (Position { x: 0, y: 0 }) {
        bail!("primary display must be positioned at (0, 0)");
    }
    let rects: Vec<Rect> = updated.iter().map(Rect::from_node).collect();
    // A kept clone group shares its rectangle by design; every other pair
    // must not overlap, so a new overlap is still rejected.
    let kept_clone = |a: &Node, b: &Node| {
        a.desired_position == b.desired_position && same_clone_group(&a.device_id, &b.device_id)
    };
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            if rects[i].overlaps(rects[j]) && !kept_clone(&updated[i], &updated[j]) {
                bail!(
                    "displays {} and {} overlap",
                    updated[i].device_id,
                    updated[j].device_id
                );
            }
        }
    }
    // Contiguity is judged on group rectangles (a clone group counts once),
    // and only when today's layout is contiguous: gaps Windows already has
    // are grandfathered instead of making every arrangement unapplyable,
    // while a layout that starts contiguous may not gain a gap.
    let group_rects = |nodes: &[Node]| -> Vec<Rect> {
        let mut seen_groups: Vec<usize> = Vec::new();
        let mut grouped = Vec::new();
        for node in nodes {
            if let Some(group) = clone_groups
                .iter()
                .position(|group| group.iter().any(|id| id == &node.device_id))
            {
                if seen_groups.contains(&group) {
                    continue;
                }
                seen_groups.push(group);
            }
            grouped.push(Rect::from_node(node));
        }
        grouped
    };
    let current_nodes: Vec<Node> = active.iter().map(|node| (*node).clone()).collect();
    if are_contiguous(&group_rects(&current_nodes)) && !are_contiguous(&group_rects(&updated)) {
        bail!("displays must touch along an edge with no gaps between groups");
    }
    Ok(updated)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    pub active: bool,
    pub primary: bool,
    pub desired_position: Position,
    pub mode: Mode,
    pub device_id: String,
}
impl Layout {
    pub fn validate(&self, clients: &[String], physical: &[String]) -> Result<()> {
        if self.version != 1 || self.placements.len() > 256 {
            bail!("unsupported display layout version or size");
        }
        let mut primary = 0;
        for (id, p) in &self.placements {
            if !clients.contains(id)
                || p.gap_px > 16384
                || p.offset_px
                    .is_some_and(|off| off.unsigned_abs() > 1_000_000)
                || p.anchor_id.is_empty()
            {
                bail!("invalid display placement");
            }
            let known = if p.anchor_kind == Kind::Client {
                clients
            } else {
                physical
            };
            if !known.contains(&p.anchor_id) || id == &p.anchor_id {
                bail!("unknown or self-referencing display anchor");
            }
            if p.primary {
                primary += 1;
            }
            let mut visited = BTreeSet::new();
            let mut current = id;
            while let Some(p) = self
                .placements
                .get(current)
                .filter(|p| p.anchor_kind == Kind::Client)
            {
                if !visited.insert(current.clone()) {
                    bail!("display anchor cycle");
                }
                current = &p.anchor_id;
            }
        }
        if primary > 1 {
            bail!("only one client display may be primary");
        }
        Ok(())
    }
    pub fn compose(&self, nodes: &[Node]) -> Result<Vec<Node>> {
        if nodes.len() > 256 {
            bail!("too many display nodes");
        }
        let all: BTreeMap<_, _> = nodes
            .iter()
            .filter(|n| n.active)
            .map(|n| (n.id.clone(), n.clone()))
            .collect();
        let mut placed: BTreeMap<_, _> = all
            .iter()
            .filter(|(_, n)| n.kind == Kind::Physical)
            .map(|(id, n)| (id.clone(), n.clone()))
            .collect();
        let mut visiting = BTreeSet::new();
        for (id, node) in &all {
            if node.kind == Kind::Client {
                self.place(id, &all, &mut placed, &mut visiting)?;
            }
        }
        let primary = placed
            .values()
            .find(|n| {
                n.kind == Kind::Client && self.placements.get(&n.id).is_some_and(|p| p.primary)
            })
            .or_else(|| placed.values().find(|n| n.primary))
            .or_else(|| placed.values().next())
            .map(|n| (n.id.clone(), n.desired_position));
        if let Some((id, origin)) = primary {
            for node in placed.values_mut() {
                node.primary = node.id == id;
                node.desired_position = checked(
                    i64::from(node.desired_position.x) - i64::from(origin.x),
                    i64::from(node.desired_position.y) - i64::from(origin.y),
                )?;
            }
        }
        Ok(placed.into_values().collect())
    }
    fn place(
        &self,
        id: &str,
        all: &BTreeMap<String, Node>,
        placed: &mut BTreeMap<String, Node>,
        visiting: &mut BTreeSet<String>,
    ) -> Result<()> {
        if placed.contains_key(id) {
            return Ok(());
        }
        if !visiting.insert(id.into()) {
            bail!("display anchor cycle");
        }
        let mut node = all
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("unknown display node"))?
            .clone();
        let p = self.placements.get(id);
        if let Some(p) = p
            && all.contains_key(&p.anchor_id)
        {
            self.place(&p.anchor_id, all, placed, visiting)?;
        }
        let anchor = p.and_then(|p| placed.get(&p.anchor_id));
        node.desired_position = if let (Some(p), Some(a)) = (p, anchor) {
            let x = i64::from(a.desired_position.x);
            let y = i64::from(a.desired_position.y);
            let w = i64::from(a.mode.width);
            let h = i64::from(a.mode.height);
            let nw = i64::from(node.mode.width);
            let nh = i64::from(node.mode.height);
            let gap = i64::from(p.gap_px);
            let align = |size: i64, new: i64| match p.offset_px {
                Some(offset) => i64::from(offset),
                None => match p.alignment {
                    Alignment::Start => 0,
                    Alignment::Center => (size - new) / 2,
                    Alignment::End => size - new,
                },
            };
            match p.edge {
                Edge::Left => checked(x - nw - gap, y + align(h, nh))?,
                Edge::Right => checked(x + w + gap, y + align(h, nh))?,
                Edge::Above => checked(x + align(w, nw), y - nh - gap)?,
                Edge::Below => checked(x + align(w, nw), y + h + gap)?,
            }
        } else {
            checked(
                placed
                    .values()
                    .map(|n| i64::from(n.desired_position.x) + i64::from(n.mode.width))
                    .max()
                    .unwrap_or(0),
                0,
            )?
        };
        visiting.remove(id);
        placed.insert(id.into(), node);
        Ok(())
    }

    /// Infer a [`Placement`] for active client node `client_id` from its current
    /// Windows desktop coordinates relative to the active physical monitors.
    /// Returns `None` if `client_id` is inactive or no active physical monitor is present.
    pub fn infer_placement(nodes: &[Node], client_id: &str) -> Option<Placement> {
        let target = nodes
            .iter()
            .find(|n| n.active && n.kind == Kind::Client && n.id == client_id)?;
        let physical: Vec<&Node> = nodes
            .iter()
            .filter(|n| n.active && n.kind == Kind::Physical)
            .collect();
        if physical.is_empty() {
            return None;
        }
        let tx = i64::from(target.desired_position.x);
        let ty = i64::from(target.desired_position.y);
        let tw = i64::from(target.mode.width);
        let th = i64::from(target.mode.height);

        let mut best: Option<(i64, i64, Placement)> = None;
        for anchor in physical {
            let ax = i64::from(anchor.desired_position.x);
            let ay = i64::from(anchor.desired_position.y);
            let aw = i64::from(anchor.mode.width);
            let ah = i64::from(anchor.mode.height);

            // Candidate edges where `target` lies outside `anchor` along that axis.
            let candidates = [
                (
                    Edge::Below,
                    ty - (ay + ah),
                    tx - ax,
                    (tx + tw).min(ax + aw) - tx.max(ax),
                    aw,
                    tw,
                ),
                (
                    Edge::Above,
                    ay - (ty + th),
                    tx - ax,
                    (tx + tw).min(ax + aw) - tx.max(ax),
                    aw,
                    tw,
                ),
                (
                    Edge::Right,
                    tx - (ax + aw),
                    ty - ay,
                    (ty + th).min(ay + ah) - ty.max(ay),
                    ah,
                    th,
                ),
                (
                    Edge::Left,
                    ax - (tx + tw),
                    ty - ay,
                    (ty + th).min(ay + ah) - ty.max(ay),
                    ah,
                    th,
                ),
            ];
            for (edge, gap, offset, overlap, anchor_span, target_span) in candidates {
                if !(0..=16384).contains(&gap) || offset.abs() > 1_000_000 {
                    continue;
                }
                let alignment = if offset == 0 {
                    Alignment::Start
                } else if offset == (anchor_span - target_span) / 2 {
                    Alignment::Center
                } else if offset == anchor_span - target_span {
                    Alignment::End
                } else {
                    Alignment::Start
                };
                let placement = Placement {
                    anchor_kind: Kind::Physical,
                    anchor_id: anchor.id.clone(),
                    edge,
                    alignment,
                    gap_px: gap as u32,
                    primary: target.primary,
                    offset_px: Some(offset as i32),
                };
                // Prefer smallest gap, then largest shared-edge overlap.
                let score = (gap, -overlap);
                if best.as_ref().is_none_or(|b| score < (b.0, b.1)) {
                    best = Some((score.0, score.1, placement));
                }
            }
        }
        best.map(|(_, _, p)| p)
    }
}
fn checked(x: i64, y: i64) -> Result<Position> {
    if x.abs() > 1_000_000 || y.abs() > 1_000_000 {
        bail!("display position exceeds the limit");
    }
    Ok(Position {
        x: x as i32,
        y: y as i32,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn node(id: &str, kind: Kind, w: u32, h: u32) -> Node {
        Node {
            id: id.into(),
            label: id.into(),
            kind,
            active: true,
            primary: kind == Kind::Physical,
            desired_position: Position { x: 0, y: 0 },
            mode: Mode {
                width: w,
                height: h,
                refresh_hz: 60.,
            },
            device_id: id.into(),
        }
    }
    fn p(anchor: &str, kind: Kind, edge: Edge) -> Placement {
        Placement {
            anchor_id: anchor.into(),
            anchor_kind: kind,
            edge,
            alignment: Alignment::Center,
            gap_px: 0,
            primary: false,
            offset_px: None,
        }
    }
    #[test]
    fn infer_placement_round_trips_ipad_underneath_primary_display_at_exact_offset() {
        let m1 = Node {
            id: "mon1".into(),
            label: "Display 1".into(),
            kind: Kind::Physical,
            active: true,
            primary: true,
            desired_position: Position { x: 0, y: 0 },
            mode: Mode {
                width: 2560,
                height: 1440,
                refresh_hz: 144.0,
            },
            device_id: "mon1".into(),
        };
        let m2 = Node {
            id: "mon2".into(),
            label: "Display 2".into(),
            kind: Kind::Physical,
            active: true,
            primary: false,
            desired_position: Position { x: 2560, y: 0 },
            mode: Mode {
                width: 2560,
                height: 1440,
                refresh_hz: 144.0,
            },
            device_id: "mon2".into(),
        };
        let ipad = Node {
            id: "ipad".into(),
            label: "iPad".into(),
            kind: Kind::Client,
            active: true,
            primary: false,
            desired_position: Position { x: 320, y: 1440 },
            mode: Mode {
                width: 1920,
                height: 1440,
                refresh_hz: 120.0,
            },
            device_id: "ipad".into(),
        };
        let inferred = Layout::infer_placement(&[m1.clone(), m2.clone(), ipad.clone()], "ipad")
            .expect("should infer placement below monitor 1");
        assert_eq!(inferred.anchor_id, "mon1");
        assert_eq!(inferred.edge, Edge::Below);
        assert_eq!(inferred.gap_px, 0);
        assert_eq!(inferred.offset_px, Some(320));
        assert!(!inferred.primary);

        let mut layout = Layout::default();
        layout.placements.insert("ipad".into(), inferred);
        layout
            .validate(&["ipad".into()], &["mon1".into(), "mon2".into()])
            .unwrap();
        // Even if Windows starts iPad off to the far right (5120, 0), compose restores (320, 1440).
        let mut ipad_reset = ipad;
        ipad_reset.desired_position = Position { x: 5120, y: 0 };
        let composed = layout.compose(&[m1, m2, ipad_reset]).unwrap();
        let placed_ipad = composed.iter().find(|n| n.id == "ipad").unwrap();
        assert_eq!(placed_ipad.desired_position, Position { x: 320, y: 1440 });

        // Exclusive (no active physical monitors): infer_placement returns None so it never clobbers.
        let mut solo_ipad = placed_ipad.clone();
        solo_ipad.desired_position = Position { x: 0, y: 0 };
        assert!(Layout::infer_placement(&[solo_ipad], "ipad").is_none());
    }
    #[test]
    fn dependencies_and_primary_origin_preserve_relative_geometry() {
        let mut layout = Layout::default();
        layout
            .placements
            .insert("a".into(), p("physical", Kind::Physical, Edge::Left));
        layout
            .placements
            .insert("b".into(), p("a", Kind::Client, Edge::Below));
        layout.placements.get_mut("b").unwrap().primary = true;
        layout
            .validate(&["a".into(), "b".into()], &["physical".into()])
            .unwrap();
        let nodes = layout
            .compose(&[
                node("physical", Kind::Physical, 1920, 1080),
                node("a", Kind::Client, 1280, 720),
                node("b", Kind::Client, 640, 480),
            ])
            .unwrap();
        let b = nodes.iter().find(|n| n.id == "b").unwrap();
        assert!(b.primary);
        assert_eq!(b.desired_position, Position { x: 0, y: 0 });
        let a = nodes.iter().find(|n| n.id == "a").unwrap();
        assert_eq!(a.desired_position, Position { x: -320, y: -720 });
        let physical = nodes.iter().find(|n| n.id == "physical").unwrap();
        assert_eq!(physical.desired_position, Position { x: 960, y: -900 });
        layout.placements.get_mut("a").unwrap().anchor_id = "b".into();
        layout.placements.get_mut("a").unwrap().anchor_kind = Kind::Client;
        assert!(
            layout
                .validate(&["a".into(), "b".into()], &["physical".into()])
                .is_err()
        );
        assert!(
            layout
                .compose(&[node("a", Kind::Client, 1, 1), node("b", Kind::Client, 1, 1)])
                .is_err()
        );
    }

    #[test]
    fn validate_arrangement_checks_primary_overlap_and_contiguity() {
        let mut m1 = node("mon1", Kind::Physical, 2560, 1440);
        m1.primary = true;
        let mut m2 = node("mon2", Kind::Physical, 1920, 1080);
        m2.primary = false;
        m2.desired_position = Position { x: 2560, y: 0 };
        let mut m3 = node("vdd1", Kind::Client, 1920, 1200);
        m3.primary = false;
        m3.desired_position = Position { x: 0, y: 1440 };

        // Valid contiguous 3-display layout with mon1 primary at (0,0)
        let valid = validate_arrangement(
            &[m1.clone(), m2.clone(), m3.clone()],
            &[
                ProposedPosition {
                    device_id: "mon1".into(),
                    x: 0,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "mon2".into(),
                    x: -1920,
                    y: 180,
                    primary: Some(false),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "vdd1".into(),
                    x: 320,
                    y: 1440,
                    primary: Some(false),
                    clone_of: None,
                },
            ],
        )
        .expect("contiguous non-overlapping layout must pass");
        assert_eq!(
            valid
                .iter()
                .find(|n| n.device_id == "mon2")
                .unwrap()
                .desired_position,
            Position { x: -1920, y: 180 }
        );

        // Switching primary to mon2 at (0,0) works
        let swapped = validate_arrangement(
            &[m1.clone(), m2.clone()],
            &[
                ProposedPosition {
                    device_id: "mon2".into(),
                    x: 0,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "mon1".into(),
                    x: 1920,
                    y: 0,
                    primary: Some(false),
                    clone_of: None,
                },
            ],
        )
        .expect("swapped primary at (0,0) must pass");
        assert!(
            swapped
                .iter()
                .find(|n| n.device_id == "mon2")
                .unwrap()
                .primary
        );
        assert!(
            !swapped
                .iter()
                .find(|n| n.device_id == "mon1")
                .unwrap()
                .primary
        );

        // Primary not at (0,0) fails
        let err = validate_arrangement(
            &[m1.clone(), m2.clone()],
            &[
                ProposedPosition {
                    device_id: "mon1".into(),
                    x: 100,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "mon2".into(),
                    x: 2660,
                    y: 0,
                    primary: Some(false),
                    clone_of: None,
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("(0, 0)"));

        // Overlapping displays fail
        let err = validate_arrangement(
            &[m1.clone(), m2.clone()],
            &[
                ProposedPosition {
                    device_id: "mon1".into(),
                    x: 0,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "mon2".into(),
                    x: 2559,
                    y: 0,
                    primary: Some(false),
                    clone_of: None,
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("overlap"));

        // Corner-touching only (zero shared edge) or detached gap fails contiguity
        let err = validate_arrangement(
            &[m1.clone(), m2.clone()],
            &[
                ProposedPosition {
                    device_id: "mon1".into(),
                    x: 0,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "mon2".into(),
                    x: 2560,
                    y: 1440,
                    primary: Some(false),
                    clone_of: None,
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("touch along an edge"));

        // Detached gap fails contiguity
        let err = validate_arrangement(
            &[m1.clone(), m2.clone()],
            &[
                ProposedPosition {
                    device_id: "mon1".into(),
                    x: 0,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "mon2".into(),
                    x: 2600,
                    y: 0,
                    primary: Some(false),
                    clone_of: None,
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("touch along an edge"));

        // Missing display fails
        assert!(
            validate_arrangement(
                &[m1.clone(), m2.clone()],
                &[ProposedPosition {
                    device_id: "mon1".into(),
                    x: 0,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                }]
            )
            .is_err()
        );

        // Two primaries fail
        assert!(
            validate_arrangement(
                &[m1, m2],
                &[
                    ProposedPosition {
                        device_id: "mon1".into(),
                        x: 0,
                        y: 0,
                        primary: Some(true),
                        clone_of: None,
                    },
                    ProposedPosition {
                        device_id: "mon2".into(),
                        x: 2560,
                        y: 0,
                        primary: Some(true),
                        clone_of: None,
                    },
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn a_kept_clone_group_validates_once_and_preexisting_gaps_are_grandfathered() {
        // mon1 and its clone share today's rectangle; mon2 sits beside them.
        let mut m1 = node("mon1", Kind::Physical, 1920, 1080);
        m1.primary = true;
        let mut clone = node("montwin", Kind::Physical, 1920, 1080);
        clone.primary = false;
        let mut m2 = node("mon2", Kind::Physical, 1920, 1080);
        m2.primary = false;
        m2.desired_position = Position { x: 1920, y: 0 };
        let proposed = |clone_of: Option<&str>| {
            vec![
                ProposedPosition {
                    device_id: "mon1".into(),
                    x: 0,
                    y: 0,
                    primary: Some(true),
                    clone_of: None,
                },
                ProposedPosition {
                    device_id: "montwin".into(),
                    x: 0,
                    y: 0,
                    primary: Some(false),
                    clone_of: clone_of.map(str::to_owned),
                },
                ProposedPosition {
                    device_id: "mon2".into(),
                    x: 1920,
                    y: 0,
                    primary: Some(false),
                    clone_of: None,
                },
            ]
        };
        // A kept clone group is accepted, expressed or inferred from today.
        assert!(
            validate_arrangement(
                &[m1.clone(), clone.clone(), m2.clone()],
                &proposed(Some("mon1")),
            )
            .is_ok()
        );
        assert!(
            validate_arrangement(&[m1.clone(), clone.clone(), m2.clone()], &proposed(None),)
                .is_ok()
        );
        // Splitting the named clone to another position is not a kept group.
        let mut split = proposed(Some("mon1"));
        split[1].x = 3840;
        let err =
            validate_arrangement(&[m1.clone(), clone.clone(), m2.clone()], &split).unwrap_err();
        assert!(
            err.to_string().contains("share one proposed position"),
            "{err}"
        );
        // A display that is not cloned today cannot claim a clone group.
        let mut bogus = proposed(None);
        bogus[2].clone_of = Some("mon1".into());
        assert!(validate_arrangement(&[m1.clone(), clone.clone(), m2.clone()], &bogus).is_err());

        // Today's layout already has a gap: the same gap stays acceptable,
        // while a layout that starts contiguous may not gain one (covered by
        // validate_arrangement_checks_primary_overlap_and_contiguity).
        m2.desired_position = Position { x: 5000, y: 0 };
        let mut gapped = proposed(None);
        gapped[2].x = 5000;
        assert!(validate_arrangement(&[m1, clone, m2], &gapped).is_ok());
    }
}
