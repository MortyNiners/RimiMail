//! A glass material for GTK 4, drawn on the CPU so that it looks the same with every GSK renderer
//! (CSS `backdrop-filter` works with Cairo too, but costs 20-30 ms per frame and cannot bend the image).
//!
//! There is one `Material`; everything made of glass draws itself with it and only picks its `Optics`:
//! - `Glass`: a piece of glass around any widget. Inside a `GlassHost` it floats and bends what is under it;
//!   anywhere else it lies on a flat surface, where there is nothing to bend.
//! - `GlassButton`: a button that is a piece of glass by itself.
//! - `motion::Menu`: a menu bends the window behind it (see `behind`).
//!
//! `GlassHost` holds one content widget and any number of floating `Glass` panels. When the content
//! or a panel redraws, the host rasterises only the part of the content under each panel at low
//! resolution, blurs and tints it, and bends it near the rim with a precomputed lens table.
//! Nothing runs while nothing changes. The sliding bubble (`bubble.rs`) uses the same `bend` and `edge`.

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{cairo, gdk, glib, graphene, gsk};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::motion::{Fade, Menu};

/// How far a ray falling straight on the curved rim strays, for glass of thickness 1. `u`: 0 where the curve
/// starts, 1 at the edge. Snell's law with an index of 1.5: almost nothing at first, very much at the edge.
/// That is why the rim shows, squeezed and mirrored, what lies towards the middle of the glass.
pub fn bend(u: f32) -> f32 {
    // The profile of a squircle, as Apple does it: the curve starts unnoticed, so lines do not break there.
    let u = u.clamp(0.0, 0.999);
    let fall = (u * u * u / (1.0 - u * u * u * u).powf(0.75)).atan();
    (fall - (fall.sin() / 1.5).asin()).tan()
}

/// The light and the shade of the material at depth `d` under its edge, for things that bend by themselves.
pub fn edge(dark: bool, (nx, ny): (f32, f32), d: f32) -> (f32, f32) {
    if dark { &DARK } else { &LIGHT }.edge(rim_light(nx, ny), d)
}

/// The colour of a capsule that lies on the page, and the strength of its light line (0..=1).
pub fn capsule_on_page(dark: bool) -> ([f32; 3], f32) {
    let (tone, page) = if dark { (&DARK, 0.0) } else { (&LIGHT, 255.0) };
    (std::array::from_fn(|k| tone.through(k, page, tone.alpha + Optics::CAPSULE.calm) / 255.0), tone.light)
}

/// How much light the edge catches where its outward normal is `(nx, ny)`: it comes from the top left
/// and leaves the glass at the bottom right.
fn rim_light(nx: f32, ny: f32) -> f32 {
    let facing = -nx * 0.6 - ny * 0.8;
    if facing > 0.0 { facing.powf(1.8) } else { 0.72 * (-facing).powf(2.4) }
}

/// Shape and optics of one panel, in logical pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Optics {
    /// Corner radius; larger than half the height gives a capsule.
    pub radius: f32,
    /// Width of the curved rim that bends light.
    pub bezel: f32,
    /// Thickness of the glass. The outermost pixel looks 1.1 times as far inward, so the rim shows the
    /// middle of the panel, squeezed and mirrored (see `bend`).
    pub depth: f32,
    /// Standard deviation of the blur, the same from edge to edge.
    pub blur: f32,
    /// Backdrop resolution, in samples per logical pixel.
    pub detail: f32,
    /// Added to the theme's tint opacity (more = calmer, more legible).
    pub calm: f32,
    /// Size of the drop shadow.
    pub lift: f32,
}

impl Optics {
    /// Floating toolbars, buttons, search fields.
    pub const CAPSULE: Self = Self { radius: 999.0, bezel: 11.0, depth: 24.0, blur: 1.4, detail: 1.5, calm: -0.04, lift: 18.0 };
    /// Inset sidebars and other large panels.
    pub const PANEL: Self = Self { radius: 18.0, bezel: 15.0, depth: 44.0, blur: 3.0, detail: 0.5, calm: 0.10, lift: 28.0 };
    /// A small panel that opens over the text: like `PANEL`, but clearer, so that the letters under it bend at its rim.
    pub const SHEET: Self = Self { blur: 1.4, detail: 1.0, calm: 0.06, ..Self::PANEL };
    /// Menus: calmer, for small and coloured text. Their shadow is in the stylesheet: GTK makes room for it from there.
    pub const MENU: Self = Self { radius: 16.0, blur: 3.0, detail: 0.5, calm: 0.16, lift: 0.0, ..Self::PANEL };
    /// A button in the page: a capsule without a shadow.
    pub const BUTTON: Self = Self { lift: 0.0, ..Self::CAPSULE };
    /// A large button, with an icon above its name.
    pub const TILE: Self = Self { radius: 16.0, ..Self::BUTTON };
    /// What is dragged under the pointer, over any window: almost solid, as nothing can blur what is there.
    pub const DRAGGED: Self = Self { calm: 0.32, ..Self::CAPSULE };
}

/// The colour of the glass itself.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Dye {
    #[default]
    Clear,
    /// The main action of a window: the accent colour, top and bottom; white text keeps 4.5:1 on both.
    Accent,
    /// Only the edge, over a colour that the stylesheet gives: switches, choices, tinted buttons.
    Bare,
}

impl Dye {
    const ACCENT: [[f32; 3]; 2] = [[27.0, 112.0, 224.0], [0.0, 91.0, 205.0]];

    /// What lies over the glass of a button under the pointer, or pressed.
    fn wash(self, dark: bool, pressed: bool) -> gdk::RGBA {
        let (tone, alpha) = match (self, dark, pressed) {
            (Self::Accent, _, false) => (0.0, 0.10),
            (Self::Accent, _, true) => (0.0, 0.22),
            (_, false, false) => (0.0, 0.06),
            (_, false, true) => (0.0, 0.12),
            (_, true, false) => (1.0, 0.09),
            (_, true, true) => (1.0, 0.16),
        };
        gdk::RGBA::new(tone, tone, tone, alpha)
    }
}

/// Colours of the material, the same in the middle and at the rim: glass that is clear at the edge and
/// frosted inside looks like two things glued together. The tint opacity is the legibility guarantee: over
/// any backdrop, #1b1b1e text keeps at least 4.5:1 in light and #f2f2f5 text at least 4.5:1 in dark on
/// `PANEL` and `SHEET`. Capsules carry icons, which need 3:1.
struct Tone { dark: bool, base: u32, tint: [f32; 3], alpha: f32, saturation: f32, light: f32, glow: f32, shade: f32, shadow: f32, hairline: f32 }

const LIGHT: Tone = Tone { dark: false, base: 0xffffffff, tint: [252.0, 252.0, 254.0], alpha: 0.60, saturation: 1.7, light: 0.95, glow: 0.30, shade: 0.10, shadow: 0.13, hairline: 0.13 };
const DARK: Tone = Tone { dark: true, base: 0xff000000, tint: [30.0, 30.0, 34.0], alpha: 0.66, saturation: 1.6, light: 0.62, glow: 0.16, shade: 0.22, shadow: 0.42, hairline: 0.55 };

impl Tone {
    /// How far the glass favours what stands out from the page: 1 would treat all brightness alike.
    const CLEAR: f32 = 1.7;

    /// The light and the shade at depth `d` under the edge, where the edge catches `spec` of the light.
    fn edge(&self, spec: f32, d: f32) -> (f32, f32) {
        let line = (1.0 - (d - 0.6).abs() / 0.9).clamp(0.0, 1.0);
        let light = self.light * line * (0.16 + 0.84 * spec) + self.glow * spec * (-d.max(0.0) / 3.0).exp();
        (light, self.shade * (1.0 - spec) * (-d.max(0.0) / 4.5).exp())
    }

    /// One channel (0..=255) seen through the glass. The curve is steep near the colour of the page and flat at the
    /// other end: faint, blurred letters stay visible, while a white picture never gets brighter than text can bear.
    fn through(&self, channel: usize, value: f32, alpha: f32) -> f32 {
        let (tint, v) = (self.tint[channel] * alpha, value.clamp(0.0, 255.0) / 255.0);
        let far = tint + 255.0 * (1.0 - alpha);
        if self.dark {
            let near = tint * 0.6; // over black the glass itself is nearly black
            near + (far - near) * (1.0 - (1.0 - v).powf(Self::CLEAR))
        } else {
            tint + (far - tint) * v.powf(Self::CLEAR)
        }
    }
}

