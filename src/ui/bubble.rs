//! Bula de sticlă: ce arată butonul, varianta sau fila la care s-a ajuns. Cât stă pe loc e o pastilă
//! mată; când pleacă se ridică, iese puțin din capsulă și devine o lentilă limpede, care mărește ce are
//! dedesubt și îndoaie imaginea la margine. Se întinde spre țintă, se turtește când ajunge și se așază.

use std::cell::{Cell, OnceCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{cairo, gdk, glib, graphene, gsk};

use super::frames::{self, What};
use super::glass::{self, Dye, Material, Optics, bend};
use super::motion;

// ---------------------------------------------------------------- mișcarea

/// Un arc: cât ține o legănare, în secunde, și amortizarea (1 = fără să treacă de țintă).
#[derive(Clone, Copy)]
struct Feel(f64, f64);

/// Marginea din față trage, cea din spate vine după ea și trece puțin de țintă: de aici și întinderea
/// de la plecare, și turtirea de la sosire.
const FRONT: Feel = Feel(0.21, 1.0);
const BACK: Feel = Feel(0.36, 0.58);
const RISE: Feel = Feel(0.17, 0.85);
/// La coborâre pastilei îi scapă puțin sub mărimea ei și revine.
const SINK: Feel = Feel(0.34, 0.60);
const SHOW: Feel = Feel(0.14, 1.0);
const HIDE: Feel = Feel(0.20, 1.0);

/// Cât se poate întinde și cât se poate turti, din lățimea ei.
const STRETCH: f64 = 0.42;
const SQUASH: f64 = 0.24;
/// Cel mult atâția pixeli se turtește: altfel o bulă lată ar tăia literele de sub ea.
const TIGHT: f64 = 8.0;
/// Câte secunde rămâne ridicată după ce a ajuns.
const LINGER: f64 = 0.10;

#[derive(Clone, Copy, Default)]
struct Point { at: f64, speed: f64 }

impl Point {
    fn step(&mut self, goal: f64, Feel(time, damping): Feel, dt: f64) {
        let w = std::f64::consts::TAU / time;
        self.speed += (w * w * (goal - self.at) - 2.0 * damping * w * self.speed) * dt;
        self.at += self.speed * dt;
    }

    fn still(&self, goal: f64, near: f64) -> bool {
        (self.at - goal).abs() < near && self.speed.abs() < near * 20.0
    }

    fn jump(&mut self, at: f64) {
        *self = Self { at, speed: 0.0 };
    }
}

/// Unde e bula de-a lungul șirului și cum se mișcă. Nu știe de GTK.
#[derive(Clone, Copy, Default)]
pub struct Body {
    low: Point,
    high: Point,
    lift: Point,
    glow: Point,
    /// Cât a crescut de când a apărut.
    size: Point,
    goal: (f64, f64),
    /// Lățimea de la care se socotește întinderea; trece lin de la un loc la altul mai lat.
    own: Point,
    /// Spre ce capăt merge: 0 înapoi, 1 înainte.
    lean: Point,
    forward: bool,
    held: bool,
    shown: bool,
    /// Cât mai rămâne ridicată.
    rest: f64,
    /// A atins locul după coborâre: legănarea de la așezare îi schimbă doar mărimea, nu o mai ridică.
    flat: bool,
    moving: bool,
}

/// Bula într-o clipă: marginile de-a lungul șirului, de câte ori e mai groasă de-a latul din cauza
/// întinderii, cât e de ridicată și de vizibilă. `swell` e ridicarea cu tot cu legănarea de la așezare.
#[derive(Clone, Copy, Debug)]
pub struct Pose { pub low: f64, pub high: f64, pub squeeze: f64, pub size: f64, pub swell: f64, pub lift: f64, pub glow: f64 }

impl Body {
    /// Merge la `low..high`. Dacă nu se vedea, apare acolo ca o bulă care se umflă.
    pub fn go(&mut self, low: f64, high: f64) {
        if self.shown && self.goal == (low, high) { return }
        if !self.shown && self.glow.at < 0.05 {
            self.low.jump(low);
            self.high.jump(high);
            self.own.jump(high - low);
            self.glow.jump(0.0);
            self.size.jump(0.45);
            self.lift.jump(0.35);
        }
        self.forward = low + high > self.low.at + self.high.at;
        self.goal = (low, high);
        (self.shown, self.moving) = (true, true);
        self.rest = LINGER;
    }

    /// Locul s-a mutat sub ea (altă lățime a ferestrei): se mută cu el, fără să plece la drum.
    pub fn follow(&mut self, low: f64, high: f64) {
        if self.goal == (low, high) || !self.shown { return }
        if self.moving { self.goal = (low, high) } else { self.put(low, high) }
    }

    /// Direct la `low..high`, așezată.
    pub fn put(&mut self, low: f64, high: f64) {
        self.low.jump(low);
        self.high.jump(high);
        self.own.jump(high - low);
        self.lift.jump(0.0);
        self.glow.jump(1.0);
        self.size.jump(1.0);
        self.goal = (low, high);
        (self.shown, self.held, self.rest, self.flat, self.moving) = (true, false, 0.0, true, false);
    }

    pub fn hide(&mut self) {
        if self.shown { (self.shown, self.held, self.moving) = (false, false, true) }
    }

    /// Cât e apăsată, stă ridicată.
    pub fn hold(&mut self, on: bool) {
        if self.held != on && (self.shown || !on) {
            (self.held, self.moving) = (on, true);
            self.rest = LINGER;
        }
    }

    pub fn shown(&self) -> bool { self.shown }

    /// Direct la sfârșit, fără mișcare.
    pub fn settle(&mut self) {
        let (shown, held) = (self.shown, self.held);
        self.put(self.goal.0, self.goal.1);
        (self.shown, self.held, self.flat) = (shown, held, !held);
        self.glow.jump(f64::from(u8::from(shown)));
        self.lift.jump(f64::from(u8::from(held)));
    }

    /// Trece `dt` secunde. Întoarce dacă mai e ceva de mișcat.
    pub fn step(&mut self, dt: f64) -> bool {
        if !self.moving { return false }
        const TICK: f64 = 1.0 / 960.0;
        let mut left = dt.clamp(0.0, 0.05);
        while left > 0.0 {
            let t = left.min(TICK);
            left -= t;
            let (front, back) = if self.forward { (BACK, FRONT) } else { (FRONT, BACK) };
            self.low.step(self.goal.0, front, t);
            self.high.step(self.goal.1, back, t);
            self.own.step(self.goal.1 - self.goal.0, FRONT, t);
            self.lean.step(f64::from(u8::from(self.forward)), RISE, t);
            let away = (self.low.at - self.goal.0).abs().max((self.high.at - self.goal.1).abs());
            self.rest = if away > 2.5 { LINGER } else { (self.rest - t).max(0.0) };
            let up = self.held || self.rest > 0.0 && self.shown;
            self.lift.step(f64::from(u8::from(up)), if up { RISE } else { SINK }, t);
            self.flat = !up && (self.flat || self.lift.at <= 0.0);
            self.size.step(1.0, SINK, t);
            self.glow.step(f64::from(u8::from(self.shown)), if self.shown { SHOW } else { HIDE }, t);
        }
        // Praguri sub o zecime de pixel: restul legănării nu se mai vede.
        let still = self.low.still(self.goal.0, 0.1) && self.high.still(self.goal.1, 0.1)
            && self.size.still(1.0, 0.004) && self.own.still(self.goal.1 - self.goal.0, 0.1)
            && self.rest == 0.0 && self.lift.still(f64::from(u8::from(self.held)), 0.02)
            && self.glow.still(f64::from(u8::from(self.shown)), 0.004);
        if still { self.settle() }
        !still
    }

    /// `swell`: cu cât se lungește bula ridicată.
    pub fn pose(&self, swell: f64) -> Pose {
        let own = self.own.at.max(1.0);
        // Peste o vreme întinderea nu mai crește: marginea din spate e adusă mai aproape de cea din față.
        let raw = (self.high.at - self.low.at) / own - 1.0;
        let most = if raw > 0.0 { STRETCH } else { SQUASH.min(TIGHT / own) };
        let bend = most * (raw / most).tanh();
        let lift = self.lift.at;
        let width = own * (1.0 + bend);
        let extra = self.high.at - self.low.at - width;
        let lean = self.lean.at.clamp(0.0, 1.0);
        let (low, high) = (self.low.at + extra * lean, self.high.at - extra * (1.0 - lean));
        let (middle, size) = ((low + high) / 2.0, self.size.at);
        let half = ((high - low) / 2.0 + swell * lift / 2.0) * size;
        Pose {
            low: middle - half, high: middle + half, swell: lift, size,
            squeeze: if bend > 0.0 { 1.0 - 0.38 * bend } else { 1.0 - 0.75 * bend },
            lift: if self.flat { 0.0 } else { lift.clamp(0.0, 1.0) }, glow: self.glow.at.clamp(0.0, 1.0),
        }
    }
}

// ---------------------------------------------------------------- desenul

/// Cum arată bula așezată.
#[derive(Clone, Copy, PartialEq, Default)]
pub enum Skin {
    /// Strop de sticlă sub iconițe.
    #[default]
    Drop,
    /// Varianta aleasă dintr-o capsulă: ca stropul, dar albă pe tema deschisă, să se vadă ce e ales.
    Choice,
    /// Fundalul unei file: colțuri de 10 px, o singură culoare.
    Tab,
    /// Butonul alb al unui comutator, deasupra culorii lui.
    Knob,
}

impl Skin {
    /// Cu cât e mai lungă și mai groasă bula ridicată, în pixeli.
    fn swell(self) -> (f64, f64) {
        match self {
            Self::Drop | Self::Choice => (9.0, 9.0),
            Self::Tab => (6.0, 6.0),
            Self::Knob => (12.0, 7.0),
        }
    }

    /// Cu câți pixeli se poate lăți de-a latul când se turtește. O filă ține deja aproape toată coloana.
    fn spread(self) -> f64 { if self == Self::Tab { 1.0 } else { 6.0 } }

    /// Are margini luminate și când stă pe loc.
    fn edged(self) -> bool { matches!(self, Self::Drop | Self::Choice) }

    fn radius(self, half: f32, lift: f32) -> f32 {
        // Fără 1 px din rază, placa video desenează de două ori mijlocul marginilor (vezi style.css, „Butoane”).
        match self {
            Self::Tab => (10.0 + 6.0 * lift).min(half - 1.0),
            // Butonul alb nu are margini desenate, doar culoare: acolo jumătatea e fără greșeală.
            Self::Knob => half,
            _ if lift > 0.0 => half,
            _ => half - 1.0,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Look { pub dark: bool, pub strong: bool, pub skin: Skin, pub plate: Option<Plate> }

impl Look {
    /// `border`: capsula pe care stă bula.
    fn now(skin: Skin, border: Option<graphene::Rect>) -> Self {
        let style = adw::StyleManager::default();
        let (dark, strong) = (style.is_dark(), style.is_high_contrast());
        Self { dark, strong, skin, plate: border.and_then(|border| Plate::new(border, skin, dark)) }
    }
}

/// Cât mărește mijlocul lentilei.
const ZOOM: f32 = 1.17;
/// Cât din jumătatea ei e marginea curbă a sticlei și cât de groasă e sticla, tot față de jumătate.
const BEVEL: f32 = 0.36;
const DEPTH: f32 = 1.35;
/// Cu cât se îndoaie mai puțin roșul și mai mult albastrul.
const PRISM: f32 = 0.05;
/// Câte raze trec printr-un pixel de la buză: acolo o fâșie de câțiva pixeli arată jumătate de bulă.
const RAYS: usize = 4;
/// Loc pentru umbră.
const MARGIN: f32 = 12.0;
/// Sub ridicarea asta, bula așezată trece treptat în lentilă: altfel textul ar sări de la clar la mărit.
const BLEND: f64 = 0.22;

/// Desenează `content` cu bula peste el. `area` e bula, în aceleași coordonate.
pub fn draw(snapshot: &gtk::Snapshot, content: Option<&gsk::RenderNode>, area: &graphene::Rect, lift: f64, glow: f64, scale: f32, look: Look) {
    if glow <= 0.0 || area.width() < 2.0 || area.height() < 2.0 {
        if let Some(content) = content { snapshot.append_node(content) }
        return;
    }
    if lift <= 0.0 { return settled(snapshot, content, area, glow, look) }
    if lift >= BLEND { return raised(snapshot, content, area, lift, glow, scale, look) }
    snapshot.push_cross_fade(smooth((lift / BLEND) as f32).into());
    settled(snapshot, content, area, glow, look);
    snapshot.pop();
    raised(snapshot, content, area, lift, glow, scale, look);
    snapshot.pop();
}

/// Bula așezată, sub conținut; butonul alb al comutatorului, deasupra.
fn settled(snapshot: &gtk::Snapshot, content: Option<&gsk::RenderNode>, area: &graphene::Rect, glow: f64, look: Look) {
    if let Some(content) = content.filter(|_| look.skin == Skin::Knob) { snapshot.append_node(content) }
    pastille(snapshot, area, glow, look);
    if let Some(content) = content.filter(|_| look.skin != Skin::Knob) { snapshot.append_node(content) }
}

/// Bula ridicată: conținutul, iar în locul ei lentila.
fn raised(snapshot: &gtk::Snapshot, content: Option<&gsk::RenderNode>, area: &graphene::Rect, lift: f64, glow: f64, scale: f32, look: Look) {
    if let Some(content) = content {
        // Sub lentilă, conținutul se vede doar prin ea.
        let shape = round(area, look.skin, lift as f32);
        snapshot.push_mask(gsk::MaskMode::InvertedAlpha);
        snapshot.push_rounded_clip(&shape);
        snapshot.append_color(&gdk::RGBA::BLACK, area);
        snapshot.pop();
        snapshot.pop();
        snapshot.append_node(content);
        snapshot.pop();
    }
    if let Some((texture, place)) = lens(content, area, lift as f32, glow as f32, scale, look) {
        snapshot.append_texture(&texture, &place);
    }
}

fn round(area: &graphene::Rect, skin: Skin, lift: f32) -> gsk::RoundedRect {
    gsk::RoundedRect::from_rect(*area, skin.radius(area.height().min(area.width()) / 2.0, lift))
}

fn pastille(snapshot: &gtk::Snapshot, area: &graphene::Rect, glow: f64, look: Look) {
    let strong = if look.strong { 2.0 } else { 1.0 };
    let shape = round(area, look.skin, 0.0);
    let ink = |tone: f32, alpha: f64| gdk::RGBA::new(tone, tone, tone, (alpha * glow * strong).min(1.0) as f32);
    if look.skin == Skin::Knob {
        // Umbra are raza cu 1 px mai mică decât butonul, din același motiv ca la „Butoane”.
        let under = gsk::RoundedRect::from_rect(*area, area.height() / 2.0 - 1.0);
        snapshot.append_outset_shadow(&under, &ink(0.0, 0.28), 0.0, 1.0, 0.0, 4.0);
    }
    let (tone, up, down) = look.fill();
    snapshot.push_rounded_clip(&shape);
    snapshot.append_linear_gradient(area, &graphene::Point::new(area.x(), area.y()), &graphene::Point::new(area.x(), area.y() + area.height()),
        &[gsk::ColorStop::new(0.0, ink(tone, up.into())), gsk::ColorStop::new(1.0, ink(tone, down.into()))]);
    snapshot.pop();
    if look.skin.edged() {
        let (light, back) = if look.dark { (0.34, 0.12) } else { (0.95, 0.55) };
        snapshot.append_inset_shadow(&shape, &ink(1.0, light), 0.6, 0.9, 0.0, 0.0);
        snapshot.append_inset_shadow(&shape, &ink(1.0, back), -0.5, -0.7, 0.0, 0.0);
        if !look.dark { snapshot.append_outset_shadow(&shape, &ink(0.0, 0.10), 0.0, 0.0, 0.5, 0.0); }
    }
    if look.skin == Skin::Choice {
        if !look.dark { snapshot.append_outset_shadow(&shape, &ink(0.0, 0.12), 0.0, 1.0, 0.0, 3.0); }
        if look.strong { snapshot.append_inset_shadow(&shape, &ink(if look.dark { 1.0 } else { 0.0 }, 0.45), 0.0, 0.0, 1.0, 0.0); }
    }
}

impl Look {
    /// Tonul bulei așezate și cât acoperă, sus și jos.
    fn fill(self) -> (f32, f32, f32) {
        match (self.skin, self.dark) {
            (Skin::Knob, _) => (1.0, 1.0, 1.0),
            (Skin::Tab, true) => (1.0, 0.12, 0.12),
            (Skin::Tab, false) => (0.0, 0.08, 0.08),
            (Skin::Drop | Skin::Choice, true) => (1.0, 0.19, 0.09),
            (Skin::Choice, false) => (1.0, 0.90, 0.90),
            (Skin::Drop, false) => (0.0, 0.045, 0.095),
        }
    }
}

/// Conținutul de sub lentilă, premultiplicat, la `detail` probe pe pixel.
struct Under { w: i32, h: i32, detail: f32, x: f32, y: f32, px: Vec<u32> }

impl Under {
    fn take(node: &gsk::RenderNode, area: &graphene::Rect, detail: f32) -> Option<Self> {
        let (w, h) = ((area.width() * detail).ceil() as i32 + 2, (area.height() * detail).ceil() as i32 + 2);
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            cr.scale(detail.into(), detail.into());
            cr.translate((-area.x()).into(), (-area.y()).into());
            node.draw(&cr);
        }
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().ok()?;
        let mut px = Vec::with_capacity((w * h) as usize);
        for row in data.chunks_exact(stride) {
            px.extend(row[..w as usize * 4].as_chunks::<4>().0.iter().map(|p| u32::from_ne_bytes(*p)));
        }
        Some(Self { w, h, detail, x: area.x(), y: area.y(), px })
    }

    /// Culoarea dintr-un punct, între cele patru probe vecine.
    fn at(&self, x: f32, y: f32) -> [f32; 4] {
        let (x, y) = ((x - self.x) * self.detail - 0.5, (y - self.y) * self.detail - 0.5);
        let (i, j) = (x.floor(), y.floor());
        let (u, v) = (x - i, y - j);
        let mut out = [0.0; 4];
        for (dx, dy, k) in [(0, 0, (1.0 - u) * (1.0 - v)), (1, 0, u * (1.0 - v)), (0, 1, (1.0 - u) * v), (1, 1, u * v)] {
            let (cx, cy) = (i as i32 + dx, j as i32 + dy);
            if cx < 0 || cy < 0 || cx >= self.w || cy >= self.h { continue }
            let p = self.px[(cy * self.w + cx) as usize];
            if p == 0 { continue }
            for (c, shift) in [16, 8, 0, 24].into_iter().enumerate() { out[c] += (p >> shift & 255) as f32 / 255.0 * k; }
        }
        out
    }
}

/// Ce e sub conținut: capsula, cu marginea ei. Lentila o îndoaie și pe ea.
#[derive(Clone, Copy)]
pub struct Plate { area: graphene::Rect, radius: f32, tone: [f32; 3], line: f32, around: f32 }

impl Plate {
    fn new(area: graphene::Rect, skin: Skin, dark: bool) -> Option<Self> {
        let radius = area.height().min(area.width()) / 2.0;
        let (tone, line, around) = match (skin, dark) {
            (Skin::Drop, _) => {
                let (tone, line) = glass::capsule_on_page(dark);
                (tone, line, if dark { 0.0 } else { 1.0 })
            }
            (Skin::Choice, true) => ([0.13, 0.13, 0.14], 0.13, 0.06),
            (Skin::Choice, false) => ([0.92, 0.92, 0.925], 0.92, 0.968),
            _ => return None,
        };
        Some(Self { area, radius, tone, line, around })
    }

    fn at(&self, x: f32, y: f32, scale: f32) -> [f32; 3] {
        let (hw, hh) = (self.area.width() / 2.0, self.area.height() / 2.0);
        let (qx, qy) = ((x - self.area.x() - hw).abs() - (hw - self.radius), (y - self.area.y() - hh).abs() - (hh - self.radius));
        let d = self.radius - qx.max(0.0).hypot(qy.max(0.0)) - qx.max(qy).min(0.0);
        let inside = (d * scale + 0.5).clamp(0.0, 1.0);
        let line = (1.0 - (d - 0.6).abs() / 0.8).clamp(0.0, 1.0);
        self.tone.map(|tone| {
            let tone = tone + (self.line - tone) * line;
            self.around + (tone - self.around) * inside
        })
    }
}

fn smooth(t: f32) -> f32 { let t = t.clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) }

/// Bula ridicată, pixel cu pixel.
fn lens(content: Option<&gsk::RenderNode>, area: &graphene::Rect, lift: f32, glow: f32, scale: f32, look: Look) -> Option<(gdk::Texture, graphene::Rect)> {
    let snap = |v: f32| (v * scale).floor() / scale;
    // Cât abia se vede, nici nu îndoaie nimic: altfel conținutul ar sări când apare.
    let lift = lift * glow;
    let (left, top) = (snap(area.x() - MARGIN), snap(area.y() - MARGIN));
    let (w, h) = (((area.width() + 2.0 * MARGIN) * scale).ceil() as usize + 1, ((area.height() + 2.0 * MARGIN) * scale).ceil() as usize + 1);
    let under = content.and_then(|node| Under::take(node, area, scale.max(1.0) * 1.25));
    let (hw, hh) = (area.width() / 2.0, area.height() / 2.0);
    let (cx, cy) = (area.x() + hw, area.y() + hh);
    let half = hw.min(hh);
    let radius = look.skin.radius(half, lift);
    let (bevel, depth) = (BEVEL * half, DEPTH * half * lift);
    // O bulă lată mărește mai puțin, altfel textul de la capetele ei ar ieși de sub ea.
    let zoom = 1.0 + (ZOOM - 1.0).min(4.0 / hw) * lift;
    let (tone, up, bottom) = look.fill();
    let strong = if look.strong { 1.6 } else { 1.0 };
    let edge = |nx: f32, ny: f32, d: f32| glass::edge(look.dark, (nx, ny), d);
    let mut px: Vec<u32> = Vec::with_capacity(w * h);
    for j in 0..h {
        // Între capetele rotunde lumina e aceeași pe tot rândul.
        let y = top + (j as f32 + 0.5) / scale - cy;
        let row = edge(0.0, y.signum(), hh - y.abs());
        for i in 0..w {
            let x = left + (i as f32 + 0.5) / scale - cx;
            let (qx, qy) = (x.abs() - (hw - radius), y.abs() - (hh - radius));
            let (nx, ny, d) = if qx > 0.0 && qy > 0.0 {
                let len = qx.hypot(qy).max(1e-3);
                (qx / len, qy / len, radius - len)
            } else if qx > qy { (1.0, 0.0, radius - qx) } else { (0.0, 1.0, radius - qy) };
            let (nx, ny) = (nx * x.signum(), ny * y.signum());
            let cover = (d * scale + 0.5).clamp(0.0, 1.0);
            // Umbra, doar în afara bulei.
            let mut out = [0.0f32, 0.0, 0.0, 0.0];
            if cover < 1.0 {
                let y = y - 3.0;
                let (qx, qy) = (x.abs() - (hw - radius), y.abs() - (hh - radius));
                let far = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
                let fall = smooth(1.0 - (far + 3.0) / 12.0);
                out[3] = fall * fall * if look.dark { 0.55 } else { 0.20 } * lift * (1.0 - cover);
            }
            if cover > 0.0 {
                let u = (1.0 - d.max(0.0) / bevel).clamp(0.0, 1.0);
                // Conținutul și, sub el, capsula îndoită.
                let (mut c, mut base) = ([0.0f32; 4], [0.0f32; 4]);
                if let Some(under) = &under {
                    let see = |push: f32| (cx + x / zoom - nx * push, cy + y / zoom - ny * push);
                    if u <= 0.0 {
                        let (x, y) = see(0.0);
                        c = under.at(x, y);
                    } else {
                        // Unde începe curba nu se vede nicio treaptă: capsula de sub lentilă apare treptat.
                        let solid = smooth(u / 0.22) * lift;
                        let rays = if u < 0.5 { 1 } else { RAYS };
                        let share = 1.0 / rays as f32;
                        for ray in 0..rays {
                            let d = d + ((ray as f32 + 0.5) * share - 0.5) / scale;
                            let push = depth * bend(1.0 - d.max(0.0) / bevel);
                            for (k, part) in [1.0 - PRISM, 1.0, 1.0 + PRISM].into_iter().enumerate() {
                                let (x, y) = see(push * part);
                                let own = under.at(x, y);
                                c[k] += own[k] * share;
                                c[3] += own[3] * share / 3.0;
                                if let Some(plate) = &look.plate {
                                    let seen = solid * (1.0 - own[3]);
                                    base[k] += plate.at(x, y, scale)[k] * seen * share;
                                    base[3] += seen * share / 3.0;
                                }
                            }
                        }
                    }
                }
                let over = |c: &mut [f32; 4], tone: f32, a: f32| {
                    let a = a.clamp(0.0, 1.0);
                    for v in &mut c[..3] { *v = tone * a + *v * (1.0 - a); }
                    c[3] = a + c[3] * (1.0 - a);
                };
                let down = ((y / hh) + 1.0) / 2.0;
                let rest = (up + (bottom - up) * down) * strong * glow;
                if look.skin == Skin::Knob {
                    // Butonul alb e deasupra: ridicat, se limpezește și lasă să se vadă culoarea de sub el.
                    over(&mut c, tone, rest * (1.0 - 0.82 * lift));
                } else {
                    let mut glass = [0.0f32; 4];
                    let clear = if look.dark { rest * 0.70 } else { 0.0 };
                    over(&mut glass, tone, rest + (clear - rest) * lift);
                    if !look.dark { over(&mut glass, 1.0, 0.55 * lift); }
                    let bare = 1.0 - c[3];
                    for k in 0..4 { c[k] += glass[k] * bare + base[k] * (1.0 - glass[3]); }
                }
                let (light, shade) = if nx == 0.0 { row } else { edge(nx, ny, d) };
                // Așezată, are doar o parte din lumina marginii sau deloc.
                let still = if look.skin.edged() { 0.55 } else { 0.0 };
                let bright = light * (still + (1.0 - still) * lift) * glow;
                let shade = shade * lift;
                over(&mut c, 0.0, shade);
                over(&mut c, 1.0, bright * strong);
                if !look.dark { over(&mut c, 0.0, if look.skin.edged() { 0.16 * glow } else { 0.16 * lift } * (1.0 - (d - 0.1).abs() / 0.7).clamp(0.0, 1.0)); }
                for k in 0..4 { out[k] = c[k] * cover + out[k] * (1.0 - cover); }
            }
            let byte = |v: f32| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
            px.push(byte(out[3]) << 24 | byte(out[0]) << 16 | byte(out[1]) << 8 | byte(out[2]));
        }
    }
    let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_ne_bytes()).collect();
    let format = if cfg!(target_endian = "little") { gdk::MemoryFormat::B8g8r8a8Premultiplied } else { gdk::MemoryFormat::A8r8g8b8Premultiplied };
    let texture = gdk::MemoryTexture::new(w as i32, h as i32, format, &glib::Bytes::from_owned(bytes), w * 4);
    Some((texture.upcast(), graphene::Rect::new(left, top, w as f32 / scale, h as f32 / scale)))
}

// ---------------------------------------------------------------- bula unui widget

/// Bula care aparține unui widget: ține minte mișcarea și o duce până la capăt, apoi nu mai rulează nimic.
#[derive(Default)]
pub struct Bubble {
    body: Cell<Body>,
    last: Cell<i64>,
    running: Cell<bool>,
}

pub trait Bubbly: IsA<gtk::Widget> {
    fn bubble(&self) -> &Bubble;
}

impl Bubble {
    pub fn shown(&self) -> bool { self.body.get().shown() }

    /// Uită tot: widgetul nu se mai vede.
    pub fn reset(&self) { self.body.set(Body::default()) }

    /// Locul de acum al bulei. Se cheamă din desen: butoanele se pot muta fără ca widgetul lor să afle.
    pub fn follow(&self, low: f64, high: f64) {
        let mut body = self.body.get();
        body.follow(low, high);
        self.body.set(body);
    }

    /// Ca `follow`; dacă bula nu se vede, apare direct la locul ei.
    pub fn follow_or_put(&self, low: f64, high: f64) {
        if self.shown() { self.follow(low, high) } else { self.put(low, high) }
    }

    fn put(&self, low: f64, high: f64) {
        let mut body = self.body.get();
        body.put(low, high);
        self.body.set(body);
    }

    pub fn change<W: Bubbly>(widget: &W, run: impl FnOnce(&mut Body)) {
        let this = widget.bubble();
        let mut body = this.body.get();
        run(&mut body);
        if !widget.is_mapped() || !motion::enabled() { body.settle() }
        this.body.set(body);
        widget.queue_draw();
        if body.moving && !this.running.replace(true) {
            this.last.set(0);
            widget.add_tick_callback(|widget, clock| {
                let this = widget.bubble();
                let (now, last) = (clock.frame_time(), this.last.get());
                this.last.set(now);
                let dt = if last == 0 { 1.0 / 120.0 } else { (now - last) as f64 / 1e6 };
                let mut body = this.body.get();
                let more = body.step(dt);
                this.body.set(body);
                frames::mark(What::Motion);
                widget.queue_draw();
                this.running.set(more);
                if more { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
            });
        }
    }

    /// Desenează copiii widgetului cu bula lor. `across`: de unde până unde ține bula așezată de-a latul.
    pub fn draw(&self, widget: &impl IsA<gtk::Widget>, snapshot: &gtk::Snapshot, across: (f64, f64), vertical: bool, skin: Skin, children: impl FnOnce(&gtk::Snapshot)) {
        let body = self.body.get();
        let (along, thick) = skin.swell();
        let pose = body.pose(along);
        if pose.glow <= 0.0 { return children(snapshot) }
        let own = gtk::Snapshot::new();
        children(&own);
        let middle = (across.0 + across.1) / 2.0;
        let half = (across.1 - across.0 + thick * pose.swell) / 2.0;
        // O bulă lată nu se îngustează cât una mică: ar părea că fuge din margini.
        let half = (half + (half * (pose.squeeze - 1.0)).clamp(-6.0, skin.spread())) * pose.size;
        let (low, high) = (pose.low as f32, pose.high as f32);
        let (start, size) = ((middle - half) as f32, (2.0 * half) as f32);
        let area = if vertical { graphene::Rect::new(start, low, size, high - low) } else { graphene::Rect::new(low, start, high - low, size) };
        let scale = widget.native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale() as f32);
        draw(snapshot, own.to_node().as_ref(), &area, pose.lift, pose.glow, scale, Look::now(skin, widget.compute_bounds(widget)));
    }
}

/// Apăsarea și tragerea peste un widget, cu locul în coordonatele lui. Nu un gest: butoanele dinăuntru
/// l-ar opri când își revendică apăsarea. `Cancel`: s-a terminat fără să se fi ales nimic.
#[derive(Clone, Copy, PartialEq)]
pub enum Touch { Down, Move, Up, Cancel }

/// `inner`: widgetul dinăuntru care își revendică singur tragerea, cum face comutatorul.
pub fn touched<W: IsA<gtk::Widget>>(widget: &W, inner: Option<&gtk::Switch>, run: impl Fn(&W, Touch, f64, f64) + 'static) {
    let run = Rc::new(run);
    // Când pagina se derulează de sub deget sau widgetul e oprit, sfârșitul apăsării nu mai ajunge aici.
    // Doar un gest află de asta; el nu revendică nimic. În grup cu gesturile lui `inner`, nu e anulat de ele.
    let lost = gtk::GestureDrag::new();
    lost.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = ObjectExt::downgrade(widget);
    lost.connect_cancel(glib::clone!(#[strong] run, move |_, _| {
        if let Some(widget) = weak.upgrade() { run(&widget, Touch::Cancel, 0.0, 0.0) }
    }));
    if let Some(inner) = inner {
        let own = inner.observe_controllers().iter::<glib::Object>().flatten().find_map(|c| c.downcast::<gtk::Gesture>().ok());
        inner.add_controller(lost.clone());
        if let Some(own) = own { own.group_with(&lost) }
    } else {
        widget.add_controller(lost);
    }
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    events.connect_event(move |events, event| {
        use gdk::EventType as T;
        let Some(widget) = events.widget().and_downcast::<W>() else { return glib::Propagation::Proceed };
        let left = event.downcast_ref::<gdk::ButtonEvent>().is_some_and(|e| e.button() == 1);
        let what = match event.event_type() {
            T::ButtonPress if left => Touch::Down,
            T::TouchBegin => Touch::Down,
            T::MotionNotify | T::TouchUpdate => Touch::Move,
            T::ButtonRelease if left => Touch::Up,
            T::TouchEnd => Touch::Up,
            _ => return glib::Propagation::Proceed,
        };
        let place = event.position().zip(widget.native()).and_then(|((x, y), native)| {
            let (dx, dy) = native.surface_transform();
            native.compute_point(&widget, &graphene::Point::new((x - dx) as f32, (y - dy) as f32))
        });
        let (x, y) = place.map_or((-1.0, -1.0), |p| (p.x().into(), p.y().into()));
        run(&widget, what, x, y);
        glib::Propagation::Proceed
    });
    widget.add_controller(events);
}

