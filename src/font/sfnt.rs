//! TrueType / OpenType (sfnt) font programs: just enough to map glyph ids
//! back to Unicode, from the `cmap` table (read in reverse) and the `post`
//! table's glyph names.

use std::collections::HashMap;

use super::bytes::{slice, u8_at, u16_at, u32_at};
use super::encoding::BaseEncoding;
use super::glyph_list;

/// Upper bound on character-to-glyph mappings read from one subtable.
const MAX_MAPPINGS: usize = 1 << 20;

/// The table directory of an sfnt font.
pub(crate) struct Sfnt<'a> {
    data: &'a [u8],
    tables: Vec<([u8; 4], usize, usize)>,
}

impl<'a> Sfnt<'a> {
    /// Parses the table directory. TrueType collections use their first font.
    pub(crate) fn parse(data: &'a [u8]) -> Option<Self> {
        let base = if data.starts_with(b"ttcf") {
            u32_at(data, 12)? as usize
        } else {
            0
        };
        let version = u32_at(data, base)?;
        // 1.0 (TrueType), 'true' (Apple TrueType), 'OTTO' (OpenType/CFF).
        if !matches!(version, 0x0001_0000 | 0x7472_7565 | 0x4F54_544F) {
            return None;
        }
        let count = usize::from(u16_at(data, base + 4)?);
        let mut tables = Vec::with_capacity(count.min(64));
        for i in 0..count {
            let rec = base + 12 + 16 * i;
            let Some(tag) = slice(data, rec, 4) else { break };
            let (Some(off), Some(len)) = (u32_at(data, rec + 8), u32_at(data, rec + 12)) else {
                break;
            };
            let (off, len) = (off as usize, len as usize);
            if slice(data, off, len).is_some() {
                tables.push(([tag[0], tag[1], tag[2], tag[3]], off, len));
            }
        }
        Some(Sfnt { data, tables })
    }

    pub(crate) fn table(&self, tag: &[u8; 4]) -> Option<&'a [u8]> {
        let &(_, off, len) = self.tables.iter().find(|(t, _, _)| t == tag)?;
        slice(self.data, off, len)
    }
}

/// Glyph id → Unicode text, from the Unicode `cmap` subtables, completed
/// with `post` glyph names. `None` if the font has neither.
pub(crate) fn glyph_unicode(data: &[u8]) -> Option<HashMap<u16, Box<str>>> {
    glyph_unicode_from(data, true)
}

/// `include_mac`: also invert the Mac Roman (1,0) subtable. Simple fonts
/// must not: their codes reach glyphs through that same subtable, so
/// reading it back would only reinterpret the code as Mac Roman.
fn glyph_unicode_from(data: &[u8], include_mac: bool) -> Option<HashMap<u16, Box<str>>> {
    let font = Sfnt::parse(data)?;
    let mut map = HashMap::new();
    if let Some(cmap) = font.table(b"cmap") {
        cmap_reverse(cmap, include_mac, &mut map);
    }
    if let Some(post) = font.table(b"post") {
        post_names(post, &mut map);
    }
    (!map.is_empty()).then_some(map)
}

/// How a cmap subtable's character codes are interpreted.
#[derive(Clone, Copy, PartialEq)]
enum Codes {
    Unicode,
    MacRoman,
}

fn is_private_use(c: char) -> bool {
    matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0x10FFFF)
}

