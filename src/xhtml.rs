//! Turns the markup of a KF8 file into a well-formed EPUB 3 page.
//!
//! KF8 keeps the publisher's XHTML nearly as written, so this keeps structure,
//! classes and stylesheets. It resolves `kindle:` references, drops what
//! Amazon's tools added, replaces markup that EPUB 3 no longer allows, removes
//! scripts, and balances tags.

use crate::html::{
    attr, css_len, decode_entities, escape_attr, escape_text, font_style, is_number, parse_tag, push_attr, safe_href,
    BLOCK, PH, VOID,
};
use crate::kf8::{embed_number, flow_number, part_file, position_link, Flow, Refs};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Link target (fragment, offset) -> file number and marked element.
pub type Links = HashMap<(usize, usize), (usize, Option<usize>)>;

/// Attribute added to elements that something links to.
const MARK: &str = "data-azw2epub-mark";
/// Most bytes of SVG copied into a book's page; an image may be used often.
const MAX_INLINE_SVG: usize = 32 << 20;

/// Tag every marked element (offset of its `<` -> mark number).
pub fn insert_marks(raw: &[u8], marks: &BTreeMap<usize, usize>) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + marks.len() * 32);
    let mut last = 0;
    for (&at, n) in marks {
        let is_name = |b: &&u8| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_');
        let end = at + 1 + raw[at + 1..].iter().take_while(is_name).count();
        out.extend_from_slice(&raw[last..end]);
        out.extend_from_slice(format!(" {MARK}=\"{n}\"").as_bytes());
        last = end;
    }
    out.extend_from_slice(&raw[last..]);
    out
}

