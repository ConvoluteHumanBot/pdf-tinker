//! PNG images (ISO/IEC 15948, W3C PNG 3rd edition), read for appending
//! them as pages. Most PNGs go into the PDF without decompressing them
//! again (their zlib data becomes a `FlateDecode` stream with the PNG
//! predictor); the others (transparency, interlacing, 16 bits, or when they
//! are downsampled) are decoded here into 8-bit [`Pixels`].
//!
//! Chunk CRCs are not checked; ancillary chunks other than `tRNS` and
//! `pHYs` (gamma, ICC profiles, text) are ignored, so colours are taken as
//! sRGB.

use super::Pixels;
use crate::error::{Error, Result};
use crate::object::{Dict, Name, Object, PdfString, Stream};

const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn bad() -> Error {
    Error::InvalidInput("not a valid PNG image")
}

/// Whether `data` starts like a PNG file.
pub(crate) fn is_png(data: &[u8]) -> bool {
    data.starts_with(SIGNATURE)
}

/// A PNG file's header, palette, transparency, resolution and compressed
/// image data.
#[derive(Debug, Clone)]
pub(crate) struct Png<'d> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    bit_depth: u8,
    color_type: u8,
    interlaced: bool,
    palette: Option<&'d [u8]>,
    transparency: Option<&'d [u8]>,
    /// Pixels per inch (horizontal, vertical), from `pHYs`.
    pub(crate) density: Option<(f64, f64)>,
    /// The `IDAT` chunks' data, concatenated: one zlib stream.
    idat: Vec<u8>,
}

