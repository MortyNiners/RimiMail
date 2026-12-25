//! Culorile de sub bara laterală: albastru sus, violet la mijloc, turcoaz jos, ca niște lumini
//! care plutesc foarte încet și se amestecă în spatele sticlei.
//!
//! Se calculează într-o imagine de 32×96 și se măresc aici, cu zgomot de o jumătate de treaptă,
//! ca în tema întunecată să nu apară dungi. Se mișcă doar cât fereastra e activă și folosită;
//! când se opresc, îngheață unde sunt.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene};

use super::glass::{self, Field};
use super::motion;

const COLUMNS: usize = 32;
const ROWS: usize = 96;
/// Opt pe secundă: mișcarea e de cel mult trei-patru pixeli între două imagini foarte moi.
const STEP: Duration = Duration::from_millis(125);
/// Fără mouse sau taste atâta timp, culorile se opresc.
const REST: Duration = Duration::from_secs(90);

/// O lumină: locul (părți din lățime și înălțime), culoarea, puterea și raza, ca în design.
struct Light {
    at: (f32, f32),
    color: [f32; 3],
    strength: f32,
    reach: f32,
    /// Perioadele, în secunde, pe orizontală, pe verticală și pentru rază. Două câte două nu se
    /// împart exact, deci desenul nu se repetă vizibil.
    periods: [f32; 5],
}

const DARK: [Light; 3] = [
    Light { at: (0.15, 0.06), color: [10.0, 105.0, 224.0], strength: 0.55, reach: 0.42, periods: [41.0, 59.0, 37.0, 53.0, 29.0] },
    Light { at: (0.80, 0.46), color: [150.0, 96.0, 230.0], strength: 0.38, reach: 0.46, periods: [47.0, 31.0, 43.0, 57.0, 35.0] },
    Light { at: (0.12, 0.92), color: [40.0, 170.0, 170.0], strength: 0.36, reach: 0.44, periods: [53.0, 37.0, 49.0, 29.0, 45.0] },
];
const LIGHT: [Light; 3] = [
    Light { color: [0.0, 101.0, 226.0], strength: 0.34, ..DARK[0] },
    Light { color: [134.0, 83.0, 208.0], strength: 0.26, ..DARK[1] },
    Light { color: [11.0, 150.0, 150.0], strength: 0.30, ..DARK[2] },
];

const DARK_BASE: [f32; 3] = [0.0; 3];
const LIGHT_BASE: [f32; 3] = [255.0; 3];

/// Culorile la secunda `time`, pe o grilă mică. La 0 sunt exact unde le-a pus designul.
fn paint(time: f64, width: f32, height: f32, dark: bool) -> Vec<[f32; 3]> {
    let (lights, base) = if dark { (&DARK, DARK_BASE) } else { (&LIGHT, LIGHT_BASE) };
    // Unde două lumini se suprapun nu se face mai aprins decât în locul cel mai aprins din design.
    let most = lights.iter().map(|l| l.strength).fold(0.0, f32::max);
    let placed = lights.each_ref().map(|light| {
        let wave = |i: usize| (time / f64::from(light.periods[i]) * std::f64::consts::TAU).sin() as f32;
        let x = (light.at.0 + 0.17 * wave(0) + 0.11 * wave(1)) * width;
        let y = (light.at.1 + 0.11 * wave(2) + 0.06 * wave(3)) * height;
        // Ca `farthest-corner` din CSS, măsurat din locul din design.
        let far = (light.at.0.max(1.0 - light.at.0) * width).hypot(light.at.1.max(1.0 - light.at.1) * height);
        (x, y, far * light.reach * (1.0 + 0.10 * wave(4)), light)
    });
    let mut out = Vec::with_capacity(COLUMNS * ROWS);
    for j in 0..ROWS {
        let y = height * j as f32 / (ROWS - 1) as f32;
        for i in 0..COLUMNS {
            let x = i as f32 / (COLUMNS - 1) as f32;
            let weights = placed.map(|(cx, cy, reach, light)| {
                let near = (1.0 - (x * width - cx).hypot(y - cy) / reach).clamp(0.0, 1.0);
                light.strength * near * near * (3.0 - 2.0 * near)
            });
            let cover = 1.0 - weights.iter().fold(1.0, |left, w| left * (1.0 - w));
            // Spre listă, culorile se pierd în fundal.
            let edge = 1.0 - ((x - 0.6) / 0.4).clamp(0.0, 1.0);
            let limit = edge * if cover > most { most / cover } else { 1.0 };
            let mut color = base;
            for (weight, (.., light)) in weights.iter().zip(&placed).rev() {
                for (c, to) in color.iter_mut().zip(light.color) {
                    *c += (to - *c) * weight * limit;
                }
            }
            out.push(color);
        }
    }
    out
}

