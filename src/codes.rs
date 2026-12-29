//! Codul de verificare dintr-un mesaj: cel de copiat la conectare sau la confirmarea unei adrese.
//! Se caută în toate limbile deodată, fiindcă un serviciu scrie în limba lui, nu în cea a sistemului.
//! La îndoială nu e niciun cod: un buton care copiază numărul comenzii e mai rău decât unul lipsă.

use std::cell::LazyCell;
use std::collections::HashMap;
use std::sync::LazyLock;

use crate::text::{fold, turns_text, unspaced};

/// Cât se citește: codul stă la început, iar un mesaj poate fi oricât de lung.
const LINES: usize = 150;
const LINE: usize = 600;
const TOTAL: usize = 20_000;
/// Cât se compară: un mesaj făcut anume nu are voie să țină aplicația pe loc.
const KEYS: usize = 12;
const CANDIDATES: usize = 200;
/// Un rând mai lung se citește pe bucăți care se suprapun, în octeți.
const PIECE: usize = 550;
const OVERLAP: usize = 150;
/// Un mesaj care vorbește de coduri în mai multe bucăți decât atât e făcut ca să țină programul pe loc.
const KEYED: usize = 200;
/// Câte rânduri după „coduri de rezervă” mai pot fi ale listei.
const SPARE: usize = 30;

/// Listele din `data/codes.txt`, după nume.
static LISTS: LazyLock<HashMap<&str, Vec<&str>>> = LazyLock::new(|| {
    let mut lists: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut name = "";
    for line in include_str!("../data/codes.txt").lines().filter(|line| !line.starts_with('#')) {
        if let Some(next) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            name = next;
            continue;
        }
        let list = lists.entry(name).or_default();
        if name.ends_with("-east") {
            list.extend(line.split(',').map(str::trim).filter(|part| !part.is_empty()));
        } else {
            list.extend(line.split_whitespace());
        }
    }
    lists
});

/// Începuturile dintr-o listă, după prima literă: listele sunt lungi, iar cuvintele multe.
static STEMS: LazyLock<HashMap<(&str, u8), Vec<&str>>> = LazyLock::new(|| {
    let mut stems: HashMap<(&str, u8), Vec<&str>> = HashMap::new();
    for (name, stem) in LISTS.iter().flat_map(|(name, list)| list.iter().map(|stem| (*name, *stem))) {
        stems.entry((name, stem.as_bytes()[0])).or_default().push(stem);
    }
    stems
});

fn list(name: &str) -> &'static [&'static str] {
    LISTS.get(name).map_or(&[], Vec::as_slice)
}

/// Un rând curățat: semnele așa cum sunt, aceleași fără semne și majuscule, și ce s-a găsit în ele.
struct Line {
    raw: Vec<char>,
    low: Vec<char>,
    words: Vec<(usize, usize)>,
    keys: Vec<Key>,
}

/// Unde se spune „cod” și dacă tot acolo se spune că e de verificare.
#[derive(Clone, Copy)]
struct Key {
    start: usize,
    end: usize,
    sure: bool,
}

/// Un număr pentru `Line::asks`.
#[derive(Clone, Copy)]
struct Number {
    /// Unde începe, cu tot cu „#”.
    at: usize,
    /// Cât un telefon.
    long: bool,
    /// Lung sau cu „#”: `find` nu îl ia în seamă.
    odd: bool,
    /// Un an sau o sumă rotundă: e cod doar după „:” sau „este”.
    plain: bool,
}

struct Candidate {
    value: String,
    first: usize,
    last: usize,
    start: usize,
    end: usize,
    digits: bool,
}

fn among(word: &str, name: &str) -> bool {
    list(name).contains(&word)
}

fn ends(word: &str, name: &str) -> bool {
    list(name).iter().any(|end| word.ends_with(end))
}

fn begins(word: &str, name: &str) -> bool {
    // Începuturile foarte scurte și cele cu „=” se potrivesc doar întregi.
    let stems = word.as_bytes().first().and_then(|first| STEMS.get(&(name, *first)));
    stems.into_iter().flatten().any(|stem| match stem.strip_suffix('=') {
        Some(whole) => word == whole,
        None if stem.chars().count() <= 3 => word == *stem,
        None => word.starts_with(stem),
    })
}

fn find_all(line: &[char], part: &str) -> Vec<(usize, usize)> {
    let part: Vec<char> = part.chars().map(fold).collect();
    (0..(line.len() + 1).saturating_sub(part.len())).filter(|at| line[*at..].starts_with(&part)).map(|at| (at, at + part.len())).collect()
}

/// Rândul are ceva din listă, una pentru limbile fără spații.
fn finds(line: &[char], name: &str) -> bool {
    line.iter().any(|c| east(*c)) && list(name).iter().any(|part| !find_all(line, part).is_empty())
}

/// Coreeana desparte cuvintele, dar lipește de ele terminații, deci tot pe bucăți se caută.
fn east(c: char) -> bool {
    unspaced(c) || matches!(c, '\u{AC00}'..='\u{D7AF}')
}

/// Fără adrese, semne nevăzute și felurile diferite de spații, liniuțe și cifre.
fn clean(line: &str) -> Vec<char> {
    let line = line.char_indices().nth(8 * LINE).map_or(line, |(end, _)| &line[..end]);
    let mut out: Vec<char> = Vec::new();
    for piece in line.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        let low = if word.contains(['.', ':']) { word.to_ascii_lowercase() } else { String::new() };
        let link = ["http://", "https://", "www.", "mailto:"].iter().filter_map(|mark| low.find(mark)).min();
        // O adresă de mail: ce e lipit de ea ține de ea.
        let kept = if word.contains('@') { "" } else { &word[..link.unwrap_or(word.len())] };
        out.extend(kept.chars());
        if kept.len() < word.len() {
            out.push(' ');
        }
        out.extend(piece[word.len()..].chars());
        if out.len() > LINE {
            break;
        }
    }
    out.retain(|c| !turns_text(*c) && !matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}' | '\u{AD}' | '\u{34F}' | '\u{61C}'));
    for c in &mut out {
        *c = match *c {
            '\u{FF10}'..='\u{FF19}' | '\u{FF21}'..='\u{FF3A}' | '\u{FF0D}' => char::from_u32(*c as u32 - 0xFEE0).unwrap_or(*c),
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            c if c.is_whitespace() => ' ',
            c => c,
        };
    }
    if out.len() > LINE {
        // Fără bucata tăiată la mijloc, care ar putea semăna cu un cod.
        out.truncate(LINE);
        while out.pop_if(|c| c.is_ascii_alphanumeric()).is_some() {}
    }
    out
}

impl Line {
    fn new(text: &str) -> Self {
        let raw = clean(text);
        let low: Vec<char> = raw.iter().map(|c| fold(*c)).collect();
        let mut words = Vec::new();
        let mut start = 0;
        for i in 0..=low.len() {
            let inside = i < low.len() && low[i].is_alphanumeric();
            let same = inside && i > start && east(low[i]) == east(low[i - 1]);
            if i > start && !same {
                words.push((start, i));
                start = i;
            }
            if !inside {
                start = i + 1;
            }
        }
        let mut line = Self { raw, low, words, keys: Vec::new() };
        line.keys = line.find_keys();
        line
    }

