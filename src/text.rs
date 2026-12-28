//! Operații pe text care nu depind de interfață.

use gtk::glib::{CharacterDecomposition, Unichar};

use crate::compose::Person;
use crate::i18n;

/// Literă mică, fără semne, dar numai la literele latine, ca în căutarea din baza de date.
/// O literă dă mereu o literă, deci pozițiile rămân aceleași.
pub(crate) fn fold(c: char) -> char {
    let c = c.to_lowercase().next().unwrap_or(c);
    if c.is_ascii() {
        return c;
    }
    let mut base = c;
    while let CharacterDecomposition::Pair(first, _) | CharacterDecomposition::Singleton(first) = base.decompose() {
        base = first;
    }
    if base.is_ascii_alphabetic() { base } else { c }
}

/// Textul fără semne pe literele latine, inclusiv cele scrise ca litere separate.
pub fn folded(text: &str) -> String {
    text.chars().filter(|c| !('\u{300}'..='\u{36F}').contains(c)).map(fold).collect()
}

/// `part` apare oriunde în text, indiferent de majuscule și de semne.
pub fn contains(text: &str, part: &str) -> bool {
    folded(text).contains(&folded(part))
}

/// Tot ce se caută e în text, după regula căutării din baza de date: fiecare cuvânt la începutul unuia din text,
/// iar dacă se caută și semne chinezești sau japoneze, oriunde.
pub fn has_all(text: &str, query: &str) -> bool {
    // Sigma de la sfârșitul unui cuvânt e aceeași literă.
    let [text, query] = [text, query].map(|text| folded(text).chars().map(|c| if c == 'ς' { 'σ' } else { c }).collect::<String>());
    let anywhere = query.contains(unspaced);
    query.split(|c: char| !c.is_alphanumeric()).all(|word| {
        text.match_indices(word).any(|(at, _)| anywhere || !text[..at].ends_with(char::is_alphanumeric))
    })
}

/// Un semn chinezesc sau japonez: acolo cuvintele se scriu fără spații între ele.
pub fn unspaced(c: char) -> bool {
    matches!(c, '\u{3005}'..='\u{3007}' | '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{3400}'..='\u{4DBF}'
                 | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF66}'..='\u{FF9F}' | '\u{20000}'..='\u{3FFFF}')
}

/// Zonele (în octeți) din `text` care încep un cuvânt cu unul dintre termenii căutați.
pub fn matches(text: &str, query: &str) -> Vec<(usize, usize)> {
    let terms: Vec<Vec<char>> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.chars().map(fold).collect())
        .collect();
    let chars: Vec<(usize, char)> = text.char_indices().map(|(i, c)| (i, fold(c))).collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let word_start = i == 0 || !chars[i - 1].1.is_alphanumeric() || unspaced(chars[i].1);
        let length = terms
            .iter()
            .filter(|t| {
                word_start
                    && chars.len() - i >= t.len()
                    && t.iter().zip(&chars[i..]).all(|(a, (_, b))| a == b)
            })
            .map(Vec::len)
            .max();
        match length {
            Some(n) => {
                let end = chars.get(i + n).map_or(text.len(), |(at, _)| *at);
                found.push((chars[i].0, end));
                i += n;
            }
            None => i += 1,
        }
    }
    found
}

/// Desparte mesajul de textul citat de la final (rândurile care încep cu `>`).
pub fn split_quote(body: &str) -> (&str, Option<&str>) {
    let mut start = body.len();
    let mut quoted = false;
    let mut end = body.len();
    for line in body.split_inclusive('\n').rev() {
        let begin = end - line.len();
        let text = line.trim();
        if text.starts_with('>') {
            quoted = true;
            start = begin;
        } else if !text.is_empty() {
            // „Pe 22 decembrie, Ana a scris:” aparține citatului.
            if quoted && opens_quote(text) {
                start = begin;
            }
            break;
        }
        end = begin;
    }
    if quoted {
        (body[..start].trim_end(), Some(body[start..].trim_end()))
    } else {
        (body, None)
    }
}

/// Un rând ca „Pe 22 decembrie, Ana a scris:”, în orice limbă.
pub fn opens_quote(text: &str) -> bool {
    text.trim_end().ends_with([':', '：'])
}

/// „1 mesaj”, „19 mesaje”, „20 de mesaje”, „101 mesaje”, „1.200 de mesaje”.
pub fn messages(n: usize) -> String {
    trn!(n, "1 mesaj", "{n} mesaje", "{n} de mesaje")
}

