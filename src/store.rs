//! Baza de date locală. Mesajele stau pe disc; în memorie ajunge doar ce se afișează.

use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use gtk::glib;
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Result, Row, ToSql, Transaction, TransactionBehavior, params,
    params_from_iter,
};

use crate::compose::Person;
use crate::imap::{MAX_ADDRESS, MAX_NAME, MAX_SUBJECT};
use crate::invite::{self, Answer};
use crate::kinds::{self, Category, Evidence, Signals};
use crate::login::Login;
use crate::model::{
    Account, Content, Draft, Filter, Flags, Folder, Header, Kind, Mark, Message, NewAccount, Part, Place, Role, Scope,
    Sort, Thread,
};
pub use crate::model::Listed;
use crate::provider::Provider;
use crate::rules::{Action, Field, Rule};
use crate::{rich, text};

/// Pașii bazei de date, în ordine. Un pas publicat nu se mai modifică.
const MIGRATIONS: [&str; 6] = [
    include_str!("schema.sql"),
    include_str!("schema_v2.sql"),
    include_str!("schema_v3.sql"),
    include_str!("schema_v4.sql"),
    include_str!("schema_v5.sql"),
    include_str!("schema_v6.sql"),
];
/// Ordinea în care conturile primesc culori, ca primele să difere cât mai mult.
const COLOR_ORDER: [u8; 8] = [0, 4, 3, 5, 2, 6, 1, 7];
/// Câte mesaje încarcă lista deodată, dacă utilizatorul nu a cerut mai multe.
pub const PAGE: usize = 2000;
/// Câte mesaje recente se țin sincronizate într-un dosar și câte vin deodată la „mai vechi”.
pub const DEPTH: u32 = 500;
/// Felul în care e salvat conținutul; 0 e al versiunilor fără html și atașamente, iar -1 al celor
/// deschise înainte să se citească și invitațiile.
const CONTENT_VERSION: i64 = 1;
/// Adus din timp și încă nedeschis de nimeni; tot întreg. Doar acesta se șterge după o vreme.
const AHEAD_VERSION: i64 = 2;
pub const MAX_HTML: usize = 1024 * 1024;
/// Imaginile din text păstrate local: una, respectiv toate ale unui mesaj.
pub const MAX_IMAGE: usize = 1024 * 1024;
pub const MAX_IMAGES: usize = 3 * 1024 * 1024;
const PREVIEW_CHARS: usize = 160;
/// Pentru câte mesaje, cele mai noi dintr-un dosar, se aduce singur rândul de sub subiect.
pub const GLIMPSES: usize = 60;
/// După atâtea încercări, rândul lipsește până când mesajul e deschis.
const GLIMPSE_TRIES: u8 = 2;
/// La fel pentru antetul după care se află de la cine e un mesaj și pentru lista celor cărora li s-a scris.
const SORT_TRIES: u8 = 2;
/// Cât din References se ține minte pentru conversații: începutul firului și ultimele.
const MAX_LINKS: usize = 40;
const MAX_LINK: usize = 500;
/// Câte mesaje are cel mult o conversație.
const CONVERSATION: usize = 200;
/// Cât poate ține baza un program de AI cu o singură cerere: mai puțin decât așteaptă `remove_account` ca să
/// scoată de tot mesajele de pe disc.
const AI_LIMIT: Duration = Duration::from_secs(4);
const MAX_SIGNATURE: usize = 10_000;

/// Copia făcută înainte ca o versiune nouă să schimbe forma bazei de date.
fn backup_path(path: &Path) -> std::path::PathBuf {
    path.with_extension("db.backup")
}

/// După două săptămâni fără probleme, copia doar ar ocupa loc.
fn drop_old_backup(path: &Path) {
    let copy = backup_path(path);
    let age = std::fs::metadata(&copy).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if age.is_some_and(|age| age > Duration::from_secs(14 * 86_400)) {
        let _ = std::fs::remove_file(copy);
    }
}

pub struct Store {
    db: Connection,
    /// Cât trăiește, cronometrul lui `open_for_ai` așteaptă.
    _limit: Option<mpsc::Sender<()>>,
}

/// De ce nu poate citi un program de AI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    /// Niciun cont ales.
    Off,
    /// Baza încă nu există.
    Missing,
    /// E a unei versiuni mai vechi: o aduce la zi doar programul însuși.
    Old,
    /// E a unei versiuni mai noi decât cea care citește.
    New,
    /// A trecut de `AI_LIMIT`: s-a căutat prea larg.
    Slow,
    Failed,
}

impl From<rusqlite::Error> for Closed {
    fn from(e: rusqlite::Error) -> Self {
        if e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) { Self::Slow } else { Self::Failed }
    }
}

/// Pe un server fără MOVE: ce se știe despre copia unui mesaj care se mută.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copying {
    No,
    Done,
    /// O copiere, respectiv două, au rămas fără răspuns.
    Unknown,
    UnknownTwice,
}

/// Cât din conținutul unui mesaj e deja aici.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// Nimic, sau doar textul salvat de o versiune veche.
    Nothing,
    /// Începutul: textul întreg, dar poate nu toate atașamentele. Restul se cere la deschidere.
    Start,
    Whole,
}

/// Un mesaj al cărui conținut merită adus din timp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub id: i64,
    pub folder: i64,
    pub uid: u32,
    /// Îi lipsește și rândul din listă.
    pub bare: bool,
}

