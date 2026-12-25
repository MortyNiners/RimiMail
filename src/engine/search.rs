//! Căutarea pe server, pentru mesajele care nu s-au descărcat.
//!
//! Merge pe o conexiune a ei, deschisă la prima căutare și închisă după o vreme fără niciuna: o
//! căutare în conținut poate dura mult, iar un clic pe un mesaj nu așteaptă după ea. O căutare nouă o
//! înlocuiește pe cea veche. Aici nu se renunță niciodată la acțiunile utilizatorului: asta e treaba
//! sincronizării.
//!
//! Mesajele găsite se păstrează separat (tabelul `strays`), ca sincronizarea să nu descarce tot ce e
//! între ele și cele noi.

use tokio::sync::watch;

use super::*;

/// Cât rămâne deschisă conexiunea fără nicio căutare.
const KEPT: Duration = Duration::from_secs(90);
/// Cât se mai așteaptă o comandă începută pentru o căutare înlocuită. După aceea se renunță la conexiune.
const PATIENCE: Duration = Duration::from_secs(3);
/// Cât se păstrează un mesaj pe care nicio căutare nu l-a mai găsit.
const STRAY_AGE: i64 = 30 * 24 * 60 * 60;

/// O căutare în mai multe dosare, în ordinea dată.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Quest {
    pub ticket: u64,
    pub folders: Vec<i64>,
    pub text: String,
    /// Câte mesaje se aduc cel mult din fiecare dosar, cele mai noi.
    pub most: usize,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub unread: bool,
    pub starred: bool,
    pub sender: Option<String>,
}

/// Ce s-a găsit într-un dosar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hits {
    /// Cu tot cu copiile lor din alte dosare.
    pub ids: Vec<i64>,
    /// Pe server se potrivesc și altele, mai vechi.
    pub more: bool,
}

type Quests = watch::Receiver<Option<Rc<Quest>>>;

/// Sarcina care caută într-un cont.
pub(super) struct Seeker {
    pub(super) quests: watch::Sender<Option<Rc<Quest>>>,
    pub(super) task: AbortHandle,
}

impl Drop for Seeker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn renumbered() -> MailError {
    MailError::Refused(tr!("Dosarul s-a schimbat pe server între timp. Încearcă din nou.").into())
}

impl Engine {
    /// Împarte căutarea pe conturi, care caută în același timp.
    pub(super) fn ask_search(self: &Rc<Self>, quest: Quest) {
        let mut own: HashMap<i64, Vec<i64>> = HashMap::new();
        for id in &quest.folders {
            let folder = self.store.borrow().folder_state(*id).ok().flatten();
            match folder {
                Some(folder) => own.entry(folder.account_id).or_default().push(*id),
                None => self.answer(&quest, *id, Err(MailError::NoFolder(Place::Folder(*id)))),
            }
        }
        for (account, seeker) in &*self.seekers.borrow() {
            if !own.contains_key(account) {
                seeker.quests.send_if_modified(|known| known.take().is_some());
            }
        }
        for (account, folders) in own {
            let quest = Rc::new(Quest { folders, ..quest.clone() });
            let asked = |seeker: &Seeker| seeker.quests.send(Some(quest.clone())).is_ok();
            // Sarcina se termină odată cu conexiunea ei.
            if !self.seekers.borrow().get(&account).is_some_and(asked) {
                self.start_seeker(account, quest);
            }
        }
    }

    fn start_seeker(self: &Rc<Self>, id: i64, quest: Rc<Quest>) {
        let (quests, asked) = watch::channel(None);
        let _ = quests.send(Some(quest));
        let this = self.clone();
        let task = tokio::task::spawn_local(async move {
            this.seek(asked, async || this.connect(id).await).await;
        });
        self.seekers.borrow_mut().insert(id, Seeker { quests, task: task.abort_handle() });
    }

    fn answer(&self, quest: &Quest, folder: i64, result: Result<Hits>) {
        self.emit(Event::Found { ticket: quest.ticket, folder, result });
    }

    /// Caută ce i se cere, până când nu i se mai cere nimic o vreme.
    pub(super) async fn seek<S: Io>(&self, mut quests: Quests, connect: impl AsyncFn() -> Result<Session<S>>) {
        let mut session = None;
        let mut network = self.network.get();
        while let Ok(Ok(())) = tokio::time::timeout(KEPT, quests.changed()).await {
            if network != self.network.get() {
                // Ar tăcea până la limita de timp.
                network = self.network.get();
                session = None;
            }
            let quest = quests.borrow_and_update().clone();
            if let Some(quest) = quest {
                self.follow(&mut session, &quest, &quests, &connect).await;
            }
        }
    }

