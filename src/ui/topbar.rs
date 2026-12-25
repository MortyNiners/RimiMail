//! Ce arată iconița din bara de sus: starea, ultimele mesaje necitite și comenzile la îndemână.

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use super::row;
use super::window::{Window, or_default};
use crate::engine::State;
use crate::imap::MailError;
use crate::model::{Message, Role};
use crate::settings::Reveal;
use crate::text;
use crate::tray::{Act, Face, Item, Look, Tray};

/// Câte mesaje necitite încap în meniu.
const NEWEST: u32 = 3;
/// Rândurile meniului; mesajele încep de la `MESSAGE`, ca un număr să însemne mereu același rând.
const STATE: i32 = 1;
const MESSAGE: i64 = 1000;

/// Ce trebuie știut ca să se facă meniul.
struct Now<'a> {
    accounts: usize,
    unread: u32,
    newest: &'a [Message],
    /// Contul care are nevoie de utilizator.
    needs: Option<String>,
    offline: bool,
    reveal: Reveal,
    /// Până când sunt oprite notificările: „la 14:00”.
    quiet: Option<String>,
}

fn needs_user(error: &MailError) -> bool {
    error.needs_login() || matches!(error, MailError::Certificate | MailError::Keyring(_) | MailError::KeyringLocked)
}

fn face(now: &Now) -> Face {
    let unread = match now.unread {
        0 => tr!("Totul e citit").to_owned(),
        n => trn!(n as usize, "Un mesaj necitit", "{n} mesaje necitite", "{n} de mesaje necitite"),
    };
    let state = match &now.needs {
        _ if now.accounts == 0 => tr!("Niciun cont adăugat").to_owned(),
        Some(name) => trf!("{name} cere atenție", name = text::header_line(name, 40)),
        None if now.offline && now.unread > 0 => format!("{} · {unread}", tr!("Fără conexiune")),
        None if now.offline => tr!("Fără conexiune").to_owned(),
        None => unread,
    };
    let plain = |id: i32, label: &str, name: &'static str| Item::new(id, label, Some((name, None)));
    let pause = |id: i32, label: &str, how: &str| Item::new(id, label, Some(("pause", Some(how.to_variant()))));

    let mut menu = vec![match now.needs {
        // Deschide fereastra, unde banda contului spune ce e de făcut.
        Some(_) => plain(STATE, &state, "activate"),
        None => Item::new(STATE, &state, None),
    }];
    if now.reveal != Reveal::Nothing {
        menu.extend(now.newest.iter().filter_map(|m| {
            let id = i32::try_from(m.id.checked_add(MESSAGE)?).ok()?;
            let name = row::someone(m, 28);
            let label = match now.reveal {
                Reveal::All => format!("{name}: {}", text::header_line(&row::subject_or_placeholder(&m.header.subject), 36)),
                _ => name,
            };
            Some(Item::new(id, &label, Some(("open-message", Some(m.id.to_variant())))))
        }));
    }
    menu.extend([
        Item::line(2),
        plain(3, tr!("Deschide RimiMail"), "activate"),
        plain(4, tr!("Mesaj nou"), "compose"),
        plain(5, tr!("Verifică mesajele noi"), "refresh"),
        Item::line(6),
        match &now.quiet {
            // traducere: {when} e „14:00” sau „mâine, 08:00”
            Some(when) => pause(10, &trf!("Pornește notificările (oprite până {when})", when = when), "off"),
            None => Item::menu(7, tr!("Oprește notificările"), vec![pause(8, tr!("Pentru o oră"), "hour"), pause(9, tr!("Până mâine dimineață"), "tomorrow")]),
        },
        plain(11, tr!("Setări"), "preferences"),
        Item::line(12),
        plain(13, tr!("Ieși"), "quit"),
    ]);
    let look = match now.needs {
        Some(_) => Look::Attention,
        None if now.unread > 0 => Look::Unread,
        None => Look::Plain,
    };
    Face { look, words: state, menu }
}

