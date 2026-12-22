//! Soft shadow nine-slices, glass surface finishes, hero play fills, feel springs, and deferred painting.

use super::*;

/// The alpha of a rounded rectangle under a Gaussian, `blur` as CSS means it (sigma is half).
pub(super) fn bake_soft(size: Vec2, r: f32, blur: f32, hollow: bool) -> egui::ColorImage {
    // Half resolution holds a blur this soft, and keeps the bake well under a millisecond each.
    let scale = if blur >= 8.0 { 0.5 } else { 1.0 };
    let pad = blur;
    let w = (((size.x + 2.0 * pad) * scale).ceil() as usize).max(2);
    let h = (((size.y + 2.0 * pad) * scale).ceil() as usize).max(2);
    let mut alpha = vec![0.0f32; w * h];
    let half = size / 2.0;
    let center = vec2(w as f32, h as f32) / (2.0 * scale);
    for y in 0..h {
        for x in 0..w {
            let p = vec2((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale) - center;
            let q = vec2(p.x.abs() - half.x + r, p.y.abs() - half.y + r);
            let d = vec2(q.x.max(0.0), q.y.max(0.0)).length() + q.x.max(q.y).min(0.0) - r;
            alpha[y * w + x] = (0.5 - d * scale).clamp(0.0, 1.0);
        }
    }
    let sigma = (blur / 2.0 * scale).max(0.5);
    let reach = (sigma * 3.0).ceil() as isize;
    let weights: Vec<f32> = (-reach..=reach)
        .map(|i| (-(i as f32).powi(2) / (2.0 * sigma * sigma)).exp())
        .collect();
    let total: f32 = weights.iter().sum();
    let mut across = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            across[y * w + x] = (-reach..=reach)
                .zip(&weights)
                .map(|(i, k)| alpha[y * w + (x as isize + i).clamp(0, w as isize - 1) as usize] * k)
                .sum::<f32>()
                / total;
        }
    }
    let mut image = egui::ColorImage::filled([w, h], Color32::TRANSPARENT);
    for y in 0..h {
        for x in 0..w {
            let a: f32 = (-reach..=reach)
                .zip(&weights)
                .map(|(i, k)| {
                    across[(y as isize + i).clamp(0, h as isize - 1) as usize * w + x] * k
                })
                .sum::<f32>()
                / total;
            // A hollow shadow, as CSS's box-shadow: nothing under the shape itself.
            let a = if hollow {
                a * (1.0 - alpha[y * w + x])
            } else {
                a
            };
            let v = (a * 255.0).round() as u8;
            image.pixels[y * w + x] = Color32::from_rgba_premultiplied(v, v, v, v);
        }
    }
    image
}

/// A blurred rounded shape, drawn as a nine-slice of a bake kept for its radius and blur. A shape
/// too small for flat middles (a capsule under a wide blur) gets a bake of its own short side.
pub fn soft(out: &mut Vec<Shape>, ctx: &Context, rect: Rect, r: f32, blur: f32, color: Color32) {
    soft_shape(out, ctx, rect, r, blur, color, false);
}

/// [`soft`] with nothing under `rect` itself: a glow around a shape, in any order with its fill.
pub fn soft_around(
    out: &mut Vec<Shape>,
    ctx: &Context,
    rect: Rect,
    r: f32,
    blur: f32,
    color: Color32,
) {
    soft_shape(out, ctx, rect, r, blur, color, true);
}

/// How long a window keeps still before it counts as resting.
const WINDOW_REST_S: f64 = 0.25;

/// Whether the window's size changed in the last moments, as seen by the bakes that ask.
pub(super) fn window_resizing(ctx: &Context) -> bool {
    let id = Id::unique("nightjar-soft-window");
    let (size, now) = (ctx.content_rect().size(), ctx.input(|i| i.time));
    match ctx.data(|d| d.get_temp::<(Vec2, f64)>(id)) {
        Some((seen, since)) if seen == size => now - since < WINDOW_REST_S,
        Some(_) => {
            ctx.data_mut(|d| d.insert_temp(id, (size, now)));
            true
        }
        None => {
            ctx.data_mut(|d| d.insert_temp(id, (size, f64::NEG_INFINITY)));
            false
        }
    }
}

