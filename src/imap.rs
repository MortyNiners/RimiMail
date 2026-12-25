//! Comunicarea cu serverul IMAP. Nu știe nimic despre interfață sau baza de date.
//!
//! Comenzile trec prin `Session::run`, care cere răspunsul final OK. Funcțiile din
//! async-imap care întorc un flux nu îl verifică: un refuz sau o conexiune închisă
//! ar arăta ca un dosar gol.
//!
//! Nu se trimite niciodată EXPUNGE simplu sau CLOSE, care șterg definitiv și mesaje
//! marcate de alte aplicații.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_imap::error::Error as ImapError;
use async_imap::imap_proto::{
    AttributeValue, MailboxDatum, MessageSection, NameAttribute, Response, ResponseCode, SectionPath, Status,
    StatusAttribute,
};
use async_imap::types::UnsolicitedResponse;
use mail_parser::{Encoding, Message as Parsed, MessageParser, MessagePart};
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::{self, ClientConfig, pki_types::ServerName};

use crate::i18n;
use crate::kinds::{self, Category, Signals};
use crate::login::{self, Proof};
use crate::model::{Content, Flags, Header, Listed, NewAccount, Part, Place, Role, Thread};
use crate::store::{MAX_HTML, MAX_IMAGE, MAX_IMAGES};
use crate::{rich, text};

const TIMEOUT: Duration = Duration::from_secs(30);
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
/// Cât așteptăm o singură adresă a serverului.
const CONNECT_ONE: Duration = Duration::from_secs(5);
/// O adresă mai lungă nu e valabilă, iar tăiată ar fi a altcuiva.
pub const MAX_ADDRESS: usize = 320;
pub const MAX_NAME: usize = 200;
pub const MAX_SUBJECT: usize = 500;
/// Cât descărcăm cel mult dintr-un mesaj. Textul e aproape mereu la început,
/// deci atașamentele mari nu ajung în memorie.
pub const MAX_BODY: u32 = 2 * 1024 * 1024;
/// Cel mai mare mesaj descărcat întreg, pentru atașamente.
const MAX_WHOLE: usize = 60 * 1024 * 1024;
const MAX_FILE_NAME: usize = 150;
/// Cât se citește din text pentru rândul din listă.
const GLIMPSE: usize = 4096;
/// Rândurile din listă pot lipsi, deci un server care tace nu e așteptat mult: între timp nu
/// s-ar putea face nimic altceva.
const GLIMPSE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailError {
    Auth,
    /// Furnizorul nu mai recunoaște conectarea făcută în browser.
    SignIn,
    /// Microsoft a primit contul, dar nu deschide căsuța. Nu e o parolă greșită.
    NotConnected,
    /// Serverul care dă jetoanele nu poate răspunde acum.
    Busy,
    Network,
    Certificate,
    Server(String),
    Keyring(String),
    /// Utilizatorul a închis fereastra de deblocare; nu insistăm.
    KeyringLocked,
    Storage(String),
    Duplicate,
    /// Mesajul nu mai există pe server.
    Gone,
    /// Contul nu are dosarul în care ar trebui mutat mesajul.
    NoFolder(Place),
    /// Nu se poate, din motivul scris aici pentru utilizator.
    Refused(String),
}

impl MailError {
    /// Un refuz al serverului, după textul lui.
    fn refusal(text: String) -> Self {
        // La Microsoft vine și când IMAP e oprit în Outlook.com, și când e o problemă la ei.
        if text.to_uppercase().contains("AUTHENTICATED BUT NOT CONNECTED") { Self::NotConnected } else { Self::Server(text) }
    }

    /// Doar utilizatorul poate repara: altă parolă sau încă o conectare în browser.
    pub fn needs_login(&self) -> bool {
        matches!(self, Self::Auth | Self::SignIn)
    }

    /// Serverul e doar ocupat: cererea rămâne valabilă și se reia.
    pub fn is_temporary(&self) -> bool {
        const BUSY: [&str; 7] =
            ["UNAVAILABLE", "LIMIT", "INUSE", "THROTTLED", "TOO MANY", "TRY AGAIN", "TEMPORAR"];
        match self {
            Self::Network | Self::NotConnected | Self::Busy => true,
            Self::Server(text) => {
                let text = text.to_uppercase();
                BUSY.iter().any(|word| text.contains(word))
            }
            _ => false,
        }
    }

    /// O acțiune refuzată care merită repetată. O cotă sau un dosar plin nu trec de la sine.
    pub fn is_busy(&self) -> bool {
        let full = |text: &str| {
            let text = text.trim_start().to_uppercase();
            text.starts_with("[LIMIT]") || text.starts_with("[OVERQUOTA]")
        };
        match self {
            Self::NotConnected | Self::Busy => true,
            Self::Server(text) => self.is_temporary() && !full(text),
            _ => false,
        }
    }
}

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth => f.write_str(tr!("Serverul nu acceptă adresa sau parola.")),
            Self::SignIn => f.write_str(tr!("Contul cere să te conectezi din nou.")),
            Self::NotConnected => f.write_str(tr!(
                "Microsoft îți recunoaște contul, dar nu deschide căsuța. Verifică dacă IMAP e pornit în Outlook.com, la Setări, E-mail, Redirecționare și IMAP. Dacă e deja pornit, problema e la Microsoft: încearcă mai târziu."
            )),
            Self::Busy => f.write_str(tr!("Serverul e ocupat acum. Încearcă peste câteva minute.")),
            Self::Network => f.write_str(tr!("Serverul nu răspunde. Verifică internetul și adresa serverului.")),
            Self::Certificate => f.write_str(tr!("Conexiunea nu e sigură: certificatul serverului nu e valid.")),
            Self::Server(m) => f.write_str(&trf!("Serverul a răspuns cu o eroare: {error}", error = m)),
            Self::Keyring(m) => f.write_str(&trf!("Keyring-ul sistemului nu e disponibil: {error}", error = m)),
            Self::KeyringLocked => f.write_str(tr!("Keyring-ul sistemului e blocat.")),
            Self::Storage(m) => f.write_str(&trf!("Eroare la baza de date locală: {error}", error = m)),
            Self::Duplicate => f.write_str(tr!("Acest cont este deja adăugat.")),
            Self::Gone => f.write_str(tr!("Mesajul nu mai există pe server.")),
            Self::NoFolder(place) => f.write_str(match place {
                Place::Archive => tr!("Contul nu are un dosar de arhivă."),
                Place::Trash => tr!("Contul nu are un coș de gunoi."),
                Place::Junk => tr!("Contul nu are un dosar pentru spam."),
                Place::Inbox => tr!("Contul nu are un Inbox."),
                Place::Folder(_) => tr!("Dosarul ales nu mai există."),
                Place::Delete => tr!("Mesajul nu se poate șterge definitiv."),
            }),
            Self::Refused(reason) => f.write_str(reason),
        }
    }
}

/// Textul serverului, scos din descrierea bibliotecii: `code: None, info: Some("text")`.
fn explained(text: &str) -> String {
    let Some((_, info)) = text.split_once("info: ") else { return text.to_owned() };
    let said = info.strip_prefix("Some(\"").and_then(|t| t.strip_suffix("\")"));
    said.map_or_else(|| tr!("fără explicații").to_owned(), |t| t.replace("\\\"", "\"").replace("\\\\", "\\"))
}

impl From<ImapError> for MailError {
    fn from(e: ImapError) -> Self {
        match e {
            ImapError::Io(_) | ImapError::ConnectionLost => Self::Network,
            ImapError::No(m) | ImapError::Bad(m) => Self::refusal(explained(&m)),
            other => Self::Server(other.to_string()),
        }
    }
}

impl From<std::io::Error> for MailError {
    fn from(_: std::io::Error) -> Self {
        Self::Network
    }
}

impl From<rusqlite::Error> for MailError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Storage(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, MailError>;

pub trait Io: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send> Io for T {}

pub struct Session<S: Io> {
    inner: async_imap::Session<S>,
    has_idle: bool,
    has_move: bool,
    has_uidplus: bool,
    gmail: bool,
    /// Serverul a refuzat o căutare cu diacritice și a primit-o pe aceeași fără ele.
    ascii_only: bool,
    /// Dosarul s-a schimbat în timpul comenzilor noastre.
    dirty: bool,
    /// Dosarul la care se referă acum uid-urile.
    selected: Option<String>,
}

/// Dosarele contului. Cele speciale au aici numele brute cerute în comenzi.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folders {
    /// Toate cele care se pot deschide. Gol dacă răspunsul nu e de crezut.
    pub all: Vec<Listed>,
    pub archive: Option<String>,
    pub trash: Option<String>,
    pub junk: Option<String>,
    pub sent: Option<String>,
    /// Ce desparte un dosar de cel în care se află; lipsește dacă serverul nu are așa ceva.
    delimiter: Option<char>,
    /// Unele servere țin toate dosarele sub „INBOX.”.
    prefix: String,
}

impl Folders {
    /// Numele de pe server al unui dosar nou, scris de utilizator ca „Nume” sau „Părinte / Nume”.
    pub fn new_name(&self, wanted: &str) -> Result<String> {
        let refuse = |why: &str| Err(MailError::Refused(why.to_owned()));
        let parts: Vec<String> = wanted.split('/').map(|part| text::header_line(part, usize::MAX)).collect();
        if parts.iter().any(String::is_empty) {
            return refuse(tr!("Scrie un nume pentru dosar."));
        }
        if parts.len() > 1 && self.delimiter.is_none() {
            return refuse(tr!("Acest cont nu poate avea dosare în alte dosare."));
        }
        let forbidden = |c: char| matches!(c, '*' | '%' | '\\' | '"') || c.is_control() || text::turns_text(c);
        if let Some(bad) = wanted.chars().find(|c| forbidden(*c) || (*c != '/' && Some(*c) == self.delimiter)) {
            return refuse(&trf!("Numele dosarului nu poate conține „{sign}”.", sign = bad));
        }
        if parts[0].starts_with(['#', '~', '[']) || parts[0].eq_ignore_ascii_case("INBOX") {
            return refuse(tr!("Acest nume e păstrat de server. Alege altul."));
        }
        let title = parts.join(" / ");
        if title.chars().count() > 100 {
            return refuse(tr!("Numele dosarului e prea lung."));
        }
        let between = self.delimiter.map(String::from).unwrap_or_default();
        let name = parts.iter().map(|part| to_utf7(part)).collect::<Vec<_>>().join(&between);
        let name = format!("{}{name}", self.prefix);
        let same = |f: &Listed| f.name.eq_ignore_ascii_case(&name) || f.title.to_lowercase() == title.to_lowercase();
        if self.all.iter().any(same) {
            return refuse(tr!("Există deja un dosar cu acest nume."));
        }
        Ok(name)
    }

    /// Coșul sau Spamul: Gmail scoate de peste tot un mesaj ajuns aici.
    pub fn is_bin(&self, name: &str) -> bool {
        [&self.trash, &self.junk].into_iter().any(|f| f.as_deref() == Some(name))
    }

    pub fn get(&self, place: Place) -> Option<&str> {
        match place {
            Place::Archive => self.archive.as_deref(),
            Place::Trash => self.trash.as_deref(),
            Place::Junk => self.junk.as_deref(),
            Place::Inbox => Some("INBOX"),
            Place::Folder(_) | Place::Delete => None,
        }
    }
}

/// Datele imaginilor din text, după `Part::index`.
pub type Images = Vec<(usize, Vec<u8>)>;

pub struct Mailbox {
    pub exists: u32,
    pub uid_validity: Option<u32>,
}

async fn within<T, E: Into<MailError>>(
    limit: Duration,
    f: impl Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    tokio::time::timeout(limit, f)
        .await
        .map_err(|_| MailError::Network)?
        .map_err(Into::into)
}

/// Adresele unui server, alternând IPv6 și IPv4.
fn alternate(addresses: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let (six, four): (Vec<_>, Vec<_>) = addresses.partition(|a| a.is_ipv6());
    (0..six.len().max(four.len()))
        .flat_map(|i| [six.get(i), four.get(i)].into_iter().flatten().copied())
        .collect()
}

/// Încearcă adresele pe rând, fiecare cu limita ei: o rețea poate pierde în tăcere
/// tot ce trece prin IPv6.
pub async fn open_tcp(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let mut last = std::io::Error::from(std::io::ErrorKind::NotFound);
    for address in alternate(tokio::net::lookup_host((host, port)).await?) {
        match tokio::time::timeout(CONNECT_ONE, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last = e,
            Err(_) => last = std::io::ErrorKind::TimedOut.into(),
        }
    }
    Err(last)
}

/// Deschide o conexiune criptată. Conexiunile necriptate nu sunt permise.
pub async fn open_tls(host: &str, port: u16) -> Result<TlsStream<TcpStream>> {
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .and_then(|b| b.with_platform_verifier())
    .map_err(|_| MailError::Certificate)?
    .with_no_client_auth();

    let name = ServerName::try_from(host.to_owned()).map_err(|_| MailError::Network)?;
    let connect = async {
        let tcp = open_tcp(host, port).await?;
        TlsConnector::from(Arc::new(config)).connect(name, tcp).await
    };
    match tokio::time::timeout(TIMEOUT, connect).await {
        Ok(Ok(stream)) => Ok(stream),
        // rustls își împachetează erorile într-un io::Error de tip InvalidData.
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::InvalidData => Err(MailError::Certificate),
        _ => Err(MailError::Network),
    }
}

/// Se conectează la contul dat și întoarce și numele de utilizator acceptat.
pub async fn connect(
    settings: &NewAccount,
    usernames: &[String],
    proof: &Proof,
) -> Result<(Session<TlsStream<TcpStream>>, String)> {
    login_each(async || open_tls(&settings.imap_host, settings.imap_port).await, usernames, proof).await
}

