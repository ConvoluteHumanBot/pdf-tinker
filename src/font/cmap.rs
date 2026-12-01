//! CMap parsing (ISO 32000-1, 9.7.5 and 9.10.3): `ToUnicode` maps and
//! embedded character-code-to-CID maps.

use std::collections::HashMap;

use crate::lexer::{Lexer, Token, decode_hex_string};

use super::glyph_list;

/// A parsed CMap. One structure serves both purposes: code→Unicode
/// (`bf*` operators) and code→CID (`cid*` operators).
#[derive(Debug, Default, Clone)]
pub(crate) struct CMap {
    /// `(byte length, low, high)`.
    codespaces: Vec<(u8, u32, u32)>,
    uni_single: HashMap<u32, Box<str>>,
    /// `(low, high, UTF-16 destination for low)`.
    uni_ranges: Vec<(u32, u32, Vec<u16>)>,
    /// `(low, high, explicit destinations)`.
    uni_arrays: Vec<(u32, u32, Vec<Box<str>>)>,
    cid_single: HashMap<u32, u32>,
    /// `(low, high, CID for low)`.
    cid_ranges: Vec<(u32, u32, u32)>,
}

/// Upper bound on entries read from one CMap (hostile input protection).
const MAX_ENTRIES: usize = 1 << 20;

