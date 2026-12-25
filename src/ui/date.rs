//! Date scurte în română, pentru lista de mesaje.

use gtk::glib::DateTime;

const DAYS: [&str; 7] = ["luni", "marți", "miercuri", "joi", "vineri", "sâmbătă", "duminică"];
const MONTHS: [&str; 12] = [
    "ian.", "feb.", "mar.", "apr.", "mai", "iun.", "iul.", "aug.", "sept.", "oct.", "nov.", "dec.",
];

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
        let (d, m, y) = (date.day_of_month(), date.month(), date.year());
        return if y == now.year() {
            format!("{d} {}", MONTHS[m as usize - 1])
        } else {
            format!("{d:02}.{m:02}.{y}")
        };
    }
    if since(0) {
        format!("{:02}:{:02}", date.hour(), date.minute())
    } else if since(1) {
        "ieri".into()
    } else {
        DAYS[date.day_of_week() as usize - 1].into()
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
        "mâine".to_owned()
    } else if before(7) {
        DAYS[date.day_of_week() as usize - 1].to_owned()
    } else {
        let day = format!("{} {}", date.day_of_month(), MONTHS[date.month() as usize - 1]);
        if date.year() == now.year() || before(180) { day } else { format!("{day} {}", date.year()) }
    };
    format!("{day}, {}", time(&date))
}

/// Grupurile din „Amânate”, după cât mai e până se întorc mesajele.
pub const RETURNS: [&str; 4] = ["Azi", "Mâine", "În următoarele zile", "Mai târziu"];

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

pub const SECTIONS: [&str; 4] = ["Azi", "Ieri", "Săptămâna aceasta", "Mai vechi"];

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
    let full = long(unix);
    full.split_once(", ").map(|(_, rest)| rest.to_owned()).unwrap_or(full)
}

/// „10:43”
pub fn time(now: &DateTime) -> String {
    format!("{:02}:{:02}", now.hour(), now.minute())
}

/// „23.12.2026” → miezul nopții acelei zile.
pub fn parse_day(text: &str) -> Option<DateTime> {
    let parts: Vec<i32> = text.trim().split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [d, m, y] = parts[..] else { return None };
    DateTime::from_local(y, m, d, 0, 0, 0.0).ok()
}

pub fn numeric(date: &DateTime) -> String {
    format!("{:02}.{:02}.{}", date.day_of_month(), date.month(), date.year())
}

/// „1–23 dec.” sau „28 nov. – 3 dec.”
pub fn range(from: &DateTime, to: &DateTime) -> String {
    let month = |d: &DateTime| MONTHS[d.month() as usize - 1];
    if from.month() == to.month() && from.year() == to.year() {
        format!("{}–{} {}", from.day_of_month(), to.day_of_month(), month(to))
    } else {
        format!("{} {} – {} {}", from.day_of_month(), month(from), to.day_of_month(), month(to))
    }
}

/// „marți, 14 mar. 2025, 10:42”
pub fn long(unix: i64) -> String {
    let Ok(d) = DateTime::from_unix_local(unix) else {
        return String::new();
    };
    format!(
        "{}, {} {} {}, {:02}:{:02}",
        DAYS[d.day_of_week() as usize - 1],
        d.day_of_month(),
        MONTHS[d.month() as usize - 1],
        d.year(),
        d.hour(),
        d.minute()
    )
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
}
