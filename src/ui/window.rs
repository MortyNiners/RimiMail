//! Fereastra principală: leagă bara laterală, lista și mesajul deschis de date.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use async_channel::{Receiver, Sender};
use gtk::{gio, glib};

use super::account_window::{AccountWindow, Action};
use super::composer::Composer;
use super::filters::Filters;
use super::folder_menu;
use super::glass::{Glass, GlassHost, Optics};
use super::group_row::{GroupRow, Press};
use super::list_choice::{self, ListChoice};
use super::motion::ListStage;
use super::notices::Notices;
use super::opened::{Fetching, Guest};
use super::own_window::OwnWindow;
use super::picking::{Act, Filling, Picks, Summary};
use super::places;
use super::preferences::{self, Preferences};
use super::previews::Likely;
use super::reader::{Ask, Reader};
use super::row::{Click, MessageRow};
use super::sections::{self, Item, Row, Sections, Slot};
use super::seeking::{self, Seeking, Stage};
use super::sending::Held;
use super::shell::{Mode, Shell};
use super::sidebar::{self, Sidebar, View};
use super::split::{self, Split};
use super::triage::Undo;
use super::{attachments, date, row, widgets};
use crate::ai;
use crate::engine::{self, AiAnswer, Command, Event, State};
use crate::imap::MailError;
use crate::invite::Answer;
use crate::login::Login;
use crate::model::{Account, Filter, Folder, Kind, Mark, Message, Role, Scope, Sort};
use crate::provider::Provider;
use crate::rules::Rule;
use crate::settings::{ListLook, Settings, Theme};
use crate::store::Store;
use crate::tray::Tray;
use crate::{i18n, system, text};

/// Cât așteaptă oprirea o copie pentru Trimise când nu e conexiune. Cu una vie, o copie mare
/// poate încă să urce, deci așteptarea se repetă.
const COPY_SECONDS: u32 = 30;
const COPY_ROUNDS: u32 = 20;

/// Sub atâtea rezultate, căutarea se poate întinde în toate dosarele, iar lista nu se poate
/// derula până la capăt ca să ceară mesaje mai vechi.
const FEW: usize = 10;
/// La fel, în lista inteligentă, unde sute de mesaje pot sta în câteva rânduri.
const FEW_ROWS: usize = 40;

/// Se citesc cu `i18n::of`.
pub(super) const SORTS: [(Sort, &str); 5] = [
    (Sort::Newest, mark!("Cele mai noi")),
    (Sort::Oldest, mark!("Cele mai vechi")),
    (Sort::Unread, mark!("Necitite întâi")),
    (Sort::Sender, mark!("Expeditor")),
    (Sort::Subject, mark!("Subiect")),
];

/// Câte mesaje are lista, sub titlu.
#[derive(Debug, Default)]
struct Counts {
    messages: String,
    /// Zero și când nu e loc sau rost să se spună.
    unread: usize,
}

impl Counts {
    /// „1.610 mesaje, 2 necitite”
    fn whole(&self) -> String {
        match self.unread {
            0 => self.messages.clone(),
            n => trf!("{first}, {second}", first = self.messages, second = text::unread(n)),
        }
    }

    /// „2 necitite”
    fn short(&self) -> String {
        if self.unread > 0 { text::unread(self.unread) } else { self.messages.clone() }
    }
}

/// Ce scrie pe linia de sub filtre; se reface doar când se schimbă.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Extra {
    loading: bool,
    wide: bool,
    everywhere: bool,
    older: bool,
    /// Tot ce e aici e bifat, dar pe server sunt mai multe: câte aici, câte acolo.
    partly: Option<(usize, usize)>,
    /// „Descarcă și restul” e în curs.
    filling: bool,
    /// S-a căutat doar în ce e descărcat, iar pe server sunt mai multe.
    local: bool,
    server: seeking::Reach,
}

/// O acțiune a ferestrei, legată de un buton sau de o scurtătură.
pub(super) type Run = fn(&Rc<Window>);
pub(super) type BoxedRun = Box<dyn Fn(&Rc<Window>)>;

const MIN_WIDTH: i32 = 384;
const ROW_HEIGHT: f64 = 72.0;

pub struct Window {
    pub window: adw::ApplicationWindow,
    pub(super) app: adw::Application,
    /// Modul demo nu atinge setările și sistemul utilizatorului.
    pub(super) demo: bool,
    pub(super) store: RefCell<Store>,
    pub(super) settings: RefCell<Settings>,
    pub(super) commands: Sender<Command>,
    pub(super) accounts: RefCell<Vec<Account>>,
    pub(super) folders: RefCell<Vec<Folder>>,
    /// Dosarele cerute motorului, cu cererile lor în ordine; true înseamnă mesaje mai vechi.
    pub(super) pending: RefCell<HashMap<i64, Vec<bool>>>,
    /// Dosarele care nu s-au putut actualiza, cu același semn.
    pub(super) broken: RefCell<HashMap<i64, (bool, MailError)>>,
    /// Căutarea de acum se face în toate dosarele.
    pub(super) wide: Cell<bool>,
    pub(super) seeking: RefCell<Seeking>,
    /// Câte mesaje are lista de acum și câte arată cel mult, când s-a ajuns la capătul ei.
    pub(super) loaded: Cell<usize>,
    pub(super) most: Cell<usize>,
    extra: Cell<Extra>,
    /// Lista a ajuns la capăt; se verifică imediat dacă a rămas acolo.
    pub(super) at_end: Cell<bool>,
    /// A câta potrivire a începutului listei; doar ultima contează.
    pub(super) reveal: Cell<u32>,
    /// Lista e pe drum spre început.
    revealing: Cell<bool>,
    /// Descărcările în curs, după numărul lor.
    pub(super) fetching: RefCell<HashMap<u64, Fetching>>,
    pub(super) ticket: Cell<u64>,
    pub(super) states: RefCell<HashMap<i64, engine::State>>,
    /// Prima sincronizare a unui cont: descărcate, total.
    pub(super) progress: RefCell<HashMap<i64, (usize, usize)>>,
    pub(super) last_sync: RefCell<Option<glib::DateTime>>,
    /// Mesajul afișat acum.
    pub(super) opened: Cell<Option<i64>>,
    /// Mesajul afișat, când a fost ales din conversație și nu e în listă.
    pub(super) guest: RefCell<Option<Guest>>,
    /// Mesajele deschise în ferestrele lor.
    pub(super) own: RefCell<Vec<Rc<OwnWindow>>>,
    /// Mesajele trimise care încă se pot opri.
    pub(super) held: RefCell<Vec<Held>>,
    /// Răspunsurile la invitații care încă nu au ajuns: ciorna, apoi mesajul cu invitația.
    pub(super) answering: RefCell<HashMap<i64, (i64, Answer)>>,
    /// Dosarul cerut serverului: contul și numele.
    pub(super) new_folder: RefCell<Option<(i64, String)>>,
    /// Mesajele pentru care s-a cerut deja rândul de sub subiect.
    pub(super) previewed: RefCell<HashSet<i64>>,
    pub(super) rest_timer: RefCell<Option<glib::SourceId>>,
    /// Mesajele care vor fi deschise probabil.
    pub(super) likely: Likely,
    /// Mesajul ales de aplicație după o ștergere nu se marchează citit.
    pub(super) quiet: Cell<bool>,
    pub(super) read_timer: RefCell<Option<glib::SourceId>>,
    /// Citite cât filtrul „Necitite” e activ: rămân în listă până se schimbă filtrul.
    pub(super) keep: RefCell<Vec<i64>>,
    /// Rămase fără stea cât lista e deschisă. Separat de `keep`, care le-ar urca la „Necitite”.
    pub(super) unstarred: RefCell<Vec<i64>>,
    /// Lista inteligentă: marcate necitite cât se vede ea; rămân printre cele văzute.
    pub(super) left: RefCell<Vec<i64>>,
    /// Lista inteligentă: mesajele deschise de când se vede ea; rămân la vedere și într-un grup închis.
    pub(super) stay: RefCell<Vec<i64>>,
    /// Câte mesaje s-au cerut într-un grup deschis, unde nu ajung cele dintâi.
    pub(super) limits: RefCell<Vec<(Kind, usize)>>,
    /// Lista de pe ecran e cea inteligentă.
    laid: Cell<ListLook>,
    /// Ce arăta lista ultima dată; altceva înseamnă o listă nouă, de la început.
    pub(super) shown: RefCell<Option<(View, Filter)>>,
    /// Selecția multiplă; None înseamnă că nu e pornită.
    pub(super) picked: RefCell<Option<Picks>>,
    /// „Descarcă și restul” e în curs.
    pub(super) filling: RefCell<Option<Filling>>,
    /// A câta oară se schimbă bifele de pe rânduri; doar ultima contează.
    pub(super) ticks: Cell<u32>,
    /// Mesajele trase acum cu mouse-ul.
    pub(super) dragged: RefCell<Vec<Message>>,
    /// Mutările care se mai pot anula, cu momentul până la care se poate.
    pub(super) undo: RefCell<Vec<Undo>>,
    /// Confirmarea ultimei ștergeri definitive.
    pub(super) deleted: RefCell<Option<adw::Toast>>,
    /// Tasta ținută apăsată: o repetare nu mai mută încă un mesaj.
    pub(super) repeat: Cell<Option<gtk::gdk::Key>>,
    /// Când a mutat ultimul clic; al doilea dintr-un dublu clic ar nimeri mesajul următor.
    pub(super) clicked: Cell<Option<std::time::Instant>>,
    /// Ziua în care s-a făcut lista; „Azi” și „Ieri” se schimbă la miezul nopții.
    pub(super) day: Cell<Option<i64>>,
    /// S-a cerut oprirea, dar mai pleacă un mesaj sau o copie. Fereastra e doar ascunsă.
    pub(super) quitting: Cell<bool>,
    /// Copii care sunt pe drum spre Trimise.
    pub(super) copies: Cell<u32>,
    pub(super) copy_timer: RefCell<Option<glib::SourceId>>,
    pub(super) composers: RefCell<Vec<Rc<Composer>>>,
    pub(super) preferences: RefCell<Option<Rc<Preferences>>>,
    pub(super) reload_pending: Cell<bool>,
    /// Motorul a schimbat mesajele de la ultima reîncărcare.
    news: Cell<bool>,
    /// Rândul de sub titlul listei, întreg.
    counts: RefCell<Counts>,
    pub(super) choice: Rc<ListChoice>,
    /// Notificările care se văd acum.
    pub(super) notices: RefCell<Notices>,
    /// Iconița din bara de sus, dacă e pornită.
    pub(super) tray: RefCell<Option<Rc<Tray>>>,
    pub(super) tray_pending: Cell<bool>,
    pub(super) setup: RefCell<Option<Rc<AccountWindow>>>,
    pub(super) toasts: adw::ToastOverlay,
    pub(super) shell: Rc<Shell>,
    pub(super) inner: adw::NavigationSplitView,
    pub(super) split: Rc<Split>,
    /// Lățimile la care dispare câte o coloană; depind de lățimea listei.
    pub(super) breakpoints: RefCell<Vec<(Mode, adw::Breakpoint)>>,
    /// În dreapta: mesajul deschis sau rezumatul celor bifate.
    pub(super) pages: gtk::Stack,
    pub(super) summary: Summary,
    pub(super) sidebar: Rc<Sidebar>,
    pub(super) filters: Rc<Filters>,
    pub(super) reader: Reader,
    pub(super) list: ListPane,
}

/// Coloana cu lista de mesaje.
pub(super) struct ListPane {
    pub(super) widget: gtk::Box,
    pub(super) menu: gtk::Button,
    pub(super) close: Glass,
    pub(super) head: gtk::Stack,
    pub(super) title: gtk::Label,
    pub(super) subtitle: gtk::Label,
    pub(super) clear: gtk::Button,
    pub(super) tools: gtk::Box,
    /// Titlul, ca buton pentru felul listei, și săgeata lui.
    name: gtk::Button,
    arrow: gtk::Image,
    pub(super) search_button: gtk::Button,
    pub(super) sort_button: gtk::Button,
    /// Ce se face cu tot dosarul.
    pub(super) more: gtk::Button,
    pub(super) search: gtk::Entry,
    pub(super) search_close: gtk::Button,
    pub(super) pick_button: gtk::Button,
    pub(super) pick_title: gtk::Label,
    pub(super) pick_close: gtk::Button,
    /// „toate”, cu bifa lui.
    pub(super) pick_every: gtk::Button,
    pub(super) pick_tick: gtk::Box,
    /// În ordinea din `picking::Act::ALL`.
    pub(super) pick_actions: [gtk::Button; 7],
    /// Scurtăturile de sub butoane, unde au loc.
    pub(super) pick_hint: gtk::Label,
    /// Rândul de sub titlu: filtrele sau comenzile pentru cele bifate.
    pub(super) second: gtk::Stack,
    pub(super) bands: gtk::Box,
    /// Linia discretă de sub benzi: mesaje mai vechi, căutare în toate dosarele.
    pub(super) extra: adw::WrapBox,
    /// Bara de deasupra listei, pe sub care trec mesajele.
    pub(super) bar: gtk::Box,
    /// Invizibil; spune când se schimbă înălțimea barei.
    pub(super) probe: gtk::DrawingArea,
    pub(super) stack: gtk::Stack,
    /// Desenează schimbările listei: rânduri plecate, venite, altă listă.
    stage: ListStage,
    pub(super) scroller: gtk::ScrolledWindow,
    pub(super) model: gio::ListStore,
    pub(super) selection: gtk::SingleSelection,
    /// Ordinea listei de acum, pentru titlurile grupurilor.
    pub(super) sort: Rc<Cell<Sort>>,
}

/// Dosarele din care vine lista unui element din bara laterală.
pub(super) fn scope_of(view: View) -> Scope {
    match view {
        View::Starred => Scope::Everywhere,
        View::Snoozed => Scope::Snoozed,
        View::Common(role) => Scope::Role(role),
        View::Folder(id) => Scope::Folder(id),
        View::Inbox(_) | View::Drafts => Scope::default(),
    }
}

/// Citirile din baza locală nu ar trebui să eșueze; dacă o fac, arătăm gol, nu închidem.
pub(super) fn or_default<T: Default>(result: rusqlite::Result<T>) -> T {
    result.unwrap_or_else(|e| {
        eprintln!("citirea bazei de date: {e}");
        T::default()
    })
}

