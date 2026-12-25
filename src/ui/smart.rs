//! Lista inteligentă din Inbox: ce e nou de la oameni, notificările și newsletterele strânse în câte un rând,
//! apoi ce s-a văzut deja. Sau aceleași trei feluri de mesaje, fiecare în cardul lui. Aici se hotărăște ce rânduri are și ce se face cu un grup întreg.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::group_row::{GroupRow, Press};
use super::list_choice;
use super::menus::entry;
use super::picking::Picks;
use super::row;
use super::sections::{CARDS, GATHERED, Item, NEW, Row, SEEN, Slot};
use super::sidebar::View;
use super::triage::{Undone, marked};
use super::window::{Window, or_default};
use super::widgets;
use crate::i18n;
use crate::imap::MailError;
use crate::model::{Kind, Mark, Message, Place, Role};
use crate::settings::ListLook;
use crate::text;

/// Cum se numesc grupurile, cu iconița lor. Numele se citește cu `name`.
pub const KINDS: [(Kind, &str, &str); 3] =
    [(Kind::Person, "user", mark!("Persoane")), (Kind::Notification, "bell", mark!("Notificări")), (Kind::Newsletter, "newspaper", mark!("Newslettere"))];

pub fn name(kind: Kind) -> &'static str {
    KINDS.iter().find(|(k, ..)| *k == kind).map_or("", |(_, _, name)| i18n::of(name))
}

pub fn icon(kind: Kind) -> &'static str {
    KINDS.iter().find(|(k, ..)| *k == kind).map_or("", |(_, icon, _)| icon)
}

/// Câte necitite se văd sub un grup închis; un card arată mereu atâtea, și dintre cele citite.
const PEEK: usize = 3;
/// Câte mesaje apar deodată într-un grup deschis, ca „Văzute” să nu ajungă prea departe.
pub const PAGE: usize = 50;
/// Câți expeditori se spun pe rândul grupului.
const NAMED: usize = 3;

/// Un grup strâns într-un singur rând.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub kind: Kind,
    pub open: bool,
    /// Titlul unui card.
    pub card: bool,
    /// Toate mesajele lui, și cele care nu se văd.
    pub ids: Vec<i64>,
    pub unread: Vec<i64>,
    /// „Banca, Curierul, Librăria și alții”, cei mai noi primii.
    pub senders: String,
    /// Ora celui mai nou mesaj.
    pub when: i64,
}

/// Rândul „Încă 50 (din 312)” de la sfârșitul unui grup deschis sau „Vezi toate (312)” al unui card închis.
#[derive(Debug, Clone, PartialEq)]
pub struct More {
    pub kind: Kind,
    pub closed: bool,
    shown: usize,
    total: usize,
}

impl More {
    pub fn title(&self) -> String {
        if self.closed {
            return trf!("Vezi toate ({total})", total = text::number(self.total));
        }
        let next = PAGE.min(self.total - self.shown);
        trn!(next, "Încă {n} (din {total})", "Încă {n} (din {total})", "Încă {n} (din {total})", total = text::number(self.total))
    }
}

/// Ce mai hotărăște rândurile, în afară de mesaje.
#[derive(Default)]
pub struct Look<'a> {
    /// Fiecare fel de mesaje în cardul lui.
    pub cards: bool,
    pub open: &'a [Kind],
    /// Câte mesaje arată fiecare grup deschis, dacă s-au cerut mai multe decât `PAGE`.
    pub limits: &'a [(Kind, usize)],
    /// Citite de când e deschisă lista: rămân printre cele noi.
    pub kept: &'a [i64],
    /// Marcate necitite de când e deschisă lista: rămân printre cele văzute.
    pub left: &'a [i64],
    /// Deschise de când e deschisă lista: se văd și dacă grupul lor e închis.
    pub stay: &'a [i64],
    /// Când a început ziua. Un mesaj întors azi din amânare stă printre cele noi.
    pub today: i64,
}

#[derive(Default)]
struct Pile {
    new: Vec<Message>,
    seen: Vec<Message>,
    senders: Vec<String>,
    when: Option<i64>,
}

