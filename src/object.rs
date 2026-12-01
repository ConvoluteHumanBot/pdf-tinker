//! The PDF object model.
//!
//! Objects borrow from the input buffer wherever possible (`'a` is the
//! lifetime of the PDF bytes), so parsing an object does not copy names,
//! strings or stream data. Values that had to be decoded (escaped strings,
//! objects that live inside compressed object streams) are stored owned.
//! [`Object::into_owned`] detaches an object from the input buffer.

use std::borrow::Cow;
use std::fmt;

/// Identifier of an indirect object: object number plus generation number.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjId {
    /// Object number.
    pub number: u32,
    /// Generation number.
    pub generation: u16,
}

impl ObjId {
    /// Creates an object identifier.
    pub const fn new(number: u32, generation: u16) -> Self {
        ObjId { number, generation }
    }
}

impl fmt::Debug for ObjId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} R", self.number, self.generation)
    }
}

impl fmt::Display for ObjId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// A PDF name (`/Name`), stored without the leading slash and with `#xx`
/// escapes already decoded.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name<'a>(Cow<'a, [u8]>);

impl<'a> Name<'a> {
    /// Creates a name from raw (already unescaped) bytes.
    pub fn new(bytes: impl Into<Cow<'a, [u8]>>) -> Self {
        Name(bytes.into())
    }

    /// The name's bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The name as UTF-8 text, if valid.
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    /// Detaches the name from the input buffer.
    pub fn into_owned(self) -> Name<'static> {
        Name(Cow::Owned(self.0.into_owned()))
    }
}

impl PartialEq<str> for Name<'_> {
    fn eq(&self, other: &str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for Name<'_> {
    fn eq(&self, other: &&str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl fmt::Debug for Name<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/{}", String::from_utf8_lossy(&self.0))
    }
}

/// A PDF string, holding raw bytes with escape sequences already decoded.
///
/// PDF strings are byte strings: their interpretation depends on context
/// (text strings, font-encoded strings in content streams, binary data).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PdfString<'a>(Cow<'a, [u8]>);

impl<'a> PdfString<'a> {
    /// Creates a string from raw (already unescaped) bytes.
    pub fn new(bytes: impl Into<Cow<'a, [u8]>>) -> Self {
        PdfString(bytes.into())
    }

    /// The raw bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Decodes the string as a PDF *text string* (used for metadata,
    /// outlines, annotations...): UTF-16BE or UTF-8 with a byte order mark,
    /// otherwise PDFDocEncoding (approximated by Latin-1).
    pub fn to_text_lossy(&self) -> String {
        let b = self.as_bytes();
        if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
            let units = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
            char::decode_utf16(units)
                .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        } else if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            String::from_utf8_lossy(rest).into_owned()
        } else {
            b.iter().map(|&c| c as char).collect()
        }
    }

    /// Detaches the string from the input buffer.
    pub fn into_owned(self) -> PdfString<'static> {
        PdfString(Cow::Owned(self.0.into_owned()))
    }
}

impl fmt::Debug for PdfString<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({})", String::from_utf8_lossy(&self.0).escape_debug())
    }
}

/// A PDF dictionary.
///
/// Stored as a vector of key/value pairs: real-world dictionaries are small,
/// so a linear scan beats hashing and keeps the original key order.
#[derive(Clone, PartialEq, Default)]
pub struct Dict<'a> {
    entries: Vec<(Name<'a>, Object<'a>)>,
}

