//! Digest algorithms, raw signers, private keys and certificates.

use std::time::SystemTime;

use const_oid::ObjectIdentifier;
use der::{Decode, Encode};
use sha2::Digest;

use crate::error::{Error, Result};

pub(crate) fn crypto_err(e: impl std::fmt::Display) -> Error {
    Error::Crypto(e.to_string())
}

/// Header length and content length of the DER element at the start of
/// `der` (single-byte tags, definite lengths up to four length bytes).
fn element_len(der: &[u8]) -> Option<(usize, usize)> {
    let first = *der.get(1)?;
    if first < 0x80 {
        return Some((2, usize::from(first)));
    }
    let n = usize::from(first & 0x7F);
    if n == 0 || n > 4 {
        return None;
    }
    let len = der
        .get(2..2 + n)?
        .iter()
        .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
    Some((2 + n, len))
}

/// The first element inside the DER SEQUENCE `der`, as encoded: the signed
/// part of a certificate, CRL or OCSP response.
pub(crate) fn first_element(der: &[u8]) -> Option<&[u8]> {
    let (header, len) = element_len(der)?;
    let inner = der.get(header..header.checked_add(len)?)?;
    let (h, l) = element_len(inner)?;
    inner.get(..h.checked_add(l)?)
}

pub(crate) mod oid {
    use const_oid::ObjectIdentifier as Oid;

    pub(crate) const SHA256: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.1");
    pub(crate) const SHA384: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.2");
    pub(crate) const SHA512: Oid = Oid::new_unwrap("2.16.840.1.101.3.4.2.3");
    pub(crate) const RSA_ENCRYPTION: Oid = Oid::new_unwrap("1.2.840.113549.1.1.1");
    pub(crate) const SHA256_WITH_RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.11");
    pub(crate) const SHA384_WITH_RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.12");
    pub(crate) const SHA512_WITH_RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.13");
    pub(crate) const EC_PUBLIC_KEY: Oid = Oid::new_unwrap("1.2.840.10045.2.1");
    pub(crate) const SECP256R1: Oid = Oid::new_unwrap("1.2.840.10045.3.1.7");
    pub(crate) const SECP384R1: Oid = Oid::new_unwrap("1.3.132.0.34");
    pub(crate) const ECDSA_SHA256: Oid = Oid::new_unwrap("1.2.840.10045.4.3.2");
    pub(crate) const ECDSA_SHA384: Oid = Oid::new_unwrap("1.2.840.10045.4.3.3");
    pub(crate) const ECDSA_SHA512: Oid = Oid::new_unwrap("1.2.840.10045.4.3.4");
    pub(crate) const ID_DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.1");
    pub(crate) const ID_SIGNED_DATA: Oid = Oid::new_unwrap("1.2.840.113549.1.7.2");
    pub(crate) const ID_CT_TST_INFO: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.1.4");
    pub(crate) const CONTENT_TYPE: Oid = Oid::new_unwrap("1.2.840.113549.1.9.3");
    pub(crate) const MESSAGE_DIGEST: Oid = Oid::new_unwrap("1.2.840.113549.1.9.4");
    pub(crate) const SIGNING_TIME: Oid = Oid::new_unwrap("1.2.840.113549.1.9.5");
    pub(crate) const SIGNING_CERTIFICATE_V2: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.47");
    pub(crate) const TIMESTAMP_TOKEN: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.14");
    /// `id-aa-ets-sigPolicyId` (CAdES signature-policy-identifier).
    pub(crate) const SIG_POLICY_ID: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.15");
    pub(crate) const SHA1: Oid = Oid::new_unwrap("1.3.14.3.2.26");
    pub(crate) const SHA1_WITH_RSA: Oid = Oid::new_unwrap("1.2.840.113549.1.1.5");
    /// `id-ri-ocsp-response`: an OCSP response in CMS `RevocationInfoChoices`.
    pub(crate) const RI_OCSP_RESPONSE: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.16.2");
    /// `adbe-revocationInfoArchival`: revocation data as a signed attribute.
    pub(crate) const ADBE_REVOCATION_ARCHIVAL: Oid = Oid::new_unwrap("1.2.840.113583.1.1.8");
    pub(crate) const RIPEMD160: Oid = Oid::new_unwrap("1.3.36.3.2.1");
    pub(crate) const KEY_USAGE: Oid = Oid::new_unwrap("2.5.29.15");
}

/// Hash algorithm used for the document digest and the CMS signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum DigestAlgorithm {
    /// SHA-256 (default).
    #[default]
    Sha256,
    /// SHA-384.
    Sha384,
    /// SHA-512.
    Sha512,
}

