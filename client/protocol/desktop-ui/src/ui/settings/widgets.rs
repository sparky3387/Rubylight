//! Settings row widget rendering, section rail/chips, scope strip, search field, and notices.

use super::*;

/// How a row in a scoped settings page (PC, game, or profile) relates to the inherited value.
pub(super) enum LayerState {
    /// Inherited from main settings, a PC, or a profile.
    Inherited(String),
    /// Customized in this scope, showing the scope tag and what it would inherit otherwise.
    Customized {
        scope: &'static str,
        otherwise: String,
    },
}

/// Optional contextual visual preview payload for a setting row.
pub(super) struct PreviewSlot {
    pub(super) id: &'static str,
    pub(super) kind: Preview,
    pub(super) picture: Picture,
    pub(super) caption: &'static str,
    pub(super) open: bool,
    pub(super) toggled: bool,
}

pub(super) fn reset_id(screen: Screen) -> Id {
    Id::unique(("settings-reset", screen))
}

/// Cancel takes the original button's place and focus. Repeating A or Enter cannot clear
/// settings without first moving to the separate confirmation button.
pub(super) fn reset_actions(
    ui: &mut Ui,
    screen: Screen,
    confirm: &mut bool,
    ask: &str,
    apply: &str,
) -> (Response, bool) {
    let pending = *confirm;
    let label = if pending { tr("Cancel") } else { tr(ask) };
    let button = button_with(
        ui,
        Some(reset_id(screen)),
        None,
        label,
        None,
        Tone::Quiet,
        Size {
            height: 48.,
            ..Size::CONTROL
        },
    );
    if button.clicked() {
        *confirm = !pending;
    }
    let applied = pending && primary_button(ui, apply).clicked();
    if applied {
        *confirm = false;
        button.request_focus();
    }
    (button, applied)
}

