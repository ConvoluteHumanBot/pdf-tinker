//! Signing groundwork: field creation, placeholder, byte range, embedding,
//! and reading signatures back. A test signer stands in for a real CMS
//! backend: its "signature" is a digest of the signed bytes, so tests can
//! check that exactly the right bytes were handed over.

mod common;

use std::time::{Duration, UNIX_EPOCH};

use common::*;
use pdfrs::sign::{self, Coverage, DocMdpPermissions, SignOptions, SignedData, SubFilter};
use pdfrs::{Document, Error, Object, Rect};

/// FNV-1a over the signed bytes, repeated to 32 bytes: deterministic and
/// sensitive to every signed byte.
fn fake_signature(data: &SignedData<'_>) -> pdfrs::Result<Vec<u8>> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for range in data.parts() {
        for &b in *range {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    Ok(h.to_be_bytes().repeat(4))
}

fn options() -> SignOptions {
    SignOptions::default()
        .with_reserved_size(1024)
        .with_signing_time(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
}

fn sign_pdf(pdf: &[u8], options: &SignOptions) -> Vec<u8> {
    let doc = Document::parse(pdf).unwrap();
    sign::sign(&doc, options, &fake_signature).unwrap()
}

#[test]
fn signs_as_an_incremental_update() {
    for compressed in [false, true] {
        let builder = text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]);
        let base = if compressed {
            builder.build_compressed()
        } else {
            builder.build()
        };
        let signed = sign_pdf(&base, &options().with_reason("Approval").with_location("Torino"));

        assert!(signed.starts_with(&base), "original bytes untouched");
        let doc = Document::parse(&signed).unwrap();
        assert!(!doc.is_repaired());
        let sigs = doc.signatures().unwrap();
        assert_eq!(sigs.len(), 1);
        let s = &sigs[0];
        assert_eq!(s.field_name, "Signature1");
        assert!(s.signed);
        assert_eq!(s.filter.as_deref(), Some("Adobe.PPKLite"));
        assert_eq!(s.sub_filter.as_deref(), Some("adbe.pkcs7.detached"));
        assert_eq!(s.reason.as_deref(), Some("Approval"));
        assert_eq!(s.location.as_deref(), Some("Torino"));
        assert_eq!(s.signing_time.as_deref(), Some("D:20231114221320Z"));
        assert_eq!(s.coverage, Coverage::WholeDocument);
        assert_eq!(s.contents.len(), 1024, "reserved size");

        // The embedded value is the signer's output over exactly the signed ranges.
        let [first, second] = s.signed_ranges(&signed).unwrap();
        let expected = fake_signature(&SignedData::from_ranges(first, second)).unwrap();
        assert_eq!(&s.contents[..expected.len()], &expected[..]);
        assert!(s.contents[expected.len()..].iter().all(|&b| b == 0), "zero padding");
        assert_eq!(first.len() + second.len() + 2 + 2 * 1024, signed.len());
    }
}

#[test]
fn text_is_unchanged_by_signing() {
    // Text extraction is a stable component: signing must not affect it.
    let base = text_document(&[
        "BT /F1 12 Tf 72 720 Td (Page one) Tj ET",
        "BT /F1 12 Tf 72 720 Td (two) Tj ET",
    ])
    .build();
    let signed = sign_pdf(
        &base,
        &options().with_page(1).with_rect(Rect::new(72.0, 72.0, 272.0, 122.0)),
    );
    assert_eq!(
        Document::parse(&signed).unwrap().extract_text().unwrap(),
        Document::parse(&base).unwrap().extract_text().unwrap()
    );
}

#[test]
fn structure_of_the_new_revision() {
    let base = single_page("");
    let rect = Rect::new(100.0, 100.0, 300.0, 150.0);
    let signed = sign_pdf(
        &base,
        &options().with_rect(rect).with_sub_filter(SubFilter::EtsiCadesDetached),
    );
    let doc = Document::parse(&signed).unwrap();

    let form = doc
        .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    assert_eq!(form.get_i64("SigFlags"), Some(3));
    let fields = doc.deref(form.get("Fields").unwrap()).unwrap();
    assert_eq!(fields.as_array().unwrap().len(), 1);

    let page = doc.page(0).unwrap();
    let annots = doc.deref(page.dict().get("Annots").unwrap()).unwrap();
    let widget = doc.resolve_dict(&annots.as_array().unwrap()[0]).unwrap();
    assert_eq!(widget.get_name("Subtype"), Some(&b"Widget"[..]));
    assert_eq!(widget.get_name("FT"), Some(&b"Sig"[..]));
    assert_eq!(widget.get("P"), Some(&Object::Reference(page.id().unwrap())));
    let r: Vec<f64> = doc
        .deref(widget.get("Rect").unwrap())
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Object::as_f64)
        .collect();
    assert_eq!(r, [100.0, 100.0, 300.0, 150.0]);
    assert!(widget.contains_key("AP"));
    let sigs = doc.signatures().unwrap();
    assert_eq!(sigs[0].sub_filter.as_deref(), Some("ETSI.CAdES.detached"));
}

