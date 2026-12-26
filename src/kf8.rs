//! Rebuilds the original files of a KF8 (AZW3) book.
//!
//! KF8 text is one long stream. The FDST table cuts it into "flows": flow 0
//! is all of the XHTML, the others are stylesheets and SVG images. Within
//! flow 0, each source file is a skeleton followed by the fragments that were
//! cut out of it, which are put back at their recorded positions. Links are
//! written as `kindle:pos:fid:FRAGMENT:off:OFFSET`, images and fonts as
//! `kindle:embed:NUMBER` and other flows as `kindle:flow:NUMBER`, all with
//! base 32 numbers.

use crate::epub::{sniff_image, Asset, Doc, Landmark, Page, TocItem};
use crate::mobi::{be32, decode_text, Book, Result};
use crate::xhtml::{self, Links, Sanitizer};
use crate::{css, index, inflate};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Largest embedded font that will be unpacked.
const MAX_FONT: usize = 64 << 20;
/// Deepest level of nesting kept in the table of contents.
const MAX_TOC_DEPTH: usize = 8;
/// How many tags to look back through for a link target's element.
const MAX_LOOKBACK: usize = 1000;

struct Part {
    /// Range of positions this file covers in flow 0.
    start: usize,
    end: usize,
    text: Vec<u8>,
}

pub enum Flow {
    Css(String),
    /// An SVG image that can stand as its own file.
    SvgFile(String),
    /// An SVG image that embeds other images, which only works inline.
    SvgInline(String),
}

/// Resolves references to images, fonts and flows, and records their use.
pub struct Refs<'a> {
    book: &'a Book,
    pub flows: Vec<Flow>,
    used: RefCell<BTreeSet<usize>>,
    used_svg: RefCell<BTreeSet<usize>>,
    /// File extensions of the fonts seen so far; None if unreadable.
    fonts: RefCell<HashMap<usize, Option<&'static str>>>,
}

pub fn part_file(i: usize) -> String {
    crate::html::chapter_file(i)
}

/// Read a base 32 number (digits 0-9, A-V) and return what follows it.
fn base32(s: &[u8]) -> Option<(usize, &[u8])> {
    let n = s.iter().take_while(|&&c| (c as char).is_digit(32)).count();
    if n == 0 || n > 12 {
        return None;
    }
    let v = s[..n].iter().fold(0usize, |v, &c| v * 32 + (c as char).to_digit(32).unwrap() as usize);
    Some((v, &s[n..]))
}

pub fn embed_number(url: &str) -> Option<usize> {
    base32(url.trim().strip_prefix("kindle:embed:")?.as_bytes()).map(|(n, _)| n)
}

pub fn flow_number(url: &str) -> Option<usize> {
    base32(url.trim().strip_prefix("kindle:flow:")?.as_bytes()).map(|(n, _)| n)
}

/// Parse `kindle:pos:fid:XXXX:off:YYYYYYYYYY` into its two numbers.
pub fn position_link(url: &[u8]) -> Option<(usize, usize)> {
    let (fid, rest) = base32(url.strip_prefix(b"kindle:pos:fid:")?)?;
    let (off, _) = base32(rest.strip_prefix(b":off:")?)?;
    Some((fid, off))
}

impl<'a> Refs<'a> {
    pub fn new(book: &'a Book, flows: Vec<Flow>) -> Self {
        Refs { book, flows, used: RefCell::default(), used_svg: RefCell::default(), fonts: RefCell::default() }
    }

    /// Path of image resource `n` relative to the text directory.
    pub fn image(&self, n: usize) -> Option<String> {
        let (ext, _) = sniff_image(self.book.resource(n)?)?;
        self.used.borrow_mut().insert(n);
        Some(format!("../images/image{n:05}.{ext}"))
    }

    fn font(&self, n: usize) -> Option<String> {
        let rec = self.book.resource(n)?;
        let ext = (*self.fonts.borrow_mut().entry(n).or_insert_with(|| read_font(rec).map(|f| f.1)))?;
        self.used.borrow_mut().insert(n);
        Some(format!("../fonts/font{n:05}.{ext}"))
    }

    pub fn stylesheet(&self, n: usize) -> Option<String> {
        matches!(self.flows.get(n)?, Flow::Css(_)).then(|| format!("../styles/style{n:04}.css"))
    }

