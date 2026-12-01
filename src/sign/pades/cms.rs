//! CMS `SignedData` construction (RFC 5652) with CAdES attributes.

use std::time::SystemTime;

use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{
    CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo, SignerInfos,
};
use const_oid::ObjectIdentifier;
use der::asn1::{OctetString, SetOfVec};
use der::{Any, Decode, Encode, Sequence};
use spki::AlgorithmIdentifierOwned;
use x509_cert::attr::Attribute;

use super::keys::{Certificate, DigestAlgorithm, KeyAlgorithm, RawSigner, crypto_err, oid};
use super::timestamp::{self, TimestampClient};
use crate::error::{Error, Result};
use crate::sign::{SignedData as PdfSignedData, Signer, SubFilter};

/// `SigningCertificateV2` (RFC 5035), binding the signer certificate to the
/// signature (required by CAdES / PAdES).
#[derive(Clone, Debug, Sequence)]
pub(crate) struct SigningCertificateV2 {
    pub(crate) certs: Vec<EssCertIdV2>,
}

#[derive(Clone, Debug, Sequence)]
pub(crate) struct EssCertIdV2 {
    /// Omitted for SHA-256 (the DER default).
    #[asn1(optional = "true")]
    pub(crate) hash_algorithm: Option<AlgorithmIdentifierOwned>,
    pub(crate) cert_hash: OctetString,
}

pub(crate) fn attribute(oid: ObjectIdentifier, value: Any) -> Result<Attribute> {
    Ok(Attribute {
        oid,
        values: SetOfVec::try_from(vec![value]).map_err(crypto_err)?,
    })
}

/// Wraps any encodable value (including CHOICE types) as `Any`.
pub(crate) fn any<T: Encode>(value: &T) -> Result<Any> {
    Any::from_der(&value.to_der().map_err(crypto_err)?).map_err(crypto_err)
}

pub(crate) fn digest_id(digest: DigestAlgorithm) -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned {
        oid: digest.oid(),
        parameters: None,
    }
}

fn signature_id(key: KeyAlgorithm, digest: DigestAlgorithm) -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned {
        oid: key.signature_oid(digest),
        // RSA algorithm identifiers carry an explicit NULL; ECDSA ones none.
        parameters: (key == KeyAlgorithm::Rsa).then(Any::null),
    }
}

/// What a `SignedData` is built over.
pub(crate) struct Content<'c> {
    /// `eContentType` (id-data for PDF signatures, id-ct-TSTInfo for tokens).
    pub(crate) content_type: ObjectIdentifier,
    /// Encapsulated content; `None` for detached signatures.
    pub(crate) econtent: Option<&'c [u8]>,
    /// Digest of the signed content (the PDF byte ranges, or `econtent`).
    pub(crate) digest: &'c [u8],
}

