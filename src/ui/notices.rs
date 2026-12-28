//! Notificările: ce se anunță, cum, și când se retrage singură o notificare.

use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib, graphene, gsk, pango};

use super::sidebar::View;
use super::window::{Window, or_default};
use super::{copying, date, later, row};
use crate::model::{Account, Mark, Message, Place, Role};
use crate::settings::Reveal;
use crate::{codes, rich, system, text};

/// Peste atâtea pe ecran, contul primește un singur rezumat.
const MOST: usize = 3;
/// Mai multe mesaje deodată, dintre care unul mai vechi de atât: calculatorul a fost închis sau
/// fără internet, deci se spune doar câte sunt.
const LATE: i64 = 3 * 60 * 60;
/// Cât din text încape, desfăcută, într-o notificare.
const TEXT: usize = 160;
/// Cât după sosire mai are rost copierea unui cod de verificare; cele mai multe expiră mai repede.
const CODE: i64 = 30 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Told {
    message: i64,
    account: i64,
    /// Era citit deja când s-a anunțat (unul întors din amânare).
    read: bool,
    code: Code,
}

/// Codul de verificare al unui mesaj anunțat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Code {
    /// Nu are sau încă nu se știe.
    No,
    /// Se anunță singur, ca butonul să fie la îndemână.
    Own,
    /// Are, dar altele mai noi i-au luat locul: stă în rezumat.
    Left,
}

/// Ce e de făcut în notificările sistemului.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Withdraw(String),
    One(i64),
    /// Rezumatul unui cont, cu mesajele lui, cele mai noi primele.
    Many(Vec<i64>),
}

/// Notificările care încă se văd.
#[derive(Debug, Default)]
pub(super) struct Notices {
    single: Vec<Told>,
    /// După cont; `true` pentru cele întoarse din amânare.
    grouped: HashMap<(i64, bool), Vec<Told>>,
}

fn single_id(message: i64) -> String {
    format!("message-{message}")
}

fn group_id((account, back): (i64, bool)) -> String {
    format!("{}-{account}", if back { "back" } else { "account" })
}

impl Notices {
    /// `new`: mesajele unui cont, cele mai noi primele. `together`: nu se anunță pe rând.
    fn add(&mut self, group: (i64, bool), new: Vec<Told>, together: bool) -> Vec<Step> {
        let mut new = new;
        new.retain(|n| !self.ids().contains(&n.message));
        let one_by_one = |new: &[Told]| new.iter().rev().map(|n| Step::One(n.message)).collect::<Vec<_>>();
        // Doar ultimele coduri: cineva poate cere sute în numele utilizatorului.
        new.iter_mut().filter(|n| n.code == Code::Own).skip(MOST).for_each(|n| n.code = Code::Left);
        let together = together || new.iter().any(|n| n.code == Code::Left);
        let (codes, new): (Vec<Told>, Vec<Told>) = new.into_iter().partition(|n| n.code == Code::Own);
        let shown = self.single.iter().filter(|told| told.code != Code::Own).count();
        let mut steps = self.show_codes(codes);
        if new.is_empty() {
            return steps;
        }
        let grouped = self.grouped.get(&group).is_some_and(|told| !told.is_empty());
        if !grouped && !together && shown + new.len() <= MOST {
            // Ultima trimisă stă prima în listă.
            steps.extend(one_by_one(&new));
            self.single.extend(new);
            return steps;
        }
        // Rezumatul le cuprinde și pe cele ale contului arătate până acum pe rând.
        let (own, others) = self.single.drain(..).partition(|told| told.account == group.0 && !group.1 && told.code != Code::Own);
        self.single = others;
        let own: Vec<Told> = own;
        steps.splice(0..0, own.iter().map(|told| Step::Withdraw(single_id(told.message))));
        let all = self.grouped.entry(group).or_default();
        all.extend(new.into_iter().chain(own));
        // Numărul crește odată cu sosirea.
        all.sort_by_key(|told| std::cmp::Reverse(told.message));
        steps.push(Step::Many(all.iter().map(|told| told.message).collect()));
        steps
    }

