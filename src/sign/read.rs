//! Reading signature fields and checking what each signature covers.

use std::collections::HashSet;

use super::DocMdpPermissions;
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

/// The signature dictionary named by the catalog's `/Perms /DocMDP` and its
/// permissions (`/P` of its DocMDP reference, default 2).
fn certification_signature(doc: &Document<'_>) -> Result<Option<(ObjId, DocMdpPermissions)>> {
    let catalog = doc.catalog()?;
    let Some(perms) = catalog.get("Perms").and_then(|p| doc.resolve_dict(p).ok()) else {
        return Ok(None);
    };
    let Some(id) = perms.get("DocMDP").and_then(Object::as_reference) else {
        return Ok(None);
    };
    let Ok(sig) = doc.resolve_dict(&Object::Reference(id)) else {
        return Ok(None);
    };
    let p = docmdp_reference(doc, &sig).unwrap_or(DocMdpPermissions::FillFormsAndSign);
    Ok(Some((id, p)))
}

/// The signature reference of a signature dictionary with this transform
/// method (`/Reference`, ISO 32000-1 Table 253), and its transform
/// parameters (empty if missing).
fn signature_reference<'a>(doc: &Document<'a>, sig: &Dict<'a>, method: &[u8]) -> Option<Dict<'a>> {
    let Ok(Object::Array(refs)) = doc.deref(sig.get("Reference")?) else {
        return None;
    };
    let reference = refs
        .iter()
        .filter_map(|r| doc.resolve_dict(r).ok())
        .find(|r| r.get_name("TransformMethod") == Some(method))?;
    Some(
        reference
            .get("TransformParams")
            .and_then(|t| doc.resolve_dict(t).ok())
            .unwrap_or_default(),
    )
}

/// The permissions of the DocMDP signature reference of a signature
/// dictionary, if it has one.
fn docmdp_reference<'a>(doc: &Document<'a>, sig: &Dict<'a>) -> Option<DocMdpPermissions> {
    let params = signature_reference(doc, sig, b"DocMDP")?;
    Some(DocMdpPermissions::from_p(integer(doc, &params, "P")))
}

/// `true` if signing the field `name` would change a field locked by an
/// existing signature (FieldMDP, ISO 32000-1 12.8.2.4). The lock is the
/// FieldMDP reference of the signature, or else the `/Lock` dictionary of
/// its field (ISO 32000-1 Table 233).
pub(crate) fn is_locked(doc: &Document<'_>, name: &str) -> Result<bool> {
    for field in signature_fields(doc)? {
        let Some(sig) = field.dict.get("V").and_then(|v| doc.resolve_dict(v).ok()) else {
            continue;
        };
        let lock = signature_reference(doc, &sig, b"FieldMDP")
            .or_else(|| field.dict.get("Lock").and_then(|l| doc.resolve_dict(l).ok()));
        if lock.is_some_and(|lock| locks(doc, &lock, name)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a lock (`/Action` + `/Fields`) covers the field `name`. A listed
/// name also covers the fields below it (`parent` covers `parent.child`).
fn locks<'a>(doc: &Document<'a>, lock: &Dict<'a>, name: &str) -> bool {
    let listed = || {
        let Some(Ok(Object::Array(fields))) = lock.get("Fields").map(|f| doc.deref(f)) else {
            return false;
        };
        fields.iter().filter_map(|f| doc.deref(f).ok()).any(|f| {
            f.as_string()
                .map(text)
                .is_some_and(|f| name == f || name.strip_prefix(f.as_str()).is_some_and(|rest| rest.starts_with('.')))
        })
    };
    match lock.get_name("Action") {
        Some(b"All") => true,
        Some(b"Include") => listed(),
        Some(b"Exclude") => !listed(),
        _ => false,
    }
}

/// The `/Lock` dictionary of a signature field, made self-contained: its
/// `/Action` and `/Fields` (indirect values resolved), to be copied into the
/// FieldMDP transform parameters of the signature that fills the field.
pub(crate) fn field_lock<'a>(doc: &Document<'a>, field: &Dict<'a>) -> Option<FieldLock> {
    let lock = field.get("Lock").and_then(|l| doc.resolve_dict(l).ok())?;
    lock_params(doc, &lock)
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

/// The `/P` of a field's lock dictionary (PDF 2.0), if any.
pub(crate) fn lock_permissions<'a>(doc: &Document<'a>, field: &Dict<'a>) -> Option<i64> {
    let lock = field.get("Lock").and_then(|l| doc.resolve_dict(l).ok())?;
    integer(doc, &lock, "P")
}

/// See [`field_lock`]; from the lock dictionary itself.
pub(crate) fn lock_params<'a>(doc: &Document<'a>, lock: &Dict<'a>) -> Option<FieldLock> {
    let action = lock
        .get_name("Action")
        .filter(|a| matches!(*a, b"All" | b"Include" | b"Exclude"))?
        .to_vec();
    let fields = match lock.get("Fields").map(|f| doc.deref(f)) {
        Some(Ok(Object::Array(items))) => Some(
            items
                .iter()
                .filter_map(|f| doc.deref(f).ok())
                .filter(|f| f.as_string().is_some())
                .map(Object::into_owned)
                .collect(),
        ),
        _ => None,
    };
    Some(FieldLock { action, fields })
}