impl Launcher {
    /// Above a PC's, game's or profile's settings: a flat inline scope strip stating whether
    /// defaults are inherited or customized, what this scope affects, and how to clear all overrides
    /// without leaving the page.
    pub(super) fn layer_header(&mut self, ui: &mut Ui) {
        let clear = if matches!(self.screen, Screen::AppSettings(_)) {
            en("Clear all for this game")
        } else {
            en("Reset overrides")
        };
        let explain = match self.screen {
            Screen::ProfileSettings(_) => en("In this profile"),
            Screen::HostSettings(_) => en("For this PC"),
            _ => en("For this game"),
        };
        // The rows set here, and the settings set here that have no row (e.g. from a newer build
        // or the stream menu): Clear all clears those too.
        let rows = SECTION_KEYS.iter().flat_map(|keys| keys.iter());
        let in_rows = rows
            .clone()
            .filter(|keys| self.edit_overrides.has(keys))
            .count();
        let without_row = self
            .edit_overrides
            .keys()
            .filter(|key| !rows.clone().any(|keys| keys.contains(key)))
            .count();
        let set = in_rows + without_row;
        let count = match set {
            0 if self
                .inherited_from
                .iter()
                .all(|(layer, _)| layer.is_empty()) =>
            {
                tr("Using main settings").to_owned()
            }
            0 => tr("Using inherited settings").to_owned(),
            1 => tr("1 setting is set here.").to_owned(),
            n => trf("{} settings are set here.", &[&n]),
        };
        let hidden = match without_row {
            0 => None,
            1 => Some(tr("1 of them has no row on this page; Clear all clears it too.").to_owned()),
            n => Some(trf(
                "{} of them have no row on this page; Clear all clears them too.",
                &[&n],
            )),
        };
        let confirm = &mut self.settings_view.confirm_reset;
        if set == 0 {
            *confirm = false;
        }
        let mut cleared = false;
        let width = ui.available_width().min(SETTINGS_W);
        let stacked = width < 520.0 || safe_area::duo_narrow(ui.ctx());
        let render_words = |ui: &mut Ui, max_w: f32| {
            ui.vertical(|ui| {
                ui.set_width(max_w);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(tr(explain))
                            .font(semibold(text::BODY))
                            .color(ON_SURFACE),
                    );
                    ui.label(
                        RichText::new(&count)
                            .font(regular(text::LABEL))
                            .color(ON_SURFACE_VARIANT),
                    );
                });
                ui.label(
                    RichText::new(tr("Only settings you change here override your defaults."))
                        .font(regular(text::LABEL))
                        .color(ON_SURFACE_VARIANT),
                );
                if let Some(hidden) = &hidden {
                    ui.label(
                        RichText::new(hidden)
                            .font(regular(text::CAPTION))
                            .color(*ON_SURFACE_VARIANT),
                    );
                }
            });
        };
        let mut render_action = |ui: &mut Ui| {
            if set == 0 {
                return;
            }
            cleared = reset_actions(ui, self.screen, confirm, clear, en("Clear all")).1;
        };
        let strip = ui.allocate_ui(vec2(width, 0.0), |ui| {
            ui.set_width(width);
            if stacked {
                render_words(ui, width);
                if set > 0 {
                    ui.add_space(space::S);
                    ui.horizontal_wrapped(|ui| render_action(ui));
                }
            } else {
                let action_reserve = if set > 0 { 260.0 } else { 0.0 };
                let words_w = (width - action_reserve).max(200.0);
                ui.horizontal(|ui| {
                    render_words(ui, words_w);
                    if set > 0 {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            render_action(ui);
                        });
                    }
                });
            }
            ui.add_space(space::M);
        });
        let divider_y = strip.response.rect.bottom();
        let divider_color = if high_contrast() {
            *OUTLINE_VARIANT
        } else {
            shade::TINT_SEPARATOR.get()
        };
        ui.painter().line_segment(
            [
                Pos2::new(strip.response.rect.left(), divider_y),
                Pos2::new(strip.response.rect.left() + width, divider_y),
            ],
            Stroke::new(1.0, divider_color),
        );
        ui.add_space(space::M);
        if cleared {
            self.edit_overrides = Overrides::default();
            self.edit_settings = self.inherited_settings.clone();
            // The scope has no Clear all button left to take focus.
            self.settings_view.focus_rows = true;
        }
    }

    /// The search field: a flat neutral input with magnifier, clear button, and ruby focus border.
    /// Ctrl+F reaches it.
    pub(super) fn search_field(&mut self, ui: &mut Ui) {
        let keys_named = self.input_source.names_keys();
        let view = &mut self.settings_view;
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, SIDE_ITEM_H), Sense::hover());
        let focused = ui.memory(|m| m.has_focus(search_id()));
        let hovered = ui.rect_contains_pointer(rect);
        let round = radius::CONTROL;
        let fill = if high_contrast() {
            *SURFACE_LOWEST
        } else if focused || hovered {
            *SURFACE
        } else {
            *SURFACE_LOW
        };
        let border = if high_contrast() {
            Stroke::new(
                if focused { 2.0 } else { 1.5 },
                crate::theme::obsidian_ruby::HC_RIM,
            )
        } else if focused {
            Stroke::new(1.25, *MOON)
        } else if hovered {
            Stroke::new(1.0, *OUTLINE)
        } else {
            Stroke::new(1.0, *OUTLINE_VARIANT)
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(round),
            fill,
            border,
            StrokeKind::Inside,
        );
        // The magnifier: a ring and its handle, tinted ruby while active.
        let glass = Pos2::new(rect.left() + 20.0, rect.center().y - 1.5);
        let icon_color = if focused || !view.query.is_empty() {
            *ACCENT_TEXT
        } else {
            *ON_SURFACE_VARIANT
        };
        let stroke = Stroke::new(1.8, icon_color);
        ui.painter().circle_stroke(glass, 5.5, stroke);
        ui.painter()
            .line_segment([glass + vec2(4.2, 4.2), glass + vec2(8.5, 8.5)], stroke);
        let clear_w = if view.query.is_empty() {
            0.0
        } else {
            CONTROL_HEIGHT
        };
        let field = Rect::from_min_max(
            Pos2::new(rect.left() + 38.0, rect.top()),
            Pos2::new(rect.right() - 8.0 - clear_w, rect.bottom()),
        );
        let edit = ui
            .scope_builder(
                UiBuilder::new()
                    .max_rect(field)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut view.query)
                            .id(search_id())
                            .frame(Frame::NONE)
                            .font(regular(text::BODY))
                            .text_color(*ON_SURFACE)
                            .hint_text(RichText::new(tr("Search settings")).color(OUTLINE))
                            .desired_width(field.width())
                            // The words and the hint on the magnifier's line, not at the field's top.
                            .min_size(vec2(field.width(), field.height()))
                            .align(egui::Align2::LEFT_CENTER)
                            .char_limit(60)
                            // Up and Down leave the field, as from any other control.
                            .event_filter(egui::EventFilter {
                                horizontal_arrows: true,
                                ..Default::default()
                            }),
                    )
                },
            )
            .inner;
        name_for_readers(
            ui,
            &edit,
            en("Search settings"),
            en("Finds settings in every section by their name or description."),
        );
        if edit.changed() {
            view.to_top = true;
            view.confirm_reset = false;
        }
        // The shortcut, where the field is empty and waiting, and only where the placeholder ends
        // before it: a long one (French) in a narrow column keeps the field to itself.
        if view.query.is_empty() && !focused && keys_named && safe_area::shows_focus(ui.ctx()) {
            let shortcut = if cfg!(target_os = "macos") {
                "Cmd+F"
            } else {
                tr("Ctrl+F")
            };
            let key =
                ui.painter()
                    .layout_no_wrap(shortcut.to_owned(), regular(text::CAPTION), *OUTLINE);
            let at = Pos2::new(
                rect.right() - 14.0 - key.size().x,
                rect.center().y - key.size().y / 2.0,
            );
            let hint = ui
                .painter()
                .layout_no_wrap(
                    tr("Search settings").to_owned(),
                    regular(text::BODY),
                    *OUTLINE,
                )
                .size()
                .x;
            if at.x > field.left() + hint.max(120.0) + 16.0 {
                ui.painter().galley(at, key, *OUTLINE);
            }
        }
        if !view.query.is_empty() {
            let spot = Rect::from_center_size(
                Pos2::new(rect.right() - CONTROL_HEIGHT / 2.0 - 2.0, rect.center().y),
                Vec2::splat(32.0),
            );
            let clear = ui
                .interact(spot, search_id().with("clear"), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            clear.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, tr("Clear search"))
            });
            if clear.hovered() || clear.has_focus() {
                ui.painter().rect_filled(
                    spot,
                    CornerRadius::same(radius::CONTROL),
                    *SURFACE_HIGHEST,
                );
            }
            let c = spot.center();
            let cross = Stroke::new(2.0, *ON_SURFACE);
            ui.painter()
                .line_segment([c + vec2(-5.0, -5.0), c + vec2(5.0, 5.0)], cross);
            ui.painter()
                .line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], cross);
            focus_ring(ui, spot, &clear, radius::CONTROL);
            if clear.clicked() {
                view.query.clear();
                view.to_top = true;
                edit.request_focus();
            }
        }
        if edit.has_focus() {
            focus_ring_around(ui, rect, round);
        }
        view.search_focused = edit.has_focus();
    }

    /// Profiles, then the sections, the current one marked. While searching each that found rows
    /// says how many, and a click on any ends the search; on a PC's, game's or profile's settings
    /// each says how many it sets. Returns each section entry's id, and whether Profiles was chosen.
    pub(super) fn section_list(
        &mut self,
        ui: &mut Ui,
        sections: &[&'static str],
        layered: bool,
        commands: &mut Vec<Command>,
    ) -> (Vec<(&'static str, Id)>, bool) {
        let searching = self.settings_view.searching();
        let mut entries = Vec::new();
        ui.add_space(SIDE_INSET);
        // Simple first: the sections most people need, then a subtle divider and More settings,
        // which unfolds Profiles and the sections of detail under it.
        let mut profiles = false;
        let open = layered || self.settings_view.rail_open();
        let mut toggled = false;
        let ordered: Vec<&'static str> = if layered {
            sections.to_vec()
        } else {
            sections
                .iter()
                .copied()
                .filter(|s| !rail_folded(s))
                .chain(sections.iter().copied().filter(|s| rail_folded(s)))
                .collect()
        };
        let mut fold_drawn = layered;
        for name in &ordered {
            if !fold_drawn && rail_folded(name) {
                fold_drawn = true;
                if !searching {
                    let sep_y = ui.cursor().top() + 2.0;
                    let sep_color = if high_contrast() {
                        *OUTLINE_VARIANT
                    } else {
                        shade::TINT_SEPARATOR.get()
                    };
                    ui.painter().line_segment(
                        [
                            Pos2::new(ui.max_rect().left() + SIDE_INSET + 10.0, sep_y),
                            Pos2::new(ui.max_rect().right() - SIDE_INSET - 10.0, sep_y),
                        ],
                        Stroke::new(1.0, sep_color),
                    );
                    ui.add_space(6.0);
                    let more = rail_fold_item(ui, open);
                    self.focus_item(&more, "rail-more", false);
                    toggled = more.clicked();
                }
                if open {
                    let item =
                        section_item(ui, en("Profiles"), false, Badge::None, egui::Role::Link);
                    name_for_readers(
                        ui,
                        &item,
                        en("Profiles"),
                        en("Different settings for different networks."),
                    );
                    self.focus_item(&item, "profiles-link", false);
                    profiles = item.clicked();
                }
            }
            if !open && rail_folded(name) {
                continue;
            }
            let at = section_index(name);
            let badge = if *name == ESSENTIALS {
                Badge::None
            } else if searching {
                Badge::Found(self.settings_view.found[at])
            } else if layered {
                Badge::Set(
                    SECTION_KEYS[at]
                        .iter()
                        .filter(|keys| self.edit_overrides.has(keys))
                        .count(),
                )
            } else {
                Badge::None
            };
            let current = !searching && self.settings_view.section == *name;
            let item = section_item(ui, name, current, badge, egui::Role::Tab);
            self.focus_item(&item, &format!("section-{name}"), false);
            entries.push((*name, item.id));
            if item.clicked() {
                self.settings_view.open(name);
            }
        }
        // Nothing folds on an Apple TV (`rail_folded`): Profiles closes the list.
        if !fold_drawn && !searching {
            let item = section_item(ui, en("Profiles"), false, Badge::None, egui::Role::Link);
            name_for_readers(
                ui,
                &item,
                en("Profiles"),
                en("Different settings for different networks."),
            );
            self.focus_item(&item, "profiles-link", false);
            profiles = item.clicked();
        }
        if toggled {
            self.toggle_more_settings(commands);
        }
        ui.add_space(SIDE_INSET - ui.spacing().item_spacing.y);
        (entries, profiles)
    }
}

