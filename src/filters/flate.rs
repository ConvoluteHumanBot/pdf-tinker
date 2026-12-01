//! DEFLATE (RFC 1951) decoder with optional zlib (RFC 1950) wrapper.

use std::sync::OnceLock;

use crate::error::{Error, Result};

const FAST_BITS: u32 = 10;
const FAST_SIZE: usize = 1 << FAST_BITS;
const MAX_SYMBOLS: usize = 288;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];
const CODE_LENGTH_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn corrupt(message: &'static str) -> Error {
    Error::Filter {
        filter: "FlateDecode",
        message,
    }
}

/// LSB-first bit reader over a byte slice.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    count: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            buf: 0,
            count: 0,
        }
    }

    #[inline]
    fn refill(&mut self) {
        while self.count <= 56 {
            let Some(&b) = self.data.get(self.pos) else {
                break;
            };
            self.buf |= u64::from(b) << self.count;
            self.pos += 1;
            self.count += 8;
        }
    }

    /// Returns the next `n` bits without consuming them (zero padded past
    /// the end of the input).
    #[inline]
    fn peek(&mut self, n: u32) -> u64 {
        if self.count < n {
            self.refill();
        }
        self.buf & ((1u64 << n) - 1)
    }

    #[inline]
    fn consume(&mut self, n: u32) -> Result<()> {
        if n > self.count {
            return Err(corrupt("unexpected end of data"));
        }
        self.buf >>= n;
        self.count -= n;
        Ok(())
    }

    #[inline]
    fn bits(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.peek(n);
        self.consume(n)?;
        Ok(v as u32)
    }

    /// Discards bits up to the next byte boundary and hands the buffered
    /// whole bytes back to the byte stream.
    fn align_to_byte(&mut self) {
        let r = self.count % 8;
        self.buf >>= r;
        self.count -= r;
        self.pos -= (self.count / 8) as usize;
        self.buf = 0;
        self.count = 0;
    }
}

/// Canonical Huffman decoder with a direct lookup table for short codes.
struct Huffman {
    /// Indexed by the next `FAST_BITS` input bits: `symbol << 4 | length`,
    /// or 0 if the code is longer than `FAST_BITS`.
    fast: [u16; FAST_SIZE],
    counts: [u16; 16],
    symbols: [u16; MAX_SYMBOLS],
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[usize::from(l)] += 1;
        }
        counts[0] = 0;

        let mut left: i32 = 1;
        for &count in &counts[1..] {
            left <<= 1;
            left -= i32::from(count);
            if left < 0 {
                return Err(corrupt("over-subscribed Huffman code"));
            }
        }

        let mut offsets = [0u16; 16];
        for len in 1..15 {
            offsets[len + 1] = offsets[len] + counts[len];
        }
        let mut symbols = [0u16; MAX_SYMBOLS];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                let slot = &mut offsets[usize::from(l)];
                symbols[usize::from(*slot)] = sym as u16;
                *slot += 1;
            }
        }

        let mut next_code = [0u32; 16];
        let mut code = 0u32;
        for bits in 1..16 {
            code = (code + u32::from(counts[bits - 1])) << 1;
            next_code[bits] = code;
        }
        let mut fast = [0u16; FAST_SIZE];
        for (sym, &l) in lengths.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let len = u32::from(l);
            let c = next_code[len as usize];
            next_code[len as usize] += 1;
            if len <= FAST_BITS {
                let reversed = c.reverse_bits() >> (32 - len);
                let entry = ((sym as u16) << 4) | len as u16;
                let mut i = reversed as usize;
                while i < FAST_SIZE {
                    fast[i] = entry;
                    i += 1 << len;
                }
            }
        }
        Ok(Huffman { fast, counts, symbols })
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16> {
        let bits = br.peek(15) as u32;
        let entry = self.fast[(bits as usize) & (FAST_SIZE - 1)];
        if entry != 0 {
            br.consume(u32::from(entry & 15))?;
            return Ok(entry >> 4);
        }
        // Slow path: walk the canonical code one bit at a time.
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..16u32 {
            code |= ((bits >> (len - 1)) & 1) as i32;
            let count = i32::from(self.counts[len as usize]);
            if code - count < first {
                br.consume(len)?;
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(corrupt("invalid Huffman code"))
    }
}

fn fixed_tables() -> &'static (Huffman, Huffman) {
    static TABLES: OnceLock<(Huffman, Huffman)> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut lit = [0u8; 288];
        lit[..144].fill(8);
        lit[144..256].fill(9);
        lit[256..280].fill(7);
        lit[280..].fill(8);
        let dist = [5u8; 30];
        (
            Huffman::new(&lit).expect("fixed literal table is valid"),
            Huffman::new(&dist).expect("fixed distance table is valid"),
        )
    })
}

