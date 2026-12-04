//! Preparing a signature: field, widget, signature dictionary with a
//! `/Contents` placeholder, and the exact `/ByteRange`.

use std::collections::HashMap;

use super::date::pdf_date;
use super::{DocMdpPermissions, SignOptions, SignedData, SubFilter, appearance};
use super::{read, seed};
use crate::acroform;
use crate::appearance::pdfa::pdfua_part;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;
use crate::object::{Dict, Name, ObjId, Object, Stream};
use crate::page::Page;
use crate::tagged::{Structure, set_structure_tab_order};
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
/// Reads only the trailer, the catalog, the AcroForm and the target page
/// (or the existing field and its widgets, see
/// [`SignOptions::create_field`]). Fails for repaired documents (no valid revision chain to append to) and
/// for documents whose catalog or target page is not an indirect object.
///
/// The document's permissions are honoured
/// ([`Document::docmdp_permissions`]): a certified document that permits
/// no changes accepts only document timestamps ([`Error::NotPermitted`]),
/// and a certification must be the document's first signature.
///
/// When filling an existing field, its seed value (`/SV`, see
/// [`SeedValue`](super::SeedValue)) is honoured as far as the signature
/// dictionary and the document go (handler, encoding, reasons, MDP, legal
/// attestations, locking, named appearances); its signer constraints
/// (certificate, digest, timestamp, revocation information, signature
/// policy) are the caller's to meet here, since no signer is known: [`sign`](super::sign)
/// and `pades::sign` check them.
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
    // The field tree, walked once: new names and the DocMDP permissions.
    let fields = acroform::fields(doc)?;

    let target = if options.create_field {
        // ISO 32000-2 12.7.5.5: in PDF 2.0, "signature fields shall never
        // refer to more than one annotation" (PDF 1.x allows it).
        if !options.additional_widgets.is_empty() && read::is_pdf_2(doc) {
            return Err(Error::InvalidInput(
                "PDF 2.0 signature fields have a single widget (ISO 32000-2 12.7.5.5): \
                 sign once per place instead of using additional widgets",
            ));
        }
        let name = new_field_name(&fields, options)?;
        // ISO 14289-1 7.18.1: a visible field's tooltip is its accessible
        // name (zero-size widgets are not checked, as veraPDF reads it).
        let visible = sub_filter != SubFilter::EtsiRfc3161
            && (options.rect.is_some_and(has_area) || !options.additional_widgets.is_empty());
        let blank = options.tooltip.as_deref().is_none_or(|t| t.trim().is_empty());
        if visible && blank && pdfua_part(doc).is_some() {
            return Err(Error::InvalidInput(
                "PDF/UA needs a tooltip on a visible signature field: set SignOptions::tooltip",
            ));
        }
        let page = doc.page(options.page)?;
        let page_id = page
            .id()
            .ok_or(Error::InvalidInput("the target page is not an indirect object"))?;
        Target::New(name, page, page_id)
    } else {
        Target::Existing(existing_field(doc, options)?)
    };
    let field_name = match &target {
        Target::New(name, ..) => name.clone(),
        Target::Existing(field) => field.name.clone(),
    };
    let root_id = doc
        .trailer()
        .get("Root")
        .and_then(Object::as_reference)
        .ok_or(Error::InvalidInput("the catalog is not an indirect object"))?;

    let is_timestamp = sub_filter == SubFilter::EtsiRfc3161;
    let permitted = acroform::docmdp_permissions_in(doc, &fields)?;
    if options.certification.is_some() {
        if is_timestamp {
            return Err(Error::InvalidInput("a document timestamp cannot certify a document"));
        }
        // ISO 32000-1 12.8.2.2.1: one certification, the first signed field.
        if permitted.is_some() || read::signatures(doc)?.iter().any(|s| s.signed) {
            return Err(Error::InvalidInput(
                "a certification signature must be the first signature",
            ));
        }
    }
    // DocMDP (ISO 32000-1 12.8.2.2.2): P = 1 forbids any change, so a new
    // signature would invalidate the certification. P = 2 and 3 permit
    // signing. Document timestamps are always allowed: ISO 32000-2 Table 257
    // does not count updates that only add a DSS or document timestamps.
    if permitted == Some(DocMdpPermissions::NoChanges) && !is_timestamp {
        return Err(Error::NotPermitted(
            "the certification signature permits no changes (DocMDP P = 1): only document timestamps \
             and validation data can be added",
        ));
    }
    // The seed value of an existing field (ISO 32000-2 12.7.5.5): the
    // constraints about the signature dictionary and the document.
    let (seed, lock_p) = match &target {
        Target::Existing(field) => (
            seed::of_field(doc, &field.dict),
            acroform::lock_permissions(doc, &field.dict),
        ),
        Target::New(..) => (None, None),
    };
    let plan = seed::plan(seed.as_ref(), options, sub_filter, lock_p)?;
    let adjusted;
    let options = if plan.omit_reason && options.reason.is_some() {
        adjusted = SignOptions {
            reason: None,
            ..options.clone()
        };
        &adjusted
    } else {
        options
    };

    let sig_id = update.allocate();
    let time = options.signing_time.unwrap_or_else(std::time::SystemTime::now);
    let mut catalog = doc.catalog()?;
    // The lock the signature carries as a FieldMDP reference.
    // The structure tree is written last (a direct root rewrites the catalog).
    let mut structure = None;
    let (mut catalog_changed, lock) = match target {
        Target::Existing(ref field) => {
            // A document timestamp never gets an appearance.
            let appearance = options.appearance.as_ref().filter(|_| !is_timestamp);
            let lock = fill_field(doc, &mut update, field, appearance, sig_id, plan.lock)?;
            (
                set_sig_flags(doc, &mut update, &mut catalog),
                lock.filter(|_| !is_timestamp),
            )
        }
        Target::New(ref name, ref page, page_id) => {
            // `plan` refuses to lock with a document timestamp.
            let lock_id = plan.lock.then(|| update.add(Object::Dictionary(new_lock())));
            // Visible widgets join the logical structure of tagged documents.
            // Invisible ones never do, so the structure (whose parent tree
            // can be large) is read only when a widget has an area.
            let visible = !is_timestamp
                && (options.rect.is_some_and(has_area) || options.additional_widgets.iter().any(|w| has_area(w.rect)));
            structure = if visible { Structure::load(doc) } else { None };
            let new = NewField {
                name,
                sig_id,
                lock: lock_id,
            };
            let field_id = if is_timestamp {
                timestamp_field(doc, &mut update, options, &new, (page, page_id))?
            } else if options.additional_widgets.is_empty() {
                single_widget_field(doc, &mut update, options, &new, (page, page_id), structure.as_mut())?
            } else {
                multi_widget_field(doc, &mut update, options, &new, (page, page_id), structure.as_mut())?
            };
            let lock = lock_id.and_then(|_| acroform::lock_params(doc, &new_lock()));
            (add_to_acroform(doc, &mut update, &mut catalog, field_id), lock)
        }
    };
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
    if let Some(structure) = structure {
        structure.write(&mut update);
    }

    let (body, contents_at, byte_range_at) =
        signature_body(options, sub_filter, capacity, time, lock.as_ref(), root_id);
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