/// Builds and DER-encodes a `ContentInfo` wrapping a `SignedData` with one
/// signer.
pub(crate) fn build_signed_data(
    key: &dyn RawSigner,
    chain: &[Certificate],
    digest: DigestAlgorithm,
    content: &Content<'_>,
    extra_signed: Vec<Attribute>,
    timestamp: Option<&dyn TimestampClient>,
) -> Result<Vec<u8>> {
    let signer = chain
        .first()
        .ok_or(Error::InvalidInput("a signer certificate is required"))?;
    let mut attrs = vec![
        attribute(oid::CONTENT_TYPE, any(&content.content_type)?)?,
        attribute(
            oid::MESSAGE_DIGEST,
            any(&OctetString::new(content.digest.to_vec()).map_err(crypto_err)?)?,
        )?,
    ];
    attrs.extend(extra_signed);
    let signed_attrs = SetOfVec::try_from(attrs).map_err(crypto_err)?;
    // The signature covers the DER encoding of the attributes as a SET.
    let to_sign = signed_attrs.to_der().map_err(crypto_err)?;
    let signature = key.sign_raw(&to_sign, digest)?;

    let unsigned_attrs = match timestamp {
        Some(tsa) => {
            let imprint = digest.digest(&[&signature]);
            let token = timestamp::fetch_token(tsa, digest, &imprint)?;
            let token = Any::from_der(&token).map_err(crypto_err)?;
            Some(SetOfVec::try_from(vec![attribute(oid::TIMESTAMP_TOKEN, token)?]).map_err(crypto_err)?)
        }
        None => None,
    };

    let tbs = &signer.x509().tbs_certificate;
    let signer_info = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: tbs.issuer.clone(),
            serial_number: tbs.serial_number.clone(),
        }),
        digest_alg: digest_id(digest),
        signed_attrs: Some(signed_attrs),
        signature_algorithm: signature_id(key.algorithm(), digest),
        signature: OctetString::new(signature).map_err(crypto_err)?,
        unsigned_attrs,
    };
    let certificates = CertificateSet::try_from(
        chain
            .iter()
            .map(|c| CertificateChoices::Certificate(c.x509().clone()))
            .collect::<Vec<_>>(),
    )
    .map_err(crypto_err)?;
    let econtent = match content.econtent {
        Some(bytes) => Some(any(&OctetString::new(bytes.to_vec()).map_err(crypto_err)?)?),
        None => None,
    };
    let signed_data = SignedData {
        // RFC 5652 5.1: v1 for id-data content with IssuerAndSerialNumber, v3 otherwise.
        version: if content.content_type == oid::ID_DATA {
            CmsVersion::V1
        } else {
            CmsVersion::V3
        },
        digest_algorithms: SetOfVec::try_from(vec![digest_id(digest)]).map_err(crypto_err)?,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: content.content_type,
            econtent,
        },
        certificates: Some(certificates),
        crls: None,
        signer_infos: SignerInfos::try_from(vec![signer_info]).map_err(crypto_err)?,
    };
    ContentInfo {
        content_type: oid::ID_SIGNED_DATA,
        content: any(&signed_data)?,
    }
    .to_der()
    .map_err(crypto_err)
}

/// `SigningCertificateV2` attribute for `cert`.
pub(crate) fn signing_certificate_attr(cert: &Certificate, digest: DigestAlgorithm) -> Result<Attribute> {
    let value = SigningCertificateV2 {
        certs: vec![EssCertIdV2 {
            hash_algorithm: (digest != DigestAlgorithm::Sha256).then(|| digest_id(digest)),
            cert_hash: OctetString::new(digest.digest(&[cert.der()])).map_err(crypto_err)?,
        }],
    };
    attribute(oid::SIGNING_CERTIFICATE_V2, any(&value)?)
}

/// Signs PDF documents with a CMS signature.
///
/// By default it produces a **PAdES baseline** signature (CAdES detached,
/// `ETSI.CAdES.detached`) with the `signing-certificate-v2` attribute and no
/// `signing-time` attribute (PAdES puts the time in the signature
/// dictionary). With [`CmsSigner::pades`]`(false)` it produces a classic
/// `adbe.pkcs7.detached` signature with a `signing-time` attribute.
/// Adding a [`TimestampClient`] embeds a signature timestamp (PAdES B-T).
pub struct CmsSigner {
    key: Box<dyn RawSigner>,
    chain: Vec<Certificate>,
    digest: DigestAlgorithm,
    pades: bool,
    timestamp: Option<Box<dyn TimestampClient>>,
}

impl std::fmt::Debug for CmsSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CmsSigner")
            .field("algorithm", &self.key.algorithm())
            .field("signer", &self.chain.first().map(Certificate::subject))
            .field("digest", &self.digest)
            .field("pades", &self.pades)
            .field("timestamp", &self.timestamp.is_some())
            .finish()
    }
}

impl CmsSigner {
    /// Creates a signer from a key and its certificate chain (signer
    /// certificate first, then intermediates; the root is optional).
    pub fn new(key: impl RawSigner + 'static, chain: Vec<Certificate>) -> Result<Self> {
        if chain.is_empty() {
            return Err(Error::InvalidInput("a signer certificate is required"));
        }
        Ok(CmsSigner {
            key: Box::new(key),
            chain,
            digest: DigestAlgorithm::default(),
            pades: true,
            timestamp: None,
        })
    }

    /// Sets the digest algorithm (default SHA-256).
    pub fn with_digest(mut self, digest: DigestAlgorithm) -> Self {
        self.digest = digest;
        self
    }

    /// PAdES/CAdES (`true`, default) or classic PKCS#7 (`false`).
    pub fn pades(mut self, yes: bool) -> Self {
        self.pades = yes;
        self
    }

    /// Embeds a signature timestamp from `client` (PAdES B-T).
    pub fn with_timestamp(mut self, client: impl TimestampClient + 'static) -> Self {
        self.timestamp = Some(Box::new(client));
        self
    }

