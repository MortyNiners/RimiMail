//! Atașamentele primite: cardurile de sub mesaj, deschiderea și salvarea fișierelor.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use super::glass::{Dye, GlassButton, Optics};
use super::reader::Ask;
use super::widgets;
use crate::model::Part;
use crate::{system, text};

/// Un mesaj poate declara mii de părți; fiecare card e făcut din mai multe widgeturi.
const MAX_CARDS: usize = 60;

// --- cardul, același la scriere și la citire ---

pub struct Card {
    pub widget: gtk::Box,
    pub open: gtk::Button,
    /// Iconița, sau rotița cât timp se descarcă.
    face: gtk::Stack,
}

impl Card {
    /// `corner`: butonul din colțul cardului.
    pub fn new(name: &str, size: &str, missing: bool, corner: &gtk::Button) -> Self {
        let kind = extension(name).to_uppercase();
        let picture = matches!(kind.as_str(), "PNG" | "JPG" | "JPEG" | "GIF" | "WEBP" | "HEIC");
        let icon = widgets::icon(if picture { "image" } else { "file-text" }, 28);
        let wait = adw::Spinner::new();
        wait.set_size_request(24, 24);
        wait.set_halign(gtk::Align::Center);
        wait.set_valign(gtk::Align::Center);
        let face = gtk::Stack::builder().vexpand(true).build();
        face.add_named(&icon, Some("icon"));
        face.add_named(&wait, Some("wait"));
        let title = trf!("Deschide {name}", name = name);
        let open = gtk::Button::builder()
            .child(&face)
            .css_classes(["rm", "thumb"])
            .tooltip_text(&title)
            .margin_top(6)
            .margin_end(6)
            .vexpand(false)
            .build();
        open.update_property(&[gtk::accessible::Property::Label(&trf!("{first}, {second}", first = title, second = size))]);
        corner.set_halign(gtk::Align::End);
        corner.set_valign(gtk::Align::Start);
        let overlay = gtk::Overlay::builder().child(&open).build();
        overlay.add_overlay(corner);
        if !kind.is_empty() && kind.len() <= 5 {
            let tag = widgets::label(&kind, &["thumb-type", "t-meta"]);
            tag.set_halign(gtk::Align::Start);
            tag.set_valign(gtk::Align::End);
            tag.set_margin_start(6);
            tag.set_margin_bottom(6);
            tag.set_can_target(false);
            overlay.add_overlay(&tag);
        }
        let widget = widgets::column(4);
        widget.set_width_request(102);
        widget.append(&overlay);
        let title = widgets::label(name, &["t-meta"]);
        title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        title.set_max_width_chars(12);
        widget.append(&title);
        widget.append(&widgets::label(size, &["t-meta", if missing { "tone-danger" } else { "ink-3" }]));
        Self { widget, open, face }
    }

    fn set_busy(&self, busy: bool) {
        self.face.set_visible_child_name(if busy { "wait" } else { "icon" });
        self.open.set_sensitive(!busy);
    }
}

fn extension(name: &str) -> String {
    Path::new(name).extension().map_or_else(String::new, |e| e.to_string_lossy().to_lowercase())
}

// --- atașamentele mesajului deschis ---

pub struct Attachments {
    pub widget: gtk::Box,
    title: gtk::Label,
    wait: adw::Spinner,
    save_all: gtk::Button,
    all_parts: gtk::Button,
    bands: gtk::Box,
    cards: adw::WrapBox,
    shown: RefCell<Vec<(usize, Card, gtk::Button)>>,
    /// Toate atașamentele arătate, și cele peste `MAX_CARDS`; gol când pot exista și altele.
    indexes: RefCell<Vec<usize>>,
    count: Cell<usize>,
    ask: Box<dyn Fn(Ask)>,
}