impl DigestAlgorithm {
    pub(crate) fn oid(self) -> ObjectIdentifier {
        match self {
            DigestAlgorithm::Sha256 => oid::SHA256,
            DigestAlgorithm::Sha384 => oid::SHA384,
            DigestAlgorithm::Sha512 => oid::SHA512,
        }
    }

    pub(crate) fn from_oid(oid: &ObjectIdentifier) -> Option<Self> {
        match *oid {
            oid::SHA256 => Some(DigestAlgorithm::Sha256),
            oid::SHA384 => Some(DigestAlgorithm::Sha384),
            oid::SHA512 => Some(DigestAlgorithm::Sha512),
            _ => None,
        }
    }

    /// From a PDF digest name (`SHA256`, `SHA384`, `SHA512`; ISO 32000-2
    /// Table 260).
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_uppercase().as_str() {
            "SHA256" => Some(DigestAlgorithm::Sha256),
            "SHA384" => Some(DigestAlgorithm::Sha384),
            "SHA512" => Some(DigestAlgorithm::Sha512),
            _ => None,
        }
    }

    /// The PDF name of the algorithm (`SHA256`, ...).
    pub(crate) fn name(self) -> &'static str {
        match self {
            DigestAlgorithm::Sha256 => "SHA256",
            DigestAlgorithm::Sha384 => "SHA384",
            DigestAlgorithm::Sha512 => "SHA512",
        }
    }

    /// Digest of the concatenation of `parts`.
    pub(crate) fn digest(self, parts: &[&[u8]]) -> Vec<u8> {
        let mut h = self.hasher();
        for p in parts {
            h.update(p);
        }
        h.finalize()
    }

    /// An incremental hasher for this algorithm.
    pub(crate) fn hasher(self) -> Hasher {
        match self {
            DigestAlgorithm::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
            DigestAlgorithm::Sha384 => Hasher::Sha384(sha2::Sha384::new()),
            DigestAlgorithm::Sha512 => Hasher::Sha512(sha2::Sha512::new()),
        }
    }
}

/// A running digest. Cloning it captures the state after the bytes hashed so
/// far, so a common prefix is hashed only once (see
/// [`sign_many`](super::sign_many)).
#[derive(Clone)]
pub(crate) enum Hasher {
    Sha256(sha2::Sha256),
    Sha384(sha2::Sha384),
    Sha512(sha2::Sha512),
}

impl Hasher {
    pub(crate) fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Sha256(h) => h.update(data),
            Hasher::Sha384(h) => h.update(data),
            Hasher::Sha512(h) => h.update(data),
        }
    }

    pub(crate) fn finalize(self) -> Vec<u8> {
        match self {
            Hasher::Sha256(h) => h.finalize().to_vec(),
            Hasher::Sha384(h) => h.finalize().to_vec(),
            Hasher::Sha512(h) => h.finalize().to_vec(),
        }
    }
}

/// Type of a signing key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyAlgorithm {
    /// RSA with PKCS#1 v1.5 padding.
    Rsa,
    /// ECDSA on NIST P-256.
    EcdsaP256,
    /// ECDSA on NIST P-384.
    EcdsaP384,
}

impl KeyAlgorithm {
    /// CMS `signatureAlgorithm` identifier for this key with `digest`.
    pub(crate) fn signature_oid(self, digest: DigestAlgorithm) -> ObjectIdentifier {
        match (self, digest) {
            (KeyAlgorithm::Rsa, DigestAlgorithm::Sha256) => oid::SHA256_WITH_RSA,
            (KeyAlgorithm::Rsa, DigestAlgorithm::Sha384) => oid::SHA384_WITH_RSA,
            (KeyAlgorithm::Rsa, DigestAlgorithm::Sha512) => oid::SHA512_WITH_RSA,
            (_, DigestAlgorithm::Sha256) => oid::ECDSA_SHA256,
            (_, DigestAlgorithm::Sha384) => oid::ECDSA_SHA384,
            (_, DigestAlgorithm::Sha512) => oid::ECDSA_SHA512,
        }
    }

    /// Longest signature for this key type: the DER `ECDSA-Sig-Value`
    /// maximum for ECDSA, and 512 bytes (keys up to 4096 bits) for RSA,
    /// whose modulus size the type alone does not tell.
    pub(crate) fn max_signature_len(self) -> usize {
        match self {
            KeyAlgorithm::Rsa => 512,
            // SEQUENCE header + two INTEGERs of up to 33 / 49 bytes (sign byte).
            KeyAlgorithm::EcdsaP256 => 2 + 2 * (2 + 33),
            KeyAlgorithm::EcdsaP384 => 2 + 2 * (2 + 49),
        }
    }
}

