//! De la cine vine un mesaj: de la un om, de la un program care anunță ceva sau dintr-un newsletter.
//!
//! Regula de bază: când nu e sigur, e de la un om. Un om ascuns într-un grup se pierde; un
//! newsletter printre oameni doar încurcă.
//!
//! Aici sunt doar funcții fără stare. Alegerea utilizatorului și adresele cărora le-a scris trec
//! înaintea lor și sunt ținute de `store`.

use std::ops::{BitOr, BitOrAssign};

use crate::model::Kind;
use crate::text;

/// Câmpurile din antet după care se hotărăște, pe lângă From, Subject, Content-Type, Message-ID,
/// References și In-Reply-To.
pub const FIELDS: &str = "LIST-UNSUBSCRIBE LIST-ID LIST-POST PRECEDENCE AUTO-SUBMITTED FEEDBACK-ID \
    X-AUTO-RESPONSE-SUPPRESS X-MAILER USER-AGENT X-CAMPAIGN X-CAMPAIGNID X-CAMPAIGN-ID X-MC-USER RETURN-PATH";

/// Ce spune antetul, câte un bit pentru fiecare semn. Se păstrează în baza de date, ca o regulă mai
/// bună să nu ceară nimic serverului: un bit folosit nu își mai schimbă înțelesul.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Signals(u32);

impl Signals {
    /// Se poate cere dezabonarea.
    pub const UNSUBSCRIBE: Self = Self(1);
    /// Trimis unei liste (List-Id sau Precedence: list).
    pub const LIST: Self = Self(1 << 1);
    /// Lista primește și mesajele abonaților: e o discuție.
    pub const DISCUSSION: Self = Self(1 << 2);
    /// Trimis în masă (Precedence: bulk, Feedback-ID).
    pub const BULK: Self = Self(1 << 3);
    /// Scris de un program, după cum spune chiar el.
    pub const AUTO: Self = Self(1 << 4);
    /// Răspuns automat: „sunt în concediu”, „am primit cererea”.
    pub const REPLIED: Self = Self(1 << 5);
    /// Cere să nu primească răspunsuri automate; îl pun și unele servere la mesajele oamenilor.
    pub const SUPPRESS: Self = Self(1 << 6);
    /// Trimis de un serviciu de newslettere.
    pub const CAMPAIGN: Self = Self(1 << 7);
    /// Raport de livrare sau de citire.
    pub const REPORT: Self = Self(1 << 8);
    /// Trimis de un site, printr-o bibliotecă de email.
    pub const PROGRAM: Self = Self(1 << 9);
    /// Scris într-un program de email obișnuit.
    pub const HAND: Self = Self(1 << 10);
    /// Continuă o conversație.
    pub const REPLY: Self = Self(1 << 11);
    /// Lista e a firmei expeditorului.
    pub const COLLEAGUE: Self = Self(1 << 12);
    /// Răspunde unui mesaj scris de utilizator. Îl pune `store`.
    pub const ANSWERS: Self = Self(1 << 13);
    /// Adresa utilizatorului e printre destinatari. Îl pune `store`.
    pub const DIRECT: Self = Self(1 << 14);
    /// Grup făcut de oricine la Google: familia, părinții din clasă, vecinii.
    pub const GROUP: Self = Self(1 << 15);

    pub fn bits(self) -> u32 {
        self.0
    }

    pub fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Are măcar unul dintre semnele date?
    pub fn has(self, any: Self) -> bool {
        self.0 & any.0 != 0
    }
}

impl BitOr for Signals {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Signals {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// Unde pune Gmail mesajul.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// În niciuna dintre celelalte.
    Primary,
    Promotions,
    /// Noutăți, rețele sociale, rezervări și cumpărături.
    Notices,
    Forums,
}

impl Category {
    /// Cele despre care se întreabă, în ordine: o cumpărătură rămâne așa și dacă pare și o reclamă.
    pub const ASKED: [Self; 3] = [Self::Notices, Self::Promotions, Self::Forums];

    /// Numărul din baza de date.
    pub fn id(self) -> i64 {
        self as i64
    }

