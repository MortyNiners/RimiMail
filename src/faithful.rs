//! Mesajul HTML așa cum a fost gândit, pentru WebKit: rămân așezarea și stilurile, dispare
//! orice poate rula, naviga sau trimite ceva.
//!
//! Nicio adresă din internet nu ajunge în pagină: fiecare resursă devine `rm-mail:<mesaj>/<număr>`,
//! iar lista adevărată o ține aplicația. Pagina nu poate cere decât ce e în listă.
//! Totul e liniar în lungimea mesajului; codul nu depinde de interfață.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use std::net::IpAddr;

use encodify::base64;

use crate::rich::{ATTRS, Event, Reader, TAGS, Tag, cid, decode, declarations, escape, is_pixel, length, plain_css, space, strip, target, tidy, web};
use crate::text::turns_text;

/// Schema resurselor, servită de web_view.rs.
pub const SCHEME: &str = "rm-mail";

/// Cum se așază mesajul în cititor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Scrisoare obișnuită: culorile și fontul cititorului.
    Letter,
    /// Are culorile lui, gândite pe alb.
    Light,
    /// Știe singur să fie întunecat.
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Font,
    Style,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// Mereu https.
    pub url: String,
    pub kind: Kind,
}

#[derive(Debug, Clone)]
pub struct Page {
    pub html: String,
    pub look: Look,
    /// Sub mesaj e alb, ca în browser; altfel se vede fundalul cititorului.
    pub white: bool,
    /// Ce ar aduce din internet, în ordinea numerelor din pagină.
    pub resources: Vec<Resource>,
}

impl Page {
    /// Imaginea atașată cu acest număr se vede undeva: în text, într-un fundal sau într-un stil.
    pub fn shows(&self, id: u64, at: usize) -> bool {
        let address = format!("{SCHEME}:{id}/c{at}");
        self.html.match_indices(&address).any(|(from, _)| !self.html[from + address.len()..].starts_with(|c: char| c.is_ascii_digit()))
    }
}

/// Cât poate cere un singur mesaj.
const MAX_RESOURCES: usize = 600;
/// Imaginile scrise direct în mesaj (`data:`), cu tot cu repetări.
const MAX_EMBEDDED: usize = 40 << 20;
/// `title` ajunge în sfatul de sub mouse, pe care îl așază aplicația, nu WebKit: unul de 1 MB o blochează.
const MAX_HINT: usize = 300;
/// O adresă mai lungă ar face un sfat cât ecranul.
const MAX_LINK: usize = 120;
/// Un ecran obișnuit: `vh` nu are sens într-un mesaj înalt cât conținutul lui.
const SCREEN: f32 = 800.0;
/// Pixel transparent, care ține locul imaginilor de urmărire.
const NOTHING: &str = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

/// Pe lângă cele din rich.rs.
const MORE_TAGS: [&str; 19] = [
    "area", "bdi", "bdo", "button", "details", "fieldset", "form", "hgroup", "input", "label", "legend", "map",
    "meter", "nobr", "picture", "progress", "search", "source", "summary",
];
const MORE_ATTRS: [&str; 22] = [
    "abbr", "alink", "char", "charoff", "checked", "coords", "datetime", "disabled", "for", "frame", "headers",
    "hidden", "leftmargin", "link", "marginheight", "marginwidth", "open", "rules", "shape", "summary", "topmargin", "vlink",
];

// ───────────────────────────────── Adrese ─────────────────────────────────

/// O adresă IP din internet? Rețeaua de acasă, calculatorul propriu și cele rezervate nu sunt.
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(matches!(a, 0 | 10 | 127 | 224..)
                || (a == 100 && (64..128).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..32).contains(&b))
                || (a == 192 && b == 168)
                || (a == 192 && b == 0 && (c == 0 || c == 2))
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(ip) => {
            let part = ip.segments();
            // Adrese IPv4 ascunse: ::ffff:a.b.c.d, 64:ff9b::a.b.c.d și 2002:a.b.c.d::
            let v4 = |high: u16, low: u16| {
                let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
                public(IpAddr::from([a, b, c, d]))
            };
            match part {
                [0, 0, 0, 0, 0, 0xFFFF, high, low] | [0x64, 0xFF9B, 0, 0, 0, 0, high, low] => v4(high, low),
                [0x2002, high, low, ..] => v4(high, low),
                // Doar 2000::/3 e dat în folosință.
                _ => part[0] & 0xE000 == 0x2000 && !(part[0] == 0x2001 && part[1] == 0xDB8),
            }
        }
    }
}

/// Numele nu e al unui calculator din rețeaua locală. Adresa lui se verifică separat, la conectare.
pub fn public_name(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return public(ip);
    }
    let last = host.rsplit('.').next().unwrap_or_default();
    host.contains('.') && !matches!(last, "local" | "localhost" | "internal" | "lan" | "home" | "arpa" | "intranet" | "corp")
}

/// Partea de server dintr-o adresă https, fără utilizator și port.
pub fn host(url: &str) -> Option<&str> {
    let rest = strip(url, "https://")?;
    let all = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if all.contains('@') {
        return None;
    }
    let end = if all.starts_with('[') { all.find(']')? + 1 } else { all.find(':').unwrap_or(all.len()) };
    Some(&all[..end]).filter(|h| !h.is_empty())
}

/// Adresa pentru sfatul de sub mouse. Serverul adevărat e la sfârșitul numelui, deci numele lungi se
/// scurtează la început: `https://banca.ro.….altceva.ro/` nu are voie să pară al băncii.
pub fn hint(link: &str) -> String {
    let cut = |text: &str, most: usize| match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    };
    let Some((scheme, rest)) = link.split_once("://") else { return cut(link, MAX_LINK) };
    let (server, path) = rest.split_at(rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len()));
    // Ce e înaintea lui `@` e un nume de utilizator, nu locul unde duce.
    let server = server.rsplit('@').next().unwrap_or_default();
    let extra = server.chars().count().saturating_sub(MAX_LINK / 2);
    let start = server.char_indices().nth(extra).map_or(0, |(i, _)| i);
    let dots = if extra > 0 { "…" } else { "" };
    format!("{scheme}://{dots}{}{}", &server[start..], cut(path, MAX_LINK / 2))
}

/// Un desen SVG își are propriile reguli de noapte; pe cardul alb nu se aplică nici ele.
pub fn daylight(svg: &str) -> Cow<'_, str> {
    const NAME: &str = "prefers-color-scheme";
    let lower = svg.to_ascii_lowercase();
    let mut out = String::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find(NAME).map(|i| from + i) {
        out.push_str(&svg[from..at]);
        let rest = &lower[at + NAME.len()..];
        let word = rest.trim_start_matches(|c: char| c == ':' || c.is_ascii_whitespace());
        let end = word.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(word.len());
        out.push_str(if &word[..end] == "dark" { "max-width:0px" } else { "min-width:0px" });
        from = svg.len() - word.len() + end;
    }
    if from == 0 {
        return Cow::Borrowed(svg);
    }
    out.push_str(&svg[from..]);
    Cow::Owned(out)
}

/// Adresa unei resurse, urcată la https. None: nu se cere niciodată.
pub fn remote(url: &str) -> Option<String> {
    let url = web(&tidy(url))?;
    let url = match url.strip_prefix("http://") {
        Some(rest) => format!("https://{}", rest.replacen(":80/", "/", usize::from(!rest[..rest.find(":80/").unwrap_or(0)].contains('/')))),
        None => url,
    };
    let url = url.split('#').next().unwrap_or_default().to_owned();
    host(&url).is_some_and(public_name).then_some(url)
}

// ───────────────────────────────── Culori ─────────────────────────────────

type Color = [u8; 3];

const NAMES: [(&str, Color); 32] = [
    ("black", [0, 0, 0]), ("windowtext", [0, 0, 0]), ("white", [255, 255, 255]), ("window", [255, 255, 255]),
    ("gray", [128, 128, 128]), ("grey", [128, 128, 128]), ("silver", [192, 192, 192]), ("dimgray", [105, 105, 105]),
    ("darkgray", [169, 169, 169]), ("lightgray", [211, 211, 211]), ("lightgrey", [211, 211, 211]), ("whitesmoke", [245, 245, 245]),
    ("red", [255, 0, 0]), ("darkred", [139, 0, 0]), ("maroon", [128, 0, 0]), ("crimson", [220, 20, 60]),
    ("blue", [0, 0, 255]), ("navy", [0, 0, 128]), ("darkblue", [0, 0, 139]), ("mediumblue", [0, 0, 205]),
    ("royalblue", [65, 105, 225]), ("steelblue", [70, 130, 180]), ("green", [0, 128, 0]), ("darkgreen", [0, 100, 0]),
    ("lime", [0, 255, 0]), ("teal", [0, 128, 128]), ("purple", [128, 0, 128]), ("yellow", [255, 255, 0]),
    ("orange", [255, 165, 0]), ("brown", [165, 42, 42]), ("fuchsia", [255, 0, 255]), ("aqua", [0, 255, 255]),
];

/// Doar culorile pline; restul rămân cum sunt.
fn color(text: &str) -> Option<Color> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix('#') {
        let digit = |i: usize| hex.as_bytes().get(i).and_then(|b| char::from(*b).to_digit(16)).map(|d| d as u8);
        let all = (0..hex.len()).map(digit).collect::<Option<Vec<u8>>>()?;
        return match all.len() {
            3 => Some([all[0] * 17, all[1] * 17, all[2] * 17]),
            6 => Some([all[0] * 16 + all[1], all[2] * 16 + all[3], all[4] * 16 + all[5]]),
            _ => None,
        };
    }
    let lower = text.to_ascii_lowercase();
    if let Some(inside) = lower.strip_prefix("rgb").and_then(|t| t.trim_start_matches('a').strip_prefix('(')?.strip_suffix(')')) {
        let parts: Vec<f32> = inside.split([',', ' ', '/']).filter(|p| !p.is_empty()).map(|p| p.parse().ok()).collect::<Option<_>>()?;
        let solid = parts.len() == 3 || (parts.len() == 4 && parts[3] >= 1.0);
        return solid.then(|| [parts[0] as u8, parts[1] as u8, parts[2] as u8]);
    }
    NAMES.iter().find(|(name, _)| *name == lower).map(|(_, c)| *c)
}

