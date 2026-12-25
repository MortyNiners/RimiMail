//! Bara laterală: dosarele comune, apoi câte o secțiune pentru fiecare cont.
//! Cu un singur cont, totul stă într-o singură secțiune.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib, graphene};

use super::drag::Dragged;
use super::folder_menu::Spot;
use super::logo::Logo;
use super::bubble::Glider;
use super::motion::{self, Counter, Icon};
use super::widgets;
use crate::engine::State;
use crate::model::{Account, Folder, Role};
use crate::provider::Provider;
use crate::{text, update};

/// Câte dosare proprii se văd fără „Alte dosare”.
const FEW_FOLDERS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Dosarele cu acest rol din toate conturile.
    Common(Role),
    Starred,
    /// Mesajele amânate, din toate dosarele.
    Snoozed,
    /// Ciornele de pe acest calculator.
    Drafts,
    /// Inboxul unui cont; se vede și înainte de prima sincronizare.
    Inbox(i64),
    Folder(i64),
}

/// Mesajele trase cu mouse-ul peste un dosar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drop {
    /// Doar trec pe deasupra: le poate primi?
    Over,
    Here,
}

/// Cât stă mouse-ul cu mesaje trase pe o secțiune strânsă până se desface.
const SPRING: std::time::Duration = std::time::Duration::from_millis(600);

/// Numele unui dosar pentru oameni, oricum s-ar numi pe server.
pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::Inbox => tr!("Inbox"),
        Role::Archive => tr!("Arhivă"),
        Role::Sent => tr!("Trimise"),
        Role::Drafts => tr!("Ciorne pe server"),
        Role::Junk => tr!("Spam"),
        Role::Trash => tr!("Coș"),
        Role::Other => tr!("Alt dosar"),
    }
}

pub fn role_icon(role: Role) -> &'static str {
    match role {
        Role::Inbox => "inbox",
        Role::Archive => "archive",
        Role::Sent => "send",
        Role::Drafts => "file-text",
        Role::Junk => "shield-alert",
        Role::Trash => "trash-2",
        Role::Other => "folder",
    }
}

/// Numele dosarului în secțiunea contului său.
pub fn folder_name(folder: &Folder, accounts: &[Account]) -> String {
    let gmail = accounts.iter().any(|a| a.id == folder.account_id && a.settings.provider == Provider::Gmail);
    match folder.role {
        Role::Other => text::header_line(&folder.title, 200),
        // La Gmail aici stă și ce e în Inbox.
        Role::Archive if gmail => tr!("Toate mesajele").to_owned(),
        role => role_name(role).to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    view: View,
    icon: &'static str,
    title: String,
}

/// Ce se vede în bară, fără numere: se reface doar când se schimbă asta.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    /// Contul: id, culoare, adresă. Lipsește la „Toate conturile”.
    account: Option<(i64, u8, String)>,
    title: String,
    items: Vec<Item>,
    /// Dosarele de sub „Alte dosare”.
    others: Vec<Item>,
}

/// `snoozed`: e ceva amânat, sau tocmai se privește lista lor.
fn layout(accounts: &[Account], folders: &[Folder], selected: View, snoozed: bool) -> Vec<Section> {
    let common = |view, icon, title: &str| Item { view, icon, title: title.to_owned() };
    let starred = common(View::Starred, "star", tr!("Cu stea"));
    let drafts = common(View::Drafts, "file-text", tr!("Ciorne"));
    let mut mine = vec![starred, drafts];
    if snoozed || selected == View::Snoozed {
        mine.insert(1, common(View::Snoozed, "clock", tr!("Amânate")));
    }
    let mut sections = Vec::new();
    if accounts.len() != 1 {
        let mut items = vec![common(View::Common(Role::Inbox), "inbox", tr!("Inbox"))];
        items.extend(mine.iter().cloned());
        for role in [Role::Sent, Role::Archive, Role::Junk, Role::Trash] {
            if folders.iter().any(|f| f.role == role) {
                items.push(common(View::Common(role), role_icon(role), role_name(role)));
            }
        }
        sections.push(Section { account: None, title: tr!("Toate conturile").into(), items, others: Vec::new() });
    }
    for account in accounts {
        let own = |role: Role| folders.iter().filter(move |f| f.account_id == account.id && f.role == role);
        let item = |f: &Folder| Item { view: View::Folder(f.id), icon: role_icon(f.role), title: folder_name(f, accounts) };
        let mut items = vec![common(View::Inbox(account.id), "inbox", tr!("Inbox"))];
        if accounts.len() == 1 {
            items.extend(mine.iter().cloned());
        }
        for role in [Role::Sent, Role::Archive, Role::Junk, Role::Trash] {
            items.extend(own(role).map(item));
        }
        // Cele mai multe servere au acest dosar gol, fiindcă ciornele de aici rămân locale.
        items.extend(own(Role::Drafts).filter(|f| f.total > 0 || selected == View::Folder(f.id)).map(item));
        let mut others: Vec<Item> = own(Role::Other).map(item).collect();
        if others.len() <= FEW_FOLDERS {
            items.append(&mut others);
        }
        sections.push(Section {
            account: Some((account.id, account.color, account.settings.email.clone())),
            title: account.settings.name.clone(),
            items,
            others,
        });
    }
    sections
}