    fn word(&self, n: usize) -> String {
        self.words.get(n).map(|(start, end)| self.low[*start..*end].iter().collect()).unwrap_or_default()
    }

    /// Cuvântul, întreg sau împreună cu cel legat de el prin liniuță: „one-time”, „sign in”.
    fn is(&self, n: usize, name: &str) -> bool {
        let word = self.word(n);
        begins(&word, name) || begins(&format!("{word}-{}", self.word(n + 1)), name)
    }

    fn near(&self, n: usize, before: usize, after: usize, name: &str) -> bool {
        // „E-post” înseamnă mail, nu poștă.
        let mail = |i: usize| name == "other" && i > 0 && self.word(i - 1) == "e" && self.low[self.words[i].0 - 1] == '-';
        (n.saturating_sub(before)..=n + after).any(|i| i != n && i < self.words.len() && self.is(i, name) && !mail(i))
    }

    fn find_keys(&self) -> Vec<Key> {
        let mut keys = Vec::new();
        for (n, (start, end)) in self.words.iter().copied().enumerate() {
            if keys.len() == KEYS {
                break;
            }
            let word = self.word(n);
            let code = among(&word, "code");
            let compound = !code && word.chars().count() > 5 && ends(&word, "ends") && !among(&word, "other-ends");
            let tan = self.raw[start..end] == ['T', 'A', 'N'];
            if compound || tan || code {
                let named = word == "otp" || tan || (compound && begins(&word, "proves"));
                let sure = named || self.near(n, 5, 4, "proves");
                if self.near(n, 2, 2, "other") && !named || self.joins(n) {
                    continue;
                }
                keys.push(Key { start, end, sure });
            } else if (begins(&word, "password") && (self.near(n, 4, 5, "once") || self.near(n, 1, 2, "password-proves"))) || (begins(&word, "once") && ends(&word, "password-ends")) {
                keys.push(Key { start, end, sure: true });
            }
        }
        if self.low.iter().any(|c| east(*c)) {
            let other: Vec<_> = list("other-east").iter().flat_map(|part| find_all(&self.low, part)).collect();
            let free = |at: &(usize, usize)| !other.iter().any(|(start, end)| at.0 < *end && at.1 > *start);
            for (name, sure) in [("code-east", true), ("plain-east", false)] {
                for (start, end) in list(name).iter().flat_map(|part| find_all(&self.low, part)).filter(free) {
                    let around = &self.low[start.saturating_sub(8)..start];
                    let sure = sure || finds(around, "proves-east");
                    keys.push(Key { start, end, sure });
                }
            }
        }
        keys.truncate(KEYS);
        keys
    }

    /// „Meeting ID: 874 5512 0934 Passcode: 551203”: codul lipit de numărul unei întâlniri e al ei.
    fn joins(&self, n: usize) -> bool {
        let number = |i: &usize| self.raw[self.words[*i].0..self.words[*i].1].iter().all(char::is_ascii_digit);
        let long = |run: &[usize]| run.iter().map(|i| self.words[*i].1 - self.words[*i].0).sum::<usize>() >= 9;
        // Între ele poate fi un cuvânt: „access code”.
        let end = if n > 0 && !number(&(n - 1)) { n - 1 } else { n };
        let before: Vec<usize> = (0..end).rev().take_while(number).collect();
        let after: Vec<usize> = (n + 1..self.words.len()).take_while(number).collect();
        let first = before.last().map_or(n, |first| *first);
        (long(&before) || long(&after)) && self.near(first, 4, 0, "meetings")
    }

    /// Rândul are numărul unei întâlniri.
    fn meets(&self) -> bool {
        self.low.iter().filter(|c| c.is_ascii_digit()).count() >= 6 && (0..self.words.len()).any(|n| self.is(n, "meetings"))
    }

    /// Cuvântul e un „cod” de rezervă sau de recuperare, la singular sau la plural.
    fn is_spare(&self, n: usize) -> bool {
        let word = self.word(n);
        let code = ["code", "codes"].iter().any(|name| among(&word, name)) || ["ends", "codes-ends"].iter().any(|name| ends(&word, name));
        let strange = |i: usize| i != n && self.is(i, "other") && !self.is(i, "spare");
        code && (begins(&word, "spare") || self.near(n, 2, 3, "spare")) && !(n.saturating_sub(1)..=n + 1).any(strange)
    }

    fn names_spares(&self) -> bool {
        (0..self.words.len()).any(|n| self.is_spare(n)) || finds(&self.low, "spare-east")
    }

    /// Cât cântăresc codurile de rezervă de pe rând, cele din două bucăți dublu. Printre alte cuvinte contează doar pe
    /// rândul care le numește, iar dacă le numește subiectul, și unde sunt cel puțin două la fel.
    fn spares(&self, named: bool, subject: bool) -> usize {
        let mut shapes: Vec<(usize, usize)> = Vec::new();
        let mut group = (0, 0);
        let mut words = false;
        for chunk in self.raw.split(|c| matches!(c, ' ' | ',' | ';' | '|')).chain([&[][..]]) {
            let chunk = chunk.iter().collect::<String>();
            let chunk = chunk.trim_matches(|c: char| !c.is_alphanumeric());
            let parts: Vec<&str> = chunk.split('-').collect();
            let width = parts[0].len();
            let digits = !chunk.is_empty() && chunk.bytes().all(|c| c.is_ascii_digit());
            // „4829 1033” e un singur cod.
            if digits && (3..=5).contains(&width) && (group.0 == 0 || group.0 == width) {
                group = (width, group.1 + 1);
                continue;
            }
            shapes.extend(vec![(group.0, 2); group.1 / 2]);
            group = (0, 0);
            let code = chunk.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') && chunk.bytes().any(|c| c.is_ascii_digit());
            match parts.len() {
                2.. if code && (3..=8).contains(&width) && parts.iter().all(|part| part.len() == width) => shapes.push((width, 2)),
                1 if code && (6..=12).contains(&width) => shapes.push((width, 1)),
                // Numărul din fața rândului.
                1 if chunk.is_empty() || (digits && width <= 2) => {}
                _ => words = true,
            }
        }
        let twins = || shapes.iter().enumerate().any(|(n, shape)| shapes[..n].contains(shape));
        if !words || named || subject && twins() { shapes.iter().map(|(_, parts)| parts).sum() } else { 0 }
    }

