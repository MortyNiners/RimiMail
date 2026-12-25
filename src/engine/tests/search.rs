//! Căutarea pe server și mesajele vechi, cu serverul fals.

use tokio::sync::watch;

use super::*;

// --- serverul ---

/// Mărimea literalului cu care se termină rândul: „… {8}”.
pub fn literal(line: &str) -> Option<usize> {
    line.strip_suffix('}')?.rsplit_once('{')?.1.parse().ok()
}

/// Cuvintele unei comenzi SEARCH; cele dintre ghilimele și literalii, întregi.
pub fn tokens(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = command.strip_prefix("UID SEARCH").unwrap().trim_start();
    while !rest.is_empty() {
        let (token, after) = if let Some(quoted) = rest.strip_prefix('"') {
            let mut end = 0;
            while quoted.as_bytes()[end] != b'"' {
                end += if quoted.as_bytes()[end] == b'\\' { 2 } else { 1 };
            }
            (quoted[..end].replace("\\\"", "\"").replace("\\\\", "\\"), &quoted[end + 1..])
        } else if let Some(literal) = rest.strip_prefix('{') {
            let (size, text) = literal.split_once("}\r\n").unwrap();
            let size: usize = size.parse().unwrap();
            (text[..size].to_owned(), &text[size..])
        } else {
            let end = rest.find(' ').unwrap_or(rest.len());
            (rest[..end].to_owned(), &rest[end..])
        };
        out.push(token);
        rest = after.trim_start();
    }
    out
}

fn day(text: &str) -> (u32, u32, u32) {
    let parts: Vec<&str> = text.split('-').collect();
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = months.iter().position(|m| *m == parts[1]).unwrap() as u32 + 1;
    (parts[2].parse().unwrap(), month, parts[0].parse().unwrap())
}

/// Se potrivește mesajul cu toate condițiile?
pub fn matches(wanted: &[String], mail: &Mail, date: (u32, u32, u32)) -> bool {
    fn one<'a>(rest: &mut impl Iterator<Item = &'a String>, mail: &Mail, date: (u32, u32, u32)) -> bool {
        let has = |text: &str, word: &str| text.to_lowercase().contains(&word.to_lowercase());
        let mut word = || rest.next().unwrap().as_str();
        match word() {
            "OR" => {
                let (a, b) = (one(rest, mail, date), one(rest, mail, date));
                a || b
            }
            "ALL" => true,
            "CHARSET" => word() == "UTF-8",
            "UID" => {
                let (from, to) = word().split_once(':').unwrap();
                (from.parse().unwrap()..=to.parse().unwrap()).contains(&mail.uid)
            }
            key @ ("FROM" | "TO" | "SUBJECT") => has(&fields(&mail.raw, key), word()),
            "BODY" => has(mail.raw.split_once("\r\n\r\n").unwrap().1, word()),
            "X-GM-RAW" => word().split_whitespace().all(|word| has(&mail.raw, word)),
            "UNSEEN" => !mail.flags.contains("\\Seen"),
            "FLAGGED" => mail.flags.contains("\\Flagged"),
            "SINCE" => date >= day(word()),
            "BEFORE" => date < day(word()),
            other => panic!("condiție neașteptată: {other}"),
        }
    }
    let mut rest = wanted.iter().peekable();
    let mut all = true;
    while rest.peek().is_some() {
        all &= one(&mut rest, mail, date);
    }
    all
}

// --- motorul ---

type Answers = Vec<(i64, Result<Hits>)>;

impl Bench {
    /// Sarcina care caută, exact ca în aplicație, legată de serverul fals.
    pub(super) fn seeker(&self) {
        self.seeker_by(async |_, fake, _| connect(&fake).await);
    }

    pub(super) fn seeker_by(&self, connect: impl AsyncFn(Rc<Engine>, Shared, i64) -> Result<Session<DuplexStream>> + 'static) {
        let (quests, asked) = watch::channel(None);
        let (engine, fake, id) = (self.engine.clone(), self.fake.clone(), self.account.id);
        let task = tokio::task::spawn_local(async move {
            engine.seek(asked, async || connect(engine.clone(), fake.clone(), id).await).await;
        });
        self.engine.seekers.borrow_mut().insert(id, Seeker { quests, task: task.abort_handle() });
    }

    pub(super) fn quest(&self, ticket: u64, text: &str, folders: &[&str]) -> Quest {
        let folders = folders.iter().map(|name| self.folder(name)).collect();
        Quest { ticket, folders, text: text.into(), most: 100, ..Default::default() }
    }

    pub(super) async fn ask(&self, quest: Quest) -> Answers {
        self.drain();
        let (ticket, count) = (quest.ticket, quest.folders.len());
        self.engine.obey(Command::Search(quest));
        self.answers(ticket, count).await
    }

    async fn answers(&self, wanted: u64, count: usize) -> Answers {
        let mut all = Vec::new();
        while all.len() < count {
            let event = expect(&self.events, |e| matches!(e, Event::Found { .. })).await;
            let Event::Found { ticket, folder, result } = event else { unreachable!() };
            assert_eq!(ticket, wanted);
            all.push((folder, result));
        }
        all
    }

