//! Mesajul deschis: ce se cere din bara lui, textul, conversația și fișierele. Același cod pentru
//! fereastra principală și pentru un mesaj aflat în fereastra lui.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use super::composer::Composer;
use super::own_window::OwnWindow;
use super::reader::{Ask, Reader};
use super::web_view::Images;
use super::window::{Window, or_default};
use super::{attachments, output, places, rich_view, row};
use crate::engine::{Command, State};
use crate::imap::MailError;
use crate::model::{Mark, Message};
use crate::settings::MarkRead;
use crate::text;

/// Unde se citește mesajul despre care e vorba.
#[derive(Clone)]
pub(super) enum Spot {
    Main,
    Own(Rc<OwnWindow>),
}

/// Ce urmează după ce motorul a descărcat niște fișiere.
pub(super) enum Then {
    Open(usize),
    /// None: toate.
    Save(Option<usize>),
    /// Mesajul întreg, ca să se vadă toate atașamentele.
    Show,
    Attach(Rc<Composer>),
    /// Mesajul așa cum a venit, salvat ca fișier `.eml`.
    SaveMessage,
    /// La fel, dar arătat ca text.
    ShowSource,
}

/// O descărcare în curs: mesajul, ce urmează și fereastra din care s-a cerut.
pub(super) struct Fetching {
    message: i64,
    then: Then,
    spot: Spot,
}

/// Un mesaj din conversație care nu e în lista de acum, dar se citește în dreapta.
pub(super) struct Guest {
    pub(super) message: Message,
    /// Mesajul din listă de la care s-a ajuns la el.
    pub(super) origin: Option<i64>,
}

impl Window {
    pub(super) fn reader<'a>(&'a self, spot: &'a Spot) -> &'a Reader {
        match spot {
            Spot::Main => &self.reader,
            Spot::Own(own) => &own.reader,
        }
    }

    pub(super) fn front(&self, spot: &Spot) -> gtk::Window {
        match spot {
            Spot::Main => self.window.clone().upcast(),
            Spot::Own(own) => own.window.clone().upcast(),
        }
    }

    /// Mesajul din acest loc, cu starea lui de acum.
    pub(super) fn message_in(&self, spot: &Spot) -> Option<Message> {
        match spot {
            Spot::Main => self.opened.get().and_then(|id| self.find(id)),
            Spot::Own(own) => self.stored(own.id.get()),
        }
    }

    pub(super) fn stored(&self, id: i64) -> Option<Message> {
        or_default(self.store.borrow().message(id))
    }

    /// Toate locurile în care se citește acum acest mesaj.
    fn spots(&self, id: i64) -> Vec<Spot> {
        let main = (self.opened.get() == Some(id)).then_some(Spot::Main);
        let own = self.own.borrow().iter().filter(|o| o.id.get() == id).cloned().map(Spot::Own).collect::<Vec<_>>();
        main.into_iter().chain(own).collect()
    }

    pub(super) fn ask(self: &Rc<Self>, what: Ask) {
        self.ask_in(&Spot::Main, what);
    }

    pub(super) fn ask_in(self: &Rc<Self>, spot: &Spot, what: Ask) {
        let Some(message) = self.message_in(spot) else {
            // Între timp l-a mutat sau l-a șters altcineva, de pe alt aparat.
            if matches!(spot, Spot::Own(_)) {
                self.toast(tr!("Mesajul nu mai e în dosarul lui"));
            }
            return;
        };
        let one = std::slice::from_ref(&message);
        match what {
            Ask::Reply => self.reply(&message, false),
            Ask::ReplyAll => self.reply(&message, true),
            Ask::Forward => self.forward(&message),
            Ask::Archive => self.click_triage(one, places::archive),
            Ask::Trash => self.click_triage(one, places::trash),
            Ask::MoveTo => self.show_places_at(one, self.reader(spot).more.upcast_ref(), None),
            Ask::Snooze => self.show_later(vec![message.id], self.reader(spot).more.upcast_ref(), None),
            Ask::Star => self.mark(&[message.id], Mark::Flagged, !message.header.flags.flagged),
            Ask::More => self.show_more(spot, &message),
            Ask::Retry => self.show_body(spot, &message),
            Ask::OpenPart(part) => self.fetch(spot, message.id, vec![part], Then::Open(part)),
            Ask::SavePart(part) => self.fetch(spot, message.id, vec![part], Then::Save(Some(part))),
            Ask::SaveAll => self.fetch(spot, message.id, self.reader(spot).attachments().indexes(), Then::Save(None)),
            Ask::AllParts => self.fetch(spot, message.id, Vec::new(), Then::Show),
            Ask::Browser => self.open_in_browser(spot, &message),
            Ask::ContinueDraft => self.continue_draft(&message),
            Ask::Visit(id) => self.visit(spot, id),
            Ask::Unsubscribe => self.unsubscribe(spot, &message),
            Ask::Print => self.print(spot, &message),
            Ask::SaveMessage => self.fetch(spot, message.id, Vec::new(), Then::SaveMessage),
            Ask::Source => self.fetch(spot, message.id, Vec::new(), Then::ShowSource),
            Ask::Answer(answer) => self.answer_invite(spot, &message, answer),
            Ask::OpenInvite => self.open_invite(spot, &message),
        }
    }

