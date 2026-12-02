//! RFC 3161 timestamps: signature timestamps (PAdES B-T), document
//! timestamps (PAdES B-LTA) and an in-process timestamp authority.

use std::time::SystemTime;

use cms::content_info::ContentInfo;
use cms::signed_data::SignedData;
use der::asn1::{GeneralizedTime, Int, OctetString};
use der::{Decode, Encode};
use spki::AlgorithmIdentifier;
use x509_tsp::{MessageImprint, TimeStampReq, TimeStampResp, TspVersion, TstInfo};

use super::cms::{Content, build_signed_data, signing_certificate_attr};
use super::keys::{Certificate, DigestAlgorithm, PrivateKey, crypto_err, oid};
use crate::document::Document;
use crate::error::{Error, Result};
use crate::sign::prepare::prepare_with;
use crate::sign::seed::{signer_constraints, target_seed};
use crate::sign::{SignOptions, SubFilter};

/// Transport to a timestamp authority (TSA). pdfrs builds the request and
/// checks the response; the client only moves bytes, e.g. with an HTTP POST
/// of `application/timestamp-query` to the TSA URL, returning the
/// `application/timestamp-reply` body.
pub trait TimestampClient: Send + Sync {
    /// Sends a DER `TimeStampReq` and returns the DER `TimeStampResp`.
    fn send(&self, request: &[u8]) -> Result<Vec<u8>>;
}

impl<F> TimestampClient for F
where
    F: Fn(&[u8]) -> Result<Vec<u8>> + Send + Sync,
{
    fn send(&self, request: &[u8]) -> Result<Vec<u8>> {
        self(request)
    }
}

fn imprint(digest: DigestAlgorithm, hashed: &[u8]) -> Result<MessageImprint> {
    Ok(MessageImprint {
        hash_algorithm: AlgorithmIdentifier {
            oid: digest.oid(),
            parameters: None,
        },
        hashed_message: OctetString::new(hashed.to_vec()).map_err(crypto_err)?,
    })
}

/// A request nonce: 8 bytes derived from the imprint and the clock, made a
/// positive DER integer.
fn nonce(hashed: &[u8]) -> Result<Int> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut bytes = DigestAlgorithm::Sha256.digest(&[hashed, &now.to_be_bytes()])[..8].to_vec();
    bytes[0] = (bytes[0] & 0x7F) | 0x01;
    Int::new(&bytes).map_err(crypto_err)
}

/// Requests a timestamp token over `hashed` (already hashed with `digest`)
/// and returns the DER `TimeStampToken` after checking that it matches.
pub(crate) fn fetch_token(client: &dyn TimestampClient, digest: DigestAlgorithm, hashed: &[u8]) -> Result<Vec<u8>> {
    let nonce = nonce(hashed)?;
    let request = TimeStampReq {
        version: TspVersion::V1,
        message_imprint: imprint(digest, hashed)?,
        req_policy: None,
        nonce: Some(nonce.clone()),
        cert_req: true,
        extensions: None,
    };
    let response = client.send(&request.to_der().map_err(crypto_err)?)?;
    let response = TimeStampResp::from_der(&response).map_err(crypto_err)?;
    // PKIStatus: 0 = granted, 1 = granted with modifications.
    let status = response.status.status as u8;
    if status > 1 {
        return Err(Error::Crypto(format!("timestamp request rejected (status {status})")));
    }
    let token = response
        .time_stamp_token
        .ok_or_else(|| Error::Crypto("timestamp response without token".into()))?;
    let info = tst_info(&token)?;
    if info.message_imprint.hashed_message.as_bytes() != hashed {
        return Err(Error::Crypto("timestamp token does not match the request".into()));
    }
    if info.nonce.as_ref().is_some_and(|n| *n != nonce) {
        return Err(Error::Crypto("timestamp nonce mismatch".into()));
    }
    token.to_der().map_err(crypto_err)
}

/// The signed data of a token.
pub(crate) fn signed_data(token: &ContentInfo) -> Result<SignedData> {
    if token.content_type != oid::ID_SIGNED_DATA {
        return Err(Error::Crypto("not a CMS SignedData".into()));
    }
    token.content.decode_as().map_err(crypto_err)
}

/// The `TSTInfo` inside a timestamp token.
pub(crate) fn tst_info(token: &ContentInfo) -> Result<TstInfo> {
    let sd = signed_data(token)?;
    if sd.encap_content_info.econtent_type != oid::ID_CT_TST_INFO {
        return Err(Error::Crypto("not a timestamp token".into()));
    }
    let content = sd
        .encap_content_info
        .econtent
        .ok_or_else(|| Error::Crypto("timestamp token without TSTInfo".into()))?;
    let octets: OctetString = content.decode_as().map_err(crypto_err)?;
    TstInfo::from_der(octets.as_bytes()).map_err(crypto_err)
}

/// A timestamp authority running in-process: issues RFC 3161 tokens signed
/// with its own key. Useful for tests and closed environments with an
/// internal TSA. Its certificate must carry the `timeStamping` extended key
/// usage for validators to accept it.
pub struct LocalTimestampAuthority {
    key: PrivateKey,
    chain: Vec<Certificate>,
    policy: const_oid::ObjectIdentifier,
    clock: Box<dyn Fn() -> SystemTime + Send + Sync>,
}

