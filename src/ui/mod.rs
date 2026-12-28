//! Interfața GTK. Citește din baza de date și trimite comenzi motorului.

mod account_window;
mod ai_access;
mod attachments;
mod aurora;
mod bubble;
mod composer;
mod conversation;
mod copying;
mod date;
mod drag;
mod filters;
mod folder_menu;
mod frames;
mod glass;
mod group_row;
mod invite;
mod keys;
mod later;
mod left_clamp;
mod list_choice;
mod logo;
mod menus;
mod month;
mod motion;
mod notices;
mod opened;
mod output;
mod own_window;
mod paper;
mod picking;
mod places;
mod preferences;
mod previews;
mod reader;
mod rich_view;
mod row;
mod rules;
mod sections;
mod seeking;
mod segments;
mod sending;
mod shell;
mod sidebar;
mod signature;
mod smart;
mod split;
mod topbar;
mod triage;
mod updates;
mod tiles;
mod web_scale;
mod web_view;
mod widgets;
mod window;
mod writing;

pub use web_view::ENVIRONMENT as WEB_ENVIRONMENT;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::engine::{self, AiAnswer, Command};
use crate::settings::Settings;
use crate::store::Store;
use crate::{APP_ID, demo, system};

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

/// Nu WOFF2: Pango 1.58 le încarcă fără eroare, apoi nu le folosește.
const FONTS: [&str; 3] = ["Inter-latin.ttf", "Inter-latin-ext.ttf", "Inter-cyrillic.ttf"];

/// Ce ține aplicația în viață cât rulează.
#[derive(Default)]
struct Running {
    window: Option<Rc<window::Window>>,
    /// Fără el aplicația s-ar opri când nu mai are ferestre.
    _hold: Option<gio::ApplicationHoldGuard>,
}

pub fn run(demo: bool) -> glib::ExitCode {
    // Stilul, tema întunecată și iconițele se găsesc singure după calea resurselor.
    gio::resources_register_include!("rimimail.gresource").expect("resurse incluse la compilare");
    let mut flags = gio::ApplicationFlags::HANDLES_OPEN;
    if demo {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    let app = adw::Application::builder().application_id(APP_ID).flags(flags).build();
    app.add_main_option(
        "background",
        b'b'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        tr!("Pornește fără fereastră"),
        None,
    );
    app.add_main_option("demo", 0.into(), glib::OptionFlags::NONE, glib::OptionArg::None, tr!("Mesaje inventate, fără internet"), None);
    app.add_main_option("tray", 0.into(), glib::OptionFlags::NONE, glib::OptionArg::None, tr!("Cu --demo: și iconița din bara de sus"), None);
    let hidden = Rc::new(Cell::new(false));
    app.connect_handle_local_options(glib::clone!(#[strong] hidden, move |app, options| {
        hidden.set(options.contains("background"));
        // Pornită deja: nu e nimic de arătat, iar activarea i-ar deschide fereastra.
        let alone = std::env::args().skip(1).all(|a| a.starts_with('-'));
        if hidden.get() && alone && app.register(gio::Cancellable::NONE).is_ok() && app.is_remote() {
            return std::ops::ControlFlow::Break(glib::ExitCode::SUCCESS);
        }
        std::ops::ControlFlow::Continue(())
    }));

    let running = Rc::new(RefCell::new(Running::default()));
    // `startup` rulează doar în primul proces, deci baza de date nu se deschide de două ori.
    app.connect_startup(glib::clone!(#[strong] running, move |app| {
        // Ferestrele nu știu încă scrierea de la dreapta la stânga, iar textele lor nu sunt în astfel de limbi.
        gtk::Widget::set_default_direction(gtk::TextDirection::Ltr);
        gtk::Window::set_default_icon_name(APP_ID);
        if let Err(e) = load_fonts() {
            eprintln!("fontul Inter nu s-a încărcat, rămâne cel al sistemului: {e}");
        }
        start(app, demo, &running);
    }));
    let window = {
        let running = running.clone();
        move || running.borrow().window.clone()
    };
    app.connect_activate(glib::clone!(#[strong] window, #[strong] running, #[strong] hidden, move |app| {
        // Doar prima pornire poate fi ascunsă, chiar dacă nu a reușit.
        let hidden = hidden.replace(false);
        // Ce a oprit prima pornire (o versiune veche încă deschisă) poate să fi dispărut.
        if window().is_none() {
            start(app, demo, &running);
        }
        if let Some(window) = window()
            && !hidden
        {
            window.present();
        }
    }));
    app.connect_open(glib::clone!(#[strong] window, #[strong] running, move |app, files, _| {
        // De aici încolo un clic pe iconiță arată fereastra.
        hidden.set(false);
        if window().is_none() {
            start(app, demo, &running);
        }
        let Some(window) = window() else { return };
        for uri in files.iter().map(|f| f.uri()) {
            window.compose_mailto(&uri);
        }
    }));
    // Delogare, oprirea calculatorului sau închiderea terminalului: ciornele se salvează întâi.
    for signal in [SIGHUP, SIGINT, SIGTERM] {
        glib_unix::unix_signal_add_local(signal, glib::clone!(#[weak] app, #[strong] window, #[upgrade_or] glib::ControlFlow::Break, move || {
            match window() {
                Some(window) => window.stop_now(),
                None => app.quit(),
            }
            glib::ControlFlow::Continue
        }));
    }
    add_actions(&app, window);
    app.connect_shutdown(move |_| {
        if let Some(window) = running.take().window {
            window.withdraw_notices();
            window.remove_tray();
        }
    });
    app.run()
}