impl Attachments {
    pub fn new(ask: impl Fn(Ask) + Clone + 'static) -> Rc<Self> {
        let title = widgets::label("", &["t-sender"]);
        let wait = adw::Spinner::new();
        wait.set_size_request(16, 16);
        wait.set_visible(false);
        let save_all = widgets::button(tr!("Salvează toate"), Some("download"), "ghost");
        let click = ask.clone();
        save_all.connect_clicked(move |_| click(Ask::SaveAll));
        let head = widgets::row(8);
        head.set_height_request(28);
        for part in [title.upcast_ref::<gtk::Widget>(), wait.upcast_ref(), widgets::spacer().upcast_ref(), save_all.upcast_ref()] {
            head.append(part);
        }
        let bands = widgets::column(8);
        bands.set_visible(false);
        let cards = adw::WrapBox::builder().child_spacing(12).line_spacing(12).build();
        let all_parts = widgets::button(tr!("Arată toate atașamentele"), None, "");
        all_parts.set_halign(gtk::Align::Start);
        let click = ask.clone();
        all_parts.connect_clicked(move |_| click(Ask::AllParts));
        let widget = widgets::column(8);
        widget.add_css_class("attachments");
        widget.append(&head);
        widget.append(&bands);
        widget.append(&cards);
        widget.append(&all_parts);
        widget.set_visible(false);
        Rc::new(Self {
            widget, title, wait, save_all, all_parts, bands, cards,
            shown: RefCell::default(), indexes: RefCell::default(), count: Cell::default(), ask: Box::new(ask),
        })
    }

    /// `partial`: mesajul e descărcat doar în parte, deci pot exista și altele.
    pub fn show(self: &Rc<Self>, parts: &[&Part], partial: bool) {
        while let Some(child) = self.cards.first_child() {
            self.cards.remove(&child);
        }
        self.clear_error();
        self.wait.set_visible(false);
        self.count.set(parts.len());
        self.indexes.replace(if partial { Vec::new() } else { parts.iter().map(|p| p.index).collect() });
        let last = parts.len().saturating_sub(1);
        // Dintr-un mesaj întrerupt, mărimea ultimului e doar o estimare.
        let size = |i: usize, bytes: u64| if partial && i == last { format!("~{}", text::size(bytes)) } else { text::size(bytes) };
        let shown = parts.iter().enumerate().take(MAX_CARDS).map(|(i, part)| {
            let name = match text::header_line(&part.name, 200) {
                name if name.is_empty() => tr!("Atașament").to_owned(),
                name => name,
            };
            let save: gtk::Button = GlassButton::new(Optics::CAPSULE, Dye::Clear, &widgets::icon("download", 14)).upcast();
            save.set_css_classes(&["rm", "thumb-save"]);
            save.set_tooltip_text(Some(&trf!("Salvează {name}", name = name)));
            let card = Card::new(&name, &size(i, part.size), false, &save);
            let index = part.index;
            for (button, what) in [(&card.open, Ask::OpenPart(index)), (&save, Ask::SavePart(index))] {
                button.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| (this.ask)(what)));
            }
            self.cards.append(&card.widget);
            (index, card, save)
        });
        let shown: Vec<_> = shown.collect();
        self.cards.set_visible(!shown.is_empty());
        self.shown.replace(shown);
        let size = size(last, parts.iter().map(|p| p.size).sum());
        self.title.set_text(&summary(parts.len(), &size));
        self.save_all.set_visible(parts.len() > 1);
        self.save_all.set_sensitive(true);
        self.all_parts.set_visible(partial);
        self.all_parts.set_sensitive(true);
        self.widget.set_visible(partial || !parts.is_empty());
    }

    /// Lista întreagă e deja pe drum (sau nu mai vine): nu se mai cere încă o dată.
    pub fn wait_rest(&self, coming: bool) {
        self.wait.set_visible(coming);
        self.all_parts.set_visible(!coming && self.indexes.borrow().is_empty());
    }

    /// Cât se descarcă un atașament (sau toate, la None), butoanele lui nu mai cer încă o dată.
    pub fn set_busy(&self, index: Option<usize>, busy: bool) {
        if busy {
            self.clear_error();
        }
        for (at, card, save) in &*self.shown.borrow() {
            if index.is_none_or(|i| i == *at) {
                card.set_busy(busy);
                save.set_sensitive(!busy);
            }
        }
        if index.is_none() {
            self.wait.set_visible(busy);
            self.save_all.set_sensitive(!busy);
            self.all_parts.set_sensitive(!busy);
        }
    }

    pub fn show_error(&self, error: &str) {
        self.clear_error();
        let band = widgets::band("triangle-alert", "danger", tr!("Atașamentul nu s-a putut descărca"), error, &[]);
        self.bands.append(&band);
        self.bands.set_visible(true);
    }

    fn clear_error(&self) {
        widgets::remove_children(&self.bands);
        self.bands.set_visible(false);
    }

    /// Ce cere „Salvează toate”; gol înseamnă toate, în afară de imaginile din text.
    pub fn indexes(&self) -> Vec<usize> {
        self.indexes.borrow().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.count.get() == 0
    }
}

