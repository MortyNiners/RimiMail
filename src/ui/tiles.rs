//! Mesajul HTML ca fâșii de pixeli, făcute o singură dată la fiecare schimbare adevărată.
//!
//! Vederea WebKit se desenează cu Cairo, iar GTK ar trimite plăcii video toată imaginea (zeci de MB)
//! la fiecare cadru. Aici ea devine texturi care rămân pe placă: la derulare doar se mută.

use std::collections::BTreeMap;
use std::ops::Range;

use gtk::prelude::*;
use gtk::{cairo, gdk, glib, graphene, gsk};

/// Înălțimea unei fâșii, în pixeli de ecran.
pub const TALL: i32 = 240;

struct Strip {
    texture: gdk::Texture,
    pixels: glib::Bytes,
    turn: u64,
}

/// Partea din mesaj pe care o are acum vederea, în pixelii ei.
pub struct Band {
    /// Câți pixeli de ecran are un pixel al vederii.
    pub dense: i32,
    /// Coloanele de care e nevoie: dintr-un mesaj mai lat decât cititorul, doar cele din jurul părții vizibile.
    pub cols: Range<i32>,
    pub rows: Range<i32>,
    /// Unde se termină mesajul.
    pub end: i32,
}

#[derive(Default)]
pub struct Tiles {
    strips: BTreeMap<i32, Strip>,
    /// Desenul din care s-au făcut ultima dată și al câtelea e.
    from: Option<gsk::RenderNode>,
    turn: u64,
    /// Prima coloană din fâșii, în pixeli de ecran, și câți din ei are un pixel al vederii.
    left: (i32, i32),
    /// Al câtelea desen a adus ultima dată ceva nou; ce e mai vechi nu mai e sigur.
    changed: u64,
    calm: bool,
    canvas: Option<cairo::ImageSurface>,
}

fn strips(rows: Range<i32>) -> Range<i32> {
    rows.start.max(0) / TALL..(rows.end.max(0) + TALL - 1) / TALL
}

impl Tiles {
    /// Aduce la zi, din desenul de acum al vederii, toate fâșiile din `seen` și una din `near`.
    /// `calm`: un desen nou aduce doar altă parte a mesajului, deci ce se știa e bun și se verifică pe rând.
    /// Rândurile sunt în pixeli de ecran, de la începutul mesajului. Întoarce dacă mai e de lucru.
    pub fn refresh(&mut self, node: &gsk::RenderNode, band: &Band, calm: bool, seen: Range<i32>, near: Range<i32>) -> bool {
        // Numai când WebKit a desenat ceva GTK face alt nod.
        if self.from.as_ref().is_none_or(|old| old.as_ptr() != node.as_ptr()) {
            self.from = Some(node.clone());
            self.turn += 1;
            self.calm = calm;
            if !calm {
                self.changed = self.turn;
            }
        }
        // Altă parte dintr-un mesaj lat sau alt ecran.
        let left = (band.cols.start * band.dense, band.dense);
        if std::mem::replace(&mut self.left, left) != left {
            self.strips.clear();
        }
        let (seen, near) = (strips(seen), strips(near));
        self.strips.retain(|i, _| near.contains(i) || seen.contains(i));
        for i in seen.clone() {
            if self.strips.get(&i).is_none_or(|s| s.turn < self.changed) {
                self.make(i, band);
            }
        }
        // Întâi ce lipsește în jos, unde se citește. O imagine care se mișcă aduce mereu alt desen: fâșiile
        // știute din afara ecranului se verifică atunci abia când ajung pe el.
        let due = |i: &i32| self.is_old(*i, band) && (self.calm || !self.strips.contains_key(i));
        let mut rest = (seen.end..near.end).chain((near.start..seen.start).rev()).chain(seen).filter(due).collect::<Vec<_>>().into_iter();
        if let Some(i) = rest.next() {
            self.make(i, band);
        }
        rest.next().is_some()
    }

    fn rows(i: i32, band: &Band) -> Option<Range<i32>> {
        let rows = i * TALL..((i + 1) * TALL).min(band.end * band.dense);
        let inside = rows.start >= band.rows.start * band.dense && rows.end <= band.rows.end * band.dense;
        (inside && !rows.is_empty()).then_some(rows)
    }

    fn is_old(&self, i: i32, band: &Band) -> bool {
        Self::rows(i, band).is_some() && self.strips.get(&i).is_none_or(|s| s.turn != self.turn)
    }

    fn make(&mut self, i: i32, band: &Band) {
        let Some(rows) = Self::rows(i, band).filter(|_| self.is_old(i, band)) else { return };
        let Some(node) = &self.from else { return };
        let (w, h) = ((band.cols.end - band.cols.start) * band.dense, rows.end - rows.start);
        if self.canvas.as_ref().is_none_or(|c| c.width() != w) {
            self.canvas = cairo::ImageSurface::create(cairo::Format::ARgb32, w, TALL).ok();
        }
        let Some(canvas) = &mut self.canvas else { return };
        if let Ok(cr) = cairo::Context::new(&*canvas) {
            cr.set_operator(cairo::Operator::Clear);
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
            // Pixel la pixel: vederea are deja mărimea ecranului.
            cr.translate(f64::from(-band.cols.start * band.dense), f64::from(band.rows.start * band.dense - rows.start));
            cr.scale(band.dense.into(), band.dense.into());
            node.draw(&cr);
        }
        canvas.flush();
        let stride = canvas.stride() as usize;
        let Ok(data) = canvas.data() else { return };
        let data = &data[..stride * h as usize];
        // Cele mai multe schimbări sunt mici (un link sub mouse, o imagine): restul rămâne pe placă.
        if let Some(old) = self.strips.get_mut(&i).filter(|s| s.texture.width() == w && *s.pixels == *data) {
            old.turn = self.turn;
            return;
        }
        let format = if cfg!(target_endian = "little") { gdk::MemoryFormat::B8g8r8a8Premultiplied } else { gdk::MemoryFormat::A8r8g8b8Premultiplied };
        let pixels = glib::Bytes::from(data);
        let texture = gdk::MemoryTexture::new(w, h, format, &pixels, stride).upcast();
        self.strips.insert(i, Strip { texture, pixels, turn: self.turn });
    }

