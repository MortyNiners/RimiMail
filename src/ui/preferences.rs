//! Fereastra de setări: Conturi, Aspect, Comportament, Reguli.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::bubble::{Glider, Knob};
use super::segments::Segments;
use super::{account_window, ai_access, date, keys, later, list_choice, rules, widgets};
use crate::engine::State;
use crate::i18n::{self, LANGUAGES};
use crate::login::Login;
use crate::model::{Account, Folder};
use crate::rules::Rule;
use crate::settings::{MarkRead, Reveal, Settings, Theme};
use crate::{system, update};

/// Ce îi trebuie ferestrei de setări de la aplicație.
pub trait Host {
    /// Modul demo nu are voie să schimbe nimic din sistem.
    fn demo(&self) -> bool;
    fn accounts(&self) -> Vec<Account>;
    fn state(&self, account: i64) -> Option<State>;
    fn settings(&self) -> Settings;
    fn change(&self, settings: Settings);
    /// Dacă programele de AI pot citi contul. False: nu s-a putut salva, deci a rămas cum era.
    fn choose_for_ai(&self, email: &str, on: bool) -> bool;
    fn add_account(&self);
    fn change_password(&self, account: i64);
    fn set_color(&self, account: i64, color: u8);
    fn rename(&self, account: i64, name: &str, full_name: &str);
    fn set_signature(&self, account: i64, signature: &str);
    fn remove(&self, account: i64, parent: &gtk::Widget);
    fn folders(&self) -> Vec<Folder>;
    fn rules(&self) -> Vec<Rule>;
    /// False: nu s-a putut salva.
    fn add_rule(&self, rule: &Rule) -> bool;
    fn remove_rule(&self, id: i64);
    /// Iconița din bara de sus are cine s-o arate?
    fn tray_seen(&self) -> bool;
    /// Are valoare doar cât notificările sunt oprite din bara de sus.
    fn quiet(&self) -> Option<String>;
    fn end_quiet(&self);
    fn probe_notification(&self);
    fn quit(&self);
}

pub struct Preferences {
    pub window: adw::Window,
    host: Rc<dyn Host>,
    stack: gtk::Stack,
    pages: [gtk::Box; 4],
    rules: Rc<rules::Page>,
    /// Contul deschis pentru editare.
    editing: std::cell::Cell<Option<i64>>,
    /// Erau oprite notificările în Setările sistemului?
    blocked: std::cell::Cell<bool>,
    /// Când a citit ultima dată un program de AI.
    ai_last_use: std::cell::RefCell<Option<gtk::Label>>,
}

pub(super) fn section(title: &str) -> (gtk::Box, gtk::Box) {
    let card = widgets::column(0);
    card.add_css_class("panel");
    let section = widgets::column(8);
    section.append(&widgets::heading(title, &["t-section", "ink-3"]));
    section.append(&card);
    (section, card)
}

/// Numele unei setări; unul lung trece pe rândul următor, ca să nu se taie lângă variantele ei.
pub(super) fn setting(name: &str) -> gtk::Label {
    let label = widgets::paragraph(name, &["t-ui"]);
    label.set_wrap_mode(gtk::pango::WrapMode::Word);
    label
}

/// Un rând de setare: titlu, explicație, control. Întoarce explicația, care poate spune mai târziu ce n-a mers.
pub(super) fn pref(card: &gtk::Box, title: &impl IsA<gtk::Widget>, note: &str, control: &impl IsA<gtk::Widget>) -> gtk::Label {
    let words = widgets::column(0);
    words.set_hexpand(true);
    words.set_valign(gtk::Align::Center);
    words.append(title);
    let told = widgets::paragraph(note, &["t-snippet", "ink-3"]);
    told.set_visible(!note.is_empty());
    words.append(&told);
    control.set_valign(gtk::Align::Center);
    let row = widgets::row(12);
    row.add_css_class("pref");
    if card.first_child().is_some() {
        row.add_css_class("next");
    }
    row.append(&words);
    row.append(control);
    card.append(&row);
    told
}

