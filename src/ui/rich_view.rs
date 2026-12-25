//! Textul unui mesaj, simplu sau HTML, într-o singură zonă GTK: selecția și copierea trec
//! peste paragrafe, liste și citate. Barele citatelor și liniile se desenează sub text.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib, graphene, pango};

use super::{attachments, widgets};
use crate::rich::{self, Block, Kind, Source, Span};
use crate::text;

/// Aproximativ 72 de caractere de 14 px.
pub const PROSE_WIDTH: i32 = 576;
/// Rând de 22 px la text de 14 px.
const LEADING: i32 = 5;
/// Peste atâtea, linkurile rămân text simplu: fiecare e o etichetă GTK, iar mii de etichete
/// blochează fereastra.
const MAX_LINKS: usize = 1000;
/// Bucăți de text aldin, cursiv și altele; mii de bucăți pe același rând costă la fel de mult.
const MAX_STYLED: usize = 4000;
/// Un cuvânt mai lung se rupe oriunde: căutarea unui loc potrivit în el ține mult.
const LONG_WORD: usize = 300;
/// Un nivel de citat: bara de 3 px și spațiul până la text.
const QUOTE_STEP: i32 = 16;
/// Mai adânc de atât, textul nu ar mai avea loc pe ecran îngust.
const MAX_QUOTE: u8 = 5;
const MAX_ITEM: u8 = 6;
const ITEM_STEP: i32 = 22;
/// O poză de telefon are 12 milioane de pixeli; mai mult ar ocupa prea multă memorie la citire.
const MAX_PIXELS: i64 = 16_000_000;
const MAX_SIDE: i32 = 16_384;
/// Memoria pentru toate imaginile unui mesaj, după micșorare.
const MAX_IMAGE_BYTES: i64 = 64 << 20;

/// Identificator, tip și conținut, ca în `Store::inline_images`.
pub type Images = [(String, String, Vec<u8>)];

/// Ce se desenează sub text, între două poziții din el.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// Bara unui citat, la distanța asta de margine.
    Quote(i32),
    /// Fundalul textului cu lățime fixă.
    Panel(i32),
    Rule(i32),
}

#[derive(Debug, Clone, Copy)]
struct Drawn {
    mark: Mark,
    start: i32,
    end: i32,
    /// Spațiul dinaintea primului rând, care nu se colorează.
    above: i32,
}

fn color(light: &str, dark: &str) -> gdk::RGBA {
    let value = if adw::StyleManager::default().is_dark() { dark } else { light };
    gdk::RGBA::parse(value).unwrap_or(gdk::RGBA::BLACK)
}

/// Aceleași valori ca `--ink-3` și `--chrome` din style.css; etichetele de text nu citesc CSS.
fn quiet_ink() -> gdk::RGBA {
    color("#5f5f66", "#aeaeb5")
}

fn panel_color() -> gdk::RGBA {
    color("#f2f2f4", "#1a1a1d")
}

/// Etichetele a căror culoare depinde de temă.
#[derive(Clone)]
struct Inks {
    quiet: gtk::TextTag,
    code: gtk::TextTag,
    link: gtk::TextTag,
}

impl Inks {
    fn paint(&self) {
        self.quiet.set_foreground_rgba(Some(&quiet_ink()));
        self.code.set_background_rgba(Some(&panel_color()));
        self.link.set_foreground_rgba(Some(&widgets::theme_color("accent-ink")));
    }
}

mod picture {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    pub struct Picture {
        pub texture: RefCell<Option<gdk::Texture>>,
        pub natural: Cell<(i32, i32)>,
        /// Lățimea coloanei de text.
        pub limit: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Picture {
        const NAME: &'static str = "RimiMailPicture";
        type Type = super::Picture;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for Picture {}

    impl PaintableImpl for Picture {
        fn intrinsic_width(&self) -> i32 {
            fit(self.natural.get(), self.limit.get()).0
        }

        fn intrinsic_height(&self) -> i32 {
            fit(self.natural.get(), self.limit.get()).1
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            let area = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
            let Some(snapshot) = snapshot.downcast_ref::<gtk::Snapshot>() else { return };
            match &*self.texture.borrow() {
                Some(texture) => snapshot.append_scaled_texture(texture, gtk::gsk::ScalingFilter::Trilinear, &area),
                None => snapshot.append_color(&panel_color(), &area),
            }
        }
    }
}

glib::wrapper! {
    /// O imagine din text, cel mult cât coloana.
    pub struct Picture(ObjectSubclass<picture::Picture>) @implements gdk::Paintable;
}

fn fit((width, height): (i32, i32), limit: i32) -> (i32, i32) {
    if width <= limit || limit <= 0 {
        return (width.max(1), height.max(1));
    }
    (limit, ((i64::from(height) * i64::from(limit) / i64::from(width)) as i32).max(1))
}

mod imp {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    pub struct RichView {
        pub(super) drawn: RefCell<Vec<Drawn>>,
        /// Unde copierea lasă un rând gol, ca spațiul dintre paragrafe să se păstreze.
        pub(super) gaps: RefCell<Vec<i32>>,
        pub(super) pictures: RefCell<Vec<(i32, Picture)>>,
        pub(super) inks: RefCell<Option<Inks>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RichView {
        const NAME: &'static str = "RimiMailRichView";
        type Type = super::RichView;
        type ParentType = gtk::TextView;
    }

    impl ObjectImpl for RichView {}
    impl WidgetImpl for RichView {}

    impl TextViewImpl for RichView {
        fn snapshot_layer(&self, layer: gtk::TextViewLayer, snapshot: gtk::Snapshot) {
            if layer == gtk::TextViewLayer::BelowText {
                self.obj().draw_marks(&snapshot);
            }
            self.parent_snapshot_layer(layer, snapshot);
        }