impl<'d> Png<'d> {
    /// Reads the chunks of a PNG file (no decompression).
    pub(crate) fn parse(data: &'d [u8]) -> Result<Png<'d>> {
        let mut rest = data.strip_prefix(SIGNATURE).ok_or_else(bad)?;
        let mut header = None;
        let (mut palette, mut transparency, mut density) = (None, None, None);
        let mut idat = Vec::new();
        while rest.len() >= 12 {
            let len = usize::try_from(u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]])).map_err(|_| bad())?;
            let kind: [u8; 4] = [rest[4], rest[5], rest[6], rest[7]];
            let body = rest.get(8..8usize.checked_add(len).ok_or_else(bad)?).ok_or_else(bad)?;
            rest = rest.get(12 + len..).unwrap_or(&[]);
            match &kind {
                b"IHDR" if header.is_none() => header = Some(body),
                b"PLTE" => palette = Some(body),
                b"tRNS" => transparency = Some(body),
                b"pHYs" if body.len() >= 9 && body[8] == 1 => {
                    // Pixels per metre.
                    let x = f64::from(u32::from_be_bytes([body[0], body[1], body[2], body[3]]));
                    let y = f64::from(u32::from_be_bytes([body[4], body[5], body[6], body[7]]));
                    if x > 0.0 && y > 0.0 {
                        density = Some((x * 0.0254, y * 0.0254));
                    }
                }
                b"IDAT" => idat.extend_from_slice(body),
                b"IEND" => break,
                _ => {}
            }
        }
        let h = header.filter(|h| h.len() >= 13).ok_or_else(bad)?;
        let width = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
        let height = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
        let (bit_depth, color_type) = (h[8], h[9]);
        let valid_depth = match color_type {
            0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
            3 => matches!(bit_depth, 1 | 2 | 4 | 8),
            2 | 4 | 6 => matches!(bit_depth, 8 | 16),
            _ => false,
        };
        if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 || !valid_depth {
            return Err(bad());
        }
        if h[10] != 0 || h[11] != 0 || h[12] > 1 || idat.is_empty() {
            return Err(bad());
        }
        let palette = match color_type {
            3 => Some(
                palette
                    .filter(|p| !p.is_empty() && p.len() % 3 == 0 && p.len() <= 768)
                    .ok_or_else(bad)?,
            ),
            _ => None,
        };
        // tRNS is not allowed with an alpha channel; a wrong size is ignored.
        let transparency = transparency.filter(|t| match color_type {
            0 => t.len() == 2,
            2 => t.len() == 6,
            3 => !t.is_empty(),
            _ => false,
        });
        Ok(Png {
            width,
            height,
            bit_depth,
            color_type,
            interlaced: h[12] == 1,
            palette,
            transparency,
            density,
            idat,
        })
    }

    /// Samples per pixel as stored.
    fn samples(&self) -> usize {
        match self.color_type {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        }
    }

    /// The size of the decompressed data: each row of each pass, with its
    /// filter byte. `None` on overflow.
    fn raw_size(&self) -> Option<usize> {
        let bits = self.samples() * usize::from(self.bit_depth);
        let mut total = 0usize;
        for (w, h) in self.passes() {
            if w == 0 || h == 0 {
                continue;
            }
            let row = w.checked_mul(bits)?.div_ceil(8).checked_add(1)?;
            total = total.checked_add(row.checked_mul(h)?)?;
        }
        Some(total)
    }

    /// Width and height of each pass: one for a plain image, seven for
    /// Adam7.
    fn passes(&self) -> Vec<(usize, usize)> {
        let (w, h) = (self.width as usize, self.height as usize);
        if !self.interlaced {
            return vec![(w, h)];
        }
        ADAM7
            .iter()
            .map(|&(x0, y0, dx, dy)| (w.saturating_sub(x0).div_ceil(dx), h.saturating_sub(y0).div_ceil(dy)))
            .collect()
    }

    /// Whether the compressed data can go into the PDF as it is, as a
    /// `FlateDecode` stream with the PNG predictor: gray, RGB or palette
    /// images of at most 8 bits per sample, not interlaced, without
    /// transparency.
    pub(crate) fn passes_through(&self) -> bool {
        !self.interlaced && self.transparency.is_none() && matches!(self.color_type, 0 | 2 | 3) && self.bit_depth <= 8
    }

    /// The image XObject for a PNG that [passes through](Png::passes_through):
    /// the `IDAT` data as is, after checking that it decompresses to the
    /// whole image (`limit` bounds that).
    pub(crate) fn passthrough_xobject(&self, limit: usize) -> Result<Object<'static>> {
        self.inflate(limit)?;
        let key = |k: &str| Name::new(k.as_bytes().to_vec());
        let name = |n: &str| Object::Name(Name::new(n.as_bytes().to_vec()));
        let colors = self.samples() as i64;
        let mut parms = Dict::new();
        parms.insert(key("Predictor"), Object::Integer(15));
        parms.insert(key("Colors"), Object::Integer(colors));
        parms.insert(key("BitsPerComponent"), Object::Integer(i64::from(self.bit_depth)));
        parms.insert(key("Columns"), Object::Integer(i64::from(self.width)));
        let mut d = image_dict(self.width, self.height, i64::from(self.bit_depth));
        let space = match (self.color_type, self.palette) {
            (3, Some(p)) => Object::Array(vec![
                name("Indexed"),
                name("DeviceRGB"),
                Object::Integer((p.len() / 3) as i64 - 1),
                Object::String(PdfString::new(p.to_vec())),
            ]),
            (2, _) => name("DeviceRGB"),
            _ => name("DeviceGray"),
        };
        d.insert(key("ColorSpace"), space);
        d.insert(key("Filter"), name("FlateDecode"));
        d.insert(key("DecodeParms"), Object::Dictionary(parms));
        Ok(Object::Stream(Stream::new(d, self.idat.clone())))
    }

    /// Decompresses the image data, refusing it if it is shorter than the
    /// image (truncated or damaged) or larger than `limit`.
    fn inflate(&self, limit: usize) -> Result<Vec<u8>> {
        let size = self
            .raw_size()
            .filter(|&s| s <= limit)
            .ok_or(Error::LimitExceeded("PNG image too large"))?;
        let flate = Object::Name(Name::new(&b"FlateDecode"[..]));
        // More data than the image needs is as invalid as less.
        let data = crate::filters::decode(&self.idat, Some(&flate), None, size).map_err(|_| bad())?;
        if data.len() < size {
            return Err(bad());
        }
        Ok(data.into_owned())
    }

    /// Decodes the image into 8-bit samples: gray or RGB (palettes are
    /// expanded), with an alpha channel when the image has transparency
    /// (an alpha channel or `tRNS`) that is not fully opaque. 16-bit samples
    /// keep their high byte (rounded). `limit` bounds the decompressed data
    /// and the decoded pixels.
    pub(crate) fn decode(&self, limit: usize) -> Result<Pixels> {
        let (w, h) = (self.width as usize, self.height as usize);
        let channels = match self.color_type {
            2 | 3 | 6 => 3,
            _ => 1,
        };
        let pixels = w.checked_mul(h).ok_or(Error::LimitExceeded("PNG image too large"))?;
        if pixels.checked_mul(channels + 1).is_none_or(|n| n > limit) {
            return Err(Error::LimitExceeded("PNG image too large"));
        }
        let raw = self.inflate(limit)?;
        let mut data = vec![0u8; pixels * channels];
        let has_alpha = matches!(self.color_type, 4 | 6) || self.transparency.is_some();
        let mut alpha = if has_alpha { vec![255u8; pixels] } else { Vec::new() };
        let samples = self.samples();
        let depth = usize::from(self.bit_depth);
        let bpp = (samples * depth).div_ceil(8).max(1);
        let mut offset = 0;
        let starts: Vec<(usize, usize, usize, usize)> = if self.interlaced {
            ADAM7.to_vec()
        } else {
            vec![(0, 0, 1, 1)]
        };
        for (&(pw, ph), &(x0, y0, dx, dy)) in self.passes().iter().zip(&starts) {
            if pw == 0 || ph == 0 {
                continue;
            }
            let row_len = (pw * samples * depth).div_ceil(8);
            let mut prev = vec![0u8; row_len];
            let mut row = vec![0u8; row_len];
            let mut values = vec![0u16; pw * samples];
            for y in 0..ph {
                let filter = raw[offset];
                row.copy_from_slice(&raw[offset + 1..offset + 1 + row_len]);
                offset += 1 + row_len;
                unfilter(filter, &mut row, &prev, bpp)?;
                unpack(&row, depth, &mut values);
                let out_y = y0 + y * dy;
                for x in 0..pw {
                    let i = out_y * w + x0 + x * dx;
                    let v = &values[x * samples..(x + 1) * samples];
                    self.store(v, i, &mut data, &mut alpha);
                }
                std::mem::swap(&mut prev, &mut row);
            }
        }
        let alpha = (has_alpha && alpha.iter().any(|&a| a != 255)).then_some(alpha);
        Ok(Pixels {
            width: w,
            height: h,
            channels,
            data,
            alpha,
        })
    }

    /// Stores the samples `v` (as read, at the image's bit depth) of the
    /// pixel at index `i`.
    fn store(&self, v: &[u16], i: usize, data: &mut [u8], alpha: &mut [u8]) {
        let depth = u32::from(self.bit_depth);
        let scale = |s: u16| -> u8 {
            match depth {
                16 => ((u32::from(s) * 255 + 32_767) / 65_535) as u8,
                8 => s as u8,
                d => (u32::from(s) * 255 / ((1 << d) - 1)) as u8,
            }
        };
        let key = |at: usize| -> Option<u16> {
            let t = self.transparency?;
            Some(u16::from_be_bytes([*t.get(at)?, *t.get(at + 1)?]))
        };
        match self.color_type {
            0 => {
                data[i] = scale(v[0]);
                if key(0) == Some(v[0]) {
                    alpha[i] = 0;
                }
            }
            2 => {
                for c in 0..3 {
                    data[i * 3 + c] = scale(v[c]);
                }
                if (0..3).all(|c| key(c * 2) == Some(v[c])) {
                    alpha[i] = 0;
                }
            }
            3 => {
                let index = usize::from(v[0]);
                let palette = self.palette.unwrap_or(&[]);
                // An index past the palette is black.
                for c in 0..3 {
                    data[i * 3 + c] = palette.get(index * 3 + c).copied().unwrap_or(0);
                }
                if let Some(&a) = self.transparency.and_then(|t| t.get(index)) {
                    alpha[i] = a;
                }
            }
            4 => {
                data[i] = scale(v[0]);
                alpha[i] = scale(v[1]);
            }
            _ => {
                for c in 0..3 {
                    data[i * 3 + c] = scale(v[c]);
                }
                alpha[i] = scale(v[3]);
            }
        }
    }
}

