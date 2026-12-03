//! Revocation checking with OCSP responses (RFC 6960) and CRLs (RFC 5280
//! 6.3), from the document, from the caller, or fetched through a
//! [`RevocationFetcher`].
//!
//! A response or CRL counts for a validation time `t` when it is
//! authentic (signed by the certificate's issuer, or by an OCSP responder
//! the issuer delegated with `id-kp-OCSPSigning`), applies to the
//! certificate, and is fresh for `t`: issued at or after `t`, or `t` falls
//! between its `thisUpdate` and `nextUpdate`. Without `nextUpdate` it is
//! fresh for [`MAX_AGE_WITHOUT_NEXT_UPDATE`] after `thisUpdate`. A "good"
//! answer issued after the certificate expired only counts with an OCSP
//! archive cutoff or a CRL `expiredCertsOnCRL` date covering the expiry,
//! since issuers may drop expired certificates.
//!
//! Not supported (such data is skipped): indirect CRLs, delta CRLs, CRLs
//! partitioned by reason, and checking the revocation of delegated OCSP
//! responders (only their issuance, usage and validity are checked).

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use const_oid::ObjectIdentifier as Oid;
use der::asn1::{GeneralizedTime, OctetString};
use der::{Decode, Encode};
use sha1::Digest;
use spki::AlgorithmIdentifierOwned;
use x509_cert::crl::CertificateList;
use x509_cert::ext::pkix::name::{DistributionPointName, GeneralName};
use x509_cert::ext::pkix::{CrlReason, ExtendedKeyUsage, IssuingDistributionPoint};
use x509_ocsp::{BasicOcspResponse, CertId, CertStatus, OcspRequest, OcspResponse, OcspResponseStatus, ResponderId};

use super::keys::{Certificate, DigestAlgorithm, first_element, oid};
use super::path::{self, ext};
use super::trust::{RevocationFetcher, RevocationKind, RevocationOrigin, RevocationReason, RevocationSource};
use super::verify::{issued_by, verify_signed};

/// How long a response or CRL without `nextUpdate` stays fresh.
pub(crate) const MAX_AGE_WITHOUT_NEXT_UPDATE: Duration = Duration::from_secs(24 * 3600);

const ID_PKIX_OCSP_BASIC: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.48.1.1");
const ID_PKIX_OCSP_ARCHIVE_CUTOFF: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.48.1.6");
const CRL_NUMBER: Oid = Oid::new_unwrap("2.5.29.20");
const DELTA_CRL_INDICATOR: Oid = Oid::new_unwrap("2.5.29.27");
const ISSUING_DISTRIBUTION_POINT: Oid = Oid::new_unwrap("2.5.29.28");
const EXPIRED_CERTS_ON_CRL: Oid = Oid::new_unwrap("2.5.29.60");
const REASON_CODE: Oid = Oid::new_unwrap("2.5.29.21");
const INVALIDITY_DATE: Oid = Oid::new_unwrap("2.5.29.24");

/// Revocation status of one certificate at the validation time, as found.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Finding {
    Good(RevocationSource),
    Revoked {
        time: SystemTime,
        reason: Option<RevocationReason>,
        source: RevocationSource,
    },
    /// No usable data; the text says what was tried.
    Unknown(String),
}

struct Crl {
    list: CertificateList,
    tbs: Vec<u8>,
    origin: RevocationOrigin,
}

struct Ocsp {
    basic: BasicOcspResponse,
    tbs: Vec<u8>,
    origin: RevocationOrigin,
}

/// The revocation data available to a validation.
#[derive(Default)]
pub(crate) struct Evidence {
    crls: Vec<Crl>,
    ocsps: Vec<Ocsp>,
    /// Encodings already added (duplicates are skipped).
    seen: HashSet<Vec<u8>>,
    /// URLs already fetched (each once per validation).
    fetched: HashSet<String>,
}

