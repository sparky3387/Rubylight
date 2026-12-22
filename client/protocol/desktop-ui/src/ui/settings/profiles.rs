//! Profile selection, saved stream settings and optional screen and network rules.

use super::*;
use crate::network_types::Kind;

fn network_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Mobile => tr("Mobile or metered"),
        Kind::HomeWifi => tr("Home Wi-Fi"),
        Kind::Wifi => tr("Other Wi-Fi"),
        Kind::Other => tr("Ethernet or other network"),
    }
}

/// Keep the current screen or connection beside its heading when both fit. Wrap the
/// description as a unit below it when labels are long, leaving the full column available.
fn profile_section(ui: &mut Ui, title: &str, description: String) {
    let title = tr(title);
    let width = chrome::measure(ui, title, semibold(text::SECTION))
        + space::M
        + chrome::measure(ui, &description, regular(text::LABEL));
    let title = RichText::new(title)
        .font(semibold(text::SECTION))
        .color(ON_SURFACE);
    let detail = RichText::new(description)
        .font(regular(text::LABEL))
        .color(ON_SURFACE_VARIANT);
    ui.add_space(space::M);
    if width <= ui.available_width().min(SETTINGS_W) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::M;
            ui.label(title);
            ui.label(detail);
        });
    } else {
        ui.label(title);
        ui.label(detail);
    }
}

/// A saved name or screen label is user data. Translate only the static labels at the call site.
/// Give long choices room and stack both columns before they can overlap on a small window.
fn profile_row<R>(
    ui: &mut Ui,
    title: &str,
    detail: &str,
    current: bool,
    controls: impl FnOnce(&mut Ui) -> R,
) -> R {
    let mut result = None;
    group_row(ui, |ui| {
        let width = ui.available_width();
        let words = |ui: &mut Ui, space: f32| {
            ui.vertical(|ui| {
                ui.set_width(space);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new(title)
                        .font(semibold(text::BODY))
                        .color(ON_SURFACE),
                );
                let ink = if current {
                    *ACCENT_TEXT
                } else {
                    *ON_SURFACE_VARIANT
                };
                ui.label(
                    RichText::new(detail)
                        .font(regular(text::CAPTION))
                        .color(ink),
                );
            });
        };
        result = Some(if width < 500.0 {
            words(ui, width);
            ui.horizontal_wrapped(controls).inner
        } else {
            let room = (width * 0.44).clamp(258.0, 360.0);
            ui.horizontal(|ui| {
                words(ui, width - room - ui.spacing().item_spacing.x);
                ui.with_layout(Layout::right_to_left(Align::Center), controls)
                    .inner
            })
            .inner
        });
    });
    result.expect("profile row drawn")
}

fn profile_control(
    ui: &mut Ui,
    title: &str,
    detail: &str,
    control: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let response = profile_row(ui, tr(title), tr(detail), false, control);
    name_for_readers(ui, &response, title, detail);
    response
}

fn profile_choice(
    ui: &mut Ui,
    id: &str,
    entries: &[crate::config::Profile],
    selected: &mut Option<u64>,
    fallback: &str,
) -> Response {
    let name = entries
        .iter()
        .find(|p| Some(p.id) == *selected)
        .map_or(tr(fallback), |p| p.name.as_str());
    let width = ui.available_width().min(300.0);
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    let response = Combo::from_id_salt(id)
        .selected_text(name)
        .width(width)
        .show_ui(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.set_max_width(width);
            ui.selectable_value(selected, None, tr(fallback));
            for profile in entries {
                ui.selectable_value(selected, Some(profile.id), &profile.name);
            }
        })
        .response;
    response.on_hover_text(name)
}

impl Launcher {
    pub(super) fn profiles_match_search(&self) -> bool {
        if !self.settings_view.searching() {
            return false;
        }
        let words = search_words(&self.settings_view.query);
        let mut labels = vec![
            tr("Profiles"),
            tr("Overrides & profiles"),
            tr("Manage profiles"),
            tr("Saved profiles"),
            tr("Active profile"),
            tr("New profile"),
        ];
        if !cfg!(target_os = "tvos") {
            labels.extend([
                tr("Network choices"),
                tr("Home Wi-Fi"),
                tr("Other Wi-Fi"),
                tr("Choose automatically"),
            ]);
            if self.profiles.screen.is_some() {
                labels.push(tr("Profile for this screen"));
            }
        }
        labels.extend(
            self.profiles
                .entries
                .iter()
                .map(|profile| profile.name.as_str()),
        );
        found(&words, &labels)
    }

