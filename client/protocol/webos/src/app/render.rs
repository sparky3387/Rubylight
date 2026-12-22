//! Main-loop frame scheduling (`WaitSchedule`), egui frame draw dispatch, post-frame command
//! execution, and TV VRAM box-art LRU texture eviction.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nightjar_desktop_ui::hosts_model::Art;
use nightjar_desktop_ui::ui::{Dialog, View};

use super::{App, MAX_COVER_TEXTURES};

impl<'a> App<'a> {
    fn wait_schedule(&self) -> WaitSchedule {
        WaitSchedule {
            dirty: self.dirty,
            has_input: !self.input.is_empty(),
            has_waker: crate::sdl::has_waker(),
            repaint_at: self.repaint_at,
            toast_at: self.overlay.toast.as_ref().map(|(_, at)| *at),
            shortcut_at: self.overlay.shortcut_held.as_ref().map(|(_, at)| *at),
            streaming: self.streaming(),
            launcher_awake_until: self.launcher_awake_until,
            in_controller_test: self.in_controller_test(),
            curtain_down: self.curtain_down(),
            streaming_input: self.streaming_input(),
            mouse_active: self.pads.mouse_active(),
            guide_check_until: self.guide_check_until,
            overlay_sampling: self.launcher.settings.overlay || self.overlay.open,
            overlay_sample_at: self.overlay.sample.map(|(at, ..)| at),
        }
    }

    /// How long the main loop may wait for an SDL event: computed from the nearest active
    /// deadline so idle launcher/streaming sleeps cleanly instead of polling at 250 Hz.
    pub fn wait_ms(&self) -> i32 {
        self.wait_schedule().wait_ms(Instant::now())
    }

    /// Whether to draw this round: driven by dirty state, queued input, egui's scheduled
    /// `repaint_at` deadline, or an active Controller Test — never redrawing an idle launcher at
    /// 60 FPS or static overlays at 10 Hz.
    pub fn needs_frame(&mut self) -> bool {
        let in_controller_test = self.in_controller_test();
        should_draw_frame(
            &mut self.dirty,
            !self.input.is_empty(),
            &mut self.repaint_at,
            in_controller_test,
            Instant::now(),
        )
    }

    pub fn transparent(&self) -> bool {
        self.streaming()
    }

    /// The input gathered since the last frame.
    pub fn take_input(&mut self) -> Vec<egui::Event> {
        self.keyboard.take_pending();
        std::mem::take(&mut self.input)
    }

    pub fn draw(&mut self, ui: &mut egui::Ui) {
        nightjar_desktop_ui::theme::set_over_video(ui.ctx(), self.streaming());
        self.points_per_pixel = 1.0 / ui.ctx().pixels_per_point().max(0.01);
        if self.streaming() {
            self.draw_curtain(ui);
            self.draw_overlay(ui.ctx());
            return;
        }
        let view = View {
            hosts: &self.model,
            pads: &self.pads_view,
            connecting: self.connecting.as_ref().map(|c| c.view.clone()),
            waking: None,
        };
        let commands = self.launcher.ui(ui, view);
        self.commands.extend(commands);
    }

    /// Carries out what the last frame's interface asked for, updates egui's next repaint
    /// deadline, and enforces the TV's VRAM cover texture cap.
    pub fn after_frame(&mut self, outcome: crate::gfx::FrameOutcome) {
        self.repaint_at = if outcome.repaint_delay > Duration::from_secs(3600) {
            None
        } else {
            Instant::now().checked_add(outcome.repaint_delay)
        };
        self.keyboard.after_frame(self.sdl, outcome.text_field);
        if !self.streaming() {
            self.art_frame += 1;
            for texture in nightjar_desktop_ui::hosts_model::covers_noted(&self.egui) {
                self.art_used.insert(texture, self.art_frame);
            }
            if std::mem::take(&mut self.art_landed) {
                self.evict_covers();
            }
        }
        let commands = std::mem::take(&mut self.commands);
        if !commands.is_empty() {
            self.dirty = true;
            for command in commands {
                self.command(command);
            }
        }
        if self.pending_replace.is_some()
            && !matches!(self.launcher.dialog, Dialog::ConfirmReplace { .. })
        {
            self.pending_replace = None;
        }
    }

