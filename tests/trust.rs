//! Certificate trust validation (feature `pades`): certification paths,
//! revocation through OCSP responses and CRLs, and the ETSI EN 319 102-1
//! time model, on a test PKI with controlled validity periods.

mod common;

use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::*;
use const_oid::{AssociatedOid, ObjectIdentifier};
use der::asn1::{BitString, Ia5String, OctetString};
use der::{Decode, Encode, EncodeValue, Length, Writer};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey};
use p256::pkcs8::EncodePrivateKey;
use pdfrs::sign::SignOptions;
use pdfrs::sign::pades::{
    self, Certificate, CmsSigner, DigestAlgorithm, LocalTimestampAuthority, PrivateKey, RevocationChecking,
    RevocationFetcher, RevocationKind, RevocationOrigin, RevocationReason, RevocationStatus, TrustIssue, TrustReport,
    TrustStatus, ValidationContext, ValidationData, VerificationReport,
};
use pdfrs::{Document, Error};
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use x509_cert::builder::{Builder, CertificateBuilder, Profile};
use x509_cert::crl::{CertificateList, RevokedCert, TbsCertList};
use x509_cert::ext::pkix::constraints::name::GeneralSubtree;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    AccessDescription, AuthorityInfoAccessSyntax, CrlReason, ExtendedKeyUsage, NameConstraints,
};
use x509_cert::ext::{AsExtension, Extension};
use x509_cert::name::{Name, RdnSequence};
use x509_cert::serial_number::SerialNumber;
use x509_cert::time::{Time, Validity};
use x509_ocsp::builder::OcspResponseBuilder;
use x509_ocsp::{CertId, CertStatus, OcspGeneralizedTime, RevokedInfo, SingleResponse};

// ------------------------------------------------------------- test PKI

const DAY: u64 = 86_400;
const KP_TIME_STAMPING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.8");
const KP_OCSP_SIGNING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.9");
const AD_OCSP: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1");
const ALICE_OCSP_URL: &str = "http://ocsp.test/issuing-ca";

/// `now` shifted by `days` (negative: in the past).
fn at(now: SystemTime, days: i64) -> SystemTime {
    let d = Duration::from_secs(days.unsigned_abs() * DAY);
    if days < 0 { now - d } else { now + d }
}

fn base_time() -> SystemTime {
    // Whole seconds: GeneralizedTime has no fractions.
    UNIX_EPOCH + Duration::from_secs(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs())
}

fn test_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32].into()).unwrap()
}

fn spki(key: &SigningKey) -> SubjectPublicKeyInfoOwned {
    SubjectPublicKeyInfoOwned::from_key(*key.verifying_key()).unwrap()
}

fn validity(from: SystemTime, to: SystemTime) -> Validity {
    Validity {
        not_before: Time::try_from(from).unwrap(),
        not_after: Time::try_from(to).unwrap(),
    }
}

fn private(key: &SigningKey) -> PrivateKey {
    PrivateKey::from_pkcs8_der(key.to_pkcs8_der().unwrap().as_bytes()).unwrap()
}

fn x509(cert: &Certificate) -> x509_cert::Certificate {
    x509_cert::Certificate::from_der(cert.der()).unwrap()
}

/// A value-less extension (`NULL`) with a fixed OID and criticality.
macro_rules! null_extension {
    ($name:ident, $oid:expr, $critical:expr) => {
        struct $name;
        impl AssociatedOid for $name {
            const OID: ObjectIdentifier = ObjectIdentifier::new_unwrap($oid);
        }
        impl EncodeValue for $name {
            fn value_len(&self) -> der::Result<Length> {
                Ok(Length::ZERO)
            }
            fn encode_value(&self, _: &mut impl Writer) -> der::Result<()> {
                Ok(())
            }
        }
        impl der::Tagged for $name {
            fn tag(&self) -> der::Tag {
                der::Tag::Null
            }
        }
        impl AsExtension for $name {
            fn critical(&self, _: &Name, _: &[Extension]) -> bool {
                $critical
            }
        }
    };
}

null_extension!(OcspNoCheck, "1.3.6.1.5.5.7.48.1.5", false);
null_extension!(UnknownCritical, "1.3.6.1.4.1.99999.42", true);

/// `extendedKeyUsage` with a chosen criticality.
struct Eku(ExtendedKeyUsage, bool);

impl AssociatedOid for Eku {
    const OID: ObjectIdentifier = ExtendedKeyUsage::OID;
}

impl EncodeValue for Eku {
    fn value_len(&self) -> der::Result<Length> {
        self.0.value_len()
    }
    fn encode_value(&self, w: &mut impl Writer) -> der::Result<()> {
        self.0.encode_value(w)
    }
}

impl der::Tagged for Eku {
    fn tag(&self) -> der::Tag {
        self.0.tag()
    }
}

impl AsExtension for Eku {
    fn critical(&self, _: &Name, _: &[Extension]) -> bool {
        self.1
    }
}

