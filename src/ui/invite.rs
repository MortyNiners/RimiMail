//! Invitația din mesaj: cardul cu evenimentul, răspunsul dintr-un clic și deschiderea în calendar.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::opened::Spot;
use super::reader::{self, Ask};
use super::sending::Waiting;
use super::window::{Window, or_default};
use super::{attachments, date, widgets};
use crate::compose::{self, Person};
use crate::engine::{self, SendFailure};
use crate::imap;
use crate::invite::{self, Answer, Attendee, End, Every, Invite, Method, Moment, Repeat};
use crate::model::{Account, Content, Draft, Message, Part, Role};
use crate::text;

fn answer_name(answer: Answer) -> &'static str {
    match answer {
        // traducere: butoanele cu care se răspunde la o invitație
        Answer::Yes => tr!("Particip"),
        Answer::Maybe => tr!("Poate"),
        Answer::No => tr!("Nu particip"),
    }
}

// --- cardul ---

pub struct InviteCard {
    pub widget: gtk::Box,
    title: gtk::Label,
    lines: gtk::Box,
    note: gtk::Label,
    /// Butoanele din `Answer::ALL`, fiecare cu bifa lui.
    answers: Vec<(Answer, gtk::Button, gtk::Image)>,
    open: gtk::Button,
    actions: adw::WrapBox,
}

impl InviteCard {
    pub fn new(ask: impl Fn(Ask) + Clone + 'static) -> Self {
        let title = widgets::paragraph("", &["t-sender"]);
        let lines = widgets::column(2);
        let note = widgets::paragraph("", &["t-ui"]);
        note.set_margin_top(6);
        let actions = adw::WrapBox::builder().child_spacing(8).line_spacing(8).margin_top(10).build();
        let answers = Answer::ALL.map(|answer| {
            let button = widgets::button(answer_name(answer), None, "");
            let tick = widgets::icon("check", 16);
            if let Some(content) = button.child().and_downcast::<gtk::Box>() {
                content.prepend(&tick);
            }
            let ask = ask.clone();
            button.connect_clicked(move |_| ask(Ask::Answer(answer)));
            actions.append(&button);
            (answer, button, tick)
        });
        let open = widgets::button(tr!("Deschide în calendar"), Some("external-link"), "ghost");
        open.connect_clicked(move |_| ask(Ask::OpenInvite));
        actions.append(&open);
        let words = widgets::column(0);
        words.set_hexpand(true);
        for part in [title.upcast_ref::<gtk::Widget>(), lines.upcast_ref(), note.upcast_ref(), actions.upcast_ref()] {
            words.append(part);
        }
        let icon = widgets::icon("calendar", 16);
        icon.set_valign(gtk::Align::Start);
        icon.set_margin_top(2);
        let widget = gtk::Box::builder()
            .spacing(12)
            .css_classes(["panel", "details"])
            .accessible_role(gtk::AccessibleRole::Group)
            .visible(false)
            .build();
        widget.update_property(&[gtk::accessible::Property::Label(tr!("Invitație"))]);
        widget.append(&icon);
        widget.append(&words);
        Self { widget, title, lines, note, answers: answers.into(), open, actions }
    }

    pub fn hide(&self) {
        self.widget.set_visible(false);
    }

    pub fn show(&self, state: &State) {
        self.title.set_text(&state.title);
        widgets::remove_children(&self.lines);
        for line in &state.lines {
            self.lines.append(&widgets::paragraph(line, &["t-snippet"]));
        }
        self.note.set_text(&state.note);
        self.note.set_visible(!state.note.is_empty());
        for (answer, button, tick) in &self.answers {
            let chosen = state.chosen == Some(*answer);
            tick.set_visible(chosen);
            button.update_property(&[gtk::accessible::Property::Description(if chosen { tr!("Ales acum") } else { "" })]);
            button.set_visible(state.can_answer);
            button.set_sensitive(!state.sending);
        }
        self.open.set_visible(state.can_open);
        self.actions.set_visible(state.can_answer || state.can_open);
        self.widget.set_visible(true);
    }
}

// --- ce spune ---

