//! Certificate trust validation of signatures: a certification path to a
//! trust root supplied by the caller, checked as RFC 5280 describes,
//! revocation through OCSP responses and CRLs, and the time model of ETSI
//! EN 319 102-1 (validation at the time proven by timestamps).
//!
//! # Time model
//!
//! Signatures are validated from the newest revision to the oldest. A
//! document timestamp whose authority is trusted proves that everything it
//! covers existed at its time; a trusted signature timestamp does the same
//! for its signature. Each certificate path is checked at the earliest time
//! proven for it (its *best signature time*), or at the current time when
//! nothing proves an earlier one. A certificate that expired, or was revoked,
//! after that time does not invalidate the signature: this is what PAdES
//! B-LT and B-LTA rely on.

use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use super::keys::Certificate;
use super::ltv::ValidationData;
use super::path::{self, Purpose, ext};
use super::revocation::{Evidence, Finding};
use super::verify::{VerificationReport, verify_detailed};
use crate::document::Document;
use crate::error::Result;
use crate::object::Object;
use crate::sign::SignatureInfo;

/// Transport for fetching revocation data that the document and the
/// [`ValidationContext`] do not provide. pdfrs builds the OCSP request and
/// checks what comes back; the fetcher only moves bytes, so pdfrs needs no
/// HTTP client.
pub trait RevocationFetcher: Send + Sync {
    /// Sends the DER `OCSPRequest` `request` to the OCSP responder at `url`
    /// (an HTTP POST with `Content-Type: application/ocsp-request`) and
    /// returns the DER `OCSPResponse` body.
    fn fetch_ocsp(&self, url: &str, request: &[u8]) -> Result<Vec<u8>>;

    /// Downloads the CRL at `url` (usually an HTTP GET). DER or PEM.
    fn fetch_crl(&self, url: &str) -> Result<Vec<u8>>;
}

/// How missing revocation data affects the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RevocationChecking {
    /// Every certificate of the path but the trust root needs a usable OCSP
    /// response or CRL; without one the result is
    /// [`Indeterminate`](TrustStatus::Indeterminate) (ETSI EN 319 102-1).
    #[default]
    Required,
    /// Revocation data is used when available (a revoked certificate still
    /// fails), but missing data does not affect the result.
    IfAvailable,
    /// Revocation is not checked.
    Off,
}

/// Settings for [`validate`]: the trust roots, extra certificates and
/// revocation data, an optional [`RevocationFetcher`], and the current time.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct ValidationContext {
    trust_roots: Vec<Certificate>,
    intermediates: Vec<Certificate>,
    data: ValidationData,
    fetcher: Option<Arc<dyn RevocationFetcher>>,
    time: Option<SystemTime>,
    revocation: RevocationChecking,
}

impl fmt::Debug for ValidationContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidationContext")
            .field("trust_roots", &self.trust_roots)
            .field("intermediates", &self.intermediates)
            .field("data", &self.data)
            .field("fetcher", &self.fetcher.is_some())
            .field("time", &self.time)
            .field("revocation", &self.revocation)
            .finish()
    }
}

impl ValidationContext {
    /// A context without trust roots: add them with
    /// [`with_trust_root`](Self::with_trust_root), otherwise nothing is
    /// trusted.
    pub fn new() -> Self {
        Self::default()
    }

    /// Trusts `root`: paths ending at it are accepted. Usually a
    /// self-signed CA certificate, but any certificate works (an
    /// intermediate CA, or the signer's own certificate).
    pub fn with_trust_root(mut self, root: Certificate) -> Self {
        self.trust_roots.push(root);
        self
    }

    /// Trusts every certificate of `roots` (e.g. from
    /// [`Certificate::from_pem`] on a bundle file).
    pub fn with_trust_roots(mut self, roots: impl IntoIterator<Item = Certificate>) -> Self {
        self.trust_roots.extend(roots);
        self
    }

    /// Adds an intermediate CA certificate for building paths (not trusted
    /// by itself), for signatures that do not embed their whole chain.
    pub fn with_intermediate(mut self, cert: Certificate) -> Self {
        self.intermediates.push(cert);
        self
    }

