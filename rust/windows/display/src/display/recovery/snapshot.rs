//! Display topology snapshot capture, serialization, and restoration.

use super::super::*;

#[derive(Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub version: u32,
    pub nodes: Vec<butterpollo_media_policy::topology::Node>,
    pub hdr: std::collections::BTreeMap<String, bool>,
    #[serde(default)]
    pub clone_groups: Vec<Vec<String>>,
    #[serde(default)]
    pub scale: std::collections::BTreeMap<String, u32>,
    #[serde(default)]
    pub rotation: std::collections::BTreeMap<String, u32>,
    #[serde(default)]
    pub sources: std::collections::BTreeMap<String, u32>,
}
impl Snapshot {
    pub fn read(path: &std::path::Path) -> Result<Self> {
        if std::fs::metadata(path)?.len() > 4 * 1024 * 1024 {
            bail!("display snapshot exceeds its limit");
        }
        let value = serde_json::from_slice(&std::fs::read(path)?)?;
        let mut snapshot = Self::decode(&value)?;
        let available = Topology::query_all()?.basic_monitors();
        let normalized = |id: &str| {
            available
                .iter()
                .find(|m| m.matches(id))
                .map_or_else(|| id.to_owned(), |m| m.device_id.clone())
        };
        for node in &mut snapshot.nodes {
            node.id = normalized(&node.id);
            node.device_id = normalized(&node.device_id);
        }
        snapshot.hdr = snapshot
            .hdr
            .into_iter()
            .map(|(id, v)| (normalized(&id), v))
            .collect();
        snapshot.scale = snapshot
            .scale
            .into_iter()
            .map(|(id, v)| (normalized(&id), v))
            .collect();
        snapshot.rotation = snapshot
            .rotation
            .into_iter()
            .map(|(id, v)| (normalized(&id), v))
            .collect();
        snapshot.sources = snapshot
            .sources
            .into_iter()
            .map(|(id, v)| (normalized(&id), v))
            .collect();
        snapshot.clone_groups = snapshot
            .clone_groups
            .iter()
            .map(|group| group.iter().map(|id| normalized(id)).collect())
            .collect();
        Ok(snapshot)
    }
    pub fn decode(value: &serde_json::Value) -> Result<Self> {
        if value.get("version").is_some() {
            let snapshot: Self = serde_json::from_value(value.clone())?;
            if snapshot.version != 1
                || snapshot.nodes.is_empty()
                || snapshot.nodes.len() > 64
                || snapshot.nodes.iter().any(|node| {
                    node.mode.width == 0
                        || node.mode.height == 0
                        || !node.mode.refresh_hz.is_finite()
                        || !(1.0..=1000.0).contains(&node.mode.refresh_hz)
                })
            {
                bail!("invalid Rust display snapshot");
            }
            return Ok(snapshot);
        }
        use butterpollo_media_policy::topology::{Kind, Mode, Node, Position};
        let groups: Vec<Vec<String>> = serde_json::from_value(
            value
                .get("topology")
                .cloned()
                .context("saved display topology is missing")?,
        )?;
        let modes = value["modes"]
            .as_object()
            .context("saved display modes are missing")?;
        if groups.len() > 64 || modes.len() > 64 {
            bail!("saved display count exceeds its limit");
        }
        let active: std::collections::BTreeSet<_> = groups.iter().flatten().collect();
        let mut snapshot = Self {
            version: 1,
            nodes: vec![],
            hdr: Default::default(),
            clone_groups: groups.iter().filter(|g| g.len() > 1).cloned().collect(),
            scale: Default::default(),
            rotation: Default::default(),
            sources: Default::default(),
        };
        for (id, mode) in modes {
            let number = |key| mode[key].as_u64().context("invalid saved display mode");
            let (width, height, num, den) = (
                u32::try_from(number("w")?)?,
                u32::try_from(number("h")?)?,
                number("num")?,
                number("den")?,
            );
            if width == 0 || height == 0 || width > 16384 || height > 16384 || den == 0 || num == 0
            {
                bail!("invalid saved display mode");
            }
            let x = i32::try_from(value["origins"][id]["x"].as_i64().unwrap_or(0))?;
            let y = i32::try_from(value["origins"][id]["y"].as_i64().unwrap_or(0))?;
            snapshot.nodes.push(Node {
                id: id.clone(),
                device_id: id.clone(),
                label: id.clone(),
                kind: Kind::Physical,
                active: active.contains(id),
                primary: value["primary"].as_str() == Some(id),
                desired_position: Position { x, y },
                mode: Mode {
                    width,
                    height,
                    refresh_hz: num as f64 / den as f64,
                },
            });
            if let Some(enabled) = match value["hdr"][id].as_str() {
                Some("on") => Some(true),
                Some("off") => Some(false),
                _ => value["hdr"][id].as_bool(),
            } {
                snapshot.hdr.insert(id.clone(), enabled);
            }
            if let Some(degrees) = value["layouts"][id]["rotation"].as_u64()
                && matches!(degrees, 0 | 90 | 180 | 270)
            {
                snapshot
                    .rotation
                    .insert(id.clone(), degrees as u32 / 90 + 1);
            }
        }
        if snapshot.nodes.is_empty() {
            bail!("saved display snapshot is empty");
        }
        Ok(snapshot)
    }
    pub fn capture() -> Result<Self> {
        let topology = Topology::query()?;
        // One listing for every part: each costs a DXGI enumeration and the colour queries.
        let monitors = topology.monitors();
        Ok(Self {
            version: 1,
            nodes: topology.nodes_of(monitors.clone())?,
            hdr: monitors
                .iter()
                .map(|m| (m.device_id.clone(), m.hdr_enabled))
                .collect(),
            rotation: topology.rotations_of(&monitors),
            sources: monitors
                .iter()
                .map(|m| (m.device_id.clone(), m.source))
                .collect(),
            clone_groups: Topology::clone_groups_of(&monitors),
            scale: monitors
                .iter()
                .filter_map(|m| {
                    dpi_scale(m)
                        .ok()
                        .map(|percent| (m.device_id.clone(), percent))
                })
                .collect(),
        })
    }
    pub fn restore(&self) -> Result<()> {
        self.restore_excluding(&[])
    }
    /// Whether every display this layout turns on is connected now.
    pub fn displays_connected(&self) -> bool {
        let Ok(available) = Topology::query_all().map(|t| t.available_basic_monitors()) else {
            return false;
        };
        self.displays_present(&available)
    }
    pub(super) fn displays_present(&self, available: &[Monitor]) -> bool {
        let mut active = self.nodes.iter().filter(|n| n.active).peekable();
        active.peek().is_some()
            && active.all(|n| available.iter().any(|m| m.device_id == n.device_id))
    }
    /// The displays a restore turns on: the saved active ones still
    /// connected, and the excluded ones active now.
    pub(super) fn active_ids(
        &self,
        current: &[Monitor],
        available: &[Monitor],
        excluded: &[String],
    ) -> Vec<String> {
        let preserve = |id: &str| excluded.iter().any(|e| id.eq_ignore_ascii_case(e));
        let mut ids = self
            .nodes
            .iter()
            .filter(|n| {
                n.active
                    && !preserve(&n.device_id)
                    && available.iter().any(|m| m.device_id == n.device_id)
            })
            .map(|n| n.device_id.clone())
            .collect::<Vec<_>>();
        ids.extend(
            current
                .iter()
                .filter(|m| preserve(&m.device_id))
                .map(|m| m.device_id.clone()),
        );
        ids
    }
    pub fn restore_excluding(&self, excluded: &[String]) -> Result<()> {
        if self.version != 1 {
            bail!("unsupported Rust display snapshot version");
        }
        let current = Topology::query()?;
        let available = Topology::query_all()?.available_basic_monitors();
        let preserve = |id: &str| excluded.iter().any(|e| id.eq_ignore_ascii_case(e));
        let current_basic = current.basic_monitors();
        let ids = self.active_ids(&current_basic, &available, excluded);
        if ids.is_empty() {
            // A headless host whose only display was the virtual one, now
            // gone: there is nothing left to turn on, so retrying cannot help.
            tracing::warn!("no display of the saved layout is connected; nothing to restore");
            return Ok(());
        }
        let primary = self
            .nodes
            .iter()
            .find(|n| {
                n.active && n.primary && !preserve(&n.device_id) && ids.contains(&n.device_id)
            })
            .map(|n| n.device_id.as_str());
        Topology::set_active_preferred(&ids, &self.sources, &self.rotation, primary)
            .context("cannot activate the saved displays")?;
        // A display that cannot take back its old setting must not leave the
        // rest of the layout unrestored; report every such failure at the end.
        let mut failures = Vec::new();
        if let Err(error) = Topology::query().and_then(|mut t| {
            t.set_rotations(
                &self
                    .rotation
                    .iter()
                    .filter(|(id, _)| !preserve(id))
                    .map(|(id, r)| (id.clone(), *r))
                    .collect(),
            )
        }) {
            failures.push(format!("rotation: {error:#}"));
        }
        let monitors = monitors()?;
        let mut mode_failures = std::collections::BTreeSet::new();
        for n in &self.nodes {
            if preserve(&n.device_id) {
                continue;
            }
            let Some(m) = monitors.iter().find(|m| m.device_id == n.device_id) else {
                continue;
            };
            // Issue #129: apps open before an exclusive stream came back oversized.
            // Read the scale Windows gave the display as it came back on, and again
            // after its mode, so a log shows whether the scale moved on the way back.
            let saved_scale = self.scale.get(&n.device_id).copied();
            let switched_on = saved_scale.map(|_| dpi_scale(m).ok());
            let mut step = |what: &str, result: Result<()>| -> bool {
                if let Err(error) = result {
                    failures.push(format!(
                        "{} ({}) {what}: {error:#}",
                        n.label, m.display_name
                    ));
                    true
                } else {
                    false
                }
            };
            if step(
                &format!(
                    "mode {}x{}@{:.3}",
                    n.mode.width, n.mode.height, n.mode.refresh_hz
                ),
                Topology::set_mode_rate_exact(
                    &m.display_name,
                    n.mode.width,
                    n.mode.height,
                    butterpollo_media_policy::framegen::Rate(
                        (n.mode.refresh_hz * 1000.0).round() as u32
                    ),
                ),
            ) {
                mode_failures.insert(n.device_id.clone());
            }
            if let Some(enabled) = self.hdr.get(&n.device_id) {
                step(&format!("HDR {enabled}"), set_hdr(m, *enabled));
            }
            if let Some(percent) = saved_scale {
                let after_mode = dpi_scale(m).ok();
                if scale_moved(percent, switched_on.flatten(), after_mode) {
                    tracing::info!(
                        display = %n.label,
                        output = %m.display_name,
                        saved = percent,
                        switched_on = ?switched_on.flatten(),
                        after_mode = ?after_mode,
                        "a display came back at another Windows scale; putting the saved one back"
                    );
                }
                step(&format!("scale {percent}%"), set_dpi_scale(m, percent));
            }
        }
        // set_active gave every display its own desktop source. Join clone
        // groups first: placing their members separately would put two
        // desktops at the same origin.
        let clone_groups: Vec<_> = self
            .clone_groups
            .iter()
            .filter(|group| group.iter().all(|id| !preserve(id)))
            .cloned()
            .collect();
        if !clone_groups.is_empty() {
            let mut topology = Topology::query()?;
            topology
                .restore_clone_groups(&clone_groups)
                .context("cannot restore the cloned displays")?;
        }
        // Shift surviving node coordinates to `(0, 0)` when a saved origin monitor
        // is disconnected so Windows accepts the layout, accounting for live
        // preserved displays so they never collide at `(0, 0)` or overlap.
        let mut present: Vec<String> = ids.clone();
        for m in &current_basic {
            if preserve(&m.device_id)
                && !present
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(&m.device_id))
            {
                present.push(m.device_id.clone());
            }
        }
        let mut topology = Topology::query()?;
        let preserved_live = if excluded.is_empty() {
            Vec::new()
        } else {
            let preserved_monitors: Vec<_> = topology
                .basic_monitors()
                .into_iter()
                .filter(|m| preserve(&m.device_id))
                .collect();
            if preserved_monitors.is_empty() {
                Vec::new()
            } else {
                topology.nodes_of_monitors(&preserved_monitors)?
            }
        };
        let adjusted = adjust_positions_for_restore(self, &present, &preserved_live, preserve);
        let preserved_positions: std::collections::BTreeMap<String, _> = preserved_live
            .iter()
            .map(|p| (p.device_id.to_ascii_lowercase(), p.desired_position))
            .collect();
        topology
            .set_positions(
                &adjusted
                    .nodes
                    .iter()
                    .filter(|n| {
                        !preserve(&n.device_id)
                            || preserved_positions
                                .get(&n.device_id.to_ascii_lowercase())
                                .is_some_and(|orig| *orig != n.desired_position)
                    })
                    .map(|n| (n.device_id.clone(), n.desired_position))
                    .collect(),
            )
            .context("cannot restore the display positions")?;
        // Moving displays can renegotiate a display's timing (a TV at 120 Hz
        // came back at 60 Hz), so check every rate again. A clone member's
        // GDI name changed when it joined its group; find it by device.
        for n in self.nodes.iter().filter(|n| !preserve(&n.device_id)) {
            let Some(m) = monitors.iter().find(|m| m.device_id == n.device_id) else {
                continue;
            };
            if mode_failures.contains(&n.device_id) {
                continue;
            }
            if let Err(error) = Topology::set_mode_rate_exact(
                &n.device_id,
                n.mode.width,
                n.mode.height,
                butterpollo_media_policy::framegen::Rate(
                    (n.mode.refresh_hz * 1000.0).round() as u32
                ),
            ) {
                failures.push(format!(
                    "{} ({}) mode after layout: {error:#}",
                    n.label, m.display_name
                ));
            }
        }
        // Re-commit GDI orientation (`CDS_RESET`) for rotated displays after
        // layout/mode restoration so WDDM drivers update hardware cursor
        // rotation and hit-test bounds even when dimensions and rate matched.
        let needs_orientation_commit = self.nodes.iter().any(|n| {
            !preserve(&n.device_id)
                && monitors.iter().any(|m| m.device_id == n.device_id)
                && self
                    .rotation
                    .get(&n.device_id)
                    .is_some_and(|r| (2..=4).contains(r))
        });
        if needs_orientation_commit {
            let current_monitors = Topology::query()
                .map(|t| t.basic_monitors())
                .unwrap_or_default();
            for n in self.nodes.iter().filter(|n| !preserve(&n.device_id)) {
                let Some(m) = monitors.iter().find(|m| m.device_id == n.device_id) else {
                    continue;
                };
                let Some(rotation) = self
                    .rotation
                    .get(&n.device_id)
                    .copied()
                    .filter(|r| (2..=4).contains(r))
                else {
                    continue;
                };
                let display_name = current_monitors
                    .iter()
                    .find(|cur| cur.device_id == n.device_id)
                    .map_or(m.display_name.as_str(), |cur| cur.display_name.as_str());
                if let Err(error) = super::modes::commit_rotated_mode(display_name, rotation) {
                    tracing::warn!(
                        display = %n.label,
                        output = %display_name,
                        rotation,
                        error = %format!("{error:#}"),
                        "GDI orientation commit after layout restore failed"
                    );
                }
            }
        }
        if !failures.is_empty() {
            bail!("{RESTORED_EXCEPT} {}", failures.join("; "));
        }
        Ok(())
    }
}

