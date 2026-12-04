//! Encoders for downsampled images: baseline JPEG, written here from ITU-T
//! T.81 (sequential DCT, Huffman coding with the example tables of Annex K,
//! 4:2:0 chroma subsampling for colour images), and Flate (zlib) through
//! `miniz_oxide`, with the PNG "Paeth" predictor (ISO 32000-1 7.4.4.4).

use super::Pixels;

/// Quantization tables of T.81 Annex K (K.1 luminance, K.2 chrominance), in
/// row order. Scaled by the quality (see [`quantization`]).
const LUMINANCE: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, //
    12, 12, 14, 19, 26, 58, 60, 55, //
    14, 13, 16, 24, 40, 57, 69, 56, //
    14, 17, 22, 29, 51, 87, 80, 62, //
    18, 22, 37, 56, 68, 109, 103, 77, //
    24, 35, 55, 64, 81, 104, 113, 92, //
    49, 64, 78, 87, 103, 121, 120, 101, //
    72, 92, 95, 98, 112, 100, 103, 99,
];
const CHROMINANCE: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, //
    18, 21, 26, 66, 99, 99, 99, 99, //
    24, 26, 56, 99, 99, 99, 99, 99, //
    47, 66, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99, //
    99, 99, 99, 99, 99, 99, 99, 99,
];

/// Huffman tables of T.81 Annex K.3: the number of codes of each length (1
/// to 16 bits) and the symbols in code order.
struct TableSpec {
    counts: [u8; 16],
    symbols: &'static [u8],
}

