//! Cryptographic signing (feature `pades`): CMS/PAdES signatures at every
//! baseline level, verification, timestamps, LTV, appearances and
//! certification. Uses a deterministic test PKI built here.

mod common;

use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::*;
use const_oid::{AssociatedOid, ObjectIdentifier};
use der::{Encode, EncodeValue, Length, Writer};
use p256::pkcs8::EncodePrivateKey;
use pdfrs::sign::pades::{
    self, Certificate, CmsSigner, DigestAlgorithm, KeyAlgorithm, LocalTimestampAuthority, PrivateKey, RawSigner,
    ValidationData,
};
use pdfrs::sign::{Appearance, Coverage, DocMdpPermissions, JpegImage, SignOptions};
use pdfrs::{Document, Error, Object, Rect};
use spki::SubjectPublicKeyInfoOwned;
use x509_cert::builder::{Builder, CertificateBuilder, Profile};
use x509_cert::ext::pkix::ExtendedKeyUsage;
use x509_cert::ext::{AsExtension, Extension};
use x509_cert::name::Name;
use x509_cert::serial_number::SerialNumber;
use x509_cert::time::Validity;

// ------------------------------------------------------------- test PKI

fn p256_key(seed: u8) -> p256::ecdsa::SigningKey {
    p256::ecdsa::SigningKey::from_bytes(&[seed; 32].into()).unwrap()
}

/// `extendedKeyUsage = timeStamping`, marked critical as RFC 3161 requires.
struct TsaUsage(ExtendedKeyUsage);

impl AssociatedOid for TsaUsage {
    const OID: ObjectIdentifier = ExtendedKeyUsage::OID;
}

impl EncodeValue for TsaUsage {
    fn value_len(&self) -> der::Result<Length> {
        self.0.value_len()
    }
    fn encode_value(&self, w: &mut impl Writer) -> der::Result<()> {
        self.0.encode_value(w)
    }
}

impl der::Tagged for TsaUsage {
    fn tag(&self) -> der::Tag {
        self.0.tag()
    }
}

impl AsExtension for TsaUsage {
    fn critical(&self, _: &Name, _: &[Extension]) -> bool {
        true
    }
}

struct Pki {
    root: Certificate,
    root_key: p256::ecdsa::SigningKey,
}

impl Pki {
    fn new() -> Pki {
        let root_key = p256_key(1);
        let spki = SubjectPublicKeyInfoOwned::from_key(*root_key.verifying_key()).unwrap();
        let builder = CertificateBuilder::new(
            Profile::Root,
            SerialNumber::from(1u32),
            Validity::from_now(Duration::from_secs(10 * 365 * 86_400)).unwrap(),
            Name::from_str("CN=pdfrs Test Root,O=pdfrs").unwrap(),
            spki,
            &root_key,
        )
        .unwrap();
        let cert = builder.build::<p256::ecdsa::DerSignature>().unwrap();
        Pki {
            root: Certificate::from_der(&cert.to_der().unwrap()).unwrap(),
            root_key,
        }
    }

    /// Issues a leaf certificate for `spki`.
    fn issue(&self, serial: u32, subject: &str, spki: SubjectPublicKeyInfoOwned, tsa: bool) -> Certificate {
        let issuer = Name::from_str("CN=pdfrs Test Root,O=pdfrs").unwrap();
        let mut builder = CertificateBuilder::new(
            Profile::Leaf {
                issuer,
                enable_key_agreement: false,
                enable_key_encipherment: false,
            },
            SerialNumber::from(serial),
            Validity::from_now(Duration::from_secs(365 * 86_400)).unwrap(),
            Name::from_str(subject).unwrap(),
            spki,
            &self.root_key,
        )
        .unwrap();
        if tsa {
            let ts = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.8");
            builder.add_extension(&TsaUsage(ExtendedKeyUsage(vec![ts]))).unwrap();
        }
        let cert = builder.build::<p256::ecdsa::DerSignature>().unwrap();
        Certificate::from_der(&cert.to_der().unwrap()).unwrap()
    }

    fn p256_signer(&self, seed: u8, serial: u32, subject: &str) -> (PrivateKey, Vec<Certificate>) {
        let key = p256_key(seed);
        let spki = SubjectPublicKeyInfoOwned::from_key(*key.verifying_key()).unwrap();
        let cert = self.issue(serial, subject, spki, false);
        let der = key.to_pkcs8_der().unwrap();
        (
            PrivateKey::from_pkcs8_der(der.as_bytes()).unwrap(),
            vec![cert, self.root.clone()],
        )
    }

    fn tsa(&self, clock: SystemTime) -> LocalTimestampAuthority {
        let key = p256_key(9);
        let spki = SubjectPublicKeyInfoOwned::from_key(*key.verifying_key()).unwrap();
        let cert = self.issue(90, "CN=pdfrs Test TSA,O=pdfrs", spki, true);
        let der = key.to_pkcs8_der().unwrap();
        let key = PrivateKey::from_pkcs8_der(der.as_bytes()).unwrap();
        LocalTimestampAuthority::new(key, vec![cert, self.root.clone()], "1.3.6.1.4.1.99999.1")
            .unwrap()
            .with_clock(move || clock)
    }
}

fn fixed_time() -> SystemTime {
    // Whole seconds: GeneralizedTime in tokens has no fractions.
    UNIX_EPOCH + Duration::from_secs(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs())
}

fn options() -> SignOptions {
    SignOptions::default().with_reason("Test").with_signer_name("Alice")
}

fn contract() -> Vec<u8> {
    text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]).build()
}

// ------------------------------------------------------------- B-B

