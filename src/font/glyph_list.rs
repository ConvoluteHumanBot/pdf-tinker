//! Glyph name to Unicode mapping (subset of the Adobe Glyph List covering
//! Latin, Greek and common symbols), plus the algorithmic `uniXXXX` /
//! `uXXXX` forms and ligature/suffix conventions.
//!
//! The name tables are derived from the Adobe Glyph List,
//! Copyright 2002-2019 Adobe, BSD-3-Clause. See THIRD_PARTY_NOTICES.md.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Names for U+0020..=U+007E, in order.
pub(crate) const ASCII_NAMES: [&str; 95] = [
    "space",
    "exclam",
    "quotedbl",
    "numbersign",
    "dollar",
    "percent",
    "ampersand",
    "quotesingle",
    "parenleft",
    "parenright",
    "asterisk",
    "plus",
    "comma",
    "hyphen",
    "period",
    "slash",
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "colon",
    "semicolon",
    "less",
    "equal",
    "greater",
    "question",
    "at",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "bracketleft",
    "backslash",
    "bracketright",
    "asciicircum",
    "underscore",
    "grave",
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "braceleft",
    "bar",
    "braceright",
    "asciitilde",
];

/// Names for U+00A0..=U+00FF, in order.
const LATIN1_NAMES: [&str; 96] = [
    "nbspace",
    "exclamdown",
    "cent",
    "sterling",
    "currency",
    "yen",
    "brokenbar",
    "section",
    "dieresis",
    "copyright",
    "ordfeminine",
    "guillemotleft",
    "logicalnot",
    "sfthyphen",
    "registered",
    "macron",
    "degree",
    "plusminus",
    "twosuperior",
    "threesuperior",
    "acute",
    "mu",
    "paragraph",
    "periodcentered",
    "cedilla",
    "onesuperior",
    "ordmasculine",
    "guillemotright",
    "onequarter",
    "onehalf",
    "threequarters",
    "questiondown",
    "Agrave",
    "Aacute",
    "Acircumflex",
    "Atilde",
    "Adieresis",
    "Aring",
    "AE",
    "Ccedilla",
    "Egrave",
    "Eacute",
    "Ecircumflex",
    "Edieresis",
    "Igrave",
    "Iacute",
    "Icircumflex",
    "Idieresis",
    "Eth",
    "Ntilde",
    "Ograve",
    "Oacute",
    "Ocircumflex",
    "Otilde",
    "Odieresis",
    "multiply",
    "Oslash",
    "Ugrave",
    "Uacute",
    "Ucircumflex",
    "Udieresis",
    "Yacute",
    "Thorn",
    "germandbls",
    "agrave",
    "aacute",
    "acircumflex",
    "atilde",
    "adieresis",
    "aring",
    "ae",
    "ccedilla",
    "egrave",
    "eacute",
    "ecircumflex",
    "edieresis",
    "igrave",
    "iacute",
    "icircumflex",
    "idieresis",
    "eth",
    "ntilde",
    "ograve",
    "oacute",
    "ocircumflex",
    "otilde",
    "odieresis",
    "divide",
    "oslash",
    "ugrave",
    "uacute",
    "ucircumflex",
    "udieresis",
    "yacute",
    "thorn",
    "ydieresis",
];

