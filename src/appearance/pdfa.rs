//! PDF/A (ISO 19005) and PDF/UA (ISO 14289) identification: the
//! `pdfaid:part` and `pdfuaid:part` properties in the document's XMP
//! metadata (the catalog's `/Metadata` stream).
//!
//! A PDF/A or PDF/UA document must keep conforming after an update, so the
//! strategies that write appearances (signing, form filling) refuse what
//! the standard forbids instead of writing it: fonts that are not embedded
//! (both standards) and, for forms in PDF/A, `/NeedAppearances`; new form
//! fields in PDF/UA documents need a tooltip.

use crate::document::Document;

/// The PDF/A identification schema's namespace.
const PDFAID_NS: &[u8] = b"http://www.aiim.org/pdfa/ns/id/";

/// The PDF/UA identification schema's namespace.
const PDFUAID_NS: &[u8] = b"http://www.aiim.org/pdfua/ns/id/";

/// A standard the document declares that requires every font used for
/// rendering to be embedded: ISO 19005-2 6.2.11.4.1 (and the other PDF/A
/// parts), ISO 14289-1 7.21.4.1 (and PDF/UA-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Conformance {
    /// PDF/A, any part.
    PdfA,
    /// PDF/UA, any part.
    PdfUa,
}

/// The standard that requires embedded fonts in this document: PDF/A if it
/// declares PDF/A (whatever else it declares), else PDF/UA if it declares
/// PDF/UA.
pub(crate) fn embedded_fonts_required(doc: &Document<'_>) -> Option<Conformance> {
    let xmp = xmp(doc)?;
    if part_in_xmp(&xmp, PDFAID_NS).is_some_and(|p| (1..=4).contains(&p)) {
        Some(Conformance::PdfA)
    } else if part_in_xmp(&xmp, PDFUAID_NS).is_some_and(|p| p >= 1) {
        Some(Conformance::PdfUa)
    } else {
        None
    }
}

/// The PDF/A part the document declares (1 to 4), if any.
#[cfg(feature = "form")]
pub(crate) fn pdfa_part(doc: &Document<'_>) -> Option<u32> {
    part_in_xmp(&xmp(doc)?, PDFAID_NS).filter(|p| (1..=4).contains(p))
}

/// The PDF/UA part the document declares (1 for ISO 14289-1, 2 for
/// ISO 14289-2), if any.
#[cfg(feature = "form")]
pub(crate) fn pdfua_part(doc: &Document<'_>) -> Option<u32> {
    part_in_xmp(&xmp(doc)?, PDFUAID_NS).filter(|&p| p >= 1)
}

/// The decoded XMP packet of the catalog's `/Metadata`.
fn xmp(doc: &Document<'_>) -> Option<Vec<u8>> {
    let catalog = doc.catalog().ok()?;
    let metadata = doc.deref(catalog.get("Metadata")?).ok()?;
    Some(doc.decode_stream(metadata.as_stream()?).ok()?.into_owned())
}

/// The `part` property of the identification schema `ns` in an XMP packet,
/// as an element (`<p:part>2</p:part>`) or an attribute (`p:part="2"`),
/// whatever prefix the packet binds to the namespace.
fn part_in_xmp(xmp: &[u8], ns: &[u8]) -> Option<u32> {
    let prefixes = namespace_prefixes(xmp, ns);
    prefixes.iter().find_map(|prefix| {
        let name = [prefix.as_slice(), b":part"].concat();
        let element = [b"<", name.as_slice(), b">"].concat();
        let value = match find(xmp, &element) {
            Some(at) => {
                let rest = &xmp[at + element.len()..];
                &rest[..rest.iter().position(|&b| b == b'<')?]
            }
            None => attribute(xmp, &name)?,
        };
        std::str::from_utf8(value).ok()?.trim().parse().ok()
    })
}