pub fn attachments(n: usize) -> String {
    trn!(n, "1 atașament", "{n} atașamente", "{n} de atașamente")
}

pub fn unread(n: usize) -> String {
    trn!(n, "1 necitit", "{n} necitite", "{n} necitite")
}

/// Cui i s-a scris, în locul expeditorului.
pub fn addressed(names: &str) -> String {
    trf!("Către: {who}", who = names)
}

/// Numele fără ce pune `addressed` în jurul lui.
pub fn bare(name: &str) -> &str {
    let around = addressed("\0");
    let (before, after) = around.split_once('\0').unwrap_or_default();
    name.strip_prefix(before).and_then(|name| name.strip_suffix(after)).unwrap_or(name)
}

/// Nu se știe dacă mesajul a plecat. După textul acesta își dă seama și fereastra de scris.
pub fn unconfirmed() -> &'static str {
    tr!("Legătura s-a întrerupt înainte de confirmare.")
}

/// Cu miile despărțite cum cere limba.
pub fn number(n: usize) -> String {
    let digits = n.to_string();
    let group = i18n::language().group(digits.len());
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(group);
        }
        out.push(c);
    }
    out
}

/// Inițialele pentru avatar: primul și ultimul cuvânt.
pub fn initials(name: &str) -> String {
    let words: Vec<char> = name
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
        .collect();
    let (first, last) = match words.as_slice() {
        [] => return "?".into(),
        [one] => (*one, None),
        [first, .., last] => (*first, Some(*last)),
    };
    first.to_uppercase().chain(last.into_iter().flat_map(char::to_uppercase)).collect()
}

/// „Ana Pop <ana@x.ro>, b@x.ro; c@x.ro” → persoane. Ce nu e adresă rămâne ca atare,
/// ca utilizatorul să vadă ce are de corectat.
pub fn parse_people(text: &str) -> Vec<Person> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' | ';' | '\n' if !quoted => parts.push(String::new()),
            c if c.is_control() => parts.last_mut().unwrap().push(' '),
            c => parts.last_mut().unwrap().push(c),
        }
    }
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('<') {
            Some((name, rest)) => Person {
                name: name.trim().to_owned(),
                email: rest.trim_end_matches('>').trim().to_owned(),
            },
            None => Person { name: String::new(), email: part.to_owned() },
        })
        .collect()
}

/// Mesajul pomenește un fișier atașat?
pub fn mentions_attachment(text: &str) -> bool {
    const ENGLISH: [&str; 2] = ["attach", "enclosed"];
    // traducere: începuturi de cuvinte care anunță un atașament, cu litere mici, fără semne pe literele latine, despărțite prin spațiu
    const DIRECT: &str = mark!("cuvinte" => "atasa atase anexa anexe");
    const SEND: [&str; 3] = ["trimit", "trimis", "trimet"];
    const THING: [&str; 9] =
        ["contract", "factur", "document", "fisier", "poze", "poza", "oferta", "cv", "raport"];
    let folded: String = text.chars().map(fold).collect();
    let direct: Vec<&str> = i18n::of(DIRECT).split_whitespace().collect();
    if direct.iter().any(|stem| stem.contains(unspaced) && folded.contains(stem)) {
        return true;
    }
    let romanian = i18n::language().code == "ro";
    let words: Vec<&str> =
        folded.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let starts = |word: &str, list: &[&str]| list.iter().any(|t| word.starts_with(t));
    words.iter().enumerate().any(|(i, word)| {
        starts(word, &direct)
            || starts(word, &ENGLISH)
            || (romanian && starts(word, &SEND) && words[i + 1..].iter().take(5).any(|w| starts(w, &THING)))
    })
}

/// Cum încep răspunsurile și mesajele redirecționate în alte programe și limbi. În Danemarca și
/// Norvegia „VS” e o redirecționare, iar în Finlanda un răspuns.
const REPLIES: [&str; 12] = ["Re", "AW", "SV", "VS", "Antw", "Odp", "RES", "RIF", "YNT", "回复", "答复", "返信"];
const FORWARDS: [&str; 9] = ["Fwd", "Fw", "WG", "VB", "RV", "ENC", "TR", "VS", "转发"];

/// Prefixul fără două puncte și ce urmează după el. Unele programe numără răspunsurile: „Re[2]:”.
fn prefixed(subject: &str) -> Option<(&str, &str)> {
    let (prefix, after) = subject.split_once([':', '：'])?;
    Some((prefix.split('[').next().unwrap_or(prefix).trim_end(), after))
}

fn among(word: &str, known: &[&str]) -> bool {
    known.iter().any(|k| word.eq_ignore_ascii_case(k))
}

