//! Limbile interfeței. Textul din cod e în română și e și cheia traducerilor din `data/po`, pe care
//! `build.rs` le pune în program. Ce nu e tradus apare în engleză, apoi în română.

use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::glib;

#[cfg(test)]
mod check;

/// Un text din interfață, tradus; `tr!("context" => "text")` când același cuvânt are două înțelesuri.
macro_rules! tr {
    ($context:literal => $text:literal) => {
        $crate::i18n::of(concat!($context, "\u{4}", $text))
    };
    ($text:literal) => {
        $crate::i18n::of($text)
    };
}

/// Un text dintr-un tabel `const` sau `static`; se citește cu `i18n::of`.
macro_rules! mark {
    ($context:literal => $text:literal) => {
        concat!($context, "\u{4}", $text)
    };
    ($text:literal) => {
        $text
    };
}

/// Un text cu locuri de completat: `trf!("Șterge „{name}”?", name = folder)`.
/// Funcția goală doar lasă compilatorul să verifice numele.
macro_rules! trf {
    ($context:literal => $text:literal, $($name:ident = $value:expr),+ $(,)?) => {{
        fn _names($($name: &dyn std::fmt::Display),+) {
            let _ = format_args!($text, $($name = $name),+);
        }
        $crate::i18n::fill(tr!($context => $text), &[$((stringify!($name), &$value as &dyn std::fmt::Display)),+])
    }};
    ($text:literal, $($name:ident = $value:expr),+ $(,)?) => {{
        fn _names($($name: &dyn std::fmt::Display),+) {
            let _ = format_args!($text, $($name = $name),+);
        }
        $crate::i18n::fill(tr!($text), &[$((stringify!($name), &$value as &dyn std::fmt::Display)),+])
    }};
}

/// Un text care depinde de un număr, cu cele trei forme din română: 1, 2–19 și de la 20, cu „de”.
/// `{n}` se scrie cu `text::number`.
macro_rules! trn {
    ($n:expr, $one:literal, $few:literal, $many:literal $(, $name:ident = $value:expr)* $(,)?) => {{
        fn _names(n: &dyn std::fmt::Display $(, $name: &dyn std::fmt::Display)*) {
            let _ = (format_args!($few, n = n $(, $name = $name)*), format_args!($many, n = n $(, $name = $name)*));
        }
        let n: usize = $n;
        $crate::i18n::fill(
            $crate::i18n::plural($one, [$one, $few, $many], n),
            &[("n", &$crate::text::number(n) as &dyn std::fmt::Display) $(, (stringify!($name), &$value as &dyn std::fmt::Display))*],
        )
    }};
}

/// Textele unei limbi, unul după altul, și unde se termină fiecare.
struct Pack {
    text: &'static str,
    ends: &'static [u32],
}

include!(concat!(env!("OUT_DIR"), "/catalogues.rs"));

impl Pack {
    fn get(&self, at: usize) -> &'static str {
        let start = if at == 0 { 0 } else { self.ends[at - 1] };
        &self.text[start as usize..self.ends[at] as usize]
    }

    /// Locul unei chei, când textele sunt în ordine.
    fn find(&self, key: &str) -> Option<usize> {
        let (mut from, mut to) = (0, self.ends.len());
        while from < to {
            let middle = (from + to) / 2;
            match self.get(middle).cmp(key) {
                std::cmp::Ordering::Equal => return Some(middle),
                std::cmp::Ordering::Less => from = middle + 1,
                std::cmp::Ordering::Greater => to = middle,
            }
        }
        None
    }
}

/// Cum se alege forma după număr; formulele sunt cele din manualul gettext.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    None,
    Two,
    French,
    Slavic,
    Polish,
    Czech,
    Romanian,
}

impl Rule {
    fn form(self, n: usize) -> usize {
        let few = (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100));
        match self {
            Rule::None => 0,
            Rule::Two => usize::from(n != 1),
            Rule::French => usize::from(n > 1),
            Rule::Slavic if n % 10 == 1 && n % 100 != 11 => 0,
            Rule::Polish | Rule::Czech | Rule::Romanian if n == 1 => 0,
            Rule::Slavic | Rule::Polish => if few { 1 } else { 2 },
            Rule::Czech => if (2..=4).contains(&n) { 1 } else { 2 },
            Rule::Romanian => if n == 0 || (1..20).contains(&(n % 100)) { 1 } else { 2 },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Language {
    /// Numele fișierului din `data/po` și valoarea din setări.
    pub code: &'static str,
    /// Cum își spune limba.
    pub name: &'static str,
    rule: Rule,
    group: &'static str,
    pub decimal: char,
}

impl Language {
    /// Ce desparte miile. Spaniola și poloneza nu despart numerele de patru cifre.
    pub fn group(&self, digits: usize) -> &'static str {
        if digits == 4 && matches!(self.code, "es" | "pl") { "" } else { self.group }
    }

    /// Numele limbii pentru alegerea fontului, la cele cu semne chinezești.
    pub fn script(&self) -> Option<&'static str> {
        match self.code {
            "zh_CN" => Some("zh-cn"),
            "ja" | "ko" => Some(self.code),
            _ => None,
        }
    }
}

