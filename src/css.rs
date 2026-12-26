//! Rewrites the `url(...)` references of KF8 stylesheets.

/// What a reference in a stylesheet turns into.
pub enum Target {
    /// Relative path of a file in the EPUB.
    File(String),
    /// Leave as written.
    Keep,
    /// Not in the book.
    Missing,
}

/// Rewrite every reference using `resolve`. Strings and comments that aren't
/// references are copied untouched.
pub fn rewrite(css: &str, resolve: &dyn Fn(&str) -> Target) -> String {
    // Output is always UTF-8, whatever the source declared.
    let mut css = css.trim_start_matches('\u{FEFF}').trim_start();
    if starts_with_ci(css, "@charset") {
        css = css.split_once(';').map_or("", |(_, rest)| rest);
    }

    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut copied = 0;
    let mut statement = 0; // start of the current statement
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b';' | b'{' | b'}' => {
                i += 1;
                statement = i;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = css[i + 2..].find("*/").map_or(b.len(), |p| i + p + 4);
                if css[statement..i].trim_start().starts_with("/*") {
                    statement = i;
                }
            }
            b'"' | b'\'' => {
                let end = string_end(b, i);
                let inner = &css[i + 1..end];
                if starts_with_ci(css[statement..i].trim_start(), "@import") {
                    out.push_str(&css[copied..i]);
                    match resolve(inner) {
                        Target::File(f) => out.push_str(&format!("\"{f}\"")),
                        Target::Keep => out.push_str(&css[i..(end + 1).min(b.len())]),
                        Target::Missing => out.push_str("\"data:text/css,\""),
                    }
                    copied = (end + 1).min(b.len());
                }
                i = (end + 1).min(b.len());
            }
            b'u' | b'U' if starts_with_ci(&css[i..], "url(") => {
                let mut j = i + 4;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                let (inner, end) = if matches!(b.get(j), Some(b'"' | b'\'')) {
                    let e = string_end(b, j);
                    let close = css.get(e..).and_then(|s| s.find(')')).map_or(b.len(), |p| e + p + 1);
                    (&css[j + 1..e], close)
                } else {
                    let e = css[j..].find(')').map_or(b.len(), |p| j + p);
                    (css[j..e].trim_end(), (e + 1).min(b.len()))
                };
                let prelude = css[statement..i].trim_start();
                if !starts_with_ci(prelude, "@namespace") {
                    let new = match resolve(inner) {
                        Target::File(f) => Some(format!("url(\"{f}\")")),
                        Target::Keep => None,
                        Target::Missing if starts_with_ci(prelude, "@import") => {
                            Some("url(\"data:text/css,\")".to_string())
                        }
                        Target::Missing => Some("none".to_string()),
                    };
                    if let Some(new) = new {
                        out.push_str(&css[copied..i]);
                        out.push_str(&new);
                        copied = end;
                    }
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    out.push_str(&css[copied..]);
    out
}

/// Index of the quote closing the string that opens at `i` (or the end).
fn string_end(b: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < b.len() && b[j] != b[i] {
        j += if b[j] == b'\\' { 2 } else { 1 };
    }
    j.min(b.len())
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes().get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rw(css: &str) -> String {
        rewrite(css, &|u| match u {
            "a" => Target::File("../x".into()),
            u if u.starts_with('#') => Target::Keep,
            _ => Target::Missing,
        })
    }

    #[test]
    fn rewrites_references() {
        assert_eq!(rw("p{background:url(a) red}"), "p{background:url(\"../x\") red}");
        assert_eq!(rw("p{background:URL( 'a' )}"), "p{background:url(\"../x\")}");
        assert_eq!(rw("p{clip-path:url(#c)}"), "p{clip-path:url(#c)}");
        assert_eq!(rw("p{background:url(http://e.com/a.png)}"), "p{background:none}");
        assert_eq!(rw("@import 'a'; @import \"b\";"), "@import \"../x\"; @import \"data:text/css,\";");
    }

    #[test]
    fn leaves_the_rest_alone() {
        for css in [
            "@namespace h url(http://www.w3.org/1999/xhtml);",
            "/* url(a) */ p{color:red}",
            "p::before{content:'url(a) \\' é'}",
            "p{content:'unterminated",
            "p{background:#fff",
        ] {
            assert_eq!(rw(css), css);
        }
        assert_eq!(rw("@charset \"windows-1252\";\np{}"), "\np{}");
        assert_eq!(rw("p{background:url("), "p{background:none");
        assert_eq!(rw("p{background:url('\\"), "p{background:none");
    }
}