    /// Caută într-un singur dosar și întoarce subiectele găsite, cele mai noi primele, și dacă mai sunt.
    pub(super) async fn look(&self, ticket: u64, text: &str, folder: &str) -> (Vec<String>, bool) {
        let mut answers = self.ask(self.quest(ticket, text, &[folder])).await;
        let hits = answers.remove(0).1.unwrap();
        let store = self.store();
        (hits.ids.iter().map(|id| store.message(*id).unwrap().unwrap().header.subject).collect(), hits.more)
    }

    fn numbers(&self, folder: &str) -> (u32, u32) {
        let id = self.folder(folder);
        let folder = self.store().folders().unwrap().into_iter().find(|f| f.id == id).unwrap();
        (folder.unread, folder.total)
    }

    fn uids_here(&self, folder: &str) -> Vec<u32> {
        let id = self.folder(folder);
        let mut uids: Vec<u32> = self.store().flags(id).unwrap().into_keys().collect();
        uids.sort_unstable();
        uids
    }
}

/// `count` mesaje în fiecare dosar, cu subiectul „m<uid>”.
pub(super) fn filled(folders: &[&str], count: u32) -> Shared {
    let fake = Fake::new();
    for folder in folders {
        for uid in 1..=count {
            fake.borrow_mut().put(folder, uid, &[], mail("Ana <a@x.ro>", &format!("m{uid}"), &format!("text {uid}")));
        }
    }
    fake
}

fn rewrite(fake: &Shared, folder: &str, uid: u32, raw: String) {
    fake.borrow_mut().folders.get_mut(folder).unwrap().iter_mut().find(|m| m.uid == uid).unwrap().raw = raw;
}

#[tokio::test]
async fn old_mail_is_found_without_filling_the_gap() {
    local(async {
        let fake = filled(&["INBOX", "Casa"], 1200);
        rewrite(&fake, "INBOX", 5, mail("Mihai <m@x.ro>", "factura veche", "suma de plată"));
        rewrite(&fake, "Casa", 6, mail("Mihai <m@x.ro>", "altceva", "aici scrie factura"));
        let b = Bench::new(fake).nothing_ahead();
        b.visit(Vec::new()).await.unwrap();
        b.seeker();
        let before = (b.numbers("INBOX"), b.numbers("Casa"));
        assert_eq!(before, ((500, 1200), (1200, 1200))); // necititele din Inbox le spune serverul abia mai târziu

        let answers = b.ask(b.quest(1, "FACTURA", &["INBOX", "Casa"])).await;
        let ids: Vec<i64> = answers.iter().flat_map(|(_, r)| r.clone().unwrap().ids).collect();
        assert_eq!(ids.len(), 2);
        assert_eq!((b.numbers("INBOX"), b.numbers("Casa")), before);
        // Lista obișnuită rămâne cum era; cea căutată le arată și pe cele potrivite doar în conținut.
        assert_eq!((b.list().len(), b.within("Casa").len()), (500, 0));
        let filter = |found: &[i64]| Filter { scope: Scope::Everywhere, text: "factura".into(), found: found.to_vec(), ..Default::default() };
        let shown = |found: &[i64]| b.store().messages(&filter(found)).unwrap().into_iter().map(|m| m.header.uid).collect::<Vec<_>>();
        assert_eq!((shown(&[]), shown(&ids)), (vec![5], vec![6, 5]));

        // Sincronizările următoare nu descarcă ce e între ele și fereastră.
        b.fake.borrow_mut().log.clear();
        b.visit(vec![b.open("Casa")]).await.unwrap();
        b.visit(Vec::new()).await.unwrap();
        assert_eq!((b.uids_here("INBOX").len(), b.uids_here("Casa").len()), (500, 500));
        assert_eq!(b.uids_here("INBOX")[0], 701);
        assert_eq!((b.numbers("INBOX"), b.numbers("Casa")), before);
        // Căutarea nu a făcut din Casa un dosar vechi: ca la orice primă deschidere, vin puține rânduri.
        let lines: usize = b.fake.borrow().glimpses().iter().map(Vec::len).sum();
        assert!(lines <= 2 * GLIMPSES, "{lines}");
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
    })
    .await;
}

#[tokio::test]
async fn found_mail_joins_the_window() {
    local(async {
        let b = Bench::new(filled(&["Casa"], 700)).nothing_ahead();
        b.visit(Vec::new()).await.unwrap();
        b.visit(vec![b.open("Casa")]).await.unwrap();
        b.seeker();
        assert_eq!(b.look(1, "m150", "Casa").await, (vec!["m150".to_owned()], false));
        let casa = b.folder("Casa");
        assert_eq!((b.within("Casa").len(), b.store().strays(casa).unwrap().len()), (500, 1));
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap()[149].flags.insert("\\Seen".into());
        b.visit(vec![Request::Folder { id: casa, older: true }]).await.unwrap();
        let list = b.within("Casa");
        assert_eq!((list.len(), b.store().strays(casa).unwrap().len()), (700, 0));
        let found: Vec<bool> = list.iter().filter(|m| m.header.uid == 150).map(|m| m.header.flags.seen).collect();
        assert_eq!(found, [true]);
        assert_eq!(b.numbers("Casa"), (699, 700));
    })
    .await;
}

