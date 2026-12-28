//! Preferințele utilizatorului, într-un fișier simplu din ~/.config.

use std::path::{Path, PathBuf};

use gtk::glib;

use crate::i18n;
use crate::model::{Kind, Sort};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkRead {
    Now,
    After2s,
    Never,
}

/// Cât se vede dintr-un mesaj în notificări și în meniul din bara de sus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reveal {
    All,
    Sender,
    Nothing,
}

/// Cum arată Inboxul.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ListLook {
    /// Pe zile.
    #[default]
    Simple,
    /// Întâi ce e nou de la oameni; notificările și newsletterele, în câte un rând.
    Smart,
    /// Oameni, notificări și newslettere, fiecare în cardul lui.
    Cards,
}

const LOOKS: [(ListLook, &str); 3] = [(ListLook::Simple, "simple"), (ListLook::Smart, "smart"), (ListLook::Cards, "cards")];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub theme: Theme,
    pub compact: bool,
    pub mark_read: MarkRead,
    /// Rămâne pornită după închiderea ferestrei, ca să anunțe mesajele noi.
    pub background: bool,
    /// Conturile fără notificări.
    pub muted: Vec<i64>,
    pub reveal: Reveal,
    /// Notificările tac până atunci (secunde Unix); 0 = nu sunt oprite.
    pub quiet_until: i64,
    /// Iconița din bara de sus.
    pub tray: bool,
    pub sort: Sort,
    pub look: ListLook,
    /// Grupurile desfăcute în listele cu grupuri.
    pub open_groups: Vec<Kind>,
    /// Conturile strânse în bara laterală.
    pub collapsed: Vec<i64>,
    /// Conturile la care „Alte dosare” e desfăcut.
    pub expanded: Vec<i64>,
    /// Unde s-a salvat ultimul atașament.
    pub save_folder: Option<PathBuf>,
    /// Lățimea listei de mesaje, în pixeli.
    pub list_width: i32,
    /// Culorile din bara laterală se mișcă lent.
    pub moving_colors: bool,
    /// Câte secunde se mai poate opri un mesaj după „Trimite”; 0 = pleacă imediat.
    pub undo_send: u32,
    /// Imaginile din internet se încarcă singure; altfel se cer la fiecare mesaj.
    pub images: bool,
    /// Limba interfeței, un cod din `i18n::LANGUAGES`; gol = ca sistemul. Se aplică la pornire.
    pub language: String,
    /// Anunță versiunile noi.
    pub updates: bool,
    /// Când s-a întrebat ultima dată (secunde Unix).
    pub update_checked: i64,
    /// Ultima versiune aflată; gol = niciuna.
    pub update_found: String,
    /// Adresele conturilor pe care le pot citi programele de AI; gol = niciunul.
    pub ai_accounts: Vec<String>,
}

/// Între ce limite rămâne lista, oricât s-ar trage de margine.
pub const LIST_WIDTHS: std::ops::RangeInclusive<i32> = 280..=640;
const UNDO_SENDS: [u32; 4] = [0, 5, 10, 20];

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            compact: false,
            mark_read: MarkRead::Now,
            background: true,
            muted: Vec::new(),
            reveal: Reveal::All,
            quiet_until: 0,
            tray: true,
            sort: Sort::Newest,
            look: ListLook::Simple,
            open_groups: Vec::new(),
            collapsed: Vec::new(),
            expanded: Vec::new(),
            save_folder: None,
            list_width: 344,
            moving_colors: true,
            undo_send: 10,
            images: true,
            language: String::new(),
            updates: true,
            update_checked: 0,
            update_found: String::new(),
            ai_accounts: Vec::new(),
        }
    }
}

const GROUP: &str = "rimimail";

const SORTS: [(Sort, &str); 5] = [
    (Sort::Newest, "newest"),
    (Sort::Oldest, "oldest"),
    (Sort::Unread, "unread"),
    (Sort::Sender, "sender"),
    (Sort::Subject, "subject"),
];

/// Doar grupurile care se pot desface.
const KINDS: [(Kind, &str); 3] = [(Kind::Person, "people"), (Kind::Notification, "notifications"), (Kind::Newsletter, "newsletters")];