/// Percent-encode an id for use after `#` in a link.
pub fn encode_fragment(id: &str) -> String {
    let mut out = String::new();
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$'()*+,;=:@/?".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode_fragment(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Markup whose links are still placeholders, because the ids they point at
/// may be in files that haven't been read yet.
pub struct Body {
    markup: String,
    ids: HashSet<String>,
}

impl Body {
    pub fn contains(&self, s: &str) -> bool {
        self.markup.contains(s)
    }

    pub fn resolve(&self, this: usize, links: &Links, anchors: &HashMap<usize, String>) -> String {
        let mut out = String::with_capacity(self.markup.len());
        // Placeholders sit between pairs of PH, so every second piece is one.
        for (i, piece) in self.markup.split(PH).enumerate() {
            if i % 2 == 0 {
                out.push_str(piece);
                continue;
            }
            let mut fields = piece.splitn(3, '|');
            let (name, kind, value) =
                (fields.next().unwrap_or(""), fields.next().unwrap_or(""), fields.next().unwrap_or(""));
            let href = if kind == "id" {
                self.ids.contains(value).then(|| format!("#{}", encode_fragment(value)))
            } else {
                let target = value.split_once('|').and_then(|(f, o)| links.get(&(f.parse().ok()?, o.parse().ok()?)));
                target.map(|&(file, mark)| {
                    let fragment = mark.and_then(|n| anchors.get(&n)).map(|id| format!("#{}", encode_fragment(id)));
                    match fragment {
                        Some(f) if file == this => f,
                        f => part_file(file) + &f.unwrap_or_default(),
                    }
                })
            };
            if let Some(href) = href {
                push_attr(&mut out, name, &href);
            }
        }
        out
    }
}

pub struct SanitizedPage {
    pub title: Option<String>,
    /// Stylesheet links and `<style>` elements.
    pub head: String,
    pub html_attrs: String,
    pub body_attrs: String,
    pub body: Body,
    /// Text of the first heading.
    pub heading: Option<String>,
    pub viewport: Option<String>,
    /// Marked elements and their ids.
    pub anchors: Vec<(usize, String)>,
    pub svg: bool,
    pub mathml: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Ns {
    None,
    Html,
    Svg,
    Math,
}

struct Open {
    /// Name in the source, for matching the end tag.
    src: String,
    out: Cow<'static, str>,
    ns: Ns,
}

pub struct Sanitizer<'a> {
    refs: &'a Refs<'a>,
    page: SanitizedPage,
    root_ns: Ns,
    stack: Vec<Open>,
    /// Elements below this index belong to the page an SVG is inlined in.
    base: usize,
    inlining: bool,
    svg_budget: usize,
    /// Element being skipped with its content, and its nesting depth.
    skip: Option<(String, usize)>,
    in_title: bool,
    /// Stack depth and text of the heading being read.
    heading: Option<(usize, String)>,
}

/// Elements dropped along with their content.
const SKIP: &[&str] = &["script", "template", "iframe", "annotation", "annotation-xml", "epub:case"];

/// HTML elements kept as they are; others are dropped but keep their content.
const KEEP: &[&str] = &[
    "a", "abbr", "address", "article", "aside", "b", "bdi", "bdo", "blockquote", "br", "caption", "cite", "code",
    "col", "colgroup", "dd", "del", "details", "dfn", "div", "dl", "dt", "em", "figcaption", "figure", "footer", "h1",
    "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "i", "img", "ins", "kbd", "li", "main", "mark", "nav",
    "ol", "p", "pre", "q", "rp", "rt", "ruby", "s", "samp", "section", "small", "span", "strong", "sub", "summary",
    "sup", "table", "tbody", "td", "tfoot", "th", "thead", "time", "tr", "u", "ul", "var", "wbr",
];

/// SVG names are case-sensitive, but Amazon's tools may lowercase them.
const SVG_ELEMENTS: &[&str] = &[
    "a", "circle", "clipPath", "defs", "desc", "ellipse", "feBlend", "feColorMatrix", "feComponentTransfer",
    "feComposite", "feConvolveMatrix", "feDiffuseLighting", "feDisplacementMap", "feDistantLight", "feFlood",
    "feFuncA", "feFuncB", "feFuncG", "feFuncR", "feGaussianBlur", "feImage", "feMerge", "feMergeNode", "feMorphology",
    "feOffset", "fePointLight", "feSpecularLighting", "feSpotLight", "feTile", "feTurbulence", "filter",
    "foreignObject", "g", "image", "line", "linearGradient", "marker", "mask", "metadata", "path", "pattern",
    "polygon", "polyline", "radialGradient", "rect", "stop", "style", "svg", "switch", "symbol", "text", "textPath",
    "title", "tspan", "use", "view",
];
const SVG_ATTRS: &[&str] = &[
    "attributeName", "attributeType", "baseFrequency", "calcMode", "clipPathUnits", "diffuseConstant", "edgeMode",
    "filterUnits", "glyphRef", "gradientTransform", "gradientUnits", "kernelMatrix", "kernelUnitLength", "keyPoints",
    "keySplines", "keyTimes", "lengthAdjust", "limitingConeAngle", "markerHeight", "markerUnits", "markerWidth",
    "maskContentUnits", "maskUnits", "numOctaves", "pathLength", "patternContentUnits", "patternTransform",
    "patternUnits", "pointsAtX", "pointsAtY", "pointsAtZ", "preserveAlpha", "preserveAspectRatio", "primitiveUnits",
    "refX", "refY", "requiredExtensions", "requiredFeatures", "specularConstant", "specularExponent", "spreadMethod",
    "startOffset", "stdDeviation", "stitchTiles", "surfaceScale", "systemLanguage", "tableValues", "targetX",
    "targetY", "textLength", "viewBox", "xChannelSelector", "yChannelSelector",
];

impl<'a> Sanitizer<'a> {
    pub fn new(refs: &'a Refs<'a>) -> Self {
        Sanitizer {
            refs,
            page: SanitizedPage {
                title: None,
                head: String::new(),
                html_attrs: String::new(),
                body_attrs: String::new(),
                body: Body { markup: String::new(), ids: HashSet::new() },
                heading: None,
                viewport: None,
                anchors: Vec::new(),
                svg: false,
                mathml: false,
            },
            root_ns: Ns::Html,
            stack: Vec::new(),
            base: 0,
            inlining: false,
            svg_budget: MAX_INLINE_SVG,
            skip: None,
            in_title: false,
            heading: None,
        }
    }

    pub fn page(mut self, source: &str) -> SanitizedPage {
        self.run(source);
        self.close_to(0);
        self.page.title = self.page.title.filter(|t| !t.trim().is_empty());
        self.page
    }

    /// Produce a standalone SVG document.
    pub fn svg_file(mut self, source: &str) -> String {
        self.root_ns = Ns::None;
        self.run(source);
        self.close_to(0);
        // Links out of an image file don't work, so unresolved is fine.
        let markup = self.page.body.resolve(usize::MAX, &HashMap::new(), &HashMap::new());
        format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n{markup}\n")
    }

    fn run(&mut self, s: &str) {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] != b'<' {
                let end = s[i..].find('<').map_or(b.len(), |p| i + p);
                self.text(&decode_entities(&s[i..end]));
                i = end;
                continue;
            }
            let rest = &s[i..];
            let skip_past = |mark: &str| rest.find(mark).map_or(b.len(), |p| i + p + mark.len());
            if rest.starts_with("<!--") {
                i = skip_past("-->");
            } else if let Some(cdata) = rest.strip_prefix("<![CDATA[") {
                self.text(&cdata[..cdata.find("]]>").unwrap_or(cdata.len())]);
                i = skip_past("]]>");
            } else if rest.starts_with("<!") || rest.starts_with("<?") {
                i = skip_past(">");
            } else {
                let is_tag = b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'/');
                match is_tag.then(|| parse_tag(s, i)).flatten() {
                    Some((tag, next)) => {
                        i = next;
                        if tag.closing {
                            self.end(&tag.name);
                        } else if tag.name == "style" && !tag.self_closing && self.skip.is_none() {
                            // Its content isn't markup.
                            let len = find_ci(&s[i..], "</style").unwrap_or(s.len() - i);
                            self.style_element(&s[i..i + len]);
                            i += len;
                        } else {
                            self.start(&tag.name, &tag.attrs, tag.self_closing);
                        }
                    }
                    None => {
                        self.text("<");
                        i += 1;
                    }
                }
            }
        }
    }

    fn ns(&self) -> Ns {
        match self.stack.last() {
            Some(o) if o.out == "foreignObject" => Ns::Html,
            Some(o) => o.ns,
            None => self.root_ns,
        }
    }

    fn text(&mut self, t: &str) {
        if self.skip.is_some() {
            return;
        }
        if self.in_title {
            self.page.title.get_or_insert_default().push_str(t);
            return;
        }
        if let Some((_, h)) = self.heading.as_mut() {
            h.push_str(t);
        }
        // Between elements there is only formatting.
        if self.stack.is_empty() && t.trim().is_empty() {
            self.page.body.markup.push('\n');
        } else {
            escape_text(t, &mut self.page.body.markup);
        }
    }

    fn style_element(&mut self, raw: &str) {
        let css = decode_entities(&raw.replace("<![CDATA[", "").replace("]]>", "").replace("<!--", "").replace("-->", ""));
        let css = self.refs.rewrite_css(&css);
        if css.trim().is_empty() {
            return;
        }
        let out = if self.ns() == Ns::Svg { &mut self.page.body.markup } else { &mut self.page.head };
        out.push_str("<style type=\"text/css\">");
        escape_text(&css, out);
        out.push_str("</style>");
    }

    fn start(&mut self, name: &str, attrs: &[(String, String)], self_closing: bool) {
        if let Some((tag, depth)) = self.skip.as_mut() {
            if tag == name && !self_closing {
                *depth += 1;
            }
            return;
        }
        if SKIP.contains(&name) {
            if !self_closing {
                self.skip = Some((name.to_string(), 1));
            }
            return;
        }
        let (local, ns) = match name.split_once(':') {
            Some(("svg", local)) => (local, Ns::Svg),
            Some(("m" | "mml" | "math" | "mathml", local)) => (local, Ns::Math),
            Some(_) => return, // unknown vocabulary: keep only the content
            None if name == "svg" => (name, Ns::Svg),
            None if name == "math" => (name, Ns::Math),
            None => (name, self.ns()),
        };
        match ns {
            Ns::Svg => self.start_svg(name, local, attrs, self_closing),
            Ns::Math => {
                self.page.mathml = true;
                let mut a = Vec::new();
                self.common_attrs(attrs, &mut a);
                for (k, v) in attrs {
                    if !matches!(k.as_str(), "href" | "style" | "lang") && is_plain_name(k) && !k.starts_with("on") {
                        set(&mut a, k, v);
                    }
                }
                self.open(name, Cow::Owned(local.to_string()), ns, a, "", self_closing);
            }
            _ => self.start_html(name, attrs, self_closing),
        }
    }

    fn start_html(&mut self, name: &str, attrs: &[(String, String)], self_closing: bool) {
        match name {
            "html" | "body" => {
                let mut a = Vec::new();
                self.common_attrs(attrs, &mut a);
                let mut s = String::new();
                for (k, v) in a {
                    // The page template sets the language itself.
                    if name == "body" || !matches!(k.as_str(), "lang" | "xml:lang") {
                        push_attr(&mut s, &k, &v);
                    }
                }
                let slot = if name == "html" { &mut self.page.html_attrs } else { &mut self.page.body_attrs };
                if slot.is_empty() {
                    *slot = s;
                }
                return;
            }
            "title" => {
                self.in_title = !self_closing;
                return;
            }
            "link" => {
                let href = attr(attrs, "href").and_then(flow_number).and_then(|n| self.refs.stylesheet(n));
                if let Some(href) = href {
                    self.page.head.push_str("<link rel=\"stylesheet\" type=\"text/css\"");
                    push_attr(&mut self.page.head, "href", &href);
                    self.page.head.push_str("/>\n");
                }
                return;
            }
            "meta" => {
                if attr(attrs, "name").is_some_and(|n| n.eq_ignore_ascii_case("viewport")) {
                    self.page.viewport = attr(attrs, "content").map(str::to_string);
                }
                return;
            }
            _ => {}
        }

        let mut style = String::new();
        let out = match name {
            "font" => {
                font_style(attrs, &mut style);
                "span"
            }
            "center" => {
                style.push_str("text-align: center; ");
                "div"
            }
            "big" => {
                style.push_str("font-size: larger; ");
                "span"
            }
            "tt" => "code",
            "strike" => "s",
            "acronym" => "abbr",
            "dir" | "menu" => "ul",
            _ => match KEEP.iter().find(|k| **k == name) {
                Some(k) => k,
                None => return,
            },
        };

        let mut a = Vec::new();
        let mut link = String::new();
        if out == "img" {
            let url = attr(attrs, "src").unwrap_or("");
            let src = if let Some(n) = embed_number(url) {
                self.refs.image(n)
            } else if let Some(n) = flow_number(url) {
                if let Some(Flow::SvgInline(svg)) = self.refs.flows.get(n) {
                    self.inline_svg(svg);
                    return;
                }
                self.refs.svg_file(n)
            } else {
                None
            };
            let Some(src) = src else { return };
            set(&mut a, "src", &src);
            set(&mut a, "alt", attr(attrs, "alt").unwrap_or(""));
        }
        self.implied_end_tags(out);
        let in_ol = self.stack.iter().rfind(|o| matches!(o.out.as_ref(), "ul" | "ol")).is_some_and(|o| o.out == "ol");
        self.common_attrs(attrs, &mut a);
        for (k, v) in attrs {
            let cell = matches!(out, "td" | "th");
            match k.as_str() {
                "name" if out == "a" && !a.iter().any(|(k, _)| k == "id") => self.set_id(v, &mut a),
                "href" if out == "a" => link = link_attr("href", v),
                "colspan" | "rowspan" if cell && is_number(v) => set(&mut a, k, v.trim()),
                "headers" if cell => set(&mut a, k, v),
                "scope" if out == "th" => set(&mut a, k, v),
                "span" if matches!(out, "col" | "colgroup") && is_number(v) => set(&mut a, k, v.trim()),
                "start" if out == "ol" && is_number(v) => set(&mut a, k, v.trim()),
                "type" if out == "ol" => set(&mut a, k, v),
                "reversed" if out == "ol" => set(&mut a, k, k),
                "value" if out == "li" && in_ol && is_number(v) => set(&mut a, k, v.trim()),
                "datetime" if matches!(out, "time" | "ins" | "del") => set(&mut a, k, v),
                "width" | "height" if out == "img" && is_number(v) => set(&mut a, k, v.trim()),
                "width" | "height" if matches!(out, "img" | "table" | "td" | "th" | "col" | "hr") => {
                    if let Some(l) = css_len(v) {
                        style.push_str(&format!("{k}: {l}; "));
                    }
                }
                "align" if out != "img" => {
                    let v = v.to_ascii_lowercase();
                    if matches!(v.as_str(), "left" | "right" | "center" | "justify") {
                        style.push_str(&format!("text-align: {v}; "));
                    }
                }
                "valign" => {
                    let v = v.to_ascii_lowercase();
                    if matches!(v.as_str(), "top" | "middle" | "bottom" | "baseline") {
                        style.push_str(&format!("vertical-align: {v}; "));
                    }
                }
                "bgcolor" if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '#') => {
                    style.push_str(&format!("background-color: {v}; "));
                }
                _ => {}
            }
        }
        if !style.is_empty() {
            // The element's own style attribute wins over converted markup.
            match a.iter_mut().find(|(k, _)| k == "style") {
                Some((_, v)) => v.insert_str(0, &style),
                None => a.push(("style".into(), style.trim().into())),
            }
        }
        let starts_heading = matches!(out, "h1" | "h2" | "h3") && self.heading.is_none() && self.page.heading.is_none();
        self.open(name, Cow::Borrowed(out), Ns::Html, a, &link, self_closing);
        if starts_heading && !self_closing {
            self.heading = Some((self.stack.len(), String::new()));
        }
    }

    fn start_svg(&mut self, name: &str, local: &str, attrs: &[(String, String)], self_closing: bool) {
        let canonical = |names: &[&'static str], n: &str| names.iter().copied().find(|c| c.eq_ignore_ascii_case(n));
        let Some(out) = canonical(SVG_ELEMENTS, local) else { return };
        self.page.svg = true;
        let mut a = Vec::new();
        let mut link = String::new();
        self.common_attrs(attrs, &mut a);
        for (k, v) in attrs {
            match k.as_str() {
                "href" | "xlink:href" if out == "a" => link = link_attr("xlink:href", v),
                "href" | "xlink:href" => {
                    let file = if let Some(n) = embed_number(v) {
                        self.refs.image(n)
                    } else if let Some(n) = flow_number(v) {
                        self.refs.svg_file(n)
                    } else {
                        Some(v.trim().to_string()).filter(|v| v.starts_with('#'))
                    };
                    match file {
                        Some(f) => set(&mut a, "xlink:href", &f),
                        None => return, // nothing to show
                    }
                }
                "style" | "lang" | "epub:type" => {}
                "xml:space" => set(&mut a, k, v),
                _ if is_plain_name(k) && !k.starts_with("on") => {
                    let k = canonical(SVG_ATTRS, k).unwrap_or(k);
                    if v.contains("url(") {
                        set(&mut a, k, &self.refs.rewrite_css(v));
                    } else {
                        set(&mut a, k, v);
                    }
                }
                _ => {}
            }
        }
        self.open(name, Cow::Borrowed(out), Ns::Svg, a, &link, self_closing);
    }

    /// Attributes that are treated alike on every element.
    fn common_attrs(&mut self, attrs: &[(String, String)], a: &mut Vec<(String, String)>) {
        if let Some(id) = attr(attrs, "id") {
            self.set_id(id, a);
        }
        if let Some(n) = attr(attrs, MARK).and_then(|n| n.parse().ok()) {
            // Links can only go to elements with an id.
            let has_id = a.iter().any(|(k, _)| k == "id");
            if !has_id {
                match attr(attrs, "name") {
                    Some(name) => self.set_id(name, a),
                    None => self.set_id(&format!("azw-{n}"), a),
                }
            }
            if let Some((_, id)) = a.iter().find(|(k, _)| k == "id") {
                self.page.anchors.push((n, id.clone()));
            }
        }
        for (k, v) in attrs {
            match k.as_str() {
                "class" | "title" | "role" | "epub:type" if !v.trim().is_empty() => set(a, k, v),
                "dir" if matches!(v.as_str(), "ltr" | "rtl" | "auto") => set(a, k, v),
                "lang" | "xml:lang" if !v.trim().is_empty() => {
                    set(a, "lang", v);
                    set(a, "xml:lang", v);
                }
                "style" => {
                    let css = self.refs.rewrite_css(v);
                    if !css.trim().is_empty() {
                        set(a, k, &css);
                    }
                }
                _ if (k.starts_with("data-") || k.starts_with("aria-"))
                    && is_plain_name(k)
                    && !k.starts_with("data-amzn")
                    && k != MARK =>
                {
                    set(a, k, v)
                }
                _ => {}
            }
        }
        if let Some(v) = attr(attrs, "data-amznpagebreak").filter(|v| v.chars().all(|c| c.is_ascii_alphabetic())) {
            let rule = format!("page-break-after: {v}");
            match a.iter_mut().find(|(k, _)| k == "style") {
                Some((_, s)) => *s = format!("{rule}; {s}"),
                None => a.push(("style".into(), rule)),
            }
        }
    }

    /// Set an id unless it is unusable or already taken.
    fn set_id(&mut self, id: &str, a: &mut Vec<(String, String)>) {
        let id: String = id.trim().chars().filter(|c| !c.is_control()).collect();
        if !id.is_empty() && !id.contains(char::is_whitespace) && self.page.body.ids.insert(id.clone()) {
            set(a, "id", &id);
        }
    }

    /// Write a start tag. `link` is an already prepared placeholder.
    fn open(
        &mut self,
        src: &str,
        out: Cow<'static, str>,
        ns: Ns,
        attrs: Vec<(String, String)>,
        link: &str,
        self_closing: bool,
    ) {
        let outer = self.ns();
        let m = &mut self.page.body.markup;
        m.push('<');
        m.push_str(&out);
        if ns != outer {
            match ns {
                Ns::Svg => push_attr(m, "xmlns", "http://www.w3.org/2000/svg"),
                Ns::Math => push_attr(m, "xmlns", "http://www.w3.org/1998/Math/MathML"),
                Ns::Html | Ns::None => {}
            }
        } else if ns == Ns::Html && self.stack.last().is_some_and(|o| o.ns == Ns::Svg) {
            push_attr(m, "xmlns", "http://www.w3.org/1999/xhtml");
        }
        if out == "svg" {
            push_attr(m, "xmlns:xlink", "http://www.w3.org/1999/xlink");
        }
        for (k, v) in &attrs {
            m.push(' ');
            m.push_str(k);
            m.push_str("=\"");
            escape_attr(v, m);
            m.push('"');
        }
        m.push_str(link);
        if ns == Ns::Html && VOID.contains(&out.as_ref()) || ns != Ns::Html && self_closing {
            m.push_str("/>");
        } else if self_closing {
            m.push_str(&format!("></{out}>"));
        } else {
            m.push('>');
            self.stack.push(Open { src: src.to_string(), out, ns });
        }
    }

    fn end(&mut self, name: &str) {
        if let Some((tag, depth)) = self.skip.as_mut() {
            if tag == name {
                *depth -= 1;
                if *depth == 0 {
                    self.skip = None;
                }
            }
            return;
        }
        if name == "title" && self.in_title {
            self.in_title = false;
            return;
        }
        if let Some(i) = self.stack[self.base..].iter().rposition(|o| o.src == name) {
            self.close_to(self.base + i);
        }
    }

    fn close_to(&mut self, len: usize) {
        while self.stack.len() > len {
            if let Some((_, text)) = self.heading.take_if(|(depth, _)| *depth == self.stack.len()) {
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                self.page.heading = Some(text).filter(|t| !t.is_empty());
            }
            if let Some(o) = self.stack.pop() {
                self.page.body.markup.push_str(&format!("</{}>", o.out));
            }
        }
    }

    /// Close elements whose end tags HTML lets authors leave out.
    fn implied_end_tags(&mut self, out: &str) {
        let (closes, within): (&[&str], &[&str]) = match out {
            "li" => (&["li"], &["ul", "ol"]),
            "dt" | "dd" => (&["dt", "dd"], &["dl"]),
            "tr" => (&["tr"], &["table"]),
            "td" | "th" => (&["td", "th"], &["tr", "table"]),
            "a" => (&["a"], &[]),
            _ if BLOCK.contains(&out) => {
                (&["p"], &["div", "td", "th", "li", "blockquote", "dd", "figure", "section", "aside", "foreignObject"])
            }
            _ => return,
        };
        let found = self.stack.iter().rposition(|o| closes.contains(&o.out.as_ref()) || within.contains(&o.out.as_ref()));
        if let Some(i) = found.filter(|&i| i >= self.base && closes.contains(&self.stack[i].out.as_ref())) {
            self.close_to(i);
        }
    }

    fn inline_svg(&mut self, svg: &str) {
        let Some(left) = self.svg_budget.checked_sub(svg.len()).filter(|_| !self.inlining) else { return };
        self.svg_budget = left;
        let outer = std::mem::replace(&mut self.base, self.stack.len());
        self.inlining = true;
        self.run(svg);
        self.skip = None;
        self.in_title = false;
        self.close_to(self.base);
        self.base = outer;
        self.inlining = false;
    }
}

