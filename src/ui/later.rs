//! „Amână”: când se întorc mesajele, meniul cu orele obișnuite și fereastra cu altă dată.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib::{self, DateTime};

use super::menus::entry;
use super::month::Month;
use super::triage::Undone;
use super::window::{Window, or_default};
use super::{date, widgets};
use crate::engine::{self, Command};
use crate::imap::MailError;
use crate::model::{Message, Role};
use crate::i18n;

const MORNING: i32 = 8;

fn at(day: &DateTime, hour: i32, minute: i32) -> Option<DateTime> {
    DateTime::from_local(day.year(), day.month(), day.day_of_month(), hour, minute, 0.0).ok()
}

/// Orele propuse, fără cele care ar cădea în același moment.
fn choices(now: &DateTime) -> Vec<(&'static str, DateTime)> {
    let morning = |days: i32| now.add_days(days).ok().and_then(|day| at(&day, MORNING, 0));
    let today = if now.hour() < MORNING - 2 {
        // Noaptea, „mai târziu azi” înseamnă la trezire.
        morning(0).map(|t| (tr!("Azi dimineață"), t))
    } else {
        // Peste vreo trei ore, la oră fixă, dar nu noaptea.
        let hour = now.hour() + 3 + i32::from(now.minute() > 0);
        (hour <= 21).then(|| at(now, hour, 0)).flatten().map(|t| (tr!("Mai târziu azi"), t))
    };
    let until_monday = 8 - now.day_of_week();
    let monday = (until_monday > 1).then(|| morning(until_monday)).flatten();
    [today, morning(1).map(|t| (tr!("Mâine dimineață"), t)), monday.map(|t| (tr!("Luni dimineață"), t))].into_iter().flatten().collect()
}

/// Mesajele care se pot amâna: cele din Spam și Coș rămân pe loc.
pub(super) fn can_wait(message: &Message) -> bool {
    message.id > 0 && !matches!(message.role, Role::Junk | Role::Trash)
}

/// E ascuns acum, până se întoarce?
pub(super) fn is_waiting(message: &Message) -> bool {
    message.snoozed.is_some_and(|until| until > engine::now())
}

impl Window {
    /// Tasta B: meniul stă lângă butonul care se vede.
    pub(super) fn snooze(self: &Rc<Self>, ids: Vec<i64>) {
        let parent = match () {
            () if self.picking() => &self.list.pick_actions[4],
            () if self.reader.more.is_mapped() => &self.reader.more,
            () => &self.list.pick_button,
        };
        self.show_later(ids, parent.upcast_ref(), None);
    }

    pub(super) fn show_later(self: &Rc<Self>, ids: Vec<i64>, parent: &gtk::Widget, place: Option<(f64, f64)>) {
        if ids.is_empty() {
            return;
        }
        let messages: Vec<Message> = ids.iter().filter_map(|id| self.stored(*id)).collect();
        if !messages.iter().any(can_wait) {
            return self.toast(tr!("Mesajele din Spam și Coș nu se pot amâna"));
        }
        let Some(now) = date::now() else { return };
        let mut times = Vec::new();
        for (title, when) in choices(&now) {
            let (ids, until) = (ids.clone(), when.to_unix());
            times.push(entry("clock", title, date::ahead(until, &now), move |w| w.snooze_until(&ids, until)));
        }
        let mut other = vec![entry("calendar", tr!("Alege data…"), "", {
            let ids = ids.clone();
            move |w| w.choose_return(ids.clone())
        })];
        if messages.iter().any(is_waiting) {
            other.push(entry("inbox", tr!("Readu acum în listă"), "", move |w| w.bring_back(&ids)));
        }
        self.popup_menu(parent, place, vec![times, other]);
    }