fn luminance(c: Color) -> f32 {
    let [r, g, b] = c.map(|v| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Cerneala cititorului întunecat, din style.css, și cel mai deschis fundal pe care poate sta scrisul:
/// cititorul e negru, dar ce se citește pe griul acesta se citește și pe negru.
const NIGHT: Color = [0x1F, 0x1F, 0x1F];
const NIGHT_INK: Color = [0xF3, 0xF3, 0xF5];

fn mix(a: Color, b: Color, t: f32) -> Color {
    std::array::from_fn(|i| (f32::from(a[i]) * (1.0 - t) + f32::from(b[i]) * t).round() as u8)
}

fn near_white(c: Color) -> bool {
    c.iter().all(|v| *v >= 0xFA) && c.iter().max().unwrap_or(&0) - c.iter().min().unwrap_or(&0) < 16
}

/// Aceeași nuanță, destul de deschisă ca să se citească pe întuneric.
fn ink_at_night(c: Color) -> Color {
    let gray = c.iter().max().unwrap_or(&0) - c.iter().min().unwrap_or(&0) < 24;
    if gray && luminance(c) < 0.08 {
        return NIGHT_INK;
    }
    (0..=20).map(|i| mix(c, NIGHT_INK, i as f32 / 20.0)).find(|c| contrast(*c, NIGHT) >= 4.6).unwrap_or(NIGHT_INK)
}

/// Un fundal pe care cerneala deschisă se citește. None: alb, deci fundalul cititorului.
fn paper_at_night(c: Color) -> Option<Color> {
    if near_white(c) {
        return None;
    }
    (0..=20).map(|i| mix(c, NIGHT, i as f32 / 20.0)).find(|c| contrast(*c, NIGHT_INK) >= 5.0)
}

/// Liniile gri devin discrete, cele colorate rămân.
fn line_at_night(c: Color) -> Color {
    let gray = c.iter().max().unwrap_or(&0) - c.iter().min().unwrap_or(&0) < 24;
    if gray { [0x5A, 0x5A, 0x60] } else { mix(c, NIGHT_INK, if luminance(c) < 0.1 { 0.4 } else { 0.0 }) }
}

fn both(day: Color, night: Option<Color>) -> String {
    let hex = |[r, g, b]: Color| format!("#{r:02x}{g:02x}{b:02x}");
    match night {
        Some(night) if night == day => hex(day),
        Some(night) => format!("light-dark({},{})", hex(day), hex(night)),
        None => "transparent".into(),
    }
}

// ───────────────────────────────── Imagini și fonturi ─────────────────────────────────

struct Links {
    /// `rm-mail:<mesaj>/`
    prefix: String,
    images: HashMap<String, usize>,
    known: HashMap<String, usize>,
    found: Vec<Resource>,
    embedded: usize,
}

impl Links {
    fn of(&mut self, url: &str, kind: Kind) -> Option<String> {
        if let Some(data) = strip(url.trim_start(), "data:") {
            return self.data(data, kind);
        }
        if strip(url.trim_start(), "cid:").is_some() {
            let at = self.images.get(&cid(&tidy(url))?.to_ascii_lowercase()).filter(|_| kind == Kind::Image)?;
            return Some(format!("{}c{at}", self.prefix));
        }
        let url = remote(url)?;
        let at = match self.known.get(&url) {
            Some(at) if self.found[*at].kind == kind => *at,
            _ if self.found.len() >= MAX_RESOURCES => return None,
            _ => {
                self.known.insert(url.clone(), self.found.len());
                self.found.push(Resource { url, kind });
                self.found.len() - 1
            }
        };
        Some(format!("{}{at}", self.prefix))
    }

    fn data(&mut self, data: &str, kind: Kind) -> Option<String> {
        let (about, content) = data.split_once(',')?;
        let about = about.to_ascii_lowercase();
        let mut parts = about.split(';').map(str::trim);
        let mime = parts.next()?;
        let good = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '+' | '-' | '.');
        let allowed = match kind {
            Kind::Image => mime.starts_with("image/"),
            Kind::Font => ["font/", "application/font", "application/x-font", "application/vnd.ms-fontobject"].iter().any(|m| mime.starts_with(m)),
            Kind::Style => false,
        };
        if !allowed || !mime.chars().all(good) {
            return None;
        }
        self.embedded += content.len();
        if self.embedded > MAX_EMBEDDED {
            return None;
        }
        if parts.any(|p| p == "base64") {
            let content: String = content.chars().filter(|c| !c.is_whitespace()).collect();
            let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_' | '%');
            return content.chars().all(valid).then(|| format!("data:{mime};base64,{content}"));
        }
        // SVG scris de-a dreptul în adresă: tot ce nu e literă sau cifră se codează.
        let mut out = format!("data:{mime},");
        for b in content.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'%') { out.push(b.into()) } else { let _ = write!(out, "%{b:02X}"); }
        }
        Some(out)
    }

    /// `a.png 1x, b.png 2x`
    fn set(&mut self, list: &str) -> String {
        let mut out = String::new();
        let mut rest = list;
        for _ in 0..50 {
            rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
            if rest.is_empty() {
                break;
            }
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let url = rest[..end].trim_end_matches(',');
            let ended = url.len() < end;
            rest = &rest[end..];
            let mut size = "";
            if !ended {
                let end = rest.find(',').unwrap_or(rest.len());
                size = rest[..end].trim();
                rest = &rest[end..];
            }
            let plain = size.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ' '));
            if let Some(url) = self.of(url, Kind::Image).filter(|_| plain) {
                let _ = write!(out, "{}{url} {size}", if out.is_empty() { "" } else { ", " });
            }
        }
        out
    }
}

// ───────────────────────────────── CSS ─────────────────────────────────

/// Un fragment de CSS, cu `\` și comentariile deja rezolvate.
#[derive(Debug, Clone, PartialEq)]
enum Token<'a> {
    Space,
    Ident(String),
    /// Numele, fără `(`.
    Function(String),
    At(String),
    Hash(String),
    Text(String),
    Url(String),
    /// Numărul cum a fost scris și unitatea (`px`, `%` sau nimic).
    Number(&'a str, String),
    Sign(char),
}

struct Tokens<'a> {
    css: &'a str,
    at: usize,
}

fn name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn name_part(c: char) -> bool {
    name_start(c) || c.is_ascii_digit() || c == '-'
}

impl<'a> Tokens<'a> {
    fn peek(&self, skip: usize) -> Option<char> {
        self.css[self.at..].chars().nth(skip)
    }

    fn escaped(&self, skip: usize) -> bool {
        self.peek(skip) == Some('\\') && !matches!(self.peek(skip + 1), None | Some('\n'))
    }

    /// Caracterul scris cu `\`, după semn.
    fn unescape(&mut self) -> Option<char> {
        let rest = &self.css[self.at..];
        let digits = rest.bytes().take(6).take_while(u8::is_ascii_hexdigit).count();
        if digits == 0 {
            let c = rest.chars().next()?;
            self.at += c.len_utf8();
            return Some(c);
        }
        let code = u32::from_str_radix(&rest[..digits], 16).unwrap_or(0);
        self.at += digits;
        if self.css[self.at..].starts_with("\r\n") {
            self.at += 2;
        } else if self.css.as_bytes().get(self.at).is_some_and(|b| space(*b)) {
            self.at += 1;
        }
        Some(char::from_u32(code).filter(|c| *c != '\0').unwrap_or('\u{FFFD}'))
    }

    fn name(&mut self) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek(0) {
            if name_part(c) {
                out.push(c);
                self.at += c.len_utf8();
            } else if self.escaped(0) {
                self.at += 1;
                out.extend(self.unescape());
            } else {
                break;
            }
        }
        out
    }

    fn starts_name(&self) -> bool {
        match self.peek(0) {
            Some('-') => self.peek(1).is_some_and(|c| name_start(c) || c == '-') || self.escaped(1),
            Some(c) if name_start(c) => true,
            _ => self.escaped(0),
        }
    }

    fn text(&mut self, quote: char) -> Option<String> {
        let mut out = String::new();
        loop {
            let c = self.peek(0)?;
            self.at += c.len_utf8();
            match c {
                c if c == quote => return Some(out),
                // Ghilimele neînchise: browserul renunță la declarație.
                '\n' => return None,
                '\\' if self.peek(0) == Some('\n') => self.at += 1,
                '\\' => out.extend(self.unescape()),
                c => out.push(c),
            }
        }
    }

    fn space(&mut self) -> bool {
        let start = self.at;
        loop {
            let rest = &self.css[self.at..];
            let white = rest.len() - rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0C']).len();
            self.at += white;
            let rest = &rest[white..];
            if let Some(inside) = rest.strip_prefix("/*") {
                self.at += inside.find("*/").map_or(rest.len(), |i| i + 4);
            } else if white == 0 {
                return self.at > start;
            }
        }
    }

    fn url(&mut self) -> String {
        self.space();
        let mut out = String::new();
        if let Some(quote @ ('"' | '\'')) = self.peek(0) {
            self.at += 1;
            out = self.text(quote).unwrap_or_default();
            // Ce ar mai fi până la paranteză nu contează.
            let rest = &self.css[self.at..];
            self.at += rest.find(')').map_or(rest.len(), |i| i + 1);
            return out;
        }
        while let Some(c) = self.peek(0) {
            self.at += c.len_utf8();
            match c {
                ')' => break,
                '\\' => out.extend(self.unescape()),
                c => out.push(c),
            }
        }
        out.trim_end().to_owned()
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        if self.space() {
            return Some(Token::Space);
        }
        let rest = &self.css[self.at..];
        for mark in ["<!--", "-->"] {
            if rest.starts_with(mark) {
                self.at += mark.len();
                return Some(Token::Space);
            }
        }
        let c = rest.chars().next()?;
        let bytes = rest.as_bytes();
        let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
        let signed = usize::from(matches!(c, '+' | '-'));
        if digit(signed) || (bytes.get(signed) == Some(&b'.') && digit(signed + 1)) {
            let mut end = signed;
            while digit(end) || (bytes.get(end) == Some(&b'.') && digit(end + 1)) {
                end += 1;
            }
            if matches!(bytes.get(end), Some(b'e' | b'E')) {
                let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
                if digit(end + 1 + sign) {
                    end += 1 + sign;
                    while digit(end) {
                        end += 1;
                    }
                }
            }
            self.at += end;
            let unit = if self.peek(0) == Some('%') {
                self.at += 1;
                "%".into()
            } else if self.starts_name() {
                self.name()
            } else {
                String::new()
            };
            return Some(Token::Number(&rest[..end], unit));
        }
        if self.starts_name() {
            let name = self.name();
            if self.peek(0) != Some('(') {
                return Some(Token::Ident(name));
            }
            self.at += 1;
            return Some(if name.eq_ignore_ascii_case("url") { Token::Url(self.url()) } else { Token::Function(name) });
        }
        self.at += c.len_utf8();
        Some(match c {
            '"' | '\'' => match self.text(c) {
                Some(text) => Token::Text(text),
                None => Token::Sign(';'),
            },
            '@' if self.starts_name() => Token::At(self.name()),
            '#' if self.peek(0).is_some_and(name_part) || self.escaped(0) => Token::Hash(self.name()),
            c => Token::Sign(c),
        })
    }
}

fn write_name(out: &mut String, name: &str, hash: bool) {
    for (i, c) in name.chars().enumerate() {
        let first = !hash && (i == 0 || (i == 1 && name.starts_with('-')));
        if name_part(c) && !turns_text(c) && !(first && c.is_ascii_digit()) && !(c == '-' && name.len() == 1) {
            out.push(c);
        } else if c.is_ascii_punctuation() && !matches!(c, '<' | '>') {
            out.extend(['\\', c]);
        } else {
            // Cu șase cifre nu mai e nevoie de un spațiu la sfârșit, care s-ar confunda cu unul adevărat.
            let _ = write!(out, "\\{:06x}", u32::from(c));
        }
    }
}