mod imp {
    use super::*;

    /// Pentru ce au fost calculate culorile: moment, mărime, temă.
    type Wanted = (u64, i32, i32, bool);
    type Pictures = Vec<(gdk::Texture, graphene::Rect)>;

    #[derive(Default)]
    pub struct Aurora {
        /// Câte secunde s-au mișcat până acum culorile; oprirea nu îl atinge.
        pub time: Cell<f64>,
        pub allowed: Cell<bool>,
        pub saver: Cell<bool>,
        pub last_input: Cell<Option<Instant>>,
        pub timer: RefCell<Option<glib::SourceId>>,
        /// Fereastra ascultată, cu legăturile de desfăcut când bara se ascunde.
        pub window: glib::WeakRef<gtk::Window>,
        pub signals: RefCell<Vec<glib::SignalHandlerId>>,
        pub input: RefCell<Option<gtk::EventController>>,
        pub field: RefCell<Option<(Wanted, Field)>>,
        /// Imaginea desenată, cu semnul culorilor și scara ei.
        pub frame: RefCell<Option<(u64, f32, Pictures)>>,
        pub covered: Cell<Option<i32>>,
    }

    thread_local! {
        static STAMP: Cell<u64> = const { Cell::new(0) };
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Aurora {
        const NAME: &'static str = "RimiMailAurora";
        type Type = super::Aurora;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Aurora {
        fn constructed(&self) {
            self.parent_constructed();
            self.allowed.set(true);
            let aurora = self.obj().clone();
            let look = |what: &str, from: &glib::Object| {
                let check = glib::closure_local!(#[watch] aurora, move |_: glib::Object, _: glib::ParamSpec| {
                    aurora.imp().check();
                    aurora.queue_draw();
                });
                from.connect_closure(&format!("notify::{what}"), false, check);
            };
            let style = adw::StyleManager::default();
            look("dark", style.upcast_ref());
            look("high-contrast", style.upcast_ref());
            if let Some(settings) = gtk::Settings::default() {
                look("gtk-enable-animations", settings.upcast_ref());
                if settings.find_property("gtk-interface-reduced-motion").is_some() {
                    look("gtk-interface-reduced-motion", settings.upcast_ref());
                }
            }
            // „Economisire” în setările de energie.
            let power = gio::PowerProfileMonitor::get_default();
            self.saver.set(power.is_power_saver_enabled());
            let saver = glib::closure_local!(#[watch] aurora, move |power: gio::PowerProfileMonitor, _: glib::ParamSpec| {
                aurora.imp().saver.set(power.is_power_saver_enabled());
                aurora.imp().check();
            });
            power.connect_closure("notify::power-saver-enabled", false, saver);
        }

        fn dispose(&self) {
            self.stop();
        }
    }

    impl WidgetImpl for Aurora {
        fn map(&self) {
            self.parent_map();
            self.last_input.set(Some(Instant::now()));
            self.listen();
            self.check();
        }