/// Whether a restored display showed a scale other than the `saved` one on its way
/// back: as it came back on, or after its mode. A scale that could not be read is
/// no evidence either way.
pub(super) fn scale_moved(saved: u32, switched_on: Option<u32>, after_mode: Option<u32>) -> bool {
    [switched_on, after_mode]
        .into_iter()
        .flatten()
        .any(|seen| seen != saved)
}

const RESTORED_EXCEPT: &str = "display layout restored except";

/// The layout went back and a display refused part of it, its saved mode or HDR say. Asked
/// again it answers the same. Any other failure, a layout change pending or a read at the
/// wrong moment, can pass on the next try.
pub(crate) fn restore_was_refused(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains(RESTORED_EXCEPT)
}

fn vertically_overlaps(
    a: &butterpollo_media_policy::topology::Node,
    b: &butterpollo_media_policy::topology::Node,
) -> bool {
    let ay0 = i64::from(a.desired_position.y);
    let ay1 = ay0 + i64::from(a.mode.height.max(1));
    let by0 = i64::from(b.desired_position.y);
    let by1 = by0 + i64::from(b.mode.height.max(1));
    ay0 < by1 && ay1 > by0
}

fn rects_overlap(
    a: &butterpollo_media_policy::topology::Node,
    b: &butterpollo_media_policy::topology::Node,
) -> bool {
    let ax0 = i64::from(a.desired_position.x);
    let ay0 = i64::from(a.desired_position.y);
    let ax1 = ax0 + i64::from(a.mode.width.max(1));
    let ay1 = ay0 + i64::from(a.mode.height.max(1));
    let bx0 = i64::from(b.desired_position.x);
    let by0 = i64::from(b.desired_position.y);
    let bx1 = bx0 + i64::from(b.mode.width.max(1));
    let by1 = by0 + i64::from(b.mode.height.max(1));
    ax0 < bx1 && ax1 > bx0 && ay0 < by1 && ay1 > by0
}