/// A JPEG header (SOF0, `w`x`h`, grey): enough for `JpegImage`.
fn jpeg(w: u16, h: u16) -> Vec<u8> {
    let mut d = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 8];
    d.extend_from_slice(&h.to_be_bytes());
    d.extend_from_slice(&w.to_be_bytes());
    d.extend_from_slice(&[1, 1, 0x11, 0, 0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
    d
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack.windows(needle.len()).filter(|w| *w == needle).count()
}

#[test]
fn one_signature_shown_in_several_places() {
    let base = text_document(&[
        "BT /F1 12 Tf 72 720 Td (Page one) Tj ET",
        "BT /F1 12 Tf 72 720 Td (two) Tj ET",
    ])
    .build();
    let r = Rect::new(72.0, 72.0, 272.0, 122.0);
    let options = options()
        .with_field_name("Initials")
        .with_rect(r)
        .with_appearance(sign::Appearance::default().with_image(sign::JpegImage::from_bytes(jpeg(64, 32)).unwrap()))
        .with_additional_widget(1, r)
        .with_additional_widget(1, Rect::new(300.0, 72.0, 400.0, 122.0))
        .with_additional_widget(0, Rect::new(300.0, 700.0, 500.0, 750.0));
    assert_eq!(options.additional_widgets.len(), 3);
    assert_eq!(options.additional_widgets[0], sign::Widget::new(1, r));
    let signed = sign_pdf(&base, &options);
    assert!(signed.starts_with(&base));
    let doc = Document::parse(&signed).unwrap();
    assert!(!doc.is_repaired());

    // One signature, covering the whole file, signed once.
    let sigs = doc.signatures().unwrap();
    assert_eq!(sigs.len(), 1);
    let s = &sigs[0];
    assert_eq!(
        (s.field_name.as_str(), s.coverage),
        ("Initials", Coverage::WholeDocument)
    );
    let [first, second] = s.signed_ranges(&signed).unwrap();
    let expected = fake_signature(&SignedData::from_ranges(first, second)).unwrap();
    assert_eq!(&s.contents[..expected.len()], &expected[..]);

    // The field holds the signature and four widgets in /Kids.
    let form = doc
        .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    let fields = doc.deref(form.get("Fields").unwrap()).unwrap();
    assert_eq!(fields.as_array().unwrap().len(), 1);
    let field_ref = fields.as_array().unwrap()[0].clone();
    let field = doc.resolve_dict(&field_ref).unwrap();
    assert_eq!(field.get_name("FT"), Some(&b"Sig"[..]));
    assert!(field.contains_key("V") && !field.contains_key("Rect"));
    let kids = doc.deref(field.get("Kids").unwrap()).unwrap();
    let kids: Vec<_> = kids
        .as_array()
        .unwrap()
        .iter()
        .map(|k| doc.resolve_dict(k).unwrap())
        .collect();
    assert_eq!(kids.len(), 4);
    let page_ids = [doc.page(0).unwrap().id().unwrap(), doc.page(1).unwrap().id().unwrap()];
    for (kid, page) in kids.iter().zip([0, 1, 1, 0]) {
        assert_eq!(kid.get_name("Subtype"), Some(&b"Widget"[..]));
        assert_eq!(kid.get("Parent"), Some(&field_ref));
        assert_eq!(kid.get("P"), Some(&Object::Reference(page_ids[page])));
        assert!(!kid.contains_key("T"), "widgets, not child fields");
    }
    // Same-size widgets share an appearance stream; the image is written once.
    let ap = |i: usize| doc.resolve_dict(kids[i].get("AP").unwrap()).unwrap().get("N").cloned();
    assert_eq!(ap(0), ap(1));
    assert_ne!(ap(0), ap(2));
    assert_eq!(count(&signed[base.len()..], b"/DCTDecode"), 1);

    // Each page lists its own widgets.
    for (page, n) in [(0, 2), (1, 2)] {
        let annots = doc
            .deref(doc.page(page).unwrap().dict().get("Annots").unwrap())
            .unwrap();
        assert_eq!(annots.as_array().unwrap().len(), n, "page {page}");
    }
    assert_eq!(
        doc.extract_text().unwrap(),
        Document::parse(&base).unwrap().extract_text().unwrap()
    );
}

#[test]
fn additional_widgets_errors() {
    let base = single_page("");
    let doc = Document::parse(&base).unwrap();
    let r = Rect::new(0.0, 0.0, 10.0, 10.0);
    assert!(matches!(
        sign::prepare(&doc, &options().with_additional_widget(3, r)),
        Err(Error::PageOutOfRange { .. })
    ));
    let timestamp = options()
        .with_sub_filter(SubFilter::EtsiRfc3161)
        .with_additional_widget(0, r);
    assert!(matches!(sign::prepare(&doc, &timestamp), Err(Error::InvalidInput(_))));
    // An invisible first widget plus visible extras is fine.
    let signed = sign_pdf(&base, &options().with_additional_widget(0, r));
    let doc = Document::parse(&signed).unwrap();
    assert_eq!(doc.signatures().unwrap()[0].coverage, Coverage::WholeDocument);
}

#[test]
fn pdf_2_signature_fields_have_a_single_widget() {
    // ISO 32000-2 12.7.5.5: "signature fields shall never refer to more than
    // one annotation". PDF 1.x documents keep the feature.
    let r = Rect::new(0.0, 0.0, 10.0, 10.0);
    let extras = options().with_rect(r).with_additional_widget(0, r);
    let pdf_17 = single_page("");
    let mut header_20 = pdf_17.clone();
    header_20[..8].copy_from_slice(b"%PDF-2.0");
    // A 1.7 header with a later catalog /Version (object 1).
    let catalog_20 = append_update(
        &pdf_17,
        &[(1, b"<< /Type /Catalog /Pages 2 0 R /Version /2.0 >>".to_vec())],
        1,
    );
    // An earlier catalog /Version does not lower the header's.
    let catalog_14 = append_update(
        &header_20,
        &[(1, b"<< /Type /Catalog /Pages 2 0 R /Version /1.4 >>".to_vec())],
        1,
    );
    for pdf in [&header_20, &catalog_20, &catalog_14] {
        let doc = Document::parse(pdf).unwrap();
        assert!(!doc.is_repaired());
        assert!(matches!(sign::prepare(&doc, &extras), Err(Error::InvalidInput(_))));
        // One widget per field is fine.
        assert!(sign::prepare(&doc, &options().with_rect(r)).is_ok());
    }
    let signed = sign_pdf(&pdf_17, &extras);
    assert_eq!(Document::parse(&signed).unwrap().signatures().unwrap().len(), 1);
}

#[test]
fn second_signature_keeps_the_first_valid() {
    let base = single_page("BT /F1 12 Tf 72 720 Td (Twice) Tj ET");
    let once = sign_pdf(&base, &options().with_signer_name("Alice"));
    let twice = sign_pdf(&once, &options().with_signer_name("Bob"));
    assert!(twice.starts_with(&once));

    let doc = Document::parse(&twice).unwrap();
    let sigs = doc.signatures().unwrap();
    assert_eq!(sigs.len(), 2);
    let (alice, bob) = (&sigs[0], &sigs[1]);
    assert_eq!(
        (alice.field_name.as_str(), bob.field_name.as_str()),
        ("Signature1", "Signature2")
    );
    assert_eq!(alice.signer_name.as_deref(), Some("Alice"));
    assert_eq!(alice.coverage, Coverage::Revision { end: once.len() });
    assert_eq!(bob.coverage, Coverage::WholeDocument);
    // The first signature still matches the bytes it signed.
    let [a, b] = alice.signed_ranges(&twice).unwrap();
    let expected = fake_signature(&SignedData::from_ranges(a, b)).unwrap();
    assert_eq!(&alice.contents[..expected.len()], &expected[..]);
}

#[test]
fn prepare_then_embed_in_two_steps() {
    let base = single_page("");
    let doc = Document::parse(&base).unwrap();
    let prepared = sign::prepare(&doc, &options().with_field_name("Approval")).unwrap();
    assert_eq!(prepared.field_name(), "Approval");
    assert_eq!(prepared.capacity(), 1024);
    let [zero, gap_start, gap_end, rest] = prepared.byte_range();
    let whole = prepared.to_vec();
    assert_eq!(zero, 0);
    assert_eq!(gap_end - gap_start, 2 + 2 * 1024);
    assert_eq!(gap_end + rest, whole.len());
    assert_eq!(prepared.original(), &base[..], "the original is borrowed as is");
    assert_eq!(&whole[base.len()..], prepared.appended());
    assert_eq!(prepared.signed_data().len(), whole.len() - (gap_end - gap_start));
    // The signed parts are exactly the document minus the placeholder.
    let expected = [&whole[..gap_start], &whole[gap_end..]].concat();
    assert_eq!(prepared.signed_data().to_vec(), expected);
    assert_eq!(&whole[gap_start..gap_end][..2], b"<0");

    // An unsigned prepared document is already a valid PDF.
    let unsigned = Document::parse(&whole).unwrap();
    assert_eq!(unsigned.signatures().unwrap()[0].field_name, "Approval");

    let too_big = vec![0xAB; 1025];
    assert!(matches!(prepared.clone().embed(&too_big), Err(Error::InvalidInput(_))));
    assert!(matches!(
        prepared.clone().embed_appended(&too_big),
        Err(Error::InvalidInput(_))
    ));
    let full = vec![0xFF; 1024]; // Fills the placeholder exactly.
    let signed = prepared.clone().embed(&full).unwrap();
    let sig = &Document::parse(&signed).unwrap().signatures().unwrap()[0];
    assert_eq!(sig.contents, full);
    let signed = prepared.clone().embed(&[0xDE, 0xAD]).unwrap();
    let sig = &Document::parse(&signed).unwrap().signatures().unwrap()[0];
    assert_eq!(&sig.contents[..2], &[0xDE, 0xAD]);
    // The appended form is the same revision, without the original.
    let appended = prepared.embed_appended(&[0xDE, 0xAD]).unwrap();
    assert_eq!([&base[..], &appended].concat(), signed);
}

#[test]
fn sign_appended_returns_only_the_new_revision() {
    for base in [
        text_document(&["BT /F1 12 Tf 72 720 Td (Append) Tj ET"]).build(),
        text_document(&["BT /F1 12 Tf 72 720 Td (Append) Tj ET"]).build_compressed(),
        // No end-of-line after %%EOF: the revision starts with one.
        single_page("").trim_ascii_end().to_vec(),
    ] {
        let doc = Document::parse(&base).unwrap();
        let whole = sign::sign(&doc, &options(), &fake_signature).unwrap();
        let appended = sign::sign_appended(&doc, &options(), &fake_signature).unwrap();
        assert_eq!([&base[..], &appended].concat(), whole);

        let doc = Document::parse(&whole).unwrap();
        assert!(!doc.is_repaired());
        let s = &doc.signatures().unwrap()[0];
        assert_eq!(s.coverage, Coverage::WholeDocument);
        let [first, second] = s.signed_ranges(&whole).unwrap();
        let expected = fake_signature(&SignedData::from_ranges(first, second)).unwrap();
        assert_eq!(&s.contents[..expected.len()], &expected[..]);
    }
}

#[test]
fn field_names_are_unique() {
    let base = single_page("");
    let once = sign_pdf(&base, &options());
    let doc = Document::parse(&once).unwrap();
    let err = sign::prepare(&doc, &options().with_field_name("Signature1")).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)));
    assert!(sign::prepare(&doc, &options().with_field_name("a.b")).is_err());
    assert_eq!(sign::prepare(&doc, &options()).unwrap().field_name(), "Signature2");
}

