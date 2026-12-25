//! Ce se face cu un dosar întreg: tot citit, golirea Coșului și a Spamului, dosar nou.

use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::menus::{Entry, entry};
use super::sidebar::{self, View};
use super::triage::Undone;
use super::window::{Window, or_default};
use super::{keys, widgets};
use crate::engine::{self, Command};
use crate::imap::MailError;
use crate::model::{Account, Filter, Folder, Mark, Role, Scope};
use crate::text;

/// Pe ce s-a făcut clic dreapta în bara laterală.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    View(View),
    Account(i64),
}

/// „Golești coșul?”, cu ce se întâmplă și ce scrie pe buton. `whose`: ale cui sunt, când nu e
/// limpede din listă. `left`: câte mai sunt doar pe server.
fn question(role: Role, count: usize, whose: &str, left: usize) -> (&'static str, String, String) {
    let title = if role == Role::Trash { tr!("Golești coșul?") } else { tr!("Golești spamul?") };
    let mut words = trn!(
        count,
        "Un mesaj dispare definitiv, și de pe server. Nu se mai poate recupera.",
        "{n} mesaje dispar definitiv, și de pe server. Nu se mai pot recupera.",
        "{n} de mesaje dispar definitiv, și de pe server. Nu se mai pot recupera.",
    );
    if !whose.is_empty() {
        words += &format!("\n\n{whose}");
    }
    if left > 0 {
        words += "\n\n";
        words += &trn!(
            left,
            "1 mesaj mai vechi, nedescărcat, rămâne deocamdată și apar aici după următoarea sincronizare.",
            "{n} mesaje mai vechi, nedescărcate, rămân deocamdată și apar aici după următoarea sincronizare.",
            "{n} de mesaje mai vechi, nedescărcate, rămân deocamdată și apar aici după următoarea sincronizare.",
        );
    }
    (title, words, trn!(count, "Șterge 1 mesaj", "Șterge {n} mesaje", "Șterge {n} de mesaje"))
}

/// Din ce conturi se șterge și dacă pleacă și mesaje care nu se văd acum. `all`: lista tuturor
/// conturilor, nu a unuia. `only`: conturile alese în filtru.
fn reach(all: bool, only: &[String], hidden: bool) -> String {
    let quoted = || only.iter().map(|name| trf!("„{name}”", name = name)).collect::<Vec<_>>().join(", ");
    match (only, hidden) {
        _ if !all && !hidden => String::new(),
        _ if !all => tr!("Inclusiv cele pe care filtrele sau căutarea nu le arată.").to_owned(),
        ([], false) => tr!("Din toate conturile.").to_owned(),
        ([], true) => tr!("Din toate conturile, inclusiv cele pe care filtrele sau căutarea nu le arată.").to_owned(),
        ([one], false) => trf!("Doar din contul „{name}”.", name = one),
        ([one], true) => trf!("Doar din contul „{name}”, inclusiv cele pe care filtrele sau căutarea nu le arată.", name = one),
        // traducere: numele din {names} sunt deja între ghilimele
        (_, false) => trf!("Doar din conturile {names}.", names = quoted()),
        // traducere: numele din {names} sunt deja între ghilimele
        (_, true) => trf!("Doar din conturile {names}, inclusiv cele pe care filtrele sau căutarea nu le arată.", names = quoted()),
    }
}

/// Numele unui dosar nou: o bucată sau „Părinte / Nume”.
fn good_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name.chars().count() <= 100 && name.split('/').all(|part| !part.trim().is_empty()) && !name.contains(|c: char| c.is_control())
}

impl Window {
    fn roles_of(&self, view: View) -> Vec<Folder> {
        sidebar::sources(view, &self.folders.borrow()).cloned().collect()
    }

    /// Conturile la care se referă o acțiune pe tot dosarul; gol înseamnă toate.
    fn shown_accounts(&self, view: View) -> Vec<i64> {
        if view == self.sidebar.selected() { self.filters.filter().accounts } else { Vec::new() }
    }

    fn folder_entries(self: &Rc<Self>, view: View) -> Vec<Entry> {
        let mut items = Vec::new();
        if view != View::Drafts {
            items.push(entry("mail-open", tr!("Marchează toate ca citite"), if view == self.sidebar.selected() { "Ctrl+Shift+U" } else { "" }, move |w| w.mark_view_read(view)));
        }
        if let Some(role @ (Role::Junk | Role::Trash)) = self.roles_of(view).first().map(|f| f.role) {
            let title = if role == Role::Trash { tr!("Golește coșul…") } else { tr!("Golește spamul…") };
            items.push(entry("trash-2", title, "", move |w| w.confirm_empty(view)));
        }
        items
    }

