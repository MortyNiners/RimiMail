//! Coloana mesajului deschis.

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib, graphene};

use super::attachments::Attachments;
use super::conversation::Strip;
use super::glass::{Glass, GlassHost, Optics};
use super::invite::{self, InviteCard};
use super::logo::Logo;
use super::frames::What;
use super::motion::{self, Icon, Rise};
use super::rich_view::{self, PROSE_WIDTH, RichView};
use super::web_view::{Images, Mail, WebMail};
use super::{date, left_clamp, row, widgets};
use crate::imap::MailError;
use crate::invite::Answer;
use crate::model::{Account, Content, Message, Part, Role};
use crate::{rich, text};

/// Bara de sus: 8 + 36 + 8 px.
const BAR_HEIGHT: i32 = 52;

/// Ce poate cere utilizatorul din bara mesajului.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    Reply,
    ReplyAll,
    Forward,
    Archive,
    Trash,
    Star,
    More,
    /// Încă o încercare de a descărca textul.
    Retry,
    /// Atașamentele, după `Part::index`.
    OpenPart(usize),
    SavePart(usize),
    SaveAll,
    /// Mesajul s-a descărcat în parte: se aduce lista întreagă de atașamente.
    AllParts,
    /// Mesajul întreg, cu imaginile din internet, în browser.
    Browser,
    /// O ciornă de pe server, continuată aici.
    ContinueDraft,
    MoveTo,
    Snooze,
    /// Alt mesaj din aceeași conversație.
    Visit(i64),
    /// Pagina sau mesajul de dezabonare, după o întrebare.
    Unsubscribe,
    Print,
    /// Mesajul întreg, ca fișier `.eml`.
    SaveMessage,
    /// Mesajul așa cum a venit, ca text.
    Source,
    /// Răspunsul la invitația din mesaj.
    Answer(Answer),
    /// Evenimentul din invitație, în aplicația de calendar.
    OpenInvite,
}

pub struct Reader {
    pub widget: gtk::Box,
    pub more: gtk::Button,
    pub star: gtk::Button,
    pub back: gtk::Button,
    /// Butoanele ferestrei; pe ecran îngust rămâne doar închiderea.
    controls: Glass,
    close: Glass,
    back_glass: Glass,
    /// Răspuns, triere, mai multe.
    groups: [Glass; 3],
    page: gtk::Box,
    rise: Rise,
    stack: gtk::Stack,
    error: gtk::Label,
    subject: gtk::Label,
    avatar: gtk::Label,
    sender: gtk::Label,
    address: gtk::Label,
    to: gtk::Label,
    clip: gtk::Button,
    date: gtk::Label,
    account: gtk::Box,
    details_link: gtk::Button,
    details: gtk::Grid,
    unsubscribe: gtk::Button,
    /// Celelalte mesaje din conversație.
    pub strip: Rc<Strip>,
    draft_band: gtk::Box,
    web_band: gtk::Box,
    long_band: gtk::Box,
    /// Același mesaj prea lung, când browserul ar cere și imagini din internet.
    long_web_band: gtk::Box,
    /// Mesajele HTML, așa cum au fost trimise.
    web: Rc<WebMail>,
    images_band: gtk::Box,
    /// Desenul nu a mers: se vede varianta simplă.
    plain_band: gtk::Box,
    pub invite: InviteCard,
    body: RichView,
    quote_button: gtk::Button,
    quote: RichView,
    attachments: Rc<Attachments>,
    /// Rânduri goale în locul textului, doar dacă întârzie.
    waiting: gtk::Box,
    wait_timer: Rc<RefCell<Option<glib::SourceId>>>,
    scroller: gtk::ScrolledWindow,
    /// Arhivează și Șterge își schimbă rostul după dosar.
    archive: gtk::Button,
    trash: gtk::Button,
    role: Cell<Role>,
    /// Amprenta conținutului arătat, ca același mesaj venit din nou să nu piardă locul și selecția:
    /// a textului, apoi a atașamentelor.
    shown: Cell<Option<(u64, u64)>>,
    /// Imaginile care se văd în text, deci nu mai sunt și atașamente.
    placed: RefCell<Vec<String>>,
    /// Mesajul arătat; dacă i se schimbă doar conținutul, cititorul rămâne unde era.
    shown_id: Cell<Option<i64>>,
    /// Steaua mesajului arătat; necunoscută cât abia se deschide.
    starred: Cell<Option<bool>>,
}

/// Cât păstrează din nume un antet strâmt.
const SENDER_WIDTH: i32 = 90;
const ADDRESS_WIDTH: i32 = 50;

/// Un text care vine mai repede de atât apare direct, fără nimic în locul lui.
const PATIENCE: Duration = Duration::from_millis(150);

/// Câte adrese arată „Detalii”.
const MAX_RECIPIENTS: usize = 100;

