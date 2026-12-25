//! Ce se aduce din timp: conținutul mesajelor pe care utilizatorul le va deschide probabil.
//!
//! Aici e doar ordinea lor; cererile le face motorul, câte una, ca un clic să nu aștepte niciodată
//! după mai mult de o bucată.

use std::time::Duration;

/// De ce se aduce un mesaj. Ordinea e și cea în care se aduc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    /// Lângă cel citit acum, sau restul unuia deja deschis.
    Near,
    /// Abia sosit, sau printre primele din Inbox.
    First,
    /// Se vede în listă.
    Shown,
    /// Celelalte mesaje recente.
    Planned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wish {
    pub why: Why,
    pub folder: i64,
    pub message: i64,
}

/// Un mesaj mai lung decât o bucată, descărcat în parte.
#[derive(Debug)]
pub struct Half {
    pub wish: Wish,
    /// Deschis de utilizator: se aduce cât la un clic obișnuit, iar interfața așteaptă răspunsul.
    pub asked: bool,
    pub uid: u32,
    pub raw: Vec<u8>,
    pub size: usize,
}

/// Câte mesaje începute stau în memorie, fiecare cel mult 2 MB.
const HALVES: usize = 2;

#[derive(Debug, Default)]
pub struct Ahead {
    wishes: Vec<Wish>,
    halves: Vec<Half>,
    pub pace: Pace,
}

/// Ce e de făcut acum.
#[derive(Debug)]
pub enum Next {
    Rest(Half),
    /// Toate din același dosar.
    Batch(i64, Vec<Wish>),
}

impl Ahead {
    /// `replace`: cele cerute înainte din același motiv nu mai interesează pe nimeni.
    pub fn add(&mut self, new: impl IntoIterator<Item = Wish>, why: Why, replace: bool) {
        if replace {
            self.wishes.retain(|w| w.why != why);
        }
        for wish in new {
            // Cerut acum mai grăbit decât înainte: își ia locul în ordinea cea nouă.
            if self.wishes.iter().any(|w| w.message == wish.message && w.why <= wish.why) {
                continue;
            }
            self.wishes.retain(|w| w.message != wish.message);
            self.wishes.push(wish);
        }
    }

    /// Întoarce mesajul început căruia nu i-a mai rămas loc.
    pub fn put_back(&mut self, half: Half) -> Option<Half> {
        // În față: se termină cel început, altfel două din dosare diferite ar cere câte un SELECT la fiecare bucată.
        self.halves.insert(0, half);
        if self.halves.len() <= HALVES {
            return None;
        }
        let least = (0..self.halves.len()).max_by_key(|i| (self.halves[*i].wish.why, *i))?;
        Some(self.halves.remove(least))
    }

    /// Mesajul acesta se deschide acum: ce s-a descărcat din el e un câștig.
    pub fn take(&mut self, message: i64) -> Option<Half> {
        self.wishes.retain(|w| w.message != message);
        let at = self.halves.iter().position(|h| h.wish.message == message)?;
        Some(self.halves.remove(at))
    }

    pub fn halves(&mut self) -> Vec<Half> {
        std::mem::take(&mut self.halves)
    }

    /// Cel mai urgent motiv pentru care mai e ceva de adus.
    pub fn first(&self) -> Option<Why> {
        self.wishes.iter().chain(self.halves.iter().map(|h| &h.wish)).map(|w| w.why).min()
    }

    /// Are de adus ceva din unul dintre dosarele acestea, cel puțin atât de urgent?
    pub fn waits_in(&self, limit: Why, here: impl Fn(i64) -> bool) -> bool {
        self.wishes.iter().chain(self.halves.iter().map(|h| &h.wish)).any(|w| w.why <= limit && here(w.folder))
    }

    pub fn forget(&mut self, gone: impl Fn(&Wish) -> bool) {
        self.wishes.retain(|w| !gone(w));
        self.halves.retain(|h| h.asked || !gone(&h.wish));
    }