#[tokio::test]
async fn a_new_message_found_first_is_still_announced() {
    local(async {
        let b = Bench::new(two_mails());
        b.sync().await.unwrap();
        b.seeker();
        b.fake.borrow_mut().add(13, &[], mail("Mihai <m@example.com>", "nou", "x"));
        assert_eq!(b.look(1, "nou", INBOX).await.0, ["nou"]);
        b.drain();
        b.sync().await.unwrap();
        assert_eq!(b.announced(), [1]);
        assert_eq!(b.subjects(), ["nou", "factura", "vechi"]);
    })
    .await;
}

#[tokio::test]
async fn counts_do_not_move() {
    local(async {
        let b = Bench::new(filled(&["Casa"], 900)).nothing_ahead();
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap()[9].flags.insert("\\Seen".into());
        b.visit(Vec::new()).await.unwrap();
        b.visit(vec![b.open("Casa")]).await.unwrap();
        b.seeker();
        let before = b.numbers("Casa");
        assert_eq!(before, (899, 900));
        assert_eq!(b.look(1, "m10", "Casa").await.0.len(), 11); // și 100-109
        assert_eq!(b.look(2, "m11", "Casa").await.0.len(), 11);
        assert_eq!(b.numbers("Casa"), before);
        assert_eq!(b.store().forget_strays(now() + 10, 100).unwrap(), 22);
        assert_eq!(b.numbers("Casa"), before);
        assert_eq!(b.within("Casa").len(), 500);
    })
    .await;
}

#[tokio::test]
async fn letters_travel_as_literals() {
    local(async {
        let b = Bench::new(two_mails());
        b.sync().await.unwrap();
        b.seeker();
        b.fake.borrow_mut().add(5, &[], mail("Ana <a@x.ro>", "Factură \"nouă\"", "x"));
        let quest = Quest {
            since: Some(4_076_352_000), // 5 martie 2099
            until: Some(4_080_000_000),
            unread: true,
            sender: Some("a@x.ro".into()),
            ..b.quest(1, "factură - \"nou\\\r\n", &[INBOX])
        };
        b.ask(quest).await;
        let word = |text: &str| format!("OR OR OR FROM {text} TO {text} SUBJECT {text} BODY {text}");
        let asked = format!(
            "UID SEARCH CHARSET UTF-8 {} {} SINCE 4-Mar-2099 BEFORE 18-Apr-2099 UNSEEN FROM \"a@x.ro\"",
            word("{8}\r\nfactură"),
            word("\"nou\""),
        );
        assert!(b.fake.borrow().log.contains(&asked), "{asked}");
        assert_eq!(b.look(2, "FACTURĂ", INBOX).await.0, ["Factură \"nouă\""]);
        // Fără diacritice nu e nevoie de literali.
        assert_eq!(b.look(3, "a@x.ro", INBOX).await.0, ["Factură \"nouă\""]);
        assert!(b.fake.borrow().log.contains(&format!("UID SEARCH {}", word("\"a@x.ro\""))));

        // Gmail primește textul întreg, scris ca pe site.
        b.fake.borrow_mut().gmail = true;
        b.seeker();
        assert_eq!(b.look(4, "ana factură", INBOX).await.0, ["Factură \"nouă\""]);
        assert!(b.fake.borrow().log.contains(&"UID SEARCH CHARSET UTF-8 X-GM-RAW {12}\r\nana factură".to_owned()));
    })
    .await;
}

#[tokio::test]
async fn a_server_without_utf8_gets_plain_letters() {
    local(async {
        let b = Bench::new(two_mails());
        b.sync().await.unwrap();
        b.fake.borrow_mut().ascii_only = true;
        b.seeker();
        let searches = |b: &Bench| b.fake.borrow().count("UID SEARCH");
        assert_eq!(b.look(1, "factură", INBOX).await.0, ["factura"]);
        assert_eq!(searches(&b), 2);
        // De acum se știe, cât ține conexiunea.
        assert_eq!(b.look(2, "Facțură", INBOX).await.0, ["factura"]);
        assert_eq!((searches(&b), b.fake.borrow().count("LOGIN")), (3, 2));
        let answers = b.ask(b.quest(3, "фактура", &[INBOX])).await;
        assert!(matches!(&answers[0].1, Err(MailError::Refused(_))));
        // Un server doar ocupat nu își pierde diacriticele.
        b.fake.borrow_mut().ascii_only = false;
        b.seeker();
        b.fake.borrow_mut().refuse = Some(("UID SEARCH", "[UNAVAILABLE] ocupat"));
        let before = searches(&b);
        assert!(b.ask(b.quest(4, "factură", &[INBOX])).await[0].1.is_err());
        assert_eq!(searches(&b), before + 1);
    })
    .await;
}