/// Text care se poate selecta cu mouse-ul. Fără focus, altfel GTK îl
/// selectează întreg când se deschide mesajul.
fn selectable(classes: &[&str]) -> gtk::Label {
    let label = widgets::paragraph("", classes);
    label.set_selectable(true);
    label.set_focusable(false);
    // Altfel eticheta oprește Tab fără să ia focusul: butoanele mesajului n-ar mai fi atinse.
    label.set_can_focus(false);
    label
}

impl Reader {
    pub fn new(ask: impl Fn(Ask) + Clone + 'static) -> Self {
        // Bara de sus
        let back = widgets::icon_button("chevron-right", tr!("Înapoi la listă"));
        let flip = Icon::new("chevron-right", 16).flipped();
        back.set_child(Some(&flip));
        motion::lively(&back, &flip);
        let icon_button = |name, tooltip: &str, what| {
            let button = widgets::icon_button(name, tooltip);
            let ask = ask.clone();
            button.connect_clicked(move |_| ask(what));
            button
        };
        let star = icon_button("star", &format!("{} (S)", tr!("Stea")), Ask::Star);
        let more = icon_button("ellipsis-vertical", tr!("Mai multe acțiuni"), Ask::More);
        let archive = icon_button("archive", &format!("{} (E)", tr!("Arhivează")), Ask::Archive);
        let trash = icon_button("trash-2", &format!("{} (Delete)", tr!("Șterge")), Ask::Trash);
        // Fiecare grup e o bucată de sticlă care plutește peste mesaj.
        let group = |buttons: &[gtk::Button]| {
            let glass = Glass::new(Optics::CAPSULE, &widgets::capsule(buttons));
            glass.set_halign(gtk::Align::Start);
            glass.set_valign(gtk::Align::Start);
            glass.set_margin_top(8);
            glass
        };
        let groups = [
            group(&[
                icon_button("reply", &format!("{} (Ctrl+R)", tr!("Răspunde")), Ask::Reply),
                icon_button("reply-all", &format!("{} (Ctrl+Shift+R)", tr!("Răspunde tuturor")), Ask::ReplyAll),
                icon_button("forward", tr!("Redirecționează"), Ask::Forward),
            ]),
            group(&[archive.clone(), trash.clone()]),
            group(&[star.clone(), more.clone()]),
        ];
        let back_glass = group(std::slice::from_ref(&back));
        let controls = widgets::window_controls();
        let close = widgets::close_button();
        for glass in [&controls, &close] {
            glass.set_halign(gtk::Align::End);
            glass.set_valign(gtk::Align::Start);
            glass.set_margin_top(8);
            glass.set_margin_end(8);
        }

        // Antetul mesajului
        let subject = selectable(&["t-subject"]);
        subject.set_accessible_role(gtk::AccessibleRole::Heading);
        let avatar = gtk::Label::new(None);
        avatar.set_valign(gtk::Align::Center);
        let sender = widgets::label("", &["t-sender"]);
        let address = widgets::label("", &["t-ui", "ink-3"]);
        // De la început, ca domeniul adevărat să rămână la vedere.
        address.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        let from = widgets::row(6);
        from.append(&sender);
        from.append(&address);
        let to = widgets::label("", &["t-ui", "ink-3"]);
        let who = widgets::column(0);
        who.set_hexpand(true);
        who.set_valign(gtk::Align::Center);
        // Lângă destinatar, nu lângă nume: acolo adresa are nevoie de tot locul.
        let unsubscribe = widgets::link(tr!("Dezabonează-te"), "t-meta");
        unsubscribe.set_tooltip_text(Some(tr!("Nu mai primi mesaje de la acest expeditor")));
        unsubscribe.set_visible(false);
        if let Some(label) = unsubscribe.child().and_downcast::<gtk::Label>() {
            label.set_ellipsize(gtk::pango::EllipsizeMode::None);
        }
        let leave = ask.clone();
        unsubscribe.connect_clicked(move |_| leave(Ask::Unsubscribe));
        let second = widgets::row(8);
        second.append(&to);
        second.append(&unsubscribe);
        who.append(&from);
        who.append(&second);

        let clip = gtk::Button::builder()
            .child(&widgets::icon("paperclip", 14))
            .css_classes(["rm", "clip"])
            .tooltip_text(tr!("Arată atașamentele"))
            .valign(gtk::Align::Center)
            .build();
        let date = widgets::label("", &["t-meta", "tnum"]);
        date.set_ellipsize(gtk::pango::EllipsizeMode::None);
        let when = widgets::row(4);
        when.append(&clip);
        when.append(&date);
        let account = widgets::row(6);
        let details_link = widgets::link(tr!("Detalii"), "t-meta");
        let meta = widgets::column(2);
        meta.add_css_class("ink-3");
        meta.set_valign(gtk::Align::Start);
        for line in [when.upcast_ref::<gtk::Widget>(), account.upcast_ref(), details_link.upcast_ref()] {
            line.set_halign(gtk::Align::End);
            meta.append(line);
        }
        // Cu text mare într-o fereastră îngustă, data trece sub expeditor, în loc să iasă din ea.
        let fields = adw::WrapBox::builder().child_spacing(12).line_spacing(4).wrap_policy(adw::WrapPolicy::Minimum).hexpand(true).build();
        fields.append(&who);
        fields.append(&meta);
        let people = widgets::row(12);
        people.append(&avatar);
        people.append(&fields);
        let head = widgets::column(12);
        head.add_css_class("reader-head");
        head.append(&subject);
        head.append(&people);

        let details = gtk::Grid::builder()
            .column_spacing(12)
            .row_spacing(4)
            .margin_top(12)
            .css_classes(["panel", "details"])
            .visible(false)
            .build();
        details_link.connect_clicked(glib::clone!(
            #[weak]
            details,
            move |link| {
                let open = !details.is_visible();
                details.set_visible(open);
                set_expanded(link, open);
            }
        ));
        set_expanded(&details_link, false);

        // Conținutul, cel mult ~72 de caractere pe rând
        let body = RichView::new(None);
        body.update_property(&[gtk::accessible::Property::Label(tr!("Textul mesajului"))]);
        let quote = RichView::new(Some("quote"));
        quote.update_property(&[gtk::accessible::Property::Label(tr!("Textul citat"))]);
        let quote_card = widgets::column(0);
        quote_card.add_css_class("panel");
        quote.set_margin_start(16);
        quote.set_margin_end(16);
        quote.set_margin_top(12);
        quote.set_margin_bottom(12);
        quote_card.append(&quote);
        quote_card.set_visible(false);
        let quote_button = widgets::button(tr!("Arată textul citat"), Some("ellipsis"), "");
        quote_button.set_halign(gtk::Align::Start);
        quote_button.connect_clicked(glib::clone!(
            #[weak]
            quote_card,
            move |button| {
                let show = !quote_card.is_visible();
                quote_card.set_visible(show);
                set_expanded(button, show);
                let text = if show { tr!("Ascunde textul citat") } else { tr!("Arată textul citat") };
                let label = button.child().and_then(|c| c.last_child()).and_downcast::<gtk::Label>();
                if let Some(label) = label {
                    label.set_text(text);
                }
            }
        ));
        set_expanded(&quote_button, false);
        let strip = Strip::new(ask.clone());
        let content = widgets::column(12);
        content.set_margin_top(20);
        content.append(&strip.widget);
        let band = |icon, title: &str, text: &str, action: &str, what: Ask| {
            let button = widgets::button(action, None, "");
            let ask = ask.clone();
            button.connect_clicked(move |_| ask(what));
            let band = widgets::band(icon, "", title, text, &[&button]);
            band.set_visible(false);
            content.append(&band);
            band
        };
        let draft_band = band("square-pen", tr!("Ciornă păstrată pe server"), "", tr!("Continuă scrierea"), Ask::ContinueDraft);
        let web_band = band("image", tr!("Imaginile din internet nu se încarcă singure"), "", tr!("Vezi în browser"), Ask::Browser);
        let long = tr!("Mesajul e prea lung și apare doar în parte");
        let long_band = band("circle-alert", long, "", tr!("Vezi în browser"), Ask::Browser);
        let long_web_band =
            band("circle-alert", long, tr!("În browser se încarcă și imaginile din internet."), tr!("Vezi în browser"), Ask::Browser);
        let plain_band = widgets::band("circle-alert", "", tr!("Mesajul apare simplificat"), tr!("Forma lui originală nu s-a putut desena."), &[]);
        let show_images = widgets::button(tr!("Arată imaginile"), None, "");
        let images_band = widgets::band("image", "", tr!("Imaginile din internet așteaptă"), tr!("Expeditorul poate afla că ai deschis mesajul."), &[&show_images]);
        for band in [&plain_band, &images_band] {
            band.set_visible(false);
            content.append(band);
        }
        images_band.set_margin_bottom(12);
        let invite = InviteCard::new(ask.clone());
        content.append(&invite.widget);
        content.append(&body);
        content.append(&quote_button);
        content.append(&quote_card);
        let line = left_clamp::at_most(&content, PROSE_WIDTH);
        // Mesajul HTML are toată lățimea cititorului; atașamentele vin după el.
        let place = widgets::column(0);
        let web = WebMail::new(
            glib::clone!(#[weak] place, move |link| widgets::open_link(&place, link)),
            glib::clone!(#[weak] place, move |link| place.set_tooltip_text(link)),
            glib::clone!(#[weak] images_band, move || images_band.set_visible(true)),
        );
        web.widget.update_property(&[gtk::accessible::Property::Label(tr!("Mesajul"))]);
        web.widget.set_visible(false);
        place.append(&web.widget);
        show_images.connect_clicked(glib::clone!(#[weak] web, #[weak] images_band, move |_| {
            images_band.set_visible(false);
            web.allow_images();
        }));
        let attachments = Attachments::new(ask.clone());
        let files = left_clamp::at_most(&attachments.widget, PROSE_WIDTH);
        files.set_margin_top(12);

        let page = widgets::column(0);
        page.append(&head);
        page.append(&details);
        page.append(&line);
        let waiting = bones();
        page.append(&waiting);
        page.append(&place);
        page.append(&files);
        page.set_margin_start(24);
        page.set_margin_end(24);
        page.set_margin_top(BAR_HEIGHT + 12);
        page.set_margin_bottom(24);
        let rise = Rise::page(&page);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&rise)
            .build();
        motion::glide(&scroller, What::Mail);
        // Când se trece de la un mesaj HTML la unul simplu sau invers, focusul ajunge pe zona derulată;
        // săgețile ar muta mai departe focusul, până pe marginea listei.
        let arrows = gtk::EventControllerKey::new();
        arrows.connect_key_pressed(glib::clone!(#[weak] scroller, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, state| {
            let step = match key {
                gdk::Key::Up | gdk::Key::KP_Up => gtk::ScrollType::StepUp,
                gdk::Key::Down | gdk::Key::KP_Down => gtk::ScrollType::StepDown,
                _ => return glib::Propagation::Proceed,
            };
            if !scroller.is_focus() || state.intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            scroller.emit_scroll_child(step, false);
            glib::Propagation::Stop
        }));
        scroller.add_controller(arrows);
        clip.connect_clicked(glib::clone!(#[weak] scroller, #[weak] page, #[weak(rename_to = target)] attachments.widget, move |_| {
            if let Some(place) = target.compute_point(&page, &graphene::Point::new(0.0, 0.0)) {
                scroller.vadjustment().set_value(f64::from(place.y()));
            }
        }));

