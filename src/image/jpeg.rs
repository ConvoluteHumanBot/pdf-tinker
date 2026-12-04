//! JPEG images embedded as they are (`DCTDecode`): the header fields a PDF
//! image dictionary needs, plus the resolution and the EXIF orientation
//! (used when appending images as pages).

use super::exif;
use crate::error::{Error, Result};
use crate::object::{Dict, Name, Object, Stream};

/// A JPEG image, embedded as is (`DCTDecode`).
#[cfg(feature = "sign")]
#[derive(Debug, Clone, PartialEq)]
pub struct JpegImage {
    data: Vec<u8>,
    header: Header,
}

#[cfg(feature = "sign")]
impl JpegImage {
    /// Reads the dimensions and color components of a baseline or
    /// progressive JPEG.
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        let header = Header::read(&data)?;
        Ok(JpegImage { data, header })
    }

    /// Width in pixels.
    pub(crate) fn width(&self) -> u32 {
        self.header.width
    }

    /// Height in pixels.
    pub(crate) fn height(&self) -> u32 {
        self.header.height
    }

    /// The image XObject: the JPEG data as is.
    pub(crate) fn xobject(&self) -> Object<'static> {
        xobject(&self.data, &self.header)
    }
}

/// The header fields of a JPEG, read without decoding it.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(not(feature = "append"), allow(dead_code))]
pub(crate) struct Header {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) components: u8,
    /// Bits per sample (8 for baseline and most progressive images).
    pub(crate) precision: u8,
    /// The frame (SOF) marker: 0xC0 baseline, 0xC1 extended, 0xC2
    /// progressive (Huffman coding); the others are lossless or arithmetic
    /// coding.
    pub(crate) frame: u8,
    /// An Adobe APP14 segment: 4-component images store inverted values.
    pub(crate) adobe: bool,
    /// Pixels per inch (horizontal, vertical), from JFIF or EXIF.
    pub(crate) density: Option<(f64, f64)>,
    /// EXIF orientation, 1 to 8 (1 when absent).
    pub(crate) orientation: u8,
}

impl Header {
    /// Walks the segments up to the frame header (SOF). A damaged JFIF or
    /// EXIF segment is ignored; a damaged frame header is an error.
    pub(crate) fn read(data: &[u8]) -> Result<Header> {
        let bad = || Error::InvalidInput("not a valid JPEG image");
        if !data.starts_with(&[0xFF, 0xD8]) {
            return Err(bad());
        }
        let mut pos = 2;
        let mut adobe = false;
        let mut jfif = None;
        let mut exif = None;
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
                0xE0 if jfif.is_none() => jfif = jfif_density(segment),
                0xE1 if exif.is_none() => exif = segment.strip_prefix(b"Exif\0\0").and_then(exif::read),
                0xEE if segment.starts_with(b"Adobe") => adobe = true,
                // SOF0..SOF15 except DHT (C4), JPG (C8) and DAC (CC).
                0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                    if segment.len() < 6 {
                        return Err(bad());
                    }
                    let precision = segment[0];
                    let height = u32::from(u16::from_be_bytes([segment[1], segment[2]]));
                    let width = u32::from(u16::from_be_bytes([segment[3], segment[4]]));
                    let components = segment[5];
                    if width == 0 || height == 0 || !matches!(components, 1 | 3 | 4) {
                        return Err(bad());
                    }
                    let density = jfif.or(exif.and_then(|e: exif::Exif| e.density));
                    return Ok(Header {
                        width,
                        height,
                        components,
                        precision,
                        frame: marker,
                        adobe,
                        density,
                        orientation: exif.map_or(1, |e| e.orientation),
                    });
                }
                0xDA => break, // Start of scan: no frame header found before it.
                _ => {}
            }
            pos += 2 + len;
        }
        Err(bad())
    }
}

