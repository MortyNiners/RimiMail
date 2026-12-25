//! Cont nou: bun venit → date de conectare → verificare → gata.
//! Aceeași fereastră cere și parola nouă pentru un cont care nu mai e acceptat.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::widgets;
use crate::i18n;
use crate::imap::MailError;
use crate::login::Login;
use crate::model::{Account, NewAccount};
use crate::provider::Provider;

/// Se citesc cu `i18n::of`.
const COLORS: [&str; 8] = [
    mark!("Chihlimbar"), mark!("Măsliniu"), mark!("Verde"), mark!("Turcoaz"),
    mark!("Violet"), mark!("Magenta"), mark!("Cupru"), mark!("Ardezie"),
];

pub enum Action {
    Connect { settings: NewAccount, password: String },
    UpdatePassword { account: i64, password: String },
    SetColor { account: i64, color: u8 },
}

pub struct AccountWindow {
    pub window: adw::Window,
    /// S-au trimis datele și răspunsul n-a venit încă.
    waiting: Cell<bool>,
    stack: gtk::Stack,
    title: gtk::Label,
    back: gtk::Button,
    form: Form,
    result: gtk::Box,
    provider: Cell<Provider>,
    /// Contul existent, când se schimbă doar parola.
    updating: RefCell<Option<Account>>,
    on_action: Box<dyn Fn(Action)>,
}

struct Form {
    alert: gtk::Box,
    alert_title: gtk::Label,
    alert_text: gtk::Label,
    help: gtk::Box,
    help_text: gtk::Label,
    steps: gtk::Box,
    identity: gtk::Widget,
    name: gtk::Entry,
    email: gtk::Entry,
    password_label: gtk::Label,
    password: gtk::PasswordEntry,
    servers: gtk::Widget,
    imap: (gtk::Entry, gtk::Entry),
    smtp: (gtk::Entry, gtk::Entry),
    submit: gtk::Button,
}

fn labelled(title: &str, field: &impl IsA<gtk::Widget>) -> (gtk::Box, gtk::Label) {
    let label = widgets::label(title, &["t-ui", "ink-2"]);
    label.set_mnemonic_widget(Some(field));
    let column = widgets::column(4);
    column.append(&label);
    column.append(field);
    (column, label)
}

/// Pagină centrată cu lățimea din design.
fn page(content: &gtk::Box, width: i32, centered: bool) -> gtk::ScrolledWindow {
    content.set_width_request(width);
    content.set_halign(gtk::Align::Center);
    content.set_valign(if centered { gtk::Align::Center } else { gtk::Align::Start });
    content.set_margin_top(28);
    content.set_margin_bottom(28);
    content.set_margin_start(16);
    content.set_margin_end(16);
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(content)
        .build()
}

fn centered(text: &str, classes: &[&str]) -> gtk::Label {
    let label = widgets::paragraph(text, classes);
    label.set_xalign(0.5);
    label.set_justify(gtk::Justification::Center);
    label.set_max_width_chars(52);
    label
}

fn medal(icon: &str, class: &str) -> gtk::Box {
    let medal = widgets::column(0);
    medal.set_css_classes(&["medal", class]);
    medal.set_halign(gtk::Align::Center);
    let icon = widgets::icon(icon, 24);
    icon.set_vexpand(true);
    medal.append(&icon);
    medal
}

