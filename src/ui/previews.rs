//! Ce se aduce înainte de clic: rândurile de sub subiect și conținutul mesajelor de pe ecran, când
//! lista se oprește, apoi vecinii mesajului citit și cel pe care stă mouse-ul.
//!
//! Imaginile din internet nu se cer niciodată din timp: expeditorul ar crede că mesajul s-a citit.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib, graphene};

use super::reader::Reader;
use super::row::MessageRow;
use super::window::{Window, or_default};
use crate::engine::{Command, State};
use crate::model::Role;

/// Cât stă lista pe loc până se cere ceva.
const REST: Duration = Duration::from_millis(350);
/// Cât primește motorul deodată.
const MOST: usize = 60;
/// Cu J ținut apăsat mesajele trec în grabă; vecinii se caută când se oprește.
const SETTLED: Duration = Duration::from_millis(150);
/// Un mouse care trece peste un rând nu înseamnă nimic; unul care stă, da.
const HOVER: Duration = Duration::from_millis(60);
/// Câte dintre primele rânduri de pe ecran se pregătesc cât nu e deschis niciun mesaj.
const FIRST: usize = 3;

/// Mesajele care vor fi deschise probabil, cel mai probabil primul.
#[derive(Default)]
pub struct Likely {
    ids: RefCell<Vec<i64>>,
    timer: RefCell<Option<glib::SourceId>>,
    /// Rândul pe care stă mouse-ul.
    hovered: Cell<Option<i64>>,
    hover: RefCell<Option<glib::SourceId>>,
    used: Cell<bool>,
}

