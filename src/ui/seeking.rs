//! Căutarea pe server: ce s-a cerut motorului pentru lista de acum și ce a răspuns până acum.
//!
//! Lista arată imediat ce se potrivește aici; mesajele găsite de server intră în ea pe măsură ce vin.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;

use super::sidebar::View;
use super::window::Window;
use crate::engine::{Command, Hits, Quest, State};
use crate::imap::{HITS, MailError};
use crate::model::{Filter, Folder, Role, Scope, Sort};
use crate::store::PAGE;
use crate::text;

/// Cât se așteaptă după ultima literă scrisă.
const PAUSE: Duration = Duration::from_millis(600);
/// Mai scurt de atât, serverul ar găsi aproape orice.
const LETTERS: usize = 3;
/// Câte dosare ale unui cont se cercetează deodată; următoarele, la „Mai multe rezultate”.
const FOLDERS: usize = 40;

/// Unde a ajuns căutarea, pentru linia de deasupra listei.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reach {
    pub stage: Stage,
    /// Pe server se potrivesc și altele, mai vechi, sau au rămas dosare necercetate.
    pub more: bool,
    /// Un dosar în care nu s-a putut căuta.
    pub failed: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stage {
    /// Se caută doar aici.
    #[default]
    Off,
    Running { done: usize, total: usize },
    Done,
}

#[derive(Default)]
pub struct Seeking {
    /// Lista pentru care se caută.
    key: Option<Filter>,
    /// Numărul ultimei cereri; răspunsurile la altele nu mai contează.
    ticket: u64,
    most: usize,
    /// Câte dosare ale unui cont se cercetează și dacă are vreunul mai multe.
    breadth: usize,
    beyond: bool,
    /// Dosarele cerute de când e lista aceasta.
    covered: HashSet<i64>,
    /// Cele care încă nu au răspuns, și câte au fost la început.
    waiting: Vec<i64>,
    total: usize,
    more: Vec<i64>,
    failed: Vec<(i64, MailError)>,
    ids: Vec<i64>,
    timer: Option<glib::SourceId>,
}

impl Seeking {
    /// Altă listă. Întoarce dacă motorul mai căuta pentru cea dinainte.
    fn restart(&mut self, key: &Filter) -> bool {
        self.stop_timer();
        let busy = !self.waiting.is_empty();
        *self = Self { key: Some(key.clone()), ticket: self.ticket + 1, most: HITS, breadth: FOLDERS, ..Self::default() };
        busy
    }

    fn stop_timer(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }

    /// Dosarele încă necerute, cel mult `breadth` de cont, se adaugă la cele așteptate. Întoarce dacă sunt.
    fn add(&mut self, folders: &[Folder]) -> bool {
        let before = self.waiting.len();
        let mut counts = HashMap::new();
        self.beyond = false;
        for folder in folders {
            let count = counts.entry(folder.account_id).or_insert(0);
            *count += 1;
            if *count > self.breadth {
                self.beyond = true;
            } else if self.covered.insert(folder.id) {
                self.waiting.push(folder.id);
            }
        }
        let new = self.waiting.len() > before;
        if new {
            self.total = self.waiting.len();
        }
        new
    }

    /// „Mai multe rezultate”; `folders`: toate cele în care merită căutat.
    fn go_on(&mut self, folders: &[Folder]) {
        self.waiting = std::mem::take(&mut self.more);
        if !self.waiting.is_empty() {
            self.most += HITS;
        }
        if self.beyond {
            self.breadth += FOLDERS;
            self.add(folders);
        }
    }

    /// Cererea pentru toate dosarele așteptate.
    fn quest(&mut self) -> Option<Quest> {
        let key = self.key.as_ref().filter(|_| !self.waiting.is_empty())?;
        self.ticket += 1;
        self.total = self.waiting.len();
        Some(Quest {
            ticket: self.ticket,
            folders: self.waiting.clone(),
            text: key.text.clone(),
            most: self.most,
            since: key.since,
            until: key.until,
            unread: key.unread,
            starred: key.starred,
            sender: key.sender.clone(),
        })
    }

