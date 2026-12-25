//! Celelalte mesaje din aceeași conversație, deasupra textului: cine, când și primele cuvinte.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::reader::Ask;
use super::{date, row, widgets};
use crate::model::Message;

/// Câte rânduri se văd fără „Arată toate”.
const FEW: usize = 4;

pub struct Strip {
    pub widget: gtk::Box,
    title: gtk::Label,
    rows: gtk::Box,
    all: gtk::Button,
    all_text: gtk::Label,
    /// Ce se vede acum; rândurile se refac doar când se schimbă ceva.
    shown: RefCell<Vec<(Message, bool)>>,
    current: Cell<i64>,
    /// Utilizatorul a cerut toate rândurile acestei conversații.
    whole: Cell<bool>,
    ask: Rc<dyn Fn(Ask)>,
}

/// Ce rânduri se văd: ultimele, iar cel deschis mereu.
fn visible(count: usize, current: usize, whole: bool) -> Vec<usize> {
    // Un singur rând ascuns nu merită un buton.
    if whole || count <= FEW + 1 {
        return (0..count).collect();
    }
    let from = count - FEW;
    if current >= from { (from..count).collect() } else { std::iter::once(current).chain(from + 1..count).collect() }
}

impl Strip {
    pub fn new(ask: impl Fn(Ask) + 'static) -> Rc<Self> {
        let title = widgets::label("", &["t-section", "ink-3", "tnum"]);
        title.set_hexpand(true);
        let all_text = widgets::label("", &["t-meta", "tnum"]);
        let all = gtk::Button::builder().child(&all_text).css_classes(["rm", "text-link"]).build();
        let head = widgets::row(8);
        head.add_css_class("strip-head");
        head.append(&title);
        head.append(&all);
        let rows = widgets::column(1);
        let widget = widgets::column(4);
        widget.add_css_class("strip");
        widget.append(&head);
        widget.append(&rows);
        widget.set_visible(false);
        let this = Rc::new(Self { widget, title, rows, all, all_text, shown: RefCell::default(), current: Cell::default(), whole: Cell::default(), ask: Rc::new(ask) });
        this.all.connect_clicked(glib::clone!(#[weak] this, move |_| {
            this.whole.set(!this.whole.get());
            this.reveal();
        }));
        this
    }

    /// `own`: mesajul e scris de utilizator.
    pub fn show(&self, messages: &[Message], current: i64, own: impl Fn(&Message) -> bool) {
        let shown: Vec<(Message, bool)> = messages.iter().filter(|_| messages.len() > 1).map(|m| (m.clone(), own(m))).collect();
        if self.current.replace(current) != current {
            self.whole.set(false);
        } else if *self.shown.borrow() == shown {
            return;
        }
        self.widget.set_visible(!shown.is_empty());
        widgets::remove_children(&self.rows);
        self.shown.replace(shown);
        if messages.len() < 2 {
            return;
        }
        let n = messages.len();
        self.title.set_text(&trn!(n, "În această conversație: {n}", "În această conversație: {n}", "În această conversație: {n}"));
        let now = date::now();
        for (message, own) in self.shown.borrow().iter() {
            let h = &message.header;
            // traducere: numele expeditorului, când mesajul e scris de tine
            let who = if *own { tr!("Eu").to_owned() } else { row::sender_name(message) };
            let time = now.as_ref().map(|now| date::short(h.date, now)).unwrap_or_default();
            let name = widgets::label(&who, &[if h.flags.seen { "t-ui" } else { "t-sender" }]);
            name.set_width_chars(14);
            name.set_max_width_chars(14);
            // Fără text descărcat rămâne subiectul.
            let words = if message.preview.trim().is_empty() { row::subject_or_placeholder(&h.subject) } else { message.preview.clone() };
            let words = widgets::label(&words, &["t-snippet", "ink-3"]);
            words.set_hexpand(true);
            let when = widgets::label(&time, &["t-meta", "ink-3", "tnum"]);
            when.set_ellipsize(gtk::pango::EllipsizeMode::None);
            when.set_tooltip_text(Some(&date::long(h.date)));
            let line = widgets::row(12);
            line.append(&name);
            line.append(&words);
            line.append(&when);
            let button = gtk::Button::builder().child(&line).css_classes(["rm", "strip-row"]).build();
            if message.id == current {
                button.add_css_class("on");
                button.update_state(&[gtk::accessible::State::Selected(Some(true))]);
            } else {
                let (ask, id) = (self.ask.clone(), message.id);
                button.connect_clicked(move |_| ask(Ask::Visit(id)));
            }
            self.rows.append(&button);
        }
        self.reveal();
    }

    fn buttons(&self) -> Vec<gtk::Widget> {
        std::iter::successors(self.rows.first_child(), |w| w.next_sibling()).collect()
    }

    fn reveal(&self) {
        let buttons = self.buttons();
        let current = buttons.iter().position(|b| b.has_css_class("on")).unwrap_or(0);
        let shown = visible(buttons.len(), current, self.whole.get());
        for (at, button) in buttons.iter().enumerate() {
            button.set_visible(shown.contains(&at));
        }
        self.all.set_visible(buttons.len() > FEW + 1);
        self.all_text.set_text(if self.whole.get() { tr!("Arată mai puține") } else { tr!("Arată toate") });
    }

    pub fn clear(&self) {
        self.widget.set_visible(false);
        self.shown.take();
        self.current.set(0);
        widgets::remove_children(&self.rows);
    }
}

#[cfg(test)]
mod tests {
    use super::visible;

    #[test]
    fn the_open_message_is_always_among_the_rows() {
        assert_eq!(visible(2, 0, false), [0, 1]);
        assert_eq!(visible(5, 0, false), [0, 1, 2, 3, 4]);
        assert_eq!(visible(12, 11, false), [8, 9, 10, 11]);
        assert_eq!(visible(12, 8, false), [8, 9, 10, 11]);
        assert_eq!(visible(12, 2, false), [2, 9, 10, 11]);
        assert_eq!(visible(12, 2, true).len(), 12);
        for count in 2..30 {
            assert!((0..count).all(|at| visible(count, at, false).contains(&at)));
        }
    }
}