/// Fiecare nume are conexiunea lui: unele servere închid după primul refuz.
pub async fn login_each<S: Io>(
    open: impl AsyncFn() -> Result<S>,
    usernames: &[String],
    proof: &Proof,
) -> Result<(Session<S>, String)> {
    for username in usernames {
        match login(open().await?, std::slice::from_ref(username), proof).await {
            Err(MailError::Auth) => {}
            other => return other,
        }
    }
    Err(MailError::Auth)
}

/// Un refuz la autentificare din vina serverului, nu a parolei. Doar aici: la o acțiune,
/// aceleași cuvinte ar face-o să se repete la nesfârșit.
fn is_server_fault(text: &str) -> bool {
    const FAULTS: [&str; 4] = ["SERVERBUG", "CONTACTADMIN", "SYSTEM ERROR", "BACKEND ERROR"];
    let text = text.to_uppercase();
    FAULTS.iter().any(|word| text.contains(word))
}

/// Răspunsul la XOAUTH2. O a doua întrebare a serverului e explicația refuzului și se
/// încheie cu un rând gol.
struct Xoauth2(Option<String>);

impl async_imap::Authenticator for Xoauth2 {
    type Response = String;

    fn process(&mut self, _: &[u8]) -> String {
        self.0.take().unwrap_or_default()
    }
}

/// Încearcă pe rând numele de utilizator date, pe aceeași conexiune.
pub async fn login<S: Io>(
    stream: S,
    usernames: &[String],
    proof: &Proof,
) -> Result<(Session<S>, String)> {
    let mut client = async_imap::Client::new(stream);
    within(TIMEOUT, client.read_response())
        .await?
        .ok_or(MailError::Network)?;

    for username in usernames {
        let attempt = async {
            match proof {
                Proof::Password(password) => client.login(username, password).await,
                Proof::Token(token) => {
                    client.authenticate("XOAUTH2", Xoauth2(Some(login::xoauth2(username, token)))).await
                }
            }
        };
        let attempt = tokio::time::timeout(TIMEOUT, attempt).await;
        match attempt.map_err(|_| MailError::Network)? {
            Ok(mut inner) => {
                let caps = within(TIMEOUT, inner.capabilities()).await?;
                let session = Session {
                    has_idle: caps.has_str("IDLE"),
                    has_move: caps.has_str("MOVE"),
                    has_uidplus: caps.has_str("UIDPLUS"),
                    gmail: caps.has_str("X-GM-EXT-1"),
                    ascii_only: false,
                    dirty: false,
                    selected: None,
                    inner,
                };
                return Ok((session, username.clone()));
            }
            // Un server ocupat nu înseamnă parolă greșită.
            Err((ImapError::No(m), _)) if is_server_fault(&m) || MailError::refusal(m.clone()).is_temporary() => {
                return Err(MailError::refusal(explained(&m)));
            }
            Err((ImapError::No(_) | ImapError::Validate(_), c)) => client = c,
            Err((e, _)) => return Err(e.into()),
        }
    }
    Err(MailError::Auth)
}

