//! Cum află un program de AI ce să pornească: configurația de copiat și fișierul pentru Claude.
//! Fișierele altor programe nu se ating.

use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use gtk::glib;
use serde_json::{Value, json};

use crate::{APP_ID, system};

const NAME: &str = "rimimail";
const ICON: &[u8] = include_bytes!("../../data/icons/png/rimimail-128.png");

/// Configurația MCP pe care o înțeleg cele mai multe programe.
pub fn configuration() -> Result<String> {
    let mut start = start()?;
    start["type"] = json!("stdio");
    Ok(format!("{:#}", json!({"mcpServers": {NAME: start}})))
}

/// Fișierul pe care Claude îl instalează când e deschis, scris din nou de fiecare dată: programul se poate muta.
pub fn bundle() -> Result<PathBuf> {
    write_bundle(&glib::user_cache_dir().join("rimimail"), &start()?)
}

fn write_bundle(folder: &Path, start: &Value) -> Result<PathBuf> {
    let path = folder.join("RimiMail.mcpb");
    let fresh = folder.join("RimiMail.mcpb.new");
    std::fs::create_dir_all(folder)?;
    std::fs::write(&fresh, zip(&[("manifest.json", format!("{:#}", manifest(start)).as_bytes()), ("icon.png", ICON)]))?;
    std::fs::rename(&fresh, &path)?;
    Ok(path)
}

/// Numărul celui care rulează programul: al lui e dosarul acesta.
pub fn user() -> Result<u32> {
    std::fs::metadata("/proc/self").map(|folder| folder.uid())
}

fn start() -> Result<Value> {
    let user = user()?;
    let program = if system::in_flatpak() { None } else { Some(system::program()?) };
    command(program.as_deref(), user, |name| std::env::var(name).ok())
}

/// `command`, `args` și `env`; fără `program` suntem în Flatpak. Programele de AI pornesc altele cu un mediu aproape gol,
/// deci se spune și unde e magistrala sesiunii: prin ea se cer mesajele nedescărcate.
fn command(program: Option<&Path>, user: u32, var: impl Fn(&str) -> Option<String>) -> Result<Value> {
    // În Flatpak variabilele noastre sunt ale cutiei, nu ale sistemului.
    let var = |name| program.and_then(|_| var(name)).filter(|value| value.starts_with('/'));
    let runtime = var("XDG_RUNTIME_DIR").unwrap_or_else(|| format!("/run/user/{user}"));
    let mut env = json!({"DBUS_SESSION_BUS_ADDRESS": format!("unix:path={runtime}/bus"), "XDG_RUNTIME_DIR": runtime});
    for name in ["XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
        if let Some(value) = var(name) {
            env[name] = json!(value);
        }
    }
    Ok(match program {
        Some(program) => json!({"command": program.to_str().ok_or(Error::from(ErrorKind::InvalidFilename))?, "args": ["--mcp"], "env": env}),
        None => json!({
            "command": "/usr/bin/flatpak",
            // Oprit de programul de AI, se oprește și ce a pornit el.
            "args": ["run", "--die-with-parent", "--command=rimimail", APP_ID, "--mcp"],
            "env": env,
        }),
    })
}

fn manifest(start: &Value) -> Value {
    json!({
        "manifest_version": "0.3", "name": NAME, "display_name": "RimiMail", "version": env!("CARGO_PKG_VERSION"),
        "description": "Read-only access to the mail accounts you chose in RimiMail",
        "author": {"name": "RimiMail"}, "icon": "icon.png",
        // `entry_point` e cerut, dar nu e folosit: programul e deja instalat.
        "server": {"type": "binary", "entry_point": "manifest.json", "mcp_config": start},
        "compatibility": {"platforms": ["linux"]},
    })
}

// --- arhiva ---

/// O arhivă ZIP cu fișierele necomprimate.
fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let short = |numbers: &[u16]| numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>();
    let long = |numbers: &[u32]| numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>();
    let (mut out, mut index) = (Vec::new(), Vec::new());
    for (name, content) in files {
        let (start, size) = (out.len() as u32, content.len() as u32);
        // Aceleași în ambele locuri: versiunea 2.0, fără opțiuni, necomprimat, 1 ianuarie 1980.
        let common = [short(&[20, 0, 0, 0, 0x21]), long(&[crc(content), size, size]), short(&[name.len() as u16, 0])].concat();
        out.extend([b"PK\x03\x04", common.as_slice(), name.as_bytes(), content].concat());
        // Scris pe Unix, cu drepturile rw-r--r--.
        index.extend([b"PK\x01\x02", short(&[3 << 8 | 20]).as_slice(), &common, &short(&[0; 3]), &long(&[0o100_644 << 16, start]), name.as_bytes()].concat());
    }
    let (start, count) = (out.len() as u32, files.len() as u16);
    out.extend(&index);
    out.extend([b"PK\x05\x06", short(&[0, 0, count, count]).as_slice(), &long(&[index.len() as u32, start]), &short(&[0])].concat());
    out
}

