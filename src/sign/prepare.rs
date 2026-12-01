//! Preparing a signature: field, widget, signature dictionary with a
//! `/Contents` placeholder, and the exact `/ByteRange`.

use super::date::pdf_date;
use super::read;
use super::{SignOptions, SignedData, SubFilter, appearance};
use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjId, Object, Stream};
use crate::page::Page;
use crate::write::{IncrementalUpdate, name, text_string, write_object};

/// Width reserved for the three `/ByteRange` numbers after the leading 0:
/// three 10-digit numbers and two spaces (files up to ~10 GB).
const BYTE_RANGE_FIELD: usize = 32;
/// Upper bound for [`SignOptions::reserved_size`] (16 MiB).
const MAX_RESERVED: usize = 1 << 24;
/// Reserved size when neither the options nor the signer give one.
pub(crate) const DEFAULT_RESERVED_SIZE: usize = 16384;
/// Widget annotation flags: Print (4) + Locked (128).
const WIDGET_FLAGS: i64 = 4 | 128;
/// AcroForm `/SigFlags`: SignaturesExist (1) + AppendOnly (2).
const SIG_FLAGS: i64 = 1 | 2;

/// A document with a new, still empty, signature: ready to be signed.
///
/// The bytes to sign are [`PreparedSignature::signed_data`]; the result is
/// written with [`PreparedSignature::embed`] (whole document) or
/// [`PreparedSignature::embed_appended`] (new revision only).
///
/// It borrows the original document bytes and owns only the new revision:
/// the original is never copied while preparing and signing.
#[derive(Debug, Clone)]
pub struct PreparedSignature<'a> {
    original: &'a [u8],
    /// The new revision, with a zero-filled placeholder.
    appended: Vec<u8>,
    byte_range: [usize; 4],
    capacity: usize,
    field_name: String,
}

impl<'a> PreparedSignature<'a> {
    /// Name of the new signature field.
    pub fn field_name(&self) -> &str {
        &self.field_name
    }

    /// The `/ByteRange`: `[0, gap start, gap end, length after the gap]`,
    /// as offsets in the whole document (original bytes included).
    pub fn byte_range(&self) -> [usize; 4] {
        self.byte_range
    }

    /// Maximum signature size in bytes.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The original document bytes (unchanged).
    pub fn original(&self) -> &'a [u8] {
        self.original
    }

    /// The new revision, with a zero-filled placeholder. The prepared
    /// document is [`PreparedSignature::original`] followed by these bytes.
    pub fn appended(&self) -> &[u8] {
        &self.appended
    }

    /// The whole prepared (still unsigned) document. This copies the
    /// original bytes.
    pub fn to_vec(&self) -> Vec<u8> {
        [self.original, &self.appended].concat()
    }

    /// The bytes covered by the signature (everything but the placeholder),
    /// without copying the document.
    pub fn signed_data(&self) -> SignedData<'_> {
        let (start, end) = self.gap_in_appended();
        SignedData::from_parts(self.original, &self.appended[..start], &self.appended[end..])
    }

    /// Writes `signature` (e.g. DER-encoded CMS) into the placeholder and
    /// returns the signed document. The remaining placeholder space stays
    /// zero-filled, as usual.
    pub fn embed(self, signature: &[u8]) -> Result<Vec<u8>> {
        let original = self.original;
        let appended = self.embed_appended(signature)?;
        let mut out = Vec::with_capacity(original.len() + appended.len());
        out.extend_from_slice(original);
        out.extend_from_slice(&appended);
        Ok(out)
    }

    /// Like [`PreparedSignature::embed`], but returns only the new revision:
    /// the bytes to append to the original document. The original is not
    /// copied.
    pub fn embed_appended(mut self, signature: &[u8]) -> Result<Vec<u8>> {
        if signature.len() > self.capacity {
            return Err(Error::InvalidInput("signature larger than the reserved space"));
        }
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let (start, _) = self.gap_in_appended();
        let digits = &mut self.appended[start + 1..]; // After '<'.
        for (pair, &b) in digits.chunks_exact_mut(2).zip(signature) {
            pair[0] = HEX[usize::from(b >> 4)];
            pair[1] = HEX[usize::from(b & 0x0F)];
        }
        Ok(self.appended)
    }

    /// The placeholder (`<` to `>` inclusive) as offsets in `appended`.
    fn gap_in_appended(&self) -> (usize, usize) {
        let base = self.original.len();
        (self.byte_range[1] - base, self.byte_range[2] - base)
    }
}

