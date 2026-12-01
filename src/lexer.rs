//! Zero-copy tokenizer for PDF syntax (also used for content streams and
//! CMaps, which share the same lexical conventions).
//!
//! The lexer never fails: malformed input produces best-effort tokens, and
//! higher layers decide how strict to be.

use std::borrow::Cow;

/// PDF whitespace characters (ISO 32000-1, table 1).
#[inline]
pub(crate) fn is_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'\0')
}

/// PDF delimiter characters (ISO 32000-1, table 2).
#[inline]
pub(crate) fn is_delimiter(b: u8) -> bool {
    matches!(b, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

/// Characters that are neither whitespace nor delimiters.
#[inline]
pub(crate) fn is_regular(b: u8) -> bool {
    !is_whitespace(b) && !is_delimiter(b)
}

/// A lexical token. Slices borrow from the input and are *raw*: escape
/// sequences in strings and names are decoded by the `decode_*` helpers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Token<'a> {
    Integer(i64),
    Real(f64),
    /// Contents between the outer parentheses, escapes not processed.
    LiteralString(&'a [u8]),
    /// Contents between `<` and `>`, not decoded.
    HexString(&'a [u8]),
    /// Name without the leading `/`, `#xx` escapes not processed.
    Name(&'a [u8]),
    ArrayStart,
    ArrayEnd,
    DictStart,
    DictEnd,
    /// Any other run of regular characters (`obj`, `R`, `true`, operators...),
    /// or a stray delimiter.
    Keyword(&'a [u8]),
}

#[derive(Debug, Clone)]
pub(crate) struct Lexer<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Lexer { data, pos: 0 }
    }

    pub(crate) fn at(data: &'a [u8], pos: usize) -> Self {
        Lexer {
            data,
            pos: pos.min(data.len()),
        }
    }

    pub(crate) fn data(&self) -> &'a [u8] {
        self.data
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn set_pos(&mut self, pos: usize) {
        self.pos = pos.min(self.data.len());
    }

    /// Skips whitespace and comments.
    pub(crate) fn skip_whitespace(&mut self) {
        while let Some(&b) = self.data.get(self.pos) {
            if is_whitespace(b) {
                self.pos += 1;
            } else if b == b'%' {
                while let Some(&c) = self.data.get(self.pos) {
                    if c == b'\n' || c == b'\r' {
                        break;
                    }
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    /// Returns the next token, or `None` at end of input.
    pub(crate) fn next_token(&mut self) -> Option<Token<'a>> {
        self.skip_whitespace();
        let data = self.data;
        let b = *data.get(self.pos)?;
        let start = self.pos;
        self.pos += 1;
        let tok = match b {
            b'(' => Token::LiteralString(self.scan_literal_string()),
            b'<' => {
                if data.get(self.pos) == Some(&b'<') {
                    self.pos += 1;
                    Token::DictStart
                } else {
                    let s = self.pos;
                    match memchr(b'>', &data[s..]) {
                        Some(i) => {
                            self.pos = s + i + 1;
                            Token::HexString(&data[s..s + i])
                        }
                        None => {
                            self.pos = data.len();
                            Token::HexString(&data[s..])
                        }
                    }
                }
            }
            b'>' => {
                if data.get(self.pos) == Some(&b'>') {
                    self.pos += 1;
                    Token::DictEnd
                } else {
                    Token::Keyword(&data[start..self.pos])
                }
            }
            b'[' => Token::ArrayStart,
            b']' => Token::ArrayEnd,
            b'/' => {
                let s = self.pos;
                self.skip_regular();
                Token::Name(&data[s..self.pos])
            }
            b')' | b'{' | b'}' => Token::Keyword(&data[start..self.pos]),
            _ => {
                self.skip_regular();
                let run = &data[start..self.pos];
                if matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.') {
                    parse_number(run).unwrap_or(Token::Keyword(run))
                } else {
                    Token::Keyword(run)
                }
            }
        };
        Some(tok)
    }

    fn skip_regular(&mut self) {
        while let Some(&c) = self.data.get(self.pos) {
            if !is_regular(c) {
                break;
            }
            self.pos += 1;
        }
    }

    /// Scans a literal string body; `pos` is just after the opening `(`.
    fn scan_literal_string(&mut self) -> &'a [u8] {
        let data = self.data;
        let start = self.pos;
        let mut depth = 1usize;
        let mut i = start;
        while i < data.len() {
            match data[i] {
                b'\\' => {
                    i += 2;
                    continue;
                }
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.pos = i + 1;
                        return &data[start..i];
                    }
                }
                _ => {}
            }
            i += 1;
        }
        // Unterminated string: take the rest of the input.
        self.pos = data.len();
        &data[start..]
    }
}

/// Parses a PDF number. Accepts the slightly malformed forms seen in the
/// wild (`--5`, `5.`, `.5`, a lone `-`).
fn parse_number(s: &[u8]) -> Option<Token<'static>> {
    let mut i = 0;
    let mut negative = false;
    while i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        if i == 0 {
            negative = s[i] == b'-';
        }
        i += 1;
    }
    let int_start = i;
    while i < s.len() && s[i].is_ascii_digit() {
        i += 1;
    }
    let int_end = i;
    let mut has_frac_digits = false;
    let mut is_real = false;
    if i < s.len() && s[i] == b'.' {
        is_real = true;
        i += 1;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
            has_frac_digits = true;
        }
    }
    if i != s.len() {
        return None;
    }
    if int_start == int_end && !has_frac_digits {
        // Only signs and/or a dot: treat as zero, like other readers do.
        return Some(Token::Integer(0));
    }
    if !is_real {
        let mut value: i64 = 0;
        for &d in &s[int_start..int_end] {
            match value.checked_mul(10).and_then(|v| v.checked_add(i64::from(d - b'0'))) {
                Some(v) => value = v,
                None => {
                    // Too large for an integer: fall back to a real.
                    let text = std::str::from_utf8(&s[int_start..int_end]).ok()?;
                    let r: f64 = text.parse().ok()?;
                    return Some(Token::Real(if negative { -r } else { r }));
                }
            }
        }
        return Some(Token::Integer(if negative { -value } else { value }));
    }
    let text = std::str::from_utf8(&s[int_start..]).ok()?;
    let r: f64 = text.parse().ok()?;
    Some(Token::Real(if negative { -r } else { r }))
}

