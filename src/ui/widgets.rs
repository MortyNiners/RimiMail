//! Piesele mici ale interfeței, după componentele din design system.

use adw::prelude::*;
use gtk::glib;

use super::glass::{Dye, Glass, GlassButton, Optics};
use super::motion::{self, Capsule, Icon, Menu};

/// Fundalul rândului ales nu se lipește de cel de sub mouse.
pub const ITEM_GAP: i32 = 4;

pub fn icon(name: &str, size: i32) -> gtk::Image {
    gtk::Image::builder()
        .icon_name(format!("rm-{name}-symbolic"))
        .pixel_size(size)
        .build()
}

/// Etichetă pe un rând, tăiată cu „…”.
pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(classes)
        .build()
}

/// Etichetă care trece pe rândul următor.
pub fn paragraph(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .css_classes(classes)
        .build()
}

/// Textul unui mesaj scurt de jos: un rând, sau două când fereastra e îngustă.
pub fn toast_title(text: &str) -> gtk::Label {
    let title = paragraph(text, &[]);
    title.set_lines(2);
    // Pe lat rămâne un singur rând.
    title.set_natural_wrap_mode(gtk::NaturalWrapMode::None);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    // Pe îngust, ce nu încape se vede ținând mouse-ul deasupra.
    title.set_tooltip_text(Some(text));
    title
}

