//! Invitațiile din calendar primite prin mail (iCalendar): ce spun și răspunsul la ele.
//!
//! Se păstrează textul primit și se citește la afișare: fusul și limba se pot schimba, iar răspunsul
//! copiază rândurile organizatorului așa cum au venit.

use std::cmp::Ordering;

use gtk::glib::{DateTime, TimeZone};

use crate::text;

/// Peste atât, invitația rămâne doar atașament.
pub const MAX: usize = 256 * 1024;
const MAX_LINES: usize = 20_000;
const MAX_TEXT: usize = 200;
const MAX_ADDRESS: usize = 320;
const DAY: i64 = 86_400;

/// Ce răspunde utilizatorul la o invitație.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    Maybe,
    No,
}

impl Answer {
    pub const ALL: [Self; 3] = [Self::Yes, Self::Maybe, Self::No];

    /// Numărul din baza de date.
    pub fn id(self) -> i64 {
        self as i64
    }

    pub fn from_id(id: i64) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    fn partstat(self) -> &'static str {
        match self {
            Self::Yes => "ACCEPTED",
            Self::Maybe => "TENTATIVE",
            Self::No => "DECLINED",
        }
    }
}

/// Ce vrea mesajul.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Request,
    Cancel,
    Reply,
    /// Un eveniment la care nu se răspunde.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moment {
    /// Secunde Unix.
    At(i64),
    /// Toată ziua: miezul nopții, ca și cum ar fi UTC.
    Day(i64),
    /// Fus necunoscut: ora scrisă în invitație, ca și cum ar fi UTC, și numele fusului.
    Unplaced(i64, String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attendee {
    pub name: String,
    pub email: String,
    pub status: Option<Answer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Every {
    Day,
    Week,
    Month,
    Year,
    /// Altfel decât se poate spune pe scurt.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Never,
    /// Când mai poate începe ultima repetare.
    Until(Moment),
    Times(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repeat {
    pub every: Every,
    pub interval: u32,
    /// Zilele săptămânii, 1 = luni; cele de aici, nu cele din fusul organizatorului.
    pub days: Vec<i32>,
    pub end: End,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub method: Method,
    pub uid: String,
    /// RECURRENCE-ID; gol pentru evenimentul întreg.
    pub instance: String,
    pub sequence: i64,
    pub title: String,
    pub place: String,
    pub start: Moment,
    /// La evenimentele de toată ziua, ultima zi.
    pub end: Option<Moment>,
    pub repeat: Option<Repeat>,
    /// Unele repetări lipsesc sau au altă oră.
    pub varies: bool,
    /// Fișierul are și evenimente cu alt UID.
    pub more: bool,
    pub organizer: Attendee,
    pub people: Vec<Attendee>,
    pub cancelled: bool,
}

impl Invite {
    /// Invitatul cu această adresă.
    pub fn attendee(&self, own: &str) -> Option<&Attendee> {
        own_place(&self.people, own).map(|at| &self.people[at])
    }

    pub fn is_over(&self, now: i64) -> bool {
        let (last, spare) = match &self.repeat {
            None => (self.end.as_ref().unwrap_or(&self.start), 0),
            Some(Repeat { end: End::Until(last), .. }) if !self.varies => (last, DAY),
            Some(_) => return false,
        };
        let end = match last {
            Moment::At(time) => *time,
            Moment::Day(day) => place(day + DAY, &TimeZone::local()).unwrap_or(i64::MAX),
            Moment::Unplaced(time, _) => time + DAY,
        };
        end.saturating_add(spare) <= now
    }
}

/// Adresa scrisă exact așa, altfel una care ajunge în aceeași cutie.
fn own_place(people: &[Attendee], own: &str) -> Option<usize> {
    let exact = people.iter().position(|p| p.email.eq_ignore_ascii_case(own));
    exact.or_else(|| people.iter().position(|p| text::same_mailbox(&p.email, own)))
}

// --- rândurile ---

/// Un rând `NUME;PARAMETRU="a:b":valoare`, cu îndoiturile desfăcute.
struct Line {
    raw: String,
    name: String,
    /// Locul celor două puncte dinaintea valorii.
    colon: usize,
}

impl Line {
    fn new(raw: String) -> Option<Self> {
        let colon = unquoted(&raw, ':').next()?;
        let name = raw[..colon].split(';').next()?.trim().to_ascii_uppercase();
        Some(Self { raw, name, colon })
    }

    fn value(&self) -> &str {
        self.raw[self.colon + 1..].trim()
    }

    fn param(&self, wanted: &str) -> Option<&str> {
        let head = &self.raw[..self.colon];
        let ends = unquoted(head, ';').skip(1).chain([head.len()]);
        let found = unquoted(head, ';').zip(ends).find_map(|(start, end)| {
            let (name, value) = head[start + 1..end].split_once('=')?;
            name.trim().eq_ignore_ascii_case(wanted).then_some(value)
        });
        found.map(|value| value.trim().trim_matches('"'))
    }

    fn is(&self, name: &str) -> bool {
        self.name == name
    }
}

/// Locurile semnului din afara ghilimelelor.
fn unquoted(text: &str, sign: char) -> impl Iterator<Item = usize> {
    let mut quoted = false;
    text.char_indices().filter_map(move |(at, c)| {
        quoted ^= c == '"';
        (c == sign && !quoted).then_some(at)
    })
}

fn lines(ics: &str) -> Option<Vec<Line>> {
    let mut whole: Vec<String> = Vec::new();
    for line in ics.trim_start_matches('\u{FEFF}').split('\n') {
        // Un CR rătăcit ar putea adăuga rânduri în răspuns.
        let clean = |line: &str| line.replace(|c: char| c.is_control() && c != '\t', "");
        let full = whole.len() == MAX_LINES;
        match (line.strip_prefix([' ', '\t']), whole.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(&clean(rest)),
            _ if full => return None,
            _ => whole.push(clean(line)),
        }
    }
    Some(whole.into_iter().filter_map(Line::new).collect())
}

/// Desface îndoiturile înainte de citirea ca text: unele programe taie rândul în mijlocul unei litere.
pub fn unfolded(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    for line in raw.split_inclusive(|b| *b == b'\n') {
        match line {
            [b' ' | b'\t', rest @ ..] if !out.is_empty() => {
                while out.last().is_some_and(|b| matches!(b, b'\r' | b'\n')) {
                    out.pop();
                }
                out.extend_from_slice(rest);
            }
            _ => out.extend_from_slice(line),
        }
    }
    out
}

/// Rândurile proprii ale unei componente și componentele din ea, cu tot ce au înăuntru. Una
/// neterminată nu se ia în seamă.
fn inside(lines: &[Line]) -> (Vec<&Line>, Vec<(&str, &[Line])>) {
    let (mut own, mut parts) = (Vec::new(), Vec::new());
    let (mut depth, mut start) = (0, 0);
    for (at, line) in lines.iter().enumerate() {
        match line.name.as_str() {
            "BEGIN" => {
                if depth == 0 {
                    start = at;
                }
                depth += 1;
            }
            "END" if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    parts.push((lines[start].value(), &lines[start + 1..at]));
                }
            }
            _ if depth == 0 => own.push(line),
            _ => {}
        }
    }
    (own, parts)
}

fn find<'a>(lines: &[&'a Line], name: &str) -> Option<&'a Line> {
    lines.iter().find(|l| l.is(name)).copied()
}

