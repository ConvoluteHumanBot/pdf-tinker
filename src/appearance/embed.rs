//! Embedding a TrueType font for the text of an appearance stream, in the
//! form PDF/A requires.

use std::collections::{BTreeMap, BTreeSet};

use super::key;
use super::text::{Glyph, Metrics};
use super::truetype::TrueTypeFont;
use crate::error::{Error, Result};
use crate::object::{Dict, ObjId, Object, PdfString, Stream};
use crate::write::{IncrementalUpdate, name};

/// An embedded font written to the update: its Type0 font object and the
/// glyph of every character of the text.
pub(crate) struct EmbeddedFont {
    pub(crate) id: ObjId,
    pub(crate) glyphs: BTreeMap<char, Glyph>,
    pub(crate) metrics: Metrics,
}

/// Writes `font` for `text` to the update, as PDF/A requires it (ISO
/// 19005-2 6.2.11): a Type0 font with `Identity-H` over a `CIDFontType2`
/// whose CIDs are glyph ids (`/CIDToGIDMap /Identity`), the font program
/// (`/FontFile2`; a subset with a tagged name and a `/CIDSet` when the
/// license allows), widths from the font's own `hmtx`, and a `/ToUnicode`
/// map. A character without a glyph is an [`Error::MissingGlyph`]: PDF/A
/// forbids drawing `.notdef`.
pub(crate) fn embed_font<'a>(
    update: &mut IncrementalUpdate<'_, 'a>,
    font: &TrueTypeFont,
    text: &str,
) -> Result<EmbeddedFont> {
    let mut chars: BTreeMap<char, u16> = BTreeMap::new();
    for c in text.chars().filter(|&c| c != '\n' && c != '\r') {
        let c = if c == '\t' { ' ' } else { c };
        chars.insert(c, font.glyph(c).ok_or(Error::MissingGlyph(c))?);
    }
    let used: BTreeSet<u16> = chars.values().copied().collect();
    let units = f64::from(font.units_per_em());
    let per_mille = |v: f64| (v * 1000.0 / units).round();
    let width_of = |gid: u16| per_mille(f64::from(font.advance(gid)));
    let subset = font.allows_subsetting();
    let (program, new_to_old) = if subset {
        font.subset(&used)?
    } else {
        (font.data().to_vec(), Vec::new())
    };
    // A subset renumbers the glyphs: the code (CID) is the new glyph id.
    let code_of = |gid: u16| match subset {
        true => new_to_old.binary_search(&gid).map_or(0, |i| i as u16),
        false => gid,
    };
    let glyphs: BTreeMap<char, Glyph> = chars
        .iter()
        .map(|(&c, &gid)| {
            let glyph = Glyph {
                code: code_of(gid),
                width: width_of(gid),
                space: c == ' ',
            };
            (c, glyph)
        })
        .collect();

    let int = |v: f64| Object::Integer(v as i64);
    let widths = if subset {
        let all = new_to_old.iter().map(|&g| int(width_of(g))).collect();
        vec![Object::Integer(0), Object::Array(all)]
    } else {
        used.iter()
            .flat_map(|&g| [Object::Integer(i64::from(g)), Object::Array(vec![int(width_of(g))])])
            .collect()
    };
    let ps_name = font.postscript_name();
    let base_font = match subset {
        true => format!("{}+{ps_name}", subset_tag(ps_name, &used)),
        false => ps_name.to_owned(),
    };
    let m = font.metrics();
    let (ascent, descent) = match m.ascent > m.descent {
        true => (m.ascent, m.descent),
        false => (m.bbox[3], m.bbox[1]),
    };
    let scaled = |v: i16| int(per_mille(f64::from(v)));

    let mut file = Dict::new();
    file.insert(key("Length1"), Object::Integer(program.len() as i64));
    let file_id = update.add(Object::Stream(Stream::new(file, program)));
    let mut descriptor = Dict::new();
    descriptor.insert(key("Type"), name("FontDescriptor"));
    descriptor.insert(key("FontName"), name(&base_font));
    // Symbolic (glyphs outside the standard Latin set), FixedPitch, Italic.
    let flags = 4 | i64::from(m.fixed_pitch) | if m.italic_angle != 0.0 { 64 } else { 0 };
    descriptor.insert(key("Flags"), Object::Integer(flags));
    descriptor.insert(key("FontBBox"), Object::Array(m.bbox.map(scaled).to_vec()));
    descriptor.insert(key("ItalicAngle"), Object::Real(m.italic_angle));
    descriptor.insert(key("Ascent"), scaled(ascent));
    descriptor.insert(key("Descent"), scaled(descent));
    descriptor.insert(key("CapHeight"), scaled(m.cap_height));
    descriptor.insert(key("StemV"), Object::Integer(if m.weight >= 600 { 120 } else { 80 }));
    descriptor.insert(key("FontFile2"), Object::Reference(file_id));
    if subset {
        // Every CID of the subset is present (PDF/A-1 requires the CIDSet
        // of a subset; later parts require it to be exact if present).
        let mut bits = vec![0u8; new_to_old.len().div_ceil(8)];
        for cid in 0..new_to_old.len() {
            bits[cid / 8] |= 0x80 >> (cid % 8);
        }
        let set = update.add(Object::Stream(Stream::new(Dict::new(), bits)));
        descriptor.insert(key("CIDSet"), Object::Reference(set));
    }
    let descriptor_id = update.add(Object::Dictionary(descriptor));

    let mut system = Dict::new();
    system.insert(key("Registry"), Object::String(PdfString::new(b"Adobe".to_vec())));
    system.insert(key("Ordering"), Object::String(PdfString::new(b"Identity".to_vec())));
    system.insert(key("Supplement"), Object::Integer(0));
    let mut cid_font = Dict::new();
    cid_font.insert(key("Type"), name("Font"));
    cid_font.insert(key("Subtype"), name("CIDFontType2"));
    cid_font.insert(key("BaseFont"), name(&base_font));
    cid_font.insert(key("CIDSystemInfo"), Object::Dictionary(system));
    cid_font.insert(key("FontDescriptor"), Object::Reference(descriptor_id));
    cid_font.insert(key("W"), Object::Array(widths));
    cid_font.insert(key("CIDToGIDMap"), name("Identity"));
    let cid_font_id = update.add(Object::Dictionary(cid_font));
    let to_unicode = update.add(Object::Stream(Stream::new(Dict::new(), to_unicode(&glyphs))));

    let mut type0 = Dict::new();
    type0.insert(key("Type"), name("Font"));
    type0.insert(key("Subtype"), name("Type0"));
    type0.insert(key("BaseFont"), name(&base_font));
    type0.insert(key("Encoding"), name("Identity-H"));
    type0.insert(
        key("DescendantFonts"),
        Object::Array(vec![Object::Reference(cid_font_id)]),
    );
    type0.insert(key("ToUnicode"), Object::Reference(to_unicode));
    let id = update.add(Object::Dictionary(type0));
    Ok(EmbeddedFont {
        id,
        glyphs,
        metrics: Metrics {
            ascent: f64::from(ascent) / units,
            descent: -f64::from(descent) / units,
        },
    })
}

