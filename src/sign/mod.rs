//! Digital signatures: incremental signing groundwork and signature reading.
//!
//! Signing is a *structural* strategy: it reads only the trailer, the
//! catalog, the AcroForm and the target page, then appends a new revision
//! with an incremental update. Nothing else in the document is parsed, and
//! the original bytes are never modified, so existing signatures stay valid.
//!
//! The flow is split so that any cryptographic backend can be plugged in:
//!
//! 1. [`prepare`] appends the signature field and its widget (or fills an
//!    existing empty signature field, see [`SignOptions::create_field`])
//!    and a `/Sig` dictionary whose `/Contents` is a zero-filled
//!    placeholder, and fixes the `/ByteRange` (everything except the
//!    placeholder).
//! 2. The bytes to sign ([`PreparedSignature::signed_data`]) are handed to a
//!    [`Signer`], which returns the signature (e.g. a DER-encoded CMS
//!    `SignedData`).
//! 3. [`PreparedSignature::embed`] writes the signature into the placeholder.
//!
//! The original bytes are borrowed, never copied, until the signed document
//! is assembled: [`PreparedSignature::embed_appended`] and [`sign_appended`]
//! return only the new revision, to append to the original file.
//!
//! An existing field's seed value (`/SV`, [`SeedValue`]) is honoured:
//! [`prepare`] applies the constraints on the signature dictionary and the
//! document lock, and [`sign`] asks the signer to vouch for the rest
//! ([`Signer::check_seed_value`]). `pades::sign` (feature `pades`) adapts the
//! CMS signature to them.
//!
//! [`sign`] runs the three steps. Creating the CMS structure itself needs
//! cryptography and will come with a dedicated backend (external crates, by
//! design). [`Document::signatures`](crate::Document::signatures) lists
//! existing signatures and checks what they cover.

mod appearance;
mod date;
#[cfg(feature = "pades")]
pub mod pades;
mod prepare;
mod read;
pub(crate) mod seed;
mod truetype;

use std::time::SystemTime;

pub use appearance::{Appearance, ImagePosition, JpegImage};
pub use prepare::{PreparedSignature, prepare};
pub use read::{Coverage, SignatureInfo};
pub use seed::{CertSeedValue, LockDocument, SeedValue, SignaturePolicy, TimestampSeed};
pub use truetype::TrueTypeFont;

use crate::document::Document;
use crate::error::{Error, Result};
use crate::geom::Rect;

/// The bytes covered by a signature: the whole file except the `/Contents`
/// placeholder (the `/ByteRange`).
///
/// They are handed over as a few slices ([`SignedData::parts`]) rather than
/// one buffer, so that nothing is copied: for a prepared signature, the
/// original document and the pieces of the new revision around the
/// placeholder.
#[derive(Debug, Clone, Copy)]
pub struct SignedData<'p> {
    parts: [&'p [u8]; 3],
    count: usize,
}

impl<'p> SignedData<'p> {
    /// Wraps two byte ranges, e.g. those of an existing signature
    /// ([`SignatureInfo::signed_ranges`]), for digesting or verification.
    pub fn from_ranges(first: &'p [u8], second: &'p [u8]) -> Self {
        SignedData {
            parts: [first, second, &[]],
            count: 2,
        }
    }

    /// Signed bytes split as `original | first | second` (a prepared signature).
    pub(crate) fn from_parts(original: &'p [u8], first: &'p [u8], second: &'p [u8]) -> Self {
        SignedData {
            parts: [original, first, second],
            count: 3,
        }
    }

    /// The signed bytes as slices in file order. A digest is computed over
    /// their concatenation: feed them to the hash one after the other.
    pub fn parts(&self) -> &[&'p [u8]] {
        &self.parts[..self.count]
    }

    /// Total number of signed bytes.
    pub fn len(&self) -> usize {
        self.parts().iter().map(|p| p.len()).sum()
    }