    // --- deschidere ---

    pub(super) fn open(self: &Rc<Self>, message: &Message) {
        // În selecția multiplă clicul bifează; ciornele se deschid în fereastra lor.
        if self.picking() || message.id < 0 {
            return;
        }
        if self.opened.replace(Some(message.id)) == Some(message.id) {
            return;
        }
        if self.guest.borrow().as_ref().is_some_and(|g| g.message.id != message.id) {
            self.guest.take();
        }
        if let Some(timer) = self.read_timer.take() {
            timer.remove();
        }
        // Un mesaj ales de aplicație nu scoate utilizatorul din listă.
        if !self.quiet.get() {
            self.inner.set_show_content(true);
        }
        self.fill(&Spot::Main, message);
        if !message.header.flags.seen && !self.quiet.get() {
            self.read_automatically(message.id);
        }
    }

    /// Pune mesajul în cititor: antetul, conversația și textul.
    pub(super) fn fill(self: &Rc<Self>, spot: &Spot, message: &Message) {
        let reader = self.reader(spot);
        let accounts = self.accounts.borrow();
        reader.show_header(message, accounts.iter().find(|a| a.id == message.account_id));
        drop(accounts);
        reader.set_starred(message.header.flags.flagged);
        self.show_conversation(spot, message.id);
        self.show_body(spot, message);
        // Fără atașamente și fără aspect: se vede ce este, iar restul se cere o dată la deschidere.
        if self.has_content(message.id) && or_default(self.store.borrow().needs_refresh(message.id)) {
            self.send(Command::LoadBody(message.id));
        }
        match spot {
            Spot::Main => self.look_ahead(true),
            // Vecinii sunt ai listei; aici doar se notează că mesajul s-a deschis.
            Spot::Own(_) => {
                self.send(Command::Reading { message: message.id, next: Vec::new() });
            }
        }
    }

    /// Utilizatorul a ales chiar mesajul pe care aplicația îl deschisese.
    pub(super) fn read_opened(self: &Rc<Self>) {
        let unread = self.opened.get().and_then(|id| self.find(id)).filter(|m| !m.header.flags.seen);
        if let Some(message) = unread
            && self.read_timer.borrow().is_none()
        {
            self.read_automatically(message.id);
        }
    }