pub fn row(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

pub fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

pub fn spacer() -> gtk::Box {
    gtk::Box::builder().hexpand(true).build()
}

pub fn dot(color: u8) -> gtk::Box {
    gtk::Box::builder()
        .css_classes(["dot".to_owned(), format!("acct-{color}")])
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .build()
}

pub fn icon_button(name: &str, tooltip: &str) -> gtk::Button {
    let icon = Icon::new(name, 16);
    let button = gtk::Button::builder()
        .child(&icon)
        .tooltip_text(tooltip)
        .css_classes(["rm", "icon"])
        .valign(gtk::Align::Center)
        // După un clic, săgețile și Spațiu merg mai departe prin mesaje, nu pe buton.
        .focus_on_click(false)
        .build();
    motion::lively(&button, &icon);
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
    button
}

/// Schimbă rostul unui buton făcut cu `icon_button`.
pub fn set_icon_button(button: &gtk::Button, name: &str, tooltip: &str) {
    if button.tooltip_text().as_deref() == Some(tooltip) {
        return;
    }
    if let Some(icon) = button.child().and_downcast::<Icon>() {
        icon.set_name(name);
    }
    button.set_tooltip_text(Some(tooltip));
    button.update_property(&[gtk::accessible::Property::Label(tooltip)]);
}

pub fn button(text: &str, icon_name: Option<&str>, variant: &str) -> gtk::Button {
    let content = row(6);
    content.set_halign(gtk::Align::Center);
    let icon = icon_name.map(|name| Icon::new(name, 16));
    if let Some(icon) = &icon {
        content.append(icon);
    }
    let title = label(text, &["t-ui"]);
    title.set_ellipsize(gtk::pango::EllipsizeMode::None);
    content.append(&title);
    // Cele discrete n-au fundal; restul sunt din aceeași sticlă ca panourile.
    let button = match variant {
        "ghost" => gtk::Button::builder().child(&content).build(),
        "tint" => GlassButton::new(Optics::BUTTON, Dye::Bare, &content).upcast(),
        _ => GlassButton::new(Optics::BUTTON, if variant == "primary" { Dye::Accent } else { Dye::Clear }, &content).upcast(),
    };
    button.set_css_classes(&["rm", "btn"]);
    button.set_valign(gtk::Align::Center);
    if !variant.is_empty() {
        button.add_css_class(variant);
    }
    if let Some(icon) = &icon {
        motion::lively(&button, icon);
    }
    button
}

pub fn link(text: &str, class: &str) -> gtk::Button {
    gtk::Button::builder()
        .child(&label(text, &[class]))
        .css_classes(["rm", "text-link"])
        .valign(gtk::Align::Center)
        .build()
}

/// Butoanele unei bucăți de sticlă, cu o singură bulă care le urmează.
pub fn capsule(buttons: &[gtk::Button]) -> gtk::Box {
    let line = Capsule::new(2);
    line.add_css_class("glass-bar");
    for button in buttons {
        line.append(button);
    }
    line.upcast()
}

/// Butoanele ferestrei. Minimizarea și maximizarea apar doar dacă sistemul le afișează.
pub fn window_controls() -> Glass {
    let controls = Capsule::new(4);
    controls.add_css_class("glass-bar");
    controls.set_valign(gtk::Align::Center);
    let layout = gtk::Settings::default()
        .and_then(|s| s.gtk_decoration_layout())
        .unwrap_or_default();
    for (key, name, tooltip, action) in [
        ("minimize", "minus", tr!("Minimizează"), "window.minimize"),
        ("maximize", "square", tr!("Maximizează"), "window.toggle-maximized"),
        ("close", "x", tr!("Închide"), "window.close"),
    ] {
        if key == "close" || layout.contains(key) {
            controls.append(&window_button(name, tooltip, action));
        }
    }
    let glass = Glass::new(Optics::CAPSULE, &controls);
    glass.set_valign(gtk::Align::Center);
    glass
}

/// Doar închiderea, pe bucata ei de sticlă.
pub fn close_button() -> Glass {
    let glass = Glass::new(Optics::CAPSULE, &capsule(&[window_button("x", tr!("Închide"), "window.close")]));
    glass.set_valign(gtk::Align::Center);
    glass
}

fn window_button(name: &str, tooltip: &str, action: &str) -> gtk::Button {
    let icon = Icon::new(name, 14);
    let button = gtk::Button::builder()
        .child(&icon)
        .tooltip_text(tooltip)
        .action_name(action)
        .css_classes(["rm", "wc"])
        .valign(gtk::Align::Center)
        .focus_on_click(false)
        .build();
    motion::lively(&button, &icon);
    button
}

/// Bara de sus a unei coloane; se poate trage fereastra de ea.
pub fn toolbar(content: &gtk::Box, start: i32, end: i32) -> gtk::WindowHandle {
    content.set_margin_start(start);
    content.set_margin_end(end);
    gtk::WindowHandle::builder()
        .child(content)
        .css_classes(["top-bar"])
        .build()
}

/// Stare goală: iconiță, titlu, o propoziție și un buton opțional.
pub fn empty(icon_name: &str, title: &str, text: &str, action: Option<&gtk::Button>) -> gtk::Box {
    let content = column(8);
    content.add_css_class("empty");
    content.set_valign(gtk::Align::Center);
    content.set_vexpand(true);
    content.append(&icon(icon_name, 28));
    for (text, class) in [(title, "t-title"), (text, "t-ui")] {
        if !text.is_empty() {
            let label = paragraph(text, &[class]);
            label.set_xalign(0.5);
            label.set_justify(gtk::Justification::Center);
            content.append(&label);
        }
    }
    if let Some(button) = action {
        button.set_margin_top(8);
        button.set_halign(gtk::Align::Center);
        content.append(button);
    }
    content
}

/// Coloana unui meniu. Elementul cu focus și cel de sub mouse au același fundal, deci nu se ating.
pub fn menu() -> gtk::Box {
    column(2)
}

/// Meniu plutitor legat de un buton.
pub fn popover(parent: &impl IsA<gtk::Widget>, content: &impl IsA<gtk::Widget>) -> gtk::Popover {
    let popover = Menu::new().upcast::<gtk::Popover>();
    popover.set_child(Some(content));
    popover.set_has_arrow(false);
    popover.set_position(gtk::PositionType::Bottom);
    popover.set_halign(gtk::Align::Start);
    popover.add_css_class("menu-pop");
    popover.set_offset(0, 6);
    popover.set_parent(parent);
    parent.connect_destroy(glib::clone!(
        #[weak]
        popover,
        move |_| popover.unparent()
    ));
    popover
}

pub fn menu_item(content: &impl IsA<gtk::Widget>) -> gtk::Button {
    gtk::Button::builder()
        .child(content)
        .css_classes(["rm", "menu-item"])
        .build()
}

pub fn field(placeholder: &str) -> gtk::Entry {
    let entry = gtk::Entry::builder()
        .placeholder_text(placeholder)
        .css_classes(["field", "t-ui"])
        .hexpand(true)
        .build();
    // Eticheta legată de câmp, când are una, trece înaintea acestui nume.
    if !placeholder.is_empty() {
        entry.update_property(&[gtk::accessible::Property::Label(placeholder)]);
    }
    entry
}

/// Marchează un câmp de corectat, și pentru cititorul de ecran.
pub fn set_bad(entry: &impl IsA<gtk::Widget>, bad: bool) {
    let entry = entry.upcast_ref::<gtk::Widget>();
    if bad {
        entry.add_css_class("bad");
    } else {
        entry.remove_css_class("bad");
    }
    let state = if bad { gtk::AccessibleInvalidState::True } else { gtk::AccessibleInvalidState::False };
    entry.update_state(&[gtk::accessible::State::Invalid(state)]);
}

/// Spune un text prin cititorul de ecran. Fereastra îl anunță: ea nu se reface cât se schimbă ce e în ea.
pub fn say(widget: &impl IsA<gtk::Widget>, text: &str) {
    if let Some(window) = widget.root().filter(can_announce) {
        window.announce(text, gtk::AccessibleAnnouncementPriority::Medium);
    }
}

/// Fără magistrala de accesibilitate, GTK 4.22 pune un context de probă care nu știe să anunțe și s-ar opri cu tot
/// cu program.
fn can_announce(window: &gtk::Root) -> bool {
    use glib::translate::{ToGlibPtr, from_glib_full};
    let window = window.upcast_ref::<gtk::Accessible>();
    // SAFETY: funcția întoarce o referință nouă sau NULL, cum cere `from_glib_full` pentru `Option`. Varianta din
    // gtk4-rs nu acceptă NULL, pe care GTK îl dă când accesibilitatea e oprită.
    let context: Option<gtk::ATContext> = unsafe { from_glib_full(gtk::ffi::gtk_accessible_get_at_context(window.to_glib_none().0)) };
    context.is_some_and(|context| context.type_().name() != "GtkTestATContext")
}

/// Un titlu e și un loc la care sare cititorul de ecran.
pub fn heading(text: &str, classes: &[&str]) -> gtk::Label {
    let label = label(text, classes);
    label.set_accessible_role(gtk::AccessibleRole::Heading);
    label
}

pub fn search_field(placeholder: &str) -> gtk::Entry {
    let entry = field(placeholder);
    entry.add_css_class("search");
    entry.set_primary_icon_name(Some("rm-search-symbolic"));
    entry.set_primary_icon_activatable(false);
    entry
}

pub fn remove_children(parent: &gtk::Box) {
    while let Some(child) = parent.first_child() {
        parent.remove(&child);
    }
}

/// Bandă cu iconiță, titlu, explicație și butoane. Coboară la loc când apare prima dată.
pub fn band(icon_name: &str, tone: &str, title: &str, text: &str, buttons: &[&gtk::Button]) -> gtk::Box {
    let band = row(12);
    band.set_hexpand(true);
    band.set_css_classes(&["band", tone]);
    band.append(&icon(icon_name, 16));
    let words = column(0);
    words.set_valign(gtk::Align::Center);
    words.set_hexpand(true);
    if text.is_empty() {
        words.append(&paragraph(title, &["t-ui"]));
    } else {
        words.append(&paragraph(title, &["t-sender"]));
        words.append(&paragraph(text, &["t-snippet"]));
    }
    // Lângă butoane, textul are cel puțin atât. În ferestre înguste, ele stau unul sub altul sau trec sub text.
    words.set_width_request(100);
    let line = adw::WrapBox::builder().child_spacing(12).line_spacing(6).wrap_policy(adw::WrapPolicy::Minimum).valign(gtk::Align::Center).hexpand(true).build();
    line.append(&words);
    if !buttons.is_empty() {
        let actions = adw::WrapBox::builder().child_spacing(4).line_spacing(4).valign(gtk::Align::Center).build();
        for button in buttons {
            actions.append(*button);
        }
        line.append(&actions);
    }
    band.append(&line);
    let arriving = row(0);
    arriving.append(&motion::arrive(&band, &format!("{title}\n{text}"), !tone.is_empty()));
    arriving
}

/// Element de meniu cu iconiță și scurtătură.
pub fn menu_action(icon_name: &str, text: &str, shortcut: &str) -> gtk::Button {
    let icon = Icon::new(icon_name, 16);
    let line = row(8);
    line.append(&icon);
    let title = label(text, &["t-ui"]);
    title.set_hexpand(true);
    title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    line.append(&title);
    line.append(&label(shortcut, &["t-meta", "ink-3"]));
    let item = menu_item(&line);
    motion::lively(&item, &icon);
    item
}

/// Schimbă explicația unei benzi și o spune.
pub fn set_band_text(band: &gtk::Box, text: &str) {
    let words = band.first_child().and_then(|rise| rise.first_child()).and_then(|band| band.last_child()).and_then(|line| line.first_child());
    if let Some(label) = words.and_then(|words| words.last_child()).and_downcast::<gtk::Label>() {
        label.set_text(text);
        say(band, text);
    }
}

/// Element de meniu dintre care unul e ales, cu bifă.
pub fn menu_choice(text: &str, chosen: bool) -> gtk::Button {
    let check = icon("check", 14);
    check.set_opacity(if chosen { 1.0 } else { 0.0 });
    let line = row(8);
    line.append(&check);
    line.append(&label(text, &["t-ui"]));
    let item = menu_item(&line);
    if chosen {
        item.update_property(&[gtk::accessible::Property::Description(tr!("Ales acum"))]);
    }
    item
}

/// Deschide un meniu creat pentru o singură folosire și îl eliberează la închidere.
pub fn popup_once(popover: &gtk::Popover) {
    let window = popover.root().and_downcast::<gtk::Window>();
    let before = window.as_ref().and_then(gtk::prelude::GtkWindowExt::focus).map(|w| w.downgrade());
    popover.connect_closed(move |popover| {
        // Întâi rulează acțiunea aleasă, apoi dispare meniul.
        let (popover, window, before) = (popover.clone(), window.clone(), before.clone());
        glib::idle_add_local_once(move || {
            let button = popover.parent();
            popover.unparent();
            // Cine folosește tastatura rămâne unde era, dacă acțiunea nu a mutat focusul. GTK îl
            // lasă pe butonul meniului, chiar dacă meniul s-a deschis cu o tastă.
            let now = window.as_ref().and_then(gtk::prelude::GtkWindowExt::focus);
            let lost = now.is_none() || now == button;
            match before.and_then(|w| w.upgrade()).filter(|w| w.is_mapped()) {
                Some(before) if lost => {
                    before.grab_focus();
                }
                // Cine a deschis meniul cu mouse-ul nu avea focus nicăieri; altfel Spațiu ar
                // apăsa butonul meniului în loc să deruleze mesajul.
                None if lost && now.is_some() => {
                    if let Some(window) = &window {
                        gtk::prelude::GtkWindowExt::set_focus(window, None::<&gtk::Widget>);
                    }
                }
                _ => {}
            }
        });
    });
    popover.popup();
}

/// Deschide un link în aplicația potrivită: browserul, sau fereastra de scriere.
pub fn open_link(widget: &impl IsA<gtk::Widget>, target: &str) {
    if target.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("mailto:")) {
        let _ = widget.activate_action("app.compose-to", Some(&target.to_variant()));
        return;
    }
    launch(widget, target);
}

