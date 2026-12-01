//! Content streams: operator parsing and a generic interpreter.
//!
//! The interpreter tracks the graphics and text state and reports events to
//! a [`ContentSink`]. Each operation (text extraction now, rendering or
//! text search later) is just a different sink: the parsing and state
//! machinery is shared, and monomorphization keeps it zero-cost.

#[cfg(feature = "text")]
mod interpreter;

#[cfg(feature = "text")]
pub(crate) use interpreter::{FontCache, Interpreter};

use crate::geom::Point;
use crate::lexer::{Token, find, is_whitespace};
use crate::object::{Dict, Name, Object, PdfString};
use crate::parser::Parser;

/// A glyph shown by a text-showing operator.
///
/// Coordinates are in default user space (the page coordinate system,
/// before the page's `/Rotate` is applied), with the y axis pointing up.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GlyphInfo<'s> {
    /// Unicode text of the glyph; empty if the font gives no mapping.
    /// Ligatures can map to several characters.
    pub text: &'s str,
    /// The character code in the font's encoding.
    pub code: u32,
    /// Glyph origin (on the baseline).
    pub origin: Point,
    /// The point reached by advancing the glyph's width along the baseline
    /// (excluding character and word spacing).
    pub end: Point,
    /// Effective font size in user space units.
    pub font_size: f64,
    /// `true` for a word separator (single-byte code 32 or Unicode space).
    pub is_space: bool,
    /// Text rendering mode (`Tr`); 3 means invisible (e.g. OCR layers).
    pub render_mode: u8,
    /// Font name, without subset prefix.
    pub font_name: &'s str,
}

/// Receives events from the content interpreter. All methods have empty
/// default implementations, so a sink only implements what it needs.
pub trait ContentSink {
    /// A text object starts (`BT`).
    fn begin_text(&mut self) {}
    /// A text object ends (`ET`).
    fn end_text(&mut self) {}
    /// A glyph was shown.
    fn glyph(&mut self, glyph: &GlyphInfo<'_>) {
        let _ = glyph;
    }
}

/// One content stream operation: an operator and its operands.
#[derive(Debug, Clone, PartialEq)]
pub struct Operation<'a> {
    /// The operator, e.g. `b"Tj"`.
    pub operator: &'a [u8],
    /// The operands, in order.
    ///
    /// For inline images (operator `BI`), the operands are the image
    /// dictionary followed by the raw image data as a string.
    pub operands: Vec<Object<'a>>,
}

/// Parses content stream bytes into operations. Malformed operands are
/// skipped; parsing never fails.
pub fn operations(data: &[u8]) -> impl Iterator<Item = Operation<'_>> {
    let mut parser = ContentParser::new(data);
    std::iter::from_fn(move || {
        let mut operands = Vec::new();
        let operator = parser.next_operation(&mut operands)?;
        Some(Operation { operator, operands })
    })
}

/// Protects against content streams that push operands forever.
const MAX_OPERANDS: usize = 1 << 16;

/// Streaming content parser that reuses the operand buffer.
pub(crate) struct ContentParser<'a> {
    parser: Parser<'a>,
}

impl<'a> ContentParser<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        ContentParser {
            parser: Parser::without_references(data),
        }
    }

    /// Reads the next operation into `operands` (cleared first) and returns
    /// its operator, or `None` at the end of the stream.
    pub(crate) fn next_operation(&mut self, operands: &mut Vec<Object<'a>>) -> Option<&'a [u8]> {
        operands.clear();
        loop {
            let tok = self.parser.lexer().next_token()?;
            match tok {
                Token::Keyword(b"true") => operands.push(Object::Boolean(true)),
                Token::Keyword(b"false") => operands.push(Object::Boolean(false)),
                Token::Keyword(b"null") => operands.push(Object::Null),
                Token::Keyword(b"BI") => {
                    self.inline_image(operands);
                    return Some(b"BI");
                }
                // Stray delimiters: ignore.
                Token::Keyword(b")" | b">" | b"{" | b"}") | Token::ArrayEnd | Token::DictEnd => {}
                Token::Keyword(op) => return Some(op),
                tok => match self.parser.object_from_token(tok, 0) {
                    Ok(obj) => {
                        if operands.len() >= MAX_OPERANDS {
                            operands.clear();
                        }
                        operands.push(obj);
                    }
                    Err(_) => operands.clear(),
                },
            }
        }
    }

    /// Parses `BI <dict entries> ID <data> EI`; the lexer is after `BI`.
    fn inline_image(&mut self, operands: &mut Vec<Object<'a>>) {
        let mut dict = Dict::new();
        loop {
            match self.parser.lexer().next_token() {
                Some(Token::Keyword(b"ID")) => break,
                Some(Token::Name(key)) => {
                    let key = Name::new(crate::lexer::decode_name(key));
                    match self.parser.parse_object() {
                        Ok(value) => dict.push(key, value),
                        Err(_) => return,
                    }
                }
                Some(_) => {}
                None => return,
            }
        }
        let data = self.parser.data();
        let mut start = self.parser.pos();
        // A single whitespace character separates `ID` from the data.
        if data.get(start).is_some_and(|&b| is_whitespace(b)) {
            start += 1;
        }
        let (end, resume) = inline_image_end(data, start, &dict);
        operands.push(Object::Dictionary(dict));
        operands.push(Object::String(PdfString::new(&data[start..end])));
        self.parser.lexer().set_pos(resume);
    }
}