        fn copy_clipboard(&self) {
            let view = self.obj();
            if let Some((start, end)) = view.buffer().selection_bounds() {
                view.clipboard().set_text(&view.copied(&start, &end));
            }
        }
    }
}

glib::wrapper! {
    pub struct RichView(ObjectSubclass<imp::RichView>)
        @extends gtk::TextView, gtk::Widget,
        @implements gtk::Accessible, gtk::AccessibleText, gtk::Buildable, gtk::ConstraintTarget, gtk::Scrollable;
}

/// Eticheta unei bucăți de text.
enum Ink {
    Own(gtk::TextTag),
    /// Eticheta poartă doar ținta; culoarea e comună tuturor linkurilor.
    Link(gtk::TextTag),
    Quiet,
    Code,
}

/// Textul pregătit, cu etichetele de aplicat după ce e tot în memorie.
#[derive(Default)]
struct Draft {
    text: String,
    chars: i32,
    tags: Vec<(i32, i32, Ink)>,
    drawn: Vec<Drawn>,
    gaps: Vec<i32>,
    /// Locul din `text` al fiecărei imagini, ținut de un caracter `HOLE`.
    pictures: Vec<(usize, i32, Picture)>,
    links: usize,
}

const HOLE: char = '\u{FFFC}';

impl Draft {
    fn push(&mut self, text: &str) {
        // GTK refuză cu totul un text care conține NUL.
        let clean = text.chars().filter(|c| !matches!(c, '\0' | &HOLE));
        for c in clean {
            self.text.push(c);
            self.chars += 1;
        }
    }

    fn tag(&mut self, start: i32, ink: Ink) {
        if start < self.chars {
            self.tags.push((start, self.chars, ink));
        }
    }
}

impl RichView {
    pub fn new(class: Option<&str>) -> Self {
        let view: Self = glib::Object::builder()
            .property("editable", false)
            .property("cursor-visible", false)
            .property("wrap-mode", gtk::WrapMode::WordChar)
            .property("pixels-inside-wrap", LEADING)
            .property("pixels-below-lines", LEADING)
            .build();
        view.add_css_class("prose");
        if let Some(class) = class {
            view.add_css_class(class);
        }
        follow_links(&view);
        // GTK nu anunță altfel lățimea unui widget. După o lățime nouă textul are altă înălțime,
        // dar cererea lui se pierde, fiindcă vine chiar în timpul așezării: o repetăm imediat după.
        if let Some(adjustment) = view.hadjustment() {
            let known = std::cell::Cell::new(0.0);
            adjustment.connect_page_size_notify(glib::clone!(#[weak] view, move |a| {
                if known.replace(a.page_size()) == a.page_size() { return; }
                glib::idle_add_local_once(move || {
                    view.fit_pictures();
                    view.queue_resize();
                });
            }));
        }
        adw::StyleManager::default().connect_dark_notify(glib::clone!(#[weak] view, move |_| {
            if let Some(inks) = &*view.imp().inks.borrow() {
                inks.paint();
            }
            view.queue_draw();
        }));
        view
    }

    /// Golește zona; imaginile mesajului se eliberează.
    pub fn clear(&self) {
        self.show(Draft::default());
    }

    pub fn show_text(&self, content: &str) {
        let mut draft = Draft::default();
        draft.push(content);
        self.show(draft);
    }

    /// Arată blocurile unui mesaj HTML. `base`: câte niveluri de citat arată deja locul în care stau.
    /// Întoarce identificatorii imaginilor care au loc în text.
    pub fn show_blocks(&self, blocks: &[Block], base: u8, images: &Images) -> Vec<String> {
        let mut build = Build { draft: Draft::default(), styles: HashMap::new(), pictures: HashMap::new(), images, room: MAX_IMAGE_BYTES, styled: 0, scale: self.scale_factor() };
        // Barele deschise: începutul fiecărui nivel.
        let mut open: Vec<(i32, i32)> = Vec::new();
        let lists = marker_widths(blocks);
        let mut previous = None;
        for (i, block) in blocks.iter().enumerate() {
            // Imaginile din internet nu se încarcă; cele fără descriere nu au ce arăta.
            if matches!(block, Block::Image { source: Source::Remote(_), alt } if alt.trim().is_empty()) {
                continue;
            }
            let level = |b: &Block| match b {
                Block::Text(text) => i32::from(text.quote.saturating_sub(base).min(MAX_QUOTE)),
                _ => 0,
            };
            // O imagine sau o linie dintre două citate nu întrerupe bara.
            let next = || blocks[i..].iter().find(|b| matches!(b, Block::Text(_))).map_or(0, level);
            let quote = if matches!(block, Block::Text(_)) { level(block) } else { next().min(open.len() as i32) };
            let above = match previous {
                None => 0,
                Some(_) if lists[i].1 => 11,
                Some(before) => gap(before, block),
            };
            let end = build.draft.chars;
            if previous.replace(block).is_some() {
                build.draft.push("\n");
            }
            let start = build.draft.chars;
            while open.len() as i32 > quote {
                let (start, above) = open.pop().unwrap_or_default();
                build.draft.drawn.push(Drawn { mark: Mark::Quote(open.len() as i32 * QUOTE_STEP), start, end, above });
            }
            while (open.len() as i32) < quote {
                open.push((start, above));
            }
            if above >= 8 {
                build.draft.gaps.push(start);
            }
            build.block(block, quote, above, start, lists[i].0);
        }
        let end = build.draft.chars;
        while let Some((start, above)) = open.pop() {
            build.draft.drawn.push(Drawn { mark: Mark::Quote(open.len() as i32 * QUOTE_STEP), start, end, above });
        }
        let shown = build.pictures.keys().map(|id| (*id).to_owned()).collect();
        let Build { draft, pictures, .. } = build;
        self.show(draft);
        self.load(pictures.into_values().map(|(picture, bytes)| (picture.downgrade(), glib::Bytes::from_owned(bytes))).collect());
        shown
    }

