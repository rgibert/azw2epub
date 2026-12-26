#!/usr/bin/env python3
"""Validate an EPUB that azw2epub made from one of make_azw3.py's books.

Usage: check_azw3.py BOOK.epub
"""
import posixpath
import sys

from check_epub import check_container, fail
from make_azw3 import FONT, SENTENCE

X = "{http://www.w3.org/1999/xhtml}"
SVG = "{http://www.w3.org/2000/svg}"


def expect(what, got, want):
    if got != want:
        fail(f"{what}: got {got!r}, expected {want!r}")


def main(epub_path):
    z, docs, words = check_container(epub_path)
    part = [docs[f"OEBPS/text/part{i:04}.xhtml"] for i in (1, 2, 3)]
    by_id = [{e.get("id"): e for e in p.iter() if e.get("id")} for p in part]

    want = []
    for i in range(1, 4):
        want += [f"Chapter {i}", SENTENCE * 3]
        paras = [f"{i}.{j} {SENTENCE * 20}" for j in range(4)]
        if i == 1:
            paras.append("Go to the middle of 3, chapter 2, here, nowhere.")
        if i == 2:
            paras += ["Red: missing: plain:", "AT&T <tag>"]
        if i == 3:
            paras.insert(2, "MIDDLE OF THREE Section 3.1")
        want += paras
    expect("text", "".join(words), "".join(" ".join(want).split()))

    def target(href, here):
        path, _, frag = href.rpartition("#")
        i = int(path[-10:-6]) - 1 if path else here
        return i, by_id[i][frag]
    links = [a.get("href") for a in part[0].iter(X + "a")]
    expect("links", [(i, "".join(e.itertext())[:15]) for i, e in (target(h, 0) for h in links[:3])],
           [(2, "MIDDLE OF THREE"), (1, "Chapter 2"), (0, "Go to the middl")])
    expect("dead link", links[3], None)

    def outline(ol):
        return [(a.text, target(a.get("href"), 0)[0], outline(li.find(X + "ol")) if li.find(X + "ol") is not None else [])
                for li in ol for a in [li.find(X + "a")]]
    navs = list(docs["OEBPS/nav.xhtml"].iter(X + "nav"))
    expect("contents", outline(navs[0].find(X + "ol")),
           [("Chapter 1", 0, []), ("Chapter 2", 1, []),
            ("Chapter 3 & last", 2, [("Middle", 2, []), ("Section", 2, [])])])
    expect("landmarks", outline(navs[1].find(X + "ol")), [("Beginning", 0, [])])

    expect("images", [i.get("src") for i in part[1].iter(X + "img")], ["../images/image00002.png", "../images/svg0002.svg"])
    expect("inline SVG", [s.get("viewBox") for s in part[1].iter(SVG + "svg")], ["0 0 2 2"])
    expect("page break", [d.get("style") for d in part[1].iter(X + "div")][1],
           'page-break-after: always; background: url("../images/image00002.png")')
    css = z.read("OEBPS/styles/style0001.css").decode()
    font = next((n for n in z.namelist() if n.endswith(".ttf")), "no font")
    if f'url("../fonts/{posixpath.basename(font)}")' not in css or 'url("../images/image00002.png")' not in css:
        fail(f"stylesheet references: {css}")
    expect("font", z.read(font), FONT)
    if any(b"kindle:" in z.read(n) or b"aid=" in z.read(n) for n in docs) or "kindle:" in css:
        fail("Amazon markup left over")
    opf = z.read("OEBPS/content.opf").decode()
    for s in ('href="images/image00001.jpg" media-type="image/jpeg" properties="cover-image"', 'properties="svg"',
              "<dc:title>KF8 Bóok</dc:title>", "<dc:creator>Jane Author</dc:creator>"):
        if s not in opf:
            fail(f"not in content.opf: {s}")
    print(f"OK {epub_path}: {len(words)} words, {len(docs)} XML files")


if __name__ == "__main__":
    main(sys.argv[1])