/// Prepares a new signature on `doc` as an incremental update.
///
/// Reads only the trailer, the catalog, the AcroForm and the target page.
/// Fails for repaired documents (no valid revision chain to append to) and
/// for documents whose catalog or target page is not an indirect object.
///
/// Without an explicit [`SignOptions::reserved_size`], 16384 bytes are
/// reserved (no signer is known here; [`sign`](super::sign) sizes the space
/// from the signer's estimate).
pub fn prepare<'a>(doc: &Document<'a>, options: &SignOptions) -> Result<PreparedSignature<'a>> {
    let capacity = options.reserved_size.unwrap_or(DEFAULT_RESERVED_SIZE);
    prepare_with(doc, options, options.sub_filter, capacity)
}

/// [`prepare`] with a resolved `/SubFilter` and reserved size (these
/// override the options, which are not cloned).
pub(crate) fn prepare_with<'a>(
    doc: &Document<'a>,
    options: &SignOptions,
    sub_filter: SubFilter,
    capacity: usize,
) -> Result<PreparedSignature<'a>> {
    if capacity == 0 || capacity > MAX_RESERVED {
        return Err(Error::InvalidInput(
            "reserved signature size must be between 1 byte and 16 MiB",
        ));
    }
    let mut update = IncrementalUpdate::new(doc)?;

    let existing = read::field_names(doc)?;
    let field_name = match &options.field_name {
        Some(n) if n.is_empty() || n.contains('.') => {
            return Err(Error::InvalidInput("field names must be non-empty and contain no '.'"));
        }
        Some(n) if existing.contains(n) => {
            return Err(Error::InvalidInput("a field with this name already exists"));
        }
        Some(n) => n.clone(),
        None => (1..)
            .map(|i| format!("Signature{i}"))
            .find(|n| !existing.contains(n))
            .unwrap_or_default(),
    };
    let page = doc.page(options.page)?;
    let page_id = page
        .id()
        .ok_or(Error::InvalidInput("the target page is not an indirect object"))?;
    let root_id = doc
        .trailer()
        .get("Root")
        .and_then(Object::as_reference)
        .ok_or(Error::InvalidInput("the catalog is not an indirect object"))?;

    let is_timestamp = sub_filter == SubFilter::EtsiRfc3161;
    if options.certification.is_some() {
        if is_timestamp {
            return Err(Error::InvalidInput("a document timestamp cannot certify a document"));
        }
        if read::signatures(doc)?.iter().any(|s| s.signed) {
            return Err(Error::InvalidInput(
                "a certification signature must be the first signature",
            ));
        }
    }

    let sig_id = update.allocate();
    let rect = options.rect.unwrap_or_default();
    let time = options.signing_time.unwrap_or_else(std::time::SystemTime::now);
    let appearance_stream = match (&options.appearance, options.rect) {
        (Some(look), Some(r)) if !is_timestamp => appearance::build(&mut update, r, look, default_lines(options, time)),
        _ => empty_appearance(rect),
    };
    let appearance = update.add(appearance_stream);
    let field_id = update.add(Object::Dictionary(field_dict(
        &field_name,
        sig_id,
        page_id,
        rect,
        appearance,
    )));
    add_to_page(doc, &mut update, &page, page_id, field_id);

    let mut catalog = doc.catalog()?;
    let mut catalog_changed = add_to_acroform(doc, &mut update, &mut catalog, field_id);
    if options.certification.is_some() {
        let mut perms = match catalog.get("Perms") {
            Some(p) => doc.resolve_dict(p).unwrap_or_default(),
            None => Dict::new(),
        };
        perms.insert(key("DocMDP"), Object::Reference(sig_id));
        catalog.insert(key("Perms"), Object::Dictionary(perms));
        catalog_changed = true;
    }
    if catalog_changed {
        update.set(root_id, Object::Dictionary(catalog));
    }

    let (body, contents_at, byte_range_at) = signature_body(options, sub_filter, capacity, time);
    update.set_raw(sig_id, body);
    let written = update.write_appended_with_offsets()?;
    let original = doc.data();
    let mut appended = written.appended;
    let total = original.len() + appended.len();
    // Offsets are in the whole document; the body is always in the new revision.
    let base = *written
        .body_offsets
        .get(&sig_id.number)
        .ok_or(Error::InvalidInput("signature dictionary was not written"))?;

    let gap_start = base + contents_at;
    let gap_end = gap_start + 2 + 2 * capacity;
    let byte_range = [0, gap_start, gap_end, total - gap_end];
    let numbers = format!("{} {} {}", byte_range[1], byte_range[2], byte_range[3]);
    if numbers.len() > BYTE_RANGE_FIELD {
        return Err(Error::LimitExceeded("file too large for the byte range placeholder"));
    }
    let at = base + byte_range_at - original.len();
    appended[at..at + numbers.len()].copy_from_slice(numbers.as_bytes());

    Ok(PreparedSignature {
        original,
        appended,
        byte_range,
        capacity,
        field_name,
    })
}

