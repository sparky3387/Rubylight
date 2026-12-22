//! A short PC library keeps the app name and action beside each cover, even before art arrives.

use super::*;
use nightjar_policy::http::{App, AppControl, AppRole, PERMISSION_LAUNCH};

pub(in crate::ui) fn tools_height(tv: bool) -> f32 {
    if tv { 72.0 } else { ACTION_H }
}

/// Keep these in place while the list reloads, including when its cards temporarily disappear.
pub(super) struct Tools {
    view: f32,
    refresh: f32,
    size: Size,
}

impl Tools {
    pub(super) fn fit(ui: &Ui, tv: bool) -> Self {
        let size = Size {
            height: tools_height(tv),
            font: if tv { text::TITLE } else { text::BODY },
            ..Size::CONTROL
        };
        let measure =
            |words| chrome::measure(ui, words, semibold(size.font)) + size.pad * 2.0 + 26.0;
        let view = measure(tr("View"));
        let refresh = measure(tr("Refresh"));
        let room = ui.available_rect_before_wrap().right() - ui.min_rect().left() - BACK_SIZE;
        let labels = room >= MIN_TITLE_ROOM + ACTIONS_GAP * 3.0 + view + refresh;
        Self {
            view: if labels { view } else { size.height },
            refresh: if labels { refresh } else { size.height },
            size,
        }
    }

    pub(super) fn width(&self) -> f32 {
        self.view + ACTIONS_GAP + self.refresh
    }

    pub(super) fn view(&self, ui: &mut Ui, host: u64, start: Pos2) -> Response {
        let rect = Rect::from_min_size(start, vec2(self.view, self.size.height));
        self.tool(
            ui,
            rect,
            Id::unique(("apps-view", host)),
            Icon::Sliders,
            tr("View"),
            false,
        )
    }

    pub(super) fn refresh(&self, ui: &mut Ui, host: u64, start: Pos2, working: bool) -> Response {
        let pos = start + vec2(self.view + ACTIONS_GAP, 0.0);
        let rect = Rect::from_min_size(pos, vec2(self.refresh, self.size.height));
        self.tool(
            ui,
            rect,
            Id::unique(("apps-refresh", host)),
            Icon::Refresh,
            tr("Refresh"),
            working,
        )
    }

    fn tool(
        &self,
        ui: &mut Ui,
        rect: Rect,
        id: Id,
        icon: Icon,
        label: &str,
        working: bool,
    ) -> Response {
        let labeled = rect.width() > rect.height();
        let words = if labeled { label } else { "" };
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let r = button_at_least(
            &mut child,
            Some(id),
            (!working).then_some(icon),
            words,
            None,
            Tone::Quiet,
            self.size,
            rect.width(),
        );
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
        if working {
            let x = if labeled {
                rect.left() + self.size.pad
            } else {
                rect.center().x
            };
            let spin = Rect::from_center_size(pos2(x, rect.center().y), Vec2::splat(18.0));
            let mut child = ui.new_child(UiBuilder::new().max_rect(spin));
            spinner(&mut child, 9.0);
        }
        if labeled { r } else { r.on_hover_text(label) }
    }
}

pub(super) struct AppSlots {
    pub columns: usize,
    pub width: f32,
    pub height: f32,
    pub compact: bool,
    tv: bool,
    featured: bool,
}

