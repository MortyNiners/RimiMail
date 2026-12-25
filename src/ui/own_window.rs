//! Un mesaj în fereastra lui: același cititor și aceleași acțiuni ca în fereastra principală.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk::{Key, ModifierType};
use gtk::glib;

use super::keys::{self, Do};
use super::opened::Spot;
use super::reader::{Ask, Reader};
use super::row;
use super::window::Window;
use crate::model::{Mark, Message, Place, Role};

pub(super) struct OwnWindow {
    pub(super) window: adw::Window,
    pub(super) reader: Reader,
    pub(super) toasts: adw::ToastOverlay,
    /// Mesajul arătat; se schimbă când se alege altul din conversație.
    pub(super) id: Cell<i64>,
    /// Tasta ținută apăsată nu repetă o schimbare.
    repeat: Cell<Option<Key>>,
}

impl OwnWindow {
    fn new(main: &Rc<Window>) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let ask = glib::clone!(#[strong] weak, #[weak] main, move |what: Ask| {
                if let Some(own) = weak.upgrade() {
                    main.ask_in(&Spot::Own(own), what);
                }
            });
            let reader = Reader::new(ask);
            let toasts = adw::ToastOverlay::new();
            toasts.set_child(Some(&reader.widget));
            let window = adw::Window::builder()
                .application(&main.app)
                .default_width(760)
                .default_height(780)
                .width_request(420)
                .height_request(360)
                .content(&toasts)
                .build();
            window.add_css_class("own-window");
            Self { window, reader, toasts, id: Cell::default(), repeat: Cell::default() }
        });
        this.window.connect_close_request(glib::clone!(#[weak] main, #[weak] this, #[upgrade_or] glib::Propagation::Proceed, move |_| {
            main.own.borrow_mut().retain(|own| !Rc::ptr_eq(own, &this));
            glib::Propagation::Proceed
        }));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(#[weak] main, #[weak] this, #[upgrade_or] glib::Propagation::Proceed, move |_, key, code, held| {
            let key = keys::typed(&this.window, key, code);
            if this.key_pressed(&main, key, held) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        }));
        keys.connect_key_released(glib::clone!(#[weak] this, move |_, _, _, _| this.repeat.set(None)));
        this.window.add_controller(keys);
        // Tasta ridicată în altă fereastră nu se mai vede de aici.
        this.window.connect_is_active_notify(glib::clone!(#[weak] this, move |_| this.repeat.set(None)));
        this
    }

    pub(super) fn show(self: &Rc<Self>, main: &Rc<Window>, message: &Message) {
        self.id.set(message.id);
        self.window.set_title(Some(&row::subject_or_placeholder(&message.header.subject)));
        main.fill(&Spot::Own(self.clone()), message);
        if !message.header.flags.seen {
            main.read_automatically(message.id);
        }
    }

    /// Aceleași taste ca în fereastra principală, pentru mesajul de aici.
    fn key_pressed(self: &Rc<Self>, main: &Rc<Window>, key: Key, held: ModifierType) -> bool {
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        let in_menu = focus.as_ref().is_some_and(|f| f.ancestor(gtk::Popover::static_type()).is_some_and(|p| p.is_visible()));
        if self.window.visible_dialog().is_some() || in_menu {
            return false;
        }
        let control = held.contains(ModifierType::CONTROL_MASK);
        let letter = key.to_unicode().map(|c| c.to_ascii_lowercase());
        let what = match letter {
            Some('w') if control => Do::Back,
            Some('r') if control && held.contains(ModifierType::SHIFT_MASK) => Do::ReplyAll,
            Some('r') if control => Do::Reply,
            Some('n') if control => Do::Compose,
            _ => match keys::command(key, held) {
                Some(what) => what,
                None => return false,
            },
        };
        // Spațiu și Enter apasă butonul care are focusul.
        let on_button = focus.is_some_and(|f| f.is::<gtk::Button>());
        if matches!(what, Do::Scroll(_) | Do::OwnWindow) && on_button {
            return false;
        }
        if !what.repeats() && self.repeat.replace(Some(key)) == Some(key) {
            return true;
        }
        let ask = |what| main.ask_in(&Spot::Own(self.clone()), what);
        match what {
            Do::Reply => ask(Ask::Reply),
            Do::ReplyAll => ask(Ask::ReplyAll),
            Do::Forward => ask(Ask::Forward),
            Do::Archive => ask(Ask::Archive),
            Do::Trash => ask(Ask::Trash),
            Do::Star => ask(Ask::Star),
            Do::Move => ask(Ask::MoveTo),
            Do::Snooze => ask(Ask::Snooze),
            Do::Print => ask(Ask::Print),
            Do::Read => {
                let seen = main.stored(self.id.get()).is_some_and(|m| m.header.flags.seen);
                main.mark(&[self.id.get()], Mark::Seen, !seen);
            }
            Do::Spam => {
                let fits = main.stored(self.id.get()).is_some_and(|m| !matches!(m.role, Role::Junk | Role::Sent | Role::Drafts));
                if fits {
                    main.move_messages(vec![self.id.get()], Place::Junk);
                }
            }
            Do::Scroll(down) => return keys::scroll(&self.reader, down),
            Do::Compose => main.compose_new(),
            Do::Shortcuts => keys::show_shortcuts(&self.window),
            Do::Undo => main.undo_last(),
            Do::Back => self.window.close(),
            _ => return false,
        }
        true
    }
}

impl Window {
    /// Mesajul în fereastra lui; una deja deschisă pentru el vine în față.
    pub(super) fn open_window(self: &Rc<Self>, id: i64) {
        let open = self.own.borrow().iter().find(|own| own.id.get() == id).cloned();
        if let Some(own) = open {
            return own.window.present();
        }
        let Some(message) = self.stored(id) else { return self.schedule_reload() };
        let own = OwnWindow::new(self);
        self.own.borrow_mut().push(own.clone());
        own.show(self, &message);
        own.window.present();
    }

    /// Mesajele acestea au plecat din dosarul lor, deci și ferestrele lor se închid.
    pub(super) fn close_own(&self, ids: &[i64]) {
        let gone: Vec<_> = self.own.borrow().iter().filter(|own| ids.contains(&own.id.get())).cloned().collect();
        gone.iter().for_each(|own| own.window.close());
    }

    pub(super) fn close_all_own(&self) {
        let all = self.own.borrow().clone();
        all.iter().for_each(|own| own.window.close());
    }

    /// Fereastra în care lucrează acum utilizatorul: întrebările și mesajele scurte apar acolo.
    pub(super) fn active(&self) -> gtk::Window {
        let own = self.own.borrow().iter().find(|own| own.window.is_active()).map(|own| own.window.clone().upcast());
        own.unwrap_or_else(|| self.window.clone().upcast())
    }

    /// Steaua se poate schimba și din listă, sau de pe telefon.
    pub(super) fn refresh_own(&self) {
        for own in self.own.borrow().iter() {
            if let Some(message) = self.stored(own.id.get()) {
                own.reader.set_starred(message.header.flags.flagged);
            }
        }
    }
}
