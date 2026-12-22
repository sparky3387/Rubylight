//! Workspace manager panel for an authenticated Nightjar Work owner.
//!
//! The host policy owns authority, versions and conflict/retry states; this component only draws
//! the current [`View`] and returns at most one [`Action`] for the host to dispatch. It keeps no
//! network state, never logs or stores workspace names in egui memory, and drops every edit and
//! confirmation when the version changes, the panel is cleared, or the host leaves `Ready`.

use egui::{Align, Context, Frame, Id, Key, Label, Layout, Margin, RichText, Sense, Ui};
use nightjar_policy::workstation::panel::{Action, Intent, Item, State, View};
use rubylight_native_api::workspace::{Template, Workspace};

use crate::strings::{en, tr};
use crate::theme::*;
use crate::ui::{design_tokens as t, glass, glass_behind, lift_shapes};

const MAX_PANEL_WIDTH: f32 = t::LAYOUT_SETTINGS_MAX_WIDTH;
const NARROW_WIDTH: f32 = 480.0;

const NEW_NAME_ID: &str = "nightjar-workspaces-new-name";
const RENAME_NAME_ID: &str = "nightjar-workspaces-rename-name";
const REFRESH_ID: &str = "nightjar-workspaces-refresh";
const RETRY_ID: &str = "nightjar-workspaces-retry";
const SAVE_ID: &str = "nightjar-workspaces-save";
const RENAME_SAVE_ID: &str = "nightjar-workspaces-rename-save";
const RENAME_CANCEL_ID: &str = "nightjar-workspaces-rename-cancel";
const CONFIRM_MODAL_ID: &str = "nightjar-workspaces-confirm-modal";
const CONFIRM_ACTION_ID: &str = "nightjar-workspaces-confirm-action";
const CONFIRM_CANCEL_ID: &str = "nightjar-workspaces-confirm-cancel";

const TEMPLATES: [Template; 4] = [
    Template::Development,
    Template::Office,
    Template::Creative,
    Template::General,
];

#[derive(Clone, PartialEq, Eq)]
enum Confirm {
    Update { key: String },
    Autosave { key: String },
    Restore { key: String },
    Delete { key: String },
}

impl Confirm {
    fn key(&self) -> &str {
        match self {
            Self::Update { key }
            | Self::Autosave { key }
            | Self::Restore { key }
            | Self::Delete { key } => key,
        }
    }
}

enum ConfirmOutcome {
    Keep,
    Cancel,
    Intent(Intent),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonKind {
    Primary,
    Quiet,
    Danger,
}

/// The workspace manager for one authenticated Work owner.
pub struct WorkspacePanel {
    version: Option<String>,
    last_state: Option<State>,
    save_name: String,
    template: Template,
    rename_key: Option<String>,
    rename_name: String,
    rename_focus: bool,
    confirm: Option<Confirm>,
    confirm_focus: bool,
    focus_ready: bool,
    focus_state_action: bool,
}

impl Default for WorkspacePanel {
    fn default() -> Self {
        Self {
            version: None,
            last_state: None,
            save_name: String::new(),
            template: Template::General,
            rename_key: None,
            rename_name: String::new(),
            rename_focus: false,
            confirm: None,
            confirm_focus: false,
            focus_ready: false,
            focus_state_action: false,
        }
    }
}

impl WorkspacePanel {
    /// Draws the panel for `view`, returning the action chosen this frame.
    ///
    /// `None` clears all transient state and draws nothing. A new host `version` clears edits and
    /// pending confirmations; non-`Ready` states drop edits and never emit mutations.
    pub fn show(&mut self, ui: &mut Ui, view: Option<&View>) -> Option<Action> {
        let new_name_id = Id::unique(NEW_NAME_ID);
        let rename_name_id = Id::unique(RENAME_NAME_ID);
        let Some(view) = view else {
            self.clear();
            forget_text_state(ui.ctx(), new_name_id);
            forget_text_state(ui.ctx(), rename_name_id);
            forget_focus(ui.ctx());
            return None;
        };

        let version_changed = self.version.as_deref() != Some(view.version.as_str());
        let state_changed = self.last_state != Some(view.state);
        if version_changed {
            self.reset_edits();
            self.version = Some(view.version.clone());
        }
        if state_changed {
            if view.state != State::Ready {
                self.reset_edits();
            }
            self.last_state = Some(view.state);
            self.focus_ready = view.state == State::Ready;
            if view.state == State::Ready {
                self.focus_state_action = false;
            }
            if matches!(view.state, State::Retry | State::Conflict | State::Failed) {
                self.focus_state_action = true;
            }
        } else if version_changed {
            self.focus_ready = view.state == State::Ready;
            if matches!(view.state, State::Retry | State::Conflict | State::Failed) {
                self.focus_state_action = true;
            }
        }

        if view.state != State::Ready {
            if self.has_edits() {
                self.reset_edits();
            }
            forget_text_state(ui.ctx(), new_name_id);
            forget_text_state(ui.ctx(), rename_name_id);
            forget_focus(ui.ctx());
        } else if version_changed {
            forget_text_state(ui.ctx(), new_name_id);
            forget_text_state(ui.ctx(), rename_name_id);
            forget_focus(ui.ctx());
        }

        let width = ui.available_width().min(MAX_PANEL_WIDTH);
        let narrow = width < NARROW_WIDTH;
        let mut intent: Option<Intent> = None;
        ui.scope(|ui| {
            ui.set_width(width);
            if view.state == State::Ready {
                self.show_ready(ui, view, narrow, new_name_id, rename_name_id, &mut intent);
                self.show_confirm(ui.ctx(), view, &mut intent);
            } else {
                self.show_state(ui, view, narrow, &mut intent);
            }
        });

        if intent.is_some() {
            self.confirm = None;
            self.confirm_focus = false;
            forget_focus(ui.ctx());
        }
        intent.map(|action| Action {
            version: view.version.clone(),
            action,
        })
    }

