//! Launcher navigation, search, PC switching and shared playback controls.

use super::design_tokens as t;
use super::glass;
use super::*;
use egui::Shape;

/// The capsules' top edge and height.
pub(super) const BAR_TOP: f32 = 20.0;
pub(super) const BAR_H: f32 = t::SIZE_TOP_CAPSULE_HEIGHT;
/// Where a page's content starts: Home's hero, or a page's own first line.
pub(super) const PAGE_TOP: f32 = 88.0;

/// [`PAGE_TOP`] below the screen's top safe area (a TV's overscan margin, an iPhone's notch held
/// upright), where the chrome's capsules sit too: what a page measures "below the chrome" from.
pub(super) fn page_top(ctx: &egui::Context) -> f32 {
    let more = ctx
        .data(|d| d.get_temp::<bool>(Id::unique("home-controls-below")))
        .unwrap_or_default();
    PAGE_TOP + safe_area::safe_area(ctx).top + if more { BAR_H + CAPSULE_GAP } else { 0.0 }
}
/// Phones keep the active PC and Settings within thumb reach. Reserve its
/// height for content and controller-driven reveal as well as the safe inset.
pub(super) fn home_footer_height(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(Id::unique("home-footer-height")))
        .unwrap_or_default()
}

/// The brand's width with its wordmark, near enough.
const BRAND_WORDED_W: f32 = 118.0;
/// The round Back, at rest at the head of a page and held in the brand's place once scrolled there.
pub(crate) const BACK_SIZE: f32 = 48.0;
const BACK_HELD_AT: f32 = BAR_TOP + (BAR_H - BACK_SIZE) / 2.0;
/// How far a page has scrolled when the brand starts to give way to Back, and when it is gone.
const BRAND_FADES_FROM: f32 = 16.0;
const BRAND_GONE_AT: f32 = 36.0;
/// A page's title beside Back.
pub(crate) const PAGE_TITLE: f32 = 30.0;
const CAPSULE_GAP: f32 = 10.0;
const SEARCH_W: f32 = 220.0;
/// Below this window width the search field folds to its icon, below the second the wordmark goes.
const SEARCH_FOLDS_BELOW: f32 = 1120.0;
const WORDMARK_GOES_BELOW: f32 = 900.0;
const PC_NAME_MAX: f32 = 170.0;
const TAB_FONT: f32 = 15.0;

/// The corner of iPhone Duo's side rail.
const RAIL_RADIUS: f32 = 24.0;

const NAV_PAD: f32 = 4.0;
const NAV_ICON: f32 = 22.0;
const NAV_ICON_GAP: f32 = 8.0;
const TAB_PAD: f32 = 18.0;
const TAB_PAD_LEAST: f32 = 10.0;

/// How the tabs fit the room a window leaves them, given each one's word: their padding, and whether
/// the words stay. The padding gives way first, then the words go, as the search field folds to its
/// icon; the capsule never runs under what is to its right.
pub(super) fn nav_fit(words: &[f32], room: f32) -> (f32, bool) {
    let tabs = words.len().max(1) as f32;
    let at_full = NAV_PAD * 2.0
        + words
            .iter()
            .map(|word| TAB_PAD * 2.0 + NAV_ICON + NAV_ICON_GAP + word)
            .sum::<f32>();
    let pad = TAB_PAD - (at_full - room).max(0.0) / (2.0 * tabs);
    if pad >= TAB_PAD_LEAST {
        (pad, true)
    } else {
        (TAB_PAD_LEAST, false)
    }
}

/// The page's left and right margin at a window width: as in the prototype at 1280, capped on very
/// wide windows.
pub(super) fn page_margin(width: f32) -> f32 {
    ((width - CONTENT_MAX) / 2.0).max((width * 0.0375).clamp(24.0, 48.0))
}

/// How far in from a side the chrome and pages keep, past the screen's safe area `inset` there: on
/// an Apple TV the design's TV margin (`layout.safeTv`), at least the system's overscan; elsewhere
/// 12 past the safe area (a notch held sideways).
pub(super) fn side_clear(inset: f32) -> f32 {
    if cfg!(target_os = "tvos") {
        crate::ui::design_tokens::LAYOUT_SAFE_TV.max(inset)
    } else {
        inset + 12.0
    }
}

/// A page's left and right margins: [`page_margin`], or clear of the screen's safe area where
/// that is wider (a TV's overscan, an iPhone's notch held sideways), as the top bar's capsules are.
pub(super) fn page_margins(ctx: &egui::Context, width: f32) -> (f32, f32) {
    safe_area::page_sides(ctx, page_margin(width))
}

/// Where the brand sits in a window with `safe` insets: aligned to the top bar's `left_edge`.
fn brand_rect_with_safe(screen: Rect, safe: safe_area::SafeAreaInsets) -> Rect {
    let margin = page_margin(screen.width());
    let left = screen.left() + margin.max(side_clear(safe.left));
    let width = if screen.width() >= WORDMARK_GOES_BELOW {
        BRAND_WORDED_W
    } else {
        30.0
    };
    Rect::from_min_size(
        pos2(left, screen.top() + BAR_TOP + safe.top + BAR_H / 2.0 - 15.0),
        vec2(width, 30.0),
    )
}