type Extra<'a> = &'a dyn Fn(&mut CertificateBuilder<'_, SigningKey>);

/// A certification authority: its name, key and certificate.
struct Ca {
    name: Name,
    key: SigningKey,
    cert: Certificate,
}

impl Ca {
    fn root(seed: u8, subject: &str, validity: Validity) -> Ca {
        let key = test_key(seed);
        let name = Name::from_str(subject).unwrap();
        let builder = CertificateBuilder::new(
            Profile::Root,
            SerialNumber::from(u32::from(seed)),
            validity,
            name.clone(),
            spki(&key),
            &key,
        )
        .unwrap();
        let cert = Certificate::from_der(&builder.build::<DerSignature>().unwrap().to_der().unwrap()).unwrap();
        Ca { name, key, cert }
    }

    fn leaf_profile(&self) -> Profile {
        Profile::Leaf {
            issuer: self.name.clone(),
            enable_key_agreement: false,
            enable_key_encipherment: false,
        }
    }

    fn issue(
        &self,
        profile: Profile,
        serial: u32,
        subject: &str,
        validity: Validity,
        key: &SigningKey,
        extra: Extra<'_>,
    ) -> Certificate {
        let mut builder = CertificateBuilder::new(
            profile,
            SerialNumber::from(serial),
            validity,
            Name::from_str(subject).unwrap(),
            spki(key),
            &self.key,
        )
        .unwrap();
        extra(&mut builder);
        Certificate::from_der(&builder.build::<DerSignature>().unwrap().to_der().unwrap()).unwrap()
    }

    /// A subordinate authority; `ca: false` issues it with a leaf profile
    /// (no `cA` flag), to test path constraints.
    fn sub(&self, seed: u8, subject: &str, validity: Validity, ca: bool, extra: Extra<'_>) -> Ca {
        let key = test_key(seed);
        let profile = if ca {
            Profile::SubCA {
                issuer: self.name.clone(),
                path_len_constraint: None,
            }
        } else {
            self.leaf_profile()
        };
        let cert = self.issue(profile, u32::from(seed), subject, validity, &key, extra);
        Ca {
            name: Name::from_str(subject).unwrap(),
            key,
            cert,
        }
    }

    /// A CRL listing `revoked` (serial, time, reason).
    fn crl(
        &self,
        this: SystemTime,
        next: Option<SystemTime>,
        revoked: &[(u32, SystemTime, Option<CrlReason>)],
    ) -> Vec<u8> {
        let alg = AlgorithmIdentifierOwned {
            oid: ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2"),
            parameters: None,
        };
        let entries: Vec<RevokedCert> = revoked
            .iter()
            .map(|(serial, when, why)| RevokedCert {
                serial_number: SerialNumber::from(*serial),
                revocation_date: Time::try_from(*when).unwrap(),
                crl_entry_extensions: why.map(|r| {
                    vec![Extension {
                        extn_id: CrlReason::OID,
                        critical: false,
                        extn_value: OctetString::new(r.to_der().unwrap()).unwrap(),
                    }]
                }),
            })
            .collect();
        let tbs = TbsCertList {
            version: x509_cert::Version::V2,
            signature: alg.clone(),
            issuer: self.name.clone(),
            this_update: Time::try_from(this).unwrap(),
            next_update: next.map(|n| Time::try_from(n).unwrap()),
            revoked_certificates: (!entries.is_empty()).then_some(entries),
            crl_extensions: None,
        };
        let sig: DerSignature = self.key.sign(&tbs.to_der().unwrap());
        CertificateList {
            tbs_cert_list: tbs,
            signature_algorithm: alg,
            signature: BitString::from_bytes(sig.as_bytes()).unwrap(),
        }
        .to_der()
        .unwrap()
    }

    /// An OCSP response about `cert` (issued by this CA), signed by
    /// `responder` (key and certificate) or by the CA itself.
    fn ocsp(
        &self,
        responder: Option<(&SigningKey, &Certificate)>,
        cert: &Certificate,
        status: CertStatus,
        this: SystemTime,
        next: Option<SystemTime>,
    ) -> Vec<u8> {
        let id = CertId::from_cert::<sha1::Sha1>(&x509(&self.cert), &x509(cert)).unwrap();
        let mut single = SingleResponse::new(id, status, OcspGeneralizedTime::try_from(this).unwrap());
        if let Some(next) = next {
            single = single.with_next_update(OcspGeneralizedTime::try_from(next).unwrap());
        }
        let (mut key, name, certs) = match responder {
            Some((key, c)) => (key.clone(), x509(c).tbs_certificate.subject, Some(vec![x509(c)])),
            None => (self.key.clone(), self.name.clone(), None),
        };
        OcspResponseBuilder::new(name)
            .with_single_response(single)
            .sign::<_, DerSignature>(&mut key, certs, OcspGeneralizedTime::try_from(this).unwrap())
            .unwrap()
            .to_der()
            .unwrap()
    }
}

fn revoked_at(time: SystemTime) -> CertStatus {
    CertStatus::revoked(RevokedInfo {
        revocation_time: OcspGeneralizedTime::try_from(time).unwrap(),
        revocation_reason: None,
    })
}

/// Root → issuing CA → signers, timestamp authorities and a delegated OCSP
/// responder, around a fixed `now`.
struct World {
    now: SystemTime,
    root: Ca,
    ica: Ca,
    responder_key: SigningKey,
    responder: Certificate,
}

impl World {
    fn new() -> World {
        let now = base_time();
        let root = Ca::root(1, "CN=Test Root,O=pdfrs", validity(at(now, -1000), at(now, 3650)));
        let ica = root.sub(
            2,
            "CN=Issuing CA,O=pdfrs",
            validity(at(now, -900), at(now, 3000)),
            true,
            &|_| {},
        );
        let responder_key = test_key(5);
        let responder = ica.issue(
            ica.leaf_profile(),
            300,
            "CN=OCSP Responder,O=pdfrs",
            validity(at(now, -900), at(now, 900)),
            &responder_key,
            &|b| {
                b.add_extension(&ExtendedKeyUsage(vec![KP_OCSP_SIGNING])).unwrap();
                b.add_extension(&OcspNoCheck).unwrap();
            },
        );
        World {
            now,
            root,
            ica,
            responder_key,
            responder,
        }
    }

    /// A signer certificate from the issuing CA, valid `from`..`to` days
    /// around now, with an OCSP URL.
    fn signer(&self, seed: u8, serial: u32, from: i64, to: i64) -> (SigningKey, Certificate) {
        let key = test_key(seed);
        let cert = self.ica.issue(
            self.ica.leaf_profile(),
            serial,
            &format!("CN=Signer {serial},O=pdfrs"),
            validity(at(self.now, from), at(self.now, to)),
            &key,
            &|b| {
                let aia = AuthorityInfoAccessSyntax(vec![AccessDescription {
                    access_method: AD_OCSP,
                    access_location: GeneralName::UniformResourceIdentifier(Ia5String::new(ALICE_OCSP_URL).unwrap()),
                }]);
                b.add_extension(&aia).unwrap();
            },
        );
        (key, cert)
    }

    fn cms(&self, key: &SigningKey, cert: &Certificate) -> CmsSigner {
        CmsSigner::new(private(key), vec![cert.clone(), self.ica.cert.clone()]).unwrap()
    }

    /// A timestamp authority from the issuing CA (critical timeStamping
    /// usage unless `critical` is false), valid `from`..`to` days, whose
    /// clock reads `clock`.
    fn tsa(
        &self,
        seed: u8,
        serial: u32,
        from: i64,
        to: i64,
        clock: SystemTime,
        critical: bool,
    ) -> (LocalTimestampAuthority, Certificate) {
        let key = test_key(seed);
        let cert = self.ica.issue(
            self.ica.leaf_profile(),
            serial,
            &format!("CN=TSA {serial},O=pdfrs"),
            validity(at(self.now, from), at(self.now, to)),
            &key,
            &|b| {
                b.add_extension(&Eku(ExtendedKeyUsage(vec![KP_TIME_STAMPING]), critical))
                    .unwrap()
            },
        );
        let tsa = LocalTimestampAuthority::new(private(&key), vec![cert.clone(), self.ica.cert.clone()], "1.2.3.4")
            .unwrap()
            .with_clock(move || clock);
        (tsa, cert)
    }

    /// "Good" from the delegated responder, issued at `this`, valid 7 days.
    fn good(&self, cert: &Certificate, this: SystemTime) -> Vec<u8> {
        self.ica.ocsp(
            Some((&self.responder_key, &self.responder)),
            cert,
            CertStatus::good(),
            this,
            Some(this + Duration::from_secs(7 * DAY)),
        )
    }

    /// The root's CRL (nothing revoked), covering the issuing CA.
    fn root_crl(&self, this: SystemTime) -> Vec<u8> {
        self.root.crl(this, Some(this + Duration::from_secs(30 * DAY)), &[])
    }

    fn context(&self) -> ValidationContext {
        ValidationContext::new()
            .with_trust_root(self.root.cert.clone())
            .with_time(self.now)
    }

    /// Revocation data making `certs` and the issuing CA good now.
    fn fresh_data(&self, certs: &[&Certificate]) -> ValidationData {
        let mut data = ValidationData::default().with_crl(self.root_crl(at(self.now, -1)));
        for cert in certs {
            data = data.with_ocsp_response(self.good(cert, at(self.now, -1)));
        }
        data
    }
}

fn contract() -> Vec<u8> {
    text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]).build()
}

