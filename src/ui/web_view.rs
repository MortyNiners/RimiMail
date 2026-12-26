//! Mesajele HTML, desenate de WebKit chiar în pagina cititorului.
//!
//! Pornește din timp (`warm`) sau la primul mesaj HTML și se oprește singur când nu mai e nevoie de el.
//! Pagina e cea făcută de faithful.rs: nu are cod, nu poate naviga, iar imaginile le aduce aplicația.
//!
//! Accelerarea grafică a lui WebKit e oprită: cu ea, procesul paginii ținea placa
//! deschisă, ocupa cu 80 MB mai mult, iar mesajele lungi nu mai apăreau. WebKit desenează deci cu Cairo,
//! iar desenul devine texturi doar când se schimbă (tiles.rs).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk};
use webkit6::prelude::*;
use webkit6::{javascriptcore, soup};

use super::frames;
use super::tiles::{Band, Tiles};
use super::web_scale;
use crate::faithful::{self, Kind, Look, Page, Resource, SCHEME};
use crate::model::Role;

/// Variabilele care țin WebKit departe de plăcile video. Fără ele, procesul paginii ține deschisă placa
/// NVIDIA cât timp e un mesaj pe ecran, iar primul mesaj HTML poate opri aplicația aproape două secunde.
pub const ENVIRONMENT: [(&str, &str); 5] = [
    // La prima imagine SVG WebKit își caută pluginurile video, iar căutarea pornește placa NVIDIA și ține
    // mesajul pe loc secunde întregi. Lista lor, comună cu alte programe, nu are voie să fie rescrisă goală.
    ("GST_PLUGIN_SYSTEM_PATH_1_0", "/dev/null"),
    ("GST_REGISTRY_1_0", "/dev/null/registry"),
    // Altfel, la pornire, vederea întreabă fiecare placă ce ecrane are: una adormită ține programul
    // pe loc aproape două secunde.
    ("WEBKIT_FORCE_VBLANK_TIMER", "1"),
    ("WEBKIT_DISABLE_DMABUF_RENDERER", "1"),
    ("WEBKIT_WEB_RENDER_DEVICE_FILE", "/dev/null"),
];

/// Contextul cu care se pornesc alte programe: browserul nu moștenește variabilele puse de noi.
pub fn launch_context(display: &gdk::Display) -> gdk::AppLaunchContext {
    let context = display.app_launch_context();
    for name in crate::gpu::added() {
        context.unsetenv(name);
    }
    context
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Images {
    Load,
    /// Nimic din internet până nu cere utilizatorul.
    Ask,
}

impl Images {
    /// Singurul loc care hotărăște. `always` = setarea „Imagini din internet: Mereu”.
    pub fn for_mail(always: bool, role: Role) -> Self {
        if always && role != Role::Junk { Self::Load } else { Self::Ask }
    }
}

pub struct Mail<'a> {
    pub html: &'a str,
    /// Identificator, tip și conținut, ca în `Store::inline_images`.
    pub inline: &'a [(String, String, Vec<u8>)],
    pub images: Images,
    pub title: &'a str,
}

/// Cât așteptăm un mesaj să apară înainte să arătăm textul simplu.
const PATIENCE: Duration = Duration::from_secs(8);
/// După atât timp fără mesaje HTML, memoria se întoarce la sistem. Pornirea costă trei-patru zecimi de
/// secundă, deci cât se citește poșta procesele rămân.
const IDLE: Duration = Duration::from_secs(600);
/// Dacă procesul mai lucrează de atât la mesajul dinainte, următorul primește unul nou.
const STUCK: Duration = Duration::from_millis(600);
/// Memoria la care un mesaj își pierde procesul.
const MOST_MEMORY: u64 = 800 << 20;
/// Atât timp poate ține un mesaj un nucleu întreg ocupat cât nimeni nu derulează.
const MOST_WORK: Duration = Duration::from_secs(15);
/// Un mesaj mai lat decât cititorul se micșorează cel mult până aici.
const LEAST_FIT: f64 = 0.6;
/// Cât se desenează deasupra și dedesubtul părții vizibile la mesajele lungi.
const MARGIN: i32 = 900;
/// Banda se mută când până la capătul ei a rămas atât, ca o derulare rapidă să nu o ajungă din urmă.
const NEAR: i32 = 600;
const MAX_HEIGHT: f64 = 400_000.0;
const CARD_RADIUS: f32 = 12.0;
/// Câte pagini curățate se țin minte, cât ocupă împreună și cât de mare poate fi una făcută din timp.
const MOST_PAGES: usize = 6;
const MOST_TEXT: usize = 6 << 20;
const MOST_AHEAD: usize = 1 << 20;
/// Imaginile din internet deja aduse, ca întoarcerea la un mesaj să le arate imediat.
const MOST_PICTURES: usize = 24 << 20;
const WORLD: &str = "rimimail";
const SCRIPT: &str = include_str!("web_view.js");

/// Limitele unui mesaj, pentru ce aduce din internet.
const MAX_FILE: usize = 25 << 20;
const MAX_TOTAL: usize = 120 << 20;
/// Un mesaj peste care se trece în grabă (J ținut apăsat, ștergeri la rând) nu cere nimic din internet:
/// expeditorul ar afla de el, deși nu l-a citit nimeni.
const HURRY: Duration = Duration::from_millis(700);
const PAUSE: Duration = Duration::from_millis(400);
/// O foaie de stil se curăță în firul interfeței: 25 MB ar ține-l pe loc o jumătate de secundă.
const MAX_SHEET: usize = 1 << 20;

unsafe extern "C" {
    #[cfg(target_env = "gnu")]
    fn malloc_trim(pad: usize) -> i32;
}