/// Where Back shows with its page's slot starting at `slot_top`, respecting `safe.top`.
fn back_top_with_safe(screen: Rect, safe: safe_area::SafeAreaInsets, slot_top: f32) -> f32 {
    slot_top.max(screen.top() + safe.top + BACK_HELD_AT)
}

/// Where Back shows with its page's slot starting at `slot_top`: with the page, then held in the bar.
#[cfg(test)]
pub(super) fn back_top(screen: Rect, slot_top: f32) -> f32 {
    back_top_with_safe(screen, safe_area::SafeAreaInsets::ZERO, slot_top)
}

/// The brand's strength with Back's slot at `slot_top`, respecting `safe.top`.
fn brand_alpha_with_safe(
    screen: Rect,
    safe: safe_area::SafeAreaInsets,
    slot_top: Option<f32>,
) -> f32 {
    slot_top.map_or(1.0, |top| {
        let scrolled = screen.top() + safe.top + PAGE_TOP - top;
        1.0 - ((scrolled - BRAND_FADES_FROM) / (BRAND_GONE_AT - BRAND_FADES_FROM)).clamp(0.0, 1.0)
    })
}

/// The brand's strength with Back's slot at `slot_top`, None on a page without Back. The mark never
/// shows through Back.
#[cfg(test)]
pub(super) fn brand_alpha(screen: Rect, slot_top: Option<f32>) -> f32 {
    brand_alpha_with_safe(screen, safe_area::SafeAreaInsets::ZERO, slot_top)
}

/// All the places Back can show, for the live chain: from its rest down the page to the bar,
/// respecting `safe.top` and `safe.left`.
fn back_column_with_safe(screen: Rect, safe: safe_area::SafeAreaInsets) -> Rect {
    let margin = page_margin(screen.width());
    let left = screen.left() + margin.max(side_clear(safe.left));
    Rect::from_min_size(
        pos2(left, screen.top() + safe.top + BACK_HELD_AT),
        vec2(BACK_SIZE, PAGE_TOP - BACK_HELD_AT + BACK_SIZE),
    )
}

fn extend(ui: &Ui, shapes: Vec<Shape>) {
    ui.painter().extend(shapes);
}

pub(super) fn measure(ui: &Ui, text: &str, font: egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE)
        .size()
        .x
}

fn paint_text(
    ui: &Ui,
    left: f32,
    center_y: f32,
    text: &str,
    font: egui::FontId,
    color: Color32,
) -> f32 {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let width = galley.size().x;
    ui.painter()
        .galley(pos2(left, center_y - galley.size().y / 2.0), galley, color);
    width
}

/// The width of the Add PC capsule.
fn add_pc_width(ui: &Ui) -> f32 {
    16.0 + 19.0 + 8.0 + measure(ui, tr("Add PC"), semibold(TAB_FONT)) + 20.0
}

/// Secondary ink: white in high contrast, as every text there.
fn secondary() -> Color32 {
    *ON_SURFACE_VARIANT
}

fn on_selected() -> Color32 {
    *ON_SURFACE
}

/// A tab, capsule or button under the pointer or held: the one lift every control takes.
pub(super) fn hover_lift(ui: &Ui, rect: Rect, r: f32, feel: glass::Feel) {
    let mut out = Vec::new();
    paint_lift(&mut out, ui.ctx(), rect, r, feel.lift);
    extend(ui, out);
}

/// The layer of the chrome over every page.
fn top_bar_layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Middle, Id::unique("top-bar"))
}