    pub fn svg_file(&self, n: usize) -> Option<String> {
        matches!(self.flows.get(n)?, Flow::SvgFile(_)).then(|| {
            self.used_svg.borrow_mut().insert(n);
            format!("../images/svg{n:04}.svg")
        })
    }

    pub fn rewrite_css(&self, source: &str) -> String {
        css::rewrite(source, &|url| {
            let found = if let Some(n) = embed_number(url) {
                self.image(n).or_else(|| self.font(n))
            } else if let Some(n) = flow_number(url) {
                self.stylesheet(n).or_else(|| self.svg_file(n))
            } else if url.starts_with('#') || url.starts_with("data:") {
                return css::Target::Keep;
            } else {
                None
            };
            found.map_or(css::Target::Missing, css::Target::File)
        })
    }
}

/// Unpack a FONT record: the data, file extension and media type.
fn read_font(rec: &[u8]) -> Option<(Vec<u8>, &'static str, &'static str)> {
    if !rec.starts_with(b"FONT") {
        return None;
    }
    let field = |off| be32(rec, off).ok().map(|v| v as usize);
    let (size, flags, start) = (field(4)?, field(8)?, field(12)?);
    let mut data = rec.get(start..)?.to_vec();
    if flags & 2 != 0 {
        // The first 1040 bytes are XORed with a key stored alongside.
        let (key_len, key_start) = (field(16)?, field(20)?);
        let key = rec.get(key_start..key_start + key_len)?;
        for (b, k) in data.iter_mut().take(1040).zip(key.iter().cycle()) {
            *b ^= k;
        }
    }
    if flags & 1 != 0 {
        data = inflate::zlib(&data, size.min(MAX_FONT))?;
    }
    let (ext, media_type) = match data.get(..4)? {
        [0, 1, 0, 0] | b"true" => ("ttf", "font/ttf"),
        b"OTTO" => ("otf", "font/otf"),
        b"wOFF" => ("woff", "font/woff"),
        b"wOF2" => ("woff2", "font/woff2"),
        _ => return None,
    };
    Some((data, ext, media_type))
}