// ---------------------------------------------------------------- pixels

/// Opaque image, one 0xAARRGGBB per pixel.
struct Image { w: usize, h: usize, px: Vec<u32> }

#[inline(always)]
fn lerp(a: u32, b: u32, t: u32) -> u32 {
    // t in 0..=256, two channels at a time, rounded: a darker rim would show next to the middle
    let rb = (((a & 0xff00ff) * (256 - t) + (b & 0xff00ff) * t + 0x800080) >> 8) & 0xff00ff;
    let ag = ((a >> 8 & 0xff00ff) * (256 - t) + (b >> 8 & 0xff00ff) * t + 0x800080) & 0xff00ff00;
    rb | ag
}

impl Image {
    /// Bilinear sample at 24.8 fixed-point coordinates of pixel centres.
    #[inline(always)]
    fn at(&self, x: i32, y: i32) -> u32 {
        let x = x.clamp(0, (self.w as i32 - 1) << 8);
        let y = y.clamp(0, (self.h as i32 - 1) << 8);
        let (ix, iy) = ((x >> 8) as usize, (y >> 8) as usize);
        let right = (ix + 1).min(self.w - 1);
        let top = iy * self.w;
        let below = (iy + 1).min(self.h - 1) * self.w;
        let (tx, ty) = ((x & 255) as u32, (y & 255) as u32);
        lerp(lerp(self.px[top + ix], self.px[top + right], tx), lerp(self.px[below + ix], self.px[below + right], tx), ty)
    }

    /// Running-sum box blur; three passes are close to a Gaussian. Cost does not depend on `r`.
    fn blur(&mut self, r: usize, passes: usize) {
        let mut out = vec![0u32; self.px.len()];
        for _ in 0..passes {
            // Writes transposed, so two calls restore the orientation.
            box_transposed(&self.px, &mut out, self.w, self.h, r);
            box_transposed(&out, &mut self.px, self.h, self.w, r);
        }
    }

    fn tone(&mut self, tone: &Tone, alpha: f32) {
        let table: [[u8; 256]; 3] = std::array::from_fn(|k| std::array::from_fn(|v| (tone.through(k, v as f32, alpha) + 0.5) as u8));
        let f = |v: f32| (v * 65536.0) as i32;
        let (s, g) = (f(tone.saturation), f(1.0 - tone.saturation));
        for p in &mut self.px {
            let c = [(*p >> 16 & 255) as i32, (*p >> 8 & 255) as i32, (*p & 255) as i32];
            let gray = ((c[0] * 54 + c[1] * 183 + c[2] * 19) >> 8) * g + 32768;
            let v = |i: usize| table[i][((c[i] * s + gray) >> 16).clamp(0, 255) as usize] as u32;
            *p = 0xff000000 | v(0) << 16 | v(1) << 8 | v(2);
        }
    }

    fn hash(&self) -> u64 {
        self.px.iter().fold(self.w as u64, |h, p| (h.rotate_left(5) ^ *p as u64).wrapping_mul(0x517c_c1b7_2722_0a95))
    }

    fn texture(self) -> gdk::Texture {
        let (w, h) = (self.w, self.h);
        /// The pixels as bytes, without copying a megabyte at every frame.
        struct Bytes(Vec<u32>);
        impl AsRef<[u8]> for Bytes {
            fn as_ref(&self) -> &[u8] {
                // SAFETY: any u32 is four valid bytes, and the vector lives as long as the slice.
                unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 4) }
            }
        }
        let format = if cfg!(target_endian = "little") { gdk::MemoryFormat::B8g8r8a8Premultiplied } else { gdk::MemoryFormat::A8r8g8b8Premultiplied };
        gdk::MemoryTexture::new(w as i32, h as i32, format, &glib::Bytes::from_owned(Bytes(self.px)), w * 4).upcast()
    }
}

fn box_transposed(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    let scale = (1u32 << 16) / (2 * r as u32 + 1);
    let split = |p: u32| [p >> 16 & 255, p >> 8 & 255, p & 255];
    for (y, row) in src.chunks_exact(w).enumerate() {
        let mut sum = [0u32; 3];
        let edge = |i: isize| split(row[i.clamp(0, w as isize - 1) as usize]);
        for i in -(r as isize)..=r as isize {
            let c = edge(i);
            for k in 0..3 { sum[k] += c[k]; }
        }
        for x in 0..w {
            let v = |k: usize| (sum[k] * scale + 32768) >> 16;
            dst[x * h + y] = 0xff000000 | v(0) << 16 | v(1) << 8 | v(2);
            let (add, sub) = (edge((x + r + 1) as isize), edge(x as isize - r as isize));
            for k in 0..3 { sum[k] = sum[k] + add[k] - sub[k]; }
        }
    }
}

// ---------------------------------------------------------------- a smooth backdrop

/// Large soft colours given as a small grid stretched over `width` × `height` pixels from the
/// host's corner. Glass above it needs no picture of the window, and nothing is lost to 8 bits
/// before the last step.
#[derive(Clone)]
pub struct Field { pub stamp: u64, pub columns: usize, pub width: f32, pub height: f32, pub colors: Rc<Vec<[f32; 3]>> }

impl Field {
    /// The part at (`x`, `y`) as `w` × `h` pixels of `scale` per logical pixel. With `grain` the last
    /// bit is dithered, so slow gradients show no bands.
    pub fn picture(&self, x: f32, y: f32, scale: f32, (w, h): (usize, usize), grain: bool) -> Vec<u32> {
        let (columns, rows) = (self.columns, self.colors.len() / self.columns);
        let cell = |at: f32, size: f32, cells: usize| {
            let at = (at / size).clamp(0.0, 1.0) * (cells - 1) as f32;
            let i = (at as usize).min(cells - 2);
            (i, at - i as f32)
        };
        // First every grid row is stretched sideways, then whole lines are mixed: loops the
        // compiler turns into vector instructions.
        let across: Vec<(usize, f32)> = (0..w).map(|i| cell(x + (i as f32 + 0.5) / scale, self.width, columns)).collect();
        let mut wide = vec![0f32; rows * 3 * w];
        for (row, lines) in self.colors.chunks_exact(columns).zip(wide.chunks_exact_mut(3 * w)) {
            for (k, line) in lines.chunks_exact_mut(w).enumerate() {
                for (out, &(i, t)) in line.iter_mut().zip(&across) { *out = row[i][k] + (row[i + 1][k] - row[i][k]) * t; }
            }
        }
        let noise: Vec<Vec<f32>> = if grain {
            grain_table().as_chunks::<64>().0.iter().map(|row| row.iter().copied().cycle().take(w).collect()).collect()
        } else { vec![vec![0.5; w]] };
        let mut out = vec![0u32; w * h];
        for (j, line) in out.chunks_exact_mut(w).enumerate() {
            let (row, t) = cell(y + (j as f32 + 0.5) / scale, self.height, rows);
            let part = |row: usize, k: usize| &wide[(row * 3 + k) * w..][..w];
            let ([ar, ag, ab], [br, bg, bb]) = ([part(row, 0), part(row, 1), part(row, 2)], [part(row + 1, 0), part(row + 1, 1), part(row + 1, 2)]);
            let n = &noise[j % noise.len()][..w];
            for (i, out) in line.iter_mut().enumerate() {
                // Never past 255: colours stay below 255 and the grain below 1.
                let v = |a: f32, b: f32| (a + (b - a) * t + n[i]) as i32 as u32;
                *out = 0xff000000 | v(ar[i], br[i]) << 16 | v(ag[i], bg[i]) << 8 | v(ab[i], bb[i]);
            }
        }
        out
    }

