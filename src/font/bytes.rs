//! Bounds-checked big-endian readers for binary font formats.
//! Every accessor returns `None` instead of panicking on short input.

#[inline]
pub(crate) fn u8_at(d: &[u8], off: usize) -> Option<u8> {
    d.get(off).copied()
}

#[inline]
pub(crate) fn u16_at(d: &[u8], off: usize) -> Option<u16> {
    let b = d.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
pub(crate) fn u32_at(d: &[u8], off: usize) -> Option<u32> {
    let b = d.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Big-endian unsigned integer of 1 to 4 bytes.
#[inline]
pub(crate) fn uint_at(d: &[u8], off: usize, size: usize) -> Option<u32> {
    if !(1..=4).contains(&size) {
        return None;
    }
    let b = d.get(off..off.checked_add(size)?)?;
    Some(b.iter().fold(0u32, |acc, &x| acc << 8 | u32::from(x)))
}

/// `d[off..off + len]`, if in bounds.
#[inline]
pub(crate) fn slice(d: &[u8], off: usize, len: usize) -> Option<&[u8]> {
    d.get(off..off.checked_add(len)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_are_bounds_checked() {
        let d = [0x12, 0x34, 0x56, 0x78];
        assert_eq!(u16_at(&d, 0), Some(0x1234));
        assert_eq!(u16_at(&d, 3), None);
        assert_eq!(u32_at(&d, 0), Some(0x1234_5678));
        assert_eq!(u32_at(&d, 1), None);
        assert_eq!(uint_at(&d, 1, 3), Some(0x34_5678));
        assert_eq!(uint_at(&d, 0, 5), None);
        assert_eq!(slice(&d, 2, 2), Some(&d[2..]));
        assert_eq!(slice(&d, usize::MAX, 2), None);
    }
}
