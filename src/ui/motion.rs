//! Toată mișcarea din aplicație, într-un singur loc: arcuri și estompări, bula de sticlă din
//! capsule, iconițele, rândurile care pleacă și vin. Cu animațiile oprite în sistem se ajunge
//! direct la starea de la sfârșit, iar după fiecare mișcare nu mai rulează nimic.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{cairo, gdk, glib, graphene, gsk};

use super::bubble::{self, Body, Bubble, Bubbly, Skin, Touch};
use super::frames::{self, What};
use super::glass::{self, Glass, Material, Optics, Under};
use super::widgets;

/// Are voie interfața să se miște? Pe lângă setarea GTK, ține cont și de „Reduce mișcarea”.
pub fn enabled() -> bool {
    let Some(settings) = gtk::Settings::default() else { return false };
    let reduced = settings.find_property("gtk-interface-reduced-motion").is_some_and(|p| {
        let value = settings.property_value(p.name());
        glib::EnumValue::from_value(&value).is_some_and(|(_, v)| v.nick() == "reduce")
    });
    settings.is_gtk_enable_animations() && !reduced
}

fn mix(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Pleacă repede și se așază încet.
fn settle(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

// ---------------------------------------------------------------- arcuri și estompări

/// Cât de viu e un arc: amortizarea (1 = fără să treacă de țintă) și rigiditatea.
#[derive(Clone, Copy)]
pub struct Feel(f64, f64);

impl Feel {
    /// Se așază în ~180 ms.
    pub const QUICK: Self = Self(0.86, 900.0);
    /// Se așază în ~280 ms și trece puțin de țintă.
    pub const SOFT: Self = Self(0.80, 430.0);
    /// Se așază în ~250 ms, fără să treacă de țintă.
    pub const CALM: Self = Self(1.0, 560.0);
}

/// O valoare care ajunge la țintă ca un arc. Dacă ținta se schimbă pe drum, își păstrează viteza.
pub struct Spring {
    animation: adw::SpringAnimation,
    now: Rc<Cell<f64>>,
    apply: Rc<dyn Fn(f64)>,
}

impl Spring {
    /// `step`: diferența sub care mișcarea nu se mai vede.
    pub fn new(widget: &impl IsA<gtk::Widget>, start: f64, step: f64, apply: impl Fn(f64) + 'static) -> Self {
        let now = Rc::new(Cell::new(start));
        let apply: Rc<dyn Fn(f64)> = Rc::new(apply);
        let target = adw::CallbackAnimationTarget::new(glib::clone!(#[strong] now, #[strong] apply, move |value| {
            now.set(value);
            frames::mark(What::Motion);
            apply(value);
        }));
        let Feel(damping, stiffness) = Feel::QUICK;
        let animation = adw::SpringAnimation::new(widget, start, start, adw::SpringParams::new(damping, 1.0, stiffness), target);
        animation.set_epsilon(step);
        Self { animation, now, apply }
    }

    pub fn to(&self, goal: f64, feel: Feel) {
        let playing = self.animation.state() == adw::AnimationState::Playing;
        if goal == if playing { self.animation.value_to() } else { self.now.get() } {
            return;
        }
        let speed = if playing { self.animation.velocity() } else { 0.0 };
        self.animation.pause();
        self.animation.set_spring_params(&adw::SpringParams::new(feel.0, 1.0, feel.1));
        self.animation.set_value_from(self.now.get());
        self.animation.set_value_to(goal);
        self.animation.set_initial_velocity(speed);
        self.animation.play();
        if !enabled() {
            self.animation.skip();
        }
    }

    /// Direct la `value`, fără mișcare și fără `done`.
    pub fn jump(&self, value: f64) {
        self.animation.pause();
        self.now.set(value);
        (self.apply)(value);
    }

    pub fn done(&self, run: impl Fn() + 'static) {
        self.animation.connect_done(move |_| run());
    }
}

/// O valoare care trece lin la țintă, într-un timp dat.
pub struct Fade {
    animation: adw::TimedAnimation,
    now: Rc<Cell<f64>>,
    apply: Rc<dyn Fn(f64)>,
}

impl Fade {
    pub fn new(widget: &impl IsA<gtk::Widget>, start: f64, apply: impl Fn(f64) + 'static) -> Self {
        let now = Rc::new(Cell::new(start));
        let apply: Rc<dyn Fn(f64)> = Rc::new(apply);
        let target = adw::CallbackAnimationTarget::new(glib::clone!(#[strong] now, #[strong] apply, move |value| {
            now.set(value);
            frames::mark(What::Motion);
            apply(value);
        }));
        Self { animation: adw::TimedAnimation::new(widget, start, start, 140, target), now, apply }
    }

    pub fn to(&self, goal: f64, ms: u32) {
        let playing = self.animation.state() == adw::AnimationState::Playing;
        if goal == if playing { self.animation.value_to() } else { self.now.get() } {
            return;
        }
        self.run(self.now.get(), goal, ms, adw::Easing::EaseOutCubic);
    }

    /// De la un capăt la altul, oriunde ar fi acum.
    pub fn run(&self, from: f64, goal: f64, ms: u32, easing: adw::Easing) {
        self.animation.pause();
        self.animation.set_easing(easing);
        self.animation.set_duration(ms);
        self.animation.set_value_from(from);
        self.animation.set_value_to(goal);
        // Libadwaita dă prima valoare abia la cadrul următor; altfel s-ar vedea o clipă sfârșitul.
        self.now.set(from);
        (self.apply)(from);
        self.animation.play();
        if !enabled() {
            self.animation.skip();
        }
    }

    /// Direct la `value`, fără mișcare și fără `done`.
    pub fn jump(&self, value: f64) {
        self.animation.pause();
        self.now.set(value);
        (self.apply)(value);
    }

    pub fn playing(&self) -> bool {
        self.animation.state() == adw::AnimationState::Playing
    }

    pub fn done(&self, run: impl Fn() + 'static) {
        self.animation.connect_done(move |_| run());
    }
}

/// Rulează `start` la a `beat`-a bătaie. Primul cadru face și așezarea conținutului nou; pornită de
/// acolo, o mișcare ar sări peste jumătate din drum.
pub fn settled<W: IsA<gtk::Widget>>(widget: &W, beat: u32, start: impl Fn(&W) + 'static) {
    let beats = Cell::new(0);
    widget.add_tick_callback(move |widget, _| {
        beats.set(beats.get() + 1);
        if beats.get() < beat {
            return glib::ControlFlow::Continue;
        }
        start(widget);
        glib::ControlFlow::Break
    });
}

/// Desenează un copil mutat, rotit și mărit în jurul unui punct.
fn posed(snapshot: &gtk::Snapshot, (ox, oy): (f64, f64), (x, y): (f64, f64), turn: f64, scale: f64, draw: impl FnOnce(&gtk::Snapshot)) {
    snapshot.save();
    snapshot.translate(&graphene::Point::new((ox + x) as f32, (oy + y) as f32));
    if turn != 0.0 {
        snapshot.rotate(turn as f32);
    }
    if scale != 1.0 {
        snapshot.scale(scale as f32, scale as f32);
    }
    snapshot.translate(&graphene::Point::new(-ox as f32, -oy as f32));
    draw(snapshot);
    snapshot.restore();
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, width as f32, height as f32)
}

// ---------------------------------------------------------------- derulare

/// Cât de repede ajunge rotița la locul ei: după atât a rămas puțin peste o treime din drum.
const GLIDE: f64 = 0.045;

/// Locul de după `passed` secunde de alunecare. La sub jumătate de pixel a ajuns.
fn glided(from: f64, to: f64, passed: f64) -> f64 {
    let left = (to - from) * (-passed / GLIDE).exp();
    if left.abs() < 0.5 { to } else { to - left }
}