/// Names for U+0100..=U+017F (Latin Extended-A), in order.
const LATIN_EXT_A_NAMES: [&str; 128] = [
    "Amacron",
    "amacron",
    "Abreve",
    "abreve",
    "Aogonek",
    "aogonek",
    "Cacute",
    "cacute",
    "Ccircumflex",
    "ccircumflex",
    "Cdotaccent",
    "cdotaccent",
    "Ccaron",
    "ccaron",
    "Dcaron",
    "dcaron",
    "Dcroat",
    "dcroat",
    "Emacron",
    "emacron",
    "Ebreve",
    "ebreve",
    "Edotaccent",
    "edotaccent",
    "Eogonek",
    "eogonek",
    "Ecaron",
    "ecaron",
    "Gcircumflex",
    "gcircumflex",
    "Gbreve",
    "gbreve",
    "Gdotaccent",
    "gdotaccent",
    "Gcommaaccent",
    "gcommaaccent",
    "Hcircumflex",
    "hcircumflex",
    "Hbar",
    "hbar",
    "Itilde",
    "itilde",
    "Imacron",
    "imacron",
    "Ibreve",
    "ibreve",
    "Iogonek",
    "iogonek",
    "Idotaccent",
    "dotlessi",
    "IJ",
    "ij",
    "Jcircumflex",
    "jcircumflex",
    "Kcommaaccent",
    "kcommaaccent",
    "kgreenlandic",
    "Lacute",
    "lacute",
    "Lcommaaccent",
    "lcommaaccent",
    "Lcaron",
    "lcaron",
    "Ldot",
    "ldot",
    "Lslash",
    "lslash",
    "Nacute",
    "nacute",
    "Ncommaaccent",
    "ncommaaccent",
    "Ncaron",
    "ncaron",
    "napostrophe",
    "Eng",
    "eng",
    "Omacron",
    "omacron",
    "Obreve",
    "obreve",
    "Ohungarumlaut",
    "ohungarumlaut",
    "OE",
    "oe",
    "Racute",
    "racute",
    "Rcommaaccent",
    "rcommaaccent",
    "Rcaron",
    "rcaron",
    "Sacute",
    "sacute",
    "Scircumflex",
    "scircumflex",
    "Scedilla",
    "scedilla",
    "Scaron",
    "scaron",
    "Tcommaaccent",
    "tcommaaccent",
    "Tcaron",
    "tcaron",
    "Tbar",
    "tbar",
    "Utilde",
    "utilde",
    "Umacron",
    "umacron",
    "Ubreve",
    "ubreve",
    "Uring",
    "uring",
    "Uhungarumlaut",
    "uhungarumlaut",
    "Uogonek",
    "uogonek",
    "Wcircumflex",
    "wcircumflex",
    "Ycircumflex",
    "ycircumflex",
    "Ydieresis",
    "Zacute",
    "zacute",
    "Zdotaccent",
    "zdotaccent",
    "Zcaron",
    "zcaron",
    "longs",
];

