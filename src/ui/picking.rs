//! Bifarea mai multor mesaje: ce e bifat, comenzile din capul listei și rezumatul din dreapta.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use super::glass::{Dye, GlassButton, GlassHost, Optics};
use super::motion::{self, Icon, Rise};
use super::places::{self, Triage};
use super::window::{Run, Window};
use super::{later, row, widgets};
use crate::model::{Account, Folder, Mark, Message, Place, Role};
use crate::text;

/// Mesajele bifate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picks {
    ids: BTreeSet<i64>,
    /// De aici pornește un interval ales cu Shift.
    anchor: Option<i64>,
    /// Ce era bifat înainte de interval, ca el să se poată și micșora.
    base: BTreeSet<i64>,
}

impl Picks {
    pub fn new(ids: impl IntoIterator<Item = i64>) -> Self {
        let ids: BTreeSet<i64> = ids.into_iter().collect();
        Self { base: ids.clone(), anchor: ids.first().copied().filter(|_| ids.len() == 1), ids }
    }

    /// Un interval pornit de la mesajul deschis, când nu e încă nimic bifat.
    pub fn from(anchor: Option<i64>) -> Self {
        Self { anchor, ..Default::default() }
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn contains(&self, id: i64) -> bool {
        self.ids.contains(&id)
    }

    /// Întoarce dacă mesajul a rămas bifat.
    pub fn toggle(&mut self, id: i64) -> bool {
        let on = self.ids.insert(id) || !self.ids.remove(&id);
        self.anchor = Some(id);
        self.base = self.ids.clone();
        on
    }

    /// Bifează de la ultimul mesaj ales până la `to`, în ordinea din listă.
    pub fn extend(&mut self, order: &[i64], to: i64) {
        let place = |id: i64| order.iter().position(|o| *o == id);
        let Some(end) = place(to) else { return };
        let start = self.anchor.and_then(place).unwrap_or(end);
        self.anchor = Some(order[start]);
        self.ids = self.base.clone();
        self.ids.extend(&order[start.min(end)..=start.max(end)]);
    }

    /// Lista tocmai trece în altă ordine: un interval nou pornește de aici și nu mai scoate nimic.
    pub fn settle(&mut self, id: i64) {
        self.anchor = Some(id);
        self.base = self.ids.clone();
    }

    /// O acțiune nu atinge mesaje care nu se mai văd.
    pub fn retain(&mut self, listed: impl Fn(i64) -> bool) {
        self.ids.retain(|id| listed(*id));
        self.base.retain(|id| listed(*id));
    }

    pub fn add(&mut self, ids: impl IntoIterator<Item = i64>) {
        self.ids.extend(ids);
        self.base = self.ids.clone();
    }
}

/// „Descarcă și restul”: mesajele mai vechi se bifează pe măsură ce vin. Cele noi nu, fiindcă
/// nimeni nu le-a văzut când a cerut totul.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Filling {
    /// Cel mai vechi mesaj văzut în fiecare dosar, după numărul de pe server.
    oldest: HashMap<i64, u32>,
    listed: usize,
}

impl Filling {
    pub fn new(listed: &[Message]) -> Self {
        let mut this = Self::default();
        this.older(listed);
        this
    }

    /// Ce a venit mai vechi de la ultima întrebare.
    pub fn older(&mut self, listed: &[Message]) -> Vec<i64> {
        let known = self.oldest.clone();
        let mut found = Vec::new();
        for m in listed.iter().filter(|m| m.id > 0) {
            if known.get(&m.folder_id).is_some_and(|oldest| m.header.uid < *oldest) {
                found.push(m.id);
            }
            let oldest = self.oldest.entry(m.folder_id).or_insert(m.header.uid);
            *oldest = m.header.uid.min(*oldest);
        }
        found
    }

    /// Un răspuns care nu a adus nimic oprește cererile, altfel s-ar repeta la nesfârșit.
    pub fn grew(&mut self, listed: usize) -> bool {
        std::mem::replace(&mut self.listed, listed) < listed
    }
}

/// Comenzile pentru mesajele bifate, în ordinea din capul listei.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Read,
    Star,
    Archive,
    Move,
    Snooze,
    Trash,
    More,
}

impl Act {
    pub const ALL: [Self; 7] = [Self::Read, Self::Star, Self::Archive, Self::Move, Self::Snooze, Self::Trash, Self::More];

