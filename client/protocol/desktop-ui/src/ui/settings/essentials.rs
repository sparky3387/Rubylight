//! A second view of the existing controls. The catalog, stored values, search results and
//! per-setting reset actions stay in their original sections.

use super::*;

pub(super) const ESSENTIALS: &str = en("Essentials");

pub(super) fn includes(key: &str) -> bool {
    matches!(
        key,
        "width"
            | "fps"
            | "bitrate_kbps"
            | "hdr"
            | "lower_bitrate"
            | "codec"
            | "frame_pacing"
            | "controllers"
            | "audio"
    )
}

/// Keep the full description available to screen readers, keyboard users and pointers without
/// reserving space for a paragraph per row. A narrow or enlarged layout stacks the control.
pub(super) fn row(
    ui: &mut Ui,
    label: &str,
    help: &str,
    note: Option<&(String, Color32)>,
    control: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let width = ui.available_width().min(SETTINGS_W);
    let stacked = width < 500.;
    let start = ui.cursor().min;
    let divider = if high_contrast() {
        *OUTLINE_VARIANT
    } else {
        shade::TINT_SEPARATOR.get()
    };
    ui.painter()
        .hline(start.x..=start.x + width, start.y, Stroke::new(1., divider));
    let frame = Frame::new().inner_margin(egui::Margin::symmetric(8, 7));
    let response = frame.show(ui, |ui| {
        ui.set_width(width - 16.);
        ui.spacing_mut().interact_size.y = 48.;
        let name = RichText::new(tr(label))
            .font(semibold(text::SECTION))
            .color(ON_SURFACE);
        let value = |ui: &mut Ui| {
            ui.spacing_mut().combo_width = ui.available_width().min(264.);
            ui.spacing_mut().button_padding.y = 15.;
            let response = control(ui);
            name_for_readers(ui, &response, label, help);
            response
        };
        let response = if stacked {
            ui.label(name);
            value(ui)
        } else {
            ui.horizontal(|ui| {
                ui.set_min_height(48.);
                let label_w = ui.available_width() - 284.;
                ui.allocate_ui_with_layout(
                    vec2(label_w, 48.),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(egui::Label::new(name).wrap());
                    },
                );
                // Justify the hit area to the 48-point row while keeping the switch at its native size.
                ui.with_layout(
                    Layout::right_to_left(Align::Center).with_cross_justify(true),
                    value,
                )
                .inner
            })
            .inner
        };
        if response.has_focus() {
            ui.label(
                RichText::new(tr(help))
                    .font(regular(text::LABEL))
                    .color(ON_SURFACE_VARIANT),
            );
        }
        if let Some((note, ink)) = note {
            ui.label(RichText::new(note).font(regular(text::LABEL)).color(*ink));
        }
        response
    });
    response.response.on_hover_text(tr(help));
    response.inner
}

impl Launcher {
    /// Pick the destination before editing anything. The ordinary PC, game and profile editors
    /// retain their inheritance, save-on-back and confirmation behaviour.
    pub(super) fn customization(
        &mut self,
        ui: &mut Ui,
        view: &View<'_>,
        commands: &mut Vec<Command>,
    ) {
        ui.add_space(space::M);
        let open = &mut self.settings_view.customize;
        let size = Size {
            height: 48.,
            ..Size::CONTROL
        };
        let title = tr("Customize for one PC or game");
        let disclosure = button(
            ui,
            Some(if *open { Icon::Up } else { Icon::Down }),
            title,
            Tone::Quiet,
            size,
        );
        disclosure
            .widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, *open, title));
        if disclosure.clicked() {
            *open = !*open;
        }
        if !*open {
            return;
        }
        ui.add_space(space::S);
        ui.label(
            RichText::new(tr("Overrides & profiles"))
                .font(semibold(text::SECTION))
                .color(ON_SURFACE),
        );
        if let Some(profile) = self.active_profile() {
            let status = trf(
                "Streams on this network use the profile {}. The settings it changes win over the ones here.",
                &[&profile.name],
            );
            ui.label(
                RichText::new(status)
                    .font(regular(text::BODY))
                    .color(ON_SURFACE_VARIANT),
            );
        }
        let mut pc = None;
        let mut game = None;
        let pcs = test_pcs(Screen::Settings, view.hosts, |_| true);
        let visible = |host: &Host, app: &nightjar_policy::http::App| {
            !app.is_control_action()
                && !console::is_hidden(
                    &Source::of(host),
                    &app.uuid,
                    app.id as u32,
                    &self.hidden_games,
                )
        };
        let profiles = ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = size.height;
            ui.spacing_mut().button_padding.y = 15.;
            if !pcs.is_empty() {
                let button = Combo::from_id_salt("override-pc").selected_text(tr("PC settings")).show_ui(ui, |ui| {
                    for host in &pcs {
                        if ui.selectable_label(false, host.display_name()).clicked() {
                            pc = Some(*host);
                        }
                    }
                }).response;
                name_for_readers(ui, &button, en("PC settings"), en("Changes here apply only to this PC."));
            }
            if pcs.iter().any(|h| matches!(&h.apps, Apps::Loaded(apps) if apps.iter().any(|app| visible(h, app)))) {
                let button = Combo::from_id_salt("override-game").selected_text(tr("Game settings")).show_ui(ui, |ui| {
                    for host in &pcs {
                        if let Apps::Loaded(apps) = &host.apps {
                            for app in apps.iter().filter(|app| visible(host, app)) {
                                if ui.selectable_label(false, format!("{} · {}", host.display_name(), app.name)).clicked() {
                                    game = Some((*host, app.clone()));
                                }
                            }
                        }
                    }
                }).response;
                name_for_readers(ui, &button, en("Game settings"), en("Changes here apply only to this game."));
            }
            button(ui, Some(Icon::Folder), tr("Manage profiles"), Tone::Quiet, size)
        }).inner;
        if disclosure.clicked() {
            profiles.scroll_to_me(None);
        }
        self.focus_item(&profiles, "profiles-notice", false);
        if profiles.clicked() {
            self.focused_key = Some("profiles-notice".into());
            commands.push(Command::SaveSettings);
            self.open(Screen::Profiles);
        } else if let Some(host) = pc {
            commands.push(Command::SaveSettings);
            self.open_host_settings(host.id, host);
        } else if let Some((host, app)) = game {
            commands.push(Command::SaveSettings);
            self.open_app_settings(host.id, host, app);
        }
    }
}