/// Low-level signing primitive: software keys, PKCS#11 tokens, remote
/// signing services. The CMS structure around the signature is built by
/// [`CmsSigner`](super::CmsSigner).
pub trait RawSigner: Send + Sync {
    /// The key type.
    fn algorithm(&self) -> KeyAlgorithm;

    /// Signs `message` (the DER-encoded signed attributes) hashed with
    /// `digest`. Returns a PKCS#1 v1.5 signature for RSA, or a DER-encoded
    /// `ECDSA-Sig-Value` for ECDSA.
    fn sign_raw(&self, message: &[u8], digest: DigestAlgorithm) -> Result<Vec<u8>>;

    /// Upper bound of the length of [`RawSigner::sign_raw`] results, used to
    /// size the space reserved in the document. The default depends on
    /// [`RawSigner::algorithm`]: 512 bytes for RSA (keys up to 4096 bits;
    /// override it for larger keys, or to save space with smaller ones) and
    /// the DER maximum for ECDSA (72 bytes for P-256, 104 for P-384).
    fn max_signature_len(&self) -> usize {
        self.algorithm().max_signature_len()
    }
}

enum KeyInner {
    Rsa(Box<rsa::RsaPrivateKey>),
    P256(p256::ecdsa::SigningKey),
    P384(p384::ecdsa::SigningKey),
}

/// A software private key (RSA, ECDSA P-256 or P-384) loaded from PKCS#8.
///
/// RSA signing in the underlying `rsa` crate is not hardened against timing
/// side channels (RUSTSEC-2023-0071): for keys on shared or exposed
/// machines, prefer ECDSA keys or a hardware token (PKCS#11). ECDSA P-256
/// keys are also much faster to sign with (about 9× faster than RSA-2048).
pub struct PrivateKey(KeyInner);

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PrivateKey({:?})", self.algorithm()) // Never print key material.
    }
}

impl PrivateKey {
    /// Loads an unencrypted PKCS#8 private key (DER).
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self> {
        use pkcs8::DecodePrivateKey;
        let info = pkcs8::PrivateKeyInfo::try_from(der).map_err(crypto_err)?;
        let inner = match info.algorithm.oid {
            oid::RSA_ENCRYPTION => {
                KeyInner::Rsa(Box::new(rsa::RsaPrivateKey::from_pkcs8_der(der).map_err(crypto_err)?))
            }
            oid::EC_PUBLIC_KEY => {
                let curve: ObjectIdentifier = info
                    .algorithm
                    .parameters
                    .ok_or_else(|| Error::Crypto("EC key without curve".into()))?
                    .decode_as()
                    .map_err(crypto_err)?;
                match curve {
                    oid::SECP256R1 => KeyInner::P256(p256::ecdsa::SigningKey::from_pkcs8_der(der).map_err(crypto_err)?),
                    oid::SECP384R1 => KeyInner::P384(p384::ecdsa::SigningKey::from_pkcs8_der(der).map_err(crypto_err)?),
                    _ => return Err(Error::Crypto(format!("unsupported elliptic curve {curve}"))),
                }
            }
            other => return Err(Error::Crypto(format!("unsupported key algorithm {other}"))),
        };
        Ok(PrivateKey(inner))
    }

    /// Loads an unencrypted PKCS#8 private key (PEM, `-----BEGIN PRIVATE KEY-----`).
    pub fn from_pkcs8_pem(pem: &str) -> Result<Self> {
        let (label, der) = der::pem::decode_vec(pem.trim().as_bytes()).map_err(crypto_err)?;
        if label != "PRIVATE KEY" {
            return Err(Error::Crypto(format!("expected a PKCS#8 PRIVATE KEY, found {label}")));
        }
        Self::from_pkcs8_der(&der)
    }

    /// The public key as DER `SubjectPublicKeyInfo`.
    pub fn public_key_der(&self) -> Result<Vec<u8>> {
        use pkcs8::EncodePublicKey;
        let doc = match &self.0 {
            KeyInner::Rsa(k) => k.to_public_key().to_public_key_der(),
            KeyInner::P256(k) => k.verifying_key().to_public_key_der(),
            KeyInner::P384(k) => k.verifying_key().to_public_key_der(),
        }
        .map_err(crypto_err)?;
        Ok(doc.as_bytes().to_vec())
    }
}

impl RawSigner for PrivateKey {
    fn algorithm(&self) -> KeyAlgorithm {
        match self.0 {
            KeyInner::Rsa(_) => KeyAlgorithm::Rsa,
            KeyInner::P256(_) => KeyAlgorithm::EcdsaP256,
            KeyInner::P384(_) => KeyAlgorithm::EcdsaP384,
        }
    }

    fn max_signature_len(&self) -> usize {
        match &self.0 {
            KeyInner::Rsa(k) => rsa::traits::PublicKeyParts::size(k.as_ref()),
            _ => self.algorithm().max_signature_len(),
        }
    }