/// Miezul nopții de azi.
fn today() -> Option<i64> {
    date::now().and_then(|now| date::midnight(&now, 0))
}

fn breakpoint_condition(mode: Mode, list: i32) -> adw::BreakpointCondition {
    let width = split::limit(mode, list);
    adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, width, adw::LengthUnit::Px)
}

impl Window {
    pub fn new(
        app: &adw::Application,
        store: Store,
        settings: Settings,
        commands: Sender<Command>,
        events: Receiver<Event>,
        demo: bool,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak: &std::rc::Weak<Self>| {
            let on_select = glib::clone!(#[strong] weak, move |_| {
                if let Some(this) = weak.upgrade() {
                    this.view_changed();
                }
            });
            let on_fix = glib::clone!(#[strong] weak, move |id| {
                if let Some(this) = weak.upgrade() {
                    this.ask_password(id);
                }
            });
            let on_fold = glib::clone!(#[strong] weak, move |collapsed: &BTreeSet<i64>, expanded: &BTreeSet<i64>| {
                if let Some(this) = weak.upgrade() {
                    this.change_settings(|s| {
                        s.collapsed = collapsed.iter().copied().collect();
                        s.expanded = expanded.iter().copied().collect();
                    });
                }
            });
            let on_filter = glib::clone!(#[strong] weak, move || {
                if let Some(this) = weak.upgrade() {
                    this.forget_kept();
                    this.reload_messages();
                }
            });
            let senders = glib::clone!(#[strong] weak, move |text: &str| {
                weak.upgrade().map(|this| this.suggest_senders(text)).unwrap_or_default()
            });
            let ask = glib::clone!(#[strong] weak, move |what: Ask| {
                if let Some(this) = weak.upgrade() {
                    this.ask(what);
                }
            });
            let on_drop = glib::clone!(#[strong] weak, move |view, drop| weak.upgrade().is_some_and(|this| this.drop_on(view, drop)));
            let on_menu = glib::clone!(#[strong] weak, move |spot: folder_menu::Spot, parent: &gtk::Widget, at| {
                if let Some(this) = weak.upgrade() {
                    this.show_folder_menu(spot, parent, at);
                }
            });
            let on_width = glib::clone!(#[strong] weak, move |width| {
                if let Some(this) = weak.upgrade() {
                    this.change_settings(|s| s.list_width = width);
                    this.fit_breakpoints();
                }
            });
            let sidebar = Sidebar::new(on_select, on_fix, on_fold, on_drop, on_menu);
            sidebar.set_folds(&settings.collapsed, &settings.expanded);
            let filters = Filters::new(on_filter, senders);
            let reader = Reader::new(ask);
            let list = ListPane::new(&filters.widget);

            let summary = Summary::new();
            let pages = gtk::Stack::new();
            pages.add_named(&reader.widget, Some("reader"));
            pages.add_named(&summary.widget, Some("picked"));
            let inner = adw::NavigationSplitView::builder()
                .sidebar(&adw::NavigationPage::new(&list.widget, tr!("Mesaje")))
                .content(&adw::NavigationPage::new(&pages, tr!("Mesaj")))
                .build();
            let split = Split::new(&inner, &list.widget, &pages, settings.list_width, on_width);
            let shell = Shell::new(&sidebar.widget, &split.widget);
            let toasts = adw::ToastOverlay::new();
            toasts.set_child(Some(&shell.widget));
            let window = adw::ApplicationWindow::builder()
                .application(app)
                .title("RimiMail")
                .default_width(1280)
                .default_height(800)
                .width_request(MIN_WIDTH)
                .height_request(360)
                .content(&toasts)
                // O fereastră distrusă nu s-ar mai putea arăta din nou.
                .hide_on_close(true)
                .build();
            let choice = ListChoice::new(&shell.widget, &window);
            Self {
                window,
                app: app.clone(),
                demo,
                store: RefCell::new(store),
                settings: RefCell::new(settings),
                commands,
                accounts: RefCell::default(),
                folders: RefCell::default(),
                pending: RefCell::default(),
                broken: RefCell::default(),
                wide: Cell::default(),
                seeking: RefCell::default(),
                loaded: Cell::default(),
                most: Cell::default(),
                extra: Cell::default(),
                at_end: Cell::default(),
                reveal: Cell::default(),
                revealing: Cell::default(),
                fetching: RefCell::default(),
                ticket: Cell::default(),
                states: RefCell::default(),
                progress: RefCell::default(),
                last_sync: RefCell::default(),
                opened: Cell::default(),
                guest: RefCell::default(),
                own: RefCell::default(),
                held: RefCell::default(),
                answering: RefCell::default(),
                new_folder: RefCell::default(),
                previewed: RefCell::default(),
                rest_timer: RefCell::default(),
                likely: Likely::default(),
                quiet: Cell::default(),
                read_timer: RefCell::default(),
                keep: RefCell::default(),
                unstarred: RefCell::default(),
                left: RefCell::default(),
                stay: RefCell::default(),
                limits: RefCell::default(),
                laid: Cell::default(),
                shown: RefCell::default(),
                picked: RefCell::default(),
                filling: RefCell::default(),
                ticks: Cell::default(),
                dragged: RefCell::default(),
                undo: RefCell::default(),
                deleted: RefCell::default(),
                repeat: Cell::default(),
                clicked: Cell::default(),
                day: Cell::default(),
                quitting: Cell::default(),
                copies: Cell::default(),
                copy_timer: RefCell::default(),
                composers: RefCell::default(),
                preferences: RefCell::default(),
                reload_pending: Cell::default(),
                news: Cell::default(),
                counts: RefCell::default(),
                choice,
                notices: RefCell::default(),
                tray: RefCell::default(),
                tray_pending: Cell::default(),
                setup: RefCell::default(),
                toasts,
                shell,
                inner,
                split,
                breakpoints: RefCell::default(),
                pages,
                summary,
                sidebar,
                filters,
                reader,
                list,
            }
        });
        this.window.add_css_class("main-window");
        this.add_breakpoints();
        this.build_list();
        this.connect_widgets();
        this.add_actions(app);
        this.apply_settings();
        this.remember_save_folder();
        this.reload_accounts();
        this.apply_tray();
        this.watch_quiet();
        this.watch_updates();

        glib::spawn_future_local(glib::clone!(
            #[weak]
            this,
            async move {
                while let Ok(event) = events.recv().await {
                    this.handle(event);
                }
            }
        ));
        this
    }

    pub fn present(&self) {
        self.stay();
        self.choice.close();
        self.window.present();
    }

    /// Întoarce false în modul demo, unde nu există motor.
    pub(super) fn send(&self, command: Command) -> bool {
        self.commands.try_send(command).is_ok()
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.smart() {
            // Cerut de utilizator: ce s-a citit între timp trece la „Văzute”. Grupurile rămân cât s-au desfăcut.
            let limits = self.limits.take();
            self.forget_kept();
            self.limits.replace(limits);
            self.reload_messages();
        }
        if !self.send(Command::Refresh) {
            self.toast(tr!("Indisponibil în modul demo"));
        }
    }

    pub(super) fn toast(&self, text: &str) {
        // Textul poate veni de la server: `<` sau `&` ar goli mesajul dacă s-ar citi ca marcaj.
        let seconds = if text.chars().count() > 60 { 10 } else { 5 };
        // Lângă ce tocmai s-a făcut: poate în fereastra unui mesaj.
        let own = self.own.borrow().iter().find(|own| own.window.is_active()).map(|own| own.toasts.clone());
        let toasts = own.as_ref().unwrap_or(&self.toasts);
        toasts.add_toast(adw::Toast::builder().title(text).use_markup(false).custom_title(&widgets::toast_title(text)).timeout(seconds).build());
    }

    // --- legături ---

    fn add_breakpoints(self: &Rc<Self>) {
        for mode in [Mode::Two, Mode::One] {
            let breakpoint = adw::Breakpoint::new(breakpoint_condition(mode, self.split.width()));
            breakpoint.add_setter(&self.list.menu, "visible", Some(&true.to_value()));
            breakpoint.add_setter(&self.sidebar.hide, "visible", Some(&true.to_value()));
            if mode == Mode::One {
                breakpoint.add_setter(&self.inner, "collapsed", Some(&true.to_value()));
                breakpoint.add_setter(&self.list.close, "visible", Some(&true.to_value()));
            }
            let set = |mode: Mode| {
                glib::clone!(#[weak(rename_to = this)] self, move |_: &adw::Breakpoint| {
                    this.shell.set_mode(mode);
                    this.reader.set_narrow(mode == Mode::One);
                    this.fit_head();
                })
            };
            breakpoint.connect_apply(set(mode));
            breakpoint.connect_unapply(set(Mode::Wide));
            self.window.add_breakpoint(breakpoint.clone());
            self.breakpoints.borrow_mut().push((mode, breakpoint));
        }
    }

    /// O listă mai îngustă lasă loc celorlalte coloane mai devreme.
    fn fit_breakpoints(&self) {
        for (mode, breakpoint) in self.breakpoints.borrow().iter() {
            breakpoint.set_condition(Some(&breakpoint_condition(*mode, self.split.width())));
        }
    }

    fn build_list(self: &Rc<Self>) {
        let context = glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or_default]
            move |message: &Message| row::Context {
                account: this.row_account(message.account_id),
                folder: this.row_folder(message),
                query: this.query(),
                ticked: this.picked.borrow().as_ref().map(|p| p.contains(message.id)),
                compact: this.settings.borrow().compact,
                waiting: this.scope() == Scope::Snoozed,
            }
        );
        let clicked = glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |row: &MessageRow, id: i64, what: Click| this.row_clicked(row, id, what)
        );
        let compact = glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or_default] move || this.settings.borrow().compact);
        let pressed = glib::clone!(#[weak(rename_to = this)] self, move |row: &GroupRow, slot: Slot, what: Press| this.group_pressed(row, slot, what));
        let made = glib::clone!(#[weak(rename_to = this)] self, move |row: &MessageRow| this.connect_drag(row));
        let factory = row::factory(context, compact, clicked, pressed, made);
        let view = gtk::ListView::builder()
            .model(&self.list.selection)
            .factory(&factory)
            .header_factory(&row::header_factory(glib::clone!(#[strong(rename_to = sort)] self.list.sort, move || sort.get())))
            .css_classes(["messages"])
            // Tab iese din listă; între mesaje se umblă cu săgețile.
            .tab_behavior(gtk::ListTabBehavior::Item)
            .build();
        view.update_property(&[gtk::accessible::Property::Label(tr!("Mesaje"))]);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, modifiers| this.row_key(key, modifiers)
        ));
        view.add_controller(keys);
        // Dublu clic; Enter trece întâi prin `row_key`.
        view.connect_activate(glib::clone!(#[weak(rename_to = this)] self, move |_, at| {
            if let Some(id) = this.mail_at(at).filter(|id| *id > 0 && !this.picking()) {
                this.open_window(id);
            }
        }));
        self.list.scroller.set_child(Some(&view));
        self.list.stage.follow(&view, row::key);
        self.follow_bar_height();
        self.list.stack.add_named(&self.list.scroller, Some("list"));

        let clear = widgets::button(tr!("Șterge filtrele"), None, "");
        clear.set_action_name(Some("win.clear-filters"));
        let add = widgets::button(tr!("Adaugă un cont"), Some("plus"), "primary");
        add.set_action_name(Some("win.add-account"));
        for (name, page) in [
            ("none", widgets::empty(
                "list-filter",
                tr!("Niciun mesaj nu se potrivește filtrelor"),
                tr!("Scoate un filtru sau caută alt cuvânt."),
                Some(&clear),
            )),
            ("seeking", widgets::empty("search", tr!("Se caută pe server…"), tr!("Printre mesajele descărcate nu s-a găsit nimic."), None)),
            ("zero", widgets::empty("check", tr!("Ești la zi"), tr!("Mesajele noi apar aici singure."), None)),
            ("empty", widgets::empty("folder", tr!("Dosar gol"), "", None)),
            ("absent", widgets::empty(
                "cloud-off",
                tr!("Dosarul nu e descărcat încă"),
                tr!("Mesajele apar aici după ce se sincronizează."),
                None,
            )),
            ("stars", widgets::empty("star", tr!("Niciun mesaj cu stea"), "", None)),
            ("snoozed", widgets::empty("clock", tr!("Niciun mesaj amânat"), tr!("Cu tasta B, un mesaj dispare și se întoarce când alegi tu."), None)),
            ("drafts", widgets::empty("file-text", tr!("Nicio ciornă"), tr!("Mesajele neterminate se păstrează aici."), None)),
            ("welcome", widgets::empty(
                "mail",
                tr!("Adaugă primul tău cont"),
                tr!("Merge cu Gmail, iCloud, Yahoo sau orice server IMAP."),
                Some(&add),
            )),
            ("skeleton", skeleton()),
        ] {
            // Într-o fereastră scundă se derulează; altfel cea mai înaltă ar hotărî cât de mică poate fi fereastra.
            let page = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&page).css_classes(["under-bar"]).build();
            self.list.stack.add_named(&page, Some(name));
        }
    }

    /// Lista începe sub bară, dar rândurile trec pe sub ea la derulare. Înălțimea barei se
    /// schimbă când filtrele trec pe alt rând sau apare o bandă.
    fn follow_bar_height(self: &Rc<Self>) {
        let provider = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &gtk::prelude::WidgetExt::display(&self.window),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        let (last, wide) = (Cell::new(-1), Cell::new(-1));
        self.list.probe.connect_resize(glib::clone!(#[weak(rename_to = this)] self, move |_, width, height| {
            if wide.replace(width) != width {
                glib::idle_add_local_once(glib::clone!(#[weak] this, move || {
                    this.choice.close();
                    this.fit_head();
                }));
            }
            // Lățimea se schimbă la fiecare pixel cât se trage marginea, iar un CSS nou restilizează tot.
            if last.replace(height) == height {
                return;
            }
            // După așezarea în pagină, nu în timpul ei.
            glib::idle_add_local_once(glib::clone!(#[strong] provider, #[weak] this, move || {
                let scroller = &this.list.scroller;
                let at_top = scroller.vadjustment().value() < ROW_HEIGHT;
                provider.load_from_string(&format!("listview.messages {{ padding-top: {height}px; }}"));
                // Direct, nu prin CSS: o pagină ascunsă ar rămâne cu marginea veche.
                let mut page = this.list.stack.first_child();
                while let Some(widget) = page {
                    if widget.has_css_class("under-bar") {
                        widget.set_margin_top(height);
                    }
                    page = widget.next_sibling();
                }
                // Bara de derulare începe și ea sub bara de sus.
                scroller.vscrollbar().set_margin_top(height);
                if at_top {
                    this.reveal_first_header();
                }
            }));
        }));
        let position = self.list.scroller.vadjustment();
        position.connect_value_changed(glib::clone!(#[weak(rename_to = bar)] self.list.bar, move |p| {
            if p.value() > 2.0 {
                bar.add_css_class("scrolled");
            } else {
                bar.remove_css_class("scrolled");
            }
        }));
        // Când fereastra își schimbă înălțimea, GTK ține pe loc rândul ales, deci o listă aflată la
        // început ar aluneca în jos și i s-ar ascunde primul titlu.
        let (page, top) = (Cell::new(position.page_size()), Rc::new(Cell::new(true)));
        position.connect_value_changed(glib::clone!(#[weak(rename_to = this)] self, #[strong] top, move |p| {
            if !this.revealing.get() {
                top.set(p.value() < 2.0);
            }
        }));
        position.connect_changed(glib::clone!(#[weak(rename_to = this)] self, move |p| {
            if page.replace(p.page_size()) != p.page_size() && top.get() {
                this.reveal_first_header();
            }
        }));
        // Al doilea semnal vine când lista era deja la capăt.
        self.list.scroller.connect_edge_reached(glib::clone!(#[weak(rename_to = this)] self, move |_, edge| this.reached(edge)));
        self.list.scroller.connect_edge_overshot(glib::clone!(#[weak(rename_to = this)] self, move |_, edge| this.reached(edge)));
    }

    fn reached(self: &Rc<Self>, edge: gtk::PositionType) {
        let position = self.list.scroller.vadjustment();
        // O listă scurtă sau în curs de refacere e și ea „la capăt”.
        let scrolled = position.value() > 0.0 && position.upper() > position.page_size();
        if edge == gtk::PositionType::Bottom && scrolled && !self.at_end.replace(true) {
            // Cât se reface lista, capătul e atins și fără ca cineva să deruleze.
            glib::timeout_add_local_once(Duration::from_millis(150), glib::clone!(#[weak(rename_to = this)] self, move || {
                this.at_end.set(false);
                let position = this.list.scroller.vadjustment();
                if position.value() > 0.0 && position.value() + position.page_size() >= position.upper() - 1.0 {
                    this.go_further();
                }
            }));
        }
    }

    fn connect_widgets(self: &Rc<Self>) {
        self.list.selection.connect_selected_item_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |selection| {
                let item = selection.selected_item().and_downcast::<glib::BoxedAnyObject>();
                // Copie: deschiderea poate schimba chiar acest obiect.
                let message = item.and_then(|item| item.borrow::<Item>().message().cloned());
                if let Some(message) = message {
                    this.open(&message);
                }
            }
        ));
        let clicks: [(&gtk::Button, Run); 8] = [
            (&self.list.menu, |w| w.shell.show(true)),
            (&self.sidebar.hide, |w| w.shell.show(false)),
            (&self.reader.back, |w| w.inner.set_show_content(false)),
            (&self.list.search_button, |w| w.open_search()),
            (&self.list.search_close, |w| w.close_search()),
            (&self.sidebar.settings, |w| w.show_preferences()),
            (&self.list.sort_button, |w| w.show_sorts()),
            (&self.list.more, |w| w.show_list_menu()),
        ];
        for (button, run) in clicks {
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_| run(&this)
            ));
        }
        self.list.name.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.choose_look()));
        self.choice.connect_chosen(glib::clone!(#[weak(rename_to = this)] self, move |look| this.set_look(look)));
        self.list.search.connect_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |search| {
                // O căutare nouă pornește din dosarul de acum.
                if search.text().trim().is_empty() && this.wide.replace(false) {
                    this.show_view();
                }
                this.schedule_reload();
            }
        ));
        let escape = gtk::EventControllerKey::new();
        escape.connect_key_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    this.close_search();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        self.list.search.add_controller(escape);
        // Culoarea evidențierii depinde de temă.
        adw::StyleManager::default().connect_dark_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                this.redraw_messages();
            }
        ));

        self.connect_previews();
        self.connect_picking();
        self.connect_keys();
        self.window.connect_is_active_notify(glib::clone!(#[weak(rename_to = this)] self, move |window| {
            // Tasta ridicată în altă fereastră nu se mai vede de aici.
            this.repeat.set(None);
            if window.is_active() {
                this.end_summaries();
            }
            if window.is_active() && this.day.get() != today() {
                this.schedule_reload();
            }
        }));

        self.window.connect_close_request(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                if !this.settings.borrow().background {
                    this.quit();
                    return glib::Propagation::Stop;
                }
                // Fereastra se ascunde (hide-on-close); aplicația rămâne în fundal.
                glib::Propagation::Proceed
            }
        ));
    }

    /// Oprire completă, după ce ciornele deschise s-au salvat și ce se trimite a plecat.
    pub fn quit(self: &Rc<Self>) {
        // Ce aștepta să plece pleacă acum: utilizatorul a apăsat deja „Trimite”.
        self.send_held();
        self.close_all_own();
        let settings = self.preferences.borrow().as_ref().map(|p| p.window.clone());
        let setup = self.setup.borrow().as_ref().map(|s| s.window.clone());
        settings.into_iter().chain(setup).for_each(|w| w.close());
        let open = self.composers.borrow().clone();
        for composer in &open {
            composer.window.close();
        }
        let stuck = self.composers.borrow().iter().find(|c| !c.is_sending()).cloned();
        if let Some(composer) = stuck {
            // Ciorna nu s-a putut salva: rămâne deschisă, iar aplicația la fel.
            return composer.window.present();
        }
        self.quitting.set(true);
        self.window.set_visible(false);
        self.finish_quit();
    }

    /// Sistemul oprește aplicația și nu așteaptă: se salvează ce e scris și atât. Un mesaj
    /// aflat pe drum rămâne notat ca nesigur, iar unul care încă putea fi oprit rămâne ciornă.
    pub fn stop_now(&self) {
        let open = self.composers.borrow().clone();
        for composer in &open {
            composer.window.close();
        }
        self.app.quit();
    }

    /// Utilizatorul s-a întors, deci oprirea cerută înainte nu mai e valabilă.
    pub(super) fn stay(&self) {
        self.quitting.set(false);
        if let Some(timer) = self.copy_timer.take() {
            timer.remove();
        }
    }

    pub(super) fn finish_quit(self: &Rc<Self>) {
        if !self.quitting.get() || !self.composers.borrow().is_empty() || !self.answering.borrow().is_empty() {
            return;
        }
        if self.copies.get() == 0 {
            return self.app.quit();
        }
        // O copie poate aștepta oricât până revine conexiunea, deci așteptarea are o limită.
        if self.copy_timer.borrow().is_none() {
            self.wait_for_copies(COPY_ROUNDS);
        }
    }

    fn wait_for_copies(self: &Rc<Self>, rounds: u32) {
        let timer = glib::timeout_add_seconds_local_once(COPY_SECONDS, glib::clone!(#[weak(rename_to = this)] self, move || {
            this.copy_timer.take();
            if rounds > 1 && this.can_copy() {
                return this.wait_for_copies(rounds - 1);
            }
            this.copies.set(0);
            this.finish_quit();
        }));
        self.copy_timer.replace(Some(timer));
    }

    /// Are conexiune vreun cont care își pune singur copiile în Trimise?
    fn can_copy(&self) -> bool {
        let states = self.states.borrow();
        let copies = |a: &&Account| !a.settings.provider.keeps_sent();
        let online = |a: &Account| matches!(states.get(&a.id), Some(State::Ready | State::Syncing));
        self.accounts.borrow().iter().filter(copies).any(online)
    }

    fn copy_done(self: &Rc<Self>) {
        self.copies.set(self.copies.get().saturating_sub(1));
        self.finish_quit();
    }

    /// Fără „Rulează în fundal”, aplicația pornită doar pentru o acțiune nu rămâne pornită
    /// după ea. `closing`: fereastra care tocmai se închide.
    pub(super) fn quit_if_unseen(self: &Rc<Self>, closing: Option<&gtk::Window>) {
        let visible = self.app.windows().iter().any(|w| Some(w) != closing && w.is_visible());
        if !visible && !self.settings.borrow().background {
            self.quitting.set(true);
        }
        self.finish_quit();
    }

    fn add_actions(self: &Rc<Self>, app: &adw::Application) {
        type Entry = (&'static str, &'static [&'static str], Run);
        let actions: [Entry; 9] = [
            ("add-account", &[], |w| w.show_setup().show_welcome()),
            ("refresh", &["F5"], |w| w.refresh()),
            ("next-pane", &["F6"], |w| w.step_pane(1)),
            ("previous-pane", &["<Shift>F6"], |w| w.step_pane(-1)),
            ("search", &["<Control>f"], |w| w.open_search()),
            ("clear-filters", &[], |w| w.clear_filters()),
            ("compose", &["<Control>n"], |w| w.compose_new()),
            ("reply", &["<Control>r"], |w| w.ask(Ask::Reply)),
            ("reply-all", &["<Control><Shift>r"], |w| w.ask(Ask::ReplyAll)),
        ];
        for (name, keys, run) in actions {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| run(&this)
            ));
            self.window.add_action(&action);
            app.set_accels_for_action(&format!("win.{name}"), keys);
        }
        app.set_accels_for_action("window.close", &["<Control>w"]);
        app.set_accels_for_action("app.quit", &["<Control>q"]);
    }

    // --- evenimente de la motor ---

    fn handle(self: &Rc<Self>, event: Event) {
        match event {
            Event::AccountAdded(Ok(id)) => {
                let account = or_default(self.store.borrow().accounts()).into_iter().find(|a| a.id == id);
                // Pornește închis pentru programele de AI, și dacă adresa a mai fost aici. Când nu se poate scrie, se spune.
                if let Some(account) = &account && !self.choose_for_ai(|list| ai::choose(list, &account.settings.email, false)) {
                    self.toast(&trf!("Programele de AI pot citi {account}", account = account.settings.name));
                }
                self.reload_accounts();
                match (self.waiting_setup(), account) {
                    (Some(setup), Some(account)) => setup.show_done(&account),
                    (None, Some(account)) => self.toast(&trf!("Contul {name} e gata", name = account.settings.name)),
                    _ => {}
                }
            }
            Event::Browse(page) => {
                if let Some(setup) = self.waiting_setup() {
                    setup.browse(&page);
                }
            }
            Event::Renewed(Ok(login)) => {
                self.reload_accounts();
                if let Some(setup) = self.waiting_setup() {
                    setup.close();
                }
                self.toast(match login {
                    Login::Password => tr!("Parola a fost actualizată"),
                    Login::Browser => tr!("Contul e conectat din nou"),
                });
            }
            Event::AccountAdded(Err(e)) | Event::Renewed(Err(e)) => {
                match self.waiting_setup() {
                    Some(setup) => setup.show_error(&e),
                    None => self.toast(&e.to_string()),
                }
            }
            Event::AccountRemoved(Ok(())) => {
                self.tidy_files();
                self.reload_accounts();
                let accounts = self.accounts.borrow().clone();
                self.choose_for_ai(|list| list.retain(|address| accounts.iter().any(|a| ai::allows(std::slice::from_ref(address), a))));
            }
            Event::AccountRemoved(Err(e)) => self.toast(&e.to_string()),
            Event::NewMail(messages) => self.announce(&messages, false),
            Event::Awake(messages) => {
                self.announce(&messages, true);
                self.schedule_reload();
            }
            Event::ActionFailed(e) => {
                self.new_folder.take();
                self.toast(&trf!("Acțiunea nu a reușit. {e}", e = e));
                self.schedule_reload();
            }
            Event::Sent { draft, result } => {
                if self.answer_sent(draft, &result) {
                    return;
                }
                let composer = self.composers.borrow().iter().find(|c| c.id() == Some(draft)).cloned();
                match (result, composer) {
                    (Ok(()), composer) => {
                        if let Some(composer) = composer {
                            composer.sent();
                        }
                        self.toast(tr!("Mesaj trimis"));
                        self.refresh_invites(); // poate era un răspuns continuat din Ciorne
                    }
                    (Err(failure), Some(composer)) => {
                        composer.failed(&failure);
                        composer.window.present();
                    }
                    (Err(failure), None) => self.toast(&failure.text),
                }
                self.schedule_reload();
            }
            Event::Unreadable(n) => self.toast(&trn!(
                n,
                "Serverul nu poate citi un mesaj. Caută pe site-ul contului.",
                "Serverul nu poate citi {n} mesaje. Caută pe site-ul contului.",
                "Serverul nu poate citi {n} de mesaje. Caută pe site-ul contului.",
            )),
            Event::SentCopyStarted => self.copies.set(self.copies.get() + 1),
            Event::SentCopySaved => self.copy_done(),
            Event::SentCopyFailed => {
                self.toast(tr!("Mesajul a plecat, dar nu apare în Trimise"));
                self.copy_done();
            }
            Event::State(account, state) => {
                if state != State::Syncing {
                    self.progress.borrow_mut().remove(&account);
                }
                if state == State::Ready {
                    self.last_sync.replace(date::now());
                    // Inboxul tocmai s-a sincronizat, chiar dacă o cerere pentru el a eșuat înainte.
                    let folders = self.folders.borrow();
                    let inbox = folders.iter().find(|f| f.role == Role::Inbox && f.account_id == account);
                    inbox.and_then(|f| self.broken.borrow_mut().remove(&f.id));
                }
                if matches!(state, State::Failed(_)) {
                    // Dosarele cerute nu mai vin acum; banda contului spune de ce.
                    let folders = self.folders.borrow();
                    self.pending.borrow_mut().retain(|id, _| !folders.iter().any(|f| f.id == *id && f.account_id == account));
                }
                self.states.borrow_mut().insert(account, state);
                self.show_states();
                self.refresh_preferences();
                self.schedule_reload();
                self.seek_previews();
                self.look_ahead(false);
            }
            Event::Progress { account, done, total } => {
                self.progress.borrow_mut().insert(account, (done, total));
                self.show_states();
            }
            Event::MessagesChanged => {
                self.news.set(true);
                self.schedule_reload();
            }
            Event::FoldersChanged => self.schedule_reload(),
            Event::FolderSynced { folder, result } => {
                let older = self.answered(folder);
                match result {
                    Ok(()) => self.broken.borrow_mut().remove(&folder),
                    Err(e) => {
                        self.filling.take();
                        self.broken.borrow_mut().insert(folder, (older, e))
                    }
                };
                self.show_states();
                self.schedule_reload();
            }
            Event::Fetched { ticket, result } => {
                let asked = self.fetching.borrow_mut().remove(&ticket);
                if let Some(asked) = asked {
                    self.fetched(asked, result.map_err(|e| e.to_string()));
                }
            }
            Event::Newest(version) => self.update_found(version),
            Event::Contents(ids) => {
                self.announce_codes(&ids);
                self.contents_came(&ids);
            }
            Event::NotForAi(id, answer) => super::answer_ai(&self.app, id, answer, true),
            Event::Found { ticket, folder, result } => self.found(ticket, folder, result),
            Event::Body(id, result) => {
                self.announce_codes(&[id]);
                self.body_came(id, result);
                self.schedule_reload();
            }
        }
    }

    /// La prima sincronizare vin multe loturi; lista se reîncarcă de cel mult 5 ori pe secundă.
    pub(super) fn schedule_reload(self: &Rc<Self>) {
        if self.reload_pending.replace(true) {
            return;
        }
        glib::timeout_add_local_once(
            Duration::from_millis(200),
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                move || {
                    this.reload_pending.set(false);
                    this.reload_messages();
                    // Poate a venit chiar un răspuns la mesajul care se citește.
                    if this.news.take() {
                        this.refresh_conversations();
                    }
                }
            ),
        );
    }

    // --- programe de AI ---

    /// Un program de AI vrea un mesaj al cărui conținut nu e încă aici.
    pub fn fetch_for_ai(&self, id: i64) {
        super::answer_ai(&self.app, id, self.ask_for_ai(id), false);
    }

    fn ask_for_ai(&self, id: i64) -> AiAnswer {
        let Some(message) = self.stored(id) else { return AiAnswer::Gone };
        // Acțiunea o poate chema orice program, deci permisiunea se verifică și aici.
        let chosen = &self.settings.borrow().ai_accounts;
        let allowed = self.accounts.borrow().iter().any(|a| a.id == message.account_id && ai::allows(chosen, a));
        let hidden = matches!(message.role, Role::Junk | Role::Trash | Role::Drafts);
        let missing = !self.has_content(id) && !or_default(self.store.borrow().contents_missing(&[id])).is_empty();
        if !allowed || hidden || !missing {
            return AiAnswer::Denied;
        }
        if self.send(Command::LoadForAi(id)) { AiAnswer::Asked } else { AiAnswer::Refused }
    }

    // --- conturi ---

    /// Fișierele păstrate pentru ciornele contului șters.
    fn tidy_files(&self) {
        let composers = self.composers.borrow();
        // Fereastra care încă își mută atașamentele nu știe unde sunt. Se șterg la pornire.
        if composers.iter().any(|c| c.is_waiting()) {
            return;
        }
        match self.store.borrow().kept_files() {
            Ok(mut used) => {
                used.extend(composers.iter().flat_map(|c| c.files()));
                attachments::tidy(&attachments::kept_folder(), &used);
            }
            Err(e) => eprintln!("fișierele ciornelor: {e}"),
        }
    }

    fn reload_accounts(self: &Rc<Self>) {
        let accounts = or_default(self.store.borrow().accounts());
        self.states.borrow_mut().retain(|id, _| accounts.iter().any(|a| a.id == *id));
        self.progress.borrow_mut().retain(|id, _| accounts.iter().any(|a| a.id == *id));
        self.filters.set_accounts(accounts.clone());
        self.list.tools.set_visible(!accounts.is_empty());
        self.accounts.replace(accounts);
        let moved = self.load_folders();
        self.show_states();
        if moved {
            self.view_changed();
        } else {
            self.show_view();
            self.redraw_messages();
        }
        self.refresh_preferences();
    }

    /// Dosarele și numerele din bara laterală. Întoarce true dacă elementul ales a dispărut.
    fn load_folders(&self) -> bool {
        let store = self.store.borrow();
        let folders = or_default(store.folders());
        let drafts = or_default(store.draft_count(None));
        let snoozed = or_default(store.snoozed_count());
        drop(store);
        let known = |id: &i64| folders.iter().any(|f| f.id == *id);
        self.pending.borrow_mut().retain(|id, _| known(id));
        self.broken.borrow_mut().retain(|id, _| known(id));
        let moved = self.sidebar.update(&self.accounts.borrow(), &folders, drafts, snoozed);
        self.folders.replace(folders);
        self.greet_new_folder();
        moved
    }

    /// Căutarea e lărgită la toate dosarele?
    pub(super) fn is_wide(&self) -> bool {
        self.wide.get() && !self.query().is_empty()
    }

    pub(super) fn scope(&self) -> Scope {
        if self.is_wide() { Scope::Everywhere } else { scope_of(self.sidebar.selected()) }
    }

    /// Dosarele de pe server din care se face lista de acum.
    pub(super) fn viewed(&self) -> Vec<Folder> {
        if self.is_wide() {
            return Vec::new();
        }
        let chosen = self.filters.filter().accounts;
        let folders = self.folders.borrow();
        let own = sidebar::sources(self.sidebar.selected(), &folders);
        own.filter(|f| chosen.is_empty() || chosen.contains(&f.account_id)).cloned().collect()
    }

    /// Pe server sunt mesaje care nu s-au descărcat, deci căutarea nu le găsește.
    fn beyond(&self) -> bool {
        self.sources().iter().any(|f| f.more || !f.synced)
    }

    /// Rolul dosarelor din lista de acum; None când le amestecă.
    pub(super) fn view_role(&self) -> Option<Role> {
        match self.sidebar.selected() {
            _ if self.is_wide() => None,
            View::Starred | View::Snoozed => None,
            View::Common(role) => Some(role),
            View::Inbox(_) => Some(Role::Inbox),
            View::Drafts => Some(Role::Drafts),
            View::Folder(id) => self.folders.borrow().iter().find(|f| f.id == id).map(|f| f.role),
        }
    }

    /// Contul elementului ales, dacă are unul singur.
    pub(super) fn view_account(&self) -> Option<i64> {
        self.account_of(self.sidebar.selected())
    }

    pub(super) fn account_of(&self, view: View) -> Option<i64> {
        match view {
            View::Inbox(id) => Some(id),
            View::Folder(id) => self.folders.borrow().iter().find(|f| f.id == id).map(|f| f.account_id),
            View::Common(_) | View::Starred | View::Snoozed | View::Drafts => None,
        }
    }

    fn show_view(&self) {
        let view = self.sidebar.selected();
        let written = view != View::Drafts;
        self.filters.allow_accounts(self.is_wide() || self.view_account().is_none());
        // În „Cu stea” toate au stea.
        self.filters.allow_starred(view != View::Starred);
        self.filters.allow_sender(!matches!(self.view_role(), Some(Role::Sent | Role::Drafts)));
        self.fit_head();
        let filtering = written && !self.accounts.borrow().is_empty();
        self.filters.widget.set_visible(filtering);
        self.list.second.set_visible(filtering);
        self.list.pick_button.set_visible(written);
        // În „Amânate” contează doar care se întoarce primul.
        self.list.sort_button.set_visible(written && view != View::Snoozed);
        let accounts = self.accounts.borrow();
        let folders = self.folders.borrow();
        let title = match view {
            View::Common(role) => sidebar::role_name(role).to_owned(),
            View::Starred => tr!("Cu stea").to_owned(),
            View::Snoozed => tr!("Amânate").to_owned(),
            View::Drafts => tr!("Ciorne").to_owned(),
            View::Inbox(_) => tr!("Inbox").to_owned(),
            View::Folder(id) => folders.iter().find(|f| f.id == id).map_or(String::new(), |f| sidebar::folder_name(f, &accounts)),
        };
        let owner = self.view_account().filter(|_| accounts.len() > 1);
        let owner = owner.and_then(|id| accounts.iter().find(|a| a.id == id));
        self.list.title.set_text(&owner.map_or(title.clone(), |a| format!("{title}, {}", a.settings.name)));
        self.list.title.set_tooltip_text(Some(&*self.list.title.text()));
    }

    pub(super) fn forget_kept(&self) {
        self.keep.borrow_mut().clear();
        self.unstarred.borrow_mut().clear();
        self.left.borrow_mut().clear();
        self.stay.borrow_mut().clear();
        self.limits.borrow_mut().clear();
    }

    fn view_changed(self: &Rc<Self>) {
        self.choice.close();
        self.forget_kept();
        self.guest.take();
        self.picked.replace(None);
        self.filling.take();
        self.wide.set(false);
        self.show_picking();
        self.show_view();
        self.shell.show(false);
        self.inner.set_show_content(false);
        // Și Inboxul: motorul află că dosarul dinainte nu mai e privit.
        for folder in self.viewed() {
            self.request_folder(folder.id, false);
        }
        self.show_states();
        self.redraw_messages();
    }

    // --- dosare ---

    /// Cere motorului un dosar, o singură dată până răspunde.
    pub(super) fn request_folder(&self, id: i64, older: bool) {
        let mut pending = self.pending.borrow_mut();
        // Mesajele mai vechi se cer și cât dosarul abia se actualizează.
        if pending.get(&id).is_some_and(|asked| !older || asked.contains(&true)) {
            return;
        }
        let command = if older { Command::Older(id) } else { Command::OpenFolder(id) };
        if self.send(command) {
            pending.entry(id).or_default().push(older);
            self.broken.borrow_mut().remove(&id);
        }
    }

    /// A venit un răspuns pentru dosar. Întoarce dacă era pentru mesaje mai vechi.
    fn answered(&self, folder: i64) -> bool {
        let mut pending = self.pending.borrow_mut();
        let Some(asked) = pending.get_mut(&folder) else { return false };
        let older = asked.remove(0);
        if asked.is_empty() {
            pending.remove(&folder);
        }
        older
    }

    pub(super) fn load_older(self: &Rc<Self>) {
        for folder in self.viewed().iter().filter(|f| f.more && f.synced) {
            self.request_folder(folder.id, true);
        }
        self.show_states();
        self.show_extra();
    }

    fn search_everywhere(self: &Rc<Self>, on: bool) {
        self.wide.set(on);
        self.forget_kept();
        self.show_view();
        self.redraw_messages();
        self.list.search.grab_focus_without_selecting();
        self.list.search.set_position(-1);
    }

    /// Linia discretă de sub filtre.
    pub(super) fn show_extra(self: &Rc<Self>) {
        let viewed = self.viewed();
        let count = self.list.model.n_items() as usize;
        let searching = !self.query().is_empty();
        let loading = viewed.iter().any(|f| self.pending.borrow().get(&f.id).is_some_and(|asked| asked.contains(&true)));
        // Derularea până la capăt le cere singură, dar nu și când capătul listei nu înseamnă „mai vechi”.
        // Cea inteligentă poate încăpea toată pe ecran, deci nu are ce derula.
        let few = if self.smart() { FEW_ROWS } else { FEW };
        let by_hand = count < few || searching || self.filters.is_active()
            || matches!(self.list.sort.get(), Sort::Oldest | Sort::Sender | Sort::Subject);
        let server = self.search_reach();
        let extra = Extra {
            loading,
            wide: self.is_wide(),
            everywhere: searching && count < FEW && self.scope() != Scope::Everywhere && self.sidebar.selected() != View::Drafts,
            older: !loading && by_hand && server.stage == Stage::Off && viewed.iter().any(|f| f.more && f.synced) && self.partly_picked().is_none(),
            partly: self.partly_picked(),
            filling: self.filling.borrow().is_some(),
            local: searching && self.beyond(),
            server,
        };
        if self.extra.replace(extra) == extra {
            return;
        }
        let line = &self.list.extra;
        while let Some(child) = line.first_child() {
            line.remove(&child);
        }
        let note = |text: &str| line.append(&widgets::label(text, &["t-meta", "ink-3"]));
        let link = |text: &str, tooltip: &str, run: Run| {
            let link = widgets::link(text, "t-meta");
            link.set_tooltip_text(Some(tooltip).filter(|t| !t.is_empty()));
            link.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| run(&this)));
            line.append(&link);
        };
        match (extra.wide, extra.local) {
            _ if server.stage != Stage::Off => {
                let (text, error) = self.search_note(server);
                let label = widgets::label(&text, &["t-meta", "ink-3"]);
                label.set_tooltip_text(error.as_deref());
                line.append(&label);
            }
            (true, true) => note(tr!("Din toate dosarele, doar mesajele descărcate")),
            (true, false) => note(tr!("Rezultate din toate dosarele")),
            (false, true) => note(tr!("Doar în mesajele descărcate")),
            (false, false) => {}
        }
        if server.failed.is_some() {
            link(tr!("Reîncearcă"), "", |w| w.retry_search());
        }
        if server.more {
            link(tr!("Mai multe rezultate"), "", |w| w.more_results());
        }
        if extra.wide {
            link(tr!("Doar din acest dosar"), "", |w| w.search_everywhere(false));
        }
        if extra.everywhere {
            link(tr!("Caută în toate dosarele"), tr!("Fără Spam și Coș"), |w| w.search_everywhere(true));
        }
        if let Some((here, there)) = extra.partly {
            let text = trn!(
                here,
                "E selectat singurul mesaj descărcat din {there}",
                "Sunt selectate cele {n} mesaje descărcate din {there}",
                "Sunt selectate cele {n} de mesaje descărcate din {there}",
                there = text::number(there),
            );
            line.append(&widgets::paragraph(&text, &["t-meta", "ink-2", "tnum"]));
            if !extra.filling && !extra.loading {
                link(tr!("Descarcă și restul"), tr!("Mesajele mai vechi se selectează pe măsură ce vin"), |w| w.pick_rest());
            }
        }
        if extra.loading {
            note(tr!("Se încarcă mesaje mai vechi…"));
        }
        if extra.filling {
            link(tr!("Oprește"), "", |w| w.stop_filling());
        }
        if extra.older {
            link(tr!("Încarcă mesaje mai vechi"), "", |w| w.load_older());
        }
        line.set_visible(line.first_child().is_some());
    }

    /// În Spam și Coș expeditorii vin din listă: ceilalți nu se propun, ca să nu ajungă la „Către”.
    fn suggest_senders(&self, text: &str) -> Vec<(String, String)> {
        if !matches!(self.view_role(), Some(Role::Junk | Role::Trash)) {
            return or_default(self.store.borrow().senders(text, 5));
        }
        let mut found: Vec<(String, String)> = Vec::new();
        for message in self.listed() {
            let person = (row::sender_name(&message), message.header.from_addr);
            let fits = text.trim().is_empty() || !text::matches(&format!("{} {}", person.0, person.1), text).is_empty();
            if fits && found.len() < 5 && !found.iter().any(|(_, a)| a.eq_ignore_ascii_case(&person.1)) {
                found.push(person);
            }
        }
        found
    }

    /// Contul arătat pe rând: doar când lista amestecă mai multe.
    fn row_account(&self, id: i64) -> Option<Account> {
        let accounts = self.accounts.borrow();
        let single = (self.view_account().is_some() && !self.is_wide())
            || accounts.len() < 2
            || self.filters.filter().accounts.len() == 1;
        if single { None } else { accounts.iter().find(|a| a.id == id).cloned() }
    }

    /// Dosarul arătat pe rând, când lista le amestecă.
    fn row_folder(&self, message: &Message) -> Option<String> {
        let mixed = match self.scope() {
            Scope::Everywhere => true,
            // Cele mai multe amânate sunt din Inbox; se spune doar de unde altundeva vin.
            Scope::Snoozed => message.role != Role::Inbox,
            _ => false,
        };
        if !mixed || message.id < 0 {
            return None;
        }
        let folders = self.folders.borrow();
        let own = folders.iter().find(|f| f.id == message.folder_id);
        Some(own.map_or(sidebar::role_name(message.role).to_owned(), |f| sidebar::folder_name(f, &self.accounts.borrow())))
    }

    fn show_states(self: &Rc<Self>) {
        let states = self.states.borrow();
        let accounts = self.accounts.borrow();
        self.sidebar.set_states(&states);
        widgets::remove_children(&self.list.bands);

        let failed: Vec<(&Account, &MailError)> = accounts
            .iter()
            .filter_map(|a| match states.get(&a.id) {
                Some(State::Failed(e)) => Some((a, e)),
                _ => None,
            })
            .collect();
        let offline = !failed.is_empty()
            && failed.len() == accounts.len()
            && failed.iter().all(|(_, e)| **e == MailError::Network);
        if offline {
            self.list.bands.append(&widgets::band("cloud-off", "warning", tr!("Ești offline. Vezi mesajele descărcate."), "", &[]));
        } else {
            for (account, error) in &failed {
                let name = &account.settings.name;
                let id = account.id;
                if error.needs_login() {
                    let browser = account.settings.login == Login::Browser;
                    let fix = widgets::button(if browser { tr!("Conectează-te") } else { tr!("Actualizează") }, None, "");
                    fix.connect_clicked(glib::clone!(
                        #[weak(rename_to = this)]
                        self,
                        move |_| this.ask_password(id)
                    ));
                    let text = if browser {
                        trf!("{name} cere să te conectezi din nou", name = name)
                    } else {
                        trf!("{name} nu mai acceptă parola", name = name)
                    };
                    self.list.bands.append(&widgets::band("triangle-alert", "danger", &text, "", &[&fix]));
                } else {
                    let retry = widgets::button(tr!("Reîncearcă"), None, "");
                    retry.set_action_name(Some("win.refresh"));
                    let (title, text) = match error {
                        MailError::NotConnected => (
                            trf!("{name}: căsuța nu se deschide", name = name),
                            tr!("Verifică dacă IMAP e pornit în Outlook.com. Dacă este, problema e la Microsoft.").to_owned(),
                        ),
                        _ => (format!("{name}: {error}"), String::new()),
                    };
                    self.list.bands.append(&widgets::band("cloud-off", "warning", &title, &text, &[&retry]));
                }
            }
        }

        for folder in self.viewed() {
            let broken = self.broken.borrow().get(&folder.id).cloned();
            let Some((older, error)) = broken else { continue };
            // Banda contului spune deja ce e în neregulă, iar la reconectare dosarul se reia singur.
            match states.get(&folder.account_id) {
                Some(State::Failed(_)) => continue,
                Some(State::Syncing) if error.is_temporary() => continue,
                _ => {}
            }
            let retry = widgets::button(tr!("Reîncearcă"), None, "");
            let id = folder.id;
            retry.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
                this.request_folder(id, older);
                this.show_states();
                this.reload_messages();
            }));
            let mut name = sidebar::folder_name(&folder, &accounts);
            if let Some(account) = accounts.iter().find(|a| a.id == folder.account_id).filter(|_| accounts.len() > 1) {
                name += &format!(", {}", account.settings.name);
            }
            let title = if older { trf!("{name}: mesajele mai vechi nu s-au încărcat", name = name) } else { trf!("{name}: nu s-a actualizat", name = name) };
            self.list.bands.append(&widgets::band("triangle-alert", "warning", &title, &error.to_string(), &[&retry]));
        }

        let progress = self.progress.borrow();
        if !progress.is_empty() {
            let (done, total) = progress.values().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
            let bar = gtk::ProgressBar::builder().css_classes(["thin"]).build();
            bar.set_fraction(done as f64 / total.max(1) as f64);
            let text = trf!("Se descarcă mesajele… {done} din {total}", done = text::number(done), total = text::number(total));
            let block = widgets::column(8);
            block.set_margin_start(4);
            block.set_margin_end(4);
            block.append(&widgets::label(&text, &["t-snippet", "ink-3"]));
            block.append(&bar);
            self.list.bands.append(&block);
        }
        self.list.bands.set_visible(self.list.bands.first_child().is_some());

        let syncing = states.values().any(|s| *s == State::Syncing);
        let (icon, warning, text) = if offline {
            ("cloud-off", true, tr!("Offline").to_owned())
        } else if !failed.is_empty() {
            ("triangle-alert", true, trn!(failed.len(), "Un cont cere atenție", "{n} conturi cer atenție", "{n} de conturi cer atenție"))
        } else if syncing {
            ("refresh-cw", false, tr!("Se sincronizează").to_owned())
        } else if let Some(time) = &*self.last_sync.borrow() {
            ("check", false, trf!("Sincronizat la {time}", time = date::time(time)))
        } else {
            ("check", false, String::new())
        };
        self.sidebar.set_status(icon, warning, &text);
        self.tray_soon();
    }

    pub(super) fn show_setup(self: &Rc<Self>) -> Rc<AccountWindow> {
        let setup = AccountWindow::new(
            &self.window,
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |action| this.run_setup(action)
            ),
        );
        setup.window.connect_close_request(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            setup,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                let current = this.setup.borrow().as_ref().is_some_and(|s| Rc::ptr_eq(s, &setup));
                if current {
                    this.setup.take();
                }
                glib::Propagation::Proceed
            }
        ));
        setup.present();
        self.setup.replace(Some(setup.clone()));
        setup
    }

    /// Fereastra care chiar așteaptă un răspuns; altfel rezultatul se spune în cea principală.
    fn waiting_setup(&self) -> Option<Rc<AccountWindow>> {
        self.setup.borrow().clone().filter(|s| s.is_waiting())
    }

    fn run_setup(self: &Rc<Self>, action: Action) {
        let sent = match action {
            Action::Connect { settings, password } => {
                let settings = self.unique_name(settings);
                self.send(Command::AddAccount { settings, password })
            }
            Action::Renew { account, login, password } => self.send(Command::Renew { account, login, password }),
            Action::CancelSignIn => {
                self.send(Command::CancelSignIn);
                true
            }
            Action::SetColor { account, color } => {
                self.set_color(account, color);
                true
            }
        };
        if !sent && let Some(setup) = self.setup.borrow().clone() {
            setup.show_error(&MailError::Network); // modul demo
        }
    }

    /// Al doilea cont Gmail primește ca nume adresa, ca să se deosebească.
    fn unique_name(&self, mut settings: crate::model::NewAccount) -> crate::model::NewAccount {
        if self.accounts.borrow().iter().any(|a| a.settings.name == settings.name) {
            settings.name = settings.email.clone();
        }
        settings
    }

    fn ask_password(self: &Rc<Self>, id: i64) {
        let account = self.accounts.borrow().iter().find(|a| a.id == id).cloned();
        if let Some(account) = account {
            let refused = matches!(self.states.borrow().get(&id), Some(State::Failed(e)) if e.needs_login());
            self.show_setup().show_update(&account, refused);
        }
    }

    fn set_color(self: &Rc<Self>, account: i64, color: u8) {
        if let Err(e) = self.store.borrow().set_color(account, color) {
            eprintln!("culoarea contului: {e}");
        }
        self.reload_accounts();
    }

    fn confirm_removal(self: &Rc<Self>, id: i64, parent: &gtk::Widget) {
        let writing = self.composers.borrow().iter().any(|c| c.account() == id);
        if writing {
            // Ștergerea contului i-ar lua mesajului locul în care se salvează.
            let alert = adw::AlertDialog::new(
                Some(tr!("Ai un mesaj deschis din acest cont")),
                Some(tr!("Trimite-l sau închide-l, apoi șterge contul.")),
            );
            alert.add_response("ok", tr!("Am înțeles"));
            return alert.present(Some(parent));
        }
        let accounts = self.accounts.borrow();
        let Some(account) = accounts.iter().find(|a| a.id == id) else { return };
        let drafts = or_default(self.store.borrow().draft_count(Some(id)));
        let mut text = match account.settings.provider {
            Provider::Other => tr!("Mesajele descărcate dispar de pe acest calculator. În contul de pe server rămân toate.").to_owned(),
            // traducere: {provider} e „Gmail”, „iCloud” sau „Yahoo”
            known => trf!("Mesajele descărcate dispar de pe acest calculator. În {provider} rămân toate.", provider = known.label()),
        };
        if drafts > 0 {
            text += "\n\n";
            text += &trf!("Se șterg și ciornele acestui cont: {drafts}.", drafts = drafts);
        }
        let alert = adw::AlertDialog::new(Some(&trf!("Ștergi contul {name}?", name = account.settings.name)), Some(&text));
        alert.add_responses(&[("cancel", tr!("Păstrează contul")), ("remove", tr!("Șterge contul"))]);
        alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");
        alert.connect_response(
            Some("remove"),
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| {
                    if !this.send(Command::RemoveAccount(id)) {
                        this.toast(tr!("Indisponibil în modul demo"));
                    }
                }
            ),
        );
        alert.present(Some(parent));
    }

    // --- setări ---

    pub fn show_preferences(self: &Rc<Self>) {
        self.present();
        let open = self.preferences.borrow().clone();
        if let Some(open) = open {
            return open.window.present();
        }
        let preferences = Preferences::new(&self.window, Rc::new(Bridge(Rc::downgrade(self))));
        preferences.window.connect_close_request(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                this.preferences.take();
                glib::Propagation::Proceed
            }
        ));
        preferences.window.present();
        self.preferences.replace(Some(preferences));
    }

    pub(super) fn refresh_preferences(&self) {
        let open = self.preferences.borrow().clone();
        if let Some(preferences) = open {
            preferences.refresh();
        }
    }

    pub(super) fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings.borrow_mut());
        if !self.demo {
            self.settings.borrow().save();
        }
    }

    /// Programele de AI citesc alegerea din fișier: dacă nu se poate scrie, rămâne și aici cea dinainte și întoarce false.
    fn choose_for_ai(&self, change: impl FnOnce(&mut Vec<String>)) -> bool {
        let before = self.settings.borrow().ai_accounts.clone();
        change(&mut self.settings.borrow_mut().ai_accounts);
        let saved = self.demo || self.settings.borrow().ai_accounts == before || self.settings.borrow().save();
        if !saved {
            self.settings.borrow_mut().ai_accounts = before;
        }
        saved
    }

    fn apply_settings(&self) {
        let settings = self.settings.borrow();
        self.shell.set_moving_colors(settings.moving_colors);
        adw::StyleManager::default().set_color_scheme(match settings.theme {
            Theme::System => adw::ColorScheme::Default,
            Theme::Light => adw::ColorScheme::ForceLight,
            Theme::Dark => adw::ColorScheme::ForceDark,
        });
    }

    /// Dosarul în care s-a salvat ultimul atașament se propune și data viitoare.
    fn remember_save_folder(self: &Rc<Self>) {
        attachments::save_in(self.settings.borrow().save_folder.clone(), glib::clone!(#[weak(rename_to = this)] self, move |folder| {
            this.change_settings(|s| s.save_folder = Some(folder.to_owned()));
        }));
    }

    // --- acțiuni pe mesaje ---

    pub(super) fn row_clicked(self: &Rc<Self>, row: &MessageRow, id: i64, what: Click) {
        match what {
            Click::Tick => self.toggle_pick(id),
            Click::Range => self.pick_range(id),
            Click::Menu(x, y) => self.show_row_menu(id, self.in_list(row, x, y)),
            Click::Row if self.picking() => self.toggle_pick(id),
            Click::Row if id < 0 => self.open_draft(-id),
            // Pe ecran îngust, clicul pe mesajul deja selectat îl arată din nou.
            Click::Row => {
                if self.reader.failed() {
                    self.ask(Ask::Retry);
                }
                self.read_opened();
                self.inner.set_show_content(self.opened.get().is_some());
            }
            Click::Archive => self.click_triage(self.find(id).as_slice(), places::archive),
            Click::Trash => self.click_triage(self.find(id).as_slice(), places::trash),
            Click::Star => {
                let on = self.find(id).is_some_and(|m| !m.header.flags.flagged);
                self.mark(&[id], Mark::Flagged, on);
            }
        }
    }

    /// Mesajele din lista de acum.
    pub(super) fn listed(&self) -> Vec<Message> {
        self.items().filter_map(|item| item.borrow::<Item>().message().cloned()).collect()
    }

    pub(super) fn items(&self) -> impl Iterator<Item = glib::BoxedAnyObject> {
        self.list.model.iter::<glib::BoxedAnyObject>().flatten()
    }

    /// Id-urile mesajelor din listă, în ordinea în care se văd. Lista inteligentă are și rânduri care nu sunt
    /// mesaje, deci locul de aici nu e și locul din listă (vezi `position` și `mail_at`).
    pub(super) fn order(&self) -> Vec<i64> {
        self.items().filter_map(|item| item.borrow::<Item>().message().map(|m| m.id)).collect()
    }

    /// Toate mesajele listei, și cele strânse într-un grup.
    pub(super) fn everyone(&self) -> BTreeSet<i64> {
        let mut all = BTreeSet::new();
        for item in self.items() {
            match &item.borrow::<Item>().row {
                Row::Mail(message) => drop(all.insert(message.id)),
                Row::Group(group) => all.extend(&group.ids),
                Row::More(_) => {}
            }
        }
        all
    }

    /// E în lista de acum, chiar dacă grupul lui e închis?
    pub(super) fn in_view(&self, id: i64) -> bool {
        self.position(id).is_some() || self.everyone().contains(&id)
    }

    /// Locul unui rând în listă.
    pub(super) fn place(&self, slot: Slot) -> Option<u32> {
        self.items().position(|item| item.borrow::<Item>().slot() == slot).map(|at| at as u32)
    }

    pub(super) fn position(&self, id: i64) -> Option<u32> {
        self.place(Slot::Mail(id))
    }

    /// Mesajul de pe acest loc din listă; None dacă acolo e un grup.
    pub(super) fn mail_at(&self, at: u32) -> Option<i64> {
        let item = self.list.model.item(at).and_downcast::<glib::BoxedAnyObject>()?;
        item.borrow::<Item>().message().map(|m| m.id)
    }

    pub(super) fn find(&self, id: i64) -> Option<Message> {
        let listed = self.items().find_map(|item| item.borrow::<Item>().message().filter(|m| m.id == id).cloned());
        listed.or_else(|| self.guest.borrow().as_ref().filter(|g| g.message.id == id).map(|g| g.message.clone()))
    }

    /// Deschide un mesaj ales de aplicație, fără să îl marcheze citit.
    pub(super) fn select(self: &Rc<Self>, id: Option<i64>) {
        // Rândul care pleacă ar lăsa focusul la începutul listei.
        let flags = match self.focused_row() {
            Some(_) => gtk::ListScrollFlags::FOCUS,
            None => gtk::ListScrollFlags::NONE,
        };
        self.opened.set(None);
        self.guest.take();
        self.quiet.set(true);
        self.stay.borrow_mut().extend(id);
        self.reload_messages();
        match id.and_then(|id| self.position(id)) {
            Some(position) => {
                self.list.selection.set_selected(position);
                if position > 0 || flags == gtk::ListScrollFlags::FOCUS {
                    self.scroll_to(position, flags);
                }
            }
            None => {
                self.reader.show_empty();
                self.inner.set_show_content(false);
            }
        }
        self.quiet.set(false);
    }

    // --- căutare și filtre ---

    pub(super) fn searching(&self) -> bool {
        self.list.head.visible_child_name().as_deref() == Some("search")
    }

    pub(super) fn query(&self) -> String {
        if self.searching() { self.list.search.text().trim().to_owned() } else { String::new() }
    }

    pub(super) fn open_search(self: &Rc<Self>) {
        self.choice.close();
        self.stop_picking();
        if !self.accounts.borrow().is_empty() {
            // Pe o coloană câmpul stă în pagina listei.
            self.shell.show(false);
            self.inner.set_show_content(false);
            self.list.head.set_visible_child_name("search");
            self.list.search.grab_focus();
        }
    }

    pub(super) fn close_search(self: &Rc<Self>) {
        if !self.searching() {
            return;
        }
        self.forget_kept();
        self.list.head.set_visible_child_name("plain");
        if self.wide.replace(false) {
            self.show_view();
        }
        self.list.search.set_text("");
        self.release_head_focus();
        self.redraw_messages();
    }

    /// Când se schimbă capul listei, GTK dă focusul primului buton de acolo, iar Spațiu și Enter
    /// l-ar apăsa. Fără focus, tastele ajung la fereastră.
    pub(super) fn release_head_focus(&self) {
        let window = &self.window;
        if gtk::prelude::GtkWindowExt::focus(window).is_some_and(|w| w.is_ancestor(&self.list.head)) {
            gtk::prelude::GtkWindowExt::set_focus(window, None::<&gtk::Widget>);
        }
    }

    fn clear_filters(self: &Rc<Self>) {
        self.list.search.set_text("");
        self.filters.clear();
    }

    // --- lista de mesaje ---

    /// Reface toate rândurile, când se schimbă ceva în afara mesajelor (culori, bife, densitate).
    fn redraw_messages(self: &Rc<Self>) {
        if self.reload_messages() {
            return; // lista nouă și-a făcut deja rândurile
        }
        // Aceeași listă, rânduri refăcute: poziția și selecția rămân.
        if let Some(view) = self.list.scroller.child().and_downcast::<gtk::ListView>() {
            let factory = view.factory();
            view.set_factory(None::<&gtk::ListItemFactory>);
            view.set_factory(factory.as_ref());
        }
    }

    /// Întoarce true dacă toate rândurile s-au refăcut.
    pub(super) fn reload_messages(self: &Rc<Self>) -> bool {
        if self.load_folders() {
            self.view_changed();
            return true;
        }
        let query = self.query();
        let view = self.sidebar.selected();
        let chosen = if matches!(view, View::Drafts | View::Snoozed) { Sort::Newest } else { self.settings.borrow().sort };
        let smart = self.smart();
        let sort = if smart { Sort::Newest } else { chosen };
        let kept = self.keep.borrow().clone();
        let mut filter = Filter {
            text: query.clone(),
            keep: [kept.as_slice(), &self.unstarred.borrow()].concat(),
            scope: self.scope(),
            sort,
            ..self.filters.filter()
        };
        match view {
            _ if self.is_wide() => {}
            View::Starred => filter.starred = true,
            View::Inbox(id) => filter.accounts = vec![id],
            View::Common(_) | View::Folder(_) | View::Snoozed | View::Drafts => {}
        }
        // Ce definește lista. Mesajele găsite de server intră în aceeași listă.
        let shows = Some((view, Filter { keep: Vec::new(), sort: chosen, ..filter.clone() }));
        if *self.shown.borrow() != shows {
            self.most.set(0);
        }
        filter.most = self.most.get();
        if let Some((_, key)) = &shows {
            filter.found = self.follow_search(&Filter { sort: Sort::default(), ..key.clone() });
        }
        let store = self.store.borrow();
        let mut messages = if view == View::Drafts {
            let mut drafts = or_default(store.drafts());
            drafts.retain(|m| {
                let h = &m.header;
                query.is_empty() || !text::matches(&format!("{} {} {}", h.from_name, h.subject, m.preview), &query).is_empty()
            });
            drafts
        } else {
            or_default(store.messages(&filter))
        };
        drop(store);
        self.loaded.set(messages.len());
        if sort == Sort::Unread {
            sections::keep_unread_first(&mut messages, &kept);
        }
        let filtered = (self.filters.is_active() && view != View::Drafts) || !query.is_empty();
        // O acțiune nu atinge mesaje care nu se mai văd. Dacă nu a rămas niciunul bifat, selecția s-a terminat.
        let left = self.picked.borrow_mut().as_mut().is_some_and(|picked| {
            let some = !picked.is_empty();
            picked.retain(|id| messages.iter().any(|m| m.id == id));
            some && picked.is_empty()
        });
        if left {
            self.stop_picking();
            if self.smart() != smart {
                return true; // lista s-a refăcut deja, iar în altă ordine
            }
        }
        self.keep_filling(&messages);
        self.show_counts(&messages, filtered);
        self.show_sort(sort, smart);
        let day = today();
        let new_day = self.day.replace(day) != day;
        let fresh = new_day || *self.shown.borrow() != shows;
        self.shown.replace(shows);
        let items = if smart {
            self.arrange(messages)
        } else {
            let sections = Sections::new(sort).snoozed(self.scope() == Scope::Snoozed);
            let item = |m: Message| {
                let kept = kept.contains(&m.id);
                sections.item(m, kept)
            };
            messages.into_iter().map(item).collect()
        };
        let in_list = || {
            let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
            focus.is_some_and(|w| w.is_ancestor(&self.list.scroller))
        };
        let focused = in_list();
        self.refresh_guest(fresh);
        let laid = if smart { self.settings.borrow().look } else { ListLook::Simple };
        self.list.stage.set_cards(laid == ListLook::Cards);
        // Altă așezare a acelorași mesaje: rândurile sunt altele, dar ce e deschis rămâne deschis.
        let fresh = self.laid.replace(laid) != laid || fresh;
        self.show_messages(items, fresh);

        self.list.stack.set_visible_child_name(self.page(filtered));
        if focused && !in_list() {
            // Lista s-a golit: focusul ar sări pe un buton oarecare, chiar și pe cel de minimizare.
            gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        }
        self.show_picking();
        self.show_extra();
        if !self.demo {
            let folders = self.folders.borrow();
            system::set_badge(&self.app, folders.iter().filter(|f| f.role == Role::Inbox).map(|f| f.unread).sum());
        }
        self.settle_notices();
        self.tray_soon();
        if let Some(message) = self.opened.get().and_then(|id| self.find(id)) {
            self.reader.set_starred(message.header.flags.flagged);
        }
        self.refresh_own();
        self.seek_previews();
        fresh
    }

    /// Ce se vede în locul listei.
    fn page(&self, filtered: bool) -> &'static str {
        let syncing = self.states.borrow().values().any(|s| *s == State::Syncing);
        let inbox = self.view_role() == Some(Role::Inbox);
        let viewed = self.viewed();
        let absent: Vec<i64> = viewed.iter().filter(|f| !f.synced).map(|f| f.id).collect();
        let coming = absent.iter().any(|id| self.pending.borrow().contains_key(id));
        match self.sidebar.selected() {
            _ if self.accounts.borrow().is_empty() => "welcome",
            _ if self.list.model.n_items() > 0 => "list",
            _ if filtered && matches!(self.search_reach().stage, Stage::Running { .. }) => "seeking",
            _ if filtered => "none",
            View::Starred => "stars",
            View::Snoozed => "snoozed",
            View::Drafts => "drafts",
            _ if inbox && syncing => "skeleton",
            _ if coming => "skeleton",
            // Un cont abia adăugat nu are încă nici Inbox.
            _ if !absent.is_empty() || viewed.is_empty() => "absent",
            _ if inbox => "zero",
            _ => "empty",
        }
    }

    fn show_sort(&self, sort: Sort, smart: bool) {
        self.list.sort.set(sort);
        let button = &self.list.sort_button;
        button.set_sensitive(!smart);
        let name = SORTS.iter().find(|(s, _)| *s == sort).map_or("", |(_, name)| i18n::of(name));
        let title = match self.settings.borrow().look {
            ListLook::Cards if smart => tr!("Cardurile au ordinea lor").to_owned(),
            _ if smart => tr!("Lista inteligentă are ordinea ei").to_owned(),
            // În română ordinea se scrie aici cu literă mică; alte limbi au regulile lor.
            _ => trf!("Ordine: {name}", name = if i18n::language().code == "ro" { name.to_lowercase() } else { name.to_owned() }),
        };
        button.set_tooltip_text(Some(&title));
        button.update_property(&[gtk::accessible::Property::Label(&title)]);
        if sort == Sort::Newest {
            button.remove_css_class("on");
        } else {
            button.add_css_class("on");
        }
    }

    /// Felul listei se poate schimba? Nu și cât se caută, se filtrează, se bifează sau cât un mesaj acoperă lista.
    pub(super) fn can_choose(&self) -> bool {
        let covered = self.inner.is_collapsed() && self.inner.shows_content();
        self.is_plain_inbox() && !self.picking() && !covered
    }

    /// Un Inbox întreg, fără filtre și fără căutare.
    fn is_plain_inbox(&self) -> bool {
        let inbox = matches!(self.sidebar.selected(), View::Common(Role::Inbox) | View::Inbox(_));
        inbox && !self.accounts.borrow().is_empty() && !self.filters.is_active() && self.query().is_empty()
    }

    /// Panoul cu felurile listei, sub titlu.
    fn choose_look(&self) {
        if self.choice.is_open() {
            self.choice.close();
        } else if self.can_choose() {
            self.choice.show(&self.list.name, self.settings.borrow().look);
        }
    }

    /// Sub titlu, ce listă e și câte mesaje are, cât încape lângă butoane.
    fn fit_head(&self) {
        let (drawer, alone) = (self.shell.is_drawer(), self.inner.is_collapsed());
        let width = self.list.probe.width();
        // Marginile și cele patru butoane; apoi butonul dosarelor și cel de închidere, când se văd.
        let room = width - 184 - 40 * i32::from(drawer) - 44 * i32::from(alone);
        let filtered = self.list.clear.get_visible();
        let room = if filtered { room - 6 - self.list.clear.measure(gtk::Orientation::Horizontal, -1).1 } else { room };
        let free = self.is_plain_inbox();
        self.list.name.set_can_target(free);
        self.list.name.set_focusable(free);
        self.list.arrow.set_visible(free);

        let counts = self.counts.borrow();
        let (whole, short) = (counts.whole(), counts.short());
        let look = &list_choice::LOOKS[self.settings.borrow().look as usize];
        let (long, name) = (i18n::of(look.long), i18n::of(look.name));
        // De la cel mai lămurit la cel mai scurt; ce nu se vede e în explicația de sub mouse.
        let ways = if free && !whole.is_empty() {
            let mut ways = vec![format!("{long} · {whole}"), format!("{name} · {whole}"), format!("{name} · {short}")];
            // Doar numărul celor necitite.
            ways.extend((counts.unread > 0).then(|| format!("{name} · {}", text::number(counts.unread))));
            ways.extend([long.to_owned(), name.to_owned()]);
            ways
        } else if filtered {
            // Lângă „Șterge filtrele” poate rămâne doar numărul sau nimic.
            let number = Some(self.loaded.get()).filter(|n| *n > 0).map(text::number);
            std::iter::once(whole).chain(number).chain([String::new()]).collect()
        } else {
            vec![whole, short]
        };
        let label = &self.list.subtitle;
        let fits = |text: &&String| {
            let layout = label.create_pango_layout(Some(text));
            // Cifrele de aceeași lățime vin din CSS, prin atribute.
            layout.set_attributes(label.layout().attributes().as_ref());
            width == 0 || layout.pixel_size().0 <= room
        };
        label.set_text(ways.iter().find(fits).or(ways.last()).map_or("", String::as_str));
        label.set_visible(!filtered || !label.text().is_empty());
        label.set_tooltip_text(Some(ways[0].as_str()).filter(|t| !t.is_empty()));
    }

    fn show_counts(&self, messages: &[Message], filtered: bool) {
        let viewed = self.viewed();
        // Fără filtre contează tot dosarul, ca în bara laterală, nu doar ce s-a descărcat.
        let whole = !filtered && !viewed.is_empty();
        let unknown = whole && viewed.iter().any(|f| !f.synced);
        let (total, unread) = if whole {
            viewed.iter().fold((0, 0), |sum, f| (sum.0 + f.total as usize, sum.1 + f.unread as usize))
        } else {
            (messages.len(), messages.iter().filter(|m| !m.header.flags.seen).count())
        };
        let messages = match total {
            _ if self.accounts.borrow().is_empty() => tr!("Niciun cont").to_owned(),
            0 if unknown => String::new(),
            0 => tr!("Niciun mesaj").to_owned(),
            // Lângă „Șterge filtrele” nu încape și „de mesaje”.
            _ if filtered => trn!(total, "Un mesaj găsit", "{n} găsite", "{n} găsite"),
            _ => text::messages(total),
        };
        let told = total > 0 && !filtered && !self.accounts.borrow().is_empty();
        let changed = self.counts.borrow().messages != messages;
        // Cât se scrie în căutare, focusul rămâne în câmp, deci numărul trebuie spus.
        if changed && !self.query().is_empty() {
            widgets::say(&self.window, &messages);
        }
        self.counts.replace(Counts { messages, unread: if told { unread } else { 0 } });
        self.list.clear.set_visible(filtered);
        self.fit_head();
    }

    /// Aceleași mesaje în aceeași ordine, unele cu alt conținut.
    fn rewrite_rows(&self, old: &[glib::BoxedAnyObject], new: &[glib::BoxedAnyObject]) {
        let mut changed = HashSet::new();
        for (old, new) in old.iter().zip(new) {
            let (mut old, mut new) = (old.borrow_mut::<Item>(), new.borrow_mut::<Item>());
            if *old != *new {
                changed.insert(new.slot());
                std::mem::swap(&mut *old, &mut *new);
            }
        }
        self.refresh_rows(&changed);
    }

    /// Rândul unui grup rămâne același când grupul se deschide sau primește mesaje: săgeata lui se rotește, iar
    /// focusul nu se pierde.
    fn rewrite_groups(&self, old: &[glib::BoxedAnyObject], new: &[Item]) {
        let mut changed = HashSet::new();
        for item in old {
            let mut item = item.borrow_mut::<Item>();
            if let Row::Group(old) = &mut item.row
                && let Some(new) = new.iter().find_map(|i| if let Row::Group(g) = &i.row { Some(g).filter(|g| g.kind == old.kind) } else { None })
                && old != new
            {
                *old = new.clone();
                changed.insert(Slot::Group(new.kind));
            }
        }
        self.refresh_rows(&changed);
    }

    /// Umple din nou rândurile al căror conținut s-a schimbat.
    fn refresh_rows(&self, changed: &HashSet<Slot>) {
        if changed.is_empty() {
            return;
        }
        for item in self.list_children().filter(|item| row::slot(item).is_some_and(|slot| changed.contains(&slot))) {
            match item.first_child().and_downcast::<MessageRow>() {
                Some(row) => row.refresh(),
                None => item.first_child().and_downcast::<GroupRow>().iter().for_each(GroupRow::refresh),
            }
        }
    }

    /// Înlocuiește doar porțiunea schimbată, ca lista să nu sară la fiecare actualizare.
    /// `fresh`: altă listă decât cea dinainte, deci se arată de la început.
    fn show_messages(self: &Rc<Self>, messages: Vec<Item>, fresh: bool) {
        let (model, selection) = (&self.list.model, &self.list.selection);
        let old: Vec<glib::BoxedAnyObject> = self.items().collect();
        if !fresh {
            self.rewrite_groups(&old, &messages);
        }
        // O listă nouă se reface cu totul: evidențierea căutării diferă pe fiecare rând.
        let same = |a: &glib::BoxedAnyObject, b: &Item| !fresh && *a.borrow::<Item>() == *b;
        let start = old.iter().zip(&messages).take_while(|(a, b)| same(a, b)).count();
        let end = old[start..]
            .iter()
            .rev()
            .zip(messages[start..].iter().rev())
            .take_while(|(a, b)| same(a, b))
            .count();
        let removed = old.len() - start - end;
        let kept_until = messages.len() - end;
        // Aceleași mesaje, doar cu alt semn (citit, stea): se scriu peste cele vechi. Un rând înlocuit ar pune
        // GTK să refacă stilul tuturor celor 200 de sub el, adică vreo patru cadre pierdute.
        let marked = old[start..].iter().zip(&messages[start..kept_until]).all(|(a, b)| {
            let a = a.borrow::<Item>();
            a.slot() == b.slot() && a.section == b.section
        });
        let in_place = !fresh && removed == kept_until - start && marked;
        let position = self
            .opened
            .get()
            .and_then(|id| messages.iter().position(|m| m.slot() == Slot::Mail(id)));
        let added: Vec<_> = messages
            .into_iter()
            .take(kept_until)
            .skip(start)
            .map(glib::BoxedAnyObject::new)
            .collect();
        let (removed, added) = if in_place {
            self.rewrite_rows(&old[start..start + removed], &added);
            (0, Vec::new())
        } else {
            (removed, added)
        };
        // În lista inteligentă un mesaj citit trece de sus tocmai la „Văzute”. Se schimbă doar rândurile lui: refăcute,
        // cele dintre ele ar muta lista de sub ochi.
        let edits = if self.laid.get() != ListLook::Simple && !fresh {
            sections::edits(removed, added.len(), |a, b| *old[start + a].borrow::<Item>() == *added[b].borrow::<Item>())
        } else {
            vec![(0..removed, 0..added.len())]
        };
        // Un rând refăcut pierde focusul, iar săgețile ar porni iar de la începutul listei.
        let focused = self.focused_slot().filter(|_| !fresh);
        let gone = |at: usize| edits.iter().any(|(old, _)| old.contains(&at));
        let focused = focused.filter(|slot| (0..removed).any(|at| gone(at) && old[start + at].borrow::<Item>().slot() == *slot));
        let refocus = match focused {
            // „Încă 50”: se merge mai departe de la primul abia apărut.
            Some(slot @ Slot::More(_)) => old[start..start + removed].iter().position(|m| m.borrow::<Item>().slot() == slot).filter(|at| *at < added.len()),
            Some(slot) => added.iter().position(|m| m.borrow::<Item>().slot() == slot),
            None => None,
        };
        let refocus = refocus.map(|at| start + at);
        let slots = |items: &[glib::BoxedAnyObject]| items.iter().map(|m| m.borrow::<Item>().slot()).collect::<Vec<_>>();
        if fresh {
            self.list.stage.melt();
        } else if slots(&old[start..start + removed]) != slots(&added) {
            self.list.stage.shift();
        }
        if fresh || removed > 0 || !added.is_empty() {
            let at_top = self.list.scroller.vadjustment().value() < ROW_HEIGHT;
            let view = self.list.scroller.child().and_downcast::<gtk::ListView>();
            if let Some(view) = view.filter(|_| fresh) {
                // Altfel GTK ar ține pe ecran un rând din lista veche, oriunde ar fi ajuns.
                let focused = view.focus_child().is_some();
                view.set_model(None::<&gtk::SingleSelection>);
                self.list.stage.fit_headers();
                model.splice(start as u32, removed as u32, &added);
                view.set_model(Some(selection));
                if focused {
                    view.grab_focus();
                }
            } else {
                // De la coadă, ca locurile de dinainte să rămână bune.
                for (old, new) in edits.iter().rev() {
                    model.splice((start + old.start) as u32, old.len() as u32, &added[new.clone()]);
                }
            }
            // Sub un grup abia deschis nu se mișcă nimic: rândul lui rămâne sub mouse.
            if fresh || (at_top && (start == 0 || self.laid.get() == ListLook::Simple)) {
                self.reveal_first_header();
            }
        }
        let chosen = position.filter(|_| !self.picking()).map(|at| at as u32);
        selection.set_selected(chosen.unwrap_or(gtk::INVALID_LIST_POSITION));
        if let (Some(at), Some(view)) = (chosen.filter(|_| fresh), self.list.scroller.child().and_downcast::<gtk::ListView>())
            && view.has_focus()
        {
            // Pe rând, nu pe lista întreagă: săgețile pornesc de la mesajul deschis.
            view.scroll_to(at, gtk::ListScrollFlags::FOCUS, None);
        }
        if let Some(at) = refocus {
            self.scroll_to(at as u32, gtk::ListScrollFlags::FOCUS);
        }
        if position.is_none() && self.guest.borrow().is_none() {
            // `select` golește întâi `opened`, deci trecerea la mesajul următor nu închide pagina.
            if self.opened.take().is_some() {
                self.inner.set_show_content(false);
            }
            self.reader.show_empty();
        }
    }

    /// Mesajul din conversație, cu starea lui de acum. Altă listă îl închide, ca pe oricare altul.
    fn refresh_guest(&self, fresh: bool) {
        let Some(mut guest) = self.guest.take() else { return };
        // Între timp poate a intrat și el în listă; atunci e un mesaj obișnuit.
        if let Some(message) = self.stored(guest.message.id).filter(|_| !fresh) {
            guest.message = message;
            self.guest.replace(Some(guest));
        }
    }

    /// Duce lista la început. GTK ar ține pe loc rândul de sus, deci mesajele noi ar rămâne
    /// deasupra ecranului, ca și titlul primului grup. Poziția se poate schimba doar după așezarea
    /// în pagină: mai devreme, lista sare la final.
    fn reveal_first_header(self: &Rc<Self>) {
        // O singură așteptare: una veche s-ar potrivi peste o listă încă neașezată.
        let turn = self.reveal.get() + 1;
        self.reveal.set(turn);
        self.revealing.set(true);
        let (frames, height, place) = (Cell::new(0), Cell::new(0.0), Cell::new(0.0));
        self.list.scroller.add_tick_callback(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] glib::ControlFlow::Break, move |scroller, _| {
            if this.reveal.get() != turn {
                return glib::ControlFlow::Break;
            }
            let position = scroller.vadjustment();
            // Înălțimea listei se schimbă cât timp GTK încă o așază.
            let settled = height.replace(position.upper()) == position.upper();
            // Lista deja așezată se mișcă doar dacă o derulează cineva.
            if place.replace(position.value()) != position.value() && settled && frames.get() > 0 {
                this.revealing.set(false);
                return glib::ControlFlow::Break;
            }
            frames.set(if settled { frames.get() + 1 } else { 0 });
            if frames.get() < 4 {
                if frames.get() == 1 && position.value() > 0.0 {
                    // Cât se topește lista veche, cea nouă e deja la locul ei.
                    position.set_value(0.0);
                    place.set(0.0);
                }
                return glib::ControlFlow::Continue;
            }
            this.revealing.set(false);
            position.set_value(0.0);
            glib::ControlFlow::Break
        }));
    }

    pub(super) fn scroll_to(self: &Rc<Self>, position: u32, flags: gtk::ListScrollFlags) {
        if let Some(view) = self.list.scroller.child().and_downcast::<gtk::ListView>() {
            view.scroll_to(position, flags, None);
        }
        if position == 0 {
            self.reveal_first_header();
        } else {
            // O derulare la început, cerută mai devreme, nu mai e valabilă.
            self.reveal.set(self.reveal.get() + 1);
            self.revealing.set(false);
        }
    }

    /// La schimbarea care urmează, GTK ține pe loc pe ecran acest rând sau, dacă el pleacă, pe cel care îi ia locul.
    /// Altfel își alege singur unul, uneori de sub locul schimbat, și lista ar sări.
    pub(super) fn anchor(&self, position: u32) {
        if let Some(view) = self.list.scroller.child().and_downcast::<gtk::ListView>() {
            view.scroll_to(position, gtk::ListScrollFlags::NONE, None);
        }
    }

    /// Rândurile care există acum; GTK le face doar pe cele de pe ecran și din jurul lui.
    pub(super) fn live_rows(&self) -> Vec<MessageRow> {
        self.list_children().filter_map(|item| item.first_child().and_downcast()).collect()
    }

    /// Rândurile și titlurile de grup, așa cum le ține GTK.
    fn list_children(&self) -> impl Iterator<Item = gtk::Widget> {
        let first = self.list.scroller.child().and_then(|view| view.first_child());
        std::iter::successors(first, |item| item.next_sibling())
    }

    /// Reface lista când rândurile își schimbă locul: la trecerea între cea simplă și cea inteligentă și la mutarea
    /// unui expeditor. Rândul lui `first`, sau altul care se vede, rămâne pe același loc din ecran.
    pub(super) fn relay(self: &Rc<Self>, first: Option<i64>) {
        let height = self.list.scroller.height() as f32;
        let section = |id: i64| self.items().find_map(|item| Some(item.borrow::<Item>()).filter(|i| i.slot() == Slot::Mail(id)).map(|i| i.section));
        let mut seen: Vec<(i64, f32, Option<u32>)> = Vec::new();
        for item in self.list_children() {
            if let (Some(Slot::Mail(id)), Some(b)) = (row::slot(&item), item.compute_bounds(&self.list.scroller))
                && item.is_mapped() && b.y() + b.height() > self.list.bar.height() as f32 && b.y() < height
            {
                seen.push((id, b.y(), section(id)));
            }
        }
        seen.sort_by(|a, b| (Some(a.0) != first).cmp(&(Some(b.0) != first)).then(a.1.total_cmp(&b.1)));
        let focus = first.filter(|_| self.focused_slot().is_some());
        self.reload_messages();
        // Unul mutat în alt grup ar trage lista după el.
        let still = seen.iter().find(|(id, _, was)| first == Some(*id) || (was.is_some() && section(*id) == *was));
        if let Some((id, y, _)) = still.or_else(|| seen.iter().find(|(id, ..)| self.position(*id).is_some())) {
            self.keep_at(*id, *y, focus);
        }
    }

    /// Derulează lista abia refăcută până când rândul mesajului `id` ajunge la `y`; `focus`: mesajul care primește
    /// focusul. Ca la `reveal_first_header`, abia după așezarea în pagină: mai devreme, lista sare la final.
    fn keep_at(self: &Rc<Self>, id: i64, y: f32, focus: Option<i64>) {
        let turn = self.reveal.get() + 1;
        self.reveal.set(turn);
        self.revealing.set(true);
        let beat = Cell::new(0);
        self.list.scroller.add_tick_callback(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] glib::ControlFlow::Break, move |scroller, _| {
            if this.reveal.get() != turn {
                return glib::ControlFlow::Break;
            }
            beat.set(beat.get() + 1);
            let view = scroller.child().and_downcast::<gtk::ListView>();
            match (beat.get(), view) {
                (2, Some(view)) => {
                    for (id, flags) in focus.map(|id| (id, gtk::ListScrollFlags::FOCUS)).into_iter().chain([(id, gtk::ListScrollFlags::NONE)]) {
                        if let Some(at) = this.position(id) {
                            view.scroll_to(at, flags, None);
                        }
                    }
                }
                (3.., _) => {
                    let item = this.list_children().find(|item| item.is_mapped() && row::slot(item) == Some(Slot::Mail(id)));
                    if let Some(place) = item.and_then(|item| item.compute_bounds(scroller)) {
                        let position = scroller.vadjustment();
                        position.set_value(position.value() + f64::from(place.y() - y));
                    }
                }
                _ => {}
            }
            // Încă o dată la sfârșit: înălțimea rândurilor de deasupra se află abia când GTK le așază.
            if beat.get() < 6 {
                return glib::ControlFlow::Continue;
            }
            this.revealing.set(false);
            glib::ControlFlow::Break
        }));
    }

    /// Deschide mesajul ca după un clic pe rând.
    pub(super) fn open_by_user(self: &Rc<Self>, id: i64) {
        self.stop_picking();
        if let Some(at) = self.position(id) {
            self.list.selection.set_selected(at);
            self.read_opened();
            self.inner.set_show_content(true);
        }
    }

    /// Rândul care are chiar el focusul, nu un buton de pe el.
    pub(super) fn focused_row(&self) -> Option<MessageRow> {
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window)?;
        focus.first_child().and_downcast()
    }

    /// Rândul unui grup, când are chiar el focusul.
    pub(super) fn focused_group(&self) -> Option<GroupRow> {
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window)?;
        focus.first_child().and_downcast()
    }

    /// Orice rând al listei care are focusul.
    pub(super) fn focused_slot(&self) -> Option<Slot> {
        row::slot(&gtk::prelude::GtkWindowExt::focus(&self.window)?)
    }
}

