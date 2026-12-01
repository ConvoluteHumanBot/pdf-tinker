//! CFF (Compact Font Format) font programs: just enough to map glyph ids to
//! glyph names through the charset, and from there to Unicode.
//!
//! Only name-keyed fonts carry glyph names. CID-keyed fonts map glyphs to
//! CIDs, whose meaning depends on an external character collection, so they
//! yield nothing here.

use std::collections::HashMap;

use super::bytes::{slice, u8_at, u16_at, uint_at};
use super::glyph_list;

/// Top DICT operators used here.
const OP_CHARSET: u16 = 15;
const OP_ENCODING: u16 = 16;
const OP_CHARSTRINGS: u16 = 17;
const OP_ROS: u16 = 1230; // 12 30: marks a CID-keyed font.

/// The parts of a name-keyed CFF font used for text extraction.
struct Parsed<'a> {
    data: &'a [u8],
    top: HashMap<u16, Vec<f64>>,
    strings: Vec<&'a [u8]>,
    /// Glyph name of each glyph id (index = gid).
    names: Vec<Option<&'a [u8]>>,
}

impl<'a> Parsed<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        if u8_at(data, 0)? != 1 {
            return None; // Only CFF version 1 is used in PDF.
        }
        let header_size = usize::from(u8_at(data, 2)?);
        let (_names, pos) = index(data, header_size)?;
        let (top_dicts, pos) = index(data, pos)?;
        let (strings, _) = index(data, pos)?;
        let top = parse_dict(top_dicts.first()?);
        if top.contains_key(&OP_ROS) {
            return None;
        }
        let charstrings = offset(&top, OP_CHARSTRINGS)?;
        let num_glyphs = usize::from(u16_at(data, charstrings)?);
        let sids = charset(data, offset(&top, OP_CHARSET).unwrap_or(0), num_glyphs)?;
        let mut parsed = Parsed {
            data,
            top,
            strings,
            names: Vec::new(),
        };
        parsed.names = sids.iter().map(|&sid| parsed.sid_name(sid)).collect();
        Some(parsed)
    }

    fn sid_name(&self, sid: u16) -> Option<&'a [u8]> {
        if sid < 391 {
            standard_string(sid).map(str::as_bytes)
        } else {
            self.strings.get(usize::from(sid - 391)).copied()
        }
    }

    /// The font's built-in encoding as code → glyph name. Predefined
    /// encodings yield nothing: Standard is already the PDF default, and
    /// Expert glyphs are not mapped.
    fn builtin_encoding(&self) -> Vec<Option<&'a [u8]>> {
        let mut out = vec![None; 256];
        let off = offset(&self.top, OP_ENCODING).unwrap_or(0);
        if off <= 1 {
            return out;
        }
        let d = self.data;
        let Some(format) = u8_at(d, off) else { return out };
        let mut pos = off + 1;
        let code_gid = |code: usize, gid: usize, out: &mut Vec<Option<&'a [u8]>>| {
            if let (Some(slot), Some(name)) = (out.get_mut(code), self.names.get(gid).copied().flatten()) {
                *slot = Some(name);
            }
        };
        match format & 0x7F {
            0 => {
                let n = usize::from(u8_at(d, pos).unwrap_or(0));
                for i in 0..n {
                    let Some(code) = u8_at(d, pos + 1 + i) else { break };
                    code_gid(usize::from(code), i + 1, &mut out);
                }
                pos += 1 + n;
            }
            1 => {
                let ranges = usize::from(u8_at(d, pos).unwrap_or(0));
                pos += 1;
                let mut gid = 1;
                for _ in 0..ranges {
                    let (Some(first), Some(left)) = (u8_at(d, pos), u8_at(d, pos + 1)) else {
                        break;
                    };
                    pos += 2;
                    for k in 0..=usize::from(left) {
                        code_gid(usize::from(first) + k, gid, &mut out);
                        gid += 1;
                    }
                }
            }
            _ => return out,
        }
        // Supplements: extra codes mapped straight to glyph names.
        if format & 0x80 != 0 {
            let sups = usize::from(u8_at(d, pos).unwrap_or(0));
            for s in 0..sups {
                let rec = pos + 1 + 3 * s;
                let (Some(code), Some(sid)) = (u8_at(d, rec), u16_at(d, rec + 1)) else {
                    break;
                };
                out[usize::from(code)] = self.sid_name(sid);
            }
        }
        out
    }
}