// ───────────────────────────── Locul mesajului în pagină ─────────────────────────────

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;

    /// Ce se desenează acum.
    #[derive(Default, PartialEq, Clone, Copy)]
    pub enum Shown {
        /// Nimic: mesajul nou nu e gata, iar cel vechi nu mai are voie să apară.
        #[default]
        Nothing,
        Live,
        /// Ultima imagine bună, cât timp WebKit desenează altă parte a mesajului.
        Frozen,
    }

    /// Are înălțimea întregului mesaj, dar vederea WebKit acoperă doar o bandă în jurul părții
    /// vizibile: un mesaj de 30.000 px ar cere altfel peste 100 MB.
    ///
    /// `height` și `wide` sunt în pixeli GTK; `view` și `band` în pixelii vederii (vezi `ratio`).
    #[derive(Default)]
    pub struct Flow {
        pub child: RefCell<Option<gtk::Widget>>,
        pub shown: Cell<Shown>,
        pub tiles: RefCell<Tiles>,
        /// Mesajul a ajuns pe ecran măcar o dată; până atunci vederea nu are voie să plece în altă parte.
        pub taken: Cell<bool>,
        /// Desenul care vine e același mesaj, văzut dintr-o bandă mutată.
        pub calm: Cell<bool>,
        pub height: Cell<i32>,
        pub wide: Cell<i32>,
        pub view: Cell<i32>,
        pub band: Cell<i32>,
        /// Câți pixeli desenează WebKit pentru unul al vederii și câți pixeli GTK are unul al vederii.
        /// Pe un ecran la 133% desenează unul, iar vederea e mai mare decât locul ei și se micșorează:
        /// are exact pixelii ecranului (vezi web_scale.rs).
        pub scale: Cell<Option<(i32, f64)>>,
        /// Mărimea textului din Setările sistemului.
        pub text: Cell<Option<f64>>,
        /// Cu cât mărește WebKit pagina peste ce îi cerem, măsurat în pagină.
        pub extra: Cell<Option<f64>>,
        /// Mesaj gândit pe alb.
        pub card: Cell<bool>,
        /// Mesajul are fundalul lui: pe întuneric arată ca un card.
        pub own: Cell<bool>,
        pub side: gtk::Adjustment,
        pub bar: RefCell<Option<gtk::Scrollbar>>,
        pub bar_at: Cell<i32>,
        /// Cu cât s-a derulat cititorul de la ultima imagine bună, ca ea să nu sară.
        pub nudge: Cell<f32>,
        pub empty: Cell<i32>,
        pub resized: RefCell<Option<Box<dyn Fn()>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Flow {
        const NAME: &'static str = "RimiMailFlow";
        type Type = super::Flow;
        type ParentType = gtk::Widget;
        fn class_init(class: &mut Self::Class) {
            class.set_css_name("webmail");
            // Rolul obișnuit al unui widget nu are voie să aibă nume.
            class.set_accessible_role(gtk::AccessibleRole::Article);
        }
    }

    impl ObjectImpl for Flow {
        fn dispose(&self) {
            self.child.take();
            self.bar.take();
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Flow {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            // GTK cere ca și copiii să fie măsurați înainte de așezare.
            for child in [self.child.borrow().clone(), self.bar.borrow().clone().map(|b| b.upcast())].into_iter().flatten() {
                child.measure(orientation, -1);
            }
            if orientation == gtk::Orientation::Horizontal {
                return (0, 640, -1, -1);
            }
            let height = if self.shown.get() == Shown::Nothing { self.empty.get() } else { self.height.get() };
            // Bara orizontală stă sub mesaj, nu peste ultimul lui rând.
            let bar = self.bar.borrow().as_ref().filter(|b| b.is_visible()).map_or(0, |b| b.measure(orientation, -1).1);
            (height + bar, height + bar, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _: i32) {
            let wide = self.wide.get().max(width);
            self.side.configure(self.side.value().min(f64::from(wide - width)), 0.0, f64::from(wide), 40.0, f64::from(width), f64::from(width));
            if let Some(child) = &*self.child.borrow() {
                let ratio = self.obj().ratio();
                let to = gsk::Transform::new()
                    .translate(&graphene::Point::new(-self.side.value() as f32, (f64::from(self.band.get()) * ratio) as f32))
                    .scale(ratio as f32, ratio as f32);
                child.allocate(self.obj().wide_view(wide), self.view.get().max(1), -1, Some(to));
            }
            if let Some(bar) = self.bar.borrow().as_ref().filter(|b| b.is_visible()) {
                let (_, tall, ..) = bar.measure(gtk::Orientation::Vertical, -1);
                let y = self.bar_at.get().min(height) - tall;
                bar.allocate(width, tall, -1, Some(gsk::Transform::new().translate(&graphene::Point::new(0.0, y.max(0) as f32))));
            }
            if let Some(resized) = &*self.resized.borrow() {
                resized();
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let flow = self.obj();
            let (width, height) = (flow.width() as f32, flow.height() as f32);
            let area = graphene::Rect::new(0.0, 0.0, width, height);
            if self.shown.get() != Shown::Live && let Some(child) = &*self.child.borrow() {
                // Desenul se aruncă, dar trebuie cerut: de la 2.54, WebKit nu trece la cadrul următor până nu
                // e luat cel dinainte, deci mesajul nu ar mai fi gata niciodată.
                flow.snapshot_child(child, &gtk::Snapshot::new());
            }
            if self.shown.get() == Shown::Nothing {
                return;
            }
            let (top, page) = flow.visible().unwrap_or((0, height as i32));
            // Tăierea rotunjită costă, deci se face doar când se vede vreun colț.
            let corner = (top as f32) < CARD_RADIUS || (top + page) as f32 > height - CARD_RADIUS;
            if self.own.get() && corner && adw::StyleManager::default().is_dark() {
                snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(area, CARD_RADIUS));
            } else {
                snapshot.push_clip(&area);
            }
            // La o derulare foarte rapidă, partea încă nedesenată rămâne albă, nu gaură în card.
            if self.card.get() {
                snapshot.append_color(&gdk::RGBA::WHITE, &area);
            }
            self.draw_tiles(snapshot, top, page);
            snapshot.pop();
            if let Some(bar) = self.bar.borrow().as_ref().filter(|b| b.is_visible()) {
                flow.snapshot_child(bar, snapshot);
            }
        }

        fn unmap(&self) {
            self.parent_unmap();
            self.tiles.borrow_mut().clear();
        }
    }

    impl Flow {
        fn draw_tiles(&self, snapshot: &gtk::Snapshot, top: i32, page: i32) {
            let flow = self.obj();
            let scale = flow.dense();
            // Pe grila de pixeli a ecranului, altfel placa ar amesteca rândurile și textul s-ar încețoșa.
            let origin = flow.native().and_then(|n| {
                let (x, y) = n.surface_transform();
                flow.compute_point(&n, &graphene::Point::zero()).map(|p| (x + f64::from(p.x()), y + f64::from(p.y())))
            });
            let (x, y) = origin.unwrap_or_default();
            let snap = |origin: f64, moved: f64| (((origin + moved) * scale).round() / scale - origin) as f32;
            let nudge = f64::from(self.nudge.get());
            let at = graphene::Point::new(snap(x, -self.side.value()), snap(y, nudge));
            let row = |v: f64| (v * scale) as i32;
            let (from, to) = (f64::from(top) - nudge, f64::from(top + page) - nudge);
            let seen = row(from) - 2..row(to) + 2;
            let node = self.child.borrow().as_ref().filter(|_| self.shown.get() == Shown::Live).and_then(|child| {
                let own = gtk::Snapshot::new();
                flow.snapshot_child(child, &own);
                let node = own.to_node()?;
                // Fără mutarea și mărirea de mai sus: fâșiile o iau pixel cu pixel. GTK o împachetează și când nu
                // mută nimic, de fiecare dată din nou: fără desfacere, ar părea mereu un desen proaspăt.
                let still = self.band.get() == 0 && self.side.value() == 0.0 && flow.ratio() == 1.0;
                let moved = node.downcast_ref::<gsk::TransformNode>().filter(|n| !still || n.transform().category() == gsk::TransformCategory::Identity);
                Some(moved.map_or(node.clone(), |n| n.child()))
            });
            if let Some(node) = node {
                self.taken.set(true);
                let near = row(from - f64::from(MARGIN))..row(to + f64::from(MARGIN));
                if self.tiles.borrow_mut().refresh(&node, &flow.drawn(), self.calm.take(), seen.clone(), near) {
                    // Restul din jur, câte una la fiecare cadru.
                    glib::idle_add_local_once(glib::clone!(#[weak] flow, move || flow.queue_draw()));
                }
            }
            let end = flow.tall_view() * flow.scale().0;
            if !self.tiles.borrow().draw(snapshot, at, scale as f32, seen, end) {
                frames::hole();
            }
        }
    }
}

glib::wrapper! {
    /// Locul mesajului în pagina cititorului.
    pub struct Flow(ObjectSubclass<imp::Flow>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Flow {
    fn new() -> Self {
        glib::Object::new()
    }

    fn state(&self) -> &imp::Flow {
        use gtk::subclass::prelude::ObjectSubclassIsExt;
        self.imp()
    }

    fn scroller(&self) -> Option<gtk::ScrolledWindow> {
        self.ancestor(gtk::ScrolledWindow::static_type()).and_downcast()
    }

    /// De la ce rând al mesajului începe partea vizibilă și cât de înaltă e.
    fn visible(&self) -> Option<(i32, i32)> {
        let scroller = self.scroller()?;
        let place = scroller.vadjustment();
        // GTK mută pagina abia la așezarea următoare, deci locul se socotește din bara de derulare.
        let page = match scroller.child().and_downcast::<gtk::Viewport>() {
            Some(viewport) => viewport.child()?,
            None => scroller.child()?,
        };
        let start = f64::from(self.compute_point(&page, &graphene::Point::zero())?.y()) + f64::from(page.margin_top());
        Some(((place.value() - start) as i32, place.page_size() as i32))
    }

    /// Derulează cititorul până la un rând al mesajului.
    fn go(&self, y: f64, tall: f64) {
        let (Some(scroller), Some((top, page))) = (self.scroller(), self.visible()) else { return };
        let place = scroller.vadjustment();
        // Sub butoanele de sticlă nu se vede nimic.
        let (from, to) = (f64::from(top) + 72.0, f64::from(top + page) - 24.0);
        if y < from {
            place.set_value(place.value() + y - from);
        } else if y + tall > to {
            place.set_value(place.value() + (y + tall - to).min(y - from));
        }
    }

    /// Lățimea vederii; mai mare decât locul ei doar când mesajul nu încape nici micșorat.
    fn set_wide(&self, wide: i32) {
        let state = self.state();
        state.wide.set(wide);
        if let Some(bar) = &*state.bar.borrow() {
            bar.set_visible(wide > self.width());
        }
        self.queue_allocate();
    }

    /// Pixeli de ecran pentru un pixel GTK.
    fn dense(&self) -> f64 {
        f64::from(self.scale().0) / self.scale().1
    }

    fn scale(&self) -> (i32, f64) {
        self.state().scale.get().unwrap_or((self.scale_factor(), 1.0))
    }

    fn ratio(&self) -> f64 {
        self.scale().1
    }

    fn text(&self) -> f64 {
        self.state().text.get().unwrap_or(1.0)
    }

    /// Cu cât mărește WebKit singur pagina. Până la 2.52 inclusiv era mărimea textului; de la 2.54 ține de
    /// densitatea monitorului și se poate schimba pe parcurs, deci adevărul îl spune pagina (vezi `sized`).
    fn extra(&self) -> f64 {
        self.state().extra.get().unwrap_or(self.text())
    }

    /// Ia scara de acum a ecranului și mărimea textului. Întoarce dacă s-a schimbat vreuna.
    fn follow_scale(&self) -> bool {
        let screen = self.native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
        let scale = web_scale::whole(screen).map_or((self.scale_factor(), 1.0), |own| (own, f64::from(own) / screen.max(0.1)));
        let before = self.state().scale.replace(Some(scale));
        if before.is_none_or(|b| b.0 != scale.0) && let Some(view) = &*self.state().child.borrow() {
            // GTK nu îi spune când se schimbă doar partea de după virgulă.
            view.notify("scale-factor");
        }
        let text = text_scale();
        let other = self.state().text.replace(Some(text)) != Some(text);
        if other {
            self.state().extra.set(None);
        }
        before != Some(scale) || other
    }

    /// În pixelii vederii.
    fn wide_view(&self, wide: i32) -> i32 {
        (f64::from(wide) / self.ratio() - 0.001).ceil() as i32
    }

    fn tall_view(&self) -> i32 {
        self.wide_view(self.state().height.get())
    }

    /// Ce are acum vederea.
    fn drawn(&self) -> Band {
        let state = self.state();
        let band = state.band.get();
        let wide = self.wide_view(state.wide.get().max(self.width()));
        // Un tabel de 12.000 de pixeli ar ține altfel sute de MB pentru ce nu se vede.
        let page = self.wide_view(self.width()).max(1);
        let from = if wide > page { (state.side.value() / self.ratio()) as i32 / page * page } else { 0 };
        let cols = from..(from + 2 * page).min(wide);
        Band { dense: self.scale().0, cols, rows: band..band + state.view.get(), end: self.tall_view() }
    }

    fn freeze(&self) {
        if self.state().shown.get() == imp::Shown::Live {
            self.state().shown.set(imp::Shown::Frozen);
        }
    }

    /// `same`: s-a mutat doar banda, deci ce era desenat în afara ei e încă bun.
    fn live(&self, same: bool) {
        let state = self.state();
        state.calm.set(same);
        if state.nudge.replace(0.0) != 0.0 {
            state.tiles.borrow_mut().clear();
        } else if !same {
            state.tiles.borrow_mut().keep(&self.drawn());
        }
        state.shown.set(imp::Shown::Live);
        self.queue_draw();
    }

    fn hide_message(&self) {
        let state = self.state();
        state.nudge.set(0.0);
        state.shown.set(imp::Shown::Nothing);
        state.taken.set(false);
        state.tiles.borrow_mut().clear();
        self.queue_resize();
        self.queue_draw();
    }
}

/// Mărimea textului, după setarea sistemului.
fn text_scale() -> f64 {
    const PLAIN: i32 = 96 * 1024;
    let Some(settings) = gtk::Settings::default() else { return 1.0 };
    // Nespusă de sistem, GTK ia mărimea obișnuită, dar WebKit ar socoti-o din centimetrii monitorului.
    if settings.gtk_xft_dpi() <= 0 {
        settings.set_gtk_xft_dpi(PLAIN);
    }
    f64::from(settings.gtk_xft_dpi()) / f64::from(PLAIN)
}

// ───────────────────────────── Mesajul arătat ─────────────────────────────

/// O pagină curățată, gata de dat lui WebKit.
struct Sheet {
    /// Numărul din adresele paginii.
    id: u64,
    /// Amprenta mesajului din care s-a făcut.
    print: u64,
    page: Page,
    /// Crește când o foaie de stil din internet cere și ea ceva.
    resources: RefCell<Vec<Resource>>,
    /// Foile de stil deja curățate, după adresă: la fiecare întoarcere ar aduna altfel din nou aceleași resurse,
    /// până la limita unui mesaj.
    styles: RefCell<HashMap<String, glib::Bytes>>,
}

impl Sheet {
    fn new(id: u64, print: u64, page: Page) -> Rc<Self> {
        Rc::new(Self { id, print, resources: RefCell::new(page.resources.clone()), styles: RefCell::default(), page })
    }
}

/// Paginile ținute minte, cea mai nouă la sfârșit, și cele care se fac acum.
#[derive(Default)]
struct Sheets {
    ready: Vec<(Option<i64>, Rc<Sheet>)>,
    coming: Vec<(i64, u64)>,
}

impl Sheets {
    fn find(&mut self, print: u64) -> Option<Rc<Sheet>> {
        let at = self.ready.iter().position(|(_, sheet)| sheet.print == print)?;
        let found = self.ready.remove(at);
        self.ready.push(found);
        self.ready.last().map(|(_, sheet)| sheet.clone())
    }

    fn add(&mut self, key: Option<i64>, sheet: Rc<Sheet>) {
        self.ready.retain(|(k, old)| old.print != sheet.print && (key.is_none() || *k != key));
        self.ready.push((key, sheet));
        let size = |all: &[(Option<i64>, Rc<Sheet>)]| all.iter().map(|(_, s)| s.page.html.len()).sum::<usize>();
        while self.ready.len() > 1 && (self.ready.len() > MOST_PAGES || size(&self.ready) > MOST_TEXT) {
            self.ready.remove(0);
        }
    }
}

/// Ce s-a adus deja din internet, cea mai nouă la sfârșit: adresa, conținutul și tipul.
#[derive(Default)]
struct Pictures(Vec<(String, glib::Bytes, String)>);

impl Pictures {
    fn find(&self, url: &str) -> Option<(glib::Bytes, String)> {
        self.0.iter().find(|(of, ..)| of == url).map(|(_, data, mime)| (data.clone(), mime.clone()))
    }

    fn add(&mut self, url: &str, data: &glib::Bytes, mime: &str) {
        // Una uriașă le-ar da afară pe toate celelalte.
        if data.len() > MOST_PICTURES / 4 {
            return;
        }
        self.0.retain(|(of, ..)| of != url);
        self.0.push((url.to_owned(), data.clone(), mime.to_owned()));
        let mut total: usize = self.0.iter().map(|(_, data, _)| data.len()).sum();
        while total > MOST_PICTURES {
            total -= self.0.remove(0).1.len();
        }
    }
}

fn print(mail: &Mail) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    (mail.html, mail.title).hash(&mut hash);
    mail.inline.iter().for_each(|(id, ..)| id.hash(&mut hash));
    hash.finish()
}

/// Mesajul curent, cu tot ce poate cere pagina lui.
struct Current {
    sheet: Rc<Sheet>,
    inline: Vec<(String, glib::Bytes)>,
    allowed: Cell<bool>,
    /// De când poate cere din internet.
    from: Instant,
    received: Cell<usize>,
    tasks: RefCell<Vec<glib::JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(timer) = self.dragged.take() {
            timer.remove();
        }
    }
}

impl Drop for Current {
    fn drop(&mut self) {
        for task in self.tasks.take() {
            task.abort();
        }
    }
}

struct Engine {
    view: webkit6::WebView,
    /// Ținute aici ca procesele să se oprească odată cu vederea.
    _context: webkit6::WebContext,
    _session: webkit6::NetworkSession,
    net: soup::Session,
    /// Câte mesaje a primit; un proces nou nu poate fi blocat de altcineva.
    used: Cell<u32>,
    process: Cell<Option<u32>>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(process) = self.process.get() {
            WATCHED.with_borrow_mut(|all| all.retain(|p| *p != process));
        }
    }
}

thread_local! {
    /// Procesele care au deja o vedere; fiecare vedere îl urmărește pe al ei.
    static WATCHED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

#[derive(Default)]
struct Fit {
    /// Lățimea cititorului pentru care s-a făcut potrivirea.
    avail: i32,
    zoom: f64,
    /// Lățimea de care are nevoie mesajul, în pixeli CSS; 0 = încape.
    need: f64,
    /// Iese doar cu puțin: pagina și-a păstrat așezarea și numai s-a micșorat.
    slight: bool,
    tries: u32,
}

type Hover = Box<dyn Fn(Option<&str>)>;

struct Inner {
    flow: Flow,
    engine: RefCell<Option<Engine>>,
    current: RefCell<Option<Rc<Current>>>,
    /// Mesajul curent s-a dat deja lui WebKit.
    loaded: Cell<bool>,
    ready: Cell<bool>,
    next: Cell<u64>,
    sheets: RefCell<Sheets>,
    pictures: RefCell<Pictures>,
    fit: RefCell<Fit>,
    ack: Cell<u32>,
    /// Ultima confirmare cerută paginii dinainte.
    first: Cell<u32>,
    waiting: Cell<bool>,
    /// Așteptarea e și pentru altă așezare, nu doar pentru altă bandă.
    changed: Cell<bool>,
    /// Unde era partea vizibilă și încotro s-a derulat ultima dată.
    was: Cell<i32>,
    down: Cell<bool>,
    grown: Cell<u32>,
    timer: RefCell<Option<glib::SourceId>>,
    guard: RefCell<Option<glib::SourceId>>,
    /// Când a primit WebKit mesajul și când s-a mai schimbat ceva pe ecran.
    began: Cell<Option<Instant>>,
    /// Când s-a arătat mesajul dinainte.
    turned: Cell<Option<Instant>>,
    stirred: Cell<Option<Instant>>,
    /// De când și de la câte secunde de lucru se socotește cât de ocupat e procesul.
    work: Cell<Option<(Instant, f64)>>,
    /// Locul citit, în pixeli de ecran, și pauza după care se alege altul.
    read: Cell<f64>,
    /// Derulare făcută de noi, ca locul citit să nu fugă, și de câte ori s-a întâmplat.
    moving: Cell<bool>,
    moves: Cell<u32>,
    pause: RefCell<Option<glib::SourceId>>,
    /// Cât se trage de margine, se desenează doar ce se vede.
    dragged: RefCell<Option<glib::SourceId>>,
    /// Unde era cititorul când s-au oprit procesele, ca mesajul să revină la același rând.
    resume: Cell<f64>,
    idle: RefCell<Option<glib::SourceId>>,
    hovered: RefCell<Option<String>>,
    place: RefCell<Vec<(gtk::Adjustment, glib::SignalHandlerId)>>,
    window: RefCell<Option<(gtk::Widget, glib::SignalHandlerId)>>,
    open_link: Box<dyn Fn(&str)>,
    hover_link: Hover,
    blocked: Box<dyn Fn()>,
    failed: RefCell<Option<Rc<dyn Fn()>>>,
}

pub struct WebMail {
    pub widget: gtk::Widget,
    inner: Rc<Inner>,
}

impl WebMail {
    /// `blocked`: mesajul are imagini din internet care așteaptă acordul.
    pub fn new(open_link: impl Fn(&str) + 'static, hover_link: impl Fn(Option<&str>) + 'static, blocked: impl Fn() + 'static) -> Rc<Self> {
        let flow = Flow::new();
        flow.set_hexpand(true);
        flow.set_overflow(gtk::Overflow::Hidden);
        let inner = Rc::new(Inner {
            flow: flow.clone(),
            engine: RefCell::default(),
            current: RefCell::default(),
            loaded: Cell::default(),
            ready: Cell::default(),
            next: Cell::new(1),
            sheets: RefCell::default(),
            pictures: RefCell::default(),
            fit: RefCell::default(),
            ack: Cell::default(),
            first: Cell::default(),
            waiting: Cell::default(),
            changed: Cell::default(),
            was: Cell::default(),
            down: Cell::new(true),
            grown: Cell::default(),
            timer: RefCell::default(),
            guard: RefCell::default(),
            began: Cell::default(),
            turned: Cell::default(),
            stirred: Cell::default(),
            work: Cell::default(),
            read: Cell::default(),
            moving: Cell::default(),
            moves: Cell::default(),
            pause: RefCell::default(),
            dragged: RefCell::default(),
            resume: Cell::default(),
            idle: RefCell::default(),
            hovered: RefCell::default(),
            place: RefCell::default(),
            window: RefCell::default(),
            open_link: Box::new(open_link),
            hover_link: Box::new(hover_link),
            blocked: Box::new(blocked),
            failed: RefCell::default(),
        });
        inner.watch();
        Rc::new(Self { widget: flow.upcast(), inner })
    }

    /// Procesul paginii s-a oprit sau nu mai răspunde: cititorul arată textul simplu.
    pub fn connect_failed(&self, failed: impl Fn() + 'static) {
        self.inner.failed.replace(Some(Rc::new(failed)));
    }

    /// Înlocuiește mesajul. Cel dinainte nu mai apare nicio clipă.
    /// Întoarce imaginile atașate pe care pagina le folosește, oriunde ar fi ele, și în stiluri.
    pub fn show(&self, mail: &Mail) -> Vec<String> {
        let inner = &self.inner;
        if inner.stuck() {
            inner.sleep();
        }
        inner.flow.hide_message();
        inner.set_hover(None);
        let sheet = inner.sheet(mail);
        let page = &sheet.page;
        let blocked = mail.images == Images::Ask && !page.resources.is_empty();
        let placed = mail.inline.iter().enumerate().filter(|(at, _)| page.shows(sheet.id, *at)).map(|(_, (id, ..))| id.clone()).collect();
        let state = inner.flow.state();
        state.card.set(page.white);
        state.own.set(page.look != Look::Letter);
        state.side.set_value(0.0);
        let now = Instant::now();
        let hurry = inner.turned.replace(Some(now)).is_some_and(|t| now - t < HURRY);
        inner.current.replace(Some(Rc::new(Current {
            sheet: sheet.clone(),
            inline: mail.inline.iter().map(|(_, mime, data)| (mime.clone(), glib::Bytes::from(data))).collect(),
            allowed: Cell::new(mail.images == Images::Load),
            from: if hurry { now + PAUSE } else { now },
            received: Cell::new(0),
            tasks: RefCell::default(),
        })));
        inner.resume.set(0.0);
        inner.start();
        if blocked {
            (inner.blocked)();
        }
        placed
    }

    /// Pornește procesele din timp, fără să arate nimic. Cât fereastra e ascunsă nu face nimic.
    pub fn warm(&self) {
        let inner = &self.inner;
        if inner.current.borrow().is_some() || !inner.flow.root().is_some_and(|r| r.is_mapped()) {
            return;
        }
        if inner.engine.borrow().is_none() {
            // Procesul paginii pornește abia la prima încărcare.
            inner.engine().load_html("", None);
        }
        inner.rest();
    }

    /// Curăță pe alt fir un mesaj care va fi deschis probabil; `show` îl găsește gata. Nu cere nimic din internet.
    pub fn prepare(&self, key: i64, mail: &Mail) {
        let print = print(mail);
        let mut sheets = self.inner.sheets.borrow_mut();
        if mail.html.len() > MOST_AHEAD || sheets.find(print).is_some() || sheets.coming.contains(&(key, print)) {
            return;
        }
        sheets.coming.retain(|(k, _)| *k != key);
        sheets.coming.push((key, print));
        let id = self.inner.new_id();
        let (html, title) = (mail.html.to_owned(), mail.title.to_owned());
        let ids: Vec<String> = mail.inline.iter().map(|(id, ..)| id.clone()).collect();
        let work = gio::spawn_blocking(move || faithful::page(&html, &title, id, &ids.iter().map(String::as_str).collect::<Vec<_>>()));
        let weak = Rc::downgrade(&self.inner);
        glib::spawn_future_local(async move {
            let (Ok(page), Some(inner)) = (work.await, weak.upgrade()) else { return };
            let mut sheets = inner.sheets.borrow_mut();
            let before = sheets.coming.len();
            sheets.coming.retain(|c| *c != (key, print));
            // Între timp fereastra a putut fi ascunsă.
            if sheets.coming.len() < before {
                sheets.add(Some(key), Sheet::new(id, print, page));
            }
        });
    }

    /// Doar pentru mesajul acesta.
    pub fn allow_images(&self) {
        let current = self.inner.current.borrow().clone();
        if let Some(current) = current.filter(|c| !c.allowed.replace(true)) {
            // Textul rămâne pe ecran până e gata varianta cu imagini.
            self.inner.flow.freeze();
            current.received.set(0);
            self.inner.start();
        }
    }

    /// Golește vederea și eliberează mesajul; procesele se opresc după o vreme.
    pub fn clear(&self) {
        let inner = &self.inner;
        if inner.stuck() {
            inner.sleep();
        }
        inner.flow.hide_message();
        inner.set_hover(None);
        inner.stop_timer();
        inner.ready.set(false);
        inner.loaded.set(false);
        if inner.current.take().is_some() && let Some(engine) = &*inner.engine.borrow() {
            engine.view.load_html("", None);
        }
        inner.rest();
    }
}

impl Inner {
    fn new_id(&self) -> u64 {
        self.next.replace(self.next.get() + 1)
    }

    /// Pagina mesajului: făcută din timp sau acum.
    fn sheet(&self, mail: &Mail) -> Rc<Sheet> {
        let print = print(mail);
        if let Some(sheet) = self.sheets.borrow_mut().find(print) {
            return sheet;
        }
        let id = self.new_id();
        let ids: Vec<&str> = mail.inline.iter().map(|(id, ..)| id.as_str()).collect();
        let sheet = Sheet::new(id, print, faithful::page(mail.html, mail.title, id, &ids));
        self.sheets.borrow_mut().add(None, sheet.clone());
        sheet
    }

    /// Urmărește derularea, lățimea și fereastra în care stă.
    fn watch(self: &Rc<Self>) {
        let flow = &self.flow;
        let state = flow.state();
        let bar = gtk::Scrollbar::new(gtk::Orientation::Horizontal, Some(&state.side));
        bar.set_visible(false);
        bar.set_parent(flow);
        state.bar.replace(Some(bar));
        state.side.connect_value_changed(glib::clone!(#[weak] flow, move |_| flow.queue_allocate()));
        let weak = Rc::downgrade(self);
        state.resized.replace(Some(Box::new(move || {
            // Nu în timpul așezării: vederea și înălțimea s-ar schimba din nou.
            let weak = weak.clone();
            glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                if let Some(inner) = weak.upgrade() {
                    inner.follow_width();
                }
                glib::ControlFlow::Break
            });
        })));
        flow.connect_map(glib::clone!(#[weak(rename_to = inner)] self, move |_| inner.appeared()));
        flow.connect_unmap(glib::clone!(#[weak(rename_to = inner)] self, move |_| {
            for (place, id) in inner.place.take() {
                place.disconnect(id);
            }
            inner.rest();
        }));

        // Derularea pe orizontală a mesajelor mai late decât cititorul; cea verticală trece mai departe.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::HORIZONTAL);
        wheel.connect_scroll(glib::clone!(#[weak] flow, #[upgrade_or] glib::Propagation::Proceed, move |wheel, dx, _| {
            let side = &flow.state().side;
            if dx == 0.0 || side.upper() <= side.page_size() {
                return glib::Propagation::Proceed;
            }
            let step = if wheel.unit() == gdk::ScrollUnit::Surface { 1.0 } else { 60.0 };
            side.set_value(side.value() + dx * step);
            glib::Propagation::Stop
        }));
        flow.add_controller(wheel);

        // La fel cu degetul. La marginea din stânga, spre dreapta, gestul rămâne al listei: întoarce la ea.
        let pan = gtk::GesturePan::builder()
            .orientation(gtk::Orientation::Horizontal)
            .touch_only(true)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let start = Rc::new(Cell::new(None::<f64>));
        pan.connect_drag_begin(glib::clone!(#[strong] start, move |_, _, _| start.set(None)));
        pan.connect_pan(glib::clone!(#[weak] flow, move |pan, _, _| {
            let side = &flow.state().side;
            let dx = pan.offset().map_or(0.0, |(dx, _)| dx);
            let from = match start.get() {
                Some(from) => from,
                None if side.upper() <= side.page_size() || (dx > 0.0 && side.value() <= 0.0) => {
                    pan.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                None => {
                    pan.set_state(gtk::EventSequenceState::Claimed);
                    start.set(Some(side.value()));
                    side.value()
                }
            };
            side.set_value(from - dx);
        }));
        flow.add_controller(pan);
    }

    fn appeared(self: &Rc<Self>) {
        self.cancel_idle();
        if let Some(scroller) = self.flow.scroller() {
            let place = scroller.vadjustment();
            let moved = place.connect_value_changed(glib::clone!(#[weak(rename_to = inner)] self, move |_| inner.follow()));
            let paged = place.connect_page_size_notify(glib::clone!(#[weak(rename_to = inner)] self, move |_| inner.follow()));
            self.place.borrow_mut().extend([(place.clone(), moved), (place, paged)]);
        }
        // Fereastra ascunsă înseamnă că programul rămâne doar în fundal.
        if let Some(root) = self.flow.root().map(|r| r.upcast::<gtk::Widget>())
            && self.window.borrow().as_ref().is_none_or(|(w, _)| *w != root)
        {
            let gone = root.connect_unmap(glib::clone!(#[weak(rename_to = inner)] self, move |_| {
                inner.sleep();
                inner.sheets.take();
                inner.pictures.take();
            }));
            if let Some((old, id)) = self.window.replace(Some((root, gone))) {
                old.disconnect(id);
            }
        }
        if self.current.borrow().is_some() && !self.loaded.get() {
            self.start();
        }
    }

    // ─────────────── Pornire și oprire

    fn engine(self: &Rc<Self>) -> webkit6::WebView {
        if let Some(engine) = &*self.engine.borrow() {
            return engine.view.clone();
        }
        let engine = self.build();
        let view = engine.view.clone();
        // Sub bara orizontală.
        view.insert_after(&self.flow, None::<&gtk::Widget>);
        // La construire nu se știa încă pe ce ecran ajunge.
        view.notify("scale-factor");
        self.flow.state().child.replace(Some(view.clone().upcast()));
        self.engine.replace(Some(engine));
        view
    }

    fn build(self: &Rc<Self>) -> Engine {
        let settings = webkit6::Settings::new();
        // Codul aplicației are nevoie de motor; cel din pagină nu pornește niciodată.
        settings.set_enable_javascript(true);
        settings.set_enable_javascript_markup(false);
        settings.set_hardware_acceleration_policy(webkit6::HardwareAccelerationPolicy::Never);
        settings.set_enable_2d_canvas_acceleration(false);
        for off in [
            webkit6::Settings::set_enable_media,
            webkit6::Settings::set_enable_media_stream,
            webkit6::Settings::set_enable_mediasource,
            webkit6::Settings::set_enable_media_capabilities,
            webkit6::Settings::set_enable_encrypted_media,
            webkit6::Settings::set_enable_webaudio,
            webkit6::Settings::set_enable_webgl,
            webkit6::Settings::set_enable_webrtc,
            webkit6::Settings::set_enable_page_cache,
            webkit6::Settings::set_enable_html5_local_storage,
            webkit6::Settings::set_enable_html5_database,
            webkit6::Settings::set_enable_developer_extras,
            webkit6::Settings::set_enable_fullscreen,
            webkit6::Settings::set_enable_site_specific_quirks,
            webkit6::Settings::set_enable_smooth_scrolling,
            webkit6::Settings::set_enable_back_forward_navigation_gestures,
            webkit6::Settings::set_enable_write_console_messages_to_stdout,
            webkit6::Settings::set_allow_file_access_from_file_urls,
            webkit6::Settings::set_allow_universal_access_from_file_urls,
            webkit6::Settings::set_allow_modal_dialogs,
            webkit6::Settings::set_allow_top_navigation_to_data_urls,
            webkit6::Settings::set_javascript_can_access_clipboard,
            webkit6::Settings::set_javascript_can_open_windows_automatically,
        ] {
            off(&settings, false);
        }
        settings.set_default_charset("utf-8");
        // Ca în programele de email; fontconfig alege înlocuitorul.
        settings.set_default_font_family("Arial");
        settings.set_default_font_size(16);

        // Un mesaj care vrea memorie fără sfârșit își pierde procesul, nu calculatorul.
        let mut pressure = webkit6::MemoryPressureSettings::new();
        pressure.set_memory_limit(500);
        pressure.set_kill_threshold(1.6);
        pressure.set_poll_interval(2.0);
        let context = webkit6::WebContext::builder().memory_pressure_settings(&pressure).build();
        // Fără memorie de resurse între mesaje.
        context.set_cache_model(webkit6::CacheModel::DocumentViewer);
        context.set_spell_checking_enabled(false);
        // Fonturile se cer mereu ca de la alt site.
        if let Some(security) = context.security_manager() {
            security.register_uri_scheme_as_cors_enabled(SCHEME);
        }
        let weak = Rc::downgrade(self);
        context.register_uri_scheme(SCHEME, move |request| serve(&weak, request));

        let session = webkit6::NetworkSession::new_ephemeral();
        session.set_tls_errors_policy(webkit6::TLSErrorsPolicy::Fail);
        session.set_persistent_credential_storage_enabled(false);
        if let Some(cookies) = session.cookie_manager() {
            cookies.set_accept_policy(webkit6::CookieAcceptPolicy::Never);
        }
        session.connect_download_started(|_, download| download.cancel());

        let view = webkit6::WebView::builder()
            .web_context(&context)
            .network_session(&session)
            .settings(&settings)
            .default_content_security_policy(faithful::POLICY)
            .build();
        self.connect(&view);

        let net = soup::Session::builder().user_agent("Mozilla/5.0").timeout(15).idle_timeout(20).max_conns(12).max_conns_per_host(6).build();
        // Fără proxy, altfel nu am ști la ce calculator ajunge cererea.
        net.set_proxy_resolver(None::<&gio::ProxyResolver>);
        Engine { view, _context: context, _session: session, net, used: Cell::new(0), process: Cell::new(None) }
    }

    fn connect(self: &Rc<Self>, view: &webkit6::WebView) {
        // Rotița, degetele și fișierele trase nu ajung la WebKit: derulează cititorul, ca peste antet.
        let mut keys = None;
        for controller in view.observe_controllers().iter::<glib::Object>().flatten().filter_map(|c| c.downcast::<gtk::EventController>().ok()) {
            let gesture = controller.is::<gtk::GestureDrag>() || controller.is::<gtk::GestureSwipe>() || controller.is::<gtk::GestureZoom>();
            if gesture || controller.is::<gtk::EventControllerScroll>() || controller.is::<gtk::DropTargetAsync>() {
                controller.set_propagation_phase(gtk::PropagationPhase::None);
            } else if let Ok(key) = controller.downcast::<gtk::EventControllerKey>() {
                keys = Some(key);
            }
        }
        // Vederea ține în ea un câmp de text ascuns; focusul ajuns acolo cu Tab nu ar mai ieși.
        let mut child = view.first_child();
        while let Some(widget) = child {
            widget.set_can_focus(false);
            child = widget.next_sibling();
        }
        let filter = gtk::EventControllerKey::new();
        filter.set_propagation_phase(gtk::PropagationPhase::Capture);
        filter.connect_key_pressed(glib::clone!(#[weak] view, #[weak(rename_to = flow)] self.flow, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, state| {
            use gdk::Key;
            let (shift, control) = (state.contains(gdk::ModifierType::SHIFT_MASK), state.contains(gdk::ModifierType::CONTROL_MASK));
            if control && matches!(key, Key::c | Key::C | Key::Insert) {
                // Fără selecție, WebKit ar goli clipboardul.
                view.evaluate_javascript("getSelection().isCollapsed", Some(WORLD), None, gio::Cancellable::NONE, glib::clone!(#[weak] view, move |none| {
                    if none.is_ok_and(|none| !none.to_boolean()) {
                        view.execute_editing_command("Copy");
                    }
                }));
                return glib::Propagation::Stop;
            }
            // În fereastra principală, Ctrl+A bifează lista și nu ajunge aici.
            if control && !shift && matches!(key, Key::a | Key::A) {
                view.execute_editing_command("SelectAll");
                return glib::Propagation::Stop;
            }
            // Altfel GTK ar muta focusul pe primul buton de sub mesaj, deci la capătul lui.
            let step = match key {
                Key::Up | Key::KP_Up => Some(gtk::ScrollType::StepUp),
                Key::Down | Key::KP_Down => Some(gtk::ScrollType::StepDown),
                _ => None,
            };
            let held = state.intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK) || shift || control;
            if let (Some(step), Some(scroller), false) = (step, flow.scroller(), held) {
                scroller.emit_scroll_child(step, false);
                return glib::Propagation::Stop;
            }
            let side = &flow.state().side;
            let way = match key {
                Key::Left | Key::KP_Left => -60.0,
                Key::Right | Key::KP_Right => 60.0,
                _ => 0.0,
            };
            if way != 0.0 && !held && side.upper() > side.page_size() {
                side.set_value(side.value() + way);
                return glib::Propagation::Stop;
            }
            // WebKit primește doar mersul prin linkuri și selecția; restul sunt tastele cititorului.
            let moves = matches!(key, Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End | Key::Page_Up | Key::Page_Down);
            let own = matches!(key, Key::Tab | Key::ISO_Left_Tab | Key::Return | Key::KP_Enter) || (shift && moves);
            if let Some(keys) = &keys {
                keys.set_propagation_phase(if own && !control { gtk::PropagationPhase::Bubble } else { gtk::PropagationPhase::None });
            }
            glib::Propagation::Proceed
        }));
        view.add_controller(filter);
        // Un clic dă focusul întregii vederi, iar GTK ar derula până la începutul ei.
        let click = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        click.connect_pressed(glib::clone!(#[weak(rename_to = flow)] self.flow, move |_, _, _, _| {
            let viewport = flow.ancestor(gtk::Viewport::static_type()).and_downcast::<gtk::Viewport>();
            if let Some(viewport) = viewport.filter(|v| v.is_scroll_to_focus()) {
                viewport.set_scroll_to_focus(false);
                glib::timeout_add_local_once(Duration::from_millis(60), move || viewport.set_scroll_to_focus(true));
            }
        }));
        view.add_controller(click);

        let content = view.user_content_manager().expect("orice vedere are unul");
        content.connect_script_message_received(None, glib::clone!(#[weak(rename_to = inner)] self, move |_, value| inner.hear(value)));
        content.register_script_message_handler("mail", Some(WORLD));

        view.connect_decide_policy(glib::clone!(#[weak(rename_to = inner)] self, #[upgrade_or] true, move |_, decision, kind| {
            use webkit6::PolicyDecisionType as Type;
            let navigation = decision.downcast_ref::<webkit6::NavigationPolicyDecision>().and_then(|d| d.navigation_action());
            if let (Type::NavigationAction | Type::NewWindowAction, Some(action)) = (kind, navigation) {
                let uri = action.request().and_then(|r| r.uri()).unwrap_or_default();
                let clicked = action.is_user_gesture() || action.navigation_type() == webkit6::NavigationType::LinkClicked;
                if !clicked && kind == Type::NavigationAction && uri == "about:blank" {
                    decision.use_();
                    return true;
                }
                decision.ignore();
                if clicked {
                    inner.follow_link(&uri);
                }
            } else if kind == Type::Response {
                let own = decision.downcast_ref::<webkit6::ResponsePolicyDecision>().and_then(|d| d.request()).and_then(|r| r.uri());
                if own.is_some_and(|u| u == "about:blank" || u.starts_with(SCHEME)) { decision.use_() } else { decision.ignore() }
            } else {
                decision.ignore();
            }
            true
        }));
        view.connect_mouse_target_changed(glib::clone!(#[weak(rename_to = inner)] self, move |_, hit, _| {
            let link = hit.context_is_link().then(|| hit.link_uri()).flatten();
            inner.set_hover(link.filter(|l| !l.starts_with("about:")).map(String::from));
        }));
        // Atributul `title` ar putea arăta altă adresă decât cea adevărată.
        view.connect_query_tooltip(glib::clone!(#[weak(rename_to = inner)] self, #[upgrade_or] false, move |_, _, _, _, tooltip| {
            let link = inner.hovered.borrow();
            let Some(link) = &*link else { return false };
            tooltip.set_text(Some(&faithful::hint(link)));
            true
        }));
        view.connect_context_menu(|_, menu, hit| {
            use webkit6::ContextMenuAction as Action;
            menu.remove_all();
            let add = |action, title: &str| menu.append(&webkit6::ContextMenuItem::from_stock_action_with_label(action, title));
            if let Some(link) = hit.link_uri().filter(|l| hit.context_is_link() && !l.starts_with("about:")) {
                // Cu degetul, adresa adevărată se vede doar aici. Un „_” singur ar fi luat drept literă de scurtătură.
                let address = faithful::hint(&link).replace('_', "__");
                add(Action::CopyLinkToClipboard, &trf!("Copiază {link}", link = address));
            }
            if hit.context_is_image() {
                add(Action::CopyImageToClipboard, tr!("Copiază imaginea"));
            }
            if hit.context_is_selection() {
                add(Action::Copy, tr!("Copiază"));
            }
            add(Action::SelectAll, tr!("Selectează tot"));
            false
        });
        view.connect_permission_request(|_, request| {
            request.deny();
            true
        });
        view.connect_authenticate(|_, request| {
            request.cancel();
            true
        });
        view.connect_run_file_chooser(|_, request| {
            request.cancel();
            true
        });
        view.connect_script_dialog(|_, _| true);
        view.connect_show_notification(|_, _| true);
        view.connect_print(|_, _| true);
        view.connect_enter_fullscreen(|_| true);
        view.connect_web_process_terminated(glib::clone!(#[weak(rename_to = inner)] self, move |_, why| {
            if why != webkit6::WebProcessTerminationReason::TerminatedByApi {
                inner.fail("procesul mesajului s-a oprit");
            }
        }));
        view.connect_is_web_process_responsive_notify(glib::clone!(#[weak(rename_to = inner)] self, move |view| {
            if !view.is_web_process_responsive() {
                inner.fail("procesul mesajului nu mai răspunde");
            }
        }));
    }

    /// Dă mesajul curent lui WebKit, dacă se știe lățimea.
    fn start(self: &Rc<Self>) {
        self.cancel_idle();
        self.loaded.set(false);
        self.ready.set(false);
        let Some(current) = self.current.borrow().clone() else { return };
        let state = self.flow.state();
        state.empty.set(self.flow.scroller().map_or(400, |s| s.vadjustment().page_size() as i32));
        let avail = self.flow.width();
        if avail <= 0 || !self.flow.is_mapped() {
            // `appeared` sau prima așezare îl pornește.
            self.flow.queue_resize();
            return;
        }
        let view = self.engine();
        self.flow.follow_scale();
        if let Some(engine) = &*self.engine.borrow() {
            engine.used.set(engine.used.get() + 1);
        }
        self.began.set(Some(Instant::now()));
        self.stir();
        if self.guard.borrow().is_none() {
            self.guard();
        }
        self.loaded.set(true);
        self.waiting.set(false);
        self.changed.set(true);
        self.down.set(true);
        self.first.set(self.ack.get());
        self.grown.set(0);
        self.moves.set(0);
        let zoom = self.wanted_zoom();
        self.fit.replace(Fit { avail, zoom, need: 0.0, slight: false, tries: 0 });
        if state.shown.get() != imp::Shown::Frozen {
            self.flow.set_wide(avail);
            state.band.set(0);
            state.height.set(state.empty.get());
            state.view.set(self.flow.tall_view());
            self.flow.queue_resize();
        }
        let white = current.sheet.page.white;
        view.set_background_color(&if white { gdk::RGBA::WHITE } else { gdk::RGBA::TRANSPARENT });
        let level = zoom / self.flow.ratio() / self.flow.extra();
        view.set_zoom_level(level);
        if let Some(content) = view.user_content_manager() {
            content.remove_all_scripts();
            content.add_script(&webkit6::UserScript::for_world(
                &format!("const ID={},ASKED={};{SCRIPT}", current.sheet.id, level * f64::from(self.flow.scale().0)),
                webkit6::UserContentInjectedFrames::TopFrame,
                webkit6::UserScriptInjectionTime::End,
                WORLD,
                &[],
                &[],
            ));
        }
        view.load_html(&current.sheet.page.html, None);
        self.stop_timer();
        // Într-un proces folosit așteptăm mai puțin: poate îl ține ocupat mesajul dinainte, iar `fail` pornește altul.
        let reused = self.engine.borrow().as_ref().is_some_and(|e| e.used.get() > 1);
        let timer = glib::timeout_add_local_once(if reused { PATIENCE / 3 } else { PATIENCE }, glib::clone!(#[weak(rename_to = inner)] self, move || {
            inner.timer.take();
            if !inner.ready.get() && inner.flow.is_mapped() {
                inner.fail("mesajul nu s-a desenat la timp");
            }
        }));
        self.timer.replace(Some(timer));
    }

    fn stop_timer(&self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }

    fn cancel_idle(&self) {
        if let Some(idle) = self.idle.take() {
            idle.remove();
        }
    }

    /// Nu se mai vede niciun mesaj HTML: procesele mai așteaptă puțin.
    fn rest(self: &Rc<Self>) {
        self.cancel_idle();
        if self.engine.borrow().is_some() {
            let idle = glib::timeout_add_local_once(IDLE, glib::clone!(#[weak(rename_to = inner)] self, move || {
                inner.idle.take();
                inner.sleep();
            }));
            self.idle.replace(Some(idle));
        }
    }

    fn sleep(&self) {
        self.cancel_idle();
        self.stop_timer();
        if let Some(guard) = self.guard.take() {
            guard.remove();
        }
        self.loaded.set(false);
        let Some(engine) = self.engine.take() else { return };
        if self.ready.replace(false) && let Some(scroller) = self.flow.scroller() {
            self.resume.set(scroller.vadjustment().value());
        }
        self.flow.hide_message();
        self.flow.state().child.take();
        engine.view.terminate_web_process();
        // O fereastră ascunsă își ține minte focusul, iar cu el toată vederea și procesul de rețea.
        if let Some(root) = self.flow.root()
            && root.focus().is_some_and(|f| f == engine.view || f.is_ancestor(&engine.view))
        {
            // Pe zona derulată: fără niciun focus, GTK l-ar pune la întoarcere pe „Mesaj nou”.
            root.set_focus(self.flow.scroller().as_ref());
        }
        engine.view.unparent();
        engine.net.abort();
        drop(engine);
        // Memoria vederii e în bucăți mari, pe care altfel sistemul nu le-ar primi înapoi.
        glib::timeout_add_local_once(Duration::from_secs(1), || {
            #[cfg(target_env = "gnu")]
            // SAFETY: doar întoarce sistemului paginile libere.
            unsafe {
                malloc_trim(0);
            }
        });
    }

    /// Procesul încă lucrează la mesajul primit.
    fn stuck(&self) -> bool {
        self.loaded.get() && !self.ready.get() && self.began.get().is_some_and(|t| t.elapsed() > STUCK)
    }

    fn stir(&self) {
        self.stirred.set(Some(Instant::now()));
        self.work.set(None);
    }

    /// WebKit își verifică memoria rar și doar când nu are de lucru, deci o imagine-capcană ar umple
    /// calculatorul până atunci. Procesul se urmărește de aici: des cât se schimbă ceva, apoi rar.
    fn guard(self: &Rc<Self>) {
        let calm = self.stirred.get().is_some_and(|t| t.elapsed() > Duration::from_secs(10));
        let wait = Duration::from_millis(if calm { 1_000 } else { 100 });
        let guard = glib::timeout_add_local_once(wait, glib::clone!(#[weak(rename_to = inner)] self, move || {
            inner.guard.take();
            match inner.excess() {
                Some(why) => inner.fail(why),
                None if inner.engine.borrow().is_some() => inner.guard(),
                None => {}
            }
        }));
        self.guard.replace(Some(guard));
    }

    fn excess(&self) -> Option<&'static str> {
        let engine = self.engine.borrow();
        let engine = engine.as_ref()?;
        if engine.process.get().is_none() {
            engine.process.set(web_process());
        }
        let process = engine.process.get()?;
        let Some((memory, work)) = usage(process) else {
            // Era cel vechi, care tocmai se oprea: îl căutăm data viitoare pe cel adevărat.
            engine.process.set(None);
            WATCHED.with_borrow_mut(|all| all.retain(|p| *p != process));
            self.work.set(None);
            return None;
        };
        if memory > MOST_MEMORY {
            return Some("mesajul cere prea multă memorie");
        }
        let (since, before) = self.work.get().unwrap_or((Instant::now(), work));
        self.work.set(Some((since, before)));
        if since.elapsed() < MOST_WORK {
            return None;
        }
        self.work.set(None);
        (work - before > 0.9 * since.elapsed().as_secs_f64()).then_some("mesajul ține procesorul ocupat")
    }

    fn fail(self: &Rc<Self>, why: &str) {
        let Some(used) = self.engine.borrow().as_ref().map(|e| e.used.get()) else { return };
        let drawn = self.ready.get();
        eprintln!("mesajul HTML: {why}");
        self.sleep();
        // Cititorul arată deja altceva; textul mesajului căzut nu are ce căuta acolo.
        if self.current.borrow().is_none() {
            return;
        }
        // Poate mesajul dinainte a blocat procesul, deci acesta mai are o încercare într-unul nou.
        if used > 1 && !drawn {
            return self.start();
        }
        self.current.take();
        let failed = self.failed.borrow().clone();
        if let Some(failed) = failed {
            failed();
        }
    }

    // ─────────────── Mărime și loc

    /// Mărimea la care ar sta mesajul dacă are loc.
    fn wanted_zoom(&self) -> f64 {
        self.flow.text()
    }

    fn zoom_view(&self, zoom: f64) {
        if let Some(engine) = &*self.engine.borrow() {
            let level = zoom / self.flow.ratio() / self.flow.extra();
            engine.view.set_zoom_level(level);
            self.run(&format!("rmZoom({})", level * f64::from(self.flow.scale().0)));
        }
    }

    /// Din pixelii vederii în pixeli CSS.
    fn css(&self, v: i32) -> f64 {
        f64::from(v) * self.flow.ratio() / self.fit.borrow().zoom
    }

    fn run(&self, script: &str) {
        if let Some(engine) = &*self.engine.borrow() {
            engine.view.evaluate_javascript(script, Some(WORLD), None, gio::Cancellable::NONE, |_| {});
        }
    }

    /// Mesajele scriptului nostru: „<mesaj> <ce> <numere…>”.
    fn hear(self: &Rc<Self>, value: &javascriptcore::Value) {
        let text = value.to_str();
        let mut parts = text.split(' ');
        let id = parts.next().and_then(|p| p.parse::<u64>().ok());
        if id.is_none() || self.current.borrow().as_ref().map(|c| c.sheet.id) != id || !self.loaded.get() {
            return;
        }
        let what = parts.next().unwrap_or_default();
        let n: Vec<f64> = parts.filter_map(|p| p.parse().ok()).filter(|n: &f64| n.is_finite()).collect();
        let zoom = self.fit.borrow().zoom;
        match (what, n.as_slice()) {
            ("size", [need, inner, height, extra]) => self.sized(*need, *inner, *height, *extra),
            // La prima desenare ajunge orice confirmare a paginii noi: una care își schimbă mereu înălțimea
            // ar avea altfel mereu alta în așteptare.
            ("ack", [n]) if *n == f64::from(self.ack.get()) || (!self.ready.get() && *n > f64::from(self.first.get())) => self.seen(),
            ("read", [y]) => self.read.set(*y),
            ("moved", [y]) => self.keep_place(y * zoom),
            ("focus", [y, tall]) => self.flow.go(y * zoom, tall * zoom),
            ("place", [y]) => self.flow.go(y * zoom, f64::from(self.flow.height())),
            _ => {}
        }
    }

    /// S-a schimbat lățimea cititorului sau e prima așezare.
    fn follow_width(self: &Rc<Self>) {
        let avail = self.flow.width();
        if avail <= 0 || self.current.borrow().is_none() {
            return;
        }
        if !self.loaded.get() {
            return self.start();
        }
        // Fereastra a ajuns pe un ecran cu altă scară.
        if self.flow.follow_scale() || self.fit.borrow().avail != avail {
            self.drag();
            self.refit();
        }
        self.follow();
    }

    /// Fiecare pixel de margine cere tot mesajul din nou: până se oprește, banda e cât ecranul.
    fn drag(self: &Rc<Self>) {
        if !self.ready.get() {
            return;
        }
        let rest = glib::timeout_add_local_once(Duration::from_millis(200), glib::clone!(#[weak(rename_to = inner)] self, move || {
            inner.dragged.take();
            inner.follow();
        }));
        if let Some(old) = self.dragged.replace(Some(rest)) {
            old.remove();
        }
    }

    /// Potrivește din nou mesajul la lățimea de acum.
    fn refit(self: &Rc<Self>) {
        let avail = self.flow.width();
        let zoom = {
            let mut fit = self.fit.borrow_mut();
            let user = self.wanted_zoom();
            if std::mem::take(&mut fit.slight) {
                fit.need = 0.0;
                self.run("rmFree()");
            }
            // Încape din nou: la următoarea îngustare se alege de la început, ca la deschidere.
            if fit.need * user <= f64::from(avail) {
                fit.need = 0.0;
            }
            let wanted = if fit.need > 0.0 { (f64::from(avail) / fit.need).min(user).max(LEAST_FIT) } else { user };
            *fit = Fit { avail, zoom: wanted, need: fit.need, slight: false, tries: 0 };
            wanted
        };
        self.grown.set(0);
        self.moves.set(0);
        self.flow.set_wide(avail);
        self.zoom_view(zoom);
        self.flow.queue_allocate();
        self.run("rmSize()");
    }

    /// Pagina are nevoie de `need` × `height` pixeli CSS, iar acum are `inner` în lățime și e mărită de WebKit
    /// de `extra` ori peste ce i s-a cerut.
    fn sized(self: &Rc<Self>, need: f64, inner: f64, height: f64, extra: f64) {
        let state = self.flow.state();
        if extra > 0.0 && (extra / self.flow.extra() - 1.0).abs() > 0.001 {
            state.extra.set(Some(extra));
            // Pagina răspunde din nou după ce primește mărimea bună, fără lățimea ținută pentru cea greșită.
            self.run("rmFree()");
            return self.refit();
        }
        let mut fit = self.fit.borrow_mut();
        let avail = f64::from(fit.avail);
        let least = LEAST_FIT;
        if need > inner + 1.0 && fit.tries < 6 {
            // Măsurat înainte ca pagina să primească mărimea cerută ultima dată: vine alt răspuns după ea.
            if (inner * fit.zoom - f64::from(state.wide.get())).abs() > 3.0 {
                return;
            }
            fit.slight |= fit.need == 0.0 && need <= inner * 1.15;
            fit.tries += 1;
            fit.need = need;
            let zoom = (avail / need).clamp(least, fit.zoom);
            if zoom < fit.zoom - 0.00001 {
                fit.zoom = zoom;
                self.zoom_view(zoom);
                return;
            }
            // Nici așa nu încape: vederea se lățește și se derulează pe orizontală.
            let wide = (need * fit.zoom).ceil() as i32;
            if wide > state.wide.get() {
                self.flow.set_wide(wide.min(12_000));
                return;
            }
        }
        let height = (height * fit.zoom).clamp(1.0, MAX_HEIGHT).ceil() as i32;
        drop(fit);
        if self.ready.get() && height == state.height.get() {
            return;
        }
        if height > state.height.get() && self.ready.get() {
            // O pagină care crește odată cu vederea ei nu s-ar opri niciodată.
            if self.grown.replace(self.grown.get() + 1) > 200 {
                return;
            }
        }
        state.height.set(height);
        self.flow.queue_resize();
        self.arrange(true);
    }

    /// S-a schimbat ceva deasupra locului citit (o imagine venită târziu, altă lățime, altă mărime):
    /// cititorul se derulează cu tot atât, iar rândul citit rămâne unde era.
    fn keep_place(self: &Rc<Self>, now: f64) {
        let by = (now - self.read.replace(now)).round();
        let (Some(scroller), Some((top, _))) = (self.flow.scroller(), self.flow.visible()) else { return };
        if by == 0.0 || top <= 0 || !self.ready.get() {
            return;
        }
        // Un mesaj care își tot schimbă înălțimea ar ține pe loc și imaginea, și derularea.
        if self.moves.replace(self.moves.get() + 1) > 200 {
            return;
        }
        let state = self.flow.state();
        self.flow.freeze();
        self.changed.set(true);
        state.nudge.set(state.nudge.get() + by as f32);
        // Până arată WebKit noua așezare.
        self.ack.set(self.ack.get() + 1);
        self.waiting.set(true);
        self.run(&format!("rmShown({},{})", self.ack.get(), self.css(state.view.get())));
        let place = scroller.vadjustment();
        // Înălțimea nouă ajunge la bara de derulare abia la așezarea următoare.
        place.set_upper(place.upper().max(place.value() + by + place.page_size()));
        self.moving.set(true);
        place.set_value(place.value() + by);
        self.moving.set(false);
    }

    /// Banda care trebuie desenată: începutul și înălțimea ei. Se mută mult înainte să se vadă capătul,
    /// iar cea nouă are loc mai ales în direcția mersului.
    fn place_band(tall: i32, (top, page): (i32, i32), (band, view): (i32, i32), down: bool, margin: i32, near: i32) -> (i32, i32) {
        let room = page + 2 * margin;
        let wanted = if tall <= room + margin { tall } else { room };
        let last = tall - wanted;
        let above = band > 0 && top < band + if down { 0 } else { near };
        let below = band < last && top + page > band + view - if down { near } else { 0 };
        let to = if below {
            top - margin / 4
        } else if above {
            top + page + margin / 4 - wanted
        } else {
            band
        };
        (to.clamp(0, last), wanted)
    }

    fn follow(self: &Rc<Self>) {
        // Altfel un mesaj care se mișcă singur ar părea mereu derulat de cineva.
        if !self.moving.get() {
            self.stir();
        }
        if self.ready.get() {
            let pause = glib::timeout_add_local_once(Duration::from_millis(120), glib::clone!(#[weak(rename_to = inner)] self, move || {
                inner.pause.take();
                if let Some((top, _)) = inner.flow.visible().filter(|_| inner.ready.get() && !inner.waiting.get()) {
                    let zoom = inner.fit.borrow().zoom;
                    inner.run(&format!("rmRead({},{},{zoom})", f64::from(top) / zoom, inner.flow.state().wide.get()));
                }
            }));
            if let Some(old) = self.pause.replace(Some(pause)) {
                old.remove();
            }
        }
        if let Some((top, _)) = self.flow.visible() {
            let was = self.was.replace(top);
            if top != was {
                self.down.set(top > was);
            }
        }
        if self.ready.get() && !self.waiting.get() && self.flow.state().taken.get() {
            self.arrange(false);
        }
        self.flow.queue_draw();
        let state = self.flow.state();
        if state.wide.get() > self.flow.width() && let Some((top, page)) = self.flow.visible() {
            let at = top + page;
            if state.bar_at.replace(at) != at {
                self.flow.queue_allocate();
            }
        }
    }

    /// Alege partea desenată; o mută doar când cea vizibilă se apropie de capătul ei.
    fn arrange(self: &Rc<Self>, resized: bool) {
        let state = self.flow.state();
        let (top, page) = self.flow.visible().unwrap_or((0, state.empty.get()));
        let small = |v: i32| (f64::from(v) / self.flow.ratio()) as i32;
        let band = state.band.get();
        // La deschidere vederea e cât ecranul, deci ce se vede e deja desenat: apare imediat, iar restul
        // benzii se cere după aceea.
        if !self.ready.get() && band == 0 && top <= 0 && small(top + page) <= state.view.get() {
            self.changed.set(true);
            self.waiting.set(true);
            self.ack.set(self.ack.get() + 1);
            return self.run(&format!("rmShown({},{})", self.ack.get(), self.css(state.view.get())));
        }
        let (margin, near) = if self.dragged.borrow().is_some() { (120, 40) } else { (MARGIN, NEAR) };
        let (to, view) = Self::place_band(self.flow.tall_view(), (small(top), small(page)), (band, state.view.get()), self.down.get(), small(margin), small(near));
        if to == band && view == state.view.get() && !resized {
            return;
        }
        // S-a schimbat doar înălțimea: o mutare cerută deja își așteaptă mai departe confirmarea ei.
        if self.ready.get() && to == band && view == state.view.get() {
            return self.flow.queue_allocate();
        }
        if self.ready.get() {
            self.flow.freeze();
        }
        self.changed.set(self.changed.get() || resized);
        self.ack.set(self.ack.get() + 1);
        self.waiting.set(true);
        let n = self.ack.get();
        state.band.set(to);
        state.view.set(view);
        self.flow.queue_allocate();
        if to != band {
            // WebKit derulează numai la pixeli întregi și taie restul.
            self.run(&format!("rmGo({n},{})", self.css(to) + 0.1 * self.css(1)));
        } else {
            self.run(&format!("rmShown({n},{})", self.css(view)));
        }
    }

    /// WebKit a desenat ce s-a cerut ultima dată.
    fn seen(self: &Rc<Self>) {
        self.waiting.set(false);
        self.flow.live(!self.changed.take());
        if !self.ready.replace(true) {
            self.stop_timer();
            self.flow.queue_resize();
            let back = self.resume.take();
            if back > 0.0 && let Some(scroller) = self.flow.scroller() {
                let place = scroller.vadjustment();
                // Înălțimea nouă ajunge la bara de derulare abia la așezarea următoare.
                place.set_upper(place.upper().max(back + place.page_size()));
                place.set_value(back);
            }
        }
        // Între timp cititorul s-a putut derula mai departe.
        self.flow.add_tick_callback(glib::clone!(#[weak(rename_to = inner)] self, #[upgrade_or] glib::ControlFlow::Break, move |flow, _| {
            if inner.ready.get() && !flow.state().taken.get() {
                flow.queue_draw();
                return glib::ControlFlow::Continue;
            }
            inner.follow();
            glib::ControlFlow::Break
        }));
    }

    // ─────────────── Linkuri

    fn set_hover(&self, link: Option<String>) {
        if *self.hovered.borrow() != link {
            (self.hover_link)(link.as_deref().map(faithful::hint).as_deref());
            self.hovered.replace(link);
        }
    }

    fn follow_link(&self, uri: &str) {
        match uri.strip_prefix("about:blank#") {
            Some(name) => {
                let name = glib::Uri::unescape_string(name, None).unwrap_or_default();
                self.run(&format!("rmPlace({})", quoted(&name)));
            }
            None if ["https://", "http://", "mailto:"].iter().any(|s| uri.starts_with(s)) => (self.open_link)(uri),
            None => {}
        }
    }
}