impl CMap {
    pub(crate) fn parse(data: &[u8]) -> CMap {
        let mut cmap = CMap::default();
        let mut lx = Lexer::new(data);
        let mut entries = 0usize;
        while let Some(tok) = lx.next_token() {
            let Token::Keyword(kw) = tok else { continue };
            match kw {
                b"begincodespacerange" => {
                    while let Some((lo, hi)) = hex_pair(&mut lx, b"endcodespacerange") {
                        if let (Some((len, lo)), Some((_, hi))) = (code_value(&lo), code_value(&hi)) {
                            cmap.codespaces.push((len, lo, hi));
                        }
                    }
                }
                b"beginbfchar" => {
                    while let Some((src, dst)) = pair_with_dest(&mut lx, b"endbfchar") {
                        entries += 1;
                        if entries > MAX_ENTRIES {
                            return cmap;
                        }
                        if let (Some((_, code)), Some(text)) = (code_value(&src), dest_text(&dst)) {
                            cmap.uni_single.insert(code, text.into_boxed_str());
                        }
                    }
                }
                b"beginbfrange" => {
                    while let Some(lo) = hex_or_end(&mut lx, b"endbfrange") {
                        let Some(Token::HexString(hi)) = lx.next_token() else {
                            break;
                        };
                        // Read the destination first so malformed ranges are skipped whole.
                        let dest = match lx.next_token() {
                            Some(Token::HexString(dst)) => RangeDest::Base(utf16_units(&decode_hex_string(dst))),
                            Some(Token::ArrayStart) => {
                                let mut items = Vec::new();
                                while let Some(t) = lx.next_token() {
                                    if t == Token::ArrayEnd {
                                        break;
                                    }
                                    items.push(dest_text(&Dest::from_token(t)).unwrap_or_default().into_boxed_str());
                                }
                                RangeDest::List(items)
                            }
                            _ => break,
                        };
                        let (Some((_, lo)), Some((_, hi))) = (code_value(&lo), code_value(&decode_hex_string(hi)))
                        else {
                            continue;
                        };
                        if hi < lo {
                            continue;
                        }
                        entries += 1;
                        if entries > MAX_ENTRIES {
                            return cmap;
                        }
                        match dest {
                            RangeDest::Base(units) => cmap.uni_ranges.push((lo, hi, units)),
                            RangeDest::List(items) => cmap.uni_arrays.push((lo, hi, items)),
                        }
                    }
                }
                b"begincidchar" => {
                    while let Some(src) = hex_or_end(&mut lx, b"endcidchar") {
                        let Some(Token::Integer(cid)) = lx.next_token() else {
                            break;
                        };
                        if let (Some((_, code)), Ok(cid)) = (code_value(&src), u32::try_from(cid)) {
                            cmap.cid_single.insert(code, cid);
                        }
                    }
                }
                b"begincidrange" => {
                    while let Some(lo) = hex_or_end(&mut lx, b"endcidrange") {
                        let Some(Token::HexString(hi)) = lx.next_token() else {
                            break;
                        };
                        let Some(Token::Integer(cid)) = lx.next_token() else {
                            break;
                        };
                        if let (Some((_, lo)), Some((_, hi)), Ok(cid)) =
                            (code_value(&lo), code_value(&decode_hex_string(hi)), u32::try_from(cid))
                        {
                            if lo <= hi {
                                cmap.cid_ranges.push((lo, hi, cid));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        cmap.codespaces.sort_by_key(|&(len, _, _)| len);
        cmap
    }

    /// `true` if the CMap defines code space ranges.
    pub(crate) fn has_codespaces(&self) -> bool {
        !self.codespaces.is_empty()
    }

    /// Reads the next character code from `bytes[pos..]` according to the
    /// code space ranges. Returns `(code, byte length)`.
    pub(crate) fn next_code(&self, bytes: &[u8], pos: usize) -> (u32, usize) {
        let rest = &bytes[pos..];
        for &(len, lo, hi) in &self.codespaces {
            let len = usize::from(len);
            if len <= rest.len() {
                let code = be(&rest[..len]);
                if (lo..=hi).contains(&code) {
                    return (code, len);
                }
            }
        }
        // No matching range: consume the shortest code length.
        let len = self
            .codespaces
            .first()
            .map_or(1, |&(l, _, _)| usize::from(l))
            .min(rest.len())
            .max(1);
        (be(&rest[..len.min(rest.len())]), len)
    }

    /// Appends the Unicode text for `code`. Returns `false` if unmapped.
    pub(crate) fn unicode(&self, code: u32, out: &mut String) -> bool {
        if let Some(s) = self.uni_single.get(&code) {
            out.push_str(s);
            return true;
        }
        for (lo, hi, dst) in &self.uni_ranges {
            if (*lo..=*hi).contains(&code) {
                let mut units = dst.clone();
                if let Some(last) = units.last_mut() {
                    *last = last.wrapping_add((code - lo) as u16);
                }
                let start = out.len();
                out.extend(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
                return out.len() > start;
            }
        }
        for (lo, hi, items) in &self.uni_arrays {
            if (*lo..=*hi).contains(&code) {
                if let Some(s) = items.get((code - lo) as usize) {
                    out.push_str(s);
                    return !s.is_empty();
                }
            }
        }
        false
    }

    /// The CID for `code`, if mapped.
    pub(crate) fn cid(&self, code: u32) -> Option<u32> {
        if let Some(&cid) = self.cid_single.get(&code) {
            return Some(cid);
        }
        self.cid_ranges
            .iter()
            .find(|(lo, hi, _)| (*lo..=*hi).contains(&code))
            .map(|(lo, _, cid)| cid + (code - lo))
    }
}

/// A `bfrange` destination.
enum RangeDest {
    /// UTF-16 text for the first code; the last unit is incremented per code.
    Base(Vec<u16>),
    /// One explicit destination per code.
    List(Vec<Box<str>>),
}

/// A `bfchar` destination: a hex string (UTF-16BE) or a glyph name.
enum Dest {
    Hex(Vec<u8>),
    Name(Vec<u8>),
    Other,
}

impl Dest {
    fn from_token(t: Token<'_>) -> Dest {
        match t {
            Token::HexString(h) => Dest::Hex(decode_hex_string(h)),
            Token::Name(n) => Dest::Name(n.to_vec()),
            _ => Dest::Other,
        }
    }
}

fn dest_text(dest: &Dest) -> Option<String> {
    match dest {
        Dest::Hex(bytes) => {
            if bytes.len() == 1 {
                return Some(char::from(bytes[0]).to_string());
            }
            let s: String = char::decode_utf16(utf16_units(bytes))
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            (!s.is_empty()).then_some(s)
        }
        Dest::Name(n) => glyph_list::lookup(n),
        Dest::Other => None,
    }
}

fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    if bytes.len() == 1 {
        return vec![u16::from(bytes[0])];
    }
    bytes
        .chunks(2)
        .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]))
        .collect()
}

fn be(bytes: &[u8]) -> u32 {
    bytes.iter().take(4).fold(0u32, |acc, &b| acc << 8 | u32::from(b))
}

/// `(byte length, value)` of a source code given as hex bytes (1-4 bytes).
fn code_value(bytes: &[u8]) -> Option<(u8, u32)> {
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    Some((bytes.len() as u8, be(bytes)))
}

/// Reads a hex string, or returns `None` at the `end` keyword / end of input.
fn hex_or_end(lx: &mut Lexer<'_>, end: &[u8]) -> Option<Vec<u8>> {
    loop {
        match lx.next_token()? {
            Token::HexString(h) => return Some(decode_hex_string(h)),
            Token::Keyword(k) if k == end => return None,
            Token::Keyword(_) => return None,
            _ => continue,
        }
    }
}

fn hex_pair(lx: &mut Lexer<'_>, end: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let lo = hex_or_end(lx, end)?;
    let hi = hex_or_end(lx, end)?;
    Some((lo, hi))
}

fn pair_with_dest(lx: &mut Lexer<'_>, end: &[u8]) -> Option<(Vec<u8>, Dest)> {
    let src = hex_or_end(lx, end)?;
    let dst = Dest::from_token(lx.next_token()?);
    Some((src, dst))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TO_UNICODE: &[u8] = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Adobe-Identity-UCS def /CMapType 2 def
1 begincodespacerange <0000> <FFFF> endcodespacerange
3 beginbfchar <0001> <0048> <0002> <0069> <0003> /eacute endbfchar
2 beginbfrange <0010> <0012> <0041> <0020> <0021> [<00660069> <D83DDE00>] endbfrange
endcmap CMapName currentdict /CMap defineresource pop end end";

    fn text(cmap: &CMap, code: u32) -> Option<String> {
        let mut s = String::new();
        cmap.unicode(code, &mut s).then_some(s)
    }

    #[test]
    fn to_unicode_mappings() {
        let cmap = CMap::parse(TO_UNICODE);
        assert_eq!(text(&cmap, 1).as_deref(), Some("H"));
        assert_eq!(text(&cmap, 2).as_deref(), Some("i"));
        assert_eq!(text(&cmap, 3).as_deref(), Some("é"));
        assert_eq!(text(&cmap, 0x11).as_deref(), Some("B"));
        assert_eq!(text(&cmap, 0x20).as_deref(), Some("fi"));
        assert_eq!(text(&cmap, 0x21).as_deref(), Some("😀"));
        assert_eq!(text(&cmap, 0x99), None);
    }

    #[test]
    fn code_space_decides_code_length() {
        let cmap = CMap::parse(b"2 begincodespacerange <00> <80> <8140> <9FFC> endcodespacerange");
        let bytes = [0x41, 0x81, 0x40, 0x42];
        assert_eq!(cmap.next_code(&bytes, 0), (0x41, 1));
        assert_eq!(cmap.next_code(&bytes, 1), (0x8140, 2));
        assert_eq!(cmap.next_code(&bytes, 3), (0x42, 1));
    }

    #[test]
    fn cid_mappings() {
        let cmap = CMap::parse(
            b"1 begincodespacerange <0000> <FFFF> endcodespacerange
              1 begincidrange <0100> <01FF> 500 endcidrange
              1 begincidchar <0005> 7 endcidchar",
        );
        assert_eq!(cmap.cid(0x0105), Some(505));
        assert_eq!(cmap.cid(5), Some(7));
        assert_eq!(cmap.cid(6), None);
    }

    #[test]
    fn garbage_does_not_panic() {
        let _ = CMap::parse(b"beginbfrange <01> beginbfchar <> <0041> endbfchar begincidrange <FF> <00> 1");
        let _ = CMap::parse(b"1 begincodespacerange <0000000000> <FF> endcodespacerange");
    }
}