    /// Un număr stă chiar lângă un cuvânt care cere un cod: ce nu prinde `find`, fiindcă e prea lung, are „#” în față sau
    /// nu i se spune „cod de verificare”. `above`: rândul dinainte, pentru un număr singur pe rândul lui. `coded`: subiectul
    /// vorbește de un cod, iar mesajul nu e despre cumpărături.
    fn shows(&self, above: Option<&Line>, coded: &dyn Fn() -> bool, shopping: &dyn Fn() -> bool) -> bool {
        let mut n = 0;
        while n < self.words.len() {
            let (first, (start, mut end)) = (n, self.words[n]);
            let digits = |(start, end): (usize, usize)| self.raw[start..end].iter().all(char::is_ascii_digit);
            n += 1;
            if !digits((start, end)) {
                continue;
            }
            // „482 913” și „4829-1337” sunt un singur număr.
            let width = end - start;
            while let Some(next) = self.words.get(n).filter(|next| digits(**next) && next.1 - next.0 == width && next.0 == end + 1 && matches!(self.low[end], ' ' | '-')) {
                (end, n) = (next.1, n + 1);
            }
            // „0740 123 456” e un telefon.
            if self.raw[start] == '0' && self.words.get(n).is_some_and(|next| digits(*next) && next.0 == end + 1 && next.1 - next.0 > 2 && self.low[end] == ' ') {
                continue;
            }
            let from = start - usize::from(start > 0 && self.low[start - 1] == '#');
            // „PIN: 482 917 365#” se tastează la telefon, ca să intri într-o întâlnire.
            if !(4..=12).contains(&(width * (n - first))) || self.glued(from, end) || self.low.get(end) == Some(&'#') {
                continue;
            }
            let number = Number {
                at: from,
                long: width * (n - first) > 8,
                odd: width * (n - first) > 8 || from < start,
                plain: n - first == 1 && width == 4 && (self.raw[start + 2..end] == ['0', '0'] || matches!(self.raw[start..start + 2], ['1', '9'] | ['2', '0'])),
            };
            let by = if first > 0 { self.asks(first, number, coded, shopping) } else {
                self.others(start, end) == 0 && above.is_some_and(|line| line.asks(line.words.len(), Number { at: line.low.len(), plain: false, ..number }, coded, shopping))
            };
            if by {
                return true;
            }
        }
        false
    }

    /// Primele `n` cuvinte de pe rând, cele dinaintea numărului, cer un cod.
    fn asks(&self, n: usize, number: Number, coded: &dyn Fn() -> bool, shopping: &dyn Fn() -> bool) -> bool {
        let Number { at, long, odd, plain } = number;
        if n == 0 {
            return false;
        }
        let last = self.word(n - 1);
        let sign = self.low[..at].iter().rev().find(|c| c.is_alphanumeric() || matches!(c, ':' | '：'));
        let told = matches!(sign, Some(':' | '：')) || among(&last, "is");
        if plain && !told {
            return false;
        }
        // „Codul de verificare pentru comanda ta este 482913”: contează cum i se spune, nu ce mai e între ele.
        let said = |key: &Key| {
            key.end <= at && at - key.end < 100 && (key.sure || coded()) && !self.low[key.end..at].contains(&',') && !self.stops(key.end, at)
        };
        if !long && (told || among(&last, "code")) && self.keys.iter().any(said) {
            return true;
        }
        if self.counts_something(at) {
            return false;
        }
        // Cel mult atâtea cuvinte înapoi, în aceeași propoziție.
        let named = |reach: usize, test: &dyn Fn(usize) -> bool| (n.saturating_sub(reach)..n).any(|i| test(i) && !self.stops(self.words[i].1, at));
        let sure = |i: usize| self.is_spare(i) || odd && self.keys.iter().any(|key| key.sure && (self.words[i].0..self.words[i].1).contains(&key.start));
        // „mTAN”, „pushTAN”: aprobă o plată.
        let tan = |i: usize| match self.raw[self.words[i].0..self.words[i].1] {
            [.., before, 'T', 'A', 'N'] => before.is_lowercase(),
            ref whole => *whole == ['T', 'A', 'N'],
        };
        if named(if told { 5 } else { 1 }, &sure) || !long && named(n, &tan) {
            return true;
        }
        // „Scrie 482913 ca să te conectezi”, „Enter the code 4829-1337”, „PIN: 4829”.
        let why = || (n..self.words.len().min(n + 12)).find(|i| self.is(*i, "proves")).is_some_and(|i| !self.stops(at, self.words[i].0));
        let enter = begins(&last, "enter") && (self.near(n - 1, 5, 5, "proves") || why())
            || (among(&last, "code") || begins(&last, "password")) && self.near(n - 1, 3, 0, "enter");
        let pin = || told && named(4, &|i| ["pin", "2fa"].contains(&self.word(i).as_str()));
        !long && (enter || pin()) && !shopping()
    }

    /// Vorbește de cumpărături.
    fn shopping(&self) -> bool {
        self.low.contains(&'%') || (0..self.words.len()).any(|n| self.is(n, "shopping"))
    }

    /// Câte cuvinte sunt între două locuri; semnele fără spații contează pe jumătate.
    fn gap(&self, from: usize, to: usize) -> i32 {
        let eastern = self.low[from.min(to)..to].iter().filter(|c| east(**c)).count();
        let words = self.words.iter().filter(|(start, end)| *start >= from && *end <= to && !east(self.low[*start])).count();
        (words + eastern / 2) as i32
    }

    /// O propoziție se termină între două locuri. Punctul unei prescurtări, ca „dvs.”, nu termină nimic.
    fn stops(&self, from: usize, to: usize) -> bool {
        let short = |i: usize| self.words.iter().any(|(start, end)| {
            *end == i && end - start <= 4 && self.low[*start..*end].iter().all(|c| c.is_ascii_lowercase() && !"aeiouy".contains(*c))
        });
        let next = |i: usize| self.raw[i + 1..].iter().find(|c| **c != ' ');
        (from..to).any(|i| {
            matches!(self.low[i], '。' | '！' | '!' | '?' | '？')
                || (self.low[i] == '.' && self.low.get(i + 1).is_none_or(|c| *c == ' ') && !next(i).is_some_and(|c| c.is_lowercase()) && !short(i))
        })
    }

    /// Cuvintele dinaintea unui loc, de la ultimul „cod” încoace, spun că numărul e altceva.
    fn counts_something(&self, at: usize) -> bool {
        let from = self.keys.iter().filter(|key| key.end <= at).map(|key| key.end).max().unwrap_or(0);
        let from = self.low[..at].iter().rposition(|c| *c == ',').map_or(from, |comma| from.max(comma));
        let last = self.words.iter().rposition(|(_, end)| *end <= at);
        let words = last.is_some_and(|last| (last.saturating_sub(3)..=last).any(|n| {
            self.words[n].0 >= from && self.is(n, "numbers") && (n == last || from == 0 || !self.is(n, "accounts"))
        }));
        let around = &self.low[from.max(at.saturating_sub(12))..at];
        words || finds(around, "numbers-east")
    }