fn path() -> PathBuf {
    glib::user_config_dir().join("rimimail/settings.ini")
}

/// Baza cu mesaje: `~/.local/share/rimimail/rimimail.db`.
pub fn database() -> PathBuf {
    glib::user_data_dir().join("rimimail/rimimail.db")
}

impl Settings {
    /// Valorile lipsă sau greșite rămân cele implicite.
    pub fn load() -> Self {
        Self::load_from(&path(), &database())
    }

    fn load_from(path: &Path, database: &Path) -> Self {
        let file = glib::KeyFile::new();
        match file.load_from_file(path, glib::KeyFileFlags::NONE) {
            Ok(()) => Self::opened(&file),
            Err(e) if e.matches(glib::FileError::Noent) => Self::first(path, database),
            Err(_) => Self::default(),
        }
    }

    /// Ce e scris acum în fișier, fără să-l creeze sau să-l schimbe. La orice eroare, valorile implicite.
    #[expect(dead_code)]
    pub fn peek() -> Self {
        Self::peek_at(&path())
    }

    fn peek_at(path: &Path) -> Self {
        let file = glib::KeyFile::new();
        file.load_from_file(path, glib::KeyFileFlags::NONE).map_or_else(|_| Self::default(), |()| Self::opened(&file))
    }

    /// Versiunea doar în română scria fișierul abia la prima schimbare din setări, dar baza de la început.
    /// Alegerea se scrie imediat: la a doua pornire baza există și la cine a instalat acum aplicația.
    fn first(path: &Path, database: &Path) -> Self {
        let language = if database.exists() { "ro" } else { "" };
        let settings = Self { language: language.to_owned(), ..Self::default() };
        settings.save_to(path);
        settings
    }

    /// Fișierele fără limbă sunt din vremea când interfața era doar în română, deci așa rămâne.
    fn opened(file: &glib::KeyFile) -> Self {
        let mut settings = Self::read(file);
        if !file.has_key(GROUP, "language").unwrap_or(false) {
            settings.language = "ro".to_owned();
        }
        settings
    }

    fn read(file: &glib::KeyFile) -> Self {
        let text = |key| file.string(GROUP, key).map(String::from).unwrap_or_default();
        let ids = |key| text(key).split(',').filter_map(|id| id.parse().ok()).collect();
        let base = Self::default();
        Self {
            theme: match text("theme").as_str() {
                "light" => Theme::Light,
                "dark" => Theme::Dark,
                _ => Theme::System,
            },
            compact: file.boolean(GROUP, "compact").unwrap_or(base.compact),
            mark_read: match text("mark-read").as_str() {
                "after-2s" => MarkRead::After2s,
                "never" => MarkRead::Never,
                _ => MarkRead::Now,
            },
            background: file.boolean(GROUP, "background").unwrap_or(base.background),
            muted: ids("muted"),
            reveal: match text("reveal").as_str() {
                "sender" => Reveal::Sender,
                "nothing" => Reveal::Nothing,
                _ => Reveal::All,
            },
            quiet_until: text("quiet-until").parse().unwrap_or(base.quiet_until),
            tray: file.boolean(GROUP, "tray").unwrap_or(base.tray),
            sort: SORTS.iter().find(|(_, name)| *name == text("sort")).map_or(base.sort, |(sort, _)| *sort),
            look: LOOKS.iter().find(|(_, name)| *name == text("look")).map_or(base.look, |(look, _)| *look),
            open_groups: {
                let open = text("open-groups");
                KINDS.iter().filter(|(_, name)| open.split(',').any(|n| n == *name)).map(|(kind, _)| *kind).collect()
            },
            collapsed: ids("collapsed"),
            expanded: ids("expanded"),
            save_folder: Some(PathBuf::from(text("save-folder"))).filter(|f| f.is_absolute()),
            list_width: file.integer(GROUP, "list-width").map_or(base.list_width, |w| w.clamp(*LIST_WIDTHS.start(), *LIST_WIDTHS.end())),
            moving_colors: file.boolean(GROUP, "moving-colors").unwrap_or(base.moving_colors),
            undo_send: text("undo-send").parse().ok().filter(|s| UNDO_SENDS.contains(s)).unwrap_or(base.undo_send),
            images: file.boolean(GROUP, "images").unwrap_or(base.images),
            language: Some(text("language")).filter(|code| i18n::known(code).is_some()).unwrap_or(base.language),
            updates: file.boolean(GROUP, "updates").unwrap_or(base.updates),
            update_checked: text("update-checked").parse().unwrap_or(base.update_checked),
            update_found: text("update-found"),
            ai_accounts: text("ai-accounts").split(',').map(str::trim).filter(|a| !a.is_empty()).map(str::to_owned).collect(),
        }
    }

