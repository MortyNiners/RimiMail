//! Marginea dintre listă și mesaj, care se poate trage.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::accessible::Property;
use gtk::{gdk, glib};

use super::shell::Mode;
use super::widgets;

/// Lățimea obișnuită a listei; dublu clic pe margine o aduce înapoi.
pub const USUAL: i32 = 344;
pub const MIN: i32 = 280;
pub const MAX: i32 = 640;
/// Cât îi trebuie mesajului.
const READER: i32 = 408;
/// Bara laterală, cu spațiul din jurul ei.
const SIDEBAR: i32 = 248;
/// Zona care se poate apuca: 3 px peste listă, restul peste mesaj, ca să nu acopere bara de derulare.
const GRIP: i32 = 9;
const GRIP_OVER_LIST: i32 = 3;
/// Un pas cu săgețile.
const STEP: i32 = 16;

pub fn fit(width: i32) -> i32 {
    width.clamp(MIN, MAX)
}

/// Lățimea ferestrei până la care se folosește `mode`, când lista are `width` px.
/// O listă lată cedează întâi ea: abia sub lățimea obișnuită dispare o coloană.
pub fn limit(mode: Mode, width: i32) -> f64 {
    let list = width.min(USUAL);
    f64::from(match mode {
        Mode::One => list + READER + 8,
        _ => SIDEBAR + list + READER + 10,
    })
}

/// Cât poate avea lista când ea și mesajul împart `room` px. Cei 12 px țin fereastra peste
/// `limit`: altfel tragerea marginii ar face să dispară o coloană.
fn widest(room: i32) -> i32 {
    (room - READER - 12).clamp(MIN, MAX)
}

pub struct Split {
    pub widget: gtk::Overlay,
    grip: gtk::Overlay,
    inner: adw::NavigationSplitView,
    list: gtk::Widget,
    /// Lățimea aleasă. Într-o fereastră îngustă lista poate fi mai mică.
    width: Cell<i32>,
    changed: Box<dyn Fn(i32)>,
}