fn normalized_present(
    nodes: &[butterpollo_media_policy::topology::Node],
    present: &[String],
) -> Vec<String> {
    nodes
        .iter()
        .filter(|n| {
            present
                .iter()
                .any(|id| id.eq_ignore_ascii_case(&n.device_id))
        })
        .map(|n| n.device_id.clone())
        .collect()
}

fn adjust_positions_for_restore(
    snapshot: &Snapshot,
    present: &[String],
    preserved_live: &[butterpollo_media_policy::topology::Node],
    preserve: impl Fn(&str) -> bool,
) -> Snapshot {
    let preserved_at_origin = preserved_live
        .iter()
        .any(|p| p.active && (p.desired_position.x, p.desired_position.y) == (0, 0));
    if preserved_at_origin {
        let mut with_preserved = snapshot.clone();
        let mut present = present.to_vec();
        for live in preserved_live {
            if !present
                .iter()
                .any(|id| id.eq_ignore_ascii_case(&live.device_id))
            {
                present.push(live.device_id.clone());
            }
            if let Some(existing) = with_preserved
                .nodes
                .iter_mut()
                .find(|n| n.device_id.eq_ignore_ascii_case(&live.device_id))
            {
                existing.id = live.id.clone();
                existing.device_id = live.device_id.clone();
                existing.active = live.active;
                existing.desired_position = live.desired_position;
                existing.mode = live.mode.clone();
            } else {
                with_preserved.nodes.push(live.clone());
            }
        }
        let norm_present = normalized_present(&with_preserved.nodes, &present);
        let mut adjusted =
            crate::display_arrangement::present_layout(&with_preserved, &norm_present);
        let Some(right_edge) = preserved_live
            .iter()
            .filter(|p| {
                p.active
                    && adjusted
                        .nodes
                        .iter()
                        .any(|n| n.active && !preserve(&n.device_id) && vertically_overlaps(n, p))
            })
            .map(|p| i64::from(p.desired_position.x) + i64::from(p.mode.width.max(1)))
            .max()
        else {
            return adjusted;
        };
        let has_overlap = adjusted
            .nodes
            .iter()
            .filter(|n| n.active && !preserve(&n.device_id))
            .any(|n| {
                preserved_live
                    .iter()
                    .any(|p| p.active && rects_overlap(n, p))
            });
        if has_overlap
            && let Some(min_x) = adjusted
                .nodes
                .iter()
                .filter(|n| n.active && !preserve(&n.device_id))
                .map(|n| i64::from(n.desired_position.x))
                .min()
        {
            let shift = right_edge.saturating_sub(min_x);
            if shift > 0 {
                for node in &mut adjusted.nodes {
                    if !preserve(&node.device_id) && i64::from(node.desired_position.x) >= min_x {
                        node.desired_position.x =
                            i32::try_from(i64::from(node.desired_position.x).saturating_add(shift))
                                .unwrap_or(i32::MAX);
                    }
                }
            }
        }
        return adjusted;
    }

    // `!preserved_at_origin`: run `present_layout` over movable non-preserved displays only
    // so a preserved display elsewhere never steals `(0, 0)` from surviving monitors.
    let mut movable = snapshot.clone();
    movable.nodes.retain(|n| !preserve(&n.device_id));
    let movable_present = normalized_present(&movable.nodes, present);
    let mut adjusted = crate::display_arrangement::present_layout(&movable, &movable_present);
    if !preserved_live.iter().any(|p| p.active) {
        adjusted.nodes.extend(preserved_live.iter().cloned());
        return adjusted;
    }
    let mut preserved_nodes = preserved_live.to_vec();
    let overlap_x = adjusted
        .nodes
        .iter()
        .filter(|n| n.active)
        .filter(|n| {
            preserved_nodes
                .iter()
                .any(|p| p.active && rects_overlap(n, p))
        })
        .map(|n| i64::from(n.desired_position.x))
        .min();
    if let Some(ox) = overlap_x {
        let keeps_origin = adjusted.nodes.iter().any(|n| {
            n.active
                && (n.desired_position.x, n.desired_position.y) == (0, 0)
                && i64::from(n.desired_position.x) < ox
        });
        if keeps_origin {
            let right_edge = preserved_nodes
                .iter()
                .filter(|p| {
                    p.active
                        && adjusted.nodes.iter().any(|n| {
                            n.active
                                && i64::from(n.desired_position.x) >= ox
                                && vertically_overlaps(n, p)
                        })
                })
                .map(|p| i64::from(p.desired_position.x) + i64::from(p.mode.width.max(1)))
                .max()
                .unwrap_or(ox);
            let shift = right_edge.saturating_sub(ox);
            if shift > 0 {
                for node in &mut adjusted.nodes {
                    if i64::from(node.desired_position.x) >= ox {
                        node.desired_position.x =
                            i32::try_from(i64::from(node.desired_position.x).saturating_add(shift))
                                .unwrap_or(i32::MAX);
                    }
                }
            }
        } else {
            // Shifting `ox` right would vacate `(0, 0)` because no movable anchor sits to the
            // left of `ox`. Keep movable displays anchored at `(0, 0)` and shift overlapping
            // non-origin preserved displays past the movable layout.
            let min_preserved_overlap_x = preserved_nodes
                .iter()
                .filter(|p| {
                    p.active
                        && adjusted
                            .nodes
                            .iter()
                            .any(|n| n.active && rects_overlap(n, p))
                })
                .map(|p| i64::from(p.desired_position.x))
                .min();
            let movable_right = adjusted
                .nodes
                .iter()
                .filter(|n| n.active)
                .map(|n| i64::from(n.desired_position.x) + i64::from(n.mode.width.max(1)))
                .max();
            if let (Some(min_px), Some(m_right)) = (min_preserved_overlap_x, movable_right) {
                let shift = m_right.saturating_sub(min_px);
                if shift > 0 {
                    for p in &mut preserved_nodes {
                        if p.active && i64::from(p.desired_position.x) >= min_px {
                            p.desired_position.x = i32::try_from(
                                i64::from(p.desired_position.x).saturating_add(shift),
                            )
                            .unwrap_or(i32::MAX);
                        }
                    }
                }
            }
        }
    }
    let has_origin = adjusted
        .nodes
        .iter()
        .chain(preserved_nodes.iter())
        .any(|n| n.active && (n.desired_position.x, n.desired_position.y) == (0, 0));
    if !has_origin
        && let Some((x, y)) = adjusted
            .nodes
            .iter()
            .filter(|n| n.active)
            .map(|n| (n.desired_position.x, n.desired_position.y))
            .min()
    {
        for node in &mut adjusted.nodes {
            node.desired_position.x = node.desired_position.x.saturating_sub(x);
            node.desired_position.y = node.desired_position.y.saturating_sub(y);
        }
    }
    adjusted.nodes.extend(preserved_nodes);
    adjusted
}