impl<S: Io> Session<S> {
    /// Trimite o comandă și dă fiecare răspuns lui `on`. Reușește doar la OK.
    async fn run(&mut self, limit: Duration, command: &str, on: impl FnMut(&Response<'_>)) -> Result<()> {
        self.talk(limit, &[command.to_owned()], on).await.map(|_| ())
    }

    /// La fel, pentru o comandă ruptă în bucăți după fiecare `{n}`: serverul o cere pe următoarea cu „+”.
    async fn talk(&mut self, limit: Duration, parts: &[String], mut on: impl FnMut(&Response<'_>)) -> Result<Reach> {
        let work = async {
            let mut parts = parts.iter();
            let id = self.inner.run_command(parts.next().map_or("", String::as_str)).await?;
            while let Some(data) = self.inner.read_response().await? {
                let response = data.parsed();
                on(response);
                match response {
                    Response::Continue { .. } => {
                        if let Some(part) = parts.next() {
                            self.inner.run_command_untagged(part).await?;
                        }
                    }
                    Response::Done { tag, status, outcome } if *tag == id => {
                        if *status == Status::Ok {
                            return Ok(Reach::of(outcome.information.as_deref().unwrap_or_default()));
                        }
                        let text = outcome.information.as_deref().unwrap_or(tr!("comandă refuzată"));
                        return Err(MailError::refusal(text.to_owned()));
                    }
                    Response::Data { status: Status::Bye, .. } => return Err(MailError::Network),
                    Response::MailboxData(MailboxDatum::Exists(_)) | Response::Expunge(_) => {
                        self.dirty = true;
                    }
                    _ => {}
                }
            }
            Err(MailError::Network)
        };
        // După o comandă întreruptă conexiunea nu mai e folosibilă, deci Network.
        tokio::time::timeout(limit, work).await.map_err(|_| MailError::Network)?
    }

    /// Uid-urile trimise acum serverului ar fi din acest dosar?
    pub fn is_in(&self, folder: &str) -> bool {
        self.selected.as_deref() == Some(folder)
    }

    /// Dosarul deschis acum.
    pub fn folder(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub async fn open(&mut self, folder: &str) -> Result<Mailbox> {
        // Și un SELECT refuzat închide dosarul de dinainte.
        self.selected = None;
        let mut mailbox = Mailbox { exists: 0, uid_validity: None };
        let mut seen_exists = false;
        self.run(TIMEOUT, &format!("SELECT {}", quote(folder)?), |r| match r {
            Response::MailboxData(MailboxDatum::Exists(n)) => {
                mailbox.exists = *n;
                seen_exists = true;
            }
            Response::Data { outcome, .. } => {
                if let Some(ResponseCode::UidValidity(v)) = outcome.code {
                    mailbox.uid_validity = Some(v);
                }
            }
            _ => {}
        })
        .await?;
        // Ambele sunt obligatorii; fără ele nu putem trage concluzii despre dosar.
        if !seen_exists || mailbox.uid_validity.is_none() {
            return Err(MailError::Network);
        }
        self.drain();
        self.selected = Some(folder.to_owned());
        Ok(mailbox)
    }

    /// Uid-urile și stările ultimelor `window` mesaje din dosar.
    pub async fn recent_flags(&mut self, exists: u32, window: u32) -> Result<Vec<(u32, Flags)>> {
        if exists == 0 {
            return Ok(Vec::new());
        }
        let first = exists.saturating_sub(window - 1).max(1);
        let mut out = Vec::new();
        self.run(FETCH_TIMEOUT, &format!("FETCH {first}:* (UID FLAGS)"), |r| out.extend(state(r))).await?;
        Ok(out)
    }

    /// A doua listă: mesajele pe care serverul nu le poate citi.
    pub async fn headers(&mut self, uids: &[u32]) -> Result<(Vec<Header>, Vec<u32>)> {
        let what = format!(
            "(UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM TO CC SUBJECT DATE CONTENT-TYPE MESSAGE-ID \
             REFERENCES IN-REPLY-TO REPLY-TO {})])",
            kinds::FIELDS
        );
        // Un anunț de schimbare a stării sosit între timp nu are antet.
        self.each(uids, &what, header, |h| h.uid).await
    }

    /// Semnele după care se află de la cine e un mesaj, pentru cele descărcate înainte ca ele să fie
    /// păstrate. A doua listă, ca la `threads`.
    pub async fn signals(&mut self, uids: &[u32]) -> Result<(Vec<(u32, Signals)>, Vec<u32>)> {
        let what = format!(
            "(UID BODY.PEEK[HEADER.FIELDS (FROM CONTENT-TYPE MESSAGE-ID REFERENCES IN-REPLY-TO {})])",
            kinds::FIELDS
        );
        self.each(uids, &what, |i| Some((i.uid?, kinds::signals(&unfolded(i.header?)))), |s| s.0).await
    }

    /// Ce mesaje din dosar, cu uid între cele date, pune Gmail în această categorie.
    pub async fn categorized(&mut self, from: u32, to: u32, category: Category) -> Result<HashSet<u32>> {
        let mut found = None;
        let command = format!("UID SEARCH UID {from}:{to} X-GM-RAW \"{}\"", category.query());
        self.run(TIMEOUT, &command, |r| {
            if let Response::MailboxData(MailboxDatum::Search(uids)) = r {
                found.get_or_insert_with(HashSet::new).extend(uids);
            }
        })
        .await?;
        // Fără niciun rezultat vine un rând gol; lipsa lui nu spune nimic.
        found.ok_or_else(|| MailError::Server(tr!("căutare fără răspuns").into()))
    }

    /// Adresele cărora le sunt trimise ultimele `window` mesaje din dosar.
    pub async fn recipients(&mut self, exists: u32, window: u32) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        if exists == 0 {
            return Ok(out);
        }
        let first = exists.saturating_sub(window - 1).max(1);
        let command = format!("FETCH {first}:* (UID BODY.PEEK[HEADER.FIELDS (TO CC)])");
        self.run(FETCH_TIMEOUT, &command, |r| {
            let found = item(r).as_ref().and_then(header).map(|h| h.recipients).unwrap_or_default();
            out.extend(found.split(", ").map(str::to_owned));
        })
        .await?;
        Ok(out)
    }

    /// Datele firului pentru mesaje descărcate înainte ca ele să fie păstrate. A doua listă:
    /// mesajele pe care serverul a refuzat să le citească acum.
    pub async fn threads(&mut self, uids: &[u32]) -> Result<(Vec<(u32, Thread)>, Vec<u32>)> {
        const WHAT: &str = "(UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID REFERENCES IN-REPLY-TO REPLY-TO)])";
        self.each(uids, WHAT, |i| Some((i.uid?, thread(i.header?))), |t| t.0).await
    }

    /// Un mesaj pe care serverul nu îl poate citi nu le oprește pe celelalte: după un refuz,
    /// cele nesosite se cer pe rând. Un server ocupat nu e întrebat mai departe.
    async fn each<T>(
        &mut self,
        uids: &[u32],
        what: &str,
        read: impl Fn(&Item) -> Option<T>,
        uid: impl Fn(&T) -> u32,
    ) -> Result<(Vec<T>, Vec<u32>)> {
        /// Atâtea refuzuri la rând, fără nicio reușită, nu mai sunt vina unui mesaj.
        const TRIES: usize = 5;
        let fatal = |e: &MailError| e.is_temporary() || !matches!(e, MailError::Server(_));
        let (mut out, mut refused) = (Vec::with_capacity(uids.len()), Vec::new());
        for set in uid_sets(uids) {
            let before = out.len();
            let command = format!("UID FETCH {set} {what}");
            let result = self.run(FETCH_TIMEOUT, &command, |r| out.extend(item(r).as_ref().and_then(&read))).await;
            match result {
                Ok(()) => continue,
                Err(e) if fatal(&e) => return Err(e),
                Err(e) => eprintln!("citirea mesajelor {set}: {e}"),
            }
            let got: HashSet<u32> = out[before..].iter().map(&uid).collect();
            let missing: Vec<u32> = set_uids(&set).filter(|u| !got.contains(u)).collect();
            let mut worked = !got.is_empty();
            for (tried, one) in missing.into_iter().enumerate() {
                if !worked && tried >= TRIES {
                    refused.push(one); // se mai încearcă la sincronizarea următoare
                    continue;
                }
                let command = format!("UID FETCH {one} {what}");
                match self.run(FETCH_TIMEOUT, &command, |r| out.extend(item(r).as_ref().and_then(&read))).await {
                    Ok(()) => worked = true,
                    Err(e) if fatal(&e) => return Err(e),
                    Err(_) => refused.push(one),
                }
            }
        }
        Ok((out, refused))
    }

    /// Stările mesajelor dintre două uid-uri, inclusiv.
    pub async fn older_flags(&mut self, from: u32, mut to: u32) -> Result<Vec<(u32, Flags)>> {
        let mut out = Vec::new();
        loop {
            let command = format!("UID FETCH {from}:{to} (UID FLAGS)");
            match self.talk(FETCH_TIMEOUT, &[command], |r| out.extend(state(r))).await? {
                Reach::Whole => return Ok(out),
                Reach::Down(low) if low <= from => return Ok(out),
                Reach::Down(low) if low <= to => to = low - 1,
                Reach::Down(_) => return Err(incomplete()),
            }
        }
    }

    /// Stările mesajelor cu aceste numere de ordine din dosar, inclusiv. Numerele nu sunt uid-uri.
    pub async fn flags_between(&mut self, first: u32, last: u32) -> Result<Vec<(u32, Flags)>> {
        let mut out = Vec::new();
        self.run(FETCH_TIMEOUT, &format!("FETCH {first}:{last} (UID FLAGS)"), |r| out.extend(state(r))).await?;
        Ok(out)
    }

    /// Stările acestor mesaje. Cele care lipsesc poate nu mai există: hotărăște `existing`.
    pub async fn flags_of(&mut self, uids: &[u32]) -> Result<Vec<(u32, Flags)>> {
        let mut out = Vec::new();
        for set in uid_sets(uids) {
            self.run(FETCH_TIMEOUT, &format!("UID FETCH {set} (UID FLAGS)"), |r| out.extend(state(r))).await?;
        }
        out.retain(|(uid, _)| uids.contains(uid));
        Ok(out)
    }

    /// Cele mai noi `most` mesaje din dosarul deschis care se potrivesc și dacă mai sunt altele. După
    /// uid, adică în ordinea sosirii în dosar.
    pub async fn search(&mut self, query: &Query<'_>, most: usize) -> Result<(Vec<u32>, bool)> {
        // Gmail își înțelege singur ghilimelele și operatorii.
        let text = if self.gmail { query.text.to_owned() } else { bare(query.text) };
        if text.is_ascii() {
            return self.seek(query, &text, most).await;
        }
        if !self.ascii_only {
            match self.seek(query, &text, most).await {
                Err(e @ MailError::Server(_)) if !e.is_temporary() => {}
                other => return other,
            }
        }
        // Unele servere nu primesc decât litere simple. „ș” și „s” sunt oricum la fel și în căutarea de aici.
        let plain = text::folded(&text);
        if !plain.is_ascii() {
            return Err(MailError::Refused(tr!("Serverul acestui cont nu poate căuta cuvinte cu astfel de litere.").into()));
        }
        let found = self.seek(query, &plain, most).await?;
        self.ascii_only = true;
        Ok(found)
    }

    async fn seek(&mut self, query: &Query<'_>, text: &str, most: usize) -> Result<(Vec<u32>, bool)> {
        /// Unele servere se opresc după un număr de mesaje cercetate, nu găsite (RFC 9738).
        const ROUNDS: usize = 20;
        let (mut found, mut more) = (HashSet::new(), false);
        let mut below = None;
        // Cine cere mai multe rezultate ajunge și mai departe în trecut.
        for _ in 0..ROUNDS * most.div_ceil(HITS).max(1) {
            let parts = query.command(text, self.gmail, below);
            let reach = self
                .talk(FETCH_TIMEOUT, &parts, |r| {
                    if let Response::MailboxData(MailboxDatum::Search(uids)) = r {
                        found.extend(uids.iter().copied());
                    }
                })
                .await?;
            more = matches!(reach, Reach::Down(low) if low > 1);
            match reach {
                Reach::Down(low) if more && found.len() <= most && low <= below.unwrap_or(u32::MAX - 1) => below = Some(low - 1),
                _ => break,
            }
        }
        let mut found: Vec<u32> = found.into_iter().collect();
        found.sort_unstable_by(|a, b| b.cmp(a));
        more |= found.len() > most;
        found.truncate(most);
        Ok((found, more))
    }

    /// Care dintre aceste uid-uri mai există în dosar.
    pub async fn existing(&mut self, uids: &[u32]) -> Result<HashSet<u32>> {
        let mut out = HashSet::new();
        for set in uid_sets(uids) {
            let command = format!("UID FETCH {set} (UID)");
            let reach = self.talk(FETCH_TIMEOUT, &[command], |r| out.extend(item(r).and_then(|i| i.uid))).await?;
            // O listă ciuntită ar arăta ca o ștergere.
            if reach != Reach::Whole {
                return Err(incomplete());
            }
        }
        Ok(out)
    }

    /// Rândul din listă al câtorva mesaje, din primii octeți ai textului (vezi `text::glimpse`).
    /// PEEK nu le marchează citite. Ce a sosit înainte de o eroare e bun și se întoarce cu ea.
    pub async fn glimpses(&mut self, uids: &[u32]) -> (Vec<(u32, String)>, Result<()>) {
        // Antetul și textul pot veni și în două răspunsuri.
        let mut got: HashMap<u32, (Vec<u8>, Vec<u8>)> = HashMap::new();
        let mut result = Ok(());
        for set in uid_sets(uids) {
            let command = format!(
                "UID FETCH {set} (UID BODY.PEEK[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] \
                 BODY.PEEK[TEXT]<0.{GLIMPSE}>)"
            );
            let answer = |r: &Response<'_>| {
                let Some(Item { uid: Some(uid), header, text, .. }) = item(r) else { return };
                if !uids.contains(&uid) {
                    return;
                }
                let (head, start) = got.entry(uid).or_default();
                // Un server care nu știe bucăți trimite tot.
                let first = |data: &[u8]| data[..data.len().min(GLIMPSE)].to_vec();
                header.into_iter().for_each(|data| *head = first(data));
                text.into_iter().for_each(|data| *start = first(data));
            };
            result = self.run(GLIMPSE_TIMEOUT, &command, answer).await;
            if result.is_err() {
                break;
            }
        }
        // Fără text, răspunsul nu spune nimic: iCloud trimite uneori doar antetul.
        got.retain(|_, (_, start)| !start.trim_ascii().is_empty());
        let found = got.into_iter().map(|(uid, (head, start))| (uid, glimpse(&head, &start)));
        (found.collect(), result)
    }

    /// Începutul mai multor mesaje deodată, cel mult `most` octeți din fiecare. PEEK nu le marchează
    /// citite. Ce a sosit înainte de o eroare e bun și se întoarce cu ea. Un răspuns fără conținut
    /// sau clar mai scurt decât a fost anunțat lipsește: pe acela îl citește `body`.
    pub async fn starts(&mut self, uids: &[u32], most: usize) -> (Vec<Start>, Result<()>) {
        let mut out: Vec<Start> = Vec::new();
        let mut result = Ok(());
        for set in uid_sets(uids) {
            let command = format!("UID FETCH {set} (UID RFC822.SIZE BODY.PEEK[]<0.{most}>)");
            result = self
                .run(FETCH_TIMEOUT, &command, |r| {
                    let Some(Item { uid: Some(uid), body: Some(raw), origin, size, .. }) = item(r) else { return };
                    if !uids.contains(&uid) || out.iter().any(|s| s.uid == uid) {
                        return;
                    }
                    // Fără `<0>` în răspuns, serverul a trimis tot mesajul.
                    let whole = origin.is_none() || raw.len() < most;
                    let size = size.unwrap_or(0) as usize;
                    // Doar antetul, la un mesaj scurt: mărimea singură nu ar trăda lipsa textului.
                    let bare = !has_text(raw) && size > raw.len();
                    if !raw.is_empty() && !(whole && (bare || is_short(raw.len(), size))) {
                        out.push(Start { uid, raw: raw.to_vec(), size, whole });
                    }
                })
                .await;
            if result.is_err() {
                break;
            }
        }
        (out, result)
    }

    /// Încă o bucată dintr-un mesaj. Mai scurtă decât `most` înseamnă că s-a terminat.
    pub async fn more(&mut self, uid: u32, at: usize, most: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let command = format!("UID FETCH {uid} (UID BODY.PEEK[]<{at}.{most}>)");
        self.run(FETCH_TIMEOUT, &command, |r| {
            if let Some(Item { uid: Some(got), body: Some(data), origin: Some(origin), .. }) = item(r)
                && got == uid
                && origin as usize == at
            {
                out = data.to_vec();
            }
        })
        .await?;
        Ok(out)
    }

    /// Conținutul unui mesaj, din primii `MAX_BODY` octeți. PEEK nu îl marchează citit.
    pub async fn body(&mut self, uid: u32) -> Result<(Content, Images)> {
        let (mut found, mut empty) = (None, None);
        let command = format!("UID FETCH {uid} (UID RFC822.SIZE BODY.PEEK[]<0.{MAX_BODY}>)");
        self.run(FETCH_TIMEOUT, &command, |r| {
            let Some(Item { uid: Some(got), body, origin, size, .. }) = item(r) else { return };
            // Un anunț de schimbare a stării nu are nici mărime, nici conținut.
            if got != uid || (body.is_none() && size.is_none()) {
                return;
            }
            let (raw, size) = (body.unwrap_or_default(), size.unwrap_or(0) as usize);
            let short = is_short(raw.len(), size);
            if body.is_none() || (short && !has_text(raw)) {
                empty = Some((raw.to_vec(), size));
                return;
            }
            // Fără `<0>` în răspuns, serverul a trimis tot mesajul.
            let partial = short || (origin.is_some() && raw.len() >= MAX_BODY as usize);
            found = Some(content(raw, partial.then_some(size)));
        })
        .await?;
        if let Some(found) = found {
            return Ok(found);
        }
        let (head, size) = empty.ok_or(MailError::Gone)?;
        let raw = self.apart(uid, head, size, MAX_BODY as usize).await?;
        let partial = raw.len() >= MAX_BODY as usize || is_short(raw.len(), size);
        Ok(content(&raw, partial.then_some(size)))
    }

    /// Unele servere (iCloud, după cum spun utilizatorii lui) răspund uneori doar cu antetul
    /// sau cu nimic. Textul cerut separat poate veni; altfel nu se salvează nimic peste ce avem.
    async fn apart(&mut self, uid: u32, head: Vec<u8>, size: usize, limit: usize) -> Result<Vec<u8>> {
        let mut raw = head;
        if raw.is_empty() {
            raw = self.pieces(uid, "HEADER", 0, limit).await?;
        }
        raw.truncate(raw.trim_ascii_end().len());
        // Fără antet, textul nu s-ar putea descifra.
        if !raw.is_empty() {
            raw.extend_from_slice(b"\r\n\r\n");
            let rest = size.saturating_sub(raw.len());
            raw.extend(self.pieces(uid, "TEXT", rest, limit).await?);
        }
        if has_text(&raw) {
            return Ok(raw);
        }
        Err(MailError::Refused(tr!("Serverul a trimis mesajul fără conținut. Încearcă mai târziu.").into()))
    }

    /// O secțiune a mesajului (goală: tot), pe bucăți: fiecare are timpul ei, iar în memorie stă
    /// o singură copie. Se oprește când trece de `limit`.
    async fn pieces(&mut self, uid: u32, section: &str, size: usize, limit: usize) -> Result<Vec<u8>> {
        let mut raw: Vec<u8> = Vec::with_capacity(size.min(limit));
        loop {
            let at = raw.len();
            let mut all = false;
            let command = format!("UID FETCH {uid} (UID BODY.PEEK[{section}]<{at}.{MAX_BODY}>)");
            self.run(FETCH_TIMEOUT, &command, |r| {
                let Some(Item { uid: Some(got), body, header, text, origin, .. }) = item(r) else { return };
                let Some(data) = body.or(text).or(header) else { return };
                match origin {
                    _ if got != uid || raw.len() > at => {}
                    Some(origin) if origin as usize == at => raw.extend_from_slice(data),
                    Some(_) => {}
                    // Serverul nu știe bucăți și a trimis tot.
                    None => {
                        raw.clear();
                        raw.extend_from_slice(data);
                        all = true;
                    }
                }
            })
            .await?;
            // Unele servere spun o mărime aproximativă, deci sfârșitul e unde nu mai vine nimic.
            let got = raw.len().saturating_sub(at);
            if all || got == 0 || raw.len() >= limit || (got < MAX_BODY as usize && raw.len() >= size) {
                return Ok(raw);
            }
        }
    }

    /// Mesajul întreg.
    pub async fn whole(&mut self, uid: u32) -> Result<Vec<u8>> {
        let too_large = || MailError::Refused(tr!("Mesajul are peste 60 MB și nu se poate descărca aici.").into());
        let mut size = None;
        self.run(TIMEOUT, &format!("UID FETCH {uid} (UID RFC822.SIZE)"), |r| {
            if let Some(Item { uid: Some(got), size: Some(n), .. }) = item(r)
                && got == uid
            {
                size = Some(n as usize);
            }
        })
        .await?;
        let size = size.ok_or(MailError::Gone)?;
        if size > MAX_WHOLE {
            return Err(too_large());
        }
        let mut raw = self.pieces(uid, "", size, MAX_WHOLE + 1).await?;
        if is_short(raw.len(), size) && !has_text(&raw) {
            raw = self.apart(uid, raw, size, MAX_WHOLE + 1).await?;
        }
        match raw.len() {
            0 => Err(MailError::Gone),
            n if n > MAX_WHOLE => Err(too_large()),
            _ => Ok(raw),
        }
    }

    /// Câte mesaje necitite și câte în total are un dosar, fără să îl deschidă.
    pub async fn status(&mut self, folder: &str) -> Result<Option<(u32, u32)>> {
        let (mut unseen, mut total) = (None, None);
        self.run(TIMEOUT, &format!("STATUS {} (MESSAGES UNSEEN)", quote(folder)?), |r| {
            let Response::MailboxData(MailboxDatum::Status { status, .. }) = r else { return };
            for value in status {
                match value {
                    StatusAttribute::Messages(n) => total = Some(*n),
                    StatusAttribute::Unseen(n) => unseen = Some(*n),
                    _ => {}
                }
            }
        })
        .await?;
        Ok(unseen.zip(total))
    }

    // --- modificări ---

    /// Pune sau scoate un steag, de exemplu `\Seen`.
    pub async fn store(&mut self, set: &str, flag: &str, on: bool) -> Result<()> {
        let sign = if on { '+' } else { '-' };
        let command = format!("UID STORE {set} {sign}FLAGS.SILENT ({flag})");
        self.run(TIMEOUT, &command, |_| {}).await
    }

    /// Mută dintr-o singură comandă, dacă serverul știe.
    pub fn can_move(&self) -> bool {
        self.has_move
    }

    pub async fn move_to(&mut self, set: &str, folder: &str) -> Result<()> {
        let command = format!("UID MOVE {set} {}", quote(folder)?);
        self.run(FETCH_TIMEOUT, &command, |_| {}).await
    }

    /// Varianta fără MOVE: copiere, apoi `remove`. Refuzată unde ștergerea ar putea
    /// fi definitivă sau ar atinge alte mesaje.
    pub fn can_copy_and_remove(&self) -> bool {
        self.has_uidplus && !self.gmail
    }

    /// Se poate șterge definitiv un mesaj fără să fie atinse altele?
    pub fn can_erase(&self) -> bool {
        self.has_uidplus
    }

    pub async fn copy_to(&mut self, set: &str, folder: &str) -> Result<()> {
        let command = format!("UID COPY {set} {}", quote(folder)?);
        self.run(FETCH_TIMEOUT, &command, |_| {}).await
    }

    /// Scoate din dosar exact aceste mesaje: după o copiere confirmată sau la ștergerea
    /// definitivă cerută de utilizator.
    pub async fn remove(&mut self, set: &str) -> Result<()> {
        self.store(set, "\\Deleted", true).await?;
        self.run(TIMEOUT, &format!("UID EXPUNGE {set}"), |_| {}).await
    }

    /// Gmail și Yahoo își salvează singure copia mesajului trimis.
    pub fn is_gmail(&self) -> bool {
        self.gmail
    }

    /// Salvează un mesaj, marcat citit. După orice eroare conexiunea trebuie refăcută.
    pub async fn append(&mut self, folder: &str, content: &[u8]) -> Result<()> {
        let command = format!("APPEND {} (\\Seen) {{{}}}", quote(folder)?, content.len());
        let ready = async {
            let id = self.inner.run_command(command).await?;
            loop {
                let data = self.inner.read_response().await?.ok_or(MailError::Network)?;
                match data.parsed() {
                    Response::Continue { .. } => return Ok(id),
                    Response::Done { tag, outcome, .. } if *tag == id => {
                        let text = outcome.information.as_deref().unwrap_or(tr!("salvare refuzată"));
                        return Err(MailError::Server(text.to_owned()));
                    }
                    Response::MailboxData(MailboxDatum::Exists(_)) | Response::Expunge(_) => {
                        self.dirty = true;
                    }
                    _ => {}
                }
            }
        };
        let id = tokio::time::timeout(TIMEOUT, ready).await.map_err(|_| MailError::Network)??;
        // Limita e a fiecărei bucăți: un mesaj mare pe o legătură lentă înaintează, deci nu se taie.
        let io = self.inner.get_mut();
        for part in content.chunks(16 * 1024).chain([&b"\r\n"[..]]) {
            within(FETCH_TIMEOUT, io.write_all(part)).await?;
        }
        within(FETCH_TIMEOUT, io.flush()).await?;
        let work = async {
            while let Some(data) = self.inner.read_response().await? {
                if let Response::Done { tag, status, outcome } = data.parsed()
                    && *tag == id
                {
                    let text = outcome.information.as_deref().unwrap_or(tr!("salvare refuzată"));
                    return match status {
                        Status::Ok => Ok(()),
                        _ => Err(MailError::Server(text.to_owned())),
                    };
                }
            }
            Err(MailError::Network)
        };
        tokio::time::timeout(FETCH_TIMEOUT, work).await.map_err(|_| MailError::Network)?
    }

    /// Creează un dosar, cu numele dat de `Folders::new_name`.
    pub async fn create(&mut self, folder: &str) -> Result<()> {
        self.run(TIMEOUT, &format!("CREATE {}", quote(folder)?), |_| {}).await?;
        // Alte aplicații arată doar dosarele la care contul e abonat. Fără asta, la noi tot apare.
        match self.run(TIMEOUT, &format!("SUBSCRIBE {}", quote(folder)?), |_| {}).await {
            Err(MailError::Network) => Err(MailError::Network),
            _ => Ok(()),
        }
    }

    /// Toate dosarele. Cele speciale se recunosc după atribute, apoi după numele exacte pe
    /// care unii furnizori (iCloud) nu le marchează.
    pub async fn folders(&mut self) -> Result<Folders> {
        let mut found: Vec<Entry> = Vec::new();
        self.run(TIMEOUT, "LIST \"\" \"*\"", |r| {
            if let Response::MailboxData(MailboxDatum::List(entry)) = r {
                found.extend(Entry::new(&unescape(&entry.name), entry.delimiter.as_deref(), &entry.name_attributes));
            }
        })
        .await?;
        Ok(sort_folders(found, self.gmail))
    }

    // --- așteptare ---

    /// Așteaptă până când serverul anunță o schimbare, trece `limit` sau se termină
    /// `interrupt`. Valoarea lui `interrupt` se întoarce și dacă a căzut conexiunea,
    /// ca să nu se piardă cererea. Când `abandon` e adevărat pentru ea, conexiunea se
    /// lasă pe loc, fără să mai așteptăm un server care poate nu mai e acolo.
    pub async fn wait<T>(
        mut self,
        limit: Duration,
        interrupt: impl Future<Output = T>,
        abandon: impl Fn(&T) -> bool,
    ) -> (Result<Self>, Option<T>) {
        if self.drain() {
            return (Ok(self), None); // a venit ceva în timp ce lucram
        }
        if !self.has_idle {
            let got = tokio::time::timeout(limit.min(Duration::from_secs(60)), interrupt).await;
            return (Ok(self), got.ok());
        }
        let early = self.inner.unsolicited_responses.clone();
        let mut handle = self.inner.idle();
        if let Err(e) = within(TIMEOUT, handle.init()).await {
            return (Err(e), None);
        }
        // Ce s-a anunțat înainte de „+” nu mai apare în așteptarea de mai jos.
        let mut got = None;
        let mut result = Ok(());
        if !drain(&early) {
            let (changed, _stop) = handle.wait_with_timeout(limit);
            tokio::select! {
                // Limita e pentru toată așteptarea: biblioteca o ia de la capăt pe a ei la
                // fiecare „* OK Still here”.
                r = tokio::time::timeout(limit, changed) => {
                    result = r.map_or(Ok(()), |r| r.map(|_| ()).map_err(MailError::from));
                }
                v = interrupt => got = Some(v),
            }
        }
        if let Err(e) = result {
            return (Err(e), got);
        }
        if got.as_ref().is_some_and(abandon) {
            return (Err(MailError::Network), got);
        }
        match within(TIMEOUT, handle.done()).await {
            Ok(inner) => {
                self.inner = inner;
                (Ok(self), got)
            }
            Err(e) => (Err(e), got),
        }
    }

    /// Golește anunțurile nesolicitate; întoarce true dacă dosarul s-a schimbat.
    pub fn drain(&mut self) -> bool {
        // `|`, nu `||`: ambele trebuie golite.
        std::mem::take(&mut self.dirty) | drain(&self.inner.unsolicited_responses)
    }
}

fn drain(responses: &async_channel::Receiver<UnsolicitedResponse>) -> bool {
    let mut changed = false;
    while let Ok(r) = responses.try_recv() {
        changed |= match r {
            UnsolicitedResponse::Exists(_) | UnsolicitedResponse::Expunge(_) => true,
            UnsolicitedResponse::Other(data) => matches!(data.parsed(), Response::Fetch(..)),
            _ => false,
        };
    }
    changed
}

/// Un rând din LIST.
struct Entry {
    name: String,
    delimiter: Option<char>,
    /// Ce spun atributele; `All` e arhiva doar la Gmail.
    role: Option<Role>,
    all: bool,
}

impl Entry {
    /// None pentru cele care nu se pot deschide și pentru vederile („Cu stea”, „Importante”)
    /// care nu conțin mesaje, ci doar le arată a doua oară.
    fn new(name: &str, delimiter: Option<&str>, attributes: &[NameAttribute]) -> Option<Self> {
        let (mut role, mut all) = (None, false);
        for attribute in attributes {
            let known = match attribute {
                NameAttribute::NoSelect | NameAttribute::Flagged => return None,
                NameAttribute::Extension(e)
                    if ["\\NonExistent", "\\Important"].iter().any(|x| e.eq_ignore_ascii_case(x)) =>
                {
                    return None;
                }
                NameAttribute::All => {
                    all = true;
                    continue;
                }
                NameAttribute::Archive => Role::Archive,
                NameAttribute::Trash => Role::Trash,
                NameAttribute::Junk => Role::Junk,
                NameAttribute::Sent => Role::Sent,
                NameAttribute::Drafts => Role::Drafts,
                _ => continue,
            };
            role = role.or(Some(known));
        }
        // INBOX se poate scrie oricum, dar local are un singur nume.
        let inbox = name.eq_ignore_ascii_case("INBOX");
        let name = if inbox { "INBOX".to_owned() } else { name.to_owned() };
        let role = if inbox { Some(Role::Inbox) } else { role };
        Some(Self { name, delimiter: delimiter.and_then(|d| d.chars().next()), role, all })
    }
}

/// Dă fiecărui rol cel mult un dosar și fiecărui dosar un nume pentru oameni.
fn sort_folders(mut found: Vec<Entry>, gmail: bool) -> Folders {
    if gmail {
        // Arhiva este „Toate mesajele”; o etichetă „Archive” e doar a utilizatorului.
        for f in &mut found {
            f.role = if f.all { Some(Role::Archive) } else { f.role.filter(|r| *r != Role::Archive) };
        }
    }
    // Unele servere țin toate dosarele sub INBOX; părintele comun nu spune nimic.
    let below = |f: &Entry| {
        let (first, rest) = f.name.split_once(f.delimiter?)?;
        first.eq_ignore_ascii_case("INBOX").then(|| rest.to_owned())
    };
    let nested = found.iter().all(|f| f.name == "INBOX" || below(f).is_some());
    let short = |f: &Entry| match f.delimiter {
        Some(_) if nested => below(f).unwrap_or_else(|| f.name.clone()),
        Some(d) if gmail && f.name.starts_with('[') => {
            f.name.split_once(d).map_or_else(|| f.name.clone(), |(_, rest)| rest.to_owned())
        }
        _ => f.name.clone(),
    };

    let mut out = Folders { delimiter: found.iter().find_map(|f| f.delimiter), ..Default::default() };
    if nested && found.iter().any(|f| f.name != "INBOX") {
        out.prefix = out.delimiter.map(|d| format!("INBOX{d}")).unwrap_or_default();
    }
    let mut roles: Vec<Role> = Vec::with_capacity(found.len());
    for f in &found {
        let role = f.role.filter(|r| !roles.contains(r)).unwrap_or(Role::Other);
        roles.push(role);
    }
    for (role, known) in [
        (Role::Archive, &["Archive"][..]),
        (Role::Trash, &["Trash", "Deleted Messages"]),
        (Role::Junk, &["Junk", "Spam", "Bulk", "Bulk Mail"]),
        (Role::Sent, &["Sent", "Sent Messages"]),
        (Role::Drafts, &["Drafts", "Draft"]),
    ] {
        if roles.contains(&role) || (gmail && role == Role::Archive) {
            continue;
        }
        let place = known.iter().find_map(|k| (0..found.len()).find(|i| roles[*i] == Role::Other && short(&found[*i]) == **k));
        if let Some(i) = place {
            roles[i] = role;
        }
    }
    for (f, role) in found.iter().zip(&roles) {
        let slot = match role {
            Role::Archive => &mut out.archive,
            Role::Trash => &mut out.trash,
            Role::Junk => &mut out.junk,
            Role::Sent => &mut out.sent,
            _ => continue,
        };
        *slot = Some(f.name.clone());
    }
    // Orice server listează INBOX; fără el răspunsul e incomplet, iar ce lipsește din el nu e șters.
    if found.iter().any(|f| f.name == "INBOX") {
        let mut seen = HashSet::new();
        out.all = found
            .iter()
            .zip(roles)
            .filter(|(f, _)| seen.insert(f.name.clone()))
            .map(|(f, role)| Listed { name: f.name.clone(), title: title(&short(f), f.delimiter), role })
            .collect();
    }
    out
}

/// „Clien&AWM-i/Vechi” → „Cliență / Vechi”: numele pentru oameni al unui dosar.
fn title(name: &str, delimiter: Option<char>) -> String {
    let parts: Vec<String> = match delimiter {
        Some(d) => name.split(d).map(utf7).collect(),
        None => vec![utf7(name)],
    };
    text::header_line(&parts.join(" / "), MAX_NAME)
}

/// Numele de dosare vin în UTF-7 modificat (RFC 3501, 5.1.3). Unul scris greșit rămâne cum e.
pub fn utf7(name: &str) -> String {
    fn decode(name: &str) -> Option<String> {
        let mut out = String::with_capacity(name.len());
        let mut rest = name;
        while let Some((plain, after)) = rest.split_once('&') {
            let (code, after) = after.split_once('-')?;
            out.push_str(plain);
            rest = after;
            if code.is_empty() {
                out.push('&');
                continue;
            }
            let (mut bits, mut count, mut units) = (0u32, 0, Vec::new());
            for c in code.bytes() {
                let value = match c {
                    b'A'..=b'Z' => c - b'A',
                    b'a'..=b'z' => c - b'a' + 26,
                    b'0'..=b'9' => c - b'0' + 52,
                    b'+' => 62,
                    b',' => 63,
                    _ => return None,
                };
                bits = bits << 6 | u32::from(value);
                count += 6;
                if count >= 16 {
                    count -= 16;
                    units.push((bits >> count) as u16);
                    bits &= (1 << count) - 1;
                }
            }
            out.push_str(&String::from_utf16(&units).ok()?);
        }
        out.push_str(rest);
        Some(out)
    }
    decode(name).unwrap_or_else(|| name.to_owned())
}

/// Inversul lui `utf7`, pentru un dosar nou.
fn to_utf7(name: &str) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let plain = |c: char| (' '..='~').contains(&c);
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(c) = rest.chars().next() {
        let end = rest.find(|n| plain(n) != plain(c)).unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        rest = after;
        if plain(c) {
            out.push_str(&run.replace('&', "&-"));
            continue;
        }
        let (mut bits, mut count) = (0u32, 0);
        out.push('&');
        for unit in run.encode_utf16() {
            bits = bits << 16 | u32::from(unit);
            count += 16;
            while count >= 6 {
                count -= 6;
                out.push(char::from(DIGITS[(bits >> count) as usize & 63]));
            }
            bits &= (1 << count) - 1;
        }
        if count > 0 {
            out.push(char::from(DIGITS[(bits << (6 - count)) as usize & 63]));
        }
        out.push('-');
    }
    out
}