impl Pile {
    fn add(&mut self, message: Message, new: bool) {
        self.when.get_or_insert(message.when());
        if self.senders.len() <= NAMED {
            let name = row::someone(&message, 40);
            if !self.senders.contains(&name) {
                self.senders.push(name);
            }
        }
        if new { self.new.push(message) } else { self.seen.push(message) }
    }

    fn rows(self, kind: Kind, look: &Look) -> Vec<Item> {
        let Some(when) = self.when else { return Vec::new() };
        let open = look.open.contains(&kind);
        let limit = match look.limits.iter().find(|(k, _)| *k == kind) {
            _ if !open => if look.cards { PEEK } else { PEEK.min(self.new.len()) },
            Some((_, limit)) => *limit,
            None => PAGE,
        };
        let mut senders = self.senders[..self.senders.len().min(NAMED)].join(", ");
        if self.senders.len() > NAMED {
            // traducere: {names} sunt expeditori, despărțiți prin virgule
            senders = trf!("{names} și alții", names = senders);
        }
        let all: Vec<Message> = self.new.into_iter().chain(self.seen).collect();
        let total = all.len();
        let group = Group {
            kind,
            open,
            card: look.cards,
            ids: all.iter().map(|m| m.id).collect(),
            unread: all.iter().filter(|m| !m.header.flags.seen).map(|m| m.id).collect(),
            senders,
            when,
        };
        let shown = all.into_iter().enumerate().filter(|(at, m)| *at < limit || look.stay.contains(&m.id));
        let mut rows = vec![Row::Group(group)];
        rows.extend(shown.map(|(_, message)| Row::Mail(message)));
        let shown = rows.len() - 1;
        if (open || look.cards) && shown < total {
            rows.push(Row::More(More { kind, closed: !open, shown, total }));
        }
        let section = if look.cards { CARDS + kind as u32 } else { GATHERED };
        let mut rows: Vec<Item> = rows.into_iter().map(|row| Item::new(row, section)).collect();
        if let Some(last) = rows.last_mut() {
            last.tail = look.cards;
        }
        rows
    }
}

/// Rândurile listei inteligente. `messages` vin de la cel mai nou la cel mai vechi.
pub fn arrange(messages: Vec<Message>, look: &Look) -> Vec<Item> {
    let mut piles: [Pile; 3] = Default::default();
    for message in messages {
        let new = !message.header.flags.seen || look.kept.contains(&message.id) || message.snoozed.is_some_and(|back| back >= look.today);
        let new = new && !look.left.contains(&message.id);
        piles[message.kind as usize].add(message, new);
    }
    let [people, notifications, newsletters] = piles;
    if look.cards {
        let piles = [(Kind::Person, people), (Kind::Notification, notifications), (Kind::Newsletter, newsletters)];
        return piles.into_iter().flat_map(|(kind, pile)| pile.rows(kind, look)).collect();
    }
    let mail = |messages: Vec<Message>, section| messages.into_iter().map(move |message| Item::new(Row::Mail(message), section));
    let mut items: Vec<Item> = mail(people.new, NEW).collect();
    items.extend(notifications.rows(Kind::Notification, look));
    items.extend(newsletters.rows(Kind::Newsletter, look));
    items.extend(mail(people.seen, SEEN));
    items
}

/// „Arhivezi 312 newslettere?” și ce se întâmplă cu ele.
fn question(group: &Group, every_account: bool) -> (String, String) {
    let title = match group.kind {
        Kind::Newsletter => trn!(group.ids.len(), "Arhivezi un newsletter?", "Arhivezi {n} newslettere?", "Arhivezi {n} de newslettere?"),
        Kind::Person => trn!(group.ids.len(), "Arhivezi un mesaj de la oameni?", "Arhivezi {n} mesaje de la oameni?", "Arhivezi {n} de mesaje de la oameni?"),
        Kind::Notification => trn!(group.ids.len(), "Arhivezi o notificare?", "Arhivezi {n} notificări?", "Arhivezi {n} de notificări?"),
    };
    let mut words = vec![if every_account {
        // traducere: „Se mută” e pentru unul sau mai multe mesaje
        tr!("Se mută din Inbox în arhivă, din toate conturile.").to_owned()
    } else {
        // traducere: „Se mută” e pentru unul sau mai multe mesaje
        tr!("Se mută din Inbox în arhivă.").to_owned()
    }];
    words.extend(match (group.unread.len(), group.kind) {
        (0, _) => None,
        // traducere: din notificările unui grup
        (n, Kind::Notification) => Some(trn!(n, "Una e necitită.", "{n} sunt necitite.", "{n} sunt necitite.")),
        // traducere: din mesajele sau newsletterele unui grup
        (n, _) => Some(trn!(n, "Unul e necitit.", "{n} sunt necitite.", "{n} sunt necitite.")),
    });
    words.push(tr!("Câteva secunde mai poți anula.").to_owned());
    (title, words.join(" "))
}

