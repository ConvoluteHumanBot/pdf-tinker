//! Seed values (`/SV`): the constraints a document's author puts on the
//! signatures applied to a signature field (ISO 32000-1 12.7.4.5, Tables 234
//! and 235; ISO 32000-2 12.7.5.5, Tables 237 and 238).
//!
//! Signing honours them in two places:
//!
//! - [`plan`] checks the entries about the signature dictionary and the
//!   document (`Filter`, `SubFilter`, `V`, `Reasons`, `LegalAttestation`,
//!   `MDP`, `LockDocument`, `AppearanceFilter`) in every signing path;
//! - the entries about the signer (`Cert`, `DigestMethod`, `TimeStamp`,
//!   `AddRevInfo`, the PDF 2.0 signature policy) are checked by the signer:
//!   see [`Signer::check_seed_value`](super::Signer::check_seed_value).
//!
//! An entry is a *required* constraint when its bit is set in `/Ff`;
//! otherwise it is a recommendation. Entries without an `/Ff` bit (`MDP`,
//! `TimeStamp`, which has its own flag, and the signature policy) always
//! apply.

use super::{SignOptions, SubFilter};
use crate::acroform;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::object::{Dict, Object, PdfString};

/// Seed value dictionary versions (`/V`) whose entries pdfrs recognises: up
/// to 3, PDF 2.0 (1 = PDF 1.5, 2 = PDF 1.7).
const SUPPORTED_VERSION: f64 = 3.0;

/// The signature handler of every signature pdfrs writes (`/Filter`).
pub(crate) const FILTER: &str = "Adobe.PPKLite";

/// The seed value dictionary (`/SV`) of a signature field: constraints on
/// the signatures applied to it (ISO 32000-2 Table 237).
///
/// Read it with [`Document::seed_value`](crate::Document::seed_value).
/// Signing honours it when it fills an existing field
/// ([`SignOptions::create_field`] = `false`). Empty vectors stand for
/// absent entries.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct SeedValue {
    /// `/Ff`: which entries are required constraints (see the associated
    /// constants, e.g. [`SeedValue::REASONS`], and [`SeedValue::is_required`]).
    pub flags: u32,
    /// `/Filter`: the signature handler to sign with.
    pub filter: Option<String>,
    /// `/SubFilter`: acceptable encodings, in order of preference.
    pub sub_filters: Vec<String>,
    /// `/DigestMethod`: acceptable digest algorithms (`SHA256`, ...), an
    /// unordered set.
    pub digest_methods: Vec<String>,
    /// `/V`: the seed value dictionary version the signer must understand.
    pub version: Option<f64>,
    /// `/Cert`: constraints on the signing certificate.
    pub cert: Option<CertSeedValue>,
    /// `/Reasons`: acceptable values of the signature's `/Reason`.
    pub reasons: Vec<String>,
    /// `/MDP /P`: 0 for an approval signature, 1 to 3 for a certification
    /// signature with those DocMDP permissions.
    pub mdp: Option<i64>,
    /// `/TimeStamp`: the timestamp authority and whether the signature must
    /// carry a timestamp.
    pub timestamp: Option<TimestampSeed>,
    /// `/LegalAttestation`: acceptable legal attestations.
    pub legal_attestations: Vec<String>,
    /// `/AddRevInfo`: revocation information is to be embedded in the
    /// signature value.
    pub add_rev_info: bool,
    /// `/LockDocument` (PDF 2.0): whether signing locks the document.
    pub lock_document: Option<LockDocument>,
    /// `/AppearanceFilter` (PDF 2.0): the name of the appearance to sign with.
    pub appearance_filter: Option<String>,
}