    /// `place` of the field on the device grid. A graphics card gets every second pixel and doubles it: a quarter
    /// of the work, and nobody sees that the grain, one step out of 255, is two pixels wide. Cairo would need
    /// longer to stretch than to copy.
    pub fn cover(&self, (x, y): (f32, f32), place: graphene::Rect, scale: f32, card: bool) -> (gdk::Texture, graphene::Rect) {
        let step = if card { 2 } else { 1 };
        let size = |v: f32| ((v * scale).round() as usize).div_ceil(step);
        let (w, h) = (size(place.width()), size(place.height()));
        let own = scale / step as f32;
        let area = graphene::Rect::new(place.x(), place.y(), w as f32 / own, h as f32 / own);
        (Self::texture(self.picture(x, y, own, (w, h), true), w, h), area)
    }

    fn texture(pixels: Vec<u32>, w: usize, h: usize) -> gdk::Texture { Image { w, h, px: pixels }.texture() }

    /// What text on a large panel has behind it.
    #[cfg(test)]
    pub fn under_text(&self, dark: bool) -> Vec<[f32; 3]> {
        let tone = if dark { &DARK } else { &LIGHT };
        self.toned(tone, tone.alpha + Optics::PANEL.calm).colors.to_vec()
    }

    /// The same colours seen through the flat middle of a panel.
    fn toned(&self, tone: &Tone, alpha: f32) -> Field {
        let through = |c: &[f32; 3]| {
            let gray = (c[0] * 54.0 + c[1] * 183.0 + c[2] * 19.0) / 256.0;
            std::array::from_fn(|i| tone.through(i, gray + (c[i] - gray) * tone.saturation, alpha).min(254.99))
        };
        Field { colors: Rc::new(self.colors.iter().map(through).collect()), ..self.clone() }
    }
}

/// Fixed thresholds for dithering: the grain stays still while the colours move.
fn grain_table() -> Rc<Vec<f32>> {
    thread_local! { static TABLE: Rc<Vec<f32>> = Rc::new((0..64 * 64).map(|i| {
        let (x, y) = ((i % 64) as f32, (i / 64) as f32);
        (52.982_918 * (0.067_110_56 * x + 0.005_837_15 * y).fract()).fract() * 0.999
    }).collect()); }
    TABLE.with(Rc::clone)
}

// ---------------------------------------------------------------- lens

/// From this shift on (1/256 of a backdrop sample) the rim squeezes the image visibly.
const FAR: i32 = 5 * 256;

/// What happens at one device pixel of the rim.
#[derive(Clone, Copy)]
struct Bend { dx: i16, dy: i16, light: u16, shade: u16, cover: u16 }

/// Lens table for one shape. Straight edges repeat, so it only stores the four corners plus one
/// row and column between them: its size depends on the radius, not on the panel.
struct Lens { key: (i32, i32, u32, bool), optics: Optics, shadow: Option<Layer>, w: i32, h: i32, edge: i32, side: i32, nx: i32, bends: Vec<Bend> }

impl Lens {
    fn new(w: i32, h: i32, scale: f32, dark: bool, o: Optics) -> Self {
        let tone = if dark { &DARK } else { &LIGHT };
        let (lw, lh) = (w as f32 / scale, h as f32 / scale);
        let radius = o.radius.min(lw / 2.0).min(lh / 2.0);
        let bezel = o.bezel.min(lw / 2.0).min(lh / 2.0);
        let edge = (radius.max(bezel) * scale).ceil() as i32 + 1;
        let side = (bezel * scale).ceil() as i32 + 1;
        let cells = |n: i32| if n > 2 * edge + 1 { 2 * edge + 1 } else { n };
        let place = |i: i32, n: i32| if cells(n) == n || i < edge { i } else if i == edge { n / 2 } else { n - (2 * edge + 1) + i };
        let (nx, ny) = (cells(w), cells(h));
        let samples = o.detail * 256.0;
        let mut bends = Vec::with_capacity((nx * ny) as usize);
        for j in 0..ny {
            for i in 0..nx {
                let x = (place(i, w) as f32 + 0.5) / scale - lw / 2.0;
                let y = (place(j, h) as f32 + 0.5) / scale - lh / 2.0;
                // Signed distance to the rounded rectangle and its outward normal.
                let (qx, qy) = (x.abs() - (lw / 2.0 - radius), y.abs() - (lh / 2.0 - radius));
                let (nx, ny, d) = if qx > 0.0 && qy > 0.0 {
                    let len = qx.hypot(qy).max(1e-3);
                    (qx / len, qy / len, radius - len)
                } else if qx > qy { (1.0, 0.0, radius - qx) } else { (0.0, 1.0, radius - qy) };
                let (nx, ny) = (nx * x.signum(), ny * y.signum());
                // Flat inside, ever steeper towards the edge.
                let u = (1.0 - d / bezel).clamp(0.0, 1.0);
                let push = o.depth * bend(u);
                let spec = rim_light(nx, ny);
                let (light, shade) = tone.edge(spec, d);
                let fixed = |v: f32| (v.clamp(0.0, 1.0) * 256.0) as u16;
                bends.push(Bend {
                    dx: (-nx * push * samples) as i16,
                    dy: (-ny * push * samples) as i16,
                    light: fixed(light), shade: fixed(shade),
                    cover: fixed(d * scale + 0.5),
                });
            }
        }
        Self { key: (w, h, scale.to_bits(), dark), optics: o, shadow: (o.lift > 0.0).then(|| shadow(lw, lh, radius, o.lift, tone.shadow)), w, h, edge, side, nx, bends }
    }

    fn cell(&self, i: i32, n: i32) -> i32 {
        let cells = 2 * self.edge + 1;
        if n <= cells || i < self.edge { i } else if i >= n - self.edge { i - (n - cells) } else { self.edge }
    }

    /// Device rectangles that need per-pixel work; everything else is the flat middle.
    fn tiles(&self) -> Vec<(i32, i32, i32, i32)> {
        let (w, h, e, s) = (self.w, self.h, self.edge, self.side);
        if h <= 2 * e + 8 || w <= 2 * e + 8 { return vec![(0, 0, w, h)]; }
        // The sides go first and reach one pixel under the ends, so no seam shows at fractional scales.
        vec![(0, e - 1, s, h - 2 * e + 2), (w - s, e - 1, s, h - 2 * e + 2), (0, 0, w, e), (0, h - e, w, e)]
    }
}

/// The soft drop shadow at a quarter of the resolution. Cairo needs about 2 ms per frame for the same
/// CSS shadow; this is computed once per size and theme.
fn shadow(w: f32, h: f32, radius: f32, lift: f32, strength: f32) -> Layer {
    const STEP: f32 = 4.0;
    let (sw, sh) = (((w + 2.0 * lift) / STEP).ceil() as usize + 1, ((h + 2.0 * lift) / STEP).ceil() as usize + 1);
    let mut px = Vec::with_capacity(sw * sh);
    for j in 0..sh {
        for i in 0..sw {
            let x = (i as f32 + 0.5) * STEP - lift - w / 2.0;
            let y = (j as f32 + 0.5) * STEP - lift - h / 2.0 - lift / 4.0; // falls downwards
            let (qx, qy) = (x.abs() - (w / 2.0 - radius), y.abs() - (h / 2.0 - radius));
            let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let a = smooth((0.5 - outside / (1.5 * lift)).clamp(0.0, 1.0));
            px.push(((a * strength * 255.0) as u32) << 24);
        }
    }
    let area = graphene::Rect::new(-lift, -lift, sw as f32 * STEP, sh as f32 * STEP);
    Layer { texture: Image { w: sw, h: sh, px }.texture(), area }
}

fn smooth(t: f32) -> f32 { t * t * (3.0 - 2.0 * t) }

// ---------------------------------------------------------------- on a flat surface

type FlatKey = (i32, i32, u32, bool, Optics, Dye);

thread_local! {
    /// Buttons of the same size share one picture; the most recent ones are kept.
    static FLAT: RefCell<Vec<(FlatKey, gdk::Texture)>> = const { RefCell::new(Vec::new()) };
}