fn sign(pdf: &[u8], signer: &CmsSigner) -> Vec<u8> {
    pades::sign(&Document::parse(pdf).unwrap(), &SignOptions::default(), signer).unwrap()
}

fn validate(pdf: &[u8], context: &ValidationContext) -> Vec<VerificationReport> {
    Document::parse(pdf)
        .unwrap()
        .validate_signatures(context)
        .unwrap()
        .into_iter()
        .map(|(_, r)| r)
        .collect()
}

fn trust(report: &VerificationReport) -> &TrustReport {
    report.trust.as_ref().expect("validate sets the trust report")
}

fn subjects(t: &TrustReport) -> Vec<String> {
    t.chain.iter().map(|c| c.certificate.subject()).collect()
}

fn has_issue(t: &TrustReport, test: impl Fn(&TrustIssue) -> bool) -> bool {
    t.issues.iter().any(test)
}

// ------------------------------------------------------------- paths

#[test]
fn trusted_path_with_revocation_data_from_the_caller() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));

    // Plain verification never sets trust.
    let plain = Document::parse(&signed).unwrap().verify_signatures().unwrap();
    assert!(plain[0].1.trust.is_none() && !plain[0].1.is_trusted());

    let reports = validate(&signed, &w.context().with_validation_data(w.fresh_data(&[&alice])));
    let t = trust(&reports[0]);
    assert_eq!(t.status, TrustStatus::Trusted, "{:?}", t.issues);
    assert!(reports[0].is_trusted());
    assert!(t.issues.is_empty());
    assert_eq!(
        subjects(t),
        [alice.subject(), w.ica.cert.subject(), w.root.cert.subject()]
    );
    assert!(!t.time_from_timestamp);
    assert_eq!(t.validation_time, w.now);
    let revocation: Vec<&RevocationStatus> = t.chain.iter().map(|c| &c.revocation).collect();
    assert!(matches!(
        revocation[0],
        RevocationStatus::Good { source } if source.kind == RevocationKind::Ocsp && source.origin == RevocationOrigin::Caller
    ));
    assert!(matches!(
        revocation[1],
        RevocationStatus::Good { source } if source.kind == RevocationKind::Crl
    ));
    assert_eq!(*revocation[2], RevocationStatus::NotChecked);
}