pub fn convert(book: &Book) -> Result<Doc> {
    let header = book.kf8.as_ref().ok_or("not a KF8 book")?;
    let raw_flows = split_flows(book, header.fdst)?;
    let text = raw_flows.first().copied().unwrap_or(&[]);
    let (parts, fragments) = build_parts(book, text)?;

    // Every place that something links to, by fragment number and offset.
    let mut wanted: BTreeSet<(usize, usize)> = BTreeSet::new();
    for d in parts.iter().map(|p| p.text.as_slice()).chain(raw_flows.iter().skip(1).copied()) {
        find_links(d, &mut wanted);
    }
    let toc = header.ncx.map_or_else(Vec::new, |rec| read_toc(book, rec).unwrap_or_default());
    let guide = header.guide.map_or_else(Vec::new, |rec| read_guide(book, rec).unwrap_or_default());
    wanted.extend(toc.iter().filter_map(|t| match t.target {
        Target::Fragment(fid, off) => Some((fid, off)),
        Target::Position(_) => None,
    }));
    wanted.extend(guide.iter().map(|g| (g.fid, g.off)));

    // Number the elements they point at, so they can be given ids.
    let mut marks: Vec<BTreeMap<usize, usize>> = vec![BTreeMap::new(); parts.len()];
    let mut count = 0;
    let mut mark = |pos: usize| -> Option<(usize, Option<usize>)> {
        let i = parts.partition_point(|p| p.end <= pos);
        let part = parts.get(i).filter(|p| pos >= p.start)?;
        let n = target_tag(&part.text, pos - part.start).map(|at| {
            *marks[i].entry(at).or_insert_with(|| {
                count += 1;
                count
            })
        });
        Some((i, n))
    };
    let mut links: Links = HashMap::new();
    for (fid, off) in wanted {
        if let Some(found) = fragments.get(fid).and_then(|&start| mark(start.checked_add(off)?)) {
            links.insert((fid, off), found);
        }
    }
    let toc_targets: Vec<_> = toc
        .iter()
        .map(|t| match t.target {
            Target::Fragment(fid, off) => links.get(&(fid, off)).copied(),
            Target::Position(pos) => mark(pos),
        })
        .collect();

    let flows = raw_flows
        .iter()
        .enumerate()
        .map(|(i, d)| if i == 0 { Flow::Css(String::new()) } else { classify_flow(&decode_text(d, book.utf8)) })
        .collect();
    let refs = Refs::new(book, flows);

    let mut sanitized = Vec::with_capacity(parts.len());
    let mut anchors: HashMap<usize, String> = HashMap::new();
    for (part, marks) in parts.iter().zip(&marks) {
        let source = decode_text(&xhtml::insert_marks(&part.text, marks), book.utf8);
        let page = Sanitizer::new(&refs).page(&source);
        for (n, id) in &page.anchors {
            anchors.entry(*n).or_insert_with(|| id.clone());
        }
        sanitized.push(page);
    }

    let href = |(part, n): (usize, Option<usize>)| {
        let file = part_file(part);
        match n.and_then(|n| anchors.get(&n)) {
            Some(id) => format!("{file}#{}", xhtml::encode_fragment(id)),
            None => file,
        }
    };

    let mut toc_items: Vec<TocItem> = toc
        .iter()
        .zip(toc_targets)
        .filter_map(|(t, target)| Some(TocItem { title: t.title.clone(), href: href(target?), depth: t.depth }))
        .collect();
    if toc_items.is_empty() {
        toc_items = sanitized
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some(TocItem { title: p.heading.clone()?, href: part_file(i), depth: 0 }))
            .collect();
    }
    let landmarks = guide
        .iter()
        .filter_map(|g| Some(Landmark { kind: g.kind, title: g.title.clone(), href: href(*links.get(&(g.fid, g.off))?) }))
        .collect();

    let cover = book.cover_offset.map(|o| o + 1).filter(|&n| refs.image(n).is_some());
    // Some books keep their cover page; don't add a second one.
    let has_cover_page = cover
        .and_then(|n| refs.image(n))
        .is_some_and(|src| sanitized.first().is_some_and(|p| p.body.contains(&format!("\"{src}\""))));

    let mut pages = Vec::with_capacity(sanitized.len());
    for (i, page) in sanitized.into_iter().enumerate() {
        let mut head = page.head;
        if book.fixed_layout && page.viewport.is_none() {
            if let Some((w, h)) = book.resolution {
                head.push_str(&format!("<meta name=\"viewport\" content=\"width={w}, height={h}\"/>\n"));
            }
        }
        if let Some(v) = &page.viewport {
            head.push_str(&format!("<meta name=\"viewport\" content=\"{}\"/>\n", crate::html::escape(v)));
        }
        pages.push(Page {
            title: page.title,
            head,
            html_attrs: page.html_attrs,
            body_attrs: page.body_attrs,
            body: page.body.resolve(i, &links, &anchors),
            svg: page.svg,
            mathml: page.mathml,
        });
    }

    // Stylesheets and SVG files. These may refer to further images, so the
    // list of used resources is only complete afterwards.
    let mut assets = Vec::new();
    for (n, flow) in refs.flows.iter().enumerate().skip(1) {
        if let Flow::Css(source) = flow {
            assets.push(Asset {
                id: format!("style{n:04}"),
                path: format!("styles/style{n:04}.css"),
                media_type: "text/css",
                data: refs.rewrite_css(source).into_bytes(),
            });
        }
    }
    let used_svg = refs.used_svg.borrow().clone();
    for n in used_svg {
        if let Flow::SvgFile(source) = &refs.flows[n] {
            assets.push(Asset {
                id: format!("svg{n:04}"),
                path: format!("images/svg{n:04}.svg"),
                media_type: "image/svg+xml",
                data: Sanitizer::new(&refs).svg_file(source).into_bytes(),
            });
        }
    }
    let mut cover_id = None;
    for &n in refs.used.borrow().iter() {
        let rec = book.resource(n).unwrap_or(&[]);
        if let Some((ext, media_type)) = sniff_image(rec) {
            let id = format!("img{n:05}");
            if cover == Some(n) {
                cover_id = Some(id.clone());
            }
            assets.push(Asset { id, path: format!("images/image{n:05}.{ext}"), media_type, data: rec.to_vec() });
        } else if let Some((data, ext, media_type)) = read_font(rec) {
            let path = format!("fonts/font{n:05}.{ext}");
            assets.push(Asset { id: format!("font{n:05}"), path, media_type, data });
        }
    }

    Ok(Doc { pages, toc: toc_items, landmarks, assets, cover: cover_id, has_cover_page })
}