/// A setting's row, or None while it is not shown (another section, a closed fold, a setting it
/// depends on, or the search passes it). `keys` empty: an action row (`Rows::action`), with no
/// default and no scope state.
pub(in crate::ui) fn setting_row(
    ui: &mut Ui,
    settings: &mut Settings,
    rows: &mut Rows<'_>,
    keys: &[&'static str],
    label: &str,
    description: &str,
    control: impl FnOnce(&mut Ui, &mut Settings) -> Response,
) -> Option<Response> {
    let (action, mut note, room) = (
        rows.action.take(),
        rows.note.take(),
        std::mem::take(&mut rows.room),
    );
    let (reason, held, defer_reset, custom_reset) = (
        rows.idle.take(),
        std::mem::take(&mut rows.held),
        std::mem::take(&mut rows.defer_reset),
        rows.custom_reset.take(),
    );
    let id = keys.first().copied().or(action).unwrap_or_default();
    let has_reason = reason.is_some();
    let kept_id = egui::Id::unique(("setting row in use", id));
    if !rows.accepts(id) {
        let _ = rows.preview.take();
        let _ = rows.preview_override.take();
        rows.preview_matched = false;
        if (has_reason || !super::rows::main_row(id))
            && ui.ctx().data(|d| d.get_temp::<egui::Id>(kept_id)).is_some()
        {
            ui.ctx().data_mut(|d| d.remove::<egui::Id>(kept_id));
        }
        return None;
    }
    // A row that does nothing now still shows while it holds another value than its default, or
    // the PC's, game's or profile's layer sets it, so the value can be seen and set back.
    // Customized rows behind "More … settings" are also surfaced outside the closed fold so
    // non-default settings are never hidden (`nightjar#422`).
    let need_idle = has_reason && !rows.searching();
    let foldable = !super::rows::main_row(id) && !cfg!(target_os = "tvos") && !rows.searching();
    let check_changed = need_idle || foldable;
    let changed = check_changed
        && (held
            || custom_reset.is_some_and(|(_, differs)| differs)
            || (custom_reset.is_none()
                && keys.first().is_some_and(|key| {
                    value_text_for(key, settings, &rows.display, rows.style, rows.tv)
                        != value_text_for(key, rows.defaults, &rows.display, rows.style, rows.tv)
                }))
            || rows
                .layer
                .as_ref()
                .is_some_and(|(_, overrides)| !keys.is_empty() && overrides.has(keys)));
    // A row whose own control had focus or was dragged when last drawn stays while that control still
    // has it, so setting it back to its default does not take the row from under the slider or the focus.
    let in_use_id = check_changed
        .then(|| ui.ctx().data(|d| d.get_temp::<egui::Id>(kept_id)))
        .flatten();
    let kept = check_changed
        && !changed
        && in_use_id.is_some_and(|c| {
            ui.ctx().dragged_id() == Some(c) || ui.ctx().memory(|m| m.focused() == Some(c))
        });
    let idle = need_idle && !changed && !kept;
    let pinned = foldable && (changed || kept);
    let shows = rows.shows(ui, id, label, description, idle, pinned);
    // Contextual preview: stays tucked away behind "Show details" until the user opens it,
    // changes this setting, or searches for words inside its diagram legend.
    let preview = rows.preview.take();
    let preview_override = rows.preview_override.take();
    let preview_matched = std::mem::take(&mut rows.preview_matched);
    if !shows {
        if in_use_id.is_some() {
            ui.ctx().data_mut(|d| d.remove::<egui::Id>(kept_id));
        }
        return None;
    }
    let was_preview_open =
        preview.is_some() && (rows.open_previews.contains(&id) || preview_matched);
    let card = std::cell::RefCell::new(None::<PreviewSlot>);
    let mut auto_open_preview = false;
    let build_card = |s: &Settings, opened_now: bool| {
        if let Some(kind) = preview {
            let (picture, caption) = if opened_now {
                // Re-read from updated settings so the preview matches the choice made this frame.
                (kind.picture(s), kind.caption(s))
            } else if let Some(over) = preview_override {
                over
            } else {
                (kind.picture(s), kind.caption(s))
            };
            *card.borrow_mut() = Some(PreviewSlot {
                id,
                kind,
                picture,
                caption,
                open: was_preview_open || opened_now,
                toggled: false,
            });
        }
    };
    if let Some(reason) = reason.filter(|_| note.is_none()) {
        note = Some((reason, *ON_SURFACE_VARIANT));
    }
    let first = keys.first().copied();
    let second = first.is_some_and(|k| rows.reset_drawn.contains(&k));
    if let Some(k) = first {
        rows.reset_drawn.push(k);
    }
    let note = note.as_ref();
    let action_width = |text: &str, size: Size| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), semibold(size.font), *ON_SURFACE)
            .size()
            .x
            + 2.0 * size.pad
    };
    let response = match (rows.layer.as_mut(), first) {
        (Some((inherited, overrides)), Some(key)) => {
            let inherited = *inherited;
            let own = overrides.has(keys);
            // A PC without display arrangements offers the virtual switch alone. Keeping that
            // switch should save exactly what choosing the visible option would have saved.
            let display_choice = (key == "host_display"
                && !rows.display_modes
                && inherited.host_display != HostDisplay::HostDefault)
                .then(|| Settings {
                    host_display: HostDisplay::HostDefault,
                    ..inherited.clone()
                });
            let choice = display_choice.as_ref().unwrap_or(inherited);
            let inherited_val = value_text_for(key, choice, &rows.display, rows.style, rows.tv);
            let source = rows
                .sources
                .iter()
                .find(|(layer, _)| layer.has(keys))
                .map_or(tr("From main settings"), |(_, from)| from.as_str());
            let state = if own {
                LayerState::Customized {
                    scope: rows.own,
                    otherwise: trf("Otherwise {}", &[&inherited_val]),
                }
            } else {
                LayerState::Inherited(source.to_owned())
            };
            let size = Size {
                height: 48.0,
                pad: 6.0,
                font: text::CAPTION,
                ..Size::CONTROL
            };
            // Both actions occupy one target. Keeping a choice doesn't move its Reset or the
            // value beside it, and custom inputs for the same keys need no second action.
            let width = if second {
                0.0
            } else {
                action_width(tr("Keep this value"), size).max(action_width(tr("Reset"), size))
            };
            settings_row(
                ui,
                label,
                description,
                note,
                Some(state),
                own,
                width + room,
                &card,
                |ui| {
                    // Direct editing captures the changed keys for this scope without requiring a
                    // separate checkbox step; Reset restores the inherited value in one click.
                    let chose = chosen(ui);
                    let before = chose.then(|| settings.keys_digest(keys));
                    let preview_before = (preview.is_some() && chose).then(|| settings.digest());
                    let value = control(ui, settings);
                    name_for_readers(ui, &value, label, description);
                    ui.ctx().accesskit_node_builder(value.id, |node| {
                        let context = if own { tr(rows.own) } else { source };
                        let hint = node.description().unwrap_or(tr(description));
                        node.set_description(format!("{context}. {hint}"));
                    });
                    let changed = before.is_some_and(|b| settings.keys_digest(keys) != b);
                    if changed {
                        overrides.capture(settings, picked_keys(keys, settings));
                    }
                    let preview_changed = preview_before.is_some_and(|b| settings.digest() != b)
                        || (preview.is_some() && value.changed());
                    if preview_changed {
                        auto_open_preview = true;
                    }
                    if !second {
                        let action = if own {
                            tr("Reset")
                        } else {
                            tr("Keep this value")
                        };
                        let button = button_at_least(
                            ui,
                            Some(rows.layer_id.with(key)),
                            None,
                            action,
                            None,
                            Tone::Plain,
                            size,
                            width,
                        );
                        let name = if own {
                            trf("Reset {} to its default, {}", &[&tr(label), &inherited_val])
                        } else {
                            format!("{action}, {}, {inherited_val}, {}", tr(label), tr(rows.own))
                        };
                        ui.ctx().accesskit_node_builder(button.id, |node| {
                            node.set_label(name.as_str());
                            node.set_description(if own { source } else { tr(description) });
                        });
                        let tooltip = if own {
                            format!("{source} · {inherited_val}")
                        } else {
                            name
                        };
                        if button.on_hover_text(tooltip).clicked() {
                            if own {
                                overrides.clear(keys);
                                *settings = overrides.apply(inherited);
                            } else if !changed {
                                // Keep the stored choice (including Auto/Native), not a widget's
                                // clamped display value or the resolution it happens to imply.
                                overrides.capture(choice, picked_keys(keys, choice));
                                if display_choice.is_some() {
                                    *settings = overrides.apply(inherited);
                                }
                            }
                        }
                    }
                    build_card(settings, preview_changed);
                    value
                },
            )
        }
        (None, Some(_)) if rows.open == ESSENTIALS && rows.words.is_empty() => {
            essentials::row(ui, label, description, note, |ui| control(ui, settings))
        }
        (None, Some(key)) => {
            let reset_w = action_width(
                tr("Reset"),
                Size {
                    pad: 12.0,
                    ..Size::CONTROL
                },
            );
            let (default, differs) = match custom_reset {
                Some((default, differs)) => (tr(default).to_owned(), differs),
                None => {
                    let default =
                        value_text_for(key, rows.defaults, &rows.display, rows.style, rows.tv);
                    let differs = !second
                        && value_text_for(key, settings, &rows.display, rows.style, rows.tv)
                            != default;
                    (default, differs)
                }
            };
            let mut reset = false;
            let response = settings_row(
                ui,
                label,
                description,
                note,
                None,
                false,
                reset_w + room,
                &card,
                |ui| {
                    let preview_before =
                        (preview.is_some() && chosen(ui)).then(|| settings.digest());
                    let value = control(ui, settings);
                    name_for_readers(ui, &value, label, description);
                    let preview_changed = preview_before.is_some_and(|b| settings.digest() != b)
                        || (preview.is_some() && value.changed());
                    if preview_changed {
                        auto_open_preview = true;
                    }
                    build_card(settings, preview_changed);
                    if differs {
                        let button =
                            text_button(ui, "Reset").on_hover_text(trf("Default: {}", &[&default]));
                        let name = trf("Reset {} to its default, {}", &[&tr(label), &default]);
                        ui.ctx()
                            .accesskit_node_builder(button.id, |node| node.set_label(name));
                        reset = button.clicked();
                        // This Reset disappears at the default. Keep the keyboard on its row.
                        if reset && button.has_focus() {
                            value.request_focus();
                        }
                    }
                    value
                },
            );
            if reset {
                if defer_reset {
                    rows.reset_clicked = true;
                } else {
                    let mut defaults = Overrides::default();
                    defaults.capture(rows.defaults, keys);
                    *settings = defaults.apply(settings);
                }
            }
            response
        }
        _ => settings_row(
            ui,
            label,
            description,
            note,
            None,
            false,
            room,
            &card,
            |ui| {
                let value = control(ui, settings);
                name_for_readers(ui, &value, label, description);
                build_card(settings, false);
                value
            },
        ),
    };
    if auto_open_preview {
        rows.reveal_preview(id);
    }
    if let Some(slot) = card.into_inner()
        && slot.toggled
    {
        if let Some(pos) = rows
            .open_previews
            .iter()
            .position(|&open_id| open_id == slot.id)
        {
            rows.open_previews.remove(pos);
        } else {
            rows.open_previews.push(slot.id);
        }
    }
    if std::mem::take(&mut rows.focus_first) {
        response.request_focus();
    }
    if check_changed {
        // The control that has the focus or the drag, if it is this row's: a slider's rail or its number
        // field, which have ids of their own.
        let ctx = ui.ctx().clone();
        let in_use = [ctx.memory(|m| m.focused()), ctx.dragged_id()]
            .into_iter()
            .flatten()
            .find(|held| {
                ctx.read_response(*held)
                    .is_some_and(|r| response.rect.intersects(r.rect))
            });
        ctx.data_mut(|d| match in_use {
            Some(held) => {
                d.insert_temp(kept_id, held);
            }
            None => {
                d.remove::<egui::Id>(kept_id);
            }
        });
    }
    Some(response)
}