        fn unmap(&self) {
            self.stop();
            if let Some(window) = self.window.upgrade() {
                for id in self.signals.take() {
                    window.disconnect(id);
                }
                if let Some(input) = self.input.take() {
                    window.remove_controller(&input);
                }
            }
            self.frame.take();
            self.field.take();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let (w, h) = (widget.width() as f32, widget.height() as f32);
            if w < 1.0 || h < 1.0 {
                return;
            }
            let scale = widget.native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale() as f32);
            let Some(field) = self.field() else { return };
            let card = glass::on_card(&*widget);
            let mut frame = self.frame.borrow_mut();
            if frame.as_ref().is_none_or(|(stamp, at, _)| (*stamp, *at) != (field.stamp, scale)) {
                // Sub panoul opac nu se vede nimic, deci rămân patru fâșii în jurul lui.
                let parts = match self.covered.get().map(|gap| ((gap + 2) as f32, (gap + 20) as f32)) {
                    Some((side, end)) if w > 2.0 * side && h > 2.0 * end => vec![
                        (0.0, 0.0, w, end),
                        (0.0, h - end, w, end),
                        (0.0, end, side, h - 2.0 * end),
                        (w - side, end, side, h - 2.0 * end),
                    ],
                    _ => vec![(0.0, 0.0, w, h)],
                };
                // Pe grila de pixeli a ecranului, altfel fâșiile s-ar vedea la îmbinare.
                let snap = |v: f32| (v * scale).round();
                let pictures = parts.into_iter().map(|(x, y, w, h)| {
                    let (left, top) = (snap(x), snap(y));
                    let (width, height) = (snap(x + w) - left, snap(y + h) - top);
                    let place = graphene::Rect::new(left / scale, top / scale, width / scale, height / scale);
                    field.cover((place.x(), place.y()), place, scale, card)
                });
                *frame = Some((field.stamp, scale, pictures.collect()));
            }
            snapshot.push_clip(&graphene::Rect::new(0.0, 0.0, w, h));
            for (texture, place) in frame.iter().flat_map(|(.., pictures)| pictures) {
                glass::append_sharp(snapshot, texture, place);
            }
            snapshot.pop();
        }
    }

    impl Aurora {
        pub fn field(&self) -> Option<Field> {
            let widget = self.obj();
            let (width, height) = (widget.width(), widget.height());
            if width < 2 || height < 2 {
                return None;
            }
            let wanted = (self.time.get().to_bits(), width, height, adw::StyleManager::default().is_dark());
            let mut field = self.field.borrow_mut();
            if field.as_ref().is_none_or(|(made, _)| *made != wanted) {
                let (w, h) = (width as f32, height as f32);
                let colors = Rc::new(paint(self.time.get(), w, h, wanted.3));
                let stamp = STAMP.get() + 1;
                STAMP.set(stamp);
                *field = Some((wanted, Field { stamp, columns: COLUMNS, width: w, height: h, colors }));
            }
            field.as_ref().map(|(_, field)| field.clone())
        }

        /// Fereastra spune când e în față și când o folosește cineva.
        fn listen(&self) {
            let widget = self.obj().clone();
            let Some(window) = widget.root().and_downcast::<gtk::Window>() else { return };
            let look = glib::clone!(#[weak] widget, move || widget.imp().check());
            let active = look.clone();
            self.signals.borrow_mut().push(window.connect_is_active_notify(move |_| active()));
            self.signals.borrow_mut().push(window.connect_suspended_notify(move |_| look()));
            let input = gtk::EventControllerLegacy::new();
            input.set_propagation_phase(gtk::PropagationPhase::Capture);
            input.connect_event(glib::clone!(#[weak] widget, #[upgrade_or] glib::Propagation::Proceed, move |_, _| {
                let aurora = widget.imp();
                aurora.last_input.set(Some(Instant::now()));
                if aurora.timer.borrow().is_none() {
                    aurora.check();
                }
                glib::Propagation::Proceed
            }));
            window.add_controller(input.clone());
            self.input.replace(Some(input.upcast()));
            self.window.set(Some(&window));
        }

        fn may_move(&self) -> bool {
            self.allowed.get()
                && !self.saver.get()
                && self.obj().is_mapped()
                && self.window.upgrade().is_some_and(|w| w.is_active() && !w.is_suspended())
                && self.last_input.get().is_some_and(|at| at.elapsed() < REST)
                && !adw::StyleManager::default().is_high_contrast()
                && motion::enabled()
        }

        pub fn check(&self) {
            if !self.may_move() {
                return self.stop();
            }
            if self.timer.borrow().is_some() {
                return;
            }
            let widget = self.obj().clone();
            let timer = glib::timeout_add_local(STEP, glib::clone!(#[weak] widget, #[upgrade_or] glib::ControlFlow::Break, move || {
                let aurora = widget.imp();
                if !aurora.may_move() {
                    aurora.timer.take(); // se scoate singur la Break
                    return glib::ControlFlow::Break;
                }
                aurora.time.set(aurora.time.get() + STEP.as_secs_f64());
                widget.queue_draw();
                glib::ControlFlow::Continue
            }));
            self.timer.replace(Some(timer));
        }

        fn stop(&self) {
            if let Some(timer) = self.timer.take() {
                timer.remove();
            }
        }
    }
}