/// Ce scrie deasupra cardurilor: câte sunt și cât ocupă împreună.
fn summary(count: usize, size: &str) -> String {
    match count {
        0 => tr!("Mesajul e mare și s-a descărcat doar în parte").to_owned(),
        n if n > MAX_CARDS => {
            // traducere: „80 de atașamente, 12 MB. Apar primele 60.”
            trf!("{count}, {size}. Apar primele {shown}.", count = text::attachments(n), size = size, shown = MAX_CARDS)
        }
        n => trf!("{first}, {second}", first = text::attachments(n), second = size),
    }
}

// --- deschidere ---

/// Tipuri care pot rula cod sau pot arăta o pagină falsă ca și cum ar fi de pe calculator.
const RISKY: &[&str] = &[
    "desktop", "directory", "service", "sh", "bash", "zsh", "fish", "csh", "ksh", "command", "run", "bin", "elf", "so",
    "appimage", "deb", "rpm", "flatpak", "flatpakref", "flatpakrepo", "snap", "apk", "exe", "com", "scr", "pif",
    "cpl", "msi", "msp", "msix", "appx", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "vb", "wsf", "wsh", "hta", "reg", "inf", "dll",
    "sys", "lnk", "url", "website", "webloc", "scf", "js", "jse", "mjs", "cjs", "jar", "jnlp", "class", "py", "pyc", "pyw", "pyz", "pl",
    "rb", "php", "lua", "tcl", "awk", "html", "htm", "xhtml", "xht", "shtml", "mht", "mhtml", "svg", "svgz", "xsl",
    "xslt", "iso", "img", "vhd", "vhdx", "dmg", "pkg",
    // Extensii care se instalează în alte programe.
    "mcpb", "dxt", "skill", "xpi", "crx", "vsix", "oxt",
];

const RISKY_TYPES: &[&str] = &[
    "application/x-executable", "application/x-pie-executable", "application/x-sharedlib", "application/x-desktop",
    "application/x-shellscript", "application/x-perl", "text/x-python", "application/x-ruby", "application/x-php",
    "application/javascript", "text/javascript", "application/x-java-archive", "application/java-archive",
    "application/x-java", "application/x-ms-dos-executable", "application/vnd.microsoft.portable-executable",
    "application/x-msdownload", "application/x-msi", "application/x-bat", "application/x-ms-shortcut",
    "application/x-mswinurl", "application/vnd.debian.binary-package", "application/x-deb", "application/x-rpm",
    "application/vnd.appimage", "application/x-iso9660-appimage", "application/vnd.flatpak",
    "application/vnd.flatpak.ref", "application/vnd.snap", "text/html", "application/xhtml+xml", "image/svg+xml",
    "application/vnd.anthropic.mcpb", "application/vnd.anthropic.skill", "application/x-raw-disk-image",
    "application/x-raw-disk-image-xz-compressed",
];

