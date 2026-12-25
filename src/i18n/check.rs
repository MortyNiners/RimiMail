//! Verifică traducerile față de textele din cod. `UPDATE_PO=1 cargo test i18n` rescrie întâi fișierele
//! .po, intrarea din meniu și metainfo; fără el, testele doar compară.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use super::{LANGUAGES, Language, Rule, SYSTEM};
use crate::po::{self, CONTEXT, Entry};

// --- textele din cod ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Text(String),
    Word(String),
    Sign(char),
    /// Un comentariu „// traducere: …”, pentru următorul text.
    Note(String),
}

/// Codul Rust, cât trebuie ca să se deosebească textele de rest.
fn tokens(code: &str) -> Vec<Token> {
    let chars: Vec<char> = code.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && at(i + 1) == '/' {
            let line: String = chars[i..].iter().take_while(|c| **c != '\n').collect();
            i += line.chars().count();
            if let Some(note) = line.strip_prefix("// traducere: ") {
                out.push(Token::Note(note.to_owned()));
            }
        } else if c == '/' && at(i + 1) == '*' {
            let mut depth = 0;
            loop {
                match (at(i), at(i + 1)) {
                    ('/', '*') => (depth, i) = (depth + 1, i + 2),
                    ('*', '/') => (depth, i) = (depth - 1, i + 2),
                    _ => i += 1,
                }
                if depth == 0 || i >= chars.len() {
                    break;
                }
            }
        } else if c == '"' {
            let (text, end) = quoted(&chars, i + 1);
            out.push(Token::Text(text));
            i = end;
        } else if c == '\'' {
            // 'a' sau '\n' e un semn; 'a fără apostrof la sfârșit e o durată de viață.
            if at(i + 1) == '\\' {
                i += 3;
                while i < chars.len() && at(i) != '\'' {
                    i += 1;
                }
                i += 1;
            } else {
                i += if at(i + 2) == '\'' { 3 } else { 1 };
            }
        } else if word(c) {
            let start = i;
            while word(at(i)) {
                i += 1;
            }
            let name: String = chars[start..i].iter().collect();
            let hashes = chars[i..].iter().take_while(|c| **c == '#').count();
            if matches!(name.as_str(), "r" | "br" | "cr") && at(i + hashes) == '"' {
                let from = i + hashes + 1;
                let end = (from..chars.len())
                    .find(|&e| chars[e] == '"' && chars[e + 1..].iter().take_while(|c| **c == '#').count() >= hashes)
                    .unwrap_or(chars.len());
                out.push(Token::Text(chars[from..end].iter().collect()));
                i = end + 1 + hashes;
            } else if !matches!(name.as_str(), "b" | "c") || !matches!(at(i), '"' | '\'') {
                out.push(Token::Word(name));
            }
        } else {
            if !c.is_whitespace() {
                out.push(Token::Sign(c));
            }
            i += 1;
        }
    }
    out
}

/// Un text obișnuit, de după ghilimele, și locul de după el.
fn quoted(chars: &[char], mut i: usize) -> (String, usize) {
    let mut text = String::new();
    while i < chars.len() && chars[i] != '"' {
        if chars[i] != '\\' {
            text.push(chars[i]);
            i += 1;
            continue;
        }
        let sign = chars.get(i + 1).copied().unwrap_or('\0');
        i += 2;
        match sign {
            'n' => text.push('\n'),
            't' => text.push('\t'),
            'r' => text.push('\r'),
            '0' => text.push('\0'),
            'x' => {
                let code: String = chars[i..].iter().take(2).collect();
                text.extend(u8::from_str_radix(&code, 16).map(char::from));
                i += 2;
            }
            'u' => {
                let code: String = chars[i + 1..].iter().take_while(|c| **c != '}').collect();
                text.extend(u32::from_str_radix(&code, 16).ok().and_then(char::from_u32));
                i += code.chars().count() + 2;
            }
            '\n' => {
                while chars.get(i).is_some_and(|c| c.is_whitespace()) {
                    i += 1;
                }
            }
            other => text.push(other),
        }
    }
    (text, i + 1)
}

/// Un text de tradus, cu toate locurile în care apare.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Message {
    context: Option<String>,
    id: String,
    /// A doua și a treia formă din română.
    plural: Option<[String; 2]>,
    /// Numele date de `trf!` și `trn!`; None la `tr!` și `mark!`.
    names: Option<BTreeSet<String>>,
    files: BTreeSet<String>,
    notes: BTreeSet<String>,
}

impl Message {
    fn key(&self) -> String {
        match &self.context {
            Some(context) => format!("{context}{CONTEXT}{}", self.id),
            None => self.id.clone(),
        }
    }

    /// Ce trebuie să apară în fiecare traducere.
    fn names(&self) -> BTreeSet<String> {
        names(self.plural.as_ref().map_or(&self.id, |[_, many]| many))
    }

    /// `tr!` sau `mark!` cu {nume}: pe ecran ar apărea chiar acoladele.
    fn unfilled(&self) -> bool {
        self.names.is_none() && !self.names().is_empty()
    }
}

/// Un text care nu trece prin traduceri.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Loose {
    file: String,
    text: String,
    /// Dat unei funcții care îl arată.
    shown: bool,
}

