//! Datele, scrise în limba interfeței. Ora are mereu 24 de ore.

use gtk::glib::DateTime;

/// Elementul `at`, de la 1, dintr-o listă tradusă ca un singur text cu „|”.
pub(super) fn item(list: &'static str, at: i32) -> &'static str {
    usize::try_from(at - 1).ok().and_then(|at| list.split('|').nth(at)).unwrap_or_default()
}

fn weekday(date: &DateTime) -> &'static str {
    weekday_name(date.day_of_week())
}

/// 1 = luni.
pub(super) fn weekday_name(day: i32) -> &'static str {
    item(tr!("luni|marți|miercuri|joi|vineri|sâmbătă|duminică"), day)
}

/// „mar.”
fn month(date: &DateTime) -> &'static str {
    item(tr!("ian.|feb.|mar.|apr.|mai|iun.|iul.|aug.|sept.|oct.|nov.|dec."), date.month())
}

/// „14 mar.”
fn day_month(date: &DateTime) -> String {
    trf!("{day} {month}", day = date.day_of_month(), month = month(date))
}

/// „14 mar. 2025”
pub(super) fn day_month_year(date: &DateTime) -> String {
    trf!("{day} {month} {year}", day = date.day_of_month(), month = month(date), year = date.year())
}

pub fn now() -> Option<DateTime> {
    DateTime::now_local().ok()
}

/// Miezul nopții de acum `days` zile, în secunde Unix.
pub fn midnight(now: &DateTime, days: i32) -> Option<i64> {
    let day = now.add_days(-days).ok()?;
    DateTime::from_local(day.year(), day.month(), day.day_of_month(), 0, 0, 0.0)
        .ok()
        .map(|d| d.to_unix())
}

/// „10:42”, „ieri”, „marți”, „14 mar.” sau „14.03.2025”.
pub fn short(unix: i64, now: &DateTime) -> String {
    let Ok(date) = DateTime::from_unix_local(unix) else {
        return String::new();
    };
    let since = |days| midnight(now, days).is_some_and(|m| unix >= m);
    if since(-1) || !since(6) {
        return if date.year() == now.year() { day_month(&date) } else { numeric(&date) };
    }
    if since(0) {
        time(&date)
    } else if since(1) {
        tr!("ieri").to_owned()
    } else {
        weekday(&date).to_owned()
    }
}

/// Când se întoarce un mesaj amânat: „14:00”, „mâine, 08:00”, „luni, 08:00”, „4 ian., 08:00”.
pub fn ahead(unix: i64, now: &DateTime) -> String {
    let Ok(date) = DateTime::from_unix_local(unix) else {
        return String::new();
    };
    let before = |days: i32| midnight(now, -days).is_some_and(|m| unix < m);
    let day = if before(1) {
        return time(&date);
    } else if before(2) {
        tr!("mâine").to_owned()
    } else if before(7) {
        weekday(&date).to_owned()
    } else if date.year() == now.year() || before(180) {
        day_month(&date)
    } else {
        day_month_year(&date)
    };
    trf!("{date}, {time}", date = day, time = time(&date))
}

/// Grupurile din „Amânate”, după cât mai e până se întorc mesajele. Se citesc cu `i18n::of`.
pub const RETURNS: [&str; 4] = [mark!("Azi"), mark!("Mâine"), mark!("În următoarele zile"), mark!("Mai târziu")];

/// Indexul din `RETURNS`.
pub fn returns(unix: i64, now: &DateTime) -> usize {
    [1, 2, 7].iter().position(|days| midnight(now, -days).is_some_and(|m| unix < m)).unwrap_or(3)
}

/// „8”, „08:30” sau „8.30” → ora și minutul.
pub fn parse_time(text: &str) -> Option<(i32, i32)> {
    let text = text.trim();
    let (hour, minute) = text.split_once([':', '.']).unwrap_or((text, "0"));
    let part = |t: &str| ((1..=2).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit())).then(|| t.parse::<u8>().ok()).flatten().map(i32::from);
    Some((part(hour)?, part(minute)?)).filter(|(h, m)| *h < 24 && *m < 60)
}

/// Grupurile din listă. Se citesc cu `i18n::of`.
pub const SECTIONS: [&str; 4] = [mark!("Azi"), mark!("Ieri"), mark!("Săptămâna aceasta"), mark!("Mai vechi")];

