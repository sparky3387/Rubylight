//! The stream's HUD: the statistics capsule, toasts and the centred prompts of a stream that
//! shows no picture (microphone only, Remote Input). They draw on `SURFACE_HUD_*`: a dark fill
//! and a hairline rim with no blur and no shadow, so they cost the stream nothing but their
//! shapes. Night-locked like the Control Center: the same inks in the night, day and OLED themes,
//! since video is under them; high contrast takes solid black and a 2 px rim.
//!
//! The capsule and the toast take no pointer and sit under the Control Center; the app decides
//! when each shows and what it says.

use egui::{
    Align2, Color32, Context, Id, Margin, Order, Rect, RichText, Shape, Stroke, StrokeKind, Ui,
    Vec2,
};

use crate::strings::tr;
use crate::theme::{obsidian_ruby as ob, regular, semibold, text};

/// The round of the statistics capsule and of a prompt.
pub const CAPSULE_RADIUS: f32 = 12.0;
/// The round of a toast.
pub const TOAST_RADIUS: f32 = 18.0;

/// The HUD's label ink and the quieter one of keys and notes. High contrast takes white for both.
pub fn inks() -> (Color32, Color32) {
    if crate::theme::high_contrast() {
        (Color32::WHITE, Color32::WHITE)
    } else {
        (ob::SURFACE_HUD_LABEL, ob::DRAWER_LABEL_SECONDARY)
    }
}

/// The round of the Micro capsule: a pill at its height.
pub const MICRO_RADIUS: f32 = 8.0;

/// The HUD surface at `rect`: Smoked Obsidian fill and 1 px hairline, nothing sampled or cast.
pub fn surface(rect: Rect, radius: f32) -> Shape {
    surface_at(rect, radius, 1.0)
}

/// [`surface`] with its fill and rim at `alpha` (0 to 1) of their own: the overlay's opacity.
/// High contrast keeps its solid black fill and 2 px rim at full opacity to preserve its >= 7:1
/// contrast floor.
pub fn surface_at(rect: Rect, radius: f32, alpha: f32) -> Shape {
    let (fill, rim, width) = if crate::theme::high_contrast() {
        (ob::GLASS_SOLID_FILL, ob::GLASS_SOLID_RIM, 2.0)
    } else {
        (
            ob::SURFACE_HUD_FILL.gamma_multiply(alpha),
            ob::SURFACE_HUD_RIM.gamma_multiply(alpha),
            1.0,
        )
    };
    Shape::Vec(vec![
        Shape::rect_filled(rect, radius, fill),
        Shape::rect_stroke(rect, radius, Stroke::new(width, rim), StrokeKind::Inside),
    ])
}

/// What `add` lays out on the HUD surface, painted under it once its size is known.
pub fn capsule<R>(ui: &mut Ui, margin: Margin, radius: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    capsule_at(ui, margin, radius, 1.0, add)
}

/// [`capsule`] on a surface at `alpha` of its own.
fn capsule_at<R>(
    ui: &mut Ui,
    margin: Margin,
    radius: f32,
    alpha: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let place = ui.painter().add(Shape::Noop);
    let frame = egui::Frame::new().inner_margin(margin).show(ui, add);
    ui.painter()
        .set(place, surface_at(frame.response.rect, radius, alpha));
    frame.inner
}

/// What the statistics capsule shows.
#[derive(Clone, Copy, Debug)]
pub enum Stats<'a> {
    /// One line: the health mark in its colour, the line, and a notice under it.
    Compact {
        mark: &'a str,
        health: [u8; 3],
        text: &'a str,
        notice: Option<&'a str>,
    },
    /// Compact's numbers without their labels: smaller, monospaced so the width holds as digits change.
    Micro {
        mark: &'a str,
        health: [u8; 3],
        text: &'a str,
        notice: Option<&'a str>,
    },
    /// The stream's name over a grid of what is measured.
    Lines {
        title: &'a str,
        lines: &'a [(String, String)],
    },
}

/// The statistics capsule in its corner. It takes no pointer and sits under the Control Center.
pub fn stats(ctx: &Context, anchor: Align2, offset: Vec2, stats: Stats<'_>) -> Rect {
    stats_at(ctx, anchor, offset, stats, 1.0, 1.0)
}

/// [`stats`] at the overlay's opacity: the surface at `panel_alpha` of its own, the inks at
/// `text_alpha` (`nightjar_policy::overlay::{panel_alpha, text_alpha}`). High contrast keeps full
/// opacity on both panel and text so its >= 7:1 contrast floor holds even at minimum overlay opacity.
pub fn stats_at(
    ctx: &Context,
    anchor: Align2,
    offset: Vec2,
    stats: Stats<'_>,
    panel_alpha: f32,
    text_alpha: f32,
) -> Rect {
    let (panel_alpha, text_alpha) = if crate::theme::high_contrast() {
        (1.0, 1.0)
    } else {
        (panel_alpha, text_alpha)
    };
    let (ink, quiet) = inks();
    let (ink, quiet) = (
        ink.gamma_multiply(text_alpha),
        quiet.gamma_multiply(text_alpha),
    );
    let micro = matches!(stats, Stats::Micro { .. });
    let (margin, radius) = if micro {
        (Margin::symmetric(7, 3), MICRO_RADIUS)
    } else {
        (Margin::symmetric(14, 10), CAPSULE_RADIUS)
    };
    egui::Area::new(Id::unique("overlay"))
        .order(Order::Background)
        .interactable(false)
        .fade_in(false)
        .anchor(anchor, offset)
        .show(ctx, |ui| {
            capsule_at(ui, margin, radius, panel_alpha, |ui| match stats {
                Stats::Micro {
                    mark,
                    health: [r, g, b],
                    text: line,
                    notice,
                } => {
                    let mono = egui::FontId::monospace(text::CAPTION - 1.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let mark_ink = Color32::from_rgb(r, g, b).gamma_multiply(text_alpha);
                        ui.label(RichText::new(mark).font(mono.clone()).color(mark_ink));
                        let line = if line.is_empty() {
                            tr("Waiting for video")
                        } else {
                            line
                        };
                        ui.label(RichText::new(line).font(mono).color(ink));
                    });
                    if let Some(notice) = notice {
                        ui.label(
                            RichText::new(notice)
                                .font(regular(text::CAPTION))
                                .color(quiet),
                        );
                    }
                }
                Stats::Compact {
                    mark,
                    health: [r, g, b],
                    text: line,
                    notice,
                } => {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(mark)
                                .font(semibold(text::LABEL))
                                .color(Color32::from_rgb(r, g, b).gamma_multiply(text_alpha)),
                        );
                        let line = if line.is_empty() {
                            tr("Waiting for video")
                        } else {
                            line
                        };
                        ui.label(RichText::new(line).font(regular(text::LABEL)).color(ink));
                    });
                    if let Some(notice) = notice {
                        ui.label(
                            RichText::new(notice)
                                .font(regular(text::CAPTION))
                                .color(quiet),
                        );
                    }
                }
                Stats::Lines { title, lines } => {
                    ui.label(
                        RichText::new(title)
                            .font(semibold(text::LABEL))
                            .color(*crate::theme::ACCENT_TEXT),
                    );
                    let div_y = ui.cursor().top() + 3.0;
                    let div_idx = ui.painter().add(Shape::Noop);
                    ui.add_space(7.0);
                    ui.spacing_mut().interact_size.y = 16.0;
                    let grid_resp = egui::Grid::new("stats")
                        .num_columns(2)
                        .spacing([16.0, 4.0])
                        .show(ui, |ui| {
                            if lines.is_empty() {
                                ui.label(RichText::new(tr("Measuring…")).color(quiet));
                                ui.end_row();
                            }
                            for (key, value) in lines {
                                ui.label(
                                    RichText::new(key).font(regular(text::CAPTION)).color(quiet),
                                );
                                ui.label(
                                    RichText::new(value)
                                        .font(semibold(text::CAPTION))
                                        .color(ink),
                                );
                                ui.end_row();
                            }
                        });
                    let x_range = grid_resp.response.rect.x_range();
                    let div_color = if crate::theme::high_contrast() {
                        ob::HC_RIM
                    } else {
                        ob::SURFACE_HUD_RIM.gamma_multiply(panel_alpha)
                    };
                    ui.painter().set(
                        div_idx,
                        Shape::hline(x_range, div_y, Stroke::new(1.0, div_color)),
                    );
                }
            });
        })
        .response
        .rect
}

/// A toast over the lower middle of the picture, above everything else.
pub fn toast(ctx: &Context, text_: &str) -> Rect {
    egui::Area::new(Id::unique("toast"))
        .order(Order::Foreground)
        .interactable(false)
        .fade_in(false)
        .anchor(Align2::CENTER_BOTTOM, egui::vec2(0.0, -40.0))
        .show(ctx, |ui| {
            ui.set_max_width((ctx.content_rect().width() - 64.0).clamp(160.0, 720.0));
            capsule(ui, Margin::symmetric(18, 10), TOAST_RADIUS, |ui| {
                ui.label(
                    RichText::new(text_)
                        .font(regular(text::LABEL))
                        .color(inks().0),
                );
            });
        })
        .response
        .rect
}

/// Between a prompt's edge and its lines.
const PROMPT_MARGIN: Margin = Margin::symmetric(24, 20);

/// A prompt in the middle of a stream without a picture: `add` lays out its lines and buttons.
pub fn prompt<R>(ctx: &Context, id: &'static str, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Area::new(Id::unique(id))
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_max_width((ctx.content_rect().width() - 64.0).clamp(160.0, 560.0));
            capsule(ui, PROMPT_MARGIN, CAPSULE_RADIUS, add)
        })
        .inner
}

/// A prompt's heading, in ruby text accent.
pub fn heading(ui: &mut Ui, text_: &str) {
    ui.label(
        RichText::new(text_)
            .font(semibold(text::TITLE))
            .color(*crate::theme::ACCENT_TEXT),
    );
}

/// A line of a prompt.
pub fn line(ui: &mut Ui, text_: &str) {
    ui.label(
        RichText::new(text_)
            .font(regular(text::BODY))
            .color(inks().0),
    );
}

