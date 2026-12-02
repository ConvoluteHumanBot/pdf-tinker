//! Long-term validation data: the Document Security Store (DSS, ISO 32000-2
//! 12.8.4.3 / ETSI EN 319 142-1), used by PAdES B-LT and B-LTA.

use std::collections::HashSet;

use sha1::Digest;

use super::keys::Certificate;
use super::verify::verify;
use crate::document::Document;
use crate::error::Result;
use crate::object::{Dict, Name, Object, Stream};
use crate::write::{IncrementalUpdate, name};

/// Validation material to store in the document: certificates (DER), OCSP
/// responses (DER `OCSPResponse`) and CRLs (DER). Obtaining OCSP responses
/// and CRLs (network access) is up to the caller.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct ValidationData {
    /// DER certificates.
    pub certificates: Vec<Vec<u8>>,
    /// DER OCSP responses.
    pub ocsp_responses: Vec<Vec<u8>>,
    /// DER CRLs.
    pub crls: Vec<Vec<u8>>,
}

impl ValidationData {
    /// Adds a certificate.
    pub fn with_certificate(mut self, cert: &Certificate) -> Self {
        self.certificates.push(cert.der().to_vec());
        self
    }

    /// Adds a DER OCSP response.
    pub fn with_ocsp_response(mut self, der: Vec<u8>) -> Self {
        self.ocsp_responses.push(der);
        self
    }

    /// Adds a DER CRL.
    pub fn with_crl(mut self, der: Vec<u8>) -> Self {
        self.crls.push(der);
        self
    }

    /// Collects every certificate embedded in the document's signatures
    /// and timestamps (signers, intermediates, timestamp authorities).
    pub fn from_signatures(doc: &Document<'_>) -> Result<Self> {
        let mut out = ValidationData::default();
        for sig in doc.signatures()?.iter().filter(|s| s.signed) {
            if let Ok(report) = verify(doc.data(), sig) {
                let ts_cert = report.timestamp.as_ref().and_then(|t| t.authority.clone());
                for cert in report.certificates.iter().chain(ts_cert.iter()) {
                    out.certificates.push(cert.der().to_vec());
                }
            }
        }
        Ok(out)
    }
}

/// Appends the validation data to the document's DSS (creating it if
/// needed) as an incremental update. Items already present are not
/// duplicated. With `per_signature_vri`, a `/VRI` entry referencing all the
/// new items is added for each signature.
///
/// Allowed on every document, certified ones that permit no changes
/// included: ISO 32000-2 Table 257 does not count an update that only adds
/// a DSS as a change.
pub fn add_validation_data(doc: &Document<'_>, data: &ValidationData, per_signature_vri: bool) -> Result<Vec<u8>> {
    let mut update = IncrementalUpdate::new(doc)?;
    let root_id = doc
        .trailer()
        .get("Root")
        .and_then(Object::as_reference)
        .ok_or(crate::Error::InvalidInput("the catalog is not an indirect object"))?;
    let mut catalog = doc.catalog()?;
    let mut dss = match catalog.get("DSS") {
        Some(obj) => doc.resolve_dict(obj).unwrap_or_default(),
        None => Dict::new(),
    };

    let mut add_items =
        |key: &str, items: &[Vec<u8>], update: &mut IncrementalUpdate<'_, '_>| -> Vec<Object<'static>> {
            let mut existing: Vec<Object<'_>> = match dss.get(key).map(|a| doc.deref(a)) {
                Some(Ok(Object::Array(a))) => a,
                _ => Vec::new(),
            };
            let mut seen: HashSet<Vec<u8>> = existing
                .iter()
                .filter_map(|o| match doc.deref(o) {
                    Ok(Object::Stream(s)) => doc.decode_stream(&s).ok().map(|d| d.into_owned()),
                    _ => None,
                })
                .collect();
            let mut new_refs = Vec::new();
            for item in items {
                if seen.insert(item.clone()) {
                    let id = update.add(Object::Stream(Stream::new(Dict::new(), item.clone())));
                    new_refs.push(Object::Reference(id));
                }
            }
            existing.extend(new_refs.iter().cloned());
            let owned: Vec<Object<'static>> = existing.into_iter().map(Object::into_owned).collect();
            dss.insert(Name::new(key.as_bytes().to_vec()), Object::Array(owned));
            new_refs
        };
    let certs = add_items("Certs", &data.certificates, &mut update);
    let ocsps = add_items("OCSPs", &data.ocsp_responses, &mut update);
    let crls = add_items("CRLs", &data.crls, &mut update);

    if per_signature_vri {
        let mut vri = match dss.get("VRI") {
            Some(v) => doc.resolve_dict(v).unwrap_or_default(),
            None => Dict::new(),
        };
        for sig in doc.signatures()?.iter().filter(|s| s.signed) {
            // Key: uppercase hex SHA-1 of the signature's /Contents bytes.
            let key: String = sha1::Sha1::digest(&sig.contents)
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect();
            let mut entry = Dict::new();
            entry.insert(Name::new(&b"Type"[..]), name("VRI"));
            for (k, refs) in [("Cert", &certs), ("OCSP", &ocsps), ("CRL", &crls)] {
                if !refs.is_empty() {
                    entry.insert(Name::new(k.as_bytes().to_vec()), Object::Array(refs.clone()));
                }
            }
            vri.insert(Name::new(key.into_bytes()), Object::Dictionary(entry));
        }
        dss.insert(Name::new(&b"VRI"[..]), Object::Dictionary(vri.into_owned()));
    }

    dss.insert(Name::new(&b"Type"[..]), name("DSS"));
    let dss_id = update.add(Object::Dictionary(dss.into_owned()));
    catalog.insert(Name::new(&b"DSS"[..]), Object::Reference(dss_id));
    if !catalog.contains_key("Extensions") {
        // Declares the ETSI extension that defines the DSS (PDF 1.7 readers).
        let mut esic = Dict::new();
        esic.insert(Name::new(&b"BaseVersion"[..]), name("1.7"));
        esic.insert(Name::new(&b"ExtensionLevel"[..]), Object::Integer(1));
        let mut ext = Dict::new();
        ext.insert(Name::new(&b"ESIC"[..]), Object::Dictionary(esic));
        catalog.insert(Name::new(&b"Extensions"[..]), Object::Dictionary(ext));
    }
    update.set(root_id, Object::Dictionary(catalog));
    update.write()
}
