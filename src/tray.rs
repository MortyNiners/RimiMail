//! Iconița din bara de sus: StatusNotifierItem, cu meniul prin com.canonical.dbusmenu.
//!
//! Nu știe nimic despre mesaje: primește o `Face` și cheamă înapoi o acțiune a aplicației.
//! Dacă nu are cine s-o arate (GNOME fără extensie), stă pregătită și se înscrie când apare.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{cairo, gio, glib, gsk};

use crate::system;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
/// Extensia din Ubuntu caută obiectul exact aici când e pornită după aplicație.
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/StatusNotifierMenu";

const ITEM_XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
<property name="Category" type="s" access="read"/><property name="Id" type="s" access="read"/>
<property name="Title" type="s" access="read"/><property name="Status" type="s" access="read"/>
<property name="WindowId" type="i" access="read"/><property name="IconThemePath" type="s" access="read"/>
<property name="Menu" type="o" access="read"/><property name="ItemIsMenu" type="b" access="read"/>
<property name="IconName" type="s" access="read"/><property name="IconPixmap" type="a(iiay)" access="read"/>
<property name="IconAccessibleDesc" type="s" access="read"/>
<property name="AttentionIconName" type="s" access="read"/><property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
<property name="AttentionAccessibleDesc" type="s" access="read"/><property name="AttentionMovieName" type="s" access="read"/>
<property name="OverlayIconName" type="s" access="read"/><property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
<property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
<method name="Activate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
<method name="SecondaryActivate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
<method name="ContextMenu"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
<method name="Scroll"><arg name="delta" type="i" direction="in"/><arg name="orientation" type="s" direction="in"/></method>
<method name="ProvideXdgActivationToken"><arg name="token" type="s" direction="in"/></method>
<signal name="NewIcon"/><signal name="NewAttentionIcon"/><signal name="NewToolTip"/>
<signal name="NewStatus"><arg name="status" type="s"/></signal>
<signal name="NewIconAccessibleDesc"><arg name="text" type="s"/></signal>
<signal name="NewAttentionAccessibleDesc"><arg name="text" type="s"/></signal>
</interface></node>"#;

const MENU_XML: &str = r#"<node><interface name="com.canonical.dbusmenu">
<property name="Version" type="u" access="read"/><property name="TextDirection" type="s" access="read"/>
<property name="Status" type="s" access="read"/><property name="IconThemePath" type="as" access="read"/>
<method name="GetLayout"><arg name="parentId" type="i" direction="in"/><arg name="recursionDepth" type="i" direction="in"/>
<arg name="propertyNames" type="as" direction="in"/><arg name="revision" type="u" direction="out"/>
<arg name="layout" type="(ia{sv}av)" direction="out"/></method>
<method name="GetGroupProperties"><arg name="ids" type="ai" direction="in"/><arg name="propertyNames" type="as" direction="in"/>
<arg name="properties" type="a(ia{sv})" direction="out"/></method>
<method name="GetProperty"><arg name="id" type="i" direction="in"/><arg name="name" type="s" direction="in"/>
<arg name="value" type="v" direction="out"/></method>
<method name="Event"><arg name="id" type="i" direction="in"/><arg name="eventId" type="s" direction="in"/>
<arg name="data" type="v" direction="in"/><arg name="timestamp" type="u" direction="in"/></method>
<method name="EventGroup"><arg name="events" type="a(isvu)" direction="in"/><arg name="idErrors" type="ai" direction="out"/></method>
<method name="AboutToShow"><arg name="id" type="i" direction="in"/><arg name="needUpdate" type="b" direction="out"/></method>
<method name="AboutToShowGroup"><arg name="ids" type="ai" direction="in"/><arg name="updatesNeeded" type="ai" direction="out"/>
<arg name="idErrors" type="ai" direction="out"/></method>
<signal name="ItemsPropertiesUpdated"><arg name="updatedProps" type="a(ia{sv})"/><arg name="removedProps" type="a(ias)"/></signal>
<signal name="LayoutUpdated"><arg name="revision" type="u"/><arg name="parent" type="i"/></signal>
</interface></node>"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Look {
    #[default]
    Plain,
    /// Un punct: sunt mesaje necitite.
    Unread,
    /// Un semn de exclamare: un cont are nevoie de utilizator.
    Attention,
}