#[test]
fn no_trust_root_or_missing_intermediate() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));
    let data = w.fresh_data(&[&alice]);

    for context in [
        ValidationContext::new().with_time(w.now),
        ValidationContext::new()
            .with_time(w.now)
            .with_trust_root(Ca::root(77, "CN=Other Root", validity(at(w.now, -10), at(w.now, 10))).cert),
    ] {
        let t = trust(&validate(&signed, &context.with_validation_data(data.clone()))[0]).clone();
        assert_eq!(t.status, TrustStatus::Indeterminate);
        assert!(t.chain.is_empty());
        assert!(has_issue(&t, |i| matches!(i, TrustIssue::NoChain { .. })));
    }

    // A signature that embeds only the signer: the intermediate must come
    // from the caller.
    let lone = CmsSigner::new(private(&key), vec![alice.clone()]).unwrap();
    let signed = sign(&contract(), &lone);
    let context = w.context().with_validation_data(data);
    let t = trust(&validate(&signed, &context)[0]).clone();
    assert!(has_issue(&t, |i| matches!(i, TrustIssue::NoChain { .. })));
    let t = trust(&validate(&signed, &context.with_intermediate(w.ica.cert.clone()))[0]).clone();
    assert_eq!(t.status, TrustStatus::Trusted, "{:?}", t.issues);
}

#[test]
fn path_constraints() {
    let w = World::new();
    let v = || validity(at(w.now, -30), at(w.now, 365));

    // An intermediate without the cA flag.
    let fake = w.root.sub(20, "CN=Not A CA,O=pdfrs", v(), false, &|_| {});
    let key = test_key(21);
    let leaf = fake.issue(fake.leaf_profile(), 2100, "CN=Leaf,O=pdfrs", v(), &key, &|_| {});
    let signed = sign(
        &contract(),
        &CmsSigner::new(private(&key), vec![leaf.clone(), fake.cert.clone()]).unwrap(),
    );
    let t = trust(&validate(&signed, &w.context())[0]).clone();
    assert_eq!(t.status, TrustStatus::Indeterminate);
    assert!(has_issue(&t, |i| matches!(
        i,
        TrustIssue::ChainConstraints { certificate, detail } if *certificate == fake.cert.subject() && detail.contains("not a CA")
    )));
    // Revocation is not checked on a path that fails anyway.
    assert!(t.chain.iter().all(|c| c.revocation == RevocationStatus::NotChecked));

    // An unknown critical extension in the signer's certificate.
    let key = test_key(22);
    let odd = w
        .ica
        .issue(w.ica.leaf_profile(), 2200, "CN=Odd,O=pdfrs", v(), &key, &|b| {
            b.add_extension(&UnknownCritical).unwrap()
        });
    let signed = sign(&contract(), &w.cms(&key, &odd));
    let t = trust(&validate(&signed, &w.context().with_revocation_checking(RevocationChecking::Off))[0]).clone();
    assert!(has_issue(&t, |i| matches!(
        i,
        TrustIssue::ChainConstraints { detail, .. } if detail.contains("1.3.6.1.4.1.99999.42")
    )));

    // Name constraints: the CA may only issue below its permitted subtree.
    let allowed = Name::from_str("CN=Alice,O=pdfrs").unwrap();
    let base = RdnSequence(vec![allowed.0[0].clone()]);
    let constraints = NameConstraints {
        permitted_subtrees: Some(vec![GeneralSubtree {
            base: GeneralName::DirectoryName(base),
            minimum: 0,
            maximum: None,
        }]),
        excluded_subtrees: None,
    };
    let constrained = w.root.sub(23, "CN=Constrained CA,O=pdfrs", v(), true, &|b| {
        b.add_extension(&constraints).unwrap()
    });
    let context = w.context().with_revocation_checking(RevocationChecking::Off);
    for (subject, ok) in [("CN=Alice,O=pdfrs", true), ("CN=Mallory,O=Elsewhere", false)] {
        let key = test_key(24);
        let leaf = constrained.issue(constrained.leaf_profile(), 2400, subject, v(), &key, &|_| {});
        let signed = sign(
            &contract(),
            &CmsSigner::new(private(&key), vec![leaf, constrained.cert.clone()]).unwrap(),
        );
        let t = trust(&validate(&signed, &context)[0]).clone();
        assert_eq!(t.status == TrustStatus::Trusted, ok, "{subject}: {:?}", t.issues);
    }
}

// ------------------------------------------------------------- revocation

