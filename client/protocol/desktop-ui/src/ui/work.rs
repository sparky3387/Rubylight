//! Nightjar 8.0 Workstation Mode UI: sub-navigation, Overview, Applications, Displays, Devices,
//! Files, Performance, compact auto-hiding toolbar, and confirmed lifecycle dialogs.
//!
//! Uses opaque neutral surfaces, fine dividers, and ruby accents with visible keyboard and
//! controller focus. Every user action emits a typed [`WorkIntent`] without performing network or
//! platform I/O directly.

#![deny(clippy::undocumented_unsafe_blocks)]

pub mod apps;
pub mod browser;
pub mod devices;
pub mod dialogs;
pub mod displays;
pub mod files;
pub mod model;
pub mod overview;
pub mod performance;
pub mod toolbar;
pub mod webauthn;

use egui::{
    Color32, Frame, Id, Key, Label, Margin, RichText, Sense, Shape, Stroke, StrokeKind, Ui, vec2,
};

use crate::hosts::Host;
use crate::strings::tr;
use crate::theme::{
    self, MOON, ON_MOON, ON_SURFACE, ON_SURFACE_VARIANT, OUTLINE, OUTLINE_VARIANT, SURFACE,
    SURFACE_HIGH, SURFACE_LOW, SURFACE_LOWEST, bold, high_contrast, regular, semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::design_tokens as t;
use crate::ui::widgets::{Size, Tone, button_at_least, focus_ring};

pub use dialogs::{WorkDialog, WorkDialogState};
pub use model::*;
pub use toolbar::{WorkToolbar, WorkToolbarState};
pub use webauthn::{WebAuthnBannerAction, show_banner as show_webauthn_banner};

/// Persistent UI state for the 8.0 Work destination page.
#[derive(Clone, Debug, Default)]
pub struct WorkUiState {
    pub tab: WorkTab,
    pub app_search: String,
    viewers: overview::ViewerPicker,
    browser: browser::Panel,
    pub dialog: WorkDialogState,
    active_host: Option<u64>,
    /// Live attachment identity synchronized by `WorkCoordinator` (B2).
    active_attachment: Option<WorkAttachmentTag>,
    /// Immutable attachment identity captured at the moment `self.dialog` opened (B2).
    dialog_attachment: Option<WorkAttachmentTag>,
    display_draft_key: Option<(u64, u64)>,
    last_confirmed_displays: Vec<WorkDisplayEntry>,
    pub(crate) display_draft: Vec<WorkDisplayEntry>,
    caps_draft_key: Option<(u64, u64)>,
    pub(crate) custom_caps_draft: CustomResourceCaps,
    focus_active_tab: bool,
    webauthn_state: nightjar_policy::workstation::webauthn::CeremonyState,
    last_webauthn_action: Option<WebAuthnBannerAction>,
}

impl WorkUiState {
    /// Clears transient drafts, search text, and open confirmation dialogs (e.g. on host change
    /// or Work revocation).
    pub fn reset(&mut self) {
        self.tab = WorkTab::Overview;
        self.app_search.clear();
        self.viewers = overview::ViewerPicker::default();
        self.browser.collapse();
        self.dialog.close();
        self.dialog_attachment = None;
        self.active_host = None;
        self.display_draft_key = None;
        self.last_confirmed_displays.clear();
        self.display_draft.clear();
        self.caps_draft_key = None;
        self.custom_caps_draft = CustomResourceCaps::default();
        self.focus_active_tab = false;
        self.webauthn_state = nightjar_policy::workstation::webauthn::CeremonyState::Idle;
        self.last_webauthn_action = None;
    }

    pub fn webauthn_state(&self) -> &nightjar_policy::workstation::webauthn::CeremonyState {
        &self.webauthn_state
    }

    pub fn set_webauthn_state(
        &mut self,
        state: nightjar_policy::workstation::webauthn::CeremonyState,
    ) {
        self.webauthn_state = state;
    }

    pub fn take_webauthn_action(&mut self) -> Option<WebAuthnBannerAction> {
        self.last_webauthn_action.take()
    }

    pub fn has_open_dialog(&self) -> bool {
        self.dialog.is_open()
    }

    /// Synchronizes the active attachment identity from `WorkCoordinator` and immediately
    /// closes any open confirmation dialog whose captured attachment no longer matches (B2).
    pub fn set_active_attachment(&mut self, attachment: Option<WorkAttachmentTag>) {
        if self.active_attachment != attachment {
            self.active_attachment = attachment;
            self.viewers = overview::ViewerPicker::default();
            self.browser = browser::Panel::default();
            if self.dialog.is_open() && self.dialog_attachment != attachment {
                self.dialog.close();
                self.dialog_attachment = None;
            }
        }
    }

    pub fn active_attachment(&self) -> Option<WorkAttachmentTag> {
        self.active_attachment
    }

    /// Only the active controller sees an invite. No code goes into saved host state.
    pub fn set_browser_invite(&mut self, invite: Option<browser::Invite>) -> bool {
        self.browser
            .update(invite.filter(|i| Some(i.attachment) == self.active_attachment))
    }

    pub fn dialog_attachment(&self) -> Option<WorkAttachmentTag> {
        self.dialog_attachment
    }

    /// Opens a Work confirmation dialog bound to the current active attachment identity (B2).
    pub fn open_dialog(&mut self, dialog: WorkDialog) {
        self.dialog.open(dialog);
        self.dialog_attachment = self.active_attachment;
    }

    /// Closes any open Work confirmation dialog and clears its captured attachment binding (B2).
    pub fn close_dialog(&mut self) {
        self.dialog.close();
        self.dialog_attachment = None;
    }

    pub fn select_tab(&mut self, tab: WorkTab) {
        if self.tab != tab {
            self.tab = tab;
            self.focus_active_tab = true;
        }
    }

    /// Renders the full 8.0 Work destination for a PC whose `native.work` state is live,
    /// returning [`HostWorkIntent`]s bound to their exact [`WorkAttachmentTag`] (B2).
    /// Restoring or viewing this page NEVER auto-starts a stream.
    pub fn show_bound(
        &mut self,
        ui: &mut Ui,
        pc: &Host,
        work: &WorkHostState,
        workspace_panel: &mut crate::workspaces::WorkspacePanel,
        tv: bool,
    ) -> Vec<HostWorkIntent> {
        if self.active_host != Some(pc.id) {
            self.reset();
            self.active_host = Some(pc.id);
        }

        let current_tag = self.active_attachment.filter(|t| t.host_id == pc.id);
        // B2: Close any confirmation modal whose captured attachment binding no longer matches
        // BEFORE drawing so no stale Confirm button can render or fire!
        if self.dialog.is_open() && self.dialog_attachment != current_tag {
            self.dialog.close();
            self.dialog_attachment = None;
        }
        let was_open = self.dialog.is_open();
        let open_dialog_tag = self.dialog_attachment;

        // M1: Sync display draft whenever host revision advances OR confirmed display state updates.
        let rev_key = (pc.id, work.revision);
        if self.display_draft_key != Some(rev_key) || self.last_confirmed_displays != work.displays
        {
            self.display_draft = work.displays.clone();
            if !work.capabilities.multi_display
                && let Some(primary) = self
                    .display_draft
                    .iter()
                    .find(|d| d.primary)
                    .or_else(|| self.display_draft.first())
                    .cloned()
            {
                let mut single = primary;
                single.normalize_single_panel();
                self.display_draft = vec![single];
            }
            self.last_confirmed_displays = work.displays.clone();
            self.display_draft_key = Some(rev_key);
        }
        if self.caps_draft_key != Some(rev_key) {
            self.custom_caps_draft = work.custom_caps;
            self.caps_draft_key = Some(rev_key);
        }

        let mut subview_intents = Vec::new();
        self.show_subnav(ui, tv);
        if self.tab != WorkTab::Overview {
            self.browser.collapse();
        }
        if let Some(action) = webauthn::show_banner(ui, &self.webauthn_state, tv) {
            self.last_webauthn_action = Some(action);
        }
        ui.add_space(space::M);

        match self.tab {
            WorkTab::Overview => {
                overview::show(
                    self,
                    ui,
                    pc,
                    work,
                    workspace_panel,
                    tv,
                    &mut subview_intents,
                );
            }
            WorkTab::Applications => {
                apps::show(self, ui, work, tv, &mut subview_intents);
            }
            WorkTab::Displays => {
                displays::show(self, ui, work, tv, &mut subview_intents);
            }
            WorkTab::Devices => {
                devices::show(ui, work, tv, &mut subview_intents);
            }
            WorkTab::Files => {
                files::show(ui, work, tv, &mut subview_intents);
            }
            WorkTab::Performance => {
                performance::show(self, ui, work, tv, &mut subview_intents);
            }
        }

        if !was_open && self.dialog.is_open() && self.dialog_attachment.is_none() {
            self.dialog_attachment = current_tag;
        }
        let effective_dialog_tag = if was_open {
            open_dialog_tag
        } else {
            self.dialog_attachment
        };

        let mut dialog_intents = Vec::new();
        self.dialog.show(ui.ctx(), &mut dialog_intents);
        if !self.dialog.is_open() {
            self.dialog_attachment = None;
        }

        let mut bound = Vec::with_capacity(subview_intents.len() + dialog_intents.len());
        for intent in subview_intents {
            bound.push(HostWorkIntent {
                host: pc.id,
                attachment: current_tag,
                intent,
            });
        }
        for intent in dialog_intents {
            bound.push(HostWorkIntent {
                host: pc.id,
                attachment: effective_dialog_tag,
                intent,
            });
        }
        bound
    }

    /// Renders the full 8.0 Work destination for a PC whose `native.work` state is live.
    /// Restoring or viewing this page NEVER auto-starts a stream.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        pc: &Host,
        work: &WorkHostState,
        workspace_panel: &mut crate::workspaces::WorkspacePanel,
        tv: bool,
    ) -> Vec<WorkIntent> {
        self.show_bound(ui, pc, work, workspace_panel, tv)
            .into_iter()
            .map(|h| h.intent)
            .collect()
    }

    fn show_subnav(&mut self, ui: &mut Ui, tv: bool) {
        let focus_active = std::mem::take(&mut self.focus_active_tab);
        let height = t::SIZE_TOUCH_MIN * if tv { 1.25 } else { 1.0 };
        let focused = ui.ctx().memory(|m| m.focused());
        let focused_idx = WorkTab::ALL
            .iter()
            .position(|tab| focused == Some(Id::unique(tab.key())));

        // Keyboard / D-pad Left/Right moves smoothly across Work sub-tabs when one is focused.
        if let Some(idx) = focused_idx
            && !self.dialog.is_open()
            && !ui.ctx().text_edit_focused()
        {
            if ui
                .ctx()
                .input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowRight))
            {
                let next = WorkTab::ALL[(idx + 1) % WorkTab::ALL.len()];
                self.tab = next;
                ui.ctx().memory_mut(|m| {
                    m.request_focus(Id::unique(next.key()));
                    m.move_focus(egui::FocusDirection::None);
                });
            } else if ui
                .ctx()
                .input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft))
            {
                let prev = WorkTab::ALL[(idx + WorkTab::ALL.len() - 1) % WorkTab::ALL.len()];
                self.tab = prev;
                ui.ctx().memory_mut(|m| {
                    m.request_focus(Id::unique(prev.key()));
                    m.move_focus(egui::FocusDirection::None);
                });
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            for tab in WorkTab::ALL {
                let selected = self.tab == tab;
                let id = Id::unique(tab.key());
                let label = tr(tab.label());
                let font = if selected {
                    bold(if tv { text::SECTION } else { text::LABEL })
                } else {
                    semibold(if tv { text::SECTION } else { text::LABEL })
                };
                let ink = if selected {
                    if high_contrast() {
                        *SURFACE_LOWEST
                    } else {
                        *ON_MOON
                    }
                } else {
                    *ON_SURFACE
                };
                let galley = ui.painter().layout_no_wrap(label.to_owned(), font, ink);
                let width = (galley.size().x + 2.0 * space::M).max(t::SIZE_TOUCH_MIN);
                let (_, rect) = ui.allocate_space(vec2(width, height));
                let response = ui
                    .interact(rect, id, Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                response.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::Tab, true, selected, label)
                });
                if focus_active && selected {
                    response.request_focus();
                }
                let radius = f32::from(theme::radius::CONTROL);
                let day = !high_contrast() && theme::look() == theme::Look::Day;
                let fill = if selected {
                    if high_contrast() { *ON_SURFACE } else { *MOON }
                } else if response.hovered() {
                    if day { *SURFACE_LOW } else { *SURFACE_HIGH }
                } else if day {
                    *SURFACE_LOWEST
                } else {
                    *SURFACE_LOW
                };
                let rim = if high_contrast() {
                    *OUTLINE
                } else if selected {
                    *MOON
                } else if day {
                    theme::obsidian_ruby::DAY_TINT_RIM
                } else {
                    *OUTLINE_VARIANT
                };
                ui.painter().rect_filled(rect, radius, fill);
                ui.painter().rect_stroke(
                    rect,
                    radius,
                    Stroke::new(if high_contrast() { 1.5 } else { 1.0 }, rim),
                    StrokeKind::Inside,
                );
                ui.painter()
                    .galley(rect.center() - galley.size() / 2.0, galley, ink);
                focus_ring(ui, rect, &response, theme::radius::CONTROL);
                if response.clicked() {
                    self.tab = tab;
                }
            }
        });
    }
}