/// The same material over one flat colour. There is nothing to blur or bend, so the glass is see-through instead of
/// carrying a copy of what is under it, and it fits a page, a dialog or a coloured band alike.
fn flat(w: i32, h: i32, scale: f32, dark: bool, o: Optics, dye: Dye) -> gdk::Texture {
    const KEPT: usize = 48;
    let key = (w, h, scale.to_bits(), dark, o, dye);
    let known = FLAT.with_borrow_mut(|kept| {
        let at = kept.iter().position(|(k, _)| *k == key)?;
        kept[at..].rotate_left(1);
        kept.last().map(|(_, texture)| texture.clone())
    });
    known.unwrap_or_else(|| {
        let texture = flat_image(w, h, scale, dark, o, dye).texture();
        FLAT.with_borrow_mut(|kept| {
            if kept.len() >= KEPT { kept.remove(0); }
            kept.push((key, texture.clone()));
        });
        texture
    })
}

fn flat_image(w: i32, h: i32, scale: f32, dark: bool, o: Optics, dye: Dye) -> Image {
    let tone = if dark { &DARK } else { &LIGHT };
    let lens = Lens::new(w, h, scale, dark, o);
    let pack = |a: f32, c: [f32; 3]| c.iter().fold((a * 255.0 + 0.5) as u32, |p, v| p << 8 | (v + 0.5) as u32);
    let mut px = Vec::with_capacity((w * h) as usize);
    for j in 0..h {
        let first = (lens.cell(j, h) * lens.nx) as usize;
        let own = match dye {
            Dye::Clear => {
                // Over the colour of the page this is exactly `Tone::through`.
                let alpha = (tone.alpha + o.calm).min(1.0);
                pack(alpha, std::array::from_fn(|k| tone.tint[k] * alpha * if dark { 0.6 } else { 1.0 }))
            }
            Dye::Accent => {
                let t = (j as f32 + 0.5) / h as f32;
                pack(1.0, std::array::from_fn(|k| Dye::ACCENT[0][k] + (Dye::ACCENT[1][k] - Dye::ACCENT[0][k]) * t))
            }
            Dye::Bare => 0,
        };
        px.extend((0..w).map(|i| {
            let b = lens.bends[first + lens.cell(i, w) as usize];
            let mut c = own;
            if b.shade > 0 { c = lerp(c, 0xff000000, b.shade as u32); }
            if b.light > 0 { c = lerp(c, 0xffffffff, b.light as u32); }
            lerp(0, c, b.cover as u32)
        }));
    }
    Image { w: w as usize, h: h as usize, px }
}

// ---------------------------------------------------------------- one panel

struct Layer { texture: gdk::Texture, area: graphene::Rect }

/// Is the window drawn by a graphics card? Broadway (GTK in a browser) is not, and it stops with an
/// error when one drawing appears twice in a frame.
pub fn on_card(widget: &impl IsA<gtk::Widget>) -> bool {
    let kind = widget.native().and_then(|n| n.renderer()).map(|r| r.type_().name());
    !matches!(kind, Some("GskCairoRenderer" | "GskBroadwayRenderer"))
}

/// Pixels made for the screen stay sharp, also when each one covers four.
pub fn append_sharp(snapshot: &gtk::Snapshot, texture: &gdk::Texture, area: &graphene::Rect) {
    snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Nearest, area);
}

#[derive(Default)]
struct Cache {
    lens: Option<Lens>,
    node: Option<gsk::RenderNode>,
    place: Option<graphene::Rect>,
    /// The field's stamp when the middle and the rim were last made.
    stamps: (u64, u64),
    hash: u64,
    middle: Option<(Layer, graphene::Rect)>,
    /// The middle comes straight from the field, pixel for pixel.
    sharp: bool,
    /// See `on_card`.
    card: bool,
    rim: Vec<Layer>,
}

impl Cache {
    /// Brings the textures up to date; returns quickly when the backdrop did not change.
    fn update(&mut self, node: &gsk::RenderNode, place: graphene::Rect, scale: f32, dark: bool, o: Optics, field: Option<&Field>) {
        let tone = if dark { &DARK } else { &LIGHT };
        let (w, h) = ((place.width() * scale).round() as i32, (place.height() * scale).round() as i32);
        let fresh = self.lens.as_ref().is_some_and(|l| l.key == (w, h, scale.to_bits(), dark) && l.optics == o);
        if !fresh {
            self.lens = Some(Lens::new(w, h, scale, dark, o));
            self.hash = 0;
        } else if self.place == Some(place) {
            match field {
                // Under the tint one step of the field is far less than one shade, so the middle
                // follows every second step and the rim every fourth.
                Some(field) if self.node.is_none() => {
                    if field.stamp - self.stamps.0 < 2 { return; }
                    if field.stamp - self.stamps.1 < 4 { return self.fill_middle(field, place, scale, tone, o); }
                }
                None if self.node.as_ref().is_some_and(|n| same(n, node, &place)) => return,
                _ => {}
            }
        }
        // With a field the window's own drawing is not looked at, so it is not kept alive either.
        self.node = field.is_none().then(|| node.clone());
        self.stamps = field.map_or((0, 0), |f| (f.stamp, f.stamp));
        self.place = Some(place);
        let lens = self.lens.as_ref().unwrap();

        // 1. The content under the panel, small. The lens only looks inward, so the margin is for the blur.
        let margin = (o.blur * 1.5).ceil();
        let (sw, sh) = (((place.width() + 2.0 * margin) * o.detail).ceil() as i32, ((place.height() + 2.0 * margin) * o.detail).ceil() as i32);
        let (left, top) = (place.x() - margin, place.y() - margin);
        let sharp = match field {
            Some(field) => Image { w: sw as usize, h: sh as usize, px: field.picture(left, top, o.detail, (sw as usize, sh as usize), false) },
            None => match rasterise(node, left, top, o.detail, sw, sh, tone.base) { Some(image) => image, None => return },
        };
        let hash = sharp.hash();
        if hash == self.hash { return; }
        self.hash = hash;

        // 2. One material for the whole panel: blur, tint. Only the shape of the rim differs.
        let mut soft = sharp;
        // A field is already softer than any blur.
        if field.is_none() { soft.blur(((o.blur * o.detail - 0.5).round() as usize).max(1), 3); }
        soft.tone(tone, (tone.alpha + o.calm).min(1.0));

        // 3. The rim, one device pixel at a time.
        let step = o.detail / scale * 256.0;
        let start = margin * o.detail * 256.0 + step / 2.0 - 128.0;
        self.rim = lens.tiles().into_iter().map(|(x0, y0, tw, th)| {
            // Straight sides have no vertical detail of their own: fewer rows, stretched by GSK.
            let rows = if y0 > 0 && y0 + th < lens.h { (th as f32 / (2.0 * scale)).ceil() as i32 } else { th };
            let columns: Vec<(i32, usize)> = (x0..x0 + tw).map(|x| ((start + x as f32 * step) as i32, lens.cell(x, lens.w) as usize)).collect();
            let mut px = Vec::with_capacity((tw * rows) as usize);
            for j in 0..rows {
                let y = y0 as f32 + (j as f32 + 0.5) * th as f32 / rows as f32 - 0.5;
                let sy = (start + y * step) as i32;
                let first = (lens.cell(y as i32, lens.h) * lens.nx) as usize;
                let bends = &lens.bends[first..first + lens.nx as usize];
                px.extend(columns.iter().map(|&(sx, cell)| {
                    let b = bends[cell];
                    if b.cover == 0 { return 0; }
                    let (dx, dy) = (b.dx as i32, b.dy as i32);
                    // Near the edge one pixel covers a long stretch of the image: two looks instead of one.
                    let far = dx.abs() + dy.abs() > FAR;
                    let (x, y) = (sx + dx, sy + dy);
                    let mut c = if far { lerp(soft.at(x + dx / 14, y + dy / 14), soft.at(x - dx / 14, y - dy / 14), 128) } else { soft.at(x, y) };
                    if b.shade > 0 { c = lerp(c, 0xff000000, b.shade as u32); }
                    if b.light > 0 { c = lerp(c, 0xffffffff, b.light as u32); }
                    if b.cover == 256 { c | 0xff000000 } else { lerp(0, c, b.cover as u32) }
                }));
            }
            Layer {
                texture: Image { w: tw as usize, h: rows as usize, px }.texture(),
                area: graphene::Rect::new(x0 as f32 / scale, y0 as f32 / scale, tw as f32 / scale, th as f32 / scale),
            }
        }).collect();
        self.sharp = false;
        self.middle = (self.rim.len() > 1).then(|| {
            let (e, s) = ((lens.edge - 1) as f32 / scale, (lens.side - 1) as f32 / scale);
            let clip = graphene::Rect::new(s, e, place.width() - 2.0 * s, place.height() - 2.0 * e);
            let area = graphene::Rect::new(-margin, -margin, soft.w as f32 / o.detail, soft.h as f32 / o.detail);
            (Layer { texture: soft.texture(), area }, clip)
        });
        if let Some(field) = field { self.fill_middle(field, place, scale, tone, o); }
    }

