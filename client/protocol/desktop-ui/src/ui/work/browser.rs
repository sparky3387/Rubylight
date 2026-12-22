//! Browser invitation in the controller's audience card. Only an explicit reveal draws the code.

use super::{
    BrowserAction, WorkAttachmentTag, WorkHostState, WorkIntent, WorkSessionPhase, work_button,
};
use crate::hosts::Host;
use crate::strings::{tr, trf};
use crate::theme::{ON_SURFACE, ON_SURFACE_VARIANT, regular, semibold, space, text};
use crate::ui::{Icon, widgets::Tone};
use egui::{Id, Label, RichText, Ui};
use rubylight_native_api::workstation::BrowserGrant;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `BrowserGrant` redacts its token from debug output. A projection never outlives its tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub attachment: WorkAttachmentTag,
    pub issued: Option<(Arc<BrowserGrant>, Instant)>,
    pub pending: bool,
    pub notice: Option<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Panel {
    invite: Option<Invite>,
    expanded: bool,
    reveal_until: Option<Instant>,
    address_notice: Option<&'static str>,
}

impl Panel {
    pub(super) fn collapse(&mut self) {
        self.expanded = false;
        self.reveal_until = None;
        self.address_notice = None;
    }

    pub(super) fn update(&mut self, invite: Option<Invite>) -> bool {
        if self.invite == invite {
            return false;
        }
        if invite.is_none() {
            self.collapse();
        } else if self.invite.as_ref().and_then(|i| i.issued.as_ref())
            != invite.as_ref().and_then(|i| i.issued.as_ref())
        {
            self.reveal_until = None;
        }
        self.invite = invite;
        true
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        pc: &Host,
        work: &WorkHostState,
        tv: bool,
        intents: &mut Vec<WorkIntent>,
    ) {
        let Some(invite) = self.invite.as_ref().filter(|i| {
            i.attachment.host_id == pc.id
                && i.attachment.generation == work.generation
                && work.phase == WorkSessionPhase::Active
        }) else {
            return;
        };
        let Some(address) =
            nightjar_policy::workstation::browser::address(&pc.record.address, pc.record.http_port)
        else {
            return;
        };
        let now = Instant::now();
        let grant = invite
            .issued
            .as_ref()
            .filter(|(_, deadline)| *deadline > now);
        let label = if let Some((_, deadline)) = grant {
            let remaining = *deadline - now;
            ui.ctx()
                .request_repaint_after(remaining.min(Duration::from_secs(60)));
            let minutes = remaining.as_millis().div_ceil(60_000);
            trf("Browser access · {} min left", &[&minutes])
        } else {
            tr("Invite browser").to_owned()
        };
        ui.add_space(space::S);
        if work_button(
            ui,
            Id::unique("work-browser-panel"),
            Some(Icon::Link),
            &label,
            Tone::Quiet,
            true,
            tv,
        )
        .clicked()
        {
            self.expanded = !self.expanded;
            self.reveal_until = None;
        }
        if !self.expanded {
            return;
        }
        ui.add_space(space::XS);
        ui.add(Label::new(RichText::new(tr("Open this page on a trusted device. A one-use code lets it view your session for up to an hour. Control needs approval on the PC."))
            .font(regular(text::LABEL)).color(*ON_SURFACE_VARIANT)).wrap());
        ui.add(
            Label::new(
                RichText::new(address.as_str())
                    .font(semibold(text::BODY))
                    .color(*ON_SURFACE),
            )
            .selectable(true)
            .wrap(),
        );
        ui.horizontal_wrapped(|ui| {
            if work_button(
                ui,
                Id::unique("work-browser-copy-address"),
                Some(Icon::Link),
                tr("Copy address"),
                Tone::Quiet,
                true,
                tv,
            )
            .clicked()
            {
                self.address_notice = Some(
                    if (crate::platform_hooks::hooks().copy_text)(address.as_str()) {
                        tr("Address copied.")
                    } else {
                        tr("Could not copy the address.")
                    },
                );
            }
            if let Some(note) = self.address_notice {
                ui.add(
                    Label::new(
                        RichText::new(note)
                            .font(regular(text::LABEL))
                            .color(*ON_SURFACE_VARIANT),
                    )
                    .wrap(),
                );
            }
        });
        if !ui.input(|i| i.focused) || invite.pending {
            self.reveal_until = None;
        }
        ui.add_space(space::S);
        let enabled = !invite.pending;
        if let Some((grant, _)) = grant {
            let visible = self.reveal_until.is_some_and(|until| until > now);
            ui.horizontal_wrapped(|ui| {
                if work_button(
                    ui,
                    Id::unique("work-browser-copy"),
                    Some(Icon::Key),
                    tr("Copy code"),
                    Tone::Primary,
                    enabled,
                    tv,
                )
                .clicked()
                {
                    intents.push(WorkIntent::Browser(BrowserAction::Copy));
                }
                let (icon, label) = if visible {
                    (Icon::EyeOff, tr("Hide code"))
                } else {
                    (Icon::Eye, tr("Show code"))
                };
                if work_button(
                    ui,
                    Id::unique("work-browser-reveal"),
                    Some(icon),
                    label,
                    Tone::Quiet,
                    enabled,
                    tv,
                )
                .clicked()
                {
                    self.reveal_until = (!visible).then(|| now + Duration::from_secs(30));
                }
                if work_button(
                    ui,
                    Id::unique("work-browser-revoke"),
                    Some(Icon::Unlink),
                    tr("End browser access"),
                    Tone::Danger,
                    enabled,
                    tv,
                )
                .clicked()
                {
                    self.reveal_until = None;
                    intents.push(WorkIntent::Browser(BrowserAction::Revoke));
                }
            });
            if let Some(until) = self.reveal_until.filter(|until| *until > now) {
                ui.ctx().request_repaint_after(until - now);
                ui.add(
                    Label::new(RichText::new(&grant.token).monospace().color(*ON_SURFACE))
                        .selectable(false)
                        .wrap(),
                );
            }
        } else if work_button(
            ui,
            Id::unique("work-browser-issue"),
            Some(Icon::Key),
            tr("Create code"),
            Tone::Primary,
            enabled,
            tv,
        )
        .clicked()
        {
            intents.push(WorkIntent::Browser(BrowserAction::Issue));
        }
        if let Some(message) = invite.notice {
            ui.add(
                Label::new(
                    RichText::new(tr(message))
                        .font(regular(text::LABEL))
                        .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
        }
    }
}
