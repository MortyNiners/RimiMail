//! Meniurile ferestrei principale: ordinea, „Mai multe” și clicul dreapta pe un mesaj.

use std::borrow::Cow;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib, graphene};

use super::group_row::Press;
use super::opened::Spot;
use super::reader::Ask;
use super::row::Click;
use super::window::{BoxedRun, SORTS, Window};
use super::{later, places, smart, widgets};
use crate::i18n;
use crate::model::{Mark, Message, Place, Role, Sort};

/// Iconiță, nume, scurtătură și ce face.
pub type Entry = (&'static str, String, Cow<'static, str>, BoxedRun);

pub fn entry(icon: &'static str, title: &str, key: impl Into<Cow<'static, str>>, run: impl Fn(&Rc<Window>) + 'static) -> Entry {
    (icon, title.to_owned(), key.into(), Box::new(run))
}

/// Deschide un meniu chiar de la mouse. Stă în dreapta punctului, nu sub el: așa urcă singur
/// cât îi trebuie când jos nu are loc.
pub fn point(popover: &gtk::Popover, (x, y): (f64, f64)) {
    popover.set_position(gtk::PositionType::Right);
    popover.set_valign(gtk::Align::Start);
    popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.set_offset(2, 0);
}

impl Window {
    /// Un meniu cu grupuri despărțite de câte o linie. `at`: locul din `parent`, altfel sub el.
    pub(super) fn popup_menu(self: &Rc<Self>, parent: &gtk::Widget, at: Option<(f64, f64)>, groups: Vec<Vec<Entry>>) {
        let menu = widgets::menu();
        menu.set_width_request(212);
        let popover = widgets::popover(parent, &menu);
        match at {
            Some(at) => point(&popover, at),
            None => popover.set_halign(gtk::Align::End),
        }
        for group in groups.into_iter().filter(|g| !g.is_empty()) {
            if menu.first_child().is_some() {
                let line = gtk::Separator::new(gtk::Orientation::Horizontal);
                line.add_css_class("menu-line");
                menu.append(&line);
            }
            for (icon, title, key, run) in group {
                let item = widgets::menu_action(icon, &title, &key);
                item.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, #[weak] popover, move |_| {
                    popover.popdown();
                    run(&this);
                }));
                menu.append(&item);
            }
        }
        widgets::popup_once(&popover);
    }

    /// „Mai multe” de lângă mesajul deschis, în fereastra principală sau în a lui.
    pub(super) fn show_more(self: &Rc<Self>, spot: &Spot, message: &Message) {
        let (id, flags) = (message.id, message.header.flags);
        let ask = |what: Ask| {
            let spot = spot.clone();
            move |w: &Rc<Self>| w.ask_in(&spot, what)
        };
        let read = if flags.seen { ("mail", tr!("Marchează necitit")) } else { ("mail-open", tr!("Marchează citit")) };
        let star = if flags.flagged { tr!("Scoate steaua") } else { tr!("Adaugă stea") };
        let mut about = vec![
            entry(read.0, read.1, "U", move |w| w.mark(&[id], Mark::Seen, !flags.seen)),
            entry("star", star, "S", ask(Ask::Star)),
            entry("folder-input", tr!("Mută în…"), "M", ask(Ask::MoveTo)),
        ];
        if later::can_wait(message) {
            about.push(entry("clock", tr!("Amână…"), "B", ask(Ask::Snooze)));
        }
        if message.role == Role::Drafts {
            about.insert(0, entry("square-pen", tr!("Continuă scrierea"), "", ask(Ask::ContinueDraft)));
        } else if !matches!(message.role, Role::Sent | Role::Junk) {
            about.push(entry("shield-alert", tr!("Marchează ca spam"), "!", move |w| w.move_messages(vec![id], Place::Junk)));
        }
        if smart::has_kind(message) {
            let (spot, message) = (spot.clone(), message.clone());
            about.push(entry("layers", tr!("Grupul expeditorului…"), "", move |w| w.show_kinds(&message, w.reader(&spot).more.upcast_ref(), None)));
        }
        if self.rule_sender(message).is_some() {
            let (spot, message) = (spot.clone(), message.clone());
            about.push(entry("folder-input", tr!("Mută mereu de la expeditor…"), "", move |w| w.show_rule_places(&message, w.reader(&spot).more.upcast_ref(), None)));
        }
        let mut show = Vec::new();
        if matches!(spot, Spot::Main) {
            show.push(entry("app-window", tr!("Deschide în fereastra lui"), "Enter", move |w| w.open_window(id)));
        }
        if self.has_html(id) {
            show.push(entry("external-link", tr!("Vezi în browser"), "", ask(Ask::Browser)));
        }
        let keep = vec![
            entry("printer", tr!("Tipărește…"), "Ctrl+P", ask(Ask::Print)),
            entry("download", tr!("Salvează mesajul"), "", ask(Ask::SaveMessage)),
            entry("code", tr!("Vezi sursa"), "", ask(Ask::Source)),
        ];
        self.popup_menu(self.reader(spot).more.upcast_ref(), None, vec![about, show, keep]);
    }

    pub(super) fn show_sorts(self: &Rc<Self>) {
        let menu = widgets::menu();
        menu.set_width_request(180);
        let popover = widgets::popover(&self.list.sort_button, &menu);
        popover.set_halign(gtk::Align::End);
        let current = self.settings.borrow().sort;
        for (sort, title) in SORTS {
            let written = sort == Sort::Sender && matches!(self.view_role(), Some(Role::Sent | Role::Drafts));
            let item = widgets::menu_choice(if written { tr!("Destinatar") } else { i18n::of(title) }, sort == current);
            item.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, #[weak] popover, move |_| {
                popover.popdown();
                this.change_settings(|s| s.sort = sort);
                this.forget_kept();
                this.reload_messages();
            }));
            menu.append(&item);
        }
        widgets::popup_once(&popover);
    }

    /// Clic dreapta pe un rând: comenzile pentru el, sau pentru toate cele bifate dacă e și el printre ele.
    pub(super) fn show_row_menu(self: &Rc<Self>, id: i64, at: (f64, f64)) {
        let ticked = self.picked.borrow().as_ref().is_some_and(|p| p.contains(id));
        let messages: Vec<Message> = if ticked { self.chosen() } else { self.find(id).into_iter().collect() };
        let groups = match &messages[..] {
            [] => return,
            [draft] if draft.id < 0 => vec![vec![entry("square-pen", tr!("Continuă scrierea"), "", move |w| w.open_draft(-id))]],
            messages => self.row_menu(messages, at),
        };
        self.popup_menu(self.list.widget.upcast_ref(), Some(at), groups);
    }

    fn row_menu(self: &Rc<Self>, messages: &[Message], at: (f64, f64)) -> Vec<Vec<Entry>> {
        let ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
        let role = places::common_role(messages);
        let mut one = Vec::new();
        if let [message] = messages {
            let id = message.id;
            // Se răspunde la ce se vede, deci mesajul se deschide întâi.
            let ask = move |what: Ask| move |w: &Rc<Self>| {
                w.open_by_user(id);
                // Cât era deschis meniul, mesajul poate a plecat; nu se răspunde altuia.
                if w.opened.get() == Some(id) {
                    w.ask(what);
                } else {
                    w.toast(tr!("Mesajul nu mai e în dosarul lui"));
                }
            };
            if message.role == Role::Drafts {
                one.push(entry("square-pen", tr!("Continuă scrierea"), "", ask(Ask::ContinueDraft)));
            } else {
                one.push(entry("reply", tr!("Răspunde"), "R", ask(Ask::Reply)));
                one.push(entry("reply-all", tr!("Răspunde tuturor"), "A", ask(Ask::ReplyAll)));
            }
            one.push(entry("forward", tr!("Redirecționează"), "F", ask(Ask::Forward)));
            one.push(entry("app-window", tr!("Deschide în fereastra lui"), "Enter", move |w| w.open_window(id)));
        }
        let many = messages.len() > 1;
        let unread = messages.iter().any(|m| !m.header.flags.seen);
        let plain = messages.iter().any(|m| !m.header.flags.flagged);
        let read = match (unread, many) {
            (true, true) => tr!("Marchează citite"),
            (true, false) => tr!("Marchează citit"),
            (false, true) => tr!("Marchează necitite"),
            (false, false) => tr!("Marchează necitit"),
        };
        let marks = {
            let (seen, stars) = (messages.to_vec(), messages.to_vec());
            vec![
                entry(if unread { "mail-open" } else { "mail" }, read, "U", move |w| w.mark_chosen(&seen, Mark::Seen, unread)),
                entry("star", if plain { tr!("Adaugă stea") } else { tr!("Scoate steaua") }, "S", move |w| w.mark_chosen(&stars, Mark::Flagged, plain)),
            ]
        };
        let shared: Rc<Vec<Message>> = Rc::new(messages.to_vec());
        let (archive, trash) = (places::archive(role), places::trash(role));
        let triage = |button: fn(Role) -> places::Triage| {
            let messages = shared.clone();
            move |w: &Rc<Self>| w.triage(&messages, button)
        };
        let to_move = shared.clone();
        let wait = ids.clone();
        let mut moves = vec![
            entry(archive.icon, archive.title, "E", triage(places::archive)),
            entry("folder-input", tr!("Mută în…"), "M", move |w| w.show_places_at(&to_move, w.list.widget.upcast_ref(), Some(at))),
        ];
        if messages.iter().any(later::can_wait) {
            moves.push(entry("clock", tr!("Amână…"), "B", move |w| w.show_later(wait.clone(), w.list.widget.upcast_ref(), Some(at))));
        }
        if messages.iter().all(|m| !matches!(m.role, Role::Junk | Role::Sent | Role::Drafts)) {
            moves.push(entry("shield-alert", tr!("Marchează ca spam"), "!", move |w| {
                w.unpick(&ids);
                w.move_messages(ids.clone(), Place::Junk);
            }));
        }
        if let [message] = messages && self.smart() && smart::has_kind(message) {
            let message = message.clone();
            moves.push(entry("layers", tr!("Grupul expeditorului…"), "", move |w| w.show_kinds(&message, w.list.widget.upcast_ref(), Some(at))));
        }
        if let [message] = messages && self.rule_sender(message).is_some() {
            let message = message.clone();
            moves.push(entry("folder-input", tr!("Mută mereu de la expeditor…"), "", move |w| w.show_rule_places(&message, w.list.widget.upcast_ref(), Some(at))));
        }
        moves.push(entry(trash.icon, trash.title, "Delete", triage(places::trash)));
        let picks = if many {
            vec![entry("x", tr!("Renunță la selecție"), "Esc", |w| w.stop_picking())]
        } else {
            let id = messages[0].id;
            let ticked = self.picked.borrow().as_ref().is_some_and(|p| p.contains(id));
            let count = self.everyone().len();
            let all = trn!(count, "Selectează toate ({n})", "Selectează toate ({n})", "Selectează toate ({n})");
            vec![
                entry("check", if ticked { tr!("Debifează") } else { tr!("Bifează") }, "X", move |w| w.toggle_pick(id)),
                entry("list-checks", &all, "Ctrl+A", |w| w.pick_all()),
            ]
        };
        vec![one, marks, moves, picks]
    }

    /// Tasta Menu: meniul dosarului sau al rândului cu focus.
    pub(super) fn show_row_menu_at_cursor(self: &Rc<Self>) -> bool {
        if self.sidebar.show_menu_at_focus() {
            return true;
        }
        if let Some(row) = self.focused_group() {
            let (x, y) = (32.0, f64::from(row.height()) / 2.0);
            row.press(Press::Menu(x, y));
            return true;
        }
        let id = self.focused_row().map(|row| row.id()).or(self.opened.get());
        let row = id.and_then(|id| self.live_rows().into_iter().find(|row| row.id() == id && row.is_mapped()));
        let Some(row) = row else { return false };
        let (x, y) = (32.0, f64::from(row.height()) / 2.0);
        self.row_clicked(&row, row.id(), Click::Menu(x, y));
        true
    }

    /// Un loc de pe rând, în coordonatele coloanei cu lista. Rândurile se refolosesc, deci
    /// meniul se leagă de coloană.
    pub(super) fn in_list(&self, row: &impl IsA<gtk::Widget>, x: f64, y: f64) -> (f64, f64) {
        let point = row.compute_point(&self.list.widget, &graphene::Point::new(x as f32, y as f32));
        point.map_or((x, y), |p| (f64::from(p.x()), f64::from(p.y())))
    }
}
