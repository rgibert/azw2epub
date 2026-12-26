#!/usr/bin/env python3
"""Generate synthetic KF8 books for testing azw2epub: a standalone .azw3 and a
hybrid .azw with a MOBI 6 book in front.

Covers what Amazon's tools write: files cut into skeletons and fragments,
stylesheet and SVG flows, base 32 links (also to elements that have no id),
compressed and obfuscated fonts, nested contents and the guide.

Usage: make_azw3.py OUTDIR
"""
import os
import struct
import sys
import zlib

from make_mobi import FAKE_JPEG, make_records, palmdoc_compress, png_1x1, write_pdb

NONE = 0xFFFFFFFF
FONT = b"\x00\x01\x00\x00" + b"not really a font " * 200
DIGITS = "0123456789ABCDEFGHIJKLMNOPQRSTUV"


def b32(n, width):
    s = ""
    while n:
        n, d = divmod(n, 32)
        s = DIGITS[d] + s
    return s.rjust(width, "0")


def varint(n):
    out = [n & 0x7F | 0x80]
    while n > 0x7F:
        n >>= 7
        out.insert(0, n & 0x7F)
    return bytes(out)


def font_record(data):
    key = bytes(range(7, 27))
    body = bytearray(zlib.compress(data, 9))
    for i in range(min(1040, len(body))):
        body[i] ^= key[i % len(key)]
    head = b"FONT" + struct.pack(">IIIII", len(data), 3, 24 + len(key), len(key), 24)
    return head + key + bytes(body)


# ---------- index tables ----------
class Strings:
    def __init__(self):
        self.data = b""

    def add(self, s):
        at = len(self.data)
        b = s.encode()
        self.data += varint(len(b)) + b
        return at


def indx(count, idxt, body, tagx_at=0, strings=0):
    head = bytearray(192)
    head[0:4] = b"INDX"
    struct.pack_into(">I", head, 4, 192)
    struct.pack_into(">III", head, 20, idxt, count, 65001)
    struct.pack_into(">I", head, 52, strings)
    struct.pack_into(">I", head, 180, tagx_at)
    return bytes(head) + body


def index_records(tags, entries, strings=None, per_record=3):
    """`tags` is [(tag, values per entry, mask)], `entries` is
    [(name, {tag: [values]})]."""
    tagx = b"".join(struct.pack("BBBB", t, n, m, 0) for t, n, m in tags) + b"\x00\x00\x00\x01"
    tagx = b"TAGX" + struct.pack(">II", 12 + len(tagx), 1) + tagx
    records = []
    for i in range(0, len(entries), per_record):
        body, offsets = b"", []
        for name, values in entries[i:i + per_record]:
            control, sizes, data = 0, b"", b""
            for tag, n, mask in tags:
                if tag not in values:
                    continue
                v = b"".join(varint(x) for x in values[tag])
                count = len(values[tag]) // n
                shift = (mask & -mask).bit_length() - 1
                if bin(mask).count("1") > 1 and count >= mask >> shift:
                    control |= mask  # all bits set: the size in bytes follows
                    sizes += varint(len(v))
                else:
                    control |= count << shift
                data += v
            offsets.append(192 + len(body))
            body += bytes([len(name)]) + name + bytes([control]) + sizes + data
        body += b"\x00" * (-len(body) % 4)
        idxt = 192 + len(body)
        body += b"IDXT" + b"".join(struct.pack(">H", o) for o in offsets)
        records.append(indx(len(offsets), idxt, body))
    pool = [strings.data] if strings else []
    return [indx(len(records), 0, tagx, 192, len(pool))] + records + pool


# ---------- book ----------
SENTENCE = "The quick brown fox — “jumps” over the lazy dög. "


