//! Visible signature appearances: the caller's text, word-wrapped to the
//! box in Helvetica or an embedded TrueType font, and an optional JPEG
//! image on its left or right. The layout and the font embedding are
//! shared with form filling ([`crate::appearance`]).

use crate::appearance::embed::{EmbeddedFont, embed_font};
use crate::appearance::pdfa::{Conformance, embedded_fonts_required};
use crate::appearance::text::{Glyph, HELVETICA_METRICS, LEADING, Metrics, block_height, fit_text, helvetica_glyph};
use crate::appearance::truetype::TrueTypeFont;
use crate::appearance::{key, normalize_rotation};
use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, ObjId, Object, PdfString, Stream};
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
    /// an [`Error::MissingGlyph`]); without, the characters of Helvetica
    /// with WinAnsiEncoding (Latin-1 plus a few such as `€`, `–`, `“”`),
    /// and any other is an [`Error::MissingGlyph`] too: pdfrs never draws a
    /// substitute.
    pub text: String,
    /// The font of the text. Default: `None`, Helvetica, one of the
    /// standard fonts every viewer has, so it is not embedded: small, but
    /// limited to WinAnsiEncoding and not allowed by PDF/A or PDF/UA. In a
    /// document that declares PDF/A or PDF/UA (`pdfaid:part` or
    /// `pdfuaid:part` in its XMP metadata), text without
    /// a font is an [`Error::InvalidInput`]: pdfrs bundles no font program,
    /// so it never writes a non-conforming appearance.
    ///
    /// A [`TrueTypeFont`] is embedded (only the glyphs used, when its
    /// license allows) in the form PDF/A requires: use one for documents
    /// that must stay PDF/A or PDF/UA, or for text beyond Western European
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

/// What the appearances of one signature share: the image and the embedded
/// font, each written to the update once, and whether the document
/// requires embedded fonts (PDF/A, PDF/UA).
#[derive(Default)]
pub(crate) struct Shared {
    image: Option<ObjId>,
    font: Option<EmbeddedFont>,
    /// The standard the document declares that needs embedded fonts.
    required: Option<Conformance>,
}

impl Shared {
    /// The shared state for a signature on `doc`.
    pub(crate) fn for_document(doc: &Document<'_>) -> Self {
        Shared {
            required: embedded_fonts_required(doc),
            ..Shared::default()
        }
    }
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
            Error::InvalidInput("the appearance text does not fit in the signature rectangle"),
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
        // Helvetica is not embedded: PDF/A and PDF/UA forbid it (ISO 19005-2
        // 6.2.11.4.1, ISO 14289-1 7.21.4.1), and pdfrs bundles no font
        // program to embed instead.
        match shared.required {
            Some(Conformance::PdfA) => {
                return Err(Error::InvalidInput(
                    "PDF/A needs embedded fonts: set Appearance::font for the appearance text",
                ));
            }
            Some(Conformance::PdfUa) => {
                return Err(Error::InvalidInput(
                    "PDF/UA needs embedded fonts: set Appearance::font for the appearance text",
                ));
            }
            None => {}
        }
        let mut helvetica = Dict::new();
        helvetica.insert(key("Type"), name("Font"));
        helvetica.insert(key("Subtype"), name("Type1"));
        helvetica.insert(key("BaseFont"), name("Helvetica"));
        helvetica.insert(key("Encoding"), name("WinAnsiEncoding"));
        let glyph = |c: char| helvetica_glyph(c).ok_or(Error::MissingGlyph(c));
        let paragraphs = lines
            .map(|l| l.chars().map(glyph).collect::<Result<Vec<Glyph>>>())
            .collect::<Result<Vec<_>>>()?;
        return Ok(Shaped {
            paragraphs,
            space: glyph(' ')?,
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
}