/// Legătura dintre ferestrele secundare și cea principală.
pub(super) struct Bridge(pub(super) std::rc::Weak<Window>);

impl preferences::Host for Bridge {
    fn demo(&self) -> bool {
        self.0.upgrade().is_none_or(|w| w.demo)
    }

    fn accounts(&self) -> Vec<Account> {
        self.0.upgrade().map(|w| w.accounts.borrow().clone()).unwrap_or_default()
    }

    fn state(&self, account: i64) -> Option<State> {
        self.0.upgrade()?.states.borrow().get(&account).cloned()
    }

    fn settings(&self) -> Settings {
        self.0.upgrade().map(|w| w.settings.borrow().clone()).unwrap_or_default()
    }

    fn change(&self, settings: Settings) {
        if let Some(window) = self.0.upgrade() {
            let before = window.settings.borrow().images;
            let revealed = window.settings.borrow().reveal;
            window.change_settings(|s| *s = settings);
            if window.settings.borrow().reveal != revealed {
                // Cele de pe ecran arată încă ce s-a ales să nu se mai vadă.
                window.withdraw_notices();
            }
            window.apply_settings();
            window.apply_tray();
            window.show_update();
            if window.settings.borrow().images && !before {
                window.allow_images();
            }
            window.redraw_messages();
        }
    }