/// Where the settings page says whether keys or a controller are in the hand, for [`settings_row`].
pub(super) const KEYS_IN_HAND: &str = "settings-keys-in-hand";

/// Whether a focused widget should reveal a settings row's hint: it must sit in the row's own
/// layer and over the row. A list open on the row keeps its options in a popup layer of their own,
/// so moving through them never unhides the hints of the rows the open list covers (the ring stays
/// on the list; without this check the rows it sits over would light up their hints behind it).
fn focus_in_row(ui: &Ui, row: Rect) -> bool {
    ui.memory(|m| m.focused())
        .and_then(|id| ui.ctx().read_response(id))
        .is_some_and(|r| r.layer_id == ui.layer_id() && row.contains(r.rect.center()))
}

/// Subtle disclosure toggle for contextual visual preview cards ("Show details" / "Hide details").
fn preview_toggle(ui: &mut Ui, id: &'static str, setting_label: &str, open: bool) -> Response {
    let text = if open {
        tr("Hide details")
    } else {
        tr("Show details")
    };
    let color = if open {
        *ACCENT_TEXT
    } else {
        *ON_SURFACE_VARIANT
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), semibold(text::CAPTION), color);
    let size = vec2(galley.size().x + 22.0, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let a11y_label = format!("{}: {}", tr(setting_label), text);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &a11y_label));
    ui.ctx()
        .accesskit_node_builder(response.id, |node| node.set_expanded(open));
    let hovered = response.hovered() || response.has_focus();
    let painter = ui.painter();
    if hovered {
        painter.rect_filled(rect, CornerRadius::same(radius::SMALL), *SURFACE_HIGH);
    }
    let ink = if open {
        *ACCENT_TEXT
    } else if hovered {
        *ON_SURFACE
    } else {
        *ON_SURFACE_VARIANT
    };
    let galley = painter.layout_no_wrap(text.to_owned(), semibold(text::CAPTION), ink);
    painter.galley(
        Pos2::new(rect.left() + 4.0, rect.center().y - galley.size().y / 2.0),
        galley.clone(),
        ink,
    );
    let cx = rect.left() + 4.0 + galley.size().x + 9.0;
    let cy = rect.center().y;
    let tip = spring::glide(
        ui.ctx(),
        Id::unique(("preview-arrow", id)),
        if open { -2.5 } else { 2.5 },
    );
    let wing = -tip;
    painter.add(egui::Shape::line(
        vec![
            Pos2::new(cx - 4.0, cy + wing),
            Pos2::new(cx, cy + tip),
            Pos2::new(cx + 4.0, cy + wing),
        ],
        Stroke::new(1.6, ink),
    ));
    focus_ring(ui, rect, &response, radius::SMALL);
    response
}