/// Where the signature goes.
enum Target<'a> {
    /// A new field: its name and page.
    New(String, Page<'a>, ObjId),
    /// An existing, unsigned signature field.
    Existing(acroform::Field<'a>),
}

/// The name of a new field: [`SignOptions::field_name`], which must be
/// free, or the first free `SignatureN`.
fn new_field_name(fields: &[acroform::Field<'_>], options: &SignOptions) -> Result<String> {
    let existing: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    match &options.field_name {
        Some(n) if n.is_empty() || n.contains('.') => {
            Err(Error::InvalidInput("field names must be non-empty and contain no '.'"))
        }
        Some(n) if existing.contains(&n.as_str()) => Err(Error::InvalidInput("a field with this name already exists")),
        Some(n) => Ok(n.clone()),
        None => Ok((1..)
            .map(|i| format!("Signature{i}"))
            .find(|n| !existing.contains(&n.as_str()))
            .unwrap_or_default()),
    }
}

/// The existing field named by [`SignOptions::field_name`]: it must be an
/// unsigned signature field that no earlier signature locks.
fn existing_field<'a>(doc: &Document<'a>, options: &SignOptions) -> Result<acroform::Field<'a>> {
    if options.rect.is_some() || !options.additional_widgets.is_empty() {
        return Err(Error::InvalidInput(
            "an existing field keeps its widgets: rect and additional widgets are only for new fields",
        ));
    }
    if options.tooltip.is_some() {
        return Err(Error::InvalidInput(
            "an existing field keeps its tooltip: a tooltip is only for new fields",
        ));
    }
    let name = options
        .field_name
        .as_deref()
        .ok_or(Error::InvalidInput("signing an existing field needs its name"))?;
    let field = acroform::find_field(doc, name)?.ok_or(Error::InvalidInput("no field with this name"))?;
    if field.field_type.as_deref() != Some(&b"Sig"[..]) {
        return Err(Error::InvalidInput("the field is not a signature field"));
    }
    if field.has_value(doc) {
        return Err(Error::InvalidInput("the signature field is already signed"));
    }
    if field.id.is_none() {
        return Err(Error::InvalidInput("the signature field is not an indirect object"));
    }
    // ISO 32000-1 12.8.2.4: filling the field would change a locked field.
    if acroform::is_locked(doc, &field.name)? {
        return Err(Error::NotPermitted(
            "the field is locked by an earlier signature (FieldMDP)",
        ));
    }
    Ok(field)
}

