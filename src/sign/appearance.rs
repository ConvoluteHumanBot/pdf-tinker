//! Visible signature appearances: the caller's text, word-wrapped to the
//! box in Helvetica or an embedded TrueType font, and an optional JPEG
//! image on its left or right.
//!
//! The Helvetica widths in [`HELVETICA_WIN_ANSI`] are derived from Adobe's
//! Core 14 AFM files, Copyright (c) 1985-1997 Adobe Systems Incorporated.
//! See THIRD_PARTY_NOTICES.md.

use std::collections::{BTreeMap, BTreeSet};

use super::truetype::TrueTypeFont;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjId, Object, PdfString, Stream};
use crate::write::{IncrementalUpdate, name, write_object};

/// How a visible signature looks. Used when the signature has a widget
/// rectangle ([`SignOptions::rect`](super::SignOptions::rect), or the
/// widgets of an existing field); invisible signatures get an empty
/// appearance.
///
/// pdfrs draws only what is set here: it never adds text of its own. An
/// appearance with neither text nor image draws nothing.
///
/// The appearance is drawn upright as the page is displayed: on a page with
/// `/Rotate`, it is turned to compensate (for an existing field, the
/// widget's own `/MK /R` rotation takes precedence).
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Appearance {
    /// The text, chosen by the caller. Default: empty (no text).
    ///
    /// `\n` starts a new line (trailing line breaks are ignored). Lines
    /// wider than the box are wrapped at spaces; a word wider than a whole
    /// line is broken between characters. Runs of spaces count as one.
    ///
    /// The characters available depend on [`Appearance::font`]: with a
    /// TrueType font, every character it has a glyph for (one it lacks is
    /// an [`Error::MissingGlyph`]); without, Helvetica with
    /// WinAnsiEncoding, where characters outside it (Latin-1 plus a few
    /// such as `€`, `–`, `“”`) are drawn as `?`.
    pub text: String,
    /// The font of the text. Default: `None`, Helvetica, one of the
    /// standard fonts every viewer has, so it is not embedded: small, but
    /// limited to WinAnsiEncoding and not allowed by PDF/A.
    ///
    /// A [`TrueTypeFont`] is embedded (only the glyphs used, when its
    /// license allows) in the form PDF/A requires: use one for documents
    /// that must stay PDF/A, or for text beyond Western European
    /// languages.
    pub font: Option<TrueTypeFont>,
    /// Font size in points. `None` (default): the largest size from 4 to
    /// 72 points at which the wrapped text fits.
    ///
    /// Text that does not fit in the box (at the given size, or at 4 points)
    /// is an [`Error::InvalidInput`]: it is never cut or overflowed.
    pub font_size: Option<f64>,
    /// An image beside the text (or centered in the box if there is no
    /// text), scaled to fit and keeping its proportions. Next to text it
    /// takes at most half the width.
    pub image: Option<JpegImage>,
    /// The side of the text the image goes on. Default: left.
    pub image_position: ImagePosition,
}

impl Appearance {
    /// Sets the text (see [`Appearance::text`]).
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = text.into();
        self
    }

    /// Sets the font, embedded in the document (see [`Appearance::font`]).
    pub fn with_font(mut self, font: TrueTypeFont) -> Self {
        self.font = Some(font);
        self
    }

    /// Sets the font size.
    pub fn with_font_size(mut self, size: f64) -> Self {
        self.font_size = Some(size);
        self
    }

    /// Sets the image.
    pub fn with_image(mut self, image: JpegImage) -> Self {
        self.image = Some(image);
        self
    }

    /// Sets the side of the text the image goes on.
    pub fn with_image_position(mut self, position: ImagePosition) -> Self {
        self.image_position = position;
        self
    }
}

/// Where the image goes relative to the text ([`Appearance::image_position`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImagePosition {
    /// Image on the left, text on the right (default).
    #[default]
    Left,
    /// Text on the left, image on the right.
    Right,
}

/// A JPEG image, embedded as is (`DCTDecode`).
#[derive(Debug, Clone, PartialEq)]
pub struct JpegImage {
    data: Vec<u8>,
    width: u32,
    height: u32,
    components: u8,
    adobe: bool,
}