    /// The flat middle straight from the field, at full size: Cairo only copies it, while stretching
    /// a small picture costs three times more and shows bands.
    fn fill_middle(&mut self, field: &Field, place: graphene::Rect, scale: f32, tone: &Tone, o: Optics) {
        let Some((layer, clip)) = &mut self.middle else { return };
        self.stamps.0 = field.stamp;
        let at = (place.x() + clip.x(), place.y() + clip.y());
        let (texture, area) = field.toned(tone, (tone.alpha + o.calm).min(1.0)).cover(at, *clip, scale, self.card);
        *layer = Layer { texture, area };
        self.sharp = true;
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        if let Some(lens) = &self.lens {
            let scale = f32::from_bits(lens.key.2);
            let (w, h, e) = (lens.w as f32 / scale, lens.h as f32 / scale, (lens.edge as f32 / scale).min(lens.h as f32 / scale / 2.0));
            if let Some(Layer { texture, area: all }) = &lens.shadow {
                // Only the ring around the panel and its corners; the rest is hidden by the glass.
                let (left, top, right, bottom) = (all.x(), all.y(), all.x() + all.width(), all.y() + all.height());
                for (x0, y0, x1, y1) in [(left, top, right, e), (left, e, 0.0, h - e), (w, e, right, h - e), (left, h - e, right, bottom)] {
                    if y1 <= y0 { continue; }
                    snapshot.push_clip(&graphene::Rect::new(x0, y0, x1 - x0, y1 - y0));
                    snapshot.append_texture(texture, all);
                    snapshot.pop();
                }
            }
            hairline(snapshot, w, h, lens.optics.radius, lens.key.3);
        }
        if let Some((layer, clip)) = &self.middle {
            snapshot.push_clip(clip);
            if self.sharp { append_sharp(snapshot, &layer.texture, &layer.area); } else { snapshot.append_texture(&layer.texture, &layer.area); }
            snapshot.pop();
        }
        for layer in &self.rim { snapshot.append_texture(&layer.texture, &layer.area); }
    }
}

/// The thin dark line around the glass.
fn hairline(snapshot: &gtk::Snapshot, w: f32, h: f32, radius: f32, dark: bool) {
    let line = if dark { DARK.hairline } else { LIGHT.hairline };
    snapshot.append_outset_shadow(&outline(w, h, radius), &gdk::RGBA::new(0.0, 0.0, 0.0, line), 0.0, 0.0, 0.5, 0.0);
}

/// One pixel short of a half circle: at exactly half, GPU renderers draw the middle of the edge twice.
fn outline(w: f32, h: f32, radius: f32) -> gsk::RoundedRect {
    gsk::RoundedRect::from_rect(graphene::Rect::new(0.0, 0.0, w, h), radius.min(w.min(h) / 2.0 - 1.0))
}

fn rasterise(node: &gsk::RenderNode, x: f32, y: f32, scale: f32, w: i32, h: i32, base: u32) -> Option<Image> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        let c = |s: u32| (base >> s & 255) as f64 / 255.0;
        cr.set_source_rgb(c(16), c(8), c(0));
        cr.paint().ok()?;
        cr.scale(scale as f64, scale as f64);
        cr.translate(-x as f64, -y as f64);
        let place = graphene::Rect::new(x, y, w as f32 / scale, h as f32 / scale);
        paint(node, &cr, &place);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().ok()?;
    let mut px = Vec::with_capacity((w * h) as usize);
    for row in data.chunks_exact(stride) {
        px.extend(row[..w as usize * 4].as_chunks::<4>().0.iter().map(|p| u32::from_ne_bytes(*p) | 0xff000000));
    }
    Some(Image { w: w as usize, h: h as usize, px })
}

/// Draws only what lies under `place`: GSK would copy every texture of the window, even those far away.
fn paint(node: &gsk::RenderNode, cr: &cairo::Context, place: &graphene::Rect) {
    if node.bounds().intersection(place).is_none() { return; }
    let _ = cr.save();
    if let Some(all) = node.downcast_ref::<gsk::ContainerNode>() {
        for i in 0..all.n_children() { paint(&all.child(i), cr, place); }
    } else if let Some(clip) = node.downcast_ref::<gsk::ClipNode>() {
        let c = clip.clip();
        cr.rectangle(c.x().into(), c.y().into(), c.width().into(), c.height().into());
        cr.clip();
        paint(&clip.child(), cr, place);
    } else if let Some(moved) = node.downcast_ref::<gsk::TransformNode>().filter(|n| n.transform().category() >= gsk::TransformCategory::_2dTranslate) {
        let (x, y) = moved.transform().to_translate();
        cr.translate(x.into(), y.into());
        paint(&moved.child(), cr, &place.offset_r(-x, -y));
    } else {
        node.draw(cr);
    }
    let _ = cr.restore();
}

/// Do both draw the same under `place`? GTK keeps the nodes of unchanged widgets but puts new
/// containers around them, so those are compared by what they hold there. A false "no" only costs
/// the raster.
fn same(a: &gsk::RenderNode, b: &gsk::RenderNode, place: &graphene::Rect) -> bool {
    if a.as_ptr() == b.as_ptr() { return true; }
    if let (Some(a), Some(b)) = (a.downcast_ref::<gsk::ContainerNode>(), b.downcast_ref::<gsk::ContainerNode>()) {
        let under = |c: &gsk::ContainerNode| (0..c.n_children()).map(|i| c.child(i)).filter(|n| n.bounds().intersection(place).is_some()).collect::<Vec<_>>();
        let (a, b) = (under(a), under(b));
        return a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| same(a, b, place));
    }
    if let (Some(a), Some(b)) = (a.downcast_ref::<gsk::ClipNode>(), b.downcast_ref::<gsk::ClipNode>()) {
        return a.clip() == b.clip() && same(&a.child(), &b.child(), place);
    }
    if let (Some(a), Some(b)) = (a.downcast_ref::<gsk::TransformNode>(), b.downcast_ref::<gsk::TransformNode>()) {
        let (from, to) = (a.transform(), b.transform());
        if from != to || from.category() < gsk::TransformCategory::_2dTranslate { return false; }
        let (x, y) = from.to_translate();
        return same(&a.child(), &b.child(), &place.offset_r(-x, -y));
    }
    false
}

// ---------------------------------------------------------------- the material

/// What a piece of glass lies on.
pub enum Under<'a> {
    /// A drawing, with the place of the glass in it.
    Drawing(&'a gsk::RenderNode, graphene::Rect),
    /// One flat colour, no matter which.
    Flat,
}

type Source = Box<dyn Fn() -> Option<Field>>;

/// The one material of everything made of glass. A widget keeps one, draws it before its children
/// and forgets the pictures when it is hidden.
pub struct Material { optics: Cell<Optics>, dye: Cell<Dye>, cache: RefCell<Cache>, field: RefCell<Option<Source>> }

impl Default for Material {
    fn default() -> Self { Self::new(Optics::CAPSULE) }
}

impl Material {
    pub fn new(optics: Optics) -> Self { Self::dyed(optics, Dye::Clear) }

    pub fn dyed(optics: Optics, dye: Dye) -> Self {
        Self { optics: Cell::new(optics), dye: Cell::new(dye), cache: RefCell::default(), field: RefCell::default() }
    }

    /// A hidden piece keeps no pictures.
    pub fn forget(&self) { self.cache.take(); }