/// A row: its label on the left, the control with the value on the right. The hint shows under
/// the label while the pointer is over the row or focus is in it: one line, cut, with the whole
/// text as a tooltip, or wrapped whole (the row grows for it) for a focused row. A note shows
/// always. A customized scoped row gets a ruby left bar, scope label, and
/// inherited value comparison; a previewable row gets a contextual Show/Hide details toggle.
#[allow(clippy::too_many_arguments)]
pub(super) fn settings_row(
    ui: &mut Ui,
    label: &str,
    hint: &str,
    note: Option<&(String, Color32)>,
    state: Option<LayerState>,
    own: bool,
    reset_w: f32,
    card: &std::cell::RefCell<Option<PreviewSlot>>,
    control: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    const GAP: f32 = 2.0;
    let mut out = None;
    let rect = group_row(ui, |ui| {
        ui.spacing_mut().interact_size.y = 48.;
        let min_row = if state.is_some() {
            (CONTROL_W + reset_w + space::L + 164.0).max(520.0)
        } else {
            520.0
        };
        if ui.available_width() < min_row {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(tr(label))
                        .font(semibold(text::BODY))
                        .color(ON_SURFACE),
                );
                if let Some(layer_state) = &state {
                    match layer_state {
                        LayerState::Inherited(from) => {
                            ui.label(
                                RichText::new(from)
                                    .font(regular(text::LABEL))
                                    .color(ON_SURFACE_VARIANT),
                            );
                        }
                        LayerState::Customized { scope, otherwise } => {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = space::S;
                                ui.label(
                                    RichText::new(tr(scope))
                                        .font(semibold(text::LABEL))
                                        .color(ACCENT_TEXT),
                                );
                                ui.label(
                                    RichText::new(otherwise)
                                        .font(regular(text::LABEL))
                                        .color(ON_SURFACE_VARIANT),
                                );
                            });
                        }
                    }
                }
                // Scoped rows already have an inheritance line. Keep the controls stable
                // during D-pad navigation, with descriptions in the tooltip and accessible name.
                if state.is_none() {
                    ui.label(
                        RichText::new(tr(hint))
                            .font(regular(text::LABEL))
                            .color(ON_SURFACE_VARIANT),
                    );
                }
                if let Some((note_text, note_color)) = note {
                    ui.label(
                        RichText::new(note_text)
                            .font(regular(text::LABEL))
                            .color(*note_color),
                    );
                }
                ui.add_space(space::XS);
                ui.horizontal_wrapped(|ui| {
                    if state.is_some() {
                        // Leave room for Keep/Reset beside a short value. A long selection can
                        // still use the full line, in which case the action wraps underneath.
                        let room = ui.available_width() - reset_w - ui.spacing().item_spacing.x;
                        if room >= 160.0 {
                            ui.spacing_mut().combo_width = ui.spacing().combo_width.min(room);
                        }
                    }
                    out = Some(control(ui));
                });
            })
            .response
            .on_hover_text(tr(hint));
        } else {
            ui.horizontal(|ui| {
                let row_w = ui.available_width();
                let min_text = if state.is_some() { 164.0 } else { 180.0 };
                let text_w = (row_w - CONTROL_W - reset_w - space::L).max(min_text);
                let painter = ui.painter().clone();
                let label_g = painter.layout(
                    tr(label).to_owned(),
                    semibold(text::BODY),
                    *ON_SURFACE,
                    text_w,
                );
                // Measure left-aligned scope metadata cleanly under the label (no ragged inline
                // zig-zag, zero horizontal crowding in German at 150%):
                // - Inherited: quiet "From main settings" (or PC/profile source)
                // - Customized: ruby scope label ("For this game") + "Otherwise …" beside or below it
                let inherited_g = match &state {
                    Some(LayerState::Inherited(from)) => Some(painter.layout(
                        from.clone(),
                        regular(text::LABEL),
                        *ON_SURFACE_VARIANT,
                        text_w,
                    )),
                    _ => None,
                };
                let customized_meta = match &state {
                    Some(LayerState::Customized { scope, otherwise }) => {
                        let scope_g = painter.layout_no_wrap(
                            tr(scope).to_owned(),
                            semibold(text::LABEL),
                            *ACCENT_TEXT,
                        );
                        let scope_w = scope_g.size().x;
                        let scope_h = scope_g.size().y;
                        let other_inline_w = text_w - scope_w - space::S;
                        let inline = other_inline_w >= 110.0;
                        let other_g = painter.layout(
                            otherwise.clone(),
                            regular(text::LABEL),
                            *ON_SURFACE_VARIANT,
                            if inline { other_inline_w } else { text_w },
                        );
                        let meta_h = if inline {
                            scope_h.max(other_g.size().y)
                        } else {
                            scope_h + GAP + other_g.size().y
                        };
                        Some((scope_g, scope_w, scope_h, other_g, inline, meta_h))
                    }
                    _ => None,
                };
                // Focused row wraps its full subtitle cleanly; pointer hover stays single-line
                // elided with a tooltip so rows below never shift away from the cursor.
                let open_id = Id::unique(("settings-hint-open", label));
                let was_open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
                let across = cfg!(target_os = "tvos") && was_open && state.is_none();
                let hint_g = if across {
                    painter.layout(
                        tr(hint).to_owned(),
                        regular(text::LABEL),
                        *ON_SURFACE_VARIANT,
                        row_w,
                    )
                } else if was_open {
                    painter.layout(
                        tr(hint).to_owned(),
                        regular(text::LABEL),
                        *ON_SURFACE_VARIANT,
                        text_w,
                    )
                } else {
                    let mut job = egui::text::LayoutJob::simple_singleline(
                        tr(hint).to_owned(),
                        regular(text::LABEL),
                        *ON_SURFACE_VARIANT,
                    );
                    job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
                    painter.layout_job(job)
                };
                let note_g = note.map(|(text, color)| {
                    painter.layout(text.clone(), regular(text::LABEL), *color, text_w)
                });
                let (label_h, hint_h) = (label_g.size().y, hint_g.size().y);
                let note_h = note_g.as_ref().map_or(0.0, |g| GAP + g.size().y);
                let full = if let Some(inh_g) = &inherited_g {
                    // Inherited rows keep a compact single-subtitle height at rest and crossfade
                    // to the 1-line hint on hover (zero jump), expanding on focus to show both.
                    if was_open {
                        label_h + GAP + hint_h + GAP + inh_g.size().y + note_h
                    } else {
                        label_h + GAP + inh_g.size().y.max(hint_h) + note_h
                    }
                } else if let Some((_, _, _, _, _, meta_h)) = &customized_meta {
                    label_h + GAP + *meta_h + GAP + hint_h + note_h
                } else {
                    label_h + GAP + hint_h + note_h
                };
                let top_h = label_h.max(COMBO_HEIGHT) + if across { 10.0 } else { 0.0 };
                let height = if across {
                    top_h + GAP + hint_h + note_h
                } else {
                    full.max(COMBO_HEIGHT)
                };
                let (text_rect, text) =
                    ui.allocate_exact_size(vec2(text_w, height), Sense::hover());
                if across {
                    let free = ui.available_rect_before_wrap();
                    let slot = Rect::from_min_max(
                        Pos2::new(free.left(), text_rect.top()),
                        Pos2::new(free.right(), text_rect.top() + top_h - 10.0),
                    );
                    ui.scope_builder(
                        UiBuilder::new()
                            .max_rect(slot)
                            .layout(Layout::right_to_left(Align::Center)),
                        |ui| out = Some(control(ui)),
                    );
                } else {
                    // Centred on the row as it is with a one-line hint: a hint that wraps grows
                    // the row downwards so the control stays aligned with the header.
                    let wrapped = hint_h - hint_h / hint_g.rows.len().max(1) as f32;
                    // A long capability warning is below the setting. Keep its value and
                    // Reset level with the label and the inheritance line.
                    let body = if state.is_some() {
                        height - note_h
                    } else {
                        height
                    };
                    let target_h = (body - wrapped).max(48.);
                    let free = ui.available_rect_before_wrap();
                    let slot = Rect::from_min_max(
                        Pos2::new(free.left(), text_rect.top()),
                        Pos2::new(free.right(), text_rect.top() + target_h),
                    );
                    ui.scope_builder(
                        UiBuilder::new()
                            .max_rect(slot)
                            .layout(Layout::right_to_left(Align::Center)),
                        |ui| out = Some(control(ui)),
                    );
                }
                // The hint while the pointer is over the row or focus is in it.
                let row = ui.min_rect().expand2(vec2(18.0, 8.0));
                let focused = focus_in_row(ui, row);
                let active = focused || ui.rect_contains_pointer(row);
                let _ = KEYS_IN_HAND;
                let open = focused;
                if open != was_open {
                    ui.data_mut(|d| d.insert_temp(open_id, open));
                    ui.ctx().request_repaint();
                }
                if hint_g.elided {
                    text.on_hover_text(tr(hint).to_owned());
                }
                let t = spring::animate(
                    ui.ctx(),
                    Id::unique(("settings-hint", label)),
                    if active { 1.0 } else { 0.0 },
                    spring::FOCUS,
                )
                .clamp(0.0, 1.0);
                let content = ui.min_rect();
                if let Some(inh_g) = inherited_g {
                    let sub_h = if was_open {
                        hint_h + GAP + inh_g.size().y
                    } else {
                        inh_g.size().y.max(hint_h)
                    };
                    let top = (content.center().y - (label_h + GAP + sub_h + note_h) / 2.0)
                        .max(content.top());
                    painter.galley(Pos2::new(text_rect.left(), top), label_g, *ON_SURFACE);
                    let mut below = top + label_h + GAP;
                    if was_open {
                        if t > 0.01 {
                            painter.galley_with_override_text_color(
                                Pos2::new(text_rect.left(), below),
                                hint_g,
                                ON_SURFACE_VARIANT.gamma_multiply(t),
                            );
                        }
                        below += hint_h + GAP;
                        painter.galley(
                            Pos2::new(text_rect.left(), below),
                            inh_g.clone(),
                            *ON_SURFACE_VARIANT,
                        );
                        below += inh_g.size().y + GAP;
                    } else {
                        if t > 0.01 {
                            painter.galley_with_override_text_color(
                                Pos2::new(text_rect.left(), below),
                                hint_g,
                                ON_SURFACE_VARIANT.gamma_multiply(t),
                            );
                        }
                        if 1.0 - t > 0.01 {
                            painter.galley_with_override_text_color(
                                Pos2::new(text_rect.left(), below),
                                inh_g.clone(),
                                ON_SURFACE_VARIANT.gamma_multiply(1.0 - t),
                            );
                        }
                        below += sub_h + GAP;
                    }
                    if let Some(note_g) = note_g {
                        let color = note.map_or(*ON_SURFACE_VARIANT, |(_, c)| *c);
                        painter.galley(Pos2::new(text_rect.left(), below), note_g, color);
                    }
                } else if let Some((scope_g, scope_w, scope_h, other_g, inline, meta_h)) =
                    customized_meta
                {
                    let visible_block_h = label_h + GAP + meta_h + note_h + t * (GAP + hint_h);
                    let top = (content.center().y - visible_block_h / 2.0).max(content.top());
                    painter.galley(Pos2::new(text_rect.left(), top), label_g, *ON_SURFACE);
                    let meta_y = top + label_h + GAP;
                    painter.galley(Pos2::new(text_rect.left(), meta_y), scope_g, *ACCENT_TEXT);
                    if inline {
                        let other_y = meta_y + (scope_h - other_g.size().y).max(0.0) / 2.0;
                        painter.galley(
                            Pos2::new(text_rect.left() + scope_w + space::S, other_y),
                            other_g,
                            *ON_SURFACE_VARIANT,
                        );
                    } else {
                        painter.galley(
                            Pos2::new(text_rect.left(), meta_y + scope_h + GAP),
                            other_g,
                            *ON_SURFACE_VARIANT,
                        );
                    }
                    let mut below = meta_y + meta_h + GAP;
                    if t > 0.01 {
                        painter.galley_with_override_text_color(
                            Pos2::new(text_rect.left(), below),
                            hint_g,
                            ON_SURFACE_VARIANT.gamma_multiply(t),
                        );
                    }
                    below += t * (hint_h + GAP);
                    if let Some(note_g) = note_g {
                        let color = note.map_or(*ON_SURFACE_VARIANT, |(_, c)| *c);
                        painter.galley(Pos2::new(text_rect.left(), below), note_g, color);
                    }
                } else {
                    let top = if across {
                        content.top() + (top_h - 10.0 - label_h) / 2.0
                    } else {
                        (content.center().y - (label_h + note_h + t * (GAP + hint_h)) / 2.0)
                            .max(content.top())
                    };
                    painter.galley(Pos2::new(text_rect.left(), top), label_g, *ON_SURFACE);
                    let mut below = if across {
                        content.top() + top_h + GAP
                    } else {
                        top + label_h + GAP
                    };
                    if t > 0.01 {
                        painter.galley_with_override_text_color(
                            Pos2::new(text_rect.left(), below),
                            hint_g,
                            ON_SURFACE_VARIANT.gamma_multiply(t),
                        );
                    }
                    below += t * (hint_h + GAP);
                    if let Some(note_g) = note_g {
                        let color = note.map_or(*ON_SURFACE_VARIANT, |(_, c)| *c);
                        painter.galley(Pos2::new(text_rect.left(), below), note_g, color);
                    }
                }
            });
        }
        if let Some(slot) = card.borrow_mut().as_mut() {
            ui.add_space(2.0);
            if preview_toggle(ui, slot.id, label, slot.open).clicked() {
                slot.toggled = true;
            }
            if slot.open {
                let legend: Vec<(Mark, &str)> = slot
                    .kind
                    .legend()
                    .iter()
                    .map(|(mark, meaning)| (*mark, tr(meaning)))
                    .collect();
                ui.add_space(space::XS);
                settings_previews::card(
                    ui,
                    &settings_previews::Card {
                        id: Id::unique(("settings-preview", label)),
                        title: tr(label),
                        caption: slot.caption,
                        legend: &legend,
                        picture: slot.picture,
                    },
                );
                ui.add_space(space::XS);
            }
        }
    });
    if own {
        let bar_color = if high_contrast() { *ACCENT_TEXT } else { *MOON };
        let bar = Rect::from_min_size(
            Pos2::new(rect.left() + 4.0, rect.top() + 8.0),
            vec2(3.0, (rect.height() - 16.0).max(8.0)),
        );
        ui.painter()
            .rect_filled(bar, CornerRadius::same(2), bar_color);
    }
    out.expect("control drawn")
}

