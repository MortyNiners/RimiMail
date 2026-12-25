//! Ce pleacă din cititor în altă parte: hârtie, sursa mesajului, pagina de dezabonare.

use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use super::opened::Spot;
use super::paper::{self, Letter};
use super::window::{Window, or_default};
use super::{attachments, date, reader, row, widgets};
use crate::model::Message;
use crate::{rich, text};

/// Cât se arată din sursă; un atașament codat ar avea sute de mii de rânduri.
const SOURCE_SHOWN: u64 = 400_000;

/// Întrebarea dinainte de dezabonare: ce urmează și ce scrie pe buton. None: adresa nu se înțelege.
fn unsubscribe_words(target: &str) -> Option<(String, &'static str)> {
    if let Some(mail) = text::mailto(target) {
        let to = text::header_line(&mail.to.first()?.email, 200);
        return Some((trf!("Se pregătește un mesaj către {to}. Pleacă doar dacă îl trimiți tu.", to = to), tr!("Pregătește mesajul")));
    }
    let host = glib::Uri::parse(target, glib::UriFlags::NONE).ok()?.host()?;
    let host = text::header_line(&host, 253);
    (!host.is_empty()).then(|| (trf!("Se deschide în browser o pagină de la {host}. Acolo confirmi.", host = host), tr!("Deschide pagina")))
}

impl Window {
    pub(super) fn unsubscribe(self: &Rc<Self>, spot: &Spot, message: &Message) {
        let target = or_default(self.store.borrow().content(message.id)).and_then(|c| c.unsubscribe);
        let Some(target) = target else { return };
        let Some((words, action)) = unsubscribe_words(&target) else {
            return self.toast(tr!("Adresa de dezabonare din mesaj nu e bună"));
        };
        let who = row::honest_name(message);
        let alert = adw::AlertDialog::new(Some(&trf!("Te dezabonezi de la {name}?", name = text::header_line(&who, 80))), Some(&words));
        alert.add_responses(&[("cancel", tr!("Renunță")), ("go", action)]);
        alert.set_response_appearance("go", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        let (account, parent) = (message.account_id, self.front(spot));
        alert.connect_response(Some("go"), glib::clone!(#[weak(rename_to = this)] self, #[weak] parent, move |_, _| {
            if text::mailto(&target).is_some() {
                this.compose_request(&target, account);
            } else {
                widgets::open_link(&parent, &target);
            }
        }));
        alert.present(Some(&self.front(spot)));
    }

    /// Mesajul deschis, ca foi de hârtie.
    pub(super) fn letter(&self, message: &Message) -> Option<Letter> {
        let content = self.ready_content(message)?;
        let h = &message.header;
        let doc = content.html.as_deref().map(rich::parse).filter(|doc| !doc.blocks.is_empty());
        let mut note = Vec::new();
        if doc.as_ref().is_some_and(|d| d.remote_images) {
            note.push(tr!("Imaginile din internet nu apar pe hârtie."));
        }
        if doc.as_ref().is_some_and(|d| d.shortened) {
            note.push(tr!("Mesajul e prea lung și apare doar în parte."));
        }
        let name = row::sender_name(message);
        let files: Vec<String> = content.parts.iter().filter(|p| !p.inline).map(|p| text::header_line(&p.name, 200)).collect();
        Some(Letter {
            subject: row::subject_or_placeholder(&h.subject),
            lines: vec![
                (tr!("De la"), if name == h.from_addr { name } else { format!("{name}, {}", text::header_line(&h.from_addr, 320)) }),
                (tr!("Către"), reader::all_recipients(&h.recipients)),
                (tr!("Data"), date::long(h.date)),
                (tr!("Atașamente"), files.join(", ")),
            ],
            body: doc.map_or_else(|| paper::plain(&content.text), |d| d.blocks),
            images: or_default(self.store.borrow().inline_images(message.id)),
            note: note.join(" "),
        })
    }

    pub(super) fn print(self: &Rc<Self>, spot: &Spot, message: &Message) {
        let Some(letter) = self.letter(message) else { return };
        let operation = paper::operation(letter, self.window.pango_context().font_map());
        operation.set_allow_async(true);
        if let Err(e) = operation.run(gtk::PrintOperationAction::PrintDialog, Some(&self.front(spot))) {
            self.toast(&trf!("Tipărirea nu a pornit: {e}", e = e.message()));
        }
    }
}