    fn choose_for_ai(&self, email: &str, on: bool) -> bool {
        self.0.upgrade().is_some_and(|w| w.choose_for_ai(|list| ai::choose(list, email, on)))
    }

    fn add_account(&self) {
        if let Some(window) = self.0.upgrade() {
            window.show_setup().show_welcome();
        }
    }

    fn change_password(&self, account: i64) {
        if let Some(window) = self.0.upgrade() {
            window.ask_password(account);
        }
    }

    fn set_color(&self, account: i64, color: u8) {
        if let Some(window) = self.0.upgrade() {
            window.set_color(account, color);
        }
    }

    fn set_signature(&self, account: i64, signature: &str) {
        if let Some(window) = self.0.upgrade() {
            if let Err(e) = window.store.borrow().set_signature(account, signature) {
                eprintln!("semnătura contului: {e}");
            }
            // Se scrie literă cu literă, deci nu se reface toată fereastra, ca la nume.
            if let Some(account) = window.accounts.borrow_mut().iter_mut().find(|a| a.id == account) {
                account.signature = signature.to_owned();
            }
        }
    }

    fn rename(&self, account: i64, name: &str, full_name: &str) {
        if let Some(window) = self.0.upgrade() {
            if let Err(e) = window.store.borrow().rename_account(account, name, full_name) {
                eprintln!("numele contului: {e}");
            }
            window.reload_accounts();
        }
    }

