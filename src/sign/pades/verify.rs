//! Cryptographic verification of signatures and document timestamps.

use std::time::SystemTime;

use cms::cert::CertificateChoices;
use cms::content_info::ContentInfo;
use cms::signed_data::{SignedData, SignerIdentifier, SignerInfo};
use der::asn1::OctetString;
use der::{Decode, Encode, SliceReader};
use x509_cert::time::Time;

use super::keys::{Certificate, DigestAlgorithm, crypto_err, oid};
use super::timestamp::{signed_data, tst_info};
use crate::error::{Error, Result};
use crate::sign::{Coverage, SignatureInfo};

/// Outcome of verifying one signature.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct VerificationReport {
    /// The digest of the signed byte ranges matches the signature's
    /// `messageDigest` (or, for document timestamps, the token's imprint).
    pub digest_matches: bool,
    /// The cryptographic signature is valid for the signer's public key.
    pub signature_valid: bool,
    /// What the signature covers (from the byte range).
    pub coverage: Coverage,
    /// The signer certificate, if found in the signature.
    pub signer: Option<Certificate>,
    /// All certificates embedded in the signature.
    pub certificates: Vec<Certificate>,
    /// `signing-time` attribute (classic PKCS#7 signatures), as claimed by
    /// the signer.
    pub claimed_signing_time: Option<SystemTime>,
    /// Signature timestamp (PAdES B-T) or, for document timestamps, the
    /// timestamp itself.
    pub timestamp: Option<TimestampReport>,
    /// Problems found, in plain words. Trust in the certificates (chain to
    /// a trusted root, revocation) is **not** evaluated yet.
    pub problems: Vec<String>,
}

impl VerificationReport {
    /// `true` when the digest and signature are valid, any timestamp is
    /// valid, and the signature covers the whole document or an earlier
    /// revision. Certificate trust is not part of this check.
    pub fn is_intact(&self) -> bool {
        self.digest_matches
            && self.signature_valid
            && self.coverage != Coverage::Invalid
            && self.timestamp.as_ref().is_none_or(|t| t.valid)
    }
}

/// Outcome of verifying a timestamp token.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TimestampReport {
    /// Time asserted by the timestamp authority.
    pub time: SystemTime,
    /// The token's imprint matches and its signature is valid.
    pub valid: bool,
    /// The timestamp authority's certificate, if embedded.
    pub authority: Option<Certificate>,
}

/// Verifies `signature` (from [`Document::signatures`](crate::Document::signatures))
/// against the document bytes `data`.
pub fn verify(data: &[u8], signature: &SignatureInfo) -> Result<VerificationReport> {
    let mut report = VerificationReport {
        digest_matches: false,
        signature_valid: false,
        coverage: signature.coverage,
        signer: None,
        certificates: Vec::new(),
        claimed_signing_time: None,
        timestamp: None,
        problems: Vec::new(),
    };
    let Some([first, second]) = signature.signed_ranges(data) else {
        report.problems.push("invalid byte range".into());
        return Ok(report);
    };
    let token = parse_content_info(&signature.contents)?;

    if signature.sub_filter.as_deref() == Some("ETSI.RFC3161") {
        // Document timestamp: the token's imprint is the digest of the ranges.
        let ts = verify_token(&token, Some(&[first, second]))?;
        report.digest_matches = ts.valid;
        report.signature_valid = ts.valid;
        report.signer = ts.authority.clone();
        report.timestamp = Some(ts);
        return Ok(report);
    }

    let sd = signed_data(&token)?;
    report.certificates = certificates(&sd);
    let info = sd
        .signer_infos
        .0
        .iter()
        .next()
        .ok_or_else(|| Error::Crypto("signature without signer".into()))?;
    let digest = DigestAlgorithm::from_oid(&info.digest_alg.oid)
        .ok_or_else(|| Error::Crypto(format!("unsupported digest algorithm {}", info.digest_alg.oid)))?;
    let content_digest = digest.digest(&[first, second]);
    let signer = find_signer(&report.certificates, &info.sid);
    if signer.is_none() {
        report.problems.push("signer certificate not embedded".into());
    }

    match &info.signed_attrs {
        Some(attrs) => {
            let message_digest = attrs
                .iter()
                .find(|a| a.oid == oid::MESSAGE_DIGEST)
                .and_then(|a| a.values.iter().next())
                .and_then(|v| v.decode_as::<OctetString>().ok());
            report.digest_matches = message_digest.is_some_and(|m| m.as_bytes() == content_digest);
            report.claimed_signing_time = attrs
                .iter()
                .find(|a| a.oid == oid::SIGNING_TIME)
                .and_then(|a| a.values.iter().next())
                .and_then(|v| v.to_der().ok())
                .and_then(|der| Time::from_der(&der).ok())
                .map(|t| t.to_system_time());
            if let Some(cert) = &signer {
                let signed = attrs.to_der().map_err(crypto_err)?;
                report.signature_valid = check_signature(cert, info, &signed, digest).unwrap_or(false);
            }
        }
        None => {
            // No attributes: the signature covers the content directly.
            report.digest_matches = true;
            if let Some(cert) = &signer {
                let content = [first, second].concat();
                report.signature_valid = check_signature(cert, info, &content, digest).unwrap_or(false);
            }
        }
    }
    if !report.digest_matches {
        report
            .problems
            .push("document digest does not match: the signed content was modified".into());
    }
    if signer.is_some() && !report.signature_valid {
        report
            .problems
            .push("signature value is not valid for the signer certificate".into());
    }
    report.signer = signer;

    let token_attr = info.unsigned_attrs.as_ref().and_then(|attrs| {
        attrs
            .iter()
            .find(|a| a.oid == oid::TIMESTAMP_TOKEN)
            .and_then(|a| a.values.iter().next())
    });
    if let Some(any) = token_attr {
        let token: ContentInfo = any.decode_as().map_err(crypto_err)?;
        // The timestamp covers the signature value.
        let ts = verify_token(&token, None)?;
        let expected = imprint_digest(&token)?.map(|d| d.digest(&[info.signature.as_bytes()]));
        let imprint_ok =
            expected.is_some_and(|e| tst_info(&token).is_ok_and(|t| t.message_imprint.hashed_message.as_bytes() == e));
        let valid = ts.valid && imprint_ok;
        if !valid {
            report.problems.push("signature timestamp is not valid".into());
        }
        report.timestamp = Some(TimestampReport { valid, ..ts });
    }
    if report.coverage == Coverage::Invalid {
        report
            .problems
            .push("byte range does not exclude exactly the signature value".into());
    }
    Ok(report)
}

