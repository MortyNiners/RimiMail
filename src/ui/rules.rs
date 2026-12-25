//! Regulile: „Mută mereu de la expeditor…” din meniul unui mesaj și pagina lor din Setări.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::bubble::Knob;
use super::places::{self, Target};
use super::preferences::{Host, section};
use super::segments::Segments;
use super::sidebar::{role_icon, role_name};
use super::triage::{UNDO_SECONDS, Undone};
use super::window::{Window, or_default};
use super::{row, smart, widgets};
use crate::engine::{self, Command};
use crate::imap::{self, MailError};
use crate::model::{Account, Folder, Message, Place, Role};
use crate::rules::{self, Action, Field, Rule};
use crate::text;

/// Ce face o regulă și pentru ce cont: un dosar e mereu al unuia, restul e pentru toate.
type Deed = (Action, Option<i64>);

/// Unde poate muta o regulă: arhiva și dosarele proprii, ale unui cont sau ale tuturor.
fn destinations(folders: &[Folder], accounts: &[Account], account: Option<i64>) -> Vec<Target<Deed>> {
    let own = || folders.iter().filter(|f| account.is_none_or(|a| a == f.account_id));
    let archive = own().any(|f| f.role == Role::Archive).then(|| Target {
        place: (Action::Archive, None),
        icon: role_icon(Role::Archive),
        title: role_name(Role::Archive).to_owned(),
    });
    let folders = own().filter(|f| f.role == Role::Other).map(|f| Target {
        place: (Action::Folder(f.name.clone()), Some(f.account_id)),
        icon: role_icon(Role::Other),
        title: if account.is_some() { text::header_line(&f.title, 200) } else { folder_title(f, accounts) },
    });
    archive.into_iter().chain(folders).collect()
}

/// Numele dosarului; când sunt mai multe conturi, și al cui e.
fn folder_title(folder: &Folder, accounts: &[Account]) -> String {
    let title = text::header_line(&folder.title, 200);
    match accounts.iter().find(|a| a.id == folder.account_id) {
        Some(account) if accounts.len() > 1 => format!("{title} · {}", account.settings.name),
        _ => title,
    }
}

/// Tot ce poate face o regulă făcută în Setări.
fn deeds(folders: &[Folder], accounts: &[Account]) -> Vec<Target<Deed>> {
    let mut all = vec![
        Target { place: (Action::Seen, None), icon: "mail-open", title: tr!("Marchează citit").to_owned() },
        Target { place: (Action::Star, None), icon: "star", title: tr!("Adaugă stea").to_owned() },
    ];
    all.extend(destinations(folders, accounts, None));
    all
}

/// Ce face regula, în cuvinte; None dacă dosarul ei nu mai există.
fn deed_title(rule: &Rule, folders: &[Folder], accounts: &[Account]) -> Option<String> {
    if rule.action == Action::Archive {
        return Some(role_name(Role::Archive).to_owned());
    }
    let same = |t: &Target<Deed>| t.place.0 == rule.action && (t.place.1.is_none() || t.place.1 == rule.account);
    deeds(folders, accounts).into_iter().find(same).map(|t| t.title)
}

fn condition(rule: &Rule) -> String {
    match rule.field {
        Field::From => trf!("De la {who}", who = rule.value),
        Field::Subject => trf!("Subiectul conține „{text}”", text = rule.value),
    }
}

fn shown(rule: &Rule, folders: &[Folder], accounts: &[Account]) -> Shown {
    let deed = deed_title(rule, folders, accounts);
    let raw = if let Action::Folder(name) = &rule.action { imap::utf7(name) } else { String::new() };
    let there = deed.is_some();
    (rule.id, condition(rule), deed.unwrap_or(raw), there)
}

// --- din meniul unui mesaj ---

impl Window {
    /// Adresa pentru care se poate face o regulă de mutare din meniul mesajului.
    pub(super) fn rule_sender(&self, message: &Message) -> Option<String> {
        let fits = smart::has_kind(message) && !matches!(message.role, Role::Junk | Role::Trash);
        let address = rules::check(Field::From, &message.header.from_addr).filter(|a| fits && a.contains('@'))?;
        let any = !destinations(&self.folders.borrow(), &[], Some(message.account_id)).is_empty();
        any.then_some(address)
    }