#[test]
fn revocation_checking_policies() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));

    let t = trust(&validate(&signed, &w.context())[0]).clone();
    assert_eq!(t.status, TrustStatus::Indeterminate);
    let unknown: Vec<&TrustIssue> = t
        .issues
        .iter()
        .filter(|i| matches!(i, TrustIssue::RevocationUnknown { .. }))
        .collect();
    assert_eq!(unknown.len(), 2, "signer and issuing CA: {:?}", t.issues);

    let t = trust(
        &validate(
            &signed,
            &w.context().with_revocation_checking(RevocationChecking::IfAvailable),
        )[0],
    )
    .clone();
    assert_eq!(t.status, TrustStatus::Trusted);
    assert_eq!(t.issues.len(), 2, "missing data is still reported");

    let t = trust(&validate(&signed, &w.context().with_revocation_checking(RevocationChecking::Off))[0]).clone();
    assert_eq!(t.status, TrustStatus::Trusted);
    assert!(t.issues.is_empty());
    assert!(t.chain.iter().all(|c| c.revocation == RevocationStatus::NotChecked));
}

#[test]
fn revoked_and_suspended_certificates() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));
    let revoked_on = at(w.now, -2);

    // Revoked by CRL.
    let crl = w.ica.crl(
        at(w.now, -1),
        Some(at(w.now, 6)),
        &[(100, revoked_on, Some(CrlReason::KeyCompromise))],
    );
    let data = ValidationData::default()
        .with_crl(crl)
        .with_crl(w.root_crl(at(w.now, -1)));
    let t = trust(&validate(&signed, &w.context().with_validation_data(data))[0]).clone();
    assert_eq!(t.status, TrustStatus::Failed);
    assert!(has_issue(
        &t,
        |i| matches!(i, TrustIssue::Revoked { time, .. } if *time == revoked_on)
    ));
    assert!(matches!(
        t.chain[0].revocation,
        RevocationStatus::Revoked {
            reason: Some(RevocationReason::KeyCompromise),
            ..
        }
    ));

    // Revoked by OCSP, even when an older CRL still says good.
    let ocsp = w.ica.ocsp(
        Some((&w.responder_key, &w.responder)),
        &alice,
        revoked_at(revoked_on),
        at(w.now, -1),
        Some(at(w.now, 6)),
    );
    let data = ValidationData::default()
        .with_crl(w.ica.crl(at(w.now, -3), Some(at(w.now, 4)), &[]))
        .with_ocsp_response(ocsp)
        .with_crl(w.root_crl(at(w.now, -1)));
    let t = trust(&validate(&signed, &w.context().with_validation_data(data))[0]).clone();
    assert_eq!(t.status, TrustStatus::Failed);

    // On hold: indeterminate, not failed.
    let crl = w.ica.crl(
        at(w.now, -1),
        Some(at(w.now, 6)),
        &[(100, revoked_on, Some(CrlReason::CertificateHold))],
    );
    let data = ValidationData::default()
        .with_crl(crl)
        .with_crl(w.root_crl(at(w.now, -1)));
    let t = trust(&validate(&signed, &w.context().with_validation_data(data))[0]).clone();
    assert_eq!(t.status, TrustStatus::Indeterminate);
    assert!(has_issue(&t, |i| matches!(i, TrustIssue::Suspended { .. })));
}

#[test]
fn unusable_revocation_data_is_ignored() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));
    let (mallory_key, mallory) = w.signer(6, 600, -30, 365);
    let other_root = Ca::root(78, "CN=Test Root,O=pdfrs", validity(at(w.now, -10), at(w.now, 10)));
    let good = w.good(&alice, at(w.now, -1));
    let cases: Vec<(&str, Vec<u8>)> = vec![
        // Expired: nextUpdate before now.
        (
            "stale",
            w.ica.ocsp(
                Some((&w.responder_key, &w.responder)),
                &alice,
                CertStatus::good(),
                at(w.now, -10),
                Some(at(w.now, -3)),
            ),
        ),
        // Signed by a certificate without id-kp-OCSPSigning.
        (
            "unauthorised responder",
            w.ica.ocsp(
                Some((&mallory_key, &mallory)),
                &alice,
                CertStatus::good(),
                at(w.now, -1),
                None,
            ),
        ),
        // A CRL with the right name but the wrong key.
        ("forged CRL", other_root.crl(at(w.now, -1), Some(at(w.now, 6)), &[])),
        ("garbage", b"not revocation data".to_vec()),
        ("truncated", good[..good.len() / 2].to_vec()),
    ];
    for (what, item) in cases {
        let data = ValidationData::default()
            .with_ocsp_response(item.clone())
            .with_crl(item)
            .with_crl(w.root_crl(at(w.now, -1)));
        let t = trust(&validate(&signed, &w.context().with_validation_data(data))[0]).clone();
        assert_eq!(t.status, TrustStatus::Indeterminate, "{what}");
        assert_eq!(t.chain[0].revocation, RevocationStatus::Unknown, "{what}");
    }
}

#[test]
fn damaged_revocation_data_never_panics() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));
    let ocsp = w.good(&alice, at(w.now, -1));
    let crl = w.root_crl(at(w.now, -1));
    // Every byte flipped in turn (strided to keep the test fast), plus
    // every truncation length.
    for (i, item) in [&ocsp, &crl].into_iter().enumerate() {
        let mut variants: Vec<Vec<u8>> = (0..item.len())
            .step_by(3)
            .map(|p| {
                let mut v = item.clone();
                v[p] ^= 0xFF;
                v
            })
            .collect();
        variants.extend((0..item.len()).step_by(7).map(|n| item[..n].to_vec()));
        for v in variants {
            let data = if i == 0 {
                ValidationData::default().with_ocsp_response(v).with_crl(crl.clone())
            } else {
                ValidationData::default().with_ocsp_response(ocsp.clone()).with_crl(v)
            };
            let reports = validate(&signed, &w.context().with_validation_data(data));
            assert_ne!(trust(&reports[0]).status, TrustStatus::Failed);
        }
    }
}