    pub fn from_id(id: i64) -> Option<Self> {
        [Self::Primary, Self::Promotions, Self::Notices, Self::Forums].into_iter().find(|c| c.id() == id)
    }

    /// Căutarea Gmail care le găsește.
    pub fn query(self) -> &'static str {
        match self {
            Self::Primary => "category:primary",
            Self::Promotions => "category:promotions",
            Self::Notices => "category:updates OR category:social OR category:reservations OR category:purchases",
            Self::Forums => "category:forums",
        }
    }
}

/// Citește semnele din antet; `head` are fiecare câmp pe un singur rând.
pub fn signals(head: &str) -> Signals {
    const CLIENTS: [&str; 26] = [
        "outlook", "iphone mail", "ipad mail", "apple mail", "thunderbird", "ymail", "yahoomail", "roundcube",
        "evolution", "kmail", "geary", "mutt", "claws", "em client", "mailbird", "the bat", "spark", "bluemail",
        "airmail", "zimbra", "horde", "squirrelmail", "rainloop", "snappymail", "sogo", "samsung",
    ];
    const LIBRARIES: [&str; 12] = [
        "php", "wordpress", "woocommerce", "swiftmailer", "symfony", "nodemailer", "python", "javamail", "cdo",
        "drupal", "prestashop", "magento",
    ];
    const SERVICES: [&str; 8] =
        ["mailchimp", "sendinblue", "brevo", "mailjet", "mailerlite", "klaviyo", "campaign", "newsman"];
    let mut found = Signals::default();
    let (mut from, mut list) = (String::new(), String::new());
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim().to_ascii_lowercase();
        if value.is_empty() {
            continue;
        }
        let mentions = |words: &[&str]| words.iter().any(|w| value.contains(w));
        found |= match name.trim().to_ascii_lowercase().as_str() {
            "list-unsubscribe" => Signals::UNSUBSCRIBE,
            "list-id" => {
                list = value;
                Signals::LIST
            }
            // Substack pune aici adresa articolului.
            "list-post" if value.contains("mailto:") => Signals::DISCUSSION,
            "precedence" if value == "list" => Signals::LIST,
            "precedence" if matches!(value.as_str(), "bulk" | "junk") => Signals::BULK,
            // Fastmail, Proton și Zoho îl pun la fiecare mesaj scris de un om.
            "feedback-id" if [":fastmail", ":user:proton", ":zohomail"].iter().any(|own| value.ends_with(own)) => Signals::HAND,
            "feedback-id" => Signals::BULK,
            "auto-submitted" if value.starts_with("auto-replied") => Signals::REPLIED,
            "auto-submitted" if !value.starts_with("no") => Signals::AUTO,
            "return-path" if value == "<>" => Signals::REPLIED,
            "x-auto-response-suppress" if value != "none" => Signals::SUPPRESS,
            "x-campaign" | "x-campaignid" | "x-campaign-id" | "x-mc-user" => Signals::CAMPAIGN,
            "x-mailer" | "user-agent" if mentions(&SERVICES) => Signals::CAMPAIGN,
            "x-mailer" | "user-agent" if mentions(&LIBRARIES) => Signals::PROGRAM,
            "x-mailer" | "user-agent" if mentions(&CLIENTS) => Signals::HAND,
            // Gmail și Outlook din browser nu spun cum se numesc.
            "message-id" if mentions(&["@mail.gmail.com>", ".prod.outlook.com>", ".prod.exchangelabs.com>"]) => Signals::HAND,
            // O invitație Google, oricare ar fi limba: vine în numele celui care o face.
            "message-id" if value.starts_with("<calendar-") && value.ends_with("@google.com>") => Signals::HAND,
            "content-type" if value.starts_with("multipart/report") => Signals::REPORT,
            "in-reply-to" | "references" => Signals::REPLY,
            "from" => {
                from = value;
                continue;
            }
            _ => continue,
        };
    }
    let domain = from.rsplit_once('@').map(|(_, domain)| domain.trim_end_matches(['>', ' ']));
    let list = list.rsplit('<').next().unwrap_or_default().trim_end_matches('>');
    if domain.is_some_and(|domain| !domain.is_empty() && within(list, domain)) {
        found |= Signals::COLLEAGUE;
    }
    if within(list, "googlegroups.com") {
        found |= Signals::GROUP;
    }
    found
}