fn write_text(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars().filter(|c| !turns_text(*c)) {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() || matches!(c, '<' | '>') => {
                let _ = write!(out, "\\{:06x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Cum se rescrie CSS-ul.
#[derive(Clone, Copy)]
struct Manner {
    letter: bool,
    /// Mesaj doar pentru alb: regulile lui „de noapte” nu se aplică nici când aplicația e întunecată.
    day: bool,
    /// Procentele de înălțime s-ar raporta la fereastră, deci mesajul ar crește la nesfârșit.
    quirks: bool,
    imports: bool,
}

const MONO: [&str; 6] = ["mono", "courier", "consol", "menlo", "monaco", "typewriter"];

fn css(source: &str, links: &mut Links, manner: Manner, attribute: bool) -> String {
    // Întâi se scot caracterele care pot despărți un cuvânt interzis.
    let hidden = |c: char| (c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x0C')) || turns_text(c);
    let source = if source.contains(hidden) { Cow::Owned(source.replace(hidden, "")) } else { Cow::Borrowed(source) };
    let mut out = String::with_capacity(source.len());
    let mut tokens = Tokens { css: &source, at: 0 }.peekable();
    // Proprietatea curentă; în selectori nu contează.
    let mut property = String::new();
    // Urmează o declarație sau un selector nou.
    let mut fresh = true;
    // Unde începe declarația curentă, ca să poată dispărea cu totul.
    let mut start = 0;
    // Parantezele deschise; `true` = funcție ale cărei texte sunt adrese.
    let mut open: Vec<bool> = Vec::new();
    let finish = |out: &mut String, property: &str, start: usize| {
        let gone = match property {
            "behavior" | "-ms-behavior" | "-moz-binding" => true,
            // `var()` ar putea ascunde un `fixed`.
            "position" => out[start..].contains('('),
            // Un cursor desenat de mesaj ar ieși peste butoanele aplicației sau ar arăta alt loc decât cel apăsat.
            "cursor" => { let value = out[start..].to_ascii_lowercase(); value.contains('(') || value.contains("none") }
            "color-scheme" | "supported-color-schemes" => manner.day || manner.letter,
            // O scrisoare ia fontul cititorului; rămâne doar cel cu lățime fixă.
            "font-family" if manner.letter => {
                let value = out[start..].to_ascii_lowercase();
                !MONO.iter().any(|m| value.contains(m))
            }
            _ => false,
        };
        if gone {
            out.truncate(start);
        }
        gone
    };
    while let Some(token) = tokens.next() {
        let head = property.as_str();
        match token {
            Token::Space => {
                if !out.is_empty() && !out.ends_with([' ', ';', '{', '}']) {
                    out.push(' ');
                }
                continue;
            }
            Token::Ident(name) if fresh => {
                start = out.len();
                write_name(&mut out, &name, false);
                // `<!--` și `-->` sunt și ele spații, deci pot veni mai multe la rând.
                let from = out.len();
                while tokens.next_if_eq(&Token::Space).is_some() {
                    out.truncate(from);
                    out.push(' ');
                }
                if tokens.peek() == Some(&Token::Sign(':')) {
                    property = name.to_ascii_lowercase();
                }
            }
            Token::Ident(name) if manner.day && name.eq_ignore_ascii_case("prefers-color-scheme") => {
                let mut dark = false;
                if tokens.next_if(|t| matches!(t, Token::Space | Token::Sign(':'))).is_some() {
                    while let Some(token) = tokens.next_if(|t| matches!(t, Token::Space | Token::Sign(':') | Token::Ident(_))) {
                        dark |= matches!(token, Token::Ident(word) if word.eq_ignore_ascii_case("dark"));
                    }
                }
                // Mereu fals, respectiv mereu adevărat.
                out.push_str(if dark { "max-width:0px" } else { "min-width:0px" });
            }
            Token::Ident(name) => {
                let lower = name.to_ascii_lowercase();
                match (head, lower.as_str()) {
                    // La locul lui din text nu acoperă nimic.
                    ("position", "fixed") => out.push_str("static"),
                    ("position", "sticky" | "-webkit-sticky") => out.push_str("relative"),
                    _ => write_color(&mut out, head, &lower, manner, |out| write_name(out, &name, false)),
                }
            }
            Token::Function(name) => {
                let lower = name.to_ascii_lowercase();
                if matches!(lower.as_str(), "expression" | "element" | "src") {
                    let mut depth = 1;
                    while depth > 0 {
                        match tokens.next() {
                            Some(Token::Function(_) | Token::Sign('(')) => depth += 1,
                            Some(Token::Sign(')')) => depth -= 1,
                            Some(_) => {}
                            None => break,
                        }
                    }
                    out.push_str("none");
                } else if manner.letter && matches!(lower.as_str(), "rgb" | "rgba") {
                    let mut inside = format!("{lower}(");
                    for token in tokens.by_ref() {
                        match token {
                            Token::Sign(')') => break,
                            Token::Sign('/') => inside.push('/'),
                            Token::Number(n, unit) => { inside.push_str(n); write_name(&mut inside, unit.trim_matches('%'), false); if unit == "%" { inside.push('%'); } }
                            Token::Space | Token::Sign(',') => inside.push(' '),
                            _ => {}
                        }
                    }
                    inside.push(')');
                    write_color(&mut out, head, &inside, manner, |out| out.push_str(&inside));
                } else {
                    open.push(lower.ends_with("image-set") || lower == "image");
                    write_name(&mut out, &name, false);
                    out.push('(');
                }
            }
            Token::Text(text) if open.last() == Some(&true) => match links.of(&text, Kind::Image) {
                Some(url) => write_text(&mut out, &url),
                None => out.push_str("\"\""),
            },
            Token::Text(text) => write_text(&mut out, &text),
            Token::Url(url) => {
                let kind = if head == "src" { Kind::Font } else { Kind::Image };
                let found = if head == "cursor" { None } else { links.of(&url, kind) };
                match found {
                    Some(url) => {
                        out.push_str("url(");
                        write_text(&mut out, &url);
                        out.push(')');
                    }
                    None => out.push_str(if kind == Kind::Font { "local(\"\")" } else { "none" }),
                }
            }
            Token::At(name) => {
                let lower = name.to_ascii_lowercase();
                if matches!(lower.as_str(), "import" | "charset" | "namespace") {
                    let mut url = None;
                    let mut rest = String::new();
                    for token in tokens.by_ref() {
                        match token {
                            Token::Sign(';') => break,
                            Token::Url(found) | Token::Text(found) if url.is_none() => url = Some(found),
                            Token::Space => rest.push(' '),
                            Token::Ident(word) if url.is_some() => write_name(&mut rest, &word, false),
                            Token::Sign(c @ ('(' | ')' | ':' | ',')) if url.is_some() => rest.push(c),
                            Token::Number(n, unit) if url.is_some() => { rest.push_str(n); write_name(&mut rest, &unit, false); }
                            _ => {}
                        }
                    }
                    let url = url.filter(|_| lower == "import" && manner.imports && !attribute);
                    if let Some(url) = url.and_then(|url| links.of(&url, Kind::Style)) {
                        out.push_str("@import ");
                        write_text(&mut out, &url);
                        if !rest.trim().is_empty() {
                            out.push(' ');
                            out.push_str(rest.trim());
                        }
                        out.push(';');
                    } else if !fresh {
                        // Ce era înainte se termină aici, altfel s-ar lipi de ce urmează: `u@charset;rl(`.
                        finish(&mut out, &property, start);
                        out.push(';');
                    }
                    property.clear();
                    open.clear();
                    fresh = true;
                    continue;
                }
                out.push('@');
                write_name(&mut out, &name, false);
            }
            Token::Hash(name) => write_color(&mut out, head, &format!("#{name}"), manner, |out| {
                out.push('#');
                write_name(out, &name, true);
            }),
            Token::Number(number, unit) => {
                let lower = unit.to_ascii_lowercase();
                let screen = matches!(lower.as_str(), "vh" | "svh" | "lvh" | "dvh" | "vb" | "svb" | "lvb" | "dvb");
                match head {
                    "height" | "min-height" if open.is_empty() && (screen || (lower == "%" && manner.quirks)) => {
                        out.push_str(if head == "height" { "auto" } else { "0" });
                    }
                    _ if screen => { let _ = write!(out, "{}px", number.parse::<f32>().unwrap_or(0.0) * SCREEN / 100.0); }
                    _ => {
                        out.push_str(number);
                        if unit == "%" { out.push('%') } else { write_name(&mut out, &unit, false) }
                    }
                }
            }
            Token::Sign(sign) => {
                // Un atribut nu are blocuri; acolada termină declarația, ca să nu se lipească vecinii.
                let sign = if attribute && matches!(sign, '{' | '}') { ';' } else { sign };
                match sign {
                    ';' | '{' | '}' => {
                        let gone = finish(&mut out, &property, start);
                        fresh = true;
                        property.clear();
                        open.clear();
                        if gone && sign == ';' {
                            continue;
                        }
                    }
                    '(' => open.push(false),
                    ')' => { open.pop(); }
                    // `<` e folositor doar în `(width <= 600px)`. În locul lui rămâne un spațiu, altfel
                    // vecinii s-ar lipi într-un cuvânt nou.
                    '<' if !matches!(tokens.peek(), Some(Token::Sign('=') | Token::Space | Token::Number(..))) => {
                        // Pentru browser aici e doar un spațiu, deci declarația poate începe abia acum.
                        out.push(' ');
                        continue;
                    }
                    '\\' => {
                        // Pentru browser aici e doar un spațiu, deci declarația poate începe abia acum.
                        out.push(' ');
                        continue;
                    }
                    _ => {}
                }
                if matches!(sign, '{' | '}' | ';') {
                    out.truncate(out.trim_end_matches(' ').len());
                    out.push(sign);
                    continue;
                }
                out.push(sign);
            }
        }
        fresh = false;
    }
    finish(&mut out, &property, start);
    out
}

/// Culorile unei scrisori, potrivite și pentru cititorul întunecat.
fn write_color(out: &mut String, property: &str, value: &str, manner: Manner, same: impl FnOnce(&mut String)) {
    let found = if manner.letter { color(value) } else { None };
    match (property, found) {
        ("background" | "background-color", Some(c)) => out.push_str(&both(c, paper_at_night(c))),
        ("color", Some(c)) => out.push_str(&both(c, Some(ink_at_night(c)))),
        (name, Some(c)) if name.starts_with("border") => out.push_str(&both(c, Some(line_at_night(c)))),
        _ => same(out),
    }
}

// ───────────────────────────────── Felul mesajului ─────────────────────────────────

/// Un fundal care nu e alb, gradient sau imagine.
fn painted(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    let value = value.split('!').next().unwrap_or_default().trim();
    if value.is_empty() || ["none", "transparent", "inherit", "initial", "unset", "auto"].iter().any(|w| value.starts_with(w)) {
        return false;
    }
    if value.contains("url(") || value.contains("gradient(") {
        return true;
    }
    let first = if value.starts_with("rgb") { value.find(')').map_or(value, |i| &value[..=i]) } else { value.split_whitespace().next().unwrap_or_default() };
    color(first).map_or(value.starts_with("hsl") || value.starts_with('#') || value.starts_with("rgb"), |c| !near_white(c))
}

fn pixels(value: &str) -> Option<f32> {
    length(value).filter(|(_, unit)| matches!(*unit, "" | "px")).map(|(n, _)| n)
}

/// Stilurile puse de programele de scris (Word, Outlook, Gmail, Apple Mail) nu înseamnă un mesaj desenat.
fn drawn_style(css: &str) -> bool {
    let css = plain_css(css).to_ascii_lowercase();
    if css.contains("@media") || css.contains("@import") {
        return true;
    }
    let mut classes = 0;
    for rule in css.split('}') {
        let Some((selector, body)) = rule.rsplit_once('{') else { continue };
        if selector.contains("mso") || selector.contains("emailstyle") || selector.contains("wordsection") || selector.contains("gmail") || selector.contains('@') {
            continue;
        }
        if declarations(body).any(|(name, value)| name.starts_with("background") && painted(&value)) {
            return true;
        }
        classes += usize::from(selector.contains(['.', '#']));
    }
    classes > 6
}

/// `light dark`, `dark`, `dark light`; `only light` și `normal` nu.
fn wants_dark(value: &str) -> bool {
    value.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphabetic()).any(|w| w == "dark")
}

/// Ce spune mesajul despre tema întunecată.
#[derive(Default)]
struct Night {
    /// A cerut `color-scheme` întunecat.
    declared: bool,
    /// Are reguli care pun fundal închis, respectiv scris deschis.
    painted: bool,
    lit: bool,
    /// Are culori fixe care se citesc doar pe deschis.
    fixed: bool,
}

/// Culoarea plină cu care începe o valoare.
fn first_color(value: &str) -> Option<Color> {
    let value = value.trim();
    let end = if value.starts_with("rgb") { value.find(')').map(|i| i + 1) } else { value.find(char::is_whitespace) };
    color(&value[..end.unwrap_or(value.len())])
}

impl Night {
    /// Declarațiile scrise pentru orice temă.
    fn always(&mut self, name: &str, value: &str) {
        match name {
            "color-scheme" | "supported-color-schemes" => self.declared |= wants_dark(value),
            "color" => self.fixed |= first_color(value).is_some_and(|c| contrast(c, [0, 0, 0]) < 3.0),
            "background" | "background-color" => self.fixed |= first_color(value).is_some_and(|c| luminance(c) > 0.4),
            _ => {}
        }
    }

    fn style(&mut self, css: &str) {
        let css = plain_css(css).to_ascii_lowercase();
        let mut rest = css.as_str();
        while let Some(i) = rest.find("prefers-color-scheme") {
            let after = &rest[i + "prefers-color-scheme".len()..];
            let dark = after.trim_start_matches([':', ' ']).starts_with("dark");
            let (Some(open), true) = (after.bytes().take(300).position(|b| b == b'{'), dark) else {
                self.rules(&rest[..i], false);
                rest = after;
                continue;
            };
            let mut depth = 0_usize;
            let end = after[open..].find(|c| {
                match c {
                    '{' => depth += 1,
                    '}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                depth == 0
            });
            let end = end.map_or(after.len(), |e| open + e);
            self.rules(&rest[..i], false);
            self.rules(&after[open + 1..end], true);
            rest = &after[end..];
        }
        self.rules(rest, false);
    }

    fn rules(&mut self, css: &str, dark: bool) {
        for rule in css.split('}') {
            let Some((selector, body)) = rule.rsplit_once('{') else { continue };
            // Un buton închis nu face din mesaj unul întunecat.
            let button = selector.contains("btn") || selector.contains("button");
            for (name, value) in declarations(body) {
                match name.as_str() {
                    "background" | "background-color" if dark => self.painted |= !button && first_color(&value).is_some_and(|c| luminance(c) < 0.1),
                    "color" if dark => self.lit |= !button && first_color(&value).is_some_and(|c| luminance(c) > 0.4),
                    _ if dark => {}
                    _ => self.always(&name, &value),
                }
            }
        }
    }

    /// Fundalul închis nu ajunge: fără scris deschis, mesajul ar fi negru pe negru.
    fn ready(&self) -> bool {
        self.lit && (self.painted || self.declared) || self.declared && !self.fixed
    }
}

/// Scrisoare, mesaj desenat pe alb sau mesaj care știe de tema întunecată.
#[cfg(test)]
pub fn look(html: &str) -> Look {
    judge(html).0
}

/// Felul mesajului și dacă a cerut el însuși o pagină întunecată.
fn judge(html: &str) -> (Look, bool) {
    let mut reader = Reader::new(html);
    let mut night = Night::default();
    let mut drawn = false;
    // Tabelele făcute în Word țin de scrisoare, chiar dacă au celule colorate.
    let mut grid = 0;
    let (mut tables, mut deepest, mut images) = (0_usize, 0_usize, 0_usize);
    while let Some(event) = reader.next() {
        match event {
            Event::Css(css) => {
                match &reader.media {
                    Some(media) => {
                        night.style(&format!("@media {media}{{{css}}}"));
                        drawn = true;
                    }
                    None => night.style(css),
                }
                drawn = drawn || drawn_style(css);
            }
            Event::Open(tag) => {
                let name = &*tag.name;
                if name == "meta" {
                    let scheme = tag.attr("name").is_some_and(|n| n.eq_ignore_ascii_case("color-scheme") || n.eq_ignore_ascii_case("supported-color-schemes"));
                    night.declared |= scheme && tag.attr("content").is_some_and(|c| wants_dark(&c));
                    continue;
                }
                if name == "table" {
                    tables += 1;
                    deepest = deepest.max(tables);
                    if grid == 0 && tag.attr("class").is_some_and(|c| c.eq_ignore_ascii_case("MsoTableGrid")) {
                        grid = tables;
                    }
                }
                let wide = |v: &str| pixels(v).is_some_and(|w| (440.0..=1000.0).contains(&w));
                let block = matches!(name, "table" | "td" | "tr" | "th" | "div" | "body" | "section" | "p" | "center" | "a" | "main" | "article");
                if name == "img" && !is_pixel(&tag) && tag.attr("src").is_some_and(|s| web(&tidy(&s)).is_some()) {
                    images += 1;
                    // O poză mare într-o scrisoare nu o face desenată; într-un tabel, da.
                    drawn = drawn || (tables > 0 && tag.attr("width").is_some_and(|w| wide(&w)));
                }
                drawn = drawn
                    || tag.raw("background").is_some_and(|b| !b.trim().is_empty())
                    || tag.attr("bgcolor").is_some_and(|c| painted(&c) || (color(&c).is_none() && painted(&format!("#{c}"))))
                    || (name == "table" && tag.attr("width").is_some_and(|w| wide(&w)));
                for (attr, property) in [("bgcolor", "background"), ("color", "color"), ("text", "color")] {
                    if let Some(value) = tag.attr(attr) {
                        night.always(property, &value);
                    }
                }
                if let Some(style) = tag.attr("style") {
                    let style = plain_css(&style).into_owned();
                    declarations(&style).for_each(|(name, value)| night.always(&name, &value));
                    drawn = drawn || block && grid == 0 && declarations(&style).any(|(name, value)| match name.as_str() {
                        "background" | "background-color" | "background-image" => painted(&value),
                        "max-width" => wide(&value),
                        "width" => tag.name == "table" && wide(&value),
                        "box-shadow" => value != "none",
                        _ => false,
                    });
                }
            }
            Event::Close(name) if name == "table" => {
                if grid == tables {
                    grid = 0;
                }
                tables = tables.saturating_sub(1);
            }
            _ => {}
        }
    }
    let look = if night.ready() {
        Look::Dark
    } else if drawn || deepest > 2 || images > 3 {
        Look::Light
    } else {
        Look::Letter
    };
    (look, night.declared)
}

// ───────────────────────────────── Pagina ─────────────────────────────────

/// Cum citește browserul mesajul. De asta depind înălțimile, fonturile din tabele și mărimile fără unitate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Quirks,
    Almost,
    Standard,
}

fn mode(html: &str) -> Mode {
    let mut rest = html.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    while let Some(after) = rest.strip_prefix("<!--") {
        rest = after.find("-->").map_or("", |i| after[i + 3..].trim_start());
    }
    let Some(kind) = strip(rest, "<!doctype") else { return Mode::Quirks };
    let kind = kind[..kind.find('>').unwrap_or(kind.len())].to_ascii_lowercase();
    if !kind.trim_start().starts_with("html") {
        return Mode::Quirks;
    }
    if !kind.contains("public") {
        return Mode::Standard;
    }
    let loose = kind.contains("transitional") || kind.contains("frameset");
    if kind.contains("xhtml 1.0") && loose {
        Mode::Almost
    } else if kind.contains("html 4.01") && loose {
        if kind.contains("http://") { Mode::Almost } else { Mode::Quirks }
    } else if ["html 4.0 ", "html 4.0/", "html 3", "html 2", "html//en"].iter().any(|old| kind.contains(old)) {
        Mode::Quirks
    } else {
        Mode::Standard
    }
}

struct Writer {
    links: Links,
    manner: Manner,
    /// Mesajul schimbă imaginile între telefon și calculator.
    swaps: bool,
}

impl Writer {
    fn attrs(&mut self, out: &mut String, tag: &Tag) {
        let mut write = |name: &str, value: &str| {
            let _ = write!(out, " {name}=\"");
            escape(out, value);
            out.push('"');
        };
        let name = &*tag.name;
        let mut seen: Vec<String> = Vec::new();
        let mut paint = String::new();
        let mut style = String::new();
        for (raw, value) in &tag.attrs {
            let attr = raw.to_ascii_lowercase();
            if seen.contains(&attr) {
                continue;
            }
            seen.push(attr.clone());
            let value = decode(value, true);
            match attr.as_str() {
                "title" if value.len() > MAX_HINT || value.contains('\n') => {
                    let words = value.split_whitespace().flat_map(|w| [" ", w]).skip(1);
                    write(&attr, &words.flat_map(str::chars).take(MAX_HINT).collect::<String>());
                }
                "style" => style = css(&value, &mut self.links, self.manner, true),
                "href" if matches!(name, "a" | "area") => {
                    // `#loc` rămâne în pagină.
                    let inside = value.trim().starts_with('#').then(|| value.trim().to_owned());
                    if let Some(url) = inside.or_else(|| target(&value)) {
                        write("href", &url);
                    }
                }
                "src" if name == "img" => {
                    if let Some(url) = self.links.of(&value, Kind::Image) {
                        write("src", &url);
                    }
                }
                "srcset" if matches!(name, "img" | "source") => write("srcset", &self.links.set(&value)),
                "media" if name == "source" => write("media", &media(&value, self.manner)),
                "sizes" | "type" if name == "source" => write(&attr, &value),
                "sizes" if name == "img" => write("sizes", &value),
                "background" => {
                    if let Some(url) = self.links.of(&value, Kind::Image) {
                        write("background", &url);
                    }
                }
                "usemap" if name == "img" => write("usemap", &value),
                "name" if matches!(name, "a" | "map" | "input") => write("name", &value),
                "type" if matches!(name, "ol" | "ul" | "li") => write("type", &value),
                "placeholder" if name == "input" => write("placeholder", &value),
                "height" if self.manner.quirks && value.trim_end().ends_with('%') && name != "img" => {}
                // Într-o scrisoare culorile trec în `style`, unde pot avea și varianta întunecată.
                "bgcolor" | "color" | "text" if self.manner.letter && color(&value).is_some() => {
                    let property = if attr == "bgcolor" { "background-color" } else { "color" };
                    let _ = write!(paint, "{property}:{};", css_value(property, &value, self.manner));
                }
                "face" if self.manner.letter && !MONO.iter().any(|m| value.to_ascii_lowercase().contains(m)) => {}
                known if ATTRS.contains(&known) || MORE_ATTRS.contains(&known) || (known.starts_with("aria-") && known.len() < 40 && known.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')) => write(known, &value),
                _ => {}
            }
        }
        if !paint.is_empty() || !style.is_empty() {
            write("style", &format!("{paint}{style}"));
        }
    }

    fn open(&mut self, out: &mut String, tag: &Tag) {
        let name = &*tag.name;
        match name {
            "input" => {
                let kind = tag.attr("type").map(|t| t.trim().to_ascii_lowercase()).unwrap_or_default();
                match kind.as_str() {
                    "hidden" => return,
                    "image" => {
                        let image = Tag { name: "img".into(), attrs: tag.attrs.clone(), slash: false };
                        return self.open(out, &image);
                    }
                    // Bifele fac meniuri și galerii doar din CSS.
                    "checkbox" | "radio" => { let _ = write!(out, "<input type=\"{kind}\""); }
                    "submit" | "button" | "reset" => out.push_str("<input type=\"button\""),
                    _ => out.push_str("<input type=\"text\" readonly=\"\""),
                }
            }
            "button" => out.push_str("<button type=\"button\""),
            "img" if is_pixel(tag) && !self.swapped(tag) => {
                // Nu se cere nimic, dar locul rămâne: unii distanțează cu astfel de imagini.
                let mut kept = Tag { name: "img".into(), attrs: Vec::new(), slash: false };
                kept.attrs.extend(tag.attrs.iter().filter(|(n, _)| !["src", "srcset", "alt", "usemap"].iter().any(|s| n.eq_ignore_ascii_case(s))));
                kept.attrs.push(("src", NOTHING));
                kept.attrs.push(("alt", ""));
                out.push_str("<img");
                self.attrs(out, &kept);
                return out.push('>');
            }
            _ => {
                out.push('<');
                out.push_str(name);
            }
        }
        self.attrs(out, tag);
        out.push('>');
    }

    /// Imagine ascunsă aici, dar arătată de o regulă `@media`: are clasă și o mărime adevărată.
    fn swapped(&self, tag: &Tag) -> bool {
        let real = |name: &str| tag.attr(name).is_none_or(|v| length(&v).is_none_or(|(n, _)| n > 2.0));
        self.swaps && tag.raw("class").is_some() && tag.raw("width").is_some() && real("width") && real("height") && tag.raw("hidden").is_none()
    }

    /// Desene și filme: ce se poate arăta fără cod.
    fn skipped(&mut self, out: &mut String, tag: &Tag, inside: &str) {
        match &*tag.name {
            // Ca imagine, un SVG nu rulează și nu cere nimic.
            "svg" => {
                let mut svg = String::from("<svg");
                if tag.raw("xmlns").is_none() {
                    svg.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
                }
                if inside.contains("xlink:") && tag.raw("xmlns:xlink").is_none() {
                    svg.push_str(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
                }
                for (name, value) in &tag.attrs {
                    let _ = write!(svg, " {name}=\"{}\"", value.replace('"', "&quot;"));
                }
                let _ = write!(svg, ">{}</svg>", if self.manner.day { daylight(inside) } else { Cow::Borrowed(inside) });
                self.links.embedded += svg.len();
                if self.links.embedded <= MAX_EMBEDDED {
                    let source = format!("data:image/svg+xml;base64,{}", base64::STANDARD.encode(svg));
                    let mut image = Tag { name: "img".into(), attrs: Vec::new(), slash: false };
                    image.attrs.extend(tag.attrs.iter().filter(|(n, _)| ["width", "height", "style", "class", "id", "role", "aria-label"].iter().any(|s| n.eq_ignore_ascii_case(s))));
                    image.attrs.push(("src", &source));
                    image.attrs.push(("alt", ""));
                    self.open(out, &image);
                }
            }
            "video" if tag.raw("poster").is_some() => {
                let mut image = Tag { name: "img".into(), attrs: Vec::new(), slash: false };
                for (name, value) in &tag.attrs {
                    match name.to_ascii_lowercase().as_str() {
                        "poster" => image.attrs.push(("src", value)),
                        "width" | "height" | "style" | "class" | "id" => image.attrs.push((name, value)),
                        _ => {}
                    }
                }
                self.open(out, &image);
            }
            _ => {}
        }
    }
}

/// O condiție `@media`, trecută prin aceleași reguli ca restul stilurilor.
fn media(value: &str, manner: Manner) -> String {
    let mut links = Links { prefix: String::new(), images: HashMap::new(), known: HashMap::new(), found: Vec::new(), embedded: 0 };
    let value = value.replace(['{', '}', ';', '@'], " ");
    let out = css(&format!("@media {value}{{}}"), &mut links, manner, false);
    out.trim_start_matches("@media").trim_end_matches("{}").trim().to_owned()
}

fn css_value(property: &str, value: &str, manner: Manner) -> String {
    let mut out = String::new();
    write_color(&mut out, property, &value.trim().to_ascii_lowercase(), manner, |out| out.push_str("inherit"));
    out
}

/// Pagina sigură. `id` deosebește mesajele între ele; `images` sunt identificatorii imaginilor
/// primite în mesaj, în ordinea în care le ține aplicația (`rm-mail:<id>/c<poziție>`).
pub fn page(html: &str, title: &str, id: u64, images: &[&str]) -> Page {
    let (look, declared) = judge(html);
    // Fără `color-scheme`, browserul lasă pagina albă și scrisul negru, orice temă ar fi.
    let white = look == Look::Light || (look == Look::Dark && !declared);
    let letter = look == Look::Letter;
    let mode = if letter { Mode::Standard } else { mode(html) };
    let bare = |id: &str| strip(id.trim(), "cid:").unwrap_or(id.trim()).trim_matches(['<', '>']).to_ascii_lowercase();
    let links = Links {
        prefix: format!("{SCHEME}:{id}/"),
        images: images.iter().enumerate().rev().map(|(i, id)| (bare(id), i)).collect(),
        known: HashMap::new(),
        found: Vec::new(),
        embedded: 0,
    };
    let manner = Manner { letter, day: look == Look::Light, quirks: mode == Mode::Quirks, imports: true };
    let mut page = Writer { links, manner, swaps: html.contains("@media") };
    let (mut root, mut body) = (None, None);
    let mut head = String::new();
    if look == Look::Dark && declared {
        // Oricum a cerut-o (și `supported-color-schemes`), altfel scrisul ar rămâne negru pe fundalul cititorului.
        head.push_str("<meta name=\"color-scheme\" content=\"light dark\">");
    }
    let mut text = String::with_capacity(html.len());
    let mut reader = Reader::new(html);
    reader.whole = true;
    while let Some(event) = reader.next() {
        match event {
            Event::Text(part) => escape(&mut text, &decode(part, false)),
            Event::Css(part) => {
                // Stilurile de dinaintea conținutului stau în antet, ca pagina să nu se deseneze de două ori.
                let place = if text.trim().is_empty() { &mut head } else { &mut text };
                let mut on = String::new();
                if let Some(value) = &reader.media {
                    on.push_str(" media=\"");
                    escape(&mut on, &media(value, manner));
                    on.push('"');
                }
                let _ = write!(place, "<style{on}>{}</style>", css(part, &mut page.links, manner, false));
            }
            Event::Skipped(tag, inside) => page.skipped(&mut text, &tag, inside),
            Event::Open(tag) => match &*tag.name {
                name @ ("html" | "body") => {
                    let place = if name == "html" { &mut root } else { &mut body };
                    if place.is_none() {
                        let mut attrs = String::new();
                        page.attrs(&mut attrs, &tag);
                        *place = Some(attrs);
                    }
                }
                "link" => {
                    let sheet = tag.attr("rel").is_some_and(|r| r.split_whitespace().any(|w| w.eq_ignore_ascii_case("stylesheet")));
                    let url = tag.attr("href").filter(|_| sheet).and_then(|url| page.links.of(&url, Kind::Style));
                    if let Some(url) = url {
                        let media = tag.attr("media").map(|m| media(&m, manner).replace(|c: char| !(c.is_ascii_alphanumeric() || " -():,.".contains(c)), "")).unwrap_or_default();
                        let _ = write!(head, "<style>@import \"{url}\" {media};</style>");
                    }
                }
                name if TAGS.contains(&name) || MORE_TAGS.contains(&name) => page.open(&mut text, &tag),
                _ => {}
            },
            Event::Close(name) if TAGS.contains(&&*name) || MORE_TAGS.contains(&&*name) => {
                let _ = write!(text, "</{name}>");
            }
            Event::Close(_) => {}
        }
    }
    let mut out = String::with_capacity(text.len() + head.len() + 2_000);
    out.push_str(match mode {
        Mode::Quirks => "",
        Mode::Almost => "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">",
        Mode::Standard => "<!DOCTYPE html>",
    });
    let _ = write!(out, "<html{}><head><meta http-equiv=\"Content-Security-Policy\" content=\"{POLICY}\">", root.unwrap_or_default());
    out.push_str("<meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><title>");
    escape(&mut out, title);
    let _ = write!(out, "</title><style>{}</style>{head}<style>{FRAME}</style></head><body{}>{text}</body></html>", if letter { LETTER } else { PLAIN }, body.unwrap_or_default());
    Page { html: out, look, white, resources: page.links.found }
}

/// Nici https nu apare: tot ce e din internet trece prin aplicație.
pub const POLICY: &str = "default-src 'none'; img-src rm-mail: data:; style-src 'unsafe-inline' rm-mail:; font-src rm-mail: data:; script-src 'none'; connect-src 'none'; media-src 'none'; object-src 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'";

/// Pentru mesajele cu stilurile lor: doar ce ar pune orice program de email.
const PLAIN: &str = "@media print{:root{color-scheme:light}}";

/// Scrisorile arată ca textul simplu din cititor: valorile sunt cele din style.css.
const LETTER: &str = "\
:root{color-scheme:light dark}\
body{margin:0;max-width:576px;font:400 14px/1.5714 \"Inter\",\"Inter Variable\",sans-serif;color:light-dark(#1b1b1e,#f3f3f5);overflow-wrap:break-word}\
a{color:light-dark(#0059c9,#74b4ff)}\
img{max-width:100%;height:auto}\
hr{border:0;border-top:1px solid light-dark(#e2e2e6,#3a3a3f)}\
pre{white-space:pre-wrap}\
::selection{background:light-dark(#dfecfd,#20355c)}\
@media print{:root{color-scheme:light}}";

/// Ultimul cuvânt: mesajul curge în cititor, fără bare proprii și fără înălțimea ferestrei.
const FRAME: &str = "\
html{overflow:hidden!important;height:auto!important;min-height:0!important;max-height:none!important}\
body{overflow:visible!important;height:auto!important;min-height:0!important;max-height:none!important}\
rm-end{display:flow-root!important;height:0!important;clear:both!important}";

/// O foaie de stil venită din internet, pentru `@import` și `<link>`. Întoarce și ce mai cere ea;
/// numerele continuă de la `first`.
pub fn sheet(source: &str, id: u64, first: usize, look: Look) -> (String, Vec<Resource>) {
    let hole = Resource { url: String::new(), kind: Kind::Style };
    let mut links = Links {
        prefix: format!("{SCHEME}:{id}/"), images: HashMap::new(), known: HashMap::new(), found: vec![hole; first], embedded: 0,
    };
    let out = css(source, &mut links, Manner { letter: false, day: look == Look::Light, quirks: false, imports: false }, false);
    (out, links.found.split_off(first.min(links.found.len())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn make(html: &str) -> Page {
        let made = page(html, "x", 7, &["poza@x", "<a b>"]);
        audit(&made);
        made
    }

    #[test]
    fn attached_pictures_in_backgrounds_and_styles_are_known() {
        let ids: Vec<String> = (0..12).map(|n| format!("p{n}@x")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let html = "<table><tr><td background='cid:p2@x'>a</td><td style=\"background-image:url('cid:p11@x')\">b</td></tr></table><img src='cid:p3@x'>";
        let made = page(html, "x", 7, &ids);
        let shown: Vec<usize> = (0..12).filter(|at| made.shows(7, *at)).collect();
        assert_eq!(shown, [2, 3, 11]); // nu și 1, deși „c11” începe la fel
    }

    /// Doar conținutul, fără ce punem noi.
    fn body(html: &str) -> String {
        let page = make(html);
        let (_, rest) = page.html.split_once("</head><body").unwrap();
        rest.split_once('>').unwrap().1.strip_suffix("</body></html>").unwrap().to_owned()
    }

    fn style(css: &str) -> String {
        let html = make(&format!("<!doctype html><style>{css}</style><table width=600><td background=x bgcolor=red>x</table>")).html;
        let (_, rest) = html.split_once("</style>").unwrap();
        rest.strip_prefix("<style>").unwrap().split_once("</style>").unwrap().0.to_owned()
    }

    /// Citește pagina din nou, fără codul care a scris-o: doar etichete și atribute permise,
    /// iar singurele adrese sunt linkurile și resursele noastre.
    fn audit(page: &Page) {
        let html = &page.html;
        let start = html.find("<meta http-equiv").expect("CSP");
        assert!(!html[..start].contains("<style") && !html[..start].contains("<img") && html[start..].contains(POLICY));
        assert!(!html.contains(|c: char| (c.is_control() && c != '\n' && c != '\t') || turns_text(c)));
        let ours = |url: &str| url.strip_prefix("rm-mail:7/").is_some_and(|n| n.strip_prefix('c').unwrap_or(n).parse::<usize>().is_ok());
        let source = |url: &str| ours(url) || ["data:image/", "data:font/", "data:application/font", "data:application/x-font", "data:application/vnd.ms-font"].iter().any(|d| url.starts_with(d));
        let css = |css: &str| {
            let lower = css.to_ascii_lowercase();
            assert!(!lower.contains("</") && !lower.contains("<!--"), "{css}");
            // Ce e într-un text între ghilimele sau în mijlocul altui cuvânt nu înseamnă nimic.
            let plain = |i: usize| {
                let mut quoted = false;
                let mut chars = lower[..i].chars();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => drop(chars.next()),
                        '"' => quoted = !quoted,
                        _ => {}
                    }
                }
                let escaped = lower[..i].chars().rev().nth(1) == Some('\\');
                !quoted && !escaped && !lower[..i].ends_with(|c: char| name_part(c) || matches!(c, '\\' | '@' | '#'))
            };
            for bad in ["expression(", "behavior:url", "-moz-binding:url"] {
                assert!(!lower.match_indices(bad).any(|(i, _)| plain(i)), "{bad} în {css}");
            }
            for (i, _) in lower.match_indices("url(").filter(|(i, _)| plain(*i)) {
                let url = lower[i + 4..].strip_prefix('"').unwrap_or_else(|| panic!("url fără ghilimele: {css}"));
                assert!(source(url.split('"').next().unwrap()), "{url}");
            }
            for (i, w) in lower.match_indices("@import ").filter(|(i, _)| plain(*i)) {
                assert!(ours(lower[i + w.len()..].trim_start_matches('"').split('"').next().unwrap()), "{css}");
            }
        };
        let mut in_style = false;
        for part in html[start..].split('<').skip(1) {
            // În CSS, `<` rămâne doar în comparații.
            if in_style && !part.starts_with("/style>") {
                assert!(part.starts_with([' ', '=', '-', '.', '+', ';', '{', '}']) || part.starts_with(|c: char| c.is_ascii_digit()), "{part}");
                continue;
            }
            let Some((tag, text)) = part.split_once('>') else { panic!("etichetă neînchisă: {part}") };
            if let Some(name) = tag.strip_prefix('/') {
                assert!(["style", "head", "body", "html", "title"].contains(&name) || TAGS.contains(&name) || MORE_TAGS.contains(&name), "</{name}>");
                in_style = false;
                continue;
            }
            let name = tag.split(' ').next().unwrap();
            if name == "style" {
                in_style = true;
                css(text);
                continue;
            }
            assert!(["meta", "title", "body"].contains(&name) || TAGS.contains(&name) || MORE_TAGS.contains(&name), "<{name}>");
            let mut attrs = &tag[name.len()..];
            while !attrs.is_empty() {
                let (attr, value) = attrs.strip_prefix(' ').and_then(|a| a.split_once("=\"")).unwrap_or_else(|| panic!("{tag}"));
                let (value, next) = value.split_once('"').unwrap();
                attrs = next;
                let value = decode(value, true);
                assert!(!attr.starts_with("on") && !["action", "formaction", "ping", "target", "download", "autofocus", "srcdoc", "method"].contains(&attr), "{attr}");
                match attr {
                    "href" => assert!(value.starts_with('#') || target(&value).as_deref() == Some(&*value), "{value}"),
                    "src" | "background" | "poster" => assert!(source(&value), "{value}"),
                    "srcset" => assert!(value.is_empty() || value.split(", ").all(|one| source(one.split(' ').next().unwrap())), "{value}"),
                    "style" => css(&value),
                    _ => {}
                }
            }
        }
        for resource in &page.resources {
            assert!(host(&resource.url).is_some_and(public_name) && resource.url.starts_with("https://"), "{}", resource.url);
        }
    }

    #[test]
    fn night_needs_a_real_dark_design() {
        let white = |html: &str| { let p = make(html); (p.look, p.white) };
        let rule = |css: &str| format!("<style>@media (prefers-color-scheme: dark){{{css}}}</style>");
        // Doar logoul se schimbă, sau un buton: textul negru ar rămâne pe negru.
        assert_eq!(white(&(rule(".a{display:none}") + "<p>x")), (Look::Light, true));
        assert_eq!(white(&(rule(".btn{background:#111}") + "<p>x")), (Look::Light, true));
        // Cere tema întunecată, dar are scris închis fix.
        let meta = "<meta name=color-scheme content='light dark'>";
        assert_eq!(white(&format!("{meta}<table width=600><td style='color:#111827'>x")), (Look::Light, true));
        assert_eq!(white(&format!("{meta}<table width=600><td bgcolor=#ffffff>x")), (Look::Light, true));
        assert_eq!(white(&format!("{meta}<table width=600><td>x")), (Look::Dark, false));
        assert_eq!(white(&format!("{meta}{}<table width=600><td style='color:#111827' class=t>x", rule(".t{color:#eee!important}"))), (Look::Dark, false));
        // Fundal negru fără scris deschis: negru pe negru.
        assert_eq!(white(&(rule("body{background:#000!important}") + "<p>x")), (Look::Light, true));
        assert_eq!(white(&format!("{meta}{}<table width=600><td style='color:#111827'>x", rule(".w{background:#000}"))), (Look::Light, true));
        // Și declarația cu numele vechi ajunge la WebKit.
        let old = make("<meta name=supported-color-schemes content='light dark'><table width=600><td>x");
        assert!(old.look == Look::Dark && !old.white && old.html.contains("<meta name=\"color-scheme\" content=\"light dark\">"));
        // Pictat de el, fără `color-scheme`: restul paginii rămâne alb, ca în browser.
        assert_eq!(white(&(rule(".w{background:#121212;color:#eee}") + "<p>x")), (Look::Dark, true));
        // Pe alb nu trece nimic din varianta de noapte.
        let html = make(&(rule(".a{display:none}") + ":root<style>:root{color-scheme:light dark}@media not (prefers-color-scheme:light){a{b:c}}</style><picture><source media='(prefers-color-scheme: dark)' srcset='https://x.ro/n.png'><img src='https://x.ro/z.png'></picture><p style='color:#111'>")).html;
        assert!(!html.contains("prefers-color-scheme") && !html.contains("root{color-scheme:light dark"), "{html}");
        assert!(html.contains("@media (max-width:0px)") && html.contains("not (min-width:0px)") && html.contains("<source media=\"(max-width:0px)\""), "{html}");
    }

    #[test]
    fn a_hint_always_shows_the_real_server() {
        assert_eq!(hint("https://x.ro/a?b=1"), "https://x.ro/a?b=1");
        assert_eq!(hint("mailto:ana@x.ro"), "mailto:ana@x.ro");
        let long = hint(&format!("https://www.banca.ro.{}evil.example/furt", "sigur.".repeat(40)));
        assert!(long.starts_with("https://…") && long.ends_with("evil.example/furt") && long.chars().count() < 90, "{long}");
        assert_eq!(hint(&format!("https://www.banca.ro%2F{}@evil.example:8/x", "a".repeat(300))), "https://evil.example:8/x");
        assert_eq!(hint("https://evil.example\\@banca.ro/"), "https://evil.example\\@banca.ro/");
        assert!(hint(&format!("https://x.ro/{}", "ș".repeat(9_000))).chars().count() < 80);
        assert!(hint(&"ș".repeat(9_000)).chars().count() < 130);
    }

    #[test]
    fn drawings_follow_the_card() {
        let night = "<style>a{b:c}@media (Prefers-Color-Scheme : dark){text{fill:#fff}}@media (prefers-color-scheme:light){x{y:z}}</style>ș";
        assert_eq!(daylight(night), "<style>a{b:c}@media (max-width:0px){text{fill:#fff}}@media (min-width:0px){x{y:z}}</style>ș");
        assert!(matches!(daylight("<g/>"), Cow::Borrowed(_)) && daylight("prefers-color-scheme") == "min-width:0px");
        let html = make(&format!("<table width=600><td><svg>{night}</svg></table>")).html;
        let data = html.split_once("svg+xml;base64,").unwrap().1.split('"').next().unwrap();
        assert!(!String::from_utf8(base64::STANDARD.decode(data).unwrap()).unwrap().to_ascii_lowercase().contains("prefers"));
    }

    #[test]
    fn letters_and_style_media() {
        assert_eq!(look("<div dir=ltr>Bună<img src='https://x.ro/a.jpg' width=562></div>"), Look::Letter);
        assert_eq!(look("<table><td><img src='https://x.ro/a.jpg' width=562></table>"), Look::Light);
        assert_eq!(look("<p class=MsoNormal>x<table class=MsoTableGrid><td style='background:#D9E2F3'>x</table>"), Look::Letter);
        assert_eq!(look("<table class=MsoTableGrid><td>x</table><table><td style='background:#D9E2F3'>x</table>"), Look::Light);
        let html = make("<style media='only screen and (max-width:480px)'>a{b:c}</style><style media='x\"><script>;}'>a{b:c}</style>").html;
        assert!(html.contains("<style media=\"only screen and (max-width:480px)\">a{b:c}") && !html.contains("<script"), "{html}");
        assert!(make("<body leftmargin=0 topmargin=0 bgcolor=#eee>x").html.contains("<body leftmargin=\"0\" topmargin=\"0\""));
    }

    #[test]
    fn layout_and_styles_survive() {
        assert_eq!(body("<table width=600 cellpadding=4 bgcolor=#fee><tr><td align=center style='padding:4px 0;Color:RED'>x</table>"),
            "<table width=\"600\" cellpadding=\"4\" bgcolor=\"#fee\"><tr><td align=\"center\" style=\"padding:4px 0;Color:RED\">x</table>");
        assert_eq!(style(".sm\\:hide > a:hover , #a.b td.c{ color : red ; margin:-1px 0 -.5em }"), ".sm\\:hide > a:hover , #a.b td.c{color : red;margin:-1px 0 -.5em}");
        assert_eq!(style("@media (max-width:600px) and (1px <= width){.a{width:100%!important}}"), "@media (max-width:600px) and (1px <= width){.a{width:100%!important}}");
        assert_eq!(style("li:before{content:'\\2022 \\A0'}/* x */a{width:calc(100% - 20px)}"), "li:before{content:\"•\u{a0}\"}a{width:calc(100% - 20px)}");
        assert_eq!(style("<!-- p{mso-x:y;width:10px\\9} -->").trim_end(), "p{mso-x:y;width:10px\\000009}");
        assert_eq!(style("a{color:#12AB;b:url( )}").as_str(), "a{color:#12AB;b:none}");
        // Comentariile condiționate sunt doar pentru Outlook.
        assert_eq!(body("<!--[if mso]><p>mso</p><![endif]--><![if !mso]><p>alții</p><![endif]>"), "<p>alții</p>");
        assert_eq!(body("<v:rect fill=t><v:fill src='https://x.ro/a.png'/>text</v:rect>"), "text");
    }

    #[test]
    fn heights_do_not_follow_the_window() {
        assert_eq!(style("a{height:100vh;min-height:50vh;width:50vh;top:calc(10vh + 1px)}"), "a{height:auto;min-height:0;width:400px;top:calc(80px + 1px)}");
        // Procentele se pierd doar la mesajele fără doctype.
        assert_eq!(body("<table height='100%' width=600 style='height:100%'><td>x</table>"), "<table width=\"600\" style=\"height:auto\"><td>x</table>");
        assert_eq!(body("<!doctype html><table height='100%' width=600 style='height:100%'><td>x</table>"), "<table height=\"100%\" width=\"600\" style=\"height:100%\"><td>x</table>");
    }

    #[test]
    fn dangerous_css_is_neutral() {
        assert_eq!(style("a{position:fixed;b:c}b{position:sticky;behavior:url(#x);color:red;-moz-binding:url(x)}"), "a{position:static;b:c}b{position:relative;color:red;}");
        assert_eq!(style("a{width:exp/**/ression(alert(1));top:expression(alert((1)))}"), "a{width:exp ression(alert(1));top:none}");
        assert_eq!(style("a{b:u\u{202E}rl(https://127.0.0.1/);c:u\\202Erl(x)}"), "a{b:none;c:u\\00202erl(x)}");
        assert_eq!(style("a{b:u\\72l(javascript:x);c:url('file:///etc/passwd')}"), "a{b:none;c:none}");
        assert_eq!(style("@charset 'x';@import 'http://x.ro/a.css' screen;a{b:c}"), "@import \"rm-mail:7/0\" screen;a{b:c}");
        assert_eq!(style("@import url(https://10.0.0.1/a.css);a{b:c}"), "a{b:c}");
    }

    #[test]
    fn dropped_css_never_joins_its_neighbours() {
        let attr = |css: &str| body(&format!("<!doctype html><table width=600 style=\"{css}\">"));
        assert_eq!(attr("background:u}rl(https://x.ro/a)"), "<table width=\"600\" style=\"background:u;rl(https://x.ro/a)\">");
        assert_eq!(attr("position:{fixed"), "<table width=\"600\" style=\"position:;fixed\">");
        assert_eq!(attr("background:u@charset 'x';rl(https://x.ro/a)"), "<table width=\"600\" style=\"background:u;rl(https://x.ro/a)\">");
        assert_eq!(style("a{background:u@charset 'x';rl(https://x.ro/a)}"), "a{background:u;rl(https://x.ro/a)}");
        assert_eq!(style("@im@charset 'x';port 'https://x.ro/a.css';"), "@im;port \"https://x.ro/a.css\";");
        // Ce pentru browser e doar un spațiu nu ascunde începutul unei declarații.
        for css in ["a{\\\nposition:fixed}", "a{<position:fixed}", "a{position<!-- -->:fixed}", "a{position:@namespace x;fixed}"] {
            assert!(!style(css).replace(' ', "").contains("position:fixed"), "{css}");
        }
        assert_eq!(style("a{--p:fixed;position:var(--p);top:0}"), "a{--p:fixed;top:0}");
    }

    #[test]
    fn hints_and_cursors_belong_to_the_app() {
        let long = "a b\n".repeat(200_000);
        let made = body(&format!("<p title='{long}'>x</p>"));
        assert!(made.starts_with("<p title=\"a b a b") && made.len() < 330);
        assert_eq!(body("<p title='pe scurt'>x</p>"), "<p title=\"pe scurt\">x</p>");
        assert_eq!(style("a{cursor:pointer}b{cursor:url(https://x.ro/c.png) 9 9,auto;top:0}c{cursor:none}d{cursor:var(--c)}"), "a{cursor:pointer}b{top:0}c{}d{}");
        assert!(!make("<table width=600 style='cursor:url(https://x.ro/c.png),auto'>").resources.iter().any(|r| r.url.contains("c.png")));
    }

    #[test]
    fn resources_become_numbers() {
        let page = make("<img src='http://img.x.ro/a.png?x=1&amp;y=2#z'><img srcset='//x.ro/b.png 1x, https://x.ro/c.png 2x' src='https://img.x.ro/a.png?x=1&y=2'><td background=https://x.ro/d.png>\
            <style>a{background:url(https://x.ro/e.png)}@font-face{src:url(https://x.ro/f.woff2) format('woff2')}b{background:image-set('https://x.ro/g.png' 1x)}</style><link rel='x stylesheet' href='https://x.ro/h.css'>");
        let all: Vec<_> = page.resources.iter().map(|r| (r.url.as_str(), r.kind)).collect();
        use Kind::*;
        assert_eq!(all, [("https://img.x.ro/a.png?x=1&y=2", Image), ("https://x.ro/b.png", Image), ("https://x.ro/c.png", Image), ("https://x.ro/d.png", Image),
            ("https://x.ro/e.png", Image), ("https://x.ro/f.woff2", Font), ("https://x.ro/g.png", Image), ("https://x.ro/h.css", Style)]);
        assert!(page.html.contains("srcset=\"rm-mail:7/1 1x, rm-mail:7/2 2x\" src=\"rm-mail:7/0\""));
        assert!(!page.html.contains("x.ro"));
        // Imaginile primite în mesaj, oricum ar fi scris identificatorul.
        assert_eq!(body("<img src='CID:POZA%40x'><img src='cid:a%20b'><img src='cid:lipsa'>"), "<img src=\"rm-mail:7/c0\"><img src=\"rm-mail:7/c1\"><img>");
    }

    #[test]
    fn tracking_pixels_keep_their_place_but_load_nothing() {
        for pixel in ["width=1 height=1", "width=600 height=2", "style='display:none'", "style='width:1px'", "hidden"] {
            let page = make(&format!("<img src='https://x.ro/p.gif' {pixel}>"));
            assert!(page.resources.is_empty() && page.html.contains(NOTHING), "{pixel}");
        }
        // Varianta pentru telefon a unei imagini adevărate nu e un pixel.
        let swap = "<style>@media (max-width:600px){.m{display:block!important}}</style><img class=m width=300 style='display:none' src='https://x.ro/m.png'>";
        assert_eq!(make(swap).resources.len(), 1);
    }

    #[test]
    fn local_addresses_are_never_asked() {
        for url in ["https://127.0.0.1/a", "http://10.1.2.3/a", "https://172.20.0.1/", "https://192.168.1.1/x.png", "https://169.254.169.254/latest", "https://[::1]/", "https://[fe80::1]/",
            "https://[fc00::1]/a", "https://[::ffff:192.168.0.1]/a", "https://localhost/a", "https://imprimanta.local/a", "https://router/a", "https://x.internal/", "https://a@b.ro/x", "https://100.64.0.1/", "https://0.0.0.0/", "https://a.LOCAL./x"] {
            assert_eq!(remote(url), None, "{url}");
        }
        assert_eq!(remote("http://x.ro:80/a:80/b").as_deref(), Some("https://x.ro/a:80/b"));
        assert_eq!(remote("https://x.ro:8443/a").as_deref(), Some("https://x.ro:8443/a"));
        for ip in ["8.8.8.8", "172.32.0.1", "2a00:1450::1", "::ffff:8.8.8.8"] {
            assert!(public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["224.0.0.1", "255.255.255.255", "198.18.0.1", "ff02::1", "2001:db8::1", "64:ff9b::a00:1", "2002:c0a8:101::", "::"] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn letters_and_drawn_messages() {
        use Look::*;
        let gmail = "<div dir=ltr>Bună<div class=gmail_quote><blockquote style='margin:0 0 0 .8ex;border-left:1px solid rgb(204,204,204)'><div style='color:rgb(34,34,34);background-color:rgb(255,255,255)'>x</div></blockquote></div></div>";
        let word = "<html><head><style><!-- p.MsoNormal{margin:0cm;font-family:\"Calibri\",sans-serif} a:link{color:#0563C1} span.EmailStyle18{color:windowtext} @page WordSection1{size:612pt} --></style></head><body><div class=WordSection1><p class=MsoNormal>x</p><table border=1><tr><td width=200>y</table></div></body></html>";
        for (html, look) in [
            (gmail, Letter), (word, Letter), ("<p>x</p><img src='https://x.ro/semnatura.png' width=120>", Letter), ("<body bgcolor=white text='#000000'>x", Letter),
            ("<div style='background:#fff url()'>x</div>", Light), ("<body bgcolor='#f3f3f3'>x", Light), ("<table width=600><td>x</table>", Light), ("<div style='max-width:600px;margin:0 auto'>x</div>", Light),
            ("<style>.a{color:red}@media (max-width:600px){.a{color:blue}}</style>x", Light), ("<a href=https://x.ro style='background-color:#1155cc;color:#fff'>x</a>", Light),
            ("<style>@media (prefers-color-scheme: dark){a{b:c}}</style>x", Light), ("<style>@media (prefers-color-scheme: dark){body{background:#000!important;color:#fff}}</style>x", Dark), ("<meta name=color-scheme content='light dark'>x", Dark), ("<style>:root{color-scheme:light dark}</style>", Dark),
            ("<meta name=color-scheme content='light only'><table width=600>", Light), ("<style>:root{color-scheme:only light}</style><table width=600>", Light), ("<style>@media (prefers-color-scheme:light){a{b:c}}</style>", Light),
        ] {
            assert_eq!(super::look(html), look, "{html}");
        }
    }

    #[test]
    fn letters_take_the_reader_colours() {
        assert_eq!(body("<div style='font-family:arial,sans-serif;font-size:small;color:rgb(34,34,34);background-color:#ffffff'>x</div>"),
            "<div style=\"font-size:small;color:light-dark(#222222,#f3f3f5);background-color:transparent\">x</div>");
        assert_eq!(body("<pre style='font-family:Menlo,monospace'>x</pre>"), "<pre style=\"font-family:Menlo,monospace\">x</pre>");
        assert_eq!(body("<font color=red face=Arial>x</font>"), "<font style=\"color:light-dark(#ff0000,#ff1a1a);\">x</font>".replace("#ff1a1a", &both(ink_at_night([255, 0, 0]), None).replace("transparent", &format!("#{:02x}{:02x}{:02x}", ink_at_night([255, 0, 0])[0], ink_at_night([255, 0, 0])[1], ink_at_night([255, 0, 0])[2]))));
        // Orice culoare rămâne citeață pe fundalul întunecat.
        for r in (0..=255).step_by(51) {
            for g in (0..=255).step_by(51) {
                for b in (0..=255).step_by(51) {
                    let c = [r as u8, g as u8, b as u8];
                    assert!(contrast(ink_at_night(c), NIGHT) >= 4.5, "{c:?}");
                    assert!(paper_at_night(c).is_none_or(|p| contrast(p, NIGHT_INK) >= 4.5), "{c:?}");
                }
            }
        }
    }

    #[test]
    fn doctype_decides_the_mode() {
        let xhtml = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">";
        for (html, wanted) in [("<html>", Mode::Quirks), ("<!doctype html>", Mode::Standard), ("\u{FEFF} <!-- x --><!DOCTYPE HTML>", Mode::Standard), (xhtml, Mode::Almost),
            ("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">", Mode::Quirks), ("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.0 Transitional//EN\">", Mode::Quirks),
            ("<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\" \"x\">", Mode::Standard), ("<p>x<!doctype html>", Mode::Quirks)] {
            assert_eq!(mode(html), wanted, "{html}");
        }
    }

    #[test]
    fn forms_cannot_send_and_pictures_stay() {
        assert_eq!(body("<form action='https://x.ro' method=post><input type=hidden name=a value=b><input type=submit value=Da><input type=password name=p><button formaction='https://x.ro'>Nu</button></form>"),
            "<form><input type=\"button\" value=\"Da\"><input type=\"text\" readonly=\"\" name=\"p\"><button type=\"button\">Nu</button></form>");
        assert!(body("<input type=image src='https://x.ro/a.png' width=90>").starts_with("<img src=\"rm-mail:7/0\" width=\"90\""));
        assert!(body("<video poster='https://x.ro/p.png' width=300 src=x><p>vechi</p></video>").starts_with("<img src=\"rm-mail:7/0\" width=\"300\">"));
        assert!(body("<svg width=20 onload=alert(1)><path d='M0 0'/></svg>").starts_with("<img width=\"20\" src=\"data:image/svg+xml;base64,"));
        assert!(body("<img src=\"data:image/svg+xml;utf8,<svg xmlns='x'><rect/></svg>\">").contains("data:image/svg+xml,%3Csvg%20xmlns%3D%27x%27%3E"));
        assert_eq!(body("<a href='#jos'>x</a><a name=jos></a><a href='javascript:x'>y</a>"), "<a href=\"#jos\">x</a><a name=\"jos\"></a><a>y</a>");
    }

    #[test]
    fn a_sheet_from_the_internet_is_cleaned_too() {
        let (css, more) = sheet("@import 'https://x.ro/alt.css';@font-face{src:url(https://x.ro/a.woff2)}a{b:url(https://127.0.0.1/x)}", 7, 4, Look::Light);
        assert_eq!(css, "@font-face{src:url(\"rm-mail:7/4\")}a{b:none}");
        assert_eq!(more, [Resource { url: "https://x.ro/a.woff2".into(), kind: Kind::Font }]);
    }

    #[test]
    fn known_attacks_do_not_survive() {
        for attack in crate::rich::tests::attacks() {
            for around in ["{}", "<p>a{}b</p>", "<table><tr><td title=\"{}", "<style>{}", "<!-- {} -->{}", "<head>{}", "<table width=600><style>a{b:'{}", "<div style=\"{}\">"] {
                make(&around.replace("{}", attack));
            }
        }
        // Verificarea însăși trebuie să vadă un atac.
        for bad in ["<script>", "<p onclick=\"x\">", "<a href=\"javascript:x\">", "<img src=\"https://x.ro\">", "<style>a{b:url(\"https://x.ro\")}</style>", "<style>@import \"x\";</style>"] {
            let mut page = make("LOC");
            page.html = page.html.replace("LOC", bad);
            assert!(std::panic::catch_unwind(|| audit(&page)).is_err(), "{bad}");
        }
    }

    #[test]
    fn random_damage_never_breaks_it() {
        let seed = "<!doctype html><style>.a\\:b{color:red;background:url('https://x.ro/a.png') no-repeat}@media (width<=600px){a{position:fixed}}@import 'https://x.ro/a.css';</style>\
            <table width=600 bgcolor=#fee><tr><td style=\"font-family:'A B',serif;content:'\\201C'\"><a href=\"https://x.ro/?a=1&amp;b\">x</a><img srcset='https://x.ro/1 1x, cid:poza@x 2x'></td></tr></table><svg><path/></svg><input type=image src=//x.ro/a>";
        let rounds = std::env::var("RM_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(3_000);
        const BITS: [&str; 33] = ["<", ">", "\"", "'", "&", "/", "=", "\\", "/*", "*/", "<!--", "-->", "{", "}", "(", ")", ";", ":", "url(", "@import ", "</style>", "<style>", "\0", "\u{202E}", " ", "\n", "#", "\\3c ", "expression(", "ș", "@charset '';", "u}rl(https://x.ro/z)", "cursor:url(//x.ro/c),auto;"];
        let mut lfsr = 0xBEEF_u32;
        let mut random = |n: usize| {
            for _ in 0..8 {
                lfsr = (lfsr >> 1) ^ ((lfsr & 1).wrapping_neg() & 0xA300_0000);
            }
            lfsr as usize % n
        };
        for round in 0..rounds {
            let mut text: Vec<char> = seed.chars().collect();
            for _ in 0..1 + random(10) {
                let at = random(text.len());
                match random(3) {
                    0 => drop(text.remove(at)),
                    1 => drop(text.splice(at..at, BITS[random(BITS.len())].chars()).count()),
                    _ => {
                        let part: Vec<char> = text[at..(at + random(30)).min(text.len())].to_vec();
                        let to = random(text.len());
                        text.splice(to..to, part);
                    }
                }
            }
            let mut html: String = text.into_iter().collect();
            if round % 2 == 0 {
                html = html.replace("width=600", "").replace("bgcolor=#fee", "").replace("@media", "@x");
            }
            assert!(std::panic::catch_unwind(|| make(&html)).is_ok(), "{html:?}");
        }
    }

    #[test]
    fn hostile_input_stays_fast() {
        const MB: usize = 1 << 20;
        let mut cases = crate::rich::tests::hostile();
        let sheet = |one: &str| format!("<style>{}</style>", one.repeat(MB / one.len()));
        for (name, one) in [("css {", "a{b:c}"), ("css ident", "a"), ("css \\", "\\"), ("css expr", "expression("), ("css scheme", "color-scheme "), ("css dark", "(prefers-color-scheme:dark)"), ("css dark {", "@media (prefers-color-scheme:dark){a{color:#fff"), ("css '", "'"), ("css @import", "@import '"), ("css font", "font-family:x;"), ("css #", "#fff "), ("css image-set", "image-set('a' ")] {
            cases.push((name, sheet(one)));
        }
        for (name, html) in &cases {
            let started = Instant::now();
            let made = page(html, "x", 1, &[]);
            let took = started.elapsed();
            println!("{name}: {took:?} {}", made.html.len());
            assert!(took < Duration::from_secs(4), "{name}: {took:?}");
            assert!(made.html.len() < 12 * html.len() + 5_000, "{name}");
        }
    }

    /// Mesaje inventate, câte unul pentru fiecare fel de aspect.
    #[test]
    fn samples_are_recognised() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests-data/mail");
        let files = std::fs::read_dir(folder).expect("tests-data/mail");
        for file in files.flatten() {
            let name = file.file_name().into_string().unwrap();
            let page = make(&std::fs::read_to_string(file.path()).unwrap());
            let wanted = match &name[..2] {
                "05" | "25" | "49" | "53" | "56" => Look::Dark,
                "04" | "13" | "18" | "19" | "20" | "21" | "34" | "37" | "38" | "39" | "42" | "50" => Look::Letter,
                _ => Look::Light,
            };
            assert_eq!(page.look, wanted, "{name}");
        }
    }
}