/// Ce se știe despre mesaj în afară de invitația din el.
struct Around<'a> {
    own: &'a str,
    sender: &'a str,
    role: Role,
    /// SEQUENCE la care s-a răspuns ultima dată și răspunsul.
    answered: Option<(i64, Answer)>,
    /// Răspunsul care tocmai pleacă.
    sending: Option<Answer>,
    now: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct State {
    title: String,
    lines: Vec<String>,
    note: String,
    can_answer: bool,
    chosen: Option<Answer>,
    sending: bool,
    can_open: bool,
}

/// Un nume care pretinde că e altă adresă nu se arată.
fn shown_name(who: &Attendee) -> &str {
    if who.name.is_empty() || reader::false_address(&who.name, &who.email) { &who.email } else { &who.name }
}

fn state(invite: &Invite, around: &Around) -> State {
    let organizer = &invite.organizer;
    let own_event = text::same_mailbox(&organizer.email, around.own);
    let mut lines = vec![when(&invite.start, invite.end.as_ref())];
    lines.extend(invite.repeat.as_ref().map(repeats));
    if invite.varies {
        lines.push(tr!("Unele date diferă.").to_owned());
    }
    if invite.more {
        lines.push(tr!("Fișierul are și alte evenimente.").to_owned());
    }
    lines.extend(Some(invite.place.clone()).filter(|place| !place.is_empty()));
    if !own_event && !organizer.email.is_empty() {
        lines.push(trf!("Organizator: {name}", name = shown_name(organizer)));
    }
    let title = if invite.title.is_empty() { tr!("Eveniment fără titlu").to_owned() } else { invite.title.clone() };
    let mut state = State { title, lines, can_open: true, ..Default::default() };
    // O anulare sau un răspuns pot fi scrise de oricine, în numele altcuiva.
    let claimed = match invite.method {
        Method::Reply => invite.people.first(),
        _ if invite.cancelled => Some(organizer),
        _ => None,
    };
    if let Some(who) = claimed.filter(|who| !who.email.is_empty() && !text::same_mailbox(&who.email, around.sender)) {
        let sender = if around.sender.is_empty() { tr!("Expeditor necunoscut") } else { around.sender };
        state.lines.push(trf!("Mesajul vine de la {sender}, nu de la {address}", sender = sender, address = who.email));
    }
    if invite.cancelled {
        return State { note: tr!("Eveniment anulat").to_owned(), can_open: false, ..state };
    }
    match invite.method {
        Method::Reply => {
            state.can_open = false;
            if let Some((who, status)) = invite.people.first().and_then(|p| Some((shown_name(p), p.status?))) {
                state.note = attends(who, status);
            }
            return state;
        }
        Method::Other | Method::Cancel => return state,
        Method::Request => {}
    }
    // Din Spam, un răspuns ar confirma expeditorului că adresa e citită.
    if own_event || matches!(around.role, Role::Sent | Role::Drafts | Role::Junk) {
        return state;
    }
    let before = match around.answered {
        Some((sequence, _)) if sequence > invite.sequence => {
            state.note = tr!("Există o invitație mai nouă").to_owned();
            return state;
        }
        Some((sequence, answer)) => Some((sequence == invite.sequence, answer)),
        None => None,
    };
    if invite.attendee(around.own).is_none() {
        state.note = tr!("Adresa contului nu e printre invitați").to_owned();
    } else if invite.is_over(around.now) {
        state.note = tr!("A trecut").to_owned();
    } else if invite.uid.is_empty() || compose::valid_address(&organizer.email).is_none() {
        state.note = tr!("La invitația aceasta nu se poate răspunde de aici").to_owned();
    } else {
        state.can_answer = true;
        if !text::same_mailbox(&organizer.email, around.sender) {
            state.lines.push(trf!("Răspunsul merge la {address}", address = organizer.email));
        }
        state.sending = around.sending.is_some();
        (state.note, state.chosen) = match (around.sending, before) {
            (Some(answer), _) => (tr!("Răspunsul se trimite…").to_owned(), Some(answer)),
            (None, Some((true, answer))) => (trf!("Ai răspuns: {answer}", answer = answer_name(answer)), Some(answer)),
            (None, Some((false, _))) => (tr!("S-a schimbat de când ai răspuns").to_owned(), None),
            (None, None) => (String::new(), None),
        };
    }
    state
}

fn attends(who: &str, answer: Answer) -> String {
    match answer {
        Answer::Yes => trf!("{name} participă", name = who),
        Answer::Maybe => trf!("Poate că {name} participă", name = who),
        Answer::No => trf!("{name} nu participă", name = who),
    }
}

