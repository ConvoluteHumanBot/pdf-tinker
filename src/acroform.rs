//! The AcroForm field tree and the restrictions signatures put on changing
//! it (DocMDP, FieldMDP), shared by signing and form filling.

use std::collections::HashSet;

use crate::document::Document;
use crate::error::Result;
use crate::object::{Dict, Name, ObjId, Object};

/// Maximum depth of the AcroForm field tree.
const MAX_FIELD_DEPTH: usize = 32;

/// Changes allowed after a certification signature (DocMDP, ISO 32000-1
/// 12.8.2.2). A certification signature must be the first signature.
///
/// Signing honours them (see [`Document::docmdp_permissions`]): with
/// [`DocMdpPermissions::NoChanges`] no further signature can be added,
/// only document timestamps and validation data (ISO 32000-2 Table 257:
/// updates that only add a DSS or document timestamps are not changes).
/// The other levels allow signing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DocMdpPermissions {
    /// No changes at all (P = 1).
    NoChanges,
    /// Filling in forms, instantiating page templates and signing (P = 2).
    FillFormsAndSign,
    /// As above, plus annotations (P = 3).
    FillFormsSignAndAnnotate,
}

impl DocMdpPermissions {
    pub(crate) fn level(self) -> u8 {
        match self {
            DocMdpPermissions::NoChanges => 1,
            DocMdpPermissions::FillFormsAndSign => 2,
            DocMdpPermissions::FillFormsSignAndAnnotate => 3,
        }
    }

    /// From a `/P` value: absent means 2 (the default); values other than
    /// 1, 2 and 3 are invalid and read as the most restrictive, 1.
    pub(crate) fn from_p(p: Option<i64>) -> Self {
        match p {
            None | Some(2) => DocMdpPermissions::FillFormsAndSign,
            Some(3) => DocMdpPermissions::FillFormsSignAndAnnotate,
            Some(_) => DocMdpPermissions::NoChanges,
        }
    }
}

/// The signature dictionary named by the catalog's `/Perms /DocMDP` and its
/// permissions (`/P` of its DocMDP reference, default 2).
pub(crate) fn certification_signature(doc: &Document<'_>) -> Result<Option<(ObjId, DocMdpPermissions)>> {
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
pub(crate) fn docmdp_reference<'a>(doc: &Document<'a>, sig: &Dict<'a>) -> Option<DocMdpPermissions> {
    let params = signature_reference(doc, sig, b"DocMDP")?;
    Some(DocMdpPermissions::from_p(integer(doc, &params, "P")))
}

/// `true` if changing the field `name` would change a field locked by an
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
#[cfg(feature = "sign")]
pub(crate) fn field_lock<'a>(doc: &Document<'a>, field: &Dict<'a>) -> Option<FieldLock> {
    let lock = field.get("Lock").and_then(|l| doc.resolve_dict(l).ok())?;
    lock_params(doc, &lock)
}

/// The `/P` of a field's lock dictionary (PDF 2.0), if any.
#[cfg(feature = "sign")]
pub(crate) fn lock_permissions<'a>(doc: &Document<'a>, field: &Dict<'a>) -> Option<i64> {
    let lock = field.get("Lock").and_then(|l| doc.resolve_dict(l).ok())?;
    integer(doc, &lock, "P")
}

/// See [`field_lock`]; from the lock dictionary itself.
#[cfg(feature = "sign")]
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
#[cfg(feature = "sign")]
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

/// The changes the document's signatures still permit; the most restrictive
/// of the certification signature (`/Perms /DocMDP`), the DocMDP references
/// of signatures, and the `/Lock /P` of signed fields (PDF 2.0).
pub(crate) fn docmdp_permissions(doc: &Document<'_>) -> Result<Option<DocMdpPermissions>> {
    docmdp_permissions_in(doc, &signature_fields(doc)?)
}

