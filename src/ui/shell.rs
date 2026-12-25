//! Scheletul ferestrei: conținutul, cu bara laterală plutind deasupra ca un panou de sticlă.
//!
//! Pe lat, panoul stă lângă listă, peste o fâșie colorată discret. Mai îngust, e ascuns
//! și se deschide peste listă, pe care o răsfrânge.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::aurora::Aurora;
use super::frames;
use super::glass::{Field, Glass, GlassHost, Optics};
use super::motion::{Feel, Spring};
use super::widgets;

const PANEL_WIDTH: i32 = 232;
const GAP: i32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Trei coloane.
    Wide,
    /// Două coloane; bara laterală se deschide peste ele.
    Two,
    /// O coloană; bara laterală ocupă tot ecranul.
    One,
}

pub struct Shell {
    pub widget: GlassHost,
    panel: Glass,
    strip: Aurora,
    scrim: gtk::Box,
    content: gtk::Widget,
    /// Unde era focusul înainte să se deschidă bara laterală peste conținut.
    before: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
    mode: Cell<Mode>,
    open: Cell<bool>,
    /// Cât a intrat bara laterală peste conținut: de la 0 la 1.
    slide: Spring,
}

impl Shell {
    pub fn new(sidebar: &impl IsA<gtk::Widget>, content: &impl IsA<gtk::Widget>) -> Rc<Self> {
        let strip = Aurora::new();
        strip.set_width_request(PANEL_WIDTH + 2 * GAP);
        let line = widgets::row(0);
        content.set_hexpand(true);
        line.append(&strip);
        line.append(content);
        let scrim = widgets::column(0);
        scrim.add_css_class("scrim");
        scrim.set_visible(false);
        let below = gtk::Overlay::builder().child(&line).build();
        below.add_overlay(&scrim);

        let widget = GlassHost::new(&below);
        frames::watch(&widget);
        let panel = Glass::new(Optics::PANEL, sidebar);
        strip.set_covered(Some(GAP));
        for set in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom,
                    gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
            set(panel.upcast_ref(), GAP);
        }
        panel.set_halign(gtk::Align::Start);
        panel.set_width_request(PANEL_WIDTH);
        widget.add_glass(&panel);

        // Intră din stânga, ca o bucată de sticlă care răsfrânge ce e sub ea.
        let slide = Spring::new(&panel, 1.0, 0.002, glib::clone!(#[weak] panel, #[weak] scrim, move |value| {
            // Pe o coloană panoul e cât fereastra, dar lățimea lui se află abia după așezare.
            let wide = if panel.halign() == gtk::Align::Fill { panel.parent().map_or(0, |host| host.width()) } else { 0 };
            let width = f64::from(wide.max(PANEL_WIDTH) + 3 * GAP);
            panel.set_shift(-width * (1.0 - value));
            scrim.set_opacity(value.clamp(0.0, 1.0));
        }));
        let this = Rc::new(Self {
            widget, panel, strip, scrim, content: content.clone().upcast(), before: RefCell::default(), mode: Cell::new(Mode::Wide), open: Cell::new(false), slide,
        });
        this.slide.done(glib::clone!(#[weak] this, move || {
            if this.mode.get() != Mode::Wide && !this.open.get() {
                this.panel.set_visible(false);
                this.scrim.set_visible(false);
            }
        }));
        this.panel.set_field(Some(this.under()));
        let outside = gtk::GestureClick::new();
        outside.connect_pressed(glib::clone!(#[weak] this, move |_, _, _, _| this.show(false)));
        this.scrim.add_controller(outside);
        this
    }

    /// Bara laterală e ascunsă până e cerută?
    pub fn is_drawer(&self) -> bool {
        self.mode.get() != Mode::Wide
    }

    pub fn is_open(&self) -> bool {
        self.is_drawer() && self.open.get()
    }

    /// Pe lat, sub panou sunt doar culorile.
    fn under(&self) -> Box<dyn Fn() -> Option<Field>> {
        let strip = self.strip.downgrade();
        Box::new(move || strip.upgrade().and_then(|strip| strip.field()))
    }

    /// Setarea „Culori în mișcare”.
    pub fn set_moving_colors(&self, on: bool) {
        self.strip.set_moving(on);
    }

    pub fn set_mode(&self, mode: Mode) {
        self.mode.set(mode);
        self.open.set(false);
        self.content.set_can_focus(true);
        self.before.take();
        self.slide.jump(1.0);
        let wide = mode == Mode::Wide;
        self.strip.set_visible(wide);
        self.panel.set_field(wide.then(|| self.under()));
        self.scrim.set_visible(false);
        self.panel.set_visible(wide);
        self.panel.set_halign(if mode == Mode::One { gtk::Align::Fill } else { gtk::Align::Start });
    }

    /// La închidere focusul se întoarce unde era, dacă nu l-a luat între timp altcineva.
    fn give_back_focus(&self) {
        let before = self.before.take().and_then(|w| w.upgrade()).filter(|w| w.is_mapped());
        let Some(root) = self.widget.root() else { return };
        if root.focus().is_none_or(|now| now.is_ancestor(&self.panel)) && !before.is_some_and(|w| w.grab_focus()) {
            root.set_focus(None::<&gtk::Widget>);
        }
    }

    /// Deschide sau închide bara laterală, când nu încape permanent.
    pub fn show(&self, open: bool) {
        if !self.is_drawer() || self.open.replace(open) == open {
            return;
        }
        if open {
            if !self.panel.is_visible() {
                self.slide.jump(0.0);
            }
            self.scrim.set_visible(true);
            self.panel.set_visible(true);
            self.before.replace(self.widget.root().and_then(|root| root.focus()).map(|w| w.downgrade()));
            // Tab nu trece în lista de sub panou.
            self.content.set_can_focus(false);
            self.panel.child_focus(gtk::DirectionType::TabForward);
        } else {
            self.content.set_can_focus(true);
            self.give_back_focus();
        }
        self.slide.to(if open { 1.0 } else { 0.0 }, if open { Feel::SOFT } else { Feel::CALM });
    }
}
