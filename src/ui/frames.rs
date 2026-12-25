//! Contorul de cadre: `RIMIMAIL_FRAMES=1 rimimail` scrie o dată pe secundă, cât se mișcă ceva, câte cadre
//! au ajuns pe ecran și cât a durat între ele. Doar numere, nimic din mesaje; oprit, nu face nimic.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib};

/// Ce s-a mișcat.
#[derive(Clone, Copy)]
pub enum What {
    List = 1,
    Mail = 2,
    Motion = 4,
    Size = 8,
}

const NAMES: [(What, &str); 4] = [(What::List, "lista"), (What::Mail, "mesaj"), (What::Motion, "mișcare"), (What::Size, "mărime")];
/// Peste atât, fereastra stătea pur și simplu, dacă nu cumva a ținut-o pe loc firul principal.
const STILL: i64 = 100_000;

static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("RIMIMAIL_FRAMES").is_some_and(|v| v == "1"));

thread_local! {
    static MOVED: Cell<u8> = const { Cell::new(0) };
    static HOLES: Cell<u32> = const { Cell::new(0) };
}

pub fn mark(what: What) {
    if *ON {
        MOVED.set(MOVED.get() | what as u8);
    }
}

/// Un cadru în care o parte din mesaj nu era încă desenată.
pub fn hole() {
    if *ON {
        HOLES.set(HOLES.get() + 1);
    }
}

/// Un cadru, în microsecunde.
#[derive(Clone, Copy, Default)]
struct Frame {
    number: i64,
    /// Când a ajuns pe ecran; 0 cât nu se știe.
    shown: i64,
    /// Cât a lucrat firul principal: așezare, desen și trimiterea către placă.
    busy: i64,
    /// Procesorul folosit de firul principal până la sfârșitul lui.
    work: i64,
    /// Începutul și sfârșitul lui, după ceasul nostru.
    at: i64,
}

#[derive(Default)]
struct Meter {
    began: Option<Instant>,
    frames: Vec<Frame>,
    size: (i32, i32),
    timer: bool,
}

/// Urmărește fereastra în care stă `widget`.
pub fn watch(widget: &impl IsA<gtk::Widget>) {
    if !*ON {
        return;
    }
    widget.connect_realize(|widget| {
        let widget = widget.upcast_ref::<gtk::Widget>();
        let Some(clock) = widget.frame_clock() else { return };
        let native = widget.native();
        let kind = native.as_ref().and_then(|n| n.renderer()).map(|r| r.type_().name());
        let scale = native.and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
        eprintln!("cadre: desen cu {}, scara {scale:.4}", kind.unwrap_or("nimic"));
        let meter = Rc::new(RefCell::new(Meter::default()));
        clock.connect_before_paint(glib::clone!(#[strong] meter, move |_| meter.borrow_mut().began = Some(Instant::now())));
        let start = Instant::now();
        clock.connect_after_paint(glib::clone!(#[strong] meter, #[weak] widget, move |clock| {
            let mut m = meter.borrow_mut();
            let size = widget.native().map_or((0, 0), |n| (n.width(), n.height()));
            if std::mem::replace(&mut m.size, size) != size {
                mark(What::Size);
            }
            let busy = m.began.take().map_or(0, |b| b.elapsed().as_micros() as i64);
            m.frames.push(Frame { number: clock.frame_counter(), shown: 0, busy, work: worked(), at: start.elapsed().as_micros() as i64 });
            if !std::mem::replace(&mut m.timer, true) {
                drop(m);
                every_second(&meter, clock);
            }
        }));
    });
}

fn every_second(meter: &Rc<RefCell<Meter>>, clock: &gdk::FrameClock) {
    glib::timeout_add_local(Duration::from_secs(1), glib::clone!(#[strong] meter, #[strong] clock, move || {
        let mut m = meter.borrow_mut();
        for frame in m.frames.iter_mut().filter(|f| f.shown == 0) {
            let Some(times) = clock.timings(frame.number).filter(gdk::FrameTimings::is_complete) else { continue };
            // Unele ecrane nu spun când au arătat cadrul.
            frame.shown = if times.presentation_time() > 0 { times.presentation_time() } else { times.frame_time() };
        }
        let done: Vec<Frame> = m.frames.iter().take_while(|f| f.shown > 0).copied().collect();
        let (_, refresh) = (0, clock.current_timings().map_or(0, |t| t.refresh_interval()));
        let moved = MOVED.replace(0);
        if moved != 0 && let Some(line) = report(&done, if refresh > 0 { refresh } else { 16_667 }) {
            let names: Vec<&str> = NAMES.iter().filter(|(what, _)| moved & *what as u8 != 0).map(|(_, name)| *name).collect();
            eprintln!("cadre: {line}, goluri {} [{}]", HOLES.replace(0), names.join(", "));
        }
        // Ultimul rămâne, ca intervalul până la următorul să nu se piardă. Ce nu s-a aflat nici acum nu se mai află.
        let keep = m.frames.len() - done.len().saturating_sub(1);
        let cut = m.frames.len() - keep.min(64);
        m.frames.drain(..cut);
        if done.len() > 1 || m.frames.len() > 1 {
            return glib::ControlFlow::Continue;
        }
        m.timer = false;
        glib::ControlFlow::Break
    }));
}