/// Whether this frame's input could have chosen a value: a click, a drag, a key, typing or a
/// screen reader's action. A range row clamping a value it was handed as it is drawn chooses nothing.
pub(super) fn chosen(ui: &Ui) -> bool {
    ui.input(|i| {
        i.pointer.any_released()
            || i.pointer.any_down()
            || i.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Key { pressed: true, .. }
                        | egui::Event::Text(_)
                        | egui::Event::AccessKitActionRequest(_)
                )
            })
    })
}

/// What a section's entry says on its right.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Badge {
    None,
    /// Rows the search found in it.
    Found(usize),
    /// Rows a PC, game or profile sets in it.
    Set(usize),
}

/// A section's mark in the list beside the rows, the same glyph as Android's (`SettingsRail.iconOf`).
pub(super) fn section_icon(name: &str) -> Icon {
    match name {
        n if n == en("Profiles") => Icon::Folder,
        ESSENTIALS => Icon::Sliders,
        n if n == en("Recommended") => Icon::Star,
        n if n == en("Video") => Icon::Video,
        n if n == en("Display & image") => Icon::Monitor,
        n if n == en("Controller") => Icon::Controller,
        n if n == en("Mouse & keyboard") => Icon::Keyboard,
        n if n == en("Audio") => Icon::Speaker,
        n if n == en("Streaming") => Icon::Network,
        n if n == en("App") => Icon::App,
        n if n == en("Advanced") => Icon::Sliders,
        _ => Icon::Terminal,
    }
}