/// „Re: Subiect”, fără să repete prefixul, nici când e scris în altă limbă. Al nostru e mereu „Re:” sau „Fwd:”.
pub fn with_prefix(prefix: &str, subject: &str) -> String {
    let same: &[&str] = if prefix.eq_ignore_ascii_case("Re:") { &REPLIES } else { &FORWARDS };
    let has = prefixed(subject.trim_start()).is_some_and(|(word, _)| among(word, same));
    if has { subject.to_owned() } else { format!("{prefix} {subject}").trim_end().to_owned() }
}

/// Cheie de ordonare alfabetică, fără diacritice, majuscule și semnele de la început.
/// Ce nu începe cu o literă stă înaintea literelor, cu un spațiu în față.
pub fn sort_key(text: &str) -> String {
    let key: String = folded(text).chars().skip_while(|c| !c.is_alphanumeric()).collect();
    if key.starts_with(char::is_alphabetic) { key } else { format!(" {key}") }
}

/// Cheia unui subiect, fără „Re:” și „Fwd:”, oricâte ar fi.
pub fn subject_key(subject: &str) -> String {
    let mut rest = subject.trim_start();
    while let Some((_, after)) = prefixed(rest).filter(|(word, _)| among(word, &REPLIES) || among(word, &FORWARDS)) {
        rest = after.trim_start();
    }
    sort_key(rest)
}

/// Litera sub care stă o cheie în listă, „#” pentru cifre și semne.
pub fn group(key: &str) -> String {
    match key.chars().next().filter(|c| c.is_alphabetic()) {
        Some(letter) => letter.to_uppercase().collect(),
        None => "#".to_owned(),
    }
}

/// „184 KB”, „2,1 MB”
pub fn size(bytes: u64) -> String {
    match bytes {
        0..1000 => trf!("{size} B", size = bytes),
        1000..1_000_000 => trf!("{size} KB", size = bytes.div_ceil(1000)),
        _ => trf!("{size} MB", size = format!("{:.1}", bytes as f64 / 1e6).replace('.', i18n::language().decimal.encode_utf8(&mut [0; 4]))),
    }
}

/// Caractere care pot întoarce textul de lângă ele: nume, linkuri și extensii false.
/// U+200E, U+200F și U+061C rămân, fiindcă sunt folosite firesc în ebraică și arabă.
pub fn turns_text(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Un antet de mesaj pe un singur rând, fără caractere care înșală, de cel mult `max` caractere.
pub fn header_line(text: &str, max: usize) -> String {
    let clean = text.replace(turns_text, "");
    let words = clean.split(|c: char| c.is_whitespace() || c.is_control()).filter(|w| !w.is_empty());
    let line = words.collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// Câte caractere din text arată un rând din listă.
const GLIMPSE: usize = 160;

/// Rânduri pe care le pun programele, nu oamenii.
const CHATTER: [&str; 17] = [
    "in your browser", "in browser", "în browser", "web version", "versiunea web", "versiunea online",
    "view online", "view this email", "support html", "suportă html", "html email", "html version",
    "html messages", "enable html", "multi-part message in mime", "email client", "having trouble viewing",
];

/// Începutul unui mesaj, pe un rând, pentru listă: fără adrese, coduri, linii despărțitoare și
/// textul citat. Gol când nu rămâne nimic de citit: mai bine nimic decât ceva de neînțeles.
pub fn glimpse(body: &str) -> String {
    const READ: usize = 32_000;
    if body.contains("-----BEGIN PGP MESSAGE") || body.trim_start().starts_with("BEGIN:VC") {
        return String::new();
    }
    let body = without_styles(&body[..body.floor_char_boundary(READ)]);
    let own = first_words(split_quote(&body).0, false);
    // Un mesaj doar redirecționat are numai text citat.
    if own.is_empty() { first_words(&body, true) } else { own }
}

fn first_words(body: &str, quoted: bool) -> String {
    let (mut out, mut count) = (String::new(), 0);
    for line in body.lines() {
        let mut line = line.trim();
        if line.starts_with('>') {
            if !quoted {
                continue;
            }
            line = line.trim_start_matches(['>', ' ']);
        }
        if is_machinery(line) {
            continue;
        }
        let mut line = without_pictures(line);
        if line.contains("](") {
            line = line.replace('[', ""); // „[text](adresă)”
        }
        for word in line.split_whitespace() {
            let Some(word) = readable(word) else { continue };
            if !out.is_empty() {
                out.push(' ');
                count += 1;
            }
            // Un cuvânt fără sfârșit nu umple mai mult decât rândul.
            out.extend(word.chars().take(GLIMPSE).inspect(|_| count += 1));
            if count >= GLIMPSE {
                return out;
            }
        }
    }
    let letters = out.chars().filter(|c| c.is_alphanumeric()).take(2).count();
    if letters < 2 { String::new() } else { out }
}

/// Un rând despre felul în care e făcut mesajul: delimitatoare și antete MIME, PGP, „vezi în browser”.
fn is_machinery(line: &str) -> bool {
    let boundary = line.strip_prefix("--").is_some_and(|b| b.len() >= 8 && !b.contains(' '));
    let field = |name: &str| line.get(..name.len()).is_some_and(|start| start.eq_ignore_ascii_case(name));
    boundary
        || line.starts_with("-----BEGIN")
        || ["content-", "mime-version:", "hash: sha", "boundary=", "charset=", "@import", "@charset"].iter().any(|n| field(n))
        || (line.len() < 160 && {
            let line = line.to_lowercase();
            CHATTER.iter().any(|known| line.contains(known))
        })
}

/// „[image: Sigla]” și „[cid:…]”, puse de programe în locul pozelor.
fn without_pictures(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find('[') {
        let inside = &rest[at + 1..];
        let picture = ["image:", "cid:", "http"].iter().any(|p| inside.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p)));
        let end = inside.find(']').filter(|_| picture);
        out.push_str(&rest[..at]);
        match end {
            Some(end) => rest = &inside[end + 1..],
            None => {
                out.push('[');
                rest = inside;
            }
        }
    }
    out + rest
}