    /// Anunță cel mult `MOST` coduri, cele mai noi primele: GNOME arată notificările pe rând, câteva
    /// secunde fiecare, iar după „trimite din nou” doar ultimul cod mai e bun. Cele vechi se retrag.
    fn show_codes(&mut self, codes: Vec<Told>) -> Vec<Step> {
        let mut old: Vec<i64> = self.single.iter().filter(|told| told.code == Code::Own).map(|told| told.message).collect();
        old.sort_unstable();
        old.truncate((old.len() + codes.len()).saturating_sub(MOST));
        self.single.retain(|told| !old.contains(&told.message));
        let steps = old.into_iter().map(|id| Step::Withdraw(single_id(id)));
        let steps = steps.chain(codes.iter().map(|told| Step::One(told.message))).collect();
        self.single.extend(codes);
        steps
    }

    /// Textul lor a venit după anunț, cu tot cu un cod. Întoarce cele de anunțat din nou, singure,
    /// chiar dacă erau într-un rezumat; el rămâne cum e, fiindcă refăcut ar suna încă o dată.
    fn found_codes(&mut self, ids: &[i64]) -> Vec<Step> {
        let mut late: Vec<i64> = self.single.iter().chain(self.grouped.values().flatten())
            .filter(|told| told.code == Code::No && ids.contains(&told.message)).map(|told| told.message).collect();
        late.sort_unstable_by_key(|id| std::cmp::Reverse(*id));
        let left = late.split_off(late.len().min(MOST));
        let all = self.single.iter_mut().chain(self.grouped.values_mut().flatten());
        all.filter(|told| left.contains(&told.message)).for_each(|told| told.code = Code::Left);
        let mut codes: Vec<Told> = self.single.extract_if(.., |told| late.contains(&told.message)).collect();
        let mut steps = Vec::new();
        self.grouped.retain(|group, all| {
            codes.extend(all.extract_if(.., |told| late.contains(&told.message)));
            !all.is_empty() || { steps.push(Step::Withdraw(group_id(*group))); false }
        });
        codes.iter_mut().for_each(|told| told.code = Code::Own);
        codes.sort_unstable_by_key(|told| std::cmp::Reverse(told.message));
        steps.extend(self.show_codes(codes));
        steps
    }

    fn ids(&self) -> Vec<i64> {
        self.single.iter().chain(self.grouped.values().flatten()).map(|told| told.message).collect()
    }

    /// `now`: mesajele care mai sunt la locul lor și dacă sunt citite. Întoarce notificările de
    /// retras; un rezumat pleacă abia când nu mai are niciun mesaj, fiindcă refăcut ar suna iar.
    fn settle(&mut self, now: &HashMap<i64, bool>) -> Vec<String> {
        let stays = |told: &Told| now.get(&told.message).is_some_and(|read| told.read || !read);
        let mut gone: Vec<String> = Vec::new();
        self.single.retain(|told| stays(told) || { gone.push(single_id(told.message)); false });
        self.grouped.retain(|group, told| {
            told.retain(stays);
            !told.is_empty() || { gone.push(group_id(*group)); false }
        });
        gone
    }

    /// Utilizatorul are lista în față: rezumatele, care spuneau doar că a venit ceva, și-au făcut
    /// treaba, iar ce vine de acum se anunță iar pe rând.
    fn end_summaries(&mut self) -> Vec<String> {
        self.grouped.drain().map(|(group, _)| group_id(group)).collect()
    }

    fn clear(&mut self) -> Vec<String> {
        self.settle(&HashMap::new())
    }
}

/// Textul unei notificări.
#[derive(Debug, PartialEq, Eq)]
struct Words {
    title: String,
    body: String,
}

/// GNOME pune toate rândurile într-unul singur, deci părțile se despart și fără rând nou.
fn joined<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// `account`: numele contului, când sunt mai multe.
fn words(message: &Message, account: Option<&str>, reveal: Reveal, back: bool) -> Words {
    let mark = if back { tr!("Întors din amânare") } else { "" };
    let title = joined([row::someone(message, 80).as_str(), account.unwrap_or_default()]);
    let body = match reveal {
        Reveal::All => {
            let subject = text::header_line(&row::subject_or_placeholder(&message.header.subject), 200);
            joined([mark, subject.as_str(), text::header_line(&message.preview, TEXT).as_str()])
        }
        _ if back => mark.to_owned(),
        _ => tr!("Mesaj nou").to_owned(),
    };
    Words { title, body }
}