/// Build a link attribute, as a placeholder if its target isn't known yet.
/// Links to files that aren't in the book are dropped.
fn link_attr(name: &str, url: &str) -> String {
    let url = url.trim();
    let mut out = String::new();
    if let Some((fid, off)) = position_link(url.as_bytes()) {
        out = format!("{PH}{name}|pos|{fid}|{off}{PH}");
    } else if let Some(id) = url.strip_prefix('#') {
        let id: String = decode_fragment(id).chars().filter(|c| !c.is_control()).collect();
        out = format!("{PH}{name}|id|{id}{PH}");
    } else if safe_href(url) && ["http:", "https:", "mailto:"].iter().any(|s| find_ci(url, s) == Some(0)) {
        push_attr(&mut out, name, &url.replace(' ', "%20"));
    }
    out
}

/// Set an attribute that isn't set yet.
fn set(a: &mut Vec<(String, String)>, k: &str, v: &str) {
    if !a.iter().any(|(have, _)| have == k) {
        a.push((k.to_string(), v.to_string()));
    }
}

/// Whether an attribute may be copied: a valid XML name with no prefix, and
/// not one that this module or Amazon's tools gave a meaning.
fn is_plain_name(k: &str) -> bool {
    k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !matches!(k, "id" | "aid" | "cid" | "xmlns" | MARK)
}

