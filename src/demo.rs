//! `rimimail --demo`: conturi și mesaje inventate, fără internet și fără keyring.

use std::path::PathBuf;

use gtk::glib;
use rusqlite::Result;

use crate::i18n;
use crate::kinds::Signals;
use crate::model::{Content, Filter, Flags, Header, NewAccount, Part, Role, Scope, Thread};
use crate::provider::Provider;
use crate::store::{Listed, Store};

mod en;
mod ro;

const DAY: i64 = 86_400;
const FILLER: usize = 493;

/// Conturile și mesajele într-o limbă. Toate limbile au aceleași mesaje, doar textele diferă.
struct Set {
    /// Numele utilizatorului, semnătura și conturile lui: Gmail, iCloud și Yahoo, cu nume și adresă.
    me: &'static str,
    signature: &'static str,
    accounts: [(&'static str, &'static str); 3],
    /// Începutul adresei celorlalți destinatari.
    colleague: &'static str,
    /// Subiectul conversației cu mai multe mesaje.
    trip: &'static str,
    /// Atașamentele primului mesaj.
    files: [&'static str; 2],
    /// Invitația din mesajul echipei: titlul și locul.
    meeting: (&'static str, &'static str),
    samples: [Sample; 7],
    folders: [FolderRow; 14],
    others: [Other; 22],
    regulars: [Regular; 10],
    order: Order,
    letter_html: &'static str,
    letter_unsubscribe: &'static str,
}

/// Mesajul html cu o poză în text.
struct Order {
    html: &'static str,
    picture: &'static str,
    cid: &'static str,
    unsubscribe: &'static str,
}

/// Româna are mesajele ei; celelalte limbi le au pe cele în engleză.
fn set() -> &'static Set {
    if i18n::language().code == "ro" { &ro::SET } else { &en::SET }
}

struct Sample {
    from: (&'static str, &'static str),
    subject: &'static str,
    body: &'static str,
    /// Vechime în zile și ora.
    when: (i64, i64),
    account: usize,
    /// Semne: n = necitit, s = stea, r = răspuns, a = atașament.
    marks: &'static str,
    others: usize,
}

/// Celelalte dosare: cont, rol, nume pe server, titlu.
type FolderRow = (usize, Role, &'static str, &'static str);

/// Un mesaj din afara Inboxului. În Trimise, `person` e destinatarul.
struct Other {
    /// Poziția în `folders`.
    folder: usize,
    person: (&'static str, &'static str),
    subject: &'static str,
    body: &'static str,
    days: i64,
    marks: &'static str,
}

/// Un expeditor care scrie des în Inbox: anunțuri automate sau newslettere.
struct Regular {
    from: (&'static str, &'static str),
    account: usize,
    signals: Signals,
    /// Câte ore au trecut de la ultimul mesaj și câte sunt între ele.
    hours: (i64, i64),
    /// Câte dintre cele mai noi sunt necitite.
    unread: usize,
    /// Subiectul și textul, cele mai noi primele.
    mails: &'static [(&'static str, &'static str)],
}

const LETTER: Signals = Signals::UNSUBSCRIBE;

/// Uid-urile lor încep de aici, după ale tuturor celorlalte mesaje.
const REGULAR_UID: usize = 1001;

/// Toate mesajele lor, cu poziția fiecăruia la expeditorul lui.
fn regular_mails(set: &'static Set) -> impl Iterator<Item = (&'static Regular, usize)> {
    set.regulars.iter().flat_map(|r| (0..r.mails.len()).map(move |i| (r, i)))
}

const PICTURE: &[u8] = include_bytes!("../data/demo/colet.png");

pub fn path() -> PathBuf {
    glib::user_runtime_dir().join(format!("rimimail-demo-{}.db", std::process::id()))
}

