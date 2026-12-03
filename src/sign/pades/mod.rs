//! Cryptographic backend (feature `pades`): CMS/PAdES signatures,
//! verification, RFC 3161 timestamps and long-term validation data.
//!
//! Built on pure-Rust RustCrypto crates (no C toolchain). Their types are
//! wrapped, so the public API does not depend on their versions.
//!
//! | PAdES level | How |
//! |---|---|
//! | B-B | [`sign`] with a [`CmsSigner`] |
//! | B-T | [`CmsSigner::with_timestamp`] |
//! | B-LT | then [`add_validation_data`] (certificates, OCSP responses, CRLs) |
//! | B-LTA | then [`timestamp_document`] |
//!
//! Several signatures in one go: [`sign_many`] (the document is hashed once).
//! One signature shown in several places:
//! [`SignOptions::with_additional_widget`] (signed once).
//!
//! Checking signatures: [`Document::verify_signatures`](crate::Document::verify_signatures)
//! (integrity: digest, signature value, timestamps) and
//! [`Document::validate_signatures`](crate::Document::validate_signatures)
//! (also certificate trust: chains to the caller's roots, OCSP/CRL
//! revocation, timestamp-based validation times; see [`validate`]).
//!
//! # Choosing a key
//!
//! The signature algorithm follows the signer's key and certificate. When
//! you control the key (an internal CA, server-side batch signing), prefer
//! **ECDSA P-256**: its private-key operation is about 9× faster than
//! RSA-2048's (~0.09 ms vs ~0.8 ms), which dominates signing time on
//! small and medium documents, and the software RSA implementation is not
//! hardened against timing side channels (see [`PrivateKey`]). RSA stays
//! fully supported for the many certificates issued with RSA keys. With
//! hardware tokens ([`RawSigner`] over PKCS#11) the token's own latency
//! dominates whatever the algorithm.
//!
//! ```no_run
//! use pdfrs::sign::{SignOptions, pades};
//! # let pdf = std::fs::read("in.pdf")?;
//! let key = pades::PrivateKey::from_pkcs8_pem(&std::fs::read_to_string("key.pem")?)?;
//! let chain = pades::Certificate::from_pem(&std::fs::read_to_string("chain.pem")?)?;
//! let signer = pades::CmsSigner::new(key, chain)?;
//!
//! let doc = pdfrs::Document::parse(&pdf)?;
//! let signed = pades::sign(&doc, &SignOptions::default().with_reason("Approval"), &signer)?;
//!
//! let doc = pdfrs::Document::parse(&signed)?;
//! for (info, report) in doc.verify_signatures()? {
//!     println!("{}: intact = {}", info.field_name, report.is_intact());
//! }
//!
//! let roots = pades::Certificate::from_pem(&std::fs::read_to_string("roots.pem")?)?;
//! let context = pades::ValidationContext::new().with_trust_roots(roots);
//! for (info, report) in doc.validate_signatures(&context)? {
//!     println!("{}: trusted = {}", info.field_name, report.is_trusted());
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod cms;
mod constraints;
mod keys;
mod ltv;
mod path;
#[cfg(feature = "pkcs11")]
mod pkcs11;
mod revocation;
mod timestamp;
mod trust;
mod verify;

pub use cms::CmsSigner;
pub use keys::{Certificate, DigestAlgorithm, KeyAlgorithm, PrivateKey, RawSigner};
pub use ltv::{ValidationData, add_validation_data};
#[cfg(feature = "pkcs11")]
pub use pkcs11::Pkcs11Signer;
pub use timestamp::{LocalTimestampAuthority, TimestampClient, timestamp_document};
pub use trust::{
    ChainCertificate, RevocationChecking, RevocationFetcher, RevocationKind, RevocationOrigin, RevocationReason,
    RevocationSource, RevocationStatus, TrustIssue, TrustReport, TrustStatus, ValidationContext, validate,
};
pub use verify::{TimestampReport, VerificationReport, verify};

use crate::document::Document;
use crate::error::Result;
use crate::sign::prepare::prepare_with;
use crate::sign::seed::target_seed;
use crate::sign::{Output, SignOptions, SignatureInfo, SignedData, Signer};
use cms::Profile;
use keys::Hasher;

/// Signs `doc` with `signer`, setting the `/SubFilter` from the signer's
/// format. Unless [`SignOptions::reserved_size`] is set, exactly
/// [`CmsSigner::estimated_size`] bytes are reserved for the signature.
///
/// Signing an existing field with a seed value (`/SV`) adapts the encoding,
/// digest and signature policy to it and checks the certificate (see
/// [`CmsSigner`]); [`Error::SeedValue`](crate::Error::SeedValue) when a
/// required constraint cannot be met.
pub fn sign(doc: &Document<'_>, options: &SignOptions, signer: &CmsSigner) -> Result<Vec<u8>> {
    sign_seeded(doc, options, signer, Output::Document)
}

