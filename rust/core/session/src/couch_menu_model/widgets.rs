//! Drawing primitives over the menu's 1x canvas: anti-aliased rounded
//! rectangles, capsules and polygons, and the widgets built from them (pill
//! switch, inline slider, chevrons, keycaps, header badge, and the rounded
//! studio shell with premultiplied corner alpha).
use std::sync::Arc;

use super::theme_70::{
    BRAND, CARD, EDGE_TOP, FOCUS, FOCUS_GLOW, FOCUS_INK, FOCUS_RIM, FOCUS_TROUGH, HAIRLINE, INK,
    INK_2, MUTED, OK, Rgb, STAGE, SURFACE_SUB, TRACK,
};

/// Size and corner-radius bits a cached shell is valid for.
type ShellKey = (u32, u32, u32);
/// A cached shell: its key and premultiplied RGBA pixels.
type ShellCacheEntry = (ShellKey, Vec<u8>);
/// The last panel shell computed on this thread.
type ShellCache = std::cell::RefCell<Option<ShellCacheEntry>>;

// The last panel shell computed on this thread, keyed by size and radius:
// the shell is the same for every page at one layout, and computing it is
// a hypot per pixel.
thread_local! {
    static SHELL_CACHE: ShellCache = const { std::cell::RefCell::new(None) };
}

/// An RGBA8 image, drawn back to front.
pub(super) struct Canvas {
    pub width: u32,
    pub height: u32,
    /// Pixels inside the `panel_shell` opaque bands (`[1..w-1] x [opaque_inset..h-opaque_inset]`
    /// or `[opaque_inset..w-opaque_inset] x [1..h-1]`) are guaranteed to have `alpha == 0xff`,
    /// enabling full 32-bit RGBA vectorized span fills while staying bit-identical everywhere.
    opaque_inset: u32,
    pub rgba: Arc<[u8]>,
}

/// How a row's controls are coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Normal,
    /// On the ruby focus card.
    Focused,
    Locked,
}

#[inline]
fn fill_rgb_span(row: &mut [u8], x0: u32, x1: u32, colour: Rgb, opaque_alpha: bool) {
    if x0 >= x1 {
        return;
    }
    let start = (x0 * 4) as usize;
    let end = (x1 * 4) as usize;
    if opaque_alpha {
        let px = [colour[0], colour[1], colour[2], 0xff];
        row[start..end].as_chunks_mut::<4>().0.fill(px);
    } else {
        for px in row[start..end].as_chunks_mut::<4>().0 {
            px[0] = colour[0];
            px[1] = colour[1];
            px[2] = colour[2];
        }
    }
}

#[inline]
fn blend_pixel(px: &mut [u8], colour: Rgb, coverage: f32) {
    if coverage >= 1. {
        px[0] = colour[0];
        px[1] = colour[1];
        px[2] = colour[2];
        return;
    }
    for (under, over) in px[..3].iter_mut().zip(colour) {
        let mixed = f32::from(*under) + (f32::from(over) - f32::from(*under)) * coverage;
        *under = mixed.round() as u8;
    }
}