    /// `true` if no bytes are covered (never the case for a prepared signature).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The signed bytes concatenated (convenience: it copies the document;
    /// digests should rather be fed the [`SignedData::parts`]).
    pub fn to_vec(&self) -> Vec<u8> {
        self.parts().concat()
    }
}

/// Produces the signature value for the signed bytes. This is the plug-in
/// point for cryptographic backends (CMS/PAdES, HSMs, remote signing...).
pub trait Signer {
    /// Returns the signature to embed in `/Contents`, typically a
    /// DER-encoded CMS `SignedData` over the digest of `data`.
    fn sign(&self, data: &SignedData<'_>) -> Result<Vec<u8>>;

    /// An upper bound, in bytes, for the signatures this signer returns.
    /// [`sign`] reserves exactly this much space when
    /// [`SignOptions::reserved_size`] is `None`, so a tight bound keeps
    /// signed files small. The default, `None`, means unknown: [`sign`] then
    /// reserves 16384 bytes.
    fn estimated_size(&self) -> Option<usize> {
        None
    }

    /// Checks the constraints of the target field's seed value (`/SV`) that
    /// only the signer can meet: the certificate (`/Cert`), the digest
    /// (`/DigestMethod`), a signature timestamp (`/TimeStamp`), revocation
    /// information (`/AddRevInfo`) and the signature policy. [`sign`] calls
    /// it before signing an existing field that has a seed value; an error
    /// stops signing. The other constraints are checked by [`prepare`].
    ///
    /// The default refuses any such *required* constraint
    /// ([`Error::SeedValue`]), since a generic signer cannot vouch for it.
    /// Signers that know their certificate and algorithms override it
    /// (`pades::CmsSigner` does).
    fn check_seed_value(&self, seed: &SeedValue) -> Result<()> {
        let open = seed::signer_constraints(seed);
        if open.is_empty() {
            return Ok(());
        }
        Err(Error::SeedValue(format!(
            "the field requires {} and this signer does not check them (see Signer::check_seed_value)",
            open.join(", ")
        )))
    }
}

impl<F> Signer for F
where
    F: Fn(&SignedData<'_>) -> Result<Vec<u8>>,
{
    fn sign(&self, data: &SignedData<'_>) -> Result<Vec<u8>> {
        self(data)
    }
}

/// The `/SubFilter` of the signature: how `/Contents` is to be interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SubFilter {
    /// `adbe.pkcs7.detached`: a detached CMS/PKCS#7 signature. The most
    /// widely supported format.
    #[default]
    AdbePkcs7Detached,
    /// `ETSI.CAdES.detached`: CAdES signature, used by PAdES (ETSI EN 319 142).
    EtsiCadesDetached,
    /// `ETSI.RFC3161`: a document timestamp (`/DocTimeStamp`), whose value
    /// is an RFC 3161 timestamp token over the document.
    EtsiRfc3161,
}

impl SubFilter {
    pub(crate) fn name(self) -> &'static str {
        match self {
            SubFilter::AdbePkcs7Detached => "adbe.pkcs7.detached",
            SubFilter::EtsiCadesDetached => "ETSI.CAdES.detached",
            SubFilter::EtsiRfc3161 => "ETSI.RFC3161",
        }
    }
}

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

