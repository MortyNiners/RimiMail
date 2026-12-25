//! Trimiterea care se mai poate opri: după „Trimite”, mesajul așteaptă câteva secunde ca ciornă
//! salvată. Dacă aplicația se oprește între timp, rămâne ciornă.

use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;

use super::composer::Composer;
use super::window::Window;
use crate::engine::Command;

/// Ce așteaptă să plece.
#[derive(Clone)]
pub(super) enum Waiting {
    Composer(Rc<Composer>),
    /// Răspunsul la o invitație: ciorna lui.
    Answer(i64),
}

impl PartialEq for Waiting {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Composer(a), Self::Composer(b)) => Rc::ptr_eq(a, b),
            (Self::Answer(a), Self::Answer(b)) => a == b,
            _ => false,
        }
    }
}

impl Waiting {
    fn words(&self, seconds: u64) -> String {
        match self {
            Self::Composer(_) => words(seconds),
            Self::Answer(_) => trf!("Răspunsul pleacă în {seconds} s", seconds = seconds),
        }
    }
}

/// Un mesaj care așteaptă.
pub(super) struct Held {
    what: Waiting,
    made: Instant,
    /// Lipsește când fereastra principală nu se vede: atunci numără chiar fereastra de scriere.
    toast: Option<adw::Toast>,
    timer: glib::SourceId,
}

fn words(seconds: u64) -> String {
    trf!("Se trimite în {seconds} s", seconds = seconds)
}

/// Secundele rămase, rotunjite în sus: „1 s” până chiar pleacă.
fn left(until: Instant, now: Instant) -> u64 {
    until.saturating_duration_since(now).as_millis().div_ceil(1000) as u64
}

impl Window {
    /// Mesajul e gata și salvat. Pleacă acum sau după timpul ales în setări; până atunci se poate opri
    /// din `toasts`.
    pub(super) fn hold(self: &Rc<Self>, what: Waiting, toasts: &adw::ToastOverlay) {
        let seconds = u64::from(self.settings.borrow().undo_send);
        if seconds == 0 {
            return self.dispatch(&what);
        }
        let seen = matches!(what, Waiting::Answer(_)) || (self.window.is_mapped() && !self.window.is_suspended());
        let toast = seen.then(|| {
            // Stă cât numără, și înaintea altor mesaje: în spatele lor nu s-ar mai putea opri nimic.
            let toast = adw::Toast::builder()
                .title(what.words(seconds))
                .use_markup(false)
                .button_label(tr!("Anulează"))
                .timeout(0)
                .priority(adw::ToastPriority::High)
                .build();
            toast.connect_button_clicked(glib::clone!(#[weak(rename_to = this)] self, #[strong] what, move |_| this.take_back(&what)));
            toasts.add_toast(toast.clone());
            toast
        });
        if let Waiting::Composer(composer) = &what {
            match &toast {
                Some(_) => composer.window.set_visible(false),
                None => composer.count_down(&words(seconds)),
            }
        }
        let made = Instant::now();
        let until = made + Duration::from_secs(seconds);
        let timer = glib::timeout_add_local(Duration::from_secs(1), glib::clone!(
            #[weak(rename_to = this)] self, #[strong] what, #[strong] toast, #[upgrade_or] glib::ControlFlow::Break,
            move || {
                match (left(until, Instant::now()), &toast, &what) {
                    (0, ..) => {
                        this.dispatch(&what);
                        return glib::ControlFlow::Break;
                    }
                    (seconds, Some(toast), _) => toast.set_title(&what.words(seconds)),
                    (seconds, None, Waiting::Composer(composer)) => composer.count_down(&words(seconds)),
                    (_, None, Waiting::Answer(_)) => {}
                }
                glib::ControlFlow::Continue
            }
        ));
        self.held.borrow_mut().push(Held { what, made, toast, timer });
    }

    /// Nu mai așteaptă. Întoarce false dacă nici nu aștepta.
    pub(super) fn release(&self, what: &Waiting) -> bool {
        let at = self.held.borrow().iter().position(|h| h.what == *what);
        let Some(Held { toast, timer, .. }) = at.map(|at| self.held.borrow_mut().remove(at)) else { return false };
        if let Some(toast) = toast {
            toast.dismiss();
        }
        timer.remove();
        true
    }

    /// Îl dă motorului; de aici nu mai e cale întoarsă.
    fn dispatch(self: &Rc<Self>, what: &Waiting) {
        self.release(what);
        match what {
            Waiting::Composer(composer) => {
                let sent = composer.id().is_some_and(|id| self.send(Command::Send(id)));
                if sent {
                    composer.on_its_way();
                } else {
                    composer.failed(&tr!("Modul demo nu trimite mesaje.").to_owned().into());
                    composer.window.present();
                }
            }
            Waiting::Answer(draft) => {
                if !self.send(Command::Send(*draft)) {
                    self.forget_answer(*draft);
                    self.toast(tr!("Modul demo nu trimite mesaje."));
                }
            }
        }
    }

    /// „Anulează”: fereastra de scriere sau butoanele invitației revin exact cum erau.
    pub(super) fn take_back(self: &Rc<Self>, what: &Waiting) {
        if self.release(what) {
            match what {
                Waiting::Composer(composer) => composer.resume(),
                Waiting::Answer(draft) => self.forget_answer(*draft),
            }
        }
    }

    /// Ctrl+Z, când ultimul lucru făcut e o trimitere care încă așteaptă.
    pub(super) fn take_back_last(self: &Rc<Self>, other: Option<Instant>) -> bool {
        let last = self.held.borrow().last().filter(|h| other.is_none_or(|at| at < h.made)).map(|h| h.what.clone());
        if let Some(what) = &last {
            self.take_back(what);
        }
        last.is_some()
    }

    /// Ciorna deschisă din „Ciorne” cât încă așteaptă: cine o deschide vrea să o schimbe.
    pub(super) fn is_held(&self, what: &Waiting) -> bool {
        self.held.borrow().iter().any(|h| h.what == *what)
    }

    /// Utilizatorul oprește aplicația: ce a trimis pleacă întâi.
    pub(super) fn send_held(self: &Rc<Self>) {
        let waiting: Vec<_> = self.held.borrow().iter().map(|h| h.what.clone()).collect();
        waiting.iter().for_each(|what| self.dispatch(what));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_second_is_shown_until_it_leaves() {
        let now = Instant::now();
        let after = |ms| left(now + Duration::from_millis(ms), now);
        assert_eq!((after(10_000), after(9_001), after(9_000), after(1), after(0)), (10, 10, 9, 1, 0));
        assert_eq!(left(now, now + Duration::from_secs(3)), 0);
        assert_eq!(words(after(5_000)), "Se trimite în 5 s");
    }
}
