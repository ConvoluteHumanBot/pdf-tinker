//! Stream filters (ISO 32000-1, 7.4).
//!
//! All decoders are implemented in this crate. Image-specific filters
//! (DCT, JPX, JBIG2, CCITT) are not needed for text extraction and report
//! [`Error::UnsupportedFilter`].

mod ascii;
mod flate;
mod lzw;
mod predictor;

use std::borrow::Cow;

use crate::error::{Error, Result};
use crate::object::{Dict, Object};

/// Applies the filter chain described by `filter` and `parms` (both already
/// resolved to direct objects) to `data`.
pub(crate) fn decode<'d>(
    data: &'d [u8],
    filter: Option<&Object<'_>>,
    parms: Option<&Object<'_>>,
    limit: usize,
) -> Result<Cow<'d, [u8]>> {
    let names: Vec<&[u8]> = match filter {
        None | Some(Object::Null) => return Ok(Cow::Borrowed(data)),
        Some(Object::Name(n)) => vec![n.as_bytes()],
        Some(Object::Array(items)) => items.iter().filter_map(Object::as_name).collect(),
        Some(other) => {
            return Err(Error::TypeMismatch {
                expected: "name or array",
                found: other.type_name(),
            });
        }
    };
    let parm_at = |i: usize| -> Option<&Dict<'_>> {
        match parms {
            Some(Object::Dictionary(d)) if i == 0 => Some(d),
            Some(Object::Array(items)) => items.get(i).and_then(Object::as_dict),
            _ => None,
        }
    };

    let mut current = Cow::Borrowed(data);
    for (i, name) in names.iter().enumerate() {
        current = Cow::Owned(apply(name, &current, parm_at(i), limit)?);
    }
    Ok(current)
}

fn apply(name: &[u8], input: &[u8], parms: Option<&Dict<'_>>, limit: usize) -> Result<Vec<u8>> {
    match name {
        b"FlateDecode" | b"Fl" => Ok(predictor::apply(flate::inflate(input, limit)?, parms)),
        b"LZWDecode" | b"LZW" => {
            let early = parms.and_then(|p| p.get_i64("EarlyChange")).unwrap_or(1) != 0;
            Ok(predictor::apply(lzw::decode(input, early, limit)?, parms))
        }
        b"ASCIIHexDecode" | b"AHx" => ascii::ascii_hex(input),
        b"ASCII85Decode" | b"A85" => ascii::ascii85(input),
        b"RunLengthDecode" | b"RL" => ascii::run_length(input, limit),
        // The Identity crypt filter is a no-op; other crypt filters need decryption.
        b"Crypt" => match parms.and_then(|p| p.get_name("Name")) {
            None | Some(b"Identity") => Ok(input.to_vec()),
            Some(_) => Err(Error::Encrypted),
        },
        other => Err(Error::UnsupportedFilter(String::from_utf8_lossy(other).into_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::Name;

    fn name(s: &str) -> Object<'static> {
        Object::Name(Name::new(s.as_bytes().to_vec()))
    }

    #[test]
    fn no_filter_borrows() {
        let out = decode(b"abc", None, None, usize::MAX).unwrap();
        assert!(matches!(out, Cow::Borrowed(b"abc")));
    }

    #[test]
    fn filter_chain_is_applied_in_order() {
        // ASCIIHex of the ASCII85 encoding of "Man ".
        let hex: String = b"9jqo^~>".iter().map(|b| format!("{b:02X}")).collect();
        let chain = Object::Array(vec![name("AHx"), name("A85")]);
        let out = decode(hex.as_bytes(), Some(&chain), None, usize::MAX).unwrap();
        assert_eq!(&*out, b"Man ");
    }

    #[test]
    fn image_filters_are_reported_as_unsupported() {
        let err = decode(b"", Some(&name("DCTDecode")), None, usize::MAX).unwrap_err();
        assert_eq!(err, Error::UnsupportedFilter("DCTDecode".into()));
    }
}