    /// Întoarce dacă s-a văzut tot. `scale`: pixeli de ecran pentru un pixel GTK. `at` e începutul mesajului, pe grila ecranului.
    pub fn draw(&self, snapshot: &gtk::Snapshot, at: graphene::Point, scale: f32, seen: Range<i32>, end: i32) -> bool {
        let seen = strips(seen.start..seen.end.min(end));
        for (i, strip) in self.strips.range(seen.clone()) {
            let place = graphene::Rect::new(at.x() + self.left.0 as f32 / scale, at.y() + (i * TALL) as f32 / scale, strip.texture.width() as f32 / scale, strip.texture.height() as f32 / scale);
            snapshot.append_texture(&strip.texture, &place);
        }
        self.strips.range(seen.clone()).count() == seen.len()
    }

    /// S-a schimbat așezarea: ce e în afara vederii nu mai e adevărat.
    pub fn keep(&mut self, band: &Band) {
        self.strips.retain(|i, _| Self::rows(*i, band).is_some());
    }

    pub fn clear(&mut self) {
        *self = Self { turn: self.turn, left: self.left, changed: self.changed, ..Self::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un desen în care rândul `y` al vederii are culoarea lui.
    fn painted(from: i32, rows: i32) -> gsk::RenderNode {
        let bounds = graphene::Rect::new(0.0, 0.0, 8.0, rows as f32);
        let node = gsk::CairoNode::new(&bounds);
        let cr = node.draw_context();
        for y in 0..rows {
            cr.set_source_rgb(f64::from((from + y) % 256) / 255.0, 0.0, 0.0);
            cr.rectangle(0.0, y.into(), 8.0, 1.0);
            cr.fill().unwrap();
        }
        drop(cr);
        node.upcast()
    }

    fn red(tiles: &Tiles, row: i32) -> Option<u8> {
        let strip = tiles.strips.get(&(row / TALL))?;
        strip.pixels.get(((row % TALL) * strip.texture.width() * 4 + 2) as usize).copied()
    }

    #[test]
    fn a_moved_band_keeps_the_strips_and_fills_only_what_is_new() {
        let mut tiles = Tiles::default();
        let band = |rows: Range<i32>| Band { dense: 1, cols: 0..8, rows, end: 2000 };
        let first = painted(0, 1000);
        assert!(tiles.refresh(&first, &band(0..1000), false, 0..400, 0..900));
        assert_eq!((red(&tiles, 0), red(&tiles, 399)), (Some(0), Some(143)));
        while tiles.refresh(&first, &band(0..1000), false, 0..400, 0..900) {}
        // Ultima fâșie întreagă din bandă e a patra.
        assert_eq!(tiles.strips.keys().copied().collect::<Vec<_>>(), [0, 1, 2, 3]);
        let kept = tiles.strips[&2].texture.clone();
        let second = painted(400, 1000);
        while tiles.refresh(&second, &band(400..1400), true, 500..900, 0..1400) {}
        assert_eq!(tiles.strips[&2].texture, kept);
        assert_eq!(red(&tiles, 1100), Some((1100 % 256) as u8));
        // Capătul mesajului poate fi o fâșie mai scundă.
        let last = painted(1000, 1000);
        tiles.refresh(&last, &band(1000..2000), false, 1600..2000, 1600..2000);
        assert_eq!(tiles.strips[&8].texture.height(), 2000 - 8 * TALL);
        tiles.keep(&band(1700..2000));
        assert_eq!(tiles.strips.keys().copied().collect::<Vec<_>>(), [8]);
    }

    #[test]
    fn a_moving_picture_does_not_keep_the_window_busy() {
        let mut tiles = Tiles::default();
        let band = Band { dense: 1, cols: 0..8, rows: 0..1500, end: 1500 };
        let see = |tiles: &mut Tiles, node: &gsk::RenderNode, calm, seen| tiles.refresh(node, &band, calm, seen, 0..1500);
        let first = painted(0, 1500);
        while see(&mut tiles, &first, false, 0..200) {}
        assert_eq!(tiles.strips.len(), 7);
        // Alt desen: doar ce se vede se face din nou, în același cadru.
        let second = painted(7, 1500);
        assert!(!see(&mut tiles, &second, false, 0..200));
        assert_eq!((red(&tiles, 0), red(&tiles, 1000)), (Some(7), Some((1000 % 256) as u8)));
        // Restul, când ajunge pe ecran, chiar dacă între timp s-a mutat doar banda.
        let third = painted(7, 1500);
        see(&mut tiles, &third, true, 900..1100);
        assert_eq!(red(&tiles, 1000), Some((1007 % 256) as u8));
    }
}
