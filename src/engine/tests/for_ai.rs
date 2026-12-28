//! Mesajele cerute de un program de AI: vin după tot ce vrea utilizatorul și nu lasă urme.

use super::*;

/// Cererile de conținut de până acum: uid-ul și comanda.
fn asked(b: &Bench) -> Vec<(u32, String)> {
    let fake = b.fake.borrow();
    let contents = fake.log.iter().filter(|c| c.contains("BODY.PEEK[]"));
    contents.map(|c| (uids_of(c.split(' ').nth(2).unwrap())[0], c.clone())).collect()
}

fn answers(events: &[Event]) -> Vec<(i64, AiAnswer)> {
    events.iter().filter_map(|e| if let Event::NotForAi(id, why) = e { Some((*id, *why)) } else { None }).collect()
}

fn bodies(events: &[Event], id: i64) -> usize {
    events.iter().filter(|e| **e == Event::Body(id, Ok(()))).count()
}

fn arrived(events: &[Event], id: i64) -> bool {
    events.iter().any(|e| matches!(e, Event::Contents(ids) if ids.contains(&id)))
}

/// Un cont care nu aduce singur nimic, cu dosarul „Casa” deschis o dată.
async fn quiet() -> Bench {
    let fake = long_inbox();
    fake.borrow_mut().put("Casa", 900, &[], long_html("lung", 700_000));
    fake.borrow_mut().put("Casa", 901, &[], heavy("plan", 900_000));
    let b = Bench::new(fake).nothing_ahead();
    b.visit(Vec::new()).await.unwrap();
    b.visit(vec![b.open("Casa")]).await.unwrap();
    b.drain();
    b.fake.borrow_mut().log.clear();
    b
}

#[tokio::test]
async fn the_user_always_goes_first() {
    local(async {
        let b = quiet().await;
        let (long, other) = (b.find("Casa", "lung"), b.find("Casa", "c7"));
        // Cerut primul, vine ultimul.
        let user = [b.id("m3"), b.id("m4")].map(Request::Body);
        let mut all = vec![Request::ForAi(long), Request::ForAi(other)];
        all.extend(user);
        all.extend([b.open("Casa"), Request::SaveSent(b.copy())]);
        b.visit(all).await.unwrap();
        let uids: Vec<u32> = asked(&b).into_iter().map(|(uid, _)| uid).collect();
        assert_eq!((&uids[..3], *uids.last().unwrap()), (&[4, 3, 900][..], 7), "{uids:?}");
        let log = b.fake.borrow().log.clone();
        let ai = log.iter().position(|c| c.starts_with("UID FETCH 900 ")).unwrap();
        assert!(log.iter().position(|c| c.starts_with("APPEND")).unwrap() < ai);
        assert_eq!([long, other].map(|id| b.store().held(id).unwrap()), [Held::Whole; 2]);

        // Un clic sosit între bucăți așteaptă cel mult una.
        b.store().forget_ahead(i64::MAX, (0, 0), 500).unwrap();
        b.fake.borrow_mut().log.clear();
        let (requests, rx) = async_channel::unbounded();
        requests.try_send(Request::ForAi(long)).unwrap();
        let (send, click) = (requests.clone(), b.find("Casa", "c9"));
        b.fake.borrow_mut().at_ahead = Some(Box::new(move || send.try_send(Request::Body(click)).unwrap()));
        let session = b.session().await;
        tokio::select! {
            end = b.engine.serve(session, b.account.id, &rx) => panic!("{:?}", end.map(|_| ())),
            () = until(|| b.store().held(long).unwrap() == Held::Whole && b.fake.borrow().count("IDLE") > 0) => {}
        }
        let log = asked(&b);
        assert!(log[0].0 == 900 && is_click(&log[1].1) && log[1].0 == 9, "{log:?}");
        assert!(log[2..].len() >= 2 && log[2..].iter().all(|(uid, c)| *uid == 900 && is_rest(c)), "{log:?}");
        assert!(b.store().content(long).unwrap().unwrap().html.unwrap().contains("Sfarsit"));
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
    })
    .await;
}

/// Ce se pregătește pentru cititor trece înainte, iar lista își primește tot ce a cerut.
#[tokio::test]
async fn the_reader_and_the_list_keep_their_queues() {
    local(async {
        let b = quiet().await;
        b.engine.deaf.borrow_mut().clear();
        let near = b.find("Casa", "c50");
        let shown: Vec<i64> = (100..112).map(|uid| b.find("Casa", &format!("c{uid}"))).collect();
        let (big, wanted) = (b.find("Casa", "plan"), b.find("Casa", "c105"));
        b.visit(vec![
            Request::ForAi(wanted),
            Request::Ahead(shown.clone(), Why::Shown),
            Request::Ahead(vec![near], Why::Near),
            Request::Body(big),
        ])
        .await
        .unwrap();
        let log = asked(&b);
        let first = |uid: u32| log.iter().position(|(_, c)| uids_of(c.split(' ').nth(2).unwrap()).contains(&uid)).unwrap();
        let rest = log.iter().rposition(|(uid, c)| *uid == 901 && is_rest(c)).unwrap();
        assert!(rest < first(105) && first(50) < first(105), "{log:?}");
        assert!(shown.iter().chain([&near]).all(|id| b.store().held(*id).unwrap() == Held::Whole));
        assert_eq!(bodies(&b.drain(), big), 2);
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
    })
    .await;
}