/// Procesul de pagină pornit de noi pe care nu-l urmărește încă nimeni. None și în Flatpak, unde nu
/// se văd procesele; acolo rămâne limita lui WebKit.
fn web_process() -> Option<u32> {
    let children = |pid: &str| -> Vec<String> {
        let threads = std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten();
        let lists = threads.filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok());
        lists.flat_map(|l| l.split_whitespace().map(String::from).collect::<Vec<_>>()).collect()
    };
    let mut next = children("self");
    while let Some(pid) = next.pop() {
        if std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|n| n.starts_with("WebKitWebProc")) {
            let free = pid.parse().ok().filter(|p| WATCHED.with_borrow(|all| !all.contains(p)));
            if let Some(pid) = free {
                WATCHED.with_borrow_mut(|all| all.push(pid));
                return Some(pid);
            }
        }
        next.extend(children(&pid));
    }
    None
}

/// Memoria proprie a unui proces, în octeți, și secundele de lucru. None dacă s-a oprit.
fn usage(pid: u32) -> Option<(u64, f64)> {
    let memory = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let mut pages = memory.split(' ').skip(1).filter_map(|n| n.parse::<u64>().ok());
    let all = pages.next().filter(|n| *n > 0)?;
    let own = all.saturating_sub(pages.next()?);
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let ticks: u64 = stat.rsplit_once(')')?.1.split_whitespace().skip(11).take(2).filter_map(|n| n.parse::<u64>().ok()).sum();
    Some((own * 4096, ticks as f64 / 100.0))
}

