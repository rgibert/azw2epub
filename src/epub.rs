//! Assembles an EPUB 3 package (with an EPUB 2 NCX for older readers).

use crate::html::{chapter_file, escape, Output};
use crate::mobi::Book;
use crate::zip::ZipWriter;
use std::collections::HashMap;

/// A converted book, ready to be packaged. Paths are relative to `OEBPS/`,
/// except that links in `toc` and `landmarks` are relative to `OEBPS/text/`.
pub struct Doc {
    pub pages: Vec<Page>,
    pub toc: Vec<TocItem>,
    pub landmarks: Vec<Landmark>,
    /// Images, fonts and stylesheets.
    pub assets: Vec<Asset>,
    /// Id of the cover image in `assets`.
    pub cover: Option<String>,
    /// Whether the first page already shows the cover.
    pub has_cover_page: bool,
}

/// One content document. The `*_attrs` are preformatted, each with a leading
/// space.
#[derive(Default)]
pub struct Page {
    pub title: Option<String>,
    pub head: String,
    pub html_attrs: String,
    pub body_attrs: String,
    pub body: String,
    pub svg: bool,
    pub mathml: bool,
}

pub struct TocItem {
    pub title: String,
    pub href: String,
    pub depth: usize,
}

pub struct Landmark {
    /// `epub:type` value.
    pub kind: &'static str,
    pub title: String,
    pub href: String,
}

pub struct Asset {
    pub id: String,
    pub path: String,
    pub media_type: &'static str,
    pub data: Vec<u8>,
}

/// Identify an image record by its magic bytes.
pub fn sniff_image(d: &[u8]) -> Option<(&'static str, &'static str)> {
    if d.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("jpg", "image/jpeg"))
    } else if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("png", "image/png"))
    } else if d.starts_with(b"GIF87a") || d.starts_with(b"GIF89a") {
        Some(("gif", "image/gif"))
    } else if d.starts_with(b"RIFF") && d.get(8..12) == Some(b"WEBP") {
        Some(("webp", "image/webp"))
    } else {
        None
    }
}

const DEFAULT_CSS: &str = "body { margin: 0 2%; }
p { margin: 0 0 0.4em 0; }
img { max-width: 100%; height: auto; }
";
const COVER_CSS: &str = "body { margin: 0; text-align: center; }
img { max-width: 100%; max-height: 98vh; }
";

/// File names of a MOBI 6 book's images by recindex, for [`crate::html`].
pub fn image_names(book: &Book) -> HashMap<usize, String> {
    (1..=book.resources.len())
        .filter_map(|n| Some((n, format!("image{n:05}.{}", sniff_image(book.resource(n)?)?.0))))
        .collect()
}

/// Wrap up a converted MOBI 6 or PalmDOC book.
pub fn from_mobi6(book: &Book, conv: Output) -> Doc {
    let cover = book.cover_offset.map(|o| o + 1).filter(|&n| book.resource(n).and_then(sniff_image).is_some());
    let mut used = conv.used_images;
    used.extend(cover);
    let id = |n: usize| format!("img{n:05}");
    let mut assets = vec![Asset {
        id: "css".into(),
        path: "style.css".into(),
        media_type: "text/css",
        data: DEFAULT_CSS.into(),
    }];
    for n in used {
        let Some(data) = book.resource(n) else { continue };
        if let Some((ext, media_type)) = sniff_image(data) {
            assets.push(Asset { id: id(n), path: format!("images/image{n:05}.{ext}"), media_type, data: data.to_vec() });
        }
    }
    let pages = conv
        .chapters
        .into_iter()
        .map(|body| Page {
            head: "<link rel=\"stylesheet\" type=\"text/css\" href=\"../style.css\"/>\n".into(),
            body,
            ..Page::default()
        })
        .collect();
    let toc = conv
        .toc
        .into_iter()
        .map(|t| TocItem { title: t.title, href: format!("{}#{}", chapter_file(t.file), t.id), depth: 0 })
        .collect();
    Doc { pages, toc, landmarks: Vec::new(), assets, cover: cover.map(id), has_cover_page: false }
}

