//! Scrierea: mesaj nou, răspuns, redirecționare, ciorne, și legătura cu fereastra de scriere.

use std::rc::Rc;

use adw::prelude::*;

use super::composer::{self, Composer};
use super::opened::{Spot, Then};
use super::sending::Waiting;
use super::window::{Bridge, Window, or_default};
use super::{date, reader, row, signature};
use crate::compose::Person;
use crate::engine;
use crate::model::{Account, Content, Draft, Message, Part};
use crate::{rich, text};

/// De la cât o imagine din text e mai degrabă o poză decât o siglă.
const PICTURE_BYTES: u64 = 40_000;

/// Ce s-a citit pe ecran: varianta text a unui mesaj HTML poate spune altceva.
fn shown_text(content: &Content) -> String {
    let html = content.html.as_deref().map(rich::plain);
    html.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| content.text.clone())
}

fn from_link(uri: &str, account: i64) -> Draft {
    let mut m = text::mailto(uri).unwrap_or_default();
    // Numele vine din link, deci poate minți; adresa e cea la care ajunge mesajul.
    m.to.iter_mut().chain(&mut m.cc).chain(&mut m.bcc).for_each(|p| p.name.clear());
    Draft {
        account_id: account,
        to: m.to,
        cc: m.cc,
        bcc: m.bcc,
        subject: m.subject,
        body: text::displayable(&m.body),
        ..Default::default()
    }
}

impl Window {
    /// Un mesaj nou, cu semnătura contului din care pleacă.
    fn compose_signed(self: &Rc<Self>, mut draft: Draft) -> Rc<Composer> {
        let signature = self.accounts.borrow().iter().find(|a| a.id == draft.account_id).map(|a| a.signature.clone());
        draft.body = signature::add(&draft.body, &signature.unwrap_or_default());
        self.compose(draft)
    }

    pub(super) fn compose(self: &Rc<Self>, draft: Draft) -> Rc<Composer> {
        self.stay();
        let accounts = self.accounts.borrow().clone();
        let composer = Composer::new(&self.app, Rc::new(Bridge(Rc::downgrade(self))), accounts, draft);
        self.composers.borrow_mut().push(composer.clone());
        composer.present();
        composer
    }

    /// Contul din care se scrie: cel ales în bara laterală, altfel primul.
    pub(super) fn sender(&self) -> Option<Account> {
        let accounts = self.accounts.borrow();
        let chosen = self.view_account().and_then(|id| accounts.iter().find(|a| a.id == id));
        chosen.or(accounts.first()).cloned()
    }

    pub fn compose_new(self: &Rc<Self>) {
        self.compose_mailto("mailto:");
    }

    /// Un mesaj nou dintr-un link; fără cont, întâi se adaugă unul.
    pub fn compose_mailto(self: &Rc<Self>, uri: &str) {
        let Some(account) = self.sender() else {
            self.present();
            self.show_setup().show_welcome();
            return;
        };
        self.compose_signed(from_link(uri, account.id));
    }

    /// Mesajul de dezabonare: îl citește un program, deci pleacă exact cum l-a cerut lista.
    pub(super) fn compose_request(self: &Rc<Self>, uri: &str, account: i64) {
        self.compose(from_link(uri, account));
    }

    pub(super) fn open_draft(self: &Rc<Self>, id: i64) {
        let open = self.composers.borrow().iter().find(|c| c.id() == Some(id)).cloned();
        if let Some(open) = open {
            // Cine deschide un mesaj care încă nu a plecat vrea să îl schimbe.
            let what = Waiting::Composer(open.clone());
            return if self.is_held(&what) { self.take_back(&what) } else { open.window.present() };
        }
        // La fel și răspunsul la o invitație: de aici îl duce mai departe fereastra de scriere.
        if self.answering.borrow().contains_key(&id) {
            if !self.release(&Waiting::Answer(id)) {
                return self.toast(tr!("Mesajul tocmai se trimite."));
            }
            self.answering.borrow_mut().remove(&id);
            self.refresh_invites();
        }
        let draft = or_default(self.store.borrow().draft(id));
        match draft {
            Some(draft) => {
                self.compose(draft);
            }
            None => self.schedule_reload(),
        }
    }

    pub(super) fn reply(self: &Rc<Self>, message: &Message, all: bool) {
        let h = &message.header;
        let accounts = self.accounts.borrow();
        let own = |email: &str| accounts.iter().any(|a| text::same_mailbox(&a.settings.email, email));
        let thread = or_default(self.store.borrow().thread(message.id));
        let others: Vec<Person> = text::parse_people(&h.recipients).into_iter().filter(|p| !own(&p.email)).collect();
        let mut author = text::parse_people(&thread.reply_to);
        for person in author.iter_mut().filter(|p| !p.email.eq_ignore_ascii_case(&h.from_addr)) {
            person.name.clear(); // altă adresă decât a expeditorului: se vede ea, nu numele ales de el
        }
        if author.is_empty() {
            author.push(Person { name: h.from_name.clone(), email: h.from_addr.clone() });
        }
        // Răspunsul la un mesaj trimis chiar de noi merge la cei cărora le-am scris.
        let to = if author.iter().all(|p| own(&p.email)) && !others.is_empty() { others.clone() } else { author };
        let known = |p: &Person| to.iter().any(|t| text::same_mailbox(&t.email, &p.email));
        let cc = if all { others.into_iter().filter(|p| !known(p)).collect() } else { Vec::new() };
        drop(accounts);
        // Fără text descărcat se poate răspunde, dar nu e nimic de citat.
        let content = or_default(self.store.borrow().content(message.id));
        let body = content.map(|c| shown_text(&c)).filter(|b| !b.trim().is_empty());
        let quote = body.map_or(String::new(), |body| {
            let body = text::displayable(&body);
            let lines = body.lines().map(|l| if l.starts_with('>') { format!(">{l}\n") } else { format!("> {l}\n") });
            let head = trf!("Pe {date}, {name} a scris:", date = date::medium(h.date), name = row::sender_name(message));
            format!("\n\n{head}\n{}", lines.collect::<String>())
        });
        self.compose_signed(Draft {
            account_id: message.account_id,
            cc,
            subject: text::with_prefix("Re:", &h.subject),
            body: quote,
            in_reply_to: thread.message_id,
            references: thread.references,
            answers: Some(message.id),
            to,
            ..Default::default()
        });
    }

