//! Object serialization (ISO 32000-1, 7.3).

use crate::object::{Dict, Name, Object, PdfString};

/// Appends the serialized form of `obj`.
pub(crate) fn write_object(out: &mut Vec<u8>, obj: &Object<'_>) {
    match obj {
        Object::Null => out.extend_from_slice(b"null"),
        Object::Boolean(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Object::Integer(i) => out.extend_from_slice(i.to_string().as_bytes()),
        Object::Real(r) => write_real(out, *r),
        Object::String(s) => write_string(out, s.as_bytes()),
        Object::Name(n) => write_name(out, n.as_bytes()),
        Object::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_object(out, item);
            }
            out.push(b']');
        }
        Object::Dictionary(d) => write_dict(out, d, None),
        Object::Stream(s) => {
            write_dict(out, &s.dict, Some(s.raw_data().len()));
            out.extend_from_slice(b"\nstream\n");
            out.extend_from_slice(s.raw_data());
            out.extend_from_slice(b"\nendstream");
        }
        Object::Reference(id) => out.extend_from_slice(format!("{} {} R", id.number, id.generation).as_bytes()),
    }
}

/// Writes a dictionary. With `length`, any `/Length` entry is replaced by
/// the given value (stream dictionaries always describe their real data).
pub(crate) fn write_dict(out: &mut Vec<u8>, dict: &Dict<'_>, length: Option<usize>) {
    out.extend_from_slice(b"<<");
    let mut first = true;
    for (key, value) in dict.iter() {
        if length.is_some() && key == "Length" {
            continue;
        }
        if !first {
            out.push(b' ');
        }
        first = false;
        write_name(out, key.as_bytes());
        out.push(b' ');
        write_object(out, value);
    }
    if let Some(len) = length {
        if !first {
            out.push(b' ');
        }
        out.extend_from_slice(format!("/Length {len}").as_bytes());
    }
    out.extend_from_slice(b">>");
}

/// Reals are written in plain decimal notation (PDF has no exponents).
fn write_real(out: &mut Vec<u8>, r: f64) {
    if !r.is_finite() {
        out.push(b'0');
        return;
    }
    if r.fract() == 0.0 && r.abs() < 1e15 {
        out.extend_from_slice((r as i64).to_string().as_bytes());
        return;
    }
    let s = format!("{r:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    out.extend_from_slice(if s == "-0" { b"0" } else { s.as_bytes() });
}

/// Printable ASCII strings are written as literals, others as hex.
fn write_string(out: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.iter().all(|b| (0x20..0x7F).contains(b)) {
        out.push(b'(');
        for &b in bytes {
            if matches!(b, b'(' | b')' | b'\\') {
                out.push(b'\\');
            }
            out.push(b);
        }
        out.push(b')');
    } else {
        write_hex_string(out, bytes);
    }
}

pub(crate) fn write_hex_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'<');
    for b in bytes {
        out.extend_from_slice(format!("{b:02X}").as_bytes());
    }
    out.push(b'>');
}

fn write_name(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'/');
    for &b in bytes {
        let plain = (0x21..0x7F).contains(&b) && !b"#()<>[]{}/%".contains(&b);
        if plain {
            out.push(b);
        } else {
            out.extend_from_slice(format!("#{b:02X}").as_bytes());
        }
    }
}

/// A PDF *text string*: literal for printable ASCII, otherwise UTF-16BE
/// with a byte order mark (written as hex).
#[cfg_attr(not(feature = "sign"), allow(dead_code))]
pub(crate) fn text_string(text: &str) -> Object<'static> {
    if text.bytes().all(|b| (0x20..0x7F).contains(&b)) {
        Object::String(PdfString::new(text.as_bytes().to_vec()))
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(PdfString::new(bytes))
    }
}

/// Convenience constructor for a name object.
pub(crate) fn name(n: &str) -> Object<'static> {
    Object::Name(Name::new(n.as_bytes().to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{ObjId, Stream};
    use crate::parser::Parser;

    fn ser(obj: &Object<'_>) -> String {
        let mut out = Vec::new();
        write_object(&mut out, obj);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn scalars() {
        assert_eq!(ser(&Object::Null), "null");
        assert_eq!(ser(&Object::Boolean(true)), "true");
        assert_eq!(ser(&Object::Integer(-42)), "-42");
        assert_eq!(ser(&Object::Real(1.5)), "1.5");
        assert_eq!(ser(&Object::Real(2.0)), "2");
        assert_eq!(ser(&Object::Real(0.1234567)), "0.123457");
        assert_eq!(ser(&Object::Real(-0.0000001)), "0");
        assert_eq!(ser(&Object::Real(f64::NAN)), "0");
        assert_eq!(ser(&Object::Reference(ObjId::new(12, 3))), "12 3 R");
    }

    #[test]
    fn strings_and_names() {
        assert_eq!(ser(&Object::String(PdfString::new(&b"a(b)\\c"[..]))), "(a\\(b\\)\\\\c)");
        assert_eq!(ser(&Object::String(PdfString::new(vec![0, 0xFF]))), "<00FF>");
        assert_eq!(ser(&name("A B#")), "/A#20B#23");
        assert_eq!(ser(&text_string("plain")), "(plain)");
        assert_eq!(ser(&text_string("è")), "<FEFF00E8>");
    }

    #[test]
    fn streams_get_their_real_length() {
        let mut dict = Dict::new();
        dict.insert(Name::new(&b"Length"[..]), Object::Integer(999));
        dict.insert(Name::new(&b"Filter"[..]), name("FlateDecode"));
        let s = Object::Stream(Stream::new(dict, &b"abc"[..]));
        assert_eq!(ser(&s), "<</Filter /FlateDecode /Length 3>>\nstream\nabc\nendstream");
    }

    #[test]
    fn round_trip_through_the_parser() {
        let src = b"<< /Kids [1 0 R 2 0 R] /Name (x\\)y) /Hex <00FF> /N /A#20B /R -1.25 /B false /Z null >>";
        let obj = Parser::new(src).parse_object().unwrap();
        let mut out = Vec::new();
        write_object(&mut out, &obj);
        assert_eq!(Parser::new(&out).parse_object().unwrap(), obj);
    }
}