    /// Adds certificates, OCSP responses and CRLs obtained by the caller.
    pub fn with_validation_data(mut self, data: ValidationData) -> Self {
        self.data.certificates.extend(data.certificates);
        self.data.ocsp_responses.extend(data.ocsp_responses);
        self.data.crls.extend(data.crls);
        self
    }

    /// Fetches revocation data that is not otherwise available.
    pub fn with_fetcher(mut self, fetcher: impl RevocationFetcher + 'static) -> Self {
        self.fetcher = Some(Arc::new(fetcher));
        self
    }

    /// The current time used for validation (default: the system clock).
    pub fn with_time(mut self, time: SystemTime) -> Self {
        self.time = Some(time);
        self
    }

    /// How missing revocation data is treated (default:
    /// [`RevocationChecking::Required`]).
    pub fn with_revocation_checking(mut self, checking: RevocationChecking) -> Self {
        self.revocation = checking;
        self
    }
}

/// Overall result of the trust validation of one certificate, following the
/// main indications of ETSI EN 319 102-1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrustStatus {
    /// A valid path to a trust root, no certificate revoked (TOTAL-PASSED).
    Trusted,
    /// A certificate of the path was revoked before the validation time
    /// (TOTAL-FAILED).
    Failed,
    /// Trust could not be established: no path to a trust root, a path
    /// constraint not met, a certificate outside its validity period, or
    /// revocation status unknown (INDETERMINATE). See
    /// [`TrustReport::issues`].
    Indeterminate,
}

/// A problem found while validating a certificate path.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrustIssue {
    /// No path from the certificate to a trust root (ETSI
    /// NO_CERTIFICATE_CHAIN_FOUND).
    NoChain {
        /// Subject of the certificate.
        certificate: String,
    },
    /// A path constraint is not met: basic constraints, key usage,
    /// extended key usage, name constraints, an unsupported critical
    /// extension (ETSI CHAIN_CONSTRAINTS_FAILURE).
    ChainConstraints {
        /// Subject of the certificate.
        certificate: String,
        /// What is wrong.
        detail: String,
    },
    /// The validation time is outside the certificate's validity period and
    /// no timestamp proves an earlier time (ETSI OUT_OF_BOUNDS_NO_POE /
    /// NOT_YET_VALID).
    OutsideValidity {
        /// Subject of the certificate.
        certificate: String,
    },
    /// The certificate was revoked before the validation time (ETSI
    /// REVOKED).
    Revoked {
        /// Subject of the certificate.
        certificate: String,
        /// When it was revoked.
        time: SystemTime,
    },
    /// The certificate was on hold at the validation time.
    Suspended {
        /// Subject of the certificate.
        certificate: String,
    },
    /// No usable revocation data for the certificate (ETSI TRY_LATER).
    RevocationUnknown {
        /// Subject of the certificate.
        certificate: String,
        /// What was tried.
        detail: String,
    },
}

impl fmt::Display for TrustIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrustIssue::NoChain { certificate } => write!(f, "{certificate}: no path to a trust root"),
            TrustIssue::ChainConstraints { certificate, detail } => write!(f, "{certificate}: {detail}"),
            TrustIssue::OutsideValidity { certificate } => {
                write!(f, "{certificate}: outside its validity period at the validation time")
            }
            TrustIssue::Revoked { certificate, time } => {
                let secs = time.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                write!(f, "{certificate}: revoked (at {secs} s since the Unix epoch)")
            }
            TrustIssue::Suspended { certificate } => write!(f, "{certificate}: on hold"),
            TrustIssue::RevocationUnknown { certificate, detail } => {
                write!(f, "{certificate}: revocation status unknown: {detail}")
            }
        }
    }
}

/// Kind of revocation data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RevocationKind {
    /// An OCSP response.
    Ocsp,
    /// A certificate revocation list.
    Crl,
}