/// Fills an existing signature field: sets `/V` and, with an appearance,
/// gives every widget of the field (itself if merged, or its `/Kids`
/// without `/T`) that appearance sized to its own `/Rect`. Zero-size
/// widgets and, without an appearance, all widgets are left untouched.
/// With `lock`, the field's lock dictionary locks the document
/// ([`lock_field`]). Returns the field's lock, if any.
fn fill_field<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    field: &acroform::Field<'a>,
    appearance: Option<&appearance::Appearance>,
    sig_id: ObjId,
    lock: bool,
) -> Result<Option<acroform::FieldLock>> {
    let field_id = field
        .id
        .ok_or(Error::InvalidInput("the signature field is not an indirect object"))?;
    let mut dict = field.dict.clone();
    dict.insert(key("V"), Object::Reference(sig_id));
    let lock = if lock {
        lock_field(doc, update, &mut dict)
    } else {
        acroform::field_lock(doc, &field.dict)
    };
    if let Some(look) = appearance {
        let mut looks = Looks {
            look,
            shared: appearance::Shared::for_document(doc),
            by_size: HashMap::new(),
        };
        match dict.get("Kids").cloned() {
            None => {
                looks.apply(doc, update, &mut dict, Some(field_id))?;
            }
            Some(kids) => {
                let (array_id, mut items) = match kids {
                    Object::Reference(id) => match doc.deref(&kids) {
                        Ok(Object::Array(items)) => (Some(id), items),
                        _ => (None, Vec::new()),
                    },
                    Object::Array(items) => (None, items),
                    _ => (None, Vec::new()),
                };
                let mut direct_changed = false;
                for kid in &mut items {
                    match kid {
                        Object::Reference(id) => {
                            if let Ok(mut widget) = doc.resolve_dict(&Object::Reference(*id)) {
                                if !widget.contains_key("T") && looks.apply(doc, update, &mut widget, Some(*id))? {
                                    update.set(*id, Object::Dictionary(widget));
                                }
                            }
                        }
                        Object::Dictionary(widget) if !widget.contains_key("T") => {
                            direct_changed |= looks.apply(doc, update, widget, None)?;
                        }
                        _ => {}
                    }
                }
                if direct_changed {
                    match array_id {
                        Some(id) => update.set(id, Object::Array(items)),
                        None => dict.insert(key("Kids"), Object::Array(items)),
                    }
                }
            }
        }
    }
    update.set(field_id, Object::Dictionary(dict));
    Ok(lock)
}

/// A new lock dictionary that locks the document: all fields, and no
/// changes at all after the signature (`/P 1`, PDF 2.0).
fn new_lock() -> Dict<'static> {
    let mut lock = Dict::new();
    lock.insert(key("Type"), name("SigFieldLock"));
    lock.insert(key("Action"), name("All"));
    lock.insert(key("P"), Object::Integer(1));
    lock
}

