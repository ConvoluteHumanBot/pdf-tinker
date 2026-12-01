//! Font handling for text extraction: character code decoding, Unicode
//! mapping and glyph widths.
//!
//! Embedded font programs are read only for their character tables (the
//! TrueType `cmap`/`post` tables, CFF charsets and encodings, the Type 1
//! built-in encoding), as a fallback for fonts that lack a `ToUnicode` map.
//! Glyph outlines are not parsed; that will come with rendering.

mod bytes;
mod cff;
mod cmap;
mod encoding;
mod glyph_list;
mod program;
mod sfnt;
mod standard;
mod type1;

use crate::document::Document;
use crate::error::Result;
use crate::object::{Dict, Object, Stream};

use cmap::CMap;
use encoding::BaseEncoding;
use program::{FontFile, GlyphUnicode};
use standard::{StandardFont, strip_subset_prefix};

/// Font descriptor flag: the font uses symbols outside the standard Latin set.
const FLAG_SYMBOLIC: i64 = 1 << 2;
/// Font descriptor flag: the font uses the standard Latin character set.
const FLAG_NONSYMBOLIC: i64 = 1 << 5;

/// Finds the embedded font program of a font descriptor.
fn font_program<'a>(doc: &Document<'a>, descriptor: &Dict<'a>) -> Option<(Stream<'a>, FontFile)> {
    for key in ["FontFile", "FontFile2", "FontFile3"] {
        if let Some(Ok(Object::Stream(s))) = descriptor.get(key).map(|o| doc.deref(o)) {
            let file = if key == "FontFile" {
                let length1 = s
                    .dict
                    .get("Length1")
                    .and_then(|l| doc.deref(l).ok())
                    .and_then(|l| l.as_i64());
                FontFile::Type1 {
                    length1: length1.and_then(|l| usize::try_from(l).ok()),
                }
            } else {
                FontFile::Binary
            };
            return Some((s, file));
        }
    }
    None
}

/// A font, ready to decode strings shown with it.
#[derive(Debug)]
pub(crate) struct Font {
    name: String,
    kind: Kind,
    to_unicode: Option<CMap>,
}

#[derive(Debug)]
enum Kind {
    /// Type1, TrueType, MMType1 and Type3: one byte per code.
    Simple {
        unicode: Vec<Option<Box<str>>>,
        /// Advance widths in text space units per unit of font size.
        widths: Box<[f64; 256]>,
    },
    /// Type0 with a CID descendant font.
    Composite {
        /// Code→CID map; `None` means Identity (2-byte codes, CID = code).
        encoding: Option<Box<CMap>>,
        /// The encoding is a Unicode CMap (`Uni...-UCS2-H`, `...-UTF16-H`):
        /// codes are UTF-16 code units.
        unicode_codes: bool,
        /// Sorted `(first CID, last CID, width)` from `/W`, in 1/1000 em.
        widths: Vec<(u32, u32, f64)>,
        default_width: f64,
        /// Unicode recovered from the embedded font program, used only when
        /// the font has no `ToUnicode` map.
        glyphs: Option<Box<GlyphMap>>,
    },
}

/// Maps CIDs to Unicode through the embedded font program's glyph ids.
#[derive(Debug)]
struct GlyphMap {
    /// CID → glyph id (`CIDToGIDMap` stream); `None` means Identity.
    cid_to_gid: Option<Vec<u16>>,
    unicode: GlyphUnicode,
}

impl GlyphMap {
    fn unicode(&self, cid: u32) -> Option<&str> {
        let gid = match &self.cid_to_gid {
            None => u16::try_from(cid).ok()?,
            Some(map) => *map.get(usize::try_from(cid).ok()?)?,
        };
        self.unicode.get(&gid).map(|s| &**s)
    }
}