/// Procesorul folosit de acest fir, în microsecunde.
fn worked() -> i64 {
    let spent = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap_or_default();
    spent.split(' ').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or_default() / 1000
}

fn report(frames: &[Frame], refresh: i64) -> Option<String> {
    let mut gaps: Vec<i64> = frames
        .windows(2)
        .filter(|f| {
            let (gap, work, passed) = (f[1].shown - f[0].shown, f[1].work - f[0].work, f[1].at - f[0].at);
            // O pauză lungă e o fereastră în repaus, afară de cazul când firul principal lucra. Unele ecrane
            // greșesc câte un timp cu secunde întregi: ceasul nostru le dă de gol.
            gap > 0 && (gap < STILL || (work * 2 > passed && passed * 2 > gap))
        })
        .map(|f| f[1].shown - f[0].shown)
        .collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_unstable();
    let ms = |v: i64| v as f64 / 1000.0;
    let late = gaps.iter().map(|g| ((g + refresh / 2) / refresh - 1).max(0)).sum::<i64>();
    let busy = frames[1..].iter().map(|f| f.busy).max().unwrap_or_default();
    Some(format!(
        "{} arătate, {late} pierdute; între ele {:.1} ms de obicei, 95% sub {:.1}, cel mult {:.1}; firul principal cel mult {:.1} ms",
        gaps.len() + 1, ms(gaps[gaps.len() / 2]), ms(gaps[(gaps.len() * 95 / 100).min(gaps.len() - 1)]), ms(gaps[gaps.len() - 1]), ms(busy),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_window_is_not_a_slow_one() {
        let frame = |shown: i64, work: i64| Frame { number: 0, shown, busy: 3_000, work, at: shown };
        let mut frames: Vec<Frame> = (1..=60).map(|i| frame(i * 16_667, i * 3_000)).collect();
        let smooth = report(&frames, 16_667).unwrap();
        assert!(smooth.starts_with("60 arătate, 0 pierdute; între ele 16.7 ms de obicei, 95% sub 16.7, cel mult 16.7"), "{smooth}");
        // Două secunde fără nimic de desenat nu se socotesc.
        frames.push(frame(3_000_000, 181_000));
        assert_eq!(report(&frames, 16_667).unwrap(), smooth);
        // O treime de secundă de lucru între două cadre, da.
        frames.push(frame(3_333_340, 480_000));
        let stuck = report(&frames, 16_667).unwrap();
        assert!(stuck.contains("19 pierdute") && stuck.contains("cel mult 333.3;"), "{stuck}");
        assert_eq!(report(&frames[..1], 16_667), None);
        // Un timp greșit de ecran.
        frames.push(Frame { shown: 5_800_000, ..frame(3_350_000, 495_000) });
        assert_eq!(report(&frames, 16_667).unwrap(), stuck);
    }
}