/// Extensia spune ce se vede, iar primii octeți ce e de fapt fișierul.
fn risky(name: &str, start: &[u8]) -> bool {
    // „factura.exe.” și „factura.exe ” se deschid pe unele sisteme tot ca exe.
    let name = name.trim_end_matches(['.', ' ']);
    if RISKY.contains(&extension(name).as_str()) || start.starts_with(b"#!") || start.starts_with(b"\x7fELF") || start.starts_with(b"MZ") {
        return true;
    }
    let types = [gio::content_type_guess(Some(name), Some(start)).0, gio::content_type_guess(None::<&str>, Some(start)).0];
    types.iter().any(|found| RISKY_TYPES.iter().any(|bad| gio::content_type_is_a(found, bad)))
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| tr!("fișier" => "atașament").to_owned(), |n| text::header_line(&n.to_string_lossy(), 200))
}

/// Deschide un atașament descărcat. Ce poate rula programe se poate doar salva.
pub fn open(parent: &impl IsA<gtk::Window>, path: impl Into<PathBuf>) {
    let (parent, path) = (parent.upcast_ref::<gtk::Window>(), path.into());
    let name = file_name(&path);
    let start = std::fs::File::open(&path).and_then(|file| {
        let mut start = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(file, 4096), &mut start)?;
        Ok(start)
    });
    let start = match start {
        Ok(start) => start,
        Err(e) => return tell(parent, &trf!("„{name}” nu se poate citi", name = name), &e.to_string()),
    };
    if !risky(&name, &start) {
        return launch(parent, path, false);
    }
    let alert = adw::AlertDialog::new(
        Some(tr!("Fișierul se poate doar salva")),
        Some(&trf!("„{name}” poate rula programe sau arăta o pagină falsă, așa că RimiMail nu îl deschide. Salvează-l doar dacă ai încredere în cine l-a trimis.", name = name)),
    );
    offer_save(&alert, parent, path);
}

