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

    let look = existing("Twice").with_appearance(sign::Appearance::default().with_text(vec!["Signed".into()]));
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