impl Canvas {
    /// Creates a canvas pre-filled with the rounded obsidian studio shell
    /// (`STAGE` interior, `HAIRLINE` 1-px frame with an `EDGE_TOP` specular top
    /// rim, and premultiplied smooth corner alpha outside `radius`), cloning
    /// directly from the thread-local shell cache on hit without a double fill
    /// or extra buffer allocation.
    pub fn with_panel_shell(width: u32, height: u32, radius: f32) -> Self {
        let key = (width, height, radius.to_bits());
        let expected_len = (width * height * 4) as usize;
        let opaque_inset =
            (radius.min(width as f32 / 2.).min(height as f32 / 2.).ceil() as u32).saturating_add(1);
        let cached: Option<Arc<[u8]>> = SHELL_CACHE.with(|cache| {
            cache
                .borrow()
                .as_ref()
                .filter(|(cached_key, rgba)| *cached_key == key && rgba.len() == expected_len)
                .map(|(_, rgba)| Arc::from(rgba.as_slice()))
        });
        if let Some(rgba) = cached {
            return Self {
                width,
                height,
                opaque_inset,
                rgba,
            };
        }
        let mut rgba = vec![0u8; expected_len];
        let [w, h] = [width as f32, height as f32];
        let r = radius.min(w / 2.).min(h / 2.);
        let (cx, cy) = (w / 2., h / 2.);
        let (hx, hy) = (w / 2. - r, h / 2. - r);
        let top_fade = r.max(2.);
        let stage_px = [STAGE[0], STAGE[1], STAGE[2], 0xff];
        let row_stride = (width * 4) as usize;
        for y in 0..height {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            let top_t = ((top_fade - (py - 0.5)) / top_fade).clamp(0., 1.);
            let rim = [0, 1, 2].map(|c| {
                f32::from(HAIRLINE[c]) + (f32::from(EDGE_TOP[c]) - f32::from(HAIRLINE[c])) * top_t
            });
            let row = &mut rgba[(y as usize) * row_stride..(y as usize + 1) * row_stride];
            let paint_px = |row: &mut [u8], x: u32| {
                let px = x as f32 + 0.5;
                let qx = (px - cx).abs() - hx;
                let d_outer = qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - r;
                let cov_outer = (0.5 - d_outer).clamp(0., 1.);
                let cov_inner = (0.5 - (d_outer + 1.)).clamp(0., 1.);
                let at = (x * 4) as usize;
                for c in 0..3 {
                    let surface = rim[c] + (f32::from(STAGE[c]) - rim[c]) * cov_inner;
                    row[at + c] = (surface * cov_outer).round() as u8;
                }
                row[at + 3] = (255. * cov_outer).round() as u8;
            };
            // Interior pixels where `d_outer <= -1.5` have `cov_outer == 1` and `cov_inner == 1`
            // (exact opaque `STAGE`). Compute exact SDF only on the rim/corner fringes.
            let interior_x = if qy <= 0. && qy <= r - 1.5 {
                let half_in = w / 2. - 1.5;
                if half_in > 0. {
                    let mut x0 = ((cx - half_in - 0.5).ceil() as i64).clamp(0, width as i64) as u32;
                    let mut x1 = ((cx + half_in - 0.5).floor() as i64 + 1)
                        .clamp(x0 as i64, width as i64) as u32;
                    while x0 < x1 && (((x0 as f32 + 0.5) - cx).abs() - hx) > r - 1.5 {
                        x0 += 1;
                    }
                    while x1 > x0 && ((((x1 - 1) as f32 + 0.5) - cx).abs() - hx) > r - 1.5 {
                        x1 -= 1;
                    }
                    Some((x0, x1))
                } else {
                    None
                }
            } else if qy > 0. && qy <= r - 1.5 {
                let mut x0 = ((cx - hx - 0.5).ceil() as i64).clamp(0, width as i64) as u32;
                let mut x1 =
                    ((cx + hx - 0.5).floor() as i64 + 1).clamp(x0 as i64, width as i64) as u32;
                while x0 < x1 && (((x0 as f32 + 0.5) - cx).abs() - hx) > 0. {
                    x0 += 1;
                }
                while x1 > x0 && ((((x1 - 1) as f32 + 0.5) - cx).abs() - hx) > 0. {
                    x1 -= 1;
                }
                Some((x0, x1))
            } else {
                None
            };
            if let Some((sx0, sx1)) = interior_x {
                for x in 0..sx0 {
                    paint_px(row, x);
                }
                for px in row[(sx0 * 4) as usize..(sx1 * 4) as usize]
                    .as_chunks_mut::<4>()
                    .0
                {
                    *px = stage_px;
                }
                for x in sx1..width {
                    paint_px(row, x);
                }
            } else {
                for x in 0..width {
                    paint_px(row, x);
                }
            }
        }
        SHELL_CACHE.with(|cache| {
            *cache.borrow_mut() = Some((key, rgba.clone()));
        });
        Self {
            width,
            height,
            opaque_inset,
            rgba: Arc::from(rgba),
        }
    }
    #[inline]
    fn pixels_mut(&mut self) -> &mut [u8] {
        // `Canvas` owns the sole `Arc` reference until `render` moves it into `Frame`.
        Arc::get_mut(&mut self.rgba).expect("canvas rgba buffer is uniquely owned")
    }
    #[inline]
    fn row_span_is_opaque(&self, y: u32, x0: u32, x1: u32) -> bool {
        let inset = self.opaque_inset;
        (y >= inset && y + inset < self.height && x0 >= 1 && x1 <= self.width.saturating_sub(1))
            || (x0 >= inset && x1 + inset <= self.width && y >= 1 && y + 1 < self.height)
    }
    pub fn fill(&mut self, [x, y, w, h]: [u32; 4], colour: Rgb) {
        let row_stride = (self.width * 4) as usize;
        let x1 = x + w;
        for row in y..y + h {
            let opaque = self.row_span_is_opaque(row, x, x1);
            let start = row as usize * row_stride;
            let pixels = self.pixels_mut();
            fill_rgb_span(
                &mut pixels[start..start + row_stride],
                x,
                x1,
                colour,
                opaque,
            );
        }
    }
    /// Sets pixel `(x, y)` to opaque `colour` (preserving alpha) without bounds checks.
    #[inline]
    pub fn set_rgb_unchecked(&mut self, x: u32, y: u32, colour: Rgb) {
        let at = ((y * self.width + x) * 4) as usize;
        let pixels = self.pixels_mut();
        pixels[at] = colour[0];
        pixels[at + 1] = colour[1];
        pixels[at + 2] = colour[2];
    }
    /// Mixes `colour` over pixel `(x, y)` by `coverage` (0 to 1).
    #[inline]
    pub fn blend(&mut self, x: i64, y: i64, colour: Rgb, coverage: f32) {
        if coverage <= 0. || x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return;
        }
        let at = ((y as u32 * self.width + x as u32) * 4) as usize;
        let pixels = self.pixels_mut();
        blend_pixel(&mut pixels[at..at + 4], colour, coverage);
    }
    /// Mixes `colour` over in-bounds pixel `(x, y)` by `coverage` in `(0, 1]`.
    #[inline]
    pub fn blend_unchecked(&mut self, x: u32, y: u32, colour: Rgb, coverage: f32) {
        let at = ((y * self.width + x) * 4) as usize;
        let pixels = self.pixels_mut();
        blend_pixel(&mut pixels[at..at + 4], colour, coverage);
    }
    /// Paints the pixels of `bounds` by a signed distance (negative inside)
    /// taken at each pixel's centre: a one-pixel ramp across the edge.
    fn paint(&mut self, bounds: [f32; 4], colour: Rgb, distance: impl Fn(f32, f32) -> f32) {
        let [x0, y0, x1, y1] = bounds;
        let yi0 = (y0.floor() as i64 - 1).max(0) as u32;
        let yi1 = (y1.ceil() as i64 + 1).min(self.height as i64).max(0) as u32;
        let xi0 = (x0.floor() as i64 - 1).max(0) as u32;
        let xi1 = (x1.ceil() as i64 + 1).min(self.width as i64).max(0) as u32;
        for y in yi0..yi1 {
            let py = y as f32 + 0.5;
            for x in xi0..xi1 {
                let d = distance(x as f32 + 0.5, py);
                let cov = 0.5 - d;
                if cov > 0. {
                    self.blend_unchecked(x, y, colour, cov);
                }
            }
        }
    }
    /// A rectangle with corners of `radius`; whole-pixel straight edges stay
    /// crisp.
    pub fn rounded(&mut self, rect: [f32; 4], radius: f32, colour: Rgb) {
        self.rounded_skip(rect, radius, colour, None);
    }
    fn rounded_skip(
        &mut self,
        [x, y, w, h]: [f32; 4],
        radius: f32,
        colour: Rgb,
        skip_inner: Option<[u32; 4]>,
    ) {
        let radius = radius.min(w / 2.).min(h / 2.);
        let (cx, cy) = (x + w / 2., y + h / 2.);
        let (hx, hy) = (w / 2. - radius, h / 2. - radius);
        let yi0 = (y.floor() as i64 - 1).max(0) as u32;
        let yi1 = ((y + h).ceil() as i64 + 1).min(self.height as i64).max(0) as u32;
        let xi0 = (x.floor() as i64 - 1).max(0) as u32;
        let xi1 = ((x + w).ceil() as i64 + 1).min(self.width as i64).max(0) as u32;
        if yi0 >= yi1 || xi0 >= xi1 {
            return;
        }
        let row_stride = (self.width * 4) as usize;
        let half_w_solid = w / 2. - 0.5;
        let solid_limit = radius - 0.5;
        let outer_limit = radius + 0.5;
        // Precompute exact solid horizontal span [sx0, sx1) where `qx <= radius - 0.5`
        // and flat middle span [mx0, mx1) where `qx <= 0.0`.
        let (sx0, sx1) = if half_w_solid >= 0. {
            let mut a =
                ((cx - half_w_solid - 0.5).ceil() as i64).clamp(xi0 as i64, xi1 as i64) as u32;
            let mut b =
                ((cx + half_w_solid - 0.5).floor() as i64 + 1).clamp(a as i64, xi1 as i64) as u32;
            while a < b && (((a as f32 + 0.5) - cx).abs() - hx) > solid_limit {
                a += 1;
            }
            while b > a && ((((b - 1) as f32 + 0.5) - cx).abs() - hx) > solid_limit {
                b -= 1;
            }
            (a, b)
        } else {
            (xi0, xi0)
        };
        let (mx0, mx1) = {
            let mut a = ((cx - hx - 0.5).ceil() as i64).clamp(xi0 as i64, xi1 as i64) as u32;
            let mut b = ((cx + hx - 0.5).floor() as i64 + 1).clamp(a as i64, xi1 as i64) as u32;
            while a < b && (((a as f32 + 0.5) - cx).abs() - hx) > 0. {
                a += 1;
            }
            while b > a && ((((b - 1) as f32 + 0.5) - cx).abs() - hx) > 0. {
                b -= 1;
            }
            (a, b)
        };
        let fill_span_skip =
            |row: &mut [u8], a: u32, b: u32, skip: Option<(u32, u32)>, opaque: bool| {
                if let Some((sk0, sk1)) = skip {
                    fill_rgb_span(row, a, b.min(sk0), colour, opaque);
                    fill_rgb_span(row, a.max(sk1), b, colour, opaque);
                } else {
                    fill_rgb_span(row, a, b, colour, opaque);
                }
            };
        let width = self.width;
        let height = self.height;
        let inset = self.opaque_inset;
        let span_opaque = |y: u32, a: u32, b: u32| -> bool {
            (y >= inset && y + inset < height && a >= 1 && b <= width.saturating_sub(1))
                || (a >= inset && b + inset <= width && y >= 1 && y + 1 < height)
        };
        let pixels = self.pixels_mut();
        for yi in yi0..yi1 {
            let py = yi as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            if qy >= outer_limit {
                continue;
            }
            let row = &mut pixels[yi as usize * row_stride..(yi as usize + 1) * row_stride];
            let row_skip = skip_inner.and_then(|[skx0, sky0, skx1, sky1]| {
                (yi >= sky0 && yi < sky1).then_some((skx0, skx1))
            });
            if qy <= 0. {
                if qy <= solid_limit {
                    fill_span_skip(row, sx0, sx1, row_skip, span_opaque(yi, sx0, sx1));
                    for xi in (xi0..sx0).chain(sx1..xi1) {
                        let qx = ((xi as f32 + 0.5) - cx).abs() - hx;
                        let d = if qx > 0. { qx } else { qx.max(qy) } - radius;
                        let cov = 0.5 - d;
                        if cov > 0. {
                            let at = (xi * 4) as usize;
                            blend_pixel(&mut row[at..at + 4], colour, cov);
                        }
                    }
                } else {
                    for xi in xi0..xi1 {
                        let qx = ((xi as f32 + 0.5) - cx).abs() - hx;
                        let d = if qx > 0. { qx } else { qx.max(qy) } - radius;
                        let cov = 0.5 - d;
                        if cov > 0. {
                            let at = (xi * 4) as usize;
                            blend_pixel(&mut row[at..at + 4], colour, cov);
                        }
                    }
                }
            } else {
                let flat_cov = 0.5 - (qy - radius);
                if flat_cov >= 1. {
                    fill_span_skip(row, mx0, mx1, row_skip, span_opaque(yi, mx0, mx1));
                } else if flat_cov > 0. {
                    for xi in mx0..mx1 {
                        let at = (xi * 4) as usize;
                        blend_pixel(&mut row[at..at + 4], colour, flat_cov);
                    }
                }
                for xi in (xi0..mx0).chain(mx1..xi1) {
                    let qx = ((xi as f32 + 0.5) - cx).abs() - hx;
                    if qx >= outer_limit {
                        continue;
                    }
                    if qx + qy <= solid_limit {
                        let at = (xi * 4) as usize;
                        row[at] = colour[0];
                        row[at + 1] = colour[1];
                        row[at + 2] = colour[2];
                        continue;
                    }
                    let d = qx.hypot(qy) - radius;
                    let cov = 0.5 - d;
                    if cov > 0. {
                        let at = (xi * 4) as usize;
                        blend_pixel(&mut row[at..at + 4], colour, cov);
                    }
                }
            }
        }
    }
    /// A rounded rectangle with a crisp `stroke`-px border around `fill`.
    pub fn rounded_framed(
        &mut self,
        [x, y, w, h]: [f32; 4],
        radius: f32,
        stroke: f32,
        border: Rgb,
        fill: Rgb,
    ) {
        let s = stroke.max(1.);
        let iw = (w - 2. * s).max(1.);
        let ih = (h - 2. * s).max(1.);
        let ix = x + s;
        let iy = y + s;
        let ir = (radius - s).max(0.).min(iw / 2.).min(ih / 2.);
        // Compute the inner fill's guaranteed opaque interior box (`qx <= 0 && qy <= 0 &&
        // d <= -0.5`) so the outer border pass skips pixels that `fill` immediately overwrites.
        let skip = if ir >= 0.5 {
            let icx = ix + iw / 2.;
            let icy = iy + ih / 2.;
            let ihx = iw / 2. - ir;
            let ihy = ih / 2. - ir;
            let mut sx0 = ((icx - ihx - 0.5).ceil() as i64).clamp(0, self.width as i64) as u32;
            let mut sx1 =
                ((icx + ihx - 0.5).floor() as i64 + 1).clamp(sx0 as i64, self.width as i64) as u32;
            let mut sy0 = ((icy - ihy - 0.5).ceil() as i64).clamp(0, self.height as i64) as u32;
            let mut sy1 =
                ((icy + ihy - 0.5).floor() as i64 + 1).clamp(sy0 as i64, self.height as i64) as u32;
            while sx0 < sx1 && (((sx0 as f32 + 0.5) - icx).abs() - ihx) > 0. {
                sx0 += 1;
            }
            while sx1 > sx0 && ((((sx1 - 1) as f32 + 0.5) - icx).abs() - ihx) > 0. {
                sx1 -= 1;
            }
            while sy0 < sy1 && (((sy0 as f32 + 0.5) - icy).abs() - ihy) > 0. {
                sy0 += 1;
            }
            while sy1 > sy0 && ((((sy1 - 1) as f32 + 0.5) - icy).abs() - ihy) > 0. {
                sy1 -= 1;
            }
            (sx0 < sx1 && sy0 < sy1).then_some([sx0, sy0, sx1, sy1])
        } else {
            None
        };
        self.rounded_skip([x, y, w, h], radius, border, skip);
        self.rounded_skip([ix, iy, iw, ih], ir, fill, None);
    }
    /// A soft outer halo strictly outside `rect`, clamped inside the panel's
    /// 1-px outer shell border so it never touches the container hairline.
    pub fn outer_glow(&mut self, [x, y, w, h]: [f32; 4], radius: f32, spread: f32, colour: Rgb) {
        if spread <= 0. {
            return;
        }
        let radius = radius.min(w / 2.).min(h / 2.);
        let (cx, cy) = (x + w / 2., y + h / 2.);
        let (hx, hy) = (w / 2. - radius, h / 2. - radius);
        let x0 = (x - spread).floor().max(1.) as u32;
        let x1 = (x + w + spread).ceil().min((self.width - 1) as f32).max(0.) as u32;
        let y0 = (y - spread).floor().max(1.) as u32;
        let y1 = (y + h + spread)
            .ceil()
            .min((self.height - 1) as f32)
            .max(0.) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let row_stride = (self.width * 4) as usize;
        // Columns strictly inside the rect (`|px - cx| <= w / 2`) have `d <= 0` when `qy <= 0`.
        let mut ix0 = ((cx - w / 2. - 0.5).ceil() as i64).clamp(x0 as i64, x1 as i64) as u32;
        let mut ix1 = ((cx + w / 2. - 0.5).floor() as i64 + 1).clamp(ix0 as i64, x1 as i64) as u32;
        while ix0 < ix1 && (((ix0 as f32 + 0.5) - cx).abs() - hx) > radius {
            ix0 += 1;
        }
        while ix1 > ix0 && ((((ix1 - 1) as f32 + 0.5) - cx).abs() - hx) > radius {
            ix1 -= 1;
        }
        // Flat middle columns (`qx <= 0`) where `qy > 0` has constant `d = qy - radius`.
        let mut mx0 = ((cx - hx - 0.5).ceil() as i64).clamp(x0 as i64, x1 as i64) as u32;
        let mut mx1 = ((cx + hx - 0.5).floor() as i64 + 1).clamp(mx0 as i64, x1 as i64) as u32;
        while mx0 < mx1 && (((mx0 as f32 + 0.5) - cx).abs() - hx) > 0. {
            mx0 += 1;
        }
        while mx1 > mx0 && ((((mx1 - 1) as f32 + 0.5) - cx).abs() - hx) > 0. {
            mx1 -= 1;
        }
        let pixels = self.pixels_mut();
        for py_i in y0..y1 {
            let py = py_i as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            if qy >= radius + spread {
                continue;
            }
            let row = &mut pixels[py_i as usize * row_stride..(py_i as usize + 1) * row_stride];
            if qy <= 0. {
                for px_i in (x0..ix0).chain(ix1..x1) {
                    let qx = ((px_i as f32 + 0.5) - cx).abs() - hx;
                    let d = qx - radius;
                    if d > 0. && d < spread {
                        let falloff = 1. - d / spread;
                        let at = (px_i * 4) as usize;
                        blend_pixel(&mut row[at..at + 4], colour, falloff * falloff * 0.72);
                    }
                }
            } else {
                let flat_d = qy - radius;
                if flat_d > 0. && flat_d < spread {
                    let falloff = 1. - flat_d / spread;
                    let cov = falloff * falloff * 0.72;
                    for px_i in mx0..mx1 {
                        let at = (px_i * 4) as usize;
                        blend_pixel(&mut row[at..at + 4], colour, cov);
                    }
                }
                for px_i in (x0..mx0).chain(mx1..x1) {
                    let qx = ((px_i as f32 + 0.5) - cx).abs() - hx;
                    let d = qx.hypot(qy) - radius;
                    if d > 0. && d < spread {
                        let falloff = 1. - d / spread;
                        let at = (px_i * 4) as usize;
                        blend_pixel(&mut row[at..at + 4], colour, falloff * falloff * 0.72);
                    }
                }
            }
        }
    }
    pub fn circle(&mut self, [cx, cy]: [f32; 2], radius: f32, colour: Rgb) {
        self.rounded(
            [cx - radius, cy - radius, 2. * radius, 2. * radius],
            radius,
            colour,
        );
    }
    /// A line from `a` to `b`, `half` wide on each side, with round caps.
    pub fn capsule(&mut self, a: [f32; 2], b: [f32; 2], half: f32, colour: Rgb) {
        let bounds = [
            a[0].min(b[0]) - half,
            a[1].min(b[1]) - half,
            a[0].max(b[0]) + half,
            a[1].max(b[1]) + half,
        ];
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = (dx * dx + dy * dy).max(f32::EPSILON);
        self.paint(bounds, colour, |px, py| {
            let t = (((px - a[0]) * dx + (py - a[1]) * dy) / length).clamp(0., 1.);
            (px - a[0] - t * dx).hypot(py - a[1] - t * dy) - half
        });
    }
    /// A convex polygon, its coverage from 4x4 samples per pixel.
    pub fn polygon(&mut self, points: &[[f32; 2]], colour: Rgb) {
        let inside = |x: f32, y: f32| {
            let mut sign = 0.;
            for (i, a) in points.iter().enumerate() {
                let b = points[(i + 1) % points.len()];
                let cross = (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
                if cross * sign < 0. {
                    return false;
                }
                if cross != 0. {
                    sign = cross;
                }
            }
            true
        };
        let x0 = points.iter().map(|p| p[0]).fold(f32::MAX, f32::min).floor() as i64;
        let x1 = points.iter().map(|p| p[0]).fold(f32::MIN, f32::max).ceil() as i64;
        let y0 = points.iter().map(|p| p[1]).fold(f32::MAX, f32::min).floor() as i64;
        let y1 = points.iter().map(|p| p[1]).fold(f32::MIN, f32::max).ceil() as i64;
        for y in y0..y1 {
            for x in x0..x1 {
                let hits = (0..16)
                    .filter(|s| {
                        let sx = x as f32 + (f32::from(*s as u8 % 4) + 0.5) / 4.;
                        let sy = y as f32 + (f32::from(*s as u8 / 4) + 0.5) / 4.;
                        inside(sx, sy)
                    })
                    .count();
                self.blend(x, y, colour, hits as f32 / 16.);
            }
        }
    }
}

