//! Mesajele al căror conținut nu e încă aici le descarcă RimiMail, dacă e pornit: se cer prin D-Bus, apoi se
//! așteaptă să apară în bază.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::engine::AiAnswer;
use crate::store::Closed;
use crate::ui::FETCH_FOR_AI;
use crate::APP_ID;

const CLOSED: &str = "RimiMail is not running, so this message could not be downloaded. The user can open RimiMail.";
const OUTDATED: &str = "RimiMail was updated. The user needs to close it and start it again before it can download this message.";
pub const NOT_NOW: &str = "RimiMail could not download this message now.";
const REFUSED: &str = "RimiMail could not download this message now. It may be offline.";
const GONE: &str = "This message is no longer on the server.";
const SAVING: &str = "RimiMail does not download messages for AI programs on a metered connection or while saving power. The user can open the message in RimiMail.";
const BUSY: &str = "Too many messages had to be downloaded. Try again in a minute.";

/// Programul pornit. Erorile sunt pentru model.
pub trait App {
    fn ask(&self, id: i64) -> Result<(), &'static str>;
    /// Ce s-a ales de mesajul cerut, ca `AiAnswer`.
    fn said(&self, id: i64) -> Result<u32, &'static str>;
}

/// Cât se așteaptă.
#[derive(Clone, Copy)]
pub struct Patience {
    /// Un mesaj.
    pub one: Duration,
    /// Toate, într-un `span`: cererile se fac pe rând, iar cel care așteaptă renunță după un minut.
    pub all: Duration,
    /// Tot atât nu se mai cere un mesaj care n-a venit.
    pub span: Duration,
    pub step: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self { one: Duration::from_secs(15), all: Duration::from_secs(25), span: Duration::from_secs(60), step: Duration::from_millis(250) }
    }
}

pub struct Fetcher {
    app: Box<dyn App>,
    patience: Patience,
    /// Mesajele care n-au venit, și de ce. Unul care face serverul să închidă conexiunea nu o face la nesfârșit.
    late: HashMap<i64, (Instant, &'static str)>,
    /// Când s-a terminat fiecare așteptare și cât a ținut.
    waits: Vec<(Instant, Duration)>,
}

impl Fetcher {
    pub fn new(app: impl App + 'static, patience: Patience) -> Self {
        Self { app: Box::new(app), patience, late: HashMap::new(), waits: Vec::new() }
    }

    /// Așteaptă până când `here`, care verifică de fiecare dată și permisiunea. Altfel, de ce n-a venit.
    pub fn bring(&mut self, id: i64, here: impl Fn() -> Result<bool, Closed>) -> Result<Option<&'static str>, Closed> {
        let started = Instant::now();
        self.late.retain(|_, (at, _)| at.elapsed() < self.patience.span);
        self.waits.retain(|(at, _)| at.elapsed() < self.patience.span);
        if let Some((_, why)) = self.late.get(&id) {
            return Ok(Some(why));
        }
        let left = self.patience.all.saturating_sub(self.waits.iter().map(|(_, spent)| *spent).sum());
        if left < self.patience.step {
            return Ok(Some(BUSY));
        }
        let result = self.wait(id, started + left.min(self.patience.one), here);
        self.waits.push((Instant::now(), started.elapsed()));
        result
    }

    fn wait(&mut self, id: i64, until: Instant, here: impl Fn() -> Result<bool, Closed>) -> Result<Option<&'static str>, Closed> {
        if let Err(why) = self.app.ask(id) {
            return Ok(Some(why));
        }
        loop {
            // Întâi ce spune programul, apoi baza: „nu” poate însemna și că tocmai a venit.
            let said = self.app.said(id);
            if here()? {
                return Ok(None);
            }
            let answer = match said {
                Err(why) => return Ok(Some(why)),
                Ok(answer) => answer,
            };
            let reasons = [(AiAnswer::Gone, GONE), (AiAnswer::Denied, NOT_NOW), (AiAnswer::Saving, SAVING)];
            if let Some((_, why)) = reasons.into_iter().find(|(known, _)| *known as u32 == answer) {
                return Ok(Some(why));
            }
            let refused = answer == AiAnswer::Refused as u32;
            if refused || Instant::now() >= until {
                let why = if refused { REFUSED } else { NOT_NOW };
                self.late.insert(id, (Instant::now(), why));
                return Ok(Some(why));
            }
            std::thread::sleep(self.patience.step);
        }
    }
}

/// RimiMail, prin magistrala sesiunii. False: nu e nicio magistrală, iar GLib nu are voie să pornească una.
pub struct Bus(pub bool);

impl Bus {
    fn call(&self, method: &str, parameters: &glib::Variant, timeout: i32) -> Result<glib::Variant, glib::Error> {
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        // Altfel ieșirea din sesiune ne-ar opri în mijlocul unui răspuns.
        bus.set_exit_on_close(false);
        let path = format!("/{}", APP_ID.replace('.', "/"));
        // Fără NO_AUTO_START, o cerere ar porni RimiMail în fundal.
        bus.call_sync(Some(APP_ID), &path, "org.gtk.Actions", method, Some(parameters), None, gio::DBusCallFlags::NO_AUTO_START, timeout, gio::Cancellable::NONE)
    }
}

/// „Nu e pornit”, sau doar nu răspunde.
fn silent(e: &glib::Error) -> &'static str {
    let busy = [gio::DBusError::NoReply, gio::DBusError::Timeout, gio::DBusError::TimedOut].into_iter().any(|kind| e.matches(kind));
    if busy || e.matches(gio::IOErrorEnum::TimedOut) { NOT_NOW } else { CLOSED }
}

impl App for Bus {
    fn ask(&self, id: i64) -> Result<(), &'static str> {
        if !self.0 {
            return Err(CLOSED);
        }
        let asked = (FETCH_FOR_AI, vec![id.to_variant()], HashMap::<String, glib::Variant>::new()).to_variant();
        self.call("Activate", &asked, 2_000).map(drop).map_err(|e| silent(&e))
    }

    fn said(&self, id: i64) -> Result<u32, &'static str> {
        type Description = ((bool, glib::variant::Signature, Vec<glib::Variant>),);
        // O acțiune necunoscută: rulează încă o versiune fără ea.
        let reply = self.call("Describe", &(FETCH_FOR_AI,).to_variant(), 2_000)
            .map_err(|e| if e.matches(gio::DBusError::InvalidArgs) { OUTDATED } else { silent(&e) })?;
        let state: Option<Vec<(i64, u32)>> = reply.get::<Description>().and_then(|((_, _, state),)| state.first()?.get());
        // Fără el, au mai cerut și altele între timp; dacă a venit, e în bază.
        Ok(state.ok_or(OUTDATED)?.into_iter().find(|(asked, _)| *asked == id).map_or(AiAnswer::Asked as u32, |(_, answer)| answer))
    }
}
