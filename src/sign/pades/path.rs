//! Certification paths: building them from a certificate to a trust root,
//! and checking them as RFC 5280 section 6 describes (the parts that apply to
//! document signatures).
//!
//! Not processed: certificate policies (the policy extensions are recognised,
//! so they do not fail as unknown critical extensions, but every path is
//! accepted whatever its policies, as with `initial-explicit-policy` false
//! and `any-policy` as the initial policy set, without the path's own
//! `requireExplicitPolicy`), and name constraints other than directory
//! names, e-mail addresses and DNS names.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use const_oid::ObjectIdentifier as Oid;
use der::Encode;
use x509_cert::ext::pkix::constraints::name::GeneralSubtrees;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage, NameConstraints, SubjectAltName};
use x509_cert::name::Name;

use super::keys::Certificate;
use super::trust::TrustIssue;
use super::verify::issued_by;

/// Longest path tried (certificates, trust root included).
const MAX_PATH_LEN: usize = 16;
/// Most complete paths collected for one certificate.
const MAX_PATHS: usize = 32;

pub(crate) mod ext {
    use const_oid::ObjectIdentifier as Oid;

    pub(crate) const SUBJECT_DIRECTORY_ATTRIBUTES: Oid = Oid::new_unwrap("2.5.29.9");
    pub(crate) const SUBJECT_KEY_ID: Oid = Oid::new_unwrap("2.5.29.14");
    pub(crate) const KEY_USAGE: Oid = Oid::new_unwrap("2.5.29.15");
    pub(crate) const PRIVATE_KEY_USAGE_PERIOD: Oid = Oid::new_unwrap("2.5.29.16");
    pub(crate) const SUBJECT_ALT_NAME: Oid = Oid::new_unwrap("2.5.29.17");
    pub(crate) const ISSUER_ALT_NAME: Oid = Oid::new_unwrap("2.5.29.18");
    pub(crate) const BASIC_CONSTRAINTS: Oid = Oid::new_unwrap("2.5.29.19");
    pub(crate) const NAME_CONSTRAINTS: Oid = Oid::new_unwrap("2.5.29.30");
    pub(crate) const CRL_DISTRIBUTION_POINTS: Oid = Oid::new_unwrap("2.5.29.31");
    pub(crate) const CERTIFICATE_POLICIES: Oid = Oid::new_unwrap("2.5.29.32");
    pub(crate) const POLICY_MAPPINGS: Oid = Oid::new_unwrap("2.5.29.33");
    pub(crate) const AUTHORITY_KEY_ID: Oid = Oid::new_unwrap("2.5.29.35");
    pub(crate) const POLICY_CONSTRAINTS: Oid = Oid::new_unwrap("2.5.29.36");
    pub(crate) const EXT_KEY_USAGE: Oid = Oid::new_unwrap("2.5.29.37");
    pub(crate) const FRESHEST_CRL: Oid = Oid::new_unwrap("2.5.29.46");
    pub(crate) const INHIBIT_ANY_POLICY: Oid = Oid::new_unwrap("2.5.29.54");
    pub(crate) const AUTHORITY_INFO_ACCESS: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.1.1");
    pub(crate) const QC_STATEMENTS: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.1.3");
    pub(crate) const SUBJECT_INFO_ACCESS: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.1.11");
    pub(crate) const OCSP_NOCHECK: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.48.1.5");
    pub(crate) const AD_OCSP: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.48.1");
    pub(crate) const KP_TIME_STAMPING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.8");
    pub(crate) const KP_OCSP_SIGNING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.9");
}

