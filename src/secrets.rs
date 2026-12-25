//! Parolele stau în keyring-ul sistemului (Secret Service), niciodată în baza de date.

use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use crate::imap::MailError;

pub enum Secrets {
    Keyring,
    #[cfg(test)]
    Memory(std::cell::RefCell<std::collections::HashMap<String, String>>),
}

impl Secrets {
    pub async fn get(&self, email: &str) -> Result<String, MailError> {
        match self {
            Self::Keyring => {
                let keyring = open().await?;
                let items = keyring
                    .search_items(&attributes(email))
                    .await
                    .map_err(keyring_error)?;
                let item = items.first().ok_or(MailError::Auth)?;
                let secret = item.secret().await.map_err(keyring_error)?;
                String::from_utf8(secret.as_bytes().to_vec()).map_err(|_| MailError::Auth)
            }
            #[cfg(test)]
            Self::Memory(map) => map.borrow().get(email).cloned().ok_or(MailError::Auth),
        }
    }

    pub async fn set(&self, email: &str, password: &str) -> Result<(), MailError> {
        match self {
            Self::Keyring => open()
                .await?
                .create_item(
                    &format!("RimiMail: {email}"),
                    &attributes(email),
                    password,
                    true,
                )
                .await
                .map_err(keyring_error),
            #[cfg(test)]
            Self::Memory(map) => {
                map.borrow_mut().insert(email.into(), password.into());
                Ok(())
            }
        }
    }

    pub async fn delete(&self, email: &str) -> Result<(), MailError> {
        match self {
            Self::Keyring => open()
                .await?
                .delete(&attributes(email))
                .await
                .map_err(keyring_error),
            #[cfg(test)]
            Self::Memory(map) => {
                map.borrow_mut().remove(email);
                Ok(())
            }
        }
    }
}

async fn open() -> Result<oo7::Keyring, MailError> {
    /// Când a închis utilizatorul fereastra de deblocare. Conturile care așteptau la rând
    /// primesc același răspuns, în loc să deschidă fiecare încă una.
    static DISMISSED: Mutex<Option<Instant>> = Mutex::const_new(None);
    let keyring = oo7::Keyring::new().await.map_err(keyring_error)?;
    let mut dismissed = DISMISSED.lock().await;
    if dismissed.is_some_and(|at| at.elapsed() < Duration::from_secs(2)) {
        return Err(MailError::KeyringLocked);
    }
    let unlocked = keyring.unlock().await.map_err(keyring_error);
    *dismissed = matches!(unlocked, Err(MailError::KeyringLocked)).then(Instant::now);
    unlocked.map(|()| keyring)
}

fn attributes(email: &str) -> [(&'static str, String); 2] {
    [
        ("application", "runmail".to_owned()),
        ("account", email.to_lowercase()),
    ]
}

fn keyring_error(e: oo7::Error) -> MailError {
    match e {
        oo7::Error::DBus(oo7::dbus::Error::Dismissed) => MailError::KeyringLocked,
        e => MailError::Keyring(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dismissed_prompt_is_not_a_broken_keyring() {
        let dismissed = oo7::Error::DBus(oo7::dbus::Error::Dismissed);
        assert_eq!(keyring_error(dismissed), MailError::KeyringLocked);
        let other = oo7::Error::DBus(oo7::dbus::Error::Deleted);
        assert!(matches!(keyring_error(other), MailError::Keyring(_)));
    }
}
