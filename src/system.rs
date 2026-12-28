//! Legătura cu sistemul: notificări, pornire automată, intrarea din meniul de aplicații,
//! numărul de pe iconiță, trezirea din somn și schimbarea rețelei.

use std::path::{Path, PathBuf};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::APP_ID;

/// Pornit din Flatpak? De acolo multe se cer sistemului prin portaluri, iar fișierele lui nu se văd.
pub fn in_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}

// --- notificări ---

/// O notificare de mesaj; cine o cheamă îi spune ce deschide. Rămâne în lista din bara de sus
/// până e văzută sau retrasă.
pub fn notification(title: &str, body: &str) -> gio::Notification {
    let notification = gio::Notification::new(title);
    if !body.is_empty() {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        notification.set_body(Some(&body_for(&desktop, in_flatpak(), body)));
    }
    notification.set_category(Some("email.arrived"));
    notification
}

/// În GNOME și în Flatpak textul se arată așa cum e. Pe drumul celorlalte medii GLib îl trimite
/// neschimbat unde se citește ca marcaj, deci un expeditor ar putea pune acolo legături.
fn body_for(desktop: &str, flatpak: bool, body: &str) -> String {
    let plain = flatpak || desktop.split(':').any(|name| name == "GNOME");
    if plain { body.to_owned() } else { glib::markup_escape_text(body).into() }
}

/// GNOME are un comutator pentru fiecare aplicație; oprit, notificările se pierd în tăcere.
/// Din Flatpak nu se poate afla.
pub fn notifications_blocked() -> bool {
    if in_flatpak() {
        return false;
    }
    const SCHEMA: &str = "org.gnome.desktop.notifications.application";
    let known = gio::SettingsSchemaSource::default().is_some_and(|source| source.lookup(SCHEMA, true).is_some());
    known && !gio::Settings::with_path(SCHEMA, &format!("/org/gnome/desktop/notifications/application/{}/", policy_id(APP_ID))).boolean("enable")
}

/// Numele sub care ține GNOME setările unei aplicații.
fn policy_id(app: &str) -> String {
    let mut id = String::new();
    for c in app.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '-' {
            id.push(c);
        } else if !id.ends_with('-') {
            id.push('-');
        }
    }
    id
}

/// Pagina cu notificările aplicațiilor din Setările GNOME.
pub fn open_notification_settings(context: &impl IsA<gio::AppLaunchContext>) -> Result<(), glib::Error> {
    let line = "gnome-control-center notifications";
    gio::AppInfo::create_from_commandline(line, None, gio::AppInfoCreateFlags::SUPPORTS_STARTUP_NOTIFICATION)?.launch(&[], Some(context))
}

// --- numărul de pe iconiță ---

/// Dock-ul din Ubuntu (și altele) arată numărul primit prin acest semnal; celelalte îl ignoră.
pub fn set_badge(app: &impl IsA<gio::Application>, unread: u32) {
    let Some(bus) = app.dbus_connection() else { return };
    let body = badge(unread);
    let result = bus.emit_signal(None, "/io/github/mortyniners/RimiMail", "com.canonical.Unity.LauncherEntry", "Update", Some(&body));
    if let Err(e) = result {
        eprintln!("numărul de pe iconiță: {e}");
    }
}

/// Semnătura cerută e (sa{sv}); un tuplu Rust ar împacheta dicționarul încă o dată.
fn badge(unread: u32) -> glib::Variant {
    let details = glib::VariantDict::new(None);
    details.insert("count", i64::from(unread));
    details.insert("count-visible", unread > 0);
    glib::Variant::tuple_from_iter([format!("application://{APP_ID}.desktop").to_variant(), details.end()])
}

// --- somn și rețea ---