/// An entry in the list beside the rows (a section, or Profiles above them): flat surface with a
/// ruby left indicator bar and soft ruby tint when selected. `role` is what a screen reader calls it.
pub(super) fn section_item(
    ui: &mut Ui,
    name: &str,
    current: bool,
    badge: Badge,
    role: egui::Role,
) -> Response {
    let width = ui.max_rect().width() - 2.0 * SIDE_INSET;
    let (_, slot) = ui.allocate_space(vec2(ui.available_width(), SIDE_ITEM_H));
    let rect = Rect::from_min_size(
        Pos2::new(ui.max_rect().left() + SIDE_INSET, slot.top()),
        vec2(width, SIDE_ITEM_H),
    );
    let response = ui
        .interact(rect, ui.next_auto_id(), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.skip_ahead_auto_ids(1);
    let words = tr(name);
    let spoken = match badge {
        Badge::Found(n) => trf("{}, {} found", &[&words, &n]),
        Badge::Set(n) if n > 0 => trf("{}, {} set here", &[&words, &n]),
        _ => words.to_owned(),
    };
    response.widget_info(|| egui::WidgetInfo::selected(role, true, current, &spoken));
    let pressed = response.is_pointer_button_down_on();
    let hovered = super::safe_area::shows_hover(ui.ctx(), response.hovered());
    let round = CornerRadius::same(radius::CONTROL);
    let painter = ui.painter();
    if current {
        painter.rect_filled(rect, round, *MOON_CONTAINER);
        if high_contrast() {
            painter.rect_stroke(
                rect,
                round,
                Stroke::new(1.5, crate::theme::obsidian_ruby::HC_RIM),
                StrokeKind::Inside,
            );
        } else {
            let accent = Rect::from_min_size(
                Pos2::new(rect.left() + 3.0, rect.top() + 9.0),
                vec2(3.0, rect.height() - 18.0),
            );
            painter.rect_filled(accent, CornerRadius::same(2), *MOON);
        }
    } else if pressed {
        painter.rect_filled(rect, round, *SURFACE_HIGHEST);
    } else if hovered {
        painter.rect_filled(rect, round, *SURFACE_HIGH);
    }
    // While searching, a section with rows found stands out; one without stays muted, with no count.
    let found = matches!(badge, Badge::Found(n) if n > 0);
    let zero_search = matches!(badge, Badge::Found(0));
    let color = if current {
        *ON_MOON_CONTAINER
    } else if found {
        *ON_SURFACE
    } else if zero_search {
        *OUTLINE
    } else {
        *ON_SURFACE_VARIANT
    };
    let font = if current {
        semibold(text::BODY)
    } else {
        regular(text::BODY)
    };
    icons::paint(
        painter,
        section_icon(name),
        Rect::from_center_size(
            Pos2::new(rect.left() + 22.0, rect.center().y),
            Vec2::splat(20.0),
        ),
        color,
    );
    let galley = painter.layout_no_wrap(words.to_owned(), font, color);
    painter.galley(
        Pos2::new(rect.left() + 44.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    let count = match badge {
        Badge::Found(n) if n > 0 => Some((n.to_string(), *ON_SURFACE, Some(*SURFACE_HIGH))),
        Badge::Set(n) if n > 0 => Some((n.to_string(), *ON_MOON_CONTAINER, Some(*MOON_CONTAINER))),
        _ => None,
    };
    if let Some((count, color, pill)) = count {
        let galley = painter.layout_no_wrap(count, semibold(text::CAPTION), color);
        let size = vec2((galley.size().x + 12.0).max(22.0), 20.0);
        let spot = Rect::from_center_size(
            Pos2::new(rect.right() - 10.0 - size.x / 2.0, rect.center().y),
            size,
        );
        if let Some(pill) = pill {
            if high_contrast() {
                painter.rect_stroke(
                    spot,
                    CornerRadius::same(10),
                    Stroke::new(1.0, color),
                    StrokeKind::Inside,
                );
            } else {
                painter.rect_filled(spot, CornerRadius::same(10), pill);
            }
        }
        painter.galley(spot.center() - galley.size() / 2.0, galley, color);
    }
    focus_ring(ui, rect, &response, radius::CONTROL);
    response
}

/// "More settings" in the list beside the rows: an entry without a page, with a chevron where a
/// section has its icon, down to unfold Profiles and the sections of detail and up to fold them.
pub(super) fn rail_fold_item(ui: &mut Ui, open: bool) -> Response {
    let width = ui.max_rect().width() - 2.0 * SIDE_INSET;
    let (_, slot) = ui.allocate_space(vec2(ui.available_width(), SIDE_ITEM_H));
    let rect = Rect::from_min_size(
        Pos2::new(ui.max_rect().left() + SIDE_INSET, slot.top()),
        vec2(width, SIDE_ITEM_H),
    );
    let response = ui
        .interact(rect, ui.next_auto_id(), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.skip_ahead_auto_ids(1);
    let words = tr("More settings");
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, words));
    let round = CornerRadius::same(radius::CONTROL);
    let painter = ui.painter();
    if response.is_pointer_button_down_on() {
        painter.rect_filled(rect, round, *SURFACE_HIGHEST);
    } else if super::safe_area::shows_hover(ui.ctx(), response.hovered()) {
        painter.rect_filled(rect, round, *SURFACE_HIGH);
    }
    let color = if open {
        *ON_SURFACE
    } else {
        *ON_SURFACE_VARIANT
    };
    let c = Pos2::new(rect.left() + 22.0, rect.center().y);
    let (tip, wing) = if open { (-3.5, 3.5) } else { (3.5, -3.5) };
    painter.add(egui::Shape::line(
        vec![
            c + vec2(-5.5, wing),
            c + vec2(0.0, tip),
            c + vec2(5.5, wing),
        ],
        Stroke::new(1.8, color),
    ));
    let galley = painter.layout_no_wrap(words.to_owned(), regular(text::BODY), color);
    painter.galley(
        Pos2::new(rect.left() + 44.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    focus_ring(ui, rect, &response, radius::CONTROL);
    response
}

/// A flat neutral chip for narrow section tabs and presets: solid neutral surface with subtle 1px
/// hairline border, or ruby-tinted surface with ruby hairline when selected (high-contrast rim in HC).
pub(super) fn section_chip(ui: &mut Ui, name: &str, current: bool, size: Size) -> Response {
    section_chip_with(ui, name, current, Badge::None, None, size)
}

/// Like [`section_chip`], with an optional override/match count badge or fold chevron.
pub(super) fn section_chip_with(
    ui: &mut Ui,
    name: &str,
    current: bool,
    badge: Badge,
    chevron: Option<bool>,
    size: Size,
) -> Response {
    let words = tr(name);
    let zero_search = matches!(badge, Badge::Found(0));
    let count_badge = match badge {
        Badge::Found(n) if n > 0 => Some((n.to_string(), false)),
        Badge::Set(n) if n > 0 => Some((n.to_string(), true)),
        _ => None,
    };
    let ink = if current {
        *ON_MOON_CONTAINER
    } else if zero_search {
        *OUTLINE
    } else {
        *ON_SURFACE
    };
    let font = semibold(size.font);
    let galley = ui.painter().layout_no_wrap(words.to_owned(), font, ink);
    let count_g = count_badge.as_ref().map(|(text, ruby)| {
        let c = if *ruby {
            *ON_MOON_CONTAINER
        } else {
            *ON_SURFACE
        };
        (
            ui.painter()
                .layout_no_wrap(text.clone(), semibold(text::CAPTION), c),
            *ruby,
            c,
        )
    });
    let count_w = count_g
        .as_ref()
        .map_or(0.0, |(g, ..)| 6.0 + (g.size().x + 10.0).max(18.0));
    let chevron_w = if chevron.is_some() { 14.0 } else { 0.0 };
    let width = size.pad * 2.0 + galley.size().x + count_w + chevron_w;
    let (rect, response) = ui.allocate_exact_size(vec2(width, size.height), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let spoken = match badge {
        Badge::Found(n) => trf("{}, {} found", &[&words, &n]),
        Badge::Set(n) if n > 0 => trf("{}, {} set here", &[&words, &n]),
        _ => words.to_owned(),
    };
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, current, &spoken));
    if ui.is_rect_visible(rect) {
        let hovered =
            super::safe_area::shows_hover(ui.ctx(), response.hovered() || response.has_focus());
        let pressed = response.is_pointer_button_down_on();
        let round = CornerRadius::same(size.radius.min(radius::CONTROL));
        let (fill, border) = if high_contrast() {
            (
                if current {
                    *MOON_CONTAINER
                } else {
                    *SURFACE_LOWEST
                },
                Stroke::new(1.5, crate::theme::obsidian_ruby::HC_RIM),
            )
        } else if current {
            (
                if hovered || pressed {
                    tint(*MOON_CONTAINER, *MOON, 0.14)
                } else {
                    *MOON_CONTAINER
                },
                Stroke::new(1.0, shade::TINT_SELECTED_RIM_TOP.get()),
            )
        } else {
            let base = if pressed {
                *SURFACE_HIGHEST
            } else if hovered {
                *SURFACE_HIGH
            } else {
                *SURFACE_LOW
            };
            (base, Stroke::new(1.0, *OUTLINE_VARIANT))
        };
        let painter = ui.painter();
        painter.rect(rect, round, fill, border, StrokeKind::Inside);
        let x = rect.left() + size.pad;
        painter.galley(
            Pos2::new(x, rect.center().y - galley.size().y / 2.0),
            galley.clone(),
            ink,
        );
        let mut right = x + galley.size().x;
        if let Some((cg, ruby, cc)) = count_g {
            let pill_w = (cg.size().x + 10.0).max(18.0);
            let pill = Rect::from_center_size(
                Pos2::new(right + 6.0 + pill_w / 2.0, rect.center().y),
                vec2(pill_w, 18.0),
            );
            if high_contrast() {
                painter.rect_stroke(
                    pill,
                    CornerRadius::same(9),
                    Stroke::new(1.0, cc),
                    StrokeKind::Inside,
                );
            } else {
                let bg = if ruby { *MOON_CONTAINER } else { *SURFACE_HIGH };
                painter.rect_filled(pill, CornerRadius::same(9), bg);
            }
            painter.galley(pill.center() - cg.size() / 2.0, cg, cc);
            right = pill.right();
        }
        if let Some(open) = chevron {
            let c = Pos2::new(right + 9.0, rect.center().y);
            let (tip, wing) = if open { (-2.5, 2.5) } else { (2.5, -2.5) };
            painter.add(egui::Shape::line(
                vec![
                    c + vec2(-4.0, wing),
                    c + vec2(0.0, tip),
                    c + vec2(4.0, wing),
                ],
                Stroke::new(1.6, *ON_SURFACE_VARIANT),
            ));
        }
    }
    focus_ring(ui, rect, &response, size.radius.min(radius::CONTROL));
    response
}

/// A flat hairline strip above the rows: words on the left, an action on the right, aligned on
/// their vertical center with a subtle ruby accent bar on the left.
pub(super) fn banner(
    ui: &mut Ui,
    words: impl FnOnce(&mut Ui),
    action: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let mut out = None;
    let width = ui.available_width().min(SETTINGS_W);
    let fill = if high_contrast() {
        *SURFACE_LOWEST
    } else {
        *SURFACE_LOW
    };
    let border = if high_contrast() {
        Stroke::new(1.5, crate::theme::obsidian_ruby::HC_RIM)
    } else {
        Stroke::new(1.0, shade::TINT_SEPARATOR.get())
    };
    let frame = Frame::new()
        .fill(fill)
        .stroke(border)
        .corner_radius(CornerRadius::same(radius::PANEL))
        .inner_margin(Margin::symmetric(16, 10))
        .show(ui, |ui| {
            ui.set_width((width - 32.0).max(180.0));
            if ui.available_width() < 520.0 || safe_area::duo_narrow(ui.ctx()) {
                ui.vertical(|ui| {
                    words(ui);
                    ui.add_space(space::XS);
                    out = Some(action(ui));
                });
                return;
            }
            // The words take the action's middle. A column starts at its top, so how far down
            // comes from their height, known from the last pass.
            let memory = ui.next_auto_id().with("banner-words");
            let tall = ui.ctx().data(|d| d.get_temp::<f32>(memory)).unwrap_or(0.0);
            let size = vec2(ui.available_width(), CONTROL_HEIGHT);
            ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 300.0).max(200.0));
                    ui.add_space(((CONTROL_HEIGHT - tall) / 2.0).max(0.0));
                    let height = ui.vertical(words).response.rect.height();
                    if (height - tall).abs() > 0.5 {
                        ui.ctx().data_mut(|d| d.insert_temp(memory, height));
                        ui.ctx().request_repaint();
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    out = Some(action(ui))
                });
            });
        })
        .response
        .rect;
    let bar_color = if high_contrast() { *ACCENT_TEXT } else { *MOON };
    ui.painter().rect_filled(
        Rect::from_min_size(
            Pos2::new(frame.left() + 4.0, frame.top() + 8.0),
            vec2(3.0, (frame.height() - 16.0).max(8.0)),
        ),
        CornerRadius::same(2),
        bar_color,
    );
    ui.add_space(space::M);
    out.expect("action drawn")
}