const MACROS: [&str; 4] = ["tr", "mark", "trf", "trn"];
/// Ce se scrie aici ajunge în jurnal sau nicăieri.
const UNSEEN: [&str; 21] = [
    "eprintln!", "eprint!", "panic!", "unreachable!", "todo!", "assert!", "assert_eq!", "assert_ne!", "debug_assert!", "debug_assert_eq!",
    "matches!", "env!", "include_str!", "include_bytes!", "include!", "expect", "#", "resources_register_include!", "add_css_class",
    "remove_css_class", "has_css_class",
];
/// La fel, dar numai în fișierul lor: în altele, același nume poate fi al unei funcții care arată ceva.
const UNSEEN_IN: [(&str, &[&str]); 2] = [
    ("src/store.rs", &["execute", "execute_batch", "prepare", "prepare_cached", "query_row", "pragma_update"]),
    ("src/ui/web_view.rs", &["fail"]),
];
/// Prin ele textul trece neschimbat până la funcția care îl arată.
const THROUGH: [&str; 7] = ["Some", "format!", "concat!", "from", "unwrap_or", "map_or", "then_some"];
/// Funcțiile care arată un text și locul lui între argumente.
const SHOWING: [(&str, &[usize]); 24] = [
    ("label", &[0]), ("button", &[0]), ("link", &[0]), ("paragraph", &[0]), ("band", &[2, 3]), ("empty", &[1, 2]), ("toast", &[0]),
    ("entry", &[0, 1]), ("field", &[0]), ("search_field", &[0]), ("set_text", &[0]), ("set_title", &[0]), ("set_tooltip_text", &[0]),
    ("title", &[0]), ("tooltip_text", &[0]), ("icon_button", &[1]), ("menu_action", &[1]), ("menu_choice", &[0]), ("section", &[0]),
    ("set_label", &[0]), ("placeholder_text", &[0]), ("add_response", &[1]),
    // gtk::accessible::Property
    ("Label", &[0]), ("Description", &[0]),
];

/// O paranteză deschisă: a cui e și al câtelea argument urmează.
struct Open {
    sign: char,
    name: String,
    argument: usize,
}

fn unseen(file: &str, name: &str) -> bool {
    UNSEEN.contains(&name) || UNSEEN_IN.iter().any(|(only, names)| *only == file && names.contains(&name))
}

/// Un literal dat unei funcții care îl arată, direct sau prin `Some(…)`, `format!(…)`, `if … { … }`.
fn is_shown(open: &[Open], text: &str) -> bool {
    let mut pair = None; // locul în perechea (răspuns, text) din `add_responses`
    for o in open.iter().rev() {
        if matches!(o.name.as_str(), "trf!" | "trn!") {
            return true; // o valoare pusă într-un text
        }
        if o.name == "add_responses" {
            return pair == Some(1);
        }
        if let Some((name, at)) = SHOWING.iter().find(|(name, _)| *name == o.name) {
            // Meniurile au iconița pe primul loc, iar alegerea contului, o literă.
            return at.contains(&o.argument) && !(*name == "entry" && o.argument == 0 && is_icon(text));
        }
        if o.sign != '{' && !o.name.is_empty() && !THROUGH.contains(&o.name.as_str()) {
            return false;
        }
        if o.sign == '(' && o.name.is_empty() {
            pair = Some(o.argument);
        }
    }
    false
}

fn read(file: &str, code: &str) -> (Vec<Message>, Vec<Loose>) {
    let tokens = tokens(code);
    let sign = |i: usize, c: char| tokens.get(i) == Some(&Token::Sign(c));
    let is = |i: usize, w: &str| matches!(tokens.get(i), Some(Token::Word(word)) if word == w);
    let (mut messages, mut loose) = (Vec::new(), Vec::new());
    let mut open: Vec<Open> = Vec::new();
    let mut taken = BTreeSet::new();
    let mut notes = BTreeSet::new();
    let mut i = 0;
    while i < tokens.len() {
        // `#[cfg(test)] mod … { … }` se sare cu totul.
        if sign(i, '#') && sign(i + 1, '[') && is(i + 2, "cfg") && is(i + 4, "test") && sign(i + 6, ']') {
            // „pub” și „pub(crate)” nu schimbă nimic.
            let after = if is(i + 7, "pub") { i + 8 } else { i + 7 };
            let module = if sign(after, '(') { closing(&tokens, after) + 1 } else { after };
            if is(module, "mod") && sign(module + 2, '{') {
                i = closing(&tokens, module + 2) + 1;
                continue;
            }
        }
        match &tokens[i] {
            Token::Note(note) => {
                notes.insert(note.clone());
            }
            Token::Word(word) if MACROS.contains(&word.as_str()) && sign(i + 1, '!') && sign(i + 2, '(') => {
                if let Some((mut message, used)) = message(&tokens, i + 3, word) {
                    taken.extend(used);
                    message.files.insert(file.to_owned());
                    message.notes = std::mem::take(&mut notes);
                    messages.push(message);
                }
            }
            Token::Sign(sign @ ('(' | '[' | '{')) => {
                let name = match i.checked_sub(1).map(|before| &tokens[before]) {
                    Some(Token::Word(name)) => name.clone(),
                    Some(Token::Sign('!')) => match i.checked_sub(2).map(|before| &tokens[before]) {
                        Some(Token::Word(name)) => format!("{name}!"),
                        _ => "#".to_owned(), // #![…]
                    },
                    Some(Token::Sign('#')) => "#".to_owned(),
                    _ => String::new(),
                };
                open.push(Open { sign: *sign, name, argument: 0 });
            }
            Token::Sign(')' | ']' | '}') => {
                open.pop();
            }
            Token::Sign(',') => {
                if let Some(last) = open.last_mut() {
                    last.argument += 1;
                }
            }
            Token::Text(text) if !taken.contains(&i) && !open.iter().any(|o| unseen(file, &o.name)) => {
                let compared = i > 1 && sign(i - 1, '=') && (sign(i - 2, '=') || sign(i - 2, '!'));
                loose.push(Loose { file: file.to_owned(), text: text.clone(), shown: is_shown(&open, text) && !compared });
            }
            _ => {}
        }
        i += 1;
    }
    (messages, loose)
}

/// Locul parantezei care o închide pe cea de la `start`.
fn closing(tokens: &[Token], start: usize) -> usize {
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate().skip(start) {
        match token {
            Token::Sign('(' | '[' | '{') => depth += 1,
            Token::Sign(')' | ']' | '}') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return i;
        }
    }
    tokens.len()
}

