//! Filtrele rapide combinabile: Necitite, Cu stea, Cu atașamente, Cont, Expeditor, Dată.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::glass::{Glass, Optics};
use super::{date, widgets};
use crate::i18n;
use crate::model::{Account, Filter};

type Senders = dyn Fn(&str) -> Vec<(String, String)>;

/// Numele din meniu, cel de pe filtru și de câte zile e vorba. Se citesc cu `i18n::of`.
const PERIODS: [(&str, &str, i32); 3] = [
    (mark!("Azi"), mark!("azi"), 0),
    (
        mark!("Ultimele 7 zile"),
        // traducere: tot ultimele 7 zile, după „Dată: ”
        mark!("7 zile"),
        6,
    ),
    (
        mark!("Ultimele 30 de zile"),
        // traducere: tot ultimele 30 de zile, după „Dată: ”
        mark!("30 de zile"),
        29,
    ),
];

#[derive(Clone, PartialEq)]
enum Period {
    Recent(usize),
    Range(glib::DateTime, glib::DateTime),
}

pub struct Filters {
    pub widget: adw::WrapBox,
    unread: gtk::ToggleButton,
    starred: gtk::ToggleButton,
    attachments: gtk::ToggleButton,
    account: Drop,
    sender: Drop,
    period: Drop,
    accounts: RefCell<Vec<Account>>,
    chosen_accounts: RefCell<Vec<i64>>,
    /// Nume afișat și adresă.
    chosen_sender: RefCell<Option<(String, String)>>,
    chosen_period: RefCell<Option<Period>>,
    /// Schimbările făcute din cod nu trebuie să reîncarce lista de mai multe ori.
    muted: Cell<bool>,
    changed: Box<dyn Fn()>,
    senders: Box<Senders>,
}

/// O etichetă care deschide un meniu; cu valoare aleasă, clicul o șterge.
struct Drop {
    button: gtk::Button,
    label: gtk::Label,
    icon: gtk::Image,
    popover: gtk::Popover,
    content: gtk::Box,
    name: &'static str,
}

/// Un filtru pe bucata lui de sticlă, care apare și dispare odată cu el.
fn on_glass(button: &impl IsA<gtk::Widget>) -> Glass {
    let glass = Glass::new(Optics::BUTTON, button);
    button.bind_property("visible", &glass, "visible").sync_create().build();
    glass
}

impl Drop {
    fn new(name: &'static str) -> Self {
        let label = widgets::label(name, &["t-ui"]);
        label.set_max_width_chars(26);
        let icon = widgets::icon("chevron-down", 12);
        let row = widgets::row(6);
        row.append(&label);
        row.append(&icon);
        let button = gtk::Button::builder().child(&row).css_classes(["rm", "chip"]).build();
        let content = widgets::menu();
        content.set_width_request(212);
        let popover = widgets::popover(&button, &content);
        popover.connect_visible_notify(glib::clone!(
            #[weak]
            button,
            move |popover| {
                if popover.is_visible() {
                    button.add_css_class("open");
                } else {
                    button.remove_css_class("open");
                }
            }
        ));
        Self { button, label, icon, popover, content, name }
    }

    fn show(&self, value: Option<&str>) {
        match value {
            Some(value) => {
                // traducere: numele unui filtru și ce s-a ales la el, ca „Cont: Personal”
                self.label.set_text(&trf!("{name}: {value}", name = self.name, value = value));
                self.button.add_css_class("on");
            }
            None => {
                self.label.set_text(self.name);
                self.button.remove_css_class("on");
            }
        }
        let icon = if value.is_some() { "rm-x-symbolic" } else { "rm-chevron-down-symbolic" };
        self.icon.set_icon_name(Some(icon));
        self.button.set_tooltip_text(value.map(|_| tr!("Scoate filtrul")));
    }
}

