//! KF8 index tables (INDX records): the tagged, variable-width tables that
//! describe a book's files, fragments, table of contents and guide.

use crate::mobi::{be16, be32, Book, Result};

/// A tag's definition from the TAGX section.
struct TagDef {
    tag: u8,
    values_per_entry: usize,
    mask: u8,
    end_of_byte: bool,
}

pub struct Entry {
    pub ident: Vec<u8>,
    tags: Vec<(u8, Vec<u32>)>,
}

impl Entry {
    /// The `i`th value of a tag.
    pub fn get(&self, tag: u8, i: usize) -> Option<usize> {
        self.tags.iter().find(|(t, _)| *t == tag)?.1.get(i).map(|&v| v as usize)
    }
}

pub struct Index<'a> {
    pub entries: Vec<Entry>,
    /// Records of the string pool that entries refer to.
    strings: Vec<&'a [u8]>,
}

impl Index<'_> {
    /// Look up a string by its pool offset (record number, then position).
    pub fn string(&self, offset: usize) -> Option<&[u8]> {
        let rec = self.strings.get(offset >> 16)?;
        let mut pos = offset & 0xFFFF;
        let len = varint(rec, &mut pos)? as usize;
        rec.get(pos..pos + len)
    }
}

/// Forward-encoded variable length integer: 7 bits per byte, most significant
/// first, with the high bit marking the last byte.
fn varint(d: &[u8], pos: &mut usize) -> Option<u32> {
    let mut v = 0u32;
    for _ in 0..4 {
        let b = *d.get(*pos)?;
        *pos += 1;
        v = v << 7 | (b & 0x7F) as u32;
        if b & 0x80 != 0 {
            break;
        }
    }
    Some(v)
}

pub fn read(book: &Book, rec: usize) -> Result<Index<'_>> {
    let get = |i: usize| -> Result<&[u8]> {
        book.record(i).filter(|d| d.starts_with(b"INDX")).ok_or_else(|| "missing or invalid INDX record".into())
    };
    let head = get(rec)?;
    let count = be32(head, 24)? as usize;
    let string_records = be32(head, 52)? as usize;

    let mut tagx = be32(head, 180)? as usize;
    if head.get(tagx..tagx + 4) != Some(b"TAGX") {
        tagx = head.windows(4).position(|w| w == b"TAGX").ok_or("index has no TAGX section")?;
    }
    let tagx_len = be32(head, tagx + 4)? as usize;
    let control_bytes = be32(head, tagx + 8)? as usize;
    let defs: Vec<TagDef> = head
        .get(tagx + 12..tagx + tagx_len)
        .ok_or("index has a truncated TAGX section")?
        .chunks_exact(4)
        .map(|c| TagDef { tag: c[0], values_per_entry: c[1] as usize, mask: c[2], end_of_byte: c[3] == 1 })
        .collect();

    // Some books write entry names through a substitution table (code page
    // 65002): each byte indexes a list of UTF-16 characters.
    let mut charmap: Option<&[u8]> = None;
    if be32(head, 28)? == 65002 {
        let (n, at) = (be32(head, 168)? as usize, be32(head, 176)? as usize);
        if head.get(at..at + 4) == Some(b"ORDT") {
            charmap = head.get(at + 4..at + 4 + n * 2);
        }
    }

    let mut entries = Vec::new();
    for i in rec + 1..=rec + count {
        let d = get(i)?;
        let idxt = be32(d, 20)? as usize;
        let n = be32(d, 24)? as usize;
        for j in 0..n {
            let start = be16(d, idxt + 4 + j * 2)? as usize;
            let end = if j + 1 < n { be16(d, idxt + 6 + j * 2)? as usize } else { idxt };
            let e = d.get(start..end).ok_or("index entry out of range")?;
            let len = *e.first().ok_or("empty index entry")? as usize;
            let mut ident = e.get(1..1 + len).ok_or("index entry name out of range")?.to_vec();
            if let Some(map) = charmap {
                for b in &mut ident {
                    *b = map.get(*b as usize * 2 + 1).copied().unwrap_or(b'?');
                }
            }
            let tags = read_tags(&e[1 + len..], control_bytes, &defs).ok_or("corrupt index entry")?;
            entries.push(Entry { ident, tags });
        }
    }
    let strings = (0..string_records).map_while(|i| book.record(rec + count + 1 + i)).collect();
    Ok(Index { entries, strings })
}

fn read_tags(d: &[u8], control_bytes: usize, defs: &[TagDef]) -> Option<Vec<(u8, Vec<u32>)>> {
    enum Size {
        Values(usize),
        Bytes(usize),
    }
    let mut pos = control_bytes;
    let mut control = 0;
    let mut present = Vec::new();
    for def in defs {
        if def.end_of_byte {
            control += 1;
            continue;
        }
        let bits = d.get(control)? & def.mask;
        if bits == 0 {
            continue;
        }
        // A multi-bit field with every bit set means that the values' total
        // size in bytes follows; otherwise the field is the entry count.
        let size = if bits == def.mask && def.mask.count_ones() > 1 {
            Size::Bytes(varint(d, &mut pos)? as usize)
        } else {
            Size::Values((bits >> def.mask.trailing_zeros()) as usize * def.values_per_entry)
        };
        present.push((def.tag, size));
    }
    let mut tags = Vec::new();
    for (tag, size) in present {
        let mut values = Vec::new();
        match size {
            Size::Values(n) => {
                for _ in 0..n {
                    values.push(varint(d, &mut pos)?);
                }
            }
            Size::Bytes(n) => {
                let end = pos + n;
                while pos < end {
                    values.push(varint(d, &mut pos)?);
                }
            }
        }
        tags.push((tag, values));
    }
    Some(tags)
}
