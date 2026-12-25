//! Setările cunoscute ale furnizorilor de email.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Gmail,
    ICloud,
    Yahoo,
    /// Doar prin browser: Microsoft nu mai primește parole.
    Outlook,
    Other,
}

pub struct Server {
    pub host: &'static str,
    pub port: u16,
}

impl Provider {
    pub const ALL: [Provider; 5] = [Self::Gmail, Self::ICloud, Self::Yahoo, Self::Outlook, Self::Other];

    /// Identificator stabil, salvat în baza de date.
    pub fn id(self) -> &'static str {
        match self {
            Self::Gmail => "gmail",
            Self::ICloud => "icloud",
            Self::Yahoo => "yahoo",
            Self::Outlook => "outlook",
            Self::Other => "other",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|p| p.id() == id)
            .unwrap_or(Self::Other)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gmail => "Gmail",
            Self::ICloud => "iCloud",
            Self::Yahoo => "Yahoo",
            Self::Outlook => "Outlook",
            Self::Other => tr!("Alt furnizor"),
        }
    }

    pub fn imap(self) -> Option<Server> {
        let host = match self {
            Self::Gmail => "imap.gmail.com",
            Self::ICloud => "imap.mail.me.com",
            Self::Yahoo => "imap.mail.yahoo.com",
            Self::Outlook => "outlook.office365.com",
            Self::Other => return None,
        };
        Some(Server { host, port: 993 })
    }

    /// La Microsoft depinde de adresă: conturile de serviciu trimit prin alt server.
    pub fn smtp(self, email: &str) -> Option<Server> {
        let (host, port) = match self {
            Self::Gmail => ("smtp.gmail.com", 465),
            Self::ICloud => ("smtp.mail.me.com", 587),
            Self::Yahoo => ("smtp.mail.yahoo.com", 465),
            Self::Outlook if is_personal(email) => ("smtp-mail.outlook.com", 587),
            Self::Outlook => ("smtp.office365.com", 587),
            Self::Other => return None,
        };
        Some(Server { host, port })
    }

    /// Pagina de unde utilizatorul își creează o parolă de aplicație.
    pub fn app_password_url(self) -> Option<&'static str> {
        match self {
            Self::Gmail => Some("https://myaccount.google.com/apppasswords"),
            Self::ICloud => Some("https://account.apple.com/account/manage"),
            Self::Yahoo => Some("https://login.yahoo.com/account/security"),
            Self::Outlook | Self::Other => None,
        }
    }

    /// Serverul pune singur în Trimise mesajele plecate prin el; o copie pusă de noi ar fi a doua.
    pub fn keeps_sent(self) -> bool {
        matches!(self, Self::Gmail | Self::Yahoo | Self::Outlook)
    }

    /// Numele de utilizator de încercat la autentificare, în ordine.
    /// Apple recomandă partea dinainte de `@`, apoi adresa completă.
    pub fn usernames(self, email: &str) -> Vec<String> {
        match (self, email.split_once('@')) {
            (Self::ICloud, Some((local, _))) => vec![local.to_owned(), email.to_owned()],
            _ => vec![email.to_owned()],
        }
    }

    /// Google și Yahoo afișează parola de aplicație în grupuri separate prin
    /// spații, care nu fac parte din ea.
    pub fn clean_password(self, password: &str) -> String {
        match self {
            Self::Gmail | Self::Yahoo | Self::ICloud => password.split_whitespace().collect(),
            _ => password.to_owned(),
        }
    }
}

/// O adresă dată de Microsoft oamenilor, ca `ana@hotmail.co.uk`; altfel e a unei organizații.
pub fn is_personal(email: &str) -> bool {
    const NAMES: [&str; 6] = ["outlook", "hotmail", "live", "msn", "windowslive", "passport"];
    let domain = email.rsplit('@').next().unwrap_or_default().to_ascii_lowercase();
    let Some((name, end)) = domain.split_once('.') else { return false };
    let country = end.strip_prefix("com.").or_else(|| end.strip_prefix("co.")).unwrap_or(end);
    NAMES.contains(&name) && !country.contains('.') && country.len() <= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icloud_tries_short_name_first() {
        assert_eq!(
            Provider::ICloud.usernames("ana@icloud.com"),
            ["ana", "ana@icloud.com"]
        );
        assert_eq!(Provider::Gmail.usernames("ana@gmail.com"), ["ana@gmail.com"]);
    }

    #[test]
    fn app_password_spaces() {
        assert_eq!(Provider::Gmail.clean_password("abcd efgh "), "abcdefgh");
        assert_eq!(Provider::ICloud.clean_password(" abcd-efgh-ijkl "), "abcd-efgh-ijkl");
        assert_eq!(Provider::Other.clean_password("a b"), "a b");
    }

    #[test]
    fn every_provider_survives_the_database() {
        for p in Provider::ALL {
            assert_eq!(Provider::from_id(p.id()), p);
            assert_eq!((p.imap().is_none(), p.smtp("").is_none()), (p == Provider::Other, p == Provider::Other));
        }
        assert_eq!(Provider::ALL.map(Provider::keeps_sent), [true, false, true, true, false]);
    }

    #[test]
    fn work_accounts_send_through_another_server() {
        let host = |email| Provider::Outlook.smtp(email).unwrap().host;
        for email in ["ana@outlook.com", "Ana@Hotmail.co.uk", "ana@live.nl", "ana@outlook.com.br", "ana@msn.com"] {
            assert_eq!(host(email), "smtp-mail.outlook.com", "{email}");
        }
        for email in ["ana@firma.ro", "ana@firma.onmicrosoft.com", "ana@live.firma.com", "ana@outlook.company", "ana"] {
            assert_eq!(host(email), "smtp.office365.com", "{email}");
        }
    }
}