/// Makes the field's signature lock the document (ISO 32000-2 Table 236:
/// `/P 1` in the field's lock dictionary, whose permissions apply to every
/// change after the signature). An existing lock keeps its `/Action` and
/// `/Fields`; a missing or unusable one is replaced by [`new_lock`]. The
/// lock dictionary stays an indirect object, as Table 235 requires.
/// Returns the lock for the FieldMDP reference.
fn lock_field<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    field: &mut Dict<'a>,
) -> Option<acroform::FieldLock> {
    let current = field.get("Lock").cloned();
    let existing = current
        .as_ref()
        .and_then(|l| doc.resolve_dict(l).ok())
        .filter(|l| acroform::lock_params(doc, l).is_some());
    let lock = match (current, existing) {
        (Some(Object::Reference(id)), Some(mut lock)) => {
            if acroform::lock_permissions(doc, field) != Some(1) {
                lock.insert(key("P"), Object::Integer(1));
                update.set(id, Object::Dictionary(lock.clone()));
            }
            lock
        }
        (_, existing) => {
            // Direct (made indirect), unusable or missing.
            let mut lock = match existing {
                Some(lock) => lock,
                None => new_lock(),
            };
            lock.insert(key("P"), Object::Integer(1));
            let id = update.add(Object::Dictionary(lock.clone()));
            field.insert(key("Lock"), Object::Reference(id));
            lock
        }
    };
    acroform::lock_params(doc, &lock)
}

/// Appearances for the widgets of an existing field: one stream per size
/// and rotation, the image and the font stored once.
struct Looks<'l> {
    look: &'l appearance::Appearance,
    shared: appearance::Shared,
    by_size: HashMap<(u64, u64, i32), ObjId>,
}

impl Looks<'_> {
    /// Sets the widget's `/AP` to the appearance sized to its `/Rect` and
    /// turned upright ([`widget_rotation`]). `widget_id` is the widget's
    /// object, if indirect. Returns `false` (and leaves it alone) for
    /// zero-size widgets.
    fn apply<'a>(
        &mut self,
        doc: &Document<'a>,
        update: &mut IncrementalUpdate<'_, 'a>,
        widget: &mut Dict<'a>,
        widget_id: Option<ObjId>,
    ) -> Result<bool> {
        let Some(rect) = widget_rect(doc, widget) else {
            return Ok(false);
        };
        let rotation = widget_rotation(doc, widget, widget_id);
        let size = (rect.width().to_bits(), rect.height().to_bits(), rotation);
        let id = match self.by_size.get(&size) {
            Some(&id) => id,
            None => {
                let stream = appearance::build(update, rect, rotation, self.look, &mut self.shared)?;
                let id = update.add(stream);
                self.by_size.insert(size, id);
                id
            }
        };
        let mut ap = Dict::new();
        ap.insert(key("N"), Object::Reference(id));
        widget.insert(key("AP"), Object::Dictionary(ap));
        Ok(true)
    }
}

/// The rotation an existing widget's appearance needs to look upright: the
/// widget's own `/MK /R` (ISO 32000-1 Table 189, counterclockwise relative
/// to the page) when it is a multiple of 90, otherwise the `/Rotate` of its
/// page (found through `/P`, or by the page's `/Annots` listing
/// `widget_id`; 0 if neither finds it).
fn widget_rotation<'a>(doc: &Document<'a>, widget: &Dict<'a>, widget_id: Option<ObjId>) -> i32 {
    let mk_rotation = widget
        .get("MK")
        .and_then(|mk| doc.resolve_dict(mk).ok())
        .and_then(|mk| doc.deref(mk.get("R")?).ok()?.as_i64())
        .filter(|r| r % 90 == 0);
    if let Some(r) = mk_rotation {
        return crate::appearance::normalize_rotation(r);
    }
    let page_ref = widget.get("P").and_then(Object::as_reference);
    let lists_widget = |page: &Page<'a>| {
        let Some(id) = widget_id else { return false };
        match page.dict().get("Annots").map(|a| doc.deref(a)) {
            Some(Ok(Object::Array(items))) => items.contains(&Object::Reference(id)),
            _ => false,
        }
    };
    doc.pages()
        .flatten()
        .find(|page| (page_ref.is_some() && page.id() == page_ref) || lists_widget(page))
        .map_or(0, |page| page.rotation())
}