impl std::fmt::Debug for LocalTimestampAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalTimestampAuthority")
            .field("tsa", &self.chain.first().map(Certificate::subject))
            .finish()
    }
}

impl LocalTimestampAuthority {
    /// Creates a TSA with its key and certificate chain (TSA certificate
    /// first). Tokens use the given policy OID (dotted string).
    pub fn new(key: PrivateKey, chain: Vec<Certificate>, policy: &str) -> Result<Self> {
        if chain.is_empty() {
            return Err(Error::InvalidInput("a TSA certificate is required"));
        }
        let policy = const_oid::ObjectIdentifier::new(policy).map_err(crypto_err)?;
        Ok(LocalTimestampAuthority {
            key,
            chain,
            policy,
            clock: Box::new(SystemTime::now),
        })
    }

    /// Uses a fixed or custom clock (for reproducible tests).
    pub fn with_clock(mut self, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    fn respond(&self, request: &[u8]) -> Result<Vec<u8>> {
        let req = TimeStampReq::from_der(request).map_err(crypto_err)?;
        let digest = DigestAlgorithm::from_oid(&req.message_imprint.hash_algorithm.oid)
            .ok_or_else(|| Error::Crypto("unsupported imprint hash".into()))?;
        let now = (self.clock)();
        let serial = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos())
            .to_be_bytes();
        let mut serial = serial.to_vec();
        while serial.len() > 1 && serial[0] == 0 {
            serial.remove(0);
        }
        if serial[0] & 0x80 != 0 {
            serial.insert(0, 0);
        }
        let info = TstInfo {
            version: TspVersion::V1,
            policy: req.req_policy.unwrap_or(self.policy),
            message_imprint: req.message_imprint,
            serial_number: Int::new(&serial).map_err(crypto_err)?,
            gen_time: GeneralizedTime::from_system_time(now).map_err(crypto_err)?,
            accuracy: None,
            ordering: false,
            nonce: req.nonce,
            tsa: None,
            extensions: None,
        };
        let info_der = info.to_der().map_err(crypto_err)?;
        let token = build_signed_data(
            &self.key,
            &self.chain,
            digest,
            &Content {
                content_type: oid::ID_CT_TST_INFO,
                econtent: Some(&info_der),
                digest: &digest.digest(&[&info_der]),
            },
            vec![signing_certificate_attr(&self.chain[0], digest)?],
            None,
        )?;
        // TimeStampResp ::= SEQUENCE { status PKIStatusInfo, timeStampToken }
        // with status = SEQUENCE { INTEGER 0 } (granted).
        let status = [0x30, 0x03, 0x02, 0x01, 0x00];
        let body_len = status.len() + token.len();
        let mut out = vec![0x30];
        der_length(&mut out, body_len);
        out.extend_from_slice(&status);
        out.extend_from_slice(&token);
        Ok(out)
    }
}

fn der_length(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes: Vec<u8> = len.to_be_bytes().iter().copied().skip_while(|&b| b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend_from_slice(&bytes);
    }
}

impl TimestampClient for LocalTimestampAuthority {
    fn send(&self, request: &[u8]) -> Result<Vec<u8>> {
        self.respond(request)
    }
}

/// Adds a **document timestamp** (`/DocTimeStamp`, `ETSI.RFC3161`) as an
/// incremental update: a timestamp token over the whole document, as used
/// by PAdES B-LTA to protect earlier signatures and validation data.
///
/// `options` controls the field name, page and reserved size (default
/// 12288 bytes: the token size depends on the authority); signer metadata is
/// not used by document timestamps.
///
/// Allowed on certified documents that permit no changes (DocMDP P = 1):
/// ISO 32000-2 Table 257 does not count document timestamps as changes.
///
/// In an existing field with a seed value, a required `/DigestMethod`
/// replaces `digest` when that is not listed; required certificate
/// constraints, a signature policy and `/AddRevInfo` cannot be met by a
/// document timestamp ([`Error::SeedValue`]).
pub fn timestamp_document(
    doc: &Document<'_>,
    client: &dyn TimestampClient,
    digest: DigestAlgorithm,
    options: &SignOptions,
) -> Result<Vec<u8>> {
    let digest = match target_seed(doc, options)? {
        Some(seed) => {
            // A document timestamp is itself a timestamp: /TimeStamp is met.
            let open: Vec<&str> = signer_constraints(&seed)
                .into_iter()
                .filter(|c| !matches!(*c, "TimeStamp" | "DigestMethod"))
                .collect();
            if !open.is_empty() {
                return Err(Error::SeedValue(format!(
                    "the field requires {}, which a document timestamp cannot meet",
                    open.join(", ")
                )));
            }
            // The TSA's key type is unknown here: apply the rule as for RSA.
            super::constraints::digest(&seed, digest, super::KeyAlgorithm::Rsa)?
        }
        None => digest,
    };
    let reserved = options.reserved_size.unwrap_or(super::cms::TIMESTAMP_RESERVE);
    let prepared = prepare_with(doc, options, SubFilter::EtsiRfc3161, reserved)?;
    let hashed = digest.digest(prepared.signed_data().parts());
    let token = fetch_token(client, digest, &hashed)?;
    prepared.embed(&token)
}