/// [`docmdp_permissions`] from terminal fields the caller already collected
/// ([`fields`]; only signature fields are read), to walk the tree once.
pub(crate) fn docmdp_permissions_in<'a>(doc: &Document<'a>, fields: &[Field<'a>]) -> Result<Option<DocMdpPermissions>> {
    let mut found: Vec<DocMdpPermissions> = certification_signature(doc)?.map(|(_, p)| p).into_iter().collect();
    let signature_fields = fields.iter().filter(|f| f.field_type.as_deref() == Some(&b"Sig"[..]));
    for field in signature_fields {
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

/// Field attributes a terminal field inherits from its ancestors when it
/// does not set them itself (ISO 32000-1 Tables 220, 222 and 229, and
/// `/RV`, Table 222).
pub(crate) const INHERITABLE: [&str; 8] = ["FT", "Ff", "V", "DV", "DA", "Q", "MaxLen", "RV"];

/// A terminal field.
pub(crate) struct Field<'a> {
    /// Fully qualified name.
    pub(crate) name: String,
    /// The field dictionary's object, if it is indirect.
    pub(crate) id: Option<ObjId>,
    /// Field type, inherited from ancestors if needed.
    pub(crate) field_type: Option<Vec<u8>>,
    pub(crate) dict: Dict<'a>,
    /// The [`INHERITABLE`] entries of the nearest ancestor that sets each
    /// (unresolved), whether or not the field sets them too: use
    /// [`Field::get`].
    #[cfg_attr(not(feature = "form"), allow(dead_code))]
    pub(crate) inherited: Dict<'a>,
    /// The field's kids without `/T`: its widget annotations. Empty when
    /// the field dictionary is itself the widget (merged).
    #[cfg_attr(not(feature = "form"), allow(dead_code))]
    pub(crate) widget_kids: Vec<Object<'a>>,
}

impl<'a> Field<'a> {
    /// `true` if the field holds a value (for a signature field: it is signed).
    #[cfg(feature = "sign")]
    pub(crate) fn has_value(&self, doc: &Document<'a>) -> bool {
        self.dict
            .get("V")
            .is_some_and(|v| !matches!(doc.deref(v), Ok(Object::Null) | Err(_)))
    }

    /// An entry of the field, or inherited from its ancestors if the entry
    /// is inheritable.
    #[cfg_attr(not(feature = "form"), allow(dead_code))]
    pub(crate) fn get(&self, key: &str) -> Option<&Object<'a>> {
        self.dict.get(key).or_else(|| self.inherited.get(key))
    }
}

/// The first terminal field with this fully qualified name.
#[cfg(feature = "sign")]
pub(crate) fn find_field<'a>(doc: &Document<'a>, name: &str) -> Result<Option<Field<'a>>> {
    let mut found = None;
    walk_fields(doc, &mut |field| {
        if found.is_none() && field.name == name {
            found = Some(field);
        }
    })?;
    Ok(found)
}

/// Every terminal field, in the order of the field tree.
pub(crate) fn fields<'a>(doc: &Document<'a>) -> Result<Vec<Field<'a>>> {
    let mut fields = Vec::new();
    walk_fields(doc, &mut |field| fields.push(field))?;
    Ok(fields)
}

/// Every terminal signature field (`/FT /Sig`, possibly inherited).
pub(crate) fn signature_fields<'a>(doc: &Document<'a>) -> Result<Vec<Field<'a>>> {
    let mut fields = Vec::new();
    walk_fields(doc, &mut |field| {
        if field.field_type.as_deref() == Some(&b"Sig"[..]) {
            fields.push(field);
        }
    })?;
    Ok(fields)
}

/// Callback receiving each terminal field.
type FieldVisitor<'v, 'a> = dyn FnMut(Field<'a>) + 'v;

/// Visits every terminal field of the AcroForm with its full name,
/// (inherited) field type and inherited attributes.
fn walk_fields<'a>(doc: &Document<'a>, visit: &mut FieldVisitor<'_, 'a>) -> Result<()> {
    let catalog = doc.catalog()?;
    let Some(acroform) = catalog.get("AcroForm").and_then(|a| doc.resolve_dict(a).ok()) else {
        return Ok(());
    };
    let Some(Ok(Object::Array(fields))) = acroform.get("Fields").map(|f| doc.deref(f)) else {
        return Ok(());
    };
    let mut visited: HashSet<ObjId> = HashSet::new();
    // (field reference, parent full name, inherited entries, depth)
    let mut stack: Vec<(Object<'a>, String, Dict<'a>, usize)> = fields
        .into_iter()
        .rev()
        .map(|f| (f, String::new(), Dict::new(), 0))
        .collect();
    while let Some((obj, parent, inherited, depth)) = stack.pop() {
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
        let field_type = dict
            .get_name("FT")
            .or_else(|| inherited.get_name("FT"))
            .map(<[u8]>::to_vec);
        // Kids that have their own /T are child fields; kids without /T are
        // just widgets of this field.
        let kids: Vec<Object<'a>> = match dict.get("Kids").map(|k| doc.deref(k)) {
            Some(Ok(Object::Array(kids))) => kids,
            _ => Vec::new(),
        };
        let (child_fields, widget_kids): (Vec<Object<'a>>, Vec<Object<'a>>) = kids
            .into_iter()
            .partition(|k| doc.resolve_dict(k).is_ok_and(|d| d.contains_key("T")));
        if child_fields.is_empty() {
            visit(Field {
                name,
                id: obj.as_reference(),
                field_type,
                dict,
                inherited,
                widget_kids,
            });
        } else {
            // What this field sets overrides what its ancestors set.
            let mut passed = inherited;
            for key in INHERITABLE {
                if let Some(value) = dict.get(key) {
                    passed.insert(Name::new(key.as_bytes().to_vec()), value.clone());
                }
            }
            for kid in child_fields.into_iter().rev() {
                stack.push((kid, name.clone(), passed.clone(), depth + 1));
            }
        }
    }
    Ok(())
}

/// A PDF text string as a Rust string (PDFDocEncoding or UTF-16, lossy).
pub(crate) fn text(bytes: &[u8]) -> String {
    crate::object::PdfString::new(bytes).to_text_lossy()
}