impl<'a> Dict<'a> {
    /// Creates an empty dictionary.
    pub fn new() -> Self {
        Dict { entries: Vec::new() }
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` if the dictionary has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up a key (without the leading slash).
    pub fn get(&self, key: &str) -> Option<&Object<'a>> {
        self.get_bytes(key.as_bytes())
    }

    /// Looks up a key given as raw bytes.
    pub fn get_bytes(&self, key: &[u8]) -> Option<&Object<'a>> {
        self.entries.iter().find(|(k, _)| k.as_bytes() == key).map(|(_, v)| v)
    }

    /// `true` if the key is present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Inserts or replaces an entry.
    pub fn insert(&mut self, key: Name<'a>, value: Object<'a>) {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
        } else {
            self.entries.push((key, value));
        }
    }

    /// Appends an entry without checking for duplicates (parser fast path).
    pub(crate) fn push(&mut self, key: Name<'a>, value: Object<'a>) {
        self.entries.push((key, value));
    }

    /// Removes an entry, returning its value.
    pub fn remove(&mut self, key: &str) -> Option<Object<'a>> {
        let idx = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(idx).1)
    }

    /// Iterates over the entries in their original order.
    pub fn iter(&self) -> impl Iterator<Item = (&Name<'a>, &Object<'a>)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    /// The value of `key` if it is a name.
    pub fn get_name(&self, key: &str) -> Option<&[u8]> {
        self.get(key).and_then(Object::as_name)
    }

    /// The value of `key` if it is an integer.
    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Object::as_i64)
    }

    /// The value of `key` if it is a number.
    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Object::as_f64)
    }

    /// The value of the `/Type` entry.
    pub fn type_name(&self) -> Option<&[u8]> {
        self.get_name("Type")
    }

    /// Detaches the dictionary from the input buffer.
    pub fn into_owned(self) -> Dict<'static> {
        Dict {
            entries: self
                .entries
                .into_iter()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect(),
        }
    }
}

impl fmt::Debug for Dict<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// A PDF stream: a dictionary plus raw (still encoded) data.
#[derive(Clone, PartialEq)]
pub struct Stream<'a> {
    /// The stream dictionary.
    pub dict: Dict<'a>,
    pub(crate) data: Cow<'a, [u8]>,
}

impl<'a> Stream<'a> {
    /// Creates a stream from a dictionary and raw data.
    pub fn new(dict: Dict<'a>, data: impl Into<Cow<'a, [u8]>>) -> Self {
        Stream {
            dict,
            data: data.into(),
        }
    }

    /// The raw, still encoded, stream bytes. Use
    /// [`Document::decode_stream`](crate::Document::decode_stream) to apply
    /// the stream's filters.
    pub fn raw_data(&self) -> &[u8] {
        &self.data
    }

    /// Detaches the stream from the input buffer.
    pub fn into_owned(self) -> Stream<'static> {
        Stream {
            dict: self.dict.into_owned(),
            data: Cow::Owned(self.data.into_owned()),
        }
    }
}

impl fmt::Debug for Stream<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream")
            .field("dict", &self.dict)
            .field("len", &self.data.len())
            .finish()
    }
}

/// A PDF object.
#[derive(Debug, Clone, PartialEq)]
pub enum Object<'a> {
    /// `null`
    Null,
    /// `true` / `false`
    Boolean(bool),
    /// Integer number.
    Integer(i64),
    /// Real number.
    Real(f64),
    /// String (literal or hexadecimal).
    String(PdfString<'a>),
    /// Name.
    Name(Name<'a>),
    /// Array.
    Array(Vec<Object<'a>>),
    /// Dictionary.
    Dictionary(Dict<'a>),
    /// Stream.
    Stream(Stream<'a>),
    /// Indirect reference (`n g R`).
    Reference(ObjId),
}

impl<'a> Object<'a> {
    /// Human readable type name, used in error messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Object::Null => "null",
            Object::Boolean(_) => "boolean",
            Object::Integer(_) => "integer",
            Object::Real(_) => "real",
            Object::String(_) => "string",
            Object::Name(_) => "name",
            Object::Array(_) => "array",
            Object::Dictionary(_) => "dictionary",
            Object::Stream(_) => "stream",
            Object::Reference(_) => "reference",
        }
    }

    /// `true` for `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Object::Null)
    }

    /// The boolean value.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Object::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// The integer value. Reals with an integral value are accepted too,
    /// since some producers write integers as `12.0`.
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Object::Integer(i) => Some(i),
            Object::Real(r) if r.fract() == 0.0 && r.abs() < 9.0e15 => Some(r as i64),
            _ => None,
        }
    }

    /// The numeric value of an integer or real.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Object::Integer(i) => Some(i as f64),
            Object::Real(r) => Some(r),
            _ => None,
        }
    }

    /// The bytes of a name.
    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Object::Name(n) => Some(n.as_bytes()),
            _ => None,
        }
    }

    /// The bytes of a string.
    pub fn as_string(&self) -> Option<&[u8]> {
        match self {
            Object::String(s) => Some(s.as_bytes()),
            _ => None,
        }
    }

    /// The elements of an array.
    pub fn as_array(&self) -> Option<&[Object<'a>]> {
        match self {
            Object::Array(a) => Some(a),
            _ => None,
        }
    }

    /// The dictionary of a dictionary or stream object.
    pub fn as_dict(&self) -> Option<&Dict<'a>> {
        match self {
            Object::Dictionary(d) => Some(d),
            Object::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    /// The stream.
    pub fn as_stream(&self) -> Option<&Stream<'a>> {
        match self {
            Object::Stream(s) => Some(s),
            _ => None,
        }
    }

    /// The referenced object id.
    pub fn as_reference(&self) -> Option<ObjId> {
        match self {
            Object::Reference(id) => Some(*id),
            _ => None,
        }
    }

    /// Detaches the object from the input buffer.
    pub fn into_owned(self) -> Object<'static> {
        match self {
            Object::Null => Object::Null,
            Object::Boolean(b) => Object::Boolean(b),
            Object::Integer(i) => Object::Integer(i),
            Object::Real(r) => Object::Real(r),
            Object::String(s) => Object::String(s.into_owned()),
            Object::Name(n) => Object::Name(n.into_owned()),
            Object::Array(a) => Object::Array(a.into_iter().map(Object::into_owned).collect()),
            Object::Dictionary(d) => Object::Dictionary(d.into_owned()),
            Object::Stream(s) => Object::Stream(s.into_owned()),
            Object::Reference(id) => Object::Reference(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dict_insert_replaces_and_get_finds() {
        let mut d = Dict::new();
        d.insert(Name::new(&b"A"[..]), Object::Integer(1));
        d.insert(Name::new(&b"B"[..]), Object::Integer(2));
        d.insert(Name::new(&b"A"[..]), Object::Integer(3));
        assert_eq!(d.len(), 2);
        assert_eq!(d.get_i64("A"), Some(3));
        assert_eq!(d.remove("B"), Some(Object::Integer(2)));
        assert!(!d.contains_key("B"));
    }

    #[test]
    fn text_string_decoding() {
        let utf16 = PdfString::new(vec![0xFE, 0xFF, 0x00, b'H', 0x00, b'i']);
        assert_eq!(utf16.to_text_lossy(), "Hi");
        let latin = PdfString::new(&b"caf\xe9"[..]);
        assert_eq!(latin.to_text_lossy(), "café");
    }

    #[test]
    fn real_with_integral_value_is_an_integer() {
        assert_eq!(Object::Real(12.0).as_i64(), Some(12));
        assert_eq!(Object::Real(12.5).as_i64(), None);
    }

    #[test]
    fn obj_id_formatting() {
        assert_eq!(ObjId::new(12, 0).to_string(), "12 0 R");
    }
}