impl Evidence {
    /// Adds a DER (or PEM) CRL; `false` if it cannot be parsed.
    pub(crate) fn add_crl(&mut self, data: &[u8], origin: RevocationOrigin) -> bool {
        let der = match der::pem::decode_vec(data) {
            Ok(("X509 CRL", der)) => der,
            _ => data.to_vec(),
        };
        if self.seen.contains(&der) {
            return true;
        }
        let (Ok(list), Some(tbs)) = (CertificateList::from_der(&der), first_element(&der)) else {
            return false;
        };
        let tbs = tbs.to_vec();
        self.seen.insert(der);
        self.crls.push(Crl { list, tbs, origin });
        true
    }

    /// Adds a DER `OCSPResponse`; `false` if it cannot be parsed or is not a
    /// successful basic response.
    pub(crate) fn add_ocsp(&mut self, der: &[u8], origin: RevocationOrigin) -> bool {
        if self.seen.contains(der) {
            return true;
        }
        let Ok(response) = OcspResponse::from_der(der) else {
            return false;
        };
        let Some(bytes) = response.response_bytes else {
            return false;
        };
        if response.response_status != OcspResponseStatus::Successful || bytes.response_type != ID_PKIX_OCSP_BASIC {
            return false;
        }
        let raw = bytes.response.as_bytes();
        let (Ok(basic), Some(tbs)) = (BasicOcspResponse::from_der(raw), first_element(raw)) else {
            return false;
        };
        let tbs = tbs.to_vec();
        self.seen.insert(der.to_vec());
        self.ocsps.push(Ocsp { basic, tbs, origin });
        true
    }

    /// The revocation status of `cert` (issued by `issuer`) at `time`. When
    /// the data at hand is not conclusive and a `fetcher` is given, the
    /// certificate's OCSP responders, then its CRL distribution points, are
    /// asked. `pool` holds certificates that may identify delegated OCSP
    /// responders.
    pub(crate) fn status(
        &mut self,
        cert: &Certificate,
        issuer: &Certificate,
        time: SystemTime,
        pool: &[Certificate],
        fetcher: Option<&dyn RevocationFetcher>,
    ) -> Finding {
        if let Some(found) = self.evaluate(cert, issuer, time, pool) {
            return found;
        }
        let mut tried = Vec::new();
        if let Some(fetcher) = fetcher {
            let (ocsp_urls, crl_urls) = path::revocation_urls(cert);
            for url in ocsp_urls {
                if !self.fetched.insert(url.clone()) {
                    continue;
                }
                let added = ocsp_request(cert, issuer)
                    .ok_or_else(|| "cannot build the request".to_string())
                    .and_then(|req| fetcher.fetch_ocsp(&url, &req).map_err(|e| e.to_string()))
                    .and_then(|resp| {
                        self.add_ocsp(&resp, RevocationOrigin::Fetched)
                            .then_some(())
                            .ok_or_else(|| "unusable response".to_string())
                    });
                if let Err(e) = added {
                    tried.push(format!("OCSP {url}: {e}"));
                }
                if let Some(found) = self.evaluate(cert, issuer, time, pool) {
                    return found;
                }
            }
            for url in crl_urls {
                if !self.fetched.insert(url.clone()) {
                    continue;
                }
                let added = fetcher.fetch_crl(&url).map_err(|e| e.to_string()).and_then(|crl| {
                    self.add_crl(&crl, RevocationOrigin::Fetched)
                        .then_some(())
                        .ok_or_else(|| "unusable CRL".to_string())
                });
                if let Err(e) = added {
                    tried.push(format!("CRL {url}: {e}"));
                }
                if let Some(found) = self.evaluate(cert, issuer, time, pool) {
                    return found;
                }
            }
        }
        let mut text = "no usable OCSP response or CRL".to_string();
        if !tried.is_empty() {
            text = format!("{text} ({})", tried.join("; "));
        }
        Finding::Unknown(text)
    }

