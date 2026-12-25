//! Setările cunoscute ale furnizorilor de email.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Gmail,
    ICloud,
    Yahoo,
    Other,
}

pub struct Server {
    pub host: &'static str,
    pub port: u16,
}

impl Provider {
    pub const ALL: [Provider; 4] = [Self::Gmail, Self::ICloud, Self::Yahoo, Self::Other];

    /// Identificator stabil, salvat în baza de date.
    pub fn id(self) -> &'static str {
        match self {
            Self::Gmail => "gmail",
            Self::ICloud => "icloud",
            Self::Yahoo => "yahoo",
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
            Self::Other => tr!("Alt furnizor"),
        }
    }

    /// „În Gmail rămân toate.”
    pub fn place(self) -> &'static str {
        match self {
            // traducere: în locul numelui din „În … rămân toate.”
            Self::Other => tr!("contul de pe server"),
            known => known.label(),
        }
    }

    pub fn imap(self) -> Option<Server> {
        let host = match self {
            Self::Gmail => "imap.gmail.com",
            Self::ICloud => "imap.mail.me.com",
            Self::Yahoo => "imap.mail.yahoo.com",
            Self::Other => return None,
        };
        Some(Server { host, port: 993 })
    }

    pub fn smtp(self) -> Option<Server> {
        let (host, port) = match self {
            Self::Gmail => ("smtp.gmail.com", 465),
            Self::ICloud => ("smtp.mail.me.com", 587),
            Self::Yahoo => ("smtp.mail.yahoo.com", 465),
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
            Self::Other => None,
        }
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
}