/// De când încep „Azi”, „Ieri” și „Săptămâna aceasta” (ultimele 7 zile), în secunde Unix.
pub fn days(now: &DateTime) -> [i64; 3] {
    [0, 1, 6].map(|days| midnight(now, days).unwrap_or(i64::MAX))
}

/// Indexul din SECTIONS pentru o dată; `days` vine din funcția cu același nume.
pub fn section(unix: i64, days: &[i64; 3]) -> usize {
    days.iter().position(|start| unix >= *start).unwrap_or(3)
}

/// „14 mar. 2025, 10:42”
pub fn medium(unix: i64) -> String {
    DateTime::from_unix_local(unix).map_or_else(|_| String::new(), |d| trf!("{date}, {time}", date = day_month_year(&d), time = time(&d)))
}

/// „10:43”
pub fn time(now: &DateTime) -> String {
    format!("{:02}:{:02}", now.hour(), now.minute())
}

/// „23.12.2026”, „23/12/2026” sau „2026-12-23” → miezul nopții acelei zile.
pub fn parse_day(text: &str) -> Option<DateTime> {
    let parts: Vec<&str> = text.split(['.', '/', '-']).map(str::trim).collect();
    let numbers: Vec<i32> = parts.iter().map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [d, m, y] = numbers[..] else { return None };
    // Un an întreg la început înseamnă ordinea inversă.
    let (y, d) = if parts[0].len() == 4 { (d, y) } else { (y, d) };
    DateTime::from_local(y, m, d, 0, 0, 0.0).ok()
}

pub fn numeric(date: &DateTime) -> String {
    let two = |n: i32| format!("{n:02}");
    trf!("{d}.{m}.{y}", d = two(date.day_of_month()), m = two(date.month()), y = date.year())
}

/// „1–23 dec.” sau „28 nov. – 3 dec.”
pub fn range(from: &DateTime, to: &DateTime) -> String {
    if from.month() == to.month() && from.year() == to.year() {
        trf!("{from}–{to} {month}", from = from.day_of_month(), to = to.day_of_month(), month = month(to))
    } else {
        trf!("{from} – {to}", from = day_month(from), to = day_month(to))
    }
}

/// „marți, 14 mar. 2025, 10:42”
pub fn long(unix: i64) -> String {
    let Ok(d) = DateTime::from_unix_local(unix) else {
        return String::new();
    };
    trf!("{weekday}, {date}, {time}", weekday = weekday(&d), date = day_month_year(&d), time = time(&d))
}

