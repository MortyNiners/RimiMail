//! Logo-ul cu nume, desenat din contururi: clar la orice mărime, în culoarea textului din temă.

use std::cell::{Cell, OnceCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, graphene, gsk};

use super::motion::{self, Fade};

/// Primul rând: lățimea și înălțimea; apoi câte un contur pe rând.
const LOCKUP: &str = include_str!("../../data/logo/lockup.path");

/// Din câte contururi e făcut simbolul; al patrulea sunt liniile de viteză, ultimul numele.
const MARK: usize = 4;
/// Lățimea simbolului și capătul din dreapta al liniilor de viteză, în unitățile conturului.
const MARK_WIDTH: f32 = 1075.3;
const LINES_END: f32 = 391.9;

const FLIGHT_MS: u32 = 520;

thread_local! {
    /// Zborul se vede o singură dată, la deschiderea aplicației.
    static FLOWN: Cell<bool> = const { Cell::new(false) };
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Logo {
        pub height: Cell<i32>,
        /// Doar simbolul, estompat, fără nume.
        pub mark: Cell<bool>,
        /// Cât a zburat: 0 la început, 1 la locul lui.
        pub at: Cell<f64>,
        flight: OnceCell<Fade>,
        shapes: OnceCell<(f32, f32, Vec<gsk::Path>)>,
    }

    impl Logo {
        fn shapes(&self) -> &(f32, f32, Vec<gsk::Path>) {
            self.shapes.get_or_init(|| {
                let mut lines = LOCKUP.lines();
                let size: Vec<f32> = lines
                    .next()
                    .unwrap_or_default()
                    .split(' ')
                    .filter_map(|n| n.parse().ok())
                    .collect();
                let mark = self.mark.get();
                let paths = lines.take(if mark { MARK } else { usize::MAX }).filter_map(|line| gsk::Path::parse(line).ok()).collect();
                match size[..] {
                    [width, height] => (if mark { MARK_WIDTH } else { width }, height, paths),
                    _ => (1.0, 1.0, paths),
                }
            })
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Logo {
        const NAME: &'static str = "RimiMailLogo";
        type Type = super::Logo;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Logo {
        fn constructed(&self) {
            self.parent_constructed();
            self.at.set(1.0);
        }
    }

    impl WidgetImpl for Logo {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let (width, height, _) = self.shapes();
            let size = match orientation {
                gtk::Orientation::Horizontal => {
                    (self.height.get() as f32 * width / height).ceil() as i32
                }
                _ => self.height.get(),
            };
            (size, size, -1, -1)
        }

        fn map(&self) {
            self.parent_map();
            if self.mark.get() || !motion::enabled() || FLOWN.replace(true) {
                return;
            }
            let logo = self.obj();
            let flight = self.flight.get_or_init(|| {
                Fade::new(&*logo, 1.0, glib::clone!(#[weak] logo, move |value| {
                    logo.imp().at.set(value);
                    logo.queue_draw();
                }))
            });
            flight.jump(0.0);
            // Primele cadre ale ferestrei sunt cele mai grele: se fac și listele.
            motion::settled(&*logo, 4, |logo| {
                if let Some(flight) = logo.imp().flight.get() {
                    flight.run(0.0, 1.0, FLIGHT_MS, adw::Easing::Linear);
                }
            });
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let (width, height, paths) = self.shapes();
            let scale = self.height.get() as f32 / height;
            let top = (widget.height() - self.height.get()) as f32 / 2.0;
            let color = widget.color();
            snapshot.translate(&graphene::Point::new(0.0, top));
            snapshot.scale(scale, scale);
            let at = self.at.get() as f32;
            let fill = |path: &gsk::Path, alpha: f32| {
                snapshot.append_fill(path, gsk::FillRule::EvenOdd, &color.with_alpha(color.alpha() * alpha));
            };
            if self.mark.get() {
                return paths.iter().for_each(|path| fill(path, 0.16));
            }
            if at >= 1.0 {
                return paths.iter().for_each(|path| fill(path, 1.0));
            }
            // Partea din zbor dintre două momente, pornită repede și așezată încet.
            let part = |from: f32, to: f32| 1.0 - (1.0 - ((at - from) / (to - from)).clamp(0.0, 1.0)).powi(4);
            snapshot.push_clip(&graphene::Rect::new(-0.3 * MARK_WIDTH, -height, width + 0.3 * MARK_WIDTH, height * 3.0));
            let shifted = |x: f32, stretch: f32, draw: &dyn Fn()| {
                snapshot.save();
                snapshot.translate(&graphene::Point::new(x + LINES_END * (1.0 - stretch), 0.0));
                snapshot.scale(stretch, 1.0);
                draw();
                snapshot.restore();
            };
            let (body, lines, word) = (part(0.0, 0.62), part(0.08, 1.0), part(0.30, 0.95));
            let x = -1.15 * MARK_WIDTH * (1.0 - body);
            for (i, path) in paths.iter().enumerate() {
                match i {
                    // Dârele rămân în urmă și se scurtează când simbolul se oprește.
                    3 => shifted(x, 1.0 + 4.5 * (1.0 - lines), &|| fill(path, (at * 5.0).min(1.0))),
                    i if i < MARK => shifted(x, 1.0, &|| fill(path, (at * 6.0).min(1.0))),
                    _ => shifted(-160.0 * (1.0 - word), 1.0, &|| fill(path, word)),
                }
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct Logo(ObjectSubclass<imp::Logo>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Logo {
    /// Simbolul și numele. Prima dată când apare, vine în zbor din stânga.
    pub fn new(height: i32) -> Self {
        let logo = Self::build(height, gtk::AccessibleRole::Img);
        logo.update_property(&[gtk::accessible::Property::Label("RimiMail")]);
        logo
    }

    /// Doar simbolul, abia vizibil, pentru locurile goale.
    pub fn mark(height: i32) -> Self {
        let logo = Self::build(height, gtk::AccessibleRole::Presentation);
        logo.imp().mark.set(true);
        logo
    }

    fn build(height: i32, role: gtk::AccessibleRole) -> Self {
        let logo: Self = glib::Object::builder()
            .property("accessible-role", role)
            .property("valign", gtk::Align::Center)
            .property("halign", gtk::Align::Start)
            .build();
        logo.imp().height.set(height);
        logo
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_outline_parses() {
        let lines: Vec<_> = super::LOCKUP.lines().skip(1).collect();
        assert_eq!(lines.len(), 5);
        assert!(lines.iter().all(|line| gtk::gsk::Path::parse(line).is_ok()));
    }
}
