//! `rimimail --mcp`, pornit cum îl pornește un program de AI: dosare goale, fără ecran și fără sesiune.
//! Magistrala, unde trebuie una, e a testului; nimic nu ajunge la programul celui care verifică.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use gio::prelude::*;
use gtk::{gio, glib};
use rusqlite::Connection;
use serde_json::{Value, json};

const APP: &str = "io.github.mortyniners.RimiMail";

/// Un dosar cu tot ce ar fi al utilizatorului.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let home = std::env::temp_dir().join(format!("rimimail-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("run")).unwrap();
        Self(home)
    }

    /// Cu XDG_* pentru fiecare dosar, ca în sesiune.
    fn start(&self, arguments: &[&str]) -> Server {
        let mut command = self.command(arguments);
        command.env("XDG_RUNTIME_DIR", self.0.join("run"));
        for (name, folder) in [("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"), ("XDG_CACHE_HOME", "cache")] {
            command.env(name, self.0.join(folder));
        }
        Server::start(command, &self.0)
    }

    /// Doar cele șase variabile pe care le dă mai departe Claude pentru calculator.
    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rimimail"));
        command.args(arguments).env_clear().env("HOME", &self.0);
        command.envs([("LOGNAME", "ana"), ("PATH", "/usr/bin:/bin"), ("SHELL", "/bin/sh"), ("TERM", "xterm"), ("USER", "ana")]);
        command
    }

    fn database(&self) -> PathBuf {
        self.0.join("data/rimimail/rimimail.db")
    }

    /// Mesajele din demo, ca ale unui utilizator adevărat.
    fn fill(&self) {
        let demo = self.start(&["--mcp", "--demo"]);
        let mut demo = demo.greeted();
        demo.tool("list_accounts", json!({}));
        let made = self.0.join(format!("run/rimimail-demo-{}.db", demo.child.id()));
        std::fs::create_dir_all(self.database().parent().unwrap()).unwrap();
        Connection::open(made).unwrap().execute("VACUUM INTO ?1", [self.database().to_str().unwrap()]).unwrap();
        demo.finish();
    }

    fn choose(&self, accounts: &str) {
        let folder = self.0.join("config/rimimail");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("settings.ini"), format!("[rimimail]\nai-accounts={accounts}\n")).unwrap();
    }

    fn files(&self) -> Vec<PathBuf> {
        fn walk(folder: &Path, all: &mut Vec<PathBuf>) {
            for file in std::fs::read_dir(folder).unwrap().flatten() {
                all.push(file.path());
                if file.path().is_dir() {
                    walk(&file.path(), all);
                }
            }
        }
        let mut all = Vec::new();
        walk(&self.0, &mut all);
        all.retain(|path| !path.ends_with("stderr") && !path.ends_with("run"));
        all.sort();
        all
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    errors: PathBuf,
    asked: i64,
}

impl Server {
    fn start(mut command: Command, folder: &Path) -> Self {
        let errors = folder.join("stderr");
        let file = std::fs::File::create(&errors).unwrap();
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(file).spawn().unwrap();
        let (input, output) = (child.stdin.take(), BufReader::new(child.stdout.take().unwrap()));
        Self { child, input, output, errors, asked: 0 }
    }

    fn greeted(mut self) -> Self {
        let hello = self.ask("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "x", "version": "1"}}));
        assert_eq!((&hello["protocolVersion"], &hello["serverInfo"]["name"]), (&json!("2025-11-25"), &json!("rimimail")));
        writeln!(self.input.as_mut().unwrap(), "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).unwrap();
        self
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.asked += 1;
        writeln!(self.input.as_mut().unwrap(), "{}", json!({"jsonrpc": "2.0", "id": self.asked, "method": method, "params": params})).unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}\n{}", std::fs::read_to_string(&self.errors).unwrap()));
        assert_eq!(answer["id"], self.asked);
        answer["result"].clone()
    }

    /// JSON-ul din răspuns, sau textul erorii.
    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.ask("tools/call", json!({"name": name, "arguments": arguments}));
        let text = result["content"][0]["text"].as_str().unwrap();
        if result["isError"] == true { json!(text) } else { serde_json::from_str(text).unwrap() }
    }