/// Un pas de rotiță alunecă la locul lui, ca în browser, în loc să sară. Touchpadul rămâne al lui GTK:
/// urmează degetele și își pierde singur viteza.
pub fn glide(scroller: &gtk::ScrolledWindow, what: What) {
    let place = scroller.vadjustment();
    place.connect_value_changed(move |_| frames::mark(what));
    // Unde se duce și unde a ajuns; None în repaus.
    let going: Rc<Cell<Option<(f64, f64)>>> = Rc::default();
    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
    wheel.connect_scroll(glib::clone!(#[weak] scroller, #[upgrade_or] glib::Propagation::Proceed, move |wheel, _, dy| {
        let held = wheel.current_event_state().intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK);
        if wheel.unit() != gdk::ScrollUnit::Wheel || held || dy == 0.0 || !enabled() {
            going.set(None);
            return glib::Propagation::Proceed;
        }
        let place = scroller.vadjustment();
        let moving = going.get();
        let (from, now) = moving.unwrap_or((place.value(), place.value()));
        // Același pas ca al lui GTK.
        let step = dy * place.page_size().powf(2.0 / 3.0);
        let to = (from + step).clamp(place.lower(), (place.upper() - place.page_size()).max(place.lower())).round();
        if moving.is_none() && to == now.round() {
            // La capăt, GTK arată că nu mai e nimic.
            return glib::Propagation::Proceed;
        }
        going.set(Some((to, now)));
        if moving.is_some() {
            return glib::Propagation::Stop;
        }
        let last = Cell::new(None::<i64>);
        scroller.add_tick_callback(glib::clone!(#[strong] going, move |scroller, clock| {
            let Some((to, at)) = going.get() else { return glib::ControlFlow::Break };
            let place = scroller.vadjustment();
            // Lista își potrivește singură locul la pixel; peste atât, a mutat-o altcineva: puțin, fiindcă s-a
            // schimbat ceva mai sus, sau de tot.
            let moved = place.value() - at.round();
            let moved = if moved.abs() < 3.0 { 0.0 } else { moved };
            if moved.abs() > place.page_size() / 4.0 || (moved != 0.0 && place.value() == place.lower()) {
                going.set(None);
                return glib::ControlFlow::Break;
            }
            let time = clock.frame_time();
            let passed = last.replace(Some(time)).map_or(16_667, |before| time - before);
            let (to, at) = (to + moved, glided(at + moved, to + moved, passed as f64 / 1e6));
            place.set_value(at.round());
            // Mesajul se poate termina mai sus decât se știa.
            let done = at == to || at > place.upper() - place.page_size() + 1.0;
            going.set((!done).then_some((to, at)));
            if done { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        }));
        glib::Propagation::Stop
    }));
    scroller.add_controller(wheel);
}

// ---------------------------------------------------------------- iconițe

/// Ce face iconița când mouse-ul ajunge pe butonul ei.
#[derive(Clone, Copy, PartialEq, Default)]
pub enum Trick {
    #[default]
    Swell,
    /// Capacul coșului se ridică.
    Lid,
    Nudge(f64, f64),
    /// Stea: se rotește și sare puțin.
    Pop,
    /// Săgețile de ordine trec una pe lângă alta.
    Swap,
    /// Bifele din listă sar, rândurile stau.
    Tick,
    Tilt(f64),
    /// Rotire cu un unghi la care desenul arată la fel, deci nu trebuie să se întoarcă.
    Turn(f64),
}

fn trick(name: &str) -> Trick {
    match name {
        "trash-2" => Trick::Lid,
        "archive" | "archive-x" | "inbox" | "download" | "folder-input" => Trick::Nudge(0.0, 2.0),
        "mail" | "mail-open" => Trick::Nudge(0.0, -1.5),
        "reply" | "reply-all" | "panel-left" => Trick::Nudge(-2.0, 0.0),
        "forward" | "chevron-right" => Trick::Nudge(2.0, 0.0),
        "send" | "external-link" => Trick::Nudge(1.5, -1.5),
        "star" | "star-filled" => Trick::Pop,
        "arrow-up-down" => Trick::Swap,
        "list-checks" => Trick::Tick,
        "square-pen" | "clock" | "paperclip" | "shield-alert" => Trick::Tilt(-10.0),
        "rotate-ccw" => Trick::Tilt(-12.0),
        "refresh-cw" => Trick::Turn(180.0),
        // Roata are șase dinți: la 60° se așază exact peste ea însăși.
        "settings" => Trick::Turn(60.0),
        "x" | "plus" => Trick::Turn(90.0),
        _ => Trick::Swell,
    }
}

const TRICK_MS: u32 = 320;

mod icon_imp {
    use super::*;

    #[derive(Default)]
    pub struct Icon {
        pub image: gtk::Image,
        /// Partea care se mișcă separat; se face abia la prima mișcare de felul ăsta.
        pub part: OnceCell<gtk::Image>,
        pub trick: Cell<Trick>,
        /// 0 la început, 1 la sfârșit; în repaus 1.
        pub at: Cell<f64>,
        pub strong: Cell<bool>,
        pub run: OnceCell<Fade>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Icon {
        const NAME: &'static str = "RimiMailIcon";
        type Type = super::Icon;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_layout_manager_type::<gtk::BinLayout>();
            class.set_css_name("icon");
        }
    }

    impl ObjectImpl for Icon {
        fn constructed(&self) {
            self.parent_constructed();
            self.at.set(1.0);
            self.image.set_parent(&*self.obj());
        }

        fn dispose(&self) {
            self.image.unparent();
            if let Some(part) = self.part.get() {
                part.unparent();
            }
        }
    }

    impl Icon {
        pub fn split(&self) {
            if matches!(self.trick.get(), Trick::Lid | Trick::Swap | Trick::Tick) {
                let part = self.part.get_or_init(|| {
                    let part = gtk::Image::new();
                    part.set_parent(&*self.obj());
                    part
                });
                part.set_pixel_size(self.image.pixel_size());
                part.set_icon_name(self.image.icon_name().as_deref());
            }
        }
    }