/// Every prefix bound to the namespace `ns` (`xmlns:p="…"`).
fn namespace_prefixes(xmp: &[u8], ns: &[u8]) -> Vec<Vec<u8>> {
    let mut prefixes = Vec::new();
    let mut from = 0;
    while let Some(at) = find(&xmp[from..], b"xmlns:").map(|i| from + i) {
        from = at + 6;
        let rest = &xmp[from..];
        let Some(eq) = rest.iter().position(|&b| b == b'=') else {
            break;
        };
        let prefix = rest[..eq].trim_ascii();
        let value = &rest[eq + 1..];
        let value = value.trim_ascii_start();
        let bound = value.split_first().is_some_and(|(&quote, value)| {
            matches!(quote, b'"' | b'\'') && value.starts_with(ns) && value.get(ns.len()) == Some(&quote)
        });
        if bound && !prefix.is_empty() {
            prefixes.push(prefix.to_vec());
        }
    }
    prefixes
}

/// The value of the attribute `name` (`name="v"` or `name='v'`).
fn attribute<'x>(xmp: &'x [u8], name: &[u8]) -> Option<&'x [u8]> {
    let mut from = 0;
    while let Some(at) = find(&xmp[from..], name).map(|i| from + i) {
        from = at + name.len();
        // A whole attribute name: preceded by whitespace.
        if !at
            .checked_sub(1)
            .and_then(|i| xmp.get(i))
            .is_some_and(u8::is_ascii_whitespace)
        {
            continue;
        }
        let rest = xmp[from..].trim_ascii_start();
        let Some(rest) = rest.strip_prefix(b"=") else {
            continue;
        };
        let rest = rest.trim_ascii_start();
        let (&quote, rest) = rest.split_first()?;
        if !matches!(quote, b'"' | b'\'') {
            continue;
        }
        return Some(&rest[..rest.iter().position(|&b| b == quote)?]);
    }
    None
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdfa(xmp: &[u8]) -> Option<u32> {
        part_in_xmp(xmp, PDFAID_NS).filter(|p| (1..=4).contains(p))
    }

    #[test]
    fn pdfaid_part_forms() {
        let element = br#"<rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/">
            <pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description>"#;
        assert_eq!(pdfa(element), Some(2));
        let attribute =
            br#"<rdf:Description xmlns:id = 'http://www.aiim.org/pdfa/ns/id/' id:part = '3' id:conformance="U"/>"#;
        assert_eq!(pdfa(attribute), Some(3));
        // Another schema's `part`, a missing binding, an out-of-range part.
        let other = br#"<x xmlns:pdfaid="http://example.com/" pdfaid:part="2"/>"#;
        assert_eq!(pdfa(other), None);
        assert_eq!(pdfa(b"<pdfaid:part>2</pdfaid:part>"), None);
        let bad = br#"<x xmlns:a="http://www.aiim.org/pdfa/ns/id/"><a:part>9</a:part></x>"#;
        assert_eq!(pdfa(bad), None);
        // Damaged packets never panic.
        for cut in 0..element.len() {
            let _ = pdfa(&element[..cut]);
        }
    }

    #[test]
    fn pdfuaid_part_forms() {
        let ua1 = br#"<rdf:Description rdf:about="" xmlns:pdfuaid="http://www.aiim.org/pdfua/ns/id/">
            <pdfuaid:part>1</pdfuaid:part></rdf:Description>"#;
        assert_eq!(part_in_xmp(ua1, PDFUAID_NS), Some(1));
        assert_eq!(pdfa(ua1), None);
        let ua2 = br#"<rdf:Description xmlns:u="http://www.aiim.org/pdfua/ns/id/" u:part="2" u:rev="2024"/>"#;
        assert_eq!(part_in_xmp(ua2, PDFUAID_NS), Some(2));
        // The PDF/A schema's part is not PDF/UA's, and the other way round.
        let both = br#"<x xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2"
            xmlns:pdfuaid="http://www.aiim.org/pdfua/ns/id/" pdfuaid:part="1"/>"#;
        assert_eq!(part_in_xmp(both, PDFUAID_NS), Some(1));
        assert_eq!(pdfa(both), Some(2));
        let only_a = br#"<x xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2"/>"#;
        assert_eq!(part_in_xmp(only_a, PDFUAID_NS), None);
        for cut in 0..ua1.len() {
            let _ = part_in_xmp(&ua1[..cut], PDFUAID_NS);
        }
    }
}
