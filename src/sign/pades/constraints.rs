//! The seed value constraints that concern the signer (ISO 32000-2 Tables
//! 237 and 238): encoding, digest and signing certificate. The others are
//! checked when the signature is prepared (`sign::seed::plan`).

use x509_cert::ext::pkix::CertificatePolicies;

use super::keys::{Certificate, DigestAlgorithm, KeyAlgorithm, oid};
use super::verify::issued_by;
use crate::error::{Error, Result};
use crate::sign::{CertSeedValue, SeedValue};

/// Encodings a [`CmsSigner`](super::CmsSigner) produces.
const CADES: &str = "ETSI.CAdES.detached";
const PKCS7: &str = "adbe.pkcs7.detached";

/// The encoding to sign with (`true` = PAdES/CAdES), if the seed value
/// decides it: the first listed `/SubFilter` the signer produces, which
/// Table 237 says shall be used whether the constraint is required or not.
/// With a required `/SubFilter` naming none of them, signing does not take
/// place.
pub(crate) fn encoding(seed: &SeedValue) -> Result<Option<bool>> {
    if seed.sub_filters.is_empty() {
        return Ok(None);
    }
    let first = seed.sub_filters.iter().find_map(|s| match s.as_str() {
        CADES => Some(true),
        PKCS7 => Some(false),
        _ => None,
    });
    if first.is_none() && seed.is_required(SeedValue::SUB_FILTER) {
        return Err(Error::SeedValue(format!(
            "none of the required encodings ({}) can be produced ({CADES}, {PKCS7})",
            seed.sub_filters.join(", ")
        )));
    }
    Ok(first)
}

/// The digest to sign with. A required `/DigestMethod` (an unordered set,
/// pdf-issues #159) keeps `configured` if listed, else picks the first of
/// SHA-256, SHA-384 and SHA-512 that is listed. Table 237 applies it to RSA
/// keys only: other keys still prefer a listed digest but are never refused.
pub(crate) fn digest(seed: &SeedValue, configured: DigestAlgorithm, key: KeyAlgorithm) -> Result<DigestAlgorithm> {
    if !seed.is_required(SeedValue::DIGEST_METHOD) || seed.digest_methods.is_empty() {
        return Ok(configured);
    }
    let acceptable: Vec<DigestAlgorithm> = seed
        .digest_methods
        .iter()
        .filter_map(|n| DigestAlgorithm::from_name(n))
        .collect();
    if acceptable.contains(&configured) {
        return Ok(configured);
    }
    let preferred = [
        DigestAlgorithm::Sha256,
        DigestAlgorithm::Sha384,
        DigestAlgorithm::Sha512,
    ];
    if let Some(d) = preferred.into_iter().find(|d| acceptable.contains(d)) {
        return Ok(d);
    }
    if key != KeyAlgorithm::Rsa {
        return Ok(configured);
    }
    Err(Error::SeedValue(format!(
        "none of the required digest methods ({}) is supported (SHA256, SHA384, SHA512)",
        seed.digest_methods.join(", ")
    )))
}

/// Checks the required constraints of a certificate seed value against the
/// signer's chain (signer certificate first). Optional ones are
/// recommendations and do not stop signing.
pub(crate) fn check_certificate(cert: &CertSeedValue, chain: &[Certificate]) -> Result<()> {
    let signer = chain
        .first()
        .ok_or(Error::InvalidInput("a signer certificate is required"))?;
    let fail = |what: &str| {
        let mut message = format!("the signing certificate does not meet the field's {what} constraint");
        if let Some(url) = &cert.url {
            message.push_str(&format!(" (suitable credentials: {url})"));
        }
        Err(Error::SeedValue(message))
    };
    let required = |flag: u32, entries: bool| cert.is_required(flag) && entries;

    if required(CertSeedValue::SUBJECT, !cert.subjects.is_empty())
        && !cert.subjects.iter().any(|s| s.as_slice() == signer.der())
    {
        return fail("Subject");
    }
    if required(CertSeedValue::ISSUER, !cert.issuers.is_empty()) && !issued_by_any(chain, &cert.issuers) {
        return fail("Issuer");
    }
    // Table 238: OID is only used if Issuer is not empty.
    if required(
        CertSeedValue::OID,
        !cert.policy_oids.is_empty() && !cert.issuers.is_empty(),
    ) && !has_policies(signer, &cert.policy_oids)
    {
        return fail("OID (certificate policies)");
    }
    if required(CertSeedValue::SUBJECT_DN, !cert.subject_dns.is_empty())
        && !cert.subject_dns.iter().all(|dn| has_attributes(signer, dn))
    {
        return fail("SubjectDN");
    }
    if required(CertSeedValue::KEY_USAGE, !cert.key_usages.is_empty())
        && !cert.key_usages.iter().any(|ku| has_key_usage(signer, ku))
    {
        return fail("KeyUsage");
    }
    // The URL bit is ignored for the Browser usage (the default); other
    // usages are implementation-specific and unknown here.
    if let (true, Some(_), Some(kind)) = (
        cert.is_required(CertSeedValue::URL),
        &cert.url,
        cert.url_type.as_deref().filter(|t| *t != "Browser"),
    ) {
        return Err(Error::SeedValue(format!(
            "the field requires the {kind} URL usage, which pdfrs does not know"
        )));
    }
    Ok(())
}