    /// Clears every transient edit, confirmation, focus flag and version, so the next `show`
    /// starts fresh. Drawing no longer happens until a view is supplied.
    pub fn clear(&mut self) {
        self.version = None;
        self.last_state = None;
        self.save_name.clear();
        self.template = Template::General;
        self.rename_key = None;
        self.rename_name.clear();
        self.rename_focus = false;
        self.confirm = None;
        self.confirm_focus = false;
        self.focus_ready = false;
        self.focus_state_action = false;
    }

    fn reset_edits(&mut self) {
        self.save_name.clear();
        self.template = Template::General;
        self.rename_key = None;
        self.rename_name.clear();
        self.rename_focus = false;
        self.confirm = None;
        self.confirm_focus = false;
    }

    fn has_edits(&self) -> bool {
        !self.save_name.is_empty()
            || self.template != Template::General
            || self.rename_key.is_some()
            || !self.rename_name.is_empty()
            || self.confirm.is_some()
    }

    fn cancel_rename(&mut self, ctx: &Context) {
        self.rename_key = None;
        self.rename_name.clear();
        self.rename_focus = false;
        forget_text_state(ctx, Id::unique(RENAME_NAME_ID));
        forget_focus(ctx);
    }

    fn begin_rename(&mut self, ctx: &Context, item: &Item) {
        self.confirm = None;
        self.confirm_focus = false;
        self.rename_key = Some(item.key.clone());
        self.rename_name.clear();
        self.rename_name.push_str(&item.name);
        self.rename_focus = true;
        forget_text_state(ctx, Id::unique(RENAME_NAME_ID));
        forget_focus(ctx);
    }

    fn open_confirm(&mut self, ctx: &Context, confirm: Confirm) {
        self.cancel_rename(ctx);
        self.confirm = Some(confirm);
        self.confirm_focus = true;
    }