    fn sign_raw(&self, message: &[u8], digest: DigestAlgorithm) -> Result<Vec<u8>> {
        use signature::hazmat::PrehashSigner;
        match &self.0 {
            KeyInner::Rsa(k) => {
                // Signs the hash with the borrowed key (no per-signature key copy).
                let hash = digest.digest(&[message]);
                let padding = match digest {
                    DigestAlgorithm::Sha256 => rsa::Pkcs1v15Sign::new::<sha2::Sha256>(),
                    DigestAlgorithm::Sha384 => rsa::Pkcs1v15Sign::new::<sha2::Sha384>(),
                    DigestAlgorithm::Sha512 => rsa::Pkcs1v15Sign::new::<sha2::Sha512>(),
                };
                k.sign(padding, &hash).map_err(crypto_err)
            }
            KeyInner::P256(k) => {
                let hash = digest.digest(&[message]);
                let sig: p256::ecdsa::Signature = k.sign_prehash(&hash).map_err(crypto_err)?;
                Ok(sig.to_der().as_bytes().to_vec())
            }
            KeyInner::P384(k) => {
                let hash = digest.digest(&[message]);
                let sig: p384::ecdsa::Signature = k.sign_prehash(&hash).map_err(crypto_err)?;
                Ok(sig.to_der().as_bytes().to_vec())
            }
        }
    }
}

/// An X.509 certificate.
#[derive(Clone)]
pub struct Certificate {
    der: Vec<u8>,
    parsed: x509_cert::Certificate,
}

impl std::fmt::Debug for Certificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Certificate")
            .field("subject", &self.subject())
            .field("issuer", &self.issuer())
            .finish()
    }
}

impl PartialEq for Certificate {
    fn eq(&self, other: &Self) -> bool {
        self.der == other.der
    }
}

impl Certificate {
    /// Parses a DER-encoded certificate.
    pub fn from_der(der: &[u8]) -> Result<Self> {
        let parsed = x509_cert::Certificate::from_der(der).map_err(crypto_err)?;
        Ok(Certificate {
            der: der.to_vec(),
            parsed,
        })
    }

    /// Parses every `CERTIFICATE` block of a PEM text, in order (e.g. a
    /// chain: signer first, then intermediates).
    pub fn from_pem(pem: &str) -> Result<Vec<Self>> {
        const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
        const END: &str = "-----END CERTIFICATE-----";
        let mut out = Vec::new();
        let mut rest = pem;
        while let Some(start) = rest.find(BEGIN) {
            let Some(end) = rest[start..].find(END).map(|e| start + e + END.len()) else {
                return Err(Error::Crypto("unterminated PEM certificate".into()));
            };
            let (_, der) = der::pem::decode_vec(&rest.as_bytes()[start..end]).map_err(crypto_err)?;
            out.push(Self::from_der(&der)?);
            rest = &rest[end..];
        }
        if out.is_empty() {
            return Err(Error::Crypto("no PEM certificate found".into()));
        }
        Ok(out)
    }

    /// The DER encoding.
    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// Subject distinguished name (RFC 4514 style).
    pub fn subject(&self) -> String {
        self.parsed.tbs_certificate.subject.to_string()
    }

    /// Issuer distinguished name (RFC 4514 style).
    pub fn issuer(&self) -> String {
        self.parsed.tbs_certificate.issuer.to_string()
    }

    /// Serial number as uppercase hex.
    pub fn serial_hex(&self) -> String {
        self.parsed
            .tbs_certificate
            .serial_number
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect()
    }

    /// Start of the validity period.
    pub fn not_before(&self) -> SystemTime {
        self.parsed.tbs_certificate.validity.not_before.to_system_time()
    }

    /// End of the validity period.
    pub fn not_after(&self) -> SystemTime {
        self.parsed.tbs_certificate.validity.not_after.to_system_time()
    }

    /// The public key as DER `SubjectPublicKeyInfo`.
    pub fn public_key_der(&self) -> Result<Vec<u8>> {
        self.parsed
            .tbs_certificate
            .subject_public_key_info
            .to_der()
            .map_err(crypto_err)
    }

    pub(crate) fn x509(&self) -> &x509_cert::Certificate {
        &self.parsed
    }

    /// The `tbsCertificate` bytes exactly as encoded (what the issuer
    /// signed), without re-encoding.
    pub(crate) fn tbs_bytes(&self) -> Option<&[u8]> {
        first_element(&self.der)
    }

    pub(crate) fn from_x509(parsed: x509_cert::Certificate) -> Result<Self> {
        let der = parsed.to_der().map_err(crypto_err)?;
        Ok(Certificate { der, parsed })
    }
}