#[cfg(test)]
mod w25_tests {
    use super::*;
    use butterpollo_media_policy::topology::{Kind, Mode, Node, Position};

    fn node(id: &str, x: i32, y: i32, w: u32, h: u32) -> Node {
        Node {
            id: id.into(),
            device_id: id.into(),
            label: id.into(),
            kind: Kind::Physical,
            active: true,
            primary: x == 0 && y == 0,
            desired_position: Position { x, y },
            mode: Mode {
                width: w,
                height: h,
                refresh_hz: 60.0,
            },
        }
    }

    #[test]
    fn restore_does_not_shift_surviving_display_onto_origin_held_by_preserved_virtual_display() {
        let snapshot = Snapshot {
            version: 1,
            nodes: vec![node("A", 0, 0, 1920, 1080), node("B", 1920, 0, 1920, 1080)],
            hdr: Default::default(),
            clone_groups: vec![],
            scale: Default::default(),
            rotation: Default::default(),
            sources: Default::default(),
        };
        // Saved origin display A is disconnected; preserved concurrent display R sits at (0, 0).
        let preserved = [node("R", 0, 0, 1280, 720)];
        let adjusted =
            adjust_positions_for_restore(&snapshot, &["B".into(), "R".into()], &preserved, |id| {
                id == "R"
            });
        let b = adjusted.nodes.iter().find(|n| n.device_id == "B").unwrap();
        assert_eq!(b.desired_position, Position { x: 1920, y: 0 });
    }

