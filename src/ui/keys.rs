//! Scurtăturile de la tastatură: ce comandă înseamnă fiecare tastă și lista lor.

use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::glib;

use super::reader::{Ask, Reader};
use super::group_row::{GroupRow, Press};
use super::row::Click;
use super::sections::Slot;
use super::window::Window;
use super::{places, widgets};
use crate::i18n;
use crate::model::{Place, Role};

/// Ce cere o tastă.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Do {
    /// Cu atâtea mesaje mai jos (sau mai sus) în listă.
    Step(i32),
    /// La fel, bifând pe drum.
    Extend(i32),
    /// Derulează mesajul deschis: true înseamnă în jos.
    Scroll(bool),
    OwnWindow,
    Reply,
    ReplyAll,
    Forward,
    Archive,
    Trash,
    Read,
    Star,
    Move,
    Snooze,
    Spam,
    Tick,
    TickAll,
    Untick,
    Search,
    Compose,
    /// Al câtelea element din bara laterală, de la 0.
    View(usize),
    FolderRead,
    /// Lista simplă sau cea inteligentă.
    Smart,
    Menu,
    Shortcuts,
    Print,
    Undo,
    Back,
}

impl Do {
    /// O tastă ținută apăsată repetă doar mersul prin listă și derularea.
    pub fn repeats(self) -> bool {
        matches!(self, Self::Step(_) | Self::Extend(_) | Self::Scroll(_) | Self::Undo | Self::Back)
    }
}

/// Literele rămân aceleași și cu tastatura pe alt alfabet: în locul lui „ф” se ia „a” de pe aceeași
/// tastă. `keys`: ce mai scrie tasta în toate așezările instalate, cu nivelul fiecăreia (0 e fără Shift).
/// O literă latină cu semne, ca „ș”, nu se schimbă: ea se scrie dinadins.
fn latin(key: Key, keys: &[(i32, Key)]) -> Key {
    if !foreign(key) {
        return key;
    }
    let mut plain = keys.iter().filter(|(level, _)| *level == 0).map(|(_, key)| *key);
    plain.find(|key| key.to_unicode().is_some_and(|c| c.is_ascii_alphabetic())).unwrap_or(key)
}

fn foreign(key: Key) -> bool {
    key.to_unicode().is_some_and(|c| c > '\u{36F}' && c.is_alphabetic())
}

/// Tasta apăsată, așa cum o înțelege `command`; `code` e numărul ei de pe tastatură.
pub fn typed(window: &impl IsA<gtk::Widget>, key: Key, code: u32) -> Key {
    if !foreign(key) {
        return key;
    }
    let all = gtk::prelude::WidgetExt::display(window).map_keycode(code).unwrap_or_default();
    latin(key, &all.iter().map(|(place, key)| (place.level(), *key)).collect::<Vec<_>>())
}

pub fn command(key: Key, modifiers: ModifierType) -> Option<Do> {
    let held = modifiers & (ModifierType::CONTROL_MASK | ModifierType::ALT_MASK | ModifierType::SUPER_MASK);
    let shift = modifiers.contains(ModifierType::SHIFT_MASK);
    // Majusculele vin și de la Caps Lock, deci contează doar litera.
    let letter = key.to_unicode().map(|c| c.to_ascii_lowercase());
    if held == ModifierType::CONTROL_MASK {
        return Some(match letter? {
            'a' if shift => Do::Untick,
            'a' => Do::TickAll,
            'z' if !shift => Do::Undo,
            'u' if shift => Do::FolderRead,
            'p' if !shift => Do::Print,
            '?' => Do::Shortcuts,
            n @ '1'..='9' => Do::View(n as usize - '1' as usize),
            _ => return None,
        });
    }
    if !held.is_empty() {
        return None;
    }
    Some(match key {
        Key::Down | Key::KP_Down if shift => Do::Extend(1),
        Key::Up | Key::KP_Up if shift => Do::Extend(-1),
        Key::Down | Key::KP_Down => Do::Step(1),
        Key::Up | Key::KP_Up => Do::Step(-1),
        Key::Return | Key::KP_Enter | Key::ISO_Enter if !shift => Do::OwnWindow,
        Key::space | Key::KP_Space => Do::Scroll(!shift),
        Key::Delete | Key::KP_Delete | Key::BackSpace if !shift => Do::Trash,
        Key::Menu => Do::Menu,
        Key::F10 if shift => Do::Menu,
        Key::Escape => Do::Back,
        _ => match letter? {
            'j' => Do::Step(1),
            'k' => Do::Step(-1),
            'r' => Do::Reply,
            'a' => Do::ReplyAll,
            'f' => Do::Forward,
            'e' => Do::Archive,
            'u' => Do::Read,
            's' => Do::Star,
            'm' => Do::Move,
            'b' => Do::Snooze,
            'x' => Do::Tick,
            'n' => Do::Compose,
            'g' => Do::Smart,
            '!' => Do::Spam,
            '/' => Do::Search,
            '?' => Do::Shortcuts,
            _ => return None,
        },
    })
}