/// A pill switch ending at `right`, centred on `cy`; `u` is the cell height
/// over 32. Returns its left edge.
pub(super) fn switch(
    canvas: &mut Canvas,
    right: f32,
    cy: f32,
    u: f32,
    on: bool,
    tone: Tone,
) -> f32 {
    let [w, h, knob] = [38., 20., 7.].map(|v| v * u);
    let (rim, track, dot) = match (tone, on) {
        (Tone::Normal, false) => (Some(EDGE_TOP), TRACK, INK_2),
        (Tone::Normal, true) => (None, OK, STAGE),
        (Tone::Focused, false) => (Some(FOCUS_RIM), FOCUS_TROUGH, FOCUS_INK),
        (Tone::Focused, true) => (None, FOCUS_INK, FOCUS),
        (Tone::Locked, false) => (Some(HAIRLINE), SURFACE_SUB, MUTED),
        (Tone::Locked, true) => (Some(HAIRLINE), TRACK, MUTED),
    };
    let left = right - w;
    let rect = [left, cy - h / 2., w, h];
    match rim {
        Some(border) => canvas.rounded_framed(rect, h / 2., 1., border, track),
        None => canvas.rounded(rect, h / 2., track),
    }
    let inset = h / 2.;
    let x = if on { right - inset } else { left + inset };
    canvas.circle([x, cy], knob, dot);
    left
}