    fn new_folder_entry(&self, account: Option<i64>) -> Option<Entry> {
        account.map(|id| entry("folder-plus", tr!("Dosar nou…"), "", move |w| w.ask_new_folder(id)))
    }

    /// Clic dreapta (sau tasta Menu) în bara laterală.
    pub(super) fn show_folder_menu(self: &Rc<Self>, spot: Spot, parent: &gtk::Widget, at: (f64, f64)) {
        let groups = match spot {
            Spot::Account(id) => vec![self.folder_entries(View::Inbox(id)), self.new_folder_entry(Some(id)).into_iter().collect()],
            Spot::View(view) => vec![self.folder_entries(view), self.new_folder_entry(self.account_of(view)).into_iter().collect()],
        };
        if groups.iter().any(|g| !g.is_empty()) {
            self.popup_menu(parent, Some(at), groups);
        }
    }

    /// „Mai multe” din capul listei.
    pub(super) fn show_list_menu(self: &Rc<Self>) {
        let view = self.sidebar.selected();
        let only = match &self.accounts.borrow()[..] {
            [one] => Some(one.id),
            _ => None,
        };
        // În căutarea din toate dosarele nu e clar ce ar însemna „toate”.
        let folder = if self.is_wide() { Vec::new() } else { self.folder_entries(view) };
        let mut rest: Vec<Entry> = self.new_folder_entry(self.account_of(view).or(only)).into_iter().collect();
        rest.push(entry("refresh-cw", tr!("Verifică mesajele noi"), "F5", |w| w.refresh()));
        rest.push(entry("keyboard", tr!("Scurtături"), "?", |w| keys::show_shortcuts(&w.window)));
        self.popup_menu(self.list.more.upcast_ref(), None, vec![folder, rest]);
    }

    // --- tot citit ---

    /// Tot ce e necitit în dosarul de acum, din conturile pe care le arată lista. Se poate anula.
    pub(super) fn mark_folder_read(self: &Rc<Self>) {
        if !self.is_wide() {
            self.mark_view_read(self.sidebar.selected());
        }
    }

    fn mark_view_read(self: &Rc<Self>, view: View) {
        // Înainte de marcare: motorul schimbă doar mesajele pe care aplicația le are.
        let accounts = self.shown_accounts(view);
        let folders = self.roles_of(view);
        let unread: usize = folders.iter().filter(|f| accounts.is_empty() || accounts.contains(&f.account_id)).map(|f| f.unread as usize).sum();
        let result = match view {
            View::Drafts => return,
            View::Starred => {
                let filter = Filter { scope: Scope::Everywhere, accounts, starred: true, unread: true, ..Default::default() };
                let ids: Vec<i64> = or_default(self.store.borrow().messages(&filter)).iter().map(|m| m.id).collect();
                self.store.borrow_mut().want(&ids, Mark::Seen, true).map(|()| ids)
            }
            View::Inbox(account) => self.store.borrow_mut().mark_all_read(Scope::default(), &[account]),
            view => self.store.borrow_mut().mark_all_read(super::window::scope_of(view), &accounts),
        };
        let ids = match result {
            Ok(ids) => ids,
            Err(e) => return self.toast(&MailError::from(e).to_string()),
        };
        let left = unread.saturating_sub(ids.len());
        let marked = || trn!(ids.len(), "Un mesaj marcat citit", "{n} mesaje marcate citite", "{n} de mesaje marcate citite");
        let title = match (ids.len(), left) {
            (0, 0) => return self.toast(tr!("Totul e deja citit")),
            (0, _) => return self.toast(tr!("Mesajele necitite nu sunt descărcate încă")),
            (_, 0) => marked(),
            (_, left) => trf!(
                "{first}, {second}",
                first = marked(),
                second = trn!(left, "1 nedescărcate au rămas", "{n} nedescărcate au rămas", "{n} nedescărcate au rămas"),
            ),
        };
        // Cu filtrul „Necitite” pornit, cel deschis rămâne pe loc, ca atunci când se citește.
        self.keep.borrow_mut().extend(self.opened.get().filter(|id| ids.contains(id)));
        self.send(Command::Push);
        self.offer_undo(title, Undone::Mark(ids, Mark::Seen, true));
        self.reload_messages();
    }

