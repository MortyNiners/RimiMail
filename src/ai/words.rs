//! Textul din mesaje, gata de dat unui program de AI: fără semne ascunse, iar din linkuri rămâne numai numele site-ului.

use gtk::glib::{self, Unichar};

use crate::text::{turns_text, unspaced};

/// Un câmp pe un singur rând, de cel mult `max` caractere.
pub fn line(text: &str, max: usize) -> String {
    let line = hosts(&clean(text).split_whitespace().collect::<Vec<_>>().join(" "));
    if line.char_indices().nth(max).is_none() {
        return line;
    }
    line.chars().take(max.saturating_sub(1)).chain(['…']).collect()
}

/// Un text cu rândurile lui. Se cheamă o singură dată: a doua oară, linkurile puse de noi ar părea false.
pub fn body(text: &str) -> String {
    hosts(&clean(text))
}

// --- semnele ascunse ---

/// Nu se văd, deci pot duce un text pe care omul nu îl știe.
fn hidden(c: char) -> bool {
    c.is_control() && !matches!(c, '\n' | '\t')
        || turns_text(c)
        || matches!(c, '\u{AD}' | '\u{34F}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
            | '\u{200B}' | '\u{2060}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0E}' | '\u{FEFF}' | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}')
}

/// Nici acestea nu se văd, dar persana, scrierile din India și emoji au nevoie de ele.
fn joins(c: char) -> bool {
    matches!(c, '\u{61C}' | '\u{200C}'..='\u{200F}' | '\u{FE0F}')
}

/// Fără semne ascunse; rândurile se despart doar cu `\n`.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = '\n';
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let c = match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                '\n'
            }
            '\u{B}' | '\u{C}' | '\u{85}' | '\u{2028}' | '\u{2029}' => '\n',
            // Unul singur și numai după o literă care îl poate cere: `:`, `/` și `[link` rămân lipite.
            _ if joins(c) && (last.is_ascii() || joins(last) && (last, c) != ('\u{FE0F}', '\u{200D}')) => continue,
            _ if hidden(c) => continue,
            _ => c,
        };
        out.push(c);
        last = c;
    }
    out
}

// --- linkurile ---

/// Semnele de după o adresă, care nu sunt ale ei.
const CLOSING: [char; 13] = [')', ']', '}', '.', ',', ';', ':', '!', '?', '\'', '»', '”', '’'];
/// Ce urmează după numele site-ului.
const AFTER: [char; 4] = ['/', '\\', '?', '#'];

/// Orice adresă devine `[link: site]`: restul ei poate ține o cheie de intrare în cont.
fn hosts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let between = |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"');
    for part in text.split_inclusive(between) {
        let word = part.trim_end_matches(between);
        shorten(word, &mut out);
        out.push_str(&part[word.len()..]);
    }
    out
}

fn shorten(word: &str, out: &mut String) {
    let full = word.trim_end_matches(CLOSING).len();
    let mut copied = 0; // cât din cuvânt e deja scris
    let mut name = 0; // unde începe numele la care suntem
    let mut plain = 0; // până aici se știe că nu mai e nicio cale
    let mut last = ' ';
    let mut at = 0;
    while let Some(c) = word[at..].chars().next() {
        let rest = &word[at..];
        // Începutul adresei și al site-ului din ea.
        let found = match c {
            ':' if rest.starts_with("://") => {
                let scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-');
                Some((copied + word[copied..at].trim_end_matches(scheme).len(), at + 3))
            }
            ':' if word[name..at].eq_ignore_ascii_case("mailto") => Some((name, at + 1)),
            ':' | '/' | '\\' | '?' | '#' if at + 1 < full && (c != ':' || port(&rest[1..])) && site(&word[name..at]) => Some((name, name)),
            'w' | 'W' if begins(rest, "www.") && !(last.is_ascii() && in_name(last)) && rest[4..].starts_with(char::is_alphanumeric) => Some((at, at)),
            _ => None,
        };
        if let Some((start, from)) = found {
            let end = end(word, from, &mut plain);
            let address = word[from..end].trim_end_matches(CLOSING);
            out.push_str(&word[copied..start]);
            if c == ':' && from == at + 1 {
                // `mailto:` ascunde o adresă de email, care rămâne.
                let person = address.split(['/', '\\', '?', '#', '&', '=', ':', '[']).next().unwrap_or_default();
                out.push_str(if person.contains('@') { person } else { "mailto" });
            } else {
                out.push_str("[link: ");
                out.push_str(&host(address));
                out.push(']');
            }
            out.push_str(&word[from + address.len()..end]);
            last = word[..end].chars().next_back().unwrap_or(' ');
            (copied, name, at) = (end, end, end);
            continue;
        }
        at += c.len_utf8();
        if c == '[' && begins(&word[at..], "link") {
            // Scris de expeditor ca să pară pus de noi.
            out.push_str(&word[copied..at]);
            out.push(' ');
            copied = at;
        }
        if !in_name(c) {
            name = at;
        }
        last = c;
    }
    out.push_str(&word[copied..]);
}