    /// Răspunde o dată pentru fiecare dosar, sau deloc de când căutarea a fost înlocuită.
    async fn follow<S: Io>(
        &self,
        session: &mut Option<Session<S>>,
        quest: &Quest,
        quests: &Quests,
        connect: &impl AsyncFn() -> Result<Session<S>>,
    ) {
        /// După atâtea conexiuni noi căzute la rând, nu mai e vina unui dosar.
        const BREAKS: usize = 2;
        let replaced = || quests.has_changed().unwrap_or(true);
        let mut left: VecDeque<i64> = quest.folders.iter().copied().collect();
        // Dosarele ale căror mesaje sunt și în cel cercetat.
        let mut covered: Option<Vec<i64>> = None;
        let mut breaks = 0;
        while let Some(folder) = left.front().copied() {
            if replaced() {
                return;
            }
            let reused = session.is_some();
            if !reused {
                let error = match connect().await {
                    Ok(new) => {
                        *session = Some(new);
                        None
                    }
                    Err(e) => Some(e),
                };
                if replaced() {
                    return;
                }
                if let Some(e) = error {
                    let rest = left.into_iter().chain(covered.unwrap_or_default());
                    rest.for_each(|folder| self.answer(quest, folder, Err(e.clone())));
                    return;
                }
            }
            let Some(open) = session.as_mut() else { return };
            if covered.is_none() {
                covered = Some(if open.is_gmail() { self.keep_all_mail(&mut left) } else { Vec::new() });
                if left.front() != Some(&folder) {
                    continue;
                }
            }
            let abandoned = async {
                // Copia știe ce s-a văzut deja, dar nu ascunde schimbarea de `quests`.
                let _ = quests.clone().changed().await;
                tokio::time::sleep(PATIENCE).await;
            };
            let result = tokio::select! {
                result = self.seek_in(open, quest, folder) => result,
                () = abandoned => {
                    *session = None;
                    return;
                }
            };
            let lost = result == Err(MailError::Network);
            if lost {
                *session = None;
            }
            if replaced() {
                return;
            }
            if lost && reused {
                continue; // poate serverul închisese de mult conexiunea; încă o dată, pe una nouă
            }
            left.pop_front();
            self.answer(quest, folder, result);
            breaks = if lost { breaks + 1 } else { 0 };
            if breaks == BREAKS {
                break;
            }
        }
        let (left, covered) = (left.into_iter(), covered.unwrap_or_default().into_iter());
        left.for_each(|folder| self.answer(quest, folder, Err(MailError::Network)));
        covered.for_each(|folder| self.answer(quest, folder, Ok(Hits::default())));
    }

    /// La Gmail „Toate mesajele” le are pe toate, deci ajunge acela. Întoarce dosarele scoase. Dacă
    /// utilizatorul l-a ascuns din setările Gmail, se caută în fiecare.
    fn keep_all_mail(&self, folders: &mut VecDeque<i64>) -> Vec<i64> {
        let store = self.store.borrow();
        let is_all = |id: &i64| store.folder_state(*id).ok().flatten().is_some_and(|f| f.role == Role::Archive);
        let Some(all) = folders.iter().copied().find(is_all) else { return Vec::new() };
        let others = folders.iter().copied().filter(|id| *id != all).collect();
        *folders = VecDeque::from([all]);
        others
    }