    /// The status from the data at hand: revoked if any authentic, fresh
    /// source says it was revoked by `time`, else good if one says so.
    fn evaluate(
        &self,
        cert: &Certificate,
        issuer: &Certificate,
        time: SystemTime,
        pool: &[Certificate],
    ) -> Option<Finding> {
        let mut good = None;
        let findings = self
            .ocsps
            .iter()
            .filter_map(|o| ocsp_status(o, cert, issuer, time, pool))
            .chain(self.crls.iter().filter_map(|c| crl_status(c, cert, issuer, time)));
        for finding in findings {
            match finding {
                Finding::Revoked { time: when, .. } if when <= time => return Some(finding),
                // Revoked only after the validation time: good at that time.
                Finding::Revoked { source, .. } => good = good.or(Some(Finding::Good(source))),
                Finding::Good(_) => good = good.or(Some(finding)),
                Finding::Unknown(_) => {}
            }
        }
        good
    }
}

/// Fresh for `time` (see the module documentation).
fn fresh(this_update: SystemTime, next_update: Option<SystemTime>, time: SystemTime) -> bool {
    if this_update >= time {
        return true;
    }
    match next_update {
        Some(next) => time <= next,
        None => time
            .duration_since(this_update)
            .is_ok_and(|age| age <= MAX_AGE_WITHOUT_NEXT_UPDATE),
    }
}

fn hash(alg: Oid, data: &[u8]) -> Option<Vec<u8>> {
    if alg == oid::SHA1 {
        return Some(sha1::Sha1::digest(data).to_vec());
    }
    DigestAlgorithm::from_oid(&alg).map(|d| d.digest(&[data]))
}

fn key_bits(cert: &Certificate) -> &[u8] {
    cert.x509()
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .raw_bytes()
}

fn cert_id_matches(id: &CertId, cert: &Certificate, issuer: &Certificate) -> bool {
    let tbs = &cert.x509().tbs_certificate;
    if id.serial_number != tbs.serial_number {
        return false;
    }
    let alg = id.hash_algorithm.oid;
    let key_ok = hash(alg, key_bits(issuer)).is_some_and(|h| h == id.issuer_key_hash.as_bytes());
    // The issuer field of the certificate, or (if encoded differently) the
    // issuer's subject.
    let names = [tbs.issuer.to_der().ok(), path::subject_der(issuer)];
    let name_ok = names
        .iter()
        .flatten()
        .any(|n| hash(alg, n).is_some_and(|h| h == id.issuer_name_hash.as_bytes()));
    key_ok && name_ok
}

/// A DER `OCSPRequest` for `cert` (SHA-1 `CertID`, the form every responder
/// understands; no nonce, so responses can be cached).
pub(crate) fn ocsp_request(cert: &Certificate, issuer: &Certificate) -> Option<Vec<u8>> {
    let name = path::subject_der(issuer)?;
    let id = CertId {
        hash_algorithm: AlgorithmIdentifierOwned {
            oid: oid::SHA1,
            parameters: Some(der::asn1::Null.into()),
        },
        issuer_name_hash: OctetString::new(sha1::Sha1::digest(&name).to_vec()).ok()?,
        issuer_key_hash: OctetString::new(sha1::Sha1::digest(key_bits(issuer)).to_vec()).ok()?,
        serial_number: cert.x509().tbs_certificate.serial_number.clone(),
    };
    OcspRequest {
        tbs_request: x509_ocsp::TbsRequest {
            version: Default::default(),
            requestor_name: None,
            request_list: vec![x509_ocsp::Request {
                req_cert: id,
                single_request_extensions: None,
            }],
            request_extensions: None,
        },
        optional_signature: None,
    }
    .to_der()
    .ok()
}

