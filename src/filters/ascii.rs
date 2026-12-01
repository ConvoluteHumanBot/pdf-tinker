//! ASCIIHexDecode, ASCII85Decode and RunLengthDecode.

use crate::error::{Error, Result};
use crate::lexer::{hex_value, is_whitespace};

/// ASCIIHexDecode (ISO 32000-1, 7.4.2).
pub(crate) fn ascii_hex(input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 2);
    let mut high: Option<u8> = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        if is_whitespace(b) {
            continue;
        }
        let v = hex_value(b).ok_or(Error::Filter {
            filter: "ASCIIHexDecode",
            message: "invalid hex digit",
        })?;
        match high.take() {
            Some(h) => out.push(h << 4 | v),
            None => high = Some(v),
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    Ok(out)
}

/// ASCII85Decode (ISO 32000-1, 7.4.3).
pub(crate) fn ascii85(input: &[u8]) -> Result<Vec<u8>> {
    let err = |message| Error::Filter {
        filter: "ASCII85Decode",
        message,
    };
    let input = input.strip_prefix(b"<~").unwrap_or(input);
    let mut out = Vec::with_capacity(input.len() * 4 / 5);
    let mut group = [0u8; 5];
    let mut n = 0;
    for &b in input {
        match b {
            b'~' => break,
            b'z' if n == 0 => out.extend_from_slice(&[0; 4]),
            b'!'..=b'u' => {
                group[n] = b - b'!';
                n += 1;
                if n == 5 {
                    let v = group_value(&group).ok_or_else(|| err("group out of range"))?;
                    out.extend_from_slice(&v.to_be_bytes());
                    n = 0;
                }
            }
            b if is_whitespace(b) => {}
            _ => return Err(err("invalid character")),
        }
    }
    if n > 1 {
        group[n..].fill(84); // Pad with 'u'.
        let v = group_value(&group).ok_or_else(|| err("group out of range"))?;
        out.extend_from_slice(&v.to_be_bytes()[..n - 1]);
    }
    Ok(out)
}

fn group_value(group: &[u8; 5]) -> Option<u32> {
    let v = group.iter().fold(0u64, |acc, &d| acc * 85 + u64::from(d));
    u32::try_from(v).ok()
}

/// RunLengthDecode (ISO 32000-1, 7.4.5).
pub(crate) fn run_length(input: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 2);
    let mut i = 0;
    while let Some(&len) = input.get(i) {
        i += 1;
        match len {
            128 => break,
            0..=127 => {
                let n = usize::from(len) + 1;
                let end = (i + n).min(input.len());
                out.extend_from_slice(&input[i..end]);
                i = end;
            }
            _ => {
                let Some(&b) = input.get(i) else { break };
                i += 1;
                let n = 257 - usize::from(len);
                out.resize(out.len() + n, b);
            }
        }
        if out.len() > limit {
            return Err(Error::LimitExceeded("decoded stream size"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex() {
        assert_eq!(ascii_hex(b"48 65\n6C6c6F>ignored").unwrap(), b"Hello");
        assert_eq!(ascii_hex(b"7>").unwrap(), b"\x70");
        assert!(ascii_hex(b"4G").is_err());
    }

    #[test]
    fn base85() {
        assert_eq!(ascii85(b"9jqo^~>").unwrap(), b"Man ");
        assert_eq!(
            ascii85(b"<~9jqo^BlbD-BleB1DJ+*+F(f,q~>").unwrap(),
            b"Man is distinguished"
        );
        assert_eq!(ascii85(b"z~>").unwrap(), [0, 0, 0, 0]);
        // Partial final group.
        assert_eq!(ascii85(b"9jqo~>").unwrap(), b"Man");
        assert!(ascii85(b"abc\x01").is_err());
        assert!(ascii85(b"uuuuu~>").is_err());
    }

    #[test]
    fn rle() {
        // 3 literal bytes, then 'z' repeated 4 times, then EOD.
        let input = [2, b'a', b'b', b'c', 253, b'z', 128, b'x'];
        assert_eq!(run_length(&input, usize::MAX).unwrap(), b"abczzzz");
        assert!(run_length(&[129, b'a'], 10).is_err());
    }
}