    /// Un răspuns. False: era pentru altă căutare.
    fn take(&mut self, ticket: u64, folder: i64, result: Result<Hits, MailError>) -> bool {
        if ticket != self.ticket {
            return false;
        }
        self.waiting.retain(|id| *id != folder);
        match result {
            Ok(hits) => {
                let known: HashSet<i64> = self.ids.iter().copied().collect();
                self.ids.extend(hits.ids.into_iter().filter(|id| !known.contains(id)));
                if hits.more {
                    self.more.push(folder);
                }
            }
            // Dosarul a dispărut între timp, cu mesaje cu tot.
            Err(MailError::NoFolder(_) | MailError::Gone) => {}
            Err(e) => self.failed.push((folder, e)),
        }
        true
    }

    fn reach(&self) -> Reach {
        let stage = match self.waiting.len() {
            _ if self.covered.is_empty() => Stage::Off,
            0 => Stage::Done,
            left => Stage::Running { done: self.total.saturating_sub(left), total: self.total },
        };
        let idle = stage == Stage::Done;
        Reach { stage, more: idle && (self.beyond || !self.more.is_empty()), failed: self.failed.first().filter(|_| idle).map(|(id, _)| *id) }
    }
}

/// Are textul destul ca să merite întrebat serverul? Un cuvânt chinezesc are adesea un semn sau două.
fn is_enough(text: &str) -> bool {
    text.chars().filter(|c| c.is_alphanumeric()).count() >= LETTERS || text.contains(text::unspaced)
}

/// Ordinea în care se cercetează dosarele: unde e mai probabil, întâi.
fn ordered(mut folders: Vec<Folder>) -> Vec<Folder> {
    folders.sort_by_key(|f| match f.role {
        Role::Inbox => 0,
        Role::Archive => 1,
        Role::Sent => 2,
        _ => 3,
    });
    folders
}

/// La Gmail „Toate mesajele” le are pe toate, iar motorul caută doar acolo: etichetele lui ar fi căutate degeaba.
fn without_labels(mut folders: Vec<Folder>, is_gmail: impl Fn(i64) -> bool) -> Vec<Folder> {
    let whole: HashSet<i64> = folders.iter().filter(|f| f.role == Role::Archive && is_gmail(f.account_id)).map(|f| f.account_id).collect();
    folders.retain(|f| f.role == Role::Archive || !whole.contains(&f.account_id));
    folders
}

impl Window {
    /// Dosarele din care vine lista de acum, inclusiv când le cuprinde pe toate.
    pub(super) fn sources(&self) -> Vec<Folder> {
        if self.scope() != Scope::Everywhere {
            return self.viewed();
        }
        let chosen = self.filters.filter().accounts;
        let within = |f: &&Folder| !matches!(f.role, Role::Junk | Role::Trash) && (chosen.is_empty() || chosen.contains(&f.account_id));
        self.folders.borrow().iter().filter(within).cloned().collect()
    }

    /// Dosarele în care merită căutat acum pe server.
    fn sought(&self, key: &Filter) -> Vec<Folder> {
        let own = !self.is_wide() && matches!(self.sidebar.selected(), View::Drafts | View::Snoozed);
        if self.demo || own || !is_enough(&key.text) {
            return Vec::new();
        }
        let states = self.states.borrow();
        let ready = |f: &Folder| {
            let empty = f.synced && f.total == 0;
            // Inboxul unui cont nou abia se descarcă.
            let coming = f.role == Role::Inbox && !f.synced;
            !empty && !coming && !matches!(states.get(&f.account_id), Some(State::Failed(_)))
        };
        let accounts = self.accounts.borrow();
        // Și pe domenii proprii, conectate cu adresa serverului.
        let is_gmail = |id| accounts.iter().any(|a| a.id == id && a.settings.imap_host.eq_ignore_ascii_case("imap.gmail.com"));
        ordered(without_labels(self.sources().into_iter().filter(ready).collect(), is_gmail))
    }