#[tokio::test]
async fn a_limited_server_is_asked_in_pieces() {
    local(async {
        let b = Bench::new(filled(&[INBOX], 1700)).nothing_ahead();
        b.visit(Vec::new()).await.unwrap();
        b.fake.borrow_mut().message_limit = Some(600);
        b.seeker();
        assert_eq!(b.look(1, "m1", INBOX).await.0.len(), 100); // ajunge prima bucată
        assert_eq!(b.fake.borrow().count("UID SEARCH"), 1);
        b.fake.borrow_mut().log.clear();
        assert_eq!(b.look(2, "m55", INBOX).await, ([559, 558, 557, 556, 555, 554, 553, 552, 551, 550, 55].map(|n| format!("m{n}")).to_vec(), false));
        assert_eq!(b.fake.borrow().count("UID SEARCH"), 3);
        assert_eq!(b.fake.borrow().count("UID SEARCH UID 1:500 "), 1);

        // Nici verificarea mesajelor vechi nu ia un răspuns ciuntit drept ștergere.
        let inbox = b.folder(INBOX);
        for _ in 0..2 {
            b.visit(vec![Request::Folder { id: inbox, older: true }]).await.unwrap();
        }
        assert_eq!(b.uids_here(INBOX).len(), 1500);
        b.visit(Vec::new()).await.unwrap();
        assert_eq!(b.uids_here(INBOX).len(), 1500);
        b.fake.borrow_mut().inbox().retain(|m| m.uid != 300);
        b.visit(Vec::new()).await.unwrap();
        assert_eq!(b.uids_here(INBOX).len(), 1499);
        // Lipsesc mai multe decât poate confirma serverul dintr-o dată: rămân, nu se șterg pe ghicite.
        b.fake.borrow_mut().message_limit = Some(1);
        let mut session = b.session().await;
        session.open(INBOX).await.unwrap();
        assert!(matches!(session.existing(&[400, 401]).await, Err(e) if !e.is_temporary()));
    })
    .await;
}