fn offer_save(alert: &adw::AlertDialog, parent: &gtk::Window, path: PathBuf) {
    alert.add_responses(&[("cancel", tr!("Renunță")), ("save", tr!("Salvează…"))]);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    alert.connect_response(Some("save"), glib::clone!(#[weak] parent, move |_, _| save(&parent, vec![path.clone()])));
    alert.present(Some(parent));
}

pub fn tell(parent: &gtk::Window, title: &str, detail: &str) {
    let alert = adw::AlertDialog::new(Some(title), Some(detail));
    alert.add_response("ok", tr!("Am înțeles"));
    alert.present(Some(parent));
}

/// Aplicația implicită. Un XML poate conține cod pe care browserul l-ar rula, iar tipurile de XML
/// sunt prea multe pentru o listă, deci browserul e înlocuit cu editorul de text.
fn app_for(kind: &str) -> Option<gio::AppInfo> {
    let app = gio::AppInfo::default_for_type(kind, false)?;
    if !gio::content_type_is_a(kind, "application/xml") || !is_browser(&app) {
        return Some(app);
    }
    gio::AppInfo::default_for_type("text/plain", false).filter(|app| !is_browser(app))
}

fn is_browser(app: &gio::AppInfo) -> bool {
    app.supported_types().iter().any(|t| t == "x-scheme-handler/https")
}

/// Aplicația potrivită; pentru `web`, browserul implicit, chiar dacă fișierele html se deschid
/// de obicei într-un editor.
pub fn launch(parent: &gtk::Window, path: PathBuf, web: bool) {
    let none = move |parent: &gtk::Window, path: PathBuf| {
        let name = file_name(&path);
        if web {
            return tell(parent, tr!("Nu găsesc niciun browser"), tr!("Alege un browser implicit în setările sistemului."));
        }
        let alert = adw::AlertDialog::new(
            Some(tr!("Nicio aplicație nu deschide acest fișier")),
            Some(&trf!("„{name}” se poate salva și deschide mai târziu.", name = name)),
        );
        offer_save(&alert, parent, path);
    };
    let kind = gio::content_type_guess(Some(&path), None::<&[u8]>).0;
    if system::in_flatpak() {
        // Un XML ar putea ajunge în browser, deci aplicația o alege utilizatorul.
        let ask = !web && gio::content_type_is_a(&kind, "application/xml");
        return start_by_portal(parent, path, ask, none);
    }
    let app = if web { gio::AppInfo::default_for_uri_scheme("https") } else { app_for(&kind) };
    match app {
        Some(app) => start(parent, &app, path),
        None => none(parent, path),
    }
}

/// Din Flatpak nu se văd aplicațiile sistemului; alege portalul. `none`: ce se face când nu poate.
fn start_by_portal(parent: &gtk::Window, path: PathBuf, ask: bool, none: impl FnOnce(&gtk::Window, PathBuf) + 'static) {
    glib::spawn_future_local(glib::clone!(#[weak] parent, async move {
        if let Err(e) = open_by_portal(&gio::File::for_path(&path).uri(), ask, &WidgetExt::display(&parent)).await {
            eprintln!("deschiderea fișierului: {e}");
            none(&parent, path);
        }
    }));
}

/// Un eveniment se deschide doar într-un calendar: când nu e niciunul, sistemul ar alege editorul de text.
pub fn open_calendar(parent: &gtk::Window, path: PathBuf) {
    let none = |parent: &gtk::Window, path| {
        let alert = adw::AlertDialog::new(Some(tr!("Nicio aplicație de calendar")), Some(tr!("Evenimentul se poate salva și deschide mai târziu.")));
        offer_save(&alert, parent, path);
    };
    open_only(parent, path, "text/calendar", none);
}

/// Deschide doar cu o aplicație făcută pentru `kind`, nu cu una pentru ceva mai general, cum ar alege sistemul.
/// `none`: ce se face când nu e niciuna.
pub fn open_only(parent: &gtk::Window, path: PathBuf, kind: &str, none: impl FnOnce(&gtk::Window, PathBuf) + 'static) {
    if system::in_flatpak() {
        return start_by_portal(parent, path, false, none);
    }
    let known = gio::AppInfo::recommended_for_type(kind);
    let usual = gio::AppInfo::default_for_type(kind, false);
    let app = known.iter().find(|app| usual.as_ref().is_some_and(|usual| usual.equal(*app))).or(known.first());
    match app {
        Some(app) => start(parent, app, path),
        None => none(parent, path),
    }
}

fn start(parent: &gtk::Window, app: &gio::AppInfo, path: PathBuf) {
    // Aplicațiile snap nu văd dosarele ascunse, deci nici ~/.cache. Portalul le dă acces la fișier.
    let snap = app.commandline().is_some_and(|c| c.to_string_lossy().contains("/snap/bin/"));
    glib::spawn_future_local(glib::clone!(#[weak] parent, #[strong] app, async move {
        let uri = gio::File::for_path(&path).uri();
        if snap && open_by_portal(&uri, false, &WidgetExt::display(&parent)).await.is_ok() {
            return;
        }
        let context = super::web_view::launch_context(&WidgetExt::display(&parent));
        if let Err(e) = app.launch_uris_future(&[&uri], Some(&context)).await {
            tell(&parent, &trf!("„{name}” nu s-a putut deschide", name = file_name(&path)), e.message());
        }
    }));
}

/// Un fișier (portalul îl primește deschis) sau o adresă. `ask`: utilizatorul alege aplicația, chiar dacă
/// există una obișnuită.
pub async fn open_by_portal(uri: &str, ask: bool, display: &gdk::Display) -> Result<(), glib::Error> {
    let failed = |e: std::io::Error| glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string());
    let bus = gio::bus_get_future(gio::BusType::Session).await?;
    let files = gio::UnixFDList::new();
    let (method, target) = match gio::File::for_uri(uri).path() {
        Some(path) => ("OpenFile", glib::variant::Handle(files.append(std::fs::File::open(path).map_err(failed)?)?).to_variant()),
        None => ("OpenURI", uri.to_variant()),
    };
    let options = glib::VariantDict::new(None);
    options.insert("ask", ask);
    // Fără el, pe Wayland aplicația deschisă rămâne în spatele ferestrei noastre.
    if let Some(token) = display.app_launch_context().startup_notify_id(None::<&gio::AppInfo>, &[]) {
        options.insert("activation_token", token.as_str());
    }
    let arguments = glib::Variant::tuple_from_iter(["".to_variant(), target, options.end()]);
    bus.call_with_unix_fd_list_future(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.OpenURI",
        method,
        Some(&arguments),
        None,
        gio::DBusCallFlags::NONE,
        10_000,
        Some(&files),
    )
    .await
    .map(|_| ())
}