fn find_ci(s: &str, needle: &str) -> Option<usize> {
    s.as_bytes().windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sanitize(source: &str) -> (SanitizedPage, String) {
        let book = crate::mobi::Book::default();
        let refs = Refs::new(&book, vec![Flow::Css(String::new()), Flow::Css(String::new())]);
        let page = Sanitizer::new(&refs).page(source);
        let links = HashMap::from([((1, 10), (0, Some(1))), ((2, 0), (1, None))]);
        let body = page.body.resolve(0, &links, &HashMap::from([(1, "a b%".to_string())]));
        (page, body)
    }

    fn body(source: &str) -> String {
        sanitize(source).1
    }

    #[test]
    fn balances_and_cleans_markup() {
        assert_eq!(body("<p>a<b>b</p>c</b>"), "<p>a<b>b</b></p>c");
        assert_eq!(body("<p>a<p>b"), "<p>a</p><p>b</p>");
        assert_eq!(body("<ul><li>a<ul><li>b</ul><li>c</ul>"), "<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul>");
        assert_eq!(body("<p/><br/><a id=\"x\"/>"), "<p></p><br/><a id=\"x\"></a>");
        assert_eq!(body("<p aid=\"1\" onclick=\"x\" foo=\"1\" class=\"c\">1 < 2 &amp; 3</p>"), "<p class=\"c\">1 &lt; 2 &amp; 3</p>");
        assert_eq!(body("a<script>x < y</script><o:p>b</o:p><!-- c -->"), "ab");
        assert_eq!(body("<p id=\"i\">a</p><p id=\"i\">b</p>"), "<p id=\"i\">a</p><p>b</p>");
    }

    #[test]
    fn resolves_links() {
        assert_eq!(body("<a href=\"kindle:pos:fid:0001:off:000000000A\">x</a>"), "<a href=\"#a%20b%25\">x</a>");
        assert_eq!(body("<a href=\"kindle:pos:fid:0002:off:0000000000\">x</a>"), "<a href=\"part0002.xhtml\">x</a>");
        assert_eq!(body("<a href=\"kindle:pos:fid:0009:off:0000000000\">x</a>"), "<a>x</a>");
        assert_eq!(body("<i id=\"é\">y</i><a href=\"#é\">x</a>"), "<i id=\"é\">y</i><a href=\"#%C3%A9\">x</a>");
        assert_eq!(body("<a href=\"#gone\">x</a>"), "<a>x</a>");
        assert_eq!(body("<a href=\"other.html\">x</a><a href=\"javascript:x\">y</a>"), "<a>x</a><a>y</a>");
        assert_eq!(body("<a href=\"HTTPS://e.com/?a&amp;b\">x</a>"), "<a href=\"HTTPS://e.com/?a&amp;b\">x</a>");
    }

    #[test]
    fn restores_svg_case_and_namespaces() {
        let (page, out) = sanitize("<svg viewbox=\"0 0 1 1\"><lineargradient id=\"g\"/><foreignobject><p>a</p></foreignobject></svg>");
        assert_eq!(
            out,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 1 1\">\
             <linearGradient id=\"g\"/><foreignObject><p xmlns=\"http://www.w3.org/1999/xhtml\">a</p></foreignObject></svg>"
        );
        assert!(page.svg && !page.mathml);
    }

    #[test]
    fn collects_the_head() {
        let (page, out) = sanitize(
            "<html><head><title>T &amp; U</title><link href=\"kindle:flow:0001?mime=text/css\"/>\
             <style>a > b{}</style></head><body class=\"k\"><h1>A <i>b</i></h1></body></html>",
        );
        assert_eq!(page.title.as_deref(), Some("T & U"));
        assert!(page.head.contains("../styles/style0001.css") && page.head.contains("a &gt; b{}"));
        assert_eq!(page.body_attrs, " class=\"k\"");
        assert_eq!(page.heading.as_deref(), Some("A b"));
        assert_eq!(out, "<h1>A <i>b</i></h1>");
    }
}
