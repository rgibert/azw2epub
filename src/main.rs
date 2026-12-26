//! azw2epub: convert Kindle AZW ebooks to EPUB.

mod css;
mod epub;
mod html;
mod index;
mod inflate;
mod kf8;
mod mobi;
mod telemetry;
mod xhtml;
mod zip;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use telemetry::Conversion;

const USAGE: &str = "\
Usage: azw2epub [-o OUTPUT.epub] INPUT.azw [INPUT.azw3 ...]

Convert Kindle AZW, AZW3 (KF8) and MOBI ebooks to EPUB.
By default each output is written next to its input with an .epub extension.

Options:
  -o, --output FILE   output path (only with a single input)
  -f, --force         overwrite existing output files
      --no-sentry     don't send error and performance reports
  -h, --help          show this help
  -V, --version       show version

Reports are only sent if a Sentry DSN is set (SENTRY_DSN) or built in, and never
include file names or book contents. AZW2EPUB_NO_SENTRY=1 also disables them.";

fn main() -> ExitCode {
    let mut inputs = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut force = false;
    let mut sentry = true;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some("-V" | "--version") => {
                println!("azw2epub {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some("-f" | "--force") => force = true,
            Some("--no-sentry") => sentry = false,
            Some("-o" | "--output") => match args.next() {
                Some(o) => output = Some(o.into()),
                None => {
                    eprintln!("error: {} needs a file name\n\n{USAGE}", arg.to_string_lossy());
                    return ExitCode::from(2);
                }
            },
            Some(s) if s.starts_with('-') && s.len() > 1 => {
                eprintln!("error: unknown option {s}\n\n{USAGE}");
                return ExitCode::from(2);
            }
            _ => inputs.push(PathBuf::from(arg)),
        }
    }
    if inputs.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    if output.is_some() && inputs.len() > 1 {
        eprintln!("error: -o can only be used with a single input file");
        return ExitCode::from(2);
    }

    let _guard = telemetry::init(sentry);
    let mut failed = false;
    for input in &inputs {
        let out = output.clone().unwrap_or_else(|| input.with_extension("epub"));
        match convert(input, &out, force) {
            Ok(msg) => println!("{} -> {} ({msg})", input.display(), out.display()),
            Err(e) => {
                eprintln!("{}: error: {e}", input.display());
                failed = true;
            }
        }
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn convert(input: &Path, output: &Path, force: bool) -> Result<String, String> {
    if output == input {
        return Err("output path is the same as the input".into());
    }
    if output.exists() && !force {
        return Err(format!("{} already exists (use -f to overwrite)", output.display()));
    }
    let data = std::fs::read(input).map_err(|e| format!("cannot read file: {e}"))?;

    // Only the conversion itself is monitored: problems with the user's files
    // and paths aren't bugs, and their messages would name them.
    let monitor = Conversion::start();
    let result = convert_data(data, &monitor);
    monitor.finish(result.as_ref().err().map(String::as_str));
    let (bytes, summary) = result?;

    std::fs::write(output, bytes).map_err(|e| format!("cannot write {}: {e}", output.display()))?;
    Ok(summary)
}

/// Convert a book in memory. Error messages must not quote the book.
fn convert_data(data: Vec<u8>, monitor: &Conversion) -> Result<(Vec<u8>, String), String> {
    let size = data.len();
    let book = monitor.step("parse", || mobi::parse(data))?;
    let format = match (&book.kf8, book.is_html) {
        (Some(_), _) => "KF8",
        (None, true) => "MOBI 6",
        (None, false) => "PalmDOC",
    };
    monitor.set_book(format, size);
    let doc = monitor.step("convert", || {
        if book.kf8.is_some() {
            kf8::convert(&book)
        } else if book.is_html {
            let conv = html::convert(&book.text, book.utf8, &epub::image_names(&book));
            Ok(epub::from_mobi6(&book, conv))
        } else {
            Ok(epub::from_mobi6(&book, html::convert_plain(&book.text)))
        }
    })?;
    let bytes = monitor.step("package", || epub::build(&book, &doc))?;

    let images = doc.assets.iter().filter(|a| a.media_type.starts_with("image/")).count();
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let summary = format!(
        "{format}, \"{}\", {} part{}, {images} image{}",
        book.title.trim(),
        doc.pages.len(),
        plural(doc.pages.len()),
        plural(images)
    );
    Ok((bytes, summary))
}