/// Un cont, ca nume al unei setări.
pub(super) fn account_title(account: &Account) -> gtk::Box {
    let title = widgets::row(6);
    title.append(&widgets::dot(account.color));
    title.append(&widgets::label(&account.settings.name, &["t-ui"]));
    title
}

/// `name`: ce aude cine folosește un cititor de ecran.
pub(super) fn bare_switch(name: &str, on: bool) -> gtk::Switch {
    let switch = gtk::Switch::builder().active(on).css_classes(["rm"]).build();
    switch.update_property(&[gtk::accessible::Property::Label(name)]);
    switch
}

fn switch(name: &str, on: bool, changed: impl Fn(bool) + 'static) -> Knob {
    let switch = bare_switch(name, on);
    switch.connect_active_notify(move |s| changed(s.is_active()));
    Knob::new(&switch)
}

/// Variante din care se alege una. `name`: pentru cititorul de ecran.
fn choice<T: Copy + PartialEq + 'static>(name: &str, options: &[(&str, T)], now: T, changed: impl Fn(T) + 'static) -> Segments {
    let titles: Vec<&str> = options.iter().map(|(title, _)| *title).collect();
    let values: Vec<T> = options.iter().map(|(_, value)| *value).collect();
    let line = Segments::new(name, &titles);
    line.set(values.iter().position(|value| *value == now).unwrap_or(0));
    line.connect_changed(move |at| changed(values[at]));
    line
}

/// Fiecare limbă pe numele ei; codul gol e „ca sistemul”.
fn language_name(code: &str) -> &'static str {
    i18n::known(code).map_or_else(|| tr!("Ca sistemul"), |language| language.name)
}