const DC_LUMINANCE: TableSpec = TableSpec {
    counts: [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
    symbols: &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
};
const DC_CHROMINANCE: TableSpec = TableSpec {
    counts: [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0],
    symbols: &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
};
const AC_LUMINANCE: TableSpec = TableSpec {
    counts: [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D],
    symbols: &[
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71,
        0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72,
        0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
        0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83,
        0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3,
        0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
        0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
        0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
    ],
};
const AC_CHROMINANCE: TableSpec = TableSpec {
    counts: [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77],
    symbols: &[
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
        0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1,
        0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x35, 0x36,
        0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58,
        0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A,
        0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A,
        0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA,
        0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
        0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
    ],
};

/// The code (right-aligned) and its length for each symbol.
struct Huffman {
    codes: [(u16, u8); 256],
}

impl Huffman {
    /// The canonical codes of a table (T.81 Annex C).
    fn new(spec: &TableSpec) -> Huffman {
        let mut codes = [(0u16, 0u8); 256];
        let mut code = 0u16;
        let mut k = 0;
        for (i, &count) in spec.counts.iter().enumerate() {
            for _ in 0..count {
                if let Some(&symbol) = spec.symbols.get(k) {
                    codes[usize::from(symbol)] = (code, i as u8 + 1);
                }
                code = code.wrapping_add(1);
                k += 1;
            }
            code = code.wrapping_shl(1);
        }
        Huffman { codes }
    }
}

/// The natural (row-order) index of each coefficient in zigzag order.
fn zigzag() -> [usize; 64] {
    let mut order = [0usize; 64];
    let mut k = 0;
    for diagonal in 0..15usize {
        let cells = (0..8).filter_map(|x| {
            let y = diagonal.checked_sub(x)?;
            (y < 8).then_some((x, y))
        });
        let cells: Vec<(usize, usize)> = cells.collect();
        // Even diagonals run up and to the right, odd ones down and left.
        let ordered: Vec<(usize, usize)> = if diagonal % 2 == 0 {
            cells.into_iter().collect()
        } else {
            cells.into_iter().rev().collect()
        };
        for (x, y) in ordered {
            order[k] = y * 8 + x;
            k += 1;
        }
    }
    order
}

/// A quantization table for `quality` (1 to 100; 50 is the Annex K table
/// itself, higher divides it down, lower multiplies it up).
fn quantization(base: &[u16; 64], quality: u8) -> [u16; 64] {
    let q = u32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    base.map(|v| ((u32::from(v) * scale + 50) / 100).clamp(1, 255) as u16)
}

/// The forward DCT of T.81 A.3.3 on a level-shifted 8×8 block, quantized:
/// coefficients in row order.
struct Dct {
    /// `cos[u][x] = C(u)/2 · cos((2x+1)uπ/16)`.
    cos: [[f32; 8]; 8],
}

impl Dct {
    fn new() -> Dct {
        let mut cos = [[0f32; 8]; 8];
        for (u, row) in cos.iter_mut().enumerate() {
            let c = if u == 0 { std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
            for (x, v) in row.iter_mut().enumerate() {
                *v = (c / 2.0 * (((2 * x + 1) * u) as f64 * std::f64::consts::PI / 16.0).cos()) as f32;
            }
        }
        Dct { cos }
    }

    fn quantized(&self, block: &[f32; 64], table: &[u16; 64]) -> [i32; 64] {
        // Rows first, then columns: F = C · f · Cᵀ.
        let mut tmp = [0f32; 64];
        for y in 0..8 {
            for u in 0..8 {
                tmp[y * 8 + u] = (0..8).map(|x| self.cos[u][x] * block[y * 8 + x]).sum();
            }
        }
        let mut out = [0i32; 64];
        for v in 0..8 {
            for u in 0..8 {
                let f: f32 = (0..8).map(|y| self.cos[v][y] * tmp[y * 8 + u]).sum();
                out[v * 8 + u] = (f / f32::from(table[v * 8 + u])).round() as i32;
            }
        }
        out
    }
}

/// Entropy-coded data with byte stuffing (a 0xFF byte is followed by 0x00).
struct BitWriter {
    out: Vec<u8>,
    bits: u32,
    count: u32,
}

impl BitWriter {
    fn put(&mut self, value: u16, length: u8) {
        if length == 0 {
            return;
        }
        let length = u32::from(length);
        self.bits = (self.bits << length) | (u32::from(value) & ((1 << length) - 1));
        self.count += length;
        while self.count >= 8 {
            let byte = (self.bits >> (self.count - 8)) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0);
            }
            self.count -= 8;
            self.bits &= (1 << self.count) - 1;
        }
    }

    /// Pads the last byte with 1 bits (T.81 F.1.2.3).
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            let pad = 8 - self.count as u8;
            self.put(0xFF, pad);
        }
        self.out
    }
}

/// The size category of a coefficient and its additional bits (T.81
/// F.1.2.1: negative values are stored as `value - 1` in `size` bits).
fn category(value: i32) -> (u8, u16) {
    let size = (32 - value.unsigned_abs().leading_zeros()) as u8;
    let bits = if value < 0 { value - 1 } else { value };
    (size, (bits as u32 & ((1u32 << size) - 1)) as u16)
}

/// One component's coding state.
struct Component<'t> {
    table: [u16; 64],
    dc: &'t Huffman,
    ac: &'t Huffman,
    previous_dc: i32,
}

fn encode_block(w: &mut BitWriter, coefficients: &[i32; 64], component: &mut Component<'_>, order: &[usize; 64]) {
    let dc = coefficients[0];
    let (size, bits) = category(dc - component.previous_dc);
    component.previous_dc = dc;
    let (code, length) = component.dc.codes[usize::from(size)];
    w.put(code, length);
    w.put(bits, size);
    let mut run = 0u8;
    for &natural in &order[1..] {
        let value = coefficients[natural];
        if value == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            let (code, length) = component.ac.codes[0xF0];
            w.put(code, length);
            run -= 16;
        }
        let (size, bits) = category(value);
        let (code, length) = component.ac.codes[usize::from((run << 4) | size)];
        w.put(code, length);
        w.put(bits, size);
        run = 0;
    }
    if run > 0 {
        let (code, length) = component.ac.codes[0x00];
        w.put(code, length);
    }
}

