//! Unde se poate muta un mesaj: butoanele de triere ale fiecărui dosar și meniul „Mută în…”.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::sidebar::{View, folder_name, role_icon, role_name};
use super::widgets;
use crate::model::{Account, Folder, Message, Place, Role};
use crate::text;

/// Ce face un buton de triere în dosarul de acum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Triage {
    pub icon: &'static str,
    pub title: &'static str,
    pub place: Place,
}

/// Butonul de arhivare. Din Spam, Coș și Arhivă aduce mesajul înapoi în Inbox.
pub fn archive(role: Role) -> Triage {
    match role {
        Role::Junk => Triage { icon: "inbox", title: tr!("Nu e spam"), place: Place::Inbox },
        Role::Trash | Role::Archive => Triage { icon: "inbox", title: tr!("Mută în Inbox"), place: Place::Inbox },
        _ => Triage { icon: "archive", title: tr!("Arhivează"), place: Place::Archive },
    }
}

/// Butonul de ștergere.
pub fn trash(role: Role) -> Triage {
    match role {
        Role::Junk | Role::Trash => Triage { icon: "trash-2", title: tr!("Șterge definitiv"), place: Place::Delete },
        _ => Triage { icon: "trash-2", title: tr!("Șterge"), place: Place::Trash },
    }
}

/// Rolul comun al mesajelor; dosare diferite se poartă ca Inbox.
pub fn common_role(messages: &[Message]) -> Role {
    match messages {
        [first, rest @ ..] if rest.iter().all(|m| m.role == first.role) => first.role,
        _ => Role::Inbox,
    }
}

/// O destinație din „Mută în…”, sau ce poate face o regulă.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target<P = Place> {
    pub place: P,
    pub icon: &'static str,
    pub title: String,
}

/// Destinațiile posibile. Dosarele proprii apar doar când toate mesajele sunt din același cont.
pub fn targets(messages: &[Message], folders: &[Folder], all: &[Account]) -> Vec<Target> {
    let mut accounts: Vec<i64> = messages.iter().map(|m| m.account_id).collect();
    accounts.sort_unstable();
    accounts.dedup();
    let has = |account: i64, role: Role| {
        let mut own = folders.iter().filter(|f| f.account_id == account && f.role != Role::Inbox).peekable();
        // Fără lista dosarelor nu se știe ce lipsește; motorul spune dacă nu merge.
        own.peek().is_none() || own.any(|f| f.role == role)
    };
    let places = [
        (Role::Inbox, Place::Inbox),
        (Role::Archive, Place::Archive),
        (Role::Junk, Place::Junk),
        (Role::Trash, Place::Trash),
    ];
    let mut found: Vec<Target> = places
        .into_iter()
        .filter(|(role, _)| messages.iter().any(|m| m.role != *role))
        .filter(|(role, _)| *role == Role::Inbox || accounts.iter().all(|a| has(*a, *role)))
        .map(|(role, place)| {
            // Cu un singur cont, numele din bara laterală: la Gmail, „Toate mesajele”.
            let own = folders.iter().find(|f| accounts == [f.account_id] && f.role == role);
            let title = own.map_or(role_name(role).to_owned(), |f| folder_name(f, all));
            Target { place, icon: role_icon(role), title }
        })
        .collect();
    if let [account] = accounts[..] {
        let own = folders.iter().filter(|f| f.account_id == account && f.role == Role::Other);
        let elsewhere = own.filter(|f| messages.iter().any(|m| m.folder_id != f.id));
        found.extend(elsewhere.map(|f| Target {
            place: Place::Folder(f.id),
            icon: role_icon(Role::Other),
            title: text::header_line(&f.title, 200),
        }));
    }
    found
}