pub fn build(book: &Book, doc: &Doc) -> Result<Vec<u8>, String> {
    // The most entries a plain ZIP file can hold, less the fixed ones.
    if doc.pages.len() + doc.assets.len() > 65_000 {
        return Err("book has too many files to fit in an EPUB".into());
    }
    let (now_iso, dos_time, dos_date) = now();
    let mut zip = ZipWriter::new(dos_time, dos_date);
    zip.add("mimetype", b"application/epub+zip", false);
    zip.add(
        "META-INF/container.xml",
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>
"#,
        true,
    );

    let lang = book
        .language
        .as_deref()
        .map(|l| l.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "en".to_string());
    let title = if book.title.trim().is_empty() { "Untitled".to_string() } else { book.title.trim().to_string() };

    let mut manifest = String::new();
    let mut spine = String::new();
    manifest.push_str(
        r#"    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
"#,
    );

    let cover = doc.cover.as_ref().and_then(|id| doc.assets.iter().find(|a| a.id == *id));
    if let Some(img) = cover.filter(|_| !doc.has_cover_page) {
        let mut head = format!("<style type=\"text/css\">\n{COVER_CSS}</style>\n");
        if let Some((w, h)) = book.resolution.filter(|_| book.fixed_layout) {
            head.push_str(&format!("<meta name=\"viewport\" content=\"width={w}, height={h}\"/>\n"));
        }
        let body = format!("<div><img src=\"../{}\" alt=\"{}\"/></div>", img.path, escape(&title));
        let page = Page { head, body, ..Page::default() };
        zip.add("OEBPS/text/cover.xhtml", xhtml_page(&title, &lang, &page).as_bytes(), true);
        manifest.push_str("    <item id=\"cover\" href=\"text/cover.xhtml\" media-type=\"application/xhtml+xml\"/>\n");
        spine.push_str("    <itemref idref=\"cover\"/>\n");
    }

    for (i, page) in doc.pages.iter().enumerate() {
        let file = chapter_file(i);
        let id = file.trim_end_matches(".xhtml");
        zip.add(&format!("OEBPS/text/{file}"), xhtml_page(&title, &lang, page).as_bytes(), true);
        let props = match (page.svg, page.mathml) {
            (true, true) => " properties=\"svg mathml\"",
            (true, false) => " properties=\"svg\"",
            (false, true) => " properties=\"mathml\"",
            (false, false) => "",
        };
        manifest.push_str(&format!(
            "    <item id=\"{id}\" href=\"text/{file}\" media-type=\"application/xhtml+xml\"{props}/>\n"
        ));
        spine.push_str(&format!("    <itemref idref=\"{id}\"/>\n"));
    }

    for a in &doc.assets {
        // JPEG/PNG/GIF/WebP are already compressed; store them as-is.
        let compress = !a.media_type.starts_with("image/") || a.media_type == "image/svg+xml";
        zip.add(&format!("OEBPS/{}", a.path), &a.data, compress);
        let props = if doc.cover.as_ref() == Some(&a.id) { " properties=\"cover-image\"" } else { "" };
        manifest.push_str(&format!(
            "    <item id=\"{}\" href=\"{}\" media-type=\"{}\"{props}/>\n",
            a.id, a.path, a.media_type
        ));
    }

    // Table of contents: the book's own if it has one, else one entry per part.
    let mut fallback = Vec::new();
    if doc.toc.is_empty() {
        for i in 0..doc.pages.len() {
            let title = if doc.pages.len() == 1 { title.clone() } else { format!("Part {}", i + 1) };
            fallback.push(TocItem { title, href: chapter_file(i), depth: 0 });
        }
    }
    let toc = if doc.toc.is_empty() { &fallback } else { &doc.toc };

    let text = &book.text;
    let identifier = match &book.isbn {
        Some(isbn) if !isbn.trim().is_empty() => format!("urn:isbn:{}", isbn.trim()),
        _ => format!("urn:uuid:{}", uuid_from(&[title.as_bytes(), text].concat())),
    };

    let mut meta = String::new();
    meta.push_str(&format!("    <dc:identifier id=\"bookid\">{}</dc:identifier>\n", escape(&identifier)));
    meta.push_str(&format!("    <dc:title>{}</dc:title>\n", escape(&title)));
    meta.push_str(&format!("    <dc:language>{}</dc:language>\n", escape(&lang)));
    for a in &book.authors {
        meta.push_str(&format!("    <dc:creator>{}</dc:creator>\n", escape(a)));
    }
    if let Some(p) = book.publisher.as_deref().filter(|s| !s.is_empty()) {
        meta.push_str(&format!("    <dc:publisher>{}</dc:publisher>\n", escape(p)));
    }
    if let Some(d) = book.description.as_deref().filter(|s| !s.is_empty()) {
        meta.push_str(&format!("    <dc:description>{}</dc:description>\n", escape(d)));
    }
    for s in book.subjects.iter().filter(|s| !s.is_empty()) {
        meta.push_str(&format!("    <dc:subject>{}</dc:subject>\n", escape(s)));
    }
    if let Some(d) = book.date.as_deref().and_then(valid_date) {
        meta.push_str(&format!("    <dc:date>{d}</dc:date>\n"));
    }
    meta.push_str(&format!("    <meta property=\"dcterms:modified\">{now_iso}</meta>\n"));
    if let Some(id) = &doc.cover {
        meta.push_str(&format!("    <meta name=\"cover\" content=\"{id}\"/>\n"));
    }
    if book.fixed_layout {
        meta.push_str("    <meta property=\"rendition:layout\">pre-paginated</meta>\n");
    }
    let direction = if book.right_to_left { " page-progression-direction=\"rtl\"" } else { "" };

    let opf = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="bookid" xml:lang="{lang}">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
{meta}  </metadata>
  <manifest>
{manifest}  </manifest>
  <spine toc="ncx"{direction}>
{spine}  </spine>
</package>
"#
    );
    zip.add("OEBPS/content.opf", opf.as_bytes(), true);

    let (nav_list, ncx_points, depth) = render_toc(toc);
    let mut landmarks = String::new();
    if !doc.landmarks.is_empty() {
        landmarks.push_str("  <nav epub:type=\"landmarks\" id=\"landmarks\" hidden=\"hidden\">\n    <ol>\n");
        for l in &doc.landmarks {
            landmarks.push_str(&format!(
                "      <li><a epub:type=\"{}\" href=\"text/{}\">{}</a></li>\n",
                l.kind,
                escape(&l.href),
                escape(&l.title)
            ));
        }
        landmarks.push_str("    </ol>\n  </nav>\n");
    }
    let nav = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="{lang}" xml:lang="{lang}">
