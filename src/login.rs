//! Cum intră un cont pe serverele lui.

/// Felul conectării, salvat odată cu contul. Secretul stă în keyring.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Login {
    #[default]
    Password,
    /// Pe pagina furnizorului; în keyring stă jetonul de reînnoire.
    Browser,
    /// Prin contul cu acest id din Setările sistemului.
    System(String),
}

impl Login {
    /// Numele din baza de date.
    pub fn id(&self) -> String {
        match self {
            Self::Password => "password".to_owned(),
            Self::Browser => "browser".to_owned(),
            Self::System(id) => format!("goa:{id}"),
        }
    }

    pub fn from_id(id: &str) -> Self {
        match (id, id.strip_prefix("goa:")) {
            ("browser", _) => Self::Browser,
            (_, Some(id)) if !id.is_empty() => Self::System(id.to_owned()),
            _ => Self::Password,
        }
    }
}

/// Ce se arată serverului acum.
#[expect(dead_code)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_survives_the_database() {
        for login in [Login::Password, Login::Browser, Login::System("account_1:2".into())] {
            assert_eq!(Login::from_id(&login.id()), login);
        }
        for unknown in ["", "goa:", "altceva"] {
            assert_eq!(Login::from_id(unknown), Login::Password);
        }
    }

    #[test]
    fn a_secret_is_never_printed() {
        assert_eq!(format!("{:?}", [Proof::Password("abc".into()), Proof::Token("abc".into())]), "[password, token]");
    }
}