    /// Pune textul gata făcut într-un buffer nou: cât timp nu e legat de fereastră, etichetele
    /// nu costă nicio reașezare.
    fn show(&self, mut draft: Draft) {
        let buffer = gtk::TextBuffer::new(None);
        buffer.set_enable_undo(false);
        let table = buffer.tag_table();
        let inks = Inks {
            quiet: gtk::TextTag::new(None),
            code: gtk::TextTag::builder().family("monospace").scale(0.93).build(),
            link: gtk::TextTag::builder().underline(pango::Underline::Single).build(),
        };
        inks.paint();
        // Ordinea din tabel hotărăște care culoare câștigă: linkul, chiar și într-un citat.
        table.add(&inks.quiet);
        table.add(&inks.code);
        let found = plain_links(&draft);
        draft.tags.extend(found);
        let anywhere = gtk::TextTag::builder().wrap_mode(gtk::WrapMode::Char).build();
        let mut start = 0;
        for line in draft.text.split_inclusive('\n') {
            let end = start + line.chars().count() as i32;
            if line.len() > LONG_WORD && line.split_whitespace().any(|word| word.len() > LONG_WORD) {
                draft.tags.push((start, end, Ink::Own(anywhere.clone())));
            }
            start = end;
        }

        let mut at = 0;
        let mut end = buffer.end_iter();
        for (byte, _, picture) in &draft.pictures {
            buffer.insert(&mut end, &draft.text[at..*byte]);
            buffer.insert_paintable(&mut end, picture);
            at = byte + HOLE.len_utf8();
        }
        buffer.insert(&mut end, &draft.text[at..]);
        // Aceeași etichetă apare de multe ori, dar în tabel intră o dată.
        let mut known = HashSet::new();
        for (.., ink) in &draft.tags {
            if let Ink::Own(tag) | Ink::Link(tag) = ink
                && known.insert(tag)
            {
                table.add(tag);
            }
        }
        table.add(&inks.link);
        for (start, end, ink) in &draft.tags {
            let (start, end) = (buffer.iter_at_offset(*start), buffer.iter_at_offset(*end));
            match ink {
                Ink::Own(tag) => buffer.apply_tag(tag, &start, &end),
                Ink::Link(tag) => {
                    buffer.apply_tag(tag, &start, &end);
                    buffer.apply_tag(&inks.link, &start, &end);
                }
                Ink::Quiet => buffer.apply_tag(&inks.quiet, &start, &end),
                Ink::Code => buffer.apply_tag(&inks.code, &start, &end),
            }
        }
        buffer.place_cursor(&buffer.start_iter());

        let own = self.imp();
        own.inks.replace(Some(inks));
        own.drawn.replace(draft.drawn);
        own.gaps.replace(draft.gaps);
        let limit = self.column();
        draft.pictures.iter().for_each(|(.., picture)| picture.imp().limit.set(limit));
        own.pictures.replace(draft.pictures.into_iter().map(|(_, at, picture)| (at, picture)).collect());
        let old = self.buffer();
        let selected = old.has_selection();
        self.set_buffer(Some(&buffer));
        // După o selecție GTK nu mai eliberează bufferul; măcar rămâne gol, fără imagini.
        if selected {
            old.delete(&mut old.start_iter(), &mut old.end_iter());
            let mut tags = Vec::new();
            old.tag_table().foreach(|tag| tags.push(tag.clone()));
            tags.iter().for_each(|tag| old.tag_table().remove(tag));
        }
    }

    /// Imaginile se citesc una câte una, pe alt fir; se oprește când mesajul nu mai e deschis.
    fn load(&self, wanted: Vec<(glib::WeakRef<Picture>, glib::Bytes)>) {
        if wanted.is_empty() {
            return;
        }
        let width = PROSE_WIDTH * self.scale_factor();
        glib::spawn_future_local(async move {
            for (picture, bytes) in wanted {
                if picture.upgrade().is_none() {
                    return;
                }
                let texture = gio::spawn_blocking(move || decode(&bytes, width)).await.ok().flatten();
                let (Some(picture), Some(texture)) = (picture.upgrade(), texture) else { continue };
                picture.imp().texture.replace(Some(texture));
                picture.invalidate_contents();
            }
        });
    }

    fn column(&self) -> i32 {
        if self.width() > 0 { self.width() } else { PROSE_WIDTH }
    }

    fn fit_pictures(&self) {
        let limit = self.column();
        for (at, picture) in &*self.imp().pictures.borrow() {
            let own = picture.imp();
            let old = fit(own.natural.get(), own.limit.get());
            own.limit.set(limit);
            if fit(own.natural.get(), limit) != old {
                picture.invalidate_size();
                // Rândul se măsoară din nou doar dacă i se schimbă o etichetă.
                let buffer = self.buffer();
                if *at < buffer.char_count() {
                    let (start, end) = (buffer.iter_at_offset(*at), buffer.iter_at_offset(at + 1));
                    let tag = gtk::TextTag::builder().pixels_above_lines(0).build();
                    buffer.tag_table().add(&tag);
                    buffer.apply_tag(&tag, &start, &end);
                    buffer.tag_table().remove(&tag);
                }
            }
        }
    }

    /// Textul dintre două poziții, cu un rând gol între paragrafe.
    fn copied(&self, start: &gtk::TextIter, end: &gtk::TextIter) -> String {
        let buffer = self.buffer();
        let mut out = String::new();
        let mut from = *start;
        for at in self.imp().gaps.borrow().iter().filter(|at| **at > start.offset() && **at < end.offset()) {
            let to = buffer.iter_at_offset(*at);
            out.push_str(&buffer.text(&from, &to, false));
            out.push('\n');
            from = to;
        }
        out.push_str(&buffer.text(&from, end, false));
        out
    }