impl Look {
    fn svg(self) -> &'static str {
        match self {
            Self::Plain => include_str!("../data/icons/tray/plain.svg"),
            Self::Unread => include_str!("../data/icons/tray/unread.svg"),
            Self::Attention => include_str!("../data/icons/tray/attention.svg"),
        }
    }

    fn status(self) -> &'static str {
        if self == Self::Attention { "NeedsAttention" } else { "Active" }
    }
}

/// O acțiune `app.` și valoarea ei.
pub type Act = (&'static str, Option<glib::Variant>);

/// Un rând din meniu. Numărul rămâne al aceluiași rând cât trăiește aplicația: extensia ține
/// minte rândurile după el.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    id: i32,
    /// Gol înseamnă linie despărțitoare.
    label: String,
    /// Fără acțiune și fără rânduri sub el, se vede stins.
    act: Option<Act>,
    under: Vec<Item>,
}

impl Item {
    pub fn new(id: i32, label: &str, act: Option<Act>) -> Self {
        Self { id, label: label.to_owned(), act, under: Vec::new() }
    }

    pub fn line(id: i32) -> Self {
        Self::new(id, "", None)
    }

    pub fn menu(id: i32, label: &str, under: Vec<Item>) -> Self {
        Self { under, ..Self::new(id, label, None) }
    }

    fn find(&self, id: i32) -> Option<&Item> {
        if self.id == id { Some(self) } else { self.under.iter().find_map(|item| item.find(id)) }
    }

    /// Rândul acesta și tot ce are dedesubt.
    fn walk<'a>(&'a self, out: &mut Vec<&'a Item>) {
        out.push(self);
        self.under.iter().for_each(|item| item.walk(out));
    }

    /// Doar cele cerute în `names`; gol înseamnă toate.
    fn properties(&self, names: &[String]) -> glib::Variant {
        let dict = glib::VariantDict::new(None);
        let put = |name: &str, value: glib::Variant| {
            if names.is_empty() || names.iter().any(|n| n == name) {
                dict.insert_value(name, &value);
            }
        };
        if !self.under.is_empty() {
            put("children-display", "submenu".to_variant());
        }
        if self.label.is_empty() && self.id != 0 {
            put("type", "separator".to_variant());
        } else if self.id != 0 {
            put("label", escaped(&self.label).to_variant());
            put("enabled", (self.act.is_some() || !self.under.is_empty()).to_variant());
        }
        dict.end()
    }

    /// `(ia{sv}av)`; `depth` negativ înseamnă până jos.
    fn layout(&self, depth: i32, names: &[String]) -> glib::Variant {
        let under = if depth == 0 { &[][..] } else { &self.under[..] };
        let under = under.iter().map(|item| glib::Variant::from_variant(&item.layout(depth.saturating_sub(1).max(-1), names)));
        let under = glib::Variant::array_from_iter_with_type(glib::VariantTy::VARIANT, under);
        glib::Variant::tuple_from_iter([self.id.to_variant(), self.properties(names), under])
    }

    fn shape(&self) -> Vec<(i32, usize)> {
        let mut all = Vec::new();
        self.walk(&mut all);
        all.into_iter().map(|item| (item.id, item.under.len())).collect()
    }
}

/// `_` ar sublinia litera următoare, deci se dublează. Extensia din Ubuntu desface doar prima
/// pereche; unde sunt mai multe, un spațiu se citește bine peste tot.
fn escaped(label: &str) -> String {
    let many = label.matches('_').count() > 1;
    label.replace('_', if many { " " } else { "__" })
}