/// Elementul care rămâne ales după ce s-au schimbat conturile sau dosarele.
/// `alone`: înainte era un singur cont, deci Inboxul lui era tot Inboxul.
fn settle(view: View, accounts: &[Account], folders: &[Folder], alone: bool) -> View {
    let only = match accounts {
        [one] => Some(one.id),
        _ => None,
    };
    let home = only.map_or(View::Common(Role::Inbox), View::Inbox);
    match (view, only) {
        (View::Starred | View::Snoozed | View::Drafts, _) => view,
        (View::Common(Role::Inbox), _) => home,
        (View::Common(role), Some(_)) => folders.iter().find(|f| f.role == role).map_or(home, |f| View::Folder(f.id)),
        (View::Common(role), None) if folders.iter().any(|f| f.role == role) => view,
        (View::Inbox(_), None) if alone => home,
        (View::Inbox(id), _) if accounts.iter().any(|a| a.id == id) => view,
        (View::Folder(id), _) if folders.iter().any(|f| f.id == id) => view,
        _ => home,
    }
}

/// Dosarele de pe server din care vine lista unui element.
pub fn sources(view: View, folders: &[Folder]) -> impl Iterator<Item = &Folder> {
    folders.iter().filter(move |f| match view {
        View::Common(role) => f.role == role,
        View::Inbox(account) => f.role == Role::Inbox && f.account_id == account,
        View::Folder(id) => f.id == id,
        View::Starred | View::Snoozed | View::Drafts => false,
    })
}

/// Ce se numără doar pe acest calculator.
#[derive(Debug, Clone, Copy, Default)]
struct Own {
    drafts: u32,
    snoozed: u32,
}

/// Numărul din dreapta, dacă înseamnă mesaje necitite, și explicația lui.
fn count(view: View, folders: &[Folder], own: Own) -> (u32, bool, String) {
    match view {
        View::Drafts => return (own.drafts, false, String::new()),
        View::Snoozed => return (own.snoozed, false, String::new()),
        _ => {}
    }
    let (mut unread, mut total, mut role, mut synced) = (0, 0, None, false);
    for f in sources(view, folders) {
        unread += f.unread;
        total += f.total;
        role = Some(f.role);
        synced |= f.synced;
    }
    let tooltip = match unread {
        _ if total == 0 && !synced => String::new(),
        0 => text::messages(total as usize),
        _ => trn!(
            unread as usize,
            "1 necitit din {total}", "{n} necitite din {total}", "{n} necitite din {total}",
            total = text::number(total as usize),
        ),
    };
    match role {
        Some(Role::Inbox | Role::Junk | Role::Other) => (unread, unread > 0, tooltip),
        Some(Role::Drafts) => (total, false, tooltip),
        _ => (0, false, tooltip),
    }
}

/// Un rând construit.
struct Shown {
    view: View,
    title: String,
    button: gtk::ToggleButton,
    count: Counter,
}

/// Rândul „Alte dosare” al unui cont.
struct Others {
    views: Vec<View>,
    list: gtk::Revealer,
    count: Counter,
}

type OnFold = dyn Fn(&BTreeSet<i64>, &BTreeSet<i64>);
/// Clic dreapta: pe ce, widgetul de care se leagă meniul și locul din el.
type OnMenu = dyn Fn(Spot, &gtk::Widget, (f64, f64));