/// Opaque neutral surface card with a crisp 1 px divider rim (zero blur).
pub(crate) fn work_card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    let pad_x = space::L;
    let pad_y = space::M;
    let inner_width = (width - 2.0 * pad_x).max(0.0);
    let place = ui.painter().add(Shape::Noop);
    let rect = Frame::new()
        .inner_margin(Margin::symmetric(pad_x as i8, pad_y as i8))
        .show(ui, |ui| {
            ui.set_width(inner_width);
            add(ui);
        })
        .response
        .rect;
    let (fill, rim, stroke_w) = if high_contrast() {
        (*SURFACE_LOWEST, *OUTLINE, 2.0)
    } else if theme::look() == theme::Look::Day {
        (*SURFACE_LOWEST, theme::obsidian_ruby::DAY_TINT_RIM, 1.0)
    } else {
        (*SURFACE, *OUTLINE_VARIANT, 1.0)
    };
    ui.painter().set(
        place,
        Shape::Vec(vec![
            Shape::rect_filled(rect, t::RADIUS_GROUP, fill),
            Shape::rect_stroke(
                rect,
                t::RADIUS_GROUP,
                Stroke::new(stroke_w, rim),
                StrokeKind::Inside,
            ),
        ]),
    );
}

pub(crate) fn section_heading(ui: &mut Ui, title: &str, subtitle: Option<&str>) {
    ui.add(
        Label::new(
            RichText::new(title)
                .font(semibold(text::SECTION))
                .color(*ON_SURFACE),
        )
        .wrap(),
    );
    if let Some(sub) = subtitle {
        ui.add_space(space::XS);
        ui.add(
            Label::new(
                RichText::new(sub)
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            )
            .wrap(),
        );
    }
}

