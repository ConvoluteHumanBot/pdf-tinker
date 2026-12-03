//! Building blocks for appearance streams, shared by the strategies that
//! write them (visible signatures, filled form fields): text layout with
//! Helvetica or an embedded TrueType font, font embedding, and widget
//! rotation.

// Until form filling generates appearances (EDITING.md, step 4), a form-only
// build leaves this module unused.
#![cfg_attr(not(feature = "sign"), allow(dead_code))]

pub(crate) mod embed;
pub(crate) mod text;
pub(crate) mod truetype;

use crate::object::Name;

pub(crate) fn key(k: &str) -> Name<'static> {
    Name::new(k.as_bytes().to_vec())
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

#[cfg(test)]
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