/// Table 238 `/Issuer`: the signer certificate refers to one of `issuers`
/// directly or indirectly. Walks up the signer's chain, each step checked by
/// signature, and accepts when a listed certificate issued the current one.
fn issued_by_any(chain: &[Certificate], issuers: &[Vec<u8>]) -> bool {
    let issuers: Vec<Certificate> = issuers.iter().filter_map(|d| Certificate::from_der(d).ok()).collect();
    let mut current = &chain[0];
    for _ in 0..chain.len() {
        if issuers.iter().any(|i| issued_by(current, i)) {
            return true;
        }
        match chain.iter().find(|c| *c != current && issued_by(current, c)) {
            Some(parent) => current = parent,
            None => return false,
        }
    }
    false
}

/// Table 238 `/OID`: the certificate policies "that shall be present in the
/// signing certificate": every listed policy.
fn has_policies(cert: &Certificate, oids: &[String]) -> bool {
    let Ok(Some((_, policies))) = cert.x509().tbs_certificate.get::<CertificatePolicies>() else {
        return false;
    };
    oids.iter()
        .all(|wanted| policies.0.iter().any(|p| p.policy_identifier.to_string() == *wanted))
}

/// Table 238 `/SubjectDN`: the subject contains every attribute of the
/// dictionary (more attributes are allowed). Values compare
/// case-insensitively with whitespace collapsed (RFC 5280 7.1).
fn has_attributes(cert: &Certificate, dn: &[(String, String)]) -> bool {
    let subject = &cert.x509().tbs_certificate.subject;
    let attributes: Vec<(String, String)> = subject
        .0
        .iter()
        .flat_map(|rdn| rdn.0.iter())
        .filter_map(|atv| Some((atv.oid.to_string(), normalise(&directory_string(&atv.value)?))))
        .collect();
    dn.iter().all(|(name, value)| {
        let Some(oid) = attribute_oid(name) else {
            return false;
        };
        let value = normalise(value);
        attributes.iter().any(|(o, v)| *o == oid && *v == value)
    })
}

fn normalise(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The text of a DirectoryString (or IA5String) attribute value.
fn directory_string(value: &der::Any) -> Option<String> {
    use der::Tagged;
    let bytes = value.value();
    match u8::from(value.tag()) {
        // UTF8String, PrintableString, IA5String, VisibleString.
        0x0C | 0x13 | 0x16 | 0x1A => Some(String::from_utf8_lossy(bytes).into_owned()),
        // TeletexString: Latin-1 in practice.
        0x14 => Some(bytes.iter().map(|&b| char::from(b)).collect()),
        // BMPString: UTF-16BE.
        0x1E => {
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            Some(String::from_utf16_lossy(&units))
        }
        // UniversalString: UTF-32BE.
        0x1C => Some(
            bytes
                .chunks_exact(4)
                .filter_map(|c| char::from_u32(u32::from_be_bytes([c[0], c[1], c[2], c[3]])))
                .collect(),
        ),
        _ => None,
    }
}

/// The OID of a subject DN attribute: a dotted OID, or a standard name
/// (RFC 4519 / RFC 5280, case-insensitive).
fn attribute_oid(name: &str) -> Option<String> {
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return Some(name.to_owned());
    }
    let oid = match name.to_ascii_lowercase().as_str() {
        "cn" | "commonname" => "2.5.4.3",
        "sn" | "surname" => "2.5.4.4",
        "serialnumber" => "2.5.4.5",
        "c" | "countryname" => "2.5.4.6",
        "l" | "localityname" => "2.5.4.7",
        "st" | "s" | "stateorprovincename" => "2.5.4.8",
        "street" | "streetaddress" => "2.5.4.9",
        "o" | "organizationname" => "2.5.4.10",
        "ou" | "organizationalunitname" => "2.5.4.11",
        "title" => "2.5.4.12",
        "givenname" | "gn" => "2.5.4.42",
        "initials" => "2.5.4.43",
        "generationqualifier" => "2.5.4.44",
        "dnqualifier" => "2.5.4.46",
        "pseudonym" => "2.5.4.65",
        "organizationidentifier" => "2.5.4.97",
        "email" | "emailaddress" | "e" => "1.2.840.113549.1.9.1",
        "dc" | "domaincomponent" => "0.9.2342.19200300.100.1.25",
        "uid" | "userid" => "0.9.2342.19200300.100.1.1",
        _ => return None,
    };
    Some(oid.to_owned())
}

/// Table 238 `/KeyUsage`: one character per usage, `digitalSignature`
/// first: `1` set, `0` not set, anything else (`X`) does not matter. The
/// extension must be present for a `0` or `1` to match.
fn has_key_usage(cert: &Certificate, pattern: &str) -> bool {
    let bits = key_usage(cert);
    pattern.chars().take(9).enumerate().all(|(i, c)| match c {
        '0' => bits.is_some_and(|b| !b[i]),
        '1' => bits.is_some_and(|b| b[i]),
        _ => true,
    })
}

/// The nine key-usage bits of the certificate, if it has the extension.
fn key_usage(cert: &Certificate) -> Option<[bool; 9]> {
    use der::Decode;
    let ext = cert
        .x509()
        .tbs_certificate
        .extensions
        .iter()
        .flatten()
        .find(|e| e.extn_id == oid::KEY_USAGE)?;
    let bits = der::asn1::BitString::from_der(ext.extn_value.as_bytes()).ok()?;
    let mut out = [false; 9];
    for (i, set) in bits.bits().take(9).enumerate() {
        out[i] = set;
    }
    Some(out)
}
