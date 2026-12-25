//! Tipărirea unui mesaj: antetul, textul cu aspectul lui și imaginile din el, pe pagini.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};

use super::rich_view;
use crate::rich::{Block, Kind, Source, Span, Text};
use crate::text;

/// Ce se tipărește, pregătit înainte de dialog.
pub struct Letter {
    pub subject: String,
    /// Rândurile de sub subiect: „De la”, „Către”, „Data”.
    pub lines: Vec<(&'static str, String)>,
    pub body: Vec<Block>,
    pub images: Vec<(String, String, Vec<u8>)>,
    /// O notă de la sfârșit, de exemplu despre ce lipsește.
    pub note: String,
}

/// Mărimile sunt în puncte tipografice.
const MARGIN: f64 = 48.0;
const FOOT: f64 = 24.0;
const QUOTE: f32 = 12.0;
const ITEM: f32 = 16.0;

/// O bucată de pagină. Un paragraf se poate rupe între pagini doar între rânduri.
struct Piece {
    /// Spațiul de deasupra; dispare la începutul unei pagini.
    gap: f32,
    left: f32,
    height: f32,
    quote: u8,
    what: What,
}

enum What {
    /// Textul și de la ce înălțime din el începe rândul acesta.
    Line(pango::Layout, f32),
    /// Un semn de listă, pe același rând cu textul care urmează.
    Marker(pango::Layout),
    Picture(gdk::Texture, f32),
    Rule,
}

/// Un text simplu, ca blocuri.
pub fn plain(content: &str) -> Vec<Block> {
    text::displayable(content)
        .split("\n\n")
        .map(|part| part.trim_matches('\n'))
        .filter(|part| !part.trim().is_empty())
        .map(|part| Block::Text(Text { kind: Kind::Paragraph, quote: 0, spans: vec![Span { text: part.to_owned(), style: Default::default() }] }))
        .collect()
}

/// Pe care pagină stă fiecare bucată și la ce înălțime. O bucată înseamnă: spațiul de deasupra,
/// cât loc îi trebuie și cu cât coboară ce urmează (semnul unei liste stă lângă rândul lui).
fn paginate(sizes: &[(f32, f32, f32)], page: f32) -> Vec<(usize, f32)> {
    let (mut at, mut number) = (0.0, 0);
    sizes
        .iter()
        .map(|(gap, height, down)| {
            let top = if at == 0.0 { 0.0 } else { at + gap };
            // Ce e mai înalt decât pagina nu are unde să încapă mai bine.
            let top = if top > 0.0 && top + height > page + 0.01 {
                number += 1;
                0.0
            } else {
                top
            };
            at = top + down;
            (number, top)
        })
        .collect()
}

struct Setter<'a> {
    context: &'a gtk::PrintContext,
    fonts: Option<pango::FontMap>,
    width: f32,
    pieces: Vec<Piece>,
}

