//! Tipurile de date folosite în toată aplicația.

use std::path::PathBuf;

use crate::compose::Person;
use crate::kinds::Signals;
use crate::login::Login;
use crate::provider::Provider;
use crate::text;

#[derive(Debug, Clone)]
pub struct NewAccount {
    /// Numele contului în aplicație, de exemplu „Gmail”.
    pub name: String,
    /// Numele persoanei, afișat destinatarilor.
    pub full_name: String,
    pub email: String,
    pub provider: Provider,
    pub username: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub login: Login,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: i64,
    /// Index în paleta de culori a conturilor (0-7).
    pub color: u8,
    pub settings: NewAccount,
    /// Textul pus sub mesajele noi; poate avea mai multe rânduri. Gol înseamnă fără semnătură.
    pub signature: String,
}

/// Un mesaj așa cum vine de pe server, fără conținut.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Header {
    pub uid: u32,
    pub from_name: String,
    pub from_addr: String,
    /// Adresele din Către și Cc, separate prin virgulă.
    pub recipients: String,
    pub subject: String,
    /// Secunde Unix.
    pub date: i64,
    pub flags: Flags,
    pub has_attachments: bool,
    /// Citit doar la sincronizare, nu și pentru listă.
    pub thread: Thread,
    /// La fel: după ele se hotărăște `Message::kind`.
    pub signals: Signals,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
}

/// De la cine vine un mesaj, pentru gruparea din Inbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    #[default]
    Person,
    Notification,
    Newsletter,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Person, Self::Notification, Self::Newsletter];

    /// Numărul din baza de date.
    pub fn id(self) -> i64 {
        self as i64
    }

    pub fn from_id(id: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }
}

/// Rostul unui dosar, același la toți furnizorii.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Inbox,
    Archive,
    Sent,
    Drafts,
    Junk,
    Trash,
    Other,
}

impl Role {
    /// Ordinea din bara laterală.
    pub const ALL: [Role; 7] =
        [Self::Inbox, Self::Drafts, Self::Sent, Self::Archive, Self::Junk, Self::Trash, Self::Other];

    /// Numele din baza de date.
    pub fn id(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Archive => "archive",
            Self::Sent => "sent",
            Self::Drafts => "drafts",
            Self::Junk => "junk",
            Self::Trash => "trash",
            Self::Other => "other",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|r| r.id() == id).unwrap_or(Self::Other)
    }
}

/// Un dosar al unui cont, pentru bara laterală și „Mută în…”.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    /// Numele brut de pe server, pentru comenzi.
    pub name: String,
    /// Numele pentru oameni; un dosar din altul e „Părinte / Copil”.
    pub title: String,
    pub role: Role,
    pub unread: u32,
    pub total: u32,
    /// Mesajele lui au fost descărcate cel puțin o dată.
    pub synced: bool,
    /// Serverul are mesaje mai vechi decât cele descărcate.
    pub more: bool,
}

/// Un dosar din răspunsul la LIST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub title: String,
    pub role: Role,
}

/// Un rând din lista de mesaje.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub account_id: i64,
    /// 0 pentru ciornele locale.
    pub folder_id: i64,
    /// Rolul dosarului în care se află.
    pub role: Role,
    pub header: Header,
    pub preview: String,
    /// Mesaj amânat: când se întoarce, respectiv (în celelalte liste) când s-a întors.
    pub snoozed: Option<i64>,
    /// Alegerea utilizatorului pentru expeditor, apoi ce spune mesajul, apoi o bănuială după adresă.
    pub kind: Kind,
}

impl Message {
    /// Ora după care stă mesajul în liste: cea la care s-a întors din amânare sau cea a sosirii.
    /// Ora trimiterii rămâne în `header.date`.
    pub fn when(&self) -> i64 {
        self.snoozed.unwrap_or(self.header.date)
    }

    /// Cheia după care se ordonează și se grupează lista la `Sort::Sender` și `Sort::Subject`.
    /// Titlul grupului este `text::group(&cheie)`.
    pub fn sort_key(&self, sort: Sort) -> String {
        let h = &self.header;
        match sort {
            Sort::Subject => text::subject_key(&h.subject),
            // În Trimise contează cui i s-a scris.
            _ if matches!(self.role, Role::Sent | Role::Drafts) => text::sort_key(&h.recipients),
            _ if h.from_name.is_empty() => text::sort_key(&h.from_addr),
            _ => text::sort_key(&h.from_name),
        }
    }
}