impl Font {
    /// Builds a font from its dictionary.
    pub(crate) fn load<'a>(doc: &Document<'a>, dict: &Dict<'a>) -> Result<Font> {
        let name = dict
            .get_name("BaseFont")
            .map(|n| strip_subset_prefix(&String::from_utf8_lossy(n)).to_owned())
            .unwrap_or_default();
        let to_unicode = match dict.get("ToUnicode").map(|o| doc.deref(o)) {
            Some(Ok(Object::Stream(s))) => doc.decode_stream(&s).ok().map(|d| CMap::parse(&d)),
            _ => None,
        };
        let kind = match dict.get_name("Subtype") {
            Some(b"Type0") => composite(doc, dict, to_unicode.is_none())?,
            subtype => simple(doc, dict, &name, subtype, to_unicode.is_none())?,
        };
        Ok(Font { name, kind, to_unicode })
    }

    /// A Helvetica-like font used when a font is missing or broken, so that
    /// text is still extracted.
    pub(crate) fn fallback() -> Font {
        let unicode = (0..=255u8)
            .map(|c| BaseEncoding::Standard.char(c).map(|ch| ch.to_string().into_boxed_str()))
            .collect();
        let mut widths = Box::new([0.0; 256]);
        for (code, w) in widths.iter_mut().enumerate() {
            *w = StandardFont::Helvetica.width(BaseEncoding::Standard.char(code as u8)) / 1000.0;
        }
        Font {
            name: "Helvetica".to_owned(),
            kind: Kind::Simple { unicode, widths },
            to_unicode: None,
        }
    }

    /// The font name, without subset prefix.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Reads the next character code at `bytes[pos..]` (`pos < bytes.len()`).
    /// Returns `(code, byte length)`.
    pub(crate) fn next_code(&self, bytes: &[u8], pos: usize) -> (u32, usize) {
        match &self.kind {
            Kind::Simple { .. } => (u32::from(bytes[pos]), 1),
            Kind::Composite {
                encoding: Some(cmap), ..
            } if cmap.has_codespaces() => cmap.next_code(bytes, pos),
            Kind::Composite { .. } => match bytes.get(pos..pos + 2) {
                Some(&[hi, lo]) => (u32::from(hi) << 8 | u32::from(lo), 2),
                _ => (u32::from(bytes[pos]), 1),
            },
        }
    }

    /// Advance width of `code` in text space units per unit of font size.
    pub(crate) fn width(&self, code: u32) -> f64 {
        match &self.kind {
            Kind::Simple { widths, .. } => widths[(code & 0xFF) as usize],
            Kind::Composite {
                encoding,
                widths,
                default_width,
                ..
            } => {
                let cid = encoding.as_ref().and_then(|c| c.cid(code)).unwrap_or(code);
                let idx = widths.partition_point(|&(first, _, _)| first <= cid);
                let w = match idx.checked_sub(1).map(|i| widths[i]) {
                    Some((first, last, w)) if (first..=last).contains(&cid) => w,
                    _ => *default_width,
                };
                w / 1000.0
            }
        }
    }

    /// Appends the Unicode text of `code` to `out`. Returns `false` if the
    /// code cannot be mapped.
    pub(crate) fn unicode(&self, code: u32, out: &mut String) -> bool {
        if let Some(cmap) = &self.to_unicode {
            if cmap.unicode(code, out) {
                return true;
            }
        }
        match &self.kind {
            Kind::Simple { unicode, .. } => match unicode.get(code as usize).and_then(Option::as_deref) {
                Some(s) => {
                    out.push_str(s);
                    true
                }
                None => false,
            },
            Kind::Composite {
                unicode_codes: true, ..
            } => match char::from_u32(code) {
                Some(c) => {
                    out.push(c);
                    true
                }
                None => false,
            },
            Kind::Composite {
                encoding,
                glyphs: Some(glyphs),
                ..
            } => {
                let cid = encoding.as_ref().and_then(|c| c.cid(code)).unwrap_or(code);
                match glyphs.unicode(cid) {
                    Some(s) => {
                        out.push_str(s);
                        true
                    }
                    None => false,
                }
            }
            Kind::Composite { .. } => false,
        }
    }
}

