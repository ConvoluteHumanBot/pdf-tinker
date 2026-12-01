//! Approximate metrics for the standard 14 fonts, used when a simple font
//! has no `/Widths` array. Widths are in glyph space (1/1000 em).
//!
//! Only the regular faces of each family are tabulated (bold/italic
//! variants differ slightly); this precision is enough for text layout.
//!
//! The width tables are derived from Adobe's Core 14 AFM files,
//! Copyright (c) 1985-1997 Adobe Systems Incorporated. See
//! THIRD_PARTY_NOTICES.md.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StandardFont {
    Helvetica,
    Times,
    Courier,
    Symbol,
    ZapfDingbats,
}

impl StandardFont {
    /// Classifies a `/BaseFont` name, including common aliases.
    pub(crate) fn classify(base_font: &str) -> Option<Self> {
        let name = strip_subset_prefix(base_font).to_ascii_lowercase();
        if name.contains("courier") {
            Some(StandardFont::Courier)
        } else if name.contains("times") {
            Some(StandardFont::Times)
        } else if name.contains("helvetica") || name.contains("arial") {
            Some(StandardFont::Helvetica)
        } else if name.starts_with("symbol") {
            Some(StandardFont::Symbol)
        } else if name.contains("dingbats") {
            Some(StandardFont::ZapfDingbats)
        } else {
            None
        }
    }

    /// Width of `ch` in 1/1000 em.
    pub(crate) fn width(self, ch: Option<char>) -> f64 {
        let ascii = ch.filter(|c| (' '..='~').contains(c)).map(|c| c as usize - 0x20);
        match self {
            StandardFont::Courier => 600.0,
            StandardFont::Helvetica => ascii.map_or(556.0, |i| f64::from(HELVETICA[i])),
            StandardFont::Times => ascii.map_or(500.0, |i| f64::from(TIMES_ROMAN[i])),
            StandardFont::Symbol | StandardFont::ZapfDingbats => 600.0,
        }
    }
}

/// Removes a subset tag such as `ABCDEF+`.
pub(crate) fn strip_subset_prefix(name: &str) -> &str {
    match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => name,
    }
}

/// Helvetica widths for U+0020..=U+007E.
#[rustfmt::skip]
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// Times-Roman widths for U+0020..=U+007E.
#[rustfmt::skip]
const TIMES_ROMAN: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278,
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444,
    921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722,
    556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500,
    333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500,
    500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification() {
        assert_eq!(StandardFont::classify("Helvetica-Bold"), Some(StandardFont::Helvetica));
        assert_eq!(StandardFont::classify("ABCDEF+ArialMT"), Some(StandardFont::Helvetica));
        assert_eq!(StandardFont::classify("TimesNewRomanPSMT"), Some(StandardFont::Times));
        assert_eq!(StandardFont::classify("CourierNew,Bold"), Some(StandardFont::Courier));
        assert_eq!(StandardFont::classify("Calibri"), None);
    }

    #[test]
    fn widths() {
        assert_eq!(StandardFont::Helvetica.width(Some(' ')), 278.0);
        assert_eq!(StandardFont::Helvetica.width(Some('W')), 944.0);
        assert_eq!(StandardFont::Helvetica.width(Some('~')), 584.0);
        assert_eq!(StandardFont::Times.width(Some('a')), 444.0);
        assert_eq!(StandardFont::Courier.width(Some('i')), 600.0);
        assert_eq!(strip_subset_prefix("ABCDEF+Foo"), "Foo");
        assert_eq!(strip_subset_prefix("Abc+Foo"), "Abc+Foo");
    }
}
