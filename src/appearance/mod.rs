//! Building blocks for appearance streams, shared by the strategies that
//! write them (visible signatures, filled form fields): text layout with
//! Helvetica or an embedded TrueType font, font embedding, and widget
//! rotation. `place` (drawing an appearance into page content) is shared by
//! form flattening and appending pages; the rest is built only with `sign`
//! or `form`.

#[cfg(any(feature = "sign", feature = "form"))]
pub(crate) mod embed;
#[cfg(any(feature = "sign", feature = "form"))]
pub(crate) mod pdfa;
#[cfg(any(feature = "form", feature = "append"))]
pub(crate) mod place;
#[cfg(any(feature = "sign", feature = "form"))]
pub(crate) mod text;
#[cfg(any(feature = "sign", feature = "form"))]
pub(crate) mod truetype;

#[cfg(any(feature = "sign", feature = "form"))]
use crate::object::Name;

#[cfg(any(feature = "sign", feature = "form"))]
pub(crate) fn key(k: &str) -> Name<'static> {
    Name::new(k.as_bytes().to_vec())
}

/// Normalises a rotation in degrees to 0, 90, 180 or 270 (anything that is
/// not a multiple of 90 counts as 0).
#[cfg(any(feature = "sign", feature = "form"))]
pub(crate) fn normalize_rotation(degrees: i64) -> i32 {
    match degrees.rem_euclid(360) {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

#[cfg(all(test, any(feature = "sign", feature = "form")))]
mod tests {
    use super::*;

    #[test]
    fn rotations() {
        assert_eq!(
            [0, 90, 180, 270, 360, -90, 450, 45].map(normalize_rotation),
            [0, 90, 180, 270, 0, 270, 90, 0]
        );
    }
}