/// Cuvântul așa cum se arată, sau None dacă e o adresă, un cod ori doar semne.
fn readable(word: &str) -> Option<String> {
    let unseen = |c: char| {
        c.is_control() || turns_text(c)
            || matches!(c, '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{115F}' | '\u{1160}' | '\u{180E}' | '\u{200B}' | '\u{200C}'
                         | '\u{200E}' | '\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{3164}' | '\u{FEFF}')
    };
    let mut word = word.replace(unseen, "");
    if word.contains('&') {
        for (code, plain) in [("&nbsp;", ""), ("&zwnj;", ""), ("&#847;", ""), ("&#8199;", ""), ("&shy;", ""), ("&amp;", "&")] {
            word = word.replace(code, plain);
        }
    }
    // Un link scris ca „[text](adresă)” rămâne cu textul.
    let word = word.split("](").next().unwrap_or_default().trim_matches('*');
    let lower = word.to_ascii_lowercase();
    let address = lower.contains("://") || ["www.", "mailto:", "cid:"].iter().any(|p| lower.trim_start_matches(['(', '<', '[']).starts_with(p));
    let code = word.is_ascii() && word.len() > 40;
    let signs = word.chars().count() > 2 && !word.chars().any(char::is_alphanumeric) && word.is_ascii();
    let bad = word.is_empty() || address || code || signs || word.contains('\u{FFFD}');
    (!bad).then(|| word.to_owned())
}

/// Textul fără regulile CSS și bucățile de cod rămase în el, chiar tăiate la jumătate.
fn without_styles(text: &str) -> String {
    // „nume: valoare”, cu sau fără ghilimele, ori alt bloc deschis imediat.
    let code = |inside: &str| {
        let inside = inside.trim_start();
        let name = inside.split([':', ';', '{', '}']).next().unwrap_or_default();
        let after = inside.as_bytes().get(name.len());
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '"' | '\'' | '@' | '$');
        let name = name.trim();
        inside.starts_with("/*") || (after == Some(&b':') && !name.is_empty() && name.chars().all(plain))
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let inside = &rest[open + 1..];
        let media = rest[..open].trim_start().starts_with('@') || rest[..open].contains("@media");
        if !media && !code(inside) {
            out.push_str(&rest[..=open]);
            rest = inside;
            continue;
        }
        // Selectorul începe pe rândul lui sau, după o virgulă, pe cele de deasupra.
        let mut start = open;
        loop {
            start = rest[..start].rfind(['\n', '}', ';']).unwrap_or(0);
            if !(rest[start..].starts_with('\n') && rest[..start].trim_end().ends_with(',')) {
                break;
            }
        }
        out.push_str(&rest[..start]);
        out.push('\n');
        let mut depth = 1;
        let end = inside.bytes().position(|b| {
            depth += i32::from(b == b'{') - i32::from(b == b'}');
            depth == 0
        });
        rest = end.map_or("", |end| &inside[end + 1..]);
    }
    out + rest
}