    #[test]
    fn restore_shifts_surviving_display_to_origin_when_preserved_display_is_elsewhere() {
        let snapshot = Snapshot {
            version: 1,
            nodes: vec![node("A", 0, 0, 1920, 1080), node("B", 1920, 0, 1920, 1080)],
            hdr: Default::default(),
            clone_groups: vec![],
            scale: Default::default(),
            rotation: Default::default(),
            sources: Default::default(),
        };
        let preserved = [node("R", 3840, 0, 1280, 720)];
        let adjusted =
            adjust_positions_for_restore(&snapshot, &["B".into(), "R".into()], &preserved, |id| {
                id == "R"
            });
        let b = adjusted.nodes.iter().find(|n| n.device_id == "B").unwrap();
        assert_eq!(b.desired_position, Position { x: 0, y: 0 });
    }

    #[test]
    fn restore_avoids_overlap_when_saved_surviving_display_also_used_origin_held_by_preserved() {
        let snapshot = Snapshot {
            version: 1,
            nodes: vec![node("B", 0, 0, 1920, 1080)],
            hdr: Default::default(),
            clone_groups: vec![],
            scale: Default::default(),
            rotation: Default::default(),
            sources: Default::default(),
        };
        let preserved = [node("R", 0, 0, 1280, 720)];
        let adjusted =
            adjust_positions_for_restore(&snapshot, &["B".into(), "R".into()], &preserved, |id| {
                id == "R"
            });
        let b = adjusted.nodes.iter().find(|n| n.device_id == "B").unwrap();
        assert_eq!(b.desired_position, Position { x: 1280, y: 0 });
    }