/// Adam7 passes: first column, first row, column step, row step.
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

/// Undoes the PNG filter of one row (ISO/IEC 15948, 9), given the previous
/// row (zeros for the first row of a pass) and the bytes per pixel.
fn unfilter(filter: u8, row: &mut [u8], prev: &[u8], bpp: usize) -> Result<()> {
    for i in 0..row.len() {
        let left = if i >= bpp { row[i - bpp] } else { 0 };
        let up = prev[i];
        let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
        let predicted = match filter {
            0 => 0,
            1 => left,
            2 => up,
            3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
            4 => paeth(left, up, up_left),
            _ => return Err(bad()),
        };
        row[i] = row[i].wrapping_add(predicted);
    }
    Ok(())
}

pub(crate) fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Splits a row into samples of `depth` bits (1, 2, 4, 8 or 16).
fn unpack(row: &[u8], depth: usize, out: &mut [u16]) {
    match depth {
        8 => out.iter_mut().zip(row).for_each(|(o, &b)| *o = u16::from(b)),
        16 => out
            .iter_mut()
            .zip(row.chunks_exact(2))
            .for_each(|(o, b)| *o = u16::from_be_bytes([b[0], b[1]])),
        d => {
            let per_byte = 8 / d;
            let mask = (1u16 << d) - 1;
            for (i, o) in out.iter_mut().enumerate() {
                let byte = u16::from(row[i / per_byte]);
                let shift = 8 - d * (i % per_byte + 1);
                *o = (byte >> shift) & mask;
            }
        }
    }
}