#[test]
fn pades_b_b_signature_verifies() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice,O=pdfrs");
    let signer = CmsSigner::new(key, chain.clone()).unwrap();
    for base in [
        contract(),
        text_document(&["BT /F1 12 Tf 72 720 Td (x) Tj ET"]).build_compressed(),
    ] {
        let signed = pades::sign(&Document::parse(&base).unwrap(), &options(), &signer).unwrap();
        let doc = Document::parse(&signed).unwrap();
        let results = doc.verify_signatures().unwrap();
        assert_eq!(results.len(), 1);
        let (info, report) = &results[0];
        assert_eq!(info.sub_filter.as_deref(), Some("ETSI.CAdES.detached"));
        assert!(report.is_intact(), "{report:?}");
        assert!(report.digest_matches && report.signature_valid);
        assert_eq!(report.coverage, Coverage::WholeDocument);
        assert_eq!(report.signer.as_ref().unwrap().subject(), chain[0].subject());
        assert_eq!(report.certificates.len(), 2);
        assert!(
            report.claimed_signing_time.is_none(),
            "PAdES has no signing-time attribute"
        );
        assert!(report.timestamp.is_none());
        assert_eq!(
            doc.extract_text().unwrap(),
            Document::parse(&base).unwrap().extract_text().unwrap()
        );
    }
}

#[test]
fn pkcs7_profile_and_other_digests() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(3, 11, "CN=Bob");
    for digest in [
        DigestAlgorithm::Sha256,
        DigestAlgorithm::Sha384,
        DigestAlgorithm::Sha512,
    ] {
        let (key, chain) = (
            PrivateKey::from_pkcs8_der(p256_key(3).to_pkcs8_der().unwrap().as_bytes()).unwrap(),
            chain.clone(),
        );
        let signer = CmsSigner::new(key, chain).unwrap().pades(false).with_digest(digest);
        let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();
        let doc = Document::parse(&signed).unwrap();
        let (info, report) = doc.verify_signatures().unwrap().remove(0);
        assert_eq!(info.sub_filter.as_deref(), Some("adbe.pkcs7.detached"));
        assert!(report.is_intact(), "{digest:?}: {report:?}");
        assert!(report.claimed_signing_time.is_some());
    }
    drop(key);
}

#[test]
fn p384_and_rsa_keys() {
    use rand_chacha::rand_core::SeedableRng;
    let pki = Pki::new();

    let p384 = p384::ecdsa::SigningKey::from_bytes(&[5u8; 48].into()).unwrap();
    let spki = SubjectPublicKeyInfoOwned::from_key(*p384.verifying_key()).unwrap();
    let cert = pki.issue(12, "CN=P384 Signer", spki, false);
    let key = PrivateKey::from_pkcs8_der(p384.to_pkcs8_der().unwrap().as_bytes()).unwrap();
    assert_eq!(key.algorithm(), KeyAlgorithm::EcdsaP384);

    let mut rng = rand_chacha::ChaCha20Rng::seed_from_u64(7);
    let rsa_key = rsa::RsaPrivateKey::new(&mut rng, 2048).unwrap();
    let rsa_spki = SubjectPublicKeyInfoOwned::from_key(rsa_key.to_public_key()).unwrap();
    let rsa_cert = pki.issue(13, "CN=RSA Signer", rsa_spki, false);
    let rsa_der = rsa::pkcs8::EncodePrivateKey::to_pkcs8_der(&rsa_key).unwrap();
    let rsa_key = PrivateKey::from_pkcs8_der(rsa_der.as_bytes()).unwrap();
    assert_eq!(rsa_key.algorithm(), KeyAlgorithm::Rsa);

    for (key, cert, digest) in [
        (key, cert, DigestAlgorithm::Sha512),
        (rsa_key, rsa_cert, DigestAlgorithm::Sha256),
    ] {
        let signer = CmsSigner::new(key, vec![cert]).unwrap().with_digest(digest);
        let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();
        let (_, report) = Document::parse(&signed).unwrap().verify_signatures().unwrap().remove(0);
        assert!(report.is_intact(), "{report:?}");
    }
}

/// Length of the DER element at the start of `bytes` (the signature value,
/// followed by the placeholder's zero padding).
fn der_len(bytes: &[u8]) -> usize {
    match bytes[1] {
        n if n < 0x80 => 2 + n as usize,
        n => {
            let k = (n & 0x7F) as usize;
            2 + k + bytes[2..2 + k].iter().fold(0usize, |acc, &b| acc << 8 | b as usize)
        }
    }
}

/// Bytes reserved for the (only) signature of `signed`, and the length of
/// the signature actually written.
fn reserved_and_used(signed: &[u8]) -> (usize, usize) {
    let doc = Document::parse(signed).unwrap();
    let info = doc.signatures().unwrap().remove(0);
    let gap = (info.byte_range[2] - info.byte_range[1]) as usize;
    ((gap - 2) / 2, der_len(&info.contents))
}

