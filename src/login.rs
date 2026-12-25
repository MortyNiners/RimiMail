//! Cum intră un cont pe serverele lui.

/// Felul conectării, salvat odată cu contul. Secretul stă în keyring.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Login {
    #[default]
    Password,
    /// Pe pagina furnizorului; în keyring stă jetonul de reînnoire.
    Browser,
}

impl Login {
    /// Numele din baza de date.
    pub fn id(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Browser => "browser",
        }
    }

    pub fn from_id(id: &str) -> Self {
        if id == "browser" { Self::Browser } else { Self::Password }
    }
}

/// Ce se arată serverului acum.
#[derive(Clone)]
pub enum Proof {
    Password(String),
    Token(String),
}

/// Doar felul: valoarea nu are voie să ajungă în jurnal.
impl std::fmt::Debug for Proof {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Self::Password(_) => "password",
            Self::Token(_) => "token",
        })
    }
}

/// Ce trimite clientul la XOAUTH2, înainte de base64.
pub fn xoauth2(user: &str, token: &str) -> String {
    format!("user={user}\x01auth=Bearer {token}\x01\x01")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_survives_the_database() {
        for login in [Login::Password, Login::Browser] {
            assert_eq!(Login::from_id(login.id()), login);
        }
        for unknown in ["", "altceva"] {
            assert_eq!(Login::from_id(unknown), Login::Password);
        }
    }

    #[test]
    fn a_secret_is_never_printed() {
        assert_eq!(format!("{:?}", [Proof::Password("abc".into()), Proof::Token("abc".into())]), "[password, token]");
    }

    #[test]
    fn xoauth2_is_the_documented_one() {
        // Exemplul din documentația Google.
        let text = xoauth2("someuser@example.com", "ya29.vF9dft4qmTc2Nvb3RlckBhdHRhdmlzdGEuY29tCg");
        let coded = encodify::base64::STANDARD.encode(text);
        assert_eq!(coded, "dXNlcj1zb21ldXNlckBleGFtcGxlLmNvbQFhdXRoPUJlYXJlciB5YTI5LnZGOWRmdDRxbVRjMk52YjNSbGNrQmhkSFJoZG1semRHRXVZMjl0Q2cBAQ==");
    }
}
