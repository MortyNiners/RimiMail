//! Copierea codului din notificare, cu aplicația în fundal.
//!
//! Pe Wayland scrie în clipboard doar cine are tastatura, dovedită cu numărul primit la intrarea ei în
//! fereastră. O notificare nu dă tastatura nimănui, iar GDK trimite numărul ultimei apăsări, pe care
//! GNOME îl refuză fără să spună. Așa că se deschide o clipă o fereastră cât un punct, iar cererea se
//! trimite de aici, cu numărul bun. La fel face și `wl-copy`.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Write;
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::APP_ID;

/// Cât se așteaptă tastatura.
const PATIENCE: Duration = Duration::from_secs(1);
/// Închisă chiar când primește tastatura, fereastra poate încurca GNOME.
const STAY: Duration = Duration::from_millis(50);
/// Cât mai așteaptă un cod necopiat să vină fereastra în față. Mai târziu, ar lua locul a ceva copiat între timp.
const LATER: Duration = Duration::from_secs(60);

thread_local! {
    /// A câta cerere e: una nouă o înlocuiește pe cea care așteaptă.
    static TURN: Cell<u32> = const { Cell::new(0) };
}

fn next_turn() -> u32 {
    TURN.set(TURN.get().wrapping_add(1));
    TURN.get()
}

/// Copiază `text`, apoi spune dacă a reușit.
pub(super) fn copy(display: &gdk::Display, text: &str, done: impl FnOnce(bool) + 'static) {
    next_turn();
    if !is_wayland(display) {
        // X11 nu cere tastatura.
        display.clipboard().set_text(text);
        return done(true);
    }
    let window = gtk::Window::builder()
        .display(display)
        .title("RimiMail")
        .decorated(false)
        .resizable(false)
        .default_width(1)
        .default_height(1)
        .child(&gtk::Box::default())
        .css_classes(["blink"])
        .build();
    let done = Rc::new(Cell::new(Some(done)));
    window.connect_is_active_notify(glib::clone!(#[strong] done, #[to_owned] text, move |window| {
        if !window.is_active() {
            return;
        }
        let Some(done) = done.take() else { return };
        let copied = offer(&WidgetExt::display(window), &text);
        let window = window.clone();
        glib::timeout_add_local_once(STAY, move || {
            window.destroy();
            done(copied);
        });
    }));
    window.present();
    // Altfel GNOME nu ar ști a cui e și ar arăta o clipă o iconiță necunoscută. Înainte de `present`
    // fereastra nu are încă unde să țină numele.
    if let Some(surface) = window.surface() {
        let id = CString::new(APP_ID).unwrap_or_default();
        unsafe { gdk_wayland_toplevel_set_application_id(surface.as_ptr().cast(), id.as_ptr()) };
    }
    glib::timeout_add_local_once(PATIENCE, move || {
        if let Some(done) = done.take() {
            window.destroy();
            done(false);
        }
    });
}

/// Copiază când fereastra ajunge în față, dacă ajunge curând.
pub(super) fn copy_in(window: &impl IsA<gtk::Window>, text: &str) {
    let window = window.as_ref();
    if window.is_active() {
        offer(&WidgetExt::display(window), text);
        return;
    }
    let (turn, asked) = (next_turn(), Instant::now());
    let handler: Rc<Cell<Option<glib::SignalHandlerId>>> = Rc::default();
    let id = window.connect_is_active_notify(glib::clone!(#[strong] handler, #[to_owned] text, move |window| {
        if window.is_active() && let Some(id) = handler.take() {
            window.disconnect(id);
            if TURN.get() == turn && asked.elapsed() < LATER {
                offer(&WidgetExt::display(window), &text);
            }
        }
    }));
    handler.set(Some(id));
}

fn is_wayland(display: &gdk::Display) -> bool {
    display.type_().name() == "GdkWaylandDisplay"
}

// --- protocolul ---