    /// The `/SubFilter` matching this signer's format.
    pub fn sub_filter(&self) -> SubFilter {
        if self.pades {
            SubFilter::EtsiCadesDetached
        } else {
            SubFilter::AdbePkcs7Detached
        }
    }

    /// An upper bound for the signature size, to reserve in the document.
    ///
    /// Without a timestamp it is the exact size of the CMS structure, built
    /// once with a dummy signature of the key's maximum length
    /// ([`RawSigner::max_signature_len`]), plus 32 bytes of slack. With a
    /// timestamp, whose token size depends on the authority (it carries the
    /// TSA's own certificates), 12288 bytes are added.
    pub fn estimated_size(&self) -> usize {
        let probe = SizeProbe {
            algorithm: self.key.algorithm(),
            len: self.key.max_signature_len(),
        };
        let digest = self.digest.digest(&[]);
        let exact = self
            .signed_attributes()
            .and_then(|extra| self.build(&probe, &digest, extra, None))
            .map(|der| der.len())
            // Unreachable in practice (the real signature would fail the same
            // way); a generous bound keeps signing possible.
            .unwrap_or_else(|_| self.chain.iter().map(|c| c.der().len()).sum::<usize>() + 3072);
        let timestamp = if self.timestamp.is_some() { TIMESTAMP_RESERVE } else { 0 };
        exact + SIZE_SLACK + timestamp
    }

    /// Signer-specific signed attributes: `signing-certificate-v2` (PAdES)
    /// or `signing-time` (PKCS#7).
    fn signed_attributes(&self) -> Result<Vec<Attribute>> {
        Ok(if self.pades {
            vec![signing_certificate_attr(&self.chain[0], self.digest)?]
        } else {
            let time = x509_cert::time::Time::try_from(SystemTime::now()).map_err(crypto_err)?;
            vec![attribute(oid::SIGNING_TIME, any(&time)?)?]
        })
    }

    fn build(
        &self,
        key: &dyn RawSigner,
        digest: &[u8],
        extra: Vec<Attribute>,
        timestamp: Option<&dyn TimestampClient>,
    ) -> Result<Vec<u8>> {
        build_signed_data(
            key,
            &self.chain,
            self.digest,
            &Content {
                content_type: oid::ID_DATA,
                econtent: None,
                digest,
            },
            extra,
            timestamp,
        )
    }
}

/// Bytes added to the computed CMS size in [`CmsSigner::estimated_size`]:
/// covers encodings whose length can vary between the estimate and the real
/// signature (e.g. `signing-time` switching from UTCTime to GeneralizedTime).
const SIZE_SLACK: usize = 32;

/// Bytes reserved for a signature timestamp token in
/// [`CmsSigner::estimated_size`] (the token's size depends on the TSA).
pub(crate) const TIMESTAMP_RESERVE: usize = 12 * 1024;

/// A stand-in key returning a maximum-length dummy signature, to measure the
/// encoded CMS size without signing.
struct SizeProbe {
    algorithm: KeyAlgorithm,
    len: usize,
}

impl RawSigner for SizeProbe {
    fn algorithm(&self) -> KeyAlgorithm {
        self.algorithm
    }

    fn sign_raw(&self, _: &[u8], _: DigestAlgorithm) -> Result<Vec<u8>> {
        Ok(vec![0xFF; self.len])
    }

    fn max_signature_len(&self) -> usize {
        self.len
    }
}

impl CmsSigner {
    /// The digest algorithm of the document hash.
    pub(crate) fn digest_algorithm(&self) -> DigestAlgorithm {
        self.digest
    }

    /// Signs an already computed document digest (made with
    /// [`CmsSigner::digest_algorithm`]).
    pub(crate) fn sign_digest(&self, digest: &[u8]) -> Result<Vec<u8>> {
        let extra = self.signed_attributes()?;
        self.build(self.key.as_ref(), digest, extra, self.timestamp.as_deref())
    }
}

impl Signer for CmsSigner {
    fn sign(&self, data: &PdfSignedData<'_>) -> Result<Vec<u8>> {
        self.sign_digest(&self.digest.digest(data.parts()))
    }

    fn estimated_size(&self) -> Option<usize> {
        Some(CmsSigner::estimated_size(self))
    }
}