/// Tot ce se vede în bară.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Face {
    pub look: Look,
    /// Pentru cititorul de ecran și, unde există, la trecerea cu mouse-ul.
    pub words: String,
    pub menu: Vec<Item>,
}

/// Imaginile de rezervă, pentru cine nu poate citi fișierul: aceleași contururi, într-un gri care
/// se vede și pe o bară albă, și pe una neagră.
fn pixmaps(look: Look) -> glib::Variant {
    const GRAY: u8 = 0x8c;
    let one = |size: i32| -> Option<glib::Variant> {
        let mut surface = cairo::ImageSurface::create(cairo::Format::A8, size, size).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            cr.scale(f64::from(size) / 16.0, f64::from(size) / 16.0);
            cr.set_fill_rule(cairo::FillRule::EvenOdd);
            for outline in look.svg().split(" d=\"").skip(1).filter_map(|rest| rest.split('"').next()) {
                gsk::Path::parse(outline).ok()?.to_cairo(&cr);
                cr.fill().ok()?;
            }
        }
        let (stride, size) = (surface.stride() as usize, size as usize);
        let data = surface.data().ok()?;
        // Ordinea cerută pe fir: alfa, roșu, verde, albastru.
        let bytes: Vec<u8> = (0..size).flat_map(|y| &data[y * stride..][..size]).flat_map(|alpha| [*alpha, GRAY, GRAY, GRAY]).collect();
        let bytes = glib::Variant::array_from_fixed_array(&bytes);
        Some(glib::Variant::tuple_from_iter([(size as i32).to_variant(), (size as i32).to_variant(), bytes]))
    };
    let all = [16, 22, 24, 32, 48].into_iter().filter_map(one);
    glib::Variant::array_from_iter_with_type(picture_type(), all)
}

fn picture_type() -> &'static glib::VariantTy {
    glib::VariantTy::new("(iiay)").expect("tip scris corect")
}

fn no_pictures() -> glib::Variant {
    glib::Variant::array_from_iter_with_type(picture_type(), std::iter::empty::<glib::Variant>())
}

/// Un pachet Flatpak nu are voie să ia un nume pe magistrală, deci se înscrie cu cel al conexiunii. Cine ține
/// bara scoate iconița abia când dispare numele: de aceea iconița are atunci conexiunea ei, închisă odată cu ea.
fn own_line() -> Result<gio::DBusConnection, glib::Error> {
    let address = gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
    gio::DBusConnection::for_address_sync(&address, flags, None, gio::Cancellable::NONE)
}

/// Fișierele iconiței. Extensia din Ubuntu își golește memoria după vreo două minute, dar crede
/// că ultima iconiță citită încă se încarcă și nu o mai cere: cu nume care se repetă, punctul ar
/// rămâne și după ce totul e citit. De aceea numele e altul la fiecare schimbare.
struct Files {
    folder: PathBuf,
    /// Deosebește pornirile între ele.
    start: String,
    count: Cell<u32>,
    /// Ultima și cea dinaintea ei, pe care cineva poate încă o citește.
    kept: RefCell<Vec<PathBuf>>,
}

impl Files {
    fn write(&self, look: Look) -> String {
        self.count.set(self.count.get() + 1);
        // „-symbolic” îi dă culoarea celorlalte iconițe din bară.
        let name = format!("rimimail-{}-{}-symbolic", self.start, self.count.get());
        let path = self.folder.join(format!("{name}.svg"));
        if let Err(e) = std::fs::create_dir_all(&self.folder).and_then(|()| std::fs::write(&path, look.svg())) {
            eprintln!("iconița din bara de sus: {e}");
            return String::new();
        }
        let mut kept = self.kept.borrow_mut();
        kept.push(path);
        if kept.len() > 2 {
            let _ = std::fs::remove_file(kept.remove(0));
        }
        name
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        for path in self.kept.take() {
            let _ = std::fs::remove_file(path);
        }
        // Rămâne dacă mai are ceva în el.
        let _ = std::fs::remove_dir(&self.folder);
    }
}