    /// Semnele lipite de un șir de cifre arată că e o sumă, o oră, un telefon sau o bucată din altceva.
    fn glued(&self, start: usize, end: usize) -> bool {
        let at = |i: Option<usize>| i.and_then(|i| self.low.get(i)).copied().unwrap_or(' ');
        let (before, earlier) = (at(start.checked_sub(1)), at(start.checked_sub(2)));
        let (after, later) = (at(Some(end)), at(Some(end + 1)));
        let money = |c: char| matches!(c, '$' | '€' | '£' | '¥' | '₺' | '₴' | '₽' | '₩' | '¢' | '元' | '円' | '원');
        let counter = |c: char| matches!(c, '번' | '行' | '件' | '条' | '個' | '개' | '年' | '月' | '日');
        let masked = matches!(before, '*' | '•' | '·' | '…' | 'x') && earlier == before && at(Some(end)) != before;
        let word = |n: Option<usize>| n.map(|n| self.word(n)).unwrap_or_default();
        let index = self.words.iter().position(|(from, _)| *from >= end);
        let previous = self.words.iter().rposition(|(_, to)| *to <= start);
        matches!(before, '/' | '\\' | '=' | '@' | '#' | '+' | '_' | '&' | '%' | '№' | '©' | '-')
            || (matches!(before, '.' | ',') && earlier.is_ascii_alphanumeric()) || (before == ':' && earlier.is_ascii_digit())
            || (before == '第' || (before == ' ' && earlier == '第')) || counter(after) || (after == ' ' && counter(later))
            || matches!(after, '/' | '\\' | '=' | '@' | '_' | '&' | '%' | '-')
            || (matches!(after, '.' | ',' | ':' | '\'') && later.is_ascii_digit() && !(after == ',' && at(Some(end + 2)) != ' ' && east(at(Some(end + 2)))))
            // „contract 2027.pdf”
            || (after == '.' && self.raw.get(end + 1).is_some_and(char::is_ascii_lowercase))
            || (before == ' ' && (money(earlier) || matches!(earlier, '+' | '#' | '©'))) || (after == ' ' && (money(later) || later == '%'))
            || money(before) || money(after) || masked
            || among(&word(index), "money") || among(&word(previous), "money")
            // „1500 lines of code”, „4300 de linii”; „482913 Users…” poate fi începutul altui rând.
            || (after == ' ' && self.raw.get(end + 1).is_some_and(|c| c.is_lowercase()) && (among(&word(index), "counted")
                || word(index) == "de" && among(&word(index.map(|n| n + 1)), "counted")))
    }

    /// Șirurile care pot fi un cod, fără să se știe încă dacă sunt.
    fn candidates(&self, row: usize) -> Vec<Candidate> {
        // Bucățile legate prin liniuță, fiecare cu locul ei.
        let mut chunks: Vec<Vec<(usize, usize)>> = Vec::new();
        for (start, end) in self.words.iter().copied() {
            let joined = start > 0 && self.low[start - 1] == '-' && chunks.last().and_then(|c| c.last()).is_some_and(|(_, to)| *to + 1 == start);
            match chunks.last_mut() {
                Some(chunk) if joined => chunk.push((start, end)),
                _ => chunks.push(vec![(start, end)]),
            }
        }
        let digits = |(start, end): (usize, usize)| self.raw[start..end].iter().all(char::is_ascii_digit);
        let text = |(start, end): (usize, usize)| self.raw[start..end].iter().collect::<String>();
        let mut found = Vec::new();
        let mut add = |value: String, start: usize, end: usize, digits: bool| found.push(Candidate { value, first: row, last: row, start, end, digits });
        let mut n = 0;
        while n < chunks.len() {
            let mut run = chunks[n].clone();
            n += 1;
            if run.iter().all(|part| digits(*part)) {
                // „482 913” e un cod, „0740 123 456” un telefon: grupurile unui cod sunt egale.
                while let Some(next) = chunks.get(n).filter(|next| next.iter().all(|part| digits(*part))) {
                    let between = &self.raw[run[run.len() - 1].1..next[0].0];
                    let single = run.iter().chain(next).all(|(start, end)| end - start == 1);
                    let space = between == [' '] || (between.len() <= 4 && between.iter().filter(|c| **c != ' ').all(|c| *c == '-' || (single && *c == '|')));
                    if !space {
                        break;
                    }
                    run.extend(next);
                    n += 1;
                }
                let width = run[0].1 - run[0].0;
                let total: usize = run.iter().map(|(start, end)| end - start).sum();
                let even = run.iter().all(|(start, end)| end - start == width);
                if even && (4..=8).contains(&total) && (run.len() == 1 || width != 2 || total == 6) {
                    add(run.iter().map(|part| text(*part)).collect(), run[0].0, run[run.len() - 1].1, true);
                }
                continue;
            }
            let ascii = |part: &(usize, usize)| self.raw[part.0..part.1].iter().all(char::is_ascii_alphanumeric);
            if !run.iter().all(ascii) {
                continue;
            }
            let (start, end) = (run[0].0, run[run.len() - 1].1);
            let whole: String = self.raw[start..end].iter().collect();
            let has = |test: fn(&char) -> bool| self.raw[start..end].iter().any(test);
            let capitals = !has(char::is_ascii_lowercase);
            let mixed = has(char::is_ascii_digit) && has(char::is_ascii_alphabetic);
            match run[..] {
                [_] if mixed && (5..=10).contains(&(end - start)) => add(whole, start, end, false),
                // Doar litere: „VERIFICA” poate fi un buton, dar un cod nu are vocale.
                [_] if capitals && (5..=10).contains(&(end - start)) && !has(|c| "AEIOUY".contains(*c)) => add(whole, start, end, false),
                // „G-482913”: litera spune doar de la cine e.
                [mark, number] if mark.1 - mark.0 == 1 && digits(number) && (4..=8).contains(&(number.1 - number.0)) => add(text(number), start, end, true),
                // „TX4-9QL-M27” poate fi și numărul unei cereri, deci doar lângă un cod sigur de verificare.
                _ if capitals && mixed && (2..=4).contains(&run.len()) && run.iter().all(|(start, end)| end - start <= 6)
                    && (6..=16).contains(&run.iter().map(|(start, end)| end - start).sum::<usize>())
                    && self.keys.iter().any(|key| key.sure) => add(whole, start, end, false),
                [a, b] if capitals && a.1 - a.0 == b.1 - b.0 && (3..=5).contains(&(a.1 - a.0)) => add(whole, start, end, false),
                _ => {}
            }
        }
        found.retain(|c: &Candidate| !self.glued(c.start, c.end));
        found
    }

    /// Ce mai e pe rând în afară de zona dată, în cuvinte.
    fn others(&self, start: usize, end: usize) -> usize {
        self.words.iter().filter(|(from, to)| *to <= start || *from >= end).count()
    }
}

/// Codul de verificare din mesaj, gata de lipit, dacă e unul și e limpede care.
pub fn find(subject: &str, text: &str) -> Option<String> {
    let mut left = TOTAL;
    let rows = std::iter::once(subject).chain(text.lines().filter(|line| !line.trim().is_empty()).take(LINES)).take_while(|row| {
        let some = left > 0;
        left = left.saturating_sub(row.len().min(LINE));
        some
    });
    let lines: Vec<Line> = rows.enumerate().map(|(n, row)| Line::new(if n == 0 { row } else { row.trim() })).collect();
    best(&lines, false)
}