/// „x.firma.ro” e în „firma.ro”.
fn within(host: &str, domain: &str) -> bool {
    host.strip_suffix(domain).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// Ce fel de adresă are expeditorul.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sender {
    /// notificari@, alerts@, security@: doar anunță.
    Alert,
    /// Rețelele sociale: anunță, dar au și angajați care scriu de mână.
    Social,
    /// noreply@: un program, dar poate spune orice.
    NoReply,
    /// newsletter@, promo@
    Marketing,
    /// comenzi@, facturi@, office@: poate fi un program sau omul de la ghișeu.
    Office,
    Someone,
}

impl Sender {
    fn of(address: &str) -> Self {
        const SOCIAL: [&str; 14] = [
            "linkedin.com", "facebookmail.com", "instagram.com", "github.com", "gitlab.com", "x.com", "twitter.com",
            "pinterest.com", "tiktok.com", "redditmail.com", "discord.com", "slack.com", "youtube.com", "strava.com",
        ];
        const ALERT: [&str; 8] =
            ["security", "securitate", "daemon", "postmaster", "bounce", "bounces", "robot", "automat"];
        const MARKETING: [&str; 12] = [
            "news", "noutati", "oferte", "offers", "deals", "digest", "buletin", "reduceri", "promo", "promotii",
            "promotions", "campanii",
        ];
        const OFFICE: [&str; 20] = [
            "comenzi", "comanda", "order", "orders", "billing", "livrari", "livrare", "delivery", "shipping", "tracking",
            "awb", "curier", "plati", "receipts", "support", "suport", "info", "office", "contact", "service",
        ];
        const OFFICE_START: [&str; 9] =
            ["factur", "invoice", "rezerv", "booking", "reservation", "ticket", "bilet", "payment", "account"];
        let address = address.to_ascii_lowercase();
        let (local, domain) = address.rsplit_once('@').unwrap_or((&address, ""));
        let words = || local.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty());
        let is = |list: &[&str]| words().any(|w| list.contains(&w));
        let starts = |list: &[&str]| words().any(|w| list.iter().any(|start| w.starts_with(start)));
        let joined: String = words().collect();
        let has = |list: &[&str]| list.iter().any(|w| joined.contains(w));
        let silent = has(&["noreply", "donotreply", "nuraspunde", "neraspunde", "noresponse"]);
        let social = SOCIAL.iter().any(|social| within(domain, social));
        if has(&["newsletter"]) || is(&MARKETING) {
            Self::Marketing
        } else if has(&["notification", "notificar", "jobalert"])
            || starts(&["alert", "notif"])
            || is(&ALERT)
            || (social && silent)
        {
            Self::Alert
        } else if silent {
            Self::NoReply
        } else if social {
            Self::Social
        } else if is(&OFFICE) || starts(&OFFICE_START) {
            Self::Office
        } else {
            Self::Someone
        }
    }

    fn is_machine(self) -> bool {
        matches!(self, Self::Alert | Self::NoReply | Self::Social)
    }
}

/// O adresă la care nu citește nimeni. Cine îi răspunde din greșeală, sau îi cere dezabonarea, nu o face om.
pub fn is_machine(address: &str) -> bool {
    matches!(Sender::of(address), Sender::Alert | Sender::NoReply | Sender::Marketing)
}

/// Despre ce e subiectul.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Topic {
    /// O reclamă.
    Offer,
    /// Comanda, factura sau contul cuiva anume.
    Own,
    /// Pomenește o comandă, un cod sau o plată, dar poate fi și un articol.
    Business,
    Invitation,
    Other,
}

