//! Rândurile listei inteligente care nu sunt mesaje: un grup strâns („Newslettere”) și „Încă 50 (din 312)”.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, pango};

use super::motion::RowPill;
use super::sections::{Row, Slot};
use super::smart::{self, Group};
use super::{date, widgets};
use crate::model::Kind;
use crate::text;

/// Ce s-a cerut de pe rând.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Press {
    /// Clic, Enter sau Spațiu: deschide, închide sau arată mai multe.
    Row,
    Read,
    Archive,
    Menu(f64, f64),
}

mod imp {
    use super::*;

    type Pressed = Box<dyn Fn(Press)>;

    #[derive(Default)]
    pub struct GroupRow {
        pub slot: Cell<Option<Slot>>,
        /// Umple rândul din grupul lui.
        pub fill: RefCell<Option<Box<dyn Fn()>>>,
        pub press: RefCell<Option<Pressed>>,
        pub disc: gtk::Image,
        pub title: gtk::Label,
        pub chevron: gtk::Image,
        pub unread: gtk::Label,
        pub time: gtk::Label,
        pub senders: gtk::Label,
        pub second: gtk::Box,
        pub gap: gtk::Box,
        pub actions: RowPill,
        pub read: RefCell<Option<gtk::Button>>,
        /// „Marchează citite”, mereu la vedere pe titlul unui card.
        pub check: gtk::Button,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for GroupRow {
        const NAME: &'static str = "RimiMailGroupRow";
        type Type = super::GroupRow;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for GroupRow {
        fn constructed(&self) {
            self.parent_constructed();
            self.build();
            self.connect();
        }
    }
    impl WidgetImpl for GroupRow {
        fn root(&self) {
            self.parent_root();
            if let Some(outer) = self.obj().parent().filter(|_| self.obj().has_css_class("card-head")) {
                outer.add_css_class("card-top");
            }
        }
    }
    impl BoxImpl for GroupRow {}

    impl GroupRow {
        fn build(&self) {
            let row = self.obj();
            row.add_css_class("msg-group");
            for (label, classes) in [
                (&self.title, &["t-sender"][..]),
                (&self.unread, &["t-meta", "tnum", "group-new"]),
                (&self.time, &["t-meta", "ink-3", "tnum"]),
                (&self.senders, &["t-snippet", "ink-3"]),
            ] {
                label.set_xalign(0.0);
                label.set_ellipsize(pango::EllipsizeMode::End);
                label.set_single_line_mode(true);
                label.set_css_classes(classes);
            }
            self.unread.set_ellipsize(pango::EllipsizeMode::None);
            self.unread.set_valign(gtk::Align::Center);
            self.disc.set_pixel_size(14);
            self.disc.set_valign(gtk::Align::Center);
            self.disc.add_css_class("disc");
            self.chevron.set_icon_name(Some("rm-chevron-right-symbolic"));
            self.chevron.set_pixel_size(12);
            self.chevron.set_css_classes(&["ink-3", "turning"]);

            let first = widgets::row(6);
            first.append(&self.title);
            first.append(&self.chevron);
            first.append(&self.unread);
            self.gap.set_hexpand(true);
            first.append(&self.gap);
            first.append(&self.time);
            self.check.set_child(Some(&widgets::icon("check", 14)));
            self.check.set_css_classes(&["rm", "card-check"]);
            self.check.set_valign(gtk::Align::Center);
            self.check.set_focus_on_click(false);
            self.check.set_tooltip_text(Some(tr!("Marchează citite")));
            self.check.connect_clicked(glib::clone!(#[weak] row, move |_| row.press(Press::Read)));
            first.append(&self.check);
            self.senders.set_hexpand(true);
            self.second.append(&self.senders);
            let main = widgets::column(1);
            main.add_css_class("msg-main");
            main.set_hexpand(true);
            main.set_margin_end(12);
            main.set_valign(gtk::Align::Fill);
            let lines = widgets::column(1);
            lines.set_valign(gtk::Align::Center);
            lines.set_vexpand(true);
            lines.append(&first);
            lines.append(&self.second);
            main.append(&lines);

            // Aceleași butoane ca pe mesaje, tot în locul datei. Pe un card nu apar: ar acoperi bifa din titlul lui.
            self.actions.set_halign(gtk::Align::End);
            self.actions.set_valign(gtk::Align::Center);
            self.actions.cover(&[self.time.upcast_ref()]);
            for (icon, tooltip, what) in [("mail-open", tr!("Marchează citite"), Press::Read), ("archive", tr!("Arhivează grupul"), Press::Archive)] {
                let button = widgets::icon_button(icon, tooltip);
                button.connect_clicked(glib::clone!(#[weak] row, move |_| row.press(what)));
                self.actions.append(&button);
                if what == Press::Read {
                    self.read.replace(Some(button));
                }
            }
            let overlay = gtk::Overlay::builder().child(&main).hexpand(true).build();
            overlay.add_overlay(&self.actions);
            row.append(&self.disc);
            row.append(&overlay);
        }

        fn connect(&self) {
            let row = self.obj();
            let hover = gtk::EventControllerMotion::new();
            hover.connect_enter(glib::clone!(#[weak] row, move |_, _, _| row.show_actions(true)));
            hover.connect_leave(glib::clone!(#[weak] row, move |_| row.show_actions(false)));
            row.add_controller(hover);
            // Clicul e luat de la listă: ea ar muta focusul aici, iar tastele nu ar mai privi mesajul deschis.
            let click = gtk::GestureClick::new();
            click.connect_pressed(glib::clone!(#[weak] row, move |gesture, _, x, y| {
                // Cu degetul, abia la ridicare: până atunci poate fi o derulare sau o apăsare lungă.
                if gesture.current_event().is_some_and(|event| event.event_type() == gdk::EventType::TouchBegin) {
                    return;
                }
                let on_button = row.pick(x, y, gtk::PickFlags::DEFAULT).is_some_and(|w| w.ancestor(gtk::Button::static_type()).is_some());
                gesture.set_state(if on_button { gtk::EventSequenceState::Denied } else { gtk::EventSequenceState::Claimed });
            }));
            click.connect_released(glib::clone!(#[weak] row, move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                if row.contains(x, y) {
                    row.press(Press::Row);
                }
            }));
            row.add_controller(click);
            let menu = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
            menu.connect_released(glib::clone!(#[weak] row, move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                row.press(Press::Menu(x, y));
            }));
            row.add_controller(menu);
            let long = gtk::GestureLongPress::builder().touch_only(true).build();
            long.connect_pressed(glib::clone!(#[weak] row, move |gesture, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                row.press(Press::Menu(x, y));
            }));
            row.add_controller(long);
        }
    }
}

glib::wrapper! {
    pub struct GroupRow(ObjectSubclass<imp::GroupRow>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl GroupRow {
    /// `pressed`: ce s-a cerut de pe rând. `fill` îl umple din grupul lui, și după ce acesta s-a schimbat.
    pub fn new(pressed: impl Fn(&Self, Slot, Press) + 'static, fill: impl Fn() + 'static) -> Self {
        let row: Self = glib::Object::new();
        let press = glib::clone!(#[weak] row, move |what: Press| {
            if let Some(slot) = row.slot() {
                pressed(&row, slot, what);
            }
        });
        row.imp().press.replace(Some(Box::new(press)));
        row.imp().fill.replace(Some(Box::new(fill)));
        row
    }

    pub fn slot(&self) -> Option<Slot> {
        self.imp().slot.get()
    }

    pub fn press(&self, what: Press) {
        if let Some(press) = &*self.imp().press.borrow() {
            press(what);
        }
    }

    pub fn refresh(&self) {
        if let Some(fill) = &*self.imp().fill.borrow() {
            fill();
        }
    }

    pub fn show_actions(&self, on: bool) {
        self.imp().actions.reveal(on && matches!(self.slot(), Some(Slot::Group(_))) && !self.has_css_class("card-head"));
    }

    /// Întoarce ce aude cine folosește un cititor de ecran.
    pub fn bind(&self, row: &Row, slot: Slot, compact: bool) -> String {
        let w = self.imp();
        let group = if let Row::Group(group) = row { Some(group) } else { None };
        let card = group.is_some_and(|g| g.card);
        if w.slot.replace(Some(slot)) != Some(slot) || card {
            w.actions.dismiss();
        }
        let all = matches!(row, Row::More(more) if more.closed);
        for (class, on) in [("compact", compact), ("more", group.is_none()), ("card-head", card), ("all", all)] {
            if on { self.add_css_class(class) } else { self.remove_css_class(class) }
        }
        if group.is_some() { w.disc.remove_css_class("bare") } else { w.disc.add_css_class("bare") }
        w.gap.set_visible(!all);
        w.title.set_hexpand(all);
        w.title.set_xalign(if all { 0.5 } else { 0.0 });
        // Cât are rândul în dreapta, ca textul să stea la mijlocul cardului.
        w.title.set_margin_start(if all { 12 } else { 0 });
        w.disc.set_visible(!all);
        w.second.set_visible(group.is_some() && !card);
        w.time.set_visible(group.is_some() && !card);
        w.check.set_visible(card);
        w.chevron.set_visible(group.is_some());
        match (group, row) {
            (Some(group), _) => self.show_group(group),
            (None, Row::More(more)) => {
                w.disc.set_icon_name(Some("rm-chevron-down-symbolic"));
                w.unread.set_visible(false);
                w.title.set_text(&more.title());
                format!("{}, {}", smart::name(more.kind), more.title())
            }
            _ => String::new(),
        }
    }

    fn show_group(&self, group: &Group) -> String {
        let w = self.imp();
        let unread = group.unread.len();
        w.check.set_visible(group.card && unread > 0);
        for (kind, class) in [(Kind::Person, "people"), (Kind::Notification, "notes"), (Kind::Newsletter, "news")] {
            if group.card && group.kind == kind { w.disc.add_css_class(class) } else { w.disc.remove_css_class(class) }
        }
        w.disc.set_icon_name(Some(&format!("rm-{}-symbolic", smart::icon(group.kind))));
        w.title.set_text(smart::name(group.kind));
        w.unread.set_text(&text::number(unread));
        w.unread.set_visible(unread > 0);
        w.senders.set_text(&group.senders);
        w.time.set_text(&date::now().map(|now| date::short(group.when, &now)).unwrap_or_default());
        if group.open { w.chevron.add_css_class("open") } else { w.chevron.remove_css_class("open") }
        if let Some(read) = &*w.read.borrow() {
            read.set_visible(unread > 0);
        }
        let mut count = text::messages(group.ids.len());
        if unread > 0 {
            count = trf!("{first}, {second}", first = count, second = text::unread(unread));
        }
        let state = if group.open { tr!("grup deschis") } else { tr!("grup închis") };
        format!("{}, {state}, {count}. {}", smart::name(group.kind), group.senders)
    }
}
