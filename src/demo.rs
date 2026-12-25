//! `rimimail --demo`: conturi și mesaje inventate, fără internet și fără keyring.

use std::path::PathBuf;

use gtk::glib;
use rusqlite::Result;

use crate::kinds::Signals;
use crate::model::{Content, Filter, Flags, Header, NewAccount, Part, Role, Scope, Thread};
use crate::provider::Provider;
use crate::store::{Listed, Store};

const DAY: i64 = 86_400;
const FILLER: usize = 493;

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

const SAMPLES: [Sample; 7] = [
    Sample { from: ("Ana Pop", "ana.pop@contabil.example"), subject: "Factura pe luna decembrie",
        body: "Bună,\n\nÎți trimit atașat factura pentru luna decembrie. Am trecut separat orele de la începutul lunii, ca să fie ușor de verificat.\n\nDacă totul e în regulă, o poți achita până pe 15 ianuarie. Dacă vezi ceva greșit, răspunde-mi aici și o refac.\n\nSărbători liniștite,\nAna",
        when: (0, 0), account: 0, marks: "na", others: 2 },
    Sample { from: ("Biblioteca Municipală", "rezervari@biblioteca.example"), subject: "Cartea rezervată a sosit",
        body: "O poți ridica până vineri, între 9 și 18, de la ghișeul de la parter.\n\nAdu permisul de cititor. Dacă nu ajungi, răspunde la acest mesaj și o păstrăm încă o săptămână.",
        when: (0, 1), account: 1, marks: "n", others: 0 },
    Sample { from: ("Mihai Dobre", "mihai.dobre@mail.example"), subject: "Re: Weekend la munte",
        body: "Eu zic să plecăm vineri după-amiază, ca să prindem lumină pe drum. Iau eu bocancii și frontalele, tu adu termosul.\n\nCabana e rezervată pe numele meu.\n\nMihai\n\nPe 22 decembrie ai scris:\n> Plecăm vineri seara sau sâmbătă dimineața? Mie îmi e bine oricum.",
        when: (1, 5), account: 0, marks: "sr", others: 0 },
    Sample { from: ("Echipa de proiect", "proiect@echipa.example"), subject: "Notițe de la ședința de luni și pașii următori pentru lansare",
        body: "Mulțumesc tuturor. Mai jos aveți ce am hotărât și cine se ocupă.\n\nLansarea rămâne pe 18 ianuarie. Textele se închid săptămâna asta, iar testele încep imediat după sărbători.\n\nNotițele complete sunt în fișierul atașat.",
        when: (2, 8), account: 1, marks: "a", others: 5 },
    Sample { from: ("Librăria din Colț", "comenzi@librarie.example"), subject: "Comanda ta a plecat",
        body: "Bună ziua,\n\nComanda ta a plecat azi. Curierul ajunge joi, între 10 și 14, și te sună înainte.\n\nLibrăria din Colț",
        when: (2, 12), account: 2, marks: "n", others: 0 },
    Sample { from: ("Ioana Șerban", "ioana.serban@mail.example"), subject: "Țiglele pentru acoperiș",
        body: "Am găsit nuanța potrivită, uite câteva poze. A doua mi se pare cea mai apropiată de ce avem acum.\n\nSpune-mi până luni, ca să rezerv cantitatea.\n\nIoana",
        when: (30, 11), account: 0, marks: "a", others: 0 },
    Sample { from: ("Radu Ceban", "radu.ceban@mail.example"), subject: "Pozele de la aniversare",
        body: "Le-am pus pe toate într-un singur album, ia ce îți place.\n\nRadu",
        when: (36, 4), account: 2, marks: "", others: 3 },
];