    /// Conținutul descărcat; fără el, spune ce e de făcut.
    pub(super) fn ready_content(&self, message: &Message) -> Option<Content> {
        let content = or_default(self.store.borrow().content(message.id));
        if content.is_none() {
            self.toast(tr!("Mesajul nu e descărcat încă. Încearcă după ce apare textul."));
            if self.reader.failed() && self.opened.get() == Some(message.id) {
                self.show_body(&Spot::Main, message);
            }
        }
        content
    }

    pub(super) fn forward(self: &Rc<Self>, message: &Message) {
        let h = &message.header;
        let Some(content) = self.ready_content(message) else { return };
        let body = text::displayable(&shown_text(&content));
        let head = [
            signature::forwarded().to_owned(),
            trf!("De la: {who}", who = format!("{} <{}>", row::sender_name(message), h.from_addr)),
            trf!("Data: {date}", date = date::long(h.date)),
            trf!("Subiect: {subject}", subject = h.subject),
            text::addressed(&reader::all_recipients(&h.recipients)),
        ];
        let composer = self.compose_signed(Draft {
            account_id: message.account_id,
            subject: text::with_prefix("Fwd:", &h.subject),
            body: format!("\n\n{}\n\n{body}", head.join("\n")),
            ..Default::default()
        });
        self.bring_files(message, &content, composer);
    }

    /// Ciornele de pe server nu se pot schimba, deci scrierea continuă într-una locală.
    pub(super) fn continue_draft(self: &Rc<Self>, message: &Message) {
        let Some(content) = self.ready_content(message) else { return };
        let thread = or_default(self.store.borrow().thread(message.id));
        let composer = self.compose(Draft {
            account_id: message.account_id,
            to: text::parse_people(&message.header.recipients),
            subject: message.header.subject.clone(),
            body: text::displayable(&content.text),
            references: thread.references,
            ..Default::default()
        });
        self.bring_files(message, &content, composer);
    }

    /// Aduce atașamentele originale în fereastra de scriere.
    pub(super) fn bring_files(self: &Rc<Self>, message: &Message, content: &Content, composer: Rc<Composer>) {
        // Mesajul pleacă numai ca text, deci pozele din el merg ca atașamente. Cele mici sunt sigle și linii.
        let picture = |p: &Part| p.inline && p.size >= PICTURE_BYTES;
        let parts = if content.parts.iter().any(picture) && !content.partial {
            content.parts.iter().filter(|p| !p.inline || picture(p)).map(|p| p.index).collect()
        } else {
            Vec::new()
        };
        // Un text salvat de o versiune veche nu are lista atașamentelor, doar semnul din antet.
        if !parts.is_empty() || message.header.has_attachments || content.partial || content.parts.iter().any(|p| !p.inline) {
            composer.expect_files();
            self.fetch(&Spot::Main, message.id, parts, Then::Attach(composer));
        }
    }
}

impl composer::Host for Bridge {
    fn save(&self, draft: &Draft) -> Result<i64, String> {
        let window = self.0.upgrade().ok_or("aplicația se închide")?;
        let id = window.store.borrow_mut().save_draft(draft, engine::now()).map_err(|e| e.to_string())?;
        window.schedule_reload();
        Ok(id)
    }

    fn delete(&self, id: i64) {
        if let Some(window) = self.0.upgrade() {
            if let Err(e) = window.store.borrow().delete_draft(id) {
                eprintln!("ștergerea ciornei: {e}");
            }
            window.schedule_reload();
        }
    }

    fn send(&self, composer: &Rc<Composer>) {
        if let Some(window) = self.0.upgrade() {
            window.hold(Waiting::Composer(composer.clone()), &window.toasts);
        }
    }

    fn take_back(&self, composer: &Rc<Composer>) {
        if let Some(window) = self.0.upgrade() {
            window.take_back(&Waiting::Composer(composer.clone()));
        }
    }

    fn senders(&self, text: &str) -> Vec<(String, String)> {
        self.0.upgrade().map(|w| or_default(w.store.borrow().senders(text, 5))).unwrap_or_default()
    }

    fn closed(&self, composer: &Rc<Composer>) {
        if let Some(window) = self.0.upgrade() {
            window.composers.borrow_mut().retain(|c| !Rc::ptr_eq(c, composer));
            window.quit_if_unseen(Some(composer.window.upcast_ref()));
        }
    }

    fn kept_open(&self) {
        if let Some(window) = self.0.upgrade()
            && window.quitting.get()
        {
            window.present();
        }
    }
}