fn split_flows(book: &Book, fdst: Option<usize>) -> Result<Vec<&[u8]>> {
    let Some(rec) = fdst.and_then(|i| book.record(i)).filter(|r| r.starts_with(b"FDST")) else {
        return Ok(vec![&book.text]);
    };
    let (at, count) = (be32(rec, 4)? as usize, be32(rec, 8)? as usize);
    let mut flows = Vec::new();
    for i in 0..count {
        let start = be32(rec, at + i * 8)? as usize;
        let end = be32(rec, at + i * 8 + 4)? as usize;
        let end = end.min(book.text.len());
        flows.push(&book.text[start.min(end)..end]);
    }
    Ok(flows)
}

/// Reassemble the source files. Also returns each fragment's position.
fn build_parts(book: &Book, text: &[u8]) -> Result<(Vec<Part>, Vec<usize>)> {
    let header = book.kf8.as_ref().ok_or("not a KF8 book")?;
    let mut fragments = Vec::new(); // (insert position, length)
    if let Some(rec) = header.fragments {
        for e in index::read(book, rec)?.entries {
            let name = std::str::from_utf8(&e.ident).unwrap_or("");
            let pos: usize = name.trim().parse().map_err(|_| "corrupt KF8 fragment table")?;
            fragments.push((pos, e.get(6, 1).ok_or("corrupt KF8 fragment table")?));
        }
    }
    let mut parts = Vec::new();
    if let Some(rec) = header.skeletons {
        let mut next = fragments.iter();
        for e in index::read(book, rec)?.entries {
            let field = |tag, i| e.get(tag, i).ok_or("corrupt KF8 skeleton table");
            let (count, start, len) = (field(1, 0)?, field(6, 0)?, field(6, 1)?);
            let mut pos = start + len;
            let mut out = text.get(start..pos).ok_or("KF8 skeleton out of range")?.to_vec();
            for &(insert, len) in next.by_ref().take(count) {
                let piece = text.get(pos..pos + len).ok_or("KF8 fragment out of range")?;
                pos += len;
                let mut at = insert.saturating_sub(start).min(out.len());
                // Some books have positions that fall inside a tag.
                let open = out[..at].iter().rposition(|&b| b == b'<' || b == b'>');
                if open.is_some_and(|i| out[i] == b'<') {
                    at = out[at..].iter().position(|&b| b == b'>').map_or(at, |p| at + p + 1);
                }
                out.splice(at..at, piece.iter().copied());
            }
            parts.push(Part { start, end: pos, text: out });
        }
    }
    if parts.is_empty() {
        parts.push(Part { start: 0, end: text.len(), text: text.to_vec() });
    }
    Ok((parts, fragments.into_iter().map(|(pos, _)| pos).collect()))
}

fn find_links(d: &[u8], found: &mut BTreeSet<(usize, usize)>) {
    let needle = b"kindle:pos:fid:";
    let mut i = 0;
    while let Some(p) = d[i..].iter().position(|&b| b == b'k') {
        i += p;
        if d[i..].starts_with(needle) {
            found.extend(position_link(&d[i..]));
        }
        i += 1;
    }
}

/// Find the element that a position refers to: the tag it falls on, or else
/// the closest one before it. None means the start of the file.
fn target_tag(d: &[u8], pos: usize) -> Option<usize> {
    let opens = |i: usize| d.get(i) == Some(&b'<') && d.get(i + 1).is_some_and(u8::is_ascii_alphabetic);
    let mut pos = pos.min(d.len());
    let blank = d[pos..].iter().take_while(|b| b.is_ascii_whitespace()).count();
    if opens(pos + blank) {
        pos += blank;
    }
    let mut end = (pos + 1).min(d.len());
    for _ in 0..MAX_LOOKBACK {
        let lt = d[..end].iter().rposition(|&b| b == b'<')?;
        if opens(lt) {
            let len = d[lt + 1..].iter().take_while(|b| b.is_ascii_alphanumeric()).count();
            let name = d[lt + 1..lt + 1 + len].to_ascii_lowercase();
            if matches!(name.as_slice(), b"body" | b"head" | b"html") {
                return None;
            }
            return Some(lt);
        }
        end = lt;
    }
    None
}

fn classify_flow(source: &str) -> Flow {
    let Some(at) = source.find("<svg").or_else(|| source.find("<svg:svg")) else {
        return Flow::Css(source.replace("<![CDATA[", "").replace("]]>", ""));
    };
    let svg = source[at..].to_string();
    if svg.contains("<image") || svg.contains("<svg:image") || svg.contains("kindle:pos:") {
        Flow::SvgInline(svg)
    } else {
        Flow::SvgFile(svg)
    }
}