/// Tastele pe care lista, textul mesajului sau (Escape) un mesaj scurt de jos le-ar opri
/// înainte să ajungă la fereastră.
pub fn is_early(what: Do) -> bool {
    matches!(what, Do::Trash | Do::TickAll | Do::Untick | Do::Back)
}

/// Un grup din fereastra „Scurtături”: titlul, apoi tastele și ce fac. Se citesc cu `i18n::of`.
type Group = (&'static str, &'static [(&'static str, &'static str)]);

/// Pe coloane: câte două grupuri una sub alta.
const GROUPS: [Group; 4] = [
    (mark!("Prin mesaje"), &[
        ("J K · ↓ ↑", mark!("Mesajul următor, cel dinainte")),
        (mark!("Spațiu"), mark!("Derulează mesajul")),
        ("Enter", mark!("Deschide în fereastra lui")),
        ("Esc", mark!("Înapoi")),
        ("/ · Ctrl F", mark!("Caută")),
        ("Ctrl 1 … 9", mark!("Dosarele din bara laterală")),
        ("F6", mark!("Dosare, listă, mesaj")),
        ("G", mark!("Alt fel de listă în Inbox")),
        ("F5", mark!("Verifică mesajele noi")),
        ("Ctrl W", mark!("Închide fereastra")),
        ("Ctrl Q", mark!("Oprește aplicația")),
        ("?", mark!("Lista aceasta")),
    ]),
    (mark!("Scriere"), &[
        ("N · Ctrl N", mark!("Mesaj nou")),
        ("R · Ctrl R", mark!("Răspunde")),
        ("A · Ctrl Shift R", mark!("Răspunde tuturor")),
        ("F", mark!("Redirecționează")),
        ("Ctrl Enter", mark!("Trimite mesajul scris")),
    ]),
    (mark!("Pe mesaj"), &[
        ("E", mark!("Arhivează")),
        ("Delete", mark!("Șterge")),
        ("U", mark!("Citit sau necitit")),
        ("S", mark!("Stea")),
        ("M", mark!("Mută în…")),
        ("B", mark!("Amână")),
        ("!", mark!("Marchează ca spam")),
        ("Ctrl P", mark!("Tipărește")),
        ("Ctrl Z", mark!("Anulează")),
    ]),
    (mark!("Mai multe deodată"), &[
        (mark!("X · Ctrl clic"), mark!("Bifează")),
        ("Shift ↑ ↓", mark!("Bifează pe rând")),
        (mark!("Shift clic"), mark!("Bifează până aici")),
        ("Ctrl A", mark!("Selectează toate")),
        ("Ctrl Shift A", mark!("Renunță la selecție")),
        ("Ctrl Shift U", mark!("Tot dosarul citit")),
    ]),
];

fn group(title: &'static str, lines: &[(&'static str, &'static str)]) -> gtk::Box {
    let group = widgets::column(8);
    group.set_width_request(304);
    group.append(&widgets::heading(i18n::of(title), &["t-title"]));
    for (keys, what) in lines {
        let words = widgets::paragraph(i18n::of(what), &["t-ui"]);
        words.set_hexpand(true);
        let line = widgets::row(4);
        line.append(&words);
        for key in i18n::of(keys).split_whitespace() {
            // Semnele dintre taste nu sunt și ele taste.
            let sign = widgets::label(key, if matches!(key, "…" | "·") { &["t-meta", "ink-3"] } else { &["t-meta", "keycap"] });
            sign.set_xalign(0.5);
            line.append(&sign);
        }
        group.append(&line);
    }
    group
}