const fn language_of(code: &'static str, name: &'static str, rule: Rule, group: &'static str, decimal: char) -> Language {
    Language { code, name, rule, group, decimal }
}

/// Prima e limba din cod.
pub static LANGUAGES: [Language; 17] = [
    language_of("ro", "Română", Rule::Romanian, ".", ','),
    language_of("en", "English", Rule::Two, ",", '.'),
    language_of("de", "Deutsch", Rule::Two, ".", ','),
    language_of("es", "Español", Rule::Two, ".", ','),
    language_of("fr", "Français", Rule::French, "\u{202F}", ','),
    language_of("it", "Italiano", Rule::Two, ".", ','),
    language_of("pt_BR", "Português (Brasil)", Rule::French, ".", ','),
    language_of("nl", "Nederlands", Rule::Two, ".", ','),
    language_of("pl", "Polski", Rule::Polish, "\u{A0}", ','),
    language_of("cs", "Čeština", Rule::Czech, "\u{A0}", ','),
    language_of("sv", "Svenska", Rule::Two, "\u{A0}", ','),
    language_of("tr", "Türkçe", Rule::Two, ".", ','),
    language_of("ru", "Русский", Rule::Slavic, "\u{A0}", ','),
    language_of("uk", "Українська", Rule::Slavic, "\u{A0}", ','),
    language_of("zh_CN", "简体中文", Rule::None, ",", '.'),
    language_of("ja", "日本語", Rule::None, ",", '.'),
    language_of("ko", "한국어", Rule::None, ",", '.'),
];

static CHOSEN: OnceLock<&'static Language> = OnceLock::new();
/// `RIMIMAIL_LANG=xx`: fiecare text trecut prin traduceri apare între ⟦ ⟧.
static BRACKETS: AtomicBool = AtomicBool::new(false);

/// Se cheamă o singură dată, la pornire. `wanted` gol înseamnă „ca sistemul”.
pub fn start(wanted: &str) {
    if cfg!(debug_assertions) && wanted == "xx" {
        BRACKETS.store(true, Ordering::Relaxed);
        return;
    }
    let mut names = vec![wanted.to_owned()];
    names.extend(glib::language_names().iter().map(ToString::to_string));
    let _ = CHOSEN.set(pick(&names));
}

/// Limba interfeței; până la `start`, cea din cod.
pub fn language() -> &'static Language {
    #[cfg(test)]
    if let Some(forced) = testing::forced() {
        return forced;
    }
    CHOSEN.get().copied().unwrap_or(&LANGUAGES[0])
}

pub fn known(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|language| language.code == code)
}

/// Prima limbă pe care o avem dintre cele cerute („de_AT.UTF-8”, „de”); engleza dacă nu e niciuna.
fn pick(names: &[String]) -> &'static Language {
    let mut traditional = false;
    for name in names {
        let name = name.split(['.', '@']).next().unwrap_or_default();
        let (language, region) = name.split_once('_').unwrap_or((name, ""));
        // Chineza tradițională nu e cea simplificată, nici când GLib o scurtează la „zh”.
        if language == "zh" {
            let here = matches!(region, "TW" | "HK" | "MO");
            traditional |= here;
            if here || (traditional && region.is_empty()) {
                continue;
            }
        }
        let near = match language {
            "pt" => "pt_BR",
            "zh" => "zh_CN",
            "mo" => "ro",
            other => other,
        };
        if let Some(found) = known(name).or_else(|| known(near)) {
            return found;
        }
    }
    known("en").unwrap_or(&LANGUAGES[0])
}

/// Traducerea într-o limbă anume, cu formele despărțite de `\0`; gol dacă lipsește.
fn translated(language: &Language, key: &str) -> &'static str {
    let pack = PACKS.iter().find(|(code, _)| *code == language.code).map(|(_, pack)| pack);
    pack.and_then(|pack| Some(pack.get(KEYS.find(key)?))).unwrap_or_default()
}

/// Limba aleasă, apoi engleza. Româna e chiar cheia.
fn tried() -> impl Iterator<Item = &'static Language> {
    let chosen = language();
    let source = &LANGUAGES[0];
    [chosen, known("en").unwrap_or(source)].into_iter().take(if chosen == source { 0 } else { 2 })
}