    fn draw_marks(&self, snapshot: &gtk::Snapshot) {
        let drawn = self.imp().drawn.borrow();
        if drawn.is_empty() {
            return;
        }
        let buffer = self.buffer();
        let (bar, line, panel) = (color("#c4c4cb", "#5b5b63"), color("#dcdce1", "#45454b"), panel_color());
        let width = self.width() as f32;
        let round = |x: f32, y: f32, w: f32, h: f32, radius: f32, color: &gdk::RGBA| {
            let area = graphene::Rect::new(x, y, w.max(0.0), h.max(0.0));
            snapshot.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(area, radius));
            snapshot.append_color(color, &area);
            snapshot.pop();
        };
        // Întâi fundalurile, ca barele să rămână deasupra.
        let panels = drawn.iter().filter(|d| matches!(d.mark, Mark::Panel(_)));
        for part in panels.chain(drawn.iter().filter(|d| !matches!(d.mark, Mark::Panel(_)))) {
            let (top, _) = self.line_yrange(&buffer.iter_at_offset(part.start));
            let (last, height) = self.line_yrange(&buffer.iter_at_offset(part.end));
            let (top, bottom) = ((top + part.above) as f32, (last + height) as f32);
            match part.mark {
                Mark::Quote(x) => round(x as f32, top, 3.0, bottom - top - LEADING as f32 + 2.0, 1.5, &bar),
                Mark::Panel(x) => round(x as f32, top - 8.0, width - x as f32, bottom - top + 11.0, 8.0, &panel),
                Mark::Rule(x) => {
                    let y = ((top + bottom - LEADING as f32) / 2.0).round();
                    snapshot.append_color(&line, &graphene::Rect::new(x as f32, y, width - x as f32, 1.0));
                }
            }
        }
    }
}

/// Spațiul dintre două blocuri vecine.
fn gap(previous: &Block, next: &Block) -> i32 {
    let kind = |b: &Block| match b {
        Block::Text(text) => Some((text.kind.clone(), text.quote)),
        _ => None,
    };
    match (kind(previous), kind(next)) {
        (Some((Kind::Item { .. }, a)), Some((Kind::Item { marker, .. }, b))) if a == b => {
            if marker.is_empty() { 6 } else { 2 }
        }
        _ if matches!(previous, Block::Rule) || matches!(next, Block::Rule) => 3,
        (Some((Kind::Pre, _)), _) | (_, Some((Kind::Pre, _))) => 20,
        (Some((Kind::Heading(_), _)), Some((Kind::Heading(_), _))) => 8,
        (_, Some((Kind::Heading(_), _))) => 18,
        (Some((Kind::Heading(_), _)), _) => 8,
        _ => 11,
    }
}

/// Pentru fiecare bloc: lățimea semnului, aceeași în toată lista (ca „9.” și „10.” să aibă textul
/// aliniat), și dacă începe acolo o listă lipită de alta.
fn marker_widths(blocks: &[Block]) -> Vec<(i32, bool)> {
    let mut widths: Vec<i32> = Vec::new();
    let mut of: Vec<(Option<usize>, bool)> = Vec::new();
    // Lista deschisă la fiecare adâncime: locul din `widths` și dacă e numerotată.
    let mut open: Vec<Option<(usize, bool)>> = Vec::new();
    for block in blocks {
        let Block::Text(rich::Text { kind: Kind::Item { depth, marker }, .. }) = block else {
            open.clear();
            of.push((None, false));
            continue;
        };
        let level = usize::from((*depth).clamp(1, MAX_ITEM));
        let after_list = !open.is_empty();
        open.resize(level, None);
        let numbered = marker.starts_with(|c: char| c.is_alphanumeric());
        let known = open[level - 1].filter(|(_, n)| marker.is_empty() || *n == numbered);
        let list = known.map_or_else(|| {
            widths.push(ITEM_STEP);
            widths.len() - 1
        }, |(list, _)| list);
        open[level - 1] = known.or(Some((list, numbered)));
        widths[list] = widths[list].max(marker.chars().count() as i32 * 7 + 7);
        of.push((Some(list), known.is_none() && level == 1 && after_list));
    }
    of.into_iter().map(|(list, new)| (list.map_or(ITEM_STEP, |l| widths[l]), new)).collect()
}

struct Build<'a> {
    draft: Draft,
    styles: HashMap<Look, gtk::TextTag>,
    /// O imagine folosită de mai multe ori se citește o singură dată.
    pictures: HashMap<&'a str, (Picture, Vec<u8>)>,
    images: &'a Images,
    room: i64,
    styled: usize,
    scale: i32,
}

/// Etichetele care se repetă de la un bloc la altul.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Look {
    Bold,
    Italic,
    Underline,
    Strike,
    Heading(u8),
    Above(i32),
    Margin(i32),
    /// Primul rând al unui element de listă: marginea și lățimea semnului.
    Item(i32, i32),
}

impl<'a> Build<'a> {
    fn look(&mut self, look: Look) -> Ink {
        let make = || {
            let tag = gtk::TextTag::builder();
            match look {
                Look::Bold => tag.weight(650),
                Look::Italic => tag.style(pango::Style::Italic),
                Look::Underline => tag.underline(pango::Underline::Single),
                Look::Strike => tag.strikethrough(true),
                Look::Heading(level) => {
                    let scale = match level {
                        1 => 1.36,
                        2 => 1.22,
                        3 => 1.1,
                        _ => 1.0,
                    };
                    tag.weight(650).scale(scale)
                }
                Look::Above(pixels) => tag.pixels_above_lines(pixels),
                Look::Margin(pixels) => tag.left_margin(pixels),
                Look::Item(margin, width) => {
                    let mut tabs = pango::TabArray::new(1, true);
                    tabs.set_tab(0, pango::TabAlign::Left, width);
                    tag.left_margin(margin).indent(-width).tabs(&tabs)
                }
            }
            .build()
        };
        Ink::Own(self.styles.entry(look).or_insert_with(make).clone())
    }