    /// Draws a piece as large as `area` at its place in `snapshot`.
    pub fn draw(&self, widget: &impl IsA<gtk::Widget>, under: Under, area: graphene::Rect, snapshot: &gtk::Snapshot) {
        let (w, h) = (area.width(), area.height());
        if w < 4.0 || h < 4.0 { return; }
        let style = adw::StyleManager::default();
        let (o, dye, dark, scale) = (self.optics.get(), self.dye.get(), style.is_dark(), scale_of(widget));
        snapshot.save();
        snapshot.translate(&graphene::Point::new(area.x(), area.y()));
        if style.is_high_contrast() {
            // Increased contrast: a solid surface with a clear border, no see-through.
            let shape = outline(w, h, o.radius);
            if dye != Dye::Bare {
                let c = match dye { Dye::Accent => Dye::ACCENT[1], _ if dark => DARK.tint, _ => LIGHT.tint }.map(|c| c / 255.0);
                snapshot.push_rounded_clip(&shape);
                snapshot.append_color(&gdk::RGBA::new(c[0], c[1], c[2], 1.0), shape.bounds());
                snapshot.pop();
            }
            let line = if dark { gdk::RGBA::WHITE } else { gdk::RGBA::BLACK };
            snapshot.append_border(&shape, &[1.0; 4], &[line; 4]);
        } else if let Under::Drawing(node, place) = under {
            let mut cache = self.cache.borrow_mut();
            let field = self.field.borrow().as_ref().and_then(|field| field());
            cache.card = on_card(widget);
            cache.update(node, place, scale, dark, o, field.as_ref());
            cache.draw(snapshot);
        } else {
            if o.lift > 0.0 {
                let strength = if dark { DARK.shadow } else { LIGHT.shadow };
                snapshot.append_outset_shadow(&outline(w, h, o.radius), &gdk::RGBA::new(0.0, 0.0, 0.0, strength), 0.0, o.lift / 4.0, 0.0, o.lift);
            }
            hairline(snapshot, w, h, o.radius, dark);
            let picture = flat((w * scale).round() as i32, (h * scale).round() as i32, scale, dark, o, dye);
            snapshot.append_texture(&picture, &graphene::Rect::new(0.0, 0.0, w, h));
        }
        snapshot.restore();
    }

    /// A button under the pointer or pressed: the stylesheet cannot say it, its colours lie under the glass.
    fn draw_wash(&self, widget: &impl IsA<gtk::Widget>, snapshot: &gtk::Snapshot) {
        let (flags, dye) = (widget.state_flags(), self.dye.get());
        let pressed = flags.contains(gtk::StateFlags::ACTIVE);
        if dye == Dye::Bare || !pressed && !flags.contains(gtk::StateFlags::PRELIGHT) || !widget.is_sensitive() { return; }
        let Some(area) = widget.compute_bounds(widget).map(|area| on_grid(widget, area)) else { return };
        snapshot.save();
        snapshot.translate(&graphene::Point::new(area.x(), area.y()));
        let shape = outline(area.width(), area.height(), self.optics.get().radius);
        snapshot.push_rounded_clip(&shape);
        snapshot.append_color(&dye.wash(adw::StyleManager::default().is_dark(), pressed), shape.bounds());
        snapshot.pop();
        snapshot.restore();
    }

    /// The same, for a widget that lies on a flat surface and is glass from edge to edge.
    pub fn draw_flat(&self, widget: &impl IsA<gtk::Widget>, snapshot: &gtk::Snapshot) {
        if let Some(area) = widget.compute_bounds(widget) {
            self.draw(widget, Under::Flat, on_grid(widget, area), snapshot);
        }
    }
}

/// Redraws `widget` when the theme changes.
pub fn follow_theme(widget: &impl IsA<gtk::Widget>) {
    let style = adw::StyleManager::default();
    for name in ["dark", "high-contrast"] {
        let widget: &gtk::Widget = widget.upcast_ref();
        // `watch` disconnects by itself when the widget goes away.
        let redraw = glib::closure_local!(#[watch] widget, move |_: adw::StyleManager, _: glib::ParamSpec| widget.queue_draw());
        style.connect_closure(&format!("notify::{name}"), false, redraw);
    }
}

fn scale_of(widget: &impl IsA<gtk::Widget>) -> f32 {
    widget.native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale() as f32)
}

/// Moves `area` of `widget` by less than a pixel, onto the pixels of the screen: a fine edge between
/// two of them would be smeared at fractional scales.
pub fn on_grid(widget: &impl IsA<gtk::Widget>, area: graphene::Rect) -> graphene::Rect {
    let scale = scale_of(widget);
    let snap = |v: f32| (v * scale).round() / scale;
    let (w, h) = (snap(area.width()), snap(area.height()));
    let origin = graphene::Point::new(area.x(), area.y());
    let Some((native, at)) = widget.native().and_then(|n| widget.compute_point(&n, &origin).map(|at| (n, at))) else { return area };
    let (dx, dy) = native.surface_transform();
    let (x, y) = (at.x() + dx as f32, at.y() + dy as f32);
    graphene::Rect::new(area.x() + snap(x) - x, area.y() + snap(y) - y, w, h)
}

/// What the window shows behind a menu, and where the menu's box `inner` lies in it.
pub fn behind(menu: &Menu, inner: &gtk::Widget) -> Option<(gsk::RenderNode, graphene::Rect)> {
    let mut host = None;
    let mut above = menu.parent();
    while let Some(widget) = above {
        above = widget.parent();
        host = widget.downcast::<GlassHost>().ok().or(host);
    }
    let host = host?;
    let node = host.imp().last.borrow().clone()?;
    let native = host.native()?;
    let popup = menu.surface().and_downcast::<gdk::Popup>()?;
    // A menu opened from another menu hangs on that one's surface, not on the window's.
    if popup.parent() != native.surface() { return None; }
    let own = inner.compute_bounds(menu)?;
    let ((ax, ay), (bx, by)) = (menu.surface_transform(), native.surface_transform());
    let (x, y) = (f64::from(popup.position_x()) + ax - bx, f64::from(popup.position_y()) + ay - by);
    let at = native.compute_point(&host, &graphene::Point::new(own.x() + x as f32, own.y() + y as f32))?;
    Some((node, graphene::Rect::new(at.x(), at.y(), own.width(), own.height())))
}

/// A sheet of the page's own colour, for glass whose surroundings are not known.
pub fn page() -> (gsk::RenderNode, graphene::Rect) {
    let base = if adw::StyleManager::default().is_dark() { gdk::RGBA::BLACK } else { gdk::RGBA::WHITE };
    let all = graphene::Rect::new(0.0, 0.0, 1.0, 1.0);
    (gsk::ColorNode::new(&base, &all).upcast(), all)
}

// ---------------------------------------------------------------- widgets