/// Aceeași cutie poștală? Punctele și „+eticheta” se ignoră doar unde știm sigur regula.
pub fn same_mailbox(a: &str, b: &str) -> bool {
    fn plain(email: &str) -> String {
        let email = email.trim().to_ascii_lowercase();
        let Some((local, domain)) = email.rsplit_once('@') else { return email };
        let local = local.split('+').next().unwrap_or(local);
        match domain {
            "gmail.com" | "googlemail.com" => format!("{}@gmail.com", local.replace('.', "")),
            "icloud.com" | "me.com" | "mac.com" => format!("{local}@icloud.com"),
            _ => email,
        }
    }
    plain(a) == plain(b)
}

/// Peste atât, un rând se taie la afișare, iar un cuvânt nu mai e link: GTK are nevoie
/// de timp pătratic pe rânduri lungi.
const LONG: usize = 2_000;

fn ends_word(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '„' | '”')
}

/// Peste atâtea rânduri, fereastra s-ar opri de fiecare dată când se deschide mesajul.
pub const MAX_LINES: usize = 10_000;

/// Textul unui mesaj, gata de afișat fără să blocheze fereastra. Cel salvat rămâne întreg.
/// Rândurile se despart doar cu `\n`: altfel, într-un răspuns citat, ce urmează după alt
/// despărțitor ar părea scris de utilizator.
pub fn displayable(body: &str) -> String {
    const MAX: usize = 200_000;
    // GTK nu acceptă caracterul NUL în text.
    let body = body.replace(|c: char| c == '\0' || turns_text(c), "");
    let body = body.replace("\r\n", "\n").replace(['\r', '\x0B', '\x0C', '\u{85}', '\u{2028}', '\u{2029}'], "\n");
    let mut lines = 0;
    let mut out = String::with_capacity(body.len().min(MAX + 4 * LONG));
    for line in body.split_inclusive('\n') {
        let mut rest = line;
        loop {
            lines += 1;
            if out.len() > MAX || lines > MAX_LINES {
                out.push('\n');
                out.push_str(tr!("(mesajul e prea lung; restul nu se afișează)"));
                return out;
            }
            let Some((cut, _)) = rest.char_indices().nth(LONG) else { break };
            let space = rest[..cut].char_indices().rev().find(|(_, c)| ends_word(*c));
            let cut = space.map_or(cut, |(at, c)| at + c.len_utf8());
            out.push_str(&rest[..cut]);
            out.push('\n');
            rest = &rest[cut..];
        }
        out.push_str(rest);
    }
    out
}

/// Zonele (în octeți) din text care sunt adrese web sau de email, cu ținta lor.
pub fn links(text: &str) -> Vec<(usize, usize, String)> {
    let mut found = Vec::new();
    let mut at = 0;
    for word in text.split_inclusive(ends_word) {
        let start = at;
        at += word.len();
        if word.len() >= LONG {
            continue; // o adresă tăiată ar duce în altă parte
        }
        let lead = word.len() - word.trim_start_matches(['(', '[', '{', '\'']).len();
        let inner = &word[lead..];
        let mut end = inner
            .trim_end_matches(ends_word)
            .trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', ']', '}'])
            .len();
        // O paranteză închisă rămâne doar dacă adresa are și perechea ei.
        let count = |c: char| inner[..end].matches(c).count();
        let mut extra = count(')').saturating_sub(count('('));
        while extra > 0 && inner[..end].ends_with(')') {
            end -= 1;
            extra -= 1;
        }
        let link = &inner[..end];
        let lower = link.to_ascii_lowercase();
        let host = |s: &str| s.split(['/', '?', '#']).next().is_some_and(|h| h.contains('.') || h.starts_with("localhost"));
        let target = if let Some(rest) = lower.strip_prefix("https://").or(lower.strip_prefix("http://")) {
            host(rest).then(|| link.to_owned())
        } else if lower.starts_with("www.") && lower.len() > 6 {
            Some(format!("https://{link}"))
        } else if let Some(address) = lower.strip_prefix("mailto:").map(|_| &link[7..]) {
            crate::compose::valid_address(address.split('?').next().unwrap_or_default()).map(|_| link.to_owned())
        } else if link.contains('.') {
            crate::compose::valid_address(link).map(|_| format!("mailto:{link}"))
        } else {
            None
        };
        if let Some(target) = target {
            found.push((start + lead, start + lead + end, target));
        }
    }
    found
}