/// Numele unui dosar, pregătit pentru comandă.
fn quote(name: &str) -> Result<String> {
    if name.contains(['\r', '\n', '\0']) {
        return Err(MailError::Server(tr!("nume de dosar nevalid").into()));
    }
    Ok(quoted(name))
}

/// imap-proto lasă barele inverse din numele primite între ghilimele.
fn unescape(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('\\', Some(next @ ('\\' | '"'))) => {
                out.push(next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

/// [7,1,2,3,9] → „1:3,7,9”, în bucăți destul de scurte pentru orice server.
pub fn uid_sets(uids: &[u32]) -> Vec<String> {
    let mut uids = uids.to_vec();
    uids.sort_unstable();
    uids.dedup();
    let mut out: Vec<String> = Vec::new();
    for run in uids.chunk_by(|a, b| a + 1 == *b) {
        let (first, last) = (run[0], run[run.len() - 1]);
        let part = if first == last { first.to_string() } else { format!("{first}:{last}") };
        match out.last_mut() {
            Some(set) if set.len() + part.len() < 900 => {
                set.push(',');
                set.push_str(&part);
            }
            _ => out.push(part),
        }
    }
    out
}

/// Uid-urile dintr-o bucată făcută de `uid_sets`.
fn set_uids(set: &str) -> impl Iterator<Item = u32> {
    set.split(',').flat_map(|part| {
        let (first, last) = part.split_once(':').unwrap_or((part, part));
        first.parse().unwrap_or(1)..=last.parse().unwrap_or(0)
    })
}

/// Începutul unui mesaj, sau tot, dacă e scurt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    pub uid: u32,
    pub raw: Vec<u8>,
    /// Mărimea spusă de server; unele o aproximează.
    pub size: usize,
    pub whole: bool,
}

/// Se poate arăta mesajul doar din începutul lui? Da, dacă s-a tăiat într-un atașament, iar textul
/// și imaginile din el au sosit întregi.
pub fn is_enough(raw: &[u8]) -> bool {
    let Some(msg) = MessageParser::default().parse(raw) else { return false };
    let ended = |p: &MessagePart| (p.offset_end() as usize) < raw.len();
    // Tăiat în altă parte, ar putea urma chiar varianta html a textului.
    let mut texts = msg.text_body().chain(msg.html_body()).peekable();
    if texts.peek().is_none() || !texts.all(|p| ended(&p)) || attachments(&msg).all(|p| ended(&p)) {
        return false;
    }
    let html = msg.html_bodies().collect::<Vec<_>>().join("\n");
    let own = |p: &MessagePart| p.content_id().map(|id| id.trim_matches(['<', '>', ' ']).to_owned());
    let arrived: HashSet<String> = attachments(&msg).filter(ended).filter_map(|p| own(&p)).collect();
    shown_ids(&html).is_subset(&arrived)
}

/// A venit clar mai puțin decât mărimea anunțată? Unele servere o aproximează.
pub fn is_short(len: usize, size: usize) -> bool {
    size > len + len / 10 + 64
}

/// Are mesajul ceva după antet?
fn has_text(raw: &[u8]) -> bool {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|at| at + 4);
    end.is_some_and(|end| !raw[end..].iter().all(u8::is_ascii_whitespace))
}

/// Câte rezultate se cer deodată de la o căutare.
pub const HITS: usize = 100;

/// Ce se caută într-un dosar de pe server.
#[derive(Debug, Clone, Copy, Default)]
pub struct Query<'a> {
    pub text: &'a str,
    /// Secunde Unix. Serverul știe doar zile, în ora lui: întoarce mai mult, iar lista taie exact.
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub unread: bool,
    pub starred: bool,
    pub sender: Option<&'a str>,
}

