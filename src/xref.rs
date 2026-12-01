//! Cross-reference tables and streams (ISO 32000-1, 7.5.4 and 7.5.8),
//! including incremental updates and reconstruction of broken files.
//!
//! This layer only maps object numbers to locations. It never parses
//! objects it does not need, which keeps opening a document cheap.

use std::collections::{HashMap, HashSet};

use crate::error::{Error, Result};
use crate::filters;
use crate::lexer::{Lexer, Token, find, is_regular, is_whitespace, rfind};
use crate::object::{Dict, Object};
use crate::objstm::ObjectStream;
use crate::parser::Parser;

/// Location of an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XrefEntry {
    Free,
    /// Uncompressed object at a byte offset.
    Offset {
        offset: usize,
    },
    /// Object stored inside object stream `stream` at position `index`.
    Compressed {
        stream: u32,
        index: u32,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Xref<'a> {
    pub(crate) entries: HashMap<u32, XrefEntry>,
    pub(crate) trailer: Dict<'a>,
    /// The newest cross-reference section, which an incremental update must
    /// chain to with `/Prev`. `None` when the table was reconstructed.
    pub(crate) newest: Option<NewestSection>,
}

/// Location and kind of the newest cross-reference section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NewestSection {
    /// Byte offset given by `startxref`.
    pub(crate) offset: usize,
    /// `true` for a cross-reference stream, `false` for a classic table.
    pub(crate) is_stream: bool,
}

/// Maximum number of `/Prev` hops followed (protects against loops).
const MAX_SECTIONS: usize = 4096;

/// Loads the cross-reference data by following `startxref` and the
/// `/Prev` chain. Newer sections take precedence over older ones.
pub(crate) fn load(data: &[u8], limit: usize) -> Result<Xref<'_>> {
    let start = find_startxref(data).ok_or(Error::InvalidXref("startxref not found"))?;
    let mut entries: HashMap<u32, XrefEntry> = HashMap::new();
    let mut trailer: Option<Dict<'_>> = None;
    let mut visited = HashSet::new();
    let mut next = Some(start);
    let mut newest = None;

    while let Some(offset) = next.take() {
        if !visited.insert(offset) || visited.len() > MAX_SECTIONS {
            break;
        }
        let section = parse_section(data, offset, limit)?;
        if newest.is_none() {
            newest = Some(NewestSection {
                offset: start,
                is_stream: section.is_stream,
            });
        }
        for (num, entry) in section.entries {
            entries.entry(num).or_insert(entry);
        }
        next = section.trailer.get_i64("Prev").and_then(|p| usize::try_from(p).ok());
        match &mut trailer {
            None => trailer = Some(section.trailer),
            Some(t) => {
                for (k, v) in section.trailer.iter() {
                    if t.get_bytes(k.as_bytes()).is_none() {
                        t.push(k.clone(), v.clone());
                    }
                }
            }
        }
    }

    let trailer = trailer.ok_or(Error::InvalidXref("no trailer"))?;
    if entries.is_empty() {
        return Err(Error::InvalidXref("empty cross-reference table"));
    }
    Ok(Xref {
        entries,
        trailer,
        newest,
    })
}

fn find_startxref(data: &[u8]) -> Option<usize> {
    let tail = data.len().saturating_sub(4096);
    let idx = rfind(&data[tail..], b"startxref")
        .map(|i| i + tail)
        .or_else(|| rfind(data, b"startxref"))?;
    match Lexer::at(data, idx + b"startxref".len()).next_token() {
        Some(Token::Integer(n)) => usize::try_from(n).ok(),
        _ => None,
    }
}

struct Section<'a> {
    entries: HashMap<u32, XrefEntry>,
    trailer: Dict<'a>,
    is_stream: bool,
}

fn parse_section(data: &[u8], offset: usize, limit: usize) -> Result<Section<'_>> {
    let mut pos = offset.min(data.len());
    while pos < data.len() && is_whitespace(data[pos]) {
        pos += 1;
    }
    if data[pos..].starts_with(b"xref") {
        parse_table(data, pos + 4, limit)
    } else {
        parse_xref_stream(data, pos, limit)
    }
}