    fn show_ready(
        &mut self,
        ui: &mut Ui,
        view: &View,
        narrow: bool,
        new_name_id: Id,
        rename_name_id: Id,
        intent: &mut Option<Intent>,
    ) {
        if self
            .rename_key
            .as_ref()
            .is_some_and(|key| !view.entries.iter().any(|item| item.key == *key))
        {
            self.cancel_rename(ui.ctx());
        }

        let focus_ready = std::mem::take(&mut self.focus_ready);
        let focus_name = focus_ready && view.can_save;
        let focus_refresh = focus_ready && !view.can_save;

        let title = |ui: &mut Ui| {
            ui.add(
                Label::new(
                    RichText::new(tr("Workspaces"))
                        .font(semibold(text::SECTION))
                        .color(*ON_SURFACE),
                )
                .wrap(),
            );
        };
        let refresh = |ui: &mut Ui| {
            action_button(
                ui,
                Id::unique(REFRESH_ID),
                tr("Refresh"),
                ButtonKind::Quiet,
                true,
                narrow,
            )
        };
        let response = if narrow {
            title(ui);
            ui.add_space(space::S);
            refresh(ui)
        } else {
            ui.horizontal(|ui| {
                title(ui);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), t::SIZE_TOUCH_MIN),
                    Layout::right_to_left(Align::Center),
                    refresh,
                )
                .inner
            })
            .inner
        };
        if response.clicked() {
            *intent = Some(Intent::Refresh {});
        }
        if focus_refresh {
            response.request_focus();
            response.scroll_to_me(None);
        }

        ui.add_space(space::M);
        self.show_save_card(ui, view, narrow, new_name_id, focus_name, intent);

        ui.add_space(space::L);
        if view.entries.is_empty() {
            group_card(ui, |ui| {
                ui.add(
                    Label::new(
                        RichText::new(tr("No saved workspaces"))
                            .font(regular(text::BODY))
                            .color(*ON_SURFACE_VARIANT),
                    )
                    .wrap(),
                );
            });
        } else {
            for (index, item) in view.entries.iter().enumerate() {
                if index > 0 {
                    ui.add_space(space::M);
                }
                self.show_item(ui, view, item, narrow, rename_name_id, intent);
            }
        }
    }

    fn show_save_card(
        &mut self,
        ui: &mut Ui,
        view: &View,
        narrow: bool,
        name_id: Id,
        focus_name: bool,
        intent: &mut Option<Intent>,
    ) {
        let mut entered = false;
        let mut save_clicked = false;
        group_card(ui, |ui| {
            let label = ui.label(
                RichText::new(tr("Workspace name"))
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            ui.add_space(space::XS);
            let editing = ui.memory(|m| m.has_focus(name_id));
            let edit = egui::TextEdit::singleline(&mut self.save_name)
                .id(name_id)
                .min_size(egui::Vec2::splat(t::SIZE_TOUCH_MIN))
                .font(regular(text::BODY))
                .text_color(*ON_SURFACE)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(12, 10))
                .event_filter(egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                });
            let response = ui.add_enabled(view.can_save, edit).labelled_by(label.id);
            scrub_undoer(ui.ctx(), name_id);
            if focus_name && response.enabled() {
                response.request_focus();
                response.scroll_to_me(None);
            }
            entered = editing && response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

            ui.add_space(space::S);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                for template in TEMPLATES {
                    let selected = self.template == template;
                    let chip = chip_button(
                        ui,
                        template_chip_id(template),
                        tr(template_label(template)),
                        selected,
                        view.can_save,
                    );
                    if chip.clicked() && view.can_save {
                        self.template = template;
                    }
                }
            });
            ui.add_space(space::M);
            let can_submit = view.can_save && valid_draft(ui, &self.save_name);
            if narrow || ui.available_width() < 360.0 {
                let save = action_button(
                    ui,
                    Id::unique(SAVE_ID),
                    tr("Save workspace"),
                    ButtonKind::Primary,
                    can_submit,
                    true,
                );
                save_clicked = save.clicked();
            } else {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), t::SIZE_TOUCH_MIN),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        let save = action_button_sized(
                            ui,
                            Id::unique(SAVE_ID),
                            tr("Save workspace"),
                            ButtonKind::Primary,
                            can_submit,
                            false,
                            160.0,
                        );
                        save_clicked = save.clicked();
                    },
                );
            }
        });
        if (entered || save_clicked) && view.can_save {
            let trimmed = self.save_name.trim();
            if Workspace::validate_name(trimmed).is_ok() {
                let name = trimmed.to_owned();
                if intent.is_none() {
                    *intent = Some(Intent::Save {
                        name,
                        template: self.template,
                    });
                }
                self.save_name.clear();
                self.template = Template::General;
                forget_text_state(ui.ctx(), name_id);
                forget_focus(ui.ctx());
            }
        }
    }

    fn show_item(
        &mut self,
        ui: &mut Ui,
        view: &View,
        item: &Item,
        narrow: bool,
        rename_name_id: Id,
        intent: &mut Option<Intent>,
    ) {
        if self.rename_key.as_deref() == Some(item.key.as_str()) {
            self.show_rename_card(ui, item, narrow, rename_name_id, intent);
            return;
        }

        let mut restore_clicked = false;
        let mut update_clicked = false;
        let mut autosave_clicked = false;
        let mut rename_clicked = false;
        let mut delete_clicked = false;
        let autosave_label = if item.autosave {
            tr("Stop autosaving")
        } else {
            tr("Autosave layout")
        };
        let autosave_enabled = item.autosave || view.can_update;
        group_card(ui, |ui| {
            ui.add(
                Label::new(
                    RichText::new(item.name.as_str())
                        .font(semibold(text::CARD_TITLE))
                        .color(*ON_SURFACE),
                )
                .wrap(),
            );
            ui.add_space(space::XS);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::M;
                template_badge(ui, item.template);
                count_stat(ui, tr("Apps"), item.apps);
                count_stat(ui, tr("Displays"), item.displays);
            });
            ui.add_space(space::S);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                restore_clicked = action_button(
                    ui,
                    row_button_id(&item.key, "restore"),
                    tr("Restore"),
                    ButtonKind::Primary,
                    view.can_restore,
                    false,
                )
                .clicked();
                update_clicked = action_button(
                    ui,
                    row_button_id(&item.key, "update"),
                    tr("Update layout"),
                    ButtonKind::Quiet,
                    view.can_update,
                    false,
                )
                .clicked();
                autosave_clicked = action_button(
                    ui,
                    row_button_id(&item.key, "autosave"),
                    autosave_label,
                    ButtonKind::Quiet,
                    autosave_enabled,
                    false,
                )
                .clicked();
                rename_clicked = action_button(
                    ui,
                    row_button_id(&item.key, "rename"),
                    tr("Rename"),
                    ButtonKind::Quiet,
                    true,
                    false,
                )
                .clicked();
                delete_clicked = action_button(
                    ui,
                    row_button_id(&item.key, "delete"),
                    tr("Delete"),
                    ButtonKind::Danger,
                    true,
                    false,
                )
                .clicked();
            });
        });

        if view.state == State::Ready && intent.is_none() {
            if restore_clicked && view.can_restore {
                self.open_confirm(
                    ui.ctx(),
                    Confirm::Restore {
                        key: item.key.clone(),
                    },
                );
            } else if update_clicked && view.can_update {
                self.open_confirm(
                    ui.ctx(),
                    Confirm::Update {
                        key: item.key.clone(),
                    },
                );
            } else if autosave_clicked {
                if item.autosave {
                    self.cancel_rename(ui.ctx());
                    self.confirm = None;
                    self.confirm_focus = false;
                    *intent = Some(Intent::Autosave {
                        key: item.key.clone(),
                        enabled: false,
                    });
                } else if view.can_update {
                    self.open_confirm(
                        ui.ctx(),
                        Confirm::Autosave {
                            key: item.key.clone(),
                        },
                    );
                }
            } else if rename_clicked {
                self.begin_rename(ui.ctx(), item);
            } else if delete_clicked {
                self.open_confirm(
                    ui.ctx(),
                    Confirm::Delete {
                        key: item.key.clone(),
                    },
                );
            }
        }
    }

    fn show_rename_card(
        &mut self,
        ui: &mut Ui,
        item: &Item,
        narrow: bool,
        rename_name_id: Id,
        intent: &mut Option<Intent>,
    ) {
        let mut entered = false;
        let mut save_clicked = false;
        let mut cancel_clicked = false;
        group_card(ui, |ui| {
            let label = ui.label(
                RichText::new(tr("Workspace name"))
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            ui.add_space(space::XS);
            let editing = ui.memory(|m| m.has_focus(rename_name_id));
            let edit = egui::TextEdit::singleline(&mut self.rename_name)
                .id(rename_name_id)
                .min_size(egui::Vec2::splat(t::SIZE_TOUCH_MIN))
                .font(regular(text::BODY))
                .text_color(*ON_SURFACE)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(12, 10))
                .event_filter(egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                });
            let response = ui.add(edit).labelled_by(label.id);
            scrub_undoer(ui.ctx(), rename_name_id);
            if self.rename_focus && response.enabled() {
                response.request_focus();
                response.scroll_to_me(None);
                self.rename_focus = false;
            }
            entered = editing && response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.add_space(space::S);
            let can_submit = valid_draft(ui, &self.rename_name);
            if narrow || ui.available_width() < 300.0 {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    cancel_clicked = action_button(
                        ui,
                        Id::unique(RENAME_CANCEL_ID),
                        tr("Cancel"),
                        ButtonKind::Quiet,
                        true,
                        false,
                    )
                    .clicked();
                    save_clicked = action_button(
                        ui,
                        Id::unique(RENAME_SAVE_ID),
                        tr("Save"),
                        ButtonKind::Primary,
                        can_submit,
                        false,
                    )
                    .clicked();
                });
            } else {
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), t::SIZE_TOUCH_MIN),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        save_clicked = action_button(
                            ui,
                            Id::unique(RENAME_SAVE_ID),
                            tr("Save"),
                            ButtonKind::Primary,
                            can_submit,
                            false,
                        )
                        .clicked();
                        cancel_clicked = action_button(
                            ui,
                            Id::unique(RENAME_CANCEL_ID),
                            tr("Cancel"),
                            ButtonKind::Quiet,
                            true,
                            false,
                        )
                        .clicked();
                    },
                );
            }
        });

        if cancel_clicked {
            self.cancel_rename(ui.ctx());
        } else if (save_clicked || entered)
            && Workspace::validate_name(self.rename_name.trim()).is_ok()
        {
            let name = self.rename_name.trim().to_owned();
            if intent.is_none() {
                *intent = Some(Intent::Rename {
                    key: item.key.clone(),
                    name,
                });
            }
            self.cancel_rename(ui.ctx());
        }
    }

    fn show_confirm(&mut self, ctx: &Context, view: &View, intent: &mut Option<Intent>) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        let Some(item) = view
            .entries
            .iter()
            .find(|item| item.key.as_str() == confirm.key())
        else {
            self.confirm_focus = false;
            forget_focus(ctx);
            return;
        };
        let valid = match &confirm {
            Confirm::Update { .. } => view.can_update,
            Confirm::Autosave { .. } => view.can_update && !item.autosave,
            Confirm::Restore { .. } => view.can_restore,
            Confirm::Delete { .. } => true,
        };
        if !valid {
            self.confirm_focus = false;
            forget_focus(ctx);
            return;
        }
        let name = item.name.as_str();
        let focus_cancel = std::mem::take(&mut self.confirm_focus);
        match confirm_modal(ctx, &confirm, name, focus_cancel) {
            ConfirmOutcome::Keep => self.confirm = Some(confirm),
            ConfirmOutcome::Cancel => {}
            ConfirmOutcome::Intent(action) => {
                if intent.is_none() {
                    *intent = Some(action);
                }
            }
        }
    }

    fn show_state(&mut self, ui: &mut Ui, view: &View, narrow: bool, intent: &mut Option<Intent>) {
        ui.add(
            Label::new(
                RichText::new(tr("Workspaces"))
                    .font(semibold(text::SECTION))
                    .color(*ON_SURFACE),
            )
            .truncate(),
        );
        ui.add_space(space::M);
        group_card(ui, |ui| {
            let (message, spinner, action) = match view.state {
                State::Loading => (en("Loading workspaces…"), true, None),
                State::Saving => (en("Saving changes…"), true, None),
                State::Retry => (
                    en("Connection interrupted"),
                    false,
                    Some((en("Retry"), Intent::Retry {})),
                ),
                State::Conflict => (
                    en("Workspaces changed. Refresh to continue."),
                    false,
                    Some((en("Refresh"), Intent::Refresh {})),
                ),
                State::Failed => (
                    en("Could not sync workspaces"),
                    false,
                    Some((en("Refresh"), Intent::Refresh {})),
                ),
                State::Ready => return,
            };
            ui.horizontal_wrapped(|ui| {
                if spinner {
                    status_spinner(ui, 9.0);
                }
                ui.add(
                    Label::new(
                        RichText::new(tr(message))
                            .font(regular(text::BODY))
                            .color(*ON_SURFACE),
                    )
                    .wrap(),
                );
            });
            if let Some((label, action_intent)) = action {
                ui.add_space(space::M);
                let id = match &action_intent {
                    Intent::Refresh {} => Id::unique(REFRESH_ID),
                    _ => Id::unique(RETRY_ID),
                };
                let response = action_button(
                    ui,
                    id,
                    tr(label),
                    ButtonKind::Primary,
                    true,
                    narrow || ui.available_width() < 320.0,
                );
                if response.clicked() && intent.is_none() {
                    *intent = Some(action_intent);
                }
                if self.focus_state_action {
                    response.request_focus();
                    response.scroll_to_me(None);
                    self.focus_state_action = false;
                }
            }
        });
    }
}