/// How many soft shadow/halo nine-slice bakes stay cached in `ctx.data` across window resizes.
const SOFT_BAKES_KEPT: usize = 32;

#[derive(Clone, Default)]
struct SoftBakeOrder(std::collections::VecDeque<(Id, TextureId)>);

fn soft_bake_order_id() -> Id {
    Id::unique("nightjar-soft-order")
}

/// The bakes [`soft`] and [`soft_around`] draw with: shadows and halos, not what a page lays out.
pub type SoftTextures = Arc<std::collections::HashSet<TextureId>>;

fn soft_textures_id() -> Id {
    Id::unique("nightjar-soft-textures")
}

/// Forgets the soft bakes (a new renderer, Linux): they are baked again as they are drawn.
#[cfg_attr(windows, allow(dead_code))]
pub fn forget_soft(ctx: &Context) {
    ctx.data_mut(|d| {
        d.remove_by_type::<TextureHandle>();
        d.remove_by_type::<(TextureHandle, Vec2)>();
        d.remove_by_type::<SoftTextures>();
        d.remove_by_type::<SoftBakeOrder>();
    });
}

/// Every texture a blurred shape was drawn with so far.
pub fn soft_textures(ctx: &Context) -> SoftTextures {
    ctx.data(|d| d.get_temp(soft_textures_id()))
        .unwrap_or_default()
}

fn soft_shape(
    out: &mut Vec<Shape>,
    ctx: &Context,
    rect: Rect,
    r: f32,
    blur: f32,
    color: Color32,
    hollow: bool,
) {
    if blur <= 0.0 || color.a() == 0 || !rect.is_positive() {
        return;
    }
    let r = fit_radius(rect, r);
    let need = 2.0 * (r.max(blur) + 1.0);
    let baked = vec2(
        rect.width().min(need).round().max(1.0),
        rect.height().min(need).round().max(1.0),
    );
    let id = Id::unique((
        "nightjar-soft",
        r.round() as i32,
        blur.round() as i32,
        baked.x as i32,
        baked.y as i32,
        hollow,
    ));
    let latest_id = Id::unique((
        "nightjar-soft-latest",
        r.round() as i32,
        blur.round() as i32,
        hollow,
    ));
    let exact = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id));
    let (texture, baked) = match exact {
        Some(texture) => (texture, baked),
        None => {
            // A side under a wide blur follows the window; a drag would bake at each size on the
            // UI thread. It takes the last bake until the window rests, then its own.
            let stand_in = window_resizing(ctx)
                .then(|| ctx.data(|d| d.get_temp::<(egui::TextureHandle, Vec2)>(latest_id)))
                .flatten();
            match stand_in {
                Some(latest) => {
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64(WINDOW_REST_S));
                    latest
                }
                None => {
                    let handle = ctx.load_texture(
                        "glass-soft",
                        bake_soft(baked, r.min(baked.x / 2.0).min(baked.y / 2.0), blur, hollow),
                        egui::TextureOptions::LINEAR,
                    );
                    ctx.data_mut(|d| {
                        d.insert_temp(id, handle.clone());
                        d.insert_temp(latest_id, (handle.clone(), baked));
                        let soft = d.get_temp_mut_or_default::<SoftTextures>(soft_textures_id());
                        Arc::make_mut(soft).insert(handle.id());
                        let mut order = d
                            .get_temp::<SoftBakeOrder>(soft_bake_order_id())
                            .unwrap_or_default();
                        order.0.push_back((id, handle.id()));
                        while order.0.len() > SOFT_BAKES_KEPT {
                            if let Some((evict_id, evict_tex)) = order.0.pop_front() {
                                d.remove::<egui::TextureHandle>(evict_id);
                                if !order.0.iter().any(|(_, tex)| *tex == evict_tex) {
                                    let soft =
                                        d.get_temp_mut_or_default::<SoftTextures>(
                                            soft_textures_id(),
                                        );
                                    Arc::make_mut(soft).remove(&evict_tex);
                                }
                            }
                        }
                        d.insert_temp(soft_bake_order_id(), order);
                    });
                    (handle, baked)
                }
            }
        }
    };
    let pad = blur;
    let (mid_x, mid_y) = (
        slice_middle(rect.x_range(), baked.x),
        slice_middle(rect.y_range(), baked.y),
    );
    let xs = [rect.left() - pad, mid_x.0, mid_x.1, rect.right() + pad];
    let ys = [rect.top() - pad, mid_y.0, mid_y.1, rect.bottom() + pad];
    let (us, vs) = ([0.0, 0.5, 0.5, 1.0], [0.0, 0.5, 0.5, 1.0]);
    let mut mesh = Mesh::with_texture(texture.id());
    for j in 0..4 {
        for i in 0..4 {
            mesh.vertices.push(Vertex {
                pos: pos2(xs[i], ys[j]),
                uv: pos2(us[i], vs[j]),
                color,
            });
        }
    }
    for j in 0..3u32 {
        for i in 0..3u32 {
            let a = j * 4 + i;
            mesh.indices.extend([a, a + 1, a + 5, a, a + 5, a + 4]);
        }
    }
    out.push(Shape::mesh(mesh));
}