/// Unde ajung mesajele lăsate pe un element din bara laterală; None dacă nu au ce căuta acolo.
pub fn dropped(view: View, messages: &[Message], folders: &[Folder], all: &[Account]) -> Option<Place> {
    let own = |account: i64| messages.iter().all(|m| m.account_id == account);
    let place = match view {
        View::Common(role) => by_role(role)?,
        View::Inbox(account) if own(account) => Place::Inbox,
        View::Folder(id) => {
            let folder = folders.iter().find(|f| f.id == id && own(f.account_id))?;
            if folder.role == Role::Other { Place::Folder(id) } else { by_role(folder.role)? }
        }
        View::Inbox(_) | View::Starred | View::Snoozed | View::Drafts => return None,
    };
    targets(messages, folders, all).iter().any(|t| t.place == place).then_some(place)
}

fn by_role(role: Role) -> Option<Place> {
    match role {
        Role::Inbox => Some(Place::Inbox),
        Role::Archive => Some(Place::Archive),
        Role::Junk => Some(Place::Junk),
        Role::Trash => Some(Place::Trash),
        Role::Sent | Role::Drafts | Role::Other => None,
    }
}

fn found<'a, P>(targets: &'a [Target<P>], query: &str) -> Vec<&'a Target<P>> {
    let query = query.trim();
    targets.iter().filter(|t| query.is_empty() || !text::matches(&t.title, query).is_empty()).collect()
}

