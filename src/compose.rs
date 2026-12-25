//! Construiește mesajul care pleacă. Nu știe nimic despre rețea.

use encodify::qp;
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address as Header;
use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::message_id::MessageId;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::MimePart;
use tokio_rustls::rustls::crypto::aws_lc_rs;

/// Câte mesaje anterioare păstrăm în References: primul și ultimele.
const MAX_REFERENCES: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub email: String,
}

pub struct Attachment {
    pub name: String,
    /// De exemplu `application/pdf`; gol înseamnă necunoscut.
    pub mime: String,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Draft {
    pub from: Person,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub bcc: Vec<Person>,
    pub subject: String,
    pub body: String,
    /// Message-ID-ul mesajului la care se răspunde.
    pub in_reply_to: Option<String>,
    /// References din acel mesaj, în ordine.
    pub references: Vec<String>,
    pub attachments: Vec<Attachment>,
    /// La retrimiterea unui mesaj nesigur: același Message-ID, ca destinatarul să
    /// poată recunoaște dublura.
    pub message_id: Option<String>,
    /// Răspunsul la o invitație (iCalendar), alături de text.
    pub calendar: Option<String>,
}

/// Mesajul gata de trimis. `raw` este exact ce pleacă prin SMTP și exact ce se
/// salvează în Trimise.
#[derive(Debug)]
pub struct Outgoing {
    pub from: String,
    /// To, Cc și Bcc, fără dubluri.
    pub recipients: Vec<String>,
    /// Fără `<` și `>`.
    pub message_id: String,
    pub raw: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeError {
    NoRecipients,
    InvalidAddress(String),
}

/// Partea dinainte de @ trece uneori de cele 64 de semne din standard: la invitațiile din iCloud, de exemplu.
const MAX_ADDRESS: usize = 254;

/// Verifică o adresă și o întoarce fără spațiile de la capete. Acceptă doar ce
/// se poate pune fără risc într-o comandă SMTP: ASCII, fără spații, ghilimele,
/// paranteze sau caractere de control.
pub fn valid_address(email: &str) -> Option<&str> {
    let email = email.trim();
    let (local, domain) = email.rsplit_once('@')?;
    let local_ok = !local.is_empty()
        && email.len() <= MAX_ADDRESS
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~.".contains(&b));
    let domain_ok = domain.len() <= 253
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    (local_ok && domain_ok).then_some(email)
}

/// Un singur rând, fără caractere de control: un CR/LF lipit din altă parte nu
/// poate adăuga antete.
fn one_line(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    text.trim().to_owned()
}

/// Message-ID-urile vin din mesaje primite, deci nu sunt de încredere.
fn clean_id(id: &str) -> Option<String> {
    let id = id.trim().trim_start_matches('<').trim_end_matches('>');
    let ok = !id.is_empty()
        && id.len() <= 250
        && id
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'<' && b != b'>');
    ok.then(|| id.to_owned())
}

/// 128 de biți aleatori și domeniul expeditorului: fără numele calculatorului
/// și fără oră.
fn new_message_id(from: &str) -> String {
    let domain = from.rsplit_once('@').map_or("localhost", |(_, d)| d);
    format!("{}@{domain}", random_name())
}

/// 128 de biți aleatori, în hexazecimal.
pub fn random_name() -> String {
    let mut bytes = [0u8; 16];
    aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut bytes)
        .expect("generatorul aleator al sistemului");
    format!("{:032x}", u128::from_be_bytes(bytes))
}

fn checked(people: Vec<Person>) -> Result<Vec<Person>, ComposeError> {
    people
        .into_iter()
        .map(|p| match valid_address(&p.email) {
            Some(email) => Ok(Person {
                name: one_line(&p.name),
                email: email.to_owned(),
            }),
            None => Err(ComposeError::InvalidAddress(one_line(&p.email))),
        })
        .collect()
}

fn header<'x>(p: &Person) -> Header<'x> {
    let name = (!p.name.is_empty()).then(|| p.name.clone());
    Header::new_address(name, p.email.clone())
}

fn list<'x>(people: &[Person]) -> Header<'x> {
    Header::new_list(people.iter().map(header).collect())
}