    fn block(&mut self, block: &'a Block, quote: i32, above: i32, start: i32, marker_width: i32) {
        let margin = quote * QUOTE_STEP;
        match block {
            Block::Text(text) => {
                match &text.kind {
                    Kind::Item { depth, marker } => {
                        let margin = margin + (i32::from((*depth).clamp(1, MAX_ITEM)) - 1) * ITEM_STEP;
                        if !marker.is_empty() {
                            self.draft.push(marker);
                            self.draft.push("\t");
                        }
                        self.spans(&text.spans);
                        let first = self.first_line(start);
                        let whole = if marker.is_empty() { Look::Margin(margin + marker_width) } else { Look::Item(margin, marker_width) };
                        let whole = self.look(whole);
                        self.draft.tags.push((start, first, whole));
                        let rest = self.look(Look::Margin(margin + marker_width));
                        self.draft.tag(first, rest);
                    }
                    kind => {
                        self.spans(&text.spans);
                        let mut left = margin;
                        match kind {
                            Kind::Heading(level) => {
                                let tag = self.look(Look::Heading((*level).min(4)));
                                self.draft.tag(start, tag);
                            }
                            Kind::Pre => {
                                self.draft.tag(start, Ink::Code);
                                self.draft.drawn.push(Drawn { mark: Mark::Panel(left), start, end: self.draft.chars, above });
                                left += 12;
                            }
                            _ => {}
                        }
                        if left > 0 {
                            let tag = self.look(Look::Margin(left));
                            self.draft.tag(start, tag);
                        }
                    }
                }
                if quote > 0 {
                    self.draft.tag(start, Ink::Quiet);
                }
            }
            Block::Rule => {
                self.draft.drawn.push(Drawn { mark: Mark::Rule(margin), start, end: start, above });
                // Rândul liniei e gol; un spațiu îi ține etichetele.
                self.draft.push(" ");
            }
            Block::Image { source, alt } => {
                if !self.image(source) {
                    let alt = alt.trim();
                    // traducere: în locul unei imagini care nu se vede: „[imagine]”
                    self.draft.push(&format!("[{}]", if alt.is_empty() { tr!("imagine") } else { alt }));
                    self.draft.tag(start, Ink::Quiet);
                }
                if margin > 0 {
                    let tag = self.look(Look::Margin(margin));
                    self.draft.tag(start, tag);
                }
            }
        }
        if above > 0 {
            let tag = self.look(Look::Above(above));
            let end = self.first_line(start);
            self.draft.tags.push((start, end, tag));
        }
    }

    /// Sfârșitul primului rând al blocului care începe la `start`.
    fn first_line(&self, start: i32) -> i32 {
        let back = (self.draft.chars - start) as usize;
        let from = self.draft.text.char_indices().rev().take(back).last().map_or(self.draft.text.len(), |(i, _)| i);
        let line = self.draft.text[from..].split_inclusive('\n').next().unwrap_or_default();
        start + line.chars().count() as i32
    }

    fn spans(&mut self, spans: &[Span]) {
        let mut link: Option<(&str, i32)> = None;
        for span in spans {
            let start = self.draft.chars;
            let target = span.style.link.as_deref();
            if link.map(|(target, _)| target) != target {
                self.close_link(link);
                link = target.map(|t| (t, start));
            }
            self.draft.push(&span.text);
            for (on, look) in [
                (span.style.bold, Look::Bold),
                (span.style.italic, Look::Italic),
                (span.style.underline, Look::Underline),
                (span.style.strike, Look::Strike),
            ] {
                if on && self.styled < MAX_STYLED {
                    self.styled += 1;
                    let tag = self.look(look);
                    self.draft.tag(start, tag);
                }
            }
            if span.style.code && self.styled < MAX_STYLED {
                self.styled += 1;
                self.draft.tag(start, Ink::Code);
            }
        }
        self.close_link(link);
    }

    fn close_link(&mut self, link: Option<(&str, i32)>) {
        let Some((target, start)) = link else { return };
        if self.draft.links < MAX_LINKS {
            let tag = link_tag(self.draft.links, target);
            self.draft.links += 1;
            self.draft.tag(start, Ink::Link(tag));
        }
    }

    /// False: imaginea nu e în mesaj, nu se poate citi sau nu mai are loc.
    fn image(&mut self, source: &'a Source) -> bool {
        let Source::Cid(id) = source else { return false };
        if !self.pictures.contains_key(id.as_str()) {
            let Some((_, _, bytes)) = self.images.iter().find(|(cid, ..)| same_id(cid, id)) else { return false };
            let Some(header) = image_header(bytes) else { return false };
            let (width, height) = fit(header.size(), PROSE_WIDTH * self.scale);
            let needed = i64::from(width) * i64::from(height) * 4;
            if needed > self.room {
                return false;
            }
            self.room -= needed;
            let picture: Picture = glib::Object::new();
            picture.imp().natural.set(header.size());
            self.pictures.insert(id, (picture, bytes.clone()));
        }
        let picture = self.pictures[id.as_str()].0.clone();
        self.draft.pictures.push((self.draft.text.len(), self.draft.chars, picture));
        self.draft.text.push(HOLE);
        self.draft.chars += 1;
        true
    }
}

pub fn same_id(a: &str, b: &str) -> bool {
    let bare = |s: &str| s.trim().trim_start_matches('<').trim_end_matches('>').to_owned();
    a == b || bare(a) == bare(b)
}

/// Ținta linkului stă în numele etichetei, după un număr care îl face unic.
fn link_tag(n: usize, target: &str) -> gtk::TextTag {
    gtk::TextTag::new(Some(&format!("{n} {target}")))
}

/// Adresele scrise în text, în afara linkurilor adevărate.
fn plain_links(draft: &Draft) -> Vec<(i32, i32, Ink)> {
    let content = &draft.text;
    let taken: Vec<(i32, i32)> = draft
        .tags
        .iter()
        .filter(|(.., ink)| matches!(ink, Ink::Link(_)))
        .map(|(start, end, _)| (*start, *end))
        .collect();
    let mut taken = taken.into_iter().peekable();
    // Pozițiile din text sunt în octeți, iar cele din GTK în caractere.
    let (mut bytes, mut chars) = (0, 0);
    let mut position = |at: usize| {
        chars += content[bytes..at].chars().count() as i32;
        bytes = at;
        chars
    };
    let mut found = Vec::new();
    for (start, end, target) in text::links(content) {
        if draft.links + found.len() >= MAX_LINKS {
            break;
        }
        let (start, end) = (position(start), position(end));
        while taken.next_if(|(_, until)| *until <= start).is_some() {}
        if taken.peek().is_none_or(|(from, _)| *from >= end) {
            found.push((start, end, Ink::Link(link_tag(draft.links + found.len(), &target))));
        }
    }
    found
}