/// Parses DER followed by zero padding (the reserved space).
fn parse_content_info(bytes: &[u8]) -> Result<ContentInfo> {
    let mut reader = SliceReader::new(bytes).map_err(crypto_err)?;
    ContentInfo::decode(&mut reader).map_err(crypto_err)
}

fn certificates(sd: &SignedData) -> Vec<Certificate> {
    sd.certificates
        .iter()
        .flat_map(|set| set.0.iter())
        .filter_map(|choice| match choice {
            CertificateChoices::Certificate(c) => Certificate::from_x509(c.clone()).ok(),
            CertificateChoices::Other(_) => None,
        })
        .collect()
}

fn find_signer(certs: &[Certificate], sid: &SignerIdentifier) -> Option<Certificate> {
    certs
        .iter()
        .find(|c| {
            let tbs = &c.x509().tbs_certificate;
            match sid {
                SignerIdentifier::IssuerAndSerialNumber(iss) => {
                    tbs.serial_number == iss.serial_number && tbs.issuer == iss.issuer
                }
                SignerIdentifier::SubjectKeyIdentifier(ski) => tbs
                    .extensions
                    .iter()
                    .flatten()
                    .find(|e| e.extn_id == const_oid::ObjectIdentifier::new_unwrap("2.5.29.14"))
                    .and_then(|e| OctetString::from_der(e.extn_value.as_bytes()).ok())
                    .is_some_and(|v| v.as_bytes() == ski.0.as_bytes()),
            }
        })
        .cloned()
}

/// Verifies `signature` of `info` over `message` with `cert`'s public key.
fn check_signature(cert: &Certificate, info: &SignerInfo, message: &[u8], digest: DigestAlgorithm) -> Result<bool> {
    verify_with_key(
        &cert.public_key_der()?,
        info.signature_algorithm.oid,
        info.signature.as_bytes(),
        message,
        digest,
    )
}

/// `true` if `parent` issued `child`: the names chain and `parent`'s key
/// verifies `child`'s signature.
pub(crate) fn issued_by(child: &Certificate, parent: &Certificate) -> bool {
    let (c, p) = (child.x509(), parent.x509());
    if c.tbs_certificate.issuer != p.tbs_certificate.subject {
        return false;
    }
    let (Ok(tbs), Ok(spki), Some(sig)) = (
        c.tbs_certificate.to_der(),
        parent.public_key_der(),
        c.signature.as_bytes(),
    ) else {
        return false;
    };
    let alg = c.signature_algorithm.oid;
    let digest = match alg {
        oid::SHA384_WITH_RSA => DigestAlgorithm::Sha384,
        oid::SHA512_WITH_RSA => DigestAlgorithm::Sha512,
        _ => DigestAlgorithm::Sha256,
    };
    verify_with_key(&spki, alg, sig, &tbs, digest).unwrap_or(false)
}

