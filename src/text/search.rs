//! Text search with match locations.
//!
//! Search runs on exactly the text that extraction produces (same layout,
//! same reading order). Both the page text and the query are normalised:
//! whitespace runs and line breaks become a single space (so phrases match
//! across line wraps), ligature characters are expanded (`ﬁ` matches `fi`),
//! soft hyphens are dropped, and case is folded unless requested otherwise.

use super::layout::{GlyphGeom, Laid};
use crate::geom::Rect;

/// Options for [`TextExtractor::search`](super::TextExtractor::search).
///
/// `#[non_exhaustive]`: build it with [`SearchOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SearchOptions {
    /// Match case exactly. Default: `false` (case-insensitive).
    pub case_sensitive: bool,
    /// Only match whole words: the characters around a match must not be
    /// letters, digits or `_`. Default: `false`.
    pub whole_word: bool,
}

impl SearchOptions {
    /// Sets [`SearchOptions::case_sensitive`].
    pub fn with_case_sensitive(mut self, yes: bool) -> Self {
        self.case_sensitive = yes;
        self
    }

    /// Sets [`SearchOptions::whole_word`].
    pub fn with_whole_word(mut self, yes: bool) -> Self {
        self.whole_word = yes;
        self
    }
}

/// One occurrence of the searched text.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TextMatch {
    /// Zero-based page index.
    pub page: usize,
    /// The matched text as it appears in the page text (original case,
    /// original whitespace).
    pub text: String,
    /// One rectangle per line the match spans, in default user space.
    pub rects: Vec<Rect>,
    /// Union of [`TextMatch::rects`].
    pub bbox: Rect,
}

/// A glyph with its location.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TextGlyph {
    /// Unicode text of the glyph (several characters for ligatures).
    pub text: String,
    /// Approximate bounding box in default user space (ascent and descent
    /// estimated from the font size).
    pub bbox: Rect,
    /// Effective font size.
    pub font_size: f64,
    /// Baseline direction in degrees, counter-clockwise (0 = left to right).
    pub angle: f64,
}

impl TextGlyph {
    pub(crate) fn new(text: String, geom: &GlyphGeom) -> Self {
        TextGlyph {
            text,
            bbox: geom.bbox(),
            font_size: geom.size,
            angle: f64::from(geom.angle),
        }
    }
}

/// Normalised text: characters plus, for each, the index of the source
/// character it came from.
struct Normalized {
    chars: Vec<char>,
    source: Vec<usize>,
}

fn normalize(text: &str, case_sensitive: bool) -> Normalized {
    let mut out = Normalized {
        chars: Vec::with_capacity(text.len()),
        source: Vec::with_capacity(text.len()),
    };
    let push = |c: char, i: usize, out: &mut Normalized| {
        if case_sensitive {
            out.chars.push(c);
            out.source.push(i);
        } else {
            for l in c.to_lowercase() {
                out.chars.push(l);
                out.source.push(i);
            }
        }
    };
    for (i, c) in text.chars().enumerate() {
        if c.is_whitespace() {
            // Collapse whitespace runs (including line breaks) to one space.
            if out.chars.last() != Some(&' ') {
                out.chars.push(' ');
                out.source.push(i);
            }
            continue;
        }
        match c {
            '\u{AD}' => {} // Soft hyphen: invisible, never searched for.
            '\u{FB00}' => "ff".chars().for_each(|l| push(l, i, &mut out)),
            '\u{FB01}' => "fi".chars().for_each(|l| push(l, i, &mut out)),
            '\u{FB02}' => "fl".chars().for_each(|l| push(l, i, &mut out)),
            '\u{FB03}' => "ffi".chars().for_each(|l| push(l, i, &mut out)),
            '\u{FB04}' => "ffl".chars().for_each(|l| push(l, i, &mut out)),
            '\u{FB05}' | '\u{FB06}' => "st".chars().for_each(|l| push(l, i, &mut out)),
            c => push(c, i, &mut out),
        }
    }
    out
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Finds all non-overlapping occurrences of `query` in a laid-out page.
pub(crate) fn search_laid(
    page: usize,
    laid: &Laid,
    glyphs: &[GlyphGeom],
    query: &str,
    options: &SearchOptions,
) -> Vec<TextMatch> {
    let needle = normalize(query.trim(), options.case_sensitive).chars;
    if needle.is_empty() {
        return Vec::new();
    }
    let hay = normalize(&laid.text, options.case_sensitive);
    let page_chars: Vec<char> = laid.text.chars().collect();
    let mut matches = Vec::new();
    let mut i = 0;
    while i + needle.len() <= hay.chars.len() {
        if hay.chars[i..i + needle.len()] != needle[..] {
            i += 1;
            continue;
        }
        let end = i + needle.len(); // Exclusive, in normalised characters.
        if options.whole_word {
            let before = i.checked_sub(1).map(|b| hay.chars[b]);
            let after = hay.chars.get(end).copied();
            let starts_word = !needle[0].is_alphanumeric() || !before.is_some_and(is_word_char);
            let ends_word = !needle[needle.len() - 1].is_alphanumeric() || !after.is_some_and(is_word_char);
            if !(starts_word && ends_word) {
                i += 1;
                continue;
            }
        }
        let (first, last) = (hay.source[i], hay.source[end - 1]);
        matches.push(locate(page, &page_chars, laid, glyphs, first, last));
        i = end;
    }
    matches
}

/// Builds a match covering page characters `first..=last`.
fn locate(page: usize, chars: &[char], laid: &Laid, glyphs: &[GlyphGeom], first: usize, last: usize) -> TextMatch {
    let mut rects: Vec<Rect> = Vec::new();
    let mut current: Option<Rect> = None;
    let mut last_glyph = None;
    for idx in first..=last {
        if chars.get(idx) == Some(&'\n') {
            rects.extend(current.take()); // A new line starts a new rectangle.
            continue;
        }
        let Some(gid) = laid.glyph_of_char.get(idx).copied().flatten() else {
            continue;
        };
        if last_glyph == Some(gid) {
            continue; // Several characters from one glyph (ligature).
        }
        last_glyph = Some(gid);
        if let Some(geom) = glyphs.get(gid as usize) {
            let b = geom.bbox();
            current = Some(current.map_or(b, |r| union(r, b)));
        }
    }
    rects.extend(current);
    let bbox = rects.iter().copied().reduce(union).unwrap_or_default();
    TextMatch {
        page,
        text: chars[first..=last.min(chars.len().saturating_sub(1))].iter().collect(),
        rects,
        bbox,
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    Rect::new(a.x0.min(b.x0), a.y0.min(b.y0), a.x1.max(b.x1), a.y1.max(b.y1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization() {
        let n = normalize("Ex\u{FB01}t  Line\nTwo\u{AD}x", false);
        assert_eq!(n.chars.iter().collect::<String>(), "exfit line twox");
        // "fi" both point back to the ligature character (index 2).
        assert_eq!(&n.source[2..4], &[2, 2]);
        let n = normalize("ABC", true);
        assert_eq!(n.chars.iter().collect::<String>(), "ABC");
    }

    #[test]
    fn word_boundaries() {
        assert!(is_word_char('a') && is_word_char('9') && is_word_char('_') && is_word_char('é'));
        assert!(!is_word_char(' ') && !is_word_char('-') && !is_word_char('.'));
    }
}