/// Ținta linkului și textul pe care se vede.
fn link_at(view: &RichView, x: f64, y: f64) -> Option<(String, String)> {
    let (x, y) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
    let iter = view.iter_at_location(x, y)?;
    iter.tags().iter().find_map(|tag| {
        let name = tag.name()?;
        let (_, target) = name.split_once(' ')?;
        let (mut start, mut end) = (iter, iter);
        if !start.starts_tag(Some(tag)) {
            start.backward_to_tag_toggle(Some(tag));
        }
        end.forward_to_tag_toggle(Some(tag));
        Some((target.to_owned(), start.text(&end).into()))
    })
}

/// Site-ul unei adrese web, fără „www.”. Ce stă înainte de `@` e doar un nume, deci poate minți.
fn site(address: &str) -> Option<String> {
    let place = address.split_once("://")?.1.split(['/', '\\', '?', '#']).next()?;
    let host = place.rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_owned())
}

/// Când textul linkului e adresa altui site: cel scris și cel la care duce.
fn false_site(shown: &str, target: &str) -> Option<(String, String)> {
    let real = site(target)?;
    let shown = text::links(shown).iter().find_map(|(.., address)| site(address))?;
    let same = real == shown || real.ends_with(&format!(".{shown}"));
    (!same).then_some((shown, real))
}

fn follow(view: &RichView, target: String, shown: &str) {
    let Some((said, real)) = false_site(shown, &target) else {
        return widgets::open_link(view, &target);
    };
    let alert = adw::AlertDialog::new(
        Some(tr!("Linkul duce în altă parte")),
        Some(&trf!("Textul spune „{said}”, dar linkul deschide „{real}”.", said = text::header_line(&said, 253), real = text::header_line(&real, 253))),
    );
    alert.add_responses(&[("cancel", tr!("Renunță")), ("open", tr!("Deschide oricum"))]);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    alert.connect_response(Some("open"), glib::clone!(#[weak] view, move |_, _| widgets::open_link(&view, &target)));
    alert.present(Some(view));
}

/// Doar adrese web și de e-mail; restul ar putea porni programe.
fn safe_target(target: &str) -> bool {
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| target.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme)))
}

/// Clicul deschide linkul; mouse-ul deasupra arată adresa adevărată.
fn follow_links(view: &RichView) {
    let click = gtk::GestureClick::new();
    click.connect_released(glib::clone!(#[weak] view, move |_, _, x, y| {
        // Selectarea unui text care se termină pe un link nu îl deschide.
        if view.buffer().has_selection() {
            return;
        }
        if let Some((target, shown)) = link_at(&view, x, y).filter(|(t, _)| safe_target(t)) {
            follow(&view, target, &shown);
        }
    }));
    view.add_controller(click);
    let hover = gtk::EventControllerMotion::new();
    hover.connect_motion(glib::clone!(#[weak] view, move |_, x, y| {
        let over = link_at(&view, x, y).is_some();
        view.set_cursor_from_name(Some(if over { "pointer" } else { "text" }));
    }));
    view.add_controller(hover);
    view.set_has_tooltip(true);
    view.connect_query_tooltip(|view, x, y, _, tooltip| {
        let target = link_at(view, x.into(), y.into());
        tooltip.set_text(target.as_ref().map(|(target, _)| target.as_str()));
        target.is_some()
    });
}

/// Blocurile de arătat și citatul de la final, care stă ascuns ca la mesajele simple.
/// Un mesaj făcut doar din citat se arată întreg.
pub fn split_quote(blocks: &[Block]) -> (&[Block], &[Block]) {
    let quoted = |b: &Block| matches!(b, Block::Text(text) if text.quote > 0);
    let Some(last) = blocks.iter().rposition(|b| matches!(b, Block::Text(_))) else { return (blocks, &[]) };
    let mut start = blocks.iter().rposition(|b| matches!(b, Block::Text(_)) && !quoted(b)).map_or(0, |i| i + 1);
    if start > last {
        return (blocks, &[]);
    }
    // Imaginile dinaintea citatului țin de mesaj.
    while start < last && !quoted(&blocks[start]) {
        start += 1;
    }
    // „Pe 22 decembrie, Ana a scris:” aparține citatului.
    if let Some(Block::Text(text)) = start.checked_sub(1).map(|i| &blocks[i])
        && text.spans.last().is_some_and(|s| text::opens_quote(&s.text))
    {
        start -= 1;
    }
    if start == 0 { (blocks, &[]) } else { blocks.split_at(start) }
}

// --- imagini ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageHeader {
    width: i32,
    height: i32,
    /// Orientarea din EXIF, 1-8. Telefoanele salvează poza culcată și notează doar cum stă.
    turn: u8,
}

impl ImageHeader {
    fn size(self) -> (i32, i32) {
        if self.turn > 4 { (self.height, self.width) } else { (self.width, self.height) }
    }
}