#[test]
fn reserved_space_fits_the_signature() {
    use rand_chacha::rand_core::SeedableRng;
    let pki = Pki::new();
    let (p256, chain) = pki.p256_signer(2, 10, "CN=Alice,O=pdfrs");
    let p256_pkcs7 = PrivateKey::from_pkcs8_der(p256_key(2).to_pkcs8_der().unwrap().as_bytes()).unwrap();
    let p384 = p384::ecdsa::SigningKey::from_bytes(&[5u8; 48].into()).unwrap();
    let p384_cert = pki.issue(
        12,
        "CN=P384",
        SubjectPublicKeyInfoOwned::from_key(*p384.verifying_key()).unwrap(),
        false,
    );
    let p384 = PrivateKey::from_pkcs8_der(p384.to_pkcs8_der().unwrap().as_bytes()).unwrap();
    let rsa_key = rsa::RsaPrivateKey::new(&mut rand_chacha::ChaCha20Rng::seed_from_u64(7), 2048).unwrap();
    let rsa_cert = pki.issue(
        13,
        "CN=RSA",
        SubjectPublicKeyInfoOwned::from_key(rsa_key.to_public_key()).unwrap(),
        false,
    );
    let rsa_key =
        PrivateKey::from_pkcs8_der(rsa::pkcs8::EncodePrivateKey::to_pkcs8_der(&rsa_key).unwrap().as_bytes()).unwrap();
    assert_eq!(rsa_key.max_signature_len(), 256);
    assert_eq!(p256_pkcs7.max_signature_len(), 72);
    assert_eq!(p384.max_signature_len(), 104);

    let signers = [
        CmsSigner::new(p256, chain.clone()).unwrap(),
        CmsSigner::new(p256_pkcs7, chain).unwrap().pades(false),
        CmsSigner::new(p384, vec![p384_cert])
            .unwrap()
            .with_digest(DigestAlgorithm::Sha384),
        CmsSigner::new(rsa_key, vec![rsa_cert]).unwrap(),
    ];
    for signer in &signers {
        let estimate = signer.estimated_size();
        assert_eq!(pdfrs::sign::Signer::estimated_size(signer), Some(estimate));
        let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), signer).unwrap();
        let (reserved, used) = reserved_and_used(&signed);
        assert_eq!(reserved, estimate, "{signer:?}");
        // Exact size plus 32 bytes of slack; ECDSA signatures may also be a
        // few bytes shorter than their maximum.
        assert!(
            used <= reserved && reserved - used <= 40,
            "{signer:?}: {used} of {reserved}"
        );
        assert!(
            Document::parse(&signed).unwrap().verify_signatures().unwrap()[0]
                .1
                .is_intact()
        );

        // The generic entry point sizes the space from the same estimate.
        let options = options().with_sub_filter(signer.sub_filter());
        let signed = pdfrs::sign::sign(&Document::parse(&contract()).unwrap(), &options, signer).unwrap();
        assert_eq!(reserved_and_used(&signed).0, estimate);
    }

    // A timestamp adds a fixed reserve for the token.
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice,O=pdfrs");
    let plain = CmsSigner::new(key, chain).unwrap();
    let base = plain.estimated_size();
    let stamped = plain.with_timestamp(pki.tsa(fixed_time()));
    assert_eq!(stamped.estimated_size(), base + 12 * 1024);
}

#[test]
fn explicit_reserved_size_is_used_as_is() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice");
    let signer = CmsSigner::new(key, chain).unwrap();
    let doc_bytes = contract();
    let doc = Document::parse(&doc_bytes).unwrap();

    let signed = pades::sign(&doc, &options().with_reserved_size(20_000), &signer).unwrap();
    assert_eq!(reserved_and_used(&signed).0, 20_000);
    assert!(matches!(
        pades::sign(&doc, &options().with_reserved_size(64), &signer),
        Err(Error::InvalidInput(_))
    ));

    // Document timestamps reserve 12288 bytes by default, or what is asked.
    let tsa = pki.tsa(fixed_time());
    let stamped = pades::timestamp_document(&doc, &tsa, DigestAlgorithm::Sha256, &SignOptions::default()).unwrap();
    assert_eq!(reserved_and_used(&stamped).0, 12 * 1024);
    let small = SignOptions::default().with_reserved_size(4096);
    let stamped = pades::timestamp_document(&doc, &tsa, DigestAlgorithm::Sha256, &small).unwrap();
    assert_eq!(reserved_and_used(&stamped).0, 4096);
}

#[test]
fn rsa_signatures_match_the_reference_implementation() {
    // PKCS#1 v1.5 is deterministic: pdfrs (signing a hash with the borrowed
    // key) must produce the same bytes as the rsa crate's message signer.
    use rand_chacha::rand_core::SeedableRng;
    use rsa::signature::{SignatureEncoding, Signer};
    let rsa_key = rsa::RsaPrivateKey::new(&mut rand_chacha::ChaCha20Rng::seed_from_u64(11), 2048).unwrap();
    let key =
        PrivateKey::from_pkcs8_der(rsa::pkcs8::EncodePrivateKey::to_pkcs8_der(&rsa_key).unwrap().as_bytes()).unwrap();
    let message = b"signed attributes";
    let expected = [
        (
            DigestAlgorithm::Sha256,
            rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::new(rsa_key.clone())
                .sign(message)
                .to_vec(),
        ),
        (
            DigestAlgorithm::Sha384,
            rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha384>::new(rsa_key.clone())
                .sign(message)
                .to_vec(),
        ),
        (
            DigestAlgorithm::Sha512,
            rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha512>::new(rsa_key)
                .sign(message)
                .to_vec(),
        ),
    ];
    for (digest, reference) in expected {
        assert_eq!(key.sign_raw(message, digest).unwrap(), reference, "{digest:?}");
    }
}

#[test]
fn pem_loading() {
    let pki = Pki::new();
    let key = p256_key(4);
    let pem = key.to_pkcs8_pem(p256::pkcs8::LineEnding::LF).unwrap();
    let loaded = PrivateKey::from_pkcs8_pem(&pem).unwrap();
    assert_eq!(loaded.algorithm(), KeyAlgorithm::EcdsaP256);
    let (_, chain) = pki.p256_signer(4, 14, "CN=Pem");
    let pem_chain: String = chain
        .iter()
        .map(|c| der::pem::encode_string("CERTIFICATE", der::pem::LineEnding::LF, c.der()).unwrap())
        .collect();
    let parsed = Certificate::from_pem(&pem_chain).unwrap();
    assert_eq!(parsed, chain);
    assert!(parsed[0].subject().contains("CN=Pem"));
    assert!(parsed[0].issuer().contains("pdfrs Test Root"));
    assert!(PrivateKey::from_pkcs8_pem("-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----").is_err());
    assert!(Certificate::from_pem("no certificates here").is_err());
}

