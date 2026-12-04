//! The two EXIF fields that change how a photo is placed on a page: its
//! orientation and its resolution, from the first image file directory
//! (IFD0) of the TIFF structure in a JPEG's APP1 segment (EXIF 2.32, 4.6).
//! Everything is read with bounds checks; anything damaged reads as absent.

/// What a JPEG's EXIF data says about its placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Exif {
    /// 1 to 8 (EXIF 2.32, Orientation tag 0x0112); 1 = upright.
    pub(crate) orientation: u8,
    /// Pixels per inch (horizontal, vertical), when given.
    pub(crate) density: Option<(f64, f64)>,
}

const ORIENTATION: u16 = 0x0112;
const X_RESOLUTION: u16 = 0x011A;
const Y_RESOLUTION: u16 = 0x011B;
const RESOLUTION_UNIT: u16 = 0x0128;
/// TIFF field types used here.
const SHORT: u16 = 3;
const RATIONAL: u16 = 5;
/// At most this many IFD entries are read.
const MAX_ENTRIES: usize = 512;

/// Reads the TIFF structure `tiff` (the APP1 payload after `Exif\0\0`).
/// `None` when it is not a TIFF structure.
pub(crate) fn read(tiff: &[u8]) -> Option<Exif> {
    let big = match tiff.get(..4)? {
        [b'M', b'M', 0, 42] => true,
        [b'I', b'I', 42, 0] => false,
        _ => return None,
    };
    let r = Reader { data: tiff, big };
    let ifd = usize::try_from(r.u32(4)?).ok()?;
    let count = usize::from(r.u16(ifd)?).min(MAX_ENTRIES);
    let mut orientation = 1;
    let (mut x, mut y, mut unit) = (None, None, 2);
    for i in 0..count {
        let entry = ifd.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let (Some(tag), Some(kind)) = (r.u16(entry), r.u16(entry + 2)) else {
            break;
        };
        match (tag, kind) {
            (ORIENTATION, SHORT) => {
                orientation = r.u16(entry + 8).filter(|o| (1..=8).contains(o)).map_or(1, |o| o as u8);
            }
            (RESOLUTION_UNIT, SHORT) => unit = r.u16(entry + 8).unwrap_or(2),
            (X_RESOLUTION, RATIONAL) => x = r.rational_at(entry + 8),
            (Y_RESOLUTION, RATIONAL) => y = r.rational_at(entry + 8),
            _ => {}
        }
    }
    // Unit 2: inch (the default), 3: centimetre; 1 (none) gives no size.
    let scale = match unit {
        2 => Some(1.0),
        3 => Some(2.54),
        _ => None,
    };
    let density = match (x, y, scale) {
        (Some(x), Some(y), Some(s)) if x > 0.0 && y > 0.0 => Some((x * s, y * s)),
        _ => None,
    };
    Some(Exif { orientation, density })
}

struct Reader<'d> {
    data: &'d [u8],
    big: bool,
}

impl Reader<'_> {
    fn u16(&self, at: usize) -> Option<u16> {
        let b: [u8; 2] = self.data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    /// The RATIONAL whose offset is stored at `at` (a rational takes 8
    /// bytes, so it never fits in the entry itself).
    fn rational_at(&self, at: usize) -> Option<f64> {
        let offset = usize::try_from(self.u32(at)?).ok()?;
        let (n, d) = (self.u32(offset)?, self.u32(offset.checked_add(4)?)?);
        (d != 0).then(|| f64::from(n) / f64::from(d))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A TIFF structure with IFD0 holding `orientation` and, if given, a
    /// resolution in `unit`; big- or little-endian.
    pub(crate) fn tiff(big: bool, orientation: u16, resolution: Option<(u32, u16)>) -> Vec<u8> {
        let u16b = |v: u16| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let u32b = |v: u32| if big { v.to_be_bytes() } else { v.to_le_bytes() };
        let mut t = if big {
            b"MM\0\x2A".to_vec()
        } else {
            b"II\x2A\0".to_vec()
        };
        t.extend_from_slice(&u32b(8));
        let entries: u16 = if resolution.is_some() { 4 } else { 1 };
        t.extend_from_slice(&u16b(entries));
        let data_at = 8 + 2 + 12 * u32::from(entries) + 4;
        let entry = |t: &mut Vec<u8>, tag: u16, kind: u16, value: [u8; 4]| {
            t.extend_from_slice(&u16b(tag));
            t.extend_from_slice(&u16b(kind));
            t.extend_from_slice(&u32b(1));
            t.extend_from_slice(&value);
        };
        let short = |v: u16| {
            let b = u16b(v);
            [b[0], b[1], 0, 0]
        };
        entry(&mut t, ORIENTATION, SHORT, short(orientation));
        if let Some((_, unit)) = resolution {
            entry(&mut t, X_RESOLUTION, RATIONAL, u32b(data_at));
            entry(&mut t, Y_RESOLUTION, RATIONAL, u32b(data_at + 8));
            entry(&mut t, RESOLUTION_UNIT, SHORT, short(unit));
        }
        t.extend_from_slice(&u32b(0)); // No next IFD.
        if let Some((dpi, _)) = resolution {
            for _ in 0..2 {
                t.extend_from_slice(&u32b(dpi));
                t.extend_from_slice(&u32b(1));
            }
        }
        t
    }

    #[test]
    fn orientation_and_resolution() {
        for big in [true, false] {
            assert_eq!(
                read(&tiff(big, 6, Some((300, 2)))),
                Some(Exif {
                    orientation: 6,
                    density: Some((300.0, 300.0))
                })
            );
            let cm = read(&tiff(big, 1, Some((100, 3)))).unwrap();
            assert_eq!(cm.density, Some((254.0, 254.0)));
            assert_eq!(read(&tiff(big, 8, None)).unwrap().density, None);
            // Unit 1: no absolute size.
            assert_eq!(read(&tiff(big, 1, Some((72, 1)))).unwrap().density, None);
            // Out-of-range orientation reads as upright.
            assert_eq!(read(&tiff(big, 9, None)).unwrap().orientation, 1);
        }
        assert_eq!(read(b"XX\0\x2A"), None);
    }

    #[test]
    fn damaged_structures_never_panic() {
        let t = tiff(true, 6, Some((300, 2)));
        for n in 0..t.len() {
            let _ = read(&t[..n]);
        }
        let mut t2 = t.clone();
        for i in 4..t2.len() {
            t2[i] = 0xFF;
            let _ = read(&t2);
        }
    }
}