        let error = widgets::paragraph("", &["t-ui"]);
        let failed = widgets::empty("triangle-alert", tr!("Mesajul nu s-a putut încărca"), "", None);
        error.set_xalign(0.5);
        error.set_justify(gtk::Justification::Center);
        failed.append(&error);
        let retry = widgets::button(tr!("Reîncearcă"), None, "");
        retry.set_halign(gtk::Align::Center);
        retry.set_margin_top(8);
        let again = ask.clone();
        retry.connect_clicked(move |_| again(Ask::Retry));
        failed.append(&retry);

        let stack = gtk::Stack::builder().vexpand(true).build();
        stack.add_named(&resting(), Some("empty"));
        stack.add_named(&scroller, Some("message"));
        stack.add_named(&failed, Some("error"));

        // Fereastra se poate trage de zona barei; textul se estompează ușor sub butoane.
        let handle = gtk::WindowHandle::builder()
            .css_classes(["soft-edge"])
            .valign(gtk::Align::Start)
            .height_request(BAR_HEIGHT + 12)
            .build();
        let below = gtk::Overlay::builder().child(&stack).build();
        below.add_overlay(&handle);
        let host = GlassHost::new(&below);
        for glass in groups.iter().chain([&back_glass, &controls, &close]) {
            host.add_glass(glass);
        }
        host.set_vexpand(true);
        let widget = widgets::column(0);
        widget.add_css_class("reader-pane");
        widget.append(&host);