/// Options for [`prepare`] and [`sign`].
///
/// `#[non_exhaustive]`: build it with [`SignOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SignOptions {
    /// Whether to create the signature field. Default: `true`.
    ///
    /// - `true`: a new field is created; it is an error if a field named
    ///   [`SignOptions::field_name`] already exists.
    /// - `false`: the signature goes into the existing, still unsigned
    ///   signature field named [`SignOptions::field_name`] (required, fully
    ///   qualified: `parent.child`); it is an error if there is none. The
    ///   field keeps its widgets: [`SignOptions::page`] is ignored and
    ///   [`SignOptions::rect`] / [`SignOptions::additional_widgets`] must
    ///   not be set. With an [`SignOptions::appearance`], every widget gets
    ///   it, sized to its own rectangle; without, the widgets are left
    ///   untouched. A field `/Lock` is honoured: the signature carries the
    ///   matching FieldMDP reference (ISO 32000-1 12.8.2.4), and a field
    ///   locked by an earlier signature cannot be signed
    ///   ([`Error::NotPermitted`]). The field's
    ///   seed value (`/SV`) is honoured: see [`SeedValue`] and
    ///   [`Error::SeedValue`].
    ///
    /// Either way the signature is appended as an incremental update.
    pub create_field: bool,
    /// Name of the signature field: the new field's name (default: the
    /// first free `SignatureN`: `Signature1`, `Signature2`, ...), or the
    /// existing field to sign when [`SignOptions::create_field`] is `false`.
    pub field_name: Option<String>,
    /// Zero-based index of the page carrying the signature widget of a new
    /// field. Default: 0.
    pub page: usize,
    /// Widget rectangle of a new field, in default user space (the page's
    /// own coordinates, before its `/Rotate` is applied for display; the
    /// [`SignOptions::appearance`] is turned to look upright). `None`
    /// (default) creates an invisible signature. Document timestamps are
    /// always invisible (a zero-size widget without appearance).
    pub rect: Option<Rect>,
    /// `/SubFilter` of the signature. Default: `adbe.pkcs7.detached`.
    pub sub_filter: SubFilter,
    /// Bytes reserved for the signature value. The placeholder takes twice
    /// as many bytes in the file (hex). Default: `None`, automatic: the
    /// signer's [`Signer::estimated_size`] in [`sign`] and `pades::sign`
    /// (feature `pades`), 12288 bytes for document
    /// timestamps, otherwise (or when the signer gives no estimate) 16384
    /// bytes. An explicit size is used as is: signing fails if the
    /// signature does not fit.
    pub reserved_size: Option<usize>,
    /// `/Name`: the signer's name.
    pub signer_name: Option<String>,
    /// `/Reason` for signing. When the field's seed value requires one of
    /// its `/Reasons`, it must be one of them; when it requires no reason
    /// (`/Reasons` empty or `.`), it is left out.
    pub reason: Option<String>,
    /// `/Location` of signing.
    pub location: Option<String>,
    /// `/ContactInfo` of the signer.
    pub contact_info: Option<String>,
    /// `/M`: signing time. Default: now.
    pub signing_time: Option<SystemTime>,
    /// Visible appearance (used when [`SignOptions::rect`] is set, or for
    /// the widgets of an existing field): only the text and image it
    /// holds, pdfrs adds none. Default: `None` (empty appearance).
    pub appearance: Option<Appearance>,
    /// Makes this a certification signature with the given permissions.
    /// Only possible on a document with no signature yet. Default: `None`
    /// (approval signature).
    pub certification: Option<DocMdpPermissions>,
    /// More places where the same signature is shown, besides
    /// [`SignOptions::page`] / [`SignOptions::rect`]. The document is signed
    /// once; the field gets one widget annotation per place, each with its
    /// own appearance. Much cheaper than signing once per appearance.
    /// Default: none.
    ///
    /// A PDF 1.x feature: PDF 2.0 says signature fields "shall never refer
    /// to more than one annotation" (ISO 32000-2 12.7.5.5), so extras on a
    /// PDF 2.0 document (header, or a later catalog `/Version`) are an
    /// [`Error::InvalidInput`]. Sign once per place there (e.g.
    /// `pades::sign_many`).
    pub additional_widgets: Vec<Widget>,
    /// Whether this signature locks the document: no change at all is
    /// permitted after it (PDF 2.0, ISO 32000-2 Table 236). The field's lock
    /// dictionary gets `/P 1` (created with `/Action /All` if the field has
    /// none) and the signature carries the matching FieldMDP reference.
    ///
    /// `None` (default) follows the field's seed value (`/LockDocument`):
    /// lock if it says `true`, otherwise not. `Some(_)` decides explicitly;
    /// it is an error ([`Error::SeedValue`]) when
    /// it contradicts a *required* `/LockDocument`. Document timestamps
    /// cannot lock.
    pub lock_document: Option<bool>,
}