pub fn show_shortcuts(parent: &impl IsA<gtk::Widget>) {
    let columns = adw::WrapBox::builder().child_spacing(40).line_spacing(24).build();
    for groups in GROUPS.chunks(2) {
        let column = widgets::column(24);
        for (title, lines) in groups {
            column.append(&group(title, lines));
        }
        columns.append(&column);
    }
    columns.set_margin_start(24);
    columns.set_margin_end(24);
    columns.set_margin_bottom(24);
    let title = widgets::label(tr!("Scurtături"), &["t-subject"]);
    title.set_hexpand(true);
    let close = widgets::icon_button("x", tr!("Închide"));
    let head = widgets::row(8);
    head.set_margin_start(24);
    head.set_margin_end(12);
    head.set_margin_top(12);
    head.set_margin_bottom(12);
    head.append(&title);
    head.append(&close);
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&columns)
        .focusable(true)
        .build();
    let content = widgets::column(0);
    content.append(&head);
    content.append(&scroller);
    let dialog = adw::Dialog::builder().title(tr!("Scurtături")).child(&content).content_width(704).build();
    close.connect_clicked(glib::clone!(#[weak] dialog, move |_| {
        dialog.close();
    }));
    // Nu butonul de închidere: așa săgețile derulează lista când fereastra e mică.
    dialog.set_focus(Some(&scroller));
    dialog.present(Some(parent));
}

