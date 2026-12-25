//! Câți pixeli desenează WebKit pentru unul al paginii.
//!
//! WebKitGTK știe doar scări întregi și o ia pe cea rotunjită în sus: pe un ecran la 133% desenează ca la
//! 200%, de peste două ori mai mulți pixeli decât se văd, iar derularea și trasul de margine se împiedică.
//! Rotunjită în jos, vederea poate avea exact pixelii ecranului, cu pagina mărită la loc. (Invers, o vedere
//! mai mică decât pagina nu merge: WebKit nu scrie sub 9 pixeli de-ai ei, deci textul mic ar ieși mai mare.)
//!
//! Scara nu se poate cere altfel: vederea o află doar de la `gtk_widget_get_scale_factor`. Programul are deci
//! funcția aceasta sub același nume și răspunde el pentru vederile WebKit; pentru restul întreabă GTK. Dacă
//! WebKit n-ar mai trece pe aici, totul se vede la fel, doar că desenează la scara lui.

use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::{ffi, gdk, glib};

static ASKED: AtomicBool = AtomicBool::new(false);

/// Scara unei vederi pe un ecran cu scara aceasta. None: WebKit nu ne-a întrebat pe noi.
pub fn whole(screen: f64) -> Option<i32> {
    ASKED.load(Ordering::Relaxed).then_some(under(screen))
}

fn under(screen: f64) -> i32 {
    (screen + 0.01).floor().max(1.0) as i32
}

type Real = unsafe extern "C" fn(*mut ffi::GtkWidget) -> c_int;

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// Funcția din GTK, cea ascunsă de a noastră.
fn real() -> Option<Real> {
    const NEXT: *mut c_void = -1isize as *mut c_void;
    static REAL: OnceLock<Option<Real>> = OnceLock::new();
    // SAFETY: numele și semnătura sunt cele din gtkwidget.h; dlsym întoarce adresa ei sau nimic.
    *REAL.get_or_init(|| unsafe { std::mem::transmute(dlsym(NEXT, c"gtk_widget_get_scale_factor".as_ptr())) })
}

/// # Safety
/// O cheamă GTK, WebKit și gtk-rs, cu un widget adevărat.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtk_widget_get_scale_factor(widget: *mut ffi::GtkWidget) -> c_int {
    // SAFETY: doar citiri, fără să țină widgetul: poate fi întrebat și cât se naște sau se oprește.
    unsafe {
        if glib::gobject_ffi::g_type_check_instance_is_a(widget.cast(), webkit6::ffi::webkit_web_view_get_type()) == 0 {
            return real().map_or(1, |real| real(widget));
        }
        ASKED.store(true, Ordering::Relaxed);
        let native = ffi::gtk_widget_get_native(widget);
        let surface = if native.is_null() { std::ptr::null_mut() } else { ffi::gtk_native_get_surface(native) };
        let screen = if surface.is_null() { 1.0 } else { gdk::ffi::gdk_surface_get_scale(surface) };
        under(screen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_never_draws_more_than_the_screen_shows() {
        let scales = [0.0, 1.0, 1.25, 4.0 / 3.0, 1.75, 1.999, 2.0, 2.5, 3.0];
        assert_eq!(scales.map(under), [1, 1, 1, 1, 1, 2, 2, 2, 3]);
        // Funcția din GTK se găsește, deci widgeturile obișnuite primesc răspunsul lui.
        assert!(real().is_some());
    }
}