/// Encodes gray (1 channel) or RGB (3 channels, stored as YCbCr 4:2:0)
/// pixels as a baseline JPEG with a JFIF header. `None` for other channel
/// counts or sizes beyond 65 535 pixels.
pub(crate) fn jpeg(pixels: &Pixels, quality: u8) -> Option<Vec<u8>> {
    let (w, h, c) = (pixels.width, pixels.height, pixels.channels);
    if !matches!(c, 1 | 3) || w == 0 || h == 0 || w > 65_535 || h > 65_535 || pixels.data.len() < w * h * c {
        return None;
    }
    let order = zigzag();
    let luma_table = quantization(&LUMINANCE, quality);
    let chroma_table = quantization(&CHROMINANCE, quality);
    let tables = [
        (DC_LUMINANCE, 0x00u8),
        (AC_LUMINANCE, 0x10),
        (DC_CHROMINANCE, 0x01),
        (AC_CHROMINANCE, 0x11),
    ];
    let mut out = vec![0xFF, 0xD8];
    // JFIF APP0: version 1.01, no density (aspect 1:1), no thumbnail.
    out.extend_from_slice(&[0xFF, 0xE0, 0, 16]);
    out.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    let segment = |out: &mut Vec<u8>, marker: u8, body: &[u8]| {
        out.extend_from_slice(&[0xFF, marker]);
        out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(body);
    };
    // DQT.
    let mut dqt = Vec::new();
    for (id, table) in [(0u8, &luma_table), (1, &chroma_table)]
        .into_iter()
        .take(if c == 3 { 2 } else { 1 })
    {
        dqt.push(id);
        dqt.extend(order.iter().map(|&i| table[i] as u8));
    }
    segment(&mut out, 0xDB, &dqt);
    // SOF0: 8-bit samples; Y sampled 2×2 in colour images, Cb and Cr 1×1.
    let mut sof = vec![8];
    sof.extend_from_slice(&(h as u16).to_be_bytes());
    sof.extend_from_slice(&(w as u16).to_be_bytes());
    sof.push(c as u8);
    if c == 3 {
        sof.extend_from_slice(&[1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    } else {
        sof.extend_from_slice(&[1, 0x11, 0]);
    }
    segment(&mut out, 0xC0, &sof);
    // DHT.
    let mut dht = Vec::new();
    for (spec, class_id) in tables.iter().take(if c == 3 { 4 } else { 2 }) {
        dht.push(*class_id);
        dht.extend_from_slice(&spec.counts);
        dht.extend_from_slice(spec.symbols);
    }
    segment(&mut out, 0xC4, &dht);
    // SOS: one interleaved scan of every component, coefficients 0 to 63.
    let mut sos = vec![c as u8];
    if c == 3 {
        sos.extend_from_slice(&[1, 0x00, 2, 0x11, 3, 0x11]);
    } else {
        sos.extend_from_slice(&[1, 0x00]);
    }
    sos.extend_from_slice(&[0, 63, 0]);
    segment(&mut out, 0xDA, &sos);

    let huffman = [&DC_LUMINANCE, &AC_LUMINANCE, &DC_CHROMINANCE, &AC_CHROMINANCE].map(Huffman::new);
    let dct = Dct::new();
    let mut writer = BitWriter {
        out: Vec::with_capacity(w * h * c / 8),
        bits: 0,
        count: 0,
    };
    let mut luma = Component {
        table: luma_table,
        dc: &huffman[0],
        ac: &huffman[1],
        previous_dc: 0,
    };
    let mut chroma = [0, 1].map(|_| Component {
        table: chroma_table,
        dc: &huffman[2],
        ac: &huffman[3],
        previous_dc: 0,
    });
    // A sample of channel `k` at (x, y), the edges repeated past the image.
    let sample = |x: usize, y: usize, k: usize| -> f32 {
        let (x, y) = (x.min(w - 1), y.min(h - 1));
        f32::from(pixels.data[(y * w + x) * c + k])
    };
    let ycbcr = |x: usize, y: usize| -> [f32; 3] {
        let (r, g, b) = (sample(x, y, 0), sample(x, y, 1), sample(x, y, 2));
        [
            0.299 * r + 0.587 * g + 0.114 * b,
            -0.168_736 * r - 0.331_264 * g + 0.5 * b + 128.0,
            0.5 * r - 0.418_688 * g - 0.081_312 * b + 128.0,
        ]
    };
    let mcu = if c == 3 { 16 } else { 8 };
    let mut block = [0f32; 64];
    for my in (0..h).step_by(mcu) {
        for mx in (0..w).step_by(mcu) {
            if c == 1 {
                for (i, v) in block.iter_mut().enumerate() {
                    *v = sample(mx + i % 8, my + i / 8, 0) - 128.0;
                }
                encode_block(&mut writer, &dct.quantized(&block, &luma.table), &mut luma, &order);
                continue;
            }
            // Four luminance blocks, then Cb and Cr averaged over 2×2.
            for (bx, by) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                for (i, v) in block.iter_mut().enumerate() {
                    *v = ycbcr(mx + bx + i % 8, my + by + i / 8)[0] - 128.0;
                }
                encode_block(&mut writer, &dct.quantized(&block, &luma.table), &mut luma, &order);
            }
            let mut chroma_blocks = [[0f32; 64]; 2];
            for i in 0..64 {
                let (x, y) = (mx + (i % 8) * 2, my + (i / 8) * 2);
                let mut sum = [0f32; 2];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let p = ycbcr(x + dx, y + dy);
                    sum[0] += p[1];
                    sum[1] += p[2];
                }
                chroma_blocks[0][i] = sum[0] / 4.0 - 128.0;
                chroma_blocks[1][i] = sum[1] / 4.0 - 128.0;
            }
            for (component, block) in chroma.iter_mut().zip(&chroma_blocks) {
                let coefficients = dct.quantized(block, &component.table);
                encode_block(&mut writer, &coefficients, component, &order);
            }
        }
    }
    out.extend_from_slice(&writer.finish());
    out.extend_from_slice(&[0xFF, 0xD9]);
    Some(out)
}