fn valid_draft(ui: &mut Ui, draft: &str) -> bool {
    if draft.is_empty() {
        return false;
    }
    if Workspace::validate_name(draft.trim()).is_err() {
        ui.add(
            egui::Label::new(
                RichText::new(tr(
                    "Use a name of up to 128 UTF-8 bytes without control characters.",
                ))
                .color(*ERROR),
            )
            .wrap(),
        );
        return false;
    }
    true
}

fn forget_text_state(ctx: &Context, id: Id) {
    ctx.data_mut(|data| data.remove::<egui::widgets::text_edit::TextEditState>(id));
}

fn forget_focus(ctx: &Context) {
    ctx.memory_mut(|memory| {
        for id in [
            Id::unique(NEW_NAME_ID),
            Id::unique(RENAME_NAME_ID),
            Id::unique(CONFIRM_ACTION_ID),
            Id::unique(CONFIRM_CANCEL_ID),
        ] {
            memory.surrender_focus(id);
        }
    });
}

fn scrub_undoer(ctx: &Context, id: Id) {
    if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
        state.clear_undoer();
        egui::TextEdit::store_state(ctx, id, state);
    }
}

fn template_label(template: Template) -> &'static str {
    match template {
        Template::Development => en("Development"),
        Template::Office => en("Office"),
        Template::Creative => en("Creative"),
        Template::General => en("General"),
    }
}

