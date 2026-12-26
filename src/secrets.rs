//! Parolele stau în keyring-ul sistemului (Secret Service), niciodată în baza de date. Din Flatpak stau
//! într-un fișier criptat al aplicației, cu cheia dată de portalul „Secret”; unde portalul lipsește, tot în keyring.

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
                let keyring = open(&mut *DOOR.lock().await).await?;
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
            Self::Keyring => change(&DOOR, async |keyring| {
                keyring.create_item(&format!("RimiMail: {email}"), &attributes(email), password, true).await
            })
            .await,
            #[cfg(test)]
            Self::Memory(map) => {
                map.borrow_mut().insert(email.into(), password.into());
                Ok(())
            }
        }
    }

    pub async fn delete(&self, email: &str) -> Result<(), MailError> {
        match self {
            Self::Keyring => change(&DOOR, async |keyring| keyring.delete(&attributes(email)).await).await,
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

static DOOR: Mutex<Door> = Mutex::const_new(Door { dismissed: None, file: None });

/// După o scriere nereușită, fișierul ținut în memorie nu mai are nici parola veche: data viitoare se citește
/// din nou de pe disc. Schimbările merg pe rând, ca niciuna să nu scrie peste el copia aceea.
async fn change(door: &Mutex<Door>, work: impl AsyncFnOnce(&oo7::Keyring) -> Result<(), oo7::Error>) -> Result<(), MailError> {
    let mut door = door.lock().await;
    let keyring = open(&mut door).await?;
    let done = work(&keyring).await;
    if done.is_err() {
        door.file = None;
    }
    done.map_err(keyring_error)
}

async fn open(door: &mut Door) -> Result<Arc<oo7::Keyring>, MailError> {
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
    let keyring = match oo7::Keyring::new().await {
        Err(e) if no_portal(&e) => oo7::Keyring::host().await?,
        found => found?,
    };
    keyring.unlock().await?;
    Ok(keyring)
}

/// Portalul „Secret” lipsește, cu sau fără celelalte. oo7 ar trece singur la keyring, dar nu recunoaște răspunsul.
fn no_portal(e: &oo7::Error) -> bool {
    use oo7::ashpd::{Error::*, PortalError};
    use oo7::{file, zbus::fdo::Error::*};
    let oo7::Error::File(e) = e else { return false };
    let file::Error::Portal(Zbus(e) | Portal(PortalError::ZBus(e))) = &**e else { return false };
    matches!(e.clone().into(), InvalidArgs(_) | UnknownInterface(_) | UnknownMethod(_) | ServiceUnknown(_))
}

fn attributes(email: &str) -> [(&'static str, String); 2] {
    [
        ("application", "runmail".to_owned()),
        ("account", email.to_lowercase()),
    ]
}

fn keyring_error(e: oo7::Error) -> MailError {
    use oo7::ashpd::Error::Response;
    match e {
        oo7::Error::DBus(oo7::dbus::Error::Dismissed) => MailError::KeyringLocked,
        // GNOME răspunde „Other”, nu „Cancelled”, când fereastra de deblocare e închisă.
        oo7::Error::File(e) if matches!(*e, oo7::file::Error::Portal(Response(_))) => MailError::KeyringLocked,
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
        use oo7::ashpd::desktop::ResponseError;
        for refused in [ResponseError::Cancelled, ResponseError::Other] {
            let portal = oo7::ashpd::Error::Response(refused);
            assert_eq!(keyring_error(oo7::file::Error::Portal(portal).into()), MailError::KeyringLocked);
        }
        let other = oo7::Error::DBus(oo7::dbus::Error::Deleted);
        assert!(matches!(keyring_error(other), MailError::Keyring(_)));
    }

    #[test]
    fn a_missing_portal_is_told_from_a_broken_one() {
        use oo7::ashpd::{Error, PortalError};
        use oo7::zbus::{self, fdo};
        let error = |e: fdo::Error| oo7::Error::from(oo7::file::Error::Portal(Error::Zbus(zbus::Error::FDO(Box::new(e)))));
        let call = |e: fdo::Error| oo7::Error::from(oo7::file::Error::Portal(Error::Portal(PortalError::ZBus(zbus::Error::FDO(Box::new(e))))));
        let text = || "No such interface “org.freedesktop.portal.Secret”".to_owned();
        assert!(no_portal(&error(fdo::Error::InvalidArgs(text()))));
        // Fără niciun portal, eroarea vine abia de la apel.
        assert!(no_portal(&call(fdo::Error::ServiceUnknown(text()))));
        assert!(!no_portal(&call(fdo::Error::NoReply(text()))));
        assert!(!no_portal(&error(fdo::Error::NoReply(text()))));
        assert!(!no_portal(&oo7::Error::DBus(oo7::dbus::Error::Deleted)));
    }

    #[tokio::test]
    async fn a_failed_save_does_not_lose_the_old_password() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("rimimail-parole-{}", std::process::id()));
        let (dir, away) = (root.join("a"), root.join("b"));
        fs::create_dir_all(&dir).unwrap();
        let (path, key) = (dir.join("parole"), oo7::Secret::from(vec![7; 64]));
        let fresh = async || Some(Arc::new(oo7::Keyring::sandboxed_with_path(&path, key.clone()).await.unwrap()));
        let save = async |door: &Mutex<Door>, who: &str, password: &str| {
            change(door, async |k| k.create_item("RimiMail", &attributes(who), password, true).await).await
        };
        let door = Mutex::new(Door { dismissed: None, file: fresh().await });
        save(&door, "a@example.com", "veche").await.unwrap();
        // Un fișier în locul dosarului: nu se poate scrie nimic.
        fs::rename(&dir, &away).unwrap();
        fs::write(&dir, "").unwrap();
        save(&door, "a@example.com", "nouă").await.unwrap_err();
        fs::remove_file(&dir).unwrap();
        fs::rename(&away, &dir).unwrap();
        // Copia din memorie nu se mai folosește; cea de pe disc are parola veche.
        assert!(door.lock().await.file.is_none());
        door.lock().await.file = fresh().await;
        save(&door, "b@example.com", "alta").await.unwrap();
        let found = fresh().await.unwrap().search_items(&attributes("a@example.com")).await.unwrap();
        assert_eq!(found[0].secret().await.unwrap().as_bytes(), "veche".as_bytes());
        fs::remove_dir_all(&root).unwrap();
    }
}