    pub(in crate::ui) fn profiles_page(&mut self, ui: &mut Ui, commands: &mut Vec<Command>) {
        let returning = self
            .settings_view
            .profile_editor
            .take()
            .map(|(id, query)| {
                self.settings_view.query = query;
                id
            })
            .filter(|&id| self.profiles.entries.iter().any(|p| p.id == id));
        let network = self.network.kind(&self.profiles.home_wifi);
        let selected = self.profiles.selected(network);
        let selected_name = selected.map_or(tr("Main settings"), |id| {
            self.profiles
                .entries
                .iter()
                .find(|p| p.id == id)
                .map_or(tr("Missing profile; main settings apply"), |p| {
                    p.name.as_str()
                })
        });
        let summary = trf(
            "Next stream: {}, then PC and game overrides.",
            &[&selected_name],
        );
        let new = ui
            .horizontal_wrapped(|ui| {
                let width = ui.available_width().min(SETTINGS_W);
                let button_width = chrome::measure(ui, tr("New profile"), semibold(text::LABEL))
                    + 2.0 * Size::CONTROL.pad
                    + 26.0;
                let room = width - button_width - ui.spacing().item_spacing.x;
                let text_width = if room >= 240.0 { room } else { width };
                ui.vertical(|ui| {
                    ui.set_width(text_width);
                    let intro = self.profiles.entries.is_empty() && !cfg!(target_os = "tvos");
                    if !intro && room >= 240.0 {
                        let height = ui
                            .painter()
                            .layout(
                                summary.clone(),
                                semibold(text::BODY),
                                *ON_SURFACE,
                                text_width,
                            )
                            .size()
                            .y;
                        ui.add_space(((Size::CONTROL.height - height) / 2.0).max(0.0));
                    }
                    ui.label(
                        RichText::new(summary)
                            .font(semibold(text::BODY))
                            .color(ON_SURFACE),
                    );
                    if intro {
                        ui.label(
                            RichText::new(tr("Different settings for different networks."))
                                .font(regular(text::LABEL))
                                .color(ON_SURFACE_VARIANT),
                        );
                    }
                });
                button(
                    ui,
                    Some(Icon::Plus),
                    tr("New profile"),
                    Tone::Primary,
                    Size::CONTROL,
                )
            })
            .inner;
        self.focus_item(
            &new,
            "new-profile",
            returning.is_none() && self.profiles.entries.is_empty(),
        );
        if new.clicked() {
            self.ask(Dialog::ProfileName {
                id: None,
                name: String::new(),
                settings: Overrides::default(),
                error: None,
            });
        }
        let mut dirty = false;
        if !self.profiles.entries.is_empty() {
            ui.add_space(space::S);
            let before = self.profiles.active;
            let active = profile_control(
                ui,
                en("Active profile"),
                en("Main settings apply wherever the profile has no override."),
                |ui| {
                    profile_choice(
                        ui,
                        "active-profile",
                        &self.profiles.entries,
                        &mut self.profiles.active,
                        en("Main settings"),
                    )
                },
            );
            self.focus_item(&active, "active-profile", returning.is_none());
            dirty |= self.profiles.active != before;
            section(ui, "Saved profiles");
            dirty |= self.saved_profiles(ui, selected, returning, commands);
        }
        // tvOS has a single screen and no SSID or mobile-data rules.
        if !cfg!(target_os = "tvos") {
            if let Some(screen) = self
                .profiles
                .screen
                .clone()
                .filter(|_| !self.profiles.entries.is_empty())
            {
                let display = if screen.name.chars().all(|c| c.is_ascii_digit()) {
                    trf("Display: {}", &[&screen.name])
                } else {
                    trf("Nightjar is on {}.", &[&screen.name])
                };
                profile_section(ui, en("This screen"), display);
                let kept = self.profiles.for_screen();
                let mut chosen = kept;
                profile_control(
                    ui,
                    en("Profile for this screen"),
                    en(
                        "A stream started on this screen uses this profile, ahead of the network choices.",
                    ),
                    |ui| {
                        profile_choice(
                            ui,
                            "screen-profile",
                            &self.profiles.entries,
                            &mut chosen,
                            en("Follow the network choices"),
                        )
                    },
                );
                if chosen != kept {
                    if let Some(id) = chosen {
                        self.profiles.keep_for_screen(id, Some(&screen));
                    } else if let Some(id) = kept {
                        self.profiles.keep_for_screen(id, None);
                    }
                    dirty = true;
                }
            }
            let mut network_label = if let Some(error) = &self.network.error {
                format!("{} · {error}", tr("Network details unavailable"))
            } else {
                let mut label = network_name(network).to_owned();
                if self.network.wifi && self.network.ssid.is_none() {
                    label.push_str(" · ");
                    label.push_str(tr("Wi-Fi name unavailable"));
                }
                label
            };
            if self.network.link_mbps > 0 {
                network_label.push_str(" · ");
                network_label.push_str(&trf("Link speed: {} Mbps", &[&self.network.link_mbps]));
            }
            profile_section(ui, en("Network choices"), network_label);
            dirty |= self.profile_rules(ui);
            dirty |= self.mobile_limit(ui);
        }
        if dirty {
            commands.push(Command::SaveProfiles);
            ui.ctx().request_repaint();
        }
    }

