//! Panoul de sub „Inbox”: felurile listei, fiecare cu un desen mic. E din sticlă, deci stă în fereastră,
//! nu într-un meniu al sistemului, prin care nu s-ar vedea lista.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk};

use super::glass::{Glass, GlassHost, Optics};
use super::motion::Fade;
use super::widgets;
use crate::i18n;
use crate::settings::ListLook;

pub struct Choice {
    pub look: ListLook,
    pub name: &'static str,
    /// Pe scurt, ce face.
    about: &'static str,
    /// Cum se spune sub titlu, unde e loc.
    pub long: &'static str,
}

/// Felurile listei, în ordinea din `ListLook`. Textele se citesc cu `i18n::of`.
pub const LOOKS: [Choice; 3] = [
    Choice { look: ListLook::Simple, name: mark!("Simplă"), about: mark!("Pe zile"), long: mark!("Listă simplă") },
    Choice { look: ListLook::Smart, name: mark!("Inteligentă"), about: mark!("Pe grupuri"), long: mark!("Listă inteligentă") },
    Choice { look: ListLook::Cards, name: mark!("Carduri"), about: mark!("Pe categorii"), long: mark!("Carduri") },
];

const SIZE: (f32, f32) = (96.0, 118.0);
/// Lățimea panoului, din `SIZE` și din spațiile din style.css. Măsurat, ar da uneori lățimea de data trecută.
const WIDTH: i32 = 388;
/// Cât rămâne liber până la marginea ferestrei.
const EDGE: i32 = 8;
/// Cât iese bifa sub desen.
const BADGE: f32 = 9.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Sketch {
        pub look: Cell<ListLook>,
        pub chosen: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Sketch {
        const NAME: &'static str = "RimiMailSketch";
        type Type = super::Sketch;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Sketch {}

    impl WidgetImpl for Sketch {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let size = if orientation == gtk::Orientation::Horizontal { SIZE.0 } else { SIZE.1 + BADGE } as i32;
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let chosen = self.chosen.get();
            let (paper, ink, accent) = (widgets::theme_color("bg"), widgets::theme_color("ink"), widgets::theme_color("accent-ink"));
            let all = graphene::Rect::new(0.0, 0.0, SIZE.0, SIZE.1);
            let sheet = gsk::RoundedRect::from_rect(all, 16.0);
            fill(snapshot, &sheet, &paper.with_alpha(0.82));
            let line = |x: f32, y: f32, w: f32, h: f32, color: &gdk::RGBA| fill(snapshot, &gsk::RoundedRect::from_rect(graphene::Rect::new(x, y, w, h), h / 2.0), color);
            let (dark, pale) = (ink.with_alpha(0.62), ink.with_alpha(0.24));
            // Un mesaj: punctul de necitit sau pata expeditorului, numele, subiectul și începutul lui.
            let mail = |y: f32, mark: Option<&gdk::RGBA>, faded: bool, long: f32| {
                let (dark, pale) = if faded { (ink.with_alpha(0.26), ink.with_alpha(0.12)) } else { (dark, pale) };
                line(12.0, y + 2.5, 5.0, 5.0, mark.unwrap_or(&pale));
                line(23.0, y, 20.0 + long / 3.0, 2.5, &dark);
                line(23.0, y + 5.0, 34.0 + long, 2.0, &pale);
            };
            let mark = if chosen { accent } else { dark };
            let tint = |color: &str| if chosen { gdk::RGBA::parse(color).unwrap_or(ink) } else { dark };
            match self.look.get() {
                ListLook::Cards => {
                    for (y, name, color) in [(8.0, "rm-user-symbolic", "#1b74e6"), (42.0, "rm-bell-symbolic", "#1f8a4c"), (76.0, "rm-newspaper-symbolic", "#e8590c")] {
                        let card = gsk::RoundedRect::from_rect(graphene::Rect::new(8.0, y, SIZE.0 - 16.0, 31.0), 7.0);
                        fill(snapshot, &card, &ink.with_alpha(0.05));
                        snapshot.append_border(&card, &[0.75; 4], &[ink.with_alpha(0.16); 4]);
                        self.icon(snapshot, name, (12.0, y + 3.0), 9.0, &tint(color));
                        line(24.0, y + 6.0, 24.0, 2.5, &dark);
                        line(24.0, y + 15.5, 48.0, 2.0, &pale);
                        line(24.0, y + 22.5, 38.0, 2.0, &pale);
                    }
                }
                ListLook::Smart => {
                mail(12.0, Some(&mark), false, 16.0);
                mail(26.0, Some(&mark), false, 6.0);
                for (y, name, color) in [(41.0, "rm-bell-symbolic", "#1f8a4c"), (61.0, "rm-newspaper-symbolic", "#e8590c")] {
                    let color = tint(color);
                    fill(snapshot, &gsk::RoundedRect::from_rect(graphene::Rect::new(7.0, y - 1.0, SIZE.0 - 14.0, 16.0), 5.0), &color.with_alpha(0.13));
                    self.icon(snapshot, name, (10.0, y + 2.0), 10.0, &color);
                    line(23.0, y + 3.0, 26.0, 2.5, &dark);
                    line(23.0, y + 8.5, 50.0, 2.0, &pale);
                }
                mail(82.0, None, true, 10.0);
                mail(96.0, None, true, 18.0);
                }
                ListLook::Simple => {
                for (i, long) in [14.0, 4.0, 20.0].into_iter().enumerate() {
                    mail(19.0 + 13.0 * i as f32, Some(if i == 0 { &mark } else { &pale }), false, long);
                }
                for (i, long) in [8.0, 18.0, 2.0].into_iter().enumerate() {
                    mail(68.0 + 13.0 * i as f32, None, false, long);
                }
                // Numele zilelor.
                line(12.0, 11.0, 14.0, 2.5, &pale);
                line(12.0, 60.0, 18.0, 2.5, &pale);
                }
            }
            let (width, color) = if chosen { (2.5, accent) } else { (1.0, ink.with_alpha(0.16)) };
            snapshot.append_border(&sheet, &[width; 4], &[color; 4]);
            if chosen {
                let (x, y, r) = (SIZE.0 / 2.0, SIZE.1 - 1.0, 10.0);
                let disc = |r: f32| gsk::RoundedRect::from_rect(graphene::Rect::new(x - r, y - r, 2.0 * r, 2.0 * r), r);
                fill(snapshot, &disc(r), &accent);
                snapshot.append_border(&gsk::RoundedRect::from_rect(*disc(r).bounds(), r - 1.0), &[1.5; 4], &[paper; 4]);
                self.icon(snapshot, "rm-check-symbolic", (x - 6.0, y - 6.0), 12.0, &paper);
            }
        }
    }

    impl Sketch {
        fn icon(&self, snapshot: &gtk::Snapshot, name: &str, (x, y): (f32, f32), size: f64, color: &gdk::RGBA) {
            let widget = self.obj();
            let theme = gtk::IconTheme::for_display(&widget.display());
            let icon = theme.lookup_icon(name, &[], size as i32, widget.scale_factor(), gtk::TextDirection::Ltr, gtk::IconLookupFlags::FORCE_SYMBOLIC);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(x, y));
            icon.snapshot_symbolic(snapshot, size, size, &[*color; 4]);
            snapshot.restore();
        }
    }
}