impl Window {
    pub(super) fn connect_keys(self: &Rc<Self>) {
        // Textul mesajului și lista au propriile Delete și Ctrl+A, care ar opri tasta înainte
        // să ajungă la fereastră. Restul rămân mai jos: Escape închide întâi meniurile.
        let first = gtk::EventControllerKey::new();
        first.set_propagation_phase(gtk::PropagationPhase::Capture);
        first.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, code, modifiers| {
                let key = typed(&this.window, key, code);
                match command(key, modifiers) {
                    Some(what) if is_early(what) => this.key_pressed(key, modifiers),
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        first.connect_key_released(glib::clone!(#[weak(rename_to = this)] self, move |_, _, _, _| this.repeat.set(None)));
        self.window.add_controller(first);

        // Taste simple, doar când nu se scrie nimic: ajung aici după câmpurile de text.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, code, modifiers| this.key_pressed(typed(&this.window, key, code), modifiers)
        ));
        self.window.add_controller(keys);
    }

    /// Se scrie într-un câmp, sau e deschis un meniu ori o întrebare care primește ea tastele?
    fn keys_belong_elsewhere(&self) -> bool {
        // Altfel Delete ar șterge pe la spatele întrebării.
        if self.window.visible_dialog().is_some() || self.choice.is_open() {
            return true;
        }
        gtk::prelude::GtkWindowExt::focus(&self.window).is_some_and(|focus| {
            focus.is::<gtk::Text>() || focus.ancestor(gtk::Popover::static_type()).is_some_and(|p| p.is_visible())
        })
    }

    pub(super) fn key_pressed(self: &Rc<Self>, key: Key, modifiers: ModifierType) -> glib::Propagation {
        if self.choice.is_open() && command(key, modifiers) == Some(Do::Back) {
            self.choice.close();
            return glib::Propagation::Stop;
        }
        let Some(what) = command(key, modifiers).filter(|_| !self.keys_belong_elsewhere()) else {
            return glib::Propagation::Proceed;
        };
        // Săgețile duc focusul mai departe când el e pe un buton.
        let arrow = matches!(key, Key::Down | Key::KP_Down | Key::Up | Key::KP_Up);
        if arrow && gtk::prelude::GtkWindowExt::focus(&self.window).is_some() && self.focused_slot().is_none() {
            return glib::Propagation::Proceed;
        }
        if !what.repeats() && self.repeat.replace(Some(key)) == Some(key) {
            return glib::Propagation::Stop;
        }
        if self.obey_key(what) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
    }

    /// Întoarce false când comanda nu are aici niciun rost.
    fn obey_key(self: &Rc<Self>, what: Do) -> bool {
        if let Some(done) = self.obey_on_group(what) {
            return done;
        }
        // Cu mai multe bifate, în dreapta e rezumatul lor, deci nu se răspunde unuia nevăzut.
        let read_one = self.pages.visible_child_name().as_deref() == Some("reader");
        match what {
            Do::Step(by) => self.step(by),
            Do::Extend(by) => self.extend(by),
            Do::Scroll(down) if read_one => return scroll(&self.reader, down),
            Do::OwnWindow if !self.picking() => match self.opened.get() {
                Some(id) => self.open_window(id),
                None => return false,
            },
            Do::Reply if read_one => self.ask(Ask::Reply),
            Do::ReplyAll if read_one => self.ask(Ask::ReplyAll),
            Do::Forward if read_one => self.ask(Ask::Forward),
            Do::Print if read_one => self.ask(Ask::Print),
            Do::Scroll(_) | Do::OwnWindow | Do::Reply | Do::ReplyAll | Do::Forward | Do::Print => {}
            Do::Archive => self.triage(&self.chosen(), places::archive),
            Do::Trash => self.triage(&self.chosen(), places::trash),
            Do::Read => self.toggle_read(),
            Do::Star => self.toggle_star(),
            Do::Move => self.show_places(&self.chosen()),
            Do::Snooze => self.snooze(self.chosen().iter().map(|m| m.id).collect()),
            Do::Spam => self.mark_spam(),
            Do::Tick => {
                // Fără un loc în listă, se începe cu primul mesaj.
                let id = self.cursor().and_then(|at| self.mail_at(at)).or_else(|| self.order().first().copied());
                if let Some(id) = id {
                    self.show_list();
                    self.toggle_pick(id);
                }
            }
            Do::TickAll => {
                self.show_list();
                self.pick_all();
            }
            Do::Untick => self.stop_picking(),
            Do::Search => self.open_search(),
            Do::Compose => self.compose_new(),
            Do::View(n) => return self.sidebar.select_nth(n),
            Do::FolderRead => self.mark_folder_read(),
            Do::Smart => return self.next_look(),
            Do::Menu => return self.show_row_menu_at_cursor(),
            Do::Shortcuts => show_shortcuts(&self.window),
            Do::Undo => self.undo_last(),
            Do::Back if self.shell.is_open() => self.shell.show(false),
            Do::Back if self.picking() => self.stop_picking(),
            Do::Back if self.searching() => self.close_search(),
            Do::Back if self.inner.is_collapsed() => self.show_list(),
            Do::Back => return false,
        }
        true
    }

    /// Cu tastatura se ajunge și pe rândul unui grup; atunci tastele îl privesc pe el, nu mesajul deschis mai demult.
    fn obey_on_group(self: &Rc<Self>, what: Do) -> Option<bool> {
        let slot = self.focused_group()?.slot()?;
        match (slot, what) {
            (Slot::Group(kind), Do::Read) => self.read_group(kind),
            (Slot::Group(kind), Do::Archive) => self.archive_group(kind),
            (Slot::Group(kind), Do::Tick) => self.pick_group(kind),
            (_, Do::Read | Do::Archive | Do::Tick | Do::Trash | Do::Star | Do::Move | Do::Snooze | Do::Spam) => {}
            _ => return None,
        }
        Some(true)
    }

    /// Pe o coloană, bifele nu s-ar vedea în spatele mesajului.
    fn show_list(&self) {
        self.inner.set_show_content(false);
    }

    fn mark_spam(self: &Rc<Self>) {
        let chosen = self.chosen();
        let ids: Vec<i64> = chosen.iter().filter(|m| !matches!(m.role, Role::Junk | Role::Sent | Role::Drafts)).map(|m| m.id).collect();
        if !ids.is_empty() {
            self.stop_picking();
            self.move_messages(ids, Place::Junk);
        }
    }

    /// Rândul de la care pornesc săgețile și X. Cât se bifează, focusul umblă separat de mesajul
    /// deschis; altfel contează cel deschis, chiar dacă focusul a rămas pe ultimul rând bifat.
    pub(super) fn cursor(&self) -> Option<u32> {
        if let Some(slot) = self.focused_group().and_then(|row| row.slot()) {
            return self.place(slot);
        }
        let focused = || self.focused_row().and_then(|row| self.position(row.id()));
        let opened = || self.opened.get().and_then(|id| self.position(id));
        let chosen = || Some(self.list.selection.selected()).filter(|at| *at != gtk::INVALID_LIST_POSITION);
        // Un mesaj din conversație nu e în listă; se pleacă de la cel de la care s-a ajuns la el.
        let origin = || self.guest.borrow().as_ref().and_then(|g| g.origin).and_then(|id| self.position(id));
        if self.picking() { focused().or_else(opened) } else { chosen().or_else(focused).or_else(origin) }
    }

    fn step(self: &Rc<Self>, by: i32) {
        // Cine citește textul mesajului rămâne cu focusul acolo.
        let focus = self.picking() || gtk::prelude::GtkWindowExt::focus(&self.window).is_none() || self.focused_slot().is_some();
        let at = match self.cursor() {
            None => self.order().first().and_then(|id| self.position(*id)),
            // Un grup nu se deschide în dreapta, deci fără focus se trece peste el.
            Some(at) if !focus => self.mail_from(at, by),
            Some(at) => Some(at.saturating_add_signed(by).min(self.list.model.n_items().saturating_sub(1))),
        };
        let Some(at) = at else { return };
        if !self.picking() && self.mail_at(at).is_some() {
            self.list.selection.set_selected(at);
        }
        if focus {
            gtk::prelude::GtkWindowExt::set_focus_visible(&self.window, true);
        }
        // GTK mută focusul doar în lista care îl are deja, iar pe un grup nimic altceva nu arată unde s-a ajuns.
        if self.mail_at(at).is_none() && self.focused_slot().is_none() && let Some(view) = self.list.scroller.child() {
            view.grab_focus();
        }
        self.scroll_to(at, if focus { gtk::ListScrollFlags::FOCUS } else { gtk::ListScrollFlags::NONE });
    }

    /// F6: focusul trece la bara laterală, la listă sau la mesaj, fără să ocolească prin toate dosarele.
    pub(super) fn step_pane(&self, by: isize) {
        if self.window.visible_dialog().is_some() || self.choice.is_open() {
            return;
        }
        let all: [&gtk::Widget; 3] = [self.sidebar.widget.upcast_ref(), self.list.widget.upcast_ref(), self.pages.upcast_ref()];
        // Sub bara laterală deschisă peste listă nu ajunge focusul, iar fără mesaj în dreapta sunt doar butoanele ferestrei.
        let read = self.opened.get().is_some() || self.picking();
        let open = [true, !self.shell.is_open(), !self.shell.is_open() && read];
        let panes: Vec<_> = all.into_iter().zip(open).filter(|(pane, open)| *open && pane.is_mapped()).map(|(pane, _)| pane).collect();
        let count = panes.len() as isize;
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        let now = focus.and_then(|focus| panes.iter().position(|pane| focus.is_ancestor(*pane))).map_or(if by > 0 { -1 } else { count }, |at| at as isize);
        gtk::prelude::GtkWindowExt::set_focus_visible(&self.window, true);
        // O coloană în care nu e nimic de atins se sare.
        for step in 1..=count {
            let pane = panes[(now + by * step).rem_euclid(count) as usize];
            let list = self.list.scroller.child().filter(|view| *pane == self.list.widget && view.is_mapped());
            let done = match list {
                Some(view) => view.grab_focus(),
                None if *pane == self.sidebar.widget => self.sidebar.focus(),
                None => pane.child_focus(gtk::DirectionType::TabForward),
            };
            if done {
                return;
            }
        }
    }

    fn extend(self: &Rc<Self>, by: i32) {
        let Some(from) = self.cursor() else { return };
        // Prima apăsare bifează și mesajul de la care se pornește.
        let start = self.mail_at(from);
        let Some(to) = self.mail_from(from, by).or(start.is_some().then_some(from)) else { return };
        self.show_list();
        gtk::prelude::GtkWindowExt::set_focus_visible(&self.window, true);
        self.scroll_to(to, gtk::ListScrollFlags::FOCUS);
        if let Some(id) = self.mail_at(to).filter(|id| *id > 0) {
            self.pick_to(start, id);
        }
    }

    /// Primul mesaj de după `at`, sau de dinainte, dacă `by` e negativ.
    fn mail_from(&self, at: u32, by: i32) -> Option<u32> {
        let last = self.list.model.n_items().saturating_sub(1);
        let next = |at: &u32| at.checked_add_signed(by).filter(|at| *at <= last);
        std::iter::successors(next(&at), next).find(|at| self.mail_at(*at).is_some())
    }

    /// Enter și Spațiu pe rândul cu focus, și săgețile cu Shift, pe care lista le-ar opri.
    pub(super) fn row_key(self: &Rc<Self>, key: Key, modifiers: ModifierType) -> glib::Propagation {
        if let Some(row) = self.focused_group() {
            return self.group_key(&row, key, modifiers);
        }
        let Some(row) = self.focused_row() else { return glib::Propagation::Proceed };
        let id = row.id();
        match command(key, modifiers) {
            Some(Do::Extend(_)) => return self.key_pressed(key, modifiers),
            // În selecția multiplă săgețile mută doar locul, nu deschid.
            Some(Do::Step(_)) if self.picking() || (self.opened.get().is_some() && self.opened.get() != Some(id)) => return self.key_pressed(key, modifiers),
            Some(Do::OwnWindow | Do::Scroll(_)) => {}
            _ => return glib::Propagation::Proceed,
        }
        // Mesajul deja la vedere se derulează sau se deschide în fereastra lui.
        let seen = !self.inner.is_collapsed() || self.inner.shows_content();
        if !self.picking() && self.opened.get() == Some(id) && seen && !self.reader.failed() {
            return self.key_pressed(key, modifiers);
        }
        if !self.picking() && id > 0 {
            self.list.selection.set_selected(self.position(id).unwrap_or(gtk::INVALID_LIST_POSITION));
        }
        self.row_clicked(&row, id, Click::Row);
        glib::Propagation::Stop
    }

    fn group_key(self: &Rc<Self>, row: &GroupRow, key: Key, modifiers: ModifierType) -> glib::Propagation {
        match command(key, modifiers) {
            Some(Do::Step(_) | Do::Extend(_)) => self.key_pressed(key, modifiers),
            Some(Do::OwnWindow | Do::Scroll(true)) => {
                // Ținută apăsată, tasta l-ar deschide și închide întruna.
                if self.repeat.replace(Some(key)) != Some(key) {
                    row.press(Press::Row);
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    }
}

/// Derulează mesajul cu aproape o pagină.
pub fn scroll(reader: &Reader, down: bool) -> bool {
    let page = scroller(reader.widget.upcast_ref());
    let way = if down { gtk::ScrollType::PageDown } else { gtk::ScrollType::PageUp };
    page.is_some_and(|page| page.emit_scroll_child(way, false))
}

/// Zona care se derulează din mesajul deschis: prima care se vede.
fn scroller(widget: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if widget.is_mapped() {
            let found = widget.clone().downcast().ok().or_else(|| scroller(&widget));
            if found.is_some() {
                return found;
            }
        }
        child = widget.next_sibling();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: ModifierType = ModifierType::empty();
    const CTRL: ModifierType = ModifierType::CONTROL_MASK;
    const SHIFT: ModifierType = ModifierType::SHIFT_MASK;

    #[test]
    fn plain_keys() {
        for (key, what) in [
            (Key::j, Do::Step(1)), (Key::K, Do::Step(-1)), (Key::Down, Do::Step(1)), (Key::r, Do::Reply), (Key::a, Do::ReplyAll),
            (Key::f, Do::Forward), (Key::E, Do::Archive), (Key::Delete, Do::Trash), (Key::BackSpace, Do::Trash), (Key::u, Do::Read),
            (Key::s, Do::Star), (Key::m, Do::Move), (Key::b, Do::Snooze), (Key::x, Do::Tick), (Key::slash, Do::Search),
            (Key::KP_Divide, Do::Search), (Key::n, Do::Compose), (Key::g, Do::Smart), (Key::Return, Do::OwnWindow), (Key::space, Do::Scroll(true)), (Key::Menu, Do::Menu),
        ] {
            assert_eq!(command(key, NONE), Some(what), "{key:?}");
        }
        assert_eq!(command(Key::exclam, SHIFT), Some(Do::Spam));
        assert_eq!(command(Key::question, SHIFT), Some(Do::Shortcuts));
        assert_eq!(command(Key::space, SHIFT), Some(Do::Scroll(false)));
        assert_eq!(command(Key::Down, SHIFT), Some(Do::Extend(1)));
        assert_eq!(command(Key::F10, SHIFT), Some(Do::Menu));
        for key in [Key::q, Key::_1, Key::F10, Key::Tab, Key::Home, Key::Shift_L] {
            assert_eq!(command(key, NONE), None, "{key:?}");
        }
    }

    #[test]
    fn keys_with_control() {
        assert_eq!(command(Key::a, CTRL), Some(Do::TickAll));
        assert_eq!(command(Key::A, CTRL), Some(Do::TickAll)); // Caps Lock
        assert_eq!(command(Key::A, CTRL | SHIFT), Some(Do::Untick));
        assert_eq!(command(Key::U, CTRL | SHIFT), Some(Do::FolderRead));
        assert_eq!(command(Key::u, CTRL), None);
        assert_eq!((command(Key::p, CTRL), command(Key::P, CTRL | SHIFT)), (Some(Do::Print), None));
        assert_eq!(command(Key::z, CTRL), Some(Do::Undo));
        assert_eq!(command(Key::Z, CTRL | SHIFT), None);
        assert_eq!(command(Key::question, CTRL | SHIFT), Some(Do::Shortcuts));
        assert_eq!((command(Key::_1, CTRL), command(Key::KP_9, CTRL)), (Some(Do::View(0)), Some(Do::View(8))));
        assert_eq!(command(Key::_0, CTRL), None);
        // Restul combinațiilor sunt ale sistemului sau acțiuni ale ferestrei.
        for key in [Key::e, Key::r, Key::n, Key::f, Key::w, Key::q, Key::Delete, Key::Return] {
            assert_eq!(command(key, CTRL), None, "{key:?}");
            assert_eq!(command(key, ModifierType::ALT_MASK), None, "{key:?}");
            assert_eq!(command(key, ModifierType::SUPER_MASK), None, "{key:?}");
        }
    }

    #[test]
    fn letters_work_with_another_alphabet() {
        // Cu engleza și rusa instalate, tasta A dă „a” și „ф”, fiecare și cu Shift.
        let a = [(0, Key::a), (1, Key::A), (0, Key::Cyrillic_ef), (1, Key::Cyrillic_EF)];
        assert_eq!((latin(Key::Cyrillic_ef, &a), latin(Key::Cyrillic_EF, &a)), (Key::a, Key::a));
        assert_eq!(command(latin(Key::Cyrillic_EF, &a), CTRL | SHIFT), Some(Do::Untick));
        assert_eq!(latin(Key::Cyrillic_ef, &[(0, Key::Cyrillic_ef), (0, Key::q)]), Key::q);
        // Fără o așezare latină, sau pe o tastă cu semne, rămâne ce s-a scris.
        assert_eq!(latin(Key::Cyrillic_ef, &a[2..]), Key::Cyrillic_ef);
        assert_eq!(latin(Key::Cyrillic_zhe, &[(0, Key::semicolon), (1, Key::A), (0, Key::Cyrillic_zhe)]), Key::Cyrillic_zhe);
        assert_eq!(latin(Key::Greek_alpha, &a[..2]), Key::a);
        for key in [Key::z, Key::Down, Key::question, Key::scedilla, Key::aogonek, Key::KP_9] {
            assert_eq!(latin(key, &a), key, "{key:?}");
        }
    }

    #[test]
    fn holding_a_key_never_repeats_a_change() {
        for what in [Do::Archive, Do::Trash, Do::Read, Do::Star, Do::Spam, Do::Tick, Do::Compose, Do::Reply, Do::Snooze, Do::FolderRead, Do::Smart] {
            assert!(!what.repeats(), "{what:?}");
        }
        assert!(Do::Step(1).repeats() && Do::Extend(-1).repeats() && Do::Scroll(true).repeats());
    }
}