fn template_chip_id(template: Template) -> Id {
    let index = match template {
        Template::Development => 0,
        Template::Office => 1,
        Template::Creative => 2,
        Template::General => 3,
    };
    Id::unique(("nightjar-workspaces-template", index))
}

fn row_button_id(key: &str, action: &'static str) -> Id {
    Id::unique(("nightjar-workspaces-row", key, action))
}

fn group_card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    let pad_x = space::L;
    let pad_y = space::M;
    let inner_width = (width - 2.0 * pad_x).max(0.0);
    let place = ui.painter().add(egui::Shape::Noop);
    let rect = Frame::new()
        .inner_margin(Margin::symmetric(pad_x as i8, pad_y as i8))
        .show(ui, |ui| {
            ui.set_width(inner_width);
            add(ui);
        })
        .response
        .rect;
    let fill = if high_contrast() {
        *SURFACE
    } else {
        shade::TINT_GROUP_FILL.get()
    };
    let mut shapes = Vec::new();
    glass::group(&mut shapes, ui.ctx(), rect, t::RADIUS_GROUP, fill);
    ui.painter().set(place, egui::Shape::Vec(shapes));
}

fn action_button(
    ui: &mut Ui,
    id: Id,
    label: &str,
    kind: ButtonKind,
    enabled: bool,
    full_width: bool,
) -> egui::Response {
    action_button_sized(ui, id, label, kind, enabled, full_width, 0.0)
}