/// Where a nine-slice's stretching middle runs along one side. A side that rounded up for its bake
/// is shorter than the bake: its two halves meet at the centre and never overlap, since an overlap
/// paints the blur twice and shows as a bright line out to the bake's edge.
pub(super) fn slice_middle(side: egui::Rangef, baked: f32) -> (f32, f32) {
    if side.span() >= baked {
        (side.min + baked / 2.0, side.max - baked / 2.0)
    } else {
        (side.center(), side.center())
    }
}

/// The ring's width and gap: the TV's (`focus.ringWidthTv`, `focus.gapTv`) on an Apple TV, read
/// from across a room.
fn ring_width() -> f32 {
    if cfg!(target_os = "tvos") {
        crate::ui::design_tokens::FOCUS_RING_WIDTH_TV
    } else {
        ob::FOCUS_RING_WIDTH
    }
}

fn ring_gap() -> f32 {
    if cfg!(target_os = "tvos") {
        crate::ui::design_tokens::FOCUS_GAP_TV
    } else {
        ob::FOCUS_GAP
    }
}

/// A contrasting gap and a crisp outline stay legible on artwork and solid fills.
pub fn focus(out: &mut Vec<Shape>, ctx: &Context, rect: Rect, r: f32, on_moon: bool) {
    if !crate::ui::safe_area::shows_focus(ctx) {
        return;
    }
    let r = r.min(rect.height() / 2.0).min(rect.width() / 2.0);
    let high = high_contrast();
    let (ring, width, gap) = if high {
        (
            ob::HC_FOCUS_RING_COLOR,
            ob::HC_FOCUS_RING_WIDTH,
            ob::HC_FOCUS_GAP,
        )
    } else if on_moon {
        (
            shade::FOCUS_RING_COLOR_ON_MOON.get(),
            ring_width(),
            ring_gap(),
        )
    } else {
        (shade::FOCUS_RING_COLOR.get(), ring_width(), ring_gap())
    };
    let gap_rect = rect.expand(gap);
    let gap_color = if high {
        Color32::BLACK
    } else {
        shade::FOCUS_GAP_COLOR.get()
    };
    rim(out, ctx, gap_rect, r + gap, gap, &|_| gap_color);
    let ring_rect = rect.expand(gap + width);
    rim(out, ctx, ring_rect, r + gap + width, width, &|_| ring);
}

fn halo_reach_id() -> Id {
    Id::unique("nightjar-halo-reach")
}

/// Runs `add` with every focus halo fading out within `reach` points of its ring: for a panel whose
/// edge would otherwise cut the glow in a hard line.
pub fn with_halo_reach<R>(ctx: &Context, reach: f32, add: impl FnOnce() -> R) -> R {
    ctx.data_mut(|d| d.insert_temp(halo_reach_id(), reach));
    let inner = add();
    ctx.data_mut(|d| d.remove::<f32>(halo_reach_id()));
    inner
}