    impl WidgetImpl for Icon {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if self.at.get() >= 1.0 {
                return self.obj().snapshot_child(&self.image, snapshot);
            }
            snapshot.save();
            self.draw_moving(snapshot);
            snapshot.restore();
        }
    }

    impl Icon {
        fn draw_moving(&self, snapshot: &gtk::Snapshot) {
            let (widget, p) = (self.obj(), self.at.get());
            // Widgetul poate fi mai mare decât desenul, care stă la mijloc.
            let (w, h) = (f64::from(self.image.pixel_size()), f64::from(self.image.pixel_size()));
            let (left, top) = ((f64::from(widget.width()) - w) as f32 / 2.0, (f64::from(widget.height()) - h) as f32 / 2.0);
            snapshot.translate(&graphene::Point::new(left, top));
            let child = |image: &gtk::Image, s: &gtk::Snapshot| {
                s.translate(&graphene::Point::new(-left, -top));
                widget.snapshot_child(image, s);
                s.translate(&graphene::Point::new(left, top));
            };
            let middle = (w / 2.0, h / 2.0);
            let out = (std::f64::consts::PI * p.powf(0.75)).sin(); // dus și întors
            let swing = (std::f64::consts::TAU * p).sin() * (1.0 - p); // de două ori, tot mai puțin
            let draw = |s: &gtk::Snapshot| child(&self.image, s);
            let draw_part = |s: &gtk::Snapshot| {
                if let Some(part) = self.part.get() {
                    child(part, s);
                }
            };
            let still = (0.0, 0.0);
            // Fracțiuni din iconiță: conturul e desenat pe 24 de unități.
            let part = |x: f64, y: f64, width: f64, height: f64| {
                snapshot.push_clip(&rect(w * x, h * y, w * width, h * height));
            };
            if self.strong.get() {
                let scale = if p < 0.35 { mix(0.7, 1.32, settle(p / 0.35)) } else { 1.0 + 0.32 * (1.0 - settle((p - 0.35) / 0.65)) };
                return posed(snapshot, middle, still, 24.0 * swing, scale, draw);
            }
            match self.trick.get() {
                Trick::Swell => posed(snapshot, middle, still, 0.0, 1.0 + 0.12 * out, draw),
                Trick::Nudge(x, y) => posed(snapshot, middle, (x * out, y * out), 0.0, 1.0, draw),
                Trick::Pop => posed(snapshot, middle, still, 12.0 * swing, 1.0 + 0.12 * out, draw),
                Trick::Tilt(angle) => posed(snapshot, middle, still, angle * out, 1.0, draw),
                Trick::Turn(angle) => posed(snapshot, middle, still, angle * settle(p), 1.0, draw),
                Trick::Lid => {
                    let edge = 6.9 / 24.0;
                    part(0.0, edge, 1.0, 1.0 - edge);
                    draw(snapshot);
                    snapshot.pop();
                    posed(snapshot, (w * 0.86, h * edge), (0.0, -0.8 * out), 11.0 * out, 1.0, |s| {
                        s.push_clip(&rect(0.0, -h, w, h * (1.0 + edge)));
                        draw_part(s);
                        s.pop();
                    });
                }
                Trick::Swap => {
                    snapshot.push_clip(&rect(0.0, -h, w * 0.5, h * 3.0));
                    posed(snapshot, middle, (0.0, -2.0 * out), 0.0, 1.0, draw);
                    snapshot.pop();
                    snapshot.push_clip(&rect(w * 0.5, -h, w * 0.5, h * 3.0));
                    posed(snapshot, middle, (0.0, 2.0 * out), 0.0, 1.0, draw_part);
                    snapshot.pop();
                }
                Trick::Tick => {
                    let edge = 11.0 / 24.0;
                    part(edge, 0.0, 1.0 - edge, 1.0);
                    draw(snapshot);
                    snapshot.pop();
                    posed(snapshot, (w * 0.25, h * 0.5), still, -8.0 * swing, 1.0 + 0.14 * out, |s| {
                        s.push_clip(&rect(-w, -h, w * (1.0 + edge), h * 3.0));
                        draw_part(s);
                        s.pop();
                    });
                }
            }
        }
    }
}

glib::wrapper! {
    /// O iconiță care se mișcă puțin când mouse-ul ajunge pe butonul ei. Doar desenul se
    /// transformă, deci fereastra nu se reașază.
    pub struct Icon(ObjectSubclass<icon_imp::Icon>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Icon {
    pub fn new(name: &str, size: i32) -> Self {
        let icon: Self = glib::Object::builder().property("accessible-role", gtk::AccessibleRole::Presentation).build();
        icon.imp().image.set_pixel_size(size);
        icon.set_name(name);
        icon
    }

    pub fn set_name(&self, name: &str) {
        self.imp().image.set_icon_name(Some(&format!("rm-{name}-symbolic")));
        self.imp().trick.set(trick(name));
    }

    /// Întoarsă cu 180°, din CSS; se mișcă în sensul în care arată.
    pub fn flipped(self) -> Self {
        self.imp().image.add_css_class("flip");
        if let Trick::Nudge(x, y) = self.imp().trick.get() {
            self.imp().trick.set(Trick::Nudge(-x, -y));
        }
        self
    }

    pub fn play(&self) {
        self.start(false);
    }

    /// Săritura mai puternică: steaua tocmai pusă.
    pub fn pop(&self) {
        self.start(true);
    }

    fn start(&self, strong: bool) {
        let imp = self.imp();
        let run = imp.run.get_or_init(|| {
            Fade::new(self, 1.0, glib::clone!(#[weak(rename_to = icon)] self, move |value| {
                icon.imp().at.set(value);
                icon.queue_draw();
            }))
        });
        // O trecere nouă peste buton nu taie săritura începută.
        if run.playing() && (imp.strong.get() || !strong) {
            return;
        }
        imp.strong.set(strong);
        imp.split();
        run.run(0.0, 1.0, TRICK_MS, adw::Easing::Linear);
    }
}

/// Mișcă iconița o dată la fiecare intrare a mouse-ului pe `button`.
pub fn lively(button: &impl IsA<gtk::Widget>, icon: &Icon) {
    let hover = gtk::EventControllerMotion::new();
    hover.connect_enter(glib::clone!(#[weak] icon, move |hover, _, _| {
        if hover.widget().is_some_and(|w| w.is_sensitive()) {
            icon.play();
        }
    }));
    button.add_controller(hover);
}

/// Steaua unui buton făcut cu `widgets::icon_button` tocmai s-a aprins.
pub fn pop(button: &gtk::Button) {
    if let Some(icon) = button.child().and_downcast::<Icon>() {
        icon.pop();
    }
}

// ---------------------------------------------------------------- capsula cu bula de sticlă

/// Cât lasă bula așezată până la marginea capsulei.
const INSET: f64 = 3.0;
mod capsule_imp {
    use super::*;