fn reason(r: CrlReason) -> RevocationReason {
    match r {
        CrlReason::KeyCompromise => RevocationReason::KeyCompromise,
        CrlReason::CaCompromise => RevocationReason::CaCompromise,
        CrlReason::AffiliationChanged => RevocationReason::AffiliationChanged,
        CrlReason::Superseded => RevocationReason::Superseded,
        CrlReason::CessationOfOperation => RevocationReason::CessationOfOperation,
        CrlReason::CertificateHold => RevocationReason::CertificateHold,
        CrlReason::PrivilegeWithdrawn => RevocationReason::PrivilegeWithdrawn,
        CrlReason::AaCompromise => RevocationReason::AaCompromise,
        CrlReason::Unspecified | CrlReason::RemoveFromCRL => RevocationReason::Unspecified,
    }
}

/// `true` if the OCSP response was signed by `issuer` or by a responder
/// `issuer` authorised.
fn ocsp_authorized(o: &Ocsp, issuer: &Certificate, pool: &[Certificate]) -> bool {
    let Some(sig) = o.basic.signature.as_bytes() else {
        return false;
    };
    let alg = o.basic.signature_algorithm.oid;
    let responder = &o.basic.tbs_response_data.responder_id;
    let named = |c: &Certificate| match responder {
        ResponderId::ByName(n) => path::names_match(n, &c.x509().tbs_certificate.subject),
        ResponderId::ByKey(h) => sha1::Sha1::digest(key_bits(c))[..] == *h.as_bytes(),
    };
    let signed_by = |c: &Certificate| c.public_key_der().is_ok_and(|k| verify_signed(&k, alg, sig, &o.tbs));
    if named(issuer) && signed_by(issuer) {
        return true;
    }
    let produced = o.basic.tbs_response_data.produced_at.0.to_system_time();
    let embedded: Vec<Certificate> = o
        .basic
        .certs
        .iter()
        .flatten()
        .filter_map(|c| Certificate::from_x509(c.clone()).ok())
        .collect();
    embedded.iter().chain(pool).any(|c| {
        named(c)
            && produced >= c.not_before()
            && produced <= c.not_after()
            && path::extension::<ExtendedKeyUsage>(c, ext::EXT_KEY_USAGE)
                .and_then(|r| r.ok())
                .is_some_and(|(_, eku)| eku.0.contains(&ext::KP_OCSP_SIGNING))
            && issued_by(c, issuer)
            && signed_by(c)
    })
}

fn ocsp_status(
    o: &Ocsp,
    cert: &Certificate,
    issuer: &Certificate,
    time: SystemTime,
    pool: &[Certificate],
) -> Option<Finding> {
    let single = o
        .basic
        .tbs_response_data
        .responses
        .iter()
        .find(|s| cert_id_matches(&s.cert_id, cert, issuer))?;
    let this = single.this_update.0.to_system_time();
    let next = single.next_update.map(|n| n.0.to_system_time());
    if !fresh(this, next, time) || !ocsp_authorized(o, issuer, pool) {
        return None;
    }
    let source = RevocationSource {
        kind: RevocationKind::Ocsp,
        origin: o.origin,
    };
    match single.cert_status {
        CertStatus::Good(_) => {
            if this > cert.not_after() {
                let cutoff = single
                    .single_extensions
                    .iter()
                    .flatten()
                    .find(|e| e.extn_id == ID_PKIX_OCSP_ARCHIVE_CUTOFF)
                    .and_then(|e| GeneralizedTime::from_der(e.extn_value.as_bytes()).ok())
                    .map(|t| t.to_system_time());
                if !cutoff.is_some_and(|c| c <= cert.not_after()) {
                    return None;
                }
            }
            Some(Finding::Good(source))
        }
        CertStatus::Revoked(info) => Some(Finding::Revoked {
            time: info.revocation_time.0.to_system_time(),
            reason: info.revocation_reason.map(reason),
            source,
        }),
        CertStatus::Unknown(_) => None,
    }
}