/// Bazele demo ale unor porniri oprite forțat ocupă memorie (dosarul e în RAM). Cea cu numărul nostru e tot
/// dinainte: în Flatpak numărul e mereu același, iar baza rămasă ar opri pornirea.
pub fn clean_stale() {
    let Ok(files) = std::fs::read_dir(glib::user_runtime_dir()) else { return };
    for file in files.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let process = name.strip_prefix("rimimail-demo-").and_then(|rest| rest.split('.').next()?.parse::<u32>().ok());
        if process.is_some_and(|id| id == std::process::id() || !std::path::Path::new(&format!("/proc/{id}")).exists()) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

pub fn clean() {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path().into_os_string();
        file.push(suffix);
        let _ = std::fs::remove_file(file);
    }
}

fn thread(id: impl std::fmt::Display) -> Thread {
    Thread { message_id: format!("{id}@demo.example"), ..Default::default() }
}

/// Mesajele din aceeași conversație pomenesc primul mesaj din ea.
fn linked(set: &Set, id: impl std::fmt::Display, subject: &str, first: bool) -> Thread {
    let mut thread = thread(id);
    if first && subject.ends_with(set.trip) {
        thread.references = "munte@demo.example".into();
        if !subject.starts_with("Re:") {
            thread.message_id = std::mem::take(&mut thread.references);
        }
    }
    thread
}

pub fn fill(store: &mut Store) -> Result<()> {
    let set = set();
    let now = glib::DateTime::now_utc().map(|d| d.to_unix()).unwrap_or(0);
    let mut folders = Vec::new();
    let mut accounts = Vec::new();
    for ((name, email), provider) in set.accounts.into_iter().zip([Provider::Gmail, Provider::ICloud, Provider::Yahoo]) {
        let id = store.add_account(&NewAccount {
            name: name.into(),
            full_name: set.me.into(),
            email: email.into(),
            provider,
            username: email.into(),
            imap_host: String::new(),
            imap_port: 993,
            smtp_host: String::new(),
            smtp_port: 465,
            login: Default::default(),
        })?;
        folders.push((store.folder(id, "INBOX")?.id, email));
        accounts.push(id);
    }

    store.set_signature(accounts[0], set.signature)?;

    let mut headers: Vec<Vec<Header>> = vec![Vec::new(); folders.len()];
    for i in 0..set.samples.len() + FILLER {
        let sample = &set.samples[i % set.samples.len()];
        // Primele mesaje sunt cele din `samples`; restul le repetă, tot mai vechi.
        let round = (i / set.samples.len()) as i64;
        let mut recipients = vec![folders[sample.account].1.to_owned()];
        recipients.extend((0..sample.others).map(|n| format!("{}{n}@example.com", set.colleague)));
        headers[sample.account].push(Header {
            uid: i as u32 + 1,
            from_name: sample.from.0.into(),
            from_addr: sample.from.1.into(),
            recipients: recipients.join(", "),
            subject: sample.subject.into(),
            date: now - sample.when.0 * DAY - sample.when.1 * 3600 - round * 40 * DAY,
            flags: Flags {
                seen: !sample.marks.contains('n') || round > 0,
                flagged: sample.marks.contains('s') && round == 0,
                answered: sample.marks.contains('r'),
            },
            has_attachments: sample.marks.contains('a'),
            thread: linked(set, i + 1, sample.subject, round == 0),
            ..Default::default()
        });
    }
    for (n, (r, i)) in regular_mails(set).enumerate() {
        headers[r.account].push(Header {
            uid: (REGULAR_UID + n) as u32,
            from_name: r.from.0.into(),
            from_addr: r.from.1.into(),
            recipients: folders[r.account].1.into(),
            subject: r.mails[i].0.into(),
            date: now - (r.hours.0 + r.hours.1 * i as i64) * 3600,
            flags: Flags { seen: i >= r.unread, ..Default::default() },
            thread: thread(REGULAR_UID + n),
            signals: r.signals,
            ..Default::default()
        });
    }
    for ((folder, _), headers) in folders.iter().zip(&headers) {
        store.insert_headers(*folder, headers)?;
    }
    // La Gmail, ce e în Inbox apare și în „Toate mesajele”.
    let everything: Vec<Header> = headers[0].iter().filter(|h| h.uid as usize <= 3 * set.samples.len()).cloned().collect();
    fill_others(set, store, &accounts, &everything, now)?;
    for (folder, _) in &folders {
        store.finish_sync(*folder, store.flags(*folder)?.len() as u32, false, now)?;
    }

    let gmail_copies = Scope::Role(Role::Archive);
    for scope in [Scope::default(), gmail_copies] {
        for message in store.messages(&Filter { scope, ..Default::default() })? {
            let uid = message.header.uid as usize;
            if scope == gmail_copies && uid > set.samples.len() + FILLER {
                continue; // are deja textul lui
            }
            let content = match uid.checked_sub(REGULAR_UID).and_then(|n| regular_mails(set).nth(n)) {
                Some((regular, i)) => regular_content(set, regular, i),
                None => content(set, uid - 1),
            };
            store.set_content(message.id, &content, &[(0, PICTURE.to_vec())])?;
        }
    }
    Ok(())
}