/// Extensions this module recognises: a critical extension outside this
/// list makes the certificate unusable (RFC 5280 4.2).
const KNOWN_EXTENSIONS: [Oid; 20] = [
    ext::SUBJECT_DIRECTORY_ATTRIBUTES,
    ext::SUBJECT_KEY_ID,
    ext::KEY_USAGE,
    ext::PRIVATE_KEY_USAGE_PERIOD,
    ext::SUBJECT_ALT_NAME,
    ext::ISSUER_ALT_NAME,
    ext::BASIC_CONSTRAINTS,
    ext::NAME_CONSTRAINTS,
    ext::CRL_DISTRIBUTION_POINTS,
    ext::CERTIFICATE_POLICIES,
    ext::POLICY_MAPPINGS,
    ext::AUTHORITY_KEY_ID,
    ext::POLICY_CONSTRAINTS,
    ext::EXT_KEY_USAGE,
    ext::FRESHEST_CRL,
    ext::INHIBIT_ANY_POLICY,
    ext::AUTHORITY_INFO_ACCESS,
    ext::QC_STATEMENTS,
    ext::SUBJECT_INFO_ACCESS,
    ext::OCSP_NOCHECK,
];

/// What the end certificate of a path is used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Signing documents.
    Signing,
    /// Signing RFC 3161 timestamp tokens.
    Timestamping,
}

/// The extension `id` of `cert`: `None` when absent, `Some(Err)` when
/// present but malformed, else its criticality and decoded value.
pub(crate) fn extension<T: der::DecodeOwned>(cert: &Certificate, id: Oid) -> Option<Result<(bool, T), ()>> {
    let e = cert
        .x509()
        .tbs_certificate
        .extensions
        .iter()
        .flatten()
        .find(|e| e.extn_id == id)?;
    Some(
        T::from_der(e.extn_value.as_bytes())
            .map(|v| (e.critical, v))
            .map_err(|_| ()),
    )
}

/// `true` if the certificate has the extension `id` (whatever its value).
pub(crate) fn has_extension(cert: &Certificate, id: Oid) -> bool {
    cert.x509()
        .tbs_certificate
        .extensions
        .iter()
        .flatten()
        .any(|e| e.extn_id == id)
}

fn basic_constraints(cert: &Certificate) -> Option<BasicConstraints> {
    extension::<BasicConstraints>(cert, ext::BASIC_CONSTRAINTS).and_then(|r| r.ok().map(|(_, v)| v))
}

/// `true` for a CA certificate (basic constraints with `cA`).
pub(crate) fn is_ca(cert: &Certificate) -> bool {
    basic_constraints(cert).is_some_and(|b| b.ca)
}

/// The key usage, `None` when the extension is absent (any usage).
pub(crate) fn key_usage(cert: &Certificate) -> Option<Result<KeyUsage, ()>> {
    extension::<KeyUsage>(cert, ext::KEY_USAGE).map(|r| r.map(|(_, v)| v))
}

/// Compares two names as RFC 5280 7.1 asks: attribute by attribute, string
/// values without regard to case or repeated spaces (and whatever their
/// string type). Binary-equal names match right away.
pub(crate) fn names_match(a: &Name, b: &Name) -> bool {
    a == b || (a.0.len() == b.0.len() && a.0.iter().zip(b.0.iter()).all(|(x, y)| rdn_key(x) == rdn_key(y)))
}

/// A normalised form of one RDN, for comparisons.
fn rdn_key(rdn: &x509_cert::name::RelativeDistinguishedName) -> String {
    normalise(&rdn.to_string())
}