/// Dimensiunile, citite înainte ca imaginea să ajungă la un decodor. None: alt format decât
/// cele obișnuite, sau prea mare.
fn image_header(data: &[u8]) -> Option<ImageHeader> {
    let big = |at: usize, n: usize| data.get(at..at + n).map(|b| b.iter().fold(0u32, |sum, x| sum << 8 | u32::from(*x)));
    let little = |at: usize, n: usize| data.get(at..at + n).map(|b| b.iter().rev().fold(0u32, |sum, x| sum << 8 | u32::from(*x)));
    let mut turn = 1;
    let (width, height) = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        (big(16, 4)?, big(20, 4)?)
    } else if data.starts_with(b"GIF8") {
        (little(6, 2)?, little(8, 2)?)
    } else if data.starts_with(b"BM") {
        (little(18, 4)?, (little(22, 4)? as i32).unsigned_abs())
    } else if data.starts_with(b"RIFF") && data.get(8..12)? == b"WEBP" {
        match data.get(12..16)? {
            b"VP8X" => (little(24, 3)? + 1, little(27, 3)? + 1),
            b"VP8L" => (little(21, 4)? & 0x3FFF, little(21, 4)? >> 14 & 0x3FFF),
            b"VP8 " => (little(26, 2)? & 0x3FFF, little(28, 2)? & 0x3FFF),
            _ => return None,
        }
    } else if data.starts_with(&[0xFF, 0xD8]) {
        let mut at = 2;
        loop {
            // Segmentele pot fi precedate de mai mulți octeți FF.
            if *data.get(at)? != 0xFF {
                return None;
            }
            let kind = *data.get(at + 1)?;
            match kind {
                0xFF => at += 1,
                0x01 | 0xD0..=0xD7 => at += 2,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => break (big(at + 7, 2)?, big(at + 5, 2)?),
                0xD9 | 0xDA => return None,
                _ => {
                    let length = big(at + 2, 2)? as usize;
                    if kind == 0xE1 {
                        turn = data.get(at + 4..at + 2 + length).and_then(exif_turn).unwrap_or(turn);
                    }
                    at += 2 + length;
                }
            }
        }
    } else {
        return None;
    };
    let (width, height) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    let fits = (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height);
    (fits && i64::from(width) * i64::from(height) <= MAX_PIXELS).then_some(ImageHeader { width, height, turn })
}

fn exif_turn(data: &[u8]) -> Option<u8> {
    let tiff = data.strip_prefix(b"Exif\0\0")?;
    let little = tiff.starts_with(b"II");
    let number = |at: usize, n: usize| {
        let bytes = tiff.get(at..at.checked_add(n)?)?;
        let add = |sum: usize, b: &u8| sum << 8 | usize::from(*b);
        Some(if little { bytes.iter().rev().fold(0, add) } else { bytes.iter().fold(0, add) })
    };
    let first = number(4, 4)?;
    let entries = number(first, 2)?;
    (0..entries.min(200))
        .map(|i| first + 2 + i * 12)
        .find(|at| number(*at, 2) == Some(0x0112))
        .and_then(|at| number(at + 8, 2))
        .and_then(|turn| u8::try_from(turn).ok())
        .filter(|turn| (1..=8).contains(turn))
}

/// Imaginea gata de desenat, cel mult `width` pixeli lățime. Rulează pe alt fir.
pub(super) fn decode(bytes: &glib::Bytes, width: i32) -> Option<gdk::Texture> {
    let header = image_header(bytes)?;
    let texture = gdk::Texture::from_bytes(bytes).ok()?;
    if (texture.width(), texture.height()) != (header.width, header.height) {
        return None;
    }
    let target = fit(header.size(), width);
    if header.turn == 1 && target == header.size() {
        return Some(texture);
    }
    let mut downloader = gdk::TextureDownloader::new(&texture);
    downloader.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
    let (pixels, stride) = downloader.download_bytes();
    drop(texture);
    let source = gdk_pixbuf::Pixbuf::from_bytes(
        &pixels, gdk_pixbuf::Colorspace::Rgb, true, 8, header.width, header.height, stride as i32,
    );
    // Se micșorează înainte de întoarcere, ca a doua copie să fie mică.
    let (w, h) = if header.turn > 4 { (target.1, target.0) } else { target };
    let mut small = source.scale_simple(w, h, gdk_pixbuf::InterpType::Bilinear)?;
    use gdk_pixbuf::PixbufRotation::{Clockwise, Counterclockwise, Upsidedown};
    if matches!(header.turn, 2 | 4 | 5 | 7) {
        small = small.flip(true)?;
    }
    small = match header.turn {
        3 | 4 => small.rotate_simple(Upsidedown)?,
        6 | 7 => small.rotate_simple(Clockwise)?,
        5 | 8 => small.rotate_simple(Counterclockwise)?,
        _ => small,
    };
    let format = gdk::MemoryFormat::R8g8b8a8Premultiplied;
    let stride = small.rowstride() as usize;
    Some(gdk::MemoryTexture::new(small.width(), small.height(), format, &small.read_pixel_bytes(), stride).upcast())
}

// --- browser ---

/// Scrie mesajul ca pagină, într-un dosar cu nume la întâmplare pe care îl vede doar utilizatorul.
/// Motorul golește `attachments` la pornire, deci paginile vechi nu se adună.
fn write_page(cache: &Path, page: &str) -> std::io::Result<PathBuf> {
    let folder = cache.join("rimimail/attachments").join(glib::uuid_string_random());
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    let path = folder.join(format!("{}.html", tr!("fișier" => "mesaj")));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    file.write_all(page.as_bytes())?;
    Ok(path)
}