/// Parses a classic `xref` table followed by its `trailer` dictionary.
fn parse_table(data: &[u8], pos: usize, limit: usize) -> Result<Section<'_>> {
    let mut lx = Lexer::at(data, pos);
    let mut entries = HashMap::new();
    let mut first_subsection = true;
    loop {
        match lx.next_token() {
            Some(Token::Integer(first)) => {
                let Some(Token::Integer(count)) = lx.next_token() else {
                    return Err(Error::InvalidXref("bad subsection header"));
                };
                let (Ok(mut first), Ok(count)) = (u32::try_from(first), u32::try_from(count)) else {
                    return Err(Error::InvalidXref("bad subsection header"));
                };
                for i in 0..count {
                    let save = lx.pos();
                    let (Some(Token::Integer(off)), Some(Token::Integer(generation)), Some(Token::Keyword(kind))) =
                        (lx.next_token(), lx.next_token(), lx.next_token())
                    else {
                        // Fewer entries than announced: resume at the next token.
                        lx.set_pos(save);
                        break;
                    };
                    // A common bug: the first subsection starts at 1 while
                    // its first entry is clearly object 0 (the free list head).
                    if first_subsection && i == 0 && first == 1 && off == 0 && generation == 65535 {
                        first = 0;
                    }
                    let num = first.saturating_add(i);
                    let entry = match (kind, usize::try_from(off)) {
                        (b"n", Ok(offset)) if offset > 0 => XrefEntry::Offset { offset },
                        _ => XrefEntry::Free,
                    };
                    entries.insert(num, entry);
                }
                first_subsection = false;
            }
            Some(Token::Keyword(b"trailer")) => {
                let mut parser = Parser::at(data, lx.pos());
                let trailer = match parser.parse_object()? {
                    Object::Dictionary(d) => d,
                    other => {
                        return Err(Error::TypeMismatch {
                            expected: "trailer dictionary",
                            found: other.type_name(),
                        });
                    }
                };
                // Hybrid-reference file: the table is complemented by an
                // xref stream holding the compressed objects.
                if let Some(stm) = trailer.get_i64("XRefStm").and_then(|o| usize::try_from(o).ok()) {
                    if let Ok(extra) = parse_xref_stream(data, stm, limit) {
                        for (num, entry) in extra.entries {
                            let slot = entries.entry(num).or_insert(XrefEntry::Free);
                            if *slot == XrefEntry::Free {
                                *slot = entry;
                            }
                        }
                    }
                }
                return Ok(Section {
                    entries,
                    trailer,
                    is_stream: false,
                });
            }
            _ => return Err(Error::InvalidXref("malformed xref table")),
        }
    }
}

/// Parses a cross-reference stream object at `pos`.
fn parse_xref_stream(data: &[u8], pos: usize, limit: usize) -> Result<Section<'_>> {
    let mut parser = Parser::at(data, pos);
    let (_, obj) = parser.parse_indirect_object(&|_| None)?;
    let Object::Stream(stream) = obj else {
        return Err(Error::InvalidXref("expected xref stream"));
    };
    let dict = &stream.dict;
    let decoded = filters::decode(&stream.data, dict.get("Filter"), dict.get("DecodeParms"), limit)?;

    let widths: Vec<usize> = dict
        .get("W")
        .and_then(Object::as_array)
        .ok_or(Error::MissingKey("W"))?
        .iter()
        .map(|w| w.as_i64().and_then(|w| usize::try_from(w).ok()).filter(|&w| w <= 8))
        .collect::<Option<_>>()
        .ok_or(Error::InvalidXref("bad /W entry"))?;
    let [w0, w1, w2] = widths[..] else {
        return Err(Error::InvalidXref("bad /W entry"));
    };
    let row = w0 + w1 + w2;
    if row == 0 {
        return Err(Error::InvalidXref("bad /W entry"));
    }

    let size = dict.get_i64("Size").unwrap_or(0).max(0);
    let index: Vec<(i64, i64)> = match dict.get("Index").and_then(Object::as_array) {
        Some(items) => items
            .chunks_exact(2)
            .filter_map(|c| Some((c[0].as_i64()?, c[1].as_i64()?)))
            .collect(),
        None => vec![(0, size)],
    };

    let read = |bytes: &[u8]| bytes.iter().fold(0u64, |acc, &b| acc << 8 | u64::from(b));
    let mut entries = HashMap::new();
    let mut rows = decoded.chunks_exact(row);
    'outer: for (start, count) in index {
        for i in 0..count.max(0) {
            let Some(r) = rows.next() else { break 'outer };
            let Ok(num) = u32::try_from(start + i) else { continue };
            let kind = if w0 == 0 { 1 } else { read(&r[..w0]) };
            let f2 = read(&r[w0..w0 + w1]);
            let f3 = read(&r[w0 + w1..]);
            let entry = match kind {
                0 => XrefEntry::Free,
                1 => match usize::try_from(f2) {
                    Ok(offset) => XrefEntry::Offset { offset },
                    Err(_) => continue,
                },
                2 => match (u32::try_from(f2), u32::try_from(f3)) {
                    (Ok(stream), Ok(index)) => XrefEntry::Compressed { stream, index },
                    _ => continue,
                },
                _ => continue, // Reserved types are treated as null references.
            };
            entries.insert(num, entry);
        }
    }
    Ok(Section {
        entries,
        trailer: stream.dict,
        is_stream: true,
    })
}