/// Ce mesaje se caută, înainte de celelalte filtre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    Role(Role),
    Folder(i64),
    /// Toate dosarele, fără Spam și Coș. Copiile aceluiași mesaj apar o singură dată.
    Everywhere,
    /// Mesajele amânate, din toate dosarele, cele care se întorc curând primele. Celelalte
    /// liste nu le arată.
    Snoozed,
}

impl Default for Scope {
    fn default() -> Self {
        Self::Role(Role::Inbox)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Sort {
    #[default]
    Newest,
    Oldest,
    Sender,
    Subject,
    /// Întâi cele necitite, apoi cele mai noi.
    Unread,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub scope: Scope,
    pub sort: Sort,
    /// Gol înseamnă toate conturile.
    pub accounts: Vec<i64>,
    pub unread: bool,
    pub starred: bool,
    pub attachments: bool,
    /// Adresa expeditorului.
    pub sender: Option<String>,
    /// Doar mesaje de la această dată încoace (secunde Unix).
    pub since: Option<i64>,
    /// Doar mesaje dinainte de această dată.
    pub until: Option<i64>,
    /// Mesaje care rămân în lista „Necitite” deși au fost citite între timp.
    pub keep: Vec<i64>,
    /// Text căutat în expeditor, subiect și conținutul descărcat.
    pub text: String,
    /// Mesaje găsite de server după `text`: apar și dacă aici nu se vede unde se potrivesc.
    pub found: Vec<i64>,
    /// Câte mesaje se arată cel mult; 0 înseamnă câte se arată de obicei.
    pub most: usize,
    /// Cel mult atâtea, orice s-ar fi cerut mai sus sau din dosar; 0 înseamnă fără.
    pub only: usize,
}

/// Ce trebuie știut despre un mesaj ca să i se poată răspunde.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Thread {
    /// Fără `<>`.
    pub message_id: String,
    /// Message-ID-urile din fir, separate prin spațiu.
    pub references: String,
    /// Unde cere expeditorul să se răspundă; gol înseamnă la adresa lui.
    pub reply_to: String,
}

/// O stare pe care utilizatorul o poate schimba.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Seen,
    Flagged,
    Answered,
}

/// Unde poate fi mutat un mesaj.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    Archive,
    Trash,
    Junk,
    Inbox,
    /// Un dosar al aceluiași cont.
    Folder(i64),
    /// Ștergere definitivă, permisă doar din Coș sau Spam.
    Delete,
}

impl Place {
    /// Numele din baza de date.
    pub fn id(self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Trash => "trash",
            Self::Junk => "junk",
            Self::Inbox => "inbox",
            Self::Folder(_) => "folder",
            Self::Delete => "delete",
        }
    }

    pub fn folder(self) -> Option<i64> {
        match self {
            Self::Folder(id) => Some(id),
            _ => None,
        }
    }
}

/// Un atașament primit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Part {
    /// Poziția lui între atașamentele mesajului.
    pub index: usize,
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// Face parte din text, de exemplu o imagine.
    pub inline: bool,
    /// Content-ID, fără `<>`.
    pub cid: String,
}

/// Conținutul descărcat al unui mesaj.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Content {
    pub text: String,
    pub html: Option<String>,
    pub parts: Vec<Part>,
    /// S-a descărcat doar începutul: pot exista și alte atașamente.
    pub partial: bool,
    /// Unde se cere dezabonarea, dacă expeditorul spune: o pagină `https://` sau o adresă
    /// `mailto:`. Aplicația doar o deschide, după ce utilizatorul confirmă.
    pub unsubscribe: Option<String>,
    /// Invitația din mesaj (iCalendar), așa cum a venit.
    pub invite: Option<String>,
}

/// Un mesaj în lucru, păstrat local până pleacă.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    /// Lipsește până la prima salvare.
    pub id: Option<i64>,
    pub account_id: i64,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub bcc: Vec<Person>,
    pub subject: String,
    pub body: String,
    /// Message-ID-ul mesajului la care se răspunde.
    pub in_reply_to: String,
    pub references: String,
    /// Mesajul local la care se răspunde, ca să fie marcat după trimitere.
    pub answers: Option<i64>,
    pub files: Vec<PathBuf>,
    /// Trimiterea s-a întrerupt fără confirmare: poate a plecat.
    pub unsure: bool,
    /// Message-ID-ul folosit la încercarea nesigură.
    pub message_id: Option<String>,
    /// Răspunsul la o invitație (iCalendar) trimis odată cu textul; gol la celelalte mesaje. Se
    /// scrie doar la prima salvare.
    pub calendar: String,
}