// --- salvare ---

type OnFolder = dyn Fn(&Path);

#[derive(Default)]
struct Places {
    /// Ultimul dosar ales; la început, Descărcări.
    last: Option<PathBuf>,
    chosen: Option<Box<OnFolder>>,
}

thread_local! {
    static PLACES: RefCell<Places> = RefCell::default();
}

/// `chosen` rulează când utilizatorul salvează în alt dosar.
pub fn save_in(last: Option<PathBuf>, chosen: impl Fn(&Path) + 'static) {
    PLACES.set(Places { last, chosen: Some(Box::new(chosen)) });
}

fn last_folder() -> Option<gio::File> {
    // Portalul își amintește singur, iar dosarele date de el nu au cale adevărată.
    if system::in_flatpak() {
        return None;
    }
    let known = PLACES.with_borrow(|p| p.last.clone()).filter(|folder| folder.is_dir());
    known.or_else(|| glib::user_special_dir(glib::UserDirectory::Downloads)).map(gio::File::for_path)
}

fn remember(folder: Option<gio::File>) {
    if system::in_flatpak() {
        return;
    }
    let Some(folder) = folder.and_then(|f| f.path()) else { return };
    let changed = PLACES.with_borrow_mut(|p| p.last.replace(folder.clone()).as_ref() != Some(&folder));
    PLACES.with_borrow(|p| {
        if let Some(chosen) = p.chosen.as_ref().filter(|_| changed) {
            chosen(&folder);
        }
    });
}

/// Întreabă unde se salvează: numele pentru un fișier, dosarul pentru mai multe.
pub fn save(parent: &impl IsA<gtk::Window>, paths: Vec<PathBuf>) {
    save_as(parent, paths, tr!("Salvează atașamentul"));
}

/// `title`: ce scrie pe dialogul pentru un singur fișier.
pub fn save_as(parent: &impl IsA<gtk::Window>, paths: Vec<PathBuf>, title: &'static str) {
    let parent = parent.upcast_ref::<gtk::Window>();
    if paths.is_empty() {
        return;
    }
    glib::spawn_future_local(glib::clone!(#[weak] parent, async move {
        let dialog = gtk::FileDialog::builder().modal(true).accept_label(tr!("Salvează")).build();
        dialog.set_initial_folder(last_folder().as_ref());
        // Dialogul închis fără o alegere întoarce tot o eroare; nu e nimic de spus.
        let result = if let [path] = paths.as_slice() {
            dialog.set_title(title);
            dialog.set_initial_name(Some(&file_name(path)));
            let Ok(target) = dialog.save_future(Some(&parent)).await else { return };
            remember(target.parent());
            copy(path, &target, true).await
        } else {
            dialog.set_title(tr!("Alege dosarul pentru atașamente"));
            let Ok(folder) = dialog.select_folder_future(Some(&parent)).await else { return };
            remember(Some(folder.clone()));
            copy_all(&paths, &folder).await
        };
        if let Err(e) = result {
            tell(&parent, tr!("Salvarea nu a reușit"), e.message());
        }
    }));
}