impl Launcher {
    /// Reserve a second line for Games and Work before positioning the page.
    pub(super) fn layout_destination_bar(&self, ctx: &egui::Context, view: &View<'_>) {
        let screen = ctx.content_rect();
        let safe = safe_area::safe_area(ctx);
        let margin = page_margin(screen.width());
        let room =
            screen.width() - margin.max(side_clear(safe.left)) - margin.max(side_clear(safe.right));
        let below = self.destination_pc(view).is_some() && room < 760.0;
        let footer = matches!(self.screen, Screen::Home | Screen::Apps(_))
            && !self.tv
            && screen.width() < 600.0
            && screen.height() >= 540.0
            && safe_area::duo(ctx).is_none();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("home-controls-below"), below);
            d.insert_temp(
                Id::unique("home-footer-height"),
                if footer { t::SIZE_TAB_BAR_HEIGHT } else { 0.0 },
            );
        });
    }

    /// The chrome, in an area above the page so content scrolls beneath it and pointer and focus
    /// reach it first. Its first shape is the boundary the live chain blurs up to.
    pub(super) fn top_bar(
        &mut self,
        page: &Ui,
        view: &View<'_>,
        blocked: bool,
        commands: &mut Vec<Command>,
    ) -> egui::layers::ShapeIdx {
        let ctx = page.ctx();
        let screen = ctx.content_rect();
        let safe = safe_area::safe_area(ctx);
        // The destinations are in the bottom bar, or in iPhone Duo's side rail.
        let use_bottom_tabs =
            safe_area::uses_bottom_tab_bar(ctx, screen) || safe_area::duo(ctx).is_some();
        let margin = page_margin(screen.width());
        let left_edge = screen.left() + margin.max(side_clear(safe.left));
        let right_edge = screen.right() - margin.max(side_clear(safe.right));
        let bar = Rect::from_min_max(
            pos2(left_edge, screen.top() + BAR_TOP + safe.top),
            pos2(
                right_edge.max(left_edge + 120.0),
                screen.top() + BAR_TOP + safe.top + BAR_H,
            ),
        );
        let pc_choice = self.destination_pc(view);
        let below = ctx
            .data(|d| d.get_temp::<bool>(Id::unique("home-controls-below")))
            .unwrap_or_default();
        egui::Area::new(Id::unique("top-bar"))
            .accessibility_parent(page.unique_id())
            .order(egui::Order::Middle)
            .fixed_pos(bar.min)
            .constrain(false)
            .show(ctx, |ui| {
                let height = if below {
                    2.0 * BAR_H + CAPSULE_GAP
                } else {
                    BAR_H
                };
                ui.set_min_size(vec2(bar.width(), height));
                let bottom = bar.top() + height + 8.0;
                let (bar_fill, bar_line) = if !high_contrast() && look() == Look::Day {
                    (
                        Color32::from_rgb(0xFA, 0xFB, 0xFC),
                        crate::theme::obsidian_ruby::DAY_SEPARATOR,
                    )
                } else {
                    (*SURFACE, *OUTLINE_VARIANT)
                };
                ui.painter()
                    .rect_filled(screen.with_max_y(bottom), 0.0, bar_fill);
                ui.painter()
                    .hline(screen.x_range(), bottom, Stroke::new(1.0, bar_line));
                let mut regions = vec![bar];
                if self.has_back() {
                    regions.push(back_column_with_safe(screen, safe));
                }
                // A panel sits anywhere on the page, so all of it is blurred under one.
                if self.panel_is_up(view) {
                    regions = vec![screen];
                }
                glass::boundary(ui.painter(), regions);
                // Under the bar, over the page: where a dialog lays the blurred page.
                glass::keep_page_slot(ui.painter());
                let sense = if blocked {
                    Sense::hover()
                } else {
                    Sense::click()
                };
                let mut x = bar.left();
                // The brand's place: what it shows waits for the page, which tells how far it scrolled.
                let brand = ui.painter().add(Shape::Noop);
                // Home with no destination switcher still needs a current-page
                // announcement. Keep it on the static mark, out of the tab order.
                if self.screen == Screen::Home && pc_choice.is_none() {
                    let mark = ui.interact(
                        brand_rect_with_safe(screen, safe),
                        Id::unique("home-brand"),
                        Sense::hover(),
                    );
                    mark.widget_info(|| {
                        egui::WidgetInfo::selected(egui::Role::Heading, true, true, tr("Home"))
                    });
                }
                x += 30.0 + 10.0;
                if screen.width() >= WORDMARK_GOES_BELOW
                    || (matches!(self.screen, Screen::Home | Screen::Apps(_))
                        && (screen.width() >= 370.0 || home_footer_height(ctx) > 0.0))
                {
                    x += measure(ui, "Nightjar", bold(19.0)) + 6.0;
                }
                x += CAPSULE_GAP;
                if !blocked
                    && !ctx.text_edit_focused()
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::K))
                {
                    self.open_search();
                }
                let show_power = !self.ios && !self.tv;
                let right_edge = if show_power {
                    bar.right() - BAR_H - CAPSULE_GAP
                } else {
                    bar.right()
                };
                let power_rect =
                    Rect::from_min_size(pos2(bar.right() - BAR_H, bar.top()), vec2(BAR_H, BAR_H));
                // On PCs the right end is where a PC is added: there is no PC to speak of or game to find.
                if self.screen == Screen::Hosts && first_run::first_run_of(view.hosts).is_some() {
                    // The first run: Add PC is the page's own.
                    if !use_bottom_tabs {
                        self.nav_capsule(ui, x, right_edge, bar, sense, commands);
                    }
                    if show_power {
                        self.power_capsule(ui, power_rect, sense);
                    }
                    return brand;
                }
                if self.screen == Screen::Hosts {
                    let add_w = add_pc_width(ui);
                    if !use_bottom_tabs {
                        self.nav_capsule(
                            ui,
                            x,
                            right_edge - add_w - CAPSULE_GAP,
                            bar,
                            sense,
                            commands,
                        );
                    }
                    let add = Rect::from_min_max(
                        pos2(right_edge - add_w, bar.top()),
                        pos2(right_edge, bar.bottom()),
                    );
                    self.add_pc_capsule(ui, add, sense);
                    if show_power {
                        self.power_capsule(ui, power_rect, sense);
                    }
                    return brand;
                }
                // Settings has its own search. The game search would take the user out of the
                // page they're editing. Its global keyboard shortcut remains available.
                let hide_top_search = (self.search_open && self.screen == Screen::AllGames)
                    || matches!(
                        self.screen,
                        Screen::Settings
                            | Screen::HostSettings(_)
                            | Screen::AppSettings(_)
                            | Screen::ProfileSettings(_)
                    );
                let pc_w = self.pc_capsule_width(ui, view);
                if matches!(self.screen, Screen::Home | Screen::Apps(_)) {
                    // Keep the search, switcher and settings stable when Work becomes available.
                    // Help remains in Settings, and the platform's own rail carries its shortcuts.
                    let tool = |right| {
                        Rect::from_min_size(pos2(right - BAR_H, bar.top()), Vec2::splat(BAR_H))
                    };
                    if home_footer_height(ctx) > 0.0 {
                        self.search_capsule(ui, tool(right_edge), true, sense);
                        if show_power {
                            self.power_capsule(ui, power_rect, sense);
                        }
                        if let Some(host) = pc_choice {
                            let tabs = Rect::from_min_size(
                                bar.min + vec2(0.0, BAR_H + CAPSULE_GAP),
                                vec2(bar.width().min(190.0), BAR_H),
                            );
                            self.destination_tabs(ui, host, tabs, sense, commands);
                        }
                        return brand;
                    }
                    let settings = tool(right_edge);
                    let pc_right = if use_bottom_tabs {
                        right_edge
                    } else {
                        settings.left() - CAPSULE_GAP
                    };
                    let management = !use_bottom_tabs && bar.width() >= 540.0;
                    let shortcuts = if management { 2.0 } else { 1.0 };
                    let tools_w = shortcuts * (BAR_H + CAPSULE_GAP);
                    let reserve = if pc_choice.is_some() && !below {
                        260.0
                    } else {
                        0.0
                    };
                    let free = pc_right - x - tools_w - reserve;
                    let pc_w = if free < 96.0 { BAR_H } else { pc_w.min(free) };
                    let pc =
                        Rect::from_min_size(pos2(pc_right - pc_w, bar.top()), vec2(pc_w, BAR_H));
                    let pcs = tool(pc.left() - CAPSULE_GAP);
                    let search = if management {
                        tool(pcs.left() - CAPSULE_GAP)
                    } else {
                        pcs
                    };
                    let tabs = pc_choice.map(|host| {
                        let rect = if below {
                            Rect::from_min_size(
                                bar.min + vec2(0.0, BAR_H + CAPSULE_GAP),
                                vec2(bar.width().min(214.0), BAR_H),
                            )
                        } else {
                            let end = search.left() - CAPSULE_GAP;
                            let width = (end - x).min(260.0);
                            let left =
                                (bar.center().x - width / 2.0).clamp(x, (end - width).max(x));
                            Rect::from_min_size(pos2(left, bar.top()), vec2(width, BAR_H))
                        };
                        (host, rect)
                    });
                    if let Some((host, rect)) = tabs.filter(|_| !below) {
                        self.destination_tabs(ui, host, rect, sense, commands);
                    }
                    self.search_capsule(ui, search, true, sense);
                    if management {
                        self.navigation_tool(ui, pcs, Screen::Hosts, sense, commands);
                    }
                    self.pc_capsule(ui, pc, view, sense);
                    if !use_bottom_tabs {
                        self.navigation_tool(ui, settings, Screen::Settings, sense, commands);
                    }
                    if show_power {
                        self.power_capsule(ui, power_rect, sense);
                    }
                    if let Some((host, rect)) = tabs.filter(|_| below) {
                        self.destination_tabs(ui, host, rect, sense, commands);
                    }
                    return brand;
                }
                let controls = Rect::from_min_max(bar.min, pos2(right_edge, bar.bottom()));
                let reserve = if hide_top_search {
                    0.0
                } else {
                    BAR_H + CAPSULE_GAP
                };
                let room = right_edge - x - reserve - if use_bottom_tabs { 0.0 } else { 204.0 };
                let pc_w = if room < 96.0 && self.capsule_host(view).is_some() {
                    BAR_H
                } else {
                    pc_w.min(room.max(96.0))
                };
                if !use_bottom_tabs {
                    let end = right_edge - pc_w - reserve - CAPSULE_GAP;
                    x = self.nav_capsule(ui, x, end, bar, sense, commands) + CAPSULE_GAP;
                }
                let pc = Rect::from_min_max(
                    pos2(controls.right() - pc_w, controls.top()),
                    controls.right_bottom(),
                );
                if !hide_top_search {
                    let search_room = pc.left() - x - CAPSULE_GAP;
                    let folds = screen.width() < SEARCH_FOLDS_BELOW || search_room < SEARCH_W;
                    let search_w = if folds { BAR_H } else { SEARCH_W };
                    let search = Rect::from_min_size(
                        pos2(pc.left() - CAPSULE_GAP - search_w, controls.top()),
                        vec2(search_w, BAR_H),
                    );
                    self.search_capsule(ui, search, folds, sense);
                }
                self.pc_capsule(ui, pc, view, sense);
                if show_power {
                    self.power_capsule(ui, power_rect, sense);
                }
                brand
            })
            .inner
    }

    fn navigation_tool(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        screen: Screen,
        sense: Sense,
        commands: &mut Vec<Command>,
    ) {
        let Some((name, _)) = DESTINATIONS.iter().find(|(_, s)| *s == screen) else {
            return;
        };
        let label = tr(name);
        let response = ui
            .interact(rect, Id::unique(("nav", name)), sense)
            .on_hover_text(label);
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::Button,
                sense.interactive(),
                self.screen.destination() == screen,
                label,
            )
        });
        self.focus_chrome(&response, &format!("top-{name}"));
        let ink = if response.hovered() || response.has_focus() {
            ui.painter()
                .rect_filled(rect, radius::CONTROL, *SURFACE_HIGH);
            *ON_SURFACE
        } else {
            secondary()
        };
        icons::paint(
            ui.painter(),
            destination_icon(screen),
            Rect::from_center_size(rect.center(), Vec2::splat(21.0)),
            ink,
        );
        focus_ring(ui, rect, &response, radius::CONTROL);
        if response.clicked() {
            self.go_destination(screen, commands);
        }
    }

    /// The brand in the place [`Self::top_bar`] kept for it, giving way to Back as a page scrolls.
    pub(super) fn paint_brand(
        &self,
        ctx: &egui::Context,
        place: egui::layers::ShapeIdx,
        logo: egui::TextureId,
    ) {
        let screen = ctx.content_rect();
        let safe = safe_area::safe_area(ctx);
        let alpha = brand_alpha_with_safe(screen, safe, self.back_slot);
        if alpha <= 0.0 {
            return;
        }
        let area = brand_rect_with_safe(screen, safe);
        let mark = Rect::from_min_size(area.min, Vec2::splat(30.0));
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        let tint = Color32::WHITE.gamma_multiply(alpha);
        let mut shapes = vec![Shape::image(logo, mark, uv, tint)];
        if screen.width() >= WORDMARK_GOES_BELOW
            || (matches!(self.screen, Screen::Home | Screen::Apps(_))
                && (screen.width() >= 370.0 || home_footer_height(ctx) > 0.0))
        {
            let ink = PAPER.gamma_multiply(alpha);
            let word = ctx.fonts_mut(|f| f.layout_no_wrap("Nightjar".to_owned(), bold(19.0), ink));
            let at = pos2(mark.right() + 10.0, mark.center().y - word.size().y / 2.0);
            shapes.push(Shape::galley(at, word, ink));
        }
        ctx.layer_painter(top_bar_layer())
            .set(place, Shape::Vec(shapes));
    }

    /// Back, in the chrome's layer so it passes over the page and takes the pointer first, drawn from
    /// the page's own header so its slot's place is this frame's and Tab meets it first. `slot` is the
    /// room the header keeps for it.
    pub(super) fn sticky_back(&mut self, page: &Ui, slot: Rect, said: &str) -> Response {
        let ctx = page.ctx().clone();
        let safe = safe_area::safe_area(&ctx);
        // iPhone Duo: Back stands under the side rail and passes over nothing.
        let on_rail = safe_area::duo(&ctx).map(|duo| {
            let tabs = self.rail_tabs().len();
            let rail = safe_area::nav_rail_rect(ctx.content_rect(), safe, duo, tabs);
            let back = safe_area::rail_back_rect(rail, BACK_SIZE);
            (
                back,
                safe_area::rail_touch_rect(ctx.content_rect(), rail, back),
            )
        });
        self.back_slot = on_rail.is_none().then(|| slot.top());
        let pad_pill = on_rail.is_none()
            && matches!(self.screen, Screen::Game { .. })
            && matches!(self.input_source, crate::input_source::InputSource::Pad(_));
        let pill_w = if pad_pill {
            BACK_SIZE + 30.0
        } else {
            BACK_SIZE
        };
        let rect = on_rail.map(|(back, _)| back).unwrap_or_else(|| {
            Rect::from_min_size(
                pos2(
                    slot.left(),
                    back_top_with_safe(ctx.content_rect(), safe, slot.top()),
                ),
                vec2(pill_w, BACK_SIZE),
            )
        });
        let mut ui = Ui::new(
            ctx.clone(),
            Id::unique("sticky-back"),
            UiBuilder::new()
                .layer_id(top_bar_layer())
                .accessibility_parent(page.unique_id())
                .max_rect(rect),
        );
        // A new Ui clips to its rect, which would square off the shadow and the focus halo.
        ui.set_clip_rect(ctx.content_rect());
        let enabled = page.is_enabled();
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let touch = on_rail.map_or(rect, |(_, touch)| touch);
        let response = ui.interact(touch, Id::unique("back"), sense);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, said));
        let r = t::RADIUS_CONTROL;
        let feel = glass::feel(&ctx, &response, 1.0, 1.0);
        let mut out = Vec::new();
        glass::surface(&mut out, &ctx, rect, r, glass::Material::Chrome);
        extend(&ui, out);
        hover_lift(&ui, rect, r, feel);
        if pad_pill {
            let icon_c = pos2(rect.left() + 20.0, rect.center().y);
            icons::paint(
                ui.painter(),
                Icon::Back,
                Rect::from_center_size(icon_c, Vec2::splat(19.0)),
                *ON_SURFACE,
            );
            let badge_r = Rect::from_center_size(
                pos2(rect.right() - 21.0, rect.center().y),
                vec2(26.0, 24.0),
            );
            ui.scope_builder(UiBuilder::new().max_rect(badge_r), |ui| {
                ui.centered_and_justified(|ui| {
                    crate::glyphs::show(
                        ui,
                        &self.input_source.back(self.settings.swap_face_buttons),
                    );
                });
            });
        } else {
            icons::paint(
                ui.painter(),
                Icon::Back,
                Rect::from_center_size(rect.center(), Vec2::splat(21.0)),
                *ON_SURFACE,
            );
        }
        focus_ring(&ui, rect, &response, r as u8);
        response.on_hover_text(said)
    }

    fn nav_capsule(
        &mut self,
        ui: &mut Ui,
        left: f32,
        ends_by: f32,
        bar: Rect,
        sense: Sense,
        commands: &mut Vec<Command>,
    ) -> f32 {
        const PAD: f32 = NAV_PAD;
        const ICON: f32 = NAV_ICON;
        const ICON_GAP: f32 = NAV_ICON_GAP;
        let marked = self.screen.destination();
        let offered = self.offered_destinations();
        let shown: Vec<(&str, Screen)> = DESTINATIONS
            .iter()
            .filter(|(_, s)| offered.contains(s))
            .map(|(n, s)| (*n, *s))
            .collect();
        let font = semibold(TAB_FONT);
        let words: Vec<f32> = shown
            .iter()
            .map(|(name, _)| measure(ui, tr(name), font.clone()))
            .collect();
        let (tab_pad, worded) = nav_fit(&words, ends_by - left);
        let widths: Vec<f32> = words
            .iter()
            .map(|word| tab_pad * 2.0 + ICON + if worded { ICON_GAP + word } else { 0.0 })
            .collect();
        let capsule = Rect::from_min_size(
            pos2(left, bar.top()),
            vec2(widths.iter().sum::<f32>() + PAD * 2.0, BAR_H),
        );
        let ctx = ui.ctx().clone();
        let r = t::RADIUS_CONTROL;
        let mut x = capsule.left() + PAD;
        let mut tabs = Vec::with_capacity(shown.len());
        for ((name, screen), width) in shown.iter().zip(&widths) {
            tabs.push((
                *name,
                *screen,
                Rect::from_min_size(
                    pos2(x, capsule.top() + PAD),
                    vec2(*width, BAR_H - 2.0 * PAD),
                ),
            ));
            x += width;
        }
        if let Some((_, _, tab)) = tabs.iter().find(|(_, s, _)| *s == marked) {
            let key = Id::unique(("nav-mark", worded, shown.len()));
            let mark = Rect::from_x_y_ranges(
                spring::glide(&ctx, key.with("left"), tab.left())
                    ..=spring::glide(&ctx, key.with("right"), tab.right()),
                tab.y_range(),
            );
            ui.painter()
                .rect_filled(mark, radius::CONTROL, *SURFACE_HIGH);
            ui.painter().hline(
                mark.x_range().shrink(6.0),
                mark.bottom() - 1.5,
                Stroke::new(3.0, *ACCENT_TEXT),
            );
        }
        for (name, screen, tab) in tabs {
            let is_marked = marked == screen;
            let hit = tab.expand2(vec2(((48.0 - tab.width()) * 0.5).max(0.0), PAD));
            let response = ui.interact(hit, Id::unique(("nav", name)), sense);
            // The marked one reads as selected, as the chosen filter chip does.
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, is_marked, tr(name))
            });
            let feel = glass::feel(&ctx, &response, 1.0, 1.0);
            if !is_marked {
                hover_lift(ui, tab, r, feel);
            }
            let ink = if is_marked {
                on_selected()
            } else if feel.hovered || feel.focused {
                *ON_SURFACE
            } else {
                secondary()
            };
            let icon_ink = if is_marked && !high_contrast() {
                *ACCENT_TEXT
            } else {
                ink
            };
            let icon = Rect::from_min_size(
                pos2(tab.left() + tab_pad, tab.center().y - ICON / 2.0),
                Vec2::splat(ICON),
            );
            icons::paint(ui.painter(), destination_icon(screen), icon, icon_ink);
            if worded {
                paint_text(
                    ui,
                    icon.right() + ICON_GAP,
                    tab.center().y,
                    tr(name),
                    font.clone(),
                    ink,
                );
            } else {
                response.clone().on_hover_text(tr(name));
            }
            focus_ring(ui, tab, &response, r as u8);
            self.focus_chrome(&response, &format!("top-{}", name));
            if response.clicked() && self.screen != screen {
                self.go_destination(screen, commands);
            }
        }
        capsule.right()
    }

    /// Chrome's own [`Self::focus_item`]: remembered and restored like any item, but it floats, so
    /// nothing scrolls to it.
    pub(super) fn focus_chrome(&mut self, response: &Response, key: &str) {
        // Focus moved by the arrow keys never reads as gained: a new key is what tells.
        if response.has_focus() && self.focused_key.as_deref() != Some(key) {
            self.focused_key = Some(key.to_owned());
            self.page_to_top = true;
        }
        if self.restore_key.as_deref() == Some(key) {
            self.restore_key = None;
            self.focus_screen = false;
            response.request_focus();
        }
    }

    /// Opens the search: All games is where it looks, so that page opens with the field focused.
    pub(super) fn open_search(&mut self) {
        self.search_open = true;
        self.search_focus = true;
        if self.screen != Screen::AllGames {
            self.library_filter = console::LibraryFilter::All;
            self.search_pushed = true;
            self.open(Screen::AllGames);
        }
        self.focus_screen = false;
    }

    /// Escape in the search: the words go, and a page opened for the search goes with them, the focus
    /// back where it was. True when it took the key.
    pub(super) fn escape_library_search(&mut self) -> bool {
        if self.screen != Screen::AllGames || !self.search_open {
            return false;
        }
        let pushed = std::mem::take(&mut self.search_pushed);
        self.search_open = false;
        self.library_query.clear();
        if pushed {
            self.leave();
        } else {
            self.focus_screen = true;
        }
        true
    }

    pub(super) fn home_footer(
        &mut self,
        page: &Ui,
        view: &View<'_>,
        blocked: bool,
        commands: &mut Vec<Command>,
    ) {
        let ctx = page.ctx();
        let screen = ctx.content_rect();
        let safe = safe_area::safe_area(ctx);
        let y = screen.bottom() - safe.bottom - home_footer_height(ctx);
        let panel = screen.with_min_y(y);
        let (left, right) = page_margins(ctx, screen.width());
        let cy = y + home_footer_height(ctx) * 0.5;
        let pcs = Rect::from_center_size(
            pos2(screen.left() + left + BAR_H / 2.0, cy),
            Vec2::splat(BAR_H),
        );
        let settings = Rect::from_center_size(
            pos2(screen.right() - right - BAR_H / 2.0, cy),
            Vec2::splat(BAR_H),
        );
        let sense = if blocked {
            Sense::hover()
        } else {
            Sense::click()
        };
        egui::Area::new(Id::unique("home-footer"))
            .accessibility_parent(page.unique_id())
            .order(egui::Order::Middle)
            .fixed_pos(panel.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_min_size(panel.size());
                ui.painter().rect_filled(panel, 0.0, *SURFACE);
                ui.painter()
                    .hline(panel.x_range(), y, Stroke::new(1.0, *OUTLINE_VARIANT));
                self.navigation_tool(ui, pcs, Screen::Hosts, sense, commands);
                let width = self
                    .pc_capsule_width(ui, view)
                    .min(settings.left() - pcs.right() - 2.0 * CAPSULE_GAP);
                let pc = Rect::from_min_size(
                    pcs.right_top() + vec2(CAPSULE_GAP, 0.0),
                    vec2(width, BAR_H),
                );
                self.pc_capsule(ui, pc, view, sense);
                self.navigation_tool(ui, settings, Screen::Settings, sense, commands);
            });
    }

    /// Compact portrait-phone bottom navigation bar (`width < 600pt` on touch devices) inset
    /// above the home indicator safe area.
    pub(super) fn bottom_tab_bar(&mut self, page: &Ui, blocked: bool, commands: &mut Vec<Command>) {
        let ctx = page.ctx();
        let screen = ctx.content_rect();
        let safe = safe_area::safe_area(ctx);
        let bottom_inset = safe.bottom.max(safe_area::keyboard_inset_bottom(ctx));
        let bar_h = t::SIZE_TAB_BAR_HEIGHT.max(54.0);
        let margin = 12.0;
        let bar = Rect::from_min_max(
            pos2(
                screen.left() + safe.left + margin,
                screen.bottom() - bottom_inset - bar_h - 8.0,
            ),
            pos2(
                screen.right() - safe.right - margin,
                screen.bottom() - bottom_inset - 8.0,
            ),
        );
        let marked = self.screen.destination();
        let offered = self.offered_destinations();
        let shown: Vec<(&str, Screen)> = DESTINATIONS
            .iter()
            .filter(|(_, s)| offered.contains(s))
            .map(|(n, s)| (*n, *s))
            .collect();
        if shown.is_empty() {
            return;
        }
        let sense = if blocked {
            Sense::hover()
        } else {
            Sense::click()
        };
        egui::Area::new(Id::unique("mobile-bottom-tabs"))
            .accessibility_parent(page.unique_id())
            .order(egui::Order::Middle)
            .fixed_pos(bar.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_min_size(bar.size());
                let mut out = Vec::new();
                glass::surface(&mut out, ctx, bar, bar_h / 2.0, glass::Material::Chrome);
                extend(ui, out);
                let pad = 4.0;
                let inner_w = (bar.width() - pad * 2.0).max(1.0);
                let tab_w = inner_w / (shown.len() as f32);
                let r = (bar_h - pad * 2.0) / 2.0;
                for (idx, (name, screen)) in shown.iter().enumerate() {
                    let tab = Rect::from_min_size(
                        pos2(bar.left() + pad + tab_w * idx as f32, bar.top() + pad),
                        vec2(tab_w, bar_h - pad * 2.0),
                    );
                    let is_marked = marked == *screen;
                    if is_marked {
                        let mut sel = Vec::new();
                        glass::solid(&mut sel, ctx, tab, r, shade::TINT_SELECTED_FILL.get());
                        extend(ui, sel);
                    }
                    let resp = ui.interact(tab, Id::unique(("bottom-nav", *name)), sense);
                    let ink = if is_marked { *ACCENT_TEXT } else { secondary() };
                    let icon_rect = Rect::from_center_size(
                        pos2(tab.center().x, tab.top() + 16.0),
                        Vec2::splat(20.0),
                    );
                    icons::paint(ui.painter(), destination_icon(*screen), icon_rect, ink);
                    ui.painter().text(
                        pos2(tab.center().x, tab.bottom() - 10.0),
                        Align2::CENTER_CENTER,
                        tr(name),
                        semibold(11.0),
                        if is_marked {
                            on_selected()
                        } else {
                            secondary()
                        },
                    );
                    if resp.clicked() && self.screen != *screen {
                        self.go_destination(*screen, commands);
                    }
                }
            });
    }

    /// The destinations the side rail shows.
    fn rail_tabs(&self) -> Vec<(&'static str, Screen)> {
        let offered = self.offered_destinations();
        DESTINATIONS
            .iter()
            .filter(|(_, s)| offered.contains(s))
            .copied()
            .collect()
    }

    /// iPhone Duo's destinations, in a rail at the side (`safe_area::nav_rail_rect`).
    pub(super) fn side_rail(
        &mut self,
        page: &Ui,
        duo: safe_area::Duo,
        blocked: bool,
        commands: &mut Vec<Command>,
    ) {
        let ctx = page.ctx();
        let marked = self.screen.destination();
        let shown = self.rail_tabs();
        if shown.is_empty() {
            return;
        }
        let rail = safe_area::nav_rail_rect(
            ctx.content_rect(),
            safe_area::safe_area(ctx),
            duo,
            shown.len(),
        );
        let sense = if blocked {
            Sense::hover()
        } else {
            Sense::click()
        };
        egui::Area::new(Id::unique("duo-side-rail"))
            .accessibility_parent(page.unique_id())
            .order(egui::Order::Middle)
            .fixed_pos(rail.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_min_size(rail.size());
                let mut out = Vec::new();
                glass::surface(&mut out, ctx, rail, RAIL_RADIUS, glass::Material::Chrome);
                extend(ui, out);
                let inner = rail.shrink(4.0);
                let tab_h = inner.height() / shown.len() as f32;
                for (index, (name, screen)) in shown.iter().enumerate() {
                    let tab = Rect::from_min_size(
                        pos2(inner.left(), inner.top() + tab_h * index as f32),
                        vec2(inner.width(), tab_h),
                    );
                    let is_marked = marked == *screen;
                    if is_marked {
                        let mut sel = Vec::new();
                        glass::solid(
                            &mut sel,
                            ctx,
                            tab,
                            RAIL_RADIUS - 4.0,
                            shade::TINT_SELECTED_FILL.get(),
                        );
                        extend(ui, sel);
                    }
                    let touch = safe_area::rail_touch_rect(ctx.content_rect(), rail, tab);
                    let resp = ui.interact(touch, Id::unique(("side-rail", *name)), sense);
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::Button,
                            !blocked,
                            is_marked,
                            tr(name),
                        )
                    });
                    let icon = Rect::from_center_size(
                        pos2(tab.center().x, tab.center().y - 8.0),
                        Vec2::splat(22.0),
                    );
                    icons::paint(
                        ui.painter(),
                        destination_icon(*screen),
                        icon,
                        if is_marked { *ACCENT_TEXT } else { secondary() },
                    );
                    // A long word in another language shrinks to the rail instead of running out of it.
                    let ink = if is_marked {
                        on_selected()
                    } else {
                        secondary()
                    };
                    let room = tab.width() - 4.0;
                    let wide = measure(ui, tr(name), semibold(11.0));
                    let size = if wide > room {
                        (11.0 * room / wide).max(8.0)
                    } else {
                        11.0
                    };
                    ui.painter().text(
                        pos2(tab.center().x, tab.bottom() - 13.0),
                        Align2::CENTER_CENTER,
                        tr(name),
                        semibold(size),
                        ink,
                    );
                    focus_ring(ui, tab, &resp, (RAIL_RADIUS - 4.0) as u8);
                    if resp.clicked() && self.screen != *screen {
                        self.go_destination(*screen, commands);
                    }
                }
            });
    }

    /// Enter on an empty field: as Escape, without leaving the page's filter or focus behind.
    pub(super) fn close_search(&mut self) {
        // The page stays, so it is no longer one a later Escape leaves.
        self.search_pushed = false;
        self.search_open = false;
        self.library_query.clear();
        self.focus_screen = true;
    }
}

mod capsules;
pub(super) use capsules::{
    capsule_width, control_capsule, danger_capsule, icon_capsule, info_chip, info_chip_width,
    pc_dot, play_button, play_width,
};