/// Like [`sign`], but returns only the new revision: the bytes to append to
/// the original document (see [`crate::sign::sign_appended`]). The original
/// bytes are not copied.
pub fn sign_appended(doc: &Document<'_>, options: &SignOptions, signer: &CmsSigner) -> Result<Vec<u8>> {
    sign_seeded(doc, options, signer, Output::Appended)
}

fn sign_seeded(doc: &Document<'_>, options: &SignOptions, signer: &CmsSigner, output: Output) -> Result<Vec<u8>> {
    let profile = signer.profile_for(target_seed(doc, options)?.as_ref())?;
    let reserved = options
        .reserved_size
        .unwrap_or_else(|| signer.estimated_size_with(&profile));
    let seeded = Seeded {
        signer,
        profile: &profile,
    };
    crate::sign::sign_with(doc, options, profile.sub_filter(), reserved, &seeded, output)
}

/// A [`CmsSigner`] signing with a profile adapted to a seed value.
struct Seeded<'s> {
    signer: &'s CmsSigner,
    profile: &'s Profile,
}

impl Signer for Seeded<'_> {
    fn sign(&self, data: &SignedData<'_>) -> Result<Vec<u8>> {
        let digest = self.profile.digest.digest(data.parts());
        self.signer.sign_digest_with(self.profile, &digest)
    }
}

/// Adds several signatures in one go, one incremental revision each, in
/// order (each signature covers the previous ones). Returns the signed
/// document.
///
/// Much faster than calling [`sign`] repeatedly on large documents: the
/// document is hashed **once**. Every signature covers the whole file so
/// far, which is final by the time the next revision is prepared, so a
/// running hash state of those bytes is kept (one per digest algorithm) and
/// each signature only hashes its own new revision on a copy of that state.
/// The output is byte-for-byte what repeated [`sign`] calls produce.
///
/// To show **one** signature in several places, don't sign several times:
/// use [`SignOptions::with_additional_widget`].
pub fn sign_many(doc: &Document<'_>, signatures: &[(SignOptions, &CmsSigner)]) -> Result<Vec<u8>> {
    if signatures.is_empty() {
        return Err(crate::error::Error::InvalidInput("no signatures to add"));
    }
    let original = doc.data();
    // The document so far (original + finished revisions), from the second
    // signature on: each revision is prepared on a document parsed from it.
    let mut out: Vec<u8> = Vec::new();
    // Per digest algorithm: the state after hashing `hashed` bytes of `out`.
    let mut running: Vec<(DigestAlgorithm, Hasher, usize)> = Vec::new();
    for (i, (options, signer)) in signatures.iter().enumerate() {
        let revision = if i == 0 {
            next_revision(doc, options, signer, &mut running)?
        } else {
            next_revision(&Document::parse(&out)?, options, signer, &mut running)?
        };
        if i == 0 {
            // Room for the original and (about) as many revisions.
            out.reserve_exact(original.len() + (revision.len() + 1024) * signatures.len());
            out.extend_from_slice(original);
        }
        out.extend_from_slice(&revision);
    }
    Ok(out)
}

/// One step of [`sign_many`]: prepares and signs a revision on `current`,
/// hashing only what `running` has not seen yet. Returns the revision.
fn next_revision(
    current: &Document<'_>,
    options: &SignOptions,
    signer: &CmsSigner,
    running: &mut Vec<(DigestAlgorithm, Hasher, usize)>,
) -> Result<Vec<u8>> {
    let profile = signer.profile_for(target_seed(current, options)?.as_ref())?;
    let reserved = options
        .reserved_size
        .unwrap_or_else(|| signer.estimated_size_with(&profile));
    let prepared = prepare_with(current, options, profile.sub_filter(), reserved)?;

    // Bring the running state up to the end of the current document (only
    // the revisions added since this algorithm was last used).
    let algorithm = profile.digest;
    let slot = match running.iter().position(|(a, ..)| *a == algorithm) {
        Some(slot) => slot,
        None => {
            running.push((algorithm, algorithm.hasher(), 0));
            running.len() - 1
        }
    };
    let (_, state, hashed) = &mut running[slot];
    let data = current.data();
    state.update(data.get(*hashed..).unwrap_or_default());
    *hashed = data.len();
    // The signed bytes are `data` followed by the new revision minus its
    // placeholder: hash just the latter, on a copy of the state.
    let mut digest = state.clone();
    let signed = prepared.signed_data();
    for part in signed.parts().iter().skip(1) {
        digest.update(part);
    }
    let signature = signer.sign_digest_with(&profile, &digest.finalize())?;
    prepared.embed_appended(&signature)
}

impl Document<'_> {
    /// Verifies every signed signature field (see [`verify`]).
    pub fn verify_signatures(&self) -> Result<Vec<(SignatureInfo, VerificationReport)>> {
        let mut out = Vec::new();
        for sig in self.signatures()?.into_iter().filter(|s| s.signed) {
            let report = verify(self.data(), &sig)?;
            out.push((sig, report));
        }
        Ok(out)
    }
}