/// A piece of glass that stays exactly over `holder`, an empty box in the layout.
struct Pin { glass: Glass, holder: gtk::Box, place: Cell<Option<graphene::Rect>> }

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Glass { pub(super) material: Material, pub(super) shift: Cell<f64> }

    #[glib::object_subclass]
    impl ObjectSubclass for Glass {
        const NAME: &'static str = "RimiMailGlass";
        type Type = super::Glass;
        type ParentType = adw::Bin;
        fn class_init(class: &mut Self::Class) { class.set_css_name("glass"); }
    }
    impl ObjectImpl for Glass {
        fn constructed(&self) {
            self.parent_constructed();
            follow_theme(&*self.obj());
        }
    }
    impl WidgetImpl for Glass {
        fn unmap(&self) {
            self.parent_unmap();
            self.material.forget();
        }
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let glass = self.obj();
            // A host draws the material itself: only it knows what is under the glass.
            if !glass.parent().is_some_and(|p| p.is::<super::GlassHost>()) { self.material.draw_flat(&*glass, snapshot); }
            self.parent_snapshot(snapshot);
        }
    }
    impl BinImpl for Glass {}

    #[derive(Default)]
    pub struct GlassButton { pub(super) material: Material }

    #[glib::object_subclass]
    impl ObjectSubclass for GlassButton {
        const NAME: &'static str = "RimiMailGlassButton";
        type Type = super::GlassButton;
        type ParentType = gtk::Button;
    }
    impl ObjectImpl for GlassButton {
        fn constructed(&self) {
            self.parent_constructed();
            follow_theme(&*self.obj());
        }
    }
    impl WidgetImpl for GlassButton {
        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            self.obj().queue_draw();
        }
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.material.draw_flat(&*self.obj(), snapshot);
            self.material.draw_wash(&*self.obj(), snapshot);
            self.parent_snapshot(snapshot);
        }
    }
    impl ButtonImpl for GlassButton {}

    #[derive(Default)]
    pub struct GlassHost {
        pub(super) content: RefCell<Option<gtk::Widget>>,
        /// Drawn between the content and the glass, which looks through it.
        pub(super) bar: RefCell<Option<gtk::Widget>>,
        pub(super) panels: RefCell<Vec<super::Glass>>,
        pub(super) pins: RefCell<Vec<Pin>>,
        /// The last drawing of a whole window, for the menus above it.
        pub(super) last: RefCell<Option<gsk::RenderNode>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GlassHost {
        const NAME: &'static str = "RimiMailGlassHost";
        type Type = super::GlassHost;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for GlassHost {
        fn constructed(&self) {
            self.parent_constructed();
            follow_theme(&*self.obj());
        }
        fn dispose(&self) {
            self.content.take();
            self.bar.take();
            self.panels.take();
            self.pins.take();
            while let Some(child) = self.obj().first_child() { child.unparent(); }
        }
    }
    impl WidgetImpl for GlassHost {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.content.borrow().as_ref().map_or(gtk::SizeRequestMode::ConstantSize, |c| c.request_mode())
        }
        /// Panels never make the host bigger; only the content decides.
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.content.borrow().as_ref().map_or((0, 0, -1, -1), |c| c.measure(orientation, for_size))
        }
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(content) = &*self.content.borrow() { content.allocate(width, height, baseline, None); }
            if let Some(bar) = &*self.bar.borrow() { bar.allocate(width, height, -1, None); }
            // GTK applies each panel's halign, valign and margins inside the full area.
            for panel in self.panels.borrow().iter().filter(|p| p.should_layout()) {
                let shift = panel.imp().shift.get() as f32;
                let moved = (shift != 0.0).then(|| gsk::Transform::new().translate(&graphene::Point::new(shift, 0.0)));
                panel.allocate(width, height, -1, moved);
            }
            for pin in self.pins.borrow().iter() {
                // While its page of the stack is hidden, the glass that still fades stays where it was.
                if let Some(place) = self.holder(pin) { pin.place.set(Some(place)); }
                if !pin.glass.should_layout() { continue; }
                let place = pin.place.get().unwrap_or(graphene::Rect::zero());
                let least = |orientation| pin.glass.measure(orientation, -1).0;
                let (w, h) = ((place.width() as i32).max(least(gtk::Orientation::Horizontal)), (place.height() as i32).max(least(gtk::Orientation::Vertical)));
                pin.glass.allocate(w, h, -1, Some(gsk::Transform::new().translate(&graphene::Point::new(place.x(), place.y()))));
            }
        }
        fn unmap(&self) {
            self.parent_unmap();
            self.last.take();
        }
        /// GTK orders the children for Tab by their height on the screen; the pinned glass belongs after the
        /// bar that holds its place.
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            let forward = direction == gtk::DirectionType::TabForward;
            // Before it has a size, the window looks for its very first focus: that belongs in the content.
            let early = self.obj().width() == 0;
            if early || self.pins.borrow().is_empty() || !forward && direction != gtk::DirectionType::TabBackward { return self.parent_focus(direction); }
            let mut order: Vec<gtk::Widget> = self.bar.borrow().iter().cloned().collect();
            order.extend(self.pins.borrow().iter().map(|pin| pin.glass.clone().upcast()));
            order.extend(self.panels.borrow().iter().map(|panel| panel.clone().upcast()));
            order.extend(self.content.borrow().iter().cloned());
            if !forward { order.reverse(); }
            let now = self.obj().focus_child().and_then(|now| order.iter().position(|w| *w == now)).unwrap_or(0);
            order[now..].iter().any(|w| w.is_mapped() && w.is_sensitive() && w.child_focus(direction))
        }
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let host = self.obj();
            let Some(content) = self.content.borrow().clone() else { return };
            // The outermost host of a window keeps its drawing for the menus.
            let whole = host.parent().and_then(|p| p.ancestor(super::GlassHost::static_type())).is_none();
            let all = gtk::Snapshot::new();
            let own = gtk::Snapshot::new();
            host.snapshot_child(&content, &own);
            let node = own.to_node();
            if let Some(node) = &node { all.append_node(node); }
            if let Some(bar) = &*self.bar.borrow() { host.snapshot_child(bar, &all); }
            let pins = self.pins.borrow();
            let panels = self.panels.borrow();
            for panel in panels.iter().chain(pins.iter().map(|pin| &pin.glass)).filter(|p| p.is_mapped()) {
                if let (Some(node), Some(place)) = (&node, panel.compute_bounds(&*host)) {
                    // On the device grid, or the rim would be smeared at fractional scales.
                    let scale = scale_of(&*host);
                    let snap = |v: f32| (v * scale).round() / scale;
                    let place = graphene::Rect::new(snap(place.x()), snap(place.y()), snap(place.width()), snap(place.height()));
                    // The panel's own opacity covers only its children.
                    let faint = panel.opacity() < 1.0;
                    if faint { all.push_opacity(panel.opacity()); }
                    panel.imp().material.draw(panel, Under::Drawing(node, place), place, &all);
                    if faint { all.pop(); }
                }
                host.snapshot_child(panel, &all);
            }
            let all = all.to_node();
            if let Some(all) = &all { snapshot.append_node(all); }
            self.last.replace(all.filter(|_| whole));
            // The bar may move its parts without telling anyone.
            if pins.iter().any(|pin| self.holder(pin).is_some_and(|place| pin.place.get() != Some(place))) {
                glib::idle_add_local_once(glib::clone!(#[weak] host, move || host.queue_allocate()));
            }
        }
    }
    impl GlassHost {
        fn holder(&self, pin: &Pin) -> Option<graphene::Rect> {
            pin.holder.compute_bounds(&*self.obj()).filter(|b| pin.holder.is_mapped() && b.width() > 0.0)
        }
    }
}