/// Ora din calculator și dacă se arată; cea dintr-un fus necunoscut rămâne cum a fost scrisă.
fn clock(moment: &Moment) -> Option<(glib::DateTime, bool)> {
    match moment {
        Moment::At(time) => Some((glib::DateTime::from_unix_local(*time).ok()?, true)),
        Moment::Day(day) => Some((glib::DateTime::from_unix_utc(*day).ok()?, false)),
        Moment::Unplaced(time, _) => Some((glib::DateTime::from_unix_utc(*time).ok()?, true)),
    }
}

fn when(start: &Moment, end: Option<&Moment>) -> String {
    let Some((from, hours)) = clock(start) else { return String::new() };
    // Două fusuri diferite nu se pun într-un singur interval.
    let same = |end: &&Moment| match (start, end) {
        (Moment::Unplaced(_, a), Moment::Unplaced(_, b)) => a == b,
        (a, b) => std::mem::discriminant(a) == std::mem::discriminant(*b),
    };
    let to = end.filter(same).and_then(clock).map(|(to, _)| to);
    let span = date::span(&from, to.as_ref(), hours);
    match start {
        // traducere: ora și fusul orar
        Moment::Unplaced(_, zone) => trf!("{when} ({zone})", when = span, zone = zone),
        _ => span,
    }
}

/// Când începe, pentru organizator: el poate fi în alt fus, deci ora își spune fusul.
fn when_abroad(start: &Moment) -> String {
    let zone = clock(start).filter(|_| matches!(start, Moment::At(_))).and_then(|(from, _)| from.format("UTC%:z").ok());
    let when = when(start, None);
    zone.map_or_else(|| when.clone(), |zone| trf!("{when} ({zone})", when = when, zone = zone))
}

fn repeats(repeat: &Repeat) -> String {
    let n = repeat.interval as usize;
    let every = match repeat.every {
        // Texte separate: unele limbi au aceeași formă și pentru 1 și pentru 21 sau pentru orice număr.
        Every::Day if n == 1 => tr!("În fiecare zi").to_owned(),
        Every::Week if n == 1 => tr!("În fiecare săptămână").to_owned(),
        Every::Month if n == 1 => tr!("În fiecare lună").to_owned(),
        Every::Year if n == 1 => tr!("În fiecare an").to_owned(),
        Every::Day => trn!(n, "La fiecare {n} zi", "La fiecare {n} zile", "La fiecare {n} de zile"),
        Every::Week => trn!(n, "La fiecare {n} săptămână", "La fiecare {n} săptămâni", "La fiecare {n} de săptămâni"),
        Every::Month => trn!(n, "La fiecare {n} lună", "La fiecare {n} luni", "La fiecare {n} de luni"),
        Every::Year => trn!(n, "La fiecare {n} an", "La fiecare {n} ani", "La fiecare {n} de ani"),
        Every::Other => tr!("Se repetă").to_owned(),
    };
    let days: Vec<&str> = repeat.days.iter().map(|day| date::weekday_name(*day)).collect();
    let every = match days.split_last() {
        None => every,
        Some((last, [])) => trf!("{first}, {second}", first = every, second = last),
        Some((last, before)) => {
            let days = trf!("{first} și {last}", first = before.join(", "), last = last);
            trf!("{first}, {second}", first = every, second = days)
        }
    };
    match &repeat.end {
        End::Never => every,
        End::Until(last) => match clock(last) {
            Some((last, _)) => trf!("{every}, până pe {date}", every = every, date = date::day_month_year(&last)),
            None => every,
        },
        End::Times(times) => trn!(*times as usize, "{every}, o singură dată", "{every}, de {n} ori", "{every}, de {n} de ori", every = every),
    }
}

/// Fișierele de calendar care spun același lucru cu cardul nu mai apar și ca atașamente. Mai multe
/// evenimente rămân, în același fișier sau în mai multe trimise fără invitație: pe card e doar unul.
pub fn covers(content: &Content) -> impl Fn(&Part) -> bool {
    let calendar = |p: &Part| imap::is_calendar(&p.mime, &p.name);
    let single = || content.parts.iter().filter(|p| calendar(p)).count() == 1;
    let covers = content.invite.as_deref().and_then(invite::parse).is_some_and(|i| !i.more && (i.method != Method::Other || single()));
    move |p| covers && calendar(p)
}

// --- mesajul care pleacă ---