fn topic(subject: &str) -> Topic {
    const INVITATION: [&str; 9] = [
        "invitation", "invitatie", "updated invitation", "accepted:", "declined:", "tentative:", "acceptat", "refuzat",
        "canceled event",
    ];
    const OFFER: [&str; 12] = [
        "reducer", "ofert", "offer", "promo", "discount", "voucher", "cupon", "coupon", "gratuit", "gratis", "newsletter",
        "noutat",
    ];
    const SALE: [&str; 4] = ["sale", "deal", "deals", "black"];
    const BUSINESS: [&str; 46] = [
        "comanda", "comenzi", "order", "factur", "invoice", "receipt", "chitant", "plata", "plati", "payment", "livra",
        "deliver", "shipp", "shipment", "colet", "package", "awb", "tracking", "curier", "verific", "verify", "confirm",
        "parol", "password", "securi", "alert", "autentific", "login", "logare", "tranzact", "transact", "extras",
        "statement", "rezerv", "booking", "reservation", "bilet", "ticket", "retur", "refund", "ramburs", "expir",
        "scaden", "abonament", "subscription", "programare",
    ];
    const CODES: [&str; 5] = ["cod", "codul", "code", "otp", "pin"];
    const YOURS: [&str; 14] = [
        "comanda ta", "comanda dvs", "comanda dumneavoastra", "comenzii tale", "factura ta", "factura dvs", "coletul tau",
        "coletul dvs", "contul tau", "your order", "your invoice", "your receipt", "your package", "your account",
    ];
    let subject = text::sort_key(subject);
    let subject = subject.trim_start();
    let words = || subject.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    let starts = |list: &[&str]| words().any(|w| list.iter().any(|start| w.starts_with(start)));
    if INVITATION.iter().any(|start| subject.starts_with(start)) {
        return Topic::Invitation;
    }
    if starts(&OFFER) || words().any(|w| SALE.contains(&w)) || subject.contains('%') {
        return Topic::Offer;
    }
    if YOURS.iter().any(|own| subject.contains(own)) {
        return Topic::Own;
    }
    if !starts(&BUSINESS) && !words().any(|w| CODES.contains(&w)) {
        return Topic::Other;
    }
    // „Comanda 10482”, „Codul tău este 482913”
    let numbered = words().any(|w| w.len() >= 4 && w.bytes().filter(u8::is_ascii_digit).count() >= 4);
    if numbered { Topic::Own } else { Topic::Business }
}

/// Ce se știe despre un mesaj.
#[derive(Debug, Clone, Copy)]
pub struct Evidence<'a> {
    pub address: &'a str,
    pub subject: &'a str,
    /// Cât timp antetul nu e citit, doar ce se știe altfel.
    pub signals: Signals,
    pub category: Option<Category>,
}

impl Evidence<'_> {
    /// Semnele unui om sunt destule: nici Gmail nu mai are ce spune.
    pub fn is_certain(&self) -> bool {
        self.signals.has(Signals::ANSWERS | Signals::REPORT) || self.is_by_hand(Sender::of(self.address))
    }

    fn is_by_hand(&self, from: Sender) -> bool {
        const MANY: Signals = Signals(Signals::UNSUBSCRIBE.0 | Signals::LIST.0 | Signals::DISCUSSION.0 | Signals::CAMPAIGN.0);
        let s = self.signals;
        let answer = s.has(Signals::REPLY) && !s.has(Signals::AUTO | Signals::REPLIED | Signals::BULK | Signals::PROGRAM);
        // GitHub și LinkedIn pun References și la anunțuri, dar nu trimit din Outlook.
        let able = !from.is_machine() || (from == Sender::Social && s.has(Signals::HAND) && !s.has(Signals::AUTO | Signals::BULK));
        // Un grup de familie arată ca orice listă, dar în el scriu tot oameni.
        let list = s.has(MANY) && (!s.has(Signals::GROUP) || s.has(Signals::CAMPAIGN));
        able && !list && (s.has(Signals::HAND) || answer)
    }
}