/// A widget's `/Rect`, if it has a non-zero area.
fn widget_rect<'a>(doc: &Document<'a>, widget: &Dict<'a>) -> Option<Rect> {
    let Ok(Object::Array(r)) = doc.deref(widget.get("Rect")?) else {
        return None;
    };
    let n: Vec<f64> = r.iter().filter_map(|v| doc.deref(v).ok()?.as_f64()).collect();
    let [x0, y0, x1, y1] = n[..] else { return None };
    let rect = Rect::new(x0, y0, x1, y1);
    (rect.width() > 0.0 && rect.height() > 0.0 && rect.width().is_finite() && rect.height().is_finite()).then_some(rect)
}

/// Sets the AcroForm `/SigFlags` for an existing field, writing the
/// AcroForm only if they change. Returns `true` if `catalog` was modified.
fn set_sig_flags<'a>(doc: &Document<'a>, update: &mut IncrementalUpdate<'_, 'a>, catalog: &mut Dict<'a>) -> bool {
    let set = |form: &mut Dict<'a>| {
        let flags = form
            .get("SigFlags")
            .and_then(|f| doc.deref(f).ok())
            .and_then(|f| f.as_i64())
            .unwrap_or(0);
        if flags & SIG_FLAGS == SIG_FLAGS {
            return false;
        }
        form.insert(key("SigFlags"), Object::Integer(flags | SIG_FLAGS));
        true
    };
    match catalog.get("AcroForm").cloned() {
        Some(Object::Reference(id)) => {
            if let Ok(mut form) = doc.resolve_dict(&Object::Reference(id)) {
                if set(&mut form) {
                    update.set(id, Object::Dictionary(form));
                }
            }
            false
        }
        Some(Object::Dictionary(mut form)) => {
            let changed = set(&mut form);
            if changed {
                catalog.insert(key("AcroForm"), Object::Dictionary(form));
            }
            changed
        }
        // The field was found through the AcroForm, so this does not happen.
        _ => false,
    }
}

/// A new signature field: its name, signature dictionary and lock
/// dictionary (if any).
struct NewField<'n> {
    name: &'n str,
    sig_id: ObjId,
    lock: Option<ObjId>,
}

/// Whether a widget rectangle has an area (a visible widget).
fn has_area(r: Rect) -> bool {
    r.width() != 0.0 && r.height() != 0.0
}

/// A new document timestamp field: a zero-size widget without `/AP`, only
/// the data needed to add a document timestamp, so validators see an LTA
/// update, not a form change (ISO 32000-2 Table 257). PDF/A-2/3 exempt
/// zero-size annotations from the `/AP` requirement.
fn timestamp_field<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    options: &SignOptions,
    new: &NewField<'_>,
    (page, page_id): (&Page<'a>, ObjId),
) -> Result<ObjId> {
    if !options.additional_widgets.is_empty() {
        return Err(Error::InvalidInput("a document timestamp has no appearance"));
    }
    let field = field_dict(options, new, page_id, Rect::default(), None);
    let field_id = update.add(Object::Dictionary(field));
    add_to_page(doc, update, page, page_id, &[field_id], false);
    Ok(field_id)
}

