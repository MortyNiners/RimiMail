//! Conturile și mesajele demo în română.

use super::{FolderRow, LETTER, Order, Other, Regular, Sample, Set};
use crate::kinds::Signals;
use crate::model::Role;

pub static SET: Set = Set {
    me: "Sanda Vieru",
    signature: "Sanda Vieru\n0740 000 000",
    accounts: [
        ("Personal", "sanda@gmail.example"),
        ("iCloud", "sanda@icloud.example"),
        ("Yahoo vechi", "sanda@yahoo.example"),
    ],
    colleague: "coleg",
    trip: "Weekend la munte",
    files: ["Factura decembrie 2026.pdf", "Ore lucrate.xlsx"],
    meeting: ("Ședință de lansare", "Sala 2, etajul 1"),
    samples: SAMPLES,
    folders: FOLDERS,
    others: OTHERS,
    regulars: REGULARS,
    order: Order {
        html: ORDER_HTML,
        picture: "colet.png",
        cid: "colet@librarie.example",
        unsubscribe: "https://librarie.example/dezabonare",
    },
    letter_html: LETTER_HTML,
    letter_unsubscribe: "https://newsletter.example/dezabonare",
};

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

const FOLDERS: [FolderRow; 14] = [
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