fn summary(messages: &[Message], count: usize, account: Option<&str>, reveal: Reveal, back: bool) -> Words {
    let title = if back {
        trn!(count, "Un mesaj întors din amânare", "{n} mesaje întoarse din amânare", "{n} de mesaje întoarse din amânare")
    } else {
        trn!(count, "Un mesaj nou", "{n} mesaje noi", "{n} de mesaje noi")
    };
    let mut lines: Vec<String> = Vec::new();
    for message in messages {
        let name = row::someone(message, 40);
        let line = match reveal {
            Reveal::All => format!("{name}: {}", text::header_line(&row::subject_or_placeholder(&message.header.subject), 60)),
            Reveal::Sender => name,
            Reveal::Nothing => break,
        };
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    let more = lines.len() > MOST;
    lines.truncate(MOST);
    let mut body = lines.join(if reveal == Reveal::All { "; " } else { ", " });
    if more {
        body = trf!("{list} și altele", list = body);
    }
    Words { title: joined([title.as_str(), account.unwrap_or_default()]), body }
}

/// Cercul cu inițiale din antetul mesajului, ca imagine. Se desenează la mărimea lui pe un
/// ecran dublu, o dată pentru fiecare notificare.
fn face(widget: &impl IsA<gtk::Widget>, name: &str) -> Option<gio::Icon> {
    const SIZE: f32 = 96.0;
    // Aceleași culori ca `.avatar-N` din style.css.
    const COLORS: [&str; 4] = ["#2b6cc4", "#8449c2", "#a85a08", "#23784a"];
    let color = COLORS[row::avatar_color(name)];
    let layout = widget.create_pango_layout(Some(&text::initials(name)));
    let mut font = pango::FontDescription::from_string("Inter Semi-Bold");
    font.set_absolute_size(f64::from(SIZE * 0.36) * f64::from(pango::SCALE));
    layout.set_font_description(Some(&font));
    let area = graphene::Rect::new(0.0, 0.0, SIZE, SIZE);
    let snapshot = gtk::Snapshot::new();
    snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(area, SIZE / 2.0));
    snapshot.append_color(&gtk::gdk::RGBA::parse(color).ok()?, &area);
    snapshot.pop();
    let (_, ink) = layout.pixel_extents();
    let left = (SIZE - ink.width() as f32) / 2.0 - ink.x() as f32;
    let top = (SIZE - ink.height() as f32) / 2.0 - ink.y() as f32;
    snapshot.translate(&graphene::Point::new(left, top));
    snapshot.append_layout(&layout, &gtk::gdk::RGBA::WHITE);
    let node = snapshot.to_node()?;
    let renderer = gsk::CairoRenderer::new();
    renderer.realize_for_display(&widget.display()).ok()?;
    let picture = renderer.render_texture(&node, Some(&area));
    renderer.unrealize();
    Some(gio::BytesIcon::new(&picture.save_to_png_bytes()).upcast())
}

/// Până când tac notificările: o oră sau până dimineața următoare.
fn quiet_until(what: &str, now: &glib::DateTime) -> i64 {
    match what {
        "hour" => now.to_unix() + 60 * 60,
        // Noaptea târziu, „mâine” e dimineața care vine.
        "tomorrow" => date::midnight(now, if now.hour() < 5 { 0 } else { -1 }).map_or(0, |day| day + 8 * 60 * 60),
        _ => 0,
    }
}

