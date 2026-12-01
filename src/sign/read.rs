//! Reading signature fields and checking what each signature covers.

use std::collections::HashSet;

use crate::document::Document;
use crate::error::Result;
use crate::object::{Dict, ObjId, Object};

/// Maximum depth of the AcroForm field tree.
const MAX_FIELD_DEPTH: usize = 32;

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
    let mut out = Vec::new();
    for field in signature_fields(doc)? {
        out.push(describe(doc, &field.name, &field.dict));
    }
    Ok(out)
}

/// A terminal signature field.
pub(crate) struct Field<'a> {
    pub(crate) name: String,
    pub(crate) dict: Dict<'a>,
}

/// All fully qualified field names (any type), used to keep new names unique.
pub(crate) fn field_names(doc: &Document<'_>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    walk_fields(doc, &mut |name, _, _| names.push(name.to_owned()))?;
    Ok(names)
}

fn signature_fields<'a>(doc: &Document<'a>) -> Result<Vec<Field<'a>>> {
    let mut fields = Vec::new();
    walk_fields(doc, &mut |name, field_type, dict| {
        if field_type == Some(&b"Sig"[..]) {
            fields.push(Field {
                name: name.to_owned(),
                dict: dict.clone(),
            });
        }
    })?;
    Ok(fields)
}

/// Callback receiving a terminal field: full name, field type, dictionary.
type FieldVisitor<'v, 'a> = dyn FnMut(&str, Option<&[u8]>, &Dict<'a>) + 'v;

/// Visits every terminal field of the AcroForm with its full name and
/// (inherited) field type.
fn walk_fields<'a>(doc: &Document<'a>, visit: &mut FieldVisitor<'_, 'a>) -> Result<()> {
    let catalog = doc.catalog()?;
    let Some(acroform) = catalog.get("AcroForm").and_then(|a| doc.resolve_dict(a).ok()) else {
        return Ok(());
    };
    let Some(Ok(Object::Array(fields))) = acroform.get("Fields").map(|f| doc.deref(f)) else {
        return Ok(());
    };
    let mut visited: HashSet<ObjId> = HashSet::new();
    // (field reference, parent full name, inherited field type, depth)
    let mut stack: Vec<(Object<'a>, String, Option<Vec<u8>>, usize)> =
        fields.into_iter().rev().map(|f| (f, String::new(), None, 0)).collect();
    while let Some((obj, parent, inherited_type, depth)) = stack.pop() {
        if depth > MAX_FIELD_DEPTH {
            continue;
        }
        if let Some(id) = obj.as_reference() {
            if !visited.insert(id) {
                continue;
            }
        }
        let Ok(dict) = doc.resolve_dict(&obj) else { continue };
        let partial = dict
            .get("T")
            .and_then(|t| doc.deref(t).ok())
            .and_then(|t| t.as_string().map(text));
        let name = match (&partial, parent.is_empty()) {
            (Some(p), true) => p.clone(),
            (Some(p), false) => format!("{parent}.{p}"),
            (None, _) => parent.clone(),
        };
        let field_type = dict.get_name("FT").map(<[u8]>::to_vec).or(inherited_type);
        // Kids that have their own /T are child fields; kids without /T are
        // just widgets of this field.
        let kids: Vec<Object<'a>> = match dict.get("Kids").map(|k| doc.deref(k)) {
            Some(Ok(Object::Array(kids))) => kids,
            _ => Vec::new(),
        };
        let child_fields: Vec<Object<'a>> = kids
            .into_iter()
            .filter(|k| doc.resolve_dict(k).is_ok_and(|d| d.contains_key("T")))
            .collect();
        if child_fields.is_empty() {
            visit(&name, field_type.as_deref(), &dict);
        } else {
            for kid in child_fields.into_iter().rev() {
                stack.push((kid, name.clone(), field_type.clone(), depth + 1));
            }
        }
    }
    Ok(())
}

fn text(bytes: &[u8]) -> String {
    crate::object::PdfString::new(bytes).to_text_lossy()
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
    };
    let Some(sig) = field.get("V").and_then(|v| doc.resolve_dict(v).ok()) else {
        return info;
    };
    info.signed = true;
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
