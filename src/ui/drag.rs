//! Mesaje trase cu mouse-ul din listă pe un dosar din bara laterală.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};

use super::glass::{Glass, Optics};
use super::row::{self, MessageRow};
use super::sidebar::{Drop, View};
use super::window::Window;
use super::{places, widgets};
use crate::model::Message;
use crate::text;

/// Un tip propriu: niciun câmp de text și nicio altă aplicație nu îl primește.
#[derive(Debug, Clone, Default, glib::Boxed)]
#[boxed_type(name = "RimiMailDragged")]
pub struct Dragged;

/// Cartonașul de sub mouse.
pub fn card(messages: &[Message]) -> Glass {
    let title = match messages {
        [one] => row::subject_or_placeholder(&one.header.subject),
        many => text::messages(many.len()),
    };
    let card = widgets::row(8);
    card.add_css_class("drag-card");
    card.append(&widgets::icon("mail", 16));
    let title = widgets::label(&title, &["t-sender", "tnum"]);
    title.set_max_width_chars(28);
    card.append(&title);
    let glass = Glass::new(Optics::DRAGGED, &card);
    // Loc pentru umbră.
    for set in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom, gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
        set(glass.upcast_ref(), 14);
    }
    glass
}

impl Window {
    /// Face rândul să se poată trage.
    pub(super) fn connect_drag(self: &Rc<Self>, row: &MessageRow) {
        let source = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        source.connect_prepare(glib::clone!(#[weak(rename_to = this)] self, #[weak] row, #[upgrade_or] None, move |source, _, _| {
            // Cu degetul se derulează lista.
            if source.current_event_device().is_some_and(|d| d.source() == gdk::InputSource::Touchscreen) {
                return None;
            }
            this.start_drag(row.id()).then(|| gdk::ContentProvider::for_value(&Dragged.to_value()))
        }));
        source.connect_drag_begin(glib::clone!(#[weak(rename_to = this)] self, move |_, drag| {
            let icon = gtk::DragIcon::for_drag(drag);
            if let Ok(icon) = icon.downcast::<gtk::DragIcon>() {
                icon.set_child(Some(&card(&this.dragged.borrow())));
            }
            // Puțin mai jos de săgeată, ca dosarul de sub ea să rămână la vedere.
            drag.set_hotspot(-14, -10);
        }));
        source.connect_drag_end(glib::clone!(#[weak(rename_to = this)] self, move |_, _, _| drop(this.dragged.take())));
        row.add_controller(source);
    }

    /// Ține minte ce se trage: toate cele bifate, dacă rândul e unul dintre ele.
    pub(super) fn start_drag(&self, id: i64) -> bool {
        let ticked = self.picked.borrow().as_ref().is_some_and(|p| p.contains(id));
        let messages = if ticked { self.chosen() } else { self.find(id).into_iter().filter(|m| m.id > 0).collect() };
        self.dragged.replace(messages);
        !self.dragged.borrow().is_empty()
    }

    /// Un dosar întreabă dacă poate primi mesajele, sau tocmai le-a primit.
    pub(super) fn drop_on(self: &Rc<Self>, view: View, drop: Drop) -> bool {
        let place = places::dropped(view, &self.dragged.borrow(), &self.folders.borrow(), &self.accounts.borrow());
        if let Some(place) = place.filter(|_| drop == Drop::Here) {
            let ids: Vec<i64> = self.dragged.take().iter().map(|m| m.id).collect();
            self.stop_picking();
            self.move_messages(ids, place);
        }
        place.is_some()
    }
}