/// Copia primește drepturile obișnuite ale unui fișier nou, nu pe cele din cache.
async fn copy(from: &Path, to: &gio::File, replace: bool) -> Result<(), glib::Error> {
    let mut flags = gio::FileCopyFlags::TARGET_DEFAULT_PERMS;
    if replace {
        flags |= gio::FileCopyFlags::OVERWRITE;
    }
    let (copied, _) = gio::File::for_path(from).copy_future(to, flags, glib::Priority::DEFAULT);
    copied.await
}

/// Un fișier existent nu se înlocuiește niciodată: al doilea devine „nume (2).pdf”.
async fn copy_all(paths: &[PathBuf], folder: &gio::File) -> Result<(), glib::Error> {
    for path in paths {
        let name = path.file_name().map_or_else(|| tr!("fișier" => "atașament").to_owned(), |n| n.to_string_lossy().into_owned());
        let mut n = 1;
        loop {
            match copy(path, &folder.child(numbered(&name, n)), false).await {
                Err(e) if e.matches(gio::IOErrorEnum::Exists) && n < 1000 => n += 1,
                other => break other?,
            }
        }
    }
    Ok(())
}

fn numbered(name: &str, n: usize) -> String {
    if n == 1 {
        return name.to_owned();
    }
    match name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
        Some((stem, kind)) => format!("{stem} ({n}).{kind}"),
        None => format!("{name} ({n})"),
    }
}

// --- fișiere păstrate pentru o ciornă ---

/// Atașamentele redirecționate se mută din cache, golit la fiecare pornire, lângă baza de date:
/// ciorna trebuie să le găsească și mâine.
pub fn kept_folder() -> PathBuf {
    glib::user_data_dir().join("rimimail/forwarded")
}

pub fn keep(base: &Path, paths: Vec<PathBuf>) -> std::io::Result<Vec<PathBuf>> {
    use std::os::unix::fs::DirBuilderExt;
    if paths.is_empty() {
        return Ok(paths);
    }
    let folder = base.join(glib::uuid_string_random());
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    let move_one = |path: PathBuf| {
        let target = folder.join(path.file_name().unwrap_or(tr!("fișier" => "atașament").as_ref()));
        // Pe alt disc nu se poate muta, doar copia.
        if std::fs::rename(&path, &target).is_err() {
            std::fs::copy(&path, &target)?;
            let _ = std::fs::remove_file(&path);
        }
        Ok(target)
    };
    let kept = paths.into_iter().map(move_one).collect::<std::io::Result<Vec<_>>>();
    if kept.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    kept
}

