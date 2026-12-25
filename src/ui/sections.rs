//! Grupurile listei de mesaje: zile, citite și necitite, litere. Urmează mereu ordinea din SQL.

use std::ops::Range;

use super::date;
use super::smart::{Group, More};
use crate::model::{Kind, Message, Sort};
use crate::{i18n, text};

/// Un rând din listă, cu numărul grupului în care stă.
#[derive(Debug, PartialEq)]
pub struct Item {
    pub row: Row,
    pub section: u32,
    /// Ultimul din cardul lui: sub el nu mai e linie.
    pub tail: bool,
}

impl Item {
    pub fn new(row: Row, section: u32) -> Self {
        Self { row, section, tail: false }
    }
}

/// Doar lista inteligentă are și rânduri care nu sunt mesaje.
#[derive(Debug, PartialEq)]
pub enum Row {
    Mail(Message),
    Group(Group),
    More(More),
}

/// După ce se recunoaște un rând și când i s-a schimbat conținutul.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    Mail(i64),
    Group(Kind),
    More(Kind),
}

impl Item {
    pub fn slot(&self) -> Slot {
        match &self.row {
            Row::Mail(message) => Slot::Mail(message.id),
            Row::Group(group) => Slot::Group(group.kind),
            Row::More(more) => Slot::More(more.kind),
        }
    }

    pub fn message(&self) -> Option<&Message> {
        match &self.row {
            Row::Mail(message) => Some(message),
            _ => None,
        }
    }
}

/// Împarte mesajele pe grupuri. Numerele cresc în ordinea în care se văd grupurile.
pub struct Sections {
    sort: Sort,
    days: [i64; 3],
    /// Lista „Amânate”: contează când se întorc mesajele, oricare ar fi ordinea aleasă în rest.
    snoozed: bool,
}

const LAST_DAY: u32 = date::SECTIONS.len() as u32 - 1;
/// Grupurile din „Amânate” au numere peste orice literă.
const RETURNS: u32 = 1 << 21;
/// Grupurile listei inteligente. Al doilea ține rândurile „Notificări” și „Newslettere”, care își spun singure numele.
pub const NEW: u32 = 1 << 22;
pub const GATHERED: u32 = NEW + 1;
pub const SEEN: u32 = NEW + 2;
/// Primul card; fiecare are secțiunea lui.
pub const CARDS: u32 = NEW + 3;

impl Sections {
    pub fn new(sort: Sort) -> Self {
        Self { sort, days: date::now().map(|now| date::days(&now)).unwrap_or_default(), snoozed: false }
    }

    pub fn snoozed(self, snoozed: bool) -> Self {
        Self { snoozed, ..self }
    }

    /// `kept`: citit acum, dar lăsat pe loc până se schimbă lista.
    pub fn item(&self, message: Message, kept: bool) -> Item {
        let day = || date::section(message.when(), &self.days) as u32;
        if self.snoozed {
            let section = date::now().map_or(0, |now| date::returns(message.when(), &now)) as u32;
            return Item::new(Row::Mail(message), RETURNS + section);
        }
        let section = match self.sort {
            Sort::Newest => day(),
            Sort::Oldest => LAST_DAY - day(),
            Sort::Unread => u32::from(message.header.flags.seen && !kept),
            // Cheile fără literă la început stau primele, deci au numărul cel mai mic.
            Sort::Sender | Sort::Subject => {
                message.sort_key(self.sort).chars().next().filter(|c| c.is_alphabetic()).map_or(0, u32::from)
            }
        };
        Item::new(Row::Mail(message), section)
    }
}