/// O adresă `mailto:` desfăcută: destinatari, cc, bcc, subiect, text.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mailto {
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub bcc: Vec<Person>,
    pub subject: String,
    pub body: String,
}

/// Alte câmpuri (de exemplu `attach`) se ignoră: un link nu are voie să atașeze fișiere.
pub fn mailto(uri: &str) -> Option<Mailto> {
    let scheme = uri.get(..7)?;
    if !scheme.eq_ignore_ascii_case("mailto:") {
        return None;
    }
    let clean = |text: &str| text.replace(|c: char| c == '\0' || turns_text(c), "");
    let uri = &clean(uri);
    let (address, query) = uri[7..].split_once('?').unwrap_or((&uri[7..], ""));
    let mut out = Mailto { to: parse_people(&unescape(address.trim_start_matches('/'))), ..Default::default() };
    for field in query.split('&') {
        let (key, value) = field.split_once('=').unwrap_or((field, ""));
        let value = unescape(value);
        match key.to_ascii_lowercase().as_str() {
            "to" => out.to.extend(parse_people(&value)),
            "cc" => out.cc.extend(parse_people(&value)),
            "bcc" => out.bcc.extend(parse_people(&value)),
            "subject" => out.subject = clean(&value).replace(['\r', '\n'], " "),
            "body" => out.body = clean(&value).replace("\r\n", "\n"),
            _ => {}
        }
    }
    Some(out)
}