impl Default for SignOptions {
    fn default() -> Self {
        SignOptions {
            create_field: true,
            field_name: None,
            page: 0,
            rect: None,
            sub_filter: SubFilter::default(),
            reserved_size: None,
            signer_name: None,
            reason: None,
            location: None,
            contact_info: None,
            signing_time: None,
            appearance: None,
            certification: None,
            additional_widgets: Vec::new(),
            lock_document: None,
        }
    }
}

/// A place where a signature is shown: a widget annotation on a page.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Widget {
    /// Zero-based page index.
    pub page: usize,
    /// Rectangle in default user space.
    pub rect: Rect,
}

impl Widget {
    /// A widget on `page` (zero-based) at `rect`.
    pub fn new(page: usize, rect: Rect) -> Self {
        Widget { page, rect }
    }
}

impl SignOptions {
    /// Sets [`SignOptions::create_field`].
    pub fn with_create_field(mut self, create: bool) -> Self {
        self.create_field = create;
        self
    }

    /// Sets [`SignOptions::field_name`].
    pub fn with_field_name(mut self, name: impl Into<String>) -> Self {
        self.field_name = Some(name.into());
        self
    }

    /// Sets [`SignOptions::page`].
    pub fn with_page(mut self, page: usize) -> Self {
        self.page = page;
        self
    }

    /// Sets [`SignOptions::rect`], making the signature visible.
    pub fn with_rect(mut self, rect: Rect) -> Self {
        self.rect = Some(rect);
        self
    }

    /// Sets [`SignOptions::sub_filter`].
    pub fn with_sub_filter(mut self, sub_filter: SubFilter) -> Self {
        self.sub_filter = sub_filter;
        self
    }

    /// Sets [`SignOptions::reserved_size`] to an explicit size.
    pub fn with_reserved_size(mut self, bytes: usize) -> Self {
        self.reserved_size = Some(bytes);
        self
    }

    /// Sets [`SignOptions::signer_name`].
    pub fn with_signer_name(mut self, name: impl Into<String>) -> Self {
        self.signer_name = Some(name.into());
        self
    }

    /// Sets [`SignOptions::reason`].
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Sets [`SignOptions::location`].
    pub fn with_location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// Sets [`SignOptions::contact_info`].
    pub fn with_contact_info(mut self, contact: impl Into<String>) -> Self {
        self.contact_info = Some(contact.into());
        self
    }

    /// Sets [`SignOptions::signing_time`].
    pub fn with_signing_time(mut self, time: SystemTime) -> Self {
        self.signing_time = Some(time);
        self
    }

    /// Sets [`SignOptions::appearance`].
    pub fn with_appearance(mut self, appearance: Appearance) -> Self {
        self.appearance = Some(appearance);
        self
    }

    /// Sets [`SignOptions::certification`].
    pub fn with_certification(mut self, permissions: DocMdpPermissions) -> Self {
        self.certification = Some(permissions);
        self
    }

    /// Adds a place where the signature is also shown (see
    /// [`SignOptions::additional_widgets`]). It uses the same
    /// [`SignOptions::appearance`], sized to `rect`.
    pub fn with_additional_widget(mut self, page: usize, rect: Rect) -> Self {
        self.additional_widgets.push(Widget::new(page, rect));
        self
    }

    /// Sets [`SignOptions::lock_document`].
    pub fn with_lock_document(mut self, lock: bool) -> Self {
        self.lock_document = Some(lock);
        self
    }
}