impl SeedValue {
    /// `/Ff` bit 1: `Filter` is required.
    pub const FILTER: u32 = 1;
    /// `/Ff` bit 2: `SubFilter` is required.
    pub const SUB_FILTER: u32 = 1 << 1;
    /// `/Ff` bit 3: `V` is required.
    pub const V: u32 = 1 << 2;
    /// `/Ff` bit 4: `Reasons` is required.
    pub const REASONS: u32 = 1 << 3;
    /// `/Ff` bit 5: `LegalAttestation` is required.
    pub const LEGAL_ATTESTATION: u32 = 1 << 4;
    /// `/Ff` bit 6: `AddRevInfo` is required.
    pub const ADD_REV_INFO: u32 = 1 << 5;
    /// `/Ff` bit 7: `DigestMethod` is required.
    pub const DIGEST_METHOD: u32 = 1 << 6;
    /// `/Ff` bit 8 (PDF 2.0): `LockDocument` is required.
    pub const LOCK_DOCUMENT: u32 = 1 << 7;
    /// `/Ff` bit 9 (PDF 2.0): `AppearanceFilter` is required.
    pub const APPEARANCE_FILTER: u32 = 1 << 8;

    /// `true` if the entry of `flag` (one of the associated constants) is a
    /// required constraint.
    pub fn is_required(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    pub(crate) fn parse<'a>(doc: &Document<'a>, sv: &Dict<'a>) -> SeedValue {
        let get = |key: &str| sv.get(key).and_then(|v| doc.deref(v).ok());
        SeedValue {
            flags: flags(get("Ff")),
            filter: get("Filter").as_ref().and_then(name),
            sub_filters: names(doc, get("SubFilter")),
            digest_methods: names(doc, get("DigestMethod")),
            version: get("V").and_then(|v| v.as_f64()),
            cert: match get("Cert") {
                Some(Object::Dictionary(cert)) => Some(CertSeedValue::parse(doc, &cert)),
                _ => None,
            },
            reasons: texts(doc, get("Reasons")),
            mdp: match get("MDP") {
                Some(Object::Dictionary(mdp)) => integer(doc, &mdp, "P"),
                _ => None,
            },
            timestamp: match get("TimeStamp") {
                Some(Object::Dictionary(ts)) => Some(TimestampSeed {
                    url: ts.get("URL").and_then(|u| doc.deref(u).ok()).as_ref().and_then(text),
                    required: integer(doc, &ts, "Ff").is_some_and(|f| f & 1 != 0),
                }),
                _ => None,
            },
            legal_attestations: texts(doc, get("LegalAttestation")),
            add_rev_info: get("AddRevInfo").and_then(|b| b.as_bool()).unwrap_or(false),
            lock_document: get("LockDocument").and_then(|l| match l {
                Object::Name(n) => match n.as_bytes() {
                    b"true" => Some(LockDocument::True),
                    b"false" => Some(LockDocument::False),
                    b"auto" => Some(LockDocument::Auto),
                    _ => None,
                },
                // Lenient: a boolean instead of the name.
                Object::Boolean(true) => Some(LockDocument::True),
                Object::Boolean(false) => Some(LockDocument::False),
                _ => None,
            }),
            appearance_filter: get("AppearanceFilter").as_ref().and_then(text),
        }
    }
}

/// `/LockDocument` of a seed value dictionary (PDF 2.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LockDocument {
    /// `true`: the document is to be locked when signing.
    True,
    /// `false`: the document is not to be locked.
    False,
    /// `auto`: up to the signing application (the default).
    Auto,
}

/// `/TimeStamp` of a seed value dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TimestampSeed {
    /// `/URL`: the RFC 3161 timestamp server to use.
    pub url: Option<String>,
    /// `/Ff` = 1: the signature must carry a timestamp.
    pub required: bool,
}