impl JpegImage {
    /// Reads the dimensions and color components of a baseline or
    /// progressive JPEG.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        let bad = || Error::InvalidInput("not a valid JPEG image");
        if !data.starts_with(&[0xFF, 0xD8]) {
            return Err(bad());
        }
        let mut pos = 2;
        let mut adobe = false;
        while pos + 4 <= data.len() {
            if data[pos] != 0xFF {
                return Err(bad());
            }
            let marker = data[pos + 1];
            let len = usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
            if len < 2 {
                return Err(bad());
            }
            let segment = data.get(pos + 4..pos + 2 + len).ok_or_else(bad)?;
            match marker {
                0xEE if segment.starts_with(b"Adobe") => adobe = true,
                // SOF0..SOF15 except DHT (C4), JPG (C8) and DAC (CC).
                0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                    if segment.len() < 6 {
                        return Err(bad());
                    }
                    let height = u32::from(u16::from_be_bytes([segment[1], segment[2]]));
                    let width = u32::from(u16::from_be_bytes([segment[3], segment[4]]));
                    let components = segment[5];
                    if width == 0 || height == 0 || !matches!(components, 1 | 3 | 4) {
                        return Err(bad());
                    }
                    return Ok(JpegImage {
                        data,
                        width,
                        height,
                        components,
                        adobe,
                    });
                }
                0xDA => break, // Start of scan: no frame header found before it.
                _ => {}
            }
            pos += 2 + len;
        }
        Err(bad())
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    fn xobject(&self) -> Object<'static> {
        let mut d = Dict::new();
        d.insert(key("Type"), name("XObject"));
        d.insert(key("Subtype"), name("Image"));
        d.insert(key("Width"), Object::Integer(i64::from(self.width)));
        d.insert(key("Height"), Object::Integer(i64::from(self.height)));
        let space = match self.components {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            _ => "DeviceCMYK",
        };
        d.insert(key("ColorSpace"), name(space));
        d.insert(key("BitsPerComponent"), Object::Integer(8));
        d.insert(key("Filter"), name("DCTDecode"));
        if self.components == 4 && self.adobe {
            // Adobe CMYK JPEGs store inverted values.
            let decode = [1, 0, 1, 0, 1, 0, 1, 0].map(Object::Integer).to_vec();
            d.insert(key("Decode"), Object::Array(decode));
        }
        Object::Stream(Stream::new(d, self.data.clone()))
    }
}

fn key(k: &str) -> Name<'static> {
    Name::new(k.as_bytes().to_vec())
}

/// Smallest and largest automatic font size, in points.
const MIN_AUTO_SIZE: f64 = 4.0;
const MAX_AUTO_SIZE: f64 = 72.0;
/// Line spacing, in em.
const LEADING: f64 = 1.2;
/// Helvetica ascender and descender (AFM), in em.
const HELVETICA_METRICS: Metrics = Metrics {
    ascent: 0.718,
    descent: 0.207,
};

/// One character as drawn: its code in the font, its width (1/1000 em),
/// and whether it separates words.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Glyph {
    code: u16,
    width: f64,
    space: bool,
}

/// Vertical metrics of a font, in em (the descent as a positive value).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Metrics {
    ascent: f64,
    descent: f64,
}

/// What the appearances of one signature share: the image and the embedded
/// font, each written to the update once.
#[derive(Default)]
pub(crate) struct Shared {
    image: Option<ObjId>,
    font: Option<EmbeddedFont>,
}

/// An embedded font written to the update: its Type0 font object and the
/// glyph of every character of the text.
struct EmbeddedFont {
    id: ObjId,
    glyphs: BTreeMap<char, Glyph>,
    metrics: Metrics,
}

/// The text of an appearance as glyphs of its font.
struct Shaped {
    paragraphs: Vec<Vec<Glyph>>,
    space: Glyph,
    metrics: Metrics,
    /// The font resource: Helvetica (direct) or the embedded Type0 font.
    font: Object<'static>,
    /// Two-byte codes (Identity-H) instead of one-byte WinAnsi codes.
    two_byte: bool,
}