impl Window {
    /// `back`: nu sunt noi, ci s-au întors după o amânare.
    pub(super) fn announce(&self, messages: &[Message], back: bool) {
        // Cu fereastra în față, lista care se actualizează e de ajuns.
        if self.window.is_visible() && self.window.is_active() {
            if back && let Some(first) = messages.first() {
                self.toast(&match messages.len() {
                    1 => trf!("S-a întors: {subject}", subject = text::header_line(&row::subject_or_placeholder(&first.header.subject), 60)),
                    n => trn!(n, "S-a întors 1 mesaj amânat", "S-au întors {n} mesaje amânate", "S-au întors {n} de mesaje amânate"),
                });
            }
            return;
        }
        if self.quiet_until().is_some() {
            return;
        }
        let settings = self.settings.borrow().clone();
        let accounts = self.accounts.borrow().clone();
        let late = glib::real_time() / 1_000_000 - LATE;
        for account in accounts.iter().filter(|a| !settings.muted.contains(&a.id)) {
            // Citite din nou: textul se poate să fi venit între timp, iar mesajul, să fi fost citit
            // pe telefon. Ce își scrie utilizatorul singur nu e o noutate.
            let own: Vec<Message> = messages
                .iter()
                .filter(|m| m.account_id == account.id)
                .filter_map(|m| self.stored(m.id))
                .filter(|m| back || (!m.header.flags.seen && !text::same_mailbox(&m.header.from_addr, &account.settings.email)))
                .collect();
            let together = settings.reveal == Reveal::Nothing || (!back && own.len() > 1 && own.iter().any(|m| m.header.date < late));
            let told = own.iter().map(|m| Told {
                message: m.id,
                account: m.account_id,
                read: m.header.flags.seen,
                code: if !back && self.code_in(m, settings.reveal).is_some() { Code::Own } else { Code::No },
            }).collect();
            let steps = self.notices.borrow_mut().add((account.id, back), told, together);
            for step in steps {
                self.tell(step, account, accounts.len() > 1, settings.reveal, back);
            }
        }
    }

    /// Codul de verificare dintr-un mesaj abia sosit. Când notificările nu dau detalii, nu spun nici de el.
    fn code_in(&self, message: &Message, reveal: Reveal) -> Option<String> {
        if reveal == Reveal::Nothing || message.header.date < glib::real_time() / 1_000_000 - CODE {
            return None;
        }
        self.code_of(message)
    }

    fn code_of(&self, message: &Message) -> Option<String> {
        let subject = &message.header.subject;
        let Some(content) = or_default(self.store.borrow().content(message.id)) else {
            return codes::find(subject, "");
        };
        // Varianta simplă poate fi doar „deschide mesajul în browser”.
        codes::find(subject, text::split_quote(&content.text).0)
            .or_else(|| content.html.as_deref().and_then(|html| codes::find(subject, text::split_quote(&rich::plain(html)).0)))
    }

    /// Textul unor mesaje deja anunțate a venit abia acum.
    pub(super) fn announce_codes(&self, ids: &[i64]) {
        if self.quiet_until().is_some() || (self.window.is_visible() && self.window.is_active()) {
            return;
        }
        let waiting = self.notices.borrow().ids();
        let reveal = self.settings.borrow().reveal;
        let ids: Vec<i64> = ids.iter().copied().filter(|id| waiting.contains(id) && self.stored(*id).is_some_and(|m| !m.header.flags.seen && self.code_in(&m, reveal).is_some())).collect();
        let accounts = self.accounts.borrow().clone();
        let steps = self.notices.borrow_mut().found_codes(&ids);
        for step in steps {
            let Step::One(id) = step else {
                if let Step::Withdraw(id) = step {
                    self.app.withdraw_notification(&id);
                }
                continue;
            };
            let account = self.stored(id).and_then(|m| accounts.iter().find(|a| a.id == m.account_id));
            if let Some(account) = account {
                self.tell(step, account, accounts.len() > 1, reveal, false);
            }
        }
    }

