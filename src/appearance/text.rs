//! Text layout for appearance streams: glyphs with their widths, word
//! wrapping, and the automatic font size.
//!
//! The Helvetica widths in [`HELVETICA_WIN_ANSI`] are derived from Adobe's
//! Core 14 AFM files, Copyright (c) 1985-1997 Adobe Systems Incorporated.
//! See THIRD_PARTY_NOTICES.md.

use crate::error::{Error, Result};

// The signing layout (`fit_text`, `helvetica_glyph`) is not used by form
// filling, which sizes text by the field's rules.

/// Smallest and largest automatic font size, in points.
#[cfg_attr(not(feature = "sign"), allow(dead_code))]
pub(crate) const MIN_AUTO_SIZE: f64 = 4.0;
#[cfg_attr(not(feature = "sign"), allow(dead_code))]
pub(crate) const MAX_AUTO_SIZE: f64 = 72.0;
/// Line spacing, in em.
pub(crate) const LEADING: f64 = 1.2;
/// Helvetica ascender and descender (AFM), in em.
pub(crate) const HELVETICA_METRICS: Metrics = Metrics {
    ascent: 0.718,
    descent: 0.207,
};

/// One character as drawn: its code in the font, its width (1/1000 em),
/// and whether it separates words.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Glyph {
    pub(crate) code: u16,
    pub(crate) width: f64,
    pub(crate) space: bool,
}

/// Vertical metrics of a font, in em (the descent as a positive value).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Metrics {
    pub(crate) ascent: f64,
    pub(crate) descent: f64,
}

/// Height of `lines` lines of text at `size`: the first line's ascent, the
/// last line's descent, and the leading in between.
pub(crate) fn block_height(size: f64, lines: usize, metrics: Metrics) -> f64 {
    size * (metrics.ascent + metrics.descent) + lines.saturating_sub(1) as f64 * size * LEADING
}