    fn remove(&self, account: i64, parent: &gtk::Widget) {
        if let Some(window) = self.0.upgrade() {
            window.confirm_removal(account, parent);
        }
    }

    fn folders(&self) -> Vec<Folder> {
        self.0.upgrade().map(|w| w.folders.borrow().clone()).unwrap_or_default()
    }

    fn rules(&self) -> Vec<Rule> {
        self.0.upgrade().map(|w| or_default(w.store.borrow().rules())).unwrap_or_default()
    }

    fn add_rule(&self, rule: &Rule) -> bool {
        self.0.upgrade().is_some_and(|w| or_default(w.store.borrow_mut().add_rule(rule).map(|_| true)))
    }

    fn remove_rule(&self, id: i64) {
        if let Some(window) = self.0.upgrade() {
            or_default(window.store.borrow().remove_rule(id));
        }
    }

    fn tray_seen(&self) -> bool {
        self.0.upgrade().is_some_and(|w| w.tray.borrow().as_ref().is_some_and(|tray| tray.is_seen()))
    }

    fn quiet(&self) -> Option<String> {
        self.0.upgrade()?.quiet_words()
    }

    fn end_quiet(&self) {
        if let Some(window) = self.0.upgrade() {
            window.pause_notifications("off");
        }
    }

    fn probe_notification(&self) {
        if let Some(window) = self.0.upgrade() {
            window.probe_notification();
        }
    }