/// Celelalte dosare: cont, rol, nume pe server, titlu.
const FOLDERS: [(usize, Role, &str, &str); 14] = [
    (0, Role::Drafts, "[Gmail]/Ciorne", "Ciorne"),
    (0, Role::Sent, "[Gmail]/Mesaje trimise", "Mesaje trimise"),
    (0, Role::Archive, "[Gmail]/Toate mesajele", "Toate mesajele"),
    (0, Role::Junk, "[Gmail]/Spam", "Spam"),
    (0, Role::Trash, "[Gmail]/Coș", "Coș"),
    (0, Role::Other, "Casă", "Casă"),
    (0, Role::Other, "Casă/Renovare", "Casă / Renovare"),
    (1, Role::Sent, "Sent Messages", "Sent Messages"),
    (1, Role::Archive, "Archive", "Archive"),
    (1, Role::Junk, "Junk", "Junk"),
    (1, Role::Trash, "Deleted Messages", "Deleted Messages"),
    (2, Role::Sent, "Sent", "Sent"),
    (2, Role::Junk, "Bulk", "Bulk"),
    (2, Role::Trash, "Trash", "Trash"),
];

/// Un mesaj din afara Inboxului. În Trimise, `person` e destinatarul.
struct Other {
    /// Poziția în `FOLDERS`.
    folder: usize,
    person: (&'static str, &'static str),
    subject: &'static str,
    body: &'static str,
    days: i64,
    marks: &'static str,
}

const OTHERS: [Other; 22] = [
    Other { folder: 0, person: ("Asociația de proprietari", "asociatia@bloc.example"), subject: "Întrebare despre contorul de apă",
        body: "Bună ziua,\n\nContorul din baie arată un consum mai mare decât de obicei.", days: 4, marks: "" },
    Other { folder: 1, person: ("Mihai Dobre", "mihai.dobre@mail.example"), subject: "Weekend la munte",
        body: "Plecăm vineri seara sau sâmbătă dimineața? Mie îmi e bine oricum.", days: 2, marks: "" },
    Other { folder: 1, person: ("Mihai Dobre", "mihai.dobre@mail.example"), subject: "Re: Weekend la munte",
        body: "Perfect, iau eu termosul și ceva dulce. Ne vedem la benzinăria de la ieșire.", days: 0, marks: "" },
    Other { folder: 1, person: ("Ana Pop", "ana.pop@contabil.example"), subject: "Re: Factura pe luna noiembrie",
        body: "Bună, Ana,\n\nAm achitat-o azi. Îți mulțumesc!\n\nSanda", days: 24, marks: "" },
    Other { folder: 1, person: ("Ioana Șerban", "ioana.serban@mail.example"), subject: "Măsurătorile pentru acoperiș",
        body: "Îți trimit schița cu dimensiunile. Panta din spate e puțin mai mare.", days: 33, marks: "a" },
    Other { folder: 2, person: ("Elena Rusu", "elena.rusu@mail.example"), subject: "Rețeta de cozonac",
        body: "Un kilogram de făină, șapte gălbenușe și multă răbdare. Lasă aluatul la cald două ore.", days: 48, marks: "s" },
    Other { folder: 2, person: ("Cabana Izvorul", "rezervari@cabana.example"), subject: "Rezervarea ta e confirmată",
        body: "Vă așteptăm vineri, după ora 16. Micul dejun e inclus.", days: 9, marks: "" },
    Other { folder: 3, person: ("Premii Rapide", "castig@premii.example"), subject: "Ai câștigat un telefon nou!!!",
        body: "Felicitări! Trimite datele cardului în 24 de ore ca să primești premiul.", days: 1, marks: "n" },
    Other { folder: 3, person: ("Casino Noroc", "bonus@noroc.example"), subject: "500 de rotiri gratuite doar azi",
        body: "Oferta expiră la miezul nopții. Joacă acum.", days: 5, marks: "" },
    Other { folder: 4, person: ("Magazinul de sport", "noutati@sport.example"), subject: "Reduceri de iarnă la echipamente",
        body: "Până duminică, reduceri la bocanci și geci.", days: 6, marks: "" },
    Other { folder: 5, person: ("Asociația de proprietari", "asociatia@bloc.example"), subject: "Lista de plată pe noiembrie",
        body: "Lista e afișată la avizier. Termenul de plată este 28 decembrie.", days: 3, marks: "na" },
    Other { folder: 5, person: ("Furnizorul de energie", "facturi@energie.example"), subject: "Factura de energie",
        body: "Consumul lunii trecute a fost de 142 kWh.", days: 12, marks: "" },
    Other { folder: 6, person: ("Atelier Lemn și Var", "atelier@lemn.example"), subject: "Oferta pentru ferestre",
        body: "Am refăcut oferta cu tocuri din stejar. Prețul e valabil 30 de zile.", days: 15, marks: "n" },
    Other { folder: 6, person: ("Ioana Șerban", "ioana.serban@mail.example"), subject: "Culoarea pentru hol",
        body: "Aș merge pe un alb cald, holul nu are multă lumină.", days: 21, marks: "r" },
    Other { folder: 7, person: ("Echipa de proiect", "proiect@echipa.example"), subject: "Re: Notițe de la ședința de luni",
        body: "Mulțumesc! Preiau eu textele pentru prima pagină.\n\nSanda", days: 1, marks: "" },
    Other { folder: 8, person: ("Biblioteca Municipală", "rezervari@biblioteca.example"), subject: "Permisul tău a fost reînnoit",
        body: "Permisul e valabil încă un an.", days: 70, marks: "" },
    Other { folder: 9, person: ("Suport cont", "securitate@verifica.example"), subject: "Contul tău va fi închis",
        body: "Confirmă parola la adresa de mai jos ca să eviți suspendarea.", days: 2, marks: "n" },
    Other { folder: 10, person: ("Buletin de călătorii", "salut@calatorii.example"), subject: "Zece orașe de văzut iarna",
        body: "De la Sibiu la Viena, cu trenul.", days: 8, marks: "" },
    Other { folder: 11, person: ("Librăria din Colț", "comenzi@librarie.example"), subject: "Comandă pentru luna ianuarie",
        body: "Bună ziua,\n\nPuteți păstra pentru mine volumul al doilea?", days: 5, marks: "" },
    Other { folder: 12, person: ("Credit Ușor", "bani@credit.example"), subject: "Bani în cont în 5 minute",
        body: "Fără acte, fără întrebări.", days: 3, marks: "n" },
    Other { folder: 12, person: ("Minunea Verde", "slabit@minune.example"), subject: "Slăbește 10 kg într-o săptămână",
        body: "Doctorii nu vor să afli asta.", days: 7, marks: "" },
    Other { folder: 13, person: ("Radu Ceban", "radu.ceban@mail.example"), subject: "Test",
        body: "Doar verific dacă ajunge.", days: 37, marks: "" },
];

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