fn key(k: &str) -> Name<'static> {
    Name::new(k.as_bytes().to_vec())
}

fn rect_array(r: Rect) -> Object<'static> {
    Object::Array(vec![
        Object::Real(r.x0),
        Object::Real(r.y0),
        Object::Real(r.x1),
        Object::Real(r.y1),
    ])
}

/// Lines of the automatic visible appearance.
fn default_lines(options: &SignOptions, time: std::time::SystemTime) -> Vec<String> {
    let mut lines = Vec::new();
    match &options.signer_name {
        Some(n) => lines.push(format!("Digitally signed by {n}")),
        None => lines.push("Digitally signed".to_owned()),
    }
    // "D:YYYYMMDDHHmmSSZ" -> "YYYY-MM-DD HH:mm:SS UTC".
    let d = pdf_date(time);
    if d.len() >= 16 {
        lines.push(format!(
            "Date: {}-{}-{} {}:{}:{} UTC",
            &d[2..6],
            &d[6..8],
            &d[8..10],
            &d[10..12],
            &d[12..14],
            &d[14..16]
        ));
    }
    if let Some(r) = &options.reason {
        lines.push(format!("Reason: {r}"));
    }
    if let Some(l) = &options.location {
        lines.push(format!("Location: {l}"));
    }
    lines
}

/// An empty appearance stream (required by PDF/A and some viewers, even for
/// invisible signatures).
fn empty_appearance(rect: Rect) -> Object<'static> {
    let mut dict = Dict::new();
    dict.insert(key("Type"), name("XObject"));
    dict.insert(key("Subtype"), name("Form"));
    dict.insert(
        key("BBox"),
        rect_array(Rect::new(0.0, 0.0, rect.width(), rect.height())),
    );
    Object::Stream(Stream::new(dict, Vec::new()))
}

/// The merged signature field and widget annotation.
fn field_dict(field_name: &str, sig: ObjId, page: ObjId, rect: Rect, appearance: ObjId) -> Dict<'static> {
    let mut field = Dict::new();
    field.insert(key("Type"), name("Annot"));
    field.insert(key("Subtype"), name("Widget"));
    field.insert(key("FT"), name("Sig"));
    field.insert(key("T"), text_string(field_name));
    field.insert(key("V"), Object::Reference(sig));
    field.insert(key("Rect"), rect_array(rect));
    field.insert(key("F"), Object::Integer(WIDGET_FLAGS));
    field.insert(key("P"), Object::Reference(page));
    let mut ap = Dict::new();
    ap.insert(key("N"), Object::Reference(appearance));
    field.insert(key("AP"), Object::Dictionary(ap));
    field
}