/// Multe cereri din alt dosar nu țin INBOX-ul pe loc.
#[tokio::test]
async fn the_inbox_stays_fresh_meanwhile() {
    local(async {
        let b = quiet().await;
        let ids: Vec<i64> = (1..=20).map(|uid| b.find("Casa", &format!("c{uid}"))).collect();
        b.visit(ids.iter().map(|id| Request::ForAi(*id)).collect()).await.unwrap();
        assert!(ids.iter().all(|id| b.store().held(*id).unwrap() == Held::Whole));
        let log = b.fake.borrow().log.clone();
        let mut run = 0;
        for c in &log {
            run = if c.starts_with("SELECT \"INBOX\"") { 0 } else { run + usize::from(c.contains("BODY.PEEK[]")) };
            assert!(run <= GLIMPSE_STAY, "{log:?}");
        }
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
    })
    .await;
}

#[tokio::test]
async fn nothing_looks_opened() {
    local(async {
        let b = quiet().await;
        let task = b.start();
        expect(&b.events, ready).await;
        let ids = [b.id("m5"), b.find("Casa", "lung"), b.find("Casa", "plan")];
        for id in ids {
            b.engine.obey(Command::LoadForAi(id));
            expect(&b.events, |e| arrived(std::slice::from_ref(e), id)).await;
        }
        until(|| b.fake.borrow().log.last().is_some_and(|c| c == "IDLE")).await;
        // Din cel cu fișiere vine doar textul; fișierele, la deschidere.
        assert_eq!(ids.map(|id| b.store().held(id).unwrap()), [Held::Whole, Held::Whole, Held::Start]);
        assert_eq!(b.store().content(ids[2]).unwrap().unwrap().text, "Vezi planul.");
        assert_eq!(b.store().message(ids[0]).unwrap().unwrap().preview, "rândul 5");
        for id in ids {
            let flags = b.store().message(id).unwrap().unwrap().header.flags;
            assert_eq!(flags, NONE);
        }
        assert_eq!(b.fake.borrow().count("UID STORE"), 0);
        // A doua oară nu se mai cere nimic.
        let before = asked(&b).len();
        b.engine.obey(Command::LoadForAi(ids[0]));
        until(|| b.fake.borrow().count("IDLE") >= 3).await;
        assert_eq!(asked(&b).len(), before);
        // Nici un răspuns pentru cititor, iar conținutul se uită ca orice altceva adus din timp.
        let events = b.drain();
        assert!(!events.iter().any(|e| matches!(e, Event::Body(..))) && answers(&events).is_empty(), "{events:?}");
        assert_eq!(b.store().forget_ahead(i64::MAX, (0, 0), 500).unwrap(), 3);
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
        task.abort();
    })
    .await;
}