const REGULARS: [Regular; 10] = [
    Regular { from: ("Banca Verde", "alerte@bancaverde.example"), account: 0, signals: Signals::AUTO, hours: (3, 52), unread: 2, mails: &[
        ("Plată cu cardul: 84,20 lei", "Ai plătit 84,20 lei la Brutăria din Piață.\n\nDacă nu recunoști plata, blochează cardul din aplicație."),
        ("Codul tău este 482913", "Folosește codul 482913 ca să confirmi plata. Expiră în 5 minute.\n\nNu îl spune nimănui, nici dacă sună cineva de la bancă."),
        ("Extrasul de cont pe noiembrie", "Extrasul lunii noiembrie e gata. Îl găsești în aplicație, la Documente."),
        ("Ai primit 1.250,00 lei", "Transfer de la Radu Ceban, cu explicația „chirie”."),
        ("Plată programată mâine: 142,60 lei", "Mâine se plătește factura către Furnizorul de energie."),
    ] },
    Regular { from: ("Curier Rapid", "noreply@curier.example"), account: 1, signals: Signals::AUTO, hours: (5, 70), unread: 1, mails: &[
        ("Coletul 7730018 ajunge azi", "Curierul ajunge între 14 și 16. Plata la livrare: 0 lei."),
        ("Coletul 7730018 a plecat din depozit", "Îl primești în una sau două zile lucrătoare."),
        ("Coletul 7721554 a fost livrat", "A fost predat la recepție, azi la 11:42."),
        ("Coletul 7721554 ajunge azi", "Curierul ajunge între 10 și 12."),
    ] },
    Regular { from: ("Atelier Cod", "notificari@cod.example"), account: 0, signals: Signals::LIST, hours: (7, 31), unread: 2, mails: &[
        ("[atelier/site] Pagina de contact nu se deschide (#48)", "Mihai Dobre a deschis o problemă nouă.\n\nPe telefon, butonul de trimitere rămâne sub tastatură."),
        ("[atelier/site] Verificarea a eșuat: main", "Testele pentru ultima schimbare nu au trecut."),
        ("Re: [atelier/site] Schimbă fontul titlurilor (#45)", "Arată bine. Am un singur comentariu, la spațiul dintre rânduri."),
        ("[atelier/site] Schimbă fontul titlurilor (#45)", "Echipa cere părerea ta despre această schimbare."),
        ("[atelier/site] Versiunea 1.4", "A fost publicată versiunea 1.4."),
    ] },
    Regular { from: ("Magazin Nord", "comenzi@magazinnord.example"), account: 2, signals: Signals::PROGRAM, hours: (28, 96), unread: 0, mails: &[
        ("Comanda ta 55120 a fost confirmată", "Îți mulțumim! Pregătim comanda și te anunțăm când pleacă."),
        ("Factura pentru comanda 54873", "Factura e în contul tău, la Comenzi."),
        ("Comanda ta 54873 a fost livrată", "Sperăm că totul e în regulă. Ai 30 de zile pentru retur."),
        ("Comanda ta 54873 a fost confirmată", "Pregătim comanda și te anunțăm când pleacă."),
    ] },
    Regular { from: ("Contul tău", "securitate@cont.example"), account: 1, signals: Signals::AUTO, hours: (60, 200), unread: 0, mails: &[
        ("Autentificare nouă de pe un laptop Linux", "Contul tău a fost folosit pe un dispozitiv nou.\n\nDacă ai fost tu, nu trebuie să faci nimic."),
        ("Spațiul tău e aproape plin", "Mai ai 1,2 GB din 50 GB."),
        ("Parola a fost schimbată", "Parola contului a fost schimbată azi."),
    ] },
    Regular { from: ("Buletin de călătorii", "newsletter@calatorii.example"), account: 0, signals: LETTER, hours: (4, 84), unread: 1, mails: &[
        ("Trenuri de noapte pe care merită să le prinzi", "De la București la Viena, cu micul dejun printre dealuri. Plus: cinci cabane unde se ajunge doar pe jos."),
        ("Orașele mici ale iernii", "Sibiu, Kutná Hora și Bamberg, fără cozi și fără grabă."),
        ("Ce pui într-un singur rucsac", "O listă scurtă, încercată în douăsprezece țări."),
        ("Unde mai e liniște în decembrie", "Trei văi din Apuseni și o mănăstire cu cinci camere."),
        ("Harta gării din Brașov", "Peron cu peron, ca să nu mai alergi."),
    ] },
    Regular { from: ("Magazinul de sport", "noutati@sport.example"), account: 2, signals: LETTER, hours: (9, 60), unread: 1, mails: &[
        ("Reduceri de până la 40% la schi", "Bocanci, schiuri și căști, până duminică."),
        ("Au venit frontalele noi", "Mai ușoare și cu acumulator care ține două nopți."),
        ("Ultimele ore: geci cu 30% mai ieftine", "Oferta se încheie la miezul nopții."),
        ("Cum îți alegi bocancii", "Trei întrebări înainte de prima tură."),
        ("Cupon de 50 de lei pentru tine", "Valabil la orice comandă peste 250 de lei."),
    ] },
    Regular { from: ("Rust pe scurt", "salut@rustpescurt.example"), account: 0, signals: LETTER, hours: (50, 168), unread: 0, mails: &[
        ("Nr. 112: împrumuturi care nu dor", "Despre referințe care trăiesc cât trebuie, cu trei exemple mici."),
        ("Nr. 111: cât ține o compilare", "Ce se poate tăia dintr-un proiect mare fără să renunți la nimic."),
        ("Nr. 110: iteratoare de citit", "Când e mai limpede un „for” simplu."),
        ("Nr. 109: erori cu cap și coadă", "Ce îi spui omului și ce păstrezi pentru tine."),
    ] },
    Regular { from: ("Teatrul Mic", "bilete@teatru.example"), account: 1, signals: LETTER, hours: (75, 150), unread: 0, mails: &[
        ("Ce se joacă în ianuarie", "Două premiere și o reluare mult așteptată."),
        ("Concert de colinde în foaier", "Intrarea e liberă, locurile sunt puține."),
        ("Stagiunea de iarnă", "Programul complet, cu toate datele."),
        ("Întâlnire cu actorii", "După spectacolul de sâmbătă, în sala mică."),
    ] },
    Regular { from: ("Bucătărie de duminică", "reteta@duminica.example"), account: 0, signals: LETTER, hours: (100, 168), unread: 0, mails: &[
        ("Supă de linte în douăzeci de minute", "Cu lămâie, chimion și pâine prăjită."),
        ("Cozonacul care iese mereu", "Secretul e temperatura laptelui."),
        ("Ce faci cu o varză întreagă", "Patru feluri de mâncare, un singur drum la piață."),
        ("Plăcintă cu dovleac, fără mixer", "Se amestecă totul într-un singur bol."),
    ] },
];