    /// Se termină singur când i se închide intrarea, fără să fi scris altceva.
    fn finish(mut self) {
        drop(self.input.take());
        let mut rest = String::new();
        std::io::Read::read_to_string(&mut self.output, &mut rest).unwrap();
        assert_eq!(rest, "");
        assert!(self.child.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(&self.errors).unwrap(), "");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn demo_session(mut server: Server) {
    let tools = server.ask("tools/list", json!({}));
    let names: Vec<_> = tools["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["list_accounts", "search_messages", "read_message"]);
    for tool in tools["tools"].as_array().unwrap() {
        assert_eq!((&tool["annotations"]["readOnlyHint"], &tool["annotations"]["destructiveHint"]), (&json!(true), &json!(false)));
        assert!(tool["annotations"]["title"].is_string() && tool["inputSchema"]["type"] == "object");
    }
    assert_eq!(server.tool("list_accounts", json!({}))["accounts"].as_array().unwrap().len(), 3);
    let found = server.tool("search_messages", json!({"folder": "inbox", "limit": 5}));
    assert_eq!((found["messages"].as_array().unwrap().len(), &found["next_offset"]), (5, &json!(5)));
    let message = server.tool("read_message", json!({"id": found["messages"][0]["id"]}));
    assert!(!message["untrusted"]["body"].as_str().unwrap().is_empty() && message["body_available"] == true);
    assert!(server.tool("read_message", json!({"id": -5})).as_str().unwrap().starts_with("No such message"));
    server.finish();
}

#[test]
fn the_demo_works_and_leaves_nothing() {
    let home = Home::new("demo");
    demo_session(home.start(&["--mcp", "--demo"]).greeted());
    assert!(home.files().is_empty(), "{:?}", home.files());
    // Fără XDG_RUNTIME_DIR, baza demo stă în ~/.cache.
    demo_session(Server::start(home.command(&["--demo", "--mcp"]), &home.0).greeted());
    assert!(home.files().iter().all(|path| path.is_dir()), "{:?}", home.files());
}

#[test]
fn the_newer_protocol_works_too() {
    let home = Home::new("nou");
    let mut server = home.start(&["--mcp", "--demo"]);
    let with = |mut params: Value| {
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}});
        params
    };
    assert_eq!(server.ask("server/discover", with(json!({})))["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(server.ask("tools/list", with(json!({})))["resultType"], "complete");
    let result = server.ask("tools/call", with(json!({"name": "list_accounts"})));
    assert_eq!((&result["resultType"], &result["isError"]), (&json!("complete"), &json!(false)));
    server.finish();
}

/// Doar întrebat, nu creează nimic: nici setările, nici baza.
#[test]
fn an_empty_computer_stays_empty() {
    let home = Home::new("gol");
    for bare in [false, true] {
        let server = if bare { Server::start(home.command(&["--mcp"]), &home.0) } else { home.start(&["--mcp"]) };
        let mut server = server.greeted();
        for (name, arguments) in [("list_accounts", json!({})), ("search_messages", json!({})), ("read_message", json!({"id": 1}))] {
            assert_eq!(server.tool(name, arguments), "RimiMail has no mail on this computer yet.");
        }
        server.finish();
        assert!(home.files().is_empty(), "{:?}", home.files());
    }
}

#[test]
fn the_choice_counts_at_once() {
    let home = Home::new("ales");
    home.fill();
    let before = std::fs::read(home.database()).unwrap();
    let used = home.0.join("data/rimimail/ai-last-use");
    let mut server = home.start(&["--mcp"]).greeted();
    let off = "RimiMail does not let AI programs read mail yet.";
    assert!(server.tool("search_messages", json!({})).as_str().unwrap().starts_with(off));
    let emails: Vec<String> = Connection::open(home.database()).unwrap().prepare("SELECT email FROM accounts ORDER BY id").unwrap()
        .query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    home.choose(&emails[1].to_uppercase());
    let accounts = server.tool("list_accounts", json!({}));
    assert_eq!((accounts["accounts"].as_array().unwrap().len(), &accounts["accounts"][0]["address"]), (1, &json!(emails[1])));
    assert!(!used.exists());
    let found = server.tool("search_messages", json!({"limit": 50}));
    assert!(found["messages"].as_array().unwrap().iter().all(|m| m["account"] == emails[1].as_str()));
    let now = glib::DateTime::now_utc().unwrap().to_unix();
    let at: i64 = std::fs::read_to_string(&used).unwrap().parse().unwrap();
    assert!((now - 60..=now).contains(&at));
    let id = &found["messages"][0]["id"];
    assert_eq!(server.tool("read_message", json!({"id": id}))["id"], *id);
    home.choose("");
    assert!(server.tool("read_message", json!({"id": id})).as_str().unwrap().starts_with(off));
    server.finish();
    assert!(std::fs::read(home.database()).unwrap() == before, "baza s-a schimbat");
}

// --- prin magistrală ---

/// O magistrală numai a testului. RimiMail are și aici fișierul lui de pornire, dar pornit ar lăsa un semn.
struct Bus(Child);

impl Bus {
    /// None: lipsește `dbus-daemon`.
    fn start(home: &Home) -> Option<Self> {
        let (run, services) = (home.0.join("run"), home.0.join("services"));
        std::fs::create_dir_all(&services).unwrap();
        let mark = home.0.join("pornit");
        std::fs::write(services.join("a.service"), format!("[D-BUS Service]\nName={APP}\nExec=/bin/touch {}\n", mark.display())).unwrap();
        let config = home.0.join("bus.conf");
        std::fs::write(&config, format!(
            "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig><type>session</type><listen>unix:path={}/bus</listen><servicedir>{}</servicedir>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            run.display(), services.display(),
        )).unwrap();
        let child = Command::new("dbus-daemon").arg("--nofork").arg(format!("--config-file={}", config.display())).stderr(Stdio::null()).spawn().ok()?;
        wait(|| run.join("bus").exists());
        Some(Self(child))
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait(ready: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < until, "nu mai vine");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Ține locul programului pornit, care ar avea nevoie de ecran: același nume și aceeași acțiune. `act` primește mesajul cerut și
/// întoarce starea.
fn pretend(home: &Home, act: impl Fn(i64) -> u32 + Send + 'static) {
    let address = format!("unix:path={}/run/bus", home.0.display());
    let (ready, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let context = glib::MainContext::new();
        context.with_thread_default(|| {
            let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
            let bus = gio::DBusConnection::for_address_sync(&address, flags, None, gio::Cancellable::NONE).unwrap();
            let action = gio::SimpleAction::new_stateful("fetch-for-ai", Some(glib::VariantTy::INT64), &Vec::<(i64, u32)>::new().to_variant());
            action.connect_activate(move |action, id| {
                let id = id.unwrap().get::<i64>().unwrap();
                action.set_state(&vec![(-1, 2), (id, act(id))].to_variant());
            });
            let actions = gio::SimpleActionGroup::new();
            actions.add_action(&action);
            let _exported = bus.export_action_group(&format!("/{}", APP.replace('.', "/")), &actions).unwrap();
            let name = (APP, 4u32).to_variant();
            bus.call_sync(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", Some(&name), None, gio::DBusCallFlags::NONE, 5_000, gio::Cancellable::NONE)
                .unwrap();
            ready.send(()).unwrap();
            glib::MainLoop::new(Some(&context), false).run();
        }).unwrap();
    });
    told.recv_timeout(Duration::from_secs(20)).unwrap();
}

#[test]
fn a_missing_body_comes_through_the_running_program() {
    let home = Home::new("adus");
    home.fill();
    let Some(_bus) = Bus::start(&home) else { return eprintln!("sărit: lipsește dbus-daemon") };
    let db = Connection::open(home.database()).unwrap();
    let ids: Vec<i64> = db.prepare("SELECT m.id FROM messages m JOIN folders f ON f.id = m.folder_id WHERE f.role = 'inbox' AND f.account_id = 2 ORDER BY m.date DESC LIMIT 3")
        .unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    for id in &ids {
        db.execute("UPDATE messages SET body = NULL, html = NULL, content_version = 0 WHERE id = ?1", [id]).unwrap();
    }
    home.choose(&db.query_row("SELECT email FROM accounts WHERE id = 2", [], |r| r.get::<_, String>(0)).unwrap());

    // Fără DBUS_SESSION_BUS_ADDRESS: o găsește în XDG_RUNTIME_DIR.
    let mut server = home.start(&["--mcp"]).greeted();
    let answer = server.tool("read_message", json!({"id": ids[0]}));
    assert_eq!(answer["body_available"], false);
    assert!(answer["reason"].as_str().unwrap().starts_with("RimiMail is not running"), "{answer}");
    assert!(!home.0.join("pornit").exists(), "cererea a pornit programul");

    let (database, coming) = (home.database(), ids[0]);
    pretend(&home, move |id| {
        if id != coming {
            return 1;
        }
        // Vine după o vreme, nu chiar la cerere.
        let database = database.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            Connection::open(database).unwrap().execute("UPDATE messages SET body = 'Textul adus.', content_version = 1 WHERE id = ?1", [id]).unwrap();
        });
        0
    });
    let started = Instant::now();
    let answer = server.tool("read_message", json!({"id": ids[0]}));
    assert_eq!((&answer["body_available"], &answer["untrusted"]["body"]), (&json!(true), &json!("Textul adus.")));
    assert!(started.elapsed() >= Duration::from_millis(500));
    let answer = server.tool("read_message", json!({"id": ids[1]}));
    assert!(answer["reason"].as_str().unwrap().contains("offline"), "{answer}");
    server.finish();
}