/// Textul unui macro, de la primul argument, și locurile literalelor lui.
fn message(tokens: &[Token], start: usize, name: &str) -> Option<(Message, Vec<usize>)> {
    let end = closing(tokens, start - 1);
    // Argumentele, despărțite de virgulele care nu sunt în alte paranteze.
    let mut arguments = vec![start];
    let mut depth = 0;
    for (i, token) in tokens.iter().enumerate().take(end).skip(start) {
        match token {
            Token::Sign('(' | '[' | '{') => depth += 1,
            Token::Sign(')' | ']' | '}') => depth -= 1,
            Token::Sign(',') if depth == 0 => arguments.push(i + 1),
            _ => {}
        }
    }
    let text = |i: usize| match tokens.get(i) {
        Some(Token::Text(text)) => Some(text.clone()),
        _ => None,
    };
    let (mut message, used, rest) = if name == "trn" {
        // Numărul poate avea și el virgule, deci textele se caută de la primul literal.
        let first = (1..arguments.len()).find(|n| text(arguments[*n]).is_some())?;
        let at: Vec<usize> = arguments.iter().skip(first).take(3).copied().collect();
        let plural = Some([text(*at.get(1)?)?, text(*at.get(2)?)?]);
        (Message { id: text(at[0])?, plural, ..Default::default() }, at, first + 3)
    } else {
        let first = text(start)?;
        if matches!(tokens[start + 1..].first_chunk(), Some([Token::Sign('='), Token::Sign('>')])) {
            (Message { context: Some(first), id: text(start + 3)?, ..Default::default() }, vec![start, start + 3], 1)
        } else {
            (Message { id: first, ..Default::default() }, vec![start], 1)
        }
    };
    if matches!(name, "trf" | "trn") {
        let given = arguments.iter().skip(rest).filter_map(|at| match (&tokens[*at], tokens.get(at + 1)) {
            (Token::Word(name), Some(Token::Sign('='))) => Some(name.clone()),
            _ => None,
        });
        message.names = Some(given.chain((name == "trn").then(|| "n".to_owned())).collect());
    }
    Some((message, used))
}

/// Numele dintre acolade.
fn names(text: &str) -> BTreeSet<String> {
    let text = text.replace("{{", "").replace("}}", "");
    text.split('{').skip(1).filter_map(|part| part.split_once('}')).map(|(name, _)| name.to_owned()).collect()
}

// --- ce e pe disc ---

