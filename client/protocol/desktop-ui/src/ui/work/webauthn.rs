//! Opaque-surface RP ID confirmation banner for active Workstation Mode
//! security-key (WebAuthn) ceremonies (`docs/designs/33-workstation-webauthn.md`).
//!
//! Always displays the exact plain-language prompt
//! `"<PC Name> is asking for a security key for <rpId>"` with an explicit
//! **Cancel** action so background apps can never trigger a silent signing
//! operation without user visibility.

use egui::{CornerRadius, Frame, Id, Label, Margin, RichText, Stroke, Ui, vec2};
use nightjar_policy::workstation::webauthn::{CeremonyPrompt, CeremonyState};

use crate::strings::tr;
use crate::theme::{
    MOON, ON_MOON, ON_SURFACE, ON_SURFACE_VARIANT, OUTLINE_VARIANT, SURFACE_HIGH, regular,
    semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::design_tokens as t;
use crate::ui::widgets::Tone;

use super::{badge, work_button};

pub const WEBAUTHN_APPROVE_ID: &str = "work-webauthn-approve";
pub const WEBAUTHN_CANCEL_ID: &str = "work-webauthn-cancel";

/// User action emitted by the WebAuthn RP ID confirmation banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebAuthnBannerAction {
    /// User explicitly approved the prompted RP ID to continue with their security key.
    Approve { ceremony_id: [u8; 16] },
    /// User cancelled the in-flight security key ceremony.
    Cancel { ceremony_id: [u8; 16] },
}

/// Renders an opaque, high-contrast confirmation banner whenever a WebAuthn
/// ceremony is active (`AwaitingApproval` or `Approved`). Returns `None` when
/// idle or when no button was clicked.
pub fn show_banner(ui: &mut Ui, state: &CeremonyState, tv: bool) -> Option<WebAuthnBannerAction> {
    let (prompt, awaiting_approval) = match state {
        CeremonyState::Idle => return None,
        CeremonyState::AwaitingApproval(prompt) => (prompt, true),
        CeremonyState::Approved(prompt) => (prompt, false),
    };
    show_prompt_banner(ui, prompt, awaiting_approval, tv)
}