#[repr(C)]
struct Interface {
    name: *const c_char,
    version: c_int,
    method_count: c_int,
    methods: *const c_void,
    event_count: c_int,
    events: *const c_void,
}

/// Orice obiect Wayland.
enum Proxy {}
enum Queue {}

#[link(name = "wayland-client")]
unsafe extern "C" {
    static wl_registry_interface: Interface;
    static wl_keyboard_interface: Interface;
    static wl_data_device_manager_interface: Interface;
    static wl_data_device_interface: Interface;
    static wl_data_source_interface: Interface;

    fn wl_display_create_queue(display: *mut Proxy) -> *mut Queue;
    fn wl_display_roundtrip_queue(display: *mut Proxy, queue: *mut Queue) -> c_int;
    fn wl_event_queue_destroy(queue: *mut Queue);
    fn wl_proxy_create_wrapper(proxy: *mut Proxy) -> *mut Proxy;
    fn wl_proxy_wrapper_destroy(wrapper: *mut Proxy);
    fn wl_proxy_set_queue(proxy: *mut Proxy, queue: *mut Queue);
    fn wl_proxy_get_version(proxy: *mut Proxy) -> u32;
    fn wl_proxy_add_listener(proxy: *mut Proxy, handlers: *const *const c_void, data: *mut c_void) -> c_int;
    fn wl_proxy_marshal_flags(proxy: *mut Proxy, request: u32, new: *const Interface, version: u32, flags: u32, ...) -> *mut Proxy;
    fn wl_proxy_destroy(proxy: *mut Proxy);
}

unsafe extern "C" {
    fn gdk_wayland_display_get_wl_display(display: *mut gdk::ffi::GdkDisplay) -> *mut Proxy;
    fn gdk_wayland_toplevel_set_application_id(toplevel: *mut gdk::ffi::GdkToplevel, id: *const c_char);
    fn gdk_wayland_seat_get_wl_seat(seat: *mut gdk::ffi::GdkSeat) -> *mut Proxy;
}

/// Cererile folosite, după locul lor în protocol.
const GET_REGISTRY: u32 = 1;
const BIND: u32 = 0;
const GET_KEYBOARD: u32 = 1;
const KEYBOARD_RELEASE: u32 = 0;
const CREATE_SOURCE: u32 = 0;
const GET_DEVICE: u32 = 1;
const OFFER: u32 = 0;
const SOURCE_DESTROY: u32 = 1;
const SET_SELECTION: u32 = 1;
const DEVICE_RELEASE: u32 = 2;
const OFFER_DESTROY: u32 = 2;
/// Obiectul dispare odată cu cererea.
const DESTROY: u32 = 1;

#[derive(Default)]
struct Found {
    /// Numele și versiunea lui `wl_data_device_manager`.
    manager: Option<(u32, u32)>,
    serial: Option<u32>,
}

unsafe extern "C" fn global(found: *mut c_void, _: *mut Proxy, name: u32, interface: *const c_char, version: u32) {
    unsafe {
        if CStr::from_ptr(interface) == c"wl_data_device_manager" {
            (*found.cast::<Found>()).manager = Some((name, version));
        }
    }
}

unsafe extern "C" fn global_remove(_: *mut c_void, _: *mut Proxy, _: u32) {}

unsafe extern "C" fn keymap(_: *mut c_void, _: *mut Proxy, _: u32, file: c_int, _: u32) {
    drop(unsafe { OwnedFd::from_raw_fd(file) });
}

unsafe extern "C" fn enter(found: *mut c_void, _: *mut Proxy, serial: u32, _: *mut Proxy, _: *mut c_void) {
    unsafe { (*found.cast::<Found>()).serial = Some(serial) };
}

unsafe extern "C" fn leave(found: *mut c_void, _: *mut Proxy, _: u32, _: *mut Proxy) {
    unsafe { (*found.cast::<Found>()).serial = None };
}