fn normalise(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn self_issued(cert: &Certificate) -> bool {
    let tbs = &cert.x509().tbs_certificate;
    names_match(&tbs.subject, &tbs.issuer)
}

/// Same subject and public key: the same entity, whatever else differs
/// (a re-issued root, a cross-certificate).
fn same_entity(a: &Certificate, b: &Certificate) -> bool {
    let (ta, tb) = (&a.x509().tbs_certificate, &b.x509().tbs_certificate);
    ta.subject_public_key_info == tb.subject_public_key_info && names_match(&ta.subject, &tb.subject)
}

/// Builds the candidate paths from `leaf` to one of `anchors`, issuers taken
/// from `pool`. Each path starts with `leaf` and ends with a trust root;
/// several are returned when cross-certificates or re-issued CA certificates
/// offer alternatives (at most [`MAX_PATHS`]).
pub(crate) fn find_paths(leaf: &Certificate, pool: &[Certificate], anchors: &[Certificate]) -> Vec<Vec<Certificate>> {
    // Every distinct certificate once; anchors are flagged.
    let mut all: Vec<&Certificate> = vec![leaf];
    for c in anchors.iter().chain(pool) {
        if !all.iter().any(|a| a.der() == c.der()) {
            all.push(c);
        }
    }
    let anchor: Vec<bool> = all
        .iter()
        .map(|c| anchors.iter().any(|a| a.der() == c.der() || same_entity(a, c)))
        .collect();
    let mut finder = Finder {
        all: &all,
        anchor: &anchor,
        issued: HashMap::new(),
        paths: Vec::new(),
    };
    finder.search(&mut vec![0]);
    finder
        .paths
        .into_iter()
        .map(|p| p.into_iter().map(|i| all[i].clone()).collect())
        .collect()
}

struct Finder<'f> {
    all: &'f [&'f Certificate],
    anchor: &'f [bool],
    /// `issued_by` results, by (child, parent) index.
    issued: HashMap<(usize, usize), bool>,
    paths: Vec<Vec<usize>>,
}

impl Finder<'_> {
    fn search(&mut self, path: &mut Vec<usize>) {
        let Some(&current) = path.last() else { return };
        if self.anchor[current] {
            self.paths.push(path.clone());
            return;
        }
        if path.len() >= MAX_PATH_LEN {
            return;
        }
        let issuer = &self.all[current].x509().tbs_certificate.issuer;
        let mut candidates: Vec<usize> = (0..self.all.len())
            .filter(|&j| {
                !path.contains(&j)
                    && !path.iter().any(|&p| same_entity(self.all[p], self.all[j]))
                    && names_match(&self.all[j].x509().tbs_certificate.subject, issuer)
            })
            .collect();
        // Trust roots first: the shortest paths.
        candidates.sort_by_key(|&j| !self.anchor[j]);
        for j in candidates {
            if self.paths.len() >= MAX_PATHS {
                return;
            }
            let all = self.all;
            let ok = *self
                .issued
                .entry((current, j))
                .or_insert_with(|| issued_by(all[current], all[j]));
            if ok {
                path.push(j);
                self.search(path);
                path.pop();
            }
        }
    }
}

/// Checks `path` (end certificate first, trust root last) at `time`. Returns
/// the problems found; none means the path is valid apart from revocation,
/// which is checked separately.
///
/// The trust root itself is not checked (RFC 5280 6.1.1 (d): only its name
/// and key are used).
pub(crate) fn check_path(path: &[Certificate], purpose: Purpose, time: SystemTime) -> Vec<TrustIssue> {
    let mut issues = Vec::new();
    let Some((_, certs)) = path.split_last() else {
        return issues;
    };
    for (i, cert) in certs.iter().enumerate() {
        let subject = cert.subject();
        let constraint = |detail: String| TrustIssue::ChainConstraints {
            certificate: subject.clone(),
            detail,
        };
        if time < cert.not_before() || time > cert.not_after() {
            issues.push(TrustIssue::OutsideValidity {
                certificate: subject.clone(),
            });
        }
        for e in cert.x509().tbs_certificate.extensions.iter().flatten() {
            if e.critical && !KNOWN_EXTENSIONS.contains(&e.extn_id) {
                issues.push(constraint(format!("unsupported critical extension {}", e.extn_id)));
            }
        }
        let usage = key_usage(cert);
        if matches!(usage, Some(Err(()))) {
            issues.push(constraint("malformed key usage".into()));
        }
        let usage = usage.and_then(Result::ok);
        if i == 0 {
            issues.extend(purpose_issues(cert, purpose, usage).into_iter().map(constraint));
        } else {
            // An intermediate CA.
            match extension::<BasicConstraints>(cert, ext::BASIC_CONSTRAINTS) {
                Some(Ok((_, b))) if b.ca => {
                    if let Some(max) = b.path_len_constraint {
                        // Intermediates between this CA and the end certificate.
                        let below = certs[1..i].iter().filter(|c| !self_issued(c)).count();
                        if below > usize::from(max) {
                            issues.push(constraint(format!("path length constraint {max} exceeded")));
                        }
                    }
                }
                Some(Err(())) => issues.push(constraint("malformed basic constraints".into())),
                _ => issues.push(constraint("not a CA certificate (basic constraints)".into())),
            }
            if usage.is_some_and(|u| !u.key_cert_sign()) {
                issues.push(constraint("key usage does not allow signing certificates".into()));
            }
            match extension::<NameConstraints>(cert, ext::NAME_CONSTRAINTS) {
                Some(Ok((_, nc))) => {
                    // Applies to every certificate below, except self-issued
                    // intermediates (RFC 5280 6.1.3 (b)).
                    for (k, below) in certs[..i].iter().enumerate() {
                        if k == 0 || !self_issued(below) {
                            if let Some(detail) = name_constraint_violation(below, &nc) {
                                issues.push(TrustIssue::ChainConstraints {
                                    certificate: below.subject(),
                                    detail,
                                });
                            }
                        }
                    }
                }
                Some(Err(())) => issues.push(constraint("malformed name constraints".into())),
                None => {}
            }
        }
    }
    issues
}