def source_files():
    """[(skeleton head, [fragments], skeleton tail)]; {L:name} is a link to
    the position marked {A:name}."""
    head = ('<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml">'
            '<head><title>File %d</title><link rel="stylesheet" type="text/css" href="kindle:flow:0001?mime=text/css"/>'
            '</head><body class="main" aid="%s">')
    files = []
    for i in range(1, 4):
        frags = [f'{{A:ch{i}}}<h1 aid="A{i}">Chapter {i}</h1>\n<p aid="B{i}">{SENTENCE * 3}</p>']
        for j in range(4):
            frags.append(f'<p class="x" aid="C{i}{j}">{i}.{j} {SENTENCE * 20}</p>')
        if i == 1:
            frags.append('<p>{A:here}Go to <a href="{L:mid3}">the middle of 3</a>, <a href="{L:ch2}">chapter 2</a>, '
                         '<a href="{L:here}">here</a>, <a href="kindle:pos:fid:VVVV:off:0000000000">nowhere</a>.</p>')
        if i == 2:
            frags.append('<p>Red: <img src="kindle:embed:0002?mime=image/png" data-AmznRemoved="x"/> '
                         'missing: <img src="kindle:embed:00VV?mime=image/png"/> '
                         'plain: <img alt="dot" src="kindle:flow:0002?mime=image/svg+xml"/></p>'
                         '<div><img src="kindle:flow:0003?mime=image/svg+xml"/></div>')
            frags.append('<div data-AmznPageBreak="always" style="background: url(kindle:embed:0002?mime=image/png)">'
                         'AT&amp;T &lt;tag&gt;</div>')
        if i == 3:
            frags.insert(3, '{A:mid3}<p aid="MID">MIDDLE OF THREE</p>{A:sec}<h2 id="sec">Section 3.1</h2>')
        files.append((head % (i, f"D{i}"), frags, "</body></html>"))
    return files


CSS = ("@font-face { font-family: Test; src: url(kindle:embed:%s) }\n"
       "h1 { font-family: Test }\n.x { background: url(kindle:embed:0002?mime=image/png) }\n")
SVG_PLAIN = '<?xml version="1.0"?><svg viewbox="0 0 2 2"><circle cx="1" cy="1" r="1"/></svg>'
SVG_IMAGE = '<svg viewbox="0 0 2 2"><image width="2" height="2" xlink:href="kindle:embed:0002?mime=image/png"/></svg>'


def build_text():
    """Lay out flow 0, then fill in the links, which don't change its size."""
    out, skeletons, fragments, marks = b"", [], [], {}

    def add(text):
        # Marks are positions in the reassembled file.
        nonlocal out
        while "{A:" in text:
            before, rest = text.split("{A:", 1)
            name, after = rest.split("}", 1)
            marks[name] = (len(fragments), len(link_size(before).encode()))
            text = before + after
        text = link_size(text)
        out += text.encode()
        return len(text.encode())

    def link_size(text):
        while "{L:" in text:
            before, rest = text.split("{L:", 1)
            name, after = rest.split("}", 1)
            text = f"{before}<<{name:<36}>>{after}"
        return text

    for head, frags, tail in source_files():
        start = len(out)
        skeleton = (head + tail).encode()
        out += skeleton
        skeletons.append((len(frags), start, len(skeleton)))
        insert = start + len(head.encode())
        for f in frags:
            size = add(f)
            fragments.append((insert, size))
            insert += size
    for name, (frag, off) in marks.items():
        link = f"kindle:pos:fid:{b32(frag, 4)}:off:{b32(off, 10)}"
        placeholder = f"<<{name:<36}>>"
        assert len(link) <= len(placeholder)
        # Pad inside the tag, after the attribute's closing quote.
        out = out.replace((placeholder + '"').encode(), (link + '"' + " " * (len(placeholder) - len(link))).encode())
    assert b"<<" not in out
    return out, skeletons, fragments, marks