    fn quit(&self) {
        if let Some(window) = self.0.upgrade() {
            window.quit();
        }
    }
}

/// Rânduri goale cât timp vin primele mesaje.
fn skeleton() -> gtk::Box {
    let list = widgets::column(0);
    for (first, second) in [(120, 200), (150, 164), (96, 220), (134, 182)] {
        let lines = widgets::column(8);
        lines.set_height_request(60);
        lines.set_margin_top(12);
        lines.set_margin_start(28);
        lines.set_margin_end(24);
        for (width, opacity) in [(first, 1.0), (second, 1.0), (224, 0.6)] {
            let bone = widgets::column(0);
            bone.add_css_class("bone");
            bone.set_halign(gtk::Align::Start);
            bone.set_width_request(width);
            bone.set_opacity(opacity);
            lines.append(&bone);
        }
        list.append(&lines);
    }
    list
}

impl ListPane {
    fn new(filters: &adw::WrapBox) -> Self {
        // Titlu, număr de mesaje, căutare
        let menu = widgets::icon_button("panel-left", tr!("Arată dosarele"));
        menu.set_visible(false);
        let title = widgets::label(tr!("Inbox"), &["t-title"]);
        let subtitle = widgets::label("", &["t-meta", "ink-3", "tnum"]);
        let clear = widgets::link(tr!("Șterge filtrele"), "t-meta");
        clear.set_action_name(Some("win.clear-filters"));
        clear.set_visible(false);
        let line = widgets::row(6);
        line.append(&subtitle);
        line.append(&clear);
        let titles = widgets::column(0);
        titles.set_valign(gtk::Align::Center);
        titles.set_hexpand(true);
        titles.add_css_class("head-titles");
        let arrow = widgets::icon("chevron-down", 12);
        arrow.set_visible(false);
        let words = widgets::row(4);
        words.append(&title);
        words.append(&arrow);
        let name = gtk::Button::builder().child(&words).css_classes(["rm", "head-name"]).halign(gtk::Align::Start).focus_on_click(false).build();
        titles.append(&name);
        titles.append(&line);
        let search_button = widgets::icon_button("search", &format!("{} (Ctrl+F)", tr!("Caută")));
        let pick_button = widgets::icon_button("list-checks", tr!("Selectează mai multe"));
        let sort_button = widgets::icon_button("arrow-up-down", tr!("Ordine"));
        let more = widgets::icon_button("ellipsis-vertical", tr!("Mai multe"));
        // Butoanele plutesc peste listă; aici e doar locul lor.
        let tools_glass = Glass::new(Optics::CAPSULE, &widgets::capsule(&[search_button.clone(), sort_button.clone(), pick_button.clone(), more.clone()]));
        let tools = widgets::row(0);
        tools.set_valign(gtk::Align::Center);
        let close = widgets::close_button();
        close.set_visible(false);
        let plain = widgets::row(8);
        plain.append(&menu);
        plain.append(&titles);
        plain.append(&tools);
        plain.append(&close);

        let search = widgets::search_field(tr!("Caută în expeditor, subiect și conținut"));
        search.set_valign(gtk::Align::Center);
        let search_close = widgets::icon_button("x", tr!("Închide căutarea"));
        let searching = widgets::row(8);
        searching.append(&search);
        searching.append(&search_close);

        let pick_close = widgets::icon_button("x", tr!("Renunță la selecție"));
        let pick_title = widgets::label("", &["t-title", "tnum"]);
        pick_title.set_hexpand(true);
        let pick_tick = widgets::column(0);
        pick_tick.add_css_class("tick");
        pick_tick.set_valign(gtk::Align::Center);
        let mark = widgets::icon("check", 12);
        mark.set_vexpand(true);
        pick_tick.append(&mark);
        let every = widgets::row(8);
        every.append(&widgets::label(tr!("toate"), &["t-ui"]));
        every.append(&pick_tick);
        let pick_every = gtk::Button::builder()
            .child(&every)
            .css_classes(["rm", "pick-every"])
            .accessible_role(gtk::AccessibleRole::Checkbox)
            .tooltip_text(format!("{} (Ctrl+A)", tr!("Selectează toate")))
            .valign(gtk::Align::Center)
            .build();
        let picking = widgets::row(8);
        picking.append(&pick_close);
        picking.append(&pick_title);
        picking.append(&pick_every);
        let pick_actions = Act::ALL.map(|_| widgets::icon_button("check", ""));
        let actions_glass = Glass::new(Optics::CAPSULE, &widgets::capsule(&pick_actions));
        let actions = widgets::row(0);
        actions.set_halign(gtk::Align::Start);
        actions.set_valign(gtk::Align::Start);
        actions.set_margin_start(16);
        let pick_hint = widgets::label(tr!("Shift+clic până aici · Ctrl+A toate · Esc gata"), &["t-meta", "ink-3"]);
        pick_hint.set_visible(false);
        pick_hint.set_margin_start(20);
        pick_hint.set_margin_end(16);
        let picked = widgets::column(10);
        picked.append(&actions);
        picked.append(&pick_hint);
        // Același loc ca filtrele, ca rândurile să nu se miște la prima bifă.
        let second = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).transition_duration(120).build();
        second.add_named(filters, Some("filters"));
        second.add_named(&picked, Some("actions"));