impl Split {
    /// `changed` rulează când s-a ales altă lățime, nu la fiecare pixel.
    pub fn new(inner: &adw::NavigationSplitView, list: &impl IsA<gtk::Widget>, reader: &impl IsA<gtk::Widget>, width: i32, changed: impl Fn(i32) + 'static) -> Rc<Self> {
        let line = widgets::column(0);
        line.add_css_class("split-line");
        line.set_vexpand(true);
        line.set_halign(gtk::Align::Start);
        // Nu o cutie: GtkBox dă focusul doar copiilor, deci Tab ar trece peste margine.
        let grip = gtk::Overlay::builder()
            .accessible_role(gtk::AccessibleRole::Separator)
            .css_classes(["split"])
            .focusable(true)
            .child(&line)
            .build();
        grip.set_cursor_from_name(Some("col-resize"));
        grip.update_property(&[
            Property::Label(tr!("Lățimea listei")),
            Property::Orientation(gtk::Orientation::Vertical),
            Property::ValueMin(f64::from(MIN)),
            Property::ValueMax(f64::from(MAX)),
        ]);
        let widget = gtk::Overlay::builder().child(inner).build();
        widget.add_overlay(&grip);
        // Lista ia cât i s-a dat, dar niciodată din ce îi trebuie mesajului.
        inner.set_sidebar_width_unit(adw::LengthUnit::Px);
        inner.set_sidebar_width_fraction(1.0);
        inner.bind_property("collapsed", reader, "width-request")
            .sync_create()
            .transform_to(|_, collapsed: bool| Some(if collapsed { -1 } else { READER }))
            .build();
        inner.bind_property("collapsed", &grip, "visible").sync_create().invert_boolean().build();
        let this = Rc::new(Self { widget, grip, inner: inner.clone(), list: list.clone().upcast(), width: Cell::new(0), changed: Box::new(changed) });
        this.set_width(width);

        this.widget.connect_get_child_position(glib::clone!(#[weak] this, #[upgrade_or] None, move |overlay, _| {
            let list = this.list.compute_bounds(overlay)?;
            let edge = (list.x() + list.width()).round() as i32;
            Some(gdk::Rectangle::new(edge - GRIP_OVER_LIST, 0, GRIP, overlay.height()))
        }));
        this.connect_mouse();
        this.connect_keys();
        this
    }

    pub fn width(&self) -> i32 {
        self.width.get()
    }

    /// Lățimea care se vede acum, cu linia din dreapta listei.
    fn shown(&self) -> i32 {
        self.list.compute_bounds(&self.widget).map_or(self.width(), |list| list.width().round() as i32)
    }

    fn set_width(&self, width: i32) {
        let width = fit(width);
        if self.width.replace(width) == width {
            return;
        }
        self.inner.set_min_sidebar_width(f64::from(width.min(USUAL)));
        self.inner.set_max_sidebar_width(f64::from(width));
        self.grip.update_property(&[Property::ValueNow(f64::from(width))]);
    }

    /// O alegere întreagă: dublu clic sau o săgeată.
    fn choose(&self, width: i32) {
        let before = self.width();
        self.set_width(width.min(widest(self.widget.width())));
        if self.width() != before {
            (self.changed)(self.width());
        }
    }

    fn connect_mouse(self: &Rc<Self>) {
        // Unde a fost apucată marginea, față de lățimea listei, lățimea de dinainte și dacă s-a mișcat.
        let held = Rc::new(Cell::new((0.0, 0, false)));
        // Pe tot spațiul comun, nu pe margine: ea se mută sub mouse și e prea îngustă ca să îl țină.
        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        drag.connect_drag_begin(glib::clone!(#[weak(rename_to = this)] self, #[strong] held, move |drag, x, _| {
            let grip = this.grip.compute_bounds(&this.widget).filter(|_| this.grip.is_mapped());
            if !grip.is_some_and(|g| (f64::from(g.x())..f64::from(g.x() + g.width())).contains(&x)) {
                drag.set_state(gtk::EventSequenceState::Denied);
                return;
            }
            held.set((x - f64::from(this.shown()), this.width(), false));
            this.grip.add_css_class("dragging");
        }));
        drag.connect_drag_update(glib::clone!(#[weak(rename_to = this)] self, #[strong] held, move |drag, dx, _| {
            let Some((start, _)) = drag.start_point() else { return };
            let (offset, before, moved) = held.get();
            let width = (start + dx - offset).round() as i32;
            if !moved {
                // Un clic tremurat nu e o alegere. Până aici poate fi și un dublu clic.
                if dx.abs() < 3.0 {
                    return;
                }
                drag.set_state(gtk::EventSequenceState::Claimed);
                held.set((offset, before, true));
            }
            this.set_width(width.min(widest(this.widget.width())));
        }));
        drag.connect_drag_end(glib::clone!(#[weak(rename_to = this)] self, move |_, _, _| {
            this.grip.remove_css_class("dragging");
            let (_, before, moved) = held.replace((0.0, 0, false));
            if moved && before != this.width() {
                (this.changed)(this.width());
            }
        }));
        let click = gtk::GestureClick::new();
        click.connect_pressed(glib::clone!(#[weak(rename_to = this)] self, move |_, times, _, _| {
            if times == 2 {
                this.choose(USUAL);
            }
        }));
        self.widget.add_controller(drag);
        self.grip.add_controller(click);
    }

    fn connect_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            use gdk::Key;
            // Nu de la o lățime care nu încape, și nici de la cea desenată: a doua apăsare poate
            // veni înaintea cadrului următor.
            let now = this.width().min(widest(this.widget.width()));
            this.choose(match key {
                Key::Left | Key::KP_Left => now - STEP,
                Key::Right | Key::KP_Right => now + STEP,
                Key::Home | Key::KP_Home => MIN,
                Key::End | Key::KP_End => MAX,
                Key::Return | Key::KP_Enter => USUAL,
                _ => return glib::Propagation::Proceed,
            });
            glib::Propagation::Stop
        }));
        self.grip.add_controller(keys);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usual_width_keeps_the_known_limits() {
        assert_eq!((limit(Mode::Two, USUAL), limit(Mode::One, USUAL)), (1010.0, 760.0));
        // O listă mai îngustă lasă loc coloanelor mai devreme; una lată nu le scoate.
        assert_eq!((limit(Mode::Two, MIN), limit(Mode::One, MIN)), (946.0, 696.0));
        assert_eq!((limit(Mode::Two, MAX), limit(Mode::One, MAX)), (1010.0, 760.0));
    }

    #[test]
    fn dragging_never_hides_a_column() {
        for window in 700..2600 {
            for (mode, aside) in [(Mode::Two, SIDEBAR), (Mode::One, 0)] {
                if f64::from(window) > limit(mode, MIN) + 2.0 {
                    let list = widest(window - aside);
                    assert!(f64::from(window) > limit(mode, list), "{window} {list}");
                    assert!((MIN..=MAX).contains(&list) && window - aside - list >= READER, "{window} {list}");
                }
            }
        }
    }
}