impl Query<'_> {
    /// Comanda, ruptă în bucăți pentru `Session::talk`. `below`: doar uid-urile până la acesta.
    fn command(&self, text: &str, gmail: bool, below: Option<u32>) -> Vec<String> {
        /// Un text lipit din greșeală nu face o comandă nesfârșită.
        const WORDS: usize = 20;
        const DAY: i64 = 86_400;
        let mut parts = vec!["UID SEARCH".to_owned()];
        if !text.is_ascii() {
            parts[0].push_str(" CHARSET UTF-8");
        }
        if let Some(below) = below {
            parts[0].push_str(&format!(" UID 1:{below}"));
        }
        if gmail {
            parts[0].push_str(" X-GM-RAW");
            say(&mut parts, text);
        } else {
            // Nu TEXT: ar găsi și în antetele pe care nu le vede nimeni.
            let mut words = text.split_whitespace().take(WORDS).peekable();
            if words.peek().is_none() {
                parts[0].push_str(" ALL");
            }
            for word in words {
                for key in [" OR OR OR FROM", " TO", " SUBJECT", " BODY"] {
                    if let Some(last) = parts.last_mut() {
                        last.push_str(key);
                    }
                    say(&mut parts, word);
                }
            }
        }
        let mut keys = String::new();
        if let Some(since) = self.since {
            keys += &format!(" SINCE {}", day(since - DAY));
        }
        if let Some(until) = self.until {
            keys += &format!(" BEFORE {}", day(until + 2 * DAY));
        }
        if self.unread {
            keys += " UNSEEN";
        }
        if self.starred {
            keys += " FLAGGED";
        }
        if let Some(sender) = self.sender.filter(|s| s.is_ascii()) {
            keys += &format!(" FROM {}", quoted(sender));
        }
        if let Some(last) = parts.last_mut() {
            last.push_str(&keys);
        }
        parts
    }
}

/// Cuvintele fără semnele din jurul lor, pe care serverul le-ar căuta întocmai. Cele dinăuntru, ca într-o
/// adresă, rămân.
fn bare(text: &str) -> String {
    let words = text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'));
    let words = words.map(|word| word.trim_matches(|c: char| !c.is_alphanumeric())).filter(|word| !word.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

/// Adaugă un text la comandă: între ghilimele sau, cu alte litere decât cele simple, ca literal.
fn say(parts: &mut Vec<String>, text: &str) {
    let last = parts.last_mut().expect("comanda are un început");
    if text.is_ascii() {
        last.push(' ');
        last.push_str(&quoted(text));
    } else {
        let text = text.replace(['\r', '\n', '\0'], " ");
        last.push_str(&format!(" {{{}}}", text.len()));
        parts.push(text);
    }
}

fn quoted(text: &str) -> String {
    let text = text.replace(['\r', '\n', '\0'], " ");
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// „14-Mar-2025”
fn day(unix: i64) -> String {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let date = mail_parser::DateTime::from_timestamp(unix.max(0));
    let month = 3 * usize::from(date.month.clamp(1, 12));
    format!("{}-{}-{}", date.day, &MONTHS[month - 3..month], date.year)
}

/// Până unde a ajuns serverul într-o comandă reușită.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Whole,
    /// S-a oprit la acest uid, de la cele mai noi în jos, și restul trebuie cerut separat (RFC 9738).
    Down(u32),
}

impl Reach {
    /// După „[MESSAGELIMIT 1000 23221]”: câte mesaje a cercetat și ultimul dintre ele.
    fn of(text: &str) -> Self {
        let Some(code) = text.trim_start().strip_prefix("[MESSAGELIMIT") else { return Self::Whole };
        let code = code.split(']').next().unwrap_or_default();
        // Fără uid nu se știe unde s-a oprit.
        Self::Down(code.split_whitespace().nth(1).and_then(|uid| uid.parse().ok()).unwrap_or(u32::MAX))
    }
}

/// Un răspuns din care lipsesc mesaje, fără să fie o eroare trecătoare.
fn incomplete() -> MailError {
    MailError::Server(tr!("răspuns incomplet").into())
}

/// Uid-ul și starea dintr-un răspuns FETCH.
fn state(response: &Response<'_>) -> Option<(u32, Flags)> {
    let found = item(response)?;
    found.uid.zip(found.flags)
}

/// Părțile unui răspuns FETCH care ne interesează.
#[derive(Default)]
struct Item<'a> {
    uid: Option<u32>,
    flags: Option<Flags>,
    received: Option<&'a str>,
    /// Antetul sau o parte din el.
    header: Option<&'a [u8]>,
    /// Ce urmează după antet, cerut separat.
    text: Option<&'a [u8]>,
    body: Option<&'a [u8]>,
    /// De unde începe conținutul, când serverul a trimis o bucată.
    origin: Option<u32>,
    size: Option<u32>,
}

fn item<'a>(response: &'a Response<'_>) -> Option<Item<'a>> {
    let Response::Fetch(_, attributes) = response else { return None };
    let mut out = Item::default();
    for attribute in attributes {
        match attribute {
            AttributeValue::Uid(uid) => out.uid = Some(*uid),
            AttributeValue::Flags(flags) => {
                let has = |name: &str| flags.iter().any(|f| f.eq_ignore_ascii_case(name));
                out.flags = Some(Flags {
                    seen: has("\\Seen"),
                    flagged: has("\\Flagged"),
                    answered: has("\\Answered"),
                });
            }
            AttributeValue::InternalDate(date) => out.received = Some(date),
            AttributeValue::BodySection {
                section: Some(SectionPath::Full(MessageSection::Text)),
                data: Some(data),
                index,
            } => {
                out.text = Some(data);
                out.origin = *index;
            }
            AttributeValue::BodySection { section: Some(_), data: Some(data), index } => {
                out.header = Some(data);
                out.origin = *index;
            }
            AttributeValue::BodySection { section: None, data: Some(data), index } => {
                out.body = Some(data);
                out.origin = *index;
            }
            AttributeValue::Rfc822Size(size) => out.size = Some(*size),
            _ => {}
        }
    }
    Some(out)
}

/// „14-Mar-2025 10:42:01 +0200” → secunde Unix.
fn internal_date(text: &str) -> Option<i64> {
    let (day, rest) = text.trim().split_once(' ')?;
    let line = format!("Date: {} {rest}\r\n\r\n", day.replace('-', " "));
    let parsed = MessageParser::default().parse_headers(line.as_bytes())?.date()?.to_timestamp();
    Some(parsed)
}

fn header(item: &Item) -> Option<Header> {
    let raw = item.header?;
    let received = item.received.and_then(internal_date);
    let mut out = Header {
        uid: item.uid?,
        flags: item.flags.unwrap_or_default(),
        date: received.unwrap_or_default(),
        ..Default::default()
    };
    out.thread = thread(raw);
    out.signals = kinds::signals(&unfolded(raw));
    let Some(msg) = MessageParser::default().parse_headers(raw) else {
        return Some(out);
    };
    if let Some(from) = msg.from().and_then(|a| a.mailboxes().next()) {
        out.from_name = text::header_line(from.name().unwrap_or_default(), MAX_NAME);
        out.from_addr = from.address().and_then(address).unwrap_or_default();
    }
    let recipients = [msg.to(), msg.cc()];
    out.recipients = recipients
        .into_iter()
        .flatten()
        .flat_map(|list| list.mailboxes().filter_map(|m| m.address()).filter_map(address).collect::<Vec<_>>())
        .collect::<Vec<_>>()
        .join(", ");
    out.subject = text::header_line(msg.subject().unwrap_or_default(), MAX_SUBJECT);
    // Data primirii e mai sigură decât cea scrisă de expeditor.
    if received.is_none() {
        out.date = msg.date().map(|d| d.to_timestamp()).unwrap_or_default();
    }
    // Aproximare ieftină; tipul exact ar cere structura întregului mesaj.
    out.has_attachments = msg.is_content_type("multipart", "mixed");
    Some(out)
}

/// Antetul ca text, cu fiecare câmp pe un singur rând.
fn unfolded(head: &[u8]) -> String {
    String::from_utf8_lossy(head).replace("\r\n ", " ").replace("\r\n\t", " ")
}

/// Ce e între `<` și `>` în câmpul `name` al antetului.
fn bracketed<'a>(head: &'a str, name: &str) -> impl Iterator<Item = &'a str> + use<'a> {
    let value = head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case(name).then_some(value)
    });
    let items = value.unwrap_or_default().split('<').skip(1);
    items.filter_map(|item| item.split_once('>').map(|(item, _)| item.trim()))
}