/// Crisp vertical specular rim for non-HC opaque surfaces: luminous 1 px top catchlight in
/// Night/OLED, clean mineral hairline in Day. Strictly zero blur and inside `rect`.
fn surface_rim(
    out: &mut Vec<Shape>,
    ctx: &Context,
    rect: Rect,
    r: f32,
    high: bool,
    hc_width: f32,
    crisp_control: bool,
) {
    if high {
        rim(out, ctx, rect, r, hc_width, &|_| {
            *crate::theme::OUTLINE_VARIANT
        });
        return;
    }
    if look() == Look::Day {
        let edge = if crisp_control {
            Color32::from_rgb(0xCA, 0xD0, 0xDC)
        } else {
            ob::DAY_TINT_RIM
        };
        rim(out, ctx, rect, r, 1.0, &|_| edge);
        return;
    }
    let body = *crate::theme::OUTLINE_VARIANT;
    let top = if crisp_control {
        Color32::from_rgb(0x4E, 0x58, 0x72)
    } else {
        Color32::from_rgb(0x44, 0x4D, 0x66)
    };
    let grad = gradient(rect, 180.0, &[(0.0, top), (0.32, body), (1.0, body)]);
    rim(out, ctx, rect, r, 1.0, &grad);
}

/// All desktop surfaces are opaque. No backdrop read, glow or shadow on any renderer.
pub fn surface(out: &mut Vec<Shape>, ctx: &Context, rect: Rect, r: f32, material: Material) {
    let day = look() == Look::Day;
    let fill = if day {
        ob::DAY_SURFACE_LOWEST
    } else {
        match material {
            Material::Chrome | Material::Chip => *crate::theme::SURFACE_HIGH,
            Material::Panel | Material::Menu => *crate::theme::SURFACE,
        }
    };
    let r = r.min(match material {
        Material::Chrome | Material::Chip => t::RADIUS_CONTROL,
        Material::Panel | Material::Menu => t::RADIUS_PANEL,
    });
    let high = high_contrast();
    solid(
        out,
        ctx,
        rect,
        r,
        if high { ob::GLASS_SOLID_FILL } else { fill },
    );
    let is_control = matches!(material, Material::Chrome | Material::Chip);
    surface_rim(out, ctx, rect, r, high, 2.0, is_control);
}

pub use surface as without_backdrop;

/// Where `rect` lies inside `area`, as a uv rectangle: glass samples the screen behind it.
pub(super) fn uv_in(area: Rect, rect: Rect) -> Rect {
    let at = |p: Pos2| {
        pos2(
            (p.x - area.min.x) / area.width().max(1e-3),
            (p.y - area.min.y) / area.height().max(1e-3),
        )
    };
    Rect::from_min_max(at(rect.min), at(rect.max))
}

fn tinted_id() -> Id {
    Id::unique("nightjar-glass-tinted")
}

/// Notes where a see-through tint went this pass. A tint blurs nothing, so the sky's stars, which
/// are sharp dots over its texture, would read through it as specks on a card or a button: the
/// backdrop leaves them out there ([`tinted`]).
fn note_tint(ctx: &Context, rect: Rect) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let noted = d.get_temp_mut_or_default::<(u64, Vec<Rect>)>(tinted_id());
        if noted.0 != pass {
            *noted = (pass, Vec::new());
        }
        noted.1.push(rect);
    });
}

/// Where see-through tints went this pass, so far.
pub fn tinted(ctx: &Context) -> Vec<Rect> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, Vec<Rect>)>(tinted_id()))
        .filter(|(at, _)| *at == pass)
        .map(|(_, rects)| rects)
        .unwrap_or_default()
}

/// Cards and settings groups share a neutral fill and one subdued divider.
pub fn group(out: &mut Vec<Shape>, ctx: &Context, rect: Rect, r: f32, fill: Color32) {
    note_tint(ctx, rect);
    let high = high_contrast();
    let base = if !high
        && look() == Look::Day
        && (fill.a() < 255 || fill == ob::DAY_SURFACE || fill == ob::DAY_SURFACE_LOW)
    {
        ob::DAY_SURFACE_LOWEST
    } else if fill.a() == 255 {
        fill
    } else {
        *crate::theme::SURFACE
    };
    let r = r.min(t::RADIUS_GROUP);
    solid(out, ctx, rect, r, base);
    surface_rim(out, ctx, rect, r, high, 1.5, false);
}