/// Adds the widget to the page's `/Annots`, rewriting only what holds it:
/// the annotation array object if indirect, otherwise the page dictionary.
fn add_to_page<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    page: &Page<'a>,
    page_id: ObjId,
    field: ObjId,
) {
    let annots = page.dict().get("Annots");
    if let Some(Object::Reference(array_id)) = annots {
        if let Ok(Object::Array(mut items)) = doc.deref(&Object::Reference(*array_id)) {
            items.push(Object::Reference(field));
            update.set(*array_id, Object::Array(items));
            return;
        }
    }
    let mut items = match annots {
        Some(Object::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    items.push(Object::Reference(field));
    let mut dict = page.dict().clone();
    dict.insert(key("Annots"), Object::Array(items));
    update.set(page_id, Object::Dictionary(dict));
}

/// Registers the field in the AcroForm (creating it if needed) and sets
/// `/SigFlags`. Returns `true` if `catalog` was modified (the caller then
/// writes it).
fn add_to_acroform<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    catalog: &mut Dict<'a>,
    field: ObjId,
) -> bool {
    match catalog.get("AcroForm").cloned() {
        Some(Object::Reference(form_id)) => {
            if let Ok(mut form) = doc.resolve_dict(&Object::Reference(form_id)) {
                register(doc, update, &mut form, field);
                update.set(form_id, Object::Dictionary(form));
                return false;
            }
            // Dangling reference: replace it with a new AcroForm.
            new_acroform(update, catalog, field);
        }
        Some(Object::Dictionary(mut form)) => {
            register(doc, update, &mut form, field);
            catalog.insert(key("AcroForm"), Object::Dictionary(form));
        }
        _ => new_acroform(update, catalog, field),
    }
    true
}

fn new_acroform<'a>(update: &mut IncrementalUpdate<'_, 'a>, catalog: &mut Dict<'a>, field: ObjId) {
    let mut form = Dict::new();
    form.insert(key("Fields"), Object::Array(vec![Object::Reference(field)]));
    form.insert(key("SigFlags"), Object::Integer(SIG_FLAGS));
    let form_id = update.add(Object::Dictionary(form));
    catalog.insert(key("AcroForm"), Object::Reference(form_id));
}

/// Appends the field to `/Fields` (rewriting the array object if indirect)
/// and sets the signature flags.
fn register<'a>(doc: &Document<'a>, update: &mut IncrementalUpdate<'_, 'a>, form: &mut Dict<'a>, field: ObjId) {
    let fields = form.get("Fields").cloned();
    match fields {
        Some(Object::Reference(array_id)) => match doc.deref(&Object::Reference(array_id)) {
            Ok(Object::Array(mut items)) => {
                items.push(Object::Reference(field));
                update.set(array_id, Object::Array(items));
            }
            _ => form.insert(key("Fields"), Object::Array(vec![Object::Reference(field)])),
        },
        Some(Object::Array(mut items)) => {
            items.push(Object::Reference(field));
            form.insert(key("Fields"), Object::Array(items));
        }
        _ => form.insert(key("Fields"), Object::Array(vec![Object::Reference(field)])),
    }
    let flags = form.get_i64("SigFlags").unwrap_or(0) | SIG_FLAGS;
    form.insert(key("SigFlags"), Object::Integer(flags));
}

/// Serializes the signature dictionary with fixed-size placeholders.
/// Returns the body and the offsets (within it) of the `/Contents` `<` and
/// of the byte range field.
fn signature_body(
    options: &SignOptions,
    sub_filter: SubFilter,
    capacity: usize,
    time: std::time::SystemTime,
) -> (Vec<u8>, usize, usize) {
    let is_timestamp = sub_filter == SubFilter::EtsiRfc3161;
    let mut b = Vec::with_capacity(2 * capacity + 512);
    b.extend_from_slice(if is_timestamp {
        b"<< /Type /DocTimeStamp /Filter /Adobe.PPKLite /SubFilter "
    } else {
        b"<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter "
    });
    write_object(&mut b, &name(sub_filter.name()));
    b.extend_from_slice(b" /ByteRange [0 ");
    let byte_range_at = b.len();
    b.extend(std::iter::repeat_n(b' ', BYTE_RANGE_FIELD));
    b.extend_from_slice(b"] /Contents ");
    let contents_at = b.len();
    b.push(b'<');
    b.extend(std::iter::repeat_n(b'0', 2 * capacity));
    b.push(b'>');
    if is_timestamp {
        // Document timestamps carry no signer metadata.
        b.extend_from_slice(b" >>");
        return (b, contents_at, byte_range_at);
    }
    if let Some(p) = options.certification {
        b.extend_from_slice(
            format!(
                " /Reference [<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P {} /V /1.2 >> >>]",
                p.level()
            )
            .as_bytes(),
        );
    }
    let entries = [
        ("M", Some(pdf_date(time))),
        ("Name", options.signer_name.clone()),
        ("Reason", options.reason.clone()),
        ("Location", options.location.clone()),
        ("ContactInfo", options.contact_info.clone()),
    ];
    for (k, v) in entries {
        if let Some(v) = v {
            b.extend_from_slice(format!(" /{k} ").as_bytes());
            write_object(&mut b, &text_string(&v));
        }
    }
    b.extend_from_slice(b" >>");
    (b, contents_at, byte_range_at)
}
