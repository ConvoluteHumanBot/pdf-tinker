//! PDF/A identification (ISO 19005): the `pdfaid:part` property in the
//! document's XMP metadata (the catalog's `/Metadata` stream).
//!
//! A PDF/A document must keep conforming after an update, so the
//! strategies that write appearances (signing, form filling) refuse what
//! PDF/A forbids instead of writing it: fonts that are not embedded and,
//! for forms, `/NeedAppearances`.

use crate::document::Document;

/// The PDF/A identification schema's namespace.
const PDFAID_NS: &[u8] = b"http://www.aiim.org/pdfa/ns/id/";

/// The PDF/A part the document declares (1 to 4), if any.
pub(crate) fn pdfa_part(doc: &Document<'_>) -> Option<u32> {
    let catalog = doc.catalog().ok()?;
    let metadata = doc.deref(catalog.get("Metadata")?).ok()?;
    let xmp = doc.decode_stream(metadata.as_stream()?).ok()?;
    part_in_xmp(&xmp)
}

/// `pdfaid:part` in an XMP packet, as an element (`<p:part>2</p:part>`) or
/// an attribute (`p:part="2"`), whatever prefix the packet binds to the
/// PDF/A namespace.
fn part_in_xmp(xmp: &[u8]) -> Option<u32> {
    let prefixes = namespace_prefixes(xmp);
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
        let part = std::str::from_utf8(value).ok()?.trim().parse().ok()?;
        (1..=4).contains(&part).then_some(part)
    })
}

/// Every prefix bound to the PDF/A namespace (`xmlns:p="…/pdfa/ns/id/"`).
fn namespace_prefixes(xmp: &[u8]) -> Vec<Vec<u8>> {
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
            matches!(quote, b'"' | b'\'') && value.starts_with(PDFAID_NS) && value.get(PDFAID_NS.len()) == Some(&quote)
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

    #[test]
    fn pdfaid_part_forms() {
        let element = br#"<rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/">
            <pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description>"#;
        assert_eq!(part_in_xmp(element), Some(2));
        let attribute =
            br#"<rdf:Description xmlns:id = 'http://www.aiim.org/pdfa/ns/id/' id:part = '3' id:conformance="U"/>"#;
        assert_eq!(part_in_xmp(attribute), Some(3));
        // Another schema's `part`, a missing binding, an out-of-range part.
        let other = br#"<x xmlns:pdfaid="http://example.com/" pdfaid:part="2"/>"#;
        assert_eq!(part_in_xmp(other), None);
        assert_eq!(part_in_xmp(b"<pdfaid:part>2</pdfaid:part>"), None);
        let bad = br#"<x xmlns:a="http://www.aiim.org/pdfa/ns/id/"><a:part>9</a:part></x>"#;
        assert_eq!(part_in_xmp(bad), None);
        // Damaged packets never panic.
        for cut in 0..element.len() {
            let _ = part_in_xmp(&element[..cut]);
        }
    }
}