/// Un text ca valoare JavaScript.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.encode_utf16() {
        out.push_str(&format!("\\u{c:04x}"));
    }
    out.push('"');
    out
}

// ───────────────────────────── Imaginile ─────────────────────────────

fn refuse(request: &webkit6::URISchemeRequest) {
    request.finish_error(&mut glib::Error::new(gio::IOErrorEnum::NotFound, "nu se încarcă"));
}

/// Singurul loc prin care pagina primește ceva. `rm-mail:<mesaj>/c<n>` e o imagine din mesaj,
/// `rm-mail:<mesaj>/<n>` una din internet, de pe lista făcută la curățare.
fn serve(inner: &Weak<Inner>, request: &webkit6::URISchemeRequest) {
    let Some(inner) = inner.upgrade() else { return refuse(request) };
    let current = inner.current.borrow().clone();
    let uri = request.uri().unwrap_or_default();
    let place = uri.strip_prefix(SCHEME).and_then(|u| u.strip_prefix(':')).and_then(|u| u.split_once('/'));
    let (Some(current), Some((id, what))) = (current, place) else { return refuse(request) };
    if id.parse() != Ok(current.sheet.id) {
        return refuse(request);
    }
    if let Some(at) = what.strip_prefix('c') {
        return match at.parse::<usize>().ok().and_then(|at| current.inline.get(at)) {
            Some((mime, data)) => answer(request, &by_day(&current, data.clone(), mime), mime),
            None => refuse(request),
        };
    }
    let resource = what.parse::<usize>().ok().and_then(|at| current.sheet.resources.borrow().get(at).cloned());
    let Some(resource) = resource.filter(|r| current.allowed.get() && !r.url.is_empty()) else { return refuse(request) };
    let Some(net) = inner.engine.borrow().as_ref().map(|e| e.net.clone()) else { return refuse(request) };
    let known = inner.pictures.borrow().find(&resource.url);
    if let Some((data, mime)) = known {
        return give(request, &current, &resource, data, &mime);
    }
    let request = request.clone();
    let weak = Rc::downgrade(&current);
    let keeper = Rc::downgrade(&inner);
    let early = current.from.saturating_duration_since(Instant::now());
    let task = glib::spawn_future_local(async move {
        // Oprit odată cu mesajul, dacă între timp se trece la altul.
        if !early.is_zero() {
            glib::timeout_future(early).await;
        }
        let load = fetch(&net, &resource, &weak);
        // Stilurile țin pagina pe loc, deci nu le așteptăm mult.
        let limit = if resource.kind == Kind::Style { 1 } else { 45 };
        let found = glib::future_with_timeout(Duration::from_secs(limit), load).await.ok().flatten();
        let (Some((data, mime)), Some(current)) = (found, weak.upgrade()) else { return refuse(&request) };
        if let Some(inner) = keeper.upgrade() {
            inner.pictures.borrow_mut().add(&resource.url, &data, &mime);
        }
        give(&request, &current, &resource, data, &mime);
    });
    let mut tasks = current.tasks.borrow_mut();
    tasks.push(task);
}