/// Unde se cere dezabonarea, din List-Unsubscribe: o pagină https sau, în lipsa ei, o adresă
/// mailto. List-Unsubscribe-Post nu schimbă nimic: aplicația nu trimite singură cererea.
fn unsubscribe(raw: &[u8]) -> Option<String> {
    const MAX: usize = 4_000;
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(raw.len());
    let head = unfolded(&raw[..end]);
    let odd = |c: char| c.is_control() || text::turns_text(c) || matches!(c, '"' | '\'' | '\\' | '`');
    let usable: Vec<String> = bracketed(&head, "List-Unsubscribe")
        .map(|address| address.split_whitespace().collect::<String>()) // despărțită pe rânduri
        .filter(|address| address.len() <= MAX && !address.contains(odd))
        .collect();
    let starts = |address: &str, scheme: &str| {
        address.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    let page = usable.iter().find(|a| {
        let host = a.get(8..).unwrap_or_default().split(['/', '?', '#']).next().unwrap_or_default();
        // „https://banca.ro@altcineva.ro” ar arăta altă adresă decât cea deschisă.
        starts(a, "https://") && host.contains('.') && !host.contains('@')
    });
    let mail = usable.iter().find(|a| {
        starts(a, "mailto:") && crate::compose::valid_address(a[7..].split('?').next().unwrap_or_default()).is_some()
    });
    page.or(mail).cloned()
}

/// Message-ID și References se iau direct din text: `<a@b> <c@d>`.
fn thread(raw: &[u8]) -> Thread {
    let text = unfolded(raw);
    let find = |name: &str| {
        bracketed(&text, name)
            .filter(|id| !id.is_empty() && !id.contains(char::is_whitespace))
            .collect::<Vec<_>>()
            .join(" ")
    };
    // Unele programe pun mesajul la care se răspunde doar în In-Reply-To.
    let references = Some(find("References")).filter(|ids| !ids.is_empty());
    let references = references.unwrap_or_else(|| find("In-Reply-To"));
    let headers = MessageParser::default().parse_headers(raw);
    let reply_to = headers.as_ref().and_then(|m| m.reply_to()).map(|list| {
        let people = list.mailboxes().filter_map(|m| {
            let address = address(m.address()?)?;
            Some(match text::header_line(m.name().unwrap_or_default(), MAX_NAME).replace(['"', '<', '>'], "") {
                name if name.is_empty() => address,
                name => format!("\"{name}\" <{address}>"),
            })
        });
        people.collect::<Vec<_>>().join(", ")
    });
    Thread {
        message_id: find("Message-ID").split(' ').next().unwrap_or_default().to_owned(),
        references,
        reply_to: reply_to.unwrap_or_default(),
    }
}

/// O adresă pe un singur rând, sau nimic dacă e prea lungă ca să fie valabilă.
fn address(raw: &str) -> Option<String> {
    Some(text::header_line(raw, usize::MAX)).filter(|a| a.len() <= MAX_ADDRESS)
}

// --- conținutul unui mesaj ---

/// Rândul din listă, din antetul conținutului și primii octeți ai textului. Gol dacă nu se
/// găsește nimic de citit.
fn glimpse(head: &[u8], start: &[u8]) -> String {
    let mut start = start;
    if start.len() >= GLIMPSE
        && let Some(end) = start.iter().rposition(|b| *b == b'\n').filter(|end| *end > GLIMPSE / 2)
    {
        start = &start[..=end]; // ultimul rând e tăiat, poate în mijlocul unei litere codate
    }
    let known = String::from_utf8_lossy(head).to_ascii_lowercase();
    let mut raw = if known.contains("boundary") || !start.trim_ascii_start().starts_with(b"--") {
        [b"MIME-Version: 1.0\r\n", head.trim_ascii()].concat()
    } else {
        // Antetul lipsește sau greșește, dar textul începe cu un delimitator.
        let line = start.trim_ascii_start()[2..].split(|b| b.is_ascii_whitespace()).next().unwrap_or_default();
        let line = String::from_utf8_lossy(line).replace(['"', '\\'], "");
        format!("Content-Type: multipart/mixed; boundary=\"{line}\"").into_bytes()
    };
    raw.extend_from_slice(b"\r\n\r\n");
    raw.extend_from_slice(start);
    let Some(msg) = MessageParser::default().parse(&raw) else { return String::new() };
    let plain = msg.text_body().filter(|p| p.is_content_type("text", "plain") || p.content_type().is_none());
    let plain = plain.filter_map(|p| p.text()).collect::<Vec<_>>().join("\n");
    let html = msg.html_body().any(|p| p.is_content_type("text", "html"));
    let html = html.then(|| msg.html_bodies().collect::<Vec<_>>().join("\n"));
    rich::glimpse(&plain, html.as_deref())
}

/// Textul, html-ul și atașamentele. `cut`: `raw` e doar începutul unui mesaj de atâția octeți.
pub fn content(raw: &[u8], cut: Option<usize>) -> (Content, Images) {
    let mut out = Content { partial: cut.is_some(), unsubscribe: unsubscribe(raw), ..Default::default() };
    let mut images = Images::new();
    let Some(msg) = MessageParser::default().parse(raw) else { return (out, images) };
    // GTK nu acceptă caracterul NUL în text.
    let clean = |text: &str| text.replace('\0', "");

    let plain = msg.text_body().filter(|p| !p.is_content_type("text", "html")).filter_map(|p| p.text());
    out.text = clean(&plain.collect::<Vec<_>>().join("\n")).trim().to_owned();
    if msg.html_body().any(|p| p.is_content_type("text", "html")) {
        let html = clean(&msg.html_bodies().collect::<Vec<_>>().join("\n"));
        // Varianta text lipsește sau e goală la multe mesaje automate.
        if out.text.is_empty() {
            out.text = rich::plain(&html).trim().to_owned();
        }
        out.html = Some(html).filter(|h| h.len() <= MAX_HTML);
    }
    // La fel de mult și când se citește mesajul întreg, pentru atașamente.
    out.text.truncate(out.text.floor_char_boundary(MAX_BODY as usize));

    // O parte ascunsă din listă fiindcă pare din text trebuie să chiar apară în text.
    let shown = out.html.as_deref().map(shown_ids).unwrap_or_default();
    let mut room = MAX_IMAGES;
    let mut best = 0;
    for (index, part) in attachments(&msg).enumerate() {
        let cid = part.content_id().map(|id| text::header_line(id, MAX_ADDRESS)).unwrap_or_default();
        let cid = cid.trim_matches(['<', '>']).to_owned();
        let mime = mime(&part);
        let inline = !cid.is_empty() && shown.contains(cid.as_str());
        let mut size = part.decoded_len();
        let ended = cut.is_none() || (part.offset_end() as usize) < raw.len();
        if ended {
            if inline && mime.starts_with("image/") && size <= MAX_IMAGE.min(room) {
                room -= size;
                images.push((index, part.decoded().into_owned()));
            }
        } else {
            // Aproape mereu ultima; restul mesajului e al ei. Mărimea exactă vine la descărcare.
            let rest = cut.unwrap_or_default().saturating_sub(raw.len());
            size += if part.encoding() == Encoding::Base64 { rest / 4 * 3 } else { rest };
        }
        let name = part_name(&part, &mime);
        // Partea făcută pentru programe are întâietate față de fișierul atașat.
        let rank = match mime.as_str() {
            "text/calendar" => 2,
            _ if is_calendar(&mime, &name) => 1,
            _ => 0,
        };
        if ended && rank > best && size <= crate::invite::MAX {
            let text = clean(&calendar_text(&part));
            if crate::invite::parse(&text).is_some() {
                (best, out.invite) = (rank, Some(text));
            }
        }
        out.parts.push(Part { index, name, mime, size: size as u64, inline, cid });
    }
    (out, images)
}

/// Un fișier de calendar, orice tip i-a dat expeditorul.
pub fn is_calendar(mime: &str, name: &str) -> bool {
    matches!(mime, "text/calendar" | "application/ics") || name.to_lowercase().ends_with(".ics")
}

fn calendar_text(part: &MessagePart) -> String {
    let raw = part.decoded();
    let text = part.text().map_or_else(|| String::from_utf8_lossy(&raw).into_owned(), |text| text.into_owned());
    // O literă tăiată de îndoitura rândului se vede doar după ce se lipesc la loc bucățile.
    if text.contains('\u{FFFD}') { String::from_utf8(crate::invite::unfolded(&raw)).unwrap_or(text) } else { text }
}

/// Părțile care nu sunt textul mesajului, în ordinea din el. Cele dintr-un mesaj atașat
/// rămân în acela.
fn attachments<'m>(msg: &'m Parsed<'_>) -> impl Iterator<Item = MessagePart<'m>> {
    msg.root().parts().filter(|p| !p.is_multipart() && (!p.is_text() || p.is_attachment()))
}

/// Identificatorii din adresele `cid:` ale unui html.
fn shown_ids(html: &str) -> HashSet<String> {
    let ends = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '<' | '>');
    let ids = html.split("cid:").skip(1).filter_map(|rest| {
        let id = &rest[..rest.find(ends)?];
        Some(id.replace("%40", "@").replace("%24", "$").replace("%2B", "+").replace("%2b", "+"))
    });
    ids.collect()
}

fn mime(part: &MessagePart) -> String {
    let known = part.content_type().map(|t| format!("{}/{}", t.ctype(), t.subtype().unwrap_or("octet-stream")));
    let known = known.unwrap_or_else(|| "application/octet-stream".into()).to_lowercase();
    text::header_line(&known, MAX_NAME)
}

/// Numele arătat e chiar numele fișierului salvat, ca extensia văzută să fie cea reală.
fn part_name(part: &MessagePart, mime: &str) -> String {
    if let Some(name) = part.attachment_name().filter(|n| !n.trim().is_empty()) {
        return safe_name(name);
    }
    if let Some(message) = part.nested() {
        let subject = message.headers().subject().unwrap_or(tr!("fișier" => "mesaj")).replace(['/', '\\'], " ");
        return safe_name(&format!("{subject}.eml"));
    }
    let extension = match mime {
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        "application/pdf" => ".pdf",
        "application/zip" => ".zip",
        "text/plain" => ".txt",
        "text/html" => ".html",
        "text/csv" => ".csv",
        "text/calendar" => ".ics",
        "message/rfc822" => ".eml",
        _ => "",
    };
    let kind = if mime.starts_with("image/") { tr!("fișier" => "imagine") } else { tr!("fișier" => "atașament") };
    format!("{kind}{extension}")
}

/// Ce fel de nume am dat noi unei părți fără nume, în orice limbă, și restul lui: „.pdf”.
fn given(name: &str) -> Option<(&'static str, &str)> {
    let kinds = [mark!("fișier" => "mesaj"), mark!("fișier" => "imagine"), mark!("fișier" => "atașament")];
    kinds.into_iter().find_map(|kind| {
        let rest = i18n::every(kind).filter_map(|word| name.strip_prefix(word)).find(|rest| rest.is_empty() || rest.starts_with('.'));
        rest.map(|rest| (kind, rest))
    })
}

/// Numele date de noi rămân cele de pe ecran, chiar dacă limba interfeței s-a schimbat după descărcare.
pub fn keep_names(parts: &mut [Part], shown: &[Part]) {
    for (part, known) in parts.iter_mut().zip(shown) {
        if given(&part.name).is_some_and(|name| given(&known.name) == Some(name)) {
            part.name.clone_from(&known.name);
        }
    }
}

/// Un nume de fișier care nu iese din dosar, nu e ascuns și nu minte despre extensie.
fn safe_name(name: &str) -> String {
    let unseen = |c: char| {
        c.is_control()
            || matches!(c, '\u{AD}' | '\u{61C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
                         | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}')
    };
    let clean = name.replace(unseen, "");
    let edge = |c: char| c == '.' || c.is_whitespace();
    let last = clean.rsplit(['/', '\\']).find(|part| !part.trim_matches(edge).is_empty()).unwrap_or_default();
    let name = last.trim_matches(edge);
    if name.is_empty() {
        return tr!("fișier" => "atașament").into();
    }
    if name.len() <= MAX_FILE_NAME {
        return name.to_owned();
    }
    let extension = name.rfind('.').map(|at| &name[at..]).filter(|e| e.len() <= 20).unwrap_or_default();
    let mut end = MAX_FILE_NAME - extension.len();
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", name[..end].trim_end_matches(edge))
}

/// Un dosar nou în `dir`, pe care îl vede doar utilizatorul.
fn private_dir(dir: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = dir.join(crate::compose::random_name());
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(data)
}

/// Scrie mesajul întreg, așa cum a venit, într-un fișier `.eml` cu numele subiectului.
pub fn save_source(raw: &[u8], dir: &Path) -> std::io::Result<PathBuf> {
    let msg = MessageParser::default().parse_headers(raw);
    let subject = msg.as_ref().and_then(|m| m.subject()).unwrap_or_default();
    let subject = text::header_line(&subject.replace(['/', '\\'], " "), MAX_SUBJECT);
    let subject = if subject.is_empty() { tr!("fișier" => "mesaj") } else { &subject };
    let path = private_dir(dir)?.join(safe_name(&format!("{subject}.eml")));
    write_private(&path, raw)?;
    Ok(path)
}

/// Scrie invitația într-un fișier pe care îl poate deschide un calendar.
pub fn save_calendar(ics: &str, dir: &Path) -> std::io::Result<PathBuf> {
    let path = private_dir(dir)?.join(safe_name(&format!("{}.ics", tr!("fișier" => "invitație"))));
    write_private(&path, ics.as_bytes())?;
    Ok(path)
}