/// Evenimentul despre care e mesajul și ce mai trebuie din jurul lui.
struct Calendar<'a> {
    method: Method,
    event: Vec<&'a Line>,
    others: Vec<Vec<&'a Line>>,
    zones: Vec<&'a [Line]>,
}

fn calendar(lines: &[Line]) -> Option<Calendar<'_>> {
    let (_, calendars) = inside(lines);
    let (_, inner) = calendars.into_iter().find(|(name, _)| name.eq_ignore_ascii_case("VCALENDAR"))?;
    let (own, parts) = inside(inner);
    let named = |wanted: &str| parts.iter().filter(move |(name, _)| name.eq_ignore_ascii_case(wanted)).map(|(_, lines)| *lines).collect::<Vec<_>>();
    let mut events: Vec<_> = named("VEVENT").into_iter().map(|lines| inside(lines).0).collect();
    if events.is_empty() {
        return None;
    }
    // Întâi evenimentul întreg, apoi repetările lui schimbate.
    let whole = events.iter().position(|e| find(e, "RECURRENCE-ID").is_none()).unwrap_or(0);
    let event = events.swap_remove(whole);
    let method = match find(&own, "METHOD").map(|l| l.value().to_ascii_uppercase()).as_deref() {
        Some("REQUEST") => Method::Request,
        Some("CANCEL") => Method::Cancel,
        Some("REPLY") => Method::Reply,
        _ => Method::Other,
    };
    Some(Calendar { method, event, others: events, zones: named("VTIMEZONE") })
}

// --- citirea ---

pub fn parse(ics: &str) -> Option<Invite> {
    let lines = lines(ics)?;
    let Calendar { method, event, others, zones } = calendar(&lines)?;
    let raw = |name| find(&event, name).map(Line::value).unwrap_or_default();
    let first = find(&event, "DTSTART")?;
    let (from, _) = civil(first.value())?;
    let start = moment(first, &zones)?;
    let end = match (find(&event, "DTEND"), find(&event, "DURATION")) {
        (Some(end), _) => moment(end, &zones),
        (None, Some(length)) => duration(length.value()).and_then(|(days, seconds)| match &start {
            Moment::At(_) => {
                // Zilele se numără după ceas, orele după cât trec.
                match placed(first, from + days, &zones) {
                    Moment::At(time) => Some(Moment::At(time + seconds)),
                    _ => None,
                }
            }
            Moment::Day(day) => Some(Moment::Day(day + days)),
            Moment::Unplaced(time, zone) => Some(Moment::Unplaced(time + days + seconds, zone.clone())),
        }),
        (None, None) => None,
    };
    let end = end.and_then(|end| match (&start, end) {
        // Ziua din DTEND nu mai face parte din eveniment.
        (Moment::Day(start), Moment::Day(end)) => (end - DAY > *start).then_some(Moment::Day(end - DAY)),
        (Moment::At(start), Moment::At(end)) => (end > *start).then_some(Moment::At(end)),
        (Moment::Unplaced(start, _), Moment::Unplaced(end, zone)) => (end > *start).then_some(Moment::Unplaced(end, zone)),
        _ => None,
    });
    let uid = raw("UID").to_owned();
    let same = |other: &Vec<&Line>| find(other, "UID").is_some_and(|l| l.value() == uid);
    let repeat = match (find(&event, "RRULE"), find(&event, "RDATE")) {
        (Some(rule), _) => Some(match zone_of(first, &zones) {
            Some(zone) if matches!(start, Moment::At(_)) => brought_here(repeat(rule.value(), &zone), from, &zone),
            _ => repeat(rule.value(), &TimeZone::local()),
        }),
        (None, Some(_)) => Some(Repeat { every: Every::Other, interval: 1, days: Vec::new(), end: End::Never }),
        (None, None) => None,
    };
    Some(Invite {
        method,
        instance: raw("RECURRENCE-ID").to_owned(),
        sequence: raw("SEQUENCE").parse().unwrap_or(0).clamp(0, i64::from(i32::MAX)),
        title: words(raw("SUMMARY")),
        place: words(raw("LOCATION")),
        start,
        end,
        varies: others.iter().any(same) || find(&event, "EXDATE").is_some(),
        more: !others.iter().all(same),
        repeat,
        organizer: find(&event, "ORGANIZER").map(person).unwrap_or_default(),
        people: event.iter().filter(|l| l.is("ATTENDEE")).map(|l| person(l)).collect(),
        cancelled: method == Method::Cancel || raw("STATUS").eq_ignore_ascii_case("CANCELLED"),
        uid,
    })
}

/// Un text din calendar, pe un singur rând.
fn words(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n' | 'N') => out.push(' '),
                Some(other) => out.push(other),
                None => {}
            },
            c => out.push(c),
        }
    }
    text::header_line(&out, MAX_TEXT)
}

fn person(line: &Line) -> Attendee {
    let value = line.value();
    let value = value.get(..7).filter(|start| start.eq_ignore_ascii_case("mailto:")).map_or(value, |_| &value[7..]);
    let email = if value.contains('@') { value } else { line.param("EMAIL").unwrap_or_default() };
    let status = line.param("PARTSTAT").and_then(|s| Answer::ALL.into_iter().find(|a| a.partstat().eq_ignore_ascii_case(s)));
    Attendee {
        name: text::header_line(line.param("CN").unwrap_or_default(), MAX_TEXT),
        email: text::header_line(email, MAX_ADDRESS),
        status,
    }
}

/// „20261217” sau „20261217T140000” → secunde, ca și cum ar fi UTC, și dacă e o zi întreagă.
fn civil(value: &str) -> Option<(i64, bool)> {
    let value = value.trim_end_matches(['Z', 'z']);
    let (day, time) = value.split_once(['T', 't']).map_or((value, None), |(day, time)| (day, Some(time)));
    let number = |text: &str, from: usize, to: usize| {
        text.get(from..to).filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?.parse::<i32>().ok()
    };
    if day.len() != 8 || time.is_some_and(|t| t.len() != 6) {
        return None;
    }
    let time = time.map_or(Some((0, 0, 0)), |t| Some((number(t, 0, 2)?, number(t, 2, 4)?, number(t, 4, 6)?)));
    let (hour, minute, second) = time?;
    let date = DateTime::from_utc(number(day, 0, 4)?, number(day, 4, 6)?, number(day, 6, 8)?, hour, minute, f64::from(second.min(59)));
    Some((date.ok()?.to_unix(), !value.contains(['T', 't'])))
}

/// Ora de pe ceas, în fusul dat, în secunde Unix. Când se schimbă ora, RFC 5545 vrea prima dintre cele
/// două ore la fel, iar pentru una sărită, decalajul dinainte.
fn place(civil: i64, zone: &TimeZone) -> Option<i64> {
    let offset = |at| Some(DateTime::from_unix_utc(at).ok()?.to_timezone(zone).ok()?.utc_offset().as_seconds());
    let before = civil - offset(civil - DAY)?;
    let after = civil - offset(civil + DAY)?;
    let fits = |at| Some(at + offset(at)? == civil);
    Some(if !fits(before)? && fits(after)? { after } else { before })
}