/// Traducerea unei chei făcute de `tr!` sau `mark!`.
pub fn of(key: &'static str) -> &'static str {
    let found = tried().map(|language| translated(language, key)).find(|text| !text.is_empty());
    shown(found.unwrap_or_else(|| source(key)))
}

/// Forma potrivită pentru `n`; `one` e cheia, iar `forms` cele trei forme din română.
pub fn plural(one: &'static str, forms: [&'static str; 3], n: usize) -> &'static str {
    let found = tried().find_map(|language| translated(language, one).split('\0').nth(language.rule.form(n)).filter(|text| !text.is_empty()));
    shown(found.unwrap_or_else(|| forms[Rule::Romanian.form(n)]))
}

/// Cheia fără context.
fn source(key: &'static str) -> &'static str {
    key.split_once('\u{4}').map_or(key, |(_, text)| text)
}

/// Un text în toate limbile, pentru ce s-a scris când interfața era în alta.
pub fn every(key: &'static str) -> impl Iterator<Item = &'static str> {
    let others = PACKS.iter().filter_map(move |(_, pack)| Some(pack.get(KEYS.find(key)?)));
    std::iter::once(source(key)).chain(others.filter(|text| !text.is_empty()))
}

/// Pune valorile în locul numelor dintre acolade. O valoare cu acolade rămâne cum e.
pub fn fill(text: &str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let sign = &rest[at..at + 1];
        let after = &rest[at + 1..];
        // „{{” și „}}” sunt acolade obișnuite, ca în `format!`.
        if let Some(after) = after.strip_prefix(sign) {
            out.push_str(sign);
            rest = after;
            continue;
        }
        let value = after.split_once('}').filter(|_| sign == "{").and_then(|(name, after)| {
            values.iter().find(|(known, _)| *known == name).map(|(_, value)| (value, after))
        });
        rest = match value {
            Some((value, after)) => {
                out.push_str(&value.to_string());
                after
            }
            None => {
                out.push_str(sign);
                after
            }
        };
    }
    out + rest
}

fn shown(text: &'static str) -> &'static str {
    if cfg!(debug_assertions) && BRACKETS.load(Ordering::Relaxed) { bracketed(text) } else { text }
}

/// Fiecare text se ține o singură dată, cât rulează programul.
fn bracketed(text: &'static str) -> &'static str {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    static MADE: LazyLock<Mutex<HashMap<&'static str, &'static str>>> = LazyLock::new(Mutex::default);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.entry(text).or_insert_with(|| format!("⟦{text}⟧").leak())
}

/// Textele din fișierele pentru sistem: numele câmpului sau al etichetei și valoarea.
/// `UPDATE_PO=1 cargo test i18n` pune traducerile în `.desktop` și în metainfo.
#[cfg(test)]
const SYSTEM: [(&str, &str); 14] = [
    ("GenericName", mark!("Client de email")),
    ("Comment", mark!("Toate adresele tale de email, într-un singur loc liniștit")),
    // traducere: cuvinte de căutare, despărțite și încheiate cu „;”
    ("Keywords", mark!("email;e-mail;mail;posta;inbox;")),
    ("Name", mark!("Mesaj nou")),
    ("summary", mark!("Client de email mic și rapid")),
    ("p", mark!("RimiMail ține toate adresele tale de email într-un singur loc liniștit.")),
    ("li", mark!("Mai multe conturi (Gmail, iCloud, Yahoo sau orice server IMAP), împreună sau pe rând")),
    ("li", mark!("Inbox în trei feluri: simplu, în carduri sau inteligent, cu oamenii întâi")),
    ("li", mark!("Mesaje HTML așa cum au fost trimise, fără cod și fără cookie-uri")),
    ("li", mark!("Căutare, filtre, amânare, mai multe mesaje deodată și „Anulează”")),
    ("li", mark!("Programele de AI de pe acest calculator, ca Claude, pot citi mesajele din conturile alese de tine")),
    ("li", mark!("Parolele stau în inelul de chei al sistemului")),
    ("caption", mark!("Alegerea felului de inbox")),
    ("caption", mark!("Inboxul în carduri")),
];

#[cfg(test)]
pub mod testing {
    use std::cell::Cell;

    use super::{Language, known};

    thread_local! {
        static FORCED: Cell<Option<&'static Language>> = const { Cell::new(None) };
    }

    pub(super) fn forced() -> Option<&'static Language> {
        FORCED.get()
    }

    /// Rulează în altă limbă, doar pe firul acesta: `testing::with("de", || …)`.
    pub fn with<T>(code: &str, run: impl FnOnce() -> T) -> T {
        struct Back(Option<&'static Language>);
        impl Drop for Back {
            fn drop(&mut self) {
                FORCED.set(self.0);
            }
        }
        let language = known(code).unwrap_or_else(|| panic!("limbă necunoscută: {code}"));
        let _back = Back(FORCED.replace(Some(language)));
        run()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_language_is_picked() {
        let picked = |names: &str| pick(&names.split(':').map(str::to_owned).collect::<Vec<_>>()).code;
        for (names, code) in [
            ("de_AT.UTF-8:de_AT:de.UTF-8:de:C", "de"),
            ("pt_PT.UTF-8:pt_PT:pt:C", "pt_BR"),
            ("pt_BR:pt:C", "pt_BR"),
            ("mo_MD:mo:C", "ro"),
            ("zh_SG:zh:C", "zh_CN"),
            ("zh:C", "zh_CN"),
            ("zh_TW.UTF-8:zh_TW:zh.UTF-8:zh:C", "en"),
            ("zh_HK:zh:ja:C", "ja"),
            ("fi_FI:fi:C", "en"),
            ("fi:sv:en:C", "sv"),
            ("ca_ES@valencia:ca:C", "en"),
            (":ro_RO.UTF-8:ro:C", "ro"),
            ("C", "en"),
            ("", "en"),
        ] {
            assert_eq!(picked(names), code, "{names}");
        }
    }

    #[test]
    fn plural_forms() {
        const NUMBERS: [usize; 11] = [0, 1, 2, 5, 11, 19, 20, 21, 22, 101, 111];
        for (rule, forms) in [
            (Rule::None, [0; 11]),
            (Rule::Two, [1, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
            (Rule::French, [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1]),
            (Rule::Slavic, [2, 0, 1, 2, 2, 2, 2, 0, 1, 0, 2]),
            (Rule::Polish, [2, 0, 1, 2, 2, 2, 2, 2, 1, 2, 2]),
            (Rule::Czech, [2, 0, 1, 2, 2, 2, 2, 2, 2, 2, 2]),
            (Rule::Romanian, [1, 0, 1, 1, 1, 1, 2, 2, 2, 1, 1]),
        ] {
            assert_eq!(NUMBERS.map(|n| rule.form(n)), forms, "{rule:?}");
        }
        assert_eq!([12, 14, 112, 122].map(|n| Rule::Slavic.form(n)), [2, 2, 2, 1]);
    }

    #[test]
    fn texts_are_found_in_a_pack() {
        let pack = Pack { text: "abbd", ends: &[1, 3, 3, 4] };
        assert_eq!([0, 1, 2, 3].map(|at| pack.get(at)), ["a", "bb", "", "d"]);
        let keys = Pack { text: "abbc", ends: &[1, 3, 4] };
        assert_eq!(["a", "bb", "c", "b", "", "z"].map(|key| keys.find(key)), [Some(0), Some(1), Some(2), None, None, None]);
        assert!((1..KEYS.ends.len()).all(|at| KEYS.get(at - 1) < KEYS.get(at)));
        for language in &LANGUAGES[1..] {
            let pack = PACKS.iter().find(|(code, _)| *code == language.code).map(|(_, pack)| pack);
            assert_eq!(pack.map(|pack| pack.ends.len()), Some(KEYS.ends.len()), "{}", language.code);
        }
    }

    #[test]
    fn what_is_missing_falls_back() {
        assert_eq!(tr!("ieri"), "ieri");
        assert_eq!(testing::with("en", || tr!("ieri")), "yesterday");
        // O cheie pe care nu o are nimeni.
        let lost = "context\u{4}Fără traducere";
        assert_eq!(testing::with("de", || of(lost)), "Fără traducere");
        assert_eq!(testing::with("de", || [1, 2, 20].map(|n| plural("un x", ["un x", "{n} x", "{n} de x"], n))), ["un x", "{n} x", "{n} de x"]);
        assert_eq!(testing::with("en", || testing::with("ro", || tr!("ieri")).len() + tr!("ieri").len()), 13);
        assert!(every("ieri").any(|text| text == "ieri") && every("ieri").any(|text| text == "yesterday"));
        assert_eq!(every(lost).collect::<Vec<_>>(), ["Fără traducere"]);
        assert_eq!(bracketed("ieri"), "⟦ieri⟧");
    }

    #[test]
    fn values_take_their_places() {
        let n = 1200;
        assert_eq!(trf!("{a}, {b}", a = "{b}", b = n), "{b}, 1200");
        assert_eq!(fill("{n} {{n}} {x} {n", &[("n", &"{n}")]), "{n} {n} {x} {n");
        assert_eq!(fill("{n}日", &[("n", &3)]), "3日");
        assert_eq!(trn!(n, "un rând în {place}", "{n} rânduri în {place}", "{n} de rânduri în {place}", place = "„A”"), "1.200 de rânduri în „A”");
        assert_eq!(trn!(1, "un rând", "{n} rânduri", "{n} de rânduri"), "un rând");
        assert_eq!(trf!("probă" => "{a}!", a = 1), "1!");
        assert_eq!(mark!("probă" => "a"), "probă\u{4}a");
    }
}