/// Ce trebuie făcut la fiecare furnizor pentru parola de aplicație.
fn help(provider: Provider) -> Option<(String, [&'static str; 3])> {
    let steps = match provider {
        Provider::Gmail => [
            tr!("Pornește verificarea în doi pași în contul Google."),
            tr!("Creează o parolă de aplicație și numește-o RimiMail."),
            tr!("Copiază cele 16 litere și lipește-le mai jos."),
        ],
        Provider::ICloud => [
            tr!("Intră în contul Apple, la Conectare și securitate."),
            tr!("Alege Parole specifice aplicațiilor și creează una pentru RimiMail."),
            tr!("Copiaz-o și lipește-o mai jos."),
        ],
        Provider::Yahoo => [
            tr!("Intră în contul Yahoo, la Securitate."),
            tr!("Generează o parolă de aplicație și numește-o RimiMail."),
            tr!("Copiaz-o și lipește-o mai jos."),
        ],
        Provider::Outlook | Provider::Other => return None,
    };
    let name = provider.label();
    Some((
        trf!("{name} cere o parolă specială, făcută doar pentru RimiMail. Parola ta obișnuită nu merge aici.", name = name),
        steps,
    ))
}

/// Cele opt culori de cont, din care se alege una.
pub fn swatches(now: u8, chosen: impl Fn(u8) + 'static) -> gtk::Box {
    let line = widgets::row(4);
    let chosen = Rc::new(chosen);
    let mut group: Option<gtk::ToggleButton> = None;
    for (color, name) in (0u8..).zip(COLORS) {
        let fill = widgets::column(0);
        fill.set_css_classes(&["fill", &format!("acct-{color}")]);
        fill.set_halign(gtk::Align::Center);
        fill.set_valign(gtk::Align::Center);
        let check = widgets::icon("check", 16);
        check.set_vexpand(true);
        fill.append(&check);
        let swatch = gtk::ToggleButton::builder()
            .child(&fill)
            .tooltip_text(i18n::of(name))
            .css_classes(["rm", "swatch"])
            .active(color == now)
            .valign(gtk::Align::Center)
            .vexpand(false)
            .build();
        swatch.set_group(group.as_ref());
        let chosen = chosen.clone();
        swatch.connect_toggled(move |swatch| {
            if swatch.is_active() {
                chosen(color);
            }
        });
        line.append(&swatch);
        group.get_or_insert(swatch);
    }
    line
}

impl Form {
    fn new() -> (Self, gtk::ScrolledWindow) {
        let alert_title = widgets::paragraph("", &["t-sender"]);
        let alert_text = widgets::paragraph("", &["t-snippet"]);
        let texts = widgets::column(0);
        texts.append(&alert_title);
        texts.append(&alert_text);
        let alert = widgets::row(12);
        alert.set_css_classes(&["band", "danger"]);
        alert.append(&widgets::icon("triangle-alert", 16));
        alert.append(&texts);

        let help_text = widgets::paragraph("", &["t-ui"]);
        let steps = widgets::column(8);
        let help_link = widgets::button(tr!("Creează o parolă de aplicație"), Some("link"), "tint");
        help_link.set_halign(gtk::Align::Start);
        help_link.set_widget_name("help-link");
        let help_inner = widgets::column(12);
        help_inner.append(&help_text);
        help_inner.append(&steps);
        help_inner.append(&help_link);
        for set in [gtk::Widget::set_margin_top, gtk::Widget::set_margin_bottom,
                    gtk::Widget::set_margin_start, gtk::Widget::set_margin_end] {
            set(help_inner.upcast_ref(), 16);
        }
        let help = widgets::column(0);
        help.add_css_class("panel");
        help.append(&help_inner);

        let name = widgets::field("");
        let email = widgets::field("");
        email.set_input_purpose(gtk::InputPurpose::Email);
        let identity = gtk::Box::builder().spacing(12).homogeneous(true).build();
        identity.append(&labelled(tr!("Nume afișat"), &name).0);
        identity.append(&labelled(tr!("Adresa de email"), &email).0);

        let password = gtk::PasswordEntry::builder()
            .show_peek_icon(true)
            .css_classes(["field", "t-ui"])
            .build();
        let (password_field, password_label) = labelled(tr!("Parola"), &password);

        let server = |title: &str, default_port: &str| {
            let host = widgets::field("");
            let port = widgets::field("");
            port.set_text(default_port);
            port.set_width_chars(5);
            port.set_max_width_chars(5);
            port.set_hexpand(false);
            port.set_input_purpose(gtk::InputPurpose::Digits);
            let line = widgets::row(12);
            let host_field = labelled(title, &host).0;
            host_field.set_hexpand(true);
            line.append(&host_field);
            line.append(&labelled(tr!("Port"), &port).0);
            (line, (host, port))
        };
        let (imap_line, imap) = server(tr!("Server IMAP"), "993");
        let (smtp_line, smtp) = server(tr!("Server SMTP"), "465");
        let servers = widgets::column(12);
        servers.append(&imap_line);
        servers.append(&smtp_line);
        servers.append(&widgets::paragraph(
            tr!("Conexiunea este mereu criptată (SSL/TLS)."),
            &["t-snippet", "ink-3"],
        ));

        let submit = widgets::button(tr!("Conectează"), None, "primary");
        let note = widgets::paragraph(tr!("Parola se păstrează în keyring-ul sistemului."), &["t-snippet", "ink-3"]);
        note.set_hexpand(true);
        let end = widgets::row(12);
        end.append(&note);
        end.append(&submit);

        let content = widgets::column(20);
        for part in [
            alert.upcast_ref::<gtk::Widget>(),
            help.upcast_ref(),
            identity.upcast_ref(),
            password_field.upcast_ref(),
            servers.upcast_ref(),
            end.upcast_ref(),
        ] {
            content.append(part);
        }
        let form = Self {
            alert, alert_title, alert_text, help, help_text, steps, identity: identity.upcast(), name,
            email, password_label, password, servers: servers.upcast(), imap, smtp, submit,
        };
        (form, page(&content, 480, false))
    }

    /// `Err` spune ce câmp e de corectat.
    fn read(&self, provider: Provider) -> Result<NewAccount, gtk::Entry> {
        let text = |entry: &gtk::Entry| entry.text().trim().to_owned();
        let email = text(&self.email);
        let valid = email
            .split_once('@')
            .is_some_and(|(user, host)| !user.is_empty() && host.contains('.') && !email.contains(char::is_whitespace));
        if !valid {
            return Err(self.email.clone());
        }
        let server = |known: Option<crate::provider::Server>, (host, port): &(gtk::Entry, gtk::Entry)| {
            match known {
                Some(s) => Ok((s.host.to_owned(), s.port)),
                None if text(host).is_empty() => Err(host.clone()),
                None => text(port).parse().map(|p| (text(host), p)).map_err(|_| port.clone()),
            }
        };
        let (imap_host, imap_port) = server(provider.imap(), &self.imap)?;
        let (smtp_host, smtp_port) = server(provider.smtp(), &self.smtp)?;
        Ok(NewAccount {
            name: match provider {
                Provider::Other => email.split_once('@').map_or(email.clone(), |(_, host)| host.to_owned()),
                known => known.label().to_owned(),
            },
            full_name: text(&self.name),
            username: email.clone(),
            email,
            provider,
            imap_host,
            imap_port,
            smtp_host,
            smtp_port,
            login: Login::Password,
        })
    }
}

impl AccountWindow {
    pub fn new(parent: &impl IsA<gtk::Window>, on_action: impl Fn(Action) + 'static) -> Rc<Self> {
        let title = widgets::label("", &["t-title"]);
        let flip = widgets::icon("chevron-right", 16);
        flip.add_css_class("flip");
        let back = widgets::icon_button("chevron-right", tr!("Înapoi"));
        back.set_child(Some(&flip));
        let bar = widgets::row(8);
        bar.add_css_class("setup-bar");
        bar.append(&back);
        bar.append(&title);
        bar.append(&widgets::spacer());
        bar.append(&widgets::close_button());
        let handle = gtk::WindowHandle::builder().child(&bar).build();

        let (form, form_page) = Form::new();
        let result = widgets::column(16);
        let stack = gtk::Stack::builder().vexpand(true).build();
        stack.add_named(&form_page, Some("form"));
        stack.add_named(&page(&result, 400, true), Some("result"));
        let content = widgets::column(0);
        content.append(&handle);
        content.append(&stack);
        let window = adw::Window::builder()
            .transient_for(parent)
            .modal(true)
            .default_width(640)
            .default_height(640)
            .title(tr!("Cont nou"))
            .content(&content)
            .build();

        let this = Rc::new(Self {
            window,
            waiting: Cell::default(),
            stack,
            title,
            back,
            form,
            result,
            provider: Cell::new(Provider::Gmail),
            updating: RefCell::default(),
            on_action: Box::new(on_action),
        });
        this.stack.add_named(&this.welcome(), Some("welcome"));
        this.connect();
        this.show_welcome();
        this
    }

    fn welcome(self: &Rc<Self>) -> gtk::ScrolledWindow {
        let logo = gtk::Image::builder().icon_name("org.rimimail.RimiMail").pixel_size(80).build();
        let intro = widgets::column(8);
        intro.append(&logo);
        intro.append(&centered(tr!("Bun venit în RimiMail"), &["t-subject"]));
        intro.append(&centered(
            tr!("Toate adresele tale de email, într-un singur loc liniștit."),
            &["t-body", "ink-2"],
        ));
        let list = widgets::column(8);
        let entry = |glyph: &str, name: &str, provider: Option<Provider>| {
            let mark = gtk::Label::builder().label(glyph).css_classes(["glyph", "t-sender"]).build();
            mark.set_valign(gtk::Align::Center);
            let row = widgets::row(12);
            row.append(&mark);
            let label = widgets::label(name, &["t-ui"]);
            label.set_hexpand(true);
            row.append(&label);
            match provider {
                Some(_) => row.append(&widgets::icon("chevron-right", 16)),
                None => {
                    let badge = widgets::label(tr!("În curând"), &["badge", "t-meta"]);
                    badge.set_valign(gtk::Align::Center);
                    row.append(&badge);
                }
            }
            let button = gtk::Button::builder()
                .child(&row)
                .css_classes(["rm", "provider"])
                .sensitive(provider.is_some())
                .build();
            if let Some(provider) = provider {
                button.connect_clicked(glib::clone!(
                    #[weak(rename_to = this)]
                    self,
                    move |_| this.show_form(provider)
                ));
            }
            list.append(&button);
        };
        entry("G", "Gmail", Some(Provider::Gmail));
        entry("iC", "iCloud", Some(Provider::ICloud));
        entry("Y", "Yahoo", Some(Provider::Yahoo));
        entry("O", "Outlook", None);
        entry("@", tr!("Alt furnizor"), Some(Provider::Other));
        let content = widgets::column(20);
        content.append(&intro);
        content.append(&list);
        page(&content, 400, true)
    }

    fn connect(self: &Rc<Self>) {
        self.back.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if this.stack.visible_child_name().as_deref() == Some("form") {
                    this.show_welcome();
                } else {
                    this.stack.set_visible_child_name("form");
                    this.update_back();
                }
            }
        ));
        let submit = glib::clone!(#[weak(rename_to = this)] self, move || this.submit());
        let form = &self.form;
        form.submit.connect_clicked(glib::clone!(#[strong] submit, move |_| submit()));
        for entry in [&form.name, &form.email, &form.imap.0, &form.imap.1, &form.smtp.0, &form.smtp.1] {
            entry.connect_activate(glib::clone!(#[strong] submit, move |_| submit()));
            entry.connect_changed(|entry| widgets::set_bad(entry, false));
        }
        form.password.connect_activate(move |_| submit());
        form.password.connect_changed(|entry| widgets::set_bad(entry, false));

        let help_link = form.steps.next_sibling().and_downcast::<gtk::Button>();
        if let Some(button) = help_link {
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| {
                    if let Some(url) = this.provider.get().app_password_url() {
                        widgets::open_link(&this.window, url);
                    }
                }
            ));
        }
        let key = gtk::EventControllerKey::new();
        key.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    this.window.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        self.window.add_controller(key);
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn is_waiting(&self) -> bool {
        self.waiting.get()
    }

    pub fn close(&self) {
        self.window.close();
    }

    fn update_back(&self) {
        let form = self.stack.visible_child_name().as_deref() == Some("form");
        self.back.set_visible(form && self.updating.borrow().is_none());
    }

    pub fn show_welcome(&self) {
        self.title.set_text("");
        self.stack.set_visible_child_name("welcome");
        self.update_back();
    }

    fn show_form(&self, provider: Provider) {
        let f = &self.form;
        if self.provider.replace(provider) != provider {
            f.password.set_text("");
        }
        let name = provider.label();
        self.title.set_text(&if provider == Provider::Other { name.to_owned() } else { trf!("Conectează {name}", name = name) });
        f.alert.set_visible(false);
        f.identity.set_visible(true);
        f.servers.set_visible(provider == Provider::Other);
        f.password_label.set_text(if provider == Provider::Other { tr!("Parola") } else { tr!("Parola de aplicație") });
        let help = help(provider);
        f.help.set_visible(help.is_some());
        widgets::remove_children(&f.steps);
        if let Some((text, steps)) = help {
            f.help_text.set_text(&text);
            for (i, step) in steps.iter().enumerate() {
                let number = gtk::Label::builder().label((i + 1).to_string()).css_classes(["step"]).build();
                number.set_valign(gtk::Align::Start);
                let line = widgets::row(8);
                line.append(&number);
                line.append(&widgets::paragraph(step, &["t-ui"]));
                f.steps.append(&line);
            }
        }
        self.stack.set_visible_child_name("form");
        self.update_back();
        f.name.grab_focus();
    }

    /// Cere o parolă nouă pentru un cont existent. `refused`: cea veche nu mai merge.
    pub fn show_update(&self, account: &Account, refused: bool) {
        self.updating.replace(Some(account.clone()));
        self.show_form(account.settings.provider);
        let f = &self.form;
        let name = &account.settings.name;
        self.title.set_text(&if refused { trf!("Actualizează {name}", name = name) } else { trf!("Schimbă parola, {name}", name = name) });
        f.identity.set_visible(false);
        f.servers.set_visible(false);
        if refused {
            self.show_alert(
                &trf!("{name} nu mai acceptă parola", name = name),
                &trf!("Scrie o parolă nouă pentru {email}.", email = account.settings.email),
            );
        }
        widgets::set_bad(&f.password, false);
        f.password.grab_focus();
    }

    fn show_alert(&self, title: &str, text: &str) {
        self.form.alert_title.set_text(title);
        self.form.alert_text.set_text(text);
        self.form.alert.set_visible(true);
        widgets::set_bad(&self.form.password, true);
        widgets::say(&self.window, &format!("{title}\n{text}"));
    }

    fn submit(&self) {
        let f = &self.form;
        let password = f.password.text().to_string();
        let provider = self.provider.get();
        let action = match &*self.updating.borrow() {
            Some(account) => Action::UpdatePassword { account: account.id, password: password.clone() },
            None => match f.read(provider) {
                Ok(settings) => Action::Connect { settings, password: password.clone() },
                Err(field) => {
                    widgets::set_bad(&field, true);
                    field.grab_focus();
                    return;
                }
            },
        };
        if password.is_empty() {
            widgets::set_bad(&f.password, true);
            f.password.grab_focus();
            return;
        }
        self.show_checking();
        (self.on_action)(action);
    }

    fn show_checking(&self) {
        self.waiting.set(true);
        let r = &self.result;
        widgets::remove_children(r);
        let name = match self.provider.get() {
            Provider::Other => self.form.imap.0.text().to_string(),
            known => known.label().to_owned(),
        };
        let bar = gtk::ProgressBar::builder().css_classes(["thin"]).pulse_step(0.06).build();
        bar.set_width_request(240);
        bar.set_halign(gtk::Align::Center);
        glib::timeout_add_local(
            std::time::Duration::from_millis(60),
            glib::clone!(
                #[weak]
                bar,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    if bar.parent().is_none() {
                        return glib::ControlFlow::Break;
                    }
                    bar.pulse();
                    glib::ControlFlow::Continue
                }
            ),
        );
        r.append(&bar);
        r.append(&centered(tr!("Verificăm contul"), &["t-subject"]));
        r.append(&centered(
            &trf!("Ne conectăm la {name}. Durează câteva secunde.", name = name),
            &["t-body", "ink-2"],
        ));
        self.stack.set_visible_child_name("result");
        self.update_back();
    }

    pub fn show_error(self: &Rc<Self>, error: &MailError) {
        self.waiting.set(false);
        let provider = self.provider.get();
        let name = provider.label();
        if *error == MailError::Auth {
            self.stack.set_visible_child_name("form");
            self.update_back();
            if provider == Provider::Other {
                self.show_alert(tr!("Serverul nu a acceptat parola"), tr!("Verifică adresa și parola."));
            } else {
                self.show_alert(
                    &trf!("{name} nu a acceptat parola", name = name),
                    tr!("Verifică dacă ai copiat parola de aplicație, nu parola obișnuită."),
                );
            }
            self.form.password.grab_focus();
            return;
        }
        let online = gtk::gio::NetworkMonitor::default().is_network_available();
        let (icon, title, text) = match error {
            MailError::Network if !online => (
                "cloud-off",
                tr!("Nu ești conectat la internet"),
                tr!("Datele tale rămân completate. Continuă după ce revine conexiunea.").to_owned(),
            ),
            MailError::Network => {
                let host = provider.imap().map_or_else(|| self.form.imap.0.text().to_string(), |s| s.host.to_owned());
                (
                    "triangle-alert",
                    tr!("Nu găsim serverul"),
                    trf!("{host} nu răspunde. Verifică adresa și portul sau încearcă peste câteva minute.", host = host),
                )
            }
            MailError::Duplicate => ("triangle-alert", tr!("Contul există deja"), error.to_string()),
            _ => ("triangle-alert", tr!("Contul nu s-a putut conecta"), error.to_string()),
        };
        let r = &self.result;
        widgets::remove_children(r);
        r.append(&medal(icon, "danger"));
        r.append(&centered(title, &["t-subject"]));
        r.append(&centered(&text, &["t-body", "ink-2"]));
        let again = widgets::button(tr!("Încearcă din nou"), None, "");
        again.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.submit()));
        let change = widgets::button(tr!("Schimbă datele"), None, "ghost");
        change.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.stack.set_visible_child_name("form");
                this.update_back();
            }
        ));
        let actions = widgets::row(8);
        actions.set_halign(gtk::Align::Center);
        actions.append(&again);
        actions.append(&change);
        r.append(&actions);
        self.stack.set_visible_child_name("result");
        self.update_back();
    }

    pub fn show_done(self: &Rc<Self>, account: &Account) {
        self.waiting.set(false);
        self.form.password.set_text("");
        self.title.set_text("");
        let r = &self.result;
        widgets::remove_children(r);
        r.append(&medal("check", "success"));
        r.append(&centered(tr!("Contul e gata"), &["t-subject"]));
        r.append(&centered(
            tr!("Alege o culoare, ca să-l recunoști în lista comună."),
            &["t-body", "ink-2"],
        ));
        let id = account.id;
        let swatches = swatches(account.color, glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |color| (this.on_action)(Action::SetColor { account: id, color })
        ));
        swatches.set_halign(gtk::Align::Center);
        r.append(&swatches);
        let more = widgets::button(tr!("Adaugă alt cont"), None, "");
        more.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.form.email.set_text("");
                this.show_welcome();
            }
        ));
        let open = widgets::button(tr!("Deschide inboxul"), None, "primary");
        open.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.close()));
        let actions = widgets::row(8);
        actions.set_halign(gtk::Align::Center);
        actions.append(&more);
        actions.append(&open);
        r.append(&actions);
        self.stack.set_visible_child_name("result");
        self.update_back();
        open.grab_focus();
    }
}
