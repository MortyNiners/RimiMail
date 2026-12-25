//! Fereastra de scriere: mesaj nou, răspuns, redirecționare, ciornă.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use super::attachments::{self, Card};
use super::glass::GlassHost;
use super::{date, signature, widgets};
use crate::compose::{Person, valid_address};
use crate::engine::{MAX_ATTACHMENTS, SendFailure};
use crate::model::{Account, Draft};
use crate::provider::Provider;
use crate::text;

const AUTOSAVE: Duration = Duration::from_secs(2);
/// Peste atâtea etichete fereastra s-ar bloca; restul destinatarilor se numără într-una singură.
const MAX_CHIPS: usize = 100;
/// Patru rânduri de etichete și jumătate din al cincilea, ca să se vadă că mai sunt.
const CHIPS_HEIGHT: i32 = 126;

/// Ce îi trebuie ferestrei de la aplicație.
pub trait Host {
    fn save(&self, draft: &Draft) -> Result<i64, String>;
    fn delete(&self, id: i64);
    /// Mesajul e salvat și gata de plecare. Răspunsul: `on_its_way`, apoi `sent` sau `failed`.
    fn send(&self, composer: &Rc<Composer>);
    /// Oprește trimiterea cât încă așteaptă; urmează `resume`.
    fn take_back(&self, composer: &Rc<Composer>);
    fn senders(&self, text: &str) -> Vec<(String, String)>;
    fn closed(&self, composer: &Rc<Composer>);
    /// Fereastra a refuzat să se închidă, deci nici aplicația nu se mai oprește.
    fn kept_open(&self);
}

pub struct Composer {
    pub window: adw::Window,
    host: Rc<dyn Host>,
    accounts: Vec<Account>,
    draft: RefCell<Draft>,
    /// Ce s-a salvat ultima dată; la fel ca acum înseamnă că nu e nimic de făcut.
    saved: RefCell<Draft>,
    save_timer: RefCell<Option<glib::SourceId>>,
    sending: Cell<bool>,
    /// Atașamentele mesajului redirecționat sunt încă pe drum.
    waiting: Cell<bool>,
    /// Semnătura pusă de aplicație în text, goală dacă nu e niciuna. None: utilizatorul a
    /// schimbat-o, deci e a lui și nu se mai atinge.
    signature: RefCell<Option<String>>,
    /// Verificările peste care utilizatorul a trecut cu „Trimite oricum”.
    skip: Cell<(bool, bool)>,
    send: gtk::Button,
    attach: gtk::Button,
    discard: gtk::Button,
    note_icon: gtk::Image,
    note: gtk::Label,
    fields: gtk::Box,
    from: gtk::Box,
    to: Rc<Recipients>,
    cc: Rc<Recipients>,
    bcc: Rc<Recipients>,
    more: gtk::Button,
    address_error: gtk::Label,
    subject: gtk::Entry,
    bands: gtk::Box,
    body: gtk::TextView,
    files: adw::WrapBox,
}

impl Composer {
    pub fn new(app: &impl IsA<gtk::Application>, host: Rc<dyn Host>, accounts: Vec<Account>, draft: Draft) -> Rc<Self> {
        // Bara de sus
        let send = widgets::button(tr!("Trimite"), Some("send"), "primary");
        send.set_tooltip_text(Some(&format!("{} (Ctrl+Enter)", tr!("Trimite"))));
        let attach = widgets::button(tr!("Atașează"), Some("paperclip"), "ghost");
        let discard = widgets::button(tr!("ciornă" => "Renunță"), Some("trash-2"), "ghost");
        let note_icon = widgets::icon("check", 14);
        note_icon.add_css_class("ink-3");
        note_icon.set_visible(false);
        let note = widgets::label("", &["t-meta", "ink-3", "tnum"]);
        note.set_margin_end(8);
        let bar = widgets::row(8);
        for button in [&send, &attach, &discard] {
            bar.append(button);
        }
        bar.append(&widgets::spacer());
        bar.append(&note_icon);
        bar.append(&note);
        let (controls, close) = (widgets::window_controls(), widgets::close_button());
        close.set_visible(false);
        bar.append(&controls);
        bar.append(&close);
        let bar = widgets::toolbar(&bar, 16, 12);
        bar.add_css_class("compose-bar");
        // Cât îi trebuie barei cu tot cu semnul salvării; mai îngust, rămân iconițele.
        note_icon.set_visible(true);
        let full = bar.measure(gtk::Orientation::Horizontal, -1).0;
        note_icon.set_visible(false);

        // Câmpurile
        let from = widgets::row(6);
        let from_button = gtk::Button::builder().css_classes(["rm", "from"]).hexpand(true).build();
        let from_line = widgets::row(6);
        from.set_hexpand(true);
        from_line.append(&from);
        from_line.append(&widgets::icon("chevron-down", 14));
        from_button.set_child(Some(&from_line));

        let more = widgets::link(tr!("Cc/Bcc"), "t-ui");
        if let Some(label) = more.child().and_downcast::<gtk::Label>() {
            label.set_ellipsize(gtk::pango::EllipsizeMode::None);
        }
        let address_error = widgets::paragraph("", &["t-snippet", "tone-danger"]);
        address_error.set_margin_top(6);
        address_error.set_margin_bottom(6);
        address_error.set_visible(false);
        let subject = gtk::Entry::builder().has_frame(false).hexpand(true).css_classes(["plain", "t-ui"]).build();

        let fields = widgets::column(0);
        fields.set_margin_start(16);
        fields.set_margin_end(16);
        let bands = widgets::column(8);
        bands.set_margin_start(16);
        bands.set_margin_end(16);
        bands.set_margin_top(12);
        bands.set_margin_bottom(12);
        bands.set_visible(false);

        // Conținutul
        let body = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .pixels_inside_wrap(5)
            .pixels_below_lines(5)
            .css_classes(["prose"])
            .top_margin(16)
            .bottom_margin(16)
            .left_margin(16)
            .right_margin(16)
            .accepts_tab(false)
            .build();
        body.update_property(&[gtk::accessible::Property::Label(tr!("Textul mesajului"))]);
        // Se poate scrie deasupra semnăturii; un mesaj doar cu ea e tot gol.
        let signature = accounts.iter().find(|a| a.id == draft.account_id).map(|a| a.signature.clone()).unwrap_or_default();
        let untouched = signature::add("", &signature);
        let ours = signature.trim().is_empty() || signature::has(&draft.body, &signature);
        let hint = widgets::label(tr!("Scrie mesajul"), &["t-body", "ink-3"]);
        hint.set_halign(gtk::Align::Start);
        hint.set_valign(gtk::Align::Start);
        hint.set_margin_start(16);
        hint.set_margin_top(14);
        hint.set_can_target(false);
        body.buffer()
            .bind_property("text", &hint, "visible")
            .transform_to(move |_, text: String| Some(text.is_empty() || text == untouched))
            .sync_create()
            .build();
        let page = gtk::Overlay::builder()
            .child(&gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&body).build())
            .vexpand(true)
            .css_classes(["compose-body"])
            .build();
        page.add_overlay(&hint);