/// Șterge fișierele păstrate de `keep`; pe cele alese de utilizator nu le atinge.
pub fn forget(base: &Path, paths: &[PathBuf]) {
    for path in paths {
        let own = path.parent().filter(|folder| folder.parent() == Some(base));
        if let Some(folder) = own {
            let _ = std::fs::remove_file(path);
            // Rămâne dacă mai are fișiere.
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// La pornire: șterge ce a rămas după o oprire bruscă sau după un cont șters. `used`: fișierele
/// tuturor ciornelor.
pub fn tidy(base: &Path, used: &[PathBuf]) {
    let Ok(folders) = std::fs::read_dir(base) else { return };
    for folder in folders.flatten().map(|f| f.path()) {
        if !used.iter().any(|file| file.starts_with(&folder)) {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_never_opened() {
        for name in ["a.desktop", "factura.pdf.exe", "Poza.SVG", "x.html", "x.AppImage", "rulează.sh", "a.exe.", "a.js ", "b.jar", "unealtă.skill", "x.mcpb", "disc.img.xz"] {
            assert!(risky(name, b""), "{name}");
        }
        for name in ["factura.pdf", "poza.jpg", "note.txt", "tabel.xlsx", "arhivă.zip", "fără extensie"] {
            assert!(!risky(name, b""), "{name}");
        }
        // Numele poate minți; conținutul nu.
        assert!(risky("factura.pdf", b"\x7fELF\x02\x01\x01"));
        assert!(risky("factura.pdf", b"MZ\x90\0\x03"));
        assert!(risky("poza.jpg", b"#!/bin/sh\nrm -rf ~\n"));
        assert!(risky("poza.jpg", b"[Desktop Entry]\nExec=sh\n"));
        assert!(risky("factura.pdf", b"<!DOCTYPE html><html><script>"));
        assert!(!risky("factura.pdf", b"%PDF-1.7\n"));
        assert!(!risky("note.txt", "Bună ziua".as_bytes()));
    }

    /// Rezultatul depinde de aplicațiile calculatorului; fără browser nu are ce să verifice.
    #[test]
    fn xml_never_reaches_a_browser() {
        for name in ["factura.xml", "a.rss", "a.gpx", "a.kml", "a.ui", "a.xsd", "a.docbook", "a.fodg", "a.mml"] {
            let kind = gio::content_type_guess(Some(name), None::<&[u8]>).0;
            assert!(!app_for(&kind).is_some_and(|app| is_browser(&app)), "{name} ({kind})");
        }
        for name in ["a.pdf", "a.png", "a.docx", "a.txt"] {
            let kind = gio::content_type_guess(Some(name), None::<&[u8]>).0;
            let id = |app: Option<gio::AppInfo>| app.and_then(|a| a.id());
            assert_eq!(id(app_for(&kind)), id(gio::AppInfo::default_for_type(&kind, false)), "{name}");
        }
    }

    #[test]
    fn the_title_says_how_many_and_how_large() {
        assert_eq!(summary(0, "0 B"), "Mesajul e mare și s-a descărcat doar în parte");
        assert_eq!(summary(1, "184 KB"), "1 atașament, 184 KB");
        assert_eq!(summary(2, "2,1 MB"), "2 atașamente, 2,1 MB");
        assert_eq!(summary(19, "~2,1 MB"), "19 atașamente, ~2,1 MB");
        assert_eq!(summary(20, "2,1 MB"), "20 de atașamente, 2,1 MB");
        assert_eq!(summary(60, "2,1 MB"), "60 de atașamente, 2,1 MB");
        assert_eq!(summary(101, "2,1 MB"), "101 atașamente, 2,1 MB. Apar primele 60.");
        assert_eq!(summary(1200, "2,1 MB"), "1.200 de atașamente, 2,1 MB. Apar primele 60.");
    }

    #[test]
    fn names_that_exist_get_a_number() {
        assert_eq!(numbered("a.pdf", 1), "a.pdf");
        assert_eq!(numbered("raport.final.pdf", 2), "raport.final (2).pdf");
        assert_eq!(numbered("citește", 3), "citește (3)");
        assert_eq!(numbered(".ascuns", 2), ".ascuns (2)");
    }

    #[test]
    fn forwarded_files_are_kept_and_forgotten() {
        let base = std::env::temp_dir().join(format!("rimimail-keep-{}", glib::uuid_string_random()));
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let (a, b, own) = (cache.join("a.txt"), cache.join("b.txt"), base.join("al-meu.txt"));
        for file in [&a, &b, &own] {
            std::fs::write(file, "x").unwrap();
        }
        let store = base.join("forwarded");
        let kept = keep(&store, vec![a.clone(), b]).unwrap();
        assert!(!a.exists() && kept.iter().all(|p| p.exists()));
        assert_eq!(kept[0].file_name(), a.file_name());
        forget(&store, &[own.clone(), kept[0].clone()]);
        assert!(own.exists() && !kept[0].exists() && kept[1].exists());
        forget(&store, &kept);
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), 0);
        assert!(keep(&store, vec![cache.join("lipsă")]).is_err());
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), 0);

        std::fs::write(&a, "x").unwrap();
        let used = keep(&store, vec![a.clone()]).unwrap();
        std::fs::write(&a, "x").unwrap();
        let left = keep(&store, vec![a]).unwrap();
        tidy(&store, &[own, used[0].clone()]);
        assert!(used[0].exists() && !left[0].exists());
        tidy(&base.join("lipsă"), &[]);
        std::fs::remove_dir_all(base).unwrap();
    }
}
