//! Reading signature fields and checking what each signature covers.

use super::DocMdpPermissions;
use crate::acroform::{certification_signature, docmdp_reference, signature_fields, text};
use crate::document::Document;
use crate::error::Result;
use crate::object::{Dict, Object};

/// What the `/ByteRange` of a signature covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Coverage {
    /// The signature covers the whole file: nothing was appended after it.
    WholeDocument,
    /// The signature covers the file up to `end` bytes; later revisions
    /// (incremental updates) were appended afterwards. This is normal for
    /// every signature but the last; whether the later changes are
    /// permitted is a separate check.
    Revision {
        /// End of the signed revision, in bytes.
        end: usize,
    },
    /// The `/ByteRange` is malformed or does not exclude exactly the
    /// `/Contents` value.
    Invalid,
}

/// A signature field and, if signed, its signature dictionary.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SignatureInfo {
    /// Fully qualified field name (`parent.child`).
    pub field_name: String,
    /// `true` if the field holds a signature (`/V` is set).
    pub signed: bool,
    /// `/Filter` of the signature dictionary (e.g. `Adobe.PPKLite`).
    pub filter: Option<String>,
    /// `/SubFilter` (e.g. `adbe.pkcs7.detached`, `ETSI.CAdES.detached`).
    pub sub_filter: Option<String>,
    /// The raw `/ByteRange` values.
    pub byte_range: Vec<i64>,
    /// The `/Contents` bytes (the signature value, usually DER, followed by
    /// zero padding).
    pub contents: Vec<u8>,
    /// `/Name`: signer name.
    pub signer_name: Option<String>,
    /// `/Reason`.
    pub reason: Option<String>,
    /// `/Location`.
    pub location: Option<String>,
    /// `/ContactInfo`.
    pub contact_info: Option<String>,
    /// `/M`: signing time as a PDF date string (`D:YYYYMMDDHHmmSS...`).
    pub signing_time: Option<String>,
    /// What the byte range covers.
    pub coverage: Coverage,
    /// For the certification signature, the changes it permits (DocMDP);
    /// `None` for approval signatures and document timestamps.
    pub certification: Option<DocMdpPermissions>,
}

impl SignatureInfo {
    /// The two signed byte ranges of `data` (the document bytes), or `None`
    /// if the byte range is invalid.
    pub fn signed_ranges<'b>(&self, data: &'b [u8]) -> Option<[&'b [u8]; 2]> {
        let r = valid_range(&self.byte_range, data)?;
        Some([&data[r[0]..r[0] + r[1]], &data[r[2]..r[2] + r[3]]])
    }
}

/// Checks a byte range against the data: four non-negative values, starting
/// at 0, in bounds, and excluding exactly a `<...>` hex string.
fn valid_range(br: &[i64], data: &[u8]) -> Option<[usize; 4]> {
    let [a, b, c, d] = br else { return None };
    let r = [*a, *b, *c, *d].map(|v| usize::try_from(v).ok());
    let [Some(a), Some(b), Some(c), Some(d)] = r else {
        return None;
    };
    let gap_start = a.checked_add(b)?;
    let end = c.checked_add(d)?;
    let ok = a == 0
        && gap_start < c
        && end <= data.len()
        && data.get(gap_start) == Some(&b'<')
        && c.checked_sub(1).and_then(|i| data.get(i)) == Some(&b'>');
    ok.then_some([a, b, c, d])
}

pub(crate) fn signatures(doc: &Document<'_>) -> Result<Vec<SignatureInfo>> {
    let certification = certification_signature(doc)?;
    let mut out = Vec::new();
    for field in signature_fields(doc)? {
        let mut info = describe(doc, &field.name, &field.dict);
        if info.signed && info.certification.is_none() {
            // Named only by /Perms /DocMDP (no DocMDP signature reference).
            if let (Some((id, p)), Some(v)) = (certification, field.dict.get("V").and_then(Object::as_reference)) {
                if id == v {
                    info.certification = Some(p);
                }
            }
        }
        out.push(info);
    }
    Ok(out)
}

/// Whether the document is PDF 2.0 or later: the header version, or the
/// catalog's `/Version` when that is later (ISO 32000-2 7.2.2 and Table 29).
pub(crate) fn is_pdf_2(doc: &Document<'_>) -> bool {
    fn major(version: &[u8]) -> Option<u32> {
        let digits = version.split(|&b| b == b'.').next()?;
        std::str::from_utf8(digits).ok()?.trim().parse().ok()
    }
    let header = doc.version().and_then(|v| major(v.as_bytes()));
    let catalog = doc.catalog().ok().and_then(|c| c.get_name("Version").and_then(major));
    header.max(catalog).is_some_and(|m| m >= 2)
}

fn describe<'a>(doc: &Document<'a>, name: &str, field: &Dict<'a>) -> SignatureInfo {
    let mut info = SignatureInfo {
        field_name: name.to_owned(),
        signed: false,
        filter: None,
        sub_filter: None,
        byte_range: Vec::new(),
        contents: Vec::new(),
        signer_name: None,
        reason: None,
        location: None,
        contact_info: None,
        signing_time: None,
        coverage: Coverage::Invalid,
        certification: None,
    };
    let Some(sig) = field.get("V").and_then(|v| doc.resolve_dict(v).ok()) else {
        return info;
    };
    info.signed = true;
    info.certification = docmdp_reference(doc, &sig);
    let string = |key: &str| {
        sig.get(key)
            .and_then(|v| doc.deref(v).ok())
            .and_then(|v| v.as_string().map(text))
    };
    let name_of = |key: &str| sig.get_name(key).map(|n| String::from_utf8_lossy(n).into_owned());
    info.filter = name_of("Filter");
    info.sub_filter = name_of("SubFilter");
    info.signer_name = string("Name");
    info.reason = string("Reason");
    info.location = string("Location");
    info.contact_info = string("ContactInfo");
    info.signing_time = string("M");
    info.contents = sig
        .get("Contents")
        .and_then(|c| doc.deref(c).ok())
        .and_then(|c| c.as_string().map(<[u8]>::to_vec))
        .unwrap_or_default();
    if let Some(Ok(Object::Array(br))) = sig.get("ByteRange").map(|b| doc.deref(b)) {
        info.byte_range = br.iter().filter_map(Object::as_i64).collect();
    }
    let data = doc.data();
    info.coverage = match valid_range(&info.byte_range, data) {
        None => Coverage::Invalid,
        Some([_, _, c, d]) if c + d == data.len() => Coverage::WholeDocument,
        Some([_, _, c, d]) => Coverage::Revision { end: c + d },
    };
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_range_validation() {
        let data = b"0123<ABCD>89";
        assert_eq!(valid_range(&[0, 4, 10, 2], data), Some([0, 4, 10, 2]));
        assert_eq!(valid_range(&[0, 4, 10, 3], data), None, "past the end");
        assert_eq!(valid_range(&[0, 3, 10, 2], data), None, "gap does not start at '<'");
        assert_eq!(valid_range(&[1, 3, 10, 2], data), None, "must start at 0");
        assert_eq!(valid_range(&[0, 4, 10], data), None);
        assert_eq!(valid_range(&[0, -4, 10, 2], data), None);
    }
}