    /// Iconița și numele, după mesajele alese și dosarul lor.
    fn face(self, chosen: &[Message], role: Role) -> (&'static str, &'static str) {
        let triage = |t: Triage| (t.icon, t.title);
        match self {
            Self::Read if chosen.iter().all(|m| m.header.flags.seen) && !chosen.is_empty() => ("mail", tr!("Marchează necitite")),
            Self::Read => ("mail-open", tr!("Marchează citite")),
            Self::Star if chosen.iter().all(|m| m.header.flags.flagged) && !chosen.is_empty() => ("star-filled", tr!("Scoate steaua")),
            Self::Star => ("star", tr!("Adaugă stea")),
            Self::Archive => triage(places::archive(role)),
            Self::Move => ("folder-input", tr!("Mută în…")),
            Self::Snooze => ("clock", tr!("Amână")),
            Self::Trash => triage(places::trash(role)),
            Self::More => ("ellipsis-vertical", tr!("Mai multe")),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Read => " (U)",
            Self::Star => " (S)",
            Self::Archive => " (E)",
            Self::Move => " (M)",
            Self::Snooze => " (B)",
            Self::Trash => " (Delete)",
            Self::More => "",
        }
    }
}

pub fn selected(count: usize) -> String {
    match count {
        0 => tr!("Alege mesaje").to_owned(),
        n => trn!(n, "1 selectat", "{n} selectate", "{n} selectate"),
    }
}

/// „Ana Pop, Mihai Dobre și încă 4”, fără repetări, în ordinea din listă.
fn people(messages: &[Message]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for message in messages {
        let name = row::person(message);
        if !found.contains(&name) {
            found.push(name);
        }
    }
    found
}

fn in_words(names: &[String], shown: usize) -> String {
    match names.len().saturating_sub(shown) {
        0 => names.join(", "),
        // traducere: {who} sunt oameni, despărțiți prin virgule, iar {n} câți mai sunt
        more => trn!(more, "{who} și încă {n}", "{who} și încă {n}", "{who} și încă {n}", who = names[..shown].join(", ")),
    }
}

/// Cât loc cer sub titlu butoanele cu rândul de scurtături de sub ele.
const HINT_ROOM: i32 = 62;

/// Câte fețe se văd în rezumat.
const FACES: usize = 5;

/// Ce arată coloana din dreapta cât sunt bifate mai multe mesaje.
pub struct Summary {
    pub widget: gtk::Box,
    rise: Rise,
    faces: gtk::Box,
    title: gtk::Label,
    people: gtk::Label,
    accounts: gtk::Box,
    pub actions: [gtk::Button; 7],
    pub clear: gtk::Button,
}

impl Summary {
    pub fn new() -> Self {
        let faces = widgets::row(0);
        faces.add_css_class("faces");
        faces.set_halign(gtk::Align::Center);
        let title = widgets::label("", &["t-subject", "tnum"]);
        title.set_halign(gtk::Align::Center);
        let people = widgets::paragraph("", &["t-ui", "ink-3"]);
        people.set_xalign(0.5);
        people.set_justify(gtk::Justification::Center);
        people.set_lines(2);
        people.set_ellipsize(gtk::pango::EllipsizeMode::End);
        people.set_max_width_chars(48);
        let accounts = widgets::row(16);
        accounts.set_halign(gtk::Align::Center);

        let actions = Act::ALL.map(|act| {
            let (icon, title) = act.face(&[], Role::Inbox);
            let words = widgets::paragraph(title, &["t-snippet"]);
            words.set_xalign(0.5);
            words.set_justify(gtk::Justification::Center);
            let icon = Icon::new(icon, 20);
            let content = widgets::column(6);
            content.set_valign(gtk::Align::Center);
            content.append(&icon);
            content.append(&words);
            let button = GlassButton::new(Optics::TILE, Dye::Clear, &content).upcast::<gtk::Button>();
            button.set_css_classes(&["rm", "big-act"]);
            motion::lively(&button, &icon);
            button
        });
        let grid = adw::WrapBox::builder()
            .child_spacing(8)
            .line_spacing(8)
            .align(0.5)
            .justify(adw::JustifyMode::None)
            .margin_top(12)
            .build();
        for button in &actions {
            grid.append(button);
        }
        let clear = widgets::link(tr!("Renunță la selecție"), "t-ui");
        clear.set_halign(gtk::Align::Center);
        clear.set_margin_top(8);

        let content = widgets::column(8);
        content.append(&faces);
        content.append(&title);
        content.append(&people);
        content.append(&accounts);
        content.append(&grid);
        content.append(&clear);
        let page = adw::Clamp::builder().maximum_size(504).child(&content).valign(gtk::Align::Center).vexpand(true).build();
        // În cea mai îngustă coloană încap trei butoane pe rând.
        page.set_margin_start(16);
        page.set_margin_end(16);
        page.set_margin_top(60);
        page.set_margin_bottom(32);
        let page = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&page).build();
        let rise = Rise::page(&page);