/// `%20` → spațiu. Plusul rămâne plus, cum cere RFC 6068.
fn unescape(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_keys_ignore_what_people_ignore() {
        assert_eq!(sort_key("„Țiglă” Șerban"), "tigla” serban");
        assert_eq!(sort_key("S\u{326}erban"), "serban");
        assert_eq!(subject_key(" RE: Fwd:Re[2]: Înghețată"), "inghetata");
        assert_eq!(subject_key("Reguli: noi"), "reguli: noi");
        assert_eq!(subject_key("Re:"), " ");
        assert!(sort_key("½ preț") < sort_key("Ana"));
        let groups = ["Ștefan", "stea", "2 mere", "", "жук"].map(|t| group(&sort_key(t)));
        assert_eq!(groups, ["S", "S", "#", "#", "Ж"]);
    }

    #[test]
    fn highlights_like_the_search() {
        let text = "Țiglele, țigle și Ștefan";
        let found = |q| matches(text, q).into_iter().map(|(a, b)| &text[a..b]).collect::<Vec<_>>();
        assert_eq!(found("tigl"), ["Țigl", "țigl"]);
        assert_eq!(found("stef si"), ["și", "Ștef"]);
        assert!(found("gle").is_empty()); // doar început de cuvânt, ca în baza de date
        assert!(found("").is_empty());
    }

    #[test]
    fn glimpse_shows_only_words() {
        for (body, shown) in [
            ("Bună,\r\n\r\nfactura  e gata.\r\n", "Bună, factura e gata."),
            ("Da, vin.\n\nPe 22 dec., Ana a scris:\n> Vii?\n", "Da, vin."),
            ("> Vii?\n> Ana", "Vii? Ana"),
            ("View this email in your browser\nhttps://t.x.ro/c?id=1\n\nReduceri (https://t.x.ro/a?u=9) azi", "Reduceri azi"),
            ("[image: Logo Magazin]\n<https://x.ro/a>\n=====\n* * *\nSalut [Ana]", "Salut [Ana]"),
            ("[Vezi oferta](https://t.x.ro/c?id=1) *acum*", "Vezi oferta acum"),
            ("body, td {\n margin: 0;\n}\n@media (max-width: 600px) { .a { color: red } }\n.b{x:y}Salut!", "Salut!"),
            ("a,\nb,\ntd { margin:0 }\nBună", "Bună"),
            (".mj { margin: 0; padding", ""),
            ("{\"@context\": \"http://schema.org\", \"a\": {\"b\": 1}}\nComanda", "Comanda"),
            ("Dragă {nume}, bun venit", "Dragă {nume}, bun venit"),
            ("--_000_abcdef12345\nContent-Type: text/plain; charset=\"utf-8\"\nContent-Transfer-Encoding: 8bit\n\nText", "Text"),
            ("-----BEGIN PGP MESSAGE-----\n\nhQEMA", ""),
            ("BEGIN:VCALENDAR\nVERSION:2.0", ""),
            ("\u{34F} \u{200C} &nbsp; &#847;&zwnj; Știri\u{202E}", "Știri"),
            ("dGhpcyBpcyBub3QgdGV4dCBhdCBhbGwgYnV0IGJhc2U2NA== ok", "ok"),
            ("caract\u{FFFD}re stricate", "stricate"),
            ("https://x.ro/a", ""), ("...", ""), ("", ""),
            ("これは長い日本語のテキストで、単語の間にスペースがありませんが、それでも読めるはずです。", "これは長い日本語のテキストで、単語の間にスペースがありませんが、それでも読めるはずです。"),
        ] {
            assert_eq!(glimpse(body), shown, "{body:?}");
        }
        assert!(glimpse(&"cuvânt ".repeat(1000)).chars().count() < GLIMPSE + 10);
        let started = std::time::Instant::now();
        for hostile in ["{", "a:{", "[image:", "@media{", ",\n", "a{b:", "}{a:b", "\n,\n{"] {
            glimpse(&hostile.repeat(200_000));
        }
        assert!(started.elapsed().as_secs() < 2);
    }

    #[test]
    fn quote_is_split_from_reply() {
        let (text, quote) = split_quote("Da, vin.\n\nPe 22 dec., Ana a scris:\n> Vii?\n>\n> Ana\n");
        assert_eq!(text, "Da, vin.");
        assert_eq!(quote, Some("Pe 22 dec., Ana a scris:\n> Vii?\n>\n> Ana"));
        assert_eq!(split_quote("> citat\nrăspuns").1, None);
        assert_eq!(split_quote("Lista:\n- a"), ("Lista:\n- a", None));
    }

    #[test]
    fn people_from_text() {
        let p = |name: &str, email: &str| Person { name: name.into(), email: email.into() };
        assert_eq!(
            parse_people("\"Pop, Ana\" <ana@x.ro>, b@x.ro;mihai\n"),
            [p("Pop, Ana", "ana@x.ro"), p("", "b@x.ro"), p("", "mihai")]
        );
        assert!(parse_people(" , ;").is_empty());
    }

    #[test]
    fn attachment_mentions() {
        for yes in ["Vezi fișierul atașat.", "Îți trimit și contractul semnat.", "See attached"] {
            assert!(mentions_attachment(yes), "{yes}");
        }
        for no in ["Îți trimit salutări.", "Contractul e semnat.", ""] {
            assert!(!mentions_attachment(no), "{no}");
        }
    }

    #[test]
    fn links_in_text() {
        let t = "Vezi (https://ro.wikipedia.org/wiki/Iași_(oraș)), www.exemplu.ro. Scrie la ana@x.ro! http://nimic javascript:x a@b";
        let found: Vec<_> = links(t).into_iter().map(|(a, b, to)| (t[a..b].to_owned(), to)).collect();
        let same = |s: &str| (s.to_owned(), s.to_owned());
        assert_eq!(found, [
            same("https://ro.wikipedia.org/wiki/Iași_(oraș)"),
            ("www.exemplu.ro".into(), "https://www.exemplu.ro".into()),
            ("ana@x.ro".into(), "mailto:ana@x.ro".into()),
        ]);
    }

    #[test]
    fn hostile_text_stays_fast_and_honest() {
        let started = std::time::Instant::now();
        assert!(links(&format!("www.x{}", ")".repeat(80_000))).is_empty());
        links(&format!("www.x{} ", ")".repeat(1_900)).repeat(100));
        assert!(started.elapsed().as_secs() < 2);
        let long = displayable(&"a".repeat(50_000));
        assert!(long.lines().all(|l| l.chars().count() <= LONG));
        assert!(links(&displayable(&format!("https://x.ro/{}", "a".repeat(9_000)))).is_empty());
        assert_eq!(displayable("Bună\n\nziua"), "Bună\n\nziua");
        assert!(displayable(&"cuvânt ".repeat(100_000)).ends_with("nu se afișează)"));
        assert_eq!(displayable("a\u{202E}b\0"), "ab");
        // Un citat se face rând cu rând, deci niciun alt despărțitor nu are voie să rămână.
        assert_eq!(displayable("a\rb\r\nc\u{85}d\u{2028}e\u{2029}f\x0Cg\x0Bh\n"), "a\nb\nc\nd\ne\nf\ng\nh\n");
        let many = displayable(&"a\n".repeat(100_000));
        assert!(many.lines().count() <= MAX_LINES + 2 && many.ends_with("nu se afișează)"));
        assert_eq!(displayable(&"a\n".repeat(MAX_LINES)).lines().count(), MAX_LINES);
        assert_eq!(header_line(" Factur\u{202E}a\r\n nouă ", 50), "Factura nouă");
        assert_eq!(header_line("abcdef", 3), "abc…");
        assert!(same_mailbox("Ion.Pop+x@gmail.com", "ionpop@googlemail.com"));
        assert!(same_mailbox("ana@me.com", "ana@icloud.com"));
        assert!(!same_mailbox("ion.pop@firma.ro", "ionpop@firma.ro"));
    }

    #[test]
    fn mailto_links() {
        let m = mailto("mailto:ana@x.ro,b@x.ro?subject=Bun%C4%83%20ziua&cc=c@x.ro&body=a%0D%0Ab+c&attach=/etc/passwd").unwrap();
        assert_eq!((m.to.len(), m.cc.len(), m.subject.as_str(), m.body.as_str()), (2, 1, "Bună ziua", "a\nb+c"));
        assert_eq!(mailto("https://x.ro"), None);
        assert_eq!(mailto("mailto:a@b.ro?body=abc%00def&subject=x%00y").map(|m| m.subject + &m.body).unwrap(), "xyabcdef");
        assert_eq!(mailto("mailto:").unwrap(), Mailto::default());
        assert_eq!(with_prefix("Re:", "RE: x"), "RE: x");
        assert_eq!(with_prefix("Re:", ""), "Re:");
        assert_eq!(size(184_000), "184 KB");
        assert_eq!(size(2_100_000), "2,1 MB");
    }

    #[test]
    fn romanian_counts() {
        let all: Vec<_> = [0, 1, 2, 19, 20, 101, 119, 235, 1200].map(messages).into();
        assert_eq!(all, ["0 mesaje", "1 mesaj", "2 mesaje", "19 mesaje", "20 de mesaje",
            "101 mesaje", "119 mesaje", "235 de mesaje", "1.200 de mesaje"]);
    }

    #[test]
    fn numbers_and_sizes_in_other_languages() {
        let all = |code| i18n::testing::with(code, || [number(999), number(1200), number(1_234_567), size(999), size(2_100_000)].join("; "));
        assert_eq!(all("en"), "999; 1,200; 1,234,567; 999 B; 2.1 MB");
        assert!(all("fr").starts_with("999; 1\u{202F}200; 1\u{202F}234\u{202F}567; ") && all("fr").contains("2,1"));
        assert!(all("es").starts_with("999; 1200; 1.234.567; "));
        assert_eq!(i18n::testing::with("en", || [1, 2].map(messages)), ["1 message", "2 messages"]);
        assert_eq!([1, 2, 20].map(unread), ["1 necitit", "2 necitite", "20 necitite"]);
    }

    #[test]
    fn marks_are_folded_only_on_latin_letters() {
        assert_eq!("éüșţłßйёÉếİ한ア".chars().map(fold).collect::<String>(), "eustłßйёeei한ア");
        assert_eq!(matches("Herr Müller", "muller"), [(5, 12)]);
        // Între semnele chinezești nu sunt spații, deci un cuvânt poate începe oriunde.
        assert_eq!(matches("明日の会議", "会議"), [(9, 15)]);
    }

    #[test]
    fn prefixes_of_other_languages() {
        for kept in ["AW: x", "Sv: x", "Antw: x", "RE : x", "Re[2]: x", "回复：x"] {
            assert_eq!(with_prefix("Re:", kept), kept);
        }
        assert_eq!(with_prefix("Re:", "WG: x"), "Re: WG: x");
        assert_eq!((with_prefix("Fwd:", "WG: x"), with_prefix("Fwd:", "AW: x")), ("WG: x".into(), "Fwd: AW: x".into()));
        assert_eq!(with_prefix("Re:", "Răspuns: x"), "Re: Răspuns: x");
        assert_eq!(subject_key("AW: WG: Re: 回复：Preis"), "preis");
    }

    #[test]
    fn texts_that_are_also_data() {
        for code in ["ro", "en", "de"] {
            i18n::testing::with(code, || {
                assert_eq!(bare(&addressed("Ana, Ion")), "Ana, Ion");
                assert_eq!(bare("Ana"), "Ana");
                assert!(mentions_attachment("See the attached file"));
            });
        }
        assert_eq!(addressed("Ana"), "Către: Ana");
        assert!(!i18n::testing::with("en", || mentions_attachment("Îți trimit contractul")));
        assert_eq!(split_quote("好\n\n安娜写道：\n> 你好").0, "好");
        assert!(unconfirmed().ends_with('.'));
    }

    #[test]
    fn avatar_initials() {
        assert_eq!(initials("Ioana Maria Șerban"), "IȘ");
        assert_eq!(initials("github"), "G");
        assert_eq!(initials("„”"), "?");
    }
}