/// Gol: grupul nu are titlu.
pub fn title(sort: Sort, section: u32) -> String {
    match section {
        NEW => return tr!("mesaje" => "Noi").to_owned(),
        GATHERED | CARDS.. => return String::new(),
        SEEN => return tr!("Văzute").to_owned(),
        _ => {}
    }
    if let Some(at) = section.checked_sub(RETURNS) {
        return i18n::of(date::RETURNS[(at as usize).min(date::RETURNS.len() - 1)]).to_owned();
    }
    match sort {
        Sort::Newest => i18n::of(date::SECTIONS[section.min(LAST_DAY) as usize]).to_owned(),
        Sort::Oldest => i18n::of(date::SECTIONS[LAST_DAY.saturating_sub(section) as usize]).to_owned(),
        Sort::Unread if section == 0 => tr!("Necitite").to_owned(),
        Sort::Unread => tr!("Citite").to_owned(),
        Sort::Sender | Sort::Subject => {
            text::group(&char::from_u32(section).filter(|c| *c != '\0').map(String::from).unwrap_or_default())
        }
    }
}

/// Cele citite între timp stau tot sus, altfel lista ar sări la fiecare mesaj deschis.
/// Mesajele vin deja ordonate, cu cele necitite întâi.
pub fn keep_unread_first(messages: &mut [Message], keep: &[i64]) {
    messages.sort_by_key(|m| {
        let read = m.header.flags.seen && !keep.contains(&m.id);
        (read, std::cmp::Reverse((m.when(), m.id)))
    });
}