/// `rows` (each `row_len` bytes, `bpp` bytes per pixel) with the PNG Paeth
/// predictor applied, compressed with zlib: the data of a `FlateDecode`
/// stream with `/Predictor 15`.
pub(crate) fn flate_png(data: &[u8], row_len: usize, bpp: usize) -> Vec<u8> {
    let rows = data.len().checked_div(row_len).unwrap_or(0);
    let mut filtered = Vec::with_capacity(rows * (row_len + 1));
    let zero = vec![0u8; row_len];
    for y in 0..rows {
        let row = &data[y * row_len..(y + 1) * row_len];
        let prev = if y == 0 {
            &zero[..]
        } else {
            &data[(y - 1) * row_len..y * row_len]
        };
        filtered.push(4);
        for i in 0..row_len {
            let left = if i >= bpp { row[i - bpp] } else { 0 };
            let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
            filtered.push(row[i].wrapping_sub(super::png::paeth(left, prev[i], up_left)));
        }
    }
    miniz_oxide::deflate::compress_to_vec_zlib(&filtered, 6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    #[test]
    fn tables_are_well_formed() {
        for spec in [&DC_LUMINANCE, &DC_CHROMINANCE, &AC_LUMINANCE, &AC_CHROMINANCE] {
            let total: usize = spec.counts.iter().map(|&c| usize::from(c)).sum();
            assert_eq!(total, spec.symbols.len());
        }
        let order = zigzag();
        assert_eq!(&order[..10], &[0, 1, 8, 16, 9, 2, 3, 10, 17, 24]);
        assert_eq!(order[63], 63);
        let mut sorted = order;
        sorted.sort_unstable();
        assert!(sorted.iter().enumerate().all(|(i, &v)| i == v));
        assert_eq!(quantization(&LUMINANCE, 50), LUMINANCE);
        assert!(quantization(&LUMINANCE, 100).iter().all(|&v| v == 1));
    }

    #[test]
    fn categories() {
        assert_eq!(category(0), (0, 0));
        assert_eq!(category(1), (1, 1));
        assert_eq!(category(-1), (1, 0));
        assert_eq!(category(-3), (2, 0));
        assert_eq!(category(5), (3, 5));
        assert_eq!(category(-1024), (11, 1023));
    }

    /// A test picture, `w` × `h`, `c` channels: smooth gradients, plus a
    /// hard edge when `neutral` (every channel equal, so no colour edge for
    /// the 4:2:0 chroma subsampling to blur).
    fn picture(w: usize, h: usize, c: usize, neutral: bool) -> Pixels {
        let mut data = Vec::with_capacity(w * h * c);
        for y in 0..h {
            for x in 0..w {
                for k in 0..c {
                    let v = match neutral {
                        true if x > w / 2 => 200,
                        true => x * 150 / w + y * 60 / h,
                        false => x * 120 / w + y * 60 / h + k * 30,
                    };
                    data.push(v as u8);
                }
            }
        }
        Pixels {
            width: w,
            height: h,
            channels: c,
            data,
            alpha: None,
        }
    }

    fn decode(jpeg: &[u8], c: usize) -> Vec<u8> {
        let space = if c == 1 { ColorSpace::Luma } else { ColorSpace::RGB };
        let options = DecoderOptions::default().jpeg_set_out_colorspace(space);
        JpegDecoder::new_with_options(ZCursor::new(jpeg), options)
            .decode()
            .unwrap()
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let mse = a
            .iter()
            .zip(b)
            .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
            .sum::<f64>()
            / a.len() as f64;
        10.0 * (255.0 * 255.0 / mse.max(1e-9)).log10()
    }

    #[test]
    fn round_trips_through_a_decoder() {
        // Sizes that are not multiples of the MCU exercise the edge padding.
        for (w, h, c) in [(37, 21, 1), (40, 33, 3), (16, 16, 3), (1, 1, 3), (9, 1, 1), (300, 7, 3)] {
            for neutral in [true, false] {
                let p = picture(w, h, c, neutral);
                let encoded = jpeg(&p, 90).unwrap();
                let decoded = decode(&encoded, c);
                assert_eq!(decoded.len(), w * h * c, "{w}x{h}x{c}");
                let quality = psnr(&p.data, &decoded);
                assert!(quality > 34.0, "{w}x{h}x{c} neutral={neutral}: {quality:.1} dB");
            }
        }
        assert!(jpeg(&picture(4, 4, 4, true), 90).is_none());
    }

    #[test]
    fn lower_quality_is_smaller() {
        let p = picture(64, 64, 3, true);
        assert!(jpeg(&p, 30).unwrap().len() < jpeg(&p, 95).unwrap().len());
    }

    #[test]
    fn flate_round_trip() {
        let data: Vec<u8> = (0..60u8).collect();
        let compressed = flate_png(&data, 12, 3);
        let flate = crate::object::Object::Name(crate::object::Name::new(&b"FlateDecode"[..]));
        let mut parms = crate::object::Dict::new();
        let key = |k: &str| crate::object::Name::new(k.as_bytes().to_vec());
        parms.insert(key("Predictor"), crate::object::Object::Integer(15));
        parms.insert(key("Colors"), crate::object::Object::Integer(3));
        parms.insert(key("Columns"), crate::object::Object::Integer(4));
        let parms = crate::object::Object::Dictionary(parms);
        let decoded = crate::filters::decode(&compressed, Some(&flate), Some(&parms), 1 << 20).unwrap();
        assert_eq!(&decoded[..], &data[..]);
    }
}