/// Un dosar văzut de motor, cu starea sincronizării.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderState {
    pub id: i64,
    pub account_id: i64,
    /// Numele brut de pe server.
    pub name: String,
    pub role: Role,
    pub uid_validity: Option<u32>,
    /// Până la câte mesaje de la cel mai nou s-au descărcat, la cererea utilizatorului.
    pub depth: u32,
    /// Mesajele lui au fost descărcate cel puțin o dată.
    pub synced: bool,
    /// Pe server sunt și altele, mai vechi.
    pub more: bool,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if (1..MIGRATIONS.len() as i64).contains(&version) {
            // Fără copie nu se face trecerea la forma nouă.
            let copy = backup_path(path);
            let _ = std::fs::remove_file(&copy);
            if let Err(e) = db.execute("VACUUM INTO ?1", [copy.to_string_lossy()]) {
                // O copie pe jumătate nu folosește nimănui și ține discul plin.
                let _ = std::fs::remove_file(&copy);
                let _ = std::fs::remove_file(path.with_extension("db.backup-journal"));
                return Err(e);
            }
        } else {
            drop_old_backup(path);
        }
        Self::init(db)
    }

    /// Tranzacție de scriere. Immediate, fiindcă una care citește întâi și scrie
    /// apoi eșuează pe loc dacă celălalt fir a scris între timp.
    fn write(&mut self) -> Result<Transaction<'_>> {
        self.db.transaction_with_behavior(TransactionBehavior::Immediate)
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn init(mut db: Connection) -> Result<Self> {
        // Interfața citește în timp ce sincronizarea scrie, din alt fir.
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "secure_delete", true)?; // textul șters nu rămâne în fișier
        db.pragma_update(None, "cache_size", -2000)?; // 2 MB

        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let version = version as usize;
        if version > MIGRATIONS.len() {
            // Fișierul a fost scris de o versiune mai nouă; nu îl stricăm.
            return Err(rusqlite::Error::InvalidQuery);
        }
        for (step, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            tx.execute_batch(sql)?;
            if step == 3 {
                link_everything(&tx)?;
            }
            if step == 4 {
                know_everyone(&tx)?;
            }
            tx.pragma_update(None, "user_version", step as i64 + 1)?;
        }
        tx.commit()?;
        Ok(Self { db, _limit: None })
    }

    /// Baza pentru un program de AI: doar de citit și doar conturile alese, fără Spam, Coș și ciorne. Se
    /// deschide la fiecare cerere și se închide după ea, ca alegerea să fie mereu cea de acum.
    pub fn open_for_ai(path: &Path, allowed: impl Fn(&Account) -> bool) -> std::result::Result<Self, Closed> {
        Self::open_within(path, allowed, AI_LIMIT)
    }

    fn open_within(path: &Path, allowed: impl Fn(&Account) -> bool, limit: Duration) -> std::result::Result<Self, Closed> {
        if !path.exists() {
            return Err(Closed::Missing);
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.pragma_update(None, "cache_size", -2000)?;
        // Înaintea vederilor: schimbată după ele, setarea le-ar șterge.
        db.pragma_update(None, "temp_store", "MEMORY")?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version.cmp(&(MIGRATIONS.len() as i64)) {
            Ordering::Less => return Err(Closed::Old),
            Ordering::Greater => return Err(Closed::New),
            Ordering::Equal => {}
        }
        let mut store = Self { db, _limit: None };
        let accounts: Vec<i64> = store.accounts()?.iter().filter(|a| allowed(a)).map(|a| a.id).collect();
        // Mai departe, o listă goală de conturi ar însemna toate.
        if accounts.is_empty() {
            return Err(Closed::Off);
        }
        // SQLite oprește doar ce lucrează chiar atunci, deci după termen se cere mereu.
        let (keep, gone) = mpsc::channel();
        let handle = store.db.get_interrupt_handle();
        let watch = move || {
            let mut wait = limit;
            while gone.recv_timeout(wait) == Err(mpsc::RecvTimeoutError::Timeout) {
                handle.interrupt();
                wait = Duration::from_millis(50);
            }
        };
        std::thread::Builder::new().spawn(watch).map_err(|_| Closed::Failed)?;
        store._limit = Some(keep);
        store.narrow(&accounts)?;
        store.db.pragma_update(None, "query_only", true)?;
        if store.is_narrow()? { Ok(store) } else { Err(Closed::Failed) }
    }

    /// Pune peste tabele vederi cu aceleași nume, care arată doar ce au voie să vadă programele de AI. SQLite
    /// caută numele întâi printre ele, deci tot ce citește `Store` trece pe aici.
    fn narrow(&self, accounts: &[i64]) -> Result<()> {
        let list = |ids: &[i64]| ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let (accounts, closed) = (list(accounts), list(&self.closed_folders()?));
        // Un mesaj din Coș, din Spam, din ciorne sau pe drum spre ele nu apare nici prin copiile lui din alte
        // dosare, ca la Gmail; aceeași copie ca în `OTHER_COPIES`. Copiile se caută o singură dată, dinspre cele
        // ascunse, iar Message-ID-ul se ia din index: citite rând cu rând, mesajele ar ține multe secunde.
        self.db.execute_batch(&format!(
            "CREATE TEMP TABLE hidden (id INTEGER PRIMARY KEY);
             WITH gone (id) AS MATERIALIZED (
                 SELECT id FROM main.messages WHERE folder_id IN ({closed})
                 UNION SELECT id FROM main.messages WHERE target IN ('junk', 'trash', 'delete')
                 UNION SELECT id FROM main.messages WHERE target_folder IN ({closed})),
             shared (name) AS MATERIALIZED (
                 SELECT message_id FROM main.messages INDEXED BY messages_copies WHERE message_id <> ''
                 GROUP BY message_id HAVING sum(id IN (SELECT id FROM gone)) BETWEEN 1 AND count(*) - 1),
             copies AS MATERIALIZED (
                 SELECT m.id, f.account_id, s.name, m.from_addr, m.subject, m.id IN (SELECT id FROM gone) AS gone
                 FROM shared s CROSS JOIN main.messages m ON m.message_id = s.name AND m.message_id <> ''
                 JOIN main.folders f ON f.id = m.folder_id)
             INSERT INTO temp.hidden SELECT id FROM copies WHERE NOT gone AND (account_id, name, from_addr, subject) IN (
                 SELECT account_id, name, from_addr, subject FROM copies WHERE gone);
             CREATE TEMP VIEW accounts AS SELECT * FROM main.accounts WHERE id IN ({accounts});
             CREATE TEMP VIEW folders AS SELECT * FROM main.folders
                 WHERE account_id IN ({accounts}) AND listed AND role NOT IN ('junk', 'trash', 'drafts') AND id NOT IN ({closed});
             CREATE TEMP VIEW messages AS SELECT * FROM main.messages
                 WHERE target IS NULL AND +folder_id IN (SELECT id FROM temp.folders) AND id NOT IN (SELECT id FROM temp.hidden);
             CREATE TEMP VIEW parts AS SELECT * FROM main.parts p WHERE EXISTS (SELECT 1 FROM temp.messages WHERE id = p.message_id);
             CREATE TEMP VIEW invites AS SELECT * FROM main.invites i WHERE EXISTS (SELECT 1 FROM temp.messages WHERE id = i.message);"
        ))?;
        // Nu ajung la niciun program de AI: ciornele de aici, regulile, răspunsurile și cu cine a vorbit utilizatorul.
        for table in ["contacts", "outbox", "replies", "ruled", "rules", "senders"] {
            self.db.execute_batch(&format!("CREATE TEMP VIEW {table} AS SELECT * FROM main.{table} WHERE 0;"))?;
        }
        Ok(())
    }

    /// Toate vederile sunt la locul lor. Fără ele, aceleași nume ar însemna tabelele întregi.
    fn is_narrow(&self) -> Result<bool> {
        let made: Vec<String> =
            self.db.prepare("SELECT name FROM temp.sqlite_schema ORDER BY name")?.query_map([], |r| r.get(0))?.collect::<Result<_>>()?;
        Ok(made == AI_VIEWS)
    }

    /// Spam, Coș, ciorne și dosarele din ele. Un dosar șters cu tot cu mesaje ajunge în Coș cu rolul `Other`.
    fn closed_folders(&self) -> Result<Vec<i64>> {
        let all: Vec<(i64, i64, String, Role)> = self
            .db
            .prepare("SELECT id, account_id, name, role FROM folders")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, role(r, 3)?)))?
            .collect::<Result<_>>()?;
        let tops: Vec<_> = all.iter().filter(|(.., role)| matches!(role, Role::Junk | Role::Trash | Role::Drafts)).collect();
        Ok(all.iter().filter(|(_, account, name, _)| tops.iter().any(|(_, a, top, _)| a == account && within(name, top))).map(|(id, ..)| *id).collect())
    }

    /// Când s-a sincronizat ultima dată Inboxul fiecărui cont: (contul, secunde Unix). Lipsesc cele neștiute.
    pub fn synced(&self) -> Result<Vec<(i64, i64)>> {
        self.db
            .prepare("SELECT account_id, synced_at FROM folders WHERE role = 'inbox' AND synced_at > 0 ORDER BY account_id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    // --- conturi ---

    pub fn accounts(&self) -> Result<Vec<Account>> {
        self.db
            .prepare(&format!("{ACCOUNT_SELECT} ORDER BY id"))?
            .query_map([], account_from_row)?
            .collect()
    }

    pub fn account(&self, id: i64) -> Result<Option<Account>> {
        self.db
            .query_row(&format!("{ACCOUNT_SELECT} WHERE id = ?1"), [id], account_from_row)
            .optional()
    }

    pub fn has_account(&self, email: &str) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM accounts WHERE email = ?1 COLLATE NOCASE)",
            [email],
            |r| r.get(0),
        )
    }

    pub fn add_account(&self, a: &NewAccount) -> Result<i64> {
        let used: Vec<u8> = self
            .db
            .prepare("SELECT color FROM accounts")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_>>()?;
        // Prima culoare nefolosită; după ce se termină, se reiau.
        let color = COLOR_ORDER
            .into_iter()
            .find(|c| !used.contains(c))
            .unwrap_or(COLOR_ORDER[used.len() % COLOR_ORDER.len()]);
        self.db.execute(
            "INSERT INTO accounts (name, email, full_name, provider, username,
                                   imap_host, imap_port, smtp_host, smtp_port, color, login)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                a.name,
                a.email,
                a.full_name,
                a.provider.id(),
                a.username,
                a.imap_host,
                a.imap_port,
                a.smtp_host,
                a.smtp_port,
                color,
                a.login.id()
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// Numele din aplicație și numele afișat destinatarilor.
    pub fn rename_account(&self, id: i64, name: &str, full_name: &str) -> Result<()> {
        self.db.execute(
            "UPDATE accounts SET name = ?2, full_name = ?3 WHERE id = ?1",
            params![id, name, full_name],
        )?;
        Ok(())
    }

    pub fn set_color(&self, id: i64, color: u8) -> Result<()> {
        self.db
            .execute("UPDATE accounts SET color = ?2 WHERE id = ?1", params![id, color])?;
        Ok(())
    }

    pub fn set_login(&self, id: i64, login: Login) -> Result<()> {
        self.db.execute("UPDATE accounts SET login = ?2 WHERE id = ?1", params![id, login.id()])?;
        Ok(())
    }

    /// Semnătura contului, cu orice fel de rânduri.
    pub fn set_signature(&self, id: i64, signature: &str) -> Result<()> {
        let clean = signature.replace("\r\n", "\n").replace(['\r', '\0'], "");
        let clean = &clean[..clean.floor_char_boundary(MAX_SIGNATURE)];
        self.db.execute("UPDATE accounts SET signature = ?2 WHERE id = ?1", params![id, clean.trim_end()])?;
        Ok(())
    }

    pub fn remove_account(&self, id: i64) -> Result<()> {
        // Nu rămâne scris de la cine primea contul mesaje. Alegerile fără niciun mesaj aici pot fi ale
        // altui cont, deci pleacă abia odată cu ultimul.
        self.db.execute(
            "DELETE FROM senders WHERE NOT EXISTS (SELECT 1 FROM accounts WHERE id <> ?1)
                 OR (address IN (SELECT lower(m.from_addr) FROM messages m JOIN folders f ON f.id = m.folder_id WHERE f.account_id = ?1)
                     AND address NOT IN (SELECT lower(m.from_addr) FROM messages m JOIN folders f ON f.id = m.folder_id WHERE f.account_id <> ?1))",
            [id],
        )?;
        self.db.execute("DELETE FROM accounts WHERE id = ?1", [id])?;
        // Indexul de căutare și jurnalul mai țin textul șters. Contul e deja scos, deci o
        // eroare aici nu schimbă rezultatul.
        let _ = self.db.execute("INSERT INTO messages_fts (messages_fts) VALUES ('optimize')", []);
        let _ = self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        // Nici copia de dinaintea actualizării nu păstrează mesajele contului.
        if let Some(path) = self.db.path().filter(|p| !p.is_empty()) {
            let _ = std::fs::remove_file(backup_path(Path::new(path)));
        }
        Ok(())
    }

    // --- sincronizare ---

    /// Dosarul cu acest nume, creat dacă lipsește.
    pub fn folder(&self, account_id: i64, name: &str) -> Result<FolderState> {
        self.db.execute(
            "INSERT OR IGNORE INTO folders (account_id, name, role)
             VALUES (?1, ?2, CASE WHEN ?2 = 'INBOX' THEN 'inbox' ELSE 'other' END)",
            params![account_id, name],
        )?;
        self.db.query_row(
            &format!("{FOLDER_SELECT} WHERE account_id = ?1 AND name = ?2"),
            params![account_id, name],
            folder_state,
        )
    }

    /// Dosarul cu acest nume, doar dacă există deja.
    pub fn find_folder(&self, account_id: i64, name: &str) -> Result<Option<FolderState>> {
        let sql = format!("{FOLDER_SELECT} WHERE account_id = ?1 AND name = ?2");
        self.db.query_row(&sql, params![account_id, name], folder_state).optional()
    }

    pub fn folder_state(&self, folder_id: i64) -> Result<Option<FolderState>> {
        self.db.query_row(&format!("{FOLDER_SELECT} WHERE id = ?1"), [folder_id], folder_state).optional()
    }

    /// Ține lista de dosare la fel ca pe server, după un LIST reușit. Un rol are cel mult un
    /// dosar pe cont. Cele dispărute se șterg, cu mesaje cu tot, în afară de INBOX și de cele
    /// cu acțiuni neduse la capăt. Întoarce dacă s-a schimbat ceva.
    pub fn set_folders(&mut self, account_id: i64, listed: &[Listed]) -> Result<bool> {
        let tx = self.write()?;
        let mut changed = 0;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO folders (account_id, name, title, role) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (account_id, name) DO UPDATE
                 SET title = excluded.title, role = excluded.role, listed = 1
                 WHERE title <> excluded.title OR role <> excluded.role OR NOT listed",
            )?;
            for f in listed {
                let role = if f.name == "INBOX" { Role::Inbox } else { f.role };
                changed += stmt.execute(params![account_id, f.name, f.title, role.id()])?;
            }
        }
        let names: HashSet<&str> = listed.iter().map(|f| f.name.as_str()).collect();
        let known: Vec<(i64, String)> = tx
            .prepare("SELECT id, name FROM folders WHERE account_id = ?1 AND name <> 'INBOX'")?
            .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        for (id, _) in known.iter().filter(|(_, name)| !names.contains(name.as_str())) {
            let removed = tx.execute(
                "DELETE FROM folders WHERE id = ?1 AND NOT EXISTS (
                     SELECT 1 FROM messages WHERE folder_id = ?1
                        AND (want_seen IS NOT NULL OR want_flagged IS NOT NULL
                             OR want_answered IS NOT NULL OR target IS NOT NULL))",
                [id],
            )?;
            changed += removed;
            if removed == 0 {
                changed += tx.execute("UPDATE folders SET listed = 0 WHERE id = ?1 AND listed", [id])?;
            }
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Numerele spuse de STATUS. Întoarce dacă s-a schimbat ceva.
    pub fn set_status(&self, folder_id: i64, unread: u32, total: u32) -> Result<bool> {
        let changed = self.db.execute(
            &format!(
                "UPDATE folders SET (unread, total, local_unread, local_total) =
                        (SELECT ?2, ?3, s.unseen, s.count FROM ({SERVER_COUNTS}) s)
                 WHERE id = ?1 AND (unread, total, local_unread, local_total) IS NOT
                        (SELECT ?2, ?3, s.unseen, s.count FROM ({SERVER_COUNTS}) s)"
            ),
            params![folder_id, unread, total],
        )?;
        Ok(changed > 0)
    }

    /// Încheie o sincronizare reușită. `exists`: câte mesaje are dosarul pe server; `more`: unele
    /// sunt mai vechi decât cele verificate. Câte dintre acelea sunt necitite spune doar STATUS;
    /// până la următorul rămâne numărul știut.
    /// Întoarce dacă s-a schimbat ceva din ce arată bara laterală.
    pub fn finish_sync(&self, folder_id: i64, exists: u32, more: bool, now: i64) -> Result<bool> {
        let first = self.db.execute(
            "UPDATE folders SET synced_at = ?2 WHERE id = ?1 AND synced_at IS NULL",
            params![folder_id, now],
        )?;
        let numbers = format!(
            "SELECT ?3, s.unseen + CASE WHEN ?3 THEN max(0, unread - local_unread) ELSE 0 END,
                    ?2, s.unseen, s.count FROM ({SERVER_COUNTS}) s"
        );
        let changed = self.db.execute(
            &format!(
                "UPDATE folders SET (more, unread, total, local_unread, local_total) = ({numbers})
                 WHERE id = ?1 AND (more, unread, total, local_unread, local_total) IS NOT ({numbers})"
            ),
            params![folder_id, exists, more],
        )?;
        self.db.execute("UPDATE folders SET synced_at = ?2 WHERE id = ?1", params![folder_id, now])?;
        Ok(first + changed > 0)
    }

    /// Utilizatorul a cerut mesaje mai vechi, iar acum sunt aici cele mai noi `depth`.
    pub fn deepen(&self, folder_id: i64, depth: u32) -> Result<()> {
        self.db.execute("UPDATE folders SET depth = max(depth, ?2) WHERE id = ?1", params![folder_id, depth])?;
        Ok(())
    }

    /// Golește dosarul: serverul a renumerotat mesajele.
    pub fn reset_folder(&mut self, folder_id: i64, uid_validity: Option<u32>) -> Result<()> {
        let tx = self.write()?;
        tx.execute("DELETE FROM messages WHERE folder_id = ?1", [folder_id])?;
        tx.execute(
            "UPDATE folders SET uid_validity = ?2, synced_at = NULL, more = 0, depth = ?3,
                                local_unread = 0, local_total = 0
             WHERE id = ?1",
            params![folder_id, uid_validity, DEPTH],
        )?;
        tx.commit()
    }

    /// Mesajele știute de sincronizare. Cele găsite doar prin căutare lipsesc: vezi `strays`.
    pub fn flags(&self, folder_id: i64) -> Result<HashMap<u32, Flags>> {
        self.known_flags(folder_id, "NOT IN")
    }

    /// Mesajele vechi găsite pe server, în afara ferestrei sincronizate.
    pub fn strays(&self, folder_id: i64) -> Result<HashMap<u32, Flags>> {
        self.known_flags(folder_id, "IN")
    }

    fn known_flags(&self, folder_id: i64, among: &str) -> Result<HashMap<u32, Flags>> {
        self.db
            .prepare(&format!(
                "SELECT uid, seen, flagged, answered FROM messages
                 WHERE folder_id = ?1 AND id {among} (SELECT message FROM strays)"
            ))?
            .query_map([folder_id], |r| {
                Ok((
                    r.get(0)?,
                    Flags {
                        seen: r.get(1)?,
                        flagged: r.get(2)?,
                        answered: r.get(3)?,
                    },
                ))
            })?
            .collect()
    }

    pub fn insert_headers(&mut self, folder_id: i64, headers: &[Header]) -> Result<()> {
        let tx = self.write()?;
        add_headers(&tx, folder_id, headers, None)?;
        tx.commit()
    }

    /// Salvează mesaje găsite pe server, în afara ferestrei sincronizate. False: dosarul s-a
    /// renumerotat între timp, sau e un Inbox încă nesincronizat, deci nu s-a salvat nimic.
    pub fn insert_found(&mut self, folder_id: i64, validity: u32, headers: &[Header], now: i64) -> Result<bool> {
        let tx = self.write()?;
        let fits = tx.execute(
            "UPDATE folders SET uid_validity = ?2
             WHERE id = ?1 AND (uid_validity = ?2 OR (uid_validity IS NULL AND role <> 'inbox'))",
            params![folder_id, validity],
        )?;
        if fits == 0 {
            return Ok(false);
        }
        add_headers(&tx, folder_id, headers, Some(now))?;
        tx.commit()?;
        Ok(true)
    }

    /// Care dintre aceste uid-uri sunt aici, oricum ar fi ajuns.
    pub fn known_uids(&self, folder_id: i64, uids: &[u32]) -> Result<HashSet<u32>> {
        let mut stmt = self.db.prepare("SELECT 1 FROM messages WHERE folder_id = ?1 AND uid = ?2")?;
        let mut known = HashSet::new();
        for uid in uids {
            if stmt.exists(params![folder_id, uid])? {
                known.insert(*uid);
            }
        }
        Ok(known)
    }

    /// Mesajele cu aceste uid-uri și copiile lor din celelalte dosare ale contului: lista o alege pe
    /// cea mai proaspătă.
    pub fn found_ids(&self, folder_id: i64, uids: &[u32]) -> Result<Vec<i64>> {
        let own = "SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2";
        let mut stmt = self.db.prepare(&format!("{own} UNION {OTHER_COPIES}"))?;
        let mut found = Vec::new();
        for uid in uids {
            for id in stmt.query_map(params![folder_id, uid], |r| r.get(0))? {
                found.push(id?);
            }
        }
        Ok(found)
    }

    /// Mesaje deja găsite care au ieșit iar la căutare: starea lor de acum și încă o vreme de păstrat.
    pub fn refresh_strays(&mut self, folder_id: i64, found: &[(u32, Flags)], now: i64) -> Result<()> {
        let tx = self.write()?;
        for (uid, f) in found {
            if tx.execute(&format!("UPDATE strays SET at = ?3 WHERE {STRAY}"), params![folder_id, uid, now])? > 0 {
                tx.execute(SET_FLAGS, params![folder_id, uid, f.seen, f.flagged, f.answered])?;
            }
        }
        tx.commit()
    }

    /// Șterge de aici un mesaj găsit prin căutare care nu mai e pe server. False: e un mesaj ca oricare
    /// altul, sau are o acțiune nedusă la capăt.
    pub fn drop_stray(&mut self, message_id: i64) -> Result<bool> {
        let tx = self.write()?;
        let sql = format!("SELECT m.id FROM messages m WHERE m.id = ?1 AND {STRAYS_AT_REST}");
        let there = tx.query_row(&sql, [message_id], |_| Ok(())).optional()?.is_some();
        if there {
            tx.execute("DELETE FROM messages WHERE id = ?1", [message_id])?;
        }
        tx.commit()?;
        Ok(there)
    }

    /// Uită mesajele pe care căutările nu le-au mai găsit de la `before`, cel mult `limit` deodată. Rămân
    /// cele de care utilizatorul are nevoie: cu stea, amânate, cu o acțiune sau un răspuns început.
    pub fn forget_strays(&mut self, before: i64, limit: usize) -> Result<usize> {
        let tx = self.write()?;
        let old: Vec<i64> = tx
            .prepare(&format!(
                "SELECT m.id FROM strays s JOIN messages m ON m.id = s.message
                 WHERE s.at < ?1 AND NOT m.flagged AND m.snoozed_until IS NULL AND {STRAYS_AT_REST}
                   AND NOT EXISTS (SELECT 1 FROM outbox WHERE answers = m.id)
                 ORDER BY s.at LIMIT ?2"
            ))?
            .query_map(params![before, limit as i64], |r| r.get(0))?
            .collect::<Result<_>>()?;
        for id in &old {
            tx.execute("DELETE FROM messages WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(old.len())
    }

    /// Dosarele (cont, dosar) cu mesaje cu stea găsite prin căutare.
    pub fn starred_strays(&self) -> Result<Vec<(i64, i64)>> {
        let sql = "SELECT DISTINCT f.account_id, f.id FROM strays s JOIN messages m ON m.id = s.message
                   JOIN folders f ON f.id = m.folder_id WHERE m.flagged AND f.listed";
        self.db.prepare(sql)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }

    /// Un dosar niciodată sincronizat, renumerotat de server: ce s-a găsit în el nu mai înseamnă nimic.
    /// False: dosarul e sincronizat sau are acțiuni neduse la capăt, deci hotărăște sincronizarea.
    pub fn forget_found(&mut self, folder_id: i64) -> Result<bool> {
        let idle: bool = self.db.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM folders WHERE id = ?1 AND synced_at IS NOT NULL)
                AND NOT EXISTS (SELECT 1 FROM messages WHERE folder_id = ?1
                                AND (want_seen IS NOT NULL OR want_flagged IS NOT NULL
                                     OR want_answered IS NOT NULL OR target IS NOT NULL))",
            [folder_id],
            |r| r.get(0),
        )?;
        if idle {
            self.reset_folder(folder_id, None)?;
        }
        Ok(idle)
    }

    pub fn apply_changes(
        &mut self,
        folder_id: i64,
        changed: &[(u32, Flags)],
        removed: &[u32],
    ) -> Result<()> {
        let tx = self.write()?;
        let place = Origin::of(&tx, folder_id)?;
        for (uid, f) in changed {
            tx.execute(SET_FLAGS, params![folder_id, uid, f.seen, f.flagged, f.answered])?;
            if let Some(place) = place.as_ref().filter(|_| f.answered) {
                let sql = "SELECT from_addr FROM messages WHERE folder_id = ?1 AND uid = ?2";
                let sender: Option<String> = tx.query_row(sql, params![folder_id, uid], |r| r.get(0)).optional()?;
                know(&tx, place.account, sender.as_deref())?;
            }
        }
        for uid in removed {
            tx.execute(
                "DELETE FROM messages WHERE folder_id = ?1 AND uid = ?2",
                params![folder_id, uid],
            )?;
        }
        tx.commit()
    }

    // --- citire ---

    /// Dosarele tuturor conturilor, în ordinea din bara laterală.
    pub fn folders(&self) -> Result<Vec<Folder>> {
        let mut folders = self
            .db
            .prepare(
                "SELECT f.id, f.account_id, f.name, f.title, f.role,
                        max(0, f.unread - f.local_unread + coalesce(c.unseen, 0)),
                        max(0, f.total - f.local_total + coalesce(c.count, 0)),
                        f.synced_at IS NOT NULL, f.more
                 FROM folders f LEFT JOIN (
                     SELECT folder_id, count(*) AS count, sum(NOT coalesce(want_seen, seen)) AS unseen
                     FROM messages WHERE target IS NULL AND NOT asleep
                         AND id NOT IN (SELECT message FROM strays) GROUP BY folder_id
                 ) c ON c.folder_id = f.id
                 WHERE f.listed",
            )?
            .query_map([], |r| {
                let (name, title): (String, String) = (r.get(2)?, r.get(3)?);
                Ok(Folder {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    title: if title.is_empty() { name.clone() } else { title },
                    name,
                    role: role(r, 4)?,
                    unread: r.get(5)?,
                    total: r.get(6)?,
                    synced: r.get(7)?,
                    more: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        let place = |role| Role::ALL.iter().position(|r| *r == role);
        folders.sort_by_cached_key(|f| (f.account_id, place(f.role), text::sort_key(&f.title), f.id));
        Ok(folders)
    }

    /// Câte mesaje arată lista cel mult. Un dosar din care s-au cerut mesaje mai vechi le arată pe toate.
    fn limit(&self, filter: &Filter) -> Result<usize> {
        if filter.only > 0 {
            return Ok(filter.only);
        }
        let (role, folder) = match filter.scope {
            Scope::Role(role) => (Some(role.id()), None),
            Scope::Folder(id) => (None, Some(id)),
            Scope::Everywhere | Scope::Snoozed => (None, None),
        };
        let deeper: bool = self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM folders WHERE depth > ?1 AND (?2 IS NULL OR role = ?2)
                                                    AND (?3 IS NULL OR id = ?3))",
            params![DEPTH, role, folder],
            |r| r.get(0),
        )?;
        Ok(if deeper { usize::MAX } else { PAGE.max(filter.most) })
    }

    pub fn messages(&self, filter: &Filter) -> Result<Vec<Message>> {
        let mut sql = format!("{MESSAGE_SELECT} WHERE m.target IS NULL");
        sql += if filter.scope == Scope::Snoozed { " AND m.asleep" } else { NOT_ASLEEP };
        let mut args: Vec<Box<dyn ToSql>> = Vec::new();
        // Câteva mesaje, pentru un program de AI: de la cel mai nou, prin indexul listei. Ce nu intră în listă se află
        // tot din indexuri, fără să se citească mesajul; „+” oprește SQLite să o ia pe alt drum.
        let few = filter.only > 0;
        if few {
            sql = sql.replacen("JOIN", "CROSS JOIN", 1);
            sql += " AND +m.id IN (SELECT id FROM messages WHERE target IS NULL";
            sql += if filter.scope == Scope::Snoozed { " AND asleep" } else { " AND NOT asleep" };
            sql += if filter.unread { " AND NOT coalesce(want_seen, seen)" } else { "" };
            match filter.scope {
                Scope::Role(role) => {
                    sql += " AND folder_id IN (SELECT id FROM folders WHERE role = ?)";
                    args.push(Box::new(role.id()));
                }
                Scope::Folder(id) => {
                    sql += " AND folder_id = ?";
                    args.push(Box::new(id));
                }
                Scope::Everywhere | Scope::Snoozed => {}
            }
            sql += ")";
        }
        let (mut matched, mut words) = search(&filter.text, false);
        let plain = matched.is_empty();
        if few {
            matched = matched.replace("m.id", "+m.id");
        }
        if !plain && !filter.found.is_empty() {
            let ids = filter.found.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            words.push(format!("[{ids}]"));
            // Prima formă merge direct prin index; celălalt fel de căutare citește oricum toate mesajele.
            matched = if matched == FTS_MATCH { FTS_OR_FOUND.to_owned() } else { format!(" AND ((1{matched}) OR m.id IN ({FOUND}))") };
        }
        if plain && matches!(filter.scope, Scope::Role(_) | Scope::Folder(_)) {
            sql += IN_WINDOW;
        }
        let words = words.into_iter().map(|word| Box::new(word) as Box<dyn ToSql>);
        match filter.scope {
            Scope::Role(role) => {
                sql += " AND f.role = ?";
                args.push(Box::new(role.id()));
            }
            Scope::Folder(id) => {
                sql += " AND m.folder_id = ?";
                args.push(Box::new(id));
            }
            Scope::Everywhere if few => {
                sql += &matched;
                sql += &FIRST_COPY.replace("{found}", &matched.replace("m.", "o."));
                args.extend(words.clone().chain(words.clone()));
            }
            Scope::Everywhere => {
                let mut found = matched.clone();
                args.extend(words.clone());
                if filter.starred {
                    // La Gmail copiile sunt același mesaj, deci hotărăște cea mai proaspătă; în
                    // rest fiecare copie are steaua ei.
                    let marks = vec!["?"; filter.keep.len()].join(",");
                    found += &format!(
                        " AND (coalesce(m.want_flagged, m.flagged) OR m.id IN ({marks})
                               OR (SELECT provider FROM accounts WHERE id = f.account_id) = 'gmail')"
                    );
                    args.extend(filter.keep.iter().map(|id| Box::new(*id) as Box<dyn ToSql>));
                }
                sql += &format!(" AND m.id IN ({})", UNIQUE_COPIES.replace("{found}", &found));
            }
            Scope::Snoozed => {}
        }
        if !filter.accounts.is_empty() {
            let marks = vec!["?"; filter.accounts.len()].join(",");
            sql += &format!(" AND f.account_id IN ({marks})");
            args.extend(filter.accounts.iter().map(|id| Box::new(*id) as Box<dyn ToSql>));
        }
        if let Some(sender) = &filter.sender {
            sql += " AND m.from_addr = ? COLLATE NOCASE";
            args.push(Box::new(sender.clone()));
        }
        if filter.unread {
            let marks = vec!["?"; filter.keep.len()].join(",");
            sql += &format!(" AND (NOT coalesce(m.want_seen, m.seen) OR m.id IN ({marks}))");
            args.extend(filter.keep.iter().map(|id| Box::new(*id) as Box<dyn ToSql>));
        }
        if filter.starred {
            let marks = vec!["?"; filter.keep.len()].join(",");
            sql += &format!(" AND (coalesce(m.want_flagged, m.flagged) OR m.id IN ({marks}))");
            args.extend(filter.keep.iter().map(|id| Box::new(*id) as Box<dyn ToSql>));
        }
        if filter.attachments {
            sql += " AND m.has_attachments";
        }
        if let Some(since) = filter.since {
            sql += &format!(" AND {WHEN} >= ?");
            args.push(Box::new(since));
        }
        if let Some(until) = filter.until {
            sql += &format!(" AND {WHEN} < ?");
            args.push(Box::new(until));
        }
        if filter.scope != Scope::Everywhere {
            sql += &matched;
            args.extend(words);
        }
        sql += &match filter.sort {
            // La cele amânate contează care se întoarce prima.
            Sort::Newest if filter.scope == Scope::Snoozed => format!(" ORDER BY {WHEN}, m.id"),
            Sort::Newest | Sort::Sender | Sort::Subject => format!(" ORDER BY {WHEN} DESC, m.id DESC"),
            Sort::Oldest => format!(" ORDER BY {WHEN}, m.id"),
            Sort::Unread => format!(" ORDER BY is_seen, {WHEN} DESC, m.id DESC"),
        };
        let limit = self.limit(filter)?;
        let by_text = matches!(filter.sort, Sort::Sender | Sort::Subject);
        // SQLite nu știe alfabetul românesc: ordinea după text se face aici, deci abia apoi se taie.
        if !by_text && let Ok(limit) = i64::try_from(limit) {
            sql += " LIMIT ?";
            args.push(Box::new(limit));
        }

        let mut found = self
            .db
            .prepare(&sql)?
            .query_map(params_from_iter(args), message_from_row)?
            .collect::<Result<Vec<_>>>()?;
        if by_text {
            // Ordonare stabilă: la aceeași cheie rămân primele cele mai noi.
            found.sort_by_cached_key(|m| m.sort_key(filter.sort));
            found.truncate(limit);
        }
        Ok(found)
    }

    pub fn message(&self, id: i64) -> Result<Option<Message>> {
        self.db.query_row(&format!("{MESSAGE_SELECT} WHERE m.id = ?1"), [id], message_from_row).optional()
    }

    /// Conversația din care face parte mesajul, cele mai vechi primele: tot ce se leagă prin
    /// Message-ID și References în același cont, și ce a scris utilizatorul. Fără Spam și Coș,
    /// în afară de mesajul cerut, care e mereu în listă. Copiile din alte dosare apar o dată.
    pub fn conversation(&self, id: i64) -> Result<Vec<Message>> {
        /// Oricâte legături ar inventa un expeditor, căutarea se oprește.
        const IDS: usize = 600;
        let Some(opened) = self.message(id)? else { return Ok(Vec::new()) };
        let near = "JOIN folders f ON f.id = m.folder_id
             WHERE f.account_id = ?2 AND f.role NOT IN ('junk', 'trash') AND m.target IS NULL";
        let limit = 4 * CONVERSATION;
        // Mesajul cu acest Message-ID, respectiv cele care îl pomenesc.
        let mut named = self.db.prepare(&format!(
            "SELECT m.id FROM messages m {near} AND m.message_id = ?1 AND m.message_id <> '' LIMIT {limit}"
        ))?;
        let mut citing = self.db.prepare(&format!(
            "SELECT m.id FROM links l JOIN messages m ON m.id = l.message {near} AND l.ref = ?1 LIMIT {limit}"
        ))?;
        let mut cited = self.db.prepare("SELECT ref FROM links WHERE message = ?1")?;
        let mut own = self.db.prepare("SELECT coalesce(message_id, '') FROM messages WHERE id = ?1")?;

        // Message-ID-urile de urmat, cele mai apropiate primele: pomenit de cineva sau doar al
        // unui mesaj găsit. Unii expeditori folosesc același Message-ID la toate mesajele, deci
        // cele cu același nume, dar nepomenite, nu fac parte din conversație.
        let mut queue: VecDeque<(String, bool)> = VecDeque::new();
        let mut follow = |id: i64, queue: &mut VecDeque<_>| -> Result<String> {
            let name: String = own.query_row([id], |r| r.get(0))?;
            if !name.is_empty() {
                queue.push_back((name.clone(), false));
            }
            for name in cited.query_map([id], |r| r.get(0))? {
                queue.push_back((name?, true));
            }
            Ok(name)
        };
        let copy = |name: String, m: &Message| {
            let alone = if name.is_empty() { m.id } else { 0 };
            (name, alone, m.header.from_addr.clone(), m.header.subject.clone())
        };
        let rank = |role: Role| Role::ALL.iter().position(|r| *r == role).map(|at| (role == Role::Archive, at));

        let mut rows = HashSet::from([id]);
        let mut copies = HashMap::from([(copy(follow(id, &mut queue)?, &opened), 0)]);
        let mut found = vec![opened];
        let mut names = HashSet::new();
        while let Some((name, mentioned)) = queue.pop_front() {
            if names.len() >= IDS || found.len() >= CONVERSATION {
                break;
            }
            if !names.insert((name.clone(), mentioned)) {
                continue;
            }
            let of = params![name, found[0].account_id];
            let mut ids: Vec<i64> = citing.query_map(of, |r| r.get(0))?.collect::<Result<_>>()?;
            if mentioned {
                ids.extend(named.query_map(of, |r| r.get(0))?.collect::<Result<Vec<i64>>>()?);
            }
            for id in ids {
                if found.len() >= CONVERSATION || !rows.insert(id) {
                    continue;
                }
                let Some(m) = self.message(id)? else { continue };
                match copies.entry(copy(follow(id, &mut queue)?, &m)) {
                    Entry::Vacant(place) => {
                        place.insert(found.len());
                        found.push(m);
                    }
                    Entry::Occupied(at) if *at.get() > 0 && rank(m.role) < rank(found[*at.get()].role) => {
                        found[*at.get()] = m;
                    }
                    Entry::Occupied(_) => {}
                }
            }
        }
        found.sort_by_key(|m| (m.header.date, m.id));
        Ok(found)
    }

    /// Dintre aceste mesaje, cele care mai sunt la locul lor și dacă sunt citite.
    pub fn standing(&self, ids: &[i64]) -> Result<HashMap<i64, bool>> {
        let marks = vec!["?"; ids.len()].join(",");
        self.db
            .prepare(&format!(
                "SELECT id, coalesce(want_seen, seen) FROM messages WHERE id IN ({marks}) AND target IS NULL AND NOT asleep"
            ))?
            .query_map(params_from_iter(ids), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    /// Cele mai noi mesaje necitite din toate inboxurile.
    pub fn newest_unread(&self, count: u32) -> Result<Vec<Message>> {
        let sql = format!(
            "{MESSAGE_SELECT} WHERE m.target IS NULL {NOT_ASLEEP} {IN_WINDOW} AND f.role = 'inbox' AND NOT coalesce(m.want_seen, m.seen)
             ORDER BY {WHEN} DESC, m.id DESC LIMIT ?1"
        );
        self.db.prepare_cached(&sql)?.query_map([count], message_from_row)?.collect()
    }

    /// Mesajele noi, pentru notificare, cele mai recente primele.
    pub fn by_uid(&self, folder_id: i64, uids: &[u32]) -> Result<Vec<Message>> {
        let mut found = Vec::new();
        let mut stmt = self.db.prepare(&format!(
            "SELECT m.id, f.account_id, m.from_name, m.from_addr, m.subject, m.date, f.role, m.preview, {KIND}
             FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.folder_id = ?1 AND m.uid = ?2 AND m.target IS NULL AND NOT m.asleep"
        ))?;
        for uid in uids {
            let message = stmt.query_row(params![folder_id, uid], |r| {
                let role = role(r, 6)?;
                let header = Header {
                    uid: *uid,
                    from_name: short(r.get(2)?, MAX_NAME),
                    from_addr: addresses(r.get(3)?),
                    subject: short(r.get(4)?, MAX_SUBJECT),
                    date: r.get(5)?,
                    ..Default::default()
                };
                Ok(Message {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    folder_id,
                    role,
                    kind: kind(r.get(8)?, role, &header),
                    header,
                    preview: r.get(7)?,
                    snoozed: None,
                })
            });
            found.extend(message.optional()?);
        }
        found.sort_by_key(|m| std::cmp::Reverse(m.header.date));
        Ok(found)
    }

    /// Expeditori (nume, adresă) care se potrivesc cu textul, cei mai recenți primii. Fără cei
    /// din Spam, fiindcă lista completează și destinatarii unui mesaj nou.
    pub fn senders(&self, text: &str, limit: u32) -> Result<Vec<(String, String)>> {
        let (matched, words) = search(text, true);
        let mut args: Vec<&dyn ToSql> = words.iter().map(|word| word as &dyn ToSql).collect();
        args.push(&limit);
        self.db
            .prepare(&format!(
                "SELECT m.from_name, m.from_addr FROM messages m
                 WHERE m.from_addr <> '' AND m.target IS NULL
                   AND m.folder_id IN (SELECT id FROM folders
                                       WHERE role NOT IN ('junk', 'trash', 'sent', 'drafts')){matched}
                 GROUP BY lower(m.from_addr) ORDER BY max(m.date) DESC LIMIT ?"
            ))?
            .query_map(params_from_iter(args), |r| Ok((short(r.get(0)?, MAX_NAME), addresses(r.get(1)?))))?
            .collect()
    }

    /// Numărul de mesaje necitite din Inbox pentru fiecare cont.
    #[cfg(test)]
    pub fn unread(&self) -> Result<HashMap<i64, u32>> {
        self.db
            .prepare(
                "SELECT f.account_id, count(*) FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE f.role = 'inbox' AND NOT coalesce(m.want_seen, m.seen) AND m.target IS NULL
                 GROUP BY f.account_id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    pub fn body(&self, message_id: i64) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT body FROM messages WHERE id = ?1", [message_id], |r| r.get(0))
            .optional()?
            .flatten())
    }

    /// Conținut salvat ca de o versiune veche.
    #[cfg(test)]
    pub fn set_body(&self, message_id: i64, body: &str) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET body = ?2, preview = ?3 WHERE id = ?1",
            params![message_id, body, preview(body)],
        )?;
        Ok(())
    }

    /// Ca după trecerea de la prima versiune.
    #[cfg(test)]
    pub fn forget_ids(&self) {
        self.db.execute("UPDATE messages SET message_id = NULL", []).unwrap();
    }

    /// Ca după trecerea pe versiunea 5: antetele după care se grupează nu s-au citit.
    #[cfg(test)]
    pub fn forget_signals(&self) {
        self.db.execute("DELETE FROM sorting", []).unwrap();
    }

    #[cfg(test)]
    pub fn set_provider(&self, provider: &str) {
        self.db.execute("UPDATE accounts SET provider = ?1", [provider]).unwrap();
    }

    /// Ca și cum serverul ar amâna mutările de peste o oră.
    #[cfg(test)]
    pub fn age_busy(&self) {
        self.db.execute("UPDATE messages SET busy_since = busy_since - 3700", []).unwrap();
    }

    /// Conținutul unui mesaj, sau None dacă nu a fost descărcat niciodată.
    pub fn content(&self, message_id: i64) -> Result<Option<Content>> {
        let found = self
            .db
            .query_row(
                "SELECT body, html, partial, unsubscribe, (SELECT ics FROM invites WHERE message = messages.id)
                 FROM messages WHERE id = ?1",
                [message_id],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((Some(text), html, partial, unsubscribe, invite)) = found else { return Ok(None) };
        let parts = self
            .db
            .prepare("SELECT idx, name, mime, size, inline, cid FROM parts WHERE message_id = ?1 ORDER BY idx")?
            .query_map([message_id], |r| {
                Ok(Part {
                    index: r.get::<_, i64>(0)? as usize,
                    name: r.get(1)?,
                    mime: r.get(2)?,
                    size: r.get::<_, i64>(3)? as u64,
                    inline: r.get(4)?,
                    cid: r.get(5)?,
                })
            })?
            .collect::<Result<_>>()?;
        Ok(Some(Content { text, html, parts, partial, unsubscribe, invite }))
    }

    /// Conținut salvat de o versiune veche: se arată, dar merită cerut din nou serverului.
    pub fn needs_refresh(&self, message_id: i64) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1 AND body IS NOT NULL AND content_version < ?2)",
            params![message_id, CONTENT_VERSION],
            |r| r.get(0),
        )
    }

    /// Imaginile din text păstrate local: (Content-ID, tip, date).
    pub fn inline_images(&self, message_id: i64) -> Result<Vec<(String, String, Vec<u8>)>> {
        self.db
            .prepare(
                "SELECT cid, mime, data FROM parts
                 WHERE message_id = ?1 AND data IS NOT NULL ORDER BY idx",
            )?
            .query_map([message_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect()
    }

    /// Salvează conținutul descărcat. `images`: datele imaginilor din text, după `Part::index`;
    /// se păstrează doar cele mici. Un html prea mare se lasă deoparte.
    pub fn set_content(&mut self, message_id: i64, content: &Content, images: &[(usize, Vec<u8>)]) -> Result<()> {
        self.keep_content(message_id, content, images, CONTENT_VERSION)
    }

    /// La fel, pentru un mesaj pe care nu l-a deschis încă nimeni.
    pub fn set_ahead(&mut self, message_id: i64, content: &Content, images: &[(usize, Vec<u8>)]) -> Result<()> {
        self.keep_content(message_id, content, images, AHEAD_VERSION)
    }

    /// Doar începutul mesajului: se arată pe loc, ca un conținut vechi, iar la deschidere se cere
    /// tot (vezi `needs_refresh`).
    pub fn set_start(&mut self, message_id: i64, content: &Content, images: &[(usize, Vec<u8>)]) -> Result<()> {
        self.keep_content(message_id, &Content { partial: true, ..content.clone() }, images, 0)
    }

    fn keep_content(&mut self, message_id: i64, content: &Content, images: &[(usize, Vec<u8>)], version: i64) -> Result<()> {
        let html = content.html.as_ref().filter(|h| h.len() <= MAX_HTML);
        let tx = self.write()?;
        let known = tx.execute(
            "UPDATE messages SET body = ?2, preview = CASE WHEN ?3 <> '' THEN ?3 ELSE preview END,
                                 html = ?4, partial = ?5, content_version = ?6, unsubscribe = ?7
             WHERE id = ?1",
            params![
                message_id,
                content.text,
                rich::glimpse(&content.text, content.html.as_deref()),
                html,
                content.partial,
                version,
                content.unsubscribe
            ],
        )?;
        if known == 0 {
            return Ok(()); // mesajul a dispărut între timp
        }
        tx.execute("DELETE FROM parts WHERE message_id = ?1", [message_id])?;
        let mut room = MAX_IMAGES;
        for p in &content.parts {
            let small = |data: &&[u8]| data.len() <= MAX_IMAGE.min(room);
            let data = images.iter().find(|(index, _)| *index == p.index).map(|(_, data)| data.as_slice());
            let data = data.filter(|_| p.inline && !p.cid.is_empty()).filter(small);
            room -= data.map_or(0, <[u8]>::len);
            tx.execute(
                "INSERT INTO parts (message_id, idx, name, mime, size, inline, cid, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![message_id, p.index as i64, p.name, p.mime, p.size as i64, p.inline, p.cid, data],
            )?;
        }
        // Un mesaj nu se schimbă pe server: dacă acum lipsește, invitația știută rămâne bună.
        if let Some(ics) = &content.invite {
            tx.execute(
                "INSERT INTO invites (message, ics) VALUES (?1, ?2) ON CONFLICT (message) DO UPDATE SET ics = excluded.ics",
                params![message_id, ics],
            )?;
        }
        tx.commit()
    }

    // --- conținut adus din timp ---

    pub fn held(&self, message_id: i64) -> Result<Held> {
        let found = self.db.query_row(
            "SELECT body IS NOT NULL, content_version, partial FROM messages WHERE id = ?1",
            [message_id],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?)),
        );
        Ok(match found.optional()? {
            Some((true, version, _)) if version >= CONTENT_VERSION => Held::Whole,
            Some((true, _, true)) => Held::Start,
            _ => Held::Nothing,
        })
    }

    /// Dintre cele mai noi `newest` mesaje ale dosarului și cele mai noi `unread` necitite, cele
    /// fără conținut. Un necitit mai vechi de `since` nu mai e așteptat de nimeni.
    pub fn without_content(&self, folder_id: i64, newest: usize, unread: usize, since: i64) -> Result<Vec<i64>> {
        self.db
            .prepare(
                "SELECT id FROM messages
                 WHERE (body IS NULL OR (content_version = 0 AND partial = 0)) AND target IS NULL AND NOT asleep
                   AND (id IN (SELECT id FROM messages WHERE folder_id = ?1
                               ORDER BY date DESC, id DESC LIMIT ?2)
                        OR id IN (SELECT id FROM messages
                                  WHERE folder_id = ?1 AND NOT coalesce(want_seen, seen) AND date >= ?4
                                  ORDER BY date DESC, id DESC LIMIT ?3))
                 ORDER BY date DESC, id DESC",
            )?
            .query_map(params![folder_id, newest as i64, unread as i64, since], |r| r.get(0))?
            .collect()
    }

    /// Cele dintre mesajele date care nu au conținut, în ordinea dată.
    pub fn contents_missing(&self, ids: &[i64]) -> Result<Vec<Wanted>> {
        let mut stmt = self.db.prepare(
            "SELECT id, folder_id, uid, preview = '' FROM messages
             WHERE id = ?1 AND (body IS NULL OR (content_version = 0 AND partial = 0)) AND target IS NULL",
        )?;
        let mut found = Vec::new();
        for id in ids {
            let row = stmt.query_row([id], |r| {
                Ok(Wanted { id: r.get(0)?, folder: r.get(1)?, uid: r.get(2)?, bare: r.get(3)? })
            });
            found.extend(row.optional()?);
        }
        Ok(found)
    }

    /// Utilizatorul a deschis mesajul: conținutul lui rămâne, oricât de vechi ar fi.
    pub fn mark_opened(&self, message_id: i64) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET content_version = ?2 WHERE id = ?1 AND content_version = ?3",
            params![message_id, CONTENT_VERSION, AHEAD_VERSION],
        )?;
        Ok(())
    }

    /// Uită conținutul adus din timp și nedeschis: cel mai vechi de `before`, în afară de primele
    /// `least` ale unui cont, și tot ce trece de primele `most`. Cel mult `limit` deodată. Rândul din
    /// listă rămâne, iar la deschidere mesajul se cere din nou. Întoarce câte au fost.
    pub fn forget_ahead(&mut self, before: i64, (least, most): (usize, usize), limit: usize) -> Result<usize> {
        let tx = self.write()?;
        let old: Vec<i64> = tx
            .prepare(
                "SELECT id FROM (
                     SELECT m.id AS id, m.date AS date,
                            row_number() OVER (PARTITION BY f.account_id ORDER BY m.date DESC, m.id DESC) AS place
                     FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.body IS NOT NULL AND NOT coalesce(m.want_flagged, m.flagged)
                       AND (m.content_version = ?1 OR (m.content_version = 0 AND m.partial = 1)))
                 WHERE (date < ?2 AND place > ?3) OR place > ?4 LIMIT ?5",
            )?
            .query_map(params![AHEAD_VERSION, before, least as i64, most as i64, limit as i64], |r| r.get(0))?
            .collect::<Result<_>>()?;
        for id in &old {
            tx.execute("DELETE FROM parts WHERE message_id = ?1", [id])?;
            tx.execute("DELETE FROM invites WHERE message = ?1", [id])?;
            tx.execute("UPDATE messages SET body = NULL, html = NULL, content_version = 0, partial = 0 WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(old.len())
    }

    // --- rândul de sub subiect ---

    /// Mesajele din dosar cărora le lipsește rândul din listă: dintre cele mai noi `GLIMPSES` și
    /// toate cele cu uid mai mare decât `after`.
    pub fn without_glimpse(&self, folder_id: i64, after: u32) -> Result<Vec<i64>> {
        self.db
            .prepare(
                "SELECT id FROM messages
                 WHERE folder_id = ?1 AND preview = '' AND body IS NULL AND preview_tries < ?2 AND target IS NULL
                   AND (uid > ?3 OR id IN (SELECT id FROM messages WHERE folder_id = ?1
                                           ORDER BY date DESC, id DESC LIMIT ?4))
                 ORDER BY date DESC, id DESC",
            )?
            .query_map(params![folder_id, GLIMPSE_TRIES, after, GLIMPSES as i64], |r| r.get(0))?
            .collect()
    }

    /// Cele dintre mesajele date cărora încă merită cerut rândul din listă: id, dosar, uid și
    /// dacă s-a mai încercat.
    pub fn glimpses_missing(&self, ids: &[i64]) -> Result<Vec<(i64, i64, u32, bool)>> {
        let mut stmt = self.db.prepare(
            "SELECT id, folder_id, uid, preview_tries > 0 FROM messages
             WHERE id = ?1 AND preview = '' AND body IS NULL AND preview_tries < ?2 AND target IS NULL",
        )?;
        let mut found = Vec::new();
        for id in ids {
            let row = stmt.query_row(params![id, GLIMPSE_TRIES], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)));
            found.extend(row.optional()?);
        }
        Ok(found)
    }

    /// Notează încă o încercare, înainte de ea: un mesaj care face serverul să închidă conexiunea
    /// nu are voie să o facă la nesfârșit. `count` negativ: serverul nici nu a încercat.
    pub fn count_glimpse(&mut self, ids: &[i64], count: i64) -> Result<()> {
        let sql = "UPDATE messages SET preview_tries = max(0, preview_tries + ?2) WHERE id = ?1";
        self.for_each(ids, sql, &[&count]).map(|_| ())
    }

    /// Salvează doar rândul din listă, nu și conținutul. Unul gol înseamnă că nu e nimic de arătat.
    pub fn set_glimpses(&mut self, folder_id: i64, found: &[(u32, String)]) -> Result<()> {
        let tx = self.write()?;
        for (uid, line) in found {
            tx.execute(
                "UPDATE messages SET preview = ?3, preview_tries = ?4
                 WHERE folder_id = ?1 AND uid = ?2 AND body IS NULL",
                params![folder_id, uid, line, GLIMPSE_TRIES],
            )?;
        }
        tx.commit()
    }

    // --- de la cine vine un mesaj ---

    /// Pune toate mesajele de la această adresă, de acum și de mai târziu, din orice cont, în grupul
    /// ales; `None`: după cum arată fiecare. Întoarce alegerea de dinainte, pentru „Anulează”.
    pub fn choose_kind(&mut self, address: &str, kind: Option<Kind>) -> Result<Option<Kind>> {
        let address = address.trim().to_ascii_lowercase();
        let before = self.chosen_kind(&address)?;
        match kind {
            // Mesajele fără expeditor nu au nimic în comun.
            _ if address.is_empty() => 0,
            Some(kind) => self.db.execute(
                "INSERT INTO senders (address, kind) VALUES (?1, ?2) ON CONFLICT (address) DO UPDATE SET kind = excluded.kind",
                params![address, kind.id()],
            )?,
            None => self.db.execute("DELETE FROM senders WHERE address = ?1", [address])?,
        };
        Ok(before)
    }

    /// Grupul ales de utilizator pentru o adresă.
    pub fn chosen_kind(&self, address: &str) -> Result<Option<Kind>> {
        let sql = "SELECT kind FROM senders WHERE address = ?1";
        let found = self.db.query_row(sql, [address.trim().to_ascii_lowercase()], |r| r.get(0)).optional()?;
        Ok(found.and_then(Kind::from_id))
    }

    /// Mesajele din dosar al căror antet nu s-a citit pentru `Message::kind`, dintre cele mai noi
    /// `newest`: id, uid și dacă s-a mai încercat. Întâi cele neîncercate, cele mai noi primele.
    pub fn unsorted(&self, folder_id: i64, newest: usize, limit: usize) -> Result<Vec<(i64, u32, bool)>> {
        self.db
            .prepare_cached(
                "SELECT m.id, m.uid, coalesce(s.tries, 0) > 0 AS tried
                 FROM (SELECT id, uid, date FROM messages WHERE folder_id = ?1 AND target IS NULL
                       ORDER BY date DESC, id DESC LIMIT ?2) m
                      LEFT JOIN sorting s ON s.message = m.id
                 WHERE s.signals IS NULL AND coalesce(s.tries, 0) < ?3
                 ORDER BY tried, m.date DESC, m.id DESC LIMIT ?4",
            )?
            .query_map(params![folder_id, newest as i64, SORT_TRIES, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect()
    }

    /// Notează o încercare, înainte de ea, ca `count_glimpse`.
    pub fn count_sorting(&mut self, ids: &[i64], count: i64) -> Result<()> {
        let sql = "INSERT INTO sorting (message, tries) SELECT id, max(0, ?2) FROM messages WHERE id = ?1
                   ON CONFLICT (message) DO UPDATE SET tries = max(0, tries + ?2)";
        self.for_each(ids, sql, &[&count]).map(|_| ())
    }

    /// Semnele citite din antetele unor mesaje mai vechi. Întoarce dacă vreun mesaj e acum în alt
    /// grup decât se bănuia.
    pub fn set_signals(&mut self, folder_id: i64, found: &[(u32, Signals)]) -> Result<bool> {
        let tx = self.write()?;
        let mut changed = false;
        for (uid, signals) in found {
            changed |= resort(&tx, folder_id, *uid, |id| sort_message(&tx, id, *signals))?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Mesajele despre care Gmail ar mai putea spune ceva.
    pub fn uncategorized(&self, folder_id: i64) -> Result<Vec<u32>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT m.uid, m.from_addr, m.subject, s.signals FROM messages m JOIN sorting s ON s.message = m.id
             WHERE m.folder_id = ?1 AND s.signals IS NOT NULL AND s.category IS NULL
               AND m.id NOT IN (SELECT message FROM strays)",
        )?;
        let mut rows = stmt.query([folder_id])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let (address, subject): (String, String) = (row.get(1)?, row.get(2)?);
            let signals = Signals::from_bits(row.get(3)?);
            if !(Evidence { address: &address, subject: &subject, signals, category: None }).is_certain() {
                found.push(row.get(0)?);
            }
        }
        Ok(found)
    }

    /// Răspunsul Gmail pentru aceste mesaje. Întoarce dacă vreunul e acum în alt grup.
    pub fn set_category(&mut self, folder_id: i64, uids: &[u32], category: Category) -> Result<bool> {
        let tx = self.write()?;
        let mut changed = false;
        for uid in uids {
            changed |= resort(&tx, folder_id, *uid, |id| {
                let sql = "UPDATE sorting SET category = ?2 WHERE message = ?1 AND signals IS NOT NULL RETURNING signals";
                let known = tx.prepare_cached(sql)?.query_row(params![id, category.id()], |r| r.get(0)).optional()?;
                known.map_or(Ok(()), |signals| sort_message(&tx, id, Signals::from_bits(signals)))
            })?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Dosarul Trimise al contului, dacă nu s-a citit niciodată cui i-a scris utilizatorul, iar asta
    /// ar putea scoate pe cineva dintr-un grup.
    pub fn unread_sent(&self, account_id: i64) -> Result<Option<FolderState>> {
        let sql = format!(
            "{FOLDER_SELECT} WHERE account_id = ?1 AND role = 'sent' AND synced_at IS NULL AND listed
                AND (SELECT sent_tries FROM accounts WHERE id = ?1) < ?2
                AND EXISTS (SELECT 1 FROM folders f JOIN messages m ON m.folder_id = f.id JOIN sorting s ON s.message = m.id
                            WHERE f.account_id = ?1 AND f.role = 'inbox' AND s.kind <> 0)"
        );
        self.db.query_row(&sql, params![account_id, SORT_TRIES], folder_state).optional()
    }

    /// Notează o încercare de a citi destinatarii, înainte de ea. Negativ: serverul nici nu a încercat.
    pub fn count_sent(&self, account_id: i64, count: i64) -> Result<()> {
        let sql = "UPDATE accounts SET sent_tries = max(0, sent_tries + ?2) WHERE id = ?1";
        self.db.execute(sql, params![account_id, count]).map(|_| ())
    }

    /// Adrese cărora le-a scris utilizatorul. Întoarce dacă vreuna e nouă.
    pub fn add_contacts<'a>(&mut self, account_id: i64, addresses: impl IntoIterator<Item = &'a str>) -> Result<bool> {
        let tx = self.write()?;
        let new = know(&tx, account_id, addresses)?;
        tx.commit()?;
        Ok(new > 0)
    }

    // --- mesaje amânate ---

    /// Ascunde mesajele din toate listele până la `until` (secunde Unix). După aceea se trimite
    /// `Command::Push`, ca motorul să afle ora. Cele din Coș și Spam rămân pe loc. Întoarce
    /// mesajele amânate și ora la care se întorseseră înainte, pentru `undo_snooze`.
    pub fn snooze(&mut self, ids: &[i64], until: i64) -> Result<Vec<(i64, Option<i64>)>> {
        let tx = self.write()?;
        let mut before = Vec::new();
        for id in ids {
            let known = tx.query_row(
                "SELECT m.snoozed_until FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE m.id = ?1 AND m.target IS NULL AND f.role NOT IN ('junk', 'trash')",
                [id],
                |r| r.get(0),
            );
            let Some(known) = known.optional()? else { continue };
            tx.execute("UPDATE messages SET snoozed_until = ?2, asleep = 1 WHERE id = ?1", params![id, until])?;
            before.push((*id, known));
        }
        tx.commit()?;
        Ok(before)
    }

    /// Anulează o amânare: mesajele revin cum erau. Unul care era deja amânat rămâne așa.
    pub fn undo_snooze(&mut self, before: &[(i64, Option<i64>)], now: i64) -> Result<()> {
        let tx = self.write()?;
        for (id, until) in before {
            tx.execute(
                "UPDATE messages SET snoozed_until = ?2, asleep = coalesce(?2 > ?3, 0) WHERE id = ?1",
                params![id, until, now],
            )?;
        }
        tx.commit()
    }

    /// Readuce acum mesajele, la locul lor obișnuit din listă.
    pub fn unsnooze(&mut self, ids: &[i64]) -> Result<usize> {
        let sql = "UPDATE messages SET snoozed_until = NULL, asleep = 0 WHERE id = ?1 AND snoozed_until IS NOT NULL";
        self.for_each(ids, sql, &[])
    }

    pub fn snoozed_count(&self) -> Result<u32> {
        self.db.query_row("SELECT count(*) FROM messages WHERE asleep AND target IS NULL", [], |r| r.get(0))
    }

    /// Când se întoarce următorul mesaj amânat. Unul care tocmai se mută nu se așteaptă.
    pub fn next_awake(&self) -> Result<Option<i64>> {
        self.db.query_row("SELECT min(snoozed_until) FROM messages WHERE asleep AND target IS NULL", [], |r| r.get(0))
    }

    /// Readuce mesajele al căror timp a venit și le întoarce, o singură dată.
    pub fn wake(&mut self, now: i64) -> Result<Vec<Message>> {
        let ids: Vec<i64> = self
            .db
            .prepare(
                "UPDATE messages SET asleep = 0 WHERE asleep AND snoozed_until <= ?1 AND target IS NULL RETURNING id",
            )?
            .query_map([now], |r| r.get(0))?
            .collect::<Result<_>>()?;
        let mut found: Vec<Message> = Vec::new();
        for id in ids {
            found.extend(self.message(id)?);
        }
        found.sort_by_key(|m| std::cmp::Reverse((m.when(), m.id)));
        Ok(found)
    }

    /// Mesajele au primit alt loc pe server, deși rândul a rămas (etichetele Gmail).
    pub fn end_snooze(&mut self, folder_id: i64, uids: &[u32]) -> Result<()> {
        let sql = "UPDATE messages SET snoozed_until = NULL, asleep = 0 WHERE folder_id = ?1 AND uid = ?2";
        self.for_uids(folder_id, uids, sql, None)
    }

    // --- un dosar întreg ---

    /// Cere marcarea ca citite a tuturor mesajelor descărcate din listă și le întoarce id-urile,
    /// pentru „Anulează” (`want(ids, Mark::Seen, false)`). Cele nedescărcate rămân necitite; câte
    /// sunt se vede în `Folder::unread`. `accounts` gol înseamnă toate.
    pub fn mark_all_read(&mut self, scope: Scope, accounts: &[i64]) -> Result<Vec<i64>> {
        let (place, value): (_, Box<dyn ToSql>) = match scope {
            Scope::Role(role) => ("f.role = ?1 AND NOT m.asleep", Box::new(role.id())),
            Scope::Folder(id) => ("f.id = ?1 AND NOT m.asleep", Box::new(id)),
            Scope::Everywhere => ("f.role NOT IN ('junk', 'trash') AND ?1 IS NULL AND NOT m.asleep", Box::new(None::<i64>)),
            Scope::Snoozed => ("?1 IS NULL AND m.asleep", Box::new(None::<i64>)),
        };
        // O acțiune pentru tot dosarul nu atinge ce lista nu arată.
        let shown = if matches!(scope, Scope::Role(_) | Scope::Folder(_)) { IN_WINDOW } else { "" };
        let tx = self.write()?;
        let ids: Vec<(i64, i64)> = tx
            .prepare(&format!(
                "SELECT m.id, f.account_id FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE {place}{shown} AND m.target IS NULL AND NOT coalesce(m.want_seen, m.seen)"
            ))?
            .query_map([value], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        let ids: Vec<i64> =
            ids.into_iter().filter(|(_, a)| accounts.is_empty() || accounts.contains(a)).map(|(id, _)| id).collect();
        for id in &ids {
            tx.execute("UPDATE messages SET want_seen = 1 WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Mesajele pe care le-ar șterge „Golește”: toate cele descărcate din acest Coș sau Spam.
    /// Gol pentru orice alt dosar.
    pub fn emptiable(&self, folder_id: i64) -> Result<Vec<i64>> {
        self.db
            .prepare(&format!(
                "SELECT m.id FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE f.id = ?1 AND f.role IN ('trash', 'junk') AND m.target IS NULL{IN_WINDOW}"
            ))?
            .query_map([folder_id], |r| r.get(0))?
            .collect()
    }

    /// Golește Coșul sau Spamul: șterge definitiv exact mesajele din `counted`, adică cele
    /// numărate de `emptiable` în întrebarea pusă utilizatorului. Ce a sosit între timp rămâne.
    pub fn empty(&mut self, folder_id: i64, counted: &[i64], now: i64) -> Result<usize> {
        let there: HashSet<i64> = self.emptiable(folder_id)?.into_iter().collect();
        let ids: Vec<i64> = counted.iter().copied().filter(|id| there.contains(id)).collect();
        self.request_move(&ids, Place::Delete, now)
    }

    // --- acțiuni cerute de utilizator (doar want_*, target și move_after) ---

    /// Notează starea dorită. Se scrie mereu valoarea aleasă, chiar dacă pare deja
    /// cea de pe server: un STORE mai vechi poate fi chiar atunci pe drum.
    pub fn want(&mut self, ids: &[i64], mark: Mark, on: bool) -> Result<()> {
        let sql = format!("UPDATE messages SET want_{} = ?2 WHERE id = ?1", column(mark));
        let tx = self.write()?;
        {
            let mut stmt = tx.prepare(&sql)?;
            for id in ids {
                stmt.execute(params![id, on])?;
            }
        }
        tx.commit()
    }

    /// Ascunde mesajele și cere mutarea lor după `undo_until`. Întoarce câte s-au schimbat:
    /// rămân pe loc cele care sunt deja acolo (la Gmail, „Toate mesajele” le are și pe cele din
    /// Inbox), cele din alt cont decât dosarul ales și, la ștergerea definitivă, cele din afara
    /// Coșului și a Spamului.
    pub fn request_move(&mut self, ids: &[i64], to: Place, undo_until: i64) -> Result<usize> {
        self.for_each(
            ids,
            REQUEST_MOVE,
            &[&to.id(), &undo_until, &to.folder()],
        )
    }

    /// Anulează mutările pe care motorul nu le-a preluat încă.
    pub fn undo_move(&mut self, ids: &[i64]) -> Result<usize> {
        self.for_each(
            ids,
            "UPDATE messages SET target = NULL, target_folder = NULL, move_after = NULL
             WHERE id = ?1 AND move_after > 0",
            &[],
        )
    }

    fn for_each(&mut self, ids: &[i64], sql: &str, rest: &[&dyn ToSql]) -> Result<usize> {
        let tx = self.write()?;
        let mut changed = 0;
        {
            let mut stmt = tx.prepare(sql)?;
            for id in ids {
                let mut args: Vec<&dyn ToSql> = vec![id];
                args.extend(rest);
                changed += stmt.execute(params_from_iter(args))?;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    // --- acțiuni duse la capăt de motor ---

    /// Uid-urile care așteaptă ca `mark` să devină `on` pe server.
    pub fn wanted(&self, folder_id: i64, mark: Mark, on: bool) -> Result<Vec<u32>> {
        let sql = format!(
            "SELECT uid FROM messages WHERE folder_id = ?1 AND want_{} = ?2",
            column(mark)
        );
        self.db
            .prepare(&sql)?
            .query_map(params![folder_id, on], |r| r.get(0))?
            .collect()
    }

    /// Serverul a acceptat. Dacă utilizatorul s-a răzgândit între timp, dorința nouă rămâne.
    pub fn confirm_mark(&mut self, folder_id: i64, uids: &[u32], mark: Mark, on: bool) -> Result<()> {
        let c = column(mark);
        self.for_uids(
            folder_id,
            uids,
            &format!(
                "UPDATE messages SET {c} = ?3,
                        want_{c} = CASE WHEN want_{c} = ?3 THEN NULL ELSE want_{c} END
                 WHERE folder_id = ?1 AND uid = ?2"
            ),
            Some(on),
        )
    }

    /// La Gmail starea e a mesajului, nu a dosarului: o au și celelalte copii locale.
    pub fn share_mark(&mut self, folder_id: i64, uids: &[u32], mark: Mark, on: bool) -> Result<()> {
        let c = column(mark);
        let sql = format!(
            "UPDATE messages SET {c} = ?3 WHERE want_{c} IS NULL AND {c} <> ?3 AND id IN ({OTHER_COPIES})"
        );
        self.for_uids(folder_id, uids, &sql, Some(on))
    }

    /// Serverul a refuzat: revine starea lui.
    pub fn reject_mark(&mut self, folder_id: i64, uids: &[u32], mark: Mark, on: bool) -> Result<()> {
        let c = column(mark);
        self.for_uids(
            folder_id,
            uids,
            &format!(
                "UPDATE messages SET want_{c} = NULL
                 WHERE folder_id = ?1 AND uid = ?2 AND want_{c} = ?3"
            ),
            Some(on),
        )
    }

    /// Unde au de mers mesajele din acest dosar. `Folder(0)`: dosarul ales nu mai există.
    pub fn move_targets(&self, folder_id: i64) -> Result<Vec<Place>> {
        self.db
            .prepare(
                "SELECT DISTINCT target, coalesce(target_folder, 0) FROM messages
                 WHERE folder_id = ?1 AND target IS NOT NULL ORDER BY 1, 2",
            )?
            .query_map([folder_id], |r| {
                Ok(match r.get::<_, String>(0)?.as_str() {
                    "archive" => Place::Archive,
                    "trash" => Place::Trash,
                    "junk" => Place::Junk,
                    "inbox" => Place::Inbox,
                    "delete" => Place::Delete,
                    _ => Place::Folder(r.get(1)?),
                })
            })?
            .collect()
    }

    /// Preia mutările ajunse la termen; de acum nu se mai pot anula. Cele preluate
    /// înainte de o întrerupere apar din nou, cu starea la care au ajuns.
    pub fn claim_moves(&mut self, folder_id: i64, to: Place, now: i64) -> Result<Vec<(u32, Copying)>> {
        self.db
            // Limita de sus acoperă un ceas dat înapoi.
            .prepare(
                "UPDATE messages SET move_after = min(move_after, 0)
                 WHERE folder_id = ?1 AND target = ?2 AND coalesce(target_folder, 0) = coalesce(?4, 0)
                   AND (move_after <= ?3 OR move_after > ?3 + 60)
                 RETURNING uid, move_after",
            )?
            .query_map(params![folder_id, to.id(), now, to.folder()], |r| {
                let copying = match r.get::<_, i64>(1)? {
                    -1 => Copying::Done,
                    -2 => Copying::Unknown,
                    ..=-3 => Copying::UnknownTwice,
                    _ => Copying::No,
                };
                Ok((r.get(0)?, copying))
            })?
            .collect()
    }

    /// Scris înainte de copiere: după o întrerupere nu se știe dacă a avut loc.
    pub fn begin_copy(&mut self, folder_id: i64, uids: &[u32]) -> Result<()> {
        let sql = "UPDATE messages SET move_after = CASE WHEN move_after = -2 THEN -3 ELSE -2 END
                   WHERE folder_id = ?1 AND uid = ?2";
        self.for_uids(folder_id, uids, sql, None)
    }

    /// Serverul a răspuns că nu a copiat. O încercare mai veche fără răspuns rămâne ținută minte.
    pub fn cancel_copy(&mut self, folder_id: i64, uids: &[u32]) -> Result<()> {
        let sql = "UPDATE messages SET move_after = CASE WHEN move_after = -3 THEN -2 ELSE 0 END
                   WHERE folder_id = ?1 AND uid = ?2";
        self.for_uids(folder_id, uids, sql, None)
    }

    /// Mutări preluate pe care serverul le amână. Cele care așteaptă de peste o oră revin în
    /// listă; le întoarce, ca utilizatorul să afle. Timp, nu încercări: la o pană scurtă
    /// sincronizările pot veni una după alta.
    pub fn postpone(&mut self, folder_id: i64, uids: &[u32], now: i64) -> Result<Vec<u32>> {
        let tx = self.write()?;
        let mut back = Vec::new();
        for uid in uids {
            tx.execute(
                // Un ceas dat înapoi ia așteptarea de la capăt.
                "UPDATE messages SET busy_since = min(coalesce(busy_since, ?3), ?3)
                 WHERE folder_id = ?1 AND uid = ?2",
                params![folder_id, uid, now],
            )?;
            let tired = tx.execute(
                "UPDATE messages SET target = NULL, target_folder = NULL, move_after = NULL
                 WHERE folder_id = ?1 AND uid = ?2 AND busy_since <= ?3 - 3600",
                params![folder_id, uid, now],
            )?;
            if tired > 0 {
                back.push(*uid);
            }
        }
        tx.commit()?;
        Ok(back)
    }

    pub fn confirm_copy(&mut self, folder_id: i64, uids: &[u32]) -> Result<()> {
        let sql = "UPDATE messages SET move_after = -1 WHERE folder_id = ?1 AND uid = ?2";
        self.for_uids(folder_id, uids, sql, None)
    }

    pub fn confirm_move(&mut self, folder_id: i64, uids: &[u32]) -> Result<()> {
        let sql = "DELETE FROM messages WHERE folder_id = ?1 AND uid = ?2";
        self.for_uids(folder_id, uids, sql, None)
    }

    pub fn reject_move(&mut self, folder_id: i64, uids: &[u32]) -> Result<()> {
        let sql = "UPDATE messages SET target = NULL, target_folder = NULL, move_after = NULL
                   WHERE folder_id = ?1 AND uid = ?2";
        self.for_uids(folder_id, uids, sql, None)
    }

    fn for_uids(&mut self, folder_id: i64, uids: &[u32], sql: &str, on: Option<bool>) -> Result<()> {
        let tx = self.write()?;
        {
            let mut stmt = tx.prepare(sql)?;
            for uid in uids {
                match on {
                    Some(on) => stmt.execute(params![folder_id, uid, on])?,
                    None => stmt.execute(params![folder_id, uid])?,
                };
            }
        }
        tx.commit()
    }

    /// Când trebuie făcută următoarea mutare din cont. Cele deja preluate, dar amânate de
    /// server, se reiau la sincronizarea următoare, nu imediat.
    pub fn next_move(&self, account_id: i64) -> Result<Option<i64>> {
        self.db.query_row(
            "SELECT min(move_after) FROM messages
             WHERE move_after > 0 AND folder_id IN (SELECT id FROM folders WHERE account_id = ?1)",
            [account_id],
            |r| r.get(0),
        )
    }

    /// Dosarele contului cu acțiuni de dus acum pe server.
    pub fn pending_folders(&self, account_id: i64, now: i64) -> Result<Vec<i64>> {
        self.db
            .prepare(
                "SELECT DISTINCT folder_id FROM messages
                 WHERE folder_id IN (SELECT id FROM folders WHERE account_id = ?1)
                   AND (want_seen IS NOT NULL OR want_flagged IS NOT NULL OR want_answered IS NOT NULL
                        OR target IS NOT NULL AND (move_after <= ?2 OR move_after > ?2 + 60))
                 ORDER BY folder_id",
            )?
            .query_map([account_id, now], |r| r.get(0))?
            .collect()
    }

    /// Renunță la toate acțiunile dintr-un dosar care nu se mai poate deschide sau a fost
    /// renumerotat; mesajele revin. Întoarce câte erau.
    pub fn drop_actions(&self, folder_id: i64) -> Result<usize> {
        self.db.execute(
            "UPDATE messages SET want_seen = NULL, want_flagged = NULL, want_answered = NULL,
                                 target = NULL, target_folder = NULL, move_after = NULL
             WHERE folder_id = ?1 AND (want_seen IS NOT NULL OR want_flagged IS NOT NULL
                                       OR want_answered IS NOT NULL OR target IS NOT NULL)",
            [folder_id],
        )
    }

    /// Message-ID-urile cunoscute ale acestor mesaje.
    pub fn message_ids(&self, folder_id: i64, uids: &[u32]) -> Result<Vec<String>> {
        let mut stmt = self.db.prepare(
            "SELECT message_id FROM messages WHERE folder_id = ?1 AND uid = ?2 AND message_id <> ''",
        )?;
        let mut found = Vec::new();
        for uid in uids {
            found.extend(stmt.query_row(params![folder_id, uid], |r| r.get(0)).optional()?);
        }
        Ok(found)
    }

    /// Gmail scoate din toate etichetele un mesaj mutat la Coș sau Spam. Copiile locale pleacă și
    /// ele, altfel ar părea că mesajul s-a întors; ce e totuși pe server revine la sincronizare.
    /// Se cheamă cât timp mesajele mutate mai sunt în `folder_id`.
    pub fn forget_copies(&mut self, folder_id: i64, uids: &[u32]) -> Result<()> {
        let sql = format!(
            "DELETE FROM messages WHERE target IS NULL AND want_seen IS NULL AND want_flagged IS NULL
                AND want_answered IS NULL AND id IN ({OTHER_COPIES})
                AND folder_id IN (SELECT id FROM folders WHERE role NOT IN ('trash', 'junk'))"
        );
        self.for_uids(folder_id, uids, &sql, None)
    }

    /// Mesaje descărcate de o versiune veche, fără datele firului de discuție.
    pub fn without_ids(&self, folder_id: i64) -> Result<Vec<u32>> {
        self.db
            .prepare("SELECT uid FROM messages WHERE folder_id = ?1 AND message_id IS NULL ORDER BY uid DESC")?
            .query_map([folder_id], |r| r.get(0))?
            .collect()
    }

    pub fn set_ids(&mut self, folder_id: i64, ids: &[(u32, Thread)]) -> Result<()> {
        let tx = self.write()?;
        for (uid, t) in ids {
            tx.execute(
                "UPDATE messages SET message_id = ?3, refs = ?4, reply_to = ?5
                 WHERE folder_id = ?1 AND uid = ?2",
                params![folder_id, uid, t.message_id, t.references, t.reply_to],
            )?;
            let id = tx.query_row(
                "SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2",
                params![folder_id, uid],
                |r| r.get(0),
            );
            if let Some(id) = id.optional()? {
                tx.execute("DELETE FROM links WHERE message = ?1", [id])?;
                link(&tx, id, &t.references)?;
            }
        }
        tx.commit()
    }

    /// Datele de care are nevoie un răspuns.
    pub fn thread(&self, message_id: i64) -> Result<Thread> {
        Ok(self
            .db
            .query_row(
                "SELECT coalesce(message_id, ''), refs, reply_to FROM messages WHERE id = ?1",
                [message_id],
                |r| {
                    let reply_to: String = r.get(2)?;
                    let reply_to = reply_to.replace(text::turns_text, "");
                    Ok(Thread { message_id: r.get(0)?, references: r.get(1)?, reply_to })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    // --- ciorne și trimitere ---

    /// Salvează ciorna și îi întoarce id-ul. Un mesaj care tocmai pleacă nu se schimbă.
    pub fn save_draft(&mut self, d: &Draft, now: i64) -> Result<i64> {
        let files = d.files.iter().map(|f| file_text(f)).collect::<Result<Vec<_>>>()?;
        let values = params![
            d.id,
            d.account_id,
            people_text(&d.to),
            people_text(&d.cc),
            people_text(&d.bcc),
            d.subject,
            d.body,
            d.in_reply_to,
            d.references,
            d.answers,
            files.join("\n"),
            now,
            d.calendar
        ];
        // Subselect: mesajul la care se răspunde poate să fi dispărut între timp.
        // Tranzacție explicită: fără ea, o eroare la scrierea pe disc ar trece neobservată.
        let tx = self.write()?;
        let id = tx.query_row(
            "INSERT INTO outbox (id, account_id, recipients, cc, bcc, subject, body,
                                 in_reply_to, refs, answers, files, updated, calendar)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                     (SELECT id FROM messages WHERE id = ?10), ?11, ?12, ?13)
             -- `calendar` rămâne cel de la început: redactarea schimbă doar textul din jurul lui.
             ON CONFLICT (id) DO UPDATE SET
                 account_id = excluded.account_id, recipients = excluded.recipients,
                 cc = excluded.cc, bcc = excluded.bcc, subject = excluded.subject,
                 body = excluded.body, files = excluded.files, updated = excluded.updated,
                 -- Un mesaj nesigur, dar corectat, nu e o dublură a primei încercări.
                 message_id = CASE WHEN outbox.subject = excluded.subject
                                    AND outbox.body = excluded.body
                                    AND outbox.files = excluded.files
                              THEN outbox.message_id END
             WHERE state <> 'sending'
             RETURNING id",
            values,
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn draft(&self, id: i64) -> Result<Option<Draft>> {
        self.db
            .query_row(
                "SELECT id, account_id, recipients, cc, bcc, subject, body, in_reply_to, refs,
                        answers, files, state = 'unsure', message_id, calendar
                 FROM outbox WHERE id = ?1",
                [id],
                |r| {
                    Ok(Draft {
                        id: r.get(0)?,
                        account_id: r.get(1)?,
                        to: people(&r.get::<_, String>(2)?),
                        cc: people(&r.get::<_, String>(3)?),
                        bcc: people(&r.get::<_, String>(4)?),
                        subject: r.get(5)?,
                        body: r.get(6)?,
                        in_reply_to: r.get(7)?,
                        references: r.get(8)?,
                        answers: r.get(9)?,
                        files: r.get::<_, String>(10)?.lines().map(file_path).collect(),
                        unsure: r.get(11)?,
                        message_id: r.get(12)?,
                        calendar: r.get(13)?,
                    })
                },
            )
            .optional()
    }

    /// Fișierele atașate la toate mesajele neplecate.
    pub fn kept_files(&self) -> Result<Vec<PathBuf>> {
        let lists: Result<Vec<String>> = self
            .db
            .prepare("SELECT files FROM outbox WHERE files <> ''")?
            .query_map([], |r| r.get(0))?
            .collect();
        Ok(lists?.iter().flat_map(|files| files.lines()).map(file_path).collect())
    }

    /// Ciornele ca rânduri de listă: id negativ, destinatarul în locul expeditorului.
    pub fn drafts(&self) -> Result<Vec<Message>> {
        self.db
            .prepare(
                "SELECT id, account_id, recipients, subject, body, updated, files <> ''
                 FROM outbox ORDER BY updated DESC, id DESC",
            )?
            .query_map([], |r| {
                let to = people(&r.get::<_, String>(2)?);
                let names: Vec<_> = to
                    .iter()
                    .map(|p| if p.name.is_empty() { p.email.as_str() } else { p.name.as_str() })
                    .collect();
                Ok(Message {
                    id: -r.get::<_, i64>(0)?,
                    account_id: r.get(1)?,
                    folder_id: 0,
                    role: Role::Drafts,
                    header: Header {
                        from_name: if names.is_empty() {
                            tr!("Fără destinatar").to_owned()
                        } else {
                            text::addressed(&names.join(", "))
                        },
                        subject: r.get(3)?,
                        date: r.get(5)?,
                        flags: Flags { seen: true, ..Default::default() },
                        has_attachments: r.get(6)?,
                        ..Default::default()
                    },
                    preview: preview(&r.get::<_, String>(4)?),
                    snoozed: None,
                    kind: Kind::Person,
                })
            })?
            .collect()
    }

    pub fn draft_count(&self, account_id: Option<i64>) -> Result<u32> {
        self.db.query_row(
            "SELECT count(*) FROM outbox WHERE ?1 IS NULL OR account_id = ?1",
            [account_id],
            |r| r.get(0),
        )
    }

    pub fn delete_draft(&self, id: i64) -> Result<()> {
        self.db
            .execute("DELETE FROM outbox WHERE id = ?1 AND state <> 'sending'", [id])?;
        Ok(())
    }

    /// Se scrie înainte de prima comandă SMTP: o întrerupere de aici înainte lasă
    /// mesajul „nesigur”, niciodată retrimis de la sine. False: era deja pe drum.
    pub fn begin_send(&self, id: i64, message_id: &str) -> Result<bool> {
        // Marcajul trebuie să fie pe disc înainte ca mesajul să plece, chiar la o pană de curent.
        self.db.pragma_update(None, "synchronous", "FULL")?;
        let changed = self.db.execute(
            "UPDATE outbox SET state = 'sending', message_id = ?2 WHERE id = ?1 AND state <> 'sending'",
            params![id, message_id],
        );
        // O eroare aici nu are voie să ascundă un rând deja marcat.
        let _ = self.db.pragma_update(None, "synchronous", "NORMAL");
        Ok(changed? == 1)
    }

    pub fn finish_send(&mut self, id: i64) -> Result<()> {
        let draft = self.draft(id);
        self.db.execute("DELETE FROM outbox WHERE id = ?1", [id])?;
        let Some(draft) = draft? else { return Ok(()) };
        // Abia acum: un răspuns care nu a plecat nu are voie să apară ca trimis.
        if let Some((event, instance, sequence, answer)) = invite::answered(&draft.calendar) {
            self.set_reply(draft.account_id, &event, &instance, sequence, answer)?;
        }
        let people = [&draft.to, &draft.cc, &draft.bcc];
        self.add_contacts(draft.account_id, people.into_iter().flatten().map(|p| p.email.as_str())).map(|_| ())
    }

    /// Sigur nu a plecat (`unsure` fals) sau nu se știe.
    pub fn fail_send(&self, id: i64, unsure: bool) -> Result<()> {
        self.db.execute(
            "UPDATE outbox SET state = CASE WHEN ?2 THEN 'unsure' ELSE 'draft' END,
                    message_id = CASE WHEN ?2 THEN message_id END
             WHERE id = ?1",
            params![id, unsure],
        )?;
        Ok(())
    }

    /// La pornire: ce era pe drum când s-a oprit aplicația poate a plecat.
    pub fn recover_outbox(&self) -> Result<usize> {
        self.db
            .execute("UPDATE outbox SET state = 'unsure' WHERE state = 'sending'", [])
    }

    pub fn is_sending(&self, account_id: i64) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM outbox WHERE account_id = ?1 AND state = 'sending')",
            [account_id],
            |r| r.get(0),
        )
    }

    // --- răspunsuri la invitații ---

    /// Ține minte răspunsul care tocmai a plecat. Unul la o formă mai veche a evenimentului nu îl
    /// înlocuiește pe cel nou.
    pub fn set_reply(&self, account_id: i64, event: &str, instance: &str, sequence: i64, answer: Answer) -> Result<()> {
        self.db.execute(
            "INSERT INTO replies (account_id, event, instance, sequence, answer) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (account_id, event, instance) DO UPDATE SET sequence = excluded.sequence, answer = excluded.answer
             WHERE excluded.sequence >= replies.sequence",
            params![account_id, event, instance, sequence, answer.id()],
        )?;
        Ok(())
    }

    /// Ultimul răspuns trimis la acest eveniment și la ce SEQUENCE al lui.
    pub fn reply_to(&self, account_id: i64, event: &str, instance: &str) -> Result<Option<(i64, Answer)>> {
        let sql = "SELECT sequence, answer FROM replies WHERE account_id = ?1 AND event = ?2 AND instance = ?3";
        let found = self.db.query_row(sql, params![account_id, event, instance], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        Ok(found.and_then(|(sequence, answer)| Some((sequence, Answer::from_id(answer)?))))
    }

    // --- reguli ---

    /// Regulile, cele mai vechi primele.
    pub fn rules(&self) -> Result<Vec<Rule>> {
        let sql = format!("{RULE_SELECT} ORDER BY id");
        let found: Result<Vec<_>> = self.db.prepare(&sql)?.query_map([], rule_from_row)?.collect();
        Ok(found?.into_iter().flatten().collect())
    }

    /// Salvează regula și îi întoarce id-ul. Pentru aceeași condiție, la același cont, o mutare o
    /// înlocuiește pe cea de dinainte, întoarsă și ea; salvată din nou, aceea își ia înapoi locul.
    pub fn add_rule(&mut self, rule: &Rule) -> Result<(i64, Option<Rule>)> {
        let folder = if let Action::Folder(name) = &rule.action { name.as_str() } else { "" };
        let moves = |action: &str| matches!(action, "folder" | "archive");
        let there = self.covered(rule)?;
        let tx = self.write()?;
        let same: Vec<Rule> = tx
            .prepare(&format!("{RULE_SELECT} WHERE field = ?1 AND value = ?2 AND account_id IS ?3"))?
            .query_map(params![rule.field.id(), rule.value, rule.account], rule_from_row)?
            .filter_map(Result::transpose)
            .collect::<Result<_>>()?;
        let action = rule.action.id();
        let before = same.into_iter().find(|r| r.action.id() == action || (moves(r.action.id()) && moves(action)));
        if let Some(before) = &before {
            tx.execute("DELETE FROM rules WHERE id = ?1", [before.id])?;
        }
        tx.execute(
            "INSERT INTO rules (id, field, value, action, account_id, folder, created)
             VALUES (nullif(?1, 0), ?2, ?3, ?4, ?5, ?6, ?7)",
            params![rule.id, rule.field.id(), rule.value, action, rule.account, folder, rule.created],
        )?;
        let id = tx.last_insert_rowid();
        // De cele care sunt deja în Inbox se ocupă utilizatorul: readuse mai târziu, rămân acolo.
        for message in there {
            tx.execute(
                &format!(
                    "INSERT INTO ruled (account_id, mail, at)
                     SELECT f.account_id, {RULED_KEY}, ?2 FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.id = ?1 AND m.date >= ?3 ON CONFLICT DO NOTHING"
                ),
                params![message, rule.created, rule.oldest(rule.created)],
            )?;
        }
        tx.commit()?;
        Ok((id, before))
    }

    pub fn remove_rule(&self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM rules WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Mesajele care se văd acum în Inbox și pe care le-ar muta regula: fără cele vechi, găsite doar
    /// prin căutare, și fără cele din conturile care nu au arhivă, când regula arhivează.
    pub fn covered(&self, rule: &Rule) -> Result<Vec<i64>> {
        let sql = format!(
            "SELECT m.id, m.from_name, m.from_addr, m.subject FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE f.role = 'inbox' AND m.target IS NULL AND NOT m.asleep{IN_WINDOW} AND (?1 IS NULL OR f.account_id = ?1)
               AND (NOT ?2 OR EXISTS (SELECT 1 FROM folders a WHERE a.account_id = f.account_id AND a.role = 'archive' AND a.listed))"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let mut rows = stmt.query(params![rule.account, rule.action == Action::Archive])?;
        let mut found = Vec::new();
        while let Some(r) = rows.next()? {
            if rule.matches(r.get_ref(1)?.as_str()?, r.get_ref(2)?.as_str()?, r.get_ref(3)?.as_str()?) {
                found.push(r.get(0)?);
            }
        }
        Ok(found)
    }

    /// Aplică regulile mesajelor abia salvate în Inbox. `archive`: contul are arhivă. Toate semnele
    /// se adună, dar dintre mutări câștigă regula cea mai veche, iar pentru aceeași condiție ultima
    /// alegere. O regulă al cărei dosar lipsește nu face nimic, iar un mesaj găsit prin căutare, cu care
    /// utilizatorul a făcut deja ceva, rămâne cum e. Întoarce câte mesaje s-au schimbat.
    pub fn apply_rules(&mut self, folder_id: i64, uids: &[u32], archive: bool, now: i64) -> Result<usize> {
        let rules = self.rules()?;
        if rules.is_empty() || uids.is_empty() {
            return Ok(0);
        }
        let Some(FolderState { account_id, .. }) = self.folder_state(folder_id)? else { return Ok(0) };
        let tx = self.write()?;
        let mut able = Vec::new();
        for rule in rules.iter().filter(|r| r.account.is_none_or(|a| a == account_id)) {
            let place = match &rule.action {
                Action::Seen | Action::Star => None,
                Action::Archive if archive => Some(Place::Archive),
                Action::Archive => continue,
                Action::Folder(name) => {
                    let sql = "SELECT id FROM folders WHERE account_id = ?1 AND name = ?2 AND listed AND role = 'other'";
                    let Some(id) = tx.query_row(sql, params![account_id, name], |r| r.get(0)).optional()? else { continue };
                    Some(Place::Folder(id))
                }
            };
            able.push((rule, place));
        }
        let mut changed = 0;
        let mut fresh = HashSet::new();
        for uid in uids {
            let mail = tx
                .prepare_cached(&format!(
                    "SELECT m.id, m.from_name, m.from_addr, m.subject, m.date, {RULED_KEY}
                     FROM messages m WHERE m.folder_id = ?1 AND m.uid = ?2 AND m.target IS NULL
                       AND m.snoozed_until IS NULL AND m.want_seen IS NULL AND m.want_flagged IS NULL"
                ))?
                .query_row(params![folder_id, uid], |r| {
                    let text = |n| r.get::<_, String>(n);
                    Ok((r.get::<_, i64>(0)?, text(1)?, text(2)?, text(3)?, r.get::<_, i64>(4)?, text(5)?))
                })
                .optional()?;
            let Some((id, name, address, subject, date, key)) = mail else { continue };
            let fits = |rule: &Rule| rule.reaches(date, now) && rule.matches(&name, &address, &subject);
            let due: Vec<_> = able.iter().filter(|(rule, _)| fits(rule)).collect();
            // Două copii venite deodată sunt amândouă noi.
            if due.is_empty() || !(first_time_ruled(&tx, account_id, &key, now)? || fresh.contains(&key)) {
                continue;
            }
            fresh.insert(key);
            for (rule, _) in &due {
                let mark = match rule.action {
                    Action::Seen => Mark::Seen,
                    Action::Star => Mark::Flagged,
                    Action::Folder(_) | Action::Archive => continue,
                };
                tx.execute(&format!("UPDATE messages SET want_{} = 1 WHERE id = ?1", column(mark)), [id])?;
            }
            let oldest = due.iter().find(|(_, place)| place.is_some());
            let last = oldest.and_then(|(first, _)| due.iter().rev().filter(|(rule, _)| rule.same_condition(first)).find_map(|(_, place)| *place));
            if let Some(place) = last {
                tx.execute(REQUEST_MOVE, params![id, place.id(), now, place.folder()])?;
            }
            changed += 1;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Uită mesajele de care s-au ocupat regulile înainte de `before`.
    pub fn forget_ruled(&self, before: i64) -> Result<usize> {
        self.db.execute("DELETE FROM ruled WHERE at < ?1", [before])
    }

    /// Contul, dosarul și uid-ul unui mesaj, ca să fie cerut serverului.
    pub fn locate(&self, message_id: i64) -> Result<Option<(i64, i64, u32)>> {
        self.db
            .query_row(
                "SELECT f.account_id, f.id, m.uid
                 FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1",
                [message_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
    }
}

/// Ce face `Store::narrow`, după nume.
const AI_VIEWS: [&str; 12] =
    ["accounts", "contacts", "folders", "hidden", "invites", "messages", "outbox", "parts", "replies", "ruled", "rules", "senders"];

/// Dosarul e `top` sau e în el. Serverele despart numele cu „/” sau „.”; majusculele nu contează doar la INBOX.
fn within(name: &str, top: &str) -> bool {
    let inbox = |name: &str| name.get(..5).is_some_and(|start| start.eq_ignore_ascii_case("INBOX"));
    let rest = match (inbox(name) && inbox(top)).then(|| (&name[5..], &top[5..])) {
        Some((name, top)) => name.strip_prefix(top),
        None => name.strip_prefix(top),
    };
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '.']))
}

/// De la cine e mesajul `m`: alegerea utilizatorului, apoi cui i-a scris, apoi antetul. Negativ: nu
/// s-a citit încă antetul, iar `kind` bănuiește. `typeof` nu trece prin html ca să ajungă la adresă.
macro_rules! kind_sql {
    () => {
        "coalesce((SELECT kind FROM senders WHERE address = lower(m.from_addr)),
                  (SELECT 0 FROM contacts WHERE address = lower(m.from_addr) LIMIT 1),
                  (SELECT kind FROM sorting WHERE message = m.id),
                  -1 - (typeof(m.unsubscribe) = 'text') - 2 * (m.refs <> ''))"
    };
}
const KIND: &str = kind_sql!();

/// Coloanele lui `message_from_row`.
const MESSAGE_SELECT: &str = concat!(
    "SELECT m.id, f.account_id, m.uid, m.from_name, m.from_addr, m.subject, m.date,
            coalesce(m.want_seen, m.seen) AS is_seen, coalesce(m.want_flagged, m.flagged),
            coalesce(m.want_answered, m.answered), m.has_attachments, m.preview,
            m.recipients, m.folder_id, f.role, m.snoozed_until, ",
    kind_sql!(),
    " FROM messages m JOIN folders f ON f.id = m.folder_id"
);

/// Ora după care stau mesajele în liste, ca `Message::when`.
const WHEN: &str = "coalesce(m.snoozed_until, m.date)";

/// Un mesaj amânat nu se vede nici prin copiile lui din alte dosare. În dosarul lui, unul la fel
/// e alt mesaj (vezi `OTHER_COPIES`).
const NOT_ASLEEP: &str = " AND NOT m.asleep
    AND NOT EXISTS (
        SELECT 1 FROM messages o JOIN folders g ON g.id = o.folder_id
        WHERE o.asleep AND o.message_id = m.message_id AND o.message_id <> ''
          AND o.from_addr = m.from_addr AND o.subject = m.subject
          AND g.account_id = f.account_id AND g.id <> f.id)";

fn message_from_row(r: &Row) -> Result<Message> {
    let role = role(r, 14)?;
    let header = Header {
        uid: r.get(2)?,
        from_name: short(r.get(3)?, MAX_NAME),
        from_addr: addresses(r.get(4)?),
        recipients: addresses(r.get(12)?),
        subject: short(r.get(5)?, MAX_SUBJECT),
        date: r.get(6)?,
        flags: Flags { seen: r.get(7)?, flagged: r.get(8)?, answered: r.get(9)? },
        has_attachments: r.get(10)?,
        ..Default::default()
    };
    Ok(Message {
        id: r.get(0)?,
        account_id: r.get(1)?,
        folder_id: r.get(13)?,
        role,
        kind: kind(r.get(16)?, role, &header),
        header,
        preview: r.get(11)?,
        snoozed: r.get(15)?,
    })
}

/// Felul spus de coloana `KIND`. Ce a scris utilizatorul e mereu al unui om.
fn kind(found: i64, role: Role, header: &Header) -> Kind {
    if matches!(role, Role::Sent | Role::Drafts) {
        return Kind::Person;
    }
    Kind::from_id(found).unwrap_or_else(|| {
        let known = -1 - found;
        let mut signals = Signals::default();
        if known & 1 != 0 {
            signals |= Signals::UNSUBSCRIBE;
        }
        if known & 2 != 0 {
            signals |= Signals::REPLY;
        }
        kinds::decide(&Evidence { address: &header.from_addr, subject: &header.subject, signals, category: None })
    })
}

/// Contul unui dosar, cât trebuie ca să se recunoască mesajele scrise de utilizator.
struct Origin {
    account: i64,
    email: String,
    role: Role,
}

impl Origin {
    fn of(tx: &Transaction, folder_id: i64) -> Result<Option<Self>> {
        let sql = "SELECT a.id, a.email, f.role FROM folders f JOIN accounts a ON a.id = f.account_id WHERE f.id = ?1";
        tx.query_row(sql, [folder_id], |r| Ok(Self { account: r.get(0)?, email: r.get(1)?, role: role(r, 2)? })).optional()
    }

    /// Din Spam nu se crede: falsurile vin adesea chiar în numele utilizatorului.
    fn is_own(&self, from: &str) -> bool {
        match self.role {
            Role::Sent => true,
            Role::Junk | Role::Trash | Role::Drafts => false,
            _ => from.eq_ignore_ascii_case(&self.email),
        }
    }
}

/// Ține minte cui i-a scris utilizatorul. Întoarce câte adrese sunt noi.
fn know<'a>(tx: &Transaction, account: i64, addresses: impl IntoIterator<Item = &'a str>) -> Result<usize> {
    let mut stmt = tx.prepare_cached("INSERT OR IGNORE INTO contacts (address, account_id) VALUES (?1, ?2)")?;
    let mut new = 0;
    for address in addresses.into_iter().map(str::trim).filter(|a| !a.is_empty() && !kinds::is_machine(a)) {
        new += stmt.execute(params![address.to_ascii_lowercase(), account])?;
    }
    Ok(new)
}

/// La trecerea pe versiunea 5: destinatarii mesajelor trimise deja descărcate și expeditorii cărora
/// li s-a răspuns.
fn know_everyone(tx: &Transaction) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT f.account_id, m.recipients FROM messages m
             JOIN folders f ON f.id = m.folder_id JOIN accounts a ON a.id = f.account_id
         WHERE f.role = 'sent' OR (f.role NOT IN ('junk', 'trash', 'drafts') AND m.from_addr = a.email COLLATE NOCASE)
         UNION SELECT f.account_id, m.from_addr FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.answered",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        know(tx, row.get(0)?, row.get::<_, String>(1)?.split(", "))?;
    }
    Ok(())
}

/// Hotărăște de la cine e mesajul, după semnele din antet și ce se știe deja despre el.
fn sort_message(tx: &Transaction, id: i64, signals: Signals) -> Result<()> {
    let mut known = tx.prepare_cached(
        "SELECT m.from_addr, m.subject, s.category,
                instr(', ' || lower(m.recipients) || ',', ', ' || lower(a.email) || ',') > 0,
                EXISTS (SELECT 1 FROM links l CROSS JOIN messages o ON o.message_id = l.ref AND o.message_id <> ''
                                              CROSS JOIN folders g ON g.id = o.folder_id AND g.account_id = a.id
                        WHERE l.message = m.id AND g.role NOT IN ('junk', 'trash')
                          AND (g.role = 'sent' OR o.from_addr = a.email COLLATE NOCASE))
         FROM messages m JOIN folders f ON f.id = m.folder_id JOIN accounts a ON a.id = f.account_id
                         LEFT JOIN sorting s ON s.message = m.id
         WHERE m.id = ?1",
    )?;
    let (address, subject, category, direct, answers) = known.query_row([id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, bool>(3)?, r.get::<_, bool>(4)?))
    })?;
    let mut signals = signals;
    if direct {
        signals |= Signals::DIRECT;
    }
    if answers {
        signals |= Signals::ANSWERS;
    }
    let category = category.and_then(Category::from_id);
    let kind = kinds::decide(&Evidence { address: &address, subject: &subject, signals, category });
    tx.prepare_cached(
        "INSERT INTO sorting (message, signals, kind) VALUES (?1, ?2, ?3)
         ON CONFLICT (message) DO UPDATE SET signals = excluded.signals, kind = excluded.kind",
    )?
    .execute(params![id, signals.bits(), kind.id()])?;
    Ok(())
}

/// Aplică `change` mesajului și spune dacă a trecut în alt grup.
fn resort(tx: &Transaction, folder_id: i64, uid: u32, change: impl Fn(i64) -> Result<()>) -> Result<bool> {
    let sql = "SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2";
    let id = tx.prepare_cached(sql)?.query_row(params![folder_id, uid], |r| r.get(0)).optional()?;
    let Some(id) = id else { return Ok(false) };
    let shown = || -> Result<Kind> {
        let sql = format!("{MESSAGE_SELECT} WHERE m.id = ?1");
        tx.prepare_cached(&sql)?.query_row([id], |r| message_from_row(r).map(|m| m.kind))
    };
    let before = shown()?;
    change(id)?;
    Ok(shown()? != before)
}

/// Mesajul cu uid-ul ?2 din dosarul ?1, ca rând din `strays`.
const STRAY: &str = "message = (SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2)";

/// Mesajul `m` e unul dintre cele din `strays`, iar utilizatorul nu a cerut nimic pentru el.
const STRAYS_AT_REST: &str = "m.id IN (SELECT message FROM strays) AND m.want_seen IS NULL AND m.want_flagged IS NULL
    AND m.want_answered IS NULL AND m.target IS NULL";

/// Mesajele vechi găsite prin căutare nu apar între cele descărcate, în afară de unul întors din amânare.
const IN_WINDOW: &str = " AND (m.snoozed_until IS NOT NULL OR m.id NOT IN (SELECT message FROM strays))";

const SET_FLAGS: &str =
    "UPDATE messages SET seen = ?3, flagged = ?4, answered = ?5 WHERE folder_id = ?1 AND uid = ?2";

/// Adaugă mesajele care lipsesc. `found`: când au fost găsite prin căutare; None la sincronizare.
fn add_headers(tx: &Transaction, folder_id: i64, headers: &[Header], found: Option<i64>) -> Result<()> {
    let (mut count, mut unseen) = (0, 0);
    let Some(place) = Origin::of(tx, folder_id)? else { return Ok(()) };
    {
        let mut stmt = tx.prepare(
            "INSERT OR IGNORE INTO messages
             (folder_id, uid, from_name, from_addr, recipients, subject, date,
              seen, flagged, answered, has_attachments, message_id, refs, reply_to)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )?;
        for h in headers {
            let added = stmt.execute(params![
                folder_id,
                h.uid,
                h.from_name,
                h.from_addr,
                h.recipients,
                h.subject,
                h.date,
                h.flags.seen,
                h.flags.flagged,
                h.flags.answered,
                h.has_attachments,
                h.thread.message_id,
                h.thread.references,
                h.thread.reply_to
            ])?;
            let mut counted = added > 0 && found.is_none();
            if added > 0 {
                let id = tx.last_insert_rowid();
                link(tx, id, &h.thread.references)?;
                sort_message(tx, id, h.signals)?;
                if place.is_own(&h.from_addr) {
                    know(tx, place.account, h.recipients.split(", "))?;
                    mark_answers(tx, &h.thread.message_id)?;
                }
                if h.flags.answered {
                    know(tx, place.account, [h.from_addr.as_str()])?;
                }
                if let Some(at) = found {
                    tx.execute("INSERT INTO strays (message, at) VALUES (?1, ?2)", params![id, at])?;
                }
            } else if let Some(at) = found {
                tx.execute(&format!("UPDATE strays SET at = ?3 WHERE {STRAY}"), params![folder_id, h.uid, at])?;
            } else if tx.execute(&format!("DELETE FROM strays WHERE {STRAY}"), params![folder_id, h.uid])? > 0 {
                // Fereastra a ajuns la el: de acum e un mesaj ca oricare altul.
                tx.execute(SET_FLAGS, params![folder_id, h.uid, h.flags.seen, h.flags.flagged, h.flags.answered])?;
                counted = true;
            }
            count += i64::from(counted);
            unseen += i64::from(counted && !h.flags.seen);
        }
    }
    // Serverul le numărase deja; ce trece peste numărul lui e nou de tot.
    tx.execute(
        "UPDATE folders SET local_unread = max(local_unread, min(unread, local_unread + ?2)),
                            local_total = max(local_total, min(total, local_total + ?3))
         WHERE id = ?1",
        params![folder_id, unseen, count],
    )?;
    Ok(())
}

/// Un mesaj al utilizatorului a venit după răspunsurile la el.
fn mark_answers(tx: &Transaction, message_id: &str) -> Result<()> {
    if message_id.is_empty() {
        return Ok(());
    }
    let waiting: Vec<(i64, u32)> = tx
        .prepare_cached(
            "SELECT s.message, s.signals FROM links l JOIN sorting s ON s.message = l.message
             WHERE l.ref = ?1 AND s.signals IS NOT NULL",
        )?
        .query_map([message_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_>>()?;
    waiting.into_iter().try_for_each(|(id, signals)| sort_message(tx, id, Signals::from_bits(signals)))
}

/// Ține minte mesajele pomenite în References, pentru conversații.
fn link(tx: &Transaction, message: i64, references: &str) -> Result<()> {
    let ids: Vec<&str> = references.split_whitespace().filter(|id| id.len() <= MAX_LINK).collect();
    let recent = ids.len().saturating_sub(MAX_LINKS - 1).max(1);
    let mut stmt = tx.prepare_cached("INSERT OR IGNORE INTO links (ref, message) VALUES (?1, ?2)")?;
    for id in ids.iter().take(1).chain(ids.iter().skip(recent)) {
        stmt.execute(params![id, message])?;
    }
    Ok(())
}

/// La trecerea pe versiunea 4: legăturile mesajelor descărcate înainte.
fn link_everything(tx: &Transaction) -> Result<()> {
    let mut stmt = tx.prepare("SELECT id, refs FROM messages WHERE refs <> ''")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        link(tx, row.get(0)?, &row.get::<_, String>(1)?)?;
    }
    Ok(())
}

/// Mesajele unui dosar așa cum le știe serverul, fără acțiunile neduse la capăt. Cele găsite prin
/// căutare nu se numără nicăieri: ele nu schimbă numerele din bara laterală.
const SERVER_COUNTS: &str = "SELECT count(*) AS count, coalesce(sum(NOT seen), 0) AS unseen FROM messages
     WHERE folder_id = ?1 AND id NOT IN (SELECT message FROM strays)";

const FTS_MATCH: &str = " AND m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?)";
/// Id-urile din `Filter::found`, scrise ca listă JSON.
const FOUND: &str = "SELECT value FROM json_each(?)";
/// `FTS_MATCH`, plus ce a găsit serverul.
const FTS_OR_FOUND: &str = " AND m.id IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?
                                          UNION ALL SELECT value FROM json_each(?))";

/// Copiile mesajului (?1 dosarul, ?2 uid-ul) din celelalte dosare ale contului. Unii expeditori
/// folosesc același Message-ID la toate mesajele, deci contează și expeditorul, și subiectul.
const OTHER_COPIES: &str = "SELECT o.id FROM messages m JOIN folders f ON f.id = m.folder_id
    JOIN messages o ON o.message_id = m.message_id AND o.message_id <> ''
                   AND o.from_addr = m.from_addr AND o.subject = m.subject
    JOIN folders g ON g.id = o.folder_id AND g.account_id = f.account_id AND g.id <> f.id
    WHERE m.folder_id = ?1 AND m.uid = ?2";

/// Id-urile mesajelor din toate dosarele, câte unul pentru fiecare mesaj al unui cont, oricâte
/// copii ar avea în alte dosare. Cele din același dosar sunt mesaje diferite și rămân toate.
/// Copia se alege înaintea celorlalte filtre: cea din Inbox are starea cea mai proaspătă.
/// Un mesaj care tocmai pleacă la Coș nu reapare prin copia lui din „Toate mesajele” (Gmail).
const UNIQUE_COPIES: &str = "SELECT id FROM (
    SELECT m.id, rank() OVER (
        PARTITION BY f.account_id, CASE WHEN m.message_id <> '' THEN m.message_id ELSE m.id END,
                     m.from_addr, m.subject
        ORDER BY CASE f.role WHEN 'inbox' THEN 0 WHEN 'sent' THEN 1 WHEN 'drafts' THEN 2
                             WHEN 'other' THEN 3 ELSE 4 END, f.id) AS place
    FROM messages m JOIN folders f ON f.id = m.folder_id
    WHERE m.target IS NULL AND f.role NOT IN ('junk', 'trash')
      AND (f.role <> 'archive' OR coalesce(m.message_id, '') = ''
           OR (f.account_id, m.message_id) NOT IN (
               SELECT g.account_id, o.message_id FROM messages o JOIN folders g ON g.id = o.folder_id
               WHERE o.target IN ('trash', 'junk') AND o.message_id <> '')){found}
) WHERE place = 1";

/// Ca `UNIQUE_COPIES`, dar întrebat despre un singur mesaj: el e copia care se alege.
const FIRST_COPY: &str = " AND NOT EXISTS (
    SELECT 1 FROM messages o JOIN folders g ON g.id = o.folder_id
    WHERE o.message_id = m.message_id AND o.message_id <> '' AND o.from_addr = m.from_addr AND o.subject = m.subject
      AND g.account_id = f.account_id AND o.target IS NULL AND g.role NOT IN ('junk', 'trash')
      AND (instr('inbox sent drafts other archive', g.role), g.id) < (instr('inbox sent drafts other archive', f.role), f.id){found})";

const FOLDER_SELECT: &str = "SELECT id, account_id, name, role, uid_validity, depth, synced_at IS NOT NULL, more FROM folders";

fn folder_state(r: &Row) -> Result<FolderState> {
    Ok(FolderState {
        id: r.get(0)?,
        account_id: r.get(1)?,
        name: r.get(2)?,
        role: role(r, 3)?,
        uid_validity: r.get(4)?,
        depth: r.get(5)?,
        synced: r.get(6)?,
        more: r.get(7)?,
    })
}

fn role(r: &Row, column: usize) -> Result<Role> {
    Ok(Role::from_id(&r.get::<_, String>(column)?))
}

const ACCOUNT_SELECT: &str =
    "SELECT id, color, name, email, provider, username, imap_host, imap_port,
            full_name, smtp_host, smtp_port, signature, login FROM accounts";

fn account_from_row(r: &Row) -> Result<Account> {
    Ok(Account {
        id: r.get(0)?,
        color: r.get(1)?,
        signature: r.get(11)?,
        settings: NewAccount {
            name: r.get(2)?,
            email: r.get(3)?,
            provider: Provider::from_id(&r.get::<_, String>(4)?),
            username: r.get(5)?,
            imap_host: r.get(6)?,
            imap_port: r.get(7)?,
            full_name: r.get(8)?,
            smtp_host: r.get(9)?,
            smtp_port: r.get(10)?,
            login: Login::from_id(&r.get::<_, String>(12)?),
        },
    })
}

/// Cererea de mutare a mesajului ?1; vezi `Store::request_move`.
const REQUEST_MOVE: &str =
    "UPDATE messages SET target = ?2, target_folder = ?4, move_after = ?3, busy_since = NULL
     WHERE id = ?1 AND target IS NULL AND EXISTS (
         SELECT 1 FROM folders f WHERE f.id = messages.folder_id AND CASE ?2
             WHEN 'delete' THEN f.role IN ('trash', 'junk')
             WHEN 'inbox' THEN f.role <> 'inbox' AND (f.role <> 'archive' OR NOT EXISTS (
                 SELECT 1 FROM messages o JOIN folders g ON g.id = o.folder_id
                 WHERE g.account_id = f.account_id AND g.role = 'inbox' AND o.target IS NULL
                   AND o.message_id = messages.message_id AND o.message_id <> ''
                   AND o.from_addr = messages.from_addr AND o.subject = messages.subject))
             WHEN 'folder' THEN f.id <> ?4 AND f.account_id = (SELECT account_id FROM folders WHERE id = ?4)
             ELSE f.role <> ?2 END)";

/// După ce se recunoaște în `ruled` mesajul `m`. Unele programe pun mereu același Message-ID, deci
/// contează și expeditorul, și subiectul. Data doar în lipsa lui: nu toate serverele o păstrează la o
/// mutare, iar un mesaj readus ar fi mutat la nesfârșit.
const RULED_KEY: &str = "iif(m.message_id = '', m.date, m.message_id) || '|' || m.from_addr || '|' || m.subject";

const RULE_SELECT: &str = "SELECT id, field, value, action, folder, account_id, created FROM rules";

/// None: o regulă pe care această versiune nu o cunoaște, deci nu o aplică.
fn rule_from_row(r: &Row) -> Result<Option<Rule>> {
    let field = Field::from_id(&r.get::<_, String>(1)?);
    let action = Action::from_id(&r.get::<_, String>(3)?, r.get(4)?);
    let (id, value, account, created) = (r.get(0)?, r.get(2)?, r.get(5)?, r.get(6)?);
    Ok(field.zip(action).map(|(field, action)| Rule { id, field, value, action, account, created }))
}

/// Notează, odată cu acțiunea ei, că o regulă s-a ocupat de mesaj. False: se mai întâmplase.
fn first_time_ruled(tx: &Transaction, account_id: i64, mail: &str, now: i64) -> Result<bool> {
    let sql = "INSERT INTO ruled (account_id, mail, at) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING";
    Ok(tx.prepare_cached(sql)?.execute(params![account_id, mail, now])? > 0)
}

fn column(mark: Mark) -> &'static str {
    match mark {
        Mark::Seen => "seen",
        Mark::Flagged => "flagged",
        Mark::Answered => "answered",
    }
}

/// Calea unui atașament pe un rând. Un nume de fișier poate avea orice octeți, chiar și
/// rând nou; acelea se scriu ca adresă file://.
fn file_text(path: &Path) -> Result<String> {
    match path.to_str() {
        Some(path) if !path.contains(['\n', '\r']) => Ok(path.to_owned()),
        _ => glib::filename_to_uri(path, None)
            .map(Into::into)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e))),
    }
}

/// O cale simplă începe cu „/”, deci nu se confundă cu o adresă.
fn file_path(line: &str) -> PathBuf {
    glib::filename_from_uri(line).map_or_else(|_| line.into(), |(path, _)| path)
}

/// Mesajele salvate de versiuni mai vechi pot avea antete care blochează fereastra sau înșală.
fn short(line: String, max: usize) -> String {
    if line.len() <= max && !line.contains(text::turns_text) {
        return line;
    }
    text::header_line(&line, max)
}

/// La fel, pentru una sau mai multe adrese. Cele prea lungi se lasă deoparte, nu se taie.
fn addresses(list: String) -> String {
    if list.len() <= MAX_ADDRESS && !list.contains(text::turns_text) {
        return list;
    }
    let list = list.replace(text::turns_text, "");
    list.split(", ").filter(|a| a.len() <= MAX_ADDRESS).collect::<Vec<_>>().join(", ")
}

/// Câte o persoană pe rând: adresa, tab, numele.
fn people_text(people: &[Person]) -> String {
    let clean = |s: &str| s.replace(['\n', '\r', '\t'], " ");
    let lines: Vec<_> = people
        .iter()
        .map(|p| format!("{}\t{}", clean(&p.email), clean(&p.name)))
        .collect();
    lines.join("\n")
}

fn people(text: &str) -> Vec<Person> {
    text.lines()
        .map(|line| {
            let (email, name) = line.split_once('\t').unwrap_or((line, ""));
            Person { name: name.into(), email: email.into() }
        })
        .collect()
}

fn preview(body: &str) -> String {
    let mut out = String::new();
    for word in body.split_whitespace() {
        if out.chars().count() >= PREVIEW_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(word.chars().take(PREVIEW_CHARS));
    }
    out
}

/// Condiția pentru textul căutat și valorile ei, goale când textul nu are niciun cuvânt. Fiecare
/// cuvânt e pus între ghilimele, deci e sigur, și căutat ca prefix.
fn search(text: &str, only_sender: bool) -> (String, Vec<String>) {
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return Default::default();
    }
    // Chineza și japoneza nu au spații, iar FTS5 ar găsi numai începutul unui rând întreg de semne.
    // Căutarea literă cu literă e mai lentă, dar găsește tot.
    if words.iter().any(|word| word.contains(text::unspaced)) {
        let rest = if only_sender { "" } else { " || ' ' || m.subject || ' ' || coalesce(m.body, '')" };
        let one = format!(" AND instr(lower(m.from_name || ' ' || m.from_addr{rest}), lower(?)) > 0");
        // SQLite refuză o condiție cu prea multe părți.
        let words: Vec<String> = words.into_iter().take(50).map(str::to_owned).collect();
        return (one.repeat(words.len()), words);
    }
    let mut query = words.iter().map(|word| format!("\"{word}\"*")).collect::<Vec<_>>().join(" ");
    if only_sender {
        query = format!("{{from_name from_addr}} : ({query})");
    }
    (FTS_MATCH.to_owned(), vec![query])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(email: &str) -> NewAccount {
        NewAccount {
            name: "Test".into(),
            email: email.into(),
            provider: Provider::Other,
            username: email.into(),
            imap_host: "localhost".into(),
            imap_port: 993,
            full_name: String::new(),
            smtp_host: String::new(),
            smtp_port: 465,
            login: Login::Password,
        }
    }

    fn header(uid: u32, from: &str, subject: &str) -> Header {
        Header {
            uid,
            from_name: from.into(),
            from_addr: format!("{uid}@example.com"),
            subject: subject.into(),
            date: 1000 + i64::from(uid),
            ..Default::default()
        }
    }

    fn subjects(store: &Store, filter: Filter) -> Vec<String> {
        store
            .messages(&filter)
            .unwrap()
            .into_iter()
            .map(|m| m.header.subject)
            .collect()
    }

    fn sample() -> (Store, i64, i64) {
        let mut s = Store::in_memory();
        let a = s.add_account(&account("a@example.com")).unwrap();
        let b = s.add_account(&account("b@example.com")).unwrap();
        let fa = s.folder(a, "INBOX").unwrap().id;
        let fb = s.folder(b, "INBOX").unwrap().id;
        let mut seen = header(1, "Ioana Șerban", "Țiglele pentru acoperiș");
        seen.flags.seen = true;
        seen.has_attachments = true;
        let mut starred = header(2, "Mihai", "Weekend");
        starred.flags.flagged = true;
        s.insert_headers(fa, &[seen, starred]).unwrap();
        s.insert_headers(fb, &[header(3, "Ana", "Factura")]).unwrap();
        (s, a, b)
    }

    #[test]
    fn a_copy_is_kept_before_the_database_changes() {
        let dir = std::env::temp_dir().join(format!("rimimail-copie-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rimimail.db");
        let old = Connection::open(&path).unwrap();
        old.pragma_update(None, "journal_mode", "WAL").unwrap();
        old.execute_batch(MIGRATIONS[0]).unwrap();
        old.pragma_update(None, "user_version", 1).unwrap();
        old.execute_batch(
            "INSERT INTO accounts VALUES (1,'A','a@x.ro','','gmail','a','h',993,'h',465,0);
             INSERT INTO folders VALUES (1,1,'INBOX',7);
             INSERT INTO messages (folder_id,uid,from_name,from_addr,recipients,subject,date,seen,flagged,answered,has_attachments)
             VALUES (1,5,'Ana','ana@x.ro','','vechi',1,0,0,0,0);",
        )
        .unwrap();
        drop(old);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.messages(&Filter::default()).unwrap().len(), 1);
        let copy = Connection::open(backup_path(&path)).unwrap();
        let number = |sql: &str| copy.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(number("PRAGMA user_version"), 1);
        assert_eq!(number("SELECT count(*) FROM messages WHERE subject = 'vechi'"), 1);
        drop(copy);
        drop(Store::open(&path).unwrap()); // o pornire obișnuită nu atinge copia proaspătă
        assert!(backup_path(&path).exists());
        store.remove_account(1).unwrap();
        assert!(!backup_path(&path).exists());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_copy_does_not_stay_on_the_disk() {
        let dir = std::env::temp_dir().join(format!("rimimail-copie-oprita-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rimimail.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(MIGRATIONS[0]).unwrap();
        old.pragma_update(None, "user_version", 1).unwrap();
        old.execute_batch("CREATE TABLE plin (x); WITH n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 9000) INSERT INTO plin SELECT randomblob(900) FROM n;").unwrap();
        drop(old);
        // O pagină stricată spre capăt oprește copierea după ce s-a scris deja mult, ca un disc plin.
        let mut data = std::fs::read(&path).unwrap();
        let at = data.len() / 4096 * 9 / 10 * 4096;
        data[at..at + 4096].fill(0xff);
        std::fs::write(&path, &data).unwrap();
        assert!(Store::open(&path).is_err());
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()).collect();
        assert_eq!(left, ["rimimail.db"]);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unified_list_is_newest_first() {
        let (s, _, b) = sample();
        assert_eq!(
            subjects(&s, Filter::default()),
            ["Factura", "Weekend", "Țiglele pentru acoperiș"]
        );
        let only_b = Filter { accounts: vec![b], ..Default::default() };
        assert_eq!(subjects(&s, only_b), ["Factura"]);
    }

    #[test]
    fn filters_combine() {
        let (s, a, _) = sample();
        let unread = Filter { unread: true, ..Default::default() };
        assert_eq!(subjects(&s, unread), ["Factura", "Weekend"]);
        let f = Filter { unread: true, starred: true, accounts: vec![a], ..Default::default() };
        assert_eq!(subjects(&s, f), ["Weekend"]);
        let f = Filter { attachments: true, unread: true, ..Default::default() };
        assert!(subjects(&s, f).is_empty());
        let f = Filter { since: Some(1003), ..Default::default() };
        assert_eq!(subjects(&s, f), ["Factura"]);
        let f = Filter { until: Some(1002), ..Default::default() };
        assert_eq!(subjects(&s, f), ["Țiglele pentru acoperiș"]);
        let f = Filter { sender: Some("2@EXAMPLE.com".into()), ..Default::default() };
        assert_eq!(subjects(&s, f), ["Weekend"]);
    }

    #[test]
    fn read_mail_can_stay_in_the_unread_list() {
        let (mut s, a, _) = sample();
        let id = s.messages(&Filter { accounts: vec![a], unread: true, ..Default::default() }).unwrap()[0].id;
        s.want(&[id], Mark::Seen, true).unwrap();
        let f = Filter { unread: true, ..Default::default() };
        assert_eq!(subjects(&s, f.clone()), ["Factura"]);
        assert_eq!(subjects(&s, Filter { keep: vec![id], ..f }), ["Factura", "Weekend"]);
    }

    #[test]
    fn toggle_during_a_store_keeps_the_last_choice() {
        let (mut s, a, _) = sample();
        let folder = s.folder(a, "INBOX").unwrap().id;
        s.want(&[2], Mark::Seen, true).unwrap();
        assert_eq!(s.wanted(folder, Mark::Seen, true).unwrap(), [2]);
        s.want(&[2], Mark::Seen, false).unwrap(); // cât timp STORE e pe drum
        s.confirm_mark(folder, &[2], Mark::Seen, true).unwrap();
        assert_eq!(s.wanted(folder, Mark::Seen, false).unwrap(), [2]);
        assert_eq!(s.unread().unwrap()[&a], 1);
    }

    #[test]
    fn drafts_and_sending() {
        let (mut s, a, _) = sample();
        let person = |name: &str| Person { name: name.into(), email: "x@example.com".into() };
        let mut d = Draft {
            account_id: a,
            to: vec![person("Ana\tPop"), person("")],
            subject: "Salut".into(),
            body: "text".into(),
            answers: Some(1),
            files: vec!["/tmp/a b.pdf".into()],
            ..Default::default()
        };
        let id = s.save_draft(&d, 5).unwrap();
        d.id = Some(id);
        d.to[0].name = "Ana Pop".into();
        assert_eq!(s.draft(id).unwrap().unwrap(), d);
        assert_eq!(s.save_draft(&d, 6).unwrap(), id);
        let row = &s.drafts().unwrap()[0];
        assert_eq!((row.id, row.header.from_name.as_str()), (-id, "Către: Ana Pop, x@example.com"));

        assert!(s.begin_send(id, "m@x").unwrap());
        assert!(!s.begin_send(id, "m@x").unwrap()); // nu de două ori
        assert!(s.save_draft(&d, 7).is_err()); // textul nu se schimbă pe drum
        s.delete_draft(id).unwrap();
        assert!(s.is_sending(a).unwrap());
        assert_eq!(s.recover_outbox().unwrap(), 1); // aplicația s-a oprit la mijloc
        let back = s.draft(id).unwrap().unwrap();
        assert!(back.unsure && back.message_id.as_deref() == Some("m@x"));
        s.begin_send(id, "m@x").unwrap();
        s.fail_send(id, false).unwrap();
        assert!(!s.draft(id).unwrap().unwrap().unsure);
        s.finish_send(id).unwrap();
        assert_eq!(s.draft_count(None).unwrap(), 0);
    }

    #[test]
    fn failed_commit_is_not_a_saved_draft() {
        let (mut s, a, _) = sample();
        let mut d = Draft { account_id: a, body: "vechi".into(), ..Default::default() };
        d.id = Some(s.save_draft(&d, 1).unwrap());
        // O cheie străină amânată se verifică abia la COMMIT, ca o eroare de disc.
        s.db.execute_batch(
            "CREATE TABLE late (a INTEGER REFERENCES accounts (id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER late AFTER UPDATE ON outbox BEGIN INSERT INTO late VALUES (-1); END;",
        )
        .unwrap();
        d.body = "nou".into();
        assert!(s.save_draft(&d, 2).is_err());
        assert_eq!(s.draft(d.id.unwrap()).unwrap().unwrap().body, "vechi");
        s.db.execute_batch("DROP TRIGGER late").unwrap();
        s.save_draft(&d, 3).unwrap(); // conexiunea rămâne bună
        assert_eq!(s.draft(d.id.unwrap()).unwrap().unwrap().body, "nou");
    }

    #[test]
    fn corrected_message_gets_a_new_id() {
        let (mut s, a, _) = sample();
        let mut d = Draft { account_id: a, body: "text".into(), ..Default::default() };
        let id = s.save_draft(&d, 1).unwrap();
        d.id = Some(id);
        s.begin_send(id, "m@x").unwrap();
        s.fail_send(id, true).unwrap();
        d.to = vec![Person { name: String::new(), email: "x@example.com".into() }];
        s.save_draft(&d, 2).unwrap(); // același mesaj, alt destinatar
        assert_eq!(s.draft(id).unwrap().unwrap().message_id.as_deref(), Some("m@x"));
        d.body = "text corectat".into();
        s.save_draft(&d, 3).unwrap();
        let back = s.draft(id).unwrap().unwrap();
        assert!(back.unsure && back.message_id.is_none());
    }

    #[test]
    fn any_file_name_survives() {
        use std::os::unix::ffi::OsStrExt;
        let (mut s, a, _) = sample();
        let odd = std::ffi::OsStr::from_bytes(b"/tmp/factur\xE3 %25.pdf");
        let files: Vec<PathBuf> =
            vec![odd.into(), "/tmp/a\n/etc/hostname".into(), "/tmp/b\r".into(), "/tmp/ș %20.pdf".into()];
        let d = Draft { account_id: a, files: files.clone(), ..Default::default() };
        let id = s.save_draft(&d, 1).unwrap();
        assert_eq!(s.draft(id).unwrap().unwrap().files, files);
        assert_eq!(s.kept_files().unwrap(), files);
    }

    #[test]
    fn begin_send_restores_the_fast_mode() {
        let (mut s, a, _) = sample();
        let id = s.save_draft(&Draft { account_id: a, ..Default::default() }, 1).unwrap();
        assert!(s.begin_send(id, "m@x").unwrap());
        let mode: i64 = s.db.pragma_query_value(None, "synchronous", |r| r.get(0)).unwrap();
        assert_eq!(mode, 1);
    }

    #[test]
    fn hostile_rows_from_older_versions_are_cleaned() {
        let (mut s, a, _) = sample();
        let folder = s.folder(a, "INBOX").unwrap().id;
        let long = "x".repeat(5000);
        let mut h = header(9, "Banca\u{202E}moc", &long);
        h.from_addr = "a\u{2066}@x.ro".into();
        h.recipients = format!("a@x.ro, {long}@x.ro, b@x.ro");
        h.thread.reply_to = "\u{202E}r@x.ro".into();
        s.insert_headers(folder, &[h]).unwrap();
        let listed = s.messages(&Filter::default()).unwrap().remove(0);
        let announced = s.by_uid(folder, &[9]).unwrap().remove(0);
        for m in [&listed, &announced] {
            assert_eq!((m.header.from_name.as_str(), m.header.from_addr.as_str()), ("Bancamoc", "a@x.ro"));
            assert_eq!(m.header.subject.chars().count(), MAX_SUBJECT + 1);
        }
        assert_eq!(listed.header.recipients, "a@x.ro, b@x.ro");
        assert_eq!(s.thread(listed.id).unwrap().reply_to, "r@x.ro");
        assert!(s.senders("", 9).unwrap().contains(&("Bancamoc".into(), "a@x.ro".into())));
    }

    #[test]
    fn removed_account_leaves_no_text_on_disk() {
        let dir = std::env::temp_dir().join(format!("rimimail-remove-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let mut s = Store::open(&path).unwrap();
        let interface = Store::open(&path).unwrap(); // rămâne deschisă, ca în aplicație
        let a = s.add_account(&account("a@example.com")).unwrap();
        let folder = s.folder(a, "INBOX").unwrap().id;
        let headers: Vec<_> = (1..200).map(|uid| header(uid, "Ana", "subiect")).collect();
        s.insert_headers(folder, &headers).unwrap();
        for m in interface.messages(&Filter::default()).unwrap() {
            s.set_body(m.id, "propozitie confidentiala").unwrap();
        }
        // Contul rămas ține indexul de căutare în viață, cu tot cu cuvintele vechi din el.
        let b = s.add_account(&account("b@example.com")).unwrap();
        let folder = s.folder(b, "INBOX").unwrap().id;
        s.insert_headers(folder, &[header(1, "Dan", "altceva")]).unwrap();
        let found = || {
            let files = std::fs::read_dir(&dir).unwrap().map(|f| std::fs::read(f.unwrap().path()).unwrap());
            // Indexul păstrează doar ce diferă de cuvântul dinainte („com”).
            files.filter(|data| data.windows(9).any(|w| w == b"fidential")).count()
        };
        assert!(found() > 0);
        s.remove_account(a).unwrap();
        assert_eq!(found(), 0);
        drop((s, interface));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Un fișier al unei versiuni vechi, plin: 500 de mesaje, conținut, ciorne, acțiuni în așteptare.
    fn old_file(name: &str, version: usize) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rimimail-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let db = Connection::open(&path).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        for sql in &MIGRATIONS[..version] {
            db.execute_batch(sql).unwrap();
        }
        db.execute_batch(
            "INSERT INTO accounts (id, name, email, full_name, provider, username, imap_host, imap_port, smtp_host, smtp_port, color)
             VALUES (3, 'G', 'a@b.c', '', 'gmail', 'a', 'h', 1, 'h', 1, 0),
                    (5, 'Y', 'd@e.f', 'D', 'yahoo', 'd', 'h', 1, 'h', 1, 4);
             INSERT INTO folders (id, account_id, name, uid_validity) VALUES (4, 3, 'INBOX', 7), (8, 5, 'INBOX', NULL);
             WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 500)
             INSERT INTO messages (id, folder_id, uid, from_name, from_addr, recipients, subject, preview,
                                   date, seen, flagged, answered, has_attachments, body)
             SELECT i * 3, 4, i + 10, 'Ana ' || i, i || '@y.z', 'a@b.c', 'Țiglă ' || i, 'p' || i, 1000 + i,
                    i % 2, i % 5 = 0, i % 7 = 0, i % 11 = 0,
                    CASE WHEN i % 4 = 0 THEN 'corpul numărul ' || printf('%03d ', i) || printf('%.*c', i * 20, 'x') END
             FROM n;
             DELETE FROM messages WHERE id = 1500; -- cel mai mare id nu are voie să se refolosească
             INSERT INTO messages (folder_id, uid, from_name, from_addr, recipients, subject, date,
                                   seen, flagged, answered, has_attachments)
             VALUES (8, 11, 'Dan', 'dan@y.z', '', 'altul', 5, 0, 0, 0, 0);",
        )
        .unwrap();
        if version >= 2 {
            let target = if version >= 3 { "target" } else { "move_to" };
            db.execute_batch(
                &"UPDATE messages SET message_id = 'm' || id || '@x', refs = 'r@x', reply_to = 'l@x' WHERE id % 2 = 0;
                 UPDATE messages SET want_seen = 1 WHERE id = 6;
                 UPDATE messages SET want_flagged = 0, want_answered = 1 WHERE id = 15;
                 UPDATE messages SET {target} = 'archive', move_after = 99 WHERE id = 30;
                 UPDATE messages SET {target} = 'trash', move_after = 0, want_seen = 1 WHERE id = 33;
                 UPDATE messages SET {target} = 'junk', move_after = -1 WHERE id = 36;
                 INSERT INTO outbox (id, account_id, state, recipients, cc, bcc, subject, body, in_reply_to,
                                     refs, answers, files, message_id, updated)
                 VALUES (2, 3, 'draft', 'x@y.z', '', '', 'ciornă', 'text', '', '', 30, '/tmp/a', NULL, 9),
                        (6, 5, 'unsure', 'x@y.z', '', '', 'nesigur', 'text', '', '', NULL, '', 'u@x', 9);"
                    .replace("{target}", target),
            )
            .unwrap();
        }
        if version >= 3 {
            db.execute_batch(
                "UPDATE folders SET role = 'inbox';
                 UPDATE folders SET synced_at = 77, depth = 1000, unread = 300, total = 700, local_unread = 249, local_total = 499
                 WHERE id = 4;
                 UPDATE messages SET content_version = 1, partial = 1, html = '<p>corpul</p>' WHERE id = 48;
                 INSERT INTO parts VALUES (48, 0, 'a.pdf', 'application/pdf', 9, 0, '', NULL),
                                          (48, 1, 'b.png', 'image/png', 3, 1, 'b@x', x'010203');
                 UPDATE messages SET busy_since = 5 WHERE id = 33;
                 -- Invitații: deschisă, adusă din timp cu un tip greșit, și una tăiată.
                 UPDATE messages SET content_version = 1 WHERE id = 60;
                 UPDATE messages SET content_version = 2 WHERE id = 72;
                 UPDATE messages SET content_version = 1, partial = 1 WHERE id = 84;
                 INSERT INTO parts VALUES (60, 0, 'atașament.ics', 'text/calendar', 9, 0, '', NULL),
                                          (72, 0, 'Invite.ICS', 'application/octet-stream', 9, 0, '', NULL),
                                          (84, 0, 'invite.ics', 'application/ics', 9, 0, '', NULL);",
            )
            .unwrap();
        }
        if version >= 4 {
            db.execute_batch(
                "UPDATE accounts SET signature = 'Ana' WHERE id = 3;
                 UPDATE messages SET snoozed_until = 88, asleep = 1 WHERE id = 39;
                 UPDATE messages SET unsubscribe = 'https://y.z/u', preview_tries = 1 WHERE id = 42;
                 INSERT INTO links SELECT refs, id FROM messages WHERE refs <> '';",
            )
            .unwrap();
        }
        if version >= 5 {
            db.execute_batch(
                "INSERT INTO sorting VALUES (45, 5, 1, 2, 0), (51, NULL, NULL, 1, 2);
                 INSERT INTO senders VALUES ('17@y.z', 2);
                 INSERT INTO contacts SELECT lower(from_addr), 3 FROM messages WHERE answered;
                 UPDATE accounts SET sent_tries = 1 WHERE id = 5;",
            )
            .unwrap();
        }
        db.pragma_update(None, "user_version", version as i64).unwrap();
        (dir, path)
    }

    /// Tot ce scrie în tabele, rând cu rând, doar cu coloanele date.
    fn dump(db: &Connection, version: usize) -> Vec<String> {
        let mut queries = vec![
            "SELECT id, name, email, full_name, provider, username, imap_host, imap_port, smtp_host, smtp_port, color
             FROM accounts ORDER BY id",
            "SELECT id, account_id, name, uid_validity FROM folders ORDER BY id",
            "SELECT id, folder_id, uid, from_name, from_addr, recipients, subject, preview, date, seen,
                    flagged, answered, has_attachments, body FROM messages ORDER BY id",
            "SELECT * FROM sqlite_sequence WHERE name = 'messages'",
            "SELECT rowid, rank FROM messages_fts WHERE messages_fts MATCH 'corpul' ORDER BY rowid",
        ];
        if version >= 2 {
            queries.push("SELECT id, want_seen, want_flagged, want_answered, message_id, refs, reply_to FROM messages ORDER BY id");
            queries.push("SELECT id, move_after FROM messages WHERE move_after IS NOT NULL ORDER BY id");
            queries.push(
                "SELECT id, account_id, state, recipients, cc, bcc, subject, body, in_reply_to, refs, answers, files,
                        message_id, updated FROM outbox ORDER BY id",
            );
        }
        if version >= 3 {
            queries.push("SELECT * FROM folders ORDER BY id");
            queries.push("SELECT * FROM parts ORDER BY message_id, idx");
            // Cele două invitații întregi se cer din nou: vezi `migration_keeps_everything`.
            queries.push(
                "SELECT id, target, target_folder, busy_since, CASE id WHEN 60 THEN -1 WHEN 72 THEN 0 ELSE content_version END, partial, html
                 FROM messages ORDER BY id",
            );
        }
        if version >= 4 {
            queries.push("SELECT id, signature FROM accounts ORDER BY id");
            queries.push("SELECT id, snoozed_until, asleep, preview_tries, unsubscribe FROM messages ORDER BY id");
            queries.push("SELECT * FROM links ORDER BY ref, message");
        }
        if version >= 5 {
            queries.push("SELECT * FROM sorting ORDER BY message");
            queries.push("SELECT * FROM senders ORDER BY address");
            queries.push("SELECT * FROM contacts ORDER BY address, account_id");
            queries.push("SELECT id, sent_tries FROM accounts ORDER BY id");
        }
        let mut out = Vec::new();
        for sql in queries {
            let mut stmt = db.prepare(sql).unwrap();
            let width = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                let cells: Vec<_> = (0..width).map(|i| format!("{:?}", row.get_ref(i).unwrap())).collect();
                out.push(cells.join("|"));
            }
        }
        out
    }

    /// Fișierul, legăturile dintre tabele și indexul de căutare, comparat cuvânt cu cuvânt.
    fn assert_sound(db: &Connection) {
        let state: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "ok");
        assert!(!db.prepare("PRAGMA foreign_key_check").unwrap().exists([]).unwrap());
        db.execute("INSERT INTO messages_fts (messages_fts, rank) VALUES ('integrity-check', 1)", []).unwrap();
    }

    #[test]
    fn migration_keeps_everything() {
        for version in 1..MIGRATIONS.len() {
            let (dir, path) = old_file("migrate", version);
            let before = dump(&Connection::open(&path).unwrap(), version);
            assert!(before.len() > 600);
            let mut s = Store::open(&path).unwrap();
            assert_eq!(dump(&s.db, version), before);
            assert_sound(&s.db);
            let now: i64 = s.db.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
            assert_eq!(now as usize, MIGRATIONS.len());

            // Dosarele știu că sunt Inbox, iar cel nesincronizat rămâne așa.
            let folders = s.folders().unwrap();
            let seen: Vec<_> = folders.iter().map(|f| (f.id, f.role, f.synced, f.more)).collect();
            assert_eq!(seen, [(4, Role::Inbox, true, false), (8, Role::Inbox, false, false)]);
            let hidden = if version >= 2 { 3 } else { 0 } + u32::from(version >= 4); // mutate și amânate
            assert_eq!(folders[0].total, if version >= 3 { 700 } else { 499 } - hidden);
            assert_eq!(s.messages(&Filter::default()).unwrap().len(), 500 - hidden as usize);

            // Acțiunile în așteptare merg mai departe, cu tot cu cât s-a făcut din ele.
            if version >= 2 {
                assert_eq!(s.move_targets(4).unwrap(), [Place::Archive, Place::Junk, Place::Trash]);
                assert_eq!(s.undo_move(&[30, 33, 36]).unwrap(), 1); // doar prima se mai poate anula
                assert_eq!(s.claim_moves(4, Place::Trash, 50).unwrap(), [(21, Copying::No)]);
                assert_eq!(s.claim_moves(4, Place::Junk, 50).unwrap(), [(22, Copying::Done)]);
                assert_eq!(s.wanted(4, Mark::Answered, true).unwrap(), [15]);
                assert_eq!(s.draft(2).unwrap().unwrap().answers, Some(30));
                assert!(s.draft(6).unwrap().unwrap().unsure);
            } else {
                assert_eq!(s.without_ids(8).unwrap(), [11]);
            }

            // Conversațiile merg și pentru mesajele descărcate înainte.
            let linked: i64 = s.db.query_row("SELECT count(*) FROM links WHERE ref = 'r@x'", [], |r| r.get(0)).unwrap();
            assert_eq!(linked, if version >= 2 { 249 } else { 0 });
            assert_eq!(s.conversation(6).unwrap().len(), if version >= 2 { CONVERSATION } else { 1 });
            let signatures: Vec<_> = s.accounts().unwrap().into_iter().map(|a| a.signature).collect();
            assert_eq!(signatures, [if version >= 4 { "Ana" } else { "" }, ""]);
            assert!(s.messages(&Filter::default()).unwrap().iter().all(|m| m.snoozed.is_none()));
            assert_eq!(s.snoozed_count().unwrap(), u32::from(version >= 4));

            // Felul mesajelor se bănuiește până se citesc antetele, iar cine a primit răspuns e om.
            let unsorted = if version >= 2 { 497 } else { 499 } - 2 * usize::from(version >= 5); // fără cele două care pleacă
            assert_eq!(s.unsorted(4, 9999, 9999).unwrap().len(), unsorted);
            let known: i64 = s.db.query_row("SELECT count(*) FROM contacts", [], |r| r.get(0)).unwrap();
            assert_eq!(known, 71); // fiecare al șaptelea din 500
            if version >= 3 {
                let content = s.content(48).unwrap().unwrap();
                assert_eq!((content.html.as_deref(), content.parts.len(), content.partial), (Some("<p>corpul</p>"), 2, true));
                assert_eq!(s.inline_images(48).unwrap().len(), 1);
                assert!(!s.needs_refresh(48).unwrap());
                // Invitațiile descărcate întregi se cer încă o dată; ce se vede din ele rămâne.
                assert_eq!([60, 72, 84].map(|id| s.needs_refresh(id).unwrap()), [true, true, false]);
                let old = s.content(60).unwrap().unwrap();
                assert_eq!((old.parts.len(), old.invite), (1, None));
                // Cea deschisă nu se mai aduce din timp: ar trece drept nedeschisă și s-ar uita.
                assert_eq!(s.contents_missing(&[60, 72]).unwrap().iter().map(|w| w.id).collect::<Vec<_>>(), [72]);
            }
            // Conturile vechi intră tot cu parola, iar ciornele nu răspund la nicio invitație.
            assert!(s.accounts().unwrap().iter().all(|a| a.settings.login == Login::Password));
            if version >= 2 {
                assert_eq!(s.draft(2).unwrap().unwrap().calendar, "");
            }
            assert_eq!((s.rules().unwrap(), s.strays(4).unwrap().len()), (vec![], 0));

            // Conținutul vechi se arată, dar se mai cere o dată.
            assert!(s.content(12).unwrap().is_some_and(|c| c.text.starts_with("corpul") && c.html.is_none()));
            assert!(s.needs_refresh(12).unwrap());
            assert_eq!((s.content(3).unwrap(), s.needs_refresh(3).unwrap()), (None, false));

            // Indexul de căutare urmează schimbările și după mutarea în versiunea nouă.
            let find = |s: &Store, text: &str| s.messages(&Filter { text: text.into(), ..Default::default() }).unwrap().len();
            assert_eq!(find(&s, "corpul 004"), 1);
            s.set_body(12, "altceva").unwrap();
            s.confirm_move(4, &[18]).unwrap(); // mesajul 24, cu „corpul numărul 008”
            assert_eq!((find(&s, "corpul 004"), find(&s, "altceva"), find(&s, "corpul 008")), (0, 1, 0));
            s.insert_headers(4, &[header(9000, "Nou", "nou")]).unwrap();
            assert_eq!(s.messages(&Filter { text: "nou".into(), ..Default::default() }).unwrap()[0].id, 1502);
            assert_sound(&s.db);
            s.remove_account(3).unwrap();
            assert_sound(&s.db);
            drop(s);
            Store::open(&path).unwrap(); // a doua pornire nu mai schimbă nimic
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn failed_migration_leaves_the_old_file() {
        let schema = |db: &Connection| -> Vec<String> {
            let mut stmt = db.prepare("SELECT coalesce(sql, name) FROM sqlite_schema ORDER BY rowid").unwrap();
            stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_>>().unwrap()
        };
        for version in 1..MIGRATIONS.len() {
            let (dir, path) = old_file("refuse", version);
            let db = Connection::open(&path).unwrap();
            // Ultimul pas dă peste un tabel cu același nume, după ce toate celelalte au reușit.
            db.execute_batch("CREATE TABLE ruled (a)").unwrap();
            let before = (schema(&db), dump(&db, version));
            drop(db);
            assert!(Store::open(&path).is_err());
            let db = Connection::open(&path).unwrap();
            assert!((schema(&db), dump(&db, version)) == before);
            let kept: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
            assert_eq!(kept as usize, version);
            assert_sound(&db);
            db.execute_batch("DROP TABLE ruled").unwrap();
            drop(db);
            let s = Store::open(&path).unwrap(); // iar după ce piedica dispare, merge
            assert_eq!(dump(&s.db, version), before.1);
            drop(s);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Aplicația sau calculatorul s-a oprit în mijlocul trecerii, cu o parte din ea deja pe disc.
    #[test]
    fn interrupted_migration_starts_again() {
        for version in 1..MIGRATIONS.len() {
            let (dir, path) = old_file("oprire", version);
            let before = dump(&Connection::open(&path).unwrap(), version);
            let after = dir.join("oprit.db");
            {
                let mut db = Connection::open(&path).unwrap();
                db.pragma_update(None, "cache_size", 1).unwrap(); // paginile schimbate ajung repede în jurnal
                let tx = db.transaction().unwrap();
                for sql in &MIGRATIONS[version..] {
                    tx.execute_batch(sql).unwrap();
                }
                tx.execute_batch("UPDATE messages SET preview = 'pe jumătate', content_version = 0").unwrap();
                tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64).unwrap();
                let journal = dir.join("a.db-wal");
                assert!(std::fs::metadata(&journal).unwrap().len() > 50_000);
                std::fs::copy(&path, &after).unwrap();
                std::fs::copy(journal, dir.join("oprit.db-wal")).unwrap();
            }
            // Și copia de siguranță a rămas scrisă pe jumătate.
            let copy = backup_path(&after);
            std::fs::write(&copy, vec![7; 5000]).unwrap();
            std::fs::write(after.with_extension("db.backup-journal"), vec![7; 5000]).unwrap();

            let s = Store::open(&after).unwrap();
            assert_eq!(dump(&s.db, version), before);
            assert_sound(&s.db);
            let number = |db: &Connection| db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap() as usize;
            assert_eq!(number(&s.db), MIGRATIONS.len());
            // Copia are fișierul vechi, întreg.
            let old = Connection::open(copy).unwrap();
            assert_eq!((number(&old), dump(&old, version)), (version, before));
            assert_sound(&old);
            drop((s, old));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn the_new_tables_hold_their_rules() {
        let (s, a, _) = sample();
        let accepts = |sql: &str| s.db.execute(&sql.replace("{a}", &a.to_string()), []).is_ok();
        let rule = |values: &str| {
            accepts(&format!("INSERT INTO rules (field, value, action, account_id, folder, created) VALUES ({values}, 1)"))
        };
        assert!(rule("'from', 'ana@x.ro', 'folder', {a}, 'Facturi'"));
        assert!(rule("'from', 'ana@x.ro', 'seen', {a}, ''")); // altă acțiune pentru aceeași condiție
        assert!(rule("'from', 'ana@x.ro', 'archive', NULL, ''")); // alt domeniu: toate conturile
        assert!(rule("'subject', 'ana@x.ro', 'archive', {a}, ''"));
        for wrong in [
            "'from', 'Ana@x.ro', 'archive', {a}, ''", // două locuri pentru același mesaj
            "'from', 'ana@x.ro', 'archive', NULL, ''",
            "'from', 'ana@x.ro', 'seen', {a}, ''",
            "'from', 'dan@x.ro', 'folder', {a}, ''",
            "'from', 'dan@x.ro', 'folder', NULL, 'Facturi'",
            "'from', 'dan@x.ro', 'star', {a}, 'Facturi'",
            "'from', 'dan@x.ro', 'trash', {a}, ''",
            "'from', 'dan@x.ro', 'junk', {a}, ''",
            "'body', 'dan@x.ro', 'star', {a}, ''",
            "'from', ' a ', 'star', {a}, ''",
            "'from', 'dan@x.ro', 'star', 99, ''",
        ] {
            assert!(!rule(wrong), "{wrong}");
        }
        assert!(accepts("INSERT INTO ruled VALUES ({a}, 'm@x', 1)"));
        assert!(!accepts("INSERT INTO ruled VALUES ({a}, 'm@x', 2)"));
        assert!(!accepts("INSERT INTO ruled VALUES ({a}, '', 1)"));
        assert!(!accepts("INSERT INTO replies VALUES ({a}, 'e', '', 0, 3)"));
        assert!(!accepts("INSERT INTO replies VALUES ({a}, '', '', 0, 1)"));
        assert!(!accepts("INSERT INTO invites VALUES (999, 'x')"));
        assert!(!accepts("INSERT INTO strays VALUES (999, 1)"));
    }

    #[test]
    fn an_account_remembers_how_it_signs_in() {
        let s = Store::in_memory();
        let id = s.add_account(&NewAccount { login: Login::Browser, ..account("a@example.com") }).unwrap();
        let login = |s: &Store| s.account(id).unwrap().unwrap().settings.login;
        assert_eq!(login(&s), Login::Browser);
        for other in [Login::Password, Login::Browser] {
            s.set_login(id, other).unwrap();
            assert_eq!(login(&s), other);
        }
    }

    #[test]
    fn found_mail_stays_apart_until_the_window_reaches_it() {
        let (mut s, a, _) = sample();
        let other = s.folder(a, "Vechi").unwrap().id;
        let found = [header(5, "Ana", "vechi"), header(6, "Ana", "mai vechi")];
        assert!(s.insert_found(other, 9, &found, 50).unwrap()); // dosar nedeschis: își ia numerotarea
        assert_eq!(s.folder_state(other).unwrap().unwrap().uid_validity, Some(9));
        assert!(!s.insert_found(other, 8, &[header(7, "Ana", "renumerotat")], 50).unwrap());
        let inbox = s.folder(a, "INBOX").unwrap().id;
        assert!(!s.insert_found(inbox, 9, &found, 50).unwrap()); // prima sincronizare e a motorului
        assert_eq!((s.flags(inbox).unwrap().len(), s.strays(inbox).unwrap().len()), (2, 0));

        assert_eq!((s.flags(other).unwrap().len(), s.strays(other).unwrap().len()), (0, 2));
        assert!(s.insert_found(other, 9, &found[..1], 60).unwrap());
        let times: Vec<i64> =
            s.db.prepare("SELECT at FROM strays ORDER BY message").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_>>().unwrap();
        assert_eq!(times, [60, 50]);

        let id = id_of(&s, other, 5);
        let mut same = found[0].clone();
        same.flags.seen = true;
        s.insert_headers(other, &[same.clone()]).unwrap();
        assert_eq!(s.flags(other).unwrap(), HashMap::from([(5, same.flags)]));
        assert_eq!((id_of(&s, other, 5), s.strays(other).unwrap().len()), (id, 1));
        // Găsit din nou, un mesaj din fereastră rămâne în ea, iar starea lui o știe sincronizarea.
        assert!(s.insert_found(other, 9, &found, 70).unwrap());
        assert_eq!(s.flags(other).unwrap(), HashMap::from([(5, same.flags)]));
        s.reset_folder(other, None).unwrap();
        assert_eq!(s.strays(other).unwrap().len(), 0);
        assert_sound(&s.db);
    }

    #[test]
    fn found_mail_shows_only_where_it_is_looked_for() {
        let mut s = Store::in_memory();
        let (a, ids) = with_folders(&mut s, "a@example.com", &[("Casa", Role::Other), ("Trash", Role::Trash), ("All", Role::Archive)]);
        let [inbox, casa, trash, all] = ids[..] else { panic!("{ids:?}") };
        s.insert_headers(casa, &[header(100, "Ana", "nou")]).unwrap();
        s.insert_headers(trash, &[header(100, "Ana", "gunoi")]).unwrap();
        for (folder, unread, total) in [(casa, 9, 9), (trash, 4, 4)] {
            s.set_status(folder, unread, total).unwrap();
        }
        let numbers = |s: &Store| s.folders().unwrap().into_iter().map(|f| (f.id, f.unread, f.total)).collect::<Vec<_>>();
        let before = numbers(&s);
        for folder in [casa, trash] {
            assert!(s.insert_found(folder, 9, &[header(1, "Ion", "vechi"), header(2, "Ion", "vechi cu stea")], 50).unwrap());
        }
        assert_eq!(numbers(&s), before);
        let (plain, starred) = (id_of(&s, casa, 1), id_of(&s, casa, 2));
        s.apply_changes(casa, &[(2, Flags { flagged: true, ..Default::default() })], &[]).unwrap();
        let uids = |s: &Store, filter: Filter| s.messages(&filter).unwrap().into_iter().map(|m| m.header.uid).collect::<Vec<_>>();
        let within = |scope| Filter { scope, ..Default::default() };

        // Doar la căutare, la „Cu stea” și după o amânare.
        for scope in [Scope::Folder(casa), Scope::Role(Role::Other)] {
            assert_eq!(uids(&s, within(scope)), [100]);
            assert_eq!(uids(&s, Filter { text: "!".into(), ..within(scope) }), [100]);
            assert_eq!(uids(&s, Filter { text: "vechi".into(), ..within(scope) }).len(), 2);
        }
        assert_eq!(uids(&s, Filter { starred: true, ..within(Scope::Everywhere) }), [2]);
        s.snooze(&[plain], 80).unwrap();
        assert_eq!(uids(&s, within(Scope::Snoozed)), [1]);
        s.wake(90).unwrap();
        assert!(uids(&s, within(Scope::Folder(casa))).contains(&1));
        assert_eq!(s.unsnooze(&[plain]).unwrap(), 1);

        // Ce a găsit serverul apare și fără potrivire aici, dar trece prin celelalte filtre.
        let found = |ids: &[i64], text: &str| Filter { text: text.into(), found: ids.to_vec(), ..within(Scope::Folder(casa)) };
        let id_new = id_of(&s, casa, 100);
        for text in ["suma", "請求書"] {
            assert_eq!(uids(&s, found(&[], text)), [0; 0], "{text}");
            assert_eq!(uids(&s, found(&[plain, id_new, 9999], text)).len(), 2, "{text}");
            assert_eq!(uids(&s, Filter { scope: Scope::Everywhere, starred: true, ..found(&[plain, starred], text) }), [2], "{text}");
        }
        assert_eq!(uids(&s, found(&[plain], "nou")).len(), 2);

        // Acțiunile pentru tot dosarul nu le ating.
        assert_eq!(s.emptiable(trash).unwrap(), [id_of(&s, trash, 100)]);
        assert_eq!(s.mark_all_read(Scope::Folder(casa), &[]).unwrap(), [id_new]);

        // Copia din Inbox a unui mesaj găsit în „Toate mesajele”.
        let mut same = header(7, "Ion", "factura");
        same.thread.message_id = "f@x".into();
        s.insert_headers(inbox, &[same.clone()]).unwrap();
        s.insert_found(all, 3, &[Header { uid: 70, ..same }], 50).unwrap();
        let mut both = [id_of(&s, inbox, 7), id_of(&s, all, 70)];
        both.sort_unstable();
        let mut got = s.found_ids(all, &[70, 71]).unwrap();
        got.sort_unstable();
        assert_eq!(got, both);
        let wide = s.messages(&Filter { scope: Scope::Everywhere, ..found(&both, "suma") }).unwrap();
        assert_eq!(wide.iter().map(|m| (m.header.uid, m.role)).collect::<Vec<_>>(), [(7, Role::Inbox)]);
        assert_eq!(s.known_uids(all, &[69, 70]).unwrap(), HashSet::from([70]));
        assert!(s.account(a).unwrap().is_some());
        assert_sound(&s.db);
    }

    #[test]
    fn found_mail_is_forgotten_unless_needed() {
        let mut s = Store::in_memory();
        let (a, ids) = with_folders(&mut s, "a@example.com", &[("Casa", Role::Other)]);
        let casa = ids[1];
        let found: Vec<Header> = (1..=8).map(|uid| header(uid, "Ion", "vechi")).collect();
        s.insert_found(casa, 9, &found, 50).unwrap();
        s.insert_headers(casa, &[header(100, "Ana", "nou")]).unwrap();
        let id = |s: &Store, uid| id_of(s, casa, uid);
        let state = Flags { flagged: true, ..Default::default() };
        s.refresh_strays(casa, &[(1, state), (100, state)], 50).unwrap();
        assert_eq!(s.flags(casa).unwrap()[&100], Flags::default()); // pe acesta îl știe sincronizarea
        let (two, three, four) = (id(&s, 2), id(&s, 3), id(&s, 4));
        s.snooze(&[two], 1_000).unwrap();
        s.want(&[three], Mark::Seen, true).unwrap();
        s.save_draft(&Draft { account_id: a, answers: Some(four), ..Default::default() }, 1).unwrap();
        s.refresh_strays(casa, &[(5, Flags::default())], 200).unwrap();
        assert!(!s.drop_stray(three).unwrap());
        assert!(!s.drop_stray(id(&s, 100)).unwrap());
        assert_eq!(s.forget_strays(100, 2).unwrap(), 2);
        assert_eq!(s.forget_strays(100, 2).unwrap(), 1);
        assert_eq!(s.forget_strays(100, 2).unwrap(), 0);
        let mut left: Vec<u32> = s.strays(casa).unwrap().into_keys().collect();
        left.sort_unstable();
        assert_eq!(left, [1, 2, 3, 4, 5]);
        let five = id(&s, 5);
        assert!(s.drop_stray(five).unwrap());

        // Un dosar niciodată sincronizat se poate lua de la capăt doar când nu mai are nimic de dus.
        assert!(!s.forget_found(casa).unwrap());
        s.drop_actions(casa).unwrap();
        s.finish_sync(casa, 9, false, 1).unwrap();
        assert!(!s.forget_found(casa).unwrap());
        s.deepen(casa, 900).unwrap();
        s.reset_folder(casa, None).unwrap();
        assert_eq!(s.folder_state(casa).unwrap().unwrap().depth, DEPTH);
        assert!(s.forget_found(casa).unwrap());
        assert_sound(&s.db);
    }

    #[test]
    fn a_full_list_can_grow() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[]);
        let headers: Vec<_> = (1..=PAGE as u32 + 5).map(|uid| header(uid, "Ana", "s")).collect();
        s.insert_headers(ids[0], &headers).unwrap();
        let count = |most| s.messages(&Filter { most, ..Default::default() }).unwrap().len();
        assert_eq!([0, 10, 2 * PAGE].map(count), [PAGE, PAGE, PAGE + 5]);
    }

    #[test]
    fn an_invitation_stays_with_its_message() {
        let (mut s, _, _) = sample();
        let with = Content { text: "Ședință".into(), invite: Some("BEGIN:VCALENDAR\r\n".into()), ..Default::default() };
        let without = Content { invite: None, ..with.clone() };
        let invite = |s: &Store, id| s.content(id).unwrap().and_then(|c| c.invite);
        s.set_start(1, &with, &[]).unwrap();
        s.set_ahead(1, &without, &[]).unwrap();
        assert_eq!(invite(&s, 1), with.invite);
        s.set_content(2, &with, &[]).unwrap();
        assert_eq!(s.content(2).unwrap(), Some(with.clone()));
        assert_eq!(s.forget_ahead(i64::MAX, (0, 1000), 50).unwrap(), 1);
        s.set_content(1, &without, &[]).unwrap();
        assert_eq!((invite(&s, 1), invite(&s, 2)), (None, with.invite));
    }

    #[test]
    fn an_answer_travels_with_its_draft_and_is_remembered() {
        let (mut s, a, _) = sample();
        let mut d = Draft { account_id: a, calendar: "BEGIN:VCALENDAR".into(), ..Default::default() };
        d.id = Some(s.save_draft(&d, 1).unwrap());
        let edited = Draft { body: "vin".into(), calendar: String::new(), ..d.clone() };
        s.save_draft(&edited, 2).unwrap();
        assert_eq!(s.draft(d.id.unwrap()).unwrap().unwrap(), Draft { body: "vin".into(), ..d });

        s.set_reply(a, "e@x", "", 2, Answer::Yes).unwrap();
        s.set_reply(a, "e@x", "20260101", 0, Answer::No).unwrap();
        s.set_reply(a, "e@x", "", 1, Answer::No).unwrap(); // la o formă mai veche
        assert_eq!(s.reply_to(a, "e@x", "").unwrap(), Some((2, Answer::Yes)));
        s.set_reply(a, "e@x", "", 2, Answer::Maybe).unwrap(); // s-a răzgândit
        assert_eq!(s.reply_to(a, "e@x", "").unwrap(), Some((2, Answer::Maybe)));
        assert_eq!(s.reply_to(a, "e@x", "20260101").unwrap(), Some((0, Answer::No)));
        assert_eq!(s.reply_to(a, "alt@x", "").unwrap(), None);
    }

    #[test]
    fn an_answer_is_remembered_only_after_it_left() {
        use crate::invite::{self, tests::GOOGLE};
        let (mut s, a, b) = sample();
        let uid = invite::parse(GOOGLE).unwrap().uid;
        let mut answer = |answer| {
            let calendar = invite::reply(GOOGLE, "eu@example.com", "Eu", answer, 0).unwrap();
            let id = s.save_draft(&Draft { account_id: a, calendar, ..Default::default() }, 1).unwrap();
            s.begin_send(id, "m@x").unwrap();
            s.fail_send(id, false).unwrap();
            let before = s.reply_to(a, &uid, "").unwrap();
            s.finish_send(id).unwrap();
            (before, s.reply_to(a, &uid, "").unwrap())
        };
        assert_eq!(answer(Answer::Yes), (None, Some((1, Answer::Yes))));
        assert_eq!(answer(Answer::No), (Some((1, Answer::Yes)), Some((1, Answer::No))));
        assert_eq!(s.reply_to(b, &uid, "").unwrap(), None);
        // Un mesaj obișnuit nu ține minte nimic.
        let id = s.save_draft(&Draft { account_id: b, body: GOOGLE.into(), ..Default::default() }, 1).unwrap();
        s.finish_send(id).unwrap();
        assert_eq!(s.reply_to(b, &uid, "").unwrap(), None);
        // Mesajul primește alt rând când e mutat, dar răspunsul e al evenimentului.
        s.db.execute("DELETE FROM messages", []).unwrap();
        assert!(s.reply_to(a, &uid, "").unwrap().is_some());
        s.remove_account(a).unwrap();
        assert_eq!(s.db.query_row("SELECT count(*) FROM replies", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn rules_are_kept_in_order() {
        let (mut s, a, _) = sample();
        let rule = |value: &str, action, account| Rule { id: 0, field: Field::From, value: value.into(), action, account, created: 7 };
        let mut first = rule("ana@x.ro", Action::Folder("Facturi".into()), Some(a));
        let mut star = rule("ana@x.ro", Action::Star, Some(a));
        let mut all = rule("@x.ro", Action::Archive, None);
        for r in [&mut first, &mut star, &mut all] {
            let (id, before) = s.add_rule(r).unwrap();
            assert_eq!(before, None);
            r.id = id;
        }
        assert_eq!(s.rules().unwrap(), [first.clone(), star.clone(), all.clone()]);
        // Altă mutare pentru aceeași condiție o înlocuiește, iar „Anulează” o pune la locul ei.
        let (id, before) = s.add_rule(&rule("Ana@x.ro", Action::Archive, Some(a))).unwrap();
        assert_eq!((s.rules().unwrap().len(), before.as_ref()), (3, Some(&first)));
        s.remove_rule(id).unwrap();
        s.add_rule(&before.unwrap()).unwrap();
        assert_eq!(s.rules().unwrap(), [first, star, all.clone()]);

        let tx = s.write().unwrap();
        assert!(first_time_ruled(&tx, a, "m@x", 5).unwrap());
        assert!(!first_time_ruled(&tx, a, "m@x", 6).unwrap());
        assert!(first_time_ruled(&tx, a, "n@x", 9).unwrap());
        tx.commit().unwrap();
        assert_eq!(s.forget_ruled(9).unwrap(), 1);
        s.remove_account(a).unwrap();
        assert_eq!(s.rules().unwrap(), [all]); // cea pentru toate conturile rămâne
        assert_eq!(s.forget_ruled(i64::MAX).unwrap(), 0);
        assert_sound(&s.db);
    }

    const NOW: i64 = 100 * 86_400;

    /// Un cont cu dosarele „Facturi” și „Casa”, și regulile date, făcute acum o zi.
    fn with_rules(rules: &[(&str, Action)]) -> (Store, i64, Vec<i64>) {
        let mut s = Store::in_memory();
        let list = [("Arhiva", Role::Archive), ("Facturi", Role::Other), ("Casa", Role::Other)];
        let (a, ids) = with_folders(&mut s, "a@example.com", &list);
        for (value, action) in rules {
            let account = matches!(action, Action::Folder(_)).then_some(a);
            let rule = Rule { id: 0, field: Field::From, value: (*value).into(), action: action.clone(), account, created: NOW - 86_400 };
            s.add_rule(&rule).unwrap();
        }
        (s, a, ids)
    }

    /// Sosește un mesaj de la ana@x.ro; întoarce câte au schimbat regulile.
    fn arrives(s: &mut Store, inbox: i64, uid: u32, id: &str, date: i64) -> usize {
        let h = Header { from_addr: "ana@x.ro".into(), date, ..with_id(uid, "Factura", id) };
        s.insert_headers(inbox, &[h]).unwrap();
        s.apply_rules(inbox, &[uid], true, NOW).unwrap()
    }

    #[test]
    fn the_oldest_move_wins_and_marks_add_up() {
        let folder = |name: &str| Action::Folder(name.into());
        let (mut s, _, ids) = with_rules(&[
            ("@x.ro", Action::Star), ("ana@x.ro", folder("Casa")), ("ana", folder("Facturi")), ("@x.ro", Action::Archive), ("ana", Action::Seen),
        ]);
        assert_eq!(arrives(&mut s, ids[0], 1, "m1", NOW), 1);
        assert_eq!(s.move_targets(ids[0]).unwrap(), [Place::Folder(ids[3])]);
        assert_eq!((s.wanted(ids[0], Mark::Seen, true).unwrap(), s.wanted(ids[0], Mark::Flagged, true).unwrap()), (vec![1], vec![1]));
        assert!(s.by_uid(ids[0], &[1]).unwrap().is_empty()); // nu se anunță
        assert_eq!(s.claim_moves(ids[0], Place::Folder(ids[3]), NOW).unwrap(), [(1, Copying::No)]); // pleacă imediat
        assert_sound(&s.db);
    }

    #[test]
    fn rules_leave_old_mail_and_handle_each_once() {
        let (mut s, a, ids) = with_rules(&[("ana@x.ro", Action::Archive)]);
        assert_eq!(arrives(&mut s, ids[0], 1, "m1", NOW - 2 * 86_400), 0); // dinainte de regulă
        s.db.execute("UPDATE rules SET created = 0", []).unwrap();
        assert_eq!(arrives(&mut s, ids[0], 2, "m2", NOW - 31 * 86_400), 0);
        for (uid, id) in [(3, "m3"), (4, "")] {
            assert_eq!(arrives(&mut s, ids[0], uid, id, NOW), 1);
            s.confirm_move(ids[0], &[uid]).unwrap();
            // Readus de utilizator, cu alt uid.
            assert_eq!(arrives(&mut s, ids[0], uid + 10, id, NOW), 0);
        }
        assert_eq!(s.move_targets(ids[0]).unwrap(), []);
        // Regula altui cont nu privește mesajul.
        let other = s.add_account(&account("b@example.com")).unwrap();
        s.db.execute("UPDATE rules SET account_id = ?1", [other]).unwrap();
        assert_eq!(arrives(&mut s, ids[0], 20, "m20", NOW), 0);
        s.remove_account(a).unwrap();
        assert_eq!(s.forget_ruled(i64::MAX).unwrap(), 0);
        assert_sound(&s.db);
    }

    #[test]
    fn the_last_choice_for_a_sender_wins() {
        let folder = || Action::Folder("Facturi".into());
        let (mut s, _, ids) = with_rules(&[("ana@x.ro", Action::Archive), ("ana@x.ro", folder())]);
        assert_eq!(arrives(&mut s, ids[0], 1, "m1", NOW), 1);
        assert_eq!(s.move_targets(ids[0]).unwrap(), [Place::Folder(ids[2])]);
        let (mut s, _, ids) = with_rules(&[("ana@x.ro", folder()), ("@x.ro", folder()), ("Ana@x.ro", Action::Archive)]);
        assert_eq!(arrives(&mut s, ids[0], 1, "m1", NOW), 1);
        assert_eq!(s.move_targets(ids[0]).unwrap(), [Place::Archive]);
        // Fără ultima, rămâne cea dinainte.
        let last = s.rules().unwrap()[2].id;
        s.remove_rule(last).unwrap();
        assert_eq!(arrives(&mut s, ids[0], 2, "m2", NOW), 1);
        assert_eq!(s.move_targets(ids[0]).unwrap(), [Place::Archive, Place::Folder(ids[2])]);
        // Altă condiție, aleasă la urmă, nu trece înaintea celei vechi.
        let (mut s, _, ids) = with_rules(&[("ana@x.ro", Action::Archive), ("@x.ro", folder())]);
        assert_eq!(arrives(&mut s, ids[0], 1, "m1", NOW), 1);
        assert_eq!(s.move_targets(ids[0]).unwrap(), [Place::Archive]);
    }

    #[test]
    fn mails_with_the_same_id_are_told_apart() {
        let (mut s, _, ids) = with_rules(&[("ana@x.ro", Action::Archive)]);
        assert_eq!(arrives(&mut s, ids[0], 1, "m2", NOW - 60), 1); // alt subiect
        let two = [3, 4].map(|uid| Header { from_addr: "ana@x.ro".into(), date: NOW, ..with_id(uid, "Lista", "m2") });
        s.insert_headers(ids[0], &two).unwrap();
        assert_eq!(s.apply_rules(ids[0], &[3, 4], true, NOW).unwrap(), 2);
        s.confirm_move(ids[0], &[3, 4]).unwrap();
        // Readus, pe un server care pierde data primirii.
        s.insert_headers(ids[0], &[Header { uid: 5, date: NOW + 60, ..two[0].clone() }]).unwrap();
        assert_eq!(s.apply_rules(ids[0], &[5], true, NOW).unwrap(), 0);
    }

    #[test]
    fn mail_moved_with_the_rule_can_come_back() {
        let (mut s, a, ids) = with_rules(&[]);
        let mail = |uid| Header { from_addr: "ana@x.ro".into(), date: NOW - 120, ..with_id(uid, "Factura", "m1") };
        s.insert_headers(ids[0], &[mail(1)]).unwrap();
        s.add_rule(&Rule { id: 0, field: Field::From, value: "ana@x.ro".into(), action: Action::Folder("Facturi".into()), account: Some(a), created: NOW }).unwrap();
        s.request_move(&[1], Place::Folder(ids[2]), NOW).unwrap();
        s.confirm_move(ids[0], &[1]).unwrap();
        s.insert_headers(ids[0], &[mail(9)]).unwrap();
        assert_eq!(s.apply_rules(ids[0], &[9], true, NOW + 10 * 86_400).unwrap(), 0);
        assert_eq!(arrives(&mut s, ids[0], 10, "m2", NOW - 60), 1); // sosit între timp
    }

    #[test]
    fn rules_leave_what_the_user_already_handled() {
        let (mut s, _, ids) = with_rules(&[("ana@x.ro", Action::Archive), ("ana@x.ro", Action::Seen)]);
        s.db.execute("UPDATE folders SET uid_validity = 7", []).unwrap();
        let found = [1, 2, 3].map(|uid| Header { from_addr: "ana@x.ro".into(), date: NOW, ..with_id(uid, "Factura", &format!("m{uid}")) });
        assert!(s.insert_found(ids[0], 7, &found, NOW).unwrap());
        s.snooze(&[1], NOW + 9999).unwrap();
        s.want(&[2], Mark::Seen, true).unwrap();
        s.insert_headers(ids[0], &found).unwrap();
        assert_eq!(s.apply_rules(ids[0], &[1, 2, 3], true, NOW).unwrap(), 1);
        assert_eq!(s.snoozed_count().unwrap(), 1);
        assert_eq!(s.wanted(ids[0], Mark::Seen, true).unwrap(), [2, 3]);
    }

    #[test]
    fn a_rule_without_its_folder_waits() {
        let (mut s, a, ids) = with_rules(&[("ana@x.ro", Action::Folder("Facturi".into()))]);
        let only = |role| [listed("Arhiva", Role::Archive), listed("Facturi", role)];
        s.set_folders(a, &only(Role::Other)[..1]).unwrap();
        assert_eq!(arrives(&mut s, ids[0], 1, "m1", NOW), 0);
        s.set_folders(a, &only(Role::Trash)).unwrap(); // un dosar devenit Coș nu primește nimic
        assert_eq!(s.apply_rules(ids[0], &[1], true, NOW).unwrap(), 0);
        s.set_folders(a, &only(Role::Other)).unwrap();
        assert_eq!(s.apply_rules(ids[0], &[1], true, NOW).unwrap(), 1); // nu fusese socotit rezolvat
        // Fără arhivă, regula care arhivează tace.
        let (mut s, _, ids) = with_rules(&[("ana@x.ro", Action::Archive)]);
        s.insert_headers(ids[0], &[Header { from_addr: "ana@x.ro".into(), date: NOW, ..with_id(1, "x", "m1") }]).unwrap();
        assert_eq!(s.apply_rules(ids[0], &[1], false, NOW).unwrap(), 0);
    }

    #[test]
    fn a_new_rule_knows_what_is_already_there() {
        let (mut s, a, ids) = with_rules(&[]);
        let b = s.add_account(&account("b@example.com")).unwrap();
        let inbox = s.folder(b, "INBOX").unwrap().id;
        for (n, folder) in [ids[0], ids[0], ids[1], inbox].into_iter().enumerate() {
            let from = if n == 1 { "dan@x.ro" } else { "ana@x.ro" };
            s.insert_headers(folder, &[Header { from_addr: from.into(), ..header(n as u32 + 1, "x", "s") }]).unwrap();
        }
        let rule = |action, account| Rule { id: 0, field: Field::From, value: "ANA@x.ro".into(), action, account, created: NOW };
        assert_eq!(s.covered(&rule(Action::Folder("Casa".into()), Some(a))).unwrap(), [1]);
        assert_eq!(s.covered(&rule(Action::Archive, None)).unwrap(), [1]); // al doilea cont nu are arhivă
        assert_eq!(s.covered(&rule(Action::Star, None)).unwrap(), [1, 4]);
        // Un mesaj vechi, găsit doar prin căutare, nu se vede în Inbox și rămâne la locul lui.
        s.db.execute("UPDATE folders SET uid_validity = 7 WHERE id = ?1", [ids[0]]).unwrap();
        assert!(s.insert_found(ids[0], 7, &[Header { from_addr: "ana@x.ro".into(), ..header(9, "x", "s") }], NOW).unwrap());
        assert_eq!(s.covered(&rule(Action::Star, None)).unwrap(), [1, 4]);
        s.request_move(&[1], Place::Archive, 9).unwrap();
        assert_eq!(s.covered(&rule(Action::Archive, None)).unwrap(), [0; 0]);
    }

    fn letter(uid: u32, from: &str, subject: &str, signals: Signals) -> Header {
        Header { from_addr: from.into(), signals, ..header(uid, "X", subject) }
    }

    fn kind_of(s: &Store, uid: u32) -> Kind {
        s.messages(&Filter::default()).unwrap().into_iter().find(|m| m.header.uid == uid).unwrap().kind
    }

    #[test]
    fn the_choice_of_the_user_covers_every_account_and_time() {
        let (mut s, a, b) = sample();
        let (fa, fb) = (s.folder(a, "INBOX").unwrap().id, s.folder(b, "INBOX").unwrap().id);
        let news = Signals::UNSUBSCRIBE;
        s.insert_headers(fa, &[letter(10, "Salut@Firma.ro", "Noutăți", news), letter(11, "alt@firma.ro", "Noutăți", news)]).unwrap();
        s.insert_headers(fb, &[letter(12, "salut@firma.ro", "Salut", Signals::HAND)]).unwrap();
        let kinds = |s: &Store| [10, 11, 12].map(|uid| kind_of(s, uid));
        let automatic = [Kind::Newsletter, Kind::Newsletter, Kind::Person];
        assert_eq!(kinds(&s), automatic);

        assert_eq!(s.choose_kind(" SALUT@firma.ro ", Some(Kind::Notification)).unwrap(), None);
        assert_eq!(kinds(&s), [Kind::Notification, Kind::Newsletter, Kind::Notification]);
        assert_eq!(s.choose_kind("salut@firma.ro", Some(Kind::Person)).unwrap(), Some(Kind::Notification));
        assert_eq!(s.chosen_kind("Salut@firma.RO").unwrap(), Some(Kind::Person));
        s.insert_headers(fb, &[letter(13, "salut@firma.ro", "Reduceri", news)]).unwrap();
        assert_eq!(kind_of(&s, 13), Kind::Person);
        let (id, uid) = (s.messages(&Filter::default()).unwrap()[0].id, [13]);
        assert_eq!((s.message(id).unwrap().unwrap().kind, s.by_uid(fb, &uid).unwrap()[0].kind), (Kind::Person, Kind::Person));
        // „Anulează”
        assert_eq!(s.choose_kind("salut@firma.ro", None).unwrap(), Some(Kind::Person));
        assert_eq!((kinds(&s), s.chosen_kind("salut@firma.ro").unwrap()), (automatic, None));

        // Alegerea trece și peste faptul că utilizatorul i-a scris.
        s.add_contacts(a, ["salut@firma.ro"]).unwrap();
        assert_eq!(kinds(&s), [Kind::Person, Kind::Newsletter, Kind::Person]);
        s.choose_kind("salut@firma.ro", Some(Kind::Newsletter)).unwrap();
        assert_eq!(kinds(&s)[0], Kind::Newsletter);

        // Fără adresă nu e nimic de ales.
        s.insert_headers(fa, &[letter(20, "", "x", Signals::HAND)]).unwrap();
        assert_eq!(s.choose_kind(" ", Some(Kind::Newsletter)).unwrap(), None);
        assert_eq!((s.chosen_kind("").unwrap(), kind_of(&s, 20)), (None, Kind::Person));

        // Odată cu contul pleacă și ce știa despre el.
        s.choose_kind("alt@firma.ro", Some(Kind::Person)).unwrap();
        s.remove_account(a).unwrap();
        assert_eq!((s.chosen_kind("alt@firma.ro").unwrap(), s.chosen_kind("salut@firma.ro").unwrap()), (None, Some(Kind::Newsletter)));
        let left = |sql: &str| s.db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((left("SELECT count(*) FROM contacts"), left("SELECT count(*) FROM sorting")), (0, 3));
    }

    #[test]
    fn whoever_the_user_wrote_to_is_a_person() {
        let mut s = Store::in_memory();
        let (a, f) = with_folders(&mut s, "Eu@example.com", &[("Sent", Role::Sent), ("Junk", Role::Junk), ("Tot", Role::Archive)]);
        let many = Signals::UNSUBSCRIBE | Signals::LIST;
        let answer = |uid, from: &str, to: &str| Header { thread: Thread { references: to.into(), ..Default::default() }, ..letter(uid, from, "Re: x", many) };
        s.insert_headers(f[0], &[
            letter(1, "ana@x.ro", "x", many), letter(2, "dan@x.ro", "x", many), letter(3, "noreply@x.ro", "x", many),
            letter(4, "ela@x.ro", "x", many), letter(5, "fals@x.ro", "x", many), letter(6, "gil@x.ro", "x", many),
            answer(7, "birou@x.ro", "z@eu t@eu"),
        ]).unwrap();
        let people = |s: &Store| (1..=7).filter(|uid| kind_of(s, *uid) == Kind::Person).collect::<Vec<u32>>();
        assert_eq!(people(&s), [0; 0]);

        // Din Trimise, din „Toate mesajele” și de aici. Un fals din Spam, în numele lui, nu contează.
        let own = |uid, to: &str, id: &str| Header { from_addr: "eu@Example.com".into(), recipients: to.into(), ..with_id(uid, "x", id) };
        s.insert_headers(f[1], &[own(1, "Ana@X.ro, noreply@x.ro", "a@eu")]).unwrap();
        assert_eq!(people(&s), [1]);
        s.insert_headers(f[2], &[own(1, "fals@x.ro", "s@eu")]).unwrap();
        s.insert_headers(f[3], &[own(1, "dan@x.ro", "b@eu")]).unwrap();
        assert_eq!(people(&s), [1, 2]);
        let person = |email: &str| Person { name: String::new(), email: email.into() };
        let id = s.save_draft(&Draft { account_id: a, cc: vec![person("Ela@x.ro")], ..Default::default() }, 1).unwrap();
        assert_eq!(people(&s), [1, 2]); // o ciornă nu e un mesaj trimis
        s.finish_send(id).unwrap();
        assert_eq!((people(&s), s.draft(id).unwrap()), (vec![1, 2, 4], None));
        // I s-a răspuns de pe telefon.
        s.apply_changes(f[0], &[(6, Flags { answered: true, ..Default::default() })], &[]).unwrap();
        assert_eq!(people(&s), [1, 2, 4, 6]);

        // Răspunde la un mesaj al utilizatorului, de la altă adresă: mesajul lui vine după răspuns,
        // apoi înainte.
        s.insert_headers(f[1], &[own(2, "altcineva@x.ro", "z@eu")]).unwrap();
        assert_eq!(people(&s), [1, 2, 4, 6, 7]);
        s.insert_headers(f[0], &[answer(8, "ghiseu@x.ro", "z@eu"), answer(9, "ghiseu@x.ro", "strain@x.ro")]).unwrap();
        assert_eq!((kind_of(&s, 8), kind_of(&s, 9)), (Kind::Person, Kind::Newsletter));
        // Ce a scris el nu intră niciodată într-un grup.
        let sent = s.messages(&Filter { scope: Scope::Role(Role::Sent), ..Default::default() }).unwrap();
        assert!(sent.iter().all(|m| m.kind == Kind::Person));
    }

    #[test]
    fn old_mail_is_guessed_then_sorted() {
        let mut s = Store::in_memory();
        let (_, f) = with_folders(&mut s, "eu@x.ro", &[]);
        let inbox = f[0];
        s.insert_headers(inbox, &[letter(1, "noreply@x.ro", "x", Signals::HAND), letter(2, "ana@x.ro", "x", Signals::HAND), letter(3, "dan@x.ro", "x", Signals::HAND)]).unwrap();
        s.forget_signals();
        let kinds = |s: &Store| [1, 2, 3].map(|uid| kind_of(s, uid));
        assert_eq!(kinds(&s), [Kind::Notification, Kind::Person, Kind::Person]);
        s.set_content(id_of(&s, inbox, 2), &Content { text: "x".into(), unsubscribe: Some("https://x.ro/u".into()), ..Default::default() }, &[]).unwrap();
        assert_eq!(kinds(&s)[1], Kind::Newsletter);

        let uids = |found: Vec<(i64, u32, bool)>| found.into_iter().map(|(_, uid, tried)| (uid, tried)).collect::<Vec<_>>();
        assert_eq!(uids(s.unsorted(inbox, 9, 9).unwrap()), [(3, false), (2, false), (1, false)]);
        assert_eq!(uids(s.unsorted(inbox, 2, 9).unwrap()), [(3, false), (2, false)]);
        let third = id_of(&s, inbox, 3);
        s.count_sorting(&[third], 1).unwrap();
        assert_eq!(uids(s.unsorted(inbox, 9, 9).unwrap()), [(2, false), (1, false), (3, true)]);
        assert_eq!(kinds(&s)[2], Kind::Person); // o încercare nu e un răspuns
        s.count_sorting(&[third], -1).unwrap();
        s.count_sorting(&[third], 2).unwrap();
        assert_eq!(uids(s.unsorted(inbox, 9, 1).unwrap()), [(2, false)]);

        // Doar o schimbare adevărată cere o listă nouă.
        assert!(!s.set_signals(inbox, &[(1, Signals::AUTO), (2, Signals::UNSUBSCRIBE), (99, Signals::AUTO)]).unwrap());
        assert!(s.set_signals(inbox, &[(3, Signals::UNSUBSCRIBE)]).unwrap());
        assert_eq!(kinds(&s), [Kind::Notification, Kind::Newsletter, Kind::Newsletter]);
        assert!(s.unsorted(inbox, 9, 9).unwrap().is_empty());

        // Gmail mai are ceva de spus doar despre cele nesigure, o singură dată.
        assert!(s.set_signals(inbox, &[(3, Signals::HAND)]).unwrap());
        assert_eq!(s.uncategorized(inbox).unwrap(), [1, 2]);
        assert!(s.set_category(inbox, &[2, 99], Category::Notices).unwrap());
        assert!(!s.set_category(inbox, &[1], Category::Primary).unwrap());
        assert!(s.uncategorized(inbox).unwrap().is_empty());
        assert_eq!(kinds(&s), [Kind::Notification, Kind::Notification, Kind::Person]);
        // Un antet recitit nu uită ce a spus Gmail.
        assert!(!s.set_signals(inbox, &[(2, Signals::UNSUBSCRIBE)]).unwrap());
    }

    #[test]
    fn newer_file_is_refused() {
        let s = Store::in_memory();
        s.db.pragma_update(None, "user_version", 99).unwrap();
        assert!(Store::init(s.db).is_err());
    }

    fn listed(name: &str, role: Role) -> Listed {
        Listed { name: name.into(), title: String::new(), role }
    }

    fn scope(scope: Scope) -> Filter {
        Filter { scope, ..Default::default() }
    }

    /// Un cont ca la Gmail, cu dosarele date; întoarce id-urile lor, Inbox primul.
    fn with_folders(s: &mut Store, email: &str, list: &[(&str, Role)]) -> (i64, Vec<i64>) {
        let a = s.add_account(&account(email)).unwrap();
        let mut ids = vec![s.folder(a, "INBOX").unwrap().id];
        let all: Vec<Listed> = list.iter().map(|(name, role)| listed(name, *role)).collect();
        s.set_folders(a, &all).unwrap();
        ids.extend(list.iter().map(|(name, _)| s.folder(a, name).unwrap().id));
        (a, ids)
    }

    fn with_id(uid: u32, subject: &str, id: &str) -> Header {
        Header { thread: Thread { message_id: id.into(), ..Default::default() }, ..header(uid, "Ana", subject) }
    }

    #[test]
    fn folders_are_ordered_and_scoped() {
        let mut s = Store::in_memory();
        let (a, ids) = with_folders(&mut s, "a@example.com", &[
            ("Zăpadă", Role::Other), ("Trash", Role::Trash), ("Spam", Role::Junk), ("Șantier", Role::Other),
            ("Sent", Role::Sent), ("Altele", Role::Other), ("Arhiva", Role::Archive), ("Drafts", Role::Drafts),
        ]);
        let (b, other) = with_folders(&mut s, "b@example.com", &[("Bin", Role::Trash)]);
        let names: Vec<_> = s.folders().unwrap().into_iter().map(|f| (f.account_id, f.title)).collect();
        let expected = ["INBOX", "Drafts", "Sent", "Arhiva", "Spam", "Trash", "Altele", "Șantier", "Zăpadă"];
        assert_eq!(names[..9].iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(), expected);
        assert!(names[..9].iter().all(|(id, _)| *id == a) && names[9..].iter().all(|(id, _)| *id == b));

        for (n, folder) in ids.iter().chain(&other).enumerate() {
            s.insert_headers(*folder, &[header(n as u32 + 1, "Ana", &format!("s{n}"))]).unwrap();
        }
        assert_eq!(subjects(&s, Filter::default()), ["s9", "s0"]);
        assert_eq!(subjects(&s, scope(Scope::Role(Role::Trash))), ["s10", "s2"]);
        assert_eq!(subjects(&s, scope(Scope::Folder(ids[1]))), ["s1"]);
        let f = Filter { accounts: vec![a], ..scope(Scope::Role(Role::Trash)) };
        assert_eq!(subjects(&s, f), ["s2"]);
        // Peste tot: fără Spam și Coș.
        assert_eq!(subjects(&s, scope(Scope::Everywhere)), ["s9", "s8", "s7", "s6", "s5", "s4", "s1", "s0"]);
        let m = &s.messages(&scope(Scope::Role(Role::Sent))).unwrap()[0];
        assert_eq!((m.folder_id, m.role), (ids[5], Role::Sent));
        assert_eq!(s.by_uid(ids[5], &[6]).unwrap()[0].role, Role::Sent);
        // Doar Inbox se numără la necitite, iar Spamul nu apare la completarea adreselor.
        assert_eq!(s.unread().unwrap(), HashMap::from([(a, 1), (b, 1)]));
        assert!(!s.senders("", 50).unwrap().iter().any(|(_, address)| address == "4@example.com"));
    }

    #[test]
    fn copies_of_a_message_appear_once() {
        let mut s = Store::in_memory();
        let list = [("All", Role::Archive), ("Sent", Role::Sent), ("Label", Role::Other), ("Trash", Role::Trash)];
        let (_, ids) = with_folders(&mut s, "a@example.com", &list);
        let (_, other) = with_folders(&mut s, "b@example.com", &list);
        let [inbox, all, sent, label, trash] = ids[..] else { unreachable!() };
        s.insert_headers(inbox, &[with_id(1, "1", "m1")]).unwrap();
        s.insert_headers(label, &[with_id(1, "1", "m1"), with_id(3, "3", "m3")]).unwrap();
        s.insert_headers(sent, &[with_id(2, "2", "m2")]).unwrap();
        s.insert_headers(all, &[
            with_id(1, "1", "m1"), with_id(2, "2", "m2"), with_id(3, "3", "m3"),
            with_id(4, "4", "m4"), with_id(5, "fără id", ""), with_id(6, "tot fără id", ""),
        ]).unwrap();
        s.insert_headers(trash, &[with_id(4, "4", "m4")]).unwrap();
        s.insert_headers(other[0], &[with_id(1, "1", "m1")]).unwrap();
        // Copiile unui mesaj sunt la fel, deci se recunosc după dosar.
        let names = [(inbox, "inbox"), (label, "label"), (sent, "sent"), (all, "all"), (trash, "coș"), (other[0], "alt cont")];
        let subjects = |s: &Store, filter: Filter| -> Vec<String> {
            let place = |m: &Message| names.iter().find(|(id, _)| *id == m.folder_id).unwrap().1;
            s.messages(&filter).unwrap().iter().map(|m| format!("{} {}", place(m), m.header.subject)).collect()
        };
        // Mesaje din versiunea 1, fără Message-ID citit.
        s.db.execute("UPDATE messages SET message_id = NULL WHERE subject LIKE '%fără id'", []).unwrap();
        let everywhere = || scope(Scope::Everywhere);
        let mut found = subjects(&s, everywhere());
        found.sort();
        assert_eq!(found, ["all 4", "all fără id", "all tot fără id", "alt cont 1", "inbox 1", "label 3", "sent 2"]);

        // Steaua scoasă din Inbox contează la Gmail, chiar dacă o copie încă o are.
        s.set_provider("gmail");
        s.db.execute("UPDATE messages SET flagged = 1 WHERE message_id = 'm1'", []).unwrap();
        let first = s.messages(&scope(Scope::Folder(inbox))).unwrap()[0].id;
        let starred = || Filter { starred: true, ..everywhere() };
        assert_eq!(subjects(&s, starred()).len(), 2);
        s.want(&[first], Mark::Flagged, false).unwrap();
        assert_eq!(subjects(&s, starred()), ["alt cont 1"]);
        // Cât timp e pe ecran, rândul rămâne.
        let kept = Filter { keep: vec![first], ..starred() };
        assert_eq!(subjects(&s, kept.clone()).len(), 2);
        assert_eq!(subjects(&s, Filter { text: "1".into(), ..kept }).len(), 2);

        // Arhivat: rămâne vizibil printr-o copie. Șters: „Toate mesajele” nu îl readuce.
        s.request_move(&[first], Place::Archive, 99).unwrap();
        assert!(subjects(&s, everywhere()).contains(&"label 1".to_owned()));
        let copy = s.messages(&scope(Scope::Folder(label))).unwrap().into_iter().find(|m| m.header.subject == "1").unwrap().id;
        s.request_move(&[copy], Place::Archive, 99).unwrap();
        assert!(subjects(&s, everywhere()).contains(&"all 1".to_owned()));
        s.undo_move(&[first]).unwrap();
        s.request_move(&[first], Place::Trash, 99).unwrap();
        let left = subjects(&s, everywhere());
        assert!(!left.contains(&"all 1".to_owned()) && left.contains(&"alt cont 1".to_owned()));

        // Căutarea găsește și copia al cărei text e singurul descărcat.
        let deep = s.messages(&scope(Scope::Folder(all))).unwrap().into_iter().find(|m| m.header.subject == "2").unwrap().id;
        s.set_body(deep, "cuvântrar").unwrap();
        assert_eq!(subjects(&s, Filter { text: "cuvantrar".into(), ..everywhere() }), ["all 2"]);
        let f = Filter { text: "cuvantrar".into(), unread: true, since: Some(1), ..everywhere() };
        assert_eq!(subjects(&s, f), ["all 2"]); // parametrii rămân în ordine
    }

    #[test]
    fn different_mails_with_one_id_all_appear() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[("Sent", Role::Sent), ("Casa", Role::Other)]);
        // Unii expeditori folosesc un singur Message-ID, iar oricine poate copia unul străin.
        let with_id = |uid, subject: &str, id: &str| Header { from_addr: "a@x.ro".into(), ..with_id(uid, subject, id) };
        let fake = Header { from_addr: "alt@x.ro".into(), ..with_id(3, "factura mai", "const@bank") };
        let list = [with_id(1, "factura mai", "const@bank"), with_id(2, "factura iunie", "const@bank")];
        s.insert_headers(ids[0], &list).unwrap();
        s.insert_headers(ids[2], &[fake, with_id(4, "factura aprilie", "const@bank"), with_id(5, "către mine", "eu@x")]).unwrap();
        s.insert_headers(ids[1], &[with_id(6, "către mine", "eu@x")]).unwrap();
        // De două ori în același dosar, ca în lista lui.
        s.insert_headers(ids[2], &[with_id(7, "dublu", "d@x"), with_id(8, "dublu", "d@x")]).unwrap();
        let everywhere = |text: &str| Filter { text: text.into(), ..scope(Scope::Everywhere) };
        assert_eq!(subjects(&s, everywhere("factura")).len(), 4);
        assert_eq!(subjects(&s, everywhere("dublu")).len(), 2);
        assert_eq!(subjects(&s, everywhere("catre")).len(), 1);
        // În afară de Gmail, fiecare copie are steaua ei.
        let list = s.messages(&scope(Scope::Folder(ids[2]))).unwrap();
        let copy = list.iter().find(|m| m.header.subject == "către mine").unwrap().id;
        s.want(&[copy], Mark::Flagged, true).unwrap();
        assert_eq!(subjects(&s, Filter { starred: true, ..everywhere("") }), ["către mine"]);
    }

    #[test]
    fn mail_already_in_the_inbox_is_not_moved_there() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[("All", Role::Archive)]);
        s.insert_headers(ids[0], &[with_id(1, "unu", "m1")]).unwrap();
        s.insert_headers(ids[1], &[with_id(1, "unu", "m1"), with_id(2, "doi", "m2"), with_id(3, "alt unu", "m1"), with_id(4, "fără", "")]).unwrap();
        let mut move_to_inbox = |subject: &str| {
            let list = s.messages(&scope(Scope::Folder(ids[1]))).unwrap();
            let id = list.iter().find(|m| m.header.subject == subject).unwrap().id;
            s.request_move(&[id], Place::Inbox, 9).unwrap()
        };
        assert_eq!(["unu", "doi", "alt unu", "fără"].map(&mut move_to_inbox), [0, 1, 1, 1]);
    }

    #[test]
    fn every_order() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[("Sent", Role::Sent)]);
        let mail = |uid, from: &str, subject: &str, seen| {
            let mut h = header(uid, from, subject);
            h.flags.seen = seen;
            h
        };
        s.insert_headers(ids[0], &[
            mail(1, "Ștefan", "Re: Înghețată", true),
            mail(2, "Tudor", "înger", false),
            mail(3, "șerban", "Zăpadă", true),
            mail(4, "Sandu", "Fwd: RE: Țiglă", false),
            mail(5, "", "tigaie", true), // fără nume: contează adresa, 5@example.com
            mail(6, "Ăla", "Factura", true),
            mail(7, "Ștefan", "", false),
        ])
        .unwrap();
        let order = |sort| {
            let found = s.messages(&Filter { sort, ..Default::default() }).unwrap();
            found.iter().map(|m| m.header.uid).collect::<Vec<_>>()
        };
        assert_eq!(order(Sort::Newest), [7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(order(Sort::Oldest), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(order(Sort::Unread), [7, 4, 2, 6, 5, 3, 1]);
        assert_eq!(order(Sort::Sender), [5, 6, 4, 3, 7, 1, 2]);
        assert_eq!(order(Sort::Subject), [7, 6, 2, 1, 5, 4, 3]);
        // Titlurile grupurilor urmează ordinea, fiecare o singură dată.
        for (sort, letters) in [(Sort::Sender, "#AST"), (Sort::Subject, "#FITZ")] {
            let found = s.messages(&Filter { sort, ..Default::default() }).unwrap();
            let mut groups: Vec<_> = found.iter().map(|m| text::group(&m.sort_key(sort))).collect();
            groups.dedup();
            assert_eq!(groups.concat(), letters);
        }
        // Dorința utilizatorului contează, nu ce știe serverul.
        let id = s.messages(&Filter::default()).unwrap()[0].id;
        s.want(&[id], Mark::Seen, true).unwrap();
        let found = s.messages(&Filter { sort: Sort::Unread, ..Default::default() }).unwrap();
        assert_eq!(found.iter().map(|m| m.header.uid).collect::<Vec<_>>(), [4, 2, 7, 6, 5, 3, 1]);

        // În Trimise se ordonează după destinatar.
        let sent = |uid, to: &str| Header { recipients: to.into(), ..header(uid, "Eu", "x") };
        s.insert_headers(ids[1], &[sent(1, "zoe@x.ro"), sent(2, "ana@x.ro")]).unwrap();
        let f = Filter { sort: Sort::Sender, ..scope(Scope::Role(Role::Sent)) };
        assert_eq!(s.messages(&f).unwrap()[0].header.recipients, "ana@x.ro");
    }

    #[test]
    fn counts_follow_both_sides() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[("Casa", Role::Other)]);
        let folder = ids[1];
        let counts = |s: &Store| {
            let f = s.folders().unwrap().into_iter().find(|f| f.id == folder).unwrap();
            (f.unread, f.total, f.synced, f.more)
        };
        assert_eq!(counts(&s), (0, 0, false, false));
        assert!(s.set_status(folder, 5, 700).unwrap());
        assert!(!s.set_status(folder, 5, 700).unwrap());
        assert_eq!(counts(&s), (5, 700, false, false));
        // Mesajele descărcate erau deja numărate de server.
        let mut headers: Vec<_> = (1..=4).map(|uid| header(uid, "Ana", "s")).collect();
        headers[3].flags.seen = true;
        s.insert_headers(folder, &headers).unwrap();
        assert_eq!(counts(&s), (5, 700, false, false));
        s.finish_sync(folder, 700, true, 1).unwrap();
        assert_eq!(counts(&s), (5, 700, true, true));
        // Citit și mutat local: numerele scad pe loc și nu sar înapoi la confirmare.
        let list = s.messages(&scope(Scope::Folder(folder))).unwrap();
        s.want(&[list[1].id], Mark::Seen, true).unwrap();
        s.request_move(&[list[2].id], Place::Trash, 0).unwrap();
        assert_eq!(counts(&s), (3, 699, true, true));
        s.confirm_mark(folder, &[3], Mark::Seen, true).unwrap();
        s.confirm_move(folder, &[2]).unwrap();
        assert_eq!(counts(&s), (3, 699, true, true));
        s.set_status(folder, 3, 699).unwrap();
        assert_eq!(counts(&s), (3, 699, true, true));
        // Un mesaj nou, pe care STATUS încă nu îl numărase.
        s.set_status(folder, 1, 3).unwrap();
        s.insert_headers(folder, &[header(9, "Ana", "nou")]).unwrap();
        assert_eq!((counts(&s).0, counts(&s).1), (2, 4));
        s.finish_sync(folder, 3, false, 2).unwrap();
        assert_eq!(counts(&s), (2, 3, true, false));
        // STATUS care vede mesaje încă nedescărcate.
        s.set_status(folder, 4, 5).unwrap();
        assert_eq!((counts(&s).0, counts(&s).1), (4, 5));
        s.reset_folder(folder, Some(9)).unwrap();
        assert_eq!(counts(&s), (4, 5, false, false));
    }

    #[test]
    fn older_unread_mail_stays_counted() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[("Casa", Role::Other)]);
        let folder = ids[1];
        let unread = |s: &Store| s.folders().unwrap().into_iter().find(|f| f.id == folder).unwrap().unread;
        s.set_status(folder, 10, 700).unwrap();
        s.insert_headers(folder, &[header(1, "Ana", "a"), header(2, "Ana", "b")]).unwrap();
        assert!(s.finish_sync(folder, 700, true, 1).unwrap());
        assert_eq!(unread(&s), 10);
        // Citit aici, apoi sincronizat fără STATUS: numărul scade și nu sare înapoi.
        let id = s.messages(&scope(Scope::Folder(folder))).unwrap()[0].id;
        s.want(&[id], Mark::Seen, true).unwrap();
        s.confirm_mark(folder, &[2], Mark::Seen, true).unwrap();
        assert!(s.finish_sync(folder, 700, true, 2).unwrap());
        assert_eq!(unread(&s), 9);
        assert!(!s.finish_sync(folder, 700, true, 3).unwrap());
    }

    #[test]
    fn vanished_folders_go_when_nothing_waits() {
        let mut s = Store::in_memory();
        let (a, ids) = with_folders(&mut s, "a@example.com", &[("Casa", Role::Other), ("Vechi", Role::Other)]);
        s.insert_headers(ids[1], &[header(1, "Ana", "casa")]).unwrap();
        s.insert_headers(ids[2], &[header(2, "Ana", "vechi"), header(3, "Ana", "pleacă")]).unwrap();
        let moving = s.messages(&scope(Scope::Folder(ids[2]))).unwrap()[0].id;
        s.request_move(&[moving], Place::Folder(ids[1]), 0).unwrap();
        let names = |s: &Store| s.folders().unwrap().into_iter().map(|f| f.title).collect::<Vec<_>>();
        // „Vechi” are o mutare în așteptare: nu se mai vede, dar nu se șterge.
        let casa = Listed { title: "Casă".into(), ..listed("Casa", Role::Other) };
        assert!(s.set_folders(a, std::slice::from_ref(&casa)).unwrap());
        assert!(!s.set_folders(a, std::slice::from_ref(&casa)).unwrap());
        assert_eq!(names(&s), ["INBOX", "Casă"]);
        assert_eq!(s.folder_state(ids[2]).unwrap().unwrap().name, "Vechi");
        assert_eq!(s.folder(a, "Casa").unwrap().id, ids[1]); // același dosar, cu mesajele lui
        // Dispare și ținta: mutarea rămâne fără destinație și se refuză, mesajul nu se pierde.
        s.set_folders(a, &[]).unwrap();
        assert_eq!(s.folder_state(ids[1]).unwrap(), None);
        assert_eq!(s.move_targets(ids[2]).unwrap(), [Place::Folder(0)]);
        assert_eq!(s.claim_moves(ids[2], Place::Folder(0), 9).unwrap(), [(3, Copying::No)]);
        s.reject_move(ids[2], &[3]).unwrap();
        assert_eq!(subjects(&s, scope(Scope::Folder(ids[2]))), ["pleacă", "vechi"]);
        s.set_folders(a, &[]).unwrap();
        assert_eq!(names(&s), ["INBOX"]); // INBOX nu se șterge niciodată
        assert!(subjects(&s, scope(Scope::Everywhere)).is_empty());
        assert_sound(&s.db);
    }

    #[test]
    fn moves_have_limits() {
        let mut s = Store::in_memory();
        let list = [("Trash", Role::Trash), ("Junk", Role::Junk), ("Casa", Role::Other)];
        let (_, ids) = with_folders(&mut s, "a@example.com", &list);
        let (_, other) = with_folders(&mut s, "b@example.com", &[("Casa", Role::Other)]);
        for (n, folder) in ids.iter().enumerate() {
            s.insert_headers(*folder, &[header(n as u32 + 1, "Ana", "s")]).unwrap();
        }
        let id = |n: usize| n as i64 + 1;
        let mut moved = |n: usize, place| {
            let changed = s.request_move(&[id(n)], place, 9).unwrap();
            let targets = s.move_targets(ids[n]).unwrap();
            assert_eq!(targets, if changed == 1 { vec![place] } else { vec![] });
            s.undo_move(&[id(n)]).unwrap();
            changed == 1
        };
        // Definitiv doar din Coș și Spam.
        assert_eq!([0, 1, 2, 3].map(|n| moved(n, Place::Delete)), [false, true, true, false]);
        assert_eq!([0, 1, 2, 3].map(|n| moved(n, Place::Inbox)), [false, true, true, true]);
        assert_eq!([0, 1, 2, 3].map(|n| moved(n, Place::Trash)), [true, false, true, true]);
        assert_eq!([0, 3].map(|n| moved(n, Place::Folder(ids[3]))), [true, false]);
        assert!(!moved(0, Place::Folder(other[1]))); // alt cont
        assert!(!moved(0, Place::Folder(999)));
        // Două dosare țintă nu se amestecă.
        s.insert_headers(ids[0], &[header(20, "Ana", "s")]).unwrap();
        s.request_move(&[1], Place::Folder(ids[3]), 0).unwrap();
        s.request_move(&[5], Place::Folder(ids[1]), 0).unwrap();
        assert_eq!(s.claim_moves(ids[0], Place::Folder(ids[3]), 1).unwrap(), [(1, Copying::No)]);
        assert_eq!(s.claim_moves(ids[0], Place::Folder(ids[1]), 1).unwrap(), [(20, Copying::No)]);
    }

    #[test]
    fn raised_depth_shows_everything() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[("Casa", Role::Other)]);
        let many = PAGE as u32 + 5;
        let headers: Vec<_> = (1..=many).map(|uid| header(uid, "Ana", "s")).collect();
        for folder in &ids {
            s.insert_headers(*folder, &headers).unwrap();
        }
        let count = |s: &Store, scope, sort| {
            s.messages(&Filter { scope, sort, ..Default::default() }).unwrap().len()
        };
        for sort in [Sort::Newest, Sort::Subject] {
            assert_eq!(count(&s, Scope::Folder(ids[1]), sort), PAGE);
        }
        s.deepen(ids[1], 2 * DEPTH).unwrap();
        assert_eq!(s.folder_state(ids[1]).unwrap().unwrap().depth, 2 * DEPTH);
        for sort in [Sort::Newest, Sort::Subject] {
            assert_eq!(count(&s, Scope::Folder(ids[1]), sort), many as usize);
            assert_eq!(count(&s, Scope::Role(Role::Other), sort), many as usize);
            assert_eq!(count(&s, Scope::default(), sort), PAGE); // celălalt dosar rămâne la fel
        }
        assert_eq!(count(&s, Scope::Everywhere, Sort::Newest), 2 * many as usize);
    }

    #[test]
    fn content_with_parts() {
        let (mut s, a, _) = sample();
        let id = 1;
        assert_eq!((s.content(id).unwrap(), s.needs_refresh(id).unwrap()), (None, false));
        s.set_body(id, "vechi").unwrap();
        assert!(s.needs_refresh(id).unwrap());
        let part = |index, cid: &str| Part {
            index,
            name: format!("f{index}"),
            mime: "image/png".into(),
            size: 7,
            inline: !cid.is_empty(),
            cid: cid.into(),
        };
        let content = Content {
            text: "Bună ziua".into(),
            html: Some("<b>Bună ziua</b>".into()),
            parts: vec![part(0, ""), part(1, "a"), part(2, "mare"), part(3, "b"), part(4, "c"), part(5, "d"), part(6, "e")],
            partial: true,
            unsubscribe: Some("https://x.ro/u".into()),
            invite: None,
        };
        // Datele se țin doar pentru imaginile din text, cel mult 1 MB fiecare și 3 MB în total.
        let big = vec![1; MAX_IMAGE];
        let images = [(0, vec![1]), (1, vec![2]), (2, vec![0; MAX_IMAGE + 1]), (3, big.clone()), (4, big.clone()), (5, big), (6, vec![3])];
        s.set_content(id, &content, &images).unwrap();
        assert_eq!(s.content(id).unwrap(), Some(content.clone()));
        assert!(!s.needs_refresh(id).unwrap());
        let kept: Vec<_> = s.inline_images(id).unwrap().into_iter().map(|(cid, _, data)| (cid, data.len())).collect();
        assert_eq!(kept, [("a".into(), 1), ("b".into(), MAX_IMAGE), ("c".into(), MAX_IMAGE), ("e".into(), 1)]);
        assert_eq!(s.messages(&Filter { text: "ziua".into(), ..Default::default() }).unwrap()[0].preview, "Bună ziua");
        // A doua salvare înlocuiește, iar un html uriaș se lasă deoparte.
        let huge = Content { html: Some("x".repeat(MAX_HTML + 1)), parts: vec![part(0, "")], ..content };
        s.set_content(id, &huge, &[]).unwrap();
        let back = s.content(id).unwrap().unwrap();
        assert_eq!((back.html, back.parts.len()), (None, 1));
        s.set_content(999, &huge, &[]).unwrap(); // mesajul a dispărut între timp
        s.remove_account(a).unwrap();
        let left: i64 = s.db.query_row("SELECT count(*) FROM parts", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn content_brought_ahead_is_kept_only_for_a_while() {
        let (mut s, a, _) = sample();
        let folder = s.folder(a, "INBOX").unwrap().id;
        let many: Vec<Header> = (100..110).map(|uid| Header { date: 1000 + i64::from(uid), ..header(uid, "x@y.ro", &format!("n{uid}")) }).collect();
        s.insert_headers(folder, &many).unwrap();
        let uids: Vec<u32> = (100..110).collect();
        let ids: Vec<i64> = s.by_uid(folder, &uids).unwrap().iter().map(|m| m.id).collect();
        let id = |uid: u32| s.by_uid(folder, &[uid]).unwrap()[0].id;
        let [opened, starred, start, whole] = [id(100), id(101), id(102), id(103)];
        assert_eq!(s.contents_missing(&ids).unwrap().len(), 10);
        let part = Part { inline: true, cid: "a".into(), mime: "image/png".into(), ..Default::default() };
        let content = Content { text: "căutabil".into(), html: Some("<b>x</b>".into()), parts: vec![part], ..Default::default() };
        for id in [opened, starred, whole] {
            s.set_ahead(id, &content, &[(0, vec![1])]).unwrap();
        }
        s.set_start(start, &content, &[(0, vec![1])]).unwrap();
        assert_eq!([start, whole, id_of(&s, folder, 104)].map(|id| s.held(id).unwrap()), [Held::Start, Held::Whole, Held::Nothing]);
        // Începutul se vede pe loc, dar se cere din nou la deschidere; cel întreg nu.
        assert_eq!([start, whole].map(|id| s.needs_refresh(id).unwrap()), [true, false]);
        assert!(s.content(start).unwrap().unwrap().partial);
        // Niciunul nu se mai aduce încă o dată din timp.
        assert_eq!(s.contents_missing(&ids).unwrap().len(), 6);
        s.mark_opened(opened).unwrap();
        s.want(&[starred], Mark::Flagged, true).unwrap();

        assert_eq!(s.forget_ahead(0, (0, 1000), 50).unwrap(), 0);
        assert_eq!(s.forget_ahead(0, (0, 1), 50).unwrap(), 1); // rămâne cel mai nou
        assert_eq!([start, whole].map(|id| s.held(id).unwrap()), [Held::Nothing, Held::Whole]);
        assert_eq!(s.forget_ahead(i64::MAX, (1, 1000), 50).unwrap(), 0);
        assert_eq!(s.forget_ahead(i64::MAX, (0, 1000), 50).unwrap(), 1);
        assert_eq!([opened, starred, whole].map(|id| s.held(id).unwrap()), [Held::Whole, Held::Whole, Held::Nothing]);
        let gone = s.message(whole).unwrap().unwrap();
        assert_eq!((gone.preview.as_str(), s.content(whole).unwrap(), s.inline_images(whole).unwrap().len()), ("căutabil", None, 0));
        assert_eq!(subjects(&s, Filter { text: "cautabil".into(), ..Default::default() }).len(), 2);
        assert_sound(&s.db);
    }

    fn id_of(s: &Store, folder: i64, uid: u32) -> i64 {
        s.by_uid(folder, &[uid]).unwrap()[0].id
    }

    #[test]
    fn newest_and_unread_mail_is_wanted_first() {
        let (mut s, a, _) = sample();
        let folder = s.folder(a, "INBOX").unwrap().id;
        let many: Vec<Header> = (1000..1100)
            .map(|uid| {
                let flags = Flags { seen: uid != 1010 && uid != 1020, ..Default::default() };
                Header { date: 10_000 + i64::from(uid), flags, ..header(uid, "x@y.ro", "n") }
            })
            .collect();
        s.insert_headers(folder, &many).unwrap();
        let uids = |s: &Store, unread, since| -> Vec<u32> {
            let ids = s.without_content(folder, 3, unread, since).unwrap();
            s.contents_missing(&ids).unwrap().iter().map(|w| w.uid).collect()
        };
        assert_eq!(uids(&s, 2, 0), [1099, 1098, 1097, 1020, 1010]);
        assert_eq!(uids(&s, 2, 11_015), [1099, 1098, 1097, 1020]);
        let id = id_of(&s, folder, 1099);
        s.set_ahead(id, &Content::default(), &[]).unwrap();
        // Nu coboară mai jos doar fiindcă primele au venit deja.
        assert_eq!(uids(&s, 1, 0), [1098, 1097, 1020]);
    }

    #[test]
    fn snoozed_mail_hides_everywhere_and_comes_back_on_top() {
        let mut s = Store::in_memory();
        let list = [("All", Role::Archive), ("Label", Role::Other), ("Trash", Role::Trash)];
        let (_, ids) = with_folders(&mut s, "a@example.com", &list);
        let (_, other) = with_folders(&mut s, "b@example.com", &[]);
        let [inbox, all, label, trash] = ids[..] else { unreachable!() };
        for folder in [inbox, all] {
            s.insert_headers(folder, &[with_id(1, "unu", "m1"), with_id(2, "doi", "m2"), with_id(3, "trei", "m3")]).unwrap();
        }
        // Același Message-ID, dar alt mesaj; fără Message-ID; alt cont.
        s.insert_headers(label, &[with_id(4, "alt unu", "m1"), with_id(5, "fără", "")]).unwrap();
        s.db.execute("UPDATE messages SET message_id = NULL WHERE subject = 'fără'", []).unwrap();
        s.insert_headers(trash, &[with_id(6, "șters", "m6")]).unwrap();
        s.insert_headers(other[0], &[with_id(1, "unu", "m1")]).unwrap();
        for folder in &ids {
            s.finish_sync(*folder, 3, false, 1).unwrap();
        }
        let id = |s: &Store, folder, subject: &str| {
            s.messages(&scope(Scope::Folder(folder))).unwrap().iter().find(|m| m.header.subject == subject).unwrap().id
        };
        let (one, two, gone) = (id(&s, inbox, "unu"), id(&s, inbox, "doi"), id(&s, trash, "șters"));
        let unread = |s: &Store| s.folders().unwrap().iter().find(|f| f.id == inbox).map(|f| (f.unread, f.total)).unwrap();
        assert_eq!(unread(&s), (3, 3));

        assert_eq!(s.next_awake().unwrap(), None);
        assert_eq!(s.snooze(&[one, gone, 999], 5000).unwrap(), [(one, None)]); // nu și din Coș
        s.snooze(&[two], 4000).unwrap();
        for (place, left) in [
            (Scope::Folder(inbox), vec!["trei"]),
            (Scope::Role(Role::Archive), vec!["trei"]),
            (Scope::Folder(label), vec!["fără", "alt unu"]),
            (Scope::Everywhere, vec!["fără", "alt unu", "trei", "unu"]), // „unu” din celălalt cont
            (Scope::Snoozed, vec!["doi", "unu"]), // cele care se întorc curând primele
        ] {
            assert_eq!(subjects(&s, scope(place)), left, "{place:?}");
        }
        let search = Filter { text: "doi".into(), ..scope(Scope::Everywhere) };
        assert!(subjects(&s, search.clone()).is_empty());
        assert_eq!(subjects(&s, Filter { text: "doi".into(), ..scope(Scope::Snoozed) }), ["doi"]);
        assert_eq!((s.snoozed_count().unwrap(), unread(&s), s.next_awake().unwrap()), (2, (1, 1), Some(4000)));

        // Se întoarce o singură dată, sus, cu ora trimiterii neschimbată.
        assert!(s.wake(3999).unwrap().is_empty());
        let awake = s.wake(4500).unwrap();
        assert_eq!((awake.len(), awake[0].id, awake[0].when(), awake[0].header.date), (1, two, 4000, 1002));
        assert!(s.wake(4500).unwrap().is_empty());
        assert_eq!(subjects(&s, Filter::default()), ["doi", "trei", "unu"]);
        assert_eq!(subjects(&s, Filter { sort: Sort::Oldest, ..Default::default() }), ["unu", "trei", "doi"]);
        assert_eq!(subjects(&s, Filter { since: Some(3000), ..Default::default() }), ["doi"]);
        assert_eq!(subjects(&s, search), ["doi"]);
        assert!(s.messages(&Filter::default()).unwrap()[0].snoozed.is_some());

        // Anulat: cum era înainte, inclusiv întors dintr-o amânare mai veche.
        let before = s.snooze(&[two, one], 9000).unwrap();
        assert_eq!(before, [(two, Some(4000)), (one, Some(5000))]);
        s.undo_snooze(&before, 4600).unwrap();
        assert_eq!(subjects(&s, scope(Scope::Snoozed)), ["unu"]);
        assert_eq!(subjects(&s, Filter::default())[0], "doi");
        assert_eq!(s.unsnooze(&[one, two, gone]).unwrap(), 2);
        assert_eq!(subjects(&s, Filter::default()), ["trei", "doi", "unu", "unu"]);

        // Un mesaj care pleacă nu se mai întoarce, iar unul anulat la timp rămâne amânat.
        s.snooze(&[one], 5000).unwrap();
        s.request_move(&[one], Place::Trash, 99).unwrap();
        assert_eq!((s.next_awake().unwrap(), s.wake(9999).unwrap().len(), s.snoozed_count().unwrap()), (None, 0, 0));
        s.undo_move(&[one]).unwrap();
        assert_eq!(s.next_awake().unwrap(), Some(5000));
        s.confirm_move(inbox, &[1]).unwrap();
        assert_eq!((s.next_awake().unwrap(), s.snoozed_count().unwrap()), (None, 0));
        assert_eq!(subjects(&s, scope(Scope::Folder(all))), ["trei", "doi", "unu"]); // copia se vede iar
        assert_sound(&s.db);
    }

    /// Unii expeditori pun același Message-ID și același subiect la toate mesajele.
    #[test]
    fn a_snooze_hides_only_that_message_of_its_folder() {
        let mut s = Store::in_memory();
        let (_, ids) = with_folders(&mut s, "a@example.com", &[("All", Role::Archive)]);
        let [inbox, all] = ids[..] else { unreachable!() };
        let uids = |s: &Store, place| {
            let mut uids: Vec<u32> = s.messages(&scope(place)).unwrap().iter().map(|m| m.header.uid).collect();
            uids.sort_unstable();
            uids
        };
        let same = |uid| Header { from_addr: "banca@example.com".into(), ..with_id(uid, "extras", "același") };
        s.insert_headers(inbox, &[same(1), same(2)]).unwrap();
        s.insert_headers(all, &[same(11)]).unwrap();
        let first = s.messages(&scope(Scope::Folder(inbox))).unwrap().iter().find(|m| m.header.uid == 1).unwrap().id;
        s.snooze(&[first], 5000).unwrap();
        s.insert_headers(inbox, &[same(3)]).unwrap(); // sosit după amânare
        assert_eq!(uids(&s, Scope::Folder(inbox)), [2, 3]);
        assert_eq!(uids(&s, Scope::Everywhere), [2, 3]);
        assert_eq!(uids(&s, Scope::Snoozed), [1]);
        assert!(uids(&s, Scope::Folder(all)).is_empty()); // copia celui amânat
        assert_eq!(s.wake(5000).unwrap().len(), 1);
        assert_eq!(uids(&s, Scope::Folder(inbox)), [1, 2, 3]);
        assert_eq!(uids(&s, Scope::Folder(all)), [11]);
    }

    #[test]
    fn conversations_are_whole_and_bounded() {
        let mut s = Store::in_memory();
        let list = [("Sent", Role::Sent), ("All", Role::Archive), ("Spam", Role::Junk), ("Trash", Role::Trash)];
        let (_, ids) = with_folders(&mut s, "a@example.com", &list);
        let (_, other) = with_folders(&mut s, "b@example.com", &[]);
        let [inbox, sent, all, spam, trash] = ids[..] else { unreachable!() };
        let mail = |uid, id: &str, refs: &str| {
            let mut h = with_id(uid, &format!("s{uid}"), id);
            h.thread.references = refs.into();
            h
        };
        // 1 ← 2 (trimis) ← 3, care nu îl pomenește decât pe 2; 4 pomenește ceva ce nu avem, ca și 5.
        s.insert_headers(inbox, &[mail(1, "a", ""), mail(3, "c", "b"), mail(9, "z", ""), mail(4, "d", "lipsa a")]).unwrap();
        s.insert_headers(sent, &[mail(2, "b", "a"), mail(5, "e", "lipsa")]).unwrap();
        s.insert_headers(all, &[mail(1, "a", ""), mail(2, "b", "a"), mail(3, "c", "b"), mail(6, "f", "c")]).unwrap();
        s.insert_headers(spam, &[mail(7, "g", "a")]).unwrap();
        s.insert_headers(trash, &[mail(8, "h", "a")]).unwrap();
        s.insert_headers(other[0], &[mail(10, "i", "a")]).unwrap();
        let of = |s: &Store, folder, uid| {
            let id = s.db.query_row("SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2", [folder, uid], |r| r.get(0));
            s.conversation(id.unwrap()).unwrap().iter().map(|m| (m.header.uid, m.role)).collect::<Vec<_>>()
        };
        use Role::*;
        let whole = [(1, Inbox), (2, Sent), (3, Inbox), (4, Inbox), (5, Sent), (6, Archive)];
        for (folder, uid) in [(inbox, 1), (sent, 2), (inbox, 3), (inbox, 4), (sent, 5), (all, 6)] {
            assert_eq!(of(&s, folder, uid), whole, "{uid}");
        }
        // Mesajul cerut e mereu el însuși, nu o copie, chiar și din Coș.
        assert_eq!(of(&s, all, 3)[2], (3, Archive));
        assert!(of(&s, trash, 8).contains(&(8, Trash)) && of(&s, trash, 8).len() == 7);
        assert_eq!(of(&s, inbox, 9), [(9, Inbox)]);
        assert!(s.conversation(999).unwrap().is_empty());
        let first = s.messages(&scope(Scope::Folder(inbox))).unwrap().last().unwrap().id;
        s.request_move(&[first], Place::Trash, 99).unwrap();
        assert_eq!(of(&s, sent, 2)[0], (1, Archive));

        // Un expeditor cu un singur Message-ID la toate mesajele nu le leagă între ele.
        s.insert_headers(inbox, &[mail(20, "const", ""), mail(21, "const", ""), mail(22, "const", "")]).unwrap();
        assert_eq!(of(&s, inbox, 20), [(20, Inbox)]);

        // Oricât de multe ar fi, răspunsul vine repede.
        let refs = (0..300).map(|n| format!("w{n}")).collect::<Vec<_>>().join(" ");
        let many: Vec<Header> = (1000..4000).map(|uid| mail(uid, &format!("w{uid}"), &format!("{refs} w{}", uid - 1))).collect();
        s.insert_headers(inbox, &many).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(of(&s, inbox, 2500).len(), CONVERSATION);
        assert!(started.elapsed() < Duration::from_millis(1500), "{:?}", started.elapsed());
        let links: i64 = s.db.query_row("SELECT max(n) FROM (SELECT count(*) AS n FROM links GROUP BY message)", [], |r| r.get(0)).unwrap();
        assert_eq!(links as usize, MAX_LINKS);
        // Datele firului citite mai târziu înlocuiesc legăturile, iar ștergerea le ia cu ea.
        s.set_ids(inbox, &[(9, Thread { message_id: "z".into(), references: "a".into(), ..Default::default() })]).unwrap();
        assert!(of(&s, inbox, 9).len() > 5);
        let accounts: Vec<i64> = s.accounts().unwrap().iter().map(|a| a.id).collect();
        accounts.iter().for_each(|id| s.remove_account(*id).unwrap());
        let left: i64 = s.db.query_row("SELECT count(*) FROM links", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn whole_folder_actions() {
        let mut s = Store::in_memory();
        let list = [("Spam", Role::Junk), ("Trash", Role::Trash), ("Casa", Role::Other)];
        let (a, ids) = with_folders(&mut s, "a@example.com", &list);
        let (b, other) = with_folders(&mut s, "b@example.com", &[]);
        let mut seen = header(3, "Ana", "citit");
        seen.flags.seen = true;
        for folder in ids.iter().chain(&other) {
            s.insert_headers(*folder, &[header(1, "Ana", "1"), header(2, "Ana", "2"), seen.clone()]).unwrap();
        }
        let id = |s: &Store, folder: i64, uid: u32| s.messages(&scope(Scope::Folder(folder))).unwrap().iter().find(|m| m.header.uid == uid).unwrap().id;
        let hidden = id(&s, ids[0], 2);
        s.snooze(&[hidden], 9000).unwrap();
        // Doar ce se vede în lista aleasă; anularea le readuce.
        let read = s.mark_all_read(Scope::Folder(ids[0]), &[]).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!((s.wanted(ids[0], Mark::Seen, true).unwrap(), s.wanted(ids[3], Mark::Seen, true).unwrap()), (vec![1], vec![]));
        s.want(&read, Mark::Seen, false).unwrap();
        assert_eq!(s.mark_all_read(Scope::Role(Role::Inbox), &[b]).unwrap().len(), 2);
        assert_eq!(s.mark_all_read(Scope::Role(Role::Inbox), &[]).unwrap().len(), 1);
        assert_eq!(s.mark_all_read(Scope::Everywhere, &[a]).unwrap().len(), 2); // „Casa”, nu și Spam
        assert_eq!(s.mark_all_read(Scope::Snoozed, &[]).unwrap(), [hidden]);

        // „Golește” există doar în Coș și Spam și șterge exact ce s-a numărat.
        for folder in [ids[0], ids[3], 999] {
            assert!(s.emptiable(folder).unwrap().is_empty());
        }
        let counted = s.emptiable(ids[1]).unwrap();
        assert_eq!(counted.len(), 3);
        s.insert_headers(ids[1], &[header(4, "Ana", "tocmai sosit")]).unwrap();
        let stranger = id(&s, ids[3], 1);
        assert_eq!(s.empty(ids[1], &[counted.as_slice(), &[stranger]].concat(), 50).unwrap(), 3);
        assert_eq!(subjects(&s, scope(Scope::Folder(ids[1]))), ["tocmai sosit"]);
        assert_eq!(s.move_targets(ids[1]).unwrap(), [Place::Delete]);
        assert_eq!(s.empty(ids[3], &[stranger], 50).unwrap(), 0);
        assert!(s.move_targets(ids[3]).unwrap().is_empty());
    }

    #[test]
    fn missing_lines_are_found_and_given_up() {
        let (mut s, a, _) = sample();
        let folder = s.folder(a, "INBOX").unwrap().id;
        let many: Vec<Header> = (100..300).map(|uid| header(uid, "Ana", "x")).collect();
        s.insert_headers(folder, &many).unwrap();
        let newest = s.without_glimpse(folder, u32::MAX).unwrap();
        assert_eq!(newest.len(), GLIMPSES);
        assert_eq!(s.message(newest[0]).unwrap().unwrap().header.uid, 299);
        assert_eq!(s.without_glimpse(folder, 199).unwrap().len(), 100); // toate cele sosite acum
        // Gol: s-a căutat și nu e nimic. Încercat de două ori: nu se mai cere. Deschis: are deja.
        s.set_glimpses(folder, &[(299, "Bună".into()), (298, String::new())]).unwrap();
        s.count_glimpse(&newest[2..3], 1).unwrap();
        assert_eq!(s.glimpses_missing(&newest[..4]).unwrap().iter().map(|m| (m.2, m.3)).collect::<Vec<_>>(), [(297, true), (296, false)]);
        s.count_glimpse(&newest[2..3], 1).unwrap();
        s.set_content(newest[3], &Content { text: "Vezi https://x.ro/a acum".into(), ..Default::default() }, &[]).unwrap();
        assert!(s.glimpses_missing(&newest[..4]).unwrap().is_empty());
        s.set_glimpses(folder, &[(296, "altceva".into())]).unwrap(); // conținutul are întâietate
        let line = |n: usize| s.message(newest[n]).unwrap().unwrap().preview;
        assert_eq!([line(0), line(1), line(3)], ["Bună", "", "Vezi acum"]);
        assert_eq!(s.content(newest[0]).unwrap(), None); // rândul nu e conținut
        s.set_content(newest[0], &Content::default(), &[]).unwrap();
        assert_eq!(s.message(newest[0]).unwrap().unwrap().preview, "Bună");
    }

    #[test]
    fn signatures_are_kept_per_account() {
        let (s, a, b) = sample();
        s.set_signature(a, "Ana Pop\r\nContabil\n\n").unwrap();
        let signature = |id| s.account(id).unwrap().unwrap().signature;
        assert_eq!((signature(a).as_str(), signature(b).as_str()), ("Ana Pop\nContabil", ""));
        s.set_signature(b, &"ș".repeat(MAX_SIGNATURE)).unwrap();
        assert!(signature(b).len() <= MAX_SIGNATURE);
    }

    /// Listele nu au voie să citească toate mesajele ca să le ordoneze.
    #[test]
    fn lists_use_their_index() {
        let (s, ..) = sample();
        let plan = |sql: &str| -> String {
            let mut stmt = s.db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(3)).unwrap().collect::<Result<Vec<_>>>().unwrap();
            rows.join("; ")
        };
        let list = plan(&format!("{MESSAGE_SELECT} WHERE m.target IS NULL {NOT_ASLEEP} AND f.role = 'inbox' ORDER BY {WHEN} DESC, m.id DESC LIMIT 9"));
        assert!(list.contains("messages_date"), "{list}");
        assert!(!list.contains("TEMP B-TREE FOR ORDER BY"), "{list}");
        assert!(!list.contains("SCAN o"), "{list}");
        let counts = plan("SELECT folder_id, count(*), sum(NOT coalesce(want_seen, seen)) FROM messages WHERE target IS NULL AND NOT asleep
                             AND id NOT IN (SELECT message FROM strays) GROUP BY folder_id");
        assert!(counts.contains("COVERING INDEX messages_counts"), "{counts}");
        let next = plan("SELECT min(snoozed_until) FROM messages WHERE asleep AND target IS NULL");
        assert!(next.contains("messages_asleep"), "{next}");
    }

    #[test]
    fn sender_suggestions() {
        let (s, ..) = sample();
        assert_eq!(s.senders("", 2).unwrap().len(), 2);
        let found = s.senders("ser", 5).unwrap();
        assert_eq!(found, [("Ioana Șerban".to_owned(), "1@example.com".to_owned())]);
        assert!(s.senders("factura", 5).unwrap().is_empty()); // doar expeditorul contează
    }

    #[test]
    fn search_ignores_diacritics_and_survives_operators() {
        let (s, ..) = sample();
        let find = |t: &str| subjects(&s, Filter { text: t.into(), ..Default::default() });
        assert_eq!(find("serban"), ["Țiglele pentru acoperiș"]);
        assert_eq!(find("tigl acop"), ["Țiglele pentru acoperiș"]);
        assert_eq!(find("3@example.com"), ["Factura"]);
        assert!(find("\" OR * NEAR(").is_empty());
        assert_eq!(find("  ").len(), 3);
    }

    #[test]
    fn chinese_and_japanese_are_found_inside_a_line() {
        let (mut s, account, _) = sample();
        let folder = s.folder(account, "INBOX").unwrap().id;
        s.insert_headers(folder, &[header(90, "田中さくら", "明日の会議室について"), header(91, "김민수", "내일 회의 자료")]).unwrap();
        let find = |t: &str| subjects(&s, Filter { text: t.into(), ..Default::default() });
        for text in ["会議室", "明日", "さくら 会議", "会議 90@Example"] {
            assert_eq!(find(text), ["明日の会議室について"], "{text}");
            assert_eq!(subjects(&s, Filter { text: text.into(), scope: Scope::Everywhere, ..Default::default() }).len(), 1, "{text}");
        }
        assert!(find("会議 Factura").is_empty() && find("会社").is_empty());
        assert_eq!(find("회의"), ["내일 회의 자료"]);
        assert_eq!(s.senders("さくら", 5).unwrap(), [("田中さくら".to_owned(), "90@example.com".to_owned())]);
        assert!(s.senders("会議", 5).unwrap().is_empty()); // doar expeditorul contează
        assert!(find(&"会 ".repeat(5000)).len() <= 1);
        let id = s.messages(&Filter { text: "明日".into(), ..Default::default() }).unwrap()[0].id;
        s.set_body(id, "資料は後で送ります").unwrap();
        assert_eq!(find("後で").len(), 1);
    }

    #[test]
    fn body_is_searchable_and_gives_preview() {
        let (s, ..) = sample();
        let id = s.messages(&Filter::default()).unwrap()[0].id;
        assert_eq!(s.body(id).unwrap(), None);
        s.set_body(id, "Bună,\n\n  îți trimit   nota").unwrap();
        let f = Filter { text: "nota".into(), ..Default::default() };
        assert_eq!(s.messages(&f).unwrap()[0].preview, "Bună, îți trimit nota");
    }

    #[test]
    fn removing_account_removes_everything() {
        let (s, a, b) = sample();
        assert_eq!(s.accounts().unwrap()[1].color, COLOR_ORDER[1]);
        s.remove_account(a).unwrap();
        assert_eq!(subjects(&s, Filter::default()), ["Factura"]);
        let f = Filter { text: "serban".into(), ..Default::default() };
        assert!(subjects(&s, f).is_empty());
        assert_eq!(s.unread().unwrap(), HashMap::from([(b, 1)]));
        // Culoarea eliberată se refolosește.
        let c = s.add_account(&account("c@example.com")).unwrap();
        assert_eq!(s.account(c).unwrap().unwrap().color, 0);
    }

    #[test]
    fn a_choice_and_an_unsubscription_are_not_misread() {
        let (mut s, a, b) = sample();
        // Mesajele lui nu mai sunt aici, dar alegerea rămâne cât mai e un cont.
        s.choose_kind("stiri@ziar.ro", Some(Kind::Newsletter)).unwrap();
        let inbox = s.folder(a, "INBOX").unwrap().id;
        s.insert_headers(inbox, &[letter(30, "newsletter@magazin.ro", "Noutăți", Signals::UNSUBSCRIBE)]).unwrap();
        let to = vec![Person { name: String::new(), email: "newsletter@magazin.ro".into() }];
        let id = s.save_draft(&Draft { account_id: a, to, ..Default::default() }, 1).unwrap();
        s.finish_send(id).unwrap(); // „unsubscribe”
        assert_eq!(kind_of(&s, 30), Kind::Newsletter);
        s.remove_account(b).unwrap();
        assert_eq!(s.chosen_kind("stiri@ziar.ro").unwrap(), Some(Kind::Newsletter));
        s.remove_account(a).unwrap();
        assert_eq!(s.chosen_kind("stiri@ziar.ro").unwrap(), None);
    }

    // --- programele de AI ---

    /// O bază pe disc, golită la început și ștearsă la sfârșit.
    struct OnDisk(PathBuf);

    impl OnDisk {
        fn new(name: &str) -> (Self, Store) {
            let dir = std::env::temp_dir().join(format!("rimimail-ai-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let store = Store::open(&dir.join("a.db")).unwrap();
            (Self(dir), store)
        }

        fn path(&self) -> PathBuf {
            self.0.join("a.db")
        }

        fn ai(&self, emails: &[&str]) -> std::result::Result<Store, Closed> {
            let emails: Vec<String> = emails.iter().map(|e| (*e).to_owned()).collect();
            Store::open_for_ai(&self.path(), |a| crate::ai::allows(&emails, a))
        }
    }

    impl Drop for OnDisk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Subiectele care ies pe oricare dintre drumurile spre mesaje, după ce s-a văzut că toate spun la fel.
    fn seen_by_ai(whole: &Store, ai: &Store) -> Vec<String> {
        let numbers = |sql: &str| -> Vec<i64> { whole.db.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_>>().unwrap() };
        let mut open = Vec::new();
        for id in numbers("SELECT id FROM messages") {
            let message = ai.message(id).unwrap();
            assert_eq!(ai.content(id).unwrap().is_some(), message.is_some(), "{id}");
            assert_eq!(ai.body(id).unwrap().is_some(), message.is_some(), "{id}");
            assert_eq!(ai.inline_images(id).unwrap().len(), usize::from(message.is_some()), "{id}");
            assert_eq!(ai.locate(id).unwrap().is_some(), message.is_some(), "{id}");
            assert_eq!(ai.conversation(id).unwrap().is_empty(), message.is_none(), "{id}");
            open.extend(message.map(|m| (m.id, m.header.subject)));
        }
        let known = |found: Vec<Message>| found.iter().for_each(|m| assert!(open.iter().any(|(id, _)| *id == m.id), "{}", m.header.subject));
        for (id, _) in &open {
            known(ai.conversation(*id).unwrap());
        }
        let scopes = Role::ALL.map(Scope::Role).into_iter().chain([Scope::Everywhere, Scope::Snoozed]);
        for place in scopes.chain(numbers("SELECT id FROM folders").into_iter().map(Scope::Folder)) {
            // Prin index, apoi literă cu literă.
            for text in ["", "secret", "密"] {
                for unread in [false, true] {
                    let filter = Filter { text: text.into(), unread, ..scope(place) };
                    let found = ai.messages(&filter).unwrap();
                    // Drumul scurt, pentru câteva mesaje, dă aceeași listă.
                    assert_eq!(ai.messages(&Filter { only: 999, ..filter }).unwrap(), found, "{place:?} „{text}”");
                    known(found);
                }
            }
        }
        known(ai.newest_unread(99).unwrap());
        let mut subjects: Vec<String> = open.into_iter().map(|(_, subject)| subject).collect();
        subjects.sort();
        subjects
    }

    /// Fiecare mesaj are conținut și o imagine, ca să se vadă dacă ies.
    fn fill(s: &mut Store) {
        let ids: Vec<i64> = s.db.prepare("SELECT id FROM messages").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<Result<_>>().unwrap();
        let part = Part { name: "a.png".into(), mime: "image/png".into(), size: 1, inline: true, cid: "a@x".into(), ..Default::default() };
        let content = Content { text: "text secret 秘密".into(), parts: vec![part], invite: Some("BEGIN".into()), ..Default::default() };
        ids.iter().for_each(|id| s.set_content(*id, &content, &[(0, vec![1])]).unwrap());
    }

    #[test]
    fn ai_sees_only_the_chosen_accounts_and_open_folders() {
        let (disk, mut s) = OnDisk::new("vazut");
        let list = [
            ("Sent", Role::Sent), ("All", Role::Archive), ("Drafts", Role::Drafts), ("INBOX.Spam", Role::Junk), ("Trash", Role::Trash),
            ("Casa", Role::Other), ("Trash/Vechi", Role::Other), ("Inbox.Spam.Mai", Role::Other), ("Drafts.2020", Role::Other),
            ("Trash2", Role::Other), ("trash/mic", Role::Other),
        ];
        let (a, ids) = with_folders(&mut s, "ana@example.com", &list);
        let (b, other) = with_folders(&mut s, "dan@example.com", &list);
        for (folder, account) in ids.iter().map(|id| (id, "a")).chain(other.iter().map(|id| (id, "b"))) {
            let place = s.folder_state(*folder).unwrap().unwrap().name;
            // Aceeași conversație peste tot, ca să se vadă dacă scapă prin ea.
            let mut mail = with_id(1, &format!("{account} {place}"), &format!("{account}{folder}"));
            mail.thread.references = "fir".into();
            s.insert_headers(*folder, &[mail]).unwrap();
        }
        s.insert_headers(ids[0], &[with_id(2, "a pleacă", "p"), with_id(3, "a amânat", "s")]).unwrap();
        fill(&mut s);
        s.request_move(&[id_of(&s, ids[0], 2)], Place::Folder(ids[6]), 99).unwrap();
        s.snooze(&[id_of(&s, ids[0], 3)], 1 << 40).unwrap();
        s.save_draft(&Draft { account_id: a, subject: "ciornă".into(), ..Default::default() }, 1).unwrap();
        s.finish_sync(ids[0], 3, false, 77).unwrap();
        s.finish_sync(other[0], 1, false, 88).unwrap();

        let open = ["a All", "a Casa", "a INBOX", "a Sent", "a Trash2", "a amânat", "a trash/mic"];
        let ai = disk.ai(&["ANA@example.com"]).unwrap();
        assert_eq!(seen_by_ai(&s, &ai), open);
        assert_eq!(ai.accounts().unwrap().iter().map(|a| a.id).collect::<Vec<_>>(), [a]);
        assert_eq!(ai.folders().unwrap().iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["INBOX", "Sent", "All", "Casa", "trash/mic", "Trash2"]);
        assert_eq!(ai.synced().unwrap(), [(a, 77)]);
        assert!(!s.drafts().unwrap().is_empty() && ai.drafts().unwrap().is_empty());
        assert_eq!(ai.conversation(id_of(&s, ids[0], 1)).unwrap().len(), 6);
        // Ce se schimbă în program se vede la cererea următoare, iar alegerea contului la fel.
        let both = disk.ai(&["ana@example.com", "dan@example.com", "altul@example.com"]).unwrap();
        assert_eq!(seen_by_ai(&s, &both).len(), open.len() + 6);
        assert_eq!(both.synced().unwrap(), [(a, 77), (b, 88)]);
        s.remove_account(b).unwrap();
        assert_eq!(seen_by_ai(&s, &disk.ai(&["ana@example.com", "dan@example.com"]).unwrap()), open);
        assert_eq!(disk.ai(&["dan@example.com"]).err(), Some(Closed::Off));
    }

    #[test]
    fn ai_gets_nothing_until_an_account_is_chosen() {
        let (disk, s) = OnDisk::new("ales");
        assert_eq!(disk.ai(&["ana@example.com"]).err(), Some(Closed::Off));
        s.add_account(&account("ana@example.com")).unwrap();
        for emails in [&[][..], &[""], &["ana@example.co"], &["dan@example.com"]] {
            assert_eq!(disk.ai(emails).err(), Some(Closed::Off), "{emails:?}");
        }
        assert!(disk.ai(&["ana@example.com"]).is_ok());
        // Un cont adăugat mai târziu nu intră singur.
        s.add_account(&account("nou@example.com")).unwrap();
        assert_eq!(disk.ai(&["ana@example.com"]).unwrap().accounts().unwrap().len(), 1);

        s.db.pragma_update(None, "user_version", MIGRATIONS.len() as i64 + 1).unwrap();
        assert_eq!(disk.ai(&["ana@example.com"]).err(), Some(Closed::New));
        s.db.pragma_update(None, "user_version", MIGRATIONS.len() as i64 - 1).unwrap();
        assert_eq!(disk.ai(&["ana@example.com"]).err(), Some(Closed::Old));
        let missing = disk.0.join("b.db");
        assert_eq!(Store::open_for_ai(&missing, |_| true).err(), Some(Closed::Missing));
        assert!(!missing.exists());
        std::fs::write(&missing, "nu e o bază de date, oricât de lung ar fi textul").unwrap();
        assert_eq!(Store::open_for_ai(&missing, |_| true).err(), Some(Closed::Failed));
    }

    #[test]
    fn ai_cannot_write() {
        let (disk, mut s) = OnDisk::new("scris");
        let (a, ids) = with_folders(&mut s, "ana@example.com", &[("Casa", Role::Other)]);
        s.insert_headers(ids[0], &[with_id(1, "unu", "m1")]).unwrap();
        fill(&mut s);
        let id = id_of(&s, ids[0], 1);
        let before = dump(&s.db, MIGRATIONS.len());
        let mut ai = disk.ai(&["ana@example.com"]).unwrap();
        assert!(ai.set_content(id, &Content::default(), &[]).is_err());
        assert!(ai.want(&[id], Mark::Seen, true).is_err());
        assert!(ai.request_move(&[id], Place::Trash, 9).is_err());
        assert!(ai.save_draft(&Draft { account_id: a, ..Default::default() }, 1).is_err());
        assert!(ai.remove_account(a).is_err());
        for sql in ["DELETE FROM main.messages", "UPDATE main.accounts SET name = ''", "PRAGMA user_version = 1", "DROP TABLE main.rules", "DROP VIEW temp.messages"] {
            assert!(ai.db.execute_batch(sql).is_err(), "{sql}");
        }
        assert!(ai.is_narrow().unwrap());
        assert_eq!(dump(&s.db, MIGRATIONS.len()), before);
        assert_eq!(s.db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap(), MIGRATIONS.len() as i64);
    }

    /// La Gmail același mesaj e și în „Toate mesajele”, și sub fiecare etichetă.
    #[test]
    fn ai_does_not_reach_hidden_mail_through_its_copies() {
        let list = [("All", Role::Archive), ("Etichetă", Role::Other), ("Drafts", Role::Drafts), ("Spam", Role::Junk), ("Trash", Role::Trash), ("Trash/Vechi", Role::Other)];
        let (disk, mut s) = OnDisk::new("copii");
        let (_, ids) = with_folders(&mut s, "ana@example.com", &list);
        let (_, other) = with_folders(&mut s, "dan@example.com", &list);
        let [inbox, all, label, drafts, junk, trash, below] = ids[..] else { unreachable!() };
        let mail = |uid: u32| {
            let mut mail = with_id(uid, &format!("m{uid}"), &format!("id{uid}"));
            mail.thread.references = "fir".into();
            mail
        };
        // Fiecare mesaj are copii în „Toate mesajele” și sub etichetă; în al treilea loc stă ce îl ascunde.
        let hides = [(1, inbox), (2, drafts), (3, junk), (4, trash), (5, below), (6, inbox), (7, inbox), (8, inbox), (9, inbox)];
        for (uid, third) in hides {
            for folder in [all, label, third] {
                s.insert_headers(folder, &[mail(uid)]).unwrap();
            }
        }
        // Al altui cont, un mesaj străin cu același Message-ID și unul fără.
        s.insert_headers(other[5], &[mail(1)]).unwrap();
        s.insert_headers(trash, &[with_id(20, "străin", "id1"), with_id(21, "fără id", "")]).unwrap();
        s.insert_headers(all, &[with_id(21, "fără id", "")]).unwrap();
        fill(&mut s);
        let leaving = id_of(&s, inbox, 6);
        s.request_move(&[leaving], Place::Trash, 99).unwrap();
        s.request_move(&[id_of(&s, inbox, 7)], Place::Junk, 99).unwrap();
        s.request_move(&[id_of(&s, inbox, 8)], Place::Folder(below), 99).unwrap();
        s.request_move(&[id_of(&s, inbox, 9)], Place::Archive, 99).unwrap();
        let ai = disk.ai(&["ana@example.com"]).unwrap();
        assert_eq!(seen_by_ai(&s, &ai), ["fără id", "m1", "m1", "m1", "m9", "m9"]);
        assert_eq!(ai.conversation(id_of(&s, all, 1)).unwrap().iter().map(|m| m.header.subject.as_str()).collect::<Vec<_>>(), ["m1", "m9"]);
        // Mutarea anulată aduce mesajul înapoi, cu tot cu copii, la cererea următoare.
        s.undo_move(&[leaving]).unwrap();
        let ai = disk.ai(&["ana@example.com"]).unwrap();
        assert_eq!(seen_by_ai(&s, &ai).iter().filter(|subject| *subject == "m6").count(), 3);
    }

    #[test]
    fn ai_is_refused_when_a_view_is_missing() {
        let (disk, s) = OnDisk::new("vederi");
        s.add_account(&account("ana@example.com")).unwrap();
        s.add_account(&account("dan@example.com")).unwrap();
        let ai = disk.ai(&["ana@example.com"]).unwrap();
        assert!(ai.is_narrow().unwrap());
        // De asta stă `temp_store` înaintea lor.
        ai.db.pragma_update(None, "temp_store", "FILE").unwrap();
        assert_eq!(ai.accounts().unwrap().len(), 2);
        assert!(!ai.is_narrow().unwrap());
        for view in AI_VIEWS {
            let ai = disk.ai(&["ana@example.com"]).unwrap();
            ai.db.pragma_update(None, "query_only", false).unwrap();
            let kind = if view == "hidden" { "TABLE" } else { "VIEW" };
            ai.db.execute_batch(&format!("DROP {kind} temp.{view}")).unwrap();
            assert!(!ai.is_narrow().unwrap(), "{view}");
        }
        // Un tabel nou trebuie să primească și el o vedere, sau să fie trecut aici: doar numere și Message-ID.
        let free = ["links", "sorting", "sqlite_sequence", "strays"];
        let tables: Vec<String> = s.db.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name").unwrap()
            .query_map([], |r| r.get(0)).unwrap().collect::<Result<_>>().unwrap();
        for table in tables.iter().filter(|name| !name.starts_with("messages_fts") && !free.contains(&name.as_str())) {
            assert!(AI_VIEWS.contains(&table.as_str()), "{table}");
        }
    }

    #[test]
    fn ai_asks_only_for_what_it_shows_and_not_for_long() {
        let (disk, mut s) = OnDisk::new("limita");
        let (a, ids) = with_folders(&mut s, "ana@example.com", &[]);
        s.insert_headers(ids[0], &(1..=30).map(|uid| header(uid, "Ana", "s")).collect::<Vec<_>>()).unwrap();
        s.deepen(ids[0], 2 * DEPTH).unwrap();
        let ai = disk.ai(&["ana@example.com"]).unwrap();
        for sort in [Sort::Newest, Sort::Subject] {
            let filter = Filter { only: 7, most: 20, accounts: vec![a], sort, ..scope(Scope::Everywhere) };
            assert_eq!(ai.messages(&filter).unwrap().len(), 7);
            assert_eq!(ai.messages(&Filter { only: 0, ..filter }).unwrap().len(), 30);
        }
        let long = |s: &Store| s.db.query_row("WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT max(i) FROM n", [], |r| r.get::<_, i64>(0));
        let ai = Store::open_within(&disk.path(), |_| true, Duration::from_millis(30)).unwrap();
        // Și ce începe abia după termen se oprește.
        std::thread::sleep(Duration::from_millis(60));
        for _ in 0..2 {
            assert_eq!(Closed::from(long(&ai).unwrap_err()), Closed::Slow);
        }
        assert_eq!(Closed::from(rusqlite::Error::InvalidQuery), Closed::Failed);
    }

    /// Pentru măsurat: 100.000 de mesaje, jumătate copii în „Toate mesajele”, într-un fișier din TMPDIR.
    #[test]
    #[ignore = "probă"]
    fn ai_speed() {
        let (disk, mut s) = OnDisk::new("viteza");
        let list = [("All", Role::Archive), ("Etichetă", Role::Other), ("Drafts", Role::Drafts), ("Trash", Role::Trash), ("Sent", Role::Sent)];
        let (a, ids) = with_folders(&mut s, "ana@example.com", &list);
        let (_, other) = with_folders(&mut s, "dan@example.com", &list);
        let words = ["factura", "întâlnire", "proiect", "rezervare", "mulțumesc", "raport", "bilet", "școala", "oferta", "contract"];
        let word = |n: u32| words[(n.wrapping_mul(2_654_435_761) >> 16) as usize % words.len()];
        let mail = |n: u32| Header {
            from_addr: format!("om{}@example.com", n % 900),
            flags: Flags { seen: !n.is_multiple_of(9), ..Default::default() },
            date: 1_700_000_000 + i64::from(n) * 600,
            thread: Thread { message_id: format!("m{n}@x"), references: format!("m{}@x", n / 10 * 10), ..Default::default() },
            ..header(n + 1, "Ana Pop", &format!("{} {} {n}", word(n), word(n + 7)))
        };
        let copies = 40_000;
        let put = |s: &mut Store, folder, range: std::ops::Range<u32>| s.insert_headers(folder, &range.map(mail).collect::<Vec<_>>()).unwrap();
        put(&mut s, ids[1], 0..copies);
        put(&mut s, ids[0], 0..30_000);
        put(&mut s, ids[2], 30_000..35_000);
        put(&mut s, ids[5], 35_000..38_000);
        put(&mut s, ids[4], 38_000..40_000);
        put(&mut s, other[0], 0..20_000);
        let tx = s.write().unwrap();
        tx.execute_batch(
            "WITH RECURSIVE n (i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 199)
             UPDATE messages SET content_version = 1, preview = 'bună ziua',
                body = (SELECT group_concat(char(97 + (i * messages.id) % 26, 97 + (i + messages.id / 26) % 26, 97 + i % 26) || i, ' ') FROM n),
                html = printf('<p>%.4000c</p>', 'x');",
        ).unwrap();
        tx.commit().unwrap();
        s.request_move(&(1..200).map(|uid| id_of(&s, ids[0], uid)).collect::<Vec<_>>(), Place::Trash, 9).unwrap();
        let _ = s.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        println!("{} MB", std::fs::metadata(disk.path()).unwrap().len() / 1_000_000);

        fn best<T>(mut work: impl FnMut() -> T) -> f64 {
            (0..5).map(|_| { let at = std::time::Instant::now(); std::hint::black_box(work()); at.elapsed().as_secs_f64() * 1e3 }).fold(f64::MAX, f64::min)
        }
        let open = || disk.ai(&["ana@example.com"]).unwrap();
        println!("deschiderea: {:.2} ms", best(open));
        let page = |place, text: &str| Filter { only: 21, accounts: vec![a], text: text.into(), ..scope(place) };
        let deep = |place| Filter { only: 2021, accounts: vec![a], ..scope(place) };
        for (name, filter) in [
            ("inbox", page(Scope::Role(Role::Inbox), "")),
            ("inbox, necitite", Filter { unread: true, ..page(Scope::Role(Role::Inbox), "") }),
            ("etichetă", page(Scope::Folder(ids[2]), "")),
            ("peste tot", page(Scope::Everywhere, "")),
            ("peste tot, până la 2021", deep(Scope::Everywhere)),
            ("peste tot, „factura”", page(Scope::Everywhere, "factura")),
            ("peste tot, „factura 2”", page(Scope::Everywhere, "factura 2")),
            ("peste tot, „a”", page(Scope::Everywhere, "a")),
            ("inbox, „a”", page(Scope::Role(Role::Inbox), "a")),
            ("peste tot, „会议”", page(Scope::Everywhere, "会议")),
        ] {
            let ai = open(); // de fiecare dată, din cauza termenului
            println!("{name}: {:.0} ms, fără vederi {:.0} ms", best(|| ai.messages(&filter).unwrap()), best(|| s.messages(&filter).unwrap()));
        }
        let ai = open();
        println!("dosarele: {:.0} ms, fără vederi {:.0} ms", best(|| ai.folders().unwrap()), best(|| s.folders().unwrap()));
        let id = id_of(&s, ids[0], 20_001);
        println!("un mesaj: {:.2} ms", best(|| (ai.message(id).unwrap(), ai.content(id).unwrap())));
        println!("conversația: {:.2} ms", best(|| ai.conversation(id).unwrap()));
    }
}
