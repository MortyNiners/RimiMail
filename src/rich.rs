//! Mesaje HTML: textul formatat pentru fereastră și o pagină sigură pentru browser.
//!
//! Totul e liniar în lungimea mesajului și fără recursivitate, fiindcă HTML-ul vine
//! de la oricine. Codul nu depinde de interfață.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use encodify::base64;

use crate::model::Content;
use crate::text::{self, MAX_LINES, turns_text};

/// Un mesaj HTML redus la ce poate arăta fereastra.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Doc {
    pub blocks: Vec<Block>,
    /// Mesajul are imagini din internet, pe care fereastra nu le încarcă.
    pub remote_images: bool,
    /// S-a atins una dintre limite: lipsește o parte din mesaj.
    pub shortened: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(Text),
    Image { source: Source, alt: String },
    Rule,
}

/// Un bloc de text, niciodată gol. Un „\n” din interior e rând nou în același bloc.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub kind: Kind,
    /// De câte ori e citat: 0 = text propriu.
    pub quote: u8,
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Paragraph,
    Heading(u8),
    /// `depth` începe de la 1. `marker` e gol la continuarea unui element și la listele fără semne.
    Item { depth: u8, marker: String },
    Pre,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Cid(String),
    Remote(String),
}

const MAX_CHARS: usize = 200_000;
const MAX_BLOCKS: usize = 2_000;
const MAX_LINKS: usize = 1_000;
const MAX_IMAGES: usize = 100;
/// Fiecare bucată de text ajunge un marcaj în fereastră; după atâtea, textul rămâne simplu.
const MAX_SPANS: usize = 20_000;
/// Un cuvânt mai lung se taie, iar un rând mai lung se rupe la primul spațiu
/// (GTK are nevoie de timp pătratic pe rânduri lungi).
const LONG: usize = 2_000;
const MAX_URL: usize = 8_192;
/// Aceeași adresă se repetă la fiecare bucată de text din link.
const MAX_URL_TOTAL: usize = 1 << 20;
/// Ca în browsere, elementele prea adânci nu mai au efect, dar textul lor se vede.
const MAX_DEPTH: usize = 256;
const MAX_STEPS: usize = 4_000_000;
const MAX_ATTRS: usize = 100;
const MAX_ALT: usize = 300;
/// Imaginile incluse în pagina pentru browser, cu tot cu repetări.
const MAX_EMBEDDED: usize = 40 << 20;

// ───────────────────────────── Citirea etichetelor ─────────────────────────────

pub(crate) struct Tag<'a> {
    pub(crate) name: Cow<'a, str>,
    pub(crate) attrs: Vec<(&'a str, &'a str)>,
    /// `<x/>`; contează doar la elementele XML din Word (`<o:p/>`).
    pub(crate) slash: bool,
}

impl Tag<'_> {
    pub(crate) fn raw(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| *v)
    }

    pub(crate) fn attr(&self, name: &str) -> Option<Cow<'_, str>> {
        self.raw(name).map(|v| decode(v, true))
    }
}

pub(crate) enum Event<'a> {
    Text(&'a str),
    Open(Tag<'a>),
    Close(Cow<'a, str>),
    /// Conținutul unui `<style>`.
    Css(&'a str),
    /// Un element din SKIPPED, cu tot cu conținut. Vine doar când se cere mesajul întreg.
    Skipped(Tag<'a>, &'a str),
}

/// Conținutul lor nu e niciodată text de citit.
const SKIPPED: [&str; 18] = [
    "script", "style", "title", "textarea", "iframe", "noembed", "noframes", "xmp", "template",
    "svg", "object", "applet", "select", "audio", "video", "canvas", "datalist", "xml",
];

pub(crate) struct Reader<'a> {
    html: &'a str,
    at: usize,
    head: bool,
    /// Ultima poziție a fiecărui semn: dacă nu mai urmează niciunul, nu mai căutăm.
    last_double: usize,
    last_single: usize,
    last_end: usize,
    last_cdata: usize,
    /// Elemente din SKIPPED care nu se mai închid până la final.
    unclosed: Vec<&'static str>,
    /// Spune și ce elemente sare, pentru faithful.rs.
    pub(crate) whole: bool,
    /// Atributul `media` al ultimului `<style>`.
    pub(crate) media: Option<String>,
}

pub(crate) fn space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

impl<'a> Reader<'a> {
    pub(crate) fn new(html: &'a str) -> Self {
        let last = |s: &str| html.rfind(s).unwrap_or(0);
        Self {
            html,
            at: 0,
            head: false,
            last_double: last("\""),
            last_single: last("'"),
            last_end: last(">"),
            last_cdata: last("]]>"),
            unclosed: Vec::new(),
            whole: false,
            media: None,
        }
    }

    /// Sare după primul `mark`, sau la final.
    fn after(&mut self, from: usize, mark: &str) {
        let rest = self.html.get(from..).unwrap_or_default();
        self.at = rest.find(mark).map_or(self.html.len(), |i| from + i + mark.len());
    }

    fn after_comment(&mut self) {
        let start = self.at + 4;
        let rest = &self.html[start..];
        if rest.starts_with('>') {
            self.at = start + 1;
        } else if rest.starts_with("->") {
            self.at = start + 2;
        } else {
            let bytes = rest.as_bytes();
            let mut from = 0;
            while let Some(i) = rest[from..].find("--") {
                let end = from + i + 2;
                match (bytes.get(end), bytes.get(end + 1)) {
                    (Some(b'>'), _) => return self.at = start + end + 1,
                    (Some(b'!'), Some(b'>')) => return self.at = start + end + 2,
                    _ => from = end - 1,
                }
            }
            self.at = self.html.len();
        }
    }

    /// Eticheta care începe la `at` cu numele la `from`. None: nu se mai termină.
    fn tag(&mut self, from: usize) -> Option<Tag<'a>> {
        let html = self.html;
        let bytes = html.as_bytes();
        let until = |mut i: usize, stop: &dyn Fn(u8) -> bool| {
            while i < bytes.len() && !stop(bytes[i]) {
                i += 1;
            }
            i
        };
        if from > self.last_end {
            return None;
        }
        let mut i = until(from, &|b| space(b) || matches!(b, b'/' | b'>'));
        let raw = &html[from..i];
        let name = match raw.bytes().any(|b| b.is_ascii_uppercase()) {
            true => Cow::Owned(raw.to_ascii_lowercase()),
            false => Cow::Borrowed(raw),
        };
        let mut tag = Tag { name, attrs: Vec::new(), slash: false };
        loop {
            i = until(i, &|b| !space(b) && b != b'/');
            match bytes.get(i) {
                None => return None,
                Some(b'>') => {
                    tag.slash = bytes[i - 1] == b'/';
                    self.at = i + 1;
                    return Some(tag);
                }
                _ => {}
            }
            let start = i;
            // Un `=` la început face parte din nume, ca în browsere.
            i = until(i + 1, &|b| space(b) || matches!(b, b'/' | b'>' | b'='));
            let name = &html[start..i];
            i = until(i, &|b| !space(b));
            let mut value = "";
            if bytes.get(i) == Some(&b'=') {
                i = until(i + 1, &|b| !space(b));
                let last = match bytes.get(i) {
                    Some(b'"') => self.last_double,
                    Some(b'\'') => self.last_single,
                    _ => 0,
                };
                if last > i {
                    let quote = bytes[i];
                    let end = until(i + 1, &|b| b == quote);
                    value = &html[i + 1..end];
                    i = end + 1;
                } else {
                    // Fără ghilimele, sau cu unele care nu se mai închid.
                    let start = i;
                    i = until(i, &|b| space(b) || b == b'>');
                    value = &html[start..i];
                }
            }
            if tag.attrs.len() < MAX_ATTRS {
                tag.attrs.push((name, value));
            }
        }
    }

    /// Sare peste conținutul unui element până după eticheta lui de închidere.
    fn skip(&mut self, name: &'static str) -> Option<&'a str> {
        if !self.unclosed.contains(&name) {
            let bytes = self.html.as_bytes();
            let start = self.at;
            let mut from = start;
            while let Some(i) = self.html[from..].find("</") {
                let end = from + i + 2 + name.len();
                let same = bytes.get(from + i + 2..end).is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes()));
                if same && bytes.get(end).is_none_or(|b| space(*b) || matches!(b, b'/' | b'>')) {
                    if self.tag(from + i + 2).is_none() {
                        self.at = self.html.len();
                    }
                    return Some(&self.html[start..from + i]);
                }
                from += i + 2;
            }
            self.unclosed.push(name);
        }
        // Ca în browsere, un script neînchis ține până la final. La restul, mai bine
        // se vede conținutul decât să dispară mesajul.
        if matches!(name, "script" | "style") {
            self.at = self.html.len();
        }
        None
    }

    pub(crate) fn next(&mut self) -> Option<Event<'a>> {
        loop {
            let rest = &self.html[self.at..];
            let bytes = rest.as_bytes();
            let b = *bytes.first()?;
            let letter = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_alphabetic);
            if b == b'<' && letter(1) {
                let Some(tag) = self.tag(self.at + 1) else {
                    self.at = self.html.len();
                    return None;
                };
                if self.head {
                    self.head = matches!(&*tag.name, "head" | "html" | "meta" | "link" | "base" | "noscript")
                        || SKIPPED.contains(&&*tag.name)
                        || tag.name.contains(':');
                }
                self.head |= tag.name == "head";
                if let Some(name) = SKIPPED.iter().find(|n| **n == tag.name) {
                    let content = self.skip(name);
                    self.media = tag.attr("media").map(|m| m.to_string());
                    match content {
                        Some(css) if *name == "style" => return Some(Event::Css(css)),
                        Some(inside) if self.whole => return Some(Event::Skipped(tag, inside)),
                        _ => continue,
                    }
                }
                return Some(Event::Open(tag));
            }
            if b == b'<' && bytes.get(1) == Some(&b'/') {
                if letter(2) {
                    let Some(tag) = self.tag(self.at + 2) else {
                        self.at = self.html.len();
                        return None;
                    };
                    self.head &= tag.name != "head";
                    return Some(Event::Close(tag.name));
                }
                if bytes.len() > 2 {
                    self.after(self.at + 2, ">");
                    continue;
                }
            }
            if rest.starts_with("<!--") {
                self.after_comment();
                continue;
            }
            if rest.starts_with("<![CDATA[") && self.last_cdata > self.at {
                self.after(self.at, "]]>");
                continue;
            }
            if rest.starts_with("<!") || rest.starts_with("<?") {
                self.after(self.at, ">");
                continue;
            }
            // Text, până la prima etichetă adevărată.
            let mut end = usize::from(b == b'<');
            loop {
                end += rest[end..].find('<').unwrap_or(rest.len() - end);
                match bytes.get(end + 1) {
                    Some(n) if !(n.is_ascii_alphabetic() || matches!(n, b'/' | b'!' | b'?')) => end += 1,
                    _ => break,
                }
            }
            self.at += end;
            if !self.head {
                return Some(Event::Text(&rest[..end]));
            }
        }
    }
}

// ───────────────────────────────── Entități ─────────────────────────────────

/// Literele Latin-1, în ordine de la U+00A0. Browserele le acceptă și fără `;`.
const LATIN: &str = "nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not shy reg macr \
deg plusmn sup2 sup3 acute micro para middot cedil sup1 ordm raquo frac14 frac12 frac34 iquest \
Agrave Aacute Acirc Atilde Auml Aring AElig Ccedil Egrave Eacute Ecirc Euml Igrave Iacute Icirc Iuml \
ETH Ntilde Ograve Oacute Ocirc Otilde Ouml times Oslash Ugrave Uacute Ucirc Uuml Yacute THORN szlig \
agrave aacute acirc atilde auml aring aelig ccedil egrave eacute ecirc euml igrave iacute icirc iuml \
eth ntilde ograve oacute ocirc otilde ouml divide oslash ugrave uacute ucirc uuml yacute thorn yuml";

const NAMED: &str = "amp & AMP & lt < LT < gt > GT > quot \" QUOT \" apos ' COPY © REG ® \
Abreve Ă abreve ă Scedil Ş scedil ş Tcedil Ţ tcedil ţ Amacr Ā amacr ā Aogon Ą aogon ą Cacute Ć cacute ć \
Ccaron Č ccaron č Ccirc Ĉ ccirc ĉ Cdot Ċ cdot ċ Dcaron Ď dcaron ď Dstrok Đ dstrok đ Ecaron Ě ecaron ě \
Edot Ė edot ė Emacr Ē emacr ē Eogon Ę eogon ę Gbreve Ğ gbreve ğ Gcirc Ĝ gcirc ĝ Gdot Ġ gdot ġ Gcedil Ģ \
Hcirc Ĥ hcirc ĥ Hstrok Ħ hstrok ħ Idot İ imath ı inodot ı Imacr Ī imacr ī Iogon Į iogon į Itilde Ĩ itilde ĩ \
Jcirc Ĵ jcirc ĵ Kcedil Ķ kcedil ķ Lacute Ĺ lacute ĺ Lcaron Ľ lcaron ľ Lcedil Ļ lcedil ļ Lstrok Ł lstrok ł \
Nacute Ń nacute ń Ncaron Ň ncaron ň Ncedil Ņ ncedil ņ Odblac Ő odblac ő Omacr Ō omacr ō OElig Œ oelig œ \
Racute Ŕ racute ŕ Rcaron Ř rcaron ř Rcedil Ŗ rcedil ŗ Sacute Ś sacute ś Scaron Š scaron š Scirc Ŝ scirc ŝ \
Tcaron Ť tcaron ť Tstrok Ŧ tstrok ŧ Ubreve Ŭ ubreve ŭ Udblac Ű udblac ű Umacr Ū umacr ū Uogon Ų uogon ų \
Uring Ů uring ů Utilde Ũ utilde ũ Wcirc Ŵ wcirc ŵ Ycirc Ŷ ycirc ŷ Yuml Ÿ Zacute Ź zacute ź Zcaron Ž \
zcaron ž Zdot Ż zdot ż fnof ƒ circ ˆ tilde ˜ caron ˇ breve ˘ ogon ˛ dblac ˝ ring ˚ \
Alpha Α Beta Β Gamma Γ Delta Δ Epsilon Ε Zeta Ζ Eta Η Theta Θ Iota Ι Kappa Κ Lambda Λ Mu Μ Nu Ν Xi Ξ \
Omicron Ο Pi Π Rho Ρ Sigma Σ Tau Τ Upsilon Υ Phi Φ Chi Χ Psi Ψ Omega Ω alpha α beta β gamma γ delta δ \
epsilon ε zeta ζ eta η theta θ iota ι kappa κ lambda λ mu μ nu ν xi ξ omicron ο pi π rho ρ sigmaf ς \
sigma σ tau τ upsilon υ phi φ chi χ psi ψ omega ω \
ndash – mdash — horbar ― lsquo ‘ rsquo ’ sbquo ‚ ldquo “ rdquo ” bdquo „ lsquor ‚ ldquor „ rsquor ’ \
rdquor ” dagger † Dagger ‡ bull • bullet • hellip … mldr … permil ‰ prime ′ Prime ″ lsaquo ‹ rsaquo › \
oline ‾ frasl ⁄ euro € trade ™ TRADE ™ numero № larr ← uarr ↑ rarr → darr ↓ harr ↔ crarr ↵ lArr ⇐ \
uArr ⇑ rArr ⇒ dArr ⇓ hArr ⇔ forall ∀ part ∂ exist ∃ empty ∅ nabla ∇ isin ∈ notin ∉ ni ∋ prod ∏ sum ∑ \
minus − lowast ∗ radic √ prop ∝ infin ∞ ang ∠ and ∧ or ∨ cap ∩ cup ∪ int ∫ there4 ∴ sim ∼ cong ≅ \
asymp ≈ ne ≠ equiv ≡ le ≤ ge ≥ sub ⊂ sup ⊃ nsub ⊄ sube ⊆ supe ⊇ oplus ⊕ otimes ⊗ perp ⊥ sdot ⋅ \
lceil ⌈ rceil ⌉ lfloor ⌊ rfloor ⌋ lang ⟨ rang ⟩ loz ◊ spades ♠ clubs ♣ hearts ♥ diams ♦ star ☆ starf ★ \
phone ☎ check ✓ cross ✗ male ♂ female ♀ excl ! num # dollar $ percnt % lpar ( rpar ) ast * plus + \
comma , period . sol / colon : semi ; equals = quest ? commat @ lsqb [ lbrack [ bsol \\ rsqb ] rbrack ] \
Hat ^ lowbar _ grave ` lcub { lbrace { verbar | vert | rcub } rbrace } centerdot · half ½ \
rtrif ▸ rtri ▹ blacktriangleright ▸ squf ▪ squ □ cir ○";