glib::wrapper! {
    /// A piece of glass around one child. In a `GlassHost` it floats over the content.
    pub struct Glass(ObjectSubclass<imp::Glass>) @extends adw::Bin, gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
glib::wrapper! {
    /// A button made of glass, on any flat surface.
    pub struct GlassButton(ObjectSubclass<imp::GlassButton>) @extends gtk::Button, gtk::Widget, @implements gtk::Accessible, gtk::Actionable, gtk::Buildable, gtk::ConstraintTarget;
}
glib::wrapper! {
    /// One content widget with glass floating above it.
    pub struct GlassHost(ObjectSubclass<imp::GlassHost>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl GlassButton {
    pub fn new(optics: Optics, dye: Dye, child: &impl IsA<gtk::Widget>) -> Self {
        let button: Self = glib::Object::new();
        let material = &button.imp().material;
        material.optics.set(optics);
        material.dye.set(dye);
        button.set_child(Some(child));
        button
    }
}

impl Glass {
    pub fn new(optics: Optics, child: &impl IsA<gtk::Widget>) -> Self {
        let glass: Self = glib::Object::new();
        glass.imp().material.optics.set(optics);
        glass.set_child(Some(child));
        glass
    }

    /// What lies under the panel, when it is only a field of soft colours. `None` looks at the window.
    pub fn set_field(&self, field: Option<Source>) {
        self.imp().material.field.replace(field);
        self.queue_draw();
    }

    /// Moves the panel sideways from its place, for sliding it in and out.
    pub fn set_shift(&self, shift: f64) {
        if self.imp().shift.replace(shift) != shift {
            // The host places its panels, so it has to do it again.
            if let Some(host) = self.parent() { host.queue_allocate(); }
        }
    }
}

impl GlassHost {
    pub fn new(content: &impl IsA<gtk::Widget>) -> Self {
        let host: Self = glib::Object::new();
        content.set_parent(&host);
        host.imp().content.replace(Some(content.clone().upcast()));
        host
    }

    /// Floats `glass` above the content; place it with halign, valign and margins.
    pub fn add_glass(&self, glass: &Glass) {
        glass.set_parent(self);
        self.imp().panels.borrow_mut().push(glass.clone());
    }

    /// Puts a bar over the content, placed like a panel. The glass lies above it, but bends the content under it.
    pub fn set_bar(&self, bar: &impl IsA<gtk::Widget>) {
        bar.set_parent(self);
        self.imp().bar.replace(Some(bar.clone().upcast()));
    }

    /// Floats `glass` over `holder`, an empty box in the bar that takes its size and sits on the page `page` of
    /// `stack`. They come and go together: hide the holder to hide the glass.
    pub fn pin(&self, glass: &Glass, holder: &gtk::Box, stack: &gtk::Stack, page: &'static str) {
        let sizes = gtk::SizeGroup::new(gtk::SizeGroupMode::Both);
        sizes.add_widget(holder);
        sizes.add_widget(glass);
        let fade = Fade::new(glass, 1.0, glib::clone!(#[weak] glass, move |value| glass.set_opacity(value)));
        fade.done(glib::clone!(#[weak] glass, move || if !glass.can_target() { glass.set_child_visible(false) }));
        let follow = Rc::new(glib::clone!(#[weak] glass, #[weak] holder, #[weak] stack, move || {
            let on = holder.is_visible() && stack.visible_child_name().as_deref() == Some(page);
            if glass.can_target() == on { return; }
            glass.set_can_target(on);
            if on { glass.set_child_visible(true); }
            fade.to(f64::from(u8::from(on)), 120);
        }));
        holder.connect_map(glib::clone!(#[strong] follow, move |_| follow()));
        // Before the window is shown the holder has no `unmap`.
        holder.connect_visible_notify(glib::clone!(#[strong] follow, move |_| follow()));
        holder.connect_unmap(glib::clone!(#[strong] follow, move |_| follow()));
        stack.connect_visible_child_name_notify(glib::clone!(#[strong] follow, move |_| follow()));
        glass.set_can_target(false);
        glass.set_parent(self);
        // Not `set_visible`: the holder keeps the size also while its page is hidden, so that nothing moves.
        glass.set_child_visible(false);
        self.imp().pins.borrow_mut().push(Pin { glass: glass.clone(), holder: holder.clone(), place: Cell::default() });
        follow();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_icons_stay_readable_over_anything() {
        let linear = |v: f32| { let v = v / 255.0; if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) } };
        let light = |c: [f32; 3]| 0.2126 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.0722 * linear(c[2]);
        for (tone, ink) in [(&DARK, [242.0, 242.0, 245.0]), (&LIGHT, [27.0, 27.0, 30.0])] {
            for (optics, least) in [(Optics::PANEL, 4.5), (Optics::SHEET, 4.5), (Optics::MENU, 4.5), (Optics::DRAGGED, 4.5), (Optics::CAPSULE, 3.0)] {
                for v in 0..=255 {
                    let (a, b) = (light(ink), light(std::array::from_fn(|k| tone.through(k, v as f32, tone.alpha + optics.calm))));
                    let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(contrast >= least, "{contrast} over {v}, dark {}, {optics:?}", tone.dark);
                }
            }
        }
    }

    /// Over one flat colour the bent rim and the middle must be the same colour, or the panel shows a frame.
    #[test]
    fn rim_and_middle_are_one_material() {
        for dark in [true, false] {
            for optics in [Optics::PANEL, Optics::SHEET] {
                for grey in [0.0, 0.25, 0.5, 1.0] {
                    let node = gsk::ColorNode::new(&gdk::RGBA::new(grey, grey, grey, 1.0), &graphene::Rect::new(0.0, 0.0, 600.0, 400.0));
                    let mut cache = Cache::default();
                    cache.update(node.upcast_ref(), graphene::Rect::new(50.0, 50.0, 400.0, 250.0), 1.0, dark, optics, None);
                    let read = |t: &gdk::Texture, x: usize, y: usize| {
                        let mut data = vec![0u8; (t.width() * t.height() * 4) as usize];
                        t.download(&mut data, t.width() as usize * 4);
                        data[(y * t.width() as usize + x) * 4] as i32
                    };
                    let middle = &cache.middle.as_ref().unwrap().0.texture;
                    let middle = read(middle, middle.width() as usize / 2, middle.height() as usize / 2);
                    // The left side, away from the light and the shade that belong to the edge itself.
                    let side = &cache.rim[0].texture;
                    for x in 13..side.width() as usize {
                        let rim = read(side, x, side.height() as usize / 2);
                        assert!((rim - middle).abs() <= 3, "rim {rim}, middle {middle} at {x}, dark {dark}, {optics:?}");
                    }
                }
            }
        }
    }

    /// A button in the page and a panel that floats over the same page are the same glass, pixel for pixel.
    #[test]
    fn flat_and_floating_glass_are_one_material() {
        for (dark, page) in [(true, 0.0), (false, 1.0)] {
            for optics in [Optics::CAPSULE, Optics::TILE, Optics::MENU] {
                let node = gsk::ColorNode::new(&gdk::RGBA::new(page, page, page, 1.0), &graphene::Rect::new(0.0, 0.0, 300.0, 200.0));
                let mut cache = Cache::default();
                // Small enough to be drawn in one piece.
                let (w, h) = (90, 34);
                cache.update(node.upcast_ref(), graphene::Rect::new(50.0, 50.0, w as f32, h as f32), 1.0, dark, optics, None);
                assert_eq!(cache.rim.len(), 1);
                let mut floating = vec![0u8; (w * h * 4) as usize];
                cache.rim[0].texture.download(&mut floating, w as usize * 4);
                let flat = flat_image(w, h, 1.0, dark, optics, Dye::Clear);
                for (at, p) in flat.px.iter().enumerate() {
                    let q = &floating[at * 4..at * 4 + 4];
                    if q[3] < 255 { continue }
                    let over = (p & 255) as f32 + page * (255 - (p >> 24)) as f32;
                    assert!((over - q[0] as f32).abs() <= 3.0, "{over} and {} at {at}, dark {dark}, {optics:?}", q[0]);
                }
            }
        }
    }

    #[test]
    fn white_text_stays_readable_on_the_accent() {
        let linear = |v: f32| { let v = v / 255.0; if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) } };
        for c in Dye::ACCENT {
            let contrast = 1.05 / (0.2126 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.0722 * linear(c[2]) + 0.05);
            assert!(contrast >= 4.5, "{contrast}");
        }
    }

    fn ramp() -> Field {
        let colors = (0..4 * 3).map(|i| [(i % 4) as f32 * 40.0, (i / 4) as f32 * 60.0, 254.99]).collect();
        Field { stamp: 1, columns: 4, width: 90.0, height: 50.0, colors: Rc::new(colors) }
    }

    #[test]
    fn a_field_stretches_smoothly() {
        let split = |p: u32| [(p >> 16 & 255) as i32, (p >> 8 & 255) as i32, (p & 255) as i32];
        let plain = ramp().picture(0.0, 0.0, 1.0, (90, 50), false);
        assert_eq!(split(plain[0]), [1, 1, 255]);
        assert_eq!(split(plain[49 * 90 + 89]), [119, 119, 255]);
        assert!(plain.chunks(90).all(|row| row.windows(2).all(|p| (0..=3).contains(&(split(p[1])[0] - split(p[0])[0])))));
        // The grain moves a colour by at most one step.
        let grain = ramp().picture(0.0, 0.0, 1.0, (90, 50), true);
        assert!(plain.iter().zip(&grain).all(|(a, b)| split(*a).iter().zip(split(*b)).all(|(a, b)| (a - b).abs() <= 1)));
        // A part looks the same as the same place in the whole; outside the field the edge goes on.
        assert_eq!(ramp().picture(20.0, 10.0, 1.0, (30, 20), false)[0], plain[10 * 90 + 20]);
        assert_eq!(ramp().picture(-30.0, -30.0, 1.0, (5, 5), false)[0] & 0xff0000, 0);
    }
}