        let head = gtk::Stack::builder().transition_type(gtk::StackTransitionType::Crossfade).transition_duration(120).build();
        head.set_hexpand(true);
        head.add_named(&plain, Some("plain"));
        head.add_named(&searching, Some("search"));
        head.add_named(&picking, Some("pick"));
        let bar = widgets::row(0);
        bar.append(&head);

        let bands = widgets::column(8);
        bands.set_margin_start(12);
        bands.set_margin_end(12);
        bands.set_margin_bottom(8);
        bands.set_visible(false);
        let extra = adw::WrapBox::builder().child_spacing(8).line_spacing(4).build();
        extra.set_margin_start(20);
        extra.set_margin_end(16);
        extra.set_margin_bottom(8);
        extra.set_visible(false);
        let stack = gtk::Stack::builder().vexpand(true).build();
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        super::motion::glide(&scroller, super::frames::What::List);

        let top = widgets::column(0);
        top.add_css_class("scroll-bar-top");
        top.set_valign(gtk::Align::Start);
        top.append(&widgets::toolbar(&bar, 16, 16));
        top.append(&second);
        top.append(&bands);
        top.append(&extra);
        let probe = gtk::DrawingArea::builder().can_target(false).build();
        let measured = gtk::Overlay::builder().child(&top).valign(gtk::Align::Start).build();
        measured.add_overlay(&probe);
        let stage = ListStage::new(&stack);
        let floating = GlassHost::new(&stage);
        floating.set_vexpand(true);
        floating.set_bar(&measured);
        floating.pin(&tools_glass, &tools, &head, "plain");
        floating.pin(&actions_glass, &actions, &second, "actions");
        let widget = widgets::column(0);
        widget.add_css_class("list-pane");
        widget.append(&floating);
        let bar = top;

        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        // Mesajele sunt deja ordonate; sortarea doar le împarte pe grupuri.
        let sections = gtk::CustomSorter::new(|a, b| {
            let section = |object: &glib::Object| {
                object.downcast_ref::<glib::BoxedAnyObject>().map_or(0, |m| m.borrow::<Item>().section)
            };
            section(a).cmp(&section(b)).into()
        });
        let sorted = gtk::SortListModel::builder().model(&model).section_sorter(&sections).build();
        let selection = gtk::SingleSelection::builder()
            .model(&sorted)
            .autoselect(false)
            .can_unselect(true)
            .build();

        Self {
            widget, menu, close, head, title, subtitle, clear, tools, name, arrow, search_button, sort_button, more, search,
            search_close, pick_button, pick_title, pick_close, pick_every, pick_tick, pick_actions, pick_hint, second, bands, extra, bar, probe, stack, stage, scroller, model,
            selection, sort: Rc::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::testing::with;

    #[test]
    fn the_title_says_how_many_are_unread() {
        let of = |total, unread| {
            let counts = Counts { messages: text::messages(total), unread };
            (counts.whole(), counts.short())
        };
        assert_eq!(of(1610, 2), ("1.610 mesaje, 2 necitite".into(), "2 necitite".into()));
        assert_eq!(of(20, 20), ("20 de mesaje, 20 necitite".into(), "20 necitite".into()));
        assert_eq!(of(1, 1), ("1 mesaj, 1 necitit".into(), "1 necitit".into()));
        assert_eq!(of(5, 0), ("5 mesaje".into(), "5 mesaje".into()));
        assert_eq!(with("en", || of(1610, 1).1), "1 unread");
    }
}