/// The certificate seed value dictionary (`/Cert`): constraints on the
/// signing certificate (ISO 32000-2 Table 238). Empty vectors stand for
/// absent entries.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct CertSeedValue {
    /// `/Ff`: which entries are required constraints (see the associated
    /// constants and [`CertSeedValue::is_required`]).
    pub flags: u32,
    /// `/Subject`: acceptable signing certificates (DER).
    pub subjects: Vec<Vec<u8>>,
    /// `/Issuer`: acceptable issuers, direct or indirect (DER certificates).
    pub issuers: Vec<Vec<u8>>,
    /// `/OID`: certificate policies that must be present in the signing
    /// certificate (dotted OIDs). Only used together with `issuers`.
    pub policy_oids: Vec<String>,
    /// `/SubjectDN`: attributes (name or dotted OID, value) the subject must
    /// contain, one list per dictionary.
    pub subject_dns: Vec<Vec<(String, String)>>,
    /// `/KeyUsage`: acceptable key-usage patterns (`0`, `1` or `X` per
    /// usage, from `digitalSignature` to `decipherOnly`).
    pub key_usages: Vec<String>,
    /// `/URL`: where to enrol for a suitable certificate.
    pub url: Option<String>,
    /// `/URLType`: the use of `url` (default `Browser`).
    pub url_type: Option<String>,
    /// The signature policy to sign under (PDF 2.0
    /// `SignaturePolicyOID` and related entries).
    pub signature_policy: Option<SignaturePolicy>,
}

impl CertSeedValue {
    /// `/Ff` bit 1: `Subject` is required.
    pub const SUBJECT: u32 = 1;
    /// `/Ff` bit 2: `Issuer` is required.
    pub const ISSUER: u32 = 1 << 1;
    /// `/Ff` bit 3: `OID` is required.
    pub const OID: u32 = 1 << 2;
    /// `/Ff` bit 4: `SubjectDN` is required.
    pub const SUBJECT_DN: u32 = 1 << 3;
    /// `/Ff` bit 6: `KeyUsage` is required.
    pub const KEY_USAGE: u32 = 1 << 5;
    /// `/Ff` bit 7: `URL` is required.
    pub const URL: u32 = 1 << 6;

    /// `true` if the entry of `flag` (one of the associated constants) is a
    /// required constraint.
    pub fn is_required(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    fn parse<'a>(doc: &Document<'a>, cert: &Dict<'a>) -> CertSeedValue {
        let get = |key: &str| cert.get(key).and_then(|v| doc.deref(v).ok());
        CertSeedValue {
            flags: flags(get("Ff")),
            subjects: byte_strings(doc, get("Subject")),
            issuers: byte_strings(doc, get("Issuer")),
            policy_oids: byte_strings(doc, get("OID"))
                .iter()
                .filter_map(|o| oid_text(o))
                .collect(),
            subject_dns: items(doc, get("SubjectDN"))
                .into_iter()
                .filter_map(|dn| match dn {
                    Object::Dictionary(dn) => Some(
                        dn.iter()
                            .filter_map(|(k, v)| {
                                let value = doc.deref(v).ok()?;
                                Some((String::from_utf8_lossy(k.as_bytes()).into_owned(), text(&value)?))
                            })
                            .collect(),
                    ),
                    _ => None,
                })
                .collect(),
            key_usages: texts(doc, get("KeyUsage")),
            url: get("URL").as_ref().and_then(text),
            url_type: get("URLType").as_ref().and_then(name),
            signature_policy: get("SignaturePolicyOID")
                .as_ref()
                .and_then(text)
                .map(|oid| SignaturePolicy {
                    oid,
                    hash_value: get("SignaturePolicyHashValue").and_then(|h| h.as_string().map(<[u8]>::to_vec)),
                    hash_algorithm: get("SignaturePolicyHashAlgorithm").as_ref().and_then(name),
                    commitment_types: texts(doc, get("SignaturePolicyCommitmentType")),
                }),
        }
    }