pub fn open_file(window: &impl IsA<gtk::Window>, file: &gtk::gio::File) {
    launch(window.upcast_ref::<gtk::Window>(), &file.uri());
}

/// Nu `UriLauncher` sau `FileLauncher`: programul pornit ar moșteni variabilele făcute pentru WebKit.
fn launch(widget: &impl IsA<gtk::Widget>, uri: &str) {
    if crate::system::in_flatpak() {
        // GLib trece și singur prin portal, dar oprește programul când portalul răspunde cu o eroare.
        let (uri, display) = (uri.to_owned(), widget.display());
        glib::spawn_future_local(async move {
            if let Err(e) = super::attachments::open_by_portal(&uri, false, &display).await {
                eprintln!("deschiderea adresei: {e}");
            }
        });
        return;
    }
    let context = super::web_view::launch_context(&widget.display());
    gtk::gio::AppInfo::launch_default_for_uri_async(uri, Some(&context), gtk::gio::Cancellable::NONE, |result| {
        if let Err(e) = result {
            eprintln!("deschiderea adresei: {e}");
        }
    });
}

/// O culoare din temă, pentru locurile unde CSS nu ajunge (etichete de text).
pub fn theme_color(name: &str) -> gtk::gdk::RGBA {
    let dark = adw::StyleManager::default().is_dark();
    let value = match (name, dark) {
        ("accent-ink", true) => "#74b4ff",
        ("accent-ink", false) => "#0059c9",
        ("accent-soft", true) => "#16294a",
        ("accent-soft", false) => "#dfecfd",
        ("bg", true) => "#000000",
        ("bg", false) => "#ffffff",
        ("card", true) => "#0f0f11",
        ("card", false) => "#ffffff",
        ("card-line", true) => "#29292e",
        ("card-line", false) => "#dfdfe4",
        (_, true) => "#f3f3f5",
        (_, false) => "#1b1b1e",
    };
    gtk::gdk::RGBA::parse(value).unwrap_or(gtk::gdk::RGBA::BLACK)
}