/// Decodes zlib-wrapped or raw DEFLATE data, producing at most `limit` bytes.
///
/// Truncated or corrupt streams return the data decoded so far when at
/// least one byte was produced, because damaged-but-mostly-readable
/// streams are common in real PDFs.
pub(crate) fn inflate(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let body = match input {
        [cmf, flg, rest @ ..]
            if cmf & 0x0F == 8 && cmf >> 4 <= 7 && (u16::from(*cmf) << 8 | u16::from(*flg)) % 31 == 0 =>
        {
            if flg & 0x20 != 0 {
                return Err(corrupt("preset dictionaries are not supported"));
            }
            rest
        }
        _ => input, // Raw DEFLATE without zlib header.
    };
    let mut out = Vec::with_capacity(body.len().saturating_mul(4).min(limit).min(1 << 24));
    match inflate_raw(body, &mut out, limit) {
        Ok(()) => Ok(out),
        Err(e @ Error::LimitExceeded(_)) => Err(e),
        Err(e) if out.is_empty() => Err(e),
        Err(_) => Ok(out),
    }
}

fn inflate_raw(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<()> {
    let mut br = BitReader::new(data);
    loop {
        let last = br.bits(1)?;
        match br.bits(2)? {
            0 => stored_block(&mut br, out, limit)?,
            1 => {
                let (lit, dist) = fixed_tables();
                huffman_block(&mut br, out, limit, lit, dist)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                huffman_block(&mut br, out, limit, &lit, &dist)?;
            }
            _ => return Err(corrupt("invalid block type")),
        }
        if last == 1 {
            return Ok(());
        }
    }
}

fn stored_block(br: &mut BitReader<'_>, out: &mut Vec<u8>, limit: usize) -> Result<()> {
    br.align_to_byte();
    let header = br
        .data
        .get(br.pos..br.pos + 4)
        .ok_or_else(|| corrupt("truncated stored block"))?;
    let len = usize::from(u16::from_le_bytes([header[0], header[1]]));
    let nlen = u16::from_le_bytes([header[2], header[3]]);
    if len as u16 != !nlen {
        return Err(corrupt("stored block length mismatch"));
    }
    br.pos += 4;
    if out.len() + len > limit {
        return Err(Error::LimitExceeded("decoded stream size"));
    }
    let available = br.data.len() - br.pos;
    let take = len.min(available);
    out.extend_from_slice(&br.data[br.pos..br.pos + take]);
    br.pos += take;
    if take < len {
        return Err(corrupt("truncated stored block"));
    }
    Ok(())
}

fn dynamic_tables(br: &mut BitReader<'_>) -> Result<(Huffman, Huffman)> {
    let hlit = br.bits(5)? as usize + 257;
    let hdist = br.bits(5)? as usize + 1;
    let hclen = br.bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(corrupt("too many length or distance codes"));
    }
    let mut cl_lengths = [0u8; 19];
    for &idx in &CODE_LENGTH_ORDER[..hclen] {
        cl_lengths[idx] = br.bits(3)? as u8;
    }
    let cl = Huffman::new(&cl_lengths)?;

    let total = hlit + hdist;
    let mut lengths = [0u8; 286 + 30];
    let mut i = 0;
    while i < total {
        let sym = cl.decode(br)?;
        let (value, repeat) = match sym {
            0..=15 => (sym as u8, 1),
            16 => {
                let prev = *lengths[..i]
                    .last()
                    .ok_or_else(|| corrupt("repeat with no previous length"))?;
                (prev, 3 + br.bits(2)? as usize)
            }
            17 => (0, 3 + br.bits(3)? as usize),
            18 => (0, 11 + br.bits(7)? as usize),
            _ => return Err(corrupt("invalid code length symbol")),
        };
        if i + repeat > total {
            return Err(corrupt("code lengths overflow"));
        }
        lengths[i..i + repeat].fill(value);
        i += repeat;
    }
    if lengths[256] == 0 {
        return Err(corrupt("missing end-of-block code"));
    }
    Ok((Huffman::new(&lengths[..hlit])?, Huffman::new(&lengths[hlit..total])?))
}