fn crl_status(c: &Crl, cert: &Certificate, issuer: &Certificate, time: SystemTime) -> Option<Finding> {
    let tbs = &c.list.tbs_cert_list;
    let cert_tbs = &cert.x509().tbs_certificate;
    if !path::names_match(&tbs.issuer, &cert_tbs.issuer) {
        return None;
    }
    if path::key_usage(issuer).is_some_and(|u| u.map_or(true, |u| !u.crl_sign())) {
        return None;
    }
    let sig = c.list.signature.as_bytes()?;
    let key = issuer.public_key_der().ok()?;
    if !verify_signed(&key, c.list.signature_algorithm.oid, sig, &c.tbs) {
        return None;
    }
    let known = [
        ext::AUTHORITY_KEY_ID,
        ext::ISSUER_ALT_NAME,
        CRL_NUMBER,
        ISSUING_DISTRIBUTION_POINT,
        ext::FRESHEST_CRL,
        EXPIRED_CERTS_ON_CRL,
    ];
    let mut expired_certs_on_crl = None;
    for e in tbs.crl_extensions.iter().flatten() {
        if e.extn_id == DELTA_CRL_INDICATOR || (e.critical && !known.contains(&e.extn_id)) {
            return None;
        }
        if e.extn_id == EXPIRED_CERTS_ON_CRL {
            expired_certs_on_crl = GeneralizedTime::from_der(e.extn_value.as_bytes())
                .ok()
                .map(|t| t.to_system_time());
        }
        if e.extn_id == ISSUING_DISTRIBUTION_POINT {
            let idp = IssuingDistributionPoint::from_der(e.extn_value.as_bytes()).ok()?;
            let ca = path::is_ca(cert);
            if idp.indirect_crl
                || idp.only_some_reasons.is_some()
                || idp.only_contains_attribute_certs
                || (idp.only_contains_user_certs && ca)
                || (idp.only_contains_ca_certs && !ca)
            {
                return None;
            }
            // The CRL's scope must match one of the certificate's
            // distribution points, when both name them (RFC 5280 6.3.3 (b)).
            if let Some(DistributionPointName::FullName(names)) = &idp.distribution_point {
                let (_, cert_urls) = path::revocation_urls(cert);
                let idp_urls: Vec<String> = names
                    .iter()
                    .filter_map(|n| match n {
                        GeneralName::UniformResourceIdentifier(u) => Some(u.to_string()),
                        _ => None,
                    })
                    .collect();
                if !cert_urls.is_empty() && !idp_urls.is_empty() && !cert_urls.iter().any(|u| idp_urls.contains(u)) {
                    return None;
                }
            }
        }
    }
    let this = tbs.this_update.to_system_time();
    let next = tbs.next_update.map(|t| t.to_system_time());
    if !fresh(this, next, time) {
        return None;
    }
    let source = RevocationSource {
        kind: RevocationKind::Crl,
        origin: c.origin,
    };
    let entry = tbs
        .revoked_certificates
        .iter()
        .flatten()
        .find(|r| r.serial_number == cert_tbs.serial_number);
    match entry {
        Some(entry) => {
            let mut why = None;
            for e in entry.crl_entry_extensions.iter().flatten() {
                if e.extn_id == REASON_CODE {
                    why = CrlReason::from_der(e.extn_value.as_bytes()).ok();
                } else if e.critical && e.extn_id != INVALIDITY_DATE {
                    // certificateIssuer (indirect CRL) or unknown.
                    return None;
                }
            }
            if why == Some(CrlReason::RemoveFromCRL) {
                return Some(Finding::Good(source));
            }
            Some(Finding::Revoked {
                time: entry.revocation_date.to_system_time(),
                reason: why.map(reason),
                source,
            })
        }
        None => {
            if this > cert.not_after() && !expired_certs_on_crl.is_some_and(|d| d <= cert.not_after()) {
                return None;
            }
            Some(Finding::Good(source))
        }
    }
}