#[test]
fn existing_acroform_and_indirect_arrays_are_extended() {
    // AcroForm with an indirect /Fields array holding a text field, and a page
    // whose /Annots is an indirect array.
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let text_field = b.reserve();
    let fields = b.add(&format!("[{text_field} 0 R]"));
    let form = b.add(&format!("<< /Fields {fields} 0 R /DA (/Helv 0 Tf 0 g) >>"));
    let annots = b.add(&format!("[{text_field} 0 R]"));
    let content = b.add_stream("", b"");
    let page = b.add(&format!(
        "<< /Type /Page /Parent {tree} 0 R /Contents {content} 0 R /Annots {annots} 0 R >>"
    ));
    b.set(
        text_field,
        &format!("<< /Type /Annot /Subtype /Widget /FT /Tx /T (Name) /Rect [0 0 10 10] /P {page} 0 R >>"),
    );
    b.set(
        catalog,
        &format!("<< /Type /Catalog /Pages {tree} 0 R /AcroForm {form} 0 R >>"),
    );
    b.set(tree, &format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    b.root(catalog);
    let base = b.build();

    let signed = sign_pdf(&base, &options());
    let doc = Document::parse(&signed).unwrap();
    let form_dict = doc
        .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
        .unwrap();
    assert!(form_dict.get("DA").is_some(), "existing AcroForm entries are kept");
    assert_eq!(
        doc.deref(form_dict.get("Fields").unwrap())
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let page_annots = doc.deref(doc.page(0).unwrap().dict().get("Annots").unwrap()).unwrap();
    assert_eq!(page_annots.as_array().unwrap().len(), 2);
    let sigs = doc.signatures().unwrap();
    assert_eq!(sigs.len(), 1, "only signature fields are listed");
}

#[test]
fn unsigned_signature_fields_are_listed() {
    let mut b = text_document(&[""]);
    let field = b.add("<< /FT /Sig /T (Empty) /Kids [<< /Subtype /Widget /Rect [0 0 0 0] >>] >>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{field} 0 R] >> >>"),
    );
    let pdf = b.build();
    let sigs = Document::parse(&pdf).unwrap().signatures().unwrap();
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].field_name, "Empty");
    assert!(!sigs[0].signed);
}

#[test]
fn hierarchical_field_names_and_inherited_type() {
    let mut b = text_document(&[""]);
    let child = b.add("<< /T (Manager) /V << /Type /Sig /ByteRange [0 1 2 3] /Contents <00> >> >>");
    let parent = b.add(&format!("<< /T (Approvals) /FT /Sig /Kids [{child} 0 R] >>"));
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{parent} 0 R] >> >>"),
    );
    let pdf = b.build();
    let sigs = Document::parse(&pdf).unwrap().signatures().unwrap();
    assert_eq!(sigs.len(), 1);
    assert_eq!(sigs[0].field_name, "Approvals.Manager");
    assert_eq!(
        sigs[0].coverage,
        Coverage::Invalid,
        "byte range does not match the file"
    );
}

#[test]
fn tampering_after_signing_is_visible_in_coverage() {
    let base = single_page("BT /F1 12 Tf 72 720 Td (Original) Tj ET");
    let signed = sign_pdf(&base, &options());
    // Append an unsigned revision that changes the content.
    let doc = Document::parse(&signed).unwrap();
    let mut update = pdfrs::write::IncrementalUpdate::new(&doc).unwrap();
    let content = doc
        .page(0)
        .unwrap()
        .dict()
        .get("Contents")
        .unwrap()
        .as_reference()
        .unwrap();
    update.set(
        content,
        Object::Stream(pdfrs::Stream::new(
            pdfrs::Dict::new(),
            b"BT /F1 12 Tf 72 720 Td (Forged) Tj ET".to_vec(),
        )),
    );
    let tampered = update.write().unwrap();
    let doc = Document::parse(&tampered).unwrap();
    assert_eq!(doc.extract_text().unwrap(), "Forged");
    assert_eq!(
        doc.signatures().unwrap()[0].coverage,
        Coverage::Revision { end: signed.len() }
    );
}

#[test]
fn docmdp_no_changes_refuses_new_signatures() {
    let base = single_page("");
    let certified = sign_pdf(&base, &options().with_certification(DocMdpPermissions::NoChanges));
    let doc = Document::parse(&certified).unwrap();
    assert_eq!(doc.docmdp_permissions().unwrap(), Some(DocMdpPermissions::NoChanges));
    assert_eq!(
        doc.signatures().unwrap()[0].certification,
        Some(DocMdpPermissions::NoChanges)
    );
    // Any new signature would invalidate the certification (ISO 32000-1 12.8.2.2.2).
    let visible = options()
        .with_rect(Rect::new(10.0, 10.0, 100.0, 40.0))
        .with_additional_widget(0, Rect::new(10.0, 50.0, 100.0, 80.0));
    for opts in [options(), visible] {
        let err = sign::sign(&doc, &opts, &fake_signature).unwrap_err();
        assert!(matches!(err, Error::NotPermitted(_)), "{err:?}");
        assert!(matches!(sign::prepare(&doc, &opts), Err(Error::NotPermitted(_))));
    }
    // A second certification is refused as such.
    let again = options().with_certification(DocMdpPermissions::NoChanges);
    assert!(matches!(sign::prepare(&doc, &again), Err(Error::InvalidInput(_))));

    // Document timestamps are not changes (ISO 32000-2 Table 257). They add
    // only the field: zero-size, without appearance (even if a rect is set).
    let timestamp = options()
        .with_sub_filter(SubFilter::EtsiRfc3161)
        .with_rect(Rect::new(10.0, 10.0, 100.0, 40.0));
    let stamped = sign::sign(&doc, &timestamp, &fake_signature).unwrap();
    assert!(stamped.starts_with(&certified));
    let revision = &stamped[certified.len()..];
    assert_eq!(count(revision, b"/AP"), 0);
    assert_eq!(count(revision, b"stream"), 0, "no appearance stream");
    let doc = Document::parse(&stamped).unwrap();
    let sigs = doc.signatures().unwrap();
    assert_eq!(sigs.len(), 2);
    assert_eq!(sigs[1].certification, None);
    assert_eq!(doc.docmdp_permissions().unwrap(), Some(DocMdpPermissions::NoChanges));
    assert!(matches!(sign::prepare(&doc, &options()), Err(Error::NotPermitted(_))));
}

#[test]
fn docmdp_levels_two_and_three_permit_signing() {
    let base = single_page("");
    assert_eq!(Document::parse(&base).unwrap().docmdp_permissions().unwrap(), None);
    let approved = sign_pdf(&base, &options());
    let doc = Document::parse(&approved).unwrap();
    assert_eq!(
        doc.docmdp_permissions().unwrap(),
        None,
        "approval signatures restrict nothing"
    );
    assert_eq!(doc.signatures().unwrap()[0].certification, None);

    for p in [
        DocMdpPermissions::FillFormsAndSign,
        DocMdpPermissions::FillFormsSignAndAnnotate,
    ] {
        let certified = sign_pdf(&base, &options().with_certification(p));
        let approved = sign_pdf(&certified, &options().with_rect(Rect::new(10.0, 10.0, 100.0, 40.0)));
        let doc = Document::parse(&approved).unwrap();
        assert_eq!(doc.docmdp_permissions().unwrap(), Some(p));
        let sigs = doc.signatures().unwrap();
        assert_eq!(sigs.len(), 2);
        assert_eq!((sigs[0].certification, sigs[1].certification), (Some(p), None));
    }
}

/// A document with one signed signature field: `sig` is the signature
/// dictionary, `field_extra` and `catalog_extra` extra entries of the field
/// and of the catalog (`{sig}` stands for the signature's object number).
fn signed_by_hand(sig: &str, field_extra: &str, catalog_extra: &str) -> Vec<u8> {
    let mut b = text_document(&[""]);
    let sig_id = b.add(sig);
    let field = b.add(&format!("<< /FT /Sig /T (S) /V {sig_id} 0 R {field_extra} >>"));
    let catalog_extra = catalog_extra.replace("{sig}", &sig_id.to_string());
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{field} 0 R] >> {catalog_extra} >>"),
    );
    b.build()
}