        Self {
            widget, more, star, back, controls, close, back_glass, groups, page, rise, stack, error, subject, avatar, sender, address,
            to, clip, date, account, details_link, details, unsubscribe, strip, draft_band, web_band, long_band, long_web_band, web, images_band, plain_band, invite, body, quote_button, quote,
            attachments, waiting, wait_timer: Rc::default(), placed: RefCell::default(), scroller, archive, trash, role: Cell::new(Role::Inbox), shown: Cell::default(), shown_id: Cell::default(),
            starred: Cell::default(),
        }
        .ready()
    }

    fn ready(self) -> Self {
        self.set_narrow(false);
        self.show_empty();
        self
    }

    /// Pe o singură coloană apare „Înapoi” și rămâne doar butonul de închidere.
    pub fn set_narrow(&self, narrow: bool) {
        self.back_glass.set_visible(narrow);
        self.close.set_visible(narrow);
        self.controls.set_visible(!narrow);
        let (mut x, gap) = if narrow { (8 + 40 + 6, 6) } else { (16, 8) };
        self.back_glass.set_margin_start(8);
        for (glass, buttons) in self.groups.iter().zip([3, 2, 2]) {
            glass.set_margin_start(x);
            // Celule de 32 px, 2 px între ele, 4 px pe margini.
            x += buttons * 32 + (buttons - 1) * 2 + 8 + gap;
        }
        let side = if narrow { 16 } else { 24 };
        self.page.set_margin_start(side);
        self.page.set_margin_end(side);
    }

    /// Fără mesaj, butoanele rămân la locul lor, dar inactive.
    fn enable(&self, on: bool) {
        for glass in &self.groups {
            glass.set_sensitive(on);
        }
        // La propria ciornă nu se răspunde; se continuă.
        self.groups[0].set_sensitive(on && self.role.get() != Role::Drafts);
    }

    /// Butoanele de triere, după dosarul în care stă mesajul. `show_header` o cheamă singur.
    pub fn set_role(&self, role: Role) {
        self.role.set(role);
        let (icon, title) = match role {
            Role::Junk => ("inbox", tr!("Nu e spam")),
            Role::Trash | Role::Archive => ("inbox", tr!("Mută în Inbox")),
            _ => ("archive", tr!("Arhivează")),
        };
        widgets::set_icon_button(&self.archive, icon, &format!("{title} (E)"));
        let forever = matches!(role, Role::Junk | Role::Trash);
        let title = if forever { tr!("Șterge definitiv") } else { tr!("Șterge") };
        widgets::set_icon_button(&self.trash, "trash-2", &format!("{title} (Delete)"));
        self.draft_band.set_visible(role == Role::Drafts);
        self.groups[0].set_sensitive(self.groups[1].is_sensitive() && role != Role::Drafts);
    }

    pub fn attachments(&self) -> &Rc<Attachments> {
        &self.attachments
    }

    /// Eliberează textul și imaginile mesajului dinainte.
    fn clear(&self) {
        self.stop_waiting();
        self.placed.take();
        self.shown.set(None);
        self.shown_id.set(None);
        self.strip.clear();
        self.web.clear();
        // Altfel textul mesajului de dinainte ar rămâne în memorie.
        self.web.connect_failed(|| {});
        self.web.widget.set_visible(false);
        self.images_band.set_visible(false);
        self.plain_band.set_visible(false);
        self.invite.hide();
        self.unsubscribe.set_visible(false);
        self.body.clear();
        self.quote.clear();
        self.attachments.show(&[], false);
        self.web_band.set_visible(false);
        self.long_band.set_visible(false);
        self.long_web_band.set_visible(false);
    }

    pub fn set_starred(&self, on: bool) {
        let (icon, title) = if on { ("star-filled", tr!("Scoate steaua")) } else { ("star", tr!("Stea")) };
        widgets::set_icon_button(&self.star, icon, &format!("{title} (S)"));
        // Sare doar când tocmai a fost pusă, nu și la deschiderea unui mesaj care o avea.
        if self.starred.replace(Some(on)) == Some(false) && on {
            motion::pop(&self.star);
        }
    }

    pub fn show_empty(&self) {
        // Focusul din mesajul care pleacă ar sări pe alt buton, chiar și pe „Anulează”.
        if let Some(root) = self.widget.root() && root.focus().is_some_and(|f| f.is_ancestor(&self.stack)) {
            root.set_focus(gtk::Widget::NONE);
        }
        self.clear();
        self.set_role(Role::Inbox);
        self.set_starred(false);
        self.enable(false);
        self.stack.set_visible_child_name("empty");
    }

    pub fn show_header(&self, message: &Message, account: Option<&Account>) {
        let h = &message.header;
        let name = &row::sender_name(message);
        let address = text::header_line(&h.from_addr, 320);
        let address = address.as_str();
        self.clear();
        self.starred.set(None);
        self.set_role(message.role);
        self.enable(true);
        self.subject.set_text(&row::subject_or_placeholder(&h.subject));
        self.avatar.set_text(&text::initials(name));
        let color = row::avatar_color(name);
        self.avatar.set_css_classes(&["avatar", &format!("avatar-{color}")]);
        // Un nume care arată ca altă adresă ar trece drept expeditor; atunci se vede doar adresa.
        let lies = false_address(name, address);
        self.sender.set_text(if lies { address } else { name });
        self.sender.set_ellipsize(if lies || name == address { gtk::pango::EllipsizeMode::Start } else { gtk::pango::EllipsizeMode::End });
        self.address.set_text(if address.is_empty() { tr!("fără adresă") } else { address });
        self.address.set_visible(!lies && address != name);
        // Sub lățimile astea nu cedează niciunul, iar antetul încape și în cea mai îngustă coloană.
        let least = if address.is_empty() { i32::MAX } else { ADDRESS_WIDTH };
        for (label, width) in [(&self.sender, SENDER_WIDTH), (&self.address, least)] {
            label.set_tooltip_text((!address.is_empty()).then_some(address));
            label.set_width_request(-1);
            let (_, natural, ..) = label.measure(gtk::Orientation::Horizontal, -1);
            label.set_width_request(natural.min(width));
        }
        let own = account.map_or("", |a| a.settings.email.as_str());
        self.to.set_text(&text::addressed(&recipients(&h.recipients, own)));
        self.clip.set_visible(h.has_attachments);
        self.date.set_text(&date::medium(h.date));

        widgets::remove_children(&self.account);
        if let Some(account) = account {
            self.account.append(&widgets::dot(account.color));
            self.account.append(&widgets::label(&account.settings.name, &["t-meta"]));
        }

        while let Some(child) = self.details.first_child() {
            self.details.remove(&child);
        }
        self.details.set_visible(false);
        set_expanded(&self.details_link, false);
        self.details_link.set_visible(true);
        let received = account.map_or(String::new(), |a| format!("{}, {}", a.settings.name, a.settings.email));
        let sender = if address == name { name.to_owned() } else { format!("{name}, {address}") };
        for (i, (title, value)) in [
            (tr!("De la"), sender),
            (tr!("Către"), all_recipients(&h.recipients)),
            // traducere: când a fost trimis mesajul
            (tr!("Data"), date::long(h.date)),
            (tr!("Primit în"), received),
        ]
        .iter()
        .enumerate()
        {
            let title = widgets::label(title, &["t-snippet", "ink-3"]);
            title.set_valign(gtk::Align::Start);
            title.set_width_request(64);
            let value_label = selectable(&["t-snippet"]);
            value_label.set_text(value);
            value_label.set_hexpand(true);
            self.details.attach(&title, 0, i as i32, 1, 1);
            self.details.attach(&value_label, 1, i as i32, 1, 1);
        }
    }

    /// Antetul se știe și rămâne la locul lui; textul apare sub el când vine.
    pub fn show_loading(&self, message: &Message) {
        self.stop_waiting();
        self.shown.set(None);
        self.quote_button.set_visible(false);
        self.body.set_visible(false); // și gol ar ține un rând
        self.stack.set_visible_child_name("message");
        if self.shown_id.replace(Some(message.id)) != Some(message.id) {
            self.scroller.vadjustment().set_value(0.0);
            self.rise.play(140);
        }
        let timer = glib::timeout_add_local_once(PATIENCE, glib::clone!(#[weak(rename_to = waiting)] self.waiting, #[weak(rename_to = own)] self.wait_timer, move || {
            own.take();
            waiting.set_visible(true);
        }));
        self.wait_timer.replace(Some(timer));
    }

    /// Antetul e pe ecran, dar textul încă nu.
    pub fn is_waiting(&self) -> bool {
        self.waiting.is_visible() || self.wait_timer.borrow().is_some()
    }

    fn stop_waiting(&self) {
        if let Some(timer) = self.wait_timer.take() {
            timer.remove();
        }
        self.waiting.set_visible(false);
    }

    /// Pornește din timp ce desenează mesajele HTML.
    pub fn warm(&self) {
        self.web.warm();
    }

    /// Pregătește pagina unui mesaj care va fi deschis probabil. Nu cere nimic din internet.
    pub fn prepare(&self, message: &Message, html: &str, images: &[(String, String, Vec<u8>)]) {
        self.web.prepare(message.id, &Mail { html, inline: images, images: Images::Ask, title: &message.header.subject });
    }

    /// `images`: imaginile din text, ca în `Store::inline_images`.
    pub fn show_content(&self, message: &Message, content: &Content, images: Vec<(String, String, Vec<u8>)>, allow: Images) {
        let mut print = DefaultHasher::new();
        (message.id, &content.text, &content.html, images.len(), &content.unsubscribe).hash(&mut print);
        let mut files = DefaultHasher::new();
        (content.partial, content.invite.is_some()).hash(&mut files);
        for part in &content.parts {
            (part.index, &part.name, part.size).hash(&mut files);
        }
        let (print, files) = (print.finish(), files.finish());
        self.stop_waiting();
        self.set_role(message.role);
        self.stack.set_visible_child_name("message");
        match self.shown.replace(Some((print, files))) {
            Some(before) if before == (print, files) => return,
            // A sosit restul mesajului: textul e același, deci nu se clintește.
            Some((same, _)) if same == print => return self.show_parts(content),
            _ => {}
        }

        let doc = content.html.as_deref().map(rich::parse).filter(|doc| !doc.blocks.is_empty());
        let mut placed = Vec::new();
        self.images_band.set_visible(false);
        self.plain_band.set_visible(false);
        // Ciornele rămân în vederea simplă, din care se și continuă.
        let drawn = content.html.as_deref().zip(doc.as_ref()).filter(|_| message.role != Role::Drafts);
        self.web.widget.set_visible(drawn.is_some());
        self.body.set_visible(drawn.is_none());
        for above in [self.strip.widget.upcast_ref::<gtk::Widget>(), self.invite.widget.upcast_ref()] {
            above.set_margin_bottom(if drawn.is_some() { 12 } else { 0 });
        }
        if let Some((html, doc)) = drawn {
            self.body.clear();
            self.quote.clear();
            for block in &doc.blocks {
                if let rich::Block::Image { source: rich::Source::Cid(id), .. } = block {
                    placed.push(id.clone());
                }
            }
            // Și cele din fundaluri și stiluri, pe care varianta simplă nu le are.
            placed.extend(self.web.show(&Mail { html, inline: &images, images: allow, title: &message.header.subject }));
            // Dacă desenul nu merge, rămâne varianta simplă a aceluiași mesaj.
            let (doc, images) = (doc.clone(), images.clone());
            let (web, body, quote) = (self.web.widget.clone(), self.body.clone(), self.quote.clone());
            let (button, asking, band) = (self.quote_button.clone(), self.images_band.clone(), self.plain_band.clone());
            self.web.connect_failed(move || {
                let (own, quoted) = rich_view::split_quote(&doc.blocks);
                body.show_blocks(own, 0, &images);
                quote.show_blocks(quoted, 1, &images);
                button.set_visible(!quoted.is_empty());
                web.set_visible(false);
                asking.set_visible(false);
                body.set_visible(true);
                band.set_visible(true);
            });
        } else {
            self.web.clear();
        }
        let quoted = match &doc {
            Some(_) if drawn.is_some() => false,
            Some(doc) => {
                let (own, quote) = rich_view::split_quote(&doc.blocks);
                placed = self.body.show_blocks(own, 0, &images);
                // Cardul citatului ține loc de prima bară.
                placed.extend(self.quote.show_blocks(quote, 1, &images));
                !quote.is_empty()
            }
            None => {
                let shown = text::displayable(&content.text);
                let (body, quote) = text::split_quote(&shown);
                let empty = body.trim().is_empty() && quote.is_none();
                self.body.show_text(if empty { tr!("(mesaj fără text)") } else { body });
                // O invitație spune singură totul.
                self.body.set_visible(!(empty && content.invite.is_some()));
                self.quote.show_text(quote.unwrap_or_default());
                quote.is_some()
            }
        };
        self.quote_button.set_visible(quoted);
        if self.quote.parent().is_some_and(|card| card.is_visible()) {
            self.quote_button.emit_clicked();
        }
        let (shortened, remote) = doc.as_ref().map_or((false, false), |d| (d.shortened, d.remote_images));
        self.long_band.set_visible(shortened && !remote && drawn.is_none());
        self.long_web_band.set_visible(shortened && remote && drawn.is_none());
        self.web_band.set_visible(remote && !shortened && drawn.is_none());
        let banded = shortened || remote || message.role == Role::Drafts;
        self.body.set_margin_top(if banded { 8 } else { 0 });

        self.placed.replace(placed);
        self.show_parts(content);
        // În Spam, linkul ar confirma expeditorului că adresa e citită.
        self.unsubscribe.set_visible(content.unsubscribe.is_some() && message.role != Role::Junk);
        let place = self.scroller.vadjustment();
        let same = self.shown_id.replace(Some(message.id)) == Some(message.id);
        if !same {
            self.rise.play(140);
        }
        let before = if same { place.value() } else { 0.0 };
        place.set_value(0.0);
        if before > 0.0 {
            // Înălțimea textului nou se știe abia după așezarea în pagină.
            let frames = Cell::new(0);
            self.scroller.add_tick_callback(move |_, _| {
                frames.set(frames.get() + 1);
                if place.value() > 0.0 || frames.get() > 6 {
                    return glib::ControlFlow::Break;
                }
                place.set_value(before);
                glib::ControlFlow::Continue
            });
        }
    }

    fn show_parts(&self, content: &Content) {
        // O imagine care se vede deja în text nu mai e și atașament.
        let placed = self.placed.borrow();
        let seen = |p: &Part| p.inline && placed.iter().any(|id| rich_view::same_id(id, &p.cid));
        let covered = invite::covers(content);
        let parts: Vec<&Part> = content.parts.iter().filter(|p| !seen(p) && !covered(p)).collect();
        self.attachments.show(&parts, content.partial);
        self.clip.set_visible(!self.attachments.is_empty());
    }

    /// Setarea s-a schimbat cât mesajul era deschis.
    pub fn allow_images(&self) {
        if self.images_band.is_visible() {
            self.images_band.set_visible(false);
            self.web.allow_images();
        }
    }

    /// Textul nu s-a putut descărca.
    pub fn failed(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("error")
    }

    pub fn show_error(&self, error: &MailError) {
        self.stop_waiting();
        self.shown.set(None);
        self.error.set_text(&error.to_string());
        self.stack.set_visible_child_name("error");
    }
}