/// Action emitted by the interactive AI agent HUD banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentBannerAction {
    PauseAgent,
    TakeOver,
    ToggleFeed,
    Approve,
    Deny,
    Reset,
}

/// Colors `(border, fill, rim, ink)` for the zero-blur AI agent perimeter border, badge, and feed.
fn agent_hud_palette(paused: bool) -> (Color32, Color32, Color32, Color32) {
    if crate::theme::high_contrast() {
        if paused {
            (
                ob::HC_AGENT_PAUSED_BORDER,
                ob::HC_AGENT_PAUSED_FILL,
                ob::HC_AGENT_PAUSED_RIM,
                ob::HC_AGENT_PAUSED_INK,
            )
        } else {
            (
                ob::HC_AGENT_ACTIVE_BORDER,
                ob::HC_AGENT_ACTIVE_FILL,
                ob::HC_AGENT_ACTIVE_RIM,
                ob::HC_AGENT_ACTIVE_INK,
            )
        }
    } else if paused {
        (
            ob::AGENT_PAUSED_BORDER,
            ob::AGENT_PAUSED_FILL,
            ob::AGENT_PAUSED_RIM,
            ob::AGENT_PAUSED_INK,
        )
    } else {
        (
            ob::AGENT_ACTIVE_BORDER,
            ob::AGENT_ACTIVE_FILL,
            ob::AGENT_ACTIVE_RIM,
            ob::AGENT_ACTIVE_INK,
        )
    }
}

/// Persistent zero-blur badge shown when decoding fell back to software during this stream.
pub fn sw_decode_badge(ctx: &Context, notice: &str) -> Rect {
    let (_, fill, rim, ink) = agent_hud_palette(true);
    let label = if notice.is_empty() {
        tr("Software decoding active").to_owned()
    } else {
        notice.to_owned()
    };
    egui::Area::new(Id::unique("sw-decode-badge"))
        .order(Order::Foreground)
        .interactable(false)
        .fade_in(false)
        .anchor(Align2::LEFT_BOTTOM, egui::vec2(16.0, -16.0))
        .show(ctx, |ui| {
            ui.set_max_width((ctx.content_rect().width() - 32.0).clamp(160.0, 560.0));
            let place = ui.painter().add(Shape::Noop);
            let frame = egui::Frame::new()
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        let (dot_r, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_r.center(), 3.5, rim);
                        ui.label(
                            RichText::new(label)
                                .font(semibold(text::CAPTION))
                                .color(ink),
                        );
                    });
                });
            let stroke_w = if crate::theme::high_contrast() {
                2.0
            } else {
                1.0
            };
            ui.painter().set(
                place,
                Shape::Vec(vec![
                    Shape::rect_filled(frame.response.rect, MICRO_RADIUS, fill),
                    Shape::rect_stroke(
                        frame.response.rect,
                        MICRO_RADIUS,
                        Stroke::new(stroke_w, rim),
                        StrokeKind::Inside,
                    ),
                ]),
            );
            frame.response.rect
        })
        .response
        .rect
}

/// Interactive zero-blur `AI AGENT ACTIVE` / `AI AGENT PAUSED` perimeter border, top-center
/// badge with one-click **Pause** / **Take over** controls, and toggleable last-5 actions feed.
///
/// The 2 px perimeter border is strictly `interactable(false)`; only the badge and open mini-feed
/// receive pointer events. Returns the clicked [`AgentBannerAction`], if any.
pub fn agent_banner(
    ctx: &Context,
    hud: &rubylight_native_api::mcp_ipc::AgentHudSnapshot,
    feed_open: &mut bool,
) -> Option<AgentBannerAction> {
    agent_banner_with_rect(ctx, hud, feed_open, 12.0).0
}

/// Computes the egui widget [`Id`] for an origin-scoped agent banner control
/// (`agent-banner-approve`, `agent-banner-deny`, `agent-banner-reset`,
/// `agent-banner-feed-toggle`). When `origin_scope` is `Some`, the widget ID is bound to that
/// origin so a mid-click origin switch changes the ID and prevents pointer release or keyboard
/// focus from completing an action against a different agent.
pub fn agent_banner_button_id(base: &'static str, origin_scope: Option<Id>) -> Id {
    match origin_scope {
        Some(scope) => scope.with(base),
        None => Id::unique(base),
    }
}

/// Renders [`agent_banner`] at `y_offset` logical points from the top edge and returns both the
/// emitted action and the clickable badge/feed bounding rect (excluding the 2 px perimeter border).
pub fn agent_banner_with_rect(
    ctx: &Context,
    hud: &rubylight_native_api::mcp_ipc::AgentHudSnapshot,
    feed_open: &mut bool,
    y_offset: f32,
) -> (Option<AgentBannerAction>, Option<Rect>) {
    agent_banner_with_rect_scoped(ctx, hud, feed_open, y_offset, None)
}

/// Renders [`agent_banner`] at `y_offset` logical points from the top edge while scoping
/// origin-bound button widget IDs (`Approve`, `Deny`, `Reset`, `ToggleFeed`) with `origin_scope`.
///
/// Emergency global controls (`Pause`, `Take over`) remain unscoped so a background status poll
/// switching origins can never drop an emergency stop click.
pub fn agent_banner_with_rect_scoped(
    ctx: &Context,
    hud: &rubylight_native_api::mcp_ipc::AgentHudSnapshot,
    feed_open: &mut bool,
    y_offset: f32,
    origin_scope: Option<Id>,
) -> (Option<AgentBannerAction>, Option<Rect>) {
    use rubylight_native_api::mcp_ipc::AgentState;

    if hud.state == AgentState::AwaitingApproval {
        return agent_approval_banner(ctx, y_offset, origin_scope);
    }
    if hud.state == AgentState::Killed {
        return agent_killed_banner(ctx, y_offset, origin_scope);
    }
    if !hud.active && !hud.paused {
        return (None, None);
    }
    let screen = ctx.content_rect();
    let (border_color, badge_fill, badge_rim, badge_ink) = agent_hud_palette(hud.paused);
    let label = if hud.paused {
        let secs = format!("{:.1}", hud.cooldown_remaining_ms as f32 / 1000.0);
        crate::strings::trf("AI AGENT PAUSED — Human override active ({}s)", &[&secs])
    } else {
        crate::strings::trf(
            "AI AGENT ACTIVE — Press {} to take over",
            &[&hud.takeover_hotkey],
        )
    };

    // Unmistakable zero-blur 2 px inset perimeter border, non-interactable, foreground order.
    let painter = ctx.layer_painter(egui::LayerId::new(
        Order::Foreground,
        Id::unique("agent-perimeter-border"),
    ));
    painter.rect_stroke(
        screen,
        0.0,
        Stroke::new(2.0, border_color),
        StrokeKind::Inside,
    );

    let mut action = None;
    let stroke_w = if crate::theme::high_contrast() {
        2.0
    } else {
        1.5
    };
    let rect = egui::Area::new(Id::unique("agent-banner"))
        .order(Order::Foreground)
        .interactable(true)
        .fade_in(false)
        .anchor(Align2::CENTER_TOP, egui::vec2(0.0, y_offset))
        .show(ctx, |ui| {
            ui.set_max_width((screen.width() - 32.0).clamp(260.0, 760.0));
            let place = ui.painter().add(Shape::Noop);
            let mut feed_div: Option<(egui::layers::ShapeIdx, f32)> = None;
            let frame = egui::Frame::new()
                .inner_margin(Margin::symmetric(14, 7))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let (dot_r, _) = ui.allocate_exact_size(
                                egui::vec2(10.0, 20.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().circle_filled(dot_r.center(), 4.0, border_color);
                            ui.label(
                                RichText::new(label)
                                    .font(semibold(text::LABEL))
                                    .color(badge_ink),
                            );
                            if hud.active
                                && agent_pill_button(
                                    ui,
                                    Id::unique("agent-banner-pause"),
                                    tr("Pause"),
                                    badge_ink,
                                    badge_rim,
                                )
                                .clicked()
                            {
                                action = Some(AgentBannerAction::PauseAgent);
                            }
                            if agent_pill_button(
                                ui,
                                Id::unique("agent-banner-takeover"),
                                tr("Take over"),
                                badge_ink,
                                border_color,
                            )
                            .clicked()
                            {
                                action = Some(AgentBannerAction::TakeOver);
                            }
                            let toggle_label = if *feed_open {
                                tr("Hide actions ▴")
                            } else {
                                tr("Actions ▾")
                            };
                            if agent_pill_button(
                                ui,
                                agent_banner_button_id("agent-banner-feed-toggle", origin_scope),
                                toggle_label,
                                badge_ink,
                                badge_rim,
                            )
                            .clicked()
                            {
                                *feed_open = !*feed_open;
                                action = Some(AgentBannerAction::ToggleFeed);
                            }
                        });
                        if *feed_open {
                            // Draw a custom hairline across actual content width instead of
                            // `ui.separator()` so the banner stays compact and never overlaps
                            // the top-left Stats HUD at 1280 px.
                            let div_y = ui.cursor().top() + 2.0;
                            feed_div = Some((ui.painter().add(Shape::Noop), div_y));
                            ui.add_space(5.0);
                            let recent = &hud.recent_actions;
                            if recent.is_empty() {
                                ui.label(
                                    RichText::new(tr("No recent agent actions."))
                                        .font(regular(text::CAPTION))
                                        .color(badge_ink),
                                );
                            } else {
                                let start = recent.len().saturating_sub(5);
                                for entry in recent[start..].iter().rev() {
                                    let secs = entry.timestamp_ms / 1000;
                                    let outcome = match entry.outcome {
                                        rubylight_native_api::mcp_ipc::AgentActionOutcome::Allowed => tr("ok"),
                                        rubylight_native_api::mcp_ipc::AgentActionOutcome::Denied => tr("denied"),
                                        rubylight_native_api::mcp_ipc::AgentActionOutcome::Preempted => tr("preempted"),
                                        rubylight_native_api::mcp_ipc::AgentActionOutcome::RateLimited => tr("rate-limited"),
                                        rubylight_native_api::mcp_ipc::AgentActionOutcome::Error => tr("error"),
                                    };
                                    let line = format!(
                                        "{secs}s · {} — {} [{outcome}]",
                                        entry.tool, entry.summary
                                    );
                                    ui.label(
                                        RichText::new(line)
                                            .font(regular(text::CAPTION))
                                            .color(badge_ink),
                                    );
                                }
                            }
                        }
                    });
                });
            if let Some((div_idx, div_y)) = feed_div {
                let div_color = if crate::theme::high_contrast() {
                    badge_rim
                } else {
                    badge_rim.gamma_multiply(0.45)
                };
                ui.painter().set(
                    div_idx,
                    Shape::hline(
                        (frame.response.rect.left() + 14.0)..=(frame.response.rect.right() - 14.0),
                        div_y,
                        Stroke::new(1.0, div_color),
                    ),
                );
            }
            let bg = Shape::Vec(vec![
                Shape::rect_filled(frame.response.rect, TOAST_RADIUS, badge_fill),
                Shape::rect_stroke(
                    frame.response.rect,
                    TOAST_RADIUS,
                    Stroke::new(stroke_w, badge_rim),
                    StrokeKind::Inside,
                ),
            ]);
            ui.painter().set(place, bg);
            frame.response.rect
        })
        .response
        .rect;
    (action, Some(rect))
}

