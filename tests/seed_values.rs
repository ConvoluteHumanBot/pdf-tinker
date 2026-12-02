//! Seed values (`/SV`) of signature fields: reading them and honouring the
//! constraints about the signature dictionary and the document when signing
//! (ISO 32000-1 12.7.4.5; ISO 32000-2 12.7.5.5, Tables 236 to 238). The
//! signer-side constraints with a real signer are in `tests/pades.rs`.

mod common;

use std::time::{Duration, UNIX_EPOCH};

use common::*;
use pdfrs::sign::{
    self, CertSeedValue, DocMdpPermissions, LockDocument, SeedValue, SignOptions, SignedData, Signer, SubFilter,
};
use pdfrs::{Dict, Document, Error, ObjId, Object};

fn fake_signature(data: &SignedData<'_>) -> pdfrs::Result<Vec<u8>> {
    Ok(vec![(data.len() % 251) as u8; 8])
}

fn options() -> SignOptions {
    SignOptions::default()
        .with_reserved_size(256)
        .with_signing_time(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
}

fn existing(name: &str) -> SignOptions {
    options().with_create_field(false).with_field_name(name)
}

const RECT: [f64; 4] = [50.0, 50.0, 250.0, 110.0];
const OTHER_RECT: [f64; 4] = [300.0, 50.0, 550.0, 110.0];

/// Field "Sig" (object 7) with the seed value `sv` and the extra entries
/// `extra`, plus an empty field "Other" (object 8).
fn form_with(sv: &str, extra: &str) -> Vec<u8> {
    document_with_empty_signature_fields(
        &[
            ("Sig", RECT, &format!("/SV << {sv} >> {extra}")),
            ("Other", OTHER_RECT, ""),
        ],
        false,
    )
}

fn form(sv: &str) -> Vec<u8> {
    form_with(sv, "")
}

fn sign_ok(pdf: &[u8], opts: &SignOptions) -> Vec<u8> {
    let doc = Document::parse(pdf).unwrap();
    sign::sign(&doc, opts, &fake_signature).unwrap_or_else(|e| panic!("{e:?}"))
}

/// The message of the seed value error signing `pdf` with `opts`.
fn seed_error(pdf: &[u8], opts: &SignOptions) -> String {
    let doc = Document::parse(pdf).unwrap();
    match sign::sign(&doc, opts, &fake_signature) {
        Err(Error::SeedValue(message)) => message,
        other => panic!("expected a seed value error, got {other:?}"),
    }
}

fn object(doc: &Document<'_>, number: u32) -> Dict<'static> {
    doc.resolve_dict(&Object::Reference(ObjId::new(number, 0)))
        .unwrap()
        .into_owned()
}

/// The signature dictionary of field "Sig" (object 7).
fn signature(doc: &Document<'_>) -> Dict<'static> {
    let field = object(doc, 7);
    doc.resolve_dict(field.get("V").unwrap()).unwrap().into_owned()
}

/// The transform parameters of the signature's FieldMDP reference.
fn field_mdp<'a>(doc: &Document<'a>, sig: &Dict<'a>) -> Option<Dict<'static>> {
    let refs = doc.deref(sig.get("Reference")?).ok()?;
    refs.as_array()?.iter().find_map(|r| {
        let r = doc.resolve_dict(r).ok()?;
        (r.get_name("TransformMethod") == Some(&b"FieldMDP"[..])).then(|| {
            doc.resolve_dict(r.get("TransformParams").unwrap())
                .unwrap()
                .into_owned()
        })
    })
}

#[test]
fn seed_values_are_read() {
    let sv = "<< /Type /SV /Ff 511 /Filter /Adobe.PPKLite /SubFilter [/ETSI.CAdES.detached /adbe.pkcs7.detached] \
              /DigestMethod [/SHA256 /SHA512] /V 2 /Reasons [(Approved) (Reviewed)] /MDP << /P 0 >> \
              /TimeStamp << /URL (http://tsa.example) /Ff 1 >> /LegalAttestation [(None)] /AddRevInfo true \
              /LockDocument /true /AppearanceFilter (Logo) \
              /Cert << /Type /SVCert /Ff 3 /Subject [<3082>] /Issuer [<3081>] /OID [(1.2.3.4)] \
              /SubjectDN [<< /CN (Alice) /O (pdfrs) >>] /KeyUsage [(1X)] /URL (https://enrol.example) \
              /URLType /Browser /SignaturePolicyOID (1.2.3.4.5) /SignaturePolicyHashValue <0102> \
              /SignaturePolicyHashAlgorithm /SHA256 /SignaturePolicyCommitmentType [(1.2.840.113549.1.9.16.6.1)] >> >>";
    // An indirect seed value (Table 235: it shall be indirect), object 9.
    let pdf = document_with_empty_signature_fields_and(
        &[("Sig", RECT, "/SV 9 0 R"), ("Plain", OTHER_RECT, "")],
        &[sv],
        false,
    );
    let doc = Document::parse(&pdf).unwrap();
    let seed = doc.seed_value("Sig").unwrap().unwrap();
    assert_eq!(seed.flags, 511);
    for flag in [
        SeedValue::FILTER,
        SeedValue::SUB_FILTER,
        SeedValue::V,
        SeedValue::REASONS,
        SeedValue::LEGAL_ATTESTATION,
        SeedValue::ADD_REV_INFO,
        SeedValue::DIGEST_METHOD,
        SeedValue::LOCK_DOCUMENT,
        SeedValue::APPEARANCE_FILTER,
    ] {
        assert!(seed.is_required(flag), "{flag}");
    }
    assert_eq!(seed.filter.as_deref(), Some("Adobe.PPKLite"));
    assert_eq!(seed.sub_filters, ["ETSI.CAdES.detached", "adbe.pkcs7.detached"]);
    assert_eq!(seed.digest_methods, ["SHA256", "SHA512"]);
    assert_eq!(seed.version, Some(2.0));
    assert_eq!(seed.reasons, ["Approved", "Reviewed"]);
    assert_eq!(seed.mdp, Some(0));
    let ts = seed.timestamp.as_ref().unwrap();
    assert_eq!((ts.url.as_deref(), ts.required), (Some("http://tsa.example"), true));
    assert_eq!(seed.legal_attestations, ["None"]);
    assert!(seed.add_rev_info);
    assert_eq!(seed.lock_document, Some(LockDocument::True));
    assert_eq!(seed.appearance_filter.as_deref(), Some("Logo"));

    let cert = seed.cert.as_ref().unwrap();
    assert!(cert.is_required(CertSeedValue::SUBJECT) && cert.is_required(CertSeedValue::ISSUER));
    assert!(!cert.is_required(CertSeedValue::OID));
    assert_eq!(cert.subjects, [vec![0x30, 0x82]]);
    assert_eq!(cert.issuers, [vec![0x30, 0x81]]);
    assert_eq!(cert.policy_oids, ["1.2.3.4"]);
    assert_eq!(
        cert.subject_dns,
        [vec![
            ("CN".to_owned(), "Alice".to_owned()),
            ("O".to_owned(), "pdfrs".to_owned())
        ]]
    );
    assert_eq!(cert.key_usages, ["1X"]);
    assert_eq!(cert.url.as_deref(), Some("https://enrol.example"));
    assert_eq!(cert.url_type.as_deref(), Some("Browser"));
    let policy = cert.signature_policy.as_ref().unwrap();
    assert_eq!(policy.oid, "1.2.3.4.5");
    assert_eq!(policy.hash_value.as_deref(), Some(&[1u8, 2][..]));
    assert_eq!(policy.hash_algorithm.as_deref(), Some("SHA256"));
    assert_eq!(policy.commitment_types, ["1.2.840.113549.1.9.16.6.1"]);

    assert_eq!(doc.seed_value("Plain").unwrap(), None, "no seed value");

    // Name-typed entries written as strings (pyHanko writes /DigestMethod
    // that way) are read too: a required constraint must not get lost.
    let pdf = form("/Ff 64 /DigestMethod [(SHA256) (SHA512)] /SubFilter (adbe.pkcs7.detached)");
    let seed = Document::parse(&pdf).unwrap().seed_value("Sig").unwrap().unwrap();
    assert_eq!(seed.digest_methods, ["SHA256", "SHA512"]);
    assert_eq!(seed.sub_filters, ["adbe.pkcs7.detached"]);
    assert_eq!(doc.seed_value("Missing").unwrap(), None, "no such field");
}

#[test]
fn reasons() {
    // Required list: the reason must be one of them.
    let pdf = form("/Ff 8 /Reasons [(Approved) (Reviewed)]");
    assert!(seed_error(&pdf, &existing("Sig")).contains("\"Approved\""));
    seed_error(&pdf, &existing("Sig").with_reason("Other"));
    let signed = sign_ok(&pdf, &existing("Sig").with_reason("Reviewed"));
    let sig = signature(&Document::parse(&signed).unwrap());
    assert_eq!(sig.get("Reason").and_then(Object::as_string), Some(&b"Reviewed"[..]));

    // Optional list: any reason.
    sign_ok(&form("/Reasons [(Approved)]"), &existing("Sig").with_reason("Other"));

    // Required and empty, or ".": the reason is left out. The appearance
    // shows only the caller's text.
    for sv in ["/Ff 8 /Reasons [(.)]", "/Ff 8"] {
        let look = existing("Sig")
            .with_reason("Mine")
            .with_appearance(sign::Appearance::default().with_text("Digitally signed"));
        let signed = sign_ok(&form(sv), &look);
        let doc = Document::parse(&signed).unwrap();
        assert!(!signature(&doc).contains_key("Reason"), "{sv}");
        let field = object(&doc, 7);
        let ap = field.get("AP").unwrap().as_dict().unwrap().get("N").unwrap().clone();
        let stream = doc.deref(&ap).unwrap();
        let content = doc.decode_stream(stream.as_stream().unwrap()).unwrap();
        assert!(find_bytes(&content, b"Reason").is_none(), "{sv}");
        assert!(find_bytes(&content, b"Digitally signed").is_some());
    }
}

#[test]
fn handler_encoding_version_attestations_and_appearances() {
    let refused = |sv: &str, opts: &SignOptions| {
        seed_error(&form(sv), opts);
    };
    let fine = |sv: &str, opts: &SignOptions| {
        sign_ok(&form(sv), opts);
    };
    let sig = existing("Sig");

    // Filter: pdfrs signs as Adobe.PPKLite.
    refused("/Ff 1 /Filter /Other.Handler", &sig);
    fine("/Ff 1 /Filter /Adobe.PPKLite", &sig);
    fine("/Filter /Other.Handler", &sig);

    // SubFilter: a required list must contain the encoding used.
    refused("/Ff 2 /SubFilter [/ETSI.CAdES.detached]", &sig);
    fine(
        "/Ff 2 /SubFilter [/ETSI.CAdES.detached]",
        &sig.clone().with_sub_filter(SubFilter::EtsiCadesDetached),
    );
    fine("/SubFilter [/ETSI.CAdES.detached]", &sig);

    // V: up to 3 (PDF 2.0) is understood.
    refused("/Ff 4 /V 4", &sig);
    fine("/Ff 4 /V 3", &sig);
    fine("/Ff 4 /V 1.5", &sig);
    fine("/V 4", &sig);

    // Legal attestations and named appearances are not supported.
    refused("/Ff 16 /LegalAttestation [(Attested)]", &sig);
    fine("/LegalAttestation [(Attested)]", &sig);
    refused("/Ff 256 /AppearanceFilter (Logo)", &sig);
    fine("/AppearanceFilter (Logo)", &sig);

    // Document timestamps: no reason; a required list of encodings must
    // name ETSI.RFC3161.
    let ts = sig.clone().with_sub_filter(SubFilter::EtsiRfc3161);
    refused("/Ff 8 /Reasons [(Approved)]", &ts);
    refused("/Ff 2 /SubFilter [/ETSI.CAdES.detached]", &ts);
    fine("/Ff 2 /SubFilter [/ETSI.RFC3161]", &ts);
}

#[test]
fn mdp_decides_approval_or_certification() {
    let approval = existing("Sig");
    let certify = |p| existing("Sig").with_certification(p);

    let pdf = form("/MDP << /P 0 >>");
    seed_error(&pdf, &certify(DocMdpPermissions::FillFormsAndSign));
    sign_ok(&pdf, &approval);

    let pdf = form("/MDP << /P 2 >>");
    seed_error(&pdf, &approval);
    seed_error(&pdf, &certify(DocMdpPermissions::FillFormsSignAndAnnotate));
    let signed = sign_ok(&pdf, &certify(DocMdpPermissions::FillFormsAndSign));
    assert_eq!(
        Document::parse(&signed).unwrap().docmdp_permissions().unwrap(),
        Some(DocMdpPermissions::FillFormsAndSign)
    );
    // A document timestamp cannot certify.
    seed_error(&pdf, &existing("Sig").with_sub_filter(SubFilter::EtsiRfc3161));

    // Values outside 0..=3 define no rule.
    sign_ok(&form("/MDP << /P 7 >>"), &approval);
}

#[test]
fn lock_document() {
    let locked = |signed: &[u8]| {
        Document::parse(signed).unwrap().docmdp_permissions().unwrap() == Some(DocMdpPermissions::NoChanges)
    };

    // Required true: the field's new lock dictionary sets /P 1 and locks
    // every field; nothing but timestamps and validation data may follow.
    let pdf = form("/Ff 128 /LockDocument /true");
    let signed = sign_ok(&pdf, &existing("Sig"));
    let doc = Document::parse(&signed).unwrap();
    let field = object(&doc, 7);
    let lock_ref = field
        .get("Lock")
        .and_then(Object::as_reference)
        .expect("an indirect lock");
    let lock = doc.resolve_dict(&Object::Reference(lock_ref)).unwrap();
    assert_eq!(lock.get_name("Type"), Some(&b"SigFieldLock"[..]));
    assert_eq!(lock.get_name("Action"), Some(&b"All"[..]));
    assert_eq!(lock.get_i64("P"), Some(1));
    let params = field_mdp(&doc, &signature(&doc)).expect("a FieldMDP reference");
    assert_eq!(params.get_name("Action"), Some(&b"All"[..]));
    assert!(locked(&signed));
    assert!(matches!(
        sign::prepare(&doc, &existing("Other")),
        Err(Error::NotPermitted(_))
    ));
    assert!(matches!(sign::prepare(&doc, &options()), Err(Error::NotPermitted(_))));
    assert!(sign::prepare(&doc, &options().with_sub_filter(SubFilter::EtsiRfc3161)).is_ok());
    seed_error(&pdf, &existing("Sig").with_lock_document(false));

    // Optional true: locked unless the caller says otherwise.
    let pdf = form("/LockDocument /true");
    assert!(locked(&sign_ok(&pdf, &existing("Sig"))));
    assert!(!locked(&sign_ok(&pdf, &existing("Sig").with_lock_document(false))));

    // Required false: no lock, and none from the field's own lock either.
    let pdf = form("/Ff 128 /LockDocument /false");
    seed_error(&pdf, &existing("Sig").with_lock_document(true));
    assert!(!locked(&sign_ok(&pdf, &existing("Sig"))));
    let own_lock = form_with(
        "/Ff 128 /LockDocument /false",
        "/Lock << /Type /SigFieldLock /Action /All /P 1 >>",
    );
    seed_error(&own_lock, &existing("Sig"));

    // Auto (the default): the caller decides; not locked by default.
    let pdf = form("/LockDocument /auto");
    assert!(!locked(&sign_ok(&pdf, &existing("Sig"))));
    assert!(locked(&sign_ok(&pdf, &existing("Sig").with_lock_document(true))));

    // A document timestamp cannot lock.
    let ts = existing("Sig")
        .with_sub_filter(SubFilter::EtsiRfc3161)
        .with_lock_document(true);
    let pdf = form("/LockDocument /auto");
    let doc = Document::parse(&pdf).unwrap();
    assert!(matches!(sign::prepare(&doc, &ts), Err(Error::InvalidInput(_))));
}

#[test]
fn locking_keeps_an_existing_lock() {
    // The field's indirect lock (object 9) locks "Other": locking adds /P 1
    // to it in place, keeping its action and fields.
    let pdf = document_with_empty_signature_fields_and(
        &[("Sig", RECT, "/Lock 9 0 R"), ("Other", OTHER_RECT, "")],
        &["<< /Type /SigFieldLock /Action /Include /Fields [(Other)] >>"],
        false,
    );
    let signed = sign_ok(&pdf, &existing("Sig").with_lock_document(true));
    let doc = Document::parse(&signed).unwrap();
    assert_eq!(
        object(&doc, 7).get("Lock").and_then(Object::as_reference),
        Some(ObjId::new(9, 0))
    );
    let lock = object(&doc, 9);
    assert_eq!(lock.get_name("Action"), Some(&b"Include"[..]));
    assert_eq!(lock.get_i64("P"), Some(1));
    let params = field_mdp(&doc, &signature(&doc)).unwrap();
    assert_eq!(params.get_name("Action"), Some(&b"Include"[..]));
    assert_eq!(doc.docmdp_permissions().unwrap(), Some(DocMdpPermissions::NoChanges));

    // A new field can lock the document too.
    let base = text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]).build();
    let signed = sign_ok(&base, &options().with_lock_document(true));
    let doc = Document::parse(&signed).unwrap();
    assert_eq!(doc.docmdp_permissions().unwrap(), Some(DocMdpPermissions::NoChanges));
    // Without locking, the output is unchanged: no lock dictionary.
    let plain = sign_ok(&base, &options());
    assert!(find_bytes(&plain[base.len()..], b"/Lock").is_none());
}

/// A signer that vouches for every seed value constraint.
struct Vouching;

impl Signer for Vouching {
    fn sign(&self, data: &SignedData<'_>) -> pdfrs::Result<Vec<u8>> {
        fake_signature(data)
    }

    fn check_seed_value(&self, _: &SeedValue) -> pdfrs::Result<()> {
        Ok(())
    }
}

#[test]
fn signer_constraints_need_a_signer_that_checks_them() {
    for (sv, name) in [
        ("/Ff 64 /DigestMethod [/SHA256]", "DigestMethod"),
        ("/TimeStamp << /URL (http://tsa.example) /Ff 1 >>", "TimeStamp"),
        ("/Ff 32 /AddRevInfo true", "AddRevInfo"),
        ("/Cert << /Ff 1 /Subject [<3082>] >>", "Cert/Subject"),
        ("/Cert << /Ff 2 /Issuer [<3082>] >>", "Cert/Issuer"),
        ("/Cert << /Ff 8 /SubjectDN [<< /CN (Alice) >>] >>", "Cert/SubjectDN"),
        ("/Cert << /Ff 32 /KeyUsage [(1)] >>", "Cert/KeyUsage"),
        ("/Cert << /Ff 64 /URL (x) /URLType /ASSP >>", "Cert/URL"),
        ("/Cert << /SignaturePolicyOID (1.2.3) >>", "Cert/SignaturePolicyOID"),
    ] {
        let pdf = form(sv);
        // A generic signer cannot vouch for them...
        assert!(seed_error(&pdf, &existing("Sig")).contains(name), "{sv}");
        // ...one that checks them signs, and prepare leaves them to the caller.
        let doc = Document::parse(&pdf).unwrap();
        assert!(sign::sign(&doc, &existing("Sig"), &Vouching).is_ok(), "{sv}");
        assert!(sign::prepare(&doc, &existing("Sig")).is_ok(), "{sv}");
    }
    // Recommendations, and constraints that do not apply, do not stop signing.
    for sv in [
        "/DigestMethod [/SHA256]",
        "/TimeStamp << /URL (http://tsa.example) /Ff 0 >>",
        "/AddRevInfo true",
        "/Ff 32 /AddRevInfo false",
        "/Cert << /Subject [<3082>] /KeyUsage [(1)] >>",
        "/Cert << /Ff 4 /OID [(1.2.3)] >>",
        "/Cert << /Ff 64 /URL (https://enrol.example) >>",
    ] {
        sign_ok(&form(sv), &existing("Sig"));
    }
    // New fields have no seed value.
    let base = form("/Ff 64 /DigestMethod [/SHA256]");
    sign_ok(&base, &options());
}