/// Other names, with explicit code points.
const OTHER_NAMES: &[(&str, u32)] = &[
    // Punctuation and typography.
    ("quoteleft", 0x2018),
    ("quoteright", 0x2019),
    ("quotesinglbase", 0x201A),
    ("quotereversed", 0x201B),
    ("quotedblleft", 0x201C),
    ("quotedblright", 0x201D),
    ("quotedblbase", 0x201E),
    ("guilsinglleft", 0x2039),
    ("guilsinglright", 0x203A),
    ("figuredash", 0x2012),
    ("endash", 0x2013),
    ("emdash", 0x2014),
    ("horizontalbar", 0x2015),
    ("bullet", 0x2022),
    ("onedotenleader", 0x2024),
    ("twodotenleader", 0x2025),
    ("ellipsis", 0x2026),
    ("dagger", 0x2020),
    ("daggerdbl", 0x2021),
    ("perthousand", 0x2030),
    ("minute", 0x2032),
    ("second", 0x2033),
    ("trademark", 0x2122),
    ("Euro", 0x20AC),
    ("florin", 0x0192),
    ("fraction", 0x2044),
    ("nonbreakingspace", 0x00A0),
    ("softhyphen", 0x00AD),
    ("middot", 0x00B7),
    ("dotlessj", 0x0237),
    ("apple", 0xF8FF),
    // Spacing modifiers.
    ("circumflex", 0x02C6),
    ("caron", 0x02C7),
    ("breve", 0x02D8),
    ("dotaccent", 0x02D9),
    ("ring", 0x02DA),
    ("ogonek", 0x02DB),
    ("tilde", 0x02DC),
    ("hungarumlaut", 0x02DD),
    // Ligatures.
    ("ff", 0xFB00),
    ("fi", 0xFB01),
    ("fl", 0xFB02),
    ("ffi", 0xFB03),
    ("ffl", 0xFB04),
    // Math.
    ("minus", 0x2212),
    ("notequal", 0x2260),
    ("infinity", 0x221E),
    ("lessequal", 0x2264),
    ("greaterequal", 0x2265),
    ("partialdiff", 0x2202),
    ("summation", 0x2211),
    ("product", 0x220F),
    ("integral", 0x222B),
    ("radical", 0x221A),
    ("approxequal", 0x2248),
    ("Delta", 0x2206),
    ("lozenge", 0x25CA),
    ("dotmath", 0x22C5),
    ("existential", 0x2203),
    ("universal", 0x2200),
    ("element", 0x2208),
    ("emptyset", 0x2205),
    ("nabla", 0x2207),
    ("therefore", 0x2234),
    ("similar", 0x223C),
    ("congruent", 0x2245),
    ("equivalence", 0x2261),
    ("proportional", 0x221D),
    ("intersection", 0x2229),
    ("union", 0x222A),
    ("logicaland", 0x2227),
    ("logicalor", 0x2228),
    ("propersubset", 0x2282),
    ("propersuperset", 0x2283),
    ("reflexsubset", 0x2286),
    ("reflexsuperset", 0x2287),
    ("notsubset", 0x2284),
    ("aleph", 0x2135),
    ("weierstrass", 0x2118),
    ("Ifraktur", 0x2111),
    ("Rfraktur", 0x211C),
    ("circlemultiply", 0x2297),
    ("circleplus", 0x2295),
    ("angleleft", 0x2329),
    ("angleright", 0x232A),
    ("degree", 0x00B0),
    // Arrows and dingbats.
    ("arrowleft", 0x2190),
    ("arrowup", 0x2191),
    ("arrowright", 0x2192),
    ("arrowdown", 0x2193),
    ("arrowboth", 0x2194),
    ("arrowdblleft", 0x21D0),
    ("arrowdblright", 0x21D2),
    ("arrowdblboth", 0x21D4),
    ("checkmark", 0x2713),
    ("spade", 0x2660),
    ("club", 0x2663),
    ("heart", 0x2665),
    ("diamond", 0x2666),
    // Greek.
    ("Alpha", 0x0391),
    ("Beta", 0x0392),
    ("Gamma", 0x0393),
    ("Epsilon", 0x0395),
    ("Zeta", 0x0396),
    ("Eta", 0x0397),
    ("Theta", 0x0398),
    ("Iota", 0x0399),
    ("Kappa", 0x039A),
    ("Lambda", 0x039B),
    ("Mu", 0x039C),
    ("Nu", 0x039D),
    ("Xi", 0x039E),
    ("Omicron", 0x039F),
    ("Pi", 0x03A0),
    ("Rho", 0x03A1),
    ("Sigma", 0x03A3),
    ("Tau", 0x03A4),
    ("Upsilon", 0x03A5),
    ("Phi", 0x03A6),
    ("Chi", 0x03A7),
    ("Psi", 0x03A8),
    ("Omega", 0x03A9),
    ("alpha", 0x03B1),
    ("beta", 0x03B2),
    ("gamma", 0x03B3),
    ("delta", 0x03B4),
    ("epsilon", 0x03B5),
    ("zeta", 0x03B6),
    ("eta", 0x03B7),
    ("theta", 0x03B8),
    ("iota", 0x03B9),
    ("kappa", 0x03BA),
    ("lambda", 0x03BB),
    ("nu", 0x03BD),
    ("xi", 0x03BE),
    ("omicron", 0x03BF),
    ("pi", 0x03C0),
    ("rho", 0x03C1),
    ("sigma1", 0x03C2),
    ("sigma", 0x03C3),
    ("tau", 0x03C4),
    ("upsilon", 0x03C5),
    ("phi", 0x03C6),
    ("chi", 0x03C7),
    ("psi", 0x03C8),
    ("omega", 0x03C9),
];