/// Cele care nu se văd scrise direct în tabel.
const HIDDEN: [(&str, char); 14] = [
    ("ensp", '\u{2002}'),
    ("emsp", '\u{2003}'),
    ("emsp13", '\u{2004}'),
    ("emsp14", '\u{2005}'),
    ("numsp", '\u{2007}'),
    ("puncsp", '\u{2008}'),
    ("thinsp", '\u{2009}'),
    ("hairsp", '\u{200A}'),
    ("zwnj", '\u{200C}'),
    ("zwj", '\u{200D}'),
    ("lrm", '\u{200E}'),
    ("rlm", '\u{200F}'),
    ("NewLine", '\n'),
    ("Tab", '\t'),
];

/// Numele și dacă merge și fără `;`.
static ENTITIES: LazyLock<HashMap<&'static str, (char, bool)>> = LazyLock::new(|| {
    let mut all: HashMap<_, _> =
        LATIN.split_whitespace().zip('\u{A0}'..).map(|(name, c)| (name, (c, true))).collect();
    let words: Vec<&str> = NAMED.split_ascii_whitespace().collect();
    for (i, pair) in words.as_chunks::<2>().0.iter().enumerate() {
        // Primele 11, de la amp la REG; apos cere mereu `;`.
        all.insert(pair[0], (pair[1].chars().next().unwrap_or(' '), i < 11 && pair[0] != "apos"));
    }
    all.extend(HIDDEN.map(|(name, c)| (name, (c, false))));
    all
});

/// Windows-1252 pentru 128..=159: așa le citesc browserele pe cele numerice.
const WINDOWS: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

/// Entitatea de la începutul lui `text` (după `&`) și câți octeți ocupă.
fn entity(text: &str, attr: bool) -> Option<(char, usize)> {
    let bytes = text.as_bytes();
    if let Some(number) = text.strip_prefix('#') {
        let hex = number.starts_with(['x', 'X']);
        let digits = &number[usize::from(hex)..];
        let radix = if hex { 16 } else { 10 };
        let count = digits.bytes().take_while(|b| char::from(*b).is_digit(radix)).count();
        if count == 0 {
            return None;
        }
        let code = digits[..count].chars().filter_map(|c| c.to_digit(radix)).fold(0u32, |n, d| {
            n.saturating_mul(radix).saturating_add(d)
        });
        let c = match code {
            0 => '\u{FFFD}',
            128..=159 => WINDOWS[code as usize - 128],
            _ => char::from_u32(code).unwrap_or('\u{FFFD}'),
        };
        let end = 1 + usize::from(hex) + count;
        return Some((c, end + usize::from(bytes.get(end) == Some(&b';'))));
    }
    let run = bytes.iter().take(24).take_while(|b| b.is_ascii_alphanumeric()).count();
    if bytes.get(run) == Some(&b';')
        && let Some((c, _)) = ENTITIES.get(&text[..run])
    {
        return Some((*c, run + 1));
    }
    let bare = |n: usize| ENTITIES.get(&text[..n]).filter(|(_, bare)| *bare).map(|(c, _)| (*c, n));
    if attr {
        // `?a=1&copy=2` e o adresă, nu un ©.
        return if bytes.get(run) == Some(&b'=') { None } else { bare(run) };
    }
    (2..=run.min(6)).rev().find_map(bare)
}

pub(crate) fn decode(raw: &str, attr: bool) -> Cow<'_, str> {
    let Some(first) = raw.find('&') else { return Cow::Borrowed(raw) };
    let mut out = String::with_capacity(raw.len());
    out.push_str(&raw[..first]);
    let mut rest = &raw[first..];
    while let Some(after) = rest.strip_prefix('&') {
        let used = match entity(after, attr) {
            Some((c, used)) => {
                out.push(c);
                used
            }
            None => {
                out.push('&');
                0
            }
        };
        let after = &after[used..];
        let next = after.find('&').unwrap_or(after.len());
        out.push_str(&after[..next]);
        rest = &after[next..];
    }
    Cow::Owned(out)
}

// ───────────────────────────────── Adrese ─────────────────────────────────