    /// The required constraints that apply (names of the entries).
    fn required_constraints(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.is_required(Self::SUBJECT) && !self.subjects.is_empty() {
            out.push("Cert/Subject");
        }
        if self.is_required(Self::ISSUER) && !self.issuers.is_empty() {
            out.push("Cert/Issuer");
        }
        // Table 238: OID is only used if Issuer is not empty.
        if self.is_required(Self::OID) && !self.policy_oids.is_empty() && !self.issuers.is_empty() {
            out.push("Cert/OID");
        }
        if self.is_required(Self::SUBJECT_DN) && !self.subject_dns.is_empty() {
            out.push("Cert/SubjectDN");
        }
        if self.is_required(Self::KEY_USAGE) && !self.key_usages.is_empty() {
            out.push("Cert/KeyUsage");
        }
        // The URL bit is ignored for the Browser usage (the default).
        if self.is_required(Self::URL) && self.url.is_some() && self.url_type.as_deref().is_some_and(|t| t != "Browser")
        {
            out.push("Cert/URL");
        }
        if self.signature_policy.is_some() {
            out.push("Cert/SignaturePolicyOID");
        }
        out
    }
}

/// The signature policy of a certificate seed value dictionary (PDF 2.0):
/// signatures are to carry a CAdES `signature-policy-identifier` attribute
/// (ETSI EN 319 122-1 5.2.9, a PAdES-EPES signature).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SignaturePolicy {
    /// `SignaturePolicyOID`: the policy (dotted OID).
    pub oid: String,
    /// `SignaturePolicyHashValue`: the hash of the policy document.
    pub hash_value: Option<Vec<u8>>,
    /// `SignaturePolicyHashAlgorithm`: the algorithm of `hash_value`
    /// (`SHA256`, ...).
    pub hash_algorithm: Option<String>,
    /// `SignaturePolicyCommitmentType`: the commitment types the policy
    /// allows (empty: all of them).
    pub commitment_types: Vec<String>,
}

/// The seed value of a field dictionary, if it has one.
pub(crate) fn of_field<'a>(doc: &Document<'a>, field: &Dict<'a>) -> Option<SeedValue> {
    let sv = field.get("SV").and_then(|s| doc.resolve_dict(s).ok())?;
    Some(SeedValue::parse(doc, &sv))
}

/// The seed value of the field a signature with `options` goes into: only
/// existing fields have one.
pub(crate) fn target_seed(doc: &Document<'_>, options: &SignOptions) -> Result<Option<SeedValue>> {
    if options.create_field {
        return Ok(None);
    }
    let Some(name) = options.field_name.as_deref() else {
        return Ok(None);
    };
    Ok(acroform::find_field(doc, name)?.and_then(|field| of_field(doc, &field.dict)))
}

/// What the seed value changes in the signature being prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Leave `/Reason` out (required `Reasons` that is empty or `.`).
    pub(crate) omit_reason: bool,
    /// Lock the document with this signature (`/Lock /P 1`).
    pub(crate) lock: bool,
}

fn violation(message: String) -> Error {
    Error::SeedValue(message)
}

fn quoted(items: &[String]) -> String {
    items.iter().map(|i| format!("{i:?}")).collect::<Vec<_>>().join(", ")
}