fn agent_approval_banner(
    ctx: &Context,
    y_offset: f32,
    origin_scope: Option<Id>,
) -> (Option<AgentBannerAction>, Option<Rect>) {
    let screen = ctx.content_rect();
    let (border_color, badge_fill, badge_rim, badge_ink) = if crate::theme::high_contrast() {
        (
            ob::HC_AGENT_PAUSED_BORDER,
            Color32::BLACK,
            ob::HC_AGENT_PAUSED_RIM,
            Color32::WHITE,
        )
    } else {
        (
            ob::HC_AGENT_PAUSED_BORDER,
            Color32::from_rgb(0x1C, 0x13, 0x02),
            ob::AGENT_PAUSED_RIM,
            Color32::WHITE,
        )
    };
    let approve_rim = ob::HC_AGENT_ACTIVE_BORDER;

    // Non-interactable 2 px perimeter border so pointer events pass through outside the banner.
    let painter = ctx.layer_painter(egui::LayerId::new(
        Order::Foreground,
        Id::unique("agent-perimeter-border"),
    ));
    painter.rect_stroke(
        screen,
        0.0,
        Stroke::new(2.0, border_color),
        StrokeKind::Inside,
    );

    let mut action = None;
    let rect = egui::Area::new(Id::unique("agent-banner"))
        .order(Order::Foreground)
        .interactable(true)
        .fade_in(false)
        .anchor(Align2::CENTER_TOP, egui::vec2(0.0, y_offset))
        .show(ctx, |ui| {
            ui.set_max_width((screen.width() - 32.0).clamp(260.0, 760.0));
            let place = ui.painter().add(Shape::Noop);
            let frame = egui::Frame::new()
                .inner_margin(Margin::symmetric(16, 9))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            ui.label(
                                RichText::new(tr("AI AGENT REQUESTING CONTROL"))
                                    .font(semibold(text::LABEL))
                                    .color(badge_ink),
                            );
                            if agent_pill_button(
                                ui,
                                agent_banner_button_id("agent-banner-approve", origin_scope),
                                tr("Approve session"),
                                badge_ink,
                                approve_rim,
                            )
                            .clicked()
                            {
                                action = Some(AgentBannerAction::Approve);
                            }
                            if agent_pill_button(
                                ui,
                                agent_banner_button_id("agent-banner-deny", origin_scope),
                                tr("Deny"),
                                badge_ink,
                                border_color,
                            )
                            .clicked()
                            {
                                action = Some(AgentBannerAction::Deny);
                            }
                        });
                    });
                });
            let bg = Shape::Vec(vec![
                Shape::rect_filled(frame.response.rect, TOAST_RADIUS, badge_fill),
                Shape::rect_stroke(
                    frame.response.rect,
                    TOAST_RADIUS,
                    Stroke::new(2.0, badge_rim),
                    StrokeKind::Inside,
                ),
            ]);
            ui.painter().set(place, bg);
            frame.response.rect
        })
        .response
        .rect;
    (action, Some(rect))
}

fn agent_killed_banner(
    ctx: &Context,
    y_offset: f32,
    origin_scope: Option<Id>,
) -> (Option<AgentBannerAction>, Option<Rect>) {
    let screen = ctx.content_rect();
    let (border_color, badge_fill, badge_rim, badge_ink) = if crate::theme::high_contrast() {
        (
            Color32::from_rgb(0xFC, 0xA5, 0xA5),
            Color32::BLACK,
            Color32::from_rgb(0xFC, 0xA5, 0xA5),
            Color32::WHITE,
        )
    } else {
        (
            Color32::from_rgb(0xF8, 0x71, 0x71),
            Color32::from_rgb(0x1F, 0x0A, 0x0A),
            Color32::from_rgb(0xF8, 0x71, 0x71),
            Color32::WHITE,
        )
    };

    let painter = ctx.layer_painter(egui::LayerId::new(
        Order::Foreground,
        Id::unique("agent-perimeter-border"),
    ));
    painter.rect_stroke(
        screen,
        0.0,
        Stroke::new(2.0, border_color),
        StrokeKind::Inside,
    );

    let mut action = None;
    let rect = egui::Area::new(Id::unique("agent-banner"))
        .order(Order::Foreground)
        .interactable(true)
        .fade_in(false)
        .anchor(Align2::CENTER_TOP, egui::vec2(0.0, y_offset))
        .show(ctx, |ui| {
            ui.set_max_width((screen.width() - 32.0).clamp(260.0, 760.0));
            let place = ui.painter().add(Shape::Noop);
            let frame = egui::Frame::new()
                .inner_margin(Margin::symmetric(16, 9))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            ui.label(
                                RichText::new(tr("AI AGENT STOPPED — Kill switch active"))
                                    .font(semibold(text::LABEL))
                                    .color(badge_ink),
                            );
                            if agent_pill_button(
                                ui,
                                agent_banner_button_id("agent-banner-reset", origin_scope),
                                tr("Reset / Allow new request"),
                                badge_ink,
                                badge_rim,
                            )
                            .clicked()
                            {
                                action = Some(AgentBannerAction::Reset);
                            }
                        });
                    });
                });
            let bg = Shape::Vec(vec![
                Shape::rect_filled(frame.response.rect, TOAST_RADIUS, badge_fill),
                Shape::rect_stroke(
                    frame.response.rect,
                    TOAST_RADIUS,
                    Stroke::new(2.0, badge_rim),
                    StrokeKind::Inside,
                ),
            ]);
            ui.painter().set(place, bg);
            frame.response.rect
        })
        .response
        .rect;
    (action, Some(rect))
}

fn agent_pill_button(
    ui: &mut Ui,
    id: Id,
    label: &str,
    ink: Color32,
    rim: Color32,
) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(text::CAPTION), ink);
    let size = egui::vec2(galley.size().x + 16.0, (galley.size().y + 8.0).max(24.0));
    let (_, rect) = ui.allocate_space(size);
    let response = ui.interact(rect, id, egui::Sense::click());
    let fill = if response.is_pointer_button_down_on() {
        rim.gamma_multiply(0.32)
    } else if response.hovered() {
        rim.gamma_multiply(0.18)
    } else {
        Color32::TRANSPARENT
    };
    let r = rect.height() / 2.0;
    ui.painter().rect_filled(rect, r, fill);
    ui.painter()
        .rect_stroke(rect, r, Stroke::new(1.0, rim), StrokeKind::Inside);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    response
}

/// Diameter of the optional floating Control Center ruby orb, in egui points.
pub const FLOATING_ORB_DIAMETER: f32 = 40.0;
/// Margin kept between the floating ruby orb and the stream viewport edge.
pub const FLOATING_ORB_MARGIN: f32 = 16.0;
/// Pointer drag distance (in points) above which a press on the orb counts as a drag rather than
/// a click to open the Control Center.
const FLOATING_ORB_DRAG_THRESHOLD: f32 = 6.0;

/// Action returned by [`floating_orb`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatingButtonAction {
    None,
    OpenControlCenter,
}

/// Classification of a stream-window mouse event for [`FloatingOrbState::route_mouse_event`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrbMouseEvent {
    Motion { pos: egui::Pos2, buttons_down: bool },
    ButtonDown { pos: egui::Pos2, primary: bool },
    ButtonUp { pos: egui::Pos2, primary: bool },
}

/// How the stream event loop should route a mouse event while the floating orb is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrbPointerRouting {
    /// Forward the event straight to the remote stream without waking egui.
    PassToStream,
    /// Inject `egui::Event::PointerGone` + redraw to clear orb hover/tooltip, and still forward
    /// the current event to the remote stream.
    PassToStreamAndClearHover,
    /// Route the event to egui for the floating orb and consume it (do not leak to the PC).
    ConsumeInOrb,
}

/// Persistent per-stream state for the optional floating draggable Control Center orb.
#[derive(Clone, Copy, Debug)]
pub struct FloatingOrbState {
    /// Normalized anchor position inside the viewport (`0.0..=1.0` on each axis).
    pub norm_x: f32,
    pub norm_y: f32,
    /// True while the user is actively dragging the orb.
    pub dragging: bool,
    /// True from primary mouse-down on the orb until primary mouse-up (or focus loss) so fast
    /// same-frame drags never leak motion events to the stream before the next egui frame runs.
    pub pointer_down: bool,
    /// True while egui last saw the pointer hovering/pressing the orb, so leaving or hiding
    /// injects `egui::Event::PointerGone` to clear hover highlight and tooltip.
    pub hovered: bool,
    /// Set when releasing a drag snaps the orb away from the cursor so the overlay clears egui's
    /// stale hover/tooltip on the very next pass.
    pub clear_hover_after_snap: bool,
    /// Accumulated pointer movement during the current press.
    pub drag_distance: f32,
    /// Last rendered screen-space rect for mouse hit-testing in the stream event loop.
    pub last_rect: Option<Rect>,
}