#[test]
fn docmdp_permissions_from_every_source() {
    use DocMdpPermissions::*;
    let plain = "<< /Type /Sig /Contents <00> >>";
    let docmdp = |p: &str| {
        format!(
            "<< /Type /Sig /Contents <00> /Reference [<< /Type /SigRef /TransformMethod /DocMDP \
             /TransformParams << /Type /TransformParams {p} /V /1.2 >> >>] >>"
        )
    };
    let perms = "/Perms << /DocMDP {sig} 0 R >>";
    let cases = [
        // /Perms without a DocMDP reference: P defaults to 2.
        (signed_by_hand(plain, "", perms), Some(FillFormsAndSign)),
        (signed_by_hand(&docmdp(""), "", perms), Some(FillFormsAndSign)),
        (
            signed_by_hand(&docmdp("/P 3"), "", perms),
            Some(FillFormsSignAndAnnotate),
        ),
        // A DocMDP reference counts even without /Perms.
        (signed_by_hand(&docmdp("/P 1"), "", ""), Some(NoChanges)),
        // Invalid values read as the most restrictive.
        (signed_by_hand(&docmdp("/P 7"), "", perms), Some(NoChanges)),
        // PDF 2.0: the lock dictionary of a signed field.
        (
            signed_by_hand(plain, "/Lock << /Type /SigFieldLock /Action /All /P 1 >>", ""),
            Some(NoChanges),
        ),
        // The most restrictive entry wins.
        (
            signed_by_hand(&docmdp("/P 3"), "/Lock << /Action /All /P 2 >>", perms),
            Some(FillFormsAndSign),
        ),
        // A lock without /P, on an approval signature: no restriction.
        (signed_by_hand(plain, "/Lock << /Action /All >>", ""), None),
    ];
    for (i, (pdf, expected)) in cases.iter().enumerate() {
        let doc = Document::parse(pdf).unwrap();
        assert_eq!(doc.docmdp_permissions().unwrap(), *expected, "case {i}");
        let prepared = sign::prepare(&doc, &options());
        if *expected == Some(NoChanges) {
            assert!(matches!(prepared, Err(Error::NotPermitted(_))), "case {i}");
        } else {
            assert!(prepared.is_ok(), "case {i}: {:?}", prepared.err());
        }
    }
    // The certification named only by /Perms is reported as such.
    let doc = Document::parse(&cases[0].0).unwrap();
    assert_eq!(doc.signatures().unwrap()[0].certification, Some(FillFormsAndSign));

    // The lock of an unsigned field restricts nothing yet.
    let mut b = text_document(&[""]);
    let field = b.add("<< /FT /Sig /T (Empty) /Lock << /Action /All /P 1 >> >>");
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{field} 0 R] >> >>"),
    );
    let pdf = b.build();
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.docmdp_permissions().unwrap(), None);
    assert!(sign::prepare(&doc, &options()).is_ok());
}

#[test]
fn pdfa_documents_need_an_embedded_appearance_font() {
    let pdfa = |declared: bool| {
        let mut b = text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]);
        let metadata = pdfa_metadata(&mut b);
        let entry = if declared {
            format!("/Metadata {metadata} 0 R")
        } else {
            String::new()
        };
        b.set(1, &format!("<< /Type /Catalog /Pages 2 0 R {entry} >>"));
        b.build()
    };
    let pdf = pdfa(true);
    let doc = Document::parse(&pdf).unwrap();
    let rect = Rect::new(50.0, 50.0, 250.0, 110.0);
    let visible = |look: sign::Appearance| options().with_rect(rect).with_appearance(look);
    let helvetica = sign::Appearance::default().with_text("Signed");
    // Text without a font would be Helvetica, not embedded: refused, with
    // one widget or several.
    for opts in [
        visible(helvetica.clone()),
        visible(helvetica.clone()).with_additional_widget(0, Rect::new(300.0, 50.0, 500.0, 110.0)),
    ] {
        let err = sign::sign(&doc, &opts, &fake_signature).unwrap_err();
        assert!(matches!(err, Error::InvalidInput(m) if m.contains("PDF/A")), "{err:?}");
    }
    // An embedded font, an image without text, an invisible signature: fine.
    let font = sign::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let image = sign::JpegImage::from_bytes(jpeg(64, 32)).unwrap();
    for opts in [
        visible(sign::Appearance::default().with_font(font).with_text("AB")),
        visible(sign::Appearance::default().with_image(image)),
        options().with_appearance(helvetica.clone()),
    ] {
        sign::sign(&doc, &opts, &fake_signature).unwrap();
    }
    // Without the declaration, Helvetica as before.
    let plain = pdfa(false);
    sign::sign(
        &Document::parse(&plain).unwrap(),
        &visible(helvetica.clone()),
        &fake_signature,
    )
    .unwrap();

    // PDF/UA requires embedded fonts too (ISO 14289-1 7.21.4.1).
    let mut b = text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]);
    let metadata = pdfua_metadata(&mut b);
    b.set(
        1,
        &format!("<< /Type /Catalog /Pages 2 0 R /Metadata {metadata} 0 R >>"),
    );
    let pdfua = b.build();
    let doc = Document::parse(&pdfua).unwrap();
    // (Visible fields need a tooltip there.)
    let visible = |look| visible(look).with_tooltip("Signature");
    let err = sign::sign(&doc, &visible(helvetica.clone()), &fake_signature).unwrap_err();
    assert!(
        matches!(err, Error::InvalidInput(m) if m.starts_with("PDF/UA needs embedded fonts")),
        "{err:?}"
    );
    let font = sign::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let embedded = sign::Appearance::default().with_font(font).with_text("AB");
    for opts in [visible(embedded), options().with_appearance(helvetica)] {
        sign::sign(&doc, &opts, &fake_signature).unwrap();
    }
}
fn existing(name: &str) -> SignOptions {
    options().with_create_field(false).with_field_name(name)
}

#[test]
fn signs_an_existing_empty_field() {
    let fields = [
        ("Author", [50.0, 50.0, 250.0, 110.0], ""),
        ("Approver", [300.0, 50.0, 550.0, 110.0], ""),
    ];
    for compressed in [false, true] {
        let base = document_with_empty_signature_fields(&fields, compressed);
        let doc = Document::parse(&base).unwrap();
        assert!(SignOptions::default().create_field, "creating is the default");
        let signed = sign::sign(&doc, &existing("Approver"), &fake_signature).unwrap();
        assert!(signed.starts_with(&base), "appended, original untouched");

        let doc = Document::parse(&signed).unwrap();
        let sigs = doc.signatures().unwrap();
        assert_eq!(sigs.len(), 2, "no field was added");
        assert_eq!((sigs[0].field_name.as_str(), sigs[0].signed), ("Author", false));
        assert_eq!((sigs[1].field_name.as_str(), sigs[1].signed), ("Approver", true));
        assert_eq!(sigs[1].coverage, Coverage::WholeDocument);
        assert_eq!(
            sigs[1].contents[..32],
            fake_signature(&signed_data(&signed, &sigs[1])).unwrap()[..]
        );
        assert_eq!(doc.extract_text().unwrap(), "Contract text");

        // Only the field (now with /V), the AcroForm flags (direct, so the
        // catalog) and the signature dictionary: the page and its widgets'
        // appearances are untouched without an appearance option.
        let page = doc.page(0).unwrap();
        let annots = doc.deref(page.dict().get("Annots").unwrap()).unwrap();
        assert_eq!(annots.as_array().unwrap().len(), 2);
        let revision = &signed[base.len()..];
        if !compressed {
            assert_eq!(count(revision, b" 0 obj"), 3, "field, catalog, signature");
            assert_eq!(count(revision, b"stream"), 0, "no appearance stream");
        }
        let form = doc
            .resolve_dict(doc.catalog().unwrap().get("AcroForm").unwrap())
            .unwrap();
        assert_eq!(form.get_i64("SigFlags"), Some(3));

        // The other field can be signed in turn.
        let both = sign_pdf(&signed, &existing("Author"));
        let sigs = Document::parse(&both).unwrap().signatures().unwrap();
        assert!(sigs.iter().all(|s| s.signed));
        assert_eq!(sigs[1].coverage, Coverage::Revision { end: signed.len() });
    }
}

/// The signed bytes of an existing signature, as [`SignedData`].
fn signed_data<'d>(data: &'d [u8], sig: &sign::SignatureInfo) -> SignedData<'d> {
    let [a, b] = sig.signed_ranges(data).unwrap();
    SignedData::from_ranges(a, b)
}