/// Finds the end of inline image data starting at `start`. Returns the end
/// of the data and the position after `EI`.
fn inline_image_end(data: &[u8], start: usize, dict: &Dict<'_>) -> (usize, usize) {
    // Exact length for unfiltered images.
    if let Some(len) = unfiltered_image_len(dict) {
        if let Some(end) = start.checked_add(len).filter(|&e| e <= data.len()) {
            let mut p = end;
            while p < data.len() && is_whitespace(data[p]) {
                p += 1;
            }
            if data[p..].starts_with(b"EI") && data.get(p + 2).is_none_or(|&b| is_whitespace(b)) {
                return (end, p + 2);
            }
        }
    }
    // Heuristic: `EI` surrounded by whitespace and followed by plausible
    // content-stream text rather than binary data.
    let mut from = start;
    while let Some(i) = find(&data[from..], b"EI") {
        let at = from + i;
        let before_ok = at > start && is_whitespace(data[at - 1]);
        let after_ok = data.get(at + 2).is_none_or(|&b| is_whitespace(b));
        let tail = &data[(at + 2).min(data.len())..(at + 2 + 32).min(data.len())];
        let tail_ok = tail.iter().all(|&b| b.is_ascii_graphic() || is_whitespace(b));
        if before_ok && after_ok && tail_ok {
            return (at - 1, at + 2);
        }
        from = at + 2;
    }
    (data.len(), data.len())
}

/// Byte length of an unfiltered inline image, if it can be computed.
fn unfiltered_image_len(dict: &Dict<'_>) -> Option<usize> {
    let get = |short: &str, long: &str| dict.get(short).or_else(|| dict.get(long));
    if get("F", "Filter").is_some_and(|f| !f.is_null() && f.as_array().is_none_or(|a| !a.is_empty())) {
        return None;
    }
    let width = usize::try_from(get("W", "Width")?.as_i64()?).ok()?;
    let height = usize::try_from(get("H", "Height")?.as_i64()?).ok()?;
    let is_mask = get("IM", "ImageMask").and_then(Object::as_bool).unwrap_or(false);
    let (components, bpc) = if is_mask {
        (1, 1)
    } else {
        let bpc = usize::try_from(get("BPC", "BitsPerComponent")?.as_i64()?).ok()?;
        let components = match get("CS", "ColorSpace")? {
            Object::Name(n) => match n.as_bytes() {
                b"G" | b"DeviceGray" | b"CalGray" | b"I" | b"Indexed" => 1,
                b"RGB" | b"DeviceRGB" | b"CalRGB" => 3,
                b"CMYK" | b"DeviceCMYK" => 4,
                _ => return None,
            },
            Object::Array(a) if matches!(a.first().and_then(Object::as_name), Some(b"I" | b"Indexed")) => 1,
            _ => return None,
        };
        (components, bpc)
    };
    let row = (width.checked_mul(components)?.checked_mul(bpc)?).div_ceil(8);
    row.checked_mul(height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_operators_and_operands() {
        let ops: Vec<_> = operations(b"BT /F1 12 Tf 72 712 Td [(A) -120 (B)] TJ ET").collect();
        let names: Vec<&[u8]> = ops.iter().map(|o| o.operator).collect();
        assert_eq!(names, vec![&b"BT"[..], b"Tf", b"Td", b"TJ", b"ET"]);
        assert_eq!(ops[1].operands.len(), 2);
        assert_eq!(ops[3].operands[0].as_array().unwrap().len(), 3);
    }

    #[test]
    fn integers_followed_by_r_like_operators_are_not_references() {
        // `re` is an operator; make sure `0 0 R`-like lookahead never applies.
        let ops: Vec<_> = operations(b"0 0 100 100 re f").collect();
        assert_eq!(ops[0].operands.len(), 4);
    }

    #[test]
    fn inline_image_with_known_length_containing_ei_bytes() {
        let content = b"BI /W 4 /H 1 /BPC 8 /CS /G ID \x00EI\xff EI (after) Tj";
        let ops: Vec<_> = operations(content).collect();
        assert_eq!(ops[0].operator, b"BI");
        assert_eq!(ops[0].operands[1].as_string(), Some(&b"\x00EI\xff"[..]));
        assert_eq!(ops[1].operator, b"Tj");
        assert_eq!(ops[1].operands[0].as_string(), Some(&b"after"[..]));
    }

    #[test]
    fn inline_image_with_filter_uses_heuristic() {
        let content = b"BI /W 2 /H 2 /BPC 8 /CS /G /F /AHx ID 00ff00ff> EI\nBT ET";
        let ops: Vec<_> = operations(content).collect();
        assert_eq!(ops[0].operands[1].as_string(), Some(&b"00ff00ff>"[..]));
        assert_eq!(ops[1].operator, b"BT");
    }

    #[test]
    fn garbage_is_skipped() {
        let ops: Vec<_> = operations(b") ] >> 1 2 m ( unterminated").collect();
        assert_eq!(ops[0].operator, b"m");
        assert_eq!(ops[0].operands, vec![Object::Integer(1), Object::Integer(2)]);
    }
}