<head><meta charset="utf-8"/><title>Contents</title></head>
<body>
  <nav epub:type="toc" id="toc">
    <h1>Contents</h1>
{nav_list}  </nav>
{landmarks}</body>
</html>
"#
    );
    zip.add("OEBPS/nav.xhtml", nav.as_bytes(), true);

    let ncx = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <head>
    <meta name="dtb:uid" content="{}"/>
    <meta name="dtb:depth" content="{depth}"/>
    <meta name="dtb:totalPageCount" content="0"/>
    <meta name="dtb:maxPageNumber" content="0"/>
  </head>
  <docTitle><text>{}</text></docTitle>
  <navMap>
{ncx_points}  </navMap>
</ncx>
"#,
        escape(&identifier),
        escape(&title)
    );
    zip.add("OEBPS/toc.ncx", ncx.as_bytes(), true);
    Ok(zip.finish())
}

/// Render nested contents as an EPUB 3 list and as NCX points. Also returns
/// the number of levels.
fn render_toc(toc: &[TocItem]) -> (String, String, usize) {
    let mut nav = String::from("<ol>\n");
    let mut ncx = String::new();
    let mut open = 0; // number of entries still open around this one
    let mut deepest = 0;
    let mut order: HashMap<&str, usize> = HashMap::new();
    for (i, item) in toc.iter().enumerate() {
        // An entry can only be one level below the one before it.
        let depth = item.depth.min(open);
        if depth == open && i > 0 {
            nav.push_str("<ol>\n");
        }
        while open > depth {
            open -= 1;
            nav.push_str("</li>\n");
            ncx.push_str("</navPoint>\n");
            if open > depth {
                nav.push_str("</ol>\n");
            }
        }
        // Entries with the same target must share their play order.
        let next = order.len() + 1;
        let play = *order.entry(&item.href).or_insert(next);
        let (href, title) = (escape(&item.href), escape(&item.title));
        nav.push_str(&format!("<li><a href=\"text/{href}\">{title}</a>"));
        ncx.push_str(&format!(
            "<navPoint id=\"np{}\" playOrder=\"{play}\"><navLabel><text>{title}</text></navLabel><content src=\"text/{href}\"/>\n",
            i + 1
        ));
        open += 1;
        deepest = deepest.max(open);
    }
    for level in (0..open).rev() {
        nav.push_str("</li>\n");
        ncx.push_str("</navPoint>\n");
        if level > 0 {
            nav.push_str("</ol>\n");
        }
    }
    nav.push_str("</ol>\n");
    (nav, ncx, deepest.max(1))
}