fn action_button_sized(
    ui: &mut Ui,
    id: Id,
    label: &str,
    kind: ButtonKind,
    enabled: bool,
    full_width: bool,
    min_width: f32,
) -> egui::Response {
    ui.add_enabled(enabled, |ui: &mut Ui| {
        action_button_inner(ui, id, label, kind, full_width, min_width)
    })
}

fn action_button_inner(
    ui: &mut Ui,
    id: Id,
    label: &str,
    kind: ButtonKind,
    full_width: bool,
    min_width: f32,
) -> egui::Response {
    let enabled = ui.is_enabled();
    let ink = match kind {
        ButtonKind::Primary if enabled => glass::on_play(),
        ButtonKind::Danger if enabled => {
            if high_contrast() {
                *ERROR
            } else {
                shade::COLOR_ON_DANGER_FILL.get()
            }
        }
        ButtonKind::Primary | ButtonKind::Quiet | ButtonKind::Danger => *ON_SURFACE,
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(text::LABEL), ink);
    let natural = galley.size().x + 2.0 * space::L;
    let available = if ui.layout().main_wrap {
        ui.max_rect().width()
    } else {
        ui.available_width()
    }
    .max(0.0);
    let width = if full_width {
        available
    } else {
        natural.max(min_width).min(available)
    };
    let height = CONTROL_HEIGHT.max(t::SIZE_TOUCH_MIN);
    let (_, rect) = ui.allocate_space(egui::vec2(width, height));
    let response = ui.interact(rect, id, Sense::click());
    let response = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hovered = response.hovered() || response.has_focus();
    let pressed = response.is_pointer_button_down_on();
    let radius = height / 2.0;
    let mut shapes = Vec::new();
    let ctx = ui.ctx();
    match kind {
        ButtonKind::Primary if enabled => {
            glass::play(&mut shapes, ctx, rect, radius);
            lift_shapes(&mut shapes, ctx, rect, radius, hovered, pressed);
        }
        ButtonKind::Danger if enabled => {
            if high_contrast() {
                glass::solid(&mut shapes, ctx, rect, radius, *SURFACE_LOWEST);
                glass::rim(&mut shapes, ctx, rect, radius, 2.0, &|_| *ERROR);
            } else {
                glass::solid(
                    &mut shapes,
                    ctx,
                    rect,
                    radius,
                    shade::COLOR_DANGER_FILL.get(),
                );
                let line = shade::COLOR_DANGER_LINE.get();
                glass::rim(&mut shapes, ctx, rect, radius, 1.0, &|_| line);
            }
            lift_shapes(&mut shapes, ctx, rect, radius, hovered, pressed);
        }
        _ => {
            glass::control(&mut shapes, ctx, rect, radius);
            lift_shapes(
                &mut shapes,
                ctx,
                rect,
                radius,
                hovered && enabled,
                pressed && enabled,
            );
        }
    }
    ui.painter().extend(shapes);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
    if response.has_focus() {
        let mut focus_shapes = Vec::new();
        glass::focus(
            &mut focus_shapes,
            ctx,
            rect,
            radius,
            kind == ButtonKind::Primary && enabled,
        );
        ui.painter().extend(focus_shapes);
    }
    if response.clicked() {
        crate::ui::feedback_hook::report(
            ui.ctx(),
            nightjar_policy::ui_feedback_contract::Event::Confirm,
        );
    }
    response
}