/// Prepares a signature, asks `signer` for the signature value and embeds
/// it. Returns the signed document (original bytes plus the new revision).
///
/// Without an explicit [`SignOptions::reserved_size`], the space reserved
/// for the signature is the signer's [`Signer::estimated_size`]. When an
/// existing field has a seed value, the signer checks its part of it first
/// ([`Signer::check_seed_value`]).
pub fn sign(doc: &Document<'_>, options: &SignOptions, signer: &dyn Signer) -> Result<Vec<u8>> {
    check_signer(doc, options, signer)?;
    let reserved = options
        .reserved_size
        .or_else(|| signer.estimated_size())
        .unwrap_or(prepare::DEFAULT_RESERVED_SIZE);
    sign_with(doc, options, options.sub_filter, reserved, signer, Output::Document)
}

/// Like [`sign`], but returns only the new revision: the bytes to append to
/// the original document (e.g. to the file, opened in append mode). The
/// original bytes are neither copied nor kept in memory twice, which matters
/// for large documents.
pub fn sign_appended(doc: &Document<'_>, options: &SignOptions, signer: &dyn Signer) -> Result<Vec<u8>> {
    check_signer(doc, options, signer)?;
    let reserved = options
        .reserved_size
        .or_else(|| signer.estimated_size())
        .unwrap_or(prepare::DEFAULT_RESERVED_SIZE);
    sign_with(doc, options, options.sub_filter, reserved, signer, Output::Appended)
}

/// Lets the signer check the target field's seed value, if it has one.
fn check_signer(doc: &Document<'_>, options: &SignOptions, signer: &dyn Signer) -> Result<()> {
    match seed::target_seed(doc, options)? {
        Some(seed) => signer.check_seed_value(&seed),
        None => Ok(()),
    }
}

/// What [`sign_with`] returns.
#[derive(Clone, Copy)]
pub(crate) enum Output {
    /// The whole signed document.
    Document,
    /// Only the new revision.
    Appended,
}

/// [`sign`] with a resolved `/SubFilter` and reserved size.
pub(crate) fn sign_with(
    doc: &Document<'_>,
    options: &SignOptions,
    sub_filter: SubFilter,
    reserved: usize,
    signer: &dyn Signer,
    output: Output,
) -> Result<Vec<u8>> {
    let prepared = prepare::prepare_with(doc, options, sub_filter, reserved)?;
    let signature = signer.sign(&prepared.signed_data())?;
    match output {
        Output::Document => prepared.embed(&signature),
        Output::Appended => prepared.embed_appended(&signature),
    }
}

impl Document<'_> {
    /// Lists the signature fields of the document (signed or not), with what
    /// each signature covers. Reads only the AcroForm and signature
    /// dictionaries.
    pub fn signatures(&self) -> Result<Vec<SignatureInfo>> {
        read::signatures(self)
    }

    /// The changes the document's signatures still permit (DocMDP), or
    /// `None` if nothing restricts them. When several entries apply, the
    /// most restrictive wins:
    ///
    /// - the certification signature (`/Perms /DocMDP` in the catalog, or a
    ///   signature with a DocMDP signature reference; ISO 32000-1 12.8.2.2);
    /// - the `/P` entry of the `/Lock` dictionary of a signed signature
    ///   field (PDF 2.0, ISO 32000-2 12.7.5.5).
    ///
    /// Signing checks this: see [`DocMdpPermissions`].
    pub fn docmdp_permissions(&self) -> Result<Option<DocMdpPermissions>> {
        read::docmdp_permissions(self)
    }

    /// The seed value dictionary (`/SV`) of the signature field with this
    /// fully qualified name, or `None` if there is no such signature field
    /// or it has no seed value.
    pub fn seed_value(&self, field_name: &str) -> Result<Option<SeedValue>> {
        Ok(read::find_field(self, field_name)?
            .filter(|f| f.field_type.as_deref() == Some(&b"Sig"[..]))
            .and_then(|f| seed::of_field(self, &f.dict)))
    }
}
