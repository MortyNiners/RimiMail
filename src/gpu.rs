//! Pe ce se desenează fereastra: pe placa video care ține ecranul sau, fără una adevărată, cu Cairo.
//!
//! Hotărârea se ia din /sys, fără să se deschidă vreo placă. Pe un laptop cu două, cea dedicată
//! doarme cât ține ecranul cealaltă, iar o simplă întrebare a driverului ei ar trezi-o.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Ecrane de mașină virtuală sau de rezervă: desenul „pe placă” ar fi făcut tot de procesor, mai încet.
const NOT_REAL: [&str; 17] = [
    "virtio_gpu", "virtio-pci", "virtio_mmio", "vmwgfx", "vboxvideo", "qxl", "bochs-drm", "bochs", "cirrus", "cirrus-qemu",
    "hyperv_drm", "simple-framebuffer", "simpledrm", "ast", "mgag200", "vkms", "udl",
];
const MESA: [&str; 4] = [
    "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
    "/etc/glvnd/egl_vendor.d/50_mesa.json",
    "/usr/lib/x86_64-linux-gnu/GL/glvnd/egl_vendor.d/50_mesa.json",
    "/usr/lib/aarch64-linux-gnu/GL/glvnd/egl_vendor.d/50_mesa.json",
];
const VULKAN: [&str; 4] = [
    "/usr/share/vulkan/icd.d",
    "/etc/vulkan/icd.d",
    "/usr/lib/x86_64-linux-gnu/GL/vulkan/icd.d",
    "/usr/lib/aarch64-linux-gnu/GL/vulkan/icd.d",
];

#[derive(Debug, PartialEq)]
struct Card {
    driver: String,
    /// Are un ecran legat.
    drives: bool,
}

#[derive(Debug, PartialEq)]
enum Choice {
    Cairo,
    /// Placa NVIDIA ține ecranul (sau e singura): GTK alege singur, fără nicio restricție.
    Free,
    /// Vulkan, cu driverele acestea. Pornește mai repede ca GL și ține cu 50 MB mai puțin.
    Vulkan(String),
    /// O placă Mesa fără Vulkan.
    Gl,
}

/// Variabilele puse de noi, ca programele pornite de aici să nu le moștenească.
static ADDED: OnceLock<Vec<&'static str>> = OnceLock::new();

/// De chemat o singură dată, la începutul lui `main`, înainte de orice alt fir. `more`: variabile puse mereu.
/// Ce a pus deja utilizatorul rămâne cum a vrut el.
pub fn prepare(more: &[(&'static str, &str)]) {
    let choice = choose(&cards(Path::new("/sys/class/drm")), &installed());
    // Alegerea utilizatorului bate orice; plăcile care dorm rămân totuși adormite.
    let asked = std::env::var("GSK_RENDERER").ok();
    let cairo = asked.as_ref().map_or(choice == Choice::Cairo, |r| r == "cairo");
    let vulkan = asked.as_ref().map_or(matches!(choice, Choice::Vulkan(_)), |r| r == "vulkan" && choice != Choice::Free);
    let mut wanted: Vec<(&'static str, String)> = more.iter().map(|(name, value)| (*name, (*value).to_owned())).collect();
    if cairo || vulkan {
        wanted.push(("GSK_RENDERER", if cairo { "cairo" } else { "vulkan" }.into()));
        // Nimeni nu are nevoie de GL: procesele WebKit nu mai încarcă și ele driverul plăcii (30 MB) și nu
        // o mai caută pe cea adormită. Dacă Vulkan nu pornește, GTK trece la Cairo, nu la un GL desenat de procesor.
        wanted.push(("LIBGL_ALWAYS_SOFTWARE", "1".into()));
        wanted.push(("GDK_DISABLE", "gl".into()));
    }
    if choice != Choice::Free {
        wanted.extend(MESA.iter().find(|p| Path::new(p).exists()).map(|p| ("__EGL_VENDOR_LIBRARY_FILENAMES", (*p).to_owned())));
    }
    match choice {
        Choice::Vulkan(drivers) => wanted.push(("VK_DRIVER_FILES", drivers)),
        Choice::Gl => wanted.push(("VK_DRIVER_FILES", "/dev/null".into())),
        Choice::Cairo | Choice::Free => {}
    }
    let mut added = Vec::new();
    for (name, value) in wanted.into_iter().filter(|(name, _)| std::env::var_os(name).is_none()) {
        // SAFETY: suntem la începutul lui main, înainte de orice alt fir.
        unsafe { std::env::set_var(name, value) };
        added.push(name);
    }
    let _ = ADDED.set(added);
}

pub fn added() -> &'static [&'static str] {
    ADDED.get().map_or(&[], Vec::as_slice)
}

fn cards(root: &Path) -> Vec<Card> {
    let names = std::fs::read_dir(root).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect::<Vec<_>>();
    let is_card = |n: &&String| n.strip_prefix("card").is_some_and(|n| n.parse::<u32>().is_ok());
    let card = |card: &String| {
        let driver = std::fs::read_link(root.join(card).join("device/driver")).ok();
        let ports = names.iter().filter(|n| n.strip_prefix(card.as_str()).is_some_and(|rest| rest.starts_with('-')));
        // Starea știută deja de sistem; citirea ei nu trezește placa.
        let mut linked = ports.filter_map(|p| std::fs::read_to_string(root.join(p).join("status")).ok());
        Card {
            driver: driver.and_then(|d| Some(d.file_name()?.to_string_lossy().into_owned())).unwrap_or_default(),
            drives: linked.any(|s| s.trim() == "connected"),
        }
    };
    names.iter().filter(is_card).map(card).collect()
}

fn choose(cards: &[Card], installed: &[PathBuf]) -> Choice {
    let real = cards.iter().filter(|c| c.drives && !c.driver.is_empty() && !NOT_REAL.contains(&c.driver.as_str())).collect::<Vec<_>>();
    match real.first() {
        None => Choice::Cairo,
        Some(_) if real.iter().any(|c| c.driver.starts_with("nvidia")) => Choice::Free,
        Some(card) => match drivers(&card.driver, installed) {
            found if !found.is_empty() => Choice::Vulkan(found),
            // GL ar lăsa procesele WebKit să trezească placa dedicată.
            _ if cards.iter().any(|c| c.driver.starts_with("nvidia")) => Choice::Cairo,
            _ => Choice::Gl,
        },
    }
}

fn installed() -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = VULKAN.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|e| e.path()).collect();
    all.sort();
    all
}