/// Decodes the escape sequences of a literal string body.
pub(crate) fn decode_literal_string(raw: &[u8]) -> Cow<'_, [u8]> {
    if !raw.iter().any(|&b| b == b'\\' || b == b'\r') {
        return Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let b = raw[i];
        i += 1;
        match b {
            b'\\' => {
                let Some(&e) = raw.get(i) else { break };
                i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'0'..=b'7' => {
                        let mut v = u32::from(e - b'0');
                        for _ in 0..2 {
                            match raw.get(i) {
                                Some(&d @ b'0'..=b'7') => {
                                    v = v * 8 + u32::from(d - b'0');
                                    i += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push((v & 0xFF) as u8);
                    }
                    // Line continuation: backslash followed by an end-of-line.
                    b'\r' => {
                        if raw.get(i) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    b'\n' => {}
                    // `\(`, `\)`, `\\` and unknown escapes: the backslash is ignored.
                    other => out.push(other),
                }
            }
            // An unescaped end-of-line is always read as a single `\n`.
            b'\r' => {
                if raw.get(i) == Some(&b'\n') {
                    i += 1;
                }
                out.push(b'\n');
            }
            other => out.push(other),
        }
    }
    Cow::Owned(out)
}

/// Decodes a hexadecimal string body. Whitespace and invalid characters are
/// ignored; an odd number of digits is padded with `0`.
pub(crate) fn decode_hex_string(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() / 2);
    let mut high: Option<u8> = None;
    for &b in raw {
        let Some(v) = hex_value(b) else { continue };
        match high.take() {
            Some(h) => out.push(h << 4 | v),
            None => high = Some(v),
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    out
}

/// Decodes `#xx` escapes in a name.
pub(crate) fn decode_name(raw: &[u8]) -> Cow<'_, [u8]> {
    if !raw.contains(&b'#') {
        return Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'#' {
            if let (Some(h), Some(l)) = (
                raw.get(i + 1).copied().and_then(hex_value),
                raw.get(i + 2).copied().and_then(hex_value),
            ) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    Cow::Owned(out)
}

#[inline]
pub(crate) fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Position of the first occurrence of `needle` in `haystack`.
#[inline]
pub(crate) fn memchr(needle: u8, haystack: &[u8]) -> Option<usize> {
    haystack.iter().position(|&b| b == needle)
}

/// Position of the first occurrence of `needle` in `haystack`.
pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        let i = memchr(first, &haystack[offset..=haystack.len() - needle.len()])?;
        let at = offset + i;
        if haystack[at + 1..at + needle.len()] == *rest {
            return Some(at);
        }
        offset = at + 1;
    }
    None
}

/// Position of the last occurrence of `needle` in `haystack`.
pub(crate) fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .rev()
        .find(|&i| haystack[i..i + needle.len()] == *needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(input: &[u8]) -> Vec<Token<'_>> {
        let mut lx = Lexer::new(input);
        std::iter::from_fn(|| lx.next_token()).collect()
    }

    #[test]
    fn basic_tokens() {
        let t = tokens(b"<< /Type /Page /Count 3 /Scale -1.5 >> [1 2 R] (hi) <414243> true");
        assert_eq!(
            t,
            vec![
                Token::DictStart,
                Token::Name(b"Type"),
                Token::Name(b"Page"),
                Token::Name(b"Count"),
                Token::Integer(3),
                Token::Name(b"Scale"),
                Token::Real(-1.5),
                Token::DictEnd,
                Token::ArrayStart,
                Token::Integer(1),
                Token::Integer(2),
                Token::Keyword(b"R"),
                Token::ArrayEnd,
                Token::LiteralString(b"hi"),
                Token::HexString(b"414243"),
                Token::Keyword(b"true"),
            ]
        );
    }

    #[test]
    fn comments_are_skipped() {
        assert_eq!(
            tokens(b"%PDF-1.7\n1 % comment\n2"),
            vec![Token::Integer(1), Token::Integer(2)]
        );
    }

    #[test]
    fn malformed_numbers() {
        assert_eq!(tokens(b"--5"), vec![Token::Integer(-5)]);
        assert_eq!(tokens(b"5."), vec![Token::Real(5.0)]);
        assert_eq!(tokens(b".5"), vec![Token::Real(0.5)]);
        assert_eq!(tokens(b"-"), vec![Token::Integer(0)]);
        assert_eq!(tokens(b"+7"), vec![Token::Integer(7)]);
        assert_eq!(
            tokens(b"99999999999999999999"),
            vec![Token::Real(99999999999999999999.0)]
        );
        // Not a number: stays a keyword.
        assert_eq!(tokens(b"1e5"), vec![Token::Keyword(b"1e5")]);
    }

    #[test]
    fn nested_parentheses_and_escapes_in_strings() {
        assert_eq!(
            tokens(br"(a (nested) \) string)"),
            vec![Token::LiteralString(br"a (nested) \) string")]
        );
        assert_eq!(tokens(b"(unterminated"), vec![Token::LiteralString(b"unterminated")]);
    }

    #[test]
    fn literal_string_escapes() {
        let decoded = decode_literal_string(b"a\\(b\\)c\\\\d\\101\\\ne\\nf\\7g\r\nh");
        assert_eq!(&*decoded, b"a(b)c\\dAe\nf\x07g\nh");
        assert!(matches!(decode_literal_string(b"plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn hex_strings() {
        assert_eq!(decode_hex_string(b"48 65 6c6C6f"), b"Hello");
        assert_eq!(decode_hex_string(b"414"), b"A@");
    }

    #[test]
    fn name_escapes() {
        assert_eq!(&*decode_name(b"A#20B"), b"A B");
        assert_eq!(&*decode_name(b"Bad#zz"), b"Bad#zz");
        assert_eq!(&*decode_name(b"End#4"), b"End#4");
    }

    #[test]
    fn stray_delimiters_become_keywords() {
        assert_eq!(
            tokens(b") > {"),
            vec![Token::Keyword(b")"), Token::Keyword(b">"), Token::Keyword(b"{")]
        );
    }

    #[test]
    fn search_helpers() {
        assert_eq!(find(b"hello world", b"world"), Some(6));
        assert_eq!(find(b"aaab", b"ab"), Some(2));
        assert_eq!(find(b"abc", b"abcd"), None);
        assert_eq!(rfind(b"xref startxref", b"xref"), Some(10));
    }
}
