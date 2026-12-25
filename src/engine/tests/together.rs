//! Lucrurile care se întâlnesc: căutarea pe server, regulile, invitațiile și conectarea prin browser.

use super::search::filled;
use super::*;
use crate::compose::Person;
use crate::invite::{self, Answer, tests::GOOGLE};
use crate::model::Draft;

fn invitation(subject: &str) -> String {
    format!("From: Ana <ana@firma.example>\r\nSubject: {subject}\r\nMessage-ID: <i@x>\r\nContent-Type: multipart/alternative; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nTe invit\r\n--x\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n{GOOGLE}--x--\r\n")
}

/// Un mesaj vechi pentru care s-a căutat: invitația din el, răspunsul printr-un cont fără parolă, apoi
/// mutarea și răzgândirea.
#[tokio::test]
async fn an_old_invitation_is_found_and_answered_with_a_token() {
    local(async {
        let fake = filled(&["INBOX"], 700);
        fake.borrow_mut().inbox()[4].raw = invitation("sedinta");
        let (b, script) = Bench::browser(fake).await;
        let b = b.nothing_ahead();
        script.borrow_mut().give("bun", "");
        b.start_real();
        until(|| b.fake.borrow().count("IDLE") >= 1).await;
        // Și căutarea intră cu jetonul de acum, fără să mai ceară altul.
        b.seeker_by(async |engine, fake, id| engine.log_in(id, async |_, names, proof| connect_with(&fake, names, proof).await).await.map(|s| s.0));
        assert_eq!(b.look(1, "sedinta", INBOX).await.0, ["sedinta"]);
        assert_eq!((script.borrow().asked.len(), b.fake.borrow().count("LOGIN")), (1, 0));

        let inbox = b.folder(INBOX);
        let found = b.store().by_uid(inbox, &[5]).unwrap()[0].id;
        b.engine.obey(Command::LoadBody(found));
        expect(&b.events, |e| *e == Event::Body(found, Ok(()))).await;
        let ics = b.store().content(found).unwrap().unwrap().invite.unwrap();
        let event = invite::parse(&ics).unwrap();

        // Între timp jetonul a fost retras: trimiterea îl schimbă și merge mai departe.
        script.borrow_mut().give("nou", "");
        let calendar = invite::reply(&ics, "eu@example.com", "", Answer::Maybe, 0).unwrap();
        let to = vec![Person { name: String::new(), email: event.organizer.email }];
        let account_id = b.account.id;
        let draft = Draft { account_id, to, calendar, answers: Some(found), ..Default::default() };
        let draft = b.store().save_draft(&draft, 1).unwrap();
        let tried = RefCell::new(Vec::new());
        let deliver = async |s: &NewAccount, _: &[String], proof: &Proof, mail: &Outgoing| {
            let Proof::Token(token) = proof else { panic!("parolă") };
            tried.borrow_mut().push(token.clone());
            assert_eq!((s.email.as_str(), mail.recipients.as_slice()), ("eu@gmail.com", ["ana@firma.example".to_owned()].as_slice()));
            let raw = String::from_utf8_lossy(&mail.raw).to_lowercase();
            assert!(raw.contains("text/calendar") && raw.replace('"', "").contains("method=reply"), "{raw}");
            if token == "nou" { Ok(()) } else { Err(SendError::Auth("535 5.7.8".into())) }
        };
        assert!(b.engine.send_by(draft, deliver).await.is_ok());
        assert_eq!(*tried.borrow(), ["bun", "nou"]);
        assert_eq!(b.store().reply_to(account_id, &event.uid, "").unwrap(), Some((1, Answer::Maybe)));
        assert!(b.store().draft(draft).unwrap().is_none());
        until(|| b.fake.borrow().folders[INBOX][4].flags.contains("\\Answered")).await;

        // Mutat și anulat, rămâne printre cele găsite, la locul lui.
        assert_eq!(b.store().request_move(&[found], Place::Archive, now() + 60).unwrap(), 1);
        assert_eq!(b.store().undo_move(&[found]).unwrap(), 1);
        assert_eq!(b.store().strays(inbox).unwrap().into_keys().collect::<Vec<_>>(), [5]);
        assert_eq!(b.list().len(), 500);
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
    })
    .await;
}

/// Regulile se ocupă doar de ce sosește, oricum ar ajunge aici mesajele vechi.
#[tokio::test]
async fn rules_leave_alone_what_was_already_there() {
    local(async {
        let b = Bench::new(filled(&["INBOX"], 1200)).nothing_ahead();
        b.fake.borrow_mut().folders.insert("Archive".into(), Vec::new());
        rule(&b, "a@x.ro", Action::Archive);
        b.visit(Vec::new()).await.unwrap();
        b.seeker();
        let inbox = b.folder(INBOX);
        // Găsit prin căutare.
        assert_eq!(b.look(1, "m333", INBOX).await.0, ["m333"]);
        b.visit(Vec::new()).await.unwrap();
        // Ajuns în fereastră fiindcă altele au plecat.
        b.fake.borrow_mut().inbox().retain(|m| m.uid <= 1190);
        b.visit(Vec::new()).await.unwrap();
        // Adus de derulare, cu cel găsit printre ele.
        b.visit(vec![Request::Folder { id: inbox, older: true }]).await.unwrap();
        assert_eq!((b.list().len(), b.store().strays(inbox).unwrap().len()), (1000, 0));
        assert_eq!((b.fake.borrow().folders[INBOX].len(), b.fake.borrow().count("UID MOVE")), (1190, 0));
        // Unul nou găsit de căutare înainte să afle sincronizarea de el rămâne nou.
        b.fake.borrow_mut().add(1300, &[], mail("Ana <a@x.ro>", "proaspat", "x"));
        assert_eq!(b.look(2, "proaspat", INBOX).await.0, ["proaspat"]);
        assert_eq!(b.fake.borrow().places("proaspat"), [INBOX]);
        b.visit(Vec::new()).await.unwrap();
        assert_eq!(b.fake.borrow().places("proaspat"), ["Archive"]);
        assert_eq!(b.fake.borrow().folders[INBOX].len(), 1190);
        assert_eq!(b.fake.borrow().wrong, [""; 0]);
    })
    .await;
}