    /// Un mesaj deschis de utilizator devine citit, după setarea lui.
    pub(super) fn read_automatically(self: &Rc<Self>, id: i64) {
        let run = glib::clone!(#[weak(rename_to = this)] self, move || {
            // Rămâne în lista „Necitite” cât timp filtrul nu se schimbă.
            this.keep.borrow_mut().push(id);
            let result = this.store.borrow_mut().want(&[id], Mark::Seen, true);
            if let Err(e) = result {
                eprintln!("marcarea ca citit: {e}");
            }
            this.send(Command::Push);
            this.schedule_reload();
        });
        let mode = self.settings.borrow().mark_read;
        match mode {
            MarkRead::Now => run(),
            MarkRead::After2s => {
                let timer = glib::timeout_add_local_once(Duration::from_secs(2), glib::clone!(#[weak(rename_to = this)] self, move || {
                    this.read_timer.take();
                    if !this.spots(id).is_empty() {
                        run();
                    }
                }));
                if let Some(old) = self.read_timer.replace(Some(timer)) {
                    old.remove();
                }
            }
            MarkRead::Never => {}
        }
    }

    pub(super) fn has_html(&self, id: i64) -> bool {
        or_default(self.store.borrow().content(id)).is_some_and(|c| c.html.is_some())
    }

    pub(super) fn has_content(&self, id: i64) -> bool {
        or_default(self.store.borrow().body(id)).is_some()
    }

    pub(super) fn show_body(&self, spot: &Spot, message: &Message) {
        let reader = self.reader(spot);
        let content = or_default(self.store.borrow().content(message.id));
        match content {
            Some(content) => {
                let images = or_default(self.store.borrow().inline_images(message.id));
                let allow = Images::for_mail(self.settings.borrow().images, message.role);
                reader.show_content(message, &content, images, allow);
                self.show_invite(spot, message, &content);
                if content.partial {
                    // Un mesaj adus din timp doar în parte: deschiderea cere și restul.
                    let online = self.states.borrow().get(&message.account_id).is_some_and(|s| !matches!(s, State::Failed(_)));
                    reader.attachments().wait_rest(online && or_default(self.store.borrow().needs_refresh(message.id)));
                }
                self.show_fetching(message.id);
            }
            None => {
                reader.show_loading(message);
                if !self.send(Command::LoadBody(message.id)) {
                    reader.show_error(&MailError::Network);
                }
            }
        }
    }

    /// Setarea „Imagini din internet” tocmai a trecut pe „Mereu”.
    pub(super) fn allow_images(&self) {
        let own = self.own.borrow().iter().cloned().map(Spot::Own).collect::<Vec<_>>();
        for spot in std::iter::once(Spot::Main).chain(own) {
            if self.message_in(&spot).is_some_and(|m| Images::for_mail(true, m.role) == Images::Load) {
                self.reader(&spot).allow_images();
            }
        }
    }

    /// Conținutul a venit din timp chiar cât mesajul îl aștepta.
    pub(super) fn show_arrived(&self, id: i64) {
        let waiting: Vec<Spot> = self.spots(id).into_iter().filter(|spot| self.reader(spot).is_waiting()).collect();
        if let Some(message) = self.stored(id).filter(|_| !waiting.is_empty()) {
            waiting.iter().for_each(|spot| self.show_body(spot, &message));
        }
    }

    /// Motorul a răspuns la `LoadBody`.
    pub(super) fn body_came(&self, id: i64, result: Result<(), MailError>) {
        let Some(message) = self.stored(id) else { return };
        for spot in self.spots(id) {
            match &result {
                Ok(()) => self.show_body(&spot, &message),
                // Textul salvat de o versiune veche rămâne pe ecran și fără internet.
                Err(_) if self.has_content(id) => {
                    let partial = or_default(self.store.borrow().content(id)).is_some_and(|c| c.partial);
                    if partial {
                        self.reader(&spot).attachments().wait_rest(false);
                    }
                }
                Err(e) => self.reader(&spot).show_error(e),
            }
        }
    }

    // --- conversația ---

    fn show_conversation(&self, spot: &Spot, id: i64) {
        let messages = or_default(self.store.borrow().conversation(id));
        let accounts = self.accounts.borrow();
        let own = |m: &Message| accounts.iter().any(|a| text::same_mailbox(&a.settings.email, &m.header.from_addr));
        self.reader(spot).strip.show(&messages, id, own);
    }

    /// A venit ceva nou: poate chiar un răspuns la mesajul care se citește.
    pub(super) fn refresh_conversations(&self) {
        if let Some(id) = self.opened.get() {
            self.show_conversation(&Spot::Main, id);
        }
        for own in self.own.borrow().iter() {
            self.show_conversation(&Spot::Own(own.clone()), own.id.get());
        }
    }

    /// Deschide alt mesaj din conversație, în același loc. Lista rămâne cea de acum.
    fn visit(self: &Rc<Self>, spot: &Spot, id: i64) {
        let Some(message) = self.stored(id) else { return self.schedule_reload() };
        if let Spot::Own(own) = spot {
            own.show(self, &message);
            return;
        }
        self.stop_picking();
        if self.position(id).is_none() && self.in_view(id) {
            // E într-un grup închis al listei inteligente.
            self.stay.borrow_mut().push(id);
            self.reload_messages();
        }
        if let Some(at) = self.position(id) {
            self.list.selection.set_selected(at);
            self.scroll_to(at, gtk::ListScrollFlags::NONE);
            return self.read_opened();
        }
        let before = self.guest.take().and_then(|g| g.origin).or(self.opened.get());
        let origin = before.filter(|id| self.position(*id).is_some());
        self.guest.replace(Some(Guest { message: message.clone(), origin }));
        self.list.selection.set_selected(gtk::INVALID_LIST_POSITION);
        self.open(&message);
    }

    // --- fișiere ---

    /// `parts` gol: toate, în afară de imaginile din text.
    pub(super) fn fetch(self: &Rc<Self>, spot: &Spot, message: i64, parts: Vec<usize>, then: Then) {
        let ticket = self.ticket.get() + 1;
        self.ticket.set(ticket);
        let command = match then {
            Then::SaveMessage | Then::ShowSource => Command::Source { message, ticket },
            _ => Command::Fetch { message, parts, ticket },
        };
        let asked = Fetching { message, then, spot: spot.clone() };
        if !self.send(command) {
            return self.fetched(asked, Err(tr!("Indisponibil în modul demo").to_owned()));
        }
        self.fetching.borrow_mut().insert(ticket, asked);
        self.show_fetching(message);
    }

    /// Semnul de descărcare de pe atașamente, și după ce mesajul s-a deschis din nou.
    fn show_fetching(&self, message: i64) {
        for spot in self.spots(message) {
            for asked in self.fetching.borrow().values().filter(|f| f.message == message) {
                set_busy(self.reader(&spot), &asked.then, true);
            }
        }
    }

    pub(super) fn fetched(self: &Rc<Self>, asked: Fetching, result: Result<Vec<PathBuf>, String>) {
        let Fetching { message, then, spot } = asked;
        for spot in self.spots(message) {
            set_busy(self.reader(&spot), &then, false);
        }
        // Altă descărcare a aceluiași mesaj poate fi încă pe drum.
        self.show_fetching(message);
        // Fereastra din care s-a cerut poate fi deja închisă.
        let spot = match spot {
            Spot::Own(own) if !self.own.borrow().iter().any(|o| Rc::ptr_eq(o, &own)) => Spot::Main,
            spot => spot,
        };
        let shown = self.message_in(&spot).filter(|m| m.id == message);
        let parent = self.front(&spot);
        match (then, result) {
            (Then::Attach(composer), result) => {
                let open = self.composers.borrow().iter().any(|c| Rc::ptr_eq(c, &composer));
                if open {
                    composer.fetched(result);
                }
            }
            (Then::SaveMessage | Then::ShowSource, Err(e)) => self.toast(&e),
            (_, Err(e)) if shown.is_some() => self.reader(&spot).attachments().show_error(&e),
            (_, Err(e)) => self.toast(&e),
            (Then::Open(_), Ok(files)) => {
                if let Some(file) = files.into_iter().next() {
                    attachments::open(&parent, file);
                }
            }
            (Then::Save(_), Ok(files)) => attachments::save(&parent, files),
            (Then::SaveMessage, Ok(files)) => attachments::save_as(&parent, files, tr!("Salvează mesajul")),
            (Then::ShowSource, Ok(files)) => {
                if let Some(file) = files.into_iter().next() {
                    output::show_source(&parent, file);
                }
            }
            (Then::Show, Ok(files)) => {
                let whole = or_default(self.store.borrow().content(message)).is_some_and(|c| !c.partial);
                if !whole {
                    attachments::save(&parent, files);
                } else if let Some(message) = shown {
                    self.show_body(&spot, &message);
                }
            }
        }
    }

    /// Mesajul așa cum l-a gândit expeditorul, cu imaginile de pe internet.
    fn open_in_browser(&self, spot: &Spot, message: &Message) {
        let store = self.store.borrow();
        let html = or_default(store.content(message.id)).and_then(|c| c.html);
        let images = or_default(store.inline_images(message.id));
        drop(store);
        let Some(html) = html else { return };
        rich_view::open_in_browser(&self.front(spot), html, row::subject_or_placeholder(&message.header.subject), images);
    }
}

fn set_busy(reader: &Reader, then: &Then, busy: bool) {
    match then {
        Then::Open(part) => reader.attachments().set_busy(Some(*part), busy),
        Then::Save(part) => reader.attachments().set_busy(*part, busy),
        Then::Show => reader.attachments().set_busy(None, busy),
        Then::Attach(_) | Then::SaveMessage | Then::ShowSource => {}
    }
}