/// Normalises a rotation in degrees to 0, 90, 180 or 270 (anything that is
/// not a multiple of 90 counts as 0).
pub(crate) fn normalize_rotation(degrees: i64) -> i32 {
    match degrees.rem_euclid(360) {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

/// Builds the appearance stream for a widget of size `rect` on a page
/// displayed rotated by `rotation` degrees (clockwise, as `/Rotate`). The
/// image and the embedded font are added to `update` the first time and
/// then reused through `shared`, so several widgets share one copy.
pub(crate) fn build<'a>(
    update: &mut IncrementalUpdate<'_, 'a>,
    rect: Rect,
    rotation: i32,
    appearance: &Appearance,
    shared: &mut Shared,
) -> Result<Object<'a>> {
    let rotation = normalize_rotation(i64::from(rotation));
    // The box as the reader sees it.
    let (w, h) = if matches!(rotation, 90 | 270) {
        (rect.height(), rect.width())
    } else {
        (rect.width(), rect.height())
    };
    let margin = (w.min(h) * 0.05).clamp(1.0, 4.0);
    let (inner_w, inner_h) = (w - 2.0 * margin, h - 2.0 * margin);
    let text = appearance.text.trim_end_matches(['\n', '\r']);
    let shaped = match text {
        "" => None,
        text => Some(shape(update, appearance, text, shared)?),
    };
    let has_text = shaped.is_some();

    // Image: as large as fits, at most half the width next to text.
    let mut image_box = None;
    let (mut text_x, mut text_w) = (margin, inner_w);
    if let Some(image) = &appearance.image {
        let (pw, ph) = (f64::from(image.width), f64::from(image.height));
        let max_w = if has_text { (inner_w - margin) / 2.0 } else { inner_w };
        let scale = (max_w / pw).min(inner_h / ph);
        if scale > 0.0 && scale.is_finite() {
            let (iw, ih) = (pw * scale, ph * scale);
            let iy = margin + (inner_h - ih) / 2.0;
            let ix = match (has_text, appearance.image_position) {
                (false, _) => margin + (inner_w - iw) / 2.0,
                (true, ImagePosition::Right) => w - margin - iw,
                (true, _) => margin,
            };
            if has_text {
                text_w = inner_w - margin - iw;
                if ix <= margin {
                    text_x = margin + iw + margin;
                }
            }
            image_box = Some((iw, ih, ix, iy));
        }
    }
    let laid_out = match &shaped {
        Some(s) => Some(fit_text(
            &s.paragraphs,
            s.space,
            s.metrics,
            appearance.font_size,
            text_w,
            inner_h,
        )?),
        None => None,
    };

    let mut content = Vec::new();
    let mut resources = Dict::new();
    if let (Some(image), Some((iw, ih, ix, iy))) = (&appearance.image, image_box) {
        let image_id = *shared.image.get_or_insert_with(|| update.add(image.xobject()));
        let mut xobjects = Dict::new();
        xobjects.insert(key("Im1"), Object::Reference(image_id));
        resources.insert(key("XObject"), Object::Dictionary(xobjects));
        content.extend_from_slice(format!("q {iw:.2} 0 0 {ih:.2} {ix:.2} {iy:.2} cm /Im1 Do Q\n").as_bytes());
    }
    if let (Some(shaped), Some((size, lines))) = (shaped, laid_out) {
        let mut fonts = Dict::new();
        fonts.insert(key("F1"), shaped.font);
        resources.insert(key("Font"), Object::Dictionary(fonts));

        // The block of lines, centered vertically.
        let leading = size * LEADING;
        let block = block_height(size, lines.len(), shaped.metrics);
        let baseline = margin + (inner_h + block) / 2.0 - size * shaped.metrics.ascent;
        content.extend_from_slice(
            format!("BT /F1 {size:.2} Tf {leading:.2} TL {text_x:.2} {baseline:.2} Td\n").as_bytes(),
        );
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                content.extend_from_slice(b"T*");
                if !line.is_empty() {
                    content.push(b' ');
                }
            }
            if !line.is_empty() {
                let bytes: Vec<u8> = if shaped.two_byte {
                    line.iter().flat_map(|g| g.code.to_be_bytes()).collect()
                } else {
                    line.iter().map(|g| g.code as u8).collect()
                };
                write_object(&mut content, &Object::String(PdfString::new(bytes)));
                content.extend_from_slice(b" Tj");
            }
            content.push(b'\n');
        }
        content.extend_from_slice(b"ET\n");
    }

    let mut dict = Dict::new();
    dict.insert(key("Type"), name("XObject"));
    dict.insert(key("Subtype"), name("Form"));
    let real = |v: f64| Object::Real(v);
    dict.insert(key("BBox"), Object::Array([0.0, 0.0, w, h].map(real).to_vec()));
    // Turns the upright drawing so that the page's rotation puts it back
    // upright (ISO 32000-1 12.5.5: BBox, transformed by Matrix, is fitted to
    // the widget's /Rect).
    let matrix = match rotation {
        90 => Some([0.0, 1.0, -1.0, 0.0, h, 0.0]),
        180 => Some([-1.0, 0.0, 0.0, -1.0, w, h]),
        270 => Some([0.0, -1.0, 1.0, 0.0, 0.0, w]),
        _ => None,
    };
    if let Some(m) = matrix {
        dict.insert(key("Matrix"), Object::Array(m.map(real).to_vec()));
    }
    dict.insert(key("Resources"), Object::Dictionary(resources));
    Ok(Object::Stream(Stream::new(dict, content)))
}

