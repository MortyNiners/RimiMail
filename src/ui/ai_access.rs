//! Programele de AI, în Setări: ce conturi pot citi și cum se conectează.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::bubble::Knob;
use super::preferences::{self, Host, account_title, bare_switch, pref, setting};
use super::{attachments, date, widgets};
use crate::ai;

/// Secțiunea și eticheta cu ultima citire, care se poate schimba cât pagina e deschisă.
pub(super) fn section(host: &Rc<dyn Host>) -> (gtk::Box, gtk::Label) {
    let (section, card) = preferences::section(tr!("Programe de AI"));
    let words = widgets::column(4);
    for text in [
        tr!("Claude și alte programe de AI de pe acest calculator pot citi mesajele din conturile alese aici. Prin RimiMail pot doar citi: nu pot trimite, șterge sau schimba nimic."),
        tr!("Ce citesc ajunge de obicei la firma care le face. Un mesaj poate încerca să le păcălească, deci verifică ce fac după ce îl citesc."),
    ] {
        words.append(&widgets::paragraph(text, &["t-snippet", "ink-3"]));
    }
    section.insert_child_after(&words, section.first_child().as_ref());
    let (connect, last_use) = connect_card(host.demo());
    connect.set_visible(anyone(&**host));
    section.append(&connect);

    let chosen = host.settings().ai_accounts;
    for account in host.accounts() {
        let name = trf!("Programele de AI pot citi {account}", account = account.settings.name);
        let switch = bare_switch(&name, ai::allows(&chosen, &account));
        let told = pref(&card, &account_title(&account), "", &Knob::new(&switch));
        switch.connect_active_notify(glib::clone!(#[strong] host, #[weak] told, #[weak] connect, move |switch| {
            let on = switch.is_active();
            if on == ai::allows(&host.settings().ai_accounts, &account) {
                return;
            }
            let saved = host.choose_for_ai(&account.settings.email, on);
            told.set_visible(!saved);
            connect.set_visible(anyone(&*host));
            if !saved {
                say(&told, tr!("Nu s-a putut salva."));
                // După ce GTK termină schimbarea de acum; altfel ar rămâne pe jumătate schimbat.
                glib::idle_add_local_once(glib::clone!(#[weak] switch, move || switch.set_active(!on)));
            }
        }));
    }
    (section, last_use)
}

fn anyone(host: &dyn Host) -> bool {
    let chosen = host.settings().ai_accounts;
    host.accounts().iter().any(|account| ai::allows(&chosen, account))
}

/// Se vede doar cât e ales un cont.
fn connect_card(demo: bool) -> (gtk::Box, gtk::Label) {
    let card = widgets::column(0);
    card.add_css_class("panel");
    let button = |text: &str, target: &str| {
        let button = widgets::button(text, None, "");
        button.update_property(&[gtk::accessible::Property::Description(target)]);
        button.set_sensitive(!demo);
        button
    };

    let claude = button(tr!("Conectează"), "Claude");
    let note = tr!("Încearcă să deschidă Claude. Dacă apare fereastra de instalare, confirmă acolo.");
    let told = pref(&card, &setting("Claude"), note, &claude);
    claude.connect_clicked(glib::clone!(#[weak] told, move |button| {
        let Some(window) = button.root().and_downcast::<gtk::Window>() else { return };
        told.set_text(note);
        match ai::connect::bundle() {
            Ok(path) => attachments::open_only(&window, path, "application/vnd.anthropic.mcpb", move |_, _| {
                say(&told, tr!("Claude nu s-a putut deschide. Verifică dacă e instalat pe acest calculator."));
            }),
            Err(e) => {
                eprintln!("fișierul pentru Claude: {e}");
                say(&told, tr!("Configurația nu s-a putut pregăti."));
            }
        }
    }));

    let copy = button(tr!("Copiază"), tr!("Alt program"));
    let told = pref(&card, &setting(tr!("Alt program")), tr!("Copiază configurația MCP și lipește-o în setările lui."), &copy);
    copy.connect_clicked(glib::clone!(#[weak] told, move |button| match ai::connect::configuration() {
        Ok(text) => {
            button.clipboard().set_text(&text);
            say(&told, tr!("Copiat. Lipește configurația în setările programului."));
        }
        Err(e) => {
            eprintln!("configurația MCP: {e}");
            say(&told, tr!("Configurația nu s-a putut pregăti."));
        }
    }));

    let last_use = pref(&card, &setting(tr!("Citit ultima dată")), &last_use(demo), &widgets::row(0));
    (card, last_use)
}

/// Cu mesaje inventate nu se arată ce s-a citit din cele adevărate.
pub(super) fn last_use(demo: bool) -> String {
    let at = if demo { None } else { ai::last_use() };
    at.map_or_else(|| tr!("Nicio citire înregistrată").to_owned(), date::medium)
}

fn say(told: &gtk::Label, text: &str) {
    told.set_text(text);
    widgets::say(told, text);
}