#[test]
fn existing_field_gets_the_appearance_on_every_widget() {
    // A field with two widgets in /Kids, plus a merged field and widget.
    let mut b = text_document(&[""]); // page: object 5
    let field = b.reserve();
    let w1 = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /Rect [10 10 110 40] /P 5 0 R /Parent {field} 0 R >>"
    ));
    let w2 = b.add(&format!(
        "<< /Type /Annot /Subtype /Widget /Rect [10 100 110 130] /P 5 0 R /Parent {field} 0 R >>"
    ));
    b.set(field, &format!("<< /FT /Sig /T (Twice) /Kids [{w1} 0 R {w2} 0 R] >>"));
    let zero = b.add("<< /Type /Annot /Subtype /Widget /FT /Sig /T (Hidden) /Rect [0 0 0 0] /P 5 0 R >>");
    b.set(
        5,
        &format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
             /Annots [{w1} 0 R {w2} 0 R {zero} 0 R] >>"
        ),
    );
    let form = b.add(&format!("<< /Fields [{field} 0 R {zero} 0 R] /SigFlags 3 >>"));
    b.set(1, &format!("<< /Type /Catalog /Pages 2 0 R /AcroForm {form} 0 R >>"));
    let base = b.build();
    let doc = Document::parse(&base).unwrap();

    let look = existing("Twice").with_appearance(sign::Appearance::default().with_text("Signed"));
    let signed = sign_pdf(&base, &look);
    let doc2 = Document::parse(&signed).unwrap();
    let mut appearances = Vec::new();
    for w in [w1, w2] {
        let widget = doc2.resolve_dict(&Object::Reference(pdfrs::ObjId::new(w, 0))).unwrap();
        let ap = widget
            .get("AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get("N")
            .unwrap()
            .as_reference()
            .unwrap();
        appearances.push(ap);
    }
    assert_eq!(appearances[0], appearances[1], "same size: one shared stream");
    let stream = doc2.resolve(appearances[0]).unwrap();
    let data = doc2.decode_stream(stream.as_stream().unwrap()).unwrap();
    assert!(find_bytes(&data, b"(Signed)").is_some());
    let revision = &signed[base.len()..];
    assert_eq!(
        count(revision, b"/SigFlags"),
        0,
        "flags already set: AcroForm untouched"
    );
    assert_eq!(count(revision, b"/Type /Catalog"), 0);

    // A zero-size widget keeps no appearance; a timestamp never gets one.
    for opts in [
        existing("Hidden").with_appearance(sign::Appearance::default()),
        existing("Twice")
            .with_sub_filter(SubFilter::EtsiRfc3161)
            .with_appearance(sign::Appearance::default()),
    ] {
        let out = sign::sign(&doc, &opts, &fake_signature).unwrap();
        assert_eq!(count(&out[base.len()..], b"stream"), 0);
    }
}

#[test]
fn existing_field_errors() {
    let mut b = text_document(&[""]);
    let text = b.add("<< /FT /Tx /T (Name) >>");
    let signed = b.add("<< /FT /Sig /T (Done) /V << /Type /Sig /Contents <00> >> >>");
    let child = b.add("<< /T (Manager) >>");
    let parent = b.add(&format!("<< /T (Approvals) /FT /Sig /Kids [{child} 0 R] >>"));
    b.set(
        1,
        &format!(
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{text} 0 R {signed} 0 R {parent} 0 R \
             << /FT /Sig /T (Direct) >>] >> >>"
        ),
    );
    let pdf = b.build();
    let doc = Document::parse(&pdf).unwrap();
    let invalid = |opts: SignOptions| matches!(sign::prepare(&doc, &opts), Err(Error::InvalidInput(_)));
    assert!(invalid(options().with_create_field(false)), "a name is required");
    assert!(invalid(existing("Missing")));
    assert!(invalid(existing("Name")), "not a signature field");
    assert!(invalid(existing("Done")), "already signed");
    assert!(invalid(existing("Direct")), "not an indirect object");
    assert!(invalid(existing("Approvals")), "not a terminal field");
    assert!(invalid(
        existing("Approvals.Manager").with_rect(Rect::new(0.0, 0.0, 9.0, 9.0))
    ));
    assert!(invalid(
        existing("Approvals.Manager").with_additional_widget(0, Rect::new(0.0, 0.0, 9.0, 9.0))
    ));
    // Creating a field whose name exists is refused, as before.
    assert!(invalid(options().with_field_name("Done")));
    // The fully qualified name of an inherited-type field works.
    let prepared = sign::prepare(&doc, &existing("Approvals.Manager")).unwrap();
    assert_eq!(prepared.field_name(), "Approvals.Manager");
}

#[test]
fn field_locks_are_honoured() {
    let lock = |action: &str| format!("/Lock << /Type /SigFieldLock /Action /{action} /Fields [(Second)] >>");
    let fields = |action: &str| {
        document_with_empty_signature_fields(
            &[
                ("First", [10.0, 10.0, 100.0, 40.0], &lock(action)),
                ("Second", [10.0, 50.0, 100.0, 80.0], ""),
                ("Third", [10.0, 90.0, 100.0, 120.0], ""),
            ],
            false,
        )
    };

    // Signing a field with a lock writes the FieldMDP signature reference.
    let base = fields("Include");
    let first = sign_pdf(&base, &existing("First"));
    let doc = Document::parse(&first).unwrap();
    let field = doc.resolve_dict(&Object::Reference(pdfrs::ObjId::new(7, 0))).unwrap();
    let sig = doc.resolve_dict(field.get("V").unwrap()).unwrap();
    let reference = doc.deref(sig.get("Reference").unwrap()).unwrap();
    let sigref = reference.as_array().unwrap()[0].as_dict().unwrap().clone();
    assert_eq!(sigref.get_name("TransformMethod"), Some(&b"FieldMDP"[..]));
    assert_eq!(
        sigref.get("Data").and_then(Object::as_reference),
        Some(pdfrs::ObjId::new(1, 0))
    );
    let params = sigref.get("TransformParams").unwrap().as_dict().unwrap();
    assert_eq!(params.get_name("Action"), Some(&b"Include"[..]));
    let listed = params.get("Fields").unwrap().as_array().unwrap();
    assert_eq!(listed[0].as_string(), Some(&b"Second"[..]));
    assert_eq!(doc.docmdp_permissions().unwrap(), None, "a FieldMDP lock is not DocMDP");

    // The locked field can no longer be signed; the others can, and new
    // fields can still be created.
    let err = sign::sign(&doc, &existing("Second"), &fake_signature).unwrap_err();
    assert!(matches!(err, Error::NotPermitted(_)), "{err:?}");
    assert!(sign::prepare(&doc, &existing("Third")).is_ok());
    assert!(sign::prepare(&doc, &options()).is_ok());

    // /Exclude locks every field but the listed ones; /All locks them all.
    for (action, second, third) in [("Exclude", true, false), ("All", false, false)] {
        let signed = sign_pdf(&fields(action), &existing("First"));
        let doc = Document::parse(&signed).unwrap();
        assert_eq!(sign::prepare(&doc, &existing("Second")).is_ok(), second, "{action}");
        assert_eq!(sign::prepare(&doc, &existing("Third")).is_ok(), third, "{action}");
    }

    // An unsigned field's lock locks nothing yet.
    let doc = Document::parse(&base).unwrap();
    assert!(sign::prepare(&doc, &existing("Second")).is_ok());
}

#[test]
fn docmdp_applies_to_existing_fields() {
    let base = document_with_empty_signature_fields(
        &[
            ("Author", [10.0, 10.0, 100.0, 40.0], ""),
            ("Reviewer", [10.0, 50.0, 100.0, 80.0], ""),
        ],
        false,
    );
    for (p, allowed) in [
        (DocMdpPermissions::NoChanges, false),
        (DocMdpPermissions::FillFormsAndSign, true),
    ] {
        let certified = sign_pdf(&base, &existing("Author").with_certification(p));
        let doc = Document::parse(&certified).unwrap();
        assert_eq!(doc.signatures().unwrap()[0].certification, Some(p));
        assert_eq!(sign::prepare(&doc, &existing("Reviewer")).is_ok(), allowed);
        // A document timestamp may fill a field even under P = 1.
        let ts = existing("Reviewer").with_sub_filter(SubFilter::EtsiRfc3161);
        assert!(sign::prepare(&doc, &ts).is_ok());
    }
}

#[test]
fn invalid_requests() {
    let base = single_page("");
    let doc = Document::parse(&base).unwrap();
    assert!(matches!(
        sign::prepare(&doc, &options().with_page(5)),
        Err(Error::PageOutOfRange { .. })
    ));
    assert!(matches!(
        sign::prepare(&doc, &options().with_reserved_size(0)),
        Err(Error::InvalidInput(_))
    ));
    let cut = find_bytes(&base, b"xref\n0").unwrap();
    let repaired = Document::parse(&base[..cut]).unwrap();
    assert!(matches!(
        sign::prepare(&repaired, &options()),
        Err(Error::InvalidInput(_))
    ));
}

// ------------------------------------------------------------- appearance layout

/// The normal appearance of `widget`: its `/BBox`, `/Matrix` (if any) and
/// decoded content.
fn appearance_parts<'a>(doc: &Document<'a>, widget: &pdfrs::Dict<'a>) -> (Vec<f64>, Option<Vec<f64>>, Vec<u8>) {
    let ap = doc.resolve_dict(widget.get("AP").unwrap()).unwrap();
    let Object::Stream(stream) = doc.deref(ap.get("N").unwrap()).unwrap() else {
        panic!("/AP /N is a stream")
    };
    let numbers = |key: &str| {
        let array = doc.deref(stream.dict.get(key)?).ok()?;
        Some(
            array
                .as_array()?
                .iter()
                .filter_map(Object::as_f64)
                .collect::<Vec<f64>>(),
        )
    };
    (
        numbers("BBox").unwrap(),
        numbers("Matrix"),
        doc.decode_stream(&stream).unwrap().into_owned(),
    )
}