/// Usage problems of the end certificate for `purpose`.
fn purpose_issues(cert: &Certificate, purpose: Purpose, usage: Option<KeyUsage>) -> Vec<String> {
    let mut out = Vec::new();
    if usage.is_some_and(|u| !u.digital_signature() && !u.non_repudiation()) {
        out.push("key usage allows neither digitalSignature nor nonRepudiation".into());
    }
    if purpose == Purpose::Timestamping {
        // RFC 3161 2.3: exactly id-kp-timeStamping, in a critical extension.
        match extension::<ExtendedKeyUsage>(cert, ext::EXT_KEY_USAGE) {
            Some(Ok((critical, eku))) => {
                if !eku.0.contains(&ext::KP_TIME_STAMPING) {
                    out.push("extended key usage lacks timeStamping".into());
                } else if !critical {
                    out.push("timeStamping extended key usage is not critical (RFC 3161 2.3)".into());
                }
            }
            Some(Err(())) => out.push("malformed extended key usage".into()),
            None => out.push("no timeStamping extended key usage".into()),
        }
    }
    out
}

/// The first name constraint of `nc` that `cert` violates, if any.
fn name_constraint_violation(cert: &Certificate, nc: &NameConstraints) -> Option<String> {
    let subject = &cert.x509().tbs_certificate.subject;
    let alt_names: Vec<GeneralName> = extension::<SubjectAltName>(cert, ext::SUBJECT_ALT_NAME)
        .and_then(|r| r.ok())
        .map(|(_, san)| san.0)
        .unwrap_or_default();
    let mut names: Vec<GeneralName> = alt_names;
    if !subject.0.is_empty() {
        names.push(GeneralName::DirectoryName(subject.clone()));
    }
    let empty = GeneralSubtrees::new();
    let permitted = nc.permitted_subtrees.as_ref().unwrap_or(&empty);
    let excluded = nc.excluded_subtrees.as_ref().unwrap_or(&empty);
    for name in &names {
        let kind = std::mem::discriminant(name);
        let same_kind: Vec<&GeneralName> = permitted
            .iter()
            .map(|s| &s.base)
            .filter(|b| std::mem::discriminant(*b) == kind)
            .collect();
        for base in excluded.iter().map(|s| &s.base) {
            if std::mem::discriminant(base) == kind {
                match within(name, base) {
                    Some(true) => return Some(format!("name {} is excluded by a name constraint", show(name))),
                    Some(false) => {}
                    None => return Some(format!("unsupported name constraint on {}", show(name))),
                }
            }
        }
        if !same_kind.is_empty() {
            let mut inside = false;
            for base in same_kind {
                match within(name, base) {
                    Some(true) => inside = true,
                    Some(false) => {}
                    None => return Some(format!("unsupported name constraint on {}", show(name))),
                }
            }
            if !inside {
                return Some(format!("name {} is outside the permitted name constraints", show(name)));
            }
        }
    }
    None
}