    /// Drops distant `Art::Ready` textures back to `Art::Dropped` when the TV holds more than
    /// [`MAX_COVER_TEXTURES`], and prunes unreferenced entries from `ambient`.
    fn evict_covers(&mut self) {
        let mut covers = Vec::new();
        for (at, host) in self.model.list.iter().enumerate() {
            for (&app, art) in host.art.iter() {
                if let Art::Ready(texture) = art {
                    let used = self.art_used.get(&texture.id()).copied().unwrap_or(0);
                    covers.push((used, at, app, texture.id()));
                }
            }
        }
        let live_art: std::collections::HashSet<egui::TextureId> = covers.iter().map(|c| c.3).collect();
        self.art_used.retain(|id, _| live_art.contains(id));
        if covers.len() > MAX_COVER_TEXTURES {
            covers.sort_unstable_by_key(|&(used, at, app, _)| (used, at, app));
            let mut count = covers.len();
            for (used, at, app, texture) in covers {
                if count <= MAX_COVER_TEXTURES || used >= self.art_frame {
                    break;
                }
                let host = &mut self.model.list[at];
                Arc::make_mut(&mut host.art).insert(app, Art::Dropped);
                Arc::make_mut(&mut host.ambient).remove(&app);
                Arc::make_mut(&mut host.ambient_glow).remove(&app);
                self.art_used.remove(&texture);
                count -= 1;
            }
        }
        let mut live = std::collections::HashSet::new();
        for host in &self.model.list {
            for handle in host.ambient.values() {
                live.insert(handle.id());
            }
            for art in host.art.values() {
                if let Art::Ready(texture) = art {
                    live.insert(texture.id());
                }
            }
        }
        nightjar_desktop_ui::ambient::retain_covers(&self.egui, |id| live.contains(&id));
    }
}

/// Inputs driving the main loop's next sleep budget (`App::wait_ms`).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WaitSchedule {
    pub(super) dirty: bool,
    pub(super) has_input: bool,
    pub(super) has_waker: bool,
    pub(super) repaint_at: Option<Instant>,
    pub(super) toast_at: Option<Instant>,
    pub(super) shortcut_at: Option<Instant>,
    pub(super) streaming: bool,
    pub(super) launcher_awake_until: Option<Instant>,
    pub(super) in_controller_test: bool,
    pub(super) curtain_down: bool,
    pub(super) streaming_input: bool,
    pub(super) mouse_active: bool,
    pub(super) guide_check_until: Option<Instant>,
    pub(super) overlay_sampling: bool,
    pub(super) overlay_sample_at: Option<Instant>,
}

impl WaitSchedule {
    pub(super) fn wait_ms(&self, now: Instant) -> i32 {
        if self.dirty || self.has_input {
            return 0;
        }
        let mut wait = if self.has_waker {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(50)
        };
        let mut cap = |d: Duration| wait = wait.min(d);
        if let Some(at) = self.repaint_at {
            cap(at.saturating_duration_since(now));
        }
        if let Some(at) = self.toast_at {
            cap(Duration::from_secs(4).saturating_sub(now.saturating_duration_since(at)));
        }
        if let Some(at) = self.shortcut_at {
            cap(Duration::from_millis(80).saturating_sub(now.saturating_duration_since(at)));
        }
        if !self.streaming
            && let Some(until) = self.launcher_awake_until
        {
            cap(until.saturating_duration_since(now));
        }
        if self.in_controller_test {
            cap(Duration::from_millis(16));
        }
        if self.streaming {
            if self.curtain_down {
                cap(Duration::from_millis(50));
            }
            if self.streaming_input {
                if self.mouse_active {
                    cap(Duration::from_millis(25));
                }
                if self.guide_check_until.is_some_and(|until| now < until) {
                    cap(Duration::from_millis(20));
                }
            }
            if self.overlay_sampling {
                match self.overlay_sample_at {
                    Some(at) => {
                        cap(Duration::from_secs(1)
                            .saturating_sub(now.saturating_duration_since(at)));
                    }
                    None => cap(Duration::ZERO),
                }
            }
        }
        duration_to_wait_ms(wait)
    }
}

/// Decides whether the main loop should render a frame now, clearing `dirty` and `repaint_at`.
pub(super) fn should_draw_frame(
    dirty: &mut bool,
    has_input: bool,
    repaint_at: &mut Option<Instant>,
    in_controller_test: bool,
    now: Instant,
) -> bool {
    let repaint_due = repaint_at.is_some_and(|at| now >= at);
    if *dirty || has_input || repaint_due || in_controller_test {
        *dirty = false;
        *repaint_at = None;
        return true;
    }
    false
}

/// Converts a sleep duration to milliseconds for `SDL_WaitEventTimeout`, rounding sub-millisecond
/// non-zero durations up to 1 ms so timers never busy-spin for their final fraction of a ms.
pub(super) fn duration_to_wait_ms(d: Duration) -> i32 {
    if d.is_zero() {
        0
    } else {
        d.as_millis().clamp(1, i32::MAX as u128) as i32
    }
}