pub struct Sidebar {
    pub widget: gtk::Box,
    pub hide: gtk::Button,
    pub settings: gtk::Button,
    sections: gtk::Box,
    glider: Glider,
    status_icon: gtk::Image,
    status: gtk::Label,
    update: gtk::Button,
    shown: RefCell<Vec<Section>>,
    items: RefCell<Vec<Shown>>,
    others: RefCell<Vec<Others>>,
    /// Ultimele numere, pentru rândurile refăcute sau strânse.
    folders: RefCell<Vec<Folder>>,
    own: Cell<Own>,
    states: RefCell<HashMap<i64, State>>,
    /// Titlurile conturilor, pe care se poate ajunge cu Tab.
    heads: RefCell<Vec<(i64, gtk::Button)>>,
    /// Starea fiecărui cont, lângă numele lui.
    notes: RefCell<HashMap<i64, gtk::Box>>,
    collapsed: RefCell<BTreeSet<i64>>,
    expanded: RefCell<BTreeSet<i64>>,
    selected: Cell<View>,
    /// Clicul de acum a ales deja elementul; altfel l-ar deschide de două ori.
    switched: Cell<bool>,
    on_select: Box<dyn Fn(View)>,
    on_fix: Box<dyn Fn(i64)>,
    on_fold: Box<OnFold>,
    on_drop: Box<dyn Fn(View, Drop) -> bool>,
    on_menu: Box<OnMenu>,
}

impl Sidebar {
    pub fn new(
        on_select: impl Fn(View) + 'static,
        on_fix: impl Fn(i64) + 'static,
        on_fold: impl Fn(&BTreeSet<i64>, &BTreeSet<i64>) + 'static,
        on_drop: impl Fn(View, Drop) -> bool + 'static,
        on_menu: impl Fn(Spot, &gtk::Widget, (f64, f64)) + 'static,
    ) -> Rc<Self> {
        let hide = widgets::icon_button("panel-left", tr!("Ascunde bara laterală"));
        hide.set_visible(false);
        let bar = widgets::row(8);
        bar.append(&Logo::new(24));
        bar.append(&widgets::spacer());
        bar.append(&hide);

        let compose = widgets::button(tr!("Mesaj nou"), Some("square-pen"), "tint");
        compose.add_css_class("tall");
        compose.set_tooltip_text(Some(&format!("{} (Ctrl+N)", tr!("Mesaj nou"))));
        compose.set_action_name(Some("win.compose"));
        compose.set_margin_start(12);
        compose.set_margin_end(12);
        compose.set_margin_bottom(12);

        let sections = widgets::column(0);
        sections.set_margin_start(8);
        sections.set_margin_end(8);
        sections.set_margin_top(4);
        sections.set_margin_bottom(12);
        let glider = Glider::new(&sections);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&glider)
            .build();

        let update = widgets::link("", "t-meta");
        update.set_visible(false);
        update.set_halign(gtk::Align::Start);
        update.set_margin_start(16);
        update.set_margin_end(16);
        update.set_margin_top(8);
        update.connect_clicked(|button| widgets::open_link(button, update::PAGE));

        let status_icon = widgets::icon("check", 14);
        let status = widgets::label("", &["t-meta"]);
        status.set_hexpand(true);
        let settings = widgets::icon_button("settings", tr!("Setări"));
        let foot = widgets::row(6);
        foot.set_margin_start(16);
        foot.set_margin_end(8);
        foot.set_margin_top(8);
        foot.set_margin_bottom(8);
        foot.append(&status_icon);
        foot.append(&status);
        foot.append(&settings);

