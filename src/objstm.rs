//! Object streams (ISO 32000-1, 7.5.7): compressed containers of objects.

use crate::error::{Error, Result};
use crate::lexer::{Lexer, Token};
use crate::object::{Dict, Object};
use crate::parser::Parser;

/// A decoded object stream.
pub(crate) struct ObjectStream {
    data: Vec<u8>,
    /// `(object number, absolute offset into data)` in stream order.
    entries: Vec<(u32, usize)>,
}

impl ObjectStream {
    pub(crate) fn parse(data: Vec<u8>, dict: &Dict<'_>) -> Result<Self> {
        let n = dict
            .get_i64("N")
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::MissingKey("N"))?;
        let first = dict
            .get_i64("First")
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::MissingKey("First"))?;
        // Each header entry needs at least 4 bytes ("1 0 "): bound allocations.
        let n = n.min(data.len() / 2 + 1);
        let mut entries = Vec::with_capacity(n);
        let mut lx = Lexer::new(&data[..first.min(data.len())]);
        for _ in 0..n {
            match (lx.next_token(), lx.next_token()) {
                (Some(Token::Integer(num)), Some(Token::Integer(off))) => {
                    if let (Ok(num), Ok(off)) = (u32::try_from(num), usize::try_from(off)) {
                        entries.push((num, first.saturating_add(off)));
                    }
                }
                _ => break,
            }
        }
        Ok(ObjectStream { data, entries })
    }

    pub(crate) fn entries(&self) -> &[(u32, usize)] {
        &self.entries
    }

    /// Parses the object at `index`, falling back to a lookup by object
    /// number if the index does not match (broken xref data).
    pub(crate) fn object(&self, index: usize, number: u32) -> Result<Object<'static>> {
        let offset = match self.entries.get(index) {
            Some(&(num, off)) if num == number => off,
            _ => self
                .entries
                .iter()
                .find(|(num, _)| *num == number)
                .map(|&(_, off)| off)
                .ok_or(Error::Syntax {
                    offset: 0,
                    message: "object not found in object stream",
                })?,
        };
        if offset >= self.data.len() {
            return Err(Error::UnexpectedEof);
        }
        let mut parser = Parser::at(&self.data, offset);
        Ok(parser.parse_object()?.into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::Name;

    #[test]
    fn parses_header_and_objects() {
        let body = b"10 0 11 11 << /A 1 >> [1 2 R]";
        let header_len = 11;
        let mut dict = Dict::new();
        dict.insert(Name::new(&b"N"[..]), Object::Integer(2));
        dict.insert(Name::new(&b"First"[..]), Object::Integer(header_len));
        let os = ObjectStream::parse(body.to_vec(), &dict).unwrap();
        assert_eq!(os.entries(), &[(10, 11), (11, 22)]);
        assert_eq!(os.object(0, 10).unwrap().as_dict().unwrap().get_i64("A"), Some(1));
        // Wrong index: found by number.
        assert!(os.object(0, 11).unwrap().as_array().is_some());
        assert!(os.object(5, 99).is_err());
    }
}