impl Filters {
    pub fn new(
        changed: impl Fn() + 'static,
        senders: impl Fn(&str) -> Vec<(String, String)> + 'static,
    ) -> Rc<Self> {
        let toggle = |text: &str| {
            let button = gtk::ToggleButton::builder()
                .child(&widgets::label(text, &["t-ui"]))
                .css_classes(["rm", "chip"])
                .build();
            // Un ToggleButton nu își ia numele din ce e în el.
            button.update_property(&[gtk::accessible::Property::Label(text)]);
            button
        };
        let widget = adw::WrapBox::builder()
            .child_spacing(6)
            .line_spacing(6)
            .margin_start(16)
            .margin_end(16)
            .margin_top(2)
            .margin_bottom(12)
            .build();
        let this = Rc::new(Self {
            widget,
            unread: toggle(tr!("Necitite")),
            starred: toggle(tr!("Cu stea")),
            attachments: toggle(tr!("Cu atașamente")),
            account: Drop::new(tr!("Cont")),
            sender: Drop::new(tr!("Expeditor")),
            period: Drop::new(tr!("Dată")),
            accounts: RefCell::default(),
            chosen_accounts: RefCell::default(),
            chosen_sender: RefCell::default(),
            chosen_period: RefCell::default(),
            muted: Cell::default(),
            changed: Box::new(changed),
            senders: Box::new(senders),
        });
        for button in [&this.unread, &this.starred, &this.attachments] {
            this.widget.append(&on_glass(button));
            button.connect_toggled(glib::clone!(
                #[weak]
                this,
                move |_| this.notify()
            ));
        }
        for drop in [&this.account, &this.sender, &this.period] {
            this.widget.append(&on_glass(&drop.button));
        }
        this.account.button.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                if this.chosen_accounts.take().is_empty() {
                    this.open_accounts();
                } else {
                    this.notify();
                }
            }
        ));
        this.sender.button.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                if this.chosen_sender.take().is_none() {
                    this.open_senders();
                } else {
                    this.notify();
                }
            }
        ));
        this.period.button.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                if this.chosen_period.take().is_none() {
                    this.open_periods();
                } else {
                    this.notify();
                }
            }
        ));
        this
    }

    fn notify(&self) {
        let chosen = self.chosen_accounts.borrow();
        let accounts = self.accounts.borrow();
        let value = match chosen.as_slice() {
            [] => None,
            [one] => accounts.iter().find(|a| a.id == *one).map(|a| a.settings.name.clone()),
            // traducere: câte conturi sunt alese din câte sunt
            many => Some(trf!("{chosen} din {all}", chosen = many.len(), all = accounts.len())),
        };
        self.account.show(value.as_deref());
        let sender = self.chosen_sender.borrow();
        self.sender.show(sender.as_ref().map(|(name, _)| name.as_str()));
        let period = self.chosen_period.borrow().as_ref().map(|p| match p {
            Period::Recent(i) => i18n::of(PERIODS[*i].1).to_owned(),
            Period::Range(from, to) => date::range(from, to),
        });
        self.period.show(period.as_deref());
        drop((chosen, accounts, sender));
        if !self.muted.get() {
            (self.changed)();
        }
    }

    pub fn set_accounts(&self, accounts: Vec<Account>) {
        self.chosen_accounts
            .borrow_mut()
            .retain(|id| accounts.iter().any(|a| a.id == *id));
        self.accounts.replace(accounts);
        self.muted.set(true);
        self.notify();
        self.muted.set(false);
    }

    /// Filtrul pe cont are sens doar când lista amestecă mai multe conturi.
    pub fn allow_accounts(&self, allowed: bool) {
        self.account.button.set_visible(allowed && self.accounts.borrow().len() > 1);
        if !allowed {
            self.chosen_accounts.borrow_mut().clear();
            self.account.show(None);
        }
    }

    /// În Trimise expeditorul e mereu același.
    pub fn allow_sender(&self, allowed: bool) {
        self.sender.button.set_visible(allowed);
        if !allowed {
            self.chosen_sender.take();
            self.sender.show(None);
        }
    }

    pub fn allow_starred(&self, allowed: bool) {
        self.starred.set_visible(allowed);
        if !allowed {
            self.muted.set(true);
            self.starred.set_active(false);
            self.muted.set(false);
        }
    }

    pub fn clear(&self) {
        self.muted.set(true);
        for button in [&self.unread, &self.starred, &self.attachments] {
            button.set_active(false);
        }
        self.chosen_accounts.borrow_mut().clear();
        self.chosen_sender.take();
        self.chosen_period.take();
        self.muted.set(false);
        self.notify();
    }

    pub fn is_active(&self) -> bool {
        let f = self.filter();
        f.unread || f.starred || f.attachments || !f.accounts.is_empty()
            || f.sender.is_some() || f.since.is_some() || f.until.is_some()
    }

    pub fn filter(&self) -> Filter {
        let (since, until) = match &*self.chosen_period.borrow() {
            None => (None, None),
            Some(Period::Recent(i)) => {
                (date::now().and_then(|now| date::midnight(&now, PERIODS[*i].2)), None)
            }
            Some(Period::Range(from, to)) => {
                (Some(from.to_unix()), to.add_days(1).ok().map(|d| d.to_unix()))
            }
        };
        Filter {
            accounts: self.chosen_accounts.borrow().clone(),
            unread: self.unread.is_active(),
            starred: self.starred.is_active(),
            attachments: self.attachments.is_active(),
            sender: self.chosen_sender.borrow().as_ref().map(|(_, address)| address.clone()),
            since,
            until,
            ..Default::default()
        }
    }

    // --- meniuri ---

    fn open_accounts(self: &Rc<Self>) {
        let menu = &self.account.content;
        widgets::remove_children(menu);
        for account in self.accounts.borrow().iter() {
            let check = widgets::icon("check", 14);
            let row = widgets::row(8);
            row.append(&check);
            row.append(&widgets::dot(account.color));
            row.append(&widgets::label(&account.settings.name, &["t-ui"]));
            let item = widgets::menu_item(&row);
            item.set_accessible_role(gtk::AccessibleRole::Checkbox);
            let show = move |item: &gtk::Button, on: bool| {
                check.set_opacity(if on { 1.0 } else { 0.0 });
                item.update_state(&[gtk::accessible::State::Checked(if on { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False })]);
            };
            show(&item, false);
            let id = account.id;
            item.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |item| {
                    {
                        let mut chosen = this.chosen_accounts.borrow_mut();
                        let had = chosen.len();
                        chosen.retain(|c| *c != id);
                        let added = chosen.len() == had;
                        if added {
                            chosen.push(id);
                        }
                        show(item, added);
                    }
                    this.notify();
                }
            ));
            menu.append(&item);
        }
        self.account.popover.popup();
    }

    fn open_senders(self: &Rc<Self>) {
        let menu = &self.sender.content;
        widgets::remove_children(menu);
        menu.set_spacing(4);
        let search = widgets::search_field(tr!("Nume sau adresă"));
        search.set_width_request(240);
        let results = widgets::menu();
        let fill = glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            results,
            move |text: &str| {
                widgets::remove_children(&results);
                let found = (this.senders)(text);
                if found.is_empty() {
                    let none = widgets::label(tr!("Niciun expeditor găsit"), &["t-ui", "ink-3"]);
                    none.set_margin_start(8);
                    none.set_margin_top(6);
                    none.set_margin_bottom(6);
                    results.append(&none);
                }
                for (name, address) in found {
                    let name = if name.is_empty() { address.clone() } else { name };
                    let row = widgets::row(8);
                    row.append(&widgets::icon("user", 16));
                    let label = widgets::label(&name, &["t-ui"]);
                    label.set_max_width_chars(28);
                    row.append(&label);
                    let item = widgets::menu_item(&row);
                    item.set_tooltip_text(Some(&address));
                    item.connect_clicked(glib::clone!(
                        #[weak]
                        this,
                        move |_| {
                            this.chosen_sender.replace(Some((name.clone(), address.clone())));
                            this.sender.popover.popdown();
                            this.notify();
                        }
                    ));
                    results.append(&item);
                }
            }
        );
        fill("");
        search.connect_changed(move |entry| fill(&entry.text()));
        menu.append(&search);
        menu.append(&results);
        self.sender.popover.popup();
        search.grab_focus();
    }

    fn open_periods(self: &Rc<Self>) {
        let menu = &self.period.content;
        widgets::remove_children(menu);
        for (i, (title, ..)) in PERIODS.iter().enumerate() {
            let item = widgets::menu_item(&widgets::label(i18n::of(title), &["t-ui"]));
            item.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| this.choose_period(Period::Recent(i))
            ));
            menu.append(&item);
        }
        let line = gtk::Separator::new(gtk::Orientation::Horizontal);
        line.add_css_class("menu-line");
        menu.append(&line);
        let item = widgets::menu_item(&widgets::label(tr!("Interval ales…"), &["t-ui"]));
        item.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.show_range()
        ));
        menu.append(&item);
        self.period.popover.popup();
    }

    fn choose_period(&self, period: Period) {
        self.chosen_period.replace(Some(period));
        self.period.popover.popdown();
        self.notify();
    }

    fn show_range(self: &Rc<Self>) {
        let menu = &self.period.content;
        widgets::remove_children(menu);
        let panel = widgets::column(12);
        panel.set_margin_start(8);
        panel.set_margin_end(8);
        panel.set_margin_top(8);
        panel.set_margin_bottom(8);
        panel.append(&widgets::label(tr!("Interval ales"), &["t-sender"]));

        let fields = widgets::row(8);
        let day = |title: &str, value: String| {
            // traducere: cum se scrie o dată, cu aceleași semne ca în {d}.{m}.{y}: ziua, luna, anul
            let entry = widgets::field(tr!("zz.ll.aaaa"));
            entry.set_width_chars(10);
            entry.set_max_width_chars(10);
            entry.set_text(&value);
            let column = widgets::column(4);
            let label = widgets::label(title, &["t-meta", "ink-2"]);
            label.set_mnemonic_widget(Some(&entry));
            column.append(&label);
            column.append(&entry);
            fields.append(&column);
            entry
        };
        let now = date::now();
        let start = now.as_ref().and_then(|n| n.add_days(1 - n.day_of_month()).ok());
        let from = day(tr!("interval" => "De la"), start.as_ref().map(date::numeric).unwrap_or_default());
        let to = day(tr!("Până la"), now.as_ref().map(date::numeric).unwrap_or_default());
        panel.append(&fields);

        let actions = widgets::row(4);
        actions.set_halign(gtk::Align::End);
        let cancel = widgets::button(tr!("Renunță"), None, "ghost");
        cancel.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.period.popover.popdown()
        ));
        let apply = widgets::button(tr!("Aplică"), None, "");
        apply.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            from,
            #[weak]
            to,
            move |_| {
                let days = [&from, &to].map(|entry| {
                    let day = date::parse_day(&entry.text());
                    widgets::set_bad(entry, day.is_none());
                    day
                });
                if let [Some(a), Some(b)] = days {
                    let (a, b) = if a.to_unix() <= b.to_unix() { (a, b) } else { (b, a) };
                    this.choose_period(Period::Range(a, b));
                }
            }
        ));
        for entry in [&from, &to] {
            entry.connect_activate(glib::clone!(
                #[weak]
                apply,
                move |_| apply.emit_clicked()
            ));
        }
        actions.append(&cancel);
        actions.append(&apply);
        panel.append(&actions);
        menu.append(&panel);
    }
}
