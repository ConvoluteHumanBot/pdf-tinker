//! Object parser built on top of the lexer.

use std::borrow::Cow;

use crate::error::{Error, Result};
use crate::lexer::{Lexer, Token, decode_hex_string, decode_literal_string, decode_name, find, is_whitespace};
use crate::object::{Dict, Name, ObjId, Object, PdfString, Stream};

/// Maximum nesting depth of arrays/dictionaries (protects the stack).
pub(crate) const MAX_DEPTH: usize = 256;

/// Resolves the value of an indirect `/Length` entry.
pub(crate) type LengthResolver<'r> = &'r dyn Fn(ObjId) -> Option<i64>;

#[derive(Clone)]
pub(crate) struct Parser<'a> {
    lexer: Lexer<'a>,
    /// Whether `n g R` sequences are parsed as references (not in content streams).
    allow_references: bool,
}

impl<'a> Parser<'a> {
    #[cfg(test)]
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Parser {
            lexer: Lexer::new(data),
            allow_references: true,
        }
    }

    pub(crate) fn at(data: &'a [u8], pos: usize) -> Self {
        Parser {
            lexer: Lexer::at(data, pos),
            allow_references: true,
        }
    }

    /// Parser for content streams and CMaps, where `R` is not an operator.
    pub(crate) fn without_references(data: &'a [u8]) -> Self {
        Parser {
            lexer: Lexer::new(data),
            allow_references: false,
        }
    }

    pub(crate) fn lexer(&mut self) -> &mut Lexer<'a> {
        &mut self.lexer
    }

    pub(crate) fn pos(&self) -> usize {
        self.lexer.pos()
    }

    pub(crate) fn data(&self) -> &'a [u8] {
        self.lexer.data()
    }

    /// Parses the next object.
    pub(crate) fn parse_object(&mut self) -> Result<Object<'a>> {
        let tok = self.lexer.next_token().ok_or(Error::UnexpectedEof)?;
        self.object_from_token(tok, 0)
    }

    /// Builds an object starting with an already-read token.
    pub(crate) fn object_from_token(&mut self, tok: Token<'a>, depth: usize) -> Result<Object<'a>> {
        Ok(match tok {
            Token::Integer(n) => {
                if self.allow_references {
                    if let Some(id) = self.try_reference(n) {
                        return Ok(Object::Reference(id));
                    }
                }
                Object::Integer(n)
            }
            Token::Real(r) => Object::Real(r),
            Token::LiteralString(raw) => Object::String(PdfString::new(decode_literal_string(raw))),
            Token::HexString(raw) => Object::String(PdfString::new(decode_hex_string(raw))),
            Token::Name(raw) => Object::Name(Name::new(decode_name(raw))),
            Token::ArrayStart => self.parse_array(depth + 1)?,
            Token::DictStart => Object::Dictionary(self.parse_dict(depth + 1)?),
            Token::Keyword(b"true") => Object::Boolean(true),
            Token::Keyword(b"false") => Object::Boolean(false),
            Token::Keyword(b"null") => Object::Null,
            Token::Keyword(_) => {
                return Err(Error::Syntax {
                    offset: self.lexer.pos(),
                    message: "unexpected keyword",
                });
            }
            Token::ArrayEnd | Token::DictEnd => {
                return Err(Error::Syntax {
                    offset: self.lexer.pos(),
                    message: "unexpected closing delimiter",
                });
            }
        })
    }

    /// After an integer `n`, checks for `g R`.
    fn try_reference(&mut self, n: i64) -> Option<ObjId> {
        let number = u32::try_from(n).ok()?;
        let save = self.lexer.pos();
        if let Some(Token::Integer(g)) = self.lexer.next_token() {
            if let Ok(generation) = u16::try_from(g) {
                if let Some(Token::Keyword(b"R")) = self.lexer.next_token() {
                    return Some(ObjId::new(number, generation));
                }
            }
        }
        self.lexer.set_pos(save);
        None
    }

    fn parse_array(&mut self, depth: usize) -> Result<Object<'a>> {
        if depth > MAX_DEPTH {
            return Err(Error::LimitExceeded("object nesting depth"));
        }
        let mut items = Vec::new();
        loop {
            let save = self.lexer.pos();
            let Some(tok) = self.lexer.next_token() else {
                break; // Unterminated array: keep what we have.
            };
            match tok {
                Token::ArrayEnd => break,
                Token::Keyword(k) if !matches!(k, b"true" | b"false" | b"null") => {
                    // Missing `]` (e.g. `endobj` reached): stop before the keyword.
                    self.lexer.set_pos(save);
                    break;
                }
                Token::DictEnd => {
                    self.lexer.set_pos(save);
                    break;
                }
                tok => items.push(self.object_from_token(tok, depth)?),
            }
        }
        Ok(Object::Array(items))
    }

    pub(crate) fn parse_dict(&mut self, depth: usize) -> Result<Dict<'a>> {
        if depth > MAX_DEPTH {
            return Err(Error::LimitExceeded("object nesting depth"));
        }
        let mut dict = Dict::new();
        loop {
            let save = self.lexer.pos();
            let Some(tok) = self.lexer.next_token() else {
                break;
            };
            match tok {
                Token::DictEnd => break,
                Token::Name(raw) => {
                    let key = Name::new(decode_name(raw));
                    let value_pos = self.lexer.pos();
                    let Some(vtok) = self.lexer.next_token() else {
                        break;
                    };
                    match vtok {
                        Token::DictEnd => {
                            dict.push(key, Object::Null);
                            break;
                        }
                        Token::Keyword(k) if !matches!(k, b"true" | b"false" | b"null") => {
                            // Missing value and missing `>>`.
                            self.lexer.set_pos(value_pos);
                            break;
                        }
                        vtok => {
                            let value = self.object_from_token(vtok, depth)?;
                            dict.push(key, value);
                        }
                    }
                }
                Token::Keyword(k) if !matches!(k, b"true" | b"false" | b"null") => {
                    // Missing `>>` before e.g. `stream`/`endobj`.
                    self.lexer.set_pos(save);
                    break;
                }
                // Garbage where a key was expected: skip it.
                other => {
                    let _ = self.object_from_token(other, depth)?;
                }
            }
        }
        Ok(dict)
    }

    /// Parses `n g obj <object> [stream ... endstream] endobj` at the
    /// current position.
    pub(crate) fn parse_indirect_object(&mut self, resolve_length: LengthResolver<'_>) -> Result<(ObjId, Object<'a>)> {
        let offset = self.lexer.pos();
        let syntax = |message| Error::Syntax { offset, message };
        let number = match self.lexer.next_token() {
            Some(Token::Integer(n)) => u32::try_from(n).map_err(|_| syntax("bad object number"))?,
            _ => return Err(syntax("expected object number")),
        };
        let generation = match self.lexer.next_token() {
            Some(Token::Integer(g)) => u16::try_from(g).map_err(|_| syntax("bad generation"))?,
            _ => return Err(syntax("expected generation number")),
        };
        match self.lexer.next_token() {
            Some(Token::Keyword(b"obj")) => {}
            _ => return Err(syntax("expected 'obj'")),
        }
        let id = ObjId::new(number, generation);

        let save = self.lexer.pos();
        let object = match self.lexer.next_token() {
            Some(Token::Keyword(b"endobj")) | None => {
                self.lexer.set_pos(save);
                Object::Null
            }
            Some(tok) => self.object_from_token(tok, 0)?,
        };

        let object = match object {
            Object::Dictionary(dict) => {
                let save = self.lexer.pos();
                if let Some(Token::Keyword(b"stream")) = self.lexer.next_token() {
                    let data = self.read_stream_data(&dict, resolve_length);
                    Object::Stream(Stream::new(dict, data))
                } else {
                    self.lexer.set_pos(save);
                    Object::Dictionary(dict)
                }
            }
            other => other,
        };

        // `endobj` is optional in practice.
        let save = self.lexer.pos();
        if !matches!(self.lexer.next_token(), Some(Token::Keyword(b"endobj"))) {
            self.lexer.set_pos(save);
        }
        Ok((id, object))
    }

    /// Reads stream data; the lexer is positioned right after `stream`.
    fn read_stream_data(&mut self, dict: &Dict<'a>, resolve_length: LengthResolver<'_>) -> Cow<'a, [u8]> {
        let data = self.lexer.data();
        let mut start = self.lexer.pos();
        // Some writers put spaces before the EOL.
        while data.get(start) == Some(&b' ') {
            start += 1;
        }
        match data.get(start) {
            Some(b'\r') => {
                start += 1;
                if data.get(start) == Some(&b'\n') {
                    start += 1;
                }
            }
            Some(b'\n') => start += 1,
            _ => {}
        }

        let declared = match dict.get("Length") {
            Some(Object::Reference(id)) => resolve_length(*id),
            Some(obj) => obj.as_i64(),
            None => None,
        };
        if let Some(len) = declared.and_then(|l| usize::try_from(l).ok()) {
            if let Some(end) = start.checked_add(len).filter(|&e| e <= data.len()) {
                let mut p = end;
                while p < data.len() && is_whitespace(data[p]) {
                    p += 1;
                }
                if data[p..].starts_with(b"endstream") {
                    self.lexer.set_pos(p + b"endstream".len());
                    return Cow::Borrowed(&data[start..end]);
                }
            }
        }

        // Missing or wrong /Length: search for the `endstream` keyword.
        match find(&data[start..], b"endstream") {
            Some(i) => {
                let mut end = start + i;
                if end > start && data[end - 1] == b'\n' {
                    end -= 1;
                }
                if end > start && data[end - 1] == b'\r' {
                    end -= 1;
                }
                self.lexer.set_pos(start + i + b"endstream".len());
                Cow::Borrowed(&data[start..end])
            }
            None => {
                self.lexer.set_pos(data.len());
                Cow::Borrowed(&data[start..])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &[u8]) -> Result<Object<'_>> {
        Parser::new(input).parse_object()
    }

    fn no_length(_: ObjId) -> Option<i64> {
        None
    }

    #[test]
    fn parses_nested_structures() {
        let obj = parse(b"<< /Kids [1 0 R 2 0 R] /Count 2 /Nested << /A [1 2.5 (x) /N null true] >> >>").unwrap();
        let dict = obj.as_dict().unwrap();
        assert_eq!(
            dict.get("Kids").unwrap().as_array().unwrap(),
            &[Object::Reference(ObjId::new(1, 0)), Object::Reference(ObjId::new(2, 0))]
        );
        assert_eq!(dict.get_i64("Count"), Some(2));
        let inner = dict.get("Nested").unwrap().as_dict().unwrap();
        let a = inner.get("A").unwrap().as_array().unwrap();
        assert_eq!(a.len(), 6);
        assert_eq!(a[1], Object::Real(2.5));
        assert_eq!(a[2].as_string(), Some(&b"x"[..]));
        assert!(a[4].is_null());
        assert_eq!(a[5], Object::Boolean(true));
    }

    #[test]
    fn integers_are_not_references_without_r() {
        let obj = parse(b"[1 2 3]").unwrap();
        assert_eq!(
            obj,
            Object::Array(vec![Object::Integer(1), Object::Integer(2), Object::Integer(3)])
        );
    }

    #[test]
    fn references_disabled_in_content_mode() {
        let mut p = Parser::without_references(b"1 0 R");
        assert_eq!(p.parse_object().unwrap(), Object::Integer(1));
    }

    #[test]
    fn deep_nesting_is_rejected_without_stack_overflow() {
        let input = vec![b'['; 100_000];
        assert_eq!(parse(&input), Err(Error::LimitExceeded("object nesting depth")));
    }

    #[test]
    fn indirect_object_with_stream_and_exact_length() {
        let input = b"7 0 obj\n<< /Length 5 >>\nstream\r\nhello\nendstream\nendobj";
        let (id, obj) = Parser::new(input).parse_indirect_object(&no_length).unwrap();
        assert_eq!(id, ObjId::new(7, 0));
        assert_eq!(obj.as_stream().unwrap().raw_data(), b"hello");
    }

    #[test]
    fn stream_with_wrong_length_falls_back_to_endstream_search() {
        let input = b"1 0 obj << /Length 2 >> stream\nhello world\nendstream endobj";
        let (_, obj) = Parser::new(input).parse_indirect_object(&no_length).unwrap();
        assert_eq!(obj.as_stream().unwrap().raw_data(), b"hello world");
    }

    #[test]
    fn stream_with_indirect_length() {
        let input = b"1 0 obj << /Length 9 0 R >> stream\nabc\nendstream endobj";
        let resolver = |id: ObjId| (id.number == 9).then_some(3);
        let (_, obj) = Parser::new(input).parse_indirect_object(&resolver).unwrap();
        assert_eq!(obj.as_stream().unwrap().raw_data(), b"abc");
    }

    #[test]
    fn missing_endobj_and_dict_terminator_are_tolerated() {
        let (_, obj) = Parser::new(b"3 0 obj << /A 1 endobj")
            .parse_indirect_object(&no_length)
            .unwrap();
        assert_eq!(obj.as_dict().unwrap().get_i64("A"), Some(1));
        let (_, obj) = Parser::new(b"4 0 obj 42").parse_indirect_object(&no_length).unwrap();
        assert_eq!(obj, Object::Integer(42));
        let (_, obj) = Parser::new(b"5 0 obj endobj")
            .parse_indirect_object(&no_length)
            .unwrap();
        assert!(obj.is_null());
    }

    #[test]
    fn bad_header_is_an_error() {
        assert!(Parser::new(b"x 0 obj").parse_indirect_object(&no_length).is_err());
        assert!(Parser::new(b"1 0 foo").parse_indirect_object(&no_length).is_err());
    }
}