fn moment(line: &Line, zones: &[&[Line]]) -> Option<Moment> {
    let (civil, whole_day) = civil(line.value())?;
    Some(if whole_day { Moment::Day(civil) } else { placed(line, civil, zones) })
}

/// Fusul rândului. Unul necunoscut nu se ghicește.
fn zone_of(line: &Line, zones: &[&[Line]]) -> Option<TimeZone> {
    let name = line.param("TZID").unwrap_or_default();
    if line.value().ends_with(['Z', 'z']) {
        Some(TimeZone::utc())
    } else if name.is_empty() {
        Some(TimeZone::local())
    } else {
        known_zone(name).or_else(|| described_zone(name, &line.value()[..8], zones))
    }
}

/// Ora `civil` în fusul rândului.
fn placed(line: &Line, civil: i64, zones: &[&[Line]]) -> Moment {
    let time = zone_of(line, zones).and_then(|zone| place(civil, &zone));
    let name = line.param("TZID").unwrap_or_default();
    time.map_or_else(|| Moment::Unplaced(civil, text::header_line(name, MAX_TEXT)), Moment::At)
}

/// Inversul lui `place`: ce arată ceasul din fusul dat.
fn on_clock(time: i64, zone: &TimeZone) -> Option<i64> {
    let there = DateTime::from_unix_utc(time).ok()?.to_timezone(zone).ok()?;
    Some(time + there.utc_offset().as_seconds())
}

/// „P1DT2H30M” → secundele din zile și cele din ore.
fn duration(value: &str) -> Option<(i64, i64)> {
    let value = value.to_ascii_uppercase();
    let (mut days, mut seconds, mut number) = (0i64, 0i64, 0i64);
    for c in value.trim_start_matches('+').strip_prefix('P')?.chars() {
        match c {
            '0'..='9' if number < 1_000_000 => number = number * 10 + i64::from(c as u8 - b'0'),
            'T' => {}
            'W' | 'D' => (days, number) = (days + number * if c == 'W' { 7 * DAY } else { DAY }, 0),
            'H' | 'M' | 'S' => (seconds, number) = (seconds + number * match c { 'H' => 3600, 'M' => 60, _ => 1 }, 0),
            _ => return None,
        }
    }
    Some((days, seconds))
}

fn weekday(name: &str) -> Option<i32> {
    ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().position(|d| d.eq_ignore_ascii_case(name)).map(|at| at as i32 + 1)
}

/// O parte dintr-un RRULE.
fn part<'a>(rule: &'a str, wanted: &str) -> Option<&'a str> {
    rule.split(';').filter_map(|p| p.split_once('=')).find(|(name, _)| name.trim().eq_ignore_ascii_case(wanted)).map(|(_, value)| value.trim())
}

/// O repetare din fusul organizatorului, cu zilele de aici: joi seara în California e vineri la
/// București. `from`: ora de început de pe ceasul lui.
fn brought_here(mut repeat: Repeat, from: i64, zone: &TimeZone) -> Repeat {
    let here = place(from, zone).and_then(|time| on_clock(time, &TimeZone::local()));
    let shift = here.map_or(0, |here| here.div_euclid(DAY) - from.div_euclid(DAY)) as i32;
    for day in &mut repeat.days {
        *day = (*day - 1 + shift).rem_euclid(7) + 1;
    }
    repeat.days.sort_unstable();
    // UNTIL e adesea sfârșitul zilei, în UTC: aici poate fi deja ziua de după ultima repetare.
    let limit = match &repeat.end {
        End::Until(Moment::At(time)) => on_clock(*time, zone),
        End::Until(Moment::Day(day)) => Some(day + DAY - 1),
        _ => None,
    };
    let hour = from.rem_euclid(DAY);
    if let Some(last) = limit.and_then(|limit| place((limit - hour).div_euclid(DAY) * DAY + hour, zone)) {
        repeat.end = End::Until(Moment::At(last));
    }
    repeat
}

/// Ce nu se poate spune pe scurt fără să mintă devine `Every::Other`. `zone`: al orelor scrise fără fus.
fn repeat(rule: &str, zone: &TimeZone) -> Repeat {
    let get = |name| part(rule, name);
    let several = |name| get(name).is_some_and(|v| v.contains(','));
    let interval = get("INTERVAL").and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    let days: Option<Vec<i32>> = get("BYDAY").map_or(Some(Vec::new()), |v| v.split(',').map(|d| weekday(d.trim())).collect());
    let limited = get("BYMONTH").is_some();
    let (every, days) = match (get("FREQ").unwrap_or_default().to_ascii_uppercase().as_str(), days) {
        ("DAILY", Some(days)) if !limited && days.is_empty() => (Every::Day, days),
        ("DAILY", Some(days)) if !limited && interval == 1 => (Every::Week, days),
        ("WEEKLY", Some(days)) if !limited => (Every::Week, days),
        ("MONTHLY", _) if !limited && !several("BYMONTHDAY") && (!several("BYDAY") || get("BYSETPOS").is_some_and(|v| !v.contains(','))) => {
            (Every::Month, Vec::new())
        }
        ("YEARLY", _) if !["BYMONTH", "BYMONTHDAY", "BYYEARDAY", "BYWEEKNO", "BYDAY"].into_iter().any(several) => (Every::Year, Vec::new()),
        _ => (Every::Other, Vec::new()),
    };
    let until = get("UNTIL").and_then(|v| {
        let (time, whole_day) = civil(v)?;
        let zone = if v.ends_with(['Z', 'z']) { &TimeZone::utc() } else { zone };
        if whole_day { Some(Moment::Day(time)) } else { place(time, zone).map(Moment::At) }
    });
    let end = match (until, get("COUNT").and_then(|v| v.parse().ok())) {
        (Some(until), _) => End::Until(until),
        (None, Some(times)) => End::Times(times),
        (None, None) => End::Never,
    };
    let mut days = days;
    days.sort_unstable();
    days.dedup();
    Repeat { every, interval, days, end }
}

// --- fusuri ---

/// Un nume ca „Europe/Bucharest”, chiar cu ce pun unele programe în fața lui. GLib primește doar nume
/// sigure: pe cele care încep cu „/” le-ar citi ca fișiere.
fn known_zone(name: &str) -> Option<TimeZone> {
    if matches!(name.to_ascii_uppercase().as_str(), "UTC" | "GMT") {
        return Some(TimeZone::utc());
    }
    let parts: Vec<&str> = name.split('/').collect();
    // „America/Argentina/Buenos_Aires” are trei părți.
    [3, 2].into_iter().filter(|n| parts.len() >= *n).find_map(|n| {
        let last = &parts[parts.len() - n..];
        let safe = |part: &&str| {
            part.starts_with(|c: char| c.is_ascii_alphabetic()) && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
        };
        last.iter().all(safe).then(|| TimeZone::from_identifier(Some(&last.join("/")))).flatten()
    })
}