/// The lines of `text` (not empty, trailing line breaks removed) as glyphs
/// of the appearance's font: Helvetica, or the embedded font (written on
/// first use, see [`embed_font`]).
fn shape<'a>(
    update: &mut IncrementalUpdate<'_, 'a>,
    appearance: &Appearance,
    text: &str,
    shared: &mut Shared,
) -> Result<Shaped> {
    let lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let Some(font) = &appearance.font else {
        let mut helvetica = Dict::new();
        helvetica.insert(key("Type"), name("Font"));
        helvetica.insert(key("Subtype"), name("Type1"));
        helvetica.insert(key("BaseFont"), name("Helvetica"));
        helvetica.insert(key("Encoding"), name("WinAnsiEncoding"));
        return Ok(Shaped {
            paragraphs: lines.map(|l| l.chars().map(helvetica_glyph).collect()).collect(),
            space: helvetica_glyph(' '),
            metrics: HELVETICA_METRICS,
            font: Object::Dictionary(helvetica),
            two_byte: false,
        });
    };
    if shared.font.is_none() {
        shared.font = Some(embed_font(update, font, text)?);
    }
    let embedded = shared
        .font
        .as_ref()
        .ok_or(Error::InvalidInput("the appearance font was not embedded"))?;
    let glyph = |c: char| {
        let c = if c == '\t' { ' ' } else { c };
        embedded.glyphs.get(&c).copied().ok_or(Error::MissingGlyph(c))
    };
    let paragraphs = lines
        .map(|l| l.chars().map(glyph).collect::<Result<Vec<Glyph>>>())
        .collect::<Result<Vec<_>>>()?;
    Ok(Shaped {
        paragraphs,
        // Only used between words, so only when the text has spaces.
        space: glyph(' ').unwrap_or(Glyph {
            code: 0,
            width: 0.0,
            space: true,
        }),
        metrics: embedded.metrics,
        font: Object::Reference(embedded.id),
        two_byte: true,
    })
}

/// Writes `font` for `text` to the update, as PDF/A requires it (ISO
/// 19005-2 6.2.11): a Type0 font with `Identity-H` over a `CIDFontType2`
/// whose CIDs are glyph ids (`/CIDToGIDMap /Identity`), the font program
/// (`/FontFile2`; a subset with a tagged name and a `/CIDSet` when the
/// license allows), widths from the font's own `hmtx`, and a `/ToUnicode`
/// map. A character without a glyph is an [`Error::MissingGlyph`]: PDF/A
/// forbids drawing `.notdef`.
fn embed_font<'a>(update: &mut IncrementalUpdate<'_, 'a>, font: &TrueTypeFont, text: &str) -> Result<EmbeddedFont> {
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

/// Height of `lines` lines of text at `size`: the first line's ascent, the
/// last line's descent, and the leading in between.
fn block_height(size: f64, lines: usize, metrics: Metrics) -> f64 {
    size * (metrics.ascent + metrics.descent) + lines.saturating_sub(1) as f64 * size * LEADING
}