impl Default for FloatingOrbState {
    fn default() -> Self {
        // Default to the upper-right edge so it stays clear of the top-left stats capsule.
        Self {
            norm_x: 1.0,
            norm_y: 0.18,
            dragging: false,
            pointer_down: false,
            hovered: false,
            clear_hover_after_snap: false,
            drag_distance: 0.0,
            last_rect: None,
        }
    }
}

impl FloatingOrbState {
    /// Computes the orb's clamped screen rect inside `viewport`.
    pub fn rect_in(&self, viewport: Rect) -> Rect {
        let min_x = viewport.left() + FLOATING_ORB_MARGIN;
        let max_x = (viewport.right() - FLOATING_ORB_MARGIN - FLOATING_ORB_DIAMETER).max(min_x);
        let min_y = viewport.top() + FLOATING_ORB_MARGIN;
        let max_y = (viewport.bottom() - FLOATING_ORB_MARGIN - FLOATING_ORB_DIAMETER).max(min_y);
        let x = egui::lerp(min_x..=max_x, self.norm_x.clamp(0.0, 1.0));
        let y = egui::lerp(min_y..=max_y, self.norm_y.clamp(0.0, 1.0));
        Rect::from_min_size(egui::pos2(x, y), Vec2::splat(FLOATING_ORB_DIAMETER))
    }

    /// Updates normalized coordinates by a pointer delta in `viewport`.
    pub fn drag_by(&mut self, delta: Vec2, viewport: Rect) {
        let usable_w =
            (viewport.width() - 2.0 * FLOATING_ORB_MARGIN - FLOATING_ORB_DIAMETER).max(1.0);
        let usable_h =
            (viewport.height() - 2.0 * FLOATING_ORB_MARGIN - FLOATING_ORB_DIAMETER).max(1.0);
        self.norm_x = (self.norm_x + delta.x / usable_w).clamp(0.0, 1.0);
        self.norm_y = (self.norm_y + delta.y / usable_h).clamp(0.0, 1.0);
        self.drag_distance += delta.length();
    }

    /// Snaps the orb cleanly to the nearest viewport edge (`left`, `right`, `top`, or `bottom`)
    /// after a drag finishes.
    pub fn snap_to_nearest_edge(&mut self) {
        let nx = self.norm_x.clamp(0.0, 1.0);
        let ny = self.norm_y.clamp(0.0, 1.0);
        let dists = [nx, 1.0 - nx, ny, 1.0 - ny];
        let mut best = 0usize;
        for i in 1..4 {
            if dists[i] < dists[best] {
                best = i;
            }
        }
        match best {
            0 => self.norm_x = 0.0,
            1 => self.norm_x = 1.0,
            2 => self.norm_y = 0.0,
            _ => self.norm_y = 1.0,
        }
    }

    /// Returns whether `point` (in egui points) lies over the orb with a small tolerance pad.
    pub fn over_orb(&self, point: egui::Pos2) -> bool {
        self.last_rect
            .is_some_and(|r| r.expand(4.0).contains(point))
    }

    /// Whether the orb is on screen with no place to hit: it was hidden, and painted again since
    /// without being laid out. Until it is, every tap on it goes to the PC.
    pub fn lost_its_place(&self, shown: bool) -> bool {
        shown && self.last_rect.is_none()
    }

    /// Pure pointer-routing decision for stream mouse events while the floating orb is visible.
    ///
    /// - Only primary `ButtonDown` inside the orb starts an orb press (`pointer_down`).
    /// - Only primary `ButtonUp` while `pointer_down || dragging` is claimed by the orb; external
    ///   releases over the orb always pass through so remote buttons never stick held down.
    /// - External drags (`Motion` with `buttons_down` while not pressing/dragging the orb) pass
    ///   straight to the stream (clearing any stale hover once).
    /// - Non-primary mouse buttons never alter `pointer_down` or `dragging` and pass through.
    /// - Moving off the orb clears `hovered` and returns [`OrbPointerRouting::PassToStreamAndClearHover`]
    ///   so the caller injects a single `egui::Event::PointerGone` to dismiss hover/tooltip.
    pub fn route_mouse_event(&mut self, event: OrbMouseEvent) -> OrbPointerRouting {
        match event {
            OrbMouseEvent::ButtonDown { pos, primary } => {
                if primary && self.over_orb(pos) {
                    self.pointer_down = true;
                    self.hovered = true;
                    OrbPointerRouting::ConsumeInOrb
                } else {
                    OrbPointerRouting::PassToStream
                }
            }
            OrbMouseEvent::ButtonUp { pos, primary } => {
                if primary && (self.pointer_down || self.dragging) {
                    self.pointer_down = false;
                    self.hovered = self.over_orb(pos);
                    OrbPointerRouting::ConsumeInOrb
                } else {
                    OrbPointerRouting::PassToStream
                }
            }
            OrbMouseEvent::Motion { pos, buttons_down } => {
                if self.pointer_down || self.dragging {
                    self.hovered = true;
                    return OrbPointerRouting::ConsumeInOrb;
                }
                if buttons_down {
                    if self.hovered {
                        self.hovered = false;
                        return OrbPointerRouting::PassToStreamAndClearHover;
                    }
                    return OrbPointerRouting::PassToStream;
                }
                if self.over_orb(pos) {
                    self.hovered = true;
                    OrbPointerRouting::ConsumeInOrb
                } else if self.hovered {
                    self.hovered = false;
                    OrbPointerRouting::PassToStreamAndClearHover
                } else {
                    OrbPointerRouting::PassToStream
                }
            }
        }
    }

    /// Resets press/drag/hover state when the orb hides, loses focus, or the pointer leaves the
    /// window. Returns `true` if egui had active hover/drag state and needs `Event::PointerGone`.
    pub fn reset_interaction(&mut self) -> bool {
        let had_state =
            self.hovered || self.pointer_down || self.dragging || self.clear_hover_after_snap;
        self.hovered = false;
        self.pointer_down = false;
        self.dragging = false;
        self.drag_distance = 0.0;
        self.clear_hover_after_snap = false;
        had_state
    }
}

/// Pure visibility predicate for the optional floating stream overlay button.
///
/// Auto-hides when disabled, in Captured (relative) mouse mode on desktops, when the stream window
/// loses focus, while the Control Center or launch curtain is open, or in microphone-only mode.
pub fn floating_button_visible(
    enabled: bool,
    captured_relative_mouse: bool,
    focused: bool,
    menu_visible: bool,
    curtain_down: bool,
    mic_only: bool,
) -> bool {
    floating_button_visible_for(
        false,
        enabled,
        captured_relative_mouse,
        focused,
        menu_visible,
        curtain_down,
        mic_only,
    )
}

/// [`floating_button_visible`] with touch-device awareness: on touch devices (iOS/iPadOS), the
/// orb stays visible during captured/relative streams so players can always open Control Center.
pub fn floating_button_visible_for(
    touch_device: bool,
    enabled: bool,
    captured_relative_mouse: bool,
    focused: bool,
    menu_visible: bool,
    curtain_down: bool,
    mic_only: bool,
) -> bool {
    enabled
        && (touch_device || !captured_relative_mouse)
        && focused
        && !menu_visible
        && !curtain_down
        && !mic_only
}

/// How far below the fold the stats stand there: under the orb, clear of the shoulder buttons.
pub const LOWER_PANE_STATS: f32 = 92.0;

/// The orb's place in the pane below iPhone Duo's fold, as parts of that pane: in the middle at the
/// top, between the on-screen controller's triggers instead of over them.
const LOWER_PANE_ORB: (f32, f32) = (0.5, 0.06);

/// The orb's place on iPhone Duo held sideways: below a game's corner map, in the gap the on-screen
/// controller leaves between its right bumper and face buttons.
const SIDEWAYS_ORB: (f32, f32) = (1.0, 0.41);

/// Where the orb rests on iPhone Duo until the player drags it.
fn duo_orb_place(screen: Rect, below_fold: bool) -> (f32, f32) {
    let usual = FloatingOrbState::default();
    if below_fold {
        LOWER_PANE_ORB
    } else if screen.width() > screen.height() {
        SIDEWAYS_ORB
    } else {
        (usual.norm_x, usual.norm_y)
    }
}

/// The orb's `rect`, moved up or down out of the `camera`'s corner.
fn clear_of_camera(rect: Rect, camera: Option<Rect>) -> Rect {
    let Some(camera) = camera.filter(|camera| camera.intersects(rect)) else {
        return rect;
    };
    let y = if camera.top() > 0.0 {
        camera.top() - rect.height()
    } else {
        camera.bottom()
    };
    Rect::from_min_size(egui::pos2(rect.left(), y), rect.size())
}