/// Guarantees WCAG AA (>= 4.5:1) foreground contrast on filled pills across Night, Day, and OLED.
pub(crate) fn contrast_safe_ink(bg: Color32, preferred: Color32) -> Color32 {
    fn channel(v: u8) -> f32 {
        let s = f32::from(v) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    fn lum(c: Color32) -> f32 {
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }
    fn ratio(a: f32, b: f32) -> f32 {
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }
    let bg_l = lum(bg);
    if ratio(bg_l, lum(preferred)) >= 4.5 {
        return preferred;
    }
    let dark = Color32::from_rgb(0x0B, 0x0D, 0x12);
    let light = Color32::WHITE;
    if ratio(bg_l, lum(dark)) >= ratio(bg_l, lum(light)) {
        dark
    } else {
        light
    }
}

pub(crate) fn badge(ui: &mut Ui, label: &str, bg: Color32, fg: Color32) {
    let fill = if high_contrast() { *SURFACE_LOWEST } else { bg };
    let ink = if high_contrast() {
        *ON_SURFACE
    } else {
        contrast_safe_ink(fill, fg)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(text::CAPTION), ink);
    let size = vec2(galley.size().x + 2.0 * space::S, 24.0);
    let (id, rect) = ui.allocate_space(size);
    ui.interact(rect, id, Sense::hover())
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, label));
    ui.painter().rect_filled(rect, 12.0, fill);
    ui.painter().rect_stroke(
        rect,
        12.0,
        Stroke::new(
            if high_contrast() { 1.5 } else { 1.0 },
            if high_contrast() {
                *OUTLINE
            } else {
                *OUTLINE_VARIANT
            },
        ),
        StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
}

pub(crate) fn work_button(
    ui: &mut Ui,
    id: Id,
    icon: Option<Icon>,
    label: &str,
    tone: Tone,
    enabled: bool,
    tv: bool,
) -> egui::Response {
    let size = Size {
        height: t::SIZE_TOUCH_MIN * if tv { 1.35 } else { 1.0 },
        font: if tv { text::SECTION } else { text::LABEL },
        radius: theme::radius::CONTROL,
        ..Size::CONTROL
    };
    ui.add_enabled(enabled, |ui: &mut Ui| {
        button_at_least(ui, Some(id), icon, label, None, tone, size, 0.0)
    })
}

pub(crate) fn grant_locked_banner(ui: &mut Ui, message: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        badge(ui, tr("Grant required"), *SURFACE_HIGH, *ON_SURFACE_VARIANT);
        ui.add(
            Label::new(
                RichText::new(message)
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            )
            .wrap(),
        );
    });
}