/// Cheamă `changed` când calculatorul se trezește sau se schimbă rețeaua: conexiunile
/// vechi par încă vii, dar nu mai răspund.
pub fn watch_connectivity(changed: impl Fn() + 'static) {
    let changed = std::rc::Rc::new(changed);
    let monitor = gio::NetworkMonitor::default();
    let was = std::cell::Cell::new(monitor.is_network_available());
    let on_network = changed.clone();
    monitor.connect_network_changed(move |_, available| {
        // Semnalul vine și pentru schimbări mărunte; contează doar revenirea.
        if available && !was.replace(available) {
            on_network();
        } else {
            was.set(available);
        }
    });
    // Monitorul trăiește cât aplicația.
    std::mem::forget(monitor);

    gio::bus_get(gio::BusType::System, gio::Cancellable::NONE, move |bus| {
        let Ok(bus) = bus else { return };
        #[allow(deprecated)] // varianta nouă cere păstrarea abonamentului; aici durează cât aplicația
        bus.signal_subscribe(
            Some("org.freedesktop.login1"),
            Some("org.freedesktop.login1.Manager"),
            Some("PrepareForSleep"),
            Some("/org/freedesktop/login1"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_, _, _, _, _, body| {
                let sleeping = body.child_value(0).get::<bool>().unwrap_or(true);
                if !sleeping {
                    changed();
                }
            },
        );
        std::mem::forget(bus);
    });
}

// --- fișiere de integrare ---

/// Programul de acum. Dacă fișierul a fost înlocuit cât timp rulăm, nucleul adaugă „ (deleted)”.
pub fn program() -> std::io::Result<PathBuf> {
    let path = std::env::current_exe()?;
    if path.exists() {
        return Ok(path);
    }
    let path = without_deleted(&path);
    if path.exists() { Ok(path) } else { Err(std::io::ErrorKind::NotFound.into()) }
}

fn without_deleted(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_suffix(" (deleted)").unwrap_or(&text))
}