/// The widgets on page `index`, in `/Annots` order.
fn page_widgets<'a>(doc: &Document<'a>, index: usize) -> Vec<pdfrs::Dict<'a>> {
    let annots = doc
        .deref(doc.page(index).unwrap().dict().get("Annots").unwrap())
        .unwrap();
    annots
        .as_array()
        .unwrap()
        .iter()
        .map(|a| doc.resolve_dict(a).unwrap())
        .collect()
}

/// Checks that an appearance, transformed by its `/Matrix`, exactly fills
/// a widget of `rect`'s size, and that its axes read upright (x to the
/// right, y up) once the page is displayed rotated clockwise by `rotate`.
fn assert_upright(bbox: &[f64], matrix: Option<&[f64]>, rect: Rect, rotate: i32) {
    let m = matrix.unwrap_or(&[1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let apply = |x: f64, y: f64| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
    let corners = [
        apply(bbox[0], bbox[1]),
        apply(bbox[2], bbox[1]),
        apply(bbox[0], bbox[3]),
        apply(bbox[2], bbox[3]),
    ];
    let extent = |pick: fn(&(f64, f64)) -> f64| {
        let values = corners.iter().map(pick);
        values.clone().fold(f64::MIN, f64::max) - values.fold(f64::MAX, f64::min)
    };
    assert_eq!((extent(|c| c.0), extent(|c| c.1)), (rect.width(), rect.height()));
    let (sin, cos) = f64::from(rotate).to_radians().sin_cos();
    let displayed = |x: f64, y: f64| (x * cos + y * sin, -x * sin + y * cos);
    let near = |(x, y): (f64, f64), (ex, ey): (f64, f64)| (x - ex).abs() < 1e-9 && (y - ey).abs() < 1e-9;
    assert!(
        near(displayed(m[0], m[1]), (1.0, 0.0)),
        "x axis, rotate {rotate}: {m:?}"
    );
    assert!(
        near(displayed(m[2], m[3]), (0.0, 1.0)),
        "y axis, rotate {rotate}: {m:?}"
    );
}

/// A document whose pages have `/Rotate` (`None`: no entry), under a page
/// tree node with `tree_rotate` (inherited by the pages without their own).
fn rotated_document(tree_rotate: Option<i64>, pages: &[Option<i64>]) -> Vec<u8> {
    let mut b = PdfBuilder::new();
    let catalog = b.reserve();
    let tree = b.reserve();
    let content = b.add_stream("", b"");
    let rotate = |r: Option<i64>| r.map(|r| format!("/Rotate {r}")).unwrap_or_default();
    let kids: Vec<String> = pages
        .iter()
        .map(|&r| {
            let page = b.add(&format!(
                "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 612 792] {} /Contents {content} 0 R >>",
                rotate(r)
            ));
            format!("{page} 0 R")
        })
        .collect();
    b.set(catalog, &format!("<< /Type /Catalog /Pages {tree} 0 R >>"));
    b.set(
        tree,
        &format!(
            "<< /Type /Pages /Kids [{}] /Count {} {} >>",
            kids.join(" "),
            kids.len(),
            rotate(tree_rotate)
        ),
    );
    b.root(catalog);
    b.build()
}

#[test]
fn visible_signatures_are_upright_on_rotated_pages() {
    // 50 wide, 200 tall in page space: a horizontal box on a page shown
    // rotated by 90 or 270 degrees.
    let rect = Rect::new(100.0, 100.0, 150.0, 300.0);
    let look = sign::Appearance::default().with_text("Signed");
    for (tree, page, shown) in [
        (None, None, 0),
        (None, Some(90), 90),
        (Some(180), None, 180),
        (None, Some(270), 270),
        (Some(-90), None, 270),
        (Some(0), Some(450), 90),
    ] {
        let base = rotated_document(tree, &[page]);
        let signed = sign_pdf(&base, &options().with_rect(rect).with_appearance(look.clone()));
        let doc = Document::parse(&signed).unwrap();
        assert_eq!(doc.page(0).unwrap().rotation(), shown);
        let (bbox, matrix, content) = appearance_parts(&doc, &page_widgets(&doc, 0)[0]);
        assert_upright(&bbox, matrix.as_deref(), rect, shown);
        assert_eq!(matrix.is_some(), shown != 0, "{shown}");
        // The layout is for the box as the reader sees it.
        let seen = if shown % 180 == 0 {
            [0.0, 0.0, 50.0, 200.0]
        } else {
            [0.0, 0.0, 200.0, 50.0]
        };
        assert_eq!(bbox, seen, "{shown}");
        assert!(find_bytes(&content, b"(Signed) Tj").is_some());
    }

    // One signature on a rotated and an unrotated page: an appearance each.
    let base = rotated_document(None, &[Some(90), None]);
    let signed = sign_pdf(
        &base,
        &options()
            .with_rect(rect)
            .with_appearance(look.clone())
            .with_additional_widget(1, rect),
    );
    let doc = Document::parse(&signed).unwrap();
    for (page, shown) in [(0, 90), (1, 0)] {
        let (bbox, matrix, _) = appearance_parts(&doc, &page_widgets(&doc, page)[0]);
        assert_upright(&bbox, matrix.as_deref(), rect, shown);
    }
}

#[test]
fn existing_fields_are_upright_on_rotated_pages() {
    let rect = Rect::new(100.0, 100.0, 150.0, 300.0);
    let look = existing("Sig").with_appearance(sign::Appearance::default().with_text("Signed"));
    let field_appearance = |pdf: &[u8]| {
        let signed = sign_pdf(pdf, &look);
        let doc = Document::parse(&signed).unwrap();
        let field = doc.resolve_dict(&Object::Reference(pdfrs::ObjId::new(7, 0))).unwrap();
        let (bbox, matrix, _) = appearance_parts(&doc, &field);
        (bbox, matrix)
    };

    // The widget's own /MK /R (the form author's rotation) comes first.
    let base = document_with_empty_signature_fields(&[("Sig", [100.0, 100.0, 150.0, 300.0], "/MK << /R 90 >>")], false);
    let (bbox, matrix) = field_appearance(&base);
    assert_upright(&bbox, matrix.as_deref(), rect, 90);

    // Otherwise the rotation of its page, found through /P or, without
    // /P, through the page's /Annots.
    let base = document_with_empty_signature_fields(&[("Sig", [100.0, 100.0, 150.0, 300.0], "")], false);
    let page = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate 270 /Contents 4 0 R /Annots [7 0 R] >>";
    for p in ["/P 5 0 R", ""] {
        let field = format!(
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Sig) /Rect [100 100 150 300] /F 4 {p} /AP << /N 6 0 R >> >>"
        );
        let rotated = append_update(&base, &[(5, page.to_vec()), (7, field.into_bytes())], 1);
        let (bbox, matrix) = field_appearance(&rotated);
        assert_upright(&bbox, matrix.as_deref(), rect, 270);
    }
}

#[test]
fn appearance_layout() {
    let base = single_page("");
    // 200 x 50: margin 2.5, image (64 x 32) scaled to the full inner height
    // of 45, so 90 wide.
    let rect = Rect::new(100.0, 100.0, 300.0, 150.0);
    let opts = options()
        .with_rect(rect)
        .with_signer_name("Alice")
        .with_reason("Approved")
        .with_location("Torino");
    let content = |look: sign::Appearance| {
        let signed = sign_pdf(&base, &opts.clone().with_appearance(look));
        let doc = Document::parse(&signed).unwrap();
        let (_, _, content) = appearance_parts(&doc, &page_widgets(&doc, 0)[0]);
        String::from_utf8(content).unwrap()
    };
    let image = || sign::JpegImage::from_bytes(jpeg(64, 32)).unwrap();

    // Nothing is invented from the signature metadata.
    assert_eq!(content(sign::Appearance::default()), "");
    let only_image = content(sign::Appearance::default().with_image(image()));
    assert!(
        !only_image.contains("Tj") && only_image.contains("/Im1 Do"),
        "{only_image}"
    );

    // Text only: from the left margin.
    let text = content(sign::Appearance::default().with_text("Signed by Alice"));
    assert!(text.contains("(Signed by Alice) Tj") && !text.contains("Do"), "{text}");
    assert!(text.contains(" TL 2.50 "), "{text}");

    // Image on the left (default) or on the right of the text.
    let left = content(sign::Appearance::default().with_image(image()).with_text("Signed"));
    assert!(left.contains("q 90.00 0 0 45.00 2.50 2.50 cm /Im1 Do Q"), "{left}");
    assert!(left.contains(" TL 95.00 "), "{left}");
    let right = content(
        sign::Appearance::default()
            .with_image(image())
            .with_text("Signed")
            .with_image_position(sign::ImagePosition::Right),
    );
    assert!(right.contains("q 90.00 0 0 45.00 107.50 2.50 cm /Im1 Do Q"), "{right}");
    assert!(right.contains(" TL 2.50 "), "{right}");

    // Long text wraps at spaces; explicit line breaks are kept.
    let long = content(sign::Appearance::default().with_text(
        "Digitally signed by Alice Example on behalf of Example Company, for the approval of the attached contract",
    ));
    assert!(long.matches(" Tj").count() > 2, "{long}");
    let lines = content(sign::Appearance::default().with_text("Alice\n\nTorino\n"));
    assert!(lines.contains("(Alice) Tj\nT*\nT* (Torino) Tj\nET"), "{lines}");
    // WinAnsi codes (the euro is 0x80, the en dash 0x96, tabs are spaces).
    let euro = content(sign::Appearance::default().with_text("1 000 \u{20ac} \u{2013}\tx"));
    assert!(euro.contains("<3120303030208020962078> Tj"), "{euro}");

    // A character outside WinAnsiEncoding, without a font: refused, never
    // drawn as a substitute (Helvetica has no glyph for it).
    let doc = Document::parse(&base).unwrap();
    for text in ["1 000 \u{20ac} \u{3a9}", "Alice\n\u{141}ukasz"] {
        let look = sign::Appearance::default().with_text(text);
        let err = sign::sign(&doc, &opts.clone().with_appearance(look), &fake_signature).unwrap_err();
        assert!(matches!(err, Error::MissingGlyph('\u{3a9}' | '\u{141}')), "{err:?}");
    }

    // Text that cannot fit is refused, not cut or shrunk to nothing.
    for look in [
        sign::Appearance::default().with_text("word ".repeat(500)),
        sign::Appearance::default().with_text("Signed").with_font_size(60.0),
    ] {
        let err = sign::sign(&doc, &opts.clone().with_appearance(look), &fake_signature).unwrap_err();
        assert!(matches!(err, Error::InvalidInput(_)), "{err:?}");
    }
}

// ------------------------------------------------------------- embedded TrueType font

/// The font resource `/F1` of the first widget's appearance on page 0, and
/// the appearance content.
fn appearance_font<'a>(doc: &Document<'a>) -> (pdfrs::Dict<'a>, String) {
    let widget = &page_widgets(doc, 0)[0];
    let ap = doc.resolve_dict(widget.get("AP").unwrap()).unwrap();
    let Object::Stream(form) = doc.deref(ap.get("N").unwrap()).unwrap() else {
        panic!("/AP /N is a stream")
    };
    let resources = doc.resolve_dict(form.dict.get("Resources").unwrap()).unwrap();
    let fonts = doc.resolve_dict(resources.get("Font").unwrap()).unwrap();
    let font = doc.resolve_dict(fonts.get("F1").unwrap()).unwrap();
    let content = String::from_utf8(doc.decode_stream(&form).unwrap().into_owned()).unwrap();
    (font, content)
}