impl Window {
    /// Lista de acum are grupuri, în rânduri sau în carduri? Căutarea, filtrele și bifele cer una simplă, pe zile.
    pub(super) fn smart(&self) -> bool {
        self.settings.borrow().look != ListLook::Simple && self.view_role() == Some(Role::Inbox) && !self.filters.is_active() && self.query().is_empty() && !self.picking()
    }

    /// Rândurile listei inteligente, cu ce e deschis și ce trebuie să rămână la vedere.
    pub(super) fn arrange(&self, messages: Vec<Message>) -> Vec<Item> {
        let mut stay = self.stay.borrow_mut();
        if let Some(open) = self.opened.get().filter(|id| !stay.contains(id)) {
            stay.push(open);
        }
        let look = Look {
            cards: self.settings.borrow().look == ListLook::Cards,
            open: &self.settings.borrow().open_groups,
            limits: &self.limits.borrow(),
            kept: &self.keep.borrow(),
            left: &self.left.borrow(),
            stay: &stay,
            today: self.day.get().unwrap_or(i64::MAX),
        };
        arrange(messages, &look)
    }

    pub(super) fn set_look(self: &Rc<Self>, look: ListLook) {
        if self.settings.borrow().look != look {
            self.change_settings(|s| s.look = look);
            self.forget_kept();
            self.reload_messages();
        }
    }

    /// Tasta G: următorul fel de listă. Întoarce false unde lista e mereu cea simplă.
    pub(super) fn next_look(self: &Rc<Self>) -> bool {
        let free = self.can_choose();
        if free {
            let now = self.settings.borrow().look as usize;
            self.set_look(list_choice::LOOKS[(now + 1) % list_choice::LOOKS.len()].look);
        }
        free
    }

    pub(super) fn group(&self, kind: Kind) -> Option<Group> {
        self.items().find_map(|item| match &item.borrow::<Item>().row {
            Row::Group(group) if group.kind == kind => Some(group.clone()),
            _ => None,
        })
    }

    /// Cardul în care stă mesajul.
    pub(super) fn card_of(&self, id: i64) -> Option<Group> {
        self.items().find_map(|item| match &item.borrow::<Item>().row {
            Row::Group(group) if group.card && group.ids.contains(&id) => Some(group.clone()),
            _ => None,
        })
    }

    pub(super) fn group_pressed(self: &Rc<Self>, row: &GroupRow, slot: Slot, what: Press) {
        if what == Press::Row && let Some(at) = self.place(slot) {
            self.anchor(at);
        }
        match (slot, what) {
            (Slot::Group(kind), Press::Row) => self.toggle_group(kind),
            (Slot::Group(kind), Press::Read) => self.read_group(kind),
            (Slot::Group(kind), Press::Archive) => self.archive_group(kind),
            (Slot::Group(kind), Press::Menu(x, y)) => self.show_group_menu(kind, self.in_list(row, x, y)),
            (Slot::More(kind), Press::Row) if self.group(kind).is_some_and(|g| !g.open) => self.toggle_group(kind),
            (Slot::More(kind), Press::Row) => {
                let mut limits = self.limits.borrow_mut();
                match limits.iter_mut().find(|(k, _)| *k == kind) {
                    Some((_, limit)) => *limit += PAGE,
                    None => limits.push((kind, 2 * PAGE)),
                }
                drop(limits);
                self.reload_messages();
            }
            _ => {}
        }
    }