/// Inverts the best Unicode-capable cmap subtables into `map` (gid → text).
fn cmap_reverse(cmap: &[u8], include_mac: bool, map: &mut HashMap<u16, Box<str>>) {
    let Some(count) = u16_at(cmap, 2) else { return };
    // (rank, subtable offset, code interpretation); lower rank = preferred.
    let mut subtables = Vec::new();
    for i in 0..usize::from(count) {
        let rec = 4 + 8 * i;
        let (Some(platform), Some(encoding), Some(off)) =
            (u16_at(cmap, rec), u16_at(cmap, rec + 2), u32_at(cmap, rec + 4))
        else {
            break;
        };
        let rank = match (platform, encoding) {
            (3, 10) | (0, 4) | (0, 6) => 0,
            (3, 1) | (0, 0..=3) => 1,
            (1, 0) if include_mac => 2,
            _ => continue, // Symbol (3,0) codes are not Unicode; others are unsupported.
        };
        let codes = if platform == 1 { Codes::MacRoman } else { Codes::Unicode };
        subtables.push((rank, off as usize, codes));
    }
    subtables.sort_by_key(|&(rank, _, _)| rank);
    for (_, off, codes) in subtables {
        let Some(sub) = cmap.get(off..) else { continue };
        for_each_mapping(sub, &mut |code, gid| {
            let ch = match codes {
                Codes::Unicode => char::from_u32(code),
                Codes::MacRoman => u8::try_from(code).ok().and_then(|c| BaseEncoding::MacRoman.char(c)),
            };
            let Some(ch) = ch.filter(|c| !c.is_control()) else {
                return;
            };
            match map.get(&gid) {
                None => {
                    map.insert(gid, ch.to_string().into_boxed_str());
                }
                // Prefer a real character over a private-use code point.
                Some(old) if old.chars().next().is_some_and(is_private_use) && !is_private_use(ch) => {
                    map.insert(gid, ch.to_string().into_boxed_str());
                }
                Some(_) => {}
            }
        });
    }
}