        let files = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(12)
            .margin_start(16)
            .margin_end(16)
            .margin_top(8)
            .margin_bottom(16)
            .vexpand(false)
            .visible(false)
            .build();

        // Zona de plasare a fișierelor
        let drop = widgets::column(8);
        drop.add_css_class("drop-zone");
        drop.set_margin_start(12);
        drop.set_margin_end(12);
        drop.set_margin_top(8);
        drop.set_margin_bottom(12);
        drop.set_visible(false);
        drop.set_can_target(false);
        let middle = widgets::column(8);
        middle.set_valign(gtk::Align::Center);
        middle.set_vexpand(true);
        middle.append(&widgets::icon("paperclip", 28));
        for (text, class) in [(tr!("Lasă fișierul aici"), "t-title"), (tr!("Îl atașăm la mesaj"), "t-snippet")] {
            let label = widgets::label(text, &[class]);
            label.set_xalign(0.5);
            middle.append(&label);
        }
        drop.append(&middle);

        let below = widgets::column(0);
        below.append(&bands);
        below.append(&page);
        below.append(&files);
        let below_overlay = gtk::Overlay::builder().child(&below).vexpand(true).build();
        below_overlay.add_overlay(&drop);
        let content = widgets::column(0);
        content.add_css_class("compose");
        content.append(&bar);
        content.append(&fields);
        content.append(&below_overlay);
        let window = adw::Window::builder()
            .application(app)
            .default_width(680)
            .default_height(600)
            .width_request(360)
            .height_request(294)
            .content(&GlassHost::new(&content))
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, f64::from(full - 1), adw::LengthUnit::Px));
        for (button, text) in [(&attach, tr!("Atașează")), (&discard, tr!("ciornă" => "Renunță"))] {
            button.update_property(&[gtk::accessible::Property::Label(text)]);
            narrow.add_setter(button, "tooltip-text", Some(&text.to_value()));
            if let Some(title) = button.child().and_then(|line| line.last_child()) {
                narrow.add_setter(&title, "visible", Some(&false.to_value()));
            }
        }
        narrow.add_setter(&note, "visible", Some(&false.to_value()));
        narrow.add_setter(&controls, "visible", Some(&false.to_value()));
        narrow.add_setter(&close, "visible", Some(&true.to_value()));
        window.add_breakpoint(narrow);

        let this = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let recipients = |name: &'static str| {
                let changed = glib::clone!(#[strong] weak, move || {
                    if let Some(this) = weak.upgrade() {
                        this.changed();
                    }
                });
                let suggest = glib::clone!(#[strong] weak, move |text: &str| {
                    weak.upgrade().map(|this| this.host.senders(text)).unwrap_or_default()
                });
                Recipients::new(name, changed, suggest)
            };
            Self {
                window,
                host,
                accounts,
                saved: RefCell::new(draft.clone()),
                draft: RefCell::new(draft),
                save_timer: RefCell::default(),
                sending: Cell::default(),
                waiting: Cell::default(),
                signature: RefCell::new(ours.then_some(signature)),
                skip: Cell::default(),
                send,
                attach,
                discard,
                note_icon,
                note,
                fields,
                from,
                to: recipients(tr!("Către")),
                cc: recipients(tr!("Cc")),
                bcc: recipients(tr!("Bcc")),
                more,
                address_error,
                subject,
                bands,
                body,
                files,
            }
        });
        this.fields.append(&field_row(tr!("De la"), &from_button));
        let to_row = &this.to.widget;
        to_row.append(&this.more);
        this.fields.append(to_row);
        this.fields.append(&this.address_error);
        this.fields.append(&this.cc.widget);
        this.fields.append(&this.bcc.widget);
        this.fields.append(&field_row(tr!("Subiect"), &this.subject));
        this.fill();
        this.connect(&from_button, &below_overlay, &drop);
        this
    }

    /// Pune ciorna în câmpuri.
    fn fill(self: &Rc<Self>) {
        let draft = self.draft.borrow().clone();
        self.show_from();
        self.to.set(draft.to);
        let extra = !draft.cc.is_empty() || !draft.bcc.is_empty();
        self.cc.set(draft.cc);
        self.bcc.set(draft.bcc);
        self.show_copies(extra);
        self.subject.set_text(&draft.subject);
        self.body.buffer().set_text(&draft.body);
        self.body.buffer().place_cursor(&self.body.buffer().start_iter());
        self.show_files();
        self.show_title();
        if draft.unsure {
            self.show_unsure(text::unconfirmed());
        }
        self.update_send();
    }

    fn connect(self: &Rc<Self>, from: &gtk::Button, area: &gtk::Overlay, drop: &gtk::Box) {
        type Run = fn(&Rc<Composer>);
        let clicks: [(&gtk::Button, Run); 5] = [
            (&self.send, |c| c.submit()),
            (&self.attach, |c| c.pick_files()),
            (&self.discard, |c| c.confirm_discard()),
            (&self.more, |c| {
                c.show_copies(true);
                c.cc.focus();
            }),
            (from, |c| c.choose_account()),
        ];
        for (button, run) in clicks {
            button.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| run(&this)));
        }
        self.subject.connect_changed(glib::clone!(#[weak(rename_to = this)] self, move |_| this.changed()));
        self.subject.connect_activate(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.body.grab_focus();
        }));
        self.body.buffer().connect_changed(glib::clone!(#[weak(rename_to = this)] self, move |_| this.changed()));

        // Ctrl+Enter, înainte să ajungă la câmpul de text.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, modifiers| {
                let control = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
                match key {
                    gdk::Key::Return | gdk::Key::KP_Enter if control => this.submit(),
                    gdk::Key::w | gdk::Key::W if control => this.window.close(),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        ));
        self.window.add_controller(keys);

        let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        target.set_propagation_phase(gtk::PropagationPhase::Capture);
        target.connect_enter(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            drop,
            #[upgrade_or]
            gdk::DragAction::empty(),
            move |_, _, _| {
                if this.sending.get() {
                    return gdk::DragAction::empty();
                }
                drop.set_visible(true);
                gdk::DragAction::COPY
            }
        ));
        target.connect_leave(glib::clone!(#[weak] drop, move |_| drop.set_visible(false)));
        target.connect_drop(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            drop,
            #[upgrade_or]
            false,
            move |_, value, _, _| {
                drop.set_visible(false);
                if this.sending.get() {
                    return false;
                }
                let Ok(list) = value.get::<gdk::FileList>() else { return false };
                this.add_files(list.files());
                true
            }
        ));
        area.add_controller(target);

        self.window.connect_close_request(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                if this.sending.get() {
                    // Fereastra rămâne până se știe dacă a plecat.
                    return glib::Propagation::Stop;
                }
                this.commit_addresses();
                // Salvată acum, ciorna ar rămâne fără atașamente și nimeni nu ar observa.
                if this.waiting.get() && (this.id().is_some() || this.collect() != *this.saved.borrow()) {
                    this.show_still_waiting();
                    this.host.kept_open();
                    this.window.present();
                    return glib::Propagation::Stop;
                }
                if !this.save() {
                    this.show_unsaved();
                    this.host.kept_open();
                    this.window.present();
                    return glib::Propagation::Stop;
                }
                this.finish();
                glib::Propagation::Proceed
            }
        ));
    }

    fn finish(self: &Rc<Self>) {
        if let Some(timer) = self.save_timer.take() {
            timer.remove();
        }
        self.host.closed(self);
    }

    pub fn present(&self) {
        self.window.present();
        let draft = self.draft.borrow();
        if draft.to.is_empty() {
            self.to.focus();
        } else {
            self.body.grab_focus();
        }
    }

    pub fn id(&self) -> Option<i64> {
        self.draft.borrow().id
    }

    pub fn account(&self) -> i64 {
        self.draft.borrow().account_id
    }

    pub fn is_sending(&self) -> bool {
        self.sending.get()
    }

    /// Atașamentele redirecționate încă nu au ajuns aici?
    pub fn is_waiting(&self) -> bool {
        self.waiting.get()
    }

    pub fn files(&self) -> Vec<PathBuf> {
        self.draft.borrow().files.clone()
    }

    fn max_files(&self) -> u64 {
        let account = self.accounts.iter().find(|a| a.id == self.account());
        account.map_or(MAX_ATTACHMENTS, |a| max_files(a.settings.provider))
    }

    // --- starea câmpurilor ---

    fn collect(&self) -> Draft {
        let buffer = self.body.buffer();
        let body = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        Draft {
            to: self.to.people(),
            cc: self.cc.people(),
            bcc: self.bcc.people(),
            subject: self.subject.text().into(),
            body: body.into(),
            ..self.draft.borrow().clone()
        }
    }

    fn changed(self: &Rc<Self>) {
        self.draft.replace(self.collect());
        self.show_title();
        self.update_send();
        if let Some(timer) = self.save_timer.take() {
            timer.remove();
        }
        let timer = glib::timeout_add_local_once(
            AUTOSAVE,
            glib::clone!(#[weak(rename_to = this)] self, move || {
                this.save_timer.take();
                this.save();
            }),
        );
        self.save_timer.replace(Some(timer));
    }

    /// Întoarce false dacă nu s-a putut salva.
    fn save(&self) -> bool {
        if self.sending.get() {
            return true;
        }
        let mut draft = self.collect();
        if draft == *self.saved.borrow() {
            return true;
        }
        // O fereastră abia deschisă și închisă nu lasă o ciornă goală.
        if draft.id.is_none() && self.is_empty(&draft) {
            return true;
        }
        match self.host.save(&draft) {
            Ok(id) => {
                draft.id = Some(id);
                self.draft.replace(draft.clone());
                self.saved.replace(draft);
                if let Some(now) = date::now() {
                    self.show_note("check", &trf!("Salvat la {time}", time = date::time(&now)));
                }
                true
            }
            Err(e) => {
                self.show_note("triangle-alert", tr!("Ciorna nu s-a putut salva"));
                eprintln!("salvarea ciornei: {e}");
                false
            }
        }
    }

    fn show_note(&self, icon: &str, text: &str) {
        self.note_icon.set_icon_name(Some(&format!("rm-{icon}-symbolic")));
        self.note_icon.set_visible(!text.is_empty());
        self.note.set_text(text);
        for widget in [self.note_icon.upcast_ref::<gtk::Widget>(), self.note.upcast_ref()] {
            widget.set_tooltip_text(Some(text).filter(|text| !text.is_empty()));
        }
    }

    fn show_title(&self) {
        let subject = self.subject.text();
        let title = if subject.trim().is_empty() { tr!("Mesaj nou") } else { subject.trim() };
        self.window.set_title(Some(title));
    }

    fn update_send(&self) {
        let fields = [&self.to, &self.cc, &self.bcc];
        let bad = fields.iter().find_map(|f| f.first_bad());
        self.address_error.set_visible(bad.is_some());
        if let Some(bad) = &bad {
            self.address_error
                .set_text(&trf!("Adresa „{bad}” nu e completă. Corecteaz-o ca să poți trimite.", bad = bad));
        }
        let any = fields.iter().any(|f| f.has_content());
        self.send.set_sensitive(any && bad.is_none() && !self.sending.get() && !self.waiting.get());
    }

    fn show_from(&self) {
        widgets::remove_children(&self.from);
        let id = self.draft.borrow().account_id;
        if let Some(a) = self.accounts.iter().find(|a| a.id == id) {
            self.from.append(&widgets::dot(a.color));
            self.from.append(&widgets::label(&format!("{}, {}", a.settings.name, a.settings.email), &["t-ui"]));
        }
    }

    fn show_copies(&self, visible: bool) {
        self.cc.widget.set_visible(visible);
        self.bcc.widget.set_visible(visible);
        self.more.set_visible(!visible);
    }

    fn choose_account(self: &Rc<Self>) {
        let menu = widgets::menu();
        let popover = widgets::popover(&self.from, &menu);
        for account in &self.accounts {
            let line = widgets::row(8);
            line.append(&widgets::dot(account.color));
            line.append(&widgets::label(&account.settings.email, &["t-ui"]));
            let item = widgets::menu_item(&line);
            let id = account.id;
            item.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                #[weak]
                popover,
                move |_| {
                    popover.popdown();
                    this.draft.borrow_mut().account_id = id;
                    this.change_signature();
                    this.show_from();
                    this.changed();
                    let limit = this.max_files();
                    if this.files().iter().map(|f| file_size(f)).sum::<u64>() > limit {
                        this.warn(tr!("Atașamente prea mari pentru acest cont"), &too_large(limit));
                    }
                }
            ));
            menu.append(&item);
        }
        widgets::popup_once(&popover);
    }

    /// Alt cont, altă semnătură, în același loc. Restul textului și cursorul rămân.
    fn change_signature(&self) {
        let new = self.accounts.iter().find(|a| a.id == self.account()).map(|a| a.signature.clone()).unwrap_or_default();
        let Some(old) = self.signature.borrow().clone() else { return };
        let buffer = self.body.buffer();
        let body: String = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).into();
        if !old.trim().is_empty() && !signature::has(&body, &old) {
            self.signature.replace(None);
            return;
        }
        if let Some((start, end, text)) = signature::change(&body, &old, &new) {
            let place = |at: usize| buffer.iter_at_offset(body[..at].chars().count() as i32);
            let (mut start, mut end) = (place(start), place(end));
            // Cu cursorul chiar acolo, textul nou l-ar împinge după semnătură.
            let cursor = (buffer.cursor_position() == start.offset()).then(|| start.offset());
            buffer.begin_user_action();
            buffer.delete(&mut start, &mut end);
            buffer.insert(&mut start, &text);
            buffer.end_user_action();
            if let Some(cursor) = cursor {
                buffer.place_cursor(&buffer.iter_at_offset(cursor));
            }
        }
        self.signature.replace(Some(new));
    }

    fn unsigned(&self, body: &str) -> String {
        signature::without(body, self.signature.borrow().as_deref().unwrap_or_default())
    }

    fn is_empty(&self, d: &Draft) -> bool {
        d.to.is_empty() && d.cc.is_empty() && d.bcc.is_empty() && d.files.is_empty()
            && d.subject.trim().is_empty() && self.unsigned(&d.body).trim().is_empty()
    }

    // --- atașamente ---

    fn pick_files(self: &Rc<Self>) {
        let dialog = gtk::FileDialog::builder().title(tr!("Atașează fișiere")).modal(true).build();
        dialog.open_multiple(
            Some(&self.window),
            gio::Cancellable::NONE,
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |result| {
                    if let Ok(files) = result {
                        this.add_files(files.iter::<gio::File>().flatten().collect());
                    }
                }
            ),
        );
    }

    fn add_files(self: &Rc<Self>, files: Vec<gio::File>) {
        // Ce pleacă s-a hotărât deja; un fișier adăugat acum doar ar părea trimis.
        if self.sending.get() {
            return;
        }
        let mut refused: Option<String> = None;
        let limit = self.max_files();
        {
            let mut draft = self.draft.borrow_mut();
            for file in files {
                let Some(path) = file.path() else {
                    refused = Some(tr!("Fișierul nu e pe acest calculator. Copiază-l întâi aici.").into());
                    continue;
                };
                let total: u64 = draft.files.iter().map(|f| file_size(f)).sum();
                if !path.is_file() {
                    refused = Some(tr!("Se pot atașa doar fișiere, nu dosare.").into());
                } else if total + file_size(&path) > limit {
                    refused = Some(too_large(limit));
                } else if !draft.files.contains(&path) {
                    draft.files.push(path);
                }
            }
        }
        self.clear_bands();
        if let Some(text) = refused {
            self.show_band(&widgets::band("circle-alert", "warning", tr!("Fișierul nu s-a atașat"), &text, &[]));
        } else if self.waiting.get() {
            self.show_waiting();
        }
        self.show_files();
        self.changed();
    }

    /// Mesajul redirecționat are atașamente care abia se descarcă; până vin, nu se trimite.
    pub fn expect_files(self: &Rc<Self>) {
        self.waiting.set(true);
        self.show_waiting();
        self.update_send();
    }

    /// Răspunsul la `expect_files`. O fereastră închisă între timp îl ignoră.
    pub fn fetched(self: &Rc<Self>, files: Result<Vec<PathBuf>, String>) {
        if !self.waiting.get() {
            return;
        }
        glib::spawn_future_local(glib::clone!(#[weak(rename_to = this)] self, async move {
            // Pe alt disc decât cache-ul mutarea devine o copiere, deci nu aici.
            let kept = match files {
                Ok(files) => {
                    let kept = gio::spawn_blocking(|| attachments::keep(&attachments::kept_folder(), files)).await;
                    kept.map_err(|_| tr!("Fișierele nu s-au putut păstra.").to_owned()).and_then(|k| k.map_err(|e| e.to_string()))
                }
                Err(e) => Err(e),
            };
            if !this.waiting.replace(false) {
                // Utilizatorul a renunțat la ele cât timp se mutau.
                return kept.iter().for_each(|files| attachments::forget(&attachments::kept_folder(), files));
            }
            match kept {
                Ok(files) => {
                    let all = files.len();
                    this.add_files(files.iter().map(gio::File::for_path).collect());
                    let added = |p: &&PathBuf| this.draft.borrow().files.contains(p);
                    if files.iter().filter(added).count() < all {
                        let left: Vec<_> = files.into_iter().filter(|p| !this.draft.borrow().files.contains(p)).collect();
                        attachments::forget(&attachments::kept_folder(), &left);
                    }
                }
                Err(e) => this.warn(tr!("Atașamentele originale lipsesc"), &trf!("{reason}. Mesajul poate pleca și fără ele.", reason = e.trim_end_matches(['.', '。']))),
            }
            this.update_send();
        }));
    }

    fn show_waiting(&self) {
        let band = widgets::row(12);
        band.set_css_classes(&["band"]);
        let wait = adw::Spinner::new();
        wait.set_size_request(16, 16);
        band.append(&wait);
        band.append(&widgets::paragraph(tr!("Se aduc atașamentele…"), &["t-ui"]));
        self.show_band(&band);
    }

    fn show_still_waiting(self: &Rc<Self>) {
        let close = self.band_button(tr!("Închide fără ele"), "", |c| {
            c.waiting.set(false);
            c.window.close();
        });
        let stay = self.band_button(tr!("Mai aștept"), "ghost", |c| {
            if c.waiting.get() {
                c.show_waiting();
            }
        });
        self.show_band(&widgets::band(
            "paperclip",
            "warning",
            tr!("Atașamentele încă se aduc"),
            tr!("Dacă închizi acum, ciorna rămâne fără ele."),
            &[&close, &stay],
        ));
    }

    fn show_files(self: &Rc<Self>) {
        while let Some(child) = self.files.first_child() {
            self.files.remove(&child);
        }
        let paths = self.draft.borrow().files.clone();
        self.files.set_visible(!paths.is_empty());
        for path in paths {
            let card = self.file_card(&path);
            self.files.append(&card);
        }
    }

    fn file_card(self: &Rc<Self>, path: &PathBuf) -> gtk::Box {
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let remove = gtk::Button::builder()
            .child(&widgets::icon("x", 12))
            .css_classes(["rm", "thumb-x"])
            .tooltip_text(trf!("Scoate {name}", name = name))
            .build();
        let gone = path.clone();
        remove.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.draft.borrow_mut().files.retain(|p| *p != gone);
                attachments::forget(&attachments::kept_folder(), std::slice::from_ref(&gone));
                this.show_files();
                this.changed();
            }
        ));
        let size = std::fs::metadata(path).map(|m| text::size(m.len()));
        let missing = size.is_err();
        let card = Card::new(&name, &size.unwrap_or_else(|_| tr!("Lipsește").into()), missing, &remove);
        let path = path.clone();
        card.open.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self.window,
            move |_| {
                // Fișierele primite trec prin aceeași verificare ca în mesajul din care vin.
                if path.starts_with(attachments::kept_folder()) {
                    attachments::open(&window, path.clone());
                } else {
                    widgets::open_file(&window, &gio::File::for_path(&path));
                }
            }
        ));
        card.widget
    }

    // --- benzi ---

    fn clear_bands(&self) {
        widgets::remove_children(&self.bands);
        self.bands.set_visible(false);
    }

    fn show_band(&self, band: &gtk::Box) {
        self.clear_bands();
        self.bands.append(band);
        self.bands.set_visible(true);
    }

    fn band_button(self: &Rc<Self>, text: &str, variant: &str, run: fn(&Rc<Self>)) -> gtk::Button {
        let button = widgets::button(text, None, variant);
        button.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.clear_bands();
            run(&this);
        }));
        button
    }

    /// O atenționare deasupra textului.
    pub fn warn(&self, title: &str, text: &str) {
        self.show_band(&widgets::band("paperclip", "warning", title, text, &[]));
    }

    /// Fereastra nu se închide singură cu un text nesalvat; ieșirea rămâne la alegerea utilizatorului.
    fn show_unsaved(self: &Rc<Self>) {
        let again = self.band_button(tr!("Încearcă din nou"), "", |c| {
            if !c.save() {
                c.show_unsaved();
            }
        });
        let close = self.band_button(tr!("Închide fără salvare"), "ghost", |c| {
            c.finish();
            c.window.destroy();
        });
        self.show_band(&widgets::band(
            "triangle-alert",
            "danger",
            tr!("Ciorna nu s-a putut salva"),
            tr!("Textul e doar în această fereastră. Copiază-l înainte să închizi."),
            &[&again, &close],
        ));
    }

    fn show_unsure(self: &Rc<Self>, reason: &str) {
        let sent = self.band_button(tr!("A fost trimis"), "", |c| c.discard_now());
        let again = self.band_button(tr!("Trimite din nou"), "ghost", |c| c.submit());
        self.show_band(&widgets::band(
            "circle-alert",
            "warning",
            tr!("Nu știm dacă mesajul a plecat"),
            &format!("{reason} {}", tr!("Verifică în Trimise înainte să-l trimiți din nou.")),
            &[&sent, &again],
        ));
    }

    // --- trimitere ---

    fn commit_addresses(&self) {
        for field in [&self.to, &self.cc, &self.bcc] {
            field.commit();
        }
    }

    fn submit(self: &Rc<Self>) {
        if self.sending.get() {
            return;
        }
        self.commit_addresses();
        self.draft.replace(self.collect());
        self.update_send();
        if !self.send.is_sensitive() {
            return;
        }
        let draft = self.draft.borrow().clone();
        let (skip_subject, skip_files) = self.skip.get();
        if draft.subject.trim().is_empty() && !skip_subject {
            let add = self.band_button(tr!("Adaugă subiect"), "", |c| {
                c.subject.grab_focus();
            });
            let anyway = self.band_button(tr!("Trimite oricum"), "ghost", |c| {
                c.skip.set((true, c.skip.get().1));
                c.submit();
            });
            let band = widgets::band("circle-alert", "warning", tr!("Mesajul nu are subiect"), tr!("Îl poți trimite și așa."), &[&add, &anyway]);
            return self.show_band(&band);
        }
        if draft.files.is_empty() && !skip_files && text::mentions_attachment(text::split_quote(&self.unsigned(&draft.body)).0) {
            let attach = self.band_button(tr!("Atașează"), "", |c| c.pick_files());
            let anyway = self.band_button(tr!("Trimite oricum"), "ghost", |c| {
                c.skip.set((c.skip.get().0, true));
                c.submit();
            });
            let band = widgets::band(
                "paperclip",
                "warning",
                tr!("Lipsește atașamentul?"),
                tr!("Scrii despre un atașament, dar nu e niciun fișier."),
                &[&attach, &anyway],
            );
            return self.show_band(&band);
        }
        if let Some(timer) = self.save_timer.take() {
            timer.remove();
        }
        // Un mesaj neatins (dintr-un link) nu are încă rând în baza de date.
        if self.id().is_none() {
            self.saved.replace(Draft::default());
        }
        // Se trimite ce e salvat, deci întâi salvăm.
        if !self.save() || self.id().is_none() {
            return self.show_unsaved();
        }
        self.clear_bands();
        self.set_sending(true);
        self.host.send(self);
    }

    /// Trimiterea încă se poate opri, iar fereastra principală nu se vede ca să o spună ea.
    pub fn count_down(self: &Rc<Self>, text: &str) {
        // Banda rămâne aceeași cât se numără, ca butonul să nu fugă de sub mouse.
        if !self.bands.is_visible() {
            let stop = self.band_button(tr!("Anulează"), "", |c| c.host.take_back(c));
            self.show_band(&widgets::band("send", "", tr!("Mesajul pleacă în câteva secunde"), "", &[&stop]));
        }
        self.show_note("clock", text);
    }

    /// Trimiterea s-a oprit la timp: totul e ca înainte de „Trimite”.
    pub fn resume(self: &Rc<Self>) {
        self.set_sending(false);
        self.clear_bands();
        self.show_note("check", tr!("Ciorna e salvată"));
        if self.draft.borrow().unsure {
            self.show_unsure(text::unconfirmed());
        }
        self.window.present();
    }

    /// Motorul a primit mesajul.
    pub fn on_its_way(&self) {
        self.clear_bands();
        self.show_note("refresh-cw", tr!("Se trimite…"));
    }

    fn set_sending(&self, sending: bool) {
        self.sending.set(sending);
        self.fields.set_sensitive(!sending);
        self.body.set_editable(!sending);
        self.files.set_sensitive(!sending);
        self.attach.set_sensitive(!sending);
        self.discard.set_sensitive(!sending);
        self.update_send();
    }

    pub fn sent(self: &Rc<Self>) {
        self.sending.set(false);
        self.forget_files();
        self.finish();
        self.window.destroy();
    }

    pub fn failed(self: &Rc<Self>, failure: &SendFailure) {
        self.set_sending(false);
        self.show_note("check", tr!("Ciorna e salvată"));
        // O eroare dinaintea trimiterii (parolă, fișier) nu spune nimic despre prima încercare.
        let unsure = failure.unsure || self.draft.borrow().unsure;
        self.draft.borrow_mut().unsure = unsure;
        self.saved.borrow_mut().unsure = unsure;
        if unsure {
            return self.show_unsure(&failure.text);
        }
        let again = self.band_button(tr!("Încearcă din nou"), "", |c| c.submit());
        self.show_band(&widgets::band("triangle-alert", "danger", tr!("Mesajul nu a plecat"), &failure.text, &[&again]));
    }

    // --- renunțare ---

    fn confirm_discard(self: &Rc<Self>) {
        let draft = self.collect();
        if draft.id.is_none() && self.is_empty(&draft) {
            return self.discard_now();
        }
        let alert = adw::AlertDialog::new(Some(tr!("Renunți la mesaj?")), Some(tr!("Ciorna se șterge.")));
        alert.add_responses(&[("keep", tr!("Păstrează ciorna")), ("discard", tr!("ciornă" => "Renunță"))]);
        alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        alert.set_close_response("cancel");
        alert.connect_response(
            None,
            glib::clone!(#[weak(rename_to = this)] self, move |_, answer| match answer {
                "discard" => this.discard_now(),
                "keep" => this.window.close(),
                _ => {}
            }),
        );
        alert.present(Some(&self.window));
    }

    /// Copiile păstrate pentru această ciornă nu mai au rost după ea.
    fn forget_files(&self) {
        self.waiting.set(false);
        attachments::forget(&attachments::kept_folder(), &self.draft.borrow().files);
    }

    fn discard_now(self: &Rc<Self>) {
        self.forget_files();
        if let Some(id) = self.id() {
            self.host.delete(id);
        }
        self.finish();
        self.window.destroy();
    }
}

