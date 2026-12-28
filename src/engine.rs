//! Motorul de sincronizare: un singur fir de execuție pentru toate conturile.
//!
//! Fiecare cont are o sarcină cu o singură conexiune IMAP. Când nu are de
//! lucru, conexiunea stă în IDLE și serverul ne anunță la mesaj nou. Doar căutarea
//! pe server deschide, cât e nevoie, încă una (vezi `search`).
//!
//! Acțiunile utilizatorului (citit, stea, mutare) se scriu întâi în baza de date de
//! interfață; motorul le duce pe server și le confirmă. O întrerupere nu pierde nimic,
//! iar pașii repetați după reconectare au același rezultat. O singură excepție: pe un
//! server fără MOVE, o copiere întreruptă poate lăsa o copie în plus, niciodată o pierdere;
//! după două copieri fără răspuns mesajul rămâne pe loc, iar utilizatorul află.
//!
//! Conexiunea stă în INBOX. Un alt dosar se deschide doar cât e nevoie de el, iar uid-urile
//! locale se folosesc numai după ce s-a verificat că serverul nu l-a renumerotat.
//! O eroare a altui dosar nu oprește INBOX-ul; doar o conexiune căzută o face.
//!
//! Rândurile de sub subiect sunt lucrul cel mai puțin urgent: se cer câte puține, doar când
//! nimeni nu așteaptă nimic, și niciodată la nesfârșit pentru același mesaj.
//!
//! La fel de liniștit se află de la cine sunt mesajele descărcate de versiuni mai vechi (vezi `kinds`);
//! cele noi o spun în antetul cu care vin.
//!
//! Conținutul mesajelor care vor fi deschise probabil se aduce din timp (vezi `ahead`), în bucăți:
//! un clic așteaptă cel mult după una. Nimic nu se marchează citit și nimic nu se cere din internet
//! în numele mesajului.

mod search;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::{Receiver, Sender};
use gtk::glib;
use tokio::task::AbortHandle;

use crate::ahead::{Ahead, Half, Next, Why, Wish};
use crate::compose::{self, Attachment, ComposeError, Outgoing};
use crate::imap::{self, Folders, Io, MailError, Mailbox, Result, Session};
use crate::kinds::Category;
use crate::login::{Login, Proof};
use crate::model::{Account, Content, Flags, Header, Mark, Message, NewAccount, Part, Place, Role, Thread};
use crate::oauth::{self, Token, Web};
use crate::rules;
use crate::secrets::Secrets;
use crate::smtp::{self, SendError};
use crate::store::{Copying, DEPTH, FolderState, GLIMPSES, Held, Store};
use crate::{text, update};
use search::Seeker;
pub use search::{Hits, Quest};

const INBOX: &str = "INBOX";
const BATCH: usize = 100;
/// O conexiune pierdută în timpul somnului laptopului se observă cel târziu acum.
const IDLE_LIMIT: Duration = Duration::from_secs(5 * 60);
const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// Doar o conexiune care a ținut atât dovedește că serverul merge; altfel un server care
/// închide la IDLE ar primi o autentificare la fiecare două secunde.
const STEADY: Duration = Duration::from_secs(60);
/// Mesajele mai vechi de atât la pornire nu se anunță. O zi acoperă și un ceas greșit.
const ANNOUNCE: i64 = 24 * 60 * 60;
/// Cât timp se mai împrospătează singur dosarul deschis ultima dată.
const VIEWED: Duration = Duration::from_secs(30 * 60);
/// Cât de des se verifică și mesajele mai vechi decât cele ținute la zi: cu anii se adună mii.
const RECHECK: Duration = Duration::from_secs(30 * 60);
/// După o parolă refuzată: serverele mai refuză din greșeală și una bună. Mai des ar putea
/// bloca contul.
const AUTH_AGAIN: [Duration; 2] = [Duration::from_secs(10 * 60), Duration::from_secs(60 * 60)];
/// O așteptare întreruptă de server mai repede de atât, fără nimic nou, amână următoarea.
const BRIEF: Duration = Duration::from_secs(10);
const REST_MIN: Duration = Duration::from_secs(1);
const REST_MAX: Duration = Duration::from_secs(60);
const STRIKES: u8 = 2;
/// Pentru câte dosare se cer numerele la fiecare sincronizare.
const COUNTED: usize = 40;
/// Pentru câte mesaje se cere deodată rândul de sub subiect: cel mult 40 KB, ca o cerere sosită
/// între timp să aștepte cât mai puțin.
const GLIMPSE_BATCH: usize = 10;
/// Câte astfel de cereri se fac în alt dosar înainte ca INBOX să fie citit din nou.
const GLIMPSE_STAY: usize = GLIMPSES / GLIMPSE_BATCH;
/// După atâtea eșecuri la rând, contul rămâne fără aceste rânduri până la repornire.
const GLIMPSE_FAILURES: u8 = 4;
/// Pentru câte mesaje vechi din Inbox se cere deodată antetul după care se grupează: vreo 50 KB.
const SORT_BATCH: usize = 50;
/// Pe internet cu plată sau în economisire se cere doar pentru atâtea, cele mai noi.
const SORT_THRIFTY: usize = 50;
/// După atâtea eșecuri la rând, contul rămâne cu ce se bănuiește după adrese, până la repornire.
const SORT_FAILURES: u8 = 4;
/// Câte mesaje din Inbox au conținutul adus din timp: cele mai noi și, pe lângă ele, cele mai noi
/// necitite. Primele câteva vin înaintea oricărui alt lucru.
const NEWEST: usize = 30;
const UNREAD: usize = 20;
const TOP: usize = 5;
/// Un mesaj cu mai mult text și imagini de atât se aduce abia la clic.
const MOST_AHEAD: usize = 1024 * 1024;
/// Cât se aduce din timp pentru un cont până la repornire. Peste atât vin doar mesajele noi și
/// vecinii celui citit.
const AHEAD_BUDGET: usize = 60 * 1024 * 1024;
/// Prima bucată cerută la un clic: aproape orice mesaj încape întreg.
const FIRST_LOOK: usize = 192 * 1024;
/// După atâtea eșecuri la rând, contul se lasă o oră fără nimic adus din timp.
const AHEAD_FAILURES: u8 = 4;
const AHEAD_REST: Duration = Duration::from_secs(60 * 60);
/// Cât așteaptă anunțul unui mesaj nou după conținutul lui, și pentru câte mesaje.
const ANNOUNCE_WAIT: Duration = Duration::from_secs(2);
const ANNOUNCED: usize = 5;
/// Conținutul adus din timp și nedeschis se uită după atâtea secunde, în afară de cel al primelor
/// 100 de mesaje ale contului; peste 1000 nu rămâne niciodată.
const AHEAD_AGE: i64 = 60 * 24 * 60 * 60;
const AHEAD_KEPT: (usize, usize) = (100, 1000);
const TIDY: Duration = Duration::from_secs(6 * 60 * 60);
/// Ceasul firului stă cât doarme calculatorul, deci ora se verifică măcar atât de des.
const SNOOZE_CHECK: Duration = Duration::from_secs(60);
/// Peste atât, atașamentele nu trec de niciun furnizor obișnuit.
pub const MAX_ATTACHMENTS: u64 = 25 * 1024 * 1024;

pub enum Command {
    /// `password` e gol când contul intră prin browser; atunci urmează întâi `Browse`.
    AddAccount { settings: NewAccount, password: String },
    RemoveAccount(i64),
    /// Altă parolă sau încă o conectare în browser; contul poate trece și de la una la alta.
    Renew { account: i64, login: Login, password: String },
    /// Utilizatorul nu mai așteaptă `AddAccount` sau `Renew`; dacă nu s-a salvat încă nimic, nu mai
    /// vine niciun răspuns.
    CancelSignIn,
    Refresh,
    LoadBody(i64),
    /// La fel, pentru un program de AI: după tot ce așteaptă utilizatorul și fără să pară că mesajul a
    /// fost deschis. Vine cu `Contents`, sau cu `NotForAi` dacă nu se poate.
    LoadForAi(i64),
    /// Interfața a notat acțiuni noi în baza de date.
    Push,
    /// Trimite ciorna cu acest id.
    Send(i64),
    /// Calculatorul s-a trezit sau s-a schimbat rețeaua: conexiunile vechi nu mai sunt bune.
    Reconnect,
    /// Sincronizează acum acest dosar, fiindcă utilizatorul îl privește. Rămâne la zi și după.
    OpenFolder(i64),
    /// Descarcă și mesaje mai vechi din acest dosar.
    Older(i64),
    /// Descarcă atașamente în fișiere. `parts` gol: toate, în afară de cele din text. După
    /// răspuns, conținutul salvat al mesajului are lista completă de atașamente.
    Fetch { message: i64, parts: Vec<usize>, ticket: u64 },
    /// Rândul de sub subiect pentru mesajele care se văd acum în listă, cel mult 60. Se aduce
    /// când nu e altceva de făcut; vine cu `MessagesChanged`.
    Previews(Vec<i64>),
    /// Conținutul mesajelor care se văd acum în listă, dacă lipsește. O cerere nouă o înlocuiește pe
    /// cea veche. Vine cu `Contents`.
    Ahead(Vec<i64>),
    /// Utilizatorul citește mesajul acesta, iar `next` sunt cele pe care le va deschide probabil
    /// după el, cel mai probabil primul.
    Reading { message: i64, next: Vec<i64> },
    /// Internet cu plată sau economie de energie: din timp vin doar mesajele noi și vecinii celui citit.
    Thrift(bool),
    /// Descarcă mesajul întreg, așa cum a venit, într-un fișier `.eml`. Răspunsul e `Fetched`,
    /// cu un singur fișier.
    Source { message: i64, ticket: u64 },
    /// Creează un dosar: „Nume” sau „Părinte / Nume”. Urmează `FoldersChanged` sau `ActionFailed`.
    CreateFolder { account: i64, name: String },
    /// Caută pe server. O înlocuiește pe cea de dinainte; fără dosare, doar o oprește.
    Search(Quest),
    /// Întreabă care e ultima versiune publicată. Dacă se află, urmează `Newest`.
    LookForUpdate,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    AccountAdded(Result<i64>),
    AccountRemoved(Result<()>),
    /// Răspunsul la `Renew`: cum intră contul de acum.
    Renewed(Result<Login>),
    /// Pagina furnizorului, de deschis în browser.
    Browse(String),
    State(i64, State),
    /// Prima sincronizare: câte mesaje din câte s-au descărcat.
    Progress { account: i64, done: usize, total: usize },
    /// Lista de mesaje s-a schimbat în baza de date.
    MessagesChanged,
    /// Răspunsul la `LoadBody`. La un mesaj cu atașamente mari vine de două ori: întâi când textul
    /// se poate citi, apoi când se știu și toate atașamentele.
    Body(i64, Result<()>),
    /// Conținutul acestor mesaje a venit din timp și se poate arăta pe loc.
    Contents(Vec<i64>),
    /// De ce nu vine mesajul cerut cu `LoadForAi`.
    NotForAi(i64, AiAnswer),
    /// Mesaje necitite sosite de la ultima sincronizare, cel mult cu o zi înainte de
    /// pornire, cele mai noi primele. Conținutul primelor `ANNOUNCED` e deja în baza de date, dacă
    /// a venit în cel mult două secunde.
    NewMail(Vec<Message>),
    /// Serverul a refuzat o acțiune; mesajele au revenit la starea de dinainte.
    ActionFailed(MailError),
    Sent { draft: i64, result: std::result::Result<(), SendFailure> },
    /// Mesajul a plecat, dar copia din Trimise nu s-a putut salva.
    SentCopyFailed,
    /// Copia pentru Trimise e pe drum; până la `SentCopySaved` sau `SentCopyFailed` aplicația nu se închide.
    SentCopyStarted,
    /// Atâtea mesaje există pe server, dar el nu le poate citi, deci lipsesc din listă.
    Unreadable(usize),
    SentCopySaved,
    /// Dosarele unui cont sau numerele lor s-au schimbat.
    FoldersChanged,
    /// Răspunsul la `OpenFolder` și `Older`. Vine și neîntrebat, când dosarul deschis ultima
    /// dată se împrospătează singur.
    FolderSynced { folder: i64, result: Result<()> },
    /// Mesaje amânate al căror timp a venit, cele mai recente primele. Și la pornire, dacă
    /// aplicația era închisă atunci.
    Awake(Vec<Message>),
    /// Răspunsul la `Fetch` și `Source`: fișierele, în ordinea cerută.
    Fetched { ticket: u64, result: Result<Vec<PathBuf>> },
    /// Răspunsul la `Search`, unul singur pentru fiecare dosar cerut. Mesajele sunt deja în baza de date.
    /// O căutare înlocuită nu mai primește răspunsuri.
    Found { ticket: u64, folder: i64, result: Result<Hits> },
    /// Ultima versiune publicată, de exemplu „0.2.0”; poate fi chiar cea de acum.
    Newest(String),
}

/// De ce nu a plecat un mesaj, în cuvinte pentru utilizator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendFailure {
    pub text: String,
    /// Poate a plecat totuși.
    pub unsure: bool,
}

impl From<String> for SendFailure {
    fn from(text: String) -> Self {
        Self { text, unsure: false }
    }
}

/// Ce s-a ales de un mesaj cerut de un program de AI. Numerele le citește celălalt proces, din starea
/// acțiunii `fetch-for-ai`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiAnswer {
    /// Cerut. Rămâne așa și după ce a venit: atunci e în baza de date.
    Asked = 0,
    /// Fără internet, sau serverul nu vrea.
    Refused = 1,
    Gone = 2,
    /// Contul sau dosarul nu e pentru AI, ori conținutul e deja aici.
    Denied = 3,
    /// Internet cu plată sau economie de energie.
    Saving = 4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Syncing,
    Ready,
    Failed(MailError),
}

#[derive(Debug)]
enum Request {
    Refresh,
    Body(i64),
    ForAi(i64),
    Push,
    SaveSent(SentCopy),
    /// Furnizorul și-a salvat singur copia unui mesaj trimis.
    SentElsewhere,
    Folder { id: i64, older: bool },
    Fetch(Download),
    Source(Download),
    Previews(Vec<i64>),
    Ahead(Vec<i64>, Why),
    /// Verifică mesajele cu stea găsite prin căutare în acest dosar.
    Starred(i64),
    CreateFolder(String),
    Reconnect,
}

/// O cerere de atașamente. Primește exact un răspuns, și dacă contul dispare între timp:
/// un mesaj redirecționat așteaptă după ea.
#[derive(Debug)]
struct Download {
    message: i64,
    parts: Vec<usize>,
    ticket: u64,
    events: Sender<Event>,
    result: Result<Vec<PathBuf>>,
}

impl Drop for Download {
    fn drop(&mut self) {
        let result = std::mem::replace(&mut self.result, Err(MailError::Gone));
        let _ = self.events.try_send(Event::Fetched { ticket: self.ticket, result });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Job {
    Sync,
    Count,
}

/// Starea unei conexiuni, pe lângă sesiune.
struct Work {
    account: i64,
    inbox: i64,
    folders: Folders,
    /// S-a deschis alt dosar, deci INBOX trebuie citit din nou înainte de așteptare:
    /// serverul nu spune ce s-a schimbat în el între timp.
    away: bool,
    /// De făcut când nu așteaptă nimeni: dosare de sincronizat și de numărat.
    sync: Vec<i64>,
    count: VecDeque<i64>,
    /// Refuzate de server acum; se mai încearcă o dată la runda următoare.
    retry: Vec<i64>,
    /// Când s-au verificat ultima dată și mesajele de sub fereastră, pentru fiecare dosar.
    checked: HashMap<i64, Instant>,
    /// Mesaje lipsă dintre cele vechi și fereastră, de descărcat pe rând.
    gaps: HashMap<i64, Vec<u32>>,
    /// Mesaje (dosar, id) cărora le lipsește rândul de sub subiect.
    glimpses: VecDeque<(i64, i64)>,
    /// Mesaje al căror conținut se aduce din timp.
    ahead: Ahead,
    /// Începutul mesajului pe care îl așteaptă un program de AI.
    for_ai: Option<Half>,
    /// Poate mai sunt mesaje în Inbox despre care nu se știe de la cine sunt.
    sorting: bool,
    /// Ce se întreabă acum la Gmail.
    search: Option<Search>,
    /// S-a încercat pe conexiunea aceasta citirea destinatarilor din Trimise.
    learned: bool,
    /// Câte cereri pentru rânduri și conținut s-au făcut de când INBOX nu mai e deschis.
    stayed: usize,
    /// Runda aceasta a adus sau a dus ceva.
    news: bool,
    /// Cererile contului, doar ca să se vadă dacă așteaptă vreuna.
    requests: Option<Receiver<Request>>,
    /// Cele luate deja din canal, în ordine.
    backlog: VecDeque<Request>,
}

impl Work {
    fn new(account: i64, inbox: i64, folders: Folders) -> Self {
        Self {
            account,
            inbox,
            folders,
            away: false,
            sync: Vec::new(),
            count: VecDeque::new(),
            retry: Vec::new(),
            checked: HashMap::new(),
            gaps: HashMap::new(),
            glimpses: VecDeque::new(),
            ahead: Ahead::default(),
            for_ai: None,
            sorting: false,
            search: None,
            learned: false,
            stayed: 0,
            news: false,
            requests: None,
            backlog: VecDeque::new(),
        }
    }

    /// Următoarea cerere a utilizatorului. Ultimul mesaj deschis trece primul: cine coboară repede prin
    /// listă îl vede pe acela, nu pe cele peste care a trecut.
    fn next(&mut self, requests: &Receiver<Request>) -> std::result::Result<Request, async_channel::TryRecvError> {
        let end = loop {
            match requests.try_recv() {
                Ok(request) => self.backlog.push_back(request),
                Err(end) => break end,
            }
        };
        let click = self.backlog.iter().rposition(|r| matches!(r, Request::Body(_)));
        let at = click.or_else(|| self.backlog.iter().position(|r| !matches!(r, Request::ForAi(_))));
        at.and_then(|at| self.backlog.remove(at)).ok_or(end)
    }

    /// Ce vrea un program de AI. Rămâne la rând până la `answered_ai`.
    fn wanted_by_ai(&self) -> Option<i64> {
        self.backlog.iter().find_map(|r| if let Request::ForAi(id) = r { Some(*id) } else { None })
    }

    fn answered_ai(&mut self, message: i64) {
        self.backlog.retain(|r| !matches!(r, Request::ForAi(id) if *id == message));
        self.for_ai = None;
    }

    /// Așteaptă utilizatorul ceva?
    fn is_asked(&mut self) -> bool {
        while let Some(Ok(request)) = self.requests.as_ref().map(Receiver::try_recv) {
            self.backlog.push_back(request);
        }
        self.backlog.iter().any(|r| !matches!(r, Request::ForAi(_)))
    }

    /// Data viitoare dosarul se verifică în întregime.
    fn forget_checked(&mut self, folder: i64) {
        self.checked.remove(&folder);
        self.gaps.remove(&folder);
    }

    fn sync_later(&mut self, folder: i64) {
        if folder == self.inbox {
            self.away = true;
        } else if !self.sync.contains(&folder) {
            self.sync.push(folder);
        }
    }

    /// `soon`: se văd acum pe ecran, deci înaintea celorlalte.
    fn glimpse_later(&mut self, found: Vec<(i64, i64)>, soon: bool) {
        if soon {
            self.glimpses.retain(|g| !found.contains(g));
            found.into_iter().rev().for_each(|g| self.glimpses.push_front(g));
        } else {
            let new: Vec<_> = found.into_iter().filter(|g| !self.glimpses.contains(g)).collect();
            self.glimpses.extend(new);
        }
    }

    fn count_later(&mut self, folder: i64) {
        if folder != self.inbox && !self.count.contains(&folder) {
            self.count.push_back(folder);
        }
    }
}

/// Mesajele din Inbox fără categoria Gmail și categoriile despre care încă nu s-a întrebat.
struct Search {
    uids: Vec<u32>,
    left: Vec<Category>,
}

/// Ce s-a întâmplat cu mesajele unei mutări reușite.
enum Moved {
    Away,
    /// Au rămas și în dosarul de unde au plecat.
    Stayed,
}

/// Copia pentru Trimise a unui mesaj plecat. Oricum s-ar termina (salvată, refuzată, cont
/// șters între timp), interfața află exact o dată, fiindcă altfel ar aștepta-o la închidere.
#[derive(Debug)]
struct SentCopy {
    raw: Vec<u8>,
    events: Sender<Event>,
    saved: bool,
}

impl SentCopy {
    fn new(raw: Vec<u8>, events: Sender<Event>) -> Self {
        let _ = events.try_send(Event::SentCopyStarted);
        Self { raw, events, saved: false }
    }
}

impl Drop for SentCopy {
    fn drop(&mut self) {
        let _ = self.events.try_send(if self.saved { Event::SentCopySaved } else { Event::SentCopyFailed });
    }
}

/// Pornește motorul. Canalele se folosesc din firul interfeței.
pub fn start(db: PathBuf) -> (Sender<Command>, Receiver<Event>) {
    let (command_tx, command_rx) = async_channel::unbounded();
    let (event_tx, event_rx) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("sync".into())
        // Răspunsurile IMAP cu multe paranteze se citesc recursiv, iar biblioteca nu are o
        // limită. Stiva mare doar o îndepărtează; un server rău intenționat o poate atinge.
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let store = Store::open(&db).expect("baza de date a fost deja deschisă de interfață");
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio");
            let cache = glib::user_cache_dir().join("rimimail/attachments");
            // Atașamentele deschise data trecută nu mai sunt de folos nimănui.
            let _ = std::fs::remove_dir_all(&cache);
            let engine = Rc::new(Engine::new(store, Secrets::Keyring, event_tx, cache));
            tokio::task::LocalSet::new().block_on(&runtime, engine.run(command_rx));
        })
        .expect("firul de sincronizare");
    (command_tx, event_rx)
}

struct Engine {
    store: RefCell<Store>,
    secrets: Secrets,
    web: Web,
    /// Jetonul fiecărui cont care intră prin browser. Cine îl ține încuiat poate schimba și secretul
    /// din keyring, deci IMAP și trimiterea nu îl reînnoiesc de două ori.
    tokens: RefCell<HashMap<i64, Slot>>,
    /// Conectarea din browser care se mai poate opri.
    signing: RefCell<Option<AbortHandle>>,
    /// Câte un cont se salvează odată: secretul și rândul din baza de date merg împreună.
    adding: tokio::sync::Mutex<()>,
    events: Sender<Event>,
    workers: RefCell<HashMap<i64, Worker>>,
    /// Conexiunile pentru căutare, doar cât e nevoie de ele.
    seekers: RefCell<HashMap<i64, Seeker>>,
    /// De câte ori s-a schimbat rețeaua: conexiunile de căutare dinainte nu mai sunt bune.
    network: Cell<u32>,
    started: i64,
    /// Unde se scriu atașamentele descărcate.
    cache: PathBuf,
    /// Dosarul privit al fiecărui cont și de când.
    viewed: RefCell<HashMap<i64, (i64, Instant)>>,
    /// Mesajele (dosar, uid) despre care s-a spus deja că serverul nu le poate citi.
    unreadable: RefCell<HashSet<(i64, u32)>>,
    /// Message-ID-urile aduse în Inbox de utilizator: nu sunt mesaje noi de anunțat.
    returned: RefCell<HashSet<String>>,
    /// Dosare rămase de sincronizat când a căzut conexiunea unui cont.
    unfinished: RefCell<HashMap<i64, Vec<i64>>>,
    /// De câte ori la rând a eșuat un dosar, separat la sincronizare și la numărare. După `STRIKES` nu se mai încearcă singur: poate
    /// chiar el face să cadă conexiunea, iar INBOX trebuie să meargă.
    struck: RefCell<HashMap<(i64, Job), u8>>,
    /// De câte ori la rând a eșuat aducerea rândurilor de sub subiect, pentru fiecare cont.
    blind: RefCell<HashMap<i64, u8>>,
    /// La fel, pentru antetele după care se grupează Inboxul, respectiv pentru categoriile Gmail.
    puzzled: RefCell<HashMap<i64, u8>>,
    uncategorized: RefCell<HashMap<i64, u8>>,
    /// De câte ori s-a cerut din timp un mesaj fără să vină; de la `STRIKES` rămâne pentru clic.
    tried: RefCell<HashMap<i64, u8>>,
    /// La fel, la rând, pentru un cont întreg, și de când.
    deaf: RefCell<HashMap<i64, (u8, Instant)>>,
    /// Câți octeți s-au adus din timp pentru fiecare cont.
    spent: RefCell<HashMap<i64, usize>>,
    thrifty: Cell<bool>,
    /// Poate s-a schimbat ora la care se întoarce următorul mesaj amânat.
    snoozes: tokio::sync::Notify,
}

type Slot = Rc<tokio::sync::Mutex<Option<Token>>>;

struct Worker {
    requests: Sender<Request>,
    task: AbortHandle,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Engine {
    fn new(store: Store, secrets: Secrets, events: Sender<Event>, cache: PathBuf) -> Self {
        Self {
            store: RefCell::new(store),
            secrets,
            web: Web::Real,
            tokens: RefCell::default(),
            signing: RefCell::default(),
            adding: tokio::sync::Mutex::default(),
            events,
            workers: RefCell::default(),
            seekers: RefCell::default(),
            network: Cell::default(),
            started: now(),
            cache,
            unreadable: RefCell::default(),
            viewed: RefCell::default(),
            returned: RefCell::default(),
            unfinished: RefCell::default(),
            struck: RefCell::default(),
            blind: RefCell::default(),
            puzzled: RefCell::default(),
            uncategorized: RefCell::default(),
            tried: RefCell::default(),
            deaf: RefCell::default(),
            spent: RefCell::default(),
            thrifty: Cell::default(),
            snoozes: tokio::sync::Notify::new(),
        }
    }

    /// Se spune o singură dată pentru fiecare mesaj, deși se încearcă la fiecare sincronizare.
    fn report_unreadable(&self, folder: i64, uids: &[u32]) {
        let mut known = self.unreadable.borrow_mut();
        let new = uids.iter().filter(|uid| known.insert((folder, **uid))).count();
        if new > 0 {
            self.emit(Event::Unreadable(new));
        }
    }

    fn emit(&self, event: Event) {
        // Un mesaj amânat a cărui mutare a fost refuzată își așteaptă din nou ora.
        if matches!(event, Event::ActionFailed(_)) {
            self.snoozes.notify_one();
        }
        // Eșuează doar când interfața s-a închis.
        let _ = self.events.try_send(event);
    }

    /// Cere ceva sarcinii unui cont. False: contul nu mai există.
    fn ask(&self, account: i64, request: Request) -> bool {
        let workers = self.workers.borrow();
        workers.get(&account).is_some_and(|w| w.requests.try_send(request).is_ok())
    }

    /// Păstrează copia pentru conexiunea următoare a contului.
    fn save_later(&self, account: i64, copy: SentCopy) {
        self.ask(account, Request::SaveSent(copy));
    }

    fn ask_all(&self, request: impl Fn() -> Request) {
        for worker in self.workers.borrow().values() {
            let _ = worker.requests.try_send(request());
        }
    }

    async fn run(self: Rc<Self>, commands: Receiver<Command>) {
        if let Err(e) = self.store.borrow().recover_outbox() {
            eprintln!("mesajele nesigure: {e}");
        }
        let accounts = self.store.borrow().accounts();
        for account in accounts.unwrap_or_default() {
            self.clone().spawn(account);
        }
        let this = self.clone();
        tokio::task::spawn_local(async move { this.keep_snoozes().await });
        let this = self.clone();
        tokio::task::spawn_local(async move { this.keep_tidy().await });
        while let Ok(command) = commands.recv().await {
            self.obey(command);
        }
    }

    /// Uită din când în când conținutul adus din timp pe care nu l-a deschis nimeni.
    async fn keep_tidy(&self) {
        // Nu la pornire, când toți au altceva de făcut.
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            // Câte puține, ca interfața să nu aștepte după baza de date.
            const SOME: usize = 25;
            let mut gone = SOME;
            while gone == SOME {
                let result = self.store.borrow_mut().forget_ahead(now() - AHEAD_AGE, AHEAD_KEPT, SOME);
                gone = result.unwrap_or_else(|e| {
                    eprintln!("conținutul vechi: {e}");
                    0
                });
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            self.forget_strays().await;
            self.ask_starred();
            if let Err(e) = self.store.borrow().forget_ruled(now() - 2 * rules::REACH) {
                eprintln!("mesajele atinse de reguli: {e}");
            }
            tokio::time::sleep(TIDY).await;
        }
    }

    /// Readuce mesajele amânate la timpul lor. Nu are nevoie de internet.
    async fn keep_snoozes(&self) {
        loop {
            let limit = match self.wake() {
                // Fără mesaje amânate nu e nimic de urmărit.
                Ok(None) => Duration::MAX,
                Ok(Some(at)) => Duration::from_secs((at - now()).max(1) as u64).min(SNOOZE_CHECK),
                Err(e) => {
                    eprintln!("mesajele amânate: {e}");
                    SNOOZE_CHECK
                }
            };
            let _ = tokio::time::timeout(limit, self.snoozes.notified()).await;
        }
    }

    /// Întoarce când e următorul.
    fn wake(&self) -> Result<Option<i64>> {
        let mut store = self.store.borrow_mut();
        if store.next_awake()?.is_none_or(|at| at > now()) {
            return Ok(store.next_awake()?);
        }
        let awake = store.wake(now())?;
        if !awake.is_empty() {
            self.emit(Event::MessagesChanged);
            self.emit(Event::Awake(awake));
        }
        Ok(store.next_awake()?)
    }

    /// Ce durează rulează separat, ca să nu țină pe loc celelalte cereri.
    fn obey(self: &Rc<Self>, command: Command) {
        let this = self.clone();
        // Interfața scrie singură amânările în baza de date, iar după somn ora a sărit înainte.
        if matches!(command, Command::Push | Command::Refresh | Command::Reconnect) {
            self.snoozes.notify_one();
        }
        match command {
            Command::AddAccount { settings, password } => {
                let task = tokio::task::spawn_local(async move {
                    let result = this.add_account(settings, &password, imap::connect).await;
                    if let Ok(account) = &result {
                        this.clone().spawn(account.clone());
                    }
                    this.emit(Event::AccountAdded(result.map(|a| a.id)));
                });
                self.sign_in_task(Some(task.abort_handle()));
            }
            Command::RemoveAccount(id) => {
                tokio::task::spawn_local(async move {
                    let result = this.remove_account(id).await;
                    this.emit(Event::AccountRemoved(result));
                });
            }
            Command::Renew { account, login, password } => {
                let task = tokio::task::spawn_local(async move {
                    let result = this.renew_account(account, login, &password, imap::connect).await;
                    if result.is_ok() {
                        this.ask(account, Request::Refresh);
                    }
                    this.emit(Event::Renewed(result.map(|()| login)));
                });
                self.sign_in_task(Some(task.abort_handle()));
            }
            Command::CancelSignIn => self.sign_in_task(None),
            Command::Send(id) => {
                tokio::task::spawn_local(async move {
                    let result = this.send(id).await;
                    this.emit(Event::Sent { draft: id, result });
                });
            }
            Command::LookForUpdate => {
                tokio::task::spawn_local(async move {
                    if let Some(version) = update::newest().await {
                        this.emit(Event::Newest(version));
                    }
                });
            }
            Command::Refresh => self.ask_all(|| Request::Refresh),
            Command::Push => self.ask_all(|| Request::Push),
            Command::Reconnect => {
                self.network.set(self.network.get() + 1);
                self.ask_all(|| Request::Reconnect);
            }
            Command::LoadBody(id) => {
                let place = self.store.borrow().locate(id).ok().flatten();
                let asked = place.is_some_and(|(account, ..)| self.ask(account, Request::Body(id)));
                if !asked {
                    self.emit(Event::Body(id, Err(MailError::Gone)));
                }
            }
            Command::LoadForAi(id) => {
                let place = self.store.borrow().locate(id).ok().flatten();
                if self.thrifty.get() {
                    self.emit(Event::NotForAi(id, AiAnswer::Saving));
                } else if !place.is_some_and(|(account, ..)| self.ask(account, Request::ForAi(id))) {
                    self.emit(Event::NotForAi(id, AiAnswer::Gone));
                }
            }
            Command::OpenFolder(id) => self.ask_folder(id, false),
            Command::Older(id) => self.ask_folder(id, true),
            Command::Fetch { message, parts, ticket } => self.ask_file(message, parts, ticket, Request::Fetch),
            Command::Source { message, ticket } => self.ask_file(message, Vec::new(), ticket, Request::Source),
            Command::Previews(mut ids) => {
                ids.truncate(GLIMPSES);
                let mut own: HashMap<i64, Vec<i64>> = HashMap::new();
                for id in ids {
                    if let Ok(Some((account, ..))) = self.store.borrow().locate(id) {
                        own.entry(account).or_default().push(id);
                    }
                }
                for (account, ids) in own {
                    self.ask(account, Request::Previews(ids));
                }
            }
            Command::Ahead(mut ids) => {
                ids.truncate(GLIMPSES);
                self.ask_ahead(&ids, Why::Shown);
            }
            Command::Reading { message, next } => {
                if let Err(e) = self.store.borrow().mark_opened(message) {
                    eprintln!("mesajul deschis: {e}");
                }
                self.ask_ahead(&next, Why::Near);
            }
            Command::Thrift(on) => self.thrifty.set(on),
            Command::Search(quest) => self.ask_search(quest),
            Command::CreateFolder { account, name } => {
                if !self.ask(account, Request::CreateFolder(name)) {
                    self.emit(Event::ActionFailed(MailError::Refused(tr!("Contul nu mai există.").into())));
                }
            }
        }
    }

    /// Doar pentru mesajele fără conținut: altfel fiecare oprire a listei ar întrerupe așteptarea.
    fn ask_ahead(&self, ids: &[i64], why: Why) {
        if self.thrifty.get() && why > Why::First {
            return;
        }
        let mut own: HashMap<i64, Vec<i64>> = HashMap::new();
        let left = |id: &i64| self.tried.borrow().get(id).is_some_and(|n| *n >= STRIKES);
        for wanted in self.store.borrow().contents_missing(ids).unwrap_or_default().into_iter().filter(|w| !left(&w.id)) {
            let account = self.store.borrow().locate(wanted.id).ok().flatten().map(|(account, ..)| account);
            if let Some(account) = account.filter(|id| self.can_ahead(*id)) {
                own.entry(account).or_default().push(wanted.id);
            }
        }
        for (account, ids) in own {
            self.ask(account, Request::Ahead(ids, why));
        }
    }

    fn ask_file(&self, message: i64, parts: Vec<usize>, ticket: u64, request: impl Fn(Download) -> Request) {
        let place = self.store.borrow().locate(message).ok().flatten();
        let result = Err(MailError::Gone);
        let download = Download { message, parts, ticket, events: self.events.clone(), result };
        // Fără cont, cererea se pierde aici, iar asta e și răspunsul.
        if let Some((account, ..)) = place {
            self.ask(account, request(download));
        }
    }

    fn ask_folder(&self, id: i64, older: bool) {
        let folder = self.store.borrow().folder_state(id).ok().flatten();
        if !folder.is_some_and(|f| self.ask(f.account_id, Request::Folder { id, older })) {
            let result = Err(MailError::NoFolder(Place::Folder(id)));
            self.emit(Event::FolderSynced { folder: id, result });
        }
    }

    /// Răspunsul unei cereri la care nu se mai ajunge. Ce e notat în baza de date se reia singur.
    fn refuse(&self, request: Request, error: &MailError) {
        match request {
            Request::Body(id) => self.emit(Event::Body(id, Err(error.clone()))),
            Request::ForAi(id) => self.emit(Event::NotForAi(id, AiAnswer::Refused)),
            Request::Folder { id, .. } => {
                self.emit(Event::FolderSynced { folder: id, result: Err(error.clone()) });
            }
            Request::Fetch(mut download) | Request::Source(mut download) => download.result = Err(error.clone()),
            Request::CreateFolder(_) => self.emit(Event::ActionFailed(error.clone())),
            _ => {}
        }
    }

    // --- conturi ---

    /// O singură conectare odată, cu parolă sau în browser: cea nouă o oprește pe cea veche, ca
    /// răspunsul ei să nu ajungă la altă fereastră.
    fn sign_in_task(&self, new: Option<AbortHandle>) {
        if let Some(old) = self.signing.replace(new) {
            old.abort();
        }
    }

    async fn add_account<S: Io>(
        &self,
        mut settings: NewAccount,
        password: &str,
        connect: impl AsyncFn(&NewAccount, &[String], &Proof) -> Result<(Session<S>, String)>,
    ) -> Result<Account> {
        if self.store.borrow().has_account(&settings.email)? {
            return Err(MailError::Duplicate);
        }
        let usernames = settings.provider.usernames(&settings.email);
        let (username, secret, token) = self.try_login(&settings, &usernames, password, connect).await?;
        settings.username = username;
        let _one = self.adding.lock().await;
        // Cât s-a așteptat, aceeași adresă putea fi adăugată altfel, iar secretul ei e altul.
        if self.store.borrow().has_account(&settings.email)? {
            return Err(MailError::Duplicate);
        }
        // Întâi secretul: un cont fără el nu ar fi de folos.
        self.secrets.set(&settings.email, &secret).await?;
        let store = self.store.borrow();
        let id = store.add_account(&settings)?;
        self.tokens.borrow_mut().insert(id, Rc::new(tokio::sync::Mutex::new(token)));
        store.account(id)?.ok_or(MailError::Gone)
    }

    async fn renew_account<S: Io>(
        &self,
        id: i64,
        login: Login,
        password: &str,
        connect: impl AsyncFn(&NewAccount, &[String], &Proof) -> Result<(Session<S>, String)>,
    ) -> Result<()> {
        let account = self.store.borrow().account(id)?.ok_or(MailError::Gone)?;
        let s = NewAccount { login, ..account.settings };
        let (_, secret, token) = self.try_login(&s, std::slice::from_ref(&s.username), password, connect).await?;
        let slot = self.slot(id);
        let mut held = slot.lock().await;
        // Cât s-a așteptat, contul putea fi șters.
        self.store.borrow().account(id)?.ok_or(MailError::Gone)?;
        self.secrets.set(&s.email, &secret).await?;
        self.store.borrow().set_login(id, login)?;
        *held = token;
        Ok(())
    }

    /// Verifică pe server o parolă sau o conectare în browser. Întoarce numele de utilizator acceptat,
    /// ce se pune în keyring și jetonul de acum.
    async fn try_login<S: Io>(
        &self,
        s: &NewAccount,
        usernames: &[String],
        password: &str,
        connect: impl AsyncFn(&NewAccount, &[String], &Proof) -> Result<(Session<S>, String)>,
    ) -> Result<(String, String, Option<Token>)> {
        if s.login == Login::Password {
            let password = s.provider.clean_password(password);
            let (_, username) = connect(s, usernames, &Proof::Password(password.clone())).await?;
            self.signing.take();
            return Ok((username, password, None));
        }
        let app = browser_app(s)?;
        let (token, refresh) = oauth::sign_in(&self.web, &app, &s.email, |page| self.emit(Event::Browse(page))).await?;
        let (mut session, username) = connect(s, usernames, &Proof::Token(token.access.clone())).await?;
        // Outlook.com lasă contul să intre și cu IMAP oprit; refuzul vine abia la prima comandă.
        session.open(INBOX).await?;
        // De aici se salvează, deci nu se mai poate opri.
        self.signing.take();
        Ok((username, refresh, Some(token)))
    }

    fn slot(&self, account: i64) -> Slot {
        self.tokens.borrow_mut().entry(account).or_default().clone()
    }

    /// Ce se arată acum serverelor contului. Jetonul se reînnoiește doar când e nevoie.
    async fn proof(&self, id: i64) -> Result<(NewAccount, Proof)> {
        let slot = self.slot(id);
        let mut held = slot.lock().await;
        // Citit abia acum: cât s-a așteptat, contul putea trece la alt fel de conectare.
        let s = self.store.borrow().account(id)?.ok_or(MailError::Gone)?.settings;
        if s.login == Login::Password {
            let password = self.secrets.get(&s.email).await?;
            return Ok((s, Proof::Password(password)));
        }
        if let Some(token) = held.as_ref().filter(|t| t.until > now()) {
            return Ok((s, Proof::Token(token.access.clone())));
        }
        let app = browser_app(&s)?;
        let refresh = self.secrets.get(&s.email).await.map_err(|e| if e == MailError::Auth { MailError::SignIn } else { e })?;
        let (token, next) = oauth::renew(&self.web, &app, &refresh).await?;
        if let Some(next) = next.filter(|next| *next != refresh)
            && let Err(e) = self.secrets.set(&s.email, &next).await
        {
            // Cel vechi rămâne bun: nu se anulează la folosire.
            eprintln!("salvarea jetonului de reînnoire: {e}");
        }
        let proof = Proof::Token(token.access.clone());
        *held = Some(token);
        Ok((s, proof))
    }

    /// Uită jetonul refuzat de server. True: merită încă o încercare, cu altul.
    fn refuse_token(&self, id: i64, proof: &Proof) -> bool {
        let Proof::Token(refused) = proof else { return false };
        // Încuiat, cineva îl înnoiește deja.
        if let Ok(mut held) = self.slot(id).try_lock()
            && held.as_ref().is_some_and(|t| t.access == *refused)
        {
            *held = None;
        }
        true
    }

    /// Conectarea unui cont existent. Un jeton refuzat se schimbă o singură dată.
    async fn log_in<T>(&self, id: i64, connect: impl AsyncFn(&NewAccount, &[String], &Proof) -> Result<T>) -> Result<T> {
        let (s, proof) = self.proof(id).await?;
        match connect(&s, std::slice::from_ref(&s.username), &proof).await {
            Err(MailError::Auth) if self.refuse_token(id, &proof) => {
                let (s, proof) = self.proof(id).await?;
                connect(&s, std::slice::from_ref(&s.username), &proof).await
            }
            other => other,
        }
    }

    async fn remove_account(&self, id: i64) -> Result<()> {
        let account = self.store.borrow().account(id)?.ok_or(MailError::Gone)?;
        if self.store.borrow().is_sending(id)? {
            return Err(MailError::Refused(tr!("Un mesaj tocmai se trimite. Încearcă peste un minut.").into()));
        }
        // Sarcina se oprește doar după ce contul chiar a fost șters.
        self.store.borrow().remove_account(id)?;
        if let Some(worker) = self.workers.borrow_mut().remove(&id) {
            worker.task.abort();
        }
        self.seekers.borrow_mut().remove(&id);
        // Atașamentele deschise pleacă și ele, chiar și ale altor conturi: se descarcă din nou.
        for folder in std::fs::read_dir(&self.cache).into_iter().flatten().flatten() {
            let _ = std::fs::remove_dir_all(folder.path());
        }
        // O reînnoire începută ar pune secretul la loc după ștergere.
        let slot = self.slot(id);
        let _held = slot.lock().await;
        if let Err(e) = self.secrets.delete(&account.settings.email).await {
            eprintln!("ștergerea parolei: {e}");
        }
        self.tokens.borrow_mut().remove(&id);
        Ok(())
    }

    fn spawn(self: Rc<Self>, account: Account) {
        let (requests, rx) = async_channel::unbounded();
        let (id, this) = (account.id, self.clone());
        let task = tokio::task::spawn_local(async move {
            this.keep_connected(id, rx, async || this.connect(id).await).await;
        });
        let worker = Worker { requests, task: task.abort_handle() };
        self.workers.borrow_mut().insert(id, worker);
    }

    // --- conexiunea unui cont ---

    /// Ține contul conectat; după o eroare așteaptă tot mai mult între încercări.
    async fn keep_connected<S: Io>(
        &self,
        account: i64,
        requests: Receiver<Request>,
        connect: impl AsyncFn() -> Result<Session<S>>,
    ) {
        let mut backoff = BACKOFF_MIN;
        let mut refused = 0;
        loop {
            self.emit(Event::State(account, State::Syncing));
            let error = match connect().await {
                Ok(session) => {
                    refused = 0;
                    let began = tokio::time::Instant::now();
                    match self.serve(session, account, &requests).await {
                        Ok(End::Closed) => return,
                        Ok(End::Reconnect) => {
                            backoff = BACKOFF_MIN;
                            continue;
                        }
                        Err(e) => {
                            if began.elapsed() >= STEADY {
                                backoff = BACKOFF_MIN;
                                // Serverele închid și sesiunile bune după câteva ore. E o problemă
                                // doar dacă nici conectarea de acum nu merge.
                                if e == MailError::Network {
                                    continue;
                                }
                            }
                            e
                        }
                    }
                }
                Err(e) => e,
            };
            let retry = match error {
                MailError::Auth | MailError::SignIn => {
                    refused += 1;
                    AUTH_AGAIN.get(refused - 1).copied()
                }
                // Fereastra de deblocare închisă de utilizator nu se redeschide singură.
                MailError::KeyringLocked => None,
                _ => Some(backoff),
            };
            self.emit(Event::State(account, State::Failed(error.clone())));
            match self.pause(account, retry, &requests, &error).await {
                Pause::Closed => return,
                Pause::Asked => backoff = BACKOFF_MIN,
                Pause::Over => backoff = (backoff * 2).min(BACKOFF_MAX),
            }
        }
    }

    async fn connect(&self, account: i64) -> Result<Session<impl Io + use<>>> {
        let (session, _) = self.log_in(account, imap::connect).await?;
        Ok(session)
    }

    /// Așteaptă reîncercarea sau o cerere care o grăbește.
    async fn pause(
        &self,
        account: i64,
        limit: Option<Duration>,
        requests: &Receiver<Request>,
        error: &MailError,
    ) -> Pause {
        // Cererile obișnuite nu grăbesc încă o încercare cu o parolă refuzată.
        let eager = limit.is_some() && !error.needs_login();
        let mut unsaved = Vec::new();
        let wait = async {
            loop {
                match requests.recv().await {
                    Ok(Request::SaveSent(copy)) => unsaved.push(copy),
                    Ok(Request::Refresh) => return Pause::Asked,
                    // Schimbarea rețelei nu repară o parolă greșită.
                    Ok(Request::Reconnect) if !eager => {}
                    Ok(Request::Reconnect) => return Pause::Asked,
                    Ok(request) => {
                        // Cine deschide un dosar vrea o încercare acum. Rămâne de sincronizat la
                        // conectare, deci răspunsul bun vine singur după acesta.
                        let shown = match &request {
                            Request::Folder { id, .. } => self.watch(account, *id).is_ok(),
                            _ => false,
                        };
                        self.refuse(request, error);
                        if shown && eager {
                            return Pause::Asked;
                        }
                    }
                    Err(_) => return Pause::Closed,
                }
            }
        };
        let end = match limit {
            Some(limit) => tokio::time::timeout(limit, wait).await.unwrap_or(Pause::Over),
            None => wait.await,
        };
        unsaved.into_iter().for_each(|copy| self.save_later(account, copy));
        end
    }

    /// Bucla unei conexiuni reușite.
    async fn serve<S: Io>(
        &self,
        mut session: Session<S>,
        id: i64,
        requests: &Receiver<Request>,
    ) -> Result<End> {
        let inbox = self.store.borrow().folder(id, INBOX)?.id;
        let mut work = Work::new(id, inbox, self.list(&mut session, id).await?);
        work.sync = self.unfinished.borrow_mut().remove(&id).unwrap_or_default();
        work.requests = Some(requests.clone());
        let end = self.converse(session, &mut work, requests).await;
        // Cele neatinse își așteaptă răspunsul mai departe, în canal.
        for request in std::mem::take(&mut work.backlog) {
            self.ask(id, request);
        }
        // Mesajul se vede, dar restul lui nu mai vine.
        for half in work.ahead.halves().into_iter().filter(|h| h.asked) {
            self.emit(Event::Body(half.wish.message, Err(MailError::Network)));
        }
        work.sync.append(&mut work.retry);
        self.unfinished.borrow_mut().insert(id, work.sync);
        end
    }

    async fn converse<S: Io>(
        &self,
        mut session: Session<S>,
        work: &mut Work,
        requests: &Receiver<Request>,
    ) -> Result<End> {
        let (id, inbox) = (work.account, work.inbox);
        let mut listed = Instant::now();
        // Un server care anunță câte ceva la fiecare așteptare ar primi altfel cereri fără oprire.
        let mut rest = Duration::ZERO;
        let mut rested = tokio::time::Instant::now();
        let mut woken = false;
        // S-a cerut vreun rând de sub subiect de la ultima sincronizare?
        let mut peeked = false;
        loop {
            work.news = false;
            self.emit(Event::State(id, State::Syncing));
            if listed.elapsed() >= IDLE_LIMIT {
                // Un refuz aici nu strică nimic: rămâne lista știută.
                match self.list(&mut session, id).await {
                    Ok(folders) => work.folders = folders,
                    Err(MailError::Network) => return Err(MailError::Network),
                    Err(e) => eprintln!("lista de dosare: {e}"),
                }
                listed = Instant::now();
            }
            self.sync(&mut session, work, inbox, false).await?;
            self.emit(Event::State(id, State::Ready));
            self.push_others(&mut session, work).await?;
            self.plan(work)?;

            let mut held = None;
            loop {
                let request = match held.take().map_or_else(|| work.next(requests), Ok) {
                    Ok(request) => request,
                    Err(async_channel::TryRecvError::Closed) => return Ok(End::Closed),
                    Err(async_channel::TryRecvError::Empty) => {
                        // Ce va deschide utilizatorul imediat trece înaintea dosarelor pe care nu le privește.
                        if self.bring(&mut session, work, Why::First, None).await? {
                            continue;
                        }
                        if self.load_for_ai(&mut session, work).await? {
                            continue;
                        }
                        // Câte un pas, ca o cerere sosită între timp să nu aștepte după toate.
                        if self.step(&mut session, work).await? {
                            continue;
                        }
                        // Trezire la timp pentru mutările al căror „Anulează” expiră.
                        let due = self.store.borrow().next_move(id)?;
                        // Cel mai puțin urgent, câte puțin: între timp poate sosi altceva de făcut.
                        let line = work.glimpses.front().map(|(folder, _)| *folder);
                        let content = work.ahead.first().is_some_and(|why| why <= self.patience(id));
                        if line.is_some() || work.sorting || content {
                            // Un mesaj nou anunțat între ele nu așteaptă până la sfârșit. O singură
                            // dată la fiecare pas: unele servere anunță mereu câte ceva.
                            if std::mem::take(&mut peeked) && session.drain() {
                                break;
                            }
                            if due.is_some_and(|at| at <= now()) {
                                held = Some(Request::Push);
                                continue;
                            }
                            if let Some(folder) = line {
                                self.glimpse(&mut session, work, folder).await?;
                            } else if content {
                                // Înaintea sortării: de el depinde cât de repede se deschide un mesaj.
                                self.bring(&mut session, work, self.patience(id), None).await?;
                            } else {
                                self.sort(&mut session, work).await?;
                            }
                            peeked = true;
                            continue;
                        }
                        let limit = due.map_or(IDLE_LIMIT, |at| {
                            let seconds = (at - now()).clamp(0, 300) as u64;
                            Duration::from_secs(seconds) + Duration::from_millis(200)
                        });
                        if std::mem::take(&mut woken) {
                            // Anunțul a adus ceva? Un mesaj nou nu întârzie niciodată.
                            rest = if work.news { Duration::ZERO } else { (rest * 2).clamp(REST_MIN, REST_MAX) };
                            rested = tokio::time::Instant::now() + rest;
                        }
                        let left = rested.saturating_duration_since(tokio::time::Instant::now());
                        if !left.is_zero() {
                            match tokio::time::timeout(left.min(limit), requests.recv()).await {
                                Ok(Ok(request)) => held = Some(request),
                                Ok(Err(_)) => return Ok(End::Closed),
                                Err(_) if due.is_some_and(|at| at <= now()) => held = Some(Request::Push),
                                Err(_) => {}
                            }
                            continue;
                        }
                        let asleep = tokio::time::Instant::now();
                        let abandon = |r: &_| matches!(r, Ok(Request::Reconnect));
                        let (result, got) =
                            session.wait(limit.min(IDLE_LIMIT), requests.recv(), abandon).await;
                        let brief = asleep.elapsed() < BRIEF;
                        let request = match (got, due) {
                            (Some(Ok(request)), _) => request,
                            (Some(Err(_)), _) => return Ok(End::Closed),
                            (None, Some(at)) if at <= now() => Request::Push,
                            (None, _) => {
                                woken = brief;
                                Request::Refresh
                            }
                        };
                        if !brief {
                            rest = Duration::ZERO;
                        }
                        match result {
                            Ok(s) => session = s,
                            Err(_) if matches!(request, Request::Reconnect) => return Ok(End::Reconnect),
                            Err(e) => {
                                // Conexiunea a căzut; cererea primește totuși un răspuns.
                                match request {
                                    // Nu s-a trimis nimic din ea, deci se poate relua.
                                    Request::SaveSent(copy) => self.save_later(id, copy),
                                    request => self.refuse(request, &e),
                                }
                                return Err(e);
                            }
                        }
                        request
                    }
                };
                match request {
                    Request::Body(message) => {
                        let result = self.fetch_body(&mut session, work, message).await;
                        self.recheck(work, message, result.as_ref().err())?;
                        let error = result.as_ref().err().cloned();
                        if result != Ok(false) {
                            self.emit(Event::Body(message, result.map(|_| ())));
                        }
                        match error {
                            // Un alt dosar ocupat nu e un motiv de reconectare.
                            Some(e) if e == MailError::Network || (!work.away && e.is_temporary()) => return Err(e),
                            _ => {}
                        }
                    }
                    // A întrerupt așteptarea. O ia `load_for_ai`, după ce a mai cerut utilizatorul între timp.
                    Request::ForAi(_) => work.backlog.push_back(request),
                    Request::Push => {
                        if session.is_in(INBOX) {
                            let folder = self.store.borrow().folder_state(inbox)?;
                            if let Some(folder) = folder {
                                self.push(&mut session, work, &folder).await?;
                            }
                        }
                        self.push_others(&mut session, work).await?;
                    }
                    Request::SaveSent(mut copy) => {
                        let sent = work.folders.sent.clone();
                        let saved = match &sent {
                            // Gmail (și pe domenii proprii) face singur copia.
                            _ if session.is_gmail() => Ok(()),
                            Some(folder) => session.append(folder, &copy.raw).await,
                            None => Err(MailError::Gone),
                        };
                        copy.saved = saved.is_ok();
                        // După un APPEND eșuat conexiunea poate fi desincronizată. Nu se
                        // reia: poate copia a ajuns totuși.
                        if let (Err(e), Some(_)) = (saved, &sent) {
                            return Err(e);
                        }
                        drop(copy);
                        self.touch(work, sent.as_deref())?;
                    }
                    Request::SentElsewhere => {
                        let sent = work.folders.sent.clone();
                        self.touch(work, sent.as_deref())?;
                    }
                    Request::Folder { id: folder, older } => {
                        self.watch(id, folder)?;
                        self.sync_shown(&mut session, work, folder, older).await?;
                    }
                    Request::Fetch(mut download) => {
                        let Download { message, .. } = download;
                        let parts = std::mem::take(&mut download.parts);
                        download.result = self.fetch_parts(&mut session, work, message, parts).await;
                        self.recheck(work, message, download.result.as_ref().err())?;
                        if download.result == Err(MailError::Network) {
                            return Err(MailError::Network);
                        }
                    }
                    Request::Source(mut download) => {
                        let message = download.message;
                        download.result = self.fetch_source(&mut session, work, message).await;
                        self.recheck(work, message, download.result.as_ref().err())?;
                        if download.result == Err(MailError::Network) {
                            return Err(MailError::Network);
                        }
                    }
                    Request::Previews(ids) => {
                        let missing = self.store.borrow().glimpses_missing(&ids)?;
                        if self.can_glimpse(id) {
                            work.glimpse_later(missing.iter().map(|(id, folder, ..)| (*folder, *id)).collect(), true);
                        }
                    }
                    Request::Ahead(ids, why) => {
                        let missing = self.store.borrow().contents_missing(&ids)?;
                        self.wish(work, missing.into_iter().map(|w| (w.folder, w.id)), why, true);
                    }
                    Request::Starred(folder) => match self.check_starred(&mut session, work, folder).await {
                        Err(MailError::Network) => return Err(MailError::Network),
                        Err(e) => eprintln!("mesajele cu stea: {e}"),
                        Ok(()) => {}
                    },
                    Request::CreateFolder(name) => {
                        if let Err(e) = self.create_folder(&mut session, work, &name).await {
                            self.emit(Event::ActionFailed(e.clone()));
                            if e == MailError::Network {
                                return Err(e);
                            }
                        }
                    }
                    Request::Reconnect => return Ok(End::Reconnect),
                    Request::Refresh => break,
                }
            }
        }
    }

    // --- dosare ---

    async fn list<S: Io>(&self, session: &mut Session<S>, account: i64) -> Result<Folders> {
        let folders = session.folders().await?;
        if !folders.all.is_empty() && self.store.borrow_mut().set_folders(account, &folders.all)? {
            self.emit(Event::FoldersChanged);
        }
        Ok(folders)
    }

    async fn create_folder<S: Io>(&self, session: &mut Session<S>, work: &mut Work, title: &str) -> Result<()> {
        // Dacă legătura cade după creare, dosarul apare la reconectare, iar o nouă încercare spune
        // că există deja.
        session.create(&work.folders.new_name(title)?).await?;
        let known = session.folders().await?;
        if !known.all.is_empty() {
            self.store.borrow_mut().set_folders(work.account, &known.all)?;
            work.folders = known;
        }
        self.emit(Event::FoldersChanged);
        Ok(())
    }

    /// Ține minte ce dosar privește utilizatorul. INBOX se sincronizează oricum.
    fn watch(&self, account: i64, folder: i64) -> Result<()> {
        let state = self.store.borrow().folder_state(folder)?;
        let mut viewed = self.viewed.borrow_mut();
        if state.is_some_and(|f| f.role != Role::Inbox) {
            viewed.insert(account, (folder, Instant::now()));
        } else {
            viewed.remove(&account);
        }
        Ok(())
    }

    /// După fiecare sincronizare a INBOX-ului: dosarul privit și numerele celorlalte.
    fn plan(&self, work: &mut Work) -> Result<()> {
        std::mem::take(&mut work.retry).into_iter().for_each(|folder| work.sync_later(folder));
        let viewed = self.viewed.borrow().get(&work.account).copied();
        if let Some((folder, _)) = viewed.filter(|(_, since)| since.elapsed() < VIEWED) {
            work.sync_later(folder);
        }
        let folders = self.store.borrow().folders()?;
        let (account, inbox) = (work.account, work.inbox);
        let others = folders.iter().filter(|f| f.account_id == account && f.id != inbox);
        others.take(COUNTED).for_each(|f| work.count_later(f.id));
        Ok(())
    }

    /// Mesajele din acest dosar s-au schimbat prin noi: se numără, iar dacă era descărcat se
    /// și sincronizează.
    fn touch(&self, work: &mut Work, name: Option<&str>) -> Result<()> {
        let Some(name) = name else { return Ok(()) };
        if let Some(folder) = self.store.borrow().find_folder(work.account, name)? {
            if folder.synced {
                work.sync_later(folder.id);
            }
            work.count_later(folder.id);
        }
        Ok(())
    }

    fn strike(&self, folder: i64, job: Job) -> u8 {
        let mut struck = self.struck.borrow_mut();
        let times = struck.entry((folder, job)).or_default();
        *times = times.saturating_add(1);
        *times
    }

    /// Face un singur lucru dintre cele amânate. False: nu mai e nimic, iar INBOX e deschis.
    async fn step<S: Io>(&self, session: &mut Session<S>, work: &mut Work) -> Result<bool> {
        if let Some(folder) = work.sync.pop() {
            let viewed = self.viewed.borrow().get(&work.account).is_some_and(|(id, _)| *id == folder);
            let result = if viewed {
                self.sync_shown(session, work, folder, false).await
            } else {
                self.sync(session, work, folder, false).await
            };
            match result {
                Err(MailError::Network) => {
                    if self.strike(folder, Job::Sync) < STRIKES {
                        work.sync_later(folder);
                    } else if viewed {
                        self.viewed.borrow_mut().remove(&work.account);
                    }
                    return Err(MailError::Network);
                }
                Err(e) => {
                    eprintln!("sincronizarea unui dosar: {e}");
                    if self.strike(folder, Job::Sync) < STRIKES {
                        work.retry.push(folder);
                    }
                }
                Ok(()) => {}
            }
            return Ok(true);
        }
        if work.away {
            // Cât dosarul e deschis: altfel ar trebui redeschis, iar INBOX ar aștepta mai mult.
            let due = self.store.borrow().next_move(work.account)?.is_some_and(|at| at <= now());
            if work.stayed < GLIMPSE_STAY && !due {
                if let Some(folder) = self.glimpses_here(session, work)? {
                    work.stayed += 1;
                    self.glimpse(session, work, folder).await?;
                    return Ok(true);
                }
                let here = session.folder().map(str::to_owned);
                let here = here.and_then(|name| self.store.borrow().find_folder(work.account, &name).transpose()).transpose()?;
                let limit = self.patience(work.account);
                if let Some(here) = here.filter(|f| work.ahead.waits_in(limit, |id| id == f.id)) {
                    work.stayed += 1;
                    self.bring(session, work, limit, Some(here.id)).await?;
                    return Ok(true);
                }
            }
            self.sync(session, work, work.inbox, false).await?;
            return Ok(true);
        }
        let Some(folder) = work.count.pop_front() else { return Ok(false) };
        let state = self.store.borrow().folder_state(folder)?;
        let failing = self.struck.borrow().get(&(folder, Job::Count)).is_some_and(|n| *n >= STRIKES);
        let Some(state) = state.filter(|_| !failing) else { return Ok(true) };
        match session.status(&state.name).await {
            Ok(Some((unread, total))) => {
                self.struck.borrow_mut().remove(&(folder, Job::Count));
                if self.store.borrow().set_status(folder, unread, total)? {
                    self.emit(Event::FoldersChanged);
                }
            }
            Err(MailError::Network) => {
                self.strike(folder, Job::Count);
                return Err(MailError::Network);
            }
            // Un dosar fără drepturi sau ocupat rămâne cu numerele vechi.
            Ok(None) | Err(_) => {}
        }
        Ok(true)
    }

    fn can_glimpse(&self, account: i64) -> bool {
        self.blind.borrow().get(&account).is_none_or(|n| *n < GLIMPSE_FAILURES)
    }

    /// Dosarul deschis acum, dacă are mesaje fără rândul de sub subiect.
    fn glimpses_here<S: Io>(&self, session: &Session<S>, work: &Work) -> Result<Option<i64>> {
        let folders: HashSet<i64> = work.glimpses.iter().map(|(folder, _)| *folder).collect();
        for id in folders {
            if self.store.borrow().folder_state(id)?.is_some_and(|f| session.is_in(&f.name)) {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Aduce rândul de sub subiect pentru câteva mesaje dintr-un dosar. Doar o conexiune căzută e
    /// o eroare; în rest, rândurile lipsesc și atât.
    async fn glimpse<S: Io>(&self, session: &mut Session<S>, work: &mut Work, id: i64) -> Result<()> {
        let mut picked = Vec::new();
        work.glimpses.retain(|(folder, message)| {
            let taken = *folder == id && picked.len() < GLIMPSE_BATCH;
            if taken {
                picked.push(*message);
            }
            !taken
        });
        let folder = self.store.borrow().folder_state(id)?;
        let opened = match &folder {
            Some(folder) => self.enter(session, work, folder).await,
            None => Err(MailError::Gone),
        };
        match opened {
            Ok(()) => {}
            Err(MailError::Network) => return Err(MailError::Network),
            Err(_) => {
                work.glimpses.retain(|(folder, _)| *folder != id);
                return Ok(());
            }
        }
        // Abia acum: dacă dosarul a fost renumerotat, mesajele de dinainte nu mai sunt.
        let missing = self.store.borrow().glimpses_missing(&picked)?;
        let here = missing.into_iter().filter(|(_, folder, ..)| *folder == id);
        let (mut now, mut later): (Vec<_>, Vec<_>) = here.partition(|(.., tried)| !tried);
        if now.is_empty() {
            // Cele care au mai eșuat se cer pe rând: unul stricat nu le ia cu el pe celelalte.
            now = later.drain(..later.len().min(1)).collect();
        }
        if now.is_empty() {
            return Ok(());
        }
        let ids: Vec<i64> = now.iter().map(|(id, ..)| *id).collect();
        let uids: Vec<u32> = now.iter().map(|(_, _, uid, _)| *uid).collect();
        self.store.borrow_mut().count_glimpse(&ids, 1)?;
        let (found, result) = session.glimpses(&uids).await;
        if !found.is_empty() {
            self.store.borrow_mut().set_glimpses(id, &found)?;
            if found.iter().any(|(_, line)| !line.is_empty()) {
                self.emit(Event::MessagesChanged);
            }
        }
        let busy = result.as_ref().is_err_and(|e| *e != MailError::Network && e.is_temporary());
        if busy {
            // Nu spune nimic despre mesaje și nici despre ce știe serverul.
        } else if found.is_empty() || result.is_err() {
            *self.blind.borrow_mut().entry(work.account).or_default() += 1;
        } else {
            self.blind.borrow_mut().remove(&work.account);
        }
        later.extend(now.into_iter().filter(|(_, _, uid, _)| !found.iter().any(|(got, _)| got == uid)));
        let again: Vec<i64> = later.into_iter().map(|(id, ..)| id).collect();
        match result {
            Err(MailError::Network) => return Err(MailError::Network),
            Err(_) if busy => {
                // Se reia după altă sincronizare.
                let asked: Vec<i64> = ids.into_iter().filter(|id| again.contains(id)).collect();
                self.store.borrow_mut().count_glimpse(&asked, -1)?;
                work.glimpses.clear();
            }
            _ => work.glimpses.extend(again.into_iter().map(|message| (id, message))),
        }
        if !self.can_glimpse(work.account) {
            work.glimpses.clear();
        }
        Ok(())
    }

    // --- de la cine vine un mesaj ---

    /// Un singur pas din aflarea felului mesajelor din Inbox, care e deschis. Doar o conexiune căzută
    /// e o eroare; în rest, rămâne ce se bănuiește după adrese.
    async fn sort<S: Io>(&self, session: &mut Session<S>, work: &mut Work) -> Result<()> {
        let more = async {
            Ok(self.sort_headers(session, work).await?
                || self.sort_by_gmail(session, work).await?
                || self.learn_contacts(session, work).await?)
        };
        let more: Result<bool> = more.await;
        work.sorting = more == Ok(true);
        match more {
            // Un server ocupat nu mai e întrebat nimic până la sincronizarea următoare.
            Err(e) if e != MailError::Network && e.is_temporary() => Ok(()),
            more => more.map(|_| ()),
        }
    }

    /// Antetele câtorva mesaje descărcate de o versiune mai veche. False: nu mai e nimic de cerut acum.
    async fn sort_headers<S: Io>(&self, session: &mut Session<S>, work: &mut Work) -> Result<bool> {
        if self.puzzled.borrow().get(&work.account).is_some_and(|n| *n >= SORT_FAILURES) {
            return Ok(false);
        }
        let newest = if self.thrifty.get() { SORT_THRIFTY } else { u32::MAX as usize };
        let mut batch = self.store.borrow().unsorted(work.inbox, newest, SORT_BATCH)?;
        // Cele care au mai eșuat se cer pe rând: unul stricat nu le ia cu el pe celelalte.
        let fresh = batch.iter().filter(|(.., tried)| !tried).count();
        batch.truncate(fresh.max(1));
        if batch.is_empty() {
            return Ok(false);
        }
        let ids: Vec<i64> = batch.iter().map(|(id, ..)| *id).collect();
        let uids: Vec<u32> = batch.iter().map(|(_, uid, _)| *uid).collect();
        // Înainte de cerere: un mesaj care face serverul să închidă conexiunea nu se cere la nesfârșit.
        self.store.borrow_mut().count_sorting(&ids, 1)?;
        let result = session.signals(&uids).await;
        if let Err(e) = &result
            && *e != MailError::Network
            && e.is_temporary()
        {
            // Nu spune nimic despre mesaje.
            self.store.borrow_mut().count_sorting(&ids, -1)?;
            return Err(e.clone());
        }
        let found = result.as_ref().map(|(found, _)| found.as_slice()).unwrap_or_default();
        if found.is_empty() {
            let failures = {
                let mut puzzled = self.puzzled.borrow_mut();
                let failures = puzzled.entry(work.account).or_default();
                *failures += 1;
                *failures
            };
            if failures == SORT_FAILURES {
                // Altfel fiecare pornire ar mai pierde câteva conexiuni, până s-ar termina mesajele.
                let mut store = self.store.borrow_mut();
                let rest: Vec<i64> = store.unsorted(work.inbox, u32::MAX as usize, u32::MAX as usize)?.iter().map(|(id, ..)| *id).collect();
                store.count_sorting(&rest, 1)?;
            }
        } else {
            self.puzzled.borrow_mut().remove(&work.account);
            if self.store.borrow_mut().set_signals(work.inbox, found)? {
                self.emit(Event::MessagesChanged);
            }
        }
        match result {
            Err(MailError::Network) => Err(MailError::Network),
            _ => Ok(true),
        }
    }

    /// Întreabă Gmail despre o singură categorie. False: nu e Gmail sau nu mai e nimic de întrebat.
    async fn sort_by_gmail<S: Io>(&self, session: &mut Session<S>, work: &mut Work) -> Result<bool> {
        let failed = self.uncategorized.borrow().get(&work.account).is_some_and(|n| *n >= STRIKES);
        if !session.is_gmail() || failed {
            return Ok(false);
        }
        if work.search.is_none() {
            let uids = self.store.borrow().uncategorized(work.inbox)?;
            let left = Category::ASKED.into_iter().rev().collect();
            work.search = Some(Search { uids, left }).filter(|s| !s.uids.is_empty());
        }
        let Some(mut search) = work.search.take() else { return Ok(false) };
        let (Some(first), Some(last)) = (search.uids.iter().min(), search.uids.iter().max()) else { return Ok(true) };
        let Some(category) = search.left.pop() else { return Ok(true) };
        let found = match session.categorized(*first, *last, category).await {
            Ok(found) => found,
            Err(e) => {
                if e == MailError::Network || !e.is_temporary() {
                    *self.uncategorized.borrow_mut().entry(work.account).or_default() += 1;
                }
                return if e.is_temporary() { Err(e) } else { Ok(false) };
            }
        };
        self.uncategorized.borrow_mut().remove(&work.account);
        let (own, rest): (Vec<u32>, Vec<u32>) = search.uids.into_iter().partition(|uid| found.contains(uid));
        let mut changed = self.store.borrow_mut().set_category(work.inbox, &own, category)?;
        if search.left.is_empty() {
            changed |= self.store.borrow_mut().set_category(work.inbox, &rest, Category::Primary)?;
        } else {
            work.search = Some(Search { uids: rest, left: search.left });
        }
        if changed {
            self.emit(Event::MessagesChanged);
        }
        Ok(true)
    }

    /// Cui i-a scris utilizatorul, din Trimise, dacă dosarul nu a fost deschis niciodată în aplicație.
    /// Se citesc doar destinatarii, o singură dată pentru fiecare cont.
    async fn learn_contacts<S: Io>(&self, session: &mut Session<S>, work: &mut Work) -> Result<bool> {
        if self.thrifty.get() || work.learned {
            return Ok(false);
        }
        let Some(sent) = self.store.borrow().unread_sent(work.account)? else { return Ok(false) };
        work.learned = true;
        self.store.borrow().count_sent(work.account, 1)?;
        work.away = true;
        let result = async {
            let mailbox = session.open(&sent.name).await?;
            session.recipients(mailbox.exists, DEPTH).await
        };
        match result.await {
            Ok(people) => {
                self.store.borrow().count_sent(work.account, i64::from(STRIKES))?;
                if self.store.borrow_mut().add_contacts(work.account, people.iter().map(String::as_str))? {
                    self.emit(Event::MessagesChanged);
                }
            }
            Err(MailError::Network) => return Err(MailError::Network),
            Err(e) => {
                eprintln!("destinatarii din Trimise: {e}");
                if e.is_temporary() {
                    self.store.borrow().count_sent(work.account, -1)?;
                }
            }
        }
        Ok(false)
    }

    // --- conținut adus din timp ---

    fn can_ahead(&self, account: i64) -> bool {
        self.deaf.borrow().get(&account).is_none_or(|(n, since)| *n < AHEAD_FAILURES || since.elapsed() > AHEAD_REST)
    }

    /// Cel mai puțin urgent lucru pe care merită să îl aducă acum contul.
    fn patience(&self, account: i64) -> Why {
        let spent = self.spent.borrow().get(&account).is_some_and(|n| *n > AHEAD_BUDGET);
        if self.thrifty.get() || spent { Why::First } else { Why::Planned }
    }

    fn wish(&self, work: &mut Work, messages: impl Iterator<Item = (i64, i64)>, why: Why, replace: bool) {
        if self.can_ahead(work.account) {
            let new = messages.map(|(folder, message)| Wish { why, folder, message });
            work.ahead.add(new, why, replace);
        }
    }

    /// Un singur pas, cel mai urgent dintre cele cel puțin cât `limit`. `here`: doar din dosarul
    /// acesta. False: nu e nimic de adus. Doar o conexiune căzută e o eroare.
    async fn bring<S: Io>(&self, session: &mut Session<S>, work: &mut Work, limit: Why, here: Option<i64>) -> Result<bool> {
        let next = {
            let tried = self.tried.borrow();
            work.ahead.next(limit, |id| tried.contains_key(&id), |folder| here.is_none_or(|h| h == folder))
        };
        match next {
            None => return Ok(false),
            Some(Next::Rest(half)) => self.go_on(session, work, half).await?,
            Some(Next::Batch(folder, wishes)) => self.fetch_starts(session, work, folder, wishes).await?,
        }
        Ok(true)
    }

    /// Începutul câtorva mesaje dintr-un dosar, într-o singură cerere. Cele scurte vin întregi.
    async fn fetch_starts<S: Io>(&self, session: &mut Session<S>, work: &mut Work, folder: i64, wishes: Vec<Wish>) -> Result<()> {
        let ids: Vec<i64> = wishes.iter().map(|w| w.message).collect();
        let missing = || -> Result<_> {
            let mut found = self.store.borrow().contents_missing(&ids)?;
            let tried = self.tried.borrow();
            found.retain(|w| w.folder == folder && tried.get(&w.id).is_none_or(|n| *n < STRIKES));
            Ok(found)
        };
        if missing()?.is_empty() {
            return Ok(());
        }
        let state = self.store.borrow().folder_state(folder)?;
        let opened = match &state {
            Some(state) => self.enter(session, work, state).await,
            None => Err(MailError::Gone),
        };
        match opened {
            Ok(()) => {}
            Err(MailError::Network) => return Err(MailError::Network),
            Err(_) => {
                work.ahead.forget(|w| w.folder == folder);
                return Ok(());
            }
        }
        // Încă o dată: dacă dosarul a fost renumerotat, mesajele de dinainte nu mai sunt.
        let missing = missing()?;
        if missing.is_empty() {
            return Ok(());
        }
        // Notate înainte: un mesaj care face serverul să închidă conexiunea nu o face la nesfârșit.
        missing.iter().for_each(|w| *self.tried.borrow_mut().entry(w.id).or_default() += 1);
        let uids: Vec<u32> = missing.iter().map(|w| w.uid).collect();
        let began = tokio::time::Instant::now();
        let (starts, result) = session.starts(&uids, work.ahead.pace.slice()).await;
        let bytes: usize = starts.iter().map(|s| s.raw.len()).sum();
        work.ahead.pace.learn(began.elapsed());
        *self.spent.borrow_mut().entry(work.account).or_default() += bytes;
        let some = !starts.is_empty();
        let (mut ready, mut lines) = (Vec::new(), false);
        for start in starts {
            let Some(wanted) = missing.iter().find(|w| w.uid == start.uid) else { continue };
            self.tried.borrow_mut().remove(&wanted.id);
            lines |= wanted.bare;
            if start.whole || imap::is_enough(&start.raw) {
                self.keep_ahead(wanted.id, &start.raw, start.whole)?;
                ready.push(wanted.id);
                continue;
            }
            if wanted.bare {
                // Rândul din listă se știe deja; un anunț are nevoie de el acum.
                let (content, _) = imap::content(&start.raw, Some(start.size));
                let line = crate::rich::glimpse(&content.text, content.html.as_deref());
                self.store.borrow_mut().set_glimpses(folder, &[(start.uid, line)])?;
            }
            let wish = wishes.iter().find(|w| w.message == wanted.id).copied();
            let wish = wish.unwrap_or(Wish { why: Why::Planned, folder, message: wanted.id });
            self.put_back(work, Half { wish, asked: false, uid: start.uid, raw: start.raw, size: start.size });
        }
        self.tell_ready(ready, lines);
        if result == Err(MailError::Network) {
            self.fail_ahead(work);
            return result;
        }
        let late = missing.iter().filter(|w| self.tried.borrow().contains_key(&w.id));
        let mut late: Vec<i64> = late.map(|w| w.id).collect();
        if result.as_ref().is_err_and(MailError::is_temporary) {
            // Nu spune nimic despre mesaje. Se reia după altă sincronizare.
            for id in &late {
                let mut tried = self.tried.borrow_mut();
                if let Some(n) = tried.get_mut(id) {
                    *n -= 1;
                }
                tried.retain(|_, n| *n > 0);
            }
            work.ahead.forget(|_| true);
            return Ok(());
        }
        // Cele șterse pe alt aparat, despre care serverul încă nu a spus nimic, nu sunt un eșec al lui.
        let silent: Vec<u32> = missing.iter().filter(|w| late.contains(&w.id)).map(|w| w.uid).collect();
        let mut left = false;
        if result.is_ok() && !silent.is_empty() {
            let there = match session.existing(&silent).await {
                Err(MailError::Network) => return Err(MailError::Network),
                there => there.unwrap_or_else(|_| silent.iter().copied().collect()),
            };
            let gone: Vec<i64> = missing.iter().filter(|w| silent.contains(&w.uid) && !there.contains(&w.uid)).map(|w| w.id).collect();
            left = !gone.is_empty();
            if left {
                late.retain(|id| !gone.contains(id));
                work.forget_checked(folder);
                work.sync_later(folder);
            }
        }
        if (some || (left && late.is_empty())) && result.is_ok() {
            self.deaf.borrow_mut().remove(&work.account);
        } else {
            self.fail_ahead(work);
        }
        // Cele nesosite se mai cer o dată, pe rând.
        for wish in wishes.into_iter().filter(|w| late.contains(&w.message)) {
            self.wish(work, std::iter::once((folder, wish.message)), wish.why, false);
        }
        Ok(())
    }

    fn fail_ahead(&self, work: &mut Work) {
        let mut deaf = self.deaf.borrow_mut();
        let (times, since) = deaf.entry(work.account).or_insert((0, Instant::now()));
        (*times, *since) = (times.saturating_add(1), Instant::now());
        if *times >= AHEAD_FAILURES {
            work.ahead.forget(|_| true);
        }
    }

    fn keep_ahead(&self, message: i64, raw: &[u8], whole: bool) -> Result<()> {
        let (content, images) = imap::content(raw, None);
        let mut store = self.store.borrow_mut();
        if whole { store.set_ahead(message, &content, &images)? } else { store.set_start(message, &content, &images)? }
        Ok(())
    }

    fn tell_ready(&self, ready: Vec<i64>, lines: bool) {
        if !ready.is_empty() {
            self.emit(Event::Contents(ready));
        }
        if lines {
            self.emit(Event::MessagesChanged);
        }
    }

    fn put_back(&self, work: &mut Work, half: Half) {
        if let Some(lost) = work.ahead.put_back(half).filter(|h| h.asked) {
            let reason = tr!("Restul mesajului se descarcă la următoarea deschidere.");
            self.emit(Event::Body(lost.wish.message, Err(MailError::Refused(reason.into()))));
        }
    }

    /// Încă o bucată dintr-un mesaj lung.
    async fn go_on<S: Io>(&self, session: &mut Session<S>, work: &mut Work, mut half: Half) -> Result<()> {
        let (message, uid) = (half.wish.message, half.uid);
        let most = if half.asked { imap::MAX_BODY as usize } else { MOST_AHEAD };
        let ask = work.ahead.pace.bytes().min(most.saturating_sub(half.raw.len())).max(1);
        let began = tokio::time::Instant::now();
        let result = match self.reach(session, work, message).await {
            Ok(now) if now == uid => session.more(uid, half.raw.len(), ask).await,
            Ok(_) => Err(MailError::Gone),
            Err(e) => Err(e),
        };
        let more = match result {
            Ok(more) => more,
            Err(e) => {
                self.recheck(work, message, Some(&e))?;
                if half.asked {
                    self.emit(Event::Body(message, Err(e.clone())));
                } else {
                    // Mesajul rămâne pentru clic.
                    self.tried.borrow_mut().insert(message, STRIKES);
                    self.fail_ahead(work);
                }
                return if e == MailError::Network { Err(e) } else { Ok(()) };
            }
        };
        work.ahead.pace.learn(began.elapsed());
        if !half.asked {
            *self.spent.borrow_mut().entry(work.account).or_default() += more.len();
        }
        let whole = more.len() < ask;
        half.raw.extend_from_slice(&more);
        let short = imap::is_short(half.raw.len(), half.size);
        if half.asked {
            if !whole && half.raw.len() < most {
                self.put_back(work, half);
                return Ok(());
            }
            self.keep_opened(message, &half.raw, (!whole || short).then_some(half.size))?;
            self.emit(Event::Body(message, Ok(())));
        } else if (whole && !short) || (!whole && imap::is_enough(&half.raw)) {
            self.keep_ahead(message, &half.raw, whole)?;
            self.tell_ready(vec![message], false);
        } else if whole || half.raw.len() >= most {
            self.tried.borrow_mut().insert(message, STRIKES);
        } else {
            self.put_back(work, half);
        }
        Ok(())
    }

    fn keep_opened(&self, message: i64, raw: &[u8], cut: Option<usize>) -> Result<()> {
        let (content, images) = imap::content(raw, cut);
        self.store.borrow_mut().set_content(message, &content, &images)?;
        Ok(())
    }

    /// Conținutul mesajelor abia sosite, până cere utilizatorul altceva sau până e `late`.
    async fn fetch_arrived<S: Io>(&self, session: &mut Session<S>, work: &mut Work, folder: i64, late: &Cell<bool>) -> Result<()> {
        while !late.get() && !work.is_asked() && self.bring(session, work, Why::First, Some(folder)).await? {}
        Ok(())
    }

    /// Sincronizează un dosar pe care îl privește cineva și îi spune cum a mers.
    async fn sync_shown<S: Io>(
        &self,
        session: &mut Session<S>,
        work: &mut Work,
        folder: i64,
        older: bool,
    ) -> Result<()> {
        work.sync.retain(|id| *id != folder);
        let result = self.sync(session, work, folder, older).await;
        let fatal = result.as_ref().is_err_and(|e| *e == MailError::Network || folder == work.inbox);
        self.emit(Event::FolderSynced { folder, result: result.clone() });
        if fatal { result } else { Ok(()) }
    }

    /// Compară numerotarea serverului cu cea știută. Dacă diferă, uid-urile vechi nu mai înseamnă
    /// nimic, deci nici mesajele și acțiunile legate de ele. Întoarce dacă dosarul e luat de la capăt.
    fn check(&self, id: i64, uid_validity: Option<u32>) -> Result<bool> {
        let mut store = self.store.borrow_mut();
        // Citit abia acum: cât s-a deschis dosarul, o căutare putea salva mesaje în el.
        let folder = store.folder_state(id)?.ok_or(MailError::NoFolder(Place::Folder(id)))?;
        if folder.uid_validity == uid_validity {
            return Ok(false);
        }
        let dropped = store.drop_actions(folder.id)?;
        store.reset_folder(folder.id, uid_validity)?;
        if folder.uid_validity.is_some() {
            self.emit(Event::MessagesChanged);
        }
        if dropped > 0 {
            let reason = tr!("Dosarul s-a schimbat pe server între timp. Încearcă din nou.");
            self.emit(Event::ActionFailed(MailError::Refused(reason.into())));
        }
        Ok(true)
    }

    /// Deschide dosarul, dacă nu e deja deschis, pentru o acțiune asupra unor mesaje știute.
    async fn enter<S: Io>(&self, session: &mut Session<S>, work: &mut Work, folder: &FolderState) -> Result<()> {
        if session.is_in(&folder.name) {
            return Ok(());
        }
        self.reopen(session, work, folder).await?;
        Ok(())
    }

    async fn reopen<S: Io>(&self, session: &mut Session<S>, work: &mut Work, folder: &FolderState) -> Result<Mailbox> {
        // Inclusiv pentru INBOX: ce s-a schimbat în el cât am lipsit încă nu s-a citit.
        work.away = true;
        let mailbox = session.open(&folder.name).await?;
        if self.check(folder.id, mailbox.uid_validity)? {
            work.forget_checked(folder.id);
            if folder.synced {
                work.sync_later(folder.id);
            }
        }
        Ok(mailbox)
    }

    /// Aduce un dosar la zi cu serverul: cele mai noi `DEPTH` mesaje și, din când în când, starea celor
    /// mai vechi care sunt aici. `older`: și încă `DEPTH` mesaje de sub ele.
    async fn sync<S: Io>(&self, session: &mut Session<S>, work: &mut Work, id: i64, older: bool) -> Result<()> {
        let folder = self.store.borrow().folder_state(id)?.ok_or(MailError::NoFolder(Place::Folder(id)))?;
        let is_inbox = id == work.inbox;
        work.away = true;
        let mut mailbox = session.open(&folder.name).await?;
        // Nu după câte mesaje avem local: un inbox golit de utilizator nu e o primă descărcare.
        let first_sync = self.check(id, mailbox.uid_validity)?;
        if first_sync {
            work.forget_checked(id);
        }
        // Întâi ce a cerut utilizatorul, apoi citim ce a ieșit.
        self.push(session, work, &folder).await?;
        if session.drain() {
            // Mutările au schimbat numărul de mesaje, iar unele servere refuză FETCH pe un dosar gol.
            let again = session.open(&folder.name).await?;
            if again.uid_validity != mailbox.uid_validity {
                return Err(MailError::Network);
            }
            mailbox = again;
        }

        let mut remote = session.recent_flags(mailbox.exists, DEPTH).await?;
        let mut complete = mailbox.exists <= DEPTH;
        let lines = remote.len() as u32;
        let local = self.store.borrow().flags(id)?;
        // Din când în când și cele care au ieșit din fereastră: și ele se șterg sau se citesc în
        // altă parte, iar după o pauză lungă între ele și fereastră rămâne un gol.
        let oldest = remote.iter().map(|(uid, _)| *uid).min().unwrap_or(0);
        let lowest = local.keys().copied().min().filter(|uid| !complete && *uid < oldest);
        let recent = work.checked.get(&id).is_some_and(|at| at.elapsed() < RECHECK);
        let mut below = false;
        if let Some(lowest) = lowest.filter(|_| !recent) {
            match session.older_flags(lowest, oldest - 1).await {
                Ok(older) => {
                    remote.extend(older);
                    (below, complete) = (true, true); // complet pentru tot ce avem local
                }
                Err(e) if e.is_temporary() => return Err(e),
                // Cele noi nu au de ce să aștepte după cele vechi.
                Err(e) => eprintln!("verificarea mesajelor vechi: {e}"),
            }
            work.checked.insert(id, Instant::now());
        }
        let speaks = mailbox.exists == 0 || !remote.is_empty();
        if !recent && self.check_strays(session, id, &remote, speaks).await? {
            work.checked.insert(id, Instant::now());
        }
        let mut diff = Diff::new(&local, &remote, complete);
        // Un gol mare se umple pe rând, ca celelalte cereri să nu aștepte după el.
        let mut gap = work.gaps.remove(&id).unwrap_or_default();
        if below {
            gap = diff.new.split_off(diff.new.len().min(DEPTH as usize));
        } else {
            gap.retain(|uid| !local.contains_key(uid) && !diff.new.contains(uid));
            diff.new.extend(gap.drain(..gap.len().min(DEPTH as usize)));
        }
        // Un răspuns mai scurt decât s-a anunțat nu dovedește o ștergere.
        let short = lines < mailbox.exists.min(DEPTH);
        if (short || below) && !diff.removed.is_empty() {
            let there = match session.existing(&diff.removed).await {
                Err(e) if e.is_temporary() => return Err(e),
                there => there.ok().filter(|there| lines > 0 || !there.is_empty()),
            };
            diff.removed.retain(|uid| there.as_ref().is_some_and(|there| !there.contains(uid)));
        }
        work.news |= !diff.changed.is_empty() || !diff.removed.is_empty();
        if !diff.changed.is_empty() || !diff.removed.is_empty() {
            self.store.borrow_mut().apply_changes(id, &diff.changed, &diff.removed)?;
            self.emit(Event::MessagesChanged);
        }
        // Câte mesaje de sub fereastră lipsesc de aici, deși sunt pe server. Cele știute sunt lipite de
        // fereastră, deci numărul spune și unde încep celelalte.
        let (beneath, lowest) = {
            let unreadable = self.unreadable.borrow();
            let gone: HashSet<u32> = diff.removed.iter().copied().collect();
            let mut held: HashSet<u32> = local.keys().copied().filter(|uid| !gone.contains(uid)).collect();
            held.extend(diff.new.iter().chain(&gap));
            held.extend(unreadable.iter().filter(|(at, _)| *at == id).map(|(_, uid)| uid));
            held.retain(|uid| *uid < oldest);
            (held.len() as u32, held.into_iter().min().unwrap_or(oldest))
        };
        let mut left = mailbox.exists.saturating_sub(DEPTH).saturating_sub(beneath);
        let deeper = older && left > 0;
        // Mai erau de adus, dar numărul spune că nu: dintre cele de aici s-au șters.
        let mut doubtful = folder.more && left == 0 && !below && mailbox.exists > DEPTH;
        if deeper {
            let first = left.saturating_sub(DEPTH - 1).max(1);
            // Cu unul în plus, care trebuie să fie primul de aici: altfel numărul e greșit și rămâne un gol.
            let mut found = session.flags_between(first, left + 1).await?;
            doubtful = !found.iter().any(|(uid, _)| *uid == lowest);
            found.retain(|(uid, _)| *uid != lowest);
            found.retain(|(uid, _)| !local.contains_key(uid) && !diff.new.contains(uid));
            found.sort_unstable_by_key(|(uid, _)| std::cmp::Reverse(*uid));
            // Golul știut nu era doar la capăt.
            doubtful |= found.len() < (left - first + 1) as usize;
            // Nu în `remote`: ce e între ele și ce e aici ar părea șters.
            diff.new.extend(found.into_iter().map(|(uid, _)| uid));
            left = first - 1;
        }
        let newest = local.keys().copied().max().unwrap_or(0);
        let lowest_here = local.keys().copied().min().unwrap_or(0);
        let total = diff.new.len();
        let (mut done, mut stored) = (0, 0);
        let mut arrived = Vec::new();
        // La o întrerupere, ce s-a salvat deja se anunță acum: data viitoare nu mai e nou.
        let mut result = Ok(());
        for batch in diff.new.chunks(BATCH) {
            let headers = match session.headers(batch).await {
                Ok((headers, refused)) => {
                    self.report_unreadable(id, &refused);
                    headers
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            self.store.borrow_mut().insert_headers(id, &headers)?;
            // O primă descărcare întreruptă nu e gata nici la a doua încercare.
            if is_inbox && !first_sync && folder.synced {
                // Ce a readus utilizatorul în Inbox rămâne acolo, iar ce e sub mesajele de aici e vechi:
                // abia acum a ajuns lista la el.
                let returned = self.returned.borrow();
                let new: Vec<u32> = headers
                    .iter()
                    .filter(|h| h.uid > lowest_here && !returned.contains(&h.thread.message_id))
                    .map(|h| h.uid)
                    .collect();
                self.store.borrow_mut().apply_rules(id, &new, work.folders.archive.is_some(), now())?;
            }
            self.emit(Event::MessagesChanged);
            done += batch.len();
            stored += headers.len();
            if first_sync {
                if is_inbox {
                    self.emit(Event::Progress { account: work.account, done, total });
                }
                continue;
            }
            if is_inbox {
                // Un mesaj vechi readus în inbox primește uid nou, dar nu e o noutate.
                let recent = self.started - ANNOUNCE;
                let returned = self.returned.borrow();
                let fresh = |h: &&Header| {
                    h.uid > newest
                        && !h.flags.seen
                        && h.date >= recent
                        && !returned.contains(&h.thread.message_id)
                };
                arrived.extend(headers.iter().filter(fresh).map(|h| h.uid));
            }
            result = self.push(session, work, &folder).await;
            if result.is_err() {
                break;
            }
        }
        if !arrived.is_empty() {
            let announce = || -> Result<()> {
                let messages = self.store.borrow().by_uid(id, &arrived)?;
                if !messages.is_empty() {
                    self.emit(Event::NewMail(messages));
                }
                Ok(())
            };
            let new = self.store.borrow().by_uid(id, &arrived)?;
            self.wish(work, new.iter().take(ANNOUNCED).map(|m| (id, m.id)), Why::First, false);
            self.wish(work, new.iter().skip(ANNOUNCED).map(|m| (id, m.id)), Why::Planned, false);
            if result.is_ok() {
                // Anunțul spune și cum începe mesajul, dar nu îl așteaptă oricât. Cererea începută se
                // termină și după aceea: întreruptă, ar strica conexiunea.
                let late = Cell::new(false);
                let mut fetch = std::pin::pin!(self.fetch_arrived(session, work, id, &late));
                match tokio::time::timeout(ANNOUNCE_WAIT, &mut fetch).await {
                    Ok(end) => {
                        result = end;
                        announce()?;
                    }
                    Err(_) => {
                        late.set(true);
                        announce()?;
                        result = fetch.await;
                    }
                }
            } else {
                announce()?;
            }
        }
        work.news |= stored > 0;
        if result.is_err() {
            work.forget_checked(id);
        }
        result?;

        // Mesajele descărcate de versiuni mai vechi nu au datele pentru răspuns.
        let old = self.store.borrow().without_ids(id)?;
        for batch in old.chunks(BATCH) {
            let (mut ids, refused) = session.threads(batch).await?;
            // Ce nu a venit nu se mai cere la fiecare pornire, dar un refuz nu spune că lipsește.
            let known = |u: &u32| refused.contains(u) || ids.iter().any(|(uid, ..)| uid == u);
            let missing: Vec<u32> = batch.iter().copied().filter(|u| !known(u)).collect();
            ids.extend(missing.into_iter().map(|uid| (uid, Thread::default())));
            self.store.borrow_mut().set_ids(id, &ids)?;
        }
        let more = left > 0;
        if deeper {
            // Doar la reușită, ca o reîncercare să nu numere de două ori.
            self.store.borrow().deepen(id, mailbox.exists - left)?;
        }
        if self.store.borrow().finish_sync(id, mailbox.exists, more, now())? {
            self.emit(Event::FoldersChanged);
        }
        if more {
            work.count_later(id); // doar STATUS știe câte necitite sunt printre cele vechi
        }
        if is_inbox {
            (work.away, work.stayed) = (false, 0);
            // Un dosar renumerotat între timp ar da alt înțeles răspunsurilor așteptate.
            (work.sorting, work.search) = (true, None);
        }
        if self.can_glimpse(work.account) {
            // La prima descărcare toate sunt noi, dar nu toate se văd.
            let after = if first_sync || !folder.synced { u32::MAX } else { newest };
            let missing = self.store.borrow().without_glimpse(id, after)?;
            work.glimpse_later(missing.into_iter().map(|message| (id, message)).collect(), false);
        }
        if is_inbox {
            let since = now() - AHEAD_AGE;
            for (newest, unread, why) in [(TOP, 0, Why::First), (NEWEST, UNREAD, Why::Planned)] {
                if !self.thrifty.get() {
                    let missing = self.store.borrow().without_content(id, newest, unread, since)?;
                    self.wish(work, missing.into_iter().map(|message| (id, message)), why, true);
                }
            }
        }
        if doubtful {
            work.checked.remove(&id); // se verifică tot
            work.sync_later(id);
        }
        if !gap.is_empty() {
            work.gaps.insert(id, gap);
            work.sync_later(id);
        }
        self.struck.borrow_mut().remove(&(id, Job::Sync));
        Ok(())
    }

    // --- acțiuni ---

    /// Acțiunile notate în celelalte dosare. Un dosar care nu răspunde nu le oprește pe ale altora.
    async fn push_others<S: Io>(&self, session: &mut Session<S>, work: &mut Work) -> Result<()> {
        let pending = self.store.borrow().pending_folders(work.account, now())?;
        let inbox = work.inbox;
        for id in pending.into_iter().filter(|id| *id != inbox) {
            let Some(folder) = self.store.borrow().folder_state(id)? else { continue };
            match self.enter(session, work, &folder).await {
                Ok(()) => self.push(session, work, &folder).await?,
                Err(MailError::Network) => return Err(MailError::Network),
                // Se reia la sincronizarea următoare. Preluate de acum, ca termenul lor trecut să nu
                // ne trezească iar și iar.
                Err(e) if e.is_busy() => {
                    let mut back = 0;
                    let places = self.store.borrow().move_targets(id)?;
                    for place in places {
                        let mut store = self.store.borrow_mut();
                        let claimed = store.claim_moves(id, place, now())?;
                        let uids: Vec<u32> = claimed.into_iter().map(|(uid, _)| uid).collect();
                        back += store.postpone(id, &uids, now())?.len();
                    }
                    if back > 0 {
                        self.emit(Event::MessagesChanged);
                        self.emit(Event::ActionFailed(e));
                    }
                }
                Err(e) => {
                    self.store.borrow().drop_actions(id)?;
                    self.emit(Event::MessagesChanged);
                    self.emit(Event::ActionFailed(e));
                }
            }
        }
        Ok(())
    }

    /// Duce pe server acțiunile notate în acest dosar, care trebuie să fie deschis.
    async fn push<S: Io>(&self, session: &mut Session<S>, work: &mut Work, folder: &FolderState) -> Result<()> {
        if !session.is_in(&folder.name) {
            // Aceleași uid-uri ar fi alte mesaje.
            return Err(MailError::Refused(tr!("Dosarul nu e deschis.").into()));
        }
        let id = folder.id;
        let mut changed = false;
        // Stările înaintea mutărilor, ca mesajul mutat să le păstreze.
        for (mark, flag) in [
            (Mark::Seen, "\\Seen"),
            (Mark::Flagged, "\\Flagged"),
            (Mark::Answered, "\\Answered"),
        ] {
            for on in [true, false] {
                let uids = self.store.borrow().wanted(id, mark, on)?;
                for part in uids.chunks(BATCH) {
                    let (mut refused, mut busy) = (None, false);
                    for set in imap::uid_sets(part) {
                        match session.store(&set, flag, on).await {
                            Ok(()) => {}
                            Err(e) if e.is_busy() => busy = true,
                            Err(MailError::Network) => return Err(MailError::Network),
                            Err(e) => refused = Some(e),
                        }
                    }
                    if busy && refused.is_none() {
                        continue; // se reia la sincronizarea următoare
                    }
                    let mut store = self.store.borrow_mut();
                    match refused {
                        None => {
                            store.confirm_mark(id, part, mark, on)?;
                            if session.is_gmail() {
                                store.share_mark(id, part, mark, on)?;
                            }
                            work.news = true;
                        }
                        Some(e) => {
                            store.reject_mark(id, part, mark, on)?;
                            self.emit(Event::ActionFailed(e));
                        }
                    }
                    changed = true;
                }
            }
        }
        let places = self.store.borrow().move_targets(id)?;
        for place in places {
            let target = match place {
                Place::Folder(id) => self.store.borrow().folder_state(id)?.map(|f| f.name),
                _ => work.folders.get(place).map(str::to_owned),
            };
            let claimed = self.store.borrow_mut().claim_moves(id, place, now())?;
            let (lost, claimed): (Vec<_>, Vec<_>) =
                claimed.into_iter().partition(|(_, copying)| *copying == Copying::UnknownTwice);
            if !lost.is_empty() {
                changed = true;
                let uids: Vec<u32> = lost.into_iter().map(|(uid, _)| uid).collect();
                self.store.borrow_mut().reject_move(id, &uids)?;
                let reason = tr!(
                    "Legătura s-a întrerupt de două ori în timpul mutării. Mesajul a rămas aici și \
                     poate are deja o copie în dosarul ales."
                );
                self.emit(Event::ActionFailed(MailError::Refused(reason.into())));
                self.touch(work, target.as_deref())?;
            }
            for part in claimed.chunks(BATCH) {
                changed = true;
                let uids: Vec<u32> = part.iter().map(|(uid, _)| *uid).collect();
                let result = match (place, &target) {
                    (Place::Delete, _) => self.erase(session, folder, &uids).await.map(|()| Moved::Away),
                    (_, None) => Err(MailError::NoFolder(place)),
                    (_, Some(target)) => self.move_out(session, work, folder, part, target).await,
                };
                match result {
                    Ok(moved) => {
                        self.settle(session.is_gmail(), work, id, &uids, moved, target.as_deref())?;
                    }
                    // Rămâne notată și se reia la sincronizarea următoare. Restul contului merge.
                    Err(e) if e.is_busy() => {
                        let back = self.store.borrow_mut().postpone(id, &uids, now())?;
                        if !back.is_empty() {
                            self.emit(Event::ActionFailed(e));
                            if place == Place::Delete || !session.can_move() {
                                // Mesajul se vede iar, deci nu poate rămâne marcat pentru ștergere.
                                unmark(session, &back).await?;
                            }
                            self.touch(work, target.as_deref())?;
                        }
                    }
                    Err(MailError::Network) => return Err(MailError::Network),
                    Err(e) => {
                        self.store.borrow_mut().reject_move(id, &uids)?;
                        self.emit(Event::ActionFailed(e));
                        // O parte dintre ele poate a plecat sau s-a copiat.
                        work.sync_later(id);
                        self.touch(work, target.as_deref())?;
                    }
                }
            }
        }
        if changed {
            self.emit(Event::MessagesChanged);
        }
        Ok(())
    }

    /// Notează local o mutare reușită și ce dosare mai trebuie privite după ea.
    fn settle(
        &self,
        gmail: bool,
        work: &mut Work,
        folder: i64,
        uids: &[u32],
        moved: Moved,
        target: Option<&str>,
    ) -> Result<()> {
        let mut store = self.store.borrow_mut();
        if target == Some(INBOX) {
            self.returned.borrow_mut().extend(store.message_ids(folder, uids)?);
        }
        if gmail && target.is_some_and(|t| work.folders.is_bin(t)) {
            store.forget_copies(folder, uids)?;
        }
        match moved {
            Moved::Away => store.confirm_move(folder, uids)?,
            Moved::Stayed => {
                store.end_snooze(folder, uids)?;
                store.reject_move(folder, uids)?;
            }
        }
        drop(store);
        work.news = true;
        self.touch(work, target)
    }

    async fn move_out<S: Io>(
        &self,
        session: &mut Session<S>,
        work: &Work,
        folder: &FolderState,
        messages: &[(u32, Copying)],
        target: &str,
    ) -> Result<Moved> {
        let all: Vec<u32> = messages.iter().map(|(uid, _)| *uid).collect();
        if target == folder.name {
            return Ok(Moved::Stayed);
        }
        // La Gmail „Toate mesajele” nu se golește: din el, o mutare doar pune eticheta. Pusă a
        // doua oară nu schimbă nimic, deci o întrerupere nu lasă copii.
        if session.is_gmail() && folder.role == Role::Archive && !work.folders.is_bin(target) {
            for set in imap::uid_sets(&all) {
                session.copy_to(&set, target).await?;
            }
            return Ok(Moved::Stayed);
        }
        if session.can_move() {
            for set in imap::uid_sets(&all) {
                session.move_to(&set, target).await?;
            }
            return Ok(Moved::Away);
        }
        if !session.can_copy_and_remove() {
            return Err(MailError::Server(tr!("serverul nu permite mutarea mesajelor").into()));
        }
        let fresh = messages.iter().filter(|(_, copying)| *copying != Copying::Done);
        let fresh: Vec<u32> = fresh.map(|(uid, _)| *uid).collect();
        // Bucăți care încap într-o singură comandă, ca fiecare copie făcută să fie și notată.
        for part in fresh.chunks(50) {
            self.store.borrow_mut().begin_copy(folder.id, part)?;
            for set in imap::uid_sets(part) {
                if let Err(e) = session.copy_to(&set, target).await {
                    if e != MailError::Network {
                        self.store.borrow_mut().cancel_copy(folder.id, part)?;
                    }
                    return Err(e);
                }
            }
            self.store.borrow_mut().confirm_copy(folder.id, part)?;
        }
        remove(session, &all).await?;
        Ok(Moved::Away)
    }

    /// Ștergerea definitivă. Se verifică încă o dată aici, unde nu mai e cale de întoarcere.
    async fn erase<S: Io>(&self, session: &mut Session<S>, folder: &FolderState, uids: &[u32]) -> Result<()> {
        let role = self.store.borrow().folder_state(folder.id)?.map(|f| f.role);
        if !matches!(role, Some(Role::Trash | Role::Junk)) || !session.is_in(&folder.name) {
            return Err(MailError::NoFolder(Place::Delete));
        }
        if !session.can_erase() {
            let reason = tr!("Serverul nu poate șterge definitiv doar mesajele alese.");
            return Err(MailError::Refused(reason.into()));
        }
        remove(session, uids).await
    }

    // --- conținut ---

    /// Deschide dosarul mesajului și îi întoarce uid-ul de acolo.
    async fn reach<S: Io>(&self, session: &mut Session<S>, work: &mut Work, message: i64) -> Result<u32> {
        let (_, folder, _) = self.store.borrow().locate(message)?.ok_or(MailError::Gone)?;
        let folder = self.store.borrow().folder_state(folder)?.ok_or(MailError::Gone)?;
        self.enter(session, work, &folder).await?;
        // Din nou: dacă dosarul a fost renumerotat, mesajul nu mai e.
        let place = self.store.borrow().locate(message)?;
        let (_, _, uid) = place.filter(|(_, id, _)| *id == folder.id).ok_or(MailError::Gone)?;
        Ok(uid)
    }

    /// Serverul spune că mesajul nu mai e. Hotărăște sincronizarea, după lista lui, nu răspunsul
    /// la o singură cerere.
    fn recheck(&self, work: &mut Work, message: i64, error: Option<&MailError>) -> Result<()> {
        if error != Some(&MailError::Gone) {
            return Ok(());
        }
        let place = self.store.borrow().locate(message)?;
        if let Some((_, folder, _)) = place {
            // Unul găsit prin căutare poate fi dintr-un dosar pe care nu l-a deschis nimeni.
            if self.store.borrow_mut().drop_stray(message)? {
                self.emit(Event::MessagesChanged);
            } else if self.store.borrow().folder_state(folder)?.is_some_and(|f| f.synced) {
                work.forget_checked(folder);
                work.sync_later(folder);
            }
        }
        Ok(())
    }

    /// Conținutul unui mesaj cerut de utilizator. False: textul se poate citi deja, iar restul vine în
    /// bucăți; răspunsul final îl dă atunci `go_on`.
    async fn fetch_body<S: Io>(&self, session: &mut Session<S>, work: &mut Work, id: i64) -> Result<bool> {
        let begun = work.ahead.take(id).or_else(|| work.for_ai.take_if(|h| h.wish.message == id));
        let held = self.store.borrow().held(id)?;
        if held == Held::Whole {
            // A venit din timp chiar când s-a cerut.
            self.store.borrow().mark_opened(id)?;
            return Ok(true);
        }
        let uid = self.reach(session, work, id).await?;
        let (_, folder, _) = self.store.borrow().locate(id)?.ok_or(MailError::Gone)?;
        let (mut raw, size) = match begun.filter(|h| h.uid == uid) {
            Some(half) => (half.raw, half.size),
            None => {
                let (mut starts, result) = session.starts(&[uid], FIRST_LOOK).await;
                result?;
                let Some(start) = starts.pop() else {
                    // Un răspuns ciudat; varianta aceasta știe mai multe feluri de a întreba.
                    let (content, images) = session.body(uid).await?;
                    self.store.borrow_mut().set_content(id, &content, &images)?;
                    return Ok(true);
                };
                if start.whole {
                    self.keep_opened(id, &start.raw, None)?;
                    return Ok(true);
                }
                (start.raw, start.size)
            }
        };
        let most = imap::MAX_BODY as usize;
        // Ce se vede deja nu grăbește pe nimeni; altfel se cere tot mai mult, până se poate citi.
        while held != Held::Start && !imap::is_enough(&raw) {
            // Pași mari: fiecare cerere în plus e încă un drum până la server.
            let ask = (3 * raw.len()).min(most.saturating_sub(raw.len())).max(1);
            let more = session.more(uid, raw.len(), ask).await?;
            let whole = more.len() < ask;
            raw.extend_from_slice(&more);
            if whole || raw.len() >= most {
                let short = imap::is_short(raw.len(), size);
                self.keep_opened(id, &raw, (!whole || short).then_some(size))?;
                return Ok(true);
            }
        }
        if held != Held::Start {
            let (content, images) = imap::content(&raw, Some(size));
            self.store.borrow_mut().set_start(id, &content, &images)?;
            self.emit(Event::Body(id, Ok(())));
        }
        self.put_back(work, Half { wish: Wish { why: Why::Near, folder, message: id }, asked: true, uid, raw, size });
        Ok(false)
    }

    /// O bucată din mesajul pe care îl vrea un program de AI. False: nu vrea nimic, sau e rândul INBOX-ului
    /// ori al unei mutări. Doar o conexiune căzută e o eroare.
    async fn load_for_ai<S: Io>(&self, session: &mut Session<S>, work: &mut Work) -> Result<bool> {
        let Some(message) = work.wanted_by_ai() else { return Ok(false) };
        let due = self.store.borrow().next_move(work.account)?.is_some_and(|at| at <= now());
        if due || work.stayed >= GLIMPSE_STAY {
            return Ok(false);
        }
        let result = self.piece_for_ai(session, work, message).await;
        self.recheck(work, message, result.as_ref().err())?;
        match result {
            Ok(false) => {}
            Ok(true) => work.answered_ai(message),
            Err(e) => {
                work.answered_ai(message);
                self.emit(Event::NotForAi(message, if e == MailError::Gone { AiAnswer::Gone } else { AiAnswer::Refused }));
                if e == MailError::Network {
                    return Err(e);
                }
            }
        }
        Ok(true)
    }

    /// True: textul se poate citi. Atașamentele mari rămân pentru când îl deschide utilizatorul.
    async fn piece_for_ai<S: Io>(&self, session: &mut Session<S>, work: &mut Work, message: i64) -> Result<bool> {
        let missing = self.store.borrow().contents_missing(&[message])?.pop();
        let Some(wanted) = missing else {
            // L-a deschis între timp utilizatorul, sau l-a mutat.
            return if self.store.borrow().locate(message)?.is_some() { Ok(true) } else { Err(MailError::Gone) };
        };
        let uid = self.reach(session, work, message).await?;
        work.stayed += usize::from(work.away);
        let begun = work.ahead.take(message).or_else(|| work.for_ai.take());
        let most = imap::MAX_BODY as usize;
        let began = tokio::time::Instant::now();
        let (half, ended) = match begun.filter(|h| h.wish.message == message && h.uid == uid) {
            Some(mut half) => {
                let ask = work.ahead.pace.bytes().min(most.saturating_sub(half.raw.len())).max(1);
                let more = session.more(uid, half.raw.len(), ask).await?;
                half.raw.extend_from_slice(&more);
                (half, more.len() < ask)
            }
            None => {
                let (mut starts, result) = session.starts(&[uid], work.ahead.pace.slice()).await;
                result?;
                let Some(start) = starts.pop() else {
                    let (content, images) = session.body(uid).await?;
                    self.store.borrow_mut().set_ahead(message, &content, &images)?;
                    self.tell_ready(vec![message], wanted.bare);
                    return Ok(true);
                };
                let wish = Wish { why: Why::Planned, folder: wanted.folder, message };
                (Half { wish, asked: false, uid, raw: start.raw, size: start.size }, start.whole)
            }
        };
        work.ahead.pace.learn(began.elapsed());
        if !ended && half.raw.len() < most && !imap::is_enough(&half.raw) {
            work.for_ai = Some(half);
            return Ok(false);
        }
        self.keep_ahead(message, &half.raw, ended && !imap::is_short(half.raw.len(), half.size))?;
        self.tell_ready(vec![message], wanted.bare);
        Ok(true)
    }

    async fn fetch_parts<S: Io>(
        &self,
        session: &mut Session<S>,
        work: &mut Work,
        message: i64,
        parts: Vec<usize>,
    ) -> Result<Vec<PathBuf>> {
        let uid = self.reach(session, work, message).await?;
        let raw = session.whole(uid).await?;
        let dir = self.cache.clone();
        let shown = self.store.borrow().content(message)?.map(|c| c.parts).unwrap_or_default();
        // Pe alt fir: decodarea și scrierea a zeci de MB ar opri celelalte conturi.
        let unpacked = tokio::task::spawn_blocking(move || unpack(&raw, &shown, &parts, &dir)).await;
        release_memory();
        let (content, images, files) = unpacked.map_err(|e| MailError::Refused(e.to_string()))??;
        // Fișierele sunt deja bune; lista completă de atașamente e doar un câștig în plus.
        if let Err(e) = self.store.borrow_mut().set_content(message, &content, &images) {
            eprintln!("salvarea conținutului: {e}");
        }
        Ok(files)
    }

    async fn fetch_source<S: Io>(&self, session: &mut Session<S>, work: &mut Work, message: i64) -> Result<Vec<PathBuf>> {
        let uid = self.reach(session, work, message).await?;
        let raw = session.whole(uid).await?;
        let dir = self.cache.clone();
        let saved = tokio::task::spawn_blocking(move || imap::save_source(&raw, &dir)).await;
        release_memory();
        let saved = saved.map_err(|e| MailError::Refused(e.to_string()))?;
        saved.map(|file| vec![file]).map_err(|e| {
            MailError::Refused(match e.kind() {
                std::io::ErrorKind::StorageFull => tr!("Nu mai e loc pe disc pentru mesaj.").into(),
                _ => trf!("Mesajul nu s-a putut salva: {error}", error = e),
            })
        })
    }

    // --- trimitere ---

    async fn send(&self, id: i64) -> std::result::Result<(), SendFailure> {
        let deliver = async |s: &NewAccount, usernames: &[String], proof: &Proof, mail: &Outgoing| {
            let port = s.smtp_port;
            smtp::send(&smtp::connector()?, &s.smtp_host, port, smtp::Security::for_port(port), usernames, proof, mail).await
        };
        self.send_by(id, deliver).await
    }

    async fn send_by(
        &self,
        id: i64,
        deliver: impl AsyncFn(&NewAccount, &[String], &Proof, &Outgoing) -> std::result::Result<(), SendError>,
    ) -> std::result::Result<(), SendFailure> {
        let stored = |e: rusqlite::Error| SendFailure::from(MailError::from(e).to_string());
        let draft = self.store.borrow().draft(id).map_err(stored)?;
        let draft = draft.ok_or_else(|| tr!("Ciorna nu mai există.").to_owned())?;
        let account = self.store.borrow().account(draft.account_id).map_err(stored)?;
        let settings = account.ok_or_else(|| tr!("Contul nu mai există.").to_owned())?.settings;
        let (_, mut proof) = self.proof(draft.account_id).await.map_err(|e| e.to_string())?;

        let (account_id, answers, was_unsure) = (draft.account_id, draft.answers, draft.unsure);
        let files = draft.files;
        // Pe alt fir: un disc de rețea care nu răspunde ar opri toate conturile.
        let attachments = tokio::task::spawn_blocking(move || read_files(&files))
            .await
            .map_err(|e| e.to_string())??;
        let outgoing = compose::build(compose::Draft {
            from: compose::Person { name: settings.full_name.clone(), email: settings.email.clone() },
            attachments,
            to: draft.to,
            cc: draft.cc,
            bcc: draft.bcc,
            subject: draft.subject,
            body: draft.body,
            in_reply_to: (!draft.in_reply_to.is_empty()).then_some(draft.in_reply_to),
            references: draft.references.split_whitespace().map(str::to_owned).collect(),
            message_id: draft.message_id,
            calendar: (!draft.calendar.is_empty()).then_some(draft.calendar),
        })
        .map_err(|e| match e {
            ComposeError::NoRecipients => tr!("Mesajul nu are niciun destinatar.").to_owned(),
            ComposeError::InvalidAddress(a) => trf!("Adresa „{address}” nu e corectă.", address = a),
        })?;

        // SMTP cere adresa completă, chiar unde IMAP a acceptat numele scurt (iCloud).
        let mut usernames = vec![settings.email.clone()];
        if settings.username != settings.email {
            usernames.push(settings.username.clone());
        }
        if !self.store.borrow().begin_send(id, &outgoing.message_id).map_err(stored)? {
            return Err(tr!("Mesajul tocmai se trimite.").to_owned().into());
        }
        let mut sent = deliver(&settings, &usernames, &proof, &outgoing).await;
        // Refuzat la intrare, mesajul sigur nu a plecat.
        if matches!(sent, Err(SendError::Auth(_)))
            && self.refuse_token(account_id, &proof)
            && let Ok((_, fresh)) = self.proof(account_id).await
        {
            proof = fresh;
            sent = deliver(&settings, &usernames, &proof, &outgoing).await;
        }
        if let Err(e) = sent {
            // Dacă prima încercare poate a plecat, un eșec acum nu schimbă asta.
            let unsure = was_unsure || e == SendError::Unconfirmed;
            self.store.borrow().fail_send(id, unsure).map_err(stored)?;
            return Err(SendFailure { text: describe(&e, &proof), unsure });
        }

        // De aici mesajul a plecat; nicio eroare nu îl mai poate întoarce în ciorne.
        if let Err(e) = self.store.borrow_mut().finish_send(id) {
            eprintln!("ștergerea ciornei trimise: {e}");
        }
        if let Some(message) = answers {
            if let Err(e) = self.store.borrow_mut().want(&[message], Mark::Answered, true) {
                eprintln!("marcarea răspunsului: {e}");
            }
            self.ask(account_id, Request::Push);
        }
        if settings.provider.keeps_sent() {
            self.ask(account_id, Request::SentElsewhere);
        } else {
            self.save_later(account_id, SentCopy::new(outgoing.raw, self.events.clone()));
        }
        Ok(())
    }
}

/// Scoate semnul pus de o ștergere dusă doar pe jumătate. Un refuz nu schimbă nimic.
async fn unmark<S: Io>(session: &mut Session<S>, uids: &[u32]) -> Result<()> {
    for set in imap::uid_sets(uids) {
        if session.store(&set, "\\Deleted", false).await == Err(MailError::Network) {
            return Err(MailError::Network);
        }
    }
    Ok(())
}

/// Scoate din dosarul deschis exact aceste mesaje, definitiv.
async fn remove<S: Io>(session: &mut Session<S>, uids: &[u32]) -> Result<()> {
    for set in imap::uid_sets(uids) {
        if let Err(e) = session.remove(&set).await {
            if e != MailError::Network && !e.is_busy() {
                // Mesajul revine în listă, deci nu poate rămâne marcat pentru ștergere.
                let _ = session.store(&set, "\\Deleted", false).await;
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Dă înapoi sistemului memoria unui mesaj mare; altfel glibc o păstrează pentru mai târziu.
fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: funcția glibc are această semnătură și se poate chema oricând, din orice fir.
        unsafe { malloc_trim(0) };
    }
}

/// Scrie atașamentele cerute și citește din același mesaj întreg conținutul complet.
/// `shown`: atașamentele știute până acum, cu numele de pe ecran.
fn unpack(raw: &[u8], shown: &[Part], parts: &[usize], dir: &Path) -> Result<(Content, imap::Images, Vec<PathBuf>)> {
    let (mut content, images) = imap::content(raw, None);
    imap::keep_names(&mut content.parts, shown);
    let files = imap::save_parts(raw, &content.parts, parts, dir).map_err(|e| {
        MailError::Refused(match e.kind() {
            std::io::ErrorKind::NotFound => tr!("Atașamentul nu mai există în mesaj.").into(),
            std::io::ErrorKind::StorageFull => tr!("Nu mai e loc pe disc pentru atașamente.").into(),
            _ => trf!("Atașamentele nu s-au putut salva: {error}", error = e),
        })
    })?;
    Ok((content, images, files))
}

fn read_files(files: &[PathBuf]) -> std::result::Result<Vec<Attachment>, String> {
    let mut total = 0;
    files
        .iter()
        .map(|path| {
            let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let size = std::fs::metadata(path).map(|m| m.len());
            total += size.map_err(|_| trf!("Fișierul „{name}” nu mai poate fi citit.", name = name))?;
            if total > MAX_ATTACHMENTS {
                return Err(tr!("Atașamentele depășesc 25 MB.").to_owned());
            }
            let data = std::fs::read(path).map_err(|_| trf!("Fișierul „{name}” nu poate fi citit.", name = name))?;
            Ok(Attachment { mime: String::new(), name, data })
        })
        .collect()
}

/// Un cont care intră prin browser, într-un program compilat fără identificatorul furnizorului.
fn browser_app(s: &NewAccount) -> Result<oauth::App> {
    let missing = || MailError::Refused(tr!("Această copie a aplicației nu se poate conecta prin browser.").to_owned());
    oauth::App::of(s.provider).ok_or_else(missing)
}

fn describe(e: &SendError, proof: &Proof) -> String {
    match e {
        // Codul 5.7.139 de la Microsoft 365.
        SendError::Auth(text) if text.contains("SmtpClientAuthentication") => {
            tr!("Organizația ta nu lasă aplicațiile să trimită din acest cont. Cere administratorului să pornească „Authenticated SMTP” pentru căsuța ta.").into()
        }
        SendError::Auth(text) if matches!(proof, Proof::Token(_)) => {
            trf!("Serverul nu acceptă contul pentru trimitere: {reply}", reply = text)
        }
        SendError::Auth(_) => tr!("Serverul nu acceptă parola contului pentru trimitere.").into(),
        SendError::Network => tr!("Serverul nu a răspuns. Textul e păstrat în Ciorne.").into(),
        SendError::Certificate => MailError::Certificate.to_string(),
        SendError::NoTls => tr!("Serverul nu oferă o conexiune sigură, deci nu am trimis nimic.").into(),
        SendError::Recipients(refused) => {
            let list: Vec<_> = refused.iter().map(|(address, _)| address.as_str()).collect();
            // traducere: una sau mai multe adrese, despărțite prin virgule
            trf!("Serverul nu acceptă adresa: {addresses}. Nu a primit nimeni mesajul.", addresses = list.join(", "))
        }
        SendError::TooLarge { limit: Some(bytes) } => {
            // Fișierele cresc cu peste o treime pe drum, iar utilizatorul le știe doar mărimea.
            let files = bytes / 1_000_000 * 73 / 100;
            trf!("Mesajul e prea mare. Atașamentele pot avea cel mult {size} MB la acest furnizor.", size = files)
        }
        SendError::TooLarge { limit: None } => tr!("Mesajul e prea mare pentru acest server.").into(),
        SendError::Server { text, .. } => trf!("Răspunsul serverului: {reply}", reply = text),
        SendError::Unconfirmed => text::unconfirmed().into(),
    }
}

enum End {
    Closed,
    Reconnect,
}

enum Pause {
    Closed,
    /// Cineva a cerut o încercare acum.
    Asked,
    Over,
}

/// Diferența dintre ce avem local și ultimele mesaje de pe server.
#[derive(Debug, PartialEq)]
struct Diff {
    /// Cele mai noi primele, ca să apară imediat în listă.
    new: Vec<u32>,
    changed: Vec<(u32, Flags)>,
    removed: Vec<u32>,
}

impl Diff {
    /// `complete`: `remote` conține tot dosarul, nu doar mesajele recente.
    fn new(local: &HashMap<u32, Flags>, remote: &[(u32, Flags)], complete: bool) -> Self {
        let mut new = Vec::new();
        let mut changed = Vec::new();
        for (uid, flags) in remote {
            match local.get(uid) {
                None => new.push(*uid),
                Some(old) if old != flags => changed.push((*uid, *flags)),
                Some(_) => {}
            }
        }
        new.sort_unstable_by(|a, b| b.cmp(a));

        // Mesajele mai vechi decât fereastra nu au fost verificate, deci rămân.
        let oldest = match remote.iter().map(|(uid, _)| *uid).min() {
            Some(uid) if !complete => uid,
            _ => 0,
        };
        let present: HashSet<u32> = remote.iter().map(|(uid, _)| *uid).collect();
        let mut removed: Vec<u32> = local
            .keys()
            .copied()
            .filter(|uid| *uid >= oldest && !present.contains(uid))
            .collect();
        removed.sort_unstable();
        Self { new, changed, removed }
    }
}

#[cfg(test)]
mod tests {
    mod for_ai;
    mod search;
    mod together;

    use super::*;
    use crate::model::{Filter, Kind, Role, Scope};
    use crate::provider::Provider;
    use crate::rules::{Action, Field, Rule};
    use crate::store::Listed;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    const SEEN: Flags = Flags { seen: true, flagged: false, answered: false };
    const NONE: Flags = Flags { seen: false, flagged: false, answered: false };

    #[test]
    fn files_keep_the_names_on_the_cards() {
        let raw = b"Subject: s\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: application/pdf\r\n\r\na\r\n--x\r\nContent-Type: image/png\r\nContent-Disposition: attachment; filename=\"munte.png\"\r\n\r\nb\r\n--x--\r\n";
        let dir = std::env::temp_dir().join(format!("rimimail-nume-{}", std::process::id()));
        let names = |shown: &[Part]| {
            let (content, _, files) = crate::i18n::testing::with("en", || unpack(raw, shown, &[], &dir)).unwrap();
            let names: Vec<_> = content.parts.into_iter().map(|p| p.name).collect();
            assert!(files.iter().zip(&names).all(|(file, name)| file.file_name().unwrap().to_str() == Some(name)));
            names
        };
        assert_eq!(names(&[]), ["attachment.pdf", "munte.png"]);
        // Descărcat când interfața era în română.
        let mut shown = imap::content(raw, None).0.parts;
        assert_eq!(names(&shown), ["atașament.pdf", "munte.png"]);
        // Numele adevărat, aflat abia din mesajul întreg, înlocuiește unul dat de noi.
        shown[1].name = "imagine.png".into();
        assert_eq!(names(&shown), ["atașament.pdf", "munte.png"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn diff_finds_new_changed_and_removed() {
        let local = HashMap::from([(1, NONE), (5, NONE), (6, NONE), (7, NONE)]);
        let d = Diff::new(&local, &[(5, NONE), (7, SEEN), (8, NONE), (9, NONE)], false);
        assert_eq!(d.new, [9, 8]);
        assert_eq!(d.changed, [(7, SEEN)]);
        assert_eq!(d.removed, [6]); // 1 e în afara ferestrei
        assert_eq!(Diff::new(&local, &[(7, NONE)], true).removed, [1, 5, 6]);
        assert_eq!(Diff::new(&local, &[], true).removed, [1, 5, 6, 7]);
    }

    fn mail(from: &str, subject: &str, body: &str) -> String {
        format!(
            "From: {from}\r\nTo: Eu <ana@example.com>, b@example.com\r\nCc: c@example.com\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\nReferences: <1@x>\r\n <2@x>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
        )
    }

    #[derive(Clone)]
    struct Mail {
        uid: u32,
        flags: HashSet<String>,
        raw: String,
    }

    /// Serverul fals: dosare, comenzile primite și defectele cerute de test.
    #[derive(Default)]
    struct Fake {
        folders: std::collections::BTreeMap<String, Vec<Mail>>,
        /// Atributele din LIST, unde nu ajung cele obișnuite.
        attributes: HashMap<String, &'static str>,
        log: Vec<String>,
        /// Comenzile despre mesaje, cu dosarul în care au ajuns.
        acted: Vec<(String, String)>,
        /// Ce nu avea voie să se întâmple.
        wrong: Vec<String>,
        /// UIDVALIDITY pentru INBOX; celelalte dosare au fiecare alta.
        validity: u32,
        validities: HashMap<String, u32>,
        next_uid: u32,
        /// Comanda care începe așa primește NO cu acest text.
        refuse: Option<(&'static str, &'static str)>,
        /// Conexiunea se închide înainte (false) sau după (true) ce comanda are efect.
        cut: Option<(&'static str, bool)>,
        /// Defectul de la a câta comandă despre dosare și mesaje de acum încolo.
        fault: Option<(usize, Fault)>,
        without_move: bool,
        without_uidplus: bool,
        gmail: bool,
        /// Anul în care au sosit mesajele.
        year: u32,
        /// Un uid mai mare înseamnă un mesaj mai nou și peste 60 de mesaje.
        in_order: bool,
        /// După DONE nu mai răspunde, ca o conexiune moartă.
        dead: bool,
        /// Mesajele pe care serverul nu le poate citi: orice cerere cu ele primește NO la final.
        damaged: Vec<u32>,
        /// Mesajele uitate din răspunsul la FETCH, deși EXISTS le numără.
        skipped: Vec<u32>,
        /// Spune OK, dar nu trimite nimic despre mesaje.
        silent: bool,
        /// Atâtea copieri de acum încolo se fac, dar conexiunea cade înainte de răspuns.
        lost_copies: usize,
        /// Ce trimite serverul la fiecare IDLE, imediat și apoi la fiecare 40 ms.
        chatter: Option<&'static str>,
        /// Răspunsul la BODY[], fără uid și mărime. „HEAD”: doar antetul.
        body: Option<&'static str>,
        /// Textul cerut separat, cu BODY[TEXT], vine.
        text_apart: bool,
        /// După o autentificare refuzată închide conexiunea.
        strict: bool,
        /// Octeți citiți pe secundă la APPEND.
        slow_append: Option<usize>,
        /// Jetonul primit la XOAUTH2.
        token: Option<&'static str>,
        /// Încheie sesiunea după atâta timp de IDLE.
        bye_after: Option<Duration>,
        /// Închide conexiunea când i se cere începutul textului acestor mesaje.
        deadly: Vec<u32>,
        /// Ce se întâmplă chiar când sosește o cerere pentru rândul de sub subiect.
        at_glimpse: Option<Box<dyn FnOnce()>>,
        /// La fel, la prima cerere de conținut adus din timp.
        at_ahead: Option<Box<dyn FnOnce()>>,
        /// Închide conexiunea când i se cere conținutul acestor mesaje.
        fatal: Vec<u32>,
        /// La fel pentru antetele după care se grupează Inboxul, și ce se întâmplă la prima cerere.
        sinister: Vec<u32>,
        at_sorting: Option<Box<dyn FnOnce()>>,
        /// Categoriile Gmail și mesajele din ele.
        categories: HashMap<&'static str, Vec<u32>>,
        /// Cât durează drumul unui răspuns și câți octeți încap pe secundă.
        latency: Duration,
        speed: Option<usize>,
        /// Octeții de conținut trimiși din timp.
        sent: usize,
        /// Refuză căutările cu alte litere decât cele simple.
        ascii_only: bool,
        /// Câte mesaje cercetează cel mult o comandă, de la cele mai noi în jos.
        message_limit: Option<usize>,
        /// Cât durează o căutare cerută de utilizator.
        slow_search: Duration,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Fault {
        CutBefore,
        CutAfter,
        Refused,
        Busy,
    }

    type Shared = Rc<RefCell<Fake>>;

    impl Fake {
        fn new() -> Shared {
            let mut fake = Fake { validity: 7, next_uid: 100, year: 2099, ..Default::default() };
            for name in ["INBOX", "Archive", "Trash", "Junk", "Sent"] {
                fake.folders.insert(name.into(), Vec::new());
            }
            Rc::new(RefCell::new(fake))
        }

        fn add(&mut self, uid: u32, flags: &[&str], raw: String) {
            let flags = flags.iter().map(|f| (*f).to_owned()).collect();
            self.inbox().push(Mail { uid, flags, raw });
        }

        fn inbox(&mut self) -> &mut Vec<Mail> {
            self.folders.get_mut("INBOX").unwrap()
        }

        fn uids(&self, folder: &str) -> Vec<u32> {
            self.folders[folder].iter().map(|m| m.uid).collect()
        }

        fn put(&mut self, folder: &str, uid: u32, flags: &[&str], raw: String) {
            let flags = flags.iter().map(|f| (*f).to_owned()).collect();
            self.folders.entry(folder.into()).or_default().push(Mail { uid, flags, raw });
        }

        fn attribute(&self, folder: &str) -> &'static str {
            let usual = match folder {
                "Trash" => "\\Trash",
                "Junk" => "\\Junk",
                "Sent" => "\\Sent",
                _ => "",
            };
            self.attributes.get(folder).copied().unwrap_or(usual)
        }

        fn validity_of(&self, folder: &str) -> u32 {
            let usual = if folder == "INBOX" { self.validity } else { 1000 + folder.len() as u32 };
            self.validities.get(folder).copied().unwrap_or(usual)
        }

        /// În câte locuri de pe server se află un mesaj.
        fn places(&self, subject: &str) -> Vec<String> {
            let wanted = format!("Subject: {subject}\r\n");
            let found = self.folders.iter().flat_map(|(name, mails)| {
                mails.iter().filter(|m| m.raw.contains(&wanted)).map(move |_| name.clone())
            });
            found.collect()
        }

        fn is_bin(&self, folder: &str) -> bool {
            matches!(self.attribute(folder), "\\Trash" | "\\Junk")
        }

        /// Mută sau copiază cum o face un server obișnuit, respectiv Gmail, unde dosarele sunt
        /// etichete ale aceluiași mesaj.
        fn transfer(&mut self, from: &str, uids: &[u32], to: &str, keep: bool) {
            let all = self.gmail && self.attribute(from) == "\\All";
            let picked: Vec<Mail> = self.folders[from].iter().filter(|m| uids.contains(&m.uid)).cloned().collect();
            for mut mail in picked {
                if self.gmail && self.is_bin(to) {
                    self.folders.values_mut().for_each(|f| f.retain(|m| m.raw != mail.raw));
                } else if !keep {
                    if all {
                        self.wrong.push(format!("mutare din „Toate mesajele” în {to}"));
                    }
                    self.folders.get_mut(from).unwrap().retain(|m| m.uid != mail.uid);
                }
                if self.gmail && self.folders[to].iter().any(|m| m.raw == mail.raw) {
                    continue;
                }
                mail.uid = self.next_uid;
                self.next_uid += 1;
                self.folders.get_mut(to).unwrap().push(mail);
            }
        }

        /// Uid-urile din fiecare cerere pentru rândul de sub subiect, inclusiv cele fără răspuns.
        fn glimpses(&self) -> Vec<Vec<u32>> {
            let asked = self.log.iter().filter(|c| is_glimpse(c));
            asked.map(|c| uids_of(c.split(' ').nth(2).unwrap())).collect()
        }

        /// Cel mai mic uid la care ajunge o comandă despre acestea și răspunsul ei.
        fn limited(&self, mut uids: Vec<u32>) -> (u32, &'static str) {
            uids.sort_unstable_by(|a, b| b.cmp(a));
            match self.message_limit.filter(|most| uids.len() > *most) {
                Some(most) => (uids[most - 1], format!("OK [MESSAGELIMIT {most} {}] parțial", uids[most - 1]).leak()),
                None => (0, "OK gata"),
            }
        }

        fn count(&self, prefix: &str) -> usize {
            self.log.iter().filter(|c| c.starts_with(prefix)).count()
        }

        fn apply(&mut self, selected: &mut Option<String>, command: &str) -> (Vec<String>, &'static str) {
            let mut out = Vec::new();
            let words: Vec<&str> = command.split(' ').collect();
            let quoted = |n: usize| command.split('"').nth(n).unwrap_or_default().to_owned();
            let chosen = |set: &str, uid: u32| {
                set.split(',').any(|part| {
                    let (a, b) = part.split_once(':').unwrap_or((part, part));
                    (a.parse().unwrap()..=b.parse().unwrap()).contains(&uid)
                })
            };
            let here = selected.clone().unwrap_or_default();
            if matches!(words[0], "FETCH" | "UID") {
                if here.is_empty() {
                    self.wrong.push(format!("fără dosar deschis: {command}"));
                    return (out, "BAD niciun dosar deschis");
                }
                self.acted.push((here.clone(), command.to_owned()));
            }
            match words[0] {
                "CAPABILITY" => {
                    let moves = if self.without_move { "" } else { " MOVE" };
                    let plus = if self.without_uidplus { "" } else { " UIDPLUS" };
                    let gmail = if self.gmail { " X-GM-EXT-1" } else { "" };
                    out.push(format!("* CAPABILITY IMAP4rev1 IDLE{plus}{moves}{gmail}"));
                }
                "LIST" => {
                    out.push("* LIST (\\Noselect \\HasChildren) \"/\" \"[Gmail]\"".into());
                    for name in self.folders.keys() {
                        out.push(format!("* LIST (\\HasNoChildren {}) \"/\" \"{name}\"", self.attribute(name)).replace(" )", ")"));
                    }
                }
                "STATUS" => {
                    let name = quoted(1);
                    if selected.as_ref() == Some(&name) || name == "INBOX" {
                        self.wrong.push(format!("STATUS pe dosarul deschis: {name}"));
                    }
                    let mails = &self.folders[&name];
                    let unseen = mails.iter().filter(|m| !m.flags.contains("\\Seen")).count();
                    out.push(format!("* STATUS \"{name}\" (MESSAGES {} UNSEEN {unseen})", mails.len()));
                }
                "SELECT" => {
                    let name = quoted(1);
                    let Some(mails) = self.folders.get(&name) else {
                        *selected = None;
                        return (out, "NO [NONEXISTENT] nu există");
                    };
                    out.push(format!("* {} EXISTS", mails.len()));
                    out.push(format!("* OK [UIDVALIDITY {}] ok", self.validity_of(&name)));
                    *selected = Some(name);
                }
                // Dovecot refuză orice interval într-un dosar gol.
                "FETCH" if self.folders[&here].is_empty() => return (out, "BAD Invalid messageset"),
                "FETCH" => {
                    let (first, last) = words[1].split_once(':').unwrap();
                    let (first, last): (usize, usize) = (first.parse().unwrap(), last.parse().unwrap_or(usize::MAX));
                    if command.contains("HEADER.FIELDS (TO CC)") {
                        for (i, m) in self.folders[&here].iter().enumerate().skip(first - 1) {
                            let head = fields(&m.raw, "TO CC");
                            out.push(format!("* {} FETCH (UID {} BODY[HEADER.FIELDS (TO CC)] {{{}}}\r\n{head})", i + 1, m.uid, head.len()));
                        }
                        return (out, "OK gata");
                    }
                    let mails = self.folders[&here].iter().enumerate().take(last).skip(first - 1);
                    for (i, m) in mails.filter(|(_, m)| !self.silent && !self.skipped.contains(&m.uid)) {
                        let flags: Vec<_> = m.flags.iter().cloned().collect();
                        out.push(format!("* {} FETCH (UID {} FLAGS ({}))", i + 1, m.uid, flags.join(" ")));
                    }
                }
                "CREATE" => {
                    let name = quoted(1);
                    if self.folders.contains_key(&name) {
                        return (out, "NO [ALREADYEXISTS] există");
                    }
                    self.folders.insert(name, Vec::new());
                }
                "SUBSCRIBE" => {}
                "UID" => {
                    let set = words[2];
                    match words[1] {
                        "FETCH" => {
                            let mut status = "OK gata";
                            let mut low = 0;
                            if command.ends_with("(UID FLAGS)") || command.ends_with("(UID)") {
                                let asked = self.uids(&here).into_iter().filter(|uid| chosen(set, *uid)).collect();
                                (low, status) = self.limited(asked);
                            }
                            if command.contains("BODY[") || command.contains("RFC822.TEXT") {
                                self.wrong.push(format!("marchează citit: {command}"));
                            }
                            for (i, m) in self.folders[&here].iter().enumerate() {
                                if self.silent || !chosen(set, m.uid) || m.uid < low || (self.damaged.contains(&m.uid) && command.contains("HEADER")) {
                                    continue;
                                }
                                let n = i + 1;
                                let flags: Vec<_> = m.flags.iter().cloned().collect();
                                let split = m.raw.find("\r\n\r\n").unwrap() + 4;
                                let whole = command.contains("BODY.PEEK[]<");
                                if is_glimpse(command) && self.body.is_none() {
                                    let part = |text: &str| format!("{{{}}}\r\n{text}", text.len());
                                    let head: String = m.raw[..split].split_inclusive("\r\n")
                                        .filter(|l| l.to_lowercase().starts_with("content-") || l.starts_with(' ') || *l == "\r\n").collect();
                                    let text = &m.raw[split..];
                                    let text = &text[..text.floor_char_boundary(4096)];
                                    out.push(format!("* {n} FETCH (UID {} BODY[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] {} BODY[TEXT]<0> {})", m.uid, part(&head), part(text)));
                                    continue;
                                }
                                if command.contains("[HEADER]") {
                                    out.push(format!("* {n} FETCH (UID {} BODY[HEADER]<0> {{{split}}}\r\n{})", m.uid, &m.raw[..split]));
                                    continue;
                                }
                                if let Some(body) = self.body.filter(|_| whole || command.contains("[TEXT]")) {
                                    let literal = |t: &str| format!("{{{}}}\r\n{t}", t.len());
                                    let body = match body {
                                        _ if !whole && self.text_apart => format!("BODY[TEXT]<0> {}", literal(&m.raw[split..])),
                                        _ if !whole => "BODY[TEXT]<0> \"\"".to_owned(),
                                        "HEAD" => format!("BODY[]<0> {}", literal(&m.raw[..split])),
                                        "CUT" => format!("BODY[]<0> {}", literal(&m.raw[..split + 1000])),
                                        body => body.to_owned(),
                                    };
                                    out.push(format!("* {n} FETCH (UID {} RFC822.SIZE {} {body})", m.uid, m.raw.len()));
                                    continue;
                                }
                                let part = if command.contains("HEADER.FIELDS") {
                                    let wanted = command.split("HEADER.FIELDS (").nth(1).unwrap();
                                    let wanted = wanted.split(')').next().unwrap();
                                    let head = fields(&m.raw, wanted);
                                    format!("INTERNALDATE \"14-Mar-{} {:02}:{:02}:00 +0200\" BODY[HEADER.FIELDS ({wanted})] {{{}}}\r\n{head}", self.year, if self.in_order { m.uid / 60 % 24 } else { 10 }, m.uid % 60, head.len())
                                } else if let Some(range) = command.split("BODY.PEEK[]<").nth(1) {
                                    let (at, size) = range.split('>').next().unwrap().split_once('.').unwrap();
                                    let at: usize = at.parse().unwrap();
                                    let end = m.raw.len().min(at + size.parse::<usize>().unwrap());
                                    let data = m.raw.get(at..end).unwrap_or_default();
                                    format!("RFC822.SIZE {} BODY[]<{at}> {{{}}}\r\n{data}", m.raw.len(), data.len())
                                } else {
                                    format!("RFC822.SIZE {}", m.raw.len())
                                };
                                out.push(format!("* {n} FETCH (UID {} FLAGS ({}) {part})", m.uid, flags.join(" ")));
                            }
                            let bad = |uid: &u32| chosen(set, *uid) && self.uids(&here).contains(uid);
                            if command.contains("HEADER") && self.damaged.iter().any(bad) {
                                return (out, "NO Some messages could not be FETCHed (Failure)");
                            }
                            return (out, status);
                        }
                        "STORE" => {
                            let on = words[3].starts_with('+');
                            let flag = words[4].trim_matches(['(', ')']).to_owned();
                            if self.gmail && on && flag == "\\Deleted" && !self.is_bin(&here) {
                                self.wrong.push(format!("\\Deleted la Gmail în {here}"));
                            }
                            let mails = self.folders.get_mut(&here).unwrap();
                            for m in mails.iter_mut().filter(|m| chosen(set, m.uid)) {
                                if on { m.flags.insert(flag.clone()); } else { m.flags.remove(&flag); }
                            }
                        }
                        "MOVE" | "COPY" => {
                            let uids: Vec<u32> = self.uids(&here).into_iter().filter(|u| chosen(set, *u)).collect();
                            if !self.folders.contains_key(&quoted(1)) {
                                return (out, "NO [TRYCREATE] nu există");
                            }
                            self.transfer(&here, &uids, &quoted(1), words[1] == "COPY");
                            if words[1] == "MOVE" && !uids.is_empty() {
                                out.push("* 1 EXPUNGE".into());
                            }
                        }
                        "SEARCH" if !self.gmail && command.contains("X-GM-RAW") => return (out, "BAD Unknown argument X-GM-RAW"),
                        "SEARCH" if !command.contains("category:") => {
                            let wanted = search::tokens(command);
                            let date = (self.year, 3, 14);
                            let within: Vec<u32> = match wanted.iter().position(|t| t == "UID").filter(|at| wanted[at + 1].contains(':')) {
                                Some(at) => self.uids(&here).into_iter().filter(|uid| chosen(&wanted[at + 1], *uid)).collect(),
                                None => self.uids(&here),
                            };
                            let (low, status) = self.limited(within);
                            let found = self.folders[&here].iter().filter(|m| m.uid >= low && search::matches(&wanted, m, date));
                            out.push(format!("* SEARCH{}", found.map(|m| format!(" {}", m.uid)).collect::<String>()));
                            return (out, status);
                        }
                        "SEARCH" => {
                            let asked: Vec<&str> = quoted(1).split(" OR ").map(|c| c.strip_prefix("category:").expect("categorie")).filter_map(|c| self.categories.get_key_value(c)).map(|(c, _)| *c).collect();
                            assert_eq!((words[2], words[4]), ("UID", "X-GM-RAW"));
                            let found = asked.iter().flat_map(|c| &self.categories[c]).filter(|uid| chosen(words[3], **uid));
                            out.push(format!("* SEARCH{}", found.map(|uid| format!(" {uid}")).collect::<String>()));
                        }
                        "EXPUNGE" => self
                            .folders
                            .get_mut(&here)
                            .unwrap()
                            .retain(|m| !(chosen(set, m.uid) && m.flags.contains("\\Deleted"))),
                        other => panic!("UID {other}"),
                    }
                }
                other => panic!("comandă neașteptată: {other}"),
            }
            (out, "OK gata")
        }
    }

    /// Doar câmpurile cerute din antet, cu tot cu rândurile lor de continuare.
    fn fields(raw: &str, wanted: &str) -> String {
        let mut inside = false;
        let head = raw[..raw.find("\r\n\r\n").unwrap() + 2].split_inclusive("\r\n").filter(|line| {
            if !line.starts_with([' ', '\t']) {
                let name = line.split(':').next().unwrap_or_default();
                inside = wanted.split_whitespace().any(|w| w.eq_ignore_ascii_case(name));
            }
            inside
        });
        head.collect::<String>() + "\r\n"
    }

    /// Antetele după care se grupează mesajele mai vechi.
    fn is_sorting(command: &str) -> bool {
        command.contains("(UID BODY.PEEK[HEADER.FIELDS (FROM CONTENT-TYPE")
    }

    fn is_glimpse(command: &str) -> bool {
        command.contains("BODY.PEEK[TEXT]<0.4096>")
    }

    /// Începutul unor mesaje, cerut din timp.
    fn is_ahead(command: &str) -> bool {
        command.contains("RFC822.SIZE BODY.PEEK[]<0.") && !is_click(command) && !command.contains(&format!("<0.{}>", imap::MAX_BODY))
    }

    fn is_click(command: &str) -> bool {
        command.contains(&format!("RFC822.SIZE BODY.PEEK[]<0.{FIRST_LOOK}>"))
    }

    /// Încă o bucată dintr-un mesaj lung.
    fn is_rest(command: &str) -> bool {
        command.contains("(UID BODY.PEEK[]<") && !command.contains("PEEK[]<0.")
    }

    fn uids_of(set: &str) -> Vec<u32> {
        let ends = |part: &str| part.split_once(':').map_or((part.to_owned(), part.to_owned()), |(a, b)| (a.into(), b.into()));
        set.split(',').map(ends).flat_map(|(a, b)| a.parse::<u32>().unwrap()..=b.parse().unwrap()).collect()
    }

    async fn server(io: DuplexStream, fake: Shared) {
        let mut io = BufReader::new(io);
        io.write_all(b"* OK salut\r\n").await.unwrap();
        let mut line = String::new();
        let mut selected = None;
        let mut known = 0;
        loop {
            line.clear();
            if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let mut line = line.trim_end().to_owned();
            let refused = fake.borrow().ascii_only && line.contains("CHARSET");
            while !line.contains(" APPEND ") && !refused && let Some(size) = search::literal(&line) {
                io.write_all(b"+ mai departe\r\n").await.unwrap();
                let mut text = vec![0; size];
                tokio::io::AsyncReadExt::read_exact(&mut io, &mut text).await.unwrap();
                let mut rest = String::new();
                io.read_line(&mut rest).await.unwrap();
                line += &format!("\r\n{}{}", String::from_utf8(text).unwrap(), rest.trim_end_matches("\r\n"));
            }
            let (tag, command) = line.split_once(' ').unwrap();
            fake.borrow_mut().log.push(command.to_owned());
            let mut cut = fake.borrow().cut.filter(|(c, _)| command.starts_with(c));
            let mut refusal = fake.borrow().refuse.filter(|(c, _)| command.starts_with(c));
            if refused {
                refusal = Some(("", "[BADCHARSET (US-ASCII)] nu știu alte litere"));
            }
            if command.starts_with("UID SEARCH") && !command.contains("category:") {
                let slow = fake.borrow().slow_search;
                tokio::time::sleep(slow).await;
            }
            if ["SELECT", "FETCH", "UID"].contains(&command.split(' ').next().unwrap()) {
                let mut fake = fake.borrow_mut();
                match fake.fault {
                    Some((0, fault)) => {
                        fake.fault = None;
                        match fault {
                            Fault::CutBefore => cut = Some(("", false)),
                            Fault::CutAfter => cut = Some(("", true)),
                            Fault::Refused => refusal = Some(("", "[CANNOT] nu")),
                            Fault::Busy => refusal = Some(("", "[INUSE] ocupat")),
                        }
                    }
                    Some((n, fault)) => fake.fault = Some((n - 1, fault)),
                    None => {}
                }
            }
            if let Some((_, false)) = cut {
                fake.borrow_mut().cut = None;
                return;
            }
            if is_glimpse(&line) {
                let then = fake.borrow_mut().at_glimpse.take();
                then.into_iter().for_each(|then| then());
                let asked = uids_of(command.split(' ').nth(2).unwrap());
                if fake.borrow().deadly.iter().any(|uid| asked.contains(uid)) {
                    return;
                }
            }
            if is_sorting(&line) {
                let then = fake.borrow_mut().at_sorting.take();
                then.into_iter().for_each(|then| then());
                let asked = uids_of(command.split(' ').nth(2).unwrap());
                if fake.borrow().sinister.iter().any(|uid| asked.contains(uid)) {
                    return;
                }
            }
            if is_ahead(&line) {
                let then = fake.borrow_mut().at_ahead.take();
                then.into_iter().for_each(|then| then());
                let asked = uids_of(command.split(' ').nth(2).unwrap());
                if fake.borrow().fatal.iter().any(|uid| asked.contains(uid)) {
                    return;
                }
            }
            let mut reply = String::new();
            if let Some((_, text)) = refusal {
                if command.starts_with("SELECT") {
                    selected = None;
                }
                reply = format!("{tag} NO {text}\r\n");
            } else if command.starts_with("LOGIN") {
                let ok = command == r#"LOGIN "ana" "secret""#;
                let status = if ok { "OK intrat" } else { "NO [AUTHENTICATIONFAILED] refuzat" };
                reply = format!("{tag} {status}\r\n");
                if !ok && fake.borrow().strict {
                    io.write_all(format!("{reply}* BYE la revedere\r\n").as_bytes()).await.unwrap();
                    return;
                }
            } else if command == "AUTHENTICATE XOAUTH2" {
                let mut said = String::new();
                io.write_all(b"+ \r\n").await.unwrap();
                io.read_line(&mut said).await.unwrap();
                let said = encodify::base64::STANDARD.decode(said.trim_end()).unwrap();
                let said = String::from_utf8(said).unwrap();
                let token = fake.borrow().token.unwrap_or_default();
                if said.starts_with("user=") && said.ends_with(&format!("\x01auth=Bearer {token}\x01\x01")) {
                    reply = format!("{tag} OK intrat\r\n");
                } else {
                    let mut end = String::new();
                    io.write_all(b"+ eyJzdGF0dXMiOiI0MDAifQ==\r\n").await.unwrap();
                    io.read_line(&mut end).await.unwrap();
                    if end != "\r\n" {
                        fake.borrow_mut().wrong.push(format!("după refuz: {end}"));
                    }
                    reply = format!("{tag} NO [AUTHENTICATIONFAILED] refuzat\r\n");
                }
            } else if command == "IDLE" {
                if selected.as_deref() != Some("INBOX") {
                    fake.borrow_mut().wrong.push(format!("IDLE în {selected:?}"));
                }
                io.write_all(b"+ idling\r\n").await.unwrap();
                let bye = fake.borrow_mut().bye_after.take();
                if let Some(after) = bye {
                    tokio::time::sleep(after).await;
                    io.write_all(b"* BYE Session expired, please login again.\r\n").await.unwrap();
                    return;
                }
                let known = fake.borrow_mut().inbox().len();
                let mut done = String::new();
                let chatter = fake.borrow().chatter;
                while let Some(line) = chatter.filter(|_| done.is_empty()) {
                    if io.write_all(line.as_bytes()).await.is_err() {
                        return;
                    }
                    tokio::select! {
                        n = io.read_line(&mut done) => if n.unwrap_or(0) == 0 { return },
                        () = tokio::time::sleep(Duration::from_millis(40)) => {}
                    }
                }
                if chatter.is_none() { tokio::select! {
                    n = io.read_line(&mut done) => if n.unwrap_or(0) == 0 { return },
                    () = async {
                        while fake.borrow_mut().inbox().len() == known {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    } => {
                        let now = fake.borrow_mut().inbox().len();
                        io.write_all(format!("* {now} EXISTS\r\n").as_bytes()).await.unwrap();
                        if io.read_line(&mut done).await.unwrap_or(0) == 0 { return }
                    }
                } }
                assert_eq!(done, "DONE\r\n");
                if fake.borrow_mut().cut.take_if(|(c, _)| *c == "DONE").is_some() {
                    return;
                }
                if fake.borrow().dead {
                    std::future::pending::<()>().await;
                }
                reply = format!("{tag} OK gata\r\n");
            } else if command.starts_with("APPEND") {
                let size: usize = command.rsplit('{').next().unwrap().trim_end_matches('}').parse().unwrap();
                io.write_all(b"* 9 EXISTS\r\n+ gata\r\n").await.unwrap();
                let mut raw = vec![0; size + 2];
                let rate = fake.borrow().slow_append;
                for part in raw.chunks_mut(rate.unwrap_or(usize::MAX)) {
                    if rate.is_some() {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    if tokio::io::AsyncReadExt::read_exact(&mut io, part).await.is_err() {
                        return;
                    }
                }
                let raw = String::from_utf8(raw[..size].to_vec()).unwrap();
                fake.borrow_mut().folders.get_mut("Sent").unwrap().push(Mail { uid: 900 + size as u32, flags: HashSet::new(), raw });
                reply = format!("{tag} OK gata\r\n");
            } else {
                let (lines, status) = fake.borrow_mut().apply(&mut selected, command);
                for l in lines {
                    reply.push_str(&l);
                    reply.push_str("\r\n");
                }
                // Ca un server adevărat, spune la următoarea comandă ce a sosit între timp.
                let there = selected.as_ref().map_or(0, |name| fake.borrow().folders[name].len());
                if is_glimpse(command) && there > known {
                    reply.push_str(&format!("* {there} EXISTS\r\n"));
                }
                known = there;
                reply.push_str(&format!("{tag} {status}\r\n"));
            }
            if let Some((_, true)) = cut {
                fake.borrow_mut().cut = None;
                return;
            }
            if command.starts_with("UID COPY") && fake.borrow().lost_copies > 0 {
                fake.borrow_mut().lost_copies -= 1;
                return;
            }
            if is_ahead(&line) || is_rest(&line) {
                fake.borrow_mut().sent += reply.len();
            }
            let (latency, speed) = (fake.borrow().latency, fake.borrow().speed);
            let road = latency + speed.map_or(Duration::ZERO, |s| Duration::from_secs_f64(reply.len() as f64 / s as f64));
            if !road.is_zero() {
                tokio::time::sleep(road).await;
            }
            if io.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    /// Motorul cu o bază de date în memorie, legat de serverul fals.
    struct Bench {
        engine: Rc<Engine>,
        events: Receiver<Event>,
        account: Account,
        fake: Shared,
    }

    impl Bench {
        fn new(fake: Shared) -> Self {
            Self::with(fake, Store::in_memory())
        }

        fn with(fake: Shared, store: Store) -> Self {
            let id = store
                .add_account(&NewAccount {
                    name: "Test".into(),
                    full_name: String::new(),
                    email: "ana@example.com".into(),
                    provider: Provider::Other,
                    username: "ana".into(),
                    imap_host: String::new(),
                    imap_port: 993,
                    smtp_host: String::new(),
                    smtp_port: 465,
                    login: Default::default(),
                })
                .unwrap();
            let account = store.account(id).unwrap().unwrap();
            let (tx, events) = async_channel::unbounded();
            static BENCHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = BENCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let cache = std::env::temp_dir().join(format!("rimimail-test-{}-{n}", std::process::id()));
            let engine = Rc::new(Engine::new(store, Secrets::Memory(Default::default()), tx, cache));
            Self { engine, events, account, fake }
        }

        async fn session(&self) -> Session<DuplexStream> {
            connect(&self.fake).await.unwrap()
        }

        /// Sarcina contului, exact ca în aplicație, legată de serverul fals.
        fn start(&self) -> tokio::task::JoinHandle<()> {
            let (requests, rx) = async_channel::unbounded();
            let (engine, fake, id) = (self.engine.clone(), self.fake.clone(), self.account.id);
            let task = tokio::task::spawn_local(async move {
                engine.keep_connected(id, rx, async || connect(&fake).await).await;
            });
            let worker = Worker { requests, task: task.abort_handle() };
            self.engine.workers.borrow_mut().insert(id, worker);
            task
        }

        fn copy(&self) -> SentCopy {
            SentCopy::new(b"Subject: x\r\n\r\ny\r\n".to_vec(), self.engine.events.clone())
        }

        /// Evenimentele de până acum.
        fn drain(&self) -> Vec<Event> {
            std::iter::from_fn(|| self.events.try_recv().ok()).collect()
        }

        fn announced(&self) -> Vec<usize> {
            let counts = self.drain().into_iter().filter_map(|e| match e {
                Event::NewMail(messages) => Some(messages.len()),
                _ => None,
            });
            counts.collect()
        }

        /// Contul nu aduce nimic din timp, ca după mai multe eșecuri. Pentru testele care numără
        /// celelalte cereri.
        fn nothing_ahead(self) -> Self {
            self.engine.deaf.borrow_mut().insert(self.account.id, (AHEAD_FAILURES, Instant::now()));
            self
        }

        /// O conexiune nouă care sincronizează o dată.
        async fn sync(&self) -> Result<()> {
            let mut session = self.session().await;
            let mut work = self.work(session.folders().await?);
            let inbox = work.inbox;
            self.engine.sync(&mut session, &mut work, inbox, false).await
        }

        fn work(&self, folders: Folders) -> Work {
            let inbox = self.store().folder(self.account.id, INBOX).unwrap().id;
            Work::new(self.account.id, inbox, folders)
        }

        /// O conexiune întreagă: cererile date, apoi tot ce mai e de făcut până la așteptare.
        async fn visit(&self, asked: Vec<Request>) -> Result<()> {
            let idle = self.fake.borrow().count("IDLE");
            let session = connect(&self.fake).await?;
            let (requests, rx) = async_channel::unbounded();
            for request in asked {
                requests.try_send(request).unwrap();
            }
            let rest = async {
                while !requests.is_empty() || self.fake.borrow().count("IDLE") == idle {
                    tokio::task::yield_now().await;
                }
                requests.close();
                std::future::pending::<()>().await;
            };
            let limit = tokio::time::sleep(Duration::from_secs(20));
            tokio::select! {
                end = self.engine.serve(session, self.account.id, &rx) => end.map(|_| ()),
                () = rest => unreachable!(),
                () = limit => panic!("conexiunea nu ajunge la așteptare"),
            }
        }

        fn folder(&self, name: &str) -> i64 {
            self.store().find_folder(self.account.id, name).unwrap().expect(name).id
        }

        fn open(&self, name: &str) -> Request {
            Request::Folder { id: self.folder(name), older: false }
        }

        fn within(&self, name: &str) -> Vec<Message> {
            let scope = Scope::Folder(self.folder(name));
            self.engine.store.borrow().messages(&Filter { scope, ..Default::default() }).unwrap()
        }

        fn find(&self, folder: &str, subject: &str) -> i64 {
            self.within(folder).iter().find(|m| m.header.subject == subject).expect(subject).id
        }

        fn list(&self) -> Vec<Message> {
            self.engine.store.borrow().messages(&Filter::default()).unwrap()
        }

        fn id(&self, subject: &str) -> i64 {
            self.list().iter().find(|m| m.header.subject == subject).unwrap().id
        }

        fn subjects(&self) -> Vec<String> {
            self.list().into_iter().map(|m| m.header.subject).collect()
        }

        fn failures(&self) -> usize {
            std::iter::from_fn(|| self.events.try_recv().ok())
                .filter(|e| matches!(e, Event::ActionFailed(_)))
                .count()
        }

        fn store(&self) -> std::cell::RefMut<'_, Store> {
            self.engine.store.borrow_mut()
        }
    }

    async fn connect(fake: &Shared) -> Result<Session<DuplexStream>> {
        let (client, remote) = tokio::io::duplex(1 << 16);
        tokio::task::spawn_local(server(remote, fake.clone()));
        Ok(imap::login(client, &["ana".to_owned()], &Proof::Password("secret".into())).await?.0)
    }

    fn ready(e: &Event) -> bool {
        matches!(e, Event::State(_, State::Ready))
    }

    fn failed(e: &Event) -> bool {
        matches!(e, Event::State(_, State::Failed(_)))
    }

    async fn until(what: impl Fn() -> bool) {
        let wait = async {
            while !what() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait).await.expect("nu s-a întâmplat");
    }

    fn two_mails() -> Shared {
        let fake = Fake::new();
        fake.borrow_mut().add(10, &["\\Seen"], mail("=?utf-8?q?Ioana_=C8=98erban?= <i@example.com>", "vechi", "text"));
        fake.borrow_mut().add(12, &[], mail("Ana <ana@example.com>", "factura", "Bună,\r\nfactura e gata"));
        fake
    }

    async fn local<F: Future>(f: F) -> F::Output {
        tokio::task::LocalSet::new().run_until(f).await
    }

    async fn expect(events: &Receiver<Event>, wanted: impl Fn(&Event) -> bool) -> Event {
        let wait = async {
            loop {
                let event = events.recv().await.unwrap();
                if wanted(&event) {
                    return event;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait).await.expect("evenimentul nu a venit")
    }

    #[tokio::test]
    async fn full_session() {
        local(async {
            let b = Bench::new(two_mails());
            let session = b.session().await;
            let (requests, rx) = async_channel::unbounded();
            let (engine, account) = (b.engine.clone(), b.account.id);
            let task = tokio::task::spawn_local(async move {
                engine.serve(session, account, &rx).await.map(|_| ())
            });
            expect(&b.events, ready).await;
            let first = b.list();
            assert_eq!(b.subjects(), ["factura", "vechi"]);
            assert_eq!(first[1].header.from_name, "Ioana Șerban");
            assert_eq!(first[0].header.recipients, "ana@example.com, b@example.com, c@example.com");
            let thread = b.store().thread(first[0].id).unwrap();
            assert_eq!((thread.message_id.as_str(), thread.references.as_str()), ("factura@x", "1@x 2@x"));

            // Citirea unui mesaj întrerupe IDLE.
            requests.send(Request::Body(first[0].id)).await.unwrap();
            expect(&b.events, |e| matches!(e, Event::Body(_, Ok(())))).await;
            let body = b.store().body(first[0].id).unwrap().unwrap();
            assert_eq!(body.replace('\r', ""), "Bună,\nfactura e gata");

            // Un mesaj nou ajunge singur, prin IDLE, și anunță interfața.
            b.fake.borrow_mut().add(13, &[], mail("Mihai <m@example.com>", "nou", "x"));
            let event = expect(&b.events, |e| matches!(e, Event::NewMail(_))).await;
            let Event::NewMail(new) = event else { unreachable!() };
            assert_eq!((new.len(), new[0].header.from_name.as_str()), (1, "Mihai"));

            // Marcarea și mutarea ajung pe server fără altă cerere.
            let id = b.id("factura");
            b.store().want(&[id], Mark::Seen, true).unwrap();
            b.store().request_move(&[id], Place::Archive, now()).unwrap();
            requests.send(Request::Push).await.unwrap();
            while b.fake.borrow().uids("Archive").is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(b.fake.borrow().folders["Archive"][0].flags.contains("\\Seen"));

            // Copia mesajului trimis.
            requests.send(Request::SaveSent(b.copy())).await.unwrap();
            while b.fake.borrow().folders["Sent"].is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            expect(&b.events, |e| *e == Event::SentCopySaved).await;
            drop(requests);
            assert_eq!(task.await.unwrap(), Ok(()));
        })
        .await;
    }

    #[tokio::test]
    async fn broken_connection_never_deletes_local_mail() {
        local(async {
            let b = Bench::new(two_mails());
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.store().set_body(id, "păstrat").unwrap();
            for command in ["LIST", "SELECT", "FETCH"] {
                for after in [false, true] {
                    b.fake.borrow_mut().cut = Some((command, after));
                    assert_eq!(b.sync().await, Err(MailError::Network), "{command} {after}");
                    assert_eq!(b.subjects(), ["factura", "vechi"], "{command} {after}");
                }
                b.fake.borrow_mut().refuse = Some((command, "[UNAVAILABLE] ocupat"));
                assert!(b.sync().await.is_err());
                assert_eq!(b.subjects(), ["factura", "vechi"], "NO {command}");
                b.fake.borrow_mut().refuse = None;
            }
            assert_eq!(b.store().body(id).unwrap().as_deref(), Some("păstrat"));
            b.sync().await.unwrap();
            assert_eq!(b.id("factura"), id);
        })
        .await;
    }

    #[tokio::test]
    async fn actions_survive_interruptions() {
        // Oricare ar fi momentul întreruperii, se ajunge la aceeași stare, cu o singură copie.
        for without_move in [false, true] {
            for command in ["UID STORE", "UID MOVE", "UID EXPUNGE", "SELECT", "FETCH"] {
                for after in [false, true] {
                    local(async {
                        let b = Bench::new(two_mails());
                        b.fake.borrow_mut().without_move = without_move;
                        b.sync().await.unwrap();
                        let (moved, marked) = (b.id("factura"), b.id("vechi"));
                        b.store().want(&[marked], Mark::Seen, false).unwrap();
                        b.store().want(&[marked], Mark::Flagged, true).unwrap();
                        b.store().request_move(&[moved], Place::Trash, now()).unwrap();
                        b.fake.borrow_mut().cut = Some((command, after));
                        let _ = b.sync().await;
                        // Ce vede utilizatorul nu se schimbă din cauza întreruperii.
                        let visible = b.list();
                        assert_eq!(visible.len(), 1);
                        assert!(visible[0].header.flags.flagged && !visible[0].header.flags.seen);
                        b.sync().await.unwrap();
                        b.sync().await.unwrap();
                        let case = format!("{command} {after} fără move: {without_move}");
                        let fake = b.fake.borrow();
                        assert_eq!(fake.uids("INBOX"), [10], "{case}");
                        assert_eq!(fake.uids("Trash").len(), 1, "{case}");
                        assert_eq!(fake.folders["INBOX"][0].flags, HashSet::from(["\\Flagged".to_owned()]), "{case}");
                        // Niciodată EXPUNGE simplu sau CLOSE.
                        assert_eq!(fake.count("EXPUNGE") + fake.count("CLOSE"), 0);
                        drop(fake);
                        assert_eq!(b.list().len(), 1);
                        assert_eq!(b.store().next_move(1).unwrap(), None);
                    })
                    .await;
                }
            }
        }
    }

    #[tokio::test]
    async fn refused_actions_come_back() {
        local(async {
            let b = Bench::new(two_mails());
            b.sync().await.unwrap();
            for (command, text) in [("UID STORE", "[CANNOT] nu"), ("UID MOVE", "[OVERQUOTA] plin")] {
                let id = b.id("factura");
                b.fake.borrow_mut().refuse = Some((command, text));
                b.store().want(&[id], Mark::Seen, true).unwrap();
                b.store().request_move(&[id], Place::Archive, now()).unwrap();
                b.sync().await.unwrap();
                assert!(b.failures() >= 1, "{command}");
                b.fake.borrow_mut().refuse = None;
                if command == "UID STORE" {
                    // Mutarea a reușit; punem mesajul la loc pentru al doilea caz.
                    let mail = b.fake.borrow_mut().folders.get_mut("Archive").unwrap().pop().unwrap();
                    b.fake.borrow_mut().inbox().push(Mail { uid: 12, ..mail });
                    b.sync().await.unwrap();
                }
            }
            // Refuzat definitiv: mesajul reapare și nu se mai încearcă.
            b.fake.borrow_mut().log.clear();
            b.sync().await.unwrap();
            assert_eq!(b.fake.borrow().count("UID MOVE"), 0);
            assert!(b.subjects().contains(&"factura".to_owned()));
        })
        .await;
    }

    #[tokio::test]
    async fn busy_action_does_not_stop_new_mail() {
        local(async {
            for (command, text) in [("UID MOVE", "[INUSE] Mailbox is locked"), ("UID STORE", "[INUSE] ocupat")] {
                let b = Bench::new(two_mails());
                b.sync().await.unwrap();
                let id = b.id("factura");
                b.store().want(&[id], Mark::Seen, true).unwrap();
                b.store().request_move(&[id], Place::Archive, now()).unwrap();
                b.fake.borrow_mut().refuse = Some((command, text));
                b.fake.borrow_mut().add(13, &[], mail("Mihai <m@example.com>", "nou", "x"));
                b.drain();
                b.sync().await.unwrap();
                assert!(b.subjects().contains(&"nou".to_owned()), "{command}");
                assert_eq!(b.announced(), [1]);
                // Nu se reia imediat, ci la sincronizarea următoare.
                assert_eq!(b.store().next_move(1).unwrap(), None);
                b.fake.borrow_mut().refuse = None;
                b.sync().await.unwrap();
                assert_eq!(b.fake.borrow().uids("Archive").len(), 1, "{command}");
                assert_eq!(b.failures(), 0);
            }
            // O cotă nu trece de la sine: mesajul revine, dar contul merge.
            for text in ["[LIMIT] Folder is full", "[OVERQUOTA] ... bandwidth limits"] {
                let b = Bench::new(two_mails());
                b.sync().await.unwrap();
                let id = b.id("factura");
                b.store().request_move(&[id], Place::Archive, now()).unwrap();
                b.fake.borrow_mut().refuse = Some(("UID MOVE", text));
                b.sync().await.unwrap();
                assert_eq!((b.failures(), b.subjects().len()), (1, 2), "{text}");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn first_mail_in_an_empty_inbox_is_announced() {
        local(async {
            let b = Bench::new(Fake::new());
            b.sync().await.unwrap();
            b.fake.borrow_mut().add(13, &[], mail("Mihai <m@example.com>", "nou", "x"));
            b.sync().await.unwrap();
            assert_eq!(b.announced(), [1]);
            // Prima descărcare a contului nu anunță nimic.
            let b = Bench::new(two_mails());
            b.sync().await.unwrap();
            assert_eq!(b.announced(), [0; 0]);
        })
        .await;
    }

    #[tokio::test]
    async fn old_mail_is_not_announced() {
        local(async {
            let b = Bench::new(two_mails());
            b.sync().await.unwrap();
            b.fake.borrow_mut().year = 2020;
            b.fake.borrow_mut().add(13, &[], mail("Mihai <m@example.com>", "readus", "x"));
            b.sync().await.unwrap();
            assert_eq!(b.announced(), [0; 0]);
            assert!(b.subjects().contains(&"readus".to_owned()));
        })
        .await;
    }

    #[tokio::test]
    async fn interrupted_download_still_announces() {
        local(async {
            let b = Bench::new(two_mails());
            b.sync().await.unwrap();
            for uid in 1000..1150 {
                b.fake.borrow_mut().add(uid, &[], mail("Mihai <m@example.com>", "nou", "x"));
            }
            b.fake.borrow_mut().cut = Some(("UID FETCH 1000", false)); // a doua bucată
            assert_eq!(b.sync().await, Err(MailError::Network));
            assert_eq!(b.announced(), [100]);
            b.sync().await.unwrap();
            assert_eq!(b.list().len(), 152);
            assert_eq!(b.announced(), [0; 0]);
        })
        .await;
    }

    #[tokio::test]
    async fn moving_the_last_message_does_not_fail_the_sync() {
        local(async {
            let fake = Fake::new();
            fake.borrow_mut().add(12, &[], mail("Ana <ana@example.com>", "factura", "x"));
            let b = Bench::new(fake);
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.store().request_move(&[id], Place::Archive, now()).unwrap();
            assert_eq!(b.sync().await, Ok(()));
            assert_eq!(b.fake.borrow().uids("Archive").len(), 1);
        })
        .await;
    }

    #[tokio::test]
    async fn copying_without_move_never_loses_or_leaves_marks() {
        local(async {
            // Întrerupt în timpul copierii: cel mult o copie în plus, niciodată o pierdere.
            for after in [false, true] {
                let b = Bench::new(two_mails());
                b.fake.borrow_mut().without_move = true;
                b.sync().await.unwrap();
                let id = b.id("factura");
                b.store().request_move(&[id], Place::Trash, now()).unwrap();
                b.fake.borrow_mut().cut = Some(("UID COPY", after));
                assert_eq!(b.sync().await, Err(MailError::Network));
                b.sync().await.unwrap();
                assert_eq!(b.fake.borrow().uids("INBOX"), [10]);
                assert_eq!(b.fake.borrow().uids("Trash").len(), 1 + usize::from(after));
            }
            // Ștergerea refuzată: mesajul revine și nu rămâne marcat pentru ștergere.
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().without_move = true;
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.store().request_move(&[id], Place::Trash, now()).unwrap();
            b.fake.borrow_mut().refuse = Some(("UID EXPUNGE", "[CANNOT] nu"));
            b.sync().await.unwrap();
            assert_eq!(b.failures(), 1);
            assert_eq!(b.subjects(), ["factura", "vechi"]);
            assert!(b.fake.borrow_mut().inbox().iter().all(|m| !m.flags.contains("\\Deleted")));
        })
        .await;
    }

    #[tokio::test]
    async fn reconnect_leaves_a_dead_connection_at_once() {
        local(async {
            let b = Bench::new(two_mails());
            b.start();
            expect(&b.events, ready).await;
            until(|| b.fake.borrow().count("IDLE") == 1).await;
            b.fake.borrow_mut().dead = true;
            b.engine.ask(b.account.id, Request::Reconnect);
            until(|| b.fake.borrow().count("LOGIN") == 2).await; // mult sub cele 30 s
            expect(&b.events, ready).await;
            assert!(!b.drain().iter().any(failed));
        })
        .await;
    }

    #[tokio::test]
    async fn sent_copy_survives_a_lost_connection() {
        local(async {
            let b = Bench::new(two_mails());
            b.start();
            expect(&b.events, ready).await;
            until(|| b.fake.borrow().count("IDLE") == 1).await;
            // Conexiunea se dovedește moartă chiar când sosește copia.
            b.fake.borrow_mut().cut = Some(("DONE", false));
            b.engine.save_later(b.account.id, b.copy());
            expect(&b.events, failed).await;
            expect(&b.events, |e| *e == Event::SentCopySaved).await;
            assert_eq!(b.fake.borrow().folders["Sent"].len(), 1);
            until(|| b.fake.borrow().count("IDLE") == 2).await;
            // Conexiunea cade, apoi copia sosește în pauza dintre încercări.
            b.fake.borrow_mut().cut = Some(("IDLE", false));
            b.engine.ask(b.account.id, Request::Refresh);
            expect(&b.events, failed).await;
            b.engine.save_later(b.account.id, b.copy());
            expect(&b.events, |e| *e == Event::SentCopySaved).await;
            assert_eq!(b.fake.borrow().folders["Sent"].len(), 2);
            assert!(!b.drain().contains(&Event::SentCopyFailed));

            // Fără răspuns sau fără cont: exact un eveniment pentru fiecare copie.
            b.fake.borrow_mut().refuse = Some(("APPEND", "[CANNOT] nu"));
            b.engine.save_later(b.account.id, b.copy());
            expect(&b.events, |e| *e == Event::SentCopyFailed).await;
            b.engine.save_later(b.account.id, b.copy());
            // Cât pleacă un mesaj, contul rămâne, iar motivul nu vorbește despre baza de date.
            let mail = crate::model::Draft { account_id: b.account.id, ..Default::default() };
            let mail = b.engine.store.borrow_mut().save_draft(&mail, 1).unwrap();
            assert!(b.engine.store.borrow().begin_send(mail, "m@x").unwrap());
            let refused = b.engine.remove_account(b.account.id).await.unwrap_err();
            assert_eq!(refused.to_string(), "Un mesaj tocmai se trimite. Încearcă peste un minut.");
            b.engine.store.borrow().fail_send(mail, false).unwrap();
            b.engine.remove_account(b.account.id).await.unwrap();
            expect(&b.events, |e| *e == Event::SentCopyFailed).await;
            b.engine.save_later(b.account.id, b.copy());
            tokio::time::sleep(Duration::from_millis(50)).await;
            let last: Vec<_> = b.drain().into_iter().filter(|e| !matches!(e, Event::State(..))).collect();
            assert_eq!(last, [Event::SentCopyStarted, Event::SentCopyFailed]);
        })
        .await;
    }

    #[tokio::test]
    async fn dropped_idle_is_retried_less_and_less_often() {
        local(async {
            let b = Bench::new(two_mails());
            b.start();
            b.fake.borrow_mut().cut = Some(("IDLE", false));
            expect(&b.events, failed).await; // urmează 2 s
            b.fake.borrow_mut().cut = Some(("IDLE", false));
            expect(&b.events, failed).await; // apoi 4 s, nu iarăși 2
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert_eq!(b.fake.borrow().count("LOGIN"), 2);
        })
        .await;
    }

    #[tokio::test]
    async fn dismissed_keyring_waits_for_the_user() {
        local(async {
            let b = Bench::new(two_mails());
            let (requests, rx) = async_channel::unbounded();
            let (engine, tries) = (b.engine.clone(), Rc::new(std::cell::Cell::new(0)));
            let count = tries.clone();
            tokio::task::spawn_local(async move {
                let connect = async || {
                    count.set(count.get() + 1);
                    Err::<Session<DuplexStream>, _>(MailError::KeyringLocked)
                };
                engine.keep_connected(1, rx, connect).await;
            });
            expect(&b.events, failed).await;
            requests.send(Request::Reconnect).await.unwrap(); // trezirea laptopului nu ajunge
            tokio::time::sleep(BACKOFF_MIN + Duration::from_millis(300)).await;
            assert_eq!(tries.get(), 1);
            requests.send(Request::Refresh).await.unwrap(); // „Reîncearcă”
            until(|| tries.get() == 2).await;
        })
        .await;
    }

    #[tokio::test]
    async fn offline_retry_keeps_the_message_unsure() {
        local(async {
            let b = Bench::new(two_mails());
            // Un port local pe care sigur nu ascultă nimeni.
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let mut settings = b.account.settings.clone();
            settings.email = "eu@example.com".into();
            (settings.smtp_host, settings.smtp_port) = ("127.0.0.1".into(), port);
            let account_id = b.store().add_account(&settings).unwrap();
            b.engine.secrets.set("eu@example.com", "secret").await.unwrap();
            let to = vec![crate::compose::Person { name: String::new(), email: "x@example.com".into() }];
            let draft = crate::model::Draft { account_id, to, ..Default::default() };
            let id = b.store().save_draft(&draft, 1).unwrap();
            assert!(!b.engine.send(id).await.unwrap_err().unsure);
            assert!(!b.store().draft(id).unwrap().unwrap().unsure);
            b.store().begin_send(id, "m1@x").unwrap();
            b.store().fail_send(id, true).unwrap();
            let failure = b.engine.send(id).await.unwrap_err();
            assert!(failure.unsure && failure.text.contains("nu a răspuns"), "{failure:?}");
            let back = b.store().draft(id).unwrap().unwrap();
            assert!(back.unsure && back.message_id.as_deref() == Some("m1@x"));
        })
        .await;
    }

    #[tokio::test]
    async fn an_invitation_comes_whole_and_a_failed_answer_is_not_remembered() {
        use crate::invite::{self, Answer, tests::GOOGLE};
        local(async {
            let fake = Fake::new();
            fake.borrow_mut().add(10, &[], format!("From: Ana <ana@firma.example>\r\nSubject: invitatie\r\nMessage-ID: <i@x>\r\nContent-Type: multipart/alternative; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nTe invit\r\n--x\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n{GOOGLE}--x--\r\n"));
            let b = Bench::new(fake);
            b.visit(Vec::new()).await.unwrap();
            assert!(b.has("invitatie") == Held::Whole);
            let id = b.id("invitatie");
            let ics = b.store().content(id).unwrap().unwrap().invite.unwrap();
            let event = invite::parse(&ics).unwrap();
            assert_eq!(event.title, "Ședință de proiect");

            // Un port local pe care sigur nu ascultă nimeni.
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let mut settings = b.account.settings.clone();
            settings.email = "eu@example.com".into();
            (settings.smtp_host, settings.smtp_port) = ("127.0.0.1".into(), port);
            let account_id = b.store().add_account(&settings).unwrap();
            b.engine.secrets.set("eu@example.com", "secret").await.unwrap();
            let calendar = invite::reply(&ics, "eu@example.com", "", Answer::Yes, 0).unwrap();
            let to = vec![crate::compose::Person { name: String::new(), email: event.organizer.email }];
            let draft = crate::model::Draft { account_id, to, calendar: calendar.clone(), answers: Some(id), ..Default::default() };
            let draft = b.store().save_draft(&draft, 1).unwrap();
            assert!(!b.engine.send(draft).await.unwrap_err().unsure);
            assert_eq!(b.store().reply_to(account_id, &event.uid, "").unwrap(), None);
            assert_eq!(b.store().draft(draft).unwrap().unwrap().calendar, calendar);
            assert!(!b.store().message(id).unwrap().unwrap().header.flags.answered);
        })
        .await;
    }

    #[tokio::test]
    async fn undo_competes_with_the_engine() {
        local(async {
            let b = Bench::new(two_mails());
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.store().request_move(&[id], Place::Trash, now() + 7).unwrap();
            assert_eq!(b.subjects(), ["vechi"]);
            b.sync().await.unwrap(); // termenul nu a venit; nici nu reapare
            assert_eq!(b.subjects(), ["vechi"]);
            assert_eq!(b.fake.borrow().count("UID MOVE"), 0);
            assert_eq!(b.store().undo_move(&[id]).unwrap(), 1);
            assert_eq!(b.id("factura"), id);
            b.store().request_move(&[id], Place::Trash, now()).unwrap();
            b.store().claim_moves(1, Place::Trash, now()).unwrap();
            assert_eq!(b.store().undo_move(&[id]).unwrap(), 0); // prea târziu
        })
        .await;
    }

    #[tokio::test]
    async fn moves_reach_the_chosen_folder() {
        local(async {
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().folders.insert("Casa".into(), Vec::new());
            b.sync().await.unwrap();
            let casa = Listed { name: "Casa".into(), title: "Casă".into(), role: Role::Other };
            b.store().set_folders(b.account.id, &[casa]).unwrap();
            let folder = b.store().folder(b.account.id, "Casa").unwrap().id;
            let inbox = b.store().folders().unwrap().remove(0);
            assert_eq!((inbox.unread, inbox.total, inbox.synced, inbox.more), (1, 2, true, false));

            let (moved, lost) = (b.id("factura"), b.id("vechi"));
            b.store().request_move(&[moved], Place::Folder(folder), now()).unwrap();
            b.sync().await.unwrap();
            assert_eq!(b.fake.borrow().uids("Casa").len(), 1);
            assert_eq!(b.subjects(), ["vechi"]);

            // Același uid din alt dosar nu aduce textul mesajului din Inbox.
            b.store().insert_headers(folder, &[Header { uid: 10, ..Default::default() }]).unwrap();
            let other = Filter { scope: Scope::Folder(folder), ..Default::default() };
            let other = b.store().messages(&other).unwrap()[0].id;
            let mut session = b.session().await;
            session.open(INBOX).await.unwrap();
            let mut work = b.work(Folders::default());
            assert_eq!(b.engine.fetch_body(&mut session, &mut work, other).await, Err(MailError::Gone));
            assert_eq!(b.fake.borrow().count("UID FETCH 10 (UID RFC822"), 0);

            // Dosarul ales dispare înainte de mutare: mesajul revine în Inbox.
            b.store().request_move(&[lost], Place::Folder(folder), now()).unwrap();
            b.store().set_folders(b.account.id, &[]).unwrap();
            b.drain();
            b.sync().await.unwrap();
            let refused = |e: &Event| matches!(e, Event::ActionFailed(MailError::NoFolder(Place::Folder(_))));
            assert_eq!(b.drain().iter().filter(|e| refused(e)).count(), 1);
            assert_eq!(b.subjects(), ["vechi"]);
        })
        .await;
    }

    #[tokio::test]
    async fn gmail_never_uses_deleted() {
        local(async {
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().gmail = true;
            b.fake.borrow_mut().without_move = true;
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.store().request_move(&[id], Place::Trash, now()).unwrap();
            b.sync().await.unwrap();
            assert_eq!(b.failures(), 1);
            assert_eq!(b.fake.borrow().count("UID STORE") + b.fake.borrow().count("UID COPY"), 0);
            // Eticheta „Archive” a utilizatorului nu e arhiva Gmail.
            let folders = b.session().await.folders().await.unwrap();
            assert_eq!(folders.archive, None);
            assert_eq!(folders.trash.as_deref(), Some("Trash"));
        })
        .await;
    }

    #[tokio::test]
    async fn new_uidvalidity_drops_old_actions() {
        local(async {
            let b = Bench::new(two_mails());
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.store().request_move(&[id], Place::Trash, now()).unwrap();
            b.fake.borrow_mut().validity = 8;
            b.sync().await.unwrap();
            assert_eq!(b.fake.borrow().count("UID MOVE"), 0);
            assert_eq!(b.subjects(), ["factura", "vechi"]);
        })
        .await;
    }

    #[tokio::test]
    async fn wrong_password_and_busy_server_differ() {
        local(async {
            let try_login = async |refuse, password: &str| {
                let fake = Fake::new();
                fake.borrow_mut().refuse = refuse;
                let (client, remote) = tokio::io::duplex(1 << 16);
                tokio::task::spawn_local(server(remote, fake));
                let names = ["ana@example.com".to_owned(), "ana".to_owned()];
                imap::login(client, &names, &Proof::Password(password.into())).await.map(|(_, used)| used)
            };
            assert_eq!(try_login(None, "secret").await.unwrap(), "ana");
            assert_eq!(try_login(None, "gresit").await.unwrap_err(), MailError::Auth);
            let busy = Some(("LOGIN", "[ALERT] Too many simultaneous connections. (Failure)"));
            assert!(matches!(try_login(busy, "secret").await, Err(MailError::Server(_))));
        })
        .await;
    }

    const PLACES: [&str; 6] = ["INBOX", "Archive", "Trash", "Junk", "Sent", "Casa"];

    /// Fiecare dosar are mesaje cu aceleași uid-uri, deci o comandă ajunsă în dosarul greșit
    /// ar lovi alt mesaj.
    async fn crowd(without_move: bool) -> Bench {
        let b = Bench::new(Fake::new());
        {
            let mut fake = b.fake.borrow_mut();
            fake.without_move = without_move;
            for folder in PLACES {
                for uid in [10, 11, 12] {
                    fake.put(folder, uid, &[], mail("Ana <ana@example.com>", &format!("{folder}-{uid}"), folder));
                }
            }
        }
        b.visit(Vec::new()).await.unwrap();
        b.visit(PLACES[1..].iter().map(|f| b.open(f)).collect()).await.unwrap();
        for folder in PLACES {
            assert_eq!(b.within(folder).len(), 3, "{folder}");
        }
        b.drain();
        b.fake.borrow_mut().acted.clear();
        b
    }

    /// Dosarul arată local exact ce e pe server.
    fn same_as_server(b: &Bench, folder: &str, case: &str) {
        let mut local: Vec<u32> = b.within(folder).iter().map(|m| m.header.uid).collect();
        let mut remote = b.fake.borrow().uids(folder);
        local.sort_unstable();
        remote.sort_unstable();
        assert_eq!(local, remote, "{case}: {folder}");
    }

    /// Oricare comandă ar fi întreruptă sau refuzată, din orice dosar spre orice loc, niciun
    /// mesaj nu dispare de pe server în afară de cel șters definitiv, iar INBOX merge mai departe.
    #[tokio::test]
    async fn nothing_is_lost_from_any_folder() {
        every_fault(false).await;
    }

    #[tokio::test]
    async fn nothing_is_lost_without_the_move_command() {
        every_fault(true).await;
    }

    async fn every_fault(without_move: bool) {
        const CASA: Place = Place::Folder(-1);
        let moves: &[(&str, &[Place])] = &[
            ("INBOX", &[Place::Archive, Place::Trash, CASA]),
            ("Archive", &[Place::Inbox, Place::Trash, CASA]),
            ("Sent", &[Place::Trash, Place::Archive]),
            ("Casa", &[Place::Inbox, Place::Archive, Place::Junk]),
            ("Junk", &[Place::Inbox, Place::Trash, Place::Delete]),
            ("Trash", &[Place::Inbox, CASA, Place::Delete]),
        ];
        let mut cases = 0;
        for (source, place) in moves.iter().flat_map(|(s, places)| places.iter().map(move |p| (*s, *p))) {
            for fault in [Fault::CutBefore, Fault::CutAfter, Fault::Refused, Fault::Busy] {
                for n in 0.. {
                    let fired = local(one_fault(without_move, source, place, fault, n)).await;
                    if !fired {
                        assert!(n > 4, "{source} {place:?}: prea puține comenzi");
                        break;
                    }
                    cases += 1;
                }
            }
        }
        assert!(cases > 500, "{cases}");
    }

    async fn one_fault(without_move: bool, source: &str, place: Place, fault: Fault, n: usize) -> bool {
        let case = format!("{source} → {place:?}, {fault:?} la {n}, fără move: {without_move}");
        let b = crowd(without_move).await;
        let (place, target) = match place {
            Place::Archive => (place, Some("Archive")),
            Place::Trash => (place, Some("Trash")),
            Place::Junk => (place, Some("Junk")),
            Place::Inbox => (place, Some("INBOX")),
            Place::Folder(_) => (Place::Folder(b.folder("Casa")), Some("Casa")),
            Place::Delete => (place, None),
        };
        let (moved, marked) = (format!("{source}-12"), format!("{source}-10"));
        let ids = [b.find(source, &moved), b.find(source, &marked)];
        b.store().want(&[ids[1]], Mark::Flagged, true).unwrap();
        assert_eq!(b.store().request_move(&[ids[0]], place, now()).unwrap(), 1);
        b.fake.borrow_mut().put("INBOX", 20, &[], mail("Ana <ana@example.com>", "proaspăt", "x"));
        b.fake.borrow_mut().fault = Some((n, fault));
        let first = b.visit(Vec::new()).await;
        let fired = b.fake.borrow_mut().fault.take().is_none();
        if matches!(fault, Fault::CutBefore | Fault::CutAfter) {
            assert_eq!(first.is_err(), fired, "{case}");
        }
        b.visit(Vec::new()).await.unwrap();
        b.visit(Vec::new()).await.unwrap();

        let failures = b.failures();
        let fake = b.fake.borrow();
        assert_eq!(fake.wrong, [""; 0], "{case}");
        // Comenzile care schimbă ceva au ajuns doar în dosarul mesajelor alese.
        for (folder, command) in &fake.acted {
            let changes = ["UID STORE", "UID MOVE", "UID COPY", "UID EXPUNGE"].iter().any(|c| command.starts_with(c));
            assert!(!changes || folder == source, "{case}: {command} în {folder}");
        }
        for folder in PLACES {
            for uid in [10, 11, 12] {
                let subject = format!("{folder}-{uid}");
                let places = fake.places(&subject);
                if subject != moved {
                    assert_eq!(places, [folder], "{case}: {subject}");
                    continue;
                }
                let refused = fired && fault == Fault::Refused && failures > 0;
                match target {
                    _ if refused && places == [source] => {}
                    None => assert!(places.is_empty(), "{case}: {places:?}"),
                    // Copia în plus, documentată, doar fără MOVE și doar după o întrerupere.
                    Some(target) if without_move && fault != Fault::Refused => {
                        assert!(places == [target] || places == [target, target], "{case}: {places:?}");
                    }
                    Some(target) if refused => assert!(places.contains(&target.to_owned()), "{case}: {places:?}"),
                    Some(target) => assert_eq!(places, [target], "{case}"),
                }
            }
        }
        assert!(fake.folders.values().flatten().all(|m| !m.flags.contains("\\Deleted")), "{case}");
        if !(fired && fault == Fault::Refused) {
            assert_eq!(failures, 0, "{case}");
            let mail = fake.folders[source].iter().find(|m| m.uid == 10).unwrap();
            assert!(mail.flags.contains("\\Flagged"), "{case}");
        }
        assert_eq!(fake.count("EXPUNGE") + fake.count("CLOSE"), 0);
        drop(fake);
        assert!(b.subjects().contains(&"proaspăt".to_owned()), "{case}");
        for folder in [source, "INBOX"].into_iter().chain(target) {
            same_as_server(&b, folder, &case);
        }
        let id = b.account.id;
        assert_eq!(b.store().pending_folders(id, now()).unwrap(), [0; 0], "{case}");
        fired
    }

    #[tokio::test]
    async fn a_broken_folder_does_not_stop_the_inbox() {
        local(async {
            for text in ["[NONEXISTENT] nu mai e", "[INUSE] ocupat", "[UNAVAILABLE] mai târziu"] {
                let b = crowd(false).await;
                let id = b.find("Junk", "Junk-12");
                b.store().request_move(&[id], Place::Inbox, now()).unwrap();
                b.fake.borrow_mut().refuse = Some(("SELECT \"Junk\"", text));
                b.fake.borrow_mut().put("INBOX", 20, &[], mail("Ana <ana@example.com>", "nou", "x"));
                b.visit(vec![b.open("Junk"), Request::Push]).await.unwrap();
                let events = b.drain();
                assert!(events.iter().any(|e| matches!(e, Event::FolderSynced { result: Err(MailError::Server(_)), .. })));
                assert!(events.iter().any(|e| matches!(e, Event::NewMail(m) if m.len() == 1)));
                assert!(b.subjects().contains(&"nou".to_owned()));
                // Refuzat de tot: mesajul revine. Ocupat: rămâne notat.
                let gone = text.starts_with("[NONEXISTENT]");
                assert_eq!(events.iter().filter(|e| matches!(e, Event::ActionFailed(_))).count(), usize::from(gone));
                assert_eq!(b.within("Junk").len(), if gone { 3 } else { 2 }, "{text}");
                b.fake.borrow_mut().refuse = None;
                b.visit(Vec::new()).await.unwrap();
                assert_eq!(b.fake.borrow().places("Junk-12"), [if gone { "Junk" } else { "INBOX" }], "{text}");
                assert_eq!(b.fake.borrow().wrong, [""; 0]);
            }
        })
        .await;
    }

    #[tokio::test]
    async fn a_busy_folder_is_not_asked_again_and_again() {
        local(async {
            let b = crowd(false).await;
            b.fake.borrow_mut().refuse = Some(("SELECT \"Junk\"", "[INUSE] ocupat"));
            b.start();
            until(|| b.fake.borrow().count("IDLE") == 3).await;
            b.fake.borrow_mut().log.clear();
            let id = b.find("Junk", "Junk-12");
            b.store().request_move(&[id], Place::Trash, now() + 1).unwrap();
            b.engine.ask(b.account.id, Request::Push);
            tokio::time::sleep(Duration::from_secs(3)).await;
            let asked = b.fake.borrow().count("SELECT \"Junk\"");
            assert!((1..=3).contains(&asked), "{asked}");
        })
        .await;
    }

    #[tokio::test]
    async fn undo_time_runs_out_in_any_folder() {
        local(async {
            let b = crowd(false).await;
            let id = b.find("Casa", "Casa-12");
            b.start();
            until(|| b.fake.borrow().count("IDLE") == 3).await;
            b.store().request_move(&[id], Place::Trash, now() + 1).unwrap();
            b.engine.ask(b.account.id, Request::Push);
            assert_eq!(b.fake.borrow().places("Casa-12"), ["Casa"]);
            until(|| b.fake.borrow().places("Casa-12") == ["Trash"]).await;
            // Apare și local în Coș, fără să o ceară nimeni.
            until(|| b.within("Trash").len() == 4).await;
        })
        .await;
    }

    #[tokio::test]
    async fn folders_and_their_numbers() {
        local(async {
            let b = Bench::new(two_mails());
            for i in 0..45 {
                b.fake.borrow_mut().put(&format!("D{i:02}"), 1, &[], mail("Ana <a@x.ro>", "d", "x"));
            }
            b.fake.borrow_mut().put("Junk", 1, &["\\Seen"], mail("Ana <a@x.ro>", "s", "x"));
            b.fake.borrow_mut().refuse = Some(("STATUS \"D03\"", "[NOPERM] nu"));
            b.visit(Vec::new()).await.unwrap();
            assert!(b.drain().contains(&Event::FoldersChanged));
            let folders = b.store().folders().unwrap();
            assert_eq!(folders.len(), 50);
            let find = |name: &str| folders.iter().find(|f| f.name == name).unwrap();
            assert_eq!((find("INBOX").unread, find("INBOX").total), (1, 2));
            assert_eq!((find("Junk").role, find("Junk").unread, find("Junk").total), (Role::Junk, 0, 1));
            assert_eq!((find("D02").unread, find("D03").unread, find("D04").unread), (1, 0, 1));
            // Rolurile au întâietate, iar numărul de cereri are o limită.
            assert_eq!(b.fake.borrow().count("STATUS"), COUNTED);
            assert_eq!((find("D44").unread, find("D44").synced), (0, false));

            // Redenumit pe server: cel vechi dispare, cel nou apare.
            let moved = b.fake.borrow_mut().folders.remove("D00").unwrap();
            b.fake.borrow_mut().folders.insert("Nou".into(), moved);
            b.visit(Vec::new()).await.unwrap();
            let names: Vec<_> = b.store().folders().unwrap().into_iter().map(|f| f.name).collect();
            assert!(names.contains(&"Nou".to_owned()) && !names.contains(&"D00".to_owned()));
            // Un LIST refuzat nu șterge nimic.
            b.fake.borrow_mut().refuse = Some(("LIST", "[UNAVAILABLE] nu"));
            assert!(b.visit(Vec::new()).await.is_err());
            assert_eq!(b.store().folders().unwrap().len(), 50);
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    #[tokio::test]
    async fn older_messages_come_in_steps() {
        local(async {
            let b = Bench::new(two_mails());
            for uid in 1..=1200 {
                b.fake.borrow_mut().put("Casa", uid, &[], mail("Ana <a@x.ro>", "c", "x"));
                b.fake.borrow_mut().put("INBOX", 100 + uid, &["\\Seen"], mail("Ana <a@x.ro>", "i", "x"));
            }
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.list().len(), 500);
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let casa = b.folder("Casa");
            let state = |b: &Bench| {
                let f = b.store().folders().unwrap().into_iter().find(|f| f.id == casa).unwrap();
                (b.within("Casa").len(), f.unread, f.total, f.synced, f.more)
            };
            assert_eq!(state(&b), (500, 1200, 1200, true, true));
            assert!(!b.drain().iter().any(|e| matches!(e, Event::NewMail(_))));
            // O încercare eșuată nu mărește adâncimea.
            b.fake.borrow_mut().cut = Some(("UID FETCH", false));
            let older = |id| Request::Folder { id, older: true };
            assert!(b.visit(vec![older(casa)]).await.is_err());
            let failed = |e: &Event| *e == Event::FolderSynced { folder: casa, result: Err(MailError::Network) };
            assert!(b.drain().iter().any(failed));
            assert_eq!(b.store().folder_state(casa).unwrap().unwrap().depth, DEPTH);
            b.visit(vec![older(casa)]).await.unwrap();
            assert_eq!(state(&b), (1000, 1200, 1200, true, true));
            b.visit(vec![older(casa), older(casa)]).await.unwrap();
            assert_eq!(state(&b), (1200, 1200, 1200, true, false));
            assert_eq!(b.store().folder_state(casa).unwrap().unwrap().depth, 1200);

            let inbox = b.folder("INBOX");
            b.drain();
            b.visit(vec![older(inbox)]).await.unwrap();
            assert_eq!(b.list().len(), 1000);
            let events = b.drain();
            assert!(events.contains(&Event::FolderSynced { folder: inbox, result: Ok(()) }));
            assert!(!events.iter().any(|e| matches!(e, Event::NewMail(_))));
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    #[tokio::test]
    async fn the_viewed_folder_stays_fresh() {
        local(async {
            let b = crowd(false).await;
            b.visit(vec![b.open("Casa")]).await.unwrap();
            for uid in [20, 21] {
                b.fake.borrow_mut().put("Casa", uid, &[], mail("Ana <a@x.ro>", "c", "x"));
                b.fake.borrow_mut().put("Junk", uid, &[], mail("Ana <a@x.ro>", "j", "x"));
            }
            b.drain();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!((b.within("Casa").len(), b.within("Junk").len()), (5, 3));
            let folder = b.folder("Casa");
            assert!(b.drain().contains(&Event::FolderSynced { folder, result: Ok(()) }));
            // După ce utilizatorul s-a întors în Inbox nu se mai întreabă.
            b.visit(vec![b.open("INBOX")]).await.unwrap();
            b.fake.borrow_mut().log.clear();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.fake.borrow().count("SELECT"), 1);
        })
        .await;
    }

    #[tokio::test]
    async fn renumbered_folder_drops_actions_and_says_so() {
        local(async {
            let b = crowd(false).await;
            let (erased, read) = (b.find("Junk", "Junk-12"), b.find("Junk", "Junk-11"));
            b.store().request_move(&[erased], Place::Delete, now()).unwrap();
            b.fake.borrow_mut().validities.insert("Junk".into(), 5);
            // Același uid e acum al altui mesaj.
            b.fake.borrow_mut().folders.get_mut("Junk").unwrap().rotate_left(1);
            for (i, m) in b.fake.borrow_mut().folders.get_mut("Junk").unwrap().iter_mut().enumerate() {
                m.uid = 10 + i as u32;
            }
            b.visit(vec![Request::Body(read)]).await.unwrap();
            assert_eq!(b.fake.borrow().uids("Junk").len(), 3);
            assert_eq!(b.fake.borrow().count("UID STORE") + b.fake.borrow().count("UID EXPUNGE"), 0);
            let events = b.drain();
            assert_eq!(events.iter().filter(|e| matches!(e, Event::ActionFailed(MailError::Refused(_)))).count(), 1);
            assert!(events.contains(&Event::Body(read, Err(MailError::Gone))));
            assert!(events.contains(&Event::MessagesChanged));
            assert_eq!(b.within("Junk").len(), 3); // descărcat din nou singur
            same_as_server(&b, "Junk", "renumerotat");
        })
        .await;
    }

    #[tokio::test]
    async fn bodies_come_from_their_own_folder() {
        local(async {
            let b = crowd(false).await;
            let ids: Vec<i64> = PLACES.iter().map(|f| b.find(f, &format!("{f}-11"))).collect();
            b.visit(ids.iter().map(|id| Request::Body(*id)).collect()).await.unwrap();
            for (folder, id) in PLACES.iter().zip(&ids) {
                assert_eq!(b.store().content(*id).unwrap().unwrap().text, *folder);
                assert!(!b.store().needs_refresh(*id).unwrap());
            }
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    #[tokio::test]
    async fn permanent_deletion_has_limits() {
        local(async {
            // Fără UIDPLUS s-ar șterge și mesaje marcate de alții.
            let b = crowd(false).await;
            b.fake.borrow_mut().without_uidplus = true;
            let id = b.find("Trash", "Trash-12");
            b.store().request_move(&[id], Place::Delete, now()).unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.failures(), 1);
            assert_eq!((b.within("Trash").len(), b.fake.borrow().uids("Trash").len()), (3, 3));
            assert_eq!(b.fake.borrow().count("UID STORE") + b.fake.borrow().count("UID EXPUNGE"), 0);

            // Între cerere și ștergere dosarul nu mai e Coșul.
            let b = crowd(false).await;
            let id = b.find("Trash", "Trash-12");
            b.store().request_move(&[id], Place::Delete, now()).unwrap();
            b.fake.borrow_mut().attributes.insert("Trash".into(), "");
            b.fake.borrow_mut().attributes.insert("Casa".into(), "\\Trash");
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.failures(), 1);
            assert_eq!(b.fake.borrow().places("Trash-12"), ["Trash"]);

            // Un mesaj marcat \Deleted de altă aplicație rămâne.
            let b = crowd(false).await;
            b.fake.borrow_mut().folders.get_mut("Trash").unwrap()[0].flags.insert("\\Deleted".into());
            let id = b.find("Trash", "Trash-12");
            b.store().request_move(&[id], Place::Delete, now()).unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.fake.borrow().uids("Trash"), [10, 11]);
        })
        .await;
    }

    #[tokio::test]
    async fn mail_brought_back_is_not_new_mail() {
        local(async {
            let b = crowd(false).await;
            let id = b.find("Junk", "Junk-12");
            b.store().request_move(&[id], Place::Inbox, now()).unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert!(b.subjects().contains(&"Junk-12".to_owned()));
            assert_eq!(b.announced(), [0; 0]);
        })
        .await;
    }

    /// Regula adăugată acum: tot ce vine de la `value`.
    fn rule(b: &Bench, value: &str, action: Action) {
        let account = matches!(action, Action::Folder(_)).then_some(b.account.id);
        let rule = Rule { id: 0, field: Field::From, value: value.into(), action, account, created: now() };
        b.store().add_rule(&rule).unwrap();
    }

    /// Un server cu dosarul „Facturi” și cele două mesaje obișnuite, deja sincronizat.
    async fn ruled() -> Bench {
        let b = Bench::new(two_mails());
        b.fake.borrow_mut().folders.insert("Facturi".into(), Vec::new());
        b.visit(Vec::new()).await.unwrap();
        b.drain();
        b
    }

    #[tokio::test]
    async fn new_mail_follows_the_rules() {
        local(async {
            let b = ruled().await;
            rule(&b, "ana@example.com", Action::Folder("Facturi".into()));
            rule(&b, "@example.com", Action::Star);
            b.fake.borrow_mut().add(20, &[], mail("Ana <ana@example.com>", "noua", "x"));
            b.fake.borrow_mut().add(21, &[], mail("Ion <ion@example.com>", "altceva", "x"));
            b.sync().await.unwrap();
            assert_eq!(b.announced(), [1]);
            {
                let fake = b.fake.borrow();
                // Cel primit înainte de regulă, de la același expeditor, rămâne.
                assert_eq!(fake.uids("INBOX"), [10, 12, 21]);
                assert_eq!(fake.places("noua"), ["Facturi"]);
                assert!(fake.folders["Facturi"][0].flags.contains("\\Flagged"));
                assert!(fake.folders["INBOX"][2].flags.contains("\\Flagged"));
            }
            // Readus în Inbox din altă aplicație, primește alt uid și rămâne acolo.
            let back = b.fake.borrow_mut().folders.get_mut("Facturi").unwrap().pop().unwrap();
            b.fake.borrow_mut().inbox().push(Mail { uid: 30, ..back });
            b.sync().await.unwrap();
            b.sync().await.unwrap();
            assert_eq!(b.fake.borrow().uids("INBOX"), [10, 12, 21, 30]);
            assert_eq!(b.fake.borrow().count("UID MOVE"), 1);
        })
        .await;
    }

    #[tokio::test]
    async fn the_first_download_is_left_alone() {
        local(async {
            let b = Bench::new(two_mails());
            rule(&b, "ana@example.com", Action::Archive);
            rule(&b, "ana@example.com", Action::Seen);
            b.sync().await.unwrap();
            assert_eq!(b.fake.borrow().uids("INBOX"), [10, 12]);
            // Nici dosarul renumerotat nu aduce mesaje noi.
            b.fake.borrow_mut().validity = 8;
            b.sync().await.unwrap();
            assert_eq!(b.fake.borrow().uids("INBOX"), [10, 12]);
            assert_eq!(b.fake.borrow().count("UID STORE"), 0);
            // Nici reluarea primei descărcări, întreruptă înainte să se salveze ceva.
            b.fake.borrow_mut().validity = 9;
            b.fake.borrow_mut().cut = Some(("UID FETCH", false));
            assert_eq!(b.sync().await, Err(MailError::Network));
            b.sync().await.unwrap();
            assert_eq!((b.fake.borrow().uids("INBOX"), b.fake.borrow().count("UID STORE")), (vec![10, 12], 0));
        })
        .await;
    }

    #[tokio::test]
    async fn a_refused_rule_is_not_repeated() {
        local(async {
            let b = ruled().await;
            rule(&b, "ana@example.com", Action::Folder("Facturi".into()));
            b.fake.borrow_mut().refuse = Some(("UID MOVE", "[OVERQUOTA] plin"));
            b.fake.borrow_mut().add(20, &[], mail("Ana <ana@example.com>", "noua", "x"));
            b.sync().await.unwrap();
            assert_eq!(b.failures(), 1);
            assert!(b.subjects().contains(&"noua".to_owned()));
            b.fake.borrow_mut().refuse = None;
            b.sync().await.unwrap();
            assert_eq!((b.failures(), b.fake.borrow().count("UID MOVE")), (0, 1));
            assert_eq!(b.fake.borrow().places("noua"), ["INBOX"]);
        })
        .await;
    }

    #[tokio::test]
    async fn an_interrupted_rule_ends_once() {
        for (command, after) in [("UID STORE", false), ("UID STORE", true), ("UID MOVE", false), ("UID MOVE", true)] {
            local(async {
                let b = ruled().await;
                rule(&b, "ana@example.com", Action::Folder("Facturi".into()));
                rule(&b, "ana@example.com", Action::Star);
                b.fake.borrow_mut().add(20, &[], mail("Ana <ana@example.com>", "noua", "x"));
                b.fake.borrow_mut().cut = Some((command, after));
                assert_eq!(b.sync().await, Err(MailError::Network), "{command} {after}");
                assert!(!b.subjects().contains(&"noua".to_owned()));
                b.sync().await.unwrap();
                b.sync().await.unwrap();
                let fake = b.fake.borrow();
                assert_eq!(fake.places("noua"), ["Facturi"], "{command} {after}");
                assert!(fake.folders["Facturi"][0].flags.contains("\\Flagged"), "{command} {after}");
                assert_eq!(fake.uids("INBOX"), [10, 12]);
            })
            .await;
        }
    }

    #[tokio::test]
    async fn rules_respect_gmail_labels() {
        const ALL: &str = "[Gmail]/Toate mesajele";
        local(async {
            let b = Bench::new(gmail());
            b.visit(Vec::new()).await.unwrap();
            rule(&b, "ana@example.com", Action::Folder("Clienti".into()));
            rule(&b, "ion@example.com", Action::Archive);
            for (uid, from) in [(20, "ana"), (21, "ion")] {
                let raw = mail(&format!("X <{from}@example.com>"), from, "x");
                b.fake.borrow_mut().put("INBOX", uid, &[], raw.clone());
                b.fake.borrow_mut().put(ALL, uid + 40, &[], raw);
            }
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.failures(), 0);
            let fake = b.fake.borrow();
            assert_eq!(fake.places("ana"), ["Clienti", ALL]);
            assert_eq!(fake.places("ion"), [ALL]);
            assert_eq!(fake.wrong, [""; 0]);
        })
        .await;
    }

    #[tokio::test]
    async fn sent_folder_shows_the_new_copy() {
        local(async {
            let b = crowd(false).await;
            b.visit(vec![Request::SaveSent(b.copy())]).await.unwrap();
            assert_eq!(b.within("Sent").len(), 4);
            // Furnizorul și-a făcut singur copia.
            b.fake.borrow_mut().put("Sent", 5000, &["\\Seen"], mail("Ana <a@x.ro>", "g", "x"));
            b.visit(vec![Request::SentElsewhere]).await.unwrap();
            assert_eq!(b.within("Sent").len(), 5);
        })
        .await;
    }

    fn gmail() -> Shared {
        let fake = Fake::new();
        {
            let mut f = fake.borrow_mut();
            f.gmail = true;
            f.folders.clear();
            for (name, attribute) in [
                ("INBOX", ""),
                ("Clienti", ""),
                ("[Gmail]/Toate mesajele", "\\All"),
                ("[Gmail]/Cos", "\\Trash"),
                ("[Gmail]/Nedorite", "\\Junk"),
                ("[Gmail]/Trimise", "\\Sent"),
            ] {
                f.folders.insert(name.into(), Vec::new());
                f.attributes.insert(name.into(), attribute);
            }
            for (i, subject) in ["unu", "doi", "trei", "patru"].into_iter().enumerate() {
                let raw = mail("Ana <a@x.ro>", subject, "x");
                if i < 3 {
                    f.put("INBOX", 10 + i as u32, &[], raw.clone());
                }
                f.put("[Gmail]/Toate mesajele", 50 + i as u32, &[], raw);
            }
        }
        fake
    }

    #[tokio::test]
    async fn gmail_labels_are_respected() {
        const ALL: &str = "[Gmail]/Toate mesajele";
        local(async {
            let b = Bench::new(gmail());
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open(ALL), b.open("Clienti")]).await.unwrap();
            let everywhere = |b: &Bench| {
                let filter = Filter { scope: Scope::Everywhere, ..Default::default() };
                let mut all: Vec<_> = b.store().messages(&filter).unwrap().into_iter().map(|m| m.header.subject).collect();
                all.sort();
                all
            };
            assert_eq!(everywhere(&b), ["doi", "patru", "trei", "unu"]);

            // La Coș din Inbox: nu se mai vede nici prin copia locală din „Toate mesajele”.
            let id = b.find("INBOX", "unu");
            b.store().request_move(&[id], Place::Trash, now()).unwrap();
            b.sync().await.unwrap();
            assert_eq!(everywhere(&b), ["doi", "patru", "trei"]);
            assert_eq!(b.fake.borrow().places("unu"), ["[Gmail]/Cos"]);

            // Arhivat: rămâne în „Toate mesajele”.
            let id = b.find("INBOX", "doi");
            b.store().request_move(&[id], Place::Archive, now()).unwrap();
            // Din „Toate mesajele” în Inbox și sub o etichetă: doar se pune eticheta.
            let id = b.find(ALL, "patru");
            b.store().request_move(&[id], Place::Inbox, now()).unwrap();
            let clienti = b.folder("Clienti");
            let id = b.find(ALL, "trei");
            b.store().request_move(&[id], Place::Folder(clienti), now()).unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.failures(), 0);
            assert_eq!(b.fake.borrow().places("doi"), [ALL]);
            assert_eq!(b.fake.borrow().places("patru"), ["INBOX", ALL]);
            assert_eq!(b.fake.borrow().places("trei"), ["Clienti", "INBOX", ALL]);
            for folder in ["INBOX", ALL, "Clienti"] {
                same_as_server(&b, folder, "gmail");
            }

            // Din Coș: ștergere definitivă. Din „Toate mesajele” la Spam: dispare de peste tot.
            b.visit(vec![b.open("[Gmail]/Cos")]).await.unwrap();
            let id = b.find("[Gmail]/Cos", "unu");
            b.store().request_move(&[id], Place::Delete, now()).unwrap();
            let id = b.find(ALL, "trei");
            b.store().request_move(&[id], Place::Junk, now()).unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.fake.borrow().places("unu"), [""; 0]);
            assert_eq!(b.fake.borrow().places("trei"), ["[Gmail]/Nedorite"]);
            assert_eq!(everywhere(&b), ["doi", "patru"]);
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    fn with_files(sizes: &[usize]) -> String {
        let mut raw = String::from("From: Ana <a@x.ro>\r\nSubject: fișiere\r\nMessage-ID: <f@x>\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nSalut\r\n");
        for (i, size) in sizes.iter().enumerate() {
            let line = format!("{}\r\n", "QUJD".repeat(19));
            let data = line.repeat(size.div_ceil(57));
            raw += &format!("--x\r\nContent-Type: application/pdf; name=\"acte.pdf\"\r\nContent-Disposition: attachment\r\nX-N: {i}\r\nContent-Transfer-Encoding: base64\r\n\r\n{data}\r\n");
        }
        raw + "--x--\r\n"
    }

    fn download(b: &Bench, message: i64, parts: &[usize], ticket: u64) -> Request {
        let result = Err(MailError::Gone);
        Request::Fetch(Download { message, parts: parts.to_vec(), ticket, events: b.engine.events.clone(), result })
    }

    fn source(b: &Bench, message: i64, ticket: u64) -> Request {
        let result = Err(MailError::Gone);
        Request::Source(Download { message, parts: Vec::new(), ticket, events: b.engine.events.clone(), result })
    }

    fn fetched(b: &Bench, ticket: u64) -> Result<Vec<PathBuf>> {
        let mut answers = b.drain().into_iter().filter_map(|e| match e {
            Event::Fetched { ticket: t, result } if t == ticket => Some(result),
            _ => None,
        });
        let answer = answers.next().expect("niciun răspuns");
        assert_eq!(answers.next(), None);
        answer
    }

    #[tokio::test]
    async fn attachments_reach_the_disk() {
        use std::os::unix::fs::PermissionsExt;
        local(async {
            let b = Bench::new(two_mails()).nothing_ahead();
            b.fake.borrow_mut().put("Casa", 12, &[], with_files(&[5_000_000, 57, 114]));
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let id = b.within("Casa")[0].id;
            b.visit(vec![Request::Body(id)]).await.unwrap();
            let content = b.store().content(id).unwrap().unwrap();
            assert_eq!((content.text.as_str(), content.partial, content.parts.len()), ("Salut", true, 1));
            assert!(content.parts[0].size > 4_500_000);

            b.drain();
            b.visit(vec![download(&b, id, &[], 7)]).await.unwrap();
            let files = fetched(&b, 7).unwrap();
            let names: Vec<_> = files.iter().map(|f| f.file_name().unwrap().to_str().unwrap()).collect();
            assert_eq!(names, ["acte.pdf", "acte (2).pdf", "acte (3).pdf"]);
            let data = std::fs::read(&files[0]).unwrap();
            assert!(data.len() >= 5_000_000 && data.chunks(3).all(|c| c == b"ABC"));
            assert_eq!(std::fs::metadata(&files[1]).unwrap().len(), 57);
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&files[0]), mode(files[0].parent().unwrap())), (0o600, 0o700));
            assert_eq!(files[0].parent().unwrap().parent().unwrap(), b.engine.cache);
            // Bucățile se cer din dosarul mesajului, nu din Inbox, unde uid-ul e al altuia.
            assert!(b.fake.borrow().acted.iter().all(|(f, c)| !c.contains("BODY.PEEK[]") || f == "Casa"));
            // Acum se știu toate atașamentele, cu mărimea lor.
            let content = b.store().content(id).unwrap().unwrap();
            assert_eq!((content.partial, content.parts.len(), content.parts[2].size), (false, 3, 114));

            b.visit(vec![download(&b, id, &[2, 1], 8)]).await.unwrap();
            let files = fetched(&b, 8).unwrap();
            let sizes: Vec<_> = files.iter().map(|f| std::fs::metadata(f).unwrap().len()).collect();
            assert_eq!(sizes, [114, 57]);
            b.visit(vec![download(&b, id, &[9], 9)]).await.unwrap();
            assert!(matches!(fetched(&b, 9), Err(MailError::Refused(_))));

            // Întrerupt la mijloc, dispărut de pe server sau fără cont: tot un singur răspuns.
            b.fake.borrow_mut().cut = Some(("UID FETCH 12 (UID BODY.PEEK[]<2097152", true));
            assert!(b.visit(vec![download(&b, id, &[], 10)]).await.is_err());
            assert_eq!(fetched(&b, 10), Err(MailError::Network));
            b.fake.borrow_mut().folders.get_mut("Casa").unwrap().clear();
            b.visit(vec![download(&b, id, &[], 11)]).await.unwrap();
            assert_eq!(fetched(&b, 11), Err(MailError::Gone));
            b.start();
            b.engine.ask(b.account.id, download(&b, id, &[], 12));
            b.engine.remove_account(b.account.id).await.unwrap();
            let gone = |e: &Event| *e == Event::Fetched { ticket: 12, result: Err(MailError::Gone) };
            expect(&b.events, gone).await;
            std::fs::remove_dir_all(&b.engine.cache).unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn requests_made_offline_are_answered() {
        local(async {
            let b = crowd(false).await;
            b.fake.borrow_mut().refuse = Some(("LOGIN", "[UNAVAILABLE] oprit"));
            b.start();
            expect(&b.events, failed).await;
            let folder = b.folder("Casa");
            let id = b.find("Casa", "Casa-11");
            for request in [b.open("Casa"), download(&b, id, &[], 3), Request::Body(id)] {
                b.engine.ask(b.account.id, request);
            }
            expect(&b.events, |e| matches!(e, Event::FolderSynced { folder: f, result: Err(_) } if *f == folder)).await;
            expect(&b.events, |e| matches!(e, Event::Fetched { ticket: 3, result: Err(MailError::Server(_)) })).await;
            expect(&b.events, |e| matches!(e, Event::Body(_, Err(_)))).await;
            // La conectare dosarul cerut se sincronizează singur, iar eroarea dispare.
            b.fake.borrow_mut().refuse = None;
            b.engine.ask(b.account.id, b.open("Casa"));
            expect(&b.events, |e| *e == Event::FolderSynced { folder, result: Ok(()) }).await;
        })
        .await;
    }

    /// Interfața adevărată: citește și notează prin propria legătură la baza de date, trimite numai
    /// comenzi și așteaptă evenimentele, în ordinea în care o face `ui::window`.
    #[tokio::test]
    async fn the_interface_and_the_engine_work_together() {
        local(async {
            let dir = std::env::temp_dir().join(format!("rimimail-together-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("test.db");
            let fake = two_mails();
            for uid in 1..=1100 {
                fake.borrow_mut().put("Casa", uid, &[], mail("Ana <a@x.ro>", &format!("c{uid}"), "acasă"));
            }
            fake.borrow_mut().put("Casa", 2000, &[], with_files(&[57, 114]));
            for folder in ["Junk", "Trash", "Archive"] {
                for uid in 1..=3 {
                    fake.borrow_mut().put(folder, uid, &["\\Seen"], mail("Ana <a@x.ro>", &format!("{folder}{uid}"), "x"));
                }
            }
            fake.borrow_mut().next_uid = 5000;
            let b = Bench::with(fake, Store::open(&path).unwrap());
            let mut ui = Store::open(&path).unwrap();
            b.start();
            let (commands, received) = async_channel::unbounded();
            let engine = b.engine.clone();
            tokio::task::spawn_local(async move {
                while let Ok(command) = received.recv().await {
                    engine.obey(command);
                }
            });
            let send = |command| commands.try_send(command).unwrap();
            expect(&b.events, ready).await;
            let id = |ui: &Store, name: &str| ui.folders().unwrap().into_iter().find(|f| f.name == name).unwrap().id;
            let shown = |ui: &Store, folder: i64| {
                ui.messages(&Filter { scope: Scope::Folder(folder), ..Default::default() }).unwrap()
            };
            let done = |folder: i64| move |e: &Event| *e == Event::FolderSynced { folder, result: Ok(()) };

            // Un dosar niciodată deschis, apoi mesaje mai vechi până nu mai sunt.
            let casa = id(&ui, "Casa");
            assert!(shown(&ui, casa).is_empty());
            for (command, count, more) in [
                (Command::OpenFolder(casa), 500, true),
                (Command::Older(casa), 1000, true),
                (Command::Older(casa), 1101, false),
            ] {
                send(command);
                expect(&b.events, done(casa)).await;
                let folder = ui.folders().unwrap().into_iter().find(|f| f.id == casa).unwrap();
                assert_eq!((shown(&ui, casa).len(), folder.more, folder.synced, folder.total), (count, more, true, 1101));
            }

            // Textul și atașamentele, din dosarul lor. Uid-ul 12 e în Inbox alt mesaj.
            let with = |ui: &Store, folder: i64, subject: &str| {
                shown(ui, folder).into_iter().find(|m| m.header.subject == subject).expect(subject).id
            };
            let (files, old) = (with(&ui, casa, "fișiere"), with(&ui, casa, "c12"));
            for message in [files, old] {
                send(Command::LoadBody(message));
                expect(&b.events, |e| *e == Event::Body(message, Ok(()))).await;
            }
            assert_eq!(ui.content(old).unwrap().unwrap().text.trim(), "acasă");
            assert_eq!(ui.content(files).unwrap().unwrap().parts.len(), 2);
            for (ticket, parts, count) in [(1, vec![1], 1), (2, vec![], 2)] {
                send(Command::Fetch { message: files, parts, ticket });
                let answer = expect(&b.events, |e| matches!(e, Event::Fetched { ticket: t, .. } if *t == ticket)).await;
                let Event::Fetched { result: Ok(paths), .. } = answer else { panic!("{answer:?}") };
                assert!(paths.len() == count && paths.iter().all(|p| p.is_file()));
            }

            // Citirea ajunge pe server în dosarul mesajului.
            ui.want(&[old], Mark::Seen, true).unwrap();
            send(Command::Push);
            let read = |b: &Bench, folder: &str, uid: u32| {
                b.fake.borrow().folders[folder].iter().any(|m| m.uid == uid && m.flags.contains("\\Seen"))
            };
            until(|| read(&b, "Casa", 12)).await;
            assert!(!read(&b, "INBOX", 12));

            // O mutare anulată la timp nu pleacă; una neanulată pleacă singură când trece timpul.
            let undone = with(&ui, casa, "c20");
            ui.request_move(&[undone], Place::Trash, now() + 60).unwrap();
            send(Command::Push);
            assert!(!shown(&ui, casa).iter().any(|m| m.id == undone));
            assert_eq!(ui.undo_move(&[undone]).unwrap(), 1);
            send(Command::Push);
            let trash = id(&ui, "Trash");
            send(Command::OpenFolder(trash));
            expect(&b.events, done(trash)).await;
            assert_eq!((shown(&ui, casa).len(), b.fake.borrow().uids("Trash").len()), (1101, 3));
            ui.request_move(&[old], Place::Trash, now() + 1).unwrap();
            send(Command::Push);
            until(|| b.fake.borrow().uids("Trash").len() == 4).await;
            // Coșul era deja descărcat, deci mesajul apare în el fără altă cerere.
            until(|| shown(&ui, trash).iter().any(|m| m.header.subject == "c12")).await;

            // Din fiecare dosar în altă parte, și definitiv din Coș.
            for folder in ["Junk", "Archive"] {
                let folder = id(&ui, folder);
                send(Command::OpenFolder(folder));
                expect(&b.events, done(folder)).await;
            }
            let (junk, archive) = (id(&ui, "Junk"), id(&ui, "Archive"));
            for (folder, subject, place, target) in [
                (junk, "Junk1", Place::Inbox, "INBOX"),
                (archive, "Archive1", Place::Folder(casa), "Casa"),
                (trash, "Trash1", Place::Archive, "Archive"),
                (casa, "c30", Place::Junk, "Junk"),
            ] {
                let message = with(&ui, folder, subject);
                assert_eq!(ui.request_move(&[message], place, now()).unwrap(), 1);
                send(Command::Push);
                until(|| b.fake.borrow().places(subject) == [target]).await;
                let target = id(&ui, target);
                until(|| shown(&ui, target).iter().any(|m| m.header.subject == subject)).await;
                assert!(!shown(&ui, folder).iter().any(|m| m.header.subject == subject));
            }
            let gone = with(&ui, trash, "Trash2");
            ui.request_move(&[gone], Place::Delete, now()).unwrap();
            send(Command::Push);
            until(|| b.fake.borrow().places("Trash2").is_empty()).await;

            // Înapoi în Inbox: și el răspunde.
            let inbox = id(&ui, "INBOX");
            send(Command::OpenFolder(inbox));
            expect(&b.events, done(inbox)).await;
            for folder in ["INBOX", "Casa", "Junk", "Trash", "Archive"] {
                until(|| shown(&ui, id(&ui, folder)).len() == b.fake.borrow().uids(folder).len()).await;
                same_as_server(&b, folder, folder);
            }
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
            assert_eq!(b.failures(), 0);
            std::fs::remove_dir_all(&b.engine.cache).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
        })
        .await;
    }

    /// Un dosar la care serverul închide mereu conexiunea nu are voie să țină contul pe loc.
    #[tokio::test]
    async fn a_folder_that_kills_the_connection_is_left_alone() {
        local(async {
            let b = crowd(false).await;
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let mut lost = 0;
            loop {
                b.fake.borrow_mut().cut = Some(("SELECT \"Casa\"", false));
                if b.visit(Vec::new()).await.is_ok() {
                    break;
                }
                lost += 1;
                assert!(lost < 4);
            }
            assert_eq!(lost, 2);
            // Nici numărarea lui.
            let b = crowd(false).await;
            for dies in [true, true, false] {
                b.fake.borrow_mut().cut = Some(("STATUS \"Casa\"", false));
                assert_eq!(b.visit(Vec::new()).await.is_err(), dies);
            }
            assert!(b.fake.borrow().cut.is_some());
        })
        .await;
    }

    #[tokio::test]
    async fn a_damaged_message_does_not_stop_the_others() {
        local(async {
            let b = Bench::new(two_mails());
            b.visit(Vec::new()).await.unwrap();
            b.fake.borrow_mut().damaged = vec![20];
            b.fake.borrow_mut().add(20, &[], mail("X <x@x.ro>", "stricat", "x"));
            b.fake.borrow_mut().add(21, &[], mail("X <x@x.ro>", "important", "x"));
            b.fake.borrow_mut().put("Archive", 5, &[], mail("X <x@x.ro>", "arhivat", "x"));
            b.drain();
            b.visit(vec![b.open("Archive")]).await.unwrap();
            assert_eq!(b.subjects(), ["important", "factura", "vechi"]);
            assert_eq!(b.within("Archive").len(), 1);
            assert_eq!(b.announced(), [1]);
            // Utilizatorul află o singură dată, oricâte sincronizări urmează.
            b.fake.borrow_mut().damaged.push(22);
            b.fake.borrow_mut().add(22, &[], mail("X <x@x.ro>", "stricat 2", "x"));
            b.visit(Vec::new()).await.unwrap();
            b.visit(Vec::new()).await.unwrap();
            let told: Vec<_> = b.drain().into_iter().filter(|e| matches!(e, Event::Unreadable(_))).collect();
            assert_eq!(told, [Event::Unreadable(1)]);
            b.fake.borrow_mut().inbox().retain(|m| m.uid != 22);
            b.fake.borrow_mut().damaged.clear();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.list().len(), 4);

            // Message-ID-urile de după trecerea de la versiunea 1: un refuz nu înseamnă că lipsesc.
            let inbox = b.folder("INBOX");
            b.store().forget_ids();
            b.fake.borrow_mut().damaged = vec![10];
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.store().without_ids(inbox).unwrap(), [10]);
        })
        .await;
    }

    #[tokio::test]
    async fn a_server_that_refuses_everything_is_not_flooded() {
        local(async {
            let fake = Fake::new();
            for uid in 1..=300 {
                fake.borrow_mut().add(uid, &[], mail("A <a@x.ro>", &format!("m{uid}"), "x"));
            }
            let b = Bench::new(fake);
            b.visit(Vec::new()).await.unwrap();
            let inbox = b.folder("INBOX");
            for (text, most, good) in [("[OVERQUOTA] Account exceeded command or bandwidth limits", 1, false), ("System Error (Failure)", 18, true)] {
                b.store().forget_ids();
                b.fake.borrow_mut().log.clear();
                b.fake.borrow_mut().refuse = Some(("UID FETCH", text));
                assert_eq!(b.visit(Vec::new()).await.is_ok(), good, "{text}");
                assert_eq!(b.fake.borrow().count("UID FETCH"), most, "{text}");
                assert_eq!(b.store().without_ids(inbox).unwrap().len(), 300, "{text}");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn unanswered_copies_are_not_repeated_forever() {
        local(async {
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().without_move = true;
            b.visit(Vec::new()).await.unwrap();
            let id = b.id("factura");
            b.store().request_move(&[id], Place::Trash, now()).unwrap();
            // Un refuz între ele spune că nu s-a copiat, dar nu șterge îndoiala de dinainte.
            b.fake.borrow_mut().refuse = Some(("UID COPY", "[INUSE] ocupat"));
            for _ in 0..5 {
                b.visit(Vec::new()).await.unwrap();
            }
            b.fake.borrow_mut().refuse = None;
            b.drain();
            b.fake.borrow_mut().lost_copies = 9;
            for good in [false, false, true, true] {
                assert_eq!(b.visit(Vec::new()).await.is_ok(), good);
            }
            assert_eq!(b.failures(), 1);
            assert_eq!(b.fake.borrow().uids("Trash").len(), 2);
            assert_eq!(b.fake.borrow().uids("INBOX"), [10, 12]);
            assert_eq!(b.subjects(), ["factura", "vechi"]);
            assert!(b.fake.borrow_mut().inbox().iter().all(|m| !m.flags.contains("\\Deleted")));
        })
        .await;
    }

    #[tokio::test]
    async fn messages_below_the_window_are_checked_too() {
        local(async {
            let fake = Fake::new();
            let add = |from: u32, to: u32| {
                for uid in from..=to {
                    fake.borrow_mut().add(uid, &[], mail("A <a@x.ro>", &format!("m{uid}"), "x"));
                }
            };
            add(1, 700);
            let b = Bench::new(fake.clone());
            b.visit(Vec::new()).await.unwrap(); // 201..=700
            let inbox = b.folder(INBOX);
            add(701, 720);
            b.visit(Vec::new()).await.unwrap(); // fereastra: 221..=720
            // Pe telefon: 201 și 205 șterse, 206 citit.
            fake.borrow_mut().inbox().retain(|m| m.uid != 201 && m.uid != 205);
            fake.borrow_mut().inbox().iter_mut().find(|m| m.uid == 206).unwrap().flags.insert("\\Seen".into());
            b.visit(Vec::new()).await.unwrap();
            let seen = |uid: u32| b.list().iter().find(|m| m.header.uid == uid).map(|m| m.header.flags.seen);
            assert_eq!([201, 205, 206, 207].map(seen), [None, None, Some(true), Some(false)]);

            // Un mesaj deschis, dar șters de pe server, pleacă din listă fără să se piardă altele.
            let id = b.id("m210");
            fake.borrow_mut().inbox().retain(|m| m.uid != 210);
            fake.borrow_mut().log.clear();
            b.visit(vec![Request::Body(id)]).await.unwrap();
            assert_eq!([209, 210].map(seen), [Some(false), None]);

            // După o pauză lungă golul se umple într-o singură conexiune.
            add(721, 2000);
            fake.borrow_mut().log.clear();
            b.visit(Vec::new()).await.unwrap();
            let mut have: Vec<u32> = b.store().flags(inbox).unwrap().into_keys().collect();
            have.sort_unstable();
            let there: Vec<u32> = fake.borrow().uids("INBOX").into_iter().filter(|uid| *uid > 201).collect();
            assert_eq!(have, there);
            let ranges = || fake.borrow().log.iter().filter(|c| c.starts_with("UID FETCH") && c.ends_with("(UID FLAGS)")).count();
            assert_eq!(ranges(), 1);

            // Un refuz al verificării nu oprește mesajele noi.
            fake.borrow_mut().refuse = Some(("UID FETCH 202:", "[CANNOT] nu"));
            add(3000, 3000);
            b.visit(Vec::new()).await.unwrap();
            assert!(b.store().flags(inbox).unwrap().contains_key(&3000));
            fake.borrow_mut().refuse = None;
            fake.borrow_mut().log.clear();

            // Mesajele noi de pe aceeași conexiune nu repetă verificarea.
            let task = b.start();
            until(|| fake.borrow().count("IDLE") == 1).await;
            let before = ranges();
            for uid in 3001..3004 {
                let idles = fake.borrow().count("IDLE");
                add(uid, uid);
                until(|| b.store().flags(inbox).unwrap().contains_key(&uid)).await;
                until(|| fake.borrow().count("IDLE") > idles).await;
            }
            assert_eq!(ranges(), before);
            task.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn a_short_answer_does_not_delete_mail() {
        local(async {
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().add(14, &[], mail("A <a@x.ro>", "nou", "x"));
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.store().set_body(id, "păstrat").unwrap();
            // Niciun rând, deși sunt trei mesaje; apoi lipsește doar unul.
            b.fake.borrow_mut().skipped = vec![10, 12, 14];
            b.fake.borrow_mut().silent = true;
            b.sync().await.unwrap();
            assert_eq!(b.list().len(), 3);
            b.fake.borrow_mut().silent = false;
            b.fake.borrow_mut().skipped = vec![12];
            b.sync().await.unwrap();
            assert_eq!(b.list().len(), 3);
            // O ștergere adevărată ajunge aici și de la un astfel de server.
            b.fake.borrow_mut().inbox().retain(|m| m.uid != 10);
            b.sync().await.unwrap();
            assert_eq!(b.subjects(), ["nou", "factura"]);
            assert_eq!(b.store().body(id).unwrap().as_deref(), Some("păstrat"));
        })
        .await;
    }

    #[tokio::test]
    async fn a_talkative_server_is_not_flooded() {
        local(async {
            let fake = two_mails();
            fake.borrow_mut().chatter = Some("* 2 EXISTS\r\n");
            let b = Bench::new(fake);
            b.start();
            expect(&b.events, ready).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert!(b.fake.borrow().count("IDLE") <= 3, "{}", b.fake.borrow().count("IDLE"));
            // Între timp cererile nu așteaptă.
            let id = b.id("factura");
            b.engine.ask(b.account.id, Request::Body(id));
            let answer = expect(&b.events, |e| matches!(e, Event::Body(..)));
            tokio::time::timeout(Duration::from_millis(300), answer).await.unwrap();
            // Nici mutările al căror termen vine.
            b.store().request_move(&[id], Place::Archive, now() + 1).unwrap();
            b.engine.ask(b.account.id, Request::Push);
            until(|| !b.fake.borrow().uids("Archive").is_empty()).await;
        })
        .await;
    }

    #[tokio::test]
    async fn keepalive_lines_do_not_postpone_the_refresh() {
        local(async {
            let fake = two_mails();
            fake.borrow_mut().chatter = Some("* OK Still here\r\n");
            let b = Bench::new(fake);
            let mut session = b.session().await;
            session.open(INBOX).await.unwrap();
            let wait = session.wait(Duration::from_millis(300), std::future::pending::<()>(), |_| false);
            let (session, got) = tokio::time::timeout(Duration::from_secs(2), wait).await.unwrap();
            assert!(session.is_ok() && got.is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn a_star_reaches_every_copy() {
        const ALL: &str = "[Gmail]/Toate mesajele";
        local(async {
            let b = Bench::new(gmail());
            b.fake.borrow_mut().put("Clienti", 5, &[], mail("Ana <a@x.ro>", "patru", "x"));
            // Alt mesaj, cu același Message-ID.
            b.fake.borrow_mut().put("Clienti", 6, &[], mail("Ana <a@x.ro>", "patru", "x").replace("Subject: patru", "Subject: cinci"));
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("Clienti"), b.open(ALL)]).await.unwrap();
            let starred = || -> Vec<String> {
                let filter = Filter { scope: Scope::Everywhere, starred: true, ..Default::default() };
                b.store().messages(&filter).unwrap().into_iter().map(|m| m.header.subject).collect()
            };
            // Contul e adăugat ca „Alt furnizor”, apoi ca Gmail.
            for provider in ["other", "gmail"] {
                b.store().set_provider(provider);
                for (on, shown) in [(true, &["patru"][..]), (false, &[])] {
                    let id = b.find(ALL, "patru");
                    b.store().want(&[id], Mark::Flagged, on).unwrap();
                    b.engine.viewed.borrow_mut().clear();
                    b.visit(vec![Request::Push]).await.unwrap();
                    assert_eq!(starred(), shown, "{provider}");
                }
            }
        })
        .await;
    }

    #[tokio::test]
    async fn another_mail_with_the_same_id_stays() {
        local(async {
            let fake = gmail();
            let same = |s: &str| mail("Banca <b@x.ro>", s, "x").replace(&format!("<{s}@x>"), "<const@bank>");
            for (uid, subject) in [(20, "mai"), (21, "iunie")] {
                fake.borrow_mut().put(INBOX, uid, &[], same(subject));
                fake.borrow_mut().put("[Gmail]/Toate mesajele", uid + 60, &[], same(subject));
            }
            let b = Bench::new(fake);
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("[Gmail]/Toate mesajele")]).await.unwrap();
            let (gone, stays) = (b.find(INBOX, "mai"), b.find("[Gmail]/Toate mesajele", "iunie"));
            let inbox = b.find(INBOX, "iunie");
            b.drain();
            b.store().request_move(&[gone], Place::Trash, now()).unwrap();
            b.sync().await.unwrap();
            assert_eq!(b.announced(), [0; 0]);
            assert_eq!(b.find(INBOX, "iunie"), inbox);
            let all: Vec<_> = b.within("[Gmail]/Toate mesajele").iter().map(|m| (m.id, m.header.subject.clone())).collect();
            assert!(all.contains(&(stays, "iunie".into())) && !all.iter().any(|(_, s)| s == "mai"));
        })
        .await;
    }

    #[tokio::test]
    async fn a_move_postponed_for_too_long_comes_back() {
        local(async {
            // Refuzată la mutare, respectiv la deschiderea dosarului din care pleacă.
            for (folder, command) in [(INBOX, "UID MOVE"), ("Archive", "SELECT \"Archive\"")] {
                let b = Bench::new(two_mails());
                b.fake.borrow_mut().put("Archive", 5, &[], mail("X <x@x.ro>", "arhivat", "x"));
                b.visit(vec![]).await.unwrap();
                b.visit(vec![b.open("Archive")]).await.unwrap();
                b.engine.viewed.borrow_mut().clear();
                let id = b.within(folder)[0].id;
                b.store().request_move(&[id], Place::Trash, now()).unwrap();
                b.fake.borrow_mut().refuse = Some((command, "[UNAVAILABLE] Mailbox unavailable"));
                let count = b.within(folder).len();
                b.drain();
                for _ in 0..3 {
                    b.visit(Vec::new()).await.unwrap();
                }
                assert_eq!((b.failures(), b.within(folder).len()), (0, count), "{command}");
                b.store().age_busy();
                b.visit(Vec::new()).await.unwrap();
                assert_eq!((b.failures(), b.within(folder).len()), (1, count + 1), "{command}");
                // O cerere nouă are iar o oră.
                assert_eq!(b.store().request_move(&[id], Place::Trash, now()).unwrap(), 1);
                b.visit(Vec::new()).await.unwrap();
                assert_eq!((b.failures(), b.within(folder).len()), (0, count), "{command}");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn a_message_sent_without_text_does_not_replace_the_saved_one() {
        local(async {
            let long = "rând\r\n".repeat(2000);
            for body in ["BODY[]<0> \"\"", "BODY[] \"\"", "BODY[] NIL", "HEAD"] {
                let b = Bench::new(two_mails()).nothing_ahead();
                b.fake.borrow_mut().inbox()[1].raw.push_str(&long);
                b.sync().await.unwrap();
                let id = b.id("factura");
                b.store().set_body(id, "text vechi").unwrap();
                b.fake.borrow_mut().body = Some(body);
                b.drain();
                b.visit(vec![Request::Body(id), download(&b, id, &[], 1)]).await.expect(body);
                let events = b.drain();
                assert!(events.iter().any(|e| matches!(e, Event::Body(_, Err(MailError::Refused(_))))), "{body}");
                assert!(events.iter().any(|e| matches!(e, Event::Fetched { result: Err(_), .. })), "{body}");
                assert_eq!(b.store().body(id).unwrap().as_deref(), Some("text vechi"), "{body}");
                assert!(b.store().needs_refresh(id).unwrap(), "{body}");
                // Textul cerut separat vine.
                b.fake.borrow_mut().text_apart = true;
                b.visit(vec![Request::Body(id)]).await.unwrap();
                let content = b.store().content(id).unwrap().unwrap();
                assert!(content.text.starts_with("Bună,") && content.text.len() > 10_000 && !content.partial, "{body}");
            }
            // Tăiat pe drum: textul se vede, dar nu trece drept întreg.
            let b = Bench::new(two_mails()).nothing_ahead();
            b.fake.borrow_mut().inbox()[1].raw.push_str(&"rand\r\n".repeat(2000));
            b.sync().await.unwrap();
            let id = b.id("factura");
            b.fake.borrow_mut().body = Some("CUT");
            b.visit(vec![Request::Body(id)]).await.unwrap();
            let content = b.store().content(id).unwrap().unwrap();
            assert!(content.partial && content.text.starts_with("Bună,"));
        })
        .await;
    }

    #[tokio::test]
    async fn refused_logins_are_told_apart() {
        local(async {
            for (text, wrong) in [
                ("[AUTHENTICATIONFAILED] Authentication failed", true),
                ("[SERVERBUG] Internal error occurred", false),
                ("[CONTACTADMIN] x", false),
                ("System Error (Failure)", false),
                ("Backend error", false),
            ] {
                let fake = Fake::new();
                fake.borrow_mut().refuse = Some(("LOGIN", text));
                assert_eq!(connect(&fake).await.err() == Some(MailError::Auth), wrong, "{text}");
                // Aceleași cuvinte la o acțiune nu o repetă la nesfârșit.
                assert!(!MailError::Server(text.into()).is_busy());
            }
            // Un server care închide după primul refuz primește totuși și al doilea nume.
            let fake = Fake::new();
            fake.borrow_mut().strict = true;
            let open = async || {
                let (client, remote) = tokio::io::duplex(1 << 16);
                tokio::task::spawn_local(server(remote, fake.clone()));
                Ok(client)
            };
            let names = ["scurt".to_owned(), "ana".to_owned()];
            assert_eq!(imap::login_each(open, &names, &Proof::Password("secret".into())).await.unwrap().1, "ana");
            assert_eq!(imap::login_each(open, &names, &Proof::Password("alta".into())).await.err(), Some(MailError::Auth));
        })
        .await;
    }

    // --- conectarea prin browser ---

    type Script = Rc<RefCell<oauth::testing::Script>>;

    async fn connect_with(fake: &Shared, names: &[String], proof: &Proof) -> Result<(Session<DuplexStream>, String)> {
        let (client, remote) = tokio::io::duplex(1 << 16);
        tokio::task::spawn_local(server(remote, fake.clone()));
        imap::login(client, names, proof).await
    }

    impl Bench {
        /// Contul de test intră prin browser: în keyring are `r1`, iar serverul primește jetonul `bun`.
        async fn browser(fake: Shared) -> (Self, Script) {
            fake.borrow_mut().token = Some("bun");
            let (mut b, script) = (Self::new(fake), Script::default());
            Rc::get_mut(&mut b.engine).unwrap().web = Web::Fake(script.clone());
            let gmail = NewAccount { email: "eu@gmail.com".into(), provider: Provider::Gmail, login: Login::Browser, ..b.account.settings.clone() };
            let id = b.store().add_account(&gmail).unwrap();
            let account = b.store().account(id).unwrap().unwrap();
            b.account = account;
            b.engine.secrets.set("eu@gmail.com", "r1").await.unwrap();
            (b, script)
        }

        /// Sarcina contului, cu dovada luată de motor.
        fn start_real(&self) {
            let (requests, rx) = async_channel::unbounded();
            let (engine, fake, id) = (self.engine.clone(), self.fake.clone(), self.account.id);
            let task = tokio::task::spawn_local(async move {
                let connect = async || {
                    let logged = engine.log_in(id, async |_: &NewAccount, names: &[String], proof: &Proof| connect_with(&fake, names, proof).await);
                    Ok(logged.await?.0)
                };
                engine.keep_connected(id, rx, connect).await;
            });
            self.engine.workers.borrow_mut().insert(id, Worker { requests, task: task.abort_handle() });
        }

        async fn token(&self) -> Result<String> {
            self.engine.proof(self.account.id).await.map(|(_, proof)| match proof {
                Proof::Token(token) => token,
                Proof::Password(_) => panic!("parolă"),
            })
        }

        async fn secret(&self, email: &str) -> Option<String> {
            self.engine.secrets.get(email).await.ok()
        }
    }

    #[tokio::test]
    async fn a_token_is_renewed_only_when_needed() {
        local(async {
            let (b, script) = Bench::browser(two_mails()).await;
            script.borrow_mut().give("bun", "r2");
            // IMAP și o trimitere, deodată: o singură cerere, iar jetonul nou de reînnoire rămâne.
            let (one, two) = tokio::join!(b.token(), b.token());
            assert_eq!((one, two), (Ok("bun".into()), Ok("bun".into())));
            assert_eq!((script.borrow().asked.len(), script.borrow().sent(0, "refresh_token")), (1, "r1"));
            assert_eq!(b.secret("eu@gmail.com").await.as_deref(), Some("r2"));
            // Expirat.
            b.engine.slot(b.account.id).lock().await.as_mut().unwrap().until = now();
            script.borrow_mut().give("altul", "");
            assert_eq!(b.token().await, Ok("altul".into()));
            assert_eq!(script.borrow().sent(1, "refresh_token"), "r2");
            assert_eq!(b.secret("eu@gmail.com").await.as_deref(), Some("r2"));
            // Fără secret, contul cere o conectare, nu o parolă.
            b.engine.secrets.delete("eu@gmail.com").await.unwrap();
            b.engine.tokens.borrow_mut().clear();
            assert_eq!(b.token().await, Err(MailError::SignIn));
        })
        .await;
    }

    #[tokio::test]
    async fn a_refused_token_is_changed_once() {
        local(async {
            let (b, script) = Bench::browser(two_mails()).await;
            *b.engine.slot(b.account.id).lock().await = Some(Token { access: "vechi".into(), until: now() + 900 });
            script.borrow_mut().give("bun", "");
            b.start_real();
            expect(&b.events, ready).await;
            assert_eq!((b.fake.borrow().count("AUTHENTICATE XOAUTH2"), b.fake.borrow().count("LOGIN")), (2, 0));
            assert_eq!(script.borrow().asked.len(), 1);
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_sign_in_waits_for_the_user() {
        local(async {
            let (b, script) = Bench::browser(two_mails()).await;
            for _ in 0..3 {
                script.borrow_mut().refuse(400, "invalid_grant");
            }
            b.start_real();
            tokio::time::sleep(Duration::from_secs(60)).await;
            assert!(b.drain().contains(&Event::State(b.account.id, State::Failed(MailError::SignIn))));
            b.engine.ask_all(|| Request::Reconnect);
            tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
            assert_eq!(script.borrow().asked.len(), 3);
            assert!(b.fake.borrow().log.is_empty());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_mailbox_is_not_a_wrong_password() {
        const TEXT: &str = "User is authenticated but not connected.";
        for command in ["AUTHENTICATE", "LIST", "SELECT"] {
            local(async {
                let (b, script) = Bench::browser(two_mails()).await;
                script.borrow_mut().give("bun", "");
                b.fake.borrow_mut().refuse = Some((command, TEXT));
                b.start_real();
                tokio::time::sleep(Duration::from_secs(1)).await;
                let failure = Event::State(b.account.id, State::Failed(MailError::NotConnected));
                assert!(b.drain().contains(&failure), "{command}");
                // Se reia singur, cu același jeton.
                b.fake.borrow_mut().refuse = None;
                tokio::time::sleep(Duration::from_secs(10)).await;
                assert!(b.drain().iter().any(ready), "{command}");
                assert_eq!(script.borrow().asked.len(), 1);
            })
            .await;
        }
    }

    fn outlook(email: &str) -> NewAccount {
        let known = Bench::new(Fake::new()).account.settings;
        NewAccount { email: email.into(), provider: Provider::Outlook, login: Login::Browser, ..known }
    }

    /// Browserul: acceptă pagina cerută de motor.
    async fn accept(b: &Bench) {
        let Event::Browse(page) = expect(&b.events, |e| matches!(e, Event::Browse(_))).await else { unreachable!() };
        assert!(oauth::testing::browse(&page, "code=cod").await.starts_with("HTTP/1.1 200"));
    }

    #[tokio::test]
    async fn an_account_is_added_through_the_browser() {
        local(async {
            let (b, script) = Bench::browser(two_mails()).await;
            let fake = b.fake.clone();
            let connect = async |_: &NewAccount, names: &[String], proof: &Proof| connect_with(&fake, names, proof).await;
            let new = outlook("ana@outlook.com");
            script.borrow_mut().give("bun", "r9");
            let (added, ()) = tokio::join!(b.engine.add_account(new.clone(), "", connect), accept(&b));
            let added = added.unwrap();
            assert_eq!((added.settings.login, added.settings.username.as_str()), (Login::Browser, "ana@outlook.com"));
            assert_eq!(b.secret("ana@outlook.com").await.as_deref(), Some("r9"));
            // Jetonul de acum e bun și pentru prima sincronizare.
            assert!(matches!(b.engine.proof(added.id).await, Ok((_, Proof::Token(t))) if t == "bun"));
            assert_eq!(script.borrow().asked.len(), 1);
            assert_eq!(b.engine.add_account(new, "", connect).await.err(), Some(MailError::Duplicate));

            // IMAP oprit în Outlook.com se vede abia după conectare; nu rămâne nimic salvat.
            b.fake.borrow_mut().refuse = Some(("SELECT", "User is authenticated but not connected."));
            script.borrow_mut().give("bun", "r9");
            let (added, ()) = tokio::join!(b.engine.add_account(outlook("ion@outlook.com"), "", connect), accept(&b));
            assert_eq!(added.err(), Some(MailError::NotConnected));
            assert_eq!((b.secret("ion@outlook.com").await, b.store().has_account("ion@outlook.com")), (None, Ok(false)));
            // Ștergerea ia și jetoanele.
            b.engine.remove_account(added_id(&b, "ana@outlook.com")).await.unwrap();
            assert_eq!(b.secret("ana@outlook.com").await, None);
        })
        .await;
    }

    fn added_id(b: &Bench, email: &str) -> i64 {
        b.store().accounts().unwrap().iter().find(|a| a.settings.email == email).unwrap().id
    }

    #[tokio::test]
    async fn an_abandoned_sign_in_leaves_nothing() {
        local(async {
            let (b, script) = Bench::browser(two_mails()).await;
            let add = |email: &str| b.engine.obey(Command::AddAccount { settings: outlook(email), password: String::new() });
            add("ana@outlook.com");
            let Event::Browse(page) = expect(&b.events, |e| matches!(e, Event::Browse(_))).await else { unreachable!() };
            b.engine.obey(Command::CancelSignIn);
            tokio::time::sleep(Duration::from_millis(50)).await;
            // Nimeni nu mai ascultă după răspuns.
            let port = page.split("localhost%3A").nth(1).unwrap().split('&').next().unwrap().parse().unwrap();
            assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());
            // O conectare nouă o oprește pe cea dinainte.
            add("ion@outlook.com");
            expect(&b.events, |e| matches!(e, Event::Browse(_))).await;
            add("dan@outlook.com");
            expect(&b.events, |e| matches!(e, Event::Browse(_))).await;
            b.engine.obey(Command::CancelSignIn);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(b.drain(), []);
            assert_eq!(b.store().accounts().unwrap().len(), 2);
            assert!(script.borrow().asked.is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn the_same_address_added_twice_keeps_its_secret() {
        local(async {
            let (b, script) = Bench::browser(two_mails()).await;
            let fake = b.fake.clone();
            let connect = async |_: &NewAccount, names: &[String], proof: &Proof| {
                let names = if matches!(proof, Proof::Password(_)) { vec!["ana".to_owned()] } else { names.to_vec() };
                connect_with(&fake, &names, proof).await
            };
            let browser = NewAccount { email: "ana@gmail.com".into(), provider: Provider::Gmail, ..outlook("x@y.z") };
            let password = NewAccount { login: Login::Password, ..browser.clone() };
            script.borrow_mut().give("bun", "refresh-jeton");
            // Parola e acceptată cât utilizatorul e încă în browser.
            let page = async {
                let Event::Browse(page) = expect(&b.events, |e| matches!(e, Event::Browse(_))).await else { unreachable!() };
                b.engine.add_account(password, "secret", connect).await.unwrap();
                oauth::testing::browse(&page.replace("127.0.0.1", "localhost"), "code=cod").await;
            };
            let (second, ()) = tokio::join!(b.engine.add_account(browser, "", connect), page);
            assert_eq!(second.err(), Some(MailError::Duplicate));
            assert_eq!(b.secret("ana@gmail.com").await.as_deref(), Some("secret"));
        })
        .await;
    }

    #[tokio::test]
    async fn an_abandoned_password_check_says_nothing() {
        local(async {
            let b = Bench::new(two_mails());
            // Un server care acceptă conexiunea și tace.
            let silent = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = silent.local_addr().unwrap().port();
            let settings = NewAccount { email: "ana@tacut.example".into(), imap_host: "127.0.0.1".into(), imap_port: port, ..b.account.settings.clone() };
            b.engine.obey(Command::AddAccount { settings, password: "x".into() });
            let (mut open, _) = silent.accept().await.unwrap();
            b.engine.obey(Command::CancelSignIn);
            // Conexiunea se închide, iar fereastra următoare nu primește un răspuns care nu e al ei.
            let mut rest = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), tokio::io::AsyncReadExt::read_to_end(&mut open, &mut rest)).await.unwrap().unwrap();
            assert_eq!(b.drain(), []);
        })
        .await;
    }

    #[tokio::test]
    async fn a_password_account_moves_to_the_browser_and_back() {
        local(async {
            let (b, script) = Bench::browser(two_mails()).await;
            let id = b.account.id;
            b.store().set_login(id, Login::Password).unwrap();
            b.engine.secrets.set("eu@gmail.com", "parola veche").await.unwrap();
            b.fake.borrow_mut().refuse = Some(("LOGIN", "[AUTHENTICATIONFAILED] nu"));
            b.start_real();
            expect(&b.events, |e| *e == Event::State(id, State::Failed(MailError::Auth))).await;
            let fake = b.fake.clone();
            let connect = async |_: &NewAccount, names: &[String], proof: &Proof| connect_with(&fake, names, proof).await;
            script.borrow_mut().give("bun", "r5");
            let (renewed, ()) = tokio::join!(b.engine.renew_account(id, Login::Browser, "", connect), accept(&b));
            assert_eq!(renewed, Ok(()));
            b.engine.ask(id, Request::Refresh);
            expect(&b.events, ready).await;
            assert_eq!((b.fake.borrow().count("LOGIN"), script.borrow().asked.len()), (1, 1));
            assert_eq!(b.secret("eu@gmail.com").await.as_deref(), Some("r5"));

            // Și înapoi; jetonul nu mai e folosit.
            b.fake.borrow_mut().refuse = None;
            assert_eq!(b.engine.renew_account(id, Login::Password, "gresit", connect).await, Err(MailError::Auth));
            assert_eq!(b.token().await, Ok("bun".into()));
            b.engine.renew_account(id, Login::Password, "sec ret", connect).await.unwrap();
            assert!(matches!(b.engine.proof(id).await, Ok((_, Proof::Password(p))) if p == "secret"));
        })
        .await;
    }

    #[test]
    fn a_refused_sending_says_why() {
        let (password, token) = (Proof::Password(String::new()), Proof::Token(String::new()));
        let refused = |text: &str| SendError::Auth(text.into());
        assert!(describe(&refused("535 5.7.8 nu"), &password).contains("parola"));
        let text = describe(&refused("535 5.7.3 nu"), &token);
        assert!(text.contains("535 5.7.3 nu") && !text.contains("parola"));
        let text = "535 5.7.139 Authentication unsuccessful, SmtpClientAuthentication is disabled for the Tenant.";
        assert!(describe(&refused(text), &token).contains("administratorului"));
    }

    #[tokio::test]
    async fn removing_an_account_removes_opened_files() {
        local(async {
            let b = Bench::new(two_mails());
            let folder = b.engine.cache.join("x");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("a.pdf"), "x").unwrap();
            b.engine.remove_account(b.account.id).await.unwrap();
            assert_eq!(std::fs::read_dir(&b.engine.cache).unwrap().count(), 0);
            std::fs::remove_dir(&b.engine.cache).unwrap();
        })
        .await;
    }

    #[test]
    fn size_limit_speaks_about_files() {
        let text = describe(&SendError::TooLarge { limit: Some(28_319_744) }, &Proof::Password(String::new()));
        assert!(text.contains("cel mult 20 MB"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn slow_upload_of_the_sent_copy_is_not_cut() {
        local(async {
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().slow_append = Some(125_000);
            let mut raw = b"Subject: mare\r\n\r\n".to_vec();
            raw.resize(20_000_000, b'x');
            let mut session = b.session().await;
            let at = tokio::time::Instant::now();
            assert_eq!(session.append("Sent", &raw).await, Ok(()));
            assert!(at.elapsed() > Duration::from_secs(150), "{:?}", at.elapsed());
            assert_eq!(b.fake.borrow().folders["Sent"].len(), 1);
            // Un server care nu mai citește deloc nu ține contul pe loc.
            b.fake.borrow_mut().slow_append = Some(1);
            let at = tokio::time::Instant::now();
            assert_eq!(session.append("Sent", &raw).await, Err(MailError::Network));
            assert!(at.elapsed() < Duration::from_secs(300), "{:?}", at.elapsed());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_session_ended_by_the_server_is_not_a_failure() {
        local(async {
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().bye_after = Some(Duration::from_secs(200));
            b.start();
            tokio::time::sleep(Duration::from_secs(230)).await;
            assert_eq!(b.fake.borrow().count("LOGIN"), 2);
            let states: Vec<_> = b.drain().into_iter().filter(|e| matches!(e, Event::State(..))).collect();
            assert!(!states.iter().any(failed) && states.last().is_some_and(ready), "{states:?}");
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_password_is_tried_again_only_twice() {
        local(async {
            let b = Bench::new(two_mails());
            b.fake.borrow_mut().refuse = Some(("LOGIN", "[AUTHENTICATIONFAILED] x"));
            b.start();
            tokio::time::sleep(Duration::from_secs(60)).await;
            b.engine.ask_all(|| Request::Reconnect);
            tokio::time::sleep(Duration::from_secs(24 * 3600)).await;
            assert_eq!(b.fake.borrow().count("LOGIN"), 3);

            let b = Bench::new(two_mails());
            b.fake.borrow_mut().refuse = Some(("LOGIN", "[AUTHENTICATIONFAILED] x"));
            b.start();
            tokio::time::sleep(Duration::from_secs(60)).await;
            b.fake.borrow_mut().refuse = None;
            tokio::time::sleep(Duration::from_secs(900)).await;
            assert!(b.drain().iter().rfind(|e| matches!(e, Event::State(..))).is_some_and(ready));
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_hour_with_a_talkative_server() {
        for (line, least, most) in [("* 2 EXISTS\r\n", 55, 80), ("* OK Still here\r\n", 12, 13)] {
            local(async {
                let b = Bench::new(two_mails());
                b.fake.borrow_mut().chatter = Some(line);
                b.start();
                tokio::time::sleep(Duration::from_secs(3600)).await;
                let selects = b.fake.borrow().count("SELECT");
                assert!((least..=most).contains(&selects), "{line}: {selects}");
            })
            .await;
        }
    }

    // --- rândul de sub subiect ---

    /// 200 de mesaje în Inbox, dintre care se văd 60, și mai multe dosare cu aceleași uid-uri.
    fn long_inbox() -> Shared {
        let fake = Fake::new();
        for uid in 1..=200 {
            fake.borrow_mut().add(uid, &[], mail("Ana <a@x.ro>", &format!("m{uid}"), &format!("rândul {uid}")));
            fake.borrow_mut().put("Casa", uid, &[], mail("Ana <a@x.ro>", &format!("c{uid}"), &format!("acasă {uid}")));
        }
        fake.borrow_mut().next_uid = 5000;
        fake.borrow_mut().in_order = true;
        fake
    }

    impl Bench {
        fn line(&self, folder: &str, subject: &str) -> String {
            self.within(folder).iter().find(|m| m.header.subject == subject).expect(subject).preview.clone()
        }

        fn shown(&self, folder: &str) -> usize {
            self.within(folder).iter().filter(|m| !m.preview.is_empty()).count()
        }

        /// Nimic nu s-a citit, nu s-a schimbat și nu s-a cerut din alt dosar.
        fn untouched(&self) {
            let fake = self.fake.borrow();
            assert_eq!(fake.wrong, [""; 0]);
            assert!(fake.folders.values().flatten().all(|m| m.flags.is_empty()));
            assert_eq!(fake.count("UID STORE") + fake.count("UID MOVE") + fake.count("UID COPY"), 0);
        }
    }

    #[tokio::test]
    async fn lines_come_for_the_newest_and_the_new() {
        local(async {
            let b = Bench::new(long_inbox()).nothing_ahead();
            b.fake.borrow_mut().put("Casa", 300, &[], "Subject: html\r\nContent-Type: text/html\r\n\r\n<style>p{color:red}</style><p>Doar <b>text</b></p>".into());
            b.fake.borrow_mut().put("Casa", 301, &[], "Subject: cod\r\nContent-Type: text/html\r\n\r\n<style>p{color:red}".into());
            b.visit(Vec::new()).await.unwrap();
            assert_eq!((b.shown("INBOX"), b.line("INBOX", "m200"), b.line("INBOX", "m1")), (60, "rândul 200".into(), String::new()));
            assert_eq!(b.fake.borrow().glimpses().len(), 6);
            // Doar rândul, nu și conținutul.
            let newest = b.id("m200");
            assert_eq!(b.store().content(newest).unwrap(), None);
            // A doua oară nu se mai cere nimic, nici pentru cel fără text.
            b.visit(vec![b.open("Casa")]).await.unwrap();
            assert_eq!((b.line("Casa", "html"), b.line("Casa", "cod"), b.shown("Casa")), ("Doar text".into(), String::new(), 59));
            let asked = b.fake.borrow().glimpses().len();
            assert_eq!(asked, 12);
            b.visit(vec![b.open("Casa")]).await.unwrap();
            assert_eq!(b.fake.borrow().glimpses().len(), asked);

            // Toate cele sosite acum, oricâte ar fi, dar nu cele de dinainte.
            for uid in 1001..=1080 {
                b.fake.borrow_mut().add(uid, &[], mail("Ana <a@x.ro>", &format!("n{uid}"), "nou"));
            }
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.shown("INBOX"), 140);
            // Rândurile cerute de listă, din mai multe dosare deodată.
            let wanted = [b.find("INBOX", "m5"), b.find("Casa", "c5"), b.find("INBOX", "m6"), -7];
            b.visit(vec![Request::Previews(wanted.to_vec())]).await.unwrap();
            assert_eq!([b.line("INBOX", "m5"), b.line("Casa", "c5"), b.line("INBOX", "m6")], ["rândul 5", "acasă 5", "rândul 6"]);
            b.untouched();
        })
        .await;
    }

    /// Cât timp așteaptă o cerere a utilizatorului, serverului nu i se cere niciun rând.
    #[tokio::test]
    async fn lines_wait_for_everyone_else() {
        local(async {
            let b = Bench::new(long_inbox()).nothing_ahead();
            b.fake.borrow_mut().put("Casa", 500, &[], with_files(&[57]));
            b.fake.borrow_mut().put("Casa", 501, &[], mail("Ana <a@x.ro>", "nedeschis", "x"));
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let files = b.find("Casa", "fișiere");
            let unopened = b.find("Casa", "nedeschis"); // cel deschis deja nu se mai cere serverului
            let old: Vec<i64> = (1..=60).map(|uid| b.find("INBOX", &format!("m{uid}"))).collect();
            let moved = b.find("INBOX", "m70");

            // Cerute primele, dar aduse după tot ce urmează.
            b.fake.borrow_mut().log.clear();
            b.visit(vec![Request::Previews(old), Request::Body(files), download(&b, files, &[], 1), b.open("Archive")]).await.unwrap();
            let log = b.fake.borrow().log.clone();
            let first = log.iter().position(|c| is_glimpse(c)).unwrap();
            for wanted in ["UID FETCH 500 (UID RFC822.SIZE BODY", "UID FETCH 500 (UID BODY.PEEK[]", "SELECT \"Archive\""] {
                assert!(log.iter().rposition(|c| c.starts_with(wanted)).unwrap() < first, "{wanted}");
            }
            assert_eq!(b.shown("INBOX"), 120);

            // Cererile sosite chiar în timpul unui rând trec înaintea următorului. La fel o mutare
            // ajunsă la termen și un mesaj nou.
            for case in ["cereri", "mutare", "mesaj nou"] {
                let old: Vec<i64> = b.within("INBOX").iter().filter(|m| m.preview.is_empty()).take(25).map(|m| m.id).collect();
                assert_eq!(old.len(), 25);
                let (requests, rx) = async_channel::unbounded();
                requests.try_send(Request::Previews(old.clone())).unwrap();
                let (engine, fake, send) = (b.engine.clone(), b.fake.clone(), requests.clone());
                let folder = b.open("Casa");
                let then = move || match case {
                    "cereri" => {
                        send.try_send(Request::Body(unopened)).unwrap();
                        send.try_send(folder).unwrap();
                    }
                    "mutare" => {
                        engine.store.borrow_mut().request_move(&[moved], Place::Archive, now()).unwrap();
                    }
                    _ => fake.borrow_mut().add(7000, &[], mail("Ana <a@x.ro>", "sosit", "tocmai")),
                };
                b.fake.borrow_mut().log.clear();
                b.fake.borrow_mut().at_glimpse = Some(Box::new(then));
                let idle = b.fake.borrow().count("IDLE");
                let session = b.session().await;
                tokio::select! {
                    end = b.engine.serve(session, b.account.id, &rx) => panic!("{:?}", end.map(|_| ())),
                    () = until(|| b.fake.borrow().count("IDLE") > idle) => {}
                }
                let log = b.fake.borrow().log.clone();
                let lines: Vec<usize> = (0..log.len()).filter(|i| is_glimpse(&log[*i])).collect();
                assert!(lines.len() >= 3, "{case}: {log:?}");
                let served = match case {
                    "cereri" => log.iter().rposition(|c| c.starts_with("UID FETCH 501 (UID RFC822.SIZE BODY")).unwrap()
                        .max(log.iter().position(|c| c == "SELECT \"Casa\"").unwrap()),
                    "mutare" => log.iter().position(|c| c.starts_with("UID MOVE 70 ")).unwrap(),
                    _ => log.iter().position(|c| c.starts_with("UID FETCH 7000 (UID FLAGS")).unwrap(),
                };
                assert!(lines[0] < served && served < lines[1], "{case}: {log:?}");
                assert!(b.within("INBOX").iter().filter(|m| old.contains(&m.id)).all(|m| !m.preview.is_empty()), "{case}");
            }
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
            assert!(b.fake.borrow().folders.values().flatten().all(|m| !m.flags.contains("\\Seen")));
            let _ = std::fs::remove_dir_all(&b.engine.cache);
        })
        .await;
    }

    #[tokio::test]
    async fn lines_come_from_their_own_folder() {
        local(async {
            // Aceleași uid-uri peste tot: din dosarul greșit ar veni textul altui mesaj.
            let b = crowd(false).await;
            for folder in PLACES {
                assert!(b.within(folder).iter().all(|m| m.preview == folder), "{folder}");
            }
            b.untouched();

            // Renumerotat între timp: rândul cerut pentru mesajul vechi nu ajunge la altul.
            let b = Bench::new(long_inbox());
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let old: Vec<i64> = (1..=60).map(|uid| b.find("Casa", &format!("c{uid}"))).collect();
            b.fake.borrow_mut().validities.insert("Casa".into(), 5);
            for m in b.fake.borrow_mut().folders.get_mut("Casa").unwrap() {
                m.uid = 201 - m.uid;
            }
            b.visit(vec![Request::Previews(old)]).await.unwrap();
            for m in b.within("Casa").iter().filter(|m| !m.preview.is_empty()) {
                assert_eq!(m.preview.strip_prefix("acasă "), m.header.subject.strip_prefix('c'));
            }
            assert_eq!(b.shown("Casa"), 60);
            b.untouched();
        })
        .await;
    }

    #[tokio::test]
    async fn a_broken_message_cannot_make_lines_loop() {
        local(async {
            // Unul care face serverul să închidă conexiunea: de două ori, apoi niciodată.
            let b = Bench::new(long_inbox()).nothing_ahead();
            b.fake.borrow_mut().deadly = vec![195];
            let mut lost = 0;
            while b.visit(Vec::new()).await.is_err() {
                lost += 1;
                assert!(lost < 5);
            }
            let times = |b: &Bench, uid: u32| b.fake.borrow().glimpses().iter().filter(|uids| uids.contains(&uid)).count();
            assert_eq!((lost, times(&b, 195), b.shown("INBOX")), (2, 2, 59));
            // Nici după repornire și nici cerut de listă.
            b.engine.blind.borrow_mut().clear();
            b.visit(vec![Request::Previews(vec![b.id("m195")])]).await.unwrap();
            assert_eq!(times(&b, 195), 2);
            // Deschis de utilizator, își primește rândul din conținut.
            b.visit(vec![Request::Body(b.id("m195"))]).await.unwrap();
            assert_eq!(b.line("INBOX", "m195"), "rândul 195");

            // Unul refuzat nu le oprește pe celelalte.
            let b = Bench::new(long_inbox()).nothing_ahead();
            b.visit(Vec::new()).await.unwrap();
            b.fake.borrow_mut().damaged = vec![30];
            let old: Vec<i64> = (21..=60).map(|uid| b.find("INBOX", &format!("m{uid}"))).collect();
            b.visit(vec![Request::Previews(old)]).await.unwrap();
            assert_eq!((times(&b, 30), b.shown("INBOX")), (2, 99));

            // Un server care nu suportă deloc cererea: contul merge, fără rânduri.
            let b = Bench::new(long_inbox()).nothing_ahead();
            b.fake.borrow_mut().deadly = (1..=200).collect();
            let mut lost = 0;
            while b.visit(Vec::new()).await.is_err() {
                lost += 1;
                assert!(lost < 9);
            }
            assert_eq!(lost, usize::from(GLIMPSE_FAILURES));
            let asked = b.fake.borrow().glimpses().len();
            b.fake.borrow_mut().add(900, &[], mail("Ana <a@x.ro>", "nou", "x"));
            b.visit(vec![Request::Previews(vec![b.id("m3")])]).await.unwrap();
            assert_eq!((b.fake.borrow().glimpses().len(), b.announced()), (asked, vec![1]));

            // Unul care refuză tot, care nu trimite nimic sau care trimite text gol.
            for case in ["refuză", "tace", "gol"] {
                let b = Bench::new(long_inbox()).nothing_ahead();
                match case {
                    "refuză" => b.fake.borrow_mut().damaged = (150..=200).collect(),
                    _ => b.fake.borrow_mut().body = Some("BODY[] NIL"),
                }
                if case == "refuză" {
                    // Antetele au venit înainte ca mesajele să se strice.
                    b.fake.borrow_mut().damaged.clear();
                    let fake = b.fake.clone();
                    b.fake.borrow_mut().at_glimpse = Some(Box::new(move || fake.borrow_mut().damaged = (1..=200).collect()));
                }
                if case == "tace" {
                    let fake = b.fake.clone();
                    b.fake.borrow_mut().at_glimpse = Some(Box::new(move || fake.borrow_mut().silent = true));
                }
                b.visit(Vec::new()).await.unwrap();
                assert_eq!(b.fake.borrow().glimpses().len(), usize::from(GLIMPSE_FAILURES), "{case}");
                assert_eq!((b.shown("INBOX"), b.failures()), (0, 0), "{case}");
            }

            // Un server ocupat nu e vina mesajelor: rândurile vin mai târziu.
            let b = Bench::new(long_inbox()).nothing_ahead();
            for n in 0..6 {
                let fake = b.fake.clone();
                b.fake.borrow_mut().fault = None;
                b.fake.borrow_mut().at_glimpse = Some(Box::new(move || fake.borrow_mut().damaged.clear()));
                b.fake.borrow_mut().refuse = Some(("UID FETCH 191:200 (UID BODY.PEEK[HEADER.FIELDS (CONTENT-TYPE", "[UNAVAILABLE] mai târziu"));
                b.visit(Vec::new()).await.unwrap();
                assert_eq!((b.fake.borrow().glimpses().len(), b.shown("INBOX")), (n + 1, 0), "{n}");
            }
            b.fake.borrow_mut().refuse = None;
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.shown("INBOX"), 60);
        })
        .await;
    }

    /// Orice comandă ar cădea, la sfârșit toate rândurile sunt la locul lor, iar nimic altceva nu
    /// s-a schimbat.
    #[tokio::test]
    async fn interrupted_lines_leave_nothing_behind() {
        let mut cases = 0;
        for fault in [Fault::CutBefore, Fault::CutAfter, Fault::Refused, Fault::Busy] {
            for n in 0.. {
                let fired = local(async {
                    let b = Bench::new(Fake::new());
                    for folder in PLACES {
                        for uid in 10..=24 {
                            b.fake.borrow_mut().put(folder, uid, &[], mail("Ana <a@x.ro>", &format!("{folder}-{uid}"), &format!("{folder} {uid}")));
                        }
                    }
                    b.sync().await.unwrap(); // antetele, fără rânduri
                    let _ = b.session().await.folders().await.map(|f| b.store().set_folders(b.account.id, &f.all));
                    b.fake.borrow_mut().fault = Some((n, fault));
                    let first = b.visit(vec![b.open("Casa")]).await;
                    let fired = b.fake.borrow_mut().fault.take().is_none();
                    if matches!(fault, Fault::CutBefore | Fault::CutAfter) {
                        assert_eq!(first.is_err(), fired, "{fault:?} {n}");
                    }
                    b.visit(vec![b.open("Casa")]).await.unwrap();
                    b.visit(vec![b.open("Casa")]).await.unwrap();
                    for folder in ["INBOX", "Casa"] {
                        let list = b.within(folder);
                        assert_eq!(list.len(), 15);
                        for m in list {
                            assert_eq!(m.preview, format!("{folder} {}", m.header.uid), "{fault:?} {n}");
                        }
                    }
                    assert_eq!(b.failures(), 0, "{fault:?} {n}");
                    b.untouched();
                    fired
                })
                .await;
                if !fired {
                    assert!(n > 8);
                    break;
                }
                cases += 1;
            }
        }
        assert!(cases > 35, "{cases}");
    }

    // --- amânare, dosare, sursa mesajului ---

    #[tokio::test]
    async fn snoozed_mail_wakes_on_time() {
        local(async {
            let b = crowd(false).await;
            // Una a trecut cât aplicația era închisă, una vine imediat, una mult mai târziu.
            let ids = [b.find("INBOX", "INBOX-10"), b.find("Casa", "Casa-11"), b.find("INBOX", "INBOX-12")];
            b.store().snooze(&ids[..1], now() - 500).unwrap();
            b.store().snooze(&ids[2..], now() + 5000).unwrap();
            let engine = b.engine.clone();
            tokio::task::spawn_local(async move { engine.keep_snoozes().await });
            let subjects = |e: Event| match e {
                Event::Awake(list) => list.into_iter().map(|m| m.header.subject).collect::<Vec<_>>(),
                _ => unreachable!(),
            };
            let awake = |e: &Event| matches!(e, Event::Awake(_));
            assert_eq!(subjects(expect(&b.events, awake).await), ["INBOX-10"]);
            let back = |m: &Message| (m.header.uid, m.snoozed.is_some());
            assert_eq!(b.list().iter().map(back).collect::<HashSet<_>>(), HashSet::from([(10, true), (11, false)]));
            // Amânarea nouă află motorul prin Push, fără nicio conexiune.
            b.store().snooze(&ids[1..2], now() + 1).unwrap();
            b.engine.obey(Command::Push);
            assert_eq!(b.within("Casa").len(), 2);
            assert_eq!(subjects(expect(&b.events, awake).await), ["Casa-11"]);
            assert_eq!(b.within("Casa").len(), 3);
            assert_eq!(b.store().snoozed_count().unwrap(), 1);

            // Plecat de pe server în altă parte: amânarea se termină fără zgomot.
            b.fake.borrow_mut().inbox().retain(|m| m.uid != 12);
            tokio::task::yield_now().await;
            b.drain();
            b.sync().await.unwrap();
            assert_eq!(b.store().next_awake().unwrap(), None);
            assert_eq!(b.store().snoozed_count().unwrap(), 0);
            assert!(!b.drain().iter().any(awake));
        })
        .await;
    }

    /// Cât așteaptă mutarea, mesajul nu mai e urmărit; refuzată, trebuie să se întoarcă la ora lui.
    #[tokio::test]
    async fn snoozed_mail_wakes_after_a_refused_move() {
        for folder in ["INBOX", "Casa"] {
            local(async {
                let b = crowd(false).await;
                let id = b.find(folder, &format!("{folder}-10"));
                b.store().snooze(&[id], now() + 2).unwrap();
                b.store().request_move(&[id], Place::Archive, now()).unwrap();
                b.fake.borrow_mut().refuse = Some(("UID MOVE", "[NOPERM] nu ai voie"));
                let engine = b.engine.clone();
                tokio::task::spawn_local(async move { engine.keep_snoozes().await });
                tokio::task::yield_now().await; // nu vede nimic de urmărit
                assert_eq!(b.store().next_awake().unwrap(), None);
                b.drain();
                b.visit(Vec::new()).await.unwrap();
                assert!(b.store().next_awake().unwrap().is_some(), "{folder}");
                expect(&b.events, |e| matches!(e, Event::ActionFailed(_))).await;
                expect(&b.events, |e| matches!(e, Event::Awake(list) if list.len() == 1 && list[0].id == id)).await;
                assert_eq!(b.store().snoozed_count().unwrap(), 0);
            })
            .await;
        }
    }

    /// Ca la pornirea aplicației, dar fără parolă, deci fără nicio conexiune.
    #[tokio::test]
    async fn snoozed_mail_wakes_at_startup_and_offline() {
        local(async {
            let b = crowd(false).await;
            let id = b.find("INBOX", "INBOX-10");
            b.store().snooze(&[id], now() - 500).unwrap();
            let (commands, received) = async_channel::unbounded();
            tokio::task::spawn_local(b.engine.clone().run(received));
            let awake = |e: &Event| matches!(e, Event::Awake(list) if list.len() == 1 && list[0].id == id);
            expect(&b.events, awake).await;
            b.store().snooze(&[id], now() + 1).unwrap();
            commands.try_send(Command::Push).unwrap();
            expect(&b.events, awake).await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_label_ends_the_snooze() {
        const ALL: &str = "[Gmail]/Toate mesajele";
        local(async {
            let b = Bench::new(gmail());
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open(ALL)]).await.unwrap();
            let id = b.find(ALL, "patru");
            b.store().snooze(&[id], now() + 5000).unwrap();
            assert_eq!(b.store().request_move(&[id], Place::Inbox, now()).unwrap(), 1);
            b.visit(Vec::new()).await.unwrap();
            assert!(b.subjects().contains(&"patru".to_owned()) && b.within(ALL).len() == 4);
            assert_eq!(b.store().snoozed_count().unwrap(), 0);
        })
        .await;
    }

    #[tokio::test]
    async fn new_folders_are_created_once() {
        local(async {
            let b = crowd(false).await;
            let names = |b: &Bench| b.store().folders().unwrap().into_iter().map(|f| f.title).collect::<Vec<_>>();
            let refused = |b: &Bench| b.drain().into_iter().filter_map(|e| match e {
                Event::ActionFailed(e) => Some(e.to_string()),
                _ => None,
            }).collect::<Vec<_>>();
            b.visit(vec![Request::CreateFolder("Facturi / Știri".into())]).await.unwrap();
            assert!(b.drain().contains(&Event::FoldersChanged));
            assert!(names(&b).contains(&"Facturi / Știri".to_owned()));
            assert!(b.fake.borrow().folders.contains_key("Facturi/&Ahg-tiri"));
            assert_eq!(b.fake.borrow().count("SUBSCRIBE \"Facturi/&Ahg-tiri\""), 1);
            // Se poate muta în el pe aceeași conexiune.
            let (id, target) = (b.find("Casa", "Casa-10"), b.folder("Facturi/&Ahg-tiri"));
            b.store().request_move(&[id], Place::Folder(target), now()).unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.fake.borrow().places("Casa-10"), ["Facturi/&Ahg-tiri"]);

            // Un nume rău nu ajunge la server.
            b.drain();
            b.fake.borrow_mut().log.clear();
            let bad = ["casa", "", "a*b", "INBOX"].map(|n| Request::CreateFolder(n.into()));
            b.visit(bad.into()).await.unwrap();
            assert_eq!((refused(&b).len(), b.fake.borrow().count("CREATE")), (4, 0));
            b.fake.borrow_mut().refuse = Some(("CREATE", "[NOPERM] nu ai voie"));
            b.visit(vec![Request::CreateFolder("Altul".into())]).await.unwrap();
            assert_eq!(refused(&b), ["Serverul a răspuns cu o eroare: nu ai voie"].map(|_| "Serverul a răspuns cu o eroare: [NOPERM] nu ai voie"));
            b.fake.borrow_mut().refuse = Some(("SUBSCRIBE", "[CANNOT] nu"));
            b.visit(vec![Request::CreateFolder("Altul".into())]).await.unwrap();
            assert!(refused(&b).is_empty() && names(&b).contains(&"Altul".to_owned()));
            b.fake.borrow_mut().refuse = None;

            // Întrerupt înainte sau după: se spune, iar o nouă încercare nu face două.
            for (after, name) in [(false, "Unu"), (true, "Doi")] {
                b.fake.borrow_mut().cut = Some(("CREATE", after));
                assert!(b.visit(vec![Request::CreateFolder(name.into())]).await.is_err());
                assert_eq!(refused(&b).len(), 1);
                b.visit(Vec::new()).await.unwrap();
                assert_eq!(names(&b).contains(&name.to_owned()), after);
                b.visit(vec![Request::CreateFolder(name.into())]).await.unwrap();
                assert_eq!(refused(&b).len(), usize::from(after));
                assert_eq!(names(&b).iter().filter(|n| *n == name).count(), 1);
            }

            // Fără legătură sau fără cont, tot vine un răspuns.
            b.fake.borrow_mut().refuse = Some(("LOGIN", "[UNAVAILABLE] oprit"));
            b.start();
            expect(&b.events, failed).await;
            for account in [b.account.id, 99] {
                b.engine.obey(Command::CreateFolder { account, name: "Trei".into() });
                expect(&b.events, |e| matches!(e, Event::ActionFailed(_))).await;
            }
        })
        .await;
    }

    #[tokio::test]
    async fn the_source_is_the_whole_message() {
        local(async {
            let b = Bench::new(two_mails());
            let raw = with_files(&[3_000_000]);
            b.fake.borrow_mut().put("Casa", 12, &[], raw.clone());
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let id = b.within("Casa")[0].id;
            b.drain();
            b.visit(vec![source(&b, id, 5)]).await.unwrap();
            let files = fetched(&b, 5).unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].file_name().unwrap(), "fișiere.eml");
            assert!(std::fs::read(&files[0]).unwrap() == raw.as_bytes());
            assert_eq!(b.store().content(id).unwrap(), None);
            // Șters de pe server sau fără mesaj: un singur răspuns.
            b.fake.borrow_mut().folders.get_mut("Casa").unwrap().clear();
            b.visit(vec![source(&b, id, 6)]).await.unwrap();
            assert_eq!(fetched(&b, 6), Err(MailError::Gone));
            b.engine.obey(Command::Source { message: 999, ticket: 7 });
            assert_eq!(fetched(&b, 7), Err(MailError::Gone));
            assert!(b.fake.borrow().folders.values().flatten().all(|m| !m.flags.contains("\\Seen") || m.uid == 10));
            std::fs::remove_dir_all(&b.engine.cache).unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn a_whole_folder_is_read_or_emptied() {
        local(async {
            let b = Bench::new(Fake::new());
            for uid in 1..=700 {
                b.fake.borrow_mut().put("Casa", uid, &[], mail("Ana <a@x.ro>", &format!("c{uid}"), "x"));
            }
            for uid in 1..=250 {
                b.fake.borrow_mut().put("Trash", uid * 2, &[], mail("Ana <a@x.ro>", &format!("t{uid}"), "x"));
            }
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("Casa"), b.open("Trash")]).await.unwrap();

            // Doar cele descărcate; restul rămân necitite și se văd în numărul dosarului.
            let casa = b.folder("Casa");
            assert_eq!(b.store().mark_all_read(Scope::Folder(casa), &[]).unwrap().len(), 500);
            let unread = |b: &Bench| b.store().folders().unwrap().into_iter().find(|f| f.id == casa).unwrap().unread;
            assert_eq!(unread(&b), 200);
            b.fake.borrow_mut().cut = Some(("UID STORE 401:500", true));
            assert!(b.visit(Vec::new()).await.is_err());
            b.visit(Vec::new()).await.unwrap();
            assert!(b.fake.borrow().folders["Casa"].iter().all(|m| m.flags.contains("\\Seen") == (m.uid > 200)));
            assert_eq!(unread(&b), 200);

            // Golirea, întreruptă la mijloc, cu un mesaj sosit după întrebare și unul marcat de altă aplicație.
            let trash = b.folder("Trash");
            let counted = b.store().emptiable(trash).unwrap();
            assert_eq!(counted.len(), 250);
            b.fake.borrow_mut().put("Trash", 900, &["\\Deleted"], mail("Ana <a@x.ro>", "nou", "x"));
            b.visit(vec![b.open("Trash")]).await.unwrap();
            assert_eq!(b.store().empty(trash, &counted, now()).unwrap(), 250);
            b.fake.borrow_mut().cut = Some(("UID EXPUNGE", true));
            assert!(b.visit(Vec::new()).await.is_err());
            b.visit(Vec::new()).await.unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.fake.borrow().uids("Trash"), [900]);
            same_as_server(&b, "Trash", "golit");
            assert_eq!((b.failures(), b.fake.borrow().count("EXPUNGE")), (0, 0));
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    // --- conținut adus din timp ---

    impl Bench {
        fn has(&self, subject: &str) -> Held {
            let id = self.id(subject);
            self.store().held(id).unwrap()
        }

        /// Câte mesaje din dosar au conținutul aici, iar fiecare e chiar al lui.
        fn ahead(&self, folder: &str) -> usize {
            let list = self.within(folder);
            let store = self.engine.store.borrow();
            let mut count = 0;
            for m in &list {
                if let Some(content) = store.content(m.id).unwrap() {
                    let digits = |t: &str| t.chars().filter(char::is_ascii_digit).collect::<String>();
                    assert_eq!(digits(&content.text), digits(&m.header.subject), "conținutul altui mesaj");
                    count += 1;
                }
            }
            count
        }
    }

    /// Un mesaj cu text și un atașament de atâția octeți.
    fn heavy(subject: &str, size: usize) -> String {
        let data = "QUJD".repeat(size / 4);
        format!("From: Ana <a@x.ro>\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Vezi planul.</p>\r\n--x\r\nContent-Type: application/pdf; name=\"plan.pdf\"\r\nContent-Disposition: attachment\r\nContent-Transfer-Encoding: base64\r\n\r\n{data}\r\n--x\r\nContent-Type: text/plain; name=\"note.txt\"\r\nContent-Disposition: attachment\r\n\r\nnote\r\n--x--\r\n")
    }

    /// Un mesaj html fără atașamente, de atâția octeți.
    fn long_html(subject: &str, size: usize) -> String {
        let text = "<p>Un rand de text.</p>\r\n".repeat(size / 25);
        format!("From: Ana <a@x.ro>\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\nContent-Type: text/html\r\n\r\n<p>Primul rand.</p>\r\n{text}<p>Sfarsit</p>\r\n")
    }

    #[tokio::test]
    async fn the_newest_and_unread_mail_is_already_here() {
        local(async {
            let fake = long_inbox();
            for m in fake.borrow_mut().inbox().iter_mut().filter(|m| ![40, 50].contains(&m.uid)) {
                m.flags.insert("\\Seen".into());
            }
            let b = Bench::new(fake);
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.ahead("INBOX"), 32);
            assert_eq!([b.has("m200"), b.has("m171"), b.has("m50"), b.has("m170")], [Held::Whole, Held::Whole, Held::Whole, Held::Nothing]);
            let asked: Vec<String> = b.fake.borrow().log.iter().filter(|c| is_ahead(c)).cloned().collect();
            assert!(asked.len() <= 12, "{asked:?}");
            // Întâi primele cinci, chiar înaintea rândurilor din listă.
            let log = b.fake.borrow().log.clone();
            assert!(log.iter().position(|c| is_ahead(c)) < log.iter().position(|c| is_glimpse(c)));
            assert!(uids_of(asked[0].split(' ').nth(2).unwrap()).contains(&200));
            // Nimic a doua oară, nici la cererea listei, nici la clic.
            let all: Vec<i64> = (172..=200).map(|uid| b.id(&format!("m{uid}"))).collect();
            b.drain();
            b.visit(vec![Request::Ahead(all.clone(), Why::Shown), Request::Body(all[0])]).await.unwrap();
            assert!(b.drain().contains(&Event::Body(all[0], Ok(()))));
            assert_eq!(b.fake.borrow().log.iter().filter(|c| c.contains("BODY.PEEK[]")).count(), asked.len());
            // Ce vede utilizatorul în alt dosar vine de acolo, iar INBOX e citit din nou după aceea.
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let seen: Vec<i64> = (100..112).map(|uid| b.find("Casa", &format!("c{uid}"))).collect();
            b.visit(vec![Request::Ahead(seen.clone(), Why::Shown)]).await.unwrap();
            assert!(seen.iter().all(|id| b.store().held(*id).unwrap() == Held::Whole));
            assert_eq!(b.ahead("Casa"), 12);
            let fake = b.fake.borrow();
            assert_eq!(fake.wrong, [""; 0]);
            assert_eq!(fake.count("UID STORE"), 0);
        })
        .await;
    }

    /// Un cont nou, cu un Inbox mare: vine puțin, repede, și o singură dată.
    #[tokio::test]
    async fn a_large_new_inbox_brings_little() {
        local(async {
            let fake = Fake::new();
            for uid in 1..=1000 {
                fake.borrow_mut().add(uid, &[], mail("Ana <a@x.ro>", &format!("m{uid}"), &format!("text {uid}")));
            }
            fake.borrow_mut().in_order = true;
            let b = Bench::new(fake);
            for _ in 0..3 {
                b.visit(Vec::new()).await.unwrap();
            }
            assert_eq!((b.ahead("INBOX"), b.announced()), (30, vec![]));
            let asked: Vec<usize> = b.fake.borrow().log.iter().filter(|c| is_ahead(c)).map(|c| uids_of(c.split(' ').nth(2).unwrap()).len()).collect();
            assert_eq!(asked.iter().sum::<usize>(), 30, "{asked:?}");
            assert!(asked.len() <= 12, "{asked:?}");
        })
        .await;
    }

    /// Anunțul vine după conținut, dar nu îl așteaptă mai mult de două secunde.
    #[tokio::test(start_paused = true)]
    async fn new_mail_is_announced_with_its_content() {
        local(async {
            for (latency, ready) in [(20, true), (400, true), (3000, false)] {
                let b = Bench::new(two_mails());
                b.visit(Vec::new()).await.unwrap();
                let _task = b.start();
                expect(&b.events, super::tests::ready).await;
                until(|| b.fake.borrow().count("IDLE") >= 2).await;
                b.drain();
                let fake = b.fake.clone();
                b.fake.borrow_mut().at_ahead = Some(Box::new(move || fake.borrow_mut().latency = Duration::from_millis(latency)));
                let began = tokio::time::Instant::now();
                b.fake.borrow_mut().add(13, &[], mail("Mihai <m@example.com>", "nou", "Ne vedem la 5?"));
                let event = expect(&b.events, |e| matches!(e, Event::NewMail(_))).await;
                let Event::NewMail(new) = event else { unreachable!() };
                assert_eq!(new.len(), 1);
                assert_eq!(new[0].preview == "Ne vedem la 5?", ready, "{latency}");
                assert_eq!(b.has("nou") == Held::Whole, ready, "{latency}");
                assert!(began.elapsed() < Duration::from_millis(2100), "{:?}", began.elapsed());
                until(|| b.has("nou") == Held::Whole).await;
                assert_eq!(b.announced(), [0; 0]);
                assert!(!b.fake.borrow_mut().inbox().iter().any(|m| m.uid == 13 && m.flags.contains("\\Seen")));
            }
            // Dacă legătura cade chiar atunci, anunțul tot vine, o singură dată.
            let b = Bench::new(two_mails());
            b.visit(Vec::new()).await.unwrap();
            b.drain();
            b.fake.borrow_mut().add(13, &[], mail("Mihai <m@example.com>", "nou", "x"));
            b.fake.borrow_mut().fatal = vec![13];
            assert_eq!(b.visit(Vec::new()).await, Err(MailError::Network));
            assert_eq!(b.announced(), [1]);
            assert_eq!(b.visit(Vec::new()).await, Err(MailError::Network));
            b.visit(Vec::new()).await.unwrap(); // rămâne pentru clic
            assert_eq!((b.announced(), b.has("nou")), (vec![], Held::Nothing));
            // Multe deodată: primele cinci cu tot cu conținut, celelalte după anunț.
            for uid in 20..60 {
                b.fake.borrow_mut().add(uid, &[], mail("Ana <a@x.ro>", &format!("n{uid}"), &format!("text {uid}")));
            }
            let (mut session, folders) = (b.session().await, b.session().await.folders().await.unwrap());
            let mut work = b.work(folders);
            let inbox = work.inbox;
            b.engine.sync(&mut session, &mut work, inbox, false).await.unwrap();
            let Some(Event::NewMail(new)) = b.drain().into_iter().find(|e| matches!(e, Event::NewMail(_))) else { panic!() };
            assert_eq!(new.len(), 40);
            assert!(new[..ANNOUNCED].iter().all(|m| m.preview.starts_with("text")));
            drop(session);
            b.fake.borrow_mut().fatal.clear();
            b.visit(Vec::new()).await.unwrap();
            assert!((30..=41).contains(&b.list().iter().filter(|m| b.store().held(m.id).unwrap() == Held::Whole).count()));
        })
        .await;
    }

    /// Un clic sosit în timpul unei bucăți e servit imediat după ea.
    #[tokio::test]
    async fn a_click_waits_for_one_piece_at_most() {
        local(async {
            let b = Bench::new(long_inbox());
            b.fake.borrow_mut().put("Casa", 900, &[], long_html("lung900", 800_000));
            b.sync().await.unwrap();
            for clicks in [vec!["m3"], vec!["m200"], vec!["m4", "m5"]] {
                b.store().forget_ahead(i64::MAX, (0, 0), 500).unwrap();
                let ids: Vec<i64> = clicks.iter().map(|s| b.id(s)).collect();
                let (requests, rx) = async_channel::unbounded();
                let send = requests.clone();
                b.fake.borrow_mut().log.clear();
                b.fake.borrow_mut().at_ahead = Some(Box::new(move || ids.into_iter().for_each(|id| send.try_send(Request::Body(id)).unwrap())));
                let session = b.session().await;
                tokio::select! {
                    end = b.engine.serve(session, b.account.id, &rx) => panic!("{:?}", end.map(|_| ())),
                    () = until(|| b.fake.borrow().count("IDLE") > 0) => {}
                }
                let log: Vec<String> = b.fake.borrow().log.iter().filter(|c| c.contains("BODY")).cloned().collect();
                let first = log.iter().position(|c| is_ahead(c)).unwrap();
                match clicks[..] {
                    // Era chiar în bucata aceea: nu se mai cere nimic pentru el.
                    ["m200"] => assert!(!log.iter().any(|c| is_click(c)), "{log:?}"),
                    _ => assert!((1..=clicks.len()).all(|i| is_click(&log[first + i])), "{log:?}"),
                }
                assert!(clicks.iter().all(|s| b.has(s) == Held::Whole));
                assert!(b.drain().iter().filter(|e| matches!(e, Event::Body(_, Ok(())))).count() == clicks.len());
            }
            // La fel între bucățile unui mesaj lung.
            b.visit(vec![b.open("Casa")]).await.unwrap();
            let long = b.find("Casa", "lung900");
            let (requests, rx) = async_channel::unbounded();
            requests.try_send(Request::Ahead(vec![long], Why::Near)).unwrap();
            let (send, click) = (requests.clone(), b.find("Casa", "c3"));
            b.fake.borrow_mut().log.clear();
            b.fake.borrow_mut().at_ahead = Some(Box::new(move || send.try_send(Request::Body(click)).unwrap()));
            let session = b.session().await;
            tokio::select! {
                end = b.engine.serve(session, b.account.id, &rx) => panic!("{:?}", end.map(|_| ())),
                () = until(|| b.store().held(long).unwrap() == Held::Whole && b.fake.borrow().count("IDLE") > 0) => {}
            }
            let log: Vec<String> = b.fake.borrow().log.iter().filter(|c| c.contains("BODY")).cloned().collect();
            assert!(is_click(&log[1]) && log[2..].iter().filter(|c| is_rest(c)).count() >= 2, "{log:?}");
            assert!(b.store().content(long).unwrap().unwrap().html.unwrap().contains("Sfarsit"));
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    /// Cine ține J apăsat vede mesajul la care se oprește, nu le așteaptă pe toate.
    #[tokio::test]
    async fn the_last_click_goes_first() {
        local(async {
            let b = Bench::new(long_inbox()).nothing_ahead();
            b.sync().await.unwrap();
            let ids: Vec<i64> = (1..=9).map(|uid| b.id(&format!("m{uid}"))).collect();
            b.drain();
            b.visit(ids.iter().map(|id| Request::Body(*id)).collect()).await.unwrap();
            let answers: Vec<i64> = b.drain().into_iter().filter_map(|e| match e { Event::Body(id, Ok(())) => Some(id), _ => None }).collect();
            assert_eq!(answers, ids.into_iter().rev().collect::<Vec<_>>());
            // La o conexiune căzută, cererile neatinse se păstrează pentru cea următoare.
            b.fake.borrow_mut().cut = Some(("UID FETCH 20 ", false));
            let task = b.start();
            for uid in [21, 22] {
                b.engine.ask(b.account.id, Request::Body(b.id(&format!("m{uid}"))));
            }
            b.engine.ask(b.account.id, Request::SaveSent(b.copy()));
            b.engine.ask(b.account.id, Request::Body(b.id("m20")));
            let saved = |b: &Bench| b.fake.borrow().folders["Sent"].len() == 1;
            tokio::time::timeout(Duration::from_secs(10), async { while !saved(&b) { tokio::time::sleep(Duration::from_millis(20)).await } }).await.unwrap();
            assert!(b.drain().iter().any(|e| matches!(e, Event::Body(_, Err(MailError::Network)))));
            task.abort();
        })
        .await;
    }

    /// Pe o legătură lentă și depărtată, cu tot ce se aduce din timp în curs.
    #[tokio::test(start_paused = true)]
    async fn clicks_stay_quick_on_a_slow_link() {
        local(async {
            let mut worst = Duration::ZERO;
            for wait in [0, 700, 1500, 2500, 4000, 6000] {
                let fake = Fake::new();
                for uid in 1..=60 {
                    fake.borrow_mut().add(uid, &[], long_html(&format!("m{uid}"), 60_000));
                }
                fake.borrow_mut().in_order = true;
                let b = Bench::new(fake);
                b.sync().await.unwrap();
                (b.fake.borrow_mut().latency, b.fake.borrow_mut().speed) = (Duration::from_millis(100), Some(250_000));
                let (requests, rx) = async_channel::unbounded();
                let session = b.session().await;
                let click = async {
                    expect(&b.events, ready).await;
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                    let began = tokio::time::Instant::now();
                    let id = b.id("m2");
                    requests.try_send(Request::Body(id)).unwrap();
                    expect(&b.events, |e| *e == Event::Body(id, Ok(()))).await;
                    began.elapsed()
                };
                tokio::select! {
                    end = b.engine.serve(session, b.account.id, &rx) => panic!("{:?}", end.map(|_| ())),
                    took = click => {
                        println!("clic la {wait} ms: {took:?}");
                        worst = worst.max(took);
                    }
                }
            }
            // Mesajul singur, pe o conexiune liberă, are nevoie de 0,34 s.
            println!("cel mai lent clic: {worst:?}");
            assert!(worst < Duration::from_millis(1700), "{worst:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn attachments_are_not_brought_ahead() {
        local(async {
            let fake = Fake::new();
            fake.borrow_mut().add(10, &[], heavy("plan", 5_000_000));
            fake.borrow_mut().add(11, &[], long_html("lung", 700_000));
            fake.borrow_mut().add(12, &[], long_html("prea lung", 1_600_000));
            fake.borrow_mut().add(13, &[], heavy("mic", 40_000));
            let b = Bench::new(fake);
            b.visit(Vec::new()).await.unwrap();
            assert_eq!([b.has("plan"), b.has("lung"), b.has("prea lung"), b.has("mic")], [Held::Start, Held::Whole, Held::Nothing, Held::Whole]);
            let sent = b.fake.borrow().sent;
            println!("aduși din timp: {sent} octeți din {}", b.fake.borrow_mut().inbox().iter().map(|m| m.raw.len()).sum::<usize>());
            assert!(sent < 2_200_000, "{sent}");
            // A doua oară nu se mai încearcă nimic.
            b.visit(vec![Request::Ahead(vec![b.id("plan"), b.id("prea lung")], Why::Near)]).await.unwrap();
            assert_eq!(b.fake.borrow().sent, sent);

            // Deschis: se vede ce este, iar lista atașamentelor vine după.
            let id = b.id("plan");
            assert_eq!(b.store().content(id).unwrap().unwrap().text, "Vezi planul.");
            b.drain();
            b.visit(vec![Request::Body(id)]).await.unwrap();
            assert_eq!(b.drain().iter().filter(|e| **e == Event::Body(id, Ok(()))).count(), 1);
            let content = b.store().content(id).unwrap().unwrap();
            assert!(content.partial && !b.store().needs_refresh(id).unwrap());
            // Fără nimic adus din timp: întâi textul, apoi restul.
            for (subject, size, parts) in [("alt plan", 5_000_000, 1), ("plan scurt", 900_000, 2)] {
                b.fake.borrow_mut().folders.entry("Casa".into()).or_default().push(Mail { uid: 5, flags: HashSet::new(), raw: heavy(subject, size) });
                b.visit(vec![b.open_new("Casa").await]).await.unwrap();
                let id = b.find("Casa", subject);
                b.drain();
                b.fake.borrow_mut().log.clear();
                b.visit(vec![Request::Body(id)]).await.unwrap();
                assert_eq!(b.drain().iter().filter(|e| **e == Event::Body(id, Ok(()))).count(), 2);
                let content = b.store().content(id).unwrap().unwrap();
                assert_eq!((content.parts.len(), content.partial, b.store().held(id).unwrap()), (parts, size > 2_000_000, Held::Whole));
                b.fake.borrow_mut().folders.get_mut("Casa").unwrap().clear();
                b.visit(vec![b.open("Casa")]).await.unwrap();
            }
            b.visit(vec![Request::Body(b.id("prea lung"))]).await.unwrap();
            assert!(b.has("prea lung") == Held::Whole);
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    impl Bench {
        /// Cererea pentru un dosar pe care motorul încă nu l-a văzut.
        async fn open_new(&self, name: &str) -> Request {
            let folders = self.session().await.folders().await.unwrap();
            self.store().set_folders(self.account.id, &folders.all).unwrap();
            self.open(name)
        }
    }

    /// Orice comandă ar cădea, la sfârșit fiecare mesaj are conținutul lui, iar nimic altceva nu
    /// s-a schimbat.
    #[tokio::test]
    async fn interrupted_contents_leave_nothing_behind() {
        let mut cases = 0;
        for fault in [Fault::CutBefore, Fault::CutAfter, Fault::Refused, Fault::Busy] {
            for n in 0.. {
                let fired = local(async {
                    let b = Bench::new(Fake::new());
                    for folder in ["INBOX", "Casa"] {
                        for uid in 10..=16 {
                            b.fake.borrow_mut().put(folder, uid, &[], mail("Ana <a@x.ro>", &format!("{folder}{uid}"), &format!("text {uid}")));
                        }
                    }
                    let long = b.fake.borrow_mut().inbox().iter().position(|m| m.uid == 12).unwrap();
                    b.fake.borrow_mut().inbox()[long].raw = format!("Subject: INBOX12\r\nContent-Type: text/plain\r\n\r\ntext 12{}\r\n", " x".repeat(250_000));
                    b.sync().await.unwrap();
                    b.engine.tried.borrow_mut().clear();
                    let casa = b.open_new("Casa").await;
                    b.visit(vec![casa]).await.unwrap();
                    b.store().forget_ahead(i64::MAX, (0, 0), 500).unwrap();
                    let seen: Vec<i64> = b.within("Casa").iter().map(|m| m.id).collect();
                    b.fake.borrow_mut().fault = Some((n, fault));
                    let ask = || vec![Request::Ahead(seen.clone(), Why::Near)];
                    let first = b.visit(ask()).await;
                    let fired = b.fake.borrow_mut().fault.take().is_none();
                    if matches!(fault, Fault::CutBefore | Fault::CutAfter) {
                        assert_eq!(first.is_err(), fired, "{fault:?} {n}");
                    }
                    b.visit(ask()).await.unwrap();
                    b.visit(ask()).await.unwrap();
                    let held = (b.ahead("INBOX"), b.ahead("Casa"));
                    // Mesajul lung întrerupt la mijloc rămâne pentru clic; restul sunt toate aici.
                    assert!(held == (7, 7) || (held == (6, 7) && b.has("INBOX12") == Held::Nothing), "{fault:?} {n} {held:?}");
                    assert_eq!(b.failures(), 0, "{fault:?} {n}");
                    b.untouched();
                    fired
                })
                .await;
                if !fired {
                    assert!(n > 8);
                    break;
                }
                cases += 1;
            }
        }
        println!("{cases} întreruperi");
        assert!(cases > 35, "{cases}");
    }

    #[tokio::test]
    async fn a_broken_message_cannot_stop_the_others() {
        local(async {
            let times = |b: &Bench, uid: u32| {
                let log = &b.fake.borrow().log;
                log.iter().filter(|c| is_ahead(c) && uids_of(c.split(' ').nth(2).unwrap()).contains(&uid)).count()
            };
            // Unul care face serverul să închidă conexiunea: în lot, singur, apoi niciodată.
            let b = Bench::new(long_inbox());
            b.fake.borrow_mut().fatal = vec![195];
            let mut lost = 0;
            while b.visit(Vec::new()).await.is_err() {
                lost += 1;
                assert!(lost < 5);
            }
            assert_eq!((lost, times(&b, 195), b.has("m195")), (2, 2, Held::Nothing));
            assert_eq!(b.ahead("INBOX"), 29);
            b.visit(vec![Request::Ahead(vec![b.id("m195")], Why::Near)]).await.unwrap();
            assert_eq!(times(&b, 195), 2);
            b.fake.borrow_mut().fatal.clear();
            b.visit(vec![Request::Body(b.id("m195"))]).await.unwrap();
            assert_eq!(b.has("m195"), Held::Whole);

            // Un server care închide mereu: contul merge mai departe, fără nimic adus din timp.
            let b = Bench::new(long_inbox());
            b.fake.borrow_mut().fatal = (1..=1000).collect();
            let mut lost = 0;
            while b.visit(Vec::new()).await.is_err() {
                lost += 1;
                assert!(lost < 9);
            }
            assert_eq!(lost, usize::from(AHEAD_FAILURES));
            b.drain();
            b.fake.borrow_mut().add(900, &[], mail("Ana <a@x.ro>", "nou900", "x"));
            b.visit(vec![Request::Ahead(vec![b.id("m3")], Why::Shown)]).await.unwrap();
            assert_eq!((b.announced(), b.ahead("INBOX")), (vec![1], 0));
            // Un clic merge și așa.
            b.visit(vec![Request::Body(b.id("m3"))]).await.unwrap();
            assert_eq!(b.has("m3"), Held::Whole);

            // Unul care tace sau răspunde fără conținut nu e întrebat la nesfârșit și nu strică nimic.
            for body in ["BODY[] NIL", "HEAD", "BODY[]<0> \"\""] {
                let b = Bench::new(long_inbox());
                b.fake.borrow_mut().body = Some(body);
                b.visit(Vec::new()).await.unwrap();
                b.visit(Vec::new()).await.unwrap();
                let asked = b.fake.borrow().log.iter().filter(|c| is_ahead(c)).count();
                assert!(asked <= 8, "{body} {asked}");
                assert_eq!((b.within("INBOX").iter().filter(|m| b.store().held(m.id).unwrap() != Held::Nothing).count(), b.failures()), (0, 0), "{body}");
            }
        })
        .await;
    }

    #[tokio::test]
    async fn mail_that_left_meanwhile_gets_no_content() {
        local(async {
            // Șters sau mutat în altă parte chiar înainte de cerere.
            let b = Bench::new(long_inbox());
            b.sync().await.unwrap();
            let fake = b.fake.clone();
            b.fake.borrow_mut().at_ahead = Some(Box::new(move || {
                let mut fake = fake.borrow_mut();
                fake.inbox().retain(|m| m.uid != 200);
                fake.transfer("INBOX", &[199], "Archive", false);
            }));
            b.visit(Vec::new()).await.unwrap();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.list().iter().filter(|m| m.header.uid >= 199).count(), 0);
            assert!(b.ahead("INBOX") >= 30);
            // Mutat aici, cu anulare: nu se mai aduce nimic pentru el.
            let moved = b.id("m60");
            b.store().request_move(&[moved], Place::Trash, now() + 60).unwrap();
            assert_eq!(b.store().contents_missing(&[moved]).unwrap(), []);

            // Renumerotat: conținutul cerut pentru mesajele vechi nu ajunge la altele.
            let b = Bench::new(long_inbox());
            b.visit(vec![b.open_new("Casa").await]).await.unwrap();
            let old: Vec<i64> = (1..=20).map(|uid| b.find("Casa", &format!("c{uid}"))).collect();
            b.fake.borrow_mut().validities.insert("Casa".into(), 5);
            for m in b.fake.borrow_mut().folders.get_mut("Casa").unwrap() {
                m.uid = 201 - m.uid;
            }
            b.visit(vec![Request::Ahead(old, Why::Near)]).await.unwrap();
            assert_eq!(b.ahead("Casa"), 0);
            b.visit(vec![Request::Ahead(vec![b.find("Casa", "c7")], Why::Near)]).await.unwrap();
            assert_eq!(b.ahead("Casa"), 1);
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
        })
        .await;
    }

    /// Șterse pe telefon, iar serverul încă nu a spus: răspunsul gol nu e un eșec al lui.
    #[tokio::test]
    async fn mail_deleted_elsewhere_is_not_a_failure() {
        local(async {
            for gone in [1, 4, 8] {
                let b = Bench::new(long_inbox());
                b.sync().await.unwrap();
                b.engine.tried.borrow_mut().clear();
                let fake = b.fake.clone();
                b.fake.borrow_mut().at_ahead = Some(Box::new(move || fake.borrow_mut().inbox().retain(|m| m.uid <= 200 - gone)));
                for _ in 0..3 {
                    b.visit(Vec::new()).await.unwrap();
                }
                assert!(b.engine.deaf.borrow().is_empty(), "{gone}");
                assert_eq!(b.list().iter().filter(|m| m.header.uid > 200 - gone).count(), 0, "{gone}");
                assert_eq!(b.ahead("INBOX"), 30, "{gone}");
                b.drain();
                b.fake.borrow_mut().add(900, &[], mail("Ana <a@x.ro>", "nou900", "text 900"));
                b.visit(Vec::new()).await.unwrap();
                let Some(Event::NewMail(new)) = b.drain().into_iter().find(|e| matches!(e, Event::NewMail(_))) else { panic!() };
                assert_eq!(new[0].preview, "text 900", "{gone}");
            }
        })
        .await;
    }

    /// Limita e pentru ce vine necerut: mesajele mari deschise de utilizator nu o consumă.
    #[tokio::test]
    async fn opened_mail_does_not_use_up_the_budget() {
        local(async {
            let fake = Fake::new();
            fake.borrow_mut().add(1, &[], heavy("mare", 2_600_000));
            let b = Bench::new(fake);
            b.visit(Vec::new()).await.unwrap();
            let before = b.engine.spent.borrow().get(&b.account.id).copied();
            b.visit(vec![Request::Body(b.id("mare"))]).await.unwrap();
            assert_eq!(b.has("mare"), Held::Whole);
            assert_eq!(b.engine.spent.borrow().get(&b.account.id).copied(), before);
        })
        .await;
    }

    /// Fiecare cerere în plus e încă un drum până la server, pe care îl așteaptă cel care a dat clic.
    #[tokio::test]
    async fn a_long_message_takes_few_requests() {
        local(async {
            for (size, most) in [(60_000, 1), (600_000, 2), (1_500_000, 3)] {
                let fake = Fake::new();
                fake.borrow_mut().add(1, &[], long_html("lung", size));
                let b = Bench::new(fake).nothing_ahead();
                b.sync().await.unwrap();
                b.fake.borrow_mut().log.clear();
                let id = b.id("lung");
                b.visit(vec![Request::Body(id)]).await.unwrap();
                assert_eq!(b.has("lung"), Held::Whole);
                let asked = b.fake.borrow().log.iter().filter(|c| c.contains("BODY.PEEK[]")).count();
                assert_eq!(asked, most, "{size}");
            }
        })
        .await;
    }

    /// Fiecare schimbare de dosar e o cerere în plus.
    #[tokio::test]
    async fn long_messages_from_two_folders_come_one_after_the_other() {
        local(async {
            let fake = Fake::new();
            fake.borrow_mut().add(1, &[], heavy("a", 5_000_000));
            fake.borrow_mut().put("Archive", 1, &[], heavy("b", 5_000_000));
            let b = Bench::new(fake).nothing_ahead();
            b.visit(Vec::new()).await.unwrap();
            b.visit(vec![b.open("Archive")]).await.unwrap();
            let both = vec![Request::Body(b.id("a")), Request::Body(b.find("Archive", "b"))];
            b.fake.borrow_mut().log.clear();
            b.visit(both).await.unwrap();
            let log = b.fake.borrow().log.clone();
            println!("{} SELECT, {} bucăți", log.iter().filter(|c| c.starts_with("SELECT")).count(), log.iter().filter(|c| is_rest(c)).count());
            assert!(log.iter().filter(|c| c.starts_with("SELECT")).count() <= 6, "{log:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn on_a_metered_link_only_what_is_near_comes() {
        local(async {
            let b = Bench::new(long_inbox());
            b.engine.obey(Command::Thrift(true));
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.ahead("INBOX"), 0);
            let task = b.start();
            expect(&b.events, ready).await;
            let [near, shown, open] = ["m100", "m101", "m102"].map(|s| b.id(s));
            b.engine.obey(Command::Ahead(vec![shown]));
            b.engine.obey(Command::Reading { message: open, next: vec![near] });
            until(|| b.has("m100") == Held::Whole).await;
            b.fake.borrow_mut().add(900, &[], mail("Ana <a@x.ro>", "nou900", "900"));
            expect(&b.events, |e| matches!(e, Event::NewMail(_))).await;
            assert_eq!((b.ahead("INBOX"), b.has("m101"), b.has("nou900")), (2, Held::Nothing, Held::Whole));
            b.engine.obey(Command::Thrift(false));
            b.engine.obey(Command::Ahead(vec![shown]));
            until(|| b.has("m101") == Held::Whole).await;
            // Fără nimic de adus, așteptarea nu se întrerupe.
            until(|| b.fake.borrow().log.last().is_some_and(|c| c == "IDLE")).await;
            let idle = b.fake.borrow().count("IDLE");
            b.engine.obey(Command::Ahead(vec![shown, near]));
            b.engine.obey(Command::Reading { message: near, next: vec![shown] });
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(b.fake.borrow().count("IDLE"), idle);
            task.abort();
        })
        .await;
    }

    /// Un cont care nu răspunde nu îl ține pe loc pe celălalt.
    #[tokio::test]
    async fn accounts_do_not_wait_for_each_other() {
        local(async {
            let b = Bench::new(long_inbox());
            let second = {
                let mut settings = b.account.settings.clone();
                settings.email = "alt@example.com".into();
                let id = b.store().add_account(&settings).unwrap();
                b.store().account(id).unwrap().unwrap()
            };
            let slow = long_inbox();
            slow.borrow_mut().latency = Duration::from_secs(4);
            let (requests, rx) = async_channel::unbounded();
            let (engine, fake, id) = (b.engine.clone(), slow.clone(), second.id);
            let task = tokio::task::spawn_local(async move { engine.keep_connected(id, rx, async || connect(&fake).await).await });
            b.engine.workers.borrow_mut().insert(id, Worker { requests, task: task.abort_handle() });
            b.start();
            let ready = || {
                let list = b.engine.store.borrow().messages(&Filter::default()).unwrap();
                list.iter().filter(|m| m.account_id == b.account.id && b.engine.store.borrow().held(m.id).unwrap() == Held::Whole).count()
            };
            let began = Instant::now();
            until(|| ready() == 30).await;
            println!("primul cont: {:?}", began.elapsed());
            assert!(began.elapsed() < Duration::from_secs(4));
            task.abort();
        })
        .await;
    }
    // --- de la cine vine un mesaj ---

    const LETTER: &str = "List-Unsubscribe: <https://x.ro/u>\r\n";

    fn from(address: &str, subject: &str, rest: &str) -> String {
        format!("From: X <{address}>\r\nTo: ana@example.com\r\nSubject: {subject}\r\nMessage-ID: <{subject}@x>\r\n{rest}\r\ntext\r\n")
    }

    /// 120 de mesaje în Inbox: oameni, anunțuri și newslettere, pe rând.
    fn mixed() -> Shared {
        let fake = Fake::new();
        for uid in 1..=120 {
            let raw = match uid % 3 {
                0 => from("dan@x.ro", &format!("m{uid}"), "X-Mailer: iPhone Mail (22C152)\r\n"),
                1 => from("salut@x.ro", &format!("m{uid}"), "Auto-Submitted:\r\n auto-generated\r\n"),
                _ => from("autor@x.ro", &format!("m{uid}"), LETTER),
            };
            fake.borrow_mut().add(uid, &[], raw);
        }
        fake.borrow_mut().in_order = true;
        fake
    }

    impl Bench {
        fn kind(&self, uid: u32) -> Kind {
            self.list().iter().find(|m| m.header.uid == uid).unwrap().kind
        }

        /// Câte mesaje din `mixed` sunt în grupul lor.
        fn sorted(&self) -> usize {
            let right = |m: &&Message| m.kind == [Kind::Person, Kind::Notification, Kind::Newsletter][m.header.uid as usize % 3];
            self.list().iter().filter(right).count()
        }

        /// Uid-urile din fiecare cerere de antete pentru mesaje mai vechi.
        fn asked(&self) -> Vec<Vec<u32>> {
            let fake = self.fake.borrow();
            fake.log.iter().filter(|c| is_sorting(c)).map(|c| uids_of(c.split(' ').nth(2).unwrap())).collect()
        }

        fn unsorted(&self) -> usize {
            let inbox = self.folder(INBOX);
            self.store().unsorted(inbox, 9999, 9999).unwrap().len()
        }
    }

    #[tokio::test]
    async fn new_mail_says_who_it_is_from() {
        local(async {
            let b = Bench::new(mixed()).nothing_ahead();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.sorted(), 120);
            // Nicio comandă în plus față de cele de până acum, nici în Trimise.
            let headers = |b: &Bench| b.fake.borrow().log.iter().filter(|c| c.contains("HEADER.FIELDS (FROM")).count();
            assert_eq!((headers(&b), b.asked().len(), b.fake.borrow().count("UID SEARCH")), (2, 0, 0));
            b.drain();
            b.fake.borrow_mut().add(500, &[], from("noreply@x.ro", "Coletul 77300 ajunge azi", ""));
            b.fake.borrow_mut().add(501, &[], from("ana@x.ro", "salut", ""));
            b.visit(Vec::new()).await.unwrap();
            assert_eq!((headers(&b), b.asked().len()), (3, 0));
            let told = b.drain().into_iter().find_map(|e| if let Event::NewMail(new) = e { Some(new) } else { None }).unwrap();
            let kinds: HashMap<u32, Kind> = told.iter().map(|m| (m.header.uid, m.kind)).collect();
            assert_eq!(kinds, HashMap::from([(500, Kind::Notification), (501, Kind::Person)]));
            b.untouched();
        })
        .await;
    }

    #[tokio::test]
    async fn old_mail_is_sorted_little_by_little() {
        local(async {
            let b = Bench::new(mixed()).nothing_ahead();
            b.visit(Vec::new()).await.unwrap();
            b.store().forget_signals();
            assert!(b.sorted() < 120);

            // Pe internet cu plată, doar cele mai noi.
            b.engine.thrifty.set(true);
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.asked(), [(71..=120).collect::<Vec<u32>>()]);
            assert_eq!(b.unsorted(), 70);
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.asked().len(), 1);
            b.engine.thrifty.set(false);

            // Un clic sosit în timpul unei cereri trece înaintea următoarei.
            b.fake.borrow_mut().log.clear();
            b.drain();
            let (requests, rx) = async_channel::unbounded();
            let (send, opened) = (requests.clone(), b.id("m5"));
            b.fake.borrow_mut().at_sorting = Some(Box::new(move || send.try_send(Request::Body(opened)).unwrap()));
            let idle = b.fake.borrow().count("IDLE");
            let session = b.session().await;
            tokio::select! {
                end = b.engine.serve(session, b.account.id, &rx) => panic!("{:?}", end.map(|_| ())),
                () = until(|| b.fake.borrow().count("IDLE") > idle) => {}
            }
            let log = b.fake.borrow().log.clone();
            let asked: Vec<usize> = (0..log.len()).filter(|i| is_sorting(&log[*i])).collect();
            let click = log.iter().position(|c| is_click(c)).unwrap();
            assert!(asked.len() == 2 && asked[0] < click && click < asked[1], "{log:?}");
            assert_eq!((b.sorted(), b.unsorted()), (120, 0));
            // Câte un singur anunț pentru fiecare bucată care a schimbat ceva.
            assert_eq!(b.drain().iter().filter(|e| **e == Event::MessagesChanged).count(), 2);

            // Gata: nimic de cerut nici la conexiunile următoare.
            b.fake.borrow_mut().log.clear();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.asked().len(), 0);
            b.untouched();
        })
        .await;
    }

    /// Mailurile care se vor deschide probabil vin înaintea antetelor celor vechi: o deschidere nu așteaptă sortarea.
    #[tokio::test]
    async fn sorting_waits_for_what_will_be_opened() {
        local(async {
            let b = Bench::new(mixed());
            b.sync().await.unwrap();
            b.store().forget_signals();
            b.fake.borrow_mut().log.clear();
            b.visit(Vec::new()).await.unwrap();
            let log = b.fake.borrow().log.clone();
            let (last, first) = (log.iter().rposition(|c| is_ahead(c)), log.iter().position(|c| is_sorting(c)));
            assert!(last.is_some() && first.is_some() && last < first, "{log:?}");
            assert_eq!(b.unsorted(), 0);
        })
        .await;
    }

    #[tokio::test]
    async fn broken_headers_are_not_asked_forever() {
        local(async {
            let times = |b: &Bench, uid: u32| b.asked().iter().filter(|uids| uids.contains(&uid)).count();
            let old = || async {
                let b = Bench::new(mixed()).nothing_ahead();
                b.visit(Vec::new()).await.unwrap();
                b.store().forget_signals();
                b.fake.borrow_mut().log.clear();
                b
            };
            // Unul refuzat: de câte două ori (odată cu altele și singur), la două încercări.
            let b = old().await;
            b.fake.borrow_mut().damaged = vec![100];
            for _ in 0..4 {
                b.visit(Vec::new()).await.unwrap();
            }
            assert_eq!((times(&b, 100), b.sorted(), b.unsorted()), (4, 119, 0));
            assert_eq!(b.kind(100), Kind::Person); // rămâne bănuiala

            // Unul care face serverul să închidă conexiunea.
            let b = old().await;
            b.fake.borrow_mut().sinister = vec![100];
            let mut lost = 0;
            while b.visit(Vec::new()).await.is_err() {
                lost += 1;
                assert!(lost < 5);
            }
            assert_eq!((lost, times(&b, 100), b.sorted(), b.unsorted()), (2, 2, 119, 0));

            // Un server care nu știe deloc cererea, respectiv care tace: contul merge mai departe.
            for case in ["închide", "refuză", "tace"] {
                let b = old().await;
                let fake = b.fake.clone();
                match case {
                    "închide" => b.fake.borrow_mut().sinister = (1..=120).collect(),
                    "refuză" => b.fake.borrow_mut().damaged = (1..=120).collect(),
                    _ => b.fake.borrow_mut().at_sorting = Some(Box::new(move || fake.borrow_mut().silent = true)),
                }
                let mut lost = 0;
                while b.visit(Vec::new()).await.is_err() {
                    lost += 1;
                    assert!(lost < 9, "{case}");
                }
                assert_eq!(lost, if case == "închide" { usize::from(SORT_FAILURES) } else { 0 });
                let asked = b.asked().len();
                assert!(asked <= 6 * usize::from(SORT_FAILURES), "{case}: {asked}");
                b.fake.borrow_mut().silent = false;
                b.fake.borrow_mut().add(900, &[], from("noreply@x.ro", "nou", ""));
                b.visit(Vec::new()).await.unwrap();
                assert_eq!((b.asked().len(), b.kind(900), b.failures()), (asked, Kind::Notification, 0), "{case}");
            }

            // Nici după reporniri nu se pierd conexiuni la nesfârșit.
            let b = old().await;
            b.fake.borrow_mut().sinister = (1..=120).collect();
            let mut lost = 0;
            for _ in 0..3 {
                b.engine.puzzled.borrow_mut().clear();
                while b.visit(Vec::new()).await.is_err() {
                    lost += 1;
                }
            }
            assert!(lost <= 2 * usize::from(SORT_FAILURES) && b.unsorted() == 0, "{lost}");

            // Unul ocupat e întrebat o dată la fiecare sincronizare, iar mesajele nu au nicio vină.
            let b = old().await;
            b.fake.borrow_mut().refuse = Some(("UID FETCH 71:120 (UID BODY.PEEK[HEADER.FIELDS (FROM", "[UNAVAILABLE] mai târziu"));
            for n in 1..=6 {
                b.visit(Vec::new()).await.unwrap();
                assert_eq!((b.asked().len(), b.unsorted()), (n, 120));
            }
            b.fake.borrow_mut().refuse = None;
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(b.sorted(), 120);
        })
        .await;
    }

    /// Un Inbox Gmail în care doar serverul știe ce e fiecare.
    fn sorted_by_gmail() -> Shared {
        let fake = gmail();
        {
            let mut f = fake.borrow_mut();
            f.put(INBOX, 20, &[], from("salut@magazin.ro", "ofertă", ""));
            f.put(INBOX, 21, &[], from("salut@retea.ro", "te-a adăugat cineva", LETTER));
            f.put(INBOX, 22, &[], from("autor@revista.ro", "articol", LETTER));
            f.put(INBOX, 23, &[], from("ela@x.ro", "poze", "X-Mailer: iPhone Mail (1)\r\n"));
            f.put(INBOX, 24, &[], from("birou@firma.ro", "program", LETTER));
            f.put("[Gmail]/Trimise", 5, &[], "From: ana@example.com\r\nTo: Birou <birou@firma.ro>,\r\n noreply@x.ro\r\nSubject: y\r\n\r\nx\r\n".into());
            f.categories = HashMap::from([
                ("promotions", vec![20, 23, 22]), ("social", vec![21]), ("updates", vec![]), ("purchases", vec![22]), ("forums", vec![]),
            ]);
        }
        fake
    }

    const BY_GMAIL: [Kind; 5] = [Kind::Newsletter, Kind::Notification, Kind::Notification, Kind::Person, Kind::Person];

    #[tokio::test]
    async fn gmail_is_asked_in_few_commands() {
        local(async {
            let kinds = |b: &Bench| [20, 21, 22, 23, 24].map(|uid| b.kind(uid));
            let b = Bench::new(sorted_by_gmail()).nothing_ahead();
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(kinds(&b), BY_GMAIL);
            let searches = |b: &Bench| b.fake.borrow().log.iter().filter(|c| c.starts_with("UID SEARCH")).cloned().collect::<Vec<_>>();
            // Fiecare întrebare se oprește la mesajele rămase; oamenii siguri nu intră în niciuna.
            assert_eq!(searches(&b), [
                "UID SEARCH UID 20:24 X-GM-RAW \"category:updates OR category:social OR category:reservations OR category:purchases\"",
                "UID SEARCH UID 20:24 X-GM-RAW \"category:promotions\"",
                "UID SEARCH UID 24:24 X-GM-RAW \"category:forums\"",
            ]);
            // Destinatarii din Trimise s-au citit o dată, fără ca dosarul să pară descărcat.
            let sent = |b: &Bench| b.fake.borrow().count("SELECT \"[Gmail]/Trimise\"");
            assert_eq!((sent(&b), b.within("[Gmail]/Trimise").len()), (1, 0));
            b.visit(Vec::new()).await.unwrap();
            assert_eq!((searches(&b).len(), sent(&b)), (3, 1));

            // Un mesaj nou: cel mult trei întrebări scurte, după ce a fost anunțat. Niciuna pentru un om sigur.
            b.fake.borrow_mut().put(INBOX, 200, &[], from("dan@x.ro", "salut", "X-Mailer: iPhone Mail (1)\r\n"));
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(searches(&b).len(), 3);
            b.fake.borrow_mut().put(INBOX, 201, &[], from("autor@x.ro", "nou", LETTER));
            b.fake.borrow_mut().categories.insert("updates", vec![201]);
            b.visit(Vec::new()).await.unwrap();
            assert_eq!((searches(&b).len(), b.kind(201)), (4, Kind::Notification));
            assert!(searches(&b)[3].starts_with("UID SEARCH UID 201:201 "));
            assert_eq!(b.fake.borrow().wrong, [""; 0]);
            assert!(b.fake.borrow().folders.values().flatten().all(|m| m.flags.is_empty()));

            // Fără extensie nu se întreabă nimic; cu una care refuză, de două ori și gata.
            let plain = [Kind::Person, Kind::Newsletter, Kind::Newsletter, Kind::Person, Kind::Person];
            for gmail in [false, true] {
                let b = Bench::new(sorted_by_gmail()).nothing_ahead();
                b.fake.borrow_mut().gmail = gmail;
                b.fake.borrow_mut().refuse = Some(("UID SEARCH", "[CANNOT] nu"));
                for _ in 0..3 {
                    b.visit(Vec::new()).await.unwrap();
                }
                assert_eq!((searches(&b).len(), kinds(&b), b.failures()), (if gmail { 2 } else { 0 }, plain, 0));
            }
            // Ocupat: o dată la fiecare sincronizare, apoi răspunde.
            let b = Bench::new(sorted_by_gmail()).nothing_ahead();
            b.fake.borrow_mut().refuse = Some(("UID SEARCH", "[UNAVAILABLE] mai târziu"));
            for n in 1..=4 {
                b.visit(Vec::new()).await.unwrap();
                assert_eq!(searches(&b).len(), n);
            }
            b.fake.borrow_mut().refuse = None;
            b.visit(Vec::new()).await.unwrap();
            assert_eq!(kinds(&b), BY_GMAIL);
        })
        .await;
    }

    #[tokio::test]
    async fn a_stubborn_sent_folder_is_left_alone() {
        local(async {
            let sent = "SELECT \"[Gmail]/Trimise\"";
            for (text, most) in [("[CANNOT] nu", 2), ("[INUSE] ocupat", 5)] {
                let b = Bench::new(sorted_by_gmail()).nothing_ahead();
                b.fake.borrow_mut().refuse = Some((sent, text));
                for _ in 0..5 {
                    b.visit(Vec::new()).await.unwrap();
                }
                assert_eq!((b.fake.borrow().count(sent), b.kind(24)), (most, Kind::Newsletter), "{text}");
            }
            let b = Bench::new(sorted_by_gmail()).nothing_ahead();
            for good in [false, false, true] {
                b.fake.borrow_mut().cut = Some((sent, false));
                assert_eq!(b.visit(Vec::new()).await.is_ok(), good);
            }
            // Deschis de utilizator, își spune singur destinatarii.
            b.fake.borrow_mut().cut = None;
            b.visit(vec![b.open("[Gmail]/Trimise")]).await.unwrap();
            assert_eq!(b.kind(24), Kind::Person);
        })
        .await;
    }

    /// Orice comandă ar cădea, la sfârșit fiecare mesaj e în grupul lui, iar nimic nu s-a schimbat pe
    /// server.
    #[tokio::test]
    async fn interrupted_sorting_is_picked_up_again() {
        let mut cases = 0;
        for fault in [Fault::CutBefore, Fault::CutAfter, Fault::Refused, Fault::Busy] {
            for n in 0.. {
                let fired = local(async {
                    let b = Bench::new(sorted_by_gmail()).nothing_ahead();
                    b.sync().await.unwrap(); // antetele, fără nimic din ce urmează
                    b.store().forget_signals();
                    b.fake.borrow_mut().log.clear();
                    b.fake.borrow_mut().fault = Some((n, fault));
                    let first = b.visit(Vec::new()).await;
                    let fired = b.fake.borrow_mut().fault.take().is_none();
                    if matches!(fault, Fault::CutBefore | Fault::CutAfter) {
                        assert_eq!(first.is_err(), fired, "{fault:?} {n}");
                    }
                    for _ in 0..2 {
                        b.visit(Vec::new()).await.unwrap();
                    }
                    assert_eq!([20, 21, 22, 23, 24].map(|uid| b.kind(uid)), BY_GMAIL, "{fault:?} {n}");
                    assert_eq!((b.unsorted(), b.failures()), (0, 0), "{fault:?} {n}");
                    assert_eq!(b.fake.borrow().wrong, [""; 0]);
                    assert!(b.fake.borrow().folders.values().flatten().all(|m| m.flags.is_empty()));
                    fired
                })
                .await;
                if !fired {
                    assert!(n > 8, "{n}");
                    break;
                }
                cases += 1;
            }
        }
        assert!(cases > 35, "{cases}");
    }
}
