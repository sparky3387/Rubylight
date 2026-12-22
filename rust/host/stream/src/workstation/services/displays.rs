//! Single-panel resize through the retained child RDP control. The journal
//! never names a console adapter, output, or raw display handle.
use super::*;
use rubylight_native_api::workspace::{Display, Orientation};

fn requested(current: &Topology, op: &wire::DisplaysOperation) -> Result<Topology> {
    let all = current.displays();
    match op {
        wire::DisplaysOperation::Apply { displays, .. } => {
            let [panel] = all else {
                return Err(Unavailable);
            };
            let [target] = displays.as_slice() else {
                return Err(Unavailable);
            };
            require(target.id == panel.id)?;
            let desired = *target;
            for d in [panel, &desired] {
                require(
                    d.primary
                        && d.x == 0
                        && d.y == 0
                        && d.orientation.matches_dimensions(d.width, d.height)
                        && (100..=500).contains(&d.scale_pct)
                        && (200..=8192).contains(&d.width)
                        && (200..=8192).contains(&d.height)
                        && d.width.is_multiple_of(2),
                )?;
            }
            Topology::new(&[desired]).map_err(|_| Unavailable)
        }
        wire::DisplaysOperation::MatchClient { preferred } => {
            let Some((panel_idx, panel)) = all.iter().enumerate().find(|(_, d)| d.primary) else {
                return Err(Unavailable);
            };
            if preferred.hdr {
                tracing::debug!(
                    display_id = panel.id,
                    "workstation child display MatchClient HDR requested; falling back to SDR"
                );
            }
            let mut desired = *panel;
            desired.width = preferred.width & !1;
            desired.height = preferred.height;
            desired.scale_pct = desired.scale_pct.clamp(100, 500);
            if !desired
                .orientation
                .matches_dimensions(desired.width, desired.height)
            {
                desired.orientation = if desired.width >= desired.height {
                    Orientation::Landscape
                } else {
                    Orientation::Portrait
                };
            }
            require(
                desired
                    .orientation
                    .matches_dimensions(desired.width, desired.height)
                    && (100..=500).contains(&desired.scale_pct)
                    && (200..=8192).contains(&desired.width)
                    && (200..=8192).contains(&desired.height)
                    && desired.width.is_multiple_of(2),
            )?;
            let mut next = all.to_vec();
            next[panel_idx] = desired;
            Topology::new(&next).map_err(|_| Unavailable)
        }
        _ => Err(Unavailable),
    }
}
fn change(generation: u64, previous: &Topology, desired: &Topology) -> Mutation {
    Mutation {
        owner: OWNER.into(),
        generation,
        step: Step::Display,
        resource: "child-rdp-panel".into(),
        previous: serde_json::json!(previous.displays()),
        desired: serde_json::json!(desired.displays()),
    }
}
impl WindowsServices {
    pub(super) fn plan_display(
        &self,
        generation: u64,
        before: &Topology,
        op: &wire::DisplaysOperation,
    ) -> Result<Vec<Mutation>> {
        let after = requested(before, op)?;
        Ok(if *before == after {
            vec![]
        } else {
            vec![change(generation, before, &after)]
        })
    }
    pub(super) fn set_display(
        &self,
        s: &ProviderSession,
        before: &Topology,
        op: &wire::DisplaysOperation,
        allowed: &dyn Fn() -> bool,
    ) -> Result<()> {
        let after = requested(before, op)?;
        if before == &after {
            return Ok(());
        }
        require(allowed())?;
        self.browser.interrupt();
        require(matches!(
            self.rpc(
                s,
                Operation::Resize {
                    previous: before.encode(),
                    desired: after.encode()
                },
                allowed
            )?,
            Answer::Done
        ))?;
        require(self.snapshot(s)?.0 == after)
    }
    pub(super) fn restore_display(&self, item: &Mutation) -> anyhow::Result<Outcome> {
        let previous: Vec<Display> = serde_json::from_value(item.previous.clone())?;
        let desired: Vec<Display> = serde_json::from_value(item.desired.clone())?;
        let before =
            Topology::new(&previous).map_err(|_| anyhow::anyhow!("invalid previous panel"))?;
        let op = wire::DisplaysOperation::Apply {
            expected_revision: 1,
            displays: desired,
        };
        let after =
            requested(&before, &op).map_err(|_| anyhow::anyhow!("unknown display change"))?;
        ensure!(
            item.generation != 0
                && before != after
                && *item == change(item.generation, &before, &after)
        );
        let Ok(session) = self.session(item.generation) else {
            // The RDP session owns the panel. Once Windows confirms that
            // session is gone there is no display to restore.
            let now = workstation::inventory()?;
            ensure!(now.child_session_id_known && now.child_session_id.is_none());
            return Ok(Outcome::AlreadyReleased);
        };
        let (current, _) = self
            .snapshot(&session)
            .map_err(|_| anyhow::anyhow!("cannot confirm display ownership"))?;
        if current == before {
            return Ok(Outcome::AlreadyReleased);
        }
        if current != after {
            return Ok(Outcome::ChangedByUser);
        }
        self.set_display(
            &session,
            &current,
            &wire::DisplaysOperation::Apply {
                expected_revision: 1,
                displays: previous,
            },
            &|| true,
        )
        .map_err(|_| anyhow::anyhow!("child display restoration uncertain"))?;
        Ok(Outcome::Restored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_resize_of_the_owned_child_slot_can_be_journaled() {
        let d = Display {
            id: 14,
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            scale_pct: 100,
            orientation: Orientation::Landscape,
            primary: true,
        };
        let before = Topology::new(&[d]).unwrap();
        let resize = |target| {
            requested(
                &before,
                &wire::DisplaysOperation::Apply {
                    expected_revision: 1,
                    displays: vec![target],
                },
            )
        };
        let next = Display {
            width: 1920,
            height: 1080,
            ..d
        };
        let after = resize(next).unwrap();
        assert!(before != after);
        assert!(resize(Display { id: 9, ..next }).is_err());
        assert!(
            resize(Display {
                scale_pct: 150,
                ..next
            })
            .is_ok()
        );
        for orientation in [Orientation::Portrait, Orientation::PortraitFlipped] {
            let portrait = Display {
                orientation,
                width: 1080,
                height: 1920,
                scale_pct: 500,
                ..next
            };
            assert_eq!(resize(portrait).unwrap().displays(), &[portrait]);
            assert!(
                resize(Display {
                    scale_pct: 501,
                    ..portrait
                })
                .is_err()
            );
        }
        assert!(
            resize(Display {
                orientation: Orientation::LandscapeFlipped,
                ..next
            })
            .is_ok()
        );
        assert!(
            resize(Display {
                width: 1279,
                ..next
            })
            .is_err()
        );
        assert!(resize(Display { x: 100, ..next }).is_err());
        let delta = change(8, &before, &after);
        assert_eq!(delta.step, Step::Display);
        assert_eq!(delta.previous, serde_json::json!([d]));
        assert_eq!(delta.desired, serde_json::json!([next]));
    }

    #[test]
    fn match_client_supports_multi_panel_sdr_fallback_even_width_and_scale_bounds() {
        let primary = Display {
            id: 1,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_pct: 125,
            orientation: Orientation::Landscape,
            primary: true,
        };
        let secondary = Display {
            id: 2,
            x: 1920,
            y: 0,
            width: 1280,
            height: 720,
            scale_pct: 100,
            orientation: Orientation::Landscape,
            primary: false,
        };
        let before = Topology::new(&[primary, secondary]).unwrap();
        let after = requested(
            &before,
            &wire::DisplaysOperation::MatchClient {
                preferred: rubylight_native_api::workstation::ClientDisplay {
                    width: 1367,
                    height: 768,
                    refresh_millihz: 60_000,
                    hdr: true,
                },
            },
        )
        .unwrap();
        assert_eq!(after.displays().len(), 2);
        assert_eq!(after.displays()[0].width, 1366);
        assert_eq!(after.displays()[0].height, 768);
        assert_eq!(after.displays()[0].scale_pct, 125);
        assert_eq!(after.displays()[1], secondary);

        // Out-of-bounds scale_pct on the current primary clamps cleanly into 100..=500.
        let low_scale = Topology::new(&[Display {
            scale_pct: 50,
            ..primary
        }])
        .unwrap();
        let clamped = requested(
            &low_scale,
            &wire::DisplaysOperation::MatchClient {
                preferred: rubylight_native_api::workstation::ClientDisplay {
                    width: 1280,
                    height: 720,
                    refresh_millihz: 60_000,
                    hdr: false,
                },
            },
        )
        .unwrap();
        assert_eq!(clamped.displays()[0].scale_pct, 100);
    }
}