fn xhtml_page(title: &str, lang: &str, page: &Page) -> String {
    let Page { head, html_attrs, body_attrs, body, .. } = page;
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="{lang}" xml:lang="{lang}"{html_attrs}>
<head>
<meta charset="utf-8"/>
<title>{}</title>
{head}</head>
<body{body_attrs}>
{body}
</body>
</html>
"#,
        escape(page.title.as_deref().unwrap_or(title))
    )
}

/// Accept YYYY, YYYY-MM or YYYY-MM-DD prefixes of a MOBI date.
fn valid_date(d: &str) -> Option<String> {
    let d = d.trim();
    let b = d.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|s| s.iter().all(u8::is_ascii_digit));
    if digits(0..4) && b.get(4) == Some(&b'-') && digits(5..7) && b.get(7) == Some(&b'-') && digits(8..10) {
        Some(d[..10].to_string())
    } else if digits(0..4) && b.get(4) == Some(&b'-') && digits(5..7) {
        Some(d[..7].to_string())
    } else if digits(0..4) && b.get(4).map_or(true, |c| !c.is_ascii_digit()) {
        Some(d[..4].to_string())
    } else {
        None
    }
}

/// Deterministic UUID derived from the book content (FNV-1a based).
fn uuid_from(data: &[u8]) -> String {
    let fnv = |seed: u64| {
        let mut h = seed;
        for &b in data {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h
    };
    let a = fnv(0xcbf2_9ce4_8422_2325);
    let b = fnv(0x8422_2325_cbf2_9ce4);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_be_bytes());
    bytes[8..].copy_from_slice(&b.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Current UTC time as ISO 8601 plus DOS time/date for the ZIP entries.
fn now() -> (String, u16, u16) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (hh, mm, ss) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let iso = format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z");
    let dos_time = ((hh << 11) | (mm << 5) | (ss / 2)) as u16;
    let dos_date = (((y - 1980).clamp(0, 127) << 9) | (m << 5) | d) as u16;
    (iso, dos_time, dos_date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nests_the_table_of_contents() {
        let item = |t: &str, depth| TocItem { title: t.into(), href: format!("{t}.xhtml"), depth };
        let toc = [item("a", 0), item("b", 1), item("c", 5), item("d", 1), item("e", 0)];
        let (nav, ncx, depth) = render_toc(&toc);
        let li = |t: &str| format!("<li><a href=\"text/{t}.xhtml\">{t}</a>");
        let expected = format!(
            "<ol>{}<ol>{}<ol>{}</li></ol></li>{}</li></ol></li>{}</li></ol>",
            li("a"), li("b"), li("c"), li("d"), li("e")
        );
        assert_eq!(nav.replace('\n', ""), expected);
        assert_eq!(ncx.matches("<navPoint").count(), ncx.matches("</navPoint>").count());
        assert_eq!(depth, 3);
    }
}
