# azw2epub

A small command-line tool that converts Kindle AZW and AZW3 ebooks to EPUB.
It's a single binary written in Rust, and the sibling of
[mobi2epub](https://github.com/rgibert/mobi2epub).

## Usage

```sh
azw2epub book.azw3                  # writes book.epub next to it
azw2epub -o out.epub book.azw       # choose the output path
azw2epub *.azw *.azw3               # convert many at once
azw2epub -f book.azw                # overwrite an existing .epub
```

## What it handles

- KF8 books (`.azw3`, and newer `.azw`)
- MOBI 6 books (older `.azw`, `.mobi`, `.prc`)
- Hybrid files holding both; the richer KF8 half is used
- Uncompressed, PalmDOC (LZ77) and HUFF/CDIC compressed text
- Metadata, cover image and inline images (JPEG, PNG, GIF, WebP)
- Internal links and the table of contents

For KF8 books it rebuilds the publisher's original files, keeping stylesheets,
embedded fonts, SVG images, the nested table of contents, landmarks, and
fixed-layout and right-to-left settings. MOBI 6 markup is cleaned up the way
mobi2epub does it.

The output is EPUB 3 with an EPUB 2 NCX for older readers.

## Not supported

- DRM-protected books
- KFX, Topaz (`.azw1`) and Print Replica (`.azw4`) books
- Extra high-resolution copies of images; the standard ones are used
- Scripts, audio and video, which are left out

## Error and performance monitoring

azw2epub can report conversion errors, crashes and timings to
[Sentry](https://sentry.io). Nothing is sent unless a DSN is configured:

```sh
export SENTRY_DSN=https://...        # when running
AZW2EPUB_SENTRY_DSN=https://... cargo build --release   # or built in
```

Reports hold the error message, stack trace, book format and size, time taken
by each step, and the OS and CPU type. They don't hold file names, book titles
or text, or the computer's name. `SENTRY_TRACES_SAMPLE_RATE` (0 to 1, default
1) sets how many conversions are timed.

To turn it off, use `--no-sentry`, or set `AZW2EPUB_NO_SENTRY=1` or
`DO_NOT_TRACK=1`. To leave it out of the binary, along with every dependency,
build with `--no-default-features`.

## Building

```sh
cargo build --release
# binary: target/release/azw2epub
```

A C compiler is needed for Sentry's TLS library.

## Testing

```sh
cargo test
tests/run.sh target/release/azw2epub
tests/no_getrandom.sh target/x86_64-unknown-linux-musl/release/azw2epub
```

The second command generates synthetic books covering each format, compression
type and encoding, converts them, and checks the EPUB structure, links, text,
images and fonts. It needs Python 3.

The third checks that sending reports doesn't crash on systems without the
`getrandom` system call. It also needs `strace` and `openssl`.

## Releases

Publishing a GitHub release triggers a workflow that builds binaries for
Linux amd64 and arm64 (static, musl), macOS arm64, and Windows x64 and
ARM64, and attaches them to the release (`.tar.gz`, or `.zip` on Windows).
If the repository variable `SENTRY_DSN` is set, it is built into them.