/// A new field with one widget: a merged field and widget dictionary. In a
/// tagged document a visible widget gets a structure element.
fn single_widget_field<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    options: &SignOptions,
    new: &NewField<'_>,
    (page, page_id): (&Page<'a>, ObjId),
    structure: Option<&mut Structure<'a>>,
) -> Result<ObjId> {
    let rect = options.rect.unwrap_or_default();
    let mut shared = appearance::Shared::for_document(doc);
    let appearance_stream = match (&options.appearance, options.rect) {
        (Some(look), Some(r)) => appearance::build(update, r, page.rotation(), look, &mut shared)?,
        _ => empty_appearance(rect),
    };
    let appearance = update.add(appearance_stream);
    let field_id = update.allocate();
    let mut field = field_dict(options, new, page_id, rect, Some(appearance));
    let tagged = match structure.filter(|_| has_area(rect)) {
        Some(structure) => {
            if let Some(k) = structure.added(doc, update, page_id, field_id) {
                field.insert(key("StructParent"), Object::Integer(k));
            }
            true
        }
        None => false,
    };
    update.set(field_id, Object::Dictionary(field));
    add_to_page(doc, update, page, page_id, &[field_id], tagged);
    Ok(field_id)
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
fn field_dict(
    options: &SignOptions,
    new: &NewField<'_>,
    page: ObjId,
    rect: Rect,
    appearance: Option<ObjId>,
) -> Dict<'static> {
    let mut field = Dict::new();
    field.insert(key("Type"), name("Annot"));
    field.insert(key("Subtype"), name("Widget"));
    field.insert(key("FT"), name("Sig"));
    field.insert(key("T"), text_string(new.name));
    if let Some(tooltip) = &options.tooltip {
        field.insert(key("TU"), text_string(tooltip));
    }
    field.insert(key("V"), Object::Reference(new.sig_id));
    // Then the widget entries after /Type and /Subtype (same key order as always).
    for (k, v) in widget_dict(page, rect, appearance).iter().skip(2) {
        field.insert(k.clone(), v.clone());
    }
    if let Some(lock) = new.lock {
        field.insert(key("Lock"), Object::Reference(lock));
    }
    field
}

/// A widget annotation (one appearance of the signature), with an `/AP`
/// unless `appearance` is `None`.
fn widget_dict(page: ObjId, rect: Rect, appearance: Option<ObjId>) -> Dict<'static> {
    let mut widget = Dict::new();
    widget.insert(key("Type"), name("Annot"));
    widget.insert(key("Subtype"), name("Widget"));
    widget.insert(key("Rect"), rect_array(rect));
    widget.insert(key("F"), Object::Integer(WIDGET_FLAGS));
    widget.insert(key("P"), Object::Reference(page));
    if let Some(appearance) = appearance {
        let mut ap = Dict::new();
        ap.insert(key("N"), Object::Reference(appearance));
        widget.insert(key("AP"), Object::Dictionary(ap));
    }
    widget
}