/// Checks the constraints of `seed` about the signature dictionary and the
/// document, and decides the reason and the lock. `field_lock_p` is the
/// `/P` of the field's lock dictionary. Without a seed value, only
/// [`SignOptions::lock_document`] applies.
pub(crate) fn plan(
    seed: Option<&SeedValue>,
    options: &SignOptions,
    sub_filter: SubFilter,
    field_lock_p: Option<i64>,
) -> Result<Plan> {
    let is_timestamp = sub_filter == SubFilter::EtsiRfc3161;
    let mut plan = Plan {
        omit_reason: false,
        lock: options.lock_document.unwrap_or(false),
    };
    if let Some(seed) = seed {
        if seed.is_required(SeedValue::V) {
            if let Some(v) = seed.version.filter(|v| *v > SUPPORTED_VERSION) {
                return Err(violation(format!(
                    "the field needs seed value support of version {v}; pdfrs recognises up to version 3 (PDF 2.0)"
                )));
            }
        }
        if seed.is_required(SeedValue::FILTER) {
            if let Some(filter) = seed.filter.as_deref().filter(|f| *f != FILTER) {
                return Err(violation(format!(
                    "the field requires the {filter} signature handler; pdfrs signs as {FILTER}"
                )));
            }
        }
        if seed.is_required(SeedValue::SUB_FILTER)
            && !seed.sub_filters.is_empty()
            && !seed.sub_filters.iter().any(|s| s == sub_filter.name())
        {
            return Err(violation(format!(
                "the encoding must be one of {}; this signature is {}",
                quoted(&seed.sub_filters),
                sub_filter.name()
            )));
        }
        if seed.is_required(SeedValue::REASONS) {
            if seed.reasons.is_empty() || seed.reasons == ["."] {
                // Table 237: the Reason entry shall be omitted.
                plan.omit_reason = true;
            } else if is_timestamp {
                return Err(violation(format!(
                    "the field requires a reason ({}), which a document timestamp cannot have",
                    quoted(&seed.reasons)
                )));
            } else if !options.reason.as_ref().is_some_and(|r| seed.reasons.contains(r)) {
                return Err(violation(format!(
                    "the reason must be one of {}",
                    quoted(&seed.reasons)
                )));
            }
        }
        if seed.is_required(SeedValue::LEGAL_ATTESTATION) && !seed.legal_attestations.is_empty() {
            return Err(violation(format!(
                "the field requires a legal attestation ({}), which pdfrs cannot add",
                quoted(&seed.legal_attestations)
            )));
        }
        match seed.mdp {
            Some(0) if options.certification.is_some() => {
                return Err(violation(
                    "the field is for an approval signature (MDP P = 0), not a certification".to_owned(),
                ));
            }
            Some(p @ 1..=3) if options.certification.map(|c| i64::from(c.level())) != Some(p) => {
                return Err(violation(format!(
                    "the field is for a certification signature with DocMDP P = {p} (MDP)"
                )));
            }
            _ => {}
        }
        let lock_required = seed.is_required(SeedValue::LOCK_DOCUMENT);
        match seed.lock_document {
            Some(LockDocument::True) if lock_required => {
                if options.lock_document == Some(false) {
                    return Err(violation(
                        "the field requires the document to be locked when signing (LockDocument)".to_owned(),
                    ));
                }
                plan.lock = true;
            }
            // A recommendation: lock unless the caller decides otherwise.
            Some(LockDocument::True) => plan.lock = options.lock_document.unwrap_or(true),
            Some(LockDocument::False)
                if lock_required && (options.lock_document == Some(true) || field_lock_p == Some(1)) =>
            {
                return Err(violation(
                    "the field requires the document not to be locked when signing (LockDocument)".to_owned(),
                ));
            }
            _ => {}
        }
        if seed.is_required(SeedValue::APPEARANCE_FILTER) {
            if let Some(name) = &seed.appearance_filter {
                return Err(violation(format!(
                    "the field requires the named appearance {name:?}; pdfrs has no named appearances"
                )));
            }
        }
    }
    if plan.lock && is_timestamp {
        return Err(Error::InvalidInput("a document timestamp cannot lock the document"));
    }
    Ok(plan)
}

/// The required constraints of `seed` that only the signer can meet
/// (names of the entries): `DigestMethod`, `TimeStamp`, `AddRevInfo`, the
/// certificate entries and the signature policy.
pub(crate) fn signer_constraints(seed: &SeedValue) -> Vec<&'static str> {
    let mut out = Vec::new();
    if seed.is_required(SeedValue::DIGEST_METHOD) && !seed.digest_methods.is_empty() {
        out.push("DigestMethod");
    }
    if seed.timestamp.as_ref().is_some_and(|t| t.required) {
        out.push("TimeStamp");
    }
    if seed.add_rev_info && seed.is_required(SeedValue::ADD_REV_INFO) {
        out.push("AddRevInfo");
    }
    if let Some(cert) = &seed.cert {
        out.extend(cert.required_constraints());
    }
    out
}

fn flags(value: Option<Object<'_>>) -> u32 {
    // Bits beyond 32 are not defined.
    value.and_then(|v| v.as_i64()).map_or(0, |f| (f & 0xFFFF_FFFF) as u32)
}