fn numbers<'a>(doc: &Document<'a>, value: &Object<'a>) -> Vec<f64> {
    let array = doc.deref(value).unwrap();
    array.as_array().unwrap().iter().filter_map(Object::as_f64).collect()
}

fn stream_data<'a>(doc: &Document<'a>, value: &Object<'a>) -> Vec<u8> {
    let Object::Stream(stream) = doc.deref(value).unwrap() else {
        panic!("a stream")
    };
    doc.decode_stream(&stream).unwrap().into_owned()
}

#[test]
fn appearances_with_an_embedded_truetype_font() {
    let base = single_page("");
    let font = sign::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    assert_eq!(font.postscript_name(), "PdfrsTest");
    assert!(font.has_glyph('\u{3A9}') && !font.has_glyph('C'));
    let rect = Rect::new(100.0, 100.0, 300.0, 150.0);
    let look = sign::Appearance::default()
        .with_font(font.clone())
        .with_text("A\u{C4}\n\u{3A9}");
    let signed = sign_pdf(&base, &options().with_rect(rect).with_appearance(look.clone()));
    let doc = Document::parse(&signed).unwrap();
    let (type0, content) = appearance_font(&doc);

    // Type0 / Identity-H over a CIDFontType2 with CID = glyph id.
    assert_eq!(type0.get_name("Subtype"), Some(&b"Type0"[..]));
    assert_eq!(type0.get_name("Encoding"), Some(&b"Identity-H"[..]));
    let base_font = type0.get_name("BaseFont").unwrap().to_vec();
    assert_eq!(base_font.len(), 16, "TAGTAG+PdfrsTest");
    assert!(base_font[..6].iter().all(u8::is_ascii_uppercase) && base_font.ends_with(b"+PdfrsTest"));
    let descendants = doc.deref(type0.get("DescendantFonts").unwrap()).unwrap();
    let cid_font = doc.resolve_dict(&descendants.as_array().unwrap()[0]).unwrap();
    assert_eq!(cid_font.get_name("Subtype"), Some(&b"CIDFontType2"[..]));
    assert_eq!(cid_font.get_name("CIDToGIDMap"), Some(&b"Identity"[..]));
    assert_eq!(cid_font.get_name("BaseFont"), Some(&base_font[..]));

    // The subset keeps .notdef, A, the dieresis (a component of the
    // composite Ä), Ä and Ω: glyphs 0 2 4 5 6, renumbered 0..4. The text
    // uses the new ids, never 0 (.notdef, forbidden by PDF/A).
    assert!(
        content.contains("<00010003> Tj") && content.contains("<0004> Tj"),
        "{content}"
    );
    let widths = doc.deref(cid_font.get("W").unwrap()).unwrap();
    let widths = widths.as_array().unwrap();
    assert_eq!(widths[0], Object::Integer(0));
    assert_eq!(numbers(&doc, &widths[1]), [500.0, 667.0, 333.0, 667.0, 778.0]);

    let descriptor = doc.resolve_dict(cid_font.get("FontDescriptor").unwrap()).unwrap();
    assert_eq!(descriptor.get_name("FontName"), Some(&base_font[..]));
    assert_eq!(descriptor.get_i64("Flags"), Some(4));
    assert_eq!(
        numbers(&doc, descriptor.get("FontBBox").unwrap()),
        [0.0, -212.0, 732.0, 905.0]
    );
    assert_eq!(
        ["Ascent", "Descent", "CapHeight"].map(|k| descriptor.get_i64(k)),
        [Some(905), Some(-212), Some(688)]
    );
    assert_eq!(stream_data(&doc, descriptor.get("CIDSet").unwrap()), [0b1111_1000]);
    let Object::Stream(file) = doc.deref(descriptor.get("FontFile2").unwrap()).unwrap() else {
        panic!("FontFile2 is a stream")
    };
    let program = doc.decode_stream(&file).unwrap();
    assert_eq!(file.dict.get_i64("Length1"), Some(program.len() as i64));
    assert!(program.starts_with(&[0, 1, 0, 0]));
    assert!(program.len() < test_font(0).len());

    let cmap = String::from_utf8(stream_data(&doc, type0.get("ToUnicode").unwrap())).unwrap();
    for entry in ["<0001> <0041>", "<0003> <00C4>", "<0004> <03A9>"] {
        assert!(cmap.contains(entry), "{entry} in {cmap}");
    }

    // A character the font lacks is an error (PDF/A forbids .notdef).
    let err = sign::sign(
        &Document::parse(&base).unwrap(),
        &options().with_rect(rect).with_appearance(look.clone().with_text("AC")),
        &fake_signature,
    )
    .unwrap_err();
    assert_eq!(err, Error::MissingGlyph('C'));

    // Several widgets: the font is written once.
    let several = sign_pdf(
        &base,
        &options()
            .with_rect(rect)
            .with_appearance(look.clone())
            .with_additional_widget(0, Rect::new(100.0, 200.0, 200.0, 230.0)),
    );
    let revision = &several[base.len()..];
    assert_eq!((count(revision, b"/Type0"), count(revision, b"/FontFile2")), (1, 1));
}