/// Tipul ales pentru atașament. Textul, mesajele și tipurile compuse pleacă drept
/// octeți simpli, ca fișierul să ajungă neschimbat.
fn attachment_type(mime: &str) -> &str {
    let safe = mime.split_once('/').is_some_and(|(a, b)| {
        let token = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+-._".contains(&c))
        };
        token(a)
            && token(b)
            && !["text", "message", "multipart"]
                .iter()
                .any(|t| a.eq_ignore_ascii_case(t))
    });
    if safe {
        mime
    } else {
        "application/octet-stream"
    }
}

pub fn build(draft: Draft) -> Result<Outgoing, ComposeError> {
    let from = checked(vec![draft.from])?.remove(0);
    let (to, cc, bcc) = (checked(draft.to)?, checked(draft.cc)?, checked(draft.bcc)?);

    let mut recipients: Vec<String> = Vec::new();
    for p in to.iter().chain(&cc).chain(&bcc) {
        if !recipients.iter().any(|r| r.eq_ignore_ascii_case(&p.email)) {
            recipients.push(p.email.clone());
        }
    }
    if recipients.is_empty() {
        return Err(ComposeError::NoRecipients);
    }

    let message_id = draft
        .message_id
        .as_deref()
        .and_then(clean_id)
        .unwrap_or_else(|| new_message_id(&from.email));
    let mut message = MessageBuilder::new()
        .message_id(message_id.clone())
        .date(mail_builder::headers::date::Date::now())
        .from(header(&from))
        .subject(one_line(&draft.subject));
    // Bcc nu intră niciodată în antete, doar în `recipients`.
    message = if to.is_empty() && cc.is_empty() {
        message.header("To", Raw::new("undisclosed-recipients:;"))
    } else if to.is_empty() {
        message
    } else {
        message.to(list(&to))
    };
    if !cc.is_empty() {
        message = message.cc(list(&cc));
    }

    if let Some(parent) = draft.in_reply_to.as_deref().and_then(clean_id) {
        let mut thread: Vec<String> = draft
            .references
            .iter()
            .filter_map(|r| clean_id(r))
            .collect();
        thread.retain(|id| *id != parent);
        thread.push(parent.clone());
        if thread.len() > MAX_REFERENCES {
            thread.drain(1..=thread.len() - MAX_REFERENCES);
        }
        message = message
            .in_reply_to(parent)
            .references(MessageId::new_list(thread.into_iter()));
    }

    let mut body = draft.body.replace("\r\n", "\n").replace('\r', "\n");
    if !body.ends_with('\n') {
        body.push('\n');
    }
    // Lăsat să aleagă, mail-builder pune textele scurte cu diacritice în base64
    // și nu le trece rândurile la CRLF. Quoted-printable rezolvă și rândurile lungi.
    let text = MimePart::new("text/plain", qp::BODY.encode(&body)).transfer_encoding("quoted-printable");
    message.text_body = Some(text);
    // Calendarul organizatorului caută răspunsul lângă text, unde stă de obicei html-ul, nu într-un atașament.
    message.html_body = draft.calendar.map(|calendar| {
        let kind = ContentType::new("text/calendar").attribute("method", "REPLY").attribute("charset", "utf-8");
        MimePart::new(kind, qp::BODY.encode(&calendar)).transfer_encoding("quoted-printable")
    });
    for a in &draft.attachments {
        let kind = ContentType::new(attachment_type(&a.mime));
        // Numai numele, niciodată calea de pe disc.
        let name = match one_line(a.name.rsplit(['/', '\\']).next().unwrap_or_default()) {
            n if n.is_empty() => tr!("fișier" => "atașament").to_owned(),
            n => n,
        };
        message
            .attachments
            .get_or_insert_default()
            .push(MimePart::new(kind, a.data.as_slice()).attachment(name));
    }

    let mut raw = Vec::new();
    message.serialize(&mut raw);
    Ok(Outgoing {
        from: from.email,
        recipients,
        message_id,
        raw,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_parser::MessageParser;

    fn p(name: &str, email: &str) -> Person {
        Person {
            name: name.into(),
            email: email.into(),
        }
    }

    fn draft() -> Draft {
        Draft {
            from: p("Ștefan Țîrlea", "stefan@example.org"),
            to: vec![
                p("Ana Brânză, \"șefa\"", "ana@example.com"),
                p("", "ion@example.com"),
            ],
            cc: vec![p("Zoë", "zoe@example.net")],
            bcc: vec![p("Secret", "ascuns@example.net"), p("", "ION@example.com")],
            subject: "Întâlnire mâine: ședință și țuică".into(),
            body: "Bună, Ană!\n\n.punct la început\nCu drag,\nȘtefan".into(),
            in_reply_to: Some("<parinte@example.com>".into()),
            references: vec!["radacina@example.com".into()],
            ..Draft::default()
        }
    }

    fn text(o: &Outgoing) -> &str {
        std::str::from_utf8(&o.raw).expect("ascii")
    }

    #[test]
    fn diacritics_and_threading() {
        let o = build(draft()).unwrap();
        println!("{}", text(&o));
        assert!(o.raw.is_ascii());
        assert!(text(&o).lines().all(|l| l.len() <= 78));
        assert!(!text(&o).replace("\r\n", "").contains(['\r', '\n']));
        assert!(o.raw.ends_with(b"\r\n"));

        let m = MessageParser::new().parse(&o.raw).unwrap();
        assert_eq!(m.subject(), Some("Întâlnire mâine: ședință și țuică"));
        assert_eq!(
            m.from().unwrap().first().unwrap().name(),
            Some("Ștefan Țîrlea")
        );
        let to = m.to().unwrap();
        assert_eq!(to.first().unwrap().name(), Some("Ana Brânză, \"șefa\""));
        assert_eq!(to.iter().count(), 2);
        assert_eq!(m.message_id(), Some(o.message_id.as_str()));
        assert!(o.message_id.ends_with("@example.org"));
        assert_eq!(
            m.in_reply_to().unwrap().first(),
            Some("parinte@example.com")
        );
        assert_eq!(
            m.references().unwrap().iter().collect::<Vec<_>>(),
            ["radacina@example.com", "parinte@example.com"]
        );
        assert!(m.date().is_some());
        assert_eq!(
            m.body_text(0).unwrap().replace("\r\n", "\n"),
            "Bună, Ană!\n\n.punct la început\nCu drag,\nȘtefan\n"
        );
    }

    #[test]
    fn an_answer_to_an_invitation_goes_beside_the_text() {
        use crate::invite::{Answer, reply, tests::GOOGLE};
        let calendar = reply(GOOGLE, "eu@example.com", "Ștefan Țîrlea", Answer::Yes, 0).unwrap();
        let file = || Attachment { name: "a.pdf".into(), mime: "application/pdf".into(), data: b"%PDF".to_vec() };
        for files in [vec![], vec![file()]] {
            let count = files.len();
            let o = build(Draft { calendar: Some(calendar.clone()), attachments: files, ..draft() }).unwrap();
            assert!(o.raw.is_ascii() && text(&o).lines().all(|l| l.len() <= 78));
            assert!(text(&o).contains("Content-Type: text/calendar; method=\"REPLY\"; charset=\"utf-8\"\r\n"), "{}", text(&o));
            assert!(text(&o).contains("Content-Type: multipart/alternative"));
            assert_eq!(text(&o).matches("Content-Disposition: attachment").count(), count);
            let (content, _) = crate::imap::content(&o.raw, None);
            assert_eq!(content.invite.as_deref(), Some(calendar.as_str()));
            assert_eq!(content.parts.len(), 1 + count);
            assert!(content.text.starts_with("Bună, Ană!") && content.html.is_none());
        }
    }

    #[test]
    fn bcc_only_in_envelope() {
        let o = build(draft()).unwrap();
        assert_eq!(
            o.recipients,
            [
                "ana@example.com",
                "ion@example.com",
                "zoe@example.net",
                "ascuns@example.net"
            ]
        );
        assert!(
            !text(&o)
                .lines()
                .any(|l| l.to_lowercase().starts_with("bcc"))
        );
        assert!(!text(&o).contains("ascuns") && !text(&o).contains("Secret"));

        let only = build(Draft {
            from: p("", "a@example.org"),
            bcc: vec![p("", "x@example.net")],
            ..Draft::default()
        })
        .unwrap();
        println!("{}", text(&only));
        assert!(text(&only).contains("To: undisclosed-recipients:;\r\n"));
        assert!(!text(&only).contains("x@example.net"));
    }

    #[test]
    fn nothing_private_in_headers() {
        let o = build(draft()).unwrap();
        let lower = text(&o).to_lowercase();
        for bad in ["user-agent", "x-mailer", "localhost"] {
            assert!(!lower.contains(bad), "{bad}");
        }
        if let Ok(h) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
            assert!(!lower.contains(&h.trim().to_lowercase()));
        }
    }

    #[test]
    fn injection() {
        let mut d = draft();
        d.subject = "Salut\r\nBcc: hot@evil.test\r\n\r\ncorp".into();
        d.from.name = "X\r\nX-Rau: 1".into();
        d.to[0].name = "Y\nX-Rau: 2".into();
        d.in_reply_to = Some("a@b\r\nX-Rau: 3".into());
        d.attachments.push(Attachment {
            name: "a\r\nX-Rau: 4.txt".into(),
            mime: "text/plain\r\nX-Rau: 5".into(),
            data: b"x".to_vec(),
        });
        let o = build(d).unwrap();
        println!("{}", text(&o));
        assert!(
            !text(&o)
                .lines()
                .any(|l| l.starts_with("X-Rau") || l.starts_with("Bcc"))
        );
        assert!(!text(&o).contains("In-Reply-To"));
        for bad in [
            "a@b\r\nRCPT TO:<x@y>",
            "a b@c.ro",
            "a@b>",
            "<a@b",
            "fără@b.ro",
            "a@",
            "@b",
            "a@-b.ro",
            "a@b..ro",
            "a",
        ] {
            let mut d = draft();
            d.to[0].email = bad.into();
            assert!(
                matches!(build(d), Err(ComposeError::InvalidAddress(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn long_lines() {
        for body in ["a".repeat(5000), "cuvânt ".repeat(900), "word ".repeat(900)] {
            let o = build(Draft {
                body: body.clone(),
                ..draft()
            })
            .unwrap();
            assert!(text(&o).lines().all(|l| l.len() <= 78));
            let m = MessageParser::new().parse(&o.raw).unwrap();
            assert_eq!(m.body_text(0).unwrap().trim_end_matches(['\r', '\n']), body);
        }
        let o = build(Draft {
            body: "spațiu la capăt  \r\ntab\t\rsfârșit".into(),
            ..draft()
        })
        .unwrap();
        let m = MessageParser::new().parse(&o.raw).unwrap();
        assert_eq!(
            m.body_text(0).unwrap().replace("\r\n", "\n"),
            "spațiu la capăt  \ntab\t\nsfârșit\n"
        );
    }

    #[test]
    fn attachments() {
        let long = format!("{} – ofertă.pdf", "Mâncăruri și băuturi ".repeat(8));
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 256) as u8).collect();
        let mixed = b"a\nb\r\nc\rd".to_vec();
        let mut d = draft();
        for (name, mime, data) in [
            ("/home/cineva/Factură țară.pdf", "application/pdf", &data),
            (&long, "application/pdf", &data),
            ("note.txt", "text/plain", &mixed),
        ] {
            d.attachments.push(Attachment {
                name: name.into(),
                mime: mime.into(),
                data: data.clone(),
            });
        }
        let o = build(d).unwrap();
        let cut = text(&o)
            .lines()
            .filter(|l| l.contains("name"))
            .collect::<Vec<_>>();
        println!("{cut:#?}");
        assert!(!text(&o).contains("cineva"));
        assert!(text(&o).lines().all(|l| l.len() <= 78));
        let m = MessageParser::new().parse(&o.raw).unwrap();
        let got: Vec<_> = m
            .attachments()
            .map(|a| (a.attachment_name().unwrap(), a.decoded().into_owned()))
            .collect();
        assert_eq!(got[0], ("Factură țară.pdf", data.clone()));
        assert_eq!(got[1], (long.as_str(), data.clone()));
        assert_eq!(got[2], ("note.txt", mixed.clone()));
    }

    #[test]
    fn a_nameless_attachment_gets_one_in_the_language_of_the_interface() {
        for (language, name) in [("ro", "atașament"), ("en", "attachment")] {
            let mut d = draft();
            d.attachments.push(Attachment { name: "/".into(), mime: String::new(), data: b"a".to_vec() });
            let o = crate::i18n::testing::with(language, || build(d)).unwrap();
            let m = MessageParser::new().parse(&o.raw).unwrap();
            assert_eq!(m.attachments().next().unwrap().attachment_name(), Some(name));
        }
    }

    #[test]
    fn long_threads_keep_root_and_recent() {
        let mut d = draft();
        d.references = (0..100).map(|i| format!("{i}@example.com")).collect();
        let o = build(d).unwrap();
        let m = MessageParser::new().parse(&o.raw).unwrap();
        let r = m.references().unwrap().iter().collect::<Vec<_>>();
        assert_eq!(r.len(), 20);
        assert_eq!(
            (r[0], r[1], r[19]),
            ("0@example.com", "82@example.com", "parinte@example.com")
        );
    }
}