    fn toggle_group(self: &Rc<Self>, kind: Kind) {
        let Some(group) = self.group(kind) else { return };
        self.change_settings(|s| {
            s.open_groups.retain(|k| *k != kind);
            if !group.open {
                s.open_groups.push(kind);
            }
        });
        if group.open {
            // Închis de utilizator: sub el rămân doar cele necitite și mesajul deschis.
            self.keep.borrow_mut().retain(|id| !group.ids.contains(id));
            self.left.borrow_mut().retain(|id| !group.ids.contains(id));
            self.stay.borrow_mut().retain(|id| !group.ids.contains(id));
            self.limits.borrow_mut().retain(|(k, _)| *k != kind);
        }
        self.reload_messages();
    }

    pub(super) fn read_group(self: &Rc<Self>, kind: Kind) {
        let Some(unread) = self.group(kind).map(|g| g.unread).filter(|ids| !ids.is_empty()) else { return };
        self.mark(&unread, Mark::Seen, true);
        self.offer_undo(marked(unread.len(), Mark::Seen, true), Undone::Mark(unread, Mark::Seen, true));
    }

    /// Ce se vede tot, necitit, pleacă pe loc; altfel se întreabă întâi, cu numărul exact.
    pub(super) fn archive_group(self: &Rc<Self>, kind: Kind) {
        let Some(group) = self.group(kind) else { return };
        let order = self.order();
        if group.ids.len() == group.unread.len() && group.ids.iter().all(|id| order.contains(id)) {
            return self.move_messages(group.ids, Place::Archive);
        }
        let every = matches!(self.sidebar.selected(), View::Common(_)) && self.accounts.borrow().len() > 1;
        let (title, words) = question(&group, every);
        let alert = adw::AlertDialog::new(Some(&title), Some(&words));
        alert.add_responses(&[("cancel", tr!("Renunță")), ("archive", tr!("Arhivează"))]);
        alert.set_response_appearance("archive", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("archive"));
        alert.set_close_response("cancel");
        alert.connect_response(Some("archive"), glib::clone!(#[weak(rename_to = this)] self, move |_, _| {
            this.move_messages(group.ids.clone(), Place::Archive);
        }));
        alert.present(Some(&self.window));
    }

    pub(super) fn pick_group(self: &Rc<Self>, kind: Kind) {
        if let Some(group) = self.group(kind) {
            self.pick(Some(Picks::new(group.ids)));
            self.show_extra();
        }
    }

    fn show_group_menu(self: &Rc<Self>, kind: Kind, at: (f64, f64)) {
        let mut acts = Vec::new();
        if self.group(kind).is_some_and(|g| !g.unread.is_empty()) {
            acts.push(entry("mail-open", tr!("Marchează citite"), "U", move |w| w.read_group(kind)));
        }
        acts.push(entry("archive", tr!("Arhivează grupul"), "E", move |w| w.archive_group(kind)));
        let pick = vec![entry("list-checks", tr!("Selectează grupul"), "X", move |w| w.pick_group(kind))];
        self.popup_menu(self.list.widget.upcast_ref(), Some(at), vec![acts, pick]);
    }

    // --- grupul unui expeditor ---

    /// Persoane, Notificări sau Newslettere, pentru tot ce vine de la expeditorul acestui mesaj.
    pub(super) fn show_kinds(self: &Rc<Self>, message: &Message, parent: &gtk::Widget, at: Option<(f64, f64)>) {
        let menu = widgets::menu();
        menu.set_width_request(180);
        let popover = widgets::popover(parent, &menu);
        match at {
            Some(at) => super::menus::point(&popover, at),
            None => popover.set_halign(gtk::Align::End),
        }
        let who = row::someone(message, 40);
        for (kind, ..) in KINDS {
            let item = widgets::menu_choice(name(kind), kind == message.kind);
            let (address, who, now) = (message.header.from_addr.clone(), who.clone(), message.kind);
            item.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, #[weak] popover, move |_| {
                popover.popdown();
                if kind != now {
                    this.choose_kind(&address, &who, kind);
                }
            }));
            menu.append(&item);
        }
        widgets::popup_once(&popover);
    }

    pub(super) fn choose_kind(self: &Rc<Self>, address: &str, who: &str, kind: Kind) {
        let result = self.store.borrow_mut().choose_kind(address, Some(kind));
        match result {
            Ok(before) => {
                // traducere: {who} e un expeditor, iar {group} grupul lui de acum: Persoane, Notificări sau Newslettere
                let title = trf!("{who} e acum la {group}", who = who, group = name(kind));
                self.offer_undo(title, Undone::Kind(address.to_owned(), before));
                self.relay(None);
            }
            Err(e) => self.toast(&MailError::from(e).to_string()),
        }
    }

    pub(super) fn undo_kind(self: &Rc<Self>, address: &str, before: Option<Kind>) {
        or_default(self.store.borrow_mut().choose_kind(address, before));
        self.relay(None);
    }
}