#[test]
fn ocsp_signed_by_the_issuing_ca_itself() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));
    let ocsp = w
        .ica
        .ocsp(None, &alice, CertStatus::good(), at(w.now, -1), Some(at(w.now, 6)));
    let data = ValidationData::default()
        .with_ocsp_response(ocsp)
        .with_crl(w.root_crl(at(w.now, -1)));
    let t = trust(&validate(&signed, &w.context().with_validation_data(data))[0]).clone();
    assert_eq!(t.status, TrustStatus::Trusted, "{:?}", t.issues);
}

#[test]
fn revocation_data_in_the_document_security_store() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));
    let doc = Document::parse(&signed).unwrap();
    let lt = pades::add_validation_data(&doc, &w.fresh_data(&[&alice]), true).unwrap();
    let t = trust(&validate(&lt, &w.context())[0]).clone();
    assert_eq!(t.status, TrustStatus::Trusted, "{:?}", t.issues);
    assert!(matches!(
        t.chain[0].revocation,
        RevocationStatus::Good { source } if source.origin == RevocationOrigin::Document
    ));
}

/// Answers OCSP requests with a fixed response; CRL downloads fail.
struct Fetcher {
    response: Vec<u8>,
    serial: Vec<u8>,
    log: Arc<Mutex<Vec<String>>>,
}

impl RevocationFetcher for Fetcher {
    fn fetch_ocsp(&self, url: &str, request: &[u8]) -> pdfrs::Result<Vec<u8>> {
        self.log.lock().unwrap().push(url.to_string());
        let request = x509_ocsp::OcspRequest::from_der(request).unwrap();
        let ids: Vec<&[u8]> = request
            .tbs_request
            .request_list
            .iter()
            .map(|r| r.req_cert.serial_number.as_bytes())
            .collect();
        assert_eq!(ids, [self.serial.as_slice()]);
        Ok(self.response.clone())
    }

    fn fetch_crl(&self, url: &str) -> pdfrs::Result<Vec<u8>> {
        self.log.lock().unwrap().push(url.to_string());
        Err(Error::Io("offline".into()))
    }
}

#[test]
fn missing_revocation_data_is_fetched() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed = sign(&contract(), &w.cms(&key, &alice));
    let log = Arc::new(Mutex::new(Vec::new()));
    let fetcher = Fetcher {
        response: w.good(&alice, at(w.now, -1)),
        serial: x509(&alice).tbs_certificate.serial_number.as_bytes().to_vec(),
        log: log.clone(),
    };
    let context = w
        .context()
        .with_validation_data(ValidationData::default().with_crl(w.root_crl(at(w.now, -1))))
        .with_fetcher(fetcher);
    let t = trust(&validate(&signed, &context)[0]).clone();
    assert_eq!(t.status, TrustStatus::Trusted, "{:?}", t.issues);
    assert!(matches!(
        t.chain[0].revocation,
        RevocationStatus::Good { source } if source.origin == RevocationOrigin::Fetched
    ));
    assert_eq!(*log.lock().unwrap(), [ALICE_OCSP_URL]);

    // A failing transport: unknown, with the URL in the explanation.
    let failing = |url: &str, _: &[u8]| -> pdfrs::Result<Vec<u8>> { Err(Error::Io(format!("cannot reach {url}"))) };
    struct Failing<F>(F);
    impl<F: Fn(&str, &[u8]) -> pdfrs::Result<Vec<u8>> + Send + Sync> RevocationFetcher for Failing<F> {
        fn fetch_ocsp(&self, url: &str, request: &[u8]) -> pdfrs::Result<Vec<u8>> {
            (self.0)(url, request)
        }
        fn fetch_crl(&self, url: &str) -> pdfrs::Result<Vec<u8>> {
            (self.0)(url, &[])
        }
    }
    let t = trust(&validate(&signed, &w.context().with_fetcher(Failing(failing)))[0]).clone();
    assert_eq!(t.status, TrustStatus::Indeterminate);
    assert!(has_issue(&t, |i| matches!(
        i,
        TrustIssue::RevocationUnknown { detail, .. } if detail.contains(ALICE_OCSP_URL)
    )));
}

// ------------------------------------------------------------- time model

#[test]
fn revoked_after_the_signature_timestamp_is_still_trusted() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let signed_at = at(w.now, -10);
    let (tsa, tsa_cert) = w.tsa(7, 700, -100, 900, signed_at, true);
    let with_ts = sign(&contract(), &w.cms(&key, &alice).with_timestamp(tsa));
    let without_ts = sign(&contract(), &w.cms(&key, &alice));

    let crl = w
        .ica
        .crl(at(w.now, -1), Some(at(w.now, 6)), &[(100, at(w.now, -5), None)]);
    let data = ValidationData::default()
        .with_crl(crl)
        .with_crl(w.root_crl(at(w.now, -1)))
        .with_ocsp_response(w.good(&tsa_cert, at(w.now, -1)));
    let context = w.context().with_validation_data(data);

    let report = &validate(&with_ts, &context)[0];
    let ts_trust = report.timestamp.as_ref().unwrap().trust.as_ref().unwrap();
    assert_eq!(ts_trust.status, TrustStatus::Trusted, "{:?}", ts_trust.issues);
    let t = trust(report);
    assert_eq!(t.status, TrustStatus::Trusted, "{:?}", t.issues);
    assert!(t.time_from_timestamp);
    assert_eq!(t.validation_time, signed_at);
    assert!(matches!(t.chain[0].revocation, RevocationStatus::Good { .. }));

    let t = trust(&validate(&without_ts, &context)[0]).clone();
    assert_eq!(t.status, TrustStatus::Failed);
}