    /// Unde să ajungă de acum tot ce vine de la expeditorul mesajului.
    pub(super) fn show_rule_places(self: &Rc<Self>, message: &Message, parent: &gtk::Widget, at: Option<(f64, f64)>) {
        let Some(value) = self.rule_sender(message) else { return };
        let who = row::someone(message, 40);
        let targets = destinations(&self.folders.borrow(), &self.accounts.borrow(), Some(message.account_id));
        places::open_menu(parent, at, targets, glib::clone!(#[weak(rename_to = this)] self, move |target| {
            let (action, account) = target.place.clone();
            let rule = Rule { id: 0, field: Field::From, value: value.clone(), action, account, created: engine::now() };
            this.ask_rule(rule, &who, &target.title);
        }));
    }

    fn ask_rule(self: &Rc<Self>, rule: Rule, who: &str, folder: &str) {
        let there = or_default(self.store.borrow().covered(&rule));
        let title = match rule.action {
            Action::Archive => trf!("Arhivezi mereu mesajele de la {who}?", who = who),
            _ => trf!("Muți mereu în „{folder}” mesajele de la {who}?", folder = folder, who = who),
        };
        let alert = adw::AlertDialog::new(Some(&title), Some(tr!("Cele noi ajung direct acolo, cât RimiMail e pornit.")));
        let too = gtk::Switch::builder().active(!there.is_empty()).css_classes(["rm"]).build();
        if !there.is_empty() {
            let words = trn!(
                there.len(),
                "Mută și mesajul care e acum în Inbox",
                "Mută și cele {n} mesaje care sunt acum în Inbox",
                "Mută și cele {n} de mesaje care sunt acum în Inbox"
            );
            too.update_property(&[gtk::accessible::Property::Label(&words)]);
            let label = widgets::paragraph(&words, &["t-ui"]);
            label.set_hexpand(true);
            let line = widgets::row(12);
            line.append(&label);
            line.append(&Knob::new(&too));
            alert.set_extra_child(Some(&line));
        }
        alert.add_responses(&[("cancel", tr!("Renunță")), ("move", tr!("Mută mereu"))]);
        alert.set_response_appearance("move", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("move"));
        alert.set_close_response("cancel");
        let done = trf!("Regulă nouă: {who} → {folder}", who = who, folder = text::header_line(folder, 60));
        alert.connect_response(Some("move"), glib::clone!(#[weak(rename_to = this)] self, move |_, _| {
            let ids = if too.is_active() { there.clone() } else { Vec::new() };
            this.make_rule(&rule, ids, done.clone());
        }));
        alert.present(Some(&self.active()));
    }

    /// `ids`: mesajele din Inbox mutate odată cu regula, cu același „Anulează”.
    fn make_rule(self: &Rc<Self>, rule: &Rule, ids: Vec<i64>, title: String) {
        let place = match &rule.action {
            Action::Folder(name) => self.folders.borrow().iter().find(|f| Some(f.account_id) == rule.account && f.name == *name).map(|f| Place::Folder(f.id)),
            _ => Some(Place::Archive),
        };
        let Some(place) = place else { return self.toast(tr!("Dosarul nu mai există")) };
        let added = self.store.borrow_mut().add_rule(rule);
        let (id, before) = match added {
            Ok(added) => added,
            Err(e) => return self.toast(&MailError::from(e).to_string()),
        };
        let next = self.next_after(&ids);
        let open = self.opened.get().filter(|id| ids.contains(id));
        let moved = or_default(self.store.borrow_mut().request_move(&ids, place, engine::now() + UNDO_SECONDS));
        if moved > 0 {
            self.send(Command::Push);
            self.unpick(&ids);
            self.close_own(&ids);
        }
        let some = !ids.is_empty();
        self.offer_undo(title, Undone::Rule { id, before, moved: (ids, moved, open) });
        if some {
            self.select_or_reload(next);
        }
    }

    pub(super) fn undo_rule(&self, id: i64, before: Option<&Rule>) {
        or_default(self.store.borrow().remove_rule(id));
        if let Some(before) = before {
            or_default(self.store.borrow_mut().add_rule(before).map(|_| ()));
        }
    }
}

// --- pagina din Setări ---

/// Ce se vede dintr-o regulă: id-ul, condiția, locul și dacă locul mai există.
type Shown = (i64, String, String, bool);