/// Scrie atașamentele cerute (fără listă: toate, în afară de cele din text) într-un dosar nou
/// din `dir`, pe care îl vede doar utilizatorul. Întoarce fișierele în ordinea cerută.
pub fn save_parts(raw: &[u8], known: &[Part], wanted: &[usize], dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let msg = MessageParser::default().parse(raw).ok_or(std::io::ErrorKind::InvalidData)?;
    let parts: Vec<_> = attachments(&msg).collect();
    let all: Vec<usize> = known.iter().filter(|p| !p.inline).map(|p| p.index).collect();
    let wanted = if wanted.is_empty() { &all } else { wanted };
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let dir = private_dir(dir)?;
    let mut used = HashSet::new();
    let mut files = Vec::with_capacity(wanted.len());
    for index in wanted {
        let part = parts.get(*index).ok_or(std::io::ErrorKind::NotFound)?;
        let name = &known.get(*index).ok_or(std::io::ErrorKind::NotFound)?.name;
        let (stem, extension) = name.rfind('.').map_or((name.as_str(), ""), |at| name.split_at(at));
        let unique = (1..).map(|n| if n == 1 { name.clone() } else { format!("{stem} ({n}){extension}") });
        let name = unique.into_iter().find(|n| used.insert(n.to_lowercase())).unwrap_or_default();
        let path = dir.join(name);
        // Câte unul: în memorie nu stau toate atașamentele decodate deodată.
        write_private(&path, &part.decoded())?;
        files.push(path);
    }
    Ok(files)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Verifică TLS și salutul serverelor reale. Nu se autentifică.
    /// Rulează cu: cargo test -- --ignored
    #[tokio::test]
    #[ignore = "are nevoie de internet"]
    async fn known_providers_answer() {
        for p in crate::provider::Provider::ALL {
            let Some(server) = p.imap() else { continue };
            let stream = open_tls(server.host, server.port).await.expect(server.host);
            let mut client = async_imap::Client::new(stream);
            assert!(client.read_response().await.unwrap().is_some());
        }
    }

    /// Textele noastre se citesc apoi ca un răspuns al serverului: în nicio limbă nu au voie să pară
    /// că acesta e doar ocupat, fiindcă acțiunea s-ar relua la nesfârșit.
    #[test]
    fn our_own_reasons_never_look_temporary() {
        for reason in ["comandă refuzată", "salvare refuzată", "căutare fără răspuns", "răspuns incomplet", "nume de dosar nevalid", "fără explicații", "serverul nu permite mutarea mesajelor"] {
            for text in crate::i18n::every(reason) {
                assert!(!MailError::Server(text.to_owned()).is_temporary(), "{text}");
            }
        }
    }

    #[test]
    fn names_given_to_files_are_safe_in_every_language() {
        for key in [mark!("fișier" => "mesaj"), mark!("fișier" => "imagine"), mark!("fișier" => "atașament"), mark!("fișier" => "invitație")] {
            for name in crate::i18n::every(key) {
                assert_eq!(safe_name(&format!("{name}.eml")), format!("{name}.eml"));
            }
        }
    }

    #[test]
    fn text_is_bounded_even_in_a_whole_message() {
        let raw = format!("Content-Type: text/plain; charset=utf-8\r\n\r\na{}", "ș".repeat(2 * MAX_BODY as usize));
        let (content, _) = content(raw.as_bytes(), None);
        assert!(content.text.len() <= MAX_BODY as usize && content.text.len() > MAX_BODY as usize - 4);
    }

    #[test]
    fn small_pieces() {
        assert_eq!(set_uids("1:3,7").collect::<Vec<_>>(), [1, 2, 3, 7]);
        assert_eq!(uid_sets(&[7, 1, 2, 3, 9, 3]), ["1:3,7,9"]);
        assert!(uid_sets(&[]).is_empty());
        let many: Vec<u32> = (0..1000).map(|n| n * 2 + 1).collect();
        assert!(uid_sets(&many).iter().all(|s| s.len() < 910));
        assert_eq!(internal_date("14-Mar-2025 10:42:01 +0200"), Some(1741941721));
        assert_eq!(internal_date(" 4-Mar-2025 10:42:01 +0000"), Some(1741084921));
        assert_eq!(unescape(r#"a\"b\\c"#), r#"a"b\c"#);
        assert!(quote("a\r\nb").is_err());
        let raw = b"References: <1@x>\r\n <2@x>\r\nMessage-Id: <3@x>\r\nReply-To: Lista <l@x.ro>\r\n\r\n";
        let t = thread(raw);
        assert_eq!((t.message_id.as_str(), t.references.as_str()), ("3@x", "1@x 2@x"));
        assert_eq!(t.reply_to, "\"Lista\" <l@x.ro>");
        assert!(MailError::Server("[ALERT] Too many simultaneous connections".into()).is_temporary());
        assert!(!MailError::Server("[CANNOT] read-only".into()).is_temporary());
        let busy = MailError::from(ImapError::No(r#"code: None, info: Some("[UNAVAILABLE] \"imap\" oprit")"#.into()));
        assert_eq!(busy, MailError::Server(r#"[UNAVAILABLE] "imap" oprit"#.into()));
        assert!(busy.is_temporary());
        assert_eq!(explained("code: Some(Alert), info: None"), "fără explicații");
        assert_eq!(explained("simplu"), "simplu");
    }

    #[test]
    fn busy_is_not_full() {
        let server = |text: &str| MailError::Server(text.into());
        assert!(server("[INUSE] Mailbox is locked").is_busy());
        for full in ["[LIMIT] Folder is full", "[OVERQUOTA] bandwidth limits", "[CANNOT] nu"] {
            assert!(!server(full).is_busy(), "{full}");
        }
        assert!(server("[LIMIT] Too many connections").is_temporary()); // la autentificare
        assert!(!MailError::Network.is_busy());
    }

    #[test]
    fn address_families_alternate() {
        let list = ["[::1]:1", "[::2]:1", "[::3]:1", "1.1.1.1:1"].map(|a| a.parse().unwrap());
        let order: Vec<_> = alternate(list.into_iter()).iter().map(ToString::to_string).collect();
        assert_eq!(order, ["[::1]:1", "1.1.1.1:1", "[::2]:1", "[::3]:1"]);
    }

    #[test]
    fn hostile_headers_are_short_and_keep_their_direction() {
        let long = "x".repeat(5000);
        let raw = format!(
            "From: \"Banca\u{202E}moc\" <a\u{202E}@x.ro>\r\nTo: {long}@x.ro, bun@x.ro\r\n\
             Subject: {long}\r\nReply-To: \"{long}\" <r@x.ro>, {long}@x.ro\r\n\r\n"
        );
        let item = Item { uid: Some(1), header: Some(raw.as_bytes()), ..Default::default() };
        let h = header(&item).unwrap();
        assert_eq!((h.from_name.as_str(), h.from_addr.as_str()), ("Bancamoc", "a@x.ro"));
        assert_eq!(h.recipients, "bun@x.ro"); // o adresă tăiată ar fi a altcuiva
        assert_eq!(h.subject.chars().count(), MAX_SUBJECT + 1);
        assert!(h.thread.reply_to.len() < 250 && h.thread.reply_to.ends_with("<r@x.ro>"));
        let raw = format!("From: {long}@x.ro\r\n\r\n");
        let item = Item { uid: Some(1), header: Some(raw.as_bytes()), ..Default::default() };
        assert_eq!(header(&item).unwrap().from_addr, "");
    }

    #[test]
    fn html_only_mail_becomes_text() {
        let raw = b"Content-Type: text/html; charset=utf-8\r\n\r\n<p>Bun\xc4\x83 <b>ziua</b></p>";
        assert_eq!(content(raw, None).0.text, "Bună ziua");
    }

    #[test]
    fn truncated_mail_still_shows_text() {
        let raw = b"Content-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\n\r\nSalut\r\n--x\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nAAAA";
        assert_eq!(content(raw, None).0.text, "Salut");
    }

    #[test]
    fn glimpses_are_words_or_nothing() {
        let coded = |text: &str| {
            encodify::base64::MIME.encode(text.as_bytes())
        };
        let plain = "Content-Type: text/plain; charset=utf-8\r\n";
        let long = "Știri despre țiglă și înghețată. ".repeat(200);
        let html = format!("<html><head><style>{}</style></head><body><p>Bun&#259; ziua,</p><p>Comanda a plecat.</p></body></html>", ".a{color:red}".repeat(9));
        let part = |kind: &str, body: &str| format!("--b1\r\nContent-Type: {kind}\r\n\r\n{body}\r\n");
        let both = "Content-Type: multipart/alternative;\r\n boundary=\"b1\"\r\n\r\n".to_owned();
        let big_css = format!("<html><head><style>{}</style></head><body>Text</body></html>", ".a{color:red}\n".repeat(900));
        for (head, body, shown) in [
            (plain.to_owned(), "Salut,\r\nvin mâine.\r\n".to_owned(), "Salut, vin mâine."),
            (format!("{plain}Content-Transfer-Encoding: base64\r\n\r\n"), coded(&long), "Știri despre țiglă"),
            // Fără rânduri și tăiat în mijlocul unei litere.
            (format!("{plain}Content-Transfer-Encoding: base64\r\n"), coded(&long).replace("\r\n", ""), "Știri despre țiglă"),
            (format!("{plain}Content-Transfer-Encoding: quoted-printable\r\n"), format!("=C8=98tiri =C8=9Bigl=C4=83=\r\n noi {}", "=C8=98i=\r\n".repeat(900)), "Știri țiglă noi"),
            ("Content-Type: text/plain; charset=iso-8859-2\r\nContent-Transfer-Encoding: quoted-printable\r\n".into(), "=AAtiri=2E".into(), "Ştiri."),
            ("Content-Type: text/html; charset=utf-8\r\n".into(), html.clone(), "Bună ziua, Comanda a plecat."),
            ("Content-Type: text/html; charset=utf-8\r\n".into(), big_css.clone(), ""),
            (both.clone(), part("text/plain", "Textul simplu") + &part("text/html", &html) + "--b1--", "Textul simplu"),
            (both.clone(), part("text/plain", " ") + &part("text/html", &html), "Bună ziua, Comanda a plecat."),
            (both.clone(), part("text/plain", &html), "Bună ziua, Comanda a plecat."),
            (both.clone(), part("text/html", &big_css), ""),
            // Antet lipsă sau greșit, dar părțile se văd.
            (String::new(), part("text/plain", "Părți fără antet"), "Părți fără antet"),
            ("Content-Type: multipart/mixed\r\n".into(), part("text/plain", "Fără delimitator"), "Fără delimitator"),
            (String::new(), "Doar text".into(), "Doar text"),
            // Numai fișiere sau cod.
            ("Content-Type: multipart/mixed; boundary=b1\r\n".into(), format!("--b1\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n\r\n{}", coded(&long)), ""),
            ("Content-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n".into(), coded(&long), ""),
            ("Content-Type: text/calendar\r\n".into(), "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n".into(), ""),
            (plain.into(), "https://t.x.ro/c?id=0123456789\r\n-----\r\n".into(), ""),
        ] {
            // Ca de la server: doar începutul.
            let body = &body.as_bytes()[..body.len().min(GLIMPSE)];
            let line = glimpse(head.as_bytes(), body);
            assert!(if shown.is_empty() { line.is_empty() } else { line.starts_with(shown) }, "{head:?}: {line:?}");
            for bad in ["<", "{", "=C", "\u{FFFD}", "b1", "Content-", "color:"] {
                assert!(!line.contains(bad), "{bad}: {line}");
            }
            // Oriunde ar fi tăiat, nu apare cod.
            for end in (0..body.len()).step_by(7) {
                let line = glimpse(head.as_bytes(), &body[..end]);
                assert!(!["<", "{", "\u{FFFD}", "Content-", "color:"].iter().any(|bad| line.contains(bad)), "{end}: {line}");
            }
        }
    }

    #[test]
    fn unsubscribe_is_a_safe_address() {
        let find = |value: &str| content(format!("List-Unsubscribe: {value}\r\nSubject: x\r\n\r\ntext").as_bytes(), None).0.unsubscribe;
        assert_eq!(find("<mailto:u@x.ro?subject=stop>, <https://x.ro/u?a=1&b=2>").as_deref(), Some("https://x.ro/u?a=1&b=2"));
        assert_eq!(find("<http://x.ro/u>, <MAILTO:u@x.ro>").as_deref(), Some("MAILTO:u@x.ro"));
        assert_eq!(find("<https://x.ro/\r\n lung/\r\n\t3>").as_deref(), Some("https://x.ro/lung/3"));
        for bad in ["<http://x.ro/u>", "<javascript:alert(1)>", "<file:///etc/passwd>", "https://x.ro/u", "", "<https://banca.ro@x.ro/>", "<https://localhost/>", "<mailto:nimeni>", "<https://x.ro/\"onclick>", "<https://x.ro/\u{202E}a>"] {
            assert_eq!(find(bad), None, "{bad}");
        }
        assert_eq!(find(&format!("<https://x.ro/{}>", "a".repeat(5000))), None);
        // Doar din antetul mesajului, nu din text.
        assert_eq!(content(b"Subject: x\r\n\r\nList-Unsubscribe: <https://x.ro/u>\r\n", None).0.unsubscribe, None);
    }

    #[test]
    fn answers_without_references_keep_their_parent() {
        let t = thread(b"In-Reply-To: <a@x>\r\nMessage-ID: <b@x>\r\n\r\n");
        assert_eq!((t.message_id.as_str(), t.references.as_str()), ("b@x", "a@x"));
        assert_eq!(thread(b"In-Reply-To: <a@x>\r\nReferences: <0@x> <a@x>\r\n\r\n").references, "0@x a@x");
    }

    #[test]
    fn new_folder_names() {
        for name in ["Facturi", "Clienți & Co", "Știri", "日本語", "🎉 petrecere", "a&b", "țșăîâ", "é"] {
            assert_eq!(utf7(&to_utf7(name)), name);
            assert!(to_utf7(name).is_ascii());
        }
        assert_eq!(to_utf7("Clienţi"), "Clien&AWM-i");
        let slash = list(&[("INBOX", ""), ("Facturi", ""), ("[Gmail]", "\\Noselect")], false);
        assert_eq!(slash.new_name("  Casă   nouă "), Ok("Cas&AQM- nou&AQM-".into()));
        assert_eq!(slash.new_name("Facturi / 2026"), Ok("Facturi/2026".into()));
        for bad in ["", " ", "a//b", "/a", "FACTURI", "inbox", "Inbox/a", "[Gmail]/x", "a*", "a%", "a\\b", "a\"b", "a\r\nDELETE x", "a\u{202E}b", "#news", &"x".repeat(101)] {
            assert!(matches!(slash.new_name(bad), Err(MailError::Refused(_))), "{bad:?}");
        }
        // Punctul desparte dosarele aici, deci nu poate fi în nume; totul stă sub INBOX.
        let dot = sort_folders([("INBOX", "."), ("INBOX.Sent", ".")].iter().filter_map(|(n, d)| Entry::new(n, Some(d), &[])).collect(), false);
        assert_eq!(dot.new_name("Casa/Acte"), Ok("INBOX.Casa.Acte".into()));
        assert!(dot.new_name("S.R.L.").is_err());
        let flat = sort_folders(Entry::new("INBOX", None, &[]).into_iter().collect(), false);
        assert!(flat.new_name("a/b").is_err() && flat.new_name("a").is_ok());
    }

    #[test]
    fn source_has_a_safe_name() {
        let dir = std::env::temp_dir().join(format!("rimimail-eml-{}", std::process::id()));
        for (subject, name) in [("Factura /etc/pass\u{202E}wd", "Factura  etc passwd.eml"), ("", "mesaj.eml"), ("..", "eml"), (&"x".repeat(900), "")] {
            let raw = format!("Subject: {subject}\r\n\r\nabc");
            let file = save_source(raw.as_bytes(), &dir).unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), raw.as_bytes());
            let got = file.file_name().unwrap().to_str().unwrap();
            assert!(got.len() <= MAX_FILE_NAME && file.parent().unwrap().parent().unwrap() == dir);
            assert!(name.is_empty() && got.ends_with(".eml") || got.replace("  ", " ") == name.replace("  ", " "), "{got}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn list(rows: &[(&str, &str)], gmail: bool) -> Folders {
        let entries = rows.iter().filter_map(|(name, attributes)| {
            let attributes: Vec<_> = attributes
                .split(' ')
                .filter(|a| !a.is_empty())
                .map(|a| match a {
                    "\\Noselect" => NameAttribute::NoSelect,
                    "\\All" => NameAttribute::All,
                    "\\Archive" => NameAttribute::Archive,
                    "\\Drafts" => NameAttribute::Drafts,
                    "\\Flagged" => NameAttribute::Flagged,
                    "\\Junk" => NameAttribute::Junk,
                    "\\Sent" => NameAttribute::Sent,
                    "\\Trash" => NameAttribute::Trash,
                    other => NameAttribute::Extension(other.into()),
                })
                .collect();
            Entry::new(name, Some(if name.contains('.') { "." } else { "/" }), &attributes)
        });
        sort_folders(entries.collect(), gmail)
    }

    fn titles(folders: &Folders) -> Vec<(&str, Role)> {
        folders.all.iter().map(|f| (f.title.as_str(), f.role)).collect()
    }

    #[test]
    fn folders_of_each_provider() {
        let gmail = list(
            &[
                ("INBOX", ""),
                ("Archive", ""),
                ("Clien&AWM-i/Vechi", ""),
                ("[Gmail]", "\\Noselect"),
                ("[Gmail]/Toate mesajele", "\\All"),
                ("[Gmail]/Co&Ahk-", "\\Trash"),
                ("[Gmail]/Importante", "\\Important"),
                ("[Gmail]/Cu stea", "\\Flagged"),
                ("[Gmail]/Mesaje trimise", "\\Sent"),
                ("[Gmail]/Mesaje nefinalizate", "\\Drafts"),
                ("[Gmail]/Spam", "\\Junk"),
            ],
            true,
        );
        assert_eq!(gmail.archive.as_deref(), Some("[Gmail]/Toate mesajele"));
        assert_eq!(gmail.trash.as_deref(), Some("[Gmail]/Co&Ahk-"));
        assert_eq!(
            titles(&gmail),
            [
                ("INBOX", Role::Inbox),
                ("Archive", Role::Other),
                ("Clienţi / Vechi", Role::Other),
                ("Toate mesajele", Role::Archive),
                ("Coș", Role::Trash),
                ("Mesaje trimise", Role::Sent),
                ("Mesaje nefinalizate", Role::Drafts),
                ("Spam", Role::Junk),
            ]
        );

        // iCloud: fără atribute. Un nume scris altfel e al utilizatorului.
        let icloud = list(
            &[("INBOX", ""), ("Archive", ""), ("Deleted Messages", ""), ("Junk", ""), ("Sent Messages", ""), ("Drafts", ""), ("trash", "")],
            false,
        );
        let roles: Vec<_> = icloud.all.iter().map(|f| f.role).collect();
        use Role::*;
        assert_eq!(roles, [Inbox, Archive, Trash, Junk, Sent, Drafts, Other]);

        // Totul sub INBOX, iar atributul câștigă în fața numelui.
        let cpanel = list(&[("Inbox", ""), ("INBOX.Trash", ""), ("INBOX.Gunoi", "\\Trash"), ("INBOX.Sent", ""), ("INBOX.Casa.Acte", "")], false);
        assert_eq!((cpanel.trash.as_deref(), cpanel.sent.as_deref()), (Some("INBOX.Gunoi"), Some("INBOX.Sent")));
        assert_eq!(
            titles(&cpanel),
            [("INBOX", Inbox), ("Trash", Other), ("Gunoi", Trash), ("Sent", Sent), ("Casa / Acte", Other)]
        );
        assert_eq!(cpanel.all[0].name, "INBOX");
        // Un răspuns fără INBOX nu e o listă completă.
        assert!(list(&[("Casa", "")], false).all.is_empty());
    }

    #[test]
    fn folder_names_are_decoded() {
        for (raw, title) in [
            ("Clien&AWM-i", "Clienţi"),
            ("A&-B", "A&B"),
            ("&ZeVnLIqe-", "日本語"),
            ("&2D3eAA-", "😀"),
            ("&AWM", "&AWM"),
            ("&!!-", "&!!-"),
            ("Ține", "Ține"),
        ] {
            assert_eq!(utf7(raw), title);
        }
    }

    const PNG: &str = "iVBORw0KGgo=";

    fn mixed(parts: &[&str]) -> String {
        let parts: String = parts.iter().map(|p| format!("--x\r\n{p}\r\n")).collect();
        format!("Subject: s\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n{parts}--x--\r\n")
    }

    #[test]
    fn parts_of_a_message() {
        let raw = mixed(&[
            "Content-Type: multipart/related; boundary=y\r\n\r\n--y\r\nContent-Type: text/html\r\n\r\n<p>Bun <img src=\"cid:logo@x\"></p>\r\n--y\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--y--",
            &format!("Content-Type: image/png; name=poza.png\r\nContent-ID: <alta@x>\r\nContent-Disposition: inline\r\nContent-Transfer-Encoding: base64\r\n\r\n{PNG}"),
            "Content-Type: application/pdf; name=\"../../fac\u{202E}tura.pdf\"\r\n\r\n%PDF",
            "Content-Type: message/rfc822\r\n\r\nSubject: Vechi/nou\r\n\r\ntext",
            "Content-Type: text/plain; name=note.txt\r\nContent-Disposition: attachment\r\n\r\nnote",
        ]);
        let (c, images) = content(raw.as_bytes(), None);
        assert_eq!(c.text, "Bun");
        assert!(c.html.as_deref().is_some_and(|h| h.contains("cid:logo@x")));
        let found: Vec<_> = c.parts.iter().map(|p| (p.index, p.name.as_str(), p.inline, p.size)).collect();
        assert_eq!(
            found,
            [
                (0, "imagine.png", true, 8),
                (1, "poza.png", false, 8), // nu apare în text, deci nu are voie să fie ascunsă
                (2, "factura.pdf", false, 4),
                (3, "Vechi nou.eml", false, 26),
                (4, "note.txt", false, 4),
            ]
        );
        assert_eq!((images.len(), images[0].0), (1, 0));
        assert!(!c.partial);
    }

    #[test]
    fn invitations_in_every_shape() {
        use crate::invite::{MAX, tests::GOOGLE};
        let part = |kind: &str, rest: &str| format!("Content-Type: {kind}\r\n{rest}\r\n{GOOGLE}");
        let (own, file) = (part("text/calendar; charset=UTF-8; method=REQUEST", ""), part("application/ics; name=\"invite.ics\"", "Content-Disposition: attachment; filename=\"invite.ics\"\r\n"));
        let plain = "Content-Type: text/plain\r\n\r\nTe invit";
        let both = |parts: &[&str]| mixed(parts).replace("multipart/mixed", "multipart/alternative");
        let inner = format!("Content-Type: multipart/alternative; boundary=y\r\n\r\n--y\r\n{plain}\r\n--y\r\n{own}\r\n--y--");
        for (raw, text, parts) in [
            (mixed(&[&inner, &file]), "Te invit", 2),
            (both(&[plain, "Content-Type: text/html\r\n\r\n<p>Te invit</p>", &own]), "Te invit", 1),
            (both(&[plain, &own]), "Te invit", 1),
            (format!("Subject: s\r\n{own}"), "", 1),
            (mixed(&[plain, &part("text/calendar; name=a.ics", "Content-Disposition: inline\r\n")]), "Te invit", 1),
            (mixed(&[plain, &file]), "Te invit", 1),
            (mixed(&[plain, &part("application/octet-stream; name=a.ICS", "")]), "Te invit", 1),
        ] {
            let (c, _) = content(raw.as_bytes(), None);
            assert_eq!((c.text.as_str(), c.parts.len()), (text, parts), "{raw}");
            assert_eq!(c.invite.map(|i| i.trim_end().to_owned()).as_deref(), Some(GOOGLE.trim_end()), "{raw}");
        }
        // Tăiată, prea mare sau fără eveniment: rămâne doar atașament.
        let raw = mixed(&[plain, &own]);
        let (c, _) = content(&raw.as_bytes()[..raw.len() - 60], Some(raw.len()));
        assert_eq!((c.invite, c.parts.len()), (None, 1));
        for text in [GOOGLE.replace("SEQUENCE:1", &format!("X-A:{}", "a".repeat(MAX))), GOOGLE.replace("VEVENT", "VTODO")] {
            let (c, _) = content(mixed(&[plain, &format!("Content-Type: text/calendar\r\n\r\n{text}")]).as_bytes(), None);
            assert_eq!((c.invite, c.parts.len()), (None, 1));
        }
        // O literă tăiată de îndoitură și un alt set de caractere.
        let cut = [b"Content-Type: text/calendar; charset=utf-8\r\n\r\n", GOOGLE.replace("Ședință", "\u{1}").as_bytes()].concat();
        let at = cut.iter().position(|b| *b == 1).unwrap();
        let cut = [&cut[..at], b"\xC8\r\n \x98edin\xC8\x9B\xC4\x83", &cut[at + 1..]].concat();
        let old = [b"Content-Type: text/calendar; charset=iso-8859-2\r\n\r\n", GOOGLE.replace("Ședință", "\u{1}").replace("Bună", "Buna").as_bytes()].concat();
        let old: Vec<u8> = old.into_iter().flat_map(|b| if b == 1 { b"\xAAedin\xFE\xE3".to_vec() } else { vec![b] }).collect();
        for (raw, title) in [(cut, "Ședință de proiect"), (old, "Şedinţă de proiect")] {
            let invite = content(&raw, None).0.invite.unwrap();
            assert_eq!(crate::invite::parse(&invite).unwrap().title, title);
        }
    }

    #[test]
    fn an_invitation_is_saved_only_for_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("rimimail-ics-{}", crate::compose::random_name()));
        let path = save_calendar("BEGIN:VCALENDAR\r\n", &base).unwrap();
        assert_eq!(path.file_name().unwrap(), "invitație.ics");
        assert_eq!(std::fs::read(&path).unwrap(), b"BEGIN:VCALENDAR\r\n");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn cut_message_keeps_what_arrived() {
        let data = "QUJD".repeat(300);
        let raw = mixed(&["Content-Type: text/plain\r\n\r\nSalut", &format!("Content-Type: application/pdf; name=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\n{data}")]);
        let (whole, _) = content(raw.as_bytes(), None);
        assert_eq!(whole.parts[0].size, 900);
        let (c, _) = content(&raw.as_bytes()[..raw.len() - 900], Some(raw.len()));
        assert!(c.partial && c.text == "Salut");
        assert!(c.parts[0].size.abs_diff(900) < 20, "{}", c.parts[0].size);
    }

    #[test]
    fn a_start_is_shown_only_with_all_its_text_and_pictures() {
        let long = "QUJD".repeat(2000);
        let text = "Content-Type: multipart/alternative; boundary=y\r\n\r\n--y\r\nContent-Type: text/plain\r\n\r\nsimplu\r\n--y\r\nContent-Type: text/html\r\n\r\n<p>frumos <img src=\"cid:poza@x\"></p>\r\n--y--\r\n";
        let picture = format!("Content-Type: image/png\r\nContent-ID: <poza@x>\r\nContent-Transfer-Encoding: base64\r\n\r\n{long}\r\n");
        let file = format!("Content-Type: application/pdf; name=a.pdf\r\nContent-Disposition: attachment\r\nContent-Transfer-Encoding: base64\r\n\r\n{long}\r\n");
        let raw = mixed(&[text, &picture, &file]);
        let (header, end) = (raw.find("application/pdf").unwrap(), raw.rfind("QUJD").unwrap());
        let data = header + raw[header..].find("QUJD").unwrap();
        for at in (0..header).step_by(37) {
            assert!(!is_enough(&raw.as_bytes()[..at]), "{at}");
        }
        for at in (data + 1..end).step_by(97) {
            assert!(is_enough(&raw.as_bytes()[..at]), "{at}");
        }
        // Un singur text lung, tăiat, nu ajunge niciodată.
        let plain = format!("Subject: x\r\nContent-Type: text/html\r\n\r\n<p>{long}");
        assert!(!is_enough(plain.as_bytes()));
        // O imagine care nu există în mesaj: nu se arată cu locul ei gol.
        let missing = mixed(&[text, &file]);
        assert!(!is_enough(&missing.as_bytes()[..missing.len() - 200]));
    }

    #[test]
    fn hostile_messages_do_not_overflow() {
        let mut deep = String::new();
        for i in 0..20_000 {
            deep += &format!("Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n");
        }
        let nested = "Content-Type: message/rfc822\r\n\r\n".repeat(20_000);
        let many = mixed(&vec!["Content-Type: a/b\r\n\r\nx"; 20_000]);
        // Pe stiva mică a unui fir obișnuit.
        for raw in [deep, nested, many] {
            let (c, _) = std::thread::spawn(move || content(raw.as_bytes(), None)).join().unwrap();
            assert!(c.parts.len() <= 10_000);
        }
    }

    #[test]
    fn file_names_are_safe() {
        for (name, safe) in [
            ("factura.pdf", "factura.pdf"),
            ("/etc/passwd", "passwd"),
            ("..\\..\\boot.ini", "boot.ini"),
            ("..", "atașament"),
            (" ./. ", "atașament"),
            (".bashrc", "bashrc"),
            ("a\u{202E}fdp.exe", "afdp.exe"),
            ("virus.desktop\u{200B}. ", "virus.desktop"),
            ("a\r\nb\0.txt", "ab.txt"),
            ("dosar/", "dosar"),
            ("țuică.txt", "țuică.txt"),
        ] {
            assert_eq!(safe_name(name), safe, "{name:?}");
        }
        let long = safe_name(&format!("{}.pdf", "ț".repeat(200)));
        assert!(long.len() <= MAX_FILE_NAME && long.ends_with("ț.pdf"));
        assert!(safe_name(&"x.".repeat(400)).len() <= MAX_FILE_NAME);
    }
}