fn huffman_block(br: &mut BitReader<'_>, out: &mut Vec<u8>, limit: usize, lit: &Huffman, dist: &Huffman) -> Result<()> {
    loop {
        let sym = lit.decode(br)?;
        if sym < 256 {
            if out.len() >= limit {
                return Err(Error::LimitExceeded("decoded stream size"));
            }
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Ok(());
        }
        let li = usize::from(sym - 257);
        if li >= LEN_BASE.len() {
            return Err(corrupt("invalid length symbol"));
        }
        let len = usize::from(LEN_BASE[li]) + br.bits(u32::from(LEN_EXTRA[li]))? as usize;
        let ds = usize::from(dist.decode(br)?);
        if ds >= DIST_BASE.len() {
            return Err(corrupt("invalid distance symbol"));
        }
        let distance = usize::from(DIST_BASE[ds]) + br.bits(u32::from(DIST_EXTRA[ds]))? as usize;
        if distance > out.len() {
            return Err(corrupt("distance too far back"));
        }
        if out.len() + len > limit {
            return Err(Error::LimitExceeded("decoded stream size"));
        }
        let start = out.len() - distance;
        if distance >= len {
            out.extend_from_within(start..start + len);
        } else {
            // Overlapping copy (run-length style): byte by byte.
            for k in 0..len {
                let b = out[start + k];
                out.push(b);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::deflate::{compress_to_vec, compress_to_vec_zlib};

    /// Deterministic pseudo-random generator for test data.
    fn xorshift(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    fn sample_inputs() -> Vec<Vec<u8>> {
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        let mut inputs = vec![
            Vec::new(),
            b"a".to_vec(),
            b"hello hello hello hello".to_vec(),
            vec![0u8; 100_000],
        ];
        // Random bytes (incompressible: exercises stored blocks).
        inputs.push((0..70_000).map(|_| xorshift(&mut seed) as u8).collect());
        // Text-like data with a small alphabet (dynamic Huffman, long matches).
        inputs.push(
            (0..200_000)
                .map(|_| b"abcdefgh  \n"[(xorshift(&mut seed) % 11) as usize])
                .collect(),
        );
        inputs
    }

    #[test]
    fn matches_reference_implementation_at_all_levels() {
        for input in sample_inputs() {
            for level in [0u8, 1, 6, 9] {
                let zlib = compress_to_vec_zlib(&input, level);
                assert_eq!(inflate(&zlib, usize::MAX).unwrap(), input, "zlib level {level}");
                let raw = compress_to_vec(&input, level);
                assert_eq!(inflate(&raw, usize::MAX).unwrap(), input, "raw level {level}");
            }
        }
    }

    #[test]
    fn output_limit_is_enforced() {
        let zlib = compress_to_vec_zlib(&vec![0u8; 1 << 20], 9);
        assert_eq!(inflate(&zlib, 1000), Err(Error::LimitExceeded("decoded stream size")));
    }

    #[test]
    fn truncated_stream_returns_partial_output() {
        let input: Vec<u8> = (0..10_000u32).flat_map(|i| i.to_le_bytes()).collect();
        let zlib = compress_to_vec_zlib(&input, 6);
        let partial = inflate(&zlib[..zlib.len() / 2], usize::MAX).unwrap();
        assert!(!partial.is_empty());
        assert!(input.starts_with(&partial));
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(inflate(&[0xFF; 64], usize::MAX).is_err());
        let mut seed = 42;
        for _ in 0..2000 {
            let len = (xorshift(&mut seed) % 64) as usize;
            let data: Vec<u8> = (0..len).map(|_| xorshift(&mut seed) as u8).collect();
            let _ = inflate(&data, 1 << 20);
        }
    }
}
