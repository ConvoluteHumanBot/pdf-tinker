//! Font handling for text extraction: character code decoding, Unicode
//! mapping and glyph widths. Font programs (glyph outlines) are not parsed;
//! that will come with rendering.

mod cmap;
mod encoding;
mod glyph_list;
mod standard;

use crate::document::Document;
use crate::error::Result;
use crate::object::{Dict, Object};

use cmap::CMap;
use encoding::BaseEncoding;
use standard::{StandardFont, strip_subset_prefix};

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
        /// Codeâ†’CID map; `None` means Identity (2-byte codes, CID = code).
        encoding: Option<CMap>,
        /// The encoding is a Unicode CMap (`Uni...-UCS2-H`, `...-UTF16-H`):
        /// codes are UTF-16 code units.
        unicode_codes: bool,
        /// Sorted `(first CID, last CID, width)` from `/W`, in 1/1000 em.
        widths: Vec<(u32, u32, f64)>,
        default_width: f64,
    },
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
            Some(b"Type0") => composite(doc, dict)?,
            subtype => simple(doc, dict, &name, subtype)?,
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
            Kind::Composite { .. } => false,
        }
    }
}

fn simple<'a>(doc: &Document<'a>, dict: &Dict<'a>, name: &str, subtype: Option<&[u8]>) -> Result<Kind> {
    let is_type3 = subtype == Some(&b"Type3"[..]);
    let standard = StandardFont::classify(name);

    // Encoding: base encoding plus /Differences.
    let encoding = dict.get("Encoding").and_then(|e| doc.deref(e).ok());
    let base = match &encoding {
        Some(Object::Name(n)) => BaseEncoding::from_name(n.as_bytes()),
        Some(Object::Dictionary(d)) => d.get_name("BaseEncoding").and_then(BaseEncoding::from_name),
        _ => None,
    }
    .unwrap_or(if subtype == Some(&b"TrueType"[..]) {
        BaseEncoding::WinAnsi
    } else {
        BaseEncoding::Standard
    });
    let mut unicode: Vec<Option<Box<str>>> = (0..=255u8)
        .map(|c| base.char(c).map(|ch| ch.to_string().into_boxed_str()))
        .collect();
    if let Some(Object::Dictionary(d)) = &encoding {
        if let Some(Ok(Object::Array(diffs))) = d.get("Differences").map(|o| doc.deref(o)) {
            let mut code: Option<usize> = None;
            for item in &diffs {
                match item {
                    Object::Integer(c) => code = usize::try_from(*c).ok(),
                    Object::Name(n) => {
                        if let Some(c) = code.filter(|&c| c < 256) {
                            unicode[c] = glyph_list::lookup(n.as_bytes()).map(String::into_boxed_str);
                        }
                        code = code.map(|c| c + 1);
                    }
                    _ => {}
                }
            }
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
    let missing_width = dict
        .get("FontDescriptor")
        .and_then(|fd| doc.resolve_dict(fd).ok())
        .and_then(|fd| fd.get_f64("MissingWidth"));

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

fn composite<'a>(doc: &Document<'a>, dict: &Dict<'a>) -> Result<Kind> {
    let (encoding, unicode_codes) = match dict.get("Encoding").and_then(|e| doc.deref(e).ok()) {
        Some(Object::Name(n)) => {
            let n = n.as_bytes();
            let is_unicode = crate::lexer::find(n, b"UCS2").is_some() || crate::lexer::find(n, b"UTF16").is_some();
            (None, is_unicode)
        }
        Some(Object::Stream(s)) => (doc.decode_stream(&s).ok().map(|d| CMap::parse(&d)), false),
        _ => (None, false),
    };

    let descendant = match dict.get("DescendantFonts").and_then(|d| doc.deref(d).ok()) {
        Some(Object::Array(items)) => items.first().and_then(|d| doc.resolve_dict(d).ok()),
        Some(Object::Dictionary(d)) => Some(d),
        _ => None,
    };
    let mut widths = Vec::new();
    let mut default_width = 1000.0;
    if let Some(desc) = descendant {
        default_width = desc
            .get("DW")
            .and_then(|o| doc.deref(o).ok())
            .and_then(|o| o.as_f64())
            .unwrap_or(1000.0);
        if let Some(Ok(Object::Array(w))) = desc.get("W").map(|o| doc.deref(o)) {
            parse_cid_widths(doc, &w, &mut widths);
        }
    }
    widths.sort_by_key(|&(first, _, _)| first);
    Ok(Kind::Composite {
        encoding,
        unicode_codes,
        widths,
        default_width,
    })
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