    fn assert_valid_active_layout(nodes: &[Node]) {
        assert!(
            nodes
                .iter()
                .any(|n| n.active && n.desired_position == Position { x: 0, y: 0 }),
            "an active display must sit at (0, 0): {nodes:?}"
        );
        for (i, a) in nodes.iter().enumerate().filter(|(_, n)| n.active) {
            for b in nodes.iter().skip(i + 1).filter(|n| n.active) {
                assert!(
                    !rects_overlap(a, b),
                    "active displays {} and {} overlap: {:?} vs {:?}",
                    a.device_id,
                    b.device_id,
                    a.desired_position,
                    b.desired_position
                );
            }
        }
    }

    #[test]
    fn restore_anchors_surviving_display_at_origin_when_non_origin_preserved_sits_left_or_middle() {
        let snapshot = Snapshot {
            version: 1,
            nodes: vec![node("A", 0, 0, 1920, 1080), node("B", 1920, 0, 1920, 1080)],
            hdr: Default::default(),
            clone_groups: vec![],
            scale: Default::default(),
            rotation: Default::default(),
            sources: Default::default(),
        };
        // Case 1a: disconnected saved origin `A`; non-origin preserved `0_R` sits left of `B`
        // (both lexicographically and numerically), plus case-differing `present` ID `"b"`.
        let preserved_left = [node("0_R", -1920, 0, 1280, 720)];
        let adjusted_left = adjust_positions_for_restore(
            &snapshot,
            &["b".into(), "0_r".into()],
            &preserved_left,
            |id| id.eq_ignore_ascii_case("0_R"),
        );
        let b_left = adjusted_left
            .nodes
            .iter()
            .find(|n| n.device_id == "B")
            .unwrap();
        assert_eq!(b_left.desired_position, Position { x: 0, y: 0 });
        assert_valid_active_layout(&adjusted_left.nodes);

        // Case 1b: non-origin preserved `R` sits at `(1280, 0)`, overlapping `B` after shifting `B`
        // to `(0, 0)`. `B` stays anchored at `(0, 0)` while `R` shifts out of overlap.
        let preserved_mid = [node("0_R", 1280, 0, 1280, 720)];
        let adjusted_mid = adjust_positions_for_restore(
            &snapshot,
            &["B".into(), "0_R".into()],
            &preserved_mid,
            |id| id.eq_ignore_ascii_case("0_R"),
        );
        let b_mid = adjusted_mid
            .nodes
            .iter()
            .find(|n| n.device_id == "B")
            .unwrap();
        let r_mid = adjusted_mid
            .nodes
            .iter()
            .find(|n| n.device_id == "0_R")
            .unwrap();
        assert_eq!(b_mid.desired_position, Position { x: 0, y: 0 });
        assert_eq!(r_mid.desired_position, Position { x: 1920, y: 0 });
        assert_valid_active_layout(&adjusted_mid.nodes);
    }