    fn saved_profiles(
        &mut self,
        ui: &mut Ui,
        selected: Option<u64>,
        returning: Option<u64>,
        commands: &mut Vec<Command>,
    ) -> bool {
        let mut forget = None;
        let mut dialog = None;
        let mut return_focus = None;
        for profile in &self.profiles.entries {
            let id = profile.id;
            let current = selected == Some(id);
            let mut state = if current {
                tr("Active for new streams")
            } else {
                tr("Saved profile")
            }
            .to_owned();
            if current && self.profiles.active != selected && self.profiles.for_screen().is_none() {
                state.push_str(" · ");
                state.push_str(network_name(self.network.kind(&self.profiles.home_wifi)));
            }
            if let Some(screen) = &profile.display_matcher {
                state.push_str(" · ");
                state.push_str(&trf("Kept for {}", &[&screen.name]));
            }
            ui.push_id(id, |ui| {
                profile_row(ui, &profile.name, &state, current, |ui| {
                    let edit = button(
                        ui,
                        Some(Icon::Pencil),
                        tr("Edit"),
                        Tone::Quiet,
                        Size::CONTROL,
                    );
                    if edit.clicked() {
                        commands.push(Command::ProfileSettings(id));
                    }
                    ui.spacing_mut().interact_size.y = Size::CONTROL.height;
                    let more = ui
                        .menu_button(tr("More"), |ui| {
                            if profile.display_matcher.is_some()
                                && ui.button(tr("Forget screen")).clicked()
                            {
                                forget = Some(id);
                                ui.close();
                            }
                            if ui.button(tr("Rename")).clicked() {
                                dialog = Some(Dialog::ProfileName {
                                    id: Some(id),
                                    name: profile.name.clone(),
                                    settings: Overrides::default(),
                                    error: None,
                                });
                                ui.close();
                            }
                            if ui.button(tr("Duplicate")).clicked() {
                                dialog = Some(Dialog::ProfileName {
                                    id: None,
                                    name: String::new(),
                                    settings: profile.settings.clone(),
                                    error: None,
                                });
                                ui.close();
                            }
                            if ui.button(tr("Delete")).clicked() {
                                dialog = Some(Dialog::DeleteProfile {
                                    id,
                                    name: profile.name.clone(),
                                });
                                ui.close();
                            }
                        })
                        .response;
                    for (response, label) in [(&edit, tr("Edit")), (&more, tr("More"))] {
                        ui.ctx().accesskit_node_builder(response.id, |node| {
                            node.set_label(format!("{label}, {}", profile.name));
                            node.set_description(state.as_str());
                        });
                    }
                    if returning == Some(id) {
                        return_focus = Some(edit);
                    }
                });
            });
        }
        if let Some(edit) = return_focus {
            self.focus_screen = false;
            edit.request_focus();
            self.reveal(&edit);
        }
        if let Some(dialog) = dialog {
            self.ask(dialog);
        }
        if let Some(id) = forget {
            self.profiles.keep_for_screen(id, None);
        }
        forget.is_some()
    }