fn chip_button(ui: &mut Ui, id: Id, label: &str, selected: bool, enabled: bool) -> egui::Response {
    ui.add_enabled(enabled, |ui: &mut Ui| {
        chip_button_inner(ui, id, label, selected)
    })
}

fn chip_button_inner(ui: &mut Ui, id: Id, label: &str, selected: bool) -> egui::Response {
    let enabled = ui.is_enabled();
    let ink = if selected {
        if high_contrast() {
            *SURFACE_LOWEST
        } else {
            *ON_MOON_CONTAINER
        }
    } else {
        *ON_SURFACE
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(text::LABEL), ink);
    let available = if ui.layout().main_wrap {
        ui.max_rect().width()
    } else {
        ui.available_width()
    }
    .max(0.0);
    let width = (galley.size().x + 2.0 * space::L).min(available);
    let height = t::SIZE_TOUCH_MIN;
    let (_, rect) = ui.allocate_space(egui::vec2(width, height));
    let response = ui.interact(rect, id, Sense::click());
    let response = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::RadioButton, enabled, selected, label)
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hovered = response.hovered() || response.has_focus();
    let pressed = response.is_pointer_button_down_on();
    let radius = height / 2.0;
    let mut shapes = Vec::new();
    let ctx = ui.ctx();
    if selected {
        if high_contrast() {
            glass::solid(&mut shapes, ctx, rect, radius, *ON_SURFACE);
        } else {
            let fill = if hovered || pressed {
                tint(*MOON_CONTAINER, *MOON, 0.14)
            } else {
                shade::TINT_SELECTED_FILL.get()
            };
            glass::solid(&mut shapes, ctx, rect, radius, fill);
            let hairline = shade::TINT_SELECTED_RIM_TOP.get();
            glass::rim(&mut shapes, ctx, rect, radius, 1.0, &|_| hairline);
        }
        lift_shapes(
            &mut shapes,
            ctx,
            rect,
            radius,
            hovered && enabled,
            pressed && enabled,
        );
    } else {
        glass::control(&mut shapes, ctx, rect, radius);
        lift_shapes(
            &mut shapes,
            ctx,
            rect,
            radius,
            hovered && enabled,
            pressed && enabled,
        );
    }
    ui.painter().extend(shapes);
    if selected {
        // Keep selection distinct from the focus ring without relying on hue.
        ui.painter().hline(
            rect.center().x - space::S..=rect.center().x + space::S,
            rect.bottom() - space::S,
            egui::Stroke::new(2.0, ink),
        );
    }
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
    if response.has_focus() {
        let mut focus_shapes = Vec::new();
        glass::focus(&mut focus_shapes, ctx, rect, radius, false);
        ui.painter().extend(focus_shapes);
    }
    response
}

fn template_badge(ui: &mut Ui, template: Template) {
    let text = tr(template_label(template));
    let ink = *ON_MOON_CONTAINER;
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), semibold(text::CAPTION), ink);
    let height = 26.0;
    let width = galley.size().x + 2.0 * space::S;
    let (id, rect) = ui.allocate_space(egui::vec2(width, height));
    ui.interact(rect, id, Sense::hover())
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
    if !ui.is_rect_visible(rect) {
        return;
    }
    let radius = height / 2.0;
    let mut shapes = Vec::new();
    let ctx = ui.ctx();
    if high_contrast() {
        glass::solid(&mut shapes, ctx, rect, radius, *SURFACE_LOWEST);
        glass::rim(&mut shapes, ctx, rect, radius, 1.5, &|_| {
            crate::theme::obsidian_ruby::HC_RIM
        });
    } else {
        glass::solid(&mut shapes, ctx, rect, radius, *MOON_CONTAINER);
        let hairline = shade::TINT_SELECTED_RIM_TOP.get();
        glass::rim(&mut shapes, ctx, rect, radius, 1.0, &|_| hairline);
    }
    ui.painter().extend(shapes);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
}

fn count_stat(ui: &mut Ui, label: &str, value: u32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::XS;
        ui.label(
            RichText::new(label)
                .font(regular(text::CAPTION))
                .color(*ON_SURFACE_VARIANT),
        );
        ui.label(
            RichText::new(value.to_string())
                .font(semibold(text::CAPTION))
                .color(*ON_SURFACE),
        );
    });
}

fn status_spinner(ui: &mut Ui, radius: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(radius * 2.0), Sense::hover());
    let still = ui.style().animation_time <= 0.0;
    let time = if still {
        0.0
    } else {
        ui.input(|i| i.time) as f32
    };
    let center = rect.center();
    let start = time * 4.0;
    let points: Vec<egui::Pos2> = (0..=24)
        .map(|index| {
            let angle = start + index as f32 / 24.0 * std::f32::consts::PI * 1.4;
            center + radius * 0.8 * egui::vec2(angle.cos(), angle.sin())
        })
        .collect();
    let ring = if high_contrast() { *ACCENT_TEXT } else { *MOON };
    ui.painter()
        .add(egui::Shape::line(points, egui::Stroke::new(2.5, ring)));
    if !still {
        ui.ctx().request_repaint();
    }
}