    /// `alone`: mesajele care au mai eșuat se cer pe rând, ca unul stricat să nu le ia cu el pe
    /// celelalte. `here`: doar din dosarele acestea.
    pub fn next(&mut self, limit: Why, alone: impl Fn(i64) -> bool, here: impl Fn(i64) -> bool) -> Option<Next> {
        let best = self.wishes.iter().filter(|w| w.why <= limit && here(w.folder)).min_by_key(|w| w.why).copied();
        let half = (0..self.halves.len())
            .filter(|i| self.halves[*i].wish.why <= limit && here(self.halves[*i].wish.folder))
            .min_by_key(|i| self.halves[*i].wish.why);
        if let Some(at) = half.filter(|at| best.is_none_or(|b| self.halves[*at].wish.why <= b.why)) {
            return Some(Next::Rest(self.halves.remove(at)));
        }
        let best = best?;
        let mut batch = vec![best];
        if !alone(best.message) {
            // Un lot plin costă la fel ca unul pe jumătate gol, deci intră și mai puțin urgente.
            let mut others: Vec<Wish> = self.wishes.iter().copied().filter(|w| w.folder == best.folder && w.why <= limit).collect();
            others.sort_by_key(|w| w.why);
            others.retain(|w| w.message != best.message && !alone(w.message));
            batch.extend(others.into_iter().take(self.pace.count() - 1));
        }
        self.wishes.retain(|w| !batch.contains(w));
        Some(Next::Batch(best.folder, batch))
    }
}

/// Cât se cere cel mult dintr-un mesaj deodată. Aproape toate încap.
const SLICE: usize = 96 * 1024;

/// Câți octeți poate aduce cel mult o cerere, după cât de repede au venit cele dinainte.
#[derive(Debug)]
pub struct Pace {
    now: usize,
    /// Până unde crește: după o cerere prea lentă, doar până sub ea.
    most: usize,
    /// Cel mai scurt răspuns de până acum, adică drumul până la server. Un server departe nu e unul
    /// lent, iar cererile mici doar l-ar face să pară.
    road: Duration,
    /// Câte cereri au mers bine de la ultima lentă.
    good: u8,
}

impl Default for Pace {
    fn default() -> Self {
        // Prima cerere spune cât de repede merge; până atunci, puțin.
        Self { now: SLICE, most: Self::MOST, road: Duration::MAX, good: 0 }
    }
}

impl Pace {
    const LEAST: usize = 32 * 1024;
    /// Un răspuns început nu se poate opri, deci un clic îl așteaptă și dacă legătura a slăbit între timp.
    const MOST: usize = 3 * SLICE;

    /// Cât se cere din fiecare mesaj.
    pub fn slice(&self) -> usize {
        self.now.min(SLICE)
    }

    pub fn count(&self) -> usize {
        (self.now / SLICE).max(1)
    }

    /// Pentru o singură cerere, dintr-un singur mesaj.
    pub fn bytes(&self) -> usize {
        self.now
    }