/// O trecere la altă oră, dintr-un VTIMEZONE.
struct Shift {
    /// Prima și ultima zi din care se aplică, „19961027”; „9” dacă se repetă fără sfârșit.
    start: String,
    last: String,
    offset: i32,
    summer: bool,
    /// Când se repetă în fiecare an, în forma POSIX: „M10.5.0/04:00”.
    yearly: Option<String>,
    /// Are date pe care nu le citim.
    unclear: bool,
}

impl Shift {
    fn new(name: &str, lines: &[Line]) -> Option<Self> {
        let (own, _) = inside(lines);
        let start = find(&own, "DTSTART")?.value();
        let (time, _) = civil(start)?;
        let rule = find(&own, "RRULE").map(Line::value);
        let until = rule.and_then(|r| part(r, "UNTIL"));
        let yearly = rule.and_then(|rule| {
            let (day, month) = (part(rule, "BYDAY")?, part(rule, "BYMONTH")?.parse::<u8>().ok()?);
            let split = day.len().checked_sub(2)?;
            let week = match day.get(..split)? {
                "-1" => 5,
                week => week.trim_start_matches('+').parse::<u8>().ok().filter(|w| (1..=4).contains(w))?,
            };
            let sure = part(rule, "FREQ")?.eq_ignore_ascii_case("YEARLY") && (1..=12).contains(&month);
            let known = ["BYMONTHDAY", "BYSETPOS", "BYYEARDAY", "BYWEEKNO"].iter().all(|p| part(rule, p).is_none())
                && part(rule, "INTERVAL").is_none_or(|i| i == "1");
            let time = time.rem_euclid(DAY) as i32;
            (sure && known).then_some(format!("M{month}.{week}.{}/{}", weekday(day.get(split..)?)? % 7, clock(time)))
        });
        Some(Self {
            start: start.get(..8)?.to_owned(),
            last: match (rule, until) {
                (Some(_), Some(until)) => until.get(..8)?.to_owned(),
                (Some(_), None) => "9".into(),
                (None, _) => start.get(..8)?.to_owned(),
            },
            offset: offset(find(&own, "TZOFFSETTO")?.value())?,
            summer: name.eq_ignore_ascii_case("DAYLIGHT"),
            unclear: find(&own, "RDATE").is_some() || (rule.is_some() && yearly.is_none()),
            yearly,
        })
    }
}

/// „+0200” → 7200
fn offset(value: &str) -> Option<i32> {
    let digits = value.strip_prefix(['+', '-'])?;
    if !matches!(digits.len(), 4 | 6) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds = [3600, 60, 1].into_iter().enumerate().filter_map(|(i, unit)| Some(digits.get(i * 2..i * 2 + 2)?.parse::<i32>().ok()? * unit)).sum::<i32>();
    (seconds < DAY as i32).then_some(if value.starts_with('-') { -seconds } else { seconds })
}