/// Verifies the signature value `sig` over `message` with the public key
/// `spki` (DER) for the signature algorithm `alg`. `digest` is the hash for
/// RSA (whose plain `rsaEncryption` identifier does not name it).
fn verify_with_key(
    spki: &[u8],
    alg: const_oid::ObjectIdentifier,
    sig: &[u8],
    message: &[u8],
    digest: DigestAlgorithm,
) -> Result<bool> {
    use signature::Verifier;
    use signature::hazmat::PrehashVerifier;
    use spki::DecodePublicKey;

    let rsa_algs = [
        oid::RSA_ENCRYPTION,
        oid::SHA256_WITH_RSA,
        oid::SHA384_WITH_RSA,
        oid::SHA512_WITH_RSA,
    ];
    if rsa_algs.contains(&alg) {
        let key = rsa::RsaPublicKey::from_public_key_der(spki).map_err(crypto_err)?;
        let sig = rsa::pkcs1v15::Signature::try_from(sig).map_err(crypto_err)?;
        let ok = match digest {
            DigestAlgorithm::Sha256 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha256>::new(key).verify(message, &sig),
            DigestAlgorithm::Sha384 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha384>::new(key).verify(message, &sig),
            DigestAlgorithm::Sha512 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha512>::new(key).verify(message, &sig),
        };
        return Ok(ok.is_ok());
    }
    let ec_digest = match alg {
        oid::ECDSA_SHA256 => DigestAlgorithm::Sha256,
        oid::ECDSA_SHA384 => DigestAlgorithm::Sha384,
        oid::ECDSA_SHA512 => DigestAlgorithm::Sha512,
        other => return Err(Error::Crypto(format!("unsupported signature algorithm {other}"))),
    };
    let hash = ec_digest.digest(&[message]);
    if let Ok(key) = p256::ecdsa::VerifyingKey::from_public_key_der(spki) {
        let sig = p256::ecdsa::Signature::from_der(sig).map_err(crypto_err)?;
        return Ok(key.verify_prehash(&hash, &sig).is_ok());
    }
    if let Ok(key) = p384::ecdsa::VerifyingKey::from_public_key_der(spki) {
        let sig = p384::ecdsa::Signature::from_der(sig).map_err(crypto_err)?;
        return Ok(key.verify_prehash(&hash, &sig).is_ok());
    }
    Err(Error::Crypto("unsupported public key".into()))
}

fn imprint_digest(token: &ContentInfo) -> Result<Option<DigestAlgorithm>> {
    Ok(DigestAlgorithm::from_oid(
        &tst_info(token)?.message_imprint.hash_algorithm.oid,
    ))
}

/// Verifies a timestamp token: its own signature, and, when `ranges` is
/// given, that its imprint is the digest of those ranges.
fn verify_token(token: &ContentInfo, ranges: Option<&[&[u8]; 2]>) -> Result<TimestampReport> {
    let info = tst_info(token)?;
    let sd = signed_data(token)?;
    let certs = certificates(&sd);
    let signer_info = sd
        .signer_infos
        .0
        .iter()
        .next()
        .ok_or_else(|| Error::Crypto("timestamp token without signer".into()))?;
    let authority = find_signer(&certs, &signer_info.sid);
    let digest = DigestAlgorithm::from_oid(&signer_info.digest_alg.oid)
        .ok_or_else(|| Error::Crypto("unsupported digest in timestamp token".into()))?;

    // The token signs its TSTInfo (eContent) through the messageDigest attribute.
    let econtent: OctetString = sd
        .encap_content_info
        .econtent
        .as_ref()
        .ok_or_else(|| Error::Crypto("timestamp token without TSTInfo".into()))?
        .decode_as()
        .map_err(crypto_err)?;
    let mut valid = false;
    if let (Some(attrs), Some(cert)) = (&signer_info.signed_attrs, &authority) {
        let digest_ok = attrs
            .iter()
            .find(|a| a.oid == oid::MESSAGE_DIGEST)
            .and_then(|a| a.values.iter().next())
            .and_then(|v| v.decode_as::<OctetString>().ok())
            .is_some_and(|m| m.as_bytes() == digest.digest(&[econtent.as_bytes()]));
        let signed = attrs.to_der().map_err(crypto_err)?;
        valid = digest_ok && check_signature(cert, signer_info, &signed, digest).unwrap_or(false);
    }
    if let Some([a, b]) = ranges {
        let imprint_alg = DigestAlgorithm::from_oid(&info.message_imprint.hash_algorithm.oid);
        valid &= imprint_alg.is_some_and(|alg| alg.digest(&[a, b]) == info.message_imprint.hashed_message.as_bytes());
    }
    Ok(TimestampReport {
        time: info.gen_time.to_system_time(),
        valid,
        authority,
    })
}