/// Rebuilds the cross-reference table by scanning the whole file for
/// `n g obj` headers. Used when the regular xref data is unusable.
pub(crate) fn reconstruct(data: &[u8], limit: usize) -> Result<Xref<'_>> {
    let mut entries: HashMap<u32, XrefEntry> = HashMap::new();
    let mut offsets: Vec<(u32, usize)> = Vec::new();
    let mut i = 0;
    while let Some(rel) = find(&data[i..], b"obj") {
        let at = i + rel;
        i = at + 3;
        if data.get(at + 3).is_some_and(|&b| is_regular(b)) {
            continue; // e.g. "objects"
        }
        if let Some((num, start)) = object_header_before(data, at) {
            entries.insert(num, XrefEntry::Offset { offset: start });
            offsets.push((num, start));
        }
    }
    if entries.is_empty() {
        return Err(Error::InvalidXref("no objects found"));
    }

    // Trailer candidates: classic trailers, then xref stream dictionaries.
    let mut trailer: Option<Dict<'_>> = None;
    let mut i = 0;
    while let Some(rel) = find(&data[i..], b"trailer") {
        let at = i + rel;
        i = at + 7;
        if let Ok(Object::Dictionary(d)) = Parser::at(data, at + 7).parse_object() {
            if d.contains_key("Root") {
                trailer = Some(d); // The last one wins (newest update).
            }
        }
    }

    // Parse every object once to discover object streams, xref streams and
    // the catalog. This is the slow path, so simplicity wins.
    let mut catalog = None;
    for &(num, offset) in &offsets {
        let Ok((id, obj)) = Parser::at(data, offset).parse_indirect_object(&|_| None) else {
            continue;
        };
        let Some(dict) = obj.as_dict() else { continue };
        match dict.type_name() {
            Some(b"Catalog") => catalog = Some(id),
            Some(b"XRef") if trailer.is_none() && dict.contains_key("Root") => {
                trailer = Some(dict.clone());
            }
            Some(b"ObjStm") => {
                let Object::Stream(s) = &obj else { continue };
                let Ok(decoded) = filters::decode(&s.data, s.dict.get("Filter"), s.dict.get("DecodeParms"), limit)
                else {
                    continue;
                };
                let Ok(os) = ObjectStream::parse(decoded.into_owned(), &s.dict) else {
                    continue;
                };
                for (index, &(inner, _)) in os.entries().iter().enumerate() {
                    if let std::collections::hash_map::Entry::Vacant(v) = entries.entry(inner) {
                        v.insert(XrefEntry::Compressed {
                            stream: num,
                            index: index as u32,
                        });
                        if catalog.is_none() {
                            if let Ok(o) = os.object(index, inner) {
                                if o.as_dict().and_then(Dict::type_name) == Some(b"Catalog") {
                                    catalog = Some(crate::object::ObjId::new(inner, 0));
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let trailer = match trailer {
        Some(t) => t,
        None => {
            let root = catalog.ok_or(Error::InvalidXref("no trailer or catalog found"))?;
            let mut t = Dict::new();
            t.push(crate::object::Name::new(&b"Root"[..]), Object::Reference(root));
            t
        }
    };
    Ok(Xref {
        entries,
        trailer,
        newest: None, // Reconstructed: there is no valid chain to append to.
    })
}

/// Given the position of `obj`, walks backwards over `<num> <gen> ` and
/// returns the object number and the offset where the header starts.
fn object_header_before(data: &[u8], obj_pos: usize) -> Option<(u32, usize)> {
    let mut j = obj_pos;
    let skip_ws = |j: &mut usize| {
        while *j > 0 && is_whitespace(data[*j - 1]) {
            *j -= 1;
        }
    };
    let digits = |j: &mut usize| -> Option<(usize, usize)> {
        let end = *j;
        while *j > 0 && data[*j - 1].is_ascii_digit() {
            *j -= 1;
        }
        (*j < end && end - *j <= 10).then_some((*j, end))
    };
    skip_ws(&mut j);
    digits(&mut j)?; // generation
    let before_gen = j;
    skip_ws(&mut j);
    if j == before_gen {
        return None; // Need whitespace between number and generation.
    }
    let (s, e) = digits(&mut j)?;
    if s > 0 && is_regular(data[s - 1]) {
        return None;
    }
    let num: u32 = std::str::from_utf8(&data[s..e]).ok()?.parse().ok()?;
    Some((num, s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_detection() {
        let data = b"junk\n12 0 obj";
        assert_eq!(object_header_before(data, 10), Some((12, 5)));
        assert_eq!(object_header_before(b"x12 0 obj", 6), None);
        assert_eq!(object_header_before(b"120 obj", 4), None);
    }

    #[test]
    fn classic_table_with_off_by_one_subsection() {
        let data = b"xref\n1 2\n0000000000 65535 f \n0000000017 00000 n \ntrailer\n<< /Size 2 /Root 1 0 R >>\n";
        let section = parse_table(data, 4, usize::MAX).unwrap();
        assert_eq!(section.entries.get(&1), Some(&XrefEntry::Offset { offset: 17 }));
        assert_eq!(section.entries.get(&0), Some(&XrefEntry::Free));
    }
}