#[test]
fn fonts_that_forbid_subsetting_are_embedded_whole() {
    let base = single_page("");
    let whole = test_font(0x0100);
    let look = sign::Appearance::default()
        .with_font(sign::TrueTypeFont::from_bytes(&whole[..]).unwrap())
        .with_text("A \u{C4}");
    let signed = sign_pdf(
        &base,
        &options()
            .with_rect(Rect::new(100.0, 100.0, 300.0, 150.0))
            .with_appearance(look),
    );
    let doc = Document::parse(&signed).unwrap();
    let (type0, content) = appearance_font(&doc);
    // No subset tag, original glyph ids, widths of the glyphs used.
    assert_eq!(type0.get_name("BaseFont"), Some(&b"PdfrsTest"[..]));
    assert!(content.contains("<000200010005> Tj"), "{content}");
    let descendants = doc.deref(type0.get("DescendantFonts").unwrap()).unwrap();
    let cid_font = doc.resolve_dict(&descendants.as_array().unwrap()[0]).unwrap();
    let widths = doc.deref(cid_font.get("W").unwrap()).unwrap();
    let widths = widths.as_array().unwrap();
    assert_eq!(
        widths.iter().step_by(2).filter_map(Object::as_f64).collect::<Vec<_>>(),
        [1.0, 2.0, 5.0]
    );
    assert_eq!(numbers(&doc, &widths[1]), [278.0]);
    let descriptor = doc.resolve_dict(cid_font.get("FontDescriptor").unwrap()).unwrap();
    assert!(!descriptor.contains_key("CIDSet"));
    assert_eq!(stream_data(&doc, descriptor.get("FontFile2").unwrap()), whole);
}

#[test]
fn truetype_fonts_from_files() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("pdfrs-test-font.ttf");
    std::fs::write(&path, test_font(0)).unwrap();
    let font = sign::TrueTypeFont::from_file(&path).unwrap();
    assert_eq!(font, sign::TrueTypeFont::from_bytes(test_font(0)).unwrap());
    let missing = sign::TrueTypeFont::from_file(path.with_extension("missing")).unwrap_err();
    assert!(matches!(missing, Error::Io(_)), "{missing:?}");
    assert!(matches!(
        sign::TrueTypeFont::from_bytes(test_font(0x0002)).unwrap_err(),
        Error::NotPermitted(_)
    ));
}

/// The `/Form` structure element of a widget, through its `/StructParent`
/// and the parent tree.
fn form_element<'a>(doc: &Document<'a>, widget: &pdfrs::Dict<'a>) -> pdfrs::Dict<'a> {
    let key = widget.get_i64("StructParent").expect("widget has /StructParent");
    let root = doc
        .resolve_dict(doc.catalog().unwrap().get("StructTreeRoot").unwrap())
        .unwrap();
    let at = common::tree_entries(doc, root.get("ParentTree").unwrap(), "Nums")
        .into_iter()
        .find(|(k, _)| k.as_i64() == Some(key))
        .map(|(_, v)| v)
        .expect("parent tree maps the key");
    let element = doc.resolve_dict(&at).unwrap();
    assert_eq!(element.get_name("S"), Some(&b"Form"[..]));
    let objr = doc.resolve_dict(element.get("K").unwrap()).unwrap();
    assert_eq!(objr.get_name("Type"), Some(&b"OBJR"[..]));
    element
}

/// The widgets on page 0 after the fixture's three.
fn new_widgets<'a>(doc: &Document<'a>) -> Vec<pdfrs::Dict<'a>> {
    let page = doc.page(0).unwrap();
    let Ok(Object::Array(annots)) = doc.deref(page.dict().get("Annots").unwrap()) else {
        panic!()
    };
    annots[3..].iter().map(|a| doc.resolve_dict(a).unwrap()).collect()
}

#[test]
fn visible_signatures_in_documents_with_a_direct_structure_root() {
    // The root becomes an object of its own; the catalog, also rewritten
    // for the field (its AcroForm is direct), keeps both changes.
    let pdf = tagged_form_direct_root(true);
    let visible = options()
        .with_rect(Rect::new(300.0, 100.0, 450.0, 140.0))
        .with_tooltip("Approval");
    let signed = sign_pdf(&pdf, &visible);
    let doc = Document::parse(&signed).unwrap();
    let catalog = doc.catalog().unwrap();
    assert!(matches!(catalog.get("StructTreeRoot"), Some(Object::Reference(_))));
    let fields = doc.resolve_dict(catalog.get("AcroForm").unwrap()).unwrap();
    let Ok(Object::Array(fields)) = doc.deref(fields.get("Fields").unwrap()) else {
        panic!("fields")
    };
    assert_eq!(fields.len(), 4, "the three fields and the signature");
    let element = form_element(&doc, &new_widgets(&doc)[0]);
    assert_eq!(
        element.get("P").and_then(Object::as_reference),
        Some(pdfrs::ObjId::new(8, 0))
    );
    assert_eq!(doc.signatures().unwrap().len(), 1);
}

#[test]
fn tagged_documents_get_structure_for_visible_signatures() {
    let pdf = tagged_form(true);
    let visible = options()
        .with_rect(Rect::new(300.0, 100.0, 450.0, 140.0))
        .with_tooltip("Approval");
    let signed = sign_pdf(&pdf, &visible);
    let doc = Document::parse(&signed).unwrap();
    let widgets = new_widgets(&doc);
    assert_eq!(widgets.len(), 1);
    assert_eq!(widgets[0].get("TU").and_then(Object::as_string), Some(&b"Approval"[..]));
    let element = form_element(&doc, &widgets[0]);
    // Under the document element (object 8), as its last kid.
    assert_eq!(
        element.get("P").and_then(Object::as_reference),
        Some(pdfrs::ObjId::new(8, 0))
    );
    assert_eq!(doc.page(0).unwrap().dict().get_name("Tabs"), Some(&b"S"[..]));
    assert_eq!(extract(&signed), extract(&pdf));

    // Several widgets: each visible one gets its element.
    let many = visible
        .clone()
        .with_additional_widget(0, Rect::new(300.0, 200.0, 450.0, 240.0));
    let signed = sign_pdf(&pdf, &many);
    let doc = Document::parse(&signed).unwrap();
    let widgets = new_widgets(&doc);
    assert_eq!(widgets.len(), 2);
    let keys: Vec<i64> = widgets
        .iter()
        .map(|w| {
            form_element(&doc, w);
            w.get_i64("StructParent").unwrap()
        })
        .collect();
    assert_ne!(keys[0], keys[1]);

    // Invisible signatures and document timestamps leave the structure and
    // the page as they were.
    for opts in [options(), options().with_sub_filter(SubFilter::EtsiRfc3161)] {
        let signed = sign_pdf(&pdf, &opts);
        let doc = Document::parse(&signed).unwrap();
        assert!(new_widgets(&doc)[0].get("StructParent").is_none());
        assert!(doc.page(0).unwrap().dict().get("Tabs").is_none());
        let revision = &signed[pdf.len()..];
        // The structure tree root (object 7) is not rewritten.
        assert!(find_bytes(revision, b"\n7 0 obj").is_none());
        assert!(find_bytes(revision, b"/StructElem").is_none());
    }

    // Untagged documents: no structure, no /Tabs.
    let plain = text_document(&["BT /F1 12 Tf 72 720 Td (Contract text) Tj ET"]).build();
    let signed = sign_pdf(&plain, &visible);
    let doc = Document::parse(&signed).unwrap();
    assert!(doc.page(0).unwrap().dict().get("Tabs").is_none());
    assert!(find_bytes(&signed[plain.len()..], b"/StructParent").is_none());

    // The tooltip is only for new fields.
    let pdf = document_with_empty_signature_fields(&[("Signature1", [0.0; 4], "")], false);
    let existing = options()
        .with_create_field(false)
        .with_field_name("Signature1")
        .with_tooltip("x");
    let err = sign::sign(&Document::parse(&pdf).unwrap(), &existing, &fake_signature).unwrap_err();
    assert!(
        matches!(err, Error::InvalidInput(m) if m.contains("tooltip")),
        "{err:?}"
    );
}

#[test]
fn pdfua_documents_need_a_tooltip_on_visible_signatures() {
    let pdf = pdfua_tagged_form();
    let doc = Document::parse(&pdf).unwrap();
    let font = sign::TrueTypeFont::from_bytes(test_font(0)).unwrap();
    let look = sign::Appearance::default().with_font(font).with_text("AB");
    let rect = Rect::new(300.0, 100.0, 450.0, 140.0);
    let visible = options().with_rect(rect).with_appearance(look);
    for opts in [
        visible.clone(),
        visible.clone().with_tooltip("  "),
        options().with_additional_widget(0, rect),
    ] {
        let err = sign::sign(&doc, &opts, &fake_signature).unwrap_err();
        assert!(
            matches!(err, Error::InvalidInput(m) if m.contains("tooltip")),
            "{err:?}"
        );
    }
    let signed = sign::sign(&doc, &visible.with_tooltip("Approval"), &fake_signature).unwrap();
    form_element(
        &Document::parse(&signed).unwrap(),
        &new_widgets(&Document::parse(&signed).unwrap())[0],
    );
    // Invisible signatures and document timestamps need none.
    for opts in [options(), options().with_sub_filter(SubFilter::EtsiRfc3161)] {
        sign::sign(&doc, &opts, &fake_signature).unwrap();
    }
}