    pub(super) fn snooze_until(self: &Rc<Self>, ids: &[i64], until: i64) {
        let next = self.next_after(ids);
        let result = self.store.borrow_mut().snooze(ids, until);
        let before = match result {
            Ok(before) if before.is_empty() => return self.toast(tr!("Mesajele din Spam și Coș nu se pot amâna")),
            Ok(before) => before,
            Err(e) => return self.toast(&MailError::from(e).to_string()),
        };
        self.send(Command::Push); // motorul află ora
        self.unpick(ids);
        let when = date::now().map(|now| date::ahead(until, &now)).unwrap_or_default();
        // traducere: {when} e „14:00”, „mâine, 08:00” sau „4 ian., 08:00”
        let title = trn!(before.len(), "Mesaj amânat până {when}", "{n} mesaje amânate până {when}", "{n} de mesaje amânate până {when}", when = spoken(&when));
        // În „Amânate” mesajul rămâne în listă, doar cu altă oră.
        let next = next.filter(|_| !before.iter().all(|(id, _)| self.stays_listed(*id)));
        self.offer_undo(title, Undone::Snooze(before));
        self.select_or_reload(next);
    }

    fn stays_listed(&self, id: i64) -> bool {
        self.sidebar.selected() == super::sidebar::View::Snoozed && self.position(id).is_some()
    }

    pub(super) fn undo_snooze(self: &Rc<Self>, before: &[(i64, Option<i64>)]) {
        if let Err(e) = self.store.borrow_mut().undo_snooze(before, engine::now()) {
            return self.toast(&MailError::from(e).to_string());
        }
        self.send(Command::Push);
        self.reload_messages();
        if let Some((id, _)) = before.iter().find(|(id, _)| self.in_view(*id)) {
            self.select(Some(*id));
        }
    }

    /// Înapoi la locul lor obișnuit din listă, fără să mai aștepte.
    pub(super) fn bring_back(self: &Rc<Self>, ids: &[i64]) {
        let next = self.next_after(ids);
        let done = or_default(self.store.borrow_mut().unsnooze(ids));
        self.send(Command::Push);
        self.unpick(ids);
        if done > 0 {
            self.toast(&trn!(done, "Mesajul e din nou în listă", "{n} mesaje sunt din nou în listă", "{n} de mesaje sunt din nou în listă"));
        }
        self.select_or_reload(next);
    }

    /// „Alege data…”: calendar și oră.
    fn choose_return(self: &Rc<Self>, ids: Vec<i64>) {
        let Some((now, tomorrow)) = date::now().and_then(|now| Some((now.clone(), now.add_days(1).ok()?))) else { return };
        let month = Month::new(now.ymd(), tomorrow.ymd());
        let hour = widgets::field("08:00");
        hour.set_text("08:00");
        hour.set_hexpand(false);
        hour.set_width_chars(6);
        hour.set_max_width_chars(6);
        hour.add_css_class("tnum");
        let label = widgets::label(tr!("La ora"), &["t-ui"]);
        label.set_mnemonic_widget(Some(&hour));
        label.set_hexpand(true);
        let line = widgets::row(8);
        line.append(&label);
        line.append(&hour);
        let note = widgets::paragraph("", &["t-snippet", "ink-3"]);
        let content = widgets::column(12);
        content.append(&month.widget);
        content.append(&line);
        content.append(&note);
        let alert = adw::AlertDialog::new(Some(tr!("Când se întoarce?")), None);
        alert.set_extra_child(Some(&content));
        alert.add_responses(&[("cancel", tr!("Renunță")), ("later", tr!("Amână"))]);
        alert.set_response_appearance("later", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("later"));
        alert.set_close_response("cancel");

        let chosen = {
            let (month, hour) = (month.clone(), hour.clone());
            move || {
                let ((year, month, day), (hour, minute)) = (month.chosen(), date::parse_time(&hour.text())?);
                DateTime::from_local(year, month, day, hour, minute, 0.0).ok()
            }
        };
        let check = glib::clone!(#[weak] alert, #[weak] hour, #[weak] note, #[strong] chosen, move || {
            let when = chosen();
            let future = when.as_ref().filter(|t| t.to_unix() > engine::now());
            alert.set_response_enabled("later", future.is_some());
            if when.is_none() { hour.add_css_class("bad") } else { hour.remove_css_class("bad") }
            note.set_text(&match (&when, future) {
                (None, _) => tr!("Scrie ora ca 08:30.").to_owned(),
                (_, None) => tr!("Momentul ales a trecut deja.").to_owned(),
                (_, Some(t)) => capital(&date::long(t.to_unix())),
            });
        });
        check();
        month.connect_changed(check.clone());
        hour.connect_changed(move |_| check());
        hour.connect_activate(glib::clone!(#[weak] alert, #[strong] chosen, #[weak(rename_to = this)] self, #[strong] ids, move |_| {
            if let Some(when) = chosen().filter(|t| t.to_unix() > engine::now()) {
                alert.close();
                this.snooze_until(&ids, when.to_unix());
            }
        }));
        alert.connect_response(Some("later"), glib::clone!(#[weak(rename_to = this)] self, move |_, _| {
            if let Some(when) = chosen() {
                this.snooze_until(&ids, when.to_unix());
            }
        }));
        alert.present(Some(&self.active()));
    }
}