// ------------------------------------------------------------- tampering

#[test]
fn modified_content_is_detected() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice");
    let signer = CmsSigner::new(key, chain).unwrap();
    let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();

    // Change one signed byte (in the page content) without touching offsets.
    let at = find_bytes(&signed, b"Contract text").unwrap();
    let mut forged = signed.clone();
    forged[at] = b'K';
    let (_, report) = Document::parse(&forged).unwrap().verify_signatures().unwrap().remove(0);
    assert!(!report.digest_matches);
    assert!(!report.is_intact());
    assert!(!report.problems.is_empty());
}

#[test]
fn wrong_key_for_certificate_is_detected() {
    let pki = Pki::new();
    let (_, chain) = pki.p256_signer(2, 10, "CN=Alice");
    let other = PrivateKey::from_pkcs8_der(p256_key(77).to_pkcs8_der().unwrap().as_bytes()).unwrap();
    let signer = CmsSigner::new(other, chain).unwrap();
    let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();
    let (_, report) = Document::parse(&signed).unwrap().verify_signatures().unwrap().remove(0);
    assert!(report.digest_matches);
    assert!(!report.signature_valid);
    assert!(!report.is_intact());
}

#[test]
fn garbage_signature_values_do_not_panic() {
    let base = contract();
    let doc = Document::parse(&base).unwrap();
    for value in [
        vec![],
        vec![0x30, 0x03, 0x02, 0x01],
        b"not der at all".to_vec(),
        vec![0x30; 64],
    ] {
        let signer = move |_: &pdfrs::sign::SignedData<'_>| Ok(value.clone());
        let signed = pdfrs::sign::sign(&doc, &SignOptions::default().with_reserved_size(128), &signer).unwrap();
        let doc = Document::parse(&signed).unwrap();
        for sig in doc.signatures().unwrap() {
            if let Ok(report) = pades::verify(doc.data(), &sig) {
                assert!(!report.is_intact());
            }
        }
    }
}

// ------------------------------------------------------------- B-T, B-LT, B-LTA

#[test]
fn pades_b_t_signature_timestamp() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice");
    let clock = fixed_time();
    let signer = CmsSigner::new(key, chain).unwrap().with_timestamp(pki.tsa(clock));
    let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();
    let (_, report) = Document::parse(&signed).unwrap().verify_signatures().unwrap().remove(0);
    assert!(report.is_intact(), "{report:?}");
    let ts = report.timestamp.expect("signature timestamp");
    assert!(ts.valid);
    assert_eq!(ts.time, clock);
    assert!(ts.authority.unwrap().subject().contains("pdfrs Test TSA"));
}

#[test]
fn pades_b_lt_and_b_lta() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice");
    let clock = fixed_time();
    let signer = CmsSigner::new(key, chain).unwrap().with_timestamp(pki.tsa(clock));
    let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();

    // B-LT: certificates from the signatures plus (opaque) revocation data.
    let doc = Document::parse(&signed).unwrap();
    let data = ValidationData::from_signatures(&doc)
        .unwrap()
        .with_ocsp_response(b"fake OCSP response".to_vec())
        .with_crl(b"fake CRL".to_vec());
    assert!(data.certificates.len() >= 3, "signer, root and TSA");
    let lt = pades::add_validation_data(&doc, &data, true).unwrap();
    assert!(lt.starts_with(&signed));
    let doc = Document::parse(&lt).unwrap();
    let dss = doc.resolve_dict(doc.catalog().unwrap().get("DSS").unwrap()).unwrap();
    let len = |k: &str| doc.deref(dss.get(k).unwrap()).unwrap().as_array().unwrap().len();
    let unique_certs = {
        let mut c = data.certificates.clone();
        c.sort();
        c.dedup();
        c.len()
    };
    assert_eq!((len("Certs"), len("OCSPs"), len("CRLs")), (unique_certs, 1, 1));
    let vri = doc.resolve_dict(dss.get("VRI").unwrap()).unwrap();
    assert_eq!(vri.len(), 1);
    assert!(doc.catalog().unwrap().contains_key("Extensions"));

    // Adding the same data again does not duplicate it.
    let again = pades::add_validation_data(&doc, &data, false).unwrap();
    let doc2 = Document::parse(&again).unwrap();
    let dss2 = doc2.resolve_dict(doc2.catalog().unwrap().get("DSS").unwrap()).unwrap();
    assert_eq!(
        doc2.deref(dss2.get("Certs").unwrap())
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        unique_certs
    );

    // B-LTA: a document timestamp over everything.
    let lta =
        pades::timestamp_document(&doc, &pki.tsa(clock), DigestAlgorithm::Sha256, &SignOptions::default()).unwrap();
    let doc = Document::parse(&lta).unwrap();
    let results = doc.verify_signatures().unwrap();
    assert_eq!(results.len(), 2);
    let (sig, sig_report) = &results[0];
    let (ts, ts_report) = &results[1];
    assert_eq!(sig.sub_filter.as_deref(), Some("ETSI.CAdES.detached"));
    assert_eq!(sig_report.coverage, Coverage::Revision { end: signed.len() });
    assert!(sig_report.is_intact(), "{sig_report:?}");
    assert_eq!(ts.sub_filter.as_deref(), Some("ETSI.RFC3161"));
    assert_eq!(ts_report.coverage, Coverage::WholeDocument);
    assert!(ts_report.is_intact(), "{ts_report:?}");
    assert_eq!(ts_report.timestamp.as_ref().unwrap().time, clock);
}