        let widget = widgets::column(0);
        widget.add_css_class("side-glass");
        widget.append(&widgets::toolbar(&bar, 14, 8));
        widget.append(&compose);
        widget.append(&scroller);
        widget.append(&update);
        widget.append(&foot);
        Rc::new(Self {
            widget,
            hide,
            settings,
            sections,
            glider,
            status_icon,
            status,
            update,
            shown: RefCell::default(),
            items: RefCell::default(),
            others: RefCell::default(),
            folders: RefCell::default(),
            own: Cell::default(),
            states: RefCell::default(),
            heads: RefCell::default(),
            notes: RefCell::default(),
            collapsed: RefCell::default(),
            expanded: RefCell::default(),
            selected: Cell::new(View::Common(Role::Inbox)),
            switched: Cell::default(),
            on_select: Box::new(on_select),
            on_fix: Box::new(on_fix),
            on_fold: Box::new(on_fold),
            on_drop: Box::new(on_drop),
            on_menu: Box::new(on_menu),
        })
    }

    /// Ce era strâns și desfăcut la ultima folosire. Se cheamă înainte de `update`.
    pub fn set_folds(&self, collapsed: &[i64], expanded: &[i64]) {
        self.collapsed.replace(collapsed.iter().copied().collect());
        self.expanded.replace(expanded.iter().copied().collect());
    }

    pub fn selected(&self) -> View {
        self.selected.get()
    }

    pub fn select(&self, view: View) {
        let button = self.items.borrow().iter().find(|i| i.view == view).map(|i| i.button.clone());
        if let Some(button) = button {
            button.set_active(true);
            self.switched.set(false);
        }
    }

    /// Duce focusul pe dosarul ales.
    pub fn focus(&self) -> bool {
        let chosen = self.items.borrow().iter().find(|i| i.view == self.selected.get()).map(|i| i.button.clone());
        chosen.is_some_and(|button| button.is_mapped() && button.grab_focus()) || self.widget.child_focus(gtk::DirectionType::TabForward)
    }

    /// Al câtelea element care se vede, pentru Ctrl+1…9. Întoarce false dacă nu există.
    pub fn select_nth(&self, n: usize) -> bool {
        // Nu `is_mapped`: pe îngust toată bara e ascunsă, dar elementele ei rămân aceleași.
        let folded = |button: &gtk::ToggleButton| {
            let mut parent = button.parent();
            while let Some(widget) = parent.filter(|w| w != self.sections.upcast_ref::<gtk::Widget>()) {
                let closed = widget.downcast_ref::<gtk::Revealer>().is_some_and(|r| !r.reveals_child());
                if closed || !widget.get_visible() {
                    return true;
                }
                parent = widget.parent();
            }
            false
        };
        let view = self.items.borrow().iter().filter(|i| !folded(&i.button)).nth(n).map(|i| i.view);
        if let Some(view) = view {
            self.select(view);
        }
        view.is_some()
    }

    /// Inboxul tuturor conturilor sau al singurului cont.
    pub fn select_home(&self) {
        let home = self.items.borrow().first().map(|i| i.view);
        if let Some(home) = home {
            self.select(home);
        }
    }

    /// Arată dosarele și numerele de acum. Întoarce true dacă elementul ales a dispărut și s-a
    /// ales altul; atunci lista trebuie reîncărcată.
    pub fn update(self: &Rc<Self>, accounts: &[Account], folders: &[Folder], drafts: u32, snoozed: u32) -> bool {
        let before = self.selected.get();
        let alone = self.shown.borrow().len() == 1 && self.shown.borrow()[0].account.is_some();
        let view = settle(before, accounts, folders, alone);
        self.selected.set(view);
        let sections = layout(accounts, folders, view, snoozed > 0);
        self.folders.replace(folders.to_vec());
        self.own.set(Own { drafts, snoozed });
        if *self.shown.borrow() != sections {
            self.build(&sections);
            self.shown.replace(sections);
            self.show_notes();
        }
        self.show_counts();
        view != before
    }

    fn build(self: &Rc<Self>, sections: &[Section]) {
        let focused = self.items.borrow().iter().find(|i| i.button.has_focus()).map(|i| i.view);
        widgets::remove_children(&self.sections);
        self.items.borrow_mut().clear();
        self.others.borrow_mut().clear();
        self.heads.borrow_mut().clear();
        self.notes.borrow_mut().clear();
        for section in sections {
            self.sections.append(&self.section(section, sections.len() == 1));
        }
        let again = focused.and_then(|view| self.items.borrow().iter().find(|i| i.view == view).map(|i| i.button.clone()));
        if let Some(button) = again {
            button.grab_focus();
        }
    }

    fn section(self: &Rc<Self>, section: &Section, only: bool) -> gtk::Box {
        let widget = widgets::column(widgets::ITEM_GAP);
        widget.add_css_class("side-section");
        let items = widgets::column(widgets::ITEM_GAP);
        for item in &section.items {
            items.append(&self.item(item));
        }
        let Some((id, color, email)) = &section.account else {
            let title = widgets::label(&section.title, &["t-section", "ink-3"]);
            title.set_margin_start(8);
            title.set_margin_top(5);
            title.set_margin_bottom(5);
            widget.append(&title);
            widget.append(&items);
            return widget;
        };
        let id = *id;
        if !section.others.is_empty() {
            self.add_others(id, &section.others, &items);
        }

        let name = widgets::row(6);
        name.append(&widgets::dot(*color));
        name.append(&widgets::label(&section.title, &["t-section"]));
        let head = widgets::row(4);
        let mut folded = None;
        if only {
            // Fără alte secțiuni nu are rost să se strângă.
            name.add_css_class("section-name");
            name.set_tooltip_text(Some(email));
            head.append(&name);
        } else {
            name.append(&widgets::icon("chevron-right", 12));
            let title = gtk::Button::builder().child(&name).css_classes(["rm", "section-title"]).tooltip_text(email).build();
            let open = !self.collapsed.borrow().contains(&id);
            let items = motion::fold(&items, open);
            set_open(&title, &items, open);
            title.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, #[weak] items, move |title| {
                let open = !items.reveals_child();
                set_open(title, &items, open);
                let mut collapsed = this.collapsed.borrow_mut();
                if open { collapsed.remove(&id) } else { collapsed.insert(id) };
                drop(collapsed);
                this.folded();
            }));
            spring_open(&title, &items);
            head.append(&title);
            self.heads.borrow_mut().push((id, title));
            folded = Some(items);
        }
        let note = widgets::row(0);
        note.set_halign(gtk::Align::End);
        note.set_hexpand(true);
        head.append(&note);
        self.connect_menu(&head, Spot::Account(id));
        self.notes.borrow_mut().insert(id, note);
        widget.append(&head);
        match folded {
            Some(folded) => widget.append(&folded),
            None => widget.append(&items),
        }
        widget
    }

    fn add_others(self: &Rc<Self>, id: i64, others: &[Item], items: &gtk::Box) {
        let list = widgets::column(widgets::ITEM_GAP);
        for item in others {
            list.append(&self.item(item));
        }
        let list = motion::fold(&list, false);
        let (line, count) = line(&Icon::new("chevron-right", 16), tr!("Alte dosare"));
        let title = gtk::Button::builder().child(&line).css_classes(["rm", "side-item", "side-more"]).build();
        let selected = self.selected.get();
        let views: Vec<View> = others.iter().map(|item| item.view).collect();
        // Dosarul ales nu se ascunde, chiar dacă între timp s-au adunat mai multe.
        set_open(&title, &list, self.expanded.borrow().contains(&id) || views.contains(&selected));
        title.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, #[weak] list, move |title| {
            let open = !list.reveals_child();
            set_open(title, &list, open);
            let mut expanded = this.expanded.borrow_mut();
            if open { expanded.insert(id) } else { expanded.remove(&id) };
            drop(expanded);
            this.show_counts();
            this.folded();
        }));
        spring_open(&title, &list);
        items.append(&title);
        items.append(&list);
        self.others.borrow_mut().push(Others { views, list, count });
    }

    fn folded(&self) {
        (self.on_fold)(&self.collapsed.borrow(), &self.expanded.borrow());
    }

    fn item(self: &Rc<Self>, item: &Item) -> gtk::ToggleButton {
        let view = item.view;
        let icon = Icon::new(item.icon, 16);
        let (line, count) = line(&icon, &item.title);
        let button = gtk::ToggleButton::builder()
            .child(&line)
            .css_classes(["rm", "side-item"])
            .active(view == self.selected.get())
            .build();
        if let Some(first) = self.items.borrow().first() {
            button.set_group(Some(&first.button));
        }
        motion::lively(&button, &icon);
        button.connect_toggled(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |button| {
                if button.is_active() {
                    this.glider.choose(button);
                }
                if button.is_active() && this.selected.replace(view) != view {
                    this.switched.set(true);
                    (this.on_select)(view);
                }
            }
        ));
        // Pe ecran îngust, clicul pe elementul deja ales duce înapoi la listă.
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if !this.switched.replace(false) && this.selected.get() == view {
                    (this.on_select)(view);
                }
            }
        ));
        // Se luminează singur (:drop(active)) doar când chiar poate primi mesajele.
        let target = gtk::DropTarget::new(Dragged::static_type(), gdk::DragAction::MOVE);
        target.connect_accept(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] false, move |_, drop| {
            drop.formats().contains_type(Dragged::static_type()) && (this.on_drop)(view, Drop::Over)
        }));
        target.connect_drop(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] false, move |_, _, _, _| (this.on_drop)(view, Drop::Here)));
        button.add_controller(target);
        if button.is_active() {
            self.glider.choose(&button);
        }
        self.connect_menu(&button, Spot::View(view));
        self.items.borrow_mut().push(Shown { view, title: item.title.clone(), button: button.clone(), count });
        button
    }

    fn connect_menu(self: &Rc<Self>, widget: &impl IsA<gtk::Widget>, spot: Spot) {
        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        // La ridicarea butonului: altfel chiar ea ar putea închide meniul abia deschis.
        click.connect_released(glib::clone!(#[weak(rename_to = this)] self, move |gesture, _, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            this.open_menu(spot, gesture.widget().as_ref(), (x, y));
        }));
        widget.add_controller(click);
        // Cu degetul, o apăsare lungă.
        let long = gtk::GestureLongPress::builder().touch_only(true).build();
        long.connect_pressed(glib::clone!(#[weak(rename_to = this)] self, move |gesture, x, y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            this.open_menu(spot, gesture.widget().as_ref(), (x, y));
        }));
        widget.add_controller(long);
    }

    /// Rândurile se refac când se schimbă dosarele, deci meniul se leagă de bară.
    fn open_menu(&self, spot: Spot, from: Option<&gtk::Widget>, (x, y): (f64, f64)) {
        let place = from.and_then(|w| w.compute_point(&self.widget, &graphene::Point::new(x as f32, y as f32)));
        if let Some(place) = place {
            (self.on_menu)(spot, self.widget.upcast_ref(), (f64::from(place.x()), f64::from(place.y())));
        }
    }

    /// Tasta Menu pe un dosar sau pe numele unui cont. Întoarce false când focusul e în altă parte.
    pub fn show_menu_at_focus(&self) -> bool {
        let item = self.items.borrow().iter().find(|i| i.button.has_focus()).map(|i| (Spot::View(i.view), i.button.clone().upcast()));
        let head = || self.heads.borrow().iter().find(|(_, title)| title.has_focus()).map(|(id, title)| (Spot::Account(*id), title.clone().upcast()));
        let Some((spot, button)): Option<(Spot, gtk::Widget)> = item.or_else(head) else { return false };
        self.open_menu(spot, Some(&button), (32.0, f64::from(button.height()) / 2.0));
        true
    }

    fn show_counts(&self) {
        let folders = self.folders.borrow();
        for item in self.items.borrow().iter() {
            let (n, unread, tooltip) = count(item.view, &folders, self.own.get());
            item.count.set(n);
            item.button.update_property(&[gtk::accessible::Property::Label(&spoken(&item.title, n, unread))]);
            if unread {
                item.button.add_css_class("unread");
            } else {
                item.button.remove_css_class("unread");
            }
            // Un nume lung se vede întreg doar aici.
            let long = matches!(item.view, View::Folder(_)) && item.title.chars().count() > 18;
            let tooltip = match (long, tooltip.is_empty()) {
                (true, false) => format!("{}\n{tooltip}", item.title),
                (true, true) => item.title.clone(),
                _ => tooltip,
            };
            item.button.set_tooltip_text(Some(&tooltip).filter(|t| !t.is_empty()).map(String::as_str));
        }
        for others in self.others.borrow().iter() {
            let hidden = |v: &View| if others.list.reveals_child() { 0 } else { count(*v, &folders, Own::default()).0 };
            others.count.set(others.views.iter().map(hidden).sum());
        }
    }

    /// Versiunea mai nouă care se poate lua de pe pagina ei, dacă există.
    pub fn set_update(&self, version: Option<&str>) {
        self.update.set_visible(version.is_some());
        if let Some(version) = version {
            self.update.set_child(Some(&widgets::label(&trf!("Versiunea {version} e gata", version = version), &["t-meta"])));
        }
    }

    pub fn set_status(&self, icon: &str, warning: bool, text: &str) {
        self.status_icon.set_visible(!text.is_empty());
        self.status_icon.set_icon_name(Some(&format!("rm-{icon}-symbolic")));
        self.status.set_text(text);
        let tone = if warning { "tone-warning" } else { "ink-3" };
        self.status.set_css_classes(&["t-meta", tone]);
        self.status_icon.set_css_classes(&[tone]);
    }

    pub fn set_states(self: &Rc<Self>, states: &HashMap<i64, State>) {
        self.states.replace(states.clone());
        self.show_notes();
    }

    fn show_notes(self: &Rc<Self>) {
        let states = self.states.borrow();
        for (id, note) in self.notes.borrow().iter() {
            widgets::remove_children(note);
            match states.get(id) {
                Some(State::Failed(error)) if error.needs_login() => {
                    let fix = widgets::button(tr!("Rezolvă"), Some("triangle-alert"), "ghost");
                    let id = *id;
                    fix.connect_clicked(glib::clone!(
                        #[weak(rename_to = this)]
                        self,
                        move |_| (this.on_fix)(id)
                    ));
                    note.append(&fix);
                }
                Some(State::Failed(error)) => {
                    let icon = widgets::icon("cloud-off", 14);
                    icon.add_css_class("tone-warning");
                    icon.set_tooltip_text(Some(&error.to_string()));
                    icon.set_margin_end(8);
                    note.append(&icon);
                }
                _ => {}
            }
        }
    }
}