fn begins(text: &str, with: &str) -> bool {
    text.get(..with.len()).is_some_and(|start| start.eq_ignore_ascii_case(with))
}

/// Poate face parte din numele unui site, în orice limbă.
fn in_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_') || (!c.is_ascii() && c.is_mark())
}

/// `:8443/…`
fn port(text: &str) -> bool {
    let digits = text.bytes().take(6).take_while(u8::is_ascii_digit).count();
    digits > 0 && text[digits..].starts_with(AFTER)
}

/// „exemplu.ro”, dar nu „12.12.2026”, „și” sau „etc.”.
fn site(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(before, last)| {
        let letters = last.chars().all(|c| c.is_alphabetic() || c.is_mark()) && last.chars().nth(1).is_some();
        before.contains(char::is_alphanumeric) && (letters || begins(last, "xn--"))
    })
}

/// În chineză, japoneză și coreeană textul se lipește de adresă.
fn sticks(c: char) -> bool {
    unspaced(c) || matches!(c, '\u{AC00}'..='\u{D7A3}')
}

/// 。，「」 și celelalte nu apar niciodată într-o adresă.
fn stops(c: char) -> bool {
    matches!(c, '\u{3001}'..='\u{3004}' | '\u{3008}'..='\u{3020}' | '\u{FF01}'..='\u{FF0F}' | '\u{FF1A}'..='\u{FF20}'
        | '\u{FF3B}'..='\u{FF40}' | '\u{FF5B}'..='\u{FF65}')
}

/// Unde se termină adresa al cărei site începe la `from`. `plain` ține minte până unde s-a căutat deja,
/// altfel multe adrese lipite ar cere timp pătratic.
fn end(word: &str, from: usize, plain: &mut usize) -> usize {
    let mut end = None;
    let (mut path, mut foreign) = (false, false);
    let mut last = '.';
    for (i, c) in word[from..].char_indices() {
        let at = from + i;
        if stops(c) {
            *plain = at;
            return end.unwrap_or(at);
        }
        if AFTER.contains(&c) || matches!(c, '=' | '&') {
            // Ce părea text lipit e tot din adresă.
            (path, end) = (true, None);
        } else if end.is_none() && !foreign && sticks(c) {
            if !path && last == '.' {
                foreign = true; // chiar numele site-ului e scris așa
            } else if at < *plain {
                return at;
            } else {
                end = Some(at);
            }
        }
        last = c;
    }
    *plain = word.len();
    end.unwrap_or(word.len())
}