/// A flat inline notice above the main settings, with the button that deals with it.
pub(super) fn notice(ui: &mut Ui, text: &str, button: &'static str) -> Response {
    banner(
        ui,
        |ui| {
            ui.label(
                RichText::new(text)
                    .font(regular(text::LABEL))
                    .color(ON_SURFACE),
            );
        },
        |ui| quiet_button(ui, button),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `build` for two frames in `ctx` (one to take focus, one to settle) and returns
    /// `focus_in_row(ui, row)` from the second frame.
    fn reveals(ctx: &egui::Context, row: Rect, build: impl Fn(&mut Ui)) -> bool {
        let mut revealed = false;
        for settle in [false, true] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 400.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                build(ui);
                if settle {
                    revealed = focus_in_row(ui, row);
                }
            });
            output.textures_delta.clear();
        }
        revealed
    }

    /// An open list keeps its options in a popup layer, so a focused option sitting over a row
    /// behind it does not reveal that row's hint; a control in the row's own layer still does.
    #[test]
    fn focus_reveals_a_row_only_from_its_own_layer() {
        let row = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 60.0));
        // A focused option in a popup layer (an Area) over the row: the row behind stays hidden.
        let popup = egui::Context::default();
        let over = reveals(&popup, row, |ui| {
            egui::Area::new(egui::Id::unique("list"))
                .fixed_pos(row.center())
                .show(ui.ctx(), |ui| {
                    ui.button("option").request_focus();
                });
        });
        assert!(
            !over,
            "a list's option over the row must not reveal the row's hint behind it"
        );
        // A focused control in the row's own layer, over the row: the row's hint shows.
        let same = egui::Context::default();
        let here = reveals(&same, row, |ui| {
            ui.put(
                Rect::from_center_size(row.center(), vec2(40.0, 20.0)),
                egui::Button::new("here"),
            )
            .request_focus();
        });
        assert!(
            here,
            "a control in the row's own layer must reveal the row's hint"
        );
    }
}
