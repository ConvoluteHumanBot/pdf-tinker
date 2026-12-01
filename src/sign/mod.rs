//! Digital signatures: incremental signing groundwork and signature reading.
//!
//! Signing is a *structural* strategy: it reads only the trailer, the
//! catalog, the AcroForm and the target page, then appends a new revision
//! with an incremental update. Nothing else in the document is parsed, and
//! the original bytes are never modified, so existing signatures stay valid.
//!
//! The flow is split so that any cryptographic backend can be plugged in:
//!
//! 1. [`prepare`] appends the signature field, its widget and a `/Sig`
//!    dictionary whose `/Contents` is a zero-filled placeholder, and fixes
//!    the `/ByteRange` (everything except the placeholder).
//! 2. The bytes to sign ([`PreparedSignature::signed_data`]) are handed to a
//!    [`Signer`], which returns the signature (e.g. a DER-encoded CMS
//!    `SignedData`).
//! 3. [`PreparedSignature::embed`] writes the signature into the placeholder.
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

use std::time::SystemTime;

pub use appearance::{Appearance, JpegImage};
pub use prepare::{PreparedSignature, prepare};
pub use read::{Coverage, SignatureInfo};

use crate::document::Document;
use crate::error::Result;
use crate::geom::Rect;

/// The bytes covered by a signature: the whole file except the `/Contents`
/// placeholder, as two contiguous ranges (the `/ByteRange`).
#[derive(Debug, Clone, Copy)]
pub struct SignedData<'p> {
    ranges: [&'p [u8]; 2],
}

impl<'p> SignedData<'p> {
    /// Wraps two byte ranges, e.g. those of an existing signature
    /// ([`SignatureInfo::signed_ranges`]), for digesting or verification.
    pub fn from_ranges(first: &'p [u8], second: &'p [u8]) -> Self {
        SignedData {
            ranges: [first, second],
        }
    }

    /// The two byte ranges, in file order. A digest is computed over their
    /// concatenation.
    pub fn ranges(&self) -> [&'p [u8]; 2] {
        self.ranges
    }

    /// Total number of signed bytes.
    pub fn len(&self) -> usize {
        self.ranges[0].len() + self.ranges[1].len()
    }

    /// `true` if no bytes are covered (never the case for a prepared signature).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The signed bytes concatenated (convenience; digests should rather be
    /// fed the two ranges directly).
    pub fn to_vec(&self) -> Vec<u8> {
        [self.ranges[0], self.ranges[1]].concat()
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
}

/// Options for [`prepare`] and [`sign`].
///
/// `#[non_exhaustive]`: build it with [`SignOptions::default`] and the
/// `with_*` methods.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SignOptions {
    /// Name of the new signature field. Default: the first free
    /// `SignatureN` (`Signature1`, `Signature2`, ...).
    pub field_name: Option<String>,
    /// Zero-based index of the page carrying the signature widget. Default: 0.
    pub page: usize,
    /// Widget rectangle in default user space. `None` (default) creates an
    /// invisible signature.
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
    /// `/Reason` for signing.
    pub reason: Option<String>,
    /// `/Location` of signing.
    pub location: Option<String>,
    /// `/ContactInfo` of the signer.
    pub contact_info: Option<String>,
    /// `/M`: signing time. Default: now.
    pub signing_time: Option<SystemTime>,
    /// Visible appearance (used when [`SignOptions::rect`] is set).
    /// Default: `None` (empty appearance).
    pub appearance: Option<Appearance>,
    /// Makes this a certification signature with the given permissions.
    /// Default: `None` (approval signature).
    pub certification: Option<DocMdpPermissions>,
}

impl SignOptions {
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
}

/// Prepares a signature, asks `signer` for the signature value and embeds
/// it. Returns the signed document (original bytes plus the new revision).
///
/// Without an explicit [`SignOptions::reserved_size`], the space reserved
/// for the signature is the signer's [`Signer::estimated_size`].
pub fn sign(doc: &Document<'_>, options: &SignOptions, signer: &dyn Signer) -> Result<Vec<u8>> {
    let reserved = options
        .reserved_size
        .or_else(|| signer.estimated_size())
        .unwrap_or(prepare::DEFAULT_RESERVED_SIZE);
    sign_with(doc, options, options.sub_filter, reserved, signer)
}

/// [`sign`] with a resolved `/SubFilter` and reserved size.
pub(crate) fn sign_with(
    doc: &Document<'_>,
    options: &SignOptions,
    sub_filter: SubFilter,
    reserved: usize,
    signer: &dyn Signer,
) -> Result<Vec<u8>> {
    let prepared = prepare::prepare_with(doc, options, sub_filter, reserved)?;
    let signature = signer.sign(&prepared.signed_data())?;
    prepared.embed(&signature)
}

impl Document<'_> {
    /// Lists the signature fields of the document (signed or not), with what
    /// each signature covers. Reads only the AcroForm and signature
    /// dictionaries.
    pub fn signatures(&self) -> Result<Vec<SignatureInfo>> {
        read::signatures(self)
    }
}
