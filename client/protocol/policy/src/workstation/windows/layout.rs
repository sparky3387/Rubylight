//! Pure workspace placement projection for an attached Nightjar Work
//! [`WindowController`].
//!
//! Projects the controller's currently presented application surfaces into a
//! validated workspace [`Scene`] without I/O, diagnostics, or guessing.
//! Production callers must separately verify the active RWVS3 video lease and
//! supply a host-trusted per-window approved application mapping and virtual
//! display topology for the exact snapshot.

use super::{MAX_SURFACES, SurfaceKey, SurfaceKind, WindowController};
use crate::workstation::{FrameStamp, Refusal, catalog::Error as CatalogError, panel::Scene};
use rubylight_native_api::workspace::{
    Application, Display, Layout, MAX_APPLICATIONS, MAX_DISPLAYS, MAX_WINDOWS, Placement, Template,
    Topology, WindowState, Workspace,
};
use std::collections::{BTreeMap, BTreeSet};

impl WindowController {
    /// Project the current presented application surfaces of an attached Work
    /// control owner into a validated workspace [`Scene`].
    ///
    /// Every surface in the active snapshot must be an individually presented
    /// [`SurfaceKind::Application`] mapped 1:1 to a validated [`Application`]
    /// with a unique ID and fitting wholly inside one provided host virtual
    /// [`Display`] with matching DPI scale. Snapshot order defines
    /// front-to-back `z_order` starting at `0`, with [`WindowState::Normal`].
    pub fn workspace_scene(
        &self,
        stamp: FrameStamp,
        revision: u64,
        displays: &[Display],
        applications: &[(SurfaceKey, Application)],
    ) -> Result<Scene, crate::workstation::catalog::Error> {
        self.session
            .check_presented_owner(stamp)
            .map_err(|refusal| match refusal {
                Refusal::NotOwner => CatalogError::Unavailable,
                _ => CatalogError::Stale,
            })?;

        let snapshot = self.snapshot.as_ref().ok_or(CatalogError::Stale)?;
        if revision == 0
            || snapshot.revision == 0
            || snapshot.revision != revision
            || snapshot.revision != self.revision_floor
            || snapshot.stamp != stamp
            || snapshot.surfaces.is_empty()
        {
            return Err(CatalogError::Stale);
        }

        // Bound all input and snapshot counts before any cloning or allocation.
        if displays.is_empty()
            || displays.len() > MAX_DISPLAYS
            || snapshot.surfaces.len() > MAX_SURFACES
            || snapshot.surfaces.len() > MAX_APPLICATIONS
            || snapshot.surfaces.len() > MAX_WINDOWS
            || applications.len() > MAX_APPLICATIONS
        {
            return Err(CatalogError::Invalid);
        }

        for surface in &snapshot.surfaces {
            if surface.key.window.raw() == 0
                || surface.key.incarnation.raw() == 0
                || surface.kind != SurfaceKind::Application
                || surface.parent.is_some()
                || surface.modal
            {
                return Err(CatalogError::Invalid);
            }
        }

        if self.frames.len() != snapshot.surfaces.len() {
            return Err(CatalogError::Stale);
        }
        for surface in &snapshot.surfaces {
            let Some(presented) = self.frames.get(&surface.key) else {
                return Err(CatalogError::Stale);
            };
            if presented.stamp != stamp || presented.revision == 0 {
                return Err(CatalogError::Stale);
            }
        }

        if applications.len() != snapshot.surfaces.len() {
            return Err(CatalogError::Invalid);
        }

        let topology = Topology::new(displays).map_err(|_| CatalogError::Invalid)?;

        let mut by_surface = BTreeMap::new();
        let mut seen_apps = BTreeSet::new();
        for &(key, app) in applications {
            if key.window.raw() == 0
                || key.incarnation.raw() == 0
                || app.id == 0
                || app.reopen == Some(0)
            {
                return Err(CatalogError::Invalid);
            }
            if by_surface.insert(key, app).is_some() {
                return Err(CatalogError::Invalid);
            }
            if !seen_apps.insert(app.id) {
                return Err(CatalogError::Invalid);
            }
        }

        let mut mapped_apps = Vec::with_capacity(snapshot.surfaces.len());
        let mut windows = Vec::with_capacity(snapshot.surfaces.len());
        for (index, surface) in snapshot.surfaces.iter().enumerate() {
            let Some(app) = by_surface.remove(&surface.key) else {
                return Err(CatalogError::Invalid);
            };
            let bounds = surface.bounds;
            let display_id = topology
                .placement_display(
                    bounds.x,
                    bounds.y,
                    bounds.width,
                    bounds.height,
                    surface.scale_pct,
                )
                .ok_or(CatalogError::Invalid)?;

            let z_order = u16::try_from(index).map_err(|_| CatalogError::Invalid)?;
            mapped_apps.push(app);
            windows.push(Placement {
                app_id: app.id,
                display_id,
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
                state: WindowState::Normal,
                z_order,
            });
        }
        if !by_surface.is_empty() {
            return Err(CatalogError::Invalid);
        }

        let workspace = Workspace {
            name: "_".into(),
            template: Template::General,
            applications: mapped_apps,
        };
        workspace.validate().map_err(|_| CatalogError::Invalid)?;
        let layout = Layout {
            displays: displays.to_vec(),
            windows,
        };
        layout
            .validate(&workspace)
            .map_err(|_| CatalogError::Invalid)?;

        Ok(Scene {
            applications: workspace.applications,
            layout,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::Rect;
    use super::*;
    use crate::workstation::{
        AttachRequest, AttachmentResponse, AttachmentResult, LossReason, PresentationId, Role,
        Scope, WorkOffer,
        windows::{Incarnation, Surface, SurfaceFrame, SurfaceSnapshot, WindowId},
    };
    use rubylight_native_api::workspace::Orientation;
    use rubylight_native_api::workspace::{MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH};

    fn key(window: u64, incarnation: u64) -> SurfaceKey {
        SurfaceKey::new(WindowId::new(window), Incarnation::new(incarnation))
    }

    fn attached(role: Role, generation: u64) -> (WindowController, AttachRequest) {
        let mut controller = WindowController::new();
        controller.negotiate(WorkOffer::Compatible);
        let scope = Scope {
            presentation: PresentationId::new(77),
            role,
        };
        let begin = controller.begin_attach(scope).unwrap();
        controller
            .receive_attachment(AttachmentResponse {
                request: begin.request.request,
                selection_revision: begin.request.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation,
                    isolation_verified: true,
                    scope,
                },
            })
            .unwrap();
        (controller, begin.request)
    }

    fn stamp(request: AttachRequest, generation: u64) -> FrameStamp {
        FrameStamp {
            generation,
            selection_revision: request.selection_revision,
            presentation: request.scope.presentation,
        }
    }

    fn app_surface(key: SurfaceKey, bounds: Rect, scale_pct: u16) -> Surface {
        Surface {
            key,
            kind: SurfaceKind::Application,
            parent: None,
            modal: false,
            bounds,
            scale_pct,
        }
    }

    fn snapshot(
        stamp: FrameStamp,
        revision: u64,
        surfaces: Vec<Surface>,
        focused: Option<SurfaceKey>,
    ) -> SurfaceSnapshot {
        SurfaceSnapshot {
            stamp,
            revision,
            surfaces,
            focused,
        }
    }

    fn frame(
        stamp: FrameStamp,
        snapshot_revision: u64,
        surface: SurfaceKey,
        revision: u64,
    ) -> SurfaceFrame {
        SurfaceFrame {
            stamp,
            snapshot_revision,
            surface,
            revision,
        }
    }

    fn display(
        id: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_pct: u16,
        primary: bool,
    ) -> Display {
        Display {
            id,
            x,
            y,
            width,
            height,
            scale_pct,
            orientation: if height > width {
                Orientation::Portrait
            } else {
                Orientation::Landscape
            },
            primary,
        }
    }

    fn app(id: u64, reopen: Option<u64>) -> Application {
        Application { id, reopen }
    }

    #[test]
    fn projects_presented_applications_across_negative_origins_z_order_and_video_lease() {
        let (mut controller, request) = attached(Role::Control, 10);
        let active = stamp(request, 10);
        let displays = vec![
            display(10, -1920, -240, 1920, 1080, 150, false),
            display(20, 0, 0, 2560, 1440, 100, true),
        ];
        let front = app_surface(
            key(2, 1),
            Rect {
                x: -1800,
                y: -140,
                width: 1200,
                height: 800,
            },
            150,
        );
        let back = app_surface(
            key(3, 1),
            Rect {
                x: 100,
                y: 120,
                width: 1600,
                height: 900,
            },
            100,
        );

        let reservation = controller.reserve_video(active, 1).unwrap();
        let (binding, _weak, _release) = reservation
            .install(
                &mut controller,
                snapshot(active, 1, vec![front, back], Some(front.key)),
                (),
            )
            .unwrap();
        binding
            .present(&mut controller, frame(active, 1, front.key, 1))
            .unwrap();
        binding
            .present(&mut controller, frame(active, 1, back.key, 1))
            .unwrap();

        // Supply mappings in reverse order; output follows snapshot front-to-back order.
        let mappings = [
            (back.key, app(101, None)),
            (front.key, app(202, Some(9001))),
        ];
        let scene = controller
            .workspace_scene(active, 1, &displays, &mappings)
            .unwrap();

        assert_eq!(
            scene.applications,
            vec![app(202, Some(9001)), app(101, None)]
        );
        assert_eq!(scene.layout.displays, displays);
        assert_eq!(
            scene.layout.windows,
            vec![
                Placement {
                    app_id: 202,
                    display_id: 10,
                    x: -1800,
                    y: -140,
                    width: 1200,
                    height: 800,
                    state: WindowState::Normal,
                    z_order: 0,
                },
                Placement {
                    app_id: 101,
                    display_id: 20,
                    x: 100,
                    y: 120,
                    width: 1600,
                    height: 900,
                    state: WindowState::Normal,
                    z_order: 1,
                },
            ]
        );
        let workspace = Workspace {
            name: "Dev".into(),
            template: Template::Development,
            applications: scene.applications.clone(),
        };
        assert_eq!(scene.layout.validate(&workspace), Ok(()));

        // Exact extreme negative-origin boundary fits without overflow.
        let edge_displays = vec![
            display(1, i32::MIN, i32::MIN, 1920, 1080, 100, false),
            display(2, 0, 0, 1920, 1080, 100, true),
        ];
        let edge_surface = app_surface(
            key(4, 1),
            Rect {
                x: i32::MIN,
                y: i32::MIN,
                width: 1920,
                height: 1080,
            },
            100,
        );
        let reservation = controller.reserve_video(active, 2).unwrap();
        let (binding2, _weak2, _release2) = reservation
            .install(
                &mut controller,
                snapshot(active, 2, vec![edge_surface], Some(edge_surface.key)),
                (),
            )
            .unwrap();
        drop(binding);
        binding2
            .present(&mut controller, frame(active, 2, edge_surface.key, 1))
            .unwrap();
        let edge_scene = controller
            .workspace_scene(
                active,
                2,
                &edge_displays,
                &[(edge_surface.key, app(7, None))],
            )
            .unwrap();
        assert_eq!(edge_scene.layout.windows[0].x, i32::MIN);
        assert_eq!(edge_scene.layout.windows[0].y, i32::MIN);
        assert_eq!(edge_scene.layout.windows[0].display_id, 1);

        // Dropping the active video lease orphans presentation and blocks projection.
        drop(binding2);
        assert_eq!(
            controller
                .workspace_scene(
                    active,
                    2,
                    &edge_displays,
                    &[(edge_surface.key, app(7, None))]
                )
                .err(),
            Some(CatalogError::Stale)
        );
    }

    #[test]
    fn rejects_viewer_unattached_stale_stamp_revision_and_partial_presentation() {
        let displays = vec![display(1, 0, 0, 1920, 1080, 100, true)];
        let s1 = app_surface(
            key(1, 1),
            Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            100,
        );
        let s2 = app_surface(
            key(2, 1),
            Rect {
                x: 800,
                y: 0,
                width: 800,
                height: 600,
            },
            100,
        );
        let mappings = [(s1.key, app(11, None)), (s2.key, app(22, Some(33)))];

        // Dormant controller cannot project.
        let dormant = WindowController::new();
        let dummy_stamp = FrameStamp {
            generation: 1,
            selection_revision: 1,
            presentation: PresentationId::new(77),
        };
        assert_eq!(
            dormant
                .workspace_scene(dummy_stamp, 1, &displays, &[(s1.key, app(11, None))])
                .err(),
            Some(CatalogError::Stale)
        );

        // Viewer can never project even with a presented surface and matching stamp.
        let (mut viewer, viewer_req) = attached(Role::Viewer, 5);
        let viewer_stamp = stamp(viewer_req, 5);
        viewer
            .apply_snapshot(snapshot(viewer_stamp, 1, vec![s1], Some(s1.key)))
            .unwrap();
        viewer
            .accept_surface_frame(frame(viewer_stamp, 1, s1.key, 1))
            .unwrap();
        assert_eq!(
            viewer
                .workspace_scene(viewer_stamp, 1, &displays, &[(s1.key, app(11, None))])
                .err(),
            Some(CatalogError::Unavailable)
        );

        // Control owner requires every surface to be individually presented.
        let (mut controller, req) = attached(Role::Control, 8);
        let active = stamp(req, 8);
        controller
            .apply_snapshot(snapshot(active, 1, vec![s1, s2], Some(s1.key)))
            .unwrap();
        assert_eq!(
            controller
                .workspace_scene(active, 1, &displays, &mappings)
                .err(),
            Some(CatalogError::Stale)
        );
        controller
            .accept_surface_frame(frame(active, 1, s1.key, 1))
            .unwrap();
        assert_eq!(
            controller
                .workspace_scene(active, 1, &displays, &mappings)
                .err(),
            Some(CatalogError::Stale)
        );
        controller
            .accept_surface_frame(frame(active, 1, s2.key, 1))
            .unwrap();
        assert!(
            controller
                .workspace_scene(active, 1, &displays, &mappings)
                .is_ok()
        );

        // Wrong stamp fields and wrong snapshot revisions are rejected as stale.
        assert_eq!(
            controller
                .workspace_scene(
                    FrameStamp {
                        generation: 7,
                        ..active
                    },
                    1,
                    &displays,
                    &mappings,
                )
                .err(),
            Some(CatalogError::Stale)
        );
        assert_eq!(
            controller
                .workspace_scene(
                    FrameStamp {
                        selection_revision: active.selection_revision + 1,
                        ..active
                    },
                    1,
                    &displays,
                    &mappings,
                )
                .err(),
            Some(CatalogError::Stale)
        );
        assert_eq!(
            controller
                .workspace_scene(
                    FrameStamp {
                        presentation: PresentationId::new(99),
                        ..active
                    },
                    1,
                    &displays,
                    &mappings,
                )
                .err(),
            Some(CatalogError::Stale)
        );
        for bad_rev in [0, 2] {
            assert_eq!(
                controller
                    .workspace_scene(active, bad_rev, &displays, &mappings)
                    .err(),
                Some(CatalogError::Stale)
            );
        }

        // Resizing one window invalidates its presentation until a fresh frame arrives.
        let resized_s2 = Surface {
            bounds: Rect {
                width: 900,
                ..s2.bounds
            },
            ..s2
        };
        controller
            .apply_snapshot(snapshot(active, 2, vec![s1, resized_s2], Some(s1.key)))
            .unwrap();
        assert_eq!(
            controller
                .workspace_scene(active, 1, &displays, &mappings)
                .err(),
            Some(CatalogError::Stale)
        );
        assert_eq!(
            controller
                .workspace_scene(active, 2, &displays, &mappings)
                .err(),
            Some(CatalogError::Stale)
        );
        controller
            .accept_surface_frame(frame(active, 2, resized_s2.key, 1))
            .unwrap();
        assert!(
            controller
                .workspace_scene(active, 2, &displays, &mappings)
                .is_ok()
        );

        // Blank snapshot, stop_video, and lifecycle teardown all reject projection.
        controller
            .apply_snapshot(snapshot(active, 3, vec![], None))
            .unwrap();
        assert_eq!(
            controller.workspace_scene(active, 3, &displays, &[]).err(),
            Some(CatalogError::Stale)
        );

        controller
            .apply_snapshot(snapshot(active, 4, vec![s1], Some(s1.key)))
            .unwrap();
        controller
            .accept_surface_frame(frame(active, 4, s1.key, 1))
            .unwrap();
        controller.stop_video();
        assert_eq!(
            controller
                .workspace_scene(active, 4, &displays, &[(s1.key, app(11, None))])
                .err(),
            Some(CatalogError::Stale)
        );

        for teardown in 0..4 {
            let (mut c, r) = attached(Role::Control, 20 + teardown);
            let st = stamp(r, 20 + teardown);
            c.apply_snapshot(snapshot(st, 1, vec![s1], Some(s1.key)))
                .unwrap();
            c.accept_surface_frame(frame(st, 1, s1.key, 1)).unwrap();
            match teardown {
                0 => {
                    c.handoff(20 + teardown, st.selection_revision).unwrap();
                }
                1 => {
                    c.lose(LossReason::IsolationLost);
                }
                2 => {
                    c.disconnect();
                }
                _ => {
                    c.host_ended();
                }
            }
            assert_eq!(
                c.workspace_scene(st, 1, &displays, &[(s1.key, app(11, None))])
                    .err(),
                Some(CatalogError::Stale),
                "teardown case {teardown}"
            );
        }
    }

    #[test]
    fn rejects_non_application_surfaces_and_invalid_application_mappings() {
        let displays = vec![display(1, 0, 0, 1920, 1080, 100, true)];
        let rect = Rect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        let s1 = app_surface(key(1, 1), rect, 100);
        let s2 = app_surface(key(2, 1), rect, 100);

        // Monitor surface is rejected even when presented.
        let (mut controller, req) = attached(Role::Control, 1);
        let active = stamp(req, 1);
        let monitor = Surface {
            kind: SurfaceKind::Monitor,
            ..s1
        };
        controller
            .apply_snapshot(snapshot(active, 1, vec![monitor], Some(monitor.key)))
            .unwrap();
        controller
            .accept_surface_frame(frame(active, 1, monitor.key, 1))
            .unwrap();
        assert_eq!(
            controller
                .workspace_scene(active, 1, &displays, &[(monitor.key, app(1, None))])
                .err(),
            Some(CatalogError::Invalid)
        );

        // Dialog surface (non-modal or modal) is rejected even when presented.
        let dialog = Surface {
            key: key(3, 1),
            kind: SurfaceKind::Dialog,
            parent: Some(s1.key),
            modal: true,
            bounds: rect,
            scale_pct: 100,
        };
        controller
            .apply_snapshot(snapshot(active, 2, vec![s1, dialog], Some(s1.key)))
            .unwrap();
        controller
            .accept_surface_frame(frame(active, 2, s1.key, 1))
            .unwrap();
        controller
            .accept_surface_frame(frame(active, 2, dialog.key, 1))
            .unwrap();
        assert_eq!(
            controller
                .workspace_scene(
                    active,
                    2,
                    &displays,
                    &[(s1.key, app(1, None)), (dialog.key, app(2, None))],
                )
                .err(),
            Some(CatalogError::Invalid)
        );

        // Install two presented application surfaces and test mapping validation.
        let reincarnated_s1 = app_surface(key(1, 2), rect, 100);
        controller
            .apply_snapshot(snapshot(
                active,
                3,
                vec![reincarnated_s1, s2],
                Some(reincarnated_s1.key),
            ))
            .unwrap();
        controller
            .accept_surface_frame(frame(active, 3, reincarnated_s1.key, 1))
            .unwrap();
        controller
            .accept_surface_frame(frame(active, 3, s2.key, 1))
            .unwrap();

        let bad_mappings: Vec<Vec<(SurfaceKey, Application)>> = vec![
            // Partial mapping (missing s2).
            vec![(reincarnated_s1.key, app(10, None))],
            // Extra foreign surface.
            vec![
                (reincarnated_s1.key, app(10, None)),
                (s2.key, app(20, None)),
                (key(99, 1), app(30, None)),
            ],
            // Foreign surface key replacing s2.
            vec![
                (reincarnated_s1.key, app(10, None)),
                (key(99, 1), app(20, None)),
            ],
            // Stale incarnation key (1, 1) instead of current (1, 2).
            vec![(key(1, 1), app(10, None)), (s2.key, app(20, None))],
            // Duplicate surface key.
            vec![
                (reincarnated_s1.key, app(10, None)),
                (reincarnated_s1.key, app(20, None)),
            ],
            // Duplicate application ID, even with different reopen references.
            vec![
                (reincarnated_s1.key, app(10, Some(100))),
                (s2.key, app(10, Some(200))),
            ],
            // Zero application ID.
            vec![(reincarnated_s1.key, app(0, None)), (s2.key, app(20, None))],
            // Zero reopen reference.
            vec![
                (reincarnated_s1.key, app(10, Some(0))),
                (s2.key, app(20, None)),
            ],
            // Exceeds MAX_APPLICATIONS.
            (1..=(MAX_APPLICATIONS as u64 + 1))
                .map(|i| (key(i, 1), app(i, None)))
                .collect(),
        ];

        for (index, mapping) in bad_mappings.iter().enumerate() {
            assert_eq!(
                controller
                    .workspace_scene(active, 3, &displays, mapping)
                    .err(),
                Some(CatalogError::Invalid),
                "bad mapping case {index}"
            );
        }
    }

    #[test]
    fn rejects_straddling_scale_mismatch_offscreen_undersized_and_invalid_displays() {
        let (mut controller, req) = attached(Role::Control, 4);
        let active = stamp(req, 4);
        let valid_displays = vec![
            display(1, -1920, 0, 1920, 1080, 125, false),
            display(2, 0, 0, 1920, 1080, 100, true),
        ];

        // 1. Straddling two adjacent displays.
        let straddle = app_surface(
            key(1, 1),
            Rect {
                x: -200,
                y: 100,
                width: 600,
                height: 400,
            },
            100,
        );
        // 2. Extending 1 pixel past the right edge of display 2.
        let past_edge = app_surface(
            key(2, 1),
            Rect {
                x: 1321,
                y: 100,
                width: 600,
                height: 400,
            },
            100,
        );
        // 3. Completely offscreen (must never fall back to primary display).
        let offscreen = app_surface(
            key(3, 1),
            Rect {
                x: 3000,
                y: 100,
                width: 600,
                height: 400,
            },
            100,
        );
        // 4. Fits wholly on display 1, but scale does not match (100% vs 125%).
        let scale_mismatch = app_surface(
            key(4, 1),
            Rect {
                x: -1800,
                y: 100,
                width: 600,
                height: 400,
            },
            100,
        );
        // 5. Undersized width (below MIN_WINDOW_WIDTH = 160).
        let too_narrow = app_surface(
            key(5, 1),
            Rect {
                x: 100,
                y: 100,
                width: MIN_WINDOW_WIDTH - 1,
                height: 400,
            },
            100,
        );
        // 6. Undersized height (below MIN_WINDOW_HEIGHT = 120).
        let too_short = app_surface(
            key(6, 1),
            Rect {
                x: 100,
                y: 100,
                width: 400,
                height: MIN_WINDOW_HEIGHT - 1,
            },
            100,
        );

        for (index, bad_surface) in [
            straddle,
            past_edge,
            offscreen,
            scale_mismatch,
            too_narrow,
            too_short,
        ]
        .into_iter()
        .enumerate()
        {
            let rev = index as u64 + 1;
            controller
                .apply_snapshot(snapshot(
                    active,
                    rev,
                    vec![bad_surface],
                    Some(bad_surface.key),
                ))
                .unwrap();
            controller
                .accept_surface_frame(frame(active, rev, bad_surface.key, 1))
                .unwrap();
            assert_eq!(
                controller
                    .workspace_scene(
                        active,
                        rev,
                        &valid_displays,
                        &[(bad_surface.key, app(10, None))],
                    )
                    .err(),
                Some(CatalogError::Invalid),
                "bad surface geometry case {index}"
            );
        }

        // Valid surface against invalid display topologies.
        let good = app_surface(
            key(7, 1),
            Rect {
                x: 100,
                y: 100,
                width: 800,
                height: 600,
            },
            100,
        );
        let rev = 10;
        controller
            .apply_snapshot(snapshot(active, rev, vec![good], Some(good.key)))
            .unwrap();
        controller
            .accept_surface_frame(frame(active, rev, good.key, 1))
            .unwrap();
        let mapping = [(good.key, app(10, None))];

        let too_many_displays: Vec<Display> = (0..=MAX_DISPLAYS)
            .map(|i| display(i as u64 + 1, (i as i32) * 1920, 0, 1920, 1080, 100, i == 0))
            .collect();
        let bad_displays: Vec<Vec<Display>> = vec![
            // Empty display list.
            vec![],
            // Exceeds MAX_DISPLAYS.
            too_many_displays,
            // Missing primary display.
            vec![display(1, 0, 0, 1920, 1080, 100, false)],
            // Multiple primary displays.
            vec![
                display(1, -1920, 0, 1920, 1080, 100, true),
                display(2, 0, 0, 1920, 1080, 100, true),
            ],
            // Overlapping displays.
            vec![
                display(1, 0, 0, 1920, 1080, 100, true),
                display(2, 1000, 0, 1920, 1080, 100, false),
            ],
            // Orientation mismatch (portrait flag on landscape dimensions).
            vec![Display {
                orientation: Orientation::Portrait,
                ..display(1, 0, 0, 1920, 1080, 100, true)
            }],
            // Display coordinate overflow.
            vec![display(1, i32::MAX - 100, 0, 1920, 1080, 100, true)],
        ];

        for (index, displays) in bad_displays.iter().enumerate() {
            assert_eq!(
                controller
                    .workspace_scene(active, rev, displays, &mapping)
                    .err(),
                Some(CatalogError::Invalid),
                "bad displays case {index}"
            );
        }
    }
}