/// Numele site-ului, cum îl caută browserul: după ultimul `@`, fără port, iar literele străine ca `xn--…`,
/// ca să se vadă când imită alt nume.
fn host(address: &str) -> String {
    const MAX: usize = 100;
    let address = address.trim_start_matches(['/', '\\']);
    let site = address.split(AFTER).next().and_then(|site| site.rsplit('@').next()).unwrap_or_default();
    let name = site.split(|c| !in_name(c)).next().unwrap_or_default();
    let name = match name.is_ascii() {
        true => name.to_ascii_lowercase(),
        // Un nume adevărat are cel mult 253 de octeți.
        false => Some(name).filter(|n| n.len() < 256).and_then(glib::hostname_to_ascii).map(String::from).unwrap_or_default(),
    };
    if !name.contains(|c: char| c.is_ascii_alphanumeric()) || !name.chars().all(|c| c.is_ascii() && in_name(c)) {
        return "unknown".to_owned();
    }
    // Sfârșitul spune al cui e site-ul.
    if name.len() > MAX { format!("…{}", &name[name.len() - MAX..]) } else { name }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::rich;

    /// Nimic ascuns, nicio adresă întreagă și niciun `[link:` în afară de ale noastre.
    fn audit(text: &str, source: &str) {
        let source = || source.chars().take(300).collect::<String>();
        assert!(!text.contains("://"), "{:?}\n{text:?}", source());
        assert!(!text.contains(|c: char| hidden(c)), "{:?}\n{text:?}", source());
        assert!(!text.contains(|c: char| c.is_control() && !matches!(c, '\n' | '\t')), "{:?}", source());
        let lower = text.to_ascii_lowercase();
        for (at, _) in lower.match_indices("www.").filter(|(at, _)| lower[at + 4..].starts_with(char::is_alphanumeric)) {
            if lower[..at].ends_with(|c: char| c.is_ascii() && in_name(c)) {
                continue; // în mijlocul altui nume
            }
            let word = lower[at..].split(|c| !in_name(c)).next().unwrap_or_default();
            let ours = lower[..at].trim_end_matches(in_name).ends_with("[link: ");
            assert!(ours || !lower[at + word.len()..].starts_with(AFTER), "{:?}\n{text:?}", source());
        }
        for (at, _) in lower.match_indices("[link") {
            let name = lower[at..].strip_prefix("[link: ").and_then(|rest| rest.split_once(']')).map(|(name, _)| name);
            let name = name.map(|name| name.trim_start_matches('…'));
            assert!(name.is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii() && in_name(c))), "{:?}\n{text:?}", source());
        }
    }

    fn checked(text: &str) -> String {
        let out = body(text);
        audit(&out, text);
        audit(&line(text, 200), text);
        out
    }

    #[test]
    fn links_keep_only_the_site() {
        for (text, shown) in [
            ("Vezi https://banca.ro/reset?t=SECRET acum", "Vezi [link: banca.ro] acum"),
            ("(https://x.ro/a?b=1).", "([link: x.ro])."),
            ("Resetează parola (https://x.ro/a/SECRET), apoi", "Resetează parola ([link: x.ro]), apoi"),
            ("<https://x.ro/a>", "<[link: x.ro]>"),
            ("HTTPS://X.RO/A", "[link: x.ro]"),
            ("https://banca.ro@rau.ro/a", "[link: rau.ro]"),
            ("https://banca.ro\\@rau.ro/a", "[link: banca.ro]"),
            ("https:///x.ro/a", "[link: x.ro]"),
            ("https://x.ro:8443/a", "[link: x.ro]"),
            ("https://x.ro&t=SECRET", "[link: x.ro]"),
            ("ftp://x.ro/a git+ssh://x.ro/b", "[link: x.ro] [link: x.ro]"),
            ("javascript://x.ro/%0aalert(1)", "[link: x.ro])"),
            ("https://", "[link: unknown]"),
            ("://", "[link: unknown]"),
            ("https://[::1]/a", "[link: unknown]"),
            ("Detalii.https://x.ro/a", "Detalii.[link: x.ro]"),
            ("www.x.ro/a?b=c și WWW.x.ro.", "[link: www.x.ro] și [link: www.x.ro]."),
            ("site:www.x.ro", "site:[link: www.x.ro]"),
            ("x.ro/a, x.ro?t=SECRET x.ro#SECRET x.ro\\SECRET", "[link: x.ro], [link: x.ro] [link: x.ro] [link: x.ro]"),
            ("example.com:8443/reset?t=SECRET", "[link: example.com]"),
            ("//x.ro/SECRET http:/x.ro/SECRET", "//[link: x.ro] http:/[link: x.ro]"),
            ("mailto:ana@x.ro?subject=SECRET, mailto:?body=SECRET", "ana@x.ro, mailto"),
            ("Scrie la ana@x.ro. Ai fost pe x.ro? Nu, pe x.ro:8443", "Scrie la ana@x.ro. Ai fost pe x.ro? Nu, pe x.ro:8443"),
            ("și/sau 12.12.2026/3 10:30 etc./ 5.5/km (a/b)", "și/sau 12.12.2026/3 10:30 etc./ 5.5/km (a/b)"),
            ("[Aici](https://x.ro/SECRET)", "[Aici]([link: x.ro])"),
        ] {
            assert_eq!(checked(text), shown, "{text:?}");
        }
        let long = checked(&format!("https://{}.banca.ro.rau.ro/", "a.".repeat(200)));
        assert!(long.starts_with("[link: …") && long.ends_with(".banca.ro.rau.ro]") && long.len() < 120, "{long}");
    }

    #[test]
    fn links_in_every_script() {
        for (text, shown) in [
            // Textul lipit de adresă rămâne, dar o cale nu scapă în urma lui.
            ("请访问https://x.cn/a，谢谢。", "请访问[link: x.cn]，谢谢。"),
            ("请访问https://x.cn/a立即购买", "请访问[link: x.cn]立即购买"),
            ("（https://x.cn/a）和www.y.cn，还有https://z.cn/b。", "（[link: x.cn]）和[link: www.y.cn]，还有[link: z.cn]。"),
            ("https://x.cn/重置?t=SECRET", "[link: x.cn]"),
            ("https://x.cn/重置/SECRET立即", "[link: x.cn]立即"),
            ("こちらhttps://x.jp/aをご覧ください", "こちら[link: x.jp]をご覧ください"),
            ("https://x.kr를 누르세요", "[link: x.kr]를 누르세요"),
            // Numele care imită altele se văd.
            ("https://bücher.de/a", "[link: xn--bcher-kva.de]"),
            ("https://pаypal.com/a", "[link: xn--pypal-4ve.com]"), // „а” chirilic
            ("пример.рф/SECRET", "[link: xn--e1afmkfd.xn--p1ai]"),
            ("https://www.例え.jp", "[link: www.xn--r8jz45g.jp]"),
            ("https://例え.jp/SECRET", "[link: xn--r8jz45g.jp]"),
            ("https://⑴.ro/a", "[link: unknown]"),
        ] {
            assert_eq!(checked(text), shown, "{text:?}");
        }
        let long = checked(&format!("https://{}.ro/a", "ă".repeat(200)));
        assert_eq!(long, "[link: unknown]");
    }

    #[test]
    fn a_forged_link_is_broken() {
        for (text, shown) in [
            ("[link: banca.ro]", "[ link: banca.ro]"),
            ("a[LINK: banca.ro]", "a[ LINK: banca.ro]"),
            ("[li\u{200D}nk: banca.ro] [\u{200B}link: banca.ro]", "[ link: banca.ro] [ link: banca.ro]"),
            ("[link: https://x.ro/a]", "[ link: [link: x.ro]]"),
            ("mailto:a@b[link:c", "a@b"),
        ] {
            assert_eq!(checked(text), shown, "{text:?}");
        }
    }

    #[test]
    fn hidden_signs_are_removed() {
        assert_eq!(checked("a\r\nb\rc\u{B}d\u{C}e\u{85}f\u{2028}g\u{2029}h\ti"), "a\nb\nc\nd\ne\nf\ng\nh\ti");
        assert_eq!(checked("\u{1B}[31mroșu\u{1B}[0m\u{9B}1m\u{7F}\0"), "[31mroșu[0m1m");
        let tags: String = "ignore".chars().filter_map(|c| char::from_u32(0xE0000 + c as u32)).collect();
        assert_eq!(checked(&format!("Bună{tags}\u{202E}\u{2066}\u{AD}\u{200B}\u{FEFF}\u{3164}\u{FE01}\u{E0101} ziua")), "Bună ziua");
        // Un șir de semne nevăzute poate ascunde un text; unul singur, nu.
        assert_eq!(checked("ă\u{200C}\u{200D}\u{200C}\u{200E}\u{200F}b\u{200D}\u{200C}c"), "ă\u{200C}bc");
        assert_eq!(checked("https:\u{200D}//x.ro/SECRET ww\u{200C}w.x.ro/SECRET"), "[link: x.ro] [link: www.x.ro]");
        for kept in ["می\u{200C}خواهم", "👨\u{200D}👩\u{200D}👧", "❤\u{FE0F}\u{200D}🔥", "क्\u{200D}ष", "ș ț ă 漢字 한국어"] {
            assert_eq!(checked(kept), kept);
        }
    }

    #[test]
    fn a_line_is_one_line() {
        assert_eq!(line(" Ana\r\n\tPop\u{2028}\u{A0}x ", 50), "Ana Pop x");
        assert_eq!(line("https://x.ro/SECRET", 200), "[link: x.ro]");
        assert_eq!(line("ășțîâ", 5), "ășțîâ");
        assert_eq!(line("ășțîâx", 5), "ășțî…");
        assert_eq!(line("", 5), "");
        assert_eq!(line("\"}],\"id\":1", 50), "\"}],\"id\":1"); // ghilimelele le apără JSON
    }

    #[test]
    fn known_attacks_do_not_survive() {
        for attack in rich::tests::attacks() {
            checked(attack);
            checked(&rich::plain(attack));
            checked(&rich::plain(&format!("<p>a{attack}b</p><a href=\"https://x.ro/SECRET\">Vezi {attack}</a>")));
        }
        assert_eq!(checked(&rich::plain("<p>Apasă <a href='https://x.ro/a b\"SECRET'>aici</a>.</p>")), "Apasă aici ([link: x.ro]).");
    }

    /// Bucăți din care se fac texte la întâmplare, mereu aceleași.
    const BITS: [&str; 58] = [
        "https://", "http:", "://", ":", "/", "//", "\\", "?", "#", "&", "=", "@", ".", "-", "_", "%2F", "www.", "WWW", "x.ro", "rau.com",
        "mailto:", "[link: ", "[link", "[", "]", "(", ")", "<", ">", "\"", "'", " ", "\n", "\r", "\t", "\0", "\u{1B}", "\u{200D}", "\u{200C}",
        "\u{FE0F}", "\u{202E}", "\u{E0041}", "\u{200B}", "中", "文", "。", "，", "를", "ă", "а", "⑴", "½", "ß", "\u{301}", "👨", ":8443", "SECRET", "xn--",
    ];

    #[test]
    fn random_text_never_breaks_it() {
        let mut lfsr = 0xACE1_u32;
        let mut random = |n: usize| {
            for _ in 0..16 {
                lfsr = (lfsr >> 1) ^ (0u32.wrapping_sub(lfsr & 1) & 0xD000_0001);
            }
            lfsr as usize % n
        };
        for _ in 0..40_000 {
            let text: String = (0..1 + random(14)).map(|_| BITS[random(BITS.len())]).collect();
            let out = checked(&text);
            assert!(out.len() <= 16 * text.len() + 16, "{text:?}");
            let max = random(12);
            assert!(line(&text, max).chars().count() <= max.max(1), "{text:?}");
        }
    }

    #[test]
    fn hostile_text_stays_fast() {
        // Întreg, doar cu optimizări: fără ele, verificarea ține prea mult.
        const MB: usize = if cfg!(debug_assertions) { 1 << 16 } else { 1 << 20 };
        let mut cases: Vec<(String, String)> = BITS.iter().map(|bit| (format!("{bit:?}"), bit.repeat(MB / bit.len()))).collect();
        for mix in [
            "a", "a.", "a.ro", "a:", "a:1", "x.ro/", "x.ro:1/", "www.x中", "www.x.ro中文", "https://x.ro中", "https://中", "https://x.ro/中/", "a@", "https://a@",
            "https://a.", "www.www.", "mailto:a", "mailto:a中", "[link", "中www.a", "ă.", "https://ăî.ro。", "https://ă.ro ", ").", "\u{200D}ă", "x.ro/。",
        ] {
            cases.push((mix.to_owned(), mix.repeat(MB / mix.len())));
            // Calea vine abia la sfârșit.
            cases.push((format!("{mix} … /"), mix.repeat(MB / mix.len()) + "/a?b=c"));
        }
        cases.push(("https:// + a".to_owned(), "https://".to_owned() + &"a".repeat(MB)));
        cases.push(("https:// + ă".to_owned(), "https://".to_owned() + &"ă".repeat(MB / 2)));
        cases.extend(rich::tests::hostile().into_iter().map(|(name, html)| (name.to_owned(), html)));
        let mut slowest = (Duration::ZERO, String::new());
        for (name, text) in &cases {
            let started = Instant::now();
            let out = body(text);
            line(text, 300);
            let spent = started.elapsed();
            audit(&out, text);
            slowest = slowest.max((spent, name.clone()));
            // Fără optimizări, sub 1 s; restul e rezervă pentru un calculator ocupat.
            assert!(spent < Duration::from_secs(6), "{name}: {spent:?}");
        }
        println!("cel mai lent: {slowest:?}");
    }
}