/// Deschide datele și fereastra. După un eșec se poate chema din nou.
fn start(app: &adw::Application, demo: bool, running: &RefCell<Running>) {
    let failures = app.windows();
    // După un eșec se așteaptă puțin: fereastra cu mesajul nu răspunde în timpul acesta.
    let patience = Duration::from_secs(if failures.is_empty() { 10 } else { 1 });
    match open(app, demo, patience) {
        Ok(window) => {
            let hold = Some(app.hold());
            running.replace(Running { window: Some(window), _hold: hold });
        }
        Err(message) => show_failure(app, &message),
    }
    failures.iter().for_each(|w| w.close());
}

fn open(app: &adw::Application, demo: bool, patience: Duration) -> Result<Rc<window::Window>, String> {
    if demo {
        demo::clean_stale();
    } else {
        // Întâi intrarea din meniu: fără ea, o copie oprită mai jos nu ar avea de unde fi pornită din nou.
        system::install_once();
    }
    if !demo
        && let Some(bus) = app.dbus_connection()
        && !system::close_old(&bus, patience)
    {
        // traducere: „Ieși” rămâne așa: versiunea aceea e doar în română
        return Err(tr!("Versiunea mai veche de RimiMail încă se închide. Așteaptă puțin, apoi pornește RimiMail din nou. Dacă nu se închide singură, alege „Ieși” din iconița ei din bara de sus.").to_owned());
    }
    let path = if demo { demo::path() } else { data_path()? };
    let mut store = Store::open(&path).map_err(|e| trf!("Nu pot deschide {path}.\n{e}", path = path.display(), e = e))?;
    if demo {
        demo::fill(&mut store).map_err(|e| e.to_string())?;
    }
    let (commands, events) = if demo {
        (async_channel::unbounded().0, async_channel::unbounded().1)
    } else {
        engine::start(path)
    };
    if !demo {
        match store.kept_files() {
            Ok(used) => attachments::tidy(&attachments::kept_folder(), &used),
            Err(e) => eprintln!("fișierele ciornelor: {e}"),
        }
        system::watch_connectivity(glib::clone!(#[strong] commands, move || {
            let _ = commands.try_send(Command::Reconnect);
        }));
        previews::watch_thrift(glib::clone!(#[strong] commands, move |on| {
            let _ = commands.try_send(Command::Thrift(on));
        }));
    }
    // Modul demo nu lasă nimic în bara de sus, decât dacă i se cere.
    let shown = std::env::args().any(|a| a == "--tray");
    let settings = if demo { Settings { background: shown, tray: shown, ..Default::default() } } else { Settings::load() };
    Ok(window::Window::new(app, store, settings, commands, events, demo))
}

fn show_failure(app: &adw::Application, message: &str) {
    eprintln!("{message}");
    let window = adw::ApplicationWindow::builder().application(app).default_width(420).default_height(220).title("RimiMail").build();
    let quit = widgets::button(tr!("Închide"), None, "");
    quit.set_action_name(Some("app.quit"));
    window.set_content(Some(&widgets::empty("triangle-alert", tr!("RimiMail nu poate porni"), message, Some(&quit))));
    window.present();
}