impl Setter<'_> {
    fn layout(&self, content: &str, size: f64, width: f32) -> pango::Layout {
        let layout = self.context.create_pango_layout();
        if let Some(fonts) = &self.fonts {
            layout.context().set_font_map(Some(fonts));
        }
        let mut font = pango::FontDescription::from_string("Inter Variable, Inter, sans-serif");
        font.set_size((size * f64::from(pango::SCALE)) as i32);
        layout.set_font_description(Some(&font));
        layout.set_width((width.max(40.0) * pango::SCALE as f32) as i32);
        layout.set_wrap(pango::WrapMode::WordChar);
        layout.set_line_spacing(1.25);
        layout.set_text(content);
        layout
    }

    fn put(&mut self, layout: &pango::Layout, gap: f32, left: f32, quote: u8) {
        let mut lines = layout.iter();
        let scale = pango::SCALE as f32;
        let mut first = true;
        loop {
            let (top, bottom) = lines.line_yrange();
            self.pieces.push(Piece {
                gap: if first { gap } else { 0.0 },
                left,
                height: (bottom - top) as f32 / scale,
                quote,
                what: What::Line(layout.clone(), top as f32 / scale),
            });
            first = false;
            if !lines.next_line() {
                break;
            }
        }
    }

    fn block(&mut self, block: &Block, pictures: &HashMap<String, gdk::Texture>) {
        match block {
            Block::Text(t) => self.text(t),
            Block::Rule => self.pieces.push(Piece { gap: 10.0, left: 0.0, height: 1.0, quote: 0, what: What::Rule }),
            Block::Image { source: Source::Cid(id), alt } => match pictures.iter().find(|(known, _)| rich_view::same_id(known, id)) {
                Some((_, texture)) => {
                    // Un pixel de pe ecran are trei sferturi de punct.
                    let (w, h) = (texture.width() as f32 * 0.75, texture.height() as f32 * 0.75);
                    let most = self.context.height() as f32 - 2.0 * MARGIN as f32 - FOOT as f32;
                    let fit = (self.width / w).min(most / h).min(1.0);
                    self.pieces.push(Piece { gap: 8.0, left: 0.0, height: h * fit, quote: 0, what: What::Picture(texture.clone(), w * fit) });
                }
                None => self.described(alt),
            },
            Block::Image { alt, .. } => self.described(alt),
        }
    }

    fn described(&mut self, alt: &str) {
        if !alt.trim().is_empty() {
            let layout = self.layout(&format!("[{}]", alt.trim()), 9.0, self.width);
            self.put(&layout, 8.0, 0.0, 0);
        }
    }

    fn text(&mut self, t: &Text) {
        let quote = t.quote.min(6);
        let mut left = f32::from(quote) * QUOTE;
        let (mut size, mut gap) = (10.5, 7.0);
        match &t.kind {
            Kind::Heading(level) => (size, gap) = ([17.0, 14.5, 12.5][usize::from((*level).clamp(1, 3)) - 1], 12.0),
            Kind::Item { depth, marker } => {
                left += f32::from((*depth).min(8)) * ITEM;
                gap = 3.0;
                if !marker.is_empty() {
                    let sign = self.layout(marker, size, ITEM * 3.0);
                    sign.set_alignment(pango::Alignment::Right);
                    self.pieces.push(Piece { gap, left: left - ITEM * 3.0 - 5.0, height: 0.0, quote, what: What::Marker(sign) });
                    gap = 0.0;
                }
            }
            Kind::Pre | Kind::Paragraph => {}
        }
        let mut content = String::new();
        let attributes = pango::AttrList::new();
        for span in &t.spans {
            let start = content.len() as u32;
            content.extend(span.text.chars().filter(|c| *c != '\0'));
            let add = |mut a: pango::Attribute| {
                a.set_start_index(start);
                a.set_end_index(content.len() as u32);
                attributes.insert(a);
            };
            if span.style.bold { add(pango::AttrInt::new_weight(pango::Weight::Bold).into()) }
            if span.style.italic { add(pango::AttrInt::new_style(pango::Style::Italic).into()) }
            if span.style.underline || span.style.link.is_some() { add(pango::AttrInt::new_underline(pango::Underline::Single).into()) }
            if span.style.strike { add(pango::AttrInt::new_strikethrough(true).into()) }
            if span.style.code || t.kind == Kind::Pre { add(pango::AttrString::new_family("monospace").into()) }
        }
        if matches!(t.kind, Kind::Heading(_)) {
            attributes.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
        }
        let layout = self.layout(&content, size, self.width - left);
        layout.set_attributes(Some(&attributes));
        self.put(&layout, gap, left, quote);
    }

    fn head(&mut self, letter: &Letter) {
        let title = self.layout(&letter.subject, 16.0, self.width);
        let bold = pango::AttrList::new();
        bold.insert(pango::AttrInt::new_weight(pango::Weight::Bold));
        title.set_attributes(Some(&bold));
        self.put(&title, 0.0, 0.0, 0);
        for (i, (name, value)) in letter.lines.iter().filter(|(_, v)| !v.is_empty()).enumerate() {
            let name = self.layout(name, 9.0, 80.0);
            let gap = if i == 0 { 8.0 } else { 2.0 };
            self.pieces.push(Piece { gap, left: 0.0, height: 0.0, quote: 0, what: What::Marker(name) });
            let value = self.layout(value, 9.0, self.width - 64.0);
            self.put(&value, 0.0, 64.0, 0);
        }
        self.pieces.push(Piece { gap: 8.0, left: 0.0, height: 1.0, quote: 0, what: What::Rule });
    }
}

const INK: gdk::RGBA = gdk::RGBA::BLACK;
const QUIET: gdk::RGBA = gdk::RGBA::new(0.62, 0.62, 0.65, 1.0);

/// O pagină desenată ca nod GSK, care ajunge în PDF cu literele ca text.
fn page_node(pieces: &[Piece], places: &[(usize, f32)], number: usize, width: f32) -> Option<gsk::RenderNode> {
    let snapshot = gtk::Snapshot::new();
    let margin = MARGIN as f32;
    for (piece, (_, top)) in pieces.iter().zip(places).filter(|(_, (page, _))| *page == number) {
        let y = margin + top;
        for level in 0..piece.quote {
            let bar = graphene::Rect::new(margin + f32::from(level) * QUOTE, y, 1.5, piece.height);
            snapshot.append_color(&QUIET, &bar);
        }
        let x = margin + piece.left;
        snapshot.save();
        match &piece.what {
            What::Line(layout, from) => {
                // Doar rândul acesta din paragraf; literele pot ieși puțin din el.
                snapshot.push_clip(&graphene::Rect::new(0.0, y, width, piece.height));
                snapshot.translate(&graphene::Point::new(x, y - from));
                snapshot.append_layout(layout, &INK);
                snapshot.pop();
            }
            What::Marker(layout) => {
                snapshot.translate(&graphene::Point::new(x, y));
                snapshot.append_layout(layout, &INK);
            }
            What::Picture(texture, w) => {
                snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Trilinear, &graphene::Rect::new(x, y, *w, piece.height));
            }
            What::Rule => snapshot.append_color(&QUIET, &graphene::Rect::new(x, y, width - 2.0 * margin, 0.75)),
        }
        snapshot.restore();
    }
    snapshot.to_node()
}

