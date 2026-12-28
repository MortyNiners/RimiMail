#[macro_use] // întâi, pentru `tr!` și celelalte
mod i18n;

mod ahead;
mod ai;
mod codes;
mod compose;
mod demo;
mod engine;
mod faithful;
mod gpu;
mod imap;
mod invite;
mod kinds;
mod login;
mod model;
mod oauth;
#[cfg(test)]
mod po;
mod provider;
mod rich;
mod rules;
mod secrets;
mod settings;
mod smtp;
mod store;
mod system;
mod text;
mod tray;
mod ui;
mod update;
mod web;

use gtk::glib;

/// Identificatorul din sistem: intrarea din meniu, iconița, notificările, D-Bus.
pub const APP_ID: &str = "io.github.mortyniners.RimiMail";

fn main() -> glib::ExitCode {
    // Flatpak pune în PS1 un desen. Unde limba sistemului lipsește din GNOME-ul lui, WebKit nu l-ar putea da mai
    // departe procesului de pagină, iar primul mesaj HTML ar opri tot programul.
    if system::in_flatpak() {
        // SAFETY: suntem la începutul lui main, înainte de orice alt fir.
        unsafe { std::env::remove_var("PS1") };
    }
    let has = |flag: &str| std::env::args().any(|a| a == flag);
    let demo = has("--demo");
    // Înainte de setări, care s-ar scrie la prima citire, și de orice altceva care schimbă fișiere.
    if has("--mcp") {
        return ai::run(demo);
    }
    // Limba și mediul se pregătesc înainte de orice alt fir și de GTK.
    // Setările se citesc și când limba e dată din afară: prima citire știe dacă e o actualizare.
    let language = if demo { String::new() } else { settings::Settings::load().language };
    i18n::start(&std::env::var("RIMIMAIL_LANG").ok().filter(|wanted| !wanted.is_empty()).unwrap_or(language));
    let mut environment = ui::WEB_ENVIRONMENT.to_vec();
    // Aceleași semne se desenează altfel în chineză, japoneză și coreeană, iar fonturile se aleg după limba sistemului.
    environment.extend(i18n::language().script().map(|tag| ("FC_LANG", tag)));
    gpu::prepare(&environment);
    if !demo {
        system::leave_old_name();
    }
    if has("--install") {
        if let Some(program) = system::packaged() {
            system::make_way_for_package();
            let program = program.display();
            println!("{}", trf!("RimiMail e instalat ca pachet: {program}. O copie pornită dinainte trebuie închisă (Ctrl+Q).", program = program));
            return glib::ExitCode::SUCCESS;
        }
        return match system::install() {
            Ok(files) => {
                for file in files {
                    println!("{}", file.display());
                }
                glib::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("instalarea: {e}");
                glib::ExitCode::FAILURE
            }
        };
    }
    if !demo {
        system::make_way_for_package();
    }
    let code = ui::run(demo);
    if demo {
        demo::clean();
    }
    code
}