// ---------------------------------------------------------------- fila aleasă

mod glider_imp {
    use super::*;

    #[derive(Default)]
    pub struct Glider {
        pub bubble: Bubble,
        pub at: glib::WeakRef<gtk::Widget>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Glider {
        const NAME: &'static str = "RimiMailGlider";
        type Type = super::Glider;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for Glider {}

    impl WidgetImpl for Glider {
        fn unmap(&self) {
            self.parent_unmap();
            self.bubble.reset();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let Some((tab, seen)) = self.place() else {
                self.bubble.reset();
                return self.parent_snapshot(snapshot);
            };
            let (low, high) = along(&tab);
            if seen.height() < tab.height() {
                // Grupul ei tocmai se strânge sau se desface: fundalul alunecă odată cu fila, tăiat la marginea lui.
                self.bubble.put(low, high);
                snapshot.push_clip(&seen);
                pastille(snapshot, &tab, 1.0, Look::now(Skin::Tab, None));
                snapshot.pop();
                return self.parent_snapshot(snapshot);
            }
            self.bubble.follow_or_put(low, high);
            let across = (tab.x().into(), (tab.x() + tab.width()).into());
            self.bubble.draw(&*self.obj(), snapshot, across, true, Skin::Tab, |s| self.parent_snapshot(s));
        }
    }

    impl BinImpl for Glider {}

    impl Glider {
        /// Locul filei alese și cât se vede din el. Nimic, dacă e într-un grup strâns.
        pub fn place(&self) -> Option<(graphene::Rect, graphene::Rect)> {
            let (glider, at) = (self.obj(), self.at.upgrade()?);
            let tab = at.compute_bounds(&*glider).filter(|b| b.width() > 0.0)?;
            let (mut seen, mut parent) = (tab, at.parent());
            while let Some(widget) = parent.filter(|w| w != glider.upcast_ref::<gtk::Widget>()) {
                if widget.is::<gtk::Revealer>() { seen = seen.intersection(&widget.compute_bounds(&*glider)?)? }
                parent = widget.parent();
            }
            Some((tab, seen))
        }
    }

    /// Marginile unei file de-a lungul coloanei.
    pub fn along(tab: &graphene::Rect) -> (f64, f64) { (tab.y().into(), (tab.y() + tab.height()).into()) }
}

glib::wrapper! {
    /// O coloană de file în care fundalul celei alese alunecă la următoarea.
    pub struct Glider(ObjectSubclass<glider_imp::Glider>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Bubbly for Glider {
    fn bubble(&self) -> &Bubble { &self.imp().bubble }
}

impl Glider {
    pub fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let glider: Self = glib::Object::builder().property("child", child).build();
        glider.add_css_class("glider");
        glider
    }

    /// Merge la fila `at`.
    pub fn choose(&self, at: &impl IsA<gtk::Widget>) {
        self.imp().at.set(Some(at.upcast_ref()));
        self.go();
    }

    fn go(&self) {
        // Dacă încă nu se vede, primul desen o pune la locul ei.
        if self.imp().bubble.shown() && let Some((tab, _)) = self.imp().place() {
            let (low, high) = glider_imp::along(&tab);
            Bubble::change(self, |body| body.go(low, high));
        } else {
            self.queue_draw();
        }
    }
}

// ---------------------------------------------------------------- comutatorul

/// Butonul comutatorului: cât e de lat și cât lasă până la margine.
const KNOB: (f64, f64) = (29.0, 3.0);
const KNOB_HEIGHT: f64 = 20.0;

mod knob_imp {
    use super::*;

    pub struct Knob {
        /// Marginea șinei; culoarea ei vine din stil.
        rail: Material,
        pub bubble: Bubble,
        pub switch: OnceCell<gtk::Switch>,
        /// Unde a fost apăsat, cât e ținut.
        pub down: Cell<Option<f64>>,
    }

    impl Default for Knob {
        fn default() -> Self {
            Self { rail: Material::dyed(Optics::BUTTON, Dye::Bare), bubble: Bubble::default(), switch: OnceCell::new(), down: Cell::default() }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Knob {
        const NAME: &'static str = "RimiMailKnob";
        type Type = super::Knob;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for Knob {
        fn constructed(&self) {
            self.parent_constructed();
            glass::follow_theme(&*self.obj());
        }
    }

    impl WidgetImpl for Knob {
        fn unmap(&self) {
            self.parent_unmap();
            self.down.set(None);
            self.bubble.reset();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            if self.down.get().is_none() {
                let (low, high) = widget.end();
                self.bubble.follow_or_put(low, high);
            }
            let middle = f64::from(widget.height()) / 2.0;
            self.bubble.draw(&*widget, snapshot, (middle - KNOB_HEIGHT / 2.0, middle + KNOB_HEIGHT / 2.0), false, Skin::Knob, |s| {
                self.parent_snapshot(s);
                self.rail.draw_flat(&*widget, s);
            });
        }
    }

    impl BinImpl for Knob {}
}

glib::wrapper! {
    /// Un comutator al cărui buton devine sticlă cât se mută. Comutatorul de dedesubt rămâne cel din GTK.
    pub struct Knob(ObjectSubclass<knob_imp::Knob>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Bubbly for Knob {
    fn bubble(&self) -> &Bubble { &self.imp().bubble }
}

impl Knob {
    pub fn new(switch: &gtk::Switch) -> Self {
        let knob: Self = glib::Object::builder().property("child", switch).build();
        knob.add_css_class("knob");
        knob.set_valign(gtk::Align::Center);
        let _ = knob.imp().switch.set(switch.clone());
        switch.connect_active_notify(glib::clone!(#[weak] knob, move |_| knob.slide(knob.end())));
        touched(&knob, Some(switch), |knob, touch, x, _| match touch {
            Touch::Down => {
                knob.imp().down.set(Some(x));
                Bubble::change(knob, |body| body.hold(true));
            }
            Touch::Move => if let Some(from) = knob.imp().down.get() {
                // Se mută cât mouse-ul, ca butonul din GTK: trecut de jumătate, comutatorul se schimbă.
                let most = f64::from(knob.width()) - KNOB.0 - KNOB.1;
                let low = (knob.end().0 + x - from).clamp(KNOB.1, most.max(KNOB.1));
                knob.slide((low, low + KNOB.0));
            },
            Touch::Up | Touch::Cancel => if knob.imp().down.take().is_some() {
                Bubble::change(knob, |body| body.hold(false));
                knob.slide(knob.end());
            },
        });
        knob
    }

    /// Locul butonului pentru starea de acum.
    fn end(&self) -> (f64, f64) {
        let on = self.imp().switch.get().is_some_and(|s| s.is_active());
        let low = if on { f64::from(self.width()) - KNOB.0 - KNOB.1 } else { KNOB.1 };
        (low, low + KNOB.0)
    }

    fn slide(&self, (low, high): (f64, f64)) {
        if self.imp().bubble.shown() {
            Bubble::change(self, |body| body.go(low, high));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Merge de la un buton la altul și notează pozele.
    fn travel(steps: usize, dt: f64) -> (Body, Vec<Pose>) {
        let mut body = Body::default();
        body.put(4.0, 36.0);
        body.go(38.0, 70.0);
        let poses = (0..steps).map(|_| { body.step(dt); body.pose(9.0) }).collect();
        (body, poses)
    }

    #[test]
    fn the_rim_bends_ever_more_towards_the_edge() {
        let ways: Vec<f32> = (0..=100).map(|i| bend(i as f32 / 100.0)).collect();
        assert!(ways.is_sorted() && ways[0] == 0.0 && ways[20] < 0.01, "{ways:?}");
        // La buză se uită cam cât e sticla de groasă, nu mai departe.
        assert!((0.8..1.2).contains(&ways[100]), "{}", ways[100]);
    }

    #[test]
    fn it_stretches_then_squashes_then_rests() {
        let (body, poses) = travel(120, 1.0 / 60.0);
        let width = |p: &Pose| p.high - p.low - 9.0 * p.swell;
        let longest = poses.iter().map(width).fold(0.0, f64::max);
        let shortest = poses.iter().map(width).fold(99.0, f64::min);
        assert!((34.0..46.0).contains(&longest), "{longest}");
        assert!((24.0..31.0).contains(&shortest), "{shortest}");
        assert!(poses.iter().any(|p| p.lift > 0.95));
        let end = body.pose(9.0);
        assert!(!body.moving && end.low == 38.0 && end.high == 70.0 && end.lift == 0.0 && end.glow == 1.0, "{end:?}");
    }

    #[test]
    fn the_frame_rate_does_not_change_the_way() {
        let (_, slow) = travel(12, 1.0 / 60.0);
        let (_, fast) = travel(24, 1.0 / 120.0);
        assert!((slow[11].low - fast[23].low).abs() < 0.3 && (slow[11].high - fast[23].high).abs() < 0.3);
    }

    #[test]
    fn it_turns_back_without_a_jump() {
        let mut body = travel(6, 1.0 / 60.0).0;
        let before = body.pose(9.0);
        body.go(4.0, 36.0);
        body.step(1.0 / 240.0);
        let after = body.pose(9.0);
        assert!((before.low - after.low).abs() < 1.5 && (before.high - after.high).abs() < 1.5, "{before:?} {after:?}");
        while body.step(1.0 / 60.0) {}
        assert_eq!((body.pose(0.0).low, body.pose(0.0).high), (4.0, 36.0));
    }

    #[test]
    fn once_landed_it_stays_down() {
        let (_, poses) = travel(120, 1.0 / 60.0);
        let peak = poses.iter().position(|p| p.lift > 0.95).unwrap();
        let landed = poses[peak..].iter().position(|p| p.lift == 0.0).unwrap();
        assert!(poses[peak + landed..].iter().all(|p| p.lift == 0.0));
        assert!(poses[peak + landed..].iter().any(|p| p.swell < 0.0));
    }

    #[test]
    fn a_long_pause_between_frames_is_harmless() {
        let (body, _) = travel(200, 3.0);
        assert!(!body.moving && body.pose(0.0).low == 38.0);
    }
}