/// După „până”: „la 14:00”, „mâine, 08:00”, „pe 4 ian., 08:00”. În alte limbi, prepoziția e în fraza tradusă.
pub(super) fn spoken(when: &str) -> String {
    if i18n::language().code != "ro" {
        return when.to_owned();
    }
    match when.starts_with(|c: char| c.is_ascii_digit()) {
        true if when.contains(',') => format!("pe {when}"),
        true => format!("la {when}"),
        false => when.to_owned(),
    }
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or(String::new(), |first| first.to_uppercase().chain(letters).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(y: i32, m: i32, d: i32, h: i32, min: i32) -> Vec<(&'static str, String)> {
        let now = DateTime::from_local(y, m, d, h, min, 0.0).unwrap();
        let found = choices(&now);
        assert!(found.iter().all(|(_, t)| t.to_unix() > now.to_unix()));
        assert!(found.windows(2).all(|w| w[0].1.to_unix() < w[1].1.to_unix()));
        found.into_iter().map(|(title, t)| (title, date::ahead(t.to_unix(), &now))).collect()
    }

    #[test]
    fn times_make_sense_at_any_hour() {
        let titles = |l: &[(&'static str, String)]| l.iter().map(|(t, _)| *t).collect::<Vec<_>>();
        let thursday = on(2026, 12, 24, 10, 20);
        assert_eq!(thursday, [("Mai târziu azi", "14:00".into()), ("Mâine dimineață", "mâine, 08:00".into()), ("Luni dimineață", "luni, 08:00".into())]);
        assert_eq!(on(2026, 12, 24, 18, 0)[0].1, "21:00");
        // Seara târziu nu mai e „azi”, iar noaptea se propune dimineața care vine.
        assert_eq!(titles(&on(2026, 12, 24, 18, 1)), ["Mâine dimineață", "Luni dimineață"]);
        assert_eq!(on(2026, 12, 24, 1, 0)[0], ("Azi dimineață", "08:00".into()));
        // Duminica, mâine e chiar luni. Lunea, „luni” e cea de peste o săptămână.
        assert_eq!(titles(&on(2026, 12, 27, 12, 0)), ["Mai târziu azi", "Mâine dimineață"]);
        assert_eq!(on(2026, 12, 28, 12, 0)[2], ("Luni dimineață", "4 ian., 08:00".into()));
    }

    #[test]
    fn the_time_reads_well() {
        assert_eq!((spoken("14:00"), spoken("mâine, 08:00"), spoken("4 ian., 08:00")), ("la 14:00".into(), "mâine, 08:00".into(), "pe 4 ian., 08:00".into()));
        assert_eq!(crate::i18n::testing::with("de", || spoken("14:00")), "14:00");
        assert_eq!(capital("sâmbătă, 26 dec. 2026, 08:00"), "Sâmbătă, 26 dec. 2026, 08:00");
    }
}