const ENTRY: &str = "data/org.rimimail.RimiMail.desktop";
const METAINFO: &str = "data/org.rimimail.RimiMail.metainfo.xml";
const UNTRANSLATED: &str = "data/po/untranslated.txt";

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn on_disk(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

type Catalogue = BTreeMap<String, Entry>;

struct Tree {
    /// În ordinea din cod, fiecare o singură dată.
    messages: Vec<Message>,
    /// Același text cu alte forme de plural.
    clashes: Vec<String>,
    /// Texte cu {nume} într-un macro care nu le completează.
    unfilled: Vec<String>,
    loose: Vec<Loose>,
    catalogues: BTreeMap<&'static str, Vec<Entry>>,
}

/// Citit o singură dată, după ce s-a rescris ce s-a cerut.
static TREE: LazyLock<Tree> = LazyLock::new(|| {
    let mut files = Vec::new();
    sources(&root().join("src"), &mut files);
    files.sort();
    let (mut messages, mut clashes, mut unfilled, mut loose) = (Vec::<Message>::new(), Vec::new(), Vec::new(), Vec::new());
    for path in files {
        let name = path.strip_prefix(root()).unwrap().to_str().unwrap().to_owned();
        let (found, others) = read(&name, &std::fs::read_to_string(&path).unwrap());
        loose.extend(others);
        for message in found {
            if message.unfilled() {
                unfilled.push(format!("{name}: {:?} cere trf!", message.id));
            }
            match messages.iter_mut().find(|m| m.context == message.context && m.id == message.id) {
                Some(known) => {
                    if known.plural != message.plural {
                        clashes.push(format!("{name}: „{}” are alt plural decât în {:?}", message.id, known.files));
                    }
                    known.files.extend(message.files);
                    known.notes.extend(message.notes);
                    known.names = known.names.take().or(message.names);
                }
                None => messages.push(message),
            }
        }
    }
    if std::env::var_os("UPDATE_PO").is_some() {
        update(&messages);
    }
    Tree { messages, clashes, unfilled, loose, catalogues: catalogues() }
});

fn catalogues() -> BTreeMap<&'static str, Vec<Entry>> {
    let read = |language: &Language| {
        let path = format!("data/po/{}.po", language.code);
        po::parse(&on_disk(&path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    };
    LANGUAGES[1..].iter().map(|language| (language.code, read(language))).collect()
}

fn by_key(entries: &[Entry]) -> Catalogue {
    entries.iter().filter(|e| !e.id.is_empty()).map(|e| (e.key(), e.clone())).collect()
}

fn sources(folder: &Path, out: &mut Vec<PathBuf>) {
    for file in std::fs::read_dir(folder).unwrap() {
        let path = file.unwrap().path();
        // Mesajele inventate au textele lor, iar aici sunt doar teste.
        if path.is_dir() {
            if !path.ends_with("src/demo") && !path.ends_with("tests") {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("i18n/check.rs") && !path.ends_with("po.rs") {
            out.push(path);
        }
    }
}

/// Numărul de forme și formula din antetul .po.
fn header(rule: Rule) -> (usize, &'static str) {
    const SLAVIC: &str = "nplurals=3; plural=(n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<12 || n%100>14) ? 1 : 2);";
    const POLISH: &str = "nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<12 || n%100>14) ? 1 : 2);";
    match rule {
        Rule::None => (1, "nplurals=1; plural=0;"),
        Rule::Two => (2, "nplurals=2; plural=(n != 1);"),
        Rule::French => (2, "nplurals=2; plural=(n > 1);"),
        Rule::Slavic => (3, SLAVIC),
        Rule::Polish => (3, POLISH),
        Rule::Czech => (3, "nplurals=3; plural=(n==1 ? 0 : n>=2 && n<=4 ? 1 : 2);"),
        Rule::Romanian => (3, "nplurals=3; plural=(n==1 ? 0 : n==0 || (n%100>0 && n%100<20) ? 1 : 2);"),
    }
}

// --- rescrierea ---

fn update(messages: &[Message]) {
    let old = catalogues();
    let english = by_key(&old["en"]);
    for language in &LANGUAGES[1..] {
        let text = catalogue(language, messages, &old[language.code], (language.code != "en").then_some(&english));
        std::fs::write(root().join(format!("data/po/{}.po", language.code)), text).unwrap();
    }
    let translations = translations();
    for (path, write) in [(ENTRY, entry as fn(&str, &Translations) -> String), (METAINFO, metainfo)] {
        std::fs::write(root().join(path), write(&on_disk(path), &translations)).unwrap();
    }
}

/// Un fișier .po întreg: intrările din cod, în ordine, cu traducerile de până acum.
fn catalogue(language: &Language, messages: &[Message], old: &[Entry], english: Option<&Catalogue>) -> String {
    let known = by_key(old);
    let (count, formula) = header(language.rule);
    let mut out = String::new();
    for note in old.iter().filter(|e| e.id.is_empty()).flat_map(|e| &e.notes) {
        line(&mut out, "# ", note);
    }
    out += "msgid \"\"\nmsgstr \"\"\n";
    for field in [
        "Project-Id-Version: RimiMail", &format!("Language: {}", language.code), "MIME-Version: 1.0",
        "Content-Type: text/plain; charset=UTF-8", "Content-Transfer-Encoding: 8bit", &format!("Plural-Forms: {formula}"),
    ] {
        out += &format!("\"{field}\\n\"\n");
    }
    for message in messages {
        let entry = known.get(&message.key());
        out.push('\n');
        for note in entry.iter().flat_map(|e| &e.notes) {
            line(&mut out, "# ", note);
        }
        if let Some(english) = english.and_then(|english| english.get(&message.key())).filter(|e| e.done()) {
            line(&mut out, "#. en: ", &english.forms.join(" | ").replace('\n', "\\n"));
        }
        for note in &message.notes {
            line(&mut out, "#. ", note);
        }
        line(&mut out, "#: ", &message.files.iter().map(String::as_str).collect::<Vec<_>>().join(" "));
        let forms = if message.plural.is_some() { count } else { 1 };
        let same = entry.filter(|e| e.forms.len() == forms && e.plural.is_some() == message.plural.is_some());
        let mut flags = Vec::new();
        // O a treia formă schimbată în română cere o privire peste traducere.
        let changed = same.is_some_and(|e| e.plural.as_ref() != message.plural.as_ref().map(|[_, many]| many));
        if same.is_some_and(|e| e.fuzzy) || (changed && same.is_some_and(Entry::done)) {
            flags.push("fuzzy");
        }
        if !message.names().is_empty() {
            flags.push("python-brace-format");
        }
        if !flags.is_empty() {
            line(&mut out, "#, ", &flags.join(", "));
        }
        if let Some(context) = &message.context {
            field(&mut out, "msgctxt", context);
        }
        field(&mut out, "msgid", &message.id);
        if let Some([_, many]) = &message.plural {
            field(&mut out, "msgid_plural", many);
        }
        for form in 0..forms {
            let text = same.map_or("", |e| e.forms[form].as_str());
            let name = if message.plural.is_some() { format!("msgstr[{form}]") } else { "msgstr".to_owned() };
            field(&mut out, &name, text);
        }
    }
    out
}

fn line(out: &mut String, start: &str, text: &str) {
    out.push_str(format!("{start}{text}").trim_end());
    out.push('\n');
}

/// Textele cu mai multe rânduri se scriu rând cu rând, ca în gettext.
fn field(out: &mut String, name: &str, text: &str) {
    let quote = |text: &str| format!("\"{}\"", escaped(text).replace('"', "\\\""));
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if lines.len() < 2 {
        line(out, name, &format!(" {}", quote(text)));
    } else {
        line(out, name, " \"\"");
        for part in lines {
            line(out, "", &quote(part));
        }
    }
}

fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t").replace('\r', "\\r")
}

/// Un rând din `untranslated.txt`.
fn listed(loose: &Loose) -> String {
    let visible = |c: char| if c.is_control() { c.escape_unicode().to_string() } else { c.to_string() };
    format!("{}\t{}", loose.file, escaped(&loose.text).chars().map(visible).collect::<String>())
}

/// Traducerile textelor din `SYSTEM`: codul limbii și catalogul ei, cu engleza întâi.
type Translations = Vec<(&'static str, Catalogue)>;

fn translations() -> Translations {
    let mut all: Translations = catalogues().iter().map(|(code, entries)| (*code, by_key(entries))).collect();
    all.sort_by_key(|(code, _)| *code != "en");
    all
}

/// Textul românesc în fiecare limbă care îl are; engleza întâi, fără cod, apoi româna.
fn everywhere(text: &str, translations: &Translations) -> Vec<(Option<&'static str>, String)> {
    assert!(SYSTEM.iter().any(|(_, known)| *known == text), "„{text}” lipsește din i18n::SYSTEM");
    let mut out = vec![(None, text.to_owned()), (Some("ro"), text.to_owned())];
    for (code, catalogue) in translations {
        if let Some(entry) = catalogue.get(text).filter(|e| e.done()) {
            match *code {
                "en" => out[0].1.clone_from(&entry.forms[0]),
                code => out.push((Some(code), entry.forms[0].clone())),
            }
        }
    }
    out
}

/// Rescrie fișierul pornind de la rândurile în română; celelalte limbi se scot și se pun din nou.
/// `find` dă începutul rândului, limba și textul, sau None la un rând care nu are limbă.
fn rewritten(old: &str, find: impl Fn(&str) -> Option<(String, String)>, write: impl Fn(&str, Option<&str>, &str) -> String, translations: &Translations) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in old.lines() {
        match find(line) {
            None => out.push(line.to_owned()),
            Some((language, text)) if language == "ro" => {
                out.pop(); // rândul în engleză, chiar deasupra
                out.extend(everywhere(&text, translations).iter().map(|(code, text)| write(line, *code, text)));
            }
            Some(_) => {}
        }
    }
    out.join("\n") + "\n"
}

/// `Comment[ro]=…`
fn entry(old: &str, translations: &Translations) -> String {
    let find = |line: &str| {
        let (key, text) = line.split_once('=')?;
        Some((key.split_once('[')?.1.trim_end_matches(']').to_owned(), text.to_owned()))
    };
    let write = |line: &str, code: Option<&str>, text: &str| {
        let key = line.split('[').next().unwrap_or_default();
        code.map_or(format!("{key}={text}"), |code| format!("{key}[{code}]={text}"))
    };
    rewritten(old, find, write, translations)
}

/// `<p xml:lang="ro">…</p>` și lista limbilor.
fn metainfo(old: &str, translations: &Translations) -> String {
    let find = |line: &str| {
        let (language, rest) = line.split_once(" xml:lang=\"")?.1.split_once("\">")?;
        Some((language.to_owned(), rest.rsplit_once("</")?.0.to_owned()))
    };
    let write = |line: &str, code: Option<&str>, text: &str| {
        let start = line.split(" xml:lang").next().unwrap_or_default();
        let tag = start.trim_start().trim_start_matches('<');
        let language = code.map(|code| format!(" xml:lang=\"{code}\"")).unwrap_or_default();
        let text = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        format!("{start}{language}>{text}</{tag}>")
    };
    let text = rewritten(old, find, write, translations);
    let (before, rest) = text.split_once("  <languages>\n").expect("metainfo are <languages>");
    let after = rest.split_once("  </languages>\n").expect("metainfo are </languages>").1;
    // Doar limbile traduse până la capăt.
    let whole = translations.iter().filter(|(_, catalogue)| catalogue.values().all(Entry::done)).map(|(code, _)| *code);
    let languages: String = std::iter::once("ro").chain(whole).map(|code| format!("    <lang>{code}</lang>\n")).collect();
    format!("{before}  <languages>\n{languages}  </languages>\n{after}")
}

// --- verificările ---

/// Fișierele în care doar textele cu litere românești sau arătate direct sunt suspecte: restul e protocol, SQL sau HTML.
const LENIENT: [&str; 13] = ["store", "tray", "faithful", "rich", "kinds", "compose", "secrets", "settings", "gpu", "model", "demo", "web", "ui/frames"];

/// Are litere mici (sau din alte alfabete) în afara acoladelor?
fn has_words(text: &str) -> bool {
    let mut depth = 0;
    text.chars().any(|c| {
        depth += i32::from(c == '{') - i32::from(c == '}');
        depth == 0 && c.is_alphabetic() && !c.is_ascii_uppercase()
    })
}

/// Fără cuvinte („UID FETCH {set}”) sau cu unul singur, tehnic, ca „message-id”.
fn technical(text: &str) -> bool {
    let mut start = text.chars();
    let capital = start.next().is_some_and(|c| c.is_ascii_uppercase()) && start.next().is_some_and(|c| c.is_ascii_lowercase());
    let ours = text.len() > 8 && text.starts_with("RimiMail"); // numele tipurilor GTK
    !has_words(text) || (text.chars().all(|c| c.is_ascii_graphic()) && (!capital || ours || text.starts_with("Ctrl+")))
}

fn suspect(loose: &Loose) -> bool {
    // „ieri” arată a cuvânt tehnic, dar nu și când ajunge într-o etichetă.
    if loose.shown && has_words(&loose.text) {
        return true;
    }
    let name = loose.file.trim_start_matches("src/").trim_end_matches(".rs");
    if LENIENT.contains(&name) {
        // Un text atât de lung e un tabel, nu o frază.
        return loose.text.len() < 2000 && loose.text.contains(|c| "ăâîșțĂÂÎȘȚ„”".contains(c));
    }
    !technical(&loose.text)
}

fn is_icon(name: &str) -> bool {
    root().join(format!("data/icons/scalable/actions/rm-{name}-symbolic.svg")).is_file()
}

fn report(what: &str, wrong: Vec<String>) {
    assert!(wrong.is_empty(), "{what} ({}):\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn nothing_escapes() {
    let list = on_disk(UNTRANSLATED);
    let known: BTreeSet<&str> = list.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    let found: BTreeSet<String> = TREE.loose.iter().filter(|l| suspect(l)).map(listed).collect();
    let mut wrong: Vec<String> = found.iter().filter(|l| !known.contains(l.as_str())).cloned().collect();
    wrong.extend(known.iter().filter(|l| !found.contains(**l)).map(|l| format!("în plus în {UNTRANSLATED}: {l}")));
    report("texte care nu trec prin traduceri", wrong);
}

#[test]
fn plurals_do_not_clash() {
    report("forme de plural", TREE.clashes.clone());
}

/// Aceleași texte ca în cod, în fiecare limbă; engleza, care ține locul celorlalte, e și completă.
#[test]
fn catalogues_match_the_source() {
    let source: BTreeMap<String, &Message> = TREE.messages.iter().map(|m| (m.key(), m)).collect();
    let mut wrong = Vec::new();
    for (code, entries) in &TREE.catalogues {
        let catalogue = by_key(entries);
        for (key, message) in &source {
            match catalogue.get(key) {
                None => wrong.push(format!("{code}: lipsește {key:?}")),
                Some(entry) if *code == "en" && !entry.done() => wrong.push(format!("{code}: netradus {key:?}")),
                Some(entry) if entry.plural.as_ref() != message.plural.as_ref().map(|[_, many]| many) => wrong.push(format!("{code}: alt plural la {key:?}")),
                Some(_) => {}
            }
        }
        wrong.extend(catalogue.keys().filter(|key| !source.contains_key(*key)).map(|key| format!("{code}: nu mai e în cod {key:?}")));
        if catalogue.len() != entries.iter().filter(|e| !e.id.is_empty()).count() {
            wrong.push(format!("{code}: intrări repetate"));
        }
    }
    report("traducerile nu se potrivesc cu codul (UPDATE_PO=1 cargo test i18n)", wrong);
}

#[test]
#[ignore = "celelalte 15 limbi se scriu după ce textele din cod nu se mai schimbă; până atunci apare engleza"]
fn every_language_is_complete() {
    let missing = |(code, entries): (&&str, &Vec<Entry>)| {
        let count = entries.iter().filter(|e| !e.id.is_empty() && !e.done()).count();
        (count > 0).then(|| format!("{code}: {count} netraduse"))
    };
    report("limbi neterminate", TREE.catalogues.iter().filter_map(missing).collect());
}

/// Formele care se folosesc pentru un singur număr, deci pot să nu îl mai scrie.
/// În franceză prima e și pentru 0, iar în rusă și pentru 21.
fn alone(rule: Rule, form: usize) -> bool {
    form == 0 && matches!(rule, Rule::Two | Rule::Polish | Rule::Czech | Rule::Romanian)
}

#[test]
fn placeholders_match() {
    let mut wrong = TREE.unfilled.clone();
    for message in &TREE.messages {
        let wanted = message.names();
        if let Some(given) = &message.names && *given != wanted {
            wrong.push(format!("cod: {:?} are {wanted:?}, dar primește {given:?}", message.id));
        }
        if let Some([few, _]) = &message.plural && (names(few) != wanted || !names(&message.id).is_subset(&wanted)) {
            wrong.push(format!("cod: formele din {:?} nu au aceleași nume", message.id));
        }
        for language in &LANGUAGES[1..] {
            let found = TREE.catalogues[language.code].iter().find(|e| e.id == message.id && e.context == message.context);
            for (form, text) in found.iter().filter(|e| e.done()).flat_map(|e| e.forms.iter().enumerate()) {
                let mut has = names(text);
                if message.plural.is_some() && alone(language.rule, form) {
                    has.insert("n".to_owned());
                }
                if has != wanted {
                    wrong.push(format!("{}: {text:?} are {has:?}, trebuie {wanted:?}", language.code));
                }
            }
        }
    }
    report("nume între acolade", wrong);
}

/// Tastele din „Scurtături” scrise cu litere: fereastra le desparte la spații.
const KEYS: [&str; 3] = ["Spațiu", "X · Ctrl clic", "Shift clic"];

#[test]
fn shapes() {
    let mut wrong = Vec::new();
    for language in &LANGUAGES[1..] {
        let (count, formula) = header(language.rule);
        if !TREE.catalogues[language.code].iter().any(|e| e.id.is_empty()) {
            wrong.push(format!("{}: lipsește antetul", language.code));
        }
        for entry in &TREE.catalogues[language.code] {
            if entry.id.is_empty() {
                let plural = entry.forms[0].lines().find_map(|l| l.strip_prefix("Plural-Forms: "));
                if plural != Some(formula) {
                    wrong.push(format!("{}: Plural-Forms trebuie să fie {formula}", language.code));
                }
                continue;
            }
            if entry.forms.len() != if entry.plural.is_some() { count } else { 1 } {
                wrong.push(format!("{}: {:?} nu are {count} forme", language.code, entry.id));
            }
            for text in entry.forms.iter().filter(|_| entry.done()) {
                if let Some(what) = misshapen(&entry.id, entry.context.as_deref(), text) {
                    wrong.push(format!("{}: {text:?}: {what}", language.code));
                }
            }
        }
    }
    report("traduceri cu altă formă decât originalul", wrong);
}

fn misshapen(id: &str, context: Option<&str>, text: &str) -> Option<&'static str> {
    let edge = |t: &str| (t.starts_with(char::is_whitespace), t.ends_with(char::is_whitespace), t.matches('\n').count());
    let items = |t: &str| t.split('|').count();
    let words = |t: &str| t.split_whitespace().count();
    if edge(id) != edge(text) {
        Some("alte rânduri sau spații la margini")
    } else if items(id) != items(text) || (items(id) > 1 && text.split('|').any(|item| item.trim().is_empty())) {
        Some("alt număr de elemente între „|”")
    } else if id.ends_with("a scris:") && !crate::text::opens_quote(text) {
        Some("trebuie să se termine cu două puncte")
    } else if KEYS.contains(&id) && words(id) != words(text) {
        Some("numele unei taste nu are spații")
    } else if context == Some("cuvinte") && text.chars().any(|c| crate::text::fold(c) != c) {
        Some("cu litere mici, fără semne pe literele latine")
    } else if id.ends_with(';') && !text.ends_with(';') {
        Some("trebuie să se termine cu „;”")
    } else {
        None
    }
}

#[test]
fn system_files_match() {
    LazyLock::force(&TREE);
    let translations = translations();
    for (path, write) in [(ENTRY, entry as fn(&str, &Translations) -> String), (METAINFO, metainfo)] {
        let now = on_disk(path);
        assert!(now == write(&now, &translations), "{path} e vechi: UPDATE_PO=1 cargo test i18n");
    }
}

#[test]
fn system_texts_are_all_listed() {
    LazyLock::force(&TREE);
    let desktop = on_disk(ENTRY);
    let mut found: Vec<(String, String)> = desktop
        .lines()
        .filter_map(|l| l.split_once("[ro]="))
        .map(|(key, text)| (key.to_owned(), text.to_owned()))
        .collect();
    let metainfo = on_disk(METAINFO);
    found.extend(metainfo.lines().filter_map(|l| l.trim().split_once(" xml:lang=\"ro\">")).map(|(tag, rest)| {
        (tag.trim_start_matches('<').to_owned(), rest.split("</").next().unwrap_or_default().to_owned())
    }));
    assert_eq!(found, SYSTEM.map(|(place, text)| (place.to_owned(), text.to_owned())));
    let mut wrong = lonely(&desktop, |line| {
        let key = line.split_once('=')?.0;
        let ours = matches!(key, "Name" | "GenericName" | "Comment" | "Keywords") && line != "Name=RimiMail";
        ours.then(|| format!("{key}[ro]="))
    });
    wrong.extend(lonely(&metainfo, |line| {
        let tag = ["summary", "p", "li", "caption"].into_iter().find(|tag| line.starts_with(&format!("<{tag}>")))?;
        Some(format!("<{tag} xml:lang=\"ro\">"))
    }));
    report("rânduri fără traducerea lor în română dedesubt", wrong);
}

/// Rândurile după care nu vine cel cerut de `next`.
fn lonely(text: &str, next: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let alone = |(i, line): (usize, &&str)| {
        let wanted = next(line)?;
        (!lines.get(i + 1).is_some_and(|after| after.starts_with(&wanted))).then(|| (*line).to_owned())
    };
    lines.iter().enumerate().filter_map(alone).collect()
}

/// Unde textul nu se scurtează: cât poate avea, în litere. O literă chinezească ocupă cât două.
const TIGHT: [(usize, &[&str]); 3] = [
    // opțiunile alăturate din Setări
    (14, &[
        "Sistem", "temă\u{4}Deschisă", "temă\u{4}Întunecată", "Normală", "Compactă", "Simplă", "Inteligentă", "Carduri", "Tot",
        "Doar expeditorul", "Fără detalii", "Imediat", "După 2 secunde", "Manual", "Mereu", "Întreabă", "Oprit",
    ]),
    // butoanele din fereastra de scris
    (14, &["Trimite", "Atașează", "ciornă\u{4}Renunță"]),
    // butoanele din benzile de deasupra textului
    (24, &["Închide fără ele", "Mai aștept", "Încearcă din nou", "Închide fără salvare", "A fost trimis", "Trimite din nou", "Adaugă subiect", "Trimite oricum"]),
];
/// Lista din „Scurtături”.
const SHORTCUT: usize = 26;

fn width(text: &str) -> usize {
    text.chars().map(|c| if crate::text::unspaced(c) || ('\u{AC00}'..='\u{D7A3}').contains(&c) { 2 } else { 1 }).sum()
}

#[test]
fn tight_texts_fit() {
    let mut limits: BTreeMap<String, usize> = BTreeMap::new();
    let mut wrong = Vec::new();
    for (limit, keys) in TIGHT {
        for key in keys {
            if !TREE.messages.iter().any(|m| m.key() == *key) {
                wrong.push(format!("cod: {key:?} nu mai există"));
            }
            limits.insert((*key).to_owned(), limit);
        }
    }
    for message in TREE.messages.iter().filter(|m| m.files.contains("src/ui/keys.rs")) {
        limits.entry(message.key()).or_insert(SHORTCUT);
    }
    for (code, entries) in &TREE.catalogues {
        for entry in entries {
            // Unde și româna e mai lungă, măsura e ea.
            let Some(limit) = limits.get(&entry.key()).map(|limit| width(&entry.id).max(*limit)) else { continue };
            wrong.extend(entry.forms.iter().filter(|text| width(text) > limit).map(|text| format!("{code}: {text:?} are {}, încap {limit}", width(text))));
        }
    }
    report("texte prea lungi pentru locul lor", wrong);
}

mod tests {
    use super::*;

    #[test]
    fn the_code_is_read_right() {
        let code = r##"
            /* "nu" /* "nici" */ "tot nu" */ // "nu"
            fn a<'a>(x: &'a str) -> char { b"octeți"; r#"brut „"” fin"#; '"'; '\''; 'x' }
            // traducere: pe scurt
            const T: [&str; 1] = [mark!("cu \"ghilimele\"\n\u{103}")];
            #[doc = "nu"]
            fn b() {
                label("ieri", &["t-ui"]);
                icon_button("x", tr!("mesaje" => "Noi"));
                eprintln!("jurnal: {}", format!("adânc"));
                trf!("{a} și {b}", a = trn!(max(1, 2), "un x", "{n} x", "{n} de x"), b = f("intern", c));
            }
            #[cfg(test)]
            pub(crate) mod testing { fn c() { "din teste"; } }
            #[cfg(test)]
            const U: &str = "după teste";
        "##;
        let (messages, loose) = read("a.rs", code);
        let found: Vec<_> = messages.iter().map(|m| (m.context.as_deref(), m.id.as_str(), m.names.clone().map(|n| n.into_iter().collect::<Vec<_>>().join(" ")))).collect();
        assert_eq!(found, [
            (None, "cu \"ghilimele\"\n\u{103}", None),
            (Some("mesaje"), "Noi", None),
            (None, "{a} și {b}", Some("a b".to_owned())),
            (None, "un x", Some("n".to_owned())),
        ]);
        assert_eq!(messages[0].notes.iter().collect::<Vec<_>>(), ["pe scurt"]);
        assert_eq!(messages[3].plural, Some(["{n} x".to_owned(), "{n} de x".to_owned()]));
        let loose: Vec<_> = loose.iter().map(|l| (l.text.as_str(), l.shown)).collect();
        assert_eq!(loose, [("octeți", false), ("brut „\"” fin", false), ("ieri", true), ("t-ui", false), ("x", false), ("intern", false), ("după teste", false)]);
    }

    #[test]
    fn shown_texts_are_found() {
        let found = |file: &str, code: &str| read(file, code).1.iter().any(suspect);
        for code in [
            "label(\"ieri:\")", "label(\"gata!\")", "label(\"(gol)\")", "label(\"da/nu\")", "label(\"inbox\")", "label(\"iC\")",
            "label(if a { \"nou\" } else { x })", "label(match a { A => x, B => \"vechi\" })", "button(&format!(\"nou\"))",
            "x.set_tooltip_text(Some(\"nou\"))", "Property::Label(\"nou\")", "x.add_response(\"ok\", \"bine\")",
            "x.add_responses(&[(\"cancel\", x), (\"go\", \"bine\")])", "trf!(\"{a}\", a = \"nou\")", "label(a.unwrap_or(\"nou\"))",
            "label(concat!(\"Un mesaj\", \" nou\"))", "x.prepare(&[\"Un mesaj nou\"])", "x.fail(\"Un mesaj nou\")", "entry(\"x\", \"nou\")",
        ] {
            assert!(found("src/ui/a.rs", code), "{code}");
        }
        for code in [
            "label(x, &[\"t-ui\"])", "x.add_response(\"ok\", x)", "x.add_responses(&[(\"cancel\", x)])", "entry(\"archive\", x)",
            "label(&names.join(\"-\"))", "label(\"{a} · {b}\")", "label(if a == \"ro\" { x } else { y })", "button(x, y, \"flat\")", "trf!(\"{a}\", a = f(\"x\"))",
        ] {
            assert!(!found("src/ui/a.rs", code), "{code}");
        }
        assert!(found("src/store.rs", "label(\"Un mesaj nou\")") && !found("src/store.rs", "db.prepare(\"SELECT id FROM t\")"));
        assert!(!found("src/ui/web_view.rs", "x.fail(\"nu a mers\")"));
    }

    #[test]
    fn names_need_a_macro_that_fills_them() {
        let unfilled = |code: &str| read("a.rs", code).0.iter().map(Message::unfilled).collect::<Vec<_>>();
        let code = "tr!(\"Șterge {name}\"); mark!(\"c\" => \"{a}\"); tr!(\"Șterge\"); trf!(\"{a}\", a = b); trn!(n, \"un x\", \"{n} x\", \"{n} de x\")";
        assert_eq!(unfilled(code), [true, true, false, false, false]);
    }

    #[test]
    fn lines_without_romanian_are_found() {
        let next = |line: &str| line.starts_with("Name=").then(|| "Name[ro]=".to_owned());
        assert_eq!(lonely("Name=A\nName[ro]=B\nName=C\nName[de]=D\nName=E", next), ["Name=C", "Name=E"]);
    }

    #[test]
    fn suspects_are_told_apart() {
        let suspected = |file: &str, text: &str, shown| suspect(&Loose { file: file.into(), text: text.into(), shown });
        for text in ["message-id", "GET", "UID FETCH {set}", "{a}: {b}", "→", "", "t-ui", "RimiMailRow", "Ctrl+Shift+U"] {
            assert!(!suspected("src/engine.rs", text, false), "{text}");
        }
        for text in ["Azi", "un text", "Șterge", "{n} mesaje", "Ștefan", "Ș"] {
            assert!(suspected("src/engine.rs", text, false), "{text}");
        }
        assert!(suspected("src/ui/a.rs", "ieri", true) && !suspected("src/ui/a.rs", "ieri", false));
        assert!(suspected("src/store.rs", "Fără", false) && !suspected("src/store.rs", "SELECT id FROM t", false));
    }

    #[test]
    fn catalogues_are_rewritten_without_losing_anything() {
        let german = super::super::known("de").unwrap();
        let old = po::parse(concat!(
            "# Ana\nmsgid \"\"\nmsgstr \"\"\n\n# notă\n#, fuzzy\nmsgid \"Mută\"\nmsgstr \"Verschieben\"\n\n",
            "msgid \"Dispărut\"\nmsgstr \"Weg\"\n\nmsgid \"1 x\"\nmsgid_plural \"{n} de x\"\nmsgstr[0] \"1 y\"\nmsgstr[1] \"{n} y\"\n",
        )).unwrap();
        let file = |name: &str| BTreeSet::from([name.to_owned()]);
        let messages = [
            Message { id: "Mută".into(), files: file("a.rs"), ..Default::default() },
            Message { id: "1 x".into(), plural: Some(["{n} x".into(), "{n} de x".into()]), files: file("b.rs"), ..Default::default() },
            Message { context: Some("c".into()), id: "un\n\"rând\"".into(), files: file("b.rs"), ..Default::default() },
        ];
        let text = catalogue(german, &messages, &old, None);
        let read = po::parse(&text).unwrap();
        assert_eq!(read.len(), 4);
        assert_eq!((&read[0].notes, &read[1].notes, read[1].fuzzy), (&vec!["Ana".to_owned()], &vec!["notă".to_owned()], true));
        assert_eq!(read[2].forms, ["1 y", "{n} y"]);
        assert_eq!((read[3].key().as_str(), read[3].done()), ("c\u{4}un\n\"rând\"", false));
        assert_eq!(catalogue(german, &messages, &read, None), text);
    }

    #[test]
    fn system_files_are_rewritten() {
        let done = |id: &str, text: &str| (id.to_owned(), Entry { id: id.into(), forms: vec![text.into()], ..Default::default() });
        let translations: Translations = vec![
            ("en", Catalogue::from([done("Mesaj nou", "New message"), done("Inboxul în carduri", "A & B")])),
            ("de", Catalogue::from([done("Mesaj nou", "Neue Nachricht"), done("Inboxul în carduri", "")])),
        ];
        let text = entry("Name=RimiMail\nName=Old\nName[ro]=Mesaj nou\nName[fr]=Vieux\nExec=x\n", &translations);
        assert_eq!(text, "Name=RimiMail\nName=New message\nName[ro]=Mesaj nou\nName[de]=Neue Nachricht\nExec=x\n");
        assert_eq!(entry(&text, &translations), text);
        let text = metainfo("  <caption>Old</caption>\n  <caption xml:lang=\"ro\">Inboxul în carduri</caption>\n  <languages>\n  </languages>\n</component>\n", &translations);
        assert_eq!(text, "  <caption>A &amp; B</caption>\n  <caption xml:lang=\"ro\">Inboxul în carduri</caption>\n  <languages>\n    <lang>ro</lang>\n    <lang>en</lang>\n  </languages>\n</component>\n");
    }
}