fn clock(seconds: i32) -> String {
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// Fusul descris chiar în invitație, pentru numele pe care le știe doar Windows. `day`: ziua
/// evenimentului, „20261217”. Orice nesiguranță înseamnă None.
fn described_zone(name: &str, day: &str, zones: &[&[Line]]) -> Option<TimeZone> {
    let zone = zones.iter().find(|lines| find(&inside(lines).0, "TZID").is_some_and(|l| l.value().trim_matches('"') == name))?;
    let shifts: Vec<Shift> = inside(zone).1.into_iter().map(|(kind, lines)| Shift::new(kind, lines)).collect::<Option<_>>()?;
    // Cea mai nouă de fiecare fel, dintre cele începute până la eveniment.
    let newest = |summer: bool| shifts.iter().filter(|s| s.summer == summer && s.start.as_str() <= day).max_by(|a, b| a.start.cmp(&b.start));
    let live = |s: &Shift| s.last.as_str() >= day;
    let (winter, summer) = (newest(false), newest(true));
    if [winter, summer].into_iter().flatten().any(|s| s.unclear) {
        return None;
    }
    let fixed = |s: &Shift| Some(TimeZone::from_offset(s.offset));
    match (winter, summer) {
        (Some(only), None) | (None, Some(only)) if shifts.iter().all(|s| s.summer == only.summer) => fixed(only),
        (Some(winter), Some(summer)) => match (live(winter), live(summer)) {
            (true, true) => {
                let (from, to) = (winter.yearly.as_ref()?, summer.yearly.as_ref()?);
                // POSIX numără invers: la est de Greenwich e cu minus.
                let posix = |s: &Shift| format!("{}{}", if s.offset > 0 { '-' } else { '+' }, clock(s.offset.abs()));
                TimeZone::from_identifier(Some(&format!("STD{}DST{},{to},{from}", posix(winter), posix(summer))))
            }
            // Ultima schimbare a rămas.
            (false, false) => match winter.last.cmp(&summer.last) {
                Ordering::Less => fixed(summer),
                Ordering::Greater => fixed(winter),
                Ordering::Equal => None,
            },
            _ => None,
        },
        _ => None,
    }
}

// --- răspunsul ---

/// Răspunsul trimis organizatorului (RFC 5546). None când invitația nu are ce îi trebuie sau
/// `own` nu e printre invitați.
pub fn reply(ics: &str, own: &str, name: &str, answer: Answer, now: i64) -> Option<String> {
    let lines = lines(ics)?;
    let Calendar { event, zones, .. } = calendar(&lines)?;
    if find(&event, "UID")?.value().is_empty() {
        return None;
    }
    find(&event, "ORGANIZER")?;
    let invited: Vec<&Line> = event.iter().filter(|l| l.is("ATTENDEE")).copied().collect();
    let people: Vec<Attendee> = invited.iter().map(|l| person(l)).collect();
    let me = invited[own_place(&people, own)?];

    let mut out = String::new();
    for line in ["BEGIN:VCALENDAR", "PRODID:-//RimiMail//RimiMail//EN", "VERSION:2.0", "METHOD:REPLY"] {
        fold(&mut out, line);
    }
    for zone in zones {
        fold(&mut out, "BEGIN:VTIMEZONE");
        zone.iter().for_each(|line| fold(&mut out, &line.raw));
        fold(&mut out, "END:VTIMEZONE");
    }
    fold(&mut out, "BEGIN:VEVENT");
    let stamp = DateTime::from_unix_utc(now).ok()?;
    let (date, time) = ((stamp.year(), stamp.month(), stamp.day_of_month()), (stamp.hour(), stamp.minute(), stamp.second()));
    fold(&mut out, &format!("DTSTAMP:{:04}{:02}{:02}T{:02}{:02}{:02}Z", date.0, date.1, date.2, time.0, time.1, time.2));
    // Exact cum le-a scris organizatorul: după ele își recunoaște evenimentul.
    for name in ["UID", "SEQUENCE", "RECURRENCE-ID", "ORGANIZER", "DTSTART", "DTEND", "DURATION", "SUMMARY"] {
        if let Some(line) = find(&event, name) {
            fold(&mut out, &line.raw);
        }
    }
    let name = text::header_line(&name.replace('"', ""), MAX_TEXT);
    let name = if name.is_empty() { name } else { format!(";CN=\"{name}\"") };
    fold(&mut out, &format!("ATTENDEE;PARTSTAT={}{name}:{}", answer.partstat(), me.value()));
    fold(&mut out, "END:VEVENT");
    fold(&mut out, "END:VCALENDAR");
    Some(out)
}

/// Un rând are cel mult 75 de octeți; restul continuă după un spațiu.
fn fold(out: &mut String, line: &str) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

/// Ce spune un răspuns făcut de `reply`: UID, RECURRENCE-ID, SEQUENCE și alegerea.
pub fn answered(reply: &str) -> Option<(String, String, i64, Answer)> {
    let invite = parse(reply).filter(|i| i.method == Method::Reply)?;
    let answer = invite.people.first()?.status?;
    Some((invite.uid, invite.instance, invite.sequence, answer))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const NOW: i64 = 1_766_000_000; // 17 decembrie 2025

    pub fn event(method: &str, lines: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:e1@x\r\n{lines}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
    }

    fn unix(y: i32, m: i32, d: i32, h: i32, min: i32) -> i64 {
        DateTime::from_utc(y, m, d, h, min, 0.0).unwrap().to_unix()
    }

    fn at(moment: &Moment) -> i64 {
        let Moment::At(time) = moment else { panic!("{moment:?}") };
        *time
    }

    fn start(lines: &str) -> Moment {
        parse(&event("REQUEST", lines)).unwrap().start
    }

    pub const GOOGLE: &str = "BEGIN:VCALENDAR\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\nVERSION:2.0\r\nCALSCALE:GREGORIAN\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Bucharest\r\nX-LIC-LOCATION:Europe/Bucharest\r\nBEGIN:DAYLIGHT\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0300\r\nTZNAME:GMT+3\r\nDTSTART:19700329T030000\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\nBEGIN:STANDARD\r\nTZOFFSETFROM:+0300\r\nTZOFFSETTO:+0200\r\nTZNAME:GMT+2\r\nDTSTART:19701025T040000\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nDTSTART;TZID=Europe/Bucharest:20261217T140000\r\nDTEND;TZID=Europe/Bucharest:20261217T150000\r\nRRULE:FREQ=WEEKLY;BYDAY=TH\r\nDTSTAMP:20261210T101500Z\r\nORGANIZER;CN=Ana Pop:mailto:ana@firma.example\r\nUID:7kukuqrfedlm2f9t0vr2eo0t8k@google.com\r\nATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE\r\n ;CN=Ana Pop;X-NUM-GUESTS=0:mailto:ana@firma.example\r\nATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=\r\n TRUE;CN=eu@example.com;X-NUM-GUESTS=0:mailto:eu@example.com\r\nDESCRIPTION:Bună\\nUID:fals\r\nLOCATION:Sala 2\\, etajul 1\r\nSEQUENCE:1\r\nSTATUS:CONFIRMED\r\nSUMMARY:Ședință de\r\n  proiect\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nSUMMARY:alarmă\r\nTRIGGER:-P0DT0H10M0S\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    /// Fusul GTB, așa cum îl scrie Outlook.
    fn outlook(day: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nPRODID:Microsoft Exchange Server 2010\r\nVERSION:2.0\r\nBEGIN:VTIMEZONE\r\nTZID:GTB Standard Time\r\nBEGIN:STANDARD\r\nDTSTART:16010101T040000\r\nTZOFFSETFROM:+0300\r\nTZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:16010101T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0300\r\nRRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=3\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nORGANIZER;CN=Ana Pop:mailto:ana@firma.example\r\nATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Eu:MAILTO:Eu@Example.com\r\nUID:040000008200E00074C5B7101A82E008\r\nSUMMARY;LANGUAGE=ro-RO:Plan\r\nDTSTART;TZID=GTB Standard Time:{day}T140000\r\nDTEND;TZID=GTB Standard Time:{day}T143000\r\nSEQUENCE:0\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
    }

    #[test]
    fn a_google_invitation() {
        let i = parse(GOOGLE).unwrap();
        assert_eq!((i.method, i.uid.as_str(), i.instance.as_str(), i.sequence), (Method::Request, "7kukuqrfedlm2f9t0vr2eo0t8k@google.com", "", 1));
        assert_eq!((i.title.as_str(), i.place.as_str()), ("Ședință de proiect", "Sala 2, etajul 1"));
        assert_eq!((at(&i.start), at(i.end.as_ref().unwrap())), (unix(2026, 12, 17, 12, 0), unix(2026, 12, 17, 13, 0)));
        assert_eq!((i.organizer.name.as_str(), i.organizer.email.as_str()), ("Ana Pop", "ana@firma.example"));
        assert_eq!(i.repeat, Some(Repeat { every: Every::Week, interval: 1, days: vec![4], end: End::Never }));
        assert_eq!(i.people.iter().map(|p| p.status).collect::<Vec<_>>(), [Some(Answer::Yes), None]);
        assert!(i.attendee("EU@example.com").is_some() && i.attendee("alt@example.com").is_none());
        assert!(!i.cancelled && !i.varies && !i.is_over(i64::MAX));
    }

    #[test]
    fn hours_in_every_zone() {
        for (day, hour) in [("20261217", 12), ("20260717", 11), ("20260329", 11), ("20260328", 12), ("20261025", 12), ("20261024", 11)] {
            let i = parse(&outlook(day)).unwrap();
            let d = civil(day).unwrap().0;
            assert_eq!((at(&i.start), at(i.end.as_ref().unwrap())), (d + hour * 3600, d + hour * 3600 + 1800), "{day}");
        }
        let apple = "DTSTART;TZID=America/Argentina/Buenos_Aires:20260717T090000\r\nDURATION:PT1H30M";
        assert_eq!(at(&start(apple)), unix(2026, 7, 17, 12, 0));
        for name in ["/mozilla.org/20050126_1/Europe/Bucharest", "\"Europe/Bucharest\"", "/freeassociation.sourceforge.net/Europe/Bucharest"] {
            assert_eq!(at(&start(&format!("DTSTART;TZID={name}:20260717T140000"))), unix(2026, 7, 17, 11, 0), "{name}");
        }
        assert_eq!(at(&start("DTSTART:20260717T140000Z")), unix(2026, 7, 17, 14, 0));
        // Fără fus: ora de aici.
        let local = DateTime::from_local(2026, 7, 17, 14, 0, 0.0).unwrap().to_unix();
        assert_eq!(at(&start("DTSTART:20260717T140000")), local);
    }

    #[test]
    fn described_zones_match_the_known_ones() {
        // Fusurile așa cum le scrie Outlook, comparate cu cele din sistem de-a lungul unui an.
        let shift = |kind: &str, from: &str, to: &str, hour: &str, rule: &str| {
            format!("BEGIN:{kind}\r\nDTSTART:16010101T{hour}\r\nTZOFFSETFROM:{from}\r\nTZOFFSETTO:{to}\r\nRRULE:FREQ=YEARLY;INTERVAL=1;{rule}\r\nEND:{kind}\r\n")
        };
        for (name, winter, summer, (back, back_rule), (forth, forth_rule)) in [
            ("Australia/Sydney", "+1000", "+1100", ("030000", "BYDAY=1SU;BYMONTH=4"), ("020000", "BYDAY=1SU;BYMONTH=10")),
            ("America/New_York", "-0500", "-0400", ("020000", "BYDAY=1SU;BYMONTH=11"), ("020000", "BYDAY=2SU;BYMONTH=3")),
            ("Europe/London", "+0000", "+0100", ("020000", "BYDAY=-1SU;BYMONTH=10"), ("010000", "BYDAY=-1SU;BYMONTH=3")),
            ("America/St_Johns", "-0330", "-0230", ("020000", "BYDAY=1SU;BYMONTH=11"), ("020000", "BYDAY=2SU;BYMONTH=3")),
            ("Australia/Lord_Howe", "+1030", "+1100", ("020000", "BYDAY=1SU;BYMONTH=4"), ("020000", "BYDAY=1SU;BYMONTH=10")),
        ] {
            let shifts = shift("STANDARD", summer, winter, back, back_rule) + &shift("DAYLIGHT", winter, summer, forth, forth_rule);
            for hour in (0..365 * 24).step_by(24).flat_map(|day| [day + 5, day + 23]) {
                let d = DateTime::from_unix_utc(unix(2026, 1, 1, 0, 0) + hour * 3600).unwrap();
                let stamp = d.format("%Y%m%dT%H%M%S").unwrap();
                let start = |zone: &str| parse(&format!(
                    "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Al lor\r\n{shifts}END:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART;TZID={zone}:{stamp}\r\nEND:VEVENT\r\nEND:VCALENDAR"
                )).unwrap().start;
                assert_eq!(start("Al lor"), start(name), "{name} {stamp}");
            }
        }
    }

    #[test]
    fn broken_invitations_never_break_the_reply() {
        const BITS: [&str; 19] = [
            ";", ":", "\"", "\r\n", " ", "\t", "ș", "BEGIN:VEVENT\r\n", "END:VEVENT\r\n", "99999999", "-", "Z", "T", ",", "=", "\\", "\0", "\r",
            "RECURRENCE-ID:20260101\r\n",
        ];
        let mut seed = 12_345_u64;
        let mut dice = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let mut replies = 0;
        for _ in 0..1500 {
            let mut ics = GOOGLE.to_owned();
            for _ in 0..=dice(6) {
                let at = ics.floor_char_boundary(dice(ics.len()));
                if dice(3) == 0 {
                    let end = ics.floor_char_boundary(at + dice(12));
                    ics.replace_range(at..end, "");
                } else {
                    ics.insert_str(at, BITS[dice(BITS.len())]);
                }
            }
            let Some(invite) = parse(&ics) else { continue };
            let Some(reply) = reply(&ics, "eu@example.com", "Ștefan \"X\"", Answer::Yes, unix(2026, 12, 1, 0, 0)) else { continue };
            assert!(reply.split("\r\n").all(|line| line.len() <= 75 && !line.contains(['\r', '\n'])), "{reply}");
            assert_eq!(answered(&reply), Some((invite.uid, invite.instance, invite.sequence, Answer::Yes)), "{ics}");
            replies += 1;
        }
        assert!(replies > 400, "{replies}");
    }

    #[test]
    fn hours_on_the_day_the_clock_changes() {
        for (time, hour, minute) in [
            ("20271107T003000", 4, 30), ("20271107T013000", 5, 30), ("20271107T020000", 7, 0), // 01:30 e de două ori
            ("20270314T013000", 6, 30), ("20270314T023000", 7, 30), ("20270314T030000", 7, 0), // 02:30 lipsește
        ] {
            let day = civil(&time[..8]).unwrap().0;
            let line = format!("DTSTART;TZID=America/New_York:{time}");
            assert_eq!(at(&start(&line)) - day, hour * 3600 + minute * 60, "{time}");
        }
    }

    #[test]
    fn zones_described_in_the_mail() {
        let zone = |shifts: &str, day: &str| {
            start(&format!("DTSTART;TZID=Al meu:{day}T120000\r\nEND:VEVENT\r\nBEGIN:VTIMEZONE\r\nTZID:Al meu\r\n{shifts}END:VTIMEZONE\r\nBEGIN:VEVENT\r\nDTSTART:20200101"))
        };
        let shift = |kind: &str, start: &str, to: &str, rest: &str| format!("BEGIN:{kind}\r\nDTSTART:{start}\r\nTZOFFSETFROM:+0000\r\nTZOFFSETTO:{to}\r\n{rest}END:{kind}\r\n");
        let yearly = |day, month| format!("RRULE:FREQ=YEARLY;BYDAY={day};BYMONTH={month}\r\n");
        let hour = |moment: Moment| (at(&moment).rem_euclid(DAY)) / 60;
        // Fără oră de vară, cu jumătăți de oră și la vest.
        assert_eq!(hour(zone(&shift("STANDARD", "16010101T000000", "+0530", ""), "20260717")), 6 * 60 + 30);
        assert_eq!(hour(zone(&shift("STANDARD", "16010101T000000", "-0300", ""), "20260717")), 15 * 60);
        // Emisfera sudică: vara trece peste Anul Nou.
        let south = shift("STANDARD", "16010101T030000", "+1000", &yearly("1SU", 4)) + &shift("DAYLIGHT", "16010101T020000", "+1100", &yearly("1SU", 10));
        assert_eq!((hour(zone(&south, "20260117")), hour(zone(&south, "20260717"))), (60, 120));
        let west = shift("STANDARD", "20071104T020000", "-0500", &yearly("1SU", 11)) + &shift("DAYLIGHT", "20070311T020000", "-0400", &yearly("2SU", 3));
        assert_eq!((hour(zone(&west, "20260117")), hour(zone(&west, "20260717"))), (17 * 60, 16 * 60));
        // A renunțat la ora de vară.
        let ended = shift("DAYLIGHT", "20050327T030000", "+0300", "RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3;UNTIL=20160327T010000Z\r\n") + &shift("STANDARD", "20160907T000000", "+0300", "");
        assert_eq!(hour(zone(&ended, "20260117")), 9 * 60);
        // Ce nu se înțelege nu se ghicește.
        for unclear in [
            shift("STANDARD", "16010101T030000", "+0200", "RRULE:FREQ=YEARLY;BYMONTH=10;BYMONTHDAY=25\r\n") + &shift("DAYLIGHT", "16010101T030000", "+0300", &yearly("-1SU", 3)),
            shift("STANDARD", "16010101T030000", "+0200", "RDATE:20261025T040000\r\n"),
            shift("STANDARD", "16010101T030000", "două", ""),
            shift("STANDARD", "20300101T030000", "+0200", ""),
            String::new(),
        ] {
            assert_eq!(zone(&unclear, "20260117"), Moment::Unplaced(unix(2026, 1, 17, 12, 0), "Al meu".into()), "{unclear}");
        }
    }

    #[test]
    fn a_zone_name_never_reaches_the_disk() {
        for name in ["/etc/passwd", "../../x", "/usr/share/zoneinfo/../../../etc/passwd", "Europe/../x", ":Europe/Bucharest", "EET-2EEST", "+05:00", "Mars/Olympus", "a/b/c/d", "/", "Europe/"] {
            assert!(known_zone(name).is_none(), "{name}");
            let line = format!("DTSTART;TZID=\"{name}\":20260717T140000");
            assert_eq!(start(&line), Moment::Unplaced(unix(2026, 7, 17, 14, 0), name.into()), "{name}");
        }
    }

    #[test]
    fn days_and_lengths() {
        let span = |lines: &str| {
            let i = parse(&event("REQUEST", lines)).unwrap();
            (i.start, i.end)
        };
        let day = |d| Moment::Day(unix(2026, 12, d, 0, 0));
        assert_eq!(span("DTSTART;VALUE=DATE:20261217\r\nDTEND;VALUE=DATE:20261218"), (day(17), None));
        assert_eq!(span("DTSTART;VALUE=DATE:20261217\r\nDTEND;VALUE=DATE:20261220"), (day(17), Some(day(19))));
        assert_eq!(span("DTSTART:20261217\r\nDURATION:P2D"), (day(17), Some(day(18))));
        let from = unix(2026, 12, 17, 14, 0);
        for (length, seconds) in [("P1DT2H30M", DAY + 9000), ("PT45M", 2700), ("P1W", 7 * DAY), ("+PT30S", 30)] {
            assert_eq!(span(&format!("DTSTART:20261217T140000Z\r\nDURATION:{length}")), (Moment::At(from), Some(Moment::At(from + seconds))), "{length}");
        }
        for bad in ["DURATION:-PT1H", "DURATION:ceva", "DTEND:20261217T130000Z", "DTEND:20261217T140000Z", "DTEND:20261218", "X-NIMIC:1"] {
            assert_eq!(span(&format!("DTSTART:20261217T140000Z\r\n{bad}")).1, None, "{bad}");
        }
        // O zi după ceas are 23 de ore când se schimbă ora.
        let (start, end) = span("DTSTART;TZID=Europe/Bucharest:20260328T140000\r\nDURATION:P1D");
        assert_eq!(at(&end.unwrap()) - at(&start), 23 * 3600);
        for bad in ["DTSTART:20261317T140000Z", "DTSTART:2026-12-17", "DTSTART:mâine", "DTSTART:20261217T14", "DTSTART:20261217T2500é0", "SUMMARY:x"] {
            assert_eq!(parse(&event("REQUEST", bad)), None, "{bad}");
        }
    }

    #[test]
    fn what_is_over() {
        let over = |lines: &str, now| parse(&event("REQUEST", lines)).unwrap().is_over(now);
        let (from, to) = (unix(2026, 12, 17, 14, 0), unix(2026, 12, 17, 15, 0));
        let one = "DTSTART:20261217T140000Z\r\nDTEND:20261217T150000Z";
        assert!(!over(one, from) && !over(one, to - 1) && over(one, to));
        assert!(!over("DTSTART:20261217", unix(2026, 12, 17, 9, 0)) && over("DTSTART:20261217", unix(2026, 12, 19, 0, 0)));
        let far = unix(2090, 1, 1, 0, 0);
        assert!(!over(&format!("{one}\r\nRRULE:FREQ=DAILY"), far) && !over(&format!("{one}\r\nRRULE:FREQ=DAILY;COUNT=2"), far));
        assert!(over(&format!("{one}\r\nRRULE:FREQ=DAILY;UNTIL=20270101T000000Z"), far));
        assert!(over("DTSTART;TZID=Undeva:20261217T140000", from + DAY) && !over("DTSTART;TZID=Undeva:20261217T140000", from));
    }

    #[test]
    fn repetitions() {
        let of = |rule: &str| {
            let r = repeat(rule, &TimeZone::utc());
            (r.every, r.interval, r.days, r.end)
        };
        let until = End::Until(Moment::At(unix(2027, 3, 3, 21, 59)));
        for (rule, wanted) in [
            ("FREQ=DAILY", (Every::Day, 1, vec![], End::Never)),
            ("FREQ=DAILY;BYDAY=MO,TU", (Every::Week, 1, vec![1, 2], End::Never)),
            ("freq=weekly;interval=2;byday=WE,MO,WE;WKST=SU", (Every::Week, 2, vec![1, 3], End::Never)),
            ("FREQ=WEEKLY;UNTIL=20270303T215900Z", (Every::Week, 1, vec![], until)),
            ("FREQ=WEEKLY;UNTIL=20270303", (Every::Week, 1, vec![], End::Until(Moment::Day(unix(2027, 3, 3, 0, 0))))),
            ("FREQ=MONTHLY;BYDAY=1MO;COUNT=10", (Every::Month, 1, vec![], End::Times(10))),
            ("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1", (Every::Month, 1, vec![], End::Never)),
            ("FREQ=YEARLY;BYMONTH=12;BYMONTHDAY=17", (Every::Year, 1, vec![], End::Never)),
            ("FREQ=YEARLY;BYMONTH=1,7", (Every::Other, 1, vec![], End::Never)),
            ("FREQ=MONTHLY;BYMONTHDAY=1,15", (Every::Other, 1, vec![], End::Never)),
            ("FREQ=WEEKLY;BYDAY=XX", (Every::Other, 1, vec![], End::Never)),
            ("FREQ=HOURLY;INTERVAL=0", (Every::Other, 1, vec![], End::Never)),
            ("", (Every::Other, 1, vec![], End::Never)),
        ] {
            assert_eq!(of(rule), wanted, "{rule}");
        }
    }

    #[test]
    fn repetitions_from_another_zone() {
        // La ora 17:00 din California e deja ziua următoare în cea mai mare parte a lumii.
        let of = |hour: &str, rule: &str| {
            let i = parse(&event("REQUEST", &format!("DTSTART;TZID=America/Los_Angeles:20261217T{hour}\r\nRRULE:{rule}"))).unwrap();
            (at(&i.start), i.repeat.unwrap())
        };
        let local = |time: i64| DateTime::from_unix_local(time).unwrap();
        let (start, r) = of("170000", "FREQ=WEEKLY;BYDAY=TH");
        assert_eq!(r.days, [local(start).day_of_week()]);
        let (_, r) = of("170000", "FREQ=WEEKLY;BYDAY=TH,SU");
        let shift = local(start).day_of_week() - 4;
        assert_eq!(r.days, if shift == 0 { [4, 7] } else { [1, 5] });
        // Ultima e joi, 11 martie, oricum ar fi scris UNTIL.
        for until in ["20270312T075959Z", "20270311T235959Z", "20270311T170000Z", "20270311", "20270311T090000", "20270312T165959Z"] {
            let (_, r) = of("090000", &format!("FREQ=WEEKLY;BYDAY=TH;UNTIL={until}"));
            assert_eq!(r.end, End::Until(Moment::At(unix(2027, 3, 11, 17, 0))), "{until}");
        }
    }

    #[test]
    fn the_whole_event_comes_before_its_changed_dates() {
        let whole = "UID:e1@x\r\nDTSTART:20261217T140000Z\r\nSUMMARY:Tot\r\nRRULE:FREQ=DAILY";
        let one = "UID:e1@x\r\nRECURRENCE-ID:20261218T140000Z\r\nDTSTART:20261218T160000Z\r\nSUMMARY:Una";
        let both = |a: &str, b: &str| parse(&format!("BEGIN:VCALENDAR\nMETHOD:REQUEST\nBEGIN:VEVENT\n{a}\nEND:VEVENT\nBEGIN:VEVENT\n{b}\nEND:VEVENT\nEND:VCALENDAR")).unwrap();
        for i in [both(whole, one), both(one, whole)] {
            assert!(i.title == "Tot" && i.varies && i.instance.is_empty());
        }
        let i = parse(&format!("BEGIN:VCALENDAR\nBEGIN:VEVENT\n{one}\nEND:VEVENT\nEND:VCALENDAR")).unwrap();
        assert_eq!((i.title.as_str(), i.instance.as_str(), i.varies, i.method), ("Una", "20261218T140000Z", false, Method::Other));
        let two = both(whole, &one.replace("e1@x", "altul@x"));
        assert!(!two.varies && two.more && !both(whole, one).more);
        assert!(parse(&event("REQUEST", "DTSTART:20261217\r\nSTATUS:CANCELLED")).unwrap().cancelled);
        assert!(parse(&event("cancel", "DTSTART:20261217")).unwrap().cancelled);
    }

    #[test]
    fn hostile_and_broken_text() {
        for bad in ["", "BEGIN:VCALENDAR", "BEGIN:VCALENDAR\nBEGIN:VTODO\nDTSTART:20261217\nEND:VTODO\nEND:VCALENDAR", "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART:20261217\nEND:VCALENDAR", "END:VEVENT\nEND:VCALENDAR", "<html></html>"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
        // Numele cu ghilimele pot avea orice semn.
        let i = parse(&event("REQUEST", "DTSTART:20261217\r\nORGANIZER;CN=\"Pop; Ana: X\";X=1:mailto:ana@x.ro\r\nATTENDEE;EMAIL=eu@x.ro:urn:uuid:1\r\nSUMMARY:Bun\u{202E}venit\\, \\; \\\\ \\nla noi")).unwrap();
        assert_eq!((i.organizer.name.as_str(), i.organizer.email.as_str(), i.people[0].email.as_str()), ("Pop; Ana: X", "ana@x.ro", "eu@x.ro"));
        assert_eq!(i.title, "Bunvenit, ; \\ la noi");
        // Orice tăietură: fără panică.
        for end in (0..GOOGLE.len()).filter(|end| GOOGLE.is_char_boundary(*end)) {
            assert!(parse(&GOOGLE[..end]).is_none() || GOOGLE[..end].contains("END:VEVENT"));
        }
        // Mult, dar mărginit.
        let people = "ATTENDEE:mailto:a@x.ro\r\n".repeat(10_000);
        assert_eq!(parse(&event("REQUEST", &format!("{people}DTSTART:20261217"))).unwrap().people.len(), 10_000);
        assert_eq!(parse(&event("REQUEST", &format!("{people}{people}DTSTART:20261217"))), None);
        assert!(parse(&event("REQUEST", &format!("{}DTSTART:20261217", "BEGIN:X\r\n".repeat(9_000)))).is_none());
    }

    #[test]
    fn a_letter_cut_by_a_fold() {
        let whole = "SUMMARY:Ședință";
        for at in 1..whole.len() {
            let folded = [&whole.as_bytes()[..at], b"\r\n ", &whole.as_bytes()[at..], b"\r\nUID:1"].concat();
            assert_eq!(String::from_utf8(unfolded(&folded)).unwrap(), "SUMMARY:Ședință\r\nUID:1", "{at}");
        }
    }

    #[test]
    fn the_reply_keeps_the_organizers_lines() {
        for answer in Answer::ALL {
            let text = reply(GOOGLE, "eu@example.com", "Ștefan \"Țîr\r\nlea\"", answer, NOW).unwrap();
            assert!(text.lines().all(|l| l.len() <= 75) && !text.replace("\r\n", "").contains(['\r', '\n']));
            let i = parse(&text).unwrap();
            assert_eq!((i.method, i.people.len(), i.people[0].status), (Method::Reply, 1, Some(answer)));
            assert_eq!((i.people[0].name.as_str(), i.people[0].email.as_str()), ("Ștefan Țîr lea", "eu@example.com"));
            assert_eq!(answered(&text), Some(("7kukuqrfedlm2f9t0vr2eo0t8k@google.com".into(), String::new(), 1, answer)));
            assert_eq!(Some(i.start), parse(GOOGLE).map(|i| i.start));
            let unfolded = text.replace("\r\n ", "");
            for line in ["METHOD:REPLY", "UID:7kukuqrfedlm2f9t0vr2eo0t8k@google.com", "SEQUENCE:1", "ORGANIZER;CN=Ana Pop:mailto:ana@firma.example", "DTSTART;TZID=Europe/Bucharest:20261217T140000", "BEGIN:VTIMEZONE", "TZNAME:GMT+3", "DTSTAMP:20251217T193320Z", "SUMMARY:Ședință de proiect"] {
                assert_eq!(unfolded.lines().filter(|l| *l == line).count(), 1, "{line}\n{unfolded}");
            }
            for absent in ["RRULE:FREQ=WEEKLY", "VALARM", "DESCRIPTION", "Sala 2"] {
                assert!(!text.contains(absent), "{absent}");
            }
        }
        // Adresa rămâne scrisă ca în invitație.
        assert!(reply(&outlook("20261217"), "eu@example.com", "", Answer::Yes, NOW).unwrap().contains("ATTENDEE;PARTSTAT=ACCEPTED:MAILTO:Eu@Example.com\r\n"));
        let one = event("REQUEST", "DTSTART:20261218T160000Z\r\nRECURRENCE-ID;TZID=Europe/Bucharest:20261218T140000\r\nORGANIZER:mailto:a@x.ro\r\nATTENDEE:mailto:eu@x.ro");
        let text = reply(&one, "eu@x.ro", "Eu", Answer::No, NOW).unwrap();
        assert!(text.contains("\r\nRECURRENCE-ID;TZID=Europe/Bucharest:20261218T140000\r\n"));
        assert_eq!(answered(&text), Some(("e1@x".into(), "20261218T140000".into(), 0, Answer::No)));
    }

    #[test]
    fn a_reply_cannot_be_made_up_or_injected() {
        assert_eq!(reply(GOOGLE, "strain@example.com", "", Answer::Yes, NOW), None);
        let lines = "DTSTART:20261217\r\nORGANIZER:mailto:a@x.ro\r\nATTENDEE:mailto:eu@x.ro";
        assert_eq!(reply(&event("REQUEST", lines).replace("e1@x", ""), "eu@x.ro", "", Answer::Yes, NOW), None);
        assert_eq!(reply(&event("REQUEST", &lines.replace("ORGANIZER", "X")), "eu@x.ro", "", Answer::Yes, NOW), None);
        // Un CR singur, în titlu sau în nume, nu face un rând nou.
        let text = reply(&event("REQUEST", &format!("{lines}\r\nSUMMARY:a\rATTENDEE:mailto:b@x.ro")), "eu@x.ro", "Eu\rUID:2\nUID:3", Answer::Yes, NOW).unwrap();
        assert!(!text.replace("\r\n", "").contains(['\r', '\n']));
        assert_eq!((text.matches("\r\nATTENDEE").count(), text.matches("\r\nUID").count()), (1, 1));
        assert_eq!((answered(GOOGLE), answered("")), (None, None));
    }
}