#[test]
fn rejected_timestamp_is_an_error() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice");
    // A TSA answering with status 2 (rejection) and no token.
    let rejecting = |_: &[u8]| Ok(vec![0x30, 0x05, 0x30, 0x03, 0x02, 0x01, 0x02]);
    let signer = CmsSigner::new(key, chain).unwrap().with_timestamp(rejecting);
    let err = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap_err();
    assert!(matches!(err, Error::Crypto(_)), "{err:?}");
}

// ------------------------------------------------------------- appearance, certification

fn tiny_jpeg() -> Vec<u8> {
    let mut d = vec![
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 8, 0x00, 0x20, 0x00, 0x40, 1, 1, 0x11, 0,
    ];
    d.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
    d
}

#[test]
fn visible_appearance_with_text_and_image() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice");
    let signer = CmsSigner::new(key, chain).unwrap();
    let image = JpegImage::from_bytes(tiny_jpeg()).unwrap();
    assert_eq!((image.width(), image.height()), (64, 32));
    let options = options()
        .with_location("Torino")
        .with_rect(Rect::new(300.0, 50.0, 550.0, 110.0))
        .with_appearance(Appearance::default().with_image(image));
    let base = contract();
    let signed = pades::sign(&Document::parse(&base).unwrap(), &options, &signer).unwrap();
    let doc = Document::parse(&signed).unwrap();
    assert!(doc.verify_signatures().unwrap()[0].1.is_intact());

    let annots = doc.deref(doc.page(0).unwrap().dict().get("Annots").unwrap()).unwrap();
    let widget = doc.resolve_dict(&annots.as_array().unwrap()[0]).unwrap();
    let ap = doc.resolve_dict(widget.get("AP").unwrap()).unwrap();
    let Object::Stream(stream) = doc.deref(ap.get("N").unwrap()).unwrap() else {
        panic!("AP /N is a stream")
    };
    let content = String::from_utf8_lossy(&doc.decode_stream(&stream).unwrap()).into_owned();
    assert!(content.contains("/Im1 Do"), "{content}");
    assert!(content.contains("(Digitally signed by Alice) Tj"), "{content}");
    assert!(content.contains("(Location: Torino) Tj"), "{content}");
    // The appearance lives in an annotation: page text is unchanged.
    assert_eq!(
        doc.extract_text().unwrap(),
        Document::parse(&base).unwrap().extract_text().unwrap()
    );
}

#[test]
fn one_signature_with_several_widgets_verifies() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Alice");
    let signer = CmsSigner::new(key, chain).unwrap();
    let r = Rect::new(300.0, 50.0, 550.0, 110.0);
    let options = options()
        .with_rect(r)
        .with_appearance(Appearance::default().with_image(JpegImage::from_bytes(tiny_jpeg()).unwrap()))
        .with_additional_widget(0, Rect::new(300.0, 150.0, 550.0, 210.0))
        .with_additional_widget(0, Rect::new(50.0, 50.0, 200.0, 90.0));
    let base = contract();
    let signed = pades::sign(&Document::parse(&base).unwrap(), &options, &signer).unwrap();
    let doc = Document::parse(&signed).unwrap();
    let results = doc.verify_signatures().unwrap();
    assert_eq!(results.len(), 1, "one field, one signature");
    assert!(results[0].1.is_intact(), "{:?}", results[0].1);
    let annots = doc.deref(doc.page(0).unwrap().dict().get("Annots").unwrap()).unwrap();
    assert_eq!(annots.as_array().unwrap().len(), 3);
}

/// Three signatures (two signers, SHA-256 and SHA-384) with fixed times and
/// field names: deterministic, so outputs can be compared byte for byte.
fn many_signatures(pki: &Pki) -> (CmsSigner, CmsSigner, Vec<SignOptions>) {
    let (a_key, a_chain) = pki.p256_signer(2, 10, "CN=Alice");
    let (b_key, b_chain) = pki.p256_signer(4, 14, "CN=Bob");
    let alice = CmsSigner::new(a_key, a_chain).unwrap();
    let bob = CmsSigner::new(b_key, b_chain)
        .unwrap()
        .with_digest(DigestAlgorithm::Sha384);
    let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let opts = ["A1", "B1", "A2"]
        .map(|n| options().with_field_name(n).with_signing_time(at))
        .to_vec();
    (alice, bob, opts)
}

#[test]
fn sign_many_matches_repeated_signing() {
    let pki = Pki::new();
    let (alice, bob, opts) = many_signatures(&pki);
    for base in [
        contract(),
        text_document(&["BT /F1 12 Tf 72 720 Td (x) Tj ET"]).build_compressed(),
    ] {
        let doc = Document::parse(&base).unwrap();
        let many = pades::sign_many(
            &doc,
            &[
                (opts[0].clone(), &alice),
                (opts[1].clone(), &bob),
                (opts[2].clone(), &alice),
            ],
        )
        .unwrap();

        // The same three signatures, one call (and one full hash) each.
        let one = pades::sign(&doc, &opts[0], &alice).unwrap();
        let two = pades::sign(&Document::parse(&one).unwrap(), &opts[1], &bob).unwrap();
        let three = pades::sign(&Document::parse(&two).unwrap(), &opts[2], &alice).unwrap();
        assert!(
            many == three,
            "sign_many must equal repeated sign (lengths {} / {})",
            many.len(),
            three.len()
        );

        let doc = Document::parse(&many).unwrap();
        let results = doc.verify_signatures().unwrap();
        let names: Vec<&str> = results.iter().map(|(i, _)| i.field_name.as_str()).collect();
        assert_eq!(names, ["A1", "B1", "A2"]);
        for (info, report) in &results {
            assert!(report.is_intact(), "{}: {report:?}", info.field_name);
        }
        assert_eq!(results[0].1.coverage, Coverage::Revision { end: one.len() });
        assert_eq!(results[1].1.coverage, Coverage::Revision { end: two.len() });
        assert_eq!(results[2].1.coverage, Coverage::WholeDocument);
    }
}