/// Decodes a JPEG (with `zune-jpeg`) into gray (1-component images) or RGB
/// samples (the others; CMYK and YCCK are converted). `limit` bounds the
/// decoded samples, checked before decoding.
#[cfg(feature = "append")]
pub(crate) fn decode(data: &[u8], header: &Header, limit: usize) -> Result<super::Pixels> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    let (width, height) = (header.width as usize, header.height as usize);
    // zune-jpeg converts four components as Adobe's inverted CMYK. Without
    // the Adobe marker the values are plain CMYK (as `xobject` passes them,
    // without /Decode): those are read as CMYK and converted here.
    let plain_cmyk = header.components == 4 && !header.adobe;
    let (channels, space) = match header.components {
        1 => (1, ColorSpace::Luma),
        _ if plain_cmyk => (4, ColorSpace::CMYK),
        _ => (3, ColorSpace::RGB),
    };
    let size = width.saturating_mul(height).saturating_mul(channels);
    if size > limit {
        return Err(Error::LimitExceeded("JPEG image too large to decode"));
    }
    let options = DecoderOptions::default()
        .set_max_width(65_535)
        .set_max_height(65_535)
        .jpeg_set_out_colorspace(space);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    let samples = decoder
        .decode()
        .map_err(|_| Error::InvalidInput("the JPEG image could not be decoded"))?;
    match decoder.dimensions() {
        Some((w, h)) if w == width && h == height && samples.len() == size => {
            let (channels, data) = if plain_cmyk {
                (3, cmyk_to_rgb(&samples))
            } else {
                (channels, samples)
            };
            Ok(super::Pixels {
                width,
                height,
                channels,
                data,
                alpha: None,
            })
        }
        _ => Err(Error::InvalidInput("the JPEG image could not be decoded")),
    }
}

/// Plain (not inverted) CMYK samples to RGB, the naive conversion of
/// ISO 32000-1 10.3.5: each component is (1 - colour) x (1 - black).
#[cfg(feature = "append")]
fn cmyk_to_rgb(cmyk: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(cmyk.len() / 4 * 3);
    for px in cmyk.chunks_exact(4) {
        let white = 255 - u32::from(px[3]);
        for &c in &px[..3] {
            let v = ((255 - u32::from(c)) * white + 127) / 255;
            rgb.push(u8::try_from(v).unwrap_or(u8::MAX));
        }
    }
    rgb
}

/// The density of a JFIF APP0 segment, in pixels per inch, when it gives
/// one (units 1, dots per inch, or 2, dots per centimetre; 0 is only an
/// aspect ratio).
fn jfif_density(segment: &[u8]) -> Option<(f64, f64)> {
    let rest = segment.strip_prefix(b"JFIF\0")?;
    let units = *rest.get(2)?;
    let x = f64::from(u16::from_be_bytes([*rest.get(3)?, *rest.get(4)?]));
    let y = f64::from(u16::from_be_bytes([*rest.get(5)?, *rest.get(6)?]));
    let scale = match units {
        1 => 1.0,
        2 => 2.54,
        _ => return None,
    };
    (x > 0.0 && y > 0.0).then_some((x * scale, y * scale))
}

/// A `DCTDecode` image XObject for JPEG `data`.
pub(crate) fn xobject(data: &[u8], header: &Header) -> Object<'static> {
    let Header {
        width,
        height,
        components,
        adobe,
        ..
    } = *header;
    let key = |k: &str| Name::new(k.as_bytes().to_vec());
    let name = |n: &str| Object::Name(Name::new(n.as_bytes().to_vec()));
    let mut d = Dict::new();
    d.insert(key("Type"), name("XObject"));
    d.insert(key("Subtype"), name("Image"));
    d.insert(key("Width"), Object::Integer(i64::from(width)));
    d.insert(key("Height"), Object::Integer(i64::from(height)));
    let space = match components {
        1 => "DeviceGray",
        3 => "DeviceRGB",
        _ => "DeviceCMYK",
    };
    d.insert(key("ColorSpace"), name(space));
    d.insert(key("BitsPerComponent"), Object::Integer(8));
    d.insert(key("Filter"), name("DCTDecode"));
    if components == 4 && adobe {
        // Adobe CMYK JPEGs store inverted values.
        let decode = [1, 0, 1, 0, 1, 0, 1, 0].map(Object::Integer).to_vec();
        d.insert(key("Decode"), Object::Array(decode));
    }
    Object::Stream(Stream::new(d, data.to_vec()))
}