/// A signature field shown in several places: the field dictionary holds
/// the signature (`/V`) and one widget per place in `/Kids` (ISO 32000-1
/// 12.5.6.19 and 12.7.3.1: a field may have several widget annotations).
/// The first widget is [`SignOptions::page`] / [`SignOptions::rect`], then
/// [`SignOptions::additional_widgets`]. Appearances of the same size, and
/// the image and the font, are written once and shared. Returns the field id.
fn multi_widget_field<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    options: &SignOptions,
    new: &NewField<'_>,
    first_page: (&Page<'a>, ObjId),
    mut structure: Option<&mut Structure<'a>>,
) -> Result<ObjId> {
    let field_id = update.allocate();
    let mut shared = appearance::Shared::for_document(doc);
    // Appearance stream per (visible, width, height, rotation).
    let mut appearances: HashMap<(bool, u64, u64, i32), ObjId> = HashMap::new();
    // Pages in first-use order, each with its widgets and whether one of
    // them joined the logical structure.
    let mut pages: Vec<(usize, Page<'a>, ObjId, Vec<ObjId>, bool)> =
        vec![(options.page, first_page.0.clone(), first_page.1, Vec::new(), false)];
    let places = std::iter::once((options.page, options.rect))
        .chain(options.additional_widgets.iter().map(|w| (w.page, Some(w.rect))));
    let mut kids = Vec::new();
    for (page_index, rect) in places {
        let slot = match pages.iter().position(|(i, ..)| *i == page_index) {
            Some(slot) => slot,
            None => {
                let page = doc.page(page_index)?;
                let id = page
                    .id()
                    .ok_or(Error::InvalidInput("the target page is not an indirect object"))?;
                pages.push((page_index, page, id, Vec::new(), false));
                pages.len() - 1
            }
        };
        let r = rect.unwrap_or_default();
        let look = options.appearance.as_ref().filter(|_| rect.is_some());
        let rotation = if look.is_some() { pages[slot].1.rotation() } else { 0 };
        let size_key = (look.is_some(), r.width().to_bits(), r.height().to_bits(), rotation);
        let appearance = match appearances.get(&size_key) {
            Some(&id) => id,
            None => {
                let stream = match look {
                    Some(look) => appearance::build(update, r, rotation, look, &mut shared)?,
                    None => empty_appearance(r),
                };
                let id = update.add(stream);
                appearances.insert(size_key, id);
                id
            }
        };
        let mut widget = widget_dict(pages[slot].2, r, Some(appearance));
        widget.insert(key("Parent"), Object::Reference(field_id));
        let widget_id = update.allocate();
        if let Some(structure) = structure.as_deref_mut().filter(|_| has_area(r)) {
            if let Some(k) = structure.added(doc, update, pages[slot].2, widget_id) {
                widget.insert(key("StructParent"), Object::Integer(k));
            }
            pages[slot].4 = true;
        }
        update.set(widget_id, Object::Dictionary(widget));
        pages[slot].3.push(widget_id);
        kids.push(Object::Reference(widget_id));
    }
    let mut field = Dict::new();
    field.insert(key("FT"), name("Sig"));
    field.insert(key("T"), text_string(new.name));
    if let Some(tooltip) = &options.tooltip {
        field.insert(key("TU"), text_string(tooltip));
    }
    field.insert(key("V"), Object::Reference(new.sig_id));
    field.insert(key("Kids"), Object::Array(kids));
    if let Some(lock) = new.lock {
        field.insert(key("Lock"), Object::Reference(lock));
    }
    update.set(field_id, Object::Dictionary(field));
    for (_, page, page_id, widgets, tagged) in &pages {
        add_to_page(doc, update, page, *page_id, widgets, *tagged);
    }
    Ok(field_id)
}

/// Adds widgets to the page's `/Annots`, rewriting only what holds them:
/// the annotation array object if indirect, otherwise the page dictionary.
/// With `tagged` (a widget joined the logical structure), a page without a
/// tab order gets `/Tabs /S`, so its dictionary is rewritten too.
fn add_to_page<'a>(
    doc: &Document<'a>,
    update: &mut IncrementalUpdate<'_, 'a>,
    page: &Page<'a>,
    page_id: ObjId,
    widgets: &[ObjId],
    tagged: bool,
) {
    let new = widgets.iter().map(|&w| Object::Reference(w));
    let mut dict = page.dict().clone();
    let tabs = tagged && set_structure_tab_order(&mut dict);
    let annots = page.dict().get("Annots");
    if let Some(Object::Reference(array_id)) = annots {
        if let Ok(Object::Array(mut items)) = doc.deref(&Object::Reference(*array_id)) {
            items.extend(new);
            update.set(*array_id, Object::Array(items));
            if tabs {
                update.set(page_id, Object::Dictionary(dict));
            }
            return;
        }
    }
    let mut items = match annots {
        Some(Object::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    items.extend(new);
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
    lock: Option<&acroform::FieldLock>,
    root: ObjId,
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
    // Signature references (ISO 32000-1 12.8.1, Table 253).
    let mut references: Vec<Vec<u8>> = Vec::new();
    if let Some(p) = options.certification {
        references.push(
            format!(
                "<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P {} /V /1.2 >> >>",
                p.level()
            )
            .into_bytes(),
        );
    }
    if let Some(lock) = lock {
        // The field's lock, as FieldMDP transform parameters (Table 256);
        // /Data is required for FieldMDP: the document catalog.
        let mut r =
            b"<< /Type /SigRef /TransformMethod /FieldMDP /TransformParams << /Type /TransformParams /Action ".to_vec();
        write_object(&mut r, &name(&String::from_utf8_lossy(&lock.action)));
        if let Some(fields) = &lock.fields {
            r.extend_from_slice(b" /Fields ");
            write_object(&mut r, &Object::Array(fields.clone()));
        }
        r.extend_from_slice(format!(" /V /1.2 >> /Data {} {} R >>", root.number, root.generation).as_bytes());
        references.push(r);
    }
    if !references.is_empty() {
        b.extend_from_slice(b" /Reference [");
        b.extend_from_slice(&references.join(&b' '));
        b.push(b']');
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