/// Meniul „Mută în…”, sub `parent` sau în locul `at` din el. Enter în câmp alege primul rezultat.
pub fn open_menu<P: Clone + 'static>(
    parent: &gtk::Widget,
    at: Option<(f64, f64)>,
    targets: Vec<Target<P>>,
    choose: impl Fn(&Target<P>) + 'static,
) {
    let search = widgets::search_field(tr!("Caută un dosar"));
    search.set_width_request(240);
    let results = widgets::menu();
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(280)
        .child(&results)
        .build();
    let content = widgets::column(4);
    content.append(&search);
    content.append(&scroller);
    let popover = widgets::popover(parent, &content);
    match at {
        Some(at) => super::menus::point(&popover, at),
        None => popover.set_halign(gtk::Align::End),
    }

    let choose = Rc::new(choose);
    let targets = Rc::new(targets);
    let fill = glib::clone!(#[weak] results, #[weak] popover, #[strong] targets, #[strong] choose, move |query: &str| {
        widgets::remove_children(&results);
        let found = found(&targets, query);
        if found.is_empty() {
            let none = widgets::label(tr!("Niciun dosar găsit"), &["t-ui", "ink-3"]);
            none.set_margin_start(8);
            none.set_margin_top(6);
            none.set_margin_bottom(6);
            results.append(&none);
        }
        for target in found {
            let item = widgets::menu_action(target.icon, &target.title, "");
            item.set_tooltip_text(Some(&target.title).filter(|t| t.chars().count() > 26).map(String::as_str));
            item.connect_clicked(glib::clone!(#[weak] popover, #[strong] choose, #[strong] target, move |_| {
                popover.popdown();
                choose(&target);
            }));
            results.append(&item);
        }
    });
    fill("");
    search.connect_changed(move |entry| fill(&entry.text()));
    search.connect_activate(glib::clone!(#[weak] results, move |_| {
        if let Some(first) = results.first_child().and_downcast::<gtk::Button>() {
            first.emit_clicked();
        }
    }));
    widgets::popup_once(&popover);
    search.grab_focus();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Filter, Scope};
    use crate::store::Store;

    #[test]
    fn buttons_follow_the_folder() {
        assert_eq!((archive(Role::Inbox).place, trash(Role::Inbox).place), (Place::Archive, Place::Trash));
        assert_eq!((archive(Role::Junk).title, trash(Role::Junk).place), ("Nu e spam", Place::Delete));
        assert_eq!((archive(Role::Trash).place, trash(Role::Trash).place), (Place::Inbox, Place::Delete));
        assert_eq!((archive(Role::Archive).place, trash(Role::Archive).place), (Place::Inbox, Place::Trash));
        // Ștergerea definitivă nu se oferă nicăieri altundeva.
        for role in Role::ALL {
            assert_eq!(trash(role).place == Place::Delete, matches!(role, Role::Junk | Role::Trash), "{role:?}");
        }
    }

    #[test]
    fn menu_offers_only_what_works() {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let folders = store.folders().unwrap();
        let inbox = store.messages(&Filter::default()).unwrap();
        let account = |n: usize| {
            let id = store.accounts().unwrap()[n].id;
            inbox.iter().find(|m| m.account_id == id).unwrap().clone()
        };
        let accounts = store.accounts().unwrap();
        let titles = |messages: &[Message]| targets(messages, &folders, &accounts).into_iter().map(|t| t.title).collect::<Vec<_>>();
        assert_eq!(titles(&[account(0)]), ["Toate mesajele", "Spam", "Coș", "Casă", "Casă / Renovare"]);
        assert_eq!(titles(&[account(2)]), ["Spam", "Coș"]); // contul nu are arhivă
        assert_eq!(titles(&[account(0), account(1)]), ["Arhivă", "Spam", "Coș"]);
        let casa = folders.iter().find(|f| f.title == "Casă").unwrap();
        let there = store.messages(&Filter { scope: Scope::Folder(casa.id), ..Default::default() }).unwrap();
        assert_eq!(titles(&there), ["Inbox", "Toate mesajele", "Spam", "Coș", "Casă / Renovare"]);
        assert_eq!(common_role(&there), Role::Other);
        assert_eq!(found(&targets(&there, &folders, &accounts), " casa ").len(), 1);
        assert_eq!(found(&targets(&there, &folders, &accounts), "").len(), 5);
    }

    #[test]
    fn a_folder_lights_up_only_when_the_drop_works() {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let (folders, accounts) = (store.folders().unwrap(), store.accounts().unwrap());
        let of = |n: usize, role: Role| folders.iter().find(|f| f.account_id == accounts[n].id && f.role == role).unwrap().id;
        let from = |id: i64| store.messages(&Filter { scope: Scope::Folder(id), ..Default::default() }).unwrap()[0].clone();
        let to = |view, messages: &[Message]| dropped(view, messages, &folders, &accounts);
        let (gmail, icloud) = (from(of(0, Role::Inbox)), from(of(1, Role::Inbox)));
        let one = std::slice::from_ref(&gmail);
        assert_eq!(to(View::Folder(of(0, Role::Trash)), one), Some(Place::Trash));
        assert_eq!(to(View::Folder(of(0, Role::Other)), one), Some(Place::Folder(of(0, Role::Other))));
        assert_eq!(to(View::Common(Role::Junk), one), Some(Place::Junk));
        // Alt cont, dosarul în care e deja, sau unul în care nu se mută nimic.
        assert_eq!(to(View::Folder(of(1, Role::Trash)), one), None);
        assert_eq!(to(View::Inbox(accounts[1].id), one), None);
        for view in [View::Inbox(accounts[0].id), View::Common(Role::Inbox), View::Starred, View::Snoozed, View::Drafts, View::Folder(of(0, Role::Sent)), View::Common(Role::Sent)] {
            assert_eq!(to(view, one), None, "{view:?}");
        }
        // Din mai multe conturi, doar dosarele comune.
        let both = [gmail, icloud];
        assert_eq!(to(View::Common(Role::Archive), &both), Some(Place::Archive));
        assert_eq!(to(View::Folder(of(0, Role::Trash)), &both), None);
        let spam = from(of(0, Role::Junk));
        assert_eq!(to(View::Inbox(accounts[0].id), std::slice::from_ref(&spam)), Some(Place::Inbox));
        // Trasul cu mouse-ul nu șterge niciodată definitiv.
        assert_eq!(to(View::Common(Role::Trash), &[spam]), Some(Place::Trash));
        assert_eq!(to(View::Common(Role::Inbox), &[]), None);
    }
}