/// The start of an image XObject dictionary.
pub(crate) fn image_dict(width: u32, height: u32, bits: i64) -> Dict<'static> {
    let key = |k: &str| Name::new(k.as_bytes().to_vec());
    let name = |n: &str| Object::Name(Name::new(n.as_bytes().to_vec()));
    let mut d = Dict::new();
    d.insert(key("Type"), name("XObject"));
    d.insert(key("Subtype"), name("Image"));
    d.insert(key("Width"), Object::Integer(i64::from(width)));
    d.insert(key("Height"), Object::Integer(i64::from(height)));
    d.insert(key("BitsPerComponent"), Object::Integer(bits));
    d
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A PNG file from raw (filtered) scanlines, compressed with miniz_oxide.
    pub(crate) fn png(
        width: u32,
        height: u32,
        depth: u8,
        color: u8,
        interlace: u8,
        raw: &[u8],
        extra: &[(&[u8; 4], &[u8])],
    ) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        let mut chunk = |kind: &[u8; 4], body: &[u8]| {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out.extend_from_slice(&[0; 4]); // CRC, not checked.
        };
        let mut ihdr = width.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[depth, color, 0, 0, interlace]);
        chunk(b"IHDR", &ihdr);
        for (kind, body) in extra {
            chunk(kind, body);
        }
        chunk(b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(raw, 6));
        chunk(b"IEND", &[]);
        out
    }

    #[test]
    fn gray_and_rgb() {
        // 2x2 gray, filter None.
        let p = png(2, 2, 8, 0, 0, &[0, 10, 20, 0, 30, 40], &[]);
        let parsed = Png::parse(&p).unwrap();
        assert!(parsed.passes_through());
        let px = parsed.decode(1 << 20).unwrap();
        assert_eq!((px.channels, px.data, px.alpha), (1, vec![10, 20, 30, 40], None));
        // 2x1 RGB with Sub filter.
        let p = png(2, 1, 8, 2, 0, &[1, 10, 20, 30, 5, 5, 5], &[]);
        let px = Png::parse(&p).unwrap().decode(1 << 20).unwrap();
        assert_eq!(px.data, vec![10, 20, 30, 15, 25, 35]);
    }

    #[test]
    fn low_bit_depths_and_palettes() {
        // 4x1 2-bit gray: 0, 1, 2, 3 -> 0, 85, 170, 255.
        let p = png(4, 1, 2, 0, 0, &[0, 0b0001_1011], &[]);
        assert_eq!(
            Png::parse(&p).unwrap().decode(1 << 20).unwrap().data,
            vec![0, 85, 170, 255]
        );
        // 3x1 1-bit palette with tRNS on index 1.
        let plte: &[u8] = &[255, 0, 0, 0, 0, 255];
        let p = png(
            3,
            1,
            1,
            3,
            0,
            &[0, 0b0100_0000],
            &[(b"PLTE", plte), (b"tRNS", &[255, 0])],
        );
        let parsed = Png::parse(&p).unwrap();
        assert!(!parsed.passes_through());
        let px = parsed.decode(1 << 20).unwrap();
        assert_eq!(px.data, vec![255, 0, 0, 0, 0, 255, 255, 0, 0]);
        assert_eq!(px.alpha, Some(vec![255, 0, 255]));
    }

    #[test]
    fn sixteen_bits_and_alpha() {
        // 1x1 RGBA, 16 bits.
        let p = png(1, 1, 16, 6, 0, &[0, 0xFF, 0xFF, 0x80, 0x00, 0, 0, 0x7F, 0xFF], &[]);
        let px = Png::parse(&p).unwrap().decode(1 << 20).unwrap();
        assert_eq!((px.data, px.alpha), (vec![255, 128, 0], Some(vec![127])));
        // Gray + alpha, fully opaque: no alpha.
        let p = png(1, 1, 8, 4, 0, &[0, 9, 255], &[]);
        assert_eq!(Png::parse(&p).unwrap().decode(1 << 20).unwrap().alpha, None);
    }

    #[test]
    fn interlaced() {
        // 3x3 gray, Adam7: pass 1 = (0,0); pass 2 empty (x0 4); pass 3 empty
        // (y0 4); pass 4 = (2,0); pass 5 = (0,2),(2,2); pass 6 = (1,0),(1,2);
        // pass 7 = (0,1),(1,1),(2,1).
        let raw = [0, 1, 0, 3, 0, 7, 9, 0, 2, 0, 8, 0, 4, 5, 6];
        let p = png(3, 3, 8, 0, 1, &raw, &[]);
        let px = Png::parse(&p).unwrap().decode(1 << 20).unwrap();
        assert_eq!(px.data, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn refusals() {
        assert!(Png::parse(b"\x89PNG\r\n\x1a\n").is_err());
        // Truncated image data.
        let p = png(4, 4, 8, 0, 0, &[0, 1, 2, 3, 4], &[]);
        assert!(Png::parse(&p).unwrap().decode(1 << 20).is_err());
        // Bad depth for RGB.
        assert!(Png::parse(&png(1, 1, 4, 2, 0, &[0, 0], &[])).is_err());
        // Palette image without PLTE.
        assert!(Png::parse(&png(1, 1, 8, 3, 0, &[0, 0], &[])).is_err());
        // Over the limit.
        let p = png(2, 2, 8, 0, 0, &[0, 1, 2, 0, 3, 4], &[]);
        assert!(matches!(
            Png::parse(&p).unwrap().decode(4),
            Err(Error::LimitExceeded(_))
        ));
    }

    #[test]
    fn resolution() {
        // 11811 pixels per metre = 300 dpi.
        let phys = [0, 0, 0x2E, 0x23, 0, 0, 0x2E, 0x23, 1];
        let p = png(1, 1, 8, 0, 0, &[0, 0], &[(b"pHYs", &phys)]);
        let (x, y) = Png::parse(&p).unwrap().density.unwrap();
        assert!((x - 300.0).abs() < 0.01 && (y - 300.0).abs() < 0.01);
    }
}
