//! Câteva variante într-o capsulă („Sistem | Deschisă | Întunecată”), cu bula de sticlă pe cea aleasă. Se alege cu
//! un clic, cu săgețile sau trăgând bula peste ele.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib};

use super::bubble::{self, Bubble, Bubbly, Skin, Touch};
use super::glass::{self, Dye, Material, Optics};
use super::widgets;

mod imp {
    use super::*;

    type Changed = Box<dyn Fn(usize)>;

    pub struct Segments {
        /// Marginea șinei; culoarea ei vine din stil.
        rail: Material,
        pub parts: RefCell<Vec<gtk::ToggleButton>>,
        pub chosen: Cell<usize>,
        /// Deasupra cărei variante e trasă bula acum.
        pub dragged: Cell<Option<usize>>,
        pub bubble: Bubble,
        pub changed: RefCell<Option<Changed>>,
    }

    impl Default for Segments {
        fn default() -> Self {
            Self {
                rail: Material::dyed(Optics::BUTTON, Dye::Bare),
                parts: RefCell::default(), chosen: Cell::default(), dragged: Cell::default(), bubble: Bubble::default(), changed: RefCell::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Segments {
        const NAME: &'static str = "RimiMailSegments";
        type Type = super::Segments;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Segments {
        fn constructed(&self) {
            self.parent_constructed();
            glass::follow_theme(&*self.obj());
        }
    }
    impl WidgetImpl for Segments {
        fn unmap(&self) {
            self.parent_unmap();
            self.dragged.set(None);
            self.bubble.reset();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            if let Some((low, high)) = widget.place(self.dragged.get().unwrap_or(self.chosen.get())) {
                self.bubble.follow_or_put(low, high);
            }
            let across = self.parts.borrow().first().and_then(|part| part.compute_bounds(&*widget)).map_or((0.0, 0.0), |b| (b.y().into(), (b.y() + b.height()).into()));
            self.rail.draw_flat(&*widget, snapshot);
            self.bubble.draw(&*widget, snapshot, across, false, Skin::Choice, |s| self.parent_snapshot(s));
        }
    }
    impl BoxImpl for Segments {}
}

glib::wrapper! {
    pub struct Segments(ObjectSubclass<imp::Segments>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Bubbly for Segments {
    fn bubble(&self) -> &Bubble { &self.imp().bubble }
}

impl Segments {
    /// `name`: ce se alege, pentru cititorul de ecran. Prima variantă e aleasă.
    pub fn new(name: &str, titles: &[&str]) -> Self {
        let this: Self = glib::Object::builder().property("accessible-role", gtk::AccessibleRole::RadioGroup).build();
        this.add_css_class("two-way");
        this.set_valign(gtk::Align::Center);
        this.update_property(&[gtk::accessible::Property::Label(name)]);
        for (at, title) in titles.iter().enumerate() {
            let label = widgets::label(title, &["t-ui"]);
            label.set_ellipsize(gtk::pango::EllipsizeMode::None);
            let part = gtk::ToggleButton::builder().child(&label).css_classes(["rm"]).accessible_role(gtk::AccessibleRole::Radio).focus_on_click(false).build();
            part.set_group(this.imp().parts.borrow().first());
            this.append(&part);
            part.connect_clicked(glib::clone!(#[weak] this, move |_| this.choose(at)));
            this.imp().parts.borrow_mut().push(part);
        }
        // Tab ajunge pe varianta aleasă; săgețile trec pe celelalte.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(#[weak] this, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            let (now, last) = (this.imp().chosen.get(), this.imp().parts.borrow().len() - 1);
            let next = match key {
                gdk::Key::Left | gdk::Key::Up => now.saturating_sub(1),
                gdk::Key::Right | gdk::Key::Down => (now + 1).min(last),
                _ => return glib::Propagation::Proceed,
            };
            this.choose(next);
            let part = this.imp().parts.borrow().get(next).cloned();
            if let Some(part) = part {
                part.grab_focus();
            }
            glib::Propagation::Stop
        }));
        this.add_controller(keys);
        bubble::touched(&this, None, |this, touch, x, _| {
            let imp = this.imp();
            match touch {
                Touch::Down => {
                    imp.dragged.set(Some(imp.chosen.get()));
                    Bubble::change(this, |body| body.hold(true));
                    this.drag(x);
                }
                Touch::Move if imp.dragged.get().is_some() => this.drag(x),
                Touch::Up => {
                    if let Some(at) = imp.dragged.take() {
                        Bubble::change(this, |body| body.hold(false));
                        this.choose(at);
                    }
                }
                Touch::Cancel => {
                    if imp.dragged.take().is_some() {
                        Bubble::change(this, |body| body.hold(false));
                        this.slide(imp.chosen.get());
                    }
                }
                Touch::Move => {}
            }
        });
        this.show(0);
        this
    }

    pub fn connect_changed(&self, run: impl Fn(usize) + 'static) {
        self.imp().changed.replace(Some(Box::new(run)));
    }

    /// Varianta de sub `x`; dincolo de capete, cea de la capăt.
    fn drag(&self, x: f64) {
        let imp = self.imp();
        let count = imp.parts.borrow().len();
        let at = (0..count).find(|at| self.place(*at).is_some_and(|(_, high)| x < high)).unwrap_or(count - 1);
        if imp.dragged.replace(Some(at)) != Some(at) {
            self.slide(at);
        }
    }

    fn choose(&self, at: usize) {
        if self.imp().chosen.get() != at {
            self.set(at);
            if let Some(changed) = &*self.imp().changed.borrow() {
                changed(at);
            }
        }
    }

    pub fn chosen(&self) -> usize {
        self.imp().chosen.get()
    }

    /// Alege varianta fără să anunțe.
    pub fn set(&self, at: usize) {
        if self.imp().chosen.get() != at {
            self.show(at);
        }
    }

    fn show(&self, chosen: usize) {
        self.imp().chosen.set(chosen);
        for (at, part) in self.imp().parts.borrow().iter().enumerate() {
            let on = at == chosen;
            part.set_active(on);
            part.set_focusable(on);
            part.update_state(&[gtk::accessible::State::Checked(if on { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False })]);
        }
        self.slide(chosen);
    }

    fn place(&self, at: usize) -> Option<(f64, f64)> {
        let bounds = self.imp().parts.borrow().get(at)?.compute_bounds(self).filter(|b| b.width() > 0.0)?;
        Some((bounds.x().into(), (bounds.x() + bounds.width()).into()))
    }

    fn slide(&self, at: usize) {
        if let Some((low, high)) = self.place(at).filter(|_| self.imp().bubble.shown()) {
            Bubble::change(self, |body| body.go(low, high));
        }
    }
}