impl Preferences {
    pub fn new(parent: &impl IsA<gtk::Window>, host: Rc<dyn Host>) -> Rc<Self> {
        let bar = widgets::row(8);
        bar.append(&widgets::label(tr!("Setări"), &["t-title"]));
        bar.append(&widgets::spacer());
        bar.append(&widgets::close_button());
        let bar = widgets::toolbar(&bar, 16, 12);
        bar.add_css_class("compose-bar");

        let stack = gtk::Stack::builder().hexpand(true).vexpand(true).build();
        let nav = widgets::column(widgets::ITEM_GAP);
        nav.set_width_request(144);
        let glider = Glider::new(&nav);
        // Fundalul coloanei e sub bulă, deci nu poate fi al celor dinăuntru.
        glider.add_css_class("settings-nav");
        let mut group: Option<gtk::ToggleButton> = None;
        let pages = [("accounts", "user", tr!("Conturi")), ("look", "image", tr!("Aspect")), ("behaviour", "settings", tr!("Comportament")), ("rules", "list-filter", tr!("Reguli"))]
            .map(|(name, icon, title)| {
                let page = widgets::column(20);
                for set in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom,
                            gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
                    set(page.upcast_ref(), 24);
                }
                let scroller = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::Never)
                    .child(&page)
                    .build();
                stack.add_named(&scroller, Some(name));
                let line = widgets::row(8);
                line.append(&widgets::icon(icon, 16));
                // Coloana crește cât cere cel mai lung nume.
                let label = widgets::label(title, &["t-ui"]);
                label.set_ellipsize(gtk::pango::EllipsizeMode::None);
                line.append(&label);
                let button = gtk::ToggleButton::builder().child(&line).css_classes(["rm", "side-item"]).build();
                button.update_property(&[gtk::accessible::Property::Label(title)]);
                button.set_group(group.as_ref());
                button.set_active(group.is_none());
                button.connect_toggled(glib::clone!(#[weak] stack, #[weak] glider, move |b| {
                    if b.is_active() {
                        glider.choose(b);
                        stack.set_visible_child_name(name);
                    }
                }));
                nav.append(&button);
                if group.is_none() {
                    glider.choose(&button);
                }
                group.get_or_insert(button);
                page
            });
        let body = widgets::row(0);
        body.append(&glider);
        body.append(&stack);
        let content = widgets::column(0);
        content.append(&bar);
        content.append(&body);
        let window = adw::Window::builder()
            .transient_for(parent)
            .modal(true)
            // Mai îngustă, numele setărilor s-ar tăia lângă variantele lor.
            .width_request(620)
            .default_width(760)
            .default_height(600)
            .title(tr!("Setări"))
            .content(&content)
            .build();
        let rules = rules::Page::new(&pages[3], host.clone());
        let this = Rc::new(Self { window, host, stack, pages, rules, editing: Default::default(), blocked: std::cell::Cell::new(system::notifications_blocked()), ai_last_use: Default::default() });
        this.show_accounts();
        this.show_look();
        this.show_behaviour();
        // Întoarsă din Setările sistemului, pagina arată ce s-a schimbat acolo.
        this.window.connect_is_active_notify(glib::clone!(#[weak] this, move |window| {
            if !window.is_active() {
                return;
            }
            if this.blocked.replace(system::notifications_blocked()) != this.blocked.get() {
                this.show_behaviour();
            } else if let Some(told) = &*this.ai_last_use.borrow() {
                told.set_text(&ai_access::last_use(this.host.demo()));
            }
        }));
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            this,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key != gtk::gdk::Key::Escape {
                    return glib::Propagation::Proceed;
                }
                this.window.close();
                glib::Propagation::Stop
            }
        ));
        this.window.add_controller(key);
        this
    }

    /// Conturile sau starea lor s-au schimbat. Nu reface pagina în care se scrie.
    pub fn refresh(self: &Rc<Self>) {
        let gone = self.editing.get().is_some_and(|id| !self.host.accounts().iter().any(|a| a.id == id));
        if self.editing.get().is_none() || gone {
            self.show_accounts();
        }
        if self.stack.visible_child_name().as_deref() != Some("behaviour") {
            self.show_behaviour();
        }
        self.rules.refresh();
    }

    fn show_accounts(self: &Rc<Self>) {
        self.editing.set(None);
        let page = &self.pages[0];
        widgets::remove_children(page);
        let accounts = self.host.accounts();
        if !accounts.is_empty() {
            let (section, card) = section(tr!("Conturile tale"));
            for account in &accounts {
                let dot = widgets::dot(account.color);
                dot.add_css_class("big");
                let names = widgets::column(0);
                names.append(&widgets::label(&account.settings.name, &["t-sender"]));
                names.append(&widgets::label(&account.settings.email, &["t-snippet", "ink-3"]));
                let title = widgets::row(12);
                title.append(&dot);
                title.append(&names);

                let (icon, tone, text) = match self.host.state(account.id) {
                    Some(State::Failed(e)) if e.needs_login() => {
                        let text = if account.settings.login == Login::Browser { tr!("Cere conectare") } else { tr!("Parolă refuzată") };
                        ("triangle-alert", "tone-warning", text)
                    }
                    Some(State::Failed(_)) => ("cloud-off", "tone-warning", tr!("Offline")),
                    Some(State::Syncing) => ("refresh-cw", "ink-3", tr!("Se sincronizează")),
                    Some(State::Ready) => ("check", "ink-3", tr!("În regulă")),
                    None => ("check", "ink-3", ""),
                };
                let note = widgets::row(6);
                note.add_css_class(tone);
                note.set_visible(!text.is_empty());
                note.append(&widgets::icon(icon, 14));
                // Dacă nu încape tot, se scurtează adresa, nu starea contului.
                let state = widgets::label(text, &["t-meta"]);
                state.set_ellipsize(gtk::pango::EllipsizeMode::None);
                note.append(&state);
                let edit = widgets::button(tr!("Editează"), None, "ghost");
                let id = account.id;
                edit.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.edit(id)));
                let end = widgets::row(8);
                end.append(&note);
                end.append(&edit);
                pref(&card, &title, "", &end);
            }
            page.append(&section);
        }
        let add = widgets::button(tr!("Adaugă un cont"), Some("plus"), "");
        add.set_halign(gtk::Align::Start);
        add.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.window.close();
            this.host.add_account();
        }));
        page.append(&add);
    }

    fn edit(self: &Rc<Self>, id: i64) {
        let Some(account) = self.host.accounts().into_iter().find(|a| a.id == id) else { return };
        self.editing.set(Some(id));
        let page = &self.pages[0];
        widgets::remove_children(page);

        let flip = widgets::icon("chevron-right", 16);
        flip.add_css_class("flip");
        let back = widgets::icon_button("chevron-right", tr!("Înapoi la conturi"));
        back.set_child(Some(&flip));
        back.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.show_accounts()));
        let head = widgets::row(4);
        head.append(&back);
        head.append(&widgets::label(&account.settings.name, &["t-title"]));
        page.append(&head);

        let field = |title: &str, value: &str| {
            let entry = widgets::field("");
            entry.set_text(value);
            let column = widgets::column(4);
            let label = widgets::label(title, &["t-ui", "ink-2"]);
            label.set_mnemonic_widget(Some(&entry));
            column.append(&label);
            column.append(&entry);
            page.append(&column);
            entry
        };
        let name = field(tr!("Numele contului"), &account.settings.name);
        let full_name = field(tr!("Nume afișat la trimitere"), &account.settings.full_name);
        for entry in [&name, &full_name] {
            entry.connect_changed(glib::clone!(
                #[weak(rename_to = this)]
                self,
                #[weak]
                name,
                #[weak]
                full_name,
                move |_| {
                    // Un cont fără nume nu s-ar mai putea recunoaște: rămâne cel dinainte.
                    let title = Some(name.text().trim().to_owned()).filter(|t| !t.is_empty()).or_else(|| {
                        this.host.accounts().into_iter().find(|a| a.id == id).map(|a| a.settings.name)
                    });
                    if let Some(title) = title {
                        this.host.rename(id, &title, full_name.text().trim());
                    }
                }
            ));
        }
        let signature = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(8)
            .bottom_margin(8)
            .left_margin(12)
            .right_margin(12)
            .css_classes(["t-ui"])
            .build();
        signature.buffer().set_text(&account.signature);
        let host = self.host.clone();
        signature.buffer().connect_changed(move |buffer| {
            host.set_signature(id, &buffer.text(&buffer.start_iter(), &buffer.end_iter(), false));
        });
        let area = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(84)
            .max_content_height(160)
            .propagate_natural_height(true)
            .css_classes(["field-area"])
            .child(&signature)
            .build();
        let label = widgets::label(tr!("Semnătură"), &["t-ui", "ink-2"]);
        label.set_mnemonic_widget(Some(&signature));
        let column = widgets::column(4);
        column.append(&label);
        column.append(&area);
        column.append(&widgets::paragraph(tr!("Apare sub mesajele noi, deasupra textului citat."), &["t-snippet", "ink-3"]));
        page.append(&column);
        let color = widgets::column(4);
        color.append(&widgets::label(tr!("Culoare"), &["t-ui", "ink-2"]));
        let host = self.host.clone();
        color.append(&account_window::swatches(account.color, move |c| host.set_color(id, c)));
        page.append(&color);

        let password = widgets::button(if account.settings.login == Login::Browser { tr!("Conectează-te din nou") } else { tr!("Schimbă parola") }, None, "");
        password.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.window.close();
            this.host.change_password(id);
        }));
        let remove = widgets::button(tr!("Șterge contul"), Some("trash-2"), "ghost");
        remove.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            this.host.remove(id, this.window.upcast_ref());
        }));
        let actions = widgets::row(8);
        actions.append(&password);
        actions.append(&remove);
        page.append(&actions);
    }

    fn change(self: &Rc<Self>, run: impl FnOnce(&mut Settings)) {
        let mut settings = self.host.settings();
        run(&mut settings);
        self.host.change(settings);
    }

    fn show_look(self: &Rc<Self>) {
        let page = &self.pages[1];
        widgets::remove_children(page);
        let now = self.host.settings();
        let (theme, card) = section(tr!("Temă"));
        let options = [(tr!("temă" => "Sistem"), Theme::System), (tr!("temă" => "Deschisă"), Theme::Light), (tr!("temă" => "Întunecată"), Theme::Dark)];
        let control = choice(tr!("Tema aplicației"), &options, now.theme, glib::clone!(#[weak(rename_to = this)] self, move |v| this.change(|s| s.theme = v)));
        let title = setting(tr!("Tema aplicației"));
        pref(&card, &title, tr!("Sistem urmează setarea din GNOME."), &control);
        let control = switch(tr!("Culori în mișcare"), now.moving_colors, glib::clone!(#[weak(rename_to = this)] self, move |on| {
            this.change(|s| s.moving_colors = on);
        }));
        let title = setting(tr!("Culori în mișcare"));
        pref(&card, &title, tr!("Culorile din bara laterală plutesc încet cât folosești aplicația."), &control);
        page.append(&theme);
        let (list, card) = section(tr!("Listă"));
        let options = [(tr!("Normală"), false), (tr!("Compactă"), true)];
        let control = choice(tr!("Densitate"), &options, now.compact, glib::clone!(#[weak(rename_to = this)] self, move |v| this.change(|s| s.compact = v)));
        let title = setting(tr!("Densitate"));
        pref(&card, &title, tr!("Compact ascunde fragmentul din mesaj."), &control);
        let options = list_choice::LOOKS.map(|choice| (i18n::of(choice.name), choice.look));
        let control = choice(tr!("Lista din Inbox"), &options, now.look, glib::clone!(#[weak(rename_to = this)] self, move |v| this.change(|s| s.look = v)));
        let title = setting(tr!("Lista din Inbox"));
        pref(&card, &title, tr!("Cum se așază mesajele din Inbox."), &control);
        page.append(&list);
        let (language, card) = section(tr!("Limbă"));
        let title = setting(tr!("Limba aplicației"));
        pref(&card, &title, tr!("Se schimbă după ce repornești RimiMail."), &self.language_button(&now.language));
        page.append(&language);
    }

    /// Limba aleasă; un clic arată lista tuturor.
    fn language_button(self: &Rc<Self>, now: &str) -> gtk::Button {
        let button = widgets::button(language_name(now), None, "");
        let describe = |button: &gtk::Button, name: &str| {
            button.update_property(&[gtk::accessible::Property::Label(tr!("Limba aplicației")), gtk::accessible::Property::Description(name)]);
        };
        describe(&button, language_name(now));
        button.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |button| {
            let menu = widgets::menu();
            menu.set_width_request(180);
            let scroller = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .propagate_natural_width(true)
                .max_content_height(280)
                .child(&menu)
                .build();
            let popover = widgets::popover(button, &scroller);
            popover.set_halign(gtk::Align::End);
            let now = this.host.settings().language;
            let mut chosen = None;
            for code in std::iter::once("").chain(LANGUAGES.iter().map(|language| language.code)) {
                let item = widgets::menu_choice(language_name(code), code == now);
                item.connect_clicked(glib::clone!(#[weak] this, #[weak] popover, #[weak] button, move |_| {
                    popover.popdown();
                    this.change(|s| s.language = code.to_owned());
                    if let Some(label) = button.child().and_then(|c| c.last_child()).and_downcast::<gtk::Label>() {
                        label.set_text(language_name(code));
                    }
                    describe(&button, language_name(code));
                }));
                menu.append(&item);
                if code == now {
                    chosen = Some(item);
                }
            }
            widgets::popup_once(&popover);
            // Cu focusul pe ea, lista se deschide la limba de acum.
            if let Some(item) = chosen {
                item.grab_focus();
            }
        }));
        button
    }

    fn show_behaviour(self: &Rc<Self>) {
        let page = &self.pages[2];
        widgets::remove_children(page);
        let now = self.host.settings();
        let demo = self.host.demo();
        let accounts = self.host.accounts();
        if !accounts.is_empty() {
            let (section, card) = section(tr!("Notificări la mesaj nou"));
            if !demo && system::notifications_blocked() {
                let open = widgets::button(tr!("Deschide setările"), None, "");
                let band = widgets::band("triangle-alert", "warning", tr!("Oprite în Setările sistemului"), tr!("GNOME nu arată nicio notificare de la RimiMail."), &[&open]);
                open.connect_clicked(glib::clone!(#[weak] band, move |button| {
                    if let Err(e) = system::open_notification_settings(&super::web_view::launch_context(&button.display())) {
                        eprintln!("setările sistemului: {e}");
                        widgets::set_band_text(&band, tr!("Nu am găsit Setările sistemului"));
                    }
                }));
                section.insert_child_after(&band, section.first_child().as_ref());
            }
            if self.host.quiet().is_some() && let Some(time) = date::now() {
                let resume = widgets::button(tr!("Pornește din nou"), None, "");
                resume.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
                    this.host.end_quiet();
                    this.show_behaviour();
                }));
                let until = later::spoken(&date::ahead(now.quiet_until, &time));
                pref(&card, &setting(&trf!("Notificările sunt oprite până {when}", when = until)), "", &resume);
            }
            for account in &accounts {
                let id = account.id;
                let name = trf!("Notificări pentru {account}", account = account.settings.name);
                let control = switch(&name, !now.muted.contains(&id), glib::clone!(#[weak(rename_to = this)] self, move |on| {
                    this.change(|s| {
                        s.muted.retain(|m| *m != id);
                        if !on {
                            s.muted.push(id);
                        }
                    });
                }));
                pref(&card, &account_title(account), "", &control);
            }
            let options = [(tr!("Tot"), Reveal::All), (tr!("Doar expeditorul"), Reveal::Sender), (tr!("Fără detalii"), Reveal::Nothing)];
            let control = choice(tr!("Ce se vede"), &options, now.reveal, glib::clone!(#[weak(rename_to = this)] self, move |v| this.change(|s| s.reveal = v)));
            pref(&card, &setting(tr!("Ce se vede")), tr!("Și în meniul din bara de sus."), &control);
            let probe = widgets::button(tr!("Trimite"), None, "");
            probe.set_sensitive(!demo);
            probe.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.host.probe_notification()));
            pref(&card, &setting(tr!("Notificare de probă")), "", &probe);
            page.append(&section);
        }

        let (system_section, card) = section(tr!("Sistem"));
        let control = switch(tr!("Rulează în fundal"), now.background, glib::clone!(#[weak(rename_to = this)] self, move |on| this.change(|s| s.background = on)));
        pref(&card, &setting(tr!("Rulează în fundal")), tr!("După închiderea ferestrei, mesajele noi te anunță în continuare."), &control);
        let control = switch(tr!("Iconiță în bara de sus"), now.tray, glib::clone!(#[weak(rename_to = this)] self, move |on| this.change(|s| s.tray = on)));
        let hidden = now.tray && !demo && !self.host.tray_seen();
        let note = if hidden { tr!("Acum nu are cine s-o arate. În GNOME e nevoie de extensia AppIndicator.") } else { tr!("Arată dacă ai mesaje necitite; rămâne și după închiderea ferestrei.") };
        pref(&card, &setting(tr!("Iconiță în bara de sus")), note, &control);
        let control = switch(tr!("Pornește odată cu sistemul"), system::autostart(), |on| {
            if !system::in_flatpak() && let Err(e) = system::set_autostart(on) {
                eprintln!("pornirea automată: {e}");
            }
        });
        control.set_sensitive(!demo);
        let told = pref(&card, &setting(tr!("Pornește odată cu sistemul")), tr!("Fără fereastră, doar în fundal."), &control);
        if system::in_flatpak() {
            ask_autostart(&control, &told);
        }
        let title = setting(tr!("Aplicația implicită de email"));
        if system::in_flatpak() {
            // De acolo nu se poate schimba, nici afla.
            pref(&card, &title, tr!("În setările sistemului, la aplicațiile implicite, alege RimiMail pentru email."), &widgets::row(0));
        } else {
            let control = widgets::button(tr!("Folosește RimiMail"), None, "");
            let done = system::is_default();
            control.set_sensitive(!done && !demo);
            let note = if done { tr!("RimiMail deschide adresele de email din alte aplicații.") } else { tr!("Un clic pe o adresă de email, în browser sau altundeva, deschide un mesaj nou aici.") };
            let told = pref(&card, &title, note, &control);
            control.connect_clicked(move |button| match system::make_default() {
                Ok(()) => button.set_sensitive(false),
                Err(e) => {
                    eprintln!("aplicația implicită: {e}");
                    told.set_text(&e);
                    widgets::say(&told, &e);
                }
            });
        }
        if update::possible() {
            let control = switch(tr!("Anunță versiunile noi"), now.updates, glib::clone!(#[weak(rename_to = this)] self, move |on| this.change(|s| s.updates = on)));
            pref(&card, &setting(tr!("Anunță versiunile noi")), tr!("Întreabă GitHub o dată pe zi. Nu trimite nimic despre tine."), &control);
        }
        page.append(&system_section);

        let (reading, card) = section(tr!("Citire"));
        let options = [(tr!("Imediat"), MarkRead::Now), (tr!("După 2 secunde"), MarkRead::After2s), (tr!("Manual"), MarkRead::Never)];
        let control = choice(tr!("Marchează ca citit"), &options, now.mark_read, glib::clone!(#[weak(rename_to = this)] self, move |v| this.change(|s| s.mark_read = v)));
        pref(&card, &setting(tr!("Marchează ca citit")), "", &control);
        let control = choice(tr!("Imagini din internet"), &[(tr!("Mereu"), true), (tr!("Întreabă"), false)], now.images, glib::clone!(#[weak(rename_to = this)] self, move |v| this.change(|s| s.images = v)));
        pref(&card, &setting(tr!("Imagini din internet")), tr!("În Spam se întreabă mereu."), &control);
        page.append(&reading);

        let (sending, card) = section(tr!("Trimitere"));
        let after = |n: u32| trf!("{seconds} s", seconds = n);
        let (five, ten, twenty) = (after(5), after(10), after(20));
        let options = [(tr!("Oprit"), 0), (five.as_str(), 5), (ten.as_str(), 10), (twenty.as_str(), 20)];
        let control = choice(tr!("Anulează trimiterea"), &options, now.undo_send, glib::clone!(#[weak(rename_to = this)] self, move |v| this.change(|s| s.undo_send = v)));
        pref(&card, &setting(tr!("Anulează trimiterea")), tr!("Cât mai poți opri un mesaj după ce apeși Trimite."), &control);
        page.append(&sending);

        if !accounts.is_empty() {
            let (section, last_use) = ai_access::section(&self.host);
            page.append(&section);
            self.ai_last_use.replace(Some(last_use));
        }

        let shortcuts = widgets::button(tr!("Scurtături de la tastatură"), Some("keyboard"), "");
        shortcuts.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| keys::show_shortcuts(&this.window)));
        let quit = widgets::button(tr!("Oprește RimiMail"), None, "ghost");
        quit.set_tooltip_text(Some(&format!("{} (Ctrl+Q)", tr!("Închide de tot, și din fundal"))));
        quit.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.host.quit()));
        let foot = widgets::row(8);
        foot.append(&shortcuts);
        foot.append(&quit);
        page.append(&foot);
    }
}

/// Din Flatpak hotărăsc utilizatorul și sistemul: comutatorul stă pe loc până răspund, apoi arată ce a ieșit.
fn ask_autostart(knob: &Knob, told: &gtk::Label) {
    let Some(switch) = knob.child().and_downcast::<gtk::Switch>() else { return };
    let note = told.text();
    switch.connect_active_notify(glib::clone!(#[weak] told, move |switch| {
        let on = switch.is_active();
        if on == system::autostart() {
            return;
        }
        let focused = switch.has_focus();
        switch.set_sensitive(false);
        glib::spawn_future_local(glib::clone!(#[weak] switch, #[weak] told, #[strong] note, async move {
            if let Err(e) = system::ask_autostart(on, tr!("După închiderea ferestrei, mesajele noi te anunță în continuare.")).await {
                eprintln!("pornirea automată: {e}");
            }
            let refused = system::autostart() != on;
            let text = if refused { tr!("Sistemul nu a acceptat schimbarea.") } else { &note };
            told.set_text(text);
            switch.set_sensitive(true);
            if focused {
                switch.grab_focus();
            }
            if refused {
                switch.set_active(!on);
                widgets::say(&told, text);
            }
        }));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_have_their_own_names() {
        assert_eq!((language_name(""), language_name("ro"), language_name("de")), ("Ca sistemul", "Română", "Deutsch"));
        assert_eq!(language_name("xx"), "Ca sistemul");
        // Numele nu depinde de limba de acum: cine a greșit limba o găsește pe a lui.
        assert_eq!(i18n::testing::with("ja", || language_name("ro")), "Română");
    }
}
