//! Minimal zlib/DEFLATE decoder, used for the embedded fonts of KF8 books.

/// Decode a zlib stream, refusing to produce more than `limit` bytes.
pub fn zlib(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    let (&cmf, &flg) = (data.first()?, data.get(1)?);
    if cmf & 0x0F != 8 || (cmf as u16 * 256 + flg as u16) % 31 != 0 || flg & 0x20 != 0 {
        return None;
    }
    let mut r = Reader { data: &data[2..], pos: 0, acc: 0, n: 0 };
    let mut out = Vec::new();
    loop {
        let last = r.bits(1)? == 1;
        match r.bits(2)? {
            0 => stored(&mut r, &mut out, limit)?,
            1 => {
                let mut lens = [8u8; 288];
                lens[144..256].fill(9);
                lens[256..280].fill(7);
                block(&mut r, &Huffman::new(&lens), &Huffman::new(&[5; 30]), &mut out, limit)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut r)?;
                block(&mut r, &lit, &dist, &mut out, limit)?;
            }
            _ => return None,
        }
        if last {
            return Some(out);
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    n: u32,
}

impl Reader<'_> {
    fn bits(&mut self, count: u32) -> Option<u32> {
        while self.n < count {
            self.acc |= (*self.data.get(self.pos)? as u32) << self.n;
            self.pos += 1;
            self.n += 8;
        }
        let v = self.acc & ((1 << count) - 1);
        self.acc >>= count;
        self.n -= count;
        Some(v)
    }
}

/// Canonical Huffman code: number of codes of each length, and the symbols
/// in code order.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lens: &[u8]) -> Self {
        let mut counts = [0u16; 16];
        let mut symbols = Vec::new();
        for len in 1..16u8 {
            for (sym, _) in lens.iter().enumerate().filter(|(_, &l)| l == len) {
                counts[len as usize] += 1;
                symbols.push(sym as u16);
            }
        }
        Huffman { counts, symbols }
    }

    fn decode(&self, r: &mut Reader) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= r.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return self.symbols.get((index + code - first) as usize).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

fn stored(r: &mut Reader, out: &mut Vec<u8>, limit: usize) -> Option<()> {
    // Discard the rest of the current byte; whole bytes are never buffered.
    r.acc = 0;
    r.n = 0;
    let head = r.data.get(r.pos..r.pos + 4)?;
    let len = u16::from_le_bytes([head[0], head[1]]);
    if len != !u16::from_le_bytes([head[2], head[3]]) || out.len() + len as usize > limit {
        return None;
    }
    r.pos += 4;
    out.extend_from_slice(r.data.get(r.pos..r.pos + len as usize)?);
    r.pos += len as usize;
    Some(())
}

fn dynamic_tables(r: &mut Reader) -> Option<(Huffman, Huffman)> {
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let nlit = r.bits(5)? as usize + 257;
    let ndist = r.bits(5)? as usize + 1;
    let ncode = r.bits(4)? as usize + 4;
    let mut code_lens = [0u8; 19];
    for &i in &ORDER[..ncode] {
        code_lens[i] = r.bits(3)? as u8;
    }
    let codes = Huffman::new(&code_lens);
    let mut lens: Vec<u8> = Vec::with_capacity(nlit + ndist);
    while lens.len() < nlit + ndist {
        let (value, repeat) = match codes.decode(r)? {
            sym @ 0..=15 => (sym as u8, 1),
            16 => (*lens.last()?, 3 + r.bits(2)?),
            17 => (0, 3 + r.bits(3)?),
            _ => (0, 11 + r.bits(7)?),
        };
        lens.extend(std::iter::repeat_n(value, repeat as usize));
    }
    if lens.len() != nlit + ndist {
        return None;
    }
    Some((Huffman::new(&lens[..nlit]), Huffman::new(&lens[nlit..])))
}

fn block(r: &mut Reader, lit: &Huffman, dist: &Huffman, out: &mut Vec<u8>, limit: usize) -> Option<()> {
    use crate::zip::{DIST_BASE, DIST_EXTRA, LEN_BASE, LEN_EXTRA};
    loop {
        let sym = lit.decode(r)? as usize;
        match sym {
            0..=255 => out.push(sym as u8),
            256 => return Some(()),
            _ => {
                let i = sym - 257;
                let len = *LEN_BASE.get(i)? as usize + r.bits(LEN_EXTRA[i] as u32)? as usize;
                let d = dist.decode(r)? as usize;
                let back = *DIST_BASE.get(d)? as usize + r.bits(DIST_EXTRA[d] as u32)? as usize;
                let from = out.len().checked_sub(back)?;
                for k in from..from + len {
                    out.push(out[k]);
                }
            }
        }
        if out.len() > limit {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_our_own_deflate() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * i / 7 % 251) as u8).collect();
        let mut z = vec![0x78, 0x9C];
        z.extend(crate::zip::deflate(&data));
        assert_eq!(zlib(&z, 5000).unwrap(), data);
        assert!(zlib(&z, 4999).is_none(), "limit is enforced");
        assert!(zlib(&z[..z.len() / 2], 5000).is_none(), "truncation is detected");
    }

    #[test]
    fn decodes_dynamic_huffman_blocks() {
        // Python: zlib.compress(b"".join(b"%d," % (i * i) for i in range(400)), 9)
        let z = include_bytes!("../tests/data/dynamic.zlib");
        let expected: String = (0..400).map(|i| format!("{},", i * i)).collect();
        assert_eq!(zlib(z, 1 << 20).unwrap(), expected.as_bytes());
    }
}