/// Uid-urile lor încep de aici, după ale tuturor celorlalte mesaje.
const REGULAR_UID: usize = 1001;

/// Toate mesajele lor, cu poziția fiecăruia la expeditorul lui.
fn regular_mails() -> impl Iterator<Item = (&'static Regular, usize)> {
    REGULARS.iter().flat_map(|r| (0..r.mails.len()).map(move |i| (r, i)))
}

const PICTURE: &[u8] = include_bytes!("../data/demo/colet.png");

const ORDER_HTML: &str = r#"<html><body style="font-family:sans-serif">
<h2>Comanda ta a plecat</h2>
<p>Bună ziua, <b>Sanda</b>,</p>
<p><img src="cid:colet@librarie.example" alt="Coletul tău" width="240"></p>
<p>Curierul ajunge <b>joi, între 10 și 14</b>, și te sună înainte. Coletul are:</p>
<ul><li>„Drumul spre casă”, <i>ediție nouă</i></li><li>Agendă 2027, copertă din pânză</li><li>Două semne de carte</li></ul>
<p>Poți <a href="https://librarie.example/comenzi/10482">urmări coletul</a> sau
<a href="https://librarie.example/ajutor">schimba adresa</a> până mâine la prânz.</p>
<hr>
<p style="font-size:12px">Librăria din Colț · <a href="mailto:comenzi@librarie.example">comenzi@librarie.example</a></p>
<img src="https://librarie.example/banner-iarna.png" alt="Noutățile iernii" width="480">
</body></html>"#;