unsafe extern "C" fn key(_: *mut c_void, _: *mut Proxy, _: u32, _: u32, _: u32, _: u32) {}
unsafe extern "C" fn modifiers(_: *mut c_void, _: *mut Proxy, _: u32, _: u32, _: u32, _: u32, _: u32) {}
unsafe extern "C" fn repeat_info(_: *mut c_void, _: *mut Proxy, _: i32, _: i32) {}

unsafe extern "C" fn target(_: *mut c_void, _: *mut Proxy, _: *const c_char) {}

/// Cineva lipește. Un cod încape întreg în țeavă, deci scrierea nu așteaptă pe nimeni.
unsafe extern "C" fn send(text: *mut c_void, _: *mut Proxy, _: *const c_char, file: c_int) {
    unsafe {
        let mut file = std::fs::File::from(OwnedFd::from_raw_fd(file));
        let _ = file.write_all(CStr::from_ptr(text.cast()).to_bytes());
    }
}

/// Altcineva a copiat ceva, deci textul nu mai e al nostru.
unsafe extern "C" fn cancelled(text: *mut c_void, source: *mut Proxy) {
    unsafe {
        wl_proxy_marshal_flags(source, SOURCE_DESTROY, null(), wl_proxy_get_version(source), DESTROY);
        drop(CString::from_raw(text.cast()));
    }
}

/// Unele medii îi arată și acestui dispozitiv ce e în clipboard. Ofertele se primesc doar ca să se
/// închidă: una venită după ce dispozitivul a dispărut ar strica toată conexiunea.
unsafe extern "C" fn data_offer(offers: *mut c_void, _: *mut Proxy, offer: *mut Proxy) {
    unsafe { (*offers.cast::<RefCell<Vec<*mut Proxy>>>()).borrow_mut().push(offer) };
}

unsafe extern "C" fn drag_enter(_: *mut c_void, _: *mut Proxy, _: u32, _: *mut Proxy, _: i32, _: i32, _: *mut Proxy) {}
unsafe extern "C" fn drag_motion(_: *mut c_void, _: *mut Proxy, _: u32, _: i32, _: i32) {}
unsafe extern "C" fn selection(_: *mut c_void, _: *mut Proxy, _: *mut Proxy) {}

unsafe extern "C" fn dropped(_: *mut c_void, _: *mut Proxy) {}
unsafe extern "C" fn action(_: *mut c_void, _: *mut Proxy, _: u32) {}

/// Funcțiile au fiecare alți parametri; biblioteca le cheamă după semnătura din protocol.
struct Handlers<const N: usize>([*const c_void; N]);
unsafe impl<const N: usize> Sync for Handlers<N> {}

impl<const N: usize> Handlers<N> {
    fn listen(&'static self, proxy: *mut Proxy, data: *mut c_void) {
        unsafe { wl_proxy_add_listener(proxy, self.0.as_ptr(), data) };
    }
}

static REGISTRY: Handlers<2> = Handlers([global as *const c_void, global_remove as *const c_void]);
static KEYBOARD: Handlers<6> = Handlers([
    keymap as *const c_void, enter as *const c_void, leave as *const c_void,
    key as *const c_void, modifiers as *const c_void, repeat_info as *const c_void,
]);
static SOURCE: Handlers<6> = Handlers([
    target as *const c_void, send as *const c_void, cancelled as *const c_void,
    dropped as *const c_void, dropped as *const c_void, action as *const c_void,
]);

static DEVICE: Handlers<6> = Handlers([
    data_offer as *const c_void, drag_enter as *const c_void, dropped as *const c_void,
    drag_motion as *const c_void, dropped as *const c_void, selection as *const c_void,
]);

