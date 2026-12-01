//! Type 1 font programs (`FontFile`): the built-in encoding, read from the
//! cleartext part of the program. The encrypted part (glyph outlines) is
//! never decrypted.

use crate::lexer::{Lexer, Token, find};

use super::glyph_list;

/// Upper bound on tokens scanned (hostile input protection).
const MAX_TOKENS: usize = 1 << 20;

/// The built-in encoding as code → glyph name. `None` if the program uses
/// `StandardEncoding` (already the PDF default) or declares no encoding.
///
/// `length1` is the stream's `/Length1`: the size of the cleartext part.
pub(crate) fn builtin_encoding(data: &[u8], length1: Option<usize>) -> Option<Vec<Option<Vec<u8>>>> {
    let end = length1
        .filter(|&l| l > 0 && l <= data.len())
        .or_else(|| find(data, b"eexec").map(|i| i + 5))
        .unwrap_or(data.len());
    let clear = &data[..end];
    let start = find(clear, b"/Encoding")?;
    let mut lx = Lexer::at(clear, start + b"/Encoding".len());
    match lx.next_token()? {
        Token::Keyword(b"StandardEncoding") => return None,
        Token::Integer(_) => {}
        _ => return None,
    }

    // Collect `dup <code> /<name> put` entries until the closing `def`.
    let mut out: Vec<Option<Vec<u8>>> = vec![None; 256];
    let mut found = false;
    let mut window: [Option<Token<'_>>; 3] = [None, None, None];
    for _ in 0..MAX_TOKENS {
        let Some(tok) = lx.next_token() else { break };
        match tok {
            Token::Keyword(b"def") | Token::Keyword(b"readonly") if found => break,
            Token::Keyword(b"put") => {
                if let [
                    Some(Token::Keyword(b"dup")),
                    Some(Token::Integer(code)),
                    Some(Token::Name(name)),
                ] = window
                {
                    if let Some(slot) = usize::try_from(code).ok().and_then(|c| out.get_mut(c)) {
                        *slot = Some(name.to_vec());
                        found = true;
                    }
                }
            }
            _ => {}
        }
        window = [window[1], window[2], Some(tok)];
    }
    found.then_some(out)
}

/// Unicode for each single-byte code of a *simple* Type 1 font, from its
/// built-in encoding. `None` if the encoding is standard or unknown.
pub(crate) fn simple_unicode(data: &[u8], length1: Option<usize>) -> Option<Vec<Option<Box<str>>>> {
    let names = builtin_encoding(data, length1)?;
    let out: Vec<Option<Box<str>>> = names
        .iter()
        .map(|n| n.as_deref().and_then(glyph_list::lookup).map(String::into_boxed_str))
        .collect();
    out.iter().any(Option::is_some).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUSTOM: &[u8] = b"%!PS-AdobeFont-1.0: CMMI10 003.002
/FontName /CMMI10 def
/Encoding 256 array
0 1 255 {1 index exch /.notdef put} for
dup 11 /alpha put
dup 65 /A put
dup 97 /eacute put
readonly def
currentdict end
currentfile eexec
\x8f\x00\xff binary garbage /Encoding StandardEncoding def";

    #[test]
    fn custom_builtin_encoding() {
        let names = builtin_encoding(CUSTOM, None).unwrap();
        assert_eq!(names[11].as_deref(), Some(&b"alpha"[..]));
        assert_eq!(names[65].as_deref(), Some(&b"A"[..]));
        assert_eq!(names[97].as_deref(), Some(&b"eacute"[..]));
        assert_eq!(names[66], None);
        let text = simple_unicode(CUSTOM, None).unwrap();
        assert_eq!(text[11].as_deref(), Some("α"));
        assert_eq!(text[97].as_deref(), Some("é"));
    }

    #[test]
    fn standard_encoding_and_missing_encoding() {
        assert!(builtin_encoding(b"/FontName /X def /Encoding StandardEncoding def eexec", None).is_none());
        assert!(builtin_encoding(b"/FontName /X def eexec", None).is_none());
    }

    #[test]
    fn only_the_cleartext_part_is_read() {
        // With Length1 pointing before the encoding, nothing is found.
        let cut = find(CUSTOM, b"/Encoding").unwrap();
        assert!(builtin_encoding(CUSTOM, Some(cut)).is_none());
    }

    #[test]
    fn garbage_does_not_panic() {
        let _ = builtin_encoding(b"/Encoding 256 array dup", None);
        let _ = builtin_encoding(b"/Encoding 256 array dup 99999 /x put dup -1 /y put def", None);
        let _ = builtin_encoding(&[0xFF; 64], Some(1000));
    }
}