/// Utilizatorul deschide chiar mesajul acela: înainte, în timpul descărcării sau după.
#[tokio::test]
async fn a_message_opened_meanwhile_stays_opened() {
    local(async {
        for subject in ["lung", "plan", "c7"] {
            for moment in ["înainte", "între", "după"] {
                let case = format!("{subject}, {moment}");
                let b = quiet().await;
                let id = b.find("Casa", subject);
                let (requests, rx) = async_channel::unbounded();
                let send = requests.clone();
                match moment {
                    "înainte" => [Request::ForAi(id), Request::Body(id)].into_iter().for_each(|r| send.try_send(r).unwrap()),
                    "între" => {
                        requests.try_send(Request::ForAi(id)).unwrap();
                        b.fake.borrow_mut().at_ahead = Some(Box::new(move || send.try_send(Request::Body(id)).unwrap()));
                    }
                    _ => {
                        b.visit(vec![Request::ForAi(id)]).await.unwrap();
                        assert!(b.store().held(id).unwrap() != Held::Nothing, "{case}");
                        b.fake.borrow_mut().log.clear();
                        send.try_send(Request::Body(id)).unwrap();
                    }
                }
                let session = b.session().await;
                tokio::select! {
                    end = b.engine.serve(session, b.account.id, &rx) => panic!("{:?}", end.map(|_| ())),
                    () = until(|| b.store().held(id).unwrap() == Held::Whole && b.fake.borrow().count("IDLE") > 0) => {}
                }
                let events = b.drain();
                // Cel cu fișiere are două răspunsuri când îl aduce clicul; textul adus deja nu mai vine o dată.
                let wanted = if case == "plan, înainte" { 2 } else { 1 };
                assert_eq!(bodies(&events, id), wanted, "{case}: {events:?}");
                assert!(answers(&events).is_empty(), "{case}");
                assert!(!b.store().needs_refresh(id).unwrap(), "{case}");
                assert_eq!(b.store().forget_ahead(i64::MAX, (0, 0), 500).unwrap(), 0, "{case}");
                let content = b.store().content(id).unwrap().unwrap();
                assert_eq!((content.partial, content.parts.len()), (false, if subject == "plan" { 2 } else { 0 }), "{case}");
                // Ce adusese programul de AI nu se mai descarcă o dată. Doar dintr-un mesaj cu fișiere, din care
                // se păstrase textul, începutul se cere din nou, ca la orice conținut adus din timp.
                let starts = asked(&b).iter().filter(|(_, c)| c.contains("PEEK[]<0.")).count();
                let wanted = match (subject, moment) {
                    ("plan", "între") => 2,
                    ("lung" | "c7", "după") => 0,
                    _ => 1,
                };
                assert_eq!(starts, wanted, "{case}: {:?}", asked(&b));
                assert_eq!(b.fake.borrow().wrong, [""; 0]);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn offline_is_refused_at_once() {
    local(async {
        for reason in ["[UNAVAILABLE] oprit", "[AUTHENTICATIONFAILED] parola"] {
            let b = quiet().await;
            let id = b.id("m5");
            b.fake.borrow_mut().refuse = Some(("LOGIN", reason));
            let task = b.start();
            expect(&b.events, failed).await;
            let began = Instant::now();
            b.engine.obey(Command::LoadForAi(id));
            expect(&b.events, |e| *e == Event::NotForAi(id, AiAnswer::Refused)).await;
            assert!(began.elapsed() < Duration::from_millis(500), "{:?}", began.elapsed());
            // Nu grăbește conectarea și nu rămâne pentru mai târziu.
            assert_eq!(b.fake.borrow().count("LOGIN"), 1);
            task.abort();
        }
    })
    .await;
}

/// O conexiune căzută la mijloc: un singur răspuns, fără încă o încercare, iar cererile utilizatorului rămân.
#[tokio::test]
async fn a_lost_connection_is_answered_once() {
    local(async {
        let b = quiet().await;
        let (long, kept) = (b.find("Casa", "lung"), b.find("Casa", "c7"));
        b.fake.borrow_mut().cut = Some(("UID FETCH 900 (UID BODY.PEEK[]<", false));
        let task = b.start();
        b.engine.obey(Command::LoadForAi(long));
        expect(&b.events, |e| *e == Event::NotForAi(long, AiAnswer::Refused)).await;
        expect(&b.events, failed).await;
        let before = asked(&b).len();
        b.engine.obey(Command::Refresh);
        expect(&b.events, ready).await;
        b.engine.obey(Command::LoadForAi(kept));
        expect(&b.events, |e| arrived(std::slice::from_ref(e), kept)).await;
        assert_eq!(asked(&b)[before..].iter().map(|(uid, _)| *uid).collect::<Vec<_>>(), [7]);
        assert_eq!(b.store().held(long).unwrap(), Held::Nothing);
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
        task.abort();
    })
    .await;
}

#[tokio::test]
async fn a_refusal_does_not_break_the_connection() {
    local(async {
        let b = quiet().await;
        let id = b.id("m5");
        b.fake.borrow_mut().refuse = Some(("UID FETCH 5 ", "[UNAVAILABLE] ocupat"));
        b.visit(vec![Request::ForAi(id)]).await.unwrap();
        assert_eq!(answers(&b.drain()), [(id, AiAnswer::Refused)]);
        assert_eq!(b.fake.borrow().count("LOGIN"), 1);
    })
    .await;
}

#[tokio::test]
async fn a_message_gone_meanwhile_says_so() {
    local(async {
        let b = quiet().await;
        let task = b.start();
        expect(&b.events, ready).await;
        let id = b.find("Casa", "c7");
        b.fake.borrow_mut().folders.get_mut("Casa").unwrap().retain(|m| m.uid != 7);
        b.engine.obey(Command::LoadForAi(id));
        expect(&b.events, |e| *e == Event::NotForAi(id, AiAnswer::Gone)).await;
        // Pleacă și din listă, ca la un clic.
        until(|| b.store().message(id).unwrap().is_none()).await;
        b.engine.obey(Command::LoadForAi(id));
        expect(&b.events, |e| *e == Event::NotForAi(id, AiAnswer::Gone)).await;
        task.abort();
    })
    .await;
}

#[tokio::test]
async fn saving_mode_brings_nothing() {
    local(async {
        let b = quiet().await;
        let task = b.start();
        expect(&b.events, ready).await;
        let id = b.id("m5");
        b.engine.obey(Command::Thrift(true));
        b.engine.obey(Command::LoadForAi(id));
        assert_eq!(answers(&b.drain()), [(id, AiAnswer::Saving)]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(asked(&b).is_empty() && b.store().held(id).unwrap() == Held::Nothing);
        b.engine.obey(Command::Thrift(false));
        b.engine.obey(Command::LoadForAi(id));
        expect(&b.events, |e| arrived(std::slice::from_ref(e), id)).await;
        task.abort();
    })
    .await;
}