/// „joi, 17 dec. 2026, 14:00–15:00”, „joi, 17 dec. 2026, 22:00 – vineri, 18 dec. 2026, 02:00”; fără
/// ore, „joi, 17 dec. 2026 – vineri, 18 dec. 2026”.
pub fn span(from: &DateTime, to: Option<&DateTime>, hours: bool) -> String {
    let whole = |d: &DateTime| trf!("{weekday}, {date}", weekday = weekday(d), date = day_month_year(d));
    let with = |d: &DateTime, time: String| if hours { trf!("{date}, {time}", date = whole(d), time = time) } else { whole(d) };
    match to.filter(|to| *to > from) {
        None => with(from, time(from)),
        Some(to) if from.ymd() == to.ymd() => with(from, format!("{}–{}", time(from), time(to))),
        Some(to) => trf!("{from} – {to}", from = with(from, time(from)), to = with(to, time(to))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_dates() {
        let at = |y, m, d, h| DateTime::from_local(y, m, d, h, 5, 0.0).unwrap();
        let now = at(2025, 3, 14, 12); // vineri
        let s = |d: DateTime| short(d.to_unix(), &now);
        assert_eq!(s(at(2025, 3, 14, 9)), "09:05");
        assert_eq!(s(at(2025, 3, 13, 23)), "ieri");
        assert_eq!(s(at(2025, 3, 10, 9)), "luni");
        assert_eq!(s(at(2025, 3, 7, 9)), "7 mar.");
        assert_eq!(s(at(2024, 12, 1, 9)), "01.12.2024");
        assert_eq!(s(at(2025, 3, 15, 9)), "15 mar."); // dată din viitor
        let section = |d: DateTime| SECTIONS[section(d.to_unix(), &days(&now))];
        assert_eq!(section(at(2025, 3, 14, 0)), "Azi");
        assert_eq!(section(at(2025, 3, 13, 23)), "Ieri");
        assert_eq!(section(at(2025, 3, 8, 1)), "Săptămâna aceasta");
        assert_eq!(section(at(2025, 3, 7, 23)), "Mai vechi");
    }

    #[test]
    fn times_ahead() {
        let at = |y, m, d, h| DateTime::from_local(y, m, d, h, 0, 0.0).unwrap();
        let now = at(2026, 12, 24, 12); // joi
        let s = |d: DateTime| (ahead(d.to_unix(), &now), RETURNS[returns(d.to_unix(), &now)]);
        assert_eq!(s(at(2026, 12, 24, 15)), ("15:00".into(), "Azi"));
        assert_eq!(s(at(2026, 12, 25, 8)), ("mâine, 08:00".into(), "Mâine"));
        assert_eq!(s(at(2026, 12, 28, 8)), ("luni, 08:00".into(), "În următoarele zile"));
        assert_eq!(s(at(2026, 12, 31, 8)), ("31 dec., 08:00".into(), "Mai târziu"));
        assert_eq!(s(at(2027, 1, 4, 8)).0, "4 ian., 08:00");
        assert_eq!(s(at(2027, 9, 4, 8)).0, "4 sept. 2027, 08:00");
        assert_eq!(s(at(2026, 12, 24, 9)).1, "Azi"); // tocmai trebuia să se întoarcă
        assert_eq!((parse_time("8"), parse_time(" 08:30 "), parse_time("23.59")), (Some((8, 0)), Some((8, 30)), Some((23, 59))));
        for bad in ["", "24", "8:60", "8:", "opt", "8:5:1", "+8", "0800"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn ranges() {
        let day = |t| parse_day(t).unwrap();
        assert_eq!(range(&day("01.12.2026"), &day("23.12.2026")), "1–23 dec.");
        assert_eq!(range(&day("28.11.2026"), &day("3.12.2026")), "28 nov. – 3 dec.");
        assert_eq!(numeric(&day("3.2.2026")), "03.02.2026");
        assert!(parse_day("31.02.2026").is_none() && parse_day("azi").is_none());
    }

    #[test]
    fn spans_of_events() {
        let at = |d, h, m| DateTime::from_local(2026, 12, d, h, m, 0.0).unwrap();
        let (from, day) = (at(17, 14, 0), at(17, 0, 0));
        assert_eq!(span(&from, None, true), "joi, 17 dec. 2026, 14:00");
        assert_eq!(span(&from, Some(&at(17, 15, 30)), true), "joi, 17 dec. 2026, 14:00–15:30");
        assert_eq!(span(&from, Some(&at(18, 2, 0)), true), "joi, 17 dec. 2026, 14:00 – vineri, 18 dec. 2026, 02:00");
        assert_eq!(span(&from, Some(&from), true), "joi, 17 dec. 2026, 14:00");
        assert_eq!(span(&day, None, false), "joi, 17 dec. 2026");
        assert_eq!(span(&day, Some(&at(19, 0, 0)), false), "joi, 17 dec. 2026 – sâmbătă, 19 dec. 2026");
    }

    #[test]
    fn dates_in_every_language() {
        use crate::i18n::{LANGUAGES, testing::with};
        let day = DateTime::from_local(2026, 2, 3, 0, 0, 0.0).unwrap();
        for language in &LANGUAGES {
            let text = with(language.code, || numeric(&day));
            assert_eq!(with(language.code, || parse_day(&text)), Some(day.clone()), "{}: {text}", language.code);
        }
        assert_eq!(["de", "fr", "nl", "en", "ja"].map(|code| with(code, || numeric(&day))), ["03.02.2026", "03/02/2026", "03-02-2026", "2026-02-03", "2026-02-03"]);
        assert_eq!(parse_day(" 3. 2. 2026 "), Some(day.clone()));
        assert!(parse_day("2026-02").is_none() && parse_day("2026-13-01").is_none());
        let at = day.to_unix() + 9 * 3600;
        assert_eq!((long(at), medium(at)), ("marți, 3 feb. 2026, 09:00".into(), "3 feb. 2026, 09:00".into()));
        assert_eq!(with("en", || long(at)), "Tuesday, 3 Feb 2026, 09:00");
        assert_eq!((item("a|b", 0), item("a|b", 2), item("a|b", 3)), ("", "b", ""));
    }
}