glib::wrapper! {
    pub struct Aurora(ObjectSubclass<imp::Aurora>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Aurora {
    pub fn new() -> Self {
        glib::Object::builder().property("accessible-role", gtk::AccessibleRole::Presentation).build()
    }

    /// Culorile de acum, pentru sticla de deasupra.
    pub fn field(&self) -> Option<Field> {
        self.imp().field()
    }

    /// Un panou opac acoperă fâșia până la `gap` pixeli de margini, cu colțuri de cel mult 18 px.
    pub fn set_covered(&self, gap: Option<i32>) {
        self.imp().covered.set(gap);
        self.imp().frame.take();
        self.queue_draw();
    }

    /// Setarea „Culori în mișcare”.
    pub fn set_moving(&self, on: bool) {
        self.imp().allowed.set(on);
        self.imp().check();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: [f32; 3]) -> f32 {
        let l = c.map(|v| { let v = v / 255.0; if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) } });
        0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
    }

    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Culorile textelor din bara laterală: ink-2 și accent-ink.
    fn worst(time: f64, dark: bool) -> f32 {
        let texts = if dark { [[201.0, 201.0, 206.0], [116.0, 180.0, 255.0]] } else { [[72.0, 72.0, 78.0], [0.0, 89.0, 201.0]] };
        let colors = Rc::new(paint(time, 248.0, 1250.0, dark));
        let field = Field { stamp: 0, columns: COLUMNS, width: 248.0, height: 1250.0, colors };
        field.under_text(dark).iter().flat_map(|c| texts.map(|t| contrast(*c, t))).fold(f32::MAX, f32::min)
    }

    #[test]
    fn text_stays_readable_wherever_the_lights_drift() {
        for dark in [true, false] {
            for step in 0..400 {
                let worst = worst(f64::from(step) * 7.3, dark);
                assert!(worst >= 4.5, "{worst} la {} s, dark {dark}", f64::from(step) * 7.3);
            }
        }
    }

    #[test]
    fn the_strip_ends_in_the_colour_of_the_list_and_moves_in_small_steps() {
        for (dark, base) in [(true, DARK_BASE), (false, LIGHT_BASE)] {
            let mut before = paint(0.0, 248.0, 1250.0, dark);
            assert!(before.chunks(COLUMNS).all(|row| (0..3).all(|k| (row[COLUMNS - 1][k] - base[k]).abs() < 0.01)));
            for step in 1..200 {
                let now = paint(f64::from(step) * STEP.as_secs_f64(), 248.0, 1250.0, dark);
                let jump = before.iter().zip(&now).flat_map(|(a, b)| (0..3).map(|k| (a[k] - b[k]).abs())).fold(0.0, f32::max);
                assert!(jump < 3.0, "{jump}");
                before = now;
            }
        }
    }
}