fn subject(title: &str, answer: Answer) -> String {
    match answer {
        // traducere: subiectul răspunsului la o invitație
        Answer::Yes => trf!("Particip: {title}", title = title),
        Answer::Maybe => trf!("Poate particip: {title}", title = title),
        Answer::No => trf!("Nu particip: {title}", title = title),
    }
}

fn body(name: &str, title: &str, when: &str, answer: Answer) -> String {
    match answer {
        Answer::Yes => trf!("{name} participă la „{title}”, {when}.", name = name, title = title, when = when),
        Answer::Maybe => trf!("Poate că {name} participă la „{title}”, {when}.", name = name, title = title, when = when),
        Answer::No => trf!("{name} nu participă la „{title}”, {when}.", name = name, title = title, when = when),
    }
}

/// Ciorna cu răspunsul, fără locul ei în conversație.
fn reply(ics: &str, account: &Account, answer: Answer, now: i64) -> Option<Draft> {
    let (invite, own) = (invite::parse(ics)?, &account.settings);
    let calendar = invite::reply(ics, &own.email, &own.full_name, answer, now)?;
    let name = if own.full_name.trim().is_empty() { &own.email } else { &own.full_name };
    let title = if invite.title.is_empty() { tr!("Eveniment fără titlu") } else { &invite.title };
    Some(Draft {
        account_id: account.id,
        to: vec![Person { name: shown_name(&invite.organizer).to_owned(), email: invite.organizer.email.clone() }],
        subject: subject(title, answer),
        body: body(name, title, &when_abroad(&invite.start), answer),
        calendar,
        ..Default::default()
    })
}

impl Window {
    /// Răspunsul la acest mesaj care încă nu a ajuns.
    fn answer_on_its_way(&self, message: i64) -> Option<Answer> {
        self.answering.borrow().values().find(|(of, _)| *of == message).map(|(_, answer)| *answer)
    }

    fn invite_state(&self, message: &Message, ics: &str) -> Option<State> {
        let invite = invite::parse(ics)?;
        let accounts = self.accounts.borrow();
        let account = accounts.iter().find(|a| a.id == message.account_id)?;
        let around = Around {
            own: &account.settings.email,
            sender: &message.header.from_addr,
            role: message.role,
            answered: or_default(self.store.borrow().reply_to(message.account_id, &invite.uid, &invite.instance)),
            sending: self.answer_on_its_way(message.id),
            now: engine::now(),
        };
        Some(state(&invite, &around))
    }

    pub(super) fn show_invite(&self, spot: &Spot, message: &Message, content: &Content) {
        let card = &self.reader(spot).invite;
        match content.invite.as_deref().and_then(|ics| self.invite_state(message, ics)) {
            Some(state) => card.show(&state),
            None => card.hide(),
        }
    }

    /// Un răspuns a pornit, s-a oprit sau a ajuns: cardurile deschise spun ce e acum, chiar dacă fereastra
    /// e ascunsă.
    pub(super) fn refresh_invites(&self) {
        let own = self.own.borrow().iter().cloned().map(Spot::Own).collect::<Vec<_>>();
        for spot in std::iter::once(Spot::Main).chain(own) {
            let Some(message) = self.message_in(&spot).filter(|_| self.reader(&spot).invite.widget.get_visible()) else { continue };
            if let Some(content) = or_default(self.store.borrow().content(message.id)) {
                self.show_invite(&spot, &message, &content);
            }
        }
    }

    fn invite_text(&self, message: &Message) -> Option<String> {
        or_default(self.store.borrow().content(message.id)).and_then(|c| c.invite)
    }

    /// Pleacă doar după un clic, ca orice mesaj: întâi ciornă, apoi așteaptă cât spune setarea.
    pub(super) fn answer_invite(self: &Rc<Self>, spot: &Spot, message: &Message, answer: Answer) {
        let Some(ics) = self.invite_text(message) else { return };
        if !self.invite_state(message, &ics).is_some_and(|s| s.can_answer && !s.sending) {
            return self.refresh_invites();
        }
        let account = self.accounts.borrow().iter().find(|a| a.id == message.account_id).cloned();
        let Some(draft) = account.and_then(|a| reply(&ics, &a, answer, engine::now())) else {
            return self.toast(tr!("La invitația aceasta nu se poate răspunde de aici"));
        };
        let thread = or_default(self.store.borrow().thread(message.id));
        let draft = Draft { in_reply_to: thread.message_id, references: thread.references, answers: Some(message.id), ..draft };
        let saved = self.store.borrow_mut().save_draft(&draft, engine::now());
        match saved {
            Ok(id) => {
                self.answering.borrow_mut().insert(id, (message.id, answer));
                self.refresh_invites();
                self.schedule_reload();
                let toasts = match spot {
                    Spot::Main => &self.toasts,
                    Spot::Own(own) => &own.toasts,
                };
                self.hold(Waiting::Answer(id), toasts);
            }
            Err(e) => self.toast(&trf!("Răspunsul nu s-a putut salva: {error}", error = e)),
        }
    }