const LETTER_HTML: &str = r##"<html><body style="margin:0;background:#f3f1ec">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:24px">
<table role="presentation" width="560" cellpadding="0" cellspacing="0" style="max-width:560px;background:#ffffff;font-family:Georgia,serif;color:#2b2b2b">
<tr><td style="padding:28px 32px 8px;font:13px sans-serif;color:#7a6f5d">{sender}</td></tr>
<tr><td style="padding:0 32px"><h1 style="font-size:26px;line-height:1.25;margin:0">{subject}</h1></td></tr>
<tr><td style="padding:16px 32px 24px;font-size:17px;line-height:1.55">{body}</td></tr>
<tr><td style="padding:0 32px 28px"><a href="https://newsletter.example/citeste" style="background:#2f5d50;color:#ffffff;padding:12px 20px;text-decoration:none;font:15px sans-serif">Citește mai departe</a></td></tr>
<tr><td style="padding:16px 32px;font:12px sans-serif;color:#8a8a8a">Primești acest mesaj fiindcă te-ai abonat. <a href="https://newsletter.example/dezabonare">Dezabonare</a></td></tr>
</table></td></tr></table></body></html>"##;

pub fn path() -> PathBuf {
    glib::user_runtime_dir().join(format!("rimimail-demo-{}.db", std::process::id()))
}