fn show(name: &GeneralName) -> String {
    match name {
        GeneralName::DirectoryName(n) => n.to_string(),
        GeneralName::Rfc822Name(s) | GeneralName::DnsName(s) | GeneralName::UniformResourceIdentifier(s) => {
            s.to_string()
        }
        _ => "(other name)".into(),
    }
}

/// Whether `name` is within the subtree `base` (same kind); `None` for
/// kinds not supported.
fn within(name: &GeneralName, base: &GeneralName) -> Option<bool> {
    match (name, base) {
        (GeneralName::DirectoryName(n), GeneralName::DirectoryName(b)) => {
            Some(b.0.len() <= n.0.len() && b.0.iter().zip(n.0.iter()).all(|(x, y)| rdn_key(x) == rdn_key(y)))
        }
        (GeneralName::Rfc822Name(n), GeneralName::Rfc822Name(b)) => {
            let (n, b) = (n.to_string().to_lowercase(), b.to_string().to_lowercase());
            Some(if b.contains('@') {
                n == b
            } else if let Some(domain) = b.strip_prefix('.') {
                n.rsplit_once('@')
                    .is_some_and(|(_, host)| host.ends_with(&format!(".{domain}")))
            } else {
                n.rsplit_once('@').is_some_and(|(_, host)| host == b)
            })
        }
        (GeneralName::DnsName(n), GeneralName::DnsName(b)) => {
            let (n, b) = (n.to_string().to_lowercase(), b.to_string().to_lowercase());
            let b = b.trim_start_matches('.');
            Some(b.is_empty() || n == b || n.ends_with(&format!(".{b}")))
        }
        _ => None,
    }
}

/// URLs from the certificate's authority information access (OCSP) and CRL
/// distribution points, for fetching revocation data.
pub(crate) fn revocation_urls(cert: &Certificate) -> (Vec<String>, Vec<String>) {
    use x509_cert::ext::pkix::name::DistributionPointName;
    use x509_cert::ext::pkix::{AuthorityInfoAccessSyntax, CrlDistributionPoints};
    let ocsp = extension::<AuthorityInfoAccessSyntax>(cert, ext::AUTHORITY_INFO_ACCESS)
        .and_then(|r| r.ok())
        .map(|(_, aia)| {
            aia.0
                .into_iter()
                .filter(|a| a.access_method == ext::AD_OCSP)
                .filter_map(|a| match a.access_location {
                    GeneralName::UniformResourceIdentifier(u) => Some(u.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let crl = extension::<CrlDistributionPoints>(cert, ext::CRL_DISTRIBUTION_POINTS)
        .and_then(|r| r.ok())
        .map(|(_, dps)| {
            dps.0
                .into_iter()
                .filter_map(|dp| match dp.distribution_point {
                    Some(DistributionPointName::FullName(names)) => Some(names),
                    _ => None,
                })
                .flatten()
                .filter_map(|n| match n {
                    GeneralName::UniformResourceIdentifier(u) => Some(u.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    (ocsp, crl)
}

/// DER encoding of the certificate's subject (for OCSP `CertID` hashes of
/// an issuer).
pub(crate) fn subject_der(cert: &Certificate) -> Option<Vec<u8>> {
    cert.x509().tbs_certificate.subject.to_der().ok()
}

/// Deduplicates certificates by encoding, keeping the first occurrence.
pub(crate) fn dedup(certs: &mut Vec<Certificate>) {
    let mut seen = HashSet::new();
    certs.retain(|c| seen.insert(c.der().to_vec()));
}