        // Aceleași butoane ale ferestrei, în același loc ca la un mesaj deschis.
        let handle = gtk::WindowHandle::builder().valign(gtk::Align::Start).height_request(52).build();
        let below = gtk::Overlay::builder().child(&rise).build();
        below.add_overlay(&handle);
        let controls = widgets::window_controls();
        controls.set_halign(gtk::Align::End);
        controls.set_valign(gtk::Align::Start);
        controls.set_margin_top(8);
        controls.set_margin_end(8);
        let host = GlassHost::new(&below);
        host.add_glass(&controls);
        host.set_vexpand(true);
        let widget = widgets::column(0);
        widget.add_css_class("reader-pane");
        widget.append(&host);
        Self { widget, rise, faces, title, people, accounts, actions, clear }
    }

    fn show(&self, chosen: &[Message], accounts: &[Account], role: Role) {
        let unread = chosen.iter().filter(|m| !m.header.flags.seen).count();
        let count = text::messages(chosen.len());
        self.title.set_text(&match unread {
            0 => count,
            n => trf!("{first}, {second}", first = count, second = text::unread(n)),
        });
        let names = people(chosen);
        self.people.set_text(&in_words(&names, 4));
        widgets::remove_children(&self.faces);
        for name in names.iter().take(FACES) {
            let bare = text::bare(name);
            let color = row::avatar_color(bare);
            let face = gtk::Label::builder().label(text::initials(bare)).css_classes(["avatar".to_owned(), format!("avatar-{color}")]).build();
            self.faces.append(&face);
        }
        widgets::remove_children(&self.accounts);
        for account in accounts.iter().filter(|_| accounts.len() > 1) {
            let own = chosen.iter().filter(|m| m.account_id == account.id).count();
            if own > 0 {
                let line = widgets::row(6);
                line.append(&widgets::dot(account.color));
                line.append(&widgets::label(&format!("{} {}", account.settings.name, text::number(own)), &["t-meta", "ink-2", "tnum"]));
                self.accounts.append(&line);
            }
        }
        self.accounts.set_visible(self.accounts.first_child().is_some());
        for (button, act) in self.actions.iter().zip(Act::ALL) {
            let (icon, title) = act.face(chosen, role);
            let Some(content) = button.child() else { continue };
            if let Some(image) = content.first_child().and_downcast::<Icon>() {
                image.set_name(icon);
            }
            if let Some(words) = content.last_child().and_downcast::<gtk::Label>() {
                words.set_text(title);
            }
        }
    }
}

/// Starea bifei „toate” din capul listei.
pub fn show_all_tick(button: &gtk::Button, tick: &gtk::Box, count: usize, listed: usize) {
    let (class, icon, state) = match count {
        0 => ("", "check", gtk::AccessibleTristate::False),
        n if n < listed => ("some", "minus", gtk::AccessibleTristate::Mixed),
        _ => ("on", "check", gtk::AccessibleTristate::True),
    };
    button.update_state(&[gtk::accessible::State::Checked(state)]);
    tick.set_css_classes(&["tick", class]);
    if let Some(image) = tick.first_child().and_downcast::<gtk::Image>() {
        image.set_icon_name(Some(&format!("rm-{icon}-symbolic")));
    }
}

/// Câte mesaje sunt pe server în dosarele privite, dacă nu s-au descărcat toate.
pub fn missing(folders: &[Folder], listed: usize) -> Option<usize> {
    let total: usize = folders.iter().map(|f| f.total as usize).sum();
    let known = !folders.is_empty() && folders.iter().all(|f| f.synced);
    (known && total > listed && folders.iter().any(|f| f.more)).then_some(total)
}