fn confirm_modal(
    ctx: &Context,
    confirm: &Confirm,
    workspace_name: &str,
    focus_cancel: bool,
) -> ConfirmOutcome {
    let question = match confirm {
        Confirm::Update { .. } => tr("Replace the saved layout for this device?"),
        Confirm::Autosave { .. } => {
            tr("Save future layout changes to this workspace on this device until disconnect?")
        }
        Confirm::Restore { .. } => tr("Restore the layout and reopen missing apps?"),
        Confirm::Delete { .. } => tr("Delete this workspace on all devices?"),
    };
    let action_label = match confirm {
        Confirm::Update { .. } => tr("Update layout"),
        Confirm::Autosave { .. } => tr("Autosave layout"),
        Confirm::Restore { .. } => tr("Restore"),
        Confirm::Delete { .. } => tr("Delete"),
    };
    let kind = match confirm {
        Confirm::Delete { .. } => ButtonKind::Danger,
        Confirm::Update { .. } | Confirm::Autosave { .. } | Confirm::Restore { .. } => {
            ButtonKind::Primary
        }
    };
    let screen = ctx.content_rect();
    let margin = crate::ui::DIALOG_MARGIN;
    let inner_width = (screen.width() - 2.0 * (margin + space::M)).clamp(80.0, 420.0);
    let stack = inner_width < 300.0;
    let mut confirm_clicked = false;
    let mut cancel_clicked = false;
    let modal = egui::Modal::new(Id::unique(CONFIRM_MODAL_ID))
        .backdrop_color(t::COLOR_PAGE_DIM)
        .frame(Frame::new().inner_margin(Margin::same(margin as i8)))
        .show(ctx, |ui| {
            glass_behind(ui, glass::Material::Panel, t::RADIUS_PANEL, margin, |ui| {
                ui.set_width(inner_width);
                ui.add(
                    Label::new(
                        RichText::new(question)
                            .font(semibold(text::BODY))
                            .color(*ON_SURFACE),
                    )
                    .wrap(),
                );
                if !workspace_name.is_empty() {
                    ui.add_space(space::S);
                    ui.add(
                        Label::new(
                            RichText::new(workspace_name)
                                .font(regular(text::BODY))
                                .color(*ON_SURFACE_VARIANT),
                        )
                        .wrap(),
                    );
                }
                ui.add_space(space::L);
                if stack {
                    let confirm_response = action_button(
                        ui,
                        Id::unique(CONFIRM_ACTION_ID),
                        action_label,
                        kind,
                        true,
                        true,
                    );
                    confirm_clicked = confirm_response.clicked();
                    ui.add_space(space::S);
                    let cancel_response = action_button(
                        ui,
                        Id::unique(CONFIRM_CANCEL_ID),
                        tr("Cancel"),
                        ButtonKind::Quiet,
                        true,
                        true,
                    );
                    cancel_clicked = cancel_response.clicked();
                    if focus_cancel {
                        cancel_response.request_focus();
                        cancel_response.scroll_to_me(None);
                    }
                } else {
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), t::SIZE_TOUCH_MIN),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            confirm_clicked = action_button_sized(
                                ui,
                                Id::unique(CONFIRM_ACTION_ID),
                                action_label,
                                kind,
                                true,
                                false,
                                0.0,
                            )
                            .clicked();
                            let cancel_response = action_button(
                                ui,
                                Id::unique(CONFIRM_CANCEL_ID),
                                tr("Cancel"),
                                ButtonKind::Quiet,
                                true,
                                false,
                            );
                            cancel_clicked = cancel_response.clicked();
                            if focus_cancel {
                                cancel_response.request_focus();
                                cancel_response.scroll_to_me(None);
                            }
                        },
                    );
                }
            });
        });
    let should_close = modal.should_close();
    if cancel_clicked || should_close {
        return ConfirmOutcome::Cancel;
    }
    if confirm_clicked {
        let intent = match confirm {
            Confirm::Update { key } => Intent::Update { key: key.clone() },
            Confirm::Autosave { key } => Intent::Autosave {
                key: key.clone(),
                enabled: true,
            },
            Confirm::Restore { key } => Intent::Restore { key: key.clone() },
            Confirm::Delete { key } => Intent::Delete { key: key.clone() },
        };
        return ConfirmOutcome::Intent(intent);
    }
    ConfirmOutcome::Keep
}

#[cfg(test)]
mod tests;