/// Conținutul mesajului de pe poziția `i` din Inbox. Primele au atașamente și html.
fn content(set: &Set, i: usize) -> Content {
    let text = set.samples[i % set.samples.len()].body.to_owned();
    let part = |index, name: &str, mime: &str, size| Part {
        index,
        name: name.into(),
        mime: mime.into(),
        size,
        ..Default::default()
    };
    match i {
        0 => Content {
            text,
            parts: vec![
                part(0, set.files[0], "application/pdf", 184_320),
                part(1, set.files[1], "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", 23_552),
            ],
            ..Default::default()
        },
        3 => Content {
            text,
            parts: vec![part(0, "Document.pdf", "application/pdf", 96_000), part(1, "invite.ics", "text/calendar", 640)],
            invite: invitation(set),
            ..Default::default()
        },
        4 => Content {
            text,
            html: Some(set.order.html.into()),
            unsubscribe: Some(set.order.unsubscribe.into()),
            parts: vec![Part {
                inline: true,
                cid: set.order.cid.into(),
                ..part(0, set.order.picture, "image/png", PICTURE.len() as u64)
            }],
            ..Default::default()
        },
        _ if set.samples[i % set.samples.len()].marks.contains('a') => {
            Content { text, parts: vec![part(0, "Document.pdf", "application/pdf", 96_000)], ..Default::default() }
        }
        _ => Content { text, ..Default::default() },
    }
}

/// O ședință de peste 9 zile, la 14:00, ținută de patru ori.
fn invitation(set: &Set) -> Option<String> {
    let day = glib::DateTime::now_local().ok()?.add_days(9).ok()?;
    let start = glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), 14, 0, 0.0).ok()?;
    let utc = |d: glib::DateTime| Some(d.to_utc().ok()?.format("%Y%m%dT%H%M%SZ").ok()?.to_string());
    let (from, to) = (utc(start.clone())?, utc(start.add_hours(1).ok()?)?);
    let ((title, place), (name, address)) = (set.meeting, set.samples[3].from);
    let (title, place, me) = (title.replace(',', "\\,"), place.replace(',', "\\,"), set.accounts[set.samples[3].account].1);
    Some(format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:lansare@demo.example\r\nDTSTART:{from}\r\nDTEND:{to}\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:{title}\r\nLOCATION:{place}\r\nORGANIZER;CN=\"{name}\":mailto:{address}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{me}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    ))
}

/// Newsletterele vin ca html, anunțurile ca text.
fn regular_content(set: &Set, r: &Regular, i: usize) -> Content {
    let (subject, body) = r.mails[i];
    let html = set.letter_html.replace("{sender}", r.from.0).replace("{subject}", subject).replace("{body}", body);
    let letter = r.signals == LETTER;
    Content {
        text: body.into(),
        html: letter.then_some(html),
        unsubscribe: letter.then(|| set.letter_unsubscribe.into()),
        ..Default::default()
    }
}