    /// Răspunsul nu mai pleacă, deci nici ciorna lui nu mai are rost.
    pub(super) fn forget_answer(self: &Rc<Self>, draft: i64) {
        self.answering.borrow_mut().remove(&draft);
        if let Err(e) = self.store.borrow().delete_draft(draft) {
            eprintln!("ștergerea răspunsului: {e}");
        }
        self.refresh_invites();
        self.schedule_reload();
    }

    /// Motorul a terminat cu un mesaj. Întoarce false dacă nu era un răspuns la o invitație.
    pub(super) fn answer_sent(self: &Rc<Self>, draft: i64, result: &Result<(), SendFailure>) -> bool {
        if self.answering.borrow_mut().remove(&draft).is_none() {
            return false;
        }
        match result {
            Ok(()) => self.toast(tr!("Răspuns trimis")),
            Err(failure) => {
                // Ascunsă sau pe cale să se oprească, fereastra nu ar spune că nu a plecat.
                if self.quitting.get() || !self.window.is_visible() {
                    self.present();
                }
                self.toast(&trf!("Răspunsul a rămas în Ciorne. {reason}", reason = failure.text));
            }
        }
        self.refresh_invites();
        self.schedule_reload();
        self.finish_quit();
        true
    }

    pub(super) fn open_invite(&self, spot: &Spot, message: &Message) {
        let Some(ics) = self.invite_text(message) else { return };
        let parent = self.front(spot);
        glib::spawn_future_local(async move {
            let written = gio::spawn_blocking(move || imap::save_calendar(&ics, &glib::user_cache_dir().join("rimimail/attachments")));
            match written.await {
                Ok(Ok(path)) => attachments::open_calendar(&parent, path),
                Ok(Err(e)) => attachments::tell(&parent, tr!("Invitația nu s-a putut pregăti"), &e.to_string()),
                Err(_) => attachments::tell(&parent, tr!("Invitația nu s-a putut pregăti"), tr!("Mesajul nu poate fi citit.")),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invite::tests::{GOOGLE, event};

    const NOW: i64 = 1_766_000_000;

    fn around<'a>() -> Around<'a> {
        Around { own: "eu@example.com", sender: "ana@firma.example", role: Role::Inbox, answered: None, sending: None, now: NOW }
    }

    fn of(ics: &str, around: Around) -> State {
        state(&invite::parse(ics).unwrap(), &around)
    }

    #[test]
    fn every_case_has_its_words_and_buttons() {
        let past = GOOGLE.replace("RRULE:FREQ=WEEKLY;BYDAY=TH\r\n", "").replace(":20261217", ":20251217").replace("T140000", "T100000").replace("T150000", "T110000");
        let reply = |answer| invite::reply(GOOGLE, "eu@example.com", "Radu", answer, NOW).unwrap();
        let method = |to: &str| GOOGLE.replace("METHOD:REQUEST", &format!("METHOD:{to}"));
        let (yes, no) = (Some(Answer::Yes), Some(Answer::No));
        // Textul, răspunsurile, cel ales, trimiterea, deschiderea.
        for (ics, around, note, wanted) in [
            (GOOGLE.to_owned(), around(), "", (true, None, false, true)),
            (GOOGLE.to_owned(), Around { answered: Some((1, Answer::No)), ..around() }, "Ai răspuns: Nu particip", (true, no, false, true)),
            (GOOGLE.to_owned(), Around { answered: Some((0, Answer::Yes)), ..around() }, "S-a schimbat de când ai răspuns", (true, None, false, true)),
            (GOOGLE.to_owned(), Around { answered: Some((2, Answer::Yes)), ..around() }, "Există o invitație mai nouă", (false, None, false, true)),
            (GOOGLE.to_owned(), Around { answered: Some((1, Answer::No)), sending: yes, ..around() }, "Răspunsul se trimite…", (true, yes, true, true)),
            (GOOGLE.to_owned(), Around { own: "alt@example.com", ..around() }, "Adresa contului nu e printre invitați", (false, None, false, true)),
            (GOOGLE.to_owned(), Around { own: "ana@firma.example", ..around() }, "", (false, None, false, true)),
            (GOOGLE.to_owned(), Around { role: Role::Junk, ..around() }, "", (false, None, false, true)),
            (GOOGLE.to_owned(), Around { role: Role::Sent, ..around() }, "", (false, None, false, true)),
            (past, around(), "A trecut", (false, None, false, true)),
            (GOOGLE.replace("mailto:ana@firma.example", "mailto:ana@firma"), Around { sender: "ana@firma", ..around() }, "", (true, None, false, true)),
            (GOOGLE.replace("ORGANIZER;CN=Ana Pop:mailto:ana@firma.example", "ORGANIZER;CN=Ana Pop:mailto:ana pop@x"), around(), "La invitația aceasta nu se poate răspunde de aici", (false, None, false, true)),
            (method("CANCEL"), around(), "Eveniment anulat", (false, None, false, false)),
            (method("PUBLISH"), around(), "", (false, None, false, true)),
            (reply(Answer::Yes), Around { own: "ana@firma.example", ..around() }, "Radu participă", (false, None, false, false)),
            (reply(Answer::Maybe), Around { own: "ana@firma.example", ..around() }, "Poate că Radu participă", (false, None, false, false)),
            (reply(Answer::No), Around { own: "ana@firma.example", ..around() }, "Radu nu participă", (false, None, false, false)),
        ] {
            let s = of(&ics, around);
            assert_eq!((s.note.as_str(), (s.can_answer, s.chosen, s.sending, s.can_open)), (note, wanted), "{ics}");
        }
    }

    #[test]
    fn what_the_card_says() {
        let s = of(GOOGLE, around());
        assert_eq!(s.title, "Ședință de proiect");
        assert_eq!(s.lines[1..], ["În fiecare săptămână, joi", "Sala 2, etajul 1", "Organizator: Ana Pop"]);
        // Expeditorul nu e cel care primește răspunsul.
        let s = of(GOOGLE, Around { sender: "calendar@altul.example", ..around() });
        assert_eq!(s.lines.last().unwrap(), "Răspunsul merge la ana@firma.example");
        // Un nume care pretinde altă adresă nu se arată.
        let s = of(&GOOGLE.replace("CN=Ana Pop:", "CN=sef@firma.example:"), around());
        assert_eq!(s.lines.last().unwrap(), "Organizator: ana@firma.example");
        // O anulare sau un răspuns venite de la altcineva spun de la cine.
        let stranger = || Around { sender: "hot@rau.example", ..around() };
        let cancel = GOOGLE.replace("METHOD:REQUEST", "METHOD:CANCEL");
        let warning = "Mesajul vine de la hot@rau.example, nu de la ana@firma.example";
        assert_eq!(of(&cancel, stranger()).lines.last().unwrap(), warning);
        assert_eq!(of(&cancel, around()).lines.last().unwrap(), "Organizator: Ana Pop");
        assert_eq!(of(&cancel, Around { sender: "", ..around() }).lines.last().unwrap(), "Mesajul vine de la Expeditor necunoscut, nu de la ana@firma.example");
        let answer = invite::reply(GOOGLE, "eu@example.com", "Directorul", Answer::Yes, NOW).unwrap();
        assert_eq!(of(&answer, stranger()).lines.last().unwrap(), "Mesajul vine de la hot@rau.example, nu de la eu@example.com");
        assert_eq!(of(&answer, Around { sender: "eu@example.com", ..around() }).lines.last().unwrap(), "Organizator: Ana Pop");
        // Adresele din iCloud sunt lungi.
        let long = GOOGLE.replace("mailto:ana@firma.example\r\nUID", &format!("mailto:2_{}@imip.me.com\r\nUID", "GE2DKNBW".repeat(9)));
        assert!(of(&long, around()).can_answer);
        let s = of(&event("REQUEST", "DTSTART;TZID=Undeva:20261217T140000\r\nDTEND;TZID=Undeva:20261217T150000\r\nEXDATE:20261224"), around());
        assert_eq!((s.title.as_str(), &s.lines[..]), ("Eveniment fără titlu", &["joi, 17 dec. 2026, 14:00–15:00 (Undeva)".to_owned(), "Unele date diferă.".into()][..]));
    }

    #[test]
    fn repetitions_in_words() {
        let r = |every, interval, days: &[i32], end| repeats(&Repeat { every, interval, days: days.into(), end });
        assert_eq!(r(Every::Day, 1, &[], End::Never), "În fiecare zi");
        assert_eq!(r(Every::Week, 1, &[1, 3], End::Never), "În fiecare săptămână, luni și miercuri");
        assert_eq!(r(Every::Week, 2, &[1, 2, 5], End::Times(10)), "La fiecare 2 săptămâni, luni, marți și vineri, de 10 ori");
        assert_eq!(r(Every::Month, 1, &[], End::Until(Moment::Day(1_804_032_000))), "În fiecare lună, până pe 3 mar. 2027");
        assert_eq!(r(Every::Year, 1, &[], End::Times(1)), "În fiecare an, o singură dată");
        assert_eq!(r(Every::Other, 3, &[], End::Times(20)), "Se repetă, de 20 de ori");
    }

    #[test]
    fn the_answer_as_a_mail() {
        let mut store = crate::store::Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let mut account = store.accounts().unwrap().remove(0);
        (account.settings.email, account.settings.full_name) = ("eu@example.com".into(), "Sanda Vieru".into());
        let ics = GOOGLE.replace(";TZID=Europe/Bucharest:20261217T1", ";VALUE=DATE:20261217\r\nX-A:");
        let draft = reply(&ics, &account, Answer::Maybe, NOW).unwrap();
        assert_eq!(draft.to, [Person { name: "Ana Pop".into(), email: "ana@firma.example".into() }]);
        assert_eq!(draft.subject, "Poate particip: Ședință de proiect");
        assert_eq!(draft.body, "Poate că Sanda Vieru participă la „Ședință de proiect”, joi, 17 dec. 2026.");
        assert_eq!(invite::answered(&draft.calendar).unwrap().3, Answer::Maybe);
        // Ora e cea de aici, deci spune și fusul.
        let draft = reply(GOOGLE, &account, Answer::Yes, NOW).unwrap();
        let start = glib::DateTime::from_utc(2026, 12, 17, 12, 0, 0.0).unwrap().to_local().unwrap();
        let zone = start.format("UTC%:z").unwrap();
        assert!(draft.body.ends_with(&format!("({zone}).")) && zone.len() == "UTC+02:00".len(), "{}", draft.body);
        account.settings.email = "strain@example.com".into();
        assert!(reply(&ics, &account, Answer::Yes, NOW).is_none());
    }

    #[test]
    fn the_file_shown_as_a_card_is_not_an_attachment_too() {
        let part = |name: &str, mime: &str| Part { name: name.into(), mime: mime.into(), ..Default::default() };
        let mut content = Content {
            parts: vec![part("atașament.ics", "text/calendar"), part("invite.ics", "application/ics"), part("plan.pdf", "application/pdf")],
            invite: Some(GOOGLE.into()),
            ..Default::default()
        };
        let hidden = |c: &Content| c.parts.iter().map(covers(c)).collect::<Vec<_>>();
        assert_eq!(hidden(&content), [true, true, false]);
        // Două evenimente diferite, trimise ca fișiere: cardul arată doar unul.
        content.invite = Some(GOOGLE.replace("METHOD:REQUEST", "METHOD:PUBLISH"));
        assert_eq!(hidden(&content), [false, false, false]);
        content.parts.remove(0);
        assert_eq!(hidden(&content), [true, false]);
        // Două zboruri în același fișier: al doilea se vede doar din el.
        let second = "BEGIN:VEVENT\r\nUID:intors@x\r\nDTSTART:20261224T140000Z\r\nEND:VEVENT\r\nEND:VCALENDAR";
        content.invite = content.invite.map(|ics| ics.replace("END:VCALENDAR", second));
        assert_eq!(hidden(&content), [false, false]);
        assert!(of(content.invite.as_deref().unwrap(), around()).lines.contains(&"Fișierul are și alte evenimente.".to_owned()));
        content.invite = None;
        assert_eq!(hidden(&content), [false, false]);
    }
}