#[test]
fn sign_many_needs_at_least_one_signature() {
    let doc_bytes = contract();
    let doc = Document::parse(&doc_bytes).unwrap();
    assert!(matches!(pades::sign_many(&doc, &[]), Err(Error::InvalidInput(_))));
    // An error in a later signature is reported (here: a duplicate field name).
    let pki = Pki::new();
    let (alice, _, opts) = many_signatures(&pki);
    let err = pades::sign_many(&doc, &[(opts[0].clone(), &alice), (opts[0].clone(), &alice)]).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
}

#[test]
fn certification_signature() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Author");
    let signer = CmsSigner::new(key, chain).unwrap();
    let options = options().with_certification(DocMdpPermissions::FillFormsAndSign);
    let certified = pades::sign(&Document::parse(&contract()).unwrap(), &options, &signer).unwrap();
    let doc = Document::parse(&certified).unwrap();
    assert!(doc.verify_signatures().unwrap()[0].1.is_intact());

    let perms = doc.resolve_dict(doc.catalog().unwrap().get("Perms").unwrap()).unwrap();
    let sig = doc.resolve_dict(perms.get("DocMDP").unwrap()).unwrap();
    let reference = doc.deref(sig.get("Reference").unwrap()).unwrap();
    let sigref = reference.as_array().unwrap()[0].as_dict().unwrap().clone();
    assert_eq!(sigref.get_name("TransformMethod"), Some(&b"DocMDP"[..]));
    let params = sigref.get("TransformParams").unwrap().as_dict().unwrap();
    assert_eq!(params.get_i64("P"), Some(2));

    // An approval signature can follow (P = 2 allows signing)...
    let approved = pades::sign(&doc, &SignOptions::default(), &signer).unwrap();
    assert_eq!(
        Document::parse(&approved).unwrap().verify_signatures().unwrap().len(),
        2
    );
    // ...but a second certification cannot.
    let err = pades::sign(&doc, &options, &signer).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)));
}

/// An author's form: three empty signature fields; signing "Author" locks
/// "Reviewer" (FieldMDP).
fn prepared_form() -> Vec<u8> {
    document_with_empty_signature_fields(
        &[
            (
                "Author",
                [50.0, 50.0, 250.0, 110.0],
                "/Lock << /Type /SigFieldLock /Action /Include /Fields [(Reviewer)] >>",
            ),
            ("Reviewer", [50.0, 150.0, 250.0, 210.0], ""),
            ("Approver", [300.0, 50.0, 550.0, 110.0], ""),
        ],
        false,
    )
}

/// Certifies the prepared form in "Author", then approves in "Approver".
fn sign_prepared_form(author: &CmsSigner, approver: &CmsSigner) -> (Vec<u8>, Vec<u8>) {
    let look = Appearance::default();
    let certify = options()
        .with_create_field(false)
        .with_field_name("Author")
        .with_appearance(look.clone())
        .with_certification(DocMdpPermissions::FillFormsAndSign);
    let certified = pades::sign(&Document::parse(&prepared_form()).unwrap(), &certify, author).unwrap();
    let approve = options()
        .with_create_field(false)
        .with_field_name("Approver")
        .with_appearance(look);
    let approved = pades::sign(&Document::parse(&certified).unwrap(), &approve, approver).unwrap();
    (certified, approved)
}

#[test]
fn existing_fields_are_certified_and_approved() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Author");
    let author = CmsSigner::new(key, chain).unwrap();
    let (key, chain) = pki.p256_signer(4, 14, "CN=Approver");
    let approver = CmsSigner::new(key, chain).unwrap();
    let (certified, approved) = sign_prepared_form(&author, &approver);

    let doc = Document::parse(&approved).unwrap();
    let results = doc.verify_signatures().unwrap();
    let names: Vec<&str> = results.iter().map(|(s, _)| s.field_name.as_str()).collect();
    assert_eq!(names, ["Author", "Approver"]);
    assert!(results.iter().all(|(_, r)| r.is_intact()));
    assert_eq!(results[0].0.certification, Some(DocMdpPermissions::FillFormsAndSign));
    assert_eq!(results[0].0.coverage, Coverage::Revision { end: certified.len() });
    assert_eq!(doc.signatures().unwrap().len(), 3, "no field added");

    // "Reviewer" is locked by the author's signature.
    let reviewer = options().with_create_field(false).with_field_name("Reviewer");
    let err = pades::sign(&doc, &reviewer, &approver).unwrap_err();
    assert!(matches!(err, Error::NotPermitted(_)), "{err:?}");
    // sign_many fills existing fields too, and stops at the locked one.
    let fresh = prepared_form();
    let fresh = Document::parse(&fresh).unwrap();
    let author_field = options().with_create_field(false).with_field_name("Author");
    let ok = pades::sign_many(&fresh, &[(author_field.clone(), &author)]).unwrap();
    assert_eq!(Document::parse(&ok).unwrap().verify_signatures().unwrap().len(), 1);
    let err = pades::sign_many(&fresh, &[(author_field, &author), (reviewer, &approver)]).unwrap_err();
    assert!(matches!(err, Error::NotPermitted(_)), "{err:?}");
}