/// Internetul cu plată și economia de energie răresc ce se aduce din timp. `changed` primește și
/// starea de acum.
pub fn watch_thrift(changed: impl Fn(bool) + 'static) {
    let (network, power) = (gio::NetworkMonitor::default(), gio::PowerProfileMonitor::get_default());
    let tell = Rc::new(glib::clone!(#[strong] network, #[strong] power, move || {
        changed(network.is_network_metered() || power.is_power_saver_enabled());
    }));
    tell();
    network.connect_network_metered_notify(glib::clone!(#[strong] tell, move |_| tell()));
    power.connect_power_saver_enabled_notify(move |_| tell());
    // Trăiesc cât aplicația.
    std::mem::forget((network, power));
}

/// Vecinii unui mesaj în ordinea listei: două mai jos, unul mai sus.
fn neighbours(order: &[i64], id: i64) -> Vec<i64> {
    let Some(at) = order.iter().position(|other| *other == id) else { return Vec::new() };
    let near = [Some(at + 1), at.checked_sub(1), Some(at + 2)];
    near.into_iter().flatten().filter_map(|i| order.get(i)).copied().filter(|id| *id > 0).collect()
}

/// Ce se cere: rândurile goale, o singură dată. Unele mesaje nu au ce arăta nici după aceea.
fn wanted(rows: impl Iterator<Item = (i64, bool)>, asked: &mut HashSet<i64>) -> Vec<i64> {
    rows.filter(|(id, empty)| *empty && *id > 0).map(|(id, _)| id).filter(|id| asked.insert(*id)).take(MOST).collect()
}

impl Window {
    pub(super) fn connect_previews(self: &Rc<Self>) {
        let position = self.list.scroller.vadjustment();
        position.connect_value_changed(glib::clone!(#[weak(rename_to = this)] self, move |_| this.seek_previews()));
        self.connect_hover();
        // Cât fereastra a stat în spate nu s-a pregătit nimic.
        self.window.connect_is_active_notify(glib::clone!(#[weak(rename_to = this)] self, move |window| {
            if window.is_active() {
                this.look_ahead(true);
            }
        }));
    }

    /// Lista s-a mișcat sau s-a schimbat: se așteaptă să se oprească.
    pub(super) fn seek_previews(self: &Rc<Self>) {
        let timer = glib::timeout_add_local_once(REST, glib::clone!(#[weak(rename_to = this)] self, move || {
            this.rest_timer.take();
            this.ask_previews();
        }));
        if let Some(old) = self.rest_timer.replace(Some(timer)) {
            old.remove();
        }
    }

    /// Mesajele de pe ecran, de sus în jos.
    fn visible(&self) -> Vec<i64> {
        let area = graphene::Rect::new(0.0, 0.0, self.list.scroller.width() as f32, self.list.scroller.height() as f32);
        let on_screen = self.live_rows().into_iter().filter_map(|row| {
            let place = row.compute_bounds(&self.list.scroller).filter(|_| row.is_mapped())?;
            place.intersection(&area).map(|_| (place.y(), row.id()))
        });
        let mut on_screen: Vec<(f32, i64)> = on_screen.collect();
        on_screen.sort_by(|a, b| a.0.total_cmp(&b.0));
        on_screen.into_iter().map(|(_, id)| id).filter(|id| *id > 0).collect()
    }

    fn ask_previews(self: &Rc<Self>) {
        if !self.window.is_mapped() {
            return;
        }
        let shown = self.visible();
        let messages: Vec<_> = {
            let states = self.states.borrow();
            // Fără conexiune motorul ar uita cererea; se încearcă din nou când revine. În modul demo
            // nu e conectat nimic, deci nu se cere nimic.
            let ready = |account| states.get(&account) == Some(&State::Ready);
            let listed = self.listed();
            let messages = shown.iter().filter_map(|id| listed.iter().find(|m| m.id == *id)).filter(|m| ready(m.account_id));
            messages.map(|m| (m.id, m.preview.is_empty())).collect()
        };
        if messages.is_empty() {
            return;
        }
        // Densitatea compactă nu arată rândul acesta.
        if !self.settings.borrow().compact {
            let ids = wanted(messages.iter().copied(), &mut self.previewed.borrow_mut());
            if !ids.is_empty() {
                self.send(Command::Previews(ids));
            }
        }
        self.send(Command::Ahead(messages.into_iter().map(|(id, _)| id).collect()));
        if self.opened.get().is_none() {
            self.look_ahead(false);
        }
    }
}

impl Window {
    /// Se caută din nou ce urmează probabil. `used`: utilizatorul chiar a făcut ceva; altfel, o
    /// verificare de fundal ar ține WebKit pornit la nesfârșit.
    pub(super) fn look_ahead(self: &Rc<Self>, used: bool) {
        if used {
            self.likely.used.set(true);
        }
        let timer = glib::timeout_add_local_once(SETTLED, glib::clone!(#[weak(rename_to = this)] self, move || {
            this.likely.timer.take();
            this.expect_next();
        }));
        if let Some(old) = self.likely.timer.replace(Some(timer)) {
            old.remove();
        }
    }

    fn expect_next(self: &Rc<Self>) {
        if !self.window.is_mapped() {
            return;
        }
        let mut next = match self.opened.get() {
            Some(id) => neighbours(&self.order(), id),
            None => self.visible().into_iter().take(FIRST).collect(),
        };
        if let Some(id) = self.likely.hovered.get().filter(|id| Some(*id) != self.opened.get()) {
            next.retain(|other| *other != id);
            next.insert(0, id);
        }
        let read = self.opened.get().unwrap_or_default();
        self.send(Command::Reading { message: read, next: next.clone() });
        let changed = self.likely.ids.replace(next.clone()) != next;
        if self.likely.used.take() || changed {
            self.prepare(next);
        }
    }

    /// Conținutul acestor mesaje tocmai a venit din timp.
    pub(super) fn contents_came(self: &Rc<Self>, ids: &[i64]) {
        // Deschis chiar atunci: nu mai așteaptă și răspunsul la cererea lui.
        for id in ids {
            self.show_arrived(*id);
        }
        let likely = self.likely.ids.borrow().iter().copied().filter(|id| ids.contains(id)).collect();
        self.prepare(likely);
    }

    /// Pregătește paginile, una câte una, când interfața nu are altceva de făcut.
    fn prepare(self: &Rc<Self>, mut ids: Vec<i64>) {
        let weak = Rc::downgrade(self);
        // Ultimul pregătit rămâne cel mai mult în memorie, deci cel mai probabil vine la sfârșit.
        glib::idle_add_local_full(glib::Priority::LOW, move || {
            let (Some(this), Some(id)) = (weak.upgrade(), ids.pop()) else { return glib::ControlFlow::Break };
            this.prepare_one(id);
            glib::ControlFlow::Continue
        });
    }

    fn prepare_one(&self, id: i64) {
        // Doar pentru fereastra pe care o privește cineva.
        if !self.window.is_mapped() || !self.window.is_active() {
            return;
        }
        let Some(message) = self.stored(id).filter(|m| m.role != Role::Drafts) else { return };
        let html = or_default(self.store.borrow().content(id)).and_then(|c| c.html);
        if let Some(html) = html {
            let images = or_default(self.store.borrow().inline_images(id));
            let reader: &Reader = &self.reader;
            reader.warm();
            reader.prepare(&message, &html, &images);
        }
    }

    /// Mouse-ul oprit pe un rând spune cel mai bine ce urmează.
    pub(super) fn connect_hover(self: &Rc<Self>) {
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(glib::clone!(#[weak(rename_to = this)] self, move |_, x, y| {
            let wait = glib::clone!(#[weak] this, move || {
                this.likely.hover.take();
                this.hovered(x, y);
            });
            let timer = glib::timeout_add_local_once(HOVER, wait);
            if let Some(old) = this.likely.hover.replace(Some(timer)) {
                old.remove();
            }
        }));
        motion.connect_leave(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.likely.hovered.set(None);
            if let Some(timer) = this.likely.hover.take() {
                timer.remove();
            }
        }));
        self.list.scroller.add_controller(motion);
    }

    fn hovered(self: &Rc<Self>, x: f64, y: f64) {
        let under = self.list.scroller.pick(x, y, gtk::PickFlags::DEFAULT);
        let row = under.and_then(|w| w.clone().downcast::<MessageRow>().ok().or_else(|| w.ancestor(MessageRow::static_type()).and_downcast()));
        let id = row.map(|row| row.id()).filter(|id| *id > 0);
        if self.likely.hovered.replace(id) != id && id.is_some() {
            self.likely.used.set(true);
            self.expect_next();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_message_is_the_most_likely() {
        let order = [5, 4, 3, 2, -1];
        assert_eq!(neighbours(&order, 4), [3, 5, 2]);
        assert_eq!(neighbours(&order, 5), [4, 3]);
        assert_eq!(neighbours(&order, 2), [3]);
        assert!(neighbours(&order, 9).is_empty());
    }

    #[test]
    fn a_line_is_asked_once() {
        let mut asked = HashSet::new();
        let rows = || [(1, true), (2, false), (-3, true), (4, true)].into_iter();
        assert_eq!(wanted(rows(), &mut asked), [1, 4]);
        assert!(wanted(rows(), &mut asked).is_empty());
        let many = wanted((100..300).map(|id| (id, true)), &mut asked);
        assert_eq!(many.len(), MOST);
    }
}