impl Launcher {
    pub(super) fn app_slots(&self, ui: &Ui, count: usize) -> AppSlots {
        let room = ui.available_width();
        if !(1..=6).contains(&count) {
            let (columns, width) = grid_up_to(room, self.cover_widest());
            return AppSlots {
                columns,
                width,
                height: cover_height(width),
                compact: false,
                tv: self.tv,
                featured: false,
            };
        }
        // Two pairs balance four entries. Allow a third column for three, five or six.
        let max = if count == 4 { 2 } else { count.min(3) };
        let min_width = if self.tv { 420.0 } else { 328.0 };
        let fit = ((room + POSTER_GAP) / (min_width + POSTER_GAP)).floor() as usize;
        let columns = fit.clamp(1, max);
        let width = ((room + POSTER_GAP) / columns as f32 - POSTER_GAP)
            .floor()
            .min(if self.tv { 780.0 } else { 600.0 });
        let cover = if self.tv {
            104.0
        } else if width < 360.0 {
            60.0
        } else {
            80.0
        };
        let cover = (cover * self.settings.home_card_size.scale()).min(width * 0.25);
        AppSlots {
            columns,
            width,
            height: cover_height(cover).max(if self.tv { 108.0 } else { 78.0 }) + 2.0 * space::M,
            compact: true,
            tv: self.tv,
            featured: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Status {
    Play,
    Running,
    Resume,
    Monitor,
    Input,
    Disconnect,
    Quit,
    Hidden,
    Details,
}

impl Status {
    fn line(self) -> (Icon, &'static str, Role) {
        match self {
            Self::Play => (Icon::Play, tr("Play"), ACCENT_TEXT),
            Self::Running => (Icon::Play, tr("Running"), ON_SURFACE_VARIANT),
            Self::Resume => (Icon::Play, tr("Resume"), ACCENT_TEXT),
            Self::Monitor => (Icon::Monitor, tr("View only"), ON_SURFACE_VARIANT),
            Self::Input => (Icon::Gamepad, tr("Input-only"), ON_SURFACE_VARIANT),
            Self::Disconnect => (Icon::Unlink, tr("Disconnect"), ON_SURFACE_VARIANT),
            Self::Quit => (Icon::Power, tr("Quit game"), ON_SURFACE_VARIANT),
            Self::Hidden => (Icon::EyeOff, tr("Hidden"), ON_SURFACE_VARIANT),
            Self::Details => (Icon::Info, tr("Details"), ON_SURFACE_VARIANT),
        }
    }
}

/// A control can request confirmation or join a session in another role. Only advertise
/// immediate Play for an ordinary app when nothing is running and the PC allows launch.
pub(super) fn status(host: &Host, app: &App, running: bool, hidden: bool) -> Option<Status> {
    if running {
        return Some(Status::Running);
    }
    if hidden {
        return Some(Status::Hidden);
    }
    match app.control {
        AppControl::DisconnectMonitor | AppControl::DisconnectInput => Some(Status::Disconnect),
        AppControl::Terminate => Some(Status::Quit),
        _ if app.role(false) == AppRole::RemoteMonitor => Some(Status::Monitor),
        AppControl::Input => Some(Status::Input),
        AppControl::Resume | AppControl::RunningGame => Some(Status::Resume),
        AppControl::None
            if host.running_app().is_none()
                && host
                    .info
                    .as_ref()
                    .is_none_or(|i| i.capabilities.has_permission(PERMISSION_LAUNCH)) =>
        {
            Some(Status::Play)
        }
        _ => None,
    }
}

impl AppSlots {
    /// Centre a small live collection in the space left by the toolbar. On TV,
    /// let the focused art take the space above its caption when the row fits.
    pub(super) fn arrange(mut self, ui: &mut Ui, count: usize, hidden: bool) -> Self {
        if !self.compact || ui.available_width() < 700.0 {
            return self;
        }
        let rows = count.div_ceil(self.columns) as f32;
        // Use the header's actual height, independent of how far the page has scrolled.
        let toolbar = ui.cursor().top() - ui.max_rect().top();
        let bottom = space::XXL
            + safe_area::safe_area(ui.ctx()).bottom
            + chrome::home_footer_height(ui.ctx());
        let hidden = if hidden {
            CONTROL_HEIGHT + GRID_ROW_GAP
        } else {
            0.0
        };
        let space = ui.ctx().content_rect().height() - toolbar - bottom - hidden;
        let available = (space - (rows - 1.0) * GRID_ROW_GAP) / rows;
        if (rows == 1.0 || self.tv) && available >= 290.0 {
            self.height = if self.tv {
                (available * 0.76).clamp(248.0, 495.0)
            } else {
                (available * 0.46).clamp(176.0, (self.width * 0.50).max(176.0))
            };
            self.featured = true;
        }
        let air = ((available - self.height) * rows * 0.26)
            .clamp(0.0, if self.tv { 160.0 } else { 120.0 });
        ui.add_space(air);
        self
    }

    pub(super) fn card(
        &self,
        ui: &mut Ui,
        cover: Id,
        name: &str,
        art: Option<&Art>,
        status: Option<Status>,
        options: bool,
    ) -> (Response, Option<Response>) {
        let (rect, _) = ui.allocate_exact_size(vec2(self.width, self.height), Sense::hover());
        let menu_w = tools_height(self.tv);
        let body = if options {
            rect.with_max_x(rect.right() - menu_w - space::S)
        } else {
            rect
        };
        let id = cover.with("app-card");
        let response = ui
            .interact(body, id, Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let line = status.map(Status::line);
        let said = line.map_or_else(
            || name.to_owned(),
            |(_, label, _)| format!("{name}, {label}"),
        );
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &said));
        if !ui.is_rect_visible(rect.expand(8.0)) {
            return (response, None);
        }
        card_fill(ui.painter(), rect, &response);
        let pad = if self.featured { space::L } else { space::M };
        let (image, words) = if self.featured && self.tv {
            let caption = if self.height >= 320.0 { 144.0 } else { 118.0 };
            let field = rect.shrink(pad).with_max_y(rect.bottom() - caption);
            let h = field.height().min(310.0);
            let w = if matches!(art, Some(Art::Ready(_))) {
                h * t::COVER_ASPECT
            } else {
                (h * 1.6).min(field.width())
            };
            let image = Rect::from_center_size(field.center(), vec2(w.round(), h));
            let words = body
                .with_min_y(field.bottom())
                .shrink2(vec2(space::XL, 0.0));
            (image, words)
        } else {
            let h = self.height - 2.0 * pad;
            let image = Rect::from_min_size(
                rect.min + Vec2::splat(pad),
                vec2((h * t::COVER_ASPECT).round(), h),
            );
            let gap = if self.width < 360.0 {
                space::M
            } else if self.featured {
                space::XL
            } else {
                space::L
            };
            let words = body
                .with_min_x(image.right() + gap)
                .with_max_x(body.right() - space::S);
            (image, words)
        };
        thumbnail(ui, image, cover, name, art, status);
        let cut = self.labels(ui, words, name, line);
        let response = if cut {
            response.on_hover_text(&said)
        } else {
            response
        };
        focus_ring(ui, rect, &response, radius::PANEL);
        let dots = options.then(|| {
            let hit = rect.with_min_x(body.right()).with_min_y(words.top());
            more_button(ui, hit, id.with("options"), name, menu_w)
        });
        (response, dots)
    }

    /// Two lines leave room for app names on small screens. Keep the text block centred
    /// whether a role or action is present or the title is on its own.
    fn labels(&self, ui: &Ui, words: Rect, name: &str, line: Option<(Icon, &str, Role)>) -> bool {
        let p = ui.painter_at(words);
        let title_size = if self.tv && self.featured {
            t::TYPE_HERO_SIZE
        } else if self.tv || self.featured && self.width > 440.0 {
            text::LARGE_TITLE
        } else if self.featured || self.width >= 460.0 {
            text::TITLE
        } else {
            text::SECTION
        };
        let label_size = if self.tv {
            text::TITLE
        } else if self.featured {
            text::SECTION
        } else if self.width < 360.0 {
            text::LABEL
        } else {
            text::BODY
        };
        let mut job = egui::text::LayoutJob::simple(
            name.to_owned(),
            if self.featured {
                bold(title_size)
            } else {
                semibold(title_size)
            },
            *ON_SURFACE,
            words.width().max(1.0),
        );
        job.wrap.max_rows = 2;
        let title = p.layout_job(job);
        let side = label_size + 2.0;
        let gap = space::S;
        let height = title.size().y + if line.is_some() { gap + side } else { 0.0 };
        let top = words.center().y - height / 2.0;
        let mut cut = title.elided;
        p.galley(pos2(words.left(), top), title, *ON_SURFACE);
        if let Some((icon, label, ink)) = line {
            let y = top + height - side / 2.0;
            let mark =
                Rect::from_center_size(pos2(words.left() + side / 2.0, y), Vec2::splat(side));
            icons::paint(&p, icon, mark, *ink);
            let text = words.with_min_x(mark.right() + gap);
            cut |= card_line(
                &p,
                text.expand2(vec2(CARD_PAD, 0.0)),
                y - words.top(),
                label,
                semibold(label_size),
                *ink,
            );
        }
        cut
    }
}

fn thumbnail(
    ui: &Ui,
    image: Rect,
    cover: Id,
    name: &str,
    art: Option<&Art>,
    status: Option<Status>,
) {
    let running = status == Some(Status::Running);
    if matches!(art, Some(Art::Ready(_))) {
        paint_cover(ui, image, cover, name, art, running);
        return;
    }
    use nightjar_policy::tile::{tile_pair, title_hash};
    let p = ui.painter_at(image);
    let (base, _) = tile_colors(tile_pair(title_hash(name)));
    p.rect_filled(image, radius::SMALL, base);
    let center = image.center();
    let side = image.width().min(image.height()).min(240.0);
    let glyph = Rect::from_center_size(center, Vec2::splat(side * 0.62));
    // The host gives control tiles their roles. A regular app can have any title.
    let icon = match status {
        Some(Status::Monitor) => Some(Icon::Monitor),
        Some(Status::Input) => Some(Icon::Controller),
        Some(Status::Quit) => Some(Icon::Power),
        Some(Status::Disconnect) => Some(Icon::Unlink),
        Some(Status::Resume) => Some(Icon::Play),
        _ => None,
    };
    if let Some(icon) = icon {
        icons::paint(&p, icon, glyph, Color32::WHITE);
        if icon == Icon::Monitor {
            icons::paint(
                &p,
                Icon::Eye,
                Rect::from_center_size(center - vec2(0., side * 0.05), Vec2::splat(side * 0.23)),
                t::COLOR_ON_SELECTED,
            );
        }
    } else if let Some(first) = name.trim().chars().next() {
        let big = side >= 72.0;
        if big {
            let frame = Rect::from_center_size(center, vec2(side * 0.74, side * 0.62));
            let ink = tint(base, Color32::WHITE, 0.54);
            p.rect_filled(
                frame.translate(vec2(0.06, -0.07) * side),
                radius::SMALL,
                tint(base, Color32::WHITE, 0.24),
            );
            p.rect_filled(frame, radius::SMALL, t::COLOR_SURFACE);
            p.rect_stroke(
                frame,
                radius::SMALL,
                Stroke::new(1.0, ink),
                StrokeKind::Inside,
            );
            for i in 0..3 {
                p.circle_filled(
                    frame.min + vec2(0.07 + i as f32 * 0.05, 0.06) * side,
                    side * 0.014,
                    if i == 0 { t::COLOR_ON_SELECTED } else { ink },
                );
            }
        }
        let offset = if big { side * 0.04 } else { 0.0 };
        let size = if big { side * 0.33 } else { side * 0.48 };
        p.text(
            center + vec2(0., offset),
            Align2::CENTER_CENTER,
            first,
            bold(size),
            Color32::WHITE,
        );
    }
    if running {
        let mut dot = Vec::new();
        running_dot(&mut dot, image);
        p.extend(dot);
    }
}

/// As on a poster, the menu is a separate pointer and screen reader action.
/// One D-pad stop per app keeps Left/Right between games. F2 or X opens Options.
fn more_button(ui: &mut Ui, hit: Rect, id: Id, name: &str, menu_w: f32) -> Response {
    let p = ui.painter_at(hit);
    let label = format!("{}, {name}", tr("Options"));
    let more = ui
        .interact(hit, id, Sense::CLICK)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(&label);
    more.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &label));
    let center = hit.center() - vec2(space::S / 2.0, 0.0);
    if more.hovered() || hit.height() >= 158. || menu_w >= 72. {
        p.rect_filled(
            Rect::from_center_size(center, Vec2::splat(menu_w)),
            radius::CONTROL,
            *state_fill(
                SURFACE_HIGH,
                more.hovered(),
                more.is_pointer_button_down_on(),
            ),
        );
    }
    icons::paint(
        &p,
        Icon::Dots,
        Rect::from_center_size(center, Vec2::splat(menu_w / 2.0)),
        *ON_SURFACE_VARIANT,
    );
    more
}
