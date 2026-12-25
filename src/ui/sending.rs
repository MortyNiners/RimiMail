//! Trimiterea care se mai poate opri: după „Trimite”, mesajul așteaptă câteva secunde ca ciornă
//! salvată. Dacă aplicația se oprește între timp, rămâne ciornă.

use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;

use super::composer::Composer;
use super::window::Window;
use crate::engine::Command;

/// Un mesaj care așteaptă.
pub(super) struct Held {
    composer: Rc<Composer>,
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
    /// Mesajul e gata și salvat. Pleacă acum sau după timpul ales în setări.
    pub(super) fn hold(self: &Rc<Self>, composer: &Rc<Composer>) {
        let seconds = u64::from(self.settings.borrow().undo_send);
        if seconds == 0 {
            return self.dispatch(composer);
        }
        let toast = (self.window.is_mapped() && !self.window.is_suspended()).then(|| {
            // Stă cât numără, și înaintea altor mesaje: în spatele lor nu s-ar mai putea opri nimic.
            let toast = adw::Toast::builder()
                .title(words(seconds))
                .use_markup(false)
                .button_label(tr!("Anulează"))
                .timeout(0)
                .priority(adw::ToastPriority::High)
                .build();
            toast.connect_button_clicked(glib::clone!(#[weak(rename_to = this)] self, #[weak] composer, move |_| this.take_back(&composer)));
            self.toasts.add_toast(toast.clone());
            toast
        });
        match &toast {
            Some(_) => composer.window.set_visible(false),
            None => composer.count_down(&words(seconds)),
        }
        let made = Instant::now();
        let until = made + Duration::from_secs(seconds);
        let timer = glib::timeout_add_local(Duration::from_secs(1), glib::clone!(
            #[weak(rename_to = this)] self, #[weak] composer, #[strong] toast, #[upgrade_or] glib::ControlFlow::Break,
            move || {
                match (left(until, Instant::now()), &toast) {
                    (0, _) => {
                        this.dispatch(&composer);
                        return glib::ControlFlow::Break;
                    }
                    (seconds, Some(toast)) => toast.set_title(&words(seconds)),
                    (seconds, None) => composer.count_down(&words(seconds)),
                }
                glib::ControlFlow::Continue
            }
        ));
        self.held.borrow_mut().push(Held { composer: composer.clone(), made, toast, timer });
    }

    /// Nu mai așteaptă. Întoarce false dacă nici nu aștepta.
    fn release(&self, composer: &Rc<Composer>) -> bool {
        let at = self.held.borrow().iter().position(|h| Rc::ptr_eq(&h.composer, composer));
        let Some(Held { toast, timer, .. }) = at.map(|at| self.held.borrow_mut().remove(at)) else { return false };
        if let Some(toast) = toast {
            toast.dismiss();
        }
        timer.remove();
        true
    }

    /// Îl dă motorului; de aici nu mai e cale întoarsă.
    fn dispatch(self: &Rc<Self>, composer: &Rc<Composer>) {
        self.release(composer);
        let sent = composer.id().is_some_and(|id| self.send(Command::Send(id)));
        if sent {
            composer.on_its_way();
        } else {
            composer.failed(&tr!("Modul demo nu trimite mesaje.").to_owned().into());
            composer.window.present();
        }
    }

    /// „Anulează”: fereastra de scriere revine exact cum era.
    pub(super) fn take_back(self: &Rc<Self>, composer: &Rc<Composer>) {
        if self.release(composer) {
            composer.resume();
        }
    }

    /// Ctrl+Z, când ultimul lucru făcut e o trimitere care încă așteaptă.
    pub(super) fn take_back_last(self: &Rc<Self>, other: Option<Instant>) -> bool {
        let last = self.held.borrow().last().filter(|h| other.is_none_or(|at| at < h.made)).map(|h| h.composer.clone());
        if let Some(composer) = &last {
            self.take_back(composer);
        }
        last.is_some()
    }

    /// Ciorna deschisă din „Ciorne” cât încă așteaptă: cine o deschide vrea să o schimbe.
    pub(super) fn is_held(&self, composer: &Rc<Composer>) -> bool {
        self.held.borrow().iter().any(|h| Rc::ptr_eq(&h.composer, composer))
    }

    /// Utilizatorul oprește aplicația: ce a trimis pleacă întâi.
    pub(super) fn send_held(self: &Rc<Self>) {
        let waiting: Vec<_> = self.held.borrow().iter().map(|h| h.composer.clone()).collect();
        waiting.iter().for_each(|composer| self.dispatch(composer));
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