/// Mesajul nu se dă unui program de AI. Aici un cod scăpat e mai rău decât unul în plus: se citește tot
/// textul, și cel citat, iar codurile de rezervă se pun și ele. `text`: exact ce s-ar da mai departe.
pub fn hides(subject: &str, from_name: &str, text: &str) -> bool {
    let mut lines = vec![Line::new(&readable(subject))];
    // Numele la sfârșit, ca să nu despartă subiectul de text.
    for row in text.lines().chain([from_name]) {
        let row = readable(row);
        let row = row.trim_start_matches(|c: char| c == '>' || c.is_whitespace()).trim_end();
        pieces(row, |piece| lines.push(Line::new(piece)));
    }
    let shopping = LazyCell::new(|| lines.iter().any(Line::shopping));
    let coded = || !lines[0].keys.is_empty() && !*shopping;
    let meets = |n: usize| n > 1 && lines[n - 1].meets();
    if (0..lines.len()).any(|n| !meets(n) && lines[n].shows(n.checked_sub(1).map(|n| &lines[n]), &coded, &|| *shopping)) {
        return true;
    }
    // Subiectul stă pe rând în fața fiecărei bucăți; ele se suprapun, ca un cod să nu fie rupt de ce spune despre el.
    let (mut from, mut keyed) = (0, 0);
    loop {
        let to = lines.len().min(from + 1 + LINES);
        let part = &lines[from..to];
        let codes = part.iter().any(|line| !line.keys.is_empty());
        keyed += usize::from(codes);
        if keyed > KEYED || codes && best(part, true).is_some() || spare(part) {
            return true;
        }
        if to == lines.len() {
            return false;
        }
        lines.swap(from, from + LINES / 2);
        from += LINES / 2;
    }
}

/// Fără `[link: site]`, pus de `ai::words` în locul adreselor: lângă un cod ar părea alte cuvinte. Cifrele arabe
/// și cele persane devin ale noastre.
fn readable(row: &str) -> String {
    let row: String = row.chars().map(|c| if let '\u{660}'..='\u{669}' | '\u{6F0}'..='\u{6F9}' = c { char::from(b'0' + (c as u8 & 15)) } else { c }).collect();
    let mut parts = row.split("[link:");
    let start = parts.next().unwrap_or_default().to_owned();
    parts.fold(start, |text, part| text + " " + part.split_once(']').map_or(part, |(_, rest)| rest)).replace("( )", "")
}

/// Bucățile unui rând, tăiate la spații. Un cuvânt oricât de lung rămâne întreg: e o adresă.
fn pieces(row: &str, mut each: impl FnMut(&str)) {
    let mut rest = row;
    while rest.len() > PIECE {
        let end = rest.floor_char_boundary(PIECE);
        let space = |to: usize| rest[..to].rfind(char::is_whitespace).filter(|at| *at > 0);
        let (cut, next) = match space(end) {
            Some(cut) => (cut, space(rest.floor_char_boundary(cut.saturating_sub(OVERLAP))).unwrap_or(cut)),
            None if rest[..end].contains(east) => (end, rest.floor_char_boundary(end - OVERLAP)),
            None => {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                (end, end)
            }
        };
        each(&rest[..cut]);
        rest = rest[next..].trim_start();
    }
    if !rest.is_empty() {
        each(rest);
    }
}

/// O listă de coduri de rezervă, sau unul singur lung, după un rând care spune asta.
fn spare(lines: &[Line]) -> bool {
    // Subiectul spune ce e în tot mesajul.
    let subject = lines[0].names_spares();
    let (mut near, mut total) = (0, 0);
    for line in lines {
        let named = line.names_spares();
        near = if named || subject { SPARE } else { usize::saturating_sub(near, 1) };
        total = if near == 0 { 0 } else { total + line.spares(named, subject) };
        if total >= 2 {
            return true;
        }
    }
    false
}

/// Ce e în rânduri, primul fiind subiectul. `wide`: și când sunt mai multe coduri.
fn best(lines: &[Line], wide: bool) -> Option<String> {
    let sure = lines.iter().any(|line| line.keys.iter().any(|key| key.sure));
    let about = |line: &Line| {
        (0..line.words.len()).any(|n| line.is(n, "proves") || line.is(n, "about")) || ["proves-east", "about-east"].iter().any(|name| finds(&line.low, name))
    };
    let keyed = lines.iter().any(|line| !line.keys.is_empty());
    if !keyed || !(sure || !lines.iter().any(Line::shopping)) {
        return None;
    }
    let mut candidates: Vec<Candidate> = lines.iter().enumerate().flat_map(|(n, line)| line.candidates(n)).take(CANDIDATES).collect();
    candidates.extend(stacked(lines));
    // Un număr singur pe rând, chiar sub cel care spune „cod”, nu mai are nevoie de altă dovadă.
    let shown = |c: &Candidate| c.digits && c.first > 0 && lines[c.first].others(c.start, c.end) == 0 && !lines[c.first - 1].keys.is_empty();
    if !(sure || lines.iter().any(about) || candidates.iter().any(shown)) {
        return None;
    }
    let mut scored: Vec<(i32, bool, &Candidate)> = candidates
        .iter()
        .map(|c| (score(lines, c, sure), lines[c.first].others(c.start, c.end) == 0, c))
        .filter(|(points, _, c)| *points >= if c.digits { 4 } else { 5 })
        .collect();
    // O listă de coduri de rezervă: niciunul nu e „codul”.
    let mut alone: Vec<&str> = scored.iter().filter(|(_, alone, c)| *alone && c.first > 0).map(|(.., c)| c.value.as_str()).collect();
    alone.sort_unstable();
    alone.dedup();
    if alone.len() >= 3 && !wide {
        return None;
    }
    let again = |c: &Candidate| candidates.iter().filter(|other| other.value == c.value).count() > 1;
    scored.iter_mut().for_each(|(points, _, c)| *points += if again(c) { 2 } else { 0 });
    scored.iter().rev().max_by_key(|(points, ..)| *points).map(|(.., c)| c.value.clone())
}

/// Cifrele puse câte una pe rând, cum ies căsuțele dintr-un tabel.
fn stacked(lines: &[Line]) -> Vec<Candidate> {
    let mut found = Vec::new();
    let digit = |line: &Line| match line.words[..] {
        [(start, end)] if end - start == 1 && line.raw[start].is_ascii_digit() && line.raw.len() <= 3 => Some(line.raw[start]),
        _ => None,
    };
    let mut n = 1;
    while n < lines.len() {
        let value: String = lines[n..].iter().map_while(digit).collect();
        let count = value.len();
        if (4..=8).contains(&count) {
            found.push(Candidate { value, first: n, last: n + count - 1, start: 0, end: lines[n].raw.len(), digits: true });
        }
        n += count.max(1);
    }
    found
}