/// Dă paginii ce a cerut din internet.
fn give(request: &webkit6::URISchemeRequest, current: &Current, resource: &Resource, data: glib::Bytes, mime: &str) {
    if resource.kind != Kind::Style {
        return answer(request, &by_day(current, data, mime), mime);
    }
    if let Some(css) = current.sheet.styles.borrow().get(&resource.url) {
        return answer(request, css, "text/css");
    }
    let mut all = current.sheet.resources.borrow_mut();
    let (css, more) = faithful::sheet(&String::from_utf8_lossy(&data), current.sheet.id, all.len(), current.sheet.page.look);
    all.extend(more);
    let css = glib::Bytes::from_owned(css.into_bytes());
    answer(request, &css, "text/css");
    current.sheet.styles.borrow_mut().insert(resource.url.clone(), css);
}

/// Pe cardul alb, desenele rămân în varianta lor de zi.
fn by_day(current: &Current, data: glib::Bytes, mime: &str) -> glib::Bytes {
    if current.sheet.page.look != Look::Light || !mime.starts_with("image/svg") {
        return data;
    }
    match std::str::from_utf8(&data).map(faithful::daylight) {
        Ok(std::borrow::Cow::Owned(svg)) => glib::Bytes::from_owned(svg.into_bytes()),
        _ => data.clone(),
    }
}