    fn tell(&self, step: Step, account: &Account, several: bool, reveal: Reveal, back: bool) {
        let name = several.then_some(account.settings.name.as_str());
        match step {
            Step::Withdraw(id) => self.app.withdraw_notification(&id),
            Step::One(id) => {
                let Some(message) = self.stored(id) else { return };
                let words = words(&message, name, reveal, back);
                let notification = system::notification(&words.title, &words.body);
                if let Some(face) = face(&self.window, &row::honest_name(&message)) {
                    notification.set_icon(&face);
                }
                let target = id.to_variant();
                if let Some(code) = self.code_in(&message, reveal).filter(|_| !back) {
                    // Codul se vede doar dacă se vede și restul mesajului.
                    let label = if reveal == Reveal::All { trf!("Copiază {code}", code = code) } else { tr!("Copiază codul").to_owned() };
                    notification.add_button_with_target_value(&label, "app.copy-code", Some(&target));
                }
                notification.set_default_action_and_target_value("app.open-message", Some(&target));
                if !message.header.flags.seen {
                    notification.add_button_with_target_value(tr!("Marchează citit"), "app.mark-read", Some(&target));
                }
                if message.role != Role::Archive {
                    notification.add_button_with_target_value(tr!("Arhivează"), "app.archive", Some(&target));
                }
                self.app.send_notification(Some(&single_id(id)), &notification);
            }
            Step::Many(ids) => {
                let shown: Vec<Message> = ids.iter().take(4 * MOST).filter_map(|id| self.stored(*id)).collect();
                let words = summary(&shown, ids.len(), name, reveal, back);
                let notification = system::notification(&words.title, &words.body);
                match ids[..] {
                    [only] => notification.set_default_action_and_target_value("app.open-message", Some(&only.to_variant())),
                    _ if back => notification.set_default_action("app.activate"),
                    _ => notification.set_default_action_and_target_value("app.show-inbox", Some(&account.id.to_variant())),
                }
                self.app.send_notification(Some(&group_id((account.id, back))), &notification);
            }
        }
    }

    /// Un mesaj citit, mutat sau șters, aici sau pe telefon, nu mai are de ce să fie anunțat.
    pub(super) fn settle_notices(&self) {
        let ids = self.notices.borrow().ids();
        if ids.is_empty() {
            return;
        }
        let now = or_default(self.store.borrow().standing(&ids));
        let gone = self.notices.borrow_mut().settle(&now);
        gone.iter().for_each(|id| self.app.withdraw_notification(id));
    }

    pub(super) fn end_summaries(&self) {
        let gone = self.notices.borrow_mut().end_summaries();
        gone.iter().for_each(|id| self.app.withdraw_notification(id));
    }

    /// La oprire: cu aplicația închisă, nimeni nu le-ar mai retrage când se citesc pe telefon.
    pub fn withdraw_notices(&self) {
        let gone = self.notices.borrow_mut().clear();
        gone.iter().for_each(|id| self.app.withdraw_notification(id));
    }

    /// Cum ar arăta un mesaj nou, cu setările de acum.
    pub(super) fn probe_notification(&self) {
        let message = Message {
            id: 0,
            account_id: 0,
            folder_id: 0,
            role: Role::Inbox,
            header: crate::model::Header { from_name: "RimiMail".into(), subject: tr!("Notificare de probă").into(), ..Default::default() },
            preview: tr!("Așa te anunță aplicația când vine un mesaj.").into(),
            snoozed: None, kind: Default::default(),
        };
        let reveal = self.settings.borrow().reveal;
        let words = match reveal {
            Reveal::Nothing => summary(&[], 1, None, reveal, false),
            _ => words(&message, None, reveal, false),
        };
        let notification = system::notification(&words.title, &words.body);
        if let Some(face) = face(&self.window, "RimiMail").filter(|_| reveal != Reveal::Nothing) {
            notification.set_icon(&face);
        }
        notification.set_default_action("app.activate");
        self.app.send_notification(Some("probe"), &notification);
    }

    // --- pauza ---

    /// Până când sunt oprite notificările, dacă sunt.
    pub(super) fn quiet_until(&self) -> Option<i64> {
        Some(self.settings.borrow().quiet_until).filter(|until| *until > glib::real_time() / 1_000_000)
    }

    /// „la 14:00” sau „mâine, 08:00”, dacă notificările sunt oprite.
    pub(super) fn quiet_words(&self) -> Option<String> {
        Some(later::spoken(&date::ahead(self.quiet_until()?, &date::now()?)))
    }

    /// `what`: „hour”, „tomorrow” sau altceva pentru a le porni din nou.
    pub fn pause_notifications(self: &Rc<Self>, what: &str) {
        let until = date::now().map_or(0, |now| quiet_until(what, &now));
        self.change_settings(|s| s.quiet_until = until);
        self.refresh_preferences();
        self.tray_soon();
        self.watch_quiet();
    }