/// „Vezi sursa”: mesajul exact cum a venit, ca text.
pub(super) fn show_source(parent: &gtk::Window, file: PathBuf) {
    glib::spawn_future_local(glib::clone!(#[weak] parent, async move {
        let path = file.clone();
        let read = gio::spawn_blocking(move || {
            let mut start = Vec::new();
            let mut file = std::io::Read::take(std::fs::File::open(path)?, SOURCE_SHOWN + 1);
            std::io::Read::read_to_end(&mut file, &mut start)?;
            let cut = start.len() as u64 > SOURCE_SHOWN;
            start.truncate(SOURCE_SHOWN as usize);
            // Mărimea e deja limitată; aici contează doar caracterele care ar întoarce rândurile.
            let text = String::from_utf8_lossy(&start).replace("\r\n", "\n");
            let text: String = text.chars().filter(|c| *c == '\n' || *c == '\t' || !(c.is_control() || text::turns_text(*c))).collect();
            Ok::<_, std::io::Error>((text, cut))
        });
        match read.await {
            Ok(Ok((text, cut))) => source_window(&parent, file, &text, cut),
            Ok(Err(e)) => attachments::tell(&parent, tr!("Sursa nu se poate citi"), &e.to_string()),
            Err(_) => attachments::tell(&parent, tr!("Sursa nu se poate citi"), tr!("Fișierul nu poate fi citit.")),
        }
    }));
}

fn source_window(parent: &gtk::Window, file: PathBuf, content: &str, cut: bool) {
    let view = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .css_classes(["source"])
        .top_margin(12)
        .bottom_margin(16)
        .left_margin(16)
        .right_margin(16)
        .build();
    view.buffer().set_enable_undo(false);
    view.buffer().set_text(content);
    let title = widgets::label(tr!("Sursa mesajului"), &["t-title"]);
    title.set_hexpand(true);
    let save = widgets::button(tr!("Salvează…"), Some("download"), "");
    save.connect_clicked(glib::clone!(#[weak] parent, move |_| attachments::save_as(&parent, vec![file.clone()], tr!("Salvează mesajul"))));
    let copy = widgets::button(tr!("Copiază"), None, "");
    let whole = content.to_owned();
    copy.connect_clicked(move |button| button.clipboard().set_text(&whole));
    let close = widgets::icon_button("x", tr!("Închide"));
    let head = widgets::row(8);
    head.set_margin_start(16);
    head.set_margin_end(12);
    head.set_margin_top(12);
    head.set_margin_bottom(12);
    for part in [title.upcast_ref::<gtk::Widget>(), copy.upcast_ref(), save.upcast_ref(), close.upcast_ref()] {
        head.append(part);
    }
    let page = widgets::column(0);
    page.append(&head);
    if cut {
        let band = widgets::band("circle-alert", "", tr!("Se vede doar începutul"), tr!("Salvează mesajul ca să îl ai întreg."), &[]);
        band.set_margin_start(16);
        band.set_margin_end(16);
        band.set_margin_bottom(8);
        page.append(&band);
    }
    page.append(&gtk::ScrolledWindow::builder().vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).child(&view).build());
    let dialog = adw::Dialog::builder().title(tr!("Sursa mesajului")).child(&page).content_width(760).content_height(640).build();
    close.connect_clicked(glib::clone!(#[weak] dialog, move |_| {
        dialog.close();
    }));
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::unsubscribe_words;

    #[test]
    fn the_question_names_the_real_place() {
        let (words, action) = unsubscribe_words("https://lista.example:8443/u?id=banca.ro").unwrap();
        assert!(words.contains("de la lista.example.") && action == "Deschide pagina");
        let (words, action) = unsubscribe_words("MAILTO:stop@lista.example?subject=unsubscribe").unwrap();
        assert!(words.contains("către stop@lista.example.") && action == "Pregătește mesajul");
        assert_eq!(unsubscribe_words("mailto:"), None);
        assert_eq!(unsubscribe_words("https:///x"), None);
    }
}