fn answer(request: &webkit6::URISchemeRequest, data: &glib::Bytes, mime: &str) {
    let stream = gio::MemoryInputStream::from_bytes(data);
    let response = webkit6::URISchemeResponse::new(&stream, data.len() as i64);
    response.set_content_type(mime.split(';').next().unwrap_or_default().trim());
    let headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
    headers.append("Access-Control-Allow-Origin", "*");
    // Adresele sunt altele la fiecare mesaj, deci nimic nu trece de la unul la altul.
    headers.append("Cache-Control", "max-age=3600");
    response.set_http_headers(headers);
    request.finish_with_response(&response);
}

/// Aduce o resursă: doar GET prin https, fără cookie-uri și fără să spună de unde vine cererea.
async fn fetch(net: &soup::Session, resource: &Resource, current: &Weak<Current>) -> Option<(glib::Bytes, String)> {
    let mut url = resource.url.clone();
    let most = if resource.kind == Kind::Style { MAX_SHEET } else { MAX_FILE };
    for _ in 0..6 {
        let host = faithful::host(&url).filter(|h| faithful::public_name(h))?.trim_matches(['[', ']']).to_owned();
        if host.parse::<std::net::IpAddr>().is_err() {
            let found = gio::Resolver::default().lookup_by_name_future(&host).await.ok()?;
            if found.is_empty() || !found.iter().all(|a| address(a).is_some_and(faithful::public)) {
                return None;
            }
        }
        let message = soup::Message::new("GET", &url).ok()?;
        message.set_flags(soup::MessageFlags::NO_REDIRECT);
        let accept = match resource.kind {
            Kind::Image => "image/webp,image/avif,image/svg+xml,image/*;q=0.8,*/*;q=0.5",
            Kind::Font => "font/woff2,font/woff,font/ttf,*/*;q=0.5",
            Kind::Style => "text/css,*/*;q=0.1",
        };
        message.request_headers()?.replace("Accept", accept);
        let sent = gio::GioFuture::new(net, glib::clone!(#[strong] message, move |net, stop, send| {
            // Numele se poate schimba între verificare și conectare: contează calculatorul la care s-a ajuns.
            // (`connect_network_event` din crate cade când conexiunea lipsește, la primele evenimente.)
            let watch = glib::closure_local!(#[strong] stop, move |_: soup::Message, event: gio::SocketClientEvent, connection: Option<gio::IOStream>| {
                if event == gio::SocketClientEvent::Connected {
                    let remote = connection.and_downcast::<gio::SocketConnection>().and_then(|c| c.remote_address().ok());
                    let remote = remote.and_downcast::<gio::InetSocketAddress>().and_then(|a| address(&a.address()));
                    if !remote.is_some_and(faithful::public) {
                        stop.cancel();
                    }
                }
            });
            message.connect_closure("network-event", false, watch);
            net.send_async(&message, glib::Priority::DEFAULT_IDLE, Some(stop), move |result| send.resolve(result));
        }));
        let stream = sent.await.ok()?;
        let headers = message.response_headers()?;
        let status = message.status_code();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let next = headers.one("Location")?;
            let next = glib::Uri::resolve_relative(Some(&url), &next, glib::UriFlags::ENCODED).ok()?;
            url = faithful::remote(&next)?;
            continue;
        }
        if status != 200 || headers.content_length() > most as i64 {
            return None;
        }
        let mime = headers.one("Content-Type").map(String::from).unwrap_or_default();
        let kind = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        // O pagină de eroare sau de autentificare nu e o imagine.
        if matches!(kind.as_str(), "text/html" | "application/xhtml+xml" | "application/json") || kind.contains("javascript") {
            return None;
        }
        let mut data = Vec::new();
        loop {
            let part = stream.read_bytes_future(64 << 10, glib::Priority::DEFAULT_IDLE).await.ok()?;
            if part.is_empty() {
                break;
            }
            data.extend_from_slice(&part);
            let current = current.upgrade()?;
            current.received.set(current.received.get() + part.len());
            if data.len() > most || current.received.get() > MAX_TOTAL {
                return None;
            }
        }
        let mime = if kind.is_empty() { "application/octet-stream".into() } else { kind };
        return Some((glib::Bytes::from_owned(data), mime));
    }
    None
}