type Run = Box<dyn Fn(Act, Option<String>)>;

pub struct Tray {
    bus: gio::DBusConnection,
    /// Conexiunea e doar a iconiței.
    private: bool,
    name: String,
    /// Acțiunea aleasă și, pe Wayland, dreptul de a aduce fereastra în față.
    run: Run,
    face: RefCell<Face>,
    root: RefCell<Item>,
    /// Meniul dinainte: un clic poate veni pentru un rând care tocmai a dispărut.
    before: RefCell<Item>,
    icon: RefCell<String>,
    files: Files,
    revision: Cell<u32>,
    token: RefCell<Option<String>>,
    /// Are cine s-o arate?
    seen: Cell<bool>,
    objects: RefCell<Vec<gio::RegistrationId>>,
    owner: Cell<Option<gio::OwnerId>>,
    watch: Cell<Option<gio::WatcherId>>,
    closed: Cell<Option<glib::SignalHandlerId>>,
}

impl Tray {
    pub fn new(bus: &gio::DBusConnection, face: Face, run: impl Fn(Act, Option<String>) + 'static) -> Result<Rc<Self>, glib::Error> {
        thread_local! {
            /// Una închisă și deschisă la loc nu are voie să ia numele celei dinainte.
            static COUNT: Cell<u32> = const { Cell::new(0) };
        }
        let count = COUNT.get() + 1;
        COUNT.set(count);
        let flatpak = system::in_flatpak();
        let bus = if flatpak { own_line()? } else { bus.clone() };
        // Din Flatpak, sistemul vede aceleași fișiere doar în dosarul aplicației.
        let folder = if flatpak { format!("app/{}/rimimail", crate::APP_ID) } else { "rimimail".to_owned() };
        let me = bus.unique_name().unwrap_or_default();
        // Într-un Flatpak programul are mereu același număr de proces.
        let start = if flatpak { me.trim_start_matches(':').replace('.', "-") } else { std::process::id().to_string() };
        let files = Files { folder: glib::user_runtime_dir().join(folder), start, count: Cell::new(count * 100_000), kept: RefCell::default() };
        let root = Item::menu(0, "", face.menu.clone());
        let this = Rc::new(Self {
            name: if flatpak { me.into() } else { format!("{ITEM}-{}-{count}", std::process::id()) },
            bus,
            private: flatpak,
            run: Box::new(run),
            icon: RefCell::new(files.write(face.look)),
            face: RefCell::new(face),
            before: RefCell::new(root.clone()),
            root: RefCell::new(root),
            files,
            revision: Cell::new(1),
            token: RefCell::default(),
            seen: Cell::default(),
            objects: RefCell::default(),
            owner: Cell::default(),
            watch: Cell::default(),
            closed: Cell::default(),
        });
        this.export(ITEM_PATH, ITEM_XML, Self::item_property, Self::item_call)?;
        this.export(MENU_PATH, MENU_XML, Self::menu_property, Self::menu_call)?;
        // Când moare magistrala (la delogare, de exemplu), GLib cheamă funcțiile de mai jos fără
        // conexiune, iar gio-rs ar opri programul pe loc, cu tot cu ciornele nesalvate. Legat
        // înaintea lor, semnalul acesta le retrage la timp.
        let weak = Rc::downgrade(&this);
        this.closed.set(Some(this.bus.connect_local("closed", false, move |_| {
            if let Some(this) = weak.upgrade() {
                this.let_go();
            }
            None
        })));
        if flatpak {
            this.follow_watcher();
            return Ok(this);
        }
        // Întâi numele, apoi înscrierea: extensia caută pe loc al cui e.
        let weak = Rc::downgrade(&this);
        this.owner.set(Some(gio::bus_own_name_on_connection(
            &this.bus,
            &this.name,
            gio::BusNameOwnerFlags::NONE,
            move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.follow_watcher();
                }
            },
            |_, _| {},
        )));
        Ok(this)
    }

    /// Se vede undeva?
    pub fn is_seen(&self) -> bool {
        self.seen.get()
    }

    /// Anunță doar ce s-a schimbat.
    pub fn show(&self, face: Face) {
        let old = self.face.replace(face.clone());
        if old == face {
            return;
        }
        if old.look != face.look {
            let icon = self.files.write(face.look);
            self.icon.replace(icon);
            self.emit(ITEM_PATH, ITEM, "NewIcon", None);
            self.emit(ITEM_PATH, ITEM, "NewAttentionIcon", None);
            if old.look.status() != face.look.status() {
                self.emit(ITEM_PATH, ITEM, "NewStatus", Some((face.look.status(),).to_variant()));
            }
        }
        if old.words != face.words {
            for signal in ["NewIconAccessibleDesc", "NewAttentionAccessibleDesc"] {
                self.emit(ITEM_PATH, ITEM, signal, Some((&face.words,).to_variant()));
            }
            self.emit(ITEM_PATH, ITEM, "NewToolTip", None);
        }
        if old.menu == face.menu {
            return;
        }
        let root = Item::menu(0, "", face.menu);
        let before = self.root.replace(root.clone());
        // Rândurile rămase se anunță separat: extensia nu le recitește când se schimbă doar locul lor.
        let mut rows = Vec::new();
        root.walk(&mut rows);
        let changed = rows.into_iter().filter(|item| {
            before.find(item.id).is_some_and(|old| old.properties(&[]) != item.properties(&[]))
        });
        let changed: Vec<_> = changed.map(|item| pair(item, &[])).collect();
        if before.shape() != root.shape() {
            self.revision.set(self.revision.get() + 1);
            self.emit(MENU_PATH, MENU, "LayoutUpdated", Some((self.revision.get(), 0i32).to_variant()));
        }
        if !changed.is_empty() {
            let body = [pairs(changed), Vec::<(i32, Vec<String>)>::new().to_variant()];
            self.emit(MENU_PATH, MENU, "ItemsPropertiesUpdated", Some(glib::Variant::tuple_from_iter(body)));
        }
        self.before.replace(before);
    }

    fn emit(&self, path: &str, interface: &str, signal: &str, body: Option<glib::Variant>) {
        if let Err(e) = self.bus.emit_signal(None, path, interface, signal, body.as_ref()) {
            eprintln!("iconița din bara de sus: {e}");
        }
    }

    fn export(
        self: &Rc<Self>,
        path: &str,
        xml: &str,
        property: fn(&Self, &str) -> glib::Variant,
        call: fn(&Self, &str, &glib::Variant) -> Answer,
    ) -> Result<(), glib::Error> {
        let node = gio::DBusNodeInfo::for_xml(xml)?;
        let interface = &node.interfaces()[0];
        let (weak, asked) = (Rc::downgrade(self), Rc::downgrade(self));
        let id = self
            .bus
            .register_object(path, interface)
            .property(move |_, _, _, _, name| match weak.upgrade() {
                Some(this) => property(&this, name),
                None => "".to_variant(),
            })
            .method_call(move |_, _, _, _, name, args, invocation| {
                let answer = asked.upgrade().ok_or("iconița nu mai există").and_then(|this| call(&this, name, &args));
                match answer {
                    Ok(body) => invocation.return_value(body.as_ref()),
                    Err(text) => invocation.return_dbus_error("org.freedesktop.DBus.Error.InvalidArgs", text),
                }
            })
            .build()?;
        self.objects.borrow_mut().push(id);
        Ok(())
    }

    /// Se înscrie acum, dacă are la cine, și de fiecare dată când extensia sau mediul repornesc.
    fn follow_watcher(self: &Rc<Self>) {
        let (appeared, vanished): (Weak<Self>, Weak<Self>) = (Rc::downgrade(self), Rc::downgrade(self));
        let watch = gio::bus_watch_name_on_connection(
            &self.bus,
            WATCHER,
            gio::BusNameWatcherFlags::NONE,
            move |_, _, _| {
                if let Some(this) = appeared.upgrade() {
                    this.register();
                }
            },
            move |_, _| {
                if let Some(this) = vanished.upgrade() {
                    this.seen.set(false);
                }
            },
        );
        if let Some(old) = self.watch.replace(Some(watch)) {
            gio::bus_unwatch_name(old);
        }
    }

    fn register(&self) {
        self.seen.set(true);
        self.bus.call(
            Some(WATCHER),
            WATCHER_PATH,
            WATCHER,
            "RegisterStatusNotifierItem",
            Some(&(&self.name,).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            -1,
            gio::Cancellable::NONE,
            |result| {
                if let Err(e) = result {
                    // La pornirea sesiunii răspunsul poate întârzia, dar înscrierea rămâne bună.
                    eprintln!("iconița din bara de sus: {e}");
                }
            },
        );
    }

    fn item_property(&self, name: &str) -> glib::Variant {
        let face = self.face.borrow();
        match name {
            "Category" => "Communications".to_variant(),
            "Id" => "rimimail".to_variant(),
            "Title" => "RimiMail".to_variant(),
            "Status" => face.look.status().to_variant(),
            "WindowId" => 0i32.to_variant(),
            "IconThemePath" => self.files.folder.to_string_lossy().to_variant(),
            "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH).expect("cale scrisă corect").to_variant(),
            "ItemIsMenu" => false.to_variant(),
            "IconName" | "AttentionIconName" => self.icon.borrow().to_variant(),
            "IconPixmap" | "AttentionIconPixmap" => pixmaps(face.look),
            "OverlayIconPixmap" => no_pictures(),
            "IconAccessibleDesc" | "AttentionAccessibleDesc" => face.words.to_variant(),
            "ToolTip" => glib::Variant::tuple_from_iter(["".to_variant(), no_pictures(), "RimiMail".to_variant(), face.words.to_variant()]),
            _ => "".to_variant(),
        }
    }

    fn item_call(&self, name: &str, args: &glib::Variant) -> Answer {
        match name {
            "ProvideXdgActivationToken" => {
                let token = args.child_value(0).get::<String>().filter(|token| !token.is_empty());
                self.token.replace(token);
            }
            "Activate" | "SecondaryActivate" => self.act(("activate", None)),
            // Meniul îl arată cine ține bara, iar rotița nu are ce schimba.
            _ => {}
        }
        Ok(None)
    }

    fn menu_property(&self, name: &str) -> glib::Variant {
        match name {
            "Version" => 3u32.to_variant(),
            "TextDirection" => "ltr".to_variant(),
            "IconThemePath" => Vec::<String>::new().to_variant(),
            _ => "normal".to_variant(),
        }
    }

    fn menu_call(&self, name: &str, args: &glib::Variant) -> Answer {
        const UNKNOWN: &str = "rând necunoscut";
        const WRONG: &str = "cerere greșită";
        let root = self.root.borrow();
        let int = |at: usize| args.child_value(at).get::<i32>().ok_or(WRONG);
        let names = |at: usize| args.child_value(at).get::<Vec<String>>().ok_or(WRONG);
        let body = match name {
            "GetLayout" => {
                let item = root.find(int(0)?).ok_or(UNKNOWN)?;
                glib::Variant::tuple_from_iter([self.revision.get().to_variant(), item.layout(int(1)?, &names(2)?)])
            }
            "GetGroupProperties" => {
                let ids: Vec<i32> = args.child_value(0).get().ok_or(WRONG)?;
                let names = names(1)?;
                let mut rows = Vec::new();
                root.walk(&mut rows);
                let asked = rows.into_iter().filter(|item| ids.is_empty() || ids.contains(&item.id));
                glib::Variant::tuple_from_iter([pairs(asked.map(|item| pair(item, &names)).collect())])
            }
            "GetProperty" => {
                let name: String = args.child_value(1).get().ok_or(WRONG)?;
                let all = root.find(int(0)?).ok_or(UNKNOWN)?.properties(&[]);
                let value = glib::VariantDict::new(Some(&all)).lookup_value(&name, None).ok_or("proprietate necunoscută")?;
                glib::Variant::tuple_from_iter([glib::Variant::from_variant(&value)])
            }
            "Event" => {
                let event = args.child_value(1);
                drop(root);
                if !self.event(int(0)?, event.str().unwrap_or_default()) {
                    return Err(UNKNOWN);
                }
                return Ok(None);
            }
            "EventGroup" => {
                drop(root);
                let missing: Vec<i32> = args
                    .child_value(0)
                    .iter()
                    .filter_map(|event| Some((event.child_value(0).get::<i32>()?, event.child_value(1))))
                    .filter(|(id, event)| !self.event(*id, event.str().unwrap_or_default()))
                    .map(|(id, _)| id)
                    .collect();
                (missing,).to_variant()
            }
            // Schimbările s-au anunțat deja prin semnale.
            "AboutToShow" => (false,).to_variant(),
            "AboutToShowGroup" => (Vec::<i32>::new(), Vec::<i32>::new()).to_variant(),
            _ => return Err(WRONG),
        };
        Ok(Some(body))
    }

    /// Întoarce false dacă rândul nu există și nici nu a existat.
    fn event(&self, id: i32, event: &str) -> bool {
        let found = self.root.borrow().find(id).or(self.before.borrow().find(id)).cloned();
        let Some(item) = found else { return false };
        if event == "clicked" && let Some(act) = item.act {
            self.act(act);
        }
        true
    }

    fn act(&self, act: Act) {
        (self.run)(act, self.token.take());
    }
}