/// Driverele Vulkan ale plăcii, în forma cerută de `VK_DRIVER_FILES`; gol dacă nu are.
fn drivers(card: &str, installed: &[PathBuf]) -> String {
    let named = |starts: &[&str]| {
        let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        installed.iter().filter(|p| starts.iter().any(|s| name(p).starts_with(s))).map(|p| p.display().to_string()).collect::<Vec<_>>()
    };
    let found = match card {
        "amdgpu" => named(&["radeon_icd"]),
        // Plăcile AMD vechi nu au Vulkan, deși driverul celor noi e instalat.
        "radeon" => Vec::new(),
        "i915" | "xe" => named(&["intel_icd", "intel_hasvk_icd"]),
        "nouveau" => named(&["nouveau_icd"]),
        _ => installed.iter().map(|p| p.display().to_string()).filter(|p| !p.contains("nvidia") && !p.contains("lvp_")).collect(),
    };
    found.join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(driver: &str, drives: bool) -> Card {
        Card { driver: driver.into(), drives }
    }

    #[test]
    fn the_card_with_the_screen_decides() {
        let all = [PathBuf::from("/icd/radeon_icd.json"), PathBuf::from("/icd/nvidia_icd.json")];
        let choose = |cards: &[Card]| super::choose(cards, &all);
        assert_eq!(choose(&[card("amdgpu", true), card("nvidia", false)]), Choice::Vulkan("/icd/radeon_icd.json".into()));
        assert_eq!(choose(&[card("i915", true)]), Choice::Gl);
        assert_eq!(choose(&[card("i915", true), card("nvidia", false)]), Choice::Cairo);
        assert_eq!(choose(&[card("nvidia", true)]), Choice::Free);
        assert_eq!(choose(&[card("i915", false), card("nvidia", true)]), Choice::Free);
        // Un al doilea ecran legat la placa dedicată: oricum e trează.
        assert_eq!(choose(&[card("i915", true), card("nvidia", true)]), Choice::Free);
        assert_eq!(choose(&[card("virtio_gpu", true)]), Choice::Cairo);
        assert_eq!(choose(&[card("nvidia", false)]), Choice::Cairo);
        assert_eq!(choose(&[]), Choice::Cairo);
    }

    #[test]
    fn only_the_drivers_of_that_card_are_named() {
        let all = ["asahi_icd.json", "intel_hasvk_icd.x86_64.json", "intel_icd.x86_64.json", "lvp_icd.json", "nvidia_icd.json", "radeon_icd.json"].map(PathBuf::from);
        assert_eq!(drivers("amdgpu", &all), "radeon_icd.json");
        assert_eq!(drivers("xe", &all), "intel_hasvk_icd.x86_64.json:intel_icd.x86_64.json");
        assert_eq!(drivers("nouveau", &all), "");
        assert_eq!(drivers("radeon", &all), "");
        assert_eq!(drivers("asahi", &all[..5]), "asahi_icd.json:intel_hasvk_icd.x86_64.json:intel_icd.x86_64.json");
    }

    #[test]
    fn cards_are_read_from_the_system_files() {
        let root = std::env::temp_dir().join(format!("rimimail-gpu-{}", std::process::id()));
        let port = |name: &str, status: &str| {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("status"), status).unwrap();
        };
        for (name, driver) in [("card1", "amdgpu"), ("card12", "nvidia")] {
            std::fs::create_dir_all(root.join(name).join("device")).unwrap();
            std::os::unix::fs::symlink(format!("../../drivers/{driver}"), root.join(name).join("device/driver")).unwrap();
        }
        port("card1-eDP-1", "connected\n");
        port("card12-DP-1", "disconnected\n");
        port("card1-Writeback-1", "unknown\n");
        let mut found = cards(&root);
        found.sort_by(|a, b| a.driver.cmp(&b.driver));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found, [card("amdgpu", true), card("nvidia", false)]);
    }
}