#[test]
fn expired_signer_certificate_with_a_signature_timestamp() {
    let w = World::new();
    // Valid from 400 to 35 days ago; signed and timestamped 100 days ago.
    let (key, old) = w.signer(8, 800, -400, -35);
    let signed_at = at(w.now, -100);
    let (tsa, tsa_cert) = w.tsa(7, 700, -500, 900, signed_at, true);
    let with_ts = sign(&contract(), &w.cms(&key, &old).with_timestamp(tsa));
    let without_ts = sign(&contract(), &w.cms(&key, &old));

    // Revocation data collected after the timestamp (as at B-LT).
    let data = ValidationData::default()
        .with_ocsp_response(w.good(&old, at(w.now, -99)))
        .with_crl(w.root.crl(at(w.now, -99), Some(at(w.now, -69)), &[]))
        .with_ocsp_response(w.good(&tsa_cert, at(w.now, -1)))
        .with_crl(w.root_crl(at(w.now, -1)));
    let context = w.context().with_validation_data(data);

    let t = trust(&validate(&with_ts, &context)[0]).clone();
    assert_eq!(t.status, TrustStatus::Trusted, "{:?}", t.issues);
    assert_eq!(t.validation_time, signed_at);

    let t = trust(&validate(&without_ts, &context)[0]).clone();
    assert_eq!(t.status, TrustStatus::Indeterminate);
    assert!(has_issue(&t, |i| matches!(i, TrustIssue::OutsideValidity { .. })));
}

#[test]
fn document_timestamp_extends_an_expired_timestamp_authority() {
    let w = World::new();
    let (key, old) = w.signer(8, 800, -400, -35);
    // TSA 1 expired 30 days ago; it timestamped the signature 100 days ago.
    let (tsa1, tsa1_cert) = w.tsa(7, 700, -500, -30, at(w.now, -100), true);
    // TSA 2, still valid, timestamped the document 50 days ago (B-LTA).
    let (tsa2, tsa2_cert) = w.tsa(9, 900, -500, 900, at(w.now, -50), true);

    let b_t = sign(&contract(), &w.cms(&key, &old).with_timestamp(tsa1));
    let dss = ValidationData::default()
        .with_ocsp_response(w.good(&old, at(w.now, -99)))
        .with_ocsp_response(w.good(&tsa1_cert, at(w.now, -51)))
        .with_crl(w.root.crl(at(w.now, -99), Some(at(w.now, -69)), &[]))
        .with_crl(w.root.crl(at(w.now, -51), Some(at(w.now, -21)), &[]));
    let lt = pades::add_validation_data(&Document::parse(&b_t).unwrap(), &dss, false).unwrap();
    let lta = pades::timestamp_document(
        &Document::parse(&lt).unwrap(),
        &tsa2,
        DigestAlgorithm::Sha256,
        &SignOptions::default(),
    )
    .unwrap();
    // The newest timestamp is checked now, with fresh data from the caller.
    let context = w.context().with_validation_data(w.fresh_data(&[&tsa2_cert]));

    let reports = validate(&lta, &context);
    assert_eq!(reports.len(), 2);
    let (signature, doc_ts) = (&reports[0], &reports[1]);
    let t = trust(doc_ts);
    assert_eq!(t.status, TrustStatus::Trusted, "document timestamp: {:?}", t.issues);
    assert!(!t.time_from_timestamp);
    let ts = signature.timestamp.as_ref().unwrap().trust.as_ref().unwrap();
    assert_eq!(ts.status, TrustStatus::Trusted, "signature timestamp: {:?}", ts.issues);
    assert!(ts.time_from_timestamp);
    assert_eq!(ts.validation_time, at(w.now, -50));
    let t = trust(signature);
    assert_eq!(t.status, TrustStatus::Trusted, "signature: {:?}", t.issues);
    assert_eq!(t.validation_time, at(w.now, -100));

    // Without the document timestamp, TSA 1 is checked now: expired, so the
    // signature falls back to now too, where its certificate has expired.
    let t = trust(&validate(&lt, &context)[0]).clone();
    assert_eq!(t.status, TrustStatus::Indeterminate);
    assert!(!t.time_from_timestamp);
}

#[test]
fn timestamp_authority_needs_a_critical_time_stamping_usage() {
    let w = World::new();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let (tsa, _) = w.tsa(7, 700, -100, 900, at(w.now, -1), false);
    let signed = sign(&contract(), &w.cms(&key, &alice).with_timestamp(tsa));
    let context = w.context().with_revocation_checking(RevocationChecking::Off);
    let report = &validate(&signed, &context)[0];
    let ts = report.timestamp.as_ref().unwrap().trust.as_ref().unwrap();
    assert_eq!(ts.status, TrustStatus::Indeterminate);
    assert!(has_issue(
        ts,
        |i| matches!(i, TrustIssue::ChainConstraints { detail, .. } if detail.contains("critical"))
    ));
    // The untrusted timestamp proves nothing: the signature is checked now.
    let t = trust(report);
    assert_eq!(t.status, TrustStatus::Trusted);
    assert!(!t.time_from_timestamp);
    assert_eq!(t.validation_time, w.now);
}