    fn write(&self) -> glib::KeyFile {
        let file = glib::KeyFile::new();
        file.set_string(GROUP, "theme", match self.theme {
            Theme::System => "system",
            Theme::Light => "light",
            Theme::Dark => "dark",
        });
        file.set_boolean(GROUP, "compact", self.compact);
        file.set_string(GROUP, "mark-read", match self.mark_read {
            MarkRead::Now => "now",
            MarkRead::After2s => "after-2s",
            MarkRead::Never => "never",
        });
        file.set_boolean(GROUP, "background", self.background);
        file.set_string(GROUP, "reveal", match self.reveal {
            Reveal::All => "all",
            Reveal::Sender => "sender",
            Reveal::Nothing => "nothing",
        });
        file.set_string(GROUP, "quiet-until", &self.quiet_until.to_string());
        file.set_boolean(GROUP, "tray", self.tray);
        file.set_string(GROUP, "sort", SORTS.iter().find(|(sort, _)| *sort == self.sort).map_or("", |(_, name)| name));
        file.set_string(GROUP, "look", LOOKS.iter().find(|(look, _)| *look == self.look).map_or("", |(_, name)| name));
        let open: Vec<_> = KINDS.iter().filter(|(kind, _)| self.open_groups.contains(kind)).map(|(_, name)| *name).collect();
        file.set_string(GROUP, "open-groups", &open.join(","));
        for (key, ids) in [("muted", &self.muted), ("collapsed", &self.collapsed), ("expanded", &self.expanded)] {
            let ids: Vec<_> = ids.iter().map(i64::to_string).collect();
            file.set_string(GROUP, key, &ids.join(","));
        }
        file.set_integer(GROUP, "list-width", self.list_width);
        file.set_boolean(GROUP, "moving-colors", self.moving_colors);
        file.set_string(GROUP, "undo-send", &self.undo_send.to_string());
        file.set_boolean(GROUP, "images", self.images);
        file.set_string(GROUP, "language", &self.language);
        file.set_boolean(GROUP, "updates", self.updates);
        file.set_string(GROUP, "update-checked", &self.update_checked.to_string());
        file.set_string(GROUP, "update-found", &self.update_found);
        file.set_string(GROUP, "ai-accounts", &self.ai_accounts.join(","));
        if let Some(folder) = self.save_folder.as_ref().and_then(|f| f.to_str()) {
            file.set_string(GROUP, "save-folder", folder);
        }
        file
    }

    /// False: nu s-a putut scrie, deci fișierul a rămas ca înainte.
    pub fn save(&self) -> bool {
        self.save_to(&path())
    }