impl Tray {
    fn let_go(&self) {
        if let Some(watch) = self.watch.take() {
            gio::bus_unwatch_name(watch);
        }
        if let Some(owner) = self.owner.take() {
            gio::bus_unown_name(owner);
        }
        for id in self.objects.take() {
            let _ = self.bus.unregister_object(id);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.let_go();
        if let Some(closed) = self.closed.take() {
            self.bus.disconnect(closed);
        }
        if self.private {
            self.bus.close(gio::Cancellable::NONE, |_| {});
        }
    }
}

/// Corpul răspunsului sau ce a fost greșit în cerere.
type Answer = Result<Option<glib::Variant>, &'static str>;

fn pair(item: &Item, names: &[String]) -> glib::Variant {
    glib::Variant::tuple_from_iter([item.id.to_variant(), item.properties(names)])
}

fn pairs(rows: Vec<glib::Variant>) -> glib::Variant {
    glib::Variant::array_from_iter_with_type(glib::VariantTy::new("(ia{sv})").expect("tip scris corect"), rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Item {
        let under = vec![Item::new(8, "Pentru o oră", Some(("pause", Some("hour".to_variant()))))];
        Item::menu(0, "", vec![Item::new(1, "3 mesaje necitite", None), Item::line(2), Item::menu(7, "Oprește notificările", under)])
    }

    #[test]
    fn the_layout_has_the_type_the_bar_reads() {
        let all = menu().layout(-1, &[]);
        assert_eq!(all.type_().as_str(), "(ia{sv}av)");
        assert_eq!(all.child_value(2).n_children(), 3);
        let pause = all.child_value(2).child_value(2).as_variant().unwrap();
        assert_eq!(pause.child_value(0).get::<i32>(), Some(7));
        assert_eq!(pause.child_value(2).n_children(), 1);
        // Extensia cere întâi doar felul rândurilor.
        let kinds = menu().layout(-1, &["type".into(), "children-display".into()]);
        assert_eq!(kinds.child_value(2).child_value(0).as_variant().unwrap().child_value(1).n_children(), 0);
        assert_eq!(kinds.child_value(2).child_value(1).as_variant().unwrap().child_value(1).n_children(), 1);
        // Un singur nivel: submeniul vine fără rândurile lui.
        let near = menu().layout(1, &[]);
        assert_eq!(near.child_value(2).n_children(), 3);
        assert_eq!(near.child_value(2).child_value(2).as_variant().unwrap().child_value(2).n_children(), 0);
        assert_eq!(menu().layout(0, &[]).child_value(2).n_children(), 0);
        assert_eq!(pairs(Vec::new()).type_().as_str(), "a(ia{sv})");
    }

    #[test]
    fn a_line_without_an_action_is_dim() {
        let root = menu();
        let enabled = |id| glib::VariantDict::new(Some(&root.find(id).unwrap().properties(&[]))).lookup::<bool>("enabled").unwrap();
        assert_eq!((enabled(1), enabled(2), enabled(7), enabled(8)), (Some(false), None, Some(true), Some(true)));
    }

    #[test]
    fn underscores_survive() {
        // Ce face extensia din Ubuntu cu textul: doar prima potrivire a lui /_([^_])/.
        let shown = |label: &str| {
            let mut out: Vec<char> = escaped(label).chars().collect();
            if let Some(at) = (0..out.len().saturating_sub(1)).find(|i| out[*i] == '_' && out[*i + 1] != '_') {
                out.remove(at);
            }
            out.into_iter().collect::<String>()
        };
        assert_eq!(shown("ion_pop@x.ro"), "ion_pop@x.ro");
        assert_eq!(shown("Raport_final_2026"), "Raport final 2026");
    }

    #[test]
    fn the_spare_pictures_are_argb_and_not_empty() {
        for look in [Look::Plain, Look::Unread, Look::Attention] {
            let all = pixmaps(look);
            assert_eq!((all.type_().as_str(), all.n_children()), ("a(iiay)", 5));
            for picture in all.iter() {
                let size = picture.child_value(0).get::<i32>().unwrap() as usize;
                let data = picture.child_value(2);
                let bytes = data.fixed_array::<u8>().unwrap();
                assert_eq!(bytes.len(), size * size * 4);
                let covered = bytes.chunks(4).filter(|p| p[0] > 128).count() as f32 / (size * size) as f32;
                assert!((0.2..0.6).contains(&covered), "{look:?} {size}: {covered}");
                assert!(bytes.chunks(4).all(|p| p[1..] == [0x8c; 3]));
            }
        }
        // Colțul din dreapta jos deosebește stările.
        let corner = |look| pixmaps(look).child_value(3).child_value(2).fixed_array::<u8>().unwrap()[(27 * 32 + 27) * 4];
        assert_eq!((corner(Look::Plain), corner(Look::Unread)), (0, 255));
    }

    #[test]
    fn every_change_of_icon_has_a_new_name() {
        let folder = std::env::temp_dir().join(format!("rimimail-tray-{}", std::process::id()));
        let files = Files { folder: folder.clone(), start: "1-7".into(), count: Cell::default(), kept: RefCell::default() };
        let names: Vec<_> = [Look::Plain, Look::Unread, Look::Plain, Look::Unread].map(|look| files.write(look)).into();
        let mut single = names.clone();
        single.dedup();
        single.sort();
        single.dedup();
        assert_eq!(single.len(), 4);
        // Cu un punct în nume, extensia ar tăia ce e după el.
        assert!(names.iter().all(|n| n.ends_with("-symbolic") && !n.contains('.')));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
        assert_eq!(std::fs::read_to_string(folder.join(format!("{}.svg", names[3]))).unwrap(), Look::Unread.svg());
        drop(files);
        assert!(!folder.exists());
    }
}