// ------------------------------------------------------------- external validation

/// With `PDFRS_TRUST_OUT=<dir>`, writes B-LT / B-LTA samples whose DSS holds
/// the revocation data, the test root (`root.pem`) and pdfrs' verdicts
/// (`pdfrs.txt`), for comparison with another validator (pyHanko).
#[test]
fn write_samples_for_external_validation() {
    let Some(dir) = std::env::var_os("PDFRS_TRUST_OUT") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let w = World::new();
    let root_pem = der::pem::encode_string("CERTIFICATE", der::pem::LineEnding::LF, w.root.cert.der()).unwrap();
    std::fs::write(dir.join("root.pem"), root_pem).unwrap();
    let (key, alice) = w.signer(3, 100, -30, 365);
    let (old_key, old) = w.signer(8, 800, -400, -35);
    let (tsa, tsa_cert) = w.tsa(7, 700, -100, 900, at(w.now, -10), true);
    let b_t = sign(&contract(), &w.cms(&key, &alice).with_timestamp(tsa));
    let with_dss = |pdf: &[u8], data: ValidationData| {
        pades::add_validation_data(&Document::parse(pdf).unwrap(), &data, false).unwrap()
    };
    let fresh_tsa = |data: ValidationData| {
        data.with_ocsp_response(w.good(&tsa_cert, at(w.now, -1)))
            .with_crl(w.root_crl(at(w.now, -1)))
    };
    let mut samples: Vec<(&str, Vec<u8>)> = Vec::new();
    samples.push((
        "lt_good.pdf",
        with_dss(
            &b_t,
            fresh_tsa(ValidationData::default().with_ocsp_response(w.good(&alice, at(w.now, -1)))),
        ),
    ));
    samples.push((
        "lt_ca_signed_ocsp.pdf",
        with_dss(
            &b_t,
            fresh_tsa(ValidationData::default().with_ocsp_response(w.ica.ocsp(
                None,
                &alice,
                CertStatus::good(),
                at(w.now, -1),
                Some(at(w.now, 6)),
            ))),
        ),
    ));
    for (name, revoked) in [("lt_revoked_before_ts.pdf", -20), ("lt_revoked_after_ts.pdf", -5)] {
        let crl = w
            .ica
            .crl(at(w.now, -1), Some(at(w.now, 6)), &[(100, at(w.now, revoked), None)]);
        samples.push((name, with_dss(&b_t, fresh_tsa(ValidationData::default().with_crl(crl)))));
    }
    let (old_tsa, old_tsa_cert) = w.tsa(10, 1000, -500, 900, at(w.now, -100), true);
    let expired_t = sign(&contract(), &w.cms(&old_key, &old).with_timestamp(old_tsa));
    samples.push((
        "lt_expired_signer.pdf",
        with_dss(
            &expired_t,
            ValidationData::default()
                .with_ocsp_response(w.good(&old, at(w.now, -99)))
                .with_crl(w.root.crl(at(w.now, -99), Some(at(w.now, -69)), &[]))
                .with_ocsp_response(w.good(&old_tsa_cert, at(w.now, -1)))
                .with_crl(w.root_crl(at(w.now, -1))),
        ),
    ));
    // B-LTA over an expired signature timestamp authority.
    let (tsa1, tsa1_cert) = w.tsa(11, 1100, -500, -30, at(w.now, -100), true);
    let (tsa2, tsa2_cert) = w.tsa(12, 1200, -500, 900, at(w.now, -50), true);
    let b_t = sign(&contract(), &w.cms(&old_key, &old).with_timestamp(tsa1));
    let lt = with_dss(
        &b_t,
        ValidationData::default()
            .with_ocsp_response(w.good(&old, at(w.now, -99)))
            .with_ocsp_response(w.good(&tsa1_cert, at(w.now, -51)))
            .with_crl(w.root.crl(at(w.now, -99), Some(at(w.now, -69)), &[]))
            .with_crl(w.root.crl(at(w.now, -51), Some(at(w.now, -21)), &[])),
    );
    let lta = pades::timestamp_document(
        &Document::parse(&lt).unwrap(),
        &tsa2,
        DigestAlgorithm::Sha256,
        &SignOptions::default(),
    )
    .unwrap();
    // pyHanko (and Acrobat) expect the newest timestamp's validation data in
    // a final DSS update.
    let lta = with_dss(&lta, w.fresh_data(&[&tsa2_cert]));
    samples.push(("lta_expired_tsa.pdf", lta));

    let mut verdicts = String::new();
    let context = ValidationContext::new().with_trust_root(w.root.cert.clone());
    for (name, pdf) in &samples {
        std::fs::write(dir.join(name), pdf).unwrap();
        for (sig, report) in Document::parse(pdf).unwrap().validate_signatures(&context).unwrap() {
            let t = trust(&report);
            verdicts.push_str(&format!(
                "{name:26} {:12} intact={} trust={:?} at_timestamp={} issues={:?}\n",
                sig.field_name,
                report.is_intact(),
                t.status,
                t.time_from_timestamp,
                t.issues.iter().map(ToString::to_string).collect::<Vec<_>>()
            ));
        }
    }
    std::fs::write(dir.join("pdfrs.txt"), verdicts).unwrap();
}