/// The font size and wrapped lines for `paragraphs` in a `width` x `height`
/// box: `fixed`, or the largest automatic size that fits. `too_long` is the
/// error when the text does not fit.
///
/// The automatic size never breaks a word between characters to grow the
/// text: only words wider than a line even at the smallest size are broken.
#[cfg_attr(not(feature = "sign"), allow(dead_code))]
pub(crate) fn fit_text(
    paragraphs: &[Vec<Glyph>],
    space: Glyph,
    metrics: Metrics,
    fixed: Option<f64>,
    width: f64,
    height: f64,
    too_long: Error,
) -> Result<(f64, Vec<Vec<Glyph>>)> {
    let fits = |size: f64, breakable: f64| {
        let lines = wrap(paragraphs, space, width * 1000.0 / size, breakable)?;
        (block_height(size, lines.len(), metrics) <= height).then_some(lines)
    };
    if let Some(size) = fixed {
        if !(size > 0.0 && size.is_finite()) {
            return Err(Error::InvalidInput(
                "the appearance font size must be a positive number",
            ));
        }
        return fits(size, 0.0).map(|lines| (size, lines)).ok_or(too_long);
    }
    if !(width > 0.0 && height > 0.0) {
        return Err(too_long);
    }
    let breakable = width * 1000.0 / MIN_AUTO_SIZE;
    let fits = |size: f64| fits(size, breakable);
    if let Some(lines) = fits(MAX_AUTO_SIZE) {
        return Ok((MAX_AUTO_SIZE, lines));
    }
    if fits(MIN_AUTO_SIZE).is_none() {
        return Err(too_long);
    }
    // The line count only grows with the size (greedy wrapping uses the
    // fewest lines for a width), so the sizes that fit form an interval.
    let (mut lo, mut hi) = (MIN_AUTO_SIZE, MAX_AUTO_SIZE);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if fits(mid).is_some() {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    // Rounded down to what the content stream writes (two decimals).
    let size = ((lo * 100.0).floor() / 100.0).max(MIN_AUTO_SIZE);
    let lines = fits(size).ok_or(too_long)?;
    Ok((size, lines))
}

/// Greedy word wrap of `paragraphs` to lines at most `max` wide (in 1/1000
/// em). Words are separated by spaces, joined with `space`. A word wider
/// than a line is broken between characters if it is wider than
/// `breakable`; `None` if it is not, or if a single character is wider than
/// a line.
pub(crate) fn wrap(paragraphs: &[Vec<Glyph>], space: Glyph, max: f64, breakable: f64) -> Option<Vec<Vec<Glyph>>> {
    let mut lines = Vec::new();
    for paragraph in paragraphs {
        let mut line: Vec<Glyph> = Vec::new();
        let mut line_w = 0.0;
        for word in paragraph.split(|g| g.space).filter(|w| !w.is_empty()) {
            let word_w: f64 = word.iter().map(|g| g.width).sum();
            let added = if line.is_empty() { word_w } else { space.width + word_w };
            if line_w + added <= max {
                if !line.is_empty() {
                    line.push(space);
                }
                line.extend_from_slice(word);
                line_w += added;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                line_w = 0.0;
            }
            if word_w <= max {
                line.extend_from_slice(word);
                line_w = word_w;
                continue;
            }
            if word_w <= breakable {
                return None;
            }
            for &glyph in word {
                if glyph.width > max {
                    return None;
                }
                if line_w + glyph.width > max {
                    lines.push(std::mem::take(&mut line));
                    line_w = 0.0;
                }
                line.push(glyph);
                line_w += glyph.width;
            }
        }
        lines.push(line);
    }
    Some(lines)
}

/// The Helvetica glyph for `c` (its WinAnsi code), if WinAnsiEncoding has
/// one: a character it lacks is never replaced.
#[cfg_attr(not(feature = "sign"), allow(dead_code))]
pub(crate) fn helvetica_glyph(c: char) -> Option<Glyph> {
    let code = win_ansi(c)?;
    Some(Glyph {
        code: u16::from(code),
        width: width(code),
        space: code == b' ',
    })
}

/// Helvetica width of a WinAnsi code, in 1/1000 em.
pub(crate) fn width(code: u8) -> f64 {
    let w = code
        .checked_sub(0x20)
        .and_then(|i| HELVETICA_WIN_ANSI.get(usize::from(i)));
    f64::from(w.copied().unwrap_or(0))
}

/// The WinAnsiEncoding code of `c` (tabs read as spaces), if it has one.
pub(crate) fn win_ansi(c: char) -> Option<u8> {
    Some(match c {
        '\t' => b' ',
        ' '..='~' | '\u{A0}'..='\u{FF}' => c as u8,
        '\u{20AC}' => 0x80, // €
        '\u{201A}' => 0x82, // ‚
        '\u{0192}' => 0x83, // ƒ
        '\u{201E}' => 0x84, // „
        '\u{2026}' => 0x85, // …
        '\u{2020}' => 0x86, // †
        '\u{2021}' => 0x87, // ‡
        '\u{02C6}' => 0x88, // ˆ
        '\u{2030}' => 0x89, // ‰
        '\u{0160}' => 0x8A, // Š
        '\u{2039}' => 0x8B, // ‹
        '\u{0152}' => 0x8C, // Œ
        '\u{017D}' => 0x8E, // Ž
        '\u{2018}' => 0x91, // ‘
        '\u{2019}' => 0x92, // ’
        '\u{201C}' => 0x93, // “
        '\u{201D}' => 0x94, // ”
        '\u{2022}' => 0x95, // •
        '\u{2013}' => 0x96, // –
        '\u{2014}' => 0x97, // —
        '\u{02DC}' => 0x98, // ˜
        '\u{2122}' => 0x99, // ™
        '\u{0161}' => 0x9A, // š
        '\u{203A}' => 0x9B, // ›
        '\u{0153}' => 0x9C, // œ
        '\u{017E}' => 0x9E, // ž
        '\u{0178}' => 0x9F, // Ÿ
        _ => return None,
    })
}

/// Helvetica widths for the WinAnsiEncoding codes 0x20..=0xFF (0 for
/// unused codes, which are never written). The Euro, missing from the 1997
/// AFM, takes the width of the digits, as in later Helvetica metrics.
#[rustfmt::skip]
const HELVETICA_WIN_ANSI: [u16; 224] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, // 0x20
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, // 0x30
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, // 0x40
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, // 0x50
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, // 0x60
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, 0,   // 0x70
    556, 0, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0,    // 0x80
    0, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 0, 500, 667,   // 0x90
    278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333, // 0xA0
    400, 584, 333, 333, 333, 556, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611, // 0xB0
    667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278, // 0xC0
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611, // 0xD0
    556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278, // 0xE0
    556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500, 556, 500, // 0xF0
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_ansi_mapping() {
        // ISO 32000-1 Annex D; tabs read as spaces; Ω has no code.
        let codes: Vec<Option<u8>> = "Città € – “x”\tΩ".chars().map(win_ansi).collect();
        let expected = b"Citt\xe0 \x80 \x96 \x93x\x94 ".map(Some);
        assert_eq!(codes[..expected.len()], expected);
        assert_eq!(codes.last(), Some(&None));
        assert!(helvetica_glyph('Ω').is_none());
    }

    #[test]
    fn helvetica_widths() {
        assert_eq!(width(b' '), 278.0);
        assert_eq!(width(b'W'), 944.0);
        assert_eq!(width(b'i'), 222.0);
        assert_eq!(width(b'~'), 584.0);
        assert_eq!(width(0x80), 556.0); // €
        assert_eq!(width(0xE0), 556.0); // à
        assert_eq!(width(0xC6), 1000.0); // Æ
        assert_eq!(width(0xFF), 500.0); // ÿ
        assert_eq!(width(0x10), 0.0);
    }

    fn helvetica(text: &str) -> Vec<Glyph> {
        text.chars().map(|c| helvetica_glyph(c).unwrap()).collect()
    }

    fn space() -> Glyph {
        helvetica_glyph(' ').unwrap()
    }

    fn text_of(lines: &[Vec<Glyph>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|g| char::from(g.code as u8)).collect())
            .collect()
    }

    fn lines(text: &str, max: f64) -> Vec<String> {
        let paragraphs: Vec<Vec<Glyph>> = text.split('\n').map(helvetica).collect();
        text_of(&wrap(&paragraphs, space(), max, 0.0).unwrap())
    }

    /// `fit_text` with Helvetica: the size and the lines as text.
    fn fit(paragraphs: &[&str], fixed: Option<f64>, width: f64, height: f64) -> Result<(f64, Vec<String>)> {
        let paragraphs: Vec<Vec<Glyph>> = paragraphs.iter().map(|p| helvetica(p)).collect();
        let (size, lines) = fit_text(
            &paragraphs,
            space(),
            HELVETICA_METRICS,
            fixed,
            width,
            height,
            Error::InvalidInput("does not fit"),
        )?;
        Ok((size, text_of(&lines)))
    }

    #[test]
    fn wrapping() {
        // "aaa" = 1668, space = 278.
        assert_eq!(lines("aaa aaa", 3614.0), ["aaa aaa"]);
        assert_eq!(lines("aaa aaa", 3613.0), ["aaa", "aaa"]);
        assert_eq!(lines("aaa  aaa   aaa", 3614.0), ["aaa aaa", "aaa"]);
        // Explicit lines, blank lines kept.
        assert_eq!(lines("a\n\nb", 10000.0), ["a", "", "b"]);
        // A word wider than a line is broken between characters.
        assert_eq!(lines("x aaaaaaa", 1668.0), ["x", "aaa", "aaa", "a"]);
        // ... only if it is wider than `breakable`.
        let space = space();
        assert!(wrap(&[helvetica("aaaaaaa")], space, 1668.0, 3892.0).is_none());
        assert!(wrap(&[helvetica("aaaaaaa")], space, 1668.0, 3891.0).is_some());
        // A character wider than a line cannot be placed.
        assert!(wrap(&[helvetica("W")], space, 900.0, 0.0).is_none());
    }

    #[test]
    fn fitting() {
        let text = ["Signed by Alice", "2026-12-02"];
        // Automatic: the largest size that fits, never above 72 points.
        let (size, wrapped) = fit(&text, None, 1000.0, 1000.0).unwrap();
        assert_eq!((size, wrapped.len()), (72.0, 2));
        let (size, wrapped) = fit(&text, None, 200.0, 30.0).unwrap();
        assert!((MIN_AUTO_SIZE..MAX_AUTO_SIZE).contains(&size), "{size}");
        assert!(block_height(size, wrapped.len(), HELVETICA_METRICS) <= 30.0);
        assert!(fit(&text, None, 200.0, 30.0 + 1.0).unwrap().0 >= size);
        // Wider than tall: the text wraps instead of shrinking to nothing.
        let long = "word ".repeat(40);
        let (size, wrapped) = fit(&[&long], None, 150.0, 60.0).unwrap();
        assert!(wrapped.len() > 1 && size >= MIN_AUTO_SIZE, "{size} {wrapped:?}");
        for line in &wrapped {
            assert!(helvetica(line).iter().map(|g| g.width).sum::<f64>() * size / 1000.0 <= 150.0);
        }
        // A narrow box: a smaller size rather than a word broken in pieces
        // ("Signed" = 3113, so 45 points hold it whole up to 14.45 points).
        assert_eq!(
            fit(&["Signed"], None, 45.0, 195.0).unwrap(),
            (14.45, vec!["Signed".to_owned()])
        );
        // A word too wide even at the smallest size is broken, at the size
        // where the other words stay whole.
        let (size, wrapped) = fit(
            &["Signed by averyveryveryverylongaddress@example.com"],
            None,
            45.0,
            195.0,
        )
        .unwrap();
        assert_eq!(wrapped[0], "Signed");
        assert!(size > 10.0 && wrapped.len() > 3, "{size} {wrapped:?}");
        // Too much text: an error, not unreadable or cut text.
        let huge = "word ".repeat(2000);
        assert!(matches!(fit(&[&huge], None, 150.0, 60.0), Err(Error::InvalidInput(_))));
        // A fixed size is used as is, or refused if the text does not fit.
        assert_eq!(fit(&text, Some(10.0), 200.0, 30.0).unwrap().0, 10.0);
        assert!(fit(&text, Some(40.0), 200.0, 30.0).is_err());
        assert!(fit(&text, Some(0.0), 200.0, 30.0).is_err());
        assert!(fit(&text, Some(f64::NAN), 200.0, 30.0).is_err());
    }
}