/// Where revocation data came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RevocationOrigin {
    /// The document: its DSS, or the signature's CMS structure.
    Document,
    /// [`ValidationContext::with_validation_data`].
    Caller,
    /// The [`RevocationFetcher`].
    Fetched,
}

/// The revocation data an answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RevocationSource {
    /// OCSP response or CRL.
    pub kind: RevocationKind,
    /// Where it came from.
    pub origin: RevocationOrigin,
}

/// Reason given for a revocation (RFC 5280 5.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum RevocationReason {
    Unspecified,
    KeyCompromise,
    CaCompromise,
    AffiliationChanged,
    Superseded,
    CessationOfOperation,
    CertificateHold,
    PrivilegeWithdrawn,
    AaCompromise,
}

/// Revocation status of a certificate at the validation time.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum RevocationStatus {
    /// Not revoked at the validation time (possibly revoked later).
    Good {
        /// The data that says so.
        source: RevocationSource,
    },
    /// Revoked at or before the validation time.
    Revoked {
        /// When.
        time: SystemTime,
        /// Why, if stated.
        reason: Option<RevocationReason>,
        /// The data that says so.
        source: RevocationSource,
    },
    /// No usable revocation data.
    Unknown,
    /// Not checked: the trust root, a certificate with the OCSP `nocheck`
    /// extension, a path with other problems, or checking turned off.
    NotChecked,
}

/// One certificate of a validated path.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ChainCertificate {
    /// The certificate.
    pub certificate: Certificate,
    /// Its revocation status at the validation time.
    pub revocation: RevocationStatus,
}

/// Outcome of the trust validation of a signer's (or timestamp
/// authority's) certificate.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TrustReport {
    /// Overall result.
    pub status: TrustStatus,
    /// The path checked: the certificate first, the trust root last. Empty
    /// when no path to a trust root was found.
    pub chain: Vec<ChainCertificate>,
    /// The time the path was checked at.
    pub validation_time: SystemTime,
    /// `true` when `validation_time` is the time proven by a trusted
    /// timestamp, `false` when it is the current time.
    pub time_from_timestamp: bool,
    /// The problems behind a status other than
    /// [`Trusted`](TrustStatus::Trusted); with
    /// [`RevocationChecking::IfAvailable`] also missing revocation data.
    pub issues: Vec<TrustIssue>,
}