/// An inline slider over `[x, x + w)`, centred on `cy`, its knob at
/// `fraction` (0 to 1) of the travel.
pub(super) fn slider(
    canvas: &mut Canvas,
    [x, w]: [f32; 2],
    cy: f32,
    u: f32,
    fraction: f32,
    tone: Tone,
) {
    let [rail, knob] = [6., 7.5].map(|v| v * u);
    let (track, fill, halo, dot) = match tone {
        Tone::Normal => (TRACK, INK_2, Some(STAGE), INK),
        Tone::Focused => (FOCUS_TROUGH, FOCUS_INK, Some(FOCUS_TROUGH), FOCUS_INK),
        Tone::Locked => (SURFACE_SUB, HAIRLINE, None, MUTED),
    };
    canvas.rounded([x, cy - rail / 2., w, rail], rail / 2., track);
    let at = x + knob + (w - 2. * knob) * fraction.clamp(0., 1.);
    canvas.rounded([x, cy - rail / 2., at - x, rail], rail / 2., fill);
    if let Some(halo_colour) = halo {
        canvas.circle([at, cy], knob + (1.25 * u).max(1.), halo_colour);
    }
    canvas.circle([at, cy], knob, dot);
}

/// A small chevron centred on (`cx`, `cy`), pointing right or left.
pub(super) fn chevron(canvas: &mut Canvas, [cx, cy]: [f32; 2], u: f32, right: bool, colour: Rgb) {
    let [half_w, half_h] = [3.5, 5.5].map(|v| v * u);
    let stroke = (1.35 * u).max(0.8);
    let (tip, tail) = if right {
        (cx + half_w, cx - half_w)
    } else {
        (cx - half_w, cx + half_w)
    };
    canvas.capsule([tail, cy - half_h], [tip, cy], stroke, colour);
    canvas.capsule([tail, cy + half_h], [tip, cy], stroke, colour);
}