/// `needs_program`: the font has no `ToUnicode` map, so its embedded
/// program may refine the encoding (see [`apply_font_program`]).
fn simple<'a>(
    doc: &Document<'a>,
    dict: &Dict<'a>,
    name: &str,
    subtype: Option<&[u8]>,
    needs_program: bool,
) -> Result<Kind> {
    let is_type3 = subtype == Some(&b"Type3"[..]);
    let is_truetype = subtype == Some(&b"TrueType"[..]);
    let standard = StandardFont::classify(name);

    // Encoding: base encoding plus /Differences.
    let encoding = dict.get("Encoding").and_then(|e| doc.deref(e).ok());
    let explicit_base = match &encoding {
        Some(Object::Name(n)) => BaseEncoding::from_name(n.as_bytes()),
        Some(Object::Dictionary(d)) => d.get_name("BaseEncoding").and_then(BaseEncoding::from_name),
        _ => None,
    };
    let base = explicit_base.unwrap_or(if is_truetype {
        BaseEncoding::WinAnsi
    } else {
        BaseEncoding::Standard
    });
    let mut unicode: Vec<Option<Box<str>>> = (0..=255u8)
        .map(|c| base.char(c).map(|ch| ch.to_string().into_boxed_str()))
        .collect();
    // Raw /Differences names per code, kept for the font program fallback.
    let mut diff_names: Vec<Option<Vec<u8>>> = vec![None; 256];
    if let Some(Object::Dictionary(d)) = &encoding {
        if let Some(Ok(Object::Array(diffs))) = d.get("Differences").map(|o| doc.deref(o)) {
            let mut code: Option<usize> = None;
            for item in &diffs {
                match item {
                    Object::Integer(c) => code = usize::try_from(*c).ok(),
                    Object::Name(n) => {
                        if let Some(c) = code.filter(|&c| c < 256) {
                            unicode[c] = glyph_list::lookup(n.as_bytes()).map(String::into_boxed_str);
                            diff_names[c] = Some(n.as_bytes().to_vec());
                        }
                        code = code.map(|c| c + 1);
                    }
                    _ => {}
                }
            }
        }
    }

    let descriptor = dict.get("FontDescriptor").and_then(|fd| doc.resolve_dict(fd).ok());
    if needs_program && !is_type3 {
        if let Some(descriptor) = &descriptor {
            apply_font_program(
                doc,
                descriptor,
                is_truetype,
                explicit_base.is_some(),
                &diff_names,
                &mut unicode,
            );
        }
    }

    // Widths.
    let scale = if is_type3 {
        match dict.get("FontMatrix").and_then(|m| doc.deref(m).ok()) {
            Some(Object::Array(m)) => m.first().and_then(Object::as_f64).unwrap_or(0.001),
            _ => 0.001,
        }
    } else {
        0.001
    };
    let first_char = dict
        .get("FirstChar")
        .and_then(|o| doc.deref(o).ok())
        .and_then(|o| o.as_i64())
        .unwrap_or(0);
    let explicit: Option<Vec<f64>> = match dict.get("Widths").and_then(|w| doc.deref(w).ok()) {
        Some(Object::Array(items)) => Some(
            items
                .iter()
                .map(|i| doc.deref(i).ok().and_then(|o| o.as_f64()).unwrap_or(0.0))
                .collect(),
        ),
        _ => None,
    };
    let missing_width = descriptor.as_ref().and_then(|fd| fd.get_f64("MissingWidth"));

    let mut widths = Box::new([0.0; 256]);
    for (code, slot) in widths.iter_mut().enumerate() {
        let from_array = explicit.as_ref().and_then(|w| {
            let idx = usize::try_from(code as i64 - first_char).ok()?;
            w.get(idx).copied()
        });
        let ch = unicode[code].as_deref().and_then(|s| s.chars().next());
        let w = from_array
            .or(missing_width)
            .or_else(|| standard.map(|s| s.width(ch)))
            .unwrap_or(if explicit.is_some() { 0.0 } else { 500.0 });
        *slot = w * scale;
    }
    Ok(Kind::Simple { unicode, widths })
}

/// Refines a simple font's code → Unicode table with its embedded program,
/// following the precedence of ISO 32000-1 (9.6.6):
///
/// - a `/Differences` name with a known Unicode value always wins;
/// - without an explicit base encoding, the program's built-in encoding is
///   authoritative for Type 1 / CFF fonts and for *symbolic* TrueType fonts,
///   replacing the default guess (Standard / WinAnsi);
/// - otherwise the program only fills codes the encoding leaves undefined.
///
/// To keep fonts cheap to load, the program is only decoded when it can
/// matter: under the built-in-encoding rule above, or when a `/Differences`
/// name has no known Unicode value.
fn apply_font_program<'a>(
    doc: &Document<'a>,
    descriptor: &Dict<'a>,
    is_truetype: bool,
    explicit_base: bool,
    diff_names: &[Option<Vec<u8>>],
    unicode: &mut [Option<Box<str>>],
) {
    let flags = descriptor.get_i64("Flags").unwrap_or(0);
    let symbolic = flags & FLAG_SYMBOLIC != 0 && flags & FLAG_NONSYMBOLIC == 0;
    // Built-in encodings of non-symbolic TrueType fonts are not used by PDF:
    // their codes go through the PDF encoding, which needs no program.
    let program_encoding_rules = !explicit_base && (!is_truetype || symbolic);
    let unresolved_names = diff_names
        .iter()
        .zip(unicode.iter())
        .any(|(name, text)| name.is_some() && text.is_none());
    if !program_encoding_rules && !unresolved_names {
        return; // Nothing the program could add: skip decoding it.
    }
    let Some((stream, file)) = font_program(doc, descriptor) else {
        return;
    };
    let Ok(data) = doc.decode_stream(&stream) else { return };
    let Some(from_program) = program::simple_unicode(&data, file, diff_names) else {
        return;
    };
    for (code, slot) in unicode.iter_mut().enumerate() {
        let Some(text) = from_program.get(code).cloned().flatten() else {
            continue;
        };
        let named_and_known = diff_names[code].is_some() && slot.is_some();
        if named_and_known {
            continue;
        }
        if program_encoding_rules || slot.is_none() {
            *slot = Some(text);
        }
    }
}