/// Numele unui dosar pentru cititorul de ecran: un ToggleButton nu și-l ia din ce e în el.
fn spoken(title: &str, n: u32, unread: bool) -> String {
    match n as usize {
        0 => title.to_owned(),
        n => format!("{title}, {}", if unread { text::unread(n) } else { text::messages(n) }),
    }
}

/// Iconiță, nume și loc pentru număr.
fn line(icon: &Icon, title: &str) -> (gtk::Box, Counter) {
    let label = widgets::label(title, &["t-ui"]);
    label.set_hexpand(true);
    // La „Părinte / Copil” contează mai mult sfârșitul.
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let count = Counter::new(&["t-meta", "count", "tnum"]);
    let line = widgets::row(8);
    line.append(icon);
    line.append(&label);
    line.append(&count);
    (line, count)
}

fn set_open(title: &gtk::Button, list: &gtk::Revealer, open: bool) {
    // GtkRevealer nu ține cont singur de „Reduce mișcarea”.
    list.set_transition_duration(if motion::enabled() { motion::FOLD } else { 0 });
    list.set_reveal_child(open);
    if open {
        title.add_css_class("open");
    } else {
        title.remove_css_class("open");
    }
    title.update_state(&[gtk::accessible::State::Expanded(Some(open))]);
}