/// The font size and wrapped lines for `paragraphs` in a `width` x `height`
/// box: `fixed`, or the largest automatic size that fits.
///
/// The automatic size never breaks a word between characters to grow the
/// text: only words wider than a line even at the smallest size are broken.
fn fit_text(
    paragraphs: &[Vec<Glyph>],
    space: Glyph,
    metrics: Metrics,
    fixed: Option<f64>,
    width: f64,
    height: f64,
) -> Result<(f64, Vec<Vec<Glyph>>)> {
    let fits = |size: f64, breakable: f64| {
        let lines = wrap(paragraphs, space, width * 1000.0 / size, breakable)?;
        (block_height(size, lines.len(), metrics) <= height).then_some(lines)
    };
    let too_long = Error::InvalidInput("the appearance text does not fit in the signature rectangle");
    if let Some(size) = fixed {
        if !(size > 0.0 && size.is_finite()) {
            return Err(Error::InvalidInput(
                "the appearance font size must be a positive number",
            ));
        }
        return fits(size, 0.0).map(|lines| (size, lines)).ok_or(too_long);
    }
    if !(width > 0.0 && height > 0.0) {
        return Err(too_long);
    }
    let breakable = width * 1000.0 / MIN_AUTO_SIZE;
    let fits = |size: f64| fits(size, breakable);
    if let Some(lines) = fits(MAX_AUTO_SIZE) {
        return Ok((MAX_AUTO_SIZE, lines));
    }
    if fits(MIN_AUTO_SIZE).is_none() {
        return Err(too_long);
    }
    // The line count only grows with the size (greedy wrapping uses the
    // fewest lines for a width), so the sizes that fit form an interval.
    let (mut lo, mut hi) = (MIN_AUTO_SIZE, MAX_AUTO_SIZE);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if fits(mid).is_some() {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    // Rounded down to what the content stream writes (two decimals).
    let size = ((lo * 100.0).floor() / 100.0).max(MIN_AUTO_SIZE);
    let lines = fits(size).ok_or(too_long)?;
    Ok((size, lines))
}

/// Greedy word wrap of `paragraphs` to lines at most `max` wide (in 1/1000
/// em). Words are separated by spaces, joined with `space`. A word wider
/// than a line is broken between characters if it is wider than
/// `breakable`; `None` if it is not, or if a single character is wider than
/// a line.
fn wrap(paragraphs: &[Vec<Glyph>], space: Glyph, max: f64, breakable: f64) -> Option<Vec<Vec<Glyph>>> {
    let mut lines = Vec::new();
    for paragraph in paragraphs {
        let mut line: Vec<Glyph> = Vec::new();
        let mut line_w = 0.0;
        for word in paragraph.split(|g| g.space).filter(|w| !w.is_empty()) {
            let word_w: f64 = word.iter().map(|g| g.width).sum();
            let added = if line.is_empty() { word_w } else { space.width + word_w };
            if line_w + added <= max {
                if !line.is_empty() {
                    line.push(space);
                }
                line.extend_from_slice(word);
                line_w += added;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                line_w = 0.0;
            }
            if word_w <= max {
                line.extend_from_slice(word);
                line_w = word_w;
                continue;
            }
            if word_w <= breakable {
                return None;
            }
            for &glyph in word {
                if glyph.width > max {
                    return None;
                }
                if line_w + glyph.width > max {
                    lines.push(std::mem::take(&mut line));
                    line_w = 0.0;
                }
                line.push(glyph);
                line_w += glyph.width;
            }
        }
        lines.push(line);
    }
    Some(lines)
}

/// The Helvetica glyph for `c`: its WinAnsi code (`?` if it has none).
fn helvetica_glyph(c: char) -> Glyph {
    let code = win_ansi_code(c);
    Glyph {
        code: u16::from(code),
        width: width(code),
        space: code == b' ',
    }
}

/// Helvetica width of a WinAnsi code, in 1/1000 em.
fn width(code: u8) -> f64 {
    let w = code
        .checked_sub(0x20)
        .and_then(|i| HELVETICA_WIN_ANSI.get(usize::from(i)));
    f64::from(w.copied().unwrap_or(0))
}

/// WinAnsiEncoding bytes for `text` (ISO 32000-1 Annex D); characters it
/// lacks become `?`, tabs become spaces.
#[cfg(test)]
fn win_ansi(text: &str) -> Vec<u8> {
    text.chars().map(win_ansi_code).collect()
}

fn win_ansi_code(c: char) -> u8 {
    match c {
        '\t' => b' ',
        ' '..='~' | '\u{A0}'..='\u{FF}' => c as u8,
        '\u{20AC}' => 0x80, // €
        '\u{201A}' => 0x82, // ‚
        '\u{0192}' => 0x83, // ƒ
        '\u{201E}' => 0x84, // „
        '\u{2026}' => 0x85, // …
        '\u{2020}' => 0x86, // †
        '\u{2021}' => 0x87, // ‡
        '\u{02C6}' => 0x88, // ˆ
        '\u{2030}' => 0x89, // ‰
        '\u{0160}' => 0x8A, // Š
        '\u{2039}' => 0x8B, // ‹
        '\u{0152}' => 0x8C, // Œ
        '\u{017D}' => 0x8E, // Ž
        '\u{2018}' => 0x91, // ‘
        '\u{2019}' => 0x92, // ’
        '\u{201C}' => 0x93, // “
        '\u{201D}' => 0x94, // ”
        '\u{2022}' => 0x95, // •
        '\u{2013}' => 0x96, // –
        '\u{2014}' => 0x97, // —
        '\u{02DC}' => 0x98, // ˜
        '\u{2122}' => 0x99, // ™
        '\u{0161}' => 0x9A, // š
        '\u{203A}' => 0x9B, // ›
        '\u{0153}' => 0x9C, // œ
        '\u{017E}' => 0x9E, // ž
        '\u{0178}' => 0x9F, // Ÿ
        _ => b'?',
    }
}

/// Helvetica widths for the WinAnsiEncoding codes 0x20..=0xFF (0 for
/// unused codes, which are never written). The Euro, missing from the 1997
/// AFM, takes the width of the digits, as in later Helvetica metrics.
#[rustfmt::skip]
const HELVETICA_WIN_ANSI: [u16; 224] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, // 0x20
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, // 0x30
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, // 0x40
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, // 0x50
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, // 0x60
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, 0,   // 0x70
    556, 0, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0,    // 0x80
    0, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 0, 500, 667,   // 0x90
    278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333, // 0xA0
    400, 584, 333, 333, 333, 556, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611, // 0xB0
    667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278, // 0xC0
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611, // 0xD0
    556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278, // 0xE0
    556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500, 556, 500, // 0xF0
];

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal JPEG header: SOI, APP0 (JFIF), SOF0 for `w`x`h`, `c` components.
    pub(crate) fn jpeg(w: u16, h: u16, c: u8) -> Vec<u8> {
        let mut d = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        d.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        d.extend_from_slice(&[0xFF, 0xC0, 0x00, 8 + 3 * c, 8]);
        d.extend_from_slice(&h.to_be_bytes());
        d.extend_from_slice(&w.to_be_bytes());
        d.push(c);
        for i in 0..c {
            d.extend_from_slice(&[i + 1, 0x11, 0]);
        }
        d.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
        d
    }

    #[test]
    fn jpeg_header_parsing() {
        let img = JpegImage::from_bytes(jpeg(640, 480, 3)).unwrap();
        assert_eq!((img.width(), img.height(), img.components), (640, 480, 3));
        assert!(JpegImage::from_bytes(b"not a jpeg".to_vec()).is_err());
        assert!(JpegImage::from_bytes(vec![0xFF, 0xD8, 0xFF, 0xDA, 0, 2]).is_err());
        assert!(JpegImage::from_bytes(jpeg(0, 10, 3)).is_err());
        // Truncated segment.
        let mut t = jpeg(10, 10, 1);
        t.truncate(12);
        assert!(JpegImage::from_bytes(t).is_err());
    }

    #[test]
    fn win_ansi_mapping() {
        assert_eq!(win_ansi("Città € – “x”\tΩ"), b"Citt\xe0 \x80 \x96 \x93x\x94 ?");
    }

    #[test]
    fn helvetica_widths() {
        assert_eq!(width(b' '), 278.0);
        assert_eq!(width(b'W'), 944.0);
        assert_eq!(width(b'i'), 222.0);
        assert_eq!(width(b'~'), 584.0);
        assert_eq!(width(0x80), 556.0); // €
        assert_eq!(width(0xE0), 556.0); // à
        assert_eq!(width(0xC6), 1000.0); // Æ
        assert_eq!(width(0xFF), 500.0); // ÿ
        assert_eq!(width(0x10), 0.0);
    }

    fn helvetica(text: &str) -> Vec<Glyph> {
        text.chars().map(helvetica_glyph).collect()
    }

    fn text_of(lines: &[Vec<Glyph>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|g| char::from(g.code as u8)).collect())
            .collect()
    }

    fn lines(text: &str, max: f64) -> Vec<String> {
        let paragraphs: Vec<Vec<Glyph>> = text.split('\n').map(helvetica).collect();
        text_of(&wrap(&paragraphs, helvetica_glyph(' '), max, 0.0).unwrap())
    }

    /// `fit_text` with Helvetica: the size and the lines as text.
    fn fit(paragraphs: &[&str], fixed: Option<f64>, width: f64, height: f64) -> Result<(f64, Vec<String>)> {
        let paragraphs: Vec<Vec<Glyph>> = paragraphs.iter().map(|p| helvetica(p)).collect();
        let (size, lines) = fit_text(
            &paragraphs,
            helvetica_glyph(' '),
            HELVETICA_METRICS,
            fixed,
            width,
            height,
        )?;
        Ok((size, text_of(&lines)))
    }

    #[test]
    fn wrapping() {
        // "aaa" = 1668, space = 278.
        assert_eq!(lines("aaa aaa", 3614.0), ["aaa aaa"]);
        assert_eq!(lines("aaa aaa", 3613.0), ["aaa", "aaa"]);
        assert_eq!(lines("aaa  aaa   aaa", 3614.0), ["aaa aaa", "aaa"]);
        // Explicit lines, blank lines kept.
        assert_eq!(lines("a\n\nb", 10000.0), ["a", "", "b"]);
        // A word wider than a line is broken between characters.
        assert_eq!(lines("x aaaaaaa", 1668.0), ["x", "aaa", "aaa", "a"]);
        // ... only if it is wider than `breakable`.
        let space = helvetica_glyph(' ');
        assert!(wrap(&[helvetica("aaaaaaa")], space, 1668.0, 3892.0).is_none());
        assert!(wrap(&[helvetica("aaaaaaa")], space, 1668.0, 3891.0).is_some());
        // A character wider than a line cannot be placed.
        assert!(wrap(&[helvetica("W")], space, 900.0, 0.0).is_none());
    }

    #[test]
    fn fitting() {
        let text = ["Signed by Alice", "2026-12-02"];
        // Automatic: the largest size that fits, never above 72 points.
        let (size, wrapped) = fit(&text, None, 1000.0, 1000.0).unwrap();
        assert_eq!((size, wrapped.len()), (72.0, 2));
        let (size, wrapped) = fit(&text, None, 200.0, 30.0).unwrap();
        assert!((MIN_AUTO_SIZE..MAX_AUTO_SIZE).contains(&size), "{size}");
        assert!(block_height(size, wrapped.len(), HELVETICA_METRICS) <= 30.0);
        assert!(fit(&text, None, 200.0, 30.0 + 1.0).unwrap().0 >= size);
        // Wider than tall: the text wraps instead of shrinking to nothing.
        let long = "word ".repeat(40);
        let (size, wrapped) = fit(&[&long], None, 150.0, 60.0).unwrap();
        assert!(wrapped.len() > 1 && size >= MIN_AUTO_SIZE, "{size} {wrapped:?}");
        for line in &wrapped {
            assert!(helvetica(line).iter().map(|g| g.width).sum::<f64>() * size / 1000.0 <= 150.0);
        }
        // A narrow box: a smaller size rather than a word broken in pieces
        // ("Signed" = 3113, so 45 points hold it whole up to 14.45 points).
        assert_eq!(
            fit(&["Signed"], None, 45.0, 195.0).unwrap(),
            (14.45, vec!["Signed".to_owned()])
        );
        // A word too wide even at the smallest size is broken, at the size
        // where the other words stay whole.
        let (size, wrapped) = fit(
            &["Signed by averyveryveryverylongaddress@example.com"],
            None,
            45.0,
            195.0,
        )
        .unwrap();
        assert_eq!(wrapped[0], "Signed");
        assert!(size > 10.0 && wrapped.len() > 3, "{size} {wrapped:?}");
        // Too much text: an error, not unreadable or cut text.
        let huge = "word ".repeat(2000);
        assert!(matches!(fit(&[&huge], None, 150.0, 60.0), Err(Error::InvalidInput(_))));
        // A fixed size is used as is, or refused if the text does not fit.
        assert_eq!(fit(&text, Some(10.0), 200.0, 30.0).unwrap().0, 10.0);
        assert!(fit(&text, Some(40.0), 200.0, 30.0).is_err());
        assert!(fit(&text, Some(0.0), 200.0, 30.0).is_err());
        assert!(fit(&text, Some(f64::NAN), 200.0, 30.0).is_err());
    }

    #[test]
    fn rotations() {
        assert_eq!(
            [0, 90, 180, 270, 360, -90, 450, 45].map(normalize_rotation),
            [0, 90, 180, 270, 0, 270, 90, 0]
        );
    }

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