/// The Rubylight badge: a ruby rounded square of `size` at (`x`, `y`) with
/// a crisp geometric white `"R"` mark and a subtle top rim highlight.
pub(super) fn badge(canvas: &mut Canvas, [x, y]: [f32; 2], size: f32) {
    canvas.rounded_framed([x, y, size, size], size * 0.25, 1., FOCUS_RIM, BRAND);
    // Keep only the subtle specular catch on the upper rim; soften lower sides back to BRAND.
    canvas.rounded([x, y + 1., size, (size - 1.).max(1.)], size * 0.25, BRAND);
    let at = |fx: f32, fy: f32| [x + fx * size, y + fy * size];
    // Upper bowl and left vertical stem of the geometric "R".
    canvas.rounded(
        [x + 0.27 * size, y + 0.21 * size, 0.47 * size, 0.37 * size],
        0.185 * size,
        FOCUS_INK,
    );
    canvas.rounded(
        [x + 0.27 * size, y + 0.21 * size, 0.15 * size, 0.58 * size],
        0.02 * size,
        FOCUS_INK,
    );
    // Open counter inside the bowl.
    canvas.rounded(
        [x + 0.42 * size, y + 0.33 * size, 0.18 * size, 0.13 * size],
        0.065 * size,
        BRAND,
    );
    canvas.rounded(
        [x + 0.42 * size, y + 0.33 * size, 0.10 * size, 0.13 * size],
        0.01 * size,
        BRAND,
    );
    // Diagonal right leg sitting flush on the baseline.
    canvas.polygon(
        &[
            at(0.46, 0.52),
            at(0.61, 0.52),
            at(0.76, 0.79),
            at(0.60, 0.79),
        ],
        FOCUS_INK,
    );
}