/// Bazele demo ale unor porniri oprite forțat ocupă memorie (dosarul e în RAM).
pub fn clean_stale() {
    let Ok(files) = std::fs::read_dir(glib::user_runtime_dir()) else { return };
    for file in files.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let process = name.strip_prefix("rimimail-demo-").and_then(|rest| rest.split('.').next()?.parse::<u32>().ok());
        if process.is_some_and(|id| !std::path::Path::new(&format!("/proc/{id}")).exists()) {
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
fn linked(id: impl std::fmt::Display, subject: &str, first: bool) -> Thread {
    let mut thread = thread(id);
    if first && subject.ends_with("Weekend la munte") {
        thread.references = "munte@demo.example".into();
        if !subject.starts_with("Re:") {
            thread.message_id = std::mem::take(&mut thread.references);
        }
    }
    thread
}

pub fn fill(store: &mut Store) -> Result<()> {
    let now = glib::DateTime::now_utc().map(|d| d.to_unix()).unwrap_or(0);
    let mut folders = Vec::new();
    let mut accounts = Vec::new();
    for (name, email, provider) in [
        ("Personal", "sanda@gmail.example", Provider::Gmail),
        ("iCloud", "sanda@icloud.example", Provider::ICloud),
        ("Yahoo vechi", "sanda@yahoo.example", Provider::Yahoo),
    ] {
        let id = store.add_account(&NewAccount {
            name: name.into(),
            full_name: "Sanda Vieru".into(),
            email: email.into(),
            provider,
            username: email.into(),
            imap_host: String::new(),
            imap_port: 993,
            smtp_host: String::new(),
            smtp_port: 465,
        })?;
        folders.push((store.folder(id, "INBOX")?.id, email));
        accounts.push(id);
    }

    store.set_signature(accounts[0], "Sanda Vieru\n0740 000 000")?;

    let mut headers: Vec<Vec<Header>> = vec![Vec::new(); folders.len()];
    for i in 0..SAMPLES.len() + FILLER {
        let sample = &SAMPLES[i % SAMPLES.len()];
        // Primele mesaje sunt cele din SAMPLES; restul le repetă, tot mai vechi.
        let round = (i / SAMPLES.len()) as i64;
        let mut recipients = vec![folders[sample.account].1.to_owned()];
        recipients.extend((0..sample.others).map(|n| format!("coleg{n}@example.com")));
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
            thread: linked(i + 1, sample.subject, round == 0),
            ..Default::default()
        });
    }
    for (n, (r, i)) in regular_mails().enumerate() {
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
    let everything: Vec<Header> = headers[0].iter().filter(|h| h.uid as usize <= 3 * SAMPLES.len()).cloned().collect();
    fill_others(store, &accounts, &everything, now)?;
    for (folder, _) in &folders {
        store.finish_sync(*folder, store.flags(*folder)?.len() as u32, false, now)?;
    }

    let gmail_copies = Scope::Role(Role::Archive);
    for scope in [Scope::default(), gmail_copies] {
        for message in store.messages(&Filter { scope, ..Default::default() })? {
            let uid = message.header.uid as usize;
            if scope == gmail_copies && uid > SAMPLES.len() + FILLER {
                continue; // are deja textul lui
            }
            let content = match uid.checked_sub(REGULAR_UID).and_then(|n| regular_mails().nth(n)) {
                Some((regular, i)) => regular_content(regular, i),
                None => content(uid - 1),
            };
            store.set_content(message.id, &content, &[(0, PICTURE.to_vec())])?;
        }
    }
    Ok(())
}

/// Conținutul mesajului de pe poziția `i` din Inbox. Primele au atașamente și html.
fn content(i: usize) -> Content {
    let text = SAMPLES[i % SAMPLES.len()].body.to_owned();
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
                part(0, "Factura decembrie 2026.pdf", "application/pdf", 184_320),
                part(1, "Ore lucrate.xlsx", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", 23_552),
            ],
            ..Default::default()
        },
        4 => Content {
            text,
            html: Some(ORDER_HTML.into()),
            unsubscribe: Some("https://librarie.example/dezabonare".into()),
            parts: vec![Part {
                inline: true,
                cid: "colet@librarie.example".into(),
                ..part(0, "colet.png", "image/png", PICTURE.len() as u64)
            }],
            ..Default::default()
        },
        _ if SAMPLES[i % SAMPLES.len()].marks.contains('a') => {
            Content { text, parts: vec![part(0, "Document.pdf", "application/pdf", 96_000)], ..Default::default() }
        }
        _ => Content { text, ..Default::default() },
    }
}

