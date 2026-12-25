//! Trierea: arhivare, ștergere, mutare, citit, stea, și „Anulează” pentru toate.

use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;

use super::places::{self, Triage};
use super::widgets;
use super::window::{Window, or_default};
use crate::engine::{self, Command};
use crate::imap::MailError;
use crate::model::{Kind, Mark, Message, Place, Role};
use crate::rules::Rule;
use crate::text;

/// Cât se poate anula o mutare. Mai mult decât stă mesajul de pe ecran, ca un clic
/// în ultima clipă să mai prindă.
pub(super) const UNDO_SECONDS: i64 = 7;

/// O schimbare care se mai poate anula.
pub(super) struct Undo {
    toast: adw::Toast,
    what: Undone,
    until: i64,
    made: Instant,
}

pub(super) enum Undone {
    /// Mesajele, câte s-au mutat cu adevărat și care dintre ele era deschis.
    Move(Vec<i64>, usize, Option<i64>),
    /// Marcate deodată: doar cele care chiar s-au schimbat, și cum sunt acum.
    Mark(Vec<i64>, Mark, bool),
    /// Amânate, cu ora la care se întorceau înainte.
    Snooze(Vec<(i64, Option<i64>)>),
    /// Grupul ales pentru o adresă, cu cel de dinainte.
    Kind(String, Option<Kind>),
    /// O regulă nouă, cea pe care a înlocuit-o și mesajele mutate odată cu ea, ca la `Move`.
    Rule { id: i64, before: Option<Rule>, moved: (Vec<i64>, usize, Option<i64>) },
}

impl Window {
    /// Ce privește o comandă: mesajele bifate sau cel deschis.
    pub(super) fn chosen(&self) -> Vec<Message> {
        let picked = self.picked.borrow();
        let wanted = |id: &i64| match &*picked {
            Some(picked) => picked.contains(*id),
            None => self.opened.get() == Some(*id),
        };
        let mut chosen: Vec<Message> = self.listed().into_iter().filter(|m| m.id > 0 && wanted(&m.id)).collect();
        // Un mesaj din conversație se citește fără să fie în listă.
        let alone = chosen.is_empty() && picked.is_none();
        if let Some(guest) = self.guest.borrow().as_ref().filter(|g| alone && wanted(&g.message.id)) {
            chosen.push(guest.message.clone());
        }
        chosen
    }

    /// Trierea cu mouse-ul: după mutare, mesajul următor ajunge sub același buton.
    pub(super) fn click_triage(self: &Rc<Self>, messages: &[Message], button: fn(Role) -> Triage) {
        let double = gtk::Settings::default().map_or(400, |s| s.gtk_double_click_time());
        let double = Duration::from_millis(double.clamp(0, 1000) as u64);
        if self.clicked.get().is_some_and(|last| last.elapsed() < double) {
            return;
        }
        self.clicked.set(Some(Instant::now()));
        self.triage(messages, button);
    }

    /// Arhivare sau ștergere, după dosarul în care stau mesajele.
    pub(super) fn triage(self: &Rc<Self>, messages: &[Message], button: fn(Role) -> Triage) {
        let ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
        match button(places::common_role(messages)).place {
            _ if ids.is_empty() => self.stop_picking(),
            Place::Delete => self.confirm_delete(ids),
            place => {
                self.unpick(&ids);
                self.move_messages(ids, place);
            }
        }
    }