/// Glyph id → Unicode text for a name-keyed CFF font. `None` if the data is
/// not CFF, is CID-keyed, or no glyph name maps to Unicode.
pub(crate) fn glyph_unicode(data: &[u8]) -> Option<HashMap<u16, Box<str>>> {
    let font = Parsed::parse(data)?;
    let mut map = HashMap::new();
    for (gid, name) in font.names.iter().enumerate().skip(1) {
        let Ok(gid) = u16::try_from(gid) else { break };
        if let Some(text) = name.and_then(glyph_list::lookup) {
            map.insert(gid, text.into_boxed_str());
        }
    }
    (!map.is_empty()).then_some(map)
}

/// Unicode for each single-byte code of a *simple* CFF font (Type1C).
///
/// A `/Differences` name wins when the font has a glyph of that name;
/// otherwise the font's built-in encoding is used. Entries the font cannot
/// resolve are `None`.
pub(crate) fn simple_unicode(data: &[u8], names: &[Option<Vec<u8>>]) -> Option<Vec<Option<Box<str>>>> {
    let font = Parsed::parse(data)?;
    let builtin = font.builtin_encoding();
    let out: Vec<Option<Box<str>>> = (0..256)
        .map(|code| {
            let diff = names
                .get(code)
                .and_then(Option::as_deref)
                .filter(|n| font.names.contains(&Some(*n)));
            let name = diff.or(builtin[code])?;
            glyph_list::lookup(name).map(String::into_boxed_str)
        })
        .collect();
    out.iter().any(Option::is_some).then_some(out)
}

fn offset(dict: &HashMap<u16, Vec<f64>>, op: u16) -> Option<usize> {
    let v = *dict.get(&op)?.first()?;
    (v >= 0.0 && v.fract() == 0.0).then_some(v as usize)
}

/// Reads an INDEX at `pos`. Returns its items and the position after it.
fn index(data: &[u8], pos: usize) -> Option<(Vec<&[u8]>, usize)> {
    let count = usize::from(u16_at(data, pos)?);
    if count == 0 {
        return Some((Vec::new(), pos + 2));
    }
    let off_size = usize::from(u8_at(data, pos + 2)?);
    let offsets = pos + 3;
    // Offsets are 1-based relative to the byte before the data.
    let data_start = offsets.checked_add((count + 1).checked_mul(off_size)?)? - 1;
    let mut items = Vec::with_capacity(count);
    let mut prev = uint_at(data, offsets, off_size)? as usize;
    for i in 1..=count {
        let next = uint_at(data, offsets + i * off_size, off_size)? as usize;
        let item = if next >= prev {
            slice(data, data_start + prev, next - prev)
        } else {
            None
        };
        items.push(item.unwrap_or(&[]));
        prev = next;
    }
    Some((items, data_start + prev))
}

/// Parses a DICT into operator → operands. Malformed bytes are skipped.
fn parse_dict(d: &[u8]) -> HashMap<u16, Vec<f64>> {
    let mut dict = HashMap::new();
    let mut operands: Vec<f64> = Vec::new();
    let mut i = 0;
    while let Some(&b0) = d.get(i) {
        match b0 {
            0..=21 => {
                let op = if b0 == 12 {
                    let Some(&b1) = d.get(i + 1) else { break };
                    i += 2;
                    1200 + u16::from(b1)
                } else {
                    i += 1;
                    u16::from(b0)
                };
                dict.insert(op, std::mem::take(&mut operands));
                continue;
            }
            28 => {
                let Some(v) = u16_at(d, i + 1) else { break };
                operands.push(f64::from(v as i16));
                i += 3;
            }
            29 => {
                let Some(v) = uint_at(d, i + 1, 4) else { break };
                operands.push(f64::from(v as i32));
                i += 5;
            }
            30 => {
                // Real number: nibbles until 0xF.
                let mut s = String::new();
                i += 1;
                'real: while let Some(&b) = d.get(i) {
                    i += 1;
                    for nibble in [b >> 4, b & 0xF] {
                        match nibble {
                            0..=9 => s.push(char::from(b'0' + nibble)),
                            0xA => s.push('.'),
                            0xB => s.push('E'),
                            0xC => s.push_str("E-"),
                            0xE => s.push('-'),
                            0xF => break 'real,
                            _ => {}
                        }
                    }
                }
                operands.push(s.parse().unwrap_or(0.0));
            }
            32..=246 => {
                operands.push(f64::from(i32::from(b0) - 139));
                i += 1;
            }
            247..=250 => {
                let Some(&b1) = d.get(i + 1) else { break };
                operands.push(f64::from((i32::from(b0) - 247) * 256 + i32::from(b1) + 108));
                i += 2;
            }
            251..=254 => {
                let Some(&b1) = d.get(i + 1) else { break };
                operands.push(f64::from(-(i32::from(b0) - 251) * 256 - i32::from(b1) - 108));
                i += 2;
            }
            _ => i += 1, // Reserved.
        }
        if operands.len() > 48 {
            operands.clear(); // The spec allows at most 48 operands.
        }
    }
    dict
}