/// A rounded footer keycap pill (`EDGE_TOP` 1-px border around `CARD`).
pub(super) fn keycap(canvas: &mut Canvas, [x, y, w, h]: [f32; 4], u: f32) {
    let radius = (6. * u).max(3.);
    canvas.rounded_framed([x, y, w, h], radius, 1., EDGE_TOP, CARD);
}

/// The active card's soft outer ruby halo.
pub(super) fn focus_halo(canvas: &mut Canvas, rect: [f32; 4], radius: f32, u: f32) {
    canvas.outer_glow(rect, radius, (2.5 * u).max(1.5), FOCUS_GLOW);
}

/// The pointer drawn where the relative mouse sits over the open menu:
/// a white diamond with a ruby core, readable on the obsidian shell.
pub(super) fn cursor(canvas: &mut Canvas, [cx, cy]: [f32; 2], s: f32) {
    let diamond = |half: f32| {
        [
            [cx, cy - half],
            [cx + half, cy],
            [cx, cy + half],
            [cx - half, cy],
        ]
    };
    canvas.polygon(&diamond(s), FOCUS_INK);
    canvas.polygon(&diamond(s * 0.55), BRAND);
}

/// The colour of a label and of a value on a row of `tone`.
pub(super) fn inks(tone: Tone) -> (Rgb, Rgb) {
    match tone {
        Tone::Normal => (INK, INK_2),
        Tone::Focused => (FOCUS_INK, FOCUS_INK),
        Tone::Locked => (MUTED, MUTED),
    }
}