def kf8_records(resources, font):
    text, skeletons, fragments, marks = build_text()
    flows = [text] + [s.encode() for s in (CSS % b32(font, 4), SVG_PLAIN, SVG_IMAGE)]
    raw = b"".join(flows)
    records = [palmdoc_compress(raw[i:i + 4096]) for i in range(0, len(raw), 4096)]
    n_text = len(records)

    def append(recs):
        at = 1 + len(records)
        records.extend(recs)
        return at

    strings = Strings()
    frag_at = append(index_records(
        [(2, 1, 1), (3, 1, 2), (4, 1, 4), (6, 2, 8)],
        [(b"%010d" % pos, {2: [strings.add("P-//*[@aid='X']")], 3: [0], 4: [i], 6: [0, size]})
         for i, (pos, size) in enumerate(fragments)], strings))
    skel_at = append(index_records(
        [(1, 1, 3), (6, 2, 12)],
        # Amazon's tools write these values twice.
        [(b"SKEL%010d" % i, {1: [n, n], 6: [start, size, start, size]})
         for i, (n, start, size) in enumerate(skeletons)]))
    strings = Strings()

    def toc(title, mark, level, **links):
        return {3: [strings.add(title)], 4: [level], 6: list(marks[mark]), **{int(k[1:]): [v] for k, v in links.items()}}
    ncx_at = append(index_records(
        [(3, 1, 1), (4, 1, 2), (6, 2, 4), (21, 1, 8), (22, 1, 16), (23, 1, 32)],
        [(b"000", toc("Chapter 1", "ch1", 0)), (b"001", toc("Chapter 2", "ch2", 0)),
         (b"002", toc("Chapter 3 &amp; last", "ch3", 0, t22=3, t23=4)),
         (b"003", toc("Middle", "mid3", 1, t21=2)), (b"004", toc("Section", "sec", 1, t21=2))], strings))
    strings = Strings()
    guide_at = append(index_records(
        [(1, 1, 1), (6, 2, 2)], [(b"text", {1: [strings.add("Beginning")], 6: list(marks["ch1"])})], strings))
    fdst, pos = b"FDST" + struct.pack(">II", 12, len(flows)), 0
    for f in flows:
        fdst += struct.pack(">II", pos, pos + len(f))
        pos += len(f)
    fdst_at = append([fdst])
    first_resource = append(resources) if resources else NONE

    exth = b""
    items = [(100, b"Jane Author"), (503, "KF8 Bóok".encode()), (524, b"en"), (201, struct.pack(">I", 0))]
    for t, v in items:
        exth += struct.pack(">II", t, 8 + len(v)) + v
    exth = b"EXTH" + struct.pack(">II", 12 + len(exth), len(items)) + exth
    exth += b"\x00" * (-len(exth) % 4)
    rec0 = bytearray(16 + 264)
    struct.pack_into(">HHIHHHH", rec0, 0, 2, 0, len(raw), n_text, 4096, 0, 0)
    rec0[16:20] = b"MOBI"
    struct.pack_into(">IIIII", rec0, 20, 264, 2, 65001, 1, 8)
    struct.pack_into(">I", rec0, 108, first_resource)
    struct.pack_into(">I", rec0, 128, 0x40)
    struct.pack_into(">II", rec0, 192, fdst_at, len(flows))
    struct.pack_into(">IIIII", rec0, 244, ncx_at, frag_at, skel_at, NONE, guide_at)
    return [bytes(rec0) + exth] + records


if __name__ == "__main__":
    outdir = sys.argv[1]
    os.makedirs(outdir, exist_ok=True)
    resources = [FAKE_JPEG, png_1x1(), font_record(FONT)]
    end = [b"\xe9\x8e\r\n"]
    write_pdb(os.path.join(outdir, "kf8.azw3"), "KF8", kf8_records(resources, font=3) + end)
    # In a hybrid file, the MOBI 6 book holds the shared images; here the font
    # is only in the KF8 book. Its number carries on from the MOBI 6 book's
    # records, counting the two that follow the images.
    mobi6 = make_records(2, "utf8", images=resources[:2], hybrid=True)
    write_pdb(os.path.join(outdir, "hybrid.azw"), "Hybrid", mobi6 + [b"BOUNDARY"] + kf8_records(resources[2:], font=5) + end)
    print("ok")