#[test]
fn certification_without_changes_allows_only_timestamps_and_validation_data() {
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Author");
    let signer = CmsSigner::new(key, chain).unwrap();
    let base = contract();
    let doc = Document::parse(&base).unwrap();
    let certify = options().with_certification(DocMdpPermissions::NoChanges);

    // sign_many stops at the first signature the certification forbids.
    let err = pades::sign_many(&doc, &[(certify.clone(), &signer), (options(), &signer)]).unwrap_err();
    assert!(matches!(err, Error::NotPermitted(_)), "{err:?}");

    let certified = pades::sign(&doc, &certify, &signer).unwrap();
    let doc = Document::parse(&certified).unwrap();
    assert_eq!(doc.docmdp_permissions().unwrap(), Some(DocMdpPermissions::NoChanges));
    for result in [
        pades::sign(&doc, &options(), &signer),
        pades::sign_appended(&doc, &options(), &signer),
    ] {
        assert!(matches!(result, Err(Error::NotPermitted(_))), "{result:?}");
    }

    // B-LT and B-LTA remain possible.
    let data = ValidationData::from_signatures(&doc).unwrap();
    let lt = pades::add_validation_data(&doc, &data, true).unwrap();
    let lta = pades::timestamp_document(
        &Document::parse(&lt).unwrap(),
        &pki.tsa(fixed_time()),
        DigestAlgorithm::Sha256,
        &SignOptions::default(),
    )
    .unwrap();
    let doc = Document::parse(&lta).unwrap();
    let results = doc.verify_signatures().unwrap();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|(_, report)| report.is_intact()));
    assert_eq!(results[0].0.certification, Some(DocMdpPermissions::NoChanges));
}

// ------------------------------------------------------------- external validation

/// With `PDFRS_PADES_OUT=<dir>`, writes signed samples and the test root
/// certificate for validation by external tools (e.g. pyHanko). Does
/// nothing otherwise.
#[test]
fn write_samples_for_external_validation() {
    let Some(dir) = std::env::var_os("PDFRS_PADES_OUT") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pki = Pki::new();
    let root_pem = der::pem::encode_string("CERTIFICATE", der::pem::LineEnding::LF, pki.root.der()).unwrap();
    std::fs::write(dir.join("root.pem"), root_pem).unwrap();
    let clock = fixed_time();
    let base = contract();
    let doc = Document::parse(&base).unwrap();
    let signer = |ts: bool| {
        let (key, chain) = pki.p256_signer(2, 10, "CN=Alice,O=pdfrs");
        let s = CmsSigner::new(key, chain).unwrap();
        if ts { s.with_timestamp(pki.tsa(clock)) } else { s }
    };

    let b_b = pades::sign(&doc, &options(), &signer(false)).unwrap();
    std::fs::write(dir.join("b_b.pdf"), &b_b).unwrap();
    let b_t = pades::sign(&doc, &options(), &signer(true)).unwrap();
    std::fs::write(dir.join("b_t.pdf"), &b_t).unwrap();
    let pkcs7 = pades::sign(&doc, &options(), &signer(false).pades(false)).unwrap();
    std::fs::write(dir.join("pkcs7.pdf"), &pkcs7).unwrap();

    let t_doc = Document::parse(&b_t).unwrap();
    let data = ValidationData::from_signatures(&t_doc).unwrap();
    let lt = pades::add_validation_data(&t_doc, &data, true).unwrap();
    std::fs::write(dir.join("b_lt.pdf"), &lt).unwrap();
    let lta = pades::timestamp_document(
        &Document::parse(&lt).unwrap(),
        &pki.tsa(clock),
        DigestAlgorithm::Sha256,
        &SignOptions::default(),
    )
    .unwrap();
    std::fs::write(dir.join("b_lta.pdf"), &lta).unwrap();

    let certified = pades::sign(
        &doc,
        &options().with_certification(DocMdpPermissions::FillFormsAndSign),
        &signer(false),
    )
    .unwrap();
    std::fs::write(dir.join("certified.pdf"), &certified).unwrap();
    // P = 2, then an approval signature with two appearances: permitted.
    let approval = options()
        .with_field_name("Approval")
        .with_rect(Rect::new(300.0, 50.0, 550.0, 110.0))
        .with_appearance(Appearance::default())
        .with_additional_widget(0, Rect::new(300.0, 150.0, 550.0, 210.0));
    let approved = pades::sign(&Document::parse(&certified).unwrap(), &approval, &signer(false)).unwrap();
    std::fs::write(dir.join("certified_approved.pdf"), &approved).unwrap();
    // An author's form with empty fields: certified in one (with a field
    // lock), approved in another.
    let (_, form) = sign_prepared_form(&signer(false), &signer(true));
    std::fs::write(dir.join("existing_fields.pdf"), &form).unwrap();
    let invisible = options().with_field_name("Approval");
    let approved = pades::sign(&Document::parse(&certified).unwrap(), &invisible, &signer(false)).unwrap();
    std::fs::write(dir.join("certified_approved_invisible.pdf"), &approved).unwrap();
    // P = 1, then B-LT and B-LTA updates: permitted.
    let locked = pades::sign(
        &doc,
        &options().with_certification(DocMdpPermissions::NoChanges),
        &signer(true),
    )
    .unwrap();
    let locked_doc = Document::parse(&locked).unwrap();
    let data = ValidationData::from_signatures(&locked_doc).unwrap();
    let locked_lt = pades::add_validation_data(&locked_doc, &data, true).unwrap();
    let locked_lta = pades::timestamp_document(
        &Document::parse(&locked_lt).unwrap(),
        &pki.tsa(clock),
        DigestAlgorithm::Sha256,
        &SignOptions::default(),
    )
    .unwrap();
    std::fs::write(dir.join("certified_p1_lta.pdf"), &locked_lta).unwrap();
    let visible = options()
        .with_rect(Rect::new(300.0, 50.0, 550.0, 110.0))
        .with_appearance(Appearance::default().with_image(JpegImage::from_bytes(tiny_jpeg()).unwrap()));
    std::fs::write(
        dir.join("visible.pdf"),
        pades::sign(&doc, &visible, &signer(false)).unwrap(),
    )
    .unwrap();
    let widgets = visible
        .clone()
        .with_additional_widget(0, Rect::new(300.0, 150.0, 550.0, 210.0))
        .with_additional_widget(0, Rect::new(50.0, 50.0, 200.0, 90.0));
    std::fs::write(
        dir.join("widgets.pdf"),
        pades::sign(&doc, &widgets, &signer(false)).unwrap(),
    )
    .unwrap();
    let (bob_key, bob_chain) = pki.p256_signer(4, 14, "CN=Bob,O=pdfrs");
    let bob = CmsSigner::new(bob_key, bob_chain)
        .unwrap()
        .with_digest(DigestAlgorithm::Sha384);
    let alice = signer(true);
    let many = pades::sign_many(
        &doc,
        &[
            (options().with_field_name("Alice"), &alice),
            (options().with_field_name("Bob"), &bob),
            (options().with_field_name("Alice2"), &alice),
        ],
    )
    .unwrap();
    std::fs::write(dir.join("many.pdf"), many).unwrap();
}