pub fn control(out: &mut Vec<Shape>, ctx: &Context, rect: Rect, r: f32) {
    surface(out, ctx, rect, r, Material::Chrome);
}

pub fn on_play() -> Color32 {
    *crate::theme::ON_MOON
}

pub fn play(out: &mut Vec<Shape>, ctx: &Context, rect: Rect, r: f32) {
    let r = r.min(t::RADIUS_CONTROL);
    solid(out, ctx, rect, r, *crate::theme::MOON);
    if high_contrast() {
        rim(out, ctx, rect, r, 1.5, &|_| ob::HC_RIM);
    } else {
        let bottom = if look() == Look::Day {
            ob::DAY_PLAY_RIM_BOTTOM
        } else {
            ob::NIGHT_PLAY_RIM_BOTTOM
        };
        let bevel = gradient(
            rect,
            180.0,
            &[
                (0.0, ob::PLAY_RIM_TOP),
                (0.32, Color32::TRANSPARENT),
                (0.75, Color32::TRANSPARENT),
                (1.0, bottom),
            ],
        );
        rim(out, ctx, rect, r, 1.0, &bevel);
    }
}

/// A cover's crisp 1 px hairline lip over its art (zero heavy glossy sheen).
pub fn cover_finish(out: &mut Vec<Shape>, ctx: &Context, rect: Rect, r: f32, hover_boost: f32) {
    if high_contrast() {
        rim(out, ctx, rect, r, 1.5, &|_| ob::HC_RIM);
        return;
    }
    if look() == Look::Day {
        // Keep bright/white covers grounded cleanly on the pale Alabaster Mineral canvas.
        let top_a = (44.0 * hover_boost).min(110.0).round() as u8;
        let bot_a = (68.0 * hover_boost).min(150.0).round() as u8;
        let day_edge = |a: u8| {
            let pm = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
            Color32::from_rgba_premultiplied(pm(0x11), pm(0x13), pm(0x18), a)
        };
        let color = gradient(
            rect,
            180.0,
            &[(0.0, day_edge(top_a)), (1.0, day_edge(bot_a))],
        );
        rim(out, ctx, rect, r, 1.0, &color);
        return;
    }
    // Every channel, as the colour is premultiplied: restrained hairline lip only.
    let boost = |c: Color32| {
        let up = |v: u8| (f32::from(v) * hover_boost).min(255.0) as u8;
        let a = up(c.a());
        Color32::from_rgba_premultiplied(up(c.r()).min(a), up(c.g()).min(a), up(c.b()).min(a), a)
    };
    let color = gradient(
        rect,
        168.0,
        &[
            (0.0, boost(shade::COVER_RIM_TOP.get())),
            (0.3, boost(shade::COVER_RIM_BOTTOM.get())),
            (1.0, boost(shade::COVER_RIM_BOTTOM.get())),
        ],
    );
    rim(out, ctx, rect, r, 1.0, &color);
}

/// How a control or cover feels this frame: the current input and eased visual feedback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Feel {
    pub hovered: bool,
    pub focused: bool,
    pub pressed: bool,
    pub scale: f32,
    pub lift: f32,
}

/// The states of `response` and their target scale: `focus_scale` on focus, `hover_scale`
/// under the pointer, the press scale while held. With reduced motion nothing scales.
pub fn feel(ctx: &Context, response: &egui::Response, focus_scale: f32, hover_scale: f32) -> Feel {
    let (hovered, focused, pressed) = (
        crate::ui::safe_area::shows_hover(ctx, response.hovered()),
        response.has_focus(),
        response.is_pointer_button_down_on(),
    );
    let target = if !spring::motion(ctx) {
        t::REDUCED_FOCUS_SCALE
    } else if pressed {
        t::PRESS_SCALE
    } else if focused {
        focus_scale
    } else if hovered {
        hover_scale
    } else {
        1.0
    };
    let scale = spring::glide(ctx, response.id.with("feel"), target);
    let lift = spring::glide(
        ctx,
        response.id.with("lift"),
        if pressed { 2.0 } else { f32::from(hovered) },
    );
    Feel {
        lift,
        hovered,
        focused,
        pressed,
        scale,
    }
}