    #[derive(Default)]
    pub struct Capsule {
        /// Butonul de sub bulă.
        pub at: glib::WeakRef<gtk::Widget>,
        pub bubble: Bubble,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Capsule {
        const NAME: &'static str = "RimiMailCapsule";
        type Type = super::Capsule;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Capsule {
        fn constructed(&self) {
            self.parent_constructed();
            let capsule = self.obj();
            let hover = gtk::EventControllerMotion::new();
            hover.set_propagation_phase(gtk::PropagationPhase::Capture);
            hover.connect_enter(glib::clone!(#[weak] capsule, move |_, x, _| capsule.imp().aim(x)));
            hover.connect_motion(glib::clone!(#[weak] capsule, move |_, x, _| capsule.imp().aim(x)));
            hover.connect_leave(glib::clone!(#[weak] capsule, move |_| capsule.imp().leave()));
            capsule.add_controller(hover);
            bubble::touched(&*capsule, None, |capsule, touch, _, _| match touch {
                Touch::Down => Bubble::change(capsule, |body| body.hold(true)),
                Touch::Up | Touch::Cancel => Bubble::change(capsule, |body| body.hold(false)),
                Touch::Move => {}
            });
        }
    }

    impl WidgetImpl for Capsule {
        fn unmap(&self) {
            self.parent_unmap();
            self.at.set(None);
            self.bubble.reset();
        }

        /// Butoanele oprite nu mai primesc evenimente, deci nici plecarea mouse-ului.
        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            if !self.obj().is_sensitive() && self.at.upgrade().is_some() {
                self.leave();
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some((low, high)) = self.at.upgrade().and_then(|at| self.edges(&at)) {
                self.bubble.follow(low, high);
            }
            let across = self.border().map_or((0.0, 0.0), |b| (f64::from(b.y()) + INSET, f64::from(b.y() + b.height()) - INSET));
            self.bubble.draw(&*self.obj(), snapshot, across, false, Skin::Drop, |s| self.parent_snapshot(s));
        }
    }

    impl BoxImpl for Capsule {}

    impl Capsule {
        fn border(&self) -> Option<graphene::Rect> {
            self.obj().compute_bounds(&*self.obj())
        }

        /// Marginile bulei așezate sub un buton, mereu în capsulă.
        fn edges(&self, button: &gtk::Widget) -> Option<(f64, f64)> {
            let (all, own) = (self.border()?, button.compute_bounds(&*self.obj())?);
            let (low, high) = (f64::from(all.x()) + INSET, f64::from(all.x() + all.width()) - INSET);
            Some((f64::from(own.x()).max(low), f64::from(own.x() + own.width()).min(high)))
        }

        fn aim(&self, x: f64) {
            // Între două butoane rămâne la cel dinainte.
            let mut child = self.obj().first_child();
            while let Some(button) = child {
                child = button.next_sibling();
                let inside = button.is_visible()
                    && button.compute_bounds(&*self.obj()).is_some_and(|b| x >= f64::from(b.x()) && x < f64::from(b.x() + b.width()));
                if inside {
                    return if button.is_sensitive() { self.go(&button) } else { self.leave() };
                }
            }
        }

        fn go(&self, button: &gtk::Widget) {
            if self.at.upgrade().as_ref() == Some(button) {
                return;
            }
            if let Some((low, high)) = self.edges(button) {
                self.at.set(Some(button));
                Bubble::change(&*self.obj(), |body| body.go(low, high));
            }
        }

        fn leave(&self) {
            self.at.set(None);
            if self.bubble.shown() {
                Bubble::change(&*self.obj(), Body::hide);
            }
        }
    }
}

glib::wrapper! {
    /// Un șir de butoane peste care alunecă o singură bulă de sticlă. Cât se mișcă iese puțin din
    /// capsulă. Înlocuiește fundalurile de hover ale butoanelor.
    pub struct Capsule(ObjectSubclass<capsule_imp::Capsule>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Bubbly for Capsule {
    fn bubble(&self) -> &Bubble { &self.imp().bubble }
}

impl Default for Capsule {
    fn default() -> Self {
        Self::new(0)
    }
}

impl Capsule {
    pub fn new(spacing: i32) -> Self {
        glib::Object::builder().property("spacing", spacing).build()
    }
}

// ---------------------------------------------------------------- butoanele de pe un rând

/// Pe rândurile peste care mouse-ul doar trece, butoanele nu apar.
const PILL_DELAY: Duration = Duration::from_millis(60);

thread_local! {
    /// Când a dispărut ultimul grup de butoane de pe un rând.
    static LAST_PILL: Cell<Option<Instant>> = const { Cell::new(None) };
}

mod pill_imp {
    use super::*;

    pub struct Moves {
        pub show: Spring,
        pub hide: Fade,
    }

    #[derive(Default)]
    pub struct RowPill {
        pub line: super::Capsule,
        /// Cât a intrat: de la 0 la 1.
        pub at: Cell<f64>,
        pub alpha: Cell<f64>,
        pub wanted: Cell<bool>,
        pub wait: RefCell<Option<glib::SourceId>>,
        pub covered: RefCell<Vec<glib::WeakRef<gtk::Widget>>>,
        moves: OnceCell<Moves>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowPill {
        const NAME: &'static str = "RimiMailRowPill";
        type Type = super::RowPill;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for RowPill {
        fn constructed(&self) {
            self.parent_constructed();
            self.alpha.set(1.0);
            self.line.add_css_class("row-acts");
            let pill = self.obj();
            pill.add_css_class("row-pill");
            pill.set_child(Some(&Glass::new(Optics::CAPSULE, &self.line)));
            // Nu `set_visible`: ar așeza din nou toată fereastra la fiecare rând peste care trece mouse-ul.
            pill.set_child_visible(false);
        }

        fn dispose(&self) {
            self.stop_waiting();
        }
    }

    impl WidgetImpl for RowPill {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let (widget, at) = (self.obj(), self.at.get());
            let (w, h) = (f64::from(widget.width()), f64::from(widget.height()));
            posed(snapshot, (w, h / 2.0), (8.0 * (1.0 - at), 0.0), 0.0, mix(0.96, 1.0, at), |s| {
                if let Some(glass) = widget.child() {
                    widget.snapshot_child(&glass, s);
                }
            });
        }
    }

    impl BinImpl for RowPill {}

    impl RowPill {
        pub fn moves(&self) -> &Moves {
            self.moves.get_or_init(|| {
                let pill = self.obj().clone();
                let hide = Fade::new(&pill, 1.0, glib::clone!(#[weak] pill, move |value| {
                    pill.imp().alpha.set(value);
                    pill.imp().pose();
                }));
                hide.done(glib::clone!(#[weak] pill, move || {
                    if !pill.imp().wanted.get() {
                        pill.set_child_visible(false);
                    }
                }));
                let show = Spring::new(&pill, 0.0, 0.005, glib::clone!(#[weak] pill, move |value| {
                    pill.imp().at.set(value);
                    pill.imp().pose();
                }));
                Moves { show, hide }
            })
        }

        fn pose(&self) {
            let shown = (self.at.get().clamp(0.0, 1.0) * self.alpha.get()).min(1.0);
            self.obj().set_opacity(shown);
            self.obj().queue_draw();
            self.uncover(1.0 - shown);
        }

        pub fn uncover(&self, opacity: f64) {
            for widget in self.covered.borrow().iter().filter_map(glib::WeakRef::upgrade) {
                widget.set_opacity(opacity);
            }
        }

        pub fn stop_waiting(&self) {
            if let Some(wait) = self.wait.take() {
                wait.remove();
            }
        }
    }
}

glib::wrapper! {
    /// Butoanele care apar peste un rând: intră 8 px din dreapta, cu bula lor de sticlă.
    pub struct RowPill(ObjectSubclass<pill_imp::RowPill>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for RowPill {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl RowPill {
    pub fn append(&self, button: &gtk::Button) {
        self.imp().line.append(button);
    }

    /// Primul buton; următoarele se găsesc cu `next_sibling`.
    pub fn first_button(&self) -> Option<gtk::Widget> {
        self.imp().line.first_child()
    }

    /// Ce se vede sub butoane și dispare cât sunt ele acolo: data, agrafa, dosarul.
    pub fn cover(&self, widgets: &[&gtk::Widget]) {
        self.imp().covered.replace(widgets.iter().map(|w| w.downgrade()).collect());
    }

    /// Apar după o clipă, sau imediat dacă tocmai erau pe rândul vecin, și se sting în 90 ms.
    pub fn reveal(&self, on: bool) {
        let imp = self.imp();
        if imp.wanted.replace(on) == on {
            return;
        }
        imp.stop_waiting();
        if !on {
            if self.is_child_visible() {
                LAST_PILL.set(Some(Instant::now()));
                self.set_can_target(false);
                imp.moves().hide.to(0.0, 90);
            }
            return;
        }
        let near = self.is_child_visible() || LAST_PILL.get().is_some_and(|at| at.elapsed() < Duration::from_millis(150));
        if near || !enabled() {
            return self.appear();
        }
        let wait = glib::timeout_add_local_once(PILL_DELAY, glib::clone!(#[weak(rename_to = pill)] self, move || {
            pill.imp().wait.take();
            pill.appear();
        }));
        imp.wait.replace(Some(wait));
    }

    fn appear(&self) {
        let moves = self.imp().moves();
        self.set_can_target(true);
        moves.hide.jump(1.0);
        if !self.is_child_visible() {
            moves.show.jump(0.0);
            self.set_child_visible(true);
        }
        moves.show.to(1.0, Feel::SOFT);
    }

    /// Dispar imediat, când rândul primește alt mesaj.
    pub fn dismiss(&self) {
        let imp = self.imp();
        imp.stop_waiting();
        imp.wanted.set(false);
        self.set_child_visible(false);
        if imp.at.get() > 0.0 {
            imp.moves().show.jump(0.0);
        }
        imp.uncover(1.0);
    }
}

// ---------------------------------------------------------------- apariții

mod rise_imp {
    use super::*;

    #[derive(Default)]
    pub struct Rise {
        /// 0 = abia începe, 1 = la locul lui.
        pub at: Cell<f64>,
        /// De unde vine, în pixeli pe verticală.
        pub from: Cell<f64>,
        /// Pe fundalul paginii estomparea e un văl de culoarea lui, mult mai ieftin decât
        /// un strat transparent cât tot mesajul.
        pub veil: Cell<bool>,
        /// A câta apariție e cerută; doar ultima pornește.
        pub turn: Cell<u32>,
        pub last: Cell<Option<Instant>>,
        pub run: OnceCell<Fade>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Rise {
        const NAME: &'static str = "RimiMailRise";
        type Type = super::Rise;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for Rise {
        fn constructed(&self) {
            self.parent_constructed();
            self.at.set(1.0);
        }
    }

    impl WidgetImpl for Rise {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let at = self.at.get();
            if at >= 1.0 {
                return self.parent_snapshot(snapshot);
            }
            let widget = self.obj();
            snapshot.save();
            if !self.veil.get() {
                snapshot.push_opacity(at);
            }
            // Pixeli întregi: textul nu tremură și nu se redesenează cu alte margini.
            snapshot.translate(&graphene::Point::new(0.0, (self.from.get() * (1.0 - at)).round() as f32));
            self.parent_snapshot(snapshot);
            if self.veil.get() {
                // Doar peste conținut, nu peste toată pagina goală de sub el.
                let (width, height) = (widget.width(), widget.height());
                let used = widget.child().map_or(height, |c| c.measure(gtk::Orientation::Vertical, width).1.min(height));
                let top = widget.child().map_or(0, |c| c.margin_top());
                let color = crate::ui::widgets::theme_color("bg").with_alpha((1.0 - at) as f32);
                snapshot.append_color(&color, &rect(0.0, f64::from(top) - 4.0, width.into(), f64::from(used - top) + 8.0));
            } else {
                snapshot.pop();
            }
            snapshot.restore();
        }
    }

    impl BinImpl for Rise {}
}

glib::wrapper! {
    /// Conținut care apare lin: se deschide la culoare și urcă (sau coboară) câțiva pixeli.
    pub struct Rise(ObjectSubclass<rise_imp::Rise>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Rise {
    /// Pentru conținut așezat direct pe fundalul ferestrei.
    pub fn page(child: &impl IsA<gtk::Widget>) -> Self {
        let rise: Self = glib::Object::new();
        rise.set_child(Some(child));
        rise.imp().veil.set(true);
        rise.imp().from.set(6.0);
        rise
    }

    pub fn play(&self, ms: u32) {
        let run = self.imp().run.get_or_init(|| {
            Fade::new(self, 1.0, glib::clone!(#[weak(rename_to = rise)] self, move |value| {
                rise.imp().at.set(value);
                rise.queue_draw();
            }))
        });
        let turn = self.imp().turn.get() + 1;
        self.imp().turn.set(turn);
        // Cu J ținut apăsat mesajele trec unul după altul; fiecare estompat ar însemna doar pâlpâit.
        let hurried = self.imp().last.replace(Some(Instant::now())).is_some_and(|at| at.elapsed() < Duration::from_millis(220));
        if hurried || !enabled() {
            return run.jump(1.0);
        }
        run.jump(0.0);
        settled(self, 2, move |rise| {
            if let Some(run) = rise.imp().run.get().filter(|_| rise.imp().turn.get() == turn) {
                run.run(0.0, 1.0, ms, adw::Easing::EaseOutCubic);
            }
        });
    }
}

mod menu_imp {
    use super::*;

    pub struct Menu {
        material: Material,
        pub at: Cell<f64>,
        pub run: OnceCell<Fade>,
    }

    impl Default for Menu {
        fn default() -> Self {
            Self { material: Material::new(Optics::MENU), at: Cell::default(), run: OnceCell::new() }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Menu {
        const NAME: &'static str = "RimiMailMenu";
        type Type = super::Menu;
        type ParentType = gtk::Popover;
    }

    impl ObjectImpl for Menu {}

    impl WidgetImpl for Menu {
        fn map(&self) {
            self.parent_map();
            let menu = self.obj();
            let run = self.run.get_or_init(|| {
                Fade::new(&*menu, 1.0, glib::clone!(#[weak] menu, move |value| {
                    menu.imp().at.set(value);
                    menu.queue_draw();
                }))
            });
            run.run(0.0, 1.0, 140, adw::Easing::EaseOutCubic);
        }

        fn unmap(&self) {
            self.parent_unmap();
            self.material.forget();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let at = self.at.get();
            if at >= 1.0 {
                return self.whole(snapshot);
            }
            // Colțul de lângă butonul care l-a deschis, oriunde l-a pus ecranul.
            let menu = self.obj();
            let (w, h) = (f64::from(menu.width()), f64::from(menu.height()));
            let corner = menu.surface().and_downcast::<gdk::Popup>().map(|p| p.surface_anchor());
            let (x, y) = match corner {
                Some(gdk::Gravity::NorthEast) => (w, 0.0),
                Some(gdk::Gravity::SouthWest) => (0.0, h),
                Some(gdk::Gravity::SouthEast) => (w, h),
                Some(gdk::Gravity::North) => (w / 2.0, 0.0),
                Some(gdk::Gravity::South) => (w / 2.0, h),
                _ => (0.0, 0.0),
            };
            snapshot.push_opacity(at);
            posed(snapshot, (x, y), (0.0, 0.0), 0.0, mix(0.96, 1.0, at), |s| self.whole(s));
            snapshot.pop();
        }
    }

    impl Menu {
        /// Sticla, cu fereastra din spate îndoită la margini, apoi meniul.
        fn whole(&self, snapshot: &gtk::Snapshot) {
            let menu = self.obj();
            let mut inner = menu.first_child();
            while let Some(child) = inner.take_if(|w| w.css_name() != "contents") {
                inner = child.next_sibling();
            }
            if let Some((inner, area)) = inner.and_then(|w| w.compute_bounds(&*menu).map(|area| (w, area))) {
                // Pe pixelii ecranului, altfel marginea fină s-ar întinde pe doi.
                let snapped = glass::on_grid(&*menu, area);
                let (node, place) = glass::behind(&menu, &inner).unwrap_or_else(|| {
                    // Fără un loc știut, foaia curată a paginii.
                    let (node, place) = glass::page();
                    (node, graphene::Rect::new(place.x(), place.y(), area.width(), area.height()))
                });
                let place = graphene::Rect::new(place.x() + snapped.x() - area.x(), place.y() + snapped.y() - area.y(), snapped.width(), snapped.height());
                self.material.draw(&*menu, Under::Drawing(&node, place), snapped, snapshot);
            }
            self.parent_snapshot(snapshot);
        }
    }

    impl PopoverImpl for Menu {}
}

glib::wrapper! {
    /// Un meniu care crește din colțul de lângă butonul lui.
    pub struct Menu(ObjectSubclass<menu_imp::Menu>)
        @extends gtk::Popover, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::ShortcutManager;
}

impl Menu {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

thread_local! {
    /// Benzile văzute de curând: una refăcută cu același text nu mai intră încă o dată.
    static BANDS: RefCell<Vec<(String, Instant)>> = const { RefCell::new(Vec::new()) };
}

/// Învelește o bandă, ca să coboare la loc când apare prima dată. `text` o deosebește de altele; `aloud`: îl și spune
/// cititorul de ecran.
pub fn arrive(band: &gtk::Box, text: &str, aloud: bool) -> Rise {
    let rise: Rise = glib::Object::new();
    rise.set_child(Some(band));
    rise.imp().from.set(-8.0);
    let key = text.to_owned();
    rise.connect_map(glib::clone!(#[strong] key, move |rise| {
        let now = Instant::now();
        let again = BANDS.with_borrow_mut(|bands| {
            bands.retain(|(_, at)| now.duration_since(*at) < Duration::from_millis(400));
            bands.iter().any(|(text, _)| *text == key)
        });
        if !again {
            rise.play(180);
            if aloud {
                widgets::say(rise, &key);
            }
        }
    }));
    rise.connect_unmap(move |_| BANDS.with_borrow_mut(|bands| bands.push((key.clone(), Instant::now()))));
    rise
}

/// În câte milisecunde se desface un grup.
pub const FOLD: u32 = 200;

/// Un grup care se strânge și se desface pe înălțime.
pub fn fold(child: &impl IsA<gtk::Widget>, open: bool) -> gtk::Revealer {
    gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(FOLD)
        .reveal_child(open)
        .child(child)
        .build()
}

thread_local! {
    /// Ce mesaje apăreau ca necitite. Lista poate pune un mesaj abia citit pe alt rând, deci
    /// rândul nu știe singur că punctul tocmai s-a stins.
    static UNREAD: RefCell<HashSet<i64>> = RefCell::default();
}

/// Punctul de necitit al mesajului `id`; dacă tocmai a fost citit, se micșorează până dispare.
pub fn show_unread(dot: &impl IsA<gtk::Widget>, id: i64, unread: bool) {
    let dot = dot.upcast_ref::<gtk::Widget>();
    let was = UNREAD.with_borrow_mut(|ids| {
        if !unread {
            return ids.remove(&id);
        }
        if ids.len() > 5000 {
            ids.clear();
        }
        ids.insert(id);
        false
    });
    let going = dot.has_css_class("leaving");
    if !unread && going && !was {
        // Rândul s-a refăcut cât punctul încă se stinge.
        return;
    }
    dot.remove_css_class("gone");
    dot.remove_css_class("leaving");
    if !was || !enabled() {
        return dot.set_visible(unread);
    }
    dot.set_visible(true);
    dot.add_css_class("leaving");
    // Întâi un cadru cu punctul întreg, ca tranziția să aibă de unde porni.
    let started = Cell::new(None::<i64>);
    dot.add_tick_callback(move |dot, clock| {
        if !dot.has_css_class("leaving") {
            return glib::ControlFlow::Break;
        }
        let from = started.get().unwrap_or(clock.frame_time());
        if started.replace(Some(from)).is_some() {
            dot.add_css_class("gone");
        }
        if clock.frame_time() - from < 190_000 {
            return glib::ControlFlow::Continue;
        }
        dot.set_visible(false);
        dot.remove_css_class("leaving");
        dot.remove_css_class("gone");
        glib::ControlFlow::Break
    });
}

// ---------------------------------------------------------------- numere

mod counter_imp {
    use super::*;

    #[derive(Default)]
    pub struct Counter {
        pub label: gtk::Label,
        pub number: Cell<u32>,
        /// Ultimul desen, ca numărul vechi să poată pleca după ce eticheta s-a schimbat.
        pub drawn: RefCell<Option<gsk::RenderNode>>,
        pub old: RefCell<Option<gsk::RenderNode>>,
        pub up: Cell<bool>,
        pub at: Cell<f64>,
        pub run: OnceCell<Fade>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Counter {
        const NAME: &'static str = "RimiMailCounter";
        type Type = super::Counter;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for Counter {
        fn constructed(&self) {
            self.parent_constructed();
            self.at.set(1.0);
            self.label.set_parent(&*self.obj());
        }

        fn dispose(&self) {
            self.label.unparent();
        }
    }

    impl WidgetImpl for Counter {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let own = gtk::Snapshot::new();
            widget.snapshot_child(&self.label, &own);
            let node = own.to_node();
            self.drawn.replace(node.clone());
            let at = self.at.get();
            let Some(node) = node else { return };
            if at >= 1.0 {
                return snapshot.append_node(&node);
            }
            let way = if self.up.get() { 1.0 } else { -1.0 };
            let show = |node: &gsk::RenderNode, y: f64, alpha: f64| {
                snapshot.push_opacity(alpha.clamp(0.0, 1.0));
                snapshot.save();
                snapshot.translate(&graphene::Point::new(0.0, y as f32));
                snapshot.append_node(node);
                snapshot.restore();
                snapshot.pop();
            };
            if let Some(old) = &*self.old.borrow() {
                show(old, -7.0 * way * at, 1.0 - 1.6 * at);
            }
            show(&node, 7.0 * way * (1.0 - at), at);
        }

        fn unmap(&self) {
            self.parent_unmap();
            self.old.take();
            self.drawn.take();
        }
    }
}

glib::wrapper! {
    /// Un număr care, când se schimbă, se rostogolește puțin în sus sau în jos.
    pub struct Counter(ObjectSubclass<counter_imp::Counter>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Counter {
    pub fn new(classes: &[&str]) -> Self {
        let counter: Self = glib::Object::new();
        counter.imp().label.set_css_classes(classes);
        counter.set_visible(false);
        counter
    }

    /// Numărul din dreapta unui dosar; la 0 nu se vede nimic.
    pub fn set(&self, n: u32) {
        let text = if n > 999 { "999+".to_owned() } else { n.to_string() };
        let before = self.imp().number.replace(n);
        self.set_visible(n > 0);
        self.set_text(&text, n > before);
    }

    /// `up`: textul nou vine de jos în sus.
    pub fn set_text(&self, text: &str, up: bool) {
        let imp = self.imp();
        if imp.label.text() == text {
            return;
        }
        let old = imp.drawn.borrow().clone().filter(|_| self.is_mapped() && enabled());
        imp.label.set_text(text);
        if old.is_none() {
            return;
        }
        imp.old.replace(old);
        imp.up.set(up);
        let run = imp.run.get_or_init(|| {
            let run = Fade::new(self, 1.0, glib::clone!(#[weak(rename_to = counter)] self, move |value| {
                counter.imp().at.set(value);
                counter.queue_draw();
            }));
            run.done(glib::clone!(#[weak(rename_to = counter)] self, move || {
                counter.imp().old.take();
            }));
            run
        });
        run.run(0.0, 1.0, 200, adw::Easing::EaseOutCubic);
    }
}

// ---------------------------------------------------------------- lista

/// Peste atâtea rânduri plecate de pe ecran, lista se schimbă dintr-odată.
const MOST_LEAVING: usize = 20;

/// Un rând sau un titlu de grup de pe ecran.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    key: u64,
    y: f64,
    height: f64,
}

/// O bucată de listă care se mișcă întreagă: de unde până unde e acum și unde era sus.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Block {
    old: f64,
    new: f64,
    height: f64,
}

/// Rândurile care au rămas, grupate după cât s-au mutat, în ordinea de acum.
fn blocks(before: &[Place], after: &[Place]) -> Vec<Block> {
    let old: HashMap<u64, f64> = before.iter().map(|p| (p.key, p.y)).collect();
    let mut blocks: Vec<Block> = Vec::new();
    for place in after {
        let Some(&was) = old.get(&place.key) else { continue };
        match blocks.last_mut() {
            Some(last) if (last.new + last.height - place.y).abs() < 1.0 && (last.old + last.height - was).abs() < 1.0 => {
                last.height += place.height;
            }
            // O listă cu altă ordine nu se poate mișca pe bucăți.
            Some(last) if was < last.old + last.height - 1.0 => return Vec::new(),
            _ => blocks.push(Block { old: was, new: place.y, height: place.height }),
        }
    }
    blocks
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Change {
    #[default]
    None,
    /// Altă listă: cea veche se topește în cea nouă.
    Melt,
    /// Aceeași listă, cu rânduri plecate sau venite.
    Shift,
}

type Key = Box<dyn Fn(&gtk::Widget) -> Option<u64>>;

/// Cât iese un card în jurul rândurilor lui; la fel în style.css.
const CARD_PAD: f32 = 5.0;
/// Marginea de deasupra titlului unui card; la fel în style.css.
const CARD_GAP: f64 = 19.0;

mod stage_imp {
    use super::*;
    use crate::ui::widgets;

    #[derive(Default)]
    pub struct ListStage {
        pub list: glib::WeakRef<gtk::ListView>,
        pub key: OnceCell<Key>,
        pub change: Cell<Change>,
        /// Desenul de dinainte ține loc până se așază lista nouă.
        pub waiting: Cell<bool>,
        pub drawn: RefCell<Option<gsk::RenderNode>>,
        /// Cât ține mișcarea, lista e două desene; fără placă video, două poze (vezi `picture`).
        pub old: RefCell<Option<gsk::RenderNode>>,
        pub new: RefCell<Option<(gsk::RenderNode, gsk::RenderNode)>>,
        pub before: RefCell<Vec<Place>>,
        pub at: Cell<f64>,
        pub run: OnceCell<Fade>,
        /// Fiecare titlu, cu rândurile de sub el, stă pe un card.
        pub cards: Cell<bool>,
        /// Titlurile de secțiune. Cardurile nu le au: goale, tot ar costa câte un cadru pierdut la derulare.
        pub headers: RefCell<Option<gtk::ListItemFactory>>,
    }

    /// O poză primește de fiecare dată un desen al ei: același de două ori într-un cadru oprește broadway.
    fn paste(snapshot: &gtk::Snapshot, drawing: &gsk::RenderNode) {
        match drawing.downcast_ref::<gsk::TextureNode>() {
            Some(picture) => snapshot.append_texture(&picture.texture(), &picture.bounds()),
            None => snapshot.append_node(drawing),
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ListStage {
        const NAME: &'static str = "RimiMailListStage";
        type Type = super::ListStage;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for ListStage {}

    impl WidgetImpl for ListStage {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let own = gtk::Snapshot::new();
            if self.cards.get() {
                self.draw_cards(&own);
            }
            self.parent_snapshot(&own);
            let node = own.to_node();
            self.drawn.replace(node.clone());
            let old = self.old.borrow().clone();
            let (Some(node), Some(old)) = (&node, old.filter(|_| self.change.get() != Change::None)) else {
                if let Some(node) = &node {
                    snapshot.append_node(node);
                }
                return;
            };
            if self.waiting.get() {
                return paste(snapshot, &old);
            }
            let fresh = self.new.borrow().as_ref().is_some_and(|(of, _)| of.as_ptr() == node.as_ptr());
            if !fresh {
                self.new.replace(self.picture(node).map(|picture| (node.clone(), picture)));
            }
            let Some((_, new)) = self.new.borrow().clone() else { return snapshot.append_node(node) };
            let at = self.at.get();
            if self.change.get() == Change::Shift {
                return self.draw_shift(snapshot, &old, &new, at);
            }
            snapshot.push_opacity(1.0 - at);
            paste(snapshot, &old);
            snapshot.pop();
            snapshot.push_opacity(at);
            paste(snapshot, &new);
            snapshot.pop();
        }

        fn unmap(&self) {
            self.parent_unmap();
            self.finish();
            self.drawn.take();
        }
    }

    impl BinImpl for ListStage {}

    impl ListStage {
        /// Cardurile, sub rânduri. Unul ține de la titlul lui la următorul; din cel ieșit din ecran se văd doar
        /// laturile.
        fn draw_cards(&self, snapshot: &gtk::Snapshot) {
            const BEYOND: f32 = 80.0;
            let stage = self.obj();
            let Some(list) = self.list.upgrade().filter(|list| list.is_mapped()) else { return };
            let first = list.first_child();
            let mut rows: Vec<(graphene::Rect, bool)> = std::iter::successors(first, |child| child.next_sibling())
                .filter(|child| child.is_mapped())
                .filter_map(|child| Some((child.compute_bounds(&*stage)?, child.has_css_class("card-top"))))
                .collect();
            rows.sort_by(|a, b| a.0.y().total_cmp(&b.0.y()));
            let bottom = stage.height() as f32;
            let strong = adw::StyleManager::default().is_high_contrast();
            let line = if strong { widgets::theme_color("ink").with_alpha(0.6) } else { widgets::theme_color("card-line") };
            let fill = widgets::theme_color("card");
            for card in rows.chunk_by(|_, next| !next.1) {
                let (top, end) = (&card[0].0, &card[card.len() - 1].0);
                let y = top.y() - if card[0].1 { CARD_PAD } else { BEYOND };
                let low = end.y() + end.height();
                let low = low + if low >= bottom { BEYOND } else { CARD_PAD };
                let shape = gsk::RoundedRect::from_rect(graphene::Rect::new(top.x() - CARD_PAD, y, top.width() + 2.0 * CARD_PAD, low - y), 18.0);
                snapshot.push_rounded_clip(&shape);
                snapshot.append_color(&fill, shape.bounds());
                snapshot.pop();
                snapshot.append_border(&shape, &[1.0; 4], &[line; 4]);
            }
        }

        pub fn finish(&self) {
            self.change.set(Change::None);
            self.waiting.set(false);
            self.old.take();
            self.new.take();
            self.before.take();
        }

        /// Placa video desenează din nou textul fără efort. Cu Cairo ar costa la fiecare cadru, deci lista
        /// devine o imagine la rezoluția ecranului.
        pub fn picture(&self, node: &gsk::RenderNode) -> Option<gsk::RenderNode> {
            let stage = self.obj();
            if glass::on_card(&*stage) {
                return Some(node.clone());
            }
            let scale = stage.native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
            let size = |v: i32| (f64::from(v) * scale).round() as i32;
            let (w, h) = (size(stage.width()), size(stage.height()));
            let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
            {
                let cr = cairo::Context::new(&surface).ok()?;
                cr.scale(f64::from(w) / f64::from(stage.width()), f64::from(h) / f64::from(stage.height()));
                node.draw(&cr);
            }
            surface.flush();
            let stride = surface.stride() as usize;
            let bytes = glib::Bytes::from(&*surface.data().ok()?);
            let format = if cfg!(target_endian = "little") { gdk::MemoryFormat::B8g8r8a8Premultiplied } else { gdk::MemoryFormat::A8r8g8b8Premultiplied };
            let texture = gdk::MemoryTexture::new(w, h, format, &bytes, stride);
            Some(gsk::TextureNode::new(&texture, &rect(0.0, 0.0, stage.width().into(), stage.height().into())).upcast())
        }

        /// Rândurile de pe ecran, de sus în jos.
        pub fn places(&self) -> Vec<Place> {
            let (stage, Some(list), Some(key)) = (self.obj(), self.list.upgrade(), self.key.get()) else { return Vec::new() };
            if !list.is_mapped() {
                return Vec::new();
            }
            let mut places = Vec::new();
            let mut child = list.first_child();
            while let Some(row) = child {
                child = row.next_sibling();
                let bounds = row.compute_bounds(&*stage).filter(|_| row.is_mapped());
                if let (Some(b), Some(key)) = (bounds, key(&row))
                    && b.y() + b.height() > 0.0
                    && b.y() < stage.height() as f32
                {
                    // Un card se mișcă împreună cu spațiul de deasupra lui.
                    let gap = if row.has_css_class("card-top") { CARD_GAP } else { 0.0 };
                    places.push(Place { key, y: f64::from(b.y()) - gap, height: f64::from(b.height()) + gap });
                }
            }
            places.sort_by(|a, b| a.y.total_cmp(&b.y));
            if let Some(last) = places.last_mut().filter(|_| self.cards.get()) {
                last.height += f64::from(CARD_PAD); // marginea de jos a ultimului card
            }
            places
        }

        /// Fiecare bucată alunecă la locul ei; între ele, ce pleacă se strânge și ce vine se desface.
        fn draw_shift(&self, snapshot: &gtk::Snapshot, old: &gsk::RenderNode, new: &gsk::RenderNode, at: f64) {
            let (w, h) = (f64::from(self.obj().width()), f64::from(self.obj().height()));
            let after = self.places();
            let moved = blocks(&self.before.borrow(), &after);
            let end = after.last().map_or(0.0, |p| p.y + p.height);
            let band = |picture: &gsk::RenderNode, top: f64, bottom: f64, by: f64, alpha: f64| {
                let (top, bottom) = (top.max(0.0), bottom.min(h));
                if bottom - top < 0.5 || alpha <= 0.01 {
                    return;
                }
                snapshot.push_clip(&rect(0.0, top, w, bottom - top));
                if alpha < 1.0 {
                    snapshot.push_opacity(alpha);
                }
                snapshot.save();
                snapshot.translate(&graphene::Point::new(0.0, by as f32));
                paste(snapshot, picture);
                snapshot.restore();
                if alpha < 1.0 {
                    snapshot.pop();
                }
                snapshot.pop();
            };
            let (mut old_end, mut new_end, mut now_end) = (0.0, 0.0, 0.0);
            for (i, block) in moved.iter().enumerate() {
                let top = mix(block.old, block.new, at).round();
                // Golul de deasupra bucății.
                if block.old - old_end > 1.0 {
                    band(old, now_end, top, now_end - old_end, 1.0 - at);
                }
                if block.new - new_end > 1.0 {
                    band(new, now_end, top, top - block.new, at);
                }
                let last = i + 1 == moved.len();
                // Sub ultima bucată vin rânduri care erau sub marginea ecranului.
                let height = if last { (end - block.new).max(block.height) } else { block.height };
                band(new, top, top + height, top - block.new, 1.0);
                // Când lista coboară, rândurile ieșite pe jos se mai văd doar în poza veche.
                if last && block.new > top {
                    band(old, (h + top - block.new).max(top), h, top - block.old, 1.0);
                }
                (old_end, new_end, now_end) = (block.old + block.height, block.new + block.height, top + height);
            }
            // Ultimele rânduri ale unei liste scurte.
            band(old, now_end, h, now_end - old_end, 1.0 - at);
        }
    }
}

glib::wrapper! {
    /// Învelește lista de mesaje și îi desenează schimbările: rândurile plecate se strâng, cele noi
    /// se desfac, iar altă listă se topește peste cea veche. Lista de sub ea e deja cea nouă.
    pub struct ListStage(ObjectSubclass<stage_imp::ListStage>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl ListStage {
    pub fn new(child: &impl IsA<gtk::Widget>) -> Self {
        let stage: Self = glib::Object::new();
        stage.imp().at.set(1.0);
        stage.set_child(Some(child));
        stage
    }

    /// `key` recunoaște un copil al listei (rând sau titlu de grup) și după ce lista s-a schimbat.
    pub fn follow(&self, list: &gtk::ListView, key: impl Fn(&gtk::Widget) -> Option<u64> + 'static) {
        self.imp().list.set(Some(list));
        self.imp().headers.replace(list.header_factory());
        let _ = self.imp().key.set(Box::new(key));
    }

    /// Rândurile stau pe carduri?
    pub fn set_cards(&self, on: bool) {
        if self.imp().cards.replace(on) != on {
            if let Some(list) = self.imp().list.upgrade() {
                if on { list.add_css_class("cards") } else { list.remove_css_class("cards") }
            }
            self.queue_draw();
        }
    }

    /// Pune sau scoate titlurile de secțiune. Doar cât lista nu are model: cu rânduri în ea, GTK se încurcă.
    pub fn fit_headers(&self) {
        if let Some(list) = self.imp().list.upgrade() {
            list.set_header_factory(self.imp().headers.borrow().as_ref().filter(|_| !self.imp().cards.get()));
        }
    }

    /// Se cheamă chiar înainte ca lista să primească alte mesaje din alt dosar sau altă căutare.
    pub fn melt(&self) {
        self.begin(Change::Melt);
    }

    /// Se cheamă chiar înainte ca din aceeași listă să plece sau să vină rânduri.
    pub fn shift(&self) {
        self.begin(Change::Shift);
    }

    fn begin(&self, change: Change) {
        let imp = self.imp();
        // Două schimbări la rând fac o singură mișcare, de la desenul dinaintea primeia.
        if imp.waiting.get() {
            if change == Change::Melt {
                imp.change.set(change);
            }
            return;
        }
        let drawn = imp.drawn.borrow().clone().filter(|_| self.is_mapped() && enabled());
        let Some(old) = drawn.and_then(|node| imp.picture(&node)) else { return imp.finish() };
        imp.before.replace(if change == Change::Shift { imp.places() } else { Vec::new() });
        imp.old.replace(Some(old));
        imp.new.take();
        imp.change.set(change);
        imp.waiting.set(true);
        self.queue_draw();
        // Prima bătaie vine înainte de așezarea listei noi, a doua după.
        let beats = Cell::new(0);
        self.add_tick_callback(move |stage, _| {
            beats.set(beats.get() + 1);
            // Altă listă își găsește începutul abia la a treia.
            if beats.get() < if stage.imp().change.get() == Change::Melt { 3 } else { 2 } {
                return glib::ControlFlow::Continue;
            }
            stage.play();
            glib::ControlFlow::Break
        });
    }

    fn play(&self) {
        let imp = self.imp();
        if !imp.waiting.replace(false) {
            return;
        }
        if imp.change.get() == Change::Shift {
            let after = imp.places();
            let kept = blocks(&imp.before.borrow(), &after);
            let stays = |p: &&Place| after.iter().any(|a| a.key == p.key);
            let left = imp.before.borrow().iter().filter(|p| !stays(p)).count();
            let still = kept.len() == 1 && kept[0].old == kept[0].new && left == 0 && after.len() == imp.before.borrow().len();
            if still || left > MOST_LEAVING {
                imp.finish();
                return self.queue_draw();
            }
            if kept.is_empty() {
                imp.change.set(Change::Melt);
            }
        }
        let run = imp.run.get_or_init(|| {
            let run = Fade::new(self, 1.0, glib::clone!(#[weak(rename_to = stage)] self, move |value| {
                stage.imp().at.set(value);
                stage.queue_draw();
            }));
            run.done(glib::clone!(#[weak(rename_to = stage)] self, move || {
                if !stage.imp().waiting.get() {
                    stage.imp().finish();
                    stage.queue_draw();
                }
            }));
            run
        });
        let (ms, easing) = if imp.change.get() == Change::Shift { (180, adw::Easing::EaseOutCubic) } else { (120, adw::Easing::Linear) };
        run.run(0.0, 1.0, ms, easing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(rows: &[(u64, f64)]) -> Vec<Place> {
        rows.iter().map(|&(key, y)| Place { key, y, height: 72.0 }).collect()
    }

    #[test]
    fn rows_that_stay_move_in_whole_blocks() {
        let before = places(&[(1, 0.0), (2, 72.0), (3, 144.0), (4, 216.0), (5, 288.0)]);
        // 2 și 4 au plecat, 6 a urcat de sub marginea ecranului.
        let after = places(&[(1, 0.0), (3, 72.0), (5, 144.0), (6, 216.0)]);
        let block = |old, new, rows: f64| Block { old, new, height: 72.0 * rows };
        assert_eq!(blocks(&before, &after), [block(0.0, 0.0, 1.0), block(144.0, 72.0, 1.0), block(288.0, 144.0, 1.0)]);
        // Un mesaj nou deasupra.
        let after = places(&[(9, 0.0), (1, 72.0), (2, 144.0), (3, 216.0)]);
        assert_eq!(blocks(&before, &after), [block(0.0, 72.0, 3.0)]);
        // Altă ordine sau altă listă: fără mișcare pe bucăți.
        assert!(blocks(&before, &places(&[(3, 0.0), (1, 72.0)])).is_empty());
        assert!(blocks(&before, &places(&[(7, 0.0), (8, 72.0)])).is_empty());
    }

    #[test]
    fn every_icon_ends_where_it_started() {
        // Rotirile rămân la unghiul final, deci desenul trebuie să arate la fel acolo.
        for (name, angle) in [("x", 90.0), ("plus", 90.0), ("refresh-cw", 180.0), ("settings", 60.0)] {
            assert!(trick(name) == Trick::Turn(angle));
        }
        assert!(trick("necunoscut") == Trick::Swell);
    }
    #[test]
    fn a_wheel_step_glides_and_arrives() {
        let (mut at, mut frames, mut before) = (0.0, 0, 0.0);
        while at != 100.0 {
            let next = glided(at, 100.0, 1.0 / 60.0);
            assert!(next > at && next <= 100.0);
            if frames > 0 {
                assert!(next - at <= before + 0.5); // doar încetinește, afară de ultima jumătate de pixel
            }
            (before, at, frames) = (next - at, next, frames + 1);
        }
        assert!((10..20).contains(&frames), "{frames}");
        // Același drum la orice frecvență a ecranului.
        let fast = (0..4).fold(0.0, |at, _| glided(at, 100.0, 1.0 / 240.0));
        assert!((fast - glided(0.0, 100.0, 1.0 / 60.0)).abs() < 1e-9);
    }
}