/// Verifies every signature of `doc` (like
/// [`Document::verify_signatures`]) and validates trust in the signers'
/// and timestamp authorities' certificates. The results, in the document's
/// field order, have [`VerificationReport::trust`] and
/// [`TimestampReport::trust`](super::TimestampReport::trust) set.
///
/// Each certificate needs a path to one of the context's trust roots, valid
/// as RFC 5280 describes (validity, basic constraints, key usage, name
/// constraints, no unknown critical extension; certificate policies are not
/// processed), and, unless [`RevocationChecking`] says otherwise, revocation
/// data showing it was not revoked: OCSP responses and CRLs from the
/// document's DSS, from the signature, from the context, or fetched.
///
/// # Time model (ETSI EN 319 102-1)
///
/// Signatures are validated from the newest revision to the oldest. A
/// document timestamp whose authority is trusted proves that everything it
/// covers existed at its time; a trusted signature timestamp does the same
/// for its signature. Each certificate path is checked at the earliest time
/// proven for it, or at the current time when nothing proves an earlier
/// one. A certificate that expired, or was revoked, after that time does
/// not invalidate the signature: this is what PAdES B-LT and B-LTA rely on.
/// Revocation data counts for a past time when it was issued after it (or
/// was still current at it), as the data added at B-LT is.
pub fn validate(doc: &Document<'_>, context: &ValidationContext) -> Result<Vec<(SignatureInfo, VerificationReport)>> {
    let data = doc.data();
    let now = context.time.unwrap_or_else(SystemTime::now);
    let mut evidence = Evidence::default();
    let mut pool: Vec<Certificate> = context.intermediates.clone();

    let dss = dss_material(doc);
    for (data, origin) in [
        (&dss, RevocationOrigin::Document),
        (&context.data, RevocationOrigin::Caller),
    ] {
        for der in &data.ocsp_responses {
            evidence.add_ocsp(der, origin);
        }
        for der in &data.crls {
            evidence.add_crl(der, origin);
        }
    }
    pool.extend(
        dss.certificates
            .iter()
            .chain(&context.data.certificates)
            .filter_map(|der| Certificate::from_der(der).ok()),
    );

    let mut entries = Vec::new();
    for sig in doc.signatures()?.into_iter().filter(|s| s.signed) {
        let (report, material) = verify_detailed(data, &sig)?;
        for crl in &material.crls {
            evidence.add_crl(crl, RevocationOrigin::Document);
        }
        for ocsp in &material.ocsp_responses {
            evidence.add_ocsp(ocsp, RevocationOrigin::Document);
        }
        pool.extend(report.certificates.iter().cloned());
        pool.extend(material.token_certificates);
        entries.push((sig, report));
    }
    path::dedup(&mut pool);

    let mut validator = Validator {
        context,
        pool,
        evidence,
    };
    // Newest revision first, so each document timestamp is validated before
    // what it covers.
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(revision_end(&entries[i].0)));
    // Trusted document timestamps: (end of the bytes they cover, time).
    let mut proofs: Vec<(usize, SystemTime)> = Vec::new();
    for i in order {
        let (sig, report) = &mut entries[i];
        let end = revision_end(sig);
        let proven = proofs
            .iter()
            .filter(|(covered, _)| end <= *covered)
            .map(|(_, t)| *t)
            .min()
            .filter(|t| *t < now);
        let poe = proven.unwrap_or(now);
        if sig.sub_filter.as_deref() == Some("ETSI.RFC3161") {
            let trust = validator.validate(report.signer.as_ref(), Purpose::Timestamping, poe, proven.is_some());
            if let Some(ts) = &mut report.timestamp {
                if report.digest_matches && report.signature_valid && trust.status == TrustStatus::Trusted {
                    if let Some(&contents_start) = sig.byte_range.get(1) {
                        proofs.push((usize::try_from(contents_start).unwrap_or(0), ts.time));
                    }
                }
                ts.trust = Some(trust.clone());
            }
            report.trust = Some(trust);
        } else {
            let mut best = poe;
            let mut from_timestamp = proven.is_some();
            if let Some(ts) = &mut report.timestamp {
                let ts_trust = validator.validate(ts.authority.as_ref(), Purpose::Timestamping, poe, proven.is_some());
                if ts.valid && ts_trust.status == TrustStatus::Trusted && ts.time < best {
                    best = ts.time;
                    from_timestamp = true;
                }
                ts.trust = Some(ts_trust);
            }
            report.trust = Some(validator.validate(report.signer.as_ref(), Purpose::Signing, best, from_timestamp));
        }
    }
    Ok(entries)
}

/// End of the bytes a signature covers (its revision).
fn revision_end(sig: &SignatureInfo) -> usize {
    match sig.byte_range.as_slice() {
        [_, _, c, d] => usize::try_from(c.saturating_add(*d)).unwrap_or(0),
        _ => 0,
    }
}

/// The certificates, OCSP responses and CRLs of the document's DSS.
fn dss_material(doc: &Document<'_>) -> ValidationData {
    let mut out = ValidationData::default();
    let Ok(catalog) = doc.catalog() else { return out };
    let Some(dss) = catalog.get("DSS").and_then(|d| doc.resolve_dict(d).ok()) else {
        return out;
    };
    let streams = |key: &str| -> Vec<Vec<u8>> {
        let Some(Ok(Object::Array(items))) = dss.get(key).map(|a| doc.deref(a)) else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|o| match doc.deref(o) {
                Ok(Object::Stream(s)) => doc.decode_stream(&s).ok().map(|d| d.into_owned()),
                _ => None,
            })
            .collect()
    };
    out.certificates = streams("Certs");
    out.ocsp_responses = streams("OCSPs");
    out.crls = streams("CRLs");
    out
}