/// Spune cititorului de ecran dacă partea deschisă de acest buton se vede.
fn set_expanded(button: &gtk::Button, open: bool) {
    button.update_state(&[gtk::accessible::State::Expanded(Some(open))]);
}

/// Locul textului care încă vine.
fn bones() -> gtk::Box {
    let lines = widgets::column(12);
    lines.set_margin_top(6);
    lines.set_visible(false);
    for width in [280, 310, 250, 0, 300, 170] {
        let bone = widgets::column(0);
        if width > 0 {
            bone.add_css_class("bone");
        }
        bone.set_halign(gtk::Align::Start);
        bone.set_width_request(width);
        lines.append(&bone);
    }
    // O cutie obișnuită nu are voie să aibă nume.
    lines.set_accessible_role(gtk::AccessibleRole::Status);
    lines.update_property(&[gtk::accessible::Property::Label(tr!("Se încarcă mesajul"))]);
    lines
}

/// Cât nu e deschis niciun mesaj: simbolul aplicației, abia vizibil.
fn resting() -> gtk::Box {
    let content = widgets::column(20);
    content.add_css_class("empty");
    content.set_valign(gtk::Align::Center);
    content.set_vexpand(true);
    let mark = Logo::mark(72);
    mark.set_halign(gtk::Align::Center);
    content.append(&mark);
    let text = widgets::paragraph(tr!("Alege un mesaj din listă"), &["t-title"]);
    text.set_xalign(0.5);
    text.set_justify(gtk::Justification::Center);
    content.append(&text);
    content
}

