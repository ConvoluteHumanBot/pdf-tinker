//! PNG and TIFF predictors used by FlateDecode / LZWDecode (`/DecodeParms`).

use crate::object::Dict;

pub(crate) struct PredictorParams {
    predictor: i64,
    colors: usize,
    bits_per_component: usize,
    columns: usize,
}

impl PredictorParams {
    pub(crate) fn from_dict(parms: Option<&Dict<'_>>) -> Option<Self> {
        let p = parms?;
        let predictor = p.get_i64("Predictor").unwrap_or(1);
        if predictor <= 1 {
            return None;
        }
        let clamp = |v: Option<i64>, default: i64, max: i64| v.unwrap_or(default).clamp(1, max) as usize;
        Some(PredictorParams {
            predictor,
            colors: clamp(p.get_i64("Colors"), 1, 32),
            bits_per_component: clamp(p.get_i64("BitsPerComponent"), 8, 16),
            columns: clamp(p.get_i64("Columns"), 1, 1 << 24),
        })
    }
}

/// Undoes the predictor described by `parms`, if any.
pub(crate) fn apply(data: Vec<u8>, parms: Option<&Dict<'_>>) -> Vec<u8> {
    match PredictorParams::from_dict(parms) {
        None => data,
        Some(p) if p.predictor == 2 => tiff(data, &p),
        Some(p) => png(&data, &p),
    }
}

fn png(data: &[u8], p: &PredictorParams) -> Vec<u8> {
    let bits_per_pixel = p.colors * p.bits_per_component;
    let bpp = bits_per_pixel.div_ceil(8).max(1);
    let row_len = (bits_per_pixel * p.columns).div_ceil(8);
    let mut out = Vec::with_capacity(data.len());
    let mut prev = vec![0u8; row_len];
    let mut row = vec![0u8; row_len];
    for chunk in data.chunks(row_len + 1) {
        let (&filter, bytes) = match chunk.split_first() {
            Some(x) => x,
            None => break,
        };
        let n = bytes.len();
        row[..n].copy_from_slice(bytes);
        row[n..].fill(0);
        for i in 0..n {
            let left = if i >= bpp { row[i - bpp] } else { 0 };
            let up = prev[i];
            let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
            let predicted = match filter {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => paeth(left, up, up_left),
                _ => 0, // 0 = None; unknown filter types are treated as None.
            };
            row[i] = row[i].wrapping_add(predicted);
        }
        out.extend_from_slice(&row[..n]);
        std::mem::swap(&mut prev, &mut row);
    }
    out
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let pa = (p - i16::from(a)).abs();
    let pb = (p - i16::from(b)).abs();
    let pc = (p - i16::from(c)).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn tiff(mut data: Vec<u8>, p: &PredictorParams) -> Vec<u8> {
    let row_len = (p.colors * p.bits_per_component * p.columns).div_ceil(8);
    if row_len == 0 {
        return data;
    }
    match p.bits_per_component {
        8 => {
            for row in data.chunks_mut(row_len) {
                for i in p.colors..row.len() {
                    row[i] = row[i].wrapping_add(row[i - p.colors]);
                }
            }
        }
        16 => {
            let stride = p.colors * 2;
            for row in data.chunks_mut(row_len) {
                let mut i = stride;
                while i + 1 < row.len() {
                    let prev = u16::from_be_bytes([row[i - stride], row[i - stride + 1]]);
                    let cur = u16::from_be_bytes([row[i], row[i + 1]]);
                    row[i..i + 2].copy_from_slice(&cur.wrapping_add(prev).to_be_bytes());
                    i += 2;
                }
            }
        }
        _ => {} // Sub-byte TIFF prediction is rare; leave data unchanged.
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{Name, Object};

    fn parms(predictor: i64, columns: i64, colors: i64) -> Dict<'static> {
        let mut d = Dict::new();
        d.insert(Name::new(&b"Predictor"[..]), Object::Integer(predictor));
        d.insert(Name::new(&b"Columns"[..]), Object::Integer(columns));
        d.insert(Name::new(&b"Colors"[..]), Object::Integer(colors));
        d
    }

    #[test]
    fn png_up_and_sub() {
        // Two rows of 3 bytes: row 1 uses Sub, row 2 uses Up.
        let encoded = [1, 10, 5, 5, 2, 1, 1, 1];
        let d = parms(12, 3, 1);
        assert_eq!(apply(encoded.to_vec(), Some(&d)), [10, 15, 20, 11, 16, 21]);
    }

    #[test]
    fn png_average_and_paeth() {
        let d = parms(15, 2, 1);
        // Row 1: None [100, 50]. Row 2: Average. Row 3: Paeth.
        let encoded = [0, 100, 50, 3, 10, 10, 4, 1, 1];
        let out = apply(encoded.to_vec(), Some(&d));
        // Avg row: [10 + 100/2, 10 + (60+50)/2] = [60, 65]
        // Paeth row: first byte: left=0, up=60, ul=0 -> 60 => 61; second: left=61, up=65, ul=60 -> p=66 -> closest is up (65) => 66
        assert_eq!(out, [100, 50, 60, 65, 61, 66]);
    }

    #[test]
    fn tiff_predictor() {
        let d = parms(2, 4, 1);
        assert_eq!(apply(vec![1, 1, 1, 1], Some(&d)), [1, 2, 3, 4]);
    }

    #[test]
    fn no_predictor_is_identity() {
        assert_eq!(apply(vec![1, 2, 3], None), [1, 2, 3]);
        assert_eq!(apply(vec![1, 2, 3], Some(&parms(1, 1, 1))), [1, 2, 3]);
    }
}