    async fn seek_in<S: Io>(&self, session: &mut Session<S>, quest: &Quest, id: i64) -> Result<Hits> {
        let folder = self.store.borrow().folder_state(id)?.ok_or(MailError::NoFolder(Place::Folder(id)))?;
        // Prima descărcare a Inboxului e a sincronizării: de la ea se știe ce mesaj e nou.
        if folder.role == Role::Inbox && folder.uid_validity.is_none() {
            return Ok(Hits::default());
        }
        let mailbox = session.open(&folder.name).await?;
        let validity = mailbox.uid_validity.ok_or(MailError::Network)?;
        if folder.uid_validity.is_some_and(|known| known != validity) && !self.store.borrow_mut().forget_found(id)? {
            // Mesajele de aici au alte numere pe server. Le pune în ordine sincronizarea, apoi se poate căuta.
            if folder.synced {
                self.ask(folder.account_id, Request::Folder { id, older: false });
            }
            return Err(renumbered());
        }
        if mailbox.exists == 0 {
            return Ok(Hits::default());
        }
        let query = imap::Query {
            text: &quest.text,
            since: quest.since,
            until: quest.until,
            unread: quest.unread,
            starred: quest.starred,
            sender: quest.sender.as_deref(),
        };
        let (uids, more) = session.search(&query, quest.most).await?;
        let known = self.store.borrow().known_uids(id, &uids)?;
        let strays = self.store.borrow().strays(id)?;
        let new: Vec<u32> = uids.iter().copied().filter(|uid| !known.contains(uid)).collect();
        for batch in new.chunks(BATCH) {
            // Cele pe care serverul nu le poate citi lipsesc, ca din orice listă.
            let (headers, _) = session.headers(batch).await?;
            if !self.store.borrow_mut().insert_found(id, validity, &headers, now())? {
                return Err(renumbered());
            }
        }
        // Starea celorlalte o ține la zi sincronizarea.
        let again: Vec<u32> = uids.iter().copied().filter(|uid| strays.contains_key(uid)).collect();
        if !again.is_empty() {
            let flags = session.flags_of(&again).await?;
            self.store.borrow_mut().refresh_strays(id, &flags, now())?;
        }
        Ok(Hits { ids: self.store.borrow().found_ids(id, &uids)?, more })
    }

    // --- mesajele găsite altădată ---

    /// Aduce la zi mesajele găsite care nu sunt în `remote`, adică acolo unde ajunge sincronizarea.
    /// `speaks`: serverul chiar a spus ce e în dosar. Întoarce dacă erau.
    pub(super) async fn check_strays<S: Io>(&self, session: &mut Session<S>, id: i64, remote: &[(u32, Flags)], speaks: bool) -> Result<bool> {
        let mut strays = self.store.borrow().strays(id)?;
        for (uid, _) in remote {
            strays.remove(uid);
        }
        if strays.is_empty() {
            return Ok(false);
        }
        let uids: Vec<u32> = strays.keys().copied().collect();
        let there = match session.flags_of(&uids).await {
            Ok(there) => there,
            Err(e) if e.is_temporary() => return Err(e),
            Err(e) => {
                eprintln!("verificarea mesajelor găsite: {e}");
                return Ok(true);
            }
        };
        let mut diff = Diff::new(&strays, &there, true);
        if !diff.removed.is_empty() {
            // Doar o a doua întrebare dovedește o ștergere, și doar de la un server care spune ceva.
            let left = match session.existing(&diff.removed).await {
                Err(e) if e.is_temporary() => return Err(e),
                left => left.ok().filter(|left| speaks || !left.is_empty() || !there.is_empty()),
            };
            diff.removed.retain(|uid| left.as_ref().is_some_and(|left| !left.contains(uid)));
        }
        if !diff.changed.is_empty() || !diff.removed.is_empty() {
            self.store.borrow_mut().apply_changes(id, &diff.changed, &diff.removed)?;
            self.emit(Event::MessagesChanged);
        }
        Ok(true)
    }

    /// Cele cu stea se văd în „Cu stea” chiar dacă dosarul lor nu se deschide și nu se sincronizează niciodată.
    pub(super) async fn check_starred<S: Io>(&self, session: &mut Session<S>, work: &mut Work, id: i64) -> Result<()> {
        let Some(folder) = self.store.borrow().folder_state(id)? else { return Ok(()) };
        let mailbox = self.reopen(session, work, &folder).await?;
        // Un mesaj care sigur e acolo arată că serverul răspunde cu adevărat.
        let speaks = mailbox.exists == 0 || !session.recent_flags(mailbox.exists, 1).await?.is_empty();
        self.check_strays(session, id, &[], speaks).await?;
        Ok(())
    }

    pub(super) fn ask_starred(&self) {
        let folders = self.store.borrow().starred_strays();
        match folders {
            Ok(folders) => folders.into_iter().for_each(|(account, id)| {
                self.ask(account, Request::Starred(id));
            }),
            Err(e) => eprintln!("mesajele cu stea: {e}"),
        }
    }

    /// Uită mesajele găsite demult, câte puține, ca interfața să nu aștepte după baza de date.
    pub(super) async fn forget_strays(&self) {
        const SOME: usize = 25;
        loop {
            let gone = self.store.borrow_mut().forget_strays(now() - STRAY_AGE, SOME);
            match gone {
                Ok(SOME) => tokio::time::sleep(Duration::from_millis(200)).await,
                Ok(_) => return,
                Err(e) => return eprintln!("mesajele găsite demult: {e}"),
            }
        }
    }
}