/// The subset tag: six capital letters derived from the font and the
/// glyphs, so the same subset always gets the same name.
fn subset_tag(name: &str, glyphs: &BTreeSet<u16>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes().chain(glyphs.iter().flat_map(|g| g.to_be_bytes())) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    (0..6)
        .map(|_| {
            let c = char::from(b'A' + (h % 26) as u8);
            h /= 26;
            c
        })
        .collect()
}

/// A ToUnicode CMap mapping each two-byte code to its character (the first
/// one, if several characters share a glyph).
fn to_unicode(glyphs: &BTreeMap<char, Glyph>) -> Vec<u8> {
    let mut by_code: BTreeMap<u16, char> = BTreeMap::new();
    for (&c, glyph) in glyphs {
        by_code.entry(glyph.code).or_insert(c);
    }
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<(u16, char)> = by_code.into_iter().collect();
    for chunk in entries.chunks(100) {
        out.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (code, c) in chunk {
            let utf16: String = c.encode_utf16(&mut [0; 2]).iter().map(|u| format!("{u:04X}")).collect();
            out.push_str(&format!("<{code:04X}> <{utf16}>\n"));
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMapResource defineresource pop\nend\nend\n");
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subset_tags_and_unicode_maps() {
        let tag = subset_tag("Font", &BTreeSet::from([1, 2]));
        assert!(tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()), "{tag}");
        assert_eq!(tag, subset_tag("Font", &BTreeSet::from([1, 2])));
        assert_ne!(tag, subset_tag("Font", &BTreeSet::from([1, 3])));
        let glyph = |code| Glyph {
            code,
            width: 0.0,
            space: false,
        };
        // Two characters sharing a glyph: the first one; beyond the BMP: a
        // surrogate pair.
        let map = BTreeMap::from([
            ('A', glyph(1)),
            ('\u{C4}', glyph(2)),
            ('\u{410}', glyph(1)),
            ('\u{1F600}', glyph(3)),
        ]);
        let cmap = String::from_utf8(to_unicode(&map)).unwrap();
        assert!(
            cmap.contains("3 beginbfchar\n<0001> <0041>\n<0002> <00C4>\n<0003> <D83DDE00>\nendbfchar"),
            "{cmap}"
        );
    }
}
