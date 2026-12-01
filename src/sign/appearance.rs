//! Visible signature appearances: text lines and an optional JPEG image.

use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjId, Object, PdfString, Stream};
use crate::write::{IncrementalUpdate, name, write_object};

/// How a visible signature looks. Used when [`SignOptions::rect`](super::SignOptions::rect)
/// is set; invisible signatures get an empty appearance.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Appearance {
    /// Text lines. `None` (default): generated from the signature metadata
    /// ("Digitally signed by ...", date, reason, location).
    pub text: Option<Vec<String>>,
    /// Font size in points. `None` (default): the largest size that fits.
    pub font_size: Option<f64>,
    /// An image drawn on the left of the text (or filling the box if there
    /// is no text).
    pub image: Option<JpegImage>,
}

impl Appearance {
    /// Sets explicit text lines.
    pub fn with_text(mut self, lines: Vec<String>) -> Self {
        self.text = Some(lines);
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

/// WinAnsi bytes for `text` (Latin-1 range; other characters become `?`).
fn win_ansi(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| match c as u32 {
            0x20..=0x7E | 0xA0..=0xFF => c as u8,
            _ => b'?',
        })
        .collect()
}

/// Builds the appearance stream for a widget of size `rect`. The image
/// object is added to `update` the first time and then reused through
/// `image_id` (several widgets share one copy of the image).
pub(crate) fn build<'a>(
    update: &mut IncrementalUpdate<'_, 'a>,
    rect: Rect,
    appearance: &Appearance,
    default_lines: Vec<String>,
    image_id: &mut Option<ObjId>,
) -> Object<'a> {
    let (w, h) = (rect.width(), rect.height());
    let lines = appearance.text.clone().unwrap_or(default_lines);
    let mut content = Vec::new();
    let mut resources = Dict::new();
    let margin = (w.min(h) * 0.05).clamp(1.0, 4.0);
    let mut text_x = margin;

    if let Some(image) = &appearance.image {
        let image_id = *image_id.get_or_insert_with(|| update.add(image.xobject()));
        let mut xobjects = Dict::new();
        xobjects.insert(key("Im1"), Object::Reference(image_id));
        resources.insert(key("XObject"), Object::Dictionary(xobjects));
        // Image area: the whole box without text, else the left 40%.
        let area_w = if lines.is_empty() {
            w - 2.0 * margin
        } else {
            w * 0.4 - margin
        };
        let area_h = h - 2.0 * margin;
        let scale = (area_w / f64::from(image.width)).min(area_h / f64::from(image.height));
        let (iw, ih) = (f64::from(image.width) * scale, f64::from(image.height) * scale);
        let (ix, iy) = (margin + (area_w - iw) / 2.0, margin + (area_h - ih) / 2.0);
        content.extend_from_slice(format!("q {iw:.2} 0 0 {ih:.2} {ix:.2} {iy:.2} cm /Im1 Do Q\n").as_bytes());
        text_x = margin + area_w + margin;
    }

    if !lines.is_empty() {
        let mut font = Dict::new();
        font.insert(key("Type"), name("Font"));
        font.insert(key("Subtype"), name("Type1"));
        font.insert(key("BaseFont"), name("Helvetica"));
        font.insert(key("Encoding"), name("WinAnsiEncoding"));
        let mut fonts = Dict::new();
        fonts.insert(key("F1"), Object::Dictionary(font));
        resources.insert(key("Font"), Object::Dictionary(fonts));

        let text_w = (w - text_x - margin).max(1.0);
        let text_h = (h - 2.0 * margin).max(1.0);
        let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1).max(1) as f64;
        // Helvetica averages about 0.5 em per character; 1.2 em line spacing.
        let fit = (text_h / (lines.len() as f64 * 1.2)).min(text_w / (longest * 0.5));
        let size = appearance.font_size.unwrap_or(fit).clamp(2.0, 72.0);
        let leading = size * 1.2;
        let top = h - margin - size;
        content.extend_from_slice(format!("BT /F1 {size:.2} Tf {text_x:.2} {top:.2} Td {leading:.2} TL\n").as_bytes());
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                content.extend_from_slice(b"T* ");
            }
            write_object(&mut content, &Object::String(PdfString::new(win_ansi(line))));
            content.extend_from_slice(b" Tj\n");
        }
        content.extend_from_slice(b"ET\n");
    }

    let mut dict = Dict::new();
    dict.insert(key("Type"), name("XObject"));
    dict.insert(key("Subtype"), name("Form"));
    dict.insert(
        key("BBox"),
        Object::Array(vec![
            Object::Real(0.0),
            Object::Real(0.0),
            Object::Real(w),
            Object::Real(h),
        ]),
    );
    dict.insert(key("Resources"), Object::Dictionary(resources));
    Object::Stream(Stream::new(dict, content))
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

    #[test]
    fn win_ansi_mapping() {
        assert_eq!(win_ansi("Città €"), b"Citt\xe0 ?");
    }
}