fn fill(snapshot: &gtk::Snapshot, shape: &gsk::RoundedRect, color: &gdk::RGBA) {
    snapshot.push_rounded_clip(shape);
    snapshot.append_color(color, shape.bounds());
    snapshot.pop();
}

glib::wrapper! {
    /// O listă desenată în mic.
    pub struct Sketch(ObjectSubclass<imp::Sketch>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

type Chosen = Box<dyn Fn(ListLook)>;

pub struct ListChoice {
    glass: Glass,
    cards: Vec<(gtk::ToggleButton, Sketch)>,
    open: Cell<bool>,
    fade: Fade,
    /// Unde se întoarce focusul.
    back: glib::WeakRef<gtk::Widget>,
    chosen: RefCell<Option<Chosen>>,
}

impl ListChoice {
    /// Panoul, ascuns, deasupra a tot ce e în `host`.
    pub fn new(host: &GlassHost, window: &impl IsA<gtk::Window>) -> Rc<Self> {
        let line = widgets::row(12);
        line.add_css_class("looks");
        line.set_accessible_role(gtk::AccessibleRole::RadioGroup);
        line.update_property(&[gtk::accessible::Property::Label(tr!("Felul listei"))]);
        let mut cards: Vec<(gtk::ToggleButton, Sketch)> = Vec::new();
        for choice in &LOOKS {
            let sketch: Sketch = glib::Object::new();
            sketch.imp().look.set(choice.look);
            sketch.set_halign(gtk::Align::Center);
            let words = widgets::column(0);
            for (text, classes) in [(i18n::of(choice.name), &["t-sender"][..]), (i18n::of(choice.about), &["t-meta", "ink-3"][..])] {
                let label = widgets::label(text, classes);
                label.set_xalign(0.5);
                words.append(&label);
            }
            let content = widgets::column(4);
            content.append(&sketch);
            content.append(&words);
            let card = gtk::ToggleButton::builder().child(&content).css_classes(["rm", "look"]).accessible_role(gtk::AccessibleRole::Radio).build();
            card.set_group(cards.first().map(|(card, _)| card));
            line.append(&card);
            cards.push((card, sketch));
        }
        let glass = Glass::new(Optics::SHEET, &line);
        glass.set_halign(gtk::Align::Start);
        glass.set_valign(gtk::Align::Start);
        glass.set_visible(false);
        host.add_glass(&glass);
        let fade = Fade::new(&glass, 0.0, glib::clone!(#[weak] glass, move |value| glass.set_opacity(value)));
        let this = Rc::new(Self { glass, cards, open: Cell::default(), fade, back: glib::WeakRef::new(), chosen: RefCell::default() });
        this.fade.done(glib::clone!(#[weak] this, move || {
            if !this.open.get() {
                this.glass.set_visible(false);
            }
        }));
        for (at, (card, _)) in this.cards.iter().enumerate() {
            card.connect_clicked(glib::clone!(#[weak] this, move |_| {
                this.mark(at);
                // Întâi focusul: rândul de unde a plecat nu mai există după ce lista se reface.
                this.give_back();
                if let Some(chosen) = &*this.chosen.borrow() {
                    chosen(LOOKS[at].look);
                }
                // O clipă, ca să se vadă ce s-a ales.
                glib::timeout_add_local_once(std::time::Duration::from_millis(180), glib::clone!(#[weak] this, move || this.close()));
            }));
        }
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(#[weak] this, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            let (now, count) = (this.cards.iter().position(|(card, _)| card.has_focus()).unwrap_or(0), this.cards.len());
            let next = match key {
                gdk::Key::Left | gdk::Key::Up => now.saturating_sub(1),
                gdk::Key::Right | gdk::Key::Down => (now + 1).min(count - 1),
                // Tab rămâne în panou, ca într-un meniu.
                gdk::Key::Tab => (now + 1) % count,
                gdk::Key::ISO_Left_Tab => (now + count - 1) % count,
                _ => return glib::Propagation::Proceed,
            };
            this.cards[next].0.grab_focus();
            glib::Propagation::Stop
        }));
        this.glass.add_controller(keys);
        // Un clic în altă parte doar îl închide, ca la orice meniu.
        let outside = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        outside.connect_pressed(glib::clone!(#[weak] this, move |click, _, x, y| {
            let Some(window) = click.widget().filter(|_| this.open.get()) else { return };
            let inside = this.glass.compute_bounds(&window).is_some_and(|b| b.contains_point(&graphene::Point::new(x as f32, y as f32)));
            if !inside {
                click.set_state(gtk::EventSequenceState::Claimed);
                this.close();
            }
        }));
        window.as_ref().add_controller(outside);
        this
    }

    pub fn connect_chosen(&self, run: impl Fn(ListLook) + 'static) {
        self.chosen.replace(Some(Box::new(run)));
    }

    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    fn mark(&self, chosen: usize) {
        for (at, (card, sketch)) in self.cards.iter().enumerate() {
            let on = at == chosen;
            card.set_active(on);
            card.update_state(&[gtk::accessible::State::Checked(if on { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False })]);
            sketch.imp().chosen.set(on);
            sketch.queue_draw();
        }
    }

    /// Îl deschide sub `under`, cu varianta de acum încadrată.
    pub fn show(&self, under: &impl IsA<gtk::Widget>, look: ListLook) {
        let chosen = look as usize;
        let Some(host) = self.glass.parent() else { return };
        let Some(place) = under.compute_bounds(&host) else { return };
        self.mark(chosen);
        self.back.set(host.root().and_then(|root| root.focus()).as_ref());
        self.open.set(true);
        self.glass.set_visible(true);
        let room = host.width() - WIDTH - EDGE;
        if room < EDGE { self.glass.add_css_class("tight") } else { self.glass.remove_css_class("tight") }
        self.glass.set_margin_start((place.x() as i32 - 12).min(room).max(EDGE));
        self.glass.set_margin_top((place.y() + place.height()) as i32 + 24);
        self.fade.to(1.0, 160);
        self.cards[chosen].0.grab_focus();
    }

    pub fn close(&self) {
        if self.open.replace(false) {
            self.give_back();
            self.fade.to(0.0, 120);
        }
    }

    /// Scoate focusul din panou. Dacă nu mai are unde se întoarce, rămâne ferestrei: altfel GTK l-ar da primului
    /// buton, „Mesaj nou”.
    fn give_back(&self) {
        let Some(root) = self.glass.root().filter(|root| root.focus().is_some_and(|w| w.is_ancestor(&self.glass))) else { return };
        if !self.back.upgrade().is_some_and(|w| w.is_mapped() && w.grab_focus()) {
            root.set_focus(None::<&gtk::Widget>);
        }
    }
}