/// Expeditorul poate fi mutat în alt grup? În Trimise și Ciorne el e chiar utilizatorul.
pub fn has_kind(message: &Message) -> bool {
    message.id > 0 && !matches!(message.role, Role::Sent | Role::Drafts) && !message.header.from_addr.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{LANGUAGES, testing::with};

    fn mail(id: i64, kind: Kind, seen: bool) -> Message {
        let mut m = Message {
            id, account_id: 1, folder_id: 1, role: Role::Inbox, header: Default::default(), preview: String::new(), snoozed: None, kind,
        };
        m.header.from_name = format!("Nume {}", id % 5);
        m.header.date = 1000 + id;
        m.header.flags.seen = seen;
        m
    }

    fn rows(messages: Vec<Message>, look: &Look) -> Vec<Slot> {
        let mut messages = messages;
        messages.sort_by_key(|m| std::cmp::Reverse(m.when()));
        let items = arrange(messages, look);
        assert!(items.is_sorted_by_key(|i| i.section));
        items.iter().map(Item::slot).collect()
    }

    use Kind::{Newsletter as N, Notification as A, Person as P};
    use Slot::Mail as M;

    #[test]
    fn people_come_first_and_groups_keep_to_one_row() {
        let mail = vec![mail(9, P, false), mail(8, A, true), mail(7, P, true), mail(6, N, true), mail(5, P, false), mail(4, A, true)];
        assert_eq!(rows(mail.clone(), &Look::default()), [M(9), M(5), Slot::Group(A), Slot::Group(N), M(7)]);
        assert_eq!(rows(mail[1..3].to_vec(), &Look::default()), [Slot::Group(A), M(7)]);
        assert!(rows(Vec::new(), &Look::default()).is_empty());
    }

    #[test]
    fn a_closed_group_shows_three_unread_and_what_is_open() {
        let mut all: Vec<Message> = (1..=9).map(|id| mail(id, N, id < 5)).collect();
        assert_eq!(rows(all.clone(), &Look::default()), [Slot::Group(N), M(9), M(8), M(7)]);
        // Citit acum, rămâne pe loc; cel deschis dintre cele vechi se vede și el.
        all[7].header.flags.seen = true;
        let look = Look { kept: &[8], stay: &[8, 2], ..Default::default() };
        assert_eq!(rows(all, &look), [Slot::Group(N), M(9), M(8), M(7), M(2)]);
    }

    #[test]
    fn cards_show_three_of_each_kind_read_or_not() {
        let mut all: Vec<Message> = (1..=8).map(|id| mail(id, N, id != 2)).collect();
        all.extend([mail(20, P, true), mail(21, A, true), mail(22, A, false)]);
        let cards = Look { cards: true, ..Default::default() };
        let expected = [Slot::Group(P), M(20), Slot::Group(A), M(22), M(21), Slot::Group(N), M(2), M(8), M(7), Slot::More(N)];
        assert_eq!(rows(all.clone(), &cards), expected);
        let mut newest = all.clone();
        newest.sort_by_key(|m| std::cmp::Reverse(m.when()));
        let items = arrange(newest, &cards);
        let tails: Vec<Slot> = items.iter().filter(|i| i.tail).map(Item::slot).collect();
        assert_eq!(tails, [M(20), M(21), Slot::More(N)]);
        assert!(matches!(&items[9].row, Row::More(more) if more.title() == "Vezi toate (8)"));
        // Deschis, le are pe toate și nu mai are ce arăta în plus.
        let open = rows(all, &Look { cards: true, open: &[N], ..Default::default() });
        assert_eq!((open.len(), open.last()), (14, Some(&M(1))));
    }

    #[test]
    fn a_mail_marked_unread_keeps_its_place() {
        let mail = vec![mail(9, P, true), mail(8, P, false), mail(7, P, true), mail(6, N, false), mail(5, N, true)];
        assert_eq!(rows(mail.clone(), &Look::default()), [M(8), Slot::Group(N), M(6), M(9), M(7)]);
        assert_eq!(rows(mail, &Look { left: &[8, 6], ..Default::default() }), [Slot::Group(N), M(9), M(8), M(7)]);
    }

    #[test]
    fn an_open_group_grows_by_pages() {
        let all: Vec<Message> = (1..=120).map(|id| mail(id, A, id != 3)).collect();
        let open = Look { open: &[A], ..Default::default() };
        let found = rows(all.clone(), &open);
        assert_eq!((found.len(), found[1], found[2]), (PAGE + 2, M(3), M(120)));
        assert_eq!(found.last(), Some(&Slot::More(A)));
        let found = rows(all.clone(), &Look { limits: &[(A, 100)], stay: &[1], ..Look { open: &[A], ..Default::default() } });
        assert_eq!((found.len(), found[101]), (103, M(1)));
        assert_eq!(rows(all, &Look { limits: &[(A, 150)], open: &[A], ..Default::default() }).len(), 121);
        assert_eq!(More { kind: A, closed: false, shown: 50, total: 312 }.title(), "Încă 50 (din 312)");
        assert_eq!(More { kind: A, closed: false, shown: 101, total: 120 }.title(), "Încă 19 (din 120)");
    }

    #[test]
    fn a_mail_that_came_back_today_is_new_again() {
        let mut back = mail(1, P, true);
        back.snoozed = Some(5000);
        let look = Look { today: 4000, ..Default::default() };
        assert_eq!(rows(vec![mail(2, P, true), back.clone()], &look), [M(1), M(2)]);
        let items = arrange(vec![back], &Look { today: 6000, ..Default::default() });
        assert_eq!(items[0].section, SEEN);
    }

    #[test]
    fn a_group_names_its_newest_senders() {
        let of = |ids: std::ops::RangeInclusive<i64>| {
            let items = arrange(ids.rev().map(|id| mail(id, N, id % 2 == 0)).collect(), &Look::default());
            let Row::Group(group) = &items[0].row else { panic!() };
            group.clone()
        };
        assert_eq!(of(1..=2).senders, "Nume 2, Nume 1");
        assert_eq!(of(1..=9).senders, "Nume 4, Nume 3, Nume 2 și alții");
        assert_eq!((of(1..=9).when, of(1..=9).unread, of(1..=9).ids.len()), (1009, vec![9, 7, 5, 3, 1], 9));
    }

    #[test]
    fn archiving_a_group_says_how_many() {
        let group = |kind, count: i64, unread: i64| Group { kind, open: false, card: false, ids: (0..count).collect(), unread: (0..unread).collect(), senders: String::new(), when: 0 };
        assert_eq!(question(&group(N, 312, 9), true), ("Arhivezi 312 newslettere?".into(), "Se mută din Inbox în arhivă, din toate conturile. 9 sunt necitite. Câteva secunde mai poți anula.".into()));
        assert_eq!(question(&group(A, 40, 0), false), ("Arhivezi 40 de notificări?".into(), "Se mută din Inbox în arhivă. Câteva secunde mai poți anula.".into()));
        assert_eq!(question(&group(A, 1, 0), false).0, "Arhivezi o notificare?");
        assert_eq!(question(&group(P, 21, 1), false), ("Arhivezi 21 de mesaje de la oameni?".into(), "Se mută din Inbox în arhivă. Unul e necitit. Câteva secunde mai poți anula.".into()));
        assert!(question(&group(A, 2, 1), false).1.contains(" Una e necitită. "));
        for language in &LANGUAGES {
            for (kind, n) in [P, A, N].into_iter().flat_map(|kind| [1, 2, 21, 1200].map(|n| (kind, n))) {
                let (title, words) = with(language.code, || question(&group(kind, n, n), true));
                let count = with(language.code, || text::number(n as usize));
                let whole = |text: &str| (n == 1 || text.contains(&count)) && !text.contains(['{', '}']);
                assert!(whole(&title) && whole(&words), "{}: {title} {words}", language.code);
            }
        }
    }
}
