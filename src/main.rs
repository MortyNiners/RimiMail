mod ahead;
mod compose;
mod demo;
mod engine;
mod faithful;
mod gpu;
mod imap;
mod kinds;
mod model;
mod provider;
mod rich;
mod secrets;
mod settings;
mod smtp;
mod store;
mod system;
mod text;
mod tray;
mod ui;

use gtk::glib;

/// Identificatorul din sistem: intrarea din meniu, iconița, notificările, D-Bus.
pub const APP_ID: &str = "org.rimimail.RimiMail";

fn main() -> glib::ExitCode {
    // Înainte de orice alt fir și de GTK.
    gpu::prepare(&ui::WEB_ENVIRONMENT);
    let has = |flag: &str| std::env::args().any(|a| a == flag);
    if has("--install") {
        if let Some(program) = system::packaged() {
            system::make_way_for_package();
            println!("RimiMail e instalat ca pachet: {}. O copie pornită dinainte trebuie închisă (Ctrl+Q).", program.display());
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
    let demo = has("--demo");
    if !demo {
        system::make_way_for_package();
    }
    let code = ui::run(demo);
    if demo {
        demo::clean();
    }
    code
}