/// De la cine e mesajul, după antet, adresă, subiect și Gmail.
pub fn decide(e: &Evidence) -> Kind {
    use Kind::{Newsletter, Notification, Person};
    let s = e.signals;
    let from = Sender::of(e.address);
    if s.has(Signals::REPORT) {
        return Notification;
    }
    if s.has(Signals::ANSWERS) || e.is_by_hand(from) {
        return Person;
    }
    // Grupul firmei sau o discuție în care utilizatorul e chemat pe nume.
    if s.has(Signals::DISCUSSION) && s.has(Signals::COLLEAGUE | Signals::DIRECT) && !from.is_machine() {
        return Person;
    }
    let many = s.has(Signals::UNSUBSCRIBE | Signals::LIST | Signals::DISCUSSION | Signals::CAMPAIGN);
    // SUPPRESS singur nu ajunge: îl pun și serverele Exchange la mesajele oamenilor.
    let automatic = s.has(Signals::AUTO | Signals::BULK) || (from != Sender::Someone && s.has(Signals::SUPPRESS));
    match e.category {
        Some(Category::Promotions) => return Newsletter,
        Some(Category::Forums) if !from.is_machine() => return Newsletter,
        // O factură scrisă de mână ajunge și ea la „Noutăți”.
        Some(Category::Notices) if many || automatic || from != Sender::Someone => return Notification,
        _ => {}
    }
    if from == Sender::Someone && !many && !automatic && !s.has(Signals::PROGRAM) {
        return Person;
    }
    let topic = topic(e.subject);
    let advert = topic == Topic::Offer || (from == Sender::Marketing && topic != Topic::Own);
    if many {
        let own = match topic {
            Topic::Own => true,
            Topic::Business => from != Sender::Someone,
            _ => false,
        };
        let notice = own || matches!(from, Sender::Alert | Sender::Social) || s.has(Signals::AUTO);
        return if notice && !advert { Notification } else { Newsletter };
    }
    if automatic || from.is_machine() {
        return match topic {
            // Google trimite invitația în numele celui care o face.
            Topic::Invitation if from == Sender::Someone => Person,
            _ if advert => Newsletter,
            _ => Notification,
        };
    }
    if from == Sender::Marketing {
        return if advert { Newsletter } else { Notification };
    }
    let business = matches!(topic, Topic::Own | Topic::Business);
    if from == Sender::Office && s.has(Signals::REPLIED) {
        return Notification;
    }
    // Un formular de pe un site trimite și el în numele cuiva; o confirmare vorbește despre comandă.
    if business && (s.has(Signals::PROGRAM) || (from == Sender::Office && e.category != Some(Category::Primary))) {
        return Notification;
    }
    Person
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::{Newsletter, Notification, Person};

    /// Antet, așa cum ajunge de la server: From, Subject și restul rândurilor.
    fn judge(from: &str, subject: &str, rest: &str, category: Option<Category>) -> Kind {
        let head = format!("From: {from}\nSubject: {subject}\n{rest}");
        let address = from.rsplit('<').next().unwrap().trim_end_matches('>');
        decide(&Evidence { address, subject, signals: signals(&head), category })
    }

    const IPHONE: &str = "X-Mailer: iPhone Mail (22C152)\nMessage-ID: <A1B2@icloud.com>";
    const OUTLOOK: &str = "Message-ID: <AM0PR04MB1@AM0PR04MB1.eurprd04.prod.outlook.com>\nX-Auto-Response-Suppress: DR, OOF";
    const GMAIL: &str = "Message-ID: <CAF=x+1@mail.gmail.com>";
    const LIST: &str = "List-Unsubscribe: <https://x.example/u/1>, <mailto:u@x.example>\nList-Unsubscribe-Post: List-Unsubscribe=One-Click";
    const AUTO: &str = "Auto-Submitted: auto-generated";

    #[test]
    fn people_stay_people() {
        let discussion = "List-Id: Echipa <echipa.firma.example>\nList-Post: <https://groups.google.com/a/x>, <mailto:echipa@firma.example>\nPrecedence: list\nList-Unsubscribe: <mailto:x@y.example>";
        for (from, subject, rest) in [
            ("Ana Pop <ana.pop@gmail.com>", "Weekend", GMAIL),
            ("Ana <ana@icloud.com>", "Sent from my iPhone", IPHONE),
            ("Dan <dan@firma.example>", "Contract", OUTLOOK),
            ("Maria <maria@yahoo.com>", "poze", "X-Mailer: WebService/1.1.21 YMailNovation"),
            // Fără niciun semn, nici bun, nici rău.
            ("Ion <ion@example.com>", "Salut", ""),
            ("Ion <ion@example.com>", "", ""),
            // O firmă mică scrie de mână, de la adresa ei de comenzi.
            ("Tâmplăria Stejar <office@stejar.example>", "Oferta pentru uși", "User-Agent: Roundcube Webmail/1.6.5"),
            ("Tâmplăria Stejar <comenzi@stejar.example>", "Comanda ta 10482 e gata", "User-Agent: Mozilla Thunderbird"),
            ("Stejar <comenzi@stejar.example>", "Re: Comanda 10482", "In-Reply-To: <a@b.example>"),
            ("Stejar <contact@stejar.example>", "Întrebare despre uși", ""),
            // Factura de la contabilă, cu și fără program recunoscut.
            ("Ana Pop <ana.pop@contabil.example>", "Factura pe luna decembrie", OUTLOOK),
            ("Ana Pop <ana.pop@contabil.example>", "Factura 2041 pe luna decembrie", ""),
            // Invitațiile vin în numele celui care le face, inclusiv prin Google.
            ("Dan <dan@firma.example>", "Invitation: Ședință @ Mon Jan 5", AUTO),
            ("Dan <dan@firma.example>", "Invitație: Ședință", OUTLOOK),
            ("Dan <dan@firma.example>", "Răspuns automat: sunt în concediu", "Auto-Submitted: auto-replied\nReturn-Path: <>"),
            // Grupul de lucru al firmei.
            ("Dan <dan@firma.example>", "Planul de luni", discussion),
            // Un formular de pe site, scris de un om.
            ("Client <client@gmail.com>", "Mesaj de pe site", "X-Mailer: PHPMailer 6.8.0 (https://github.com/PHPMailer/PHPMailer)"),
            // Nume care doar seamănă cu niște cuvinte ale programelor.
            ("Andrei Promoteanu <andrei.promoteanu@example.com>", "Salut", ""),
        ] {
            assert_eq!(judge(from, subject, rest, None), Person, "{from}: {subject}");
        }
    }

    /// Servicii de mail pentru oameni care pun semne de mesaj în masă la fiecare mesaj.
    #[test]
    fn marks_of_mail_services_do_not_hide_people() {
        for (from, rest) in [
            ("radu@fastmail.com", "User-Agent: Cyrus-JMAP/3.11.0-alpha0\nFeedback-ID: i8771445c:Fastmail"),
            ("elena@proton.me", "Feedback-ID: 28156357:user:proton"),
            ("mihai@firma.example", "Feedback-ID: rr080112279fd8c5:zu08011227:ZohoMail"),
            ("ioana@primaria.example", "X-Auto-Response-Suppress: DR, OOF, AutoReply\nMessage-ID: <9f3c@primaria.example>"),
            ("jane@github.com", GMAIL),
            ("treed@linkedin.com", OUTLOOK),
        ] {
            assert_eq!(judge(from, "Salut", rest, None), Person, "{from}");
        }
        let calendar = format!("{AUTO}\nMessage-ID: <calendar-1@google.com>");
        assert_eq!(judge("dan@gmail.com", "Eveniment anulat: Cafea", &calendar, None), Person);
        assert_eq!(judge("calendar-notification@google.com", "Notificare: Cafea", &calendar, None), Notification);
        assert_eq!(judge("invitations@linkedin.com", "Ana vrea să se conecteze", "References: <a@linkedin.com>", None), Notification);
        assert_eq!(judge("salut@magazin.example", "Salut", "Feedback-ID: 1.eu:AmazonSES", None), Notification);
        assert!(is_machine("newsletter@x.example") && !is_machine("jane@github.com") && is_machine("noreply@github.com"));
    }

    #[test]
    fn a_family_group_is_made_of_people() {
        let group = |host: &str| {
            format!("List-ID: <familie.{host}>\nList-Post: <https://groups.google.com/group/familie/post>, <mailto:familie@{host}>\nPrecedence: list\nList-Unsubscribe: <mailto:x+unsubscribe@{host}>")
        };
        let google = group("googlegroups.com");
        assert_eq!(judge("matusa@gmail.com", "Crăciun", &format!("{google}\n{GMAIL}"), None), Person);
        assert_eq!(judge("matusa@yahoo.com", "Re: Crăciun", &format!("{google}\nIn-Reply-To: <a@yahoo.com>"), Some(Category::Forums)), Person);
        assert_eq!(judge("stiri@ziar.example", "Știrile zilei", &google, None), Newsletter);
        assert_eq!(judge("ion@gmail.com", "Bug", &format!("{}\n{GMAIL}", group("lists.example.org")), None), Newsletter);
    }

    #[test]
    fn programs_announce_things() {
        let github = "List-ID: atelier/site <site.atelier.github.com>\nList-Post: <mailto:reply+AB@reply.github.com>\nPrecedence: list\nList-Unsubscribe: <mailto:unsub+AB@reply.github.com>\nIn-Reply-To: <atelier/site/issues/48@github.com>";
        let both = format!("{LIST}\nFeedback-ID: 1.eu-west-1.abc:AmazonSES");
        for (from, subject, rest) in [
            ("Banca <alerte@banca.example>", "Plată cu cardul: 84,20 lei", ""),
            ("Banca <noreply@banca.example>", "Extrasul de cont pe noiembrie", AUTO),
            ("Curier <no-reply@curier.example>", "Coletul 77300 ajunge azi", ""),
            ("Curier <nu-raspunde@curier.example>", "AWB 77300", "X-Mailer: PHPMailer 6.8"),
            // Au și dezabonare, dar vorbesc despre comanda sau contul cuiva.
            ("Magazin <comenzi@magazin.example>", "Comanda ta 55120 a fost confirmată", both.as_str()),
            ("Magazin <salut@magazin.example>", "Your order #10482 has shipped", LIST),
            ("Magazin <noreply@magazin.example>", "Factura pentru luna decembrie", LIST),
            ("Magazin <comenzi@magazin.example>", "Comanda 55120 a fost plasată", ""),
            ("GitHub <notifications@github.com>", "Re: [atelier/site] Pagina nu se deschide (#48)", github),
            ("Ana Pop via LinkedIn <messages-noreply@linkedin.com>", "Ana ți-a trimis un mesaj", LIST),
            ("Facebook <notification@facebookmail.com>", "Radu a comentat", LIST),
            ("Google Calendar <calendar-notification@google.com>", "Notification: Ședință @ Mon", AUTO),
            ("Serviciu <salut@serviciu.example>", "Codul tău este 482913", AUTO),
            ("Google <no-reply@accounts.google.com>", "Alertă de securitate", "Feedback-ID: x:account-notifier"),
            ("Mail Delivery System <MAILER-DAEMON@server.example>", "Undelivered Mail Returned to Sender",
             "Content-Type: multipart/report; report-type=delivery-status\nAuto-Submitted: auto-replied\nReferences: <a@b.example>"),
            ("Suport <support@firma.example>", "Am primit cererea ta", "Auto-Submitted: auto-replied\nIn-Reply-To: <a@b.example>"),
            ("Jira <jira@firma.atlassian.net>", "[JIRA] (AB-12) Pagina nouă", "Precedence: bulk\nAuto-Submitted: auto-generated"),
        ] {
            assert_eq!(judge(from, subject, rest, None), Notification, "{from}: {subject}");
        }
    }

    #[test]
    fn newsletters_are_told_apart() {
        let substack = "List-Id: <autor.substack.com>\nList-Post: <https://autor.substack.com/p/articol>\nList-Unsubscribe: <https://autor.substack.com/u>";
        let mailchimp = format!("{LIST}\nX-Mailer: Mailchimp Mailer - **CID1**\nX-MC-User: abc\nX-Campaign: mailchimpabc");
        let list = "List-Id: <debian-user.lists.debian.org>\nList-Post: <mailto:debian-user@lists.debian.org>\nPrecedence: list";
        for (from, subject, rest) in [
            ("Autor <autor@substack.com>", "De ce scriem", substack),
            ("Atelier <salut@atelier.example>", "Noutățile lunii", mailchimp.as_str()),
            ("Atelier <hello@atelier.example>", "How we order our books", LIST),
            ("Studio <contact@studio.example>", "Program de iarnă", "X-Mailer: Sendinblue\nList-Unsubscribe: <https://x.example>"),
            // Promoțiile unui magazin, chiar dacă pomenesc comenzi sau livrare.
            ("Magazin <noreply@magazin.example>", "Reduceri de până la 50%", LIST),
            ("Magazin <comenzi@magazin.example>", "Livrare gratuită la orice comandă", LIST),
            ("Magazin <newsletter@magazin.example>", "Ultimele zile", ""),
            ("Magazin <noutati@magazin.example>", "Au venit bocancii", "Precedence: bulk"),
            ("Revista <noreply@revista.example>", "Cinci articole de citit", LIST),
            ("Cineva <cineva@gmail.com>", "Re: apt nu pornește", list),
        ] {
            assert_eq!(judge(from, subject, rest, None), Newsletter, "{from}: {subject}");
        }
    }

    #[test]
    fn the_user_and_gmail_have_a_word() {
        let decide = |address, signals, category| decide(&Evidence { address, subject: "Salut", signals, category });
        let many = Signals::UNSUBSCRIBE | Signals::LIST;
        assert_eq!(decide("a@x.example", many | Signals::ANSWERS, None), Person);
        assert_eq!(decide("a@x.example", many | Signals::ANSWERS, Some(Category::Promotions)), Person);
        // O adresă care nu există nu devine om fiindcă pomenește mesajul trimis.
        assert_eq!(decide("a@x.example", Signals::REPORT | Signals::ANSWERS, None), Notification);
        let discussion = Signals::LIST | Signals::DISCUSSION;
        assert_eq!(decide("a@x.example", discussion | Signals::DIRECT, Some(Category::Forums)), Person);
        assert_eq!(decide("a@x.example", discussion, None), Newsletter);

        let nothing = Signals::default();
        assert_eq!(decide("a@x.example", nothing, Some(Category::Promotions)), Newsletter);
        assert_eq!(decide("a@x.example", many, Some(Category::Notices)), Notification);
        assert_eq!(decide("office@x.example", nothing, Some(Category::Notices)), Notification);
        assert_eq!(decide("a@x.example", nothing, Some(Category::Primary)), Person);
        // Un om pus de Gmail la grămadă rămâne om.
        for category in Category::ASKED {
            assert_eq!(decide("a@x.example", Signals::HAND, Some(category)), Person);
            assert_eq!(decide("a@x.example", Signals::REPLY, Some(category)), Person);
        }
        assert_eq!(decide("a@x.example", nothing, Some(Category::Notices)), Person);
        for category in Category::ASKED.into_iter().chain([Category::Primary]) {
            assert_eq!(Category::from_id(category.id()), Some(category));
        }
        assert!(is_machine("No-Reply@x.example") && !is_machine("comenzi@x.example"));
    }

    #[test]
    fn odd_headers_say_nothing() {
        for head in ["", ":", "fără două puncte", "List-Unsubscribe:", "Auto-Submitted: no", "Precedence: normal",
                     "X-Auto-Response-Suppress: None", "X-Mailer: necunoscut", "From: @"] {
            assert_eq!(signals(head), Signals::default(), "{head}");
        }
        assert_eq!(signals("LIST-ID: <a.x.example>\nFrom: A <a@X.example>"), Signals::LIST | Signals::COLLEAGUE);
        assert_eq!(signals("From: @\nList-Id: <>"), Signals::LIST);
        assert_eq!(signals("List-Id: <a.gmail.community>\nFrom: a@gmail.com"), Signals::LIST);
        for address in ["", "@", "noreply", "ș@ț", "a@b@c"] {
            judge(address, "%", LIST, None);
        }
    }
}