// ------------------------------------------------------------- PKCS#11

/// End-to-end signing through a PKCS#11 token, using SoftHSM2 when it is
/// installed (`softhsm2-util` on PATH; `sudo apt-get install softhsm2`).
/// Skipped otherwise: the token, its configuration and the key live in a
/// temporary directory created here.
#[cfg(feature = "pkcs11")]
#[test]
fn pkcs11_token_signing_with_softhsm() {
    use std::process::Command;
    let module = [
        "/usr/lib/softhsm/libsofthsm2.so",
        "/usr/lib/x86_64-linux-gnu/softhsm/libsofthsm2.so",
    ]
    .into_iter()
    .find(|p| std::path::Path::new(p).exists());
    let (Some(module), true) = (module, Command::new("softhsm2-util").arg("--version").output().is_ok()) else {
        eprintln!("SoftHSM2 not installed: skipping the PKCS#11 end-to-end test");
        return;
    };
    let dir = std::env::temp_dir().join(format!("pdfrs-softhsm-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("tokens")).unwrap();
    let conf = dir.join("softhsm2.conf");
    std::fs::write(
        &conf,
        format!("directories.tokendir = {}\n", dir.join("tokens").display()),
    )
    .unwrap();
    let key_pem = dir.join("key.pem");
    std::fs::write(
        &key_pem,
        p256_key(2)
            .to_pkcs8_pem(p256::pkcs8::LineEnding::LF)
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("softhsm2-util")
            .args(args)
            .env("SOFTHSM2_CONF", &conf)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "softhsm2-util {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&[
        "--init-token",
        "--free",
        "--label",
        "pdfrs",
        "--pin",
        "1234",
        "--so-pin",
        "5678",
    ]);
    run(&[
        "--import",
        key_pem.to_str().unwrap(),
        "--token",
        "pdfrs",
        "--label",
        "signing-key",
        "--id",
        "01",
        "--pin",
        "1234",
    ]);
    // SoftHSM reads SOFTHSM2_CONF when the module initializes. Setting an
    // environment variable in-process is `unsafe` (and forbidden here), so
    // the signing part runs in a child process of this test binary.
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["pkcs11_child_process", "--exact", "--nocapture"])
        .env("SOFTHSM2_CONF", &conf)
        .env("PDFRS_PKCS11_MODULE", module)
        .status()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success(), "PKCS#11 signing in the child process failed");
}

/// Child half of [`pkcs11_token_signing_with_softhsm`]; does nothing unless
/// started by it.
#[cfg(feature = "pkcs11")]
#[test]
fn pkcs11_child_process() {
    let Some(module) = std::env::var_os("PDFRS_PKCS11_MODULE") else {
        return;
    };
    let key = pades::Pkcs11Signer::open(module, Some("pdfrs"), "1234", "signing-key").unwrap();
    assert_eq!(key.algorithm(), KeyAlgorithm::EcdsaP256);
    let pki = Pki::new();
    let (_, chain) = pki.p256_signer(2, 10, "CN=Token User");
    let signer = CmsSigner::new(key, chain).unwrap();
    let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();
    let (_, report) = Document::parse(&signed).unwrap().verify_signatures().unwrap().remove(0);
    assert!(report.is_intact(), "{report:?}");
}

// ------------------------------------------------------------- raw signer plug-in

#[test]
fn custom_raw_signer_plugs_in() {
    // A RawSigner backed by another implementation, as a PKCS#11 token would be.
    struct External(PrivateKey);
    impl RawSigner for External {
        fn algorithm(&self) -> KeyAlgorithm {
            self.0.algorithm()
        }
        fn sign_raw(&self, message: &[u8], digest: DigestAlgorithm) -> pdfrs::Result<Vec<u8>> {
            self.0.sign_raw(message, digest)
        }
    }
    let pki = Pki::new();
    let (key, chain) = pki.p256_signer(2, 10, "CN=Token");
    let external = External(key);
    // Without an override, the bound comes from the key type.
    assert_eq!(external.max_signature_len(), 72);
    let signer = CmsSigner::new(external, chain).unwrap();
    let signed = pades::sign(&Document::parse(&contract()).unwrap(), &options(), &signer).unwrap();
    assert!(
        Document::parse(&signed).unwrap().verify_signatures().unwrap()[0]
            .1
            .is_intact()
    );
}