fn add_actions(app: &adw::Application, window: impl Fn() -> Option<Rc<window::Window>> + Clone + 'static) {
    let plain = |name: &str, run: fn(&Rc<window::Window>)| {
        let action = gio::SimpleAction::new(name, None);
        let window = window.clone();
        action.connect_activate(move |_, _| {
            if let Some(window) = window() {
                run(&window);
            }
        });
        app.add_action(&action);
    };
    plain("activate", |w| w.present());
    // „Mesaj nou” din meniul iconiței ajunge aici, nu la `Exec`.
    plain("compose", |w| w.compose_new());
    plain("refresh", |w| w.refresh());
    plain("preferences", |w| w.show_preferences());
    // Acțiuni din notificări: poartă id-ul mesajului.
    let on_message = |name: &str, run: fn(&Rc<window::Window>, i64)| {
        let action = gio::SimpleAction::new(name, Some(glib::VariantTy::INT64));
        let window = window.clone();
        action.connect_activate(move |_, id| {
            if let (Some(window), Some(id)) = (window(), id.and_then(|v| v.get())) {
                run(&window, id);
            }
        });
        app.add_action(&action);
    };
    on_message("open-message", |w, id| w.show_message(id));
    on_message("mark-read", |w, id| w.act_from_notification(id, false));
    on_message("archive", |w, id| w.act_from_notification(id, true));
    on_message("copy-code", |w, id| w.copy_code(id));
    // Aici e id-ul contului.
    on_message("show-inbox", |w, id| w.show_inbox(id));

    // O cere alt proces al programului, care află răspunsul din stare: mesajele cerute de curând, fiecare cu un `AiAnswer`.
    let ai = ai_action();
    let asked = window.clone();
    ai.connect_activate(move |_, id| {
        if let (Some(window), Some(id)) = (asked(), id.and_then(|v| v.get())) {
            window.fetch_for_ai(id);
        }
    });
    app.add_action(&ai);

    let pause = gio::SimpleAction::new("pause", Some(glib::VariantTy::STRING));
    let quiet = window.clone();
    pause.connect_activate(move |_, what| {
        if let (Some(window), Some(what)) = (quiet(), what.and_then(|v| v.str())) {
            window.pause_notifications(what);
        }
    });
    app.add_action(&pause);

    let compose = gio::SimpleAction::new("compose-to", Some(glib::VariantTy::STRING));
    let to = window.clone();
    compose.connect_activate(move |_, uri| {
        if let (Some(window), Some(uri)) = (to(), uri.and_then(|v| v.str())) {
            window.compose_mailto(uri);
        }
    });
    app.add_action(&compose);
    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate(glib::clone!(#[weak] app, move |_, _| match window() {
        Some(window) => window.quit(),
        None => app.quit(),
    }));
    app.add_action(&quit);
}

pub const FETCH_FOR_AI: &str = "fetch-for-ai";

/// Starea o schimbă doar `answer_ai`, nu și cine cheamă acțiunea.
fn ai_action() -> gio::SimpleAction {
    let action = gio::SimpleAction::new_stateful(FETCH_FOR_AI, Some(glib::VariantTy::INT64), &Vec::<(i64, u32)>::new().to_variant());
    action.connect_change_state(|_, _| {});
    action
}

/// Mai multe programe pot aștepta deodată, fiecare alt mesaj, deci se țin ultimele câteva răspunsuri.
fn answer_ai(actions: &impl IsA<gio::ActionMap>, id: i64, answer: AiAnswer) {
    let Some(action) = actions.lookup_action(FETCH_FOR_AI).and_downcast::<gio::SimpleAction>() else { return };
    let mut answers: Vec<(i64, u32)> = action.state().and_then(|s| s.get()).unwrap_or_default();
    answers.retain(|(asked, _)| *asked != id);
    answers.insert(0, (id, answer as u32));
    answers.truncate(16);
    action.set_state(&answers.to_variant());
}

/// `~/.local/share/rimimail/rimimail.db`, într-un dosar vizibil doar utilizatorului.
fn data_path() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let path = crate::settings::database();
    let dir = path.parent().unwrap_or(&path);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| trf!("Nu pot crea {path}.\n{e}", path = dir.display(), e = e))?;
    Ok(path)
}

/// Pango citește fonturile doar din fișiere, deci le punem în cache.
fn load_fonts() -> Result<(), glib::Error> {
    let io = |e: std::io::Error| glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string());
    let dir = glib::user_cache_dir().join("rimimail/fonts");
    std::fs::create_dir_all(&dir).map_err(io)?;
    let map = gtk::Label::new(None).pango_context().font_map();
    for name in FONTS {
        let data = gio::resources_lookup_data(
            &format!("/io/github/mortyniners/RimiMail/fonts/{name}"),
            gio::ResourceLookupFlags::NONE,
        )?;
        let path = dir.join(name);
        if std::fs::metadata(&path).map_or(true, |m| m.len() != data.len() as u64) {
            std::fs::write(&path, &data).map_err(io)?;
        }
        if let Some(map) = &map {
            map.add_font_file(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_program_answers_for_ai() {
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&ai_action());
        let state = || actions.action_state("fetch-for-ai").unwrap().get::<Vec<(i64, u32)>>().unwrap();
        actions.change_action_state("fetch-for-ai", &vec![(7i64, 2u32)].to_variant());
        assert_eq!(state(), []);
        // Al doilea program nu acoperă răspunsul celui dintâi.
        answer_ai(&actions, 7, AiAnswer::Asked);
        answer_ai(&actions, 8, AiAnswer::Asked);
        answer_ai(&actions, 7, AiAnswer::Refused);
        assert_eq!(state(), [(7, 1), (8, 0)]);
        (100..200).for_each(|id| answer_ai(&actions, id, AiAnswer::Asked));
        assert_eq!((state().len(), state()[0]), (16, (199, 0)));
    }

    /// GTK nu mărește px după „Text mare” din Setările sistemului, doar pt.
    #[test]
    fn text_sizes_follow_the_system() {
        let style = include_str!("../../data/style.css");
        for (at, _) in style.match_indices("font-size:").chain(style.match_indices("line-height:")) {
            let value = style[at..].split([';', '}']).next().unwrap();
            assert!(value.ends_with("pt"), "{value}");
        }
    }
}