/// CRC-32, cum îl cere formatul.
fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, byte| (0..8).fold(crc ^ u32::from(*byte), |crc, _| crc >> 1 ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native(program: &str, vars: &[(&str, &str)]) -> Result<Value> {
        command(Some(Path::new(program)), 1000, |name| vars.iter().find(|(known, _)| *known == name).map(|(_, value)| (*value).to_owned()))
    }

    #[test]
    fn the_command_of_an_installed_program() {
        assert_eq!(native("/usr/bin/rimimail", &[]).unwrap(), json!({
            "command": "/usr/bin/rimimail", "args": ["--mcp"],
            "env": {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus", "XDG_RUNTIME_DIR": "/run/user/1000"},
        }));
        // Doar ce e pus și are înțeles; adresa magistralei se schimbă la fiecare intrare în sesiune, deci nu se copiază.
        let vars = [("XDG_RUNTIME_DIR", "/run/u"), ("XDG_DATA_HOME", "/d ș"), ("XDG_CONFIG_HOME", ""), ("DBUS_SESSION_BUS_ADDRESS", "unix:abstract=x")];
        assert_eq!(native("/opt/a \"b\"/rimimail", &vars).unwrap(), json!({
            "command": "/opt/a \"b\"/rimimail", "args": ["--mcp"],
            "env": {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/u/bus", "XDG_RUNTIME_DIR": "/run/u", "XDG_DATA_HOME": "/d ș"},
        }));
        let broken: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(b"/opt/\xFF/rimimail");
        assert!(command(Some(Path::new(broken)), 1000, |_| None).is_err());
    }

    #[test]
    fn the_command_from_flatpak() {
        // Variabilele din cutie nu ies din ea.
        assert_eq!(command(None, 1001, |name| Some(format!("/cutie/{name}"))).unwrap(), json!({
            "command": "/usr/bin/flatpak",
            "args": ["run", "--die-with-parent", "--command=rimimail", "io.github.mortyniners.RimiMail", "--mcp"],
            "env": {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1001/bus", "XDG_RUNTIME_DIR": "/run/user/1001"},
        }));
    }

    #[test]
    fn the_copied_text_is_json() {
        let text = configuration().unwrap();
        let read: Value = serde_json::from_str(&text).unwrap();
        let server = &read["mcpServers"]["rimimail"];
        assert_eq!((&server["type"], &server["args"]), (&json!("stdio"), &json!(["--mcp"])));
        assert!(server["command"].as_str().unwrap().starts_with('/') && text.lines().count() > 5, "{text}");
    }

    #[test]
    fn checksums() {
        assert_eq!(crc(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc(b""), 0);
    }

    #[test]
    fn the_archive_can_be_followed_from_its_end() {
        let files: [(&str, &[u8]); 3] = [("a.json", b"{}"), ("gol", b""), ("icon.png", ICON)];
        let zip = zip(&files);
        let short = |at: usize| usize::from(u16::from_le_bytes([zip[at], zip[at + 1]]));
        let long = |at: usize| u32::from_le_bytes(zip[at..at + 4].try_into().unwrap()) as usize;
        let end = zip.len() - 22;
        assert_eq!((&zip[end..end + 4], short(end + 8), short(end + 10)), (b"PK\x05\x06".as_slice(), 3, 3));
        let mut at = long(end + 16);
        assert_eq!(at + long(end + 12), end);
        for (name, content) in files {
            assert_eq!(&zip[at..at + 4], b"PK\x01\x02");
            assert_eq!((long(at + 16), long(at + 20), long(at + 24)), (crc(content) as usize, content.len(), content.len()));
            assert_eq!(&zip[at + 46..at + 46 + short(at + 28)], name.as_bytes());
            let file = long(at + 42);
            assert_eq!(&zip[file..file + 4], b"PK\x03\x04");
            assert_eq!(zip[file + 4..file + 30], zip[at + 6..at + 32]); // aceeași descriere în ambele locuri
            let start = file + 30 + short(file + 26) + short(file + 28);
            assert_eq!((&zip[file + 30..start], &zip[start..start + content.len()]), (name.as_bytes(), content));
            at += 46 + short(at + 28);
        }
        assert_eq!(at, end);
    }

    #[test]
    fn the_bundle_is_replaced() {
        let folder = std::env::temp_dir().join(format!("rimimail-mcpb-{}", std::process::id()));
        for program in ["/usr/bin/rimimail", "/opt/rimimail"] {
            let path = write_bundle(&folder, &native(program, &[]).unwrap()).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.windows(program.len()).any(|part| part == program.as_bytes()));
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Pentru verificat fișierul cu alte programe; XDG_CACHE_HOME spune unde rămâne.
    #[test]
    #[ignore = "probă"]
    fn bundle_to_keep() {
        println!("{}", bundle().unwrap().display());
    }
}