/// Reads the charset: one SID per glyph id (glyph 0 is always .notdef).
fn charset(data: &[u8], off: usize, num_glyphs: usize) -> Option<Vec<u16>> {
    if num_glyphs == 0 {
        return Some(Vec::new());
    }
    match off {
        // Predefined ISOAdobe charset: glyph i has SID i.
        0 => return Some((0..num_glyphs.min(229) as u16).collect()),
        // Predefined Expert charsets: names we do not map.
        1 | 2 => return None,
        _ => {}
    }
    let mut sids = Vec::with_capacity(num_glyphs);
    sids.push(0);
    let format = u8_at(data, off)?;
    let mut pos = off + 1;
    match format {
        0 => {
            while sids.len() < num_glyphs {
                let Some(sid) = u16_at(data, pos) else { break };
                sids.push(sid);
                pos += 2;
            }
        }
        1 | 2 => {
            while sids.len() < num_glyphs {
                let Some(first) = u16_at(data, pos) else { break };
                let left = if format == 1 {
                    u8_at(data, pos + 2).map(u16::from)
                } else {
                    u16_at(data, pos + 2)
                };
                let Some(left) = left else { break };
                pos += if format == 1 { 3 } else { 4 };
                for k in 0..=left {
                    if sids.len() >= num_glyphs {
                        break;
                    }
                    sids.push(first.saturating_add(k));
                }
            }
        }
        _ => return None,
    }
    Some(sids)
}

/// Standard strings (CFF spec, Appendix A) for SIDs 0..=228. The remaining
/// standard SIDs (expert glyphs and font weights) carry no text we map.
fn standard_string(sid: u16) -> Option<&'static str> {
    match sid {
        0 => Some(".notdef"),
        8 => Some("quoteright"),
        64 => Some("quoteleft"),
        1..=95 => glyph_list::ASCII_NAMES.get(usize::from(sid) - 1).copied(),
        96..=149 => STANDARD_96.get(usize::from(sid) - 96).copied(),
        150..=228 => STANDARD_150.get(usize::from(sid) - 150).copied(),
        _ => None,
    }
}

const STANDARD_96: [&str; 54] = [
    "exclamdown",
    "cent",
    "sterling",
    "fraction",
    "yen",
    "florin",
    "section",
    "currency",
    "quotesingle",
    "quotedblleft",
    "guillemotleft",
    "guilsinglleft",
    "guilsinglright",
    "fi",
    "fl",
    "endash",
    "dagger",
    "daggerdbl",
    "periodcentered",
    "paragraph",
    "bullet",
    "quotesinglbase",
    "quotedblbase",
    "quotedblright",
    "guillemotright",
    "ellipsis",
    "perthousand",
    "questiondown",
    "grave",
    "acute",
    "circumflex",
    "tilde",
    "macron",
    "breve",
    "dotaccent",
    "dieresis",
    "ring",
    "cedilla",
    "hungarumlaut",
    "ogonek",
    "caron",
    "emdash",
    "AE",
    "ordfeminine",
    "Lslash",
    "Oslash",
    "OE",
    "ordmasculine",
    "ae",
    "dotlessi",
    "lslash",
    "oslash",
    "oe",
    "germandbls",
];

const STANDARD_150: [&str; 79] = [
    "onesuperior",
    "logicalnot",
    "mu",
    "trademark",
    "Eth",
    "onehalf",
    "plusminus",
    "Thorn",
    "onequarter",
    "divide",
    "brokenbar",
    "degree",
    "thorn",
    "threequarters",
    "twosuperior",
    "registered",
    "minus",
    "eth",
    "multiply",
    "threesuperior",
    "copyright",
    "Aacute",
    "Acircumflex",
    "Adieresis",
    "Agrave",
    "Aring",
    "Atilde",
    "Ccedilla",
    "Eacute",
    "Ecircumflex",
    "Edieresis",
    "Egrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Igrave",
    "Ntilde",
    "Oacute",
    "Ocircumflex",
    "Odieresis",
    "Ograve",
    "Otilde",
    "Scaron",
    "Uacute",
    "Ucircumflex",
    "Udieresis",
    "Ugrave",
    "Yacute",
    "Ydieresis",
    "Zcaron",
    "aacute",
    "acircumflex",
    "adieresis",
    "agrave",
    "aring",
    "atilde",
    "ccedilla",
    "eacute",
    "ecircumflex",
    "edieresis",
    "egrave",
    "iacute",
    "icircumflex",
    "idieresis",
    "igrave",
    "ntilde",
    "oacute",
    "ocircumflex",
    "odieresis",
    "ograve",
    "otilde",
    "scaron",
    "uacute",
    "ucircumflex",
    "udieresis",
    "ugrave",
    "yacute",
    "ydieresis",
    "zcaron",
];