struct Validator<'c> {
    context: &'c ValidationContext,
    /// Candidate issuers: the caller's intermediates, the DSS and the
    /// signatures' certificates.
    pool: Vec<Certificate>,
    evidence: Evidence,
}

impl Validator<'_> {
    /// Validates the path from `leaf` at `time`.
    fn validate(
        &mut self,
        leaf: Option<&Certificate>,
        purpose: Purpose,
        time: SystemTime,
        from_timestamp: bool,
    ) -> TrustReport {
        let mut report = TrustReport {
            status: TrustStatus::Indeterminate,
            chain: Vec::new(),
            validation_time: time,
            time_from_timestamp: from_timestamp,
            issues: Vec::new(),
        };
        let Some(leaf) = leaf else {
            report.issues.push(TrustIssue::NoChain {
                certificate: "(certificate not embedded)".into(),
            });
            return report;
        };
        let paths = path::find_paths(leaf, &self.pool, &self.context.trust_roots);
        if paths.is_empty() {
            report.issues.push(TrustIssue::NoChain {
                certificate: leaf.subject(),
            });
            return report;
        }
        // The first trusted path wins; otherwise report the first one.
        let mut first: Option<TrustReport> = None;
        for p in paths {
            let candidate = self.check(&p, purpose, time, from_timestamp);
            if candidate.status == TrustStatus::Trusted {
                return candidate;
            }
            first.get_or_insert(candidate);
        }
        first.unwrap_or(report)
    }

    fn check(
        &mut self,
        chain: &[Certificate],
        purpose: Purpose,
        time: SystemTime,
        from_timestamp: bool,
    ) -> TrustReport {
        let mut issues = path::check_path(chain, purpose, time);
        let structural = !issues.is_empty();
        let mut statuses = Vec::with_capacity(chain.len());
        let fetcher = self.context.fetcher.as_deref();
        let mut failed = false;
        for (i, cert) in chain.iter().enumerate() {
            let issuer = chain.get(i + 1);
            let status = match issuer {
                // The trust root, a path that fails anyway, or no checking.
                None => RevocationStatus::NotChecked,
                Some(_) if structural || self.context.revocation == RevocationChecking::Off => {
                    RevocationStatus::NotChecked
                }
                Some(_) if path::has_extension(cert, ext::OCSP_NOCHECK) => RevocationStatus::NotChecked,
                Some(issuer) => match self.evidence.status(cert, issuer, time, &self.pool, fetcher) {
                    Finding::Good(source) => RevocationStatus::Good { source },
                    Finding::Revoked {
                        time: when,
                        reason,
                        source,
                    } => {
                        if reason == Some(RevocationReason::CertificateHold) {
                            issues.push(TrustIssue::Suspended {
                                certificate: cert.subject(),
                            });
                        } else {
                            failed = true;
                            issues.push(TrustIssue::Revoked {
                                certificate: cert.subject(),
                                time: when,
                            });
                        }
                        RevocationStatus::Revoked {
                            time: when,
                            reason,
                            source,
                        }
                    }
                    Finding::Unknown(detail) => {
                        issues.push(TrustIssue::RevocationUnknown {
                            certificate: cert.subject(),
                            detail,
                        });
                        RevocationStatus::Unknown
                    }
                },
            };
            statuses.push(ChainCertificate {
                certificate: cert.clone(),
                revocation: status,
            });
        }
        let blocking = issues.iter().any(|issue| match issue {
            TrustIssue::RevocationUnknown { .. } => self.context.revocation == RevocationChecking::Required,
            _ => true,
        });
        let status = if failed {
            TrustStatus::Failed
        } else if blocking {
            TrustStatus::Indeterminate
        } else {
            TrustStatus::Trusted
        };
        TrustReport {
            status,
            chain: statuses,
            validation_time: time,
            time_from_timestamp: from_timestamp,
            issues,
        }
    }
}

impl Document<'_> {
    /// Verifies every signature and validates trust in its certificates
    /// (see [`validate`]).
    pub fn validate_signatures(&self, context: &ValidationContext) -> Result<Vec<(SignatureInfo, VerificationReport)>> {
        validate(self, context)
    }
}