    // --- golire ---

    fn confirm_empty(self: &Rc<Self>, view: View) {
        let mut folders = self.roles_of(view);
        let Some(role) = folders.first().map(|f| f.role) else { return };
        // Lista de acum poate arăta doar unele conturi; din celelalte nu se șterge nimic.
        let (here, filter) = (view == self.sidebar.selected(), self.filters.filter());
        let accounts = self.shown_accounts(view);
        folders.retain(|f| accounts.is_empty() || accounts.contains(&f.account_id));
        // Se șterg exact mesajele numărate acum, nu și ce sosește cât e deschisă întrebarea.
        let counted: Vec<(i64, Vec<i64>)> = folders.iter().map(|f| (f.id, or_default(self.store.borrow().emptiable(f.id)))).collect();
        let count: usize = counted.iter().map(|(_, ids)| ids.len()).sum();
        let total: usize = folders.iter().map(|f| f.total as usize).sum();
        if count == 0 {
            if total == 0 {
                return self.toast(if role == Role::Trash { tr!("Coșul e deja gol") } else { tr!("Spamul e deja gol") });
            }
            folders.iter().for_each(|f| self.request_folder(f.id, false));
            return self.toast(if role == Role::Trash {
                tr!("Coșul nu e descărcat încă. Încearcă după ce apar mesajele.")
            } else {
                tr!("Spamul nu e descărcat încă. Încearcă după ce apar mesajele.")
            });
        }
        let hidden = here && !self.is_wide() && {
            let listed: HashSet<i64> = self.order().into_iter().collect();
            let narrowed = !self.query().is_empty() || self.filters.is_active();
            narrowed && counted.iter().flat_map(|(_, ids)| ids).any(|id| !listed.contains(id))
        };
        let only: Vec<String> = self.accounts.borrow().iter()
            .filter(|a| here && filter.accounts.contains(&a.id))
            .map(|a| text::header_line(&a.settings.name, 60))
            .collect();
        let whose = reach(matches!(view, View::Common(_)), &only, hidden);
        let (title, words, action) = question(role, count, &whose, total.saturating_sub(count));
        let alert = adw::AlertDialog::new(Some(title), Some(&words));
        alert.add_responses(&[("cancel", tr!("Renunță")), ("empty", &action)]);
        alert.set_response_appearance("empty", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        alert.connect_response(Some("empty"), glib::clone!(#[weak(rename_to = this)] self, move |_, _| this.empty(&counted)));
        alert.present(Some(&self.window));
    }

    fn empty(self: &Rc<Self>, counted: &[(i64, Vec<i64>)]) {
        let all: Vec<i64> = counted.iter().flat_map(|(_, ids)| ids).copied().collect();
        let next = self.next_after(&all);
        let mut gone = 0;
        for (folder, ids) in counted {
            let result = self.store.borrow_mut().empty(*folder, ids, engine::now());
            match result {
                Ok(n) => gone += n,
                Err(e) => self.toast(&MailError::from(e).to_string()),
            }
        }
        self.send(Command::Push);
        self.unpick(&all);
        self.close_own(&all);
        if gone > 0 {
            self.toast(&trn!(gone, "Mesaj șters definitiv", "{n} mesaje șterse definitiv", "{n} de mesaje șterse definitiv"));
        }
        self.select_or_reload(next);
    }

    // --- dosar nou ---

    fn ask_new_folder(self: &Rc<Self>, account: i64) {
        let accounts = self.accounts.borrow();
        let Some(Account { settings, .. }) = accounts.iter().find(|a| a.id == account) else { return };
        let title = if accounts.len() > 1 { trf!("Dosar nou în {account}", account = settings.name) } else { tr!("Dosar nou").to_owned() };
        drop(accounts);
        let name = widgets::field(tr!("Numele dosarului"));
        let content = widgets::column(8);
        content.append(&name);
        content.append(&widgets::paragraph(tr!("Pentru un dosar aflat în altul: Părinte / Nume."), &["t-snippet", "ink-3"]));
        let alert = adw::AlertDialog::new(Some(&title), None);
        alert.set_extra_child(Some(&content));
        alert.add_responses(&[("cancel", tr!("Renunță")), ("create", tr!("Creează"))]);
        alert.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("create"));
        alert.set_close_response("cancel");
        alert.set_response_enabled("create", false);
        alert.set_focus(Some(&name));
        name.connect_changed(glib::clone!(#[weak] alert, move |name| alert.set_response_enabled("create", good_name(&name.text()))));
        name.connect_activate(glib::clone!(#[weak(rename_to = this)] self, #[weak] alert, move |name| {
            if good_name(&name.text()) {
                alert.close();
                this.create_folder(account, &name.text());
            }
        }));
        alert.connect_response(Some("create"), glib::clone!(#[weak(rename_to = this)] self, #[weak] name, move |_, _| this.create_folder(account, &name.text())));
        alert.present(Some(&self.window));
    }

    pub(super) fn create_folder(self: &Rc<Self>, account: i64, name: &str) {
        let name = name.trim().to_owned();
        if !self.send(Command::CreateFolder { account, name: name.clone() }) {
            return self.toast(tr!("Indisponibil în modul demo"));
        }
        self.new_folder.replace(Some((account, name)));
    }

    /// Dosarul cerut a apărut? Poate sta ascuns sub „Alte dosare”, deci se și spune.
    pub(super) fn greet_new_folder(&self) {
        let plain = |name: &str| name.split('/').map(str::trim).collect::<Vec<_>>().join("/");
        let came = self.new_folder.borrow().as_ref().is_some_and(|(account, name)| {
            self.folders.borrow().iter().any(|f| f.account_id == *account && plain(&f.title) == plain(name))
        });
        if came && let Some((_, name)) = self.new_folder.take() {
            self.toast(&trf!("Dosar creat: {name}", name = text::header_line(&name, 60)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emptying_says_exactly_what_goes() {
        let (title, words, action) = question(Role::Trash, 1610, "", 0);
        assert_eq!((title, action.as_str()), ("Golești coșul?", "Șterge 1.610 mesaje"));
        assert_eq!(words, "1.610 mesaje dispar definitiv, și de pe server. Nu se mai pot recupera.");
        let (title, words, action) = question(Role::Junk, 1, "", 20);
        assert_eq!((title, action.as_str()), ("Golești spamul?", "Șterge 1 mesaj"));
        assert!(words.starts_with("Un mesaj dispare definitiv") && words.contains("20 de mesaje mai vechi, nedescărcate, rămân"));
        assert!(question(Role::Junk, 5, "", 1).1.contains("1 mesaj mai vechi, nedescărcat, rămâne"));
    }

    #[test]
    fn every_number_has_its_form() {
        for (n, title, start) in [
            (1, "Șterge 1 mesaj", "Un mesaj dispare definitiv, și de pe server. Nu se mai poate"),
            (2, "Șterge 2 mesaje", "2 mesaje dispar definitiv, și de pe server. Nu se mai pot"),
            (19, "Șterge 19 mesaje", "19 mesaje dispar"),
            (20, "Șterge 20 de mesaje", "20 de mesaje dispar"),
            (101, "Șterge 101 mesaje", "101 mesaje dispar"),
            (1200, "Șterge 1.200 de mesaje", "1.200 de mesaje dispar"),
        ] {
            let (_, words, action) = question(Role::Trash, n, "", n);
            assert!(action == title && words.starts_with(start), "{n}: {action}, {words}");
        }
        assert!(question(Role::Trash, 1, "", 101).1.ends_with("\n\n101 mesaje mai vechi, nedescărcate, rămân deocamdată și apar aici după următoarea sincronizare."));
    }

    #[test]
    fn emptying_says_whose_mail_goes() {
        let name = |n: &str| n.to_owned();
        assert_eq!(reach(false, &[], false), "");
        assert_eq!(reach(true, &[], false), "Din toate conturile.");
        assert_eq!(reach(true, &[name("Acasă")], false), "Doar din contul „Acasă”.");
        assert_eq!(reach(true, &[name("A"), name("B")], true), "Doar din conturile „A”, „B”, inclusiv cele pe care filtrele sau căutarea nu le arată.");
        assert_eq!(reach(false, &[], true), "Inclusiv cele pe care filtrele sau căutarea nu le arată.");
        assert!(question(Role::Trash, 2, "Din toate conturile.", 3).1.contains("recupera.\n\nDin toate conturile.\n\n3 mesaje mai vechi"));
    }

    #[test]
    fn folder_names() {
        for good in ["Facturi", " Casă / Renovare ", "Știri 2026", "a/b/c"] {
            assert!(good_name(good), "{good}");
        }
        for bad in ["", "  ", "/", "Casă /", "/ Casă", "a//b", "a\nb", &"x".repeat(101)] {
            assert!(!good_name(bad), "{bad:?}");
        }
    }
}