    /// La fiecare listă refăcută: caută pe server pentru ea, dacă nu s-a căutat deja. Întoarce mesajele
    /// găsite până acum.
    pub(super) fn follow_search(self: &Rc<Self>, key: &Filter) -> Vec<i64> {
        let folders = self.sought(key);
        let mut seeking = self.seeking.borrow_mut();
        if seeking.key.as_ref() != Some(key) && seeking.restart(key) {
            self.send(Command::Search(Quest::default()));
        }
        // Un cont scos între timp nu mai răspunde.
        let known = self.folders.borrow();
        seeking.waiting.retain(|id| known.iter().any(|f| f.id == *id));
        if seeking.add(&folders) {
            seeking.stop_timer();
            seeking.timer = Some(glib::timeout_add_local_once(PAUSE, glib::clone!(#[weak(rename_to = this)] self, move || {
                this.seeking.borrow_mut().timer.take();
                this.ask_server();
            })));
        }
        seeking.ids.clone()
    }

    fn ask_server(self: &Rc<Self>) {
        let quest = self.seeking.borrow_mut().quest();
        if quest.is_some_and(|quest| !self.send(Command::Search(quest))) {
            self.seeking.borrow_mut().waiting.clear();
        }
        self.show_extra();
    }

    pub(super) fn found(self: &Rc<Self>, ticket: u64, folder: i64, result: Result<Hits, MailError>) {
        if self.seeking.borrow_mut().take(ticket, folder, result) {
            self.schedule_reload();
        }
    }

    pub(super) fn search_reach(&self) -> Reach {
        self.seeking.borrow().reach()
    }

    /// Ce scrie despre căutarea de pe server și, la o eroare, explicația ei.
    pub(super) fn search_note(&self, reach: Reach) -> (String, Option<String>) {
        if let Some(folder) = reach.failed {
            let account = self.folders.borrow().iter().find(|f| f.id == folder).map(|f| f.account_id);
            let accounts = self.accounts.borrow();
            let name = accounts.iter().find(|a| Some(a.id) == account).map_or("", |a| a.settings.name.as_str());
            let error = self.seeking.borrow().failed.first().map(|(_, e)| e.to_string());
            return (trf!("Căutarea pe server nu a mers la {name}", name = name), error);
        }
        let text = match reach.stage {
            Stage::Running { total: 1, .. } => tr!("Se caută și pe server…").to_owned(),
            Stage::Running { done, total } => trn!(
                total,
                "Se caută și pe server… {done} din {n} dosar",
                "Se caută și pe server… {done} din {n} dosare",
                "Se caută și pe server… {done} din {n} de dosare",
                done = text::number(done),
            ),
            Stage::Done | Stage::Off => tr!("S-a căutat și pe server").to_owned(),
        };
        (text, None)
    }

    /// Încă o sută de rezultate din dosarele care mai au, și dosarele la care nu s-a ajuns.
    pub(super) fn more_results(self: &Rc<Self>) {
        if !self.search_reach().more {
            return;
        }
        let key = self.seeking.borrow().key.clone();
        let folders = key.map(|key| self.sought(&key)).unwrap_or_default();
        self.seeking.borrow_mut().go_on(&folders);
        self.ask_server();
    }

    /// Caută din nou unde nu s-a putut.
    pub(super) fn retry_search(self: &Rc<Self>) {
        {
            let mut seeking = self.seeking.borrow_mut();
            let failed = std::mem::take(&mut seeking.failed);
            seeking.waiting.extend(failed.into_iter().map(|(id, _)| id));
        }
        self.ask_server();
        self.schedule_reload();
    }

    /// S-a ajuns la capătul listei: întâi mesajele de aici care nu au încăput, apoi cele de pe server.
    pub(super) fn go_further(self: &Rc<Self>) {
        let (loaded, most) = (self.loaded.get(), self.most.get().max(PAGE));
        if loaded >= most {
            self.most.set(most + PAGE);
            self.reload_messages();
            if self.loaded.get() > loaded {
                return;
            }
        }
        if self.list.sort.get() == Sort::Oldest {
            return; // la capăt sunt cele noi
        }
        if self.search_reach().stage == Stage::Off { self.load_older() } else { self.more_results() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> Filter {
        Filter { text: text.into(), ..Default::default() }
    }

    fn hits(ids: &[i64], more: bool) -> Result<Hits, MailError> {
        Ok(Hits { ids: ids.to_vec(), more })
    }

    fn folder(id: i64, account_id: i64, role: Role) -> Folder {
        Folder { id, account_id, role, name: String::new(), title: String::new(), unread: 0, total: 1, synced: true, more: false }
    }

    fn others(ids: std::ops::RangeInclusive<i64>) -> Vec<Folder> {
        ids.map(|id| folder(id, 1, Role::Other)).collect()
    }

    #[test]
    fn a_search_follows_its_folders() {
        let mut s = Seeking::default();
        assert_eq!(s.reach(), Reach::default());
        assert!(!s.restart(&key("fact")));
        assert!(s.add(&others(1..=3)));
        assert!(!s.add(&others(1..=3))); // aceeași listă nu întreabă din nou
        let first = s.quest().unwrap();
        assert_eq!((first.folders.as_slice(), first.most, first.text.as_str()), ([1, 2, 3].as_slice(), HITS, "fact"));
        assert!(s.take(first.ticket, 1, hits(&[10, 11], true)));
        assert_eq!(s.reach(), Reach { stage: Stage::Running { done: 1, total: 3 }, more: false, failed: None });

        // Un dosar apărut între timp nu le pierde pe cele fără răspuns.
        assert!(s.add(&others(1..=4)));
        let second = s.quest().unwrap();
        assert_eq!(second.folders, [2, 3, 4]);
        assert!(!s.take(first.ticket, 2, hits(&[99], false)));
        assert!(s.take(second.ticket, 2, hits(&[11, 12], false)));
        assert!(s.take(second.ticket, 3, Err(MailError::Network)));
        assert!(s.take(second.ticket, 4, Err(MailError::Gone)));
        assert_eq!(s.ids, [10, 11, 12]);
        assert_eq!(s.reach(), Reach { stage: Stage::Done, more: true, failed: Some(3) });
        assert_eq!(s.quest(), None);

        // Altă căutare o ia de la capăt, iar răspunsurile vechi nu mai contează.
        assert!(!s.restart(&key("factu")));
        assert!(!s.take(second.ticket, 2, hits(&[1], false)));
        assert_eq!((s.reach(), s.ids.len()), (Reach::default(), 0));
        s.add(&others(1..=1));
        assert!(s.restart(&key("")));
    }

    #[test]
    fn short_texts_stay_here() {
        for (text, enough) in [("", false), ("ab", false), ("a - b", false), ("abc", true), ("ană", true), ("発票", true), ("a b 1", true)] {
            assert_eq!(is_enough(text), enough, "{text}");
        }
    }

    #[test]
    fn gmail_labels_are_not_searched_again() {
        let mut all = vec![folder(1, 1, Role::Inbox), folder(2, 1, Role::Archive), folder(3, 2, Role::Inbox), folder(4, 2, Role::Archive)];
        all.extend(others(10..=59));
        let ids = |folders: Vec<Folder>| folders.into_iter().map(|f| f.id).collect::<Vec<_>>();
        assert_eq!(ids(without_labels(all.clone(), |id| id == 1)), [2, 3, 4]);
        // „Toate mesajele” ascuns din setările Gmail: rămân etichetele.
        all.retain(|f| f.id != 2);
        assert_eq!(without_labels(all.clone(), |id| id == 1).len(), all.len());
    }

    #[test]
    fn likely_folders_come_first() {
        let mut all = vec![folder(1, 1, Role::Sent), folder(2, 1, Role::Other), folder(3, 1, Role::Archive), folder(4, 1, Role::Inbox)];
        all.extend(others(10..=59));
        all.push(folder(100, 2, Role::Other));
        let all = ordered(all);
        assert_eq!(all.iter().take(5).map(|f| f.id).collect::<Vec<_>>(), [4, 3, 1, 2, 10]);

        // Un cont cu multe dosare se cercetează pe rând, dar până la capăt.
        let mut s = Seeking::default();
        s.restart(&key("fact"));
        s.add(&all);
        let first = s.quest().unwrap();
        assert_eq!((first.folders.len(), first.folders.last()), (FOLDERS + 1, Some(&100)));
        for id in first.folders {
            s.take(first.ticket, id, hits(&[], false));
        }
        assert!(s.reach().more && !s.add(&all));
        s.go_on(&all);
        let rest = s.quest().unwrap();
        assert_eq!((rest.folders.len(), rest.most), (all.len() - FOLDERS - 1, HITS));
        for id in rest.folders {
            s.take(rest.ticket, id, hits(&[], id == 59));
        }
        assert_eq!(s.reach(), Reach { stage: Stage::Done, more: true, failed: None });
        s.go_on(&all);
        let last = s.quest().unwrap();
        assert_eq!((last.folders.as_slice(), last.most), ([59].as_slice(), 2 * HITS));
        s.take(last.ticket, 59, hits(&[], false));
        assert!(!s.reach().more);
    }
}