/// Test helpers that build minimal CFF fonts.
#[cfg(test)]
pub(crate) mod build {
    fn index(items: &[&[u8]]) -> Vec<u8> {
        let mut out = (items.len() as u16).to_be_bytes().to_vec();
        if items.is_empty() {
            return out;
        }
        out.push(2); // offSize
        let mut off = 1u16;
        out.extend_from_slice(&off.to_be_bytes());
        for it in items {
            off += it.len() as u16;
            out.extend_from_slice(&off.to_be_bytes());
        }
        for it in items {
            out.extend_from_slice(it);
        }
        out
    }

    /// Encodes an integer DICT operand with the 5-byte form (simple, fixed size).
    fn int(v: i32) -> Vec<u8> {
        let mut out = vec![29];
        out.extend_from_slice(&v.to_be_bytes());
        out
    }

    /// A name-keyed CFF font whose glyphs (after .notdef) are named `names`.
    /// Standard names are encoded as standard SIDs, others as custom strings.
    /// `cid_keyed` adds a ROS operator.
    pub(crate) fn cff(names: &[&str], cid_keyed: bool) -> Vec<u8> {
        build(names, cid_keyed, None)
    }

    /// Like [`cff`], plus a built-in encoding (format 0): `codes[i]` is the
    /// code of glyph `i + 1`.
    pub(crate) fn cff_with_encoding(names: &[&str], codes: &[u8]) -> Vec<u8> {
        build(names, false, Some(codes))
    }