/// Pune textul în clipboard, dacă o fereastră de-a noastră are acum tastatura.
fn offer(display: &gdk::Display, text: &str) -> bool {
    if !is_wayland(display) {
        display.clipboard().set_text(text);
        return true;
    }
    let (Some(seat), Ok(text)) = (display.default_seat(), CString::new(text)) else { return false };
    unsafe {
        let screen = gdk_wayland_display_get_wl_display(display.to_glib_none().0);
        let seat = gdk_wayland_seat_get_wl_seat(seat.to_glib_none().0);
        if screen.is_null() || seat.is_null() {
            return false;
        }
        // Pe o coadă a noastră, ca răspunsurile să vină acum, fără să treacă nimic prin GDK.
        let queue = wl_display_create_queue(screen);
        let (own_screen, own_seat) = (wl_proxy_create_wrapper(screen), wl_proxy_create_wrapper(seat));
        wl_proxy_set_queue(own_screen, queue);
        wl_proxy_set_queue(own_seat, queue);
        let mut found = Found::default();
        let data: *mut Found = &mut found;
        let registry = wl_proxy_marshal_flags(own_screen, GET_REGISTRY, &wl_registry_interface, 1, 0, null_mut::<c_void>());
        REGISTRY.listen(registry, data.cast());
        // O tastatură abia cerută află pe loc dacă e într-o fereastră de-a noastră.
        let version = wl_proxy_get_version(seat);
        let keyboard = wl_proxy_marshal_flags(own_seat, GET_KEYBOARD, &wl_keyboard_interface, version, 0, null_mut::<c_void>());
        KEYBOARD.listen(keyboard, data.cast());
        wl_display_roundtrip_queue(screen, queue);
        let offers: RefCell<Vec<*mut Proxy>> = RefCell::default();
        let mut gone = null_mut();
        let copied = match ((*data).manager, (*data).serial) {
            // Prima versiune nu are cum să închidă un dispozitiv.
            (Some((name, version)), Some(serial)) if version >= 2 => {
                let kind = &wl_data_device_manager_interface;
                let version = version.min(3);
                let manager = wl_proxy_marshal_flags(registry, BIND, kind, version, 0, name, kind.name, version, null_mut::<c_void>());
                let device = wl_proxy_marshal_flags(manager, GET_DEVICE, &wl_data_device_interface, version, 0, null_mut::<c_void>(), seat);
                DEVICE.listen(device, (&raw const offers).cast_mut().cast());
                // Sursa trăiește mai mult decât coada: o ascultă GDK, împreună cu ale lui.
                wl_proxy_set_queue(manager, null_mut());
                let source = wl_proxy_marshal_flags(manager, CREATE_SOURCE, &wl_data_source_interface, version, 0, null_mut::<c_void>());
                SOURCE.listen(source, text.into_raw().cast());
                for kind in [c"text/plain;charset=utf-8", c"text/plain", c"UTF8_STRING"] {
                    wl_proxy_marshal_flags(source, OFFER, null(), version, 0, kind.as_ptr());
                }
                wl_proxy_marshal_flags(device, SET_SELECTION, null(), version, 0, source, serial);
                // Rămâne aici până confirmă compozitorul: poate tocmai îi trimite încă o ofertă.
                wl_proxy_marshal_flags(device, DEVICE_RELEASE, null(), version, 0);
                gone = device;
                wl_proxy_destroy(manager);
                true
            }
            _ => false,
        };
        if version >= 3 {
            wl_proxy_marshal_flags(keyboard, KEYBOARD_RELEASE, null(), version, DESTROY);
        } else {
            wl_proxy_destroy(keyboard);
        }
        wl_proxy_destroy(registry);
        // Cererile au ajuns la compozitor înainte să se închidă fereastra.
        wl_display_roundtrip_queue(screen, queue);
        for offer in offers.take() {
            wl_proxy_marshal_flags(offer, OFFER_DESTROY, null(), wl_proxy_get_version(offer), DESTROY);
        }
        if !gone.is_null() {
            wl_proxy_destroy(gone);
        }
        wl_proxy_wrapper_destroy(own_seat);
        wl_proxy_wrapper_destroy(own_screen);
        wl_event_queue_destroy(queue);
        copied
    }
}