fn fill_others(set: &Set, store: &mut Store, accounts: &[i64], everything: &[Header], now: i64) -> Result<()> {
    for (n, account) in accounts.iter().enumerate() {
        let own = set.folders.iter().filter(|(owner, ..)| *owner == n);
        let listed: Vec<Listed> = own
            .map(|(_, role, name, title)| Listed { name: (*name).into(), title: (*title).into(), role: *role })
            .collect();
        store.set_folders(*account, &listed)?;
    }
    for (n, (owner, role, name, _)) in set.folders.iter().enumerate() {
        let account = accounts[*owner];
        let me = set.accounts[*owner].1;
        let folder = store.folder(account, name)?.id;
        let mut headers = if (*owner, *role) == (0, Role::Archive) { everything.to_vec() } else { Vec::new() };
        let mut bodies = Vec::new();
        for (i, o) in set.others.iter().enumerate().filter(|(_, o)| o.folder == n) {
            let uid = (set.samples.len() + FILLER + i + 1) as u32;
            let sent = matches!(role, Role::Sent | Role::Drafts);
            let (from, to) = if sent { ((set.me, me), o.person.1) } else { (o.person, me) };
            headers.push(Header {
                uid,
                from_name: from.0.into(),
                from_addr: from.1.into(),
                recipients: to.into(),
                subject: o.subject.into(),
                date: now - o.days * DAY - (i as i64 % 9) * 2700,
                flags: Flags {
                    seen: !o.marks.contains('n'),
                    flagged: o.marks.contains('s'),
                    answered: o.marks.contains('r'),
                },
                has_attachments: o.marks.contains('a'),
                thread: linked(set, uid, o.subject, true),
                ..Default::default()
            });
            bodies.push((uid, o));
        }
        store.insert_headers(folder, &headers)?;
        store.finish_sync(folder, headers.len() as u32, false, now)?;
        for message in store.messages(&Filter { scope: Scope::Folder(folder), ..Default::default() })? {
            let Some((_, o)) = bodies.iter().find(|(uid, _)| *uid == message.header.uid) else { continue };
            let parts = if o.marks.contains('a') {
                vec![Part { name: "Document.pdf".into(), mime: "application/pdf".into(), size: 96_000, ..Default::default() }]
            } else {
                Vec::new()
            };
            store.set_content(message.id, &Content { text: o.body.into(), parts, ..Default::default() }, &[])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::testing;
    use crate::model::Kind;
    use crate::text;

    /// Ambele seturi, fiecare cu baza ei.
    fn filled() -> [(&'static Set, Store); 2] {
        ["ro", "de"].map(|code| {
            testing::with(code, || {
                let mut store = Store::in_memory();
                fill(&mut store).unwrap();
                (set(), store)
            })
        })
    }

    #[test]
    fn every_language_has_its_mail() {
        let me = |code| testing::with(code, || set().me);
        assert_eq!(me("ro"), ro::SET.me);
        assert_eq!([me("en"), me("ja")], [en::SET.me; 2]);
    }

    /// Doar textele au voie să difere.
    #[test]
    fn both_sets_have_the_same_shape() {
        let (a, b) = (&ro::SET, &en::SET);
        for (a, b) in a.samples.iter().zip(&b.samples) {
            assert_eq!((a.when, a.account, a.marks, a.others), (b.when, b.account, b.marks, b.others), "{}", b.subject);
        }
        for (a, b) in a.folders.iter().zip(&b.folders) {
            assert_eq!((a.0, a.1), (b.0, b.1), "{}", b.2);
        }
        for (a, b) in a.others.iter().zip(&b.others) {
            assert_eq!((a.folder, a.days, a.marks), (b.folder, b.days, b.marks), "{}", b.subject);
        }
        for (a, b) in a.regulars.iter().zip(&b.regulars) {
            assert_eq!((a.account, a.signals, a.hours, a.unread), (b.account, b.signals, b.hours, b.unread), "{}", b.from.0);
            assert_eq!(a.mails.len(), b.mails.len(), "{}", b.from.0);
        }
        for set in [a, b] {
            assert!(set.order.html.contains(&format!("cid:{}", set.order.cid)));
            assert!(["{sender}", "{subject}", "{body}"].iter().all(|place| set.letter_html.contains(place)));
            // Conversația are primul mesaj, un răspuns trimis și unul primit, cu citat.
            assert_eq!(set.others.iter().filter(|o| o.subject.ends_with(set.trip)).count(), 2);
            let answer = set.samples.iter().find(|s| s.subject.ends_with(set.trip)).unwrap();
            let quote = text::split_quote(answer.body).1.unwrap();
            assert!(!quote.starts_with('>') && quote.contains(set.others[1].body));
        }
    }

    #[test]
    fn every_kind_of_folder_has_mail() {
        for (set, store) in filled() {
            let inbox = store.messages(&Filter::default()).unwrap();
            assert_eq!(inbox.len(), set.samples.len() + FILLER + regular_mails(set).count());
            for role in Role::ALL {
                let found = store.messages(&Filter { scope: Scope::Role(role), ..Default::default() }).unwrap();
                assert!(!found.is_empty(), "{role:?}");
                for m in &found {
                    assert!(store.content(m.id).unwrap().is_some_and(|c| !c.text.is_empty()), "{}", m.header.subject);
                    assert!(!store.needs_refresh(m.id).unwrap());
                }
            }
            for f in store.folders().unwrap() {
                assert!(f.synced && !f.more && f.total > 0, "{}", f.name);
            }
            let order = set.samples[4].subject;
            let html = inbox.iter().find(|m| m.header.subject == order && store.content(m.id).unwrap().unwrap().html.is_some()).unwrap();
            assert_eq!(store.inline_images(html.id).unwrap().len(), 1);
            let meetings: Vec<_> = inbox.iter().filter_map(|m| store.content(m.id).unwrap().unwrap().invite).collect();
            let [meeting] = &meetings[..] else { panic!("{}", meetings.len()) };
            let meeting = crate::invite::parse(meeting).unwrap();
            assert!((meeting.title.as_str(), meeting.place.as_str()) == set.meeting && meeting.attendee(set.accounts[1].1).is_some());
            // Copiile din „Toate mesajele” nu dublează lista comună.
            let all = store.messages(&Filter { scope: Scope::Everywhere, ..Default::default() }).unwrap();
            let hidden = set.others.iter().filter(|o| matches!(set.folders[o.folder].1, Role::Junk | Role::Trash)).count();
            assert_eq!(all.len(), inbox.len() + set.others.len() - hidden);
        }
    }

    #[test]
    fn every_group_of_the_inbox_has_mail() {
        for (set, store) in filled() {
            let inbox = store.messages(&Filter::default()).unwrap();
            for r in &set.regulars {
                let wanted = if r.signals == LETTER { Kind::Newsletter } else { Kind::Notification };
                let own: Vec<_> = inbox.iter().filter(|m| m.header.from_addr == r.from.1).collect();
                assert_eq!(own.len(), r.mails.len());
                for m in own {
                    assert_eq!(m.kind, wanted, "{}", m.header.subject);
                }
            }
            let unread = |kind| inbox.iter().filter(|m| m.kind == kind && !m.header.flags.seen).count();
            // Ana scrie ca un om; librăriei i-a scris chiar utilizatorul. Biblioteca doar anunță.
            assert_eq!(Kind::ALL.map(unread), [2, 6, 2], "{}", set.me);
            assert!(regular_mails(set).count() >= 40);
            // Prima din listă rămâne primul mesaj din `samples`.
            assert_eq!(inbox[0].header.subject, set.samples[0].subject);
        }
    }
}
