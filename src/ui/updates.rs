//! Rândul discret despre o versiune mai nouă, deasupra stării din bara laterală.

use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use super::window::Window;
use crate::engine::Command;
use crate::update;

/// Pornirea are altele de făcut.
const FIRST_LOOK: u32 = 2 * 60;
/// Din oră în oră se vede doar dacă a trecut ziua.
const LOOK: u32 = 60 * 60;

impl Window {
    /// Ce s-a aflat data trecută se arată imediat, fără internet.
    pub(super) fn watch_updates(self: &Rc<Self>) {
        self.show_update();
        if self.demo || !update::possible() {
            return;
        }
        glib::timeout_add_seconds_local_once(FIRST_LOOK, glib::clone!(#[weak(rename_to = this)] self, move || {
            this.look_for_update();
            glib::timeout_add_seconds_local(LOOK, glib::clone!(#[weak] this, #[upgrade_or] glib::ControlFlow::Break, move || {
                this.look_for_update();
                glib::ControlFlow::Continue
            }));
        }));
    }

    fn look_for_update(&self) {
        let now = glib::real_time() / 1_000_000;
        let wanted = {
            let settings = self.settings.borrow();
            settings.updates && update::due(settings.update_checked, now)
        };
        if wanted && gio::NetworkMonitor::default().is_network_available() {
            // Se notează întâi: și după un eșec rămâne cel mult o întrebare pe zi.
            self.change_settings(|s| s.update_checked = now);
            self.send(Command::LookForUpdate);
        }
    }

    pub(super) fn update_found(&self, version: String) {
        self.change_settings(|s| s.update_found = version);
        self.show_update();
    }

    pub(super) fn show_update(&self) {
        let settings = self.settings.borrow();
        let shown = settings.updates && update::possible() && update::is_news(&settings.update_found);
        self.sidebar.set_update(shown.then_some(settings.update_found.as_str()));
    }
}