pub struct Page {
    host: Rc<dyn Host>,
    list: gtk::Box,
    /// Rândurile de acum și butoanele lor de ștergere.
    lines: RefCell<Vec<(Shown, gtk::Button)>>,
    field: Segments,
    value: gtk::Entry,
    act: gtk::Button,
    add: gtk::Button,
    deed: RefCell<Option<Target<Deed>>>,
}

impl Page {
    pub fn new(page: &gtk::Box, host: Rc<dyn Host>) -> Rc<Self> {
        let this = Rc::new(Self {
            host,
            list: widgets::column(0),
            lines: RefCell::default(),
            field: Segments::new(tr!("Condiția regulii"), &[tr!("De la"), tr!("Subiectul conține")]),
            value: widgets::field(""),
            act: widgets::button("", None, ""),
            add: widgets::button(tr!("Adaugă"), Some("plus"), "primary"),
            deed: RefCell::default(),
        });
        let form = widgets::column(12);
        form.append(&widgets::heading(tr!("Regulă nouă"), &["t-section", "ink-3"]));
        let first = widgets::row(8);
        first.append(&this.field);
        first.append(&this.value);
        form.append(&first);
        let second = widgets::row(8);
        second.append(&this.act);
        second.append(&widgets::spacer());
        second.append(&this.add);
        form.append(&second);
        form.append(&widgets::paragraph(tr!("Regulile se aplică mesajelor noi din Inbox, cât RimiMail e pornit. Nu șterg nimic."), &["t-snippet", "ink-3"]));
        page.append(&this.list);
        page.append(&form);

        if let Some(label) = this.act_label() {
            label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            label.set_max_width_chars(32);
        }
        this.field.connect_changed(glib::clone!(#[weak] this, move |_| this.check()));
        this.value.connect_changed(glib::clone!(#[weak] this, move |_| this.check()));
        this.value.connect_activate(glib::clone!(#[weak] this, move |_| this.add_rule()));
        this.add.connect_clicked(glib::clone!(#[weak] this, move |_| this.add_rule()));
        this.act.connect_clicked(glib::clone!(#[weak] this, move |button| {
            let targets = deeds(&this.host.folders(), &this.host.accounts());
            places::open_menu(button.upcast_ref(), None, targets, move |target| {
                this.deed.replace(Some(target.clone()));
                this.check();
            });
        }));
        this.refresh();
        this
    }

    /// Reface lista, dacă s-a schimbat. Ce s-a scris pentru o regulă nouă rămâne, iar focusul rămâne pe
    /// aceeași regulă: pe alta, o tastă ar șterge-o pe ea.
    pub fn refresh(self: &Rc<Self>) {
        let (folders, accounts) = (self.host.folders(), self.host.accounts());
        let gone = self.deed.borrow().as_ref().is_some_and(|deed| !deeds(&folders, &accounts).contains(deed));
        if gone {
            self.deed.take();
        }
        self.check();
        let rules: Vec<Shown> = self.host.rules().iter().map(|rule| shown(rule, &folders, &accounts)).collect();
        self.list.set_visible(!rules.is_empty());
        if self.lines.borrow().iter().map(|(rule, _)| rule).eq(&rules) {
            return;
        }
        let focused = self.lines.borrow().iter().find(|(_, remove)| remove.is_focus()).map(|(rule, _)| rule.0);
        widgets::remove_children(&self.list);
        let (section, card) = section(tr!("Regulile tale"));
        let mut lines = Vec::new();
        for rule in rules {
            let (line, remove) = self.line(&rule, card.first_child().is_some());
            card.append(&line);
            lines.push((rule, remove));
        }
        self.list.append(&section);
        if let Some(id) = focused {
            match lines.iter().find(|(rule, _)| rule.0 == id) {
                Some((_, remove)) => remove.grab_focus(),
                None => self.value.grab_focus(),
            };
        }
        self.lines.replace(lines);
    }

    fn line(self: &Rc<Self>, (id, what, place, there): &Shown, next: bool) -> (gtk::Box, gtk::Button) {
        let words = widgets::column(0);
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        let title = widgets::row(6);
        title.set_tooltip_text(Some(&format!("{what} → {place}")));
        title.append(&widgets::label(what, &["t-ui"]));
        title.append(&widgets::label("→", &["t-ui", "ink-3"]));
        title.append(&widgets::label(place, &["t-ui"]));
        words.append(&title);
        if !there {
            words.append(&widgets::paragraph(tr!("Dosarul nu mai există; mesajele rămân în Inbox."), &["t-snippet", "tone-warning"]));
        }
        let remove = widgets::icon_button("trash-2", tr!("Șterge regula"));
        let id = *id;
        remove.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.host.remove_rule(id);
            this.refresh();
        }));
        let line = widgets::row(12);
        line.add_css_class("pref");
        if next {
            line.add_css_class("next");
        }
        line.append(&words);
        line.append(&remove);
        (line, remove)
    }

    fn act_label(&self) -> Option<gtk::Label> {
        self.act.child().and_then(|c| c.last_child()).and_downcast()
    }

    /// Regula scrisă acum, dacă e întreagă.
    fn written(&self) -> Option<Rule> {
        let field = self.chosen_field();
        let value = rules::check(field, &self.value.text())?;
        let (action, account) = self.deed.borrow().as_ref()?.place.clone();
        Some(Rule { id: 0, field, value, action, account, created: engine::now() })
    }

    fn chosen_field(&self) -> Field {
        if self.field.chosen() == 0 { Field::From } else { Field::Subject }
    }

    fn check(&self) {
        let wanted = match self.chosen_field() {
            Field::From => tr!("Adresă, @domeniu sau nume"),
            Field::Subject => tr!("Unul sau mai multe cuvinte"),
        };
        self.value.set_placeholder_text(Some(wanted));
        self.value.update_property(&[gtk::accessible::Property::Label(wanted)]);
        let deed = self.deed.borrow().as_ref().map(|d| d.title.clone());
        let title = deed.as_deref().unwrap_or_else(|| tr!("Alege ce face"));
        if let Some(label) = self.act_label() {
            label.set_text(title);
        }
        self.act.update_property(&[gtk::accessible::Property::Label(tr!("Ce face regula")), gtk::accessible::Property::Description(title)]);
        self.add.set_sensitive(self.written().is_some());
    }

    fn add_rule(self: &Rc<Self>) {
        // Acțiunea rămâne aleasă, pentru următorul expeditor care merge în același loc.
        if self.written().is_some_and(|rule| self.host.add_rule(&rule)) {
            self.value.set_text("");
            self.refresh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn rules_move_only_to_the_archive_and_own_folders() {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let (folders, accounts) = (store.folders().unwrap(), store.accounts().unwrap());
        let titles = |targets: Vec<Target<Deed>>| targets.into_iter().map(|t| t.title).collect::<Vec<_>>();
        let of = |n: usize| titles(destinations(&folders, &accounts, Some(accounts[n].id)));
        // Fără Inbox, Spam și Coș; dosarul în care e mesajul acum rămâne printre ele.
        assert_eq!(of(0), ["Arhivă", "Casă", "Casă / Renovare"]);
        assert_eq!(of(1), ["Arhivă"]);
        assert_eq!(of(2), [""; 0]);
        let all = deeds(&folders, &accounts);
        assert!(all.iter().all(|t| matches!(t.place.0, Action::Folder(_)) == t.place.1.is_some()));
        let name = &accounts[0].settings.name;
        let casa = format!("Casă · {name}");
        assert_eq!(titles(all)[..4], ["Marchează citit", "Adaugă stea", "Arhivă", casa.as_str()]);
    }

    #[test]
    fn a_rule_says_what_it_does() {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let (folders, accounts) = (store.folders().unwrap(), store.accounts().unwrap());
        let casa = folders.iter().find(|f| f.title == "Casă").unwrap();
        let mut rule = Rule {
            id: 1, field: Field::From, value: "ana@x.ro".into(), action: Action::Folder(casa.name.clone()), account: Some(casa.account_id), created: 0,
        };
        assert_eq!(condition(&rule), "De la ana@x.ro");
        assert_eq!(deed_title(&rule, &folders, &accounts[..1]).as_deref(), Some("Casă"));
        // Același nume, dar în alt cont.
        rule.account = Some(accounts[1].id);
        assert_eq!(deed_title(&rule, &folders, &accounts), None);
        (rule.action, rule.account, rule.field) = (Action::Archive, None, Field::Subject);
        assert_eq!(deed_title(&rule, &[], &accounts).as_deref(), Some("Arhivă"));
        assert_eq!(condition(&rule), "Subiectul conține „ana@x.ro”");
    }
}