    fn profile_rules(&mut self, ui: &mut Ui) -> bool {
        let before = self.profiles.automatic;
        profile_control(
            ui,
            en("Choose automatically"),
            en("Select a profile when a stream starts on this network."),
            |ui| toggle(ui, &mut self.profiles.automatic),
        );
        let mut dirty = before != self.profiles.automatic;
        if !self.profiles.automatic {
            return dirty;
        }
        if !self.profiles.entries.is_empty() {
            for (id, title, selected) in [
                (
                    "mobile-profile",
                    en("Mobile or metered"),
                    &mut self.profiles.mobile,
                ),
                ("home-profile", en("Home Wi-Fi"), &mut self.profiles.home),
                ("wifi-profile", en("Other Wi-Fi"), &mut self.profiles.wifi),
            ] {
                let before_rule = *selected;
                profile_control(
                    ui,
                    title,
                    en("An unset rule follows your active profile."),
                    |ui| {
                        profile_choice(
                            ui,
                            id,
                            &self.profiles.entries,
                            selected,
                            en("Active profile"),
                        )
                    },
                );
                dirty |= *selected != before_rule;
            }
        }
        dirty |= self.home_wifi(ui);
        dirty
    }

    fn home_wifi(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        ui.label(tr(
            "Home Wi-Fi names stay on this device. Names are case-sensitive.",
        ));
        if !self.ssid_supported {
            ui.label(tr("macOS restricts Wi-Fi network names (SSIDs) without Location Services permission, so Wi-Fi connections match Other Wi-Fi instead of Home Wi-Fi."));
        }
        ui.add_enabled_ui(self.ssid_supported, |ui| {
            ui.horizontal_wrapped(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.home_wifi_name)
                        .desired_width((ui.available_width() - 90.0).clamp(112.0, 260.0))
                        .hint_text(tr("Wi-Fi name"))
                        .char_limit(32),
                );
                ui.ctx()
                    .accesskit_node_builder(edit.id, |node| node.set_label(tr("Wi-Fi name")));
                // Trimmed, so a name typed with stray spaces is added as it will be matched, and
                // Enter in the field adds it as the button does.
                let name = self.home_wifi_name.trim().to_owned();
                let valid = self.ssid_supported
                    && !name.is_empty()
                    && name.len() <= 32
                    && !self.profiles.home_wifi.contains(&name)
                    && self.profiles.home_wifi.len() < 50;
                let submitted = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if ui
                    .add_enabled(valid, egui::Button::new(tr("Add")))
                    .clicked()
                    || (valid && submitted)
                {
                    self.profiles.home_wifi.push(name);
                    self.home_wifi_name.clear();
                    dirty = true;
                }
                if self.ssid_supported
                    && let Some(ssid) = &self.network.ssid
                    && ui
                        .add_enabled(
                            !self.profiles.home_wifi.contains(ssid)
                                && self.profiles.home_wifi.len() < 50,
                            egui::Button::new(tr("Add current Wi-Fi")),
                        )
                        .clicked()
                {
                    self.profiles.home_wifi.push(ssid.clone());
                    dirty = true;
                }
            });
        });
        if self.ssid_supported && self.wants_text_pad() {
            ui.add_space(space::S);
            text_pad(ui, &mut self.home_wifi_name, Some(32));
        }
        let wifi_before = self.profiles.home_wifi.len();
        self.profiles.home_wifi.retain(|name| {
            !ui.horizontal_wrapped(|ui| {
                ui.label(name);
                let remove = text_button(ui, "Remove");
                ui.ctx().accesskit_node_builder(remove.id, |node| {
                    node.set_label(format!("{}, {name}", tr("Remove")));
                });
                remove.clicked()
            })
            .inner
        });
        dirty |= self.profiles.home_wifi.len() != wifi_before;

        dirty
    }

    fn mobile_limit(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        let before_limit = self.profiles.mobile_limit_kbps;
        let limit_resp = profile_control(
            ui,
            en("Mobile data bitrate limit"),
            en(
                "Also applies to metered Wi-Fi or Ethernet, after all profile, PC and game overrides. 0 means no limit.",
            ),
            |ui| {
                step_value(
                    ui,
                    &mut self.profiles.mobile_limit_kbps,
                    0..=500_000,
                    1000.0,
                    |d| d.speed(100).suffix(" kbps"),
                )
            },
        );
        let drag_dirty_id = Id::unique("mobile-limit-drag-dirty");
        let limit_edited = self.profiles.mobile_limit_kbps != before_limit || limit_resp.changed();
        if limit_resp.dragged() {
            if limit_edited {
                ui.ctx().data_mut(|d| d.insert_temp(drag_dirty_id, true));
            }
        } else {
            let was_dragging = ui.ctx().data_mut(|d| {
                let had = d.get_temp::<bool>(drag_dirty_id).unwrap_or(false);
                d.remove::<bool>(drag_dirty_id);
                had
            });
            if was_dragging || limit_edited {
                dirty = true;
            }
        }
        dirty
    }
}