#[cfg(test)]
pub(crate) mod tests {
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
        let h = Header::read(&jpeg(640, 480, 3)).unwrap();
        assert_eq!((h.width, h.height, h.components), (640, 480, 3));
        // Units 0 in the JFIF segment: an aspect ratio, not a density.
        assert_eq!((h.density, h.orientation, h.precision), (None, 1, 8));
        assert!(Header::read(b"not a jpeg").is_err());
        assert!(Header::read(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 2]).is_err());
        assert!(Header::read(&jpeg(0, 10, 3)).is_err());
        // Truncated segment.
        let mut t = jpeg(10, 10, 1);
        t.truncate(12);
        assert!(Header::read(&t).is_err());
    }

    #[cfg(feature = "sign")]
    #[test]
    fn jpeg_images() {
        let img = JpegImage::from_bytes(jpeg(640, 480, 3)).unwrap();
        assert_eq!((img.width(), img.height()), (640, 480));
        assert!(JpegImage::from_bytes(b"not a jpeg".to_vec()).is_err());
    }

    /// Decoded CMYK follows the same rule as the XObject: inverted values
    /// with the Adobe marker (/Decode [1 0 ...]), plain values without it.
    #[cfg(feature = "append")]
    #[test]
    fn cmyk_decoding_follows_the_adobe_marker() {
        use zune_jpeg::JpegDecoder;
        use zune_jpeg::zune_core::bytestream::ZCursor;
        use zune_jpeg::zune_core::colorspace::ColorSpace;
        use zune_jpeg::zune_core::options::DecoderOptions;

        let adobe = include_bytes!("../../tests/data/images/cmyk.jpg").to_vec();
        let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::CMYK);
        let raw = JpegDecoder::new_with_options(ZCursor::new(&adobe[..]), options)
            .decode()
            .unwrap();
        // The same file without its APP14 segment.
        let at = adobe
            .windows(7)
            .position(|w| w[..2] == [0xFF, 0xEE] && &w[4..] == b"Ado")
            .unwrap();
        let len = usize::from(u16::from_be_bytes([adobe[at + 2], adobe[at + 3]]));
        let mut plain = adobe.clone();
        plain.drain(at..at + 2 + len);

        let header = Header::read(&adobe).unwrap();
        assert!(header.adobe);
        let inverted: Vec<u8> = raw.iter().map(|v| 255 - v).collect();
        let got = decode(&adobe, &header, usize::MAX).unwrap();
        assert_eq!(got.channels, 3);
        for (a, b) in got.data.iter().zip(cmyk_to_rgb(&inverted)) {
            assert!(a.abs_diff(b) <= 1, "{a} {b}");
        }
        let header = Header::read(&plain).unwrap();
        assert!(!header.adobe);
        let got = decode(&plain, &header, usize::MAX).unwrap();
        assert_eq!((got.channels, got.data), (3, cmyk_to_rgb(&raw)));
        assert_eq!(cmyk_to_rgb(&[0, 255, 0, 0, 0, 0, 0, 255]), [255, 0, 255, 0, 0, 0]);
    }

    #[test]
    fn jfif_densities() {
        let mut d = jpeg(10, 10, 1);
        // Units 1 (dpi), 300 x 150.
        d[13..18].copy_from_slice(&[1, 0x01, 0x2C, 0x00, 0x96]);
        assert_eq!(Header::read(&d).unwrap().density, Some((300.0, 150.0)));
        // Units 2 (dots per cm).
        d[13] = 2;
        let (x, _) = Header::read(&d).unwrap().density.unwrap();
        assert!((x - 762.0).abs() < 1e-9);
        // A zero density is ignored.
        d[14..16].copy_from_slice(&[0, 0]);
        assert_eq!(Header::read(&d).unwrap().density, None);
    }
}
