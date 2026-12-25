//! Parolele stau în keyring-ul sistemului (Secret Service), niciodată în baza de date. Din Flatpak stau
//! într-un fișier criptat al aplicației, cu cheia dată de portalul „Secret”.

use std::sync::Arc;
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

struct Door {
    /// Când a închis utilizatorul fereastra de deblocare. Conturile care așteptau la rând
    /// primesc același răspuns, în loc să deschidă fiecare încă una.
    dismissed: Option<Instant>,
    /// Fișierul din Flatpak se deschide o singură dată: scris prin două locuri, ar refuza a doua scriere.
    file: Option<Arc<oo7::Keyring>>,
}

async fn open() -> Result<Arc<oo7::Keyring>, MailError> {
    static DOOR: Mutex<Door> = Mutex::const_new(Door { dismissed: None, file: None });
    let mut door = DOOR.lock().await;
    if let Some(file) = &door.file {
        return Ok(file.clone());
    }
    if door.dismissed.is_some_and(|at| at.elapsed() < Duration::from_secs(2)) {
        return Err(MailError::KeyringLocked);
    }
    let opened = unlocked().await.map_err(keyring_error);
    door.dismissed = matches!(opened, Err(MailError::KeyringLocked)).then(Instant::now);
    let keyring = Arc::new(opened?);
    if matches!(*keyring, oo7::Keyring::File(..)) {
        door.file = Some(keyring.clone());
    }
    Ok(keyring)
}

async fn unlocked() -> Result<oo7::Keyring, oo7::Error> {
    let keyring = oo7::Keyring::new().await?;
    keyring.unlock().await?;
    Ok(keyring)
}

fn attributes(email: &str) -> [(&'static str, String); 2] {
    [
        ("application", "runmail".to_owned()),
        ("account", email.to_lowercase()),
    ]
}

fn keyring_error(e: oo7::Error) -> MailError {
    use oo7::ashpd::{Error::Response, desktop::ResponseError::Cancelled};
    match e {
        oo7::Error::DBus(oo7::dbus::Error::Dismissed) => MailError::KeyringLocked,
        oo7::Error::File(e) if matches!(*e, oo7::file::Error::Portal(Response(Cancelled))) => MailError::KeyringLocked,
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
        let portal = oo7::ashpd::Error::Response(oo7::ashpd::desktop::ResponseError::Cancelled);
        assert_eq!(keyring_error(oo7::file::Error::Portal(portal).into()), MailError::KeyringLocked);
        let other = oo7::Error::DBus(oo7::dbus::Error::Deleted);
        assert!(matches!(keyring_error(other), MailError::Keyring(_)));
    }
}