/// See [`field_lock`].
#[derive(Debug, Clone)]
pub(crate) struct FieldLock {
    /// `All`, `Include` or `Exclude`.
    pub(crate) action: Vec<u8>,
    /// The field names (text strings), if any.
    pub(crate) fields: Option<Vec<Object<'static>>>,
}

fn integer<'a>(doc: &Document<'a>, dict: &Dict<'a>, key: &str) -> Option<i64> {
    dict.get(key).and_then(|v| doc.deref(v).ok()).and_then(|v| v.as_i64())
}

/// See [`Document::docmdp_permissions`](crate::Document::docmdp_permissions).
pub(crate) fn docmdp_permissions(doc: &Document<'_>) -> Result<Option<DocMdpPermissions>> {
    let mut found: Vec<DocMdpPermissions> = certification_signature(doc)?.map(|(_, p)| p).into_iter().collect();
    for field in signature_fields(doc)? {
        let Some(sig) = field.dict.get("V").and_then(|v| doc.resolve_dict(v).ok()) else {
            continue;
        };
        found.extend(docmdp_reference(doc, &sig));
        // PDF 2.0: a signed field whose lock dictionary sets /P.
        let lock = field.dict.get("Lock").and_then(|l| doc.resolve_dict(l).ok());
        if let Some(p) = lock.and_then(|l| integer(doc, &l, "P")) {
            found.push(DocMdpPermissions::from_p(Some(p)));
        }
    }
    Ok(found.into_iter().min_by_key(|p| p.level()))
}

/// A terminal field.
pub(crate) struct Field<'a> {
    /// Fully qualified name.
    pub(crate) name: String,
    /// The field dictionary's object, if it is indirect.
    pub(crate) id: Option<ObjId>,
    /// Field type, inherited from ancestors if needed.
    pub(crate) field_type: Option<Vec<u8>>,
    pub(crate) dict: Dict<'a>,
}

impl<'a> Field<'a> {
    /// `true` if the field holds a value (for a signature field: it is signed).
    pub(crate) fn has_value(&self, doc: &Document<'a>) -> bool {
        self.dict
            .get("V")
            .is_some_and(|v| !matches!(doc.deref(v), Ok(Object::Null) | Err(_)))
    }
}

/// All fully qualified field names (any type), used to keep new names unique.
pub(crate) fn field_names(doc: &Document<'_>) -> Result<Vec<String>> {
    let mut names = Vec::new();
    walk_fields(doc, &mut |name, _, _, _| names.push(name.to_owned()))?;
    Ok(names)
}

/// The first terminal field with this fully qualified name.
pub(crate) fn find_field<'a>(doc: &Document<'a>, name: &str) -> Result<Option<Field<'a>>> {
    let mut found = None;
    walk_fields(doc, &mut |n, field_type, dict, id| {
        if found.is_none() && n == name {
            found = Some(Field {
                name: n.to_owned(),
                id,
                field_type: field_type.map(<[u8]>::to_vec),
                dict: dict.clone(),
            });
        }
    })?;
    Ok(found)
}

fn signature_fields<'a>(doc: &Document<'a>) -> Result<Vec<Field<'a>>> {
    let mut fields = Vec::new();
    walk_fields(doc, &mut |name, field_type, dict, id| {
        if field_type == Some(&b"Sig"[..]) {
            fields.push(Field {
                name: name.to_owned(),
                id,
                field_type: field_type.map(<[u8]>::to_vec),
                dict: dict.clone(),
            });
        }
    })?;
    Ok(fields)
}

/// Callback receiving a terminal field: full name, field type, dictionary
/// and its object id (if indirect).
type FieldVisitor<'v, 'a> = dyn FnMut(&str, Option<&[u8]>, &Dict<'a>, Option<ObjId>) + 'v;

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
            visit(&name, field_type.as_deref(), &dict, obj.as_reference());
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
