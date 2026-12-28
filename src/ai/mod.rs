//! Programele de AI de pe calculator pot citi mesajele din conturile alese: `rimimail --mcp`, pornit de ele.

pub mod connect;
mod fetch;
mod mcp;
mod tools;
mod words;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gtk::glib;

use crate::model::Account;
use crate::settings::{self, Settings};
use crate::store::Store;
use crate::{demo, i18n};

/// Dacă utilizatorul a ales contul pentru programele de AI. După adresă, nu după id: id-urile pornesc de
/// la capăt când baza se șterge, iar alegerea rămâne în setări.
pub fn allows(list: &[String], account: &Account) -> bool {
    list.iter().any(|address| address.eq_ignore_ascii_case(&account.settings.email))
}

/// Pune sau scoate o adresă din listă.
pub fn choose(list: &mut Vec<String>, email: &str, on: bool) {
    list.retain(|address| !address.eq_ignore_ascii_case(email));
    if on {
        list.push(email.to_owned());
    }
}

/// Răspunde programului de AI care ne-a pornit, până închide el. Nu scrie nimic în afară de `ai-last-use`, iar
/// setările și baza le citește din nou la fiecare cerere.
pub fn run(demo: bool) -> glib::ExitCode {
    mcp::answer_panics();
    if demo {
        return run_demo();
    }
    let database = settings::database();
    let mut use_file = LastUse { path: last_use_file(&database), written: None };
    let open = move || {
        let chosen = Settings::peek().ai_accounts;
        Store::open_for_ai(&database, |account| allows(&chosen, account))
    };
    let mut tools = tools::Tools::new(open, fetch::Fetcher::new(fetch::Bus(find_bus()), Default::default()));
    serve(|name, arguments| {
        let answer = tools.call(name, arguments);
        if answer.is_ok() && name != "list_accounts" {
            use_file.note();
        }
        answer
    })
}

/// Mesajele inventate, toate la vedere. Niciodată prin magistrală: ar ajunge la programul adevărat.
fn run_demo() -> glib::ExitCode {
    i18n::start(&std::env::var("RIMIMAIL_LANG").unwrap_or_default());
    demo::clean_stale();
    if let Err(e) = Store::open(&demo::path()).and_then(|mut store| demo::fill(&mut store)) {
        eprintln!("mesajele demo: {e}");
        return glib::ExitCode::FAILURE;
    }
    let open = || Store::open_for_ai(&demo::path(), |_| true);
    let mut tools = tools::Tools::new(open, fetch::Fetcher::new(fetch::Bus(false), Default::default()));
    let code = serve(|name, arguments| tools.call(name, arguments));
    demo::clean();
    code
}

fn serve(call: impl FnMut(&str, &serde_json::Map<String, serde_json::Value>) -> mcp::Answer) -> glib::ExitCode {
    let offer = mcp::Offer { instructions: tools::INSTRUCTIONS, tools: tools::list() };
    mcp::serve(std::io::stdin().lock(), std::io::stdout().lock(), &offer, call);
    glib::ExitCode::SUCCESS
}

/// Programele de AI pornesc altele cu un mediu aproape gol, deci magistrala se caută la locul ei. False: nu e.
fn find_bus() -> bool {
    let given = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    if given("DBUS_SESSION_BUS_ADDRESS").is_some() {
        return true;
    }
    let runtime = given("XDG_RUNTIME_DIR").map(PathBuf::from);
    let Some(runtime) = runtime.or_else(|| Some(format!("/run/user/{}", connect::user().ok()?).into())) else { return false };
    let socket = runtime.join("bus");
    let Some(address) = socket.to_str().filter(|_| socket.exists()) else { return false };
    // SAFETY: suntem la începutul programului, înainte de orice alt fir.
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={address}")) };
    true
}

// --- când s-a citit ultima dată ---

fn last_use_file(database: &Path) -> PathBuf {
    database.with_file_name("ai-last-use")
}

/// Când a citit ultima dată mesaje un program de AI (secunde Unix).
pub fn last_use() -> Option<i64> {
    read_last_use(&last_use_file(&settings::database()))
}

fn read_last_use(path: &Path) -> Option<i64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

struct LastUse {
    path: PathBuf,
    written: Option<Instant>,
}

impl LastUse {
    /// Cel mult o dată pe minut. Doar ora: nici ce s-a căutat, nici cine. O eroare nu oprește citirea.
    fn note(&mut self) {
        if self.written.is_some_and(|at| at.elapsed() < Duration::from_secs(60)) {
            return;
        }
        let now = glib::DateTime::now_utc().map_or(0, |now| now.to_unix());
        let _ = glib::file_set_contents_full(&self.path, now.to_string().as_bytes(), glib::FileSetContentsFlags::CONSISTENT, 0o600);
        self.written = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn choosing_an_account() {
        let mut list = vec!["Ana@x.ro".to_owned(), "dan@x.ro".to_owned()];
        choose(&mut list, "ana@X.ro", true);
        assert_eq!(list, ["dan@x.ro", "ana@X.ro"]);
        choose(&mut list, "ANA@x.ro", false);
        choose(&mut list, "alt@x.ro", false);
        assert_eq!(list, ["dan@x.ro"]);
    }

    #[test]
    fn the_last_use_is_only_a_time() {
        let folder = std::env::temp_dir().join(format!("rimimail-ai-citit-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = last_use_file(&folder.join("rimimail.db"));
        assert_eq!(read_last_use(&path), None);
        let mut noted = LastUse { path: path.clone(), written: None };
        noted.note();
        let now = glib::DateTime::now_utc().unwrap().to_unix();
        assert!(read_last_use(&path).is_some_and(|at| (now - 5..=now).contains(&at)));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // A doua oară în același minut nu se mai scrie.
        std::fs::remove_file(&path).unwrap();
        noted.note();
        assert!(!path.exists());
        std::fs::remove_dir_all(folder).unwrap();
        // Fără dosar nu se scrie nimic și nu se oprește nimic.
        LastUse { path: path.clone(), written: None }.note();
        assert!(!path.exists());
    }
}