fn integer<'a>(doc: &Document<'a>, dict: &Dict<'a>, key: &str) -> Option<i64> {
    dict.get(key).and_then(|v| doc.deref(v).ok()).and_then(|v| v.as_i64())
}

/// A name-typed entry. Strings are accepted too: some writers (pyHanko, for
/// `/DigestMethod`) store these values as strings.
fn name(value: &Object<'_>) -> Option<String> {
    value
        .as_name()
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .or_else(|| text(value))
}

fn text(value: &Object<'_>) -> Option<String> {
    value.as_string().map(|s| PdfString::new(s).to_text_lossy())
}

/// The elements of an array (resolved); a single value counts as one.
fn items<'a>(doc: &Document<'a>, value: Option<Object<'a>>) -> Vec<Object<'a>> {
    match value {
        Some(Object::Array(items)) => items.iter().filter_map(|i| doc.deref(i).ok()).collect(),
        Some(Object::Null) | None => Vec::new(),
        Some(single) => vec![single],
    }
}

fn names<'a>(doc: &Document<'a>, value: Option<Object<'a>>) -> Vec<String> {
    items(doc, value).iter().filter_map(name).collect()
}

fn texts<'a>(doc: &Document<'a>, value: Option<Object<'a>>) -> Vec<String> {
    items(doc, value).iter().filter_map(text).collect()
}

fn byte_strings<'a>(doc: &Document<'a>, value: Option<Object<'a>>) -> Vec<Vec<u8>> {
    items(doc, value)
        .iter()
        .filter_map(|i| i.as_string().map(<[u8]>::to_vec))
        .collect()
}

/// An OID from a byte string: dotted text (as in the spec's example), or
/// DER (with or without the tag and length).
fn oid_text(bytes: &[u8]) -> Option<String> {
    // Only text is trimmed: DER bytes may well be ASCII whitespace.
    let text = bytes.trim_ascii();
    if !text.is_empty() && text.iter().all(|b| b.is_ascii_digit() || *b == b'.') {
        return Some(String::from_utf8_lossy(text).into_owned());
    }
    let body = match bytes {
        [0x06, len, rest @ ..] if usize::from(*len) == rest.len() => rest,
        _ => bytes,
    };
    if body.last().is_none_or(|b| b & 0x80 != 0) {
        return None;
    }
    let mut arcs: Vec<u64> = Vec::new();
    let mut arc: u64 = 0;
    for &b in body {
        arc = arc.checked_mul(128)? | u64::from(b & 0x7F);
        if b & 0x80 == 0 {
            arcs.push(arc);
            arc = 0;
        }
    }
    let first = *arcs.first()?;
    let (a, b) = match first {
        0..40 => (0, first),
        40..80 => (1, first - 40),
        _ => (2, first - 80),
    };
    let mut out = format!("{a}.{b}");
    for arc in &arcs[1..] {
        out.push('.');
        out.push_str(&arc.to_string());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oids_from_text_or_der() {
        assert_eq!(
            oid_text(b"2.16.840.1.113733.1.7.1.1").as_deref(),
            Some("2.16.840.1.113733.1.7.1.1")
        );
        // 1.2.840.113549 in DER, with and without the tag.
        let der = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D];
        assert_eq!(oid_text(&der).as_deref(), Some("1.2.840.113549"));
        let tagged = [&[0x06, 6][..], &der].concat();
        assert_eq!(oid_text(&tagged).as_deref(), Some("1.2.840.113549"));
        assert_eq!(oid_text(b" 1.2.3 ").as_deref(), Some("1.2.3"));
        // A DER OID starting with a whitespace byte: 0.32 (0x20).
        assert_eq!(oid_text(&[0x20, 0x01]).as_deref(), Some("0.32.1"));
        assert_eq!(oid_text(&[0x86]), None, "truncated");
        assert_eq!(oid_text(b""), None);
    }
}