    fn save_to(&self, path: &Path) -> bool {
        let folder = path.parent().map_or(Ok(()), std::fs::create_dir_all);
        let saved = folder.map_err(|e| e.to_string()).and_then(|()| {
            self.write().save_to_file(path).map_err(|e| e.to_string())
        });
        if let Err(e) = &saved {
            eprintln!("salvarea setărilor: {e}");
        }
        saved.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damage() {
        let s = Settings { theme: Theme::Dark, compact: true, mark_read: MarkRead::After2s, background: false, muted: vec![3, 7],
            reveal: Reveal::Nothing, quiet_until: 1_798_000_000, tray: false,
            sort: Sort::Oldest, look: ListLook::Cards, open_groups: vec![Kind::Notification, Kind::Newsletter], collapsed: vec![2], expanded: vec![1, 4], save_folder: Some("/tmp/Poze și acte = 2026 ".into()),
            list_width: 512, moving_colors: false, undo_send: 0, images: false, language: "pt_BR".into(),
            updates: false, update_checked: 1_798_000_000, update_found: "0.2.0".into(),
            ai_accounts: vec!["ana@example.com".into(), "Dan+x@example.com".into()] };
        assert_eq!(Settings::read(&s.write()), s);
        for sort in [Sort::Newest, Sort::Oldest, Sort::Unread, Sort::Sender, Sort::Subject] {
            let s = Settings { sort, ..Default::default() };
            assert_eq!(Settings::read(&s.write()), s);
        }
        let file = glib::KeyFile::new();
        file.set_string(GROUP, "compact", "poate");
        file.set_string(GROUP, "muted", "1,x,,2");
        file.set_string(GROUP, "sort", "altfel");
        file.set_string(GROUP, "look", "altfel");
        file.set_string(GROUP, "open-groups", "persoane,,altele");
        file.set_string(GROUP, "save-folder", "aici");
        file.set_string(GROUP, "list-width", "lată");
        file.set_string(GROUP, "undo-send", "7");
        file.set_string(GROUP, "language", "klingon");
        file.set_string(GROUP, "updates", "poate");
        file.set_string(GROUP, "update-checked", "ieri");
        file.set_string(GROUP, "ai-accounts", " , ,");
        assert_eq!(Settings::read(&file), Settings { muted: vec![1, 2], ..Default::default() });
        file.set_integer(GROUP, "list-width", 9000);
        assert_eq!(Settings::read(&file).list_width, 640);
        file.set_string(GROUP, "ai-accounts", ", a@x.ro ,,b@x.ro");
        assert_eq!(Settings::read(&file).ai_accounts, ["a@x.ro", "b@x.ro"]);
    }

    #[test]
    fn peeking_changes_nothing_and_saving_tells_if_it_worked() {
        let dir = std::env::temp_dir().join(format!("rimimail-privit-{}", std::process::id()));
        let path = dir.join("config/settings.ini");
        assert_eq!(Settings::peek_at(&path), Settings::default());
        assert!(!dir.exists());
        let chosen = Settings { ai_accounts: vec!["a@x.ro".into()], ..Default::default() };
        assert!(chosen.save_to(&path));
        assert_eq!(Settings::peek_at(&path), chosen);
        // Ce nu se poate citi întreg înseamnă oprit.
        let whole = std::fs::read_to_string(&path).unwrap();
        for bad in ["", "ai-accounts=a@x.ro", &format!("{whole}\nrupt"), "[alt]\nai-accounts=a@x.ro"] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(Settings::peek_at(&path).ai_accounts, [""; 0], "{bad}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        // Un fișier în locul dosarului: nu se poate scrie nici ca root.
        assert!(!chosen.save_to(&path.join("settings.ini")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_older_file_keeps_the_interface_romanian() {
        let file = glib::KeyFile::new();
        file.set_string(GROUP, "theme", "dark");
        assert_eq!(Settings::read(&file).language, "");
        assert_eq!(Settings::opened(&file), Settings { theme: Theme::Dark, language: "ro".into(), ..Default::default() });
        // „Ca sistemul” se scrie și el, deci nu se confundă cu un fișier vechi.
        for language in ["", "de"] {
            let settings = Settings { language: language.into(), ..Default::default() };
            assert_eq!(Settings::opened(&settings.write()), settings);
        }
    }

    #[test]
    fn without_a_file_the_database_tells_who_upgrades() {
        let dir = std::env::temp_dir().join(format!("rimimail-setari-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let database = dir.join("rimimail.db");
        let load = |name: &str| Settings::load_from(&dir.join(name).join("settings.ini"), &database).language;
        // Prima pornire scrie alegerea, deci baza apărută după ea nu o mai schimbă.
        assert_eq!(load("nou"), "");
        std::fs::write(&database, "").unwrap();
        assert_eq!(load("nou"), "");
        assert_eq!([load("vechi"), load("vechi")], ["ro", "ro"]);
        // Un fișier stricat nu se rescrie.
        std::fs::create_dir(dir.join("stricat")).unwrap();
        std::fs::write(dir.join("stricat/settings.ini"), "fără grup").unwrap();
        assert_eq!(load("stricat"), "");
        assert_eq!(std::fs::read_to_string(dir.join("stricat/settings.ini")).unwrap(), "fără grup");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