/// O secțiune strânsă se desface când se ține deasupra ei un mesaj tras.
fn spring_open(title: &gtk::Button, list: &gtk::Revealer) {
    let wait: Rc<Cell<Option<glib::SourceId>>> = Rc::default();
    let hover = gtk::DropControllerMotion::new();
    hover.connect_enter(glib::clone!(#[weak] title, #[weak] list, #[strong] wait, move |_, _, _| {
        if list.reveals_child() {
            return;
        }
        let timer = glib::timeout_add_local_once(SPRING, glib::clone!(#[strong] wait, move || {
            wait.take();
            title.emit_clicked();
        }));
        if let Some(old) = wait.replace(Some(timer)) {
            old.remove();
        }
    }));
    hover.connect_leave(move |_| {
        if let Some(timer) = wait.take() {
            timer.remove();
        }
    });
    title.add_controller(hover);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn demo() -> (Vec<Account>, Vec<Folder>) {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        (store.accounts().unwrap(), store.folders().unwrap())
    }

    fn titles(section: &Section) -> Vec<&str> {
        section.items.iter().chain(&section.others).map(|i| i.title.as_str()).collect()
    }

    const HOME: View = View::Common(Role::Inbox);

    #[test]
    fn several_accounts_share_the_first_section() {
        let (accounts, mut folders) = demo();
        let s = layout(&accounts, &folders, HOME, false);
        assert_eq!(s.len(), 1 + accounts.len());
        assert_eq!(titles(&s[0]), ["Inbox", "Cu stea", "Ciorne", "Trimise", "Arhivă", "Spam", "Coș"]);
        assert_eq!(titles(&s[1]),
            ["Inbox", "Trimise", "Toate mesajele", "Spam", "Coș", "Ciorne pe server", "Casă", "Casă / Renovare"]);
        assert_eq!(titles(&s[3]), ["Inbox", "Trimise", "Spam", "Coș"]);
        // Un rol pe care nu îl mai are nimeni dispare, la fel ciornele goale de pe server.
        folders.retain(|f| f.role != Role::Archive);
        folders.iter_mut().filter(|f| f.role == Role::Drafts).for_each(|f| f.total = 0);
        let s = layout(&accounts, &folders, HOME, false);
        assert!(!titles(&s[0]).contains(&"Arhivă") && !titles(&s[1]).contains(&"Ciorne pe server"));
    }

    #[test]
    fn one_account_has_one_section_and_no_duplicates() {
        let (mut accounts, folders) = demo();
        accounts.truncate(1);
        let folders: Vec<Folder> = folders.into_iter().filter(|f| f.account_id == accounts[0].id).collect();
        let s = layout(&accounts, &folders, HOME, false);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "Personal");
        assert_eq!(titles(&s[0]), ["Inbox", "Cu stea", "Ciorne", "Trimise", "Toate mesajele", "Spam", "Coș",
            "Ciorne pe server", "Casă", "Casă / Renovare"]);
    }

    #[test]
    fn snoozed_mail_has_a_place_only_while_there_is_some() {
        let (accounts, folders) = demo();
        assert_eq!(titles(&layout(&accounts, &folders, HOME, true)[0])[..4], ["Inbox", "Cu stea", "Amânate", "Ciorne"]);
        assert_eq!(titles(&layout(&accounts[..1], &folders, HOME, true)[0])[..4], ["Inbox", "Cu stea", "Amânate", "Ciorne"]);
        // Lista privită nu dispare de sub ochi când se întoarce ultimul mesaj.
        assert!(titles(&layout(&accounts, &folders, View::Snoozed, false)[0]).contains(&"Amânate"));
        assert_eq!(count(View::Snoozed, &folders, Own { drafts: 9, snoozed: 4 }), (4, false, String::new()));
        assert_eq!(settle(View::Snoozed, &accounts, &folders, false), View::Snoozed);
    }

    #[test]
    fn many_own_folders_go_under_one_row() {
        let (accounts, mut folders) = demo();
        let casa = folders.iter().find(|f| f.role == Role::Other).unwrap().clone();
        folders.push(Folder { id: 900, title: "Școală".into(), ..casa.clone() });
        assert!(layout(&accounts, &folders, HOME, false)[1].others.is_empty());
        folders.push(Folder { id: 901, title: "Vacanță".into(), ..casa });
        let s = layout(&accounts, &folders, HOME, false);
        assert_eq!(s[1].others.len(), 4);
        assert_eq!(s[1].items.last().unwrap().title, "Ciorne pe server");
    }

    #[test]
    fn counts_mean_what_they_say() {
        let (accounts, mut folders) = demo();
        let id = accounts[0].id;
        for f in &mut folders {
            (f.unread, f.total) = if f.account_id == id { (2, 1500) } else { (0, 10) };
        }
        assert_eq!(count(HOME, &folders, Own { drafts: 9, snoozed: 4 }), (2, true, "2 necitite din 1.520".into()));
        folders[0].unread = 1;
        assert_eq!(count(View::Folder(folders[0].id), &folders, Own::default()).2, "1 necitit din 1.500");
        folders[0].unread = 20;
        assert_eq!(count(View::Folder(folders[0].id), &folders, Own::default()).2, "20 necitite din 1.500");
        folders[0].unread = 2;
        assert_eq!(count(View::Drafts, &folders, Own { drafts: 9, snoozed: 4 }), (9, false, String::new()));
        let of = |role| View::Folder(folders.iter().find(|f| f.account_id == id && f.role == role).unwrap().id);
        assert_eq!(count(of(Role::Drafts), &folders, Own { drafts: 9, snoozed: 4 }), (1500, false, "2 necitite din 1.500".into()));
        assert_eq!(count(of(Role::Trash), &folders, Own { drafts: 9, snoozed: 4 }).0, 0);
        assert_eq!(count(View::Inbox(accounts[1].id), &folders, Own { drafts: 9, snoozed: 4 }), (0, false, "10 mesaje".into()));
    }

    #[test]
    fn a_folder_is_spoken_with_its_number() {
        assert_eq!(spoken("Inbox", 0, false), "Inbox");
        assert_eq!(spoken("Inbox", 1, true), "Inbox, 1 necitit");
        assert_eq!(spoken("Inbox", 25, true), "Inbox, 25 necitite");
        assert_eq!(spoken("Ciorne", 3, false), "Ciorne, 3 mesaje");
    }

    #[test]
    fn selection_survives_changes() {
        let (accounts, folders) = demo();
        let one = &accounts[..1];
        let own: Vec<Folder> = folders.iter().filter(|f| f.account_id == one[0].id).cloned().collect();
        let (a, b) = (accounts[0].id, accounts[1].id);
        assert_eq!(settle(HOME, one, &own, false), View::Inbox(a));
        assert_eq!(settle(View::Inbox(a), &accounts, &folders, true), HOME);
        assert_eq!(settle(View::Inbox(a), &accounts, &folders, false), View::Inbox(a));
        assert_eq!(settle(View::Inbox(b), one, &own, false), View::Inbox(a));
        let trash = own.iter().find(|f| f.role == Role::Trash).unwrap().id;
        assert_eq!(settle(View::Common(Role::Trash), one, &own, false), View::Folder(trash));
        assert_eq!(settle(View::Folder(9999), &accounts, &folders, false), HOME);
        assert_eq!(settle(View::Starred, &[], &[], false), View::Starred);
        assert_eq!(settle(View::Inbox(a), &[], &[], false), HOME);
    }
}