fn percent_decode(text: &str) -> String {
    let hex = |b: Option<&u8>| b.and_then(|b| char::from(*b).to_digit(16)).map(|d| d as u8);
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) {
            (b'%', Some(a), Some(b)) => {
                out.push(a * 16 + b);
                i += 3;
            }
            (b, ..) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Curăță o adresă ca browserele: fără spații la margini, fără rânduri noi și caractere
/// de control, care altfel pot ascunde schema.
pub(crate) fn tidy(url: &str) -> String {
    let mut url = url.trim();
    // href=”https://…”: ghilimelele scrise de un procesor de text ajung în adresă.
    const QUOTES: [char; 5] = ['"', '\'', '”', '“', '„'];
    if url.starts_with(QUOTES) {
        url = url.trim_matches(QUOTES);
    }
    url.trim_matches(|c: char| c <= ' ' || c.is_whitespace())
        .chars()
        .filter(|c| !c.is_control() && !turns_text(*c))
        .collect()
}

/// `text` fără `prefix`, indiferent de majuscule.
pub(crate) fn strip<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

/// O adresă http(s) întreagă, cu schema scrisă mic și caracterele periculoase codate.
pub(crate) fn web(url: &str) -> Option<String> {
    let (scheme, rest) = if let Some(rest) = strip(url, "https://").or(strip(url, "//")) {
        ("https://", rest)
    } else {
        ("http://", strip(url, "http://")?)
    };
    // Browserele citesc `\` ca `/`: https://banca.ro\@altundeva.ro duce la banca.ro.
    let host = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    if rest[..host].is_empty() {
        return None;
    }
    let mut out = String::from(scheme);
    let mut path = true;
    for c in rest.chars() {
        path &= !matches!(c, '?' | '#');
        match c {
            '\\' if path => out.push('/'),
            c => push_encoded(&mut out, c),
        }
    }
    (out.len() <= MAX_URL).then_some(out)
}

fn push_encoded(out: &mut String, c: char) {
    if c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`' | '\'' | '\\') || (blank(c) && c != '\u{200D}') {
        let mut buffer = [0; 4];
        for b in c.encode_utf8(&mut buffer).bytes() {
            out.push_str(&format!("%{b:02X}"));
        }
    } else {
        out.push(c);
    }
}

/// Ținta unui link: doar http, https și mailto.
pub(crate) fn target(href: &str) -> Option<String> {
    if href.len() > 4 * MAX_URL {
        return None;
    }
    let url = tidy(href);
    if let Some(rest) = strip(&url, "mailto:") {
        let mut out = String::from("mailto:");
        rest.chars().for_each(|c| push_encoded(&mut out, c));
        return (!rest.is_empty() && out.len() <= MAX_URL).then_some(out);
    }
    match strip(&url, "www.") {
        Some(rest) if rest.contains('.') => web(&format!("https://{url}")),
        _ => web(&url),
    }
}

/// Identificatorul unei imagini din mesaj, fără `cid:` și `<>`.
pub(crate) fn cid(url: &str) -> Option<String> {
    let id = percent_decode(strip(url, "cid:")?);
    let id = tidy(&id);
    let id = id.trim_matches(['<', '>']);
    (!id.is_empty() && id.len() <= MAX_URL).then(|| id.to_owned())
}

// ───────────────────────────────── CSS ─────────────────────────────────

/// CSS fără comentarii și fără `\`, cu care se pot ascunde cuvinte (`u\72l(`).
pub(crate) fn plain_css(css: &str) -> Cow<'_, str> {
    if !css.contains('\\') && !css.contains("/*") {
        return Cow::Borrowed(css);
    }
    let css = css.replace('\\', "");
    let mut out = String::with_capacity(css.len());
    let mut rest = css.as_str();
    while let Some(at) = rest.find("/*") {
        out.push_str(&rest[..at]);
        out.push(' ');
        rest = rest[at + 2..].find("*/").map_or("", |end| &rest[at + 2 + end + 2..]);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Rescrie fiecare `url(…)`; `image` spune dacă e o imagine (nu un font sau un `@import`).
fn each_url(css: &str, mut change: impl FnMut(&str, bool) -> Option<String>) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut copied = 0;
    let mut i = 0;
    // Prima literă a declarației curente.
    let mut start = None;
    while i < bytes.len() {
        match bytes[i] {
            b';' | b'{' | b'}' => start = None,
            b if space(b) => {}
            b => {
                let start = *start.get_or_insert(i);
                if matches!(b, b'u' | b'U') && bytes.get(i..i + 4).is_some_and(|w| w.eq_ignore_ascii_case(b"url(")) {
                    let inner = &css[i + 4..];
                    let trimmed = inner.trim_start();
                    let lead = inner.len() - trimmed.len();
                    let quote = trimmed.chars().next().filter(|c| matches!(c, '"' | '\''));
                    // `end` e după paranteza care închide.
                    let (value, end) = match quote {
                        Some(q) => match trimmed[1..].find(q) {
                            Some(close) => {
                                let after = &trimmed[close + 2..];
                                let end = after.find(')').map_or(trimmed.len(), |p| close + 2 + p + 1);
                                (&trimmed[1..close + 1], end)
                            }
                            None => (&trimmed[1..], trimmed.len()),
                        },
                        None => match trimmed.find(')') {
                            Some(close) => (trimmed[..close].trim_end(), close + 1),
                            None => (trimmed, trimmed.len()),
                        },
                    };
                    let property = &bytes[start..];
                    let starts = |word: &[u8]| property.get(..word.len()).is_some_and(|p| p.eq_ignore_ascii_case(word));
                    let image = !starts(b"src") && !starts(b"@import");
                    out.push_str(&css[copied..i]);
                    match change(value, image) {
                        Some(url) => {
                            out.push_str("url(\"");
                            out.push_str(&url.replace('(', "%28").replace(')', "%29"));
                            out.push_str("\")");
                        }
                        None => out.push_str("none"),
                    }
                    i += 4 + lead + end;
                    copied = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&css[copied..]);
    out
}

fn remote_in_css(css: &str) -> bool {
    if !css.contains('(') {
        return false;
    }
    let mut found = false;
    each_url(&plain_css(css), |url, image| {
        found |= image && web(&tidy(url)).is_some();
        None
    });
    found
}

pub(crate) fn declarations(css: &str) -> impl Iterator<Item = (String, String)> {
    css.split(';').take(200).filter_map(|one| {
        let (name, value) = one.split_once(':')?;
        let value = value.trim().split('!').next().unwrap_or_default().trim_end();
        // Nicio proprietate citită aici nu are valori lungi.
        (value.len() <= 200).then(|| (name.trim().to_ascii_lowercase(), value.to_ascii_lowercase()))
    })
}

/// „12.5px” → (12.5, "px")
pub(crate) fn length(value: &str) -> Option<(f32, &str)> {
    let value = value.trim();
    let end = value.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))).unwrap_or(value.len());
    value[..end].parse().ok().map(|n| (n, value[end..].trim()))
}

fn zero(value: &str) -> bool {
    length(value).is_some_and(|(n, _)| n == 0.0)
}

/// Imagini puse doar ca expeditorul să afle când s-a deschis mesajul.
pub(crate) fn is_pixel(tag: &Tag) -> bool {
    let tiny = |v: &str| length(v).is_some_and(|(n, unit)| n <= 2.0 && matches!(unit, "" | "px" | "pt"));
    let side = |name: &str| tag.attr(name).is_some_and(|v| tiny(&v.to_ascii_lowercase()));
    side("width")
        || side("height")
        || tag.raw("hidden").is_some()
        || tag.attr("style").is_some_and(|css| {
            declarations(&plain_css(&css)).any(|(name, value)| match name.as_str() {
                "width" | "height" | "max-width" | "max-height" => tiny(&value),
                "display" => value == "none",
                "visibility" => value == "hidden",
                _ => false,
            })
        })
}

// ───────────────────────────── Starea elementelor ─────────────────────────────

const BOLD: u16 = 1;
const ITALIC: u16 = 2;
const UNDERLINE: u16 = 4;
const STRIKE: u16 = 8;
const CODE: u16 = 16;
const INK: u16 = 31;
/// `display: none`: nimic din interior nu se mai poate arăta.
const HIDE: u16 = 32;
/// `visibility: hidden` și `font-size: 0`, pe care un element din interior le poate anula.
const UNSEEN: u16 = 64;
const TINY: u16 = 128;
const IN_P: u16 = 256;
const IN_ROW: u16 = 512;
const IN_CELL: u16 = 1024;
const IN_ITEM: u16 = 2048;

/// Suma tuturor elementelor deschise.
#[derive(Clone, Copy, Default)]
struct State {
    flags: u16,
    /// Poziția în `links` plus 1; 0 = fără link.
    link: u32,
    quote: u8,
    heading: u8,
    /// 1: rândurile noi se păstrează; 2: și spațiile.
    pre: u8,
    /// Câte liste sunt deschise și poziția ultimei în `open`, plus 1.
    lists: u8,
    list: u16,
    item: u8,
}

/// Ce schimbă un element.
#[derive(Clone, Copy, Default)]
struct Effect {
    set: u16,
    clear: u16,
    link: Option<u32>,
    quote: bool,
    heading: u8,
    pre: Option<u8>,
    list: bool,
    item: bool,
}

/// Ce nu se poate închide din interior: `</b>` dintr-o celulă nu iese din ea.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wall {
    None,
    Cell,
    Table,
    List,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Break {
    None,
    Line,
    Block,
}

struct Open {
    key: u64,
    wall: Wall,
    brk: Break,
    effect: Effect,
    state: State,
    /// Închis în ordine greșită (`<b><i></b></i>`): nu mai are efect.
    dead: bool,
    list: Option<List>,
}

#[derive(Clone, Copy)]
struct List {
    /// Semnul din `type` sau `list-style-type`; '-' = fără.
    sign: char,
    next: i64,
}

#[derive(Default)]
struct Table {
    /// Tabel cu date (are `<th>` sau chenar), nu unul de aranjare.
    data: bool,
    layout: bool,
    /// Celule cu text pe rândul curent.
    filled: u32,
    /// Câte caractere erau la începutul celulei curente.
    mark: usize,
}

fn key(name: &str) -> u64 {
    name.bytes().take(32).fold(0xcbf2_9ce4_8422_2325 ^ name.len() as u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn natural_break(name: &str) -> Break {
    match name {
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "menu" | "dir" | "dl" | "li"
        | "blockquote" | "pre" | "listing" | "table" | "figure" | "fieldset" | "caption" => Break::Block,
        "div" | "center" | "address" | "article" | "aside" | "section" | "header" | "footer" | "main"
        | "nav" | "figcaption" | "form" | "details" | "summary" | "dt" | "dd" | "legend" | "body"
        | "html" | "marquee" => Break::Line,
        _ => Break::None,
    }
}

const VOID: [&str; 15] = [
    "area", "base", "basefont", "bgsound", "col", "embed", "frame", "input", "keygen", "link", "meta",
    "param", "source", "track", "wbr",
];

/// Caractere care nu se văd: `&nbsp;`, `&zwnj;` și altele cu care se umplu mesajele.
fn blank(c: char) -> bool {
    c.is_whitespace()
        || matches!(c, '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{115F}' | '\u{1160}' | '\u{180E}'
            | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{2800}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}')
}

/// Nu ajunge niciodată în text.
fn dropped(c: char) -> bool {
    c.is_control() || turns_text(c) || matches!(c, '\u{AD}' | '\u{34F}' | '\u{FEFF}')
}

// ───────────────────────────── Construirea blocurilor ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Ink {
    flags: u16,
    link: u32,
}

struct Link {
    url: String,
    counted: bool,
    dead: bool,
}

struct Draft {
    kind: Kind,
    quote: u8,
    spans: Vec<(String, Ink)>,
}

struct Builder {
    doc: Doc,
    open: Vec<Open>,
    /// Elemente deschise peste MAX_DEPTH.
    overflow: usize,
    state: State,
    /// Ultima etichetă de închidere fără pereche: nu o mai căutăm până nu se schimbă ceva.
    missing: u64,
    /// Câte elemente s-au comparat în total la închideri.
    steps: usize,
    links: Vec<Link>,
    tables: Vec<Table>,
    draft: Option<Draft>,
    /// Ce urmează să se scrie înaintea următorului caracter.
    gap: Break,
    space: bool,
    cell: bool,
    /// Rândul curent are doar caractere care nu se văd (`<p>&nbsp;</p>` = rând liber).
    padded: bool,
    marker: String,
    chars: usize,
    lines: usize,
    spans: usize,
    line: usize,
    word: usize,
    word_links: Vec<u32>,
    word_cut: bool,
    linked: usize,
    images: usize,
    url_bytes: usize,
    done: bool,
}

impl Builder {
    fn new() -> Self {
        Self {
            doc: Doc::default(),
            open: Vec::new(),
            overflow: 0,
            state: State::default(),
            missing: 0,
            steps: 0,
            links: Vec::new(),
            tables: Vec::new(),
            draft: None,
            gap: Break::Block,
            space: false,
            cell: false,
            padded: false,
            marker: String::new(),
            chars: 0,
            lines: 0,
            spans: 0,
            line: 0,
            word: 0,
            word_links: Vec::new(),
            word_cut: false,
            linked: 0,
            images: 0,
            url_bytes: 0,
            done: false,
        }
    }

    fn hidden(&self) -> bool {
        self.state.flags & (HIDE | UNSEEN | TINY) != 0
    }

    // ── Text ──

    fn text(&mut self, raw: &str) {
        if self.done || self.hidden() {
            return;
        }
        let text = decode(raw, false);
        let mut previous = ' ';
        for c in text.chars() {
            if self.done {
                return;
            }
            let newline = c == '\r' || (c == '\n' && previous != '\r');
            previous = c;
            match self.state.pre {
                2 if newline => self.pre_newline(),
                1 if newline => self.br(),
                1 | 2 if c == '\n' && !newline => {}
                2 if matches!(c, ' ' | '\t') => {
                    self.begin();
                    self.end_word();
                    self.push(c);
                }
                _ if matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C' | '\u{2028}' | '\u{2029}') => self.space = true,
                _ if dropped(c) => {}
                2 => self.put(c),
                _ if blank(c) && (self.cell || self.line_start()) => self.padded = true,
                // Mai multe spații fixe la rând sunt doar aliniere.
                0 if c == '\u{A0}' && (self.space || self.after_fixed_space()) => {}
                _ => self.put(c),
            }
        }
    }

    fn after_fixed_space(&self) -> bool {
        self.draft.as_ref().and_then(|d| d.spans.last()).is_some_and(|(text, _)| text.ends_with('\u{A0}'))
    }

    fn line_start(&self) -> bool {
        self.gap != Break::None || self.draft.is_none()
    }

    fn pre_newline(&mut self) {
        // Rândurile goale de la începutul blocului nu se păstrează.
        if self.draft.as_ref().is_some_and(|d| d.kind == Kind::Pre) && self.gap != Break::Block {
            self.begin();
            self.newline();
        }
    }

    fn br(&mut self) {
        if self.done || self.hidden() {
            return;
        }
        if self.state.pre == 2 {
            return self.pre_newline();
        }
        self.gap = if self.line_start() { Break::Block } else { Break::Line };
        self.padded = false;
        self.space = false;
    }

    /// Marginea unui element. Un rând liber înaintea ei desparte paragrafele.
    fn boundary(&mut self, brk: Break) {
        if brk == Break::None {
            return;
        }
        // O celulă de date cu un singur paragraf rămâne pe rândul ei.
        if self.state.flags & IN_CELL != 0 && self.tables.last().is_some_and(|t| t.data && t.mark == self.chars) {
            return;
        }
        let cell = std::mem::take(&mut self.cell);
        let empty = self.padded && self.line_start();
        self.gap = self.gap.max(if cell || empty { Break::Block } else { brk });
        self.padded = false;
        self.space = false;
    }

    /// Pregătește locul pentru următorul caracter.
    fn begin(&mut self) {
        if self.gap == Break::None && !self.space && !self.cell && self.draft.is_some() {
            return;
        }
        let state = self.state;
        let kind = match () {
            _ if state.pre == 2 => Kind::Pre,
            _ if state.item > 0 => Kind::Item { depth: state.item, marker: String::new() },
            _ if state.heading > 0 => Kind::Heading(state.heading),
            _ => Kind::Paragraph,
        };
        let same = self.draft.as_ref().is_some_and(|d| {
            let kinds = match (&d.kind, &kind) {
                (Kind::Item { depth: a, .. }, Kind::Item { depth: b, .. }) => a == b,
                (a, b) => a == b,
            };
            kinds && d.quote == state.quote
        });
        let (space, cell) = (std::mem::take(&mut self.space), std::mem::take(&mut self.cell));
        self.padded = false;
        match std::mem::replace(&mut self.gap, Break::None) {
            Break::None if self.draft.is_some() && (same || !cell) => {
                if cell && self.tables.last().is_some_and(|t| t.data) {
                    self.end_word();
                    " · ".chars().for_each(|c| self.write(c, Ink::default()));
                } else if cell || (space && !self.after_fixed_space()) {
                    self.end_word();
                    if self.line >= LONG { self.newline() } else { self.gap_space() }
                }
            }
            Break::Line if same => self.newline(),
            _ => {
                self.finish();
                if self.doc.blocks.len() >= MAX_BLOCKS {
                    return self.stop();
                }
                let kind = match kind {
                    Kind::Item { depth, .. } => Kind::Item { depth, marker: std::mem::take(&mut self.marker) },
                    kind => kind,
                };
                self.end_word();
                self.line = 0;
                self.draft = Some(Draft { kind, quote: state.quote, spans: Vec::new() });
            }
        }
    }

    fn stop(&mut self) {
        self.done = true;
        self.doc.shortened = true;
    }

    fn ink(&self) -> Ink {
        let mut flags = self.state.flags & INK;
        // Titlurile din liste se văd ca text îngroșat.
        if self.state.heading > 0 && self.state.item > 0 {
            flags |= BOLD;
        }
        Ink { flags, link: self.state.link }
    }

    /// Spațiul dintre două stiluri ia doar ce au în comun, ca linkurile să nu aibă coadă.
    fn gap_space(&mut self) {
        let next = self.ink();
        let last = self.draft.as_ref().and_then(|d| d.spans.last()).map_or(Ink::default(), |(_, i)| *i);
        let link = if last.link == next.link { next.link } else { 0 };
        let ink = Ink { flags: last.flags & next.flags, link };
        self.write(' ', ink);
    }

    fn newline(&mut self) {
        self.end_word();
        if let Some((text, _)) = self.draft.as_mut().and_then(|d| d.spans.last_mut())
            && self.state.pre != 2
        {
            text.truncate(text.trim_end_matches(|c| c != '\n' && blank(c)).len());
        }
        let ink = self.draft.as_ref().and_then(|d| d.spans.last()).map_or(Ink::default(), |(_, i)| *i);
        self.write('\n', Ink { flags: ink.flags & self.ink().flags, link: 0 });
        self.line = 0;
    }

    fn end_word(&mut self) {
        self.word = 0;
        self.word_cut = false;
        self.word_links.clear();
    }

    fn put(&mut self, c: char) {
        self.begin();
        if self.done {
            return;
        }
        let link = self.state.link;
        if link != 0 && self.word_links.last() != Some(&link) {
            self.word_links.push(link);
        }
        self.word += 1;
        if self.word > LONG {
            // O adresă tăiată ar duce în altă parte.
            for link in std::mem::take(&mut self.word_links) {
                self.links[link as usize - 1].dead = true;
            }
            self.write('\n', Ink::default());
            (self.word, self.line, self.word_cut) = (1, 0, true);
        }
        if self.word_cut && link != 0 {
            self.links[link as usize - 1].dead = true;
        }
        self.push(c);
    }

    fn push(&mut self, c: char) {
        if !self.done {
            self.write(c, self.ink());
        }
    }

    fn write(&mut self, c: char, mut ink: Ink) {
        self.lines += usize::from(c == '\n');
        if self.chars >= MAX_CHARS || self.lines > MAX_LINES {
            return self.stop();
        }
        let Some(draft) = &mut self.draft else { return };
        if self.spans >= MAX_SPANS {
            self.doc.shortened |= ink.link != 0;
            ink = Ink::default();
        }
        if ink.link != 0 {
            let link = &mut self.links[ink.link as usize - 1];
            if !link.counted {
                link.counted = true;
                self.linked += 1;
                if self.linked > MAX_LINKS {
                    link.dead = true;
                    self.doc.shortened = true;
                }
            }
        }
        self.chars += 1;
        self.line += 1;
        match draft.spans.last_mut() {
            Some((text, last)) if *last == ink => text.push(c),
            _ => {
                self.spans += 1;
                draft.spans.push((c.into(), ink));
            }
        }
    }

    /// Pune blocul curent în document, fără spațiile de la final.
    fn finish(&mut self) {
        let Some(mut draft) = self.draft.take() else { return };
        while let Some((text, _)) = draft.spans.last_mut() {
            text.truncate(text.trim_end_matches(blank).len());
            if !text.is_empty() {
                break;
            }
            draft.spans.pop();
        }
        let mut spans: Vec<Span> = Vec::with_capacity(draft.spans.len());
        for (text, ink) in draft.spans {
            let has = |flag| ink.flags & flag != 0;
            let mut style = Style {
                bold: has(BOLD),
                italic: has(ITALIC),
                underline: has(UNDERLINE),
                strike: has(STRIKE),
                code: has(CODE),
                link: None,
            };
            if let Some(link) = ink.link.checked_sub(1).map(|i| &self.links[i as usize])
                && !link.dead
            {
                if self.url_bytes + link.url.len() <= MAX_URL_TOTAL {
                    self.url_bytes += link.url.len();
                    style.link = Some(link.url.clone());
                } else {
                    self.doc.shortened = true;
                }
            }
            match spans.last_mut() {
                Some(last) if last.style == style => last.text.push_str(&text),
                _ if text.is_empty() => {}
                _ => spans.push(Span { text, style }),
            }
        }
        if !spans.is_empty() {
            self.doc.blocks.push(Block::Text(Text { kind: draft.kind, quote: draft.quote, spans }));
        }
    }

    /// Un bloc care nu e text. Întoarce false dacă nu mai e loc.
    fn block(&mut self, block: Block) {
        self.finish();
        (self.gap, self.space, self.cell, self.padded) = (Break::Block, false, false, false);
        if self.doc.blocks.len() >= MAX_BLOCKS {
            self.stop();
        } else {
            self.doc.blocks.push(block);
        }
    }

    fn image(&mut self, tag: &Tag) {
        if is_pixel(tag) || self.state.flags & (HIDE | UNSEEN) != 0 {
            return;
        }
        let src = tag.attr("src").unwrap_or_default();
        let src = if src.len() <= 4 * MAX_URL { tidy(&src) } else { String::new() };
        let remote = web(&src);
        self.doc.remote_images |= remote.is_some()
            || tag.attr("srcset").is_some_and(|set| set.split(',').take(20).any(|one| web(&tidy(one)).is_some()));
        if self.done {
            return;
        }
        let alt = tag.attr("alt").unwrap_or_default();
        let alt: String = alt.chars().take(4 * MAX_ALT).map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !dropped(*c)).collect();
        let alt: String = alt.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_ALT).collect();
        let source = match (cid(&src), remote) {
            (Some(id), _) => Source::Cid(id),
            // Butoanele făcute din imagini: fereastra nu le încarcă, dar linkul trebuie să meargă.
            (None, Some(_)) if self.state.link != 0 && !alt.is_empty() => {
                self.space = true;
                for c in alt.chars() {
                    if c == ' ' { self.space = true } else { self.put(c) }
                }
                self.space = true;
                return;
            }
            (None, Some(url)) => Source::Remote(url),
            (None, None) => return,
        };
        if self.images >= MAX_IMAGES {
            self.doc.shortened = true;
            return;
        }
        self.images += 1;
        self.block(Block::Image { source, alt });
    }

    // ── Elemente ──

    fn apply(&self, mut state: State, effect: &Effect, at: usize) -> State {
        state.flags = (state.flags & !effect.clear) | effect.set;
        state.link = effect.link.unwrap_or(state.link);
        state.quote = state.quote.saturating_add(effect.quote.into());
        state.heading = if effect.heading > 0 { effect.heading } else { state.heading };
        state.pre = effect.pre.unwrap_or(state.pre);
        if effect.list {
            state.lists = state.lists.saturating_add(1);
            state.list = at as u16 + 1;
        }
        if effect.item {
            state.item = state.lists.max(1);
        }
        state
    }

    fn pop(&mut self) {
        let Some(open) = self.open.pop() else { return };
        self.missing = 0;
        self.state = self.open.last().map_or(State::default(), |o| o.state);
        if open.dead {
            return;
        }
        if open.effect.list {
            self.marker.clear();
        }
        match open.wall {
            Wall::Cell => self.end_cell(),
            Wall::Table => {
                self.tables.pop();
                self.cell = false;
            }
            _ => {}
        }
        if open.effect.set & IN_ROW != 0 {
            self.end_row();
        }
        self.boundary_of(&open);
    }

    fn boundary_of(&mut self, open: &Open) {
        // Ce e ascuns nu desparte textul din jur.
        if open.state.flags & HIDE == 0 {
            self.boundary(open.brk);
        }
    }

    fn end_cell(&mut self) {
        if let Some(table) = self.tables.last_mut()
            && self.chars > table.mark
        {
            table.filled += 1;
            table.mark = self.chars;
        }
        self.cell = false;
    }

    fn end_row(&mut self) {
        let (filled, data) = self.tables.last_mut().map_or((0, false), |t| (std::mem::take(&mut t.filled), t.data));
        self.cell = false;
        if data && filled >= 2 {
            self.gap = Break::None;
        }
        // Rândurile cu mai multe celule sunt un tabel; cele cu una singură, aranjare în pagină.
        let short = filled >= 2 && self.gap == Break::None;
        self.boundary(if short { Break::Line } else { Break::Block });
    }

    fn start_cell(&mut self, header: bool) {
        let Some(table) = self.tables.last_mut() else { return };
        table.data |= header && !table.layout;
        table.mark = self.chars;
        if table.filled > 0 {
            if self.gap == Break::None || table.data {
                self.gap = Break::None;
                self.cell = true;
            } else {
                self.gap = Break::Block;
            }
        }
        (self.space, self.padded) = (false, false);
    }

    /// Închide cel mai apropiat element cu acest nume, fără să treacă de `walls`.
    fn close(&mut self, name: &str, walls: &[Wall], inline: bool) -> bool {
        let key = key(name);
        if self.missing == key {
            return false;
        }
        let mut found = None;
        // Căutările lungi sunt normale doar câteodată; mii la rând vin dintr-un mesaj ostil.
        let depth = if self.steps < MAX_STEPS { MAX_DEPTH } else { 8 };
        for (i, open) in self.open.iter().enumerate().rev().take(depth) {
            self.steps += 1;
            if open.key == key && !open.dead {
                found = Some(i);
                break;
            }
            if walls.contains(&open.wall) {
                break;
            }
        }
        let Some(at) = found else {
            self.missing = key;
            return false;
        };
        if inline && at + 1 < self.open.len() {
            // Ordine greșită: elementul își pierde efectul, cele din interior rămân.
            self.open[at].dead = true;
            self.missing = 0;
            let mut state = if at == 0 { State::default() } else { self.open[at - 1].state };
            for i in at..self.open.len() {
                if !self.open[i].dead {
                    state = self.apply(state, &self.open[i].effect, i);
                }
                self.open[i].state = state;
            }
            self.state = state;
        } else {
            while self.open.len() > at {
                self.pop();
            }
        }
        while self.open.last().is_some_and(|o| o.dead) {
            self.pop();
        }
        true
    }

    fn close_flag(&mut self, flag: u16) {
        while self.state.flags & flag != 0 && !self.open.is_empty() {
            self.pop();
        }
    }

    fn close_tag(&mut self, name: &str) {
        match name {
            "br" => return self.br(),
            _ if VOID.contains(&name) || matches!(name, "hr" | "img") => return,
            _ => {}
        }
        if self.overflow > 0 {
            self.overflow -= 1;
            return self.boundary(natural_break(name));
        }
        const CELL: &[Wall] = &[Wall::Cell, Wall::Table];
        let brk = natural_break(name);
        let found = match name {
            "table" => self.close(name, &[], false),
            "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" => self.close(name, &[Wall::Table], false),
            "li" => self.close(name, &[Wall::List, Wall::Cell, Wall::Table], false),
            _ => self.close(name, CELL, brk == Break::None),
        };
        if !found {
            self.boundary(brk);
        }
    }

    fn open_tag(&mut self, tag: &Tag) {
        let name = &*tag.name;
        match name {
            "br" => return self.br(),
            "img" => return self.image(tag),
            "hr" => {
                self.close_flag(IN_P);
                if !self.done && !self.hidden() {
                    // Mai multe linii una după alta sunt una singură.
                    let after_rule = self.doc.blocks.last() == Some(&Block::Rule);
                    if self.draft.is_some() || !after_rule {
                        self.block(Block::Rule);
                    }
                }
                return;
            }
            _ if VOID.contains(&name) || (tag.slash && name.contains(':')) => return,
            _ => {}
        }
        let mut brk = natural_break(name);
        let mut effect = Effect::default();
        let mut wall = Wall::None;
        let mut list = None;
        // Elementele care le închid pe cele uitate deschise.
        match name {
            "li" => self.close_flag(IN_ITEM),
            "tr" | "tbody" | "thead" | "tfoot" => self.close_flag(IN_ROW),
            "td" | "th" => self.close_flag(IN_CELL),
            "a" if self.state.link != 0 => _ = self.close("a", &[Wall::Cell, Wall::Table], true),
            _ if brk != Break::None => self.close_flag(IN_P),
            _ => {}
        }
        let sign = || tag.attr("type").and_then(|t| t.trim().chars().next());
        match name {
            "b" | "strong" => effect.set |= BOLD,
            "i" | "em" | "cite" | "dfn" | "var" => effect.set |= ITALIC,
            "u" | "ins" => effect.set |= UNDERLINE,
            "s" | "strike" | "del" => effect.set |= STRIKE,
            "code" | "tt" | "kbd" | "samp" => effect.set |= CODE,
            "p" => effect.set |= IN_P,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => effect.heading = name.as_bytes()[1] - b'0',
            "pre" | "listing" => effect.pre = Some(2),
            "blockquote" => effect.quote = true,
            "a" => {
                if let Some(url) = tag.attr("href").and_then(|href| target(&href)) {
                    self.links.push(Link { url, counted: false, dead: false });
                    effect.link = Some(self.links.len() as u32);
                } else {
                    effect.link = Some(0);
                }
            }
            "ul" | "menu" | "dir" | "ol" => {
                let start = tag.attr("start").and_then(|s| s.trim().parse().ok()).unwrap_or(1);
                let default = if name == "ol" { '1' } else { '•' };
                let sign = sign().filter(|c| name == "ol" && matches!(c, 'a' | 'A' | 'i' | 'I')).unwrap_or(default);
                list = Some(List { sign, next: start });
                wall = Wall::List;
                effect.list = true;
                effect.clear |= IN_P | IN_ITEM;
            }
            "li" => {
                effect.item = true;
                effect.set |= IN_ITEM;
            }
            "table" => {
                wall = Wall::Table;
                // Fără DOCTYPE, un tabel nu moștenește mărimea textului: mai bine se vede.
                effect.clear |= IN_P | IN_ROW | IN_CELL | IN_ITEM | TINY;
            }
            "tr" => effect.set |= IN_ROW,
            "td" | "th" => {
                wall = Wall::Cell;
                effect.set |= IN_CELL;
                effect.clear |= IN_P | IN_ITEM;
            }
            _ => {}
        }
        let layout = tag.attr("role").is_some_and(|r| matches!(&*r.trim().to_ascii_lowercase(), "presentation" | "none"));
        if tag.raw("hidden").is_some() {
            effect.set |= HIDE;
        }
        if tag.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|c| c == "yahoo_quoted")) {
            effect.quote = true;
        }
        if let Some(css) = tag.attr("style") {
            self.style(&css, name, &mut effect, &mut brk, &mut list);
        }
        // În Word și în Gmail, paragrafele fără margini sunt rânduri obișnuite.
        if name == "p"
            && brk == Break::Block
            && tag.attr("class").is_some_and(|c| c.starts_with("MsoNormal"))
            && !tag.raw("style").is_some_and(|s| s.contains("mso-margin"))
        {
            brk = Break::Line;
        }
        let at = self.open.len();
        let state = self.apply(self.state, &effect, at);
        if state.flags & HIDE == 0 {
            if self.state.flags & (HIDE | UNSEEN) == 0
                && (tag.attr("background").is_some_and(|url| web(&tidy(&url)).is_some())
                    || tag.raw("style").is_some_and(|css| remote_in_css(&decode(css, true))))
            {
                self.doc.remote_images = true;
            }
            self.boundary(brk);
        }
        if at >= MAX_DEPTH {
            self.overflow += 1;
            // Spațiul dintre celule rămâne și aici.
            self.space |= matches!(name, "td" | "th");
            if name == "tr" {
                self.boundary(Break::Line);
            }
            return;
        }
        match name {
            "table" => {
                // Un tabel într-o celulă: cel din afară doar aranjează pagina.
                if let Some(outer) = self.tables.last_mut() {
                    (outer.data, outer.layout) = (false, true);
                }
                if std::mem::take(&mut self.cell) {
                    self.gap = Break::Block;
                }
                // Tabelele din Word și Excel nu au `<th>`, dar au chenar.
                let border = tag.attr("border").is_some_and(|b| length(&b).is_some_and(|(n, _)| n > 0.0));
                self.tables.push(Table { layout, data: border && !layout, ..Table::default() });
            }
            "td" | "th" if state.flags & HIDE == 0 => self.start_cell(name == "th"),
            "li" => self.start_item(tag),
            _ => {}
        }
        self.missing = 0;
        self.open.push(Open { key: key(name), wall, brk, effect, state, dead: false, list });
        self.state = state;
    }

    fn start_item(&mut self, tag: &Tag) {
        self.marker = match self.state.list.checked_sub(1).and_then(|i| self.open[i as usize].list.as_mut()) {
            Some(list) => {
                if let Some(value) = tag.attr("value").and_then(|v| v.trim().parse().ok()) {
                    list.next = value;
                }
                let number = list.next;
                list.next = number.saturating_add(1);
                marker(list.sign, number, self.state.lists)
            }
            None => "•".into(),
        };
    }

    fn style(&self, css: &str, name: &str, effect: &mut Effect, brk: &mut Break, list: &mut Option<List>) {
        let mut hide = [false; 5];
        let mut overflow = false;
        let mut margin = None;
        for (property, value) in declarations(&plain_css(css)) {
            let mut turn = |flag: u16, on: bool| {
                effect.set = if on { effect.set | flag } else { effect.set & !flag };
                effect.clear = if on { effect.clear & !flag } else { effect.clear | flag };
            };
            let has = |word: &str| value.contains(word);
            match property.as_str() {
                "display" => {
                    hide[0] = value == "none";
                    match value.as_str() {
                        "block" | "flex" | "grid" | "list-item" => *brk = (*brk).max(Break::Line),
                        "inline" if name != "li" => *brk = Break::None,
                        _ => {}
                    }
                }
                "max-height" => hide[1] = zero(&value),
                "opacity" => hide[2] = zero(&value),
                "height" => hide[3] = zero(&value),
                "width" => hide[4] = zero(&value),
                "overflow" => overflow = value == "hidden",
                "visibility" => turn(UNSEEN, matches!(value.as_str(), "hidden" | "collapse")),
                "font-size" => match length(&value) {
                    Some((n, unit)) if n == 0.0 || (n <= 1.0 && matches!(unit, "px" | "pt")) => turn(TINY, true),
                    // Un procent din zero e tot zero.
                    Some((_, "em" | "%" | "ex")) => {}
                    _ => turn(TINY, false),
                },
                "font-weight" => match length(&value) {
                    Some((n, _)) => turn(BOLD, n >= 600.0),
                    None if has("bold") => turn(BOLD, true),
                    None if value == "normal" || value == "lighter" => turn(BOLD, false),
                    None => {}
                },
                "font-style" => turn(ITALIC, has("italic") || has("oblique")),
                "font" => {
                    if has("bold") || value.split(' ').any(|w| matches!(w, "600" | "700" | "800" | "900")) {
                        turn(BOLD, true);
                    }
                    if has("italic") {
                        turn(ITALIC, true);
                    }
                    if value.starts_with("0/") || value.starts_with("0px") || value.starts_with("0 ") {
                        turn(TINY, true);
                    }
                }
                "text-decoration" | "text-decoration-line" => {
                    // `none` nu anulează linia unui element din afară, ca în browsere.
                    if has("underline") && name != "a" {
                        turn(UNDERLINE, true);
                    }
                    if has("line-through") {
                        turn(STRIKE, true);
                    }
                }
                "white-space" => {
                    effect.pre = match value.as_str() {
                        "pre" | "pre-wrap" | "break-spaces" | "pre-line" if effect.pre != Some(2) => Some(1),
                        "normal" | "nowrap" => Some(0),
                        _ => effect.pre,
                    }
                }
                "margin" => margin = Some(value.split(' ').take(3).all(zero)),
                "margin-top" | "margin-bottom" if !zero(&value) => margin = Some(false),
                "list-style" | "list-style-type" => {
                    if let Some(list) = list {
                        list.sign = match () {
                            _ if has("none") => '-',
                            _ if has("lower-alpha") || has("lower-latin") => 'a',
                            _ if has("upper-alpha") || has("upper-latin") => 'A',
                            _ if has("lower-roman") => 'i',
                            _ if has("upper-roman") => 'I',
                            _ if has("decimal") => '1',
                            _ if has("disc") || has("circle") || has("square") => '•',
                            _ => list.sign,
                        };
                    }
                }
                _ => {}
            }
        }
        if hide[..3].contains(&true) || (overflow && (hide[3] || hide[4])) {
            effect.set |= HIDE;
        }
        if name == "p" && margin == Some(true) {
            *brk = (*brk).min(Break::Line);
        }
    }
}

fn marker(sign: char, number: i64, depth: u8) -> String {
    match sign {
        '-' => String::new(),
        '•' => ["•", "◦", "▪"][usize::from(depth.clamp(1, 3)) - 1].into(),
        'a' | 'A' if number > 0 => {
            let mut letters = Vec::new();
            let mut n = number;
            while n > 0 {
                letters.push(char::from(b'a' + ((n - 1) % 26) as u8));
                n = (n - 1) / 26;
            }
            let text: String = letters.iter().rev().collect();
            format!("{}.", if sign == 'A' { text.to_uppercase() } else { text })
        }
        'i' | 'I' if (1..4000).contains(&number) => {
            const ROMAN: [(i64, &str); 13] = [
                (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"),
                (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
            ];
            let mut n = number;
            let mut text = String::new();
            for (value, letters) in ROMAN {
                while n >= value {
                    text.push_str(letters);
                    n -= value;
                }
            }
            format!("{}.", if sign == 'I' { text.to_uppercase() } else { text })
        }
        _ => format!("{number}."),
    }
}

/// Citește un mesaj HTML. Timp liniar, rezultat limitat, orice ar conține mesajul.
pub fn parse(html: &str) -> Doc {
    let mut reader = Reader::new(html);
    let mut builder = Builder::new();
    while let Some(event) = reader.next() {
        match event {
            Event::Text(text) => builder.text(text),
            Event::Open(tag) => builder.open_tag(&tag),
            Event::Close(name) => builder.close_tag(&name),
            Event::Css(css) => builder.doc.remote_images = builder.doc.remote_images || remote_in_css(css),
            Event::Skipped(..) => {}
        }
    }
    builder.finish();
    builder.doc
}

// ───────────────────────────────── Text simplu ─────────────────────────────────

/// Adresa fără părțile pe care oamenii nu le scriu, ca s-o comparăm cu textul linkului.
fn bare_address(address: &str) -> String {
    let address = address.trim();
    let rest = ["https://", "http://", "mailto:"].iter().find_map(|p| strip(address, p)).unwrap_or(address);
    strip(rest, "www.").unwrap_or(rest).trim_end_matches('/').to_lowercase()
}

/// Textul de citit al unui mesaj HTML; citatele au `>` în față, ca în mesajele simple.
pub fn plain(html: &str) -> String {
    let doc = parse(html);
    let mut out = String::new();
    let mut previous: Option<(bool, u8)> = None;
    for block in &doc.blocks {
        let (mut text, item, quote) = match block {
            Block::Rule => ("---".to_owned(), false, 0),
            Block::Image { alt, .. } if alt.is_empty() => continue,
            Block::Image { alt, .. } => (format!("[{alt}]"), false, 0),
            Block::Text(text) => {
                let (depth, marker) = match &text.kind {
                    Kind::Item { depth, marker } => (*depth, marker.as_str()),
                    _ => (0, ""),
                };
                let indent = "  ".repeat(usize::from(depth.saturating_sub(1)).min(10));
                let mut line = indent.clone();
                if !marker.is_empty() {
                    line.push_str(marker);
                    line.push(' ');
                }
                let mut spans = text.spans.iter().peekable();
                while let Some(span) = spans.next() {
                    let start = line.len();
                    line.push_str(&span.text);
                    let Some(link) = &span.style.link else { continue };
                    while let Some(next) = spans.next_if(|s| s.style.link.as_ref() == Some(link)) {
                        line.push_str(&next.text);
                    }
                    if bare_address(&line[start..]) != bare_address(link) {
                        line.push_str(&format!(" ({})", strip(link, "mailto:").unwrap_or(link)));
                    }
                }
                (line, depth > 0, text.quote)
            }
        };
        text = text.replace('\u{A0}', " ");
        let prefix = ">".repeat(quote.min(20).into());
        if let Some((was_item, was_quote)) = previous {
            out.push('\n');
            if !(was_item && item && was_quote == quote) {
                out.push_str(&">".repeat(quote.min(was_quote).min(20).into()));
                out.push('\n');
            }
        }
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&prefix);
            if !prefix.is_empty() && !line.is_empty() {
                out.push(' ');
            }
            out.push_str(line);
        }
        previous = Some((item, quote));
    }
    if doc.shortened {
        out.push_str("\n\n[…]");
    }
    out
}

/// Ce se citește pe ecran: varianta text a unui mesaj HTML poate spune altceva.
pub fn shown(content: &Content) -> String {
    let html = content.html.as_deref().map(plain);
    html.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| content.text.clone())
}

/// Începutul unui mesaj, pentru listă (vezi `text::glimpse`). Ambele variante pot fi tăiate
/// oriunde. Html-ul se folosește doar când textul simplu nu spune nimic.
pub fn glimpse(plain: &str, html: Option<&str>) -> String {
    // Unii expeditori pun html și în varianta simplă.
    let start = plain[..plain.floor_char_boundary(2_000)].to_ascii_lowercase();
    let marks = ["<html", "<!doctype", "<body", "<head", "<table", "<div", "<style", "<span", "<p>", "<br", "<td", "<a href"];
    let own = if marks.iter().any(|m| start.contains(m)) { first_text(plain) } else { text::glimpse(plain) };
    match html {
        Some(html) if own.is_empty() => first_text(html),
        _ => own,
    }
}

fn first_text(html: &str) -> String {
    let mut html = &html[..html.floor_char_boundary(64_000)];
    // Un titlu sau alt element ascuns, tăiat înainte să se închidă, s-ar vedea ca text.
    let lower = html.to_ascii_lowercase();
    for name in SKIPPED {
        let open = lower.rfind(&format!("<{name}"));
        if let Some(open) = open.filter(|at| *at < html.len() && !lower[*at..].contains(&format!("</{name}"))) {
            html = &html[..open];
        }
    }
    // La fel o etichetă sau o entitate din care a venit doar începutul.
    let begins = |c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?');
    if let Some(open) = html.rfind('<').filter(|at| !html[*at..].contains('>') && html[at + 1..].chars().next().is_none_or(begins)) {
        html = &html[..open];
    }
    if let Some(open) = html.rfind('&').filter(|at| html.len() - at < 12 && !html[*at..].contains([';', ' '])) {
        html = &html[..open];
    }
    let mut out = String::new();
    for block in &parse(html).blocks {
        let Block::Text(block) = block else { continue };
        if block.quote > 0 {
            out.push_str("> ");
        }
        block.spans.iter().for_each(|s| out.push_str(&s.text));
        out.push('\n');
    }
    text::glimpse(&out)
}

// ───────────────────────────── Pagina pentru browser ─────────────────────────────

/// Ce nu e aici dispare, iar textul din interior rămâne.
pub(crate) const TAGS: [&str; 74] = [
    "a", "abbr", "acronym", "address", "article", "aside", "b", "big", "blockquote", "br", "caption",
    "center", "cite", "code", "col", "colgroup", "dd", "del", "dfn", "div", "dl", "dt", "em",
    "figcaption", "figure", "font", "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "i",
    "img", "ins", "kbd", "li", "main", "mark", "nav", "ol", "p", "pre", "q", "rp", "rt", "ruby", "s",
    "samp", "section", "small", "span", "strike", "strong", "sub", "sup", "table", "tbody", "td",
    "tfoot", "th", "thead", "time", "tr", "tt", "u", "ul", "var", "wbr", "dir", "menu",
];

pub(crate) const ATTRS: [&str; 32] = [
    "align", "alt", "bgcolor", "border", "bordercolor", "cellpadding", "cellspacing", "class", "clear",
    "color", "colspan", "compact", "dir", "face", "height", "hspace", "id", "lang", "noshade", "nowrap",
    "role", "rowspan", "scope", "size", "span", "start", "text", "title", "valign", "value", "vspace",
    "width",
];

/// SVG lipsește: poate conține cod.
const IMAGES: [&str; 9] = [
    "image/png", "image/jpeg", "image/jpg", "image/pjpeg", "image/gif", "image/webp", "image/bmp",
    "image/avif", "image/x-icon",
];

pub(crate) fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\u{A0}' => out.push_str("&nbsp;"),
            '\n' | '\t' => out.push(c),
            c if c.is_control() || turns_text(c) => {}
            c => out.push(c),
        }
    }
}

struct Page<'a> {
    images: HashMap<String, (&'a str, &'a [u8])>,
    encoded: HashMap<String, String>,
    embedded: usize,
    remote: bool,
}

impl Page<'_> {
    /// Sursa unei imagini, dacă are voie în pagină.
    fn source(&mut self, url: &str) -> Option<String> {
        if let Some(data) = strip(url.trim_start(), "data:") {
            let (mime, bytes) = data.split_once(',')?;
            let mime = mime.to_ascii_lowercase();
            let mime = mime.strip_suffix(";base64")?;
            let mime = mime.split(';').next().unwrap_or_default().trim();
            let bytes: String = bytes.chars().filter(|c| !c.is_whitespace()).collect();
            let valid = bytes.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
            self.embedded += bytes.len();
            let fits = self.embedded <= MAX_EMBEDDED;
            return (fits && valid && IMAGES.contains(&mime)).then(|| format!("data:{mime};base64,{bytes}"));
        }
        let url = tidy(url);
        if let Some(id) = cid(&url) {
            if !self.encoded.contains_key(&id) {
                let (mime, bytes) = self.images.get(&id)?;
                let mime = IMAGES.iter().find(|m| m.eq_ignore_ascii_case(mime.split(';').next().unwrap_or_default().trim()))?;
                if self.embedded + bytes.len() / 3 * 4 > MAX_EMBEDDED {
                    return None;
                }
                let data = format!("data:{mime};base64,{}", base64::STANDARD.encode(bytes));
                self.encoded.insert(id.clone(), data);
            }
            let data = &self.encoded[&id];
            self.embedded += data.len();
            return (self.embedded <= MAX_EMBEDDED).then(|| data.clone());
        }
        let url = web(&url).filter(|_| self.remote)?;
        Some(match url.strip_prefix("http://") {
            Some(rest) => format!("https://{rest}"),
            None => url,
        })
    }

    fn css(&mut self, css: &str) -> String {
        // Întâi se scot caracterele care pot despărți un cuvânt interzis.
        let css: String =
            css.chars().filter(|c| (!c.is_control() || matches!(c, '\n' | '\t')) && !turns_text(*c)).collect();
        let css = each_url(&plain_css(&css), |url, image| if image { self.source(url) } else { None });
        // Fără `<`, nimic din CSS nu poate închide `</style>`.
        let mut css = css.replace("<!--", " ").replace("-->", " ").replace('<', " ");
        // CSP oprește deja tot ce urmează; aici doar nu mai ajunge în fișier.
        const BANNED: [&str; 7] =
            ["@import", "expression", "javascript:", "vbscript:", "-moz-binding", "behavior", "file:"];
        let lower = css.to_ascii_lowercase();
        let mut found: Vec<(usize, usize)> =
            BANNED.iter().flat_map(|word| lower.match_indices(word)).map(|(i, w)| (i, w.len())).collect();
        if !found.is_empty() {
            found.sort_unstable();
            let mut out = String::with_capacity(css.len());
            let mut at = 0;
            for (start, len) in found {
                out.push_str(&css[at..start]);
                out.push_str("x-blocat");
                at = start + len;
            }
            out.push_str(&css[at..]);
            css = out;
        }
        css
    }

    /// Atributele permise, gata scrise.
    fn attrs(&mut self, out: &mut String, tag: &Tag) {
        let mut write = |name: &str, value: &str| {
            out.push(' ');
            out.push_str(name);
            out.push_str("=\"");
            escape(out, value);
            out.push('"');
        };
        let name = &*tag.name;
        let mut seen: Vec<String> = Vec::new();
        for (raw, value) in &tag.attrs {
            let attr = raw.to_ascii_lowercase();
            let special = matches!(attr.as_str(), "style" | "href" | "src" | "background" | "type");
            // Repetările le ignoră și browserele.
            if !(special || ATTRS.contains(&attr.as_str())) || seen.contains(&attr) {
                continue;
            }
            seen.push(attr.clone());
            let value = decode(value, true);
            match attr.as_str() {
                "style" => write("style", &self.css(&value)),
                "href" if name == "a" => {
                    if let Some(url) = target(&value) {
                        write("href", &url);
                        write("rel", "noopener noreferrer");
                    }
                }
                "src" if name == "img" => {
                    if let Some(url) = self.source(&value) {
                        write("src", &url);
                    }
                }
                "background" => {
                    if let Some(url) = self.source(&value) {
                        write("background", &url);
                    }
                }
                "type" if matches!(name, "ol" | "ul" | "li") => write("type", &value),
                _ if special => {}
                known => write(known, &value),
            }
        }
    }
}

/// Mesajul ca pagină de sine stătătoare, fără cod. Rămâne doar ce e în TAGS și ATTRS, iar
/// CSP oprește orice ar mai scăpa. `images`: identificator, tip și conținut.
/// `remote`: imaginile din internet au voie să se încarce, prin https.
pub fn page(html: &str, title: &str, images: &[(String, String, Vec<u8>)], remote: bool) -> String {
    let mut page = Page {
        images: images
            .iter()
            .filter_map(|(id, mime, bytes)| {
                let id = strip(id.trim(), "cid:").unwrap_or(id.trim());
                Some((cid(&format!("cid:{}", id.replace('%', "%25")))?, (mime.as_str(), bytes.as_slice())))
            })
            .collect(),
        encoded: HashMap::new(),
        embedded: 0,
        remote,
    };
    let mut body_attrs: Option<String> = None;
    let mut body = String::with_capacity(html.len());
    let mut reader = Reader::new(html);
    while let Some(event) = reader.next() {
        match event {
            Event::Text(text) => escape(&mut body, &decode(text, false)),
            Event::Css(css) => {
                body.push_str("<style>");
                body.push_str(&page.css(css));
                body.push_str("</style>");
            }
            Event::Open(tag) if tag.name == "body" => {
                if body_attrs.is_none() {
                    let mut attrs = String::new();
                    page.attrs(&mut attrs, &tag);
                    body_attrs = Some(attrs);
                }
            }
            Event::Open(tag) if TAGS.contains(&&*tag.name) => {
                // Pixelii de urmărire nu se încarcă nici în browser.
                if tag.name == "img" && is_pixel(&tag) {
                    continue;
                }
                body.push('<');
                body.push_str(&tag.name);
                page.attrs(&mut body, &tag);
                body.push('>');
            }
            Event::Close(name) if TAGS.contains(&&*name) => {
                body.push_str("</");
                body.push_str(&name);
                body.push('>');
            }
            _ => {}
        }
    }
    let mut out = String::with_capacity(body.len() + 600);
    out.push_str("<!DOCTYPE html>\n<html><head><meta http-equiv=\"Content-Security-Policy\" content=\"");
    out.push_str("default-src 'none'; style-src 'unsafe-inline'; img-src data:");
    out.push_str(if remote { " https:" } else { "" });
    out.push_str("; font-src 'none'; form-action 'none'; base-uri 'none'\">\n<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"referrer\" content=\"no-referrer\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>");
    escape(&mut out, title);
    out.push_str("</title></head>\n<body");
    out.push_str(&body_attrs.unwrap_or_default());
    out.push('>');
    out.push_str(&body);
    out.push_str("</body></html>\n");
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Documentul pe rânduri scurte: `P text`, `H1 …`, `I1• …`, `>P …`, cu marcaje în stil Markdown.
    fn show(html: &str) -> Vec<String> {
        lines(&parse(html))
    }

    fn lines(doc: &Doc) -> Vec<String> {
        let one = |block: &Block| match block {
            Block::Rule => "---".to_owned(),
            Block::Image { source: Source::Cid(id), alt } => format!("IMG cid:{id} {alt}"),
            Block::Image { source: Source::Remote(url), alt } => format!("IMG {url} {alt}"),
            Block::Text(text) => {
                let kind = match &text.kind {
                    Kind::Paragraph => "P".to_owned(),
                    Kind::Heading(n) => format!("H{n}"),
                    Kind::Item { depth, marker } => format!("I{depth}{marker}"),
                    Kind::Pre => "PRE".to_owned(),
                };
                let mut out = format!("{}{kind} ", ">".repeat(text.quote.into()));
                for Span { text, style } in &text.spans {
                    let marks: String = [(style.bold, '*'), (style.italic, '/'), (style.underline, '_'), (style.strike, '~'), (style.code, '`')]
                        .iter()
                        .filter(|(on, _)| *on)
                        .map(|(_, c)| *c)
                        .collect();
                    let back: String = marks.chars().rev().collect();
                    match &style.link {
                        Some(url) => out.push_str(&format!("{marks}[{text}]({url}){back}")),
                        None => out.push_str(&format!("{marks}{text}{back}")),
                    }
                }
                out
            }
        };
        doc.blocks.iter().map(one).collect()
    }

    /// Ce trebuie să fie adevărat pentru orice intrare.
    fn check(doc: &Doc) {
        assert!(doc.blocks.len() <= MAX_BLOCKS);
        let (mut chars, mut links, mut images) = (0, 0, 0);
        for block in &doc.blocks {
            match block {
                Block::Rule => {}
                Block::Image { source, alt } => {
                    images += 1;
                    assert!(alt.chars().count() <= MAX_ALT && !alt.contains(dropped));
                    if let Source::Remote(url) = source {
                        assert!(url.starts_with("https://") || url.starts_with("http://"));
                    }
                }
                Block::Text(text) => {
                    assert!(!text.spans.is_empty());
                    let all: String = text.spans.iter().map(|s| s.text.as_str()).collect();
                    assert!(!all.trim_matches(blank).is_empty(), "bloc gol: {all:?}");
                    assert!(!all.ends_with(blank));
                    assert!(text.kind == Kind::Pre || (!all.starts_with(blank) && !all.contains("\n\n")), "{all:?}");
                    assert!(!all.contains(|c| c != '\n' && c != '\t' && dropped(c)));
                    assert!(all.split(|c: char| c.is_ascii_whitespace()).all(|w| w.chars().count() <= LONG));
                    assert!(all.lines().all(|l| l.chars().count() <= 2 * LONG + 3));
                    chars += all.chars().count();
                    for span in &text.spans {
                        assert!(!span.text.is_empty());
                        let Some(url) = &span.style.link else { continue };
                        links += 1;
                        assert!(url.len() <= MAX_URL && !url.contains(|c: char| c.is_control() || c.is_whitespace() || turns_text(c)));
                        assert!(["http://", "https://", "mailto:"].iter().any(|s| url.starts_with(s)), "{url}");
                    }
                }
            }
        }
        assert!(chars <= MAX_CHARS && images <= MAX_IMAGES && links <= MAX_SPANS);
    }

    /// Desface pagina din nou, strict, fără codul care a scris-o: după antetul nostru au voie
    /// doar etichete și atribute permise, scrise exact în forma noastră.
    fn audit(html: &str, remote: bool) {
        let start = "<!DOCTYPE html>\n<html><head><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data:";
        let rest = html.strip_prefix(start).expect("CSP e primul element");
        assert_eq!(rest.starts_with(" https:;"), remote);
        let (_, rest) = rest.split_once("<title>").unwrap();
        let (title, rest) = rest.split_once("</title></head>\n").unwrap();
        assert!(!title.contains(['<', '"']));
        let rest = rest.strip_suffix("</body></html>\n").unwrap();
        assert!(!rest.contains(|c: char| (c.is_control() && c != '\n' && c != '\t') || turns_text(c)));
        let css = |css: &str| {
            let lower = css.to_ascii_lowercase();
            for bad in ["@import", "expression", "javascript:", "vbscript:", "-moz-binding", "behavior", "\\", "<", "/*", "file:"] {
                assert!(!lower.contains(bad), "{bad} în {css}");
            }
            for part in lower.split("url(").skip(1) {
                let ok = part.starts_with("\"data:image/") || (remote && part.starts_with("\"https://"));
                assert!(ok, "url({part}");
            }
        };
        let mut parts = rest.split('<');
        assert_eq!(parts.next(), Some(""));
        let mut in_style = false;
        for part in parts {
            let (tag, text) = part.split_once('>').expect("etichetă neînchisă");
            assert!(!text.contains('"') || in_style || tag == "style", "{part}");
            if let Some(name) = tag.strip_prefix('/') {
                assert!(name == "style" || TAGS.contains(&name), "</{name}>");
                assert_eq!(in_style, name == "style");
                in_style = false;
                continue;
            }
            assert!(!in_style, "etichetă în CSS: {part}");
            if tag == "style" {
                in_style = true;
                css(text);
                continue;
            }
            let name = tag.split(' ').next().unwrap();
            assert!(name == "body" || TAGS.contains(&name), "<{name}>");
            let mut attrs = &tag[name.len()..];
            while !attrs.is_empty() {
                let (attr, value) = attrs.strip_prefix(' ').and_then(|a| a.split_once("=\"")).unwrap();
                let (value, next) = value.split_once('"').unwrap();
                attrs = next;
                let value = decode(value, true);
                match attr {
                    "href" => assert!(name == "a" && target(&value).as_deref() == Some(&*value), "{value}"),
                    "rel" => assert_eq!(value, "noopener noreferrer"),
                    "src" | "background" => {
                        assert!(value.starts_with("data:image/") || (remote && value.starts_with("https://")), "{value}");
                        assert!(!value.contains("svg+xml") || !value.starts_with("data:"));
                    }
                    "style" => css(&value),
                    "type" => assert!(matches!(name, "ol" | "ul" | "li")),
                    _ => assert!(ATTRS.contains(&attr), "{attr}"),
                }
            }
        }
        assert!(!in_style);
    }

    fn body(html: &str, remote: bool) -> String {
        let page = page(html, "x", &[], remote);
        audit(&page, remote);
        page.split_once("</head>\n").unwrap().1.strip_suffix("</body></html>\n").unwrap().to_owned()
    }

    #[test]
    fn paragraphs_and_spaces() {
        assert_eq!(show("<p>Bună \n\t ziua,</p>\n\n<p> Ne vedem <b> mâine </b> . </p>"), ["P Bună ziua,", "P Ne vedem *mâine* ."]);
        assert_eq!(show("a<br>b<br><br><br><br>c<br>"), ["P a\nb", "P c"]);
        assert_eq!(show("<p>unu<p>doi<div>trei</div>"), ["P unu", "P doi", "P trei"]);
        assert_eq!(show("<p>a</p><p>&nbsp;</p><p><br></p><p> \u{200C}&zwnj;&#847; </p><p>b</p>"), ["P a", "P b"]);
        assert_eq!(show("doar text"), ["P doar text"]);
        assert_eq!(show("·&nbsp;&nbsp;&nbsp; Primul &nbsp; punct"), ["P ·\u{A0}Primul punct"]);
        assert_eq!(show(""), [] as [&str; 0]);
        assert_eq!(show("<div> <p> </p> </div>"), [] as [&str; 0]);
    }

    #[test]
    fn inline_styles() {
        assert_eq!(
            show("<strong>a</strong> <em>b</em> <u>c</u> <s>d</s> <del>e</del> <code>f</code> <i><b>g</b></i>"),
            ["P *a* /b/ _c_ ~d e~ `f` */g/*"]
        );
        assert_eq!(
            show("<span style='font-weight:700;FONT-STYLE: Italic'>a</span><span style='text-decoration:line-through underline'>b</span><font style=\"font-weight:bold !important\">c</font>"),
            ["P */a/*_~b~_*c*"]
        );
        assert_eq!(show("<b>a<span style='font-weight:normal'>b</span>c</b>"), ["P *a*b*c*"]);
        assert_eq!(show("<b><i>a</b>b</i>c"), ["P */a/*/b/c"]);
        assert_eq!(show("<h1>Titlu</h1><h3>Mic<br>de tot</h3>x"), ["H1 Titlu", "H3 Mic\nde tot", "P x"]);
    }

    #[test]
    fn entities() {
        assert_eq!(show("&Icirc;n &#537;i &#x21B; &abreve;&scedil;&tcedil; &Lstrok;&oacute;d&zacute; &rcaron; &odblac;"), ["P În și ț ăşţ Łódź ř ő"]);
        assert_eq!(show("&#128;5 &#147;a&#148; &#150; &#x99;"), ["P €5 “a” – ™"]);
        assert_eq!(show("AT&T &amp;amp; &lt;b&gt; &copy 2025 &nosuch; &; &#; &#x; & a&nbspb"), ["P AT&T &amp; <b> © 2025 &nosuch; &; &#; &#x; & a\u{A0}b"]);
        assert_eq!(show("&#0;&#xD800;&#99999999999999999999;"), ["P \u{FFFD}\u{FFFD}\u{FFFD}"]);
        assert_eq!(show("<a href='https://x.ro/?a=1&copy=2&amp;lt=3&reg'>x</a>"), ["P [x](https://x.ro/?a=1&copy=2&lt=3®)"]);
        assert_eq!(entity("hellip;", false), Some(('…', 7)));
        assert_eq!(entity("THORN;", false), Some(('Þ', 6)));
        assert_eq!(entity("yuml;", false), Some(('ÿ', 5)));
        assert_eq!(entity("aacute;", false), Some(('á', 7)));
        assert_eq!(entity("apos", false), None);
        assert_eq!(NAMED.split_ascii_whitespace().count() % 2, 0);
        for pair in NAMED.split_ascii_whitespace().collect::<Vec<_>>().chunks(2) {
            assert!(pair[0].chars().all(|c| c.is_ascii_alphanumeric()) && pair[1].chars().count() == 1, "{pair:?}");
        }
    }

    #[test]
    fn lists() {
        assert_eq!(
            show("<ul><li>a<li>b<ul><li>c</li></ul>d</li></ul><p>e</p>"),
            ["I1• a", "I1• b", "I2◦ c", "I1 d", "P e"]
        );
        assert_eq!(
            show("<ol start=9><li>a</li><li><p>b</p><p>c</p></li><li value='20'>d</li><li>e</li></ol>"),
            ["I19. a", "I110. b", "I1 c", "I120. d", "I121. e"]
        );
        assert_eq!(show("<ol type=a start=26><li>a<li>b</ol><ol style='list-style-type:upper-roman'><li>c<li>d</ol>"), ["I1z. a", "I1aa. b", "I1I. c", "I1II. d"]);
        assert_eq!(show("<ul style='list-style:none'><li>Acasă</li><li></li><li>Oferte</li></ul>"), ["I1 Acasă", "I1 Oferte"]);
        assert_eq!(show("<li>singur</li>"), ["I1• singur"]);
        assert_eq!(show("<ul><li><h3>Titlu</h3>text</ul>"), ["I1• *Titlu*", "I1 text"]);
    }

    #[test]
    fn quotes_pre_and_rules() {
        assert_eq!(show("a<blockquote>b<blockquote><p>c</p></blockquote>d</blockquote>e"), ["P a", ">P b", ">>P c", ">P d", "P e"]);
        assert_eq!(show("<pre>\n  fn a() {\r\n\r\n\tb  c\n}\n\n</pre>x"), ["PRE   fn a() {\n\n\tb  c\n}", "P x"]);
        assert_eq!(show("<hr><hr>a<hr/><hr>b"), ["---", "P a", "---", "P b"]);
        assert_eq!(show("<div style='white-space: pre-wrap'>unu\ndoi\n\ntrei   patru</div>"), ["P unu\ndoi", "P trei patru"]);
    }

    #[test]
    fn only_safe_links() {
        assert_eq!(show("<a href=\" HTTPS://x.ro/a b\n\">x</a>"), ["P [x](https://x.ro/a%20b)"]);
        assert_eq!(show("<a href='mailto:ana@x.ro?subject=Bun%C4%83 ziua'>x</a>"), ["P [x](mailto:ana@x.ro?subject=Bun%C4%83%20ziua)"]);
        assert_eq!(show("<a href='//x.ro/a'>x</a> <a href=www.x.ro>y</a>"), ["P [x](https://x.ro/a) [y](https://www.x.ro)"]);
        assert_eq!(show("<a href=\"https://banca.ro\\@rau.ro\">x</a>"), ["P [x](https://banca.ro/@rau.ro)"]);
        for bad in ["javascript:alert(1)", " java\nscript:alert(1)", "&#106;avascript:alert(1)", "\u{1}javascript:x", "vbscript:x", "data:text/html,x",
            "file:///etc/passwd", "smb://x/y", "#sus", "/relativ", "http://", "https:///x", "mailto:", "tel:0721", "http:x.ro", ""] {
            assert_eq!(show(&format!("<a href=\"{bad}\">x</a>")), ["P x"], "{bad:?}");
        }
        assert_eq!(show("<a href='https://x.ro'>x<a href='https://y.ro'>y</a>z"), ["P [x](https://x.ro)[y](https://y.ro)z"]);
        assert_eq!(show("vezi<a href='https://x.ro'> aici </a>acum"), ["P vezi [aici](https://x.ro) acum"]);
        assert_eq!(show("<a href=\u{201D}https://x.ro\u{201D}>x</a>"), ["P [x](https://x.ro)"]);
    }

    #[test]
    fn no_deceiving_characters() {
        assert_eq!(show("fac\u{202E}tura&#8238;&#x2066;\0&#1;\u{7}.pdf"), ["P factura.pdf"]);
        assert_eq!(show("<a href='https://x.ro/\u{202E}&#x202e;a'>x</a>"), ["P [x](https://x.ro/a)"]);
        assert_eq!(show("<img src=cid:a alt='a\u{202E}\0 b\n  c'>"), ["IMG cid:a a b c"]);
        assert_eq!(show("👨\u{200D}👩\u{200D}👧"), ["P 👨\u{200D}👩\u{200D}👧"]);
    }

    #[test]
    fn glimpse_of_cut_html() {
        let mail = "<!DOCTYPE html><html><head><title>Titlu</title><style>.a{color:red}</style></head><body><!-- ascuns -->\
                    <div style='display:none'>preheader</div><h1>Bun ven&#105;t</h1><p>Contul e <a href='https://t.x.ro/c?id=9'>gata</a>.</p></body></html>";
        assert_eq!(glimpse("", Some(mail)), "Bun venit Contul e gata.");
        assert_eq!(glimpse(mail, None), "Bun venit Contul e gata."); // html în varianta simplă
        assert_eq!(glimpse("Text simplu", Some(mail)), "Text simplu");
        assert_eq!(glimpse("Your email client does not support HTML", Some(mail)), "Bun venit Contul e gata.");
        // Oriunde s-ar tăia, nu apare nimic din ce e în spatele textului.
        for end in 0..mail.len() {
            let shown = glimpse("", Some(&mail[..end]));
            assert!("Bun venit Contul e gata.".starts_with(&*shown), "{end}: {shown}");
        }
        assert_eq!(glimpse("", Some("<p>Răspuns</p><blockquote>citat</blockquote>")), "Răspuns");
        // Un singur șir de semne, cât un mesaj întreg.
        let started = std::time::Instant::now();
        for hostile in ["<style", "<title>", "<div>", "<!--", "&#847;", "<svg></svg"] {
            glimpse("", Some(&hostile.repeat(100_000)));
        }
        assert!(started.elapsed().as_secs() < 3);
    }

    #[test]
    fn hidden_text_is_skipped() {
        for css in ["display:none", "display: NONE !important", "visibility:hidden", "font-size:0", "font-size:0px;line-height:0", "max-height:0;overflow:hidden",
            "max-height:0px", "opacity:0", "height:0;overflow:hidden", "color:red;/* x */display:/**/none", "font-size:1px;color:#fff"] {
            assert_eq!(show(&format!("<div style=\"{css}\">Ascuns <b>și</b> <p>mai ascuns</p></div><p>Vizibil</p>")), ["P Vizibil"], "{css}");
        }
        assert_eq!(show("a<span style='display:none'>x<div>y</div></span>b"), ["P ab"]);
        // Așa arată coloanele MJML: mărimea zero e pusă doar ca să dispară spațiile.
        assert_eq!(show("<td style='font-size:0px'><div style='font-size:100%'>x</div><div style='font-size:14px'>Text</div></td>"), ["P Text"]);
        assert_eq!(show("<div style='visibility:hidden'>x<span style='visibility:visible'>y</span></div>"), ["P y"]);
        assert_eq!(show("<div style='display:none;display:block'>y</div>"), ["P y"]);
        assert_eq!(show("<div style='max-height:0;max-height:none'>y</div><p hidden>z</p>"), ["P y"]);
        assert_eq!(show("<script>if (a<b) '</p>'</script><STYLE>p{}</STYLE ><title>T</title><template><p>x</p></template><svg><text>s</text></svg>y"), ["P y"]);
        assert_eq!(show("<html><head><meta charset=x><title>T</title> rest <link rel=x></head><body>y"), ["P y"]);
        assert_eq!(show("<head><title>T</title><p>fără sfârșit de head"), ["P fără sfârșit de head"]);
    }

    #[test]
    fn comments_and_cdata() {
        assert_eq!(show("a<!-- <p>x</p> -- > -->b<!---->c<!-->d<!--->e<!-- x --!>f"), ["P abcdef"]);
        assert_eq!(show("<!--[if mso]><table><tr><td>Outlook</td></tr></table><![endif]-->a<!--[if !mso]><!-->b<!--<![endif]--><![if !vml]>c<![endif]>"), ["P abc"]);
        assert_eq!(show("<?xml version='1.0'?><!DOCTYPE html PUBLIC '-//W3C//DTD'>a<![CDATA[ x > y ]]>b</>c</ x>d"), ["P abcd"]);
        assert_eq!(show("a<!-- neînchis <p>b</p>"), ["P a"]);
    }

    #[test]
    fn malformed_markup() {
        assert_eq!(show("1 < 2 && 3 > 2 <3 a<b"), ["P 1 < 2 && 3 > 2 <3 a"]);
        assert_eq!(show("<a href=\"https://x.ro>text</a> și <b>gros</b>"), ["P [text](https://x.ro) și *gros*"]);
        assert_eq!(show("<a href='https://x.ro/?q=\">\"' title=x>a</a>"), ["P [a](https://x.ro/?q=%22%3E%22)"]);
        assert_eq!(show("<A HREF = https://x.ro/a/b >a</A ><b / class=x>b</b/>"), ["P [a](https://x.ro/a/b)*b*"]);
        assert_eq!(show("</p></div></table></b>a</i></br>b"), ["P a\nb"]);
        assert_eq!(show("<b><div>a</b>b</div>c"), ["P *a*b\nc"]);
        assert_eq!(show("<table><tr><td><b>a<td>b<tr><td>c</table>d"), ["P *a* b\nc", "P d"]);
        assert_eq!(show("ă<ț>î"), ["P ă<ț>î"]);
        assert_eq!(show("<title>uitat <p>a</p>"), ["P uitat", "P a"]);
        assert_eq!(show("<"), ["P <"]);
        assert_eq!(show("a</"), ["P a</"]);
    }

    #[test]
    fn layout_tables() {
        assert_eq!(show("<table><tr><td>Comandă</td><td>&nbsp;</td><td>123</td></tr><tr><td>Total</td><td>50 lei</td></tr></table>"), ["P Comandă 123\nTotal 50 lei"]);
        assert_eq!(show("<table><tr><td><p>a</p><p>b</p></td><td><div>c</div></td></tr><tr><td>d</td></tr></table>"), ["P a", "P b", "P c", "P d"]);
        assert_eq!(
            show("<table width=600><tr><td><table><tr><td> <table><tr><td>Titlu</td></tr></table> </td></tr></table></td></tr><tr><td height=20>&nbsp;</td></tr><tr><td>Text</td></tr></table>"),
            ["P Titlu", "P Text"]
        );
        assert_eq!(show("x<table><tr><td>a</td><td><table><tr><td>b</td></tr></table></td><td>c</td></tr></table>y"), ["P x", "P a", "P b", "P c", "P y"]);
    }

    #[test]
    fn data_tables() {
        assert_eq!(
            show("<table><thead><tr><th>Produs</th><th>Preț</th></tr></thead><tbody><tr><td><p>Carte</p></td><td><p>50</p></td><td></td></tr><tr><th>Total</th><td>50</td></tr></tbody></table>"),
            ["P Produs · Preț\nCarte · 50\nTotal · 50"]
        );
        assert_eq!(
            show("<table class=MsoTableGrid border=1><tr><td><p class=MsoNormal><b>Nume</b></p></td><td><p class=MsoNormal>Oraș</p></td></tr><tr><td><p>Ana</p></td><td><ul><li>Iași</ul></td></tr></table>"),
            ["P *Nume* · Oraș\nAna", "I1• Iași"]
        );
        // `<th>` e folosit și la aranjarea coloanelor (Foundation for Emails).
        assert_eq!(show("<table><tr><th><table><tr><th>stânga</th></tr></table></th><th><table><tr><th>dreapta</th></tr></table></th></tr></table>"), ["P stânga", "P dreapta"]);
        assert_eq!(show("<table role=presentation><tr><th>a</th><th>b</th></tr></table>"), ["P a b"]);
    }

    #[test]
    fn images() {
        let doc = parse("a<img src='cid:poza%40x' alt='Poză'>b<img src=\"data:image/png;base64,AAAA\">");
        assert_eq!(lines(&doc), ["P a", "IMG cid:poza@x Poză", "P b"]);
        assert!(!doc.remote_images);
        let doc = parse("<img src=http://x.ro/a.png width=100% height='40'>");
        assert_eq!((lines(&doc), doc.remote_images), (vec!["IMG http://x.ro/a.png ".to_owned()], true));
        for pixel in ["width=1 height=1", "width='0'", "height=\"2px\"", "style='width:1px;height:1px'", "style='display:none'", "hidden"] {
            let doc = parse(&format!("a<img src='https://x.ro/p' {pixel}>b"));
            assert_eq!((lines(&doc), doc.remote_images), (vec!["P ab".to_owned()], false), "{pixel}");
        }
        // Un buton făcut din imagine rămâne un link care merge.
        let doc = parse("Vezi<a href='https://x.ro/o'><img src='https://x.ro/b.png' alt='Oferta zilei'></a>acum");
        assert_eq!((lines(&doc), doc.remote_images), (vec!["P Vezi [Oferta zilei](https://x.ro/o) acum".to_owned()], true));
    }

    #[test]
    fn remote_images_in_css() {
        for yes in ["<table background='http://x.ro/f.png'>", "<td background=//x.ro/f.png>", "<div style=\"background:url('https://x.ro/a.png') no-repeat\">",
            "<div style='background-image: URL( https://x.ro/a.png )'>", "<style>.a{color:red;background:#fff url(https://x.ro/a)}</style>",
            "<div style='background:u\\rl(https://x.ro/a)'>", "<img srcset='https://x.ro/a 2x'>", "<body background='https://x.ro/a'>"] {
            assert!(parse(yes).remote_images, "{yes}");
        }
        for no in ["<div style='background:url(data:image/png;base64,AA)'>", "<style>@import url(https://f.ro/css); @font-face{font-family:x; src: url(https://f.ro/x.woff)}</style>",
            "<td background='#fff'>", "<img src='cid:a'>", "<p>url(https://x.ro/a)</p>", "<a href='https://x.ro/a.png'>x</a>", "<!-- <img src='https://x.ro/a'> -->"] {
            assert!(!parse(no).remote_images, "{no}");
        }
    }

    #[test]
    fn newsletter() {
        let html = r##"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN" "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd">
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Reduceri</title>
<!--[if gte mso 9]><xml><o:OfficeDocumentSettings><o:PixelsPerInch>96</o:PixelsPerInch></o:OfficeDocumentSettings></xml><![endif]-->
<style type="text/css">@import url('https://fonts.x.ro/css?family=Lato'); body { margin:0 } @media only screen { .m { width:100%!important } }</style></head>
<body bgcolor="#f4f4f4"><div style="display:none;font-size:1px;max-height:0;overflow:hidden">Numai azi! &#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0"><tr><td align="center" style="font-size:0px;padding:20px 0">
 <!--[if mso | IE]><table width="600"><tr><td><![endif]-->
 <table width="600"><tbody><tr><td><a href="https://t.magazin.ro/c?id=1&amp;u=2" target="_blank"><img src="https://img.magazin.ro/logo.png" alt="Magazin" width="200" style="display:block"></a></td></tr>
 <tr><td style="font-size:0;line-height:0" height="20">&nbsp;</td></tr>
 <tr><td style="font-size:28px"><h1 style="margin:0">Reduceri   de iarnă</h1></td></tr>
 <tr><td><div style="font-family:Arial;font-size:16px;line-height:1.5">Bună, <strong>Andrei</strong>!<br/><br/>
   Avem oferte la:<ul><li>schiuri</li><li>bocanci &ndash; <span style="color:red">-30%</span></li></ul></div></td></tr>
 <tr><td><table><tr><td bgcolor="#0a0"><a href="https://t.magazin.ro/c?id=3" style="display:inline-block;color:#fff;text-decoration:none">Vezi oferta</a></td></tr></table></td></tr>
 </tbody></table>
 <!--[if mso | IE]></td></tr></table><![endif]-->
</td></tr><tr><td style="font-size:12px"><a href="https://t.magazin.ro/fb">Facebook</a> | <a href="https://t.magazin.ro/dez">Dezabonare</a></td></tr></table>
<img src="https://t.magazin.ro/open.gif?u=2" width="1" height="1" alt=""></body></html>"##;
        let doc = parse(html);
        assert_eq!(
            lines(&doc),
            [
                "P [Magazin](https://t.magazin.ro/c?id=1&u=2)",
                "H1 Reduceri de iarnă",
                "P Bună, *Andrei*!",
                "P Avem oferte la:",
                "I1• schiuri",
                "I1• bocanci – -30%",
                "P [Vezi oferta](https://t.magazin.ro/c?id=3)",
                "P [Facebook](https://t.magazin.ro/fb) | [Dezabonare](https://t.magazin.ro/dez)",
            ]
        );
        assert!(doc.remote_images && !doc.shortened);
        let page = page(html, "Reduceri", &[], true);
        audit(&page, true);
        assert!(page.contains("logo.png") && !page.contains("open.gif"), "pixelul nu ajunge în pagină");
    }

    #[test]
    fn outlook_reply() {
        let html = r##"<html xmlns:o="urn:schemas-microsoft-com:office:office"><head><meta name=Generator content="Microsoft Word 15"><style><!--
@font-face {font-family:Calibri;} p.MsoNormal, li.MsoNormal {margin:0cm; font-size:11.0pt;} --></style></head>
<body lang=RO link="#0563C1"><div class=WordSection1><p class=MsoNormal>Bun&#259; ziua,<o:p></o:p></p><p class=MsoNormal><o:p>&nbsp;</o:p></p>
<p class=MsoNormal>V&#259; trimit <b><i>oferta</i></b>.<o:p></o:p></p><p class=MsoNormal>Mul&#539;umesc<o:p></o:p></p>
<p class=MsoNormal><o:p>&nbsp;</o:p></p><p class=MsoNormal><img width=120 height=40 id="Picture_x0020_1" src="cid:image001.png@01DB" alt="logo"><o:p></o:p></p>
<div style='border:none;border-top:solid #E1E1E1 1.0pt'><p class=MsoNormal><b>From:</b> Ana Pop &lt;ana@x.ro&gt;<br><b>Subject:</b> Ofert&#259;<o:p></o:p></p></div></div></body></html>"##;
        assert_eq!(
            show(html),
            ["P Bună ziua,", "P Vă trimit */oferta/*.\nMulțumesc", "IMG cid:image001.png@01DB logo", "P *From:* Ana Pop <ana@x.ro>\n*Subject:* Ofertă"]
        );
    }

    #[test]
    fn gmail_and_yahoo_replies() {
        let html = r#"<div dir="ltr"><div>Salut,</div><div><br></div><div>Merge joi.</div><div>La 10?<br></div></div><br>
<div class="gmail_quote gmail_quote_container"><div dir="ltr" class="gmail_attr">Pe lun., 22 dec. 2025, Ana &lt;<a href="mailto:ana@x.ro">ana@x.ro</a>&gt; a scris:<br></div>
<blockquote class="gmail_quote" style="margin:0px 0px 0px 0.8ex"><div dir="ltr">C&acirc;nd ne vedem?<div><br></div><div>Ana</div></div></blockquote></div>"#;
        assert_eq!(
            show(html),
            ["P Salut,", "P Merge joi.\nLa 10?", "P Pe lun., 22 dec. 2025, Ana <[ana@x.ro](mailto:ana@x.ro)> a scris:", ">P Când ne vedem?", ">P Ana"]
        );
        let text = plain(html);
        assert_eq!(text, "Salut,\n\nMerge joi.\nLa 10?\n\nPe lun., 22 dec. 2025, Ana <ana@x.ro> a scris:\n\n> Când ne vedem?\n>\n> Ana");
        assert_eq!(crate::text::split_quote(&text).0, "Salut,\n\nMerge joi.\nLa 10?");
        assert_eq!(show("<div>Da</div><div id='x' class='ydp yahoo_quoted'><div>Ana wrote:</div><div>Vii?</div></div>"), ["P Da", ">P Ana wrote:\nVii?"]);
    }

    #[test]
    fn apple_mail_reply() {
        let html = r#"<html><head><meta http-equiv="Content-Type" content="text/html; charset=utf-8"></head><body style="overflow-wrap: break-word; -webkit-nbsp-mode: space; line-break: after-white-space;">Da, perfect.<div><br id="lineBreakAtBeginningOfMessage"><div>
<span style="caret-color: rgb(0, 0, 0);">—&nbsp;</span><br>Maria</div><div><br><blockquote type="cite"><div>On 22 Dec 2025, at 10:15, Ion &lt;ion@x.ro&gt; wrote:</div><br class="Apple-interchange-newline"><div><div>Vii?</div></div></blockquote></div><br></div></body></html>"#;
        assert_eq!(show(html), ["P Da, perfect.", "P —\nMaria", ">P On 22 Dec 2025, at 10:15, Ion <ion@x.ro> wrote:", ">P Vii?"]);
    }

    #[test]
    fn readable_plain_text() {
        assert_eq!(plain("<h1>Titlu</h1><ul><li>a<ol><li>b</li></ol></li><li>c</li></ul><hr><p>x<br>y</p>"), "Titlu\n\n• a\n  1. b\n• c\n\n---\n\nx\ny");
        assert_eq!(plain("<a href='https://www.x.ro/'>x.ro</a> <a href='https://x.ro/<b>'>a<b>ic</b>i</a> <a href='mailto:a@x.ro'>A@x.ro</a> <a href='mailto:a@x.ro'>Scrie</a>"),
            "x.ro aici (https://x.ro/%3Cb%3E) A@x.ro Scrie (a@x.ro)");
        assert_eq!(plain("a&nbsp;b<img src=https://x.ro/a.png alt=Harta><img src=https://x.ro/b.png>"), "a b\n\n[Harta]");
        assert_eq!(plain("<blockquote>a<br>b</blockquote>c"), "> a\n> b\n\nc");
        assert_eq!(plain(""), "");
    }

    #[test]
    fn limits() {
        let doc = parse(&"<p>cuvinte puse aici</p>".repeat(3_000));
        assert_eq!((doc.blocks.len(), doc.shortened), (MAX_BLOCKS, true));
        check(&doc);
        let doc = parse(&"cuvânt ".repeat(100_000));
        assert!(doc.shortened);
        check(&doc);
        assert!(plain(&"cuvânt ".repeat(100_000)).ends_with("[…]"));
        let doc = parse(&"<a href='https://x.ro/a'>x</a> ".repeat(1_500));
        let Block::Text(text) = &doc.blocks[0] else { panic!() };
        assert_eq!((text.spans.iter().filter(|s| s.style.link.is_some()).count(), doc.shortened), (MAX_LINKS, true));
        let doc = parse(&"<img src='https://x.ro/a'>".repeat(150));
        assert_eq!((doc.blocks.len(), doc.shortened), (MAX_IMAGES, true));
        // Aceeași adresă uriașă nu se copiază de mii de ori.
        let doc = parse(&format!("<a href='https://x.ro/{}'>{}</a>", "a".repeat(8_000), "<b>x</b><i>y</i> ".repeat(5_000)));
        let bytes: usize = doc.blocks.iter().map(|b| match b {
            Block::Text(t) => t.spans.iter().filter_map(|s| s.style.link.as_ref()).map(String::len).sum(),
            _ => 0,
        }).sum();
        assert!(bytes <= MAX_URL_TOTAL && doc.shortened);
        for (open, line, close) in [("<pre>", "a\n", "</pre>"), ("<p>", "a<br>", "</p>")] {
            let doc = parse(&format!("{open}{}{close}", line.repeat(100_000)));
            let lines = |b: &Block| match b { Block::Text(t) => t.spans.iter().map(|s| s.text.matches('\n').count()).sum(), _ => 0 };
            assert!(doc.shortened && doc.blocks.iter().map(lines).sum::<usize>() <= MAX_LINES);
        }
        assert!(!parse("<p>scurt</p>").shortened);
    }

    #[test]
    fn long_words_are_cut_and_not_links() {
        let long = "a".repeat(1_500);
        let doc = parse(&format!("<a href='https://x.ro'>{long}<b>{long}</b> rest</a> <a href='https://y.ro'>bun</a>"));
        check(&doc);
        let Block::Text(text) = &doc.blocks[0] else { panic!() };
        let links: Vec<_> = text.spans.iter().filter_map(|s| s.style.link.as_deref()).collect();
        assert_eq!(links, ["https://y.ro"]);
        assert_eq!(text.spans.iter().map(|s| s.text.chars().filter(|c| *c == 'a').count()).sum::<usize>(), 3_000);
        check(&parse(&format!("<pre>{}</pre>", "ab".repeat(20_000))));
        check(&parse(&format!("<a href='https://x.ro/{}'>x</a>", "a".repeat(10_000))));
        assert_eq!(show(&format!("<a href='https://x.ro/{}'>x</a>", "a".repeat(10_000))), ["P x"]);
    }

    #[test]
    fn page_has_policy_and_escaped_title() {
        let page = page("<p>x</p>", "A & </title><script>alert(1)</script> \u{202E}\"", &[], false);
        audit(&page, false);
        assert!(page.contains("img-src data:; font-src 'none'; form-action 'none'; base-uri 'none'\">"));
        assert!(page.contains("<meta name=\"referrer\" content=\"no-referrer\">"));
        assert!(page.contains("<title>A &amp; &lt;/title&gt;&lt;script&gt;alert(1)&lt;/script&gt; &quot;</title>"));
        assert!(page.find("charset").unwrap() < 900, "browserul caută setul de caractere în primii 1024 de octeți");
        assert!(super::page("", "", &[], true).contains("img-src data: https:;"));
    }

    #[test]
    fn page_images() {
        let images = [("<poza@x>".to_owned(), "image/PNG; name=a.png".to_owned(), vec![1, 2, 3]), ("rau".to_owned(), "image/svg+xml".to_owned(), vec![60]),
            ("alt".to_owned(), "text/html\" onload=\"x".to_owned(), vec![60])];
        let html = "<img src='cid:poza%40x' alt=a><img src=cid:rau><img src=cid:alt><img src=cid:lipsa><img src='http://x.ro/a.png?b=1&amp;c=2'><td background='http://x.ro/f'><p style=\"background:url(cid:poza@x)\">";
        let with = |remote| {
            let page = page(html, "x", &images, remote);
            audit(&page, remote);
            page.split_once("<body>").unwrap().1.strip_suffix("</body></html>\n").unwrap().to_owned()
        };
        assert_eq!(with(true), "<img src=\"data:image/png;base64,AQID\" alt=\"a\"><img><img><img><img src=\"https://x.ro/a.png?b=1&amp;c=2\"><td background=\"https://x.ro/f\"><p style=\"background:url(&quot;data:image/png;base64,AQID&quot;)\">");
        assert_eq!(with(false), "<img src=\"data:image/png;base64,AQID\" alt=\"a\"><img><img><img><img><td><p style=\"background:url(&quot;data:image/png;base64,AQID&quot;)\">");
        // O imagine mare repetată la nesfârșit nu umple memoria.
        let big = [("a".to_owned(), "image/png".to_owned(), vec![0; 3 << 20])];
        let page = page(&"<img src=cid:a>".repeat(5_000), "x", &big, false);
        assert!(page.len() < MAX_EMBEDDED + (1 << 20) && page.contains("base64,AAAA"));
    }

    #[test]
    fn page_keeps_the_look() {
        assert_eq!(
            body("<body bgcolor=#eee style='margin:0' onload=x()><table width=600 class=\"a b\"><tr><td align=center colspan=2>Bună<br/></td></tr></table><style>.a{color:red}</style>", false),
            "<body bgcolor=\"#eee\" style=\"margin:0\"><table width=\"600\" class=\"a b\"><tr><td align=\"center\" colspan=\"2\">Bună<br></td></tr></table><style>.a{color:red}</style>"
        );
        assert_eq!(body("<a href='https://x.ro' target=_blank rel=opener ping='https://y.ro'>x</a>", false), "<body><a href=\"https://x.ro\" rel=\"noopener noreferrer\">x</a>");
        assert_eq!(body("<form action='https://x.ro'><input name=a value=b><button>Trimite</button><select><option>a</select></form>&lt;b&gt;", false), "<body>Trimite&lt;b&gt;");
        assert_eq!(body("<style>@media screen{a>b{color:red}}\\<!-- p{width:1px\\9} --></style>", false), "<body><style>@media screen{a>b{color:red}}  p{width:1px9}  </style>");
    }

    /// Folosite și de faithful.rs.
    pub(crate) fn attacks() -> Vec<&'static str> {
        vec![
            "<script>alert(1)</script>", "<SCRIPT SRC=//x.ro/a.js></SCRIPT>", "<scr<script>ipt>alert(1)</scr</script>ipt>", "<script/xss src=x>", "<<script>alert(1);//<</script>",
            "<img src=x onerror=alert(1)>", "<img/src=x/onerror=alert(1)>", "<img src='x'onerror='alert(1)'>", "<img \"\"\"><script>alert(1)</script>\">", "<img src=`x` onerror=alert(1)>",
            "<img src=x:x \x0Conerror\x0C=alert(1)>", "<img src=\"javascript:alert(1)\">", "<img src=\"data:image/svg+xml;base64,PHN2Zz4=\">", "<img src=\"data:text/html;base64,AA==\">",
            "<img src='data:image/png;base64,AA\" onerror=\"alert(1)'>", "<image src=x onerror=alert(1)>", "<body onload=alert(1)>", "<body background='javascript:alert(1)'>",
            "<svg onload=alert(1)>", "<svg><script>alert(1)</script></svg>", "<svg><a xlink:href='javascript:alert(1)'><text>x</text></a></svg>", "<svg><style><img src=x onerror=alert(1)></style></svg>",
            "<svg><animate onbegin=alert(1) attributeName=x dur=1s>", "<svg></p><style><a id=\"</style><img src=1 onerror=alert(1)>\">",
            "<math><mtext><table><mglyph><style><!--</style><img title=\"--&gt;&lt;img src=1 onerror=alert(1)&gt;\">", "<math href='javascript:alert(1)'>x</math>",
            "<a href='javascript:alert(1)'>x</a>", "<a href=' &#x6A;avascript&colon;alert(1)'>x</a>", "<a href='java&#10;script:alert(1)'>x</a>", "<a href='java&Tab;script&colon;alert(1)'>x</a>",
            "<a href='\x01javascript:alert(1)'>x</a>", "<a href='JaVaScRiPt:alert(1)'>x</a>", "<a href='vbscript:x'>x</a>", "<a href='data:text/html,<script>alert(1)</script>'>x</a>", "<a href='file:///etc/passwd'>x</a>",
            "<a href='https://x.ro/\" onclick=\"alert(1)'>x</a>", "<a href=\"https://x.ro\" href=\"javascript:alert(1)\">x</a>", "<a href='//x.ro' style='x:expression(alert(1))'>x</a>",
            "<iframe src='javascript:alert(1)'></iframe>", "<iframe srcdoc='<script>alert(1)</script>'>", "<object data='x.swf'></object>", "<embed src='javascript:alert(1)'>", "<applet code=x></applet>",
            "<form action='javascript:alert(1)'><input type=submit></form>", "<button formaction='javascript:alert(1)'>x</button>", "<isindex type=image src=1 onerror=alert(1)>", "<input autofocus onfocus=alert(1)>",
            "<textarea><img title='</textarea><img src=x onerror=alert(1)>'></textarea>", "<title><img title='</title><script>alert(1)</script>'>", "<noscript><p title='</noscript><img src=x onerror=alert(1)>'>",
            "<xmp><p title='</xmp><script>alert(1)</script>'>", "<noembed><img title='</noembed><script>x</script>'>", "<plaintext><script>alert(1)</script>", "<template><script>alert(1)</script></template>",
            "<meta http-equiv=refresh content='0;url=javascript:alert(1)'>", "<meta http-equiv='Content-Security-Policy' content='script-src *'>", "<base href='https://x.ro/'>", "<link rel=stylesheet href='https://x.ro/a.css'>",
            "<style>@import 'https://x.ro/a.css';</style>", "<style>@im\\port url(javascript:alert(1));</style>", "<style>@\\69mport 'x'</style>", "<style>a{background:url(\"javascript:alert(1)\")}</style>",
            "<style>a{width:exp/**/ression(alert(1))}</style>", "<style>a{-moz-binding:url(//x.ro/a.xml#x)}</style>", "<style>a{behavior:url(a.htc)}</style>", "<style>a{b:'</sty\0le><script>alert(1)</script>'}</style>",
            "<style></style<script>alert(1)</script>", "<style><!--</style><script>alert(1)</script>-->", "<style>a{x:url(http://x.ro/a\\\");y:z}</style>", "<style>a{x:u\x01rl(http://x.ro/a)}</style>",
            "<div style=\"background:url('java\nscript:alert(1)')\">x</div>", "<div style='width:e\\xpression(alert(1))'>x</div>", "<div style=\"x:url(https://x.ro/a&quot;);}</style><script>\">x</div>",
            "<!--><script>alert(1)</script>-->", "<!--[if gte IE 4]><script>alert(1)</script><![endif]-->", "<![CDATA[<script>alert(1)</script>]]>", "<?xml-stylesheet href='javascript:alert(1)'?>", "<!ENTITY x '<script>'>",
            "&lt;script&gt;alert(1)&lt;/script&gt;", "&#60;script&#62;alert(1)&#60;/script&#62;", "<p title='\"><script>alert(1)</script>'>x</p>", "<p title=\"&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\">x</p>",
            "<p/onclick=alert(1)>x</p>", "<p =onclick=alert(1)>x</p>", "<p id=x tabindex=1 onfocus=alert(1)>", "<video><source onerror=alert(1)></video>", "<audio src=x onerror=alert(1)>", "<details open ontoggle=alert(1)>x</details>",
            "<marquee onstart=alert(1)>x</marquee>", "<x-tag onclick=alert(1)>x</x-tag>", "<table background='javascript:alert(1)'><td>", "<b><a style='</a' href='https://x.ro'><script >x</script\n>",
            "</body></html><script>alert(1)</script>", "</title></head><script>alert(1)</script>", "<img src=\"https://x.ro/a\" srcset=\"javascript:alert(1)\" onload=alert(1)>", "<area href='javascript:alert(1)'>",
            "<bdo dir=rtl>abc</bdo>", "<frameset onload=alert(1)><frame src='javascript:alert(1)'>", "<ruby><rt onclick=x>a", "<a href=https://x.ro/><img src=x onerror=alert(1)", "<img src=x onerror=\"alert(1)",
        ]
    }

    #[test]
    fn known_attacks_do_not_survive() {
        for attack in attacks() {
            for around in ["{}", "<p>a{}b</p>", "<table><tr><td title=\"{}", "<style>{}", "<!-- {} -->{}", "<head>{}"] {
                let html = around.replace("{}", attack);
                for remote in [false, true] {
                    audit(&page(&html, attack, &[], remote), remote);
                }
                check(&parse(&html));
            }
        }
        // Verificarea însăși trebuie să vadă un atac.
        for bad in ["<script>", "<p onclick=\"x\">", "<a href=\"javascript:x\">", "<img src=\"http://x.ro\">", "<style>@import 'x'</style>"] {
            let page = page("LOC", "x", &[], true).replace("LOC", bad);
            assert!(std::panic::catch_unwind(|| audit(&page, true)).is_err(), "{bad}");
        }
    }

    #[test]
    fn random_damage_never_breaks_it() {
        let seeds = [
            "<table><tr><td style='font-size:0'><a href=\"https://x.ro/?a=1&amp;b\">Vezi <b>aici</b></a></td><th>ț</th></tr></table><img src='cid:a' alt=\"x\"><!-- c --><style>a{b:url(http://x)}</style>",
            "<ol start=3 type=i><li>a<ul><li>b</ul></ol><blockquote class=gmail_quote><pre>\n a\tb\n</pre></blockquote><p style=\"display:none\">x</p>&#8238;&nbsp;&#x80;<br><hr>",
            "<head><title>t</title></head><body background=//x><![CDATA[ x ]]><svg><p></svg><o:p>&nbsp;</o:p><h2>ă<i>î<b></i></b></h2></script><a href='mailto:a@x.ro'>\u{202E}y",
        ];
        const BITS: [&str; 34] = [
            "<", ">", "\"", "'", "&", "/", "=", "<!--", "-->", "]]>", "</", "<td>", "</table>", "<table>", "<li>", "</ul>", "<b>", "</b>", "<p>", "</p>", "<style>", "</style>", "<a href=", "&#",
            "url(", ")", "\\", "\0", "ș", "\u{200B}", " ", "\n", "<script>", ";",
        ];
        let mut lfsr = 0xACE1_u32;
        let mut random = |n: usize| {
            for _ in 0..8 {
                lfsr = (lfsr >> 1) ^ ((lfsr & 1).wrapping_neg() & 0xA300_0000);
            }
            lfsr as usize % n
        };
        for round in 0..6_000 {
            let mut text: Vec<char> = seeds[round % seeds.len()].chars().collect();
            for _ in 0..1 + random(12) {
                let at = random(text.len());
                match random(4) {
                    0 => drop(text.remove(at)),
                    1 => drop(text.splice(at..at, BITS[random(BITS.len())].chars()).count()),
                    2 => {
                        let end = (at + random(30)).min(text.len());
                        let part: Vec<char> = text[at..end].to_vec();
                        let to = random(text.len());
                        text.splice(to..to, part);
                    }
                    _ => text.truncate(at.max(1)),
                }
                if text.is_empty() {
                    text.push('<');
                }
            }
            let html: String = text.into_iter().collect();
            let result = std::panic::catch_unwind(|| {
                check(&parse(&html));
                plain(&html);
                audit(&page(&html, &html, &[], round % 2 == 0), round % 2 == 0);
            });
            assert!(result.is_ok(), "{html:?}");
        }
    }

    /// Folosite și de faithful.rs.
    pub(crate) fn hostile() -> Vec<(&'static str, String)> {
        const MB: usize = 1 << 20;
        let fill = |one: &str, bytes: usize| one.repeat(bytes / one.len());
        let deep = |one: &str| one.repeat(250);
        vec![
            ("<", fill("<", 2 * MB)),
            ("</", fill("</", 2 * MB)),
            ("<!", fill("<!", 2 * MB)),
            ("&", fill("&", 2 * MB)),
            ("&amp", fill("&amp", 2 * MB)),
            ("div", "<div>".repeat(100_000) + "x" + &"</div>".repeat(100_000)),
            ("blockquote", "<blockquote>".repeat(100_000) + "x"),
            ("ul", "<ul><li>".repeat(100_000) + "x"),
            ("table", "<table><tr><td>".repeat(60_000) + "x"),
            ("atribut", format!("<p title=\"{}\">x</p>", "a".repeat(MB))),
            ("style", format!("<p style=\"{}\">x</p>", fill("a:url(;", MB))),
            ("href", format!("<a href=\"{}\">x</a>", fill("&#x61;", MB))),
            ("multe atribute", format!("<p {}>x</p>", fill("a ", MB))),
            ("ghilimele", fill("<a b=\"", 2 * MB)),
            ("ghilimele amestecate", fill("<a b='\"><i c=\"'>", MB)),
            ("comentarii", fill("<!--", 2 * MB)),
            ("comentarii --", format!("<!--{}", fill("- --", MB))),
            ("cdata", fill("<![CDATA[", 2 * MB)),
            ("script", fill("<title>", 2 * MB)),
            ("script2", fill("<svg></sv", 2 * MB)),
            ("css url", format!("<style>{}</style>", fill("url(", MB))),
            ("css url '", format!("<style>{}</style>", fill("url('", MB))),
            ("css /*", format!("<style>{}</style>", fill("/*", MB))),
            ("css spații", format!("<style>{}</style>", fill("url( ", MB))),
            ("</b> adânc", "<b><td>".to_owned() + &deep("<div>") + &fill("</b><i></i>", MB)),
            ("li adânc", "<ul>".to_owned() + &deep("<span>") + &fill("<li>", MB)),
            ("b mort", fill("<b><i></b></i>", MB)),
            ("b mort adânc", deep("<b>") + &fill("<b><i></b>", MB)),
            ("p", fill("<p>", MB)),
            ("p scris", fill("<p>a", MB)),
            ("td", format!("<table><tr>{}", fill("<td>a", MB))),
            ("br", fill("<br>", MB)),
            ("spații", fill(" \n", 2 * MB)),
            ("nbsp", fill("&nbsp;", 2 * MB)),
            ("cuvânt", fill("a", 2 * MB)),
            ("linkuri", fill("<a href=//x.ro>a</a>", MB)),
            ("imagini", fill("<img src=//x.ro/a>", MB)),
            ("nume", format!("<{}>", fill("a", MB))),
            ("nume multe", format!("<{0}>{1}", "a".repeat(1_000), fill(&format!("</{}b>", "a".repeat(999)), MB))),
        ]
    }

    #[test]
    fn hostile_input_stays_fast() {
        let cases = hostile();
        for (name, html) in &cases {
            let started = Instant::now();
            let doc = parse(html);
            let parsed = started.elapsed();
            check(&doc);
            let started = Instant::now();
            let page = page(html, "x", &[], true);
            let paged = started.elapsed();
            assert!(page.len() < 8 * html.len() + 2_000);
            println!("{name}: {parsed:?} {paged:?}");
            // Fără optimizări, sub 2 s; restul e rezervă pentru un calculator ocupat.
            assert!(parsed.max(paged) < Duration::from_secs(6), "{name}: {parsed:?} {paged:?}");
        }
    }
}