    pub(super) fn confirm_delete(self: &Rc<Self>, ids: Vec<i64>) {
        let title = trn!(ids.len(), "Ștergi definitiv mesajul?", "Ștergi definitiv {n} mesaje?", "Ștergi definitiv {n} de mesaje?");
        let text = match ids.len() {
            1 => tr!("Dispare și de pe server. Nu se mai poate recupera."),
            _ => tr!("Dispar și de pe server. Nu se mai pot recupera."),
        };
        let alert = adw::AlertDialog::new(Some(&title), Some(text));
        alert.add_responses(&[("cancel", tr!("Renunță")), ("delete", tr!("Șterge definitiv"))]);
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        alert.connect_response(Some("delete"), glib::clone!(#[weak(rename_to = this)] self, move |_, _| {
            this.unpick(&ids);
            this.move_messages(ids.clone(), Place::Delete);
        }));
        alert.present(Some(&self.active()));
    }

    /// „Mută în…”, lângă butonul care se vede.
    pub(super) fn show_places(self: &Rc<Self>, messages: &[Message]) {
        let parent = match () {
            () if self.picking() => &self.list.pick_actions[3],
            () if self.reader.more.is_mapped() => &self.reader.more,
            () => &self.list.pick_button,
        };
        self.show_places_at(messages, parent.upcast_ref(), None);
    }

    pub(super) fn show_places_at(self: &Rc<Self>, messages: &[Message], parent: &gtk::Widget, at: Option<(f64, f64)>) {
        let targets = places::targets(messages, &self.folders.borrow(), &self.accounts.borrow());
        if messages.is_empty() || targets.is_empty() {
            return;
        }
        let ids: Vec<i64> = messages.iter().map(|m| m.id).collect();
        let from_list = self.focused_row().is_some();
        places::open_menu(parent, at, targets, glib::clone!(#[weak(rename_to = this)] self, move |target| {
            // Focusul era în meniu; din listă, trece pe mesajul următor.
            if let Some(view) = this.list.scroller.child().filter(|_| from_list) {
                view.grab_focus();
            }
            this.unpick(&ids);
            this.move_messages(ids.clone(), target.place);
        }));
    }

    pub(super) fn toggle_read(self: &Rc<Self>) {
        let chosen = self.chosen();
        let on = chosen.iter().any(|m| !m.header.flags.seen);
        self.mark_chosen(&chosen, Mark::Seen, on);
    }

    pub(super) fn toggle_star(self: &Rc<Self>) {
        let chosen = self.chosen();
        let on = chosen.iter().any(|m| !m.header.flags.flagged);
        self.mark_chosen(&chosen, Mark::Flagged, on);
    }

    /// Marchează mai multe deodată; se poate anula, altfel nu s-ar mai ști care erau necitite.
    pub(super) fn mark_chosen(self: &Rc<Self>, chosen: &[Message], mark: Mark, on: bool) {
        let ids: Vec<i64> = chosen.iter().map(|m| m.id).collect();
        if mark == Mark::Seen && !on && self.smart() {
            // Rămâne sub mouse, printre cele văzute, până se schimbă lista.
            let kept = self.keep.borrow();
            self.left.borrow_mut().extend(chosen.iter().filter(|m| m.header.flags.seen && !kept.contains(&m.id)).map(|m| m.id));
        }
        self.mark(&ids, mark, on);
        let was = |m: &&Message| if mark == Mark::Seen { m.header.flags.seen } else { m.header.flags.flagged };
        let changed: Vec<i64> = chosen.iter().filter(|m| was(m) != on).map(|m| m.id).collect();
        if chosen.len() < 2 || changed.is_empty() {
            return;
        }
        self.offer_undo(marked(changed.len(), mark, on), Undone::Mark(changed, mark, on));
    }

    pub(super) fn mark(self: &Rc<Self>, ids: &[i64], mark: Mark, on: bool) {
        if ids.is_empty() {
            return;
        }
        if mark == Mark::Seen
            && self.opened.get().is_some_and(|id| ids.contains(&id))
            && let Some(timer) = self.read_timer.take()
        {
            timer.remove(); // o alegere explicită bate marcarea automată
        }
        // Din „Cu stea” sau „Necitite” mesajul pleacă abia când se schimbă lista, ca atunci când se citește.
        if mark == Mark::Flagged {
            self.unstarred.borrow_mut().extend(ids);
            if self.opened.get().is_some_and(|id| ids.contains(&id)) {
                self.reader.set_starred(on);
            }
        } else if let Some(open) = self.opened.get().filter(|id| ids.contains(id)) {
            self.keep.borrow_mut().push(open);
        }
        let result = self.store.borrow_mut().want(ids, mark, on);
        match result {
            Ok(()) => {
                self.send(Command::Push);
            }
            Err(e) => self.toast(&MailError::from(e).to_string()),
        }
        // Imediat, nu cu întârzierea de la sincronizare: utilizatorul așteaptă să vadă ce a făcut.
        self.reload_messages();
    }

    pub(super) fn move_messages(self: &Rc<Self>, ids: Vec<i64>, place: Place) {
        if ids.is_empty() {
            return;
        }
        let next = self.next_after(&ids);
        let now = engine::now();
        // Ștergerea definitivă a fost confirmată și nu se mai poate anula.
        let until = if place == Place::Delete { now } else { now + UNDO_SECONDS };
        let result = self.store.borrow_mut().request_move(&ids, place, until);
        let moved = match result {
            Ok(0) => {
                self.schedule_reload();
                return self.toast(if ids.len() == 1 { tr!("Mesajul e deja acolo") } else { tr!("Mesajele sunt deja acolo") });
            }
            Ok(moved) => moved,
            Err(e) => return self.toast(&MailError::from(e).to_string()),
        };
        self.send(Command::Push);
        self.close_own(&ids);

        let folder = place.folder().and_then(|id| self.folders.borrow().iter().find(|f| f.id == id).map(|f| text::header_line(&f.title, 60)));
        let title = moved_to(moved, place, folder.as_deref());
        // Altfel ar apărea din nou după cea cu „Anulează”.
        if let Some(old) = self.deleted.take() {
            old.dismiss();
        }
        if place == Place::Delete {
            let toast = adw::Toast::builder().title(title).use_markup(false).build();
            self.deleted.replace(Some(toast.clone()));
            self.toasts.add_toast(toast);
            return self.select_or_reload(next);
        }
        let open = self.opened.get().filter(|id| ids.contains(id));
        self.offer_undo(title, Undone::Move(ids, moved, open));
        self.select_or_reload(next);
    }

    pub(super) fn offer_undo(self: &Rc<Self>, title: String, what: Undone) {
        // Înaintea altor mesaje: în spatele lor ar apărea abia când nu se mai poate anula.
        let toast = adw::Toast::builder()
            .title(&title)
            .use_markup(false)
            .custom_title(&widgets::toast_title(&title))
            .button_label(tr!("Anulează"))
            .timeout(5)
            .priority(adw::ToastPriority::High)
            .build();
        toast.connect_button_clicked(glib::clone!(#[weak(rename_to = this)] self, move |toast| this.undo_shown(toast)));
        let now = engine::now();
        let older: Vec<adw::Toast> = {
            let mut undo = self.undo.borrow_mut();
            let older = undo.iter().map(|u| u.toast.clone()).collect();
            undo.retain(|u| u.until > now);
            undo.push(Undo { toast: toast.clone(), what, until: now + UNDO_SECONDS, made: Instant::now() });
            older
        };
        older.iter().for_each(adw::Toast::dismiss);
        self.toasts.add_toast(toast);
    }

    /// Ce se deschide după ce pleacă aceste mesaje: None când cel deschis rămâne pe loc. Se alege
    /// înainte ca ele să dispară din listă.
    pub(super) fn next_after(&self, ids: &[i64]) -> Option<Option<i64>> {
        let open = self.opened.get().filter(|open| ids.contains(open))?;
        let free = |id: &&i64| !ids.contains(id);
        // Din conversație se revine la mesajul de la care a pornit.
        let origin = self.guest.borrow().as_ref().and_then(|g| g.origin);
        if let Some(origin) = origin.filter(|id| free(&id)) {
            return Some(Some(origin));
        }
        let near = |order: &[i64]| {
            let at = order.iter().position(|id| *id == open).unwrap_or(0);
            order[at..].iter().find(free).or(order[..at].iter().rev().find(free)).copied()
        };
        // Într-un card, cel care îi ia locul poate nici nu se vede încă; din card se iese abia când e gol.
        Some(self.card_of(open).and_then(|card| near(&card.ids)).or_else(|| near(&self.order())))
    }

    /// Bifele se termină după o acțiune pe ele; una făcută pe alt mesaj le lasă în pace.
    pub(super) fn unpick(self: &Rc<Self>, ids: &[i64]) {
        let touched = self.picked.borrow().as_ref().is_some_and(|p| p.is_empty() || ids.iter().any(|id| p.contains(*id)));
        if touched {
            self.stop_picking();
        }
    }

    /// `next`: None când mesajul deschis rămâne pe loc.
    pub(super) fn select_or_reload(self: &Rc<Self>, next: Option<Option<i64>>) {
        match next {
            Some(next) => self.select(next),
            None => {
                self.reload_messages();
            }
        }
    }

    /// „Anulează” de pe acest mesaj, chiar dacă între timp s-a făcut altceva în altă fereastră.
    fn undo_shown(self: &Rc<Self>, toast: &adw::Toast) {
        let at = self.undo.borrow().iter().position(|u| u.toast == *toast);
        if let Some(at) = at {
            let undo = self.undo.borrow_mut().remove(at);
            self.undo(undo);
        }
    }

    pub(super) fn undo_last(self: &Rc<Self>) {
        // Un mesaj care încă nu a plecat se oprește la fel, dacă el e ultimul lucru făcut.
        if self.take_back_last(self.undo.borrow().last().map(|u| u.made)) {
            return;
        }
        let last = self.undo.borrow_mut().pop();
        if let Some(undo) = last {
            self.undo(undo);
        }
    }

    fn undo(self: &Rc<Self>, Undo { toast, what, .. }: Undo) {
        toast.dismiss();
        let mut late = tr!("Prea târziu: mutarea e deja pe server");
        let (ids, moved, open) = match what {
            Undone::Move(ids, moved, open) => (ids, moved, open),
            Undone::Mark(ids, mark, on) => return self.mark(&ids, mark, !on),
            Undone::Snooze(before) => return self.undo_snooze(&before),
            Undone::Kind(address, before) => return self.undo_kind(&address, before),
            Undone::Rule { id, before, moved } => {
                self.undo_rule(id, before.as_ref());
                if moved.1 == 0 {
                    return self.toast(tr!("Regula nouă a fost ștearsă"));
                }
                late = tr!("Regula nouă a fost ștearsă, dar mesajele au rămas mutate");
                moved
            }
        };
        let undone = or_default(self.store.borrow_mut().undo_move(&ids));
        if undone < moved {
            self.toast(late);
        }
        if undone > 0 {
            self.send(Command::Push);
            self.reload_messages();
            // Mutat din alt dosar: ce se citește acum rămâne deschis. În lista inteligentă la fel, când s-a mutat
            // un grup întreg fără cel deschis: primul din el poate nici nu se vedea.
            let back = if self.smart() {
                open.or(ids.first().copied().filter(|_| ids.len() == 1)).filter(|id| self.in_view(*id))
            } else {
                ids.iter().copied().find(|id| self.find(*id).is_some())
            };
            if back.is_some() {
                self.select(back);
            }
        }
    }
}

/// Ce s-a făcut cu mesajele mutate; `folder`: numele dosarului, dacă mai e știut.
fn moved_to(moved: usize, place: Place, folder: Option<&str>) -> String {
    match (place, folder) {
        (Place::Archive, _) => trn!(moved, "Mesaj arhivat", "{n} mesaje arhivate", "{n} de mesaje arhivate"),
        (Place::Trash, _) => trn!(moved, "Mesaj șters", "{n} mesaje șterse", "{n} de mesaje șterse"),
        (Place::Junk, _) => trn!(moved, "Mesaj marcat ca spam", "{n} mesaje marcate ca spam", "{n} de mesaje marcate ca spam"),
        (Place::Inbox, _) => trn!(moved, "Mesaj mutat în Inbox", "{n} mesaje mutate în Inbox", "{n} de mesaje mutate în Inbox"),
        (Place::Folder(_), Some(folder)) => {
            trn!(moved, "Mesaj mutat în {folder}", "{n} mesaje mutate în {folder}", "{n} de mesaje mutate în {folder}", folder = folder)
        }
        (Place::Folder(_), None) => trn!(moved, "Mesaj mutat în alt dosar", "{n} mesaje mutate în alt dosar", "{n} de mesaje mutate în alt dosar"),
        (Place::Delete, _) => trn!(moved, "Mesaj șters definitiv", "{n} mesaje șterse definitiv", "{n} de mesaje șterse definitiv"),
    }
}

/// Ce scrie lângă „Anulează” după ce s-au marcat mai multe deodată.
pub(super) fn marked(changed: usize, mark: Mark, on: bool) -> String {
    match (mark, on) {
        (Mark::Seen, true) => trn!(changed, "Un mesaj marcat citit", "{n} mesaje marcate citite", "{n} de mesaje marcate citite"),
        (Mark::Seen, false) => trn!(changed, "Un mesaj marcat necitit", "{n} mesaje marcate necitite", "{n} de mesaje marcate necitite"),
        (_, true) => trn!(changed, "Un mesaj a primit stea", "{n} mesaje au primit stea", "{n} de mesaje au primit stea"),
        (_, false) => trn!(changed, "Un mesaj a rămas fără stea", "{n} mesaje au rămas fără stea", "{n} de mesaje au rămas fără stea"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{LANGUAGES, testing::with};

    #[test]
    fn what_was_marked_reads_naturally() {
        assert_eq!(marked(1, Mark::Seen, true), "Un mesaj marcat citit");
        assert_eq!(marked(3, Mark::Seen, false), "3 mesaje marcate necitite");
        assert_eq!(marked(499, Mark::Flagged, true), "499 de mesaje au primit stea");
        assert_eq!(moved_to(1, Place::Folder(1), Some("Casă")), "Mesaj mutat în Casă");
        assert_eq!(moved_to(3, Place::Folder(1), None), "3 mesaje mutate în alt dosar");
        assert_eq!(moved_to(1200, Place::Junk, None), "1.200 de mesaje marcate ca spam");
    }

    #[test]
    fn every_language_says_how_many() {
        for language in &LANGUAGES {
            for n in [1, 2, 5, 20, 21, 1200] {
                let texts = with(language.code, || {
                    let mut texts = vec![moved_to(n, Place::Folder(1), Some("{n}"))];
                    assert!(texts[0].contains("{n}"), "{}: {}", language.code, texts[0]);
                    texts[0] = texts[0].replace("{n}", "");
                    texts.extend([Place::Archive, Place::Trash, Place::Junk, Place::Inbox, Place::Folder(1), Place::Delete].map(|place| moved_to(n, place, None)));
                    texts.extend([(Mark::Seen, true), (Mark::Seen, false), (Mark::Flagged, true), (Mark::Flagged, false)].map(|(mark, on)| marked(n, mark, on)));
                    texts
                });
                let count = with(language.code, || text::number(n));
                for text in texts {
                    assert!((n == 1 || text.contains(&count)) && !text.contains(['{', '}']), "{}: {text}", language.code);
                }
            }
        }
    }
}
