//! Un rând din lista de mesaje (72 px, din care 2 px între fundalurile rândurilor).
//!
//! GTK ține mereu 200 de rânduri, oricâte încap pe ecran, și le trece pe toate în revistă când unul vine sau
//! pleacă. De aceea rândul e gol, iar conținutul lui (peste 30 de widgeturi) îl au doar cele care se văd.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};

use super::group_row::{GroupRow, Press};
use super::motion::{self, RowPill};
use super::sections::{self, Item, Row, Slot};
use super::{date, places, widgets};
use crate::compose::valid_address;
use crate::model::{Account, Message, Role, Sort};
use crate::text;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct MessageRow {
        pub content: RefCell<Option<Rc<Content>>>,
        /// Mai multe mesaje sunt bifate: butoanele rândului nu mai apar.
        pub picking: Cell<bool>,
        /// S-a schimbat lățimea cât rândul nu se vedea.
        pub late: Cell<bool>,
        pub id: Cell<i64>,
        /// Umple rândul din mesajul lui.
        pub fill: RefCell<Option<Box<dyn Fn()>>>,
        /// Ce fac butoanele de pe rând.
        pub press: RefCell<Option<Press>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageRow {
        const NAME: &'static str = "RimiMailMessageRow";
        type Type = super::MessageRow;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for MessageRow {
        fn constructed(&self) {
            self.parent_constructed();
            let row = self.obj();
            row.add_css_class("msg");
            row.set_layout_manager(Some(glib::Object::new::<super::RowLayout>()));
            let hover = gtk::EventControllerMotion::new();
            hover.connect_enter(glib::clone!(#[weak] row, move |_, _, _| row.show_actions(true)));
            hover.connect_leave(glib::clone!(#[weak] row, move |_| row.show_actions(false)));
            row.add_controller(hover);
        }
    }
    impl WidgetImpl for MessageRow {
        fn unmap(&self) {
            self.parent_unmap();
            if self.content.borrow().is_some() {
                let row = self.obj();
                RESTING.with_borrow_mut(|all| {
                    all.retain(|other| other.upgrade().is_some_and(|other| other != *row));
                    all.push_back(row.downgrade());
                });
            }
        }

        fn map(&self) {
            self.parent_map();
            // Cele abia făcute trec o clipă pe aici toate 200; conținut primesc doar cele așezate.
            if self.late.replace(false) || self.content.borrow().is_none() {
                self.obj().queue_allocate();
            }
        }
    }
    impl BoxImpl for MessageRow {}

    type Press = Box<dyn Fn(Click)>;
    type Heights = HashMap<(Option<pango::FontDescription>, i32, bool), i32>;

    /// Ce se vede într-un rând.
    #[derive(Default)]
    pub struct Content {
        pub unread: gtk::Box,
        pub answered: gtk::Image,
        pub star: gtk::Image,
        pub sender: gtk::Label,
        pub account: gtk::Box,
        pub account_dot: gtk::Box,
        pub account_name: gtk::Label,
        pub time: gtk::Label,
        pub subject: gtk::Label,
        pub clip: gtk::Image,
        pub folder: gtk::Label,
        /// „Amânat”: mesajul s-a întors, de aceea stă sus deși e vechi.
        pub back: gtk::Label,
        pub snippet: gtk::Label,
        pub tick: gtk::Box,
        pub actions: RowPill,
        pub meta: gtk::Box,
        /// Semnele din stânga și restul rândului.
        pub gutter: gtk::Overlay,
        pub overlay: gtk::Overlay,
    }

    /// Așază un rând fără să îi măsoare textele. GTK ține 200 de rânduri și le măsoară pe toate la
    /// fiecare pixel cu care se mută marginea listei; toate au însă aceeași înălțime, fiindcă
    /// textele stau pe câte un rând.
    #[derive(Default)]
    pub struct RowLayout {
        /// Înălțimea știută și pentru ce stare a fontului și ce densitate.
        height: Cell<Option<((u32, bool), i32)>>,
    }

    thread_local! {
        /// Aceeași pentru toate rândurile, după font, mărimea textului din sistem și densitate: una singură
        /// se măsoară cu conținut cu tot.
        static HEIGHTS: RefCell<Heights> = RefCell::default();
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RowLayout {
        const NAME: &'static str = "RimiMailRowLayout";
        type Type = super::RowLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for RowLayout {}

    impl LayoutManagerImpl for RowLayout {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::ConstantSize
        }

        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let children = || std::iter::successors(widget.first_child(), |w| w.next_sibling());
            if orientation == gtk::Orientation::Horizontal {
                // Lista dă lățimea; conținutul se taie cu „…”.
                return (0, 0, -1, -1);
            }
            let key = (widget.pango_context().serial(), widget.has_css_class("compact"));
            let height = match self.height.get() {
                Some((of, height)) if of == key => height,
                _ => {
                    let dpi = gtk::Settings::default().map_or(0, |s| s.gtk_xft_dpi());
                    let shared = (widget.pango_context().font_description(), dpi, key.1);
                    let known = HEIGHTS.with_borrow(|all| all.get(&shared).copied());
                    let height = known.unwrap_or_else(|| {
                        if let Some(row) = widget.downcast_ref::<super::MessageRow>() {
                            row.dress();
                        }
                        children().map(|w| w.measure(orientation, -1).1).max().unwrap_or(0)
                    });
                    HEIGHTS.with_borrow_mut(|all| all.insert(shared, height));
                    self.height.set(Some((key, height)));
                    height
                }
            };
            (height, height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _: i32) {
            if let Some(row) = widget.downcast_ref::<super::MessageRow>() {
                // Un rând din afara ecranului se așază abia când ajunge pe el.
                if !row.is_mapped() {
                    return row.imp().late.set(true);
                }
                row.dress();
            }
            let mut left = 0;
            let mut child = widget.first_child();
            while let Some(w) = child {
                child = w.next_sibling();
                let room = width - left;
                let own = if child.is_some() { w.measure(gtk::Orientation::Horizontal, -1).1.min(room) } else { room };
                w.allocate(own, height, -1, Some(gsk::Transform::new().translate(&graphene::Point::new(left as f32, 0.0))));
                left += own;
            }
        }
    }

    impl Content {
        pub fn make() -> Rc<Self> {
            let content = Self::default();
            content.build();
            Rc::new(content)
        }

        fn build(&self) {
            let text = |label: &gtk::Label, classes: &[&str]| {
                label.set_xalign(0.0);
                label.set_ellipsize(pango::EllipsizeMode::End);
                label.set_single_line_mode(true);
                label.set_css_classes(classes);
            };
            let icon = |image: &gtk::Image, name: &str, tooltip: &str, class: &str| {
                image.set_icon_name(Some(name));
                image.set_pixel_size(14);
                image.set_tooltip_text(Some(tooltip));
                image.add_css_class(class);
            };
            text(&self.sender, &["t-sender"]);
            text(&self.account_name, &["t-meta", "soft"]);
            text(&self.time, &["t-meta", "soft", "tnum"]);
            text(&self.subject, &["t-ui", "subject"]);
            text(&self.snippet, &["t-snippet", "soft"]);
            text(&self.folder, &["t-meta", "folder-tag"]);
            text(&self.back, &["t-meta", "folder-tag", "back-tag"]);
            self.back.set_text(tr!("Amânat"));
            self.back.set_ellipsize(pango::EllipsizeMode::None);
            self.back.set_valign(gtk::Align::Center);
            self.folder.set_max_width_chars(16);
            self.folder.set_valign(gtk::Align::Center);
            icon(&self.answered, "rm-reply-symbolic", tr!("Ai răspuns"), "soft");
            icon(&self.star, "rm-star-filled-symbolic", tr!("Cu stea"), "star");
            icon(&self.clip, "rm-paperclip-symbolic", tr!("Are atașament"), "soft");
            self.unread.add_css_class("new-dot");
            self.unread.set_halign(gtk::Align::Center);
            self.account_dot.set_valign(gtk::Align::Center);
            self.sender.set_hexpand(true);
            self.subject.set_hexpand(true);

            let marks = widgets::column(4);
            marks.set_width_request(16);
            marks.append(&self.unread);
            marks.append(&self.answered);
            marks.append(&self.star);
            // Bifa stă peste primul semn: cu mouse-ul deasupra îi ia locul, fără să mute ceva.
            self.tick.add_css_class("tick");
            self.tick.set_halign(gtk::Align::Start);
            self.tick.set_valign(gtk::Align::Start);
            self.tick.set_tooltip_text(Some(&format!("{} (X)", tr!("Bifează"))));
            let mark = widgets::icon("check", 12);
            mark.set_hexpand(true);
            self.tick.append(&mark);
            self.gutter.set_child(Some(&marks));
            self.gutter.set_margin_start(4);
            self.gutter.set_margin_top(8);
            self.gutter.add_overlay(&self.tick);

            self.account.set_spacing(6);
            self.account.append(&self.account_dot);
            self.account.append(&self.account_name);
            self.meta.set_spacing(6);
            self.meta.append(&self.account);
            self.meta.append(&self.time);
            let first = widgets::row(6);
            first.append(&self.sender);
            first.append(&self.meta);
            let second = widgets::row(8);
            second.append(&self.subject);
            second.append(&self.clip);
            second.append(&self.back);
            second.append(&self.folder);

            let main = widgets::column(1);
            main.add_css_class("msg-main");
            main.set_hexpand(true);
            main.set_margin_start(8);
            main.set_margin_end(12);
            main.append(&first);
            main.append(&second);
            main.append(&self.snippet);

            // Acțiunile apar doar cu mouse-ul deasupra, în locul datei.
            self.actions.set_halign(gtk::Align::End);
            self.actions.set_valign(gtk::Align::Start);
            // Butoanele acoperă și jumătate din rândul al doilea.
            self.actions.cover(&[self.meta.upcast_ref(), self.clip.upcast_ref(), self.back.upcast_ref(), self.folder.upcast_ref()]);
            for (icon, tooltip, what) in [
                ("archive", tr!("Arhivează"), Click::Archive),
                ("trash-2", tr!("Șterge"), Click::Trash),
                ("star", tr!("Stea"), Click::Star),
            ] {
                let button = widgets::icon_button(icon, tooltip);
                // Focusul rămâne pe listă, ca tastele să meargă mai departe.
                button.set_focus_on_click(false);
                button.connect_clicked(move |button| {
                    // Conținutul trece de la un rând la altul.
                    let row = button.ancestor(super::MessageRow::static_type()).and_downcast::<super::MessageRow>();
                    if let Some(row) = row && let Some(press) = &*row.imp().press.borrow() {
                        press(what);
                    }
                });
                self.actions.append(&button);
            }
            self.overlay.set_child(Some(&main));
            self.overlay.set_hexpand(true);
            self.overlay.add_overlay(&self.actions);
        }
    }
}

thread_local! {
    /// Rândurile ieșite de pe ecran care încă își au conținutul, cel mai vechi primul.
    static RESTING: RefCell<VecDeque<glib::WeakRef<MessageRow>>> = RefCell::default();
}
/// Câte își păstrează conținutul: la o mică derulare înapoi e deja acolo.
const MOST_RESTING: usize = 24;

glib::wrapper! {
    pub struct MessageRow(ObjectSubclass<imp::MessageRow>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

glib::wrapper! {
    pub struct RowLayout(ObjectSubclass<imp::RowLayout>)
        @extends gtk::LayoutManager;
}

impl MessageRow {
    pub fn id(&self) -> i64 {
        self.imp().id.get()
    }

    /// Mesajul din listă s-a schimbat (citit, stea), dar e tot al acestui rând.
    pub fn refresh(&self) {
        if let Some(fill) = &*self.imp().fill.borrow() {
            fill();
        }
    }

    fn content(&self) -> Option<Rc<imp::Content>> {
        self.imp().content.borrow().clone()
    }

    /// Rândul ajunge pe ecran: primește conținutul unuia plecat de mult sau unul nou.
    fn dress(&self) {
        if self.imp().content.borrow().is_some() {
            return;
        }
        let old = RESTING.with_borrow_mut(|all| {
            // Unele s-au întors între timp pe ecran, altele nu mai există.
            all.retain(|row| row.upgrade().is_some_and(|row| !row.is_mapped()));
            if all.len() > MOST_RESTING { all.pop_front() } else { None }
        });
        let old = old.and_then(|row| row.upgrade()).and_then(|row| row.undress());
        let content = old.unwrap_or_else(imp::Content::make);
        self.append(&content.gutter);
        self.append(&content.overlay);
        self.imp().content.replace(Some(content));
        self.refresh();
    }

    fn undress(&self) -> Option<Rc<imp::Content>> {
        let content = self.imp().content.take()?;
        content.actions.dismiss();
        self.remove(&content.gutter);
        self.remove(&content.overlay);
        Some(content)
    }

    /// Starea din selecția multiplă; None când nu e nimic bifat în listă.
    fn set_picked(&self, ticked: Option<bool>) {
        self.imp().picking.set(ticked.is_some());
        if ticked.is_some() {
            self.show_actions(false);
        }
        let on = ticked == Some(true);
        set_class(self, "picking", ticked.is_some());
        set_class(self, "ticked", on);
        if let Some(content) = self.content() {
            set_class(&content.tick, "on", on);
        }
    }

    /// Ca mai sus, pentru un rând aflat deja în listă: află și cititorul de ecran. Cât se leagă un
    /// rând nou, `parent()` i-ar lua listei singura referință, deci acolo vorbește `GtkListItem`.
    pub fn pick(&self, ticked: Option<bool>) {
        self.set_picked(ticked);
        if let Some(item) = self.parent() {
            item.update_property(&[gtk::accessible::Property::Description(ticked_words(ticked))]);
        }
    }

    /// Arată sau ascunde butoanele de pe rând.
    pub fn show_actions(&self, on: bool) {
        if let Some(content) = self.content() {
            content.actions.reveal(on && !self.imp().picking.get() && self.id() > 0);
        }
    }

    /// E clicul pe bifă? Zona e mai mare decât desenul, ca să fie ușor de nimerit.
    fn on_tick(&self, x: f64, y: f64) -> bool {
        self.id() > 0 && x < TICK_ZONE.0 && y < TICK_ZONE.1
    }

    fn bind(&self, message: &Message, context: &Context) {
        let (account, query) = (context.account.as_ref(), context.query.as_str());
        let h = &message.header;
        let same = self.imp().id.replace(message.id) == message.id;
        self.set_picked(context.ticked);
        set_class(self, "compact", context.compact);
        set_class(self, "unread", !h.flags.seen);
        let Some(w) = self.content() else { return };
        if !same {
            w.actions.dismiss();
        }
        w.tick.set_visible(message.id > 0);
        w.snippet.set_visible(!context.compact);
        let person = person(message);
        // O adresă se taie la mijloc, ca domeniul să rămână la vedere.
        let middle = valid_address(&person).is_some();
        w.sender.set_ellipsize(if middle { pango::EllipsizeMode::Middle } else { pango::EllipsizeMode::End });
        highlight(&w.sender, &person, query);
        highlight(&w.subject, &subject_or_placeholder(&h.subject), query);
        highlight(&w.snippet, &message.preview, query);
        w.time.set_text(&when(message, context.waiting));

        motion::show_unread(&w.unread, message.id, !h.flags.seen);
        w.answered.set_visible(h.flags.answered);
        w.star.set_visible(h.flags.flagged);
        // Primul semn care se vede face loc bifei.
        let signs = [(w.unread.upcast_ref::<gtk::Widget>(), !h.flags.seen), (w.answered.upcast_ref(), h.flags.answered), (w.star.upcast_ref(), h.flags.flagged)];
        let first = signs.iter().position(|(_, on)| *on).filter(|_| message.id > 0);
        for (at, (sign, _)) in signs.iter().enumerate() {
            set_class(*sign, "lead", first == Some(at));
        }
        w.clip.set_visible(h.has_attachments);
        w.account.set_visible(account.is_some());
        if let Some(account) = account {
            w.account_name.set_text(&account.settings.name);
            let class = format!("acct-{}", account.color);
            w.account_dot.set_css_classes(&["dot", &class]);
        }
        w.back.set_visible(message.snoozed.is_some() && !context.waiting);
        w.folder.set_visible(context.folder.is_some());
        w.folder.set_text(context.folder.as_deref().unwrap_or_default());
        // Butoanele depind de dosar, iar rândurile se refolosesc.
        let star = if h.flags.flagged { ("star-filled", tr!("Scoate steaua")) } else { ("star", tr!("Stea")) };
        let (archive, trash) = (places::archive(message.role), places::trash(message.role));
        let mut button = w.actions.first_button();
        for (icon, title) in [(archive.icon, archive.title), (trash.icon, trash.title), star] {
            let Some(widget) = button else { break };
            button = widget.next_sibling();
            if let Some(widget) = widget.downcast_ref::<gtk::Button>() {
                widgets::set_icon_button(widget, icon, title);
            }
        }
    }
}

/// Ce arată un rând al listei; None pentru un titlu de grup.
pub fn slot(widget: &gtk::Widget) -> Option<Slot> {
    let child = widget.first_child()?;
    let mail = child.downcast_ref::<MessageRow>().map(|row| Slot::Mail(row.id()));
    mail.or_else(|| child.downcast_ref::<GroupRow>().and_then(GroupRow::slot))
}

/// Recunoaște un rând sau un titlu de grup și după ce lista s-a schimbat.
pub fn key(widget: &gtk::Widget) -> Option<u64> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    match slot(widget) {
        Some(Slot::Mail(id)) => return Some(id as u64 & !(1 << 63)),
        Some(slot) => slot.hash(&mut hash),
        None => widget.first_child()?.downcast_ref::<gtk::Label>()?.text().hash(&mut hash),
    }
    Some(hash.finish() | 1 << 63)
}

/// Colțul din stânga sus al rândului, unde clicul bifează.
const TICK_ZONE: (f64, f64) = (30.0, 40.0);

/// În „Amânate” se vede când se întoarce; în rest, ora după care stă în listă.
fn when(message: &Message, waiting: bool) -> String {
    let time = date::now().map(|now| if waiting { date::ahead(message.when(), &now) } else { date::short(message.when(), &now) });
    time.unwrap_or_default()
}

/// Ce aude cine folosește un cititor de ecran: tot ce se vede pe rând, în afară de fragment.
fn spoken(message: &Message, context: &Context, time: &str) -> String {
    let flags = &message.header.flags;
    let mut words = vec![person(message), subject_or_placeholder(&message.header.subject), time.to_owned()];
    let signs = [
        (flags.flagged, tr!("Cu stea")),
        (message.header.has_attachments, tr!("Are atașament")),
        (flags.answered, tr!("Ai răspuns")),
        (message.snoozed.is_some() && !context.waiting, tr!("Amânat")),
    ];
    words.extend(signs.iter().filter(|(on, _)| *on).map(|(_, sign)| (*sign).to_owned()));
    // traducere: pe rândul unui mesaj, pentru cititorul de ecran: dosarul în care stă
    words.extend(context.folder.as_ref().map(|folder| trf!("în {folder}", folder = folder)));
    // traducere: pe rândul unui mesaj, pentru cititorul de ecran
    words.extend(context.account.as_ref().map(|account| trf!("contul {account}", account = account.settings.name)));
    words.retain(|word| !word.is_empty());
    let words = words.join(", ");
    if flags.seen { words } else { format!("{} {words}", tr!("Necitit.")) }
}

fn ticked_words(ticked: Option<bool>) -> &'static str {
    if ticked == Some(true) { tr!("Bifat") } else { "" }
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

/// Câte rânduri ține GTK pentru o listă lungă, cu puțină rezervă.
const MOST_SPARE: usize = 210;

/// Ce mai trebuie știut despre un rând, în afară de mesaj.
#[derive(Default)]
pub struct Context {
    /// Contul, când lista amestecă mai multe.
    pub account: Option<Account>,
    /// Numele dosarului, când lista amestecă mai multe.
    pub folder: Option<String>,
    /// Textul căutat, de evidențiat.
    pub query: String,
    /// În selecția multiplă: bifat sau nu.
    pub ticked: Option<bool>,
    pub compact: bool,
    /// Lista mesajelor amânate, unde data spune când se întorc.
    pub waiting: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Click {
    Row,
    /// Clic pe bifă sau cu Ctrl.
    Tick,
    /// Clic cu Shift.
    Range,
    /// Clic dreapta, în locul acesta de pe rând.
    Menu(f64, f64),
    Archive,
    Trash,
    Star,
}

/// `clicked` rulează la orice clic pe un rând, și pe cel deja selectat. `pressed` e la fel, pentru rândurile care
/// nu sunt mesaje. `made` primește fiecare rând nou.
pub fn factory(
    context: impl Fn(&Message) -> Context + 'static,
    compact: impl Fn() -> bool + 'static,
    clicked: impl Fn(&MessageRow, i64, Click) + 'static,
    pressed: impl Fn(&GroupRow, Slot, Press) + 'static,
    made: impl Fn(&MessageRow) + 'static,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let (clicked, pressed) = (Rc::new(clicked), Rc::new(pressed));
    // Altă listă înseamnă pentru GTK alte 200 de rânduri; cele dinainte se păstrează și se
    // refolosesc, altfel schimbarea dosarului ar ține fereastra pe loc două zecimi de secundă.
    // La `teardown` GTK a scos deja rândul din elementul listei, deci se ține minte al cui a fost.
    let used: Rc<RefCell<HashMap<gtk::ListItem, MessageRow>>> = Rc::default();
    let spare: Rc<RefCell<Vec<MessageRow>>> = Rc::default();
    factory.connect_teardown(glib::clone!(#[strong] used, #[strong] spare, move |_, item| {
        let row = item.downcast_ref::<gtk::ListItem>().and_then(|item| used.borrow_mut().remove(item));
        let room = spare.borrow().len() < MOST_SPARE;
        spare.borrow_mut().extend(row.filter(|row| room && row.parent().is_none()));
    }));
    let fill = Rc::new(move |item: &gtk::ListItem| {
        let Some(data) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
        let data = data.borrow::<Item>();
        // Spațiul dintre carduri stă pe rândul listei, deasupra titlului: acolo nu răspunde la mouse. Un rând abia
        // făcut nu e încă în fereastră și nu trebuie atins, că GTK l-ar pierde; pe el îl pune `GroupRow::root`.
        if let Some(outer) = item.child().filter(|row| row.root().is_some()).and_then(|row| row.parent()) {
            set_class(&outer, "card-top", matches!(&data.row, Row::Group(group) if group.card));
        }
        if let Some(row) = item.child().and_downcast::<GroupRow>() {
            item.set_accessible_description("");
            item.set_accessible_label(&row.bind(&data.row, data.slot(), compact()));
        } else if let (Some(row), Some(message)) = (item.child().and_downcast::<MessageRow>(), data.message()) {
            let context = context(message);
            row.bind(message, &context);
            set_class(row.upcast_ref::<gtk::Widget>(), "tail", data.tail);
            item.set_accessible_description(ticked_words(context.ticked));
            item.set_accessible_label(&spoken(message, &context, &when(message, context.waiting)));
        }
    });
    let filler = glib::clone!(#[strong] fill, move |item: &gtk::ListItem| -> Option<Box<dyn Fn()>> {
        Some(Box::new(glib::clone!(#[weak] item, #[strong] fill, move || fill(&item))))
    });
    let mail = Rc::new(glib::clone!(#[strong] used, #[strong] spare, move |item: &gtk::ListItem| {
        let again = spare.borrow_mut().pop();
        if let Some(row) = again {
            row.imp().fill.replace(filler(item));
            item.set_child(Some(&row));
            used.borrow_mut().insert(item.clone(), row);
            return;
        }
        let row: MessageRow = glib::Object::new();
        row.imp().fill.replace(filler(item));
        let press = glib::clone!(#[weak] row, #[strong] clicked, move |what: Click| clicked(&row, row.id(), what));
        row.imp().press.replace(Some(Box::new(press.clone())));
        let click = gtk::GestureClick::new();
        click.connect_released(glib::clone!(#[weak] row, #[strong] clicked, move |gesture, _, x, y| {
            let held = gesture.current_event_state();
            // Bifa se vede doar cu mouse-ul deasupra; cu degetul, apăsarea lungă începe selecția.
            let finger = gesture.current_sequence().is_some();
            let on_tick = row.on_tick(x, y) && (!finger || row.imp().picking.get());
            let what = match () {
                () if held.contains(gdk::ModifierType::SHIFT_MASK) => Click::Range,
                () if held.contains(gdk::ModifierType::CONTROL_MASK) || on_tick => Click::Tick,
                () => Click::Row,
            };
            // Altfel lista ar alege rândul, deci s-ar deschide mesajul.
            if row.imp().picking.get() || matches!(what, Click::Tick | Click::Range) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
            clicked(&row, row.id(), what);
        }));
        row.add_controller(click);
        let menu = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        // La ridicarea butonului: altfel chiar ea ar putea închide meniul abia deschis.
        menu.connect_released(glib::clone!(#[weak] row, #[strong] clicked, move |gesture, _, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            clicked(&row, row.id(), Click::Menu(x, y));
        }));
        row.add_controller(menu);
        let long = gtk::GestureLongPress::builder().touch_only(true).build();
        long.connect_pressed(move |gesture, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            press(Click::Tick);
        });
        row.add_controller(long);
        made(&row);
        item.set_child(Some(&row));
        used.borrow_mut().insert(item.clone(), row);
    }));
    factory.connect_setup(glib::clone!(#[strong] mail, move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            mail(item);
        }
    }));
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        // GTK trece un element de la un rând la altul, oricare ar fi ele.
        let is_mail = item.item().and_downcast::<glib::BoxedAnyObject>().is_none_or(|data| data.borrow::<Item>().message().is_some());
        let had_mail = item.child().is_some_and(|child| child.is::<MessageRow>());
        if is_mail != had_mail {
            // Un grup nu se alege: mesajul deschis rămâne cel ales.
            item.set_selectable(is_mail);
            item.set_activatable(is_mail);
            if is_mail {
                mail(item);
            } else {
                let row = GroupRow::new(
                    glib::clone!(#[strong] pressed, move |row: &GroupRow, slot, what| pressed(row, slot, what)),
                    glib::clone!(#[weak] item, #[strong] fill, move || fill(&item)),
                );
                item.set_child(Some(&row));
                let old = used.borrow_mut().remove(item);
                spare.borrow_mut().extend(old);
            }
        }
        fill(item);
    });
    factory
}

/// Separatoarele dintre grupuri; ce scrie pe ele depinde de ordine.
pub fn header_factory(sort: impl Fn() -> Sort + 'static) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        if let Some(header) = item.downcast_ref::<gtk::ListHeader>() {
            header.set_child(Some(&widgets::label("", &["t-section", "group-title"])));
        }
    });
    factory.connect_bind(move |_, item| {
        let Some(header) = item.downcast_ref::<gtk::ListHeader>() else { return };
        let label = header.child().and_downcast::<gtk::Label>();
        let data = header.item().and_downcast::<glib::BoxedAnyObject>();
        if let (Some(label), Some(data)) = (label, data) {
            label.set_text(&sections::title(sort(), data.borrow::<Item>().section));
            label.set_visible(!label.text().is_empty());
        }
    });
    factory
}

fn highlight(label: &gtk::Label, content: &str, query: &str) {
    label.set_text(content);
    let found = text::matches(content, query);
    if found.is_empty() {
        label.set_attributes(None);
        return;
    }
    let attributes = pango::AttrList::new();
    let rgb = |name: &str| {
        let c = widgets::theme_color(name);
        [c.red(), c.green(), c.blue()].map(|v| (v * 65535.0) as u16)
    };
    let ([r, g, b], [ir, ig, ib]) = (rgb("accent-soft"), rgb("ink"));
    for (start, end) in found {
        for mut attribute in [
            pango::AttrColor::new_background(r, g, b),
            pango::AttrColor::new_foreground(ir, ig, ib),
        ] {
            attribute.set_start_index(start as u32);
            attribute.set_end_index(end as u32);
            attributes.insert(attribute);
        }
    }
    label.set_attributes(Some(&attributes));
}

/// Curățat și aici, fiindcă rândurile vechi din baza de date au ajuns acolo neatinse.
pub fn sender_name(message: &Message) -> String {
    let h = &message.header;
    let name = text::header_line(&h.from_name, 200);
    if name.is_empty() { text::header_line(&h.from_addr, 320) } else { name }
}

/// Un nume care e chiar altă adresă ar ascunde expeditorul adevărat, deci se arată adresa.
pub fn honest_name(message: &Message) -> String {
    let name = sender_name(message);
    let address = text::header_line(&message.header.from_addr, 320);
    let lies = !address.is_empty() && valid_address(&name).is_some() && !name.eq_ignore_ascii_case(&address);
    if lies { address } else { name }
}

/// Pentru locurile fără alt text în jur: un rând gol din meniul de sus ar fi luat drept linie.
pub fn someone(message: &Message, max: usize) -> String {
    let names = [honest_name(message), message.header.from_addr.clone()];
    let mut names = names.iter().map(|name| text::header_line(name, max));
    // Un nume doar din semne invizibile e tot gol.
    names.find(|name| name.chars().any(char::is_alphanumeric)).unwrap_or_else(|| tr!("Expeditor necunoscut").to_owned())
}

/// Culoarea cercului cu inițiale, `avatar-N` din style.css.
pub fn avatar_color(name: &str) -> usize {
    name.chars().fold(0, |sum: u32, c| sum.wrapping_add(c as u32)) as usize % 4
}

/// Cine apare pe rând: la mesajele trimise, cel căruia i s-a scris.
pub fn person(message: &Message) -> String {
    // La ciornele locale (id negativ) numele spune deja „Către”.
    if message.id < 0 || !matches!(message.role, Role::Sent | Role::Drafts) {
        return honest_name(message);
    }
    match text::header_line(&message.header.recipients, 320) {
        to if to.is_empty() => tr!("Fără destinatar").to_owned(),
        to => text::addressed(&to),
    }
}

pub fn subject_or_placeholder(subject: &str) -> String {
    let subject = text::header_line(subject, 500);
    if subject.is_empty() { tr!("(fără subiect)").to_owned() } else { subject }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Header;

    fn message(seen: bool, subject: &str) -> Message {
        let mut header = Header { from_name: "Ana Pop".into(), from_addr: "ana@example.com".into(), subject: subject.into(), ..Default::default() };
        header.flags.seen = seen;
        Message { id: 7, account_id: 1, folder_id: 1, role: Role::Inbox, header, preview: String::new(), snoozed: None, kind: Default::default() }
    }

    #[test]
    fn a_row_is_spoken_as_it_is_seen() {
        let plain = Context::default();
        assert_eq!(spoken(&message(true, "Raport"), &plain, "14:32"), "Ana Pop, Raport, 14:32");
        assert_eq!(spoken(&message(false, "Raport"), &plain, "14:32"), "Necitit. Ana Pop, Raport, 14:32");
        assert_eq!(spoken(&message(true, ""), &plain, "ieri"), "Ana Pop, (fără subiect), ieri");
    }

    #[test]
    fn all_the_signs_are_spoken() {
        let mut m = message(false, "Raport");
        (m.header.flags.flagged, m.header.flags.answered, m.header.has_attachments, m.snoozed) = (true, true, true, Some(1));
        let place = Context { folder: Some("Arhivă".into()), ..Default::default() };
        assert_eq!(spoken(&m, &place, "14:32"), "Necitit. Ana Pop, Raport, 14:32, Cu stea, Are atașament, Ai răspuns, Amânat, în Arhivă");
        // În „Amânate” toate sunt amânate.
        let waiting = Context { waiting: true, ..Default::default() };
        assert_eq!(spoken(&m, &waiting, "mâine, 08:00"), "Necitit. Ana Pop, Raport, mâine, 08:00, Cu stea, Are atașament, Ai răspuns");
    }

    #[test]
    fn a_draft_is_spoken_by_its_recipient() {
        let mut m = message(true, "Raport");
        (m.role, m.header.recipients) = (Role::Drafts, "bob@example.com".into());
        assert_eq!(spoken(&m, &Context::default(), "14:32"), "Către: bob@example.com, Raport, 14:32");
    }
}