pub(super) fn deferred_id() -> Id {
    Id::unique("nightjar-glass-deferred")
}

fn deferred_sig_id() -> Id {
    Id::unique("nightjar-glass-deferred-sig")
}

fn mix_deferred_sig(sig: u64, clip: Rect, shapes: &[Shape]) -> u64 {
    let mut h = sig ^ (shapes.len() as u64).wrapping_mul(0x517cc1b727220a95);
    for v in [clip.min.x, clip.min.y, clip.max.x, clip.max.y] {
        h = (h.rotate_left(7) ^ u64::from(v.to_bits())).wrapping_mul(0x9e3779b97f4a7c15);
    }
    if let Some(first) = shapes.first() {
        let r = match first {
            Shape::Rect(r) => r.rect,
            Shape::Mesh(m) => m
                .vertices
                .first()
                .map_or(Rect::NOTHING, |v| Rect::from_min_max(v.pos, v.pos)),
            other => other.visual_bounding_rect(),
        };
        for v in [r.min.x, r.min.y, r.max.x, r.max.y] {
            h = (h.rotate_left(5) ^ u64::from(v.to_bits())).wrapping_mul(0x9e3779b97f4a7c15);
        }
    }
    h
}

fn push_deferred(ui: &Ui, clip: Rect, shapes: Vec<Shape>) {
    ui.ctx().data_mut(|d| {
        let sig = d.get_temp::<u64>(deferred_sig_id()).unwrap_or(0);
        d.insert_temp(deferred_sig_id(), mix_deferred_sig(sig, clip, &shapes));
        d.get_temp_mut_or_default::<Vec<(Rect, Vec<Shape>)>>(deferred_id())
            .push((clip, shapes));
    });
}

/// Shapes to paint after the rest of the page: a lifted cover rises over its neighbours.
pub fn defer(ui: &Ui, shapes: Vec<Shape>) {
    push_deferred(ui, ui.clip_rect(), shapes);
}

/// [`defer`] for what has the focus: its halo may reach past the scroll area, whose edge would cut it
/// straight. A focused thing has been scrolled into view, so nothing else shows over its neighbours.
pub fn defer_focused(ui: &Ui, shapes: Vec<Shape>) {
    let clip = ui
        .clip_rect()
        .expand(t::FOCUS_HALO_BLUR + t::FOCUS_GAP + t::FOCUS_RING_WIDTH);
    push_deferred(ui, clip, shapes);
}

/// Lightweight fingerprint of deferred shapes pushed so far this pass (0 when none), without
/// cloning the shape buffers.
pub fn deferred_sig(ctx: &Context) -> u64 {
    ctx.data(|d| d.get_temp(deferred_sig_id())).unwrap_or(0)
}

/// What is deferred so far, left in place.
pub fn deferred(ctx: &Context) -> Vec<(Rect, Vec<Shape>)> {
    ctx.data(|d| d.get_temp(deferred_id())).unwrap_or_default()
}

/// What is deferred so far, taken away, for a test to look at.
#[cfg(test)]
pub fn take_deferred(ui: &Ui) -> Vec<(Rect, Vec<Shape>)> {
    ui.ctx().data_mut(|d| {
        d.remove::<u64>(deferred_sig_id());
        std::mem::take(d.get_temp_mut_or_default::<Vec<(Rect, Vec<Shape>)>>(deferred_id()))
    })
}

/// Paints what was deferred, each in the clip it was asked for in.
pub fn flush_deferred(ui: &Ui) {
    let deferred = ui.ctx().data_mut(|d| {
        d.remove::<u64>(deferred_sig_id());
        std::mem::take(d.get_temp_mut_or_default::<Vec<(Rect, Vec<Shape>)>>(deferred_id()))
    });
    for (clip, shapes) in deferred {
        ui.painter().with_clip_rect(clip).extend(shapes);
    }
}