/// Acțiunea trece prin D-Bus, ca una venită din notificări: pe drumul acesta GTK primește și
/// dreptul de a aduce fereastra în față, fără de care pe Wayland ar rămâne în spate.
fn run(app: &adw::Application, (name, target): Act, token: Option<String>) {
    let direct = glib::clone!(#[weak] app, #[strong] target, move || app.activate_action(name, target.as_ref()));
    let place = app.dbus_connection().and_then(|bus| Some((bus.unique_name()?, app.dbus_object_path()?, bus)));
    let (Some(token), Some((me, path, bus))) = (token, place) else {
        glib::idle_add_local_once(direct);
        return;
    };
    let values = target.iter().map(glib::Variant::from_variant);
    let values = glib::Variant::array_from_iter_with_type(glib::VariantTy::VARIANT, values);
    let platform = glib::VariantDict::new(None);
    platform.insert("activation-token", token);
    let body = glib::Variant::tuple_from_iter([name.to_variant(), values, platform.end()]);
    bus.call(
        Some(&me),
        &path,
        "org.freedesktop.Application",
        "ActivateAction",
        Some(&body),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        move |result| {
            if result.is_err() {
                direct();
            }
        },
    );
}

impl Window {
    /// La oprire, cu tot cu fișierul ei.
    pub fn remove_tray(&self) {
        self.tray.take();
    }

    /// Pune sau scoate iconița, după setare.
    pub(super) fn apply_tray(self: &Rc<Self>) {
        let on = self.settings.borrow().tray;
        if !on {
            self.tray.take();
            return;
        }
        if self.tray.borrow().is_some() {
            return self.tray_soon();
        }
        let Some(bus) = self.app.dbus_connection() else { return };
        let app = self.app.clone();
        match Tray::new(&bus, self.tray_face(), move |act, token| run(&app, act, token)) {
            Ok(tray) => {
                self.tray.replace(Some(tray));
            }
            Err(e) => eprintln!("iconița din bara de sus: {e}"),
        }
    }

    /// S-a schimbat ceva ce se vede în iconiță sau în meniul ei. Schimbările vin câte mai multe.
    pub(super) fn tray_soon(self: &Rc<Self>) {
        if self.tray.borrow().is_none() || self.tray_pending.replace(true) {
            return;
        }
        glib::timeout_add_local_once(Duration::from_millis(150), glib::clone!(#[weak(rename_to = this)] self, move || {
            this.tray_pending.set(false);
            let tray = this.tray.borrow().clone();
            if let Some(tray) = tray {
                tray.show(this.tray_face());
            }
        }));
    }

    fn tray_face(&self) -> Face {
        let accounts = self.accounts.borrow();
        let states = self.states.borrow();
        let failed: Vec<(&str, &MailError)> = accounts
            .iter()
            .filter_map(|a| match states.get(&a.id) {
                Some(State::Failed(e)) => Some((a.settings.name.as_str(), e)),
                _ => None,
            })
            .collect();
        let unread = self.folders.borrow().iter().filter(|f| f.role == Role::Inbox).map(|f| f.unread).sum();
        let newest = if unread > 0 { or_default(self.store.borrow().newest_unread(NEWEST)) } else { Vec::new() };
        face(&Now {
            accounts: accounts.len(),
            unread,
            newest: &newest,
            needs: failed.iter().find(|(_, e)| needs_user(e)).map(|(name, _)| (*name).to_owned()),
            offline: !failed.is_empty() && failed.len() == accounts.len(),
            reveal: self.settings.borrow().reveal,
            quiet: self.quiet_words(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(newest: &[Message]) -> Now<'_> {
        Now { accounts: 1, unread: newest.len() as u32, newest, needs: None, offline: false, reveal: Reveal::All, quiet: None }
    }

    fn message(id: i64) -> Message {
        Message {
            id, account_id: 1, folder_id: 1, role: Role::Inbox, preview: String::new(), snoozed: None, kind: Default::default(),
            header: crate::model::Header { from_name: "Ana Pop".into(), subject: format!("Raport {id}"), ..Default::default() },
        }
    }

    #[test]
    fn the_menu_tells_the_truth() {
        let open = |id: i64| Item::new(1000 + id as i32, &format!("Ana Pop: Raport {id}"), Some(("open-message", Some(id.to_variant()))));
        let messages = [message(7), message(3)];
        let shown = face(&now(&messages));
        assert_eq!((shown.look, shown.words.as_str()), (Look::Unread, "2 mesaje necitite"));
        assert_eq!(shown.menu[..3], [Item::new(1, "2 mesaje necitite", None), open(7), open(3)]);
        assert_eq!(shown.menu.last(), Some(&Item::new(13, "Ieși", Some(("quit", None)))));

        let read = face(&now(&[]));
        assert_eq!((read.look, read.words.as_str()), (Look::Plain, "Totul e citit"));
        assert_eq!(read.menu[1], Item::line(2));
        // Ce nu se arată în notificări nu se arată nici aici.
        let hidden = face(&Now { reveal: Reveal::Nothing, ..now(&messages) });
        assert_eq!(hidden.menu[1], Item::line(2));
        let names = face(&Now { reveal: Reveal::Sender, ..now(&messages) });
        assert!(!format!("{:?}", names.menu).contains("Raport") && format!("{:?}", names.menu).contains("Ana Pop"));

        let away = face(&Now { offline: true, ..now(&messages) });
        assert_eq!((away.look, away.words.as_str()), (Look::Unread, "Fără conexiune · 2 mesaje necitite"));
        let asks = face(&Now { needs: Some("Serviciu".into()), offline: true, ..now(&messages) });
        assert_eq!((asks.look, asks.words.as_str()), (Look::Attention, "Serviciu cere atenție"));
        assert_eq!(asks.menu[0], Item::new(1, "Serviciu cere atenție", Some(("activate", None))));
        for (unread, words) in [(1, "Un mesaj necitit"), (19, "19 mesaje necitite"), (20, "20 de mesaje necitite")] {
            assert_eq!(face(&Now { unread, ..now(&messages) }).words, words);
        }
        let quiet = face(&Now { quiet: Some("la 14:00".into()), ..now(&[]) });
        assert!(quiet.menu.contains(&Item::new(10, "Pornește notificările (oprite până la 14:00)", Some(("pause", Some("off".to_variant()))))));
    }

    #[test]
    fn the_menu_is_the_same_in_every_language() {
        let messages = [message(7), message(3)];
        let here = face(&now(&messages));
        for language in &crate::i18n::LANGUAGES {
            let (there, asks) = crate::i18n::testing::with(language.code, || {
                (face(&now(&messages)), face(&Now { needs: Some("Serviciu".into()), ..now(&messages) }))
            });
            assert_eq!((there.look, there.menu.len(), &there.menu[1..3]), (here.look, here.menu.len(), &here.menu[1..3]), "{}", language.code);
            assert!(there.words.contains('2') && !there.words.contains('{'), "{}: {}", language.code, there.words);
            assert!(asks.words.contains("Serviciu"), "{}: {}", language.code, asks.words);
        }
    }
}
