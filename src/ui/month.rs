//! Un calendar de o lună, în limba interfeței și cu săptămâna de luni; cel din GTK urmează limba sistemului.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib::{self, DateTime};

use super::date::item;
use super::widgets;

/// An, lună, zi.
pub type Day = (i32, i32, i32);

pub struct Month {
    pub widget: gtk::Box,
    title: gtk::Label,
    before: gtk::Button,
    grid: gtk::Grid,
    today: Day,
    /// Luna arătată.
    shown: Cell<(i32, i32)>,
    chosen: Cell<Day>,
    changed: RefCell<Option<Box<dyn Fn()>>>,
}

fn leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn length(year: i32, month: i32) -> i32 {
    match month {
        2 => 28 + i32::from(leap(year)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Coloana primei zile din lună, de la 0 = luni.
fn first_column(year: i32, month: i32) -> i32 {
    DateTime::from_local(year, month, 1, 12, 0, 0.0).map_or(0, |d| d.day_of_week() - 1)
}

fn step((year, month): (i32, i32), by: i32) -> (i32, i32) {
    let at = year * 12 + month - 1 + by;
    (at.div_euclid(12), at.rem_euclid(12) + 1)
}

impl Month {
    pub fn new(today: Day, chosen: Day) -> Rc<Self> {
        let title = widgets::label("", &["t-sender", "tnum"]);
        title.set_hexpand(true);
        let before = widgets::icon_button("chevron-right", tr!("Luna dinainte"));
        let flip = widgets::icon("chevron-right", 16);
        flip.add_css_class("flip");
        before.set_child(Some(&flip));
        let after = widgets::icon_button("chevron-right", tr!("Luna următoare"));
        let head = widgets::row(4);
        head.set_margin_start(10);
        head.append(&title);
        head.append(&before);
        head.append(&after);
        let grid = gtk::Grid::builder().row_spacing(2).column_spacing(2).column_homogeneous(true).build();
        let widget = widgets::column(8);
        widget.append(&head);
        widget.append(&grid);
        let this = Rc::new(Self {
            widget, title, before, grid, today, shown: Cell::new((chosen.0, chosen.1)), chosen: Cell::new(chosen), changed: RefCell::default(),
        });
        for (button, by) in [(&this.before, -1), (&after, 1)] {
            button.connect_clicked(glib::clone!(#[weak] this, move |_| {
                this.shown.set(step(this.shown.get(), by));
                this.fill();
            }));
        }
        this.fill();
        this
    }

    pub fn chosen(&self) -> Day {
        self.chosen.get()
    }

    pub fn connect_changed(&self, run: impl Fn() + 'static) {
        self.changed.replace(Some(Box::new(run)));
    }

    fn fill(self: &Rc<Self>) {
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        let (year, month) = self.shown.get();
        let name = item(tr!("Ianuarie|Februarie|Martie|Aprilie|Mai|Iunie|Iulie|August|Septembrie|Octombrie|Noiembrie|Decembrie"), month);
        self.title.set_text(&trf!("{month} {year}", month = name, year = year));
        // Un mesaj nu se poate întoarce în trecut.
        self.before.set_sensitive((year, month) > (self.today.0, self.today.1));
        for (column, name) in (0..).zip(tr!("L|Ma|Mi|J|V|S|D").split('|')) {
            let name = widgets::label(name, &["t-meta", "ink-3"]);
            name.set_xalign(0.5);
            self.grid.attach(&name, column, 0, 1, 1);
        }
        let first = first_column(year, month);
        // traducere: lunile, cum se spun după zi („14 ianuarie”)
        let after_day = item(tr!("ianuarie|februarie|martie|aprilie|mai|iunie|iulie|august|septembrie|octombrie|noiembrie|decembrie"), month);
        let mut group: Option<gtk::ToggleButton> = None;
        for day in 1..=length(year, month) {
            let date = (year, month, day);
            let label = widgets::label(&day.to_string(), &["t-ui", "tnum"]);
            label.set_xalign(0.5);
            let button = gtk::ToggleButton::builder().child(&label).css_classes(["rm", "day"]).sensitive(date >= self.today).build();
            button.set_group(group.as_ref());
            if date == self.today {
                button.add_css_class("today");
            }
            button.set_active(date == self.chosen.get());
            button.update_property(&[gtk::accessible::Property::Label(&trf!("{day} {month}", day = day, month = after_day))]);
            button.connect_toggled(glib::clone!(#[weak(rename_to = this)] self, move |button| {
                if button.is_active() && this.chosen.replace(date) != date
                    && let Some(changed) = &*this.changed.borrow()
                {
                    changed();
                }
            }));
            let at = first + day - 1;
            self.grid.attach(&button, at % 7, 1 + at / 7, 1, 1);
            group.get_or_insert(button);
        }
        // Mereu șase rânduri, ca fereastra să nu își schimbe înălțimea de la o lună la alta.
        let last = 1 + (first + length(year, month) - 1) / 7;
        for row in last + 1..=6 {
            let empty = widgets::column(0);
            empty.add_css_class("day");
            self.grid.attach(&empty, 0, row, 1, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_are_right() {
        assert_eq!((length(2026, 2), length(2028, 2), length(2100, 2), length(2000, 2), length(2026, 11)), (28, 29, 28, 29, 30));
        // 1 decembrie 2026 e marți, 1 februarie 2027 e luni.
        assert_eq!((first_column(2026, 12), first_column(2027, 2)), (1, 0));
        assert_eq!((step((2026, 12), 1), step((2027, 1), -1), step((2026, 6), 1)), ((2027, 1), (2026, 12), (2026, 7)));
    }
}