/// `needs_program`: the font has no `ToUnicode` map, so the embedded font
/// program is read as a fallback source of Unicode.
fn composite<'a>(doc: &Document<'a>, dict: &Dict<'a>, needs_program: bool) -> Result<Kind> {
    let (encoding, unicode_codes) = match dict.get("Encoding").and_then(|e| doc.deref(e).ok()) {
        Some(Object::Name(n)) => {
            let n = n.as_bytes();
            let is_unicode = crate::lexer::find(n, b"UCS2").is_some() || crate::lexer::find(n, b"UTF16").is_some();
            (None, is_unicode)
        }
        Some(Object::Stream(s)) => (doc.decode_stream(&s).ok().map(|d| Box::new(CMap::parse(&d))), false),
        _ => (None, false),
    };

    let descendant = match dict.get("DescendantFonts").and_then(|d| doc.deref(d).ok()) {
        Some(Object::Array(items)) => items.first().and_then(|d| doc.resolve_dict(d).ok()),
        Some(Object::Dictionary(d)) => Some(d),
        _ => None,
    };
    let mut widths = Vec::new();
    let mut default_width = 1000.0;
    let mut glyphs = None;
    if let Some(desc) = &descendant {
        default_width = desc
            .get("DW")
            .and_then(|o| doc.deref(o).ok())
            .and_then(|o| o.as_f64())
            .unwrap_or(1000.0);
        if let Some(Ok(Object::Array(w))) = desc.get("W").map(|o| doc.deref(o)) {
            parse_cid_widths(doc, &w, &mut widths);
        }
        if needs_program && !unicode_codes {
            glyphs = glyph_map(doc, desc).map(Box::new);
        }
    }
    widths.sort_by_key(|&(first, _, _)| first);
    Ok(Kind::Composite {
        encoding,
        unicode_codes,
        widths,
        default_width,
        glyphs,
    })
}

/// Reads the descendant font's embedded program (`FontFile2` or
/// `FontFile3`) and its `CIDToGIDMap`. Failures just mean "no fallback".
fn glyph_map<'a>(doc: &Document<'a>, descendant: &Dict<'a>) -> Option<GlyphMap> {
    let descriptor = doc.resolve_dict(descendant.get("FontDescriptor")?).ok()?;
    let (program, file) = font_program(doc, &descriptor)?;
    if file != FontFile::Binary {
        return None; // CIDFonts never embed Type 1 (FontFile) programs.
    }
    let data = doc.decode_stream(&program).ok()?;
    let unicode = program::glyph_unicode(&data)?;
    let cid_to_gid = match descendant.get("CIDToGIDMap").map(|m| doc.deref(m)) {
        Some(Ok(Object::Stream(s))) => {
            let bytes = doc.decode_stream(&s).ok()?;
            Some(
                bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect(),
            )
        }
        _ => None, // Identity (the default) or absent.
    };
    Some(GlyphMap { cid_to_gid, unicode })
}

/// Parses a `/W` array: `c [w1 w2 ...]` and `c_first c_last w` forms.
fn parse_cid_widths<'a>(doc: &Document<'a>, w: &[Object<'a>], out: &mut Vec<(u32, u32, f64)>) {
    let num = |o: &Object<'a>| doc.deref(o).ok().and_then(|o| o.as_f64());
    let mut i = 0;
    while i < w.len() {
        let Some(first) = num(&w[i]).filter(|f| *f >= 0.0).map(|f| f as u32) else {
            i += 1;
            continue;
        };
        match w.get(i + 1).map(|o| doc.deref(o)) {
            Some(Ok(Object::Array(list))) => {
                for (k, item) in list.iter().enumerate() {
                    if let Some(width) = num(item) {
                        let cid = first.saturating_add(k as u32);
                        out.push((cid, cid, width));
                    }
                }
                i += 2;
            }
            Some(Ok(last)) => {
                match (last.as_f64(), w.get(i + 2).and_then(num)) {
                    (Some(last), Some(width)) if last >= f64::from(first) => {
                        out.push((first, last as u32, width));
                    }
                    _ => {}
                }
                i += 3;
            }
            _ => break,
        }
    }
}