/// Calls `f(code, gid)` for every mapping of a cmap subtable (formats 0, 4,
/// 6 and 12). Unknown formats and truncated data end the iteration quietly.
fn for_each_mapping(sub: &[u8], f: &mut dyn FnMut(u32, u16)) {
    let mut budget = MAX_MAPPINGS;
    let mut emit = |code: u32, gid: u32, f: &mut dyn FnMut(u32, u16)| -> bool {
        if budget == 0 {
            return false;
        }
        budget -= 1;
        if let Ok(gid) = u16::try_from(gid) {
            if gid != 0 {
                f(code, gid);
            }
        }
        true
    };
    match u16_at(sub, 0) {
        Some(0) => {
            for code in 0..256u32 {
                let Some(gid) = u8_at(sub, 6 + code as usize) else {
                    return;
                };
                emit(code, u32::from(gid), f);
            }
        }
        Some(4) => {
            let Some(seg_x2) = u16_at(sub, 6).map(usize::from) else {
                return;
            };
            let (ends, starts) = (14, 16 + seg_x2);
            let (deltas, ranges) = (starts + seg_x2, starts + 2 * seg_x2);
            for s in 0..seg_x2 / 2 {
                let (Some(end), Some(start), Some(delta), Some(range)) = (
                    u16_at(sub, ends + 2 * s),
                    u16_at(sub, starts + 2 * s),
                    u16_at(sub, deltas + 2 * s),
                    u16_at(sub, ranges + 2 * s),
                ) else {
                    return;
                };
                if start > end {
                    continue;
                }
                for code in start..=end {
                    if code == 0xFFFF {
                        break;
                    }
                    let gid = if range == 0 {
                        (u32::from(code) + u32::from(delta)) & 0xFFFF
                    } else {
                        let addr = ranges + 2 * s + usize::from(range) + 2 * usize::from(code - start);
                        match u16_at(sub, addr) {
                            Some(0) => 0,
                            Some(g) => (u32::from(g) + u32::from(delta)) & 0xFFFF,
                            None => break,
                        }
                    };
                    if !emit(u32::from(code), gid, f) {
                        return;
                    }
                }
            }
        }
        Some(6) => {
            let (Some(first), Some(count)) = (u16_at(sub, 6), u16_at(sub, 8)) else {
                return;
            };
            for i in 0..u32::from(count) {
                let Some(gid) = u16_at(sub, 10 + 2 * i as usize) else {
                    return;
                };
                if !emit(u32::from(first) + i, u32::from(gid), f) {
                    return;
                }
            }
        }
        Some(12) => {
            let Some(groups) = u32_at(sub, 12) else { return };
            for g in 0..groups as usize {
                let rec = 16 + 12 * g;
                let (Some(start), Some(end), Some(start_gid)) =
                    (u32_at(sub, rec), u32_at(sub, rec + 4), u32_at(sub, rec + 8))
                else {
                    return;
                };
                if start > end || end > 0x10FFFF {
                    continue;
                }
                for code in start..=end {
                    let gid = start_gid.saturating_add(code - start);
                    if gid > 0xFFFF || !emit(code, gid, f) {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
}

/// Adds `post` glyph names for glyphs not mapped yet.
fn post_names(post: &[u8], map: &mut HashMap<u16, Box<str>>) {
    for (gid, name) in post_glyph_names(post) {
        if let std::collections::hash_map::Entry::Vacant(v) = map.entry(gid) {
            if let Some(text) = glyph_list::lookup(name) {
                v.insert(text.into_boxed_str());
            }
        }
    }
}

/// Glyph names from a `post` table (formats 1 and 2), as `(gid, name)`.
fn post_glyph_names(post: &[u8]) -> Vec<(u16, &[u8])> {
    let mut names = Vec::new();
    match u32_at(post, 0) {
        Some(0x0001_0000) => {
            for gid in 0..258u16 {
                if let Some(name) = mac_standard_name(usize::from(gid)) {
                    names.push((gid, name.as_bytes()));
                }
            }
        }
        Some(0x0002_0000) => {
            let Some(num_glyphs) = u16_at(post, 32) else {
                return names;
            };
            // Custom names: Pascal strings after the index array.
            let mut custom: Vec<&[u8]> = Vec::new();
            let mut pos = 34 + 2 * usize::from(num_glyphs);
            while let Some(len) = u8_at(post, pos) {
                let Some(name) = slice(post, pos + 1, usize::from(len)) else {
                    break;
                };
                custom.push(name);
                pos += 1 + usize::from(len);
            }
            for gid in 0..num_glyphs {
                let Some(idx) = u16_at(post, 34 + 2 * usize::from(gid)).map(usize::from) else {
                    break;
                };
                let name = if idx < 258 {
                    mac_standard_name(idx).map(str::as_bytes)
                } else {
                    custom.get(idx - 258).copied()
                };
                if let Some(name) = name {
                    names.push((gid, name));
                }
            }
        }
        _ => {} // Format 3 has no names; 2.5 is deprecated.
    }
    names
}

/// Unicode for each single-byte code of a *simple* TrueType font, derived
/// from its embedded program.
///
/// A code reaches a glyph through its `/Differences` glyph name (looked up
/// in the `post` table) or, for symbolic fonts, through the symbol (3,0) or
/// Mac (1,0) cmap. The glyph's text then comes from the Unicode cmap or its
/// `post` name. Entries the font cannot resolve are `None`.
pub(crate) fn simple_unicode(data: &[u8], names: &[Option<Vec<u8>>]) -> Option<Vec<Option<Box<str>>>> {
    let font = Sfnt::parse(data)?;
    // Glyph text must come from independent information (a Unicode cmap or
    // glyph names), never from the Mac subtable codes were looked up in.
    let by_gid = glyph_unicode_from(data, false)?;
    let code_gid = font.table(b"cmap").map(symbol_code_to_gid).unwrap_or_default();
    let post = font.table(b"post").map(post_glyph_names).unwrap_or_default();
    let name_gid: HashMap<&[u8], u16> = post.iter().map(|&(gid, name)| (name, gid)).collect();
    let out: Vec<Option<Box<str>>> = (0..256)
        .map(|code| {
            let by_name = names
                .get(code)
                .and_then(Option::as_deref)
                .and_then(|n| name_gid.get(n).copied());
            let gid = by_name.or_else(|| code_gid.get(code).copied().flatten())?;
            by_gid.get(&gid).cloned()
        })
        .collect();
    out.iter().any(Option::is_some).then_some(out)
}

/// Single-byte code → glyph id through the symbol (3,0) cmap (codes stored
/// as `0xF0xx`, `0xF1xx`, `0xF2xx` or plain bytes) or the Mac (1,0) cmap.
fn symbol_code_to_gid(cmap: &[u8]) -> Vec<Option<u16>> {
    let mut out = vec![None; 256];
    let Some(count) = u16_at(cmap, 2) else { return out };
    let mut symbol = Vec::new();
    let mut mac = Vec::new();
    for i in 0..usize::from(count) {
        let rec = 4 + 8 * i;
        let (Some(platform), Some(encoding), Some(off)) =
            (u16_at(cmap, rec), u16_at(cmap, rec + 2), u32_at(cmap, rec + 4))
        else {
            break;
        };
        match (platform, encoding) {
            (3, 0) => symbol.push(off as usize),
            (1, 0) => mac.push(off as usize),
            _ => {}
        }
    }
    for off in symbol.into_iter().chain(mac) {
        let Some(sub) = cmap.get(off..) else { continue };
        for_each_mapping(sub, &mut |code, gid| {
            let byte = match code >> 8 {
                0 => code,
                0xF0..=0xF2 => code & 0xFF,
                _ => return,
            } as usize;
            if out[byte].is_none() {
                out[byte] = Some(gid);
            }
        });
    }
    out
}

/// The 258 standard Macintosh glyph names used by `post` tables.
fn mac_standard_name(index: usize) -> Option<&'static str> {
    match index {
        0 => Some(".notdef"),
        1 | 2 => None, // .null, nonmarkingreturn
        3..=97 => glyph_list::ASCII_NAMES.get(index - 3).copied(),
        98..=257 => MAC_EXTRA.get(index - 98).copied(),
        _ => None,
    }
}

/// Standard Macintosh glyph names 98..=257.
const MAC_EXTRA: [&str; 160] = [
    "Adieresis",
    "Aring",
    "Ccedilla",
    "Eacute",
    "Ntilde",
    "Odieresis",
    "Udieresis",
    "aacute",
    "agrave",
    "acircumflex",
    "adieresis",
    "atilde",
    "aring",
    "ccedilla",
    "eacute",
    "egrave",
    "ecircumflex",
    "edieresis",
    "iacute",
    "igrave",
    "icircumflex",
    "idieresis",
    "ntilde",
    "oacute",
    "ograve",
    "ocircumflex",
    "odieresis",
    "otilde",
    "uacute",
    "ugrave",
    "ucircumflex",
    "udieresis",
    "dagger",
    "degree",
    "cent",
    "sterling",
    "section",
    "bullet",
    "paragraph",
    "germandbls",
    "registered",
    "copyright",
    "trademark",
    "acute",
    "dieresis",
    "notequal",
    "AE",
    "Oslash",
    "infinity",
    "plusminus",
    "lessequal",
    "greaterequal",
    "yen",
    "mu",
    "partialdiff",
    "summation",
    "product",
    "pi",
    "integral",
    "ordfeminine",
    "ordmasculine",
    "Omega",
    "ae",
    "oslash",
    "questiondown",
    "exclamdown",
    "logicalnot",
    "radical",
    "florin",
    "approxequal",
    "Delta",
    "guillemotleft",
    "guillemotright",
    "ellipsis",
    "nonbreakingspace",
    "Agrave",
    "Atilde",
    "Otilde",
    "OE",
    "oe",
    "endash",
    "emdash",
    "quotedblleft",
    "quotedblright",
    "quoteleft",
    "quoteright",
    "divide",
    "lozenge",
    "ydieresis",
    "Ydieresis",
    "fraction",
    "currency",
    "guilsinglleft",
    "guilsinglright",
    "fi",
    "fl",
    "daggerdbl",
    "periodcentered",
    "quotesinglbase",
    "quotedblbase",
    "perthousand",
    "Acircumflex",
    "Ecircumflex",
    "Aacute",
    "Edieresis",
    "Egrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Igrave",
    "Oacute",
    "Ocircumflex",
    "apple",
    "Ograve",
    "Uacute",
    "Ucircumflex",
    "Ugrave",
    "dotlessi",
    "circumflex",
    "tilde",
    "macron",
    "breve",
    "dotaccent",
    "ring",
    "cedilla",
    "hungarumlaut",
    "ogonek",
    "caron",
    "Lslash",
    "lslash",
    "Scaron",
    "scaron",
    "Zcaron",
    "zcaron",
    "brokenbar",
    "Eth",
    "eth",
    "Yacute",
    "yacute",
    "Thorn",
    "thorn",
    "minus",
    "multiply",
    "onesuperior",
    "twosuperior",
    "threesuperior",
    "onehalf",
    "onequarter",
    "threequarters",
    "franc",
    "Gbreve",
    "gbreve",
    "Idotaccent",
    "Scedilla",
    "scedilla",
    "Cacute",
    "cacute",
    "Ccaron",
    "ccaron",
    "dcroat",
];

/// Test helpers that build minimal sfnt fonts.
#[cfg(test)]
pub(crate) mod build {
    /// Assembles an sfnt file from `(tag, table data)` pairs.
    pub(crate) fn sfnt(tables: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0; 6]); // searchRange, entrySelector, rangeShift
        let mut offset = 12 + 16 * tables.len();
        let mut body = Vec::new();
        for (tag, data) in tables {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&0u32.to_be_bytes()); // checksum (ignored)
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
            while body.len() % 4 != 0 {
                body.push(0);
            }
            offset = 12 + 16 * tables.len() + body.len();
        }
        out.extend_from_slice(&body);
        out
    }

    fn be16(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_be_bytes());
    }

    /// A cmap table with one (platform, encoding) subtable in format 4,
    /// mapping each `(char, gid)` pair as its own segment.
    pub(crate) fn cmap_format4(platform: u16, encoding: u16, pairs: &[(u16, u16)]) -> Vec<u8> {
        cmap_multi(&[(platform, encoding, pairs)])
    }

    /// `(platform, encoding, (char, gid) pairs)` of one cmap subtable.
    pub(crate) type Subtable<'a> = (u16, u16, &'a [(u16, u16)]);

    /// A cmap table with several format-4 subtables.
    pub(crate) fn cmap_multi(subtables: &[Subtable<'_>]) -> Vec<u8> {
        let mut t = Vec::new();
        be16(&mut t, 0);
        be16(&mut t, subtables.len() as u16);
        let mut bodies = Vec::new();
        let mut offset = 4 + 8 * subtables.len();
        for &(platform, encoding, pairs) in subtables {
            let sub = format4(pairs);
            be16(&mut t, platform);
            be16(&mut t, encoding);
            t.extend_from_slice(&(offset as u32).to_be_bytes());
            offset += sub.len();
            bodies.extend(sub);
        }
        t.extend(bodies);
        t
    }

    fn format4(pairs: &[(u16, u16)]) -> Vec<u8> {
        let mut segs: Vec<(u16, u16)> = pairs.to_vec();
        segs.sort();
        segs.push((0xFFFF, 0)); // Required final segment.
        let n = segs.len() as u16;
        let mut sub = Vec::new();
        be16(&mut sub, 4);
        be16(&mut sub, 0); // length (patched below)
        be16(&mut sub, 0); // language
        be16(&mut sub, n * 2);
        sub.extend_from_slice(&[0; 6]); // searchRange, entrySelector, rangeShift
        for &(c, _) in &segs {
            be16(&mut sub, c); // endCode
        }
        be16(&mut sub, 0); // reservedPad
        for &(c, _) in &segs {
            be16(&mut sub, c); // startCode
        }
        for &(c, g) in &segs {
            be16(&mut sub, if c == 0xFFFF { 1 } else { g.wrapping_sub(c) }); // idDelta
        }
        for _ in &segs {
            be16(&mut sub, 0); // idRangeOffset
        }
        let len = sub.len() as u16;
        sub[2..4].copy_from_slice(&len.to_be_bytes());
        sub
    }

    /// A cmap table with one format-12 subtable from `(start, end, gid)` groups.
    pub(crate) fn cmap_format12(groups: &[(u32, u32, u32)]) -> Vec<u8> {
        let mut sub = Vec::new();
        be16(&mut sub, 12);
        be16(&mut sub, 0);
        sub.extend_from_slice(&((16 + 12 * groups.len()) as u32).to_be_bytes());
        sub.extend_from_slice(&0u32.to_be_bytes()); // language
        sub.extend_from_slice(&(groups.len() as u32).to_be_bytes());
        for &(s, e, g) in groups {
            for v in [s, e, g] {
                sub.extend_from_slice(&v.to_be_bytes());
            }
        }
        cmap_with(3, 10, sub)
    }

    fn cmap_with(platform: u16, encoding: u16, sub: Vec<u8>) -> Vec<u8> {
        let mut t = Vec::new();
        be16(&mut t, 0);
        be16(&mut t, 1);
        be16(&mut t, platform);
        be16(&mut t, encoding);
        t.extend_from_slice(&12u32.to_be_bytes());
        t.extend_from_slice(&sub);
        t
    }

    /// A version 2.0 post table naming glyphs by custom names (`None` = .notdef).
    pub(crate) fn post_v2(names: &[Option<&str>]) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(&0x0002_0000u32.to_be_bytes());
        t.extend_from_slice(&[0; 28]); // italicAngle .. maxMemType1
        be16(&mut t, names.len() as u16);
        let mut custom = Vec::new();
        for n in names {
            match n {
                None => be16(&mut t, 0),
                Some(name) => {
                    be16(&mut t, 258 + custom.len() as u16);
                    custom.push(*name);
                }
            }
        }
        for name in custom {
            t.push(name.len() as u8);
            t.extend_from_slice(name.as_bytes());
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;

    fn text(map: &HashMap<u16, Box<str>>, gid: u16) -> Option<&str> {
        map.get(&gid).map(|s| &**s)
    }

    fn names(entries: &[(usize, &str)]) -> Vec<Option<Vec<u8>>> {
        let mut v = vec![None; 256];
        for &(code, name) in entries {
            v[code] = Some(name.as_bytes().to_vec());
        }
        v
    }

    #[test]
    fn simple_symbolic_font_via_symbol_cmap_and_post() {
        // Symbolic font: code 0x41 -> 0xF041 -> gid 5, named "eacute" in post;
        // code 0x42 -> gid 6, which the Unicode cmap maps to 'Z'.
        let font = sfnt(&[
            (
                b"cmap",
                cmap_multi(&[(3, 0, &[(0xF041, 5), (0xF042, 6)]), (3, 1, &[(0x5A, 6)])]),
            ),
            (
                b"post",
                post_v2(&[None, None, None, None, None, Some("eacute"), Some("Z")]),
            ),
        ]);
        let out = simple_unicode(&font, &names(&[])).unwrap();
        assert_eq!(out[0x41].as_deref(), Some("é"));
        assert_eq!(out[0x42].as_deref(), Some("Z"));
        assert_eq!(out[0x43], None);
    }

    #[test]
    fn simple_font_differences_names_resolved_through_post() {
        // /Differences names code 7 "g7": post says gid 3 is "g7", cmap says gid 3 is 'K'.
        let font = sfnt(&[
            (b"cmap", cmap_format4(3, 1, &[(0x4B, 3)])),
            (b"post", post_v2(&[None, None, None, Some("g7")])),
        ]);
        let out = simple_unicode(&font, &names(&[(7, "g7")])).unwrap();
        assert_eq!(out[7].as_deref(), Some("K"));
    }

    #[test]
    fn simple_font_mac_cmap_is_not_read_back() {
        // Regression (real document): code 0x85 reaches gid 9 through the Mac
        // (1,0) cmap. Reading that cmap back would say 'Ö' (Mac Roman 0x85),
        // but the producer meant WinAnsi '…'. With no independent glyph
        // information the program must contribute nothing.
        let font = sfnt(&[(b"cmap", cmap_multi(&[(3, 0, &[(0xF085, 9)]), (1, 0, &[(0x85, 9)])]))]);
        assert!(simple_unicode(&font, &names(&[])).is_none());
        // Composite fonts may still use the Mac subtable (codes are glyph ids there).
        assert_eq!(text(&glyph_unicode(&font).unwrap(), 9), Some("Ö"));
    }

    #[test]
    fn simple_font_without_unicode_information_gives_nothing() {
        // Symbol cmap only, no post names: codes reach glyphs, glyphs have no text.
        let font = sfnt(&[(b"cmap", cmap_format4(3, 0, &[(0xF041, 5)]))]);
        assert!(simple_unicode(&font, &names(&[])).is_none());
    }

    #[test]
    fn format4_cmap_is_reversed() {
        let font = sfnt(&[(b"cmap", cmap_format4(3, 1, &[(0x48, 5), (0x69, 9), (0xE9, 12)]))]);
        let map = glyph_unicode(&font).unwrap();
        assert_eq!(text(&map, 5), Some("H"));
        assert_eq!(text(&map, 9), Some("i"));
        assert_eq!(text(&map, 12), Some("é"));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn format12_cmap_supports_astral_planes() {
        let font = sfnt(&[(b"cmap", cmap_format12(&[(0x41, 0x43, 10), (0x1F600, 0x1F600, 20)]))]);
        let map = glyph_unicode(&font).unwrap();
        assert_eq!(text(&map, 10), Some("A"));
        assert_eq!(text(&map, 12), Some("C"));
        assert_eq!(text(&map, 20), Some("😀"));
    }

    #[test]
    fn symbol_cmaps_are_ignored_but_mac_roman_is_decoded() {
        let symbol = sfnt(&[(b"cmap", cmap_format4(3, 0, &[(0xF041, 3)]))]);
        assert!(glyph_unicode(&symbol).is_none());
        // Mac Roman 0x8E is é.
        let mac = sfnt(&[(b"cmap", cmap_format4(1, 0, &[(0x8E, 4)]))]);
        assert_eq!(text(&glyph_unicode(&mac).unwrap(), 4), Some("é"));
    }

    #[test]
    fn post_names_fill_gaps() {
        let font = sfnt(&[
            (b"cmap", cmap_format4(3, 1, &[(0x41, 1)])),
            (
                b"post",
                post_v2(&[None, Some("Aacute"), Some("f_i"), Some("uni20AC"), Some("g42")]),
            ),
        ]);
        let map = glyph_unicode(&font).unwrap();
        assert_eq!(text(&map, 1), Some("A"), "cmap wins over post");
        assert_eq!(text(&map, 2), Some("fi"));
        assert_eq!(text(&map, 3), Some("€"));
        assert_eq!(text(&map, 4), None, "unknown names stay unmapped");
    }

    #[test]
    fn mac_standard_names_table() {
        assert_eq!(mac_standard_name(3), Some("space"));
        assert_eq!(mac_standard_name(36), Some("A"));
        assert_eq!(mac_standard_name(68), Some("a"));
        assert_eq!(mac_standard_name(97), Some("asciitilde"));
        assert_eq!(mac_standard_name(98), Some("Adieresis"));
        assert_eq!(mac_standard_name(192), Some("fi"));
        assert_eq!(mac_standard_name(257), Some("dcroat"));
        assert_eq!(mac_standard_name(258), None);
    }

    #[test]
    fn fonts_without_mapping_tables_give_nothing() {
        // Like heavily subset fonts: glyph data but no cmap/post.
        let font = sfnt(&[(b"glyf", vec![0; 8]), (b"head", vec![0; 54])]);
        assert!(glyph_unicode(&font).is_none());
        assert!(glyph_unicode(b"not a font").is_none());
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut seed = 7u64;
        let base = sfnt(&[
            (b"cmap", cmap_format4(3, 1, &[(0x41, 1), (0x42, 2)])),
            (b"post", post_v2(&[None, Some("A")])),
        ]);
        for _ in 0..3000 {
            let mut f = base.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let i = (seed as usize) % f.len();
                f[i] = (seed >> 32) as u8;
            }
            let _ = glyph_unicode(&f);
        }
        let _ = glyph_unicode(&base[..base.len() / 2]);
    }
}