/// Numele pretinde că e altă adresă decât cea de la care a venit mesajul?
pub(super) fn false_address(name: &str, address: &str) -> bool {
    let name = name.trim_matches(['\'', '"', '<', '>', ' ']);
    !address.is_empty() && name.contains('@') && !name.eq_ignore_ascii_case(address)
}

/// Câți mai sunt după cei numiți.
fn and_more(who: &str, more: usize) -> String {
    trn!(more, "{who} și încă {n}", "{who} și încă {n}", "{who} și încă {n}", who = who)
}

/// Toate adresele, pentru „Detalii”, dar nu atât de multe încât să blocheze fereastra.
pub fn all_recipients(list: &str) -> String {
    let list = text::header_line(list, usize::MAX);
    let all: Vec<&str> = list.split(", ").filter(|a| a.len() <= 320).collect();
    let shown = all[..all.len().min(MAX_RECIPIENTS)].join(", ");
    match all.len().saturating_sub(MAX_RECIPIENTS) {
        0 => shown,
        more => and_more(&shown, more),
    }
}

/// „mine”, „mine și încă 2”, „ana@example.com și încă 1”
fn recipients(list: &str, own: &str) -> String {
    let all: Vec<&str> = list.split(", ").filter(|a| !a.is_empty()).collect();
    let first = if all.iter().any(|a| a.eq_ignore_ascii_case(own)) {
        // traducere: destinatarul, când ești chiar tu: „Către: mine”
        tr!("mine")
    } else {
        all.first().copied().unwrap_or(tr!("destinatari ascunși"))
    };
    match all.len().saturating_sub(1) {
        0 => first.to_owned(),
        more => and_more(first, more),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recipients_in_words() {
        let r = |l| super::recipients(l, "eu@example.com");
        assert_eq!(r("Eu@example.com"), "mine");
        assert_eq!(r("ana@example.com, eu@example.com, c@example.com"), "mine și încă 2");
        assert_eq!(r("lista@example.com"), "lista@example.com");
        assert_eq!(r(""), "destinatari ascunși");
    }

    #[test]
    fn the_rest_is_counted_the_same_way_every_time() {
        for (more, end) in [(1, "1"), (2, "2"), (11, "11"), (19, "19"), (20, "20"), (21, "21"), (101, "101"), (111, "111"), (1200, "1.200")] {
            assert_eq!(super::and_more("ana@example.com", more), format!("ana@example.com și încă {end}"));
        }
        // Un nume cu acolade nu e luat drept loc de completat.
        assert_eq!(super::and_more("{n}", 3), "{n} și încă 3");
    }

    #[test]
    fn a_name_cannot_pose_as_the_address() {
        assert!(super::false_address("contact@banca.ro", "contact@banca.ro.evil.example"));
        assert!(super::false_address("ana@firma.ro prin Grup", "grup@lista.example"));
        assert!(!super::false_address("'Ana@firma.ro'", "ana@firma.ro"));
        assert!(!super::false_address("Ana Pop", "ana@firma.ro"));
        assert!(!super::false_address("ana@firma.ro", "")); // apare „fără adresă”
    }

    #[test]
    fn details_stay_bounded() {
        assert_eq!(super::all_recipients("a@x.ro, b@x.ro"), "a@x.ro, b@x.ro");
        assert_eq!(super::all_recipients(&format!("{}@x.ro, b@x.ro", "a".repeat(400))), "b@x.ro");
        let many = vec!["a@x.ro"; 1300].join(", ");
        assert!(super::all_recipients(&many).ends_with("a@x.ro și încă 1.200"));
    }
}
