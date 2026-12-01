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
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod cms;
mod keys;
mod ltv;
#[cfg(feature = "pkcs11")]
mod pkcs11;
mod timestamp;
mod verify;

pub use cms::CmsSigner;
pub use keys::{Certificate, DigestAlgorithm, KeyAlgorithm, PrivateKey, RawSigner};
pub use ltv::{ValidationData, add_validation_data};
#[cfg(feature = "pkcs11")]
pub use pkcs11::Pkcs11Signer;
pub use timestamp::{LocalTimestampAuthority, TimestampClient, timestamp_document};
pub use verify::{TimestampReport, VerificationReport, verify};

use crate::document::Document;
use crate::error::Result;
use crate::sign::{SignOptions, SignatureInfo};

/// Signs `doc` with `signer`, setting the `/SubFilter` from the signer's
/// format. Unless [`SignOptions::reserved_size`] is set, exactly
/// [`CmsSigner::estimated_size`] bytes are reserved for the signature.
pub fn sign(doc: &Document<'_>, options: &SignOptions, signer: &CmsSigner) -> Result<Vec<u8>> {
    let reserved = options.reserved_size.unwrap_or_else(|| signer.estimated_size());
    crate::sign::sign_with(doc, options, signer.sub_filter(), reserved, signer)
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
