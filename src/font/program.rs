//! Embedded font programs (`FontFile`, `FontFile2`, `FontFile3`), used as a
//! last resort to recover Unicode text when a font has no `ToUnicode` map.

use std::collections::HashMap;

use super::{cff, sfnt, type1};

/// Glyph id → Unicode text.
pub(crate) type GlyphUnicode = HashMap<u16, Box<str>>;

/// Unicode text per single-byte code (256 entries) for simple fonts.
pub(crate) type CodeUnicode = Vec<Option<Box<str>>>;

/// Which font descriptor entry holds the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FontFile {
    /// `/FontFile`: a Type 1 program; `length1` is its cleartext size.
    Type1 { length1: Option<usize> },
    /// `/FontFile2` (TrueType) or `/FontFile3` (CFF or OpenType): the
    /// format is detected from the data.
    Binary,
}

/// Extracts glyph-to-Unicode information from an embedded font program,
/// whatever its format: TrueType, OpenType (TrueType or CFF outlines) or
/// bare CFF. The format is detected from the data itself.
pub(crate) fn glyph_unicode(data: &[u8]) -> Option<GlyphUnicode> {
    if let Some(font) = sfnt::Sfnt::parse(data) {
        // cmap / post first; an OpenType font with CFF outlines may only
        // have names in its CFF table.
        return sfnt::glyph_unicode(data).or_else(|| font.table(b"CFF ").and_then(cff::glyph_unicode));
    }
    cff::glyph_unicode(data)
}

/// Unicode per code for a simple font, from its embedded program.
/// `names` are the `/Differences` glyph names (256 entries, `None` = not
/// renamed), used to locate glyphs by name where the format allows it.
pub(crate) fn simple_unicode(data: &[u8], file: FontFile, names: &[Option<Vec<u8>>]) -> Option<CodeUnicode> {
    match file {
        FontFile::Type1 { length1 } => type1::simple_unicode(data, length1),
        FontFile::Binary => match sfnt::Sfnt::parse(data) {
            Some(font) => sfnt::simple_unicode(data, names)
                .or_else(|| font.table(b"CFF ").and_then(|c| cff::simple_unicode(c, names))),
            None => cff::simple_unicode(data, names),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_formats() {
        let ttf = sfnt::build::sfnt(&[(b"cmap", sfnt::build::cmap_format4(3, 1, &[(0x41, 1)]))]);
        assert_eq!(glyph_unicode(&ttf).unwrap().get(&1).map(|s| &**s), Some("A"));

        let bare_cff = cff::build::cff(&["B"], false);
        assert_eq!(glyph_unicode(&bare_cff).unwrap().get(&1).map(|s| &**s), Some("B"));

        // OpenType wrapper whose only names are in the CFF table.
        let otf = sfnt::build::sfnt(&[(b"CFF ", bare_cff)]);
        assert_eq!(glyph_unicode(&otf).unwrap().get(&1).map(|s| &**s), Some("B"));

        assert!(glyph_unicode(b"garbage").is_none());
    }

    #[test]
    fn simple_font_dispatch() {
        let none = vec![None; 256];
        let type1 = b"/Encoding 256 array dup 65 /eacute put readonly def eexec";
        let out = simple_unicode(type1, FontFile::Type1 { length1: None }, &none).unwrap();
        assert_eq!(out[65].as_deref(), Some("é"));

        let cff = cff::build::cff_with_encoding(&["alpha"], &[0x61]);
        let out = simple_unicode(&cff, FontFile::Binary, &none).unwrap();
        assert_eq!(out[0x61].as_deref(), Some("α"));

        let otf = sfnt::build::sfnt(&[(b"CFF ", cff)]);
        let out = simple_unicode(&otf, FontFile::Binary, &none).unwrap();
        assert_eq!(out[0x61].as_deref(), Some("α"));
    }
}