/// Ce se scoate din rândurile vechi și ce se pune în loc din cele noi, ca restul să rămână neatinse. Când diferă prea
/// multe, se înlocuiesc toate deodată.
pub fn edits(old: usize, new: usize, same: impl Fn(usize, usize) -> bool) -> Vec<(Range<usize>, Range<usize>)> {
    const FAR: usize = 64;
    const MANY: usize = 16;
    let mut edits: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let (mut a, mut b) = (0, 0);
    while a < old || b < new {
        if a < old && b < new && same(a, b) {
            (a, b) = (a + 1, b + 1);
            continue;
        }
        let next = (1..=FAR).find_map(|by| match () {
            () if b < new && a + by < old && same(a + by, b) => Some((by, 0)),
            () if a < old && b + by < new && same(a, b + by) => Some((0, by)),
            () => None,
        });
        let (out, put) = next.unwrap_or((usize::from(a < old), usize::from(b < new)));
        match edits.last_mut().filter(|(old, new)| old.end == a && new.end == b) {
            Some((old, new)) => (old.end, new.end) = (a + out, b + put),
            None => edits.push((a..a + out, b..b + put)),
        }
        (a, b) = (a + out, b + put);
        if edits.len() > MANY {
            return vec![(0..old, 0..new)];
        }
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Filter, Role, Scope};
    use crate::store::Store;

    const ALL: [Sort; 5] = [Sort::Newest, Sort::Oldest, Sort::Unread, Sort::Sender, Sort::Subject];

    #[test]
    fn sections_follow_the_order_of_every_list() {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let scopes = Role::ALL.map(Scope::Role).into_iter().chain([Scope::Everywhere]);
        for scope in scopes {
            for sort in ALL {
                let messages = store.messages(&Filter { scope, sort, ..Default::default() }).unwrap();
                let sections = Sections::new(sort);
                let items: Vec<Item> = messages.into_iter().map(|m| sections.item(m, false)).collect();
                assert!(items.is_sorted_by_key(|i| i.section), "{scope:?} {sort:?}");
                // Niciun titlu nu apare de două ori.
                let mut titles: Vec<String> = items.chunk_by(|a, b| a.section == b.section).map(|c| title(sort, c[0].section)).collect();
                let count = titles.len();
                titles.sort();
                titles.dedup();
                assert_eq!(titles.len(), count, "{scope:?} {sort:?}");
            }
        }
    }

    #[test]
    fn snoozed_mail_is_grouped_by_its_return() {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let ids: Vec<i64> = store.messages(&Filter::default()).unwrap().iter().take(4).map(|m| m.id).collect();
        let now = date::now().unwrap();
        for (id, days) in ids.iter().zip([40, 1, 4, 0]) {
            let until = date::midnight(&now, -days).unwrap() + 86_000;
            assert_eq!(store.snooze(&[*id], until).unwrap().len(), 1);
        }
        let found = store.messages(&Filter { scope: Scope::Snoozed, ..Default::default() }).unwrap();
        let sections = Sections::new(Sort::Newest).snoozed(true);
        let titles: Vec<String> = found.into_iter().map(|m| title(Sort::Newest, sections.item(m, false).section)).collect();
        assert_eq!(titles, date::RETURNS);
    }

    #[test]
    fn only_what_moved_is_replaced() {
        let of = |old: &[i32], new: &[i32]| {
            let found = edits(old.len(), new.len(), |a, b| old[a] == new[b]);
            let mut list = old.to_vec();
            for (out, put) in found.iter().rev() {
                list.splice(out.clone(), new[put.clone()].iter().copied());
            }
            assert_eq!(list, new);
            found
        };
        assert_eq!(of(&[1, 2, 3, 4, 5], &[2, 3, 4, 1, 5]), [(0..1, 0..0), (4..4, 3..4)]);
        assert_eq!(of(&[1, 2, 3, 4], &[4, 1, 2, 3]), [(0..0, 0..1), (3..4, 4..4)]);
        assert_eq!(of(&[1, 2, 3], &[1, 9, 3]), [(1..2, 1..2)]);
        assert_eq!(of(&[1, 2], &[]), [(0..2, 0..0)]);
        assert!(of(&[1, 2], &[1, 2]).is_empty());
        let (old, new): (Vec<i32>, Vec<i32>) = ((0..100).collect(), (0..100).map(|i| if i % 2 == 0 { i } else { 1000 + i }).collect());
        assert_eq!(of(&old, &new), [(0..100, 0..100)]);
        of(&(0..200).collect::<Vec<_>>(), &(0..200).rev().collect::<Vec<_>>());
    }

    #[test]
    fn titles_say_what_is_inside() {
        let store_message = |subject: &str, seen| {
            let mut m = Message { id: 1, account_id: 1, folder_id: 1, role: Role::Inbox, header: Default::default(), preview: String::new(), snoozed: None, kind: Default::default() };
            m.header.subject = subject.into();
            m.header.flags.seen = seen;
            m
        };
        let of = |sort, m: Message, kept| title(sort, Sections::new(sort).item(m, kept).section);
        assert_eq!(of(Sort::Subject, store_message("Re: țiglele", true), false), "T");
        assert_eq!(of(Sort::Subject, store_message("Fwd: 24 de ore", true), false), "#");
        assert_eq!(of(Sort::Subject, store_message("", true), false), "#");
        assert_eq!(of(Sort::Unread, store_message("", false), false), "Necitite");
        assert_eq!(of(Sort::Unread, store_message("", true), false), "Citite");
        assert_eq!(of(Sort::Unread, store_message("", true), true), "Necitite");
        assert_eq!(of(Sort::Newest, store_message("", true), false), "Mai vechi");
        assert_eq!(of(Sort::Oldest, store_message("", true), false), "Mai vechi");
        assert_eq!((title(Sort::Newest, NEW), title(Sort::Newest, RETURNS + 1)), ("Noi".into(), "Mâine".into()));
        assert_eq!(crate::i18n::testing::with("en", || [title(Sort::Newest, 0), title(Sort::Oldest, 0), title(Sort::Newest, RETURNS + 1)]), ["Today", "Older", "Tomorrow"]);
    }

    #[test]
    fn a_message_just_read_stays_among_the_unread() {
        let mut store = Store::in_memory();
        crate::demo::fill(&mut store).unwrap();
        let filter = Filter { sort: Sort::Unread, ..Default::default() };
        let before = store.messages(&filter).unwrap();
        let ids = |l: &[Message]| l.iter().map(|m| m.id).collect::<Vec<_>>();
        store.want(&[before[1].id], crate::model::Mark::Seen, true).unwrap();
        let mut after = store.messages(&filter).unwrap();
        assert_ne!(ids(&after), ids(&before));
        keep_unread_first(&mut after, &[before[1].id]);
        assert_eq!(ids(&after), ids(&before));
    }
}