/// „Vezi în browser”: pagina curățată, cu voie să încarce imaginile din internet.
pub fn open_in_browser(parent: &impl IsA<gtk::Window>, html: String, title: String, images: Vec<(String, String, Vec<u8>)>) {
    let parent = parent.upcast_ref::<gtk::Window>();
    glib::spawn_future_local(glib::clone!(#[weak] parent, async move {
        let written = gio::spawn_blocking(move || {
            write_page(&glib::user_cache_dir(), &rich::page(&html, &title, &images, true))
        });
        match written.await {
            Ok(Ok(path)) => attachments::launch(&parent, path, true),
            Ok(Err(e)) => attachments::tell(&parent, tr!("Pagina nu s-a putut pregăti"), &e.to_string()),
            Err(_) => attachments::tell(&parent, tr!("Pagina nu s-a putut pregăti"), tr!("Mesajul nu poate fi citit.")),
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn image_sizes_without_decoding() {
        let size = |data: &[u8]| image_header(data).map(ImageHeader::size);
        let png = |w: u32, h: u32| [b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", &w.to_be_bytes()[..], &h.to_be_bytes()].concat();
        assert_eq!(size(&png(240, 120)), Some((240, 120)));
        assert_eq!(size(&png(4032, 3024)), Some((4032, 3024)));
        // Bombe: puțini octeți, foarte mulți pixeli.
        assert_eq!(size(&png(30_000, 30_000)), None);
        assert_eq!(size(&png(16_000_000, 1)), None);
        assert_eq!(size(&png(0, 10)), None);
        assert_eq!(size(&png(u32::MAX, u32::MAX)), None);
        assert_eq!(size(b"GIF89a\x0a\0\x05\0"), Some((10, 5)));
        assert_eq!(size(b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\x63\0\0\x31\0\0"), Some((100, 50)));
        // JPEG culcat, cu orientarea 6 în EXIF.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, 34];
        jpeg.extend(b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0");
        jpeg.extend([0xFF, 0xC0, 0, 17, 8, 0, 100, 0, 200, 3]);
        assert_eq!(image_header(&jpeg), Some(ImageHeader { width: 200, height: 100, turn: 6 }));
        assert_eq!(size(&jpeg), Some((100, 200)));
        for data in [&b""[..], b"<svg xmlns='http://www.w3.org/2000/svg'/>", b"\xFF\xD8", b"\xFF\xD8\xFF\xE1\xFF\xFF", b"\x89PNG\r\n\x1a\n"] {
            assert_eq!(size(data), None);
        }
        // Orice tăietură: fără panică.
        assert!((0..20).all(|n| size(&jpeg[..n]).is_none()));
    }

    #[test]
    fn pictures_fit_the_column() {
        assert_eq!(fit((240, 120), 576), (240, 120));
        assert_eq!(fit((1600, 500), 576), (576, 180));
        assert_eq!(fit((16_000, 1), 368), (368, 1));
    }

    fn pieces(html: &str) -> (usize, usize) {
        let doc = rich::parse(html);
        let (own, quote) = split_quote(&doc.blocks);
        (own.len(), quote.len())
    }

    #[test]
    fn only_the_last_quote_is_hidden() {
        assert_eq!(pieces("<p>Bine.</p><p>Ana a scris:</p><blockquote><p>a</p><p>b</p></blockquote>"), (1, 3));
        assert_eq!(pieces("<p>Bine.</p><p>安娜写道：</p><blockquote><p>a</p><p>b</p></blockquote>"), (1, 3));
        assert_eq!(pieces("<p>Bine.</p><blockquote><p>a</p></blockquote>"), (1, 1));
        // Răspunsul scris sub citat și mesajul făcut doar din citat se văd întregi.
        assert_eq!(pieces("<blockquote><p>a</p></blockquote><p>Da.</p>"), (2, 0));
        assert_eq!(pieces("<blockquote><p>a</p></blockquote>"), (1, 0));
        assert_eq!(pieces("<p>Ana a scris:</p><blockquote><p>a</p></blockquote>"), (2, 0));
        assert_eq!(pieces("<p>Uite:</p><img src='cid:x' alt='x'><blockquote><p>a</p></blockquote>"), (2, 1));
        assert_eq!(pieces("<p>Fără citat</p>"), (1, 0));
        assert_eq!(pieces(""), (0, 0));
    }

    #[test]
    fn markers_of_a_list_share_their_width() {
        let widths = |html: &str| marker_widths(&rich::parse(html).blocks);
        let ten = widths("<ol start=9><li>a<li>b</ol>");
        assert_eq!(ten[0].0, ten[1].0);
        assert!(ten[0].0 > ITEM_STEP);
        assert_eq!(widths("<ul><li>a<li>b</ul>"), [(ITEM_STEP, false), (ITEM_STEP, false)]);
        // Două liste lipite: a doua e altă listă.
        assert_eq!(widths("<ul><li>a</ul><ol><li>b</ol>").iter().map(|w| w.1).collect::<Vec<_>>(), [false, true]);
        assert_eq!(widths("<ul><li>a<ol><li>b</ol><li>c</ul>").iter().map(|w| w.1).collect::<Vec<_>>(), [false; 3]);
    }

    #[test]
    fn only_known_addresses_open() {
        for good in ["https://a.ro", "HTTP://a.ro", "mailto:ana@a.ro"] {
            assert!(safe_target(good), "{good}");
        }
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "smb://x/y", "/etc/passwd", ""] {
            assert!(!safe_target(bad), "{bad}");
        }
    }

    #[test]
    fn a_link_that_names_another_site_is_noticed() {
        let real = |shown, target| false_site(shown, target).map(|(_, real)| real);
        assert_eq!(real("https://www.banca.ro/login", "https://evil.example/login").as_deref(), Some("evil.example"));
        assert_eq!(real("https://banca.ro", "https://www.banca.ro@evil.example").as_deref(), Some("evil.example"));
        assert_eq!(real("vezi www.banca.ro", "https://banca.ro.evil.example/").as_deref(), Some("banca.ro.evil.example"));
        assert_eq!(real("https://banca.ro", "https://evil.example\\@banca.ro").as_deref(), Some("evil.example"));
        for (shown, target) in [
            ("https://www.banca.ro/login", "http://BANCA.ro:443/altceva"),
            ("www.banca.ro", "https://online.banca.ro/"),
            ("Intră în cont", "https://evil.example/"),
            ("ana@banca.ro", "mailto:ana@banca.ro"),
            ("https://banca.ro", "mailto:ana@banca.ro"),
        ] {
            assert_eq!(false_site(shown, target), None, "{shown} {target}");
        }
    }

    #[test]
    fn browser_page_is_private() {
        let cache = std::env::temp_dir().join(format!("rimimail-page-{}", glib::uuid_string_random()));
        let (a, b) = (write_page(&cache, "<p>unu</p>").unwrap(), write_page(&cache, "doi").unwrap());
        assert_ne!(a.parent(), b.parent());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "<p>unu</p>");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&a), mode(a.parent().unwrap())), (0o600, 0o700));
        std::fs::remove_dir_all(cache).unwrap();
    }
}