    fn build(names: &[&str], cid_keyed: bool, encoding: Option<&[u8]>) -> Vec<u8> {
        let mut strings: Vec<&[u8]> = Vec::new();
        let mut sids = Vec::new();
        for n in names {
            let standard = (0..=228u16).find(|&sid| super::standard_string(sid) == Some(*n));
            sids.push(standard.unwrap_or_else(|| {
                strings.push(n.as_bytes());
                391 + strings.len() as u16 - 1
            }));
        }
        let charstrings: Vec<&[u8]> = (0..=names.len()).map(|_| &[14u8][..]).collect(); // endchar
        let header = [1u8, 0, 4, 2];
        let name_index = index(&[b"Test"]);
        let string_index = index(&strings);
        let gsubr_index = index(&[]);
        // The Top DICT has a fixed size (5-byte operands), so offsets can be computed first.
        let top_len = 6 + 6 + if cid_keyed { 17 } else { 0 } + if encoding.is_some() { 6 } else { 0 };
        let top_index_len = 2 + 1 + 4 + top_len;
        let charset_off = header.len() + name_index.len() + top_index_len + string_index.len() + gsubr_index.len();
        let mut charset = vec![0u8]; // format 0
        for sid in &sids {
            charset.extend_from_slice(&sid.to_be_bytes());
        }
        let encoding_off = charset_off + charset.len();
        let encoding_data = encoding.map(|codes| {
            let mut e = vec![0u8, codes.len() as u8]; // format 0, nCodes
            e.extend_from_slice(codes);
            e
        });
        let charstrings_off = encoding_off + encoding_data.as_ref().map_or(0, Vec::len);
        let mut top = Vec::new();
        if cid_keyed {
            top.extend(int(391));
            top.extend(int(391));
            top.extend(int(0));
            top.extend([12, 30]);
        }
        top.extend(int(charset_off as i32));
        top.push(15);
        if encoding_data.is_some() {
            top.extend(int(encoding_off as i32));
            top.push(16);
        }
        top.extend(int(charstrings_off as i32));
        top.push(17);
        assert_eq!(top.len(), top_len);
        let mut out = header.to_vec();
        out.extend(name_index);
        out.extend(index(&[&top]));
        out.extend(string_index);
        out.extend(gsubr_index);
        out.extend(charset);
        out.extend(encoding_data.unwrap_or_default());
        out.extend(index(&charstrings));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::build::{cff, cff_with_encoding};
    use super::*;

    fn diff(entries: &[(usize, &str)]) -> Vec<Option<Vec<u8>>> {
        let mut v = vec![None; 256];
        for &(code, name) in entries {
            v[code] = Some(name.as_bytes().to_vec());
        }
        v
    }

    #[test]
    fn simple_font_builtin_encoding() {
        // Glyph 1 "alpha" at code 0x61, glyph 2 "eacute" at code 0x41.
        let font = cff_with_encoding(&["alpha", "eacute", "B"], &[0x61, 0x41, 0x42]);
        let out = simple_unicode(&font, &diff(&[])).unwrap();
        assert_eq!(out[0x61].as_deref(), Some("α"));
        assert_eq!(out[0x41].as_deref(), Some("é"));
        assert_eq!(out[0x42].as_deref(), Some("B"));
        assert_eq!(out[0x43], None);
    }

    #[test]
    fn simple_font_differences_override_builtin_when_glyph_exists() {
        let font = cff_with_encoding(&["alpha", "beta"], &[0x61, 0x62]);
        // Code 0x61 renamed to "beta" (exists in the font); 0x62 renamed to a
        // glyph the font lacks, so the built-in encoding is kept.
        let out = simple_unicode(&font, &diff(&[(0x61, "beta"), (0x62, "missing")])).unwrap();
        assert_eq!(out[0x61].as_deref(), Some("β"));
        assert_eq!(out[0x62].as_deref(), Some("β"));
    }

    #[test]
    fn simple_font_with_standard_encoding_adds_nothing() {
        // No Encoding operator: predefined Standard encoding, already the PDF default.
        assert!(simple_unicode(&cff(&["A"], false), &diff(&[])).is_none());
    }

    #[test]
    fn standard_and_custom_names() {
        let font = cff(&["H", "eacute", "uni20AC", "f_i", "g42"], false);
        let map = glyph_unicode(&font).unwrap();
        assert_eq!(map.get(&1).map(|s| &**s), Some("H"));
        assert_eq!(map.get(&2).map(|s| &**s), Some("é"));
        assert_eq!(map.get(&3).map(|s| &**s), Some("€"));
        assert_eq!(map.get(&4).map(|s| &**s), Some("fi"));
        assert_eq!(map.get(&5), None);
    }

    #[test]
    fn cid_keyed_fonts_have_no_names() {
        assert!(glyph_unicode(&cff(&["H"], true)).is_none());
    }

    #[test]
    fn standard_string_table() {
        assert_eq!(standard_string(1), Some("space"));
        assert_eq!(standard_string(8), Some("quoteright"));
        assert_eq!(standard_string(34), Some("A"));
        assert_eq!(standard_string(64), Some("quoteleft"));
        assert_eq!(standard_string(95), Some("asciitilde"));
        assert_eq!(standard_string(96), Some("exclamdown"));
        assert_eq!(standard_string(149), Some("germandbls"));
        assert_eq!(standard_string(150), Some("onesuperior"));
        assert_eq!(standard_string(228), Some("zcaron"));
        assert_eq!(standard_string(229), None);
    }

    #[test]
    fn dict_operand_encodings() {
        // 139 -> 0, 247 0 -> 108, 251 0 -> -108, 28 -> int16, 30 -> real, then op 17.
        let d = [139, 247, 0, 251, 0, 28, 0x01, 0x00, 30, 0x1A, 0x5F, 17];
        let dict = parse_dict(&d);
        assert_eq!(dict[&17], vec![0.0, 108.0, -108.0, 256.0, 1.5]);
    }

    #[test]
    fn charset_range_formats() {
        // Offset 0 is the predefined ISOAdobe charset: glyph i has SID i.
        assert_eq!(charset(&[], 0, 4), Some(vec![0, 1, 2, 3]));
        // Format 1: first SID 34 ("A"), 2 more glyphs -> A B C.
        let mut buf = vec![0u8; 3];
        buf.extend_from_slice(&[1, 0, 34, 2]);
        assert_eq!(charset(&buf, 3, 4), Some(vec![0, 34, 35, 36]));
        // Format 2: 16-bit nLeft.
        let mut buf2 = vec![0u8; 3];
        buf2.extend_from_slice(&[2, 0, 34, 0, 1]);
        assert_eq!(charset(&buf2, 3, 3), Some(vec![0, 34, 35]));
    }

    #[test]
    fn garbage_does_not_panic() {
        let base = cff(&["A", "B", "custom"], false);
        let mut seed = 11u64;
        for _ in 0..3000 {
            let mut f = base.clone();
            for _ in 0..3 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let i = (seed as usize) % f.len();
                f[i] = (seed >> 24) as u8;
            }
            let _ = glyph_unicode(&f);
        }
        for len in 0..base.len() {
            let _ = glyph_unicode(&base[..len]);
        }
    }
}