/// `fonts`: fonturile aplicației; tipărirea pornește altfel doar cu cele ale sistemului.
pub fn operation(letter: Letter, fonts: Option<pango::FontMap>) -> gtk::PrintOperation {
    let operation = gtk::PrintOperation::new();
    operation.set_job_name(&letter.subject);
    operation.set_unit(gtk::Unit::Points);
    // Marginile sunt ale noastre, altfel s-ar aduna cu cele ale imprimantei.
    operation.set_use_full_page(true);
    operation.set_embed_page_setup(true);
    type Set = (Vec<Piece>, Vec<(usize, f32)>);
    let set: Rc<RefCell<Set>> = Rc::default();
    operation.connect_begin_print(glib::clone!(#[strong] set, move |operation, context| {
        let mut setter = Setter { context, fonts: fonts.clone(), width: (context.width() - 2.0 * MARGIN) as f32, pieces: Vec::new() };
        setter.head(&letter);
        let pictures: HashMap<String, gdk::Texture> = letter
            .images
            .iter()
            .filter_map(|(id, _, bytes)| Some((id.clone(), rich_view::decode(&glib::Bytes::from(bytes), 1600)?)))
            .collect();
        for block in &letter.body {
            setter.block(block, &pictures);
        }
        if !letter.note.is_empty() {
            let note = setter.layout(&letter.note, 8.5, setter.width);
            setter.put(&note, 16.0, 0.0, 0);
        }
        let pieces = setter.pieces;
        let sizes: Vec<(f32, f32, f32)> = (0..pieces.len())
            .map(|i| match pieces[i].what {
                What::Marker(_) => (pieces[i].gap, pieces.get(i + 1).map_or(0.0, |next| next.height), 0.0),
                _ => (pieces[i].gap, pieces[i].height, pieces[i].height),
            })
            .collect();
        let places = paginate(&sizes, (context.height() - 2.0 * MARGIN - FOOT) as f32);
        operation.set_n_pages(places.last().map_or(1, |(page, _)| page + 1) as i32);
        set.replace((pieces, places));
    }));
    operation.connect_draw_page(move |operation, context, number| {
        let (pieces, places) = &*set.borrow();
        let cairo = context.cairo_context();
        if let Some(node) = page_node(pieces, places, number as usize, context.width() as f32) {
            node.draw(&cairo);
        }
        let pages = operation.n_pages_to_print();
        if pages > 1 {
            cairo.set_source_rgb(0.4, 0.4, 0.42);
            cairo.select_font_face("sans-serif", gtk::cairo::FontSlant::Normal, gtk::cairo::FontWeight::Normal);
            cairo.set_font_size(8.5);
            let foot = format!("{} / {pages}", number + 1);
            let wide = cairo.text_extents(&foot).map_or(0.0, |e| e.width());
            cairo.move_to((context.width() - wide) / 2.0, context.height() - MARGIN / 2.0 - 4.0);
            let _ = cairo.show_text(&foot);
        }
    });
    operation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_move_whole_to_the_next_page() {
        let line = |gap, height| (gap, height, height);
        let page = paginate(&[line(0.0, 40.0), line(10.0, 40.0), line(10.0, 40.0), line(5.0, 30.0)], 100.0);
        // Spațiul de deasupra nu se mai păstrează la începutul paginii.
        assert_eq!(page, [(0, 0.0), (0, 50.0), (1, 0.0), (1, 45.0)]);
        // O poză cât pagina, sau mai mare, primește pagina ei și nu lasă una goală.
        assert_eq!(paginate(&[line(0.0, 300.0), line(8.0, 10.0)], 100.0), [(0, 0.0), (1, 0.0)]);
        // Semnul listei trece pe pagina următoare odată cu rândul lui.
        assert_eq!(paginate(&[line(0.0, 90.0), (3.0, 20.0, 0.0), line(0.0, 20.0), line(3.0, 20.0)], 100.0), [(0, 0.0), (1, 0.0), (1, 0.0), (1, 23.0)]);
        assert!(paginate(&[], 100.0).is_empty());
    }

    #[test]
    fn plain_text_keeps_its_paragraphs() {
        let blocks = plain("Bună,\nce faci?\n\n\n\nAna\0\n");
        let words: Vec<&str> = blocks.iter().map(|b| match b { Block::Text(t) => t.spans[0].text.as_str(), _ => "" }).collect();
        assert_eq!(words, ["Bună,\nce faci?", "Ana"]);
    }
}