    #[test]
    fn restore_keeps_origin_anchored_when_connected_origin_overlaps_non_origin_preserved() {
        // Case 2a: sole saved origin `A(0,0, 3840x2160)` overlaps preserved `R(1920,0, 1280x720)`.
        // `A` must remain at `(0, 0)` and `R` shifts right past `A` instead of vacating `(0, 0)`.
        let snapshot = Snapshot {
            version: 1,
            nodes: vec![node("A", 0, 0, 3840, 2160)],
            hdr: Default::default(),
            clone_groups: vec![],
            scale: Default::default(),
            rotation: Default::default(),
            sources: Default::default(),
        };
        let preserved = [node("R", 1920, 0, 1280, 720)];
        let adjusted =
            adjust_positions_for_restore(&snapshot, &["A".into(), "R".into()], &preserved, |id| {
                id.eq_ignore_ascii_case("R")
            });
        let a = adjusted.nodes.iter().find(|n| n.device_id == "A").unwrap();
        let r = adjusted.nodes.iter().find(|n| n.device_id == "R").unwrap();
        assert_eq!(a.desired_position, Position { x: 0, y: 0 });
        assert_eq!(r.desired_position, Position { x: 3840, y: 0 });
        assert_valid_active_layout(&adjusted.nodes);

        // Case 2b: movable origin `B(0,0, 1920x1080)` does not overlap `R(1920,0, 1280x720)`,
        // while secondary `A(1920,0, 1920x1080)` does -> `B` stays at `(0, 0)`, `A` shifts right,
        // and `R` remains untouched.
        let multi = Snapshot {
            version: 1,
            nodes: vec![node("B", 0, 0, 1920, 1080), node("A", 1920, 0, 1920, 1080)],
            hdr: Default::default(),
            clone_groups: vec![],
            scale: Default::default(),
            rotation: Default::default(),
            sources: Default::default(),
        };
        let adjusted_multi = adjust_positions_for_restore(
            &multi,
            &["B".into(), "A".into(), "R".into()],
            &preserved,
            |id| id.eq_ignore_ascii_case("R"),
        );
        let b_multi = adjusted_multi
            .nodes
            .iter()
            .find(|n| n.device_id == "B")
            .unwrap();
        let a_multi = adjusted_multi
            .nodes
            .iter()
            .find(|n| n.device_id == "A")
            .unwrap();
        let r_multi = adjusted_multi
            .nodes
            .iter()
            .find(|n| n.device_id == "R")
            .unwrap();
        assert_eq!(b_multi.desired_position, Position { x: 0, y: 0 });
        assert_eq!(a_multi.desired_position, Position { x: 3200, y: 0 });
        assert_eq!(r_multi.desired_position, Position { x: 1920, y: 0 });
        assert_valid_active_layout(&adjusted_multi.nodes);
    }
}