enum Target {
    /// Fragment number and offset into it.
    Fragment(usize, usize),
    /// Position in flow 0.
    Position(usize),
}

struct TocEntry {
    title: String,
    target: Target,
    depth: usize,
}

/// Read the table of contents, in reading order.
fn read_toc(book: &Book, rec: usize) -> Result<Vec<TocEntry>> {
    let index = index::read(book, rec)?;
    let n = index.entries.len();
    // Entries are stored level by level, each naming its parent.
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut stack = Vec::new();
    for (i, e) in index.entries.iter().enumerate() {
        match e.get(21, 0).filter(|&p| p < i) {
            Some(parent) => children[parent].push(i),
            None => stack.push((i, 0)),
        }
    }
    stack.reverse();
    let mut out = Vec::new();
    while let Some((i, depth)) = stack.pop() {
        let e = &index.entries[i];
        let target = match (e.get(6, 0), e.get(6, 1), e.get(1, 0)) {
            (Some(fid), Some(off), _) => Some(Target::Fragment(fid, off)),
            (_, _, Some(pos)) => Some(Target::Position(pos)),
            _ => None,
        };
        let title = e.get(3, 0).and_then(|o| index.string(o)).map(|s| label(s, book.utf8)).unwrap_or_default();
        if let (Some(target), false) = (target, title.is_empty()) {
            out.push(TocEntry { title, target, depth });
        }
        let below = (depth + 1).min(MAX_TOC_DEPTH);
        stack.extend(children[i].iter().rev().map(|&c| (c, below)));
    }
    Ok(out)
}

struct GuideEntry {
    kind: &'static str,
    title: String,
    fid: usize,
    off: usize,
}

fn read_guide(book: &Book, rec: usize) -> Result<Vec<GuideEntry>> {
    let index = index::read(book, rec)?;
    let mut out: Vec<GuideEntry> = Vec::new();
    for e in &index.entries {
        let (kind, default) = match e.ident.to_ascii_lowercase().as_slice() {
            b"cover" => ("cover", "Cover"),
            b"toc" => ("toc", "Table of Contents"),
            b"text" | b"start" => ("bodymatter", "Start of Content"),
            b"title-page" => ("titlepage", "Title Page"),
            b"copyright-page" => ("copyright-page", "Copyright"),
            b"glossary" => ("glossary", "Glossary"),
            b"bibliography" => ("bibliography", "Bibliography"),
            b"index" => ("index", "Index"),
            _ => continue,
        };
        let (Some(fid), Some(off)) = (e.get(6, 0), e.get(6, 1)) else { continue };
        if out.iter().any(|g| g.kind == kind) {
            continue;
        }
        let title = e.get(1, 0).and_then(|o| index.string(o)).map(|s| label(s, book.utf8)).unwrap_or_default();
        out.push(GuideEntry { kind, title: if title.is_empty() { default.into() } else { title }, fid, off });
    }
    Ok(out)
}

fn label(raw: &[u8], utf8: bool) -> String {
    let s = crate::html::decode_entities(&decode_text(raw, utf8));
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kindle_urls() {
        assert_eq!(embed_number("kindle:embed:001V?mime=image/jpeg"), Some(63));
        assert_eq!(flow_number("kindle:flow:0002?mime=text/css"), Some(2));
        assert_eq!(position_link(b"kindle:pos:fid:0010:off:000000000A\""), Some((32, 10)));
        assert_eq!(embed_number("kindle:embed:"), None);
        assert_eq!(embed_number("kindle:embed:VVVVVVVVVVVVVVVVVVVV"), None);
    }

    #[test]
    fn finds_the_element_at_a_position() {
        let d = b"<body><p>one</p>\n<h1 id=\"x\">two</h1> text</body>";
        let h1 = Some(17);
        assert_eq!(target_tag(d, 0), None);
        assert_eq!(target_tag(d, 9), Some(6)); // in the paragraph's text
        assert_eq!(target_tag(d, 16), h1); // whitespace just before
        assert_eq!(target_tag(d, 17), h1);
        assert_eq!(target_tag(d, 20), h1); // inside the tag
        assert_eq!(target_tag(d, 9999), h1);
    }
}