    /// Când trece pauza, chiar și una de dinainte de repornire, meniul spune din nou adevărul.
    pub(super) fn watch_quiet(self: &Rc<Self>) {
        let Some(until) = self.quiet_until() else { return };
        let left = until - glib::real_time() / 1_000_000;
        glib::timeout_add_seconds_local_once(left as u32 + 1, glib::clone!(#[weak(rename_to = this)] self, move || {
            this.refresh_preferences();
            this.tray_soon();
        }));
    }

    // --- acțiuni din notificări ---

    /// Arată un mesaj anume, de exemplu din notificare.
    pub fn show_message(self: &Rc<Self>, id: i64) {
        self.to_home();
        // Unul întors din amânare poate fi în alt dosar.
        if self.position(id).is_none()
            && let Some(message) = self.stored(id).filter(|m| m.role != Role::Inbox)
        {
            self.sidebar.select(View::Folder(message.folder_id));
        }
        self.select(Some(id));
        // Alegerea e a utilizatorului, chiar dacă rândul îl alege aplicația.
        self.inner.set_show_content(self.opened.get().is_some());
        self.read_opened();
    }

    /// Inboxul unui cont, din rezumatul lui.
    pub fn show_inbox(self: &Rc<Self>, account: i64) {
        self.to_home();
        self.sidebar.select(View::Inbox(account));
        self.inner.set_show_content(false);
    }

    /// Fereastra, cu lista de la început: fără selecție multiplă, filtre sau căutare.
    fn to_home(self: &Rc<Self>) {
        self.present();
        self.stop_picking();
        self.filters.clear();
        self.close_search();
        self.sidebar.select_home();
    }

    /// Codul de verificare, gata de lipit, fără să se deschidă fereastra.
    pub fn copy_code(self: &Rc<Self>, id: i64) {
        // GNOME o închide la apăsare; alte medii, nu toate.
        self.app.withdraw_notification(&single_id(id));
        let Some(code) = self.stored(id).and_then(|message| self.code_of(&message)) else { return self.show_message(id) };
        copying::copy(&WidgetExt::display(&self.window), &code.clone(), glib::clone!(#[weak(rename_to = this)] self, move |copied| {
            if !copied {
                // Sistemul nu ne-a dat tastatura: se vede mesajul, iar codul se copiază când fereastra ajunge în față.
                this.show_message(id);
                copying::copy_in(&this.window, &code);
                return;
            }
            // Cine ține minte ce s-a copiat are nevoie de o clipă, înainte ca aplicația să se poată opri.
            glib::timeout_add_seconds_local_once(1, move || this.quit_if_unseen(None));
        }));
    }

    pub fn act_from_notification(self: &Rc<Self>, id: i64, archive: bool) {
        if archive {
            self.move_messages(vec![id], Place::Archive);
        } else {
            self.mark(&[id], Mark::Seen, true);
        }
        self.quit_if_unseen(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(account: i64, ids: &[i64]) -> Vec<Told> {
        ids.iter().map(|id| Told { message: *id, account, read: false, code: Code::No }).collect()
    }

    fn standing(rows: &[(i64, bool)]) -> HashMap<i64, bool> {
        rows.iter().copied().collect()
    }

    fn message(name: &str, subject: &str, preview: &str) -> Message {
        Message {
            id: 1, account_id: 1, folder_id: 1, role: Role::Inbox, preview: preview.into(), snoozed: None, kind: Default::default(),
            header: crate::model::Header { from_name: name.into(), from_addr: "ana@x.ro".into(), subject: subject.into(), ..Default::default() },
        }
    }

    #[test]
    fn nobody_is_never_blank() {
        let nobody = |name: &str, address: &str| {
            let mut m = message(name, "", "");
            m.header.from_addr = address.into();
            row::someone(&m, 40)
        };
        assert_eq!(nobody("Ana", "ana@x.ro"), "Ana");
        assert_eq!(nobody("\u{200b}\u{2060}", "ana@x.ro"), "ana@x.ro");
        assert_eq!(nobody("\u{200b}", ""), "Expeditor necunoscut");
        assert_eq!(nobody("", ""), "Expeditor necunoscut");
    }

    #[test]
    fn up_to_three_come_one_by_one_then_one_summary() {
        let mut notices = Notices::default();
        // Cele mai noi vin primele, deci se trimit ultimele.
        assert_eq!(notices.add((1, false), told(1, &[12, 11]), false), [Step::One(11), Step::One(12)]);
        assert_eq!(notices.add((2, false), told(2, &[20]), false), [Step::One(20)]);
        // Același mesaj nu se anunță de două ori.
        assert!(notices.add((1, false), told(1, &[12]), false).is_empty());
        let steps = notices.add((1, false), told(1, &[13]), false);
        assert_eq!(steps, [Step::Withdraw("message-12".into()), Step::Withdraw("message-11".into()), Step::Many(vec![13, 12, 11])]);
        // Cât se vede rezumatul, ce mai vine se adună în el, oricât loc ar fi.
        assert_eq!(notices.add((1, false), told(1, &[14]), false), [Step::Many(vec![14, 13, 12, 11])]);
        assert_eq!(notices.add((2, false), told(2, &[24, 23, 22, 21]), false).last(), Some(&Step::Many(vec![24, 23, 22, 21, 20])));
        // Cele întoarse din amânare au rezumatul lor.
        assert_eq!(notices.add((1, true), told(1, &[6, 5]), true), [Step::Many(vec![6, 5])]);
    }

    #[test]
    fn a_code_is_always_announced_alone() {
        let mut notices = Notices::default();
        let code = |id| Told { code: Code::Own, ..told(1, &[id])[0] };
        assert_eq!(notices.add((1, false), told(1, &[3, 2, 1]), false).len(), 3);
        // Nici nu ocupă un loc, nici nu intră în rezumat.
        assert_eq!(notices.add((1, false), vec![code(4)], false), [Step::One(4)]);
        let steps = notices.add((1, false), vec![told(1, &[6])[0], code(5)], false);
        assert_eq!((&steps[3], &steps[4]), (&Step::One(5), &Step::Many(vec![6, 3, 2, 1])));
        assert_eq!(notices.add((1, false), vec![code(8), told(1, &[7])[0]], true), [Step::One(8), Step::Many(vec![7, 6, 3, 2, 1])]);
        assert_eq!(notices.settle(&standing(&[(1, false), (2, false), (3, false), (5, false), (6, false), (7, false), (8, true)])), ["message-4", "message-8"]);
        // Textul venit târziu: o singură dată, și pentru ce era în rezumat.
        assert_eq!(notices.found_codes(&[5, 7]), [Step::One(7)]);
        assert!(notices.found_codes(&[5, 7]).is_empty());
        notices.end_summaries();
        notices.add((1, false), told(1, &[9]), true);
        assert_eq!(notices.found_codes(&[9]), [Step::Withdraw("account-1".into()), Step::One(9)]);
        // O sută de coduri cerute de altcineva: cele mai noi trei, restul într-un rezumat, și atât.
        let mut notices = Notices::default();
        notices.add((1, false), vec![code(2), code(1)], false);
        let steps = notices.add((1, false), (10..110).rev().map(code).collect(), false);
        assert_eq!(steps[..5], [Step::Withdraw("message-1".into()), Step::Withdraw("message-2".into()), Step::One(109), Step::One(108), Step::One(107)]);
        assert!(matches!(&steps[5..], [Step::Many(rest)] if rest.len() == 97));
        assert!(notices.found_codes(&(1..110).collect::<Vec<_>>()).is_empty());
        let mut notices = Notices::default();
        let steps = notices.add((1, false), (1..6).rev().map(code).collect(), false);
        assert_eq!(steps, [Step::One(5), Step::One(4), Step::One(3), Step::Many(vec![2, 1])]);
        // La fel când textele vin târziu.
        let mut notices = Notices::default();
        notices.add((1, false), told(1, &[5, 4, 3, 2, 1]), false);
        assert_eq!(notices.found_codes(&[1, 2, 3, 4, 5]), [Step::One(5), Step::One(4), Step::One(3)]);
        assert!(notices.found_codes(&[1, 2, 3, 4, 5]).is_empty());
    }

    #[test]
    fn a_read_message_takes_its_notification_with_it() {
        let mut notices = Notices::default();
        notices.add((1, false), told(1, &[1, 2]), false);
        notices.add((1, true), vec![Told { message: 3, account: 1, read: true, code: Code::No }], false);
        assert!(notices.settle(&standing(&[(1, false), (2, false), (3, true)])).is_empty());
        // 1 s-a citit, 2 nu mai e în dosar; 3 era citit de la început.
        assert_eq!(notices.settle(&standing(&[(1, true), (3, true)])), ["message-1", "message-2"]);
        assert_eq!(notices.clear(), ["message-3"]);
        notices.add((2, false), told(2, &[4, 5]), true);
        assert!(notices.settle(&standing(&[(4, false), (5, true)])).is_empty());
        assert_eq!(notices.settle(&standing(&[(4, true)])), ["account-2"]);
        assert!(notices.ids().is_empty());
        notices.add((2, false), told(2, &[7, 8]), true);
        assert_eq!(notices.end_summaries(), ["account-2"]);
        // După aceea, un mesaj nou se anunță din nou singur.
        assert_eq!(notices.add((2, false), told(2, &[6]), false), [Step::One(6)]);
    }

    #[test]
    fn the_words_follow_the_privacy_choice() {
        let m = message("Ana Pop", "Întâlnire", "Bună, ne vedem\nmâine?");
        let of = |reveal, account, back| { let w = words(&m, account, reveal, back); (w.title, w.body) };
        assert_eq!(of(Reveal::All, None, false), ("Ana Pop".into(), "Întâlnire · Bună, ne vedem mâine?".into()));
        assert_eq!(of(Reveal::Sender, Some("Serviciu"), false), ("Ana Pop · Serviciu".into(), "Mesaj nou".into()));
        assert_eq!(of(Reveal::Sender, None, true).1, "Întors din amânare");
        assert_eq!(words(&message("Ana", "", ""), None, Reveal::All, false).body, "(fără subiect)");
        let many = [m, message("Ion", "Factura", ""), message("Ion", "Factura", ""), message("Radu", "a", ""), message("Vali", "b", "")];
        let of = |reveal| { let w = summary(&many, 23, Some("Serviciu"), reveal, false); (w.title, w.body) };
        assert_eq!(of(Reveal::All), ("23 de mesaje noi · Serviciu".into(), "Ana Pop: Întâlnire; Ion: Factura; Radu: a și altele".into()));
        assert_eq!(of(Reveal::Sender).1, "Ana Pop, Ion, Radu și altele");
        assert_eq!(of(Reveal::Nothing), ("23 de mesaje noi · Serviciu".into(), String::new()));
        assert_eq!(summary(&many[..1], 1, None, Reveal::Nothing, false).title, "Un mesaj nou");
        let returned = |n| summary(&[], n, None, Reveal::Nothing, true).title;
        assert_eq!([1, 2, 20].map(returned), ["Un mesaj întors din amânare", "2 mesaje întoarse din amânare", "20 de mesaje întoarse din amânare"]);
        for language in &crate::i18n::LANGUAGES {
            let words = crate::i18n::testing::with(language.code, || summary(&many, 23, Some("Serviciu"), Reveal::Sender, false));
            assert!(words.title.contains("23") && words.title.ends_with(" · Serviciu") && words.body.contains("Ana Pop, Ion, Radu"), "{}: {words:?}", language.code);
        }
    }

    #[test]
    fn a_pause_ends_when_it_says() {
        let at = |d, h| glib::DateTime::from_local(2026, 12, d, h, 30, 0.0).unwrap();
        let back = |unix| glib::DateTime::from_unix_local(unix).unwrap().format("%d %H:%M").unwrap().to_string();
        assert_eq!(back(quiet_until("hour", &at(24, 23))), "25 00:30");
        assert_eq!(back(quiet_until("tomorrow", &at(24, 23))), "25 08:00");
        assert_eq!(back(quiet_until("tomorrow", &at(25, 1))), "25 08:00");
        assert_eq!(quiet_until("off", &at(24, 23)), 0);
    }
}