/// Draws the subtle translucent ruby Control Center orb over the stream (zero blur, zero shadow)
/// and handles drag-to-edge snapping and click-to-open.
pub fn floating_orb(ctx: &Context, state: &mut FloatingOrbState) -> FloatingButtonAction {
    let screen = ctx.content_rect();
    let mut viewport = super::safe_area::safe_area(ctx).inset_rect(screen);
    if let Some(duo) = super::safe_area::duo(ctx) {
        // Standing half open: with the controls, off the picture above the fold.
        let pane = duo.lower_pane(screen);
        if let Some(pane) = pane {
            viewport = viewport.intersect(pane);
        }
        // Where the player dragged it, it stays; otherwise it follows the phone's posture.
        let usual = FloatingOrbState::default();
        let at = (state.norm_x, state.norm_y);
        if !state.dragging
            && [(usual.norm_x, usual.norm_y), LOWER_PANE_ORB, SIDEWAYS_ORB].contains(&at)
        {
            (state.norm_x, state.norm_y) = duo_orb_place(screen, pane.is_some());
        }
    }
    // iPhone Duo's outer screen: iOS keeps the whole side with the camera free, which held the orb
    // off that edge. It may stand there, above or below the camera.
    let camera = super::safe_area::outer_camera(ctx, screen);
    if camera.is_some() {
        (viewport.min.x, viewport.max.x) = (screen.left(), screen.right());
    }
    let rect = clear_of_camera(state.rect_in(viewport), camera);
    let mut action = FloatingButtonAction::None;

    egui::Area::new(Id::unique("floating-stream-button"))
        .order(Order::Middle)
        .interactable(true)
        .fade_in(false)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            let (btn_rect, response) = ui.allocate_exact_size(
                Vec2::splat(FLOATING_ORB_DIAMETER),
                egui::Sense::click_and_drag(),
            );
            state.last_rect = Some(btn_rect);
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, tr("Control Center"))
            });
            let hovered = response.hovered() || state.dragging;
            if response.drag_started() {
                state.dragging = true;
                state.drag_distance = 0.0;
            }
            if response.dragged() {
                state.dragging = true;
                state.drag_by(response.drag_delta(), viewport);
                ctx.request_repaint();
            }
            if response.drag_stopped() {
                let was_drag = state.drag_distance >= FLOATING_ORB_DRAG_THRESHOLD;
                state.dragging = false;
                state.pointer_down = false;
                if was_drag {
                    state.snap_to_nearest_edge();
                    let snapped = clear_of_camera(state.rect_in(viewport), camera);
                    state.last_rect = Some(snapped);
                    let still_over = ctx
                        .input(|i| i.pointer.latest_pos())
                        .is_some_and(|p| snapped.expand(4.0).contains(p));
                    if !still_over {
                        state.hovered = false;
                        state.clear_hover_after_snap = true;
                    }
                } else {
                    action = FloatingButtonAction::OpenControlCenter;
                }
                state.drag_distance = 0.0;
                ctx.request_repaint();
            } else if response.clicked() && state.drag_distance < FLOATING_ORB_DRAG_THRESHOLD {
                state.pointer_down = false;
                action = FloatingButtonAction::OpenControlCenter;
            }

            let radius = FLOATING_ORB_DIAMETER / 2.0;
            let center = btn_rect.center();
            let high = crate::theme::high_contrast();
            let (fill, rim, glyph_ink) = if high {
                (ob::GLASS_SOLID_FILL, Color32::WHITE, Color32::WHITE)
            } else {
                let fill_alpha = if hovered { 0.94 } else { 0.76 };
                let rim_alpha = if hovered { 0.96 } else { 0.78 };
                (
                    crate::theme::MOON.gamma_multiply(fill_alpha),
                    Color32::WHITE.gamma_multiply(rim_alpha),
                    Color32::WHITE.gamma_multiply(if hovered { 1.0 } else { 0.95 }),
                )
            };
            let painter = ui.painter();
            if !high {
                // Subtle dark outer separation hairline keeps the orb legible over bright skies.
                painter.circle_stroke(
                    center,
                    radius + 0.5,
                    Stroke::new(1.0, Color32::from_black_alpha(120)),
                );
            }
            painter.circle_filled(center, radius, fill);
            painter.circle_stroke(center, radius - 0.75, Stroke::new(1.5, rim));
            // Three crisp horizontal menu bars inside the ruby orb.
            let bar_w = 14.0;
            let bar_stroke = Stroke::new(2.0, glyph_ink);
            for dy in [-4.5f32, 0.0, 4.5] {
                painter.line_segment(
                    [
                        egui::pos2(center.x - bar_w / 2.0, center.y + dy),
                        egui::pos2(center.x + bar_w / 2.0, center.y + dy),
                    ],
                    bar_stroke,
                );
            }
            response.on_hover_text(tr("Control Center"));
        });

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{self, Look};

    /// The stream's HUD over a white frame, as the app draws it: the capsule, a toast and a prompt.
    fn frame(
        look: Look,
        compact: bool,
    ) -> (Vec<(String, Color32)>, crate::shot::Canvas, [Rect; 3]) {
        theme::own_look(look);
        let ctx = Context::default();
        theme::apply(&ctx);
        theme::set_over_video(&ctx, true);
        let lines = vec![
            ("Video".to_owned(), "2560x1440 · 120 FPS · HEVC".to_owned()),
            ("Video encoder".to_owned(), "62%".to_owned()),
        ];
        let mut rects = [Rect::NOTHING; 3];
        let (mut shapes, mut textures) = (Vec::new(), egui::TexturesDelta::default());
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 800.0),
                )),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                let ctx = ui.ctx().clone();
                ui.painter()
                    .rect_filled(ctx.content_rect(), 0, Color32::WHITE);
                let what = if compact {
                    Stats::Compact {
                        mark: "●",
                        health: [0x69, 0xdb, 0x7c],
                        text: "120 FPS · 4 ms",
                        notice: Some("The PC lowered the bitrate"),
                    }
                } else {
                    Stats::Lines {
                        title: "Open World · Living Room PC",
                        lines: &lines,
                    }
                };
                rects[0] = stats(&ctx, Align2::LEFT_TOP, egui::vec2(16.0, 16.0), what);
                rects[1] = toast(&ctx, "The game started at 1920×1080.");
                prompt(&ctx, "prompt-test", |ui| {
                    heading(ui, "Remote Input connected");
                    line(ui, "Keyboard, mouse and controllers control the PC.");
                    // The surface reaches the margin past its lines.
                    rects[2] = ui.min_rect() + PROMPT_MARGIN;
                });
            });
            textures.append(output.textures_delta);
            shapes = output.shapes;
        }
        let mut inks = Vec::new();
        fn walk(shape: &Shape, out: &mut Vec<(String, Color32)>) {
            match shape {
                Shape::Vec(list) => list.iter().for_each(|shape| walk(shape, out)),
                Shape::Text(text) => {
                    let ink = text
                        .override_text_color
                        .or_else(|| {
                            text.galley
                                .job
                                .sections
                                .first()
                                .map(|section| section.format.color)
                        })
                        .unwrap_or(text.fallback_color);
                    out.push((text.galley.text().to_owned(), ink));
                }
                _ => {}
            }
        }
        shapes
            .iter()
            .for_each(|clipped| walk(&clipped.shape, &mut inks));
        let primitives = ctx.tessellate(shapes, 1.0);
        let mut canvas = crate::shot::Canvas::new(1280, 800);
        canvas.update_textures(&textures);
        canvas.paint(&primitives, 1.0);
        textures.clear();
        theme::own_palette();
        (inks, canvas, rects)
    }

    /// The pixel just inside a surface's top edge, at its middle: its fill over the white frame.
    fn fill(canvas: &crate::shot::Canvas, rect: Rect) -> [f32; 4] {
        canvas.pixel(rect.center().x as usize, rect.top() as usize + 4)
    }

    fn luminance(ink: Color32) -> f32 {
        (0.2126 * f32::from(ink.r()) + 0.7152 * f32::from(ink.g()) + 0.0722 * f32::from(ink.b()))
            / 255.0
    }

    /// The capsule, the toast and the prompt: dark with light text over a white frame in the
    /// night, day and OLED themes alike, never a light panel or dark text.
    #[test]
    fn every_hud_surface_is_night_in_every_theme() {
        for compact in [false, true] {
            let (night, night_canvas, rects) = frame(Look::Night, compact);
            assert!(
                night.len() >= 5,
                "the capsule, the toast and the prompt all drew: {night:?}"
            );
            for (text, ink) in &night {
                assert!(
                    luminance(*ink) > 0.45,
                    "‘{text}’ is light on the dark HUD: {ink:?}"
                );
            }
            for (name, rect) in ["capsule", "toast", "prompt"].into_iter().zip(rects) {
                let seen = fill(&night_canvas, rect);
                assert!(
                    seen[..3].iter().all(|c| *c < 0.3),
                    "the {name} is dark over a white frame: {seen:?}"
                );
            }
            for look in [Look::Day, Look::Oled] {
                let (inks, canvas, same) = frame(look, compact);
                assert_eq!(inks, night, "{look:?}: the HUD keeps its night inks");
                for (name, rect) in ["capsule", "toast", "prompt"].into_iter().zip(same) {
                    let (a, b) = (fill(&canvas, rect), fill(&night_canvas, rect));
                    assert!(
                        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.004),
                        "{look:?}: the {name} is night's: {a:?} / {b:?}"
                    );
                }
            }
        }
    }

    /// High contrast: solid black, white text and a 2 px rim on each HUD surface.
    #[test]
    fn every_hud_surface_is_solid_black_with_a_rim_in_high_contrast() {
        let (inks, canvas, rects) = frame(Look::HighContrast, false);
        assert!(
            inks.iter()
                .filter(|(text, _)| text != "Open World · Living Room PC"
                    && text != "Remote Input connected")
                .all(|(_, ink)| *ink == Color32::WHITE),
            "{inks:?}"
        );
        for (name, rect) in ["capsule", "toast", "prompt"].into_iter().zip(rects) {
            let inside = fill(&canvas, rect);
            assert!(
                inside[..3].iter().all(|c| *c < 0.004),
                "the {name} is solid black: {inside:?}"
            );
            let rim = canvas.pixel(rect.center().x as usize, rect.top() as usize + 1);
            assert!(
                rim[..3].iter().all(|c| *c > 0.5),
                "the {name} has its rim: {rim:?}"
            );
        }
    }

    fn contrast_ratio(fg: Color32, bg: [f32; 4]) -> f32 {
        fn linear(c: f32) -> f32 {
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        let l1 = 0.2126 * linear(f32::from(fg.r()) / 255.0)
            + 0.7152 * linear(f32::from(fg.g()) / 255.0)
            + 0.0722 * linear(f32::from(fg.b()) / 255.0);
        let l2 = 0.2126 * linear(bg[0]) + 0.7152 * linear(bg[1]) + 0.0722 * linear(bg[2]);
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// High contrast keeps its solid black panel, 2 px rim, pure white text, and >= 7:1 contrast
    /// floor over a white frame even when overlay opacity is turned down to 20%.
    #[test]
    fn high_contrast_hud_preserves_contrast_floor_at_minimum_opacity() {
        let min_panel =
            nightjar_policy::overlay::panel_alpha(*nightjar_policy::overlay::OPACITY.start());
        let min_text =
            nightjar_policy::overlay::text_alpha(*nightjar_policy::overlay::OPACITY.start());

        // Non-high-contrast does fade when overlay opacity is lowered.
        theme::own_look(Look::Night);
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(120.0, 32.0));
        let Shape::Vec(night_shapes) = surface_at(rect, CAPSULE_RADIUS, min_panel) else {
            panic!("fill and rim")
        };
        let Shape::Rect(night_fill) = &night_shapes[0] else {
            panic!("rect fill")
        };
        assert!(
            night_fill.fill.a() < ob::SURFACE_HUD_FILL.a(),
            "Night HUD fades at minimum opacity"
        );

        // High contrast stays opaque on surface_at directly and through stats_at for Micro/Compact/Lines.
        theme::own_look(Look::HighContrast);
        let Shape::Vec(hc_shapes) = surface_at(rect, CAPSULE_RADIUS, min_panel) else {
            panic!("fill and rim")
        };
        let Shape::Rect(hc_fill) = &hc_shapes[0] else {
            panic!("rect fill")
        };
        let Shape::Rect(hc_rim) = &hc_shapes[1] else {
            panic!("rect rim")
        };
        assert_eq!(
            hc_fill.fill,
            ob::GLASS_SOLID_FILL,
            "High Contrast fill ignores opacity reduction"
        );
        assert_eq!(
            hc_rim.stroke.color,
            ob::GLASS_SOLID_RIM,
            "High Contrast rim ignores opacity reduction"
        );

        let lines = vec![("Video".to_owned(), "2560x1440 · 120 FPS".to_owned())];
        for kind in 0..3 {
            let ctx = Context::default();
            theme::apply(&ctx);
            theme::set_over_video(&ctx, true);
            let mut capsule_rect = Rect::NOTHING;
            let (mut shapes, mut textures) = (Vec::new(), egui::TexturesDelta::default());
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 200.0),
                    )),
                    ..Default::default()
                };
                let output = ctx.run_ui(input, |ui| {
                    let ctx = ui.ctx().clone();
                    ui.painter()
                        .rect_filled(ctx.content_rect(), 0, Color32::WHITE);
                    let what = match kind {
                        0 => Stats::Micro {
                            mark: "●",
                            health: [0x69, 0xdb, 0x7c],
                            text: "120 · 8ms · 0%",
                            notice: None,
                        },
                        1 => Stats::Compact {
                            mark: "●",
                            health: [0x69, 0xdb, 0x7c],
                            text: "120 FPS · 8 ms RTT · 0% loss",
                            notice: None,
                        },
                        _ => Stats::Lines {
                            title: "Stream",
                            lines: &lines,
                        },
                    };
                    capsule_rect = stats_at(
                        &ctx,
                        Align2::LEFT_TOP,
                        egui::vec2(16.0, 16.0),
                        what,
                        min_panel,
                        min_text,
                    );
                });
                textures.append(output.textures_delta);
                shapes = output.shapes;
            }
            let mut inks = Vec::new();
            fn walk(shape: &Shape, out: &mut Vec<(String, Color32)>) {
                match shape {
                    Shape::Vec(list) => list.iter().for_each(|shape| walk(shape, out)),
                    Shape::Text(text) => {
                        let ink = text
                            .override_text_color
                            .or_else(|| {
                                text.galley
                                    .job
                                    .sections
                                    .first()
                                    .map(|section| section.format.color)
                            })
                            .unwrap_or(text.fallback_color);
                        out.push((text.galley.text().to_owned(), ink));
                    }
                    _ => {}
                }
            }
            shapes
                .iter()
                .for_each(|clipped| walk(&clipped.shape, &mut inks));
            let primitives = ctx.tessellate(shapes, 1.0);
            let mut canvas = crate::shot::Canvas::new(640, 200);
            canvas.update_textures(&textures);
            canvas.paint(&primitives, 1.0);
            textures.clear();

            // Sample inside the capsule's left padding (past the 2 px rim) over the white background.
            let inside = canvas.pixel(
                capsule_rect.left() as usize + 3,
                capsule_rect.center().y as usize,
            );
            assert!(
                inside[..3].iter().all(|c| *c < 0.004),
                "mode {kind} stays solid black over white frame: {inside:?}"
            );
            let rim = canvas.pixel(
                capsule_rect.center().x as usize,
                capsule_rect.top() as usize + 1,
            );
            assert!(
                rim[..3].iter().all(|c| *c > 0.5),
                "mode {kind} keeps its 2 px rim: {rim:?}"
            );
            for (text, ink) in &inks {
                if text == "●" || text == "Stream" {
                    continue;
                }
                assert_eq!(
                    *ink,
                    Color32::WHITE,
                    "mode {kind} ‘{text}’ keeps full-opacity white ink"
                );
                assert!(
                    contrast_ratio(*ink, inside) >= 7.0,
                    "mode {kind} ‘{text}’ preserves >= 7:1 contrast"
                );
            }
        }
        theme::own_palette();
    }

    /// The HUD is shapes only: nothing samples the picture and nothing is cast around it.
    #[test]
    fn the_hud_has_no_blur_and_no_shadow() {
        use crate::ui::design_tokens as tokens;
        assert_eq!(
            (tokens::SURFACE_HUD_BLUR, tokens::SURFACE_HUD_SHADOW_BLUR),
            (0.0, 0.0)
        );
        let Shape::Vec(shapes) = surface(
            Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 40.0)),
            CAPSULE_RADIUS,
        ) else {
            panic!("a fill and a rim")
        };
        assert_eq!(shapes.len(), 2);
        assert!(shapes.iter().all(|shape| matches!(shape, Shape::Rect(rect) if rect.blur_width == 0.0 && rect.brush.is_none())));
    }

    #[test]
    fn floating_button_visibility_hides_in_captured_mode_and_unfocused() {
        assert!(floating_button_visible(
            true, false, true, false, false, false
        ));
        assert!(
            !floating_button_visible(false, false, true, false, false, false),
            "disabled"
        );
        assert!(
            !floating_button_visible(true, true, true, false, false, false),
            "captured relative mouse"
        );
        assert!(
            !floating_button_visible(true, false, false, false, false, false),
            "unfocused"
        );
        assert!(
            !floating_button_visible(true, false, true, true, false, false),
            "Control Center open"
        );
        assert!(
            !floating_button_visible(true, false, true, false, true, false),
            "launch curtain down"
        );
        assert!(
            !floating_button_visible(true, false, true, false, false, true),
            "mic only"
        );
    }

    /// Held sideways, open or folded, the orb clears the on-screen controller's right bumper above
    /// it and B below it.
    #[test]
    fn the_orb_on_a_sideways_duo_stands_clear_of_the_onscreen_controller() {
        use nightjar_policy::onscreen_pad::{ControlId, PadBounds, PadLayout};
        let layout = PadLayout::default_landscape();
        for size in [egui::vec2(951.0, 669.0), egui::vec2(678.0, 466.0)] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
            let (norm_x, norm_y) = duo_orb_place(screen, false);
            let orb = FloatingOrbState {
                norm_x,
                norm_y,
                ..Default::default()
            }
            .rect_in(screen);
            let bounds = PadBounds {
                x: 0.0,
                y: 0.0,
                w: size.x,
                h: size.y,
            };
            let rect = |id| {
                let (x, y, w, h) = bounds.control_rect(id, layout.controls[&id], 1.0);
                Rect::from_center_size(egui::pos2(x, y), egui::vec2(w, h))
            };
            assert!(!orb.intersects(rect(ControlId::Rb)), "{size:?}: {orb:?}");
            // B is the right third of the face buttons' middle row.
            let face = rect(ControlId::FaceCluster);
            let b = Rect::from_min_max(
                face.min + face.size() * egui::vec2(0.66, 0.33),
                face.max - face.size() * egui::vec2(0.0, 0.33),
            );
            assert!(!orb.intersects(b), "{size:?}: {orb:?} {b:?}");
        }
        assert_eq!(
            duo_orb_place(
                Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(669.0, 951.0)),
                true
            ),
            LOWER_PANE_ORB
        );
    }

    #[test]
    fn floating_orb_drags_and_snaps_to_nearest_edge() {
        let vp = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut orb = FloatingOrbState::default();
        let initial = orb.rect_in(vp);
        assert!((initial.right() - (1280.0 - FLOATING_ORB_MARGIN)).abs() < 1.0);

        // Drag near the left edge and release -> snaps to left edge (norm_x == 0.0).
        orb.norm_x = 0.08;
        orb.norm_y = 0.45;
        orb.snap_to_nearest_edge();
        assert_eq!(orb.norm_x, 0.0);
        assert!((orb.norm_y - 0.45).abs() < 1e-4);

        // Drag near the bottom edge -> snaps to bottom (norm_y == 1.0).
        orb.norm_x = 0.5;
        orb.norm_y = 0.94;
        orb.snap_to_nearest_edge();
        assert_eq!(orb.norm_y, 1.0);

        // Clicking the rendered orb triggers OpenControlCenter.
        let ctx = Context::default();
        theme::apply(&ctx);
        let mut orb = FloatingOrbState::default();
        let target = orb.rect_in(vp).center();
        let mut action = FloatingButtonAction::None;
        for (idx, events) in [
            vec![],
            vec![egui::Event::PointerMoved(target)],
            vec![egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            vec![egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        ]
        .into_iter()
        .enumerate()
        {
            let input = egui::RawInput {
                screen_rect: Some(vp),
                time: Some(idx as f64 * 0.05),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let a = floating_orb(ui.ctx(), &mut orb);
                if a != FloatingButtonAction::None {
                    action = a;
                }
            });
            out.textures_delta.clear();
        }
        assert_eq!(action, FloatingButtonAction::OpenControlCenter);
    }

    #[test]
    fn floating_orb_pointer_routing_handles_hover_external_drag_right_click_and_reset() {
        let vp = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut orb = FloatingOrbState::default();
        let rect = orb.rect_in(vp);
        orb.last_rect = Some(rect);
        let inside = rect.center();
        let outside = egui::pos2(100.0, 100.0);

        // 1. Hover enter consumes motion; hover leave clears hover once and passes to stream.
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::Motion {
                pos: inside,
                buttons_down: false
            }),
            OrbPointerRouting::ConsumeInOrb
        );
        assert!(orb.hovered);
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::Motion {
                pos: outside,
                buttons_down: false
            }),
            OrbPointerRouting::PassToStreamAndClearHover
        );
        assert!(!orb.hovered);
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::Motion {
                pos: outside,
                buttons_down: false
            }),
            OrbPointerRouting::PassToStream
        );

        // 2. External drag crossing over the orb and releasing on top of it NEVER swallows
        // mouse-up or hijacks motion.
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::Motion {
                pos: inside,
                buttons_down: true
            }),
            OrbPointerRouting::PassToStream
        );
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::ButtonUp {
                pos: inside,
                primary: true
            }),
            OrbPointerRouting::PassToStream
        );
        assert!(!orb.pointer_down && !orb.dragging);

        // 3. Non-primary (right) click over orb passes through idle AND does not corrupt
        // pointer_down during an active orb drag.
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::ButtonDown {
                pos: inside,
                primary: false
            }),
            OrbPointerRouting::PassToStream
        );
        assert!(!orb.pointer_down);
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::ButtonDown {
                pos: inside,
                primary: true
            }),
            OrbPointerRouting::ConsumeInOrb
        );
        assert!(orb.pointer_down);
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::ButtonDown {
                pos: inside,
                primary: false
            }),
            OrbPointerRouting::PassToStream
        );
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::ButtonUp {
                pos: inside,
                primary: false
            }),
            OrbPointerRouting::PassToStream
        );
        assert!(
            orb.pointer_down,
            "right-click must not clear active primary orb drag"
        );
        assert_eq!(
            orb.route_mouse_event(OrbMouseEvent::Motion {
                pos: outside,
                buttons_down: true
            }),
            OrbPointerRouting::ConsumeInOrb
        );

        // 4. Focus loss / mouse leave mid-drag clears pointer_down, dragging, drag_distance,
        // and hover, signaling PointerGone exactly once.
        orb.dragging = true;
        orb.drag_distance = 42.0;
        assert!(orb.reset_interaction());
        assert!(!orb.pointer_down && !orb.dragging && !orb.hovered);
        assert_eq!(orb.drag_distance, 0.0);
        assert!(!orb.reset_interaction());
    }

    #[test]
    fn floating_orb_post_drag_snap_away_requests_hover_clear() {
        let vp = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let ctx = Context::default();
        theme::apply(&ctx);
        let mut orb = FloatingOrbState::default();
        let start = orb.rect_in(vp).center();
        let mid = egui::pos2(920.0, 360.0); // closer to right edge -> snaps back to right edge away from mid

        for (idx, events) in [
            vec![],
            vec![egui::Event::PointerMoved(start)],
            vec![egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            vec![egui::Event::PointerMoved(mid)],
            vec![egui::Event::PointerButton {
                pos: mid,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        ]
        .into_iter()
        .enumerate()
        {
            let input = egui::RawInput {
                screen_rect: Some(vp),
                time: Some(idx as f64 * 0.05),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                floating_orb(ui.ctx(), &mut orb);
            });
            out.textures_delta.clear();
        }
        assert!(!orb.dragging);
        assert!(!orb.hovered);
        assert!(
            orb.clear_hover_after_snap,
            "snapping away from cursor must schedule PointerGone"
        );
        assert!(
            !orb.over_orb(mid),
            "last_rect must reflect snapped position immediately"
        );
    }

    /// Hidden (the focus went for a moment, as folding does) and shown again, the orb takes no tap
    /// until it is laid out once more: the overlay has to run for it.
    #[test]
    fn an_orb_shown_again_has_to_be_laid_out_to_take_taps() {
        let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(951.0, 669.0));
        let ctx = Context::default();
        let mut orb = FloatingOrbState::default();
        let lay_out = |orb: &mut FloatingOrbState| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                floating_orb(ui.ctx(), orb);
            });
            out.textures_delta.clear();
        };
        // egui places a new area right from its second frame.
        lay_out(&mut orb);
        lay_out(&mut orb);
        let at = orb.last_rect.expect("drawn").center();
        assert!(!orb.lost_its_place(true) && orb.over_orb(at));
        orb.last_rect = None;
        assert!(!orb.lost_its_place(false), "hidden, it needs no place");
        assert!(orb.lost_its_place(true) && !orb.over_orb(at));
        lay_out(&mut orb);
        assert!(!orb.lost_its_place(true) && orb.over_orb(at));
    }

    /// iPhone Duo's outer screen: the orb reaches both sides whichever way around the phone is held,
    /// and never stands on the camera.
    #[test]
    fn on_the_outer_screen_the_orb_reaches_the_cameras_side() {
        use crate::ui::safe_area::{Duo, MobileContext, SafeAreaInsets, set_mobile_context};
        let sideways = egui::vec2(678.0, 466.0);
        for (size, left, right, camera) in [
            (sideways, 84.0, 0.0, egui::pos2(42.0, 42.0)),
            (sideways, 0.0, 84.0, egui::pos2(636.0, 424.0)),
            (egui::vec2(466.0, 678.0), 0.0, 84.0, egui::pos2(424.0, 42.0)),
        ] {
            let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), size);
            let safe = SafeAreaInsets {
                left,
                right,
                bottom: 34.0,
                ..SafeAreaInsets::ZERO
            };
            for (x, y) in [
                (0.0, 0.0),
                (0.0, 0.5),
                (0.0, 1.0),
                (1.0, 0.0),
                (1.0, 0.5),
                (1.0, 1.0),
            ] {
                let ctx = Context::default();
                set_mobile_context(
                    &ctx,
                    MobileContext {
                        safe,
                        duo: Some(Duo::default()),
                        ..MobileContext::default()
                    },
                );
                let mut orb = FloatingOrbState {
                    norm_x: x,
                    norm_y: y,
                    ..FloatingOrbState::default()
                };
                for _ in 0..2 {
                    let input = egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    };
                    let mut out = ctx.run_ui(input, |ui| {
                        floating_orb(ui.ctx(), &mut orb);
                    });
                    out.textures_delta.clear();
                }
                let at = orb.last_rect.expect("drawn");
                let gap = if x == 0.0 {
                    at.left()
                } else {
                    size.x - at.right()
                };
                assert!(
                    (gap - FLOATING_ORB_MARGIN).abs() < 1.0,
                    "{size:?} {x} {y}: {at:?}"
                );
                assert!(
                    !Rect::from_center_size(camera, Vec2::splat(80.0)).intersects(at),
                    "{size:?} {x} {y}: {at:?}"
                );
                assert!(screen.contains_rect(at), "{at:?}");
            }
        }
    }

    /// iPhone Duo: half open the orb stands below the fold, between the triggers; flat, it returns.
    #[test]
    fn on_a_half_open_duo_the_orb_stands_below_the_fold() {
        use crate::ui::safe_area::{Duo, MobileContext, set_mobile_context};
        let screen = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(669.0, 951.0));
        let fold = Rect::from_min_size(egui::pos2(0.0, 455.5), egui::vec2(669.0, 40.0));
        let ctx = Context::default();
        let mut orb = FloatingOrbState::default();
        let mut place = |fold: Option<Rect>| {
            set_mobile_context(
                &ctx,
                MobileContext {
                    duo: Some(Duo {
                        fold,
                        ..Duo::default()
                    }),
                    ..MobileContext::default()
                },
            );
            // egui learns a new area's size in its first frame and places it right from the second.
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    floating_orb(ui.ctx(), &mut orb);
                });
                out.textures_delta.clear();
            }
            orb.last_rect.expect("drawn")
        };
        let half = place(Some(fold));
        assert!(
            half.top() > fold.bottom() && (half.center().x - 334.5).abs() < 2.0,
            "{half:?}"
        );
        let flat = place(None);
        assert!(flat.top() < fold.top() && flat.right() > 600.0, "{flat:?}");
    }

    #[test]
    fn agent_banner_renders_only_when_active_or_paused_with_zero_blur() {
        use rubylight_native_api::mcp_ipc::{
            AgentActionEntry, AgentActionOutcome, AgentHudSnapshot, AgentState,
            DEFAULT_PANIC_HOTKEY,
        };

        let ctx = Context::default();
        theme::own_look(Look::Night);
        theme::apply(&ctx);
        theme::set_over_video(&ctx, true);

        let idle = AgentHudSnapshot {
            enabled: true,
            active: false,
            paused: false,
            state: AgentState::Idle,
            takeover_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
            cooldown_remaining_ms: 0,
            recent_actions: Vec::new(),
        };
        let mut feed_open = false;
        let mut shown = None;
        let mut out_idle = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 720.0),
                )),
                ..Default::default()
            },
            |ui| {
                shown = agent_banner_with_rect(ui.ctx(), &idle, &mut feed_open, 12.0).1;
            },
        );
        out_idle.textures_delta.clear();
        assert!(shown.is_none(), "idle agent must not draw banner");

        let active = AgentHudSnapshot {
            active: true,
            state: AgentState::Active,
            recent_actions: (0..6)
                .map(|i| AgentActionEntry {
                    timestamp_ms: (i + 1) * 1000,
                    tool: format!("tool_{i}"),
                    summary: format!("step {i}"),
                    outcome: AgentActionOutcome::Allowed,
                })
                .collect(),
            ..idle.clone()
        };
        let mut active_shapes = Vec::new();
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    shown = agent_banner_with_rect(ui.ctx(), &active, &mut feed_open, 12.0).1;
                },
            );
            out.textures_delta.clear();
            active_shapes = out.shapes;
        }
        assert!(shown.is_some(), "active agent must draw banner");
        let mut saw_border = false;
        let mut saw_label = false;
        let mut saw_blur = false;
        let mut saw_ruby_border = false;
        fn walk(
            shape: &Shape,
            saw_border: &mut bool,
            saw_label: &mut bool,
            saw_blur: &mut bool,
            saw_ruby_border: &mut bool,
        ) {
            match shape {
                Shape::Vec(v) => v
                    .iter()
                    .for_each(|s| walk(s, saw_border, saw_label, saw_blur, saw_ruby_border)),
                Shape::Rect(r) => {
                    if r.blur_width > 0.0 {
                        *saw_blur = true;
                    }
                    if r.rect.width() >= 1279.0 && r.rect.height() >= 719.0 && r.stroke.width == 2.0
                    {
                        *saw_border = true;
                        if r.stroke.color == ob::RUBY_FILL {
                            *saw_ruby_border = true;
                        }
                    }
                }
                Shape::Text(t) if t.galley.text().contains("AI AGENT ACTIVE") => {
                    *saw_label = true;
                }
                _ => {}
            }
        }
        active_shapes.iter().for_each(|c| {
            walk(
                &c.shape,
                &mut saw_border,
                &mut saw_label,
                &mut saw_blur,
                &mut saw_ruby_border,
            )
        });
        assert!(saw_border, "must draw 2 px perimeter border");
        assert!(
            !saw_ruby_border,
            "agent border must use distinct teal hue, never Ruby Play"
        );
        assert!(saw_label, "must draw AI AGENT ACTIVE badge");
        assert!(!saw_blur, "banner and border must be zero-blur");

        // Clicking Pause emits PauseAgent; clicking Take over emits TakeOver.
        let pause_pos = ctx
            .read_response(Id::unique("agent-banner-pause"))
            .unwrap()
            .rect
            .center();
        let mut action = None;
        for events in [
            vec![
                egui::Event::PointerMoved(pause_pos),
                egui::Event::PointerButton {
                    pos: pause_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
            vec![egui::Event::PointerButton {
                pos: pause_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    action = agent_banner(ui.ctx(), &active, &mut feed_open);
                },
            );
            out.textures_delta.clear();
        }
        assert_eq!(action, Some(AgentBannerAction::PauseAgent));

        let takeover_pos = ctx
            .read_response(Id::unique("agent-banner-takeover"))
            .unwrap()
            .rect
            .center();
        action = None;
        for events in [
            vec![
                egui::Event::PointerMoved(takeover_pos),
                egui::Event::PointerButton {
                    pos: takeover_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
            vec![egui::Event::PointerButton {
                pos: takeover_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    action = agent_banner(ui.ctx(), &active, &mut feed_open);
                },
            );
            out.textures_delta.clear();
        }
        assert_eq!(action, Some(AgentBannerAction::TakeOver));

        // Toggling the mini-feed opens it and caps display to the last 5 actions.
        let toggle_pos = ctx
            .read_response(Id::unique("agent-banner-feed-toggle"))
            .unwrap()
            .rect
            .center();
        let mut feed_shapes = Vec::new();
        for events in [
            vec![
                egui::Event::PointerMoved(toggle_pos),
                egui::Event::PointerButton {
                    pos: toggle_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
            vec![egui::Event::PointerButton {
                pos: toggle_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    action = agent_banner(ui.ctx(), &active, &mut feed_open);
                },
            );
            out.textures_delta.clear();
            feed_shapes = out.shapes;
        }
        assert_eq!(action, Some(AgentBannerAction::ToggleFeed));
        assert!(feed_open, "toggle must open mini-feed");
        let mut texts = Vec::new();
        fn collect_texts(shape: &Shape, out: &mut Vec<String>) {
            match shape {
                Shape::Vec(v) => v.iter().for_each(|s| collect_texts(s, out)),
                Shape::Text(t) => out.push(t.galley.text().to_owned()),
                _ => {}
            }
        }
        feed_shapes
            .iter()
            .for_each(|c| collect_texts(&c.shape, &mut texts));
        assert!(
            texts.iter().any(|t| t.contains("tool_5")),
            "newest action visible"
        );
        assert!(
            texts.iter().any(|t| t.contains("tool_1")),
            "5th newest action visible"
        );
        assert!(
            !texts.iter().any(|t| t.contains("tool_0")),
            "6th oldest action truncated"
        );

        let paused = AgentHudSnapshot {
            active: false,
            paused: true,
            state: AgentState::HumanPaused,
            cooldown_remaining_ms: 2_500,
            ..idle
        };
        let mut paused_shapes = Vec::new();
        for _ in 0..2 {
            let mut out_paused = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    shown = agent_banner_with_rect(ui.ctx(), &paused, &mut feed_open, 12.0).1;
                },
            );
            out_paused.textures_delta.clear();
            paused_shapes = out_paused.shapes;
        }
        assert!(shown.is_some(), "paused agent must draw banner");
        let mut saw_paused_border = false;
        let mut saw_paused_label = false;
        let mut saw_paused_blur = false;
        let mut saw_paused_ruby = false;
        paused_shapes.iter().for_each(|c| {
            walk(
                &c.shape,
                &mut saw_paused_border,
                &mut saw_paused_label,
                &mut saw_paused_blur,
                &mut saw_paused_ruby,
            )
        });
        assert!(saw_paused_border, "paused state must keep 2 px border");
        assert!(
            !saw_paused_ruby,
            "paused border must use amber hue, never Ruby Play"
        );
        assert!(
            paused_shapes.iter().any(|c| {
                let mut found = Vec::new();
                collect_texts(&c.shape, &mut found);
                found.iter().any(|t| t.contains("AI AGENT PAUSED"))
            }),
            "paused state must draw AI AGENT PAUSED badge"
        );
        assert!(!saw_paused_blur, "paused state must remain zero-blur");
        theme::own_palette();
    }

    #[test]
    fn agent_banner_approval_and_killed_states_emit_actions_with_zero_blur() {
        use rubylight_native_api::mcp_ipc::{AgentHudSnapshot, AgentState, DEFAULT_PANIC_HOTKEY};

        let ctx = Context::default();
        theme::own_look(Look::Night);
        theme::apply(&ctx);
        theme::set_over_video(&ctx, true);

        let awaiting = AgentHudSnapshot {
            enabled: true,
            active: false,
            paused: false,
            state: AgentState::AwaitingApproval,
            takeover_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
            cooldown_remaining_ms: 0,
            recent_actions: Vec::new(),
        };
        let mut feed_open = false;
        let mut shown = None;
        let mut shapes = Vec::new();
        for _ in 0..4 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    shown = agent_banner_with_rect(ui.ctx(), &awaiting, &mut feed_open, 12.0).1;
                },
            );
            out.textures_delta.clear();
            shapes = out.shapes;
        }
        assert!(shown.is_some(), "awaiting approval must draw banner");
        let mut saw_prompt = false;
        let mut saw_blur = false;
        fn inspect(shape: &Shape, needle: &str, found: &mut bool, blur: &mut bool) {
            match shape {
                Shape::Vec(v) => v.iter().for_each(|s| inspect(s, needle, found, blur)),
                Shape::Rect(r) if r.blur_width > 0.0 => *blur = true,
                Shape::Text(t) if t.galley.text().contains(needle) => *found = true,
                _ => {}
            }
        }
        shapes.iter().for_each(|c| {
            inspect(
                &c.shape,
                "AI AGENT REQUESTING CONTROL",
                &mut saw_prompt,
                &mut saw_blur,
            )
        });
        assert!(saw_prompt, "must show AI AGENT REQUESTING CONTROL heading");
        assert!(!saw_blur, "approval banner must be zero-blur");

        // Approve & Deny click checks
        for (btn_id, expected) in [
            ("agent-banner-approve", AgentBannerAction::Approve),
            ("agent-banner-deny", AgentBannerAction::Deny),
        ] {
            let pos = ctx.read_response(Id::unique(btn_id)).unwrap().rect.center();
            let mut action = None;
            for events in [
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                }],
            ] {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1280.0, 720.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        action = agent_banner(ui.ctx(), &awaiting, &mut feed_open);
                    },
                );
                out.textures_delta.clear();
            }
            assert_eq!(action, Some(expected));
        }

        // Killed state + Reset button
        let killed = AgentHudSnapshot {
            state: AgentState::Killed,
            ..awaiting
        };
        let mut killed_shapes = Vec::new();
        for _ in 0..4 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    shown = agent_banner_with_rect(ui.ctx(), &killed, &mut feed_open, 12.0).1;
                },
            );
            out.textures_delta.clear();
            killed_shapes = out.shapes;
        }
        assert!(shown.is_some(), "killed state must draw banner");
        let mut saw_killed = false;
        let mut saw_killed_blur = false;
        killed_shapes.iter().for_each(|c| {
            inspect(
                &c.shape,
                "AI AGENT STOPPED",
                &mut saw_killed,
                &mut saw_killed_blur,
            )
        });
        assert!(saw_killed, "must show AI AGENT STOPPED label");
        assert!(!saw_killed_blur, "killed banner must be zero-blur");

        let reset_pos = ctx
            .read_response(Id::unique("agent-banner-reset"))
            .unwrap()
            .rect
            .center();
        let mut reset_action = None;
        for events in [
            vec![
                egui::Event::PointerMoved(reset_pos),
                egui::Event::PointerButton {
                    pos: reset_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ],
            vec![egui::Event::PointerButton {
                pos: reset_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    reset_action = agent_banner(ui.ctx(), &killed, &mut feed_open);
                },
            );
            out.textures_delta.clear();
        }
        assert_eq!(reset_action, Some(AgentBannerAction::Reset));
        // AAA contrast check for both approval and killed banner inks on their fills.
        assert!(
            contrast_ratio(
                Color32::WHITE,
                [
                    0x1C as f32 / 255.0,
                    0x13 as f32 / 255.0,
                    0x02 as f32 / 255.0,
                    1.0
                ]
            ) >= 7.0
        );
        assert!(
            contrast_ratio(
                Color32::WHITE,
                [
                    0x1F as f32 / 255.0,
                    0x0A as f32 / 255.0,
                    0x0A as f32 / 255.0,
                    1.0
                ]
            ) >= 7.0
        );
        theme::own_palette();
    }
}