/// Cât de strâns e legat un șir de un „cod” pomenit în mesaj.
fn score(lines: &[Line], c: &Candidate, sure: bool) -> i32 {
    let line = &lines[c.first];
    let has = |name: &str| (0..line.words.len()).any(|n| line.is(n, name));
    let paid = has("done") && has("authorized");
    // Un cod de reducere lângă cel de verificare, fiecare pe rândul lui.
    let bargain = c.first > 0 && !line.keys.is_empty() && !line.keys.iter().any(|key| key.sure) && (line.low.contains(&'%') || has("shopping"));
    if line.counts_something(c.start) || paid || bargain || line.raw.first() == Some(&'>') || finds(&line.low, "bills-east") {
        return 0;
    }
    if c.first > 1 && lines[c.first - 1].meets() {
        return 0;
    }
    // „Codul tău se oprește la 3108”: fără nicio verificare pomenită, numărul trebuie să fie lipit de „cod”.
    let far = |gap: i32| gap + if !sure && gap > 2 { 2 } else { 0 };
    let mut best = 0;
    for key in &line.keys {
        let extra = i32::from(key.sure);
        if key.end <= c.start {
            // După două puncte sau după „este” vine codul, oricât s-ar fi spus între timp despre el.
            let last = line.words.iter().rposition(|(_, end)| *end <= c.start).filter(|n| line.words[*n].0 >= key.end);
            let told = line.low[..c.start].iter().rev().find(|c| **c != ' ') == Some(&':') || last.is_some_and(|n| among(&line.word(n), "is"));
            let stop = if !line.stops(key.end, c.start) { 0 } else if told { 3 } else { 5 };
            let gap = line.gap(key.end, c.start);
            best = best.max(10 + extra - if told { gap.min(3) } else { far(gap) } - stop);
        } else if key.start >= c.end {
            let stop = if line.stops(c.end, key.start) || line.low[c.end..key.start].contains(&':') { 4 } else { 0 };
            let gap = line.gap(c.end, key.start);
            best = best.max(9 + extra - far(gap) - stop);
            if line.words.iter().position(|(start, _)| *start == key.start).is_some_and(|n| line.near(n, 0, 3, "expiry")) {
                best = best.max(8 - gap);
            }
        }
    }
    let others = line.others(c.start, c.end);
    // Un cuvânt pus înainte, ca „Telefon:”, spune ce e numărul; unul de după poate fi un buton.
    let first = line.words.first().is_none_or(|(start, _)| *start >= c.start);
    if others <= 2 && first && c.first > 0 {
        let less = 2 * others as i32;
        let above = &lines[..c.first];
        if above.last().is_some_and(|line| line.keys.is_empty() && line.counts_something(line.low.len())) {
            return 0;
        }
        for (back, line) in above.iter().rev().enumerate().take(5) {
            if let Some(key) = line.keys.last() {
                best = best.max(9 + i32::from(key.sure) - back as i32 - less);
            }
        }
        for (on, line) in lines[c.last + 1..].iter().enumerate().take(3) {
            if others == 0 && !line.keys.is_empty() {
                best = best.max(6 - on as i32);
            }
        }
        // Subiectul spune ce e, iar numărul stă singur undeva în mesaj.
        if sure && others == 0 {
            best = best.max(5);
        }
    }
    if c.first == 0 && sure && others <= 6 {
        best = best.max(4);
    }
    let year = c.digits && c.value.len() == 4 && matches!(c.value.as_bytes(), [b'1', b'9', ..] | [b'2', b'0', ..]);
    best - if year { 4 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(subject: &str, text: &str) -> String {
        find(subject, text).unwrap_or_default()
    }

    #[test]
    fn the_code_is_ready_to_paste() {
        assert_eq!(code("482913 este codul tău de verificare", ""), "482913");
        assert_eq!(code("Autentificare", "Codul tău de verificare este:\n\n482 913\n\nExpiră în 10 minute."), "482913");
        assert_eq!(code("Sign in", "Your verification code: 123-456. Never share it."), "123456");
        assert_eq!(code("Sign in", "G-482913 is your verification code."), "482913");
        assert_eq!(code("Sign in", "Enter this security code:\n4\n8\n2\n9\n1\n3\nIt expires in 5 minutes"), "482913");
        assert_eq!(code("Sign in", "Your login code\n7KQ-M2X"), "7KQ-M2X");
        assert_eq!(code("ログイン", "認証コード：４８２９１３"), "482913");
        assert_eq!(code("登录验证", "您的验证码是482913，5分钟内有效。"), "482913");
        // Prescurtarea nu încheie propoziția.
        assert_eq!(code("Cont", "Codul dvs. de unică folosință este 1583022"), "1583022");
        assert_eq!(code("Sign in", "Your verification code for your account is 482913"), "482913");
        assert_eq!(code("Sign in", "Dear customer, 482913 is the code to verify your card."), "482913");
        // Semne nevăzute, puse între cifre ca să nu se rupă rândul.
        assert_eq!(code("Sign in", "Your verification code is 482\u{2060}\u{200b}913"), "482913");
    }

    #[test]
    fn other_numbers_are_left_alone() {
        for (subject, text) in [
            ("Comanda 482913", "Comanda ta 482913 a plecat. Codul de reducere VARA20 e valabil până luni."),
            ("Codul de verificare", "Nu îți cerem niciodată codul de verificare. Sună la 0740 123 456."),
            ("Verificarea în doi pași e pornită", "De acum trimitem un cod de verificare la numărul care se termină în 4821.\n© 2026"),
            ("Coduri de rezervă", "Coduri de verificare de rezervă:\n48291357\n19283746\n56473829"),
            ("Codul tău", "M-am uitat pe codul tău: se oprește la linia 3108."),
            ("Resetează parola", "Apasă aici: https://x.example/reset?code=482913"),
            ("Your verification code", "Open the app to see it. Questions? support482913@x.example"),
            ("Your verification code", "Your account number is 482913."),
            ("Confirmare comandă #5512345", "Mulțumim!\nCodul de urmărire: 88120345"),
            ("Confirmation de commande", "Merci !\nVotre code de suivi : 88120345"),
            ("Confirmación de pedido", "Código de seguimiento: 88120345"),
            ("Order confirmation", "Order code: 5512353\nThank you!"),
            ("Tranzacție aprobată", "Tranzacție aprobată, 120,00 lei. Cod autorizare 002917"),
            ("Re: codul", "Mersi, a mers.\n> Codul tău de verificare este 482913"),
            ("", ""),
        ] {
            assert_eq!(code(subject, text), "", "{subject} / {text}");
        }
    }

    /// Mesaje inventate, scrise fără să se știe cum se caută, în toate limbile aplicației.
    #[test]
    fn mail_in_every_language() {
        let mails: serde_json::Value = serde_json::from_str(include_str!("../tests-data/codes.json")).unwrap();
        let mails = mails.as_array().unwrap();
        let (mut missed, mut wrong) = (Vec::new(), Vec::new());
        for mail in mails {
            let part = |name: &str| mail[name].as_str().unwrap_or_default();
            let found = code(part("subject"), part("text"));
            if found != part("code") {
                let list = if found.is_empty() { &mut missed } else { &mut wrong };
                list.push(format!("{} „{}”: {found:?} în loc de {:?}", part("lang"), part("subject"), part("code")));
            }
        }
        assert!(missed.len() * 20 <= mails.len() && wrong.len() * 300 <= mails.len(), "lipsesc {missed:#?}\ngreșite {wrong:#?}");
    }

    #[test]
    fn a_hostile_message_takes_no_time() {
        let started = std::time::Instant::now();
        for part in ["code 1234 ", "4 8 2 9 ", "7KQ-", "验证码", "code\n4\n", "482913\n", "@", "https://", "code(482913)", "code|482913|7KQM2|", "验证码482913。", "code482913-", "cod ", "код ", "код товар ", "코드 "] {
            find(part, &part.repeat(200_000));
            hides(part, part, &part.repeat(1_000));
        }
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        // Tot mesajul, oricât de lung: timpul crește la fel ca el.
        for part in ["use 111 ", "use 4829 enter 5533 ", "enter code 2026 ", "backup codes 4829 ", "PIN: ", "4829\n", "a\n", "code, a: 4829 ", "otp. a: 4829 ", "enter 4829 b. ", "meeting 4829 code ", "code 123456789 "] {
            let time = |size: usize| (0..3).map(|_| {
                let (text, started) = (part.repeat(size / part.len()), std::time::Instant::now());
                hides("Salut", "Ana", &text);
                started.elapsed()
            }).min().unwrap();
            let (short, long) = (time(8_000), time(80_000));
            assert!(long < 30 * short, "{part:?}: {short:?}, apoi {long:?}");
        }
    }

    #[test]
    fn an_ai_never_gets_what_find_finds() {
        let mails: serde_json::Value = serde_json::from_str(include_str!("../tests-data/codes.json")).unwrap();
        let far = "Bună, Ana! Ne vedem marți la masă, aduc eu desertul.\n".repeat(200);
        let (mut free, mut wrong, mut found, mut lost) = (0, Vec::new(), 0, Vec::new());
        for (n, mail) in mails.as_array().unwrap().iter().enumerate() {
            let part = |name: &str| mail[name].as_str().unwrap_or_default();
            let (subject, text) = (part("subject"), part("text"));
            let quoted: String = text.lines().map(|line| format!("> > {line}\n")).collect();
            if find(subject, text).is_some() {
                assert!(hides(subject, "Ana", text), "{subject}");
                assert!(hides(&format!("Re: {subject}"), "Ana", &format!("Mersi!\n\nLuni, X a scris:\n{quoted}")), "citat: {subject}");
                found += 1;
                if n % 5 == 0 && !hides(subject, "Ana", &format!("{far}{text}")) {
                    lost.push(subject.to_owned());
                }
            } else if part("code").is_empty() {
                free += 1;
                if hides(subject, "Ana", text) {
                    wrong.push(subject.to_owned());
                }
            }
        }
        // „0471”, singur chiar sub „Your code”, nu mai spune nimic după alt text.
        assert!(lost.len() <= 1, "din {found}: {lost:#?}");
        // Printre ele sunt și câteva liste de coduri de rezervă.
        assert!(wrong.len() * 100 <= free, "din {free}: {wrong:#?}");
    }

    /// Butonul cu codul poate fi un link; `ai::words` pune atunci numele site-ului lângă el.
    #[test]
    fn a_linked_code_is_still_a_code() {
        let mails: serde_json::Value = serde_json::from_str(include_str!("../tests-data/codes.json")).unwrap();
        let (mut found, mut lost) = (0, Vec::new());
        for mail in mails.as_array().unwrap() {
            let (subject, text) = (mail["subject"].as_str().unwrap(), mail["text"].as_str().unwrap());
            if find(subject, text).is_some() {
                found += 1;
                let linked: String = text.lines().map(|line| if line.trim().is_empty() { "\n".into() } else { format!("{line} ([link: x.ro])\n") }).collect();
                if !hides(subject, "Ana", &linked) {
                    lost.push(text);
                }
            }
        }
        assert!(lost.len() * 100 <= found, "din {found}: {lost:#?}");
        assert!(hides("Cont", "X", "482913 ([link: x.ro]) is your verification code"));
    }

    #[test]
    fn spare_codes_are_kept_from_an_ai() {
        for text in [
            "Codurile tale de rezervă", "Your backup codes", "Ihre Wiederherstellungscodes", "Tus códigos de respaldo", "Vos codes de secours",
            "I tuoi codici di backup", "Seus códigos de recuperação", "Je herstelcodes", "Twoje kody zapasowe", "Vaše záložní kódy",
            "Dina reservkoder", "Yedek kodlarınız", "Ваши резервные коды", "Ваші резервні коди", "您的备用验证码", "バックアップコード", "백업 코드",
        ] {
            for codes in ["4829 1033\n7710 2938\n5561 0092", "1. 8f3k2-9dk1a\n2. c72nq-41mzp", "> 48291033\n> 77102938", "ABCD1-23EFG-HJ4K5"] {
                assert!(hides(text, "X", &format!("Salut!\n\n{codes}")), "{text} / {codes}");
                assert!(hides("Cont", "X", &format!("Salut!\n{text}:\n\n{codes}\n\nSpor!")), "{text} / {codes}");
            }
            assert!(!hides(text, "X", "Păstrează-le într-un loc sigur. Le găsești în contul tău.\n28.12.2026"), "{text}");
        }
        assert!(hides("Cont", "482913 is your verification code", "Salut"));
        // Scrise mai rar, deci nu ajung în notificări.
        for text in [
            "رمز التحقق الخاص بك هو ٤٨٢٩١٣", "Your verification code is 4829135670", "Your verification code:\n4829135670", "Your verification code is #482913.",
            "Use 482913 to verify your Google account", "Introdu 482913 pentru a te conecta", "To confirm the change, enter 948260.", "Codul PIN este 4829",
            "Your recovery key: 123456-234567-345678-456789", "Your recovery code is 482913", "2FA: 482913",
            "Go to netflix.com and enter code 4829-1337", "Enter the code 48291337 on your TV", "Geben Sie den Code 48291337 ein",
            "Enter 482913 in the Acme app to verify your email address", "Type 482913 into the browser window to continue signing in",
            "Introdu 482913 în fereastra deschisă pentru a te conecta la cont", "Saisissez 482913 dans l’application pour vous connecter",
            // Contează cum i se spune, chiar dacă e pentru o comandă sau o factură.
            "Your verification code for this order is 482913. Do not share it.", "Codul de confirmare pentru comanda ta este 482913",
            "Codul de verificare pentru plata facturii este 482913", "Your OTP for the transaction of 120 EUR on invoice 77 is 482913",
            "OTP for order: 482913", "Ihr Bestätigungscode für Ihre Bestellung lautet 482913", "Usa este código para entrar en tu cuenta: 482913 Caduca pronto.",
            "Ihre mTAN für die Überweisung über 120,00 EUR an Max: 482913", "smsTAN 482913 für Ihre Überweisung über 120,00 EUR", "Ihre pushTAN lautet 482913",
        ] {
            assert!(hides("Cont", "X", text) && find("Cont", text).is_none(), "{text}");
        }
        assert!(hides("Cont", "X", "Your recovery code: 8f3k2-9dk1a") && hides("Cont", "X", "Ihre TAN: 482913"));
        // Cel mai simplu mesaj cu un cod: subiectul spune despre ce e.
        for (subject, text) in [
            ("Your code", "Your code is 482913"), ("Your Acme code", "Hi Ana,\nYour code: 482913\nThe Acme team"), ("Codul tău Acme", "Codul tău este 482913"),
            ("Votre code", "Votre code est 482913"), ("kod", "Przyszedł mi kod 574820, wpisz go szybko"),
        ] {
            assert!(hides(subject, "X", text), "{subject}");
        }
        // Pe același rând cu alte cuvinte, ca la începutul unui mesaj nedescărcat.
        for (subject, text) in [
            ("GitHub recovery codes", "Save these: 8f3k2-9dk1a 1c2d3-ab4cd"),
            ("Your backup codes", "Keep them safe. 48291033 77102938 55610092"),
            ("Your backup codes", "Hi Ana, here they are: 4829 1033, 7710 2938, 5561 0092"),
            ("Codurile tale de rezervă", "Păstrează-le: 48291033, 77102938, 55610092"),
        ] {
            assert!(hides(subject, "X", text), "{text}");
        }
        assert!(hides("Cont", "X", &format!("{} Codul tău de verificare este 482913. {}", "vorbe ".repeat(300), "vorbe ".repeat(300))));
        assert!(hides("帐户", "X", &format!("{}您的验证码是482913，5分钟内有效。{}", "你好".repeat(900), "你好".repeat(900))));
        for (subject, text) in [
            ("Copia e gata", "Am făcut backup la codul sursă, commit 8f3a1c2 și 9dd01ab.\n0740 123 456"),
            ("Your order has shipped", "Tracking code: 1Z999AA10123456784\nOrder 114-7720184-3398651\n28-12-2026"),
            ("Reduceri", "Folosește codul VARA20 până luni, apoi IARNA25.\n0722 123 456"),
            ("Data recovery", "Our data recovery service: use promo codes SAVE10 or SAVE20.\n0722123456\n0733123456"),
            ("Your order #4829135670", "Order #4829135670 is confirmed. Use 2500 points to pay less.\nQuestions? Call 0212345678"),
            ("Invitation: Q1 planning", "Join by phone: +1 646-555-0133\nPIN: 482 917 365#"),
            ("Your verification code", "We never ask for it. Call us at:\n0212345678"),
            ("Bilet", "Rezervarea ta: HD82KQ. Tren 1637, vagon 12, loc 48."),
            ("Courses", "Enter 2026 with new skills. Sign up today."),
            ("Miles", "Use 5000 miles to unlock lounge access."),
            ("Puncte", "Folosește 1000 de puncte și activează cuponul. Ai 48291 puncte: folosește 4829 puncte ca să activezi oferta."),
            ("Archive", "Type 2025 in the search bar and press enter to access last year pages."),
            ("Pin 1500 ideas for your home", "Pin 2024 favourite places to your map"),
            ("Card", "PIN schimbat cu succes la bancomatul 48213 din Cluj."),
            ("Review", "bob requested your review on: acme/app #4829 Verify activation code before saving"),
            ("[acme/app] Fix login code path (#4829)", "Merged #4829 into main."),
            ("Support", "Your request #4829137 about the access code has been received."),
            ("Webinar", "Webinar ID 98123456789 Passcode: none. Register to access."),
            ("Invoice 2026-4829", "Invoice number: 48291356\nAmount due: 1500 EUR"),
            ("Your parcel", "Tracking number: 482913567012\nTrack it in the app."),
            ("Voucher", "Gift card PIN: 4829\nEnter code 4829 at checkout and save 20%."),
            ("Your backup codes", "You used one on 28 December 2026 at 14:07. If it wasn't you, call 0212345678."),
            ("Bank", "Ihre TAN wird an 01712345678 gesendet. TITAN 48291"),
            ("Petition", "Enter 5000 characters or less to sign the petition"),
            ("Acme", "We sent a verification code. Your order number is 482913."),
            ("Acme", "Your verification code was accepted for order 482913"),
            ("Acme", "Codul de verificare a fost trimis la telefon: 0740 123 456"),
            ("Your discount code", "Your code is 482913. Save 20% today."),
            ("Codul produsului", "Codul produsului este 48291"),
            ("Security", "2FA: 4829 users enabled it last month"),
            ("Sprint", "We deleted 4300 lines of code this sprint. Please confirm the date."),
            ("Sprint", "Am șters 4300 de linii de cod. Te rog confirmă data."),
            ("Weekly", "A tiny parser that cuts code size by 1500 lines. You signed up in 2023."),
            ("Learn", "Join more than 25000 students who learned to code with us. Register now"),
            ("Fatturazione", "Codice destinatario: M5UXCR1\nCodice univoco: KRRH6B9\nConfermate la ricezione"),
            ("F24", "Codice tributo 4034. Accedi all'area clienti"),
            ("Firma", "Cod CAEN 6201. Vă rog să confirmați până vineri."),
            ("Course", "Course code 4471, room 12. Please register"),
            ("Paket", "Abholcode: 4829. Gültig bis 12.01."),
            ("", ""),
        ] {
            assert!(!hides(subject, "Magazin 2024", text), "{subject}");
        }
    }

    /// Codul unei întâlniri nu e de verificare, nici pe rânduri, nici cu totul pe un rând, cum e începutul unui mesaj.
    #[test]
    fn invitations_to_meetings_are_given() {
        for text in [
            "I'll share my screen. Please confirm you can attend and log in 5 minutes early.\nJoin the meeting now\nMeeting ID: 384 221 907 55\nPasscode: Xk92Lm",
            "Te rog să confirmi participarea.\nParticipați la întâlnire acum\nID întâlnire: 384 221 907 55\nCod de acces: Xk92Lm",
            "Únase a la reunión ahora\nId. de reunión: 384 221 907 55\nCódigo de acceso: Xk92Lm",
            "Ingressar na reunião agora\nID da Reunião: 384 221 907 55\nCódigo de acesso: Xk92Lm",
            "Vă rog să confirmați.\nID întâlnire: 874 5512 0934\nCod de acces: 551203",
            "Thank you for registering.\nWebinar ID: 874 5512 0934\nPasscode: 551203",
            "Please confirm.\nMeeting number (access code): 2743 123 4567\nMeeting password: aB3dE5fG",
        ] {
            assert!(!hides("Planning", "Ana", text), "{text}");
            assert!(!hides("Planning", "Ana", &text.replace('\n', " ")), "pe un rând: {text}");
        }
        assert!(hides("Zoom", "X", "Your meeting account 384221907 needs a check. Your verification code is 482913"));
    }

    /// Pentru măsurat pe alte mesaje: CORPUS=fișier cu rânduri „număr, Tab, subiect, Tab, text”.
    #[test]
    #[ignore = "probă"]
    fn corpus() {
        let text = std::fs::read_to_string(std::env::var("CORPUS").unwrap()).unwrap();
        for row in text.lines() {
            let mut parts = row.split('\t').map(|p| p.replace("\\n", "\n"));
            let (n, subject, body) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap());
            println!("GOT\t{n}\t{}", find(&subject, &body).unwrap_or_default());
            println!("HID\t{n}\t{}", hides(&subject, "", &body));
        }
    }
}