fn table() -> &'static HashMap<&'static str, u32> {
    static TABLE: OnceLock<HashMap<&'static str, u32>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut m = HashMap::with_capacity(512);
        for (i, n) in ASCII_NAMES.iter().enumerate() {
            m.insert(*n, 0x20 + i as u32);
        }
        for (i, n) in LATIN1_NAMES.iter().enumerate() {
            m.insert(*n, 0xA0 + i as u32);
        }
        for (i, n) in LATIN_EXT_A_NAMES.iter().enumerate() {
            m.insert(*n, 0x100 + i as u32);
        }
        for &(n, cp) in OTHER_NAMES {
            m.entry(n).or_insert(cp);
        }
        m
    })
}

/// Appends the Unicode text of glyph `name` to `out`. Returns `false` if
/// the name is unknown.
pub(crate) fn glyph_to_unicode(name: &[u8], out: &mut String) -> bool {
    let Ok(name) = std::str::from_utf8(name) else {
        return false;
    };
    // Drop variant suffixes: "a.sc", "one.oldstyle".
    let base = name.split('.').next().unwrap_or(name);
    if base.is_empty() {
        return false;
    }
    // Ligature components: "f_f_i".
    if base.contains('_') {
        let start = out.len();
        for part in base.split('_') {
            if !single(part, out) {
                out.truncate(start);
                return false;
            }
        }
        return true;
    }
    single(base, out)
}

fn single(name: &str, out: &mut String) -> bool {
    if let Some(&cp) = table().get(name) {
        if let Some(c) = char::from_u32(cp) {
            out.push(c);
            return true;
        }
    }
    // "uni" followed by one or more groups of 4 uppercase hex digits.
    if let Some(hex) = name.strip_prefix("uni") {
        if !hex.is_empty() && hex.len() % 4 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let units: Vec<u16> = hex
                .as_bytes()
                .chunks(4)
                .filter_map(|c| u16::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
                .collect();
            let start = out.len();
            for c in char::decode_utf16(units) {
                match c {
                    Ok(c) => out.push(c),
                    Err(_) => {
                        out.truncate(start);
                        return false;
                    }
                }
            }
            return true;
        }
    }
    // "u" followed by 4 to 6 hex digits.
    if let Some(hex) = name.strip_prefix('u') {
        if (4..=6).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let Some(c) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
                out.push(c);
                return true;
            }
        }
    }
    false
}

/// Unicode text of `name` as a new string.
pub(crate) fn lookup(name: &[u8]) -> Option<String> {
    let mut s = String::new();
    glyph_to_unicode(name, &mut s).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_ranges_are_aligned() {
        assert_eq!(lookup(b"asciitilde").as_deref(), Some("~"));
        assert_eq!(lookup(b"ydieresis").as_deref(), Some("ÿ"));
        assert_eq!(lookup(b"longs").as_deref(), Some("\u{17F}"));
        assert_eq!(lookup(b"Zcaron").as_deref(), Some("Ž"));
        assert_eq!(lookup(b"eacute").as_deref(), Some("é"));
    }

    #[test]
    fn algorithmic_names() {
        assert_eq!(lookup(b"uni20AC").as_deref(), Some("€"));
        assert_eq!(lookup(b"uni00660069").as_deref(), Some("fi"));
        assert_eq!(lookup(b"u1F600").as_deref(), Some("😀"));
        assert_eq!(lookup(b"uniD800"), None); // Lone surrogate.
    }

    #[test]
    fn suffixes_and_ligatures() {
        assert_eq!(lookup(b"a.sc").as_deref(), Some("a"));
        assert_eq!(lookup(b"f_f_i").as_deref(), Some("ffi"));
        assert_eq!(lookup(b"fi").as_deref(), Some("\u{FB01}"));
        assert_eq!(lookup(b"g123"), None);
        assert_eq!(lookup(b".notdef"), None);
    }
}