#[tokio::test]
async fn more_results_go_further_back() {
    local(async {
        let b = Bench::new(filled(&["Casa"], 250));
        b.visit(Vec::new()).await.unwrap();
        b.seeker();
        let (first, more) = b.look(1, "text", "Casa").await;
        assert_eq!((first.len(), more, first[0].as_str(), first[99].as_str()), (100, true, "m250", "m151"));
        let answers = b.ask(Quest { most: 300, ..b.quest(2, "text", &["Casa"]) }).await;
        let hits = answers[0].1.clone().unwrap();
        assert_eq!((hits.ids.len(), hits.more), (250, false));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_new_search_replaces_the_old_one() {
    local(async {
        let b = Bench::new(two_mails());
        b.visit(Vec::new()).await.unwrap();
        b.seeker();
        b.fake.borrow_mut().slow_search = Duration::from_secs(60);
        b.engine.obey(Command::Search(b.quest(1, "vechi", &[INBOX, "Sent"])));
        while b.fake.borrow().count("UID SEARCH") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        b.fake.borrow_mut().slow_search = Duration::ZERO;
        b.drain();
        let began = tokio::time::Instant::now();
        b.engine.obey(Command::Search(b.quest(2, "fact", &[INBOX])));
        b.engine.obey(Command::Search(b.quest(3, "factura", &[INBOX])));
        let answers = b.answers(3, 1).await; // niciun răspuns pentru cele dinainte
        assert_eq!(answers[0].1.as_ref().unwrap().ids.len(), 1);
        assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
        let logins = b.fake.borrow().count("LOGIN");
        assert_eq!(logins, 3); // sincronizarea, căutarea lentă și cea nouă

        // Oprită, nu mai spune nimic.
        b.fake.borrow_mut().slow_search = Duration::from_secs(1);
        b.engine.obey(Command::Search(b.quest(4, "vechi", &[INBOX])));
        tokio::time::sleep(Duration::from_millis(500)).await;
        b.engine.obey(Command::Search(Quest::default()));
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(!b.drain().iter().any(|e| matches!(e, Event::Found { .. })));

        // Conexiunea nu rămâne deschisă degeaba.
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!b.engine.seekers.borrow()[&b.account.id].quests.is_closed());
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(b.engine.seekers.borrow()[&b.account.id].quests.is_closed());
    })
    .await;
}

#[tokio::test]
async fn every_folder_gets_one_answer() {
    local(async {
        const ALL: [&str; 4] = [INBOX, "Archive", "Trash", "Casa"];
        let b = Bench::new(filled(&ALL, 3));
        b.visit(Vec::new()).await.unwrap();
        let ids: Vec<i64> = ALL.iter().map(|name| b.folder(name)).collect();
        let good = |answers: &Answers| answers.iter().map(|(_, r)| r.is_ok()).collect::<Vec<_>>();
        let order = |answers: &Answers| answers.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        b.seeker();
        // Un dosar refuzat nu le oprește pe celelalte.
        b.fake.borrow_mut().refuse = Some(("SELECT \"Archive\"", "[CANNOT] nu"));
        let answers = b.ask(b.quest(1, "text", &ALL)).await;
        assert_eq!((order(&answers), good(&answers)), (ids.clone(), vec![true, false, true, true]));
        b.fake.borrow_mut().refuse = None;
        // O conexiune veche căzută se reface pe loc.
        for after in [false, true] {
            b.fake.borrow_mut().cut = Some(("UID SEARCH", after));
            assert_eq!(good(&b.ask(b.quest(2, "text", &ALL)).await), [true; 4]);
        }
        // Un dosar care nu mai e.
        let mut quest = b.quest(3, "text", &ALL);
        quest.folders.insert(0, 9999);
        assert_eq!(good(&b.ask(quest).await), [false, true, true, true, true]);
        // Parola nu mai e bună.
        b.engine.seekers.borrow_mut().clear();
        let (quests, asked) = watch::channel(None);
        let engine = b.engine.clone();
        let tries = Rc::new(Cell::new(0));
        let task = tokio::task::spawn_local(glib::clone!(#[strong] tries, async move {
            engine.seek(asked, async || { tries.set(tries.get() + 1); Err::<Session<DuplexStream>, _>(MailError::Auth) }).await;
        }));
        b.engine.seekers.borrow_mut().insert(b.account.id, Seeker { quests, task: task.abort_handle() });
        let answers = b.ask(b.quest(4, "text", &ALL)).await;
        assert!(answers.iter().all(|(_, r)| *r == Err(MailError::Auth)));
        assert_eq!((order(&answers), tries.get()), (ids, 1));
        // Nu a venit nimic în plus și nu s-a atins contul.
        assert!(!b.drain().iter().any(|e| matches!(e, Event::Found { .. } | Event::State(..))));
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
    })
    .await;
}

#[tokio::test]
async fn a_server_that_always_hangs_up_is_left_alone() {
    local(async {
        let b = Bench::new(filled(&["Casa", "Archive", "Trash", "Junk"], 3));
        b.visit(Vec::new()).await.unwrap();
        b.fake.borrow_mut().log.clear();
        b.seeker();
        let fake = b.fake.clone();
        // Fiecare conexiune cade la prima căutare.
        let cutter = tokio::task::spawn_local(async move {
            loop {
                fake.borrow_mut().cut = Some(("UID SEARCH", false));
                tokio::task::yield_now().await;
            }
        });
        let answers = b.ask(b.quest(1, "text", &["Casa", "Archive", "Trash", "Junk"])).await;
        cutter.abort();
        assert!(answers.iter().all(|(_, r)| *r == Err(MailError::Network)));
        assert_eq!(b.fake.borrow().count("LOGIN"), 2);
    })
    .await;
}

#[tokio::test]
async fn gmail_is_searched_in_all_mail_only() {
    local(async {
        const ALL: &str = "[Gmail]/Toate";
        let fake = Fake::new();
        {
            let mut f = fake.borrow_mut();
            f.gmail = true;
            f.attributes.insert(ALL.into(), "\\All");
            let raw = mail("Ana <a@x.ro>", "factura", "x");
            f.put(ALL, 50, &[], raw.clone());
            f.put(ALL, 51, &[], mail("Ana <a@x.ro>", "altceva", "factura e aici"));
            f.add(3, &[], raw);
        }
        let b = Bench::new(fake);
        b.visit(Vec::new()).await.unwrap();
        b.seeker();
        b.fake.borrow_mut().acted.clear();
        let answers = b.ask(b.quest(1, "factura", &[INBOX, ALL, "Sent"])).await;
        assert_eq!(answers.len(), 3);
        let searched: Vec<String> =
            b.fake.borrow().acted.iter().filter(|(_, c)| c.contains("X-GM-RAW \"factura\"")).map(|(at, _)| at.clone()).collect();
        assert_eq!(searched, [ALL]);
        // Copia din Inbox e cea care se arată, deși serverul a răspuns pentru cealaltă.
        let found: Vec<i64> = answers.into_iter().flat_map(|(_, r)| r.unwrap().ids).collect();
        let filter = Filter { scope: Scope::Everywhere, text: "zzz".into(), found, ..Default::default() };
        let mut shown: Vec<(String, Role)> = b.store().messages(&filter).unwrap().into_iter().map(|m| (m.header.subject, m.role)).collect();
        shown.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(shown, [("altceva".to_owned(), Role::Archive), ("factura".to_owned(), Role::Inbox)]);
    })
    .await;
}

#[tokio::test]
async fn renumbered_folder_keeps_pending_actions() {
    local(async {
        let b = Bench::new(filled(&["Casa"], 3)).nothing_ahead();
        for uid in 1..=3 {
            b.fake.borrow_mut().put("Junk", uid, &[], mail("Ion <i@x.ro>", &format!("j{uid}"), "x"));
        }
        b.visit(Vec::new()).await.unwrap();
        b.visit(vec![b.open("Casa")]).await.unwrap();
        b.seeker();
        let id = b.find("Casa", "m2");
        b.store().want(&[id], Mark::Flagged, true).unwrap();
        assert_eq!(b.look(1, "j2", "Junk").await.0, ["j2"]);
        for (folder, validity) in [("Casa", 77), ("Junk", 78)] {
            b.fake.borrow_mut().validities.insert(folder.into(), validity);
        }
        // Dosarul sincronizat rămâne neatins și se caută iar după sincronizare; cel văzut doar la
        // căutare se ia de la capăt.
        assert!(matches!(b.ask(b.quest(2, "m2", &["Casa"])).await[0].1, Err(MailError::Refused(_))));
        assert!(b.store().message(id).unwrap().unwrap().header.flags.flagged);
        assert_eq!(b.failures(), 0);
        assert_eq!(b.look(3, "j3", "Junk").await.0, ["j3"]);
        let junk = b.folder("Junk");
        assert_eq!(b.store().strays(junk).unwrap().len(), 1);
        // Un Inbox niciodată sincronizat așteaptă prima lui descărcare.
        let new = Bench::new(two_mails());
        new.store().folder(new.account.id, INBOX).unwrap();
        new.seeker();
        assert_eq!(new.look(1, "factura", INBOX).await, (vec![], false));
        new.sync().await.unwrap();
        assert_eq!((new.subjects().len(), new.announced()), (2, vec![]));
    })
    .await;
}

#[tokio::test]
async fn opening_found_mail() {
    local(async {
        let b = Bench::new(filled(&["Casa"], 600)).nothing_ahead();
        b.visit(Vec::new()).await.unwrap();
        b.seeker();
        let task = b.start();
        until(|| b.fake.borrow().count("IDLE") >= 2).await;
        for (ticket, text) in [(1, "m7"), (2, "m8")] {
            b.look(ticket, text, "Casa").await;
        }
        let casa = b.folder("Casa");
        let id = |uid: u32| b.store().by_uid(casa, &[uid]).unwrap()[0].id;
        let (opened, gone) = (id(7), id(8));
        // O căutare lentă nu ține pe loc deschiderea unui mesaj.
        b.fake.borrow_mut().slow_search = Duration::from_secs(60);
        b.engine.obey(Command::Search(b.quest(3, "text", &["Casa"])));
        until(|| b.fake.borrow().count("UID SEARCH") == 3).await;
        b.engine.obey(Command::LoadBody(opened));
        expect(&b.events, |e| *e == Event::Body(opened, Ok(()))).await;
        assert_eq!(b.store().body(opened).unwrap().unwrap().trim(), "text 7");
        // Șters între timp de pe telefon: pleacă și de aici, fără să se descarce dosarul.
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap().retain(|m| m.uid != 8);
        b.engine.obey(Command::LoadBody(gone));
        expect(&b.events, |e| *e == Event::Body(gone, Err(MailError::Gone))).await;
        until(|| b.store().message(gone).unwrap().is_none()).await;
        until(|| b.fake.borrow().count("IDLE") >= 3).await;
        assert_eq!(b.within("Casa").len(), 0);
        // Steaua și mutarea merg ca la oricare altul.
        b.store().want(&[opened], Mark::Flagged, true).unwrap();
        b.store().request_move(&[opened], Place::Archive, now()).unwrap();
        b.engine.obey(Command::Push);
        until(|| b.fake.borrow().places("m7") == ["Archive"]).await;
        assert!(b.fake.borrow().folders["Archive"][0].flags.contains("\\Flagged"));
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
        task.abort();
    })
    .await;
}

#[tokio::test]
async fn found_mail_is_checked_from_time_to_time() {
    local(async {
        let b = Bench::new(filled(&["Casa"], 600)).nothing_ahead();
        b.visit(Vec::new()).await.unwrap();
        b.visit(vec![b.open("Casa")]).await.unwrap();
        b.seeker();
        for (ticket, text) in [(1, "m90"), (2, "m91"), (3, "m92")] {
            b.look(ticket, text, "Casa").await;
        }
        let casa = b.folder("Casa");
        let state = |b: &Bench| {
            let mut all: Vec<(u32, bool)> = b.store().strays(casa).unwrap().into_iter().map(|(uid, f)| (uid, f.seen)).collect();
            all.sort_unstable();
            all
        };
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap().iter_mut().find(|m| m.uid == 91).unwrap().flags.insert("\\Seen".into());
        // Un server care tace nu dovedește nimic.
        b.fake.borrow_mut().silent = true;
        b.visit(vec![b.open("Casa")]).await.unwrap();
        assert_eq!(state(&b).len(), 3);
        b.fake.borrow_mut().silent = false;
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap().retain(|m| m.uid != 92);
        b.visit(vec![b.open("Casa")]).await.unwrap();
        assert_eq!(state(&b), [(90, false), (91, true)]);
        // Găsit din nou, un mesaj își aduce starea de acum.
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap().iter_mut().find(|m| m.uid == 90).unwrap().flags.insert("\\Seen".into());
        b.look(4, "m90", "Casa").await;
        assert_eq!(state(&b), [(90, true), (91, true)]);
    })
    .await;
}

#[tokio::test]
async fn older_starts_below_what_is_here() {
    local(async {
        let b = Bench::new(filled(&[INBOX], 700)).nothing_ahead();
        b.visit(Vec::new()).await.unwrap(); // 201..=700
        for upto in [1100, 1500, 1700] {
            let from = b.fake.borrow().uids(INBOX).last().unwrap() + 1;
            for uid in from..=upto {
                b.fake.borrow_mut().add(uid, &[], mail("Ana <a@x.ro>", &format!("m{uid}"), "x"));
            }
            b.visit(Vec::new()).await.unwrap();
        }
        let inbox = b.folder(INBOX);
        let more = |b: &Bench| b.store().folders().unwrap()[0].more;
        let depth = b.store().folder_state(inbox).unwrap().unwrap().depth;
        assert_eq!((b.uids_here(INBOX).len(), depth, more(&b)), (1500, DEPTH, true));
        // Un mesaj găsit mai jos nu încurcă socoteala.
        b.seeker();
        b.look(1, "m30", INBOX).await;
        b.fake.borrow_mut().log.clear();
        b.visit(vec![Request::Folder { id: inbox, older: true }]).await.unwrap();
        assert_eq!((b.uids_here(INBOX).len(), more(&b)), (1700, false));
        assert_eq!(b.fake.borrow().count("FETCH 1:201 (UID FLAGS)"), 1);
        assert_eq!(b.announced(), [0; 0]);

        // Un mesaj nou nu mai recitește tot ce s-a descărcat.
        b.fake.borrow_mut().log.clear();
        b.fake.borrow_mut().add(1701, &[], mail("Ana <a@x.ro>", "m1701", "x"));
        b.visit(Vec::new()).await.unwrap();
        assert_eq!(b.fake.borrow().count("FETCH 1202:*"), 1);
        assert!(!more(&b));

        // Multe șterse de aici: ce era mai vechi se poate cere în continuare.
        let b = Bench::new(filled(&["Casa"], 1800)).nothing_ahead();
        b.visit(Vec::new()).await.unwrap();
        let casa = b.folder("Casa");
        let ask = async |older| b.visit(vec![Request::Folder { id: casa, older }]).await.unwrap();
        ask(true).await; // 801..=1800
        assert_eq!(b.uids_here("Casa").len(), 1000);
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap().retain(|m| m.uid <= 1000 || m.uid > 1600);
        ask(false).await;
        let left = |b: &Bench| b.store().folders().unwrap().into_iter().find(|f| f.id == casa).unwrap().more;
        assert!(left(&b));
        for _ in 0..3 {
            ask(true).await;
        }
        assert_eq!((b.uids_here("Casa").len(), left(&b)), (1200, false));
    })
    .await;
}

#[tokio::test]
async fn older_mail_has_no_hole_after_a_deletion() {
    local(async {
        // Șterse în altă parte, dintre cele de aici: întâi puține, apoi mai multe decât au rămas de adus.
        for (count, gone, left) in [(1700, 801..=900, 1600), (1050, 551..=650, 950)] {
            let b = Bench::new(filled(&["Casa", INBOX], count)).nothing_ahead();
            b.visit(Vec::new()).await.unwrap();
            for name in ["Casa", INBOX] {
                let folder = b.folder(name);
                let task = b.start();
                let ask = async |older: bool| {
                    b.drain();
                    b.engine.obey(if older { Command::Older(folder) } else { Command::OpenFolder(folder) });
                    expect(&b.events, |e| matches!(e, Event::FolderSynced { folder: id, .. } if *id == folder)).await;
                };
                ask(false).await;
                ask(true).await;
                ask(false).await; // de acum, o vreme, cele vechi nu se mai verifică
                b.fake.borrow_mut().folders.get_mut(name).unwrap().retain(|m| !gone.contains(&m.uid));
                for _ in 0..3 {
                    ask(true).await;
                }
                until(|| b.uids_here(name).len() == left).await;
                assert_eq!(b.uids_here(name), b.fake.borrow().uids(name));
                task.abort();
            }
        }
    })
    .await;
}

#[tokio::test]
async fn signs_around_words_stay_here() {
    local(async {
        let b = Bench::new(two_mails());
        b.sync().await.unwrap();
        b.fake.borrow_mut().ascii_only = true;
        b.seeker();
        b.fake.borrow_mut().add(5, &[], mail("Ion Popescu <ion.p@x.ro>", "Oferta noua de iarna", "x"));
        for (n, text) in ["\"oferta noua\"", "„oferta” – noua", "Popescu,Ion", "(oferta)", "iarna?", "<ion.p@x.ro>"].iter().enumerate() {
            assert_eq!(b.look(n as u64 + 1, text, INBOX).await.0, ["Oferta noua de iarna"], "{text}");
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn another_network_gets_another_connection() {
    local(async {
        let b = Bench::new(two_mails());
        b.sync().await.unwrap();
        let (old, new) = (b.fake.clone(), two_mails());
        let first = Cell::new(true);
        b.seeker_by(async move |_, _, _| connect(if first.replace(false) { &old } else { &new }).await);
        b.look(1, "factura", INBOX).await;
        b.fake.borrow_mut().latency = Duration::from_secs(100_000);
        b.engine.obey(Command::Reconnect);
        let began = tokio::time::Instant::now();
        assert_eq!(b.look(2, "factura", INBOX).await.0, ["factura"]);
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    })
    .await;
}

#[tokio::test]
async fn found_stars_follow_the_server() {
    local(async {
        let b = Bench::new(filled(&["Casa", "Archive", "Trash"], 3)).nothing_ahead();
        for folder in b.fake.borrow_mut().folders.values_mut() {
            for m in folder.iter_mut().filter(|m| m.uid != 1) {
                m.flags.insert("\\Flagged".into());
            }
        }
        b.visit(Vec::new()).await.unwrap();
        b.seeker();
        for (ticket, name) in [(1, "Casa"), (2, "Archive"), (3, "Trash")] {
            assert!(!b.look(ticket, "text", name).await.0.is_empty());
        }
        let task = b.start();
        until(|| b.fake.borrow().count("IDLE") >= 2).await;
        {
            // Unul șters, unul fără stea, un dosar golit.
            let mut fake = b.fake.borrow_mut();
            fake.folders.get_mut("Casa").unwrap().retain(|m| m.uid != 3);
            fake.folders.get_mut("Archive").unwrap()[2].flags.clear();
            fake.folders.get_mut("Trash").unwrap().clear();
        }
        b.engine.ask_starred();
        let stars = |name: &str| {
            let folder = b.folder(name);
            let strays = b.store().strays(folder).unwrap();
            let mut stars: Vec<u32> = strays.into_iter().filter(|(_, f)| f.flagged).map(|(uid, _)| uid).collect();
            stars.sort_unstable();
            stars
        };
        until(|| stars("Casa") == [2] && stars("Archive") == [2] && stars("Trash").is_empty()).await;
        // Dosarele nu s-au descărcat pentru atât.
        let casa = b.folder("Casa");
        assert!(!b.store().folder_state(casa).unwrap().unwrap().synced);
        assert_eq!(b.uids_here("Casa").len(), 0);
        task.abort();
    })
    .await;
}

#[tokio::test]
async fn opening_a_folder_keeps_what_a_search_just_found() {
    local(async {
        let b = Bench::new(filled(&["Casa"], 600)).nothing_ahead();
        b.visit(Vec::new()).await.unwrap();
        let casa = b.folder("Casa");
        let mut session = b.session().await;
        let mut work = b.work(session.folders().await.unwrap());
        b.seeker();
        // SELECT-ul sincronizării primește răspuns abia după ce căutarea a terminat.
        b.fake.borrow_mut().latency = Duration::from_millis(300);
        let engine = b.engine.clone();
        let sync = tokio::task::spawn_local(async move { engine.sync(&mut session, &mut work, casa, false).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        b.fake.borrow_mut().latency = Duration::ZERO;
        assert_eq!(b.look(1, "m7", "Casa").await.0.len(), 11);
        assert!(!sync.is_finished());
        sync.await.unwrap().unwrap();
        let kept = b.store().strays(casa).unwrap().len();
        assert_eq!((kept, b.uids_here("Casa").len()), (11, 500));
    })
    .await;
}

/// Întâmplări la rând, apoi o conexiune nouă: ce e aici trebuie să fie exact ce e pe server.
#[tokio::test]
async fn any_history_ends_in_sync() {
    local(async {
        for seed in 1..=6_u64 {
            let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut dice = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            let name = if seed % 2 == 0 { "Casa" } else { INBOX };
            let b = Bench::new(filled(&["Casa", INBOX], 1300)).nothing_ahead();
            b.fake.borrow_mut().next_uid = 5000;
            b.visit(Vec::new()).await.unwrap();
            let folder = b.folder(name);
            b.visit(vec![b.open(name)]).await.unwrap();
            b.seeker();
            let mut task = b.start();
            until(|| b.fake.borrow().count("IDLE") >= 3).await;
            let mut story = Vec::new();
            for ticket in 1..=12 {
                let what = dice(8);
                story.push(what);
                match what {
                    0..=2 => {
                        b.drain();
                        b.engine.obey(if what < 2 { Command::Older(folder) } else { Command::OpenFolder(folder) });
                        expect(&b.events, |e| matches!(e, Event::FolderSynced { folder: f, .. } if *f == folder)).await;
                    }
                    3 => {
                        let mut fake = b.fake.borrow_mut();
                        for _ in 0..[1, 30, 700][dice(3) as usize] {
                            let uid = fake.next_uid;
                            fake.next_uid += 1;
                            fake.put(name, uid, &[], mail("Ana <a@x.ro>", &format!("m{uid}"), "x"));
                        }
                    }
                    4 => {
                        let from = dice(1300) as u32;
                        let gone = from..from + dice(150) as u32;
                        b.fake.borrow_mut().folders.get_mut(name).unwrap().retain(|m| !gone.contains(&m.uid));
                    }
                    5 => drop(b.ask(b.quest(ticket, &format!("m{}", 1 + dice(130)), &[name])).await),
                    6 => {
                        let uids: Vec<u32> = b.store().strays(folder).unwrap().into_keys().take(3).collect();
                        let ids: Vec<i64> = b.store().by_uid(folder, &uids).unwrap().iter().map(|m| m.id).collect();
                        b.store().want(&ids, Mark::Flagged, true).unwrap();
                        b.store().request_move(&ids[..ids.len().min(1)], Place::Archive, now()).unwrap();
                        b.engine.obey(Command::Push);
                    }
                    _ => {
                        for m in b.fake.borrow_mut().folders.get_mut(name).unwrap().iter_mut().filter(|m| m.uid % 97 == 3) {
                            m.flags.insert("\\Seen".into());
                        }
                        task.abort();
                        task = b.start();
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            task.abort();
            tokio::task::yield_now().await;
            for _ in 0..2 {
                b.visit(vec![b.open(name)]).await.unwrap();
            }
            let there: HashMap<u32, bool> = b.fake.borrow().folders[name].iter().map(|m| (m.uid, m.flags.contains("\\Seen"))).collect();
            let here = b.store().flags(folder).unwrap();
            let strays = b.store().strays(folder).unwrap();
            let lowest = here.keys().min().copied().unwrap_or(0);
            let missing: Vec<_> = there.keys().filter(|uid| **uid >= lowest && !here.contains_key(uid)).collect();
            let wrong: Vec<_> = here.iter().chain(&strays).filter(|(uid, f)| there.get(uid) != Some(&f.seen)).collect();
            assert!(missing.is_empty() && wrong.is_empty(), "{seed} {story:?}: {missing:?} {wrong:?}");
            let state = b.store().folders().unwrap().into_iter().find(|f| f.id == folder).unwrap();
            assert_eq!((state.more, state.total), (there.keys().any(|uid| *uid < lowest), there.len() as u32), "{seed} {story:?}");
            assert!(b.fake.borrow().wrong.is_empty());
        }
    })
    .await;
}