    pub fn learn(&mut self, took: Duration) {
        self.road = self.road.min(took);
        let carried = took - self.road;
        if carried > Duration::from_millis(300) {
            // Direct la cât încape în timpul acesta: din jumătate în jumătate, încă vreo trei clicuri ar aștepta.
            let fits = self.now as u128 * 300 / carried.as_millis();
            (self.most, self.good) = ((self.now / 2).max(Self::LEAST), 0);
            self.now = self.most.min(fits as usize).max(Self::LEAST);
        } else if carried < Duration::from_millis(150) {
            self.good = self.good.saturating_add(1);
            if self.good > 20 {
                (self.most, self.good) = (Self::MOST, 0); // poate a fost doar o clipă proastă
            }
            self.now = (self.now * 2).min(self.most);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wish(why: Why, folder: i64, message: i64) -> Wish {
        Wish { why, folder, message }
    }

    fn batch(next: Option<Next>) -> Vec<i64> {
        match next {
            Some(Next::Batch(_, wishes)) => wishes.iter().map(|w| w.message).collect(),
            Some(Next::Rest(half)) => vec![-half.wish.message],
            None => Vec::new(),
        }
    }

    #[test]
    fn urgent_first_and_one_folder_at_a_time() {
        let mut a = Ahead { pace: Pace { now: 3 * SLICE, ..Default::default() }, ..Default::default() };
        a.add((1..=5).map(|m| wish(Why::Planned, 1, m)), Why::Planned, true);
        a.add([wish(Why::Shown, 2, 20), wish(Why::Shown, 1, 4)], Why::Shown, true);
        a.add([wish(Why::Near, 1, 5)], Why::Near, true);
        let all = |_| true;
        assert_eq!(a.first(), Some(Why::Near));
        assert_eq!(batch(a.next(Why::First, |_| false, all)), [5]);
        assert_eq!(batch(a.next(Why::First, |_| false, all)), [0; 0]);
        assert_eq!(batch(a.next(Why::Planned, |_| false, all)), [20]);
        // Cele cerute din nou le înlocuiesc doar pe cele din același motiv.
        a.add([wish(Why::Shown, 1, 2)], Why::Shown, true);
        assert_eq!(batch(a.next(Why::Planned, |_| false, all)), [2, 1, 3]);
        assert_eq!(a.first(), None);
    }

    #[test]
    fn suspects_travel_alone() {
        let mut a = Ahead { pace: Pace { now: 3 * SLICE, ..Default::default() }, ..Default::default() };
        a.add((1..=3).map(|m| wish(Why::First, 1, m)), Why::First, false);
        assert_eq!(batch(a.next(Why::Planned, |m| m == 2, |_| true)), [1, 3]);
        assert_eq!(batch(a.next(Why::Planned, |m| m == 2, |_| true)), [2]);
    }

    #[test]
    fn few_long_messages_stay_in_memory() {
        let half = |why, message, asked| Half { wish: wish(why, 1, message), asked, uid: 1, raw: Vec::new(), size: 0 };
        let mut a = Ahead::default();
        assert!(a.put_back(half(Why::Planned, 1, false)).is_none());
        assert!(a.put_back(half(Why::Near, 2, true)).is_none());
        assert_eq!(a.put_back(half(Why::Near, 3, true)).unwrap().wish.message, 1);
        // Dintre două la fel de urgente pleacă cel mai vechi.
        assert_eq!(a.put_back(half(Why::Near, 4, true)).unwrap().wish.message, 2);
        a.add([wish(Why::Near, 1, 9)], Why::Near, true);
        // Cel mai nou întâi, până se termină.
        assert_eq!(batch(a.next(Why::Planned, |_| false, |_| true)), [-4]);
        a.forget(|_| true);
        assert_eq!(batch(a.next(Why::Planned, |_| false, |_| true)), [-3]);
    }

    #[test]
    fn slow_links_get_small_pieces() {
        let ms = Duration::from_millis;
        // 100 KB/s: fiecare octet se simte.
        let mut pace = Pace::default();
        pace.learn(ms(60)); // un răspuns mic arată cât durează drumul
        for _ in 0..12 {
            pace.learn(ms(60 + pace.bytes() as u64 / 100));
        }
        assert_eq!((pace.count(), pace.slice()), (1, Pace::LEAST.max(SLICE / 4)));
        // Un server departe, dar rapid.
        let mut pace = Pace::default();
        for _ in 0..4 {
            pace.learn(ms(700));
        }
        assert_eq!((pace.count(), pace.slice()), (3, SLICE));
        // Slăbită brusc de zece ori: următoarea cerere încape deja în timpul ei.
        pace.learn(ms(700 + 3000));
        assert_eq!(pace.bytes(), Pace::LEAST);
    }
}