/// Newsletterele vin ca html, anunțurile ca text.
fn regular_content(r: &Regular, i: usize) -> Content {
    let (subject, body) = r.mails[i];
    let html = LETTER_HTML.replace("{sender}", r.from.0).replace("{subject}", subject).replace("{body}", body);
    let letter = r.signals == LETTER;
    Content {
        text: body.into(),
        html: letter.then_some(html),
        unsubscribe: letter.then(|| "https://newsletter.example/dezabonare".into()),
        ..Default::default()
    }
}

fn fill_others(store: &mut Store, accounts: &[i64], everything: &[Header], now: i64) -> Result<()> {
    for (n, account) in accounts.iter().enumerate() {
        let own = FOLDERS.iter().filter(|(owner, ..)| *owner == n);
        let listed: Vec<Listed> = own
            .map(|(_, role, name, title)| Listed { name: (*name).into(), title: (*title).into(), role: *role })
            .collect();
        store.set_folders(*account, &listed)?;
    }
    for (n, (owner, role, name, _)) in FOLDERS.iter().enumerate() {
        let account = accounts[*owner];
        let me = ["sanda@gmail.example", "sanda@icloud.example", "sanda@yahoo.example"][*owner];
        let folder = store.folder(account, name)?.id;
        let mut headers = if (*owner, *role) == (0, Role::Archive) { everything.to_vec() } else { Vec::new() };
        let mut bodies = Vec::new();
        for (i, o) in OTHERS.iter().enumerate().filter(|(_, o)| o.folder == n) {
            let uid = (SAMPLES.len() + FILLER + i + 1) as u32;
            let sent = matches!(role, Role::Sent | Role::Drafts);
            let (from, to) = if sent { (("Sanda Vieru", me), o.person.1) } else { (o.person, me) };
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
                thread: linked(uid, o.subject, true),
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
    use crate::model::Kind;

    #[test]
    fn every_kind_of_folder_has_mail() {
        let mut store = Store::in_memory();
        fill(&mut store).unwrap();
        let inbox = store.messages(&Filter::default()).unwrap();
        assert_eq!(inbox.len(), SAMPLES.len() + FILLER + regular_mails().count());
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
        let html = inbox.iter().find(|m| m.header.subject == "Comanda ta a plecat" && store.content(m.id).unwrap().unwrap().html.is_some()).unwrap();
        assert_eq!(store.inline_images(html.id).unwrap().len(), 1);
        // Copiile din „Toate mesajele” nu dublează lista comună.
        let all = store.messages(&Filter { scope: Scope::Everywhere, ..Default::default() }).unwrap();
        let hidden = OTHERS.iter().filter(|o| matches!(FOLDERS[o.folder].1, Role::Junk | Role::Trash)).count();
        assert_eq!(all.len(), inbox.len() + OTHERS.len() - hidden);
    }
    #[test]
    fn every_group_of_the_inbox_has_mail() {
        let mut store = Store::in_memory();
        fill(&mut store).unwrap();
        let inbox = store.messages(&Filter::default()).unwrap();
        for r in &REGULARS {
            let wanted = if r.signals == LETTER { Kind::Newsletter } else { Kind::Notification };
            let own: Vec<_> = inbox.iter().filter(|m| m.header.from_addr == r.from.1).collect();
            assert_eq!(own.len(), r.mails.len());
            assert!(own.iter().all(|m| m.kind == wanted), "{}", r.from.0);
        }
        let unread = |kind| inbox.iter().filter(|m| m.kind == kind && !m.header.flags.seen).count();
        // Ana scrie ca un om; librăriei i-a scris chiar utilizatorul. Biblioteca doar anunță.
        assert_eq!(Kind::ALL.map(unread), [2, 6, 2]);
        assert!(regular_mails().count() >= 40);
        // Prima din listă rămâne primul mesaj din SAMPLES.
        assert_eq!(inbox[0].header.subject, "Factura pe luna decembrie");
    }
}
