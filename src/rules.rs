//! Regulile simple pentru mesajele noi din Inbox: o condiție și o acțiune.

use crate::text;

/// Cât de vechi poate fi un mesaj ca o regulă să se mai ocupe de el (secunde). Ce s-a mutat deja se
/// ține minte mai mult, deci un mesaj uitat nu se mai mută a doua oară.
pub const REACH: i64 = 30 * 86_400;
/// Cu cât poate rămâne în urmă ceasul serverului.
const SLACK: i64 = 300;

/// Unde se caută `Rule::value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    From,
    Subject,
}

impl Field {
    /// Numele din baza de date.
    pub fn id(self) -> &'static str {
        match self {
            Self::From => "from",
            Self::Subject => "subject",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        [Self::From, Self::Subject].into_iter().find(|f| f.id() == id)
    }
}

/// Ce face o regulă. Ștergerea și Spamul lipsesc intenționat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Mută în dosarul cu acest nume de pe server, al contului regulii.
    Folder(String),
    Archive,
    Seen,
    Star,
}

impl Action {
    /// Numele din baza de date.
    pub fn id(&self) -> &'static str {
        match self {
            Self::Folder(_) => "folder",
            Self::Archive => "archive",
            Self::Seen => "seen",
            Self::Star => "star",
        }
    }

    /// `folder` contează doar pentru mutarea într-un dosar.
    pub fn from_id(id: &str, folder: String) -> Option<Self> {
        [Self::Folder(folder), Self::Archive, Self::Seen, Self::Star].into_iter().find(|a| a.id() == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// 0 până la prima salvare. Dintre două mutări, câștigă regula mai veche, cu id-ul mai mic; când
    /// condiția e aceeași, cea mai nouă.
    pub id: i64,
    pub field: Field,
    pub value: String,
    pub action: Action,
    /// None înseamnă toate conturile.
    pub account: Option<i64>,
    /// Secunde Unix; mesajele primite înainte nu se ating.
    pub created: i64,
}

impl Rule {
    /// Se potrivește cu un mesaj de la acest expeditor, cu acest subiect?
    pub fn matches(&self, name: &str, address: &str, subject: &str) -> bool {
        let value = &self.value;
        match (self.field, value.split_once('@')) {
            (Field::Subject, _) => text::contains(subject, value),
            // „@domeniu.ro”: domeniul și subdomeniile lui.
            (Field::From, Some(("", domain))) => {
                let (address, domain) = (address.to_lowercase(), domain.to_lowercase());
                let host = address.rsplit_once('@').map_or("", |(_, host)| host);
                host.strip_suffix(&domain).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
            }
            (Field::From, Some(_)) => address.to_lowercase() == value.to_lowercase(),
            (Field::From, None) => text::contains(name, value) || text::contains(address, value),
        }
    }

    /// Aceeași condiție, poate pentru alt cont. Compară ca baza de date.
    pub fn same_condition(&self, other: &Self) -> bool {
        self.field == other.field && self.value.eq_ignore_ascii_case(&other.value)
    }

    /// Cel mai vechi mesaj de care se mai ocupă regula.
    pub fn oldest(&self, now: i64) -> i64 {
        (self.created - SLACK).max(now - REACH)
    }

    /// Un mesaj primit la `date` e destul de nou pentru regulă?
    pub fn reaches(&self, date: i64, now: i64) -> bool {
        date >= self.oldest(now)
    }
}

/// Textul unei condiții, curățat; None dacă e prea scurt sau nu s-ar potrivi niciodată.
pub fn check(field: Field, value: &str) -> Option<String> {
    let value = text::header_line(value, usize::MAX);
    let whole = match value.rsplit_once('@').filter(|_| field == Field::From) {
        Some((local, domain)) => !value.contains(' ') && !local.contains('@') && !domain.is_empty() && !domain.starts_with('.'),
        None => true,
    };
    (whole && value.chars().count() >= 2).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_match_what_they_say() {
        let mail = ("Ana Țepeș", "Ana@Mail.x.ro", "Factura pe luna mărțișor");
        for (field, value, expected) in [
            (Field::From, "ana@mail.X.ro", true),
            (Field::From, "ana@x.ro", false),
            (Field::From, "na@mail.x.ro", false),
            (Field::From, "@mail.x.ro", true),
            (Field::From, "@X.ro", true),
            (Field::From, "@il.x.ro", false),
            (Field::From, "@ro.ro", false),
            (Field::From, "tepes", true),
            (Field::From, "mail.x", true),
            (Field::From, "factura", false),
            (Field::Subject, "MARTISOR", true),
            (Field::Subject, "pe luna", true),
            (Field::Subject, "ana", false),
        ] {
            let rule = Rule { id: 0, field, value: value.into(), action: Action::Star, account: None, created: 0 };
            assert_eq!(rule.matches(mail.0, mail.1, mail.2), expected, "{value}");
            assert!(!rule.matches("", "", ""), "{value}");
        }
        let near = Rule { id: 0, field: Field::From, value: "@x.ro".into(), action: Action::Star, account: None, created: 0 };
        assert!(!near.matches("", "ana@ax.ro", ""));
        assert!(near.matches("", "ana@x.ro", ""));
    }

    #[test]
    fn useless_conditions_are_refused() {
        for wrong in ["", " a ", "@", "ana@", "@.ro", "Ana <ana@x.ro>", "a@b@c.ro"] {
            assert_eq!(check(Field::From, wrong), None, "{wrong}");
        }
        assert_eq!(check(Field::From, " @x.ro\n").as_deref(), Some("@x.ro"));
        assert_eq!(check(Field::From, "Ana  Pop").as_deref(), Some("Ana Pop"));
        assert_eq!(check(Field::Subject, "ofertă @ birou").as_deref(), Some("ofertă @ birou"));
        assert_eq!(check(Field::Subject, "é"), None);
    }

    #[test]
    fn only_recent_mail_is_reached() {
        let day = 86_400;
        let rule = Rule { id: 0, field: Field::From, value: "ana".into(), action: Action::Star, account: None, created: 100 * day };
        assert!(rule.reaches(100 * day - 60, 101 * day)); // ceasul serverului e puțin în urmă
        assert!(!rule.reaches(99 * day, 101 * day));
        assert!(!rule.reaches(101 * day, 140 * day));
    }
}