/// Ghilimelele din linia de comandă, apoi încă un rând de `\`, cerut de formatul fișierului.
fn quoted(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`");
    format!("\"{text}\"").replace('\\', "\\\\")
}

/// În fișierele .desktop `%` se dublează, dar GLib caută programul înainte să citească `%%`;
/// prin `env` numele căutat rămâne simplu.
fn desktop_exec(path: &Path) -> String {
    let text = quoted(path);
    if text.contains('%') { format!("env {}", text.replace('%', "%%")) } else { text }
}

fn autostart_path() -> PathBuf {
    glib::user_config_dir().join(format!("autostart/{APP_ID}.desktop"))
}

pub fn autostart() -> bool {
    autostart_path().exists()
}

/// Pornirea odată cu sesiunea, fără fereastră.
pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let path = autostart_path();
    if !on {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let program = program()?;
    std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    std::fs::write(path, autostart_entry(&program))
}

/// Din Flatpak fișierul adevărat îl scrie portalul, dacă utilizatorul și sistemul sunt de acord.
/// Al nostru, din dosarul aplicației, doar ține minte răspunsul: portalul nu poate fi întrebat mai târziu.
/// `reason`: ce vede utilizatorul dacă e întrebat.
pub async fn ask_autostart(on: bool, reason: &str) -> Result<(), glib::Error> {
    let bus = gio::bus_get_future(gio::BusType::Session).await?;
    let granted = portal_autostart(&bus, on, reason).await?;
    set_autostart(granted).map_err(|e| glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string()))
}

async fn portal_autostart(bus: &gio::DBusConnection, on: bool, reason: &str) -> Result<bool, glib::Error> {
    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const PLACE: &str = "/org/freedesktop/portal/desktop";
    let failed = |text: &str| glib::Error::new(gio::IOErrorEnum::Failed, text);
    // Răspunsul poate veni înaintea celui la apel, deci se ascultă dinainte, pe calea știută din regula portalului.
    let token = format!("rimimail_{}", glib::uuid_string_random().replace('-', "_"));
    let me = bus.unique_name().unwrap_or_default().trim_start_matches(':').replace('.', "_");
    let (tell, told) = async_channel::bounded(1);
    let _heard = bus.subscribe_to_signal(
        Some(PORTAL), Some("org.freedesktop.portal.Request"), Some("Response"),
        Some(&format!("{PLACE}/request/{me}/{token}")), None, gio::DBusSignalFlags::NONE,
        move |signal| {
            let _ = tell.try_send(signal.parameters.clone());
        },
    );
    let options = glib::VariantDict::new(None);
    options.insert("handle_token", token);
    options.insert("reason", reason);
    options.insert("autostart", on);
    options.insert("commandline", ["rimimail", "--background"].as_slice());
    let arguments = glib::Variant::tuple_from_iter(["".to_variant(), options.end()]);
    bus.call_future(
        Some(PORTAL), PLACE, "org.freedesktop.portal.Background", "RequestBackground",
        Some(&arguments), None, gio::DBusCallFlags::NONE, -1,
    ).await?;
    let answer = told.recv().await.map_err(|e| failed(&e.to_string()))?;
    match answer.child_value(0).get::<u32>() {
        Some(0) => Ok(glib::VariantDict::new(Some(&answer.child_value(1))).lookup("autostart").ok().flatten().unwrap_or(false)),
        // Refuzat de utilizator.
        Some(1) => Ok(false),
        _ => Err(failed(&answer.to_string())),
    }
}

fn autostart_entry(program: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=RimiMail\nIcon={APP_ID}\nExec={} --background\nX-GNOME-Autostart-enabled=true\n",
        desktop_exec(program)
    )
}

/// Aceleași fișiere pe care le pune și pachetul, cu locul programului schimbat.
const ENTRY: &str = include_str!("../data/io.github.mortyniners.RimiMail.desktop");
const SERVICE: &str = include_str!("../data/io.github.mortyniners.RimiMail.service");

fn desktop_entry(program: &Path) -> String {
    ENTRY.replace("Exec=rimimail", &format!("Exec={}", desktop_exec(program)))
}

fn service_entry(program: &Path) -> String {
    SERVICE.replace("/usr/bin/rimimail", &quoted(program))
}

const ICON: &str = include_str!("../data/icons/scalable/apps/io.github.mortyniners.RimiMail.svg");
const SYMBOLIC: &str = include_str!("../data/icons/symbolic/apps/io.github.mortyniners.RimiMail-symbolic.svg");
/// Aceeași iconiță gata desenată: unele docuri nu arată bine un SVG.
const PICTURES: [(u32, &[u8]); 5] = [
    (48, include_bytes!("../data/icons/png/rimimail-48.png")),
    (64, include_bytes!("../data/icons/png/rimimail-64.png")),
    (128, include_bytes!("../data/icons/png/rimimail-128.png")),
    (256, include_bytes!("../data/icons/png/rimimail-256.png")),
    (512, include_bytes!("../data/icons/png/rimimail-512.png")),
];

/// Fișierele iconiței, cu locul lor în `icons/hicolor`.
fn icon_files(id: &str) -> Vec<(String, &'static [u8])> {
    let mut files = vec![
        (format!("scalable/apps/{id}.svg"), ICON.as_bytes()),
        (format!("symbolic/apps/{id}-symbolic.svg"), SYMBOLIC.as_bytes()),
    ];
    files.extend(PICTURES.iter().map(|(size, png)| (format!("{size}x{size}/apps/{id}.png"), *png)));
    files
}

/// Scrie iconița și spune mediului grafic că s-a schimbat.
fn install_icons(data: &Path) -> std::io::Result<Vec<PathBuf>> {
    let icons = data.join("icons/hicolor");
    let mut written = Vec::new();
    for (name, content) in icon_files(APP_ID) {
        let path = icons.join(name);
        std::fs::create_dir_all(path.parent().unwrap_or(&icons))?;
        replace_file(&path, content)?;
        written.push(path);
    }
    icons_changed(&icons);
    Ok(written)
}

/// Întâi alături, apoi la locul lui, cu drepturile de dinainte: nimeni nu citește un fișier pe jumătate.
fn replace_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    // Două porniri deodată nu scriu în același loc.
    let fresh = path.with_extension(format!("{}.new", std::process::id()));
    let done = std::fs::write(&fresh, content)
        .and_then(|()| std::fs::metadata(path).map_or(Ok(()), |old| std::fs::set_permissions(&fresh, old.permissions())))
        .and_then(|()| std::fs::rename(&fresh, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    done
}

/// Cine ține iconițele în memorie se uită doar la data dosarului.
fn icons_changed(icons: &Path) {
    let _ = std::fs::File::open(icons).and_then(|dir| dir.set_modified(std::time::SystemTime::now()));
    let _ = std::process::Command::new("gtk4-update-icon-cache").arg("-q").arg(icons).status();
}

/// Doar grăbește apariția în meniu; lipsa programului nu e o problemă.
fn entries_changed(data: &Path) {
    let _ = std::process::Command::new("update-desktop-database").arg("-q").arg(data.join("applications")).status();
}

/// Iconița instalată e cea din programul de acum?
fn icons_are_current(data: &Path) -> bool {
    let icons = data.join("icons/hicolor");
    icon_files(APP_ID).iter().all(|(name, content)| std::fs::read(icons.join(name)).is_ok_and(|now| now == *content))
}

// --- numele de dinainte ---

/// Numele din sistem al versiunii 0.1.0.
const OLD_ID: &str = "org.rimimail.RimiMail";

/// Ce a rămas în dosarul utilizatorului sub numele vechi trece la cel nou: pornirea automată și
/// alegerea pentru linkurile `mailto:` se păstrează, iar intrarea din meniu nu apare de două ori.
pub fn leave_old_name() {
    if !in_flatpak() {
        rename_old(&glib::user_data_dir(), &glib::user_config_dir());
    }
}

fn rename_old(data: &Path, config: &Path) {
    // Locul din meniu al unei copii fără pachet îl reface `install_once`, cu numele nou.
    if remove_entry(data, OLD_ID) {
        entries_changed(data);
    }
    let old = config.join(format!("autostart/{OLD_ID}.desktop"));
    let new = config.join(format!("autostart/{APP_ID}.desktop"));
    if written_by_us(&old) {
        let moved = match std::fs::read_to_string(&old) {
            Ok(text) if !new.exists() => replace_file(&new, text.replace(OLD_ID, APP_ID).as_bytes()),
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = moved.and_then(|()| std::fs::remove_file(&old)) {
            eprintln!("pornirea automată: {e}");
        }
    }
    // Fișierul poate fi o legătură spre altul: se schimbă cel adevărat.
    let choices = config.join("mimeapps.list");
    let choices = choices.canonicalize().unwrap_or(choices);
    let (old, new) = (format!("{OLD_ID}.desktop"), format!("{APP_ID}.desktop"));
    if let Ok(text) = std::fs::read_to_string(&choices)
        && text.contains(&old)
        && let Err(e) = replace_file(&choices, text.replace(&old, &new).as_bytes())
    {
        eprintln!("aplicația pentru linkurile mailto: {e}");
    }
}

/// Versiunea veche ține alt nume pe D-Bus, deci ar rămâne pornită lângă aceasta, pe aceleași mesaje.
/// I se cere să se închidă ca din meniul ei: întâi salvează ciornele și termină de trimis.
/// Întoarce `false` dacă după `patience` încă rulează.
pub fn close_old(bus: &gio::DBusConnection, patience: std::time::Duration) -> bool {
    let running = || {
        let reply = bus.call_sync(
            Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
            Some(&(OLD_ID,).to_variant()), None, gio::DBusCallFlags::NONE, 2_000, gio::Cancellable::NONE,
        );
        reply.ok().and_then(|r| r.get::<(bool,)>()).is_some_and(|(owned,)| owned)
    };
    if !running() {
        return true;
    }
    let until = std::time::Instant::now() + patience;
    let quit = ("quit", Vec::<glib::Variant>::new(), std::collections::HashMap::<String, glib::Variant>::new()).to_variant();
    let path = format!("/{}", OLD_ID.replace('.', "/"));
    let asked = bus.call_sync(
        Some(OLD_ID), &path, "org.freedesktop.Application", "ActivateAction",
        Some(&quit), None, gio::DBusCallFlags::NO_AUTO_START, patience.as_millis() as i32, gio::Cancellable::NONE,
    );
    if let Err(e) = asked {
        eprintln!("versiunea veche: {e}");
    }
    while running() {
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    true
}

// --- instalarea ---

/// Intrarea din meniu, iconița și activarea prin D-Bus, doar pentru utilizatorul curent.
/// Fără intrarea din meniu GNOME respinge notificările cu totul, deci se scriu și singure,
/// la prima pornire. Dacă programul se mută, `rimimail --install` le reface.
pub fn install() -> std::io::Result<Vec<PathBuf>> {
    let program = program()?;
    retarget_autostart(&autostart_path(), &program);
    install_in(&glib::user_data_dir(), &program)
}

fn install_in(data: &Path, program: &Path) -> std::io::Result<Vec<PathBuf>> {
    let files = [
        (data.join(format!("applications/{APP_ID}.desktop")), desktop_entry(program)),
        (data.join(format!("dbus-1/services/{APP_ID}.service")), service_entry(program)),
    ];
    for (path, content) in &files {
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        std::fs::write(path, content)?;
    }
    let icons = install_icons(data)?;
    entries_changed(data);
    Ok(files.into_iter().map(|(path, _)| path).chain(icons).collect())
}

/// Instalarea care se face singură la pornire: nu într-un pachet Flatpak, care le are pe ale lui.
/// Dacă programul a primit altă iconiță, o înlocuiește pe cea veche.
pub fn install_once() {
    if in_flatpak() {
        return;
    }
    if is_installed() {
        let data = glib::user_data_dir();
        // Una instalată pentru tot sistemul o înnoiește pachetul ei.
        if data.join(format!("applications/{APP_ID}.desktop")).exists() {
            std::thread::spawn(move || {
                if !icons_are_current(&data)
                    && let Err(e) = install_icons(&data)
                {
                    eprintln!("iconița: {e}");
                }
            });
        }
        return;
    }
    // Pe alt fir: comenzile ajutătoare ar întârzia fereastra.
    std::thread::spawn(|| {
        if let Err(e) = install() {
            eprintln!("intrarea din meniul de aplicații: {e}");
        }
    });
}

pub fn is_installed() -> bool {
    let entry = format!("applications/{APP_ID}.desktop");
    glib::user_data_dir().join(&entry).exists() || system_data().any(|data| data.join(&entry).exists())
}

/// Dosarele de date ale sistemului, și când mediul nu le spune pe cele obișnuite.
fn system_data() -> impl Iterator<Item = PathBuf> {
    glib::system_data_dirs().into_iter().chain([PathBuf::from("/usr/share")])
}

/// Programul pus de un pachet (.deb, Arch): intrarea lui din meniu are alături un `bin/rimimail`.
pub fn packaged() -> Option<PathBuf> {
    packaged_in(system_data())
}

fn packaged_in(mut places: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    places.find_map(|data| {
        let program = data.parent()?.join("bin/rimimail");
        (data.join(format!("applications/{APP_ID}.desktop")).is_file() && program.is_file()).then_some(program)
    })
}

/// O copie pornită înainte din alt loc și-a scris intrarea în dosarul utilizatorului, iar aceea trece
/// înaintea celei din pachet: meniul, notificările și pornirea automată ar deschide mereu copia veche.
/// Când există pachetul, fișierele acelea se retrag, iar pornirea automată trece la programul lui.
pub fn make_way_for_package() {
    if in_flatpak() {
        return;
    }
    if let Some(program) = packaged() {
        make_way(&glib::user_data_dir(), &autostart_path(), &program);
    }
}

fn make_way(data: &Path, autostart: &Path, program: &Path) {
    if remove_entry(data, APP_ID) {
        entries_changed(data);
    }
    retarget_autostart(autostart, program);
}

/// Scoate intrarea din meniu scrisă de noi sub numele `id`, cu iconița ei.
fn remove_entry(data: &Path, id: &str) -> bool {
    let mut gone = false;
    for name in [format!("applications/{id}.desktop"), format!("dbus-1/services/{id}.service")] {
        let path = data.join(name);
        gone |= written_by_us(&path) && std::fs::remove_file(&path).is_ok();
    }
    if gone {
        let icons = data.join("icons/hicolor");
        for (name, _) in icon_files(id) {
            let _ = std::fs::remove_file(icons.join(name));
        }
        icons_changed(&icons);
    }
    gone
}

/// Pornirea automată scrisă de altă copie trece la `program`.
fn retarget_autostart(path: &Path, program: &Path) {
    if written_by_us(path)
        && let Ok(text) = std::fs::read_to_string(path)
    {
        let exec = format!("Exec={} --background", desktop_exec(program));
        // Doar programul se schimbă: restul poate fi atins de „Aplicații la pornire”.
        let fresh: String = text.lines().map(|l| if l.starts_with("Exec=") { &exec } else { l }).flat_map(|l| [l, "\n"]).collect();
        if fresh != text
            && let Err(e) = std::fs::write(path, fresh)
        {
            eprintln!("pornirea automată: {e}");
        }
    }
}

/// Noi scriem mereu calea întreagă a unui `rimimail`, între ghilimele; o intrare făcută de altcineva rămâne neatinsă.
fn written_by_us(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .is_ok_and(|text| text.lines().any(|l| (l.starts_with("Exec=\"/") || l.starts_with("Exec=env \"/")) && l.contains("/rimimail\"")))
}

/// RimiMail deschide linkurile `mailto:`?
pub fn is_default() -> bool {
    gio::AppInfo::default_for_uri_scheme("mailto")
        .and_then(|app| app.id())
        .is_some_and(|id| id == format!("{APP_ID}.desktop"))
}

pub fn make_default() -> Result<(), String> {
    if !is_installed() {
        install().map_err(|e| e.to_string())?;
    }
    let id = format!("{APP_ID}.desktop");
    let app = gio::AppInfo::all().into_iter().find(|app| app.id().is_some_and(|i| i == id));
    let app = app.ok_or(tr!("intrarea din meniul de aplicații nu a fost găsită"))?;
    app.set_as_default_for_type("x-scheme-handler/mailto").map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_safe_in_exec() {
        assert_eq!(quoted(Path::new("/a b/$x")), r#""/a b/\\$x""#);
        assert_eq!(quoted(Path::new(r"/a\b")), r#""/a\\\\b""#);
        // D-Bus nu știe de `%%`, iar GLib nu găsește un program cu `%%` în nume.
        assert_eq!(quoted(Path::new("/100%/x")), r#""/100%/x""#);
        assert_eq!(desktop_exec(Path::new("/100%/x")), r#"env "/100%%/x""#);
        let entry = desktop_entry(Path::new("/opt/rimimail"));
        assert!(entry.contains("Exec=\"/opt/rimimail\" %u\n") && entry.contains("x-scheme-handler/mailto"));
    }

    #[test]
    fn a_sender_cannot_write_markup() {
        let body = "Preț < 5 & <a href='https://x.ro'>aici</a>";
        assert_eq!(body_for("ubuntu:GNOME", false, body), body);
        assert_eq!(body_for("KDE", true, body), body);
        assert_eq!(body_for("KDE", false, body), "Preț &lt; 5 &amp; &lt;a href=&apos;https://x.ro&apos;&gt;aici&lt;/a&gt;");
    }

    #[test]
    fn gnome_finds_our_switch() {
        // Ca `_canonicalizeId` din GNOME Shell: litere mici, iar orice șir de altceva devine o liniuță.
        assert_eq!(policy_id("io.github.mortyniners.RimiMail"), "io-github-mortyniners-rimimail");
        assert_eq!(policy_id("a_.b-c"), "a-b-c");
    }

    #[test]
    fn badge_has_the_signature_the_dock_reads() {
        let body = badge(5);
        assert_eq!(body.type_().as_str(), "(sa{sv})");
        let details = glib::VariantDict::new(Some(&body.child_value(1)));
        assert_eq!(details.lookup::<i64>("count").unwrap(), Some(5));
        assert_eq!(details.lookup::<bool>("count-visible").unwrap(), Some(true));
    }

    #[test]
    fn replaced_program_keeps_its_path() {
        assert_eq!(without_deleted(Path::new("/opt/rimimail (deleted)")), Path::new("/opt/rimimail"));
        assert_eq!(without_deleted(Path::new("/opt/rimimail")), Path::new("/opt/rimimail"));
    }

    #[test]
    fn install_writes_the_entry_and_the_service() {
        let data = std::env::temp_dir().join(format!("rimimail-install-{}", std::process::id()));
        let files = install_in(&data, Path::new("/opt/a$b/rimimail")).unwrap();
        assert!(files.iter().all(|f| f.starts_with(&data) && f.is_file()));
        assert_eq!(files.len(), 2 + 2 + PICTURES.len());
        let entry = glib::KeyFile::new();
        entry.load_from_file(&files[0], glib::KeyFileFlags::NONE).unwrap();
        // Citit înapoi, rămâne o singură treaptă de ghilimele, pentru linia de comandă.
        assert_eq!(entry.string("Desktop Entry", "Exec").unwrap(), r#""/opt/a\$b/rimimail" %u"#);
        // Iconița veche a unei instalări mai vechi se schimbă, restul rămâne.
        assert!(icons_are_current(&data));
        let svg = data.join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"));
        std::fs::write(&svg, "<svg/>").unwrap();
        assert!(!icons_are_current(&data));
        install_icons(&data).unwrap();
        assert!(icons_are_current(&data) && std::fs::read_to_string(&svg).unwrap() == ICON);
        assert!(!svg.with_extension("new").exists());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_package_takes_the_place_of_an_older_copy() {
        let root = std::env::temp_dir().join(format!("rimimail-package-{}", std::process::id()));
        let (data, usr) = (root.join("home"), root.join("usr"));
        let (share, program) = (usr.join("share"), usr.join("bin/rimimail"));
        let entry = |dir: &Path| dir.join(format!("applications/{APP_ID}.desktop"));
        // Intrarea singură, fără program alături, nu e un pachet (așa arată una Flatpak).
        std::fs::create_dir_all(share.join("applications")).unwrap();
        std::fs::write(entry(&share), ENTRY).unwrap();
        assert_eq!(packaged_in([share.clone()].into_iter()), None);
        std::fs::create_dir_all(usr.join("bin")).unwrap();
        std::fs::write(&program, "").unwrap();
        assert_eq!(packaged_in([root.join("nimic"), share].into_iter()), Some(program.clone()));

        let files = install_in(&data, Path::new("/opt/vechi/rimimail")).unwrap();
        let autostart = root.join("autostart.desktop");
        let old = autostart_entry(Path::new("/opt/vechi/rimimail")).replace("enabled=true", "enabled=false");
        std::fs::write(&autostart, old).unwrap();
        make_way(&data, &autostart, &program);
        assert!(files.iter().all(|f| !f.exists()));
        // Oprită din sistem, rămâne oprită.
        let now = std::fs::read_to_string(&autostart).unwrap();
        assert_eq!(now, autostart_entry(&program).replace("enabled=true", "enabled=false"));

        // Ce a scris altcineva rămâne, iar o pornire automată care lipsește nu apare.
        std::fs::write(entry(&data), ENTRY).unwrap();
        std::fs::remove_file(&autostart).unwrap();
        make_way(&data, &autostart, &program);
        assert!(entry(&data).exists() && !autostart.exists());
        std::fs::write(entry(&data), ENTRY.replace("Exec=rimimail", "Exec=\"/home/ana/Scripturile mele/mail.sh\"")).unwrap();
        make_way(&data, &autostart, &program);
        assert!(entry(&data).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_old_name_is_left_behind() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rimimail-renamed-{}", std::process::id()));
        let (data, config) = (root.join("data"), root.join("config"));
        let write = |path: &Path, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let entry = data.join(format!("applications/{OLD_ID}.desktop"));
        let icon = data.join(format!("icons/hicolor/scalable/apps/{OLD_ID}.svg"));
        let start = |id: &str| config.join(format!("autostart/{id}.desktop"));
        let choices = config.join("mimeapps.list");
        write(&entry, "[Desktop Entry]\nExec=\"/opt/rimimail\" %u\n");
        write(&icon, "<svg/>");
        write(&start(OLD_ID), &autostart_entry(Path::new("/opt/rimimail")).replace(APP_ID, OLD_ID).replace("enabled=true", "enabled=false"));
        // Alegerile stau adesea în altă parte, printr-o legătură.
        let kept = root.join("dotfiles/mimeapps.list");
        write(&kept, &format!("[Default Applications]\ntext/html=web.desktop\nx-scheme-handler/mailto={OLD_ID}.desktop\n"));
        std::fs::set_permissions(&kept, PermissionsExt::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&kept, &choices).unwrap();
        rename_old(&data, &config);
        assert!(choices.is_symlink() && std::fs::read_dir(root.join("dotfiles")).unwrap().count() == 1);
        assert_eq!(std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!entry.exists() && !icon.exists() && !start(OLD_ID).exists());
        // Oprită din sistem, rămâne oprită.
        let moved = autostart_entry(Path::new("/opt/rimimail")).replace("enabled=true", "enabled=false");
        assert_eq!(std::fs::read_to_string(start(APP_ID)).unwrap(), moved);
        let chosen = format!("[Default Applications]\ntext/html=web.desktop\nx-scheme-handler/mailto={APP_ID}.desktop\n");
        assert_eq!(std::fs::read_to_string(&choices).unwrap(), chosen);

        // A doua oară nu mai e nimic de făcut, iar ce a scris altcineva rămâne.
        write(&entry, "[Desktop Entry]\nExec=/home/ana/mail.sh\n");
        rename_old(&data, &config);
        assert!(entry.exists() && std::fs::read_to_string(&choices).unwrap() == chosen);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn every_copy_of_the_icon_is_the_same_picture() {
        assert_eq!(ICON, include_str!("../data/logo/rimimail-icon.svg"));
        for (size, png) in PICTURES {
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
            assert_eq!((side(16), side(20)), (size, size));
        }
    }
}