impl Window {
    pub(super) fn connect_picking(self: &Rc<Self>) {
        let clear = glib::clone!(#[weak(rename_to = this)] self, move |_: &gtk::Button| this.stop_picking());
        self.list.pick_close.connect_clicked(clear.clone());
        self.summary.clear.connect_clicked(clear);
        self.list.pick_button.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| this.start_picking()));
        self.list.pick_every.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |_| {
            if this.all_picked() { this.stop_picking() } else { this.pick_all() }
        }));
        for buttons in [&self.list.pick_actions, &self.summary.actions] {
            for (button, act) in buttons.iter().zip(Act::ALL) {
                button.connect_clicked(glib::clone!(#[weak(rename_to = this)] self, move |button| this.act(act, button.upcast_ref())));
            }
        }
    }

    /// O comandă pentru mesajele bifate; meniurile se deschid lângă `button`.
    fn act(self: &Rc<Self>, act: Act, button: &gtk::Widget) {
        let chosen = self.chosen();
        match act {
            Act::Read => self.toggle_read(),
            Act::Star => self.toggle_star(),
            Act::Archive => self.triage(&chosen, places::archive),
            Act::Trash => self.triage(&chosen, places::trash),
            Act::Move => self.show_places_at(&chosen, button, None),
            Act::Snooze => self.show_later(chosen.iter().map(|m| m.id).collect(), button, None),
            Act::More => self.show_more_picked(&chosen, button),
        }
    }

    pub(super) fn picking(&self) -> bool {
        self.picked.borrow().is_some()
    }

    fn all_picked(&self) -> bool {
        let count = self.picked.borrow().as_ref().map_or(0, Picks::len);
        count > 0 && count == self.list.model.n_items() as usize
    }

    pub(super) fn start_picking(self: &Rc<Self>) {
        self.close_search();
        // Pe o coloană, mesajul deschis nu se vede: ar pleca și el, fără să fie ales.
        let shown = self.opened.get().filter(|id| !self.inner.is_collapsed() && self.position(*id).is_some());
        self.pick(Some(Picks::new(shown)));
        self.release_head_focus();
    }

    pub(super) fn stop_picking(self: &Rc<Self>) {
        self.filling.take();
        if self.picking() {
            self.pick(None);
            self.show_extra();
            // Săgețile au mutat între timp rândul ales, dar mesajul deschis a rămas.
            let position = self.opened.get().and_then(|id| self.position(id));
            self.list.selection.set_selected(position.unwrap_or(gtk::INVALID_LIST_POSITION));
            self.release_head_focus();
        }
    }

    pub(super) fn pick_all(self: &Rc<Self>) {
        let all: Vec<i64> = self.everyone().into_iter().filter(|id| *id > 0).collect();
        if !all.is_empty() {
            self.pick(Some(Picks::new(all)));
            self.show_extra();
        }
    }

    pub(super) fn toggle_pick(self: &Rc<Self>, id: i64) {
        if id < 0 {
            return;
        }
        let mut picks = self.picked.borrow().clone().unwrap_or_default();
        picks.toggle(id);
        // Fără nicio bifă, lista se poartă din nou ca de obicei.
        if picks.is_empty() {
            return self.stop_picking();
        }
        self.pick(Some(picks));
        self.show_extra();
    }

    /// Bifează de la ultimul mesaj ales până la acesta.
    pub(super) fn pick_range(self: &Rc<Self>, id: i64) {
        if id > 0 {
            self.pick_to(self.opened.get(), id);
        }
    }

    /// La fel; `start`: de unde se pornește când nu e încă nimic bifat.
    pub(super) fn pick_to(self: &Rc<Self>, start: Option<i64>, id: i64) {
        let mut picks = self.picked.borrow().clone().unwrap_or_else(|| Picks::from(start));
        picks.extend(&self.order(), id);
        if self.smart() {
            picks.settle(id);
        }
        self.pick(Some(picks));
        self.show_extra();
    }

    pub(super) fn pick(self: &Rc<Self>, picks: Option<Picks>) {
        self.choice.close();
        let smart = self.smart();
        let last = |picks: &Option<Picks>| picks.as_ref().and_then(|picks| picks.anchor);
        let anchor = last(&picks);
        let anchor = anchor.or(last(&self.picked.replace(picks)));
        if self.smart() != smart {
            // Bifele se pun în lista simplă; rândul privit rămâne sub mouse.
            return self.relay(anchor.or(self.opened.get()));
        }
        // Cât se bifează, niciun rând nu e ales: rândul mesajului deschis ar părea și el bifat.
        if self.picking() {
            self.list.selection.set_selected(gtk::INVALID_LIST_POSITION);
        }
        self.show_picking();
        self.show_ticks();
    }

    /// Rândurile de pe ecran se schimbă pe loc, celelalte pe rând: GTK ține până la 200, iar
    /// toate deodată ar opri fereastra o zecime de secundă.
    fn show_ticks(self: &Rc<Self>) {
        let turn = self.ticks.get() + 1;
        self.ticks.set(turn);
        let (near, far): (Vec<_>, Vec<_>) = self.live_rows().into_iter().partition(|row| row.is_mapped());
        near.iter().for_each(|row| self.show_tick(row));
        if far.is_empty() {
            return;
        }
        let far = RefCell::new(far);
        self.list.scroller.add_tick_callback(glib::clone!(#[weak(rename_to = this)] self, #[upgrade_or] glib::ControlFlow::Break, move |_, _| {
            let mut far = far.borrow_mut();
            if this.ticks.get() != turn || far.is_empty() {
                return glib::ControlFlow::Break;
            }
            let rest = far.len().saturating_sub(8);
            far.split_off(rest).iter().for_each(|row| this.show_tick(row));
            glib::ControlFlow::Continue
        }));
    }

    fn show_tick(&self, row: &row::MessageRow) {
        row.pick(self.picked.borrow().as_ref().map(|p| p.contains(row.id())));
    }

    pub(super) fn show_picking(&self) {
        let Some(count) = self.picked.borrow().as_ref().map(Picks::len) else {
            if self.list.head.visible_child_name().as_deref() == Some("pick") {
                self.list.head.set_visible_child_name("plain");
            }
            self.list.second.set_visible_child_name("filters");
            self.list.pick_hint.set_visible(false);
            self.pages.set_visible_child_name("reader");
            return;
        };
        // Doar unde filtrele țineau două rânduri: altfel ar împinge lista în jos.
        self.list.pick_hint.set_visible(self.list.second.height() >= HINT_ROOM);
        let already = self.list.head.visible_child_name().as_deref() == Some("pick");
        self.list.head.set_visible_child_name("pick");
        self.list.second.set_visible_child_name("actions");
        let title = selected(count);
        if !already || self.list.pick_title.text() != title {
            widgets::say(&self.window, &title);
        }
        self.list.pick_title.set_text(&title);
        show_all_tick(&self.list.pick_every, &self.list.pick_tick, count, self.list.model.n_items() as usize);
        let chosen = self.chosen();
        // Fără nimic bifat, butoanele arată deja ce fac în acest dosar.
        let role = if chosen.is_empty() { self.view_role().unwrap_or(Role::Inbox) } else { places::common_role(&chosen) };
        // Din Spam și Coș nu se amână nimic.
        let can_wait = chosen.iter().any(later::can_wait);
        for (button, act) in self.list.pick_actions.iter().zip(Act::ALL) {
            let (icon, title) = act.face(&chosen, role);
            widgets::set_icon_button(button, icon, &format!("{title}{}", act.key()));
            button.set_sensitive(count > 0 && (act != Act::Snooze || can_wait));
        }
        // Un singur mesaj bifat lasă la vedere ce se citea.
        if count > 1 {
            self.summary.actions[4].set_sensitive(can_wait);
            self.summary.show(&chosen, &self.accounts.borrow(), role);
        }
        let page = if count > 1 { "picked" } else { "reader" };
        if count > 1 && self.pages.visible_child_name().as_deref() != Some(page) {
            self.summary.rise.play(140);
        }
        // Focusul din mesaj ar trece pe primul buton mare, iar Spațiu ar marca tot ce e bifat.
        if count > 1
            && let Some(focus) = gtk::prelude::GtkWindowExt::focus(&self.window)
            && focus.is_ancestor(&self.reader.widget)
        {
            gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        }
        self.pages.set_visible_child_name(page);
    }

    /// Tot ce s-a descărcat e bifat, dar pe server sunt mai multe: câte sunt aici și câte acolo.
    pub(super) fn partly_picked(&self) -> Option<(usize, usize)> {
        let listed = self.list.model.n_items() as usize;
        if !self.all_picked() || self.filters.is_active() || !self.query().is_empty() {
            return None;
        }
        missing(&self.viewed(), listed).map(|total| (listed, total))
    }

    pub(super) fn pick_rest(self: &Rc<Self>) {
        self.filling.replace(Some(Filling::new(&self.listed())));
        self.load_older();
    }

    /// Oprește „Descarcă și restul”; ce s-a bifat rămâne bifat.
    pub(super) fn stop_filling(self: &Rc<Self>) {
        self.filling.take();
        self.show_extra();
    }

    /// După fiecare listă refăcută: bifează ce a venit mai vechi și cere mai departe.
    pub(super) fn keep_filling(self: &Rc<Self>, listed: &[Message]) {
        let (older, grew) = {
            let mut filling = self.filling.borrow_mut();
            let Some(filling) = &mut *filling else { return };
            // Răspunsul încă nu a venit.
            if self.viewed().iter().any(|f| self.pending.borrow().get(&f.id).is_some_and(|asked| asked.contains(&true))) {
                return;
            }
            (filling.older(listed), filling.grew(listed.len()))
        };
        if let Some(picks) = &mut *self.picked.borrow_mut() {
            picks.add(older);
        }
        let more = grew && self.viewed().iter().any(|f| f.more && f.synced);
        if more { self.load_older() } else { drop(self.filling.take()) }
    }

    fn show_more_picked(self: &Rc<Self>, chosen: &[Message], button: &gtk::Widget) {
        let ids: Vec<i64> = chosen.iter().map(|m| m.id).collect();
        let waiting: Vec<i64> = chosen.iter().filter(|m| later::is_waiting(m)).map(|m| m.id).collect();
        let mut items: Vec<super::menus::Entry> = Vec::new();
        let mut add = |icon, title: String, key, run: super::window::BoxedRun| items.push((icon, title, std::borrow::Cow::Borrowed(key), run));
        let seen = chosen.iter().filter(|m| m.header.flags.seen).count();
        if seen > 0 && seen < chosen.len() {
            let chosen = chosen.to_vec();
            add("mail", tr!("Marchează necitite").into(), "", Box::new(move |w| w.mark_chosen(&chosen, Mark::Seen, false)));
        }
        let starred = chosen.iter().filter(|m| m.header.flags.flagged).count();
        if starred > 0 && starred < chosen.len() {
            let chosen = chosen.to_vec();
            add("star-filled", tr!("Scoate steaua").into(), "", Box::new(move |w| w.mark_chosen(&chosen, Mark::Flagged, false)));
        }
        if chosen.iter().all(|m| !matches!(m.role, Role::Junk | Role::Sent | Role::Drafts)) {
            add("shield-alert", tr!("Marchează ca spam").into(), "!", Box::new(move |w| {
                w.stop_picking();
                w.move_messages(ids.clone(), Place::Junk);
            }));
        }
        if !waiting.is_empty() {
            add("inbox", tr!("Readu acum în listă").into(), "", Box::new(move |w| w.bring_back(&waiting)));
        }
        let all: Run = |w| w.pick_all();
        if !self.all_picked() {
            let count = self.list.model.n_items() as usize;
            add("list-checks", trn!(count, "Selectează toate ({n})", "Selectează toate ({n})", "Selectează toate ({n})"), "Ctrl+A", Box::new(all));
        }
        add("x", tr!("Renunță la selecție").into(), "Esc", Box::new(|w| w.stop_picking()));
        self.popup_menu(button, None, vec![items]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{LANGUAGES, testing::with};

    fn ids(picks: &Picks) -> Vec<i64> {
        picks.ids.iter().copied().collect()
    }

    const ORDER: [i64; 6] = [60, 50, 40, 30, 20, 10];

    #[test]
    fn a_range_follows_the_list_and_can_shrink() {
        let mut p = Picks::default();
        assert!(p.toggle(50));
        p.extend(&ORDER, 20);
        assert_eq!(ids(&p), [20, 30, 40, 50]);
        p.extend(&ORDER, 40);
        assert_eq!(ids(&p), [40, 50]);
        p.extend(&ORDER, 60); // în partea cealaltă
        assert_eq!(ids(&p), [50, 60]);
        // Un alt mesaj ales separat rămâne, iar intervalul pornește de la el.
        p.toggle(10);
        p.extend(&ORDER, 20);
        assert_eq!(ids(&p), [10, 20, 50, 60]);
        assert!(!p.toggle(10));
        assert_eq!(ids(&p), [20, 50, 60]);
    }

    #[test]
    fn a_range_starts_from_the_open_message() {
        let mut p = Picks::from(Some(40));
        assert!(p.is_empty());
        p.extend(&ORDER, 20);
        assert_eq!(ids(&p), [20, 30, 40]);
        // Fără mesaj deschis, sau cu unul care nu mai e în listă, rămâne doar cel ales.
        for anchor in [None, Some(99)] {
            let mut p = Picks::from(anchor);
            p.extend(&ORDER, 30);
            assert_eq!(ids(&p), [30]);
            p.extend(&ORDER, 40);
            assert_eq!(ids(&p), [30, 40]);
        }
        p.extend(&ORDER, 99);
        assert_eq!(p.len(), 3);
    }

    #[test]
    fn what_left_the_list_is_no_longer_picked() {
        let mut p = Picks::new(ORDER);
        p.retain(|id| id != 40);
        p.extend(&[60, 50, 30, 20, 10], 30);
        assert!(!p.contains(40));
        assert_eq!(p.len(), 5);
    }

    fn message(id: i64, folder_id: i64, uid: u32) -> Message {
        let mut m = Message { id, account_id: 1, folder_id, role: Role::Inbox, header: Default::default(), preview: String::new(), snoozed: None, kind: Default::default() };
        m.header.uid = uid;
        m
    }

    #[test]
    fn only_older_messages_join_the_selection() {
        let first = [message(1, 1, 500), message(2, 1, 400), message(3, 2, 90)];
        let mut f = Filling::new(&first);
        assert!(f.grew(3));
        // Unul nou, unul mai vechi în fiecare dosar și unul dintr-un dosar necunoscut.
        let next = [message(9, 1, 501), message(1, 1, 500), message(2, 1, 400), message(4, 1, 399), message(3, 2, 90), message(5, 2, 7), message(6, 3, 1)];
        assert_eq!(f.older(&next), [4, 5]);
        assert!(f.older(&next).is_empty());
        assert!(f.grew(7) && !f.grew(7));
    }

    #[test]
    fn the_rest_is_offered_only_when_the_server_has_more() {
        let folder = |total, synced, more| Folder {
            id: 1, account_id: 1, name: String::new(), title: String::new(), role: Role::Inbox, unread: 0, total, synced, more,
        };
        assert_eq!(missing(&[folder(1610, true, true)], 500), Some(1610));
        assert_eq!(missing(&[folder(1610, true, true), folder(10, true, false)], 510), Some(1620));
        assert_eq!(missing(&[folder(500, true, false)], 500), None);
        assert_eq!(missing(&[folder(1610, false, true)], 500), None);
        assert_eq!(missing(&[], 5), None);
    }

    #[test]
    fn summary_words() {
        let names: Vec<String> = ["Ana", "Mihai", "Ioana", "Radu", "Elena", "Dan"].map(String::from).to_vec();
        assert_eq!(in_words(&names[..2], 4), "Ana, Mihai");
        assert_eq!(in_words(&names, 4), "Ana, Mihai, Ioana, Radu și încă 2");
        assert_eq!((selected(1), selected(1234)), ("1 selectat".into(), "1.234 selectate".into()));
        assert_eq!(selected(0), "Alege mesaje");
        for language in &LANGUAGES {
            with(language.code, || {
                assert!(in_words(&names, 4).contains("Ana, Mihai, Ioana, Radu") && in_words(&names, 4).contains('2'), "{}", language.code);
                assert!(selected(1234).contains(&text::number(1234)), "{}", language.code);
                assert_eq!(text::bare(&text::addressed("Ana Pop")), "Ana Pop", "{}", language.code);
            });
        }
    }

    #[test]
    fn actions_follow_what_is_picked() {
        let mut m = message(1, 1, 1);
        assert_eq!(Act::Read.face(std::slice::from_ref(&m), Role::Inbox).0, "mail-open");
        assert_eq!(Act::Star.face(std::slice::from_ref(&m), Role::Inbox).1, "Adaugă stea");
        m.header.flags.seen = true;
        m.header.flags.flagged = true;
        assert_eq!(Act::Read.face(&[m.clone()], Role::Inbox).1, "Marchează necitite");
        assert_eq!(Act::Read.face(&[m.clone(), message(2, 1, 2)], Role::Inbox).1, "Marchează citite");
        assert_eq!(Act::Star.face(&[m], Role::Inbox).1, "Scoate steaua");
        assert_eq!(Act::Archive.face(&[], Role::Junk).1, "Nu e spam");
        assert_eq!(Act::Trash.face(&[], Role::Trash).1, "Șterge definitiv");
    }
}