/// Renders the opaque RP ID banner directly for a [`CeremonyPrompt`].
pub fn show_prompt_banner(
    ui: &mut Ui,
    prompt: &CeremonyPrompt,
    awaiting_approval: bool,
    tv: bool,
) -> Option<WebAuthnBannerAction> {
    let mut action = None;
    let message = prompt.message();

    Frame::new()
        .fill(*SURFACE_HIGH)
        .stroke(Stroke::new(1.0, *OUTLINE_VARIANT))
        .corner_radius(CornerRadius::same(t::RADIUS_GROUP as u8))
        .inner_margin(Margin::symmetric(space::L as i8, space::M as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                badge(ui, tr("Security key"), *MOON, *ON_MOON);
                ui.add(
                    Label::new(
                        RichText::new(&message)
                            .font(semibold(text::CARD_TITLE))
                            .color(*ON_SURFACE),
                    )
                    .wrap(),
                );
            });

            ui.add_space(space::XS);
            let detail = if awaiting_approval {
                tr("Confirm to use a security key or passkey on this device, or cancel to refuse.")
            } else {
                tr("Touch your security key or complete the prompt on this device to continue.")
            };
            ui.add(
                Label::new(
                    RichText::new(detail)
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );

            ui.add_space(space::S);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                if awaiting_approval {
                    let approve_btn = work_button(
                        ui,
                        Id::unique(WEBAUTHN_APPROVE_ID),
                        Some(Icon::Key),
                        tr("Use security key"),
                        Tone::Primary,
                        true,
                        tv,
                    );
                    if approve_btn.clicked() {
                        action = Some(WebAuthnBannerAction::Approve {
                            ceremony_id: prompt.ceremony_id,
                        });
                    }
                }
                let cancel_btn = work_button(
                    ui,
                    Id::unique(WEBAUTHN_CANCEL_ID),
                    Some(Icon::Close),
                    tr("Cancel"),
                    Tone::Quiet,
                    true,
                    tv,
                );
                if cancel_btn.clicked() {
                    action = Some(WebAuthnBannerAction::Cancel {
                        ceremony_id: prompt.ceremony_id,
                    });
                }
            });
        });

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::work::{
        PeripheralClass, WorkDeviceSettings, WorkGrants, WorkHostState, WorkPeripheralDevice,
        WorkUiState, devices,
    };
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect};
    use nightjar_policy::workstation::webauthn::WebAuthnCeremony;
    use std::collections::BTreeSet;

    fn run_frame(
        ctx: &egui::Context,
        events: Vec<Event>,
        mut draw: impl FnMut(&mut Ui),
    ) -> egui::FullOutput {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(960.0, 640.0))),
            ..Default::default()
        };
        input.events = events;
        let mut output = ctx.run_ui(input, |ui| {
            draw(ui);
        });
        output.textures_delta.clear();
        output
    }

    fn click_at(pos: Pos2) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn banner_shows_plain_language_rp_id_prompt_and_emits_cancel_and_approve() {
        let mut ceremony = WebAuthnCeremony::new();
        let cid = [0x5c; 16];
        let prompt = ceremony
            .receive_request("Studio PC", cid, "github.com", 30_000, true, true)
            .unwrap();
        assert_eq!(
            prompt.message(),
            "Studio PC is asking for a security key for github.com"
        );

        let ctx = egui::Context::default();
        let mut cancel_rect = None;
        let mut approve_rect = None;

        // First pass: render awaiting approval banner and locate button rects.
        let mut observed_action = None;
        run_frame(&ctx, Vec::new(), |ui| {
            observed_action = show_banner(ui, ceremony.state(), false);
            approve_rect = ui
                .ctx()
                .read_response(Id::unique(WEBAUTHN_APPROVE_ID))
                .map(|r| r.rect);
            cancel_rect = ui
                .ctx()
                .read_response(Id::unique(WEBAUTHN_CANCEL_ID))
                .map(|r| r.rect);
        });
        assert_eq!(observed_action, None);
        let approve_pos = approve_rect.expect("approve button rendered").center();
        let cancel_pos = cancel_rect.expect("cancel button rendered").center();

        // Clicking Cancel emits Cancel with the exact ceremony ID.
        let mut cancel_action = None;
        run_frame(&ctx, click_at(cancel_pos), |ui| {
            cancel_action = show_banner(ui, ceremony.state(), false);
        });
        assert_eq!(
            cancel_action,
            Some(WebAuthnBannerAction::Cancel { ceremony_id: cid })
        );

        // Clicking Approve emits Approve with the exact ceremony ID.
        let mut approve_action = None;
        run_frame(&ctx, click_at(approve_pos), |ui| {
            approve_action = show_banner(ui, ceremony.state(), false);
        });
        assert_eq!(
            approve_action,
            Some(WebAuthnBannerAction::Approve { ceremony_id: cid })
        );

        // After approval, Approve button disappears while Cancel remains available.
        ceremony.approve(cid, true, true).unwrap();
        let mut approved_cancel_rect = None;
        run_frame(&ctx, Vec::new(), |ui| {
            let _ = show_banner(ui, ceremony.state(), false);
            approved_cancel_rect = ui
                .ctx()
                .read_response(Id::unique(WEBAUTHN_CANCEL_ID))
                .map(|r| r.rect);
        });
        assert!(approved_cancel_rect.is_some());

        // Idle renders nothing and emits nothing.
        ceremony.cancel(Some(cid));
        let mut idle_action = None;
        run_frame(&ctx, Vec::new(), |ui| {
            idle_action = show_banner(ui, ceremony.state(), false);
        });
        assert_eq!(idle_action, None);
    }

    #[test]
    fn work_ui_state_tracks_security_key_peripheral_class_in_devices_subview() {
        assert!(PeripheralClass::ALL.contains(&PeripheralClass::SecurityKey));
        assert_eq!(PeripheralClass::SecurityKey.key(), "security_key");
        assert_eq!(PeripheralClass::SecurityKey.label(), "Security keys");
        assert!(!PeripheralClass::SecurityKey.is_recording_class());

        let mut ui_state = WorkUiState::default();
        assert_eq!(ui_state.webauthn_state(), &CeremonyState::Idle);
        let prompt = CeremonyPrompt {
            ceremony_id: [0x2a; 16],
            pc_name: "Office PC".into(),
            rp_id: "login.example.com".into(),
            timeout_ms: 45_000,
        };
        ui_state.set_webauthn_state(CeremonyState::AwaitingApproval(prompt));
        assert!(matches!(
            ui_state.webauthn_state(),
            CeremonyState::AwaitingApproval(p) if p.rp_id == "login.example.com"
        ));
        ui_state.reset();
        assert_eq!(ui_state.webauthn_state(), &CeremonyState::Idle);

        // Devices sub-view renders Security keys cleanly with live grant gating.
        let work = WorkHostState {
            grants: WorkGrants {
                view: true,
                control: true,
                peripherals: BTreeSet::from([PeripheralClass::SecurityKey]),
                ..WorkGrants::default()
            },
            device_settings: WorkDeviceSettings::default(),
            peripherals: vec![WorkPeripheralDevice {
                id: 77,
                class: PeripheralClass::SecurityKey,
                name: "YubiKey 5C".into(),
                attached: false,
                active_recording: false,
                remembered: false,
            }],
            ..WorkHostState::default()
        };

        let ctx = egui::Context::default();
        let mut intents = Vec::new();
        run_frame(&ctx, Vec::new(), |ui| {
            devices::show(ui, &work, false, &mut intents);
        });
        assert!(intents.is_empty());
    }
}