/// iCloud refuză mesajele peste 28 MB, iar codarea mărește atașamentele cu peste o treime.
fn max_files(provider: Provider) -> u64 {
    if provider == Provider::ICloud { 20_000_000 } else { MAX_ATTACHMENTS }
}

fn too_large(limit: u64) -> String {
    let mega = if limit == MAX_ATTACHMENTS { 25 } else { limit / 1_000_000 };
    trf!("Atașamentele pot avea cel mult {mega} MB împreună.", mega = mega)
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Ceva la care chiar se poate trimite: „ana@mail” e aproape sigur neterminat.
fn is_complete(email: &str) -> bool {
    valid_address(email).and_then(|e| e.rsplit_once('@')).is_some_and(|(_, host)| host.contains('.'))
}

fn field_row(title: &str, field: &impl IsA<gtk::Widget>) -> gtk::Box {
    let label = widgets::label(title, &["t-ui", "ink-3"]);
    label.set_mnemonic_widget(Some(field));
    let row = widgets::row(8);
    row.add_css_class("compose-row");
    row.append(&label);
    row.append(field);
    field.set_valign(gtk::Align::Center);
    row
}

/// Numele și adresele care se potrivesc cu textul scris.
type Suggest = dyn Fn(&str) -> Vec<(String, String)>;

/// Un câmp cu destinatari ca etichete.
pub struct Recipients {
    pub widget: gtk::Box,
    chips: adw::WrapBox,
    entry: gtk::Entry,
    people: RefCell<Vec<Person>>,
    popover: gtk::Popover,
    results: gtk::Box,
    /// Sugestia aleasă cu săgețile.
    chosen: Cell<Option<usize>>,
    changed: Box<dyn Fn()>,
    suggest: Box<Suggest>,
}

impl Recipients {
    fn new(
        title: &str,
        changed: impl Fn() + 'static,
        suggest: impl Fn(&str) -> Vec<(String, String)> + 'static,
    ) -> Rc<Self> {
        let entry = gtk::Entry::builder()
            .has_frame(false)
            .css_classes(["plain", "t-ui"])
            .width_chars(18)
            .input_purpose(gtk::InputPurpose::Email)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(title)]);
        let chips = adw::WrapBox::builder().child_spacing(4).line_spacing(4).hexpand(true).build();
        chips.append(&entry);
        // Altfel un răspuns către o sută de oameni ar lăsa textul fără loc.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(CHIPS_HEIGHT)
            .hexpand(true)
            .css_classes(["chips"])
            .child(&chips)
            .build();
        let widget = field_row(title, &scroller);
        let results = widgets::menu();
        let popover = widgets::popover(&entry, &results);
        // Focusul rămâne în câmp cât timp se scrie.
        popover.set_autohide(false);
        popover.set_can_focus(false);
        let this = Rc::new(Self {
            widget,
            chips,
            entry,
            people: RefCell::default(),
            popover,
            results,
            chosen: Cell::default(),
            changed: Box::new(changed),
            suggest: Box::new(suggest),
        });
        this.connect();
        this
    }

    fn connect(self: &Rc<Self>) {
        self.entry.connect_changed(glib::clone!(#[weak(rename_to = this)] self, move |entry| {
            let text = entry.text();
            // Virgula, punctul și virgula sau o listă lipită termină adresele.
            if text.contains([',', ';', '\n']) {
                this.commit();
            } else {
                this.show_suggestions(&text);
                (this.changed)();
            }
        }));
        self.entry.connect_activate(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            if !this.take_suggestion() {
                this.commit();
            }
        }));
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.popover.popdown();
            this.commit();
        }));
        self.entry.add_controller(focus);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                let empty = this.entry.text().is_empty();
                match key {
                    gdk::Key::BackSpace if empty && !this.people.borrow().is_empty() => {
                        this.people.borrow_mut().pop();
                        this.rebuild();
                        glib::Propagation::Stop
                    }
                    gdk::Key::Down | gdk::Key::Up if this.popover.is_visible() => {
                        this.move_choice(key == gdk::Key::Down);
                        glib::Propagation::Stop
                    }
                    gdk::Key::Tab if this.take_suggestion() => glib::Propagation::Stop,
                    gdk::Key::Escape if this.popover.is_visible() => {
                        this.popover.popdown();
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        self.entry.add_controller(keys);
    }

    fn focus(&self) {
        self.entry.grab_focus();
    }

    fn suggestions(&self) -> Vec<gtk::Button> {
        let first = self.results.first_child();
        std::iter::successors(first, |w| w.next_sibling()).filter_map(|w| w.downcast().ok()).collect()
    }

    /// Focusul rămâne în câmp, altfel textul neterminat ar deveni adresă; se mută doar evidențierea.
    fn move_choice(&self, down: bool) {
        let items = self.suggestions();
        let next = match self.chosen.get() {
            None if down => 0,
            None => items.len().saturating_sub(1),
            Some(at) if down => (at + 1) % items.len().max(1),
            Some(at) => at.checked_sub(1).unwrap_or(items.len().saturating_sub(1)),
        };
        for (at, item) in items.iter().enumerate() {
            if at == next { item.add_css_class("on") } else { item.remove_css_class("on") }
        }
        // Focusul rămâne în câmp, deci persoana aleasă trebuie spusă.
        if let Some(line) = items.get(next).and_then(|item| item.child()) {
            let labels = std::iter::successors(line.first_child(), |w| w.next_sibling()).filter_map(|w| w.downcast::<gtk::Label>().ok());
            widgets::say(&self.entry, &labels.map(|label| label.text()).collect::<Vec<_>>().join(", "));
        }
        self.chosen.set(Some(next));
    }

    /// Enter și Tab: persoana evidențiată sau, dacă textul nu e o adresă întreagă, prima.
    fn take_suggestion(&self) -> bool {
        let at = self.chosen.get().or((!is_complete(self.entry.text().trim())).then_some(0));
        let item = at.filter(|_| self.popover.is_visible()).and_then(|at| self.suggestions().into_iter().nth(at));
        item.inspect(gtk::Button::emit_clicked).is_some()
    }

    fn set(self: &Rc<Self>, people: Vec<Person>) {
        self.people.replace(people);
        self.rebuild();
    }

    /// Include și adresa încă nescrisă până la capăt, ca să nu se piardă la salvare.
    fn people(&self) -> Vec<Person> {
        let mut people = self.people.borrow().clone();
        people.extend(text::parse_people(&self.entry.text()));
        people
    }

    fn has_content(&self) -> bool {
        !self.people.borrow().is_empty() || is_complete(&self.entry.text())
    }

    fn first_bad(&self) -> Option<String> {
        let people = self.people.borrow();
        people.iter().find(|p| !is_complete(&p.email)).map(|p| p.email.clone())
    }

    fn commit(self: &Rc<Self>) {
        let added = text::parse_people(&self.entry.text());
        if added.is_empty() && self.entry.text().is_empty() {
            return;
        }
        added.into_iter().for_each(|person| self.add(person));
        self.popover.popdown();
        self.entry.set_text("");
        self.rebuild();
    }

    /// O adresă apare o singură dată.
    fn add(&self, person: Person) {
        let mut people = self.people.borrow_mut();
        if !people.iter().any(|p| p.email.eq_ignore_ascii_case(&person.email)) {
            people.push(person);
        }
    }

    fn rebuild(self: &Rc<Self>) {
        let mut child = self.chips.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget != *self.entry.upcast_ref::<gtk::Widget>() {
                self.chips.remove(&widget);
            }
        }
        let people = self.people.borrow().clone();
        self.entry.set_placeholder_text(people.is_empty().then_some(tr!("Nume sau adresă")));
        let append = |chip: &gtk::Box| self.chips.insert_child_after(chip, self.entry.prev_sibling().as_ref());
        // Cele de corectat se văd oriunde ar fi, altfel nu s-ar mai putea trimite.
        let shown = |(i, person): &(usize, &Person)| *i < MAX_CHIPS || !is_complete(&person.email);
        let mut hidden = people.len();
        for (i, person) in people.iter().enumerate().filter(shown).take(2 * MAX_CHIPS) {
            append(&self.chip(person, i));
            hidden -= 1;
        }
        if hidden > 0 {
            let rest = widgets::row(4);
            rest.set_css_classes(&["rcpt", "more"]);
            rest.append(&widgets::label(&trn!(hidden, "și încă {n}", "și încă {n}", "și încă {n}"), &["t-ui"]));
            append(&rest);
        }
        (self.changed)();
    }

    fn chip(self: &Rc<Self>, person: &Person, index: usize) -> gtk::Box {
        // Un nume care arată ca o adresă ar ascunde destinatarul adevărat.
        let name = if person.name.is_empty() || person.name.contains('@') { &person.email } else { &person.name };
        let chip = widgets::row(4);
        chip.add_css_class("rcpt");
        chip.set_tooltip_text(Some(&person.email));
        if !is_complete(&person.email) {
            chip.add_css_class("bad");
            chip.append(&widgets::icon("triangle-alert", 14));
        }
        let label = widgets::label(name, &["t-ui"]);
        label.set_max_width_chars(32);
        // La mijloc, ca domeniul să rămână la vedere.
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        chip.append(&label);
        let remove = gtk::Button::builder()
            .child(&widgets::icon("x", 12))
            .css_classes(["rm", "x20"])
            .tooltip_text(trf!("Scoate {name}", name = name))
            .valign(gtk::Align::Center)
            .build();
        remove.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.people.borrow_mut().remove(index);
            this.rebuild();
            this.focus();
        }));
        chip.append(&remove);
        chip
    }

    fn show_suggestions(self: &Rc<Self>, typed: &str) {
        widgets::remove_children(&self.results);
        self.chosen.set(None);
        let found = if typed.trim().chars().count() < 2 { Vec::new() } else { (self.suggest)(typed) };
        for (name, address) in &found {
            let line = widgets::row(8);
            line.append(&widgets::icon("user", 16));
            line.append(&widgets::label(if name.is_empty() { address } else { name }, &["t-ui"]));
            if !name.is_empty() {
                line.append(&widgets::label(address, &["t-meta", "ink-3"]));
            }
            let item = widgets::menu_item(&line);
            let person = Person { name: name.clone(), email: address.clone() };
            item.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
                this.popover.popdown();
                this.entry.set_text("");
                this.add(person.clone());
                this.rebuild();
                this.focus();
            }));
            self.results.append(&item);
        }
        if found.is_empty() {
            self.popover.popdown();
        } else {
            self.popover.popup();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_fit_what_the_server_takes() {
        // Limita anunțată de iCloud pentru mesajul codat, cu 76 de caractere și un CRLF pe rând.
        let encoded = |bytes: u64| bytes.div_ceil(57) * 78;
        assert!(encoded(max_files(Provider::ICloud)) < 28_319_744);
        assert_eq!(max_files(Provider::Gmail), MAX_ATTACHMENTS);
        assert!(too_large(max_files(Provider::ICloud)).contains("20 MB"));
        assert!(too_large(MAX_ATTACHMENTS).contains("25 MB"));
    }
}
