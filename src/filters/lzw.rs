//! LZWDecode (ISO 32000-1, 7.4.4).

use crate::error::{Error, Result};

const CLEAR: u16 = 256;
const EOD: u16 = 257;
const MAX_ENTRIES: usize = 4096;
const NO_PREFIX: u16 = u16::MAX;

#[derive(Clone, Copy)]
struct Entry {
    prefix: u16,
    byte: u8,
    first: u8,
    len: u32,
}

/// Decodes LZW data. `early_change` corresponds to `/EarlyChange 1` (the
/// default): the code width grows one code earlier than strictly needed.
pub(crate) fn decode(input: &[u8], early_change: bool, limit: usize) -> Result<Vec<u8>> {
    let mut table: Vec<Entry> = Vec::with_capacity(MAX_ENTRIES);
    for b in 0..=255u8 {
        table.push(Entry {
            prefix: NO_PREFIX,
            byte: b,
            first: b,
            len: 1,
        });
    }
    // Placeholders for CLEAR and EOD.
    let placeholder = Entry {
        prefix: NO_PREFIX,
        byte: 0,
        first: 0,
        len: 0,
    };
    table.push(placeholder);
    table.push(placeholder);

    let mut out = Vec::with_capacity(input.len() * 3);
    let mut code_len = 9u32;
    let mut prev: Option<u16> = None;
    let mut bit_buf: u32 = 0;
    let mut bit_count = 0u32;
    let mut bytes = input.iter();

    loop {
        while bit_count < code_len {
            let Some(&b) = bytes.next() else {
                return Ok(out); // Missing EOD is tolerated.
            };
            bit_buf = (bit_buf << 8) | u32::from(b);
            bit_count += 8;
        }
        let code = ((bit_buf >> (bit_count - code_len)) & ((1 << code_len) - 1)) as u16;
        bit_count -= code_len;

        match code {
            CLEAR => {
                table.truncate(258);
                code_len = 9;
                prev = None;
                continue;
            }
            EOD => return Ok(out),
            _ => {}
        }

        let next = table.len();
        let ci = usize::from(code);
        if ci < next {
            emit(&table, code, &mut out, limit)?;
            if let Some(p) = prev {
                if next < MAX_ENTRIES {
                    let pe = table[usize::from(p)];
                    table.push(Entry {
                        prefix: p,
                        byte: table[ci].first,
                        first: pe.first,
                        len: pe.len + 1,
                    });
                }
            }
        } else if ci == next && next < MAX_ENTRIES {
            let Some(p) = prev else {
                return Err(corrupt());
            };
            let pe = table[usize::from(p)];
            table.push(Entry {
                prefix: p,
                byte: pe.first,
                first: pe.first,
                len: pe.len + 1,
            });
            emit(&table, code, &mut out, limit)?;
        } else {
            return if out.is_empty() { Err(corrupt()) } else { Ok(out) };
        }
        prev = Some(code);

        let threshold = table.len() + usize::from(early_change);
        if threshold >= (1 << code_len) && code_len < 12 {
            code_len += 1;
        }
    }
}

fn emit(table: &[Entry], code: u16, out: &mut Vec<u8>, limit: usize) -> Result<()> {
    let entry = table[usize::from(code)];
    if entry.len == 0 {
        return Err(corrupt());
    }
    let len = entry.len as usize;
    if out.len() + len > limit {
        return Err(Error::LimitExceeded("decoded stream size"));
    }
    let start = out.len();
    out.resize(start + len, 0);
    let mut idx = start + len;
    let mut c = code;
    loop {
        let e = table[usize::from(c)];
        idx -= 1;
        out[idx] = e.byte;
        if e.prefix == NO_PREFIX || idx == start {
            break;
        }
        c = e.prefix;
    }
    Ok(())
}

fn corrupt() -> Error {
    Error::Filter {
        filter: "LZWDecode",
        message: "invalid code",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_example() {
        // ISO 32000-1, 7.4.4.2: "-----A---B" encodes to these bytes.
        let encoded = [0x80, 0x0B, 0x60, 0x50, 0x22, 0x0C, 0x0C, 0x85, 0x01];
        assert_eq!(decode(&encoded, true, usize::MAX).unwrap(), b"-----A---B");
    }

    /// Minimal LZW encoder used to round-trip test the decoder.
    fn encode(data: &[u8], early_change: bool) -> Vec<u8> {
        use std::collections::HashMap;
        let mut dict: HashMap<Vec<u8>, u16> = (0..=255u8).map(|b| (vec![b], u16::from(b))).collect();
        let mut next = 258usize;
        let mut code_len = 9u32;
        let mut bits: u64 = 0;
        let mut nbits = 0u32;
        let mut out = Vec::new();
        let put = |code: u16, len: u32, bits: &mut u64, nbits: &mut u32, out: &mut Vec<u8>| {
            *bits = (*bits << len) | u64::from(code);
            *nbits += len;
            while *nbits >= 8 {
                out.push((*bits >> (*nbits - 8)) as u8);
                *nbits -= 8;
            }
        };
        put(CLEAR, code_len, &mut bits, &mut nbits, &mut out);
        let mut w: Vec<u8> = Vec::new();
        for &c in data {
            let mut wc = w.clone();
            wc.push(c);
            if dict.contains_key(&wc) {
                w = wc;
            } else {
                put(dict[&w], code_len, &mut bits, &mut nbits, &mut out);
                if next < 4096 {
                    dict.insert(wc, next as u16);
                    next += 1;
                    // The decoder's table lags one entry behind the encoder's.
                    if next + usize::from(early_change) > (1 << code_len) && code_len < 12 {
                        code_len += 1;
                    }
                } else {
                    put(CLEAR, code_len, &mut bits, &mut nbits, &mut out);
                    dict.retain(|k, _| k.len() == 1);
                    next = 258;
                    code_len = 9;
                }
                w = vec![c];
            }
        }
        if !w.is_empty() {
            put(dict[&w], code_len, &mut bits, &mut nbits, &mut out);
        }
        put(EOD, code_len, &mut bits, &mut nbits, &mut out);
        if nbits > 0 {
            out.push((bits << (8 - nbits)) as u8);
        }
        out
    }

    #[test]
    fn round_trip_with_table_resets() {
        let data: Vec<u8> = (0..50_000u32)
            .map(|i| b"the quick brown fox "[(i as usize * 7) % 20] ^ (i % 3) as u8)
            .collect();
        for early in [true, false] {
            let encoded = encode(&data, early);
            assert_eq!(decode(&encoded, early, usize::MAX).unwrap(), data);
        }
    }

    #[test]
    fn limit_is_enforced() {
        let data = vec![b'x'; 10_000];
        let encoded = encode(&data, true);
        assert!(matches!(decode(&encoded, true, 100), Err(Error::LimitExceeded(_))));
    }
}