fn address(address: &gio::InetAddress) -> Option<std::net::IpAddr> {
    address.to_str().split('%').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_band_runs_ahead_and_does_not_swing_back() {
        let place = |top, at, down| Inner::place_band(30_000, (top, 1000), at, down, 900, 600);
        let mut at = place(0, (0, 0), true);
        assert_eq!(at, (0, 2800));
        let mut moves = 0;
        // În jos până la capăt și înapoi, câte 60 de pixeli: partea vizibilă e mereu acoperită.
        for (top, down) in (0..=29_000).step_by(60).map(|t| (t, true)).chain((0..=29_000).rev().step_by(60).map(|t| (t, false))) {
            let next = place(top, at, down);
            assert!(next.0 <= top && next.0 + next.1 >= top + 1000, "{top} {next:?}");
            assert_eq!(place(top, next, down), next);
            moves += u32::from(next != at);
            at = next;
        }
        assert!(moves < 75, "{moves}");
        // Un salt, și un mesaj scurt.
        assert_eq!(place(29_000, (0, 2800), true), (27_200, 2800));
        assert_eq!(Inner::place_band(3500, (500, 1000), (0, 3500), true, 900, 600), (0, 3500));
    }
    fn sheet(id: u64, size: usize) -> Rc<Sheet> {
        Sheet::new(id, id, Page { html: "x".repeat(size), look: Look::Light, white: true, resources: Vec::new() })
    }

    #[test]
    fn prepared_pages_stay_few_and_the_wanted_one_stays_longest() {
        let mut sheets = Sheets::default();
        for id in 1..=8 {
            sheets.add(Some(id), sheet(id as u64, 10));
        }
        assert_eq!(sheets.ready.len(), MOST_PAGES);
        assert!(sheets.find(1).is_none() && sheets.find(3).is_some());
        // Căutată, a treia e acum cea mai nouă.
        sheets.add(Some(9), sheet(9, 10));
        assert!(sheets.find(4).is_none() && sheets.find(3).is_some());
        // Alt conținut al aceluiași mesaj îl înlocuiește.
        sheets.add(Some(9), sheet(90, 10));
        assert!(sheets.find(9).is_none() && sheets.find(90).is_some());
        // Una mare le dă afară pe celelalte, dar rămâne ea.
        sheets.add(None, sheet(100, MOST_TEXT + 1));
        assert_eq!(sheets.ready.len(), 1);
    }

    #[test]
    fn kept_pictures_have_a_limit() {
        let mut pictures = Pictures::default();
        let data = |size: usize| glib::Bytes::from_owned(vec![0u8; size]);
        for n in 0..10 {
            pictures.add(&format!("https://a.example/{n}"), &data(MOST_PICTURES / 5), "image/png");
        }
        assert_eq!(pictures.0.len(), 5);
        assert!(pictures.find("https://a.example/9").is_some() && pictures.find("https://a.example/0").is_none());
        pictures.add("https://a.example/9", &data(1), "image/gif");
        assert_eq!(pictures.find("https://a.example/9").unwrap().1, "image/gif");
        pictures.add("https://a.example/mare", &data(MOST_PICTURES / 2), "image/png");
        assert_eq!(pictures.0.len(), 5);
    }
}
